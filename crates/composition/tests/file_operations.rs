//! Exercise the real Mirror worker against disk, migrated SQLite and simulated Drive.
use revolution_drive_adapter_config::TomlSettingsRepository;
use revolution_drive_adapter_localfs::Filesystem;
use revolution_drive_adapter_sqlite::SqliteSyncState;
use revolution_drive_application::{
    TokenProvider, ports,
    ports::{DriveService, SettingsRepository, SyncStateStore},
    use_cases::{ChangeSelection, LocalCopies, SyncAccount, SyncOptions, SyncReport},
};
use revolution_drive_domain::{Account, DriveItemId};
use std::{fs, path::PathBuf};
use tempfile::TempDir;

#[path = "../../application/src/use_cases/fakes.rs"]
pub mod fakes;
use fakes::{FakeAuth, FakeDrive, InMemoryCredentials, InMemorySettings, account};

struct Fixture {
    tmp: TempDir,
    owner: Account,
    drive: FakeDrive,
    root: PathBuf,
    settings: TomlSettingsRepository,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let owner = account("A", "a@example.invalid");
        let mut defaults = InMemorySettings::default().load().unwrap();
        defaults.sync_root = tmp.path().join("mirror");
        let root = defaults.account_dir(&owner).join("My Drive/Docs");
        let settings =
            TomlSettingsRepository::new(tmp.path().join("settings.toml"), defaults.clone());
        defaults.select(&owner.id, DriveItemId::new("docs"));
        settings.save(&defaults).unwrap();
        let drive = FakeDrive::new(owner.clone())
            .with_account_guard()
            .with_folder("root", "docs", "Docs")
            .with_content("docs", "sample", "résumé.txt", "first")
            .with_folder("docs", "sub", "Sub")
            .with_content("sub", "child", "inner", "nested");
        Self {
            tmp,
            owner,
            drive,
            root,
            settings,
        }
    }

    fn state(&self) -> SqliteSyncState {
        SqliteSyncState::open(&self.tmp.path().join("state.sqlite3")).unwrap()
    }

    fn tokens(&self) -> TokenProvider<FakeAuth, InMemoryCredentials> {
        TokenProvider::new(
            FakeAuth::scoped(self.owner.id.as_str()),
            InMemoryCredentials::with_token(self.owner.id.as_str(), FakeAuth::REFRESH_TOKEN),
        )
    }

    // Each call drops the worker, token provider, and database connection.
    async fn pass(&self) -> SyncReport {
        self.run(&[]).await
    }

    fn evidence(&self, id: &str) -> (revolution_drive_domain::AccountId, ports::SyncedItem) {
        (
            self.owner.id.clone(),
            self.state()
                .items(&self.owner.id)
                .unwrap()
                .into_iter()
                .find(|i| i.id.as_str() == id)
                .unwrap(),
        )
    }

    async fn run(
        &self,
        confirmed: &[(revolution_drive_domain::AccountId, ports::SyncedItem)],
    ) -> SyncReport {
        let report = SyncAccount::new(
            &self.tokens(),
            &self.drive,
            &Filesystem,
            &self.settings,
            &self.state(),
        )
        .execute_confirmed(&self.owner, &SyncOptions::default(), confirmed, &|_| {})
        .await
        .unwrap();
        assert!(report.failures.is_empty());
        report
    }

    async fn idle(&self) {
        let before = self.drive.requests();
        let report = self.pass().await;
        assert_eq!(
            (
                report.uploaded,
                report.trashed,
                report.moved_in_drive,
                report.downloaded
            ),
            (0, 0, 0, 0)
        );
        assert_eq!(self.drive.requests(), before);
    }

    fn mapped(&self, id: &str) -> PathBuf {
        let item = self
            .state()
            .items(&self.owner.id)
            .unwrap()
            .into_iter()
            .find(|i| i.id.as_str() == id)
            .unwrap();
        self.settings
            .load()
            .unwrap()
            .account_dir(&self.owner)
            .join(item.path)
    }
    fn check(&self, id: &str, name: &str, bytes: &[u8]) {
        assert_eq!(self.root.join(name), self.mapped(id));
        assert_eq!(fs::read(self.root.join(name)).unwrap(), bytes);
        assert_eq!(self.drive.raw(id), bytes);
    }
}

#[tokio::test]
async fn fs01_real_bytes_and_mappings() {
    for (name, data) in [
        ("empty", b"".as_slice()),
        ("binary", b"\0\xff\xfe"),
        ("żółć.txt", "Zażółć".as_bytes()),
    ] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.root.join(name);
        fs::write(&path, data).unwrap();
        assert_eq!(f.pass().await.uploaded, 1);
        let id = f.drive.find("docs", name).unwrap().id;
        f.check(id.as_str(), name, data);
        let edited = [data, b" more"].concat();
        fs::write(path, &edited).unwrap();
        assert_eq!(f.pass().await.uploaded, 1);
        f.check(id.as_str(), name, &edited);
        assert_eq!(
            f.drive.requests(),
            [
                ("A".into(), "create", "docs".into()),
                ("A".into(), "update", id.to_string())
            ]
        );
        f.idle().await;
    }
}

#[tokio::test]
async fn fs02_remote_replay() {
    let f = Fixture::new();
    f.pass().await;
    f.check("sample", "résumé.txt", b"first");
    f.idle().await;
    f.drive.set_content("sample", "revision two");
    f.pass().await;
    f.check("sample", "résumé.txt", b"revision two");
    f.idle().await;
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn fs03_nested_moves() {
    let f = Fixture::new();
    f.pass().await;
    fs::rename(f.root.join("résumé.txt"), f.root.join("Sub/local")).unwrap();
    f.pass().await;
    f.check("sample", "Sub/local", b"first");
    fs::rename(f.root.join("Sub"), f.root.join("Renamed")).unwrap();
    f.pass().await;
    f.check("child", "Renamed/inner", b"nested");
    f.drive.rename("sub", "Remote");
    f.drive.move_to("sample", "docs");
    f.pass().await;
    f.check("sample", "local", b"first");
    f.check("child", "Remote/inner", b"nested");
    assert!(f.drive.requests().iter().all(|(_, op, _)| *op == "move"));
    f.idle().await;
}

#[tokio::test]
async fn fs04_atomic_save() {
    let f = Fixture::new();
    f.pass().await;
    let path = f.root.join("résumé.txt");
    for _ in 0..2 {
        let tmp = f.root.join(".writing");
        fs::write(&tmp, b"new contents").unwrap();
        fs::rename(tmp, &path).unwrap();
        f.pass().await;
        f.check("sample", "résumé.txt", b"new contents");
    }
    fs::File::open(&path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(123))
        .unwrap();
    f.pass().await;
    assert_eq!(
        f.drive.requests(),
        [("A".into(), "update", "sample".into())]
    );
    f.idle().await;
}

#[tokio::test]
async fn tr01_trash_then_restore() {
    let f = Fixture::new();
    f.pass().await;
    let evidence = f.evidence("sample");
    fs::remove_file(f.root.join("résumé.txt")).unwrap();
    assert_eq!(f.run(&[evidence]).await.trashed, 1);
    assert_eq!(f.drive.requests(), [("A".into(), "trash", "sample".into())]);
    f.idle().await;
    let token = f.tokens().access_token(&f.owner).await.unwrap();
    f.drive
        .restore(&token, &DriveItemId::new("sample"))
        .await
        .unwrap();
    f.pass().await;
    f.check("sample", "résumé.txt", b"first");
    f.idle().await;
}

#[tokio::test]
async fn tr02_folder_is_one_mutation() {
    let f = Fixture::new();
    f.pass().await;
    let evidence = f.evidence("sub");
    fs::remove_dir_all(f.root.join("Sub")).unwrap();
    f.run(&[evidence]).await;
    assert_eq!(f.drive.requests(), [("A".into(), "trash", "sub".into())]);
    f.idle().await;
}

#[tokio::test]
async fn ex01_protect_edits_across_reopen() {
    let f = Fixture::new();
    f.pass().await;
    fs::write(f.root.join("résumé.txt"), b"local change").unwrap();
    fs::write(f.root.join("untracked"), b"pending").unwrap();
    let result = ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
        .deselect(&f.owner, &DriveItemId::new("docs"), LocalCopies::Remove)
        .unwrap();
    assert!(result.failures.is_empty());
    assert!(!f.root.join("Sub/inner").exists());
    assert_eq!(
        fs::read(f.root.join("résumé.txt")).unwrap(),
        b"local change"
    );
    assert_eq!(fs::read(f.root.join("untracked")).unwrap(), b"pending");
    assert!(
        f.settings
            .load()
            .unwrap()
            .selection(&f.owner.id)
            .next()
            .is_none()
    );
    assert!(f.drive.requests().is_empty());
    f.idle().await;
    f.idle().await;
    assert_eq!(f.drive.raw("child"), b"nested");
    assert_eq!(f.drive.raw("sample"), b"first");
}

#[tokio::test]
async fn fs09_duplicate_survivors_and_other_account() {
    let mut f = Fixture::new();
    f.drive = f
        .drive
        .with_content("docs", "second", "résumé.txt", "second")
        .with_folder("docs", "other", "Sub");
    let b = account("B", "b@example.invalid");
    let drive_b = FakeDrive::new(b.clone())
        .with_account_guard()
        .with_folder("root", "docs", "Docs")
        .with_content("docs", "sample", "résumé.txt", "private");
    let mut settings = f.settings.load().unwrap();
    settings.select(&b.id, DriveItemId::new("docs"));
    f.settings.save(&settings).unwrap();
    let b_path = settings.account_dir(&b).join("My Drive/Docs/résumé.txt");
    let sync_b = || async {
        let tokens = TokenProvider::new(
            FakeAuth::scoped("B"),
            InMemoryCredentials::with_token("B", FakeAuth::REFRESH_TOKEN),
        );
        let state = SqliteSyncState::open(&f.tmp.path().join("state.sqlite3")).unwrap();
        let report = SyncAccount::new(&tokens, &drive_b, &Filesystem, &f.settings, &state)
            .execute(&b, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert!(report.failures.is_empty());
    };
    f.pass().await;
    let survivor = f.mapped("second");
    let folder = f.mapped("other");
    assert_ne!(survivor, f.mapped("sample"));
    assert_ne!(folder, f.mapped("sub"));
    let evidence = f.evidence("sample");
    fs::remove_file(f.mapped("sample")).unwrap();
    sync_b().await;
    f.run(&[evidence]).await;
    assert_eq!(f.drive.requests(), [("A".into(), "trash", "sample".into())]);
    f.drive = f.drive.with_content("docs", "third", "résumé.txt", "third");
    f.pass().await;
    f.idle().await;
    sync_b().await;
    assert_eq!(f.mapped("second"), survivor);
    assert_eq!(f.mapped("other"), folder);
    assert_ne!(f.mapped("third"), survivor);
    assert_eq!(fs::read(survivor).unwrap(), b"second");
    assert_eq!(fs::read(f.mapped("third")).unwrap(), b"third");
    assert_eq!(fs::read(b_path).unwrap(), b"private");
    assert!(drive_b.requests().is_empty());
}

#[tokio::test]
async fn ex01_equal_size_and_timestamp_do_not_prove_clean_content() {
    let f = Fixture::new();
    f.pass().await;
    let path = f.mapped("sample");
    let time = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, b"other").unwrap();
    fs::File::open(&path).unwrap().set_modified(time).unwrap();
    let result = ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
        .deselect(&f.owner, &DriveItemId::new("docs"), LocalCopies::Remove)
        .unwrap();
    assert!(result.kept.contains(&path));
    assert_eq!(fs::read(path).unwrap(), b"other");
    assert_eq!(f.drive.raw("sample"), b"first");
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn tr05_foreign_confirmation_and_symlink_are_not_deletions() {
    let f = Fixture::new();
    f.pass().await;
    let mut evidence = f.evidence("sample");
    evidence.0 = revolution_drive_domain::AccountId::new("B");
    let file = f.mapped("sample");
    fs::remove_file(&file).unwrap();
    assert_eq!(f.run(&[evidence]).await.conflicts.len(), 1);
    let sentinel = f.tmp.path().join("sentinel");
    fs::write(&sentinel, b"untouched").unwrap();
    std::os::unix::fs::symlink(&sentinel, &file).unwrap();
    assert_eq!(f.pass().await.conflicts.len(), 1);
    assert_eq!(f.mapped("sample"), file);
    assert_eq!(fs::read(&sentinel).unwrap(), b"untouched");
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn ex04_remote_removal_preserves_local_edit_and_identity() {
    for (excluded, selected) in [(true, "docs"), (true, "root"), (false, "docs")] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.mapped("sample");
        let timestamp = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, b"other").unwrap();
        fs::File::open(&path)
            .unwrap()
            .set_modified(timestamp)
            .unwrap();
        let docs = DriveItemId::new("docs");
        if excluded {
            let report =
                ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
                    .deselect(&f.owner, &docs, LocalCopies::Remove)
                    .unwrap();
            assert!(report.kept.contains(&path));
            assert!(report.failures.is_empty());
            f.idle().await;
        }
        f.drive.remove("sample");
        for _ in 0..2 {
            if excluded {
                ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
                    .select(&f.owner, &DriveItemId::new(selected))
                    .await
                    .unwrap();
            }
            let report = f.pass().await;
            assert!(report.conflicts.iter().any(|c| c.path == path
                && c.reason
                    == revolution_drive_application::use_cases::ConflictReason::RemoteDeletion));
            assert_eq!(f.mapped("sample"), path);
            assert_eq!(fs::read(&path).unwrap(), b"other");
            assert!(f.drive.find("docs", "résumé.txt").is_none());
            assert!(f.drive.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn ex01_replaced_entries_survive_cleanup() {
    let f = Fixture::new();
    f.pass().await;
    let path = f.mapped("sample");
    let time = fs::metadata(&path).unwrap().modified().unwrap();
    fs::rename(&path, f.tmp.path().join("old")).unwrap();
    fs::write(&path, b"first").unwrap();
    fs::File::open(&path).unwrap().set_modified(time).unwrap();
    let sub = f.root.join("Sub");
    fs::rename(&sub, f.tmp.path().join("original")).unwrap();
    fs::create_dir(&sub).unwrap();
    let report = ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
        .deselect(&f.owner, &DriveItemId::new("docs"), LocalCopies::Remove)
        .unwrap();
    assert!(report.kept.contains(&path) && report.kept.contains(&sub));
    assert!(report.failures.is_empty());
    assert_eq!(fs::read(&path).unwrap(), b"first");
    assert!(sub.is_dir());
    f.idle().await;
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn fs08_remote_update_never_traverses_a_replaced_parent() {
    let f = Fixture::new();
    f.pass().await;
    let sub = f.root.join("Sub");
    let outside = f.tmp.path().join("outside");
    fs::rename(&sub, f.tmp.path().join("safe")).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("inner"), b"sentinel").unwrap();
    std::os::unix::fs::symlink(&outside, &sub).unwrap();
    f.drive.set_content("child", "remote edit");
    for _ in 0..2 {
        let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert!(!report.failures.is_empty() || !report.conflicts.is_empty());
        assert_eq!(fs::read(outside.join("inner")).unwrap(), b"sentinel");
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
        assert!(f.drive.requests().is_empty());
        assert_eq!(f.drive.raw("child"), b"remote edit");
        assert_eq!(f.mapped("child"), sub.join("inner"));
    }
}

#[tokio::test]
async fn cf01_reselection_never_overwrites_or_uploads_divergent_edits() {
    for identical_timestamp in [true, false] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.mapped("sample");
        let timestamp = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(
            &path,
            if identical_timestamp {
                b"other".as_slice()
            } else {
                b"local edit"
            },
        )
        .unwrap();
        if identical_timestamp {
            fs::File::open(&path)
                .unwrap()
                .set_modified(timestamp)
                .unwrap();
        }
        let bytes = fs::read(&path).unwrap();
        let docs = DriveItemId::new("docs");
        let report =
            ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
                .deselect(&f.owner, &docs, LocalCopies::Remove)
                .unwrap();
        assert!(report.kept.contains(&path));
        f.idle().await;
        f.drive.set_content("sample", "remote edit");
        ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
            .select(&f.owner, &docs)
            .await
            .unwrap();
        for _ in 0..2 {
            let report = f.pass().await;
            assert!(report.conflicts.iter().any(|c| c.path == path
                && c.reason
                    == revolution_drive_application::use_cases::ConflictReason::LocalVersion));
            assert_eq!(f.mapped("sample"), path);
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert_eq!(f.drive.raw("sample"), b"remote edit");
            assert!(f.drive.requests().is_empty());
            f.check("child", "Sub/inner", b"nested");
        }
    }
}

#[tokio::test]
async fn gd05_ordinary_office_file_does_not_replace_native_document() {
    let mut f = Fixture::new();
    f.drive = f
        .drive
        .with_item(
            "docs",
            "native",
            "Report",
            revolution_drive_domain::ItemKind::GoogleDoc {
                url: "https://example.invalid/mock/doc".into(),
            },
        )
        .with_content("docs", "office", "Report.docx", "ordinary");
    f.pass().await;
    let shortcut = f.mapped("native");
    let bytes = fs::read(&shortcut).unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("https://example.invalid/mock/doc"));
    fs::write(f.mapped("office"), b"edited ordinary file").unwrap();
    assert_eq!(f.pass().await.uploaded, 1);
    f.check("office", "Report.docx", b"edited ordinary file");
    assert_eq!(fs::read(f.mapped("native")).unwrap(), bytes);
    assert_eq!(
        f.drive.requests(),
        [("A".into(), "update", "office".into())]
    );
    f.idle().await;
}

#[tokio::test]
async fn lc07_replay_actions_under_two_languages() {
    let mut traces = Vec::new();
    let mut labels = Vec::new();
    for lang in ["pl", "en-US"] {
        let mut f = Fixture::new();
        f.drive = f
            .drive
            .with_content("docs", "duplicate", "résumé.txt", "other");
        f.pass().await;
        let sample = f.mapped("sample");
        let other = f.mapped("duplicate");
        let before = f.state().items(&f.owner.id).unwrap();
        let loc = revolution_drive_i18n::Localizer::new(lang);
        let mut after = f.state().items(&f.owner.id).unwrap();
        after.sort_by_key(|s| s.id.clone());
        let mut sorted = before;
        sorted.sort_by_key(|s| s.id.clone());
        assert_eq!(sorted, after);
        assert!(f.drive.requests().is_empty());
        let evidence = f.evidence("sample");
        fs::remove_file(&sample).unwrap();
        let report = f.pass().await;
        let conflict = report.conflicts.first().unwrap();
        labels.push(loc.conflict_reason(conflict.reason));
        assert!(f.drive.requests().is_empty());
        assert_eq!(f.run(&[evidence]).await.trashed, 1);
        assert_eq!(f.mapped("duplicate"), other);
        assert_eq!(fs::read(other).unwrap(), b"other");
        let report =
            ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
                .deselect(&f.owner, &DriveItemId::new("docs"), LocalCopies::Remove)
                .unwrap();
        assert!(report.failures.is_empty());
        f.idle().await;
        assert_eq!(f.drive.requests(), [("A".into(), "trash", "sample".into())]);
        traces.push(f.drive.requests());
    }
    assert_eq!(traces[0], traces[1]);
    assert_ne!(labels[0], labels[1]);
}

struct LockedStore;

impl ports::CredentialStore for LockedStore {
    async fn store(
        &self,
        _: &revolution_drive_domain::AccountId,
        _: &ports::RefreshToken,
    ) -> Result<(), ports::PortError> {
        Err(ports::PortError::new("fixture.locked"))
    }
    async fn load(
        &self,
        _: &revolution_drive_domain::AccountId,
    ) -> Result<Option<ports::RefreshToken>, ports::PortError> {
        Err(ports::PortError::new("fixture.locked"))
    }
    async fn delete(&self, _: &revolution_drive_domain::AccountId) -> Result<(), ports::PortError> {
        Err(ports::PortError::new("fixture.locked"))
    }
}

#[tokio::test]
async fn au04_locked_store_blocks_reopened_worker_without_refresh_or_fallback() {
    let f = Fixture::new();
    f.pass().await;
    fs::write(f.mapped("sample"), b"pending").unwrap();
    for _ in 0..2 {
        let tokens = TokenProvider::new(FakeAuth::scoped("A"), LockedStore);
        let outcome = SyncAccount::new(&tokens, &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await;
        assert!(matches!(
            outcome,
            Err(revolution_drive_application::AppError::Credentials(_))
        ));
        assert_eq!(tokens.auth().refresh_count(), 0);
        assert!(f.drive.requests().is_empty());
        assert_eq!(fs::read(f.mapped("sample")).unwrap(), b"pending");
        assert_eq!(f.drive.raw("sample"), b"first");
    }
}

#[tokio::test]
async fn tr02_moved_in_child_invalidates_folder_confirmation() {
    let f = Fixture::new();
    f.pass().await;
    let evidence = f.evidence("sub");
    fs::remove_dir_all(f.root.join("Sub")).unwrap();
    f.drive.move_to("sample", "sub");
    let report = f.run(std::slice::from_ref(&evidence)).await;
    assert!(
        report
            .conflicts
            .iter()
            .any(|conflict| conflict.path == f.root.join("Sub"))
    );
    assert_eq!(report.trashed, 0);
    f.check("sample", "Sub/résumé.txt", b"first");
    f.check("child", "Sub/inner", b"nested");
    f.run(&[evidence]).await;
    f.idle().await;
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn ex04_renamed_edit_is_not_a_new_upload() {
    for selected in ["docs", "root"] {
        for (atomic, before) in [(false, false), (true, false), (false, true), (true, true)] {
            let f = Fixture::new();
            f.pass().await;
            let path = f.mapped("sample");
            if atomic {
                let incoming = f.root.join("incoming");
                fs::write(&incoming, b"longer local edit").unwrap();
                fs::rename(incoming, &path).unwrap();
            } else {
                fs::write(&path, b"longer local edit").unwrap();
            }
            let docs = DriveItemId::new("docs");
            let renamed = f.root.join("changed name.txt");
            if before {
                fs::rename(&path, &renamed).unwrap();
            }
            let report =
                ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
                    .deselect(&f.owner, &docs, LocalCopies::Remove)
                    .unwrap();
            assert!(report.failures.is_empty());
            if !before {
                assert!(report.kept.contains(&path));
                fs::rename(&path, &renamed).unwrap();
            }
            assert_eq!(f.mapped("sample"), path);
            f.drive.remove("sample");
            f.idle().await;
            for _ in 0..2 {
                ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
                    .select(&f.owner, &DriveItemId::new(selected))
                    .await
                    .unwrap();
                let report = f.pass().await;
                assert!(report.conflicts.iter().any(|c| {
                    c.path == renamed
                && c.reason
                    == revolution_drive_application::use_cases::ConflictReason::RemoteDeletion
                }));
                assert_eq!(fs::read(&renamed).unwrap(), b"longer local edit");
                assert_eq!(f.mapped("sample"), path);
                assert!(f.drive.find("docs", "changed name.txt").is_none());
                assert!(f.drive.requests().is_empty());
            }
        }
    }
}
#[tokio::test]
async fn tr02_skipped_shortcut_prevents_trashing_its_parent() {
    let mut f = Fixture::new();
    f.pass().await;
    let evidence = f.evidence("sub");
    fs::remove_dir_all(f.root.join("Sub")).unwrap();
    f.drive = f.drive.with_item(
        "sub",
        "shortcut",
        "/new shortcut",
        revolution_drive_domain::ItemKind::Shortcut,
    );
    for _ in 0..2 {
        let report = f.run(std::slice::from_ref(&evidence)).await;
        assert_eq!(report.trashed, 0);
        assert!(
            report
                .conflicts
                .iter()
                .any(|c| c.path == f.root.join("Sub"))
        );
        assert!(f.drive.has("shortcut") && f.drive.has("sub") && f.drive.has("child"));
        assert_eq!(f.mapped("child"), f.root.join("Sub/inner"));
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn ex01_an_edited_shortcut_never_becomes_a_cleanup_baseline() {
    let mut f = Fixture::new();
    f.drive = f.drive.with_item(
        "docs",
        "native",
        "Report",
        revolution_drive_domain::ItemKind::GoogleDoc {
            url: "https://example.invalid/mock/doc".into(),
        },
    );
    f.pass().await;
    let original = f.mapped("native");
    let prior = f.evidence("native");
    let time = fs::metadata(&original).unwrap().modified().unwrap();
    let mut edit = fs::read(&original).unwrap();
    edit[0] = b'!';
    fs::write(&original, &edit).unwrap();
    fs::File::open(&original)
        .unwrap()
        .set_modified(time)
        .unwrap();
    let path = f.root.join("Renamed.html");
    fs::rename(original, &path).unwrap();
    for _ in 0..2 {
        let report = f.pass().await;
        assert!(report.conflicts.iter().any(|c| c.path == path));
        assert_eq!(f.evidence("native"), prior);
        assert!(f.drive.requests().is_empty());
    }
    let report = ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
        .deselect(&f.owner, &DriveItemId::new("docs"), LocalCopies::Remove)
        .unwrap();
    assert!(report.failures.is_empty());
    assert_eq!(fs::read(&path).unwrap(), edit);
    let mut unresolved = prior;
    unresolved.1.local_inode = 0;
    assert_eq!(f.evidence("native"), unresolved);
    f.idle().await;
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn ex04_renamed_edit_and_unrelated_replacement_are_both_held() {
    for selected in ["docs", "root"] {
        for remote_removed in [true, false] {
            for atomic in [true, false] {
                let f = Fixture::new();
                f.pass().await;
                let path = f.mapped("sample");
                let renamed = f.root.join("renamed edit.txt");
                if atomic {
                    let tmp = f.root.join("atomic");
                    fs::write(&tmp, b"new user data").unwrap();
                    fs::rename(tmp, &path).unwrap();
                } else {
                    fs::write(&path, b"new user data").unwrap();
                }
                let docs = DriveItemId::new("docs");
                let report = ChangeSelection::new(
                    &f.tokens(),
                    &f.drive,
                    &f.settings,
                    &Filesystem,
                    &f.state(),
                )
                .deselect(&f.owner, &docs, LocalCopies::Remove)
                .unwrap();
                assert!(report.kept.contains(&path));
                fs::rename(&path, &renamed).unwrap();
                fs::write(&path, b"unrelated").unwrap();
                if remote_removed {
                    f.drive.remove("sample");
                }
                f.idle().await;
                for _ in 0..2 {
                    ChangeSelection::new(
                        &f.tokens(),
                        &f.drive,
                        &f.settings,
                        &Filesystem,
                        &f.state(),
                    )
                    .select(&f.owner, &DriveItemId::new(selected))
                    .await
                    .unwrap();
                    let report = f.pass().await;
                    for location in [&path, &renamed] {
                        assert!(report.conflicts.iter().any(|c| &c.path == location));
                    }
                    assert_eq!(f.mapped("sample"), path);
                    assert_eq!(fs::read(&renamed).unwrap(), b"new user data");
                    assert_eq!(fs::read(&path).unwrap(), b"unrelated");
                    assert_eq!(f.drive.has("sample"), !remote_removed);
                    if !remote_removed {
                        assert_eq!(f.drive.raw("sample"), b"first");
                    }
                    assert!(f.drive.requests().is_empty());
                }
            }
        }
    }
}

#[tokio::test]
async fn ex03_matching_metadata_alone_never_rebinds_a_replacement() {
    for identical in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.mapped("sample");
        let timestamp = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, b"pending local bytes").unwrap();
        let docs = DriveItemId::new("docs");
        let report =
            ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
                .deselect(&f.owner, &docs, LocalCopies::Remove)
                .unwrap();
        assert!(report.kept.contains(&path));
        // The retained file keeps its directory alive, but the folder
        // mapping must be rebuilt. A directory cannot be a competing file.
        assert!(f.root.is_dir());
        assert!(
            !f.state()
                .items(&f.owner.id)
                .unwrap()
                .iter()
                .any(|row| row.id == docs)
        );
        let outside = f.tmp.path().join("not selected");
        fs::rename(&path, &outside).unwrap();
        fs::write(&path, if identical { b"first" } else { b"other" }).unwrap();
        fs::File::open(&path)
            .unwrap()
            .set_modified(timestamp)
            .unwrap();
        ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
            .select(&f.owner, &docs)
            .await
            .unwrap();
        for _ in 0..2 {
            let report = f.pass().await;
            assert_eq!(report.conflicts.iter().any(|c| c.path == path), !identical);
            assert_eq!(f.evidence("sample").1.local_inode == 0, !identical);
            assert!(f.drive.requests().is_empty());
        }
        fs::write(&path, b"subsequent edit").unwrap();
        f.pass().await;
        if identical {
            assert_eq!(
                f.drive.requests(),
                [("A".into(), "update", "sample".into())]
            );
            assert_eq!(f.drive.raw("sample"), b"subsequent edit");
        } else {
            assert!(f.drive.requests().is_empty());
            assert_eq!(f.drive.raw("sample"), b"first");
        }
        f.idle().await;
        assert_eq!(fs::read(&outside).unwrap(), b"pending local bytes");
        assert_eq!(fs::read(&path).unwrap(), b"subsequent edit");
    }
}

#[tokio::test]
async fn ex03_remote_rename_does_not_authorize_an_unrelated_local_file() {
    let f = Fixture::new();
    f.pass().await;
    let path = f.mapped("sample");
    fs::write(&path, b"pending local bytes").unwrap();
    let docs = DriveItemId::new("docs");
    ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
        .deselect(&f.owner, &docs, LocalCopies::Remove)
        .unwrap();
    let outside = f.tmp.path().join("not selected");
    fs::rename(&path, &outside).unwrap();
    fs::write(&path, b"unrelated").unwrap();
    f.drive.rename("sample", "cloud rename.txt");
    for _ in 0..2 {
        ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
            .select(&f.owner, &docs)
            .await
            .unwrap();
        let report = f.pass().await;
        assert!(report.conflicts.iter().any(|c| c.path == path));
        assert_eq!(f.mapped("sample"), path);
        assert_eq!(f.evidence("sample").1.local_inode, 0);
        assert_eq!(fs::read(&path).unwrap(), b"unrelated");
        assert_eq!(fs::read(&outside).unwrap(), b"pending local bytes");
        assert_eq!(f.drive.raw("sample"), b"first");
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn ex03_cleanup_error_revokes_write_authority_before_reselection() {
    let f = Fixture::new();
    f.pass().await;
    let path = f.mapped("sample");
    let other = f.tmp.path().join("outside");
    fs::rename(&path, &other).unwrap();
    std::os::unix::fs::symlink(&other, &path).unwrap();
    let docs = DriveItemId::new("docs");
    let report = ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
        .deselect(&f.owner, &docs, LocalCopies::Remove)
        .unwrap();
    assert!(report.failures.iter().any(|(p, _)| p == &path));
    assert_eq!(f.evidence("sample").1.local_inode, 0);
    fs::remove_file(&path).unwrap();
    fs::write(&path, b"unrelated longer file").unwrap();
    f.idle().await;
    ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
        .select(&f.owner, &docs)
        .await
        .unwrap();
    for _ in 0..2 {
        let report = f.pass().await;
        assert!(report.conflicts.iter().any(|c| c.path == path));
        assert_eq!(f.evidence("sample").1.local_inode, 0);
        assert!(f.drive.requests().is_empty());
        assert_eq!(fs::read(&other).unwrap(), b"first");
        assert_eq!(fs::read(&path).unwrap(), b"unrelated longer file");
        assert_eq!(f.drive.raw("sample"), b"first");
    }
}

#[tokio::test]
async fn tr02_moved_out_child_blocks_parent_trash_and_new_upload() {
    for (replace, occupied) in [(false, false), (true, false), (false, true), (true, true)] {
        let f = Fixture::new();
        f.pass().await;
        let folder = f.evidence("sub");
        let child = f.evidence("child");
        let source = f.mapped("child");
        let other = f.evidence("sample");
        let moved = if occupied {
            f.mapped("sample")
        } else {
            f.root.join("promoted")
        };
        fs::rename(&source, &moved).unwrap();
        if replace {
            let swap = f.root.join("swap");
            fs::write(&swap, b"edited").unwrap();
            fs::rename(swap, &moved).unwrap();
        }
        fs::remove_dir(f.root.join("Sub")).unwrap();
        for _ in 0..2 {
            let report = f.run(std::slice::from_ref(&folder)).await;
            assert!(
                report
                    .conflicts
                    .iter()
                    .any(|c| c.path == f.root.join("Sub"))
            );
            assert_eq!(report.trashed, 0);
            assert!(f.drive.requests().is_empty());
            assert!(f.drive.has("sub"));
            assert_eq!(f.drive.raw("child"), b"nested");
            assert_eq!(f.drive.raw("sample"), b"first");
            assert_eq!(f.evidence("sample"), other);
            assert_eq!(f.evidence("child"), child);
            assert_eq!(f.evidence("sub"), folder);
            assert_eq!(
                fs::read(&moved).unwrap(),
                if replace { b"edited" } else { b"nested" }
            );
        }
    }
}

#[tokio::test]
async fn ex04_narrow_selection_preserves_a_renamed_edit() {
    for removed in [true, false] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.mapped("sample");
        let renamed = f.root.join("Sub/changed.txt");
        fs::write(&path, b"pending edit").unwrap();
        fs::rename(&path, &renamed).unwrap();
        let docs = DriveItemId::new("docs");
        let cleanup =
            ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
                .deselect(&f.owner, &docs, LocalCopies::Remove)
                .unwrap();
        assert!(cleanup.failures.is_empty());
        let retained = f.evidence("sample");
        if removed {
            f.drive.remove("sample");
        }
        for _ in 0..2 {
            ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
                .select(&f.owner, &DriveItemId::new("sub"))
                .await
                .unwrap();
            let report = f.pass().await;
            // A narrower scan cannot tell whether the old remote ID exists.
            assert!(report.conflicts.iter().any(|c| c.path == renamed));
            assert_eq!(f.evidence("sample"), retained);
            assert_eq!(fs::read(&renamed).unwrap(), b"pending edit");
            assert_eq!(f.drive.has("sample"), !removed);
            assert!(f.drive.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn ex04_empty_narrow_scan_does_not_forget_a_moved_edit() {
    let f = Fixture::new();
    f.pass().await;
    let path = f.mapped("child");
    let promoted = f.root.join("promoted");
    fs::write(&path, b"unsent").unwrap();
    let docs = DriveItemId::new("docs");
    let cleanup = ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
        .deselect(&f.owner, &docs, LocalCopies::Remove)
        .unwrap();
    assert!(cleanup.kept.contains(&path));
    let retained = f.evidence("child");
    fs::rename(&path, &promoted).unwrap();
    f.drive.remove("child");
    for selected in ["sub", "docs"] {
        ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
            .select(&f.owner, &DriveItemId::new(selected))
            .await
            .unwrap();
        for _ in 0..2 {
            let report = f.pass().await;
            assert!(!report.conflicts.is_empty());
            assert_eq!(f.evidence("child"), retained);
            assert_eq!(fs::read(&promoted).unwrap(), b"unsent");
            assert!(!f.drive.has("child"));
            assert!(f.drive.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn ex04_recreated_path_cannot_authorize_another_id() {
    for removed in [true, false] {
        let f = Fixture::new();
        f.pass().await;
        let old = f.mapped("child");
        fs::write(&old, b"unsent change").unwrap();
        let docs = DriveItemId::new("docs");
        let cleanup =
            ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
                .deselect(&f.owner, &docs, LocalCopies::Remove)
                .unwrap();
        assert!(cleanup.kept.contains(&old));
        let retained = f.evidence("child");
        if removed {
            f.drive.remove("child");
        }
        ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
            .select(&f.owner, &docs)
            .await
            .unwrap();
        f.pass().await;
        let sample = f.evidence("sample");
        let occupied = f.mapped("sample");
        fs::rename(&old, &occupied).unwrap();
        fs::write(&old, b"unrelated").unwrap();
        for _ in 0..2 {
            let report = f.pass().await;
            for path in [&old, &occupied] {
                assert!(report.conflicts.iter().any(|c| &c.path == path));
            }
            assert_eq!(f.evidence("child"), retained);
            assert_eq!(f.evidence("sample"), sample);
            assert_eq!(fs::read(&old).unwrap(), b"unrelated");
            assert_eq!(fs::read(&occupied).unwrap(), b"unsent change");
            assert_eq!(f.drive.raw("sample"), b"first");
            assert_eq!(f.drive.has("child"), !removed);
            assert!(f.drive.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn fs03_occupied_move_is_neither_a_deletion_nor_an_update() {
    use std::os::unix::fs::MetadataExt;
    for (replace, recreate, reuse) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, true, false),
        (true, true, true),
    ] {
        let f = Fixture::new();
        f.pass().await;
        let source = f.mapped("child");
        let destination = f.mapped("sample");
        let child = f.evidence("child");
        let sample = f.evidence("sample");
        let original = f.tmp.path().join("original");
        if reuse {
            fs::hard_link(&source, &original).unwrap();
        }
        if replace {
            // Save through a new inode before replacing the destination.
            let swap = f.root.join("incoming");
            fs::write(&swap, b"edited").unwrap();
            fs::rename(swap, &source).unwrap();
        }
        fs::rename(&source, &destination).unwrap();
        if reuse {
            fs::rename(original, &source).unwrap();
            assert_eq!(fs::metadata(&source).unwrap().ino(), child.1.local_inode);
        }
        if recreate {
            fs::write(&source, b"different item").unwrap();
        }
        for confirmations in [&[][..], std::slice::from_ref(&child)] {
            let report = f.run(confirmations).await;
            for location in [&source, &destination] {
                assert!(report.conflicts.iter().any(|c| &c.path == location));
            }
            assert!(f.drive.requests().is_empty());
            assert_eq!(f.evidence("child"), child);
            assert_eq!(f.evidence("sample"), sample);
            assert_eq!(f.drive.raw("child"), b"nested");
            assert_eq!(f.drive.raw("sample"), b"first");
            assert_eq!(
                fs::read(&destination).unwrap(),
                if replace { b"edited" } else { b"nested" }
            );
            if recreate {
                assert_eq!(fs::read(&source).unwrap(), b"different item");
            } else {
                assert!(!source.exists());
            }
        }
    }
}

#[tokio::test]
async fn fs03_atomic_save_then_unmapped_move_keeps_the_source() {
    for confirmed in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        let evidence = f.evidence("child");
        let source = f.mapped("child");
        let destination = f.root.join("new");
        let tmp = f.root.join("swap");
        fs::write(&tmp, b"edited").unwrap();
        fs::rename(tmp, &source).unwrap();
        fs::rename(&source, &destination).unwrap();
        let proofs = if confirmed {
            std::slice::from_ref(&evidence)
        } else {
            &[]
        };
        for _ in 0..2 {
            let report = f.run(proofs).await;
            assert!(report.conflicts.iter().any(|c| c.path == destination));
            assert_eq!(f.evidence("child"), evidence);
            assert_eq!(f.drive.raw("child"), b"nested");
            assert_eq!(fs::read(&destination).unwrap(), b"edited");
            assert!(!source.exists());
            assert!(f.drive.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn fs03_cross_root_move_and_replacement_preserve_the_original_id() {
    use std::os::unix::fs::MetadataExt;
    for (atomic, reuse, collision, recreate) in [
        (false, false, false, true),
        (true, false, false, true),
        (true, true, false, true),
        (true, true, true, true),
        (false, false, true, true),
        (false, false, true, false),
        (true, false, true, false),
    ] {
        let mut f = Fixture::new();
        f.drive = f.drive.with_folder("root", "other", "Other");
        ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
            .select(&f.owner, &DriveItemId::new("other"))
            .await
            .unwrap();
        f.pass().await;
        let evidence = f.evidence("sample");
        let source = f.mapped("sample");
        let destination = f.mapped("other").join("moved");
        // Retain a link outside the scan so the old inode can be restored
        // deterministically without relying on the filesystem's allocator.
        let original = f.tmp.path().join("original");
        if reuse {
            fs::hard_link(&source, &original).unwrap();
        }
        if atomic {
            let swap = f.root.join("incoming");
            fs::write(&swap, b"saved").unwrap();
            fs::rename(swap, &source).unwrap();
        }
        fs::rename(&source, &destination).unwrap();
        if reuse {
            fs::rename(original, &source).unwrap();
            assert_eq!(fs::metadata(&source).unwrap().ino(), evidence.1.local_inode);
        }
        if recreate {
            fs::write(&source, b"different item").unwrap();
        }
        if collision {
            f.drive = f.drive.with_content("other", "incoming", "moved", "remote");
        }
        for proofs in [&[][..], std::slice::from_ref(&evidence)] {
            let report = f.run(proofs).await;
            for location in [&source, &destination] {
                assert!(report.conflicts.iter().any(|c| &c.path == location));
            }
            assert!(f.drive.requests().is_empty());
            assert_eq!(f.evidence("sample"), evidence);
            assert_eq!(f.drive.raw("sample"), b"first");
            if recreate {
                assert_eq!(fs::read(&source).unwrap(), b"different item");
            } else {
                assert!(!source.exists());
            }
            if collision {
                assert_eq!(f.drive.raw("incoming"), b"remote");
                assert!(
                    !f.state()
                        .items(&f.owner.id)
                        .unwrap()
                        .iter()
                        .any(|row| row.id.as_str() == "incoming")
                );
            }
            assert_eq!(
                fs::read(&destination).unwrap(),
                if atomic { b"saved" } else { b"first" }
            );
        }
    }
}

#[tokio::test]
async fn fs04_equal_metadata_replacement_verifies_bytes_before_rebinding() {
    use std::os::unix::fs::MetadataExt;
    for identical in [true, false] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.mapped("sample");
        let before = fs::metadata(&path).unwrap();
        let tmp = f.root.join(".writing");
        let bytes = if identical { b"first" } else { b"other" };
        fs::write(&tmp, bytes).unwrap();
        fs::File::open(&tmp)
            .unwrap()
            .set_modified(before.modified().unwrap())
            .unwrap();
        fs::rename(&tmp, &path).unwrap();
        let after = fs::metadata(&path).unwrap();
        assert_ne!(before.ino(), after.ino());
        assert_eq!(before.modified().unwrap(), after.modified().unwrap());
        assert_eq!(before.len(), after.len());
        let report = f.pass().await;
        assert!(report.conflicts.is_empty());
        assert_eq!(f.evidence("sample").1.local_inode, after.ino());
        assert_eq!(f.drive.raw("sample"), bytes);
        if identical {
            assert!(f.drive.requests().is_empty());
        } else {
            assert_eq!(
                f.drive.requests(),
                [("A".into(), "update", "sample".into())]
            );
        }
        let requests = f.drive.requests();
        f.drive.set_content("sample", "remote update");
        let report = f.pass().await;
        assert!(report.conflicts.is_empty());
        assert_eq!(report.downloaded, 1);
        f.check("sample", "résumé.txt", b"remote update");
        f.idle().await;
        assert_eq!(f.drive.requests(), requests);
    }
}

#[tokio::test]
async fn fs04_missing_remote_digest_defers_the_replacement() {
    for bytes in [b"first", b"other"] {
        let mut f = Fixture::new();
        // Keep the fake media bytes but model a listing with no checksum.
        f.drive = f.drive.with_item(
            "docs",
            "sample",
            "résumé.txt",
            revolution_drive_domain::ItemKind::File { size: 5, md5: None },
        );
        f.pass().await;
        let prior = f.evidence("sample");
        let path = f.mapped("sample");
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        let tmp = f.root.join(".writing");
        fs::write(&tmp, bytes).unwrap();
        fs::File::open(&tmp).unwrap().set_modified(time).unwrap();
        fs::rename(tmp, &path).unwrap();
        for _ in 0..2 {
            let report = f.pass().await;
            assert!(report.conflicts.iter().any(|c| c.path == path));
            assert_eq!(f.evidence("sample"), prior);
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert_eq!(f.drive.raw("sample"), b"first");
            assert!(f.drive.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn au05_disconnect_cannot_retarget_pending_edit() {
    use ports::{AccountRepository, CredentialStore, RefreshToken};
    use revolution_drive_application::use_cases::RemoveAccount;
    let f = Fixture::new();
    f.pass().await;
    let queued = (f.owner.clone(), f.evidence("sample"));
    let pending = f.mapped("sample");
    fs::write(&pending, b"queued").unwrap();
    let b = account("B", "b@example.invalid");
    let accounts = fakes::InMemoryAccounts::with([f.owner.clone(), b.clone()]);
    let tokens = f.tokens();
    let grant = tokens.access_token(&f.owner).await.unwrap();
    tokens
        .credentials()
        .store(&b.id, &RefreshToken::new(FakeAuth::REFRESH_TOKEN))
        .await
        .unwrap();
    let drive_b = FakeDrive::new(b.clone())
        .with_account_guard()
        .with_folder("root", "docs", "Docs")
        .with_content("docs", "sample", "résumé.txt", "other");
    let mut settings = f.settings.load().unwrap();
    settings.select(&b.id, DriveItemId::new("docs"));
    f.settings.save(&settings).unwrap();
    let active = &b;
    let index = fakes::InMemoryIndex::default();
    let disconnect_state = f.state();
    let remove = RemoveAccount::new(&tokens, &accounts, &f.settings, &index, &disconnect_state);
    remove.disconnect(&queued.0).await.unwrap();
    assert!(grant.rejected());
    assert!(tokens.access_token(&queued.0).await.is_err());
    assert_eq!(
        accounts.list().unwrap().as_slice(),
        std::slice::from_ref(active)
    );
    assert!(
        tokens
            .credentials()
            .load(&active.id)
            .await
            .unwrap()
            .is_some()
    );
    let b_provider = TokenProvider::new(
        FakeAuth::scoped("B"),
        InMemoryCredentials::with_token("B", FakeAuth::REFRESH_TOKEN),
    );
    let state = f.state();
    SyncAccount::new(&b_provider, &drive_b, &Filesystem, &f.settings, &state)
        .execute(active, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    let result = SyncAccount::new(&tokens, &f.drive, &Filesystem, &f.settings, &state)
        .execute(&queued.0, &SyncOptions::default(), &|_| {})
        .await;
    assert!(result.is_err());
    assert_eq!(f.evidence("sample"), queued.1);
    assert_eq!(fs::read(&pending).unwrap(), b"queued");
    assert_eq!(
        fs::read(
            settings
                .account_dir(active)
                .join("My Drive/Docs/résumé.txt")
        )
        .unwrap(),
        b"other"
    );
    assert!(f.drive.requests().is_empty() && drive_b.requests().is_empty());
    assert_eq!(f.drive.raw("sample"), b"first");
    assert_eq!(drive_b.raw("sample"), b"other");
}

#[tokio::test]
async fn au05_disconnect_is_busy_until_mirror_finishes_local_effects() {
    use ports::AccountRepository;
    use revolution_drive_application::{AppError, use_cases::RemoveAccount};
    use std::sync::atomic::{AtomicBool, Ordering};
    let f = Fixture::new();
    f.pass().await;
    let path = f.mapped("sample");
    f.drive.remove("sample");
    let b = account("B", "b@example.invalid");
    let repo = fakes::InMemoryAccounts::with([f.owner.clone(), b.clone()]);
    let credentials = f.tokens();
    let access = credentials.access_token(&f.owner).await.unwrap();
    let index = fakes::InMemoryIndex::default();
    let disconnect_state = f.state();
    let remove = RemoveAccount::new(&credentials, &repo, &f.settings, &index, &disconnect_state);
    let tried = AtomicBool::new(false);
    let before = f.settings.load().unwrap();
    let progress = |_: &revolution_drive_application::use_cases::SyncProgress| {
        if tried.swap(true, Ordering::Relaxed) {
            return;
        }
        assert_eq!(fs::read(&path).unwrap(), b"first");
        std::thread::scope(|s| {
            s.spawn(|| {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .unwrap();
                assert!(matches!(
                    rt.block_on(remove.disconnect(&f.owner)),
                    Err(AppError::SyncInProgress(_))
                ));
            })
            .join()
            .unwrap();
        });
        assert!(!access.rejected());
        assert_eq!(f.settings.load().unwrap(), before);
        assert_eq!(repo.list().unwrap().len(), 2);
    };
    let report = SyncAccount::new(&credentials, &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &progress)
        .await
        .unwrap();
    assert!(report.failures.is_empty() && tried.load(Ordering::Relaxed));
    let retained = f.mapped("child");
    let bytes = fs::read(&retained).unwrap();
    let mappings = f.state().items(&f.owner.id).unwrap();
    remove.disconnect(&f.owner).await.unwrap();
    assert!(access.rejected());
    assert_eq!(repo.list().unwrap(), [b]);
    assert_eq!(fs::read(retained).unwrap(), bytes);
    assert_eq!(f.state().items(&f.owner.id).unwrap(), mappings);
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn au04_sign_in_distinguishes_busy_configuration_locked_store_and_listener_failure() {
    use revolution_drive_adapter_config::TomlAccountRepository;
    use revolution_drive_application::{
        AppError,
        ports::{AccountRepository, PortError},
        use_cases::AddAccount,
    };
    let f = Fixture::new();
    let accounts = TomlAccountRepository::new(f.tmp.path().join("accounts.toml"));
    let tokens = f.tokens();
    let add = AddAccount::new(&tokens, &f.drive, &accounts, &f.settings, &Filesystem);
    let lock = accounts.begin_change().unwrap();
    let busy = add
        .start_with(async { panic!("busy settings must prevent client setup") })
        .await
        .err()
        .unwrap();
    assert!(busy.is_isolation());
    drop(lock);
    let locked = add
        .start_with(async { Err(PortError::locked()) })
        .await
        .err()
        .unwrap();
    let listener = add
        .start_with(async { Err(PortError::new("synthetic-listener")) })
        .await
        .err()
        .unwrap();
    for (error, key) in [
        (busy, "error-isolation"),
        (locked, "gui-keyring-body"),
        (listener, "error-auth"),
    ] {
        let auth = AppError::Auth(error);
        for lang in ["en-US", "pl", "es", "pt-BR"] {
            let loc = revolution_drive_i18n::Localizer::new(lang);
            let message = loc.app_error(&auth);
            assert_eq!(message, loc.tr(key));
            assert!(!message.contains("synthetic-listener"));
            assert_eq!(
                key == "gui-keyring-body",
                message == loc.tr("gui-keyring-body")
            );
        }
    }
    assert!(accounts.list().unwrap().is_empty());
    assert!(f.drive.requests().is_empty());
    assert_eq!(tokens.auth().refresh_count(), 0);
}
