use std::path::PathBuf;

use revolution_drive_domain::{Account, DriveItemId, ItemKind};

use crate::ports::{
    Authenticator, CredentialStore, DriveService, LocalFileSystem, SettingsRepository,
    SyncStateStore,
};
use crate::use_cases::local_copies::{Removal, remove_local_copy};
use crate::{AppError, TokenProvider};

/// What to do with the files already downloaded from a folder being deselected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalCopies {
    /// Leave them as regular files that are no longer updated.
    Keep,
    /// Delete the ones unchanged since the last sync; they stay in Drive.
    Remove,
}

#[derive(Debug, Default)]
pub struct DeselectReport {
    pub removed: usize,
    /// Files left in place because they changed on this computer.
    pub kept: Vec<PathBuf>,
    pub failures: Vec<(PathBuf, AppError)>,
}

/// Chooses which folders of an account are synced.
pub struct ChangeSelection<'a, A, C, D, S, F, T> {
    tokens: &'a TokenProvider<A, C>,
    drive: &'a D,
    settings: &'a S,
    fs: &'a F,
    state: &'a T,
}

impl<'a, A, C, D, S, F, T> ChangeSelection<'a, A, C, D, S, F, T>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
    S: SettingsRepository,
    F: LocalFileSystem,
    T: SyncStateStore,
{
    pub fn new(
        tokens: &'a TokenProvider<A, C>,
        drive: &'a D,
        settings: &'a S,
        fs: &'a F,
        state: &'a T,
    ) -> Self {
        Self {
            tokens,
            drive,
            settings,
            fs,
            state,
        }
    }

    /// Selects a folder or a drive root (whose id is also a folder in Drive).
    pub async fn select(&self, account: &Account, folder: &DriveItemId) -> Result<(), AppError> {
        let token = self.tokens.access_token(account).await?;
        let resolved = if folder.as_str() == "root" {
            let drives = self.drive.drives(&token).await.map_err(AppError::Drive)?;
            let mut personal = drives
                .iter()
                .filter(|d| d.kind == revolution_drive_domain::DriveKind::MyDrive);
            let root = &personal
                .next()
                .ok_or_else(|| AppError::Drive(crate::ports::PortError::isolation()))?
                .root;
            if root.as_str().is_empty()
                || personal.next().is_some()
                || drives.iter().filter(|d| &d.root == root).count() != 1
            {
                return Err(AppError::Drive(crate::ports::PortError::isolation()));
            }
            root.clone()
        } else {
            folder.clone()
        };
        let item = self
            .drive
            .item(&token, &resolved)
            .await
            .map_err(AppError::Drive)?;
        if item.id != resolved
            || item.id.as_str().is_empty()
            || (folder.as_str() == "root" && !item.parents.is_empty())
        {
            return Err(AppError::Drive(crate::ports::PortError::isolation()));
        }
        if item.kind != ItemKind::Folder {
            return Err(AppError::NotAFolder(folder.clone()));
        }
        let _config = self.settings.begin_change().map_err(AppError::Storage)?;
        // The metadata request may have outlived a disconnect or a relink.
        token.check().await.map_err(AppError::Auth)?;
        let mut settings = self.settings.load().map_err(AppError::Storage)?;
        if settings.mode(&account.id) != revolution_drive_domain::SyncMode::Mirror {
            return Err(AppError::Storage(crate::ports::PortError::isolation()));
        }
        // Store only the canonical identity from the current account.
        settings.select(&account.id, item.id);
        self.settings.save(&settings).map_err(AppError::Storage)
    }

    /// Stops syncing a folder and handles its local copies right away.
    pub fn deselect(
        &self,
        account: &Account,
        folder: &DriveItemId,
        copies: LocalCopies,
    ) -> Result<DeselectReport, AppError> {
        // Removing files while a sync writes them would race.
        let _lock = self
            .state
            .try_lock(&account.id)
            .map_err(AppError::Storage)?
            .ok_or_else(|| AppError::SyncInProgress(account.email.clone()))?;
        self.state
            .check_cleanup(&account.id)
            .map_err(AppError::Storage)?;
        let _config = self.settings.begin_change().map_err(AppError::Storage)?;
        let mut settings = self.settings.load().map_err(AppError::Storage)?;
        // A stale event is not permission to clean up a retained mapping.
        if !settings.is_selected(&account.id, folder) {
            return Err(AppError::Storage(crate::ports::PortError::isolation()));
        }
        settings.deselect(&account.id, folder);
        let dir = settings.account_dir(account);
        if settings.mode(&account.id) != revolution_drive_domain::SyncMode::Mirror {
            return Err(AppError::SyncInProgress(account.email.clone()));
        }
        self.fs.ensure_unmounted(&dir).map_err(AppError::Storage)?;
        let items = self.state.items(&account.id).map_err(AppError::Storage)?;
        // A historical intermediate move can have the previous selection
        // on a path below another, still selected root. Do not invalidate
        // its inode or remove the only copy on the strength of that label.
        let retained: Vec<_> = items
            .iter()
            .filter(|s| {
                s.kind == crate::ports::SyncedKind::Folder
                    && settings.is_selected(&account.id, &s.id)
            })
            .map(|s| s.path.clone())
            .collect();
        let mut report = DeselectReport::default();
        let mut synced = Vec::new();
        for item in items.into_iter().filter(|s| s.selection == *folder) {
            if retained.iter().any(|root| item.path.starts_with(root)) {
                report.kept.push(dir.join(&item.path));
            } else {
                synced.push(item);
            }
        }
        let protected = self
            .state
            .journal()
            .map(|j| j.unresolved(&account.id))
            .transpose()
            .map_err(AppError::Storage)?
            .unwrap_or_default();
        // Invalidate upload and deletion authority first. A failed cleanup,
        // interrupted selection save or restart must require re-verification.
        // Keep the original snapshots in memory only for verified removal.
        if copies == LocalCopies::Remove {
            for original in &synced {
                let mut pending = original.clone();
                pending.local_inode = 0;
                self.state
                    .upsert(&account.id, &pending)
                    .map_err(AppError::Storage)?;
            }
        }
        {
            let _admission = self
                .state
                .journal()
                .map(|j| j.begin_effect())
                .transpose()
                .map_err(AppError::Storage)?;
            self.settings.save(&settings).map_err(AppError::Storage)?;
        }
        // Deepest first, so folders are empty by the time they are reached.
        synced.sort_by_key(|item| std::cmp::Reverse(item.path.components().count()));

        for item in synced {
            self.state
                .check_cleanup(&account.id)
                .map_err(AppError::Storage)?;
            if protected.iter().any(|hold| {
                hold.protects(Some(&item.id), &item.path)
                    || (hold.inode != 0 && item.local_inode == hold.inode)
            }) {
                let path = dir.join(&item.path);
                if self
                    .fs
                    .metadata(&path)
                    .map_err(AppError::Storage)?
                    .is_some()
                {
                    report.kept.push(path)
                }
                continue;
            }
            if copies == LocalCopies::Remove {
                let path = dir.join(&item.path);
                match remove_local_copy(self.fs, &path, &item, self.state.journal()) {
                    Ok(Removal::Removed) => report.removed += 1,
                    Ok(Removal::KeptChanged) => {
                        report.kept.push(path);
                        continue;
                    }
                    // Absence may be a pending rename. Keep the original identity
                    // so reselection cannot turn an unresolved edit into UploadNew.
                    Ok(Removal::Absent) => continue,
                    Ok(Removal::KeptNotEmpty) => {}
                    Err(e) => {
                        report.failures.push((path, AppError::Storage(e)));
                        continue;
                    }
                }
            }
            self.state
                .remove(&account.id, &item.id)
                .map_err(AppError::Storage)?;
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::use_cases::SyncAccount;
    use crate::use_cases::fakes::{
        FakeAuth, FakeDrive, FakeFileSystem, InMemoryCredentials, InMemorySettings,
        InMemorySyncState, account,
    };

    const DIR: &str = "/home/ana/GoogleDrive/account-31/My Drive";

    struct World {
        ana: Account,
        tokens: TokenProvider<FakeAuth, InMemoryCredentials>,
        drive: FakeDrive,
        settings: InMemorySettings,
        fs: FakeFileSystem,
        state: InMemorySyncState,
    }

    fn world() -> World {
        let ana = account("1", "ana@x.com");
        World {
            tokens: TokenProvider::new(
                FakeAuth::default(),
                InMemoryCredentials::with_token("1", FakeAuth::REFRESH_TOKEN),
            ),
            drive: FakeDrive::new(ana.clone())
                .with_folder("root", "docs", "Docs")
                .with_content("docs", "a", "a.txt", "alpha")
                .with_folder("docs", "sub", "Sub")
                .with_content("sub", "b", "b.txt", "beta")
                .with_file("root", "f", "file.txt"),
            ana,
            settings: InMemorySettings::default(),
            fs: FakeFileSystem::default(),
            state: InMemorySyncState::default(),
        }
    }

    impl World {
        fn change(
            &self,
        ) -> ChangeSelection<
            '_,
            FakeAuth,
            InMemoryCredentials,
            FakeDrive,
            InMemorySettings,
            FakeFileSystem,
            InMemorySyncState,
        > {
            ChangeSelection::new(
                &self.tokens,
                &self.drive,
                &self.settings,
                &self.fs,
                &self.state,
            )
        }

        async fn select_and_sync(&self) {
            self.change()
                .select(&self.ana, &DriveItemId::new("docs"))
                .await
                .unwrap();
            SyncAccount::new(
                &self.tokens,
                &self.drive,
                &self.fs,
                &self.settings,
                &self.state,
            )
            .execute(
                &self.ana,
                &crate::use_cases::SyncOptions::default(),
                &|_| {},
            )
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn root_alias_selects_only_the_canonical_my_drive_folder() {
        let w = world();
        w.drive.set_personal_root("personal");
        w.change()
            .select(&w.ana, &DriveItemId::new("root"))
            .await
            .unwrap();
        w.change()
            .deselect(&w.ana, &DriveItemId::new("personal"), LocalCopies::Remove)
            .unwrap();
        w.change()
            .select(&w.ana, &DriveItemId::new("root"))
            .await
            .unwrap();
        let settings = w.settings.load().unwrap();
        assert!(settings.is_selected(&w.ana.id, &DriveItemId::new("personal")));
        assert!(!settings.is_selected(&w.ana.id, &DriveItemId::new("root")));
        assert!(w.drive.requests().is_empty());
    }

    #[tokio::test]
    async fn selects_folders_but_not_files() {
        let w = world();
        w.change()
            .select(&w.ana, &DriveItemId::new("docs"))
            .await
            .unwrap();
        assert!(
            w.settings
                .load()
                .unwrap()
                .is_selected(&w.ana.id, &DriveItemId::new("docs"))
        );

        let result = w.change().select(&w.ana, &DriveItemId::new("f")).await;
        assert!(matches!(result, Err(AppError::NotAFolder(_))));
    }

    #[tokio::test]
    async fn stale_deselection_cannot_clean_up_a_retained_mapping() {
        let w = world();
        w.select_and_sync().await;
        let folder = DriveItemId::new("docs");
        w.settings.update(|s| s.deselect(&w.ana.id, &folder));
        let files = w.fs.files_under(DIR);
        let mappings = w.state.items(&w.ana.id).unwrap();
        assert!(!files.is_empty());
        assert!(
            w.change()
                .deselect(&w.ana, &folder, LocalCopies::Remove)
                .is_err()
        );
        assert_eq!(files, w.fs.files_under(DIR));
        assert_eq!(mappings, w.state.items(&w.ana.id).unwrap());
        assert!(w.drive.requests().is_empty());
    }

    #[tokio::test]
    async fn deselect_can_keep_local_copies() {
        let w = world();
        w.select_and_sync().await;

        let report = w
            .change()
            .deselect(&w.ana, &DriveItemId::new("docs"), LocalCopies::Keep)
            .unwrap();

        assert_eq!(report.removed, 0);
        assert_eq!(w.fs.files_under(DIR), ["Docs/Sub/b.txt", "Docs/a.txt"]);
        assert!(w.settings.load().unwrap().selections.is_empty());
        assert!(w.state.items(&w.ana.id).unwrap().is_empty());
    }

    #[tokio::test]
    async fn deselect_can_remove_unchanged_copies_only() {
        let w = world();
        w.select_and_sync().await;
        w.fs.write_local(&format!("{DIR}/Docs/Sub/b.txt"), "my edit");

        let report = w
            .change()
            .deselect(&w.ana, &DriveItemId::new("docs"), LocalCopies::Remove)
            .unwrap();

        assert_eq!(w.fs.files_under(DIR), ["Docs/Sub/b.txt"]);
        assert_eq!(
            report.kept,
            [PathBuf::from(format!("{DIR}/Docs/Sub/b.txt"))]
        );
        // a.txt removed; Docs and Sub still hold the edited file.
        assert_eq!(report.removed, 1);
        let saved = w.state.items(&w.ana.id).unwrap();
        assert_eq!(saved.len(), 1);
        assert!(saved[0].path.ends_with("Sub/b.txt"));
    }

    #[tokio::test]
    async fn removing_everything_removes_the_folders_too() {
        let w = world();
        w.select_and_sync().await;

        let report = w
            .change()
            .deselect(&w.ana, &DriveItemId::new("docs"), LocalCopies::Remove)
            .unwrap();

        assert!(w.fs.files_under(DIR).is_empty());
        assert!(!w.fs.is_dir(&format!("{DIR}/Docs")));
        // a.txt, b.txt, Sub and Docs.
        assert_eq!(report.removed, 4);
    }
}
