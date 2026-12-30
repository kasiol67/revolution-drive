use std::path::{Path, PathBuf};

use revolution_drive_domain::SyncMode;

use crate::ports::{
    AccountRepository, Authenticator, CredentialStore, DriveAccountInfo, DriveService,
    LocalFileSystem, SettingsRepository,
};
use crate::{AppError, TokenProvider};

/// Bind the whole browser flow to the linked accounts at its start.
/// Only the application can pair a pending authorization with its revision.
pub struct PendingLink<P> {
    pending: P,
    revision: crate::ports::AccountRevision,
}

impl<P: crate::ports::PendingAuthorization> crate::ports::PendingAuthorization for PendingLink<P> {
    fn url(&self) -> &str {
        self.pending.url()
    }
}

/// The browser stage can be cancelled without publishing an account.
pub struct VerifiedSignIn {
    revision: crate::ports::AccountRevision,
    info: DriveAccountInfo,
    refresh: crate::ports::RefreshToken,
}
/// A linked account.
#[derive(Debug)]
pub struct AddedAccount {
    pub info: DriveAccountInfo,
    /// How its files are on this computer.
    pub mode: SyncMode,
    /// Its folder, which shows the whole Drive once mounted if streamed.
    pub folder: PathBuf,
}

/// Links a Google account, in two steps so front-ends can show the sign-in
/// URL: [`start`](Self::start), then [`finish`](Self::finish).
///
/// New accounts stream their whole Drive. Adding an account that is already
/// linked refreshes its stored details and credentials, and keeps its mode.
pub struct AddAccount<'a, A, C, D, R, S, F> {
    tokens: &'a TokenProvider<A, C>,
    drive: &'a D,
    accounts: &'a R,
    settings: &'a S,
    fs: &'a F,
}

impl<'a, A, C, D, R, S, F> AddAccount<'a, A, C, D, R, S, F>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
    R: AccountRepository,
    S: SettingsRepository,
    F: LocalFileSystem,
{
    pub fn new(
        tokens: &'a TokenProvider<A, C>,
        drive: &'a D,
        accounts: &'a R,
        settings: &'a S,
        fs: &'a F,
    ) -> Self {
        Self {
            tokens,
            drive,
            accounts,
            settings,
            fs,
        }
    }

    /// The user must then open [`url`](crate::ports::PendingAuthorization::url) to sign in.
    pub async fn start(&self) -> Result<PendingLink<A::Pending>, AppError> {
        self.start_with(self.tokens.auth().start())
            .await
            .map_err(AppError::Auth)
    }

    /// Capture the revision before even opening a selected client profile.
    pub async fn start_with(
        &self,
        request: impl Future<Output = Result<A::Pending, crate::ports::PortError>>,
    ) -> Result<PendingLink<A::Pending>, crate::ports::PortError> {
        let revision = {
            let _guard = self.accounts.begin_change()?;
            self.accounts.revision()?
        };
        Ok(PendingLink {
            revision,
            pending: request.await?,
        })
    }

    /// Waits for the user to sign in, then stores the account and its credentials.
    pub async fn finish(&self, pending: PendingLink<A::Pending>) -> Result<AddedAccount, AppError> {
        let verified = self.verify(pending).await?;
        self.commit(verified).await
    }

    pub async fn verify(
        &self,
        pending: PendingLink<A::Pending>,
    ) -> Result<VerifiedSignIn, AppError> {
        let PendingLink { pending, revision } = pending;
        if !revision() {
            return Err(AppError::Auth(crate::ports::PortError::isolation()));
        }
        let tokens = self
            .tokens
            .auth()
            .finish(pending)
            .await
            .map_err(AppError::Auth)?;
        let info = self
            .drive
            .account_info(&tokens.access)
            .await
            .map_err(AppError::Drive)?;

        Ok(VerifiedSignIn {
            revision,
            info,
            refresh: tokens.refresh,
        })
    }

    /// The UI closes its cancellation dialog before this point.
    pub async fn commit(&self, verified: VerifiedSignIn) -> Result<AddedAccount, AppError> {
        let VerifiedSignIn {
            info,
            refresh,
            revision,
        } = verified;
        let _guard = self.accounts.begin_change().map_err(AppError::Storage)?;
        if !revision() {
            return Err(AppError::Auth(crate::ports::PortError::isolation()));
        }
        let accounts = self.accounts.list().map_err(AppError::Storage)?;
        if !info.account.id.valid()
            || accounts
                .iter()
                .any(|a| a.id != info.account.id && a.email == info.account.email)
        {
            return Err(AppError::Auth(crate::ports::PortError::new(
                "account.ambiguous",
            )));
        }
        let previous = accounts.iter().find(|a| a.id == info.account.id);
        let linked = previous.is_some();
        let mut settings = self.settings.load().map_err(AppError::Storage)?;
        let original = settings.mode(&info.account.id);
        let folder = settings.account_dir(&info.account);
        // A folder left from an earlier link stays mirrored: a mount would
        // hide what is in it (and refuses a folder that is not empty).
        if !linked && self.is_empty_or_missing(&folder) {
            settings.set_mode(&info.account.id, SyncMode::Stream);
        }
        let changed = settings.mode(&info.account.id) != original;
        let restore_mode = || -> Result<(), AppError> {
            if changed {
                let mut latest = self.settings.load().map_err(AppError::Storage)?;
                if latest.mode(&info.account.id) == SyncMode::Stream {
                    latest.set_mode(&info.account.id, original);
                    self.settings.save(&latest).map_err(AppError::Storage)?;
                }
            }
            Ok(())
        };
        if changed {
            self.settings.save(&settings).map_err(AppError::Storage)?;
        }
        if let Err(e) = self.accounts.save(&info.account) {
            restore_mode()?;
            return Err(AppError::Storage(e));
        }

        // The last step is the only credential write. A failed earlier write
        // cannot orphan a new session or replace an existing grant.
        if let Err(e) = self
            .tokens
            .credentials()
            .store(&info.account.id, &refresh)
            .await
        {
            if e.is_committed() {
                self.tokens.forget(&info.account);
                return Err(AppError::Credentials(e));
            }
            match previous {
                Some(old) => self.accounts.save(old),
                None => self.accounts.remove(&info.account.id),
            }
            .map_err(AppError::Storage)?;
            restore_mode()?;
            return Err(AppError::Credentials(e));
        }
        self.tokens.forget(&info.account);
        let mode = settings.mode(&info.account.id);
        Ok(AddedAccount { info, mode, folder })
    }

    /// Unreadable counts as not empty.
    fn is_empty_or_missing(&self, dir: &Path) -> bool {
        match self.fs.metadata(dir) {
            Ok(None) => true,
            Ok(Some(_)) => self
                .fs
                .list_dir(dir)
                .is_ok_and(|entries| entries.is_empty()),
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::{PendingAuthorization, RefreshToken};
    use crate::use_cases::fakes::{
        FakeAuth, FakeDrive, FakeFileSystem, InMemoryAccounts, InMemoryCredentials,
        InMemorySettings, account,
    };

    struct World {
        tokens: TokenProvider<FakeAuth, InMemoryCredentials>,
        drive: FakeDrive,
        accounts: InMemoryAccounts,
        settings: InMemorySettings,
        fs: FakeFileSystem,
    }

    fn world() -> World {
        World {
            tokens: TokenProvider::new(FakeAuth::default(), InMemoryCredentials::default()),
            drive: FakeDrive::new(account("1", "ana@x.com")),
            accounts: InMemoryAccounts::default(),
            settings: InMemorySettings::default(),
            fs: FakeFileSystem::default(),
        }
    }

    impl World {
        async fn add(&self) -> AddedAccount {
            let add = AddAccount::new(
                &self.tokens,
                &self.drive,
                &self.accounts,
                &self.settings,
                &self.fs,
            );
            let pending = add.start().await.unwrap();
            assert_eq!(pending.url(), FakeAuth::URL);
            add.finish(pending).await.unwrap()
        }

        fn mode(&self) -> SyncMode {
            self.settings
                .load()
                .unwrap()
                .mode(&revolution_drive_domain::AccountId::new("1"))
        }
    }

    #[tokio::test]
    async fn pending_and_verified_sign_ins_cannot_undo_disconnect_or_replace_a_new_grant() {
        use crate::use_cases::RemoveAccount;
        use crate::use_cases::fakes::{InMemoryIndex, InMemorySyncState};
        for relink in [false, true] {
            let w = world();
            let add = AddAccount::new(&w.tokens, &w.drive, &w.accounts, &w.settings, &w.fs);
            let initial = add.start().await.unwrap();
            let ana = w.add().await.info.account;
            assert!(add.finish(initial).await.is_err());
            let other = account("2", "other@example.invalid");
            w.accounts.save(&other).unwrap();
            let credentials = w.tokens.credentials();
            let other_grant = RefreshToken::new("other-session");
            credentials.store(&other.id, &other_grant).await.unwrap();
            let pending = add.start().await.unwrap();
            let verified = add.verify(add.start().await.unwrap()).await.unwrap();
            RemoveAccount::new(
                &w.tokens,
                &w.accounts,
                &w.settings,
                &InMemoryIndex::default(),
                &InMemorySyncState::default(),
            )
            .disconnect(&ana)
            .await
            .unwrap();
            let expected = if relink {
                assert_eq!(w.add().await.info.account, ana);
                let newer = RefreshToken::new("new-session");
                credentials.store(&ana.id, &newer).await.unwrap();
                Some(newer)
            } else {
                None
            };
            let settings = w.settings.load().unwrap();
            let accounts = w.accounts.list().unwrap();
            assert!(add.finish(pending).await.is_err());
            assert!(add.commit(verified).await.is_err());
            assert_eq!(credentials.token("1"), expected);
            assert_eq!(credentials.token("2"), Some(other_grant));
            assert_eq!(w.accounts.list().unwrap(), accounts);
            assert_eq!(w.settings.load().unwrap(), settings);
            assert!(w.drive.requests().is_empty());
        }
    }

    #[tokio::test]
    async fn index_failure_after_disconnect_invalidates_pending_sign_in() {
        interrupted_disconnect(false).await;
    }

    #[tokio::test]
    async fn index_failure_after_disconnect_invalidates_verified_sign_in() {
        interrupted_disconnect(true).await;
    }

    async fn interrupted_disconnect(already_verified: bool) {
        use crate::use_cases::RemoveAccount;
        use crate::use_cases::fakes::{InMemoryIndex, InMemorySyncState};
        use std::sync::atomic::Ordering;
        let w = world();
        let add = AddAccount::new(&w.tokens, &w.drive, &w.accounts, &w.settings, &w.fs);
        let ana = w.add().await.info.account;
        let b = account("2", "other@example.invalid");
        w.accounts.save(&b).unwrap();
        let credentials = w.tokens.credentials();
        let other = RefreshToken::new("other-session");
        credentials.store(&b.id, &other).await.unwrap();
        let pending = add.start().await.unwrap();
        let verified = add.verify(add.start().await.unwrap()).await.unwrap();
        let index = InMemoryIndex::default();
        let state = InMemorySyncState::default();
        let remove = RemoveAccount::new(&w.tokens, &w.accounts, &w.settings, &index, &state);
        index.fail.store(true, Ordering::Relaxed);
        assert!(matches!(
            remove.disconnect(&ana).await,
            Err(AppError::Storage(_))
        ));
        assert!(credentials.token("1").is_none());
        let accounts = w.accounts.list().unwrap();
        assert_eq!(accounts, [ana.clone(), b.clone()]);
        let settings = w.settings.load().unwrap();
        let stale = if already_verified {
            add.commit(verified).await
        } else {
            add.finish(pending).await
        };
        assert!(matches!(stale, Err(AppError::Auth(_))));
        assert!(credentials.token("1").is_none());
        assert_eq!(w.accounts.list().unwrap(), accounts);
        assert_eq!(w.settings.load().unwrap(), settings);
        index.fail.store(false, Ordering::Relaxed);
        remove.disconnect(&ana).await.unwrap();
        assert_eq!(w.accounts.list().unwrap(), [b]);
        assert_eq!(w.add().await.info.account, ana);
        assert!(w.tokens.access_token(&ana).await.is_ok());
        assert_eq!(credentials.token("2"), Some(other));
        assert!(w.drive.requests().is_empty());
    }

    #[tokio::test]
    async fn links_account_after_sign_in() {
        let w = world();

        let added = w.add().await;

        assert_eq!(added.info.account, account("1", "ana@x.com"));
        assert_eq!(w.accounts.list().unwrap(), [account("1", "ana@x.com")]);
        assert_eq!(
            w.tokens.credentials().token("1"),
            Some(RefreshToken::new(FakeAuth::REFRESH_TOKEN))
        );
    }

    #[tokio::test]
    async fn new_accounts_stream_their_whole_drive() {
        let w = world();

        let added = w.add().await;

        assert_eq!(added.mode, SyncMode::Stream);
        assert_eq!(w.mode(), SyncMode::Stream);
        assert_eq!(
            added.folder,
            std::path::Path::new("/home/ana/GoogleDrive/account-31")
        );
    }

    #[tokio::test]
    async fn adding_a_linked_account_again_keeps_its_mode() {
        let w = world();
        w.accounts.save(&account("1", "ana@x.com")).unwrap();

        assert_eq!(w.add().await.mode, SyncMode::Mirror);
        assert_eq!(w.mode(), SyncMode::Mirror);
    }

    #[tokio::test]
    async fn a_folder_left_from_an_earlier_link_stays_mirrored() {
        let w = world();
        w.fs.write_local(
            "/home/ana/GoogleDrive/account-31/My Drive/notes.txt",
            "kept",
        );

        assert_eq!(w.add().await.mode, SyncMode::Mirror);
        assert_eq!(w.mode(), SyncMode::Mirror);
    }

    #[tokio::test]
    async fn cancelling_verified_sign_in_or_losing_storage_preserves_metadata() {
        struct Locked<'a>(&'a InMemorySettings, bool);
        impl CredentialStore for Locked<'_> {
            async fn load(
                &self,
                _: &revolution_drive_domain::AccountId,
            ) -> Result<Option<RefreshToken>, crate::ports::PortError> {
                Err(crate::ports::PortError::locked())
            }
            async fn store(
                &self,
                _: &revolution_drive_domain::AccountId,
                _: &RefreshToken,
            ) -> Result<(), crate::ports::PortError> {
                if self.1 {
                    return Err(crate::ports::PortError::durability());
                }
                self.0.update(|settings| {
                    settings.select(
                        &account("2", "b@example.invalid").id,
                        revolution_drive_domain::DriveItemId::new("kept"),
                    );
                });
                Err(crate::ports::PortError::locked())
            }
            async fn delete(
                &self,
                _: &revolution_drive_domain::AccountId,
            ) -> Result<(), crate::ports::PortError> {
                unreachable!()
            }
        }
        let w = world();
        let tokens = TokenProvider::new(FakeAuth::default(), Locked(&w.settings, false));
        let add = AddAccount::new(&tokens, &w.drive, &w.accounts, &w.settings, &w.fs);
        let before = w.settings.load().unwrap();
        let verified = add.verify(add.start().await.unwrap()).await.unwrap();
        drop(verified);
        assert!(w.accounts.list().unwrap().is_empty());
        assert_eq!(w.settings.load().unwrap(), before);
        assert!(matches!(
            add.finish(add.start().await.unwrap()).await,
            Err(AppError::Credentials(_))
        ));
        assert!(w.accounts.list().unwrap().is_empty());
        let mut expected = before;
        expected.select(
            &account("2", "b@example.invalid").id,
            revolution_drive_domain::DriveItemId::new("kept"),
        );
        assert_eq!(w.settings.load().unwrap(), expected);
        let tokens = TokenProvider::new(FakeAuth::default(), Locked(&w.settings, true));
        let add = AddAccount::new(&tokens, &w.drive, &w.accounts, &w.settings, &w.fs);
        assert!(
            matches!(add.finish(add.start().await.unwrap()).await, Err(AppError::Credentials(e)) if e.is_committed())
        );
        assert_eq!(w.accounts.list().unwrap(), [account("1", "ana@x.com")]);
        assert_eq!(w.mode(), SyncMode::Stream);
        assert!(w.drive.requests().is_empty());
    }
}
