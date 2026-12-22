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
