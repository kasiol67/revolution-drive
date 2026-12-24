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
        revolution_drive_adapter_sqlite::Profile::initialize(&self.tmp.path().join("profile"))
            .unwrap()
            .0
    }

    fn tokens(&self) -> TokenProvider<FakeAuth, InMemoryCredentials> {
        TokenProvider::new(
            FakeAuth::scoped(self.owner.id.as_str()),
            InMemoryCredentials::with_token(self.owner.id.as_str(), FakeAuth::REFRESH_TOKEN),
        )
    }

    // Advance only this disposable profile to the next due round.
    fn advance_upload_deadline(&self) {
        let db = rusqlite::Connection::open(self.tmp.path().join("profile/state.sqlite3")).unwrap();
        assert_eq!(db.execute("UPDATE operations SET retry_at=0 WHERE intent IN ('create','update','stream-create','stream-update') AND phase IN ('retry','uncertain')",[]).unwrap(),1);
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
        let state = revolution_drive_adapter_sqlite::Profile::open(&f.tmp.path().join("profile"))
            .unwrap()
            .0;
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

#[tokio::test]
async fn lost_response_survives_reopen_without_duplicate_create_or_trash() {
    use std::sync::atomic::Ordering;
    for trash in [true, false] {
        let f = Fixture::new();
        f.pass().await;
        let mut confirmed = Vec::new();
        if trash {
            confirmed.push(f.evidence("sample"));
            fs::remove_file(f.mapped("sample")).unwrap();
        } else {
            fs::write(f.root.join("new.txt"), b"new").unwrap();
        }
        f.drive.lose_response.store(true, Ordering::Relaxed);
        let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute_confirmed(&f.owner, &SyncOptions::default(), &confirmed, &|_| {})
            .await
            .unwrap();
        assert_eq!(report.failures.len(), 1);
        assert!(
            f.state()
                .items(&f.owner.id)
                .unwrap()
                .iter()
                .any(|i| i.id.as_str() == "sample")
        );
        let requests = f.drive.requests();
        assert_eq!(requests.len(), 1);
        {
            use ports::AccountRepository;
            let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
            let state = f.state();
            let before = state.items(&f.owner.id).unwrap();
            let settings = f.settings.load().unwrap();
            assert!(
                revolution_drive_application::use_cases::SetSyncMode::new(
                    &f.settings,
                    &state,
                    &Filesystem,
                    &fakes::InMemoryStaging::default(),
                    &accounts
                )
                .execute(
                    &f.owner,
                    revolution_drive_domain::SyncMode::Stream,
                    "keep",
                    &accounts.revision().unwrap()
                )
                .is_err()
            );
            assert!(
                ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &state)
                    .deselect(&f.owner, &DriveItemId::new("docs"), LocalCopies::Remove)
                    .is_err()
            );
            assert_eq!(settings, f.settings.load().unwrap());
            assert_eq!(before, state.items(&f.owner.id).unwrap());
            assert!(f.root.join("Sub/inner").exists());
        }
        if trash {
            let saved = f.state().items(&f.owner.id).unwrap();
            for mode in [2, 3] {
                f.drive.trash_listing.store(mode, Ordering::Relaxed);
                assert!(!f.pass().await.conflicts.is_empty());
                assert_eq!(f.state().items(&f.owner.id).unwrap(), saved);
                assert_eq!(f.drive.requests(), requests);
            }
            f.drive.trash_listing.store(0, Ordering::Relaxed);
        }
        let report = f.pass().await;
        if trash {
            assert!(
                !f.state()
                    .items(&f.owner.id)
                    .unwrap()
                    .iter()
                    .any(|i| i.id.as_str() == "sample")
            );
            assert!(report.conflicts.is_empty());
        } else {
            assert!(!report.conflicts.is_empty());
            assert_eq!(fs::read(f.root.join("new.txt")).unwrap(), b"new");
            assert!(f.drive.find("docs", "new.txt").is_some());
            fs::rename(f.root.join("new.txt"), f.root.join("renamed.txt")).unwrap();
            for _ in 0..3 {
                f.advance_upload_deadline();
                assert!(!f.pass().await.conflicts.is_empty());
                assert_eq!(f.drive.requests(), requests);
                assert!(f.drive.find("docs", "renamed.txt").is_none());
                assert_eq!(fs::read(f.root.join("renamed.txt")).unwrap(), b"new");
            }
            let u = f.state().uploads().unwrap().remove(0);
            assert_eq!((u.writes, u.probes, u.terminal), (1, 3, true));
        }
        f.idle().await;
        assert_eq!(f.drive.requests(), requests);
    }
}

#[tokio::test]
async fn restored_mirror_requires_live_identity_bytes_and_fresh_consent() {
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    let f = Fixture::new();
    f.pass().await;
    let original = f.mapped("sample");
    f.state().create_backup().unwrap();
    let root = f.tmp.path().join("profile");
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(&root).is_err());
    let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
    let credentials = f.tokens();
    let capture = || {
        recovery::inventory(
            &root,
            &accounts,
            &f.settings,
            &credentials,
            &f.drive,
            &Filesystem,
        )
    };
    let mut review = recovery::compare(&root, capture().await.unwrap()).unwrap();
    assert!(!review.ready());
    assert_eq!(review.details().1, 0);
    assert!(!review.ready());
    review.acknowledge();
    assert!(review.ready());
    fs::write(original, b"later").unwrap();
    assert!(review.approve(&root, capture().await.unwrap()).is_err());
    let changed = recovery::compare(&root, capture().await.unwrap()).unwrap();
    assert!(changed.details().1 > 0);
    assert!(!changed.ready());
    assert!(Profile::open(&root).is_err());
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn lost_update_or_move_needs_id_content_and_current_destination() {
    for moved in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.mapped("sample");
        let target = if moved {
            let target = f.root.join("moved");
            fs::rename(&path, &target).unwrap();
            target
        } else {
            fs::write(&path, "changed bytes").unwrap();
            path
        };
        f.drive
            .lose_response
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert_eq!(report.failures.len(), 1);
        if !moved {
            assert!(!f.pass().await.conflicts.is_empty());
            assert_eq!(f.state().uploads().unwrap()[0].probes, 0);
            f.advance_upload_deadline();
        }
        assert!(f.pass().await.conflicts.is_empty());
        assert_eq!(f.mapped("sample"), target);
        assert_eq!(f.drive.raw("sample"), fs::read(&target).unwrap());
        f.idle().await;
        assert_eq!(f.drive.requests().len(), 1);
    }
}

#[tokio::test]
async fn provider_edit_after_planning_prevents_trash_and_update() {
    for trash in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        let evidence = f.evidence("sample");
        let path = f.mapped("sample");
        if trash {
            fs::remove_file(&path).unwrap()
        } else {
            fs::write(&path, "new local bytes").unwrap()
        }
        f.drive
            .change_before_write
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let report = f.run(std::slice::from_ref(&evidence)).await;
        assert!(report.conflicts.iter().any(|c| c.path == path));
        assert_eq!(f.evidence("sample"), evidence);
        assert!(f.drive.requests().is_empty());
        assert_eq!(f.drive.raw("sample"), b"concurrent edit");
    }
}

#[tokio::test]
async fn stream_rejects_an_unverified_digest_without_replaying() {
    use ports::{DriveIndex, PortError, UploadTarget};
    use revolution_drive_application::streaming::IndexedDrive;
    struct Stage(bool);
    impl ports::FileReader for Stage {
        fn stage_key(&self) -> Option<&str> {
            Some("pending")
        }
        fn stage_digest(&self) -> Option<&str> {
            Some("different")
        }
        async fn read(&mut self, out: &mut [u8]) -> Result<usize, PortError> {
            if self.0 {
                return Ok(0);
            }
            self.0 = true;
            out[0] = 1;
            Ok(1)
        }
    }
    let f = Fixture::new();
    let token = f.tokens().access_token(&f.owner).await.unwrap();
    let profile = f.tmp.path().join("profile");
    let (state, index) = revolution_drive_adapter_sqlite::Profile::initialize(&profile).unwrap();
    let intent = ports::Intent::provider(
        &f.owner.id,
        "stream-create",
        None,
        Some(&DriveItemId::new("docs")),
        "new",
    );
    let journal = index.journal().unwrap();
    assert!(journal.pending(&intent.account).unwrap().is_empty());
    let drive = IndexedDrive::new(
        f.drive,
        index,
        f.owner.id.clone(),
        fakes::InMemoryAccounts::with([f.owner.clone()]),
    );
    for _ in 0..2 {
        let mut body = Stage(false);
        assert!(
            drive
                .upload(
                    &token,
                    UploadTarget::New {
                        parent: &DriveItemId::new("docs"),
                        name: "new"
                    },
                    1,
                    std::time::UNIX_EPOCH,
                    &mut body
                )
                .await
                .is_err()
        );
    }
    let entries = state.journal().unwrap().pending(&f.owner.id).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].phase, "uncertain");
    assert_eq!(entries[0].intent.stage.as_deref(), Some("pending"));
}

#[tokio::test]
async fn stale_or_incomplete_subtree_holds_every_mapping() {
    for mode in [0, 1, 2, 3] {
        let mut f = Fixture::new();
        f.drive = f
            .drive
            .with_folder("sub", "deep", "Deep")
            .with_content("deep", "leaf", "leaf.txt", "old");
        f.pass().await;
        let folder = f.evidence("sub");
        let before = f.evidence("leaf");
        fs::remove_dir_all(f.mapped("sub")).unwrap();
        if mode == 0 {
            f.drive.remove("leaf");
        }
        f.drive
            .subtree_race
            .store(mode, std::sync::atomic::Ordering::Relaxed);
        let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute_confirmed(&f.owner, &SyncOptions::default(), &[folder], &|_| {})
            .await
            .unwrap();
        assert!(!report.conflicts.is_empty());
        assert_eq!(report.failures.is_empty(), mode != 3);
        assert!(f.drive.requests().is_empty());
        assert_eq!(f.evidence("leaf"), before);
    }
}

#[tokio::test]
async fn metadata_only_replacements_do_not_trigger_a_global_pause() {
    let mut f = Fixture::new();
    for n in 0..100 {
        let name = format!("match-{n}");
        f.drive = f.drive.with_content("docs", &name, &name, "same");
    }
    f.pass().await;
    for n in 0..100 {
        fs::File::open(f.root.join(format!("match-{n}")))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(99))
            .unwrap();
    }
    f.idle().await;
    assert!(
        !revolution_drive_adapter_sqlite::Profile::paused(&f.tmp.path().join("profile")).unwrap()
    );
}

#[tokio::test]
async fn complete_multi_file_inventory_allows_only_a_fresh_clean_approval() {
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    let mut f = Fixture::new();
    for n in 0..8 {
        f.drive = f
            .drive
            .with_content("docs", &format!("copy{n}"), "duplicate", "same");
    }
    f.pass().await;
    let prior = f.mapped("copy3");
    f.state().create_backup().unwrap();
    let root = f.tmp.path().join("profile");
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(&root).is_err());
    let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
    let credentials = f.tokens();
    let capture = || {
        recovery::inventory(
            &root,
            &accounts,
            &f.settings,
            &credentials,
            &f.drive,
            &Filesystem,
        )
    };
    let mut report = recovery::compare(&root, capture().await.unwrap()).unwrap();
    assert!(!report.ready());
    assert_eq!(report.details().1, 0);
    assert!(!report.ready());
    report.acknowledge();
    report.approve(&root, capture().await.unwrap()).unwrap();
    f.idle().await;
    assert_eq!(f.mapped("copy3"), prior);
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn uncertain_folder_trash_confirms_all_or_none_on_restart() {
    let f = Fixture::new();
    f.pass().await;
    let (owner, saved) = f.evidence("sub");
    let child = f.evidence("child").1;
    let state = f.state();
    let (manifest, affected) = saved.trash_manifest(state.items(&owner).unwrap().iter());
    assert_eq!(affected.len(), 2);
    let journal = state.journal().unwrap();
    let op = journal
        .enqueue(ports::Intent {
            account: owner.clone(),
            drive: "root".into(),
            item: Some(saved.id.clone()),
            parent: Some(DriveItemId::new("docs")),
            replacement: None,
            provider_name: Some("Sub".into()),
            path: saved.path.clone(),
            action: "trash".into(),
            revision: saved.revision(),
            digest: Some(manifest),
            stage: None,
            version: None,
            source: None,
        })
        .unwrap();
    journal.dispatch(&op).unwrap();
    fs::remove_dir_all(f.mapped("sub")).unwrap();
    let token = f.tokens().access_token(&f.owner).await.unwrap();
    f.drive.trash(&token, &saved.id).await.unwrap();
    assert!(
        journal
            .confirm(&op, &saved.id, &[ports::Mapping::Remove(saved.id.clone())])
            .is_err()
    );
    assert!(state.items(&owner).unwrap().contains(&child));
    drop(state);
    let before = f.drive.requests();
    f.pass().await;
    let state = f.state();
    assert!(state.journal().unwrap().pending(&owner).unwrap().is_empty());
    assert!(
        !state
            .items(&owner)
            .unwrap()
            .iter()
            .any(|s| affected.contains(&s.id))
    );
    assert_eq!(f.drive.requests(), before);
}

#[tokio::test]
async fn unresolved_versions_survive_restart_and_only_hold_related_work() {
    for moved in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.mapped("sample");
        let saved = f.evidence("sample");
        fs::write(&path, "local revision").unwrap();
        f.drive.set_content("sample", "other remote revision");
        assert!(!f.pass().await.conflicts.is_empty());
        assert!(f.drive.requests().is_empty());
        f.drive.set_content("sample", "first");
        let mut target = path.clone();
        if moved {
            target = f.root.join("local-renamed");
            fs::rename(&path, &target).unwrap();
        }
        fs::write(f.mapped("child"), "independent edit").unwrap();
        for _ in 0..2 {
            let report = f.pass().await;
            assert!(report.conflicts.iter().any(|c| c.path == target));
            assert_eq!(f.evidence("sample"), saved);
            assert_eq!(fs::read(&target).unwrap(), b"local revision");
            assert_eq!(f.drive.raw("sample"), b"first");
            assert_eq!(f.drive.requests(), [("A".into(), "update", "child".into())]);
            let state = f.state();
            assert!(
                state
                    .journal()
                    .unwrap()
                    .unresolved(&revolution_drive_domain::AccountId::new("B"))
                    .unwrap()
                    .is_empty()
            );
            assert!(state.remove(&f.owner.id, &saved.1.id).is_err());
        }
    }
}

#[tokio::test]
async fn untracked_collision_is_not_a_new_upload_when_remote_disappears() {
    let f = Fixture::new();
    fs::create_dir_all(&f.root).unwrap();
    let path = f.root.join("résumé.txt");
    fs::write(&path, b"local-only").unwrap();
    assert!(f.pass().await.conflicts.iter().any(|c| c.path == path));
    f.drive.remove("sample");
    for _ in 0..2 {
        assert!(f.pass().await.conflicts.iter().any(|c| c.path == path));
        assert_eq!(fs::read(&path).unwrap(), b"local-only");
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn parent_trash_and_cleanup_cannot_consume_a_child_conflict() {
    let f = Fixture::new();
    f.pass().await;
    let folder = f.evidence("sub");
    let child = f.evidence("child");
    let path = f.mapped("child");
    fs::write(&path, "local revision").unwrap();
    f.drive.set_content("child", "remote revision");
    assert!(!f.pass().await.conflicts.is_empty());
    f.drive.set_content("child", "nested");
    fs::remove_dir_all(f.mapped("sub")).unwrap();
    let report = f.run(std::slice::from_ref(&folder)).await;
    assert!(!report.conflicts.is_empty());
    assert_eq!(f.evidence("sub"), folder);
    assert_eq!(f.evidence("child"), child);
    assert!(f.drive.requests().is_empty());
    let state = f.state();
    ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &state)
        .deselect(&f.owner, &DriveItemId::new("docs"), LocalCopies::Remove)
        .unwrap();
    assert!(
        state
            .items(&f.owner.id)
            .unwrap()
            .iter()
            .any(|s| s.id == child.1.id && s.local_inode == 0)
    );
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn verified_restore_retires_only_the_matching_deletion_prompt() {
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    let f = Fixture::new();
    f.pass().await;
    fs::remove_file(f.mapped("sample")).unwrap();
    assert_eq!(f.pass().await.conflicts.len(), 1);
    let restored = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(
            &f.owner,
            &SyncOptions {
                deletions: revolution_drive_application::use_cases::Deletions::Restore,
                ..Default::default()
            },
            &|_| {},
        )
        .await
        .unwrap();
    assert_eq!(restored.downloaded, 1);
    assert_eq!(fs::read(f.mapped("sample")).unwrap(), b"first");
    f.state().create_backup().unwrap();
    let root = f.tmp.path().join("profile");
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(&root).is_err());
    let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
    let inputs = recovery::inventory(
        &root,
        &accounts,
        &f.settings,
        &f.tokens(),
        &f.drive,
        &Filesystem,
    )
    .await
    .unwrap();
    let mut review = recovery::compare(&root, inputs).unwrap();
    assert!(!review.ready());
    assert_eq!(review.details().1, 0);
    assert!(!review.ready());
    review.acknowledge();
    assert!(review.ready());
    assert!(Profile::open(&root).is_err());
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn successful_move_cannot_adopt_edits_made_during_dispatch() {
    for remote in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        let old = f.evidence("sample");
        let target = f.root.join("moved");
        fs::rename(f.mapped("sample"), &target).unwrap();
        let token = f.tokens();
        let state = f.state();
        let worker = SyncAccount::new(&token, &f.drive, &Filesystem, &f.settings, &state);
        let options = SyncOptions::default();
        f.drive
            .yield_move
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let (report, ()) = tokio::join!(biased;worker.execute(&f.owner,&options,&|_|{}),async{
            for _ in 0..10000 {if !f.drive.yield_move.load(std::sync::atomic::Ordering::Relaxed){break} tokio::task::yield_now().await}
            assert!(!f.drive.yield_move.load(std::sync::atomic::Ordering::Relaxed));
            if remote{f.drive.set_content("sample","cloud")}else{fs::write(&target,"local").unwrap()}
        });
        assert_eq!(report.unwrap().failures.len(), 1);
        assert_eq!(
            state.journal().unwrap().pending(&f.owner.id).unwrap()[0].phase,
            "uncertain"
        );
        drop(state);
        assert!(!f.pass().await.conflicts.is_empty());
        assert_eq!(f.evidence("sample"), old);
        assert_eq!(f.drive.requests(), [("A".into(), "move", "sample".into())]);
        assert_eq!(
            fs::read(&target).unwrap(),
            if remote { b"first" } else { b"local" }
        );
        assert_eq!(
            f.drive.raw("sample"),
            if remote { b"cloud" } else { b"first" }
        );
    }
}

#[tokio::test]
async fn recreated_folder_retires_deletion_prompts_without_resuming_recovery() {
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    for denied in [false, true] {
        let f = Fixture::new();
        if denied {
            f.drive.set_capabilities(
                "sub",
                revolution_drive_domain::Capabilities {
                    trash: false,
                    ..Default::default()
                },
            );
        }
        f.pass().await;
        let folder = f.evidence("sub");
        fs::remove_dir_all(f.mapped("sub")).unwrap();
        assert_eq!(f.pass().await.conflicts.len(), 1);
        if denied {
            let report = f.run(&[folder]).await;
            assert!(report.conflicts.iter().any(|c| c.reason
                == revolution_drive_application::use_cases::ConflictReason::CannotDelete));
        }
        let restored =
            SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
                .execute(
                    &f.owner,
                    &SyncOptions {
                        deletions: revolution_drive_application::use_cases::Deletions::Restore,
                        ..Default::default()
                    },
                    &|_| {},
                )
                .await
                .unwrap();
        assert!(restored.failures.is_empty());
        assert_eq!(fs::read(f.mapped("child")).unwrap(), b"nested");
        f.state().create_backup().unwrap();
        let root = f.tmp.path().join("profile");
        fs::remove_file(root.join("state.sqlite3")).unwrap();
        assert!(Profile::open(&root).is_err());
        let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
        let inputs = recovery::inventory(
            &root,
            &accounts,
            &f.settings,
            &f.tokens(),
            &f.drive,
            &Filesystem,
        )
        .await
        .unwrap();
        let mut review = recovery::compare(&root, inputs).unwrap();
        assert!(!review.ready());
        assert_eq!(review.details().1, 0);
        assert!(!review.ready());
        review.acknowledge();
        assert!(review.ready());
        assert!(Profile::open(&root).is_err());
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn confirmed_subtree_retires_each_matching_member_prompt() {
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    let f = Fixture::new();
    f.pass().await;
    fs::remove_file(f.mapped("child")).unwrap();
    assert_eq!(f.pass().await.conflicts.len(), 1);
    let folder = f.evidence("sub");
    fs::remove_dir(f.mapped("sub")).unwrap();
    assert_eq!(f.run(&[folder]).await.trashed, 1);
    f.state().create_backup().unwrap();
    let root = f.tmp.path().join("profile");
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(&root).is_err());
    let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
    let inputs = recovery::inventory(
        &root,
        &accounts,
        &f.settings,
        &f.tokens(),
        &f.drive,
        &Filesystem,
    )
    .await
    .unwrap();
    let mut review = recovery::compare(&root, inputs).unwrap();
    assert_eq!(review.details().1, 0);
    assert!(!review.ready());
    review.acknowledge();
    assert!(review.ready());
    assert!(Profile::open(&root).is_err());
    assert_eq!(f.drive.requests(), [("A".into(), "trash", "sub".into())]);
}

#[tokio::test]
async fn renamed_missing_folder_rebinds_by_id_and_preserves_sibling_progress() {
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    for prior_prompt in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        fs::remove_dir_all(f.mapped("sub")).unwrap();
        if prior_prompt {
            assert_eq!(f.pass().await.conflicts.len(), 1);
        }
        f.drive.rename("sub", "Renamed");
        assert!(f.pass().await.conflicts.is_empty());
        assert_eq!(f.mapped("sub"), f.root.join("Renamed"));
        assert_eq!(f.mapped("child"), f.root.join("Renamed/inner"));
        assert_eq!(fs::read(f.mapped("child")).unwrap(), b"nested");
        assert!(
            f.state()
                .journal()
                .unwrap()
                .pending(&f.owner.id)
                .unwrap()
                .is_empty()
        );
        fs::write(f.mapped("sample"), "independent update").unwrap();
        f.pass().await;
        f.idle().await;
        assert_eq!(
            f.drive.requests(),
            [("A".into(), "update", "sample".into())]
        );
        f.state().create_backup().unwrap();
        let root = f.tmp.path().join("profile");
        fs::remove_file(root.join("state.sqlite3")).unwrap();
        assert!(Profile::open(&root).is_err());
        let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
        let inputs = recovery::inventory(
            &root,
            &accounts,
            &f.settings,
            &f.tokens(),
            &f.drive,
            &Filesystem,
        )
        .await
        .unwrap();
        let mut review = recovery::compare(&root, inputs).unwrap();
        assert_eq!(review.details().1, 0);
        assert!(!review.ready());
        review.acknowledge();
        assert!(review.ready());
        assert!(Profile::open(&root).is_err());
    }
}

#[tokio::test]
async fn recreated_folder_with_a_newer_child_keeps_the_warning_without_a_stale_prompt() {
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    let f = Fixture::new();
    f.pass().await;
    fs::remove_dir_all(f.mapped("sub")).unwrap();
    f.drive.set_content("child", "remote edit");
    let report = f.pass().await;
    assert!(
        report
            .conflicts
            .iter()
            .any(|c| c.path == f.root.join("Sub"))
    );
    assert_eq!(fs::read(f.mapped("child")).unwrap(), b"remote edit");
    f.idle().await;
    f.state().create_backup().unwrap();
    let root = f.tmp.path().join("profile");
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(&root).is_err());
    let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
    let inputs = recovery::inventory(
        &root,
        &accounts,
        &f.settings,
        &f.tokens(),
        &f.drive,
        &Filesystem,
    )
    .await
    .unwrap();
    let mut review = recovery::compare(&root, inputs).unwrap();
    assert_eq!(review.details().1, 0);
    assert!(!review.ready());
    review.acknowledge();
    assert!(review.ready());
    assert!(Profile::open(&root).is_err());
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn missing_folder_cannot_take_over_an_occupied_rename_destination() {
    let f = Fixture::new();
    f.pass().await;
    let original = f.evidence("sub");
    fs::remove_dir_all(f.mapped("sub")).unwrap();
    f.drive.rename("sub", "Renamed");
    let occupant = f.root.join("Renamed");
    fs::create_dir(&occupant).unwrap();
    fs::write(occupant.join("sentinel"), b"private").unwrap();
    for _ in 0..2 {
        assert!(!f.pass().await.conflicts.is_empty());
        assert_eq!(f.evidence("sub"), original);
        assert!(f.drive.requests().is_empty());
        assert_eq!(fs::read(occupant.join("sentinel")).unwrap(), b"private");
        assert!(!occupant.join("inner").exists());
    }
}

#[tokio::test]
async fn replacement_claims_both_ids_and_destination_before_trash() {
    use ports::{Intent, Journal};
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::IndexedDrive;
    for block in ["source", "target", "path", "interrupted", "success"] {
        let mut f = Fixture::new();
        f.drive = f
            .drive
            .with_content("docs", "other", "second", "other bytes");
        let token = f.tokens().access_token(&f.owner).await.unwrap();
        let account = &f.owner.id;
        let parent = DriveItemId::new("docs");
        let a = f
            .drive
            .item(&token, &DriveItemId::new("sample"))
            .await
            .unwrap();
        let b = f
            .drive
            .item(&token, &DriveItemId::new("other"))
            .await
            .unwrap();
        let path = f.tmp.path().join("profile");
        let state = Profile::initialize(&path).unwrap().0;
        let reservation = |id: &DriveItemId| {
            Intent::provider(account, "stream-trash", Some(id), Some(&parent), "")
        };
        let named = || Intent::provider(account, "stream-create", None, Some(&parent), &b.name);
        let prior = match block {
            "source" => Some(reservation(&a.id)),
            "target" => Some(reservation(&b.id)),
            "path" => Some(named()),
            _ => None,
        };
        if let Some(intent) = prior {
            let op = state.enqueue(intent).unwrap();
            state.dispatch(&op).unwrap();
        }
        drop(state);
        let (state, index) = Profile::open(&path).unwrap();
        let log = f.drive.mutation_log();
        f.drive
            .lose_response
            .store(block == "interrupted", std::sync::atomic::Ordering::Relaxed);
        let drive = IndexedDrive::new(
            f.drive,
            index,
            account.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        let result = drive
            .replace_observed(&token, &a, &parent, &parent, &b.name, &b)
            .await;
        assert_eq!(result.is_ok(), block == "success");
        let trash = ("A".to_owned(), "trash", "other".to_owned());
        match block {
            "success" => {
                assert_eq!(log(), [trash, ("A".into(), "move", "sample".into())]);
                assert_eq!(result.unwrap().id, a.id);
                assert!(state.pending(account).unwrap().is_empty());
            }
            "interrupted" => {
                assert!(
                    drive
                        .replace_observed(&token, &a, &parent, &parent, &b.name, &b)
                        .await
                        .is_err()
                );
                assert_eq!(log(), [trash]);
                assert_eq!(drive.item(&token, &a.id).await.unwrap(), a);
                drop(drive);
                drop(state);
                let state = Profile::open(&path).unwrap().0;
                let pending = state.pending(account).unwrap();
                assert_eq!(pending.len(), 1);
                assert_eq!(pending[0].phase, "uncertain");
                assert_eq!(pending[0].intent.replacement.as_ref(), Some(&b.id));
                assert!(state.enqueue(reservation(&a.id)).is_err());
                assert!(state.enqueue(reservation(&b.id)).is_err());
                assert!(state.enqueue(named()).is_err());
                state
                    .enqueue(reservation(&DriveItemId::new("sibling")))
                    .unwrap();
            }
            _ => {
                assert!(log().is_empty());
                assert_eq!(drive.item(&token, &a.id).await.unwrap(), a);
                assert_eq!(drive.item(&token, &b.id).await.unwrap(), b);
                assert_eq!(state.pending(account).unwrap().len(), 1);
            }
        }
    }
}

#[tokio::test]
async fn parent_repath_carries_the_exact_child_prompt_to_restore() {
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    let f = Fixture::new();
    f.pass().await;
    for (name, before, after) in [
        ("Renamed", true, false),
        ("Sub", true, true),
        ("Renamed", false, true),
    ] {
        fs::remove_file(f.mapped("child")).unwrap();
        if before {
            assert_eq!(f.pass().await.conflicts.len(), 1);
        }
        f.drive.rename("sub", name);
        if after {
            let report = f.pass().await;
            assert_eq!(report.conflicts.len(), 1);
            assert_eq!(report.conflicts[0].path, f.root.join(name).join("inner"));
            assert!(f.drive.requests().is_empty());
        }
        let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(
                &f.owner,
                &SyncOptions {
                    deletions: revolution_drive_application::use_cases::Deletions::Restore,
                    ..Default::default()
                },
                &|_| {},
            )
            .await
            .unwrap();
        assert!(report.failures.is_empty());
        assert_eq!(f.mapped("child"), f.root.join(name).join("inner"));
        assert_eq!(fs::read(f.mapped("child")).unwrap(), b"nested");
        f.idle().await;
        assert!(f.drive.requests().is_empty());
    }
    f.state().create_backup().unwrap();
    let root = f.tmp.path().join("profile");
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(&root).is_err());
    let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
    let inputs = recovery::inventory(
        &root,
        &accounts,
        &f.settings,
        &f.tokens(),
        &f.drive,
        &Filesystem,
    )
    .await
    .unwrap();
    let mut review = recovery::compare(&root, inputs).unwrap();
    assert_eq!(review.details().1, 0);
    assert!(!review.ready());
    review.acknowledge();
    assert!(review.ready());
    assert!(Profile::open(&root).is_err());
}

#[tokio::test]
async fn stream_move_holds_divergent_responses_without_changing_the_index() {
    use ports::{DriveIndex, Journal};
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::IndexedDrive;
    for variant in 1..=5 {
        let f = Fixture::new();
        let token = f.tokens().access_token(&f.owner).await.unwrap();
        let account = &f.owner.id;
        let parent = DriveItemId::new("docs");
        let item = f
            .drive
            .item(&token, &DriveItemId::new("sample"))
            .await
            .unwrap();
        let root = f.tmp.path().join("profile");
        let (state, index) = Profile::initialize(&root).unwrap();
        index
            .rebuild(
                account,
                &[revolution_drive_domain::Drive {
                    root: DriveItemId::new("root"),
                    kind: revolution_drive_domain::DriveKind::MyDrive,
                }],
                std::slice::from_ref(&item),
                "known",
                std::time::SystemTime::now(),
            )
            .unwrap();
        let before = index.children(account, &parent).unwrap();
        let log = f.drive.mutation_log();
        f.drive
            .divergent_move
            .store(variant, std::sync::atomic::Ordering::Relaxed);
        let drive = IndexedDrive::new(
            f.drive,
            index,
            account.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        let mut stale = item.clone();
        stale.parents.push(DriveItemId::new("other"));
        assert!(
            drive
                .move_observed(&token, &stale, &parent, &parent, "new")
                .await
                .is_err()
        );
        assert!(log().is_empty());
        assert!(state.pending(account).unwrap().is_empty());
        assert!(
            drive
                .move_observed(&token, &item, &parent, &parent, "new")
                .await
                .is_err()
        );
        assert_eq!(log(), [("A".into(), "move", "sample".into())]);
        drop((drive, state));
        let (state, index) = Profile::open(&root).unwrap();
        assert_eq!(index.children(account, &parent).unwrap(), before);
        let pending = state.pending(account).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].phase, "uncertain");
        assert_eq!(pending[0].intent.item.as_ref(), Some(&item.id));
        assert!(state.enqueue(pending[0].intent.clone()).is_err());
        assert!(state.dispatch(&pending[0]).is_err());
        assert_eq!(log().len(), 1);
    }
}

#[tokio::test]
async fn mirror_reconciliation_requires_the_raw_name_and_sole_parent() {
    for moved in [true, false] {
        for parent in [false, true] {
            let f = Fixture::new();
            if !moved {
                f.drive.rename("sample", "a/b");
            }
            f.pass().await;
            let evidence = f.evidence("sample");
            let path = f.mapped("sample");
            let target = f.root.join("a／b");
            let provider = if moved { "a／b" } else { "a/b" };
            if moved {
                fs::rename(&path, &target).unwrap();
            } else {
                assert_eq!(path, target);
                fs::write(&path, "new local bytes").unwrap();
            }
            f.drive
                .lose_response
                .store(true, std::sync::atomic::Ordering::Relaxed);
            let report =
                SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
                    .execute(&f.owner, &SyncOptions::default(), &|_| {})
                    .await
                    .unwrap();
            assert_eq!(report.failures.len(), 1);
            if parent {
                f.drive.set_parents("sample", &["docs", "other"]);
            } else {
                f.drive.rename("sample", if moved { "a/b" } else { "a／b" });
            }
            for _ in 0..2 {
                if !moved {
                    f.advance_upload_deadline();
                }
                assert!(!f.pass().await.conflicts.is_empty());
                let state = f.state();
                let pending = state.journal().unwrap().pending(&f.owner.id).unwrap();
                assert_eq!(pending.len(), 1);
                assert_eq!(pending[0].phase, "uncertain");
                assert_eq!(pending[0].intent.provider_name.as_deref(), Some(provider));
                assert_eq!(pending[0].intent.parent.as_ref().unwrap().as_str(), "docs");
                assert_eq!(f.evidence("sample"), evidence);
                assert_eq!(f.drive.requests().len(), 1);
            }
            f.drive.move_to("sample", "docs");
            f.drive.rename("sample", provider);
            if !moved {
                f.advance_upload_deadline();
            }
            assert!(f.pass().await.conflicts.is_empty());
            assert_eq!(f.mapped("sample"), target);
            assert_eq!(fs::read(&target).unwrap(), f.drive.raw("sample"));
            f.idle().await;
            assert_eq!(f.drive.requests().len(), 1);
        }
    }
}

#[tokio::test]
async fn divergent_mirror_uploads_preserve_existing_identities() {
    for create in [true, false] {
        for variant in 1..=3 {
            let f = Fixture::new();
            f.pass().await;
            let first = f.evidence("sample");
            let other = f.evidence("child");
            let path = if create {
                f.root.join("added")
            } else {
                f.mapped("sample")
            };
            fs::write(&path, "new local bytes").unwrap();
            f.drive
                .divergent_upload
                .store(variant, std::sync::atomic::Ordering::Relaxed);
            let report =
                SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
                    .execute(&f.owner, &SyncOptions::default(), &|_| {})
                    .await
                    .unwrap();
            assert_eq!(report.failures.len(), 1);
            let pending = f.state().journal().unwrap().pending(&f.owner.id).unwrap();
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].phase, "uncertain");
            assert_eq!(first, f.evidence("sample"));
            assert_eq!(other, f.evidence("child"));
            assert_eq!(fs::read(&path).unwrap(), b"new local bytes");
            f.advance_upload_deadline();
            let reopened = f.pass().await;
            assert_eq!(!reopened.conflicts.is_empty(), create);
            assert_eq!(f.drive.requests().len(), 1);
        }
    }
}

#[tokio::test]
async fn stream_moves_without_digests_require_the_original_timestamp() {
    use ports::Journal;
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::IndexedDrive;
    use revolution_drive_domain::ItemKind;
    for kind in [
        ItemKind::File { size: 5, md5: None },
        ItemKind::Folder,
        ItemKind::GoogleDoc {
            url: "https://example.invalid/document".into(),
        },
    ] {
        for replace in [true, false] {
            let mut f = Fixture::new();
            f.drive = f
                .drive
                .with_item("docs", "source", "original", kind.clone())
                .with_item("docs", "target", "other", kind.clone());
            let token = f.tokens().access_token(&f.owner).await.unwrap();
            let account = &f.owner.id;
            let parent = DriveItemId::new("docs");
            let source = f
                .drive
                .item(&token, &DriveItemId::new("source"))
                .await
                .unwrap();
            let target = f
                .drive
                .item(&token, &DriveItemId::new("target"))
                .await
                .unwrap();
            let root = f.tmp.path().join("profile");
            let (state, index) = Profile::initialize(&root).unwrap();
            let log = f.drive.mutation_log();
            f.drive
                .divergent_move
                .store(6, std::sync::atomic::Ordering::Relaxed);
            let drive = IndexedDrive::new(
                f.drive,
                index,
                account.clone(),
                fakes::InMemoryAccounts::with([f.owner.clone()]),
            );
            let mut absent = source.clone();
            absent.modified = std::time::SystemTime::UNIX_EPOCH;
            assert!(
                drive
                    .move_observed(&token, &absent, &parent, &parent, "new")
                    .await
                    .is_err()
            );
            let mut unknown_target = target.clone();
            unknown_target.modified = std::time::SystemTime::UNIX_EPOCH;
            assert!(
                drive
                    .replace_observed(&token, &source, &parent, &parent, "other", &unknown_target)
                    .await
                    .is_err()
            );
            assert!(state.pending(account).unwrap().is_empty());
            assert!(log().is_empty());
            let outcome = if replace {
                drive
                    .replace_observed(&token, &source, &parent, &parent, "other", &target)
                    .await
            } else {
                drive
                    .move_observed(&token, &source, &parent, &parent, "new")
                    .await
            };
            assert!(outcome.is_err());
            assert_eq!(log().len(), if replace { 2 } else { 1 });
            drop((drive, state));
            let state = Profile::open(&root).unwrap().0;
            let pending = state.pending(account).unwrap();
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].phase, "uncertain");
            assert!(state.enqueue(pending[0].intent.clone()).is_err());
        }
    }
}

#[tokio::test]
async fn mirror_trash_requires_usable_revisions_for_every_member() {
    for folder in [true, false] {
        for (dated, empty) in [(false, false), (false, true), (true, false)] {
            let f = Fixture::new();
            let id = if folder { "child" } else { "sample" };
            f.drive.undigested(id, "first", dated, empty);
            f.pass().await;
            let evidence = f.evidence(id);
            let root = if folder { "sub" } else { id };
            let confirmed = f.evidence(root);
            if folder {
                fs::remove_dir_all(f.mapped(root)).unwrap();
            } else {
                fs::remove_file(f.mapped(root)).unwrap();
            }
            if !dated {
                f.drive.undigested(id, "other", false, empty);
            }
            let report = f.run(std::slice::from_ref(&confirmed)).await;
            if dated {
                assert_eq!(report.trashed, 1);
                assert_eq!(f.drive.requests(), [("A".into(), "trash", root.into())]);
            } else {
                assert_eq!(report.trashed, 0);
                assert!(!report.conflicts.is_empty());
                assert_eq!(f.run(std::slice::from_ref(&confirmed)).await.trashed, 0);
                assert_eq!(f.evidence(id), evidence);
                assert_eq!(f.evidence(root), confirmed);
                assert!(f.drive.requests().is_empty());
                assert_eq!(f.drive.raw(id), b"other");
            }
        }
    }
}

#[tokio::test]
async fn indexed_trash_needs_revision_evidence_before_reserving() {
    use ports::{DriveIndex, Journal};
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::IndexedDrive;
    for dated in [true, false] {
        let f = Fixture::new();
        f.drive.undigested("sample", "first", dated, false);
        let token = f.tokens().access_token(&f.owner).await.unwrap();
        let parent = DriveItemId::new("docs");
        let item = f
            .drive
            .item(&token, &DriveItemId::new("sample"))
            .await
            .unwrap();
        let (state, index) = Profile::initialize(&f.tmp.path().join("profile")).unwrap();
        index
            .rebuild(
                &f.owner.id,
                &[revolution_drive_domain::Drive {
                    root: DriveItemId::new("root"),
                    kind: revolution_drive_domain::DriveKind::MyDrive,
                }],
                std::slice::from_ref(&item),
                "known",
                std::time::SystemTime::now(),
            )
            .unwrap();
        let log = f.drive.mutation_log();
        let drive = IndexedDrive::new(
            f.drive,
            index,
            f.owner.id.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        if dated {
            drive
                .trash_observed(&token, &item, &parent, ports::TrashScope::Entry)
                .await
                .unwrap();
            assert_eq!(log().len(), 1);
        } else {
            assert!(
                drive
                    .trash_observed(&token, &item, &parent, ports::TrashScope::Entry)
                    .await
                    .is_err()
            );
            assert!(drive.trash(&token, &item.id).await.is_err());
            assert!(log().is_empty());
        }
        assert!(state.pending(&f.owner.id).unwrap().is_empty());
    }
}

#[tokio::test]
async fn late_child_cannot_turn_an_empty_folder_replacement_into_recursive_trash() {
    use ports::Journal;
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::IndexedDrive;
    let mut f = Fixture::new();
    f.drive = f.drive.with_folder("docs", "deep", "Empty").with_content(
        "docs",
        "leaf",
        "new child",
        "preserved",
    );
    let token = f.tokens().access_token(&f.owner).await.unwrap();
    let parent = DriveItemId::new("docs");
    let source = f
        .drive
        .item(&token, &DriveItemId::new("sub"))
        .await
        .unwrap();
    let target = f
        .drive
        .item(&token, &DriveItemId::new("deep"))
        .await
        .unwrap();
    let root = f.tmp.path().join("profile");
    let (state, index) = Profile::initialize(&root).unwrap();
    let log = f.drive.mutation_log();
    f.drive
        .subtree_race
        .store(4, std::sync::atomic::Ordering::Relaxed);
    let drive = IndexedDrive::new(
        f.drive,
        index,
        f.owner.id.clone(),
        fakes::InMemoryAccounts::with([f.owner.clone()]),
    );
    assert!(
        drive
            .replace_observed(&token, &source, &parent, &parent, "Empty", &target)
            .await
            .is_err()
    );
    assert_eq!(drive.item(&token, &source.id).await.unwrap(), source);
    assert_eq!(drive.item(&token, &target.id).await.unwrap(), target);
    assert_eq!(
        drive.fresh_children(&token, &target.id).await.unwrap()[0]
            .id
            .as_str(),
        "leaf"
    );
    assert!(log().is_empty());
    drop((drive, state));
    let state = Profile::open(&root).unwrap().0;
    let pending = state.pending(&f.owner.id).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].phase, "uncertain");
    assert!(state.enqueue(pending[0].intent.clone()).is_err());
    assert!(log().is_empty());
}

#[tokio::test]
async fn stale_or_duplicate_trash_selections_cannot_authorize_restore() {
    use revolution_drive_application::use_cases::DriveTrash;
    use std::sync::atomic::Ordering;
    for changed in [false, true] {
        let f = Fixture::new();
        let token = f.tokens().access_token(&f.owner).await.unwrap();
        let tokens = f.tokens();
        let trash = DriveTrash::new(&tokens, &f.drive, &f.settings);
        f.drive.remove("sample");
        let entry = trash.list(&f.owner).await.unwrap().pop().unwrap();
        let wrong = account("other", "other@example.invalid");
        assert!(trash.restore_entry(&wrong, &entry).await.is_err());
        f.drive.trash_listing.store(2, Ordering::Relaxed);
        assert!(trash.restore_entry(&f.owner, &entry).await.is_err());
        assert!(f.drive.requests().is_empty());
        f.drive.trash_listing.store(0, Ordering::Relaxed);
        f.drive.restore(&token, &entry.item.id).await.unwrap();
        if changed {
            f.drive.set_content("sample", "cloud");
        }
        f.drive.remove("sample");
        let before = f.drive.requests();
        assert!(trash.restore_entry(&f.owner, &entry).await.is_err());
        assert_eq!(f.drive.requests(), before);
        f.drive.trash_listing.store(1, Ordering::Relaxed);
        let fresh = trash.list(&f.owner).await.unwrap().pop().unwrap();
        assert!(fresh.trashed_at.is_none());
        assert_eq!(
            trash.restore_entry(&f.owner, &fresh).await.unwrap(),
            fresh.item
        );
        assert_eq!(f.drive.requests().len(), before.len() + 1);
    }
}

#[tokio::test]
async fn lost_or_divergent_restore_keeps_the_selected_revision_without_replay() {
    use ports::Journal;
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::IndexedDrive;
    use std::sync::atomic::Ordering;
    for lost in [false, true] {
        let f = Fixture::new();
        let token = f.tokens().access_token(&f.owner).await.unwrap();
        f.drive.rename("sample", "a/b");
        f.drive.remove("sample");
        let selected = f.drive.trashed_items(&token).await.unwrap().pop().unwrap();
        f.drive.lose_response.store(lost, Ordering::Relaxed);
        f.drive.divergent_restore.store(!lost, Ordering::Relaxed);
        let root = f.tmp.path().join("profile");
        let (state, index) = Profile::initialize(&root).unwrap();
        let log = f.drive.mutation_log();
        let drive = IndexedDrive::new(
            f.drive,
            index,
            f.owner.id.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        assert!(
            drive
                .restore_observed(&token, &f.owner.id, &selected)
                .await
                .is_err()
        );
        assert!(
            drive
                .restore_observed(&token, &f.owner.id, &selected)
                .await
                .is_err()
        );
        drop((drive, state));
        let state = Profile::open(&root).unwrap().0;
        let pending = state.pending(&f.owner.id).unwrap();
        assert_eq!(pending.len(), 1);
        let op = &pending[0];
        assert_eq!(op.phase, "uncertain");
        assert_eq!(op.intent.action, "restore");
        assert_eq!(op.intent.item.as_ref(), Some(&selected.item.id));
        assert_eq!(op.intent.parent.as_ref(), selected.item.parents.first());
        assert_eq!(op.intent.provider_name.as_deref(), Some("a/b"));
        assert!(!op.intent.revision.is_empty());
        assert!(op.intent.digest.is_some());
        assert!(state.enqueue(op.intent.clone()).is_err());
        assert_eq!(log(), [("A".into(), "restore", "sample".into())]);
    }
}

#[tokio::test]
async fn stream_folder_trash_checks_nested_journal_evidence_and_reserves_children() {
    use ports::{Intent, Journal};
    use revolution_drive_application::streaming::IndexedDrive;
    for scenario in ["conflict", "uncertain", "pending", "sibling"] {
        let f = Fixture::new();
        let token = f.tokens().access_token(&f.owner).await.unwrap();
        let profile = f.tmp.path().join("profile");
        let (state, index) =
            revolution_drive_adapter_sqlite::Profile::initialize(&profile).unwrap();
        let account = &f.owner.id;
        let parent = DriveItemId::new("sub");
        let child = DriveItemId::new("child");
        let update = Intent::provider(account, "stream-update", Some(&child), Some(&parent), "");
        match scenario {
            "conflict" => state
                .conflict(
                    account,
                    Some(&child),
                    std::path::Path::new("edit"),
                    "staged-divergence",
                    "old",
                )
                .unwrap(),
            "uncertain" => {
                let op = state.enqueue(update.clone()).unwrap();
                state.dispatch(&op).unwrap();
                state.uncertain(&op).unwrap();
            }
            "pending" => {
                state
                    .enqueue(Intent::provider(
                        account,
                        "stream-create",
                        None,
                        Some(&parent),
                        "new",
                    ))
                    .unwrap();
            }
            _ => {
                state
                    .conflict(
                        account,
                        Some(&DriveItemId::new("unrelated")),
                        std::path::Path::new("other"),
                        "staged-divergence",
                        "old",
                    )
                    .unwrap();
            }
        }
        drop((state, index));
        let (state, index) = revolution_drive_adapter_sqlite::Profile::open(&profile).unwrap();
        let root = DriveItemId::new("root");
        let docs = f
            .drive
            .item(&token, &DriveItemId::new("docs"))
            .await
            .unwrap();
        let log = f.drive.mutation_log();
        f.drive
            .lose_response
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let drive = IndexedDrive::new(
            f.drive,
            index,
            account.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        assert!(
            drive
                .trash_observed(&token, &docs, &root, ports::TrashScope::Tree)
                .await
                .is_err()
        );
        if scenario == "sibling" {
            assert_eq!(log().len(), 1);
            drop((state, drive));
            let (state, _) = revolution_drive_adapter_sqlite::Profile::open(&profile).unwrap();
            assert!(state.enqueue(update).is_err());
            assert!(
                state
                    .enqueue(Intent::provider(
                        account,
                        "stream-create",
                        None,
                        Some(&root),
                        "separate"
                    ))
                    .is_ok()
            );
        } else {
            assert!(log().is_empty());
        }
    }
}

#[tokio::test]
async fn incomplete_digestless_download_preserves_the_previous_mapping_and_bytes() {
    for empty in [true, false] {
        let f = Fixture::new();
        f.pass().await;
        let saved = f.evidence("sample");
        let target = f.mapped("sample");
        f.drive
            .undigested("sample", "new remote content", true, empty);
        f.drive.corrupt_download("sample");
        let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute_confirmed(&f.owner, &SyncOptions::default(), &[], &|_| {})
            .await
            .unwrap();
        assert_eq!(report.failures.len(), 1);
        assert_eq!(fs::read(target).unwrap(), b"first");
        assert_eq!(f.evidence("sample"), saved);
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn final_mirror_publication_rechecks_pause_and_metadata_preserving_edits() {
    use ports::{FileWriter, LocalFileSystem};
    let f = Fixture::new();
    let state = f.state();
    let second = revolution_drive_adapter_sqlite::Profile::open(&f.tmp.path().join("profile"))
        .unwrap()
        .0;
    for pause in [true, false] {
        let path = f.tmp.path().join("destination");
        fs::write(&path, b"prior").unwrap();
        let initial = Filesystem.metadata(&path).unwrap().unwrap();
        let mut writer = Filesystem.begin_write(&path).await.unwrap();
        writer.write(b"remote").await.unwrap();
        state.check_dispatch().unwrap();
        let reached = std::sync::atomic::AtomicBool::new(false);
        let result = Filesystem
            .commit_checked(writer, initial.modified, || {
                reached.store(true, std::sync::atomic::Ordering::Relaxed);
                if pause {
                    second.manual_pause(true)?;
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    fs::write(&path, b"local").unwrap();
                    fs::File::open(&path)
                        .unwrap()
                        .set_modified(initial.modified)
                        .unwrap();
                    assert_eq!(Filesystem.metadata(&path).unwrap().unwrap(), initial);
                }
                state.check_dispatch()
            })
            .await;
        assert!(reached.load(std::sync::atomic::Ordering::Relaxed));
        assert!(result.is_err());
        assert_eq!(
            fs::read(&path).unwrap(),
            if pause { b"prior" } else { b"local" }
        );
        if pause {
            second.manual_pause(false).unwrap();
        }
    }
}

#[tokio::test]
async fn filtered_mirror_identity_does_not_authorize_deletion_or_path_reuse() {
    for missing in [false, true] {
        let mut f = Fixture::new();
        f.pass().await;
        let saved = f.evidence("sample");
        let target = f.mapped("sample");
        if missing {
            fs::remove_file(&target).unwrap();
        }
        f.drive.hide_content("sample");
        f.drive = f.drive.with_content("docs", "0", "résumé.txt", "other");
        for _ in 0..2 {
            let result =
                SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
                    .execute(&f.owner, &SyncOptions::default(), &|_| {})
                    .await;
            assert!(result.is_err());
            assert_eq!(f.evidence("sample"), saved);
            assert_eq!(target.exists(), !missing);
            if !missing {
                assert_eq!(fs::read(&target).unwrap(), b"first");
            }
            assert!(f.drive.requests().is_empty());
        }
        if !missing {
            f.drive.set_content("sample", "first");
            f.pass().await;
            assert_eq!(f.mapped("sample"), target);
            assert_eq!(fs::read(f.mapped("0")).unwrap(), b"other");
        }
    }
}

#[tokio::test]
async fn overlapping_mirror_selections_require_complete_stable_membership() {
    let mut f = Fixture::new();
    f.drive = f
        .drive
        .with_folder("root", "deep", "Deep")
        .with_folder("deep", "a", "A")
        .with_content("deep", "leaf", "Leaf", "preserved");
    let mut settings = f.settings.load().unwrap();
    settings.select(&f.owner.id, DriveItemId::new("a"));
    settings.select(&f.owner.id, DriveItemId::new("deep"));
    f.settings.save(&settings).unwrap();
    f.pass().await;
    let saved = f.evidence("leaf");
    let target = f.mapped("leaf");
    f.drive
        .subtree_race
        .store(2, std::sync::atomic::Ordering::Relaxed);
    let result = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await;
    assert!(result.is_err());
    assert_eq!(f.evidence("leaf"), saved);
    assert_eq!(fs::read(target).unwrap(), b"preserved");
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn mirror_revision_change_before_session_preserves_both_copies() {
    let f = Fixture::new();
    f.pass().await;
    let first = f.evidence("sample");
    let path = f.mapped("sample");
    fs::write(&path, "new local bytes").unwrap();
    f.drive
        .change_before_session
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    assert_eq!(report.failures.len(), 1);
    assert_eq!(f.evidence("sample"), first);
    assert!(f.drive.requests().is_empty());
    assert_eq!(f.drive.raw("sample"), b"other");
    assert_eq!(fs::read(path).unwrap(), b"new local bytes");
    let pending = f.state().journal().unwrap().pending(&f.owner.id).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].phase, "uncertain");
}

#[tokio::test]
async fn manual_reappearance_and_verified_digestless_restore_retire_stale_prompts() {
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    for manual in [true, false] {
        let f = Fixture::new();
        if !manual {
            f.drive.undigested("sample", "first", true, false)
        }
        f.pass().await;
        let path = f.mapped("sample");
        let _held = fs::File::open(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(f.pass().await.conflicts.len(), 1);
        if manual {
            fs::write(&path, "first").unwrap();
            f.idle().await;
        } else {
            let restored =
                SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
                    .execute(
                        &f.owner,
                        &SyncOptions {
                            deletions: revolution_drive_application::use_cases::Deletions::Restore,
                            ..Default::default()
                        },
                        &|_| {},
                    )
                    .await
                    .unwrap();
            assert_eq!(restored.downloaded, 1);

            assert_eq!(f.evidence("sample").1.remote_md5, None);
        }
        assert_eq!(fs::read(f.mapped("sample")).unwrap(), b"first");
        f.state().create_backup().unwrap();
        let root = f.tmp.path().join("profile");
        fs::remove_file(root.join("state.sqlite3")).unwrap();
        assert!(Profile::open(&root).is_err());
        let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
        let inputs = recovery::inventory(
            &root,
            &accounts,
            &f.settings,
            &f.tokens(),
            &f.drive,
            &Filesystem,
        )
        .await
        .unwrap();
        let mut review = recovery::compare(&root, inputs).unwrap();
        assert!(!review.ready());

        // Without a provider digest the inventory and the saved row are
        // still unmatched. No additional unanswered deletion may remain.
        assert_eq!(review.details().1, if manual { 0 } else { 2 });
        assert!(!review.ready());
        review.acknowledge();
        assert_eq!(review.ready(), manual);
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn unchanged_returned_file_and_subtree_close_only_verified_prompts() {
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    for id in ["sample", "sub"] {
        let f = Fixture::new();
        f.pass().await;
        let old = f.evidence(id);
        let path = f.mapped(id);
        let parked = f.tmp.path().join("parked");
        fs::rename(&path, &parked).unwrap();
        assert_eq!(f.pass().await.conflicts.len(), 1);
        assert!(
            f.state()
                .journal()
                .unwrap()
                .deletion_prompts(&f.owner.id)
                .unwrap()
                .contains(&DriveItemId::new(id))
        );
        fs::rename(&parked, &path).unwrap();
        f.idle().await;
        assert_eq!(old, f.evidence(id));
        assert!(
            f.state()
                .journal()
                .unwrap()
                .deletion_prompts(&f.owner.id)
                .unwrap()
                .is_empty()
        );
        f.state().create_backup().unwrap();
        let root = f.tmp.path().join("profile");
        fs::remove_file(root.join("state.sqlite3")).unwrap();
        assert!(Profile::open(&root).is_err());
        let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
        let inputs = recovery::inventory(
            &root,
            &accounts,
            &f.settings,
            &f.tokens(),
            &f.drive,
            &Filesystem,
        )
        .await
        .unwrap();
        let mut review = recovery::compare(&root, inputs).unwrap();
        assert!(!review.ready());
        assert_eq!(review.details().1, 0);
        assert!(!review.ready());
        review.acknowledge();
        assert!(review.ready());
        assert!(Profile::open(&root).is_err());
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn edited_return_with_preserved_mtime_blocks_the_cursor_across_restart() {
    use ports::LocalFileSystem;
    for (root, file, changed, original, sibling) in [
        ("sample", "sample", "other", "first", "child"),
        ("sub", "child", "edited", "nested", "sample"),
    ] {
        let f = Fixture::new();
        f.pass().await;
        f.state().set_cursor(&f.owner.id, "previous").unwrap();
        let path = f.mapped(root);
        let target = f.mapped(file);
        let before = Filesystem.metadata(&target).unwrap().unwrap();
        let prior = f.evidence(file);
        let parked = f.tmp.path().join("parked");
        fs::rename(&path, &parked).unwrap();
        assert_eq!(f.pass().await.conflicts.len(), 1);
        let edit = if root == file {
            parked.clone()
        } else {
            parked.join("inner")
        };
        fs::write(&edit, changed).unwrap();
        fs::File::open(&edit)
            .unwrap()
            .set_modified(before.modified)
            .unwrap();
        fs::rename(&parked, &path).unwrap();
        assert_eq!(Filesystem.metadata(&target).unwrap().unwrap(), before);
        fs::write(f.mapped(sibling), "independent edit").unwrap();
        for _ in 0..2 {
            let report = f.pass().await;
            assert!(report.conflicts.iter().any(|entry| entry.path == target
                && entry.reason
                    == revolution_drive_application::use_cases::ConflictReason::LocalVersion));
            let state = f.state();
            assert!(state.set_cursor(&f.owner.id, "unsafe").is_err());
            assert_eq!(
                state.cursor(&f.owner.id).unwrap().as_deref(),
                Some("previous")
            );
            assert!(
                state
                    .journal()
                    .unwrap()
                    .unresolved(&f.owner.id)
                    .unwrap()
                    .iter()
                    .any(|hold| hold.item.as_ref() == Some(&DriveItemId::new(file)))
            );
            drop(state);
            assert_eq!(f.evidence(file), prior);
            assert_eq!(fs::read(&target).unwrap(), changed.as_bytes());
            assert_eq!(f.drive.raw(file), original.as_bytes());
            assert_eq!(f.drive.raw(sibling), b"independent edit");
            assert_eq!(f.drive.requests(), [("A".into(), "update", sibling.into())]);
        }
    }
}

#[tokio::test]
async fn provider_absence_after_ask_preserves_local_copies_and_mappings() {
    for (root, hidden, parent) in [
        ("sample", "sample", "docs"),
        ("sub", "sub", "docs"),
        ("sub", "child", "sub"),
    ] {
        for returned in [true, false] {
            let f = Fixture::new();
            f.pass().await;
            let file = if root == "sample" { "sample" } else { "child" };
            let original = f.evidence(root);
            let saved = f.evidence(file);
            let bytes = f.drive.raw(file);
            let path = f.mapped(root);
            let copy = f.mapped(file);
            let parked = f.tmp.path().join("parked");
            fs::rename(&path, &parked).unwrap();
            assert_eq!(f.pass().await.conflicts.len(), 1);
            if returned {
                fs::rename(&parked, &path).unwrap();
            }
            f.drive.move_to(hidden, "root");
            for _ in 0..2 {
                assert!(!f.pass().await.conflicts.is_empty());
                assert_eq!(f.evidence(root), original);
                assert_eq!(f.evidence(file), saved);
                assert_eq!(copy.exists(), returned);
                if returned {
                    assert_eq!(fs::read(&copy).unwrap(), bytes)
                }
                assert!(f.drive.requests().is_empty());
                let state = f.state();
                assert!(state.remove(&f.owner.id, &saved.1.id).is_err());
                assert!(state.set_cursor(&f.owner.id, "unverified").is_err());
            }
            f.drive.move_to(hidden, parent);
            if !returned {
                assert!(!f.pass().await.conflicts.is_empty());
                fs::rename(&parked, &path).unwrap();
            }
            assert!(f.pass().await.conflicts.is_empty());
            assert_eq!(fs::read(copy).unwrap(), bytes);
            f.state().set_cursor(&f.owner.id, "verified").unwrap();
            assert!(f.drive.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn stream_recovery_rejects_repeated_contradictory_ids_and_disconnected_aliases() {
    use ports::DriveIndex;
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    use revolution_drive_domain::SyncMode;
    let f = Fixture::new();
    let mut settings = f.settings.load().unwrap();
    settings.set_mode(&f.owner.id, SyncMode::Stream);
    f.settings.save(&settings).unwrap();
    let root = f.tmp.path().join("profile");
    let (state, index) = Profile::initialize(&root).unwrap();
    index
        .set_local_names(
            &f.owner.id,
            &DriveItemId::new("docs"),
            &[(DriveItemId::new("sample"), "résumé.txt".to_owned())]
                .into_iter()
                .collect(),
        )
        .unwrap();
    state.create_backup().unwrap();
    drop(index);
    drop(state);
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(&root).is_err());
    let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
    for mode in [1, 1, 2, 0] {
        f.drive
            .alternate_inventory
            .store(mode, std::sync::atomic::Ordering::Relaxed);
        let inputs = recovery::inventory(
            &root,
            &accounts,
            &f.settings,
            &f.tokens(),
            &f.drive,
            &Filesystem,
        )
        .await;
        if mode == 1 {
            assert!(inputs.is_err());
            continue;
        }
        let mut review = recovery::compare(&root, inputs.unwrap()).unwrap();
        assert!(!review.ready());
        assert_eq!(review.details().1, usize::from(mode == 2));
        review.acknowledge();
        assert_eq!(review.ready(), mode == 0);
    }
    assert!(f.drive.requests().is_empty());
    assert!(Profile::open(&root).is_err());
}

#[tokio::test]
async fn stream_creation_receipts_preserve_known_ids_and_accept_a_matching_early_feed() {
    use ports::{DriveIndex, ItemChange, PortError, UploadTarget};
    use revolution_drive_adapter_sqlite::{Profile, SqliteDriveIndex};
    use revolution_drive_application::streaming::IndexedDrive;
    use revolution_drive_domain::{DriveItem, ItemKind};
    use std::sync::Arc;
    struct Stage {
        digest: String,
        assignment: Option<&'static str>,
        early: Option<(
            Arc<SqliteDriveIndex>,
            revolution_drive_domain::AccountId,
            DriveItem,
        )>,
        done: bool,
    }
    impl ports::FileReader for Stage {
        fn stage_key(&self) -> Option<&str> {
            Some("pending")
        }
        fn stage_digest(&self) -> Option<&str> {
            Some(&self.digest)
        }
        async fn read(&mut self, out: &mut [u8]) -> Result<usize, PortError> {
            if self.done {
                return Ok(0);
            }
            if let Some((index, account, item)) = self.early.take() {
                let parent = item.parents[0].clone();
                let id = item.id.clone();
                index.apply(&account, &[ItemChange::Changed(item)], Some("early"))?;
                if let Some(name) = self.assignment {
                    index.set_local_names(
                        &account,
                        &parent,
                        &[(id, name.to_owned())].into_iter().collect(),
                    )?;
                }
            }
            self.done = true;
            out[0] = 1;
            Ok(1)
        }
    }
    for mode in [
        "wrong",
        "folder",
        "early",
        "displayed",
        "wrong-display",
        "parent-only",
        "known",
        "matching-alias",
        "alias",
        "contradiction",
    ] {
        let f = Fixture::new();
        let token = f.tokens().access_token(&f.owner).await.unwrap();
        let account = &f.owner.id;
        let root = f.tmp.path().join("profile");
        let (state, index) = Profile::initialize(&root).unwrap();
        let index = Arc::new(index);
        let drives = f.drive.drives(&token).await.unwrap();
        let mut items = f.drive.items_in(&token, &drives[0]).await.unwrap();
        let parent = DriveItemId::new("docs");
        let digest = fakes::md5_hex(&[1]);
        let mut receipt = DriveItem {
            id: DriveItemId::new("new-1"),
            name: "new".into(),
            kind: ItemKind::File {
                size: 1,
                md5: Some(digest.clone()),
            },
            parents: vec![parent.clone()],
            modified: std::time::UNIX_EPOCH,
            capabilities: Default::default(),
        };
        if mode == "known" {
            items.push(receipt.clone());
        }
        index
            .rebuild(
                account,
                &drives,
                &items,
                "known",
                std::time::SystemTime::now(),
            )
            .unwrap();
        if matches!(mode, "alias" | "matching-alias") {
            index
                .set_local_names(
                    account,
                    &parent,
                    &[(
                        receipt.id.clone(),
                        if mode == "matching-alias" {
                            "new"
                        } else {
                            "archived"
                        }
                        .to_owned(),
                    )]
                    .into_iter()
                    .collect(),
                )
                .unwrap();
        }
        let original = index
            .projected(account, &DriveItemId::new("child"))
            .unwrap()
            .unwrap();
        if matches!(mode, "wrong" | "folder") {
            f.drive
                .divergent_upload
                .store(3, std::sync::atomic::Ordering::Relaxed);
        }
        let log = f.drive.mutation_log();
        let drive = IndexedDrive::new(
            f.drive,
            index.clone(),
            account.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        if mode == "contradiction" {
            receipt.name = "other".into();
        }
        if mode == "parent-only" {
            receipt.parents = vec![receipt.id.clone()];
            receipt.id = DriveItemId::new("other");
        }
        let mut reader = Stage {
            digest,
            assignment: match mode {
                "displayed" => Some("new"),
                "wrong-display" => Some("unrelated"),
                _ => None,
            },
            early: matches!(
                mode,
                "early" | "displayed" | "wrong-display" | "contradiction" | "parent-only"
            )
            .then(|| (index.clone(), account.clone(), receipt)),
            done: false,
        };
        let result = if mode == "folder" {
            drive.create_folder(&token, &parent, "new").await
        } else {
            drive
                .upload(
                    &token,
                    UploadTarget::New {
                        parent: &parent,
                        name: "new",
                    },
                    1,
                    std::time::UNIX_EPOCH,
                    &mut reader,
                )
                .await
        };
        assert_eq!(
            result.is_ok(),
            matches!(mode, "early" | "displayed"),
            "{mode}"
        );
        drop(drive);
        drop(reader);
        drop(index);
        drop(state);
        let (state, index) = Profile::open(&root).unwrap();
        assert_eq!(
            index.projected(account, &original.id).unwrap(),
            Some(original)
        );
        let pending = state.journal().unwrap().pending(account).unwrap();
        if matches!(mode, "early" | "displayed") {
            assert!(pending.is_empty());
            assert_eq!(index.status(account).unwrap().unwrap().cursor, "early");
        } else {
            assert_eq!(pending.len(), 1, "{mode}");
            assert_eq!(pending[0].phase, "uncertain");
            if mode != "folder" {
                assert_eq!(pending[0].intent.stage.as_deref(), Some("pending"));
            }
            if mode == "contradiction" {
                assert_eq!(
                    index
                        .projected(account, &DriveItemId::new("new-1"))
                        .unwrap()
                        .unwrap()
                        .name,
                    "other"
                );
            }
        }
        assert_eq!(log().len(), 1);
    }
}

#[tokio::test]
async fn contradictory_mirror_membership_or_length_cannot_approve_recovery() {
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    let f = Fixture::new();
    f.pass().await;
    f.state().create_backup().unwrap();
    let root = f.tmp.path().join("profile");
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(&root).is_err());
    let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
    let credentials = f.tokens();
    let capture = || {
        recovery::inventory(
            &root,
            &accounts,
            &f.settings,
            &credentials,
            &f.drive,
            &Filesystem,
        )
    };

    for (id, parents, original) in [
        ("docs", vec!["root", "sub"], vec!["root"]),
        ("sample", vec!["docs", "sub"], vec!["docs"]),
        ("root", vec!["docs"], vec![]),
    ] {
        f.drive.set_parents(id, &parents);
        for _ in 0..2 {
            assert!(capture().await.is_err());
        }
        f.drive.set_parents(id, &original);
    }
    f.drive.declare_size("sample", 6);
    for _ in 0..2 {
        let report = recovery::compare(&root, capture().await.unwrap()).unwrap();
        assert!(report.details().1 > 0);
        assert_eq!(report.rows().len(), report.unresolved());
        assert!(report.rows().iter().all(|d| d.reason.is_some()));
        assert!(!report.ready());
    }
    f.drive.declare_size("sample", 5);
    let mut clean = recovery::compare(&root, capture().await.unwrap()).unwrap();
    assert_eq!(clean.details().1, 0);
    assert!(!clean.ready());
    clean.acknowledge();
    assert!(clean.ready());
    f.drive.declare_size("sample", 4);
    assert!(clean.approve(&root, capture().await.unwrap()).is_err());
    assert!(Profile::open(&root).is_err());
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn reviewed_files_survive_restart_and_only_current_decisions_activate() {
    use revolution_drive_adapter_sqlite::{
        Profile,
        recovery::{self, Choice},
    };
    for (choice, version, change) in [
        (Choice::Local, 0, false),
        (Choice::Drive, 0, false),
        (Choice::Both, 0, false),
        (Choice::Local, 17, false),
        (Choice::Drive, 17, false),
        (Choice::Both, 17, false),
        (Choice::Drive, 18, false),
        (Choice::Local, 19, false),
        (Choice::Local, 20, false),
        (Choice::Local, 21, false),
        (Choice::Local, 22, false),
        (Choice::Local, 17, true),
        (Choice::Drive, 17, true),
        (Choice::Both, 17, true),
    ] {
        let f = Fixture::new();
        f.drive
            .recovery_version
            .store(version, std::sync::atomic::Ordering::Relaxed);
        f.pass().await;
        let path = f.mapped("sample");
        let root = f.tmp.path().join("profile");
        f.state().create_backup().unwrap();
        fs::write(&path, b"local edit").unwrap();
        f.drive.set_content("sample", "cloud");
        fs::remove_file(root.join("state.sqlite3")).unwrap();
        assert!(Profile::open(&root).is_err());
        let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
        let credentials = f.tokens();
        let capture = || {
            recovery::inventory(
                &root,
                &accounts,
                &f.settings,
                &credentials,
                &f.drive,
                &Filesystem,
            )
        };
        let mut review = recovery::compare(&root, capture().await.unwrap()).unwrap();
        assert!(review.decide(&root, &[0], choice).is_err());
        assert_eq!(review.details().1, 1);
        assert_eq!(review.inspect(&[0], choice), vec![0]);
        assert_eq!(review.decide(&root, &[0], choice).unwrap(), 1);
        assert!(!review.ready());
        review.acknowledge();
        assert!(review.ready());
        drop(review);
        assert!(Profile::open(&root).is_err());
        let mut review = recovery::compare(&root, capture().await.unwrap()).unwrap();
        assert_eq!(review.rows()[0].choice, choice);
        assert!(!review.ready());
        review.acknowledge();
        fs::write(&path, b"other edit").unwrap();
        assert!(review.approve(&root, capture().await.unwrap()).is_err());
        let mut review = recovery::compare(&root, capture().await.unwrap()).unwrap();
        assert_eq!(review.details().1, 1);
        assert_eq!(review.rows()[0].choice, Choice::Later);
        assert!(!review.ready());
        review.inspect(&[0], choice);
        review.decide(&root, &[0], choice).unwrap();
        review.acknowledge();
        let copy = review.rows()[0].detail.copy.clone().unwrap();
        assert_eq!(review.unresolved(), 0);
        review.approve(&root, capture().await.unwrap()).unwrap();
        assert!(f.drive.requests().is_empty());
        assert_eq!(fs::read(&path).unwrap(), b"other edit");
        if change {
            f.drive
                .recovery_version
                .store(version + 1, std::sync::atomic::Ordering::Relaxed);
            f.idle().await;
            assert_eq!(fs::read(&path).unwrap(), b"other edit");
            assert_eq!(f.drive.content("sample").unwrap(), "cloud");
            assert!(!root.join("recovery/displaced").exists());
            continue;
        }
        if (20..=22).contains(&version) {
            use std::sync::atomic::Ordering;
            let source = path.clone();
            let replace = move || fs::write(&source, b"newer edit").unwrap();
            match version {
                20 => *f.drive.before_session.lock().unwrap() = Some(Box::new(replace)),
                21 => *f.drive.after_chunk.lock().unwrap() = Some(Box::new(replace)),
                _ => f.drive.bump_after_chunk.store(true, Ordering::Relaxed),
            }
            f.drive.sent_parts.store(0, Ordering::Relaxed);
            let held =
                SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
                    .execute(&f.owner, &SyncOptions::default(), &|_| {})
                    .await
                    .unwrap();
            assert_eq!(held.failures.len(), 1);
            let started = version != 20;
            assert_eq!(
                f.drive.sent_parts.load(Ordering::Relaxed),
                usize::from(started)
            );
            assert_eq!(f.drive.requests().len(), usize::from(started));
            let status = f.state().uploads().unwrap().remove(0);
            assert_eq!(status.writes, u32::from(started));
            if started {
                assert_eq!(status.operation.phase, "uncertain")
            }
            assert_eq!(
                fs::read(&path).unwrap(),
                if version == 22 {
                    b"other edit"
                } else {
                    b"newer edit"
                }
            );
            assert_eq!(f.drive.content("sample").unwrap(), "cloud");
            continue;
        }
        if version == 19 {
            use std::sync::atomic::Ordering;
            f.drive.bump_before_session.store(true, Ordering::Relaxed);
            let held =
                SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
                    .execute(&f.owner, &SyncOptions::default(), &|_| {})
                    .await
                    .unwrap();
            assert_eq!(held.failures.len(), 1);
            assert_eq!(f.drive.recovery_version.load(Ordering::Relaxed), 20);
            assert!(f.drive.requests().is_empty());
            assert_eq!(f.state().uploads().unwrap()[0].writes, 0);
            assert_eq!(fs::read(&path).unwrap(), b"other edit");
            assert_eq!(f.drive.content("sample").unwrap(), "cloud");
            continue;
        }
        if version == 18 && choice == Choice::Drive {
            use ports::Journal;
            f.state().create_backup().unwrap();
            fs::remove_file(root.join("state.sqlite3")).unwrap();
            assert!(Profile::open(&root).is_err());
            let mut next = recovery::compare(&root, capture().await.unwrap()).unwrap();
            assert_eq!(next.rows().len(), 1);
            next.inspect(&[0], Choice::Local);
            next.decide(&root, &[0], Choice::Local).unwrap();
            next.acknowledge();
            next.approve(&root, capture().await.unwrap()).unwrap();
            let active = f.state().reviewed(&f.owner.id).unwrap();
            assert_eq!(active.len(), 1);
            assert_eq!(active[0].effect, "local");
            f.pass().await;
            assert_eq!(f.drive.content("sample").unwrap(), "other edit");
            continue;
        }
        if choice == Choice::Local && version == 0 {
            use std::{sync::atomic::Ordering, time::SystemTime};
            let before = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            f.drive.throttle_item.store(true, Ordering::Relaxed);
            let held =
                SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
                    .execute(&f.owner, &SyncOptions::default(), &|_| {})
                    .await
                    .unwrap();
            assert_eq!(held.failures.len(), 1);
            let status = f.state().uploads().unwrap().remove(0);
            assert!(status.deadline >= before + 120);
            assert_eq!((status.writes, status.probes), (0, 0));
            f.idle().await;
            assert_eq!(f.drive.throttled_reads.load(Ordering::Relaxed), 1);
            assert_eq!(fs::read(&path).unwrap(), b"other edit");
            assert_eq!(f.drive.content("sample").unwrap(), "cloud");
            assert!(f.drive.requests().is_empty());
            f.drive.throttle_item.store(false, Ordering::Relaxed);
            f.advance_upload_deadline();
        }
        f.pass().await;
        let expected = if choice == Choice::Local {
            "other edit"
        } else {
            "cloud"
        };
        assert_eq!(fs::read(&path).unwrap(), expected.as_bytes());
        assert_eq!(f.drive.content("sample").unwrap(), expected);
        if choice == Choice::Both {
            let full = f.settings.load().unwrap().account_dir(&f.owner).join(&copy);
            assert_eq!(fs::read(full).unwrap(), b"other edit");
            let db = rusqlite::Connection::open_with_flags(
                root.join("state.sqlite3"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            assert_eq!(db.query_row("SELECT COUNT(*) FROM operations WHERE intent='review-copy' AND path=?1 AND attempts=1 AND phase='confirmed' AND result_id='sample' AND digest IS NOT NULL AND revision LIKE '%sha256/%'",[copy.to_str().unwrap()],|r|r.get::<_,i64>(0)).unwrap(),1);
            let private = fs::read_dir(root.join("recovery/displaced"))
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&private).unwrap().permissions().mode() & 0o077,
                0
            );
            let record = fs::read_to_string(
                root.join("recovery/displaced-metadata")
                    .join(private.file_name().unwrap()),
            )
            .unwrap();
            assert!(
                record.contains(f.owner.id.as_str())
                    && record.contains("sample")
                    && record.contains("local")
                    && record.contains("version")
            );
            assert_eq!(fs::read(private).unwrap(), b"other edit");
            f.pass().await;
            let created = f
                .drive
                .find("docs", copy.file_name().unwrap().to_str().unwrap())
                .unwrap();
            assert_eq!(f.drive.content(created.id.as_str()).unwrap(), "other edit");
        } else {
            let held = fs::read_dir(root.join("recovery/displaced"))
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            assert_eq!(
                fs::read_to_string(held).unwrap(),
                if choice == Choice::Local {
                    "cloud"
                } else {
                    "other edit"
                }
            );
        }
        f.idle().await;
    }
}

#[tokio::test]
async fn one_review_holds_renames_and_filters_incompatible_bulk_decisions() {
    use revolution_drive_adapter_sqlite::{
        Profile,
        recovery::{self, Choice},
    };
    let mut f = Fixture::new();
    for n in 0..30 {
        f.drive = f
            .drive
            .with_content("docs", &format!("old{n}"), &format!("file{n}"), "old");
    }
    f.pass().await;
    let path = f.mapped("sample");
    f.state().create_backup().unwrap();
    let root = f.tmp.path().join("profile");
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(&root).is_err());
    for n in 0..30 {
        f.drive.rename(&format!("old{n}"), &format!("renamed{n}"));
    }
    for n in 0..100 {
        f.drive = f
            .drive
            .with_content("docs", &format!("later{n}"), &format!("new{n}"), "added");
    }
    fs::write(path, b"edit").unwrap();
    let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
    let credentials = f.tokens();
    let inputs = recovery::inventory(
        &root,
        &accounts,
        &f.settings,
        &credentials,
        &f.drive,
        &Filesystem,
    )
    .await
    .unwrap();
    let mut report = recovery::compare(&root, inputs).unwrap();
    let historical = report.details().1;
    assert!(historical >= 131);
    let all: Vec<_> = (0..report.rows().len()).collect();
    assert_eq!(report.inspect(&all, Choice::Drive).len(), 1);
    assert_eq!(report.decide(&root, &all, Choice::Drive).unwrap(), 1);
    assert_eq!(report.details().1, historical);
    assert_eq!(report.unresolved(), historical - 1);
    assert!(!report.ready());
    assert!(Profile::open(&root).is_err());
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn rejected_uploads_stop_after_four_writes_and_resume_only_on_explicit_retry() {
    use std::sync::atomic::Ordering;
    let f = Fixture::new();
    f.pass().await;
    f.drive.fail_uploads.store(true, Ordering::Relaxed);
    let path = f.mapped("sample");
    fs::write(&path, "keep this revision").unwrap();
    for round in 1..=4 {
        if round > 1 {
            f.advance_upload_deadline();
        }
        let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert_eq!(report.failures.len(), 1);
        let status = f.state().uploads().unwrap().remove(0);
        assert_eq!(
            (status.writes, status.probes, status.terminal),
            (round, 0, round == 4)
        );
        assert_eq!(status.operation.intent.account, f.owner.id);
        assert_eq!(
            status.operation.intent.item,
            Some(DriveItemId::new("sample"))
        );
        assert_eq!(fs::read(&path).unwrap(), b"keep this revision");
        f.pass().await;
        assert_eq!(f.drive.requests().len(), round as usize);
    }
    f.drive.fail_uploads.store(false, Ordering::Relaxed);
    let state = f.state();
    let op = &state.uploads().unwrap()[0].operation;
    state.retry_upload(op).unwrap();
    assert!(state.retry_upload(op).is_err());
    drop(state);
    assert_eq!(f.pass().await.uploaded, 1);
    assert!(f.state().uploads().unwrap().is_empty());
    assert_eq!(f.drive.requests().len(), 5);
    assert_eq!(f.drive.raw("sample"), b"keep this revision");
}

#[tokio::test]
async fn paused_sending_reconciles_in_the_same_process_without_replay() {
    use ports::{Intent, Journal};
    let f = Fixture::new();
    f.pass().await;
    let state = f.state();
    let mut intent = Intent::provider(
        &f.owner.id,
        "create",
        None,
        Some(&DriveItemId::new("docs")),
        "cancelled",
    );
    intent.path = "My Drive/Docs/cancelled".into();
    let op = state.enqueue(intent).unwrap();
    state.dispatch(&op).unwrap();
    state.manual_pause(true).unwrap();
    assert_eq!(state.pending(&f.owner.id).unwrap()[0].phase, "sending");
    state.manual_pause(false).unwrap();
    SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    let current = state.pending(&f.owner.id).unwrap().remove(0);
    assert_eq!(current.phase, "uncertain");
    assert_eq!(op.id, current.id);
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn touch_only_requires_approval_and_never_resends_identical_bytes() {
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    let f = Fixture::new();
    f.pass().await;
    let file = f.mapped("sample");
    f.state().create_backup().unwrap();
    let root = f.tmp.path().join("profile");
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(&root).is_err());
    let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
    let credentials = f.tokens();
    let capture = || {
        recovery::inventory(
            &root,
            &accounts,
            &f.settings,
            &credentials,
            &f.drive,
            &Filesystem,
        )
    };
    let touch = |n| {
        fs::File::open(&file)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(n))
            .unwrap()
    };
    touch(500);
    let mut report = recovery::compare(&root, capture().await.unwrap()).unwrap();
    assert_eq!(report.details().1, 0);
    assert!(!report.ready());
    report.acknowledge();
    assert!(report.ready());
    touch(600);
    assert!(report.approve(&root, capture().await.unwrap()).is_err());
    assert!(Profile::open(&root).is_err());
    let mut report = recovery::compare(&root, capture().await.unwrap()).unwrap();
    assert_eq!(report.details().1, 0);
    assert!(!report.ready());
    report.acknowledge();
    report.approve(&root, capture().await.unwrap()).unwrap();
    assert_eq!(
        f.evidence("sample").1.local_modified,
        file.metadata().unwrap().modified().unwrap()
    );
    f.idle().await;
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn first_update_lookup_honors_the_provider_deadline_in_mirror_and_stream() {
    use ports::{StagedFile, StagedTarget, StagingArea};
    use revolution_drive_application::streaming::{IndexedDrive, StreamState, StreamingDrive};
    use std::{sync::atomic::Ordering, time::SystemTime};
    let now = || {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let f = Fixture::new();
    f.pass().await;
    fs::write(f.mapped("sample"), b"edited").unwrap();
    let before = now();
    f.drive.throttle_item.store(true, Ordering::Relaxed);
    let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    assert_eq!(report.failures.len(), 1);
    let status = f.state().uploads().unwrap().remove(0);
    assert_eq!((status.writes, status.probes), (0, 0));
    assert!(status.deadline >= before + 120);
    f.pass().await;
    assert_eq!(f.drive.throttled_reads.load(Ordering::Relaxed), 1);
    assert!(f.drive.requests().is_empty());
    f.drive.throttle_item.store(false, Ordering::Relaxed);
    f.advance_upload_deadline();
    assert_eq!(f.pass().await.uploaded, 1);
    assert!(f.state().uploads().unwrap().is_empty());

    let f = Fixture::new();
    let staged = fakes::InMemoryStaging::default();
    let tokens = f.tokens();
    let stamp = SystemTime::now();
    let id = DriveItemId::new("sample");
    let original = f
        .drive
        .item(&tokens.access_token(&f.owner).await.unwrap(), &id)
        .await
        .unwrap();
    let revolution_drive_domain::ItemKind::File {
        md5: Some(base_version),
        ..
    } = original.kind
    else {
        panic!()
    };
    staged
        .create(&StagedFile {
            pending: true,
            editing: false,
            expected_parent: Some(DriveItemId::new("docs")),
            key: "edit".into(),
            name: original.name,
            target: StagedTarget::Existing { id, base_version },
            modified: stamp,
        })
        .unwrap();
    staged.write_at("edit", 0, b"edited").unwrap();
    let cache = fakes::InMemoryBlocks::default();
    let reads = f.drive.throttled_reads.clone();
    let profile = f.tmp.path().join("profile");
    let (state, index) = revolution_drive_adapter_sqlite::Profile::initialize(&profile).unwrap();
    f.drive.throttle_item.store(true, Ordering::Relaxed);
    let drive = IndexedDrive::new(
        f.drive,
        index,
        f.owner.id.clone(),
        fakes::InMemoryAccounts::with([f.owner.clone()]),
    );
    for _ in 0..3 {
        let mount = StreamState::new(Default::default());
        let client = StreamingDrive::new(
            &tokens,
            &drive,
            &cache,
            &f.settings,
            &staged,
            &mount,
            &f.owner,
            "copy".into(),
        );
        assert_eq!(client.recover().unwrap(), 1);
        assert!(client.upload_pending().await[0].1.is_err());
        let status = state.uploads().unwrap().remove(0);
        assert_eq!(
            (
                status.writes,
                status.probes,
                status.operation.phase.as_str()
            ),
            (0, 0, "retry")
        );
        assert!(status.deadline >= before + 120);
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        assert_eq!(staged.read_at("edit", 0, 6).unwrap(), b"edited");
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Gap {
    Matching,
    Cursor,
    Queued,
    Claimed,
    Stale,
    Returned,
    Offline,
}
async fn recovery_gap(gap: Gap, missing: bool, automatic: bool) {
    use ports::{Intent, Journal};
    use revolution_drive_adapter_sqlite::{
        Profile,
        recovery::{self, Incident},
        segments,
    };
    use revolution_drive_application::background::{BackgroundSync, SyncEvent, TickOptions};
    let f = Fixture::new();
    f.pass().await;
    let root = f.tmp.path().join("profile");
    let file = f.mapped("sample");
    let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
    let credentials = f.tokens();
    let state = f.state();
    let original = state.items(&f.owner.id).unwrap();
    let before = segments::status(&root).unwrap();
    if !automatic {
        state.create_backup().unwrap()
    }
    let mut op = None;
    if matches!(gap, Gap::Queued | Gap::Claimed | Gap::Stale) {
        let item = original
            .iter()
            .find(|row| row.id.as_str() == "sample")
            .unwrap();
        let intent = Intent {
            account: f.owner.id.clone(),
            drive: "root".into(),
            item: Some(item.id.clone()),
            parent: None,
            replacement: None,
            provider_name: None,
            action: "update".into(),
            path: item.path.clone(),
            revision: if gap == Gap::Stale {
                "synthetic".into()
            } else {
                item.revision()
            },
            stage: None,
            digest: item.remote_md5.clone(),
            version: None,
            source: None,
        };
        let saved = state.enqueue(intent).unwrap();
        if gap == Gap::Claimed {
            state.dispatch(&saved).unwrap()
        }
        let after = segments::status(&root).unwrap();
        assert_eq!(before.technical_generation, after.technical_generation);
        assert!(after.sync_generation > before.sync_generation);
        op = Some(saved.id);
    } else if gap != Gap::Matching {
        let service = BackgroundSync::new(
            &credentials,
            &f.drive,
            &Filesystem,
            &f.settings,
            &state,
            &accounts,
        );
        service
            .tick(&TickOptions::default(), &|ev| match ev {
                SyncEvent::CheckFailed(_, _) => panic!("poll failed"),
                SyncEvent::Finished(_, result) => {
                    let r = result.as_ref().unwrap();
                    assert_eq!(
                        (
                            r.downloaded,
                            r.uploaded,
                            r.removed,
                            r.trashed,
                            r.conflicts.len(),
                            r.failures.len()
                        ),
                        (0, 0, 0, 0, 0, 0)
                    )
                }
                _ => {}
            })
            .await
            .unwrap();
        assert!(state.cursor(&f.owner.id).unwrap().is_some());
        let after = segments::status(&root).unwrap();
        assert_eq!(before.technical_generation + 1, after.technical_generation);
        assert_eq!(before.sync_generation, after.sync_generation);
        assert!(state.pending(&f.owner.id).unwrap().is_empty());
    }
    assert_eq!(original, state.items(&f.owner.id).unwrap());
    let manual = root.join("backups/manual");
    let held = f.tmp.path().join("held");
    if gap == Gap::Returned {
        state.create_backup().unwrap();
        fs::create_dir(&held).unwrap();
        let recent = recovery::health(&root).unwrap().backups[0].id.clone();
        for ext in ["json", "sqlite3"] {
            let name = format!("{recent}.{ext}");
            fs::rename(manual.join(&name), held.join(name)).unwrap()
        }
    }
    drop(state);
    let path = root.join("state.sqlite3");
    if missing {
        fs::remove_file(&path).unwrap()
    } else {
        fs::write(&path, b"broken").unwrap()
    }
    assert!(Profile::open(&root).is_err());
    let incident = Incident::status(&root).unwrap().unwrap();
    assert!(!incident.needs_setup());
    assert!(incident.restored_commits.is_some());
    let gather = || {
        recovery::inventory(
            &root,
            &accounts,
            &f.settings,
            &credentials,
            &f.drive,
            &Filesystem,
        )
    };
    if gap == Gap::Offline {
        let detached = f.tmp.path().join("detached");
        fs::rename(&f.root, &detached).unwrap();
        assert_eq!(gather().await.unwrap_err(), recovery::InventoryError::Local);
        assert!(Profile::open(&root).is_err());
        fs::rename(detached, &f.root).unwrap();
    }
    if gap == Gap::Returned {
        let mut old = recovery::compare(&root, gather().await.unwrap()).unwrap();
        old.acknowledge();
        for entry in fs::read_dir(&held).unwrap() {
            let e = entry.unwrap();
            fs::rename(e.path(), manual.join(e.file_name())).unwrap()
        }
        if missing {
            assert!(Profile::open(&root).is_err())
        }
        Incident::redetect(&root).unwrap();
        let newer = Incident::status(&root).unwrap().unwrap();
        assert!(newer.generation > incident.generation);
        assert_ne!(newer.incident, incident.incident);
        assert!(old.approve(&root, gather().await.unwrap()).is_err());
    }
    let mut r = recovery::compare(&root, gather().await.unwrap()).unwrap();
    assert!(!r.ready());
    let differences = r.details().1;
    assert!(!r.ready());
    assert!(Profile::open(&root).is_err());
    r.acknowledge();
    assert!(f.drive.requests().is_empty());
    assert_eq!(fs::read(&file).unwrap(), b"first");
    if matches!(gap, Gap::Claimed | Gap::Stale) {
        assert!(
            r.rows()
                .iter()
                .any(|row| row.reason == Some("review-operation"))
        );
        assert!(!r.ready());
        assert!(r.approve(&root, gather().await.unwrap()).is_err());
        return;
    }
    assert_eq!(differences, 0);
    assert!(r.ready());
    r.approve(&root, gather().await.unwrap()).unwrap();
    let state = Profile::open(&root).unwrap().0;
    state.check_dispatch().unwrap();
    assert_eq!(state.items(&f.owner.id).unwrap(), original);
    assert!(state.cursor(&f.owner.id).unwrap().is_none());
    if let Some(id) = op {
        let db =
            rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap();
        let ok=db.prepare("SELECT 1 FROM operations JOIN upload_budget USING(operation_id) WHERE operation_id=?1 AND account_id='A' AND drive_id='root' AND item_id='sample' AND phase='preserved' AND attempts=0 AND writes=0 AND rounds=0 AND probes=0 AND retry_at=0 AND result_id IS NULL").unwrap().exists([&id]).unwrap();
        assert!(ok);
    }
    drop(state);
    f.idle().await;
    assert!(f.drive.requests().is_empty());
    assert_eq!(fs::read(file).unwrap(), b"first");
}
#[tokio::test]
async fn r1_matching_snapshot_needs_review() {
    recovery_gap(Gap::Matching, false, false).await
}
#[tokio::test]
async fn r3_background_cursor_restores_existing_root() {
    for missing in [true, false] {
        for automatic in [false, true] {
            recovery_gap(Gap::Cursor, missing, automatic).await
        }
    }
}
#[tokio::test]
async fn r4_queued_is_not_a_poll() {
    for gap in [Gap::Queued, Gap::Claimed, Gap::Stale] {
        recovery_gap(gap, false, false).await
    }
}
#[tokio::test]
async fn r5_returned_copy_expires_prior_review() {
    for missing in [true, false] {
        recovery_gap(Gap::Returned, missing, false).await
    }
}
#[tokio::test]
async fn r8_incomplete_root_blocks_until_rechecked() {
    recovery_gap(Gap::Offline, true, false).await
}

#[path = "file_operations/queued_edit.rs"]
mod queued_edit;
