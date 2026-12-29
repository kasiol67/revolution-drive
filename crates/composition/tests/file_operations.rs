//! Exercise the real Mirror worker against disk, migrated SQLite and simulated Drive.
#[macro_use]
#[path = "../../adapter-sqlite/src/test_volume.rs"]
mod test_volume;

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
        assert_eq!(db.execute("UPDATE operations SET retry_at=0 WHERE intent IN ('create','update','stream-create','stream-update','mkdir','stream-mkdir') AND phase IN ('retry','uncertain')",[]).unwrap(),1);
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
    private_volume!();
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
        let counts = observed_counts(&f);
        assert_eq!(counts.total(), 1);
        assert_eq!(counts.categories, [1, 1, 0, 0, 0, 0]);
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
    private_volume!();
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
    private_volume!();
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

fn assert_move_only(report: &SyncReport, moves: usize) {
    assert_eq!(report.moved, moves);
    assert_eq!(
        (report.moved_in_drive, report.uploaded, report.downloaded),
        (0, 0, 0)
    );
    assert_eq!((report.removed, report.trashed), (0, 0));
    assert!(report.conflicts.is_empty() && report.conflict_copies.is_empty());
    assert!(report.file_failures.is_empty() && report.skipped.is_empty());
}

fn assert_move_receipt(f: &Fixture, id: &str, name: &str) {
    let db = rusqlite::Connection::open_with_flags(
        f.tmp.path().join("profile/state.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let expected = format!("My Drive/Docs/{name}");
    let (total, matching, open): (i64, i64, i64) = db
        .query_row(
            "SELECT count(*),sum(o.account_id='A' AND o.drive_id='root' AND o.parent_id='docs'
            AND o.item_id=?1 AND o.result_id=o.item_id AND o.provider_name=?2
            AND o.phase='confirmed' AND o.attempts=1 AND o.path=?3 AND s.path=o.path),
            (SELECT count(*) FROM conflicts WHERE decision IS NULL)
         FROM operations o LEFT JOIN synced_items s USING(account_id,item_id)
         WHERE o.intent='move-local'",
            rusqlite::params![id, name, expected],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((total, matching, open), (1, 1, 0));
}

#[tokio::test]
async fn fs03_plain_html_local_move_and_drive_rename_preserve_identity() {
    private_volume!();
    use std::os::unix::fs::MetadataExt;
    use std::sync::atomic::Ordering;
    for (old, new, data, counts) in [
        ("d.txt.html", "d.enc.html", "page", [1, 0, 0, 1, 0]),
        ("packet.bin", "packet.dat", "a\0b", [1, 0, 0, 1, 1]),
    ] {
        let mut f = Fixture::new();
        f.drive = f.drive.with_content("docs", "web", old, data);
        assert!(f.pass().await.conflicts.is_empty());
        f.check("web", old, data.as_bytes());
        let prior = f.evidence("web").1;
        let downloads = f.drive.download_calls.load(Ordering::SeqCst);
        fs::rename(f.root.join(old), f.root.join("Sub").join(old)).unwrap();
        f.drive.rename("web", new);
        for moves in [1, 0] {
            assert_move_only(&f.pass().await, moves);
            f.check("web", new, data.as_bytes());
            assert_move_receipt(&f, "web", new);
            let mut expected = prior.clone();
            expected.path = PathBuf::from("My Drive/Docs").join(new);
            assert_eq!(f.evidence("web").1, expected);
            let meta = fs::metadata(f.root.join(new)).unwrap();
            assert_eq!((meta.ino(), meta.nlink()), (prior.local_inode, 1));
            assert!(!f.root.join(old).exists());
            assert!(!f.root.join("Sub").join(old).exists());
            assert_eq!(fs::read_dir(&f.root).unwrap().count(), 3);
            assert_eq!(fs::read_dir(f.root.join("Sub")).unwrap().count(), 1);
            let token = f.tokens().access_token(&f.owner).await.unwrap();
            let drives = f.drive.drives(&token).await.unwrap();
            let items = f.drive.items_in(&token, &drives[0]).await.unwrap();
            assert_eq!(items.len(), 5);
            let file = f.drive.find("docs", new).unwrap();
            assert_eq!(file.id, prior.id);
            assert_eq!(file.parents, [DriveItemId::new("docs")]);
            assert_eq!(f.drive.download_calls.load(Ordering::SeqCst), downloads);
            assert!(f.drive.requests().is_empty() && f.drive.trashed().is_empty());
            assert_eq!(observed_counts(&f).by_rule, counts);
        }
    }
}

const SHORTCUT_URL: &str = "https://example.invalid/doc/native";

fn native_kind() -> revolution_drive_domain::ItemKind {
    revolution_drive_domain::ItemKind::GoogleDoc {
        url: SHORTCUT_URL.into(),
    }
}

fn shortcut_bytes(title: &str) -> Vec<u8> {
    revolution_drive_domain::local_name::google_doc_shortcut(title, SHORTCUT_URL).into_bytes()
}

fn shortcut_md5(title: &str) -> String {
    fakes::md5_hex(&shortcut_bytes(title))
}

async fn displaced_shortcut(
    old: &str,
    others: usize,
    collision: bool,
) -> (Fixture, ports::SyncedItem) {
    let mut f = Fixture::new();
    f.drive = f.drive.with_item("docs", "native", old, native_kind());
    if collision {
        f.drive = f.drive.with_item(
            "docs",
            "other",
            "same.txt",
            revolution_drive_domain::ItemKind::GoogleDoc {
                url: "https://example.invalid/doc/other".into(),
            },
        );
    }
    for i in 0..others {
        f.drive = f
            .drive
            .with_content("docs", &format!("r{i}"), &format!("r{i}.txt"), "data");
    }
    assert!(f.pass().await.conflicts.is_empty());
    let saved = f.evidence("native").1;
    let path = f.mapped("native");
    assert_eq!(fs::read(&path).unwrap(), shortcut_bytes(old));
    assert_eq!(saved.remote_md5, Some(shortcut_md5(old)));
    fs::rename(&path, f.root.join("Sub").join(path.file_name().unwrap())).unwrap();
    (f, saved)
}

fn check_refreshed(f: &Fixture, prior: &ports::SyncedItem, title: &str, filename: &str) {
    use ports::Journal;
    use std::os::unix::fs::MetadataExt;
    let target = f.root.join(filename);
    let bytes = shortcut_bytes(title);
    let digest = shortcut_md5(title);
    assert_eq!(fs::read(&target).unwrap(), bytes);
    let meta = fs::metadata(&target).unwrap();
    assert_eq!(meta.nlink(), 1);
    assert_eq!(fs::read_dir(f.root.join("Sub")).unwrap().count(), 1);
    let saved = f.evidence("native").1;
    assert_eq!(saved.id, prior.id);
    assert_eq!(saved.kind, ports::SyncedKind::GoogleDoc);
    assert_eq!(saved.selection, prior.selection);
    assert_eq!(saved.path, PathBuf::from("My Drive/Docs").join(filename));
    assert_eq!(saved.remote_md5.as_ref(), Some(&digest));
    assert_eq!(saved.local_inode, meta.ino());
    assert_eq!(saved.local_size, bytes.len() as u64);
    assert_eq!(saved.local_modified, meta.modified().unwrap());
    assert_eq!(saved.remote_modified, saved.local_modified);
    let state = f.state();
    assert!(state.pending(&f.owner.id).unwrap().is_empty());
    assert!(state.unresolved(&f.owner.id).unwrap().is_empty());
    let titles = state.shortcut_titles(&f.owner.id).unwrap();
    assert_eq!(
        titles.get(&("root".into(), saved.id.clone(), digest.clone())),
        Some(&Some(title.to_owned()))
    );
    // A second publication would produce another download or move receipt.
    let db = rusqlite::Connection::open_with_flags(
        f.tmp.path().join("profile/state.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let receipts: (i64, i64) = db
        .query_row(
            "SELECT count(*),sum(intent='move-local' AND drive_id='root' AND parent_id='docs'
           AND result_id=item_id AND provider_name=?1 AND path=?2 AND digest=?3
           AND revision=?4 AND phase='confirmed' AND attempts=1)
         FROM operations WHERE account_id='A' AND item_id='native'",
            rusqlite::params![title, saved.path.to_str(), digest, prior.revision()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(receipts, (2, 1));
    assert!(f.drive.requests().is_empty() && f.drive.trashed().is_empty());
}

// Shift only the discovery time in this disposable, unpaused profile. Expire
// even the combined window so the earlier literal extension cannot mask a miss.
fn expire_first_title(f: &Fixture) {
    revolution_drive_adapter_sqlite::Profile::age_title_fixture(&f.tmp.path().join("profile"))
        .unwrap();
}

fn rename_peers(f: &Fixture) {
    for i in 0..29 {
        f.drive.rename(&format!("r{i}"), &format!("r{i}.enc"));
    }
}

async fn shortcut_alarm(old: &str, middle: &str, last: &str, literal: bool) {
    use ports::{Change, MassFile};
    use revolution_drive_application::mass_changes::{Observation, merge};
    let (f, prior) = displaced_shortcut(old, 29, false).await;
    f.drive.rename("native", middle);
    let provider = f.drive.find("docs", middle).unwrap();
    assert_eq!(provider.id, prior.id);
    assert_eq!(provider.kind, native_kind());
    assert_eq!(provider.modified, prior.remote_modified);
    assert_move_only(&f.pass().await, 1);
    let filename = format!("{middle}.html");
    check_refreshed(&f, &prior, middle, &filename);
    assert!(!f.root.join(format!("{old}.html")).exists());
    assert_eq!(fs::read_dir(&f.root).unwrap().count(), 32);
    let first = observed_counts(&f);
    assert_eq!(first.by_rule, [1, 0, 0, 1, usize::from(literal)]);
    assert!(!first.triggered());
    if literal {
        expire_first_title(&f);
    }
    f.drive.rename("native", last);
    rename_peers(&f);
    let counts = blocked_mirror(&f).await;
    assert_eq!(counts.by_rule, [30, 0, 0, 30, 30]);
    assert_eq!(counts.categories, [0, 0, 0, 30, 30, 0]);
    assert_eq!(
        counts.rules().map(|r| r.reached()),
        [false, false, false, false, true]
    );
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(f.tmp.path().join("profile/installation.json")).unwrap())
            .unwrap();
    let events: Vec<Observation> = serde_json::from_value(record["observations"].clone()).unwrap();
    let at = record["mass_summary"]["at"].as_u64().unwrap();
    let batch: Vec<_> = std::iter::once(prior.id.clone())
        .chain((0..29).map(|i| DriveItemId::new(format!("r{i}"))))
        .map(|id| (MassFile::item("root", &id).unwrap(), Change::Extension))
        .collect();
    for row in merge(&[], &f.owner.id, &batch, at).unwrap() {
        assert!(events.contains(&row));
    }
    assert_eq!(
        events
            .iter()
            .filter(|row| row.1 == Change::Extension as u8)
            .count(),
        30
    );
    assert!(!f.root.join(format!("{last}.html")).exists());
    assert_eq!(
        fs::read(f.root.join(filename)).unwrap(),
        shortcut_bytes(middle)
    );
    for i in 0..29 {
        assert_eq!(fs::read(f.root.join(format!("r{i}.txt"))).unwrap(), b"data");
        assert!(!f.root.join(format!("r{i}.enc")).exists());
    }
}

#[tokio::test]
async fn fs03_shortcut_title_survives_move_before_extension_alarm() {
    private_volume!();
    shortcut_alarm("a.txt", "b.txt", "b.enc", false).await;
}

#[tokio::test]
async fn fs03_literal_shortcut_number_survives_expiry_before_extension_alarm() {
    private_volume!();
    shortcut_alarm("d.txt", "d.txt (2)", "z.txt", true).await;
}

#[tokio::test]
async fn fs03_technical_shortcut_number_keeps_twenty_nine_extensions_below_limit() {
    private_volume!();
    let (f, prior) = displaced_shortcut("d.txt", 29, true).await;
    f.drive.rename("native", "same.txt");
    assert_move_only(&f.pass().await, 1);
    check_refreshed(&f, &prior, "same.txt", "same.txt (2).html");
    let other = fs::read(f.root.join("same.txt.html")).unwrap();
    assert_eq!(observed_counts(&f).by_rule, [1, 0, 0, 1, 0]);
    expire_first_title(&f);
    f.drive.rename("native", "z.txt");
    rename_peers(&f);
    let report = f.pass().await;
    assert!(report.conflicts.is_empty());
    let counts = observed_counts(&f);
    assert_eq!(counts.by_rule, [30, 0, 0, 30, 29]);
    assert!(!counts.triggered());
    assert_eq!(
        fs::read(f.mapped("native")).unwrap(),
        shortcut_bytes("z.txt")
    );
    assert_eq!(fs::read(f.mapped("other")).unwrap(), other);
    for i in 0..29 {
        f.check(&format!("r{i}"), &format!("r{i}.enc"), b"data");
    }
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn fs03_refreshed_shortcut_is_idle_and_recovers_lossy_titles() {
    private_volume!();
    for (old, title, filename, changed) in [
        ("a.txt", "b.txt", "b.txt.html", false),
        ("a.txt", "b.q/x", "b.q／x.html", false),
        ("b.q／x", "b.q/x", "b.q／x.html", false),
        ("a.txt", "b.txt", "b.txt.html", true),
    ] {
        let (mut f, prior) = displaced_shortcut(old, 0, false).await;
        if changed {
            f.drive = f.drive.with_item("docs", "native", title, native_kind());
        } else {
            f.drive.rename("native", title);
        }
        let provider = f.drive.find("docs", title).unwrap();
        assert_eq!(provider.modified != prior.remote_modified, changed);
        assert_move_only(&f.pass().await, 1);
        let saved = f.evidence("native").1;
        assert_eq!(saved.remote_modified, provider.modified);
        check_refreshed(&f, &prior, title, filename);
        let counts = observed_counts(&f);
        assert_eq!(
            counts.by_rule,
            [
                1,
                usize::from(changed),
                0,
                1,
                usize::from(title.ends_with("/x"))
            ]
        );
        assert_move_only(&f.pass().await, 0);
        check_refreshed(&f, &prior, title, filename);
        assert_eq!(f.evidence("native").1, saved);
        assert_eq!(observed_counts(&f), counts);
        if title.ends_with("/x") {
            f.drive.rename("native", "z.q/x");
            assert!(f.pass().await.conflicts.is_empty());
            assert_eq!(
                fs::read(f.mapped("native")).unwrap(),
                shortcut_bytes("z.q/x")
            );
            assert_eq!(observed_counts(&f), counts);
        }
    }
}

fn edit_shortcut_in_place(path: &std::path::Path) -> Vec<u8> {
    let before = fs::metadata(path).unwrap();
    let mut bytes = fs::read(path).unwrap();
    bytes[0] = b'!';
    fs::write(path, &bytes).unwrap();
    fs::File::open(path)
        .unwrap()
        .set_modified(before.modified().unwrap())
        .unwrap();
    bytes
}

#[tokio::test]
async fn fs03_edited_displaced_shortcut_stays_local_across_restart() {
    private_volume!();
    use ports::Journal;
    let (f, prior) = displaced_shortcut("a.txt", 0, false).await;
    f.drive.rename("native", "b.txt");
    let source = f.root.join("Sub/a.txt.html");
    let edited = edit_shortcut_in_place(&source);
    for _ in 0..2 {
        let report = f.pass().await;
        assert!(report.conflicts.iter().any(|c| c.path == source));
        assert_eq!(
            (report.moved, report.downloaded, report.uploaded),
            (0, 0, 0)
        );
        assert_eq!(fs::read(&source).unwrap(), edited);
        assert!(!f.root.join("b.txt.html").exists());
        assert_eq!(f.evidence("native").1, prior);
        let state = f.state();
        assert!(state.pending(&f.owner.id).unwrap().is_empty());
        assert!(
            state
                .unresolved(&f.owner.id)
                .unwrap()
                .iter()
                .any(|c| c.item.as_ref() == Some(&prior.id)
                    && c.reason == "local-version"
                    && c.path.ends_with("Sub/a.txt.html"))
        );
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn fs03_shortcut_interruption_and_late_edit_never_confirm_stale_bytes() {
    private_volume!();
    use ports::{Journal, Mapping};
    use std::{sync::Arc, time::Duration};
    for (old, title, edit) in [
        ("a.txt", "b.txt", false),
        ("d.txt", "d.txt (2)", false),
        ("a.txt", "b.txt", true),
    ] {
        let (mut f, prior) = displaced_shortcut(old, 0, false).await;
        f.drive.rename("native", title);
        let target = f.root.join(format!("{title}.html"));
        let gate = Arc::new(tokio::sync::Barrier::new(2));
        f.drive.metadata_barrier = Some(gate.clone());
        let mut bytes = shortcut_bytes(old);
        {
            let state = f.state();
            let tokens = f.tokens();
            let sync = SyncAccount::new(&tokens, &f.drive, &Filesystem, &f.settings, &state);
            let options = SyncOptions::default();
            let pass = sync.execute(&f.owner, &options, &|_| {});
            tokio::pin!(pass);
            // Pass through the listing. Stop at the live provider read
            // after the actual rename and before local publication.
            let after_rename = async {
                loop {
                    gate.wait().await;
                    if target.exists() {
                        break;
                    }
                    gate.wait().await;
                }
            };
            tokio::select! {
                _ = after_rename => {},
                _ = &mut pass => panic!("missing shortcut refresh"),
                _ = tokio::time::sleep(Duration::from_secs(30)) => panic!("missing provider check"),
            }
            assert_eq!(fs::read(&target).unwrap(), bytes);
            assert_ne!(bytes, shortcut_bytes(title));
            assert!(!f.root.join("Sub").join(format!("{old}.html")).exists());
            if edit {
                bytes = edit_shortcut_in_place(&target);
                gate.wait().await;
                let report = tokio::time::timeout(Duration::from_secs(30), &mut pass)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    (report.moved, report.downloaded, report.failures.len()),
                    (0, 0, 1)
                );
                assert!(report.conflicts.iter().any(|c| c.path == target));
            }
            // Otherwise drop the in-flight worker exactly at the barrier.
        }
        f.drive.metadata_barrier = None;
        let pending = f.state().pending(&f.owner.id).unwrap();
        assert_eq!(pending.len(), 1);
        let op = &pending[0];
        assert_eq!(op.phase, "uncertain");
        assert_eq!(op.attempts, 1);
        assert_eq!(op.intent.action, "move-local");
        assert_eq!(op.intent.item.as_ref(), Some(&prior.id));
        assert_eq!(op.intent.provider_name.as_deref(), Some(title));
        assert_eq!(op.intent.digest, Some(shortcut_md5(title)));
        assert_eq!(op.intent.revision, prior.revision());
        assert_eq!(
            op.intent.path,
            PathBuf::from("My Drive/Docs").join(format!("{title}.html"))
        );
        // The old path-only save is a concrete negative control: correct
        // destination, but the bytes and recorded fingerprint still name old.
        let mut stale = prior.clone();
        stale.path = op.intent.path.clone();
        assert_ne!(stale.remote_md5, op.intent.digest);
        let state = f.state();
        assert!(
            state
                .confirm(op, &prior.id, &[Mapping::Save(stale.clone())])
                .is_err()
        );
        stale.remote_md5 = op.intent.digest.clone();
        assert!(
            state
                .confirm(op, &prior.id, &[Mapping::Save(stale.clone())])
                .is_err()
        );
        assert!(
            state
                .confirm(
                    op,
                    &prior.id,
                    &[Mapping::Save(stale.clone()), Mapping::Save(stale)]
                )
                .is_err()
        );
        drop(state);
        for _ in 0..2 {
            let report = f.pass().await;
            assert!(report.conflicts.iter().any(|c| c.path == target));
            assert_eq!(
                (report.moved, report.downloaded, report.uploaded),
                (0, 0, 0)
            );
            assert_eq!(fs::read(&target).unwrap(), bytes);
            assert_eq!(f.evidence("native").1, prior);
            assert_eq!(f.state().pending(&f.owner.id).unwrap(), pending);
            assert!(f.drive.requests().is_empty());
            let db = rusqlite::Connection::open_with_flags(
                f.tmp.path().join("profile/state.sqlite3"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            let reason = if edit {
                "local-version"
            } else {
                "unknown-outcome"
            };
            assert!(
                db.prepare(
                    "SELECT 1 FROM conflicts WHERE account_id='A' AND item_id='native'
                AND path=?1 AND reason=?2 AND decision IS NULL"
                )
                .unwrap()
                .exists(rusqlite::params![op.intent.path.to_str(), reason])
                .unwrap()
            );
        }
    }
}

#[tokio::test]
async fn fs03_folder_swap_preserves_children_and_new_upload_parent() {
    private_volume!();
    let mut f = Fixture::new();
    f.drive = f
        .drive
        .with_folder("docs", "other", "Other")
        .with_content("other", "second", "sibling", "two");
    f.pass().await;
    fs::write(f.root.join("Sub/new"), b"new").unwrap();
    f.drive.rename("sub", "Other");
    f.drive.rename("other", "Sub");
    let report = f.pass().await;
    assert_eq!(
        (report.moved, report.uploaded, report.downloaded),
        (2, 1, 0)
    );
    assert!(report.conflicts.is_empty());
    let new = f.drive.find("sub", "new").unwrap();
    assert_move_only(&f.pass().await, 0);
    // The local key of the file that travelled with Sub must no
    // longer contribute separately after the create receipt.
    let counts = observed_counts(&f);
    assert_eq!(counts.categories, [1, 0, 0, 0, 0, 3]);
    assert_eq!(counts.by_rule, [3, 0, 0, 0, 0]);
    assert_creation_tags(&f, &new.id);
    f.check("child", "Other/inner", b"nested");
    f.check("second", "Sub/sibling", b"two");
    f.check(new.id.as_str(), "Other/new", b"new");
    assert_eq!(f.drive.requests(), [("A".into(), "create", "sub".into())]);
    assert_eq!(fs::read_dir(&f.root).unwrap().count(), 3);
    let db = rusqlite::Connection::open_with_flags(
        f.tmp.path().join("profile/state.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let steps: (i64, i64) = db
        .query_row(
            "SELECT count(*),sum(path LIKE 'My Drive/Docs/.revolution-drive-move-%')
         FROM operations WHERE intent='move-local' AND phase='confirmed' AND item_id=result_id",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let stream = fs::read_to_string(f.tmp.path().join("profile/mass-activity/1-0.data")).unwrap();
    let mut endpoints = std::collections::BTreeSet::new();
    for line in stream.lines() {
        let row: serde_json::Value = serde_json::from_str(line).unwrap();
        let event = &row["Observed"];
        let step = &event["step"];
        if step["action"] == "move-local" {
            assert!(event["member"].is_array() && event["provider"].is_array());
            assert_eq!(event["folder"], step["item"]);
            endpoints.insert((
                step["from"].as_str().unwrap().to_owned(),
                step["to"].as_str().unwrap().to_owned(),
            ));
        } else if step["action"] == "create" {
            assert_eq!(step["parent"], "sub");
            assert_eq!(step["name"], "new");
            assert_eq!(step["from"], "My Drive/Docs/Sub/new");
            assert_eq!(step["to"], "My Drive/Docs/Other/new");
            assert_eq!(step["complete"], true);
        }
    }
    assert_eq!(
        endpoints,
        std::collections::BTreeSet::from([
            (
                "My Drive/Docs/Sub".to_owned(),
                "My Drive/Docs/Other".to_owned()
            ),
            (
                "My Drive/Docs/Other".to_owned(),
                "My Drive/Docs/Sub".to_owned()
            )
        ])
    );
    assert_eq!(steps, (3, 1));
}

#[tokio::test]
async fn fs03_restart_after_local_rename_reconciles_one_attempt() {
    private_volume!();
    use ports::{Intent, Journal, Mapping};
    let f = Fixture::new();
    f.pass().await;
    let (owner, saved) = f.evidence("sample");
    f.drive.rename("sample", "final.txt");
    let mut intent = Intent::provider(
        &owner,
        "move-local",
        Some(&saved.id),
        Some(&saved.selection),
        "final.txt",
    );
    intent.drive = "root".into();
    intent.path = "My Drive/Docs/final.txt".into();
    intent.revision = saved.revision();
    let state = f.state();
    let op = state.enqueue(intent).unwrap();
    state.dispatch(&op).unwrap();
    fs::rename(f.root.join("résumé.txt"), f.root.join("final.txt")).unwrap();
    assert!(
        state
            .confirm(&op, &saved.id, &[Mapping::Save(saved.clone())])
            .is_err()
    );
    assert_eq!(state.pending(&owner).unwrap()[0].phase, "sending");
    drop(state);

    let state = f.state();
    let pending = state.pending(&owner).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].phase, "uncertain");
    assert_eq!(pending[0].id, op.id);
    assert!(
        state
            .confirm(&pending[0], &saved.id, &[Mapping::Save(saved.clone())])
            .is_err()
    );
    assert_eq!(state.pending(&owner).unwrap(), pending);
    drop(state);
    assert_eq!(f.evidence("sample").1, saved);
    for _ in 0..2 {
        assert_move_only(&f.pass().await, 0);
        f.check("sample", "final.txt", b"first");
        assert_move_receipt(&f, "sample", "final.txt");
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn fs03_move_receipts_reject_missing_and_contradictory_mappings() {
    private_volume!();
    use ports::{Intent, Journal, Mapping::Save};
    for action in ["move-local", "move"] {
        let f = Fixture::new();
        f.pass().await;
        let (owner, root) = f.evidence("sub");
        let mut child = f.evidence("child").1;
        let mut outside = f.evidence("sample").1;
        let mut moved = root.clone();
        moved.path = "My Drive/Docs/Next".into();
        child.path = moved.path.join("inner");
        outside.path = moved.path.join("foreign");
        let mut intent = Intent::provider(
            &owner,
            action,
            Some(&root.id),
            Some(&root.selection),
            "Next",
        );
        intent.drive = "root".into();
        intent.path = moved.path.clone();
        intent.revision = root.revision();
        let state = f.state();
        let before = state.items(&owner).unwrap();
        let op = state.enqueue(intent).unwrap();
        state.dispatch(&op).unwrap();
        let sending = state.pending(&owner).unwrap();
        let mut wrong_selection = moved.clone();
        wrong_selection.selection = DriveItemId::new("elsewhere");
        let mut wrong_child = child.clone();
        wrong_child.path = moved.path.join("other");
        for bad in [
            vec![],
            vec![Save(child.clone())],
            vec![Save(root.clone()), Save(child.clone())],
            vec![Save(wrong_selection), Save(child.clone())],
            vec![Save(moved.clone())],
            vec![Save(moved.clone()), Save(child.clone()), Save(root.clone())],
            vec![Save(root.clone()), Save(child.clone()), Save(moved.clone())],
            vec![Save(moved.clone()), Save(wrong_child)],
            vec![Save(moved.clone()), Save(child.clone()), Save(outside)],
        ] {
            assert!(state.confirm(&op, &root.id, &bad).is_err());
        }
        let mut good = vec![Save(moved.clone()), Save(child.clone())];
        if action == "move" {
            // The provider receipt can refresh the main record after repath.
            moved.remote_modified += std::time::Duration::from_secs(1);
            good.push(Save(moved.clone()));
        }
        assert!(state.confirm(&op, &child.id, &good).is_err());
        assert_eq!(state.pending(&owner).unwrap(), sending);
        assert_eq!(state.items(&owner).unwrap(), before);
        // A matching receipt can still commit, and replay cannot change it.
        state.confirm(&op, &root.id, &good).unwrap();
        let committed = state.items(&owner).unwrap();
        assert!(committed.contains(&child) && committed.contains(&moved));
        state.confirm(&op, &root.id, &good).unwrap();
        assert!(state.confirm(&op, &root.id, &[Save(root.clone())]).is_err());
        assert_eq!(state.items(&owner).unwrap(), committed);
        assert!(state.pending(&owner).unwrap().is_empty());

        // The root's new path still belongs to it, even for a file receipt.
        let mut file = f.evidence("sample").1;
        let mut collision = Intent::provider(
            &owner,
            action,
            Some(&file.id),
            Some(&file.selection),
            "Next",
        );
        collision.drive = "root".into();
        collision.path = moved.path.clone();
        collision.revision = file.revision();
        file.path = moved.path.clone();
        let other = state.enqueue(collision).unwrap();
        state.dispatch(&other).unwrap();
        assert!(
            state
                .confirm(&other, &file.id, &[Save(file.clone())])
                .is_err()
        );
        assert_eq!(state.items(&owner).unwrap(), committed);
        assert_eq!(state.pending(&owner).unwrap().len(), 1);
    }
}

#[tokio::test]
async fn fs03_displaced_file_requires_evidence_beyond_matching_metadata() {
    private_volume!();
    for incoming in ["none", "file", "folder"] {
        let mut f = Fixture::new();
        f.pass().await;
        let saved = f.evidence("sample");
        let actual = f.root.join("Sub/local");
        fs::rename(f.mapped("sample"), &actual).unwrap();
        fs::write(&actual, b"other").unwrap();
        fs::File::open(&actual)
            .unwrap()
            .set_modified(saved.1.local_modified)
            .unwrap();
        f.drive.rename("sample", "final");
        f.drive = match incoming {
            "file" => f
                .drive
                .with_content("docs", "incoming", "résumé.txt", "new"),
            "folder" => f
                .drive
                .with_folder("docs", "incoming", "résumé.txt")
                .with_content("incoming", "inside", "nested", "new"),
            _ => f.drive,
        };
        for _ in 0..2 {
            let report = f.pass().await;
            assert!(report.conflicts.iter().any(|issue| issue.path == actual));
            assert!(!f.root.join("résumé.txt").exists());
            assert!(
                !f.state()
                    .items(&f.owner.id)
                    .unwrap()
                    .iter()
                    .any(|s| matches!(s.id.as_str(), "incoming" | "inside"))
            );
            assert_eq!(
                (report.moved, report.uploaded, report.downloaded),
                (0, 0, 0)
            );
            assert_eq!(f.evidence("sample"), saved);
            assert_eq!(fs::read(&actual).unwrap(), b"other");
            assert!(!f.root.join("final").exists());
            assert_eq!(f.drive.raw("sample"), b"first");
            assert!(f.drive.requests().is_empty());
        }
    }
}

fn writable_share(f: &Fixture, id: &str) {
    f.drive.set_capabilities(
        id,
        revolution_drive_domain::Capabilities {
            edit: true,
            trash: false,
            remove_from_my_drive: true,
        },
    );
}

async fn two_selections() -> Fixture {
    let mut f = Fixture::new();
    f.drive = f.drive.with_folder("root", "other", "Other");
    ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
        .select(&f.owner, &DriveItemId::new("other"))
        .await
        .unwrap();
    f
}

async fn disputed_child(left: &str, right: &str, old: &str, new: &str, file: bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut f = Fixture::new();
    f.drive = f
        .drive
        .with_folder("docs", "p", left)
        .with_folder("docs", "q", right)
        .with_folder("p", "c", old);
    writable_share(&f, "c");
    f.pass().await;
    let child = f.evidence("c");
    let path = f.mapped("p").join(new);
    let nested = path.join(if file { "subfolder" } else { "private" });
    fs::create_dir_all(&nested).unwrap();
    if file {
        fs::write(nested.join("private"), b"local only").unwrap();
        fs::write(path.join("direct"), b"local only").unwrap();
    }
    f.drive.rename("p", right);
    f.drive.rename("q", left);
    f.drive.rename("c", new);
    // Both entry points call this one-shot hook before checking their source.
    let attempted = std::sync::Arc::new(AtomicBool::new(false));
    let flag = attempted.clone();
    *f.drive.before_session.lock().unwrap() =
        Some(Box::new(move || flag.store(true, Ordering::SeqCst)));
    for _ in 0..2 {
        let report = f.pass().await;
        assert!(
            !attempted.load(Ordering::SeqCst),
            "unexpected request: {:?}",
            f.drive.requests()
        );
        assert!(f.drive.requests().is_empty() && f.drive.id_batches.lock().unwrap().is_empty());
        assert_eq!((report.uploaded, report.trashed, report.removed), (0, 0, 0));
        assert!(!report.conflicts.is_empty());
        assert_eq!(f.evidence("c"), child);
        assert!(nested.is_dir() && f.drive.find("c", "private").is_none());
        if file {
            assert_eq!(fs::read(nested.join("private")).unwrap(), b"local only");
            assert_eq!(fs::read(path.join("direct")).unwrap(), b"local only");
        }
    }
}

#[tokio::test]
async fn fs03_swapped_parents_block_disputed_mkdir() {
    private_volume!();
    disputed_child("Left", "Right", "A", "B", false).await;
}

#[tokio::test]
async fn fs03_swapped_parents_block_disputed_nested_upload() {
    private_volume!();
    disputed_child("P", "Q", "Left", "Right", true).await;
}

#[tokio::test]
async fn fs03_writable_shared_parent_follows_verified_swap() {
    private_volume!();
    let mut f = Fixture::new();
    f.drive = f
        .drive
        .with_folder("docs", "p", "P")
        .with_folder("docs", "q", "Q")
        .with_folder("p", "c", "Left");
    writable_share(&f, "c");
    f.pass().await;
    fs::create_dir(f.mapped("c").join("New")).unwrap();
    fs::write(f.mapped("c").join("New/data"), b"intended").unwrap();
    f.drive.rename("p", "Q");
    f.drive.rename("q", "P");
    f.drive.rename("c", "Right");
    let report = f.pass().await;
    assert!(report.conflicts.is_empty());
    assert_eq!(f.mapped("c"), f.root.join("Q/Right"));
    let parent = f.drive.find("c", "New").unwrap().id;
    let id = f.drive.find(parent.as_str(), "data").unwrap().id;
    assert_eq!(
        f.drive.requests(),
        [
            ("A".into(), "mkdir", "c".into()),
            ("A".into(), "create", parent.to_string())
        ]
    );
    f.check(id.as_str(), "Q/Right/New/data", b"intended");
    assert_move_only(&f.pass().await, 0);
}

#[tokio::test]
async fn fs03_interrupted_swap_preserves_selected_temporary_file() {
    private_volume!();
    use ports::Journal;
    let mut f = two_selections().await;
    f.drive = f
        .drive
        .with_content("docs", "a", "a", "alpha")
        .with_content("other", "z", "z", "first");
    f.pass().await;
    let other = f.mapped("other");
    let a = f.evidence("a").1;
    let z = f.evidence("z").1;
    fs::rename(f.mapped("a"), other.join("local")).unwrap();
    let edit = other.join("edited");
    fs::rename(f.mapped("z"), &edit).unwrap();
    fs::write(&edit, b"other").unwrap();
    fs::File::open(&edit)
        .unwrap()
        .set_modified(z.local_modified)
        .unwrap();
    f.drive.move_to("a", "other");
    f.drive.rename("a", "z");
    f.drive.move_to("z", "docs");
    f.drive.rename("z", "a");
    let report = f.pass().await;
    assert!(report.conflicts.iter().any(|c| c.path == edit));
    let step = f.evidence("a").1;
    let temp = other.join(".revolution-drive-move-a");
    assert_eq!(f.mapped("a"), temp);
    assert_eq!(step.local_inode, a.local_inode);
    assert_eq!(f.evidence("z").1, z);
    assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
    let result = ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
        .deselect(&f.owner, &DriveItemId::new("docs"), LocalCopies::Remove)
        .unwrap();
    assert!(result.failures.is_empty());
    assert!(temp.is_file(), "removal crossed the selection boundary");
    assert_eq!(step.selection.as_str(), "other");
    assert_eq!(f.evidence("a").1, step);
    let db = rusqlite::Connection::open_with_flags(
        f.tmp.path().join("profile/state.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let confirmed:i64=db.query_row("SELECT count(*) FROM operations WHERE account_id='A' AND drive_id='root' AND item_id='a' AND result_id='a' AND parent_id='other' AND intent='move-local' AND phase='confirmed' AND attempts=1 AND path=?1",[step.path.to_str().unwrap()],|r|r.get(0)).unwrap();
    assert_eq!(confirmed, 1);
    drop(db);
    let settings = f.settings.load().unwrap();
    assert!(!settings.is_selected(&f.owner.id, &DriveItemId::new("docs")));
    assert!(settings.is_selected(&f.owner.id, &step.selection));
    assert!(!f.pass().await.conflicts.is_empty());
    assert_eq!(fs::read(f.mapped("a")).unwrap(), b"alpha");
    assert_eq!(f.evidence("a").1.selection.as_str(), "other");
    assert_eq!(fs::read(edit).unwrap(), b"other");
    assert_eq!(f.drive.raw("a"), b"alpha");
    assert_eq!(f.drive.raw("z"), b"first");
    assert!(f.drive.requests().is_empty());
}

async fn cross_folder(outgoing: bool, interrupted: bool) {
    use ports::{Intent, Journal, Mapping};
    let mut f = two_selections().await;
    f.drive = f
        .drive
        .with_folder("sub", "deep", "Deep")
        .with_content("deep", "leaf", "leaf", "bytes");
    writable_share(&f, "other");
    f.pass().await;
    let original = f.evidence("sub").1;
    let leaf = f.evidence("leaf").1;
    for parent in ["other", "docs"] {
        let dest = f.mapped(parent).join("Sub");
        let (owner, saved) = f.evidence("sub");
        let current = f.mapped("sub");
        let target = DriveItemId::new(parent);
        let before = f.drive.requests().len();
        let state = f.state();
        let mut op = None;
        if interrupted {
            let mut intent = Intent::provider(
                &owner,
                if outgoing { "move" } else { "move-local" },
                Some(&saved.id),
                Some(&target),
                "Sub",
            );
            intent.drive = "root".into();
            intent.path = f.evidence(parent).1.path.join("Sub");
            intent.revision = saved.revision();
            let pending = state.enqueue(intent).unwrap();
            state.dispatch(&pending).unwrap();
            op = Some(pending);
        }
        if outgoing || interrupted {
            fs::rename(&current, &dest).unwrap();
        }
        if !outgoing || interrupted {
            f.drive.move_to("sub", parent);
        }
        if let Some(op) = op {
            let prior = state.items(&owner).unwrap();
            let bad = prior
                .iter()
                .filter(|row| row.path.starts_with(&saved.path))
                .map(|row| {
                    let mut next = row.clone();
                    next.path = op
                        .intent
                        .path
                        .join(row.path.strip_prefix(&saved.path).unwrap());
                    if row.id == saved.id {
                        next.path = op.intent.path.clone();
                    }
                    if row.id.as_str() != "leaf" {
                        next.selection = target.clone();
                    }
                    Mapping::Save(next)
                })
                .collect::<Vec<_>>();
            assert!(state.confirm(&op, &saved.id, &bad).is_err());
            assert_eq!(state.items(&owner).unwrap(), prior);
            assert_eq!(state.pending(&owner).unwrap()[0].phase, "sending");
        }
        drop(state);
        if interrupted {
            f.drive
                .observed_coordinates("leaf", "leaf", &["deep", "outside"]);
            let ambiguous = f.pass().await;
            assert!(ambiguous.conflicts.iter().any(|c| c.path == dest));
            let pending = f.state().pending(&owner).unwrap();
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].phase, "uncertain");
            assert_eq!(pending[0].attempts, 1);
            assert_eq!(f.evidence("sub").1, saved);
            assert_eq!(f.drive.requests().len(), before);
            f.drive.observed_coordinates("leaf", "leaf", &["deep"]);
        }
        let report = f.pass().await;
        assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
        assert_eq!(
            (report.moved, report.moved_in_drive),
            (
                usize::from(!outgoing && !interrupted),
                usize::from(outgoing && !interrupted)
            )
        );
        assert_eq!(
            (
                report.downloaded,
                report.uploaded,
                report.removed,
                report.trashed
            ),
            (0, 0, 0, 0)
        );
        assert_eq!(
            f.drive.requests().len() - before,
            usize::from(outgoing && !interrupted)
        );
        assert_eq!(f.drive.find(parent, "Sub").unwrap().id, original.id);
        assert_eq!(f.drive.find("sub", "inner").unwrap().id.as_str(), "child");
        assert_eq!(f.drive.find("deep", "leaf").unwrap().id, leaf.id);
        assert!(!current.exists());
        for (id, suffix) in [
            ("sub", ""),
            ("child", "inner"),
            ("deep", "Deep"),
            ("leaf", "Deep/leaf"),
        ] {
            assert_eq!(f.mapped(id), dest.join(suffix));
            assert_eq!(f.evidence(id).1.selection, target);
        }
        assert_eq!(f.evidence("sub").1.local_inode, original.local_inode);
        assert_eq!(f.evidence("leaf").1.local_inode, leaf.local_inode);
        assert_eq!(fs::read(dest.join("inner")).unwrap(), b"nested");
        assert_eq!(fs::read(dest.join("Deep/leaf")).unwrap(), b"bytes");
        assert!(f.state().pending(&owner).unwrap().is_empty());
        assert_move_only(&f.pass().await, 0);
    }
}

#[tokio::test]
async fn fs03_local_directory_crosses_selected_roots() {
    private_volume!();
    cross_folder(true, false).await;
}

#[tokio::test]
async fn fs03_remote_directory_crosses_selected_roots() {
    private_volume!();
    cross_folder(false, false).await;
}

#[tokio::test]
async fn fs03_reopen_after_cross_root_directory_move() {
    private_volume!();
    for outgoing in [false, true] {
        cross_folder(outgoing, true).await;
    }
}

#[tokio::test]
async fn fs03_cleanup_retains_a_historical_misplaced_mapping() {
    private_volume!();
    let f = two_selections().await;
    f.pass().await;
    let (owner, mut stale) = f.evidence("sample");
    let path = f.mapped("other").join(".revolution-drive-move-sample");
    fs::rename(f.mapped("sample"), &path).unwrap();
    stale.path = "My Drive/Other/.revolution-drive-move-sample".into();
    f.state().upsert(&owner, &stale).unwrap();
    let report = ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
        .deselect(&f.owner, &DriveItemId::new("docs"), LocalCopies::Remove)
        .unwrap();
    use ports::Journal;
    assert!(report.kept.contains(&path));
    let independent = f.mapped("other").join("independent");
    fs::write(&independent, b"ok").unwrap();
    for _ in 0..2 {
        let next = f.pass().await;
        assert!(next.conflicts.iter().any(|c| c.path == path));
        assert!(
            f.state()
                .unresolved(&owner)
                .unwrap()
                .iter()
                .any(|h| h.item.as_ref() == Some(&stale.id) && h.path == stale.path)
        );
        assert_eq!(f.evidence("sample").1, stale);
        assert!(f.drive.find("other", "independent").is_some());
    }
    assert_eq!(fs::read(path).unwrap(), b"first");
    assert_eq!(f.drive.requests(), [("A".into(), "create", "other".into())]);
}

#[tokio::test]
async fn fs03_replaced_ancestor_prevents_create_with_unchanged_parent() {
    private_volume!();
    let f = Fixture::new();
    f.pass().await;
    let root = f.root.clone();
    let retained = f.tmp.path().join("retained");
    fs::write(root.join("Sub/new"), b"private").unwrap();
    *f.drive.before_session.lock().unwrap() = Some(Box::new(move || {
        fs::rename(&root, &retained).unwrap();
        fs::create_dir(&root).unwrap();
        fs::rename(retained.join("Sub"), root.join("Sub")).unwrap();
    }));
    let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    assert!(!report.failures.is_empty() || !report.conflicts.is_empty());
    assert!(f.drive.requests().is_empty());
    assert_eq!(fs::read(f.root.join("Sub/new")).unwrap(), b"private");
    assert!(f.drive.find("sub", "new").is_none());
}

#[tokio::test]
async fn fs03_missing_source_blocks_its_own_new_parent() {
    private_volume!();
    use ports::Journal;
    let mut f = Fixture::new();
    f.pass().await;
    let saved = f.evidence("sample").1;
    let path = f.mapped("sample");
    fs::remove_file(&path).unwrap();
    f.drive = f.drive.with_folder("docs", "container", "résumé.txt");
    f.drive.move_to("sample", "container");
    f.drive.rename("sample", "k");
    for _ in 0..2 {
        let report = f.pass().await;
        assert!(report.conflicts.iter().any(|c| c.path == path));
        assert!(
            f.state()
                .unresolved(&f.owner.id)
                .unwrap()
                .iter()
                .any(|h| h.item.as_ref() == Some(&saved.id) && h.path == saved.path)
        );
        assert!(!path.exists());
        assert_eq!(f.evidence("sample").1, saved);
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn fs03_folder_move_into_a_new_parent() {
    private_volume!();
    for outgoing in [false, true] {
        let mut f = two_selections().await;
        f.pass().await;
        let new = f.mapped("other").join("New");
        if outgoing {
            fs::create_dir(&new).unwrap();
            fs::rename(f.mapped("sub"), new.join("Sub")).unwrap();
        } else {
            f.drive = f.drive.with_folder("other", "dest", "New");
            f.drive.move_to("sub", "dest");
        }
        let report = f.pass().await;
        assert!(report.conflicts.is_empty());
        let target = f.drive.find("other", "New").unwrap().id;
        assert_eq!(
            f.drive.find(target.as_str(), "Sub").unwrap().id.as_str(),
            "sub"
        );
        assert_eq!(f.mapped("child"), new.join("Sub/inner"));
        assert_eq!(f.evidence("child").1.selection.as_str(), "other");
        assert_eq!(fs::read(f.mapped("child")).unwrap(), b"nested");
        assert_move_only(&f.pass().await, 0);
    }
}

#[tokio::test]
async fn fs03_cross_root_move_rechecks_destination() {
    private_volume!();
    let mut f = two_selections().await;
    f.drive = f
        .drive
        .with_folder("other", "dest", "Dest")
        .with_folder("root", "outside", "Outside");
    f.pass().await;
    let saved = f.evidence("sub").1;
    let path = f.mapped("dest").join("Sub");
    fs::rename(f.mapped("sub"), &path).unwrap();
    let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {
            f.drive.move_to("dest", "outside")
        })
        .await
        .unwrap();
    assert!(!report.failures.is_empty() || !report.conflicts.is_empty());
    assert!(f.drive.requests().is_empty());
    assert_eq!(f.drive.find("docs", "Sub").unwrap().id, saved.id);
    assert_eq!(f.evidence("sub").1, saved);
    assert_eq!(fs::read(path.join("inner")).unwrap(), b"nested");
}

#[tokio::test]
async fn fs03_cross_root_move_preserves_late_local_edit() {
    private_volume!();
    use std::sync::atomic::{AtomicBool, Ordering};
    let f = two_selections().await;
    f.pass().await;
    let path = f.mapped("child");
    let before = f.evidence("child").1;
    f.drive.move_to("sub", "other");
    let edited = AtomicBool::new(false);
    let result = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {
            if !edited.swap(true, Ordering::SeqCst) {
                fs::write(&path, b"later local bytes").unwrap();
            }
        })
        .await
        .unwrap();
    assert!(result.failures.is_empty() && result.conflicts.is_empty());
    assert_eq!(f.evidence("child").1.local_size, before.local_size);
    assert_eq!(fs::read(f.mapped("child")).unwrap(), b"later local bytes");
    assert_eq!(f.pass().await.uploaded, 1);
    assert_eq!(f.drive.raw("child"), b"later local bytes");
    assert_move_only(&f.pass().await, 0);
}

#[tokio::test]
async fn fs03_move_waits_for_parent_move_and_file_release() {
    private_volume!();
    for parent in ["aa", "zz"] {
        let mut f = two_selections().await;
        f.drive = f.drive.with_folder("other", parent, "Old");
        f.pass().await;
        f.drive.rename(parent, "New");
        f.drive.move_to("sub", parent);
        assert_move_only(&f.pass().await, 2);
        assert_eq!(f.mapped("child"), f.mapped("other").join("New/Sub/inner"));
        assert_eq!(f.evidence("child").1.selection.as_str(), "other");
        assert_move_only(&f.pass().await, 0);
    }
    let mut f = Fixture::new();
    f.pass().await;
    f.drive.rename("sample", "final");
    f.drive = f.drive.with_folder("docs", "container", "résumé.txt");
    f.drive.move_to("sub", "container");
    assert_move_only(&f.pass().await, 2);
    f.check("child", "résumé.txt/Sub/inner", b"nested");
    f.check("sample", "final", b"first");
    assert_move_only(&f.pass().await, 0);
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn fs03_same_parent_rename_uses_live_route_without_adding_children() {
    private_volume!();
    use std::sync::atomic::Ordering;
    for moved in [false, true] {
        let mut f = Fixture::new();
        f.drive = f.drive.with_folder("root", "outside", "Outside");
        f.drive.set_capabilities(
            "sub",
            revolution_drive_domain::Capabilities {
                edit: false,
                trash: false,
                remove_from_my_drive: true,
            },
        );
        f.drive.deny_children.store(true, Ordering::SeqCst);
        f.pass().await;
        let old = f.evidence("child").1;
        fs::rename(f.mapped("child"), f.mapped("sub").join("new")).unwrap();
        let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {
                if moved {
                    f.drive.move_to("sub", "outside");
                }
            })
            .await
            .unwrap();
        assert_eq!(f.drive.child_permissions.load(Ordering::SeqCst), 0);
        if moved {
            assert!(!r.failures.is_empty() || !r.conflicts.is_empty());
            assert!(f.drive.requests().is_empty());
            assert_eq!(f.evidence("child").1, old);
        } else {
            assert!(r.failures.is_empty() && r.conflicts.is_empty());
            assert_eq!(f.drive.requests(), [("A".into(), "move", "child".into())]);
            f.check("child", "Sub/new", b"nested");
        }
    }
}

#[tokio::test]
async fn fs03_move_preserves_prior_directory_identity_in_both_directions() {
    private_volume!();
    use std::sync::atomic::{AtomicBool, Ordering};
    for outgoing in [false, true] {
        let mut f = two_selections().await;
        f.drive = f
            .drive
            .with_folder("sub", "deep", "Deep")
            .with_folder("deep", "parent", "Parent");
        writable_share(&f, "parent");
        f.pass().await;
        let saved = f.evidence("deep").1;
        let current = if outgoing {
            let dest = f.mapped("other").join("Sub");
            fs::rename(f.mapped("sub"), &dest).unwrap();
            dest
        } else {
            f.drive.move_to("sub", "other");
            f.mapped("sub")
        };
        let deep = current.join("Deep");
        fs::write(deep.join("Parent/private"), b"local").unwrap();
        let old = f.tmp.path().join("old");
        let done = AtomicBool::new(false);
        let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {
                if !done.swap(true, Ordering::SeqCst) {
                    fs::rename(&deep, &old).unwrap();
                    fs::create_dir(&deep).unwrap();
                    fs::rename(old.join("Parent"), deep.join("Parent")).unwrap();
                }
            })
            .await
            .unwrap();
        assert!(!report.conflicts.is_empty());
        assert_eq!(f.evidence("deep").1, saved);
        assert!(!f.pass().await.conflicts.is_empty());
        assert_eq!(f.evidence("deep").1, saved);
        assert_eq!(fs::read(deep.join("Parent/private")).unwrap(), b"local");
        assert!(f.drive.requests().is_empty());
        assert!(f.drive.find("parent", "private").is_none());
    }
}

#[tokio::test]
async fn fs03_two_missing_names_block_directory_dependencies() {
    private_volume!();
    use ports::Journal;
    let mut f = Fixture::new();
    f.drive = f
        .drive
        .with_content("docs", "one", "x", "first")
        .with_content("docs", "two", "z", "second");
    f.pass().await;
    let items = [f.evidence("one").1, f.evidence("two").1];
    for (id, folder, name) in [("one", "x-dir", "z"), ("two", "z-dir", "x")] {
        fs::remove_file(f.mapped(id)).unwrap();
        f.drive = f.drive.with_folder("docs", folder, name);
        f.drive.move_to(id, folder);
        f.drive.rename(id, "k");
    }
    for _ in 0..2 {
        let r = f.pass().await;
        let holds = f.state().unresolved(&f.owner.id).unwrap();
        for row in &items {
            assert!(
                r.conflicts
                    .iter()
                    .any(|c| c.path == f.mapped(row.id.as_str()))
            );
            assert!(
                holds
                    .iter()
                    .any(|h| h.path == row.path && h.item.as_ref() == Some(&row.id))
            );
            assert_eq!(&f.evidence(row.id.as_str()).1, row);
        }
        assert_eq!(r.downloaded, 0);
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn fs03_nested_outgoing_moves_follow_actual_parent_ids() {
    private_volume!();
    for parent in ["aa", "zz"] {
        let mut f = two_selections().await;
        f.drive = f
            .drive
            .with_folder("docs", parent, "P")
            .with_content(parent, "p-leaf", "file", "old");
        f.pass().await;
        let dest = f.mapped("other").join("P");
        fs::rename(f.mapped(parent), &dest).unwrap();
        fs::rename(f.mapped("sub"), dest.join("Sub")).unwrap();
        let r = f.pass().await;
        assert!(r.conflicts.is_empty());
        assert_eq!(
            (
                r.moved_in_drive,
                r.moved,
                r.uploaded,
                r.downloaded,
                r.removed,
                r.trashed
            ),
            (2, 0, 0, 0, 0, 0)
        );
        assert_eq!(
            f.drive.requests(),
            [
                ("A".into(), "move", parent.into()),
                ("A".into(), "move", "sub".into())
            ]
        );
        assert_eq!(f.drive.find("other", "P").unwrap().id.as_str(), parent);
        assert_eq!(f.drive.find(parent, "Sub").unwrap().id.as_str(), "sub");
        for (id, suffix) in [
            (parent, ""),
            ("p-leaf", "file"),
            ("sub", "Sub"),
            ("child", "Sub/inner"),
        ] {
            assert_eq!(f.mapped(id), dest.join(suffix));
            assert_eq!(f.evidence(id).1.selection.as_str(), "other");
        }
        assert_eq!(fs::read(dest.join("Sub/inner")).unwrap(), b"nested");
        assert_eq!(fs::read(dest.join("file")).unwrap(), b"old");
        assert_move_only(&f.pass().await, 0);
    }
}

#[tokio::test]
async fn fs03_cross_root_move_rechecks_source() {
    private_volume!();
    use ports::Journal;
    let mut f = two_selections().await;
    f.drive = f
        .drive
        .with_folder("root", "outside", "Outside")
        .with_folder("sub", "deep", "Deep")
        .with_content("deep", "leaf", "leaf", "value");
    f.pass().await;
    let (owner, saved) = f.evidence("deep");
    let dest = f.mapped("other").join("Deep");
    fs::rename(f.mapped("deep"), &dest).unwrap();
    let result = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {
            f.drive.move_to("sub", "outside")
        })
        .await
        .unwrap();
    assert!(!result.failures.is_empty() || !result.conflicts.is_empty());
    assert_eq!(f.evidence("deep").1, saved);
    assert_eq!(f.drive.find("sub", "Deep").unwrap().id, saved.id);
    assert_eq!(fs::read(dest.join("leaf")).unwrap(), b"value");
    assert!(f.drive.requests().is_empty());
    assert!(f.state().pending(&owner).unwrap().is_empty());
}

#[tokio::test]
async fn fs03_removed_child_waits_for_confirmed_parent_move() {
    private_volume!();
    use ports::Journal;
    for outgoing in [false, true] {
        for edited in [false, true] {
            let f = two_selections().await;
            f.pass().await;
            let (owner, child) = f.evidence("child");
            if edited {
                let path = f.mapped("child");
                fs::write(&path, b"edited").unwrap();
                fs::File::open(&path)
                    .unwrap()
                    .set_modified(child.local_modified)
                    .unwrap();
            }
            let dest = f.mapped("other").join("Sub");
            if outgoing {
                fs::rename(f.mapped("sub"), &dest).unwrap();
            } else {
                f.drive.move_to("sub", "other");
            }
            f.drive.remove("child");
            for scan in 0..2 {
                let r = f.pass().await;
                assert_eq!((r.uploaded, r.downloaded, r.trashed), (0, 0, 0));
                assert_eq!(r.removed, usize::from(!edited && scan == 0));
                assert_eq!(f.mapped("sub"), dest);
                assert!(f.drive.find("sub", "inner").is_none());
                assert_eq!(f.drive.requests().len(), usize::from(outgoing));
                assert!(f.state().pending(&owner).unwrap().is_empty());
                let path = dest.join("inner");
                if edited {
                    assert!(r.conflicts.iter().any(|c|c.path==path && c.reason==revolution_drive_application::use_cases::ConflictReason::RemoteDeletion));
                    assert_eq!(fs::read(&path).unwrap(), b"edited");
                    assert_eq!(f.mapped("child"), path);
                    let row = f.evidence("child").1;
                    assert_eq!(row.selection.as_str(), "other");
                    assert_eq!(row.local_inode, child.local_inode);
                    assert!(
                        f.state()
                            .unresolved(&owner)
                            .unwrap()
                            .iter()
                            .any(|h| h.item.as_ref() == Some(&child.id)
                                && h.path == row.path
                                && h.reason == "remote-deletion")
                    );
                } else {
                    assert!(r.conflicts.is_empty());
                    assert!(!path.exists());
                    assert!(
                        !f.state()
                            .items(&owner)
                            .unwrap()
                            .iter()
                            .any(|s| s.id == child.id)
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn fs03_missing_directory_cycles_hold_their_owners() {
    private_volume!();
    use ports::Journal;
    for folders in [false, true] {
        let mut f = Fixture::new();
        let (other, name) = if folders {
            f.drive = f
                .drive
                .with_folder("docs", "sibling", "Sibling")
                .with_content("sibling", "leaf", "leaf", "other");
            ("sibling", "Sibling")
        } else {
            ("sample", "résumé.txt")
        };
        f.pass().await;
        let owners = [f.evidence("sub").1, f.evidence(other).1];
        fs::remove_dir_all(f.mapped("sub")).unwrap();
        if folders {
            fs::remove_dir_all(f.mapped(other)).unwrap();
        } else {
            fs::remove_file(f.mapped(other)).unwrap();
        }
        f.drive.rename("sub", name);
        f.drive.rename(other, "Sub");
        for _ in 0..2 {
            let r = f.pass().await;
            let holds = f.state().unresolved(&f.owner.id).unwrap();
            for row in &owners {
                assert!(
                    r.conflicts
                        .iter()
                        .any(|c| c.path == f.mapped(row.id.as_str()))
                );
                assert!(
                    holds
                        .iter()
                        .any(|h| h.path == row.path && h.item.as_ref() == Some(&row.id))
                );
                assert_eq!(f.evidence(row.id.as_str()).1, *row);
                assert!(!f.mapped(row.id.as_str()).exists());
            }
            assert_eq!(
                (r.uploaded, r.downloaded, r.trashed, r.removed),
                (0, 0, 0, 0)
            );
            assert!(f.drive.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn fs03_missing_directory_chain_releases_names_in_one_scan() {
    private_volume!();
    let f = Fixture::new();
    f.pass().await;
    fs::remove_dir_all(f.mapped("sub")).unwrap();
    fs::remove_file(f.mapped("sample")).unwrap();
    f.drive.rename("sub", "résumé.txt");
    f.drive.rename("sample", "Free");
    let r = f.pass().await;
    assert!(r.conflicts.is_empty());
    assert_eq!(
        (r.uploaded, r.downloaded, r.removed, r.trashed),
        (0, 2, 0, 0)
    );
    f.check("sample", "Free", b"first");
    f.check("child", "résumé.txt/inner", b"nested");
    assert_move_only(&f.pass().await, 0);
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn fs03_adoption_cannot_claim_another_empty_folder() {
    private_volume!();
    use ports::Journal;
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut f = two_selections().await;
    f.drive = f.drive.with_folder("docs", "existing", "A");
    f.pass().await;
    let (owner, saved) = f.evidence("existing");
    let dest = f.mapped("other").join("B");
    fs::rename(f.mapped("existing"), &dest).unwrap();
    fs::create_dir(dest.join("nested")).unwrap();
    fs::write(dest.join("private"), b"local only").unwrap();
    fs::write(dest.join("nested/private"), b"nested only").unwrap();
    f.drive = f.drive.with_folder("other", "arriving", "B");
    writable_share(&f, "arriving");
    let attempted = std::sync::Arc::new(AtomicBool::new(false));
    let flag = attempted.clone();
    *f.drive.before_session.lock().unwrap() =
        Some(Box::new(move || flag.store(true, Ordering::SeqCst)));
    for _ in 0..2 {
        let r = f.pass().await;
        assert!(r.conflicts.iter().any(|c| c.path == dest));
        assert_eq!(
            (r.uploaded, r.removed, r.trashed, r.moved_in_drive),
            (0, 0, 0, 0)
        );
        assert_eq!(f.evidence("existing").1, saved);
        assert!(
            f.state()
                .items(&owner)
                .unwrap()
                .iter()
                .all(|s| s.id.as_str() != "arriving")
        );
        assert!(!attempted.load(Ordering::SeqCst));
        assert!(f.drive.id_batches.lock().unwrap().is_empty() && f.drive.requests().is_empty());
        assert_eq!(f.drive.find("docs", "A").unwrap().id, saved.id);
        assert_eq!(f.drive.find("other", "B").unwrap().id.as_str(), "arriving");
        assert_eq!(fs::read(dest.join("private")).unwrap(), b"local only");
        assert_eq!(
            fs::read(dest.join("nested/private")).unwrap(),
            b"nested only"
        );
        assert!(f.state().pending(&owner).unwrap().is_empty());
    }
}

#[tokio::test]
async fn fs03_incoming_move_uses_locally_moved_parent_without_counting_a_deletion() {
    private_volume!();
    use ports::Journal;
    for (parent, count) in [("aa", 1), ("zz", 50)] {
        let mut f = two_selections().await;
        f.drive = f.drive.with_folder("docs", parent, "P");
        for n in 1..count {
            let name = format!("file-{n}");
            f.drive = f.drive.with_content("sub", &name, &name, "data");
        }
        f.pass().await;
        let dest = f.mapped("other").join("P");
        fs::rename(f.mapped(parent), &dest).unwrap();
        f.drive.move_to("sub", parent);
        let r = f.pass().await;
        assert!(r.conflicts.is_empty());
        assert_eq!(
            (
                r.moved,
                r.moved_in_drive,
                r.trashed,
                r.removed,
                r.downloaded,
                r.uploaded
            ),
            (1, 1, 0, 0, 0, 0)
        );
        assert_eq!(observed_counts(&f).categories, [0, 0, 0, 0, 0, count]);
        assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
        let db = rusqlite::Connection::open_with_flags(
            f.tmp.path().join("profile/state.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let confirmed:i64=db.query_row("SELECT count(*) FROM operations o JOIN synced_items s USING(account_id,item_id)
         WHERE o.account_id='A' AND o.drive_id='root' AND o.result_id=o.item_id AND o.phase='confirmed' AND o.attempts=1
         AND o.path=s.path AND ((o.intent='move' AND o.item_id=?1 AND o.parent_id='other')
         OR (o.intent='move-local' AND o.item_id='sub' AND o.parent_id=?1))",[parent],|r|r.get(0)).unwrap();
        assert_eq!(confirmed, 2);
        drop(db);
        assert_eq!(f.drive.requests(), [("A".into(), "move", parent.into())]);
        assert_eq!(f.drive.find("other", "P").unwrap().id.as_str(), parent);
        assert_eq!(f.drive.find(parent, "Sub").unwrap().id.as_str(), "sub");
        assert_eq!(f.mapped("child"), dest.join("Sub/inner"));
        assert_eq!(fs::read(f.mapped("child")).unwrap(), b"nested");
        for id in [parent, "sub", "child"] {
            assert_eq!(f.evidence(id).1.selection.as_str(), "other");
        }
        assert_move_only(&f.pass().await, 0);
    }
}

fn discoveries(f: &Fixture) -> Vec<serde_json::Value> {
    fs::read_to_string(f.tmp.path().join("profile/mass-activity/1-0.data"))
        .unwrap()
        .lines()
        .filter_map(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .unwrap()
                .get("Observed")
                .cloned()
        })
        .collect()
}

fn download_endpoints(f: &Fixture, source: &str, destination: &str) {
    let event = discoveries(f)
        .into_iter()
        .find(|e| e["identity"] == "child" && e["step"]["action"] == "download")
        .unwrap();
    let step = &event["step"];
    assert_eq!(step["from"], source);
    assert_eq!(step["to"], destination);
    assert_eq!(event["member"][1], step["target"]);
    assert_eq!(event["provider"][1], step["source"]);
    assert_ne!(step["target"], step["source"]);
}

#[tokio::test]
async fn mass_download_retains_physical_child_during_a_folder_swap() {
    private_volume!();
    let mut f = Fixture::new();
    f.drive = f
        .drive
        .with_folder("docs", "other", "Other")
        .with_content("other", "second", "sibling", "two");
    f.pass().await;
    f.drive.rename("sub", "Other");
    f.drive.rename("other", "Sub");
    f.drive.set_content("child", "remote edit");
    let r = f.pass().await;
    assert_eq!((r.moved, r.downloaded), (2, 1));
    f.check("child", "Other/inner", b"remote edit");
    download_endpoints(&f, "My Drive/Docs/Sub/inner", "My Drive/Docs/Other/inner");
    assert_move_only(&f.pass().await, 0);
}

#[tokio::test]
async fn mass_mkdir_keeps_one_parent_across_receipt_stream_and_recreation() {
    private_volume!();
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::IndexedDrive;
    let f = Fixture::new();
    f.pass().await;
    let dir = f.root.join("Fresh");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("one"), b"1").unwrap();
    f.pass().await;
    let folder = f.drive.find("docs", "Fresh").unwrap().id;
    let parent = folder.as_str();
    fs::write(dir.join("two"), b"2").unwrap();
    f.pass().await;
    let profile = f.tmp.path().join("profile");
    let folders = || {
        serde_json::from_slice::<serde_json::Value>(
            &fs::read(profile.join("installation.json")).unwrap(),
        )
        .unwrap()["activity"]["folders"]
            .as_u64()
            .unwrap()
    };
    let events = discoveries(&f);
    assert_eq!(events.len(), 2);
    assert!(
        events
            .iter()
            .all(|e| e["folder"] == parent && e["drive"] == "root")
    );
    assert_eq!(folders(), 1);
    {
        let token = f.tokens().access_token(&f.owner).await.unwrap();
        let (_, index) = Profile::open(&profile).unwrap();
        let drive = IndexedDrive::new(
            f.drive.reconnect(),
            index,
            f.owner.id.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        let item = f.drive.find(parent, "two").unwrap();
        drive
            .move_observed(&token, &item, &folder, &folder, "three")
            .await
            .unwrap();
        assert_eq!(folders(), 1);
    }
    f.pass().await;
    f.drive.rename(parent, "Former");
    f.pass().await;
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("next"), b"other").unwrap();
    f.pass().await;
    let replacement = f.drive.find("docs", "Fresh").unwrap().id;
    assert_ne!(replacement, folder);
    assert_eq!(folders(), 2);
    let events = discoveries(&f);
    assert!(events.iter().any(|e| e["folder"] == parent));
    assert!(events.iter().any(|e| e["folder"] == replacement.as_str()));
}

#[tokio::test]
async fn fs03_outgoing_move_follows_incoming_parent() {
    private_volume!();
    inherited_parent(false).await;
}

#[tokio::test]
async fn fs03_child_download_follows_both_parent_moves() {
    private_volume!();
    inherited_parent(true).await;
}

async fn inherited_parent(edit: bool) {
    for parent in ["aa", "zz"] {
        let mut f = two_selections().await;
        f.drive = f.drive.with_folder("docs", parent, "P");
        f.pass().await;
        fs::rename(f.mapped("sub"), f.mapped(parent).join("Sub")).unwrap();
        f.drive.move_to(parent, "other");
        if edit {
            f.drive.set_content("child", "remote edit");
        }
        let r = f.pass().await;
        assert!(r.conflicts.is_empty());
        assert_eq!(
            (
                r.moved,
                r.moved_in_drive,
                r.trashed,
                r.removed,
                r.uploaded,
                r.downloaded
            ),
            (1, 1, 0, 0, 0, usize::from(edit))
        );
        assert_eq!(f.drive.requests(), [("A".into(), "move", "sub".into())]);
        assert_eq!(f.drive.find(parent, "Sub").unwrap().id.as_str(), "sub");
        assert_eq!(f.drive.find("other", "P").unwrap().id.as_str(), parent);
        if edit {
            download_endpoints(
                &f,
                "My Drive/Docs/P/Sub/inner",
                "My Drive/Other/P/Sub/inner",
            );
        }
        assert_eq!(f.mapped("child"), f.mapped("other").join("P/Sub/inner"));
        assert_eq!(
            fs::read(f.mapped("child")).unwrap(),
            if edit { "remote edit" } else { "nested" }.as_bytes()
        );
        for id in [parent, "sub", "child"] {
            assert_eq!(f.evidence(id).1.selection.as_str(), "other");
        }
        let counts = observed_counts(&f);
        assert_eq!(counts.categories, [0, usize::from(edit), 0, 0, 0, 1]);
        assert_eq!(counts.by_rule, [1, usize::from(edit), 0, 0, 0]);
        assert_eq!(counts.total(), 1);
        assert_move_only(&f.pass().await, 0);
    }
}

#[tokio::test]
async fn fs03_departure_before_ancestor_rename_preserves_incoming_subtree() {
    private_volume!();
    use ports::Journal;
    for (ancestor, parent, count) in [("aa", "zz", 50), ("zz", "aa", 1)] {
        let mut f = two_selections().await;
        f.drive = f
            .drive
            .with_folder("docs", ancestor, "Q")
            .with_folder(ancestor, parent, "P");
        for n in 1..count {
            let name = format!("file-{n}");
            f.drive = f.drive.with_content("sub", &name, &name, "data");
        }
        f.pass().await;
        let dest = f.mapped("other").join("P");
        fs::rename(f.mapped(parent), &dest).unwrap();
        f.drive.rename(ancestor, "New");
        f.drive.move_to("sub", parent);
        let r = f.pass().await;
        assert_eq!(observed_counts(&f).categories, [0, 0, 0, 0, 0, count]);
        assert!(r.conflicts.is_empty());
        assert_eq!(
            (
                r.moved,
                r.moved_in_drive,
                r.trashed,
                r.removed,
                r.uploaded,
                r.downloaded
            ),
            (2, 1, 0, 0, 0, 0)
        );
        assert_eq!(f.drive.requests(), [("A".into(), "move", parent.into())]);
        assert_eq!(f.drive.find("other", "P").unwrap().id.as_str(), parent);
        assert_eq!(f.drive.find(parent, "Sub").unwrap().id.as_str(), "sub");
        assert_eq!(f.mapped(ancestor), f.root.join("New"));
        assert_eq!(f.mapped("child"), dest.join("Sub/inner"));
        assert_eq!(fs::read(f.mapped("child")).unwrap(), b"nested");
        assert_eq!(f.evidence("child").1.selection.as_str(), "other");
        assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
        assert_move_only(&f.pass().await, 0);
    }
}

#[tokio::test]
async fn fs03_extracted_file_never_travels_with_shared_folder() {
    private_volume!();
    use ports::Journal;
    for edit in [false, true] {
        let f = two_selections().await;
        writable_share(&f, "other");
        f.drive.set_capabilities(
            "child",
            revolution_drive_domain::Capabilities {
                edit,
                trash: false,
                remove_from_my_drive: true,
            },
        );
        f.pass().await;
        let (owner, saved) = f.evidence("sub");
        let child = f.evidence("child").1;
        let dest = f.mapped("other").join("Sub");
        let private = f.root.join("private");
        fs::rename(f.mapped("child"), &private).unwrap();
        fs::rename(f.mapped("sub"), &dest).unwrap();
        for _ in 0..2 {
            let r = f.pass().await;
            assert!(r.conflicts.iter().any(|c| c.path == dest));
            assert_eq!(
                (
                    r.moved_in_drive,
                    r.uploaded,
                    r.downloaded,
                    r.removed,
                    r.trashed
                ),
                (0, 0, 0, 0, 0)
            );
            assert!(f.drive.requests().is_empty());
            assert!(f.drive.find("other", "Sub").is_none());
            assert_eq!(f.drive.find("docs", "Sub").unwrap().id, saved.id);
            assert_eq!(f.drive.find("sub", "inner").unwrap().id, child.id);
            assert_eq!(f.drive.raw("child"), b"nested");
            assert_eq!(fs::read(&private).unwrap(), b"nested");
            assert!(dest.is_dir() && !dest.join("inner").exists());
            assert_eq!(f.evidence("child").1, child);
            assert_eq!(f.evidence("sub").1, saved);
            assert!(f.state().pending(&owner).unwrap().is_empty());
            assert!(
                f.state()
                    .unresolved(&owner)
                    .unwrap()
                    .iter()
                    .any(|h| h.item.as_ref() == Some(&saved.id))
            );
        }
    }
}

#[tokio::test]
async fn fs03_mkdir_cannot_reassign_a_mapped_directory() {
    private_volume!();
    use ports::Journal;
    use std::sync::atomic::{AtomicBool, Ordering};
    for late in [false, true] {
        let mut f = two_selections().await;
        f.drive = f.drive.with_folder("docs", "existing", "A");
        writable_share(&f, "other");
        f.pass().await;
        let (owner, saved) = f.evidence("existing");
        let old = f.mapped("existing");
        let dest = f.mapped("other").join("B");
        fs::create_dir(&dest).unwrap();
        let substitute = || {
            fs::rename(&dest, f.tmp.path().join("unmapped")).unwrap();
            fs::rename(&old, &dest).unwrap();
            fs::create_dir(&old).unwrap();
            fs::write(dest.join("private"), b"local only").unwrap();
        };
        if !late {
            substitute();
        }
        let done = AtomicBool::new(false);
        let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {
                if late && !done.swap(true, Ordering::SeqCst) {
                    substitute();
                }
            })
            .await
            .unwrap();
        for report in [r, f.pass().await] {
            assert!(report.failures.is_empty() && report.conflicts.iter().any(|c| c.path == dest));
            assert_eq!(
                (
                    report.moved_in_drive,
                    report.uploaded,
                    report.trashed,
                    report.removed
                ),
                (0, 0, 0, 0)
            );
        }
        assert_eq!(f.evidence("existing").1, saved);
        assert!(f.drive.id_batches.lock().unwrap().is_empty() && f.drive.requests().is_empty());
        assert_eq!(f.drive.find("docs", "A").unwrap().id, saved.id);
        assert!(f.drive.find("other", "B").is_none());
        assert_eq!(fs::read(dest.join("private")).unwrap(), b"local only");
        assert!(f.state().pending(&owner).unwrap().is_empty());
    }
}

#[tokio::test]
async fn fs03_departing_folder_carries_its_own_subtree() {
    private_volume!();
    for (ancestor, parent) in [("aa", "zz"), ("zz", "aa")] {
        let mut f = two_selections().await;
        f.drive = f
            .drive
            .with_folder("docs", ancestor, "Q")
            .with_folder(ancestor, parent, "P")
            .with_folder(parent, "inside", "B")
            .with_content("inside", "leaf", "leaf", "bytes");
        f.pass().await;
        let dest = f.mapped("other").join("P");
        fs::rename(f.mapped(parent), &dest).unwrap();
        f.drive.rename(ancestor, "New");
        let r = f.pass().await;
        assert!(r.conflicts.is_empty());
        assert_eq!(
            (
                r.moved,
                r.moved_in_drive,
                r.trashed,
                r.removed,
                r.uploaded,
                r.downloaded
            ),
            (1, 1, 0, 0, 0, 0)
        );
        assert_eq!(f.drive.requests(), [("A".into(), "move", parent.into())]);
        assert_eq!(f.drive.find("other", "P").unwrap().id.as_str(), parent);
        assert_eq!(f.drive.find(parent, "B").unwrap().id.as_str(), "inside");
        assert_eq!(f.mapped(ancestor), f.root.join("New"));
        assert_eq!(f.mapped("leaf"), dest.join("B/leaf"));
        assert_eq!(fs::read(f.mapped("leaf")).unwrap(), b"bytes");
        for id in [parent, "inside", "leaf"] {
            assert_eq!(f.evidence(id).1.selection.as_str(), "other");
        }
        assert_eq!(observed_counts(&f).categories, [0, 0, 0, 0, 0, 1]);
        assert_move_only(&f.pass().await, 0);
    }
}

#[tokio::test]
async fn fs03_restore_waits_for_verified_folder_cleanup() {
    private_volume!();
    use ports::Journal;
    for occupied in [false, true] {
        let mut f = Fixture::new();
        f.drive = f.drive.with_folder("docs", "empty", "Empty");
        f.pass().await;
        let folder = f.mapped("empty");
        let file = f.evidence("sample").1;
        fs::remove_file(f.mapped("sample")).unwrap();
        f.drive.remove("empty");
        f.drive.rename("sample", "Empty");
        let first = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {
                if occupied && folder.is_dir() {
                    fs::write(folder.join("private"), b"private").unwrap();
                }
            })
            .await
            .unwrap();
        assert!(first.failures.is_empty());
        assert_eq!(first.downloaded, 0);
        if occupied {
            assert!(first.conflicts.iter().any(|c| c.path == folder));
            assert!(!f.pass().await.conflicts.is_empty());
            assert_eq!(fs::read(folder.join("private")).unwrap(), b"private");
            assert_eq!(f.evidence("sample").1, file);
            assert!(
                f.state()
                    .unresolved(&f.owner.id)
                    .unwrap()
                    .iter()
                    .any(|h| h.item == Some(DriveItemId::new("empty")))
            );
        } else {
            assert!(!folder.exists() && first.conflicts.is_empty());
            assert_eq!(f.pass().await.downloaded, 1);
            f.check("sample", "Empty", b"first");
            assert_move_only(&f.pass().await, 0);
        }
        assert!(f.drive.requests().is_empty());
        assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
    }
}

#[tokio::test]
async fn fs03_switched_source_blocks_move_and_update() {
    private_volume!();
    use ports::Journal;
    use std::sync::atomic::{AtomicBool, Ordering};
    for late in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        let sub = f.mapped("sub");
        let saved = f.evidence("child").1;
        let old = f.tmp.path().join("old");
        let replace = || {
            fs::rename(&sub, &old).unwrap();
            fs::create_dir(&sub).unwrap();
            fs::write(sub.join("inner"), b"new private version").unwrap();
        };
        // Plan an update in the late case too.
        if late {
            fs::write(sub.join("inner"), b"edited here").unwrap();
        } else {
            replace();
        }
        f.drive.move_to("child", "docs");
        let attempted = std::sync::Arc::new(AtomicBool::new(false));
        let flag = attempted.clone();
        *f.drive.before_session.lock().unwrap() =
            Some(Box::new(move || flag.store(true, Ordering::SeqCst)));
        let done = AtomicBool::new(false);
        let first = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {
                if late && !done.swap(true, Ordering::SeqCst) {
                    replace();
                }
            })
            .await
            .unwrap();
        for r in [first, f.pass().await] {
            assert!(r.failures.is_empty());
            assert!(r.conflicts.iter().any(|c| c.path == sub.join("inner")));
            assert_eq!(
                (r.moved, r.uploaded, r.downloaded, r.removed, r.trashed),
                (0, 0, 0, 0, 0)
            );
        }
        assert!(!attempted.load(Ordering::SeqCst));
        assert!(f.drive.requests().is_empty());
        assert_eq!(f.evidence("child").1, saved);
        assert!(
            f.state()
                .unresolved(&f.owner.id)
                .unwrap()
                .iter()
                .any(|h| h.item.as_ref() == Some(&saved.id) && h.path == saved.path)
        );
        assert_eq!(f.drive.raw("child"), b"nested");
        assert_eq!(fs::read(sub.join("inner")).unwrap(), b"new private version");
        assert_eq!(
            fs::read(old.join("inner")).unwrap(),
            if late {
                b"edited here".as_slice()
            } else {
                b"nested".as_slice()
            }
        );
        assert!(!f.root.join("inner").exists());
    }
    let f = Fixture::new();
    f.pass().await;
    let edit = f.tmp.path().join("edit");
    fs::write(&edit, b"atomic edit").unwrap();
    fs::rename(edit, f.mapped("child")).unwrap();
    f.drive.move_to("child", "docs");
    let r = f.pass().await;
    assert!(r.conflicts.is_empty());
    assert_eq!((r.moved, r.uploaded), (1, 1));
    f.check("child", "inner", b"atomic edit");
    assert_move_only(&f.pass().await, 0);
}

#[tokio::test]
async fn fs03_conflicted_drive_child_holds_outgoing_parent() {
    private_volume!();
    use ports::Journal;
    use std::os::unix::fs::MetadataExt;
    for incoming in [false, true] {
        for same_metadata in [false, true] {
            let mut f = two_selections().await;
            f.drive = f.drive.with_folder("docs", "p", "P");
            writable_share(&f, "other");
            f.pass().await;
            let (parent, id) = if incoming {
                ("p", "sample")
            } else {
                ("sub", "child")
            };
            let saved = f.evidence(id).1;
            let prior = f.evidence(parent).1;
            let dest = f.mapped("other").join(if incoming { "P" } else { "Sub" });
            let initial = f.mapped(id);
            let local = if !same_metadata {
                "private changes"
            } else if incoming {
                "other"
            } else {
                "edited"
            };
            fs::write(&initial, local).unwrap();
            if same_metadata {
                fs::File::open(&initial)
                    .unwrap()
                    .set_modified(saved.local_modified)
                    .unwrap();
            }
            fs::rename(f.mapped(parent), &dest).unwrap();
            let physical = if incoming {
                f.drive.move_to(id, parent);
                initial
            } else {
                dest.join("inner")
            };
            let relative = if incoming {
                saved.path.clone()
            } else {
                f.evidence("other").1.path.join("Sub/inner")
            };
            f.drive.set_content(id, "remote edit");
            f.drive = f.drive.with_content("docs", "free", "free", "independent");
            for scan in 0..2 {
                let r = f.pass().await;
                assert!(r.conflicts.iter().any(|c| c.path == physical));
                assert_eq!(
                    (
                        r.moved,
                        r.moved_in_drive,
                        r.trashed,
                        r.removed,
                        r.uploaded,
                        r.downloaded
                    ),
                    (0, 0, 0, 0, 0, usize::from(scan == 0))
                );
                assert!(f.drive.requests().is_empty());
                assert_eq!(f.drive.raw(id), b"remote edit");
                assert_eq!(fs::read(&physical).unwrap(), local.as_bytes());
                assert_eq!(fs::read(f.mapped("free")).unwrap(), b"independent");
                assert_eq!(f.evidence(id).1, saved);
                assert_eq!(f.evidence(parent).1, prior);
                assert!(
                    f.drive
                        .find("other", dest.file_name().unwrap().to_str().unwrap())
                        .is_none()
                );
                let holds = f.state().unresolved(&f.owner.id).unwrap();
                assert!(holds.iter().any(|h| h.item.as_ref() == Some(&saved.id)
                    && h.path == relative
                    && h.reason == "local-version"
                    && h.inode == fs::metadata(&physical).unwrap().ino()
                    && h.digest.is_some()));
                assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
            }
        }
    }
}

#[tokio::test]
async fn fs03_late_file_exchange_cannot_rebind_the_moving_id() {
    private_volume!();
    late_exchange(false).await;
}

#[tokio::test]
async fn fs03_inherited_move_cannot_rebind_a_child_update() {
    private_volume!();
    late_exchange(true).await;
}

async fn late_exchange(folder: bool) {
    use ports::Journal;
    use std::sync::atomic::{AtomicBool, Ordering};
    for swap in [false, true] {
        let f = if folder {
            two_selections().await
        } else {
            Fixture::new()
        };
        f.pass().await;
        let child = f.evidence("child").1;
        let sample = f.evidence("sample").1;
        let from = f.mapped("child");
        let other = f.mapped("sample");
        let aside = f.tmp.path().join("aside");
        fs::write(&from, b"edited child").unwrap();
        let parent = f.evidence("sub").1;
        if folder {
            f.drive.move_to("sub", "other");
        } else {
            f.drive.move_to("child", "docs");
        }
        let attempted = std::sync::Arc::new(AtomicBool::new(false));
        let flag = attempted.clone();
        *f.drive.before_session.lock().unwrap() =
            Some(Box::new(move || flag.store(true, Ordering::SeqCst)));
        let done = AtomicBool::new(false);
        let first = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {
                if !done.swap(true, Ordering::SeqCst) {
                    fs::rename(&from, &aside).unwrap();
                    fs::rename(&other, &from).unwrap();
                    if swap {
                        fs::rename(&aside, &other).unwrap();
                    }
                }
            })
            .await
            .unwrap();
        for r in [first, f.pass().await] {
            assert!(r.failures.is_empty() && r.conflicts.iter().any(|c| c.path == from));
            assert_eq!(
                (r.moved, r.uploaded, r.downloaded, r.removed, r.trashed),
                (0, 0, 0, 0, 0)
            );
        }
        assert!(f.drive.requests().is_empty() && !attempted.load(Ordering::SeqCst));
        assert_eq!(f.evidence("child").1, child);
        assert_eq!(f.evidence("sub").1, parent);
        if folder {
            assert!(!f.mapped("other").join("Sub").exists());
            assert!(
                f.state()
                    .unresolved(&f.owner.id)
                    .unwrap()
                    .iter()
                    .any(|h| h.path == child.path
                        && h.item.as_ref() == Some(&child.id)
                        && h.reason == "local-version")
            );
        }
        assert_eq!(f.evidence("sample").1, sample);
        assert_eq!(f.drive.raw("child"), b"nested");
        assert_eq!(f.drive.raw("sample"), b"first");
        assert_eq!(fs::read(from).unwrap(), b"first");
        assert_eq!(
            fs::read(if swap { other } else { aside }).unwrap(),
            b"edited child"
        );
        assert!(!f.root.join("inner").exists());
        assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
    }
}

#[tokio::test]
async fn fs03_renamed_conflicting_member_holds_its_drive_parent() {
    private_volume!();
    use ports::Journal;
    use std::os::unix::fs::MetadataExt;
    for incoming in [true, false] {
        for same in [false, true] {
            let mut f = two_selections().await;
            f.drive = f.drive.with_folder("docs", "p", "P");
            writable_share(&f, "other");
            f.pass().await;
            let (parent, id) = if incoming {
                ("p", "sample")
            } else {
                ("sub", "child")
            };
            let saved = f.evidence(id).1;
            let prior = f.evidence(parent).1;
            let physical = f.root.join("private");
            let local = if !same {
                "local version"
            } else if incoming {
                "other"
            } else {
                "edited"
            };
            fs::rename(f.mapped(id), &physical).unwrap();
            fs::write(&physical, local).unwrap();
            if same {
                fs::File::open(&physical)
                    .unwrap()
                    .set_modified(saved.local_modified)
                    .unwrap();
            }
            let name = if incoming { "P" } else { "Sub" };
            fs::rename(f.mapped(parent), f.mapped("other").join(name)).unwrap();
            if incoming {
                f.drive.move_to(id, parent);
            }
            f.drive.set_content(id, "remote edit");
            let path = f.evidence("docs").1.path.join("private");
            for _ in 0..2 {
                let r = f.pass().await;
                assert!(r.conflicts.iter().any(|c| c.path == physical));
                assert_eq!(
                    (
                        r.moved,
                        r.moved_in_drive,
                        r.trashed,
                        r.removed,
                        r.uploaded,
                        r.downloaded
                    ),
                    (0, 0, 0, 0, 0, 0)
                );
                assert!(f.drive.requests().is_empty() && f.drive.find("other", name).is_none());
                assert_eq!(f.evidence(parent).1, prior);
                assert_eq!(f.evidence(id).1, saved);
                assert_eq!(f.drive.raw(id), b"remote edit");
                assert_eq!(fs::read(&physical).unwrap(), local.as_bytes());
                let holds = f.state().unresolved(&f.owner.id).unwrap();
                assert!(holds.iter().any(|h| h.item.as_ref() == Some(&saved.id)
                    && h.path == path
                    && h.reason == "local-version"
                    && h.inode == fs::metadata(&physical).unwrap().ino()
                    && h.digest.is_some()));
                assert!(
                    holds
                        .iter()
                        .all(|h| h.path != path || h.item.as_ref() == Some(&saved.id))
                );
                assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
            }
        }
    }
}

#[tokio::test]
async fn fs03_outgoing_folder_rechecks_current_members() {
    private_volume!();
    use ports::Journal;
    use std::sync::atomic::{AtomicBool, Ordering};
    for case in ["file", "parent", "late", "ambiguous"] {
        let mut f = two_selections().await;
        f.drive = f
            .drive
            .with_folder("sub", "deep", "Deep")
            .with_content("deep", "leaf", "leaf", "old");
        writable_share(&f, "other");
        f.pass().await;
        let saved = f.evidence("leaf").1;
        let prior = f.evidence("sub").1;
        let dest = f.mapped("other").join("Sub");
        fs::rename(f.mapped("sub"), &dest).unwrap();
        let physical = dest.join("Deep/leaf");
        fs::write(&physical, b"local edit").unwrap();
        if case == "file" || case == "parent" {
            f.drive.set_content("leaf", "remote edit");
            if case == "file" {
                f.drive
                    .observed_coordinates("leaf", "leaf", &["deep", "outside"]);
            } else {
                f.drive
                    .observed_coordinates("deep", "Deep", &["sub", "outside"]);
            }
        }
        let done = AtomicBool::new(false);
        let first = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {
                if !done.swap(true, Ordering::SeqCst) {
                    if case == "late" {
                        f.drive.set_content("leaf", "remote edit");
                    }
                    if case == "ambiguous" {
                        f.drive
                            .observed_coordinates("deep", "Deep", &["sub", "outside"]);
                    }
                }
            })
            .await
            .unwrap();
        for r in [first, f.pass().await] {
            assert!(r.failures.is_empty() && !r.conflicts.is_empty());
            assert_eq!(
                (
                    r.moved_in_drive,
                    r.trashed,
                    r.removed,
                    r.uploaded,
                    r.downloaded
                ),
                (0, 0, 0, 0, 0)
            );
        }
        assert_eq!(f.evidence("leaf").1, saved);
        assert_eq!(f.evidence("sub").1, prior);
        assert!(f.drive.requests().is_empty() && f.drive.find("other", "Sub").is_none());
        assert_eq!(fs::read(&physical).unwrap(), b"local edit");
        let holds = f.state().unresolved(&f.owner.id).unwrap();
        if case != "ambiguous" {
            assert_eq!(f.drive.raw("leaf"), b"remote edit");
            assert!(holds.iter().any(|h| h.item.as_ref() == Some(&saved.id)
                && h.path == f.evidence("other").1.path.join("Sub/Deep/leaf")
                && h.digest.is_some()));
        } else {
            assert_eq!(f.drive.raw("leaf"), b"old");
            assert!(!holds.is_empty());
        }
        assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
    }
}

#[tokio::test]
async fn fs03_displaced_member_is_verified_before_sharing() {
    private_volume!();
    use ports::Journal;
    for edited in [false, true] {
        let mut f = two_selections().await;
        f.drive = f.drive.with_folder("docs", "p", "P");
        writable_share(&f, "other");
        f.pass().await;
        let saved = f.evidence("sample").1;
        let physical = f.root.join("private");
        fs::rename(f.mapped("sample"), &physical).unwrap();
        if edited {
            fs::write(&physical, b"other").unwrap();
            fs::File::open(&physical)
                .unwrap()
                .set_modified(saved.local_modified)
                .unwrap();
        }
        let dest = f.mapped("other").join("P");
        fs::rename(f.mapped("p"), &dest).unwrap();
        f.drive.move_to("sample", "p");
        let r = f.pass().await;
        assert_eq!(
            (r.uploaded, r.downloaded, r.removed, r.trashed),
            (0, 0, 0, 0)
        );
        if edited {
            for pass in [r, f.pass().await] {
                assert!(pass.conflicts.iter().any(|c| c.path == physical));
                assert_eq!((pass.moved, pass.moved_in_drive), (0, 0));
            }
            assert!(f.drive.requests().is_empty() && f.drive.find("other", "P").is_none());
            assert_eq!(f.evidence("sample").1, saved);
            assert_eq!(fs::read(&physical).unwrap(), b"other");
            assert!(
                f.state()
                    .unresolved(&f.owner.id)
                    .unwrap()
                    .iter()
                    .any(|h| h.item.as_ref() == Some(&saved.id)
                        && h.path.ends_with("Docs/private")
                        && h.digest.is_some())
            );
        } else {
            assert!(r.conflicts.is_empty());
            assert_eq!((r.moved, r.moved_in_drive), (1, 1));
            assert_eq!(f.mapped("sample"), dest.join("résumé.txt"));
            assert_eq!(fs::read(f.mapped("sample")).unwrap(), b"first");
            assert_move_only(&f.pass().await, 0);
        }
        assert_eq!(f.drive.raw("sample"), b"first");
        assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
    }
}

#[tokio::test]
async fn fs03_new_members_checked_before_sharing() {
    private_volume!();
    use ports::Journal;
    for local in ["none", "provider", "local", "folder"] {
        let mut f = two_selections().await;
        writable_share(&f, "other");
        f.pass().await;
        let saved = f.evidence("sub").1;
        let dest = f.mapped("other").join("Sub");
        fs::rename(f.mapped("sub"), &dest).unwrap();
        let physical = dest.join("private");
        f.drive = f
            .drive
            .with_content("sub", "incoming", "private", "provider");
        match local {
            "none" => (),
            "folder" => fs::create_dir(&physical).unwrap(),
            bytes => fs::write(&physical, bytes).unwrap(),
        }
        let r = f.pass().await;
        assert_eq!((r.uploaded, r.trashed, r.removed, r.moved), (0, 0, 0, 0));
        if matches!(local, "local" | "folder") {
            for pass in [r, f.pass().await] {
                assert!(pass.conflicts.iter().any(|c| c.path == physical));
                assert_eq!((pass.moved_in_drive, pass.downloaded), (0, 0));
            }
            assert!(f.drive.requests().is_empty() && f.drive.find("other", "Sub").is_none());
            assert_eq!(f.evidence("sub").1, saved);
            let key = if local == "folder" {
                assert!(physical.is_dir());
                "type-clash"
            } else {
                assert_eq!(fs::read(&physical).unwrap(), b"local");
                "local-version"
            };
            assert!(f.state().unresolved(&f.owner.id).unwrap().iter().any(|h| {
                h.item.as_ref().is_some_and(|id| id.as_str() == "incoming")
                    && h.path.ends_with("Other/Sub/private")
                    && h.reason == key
            }));
        } else {
            assert!(r.conflicts.is_empty());
            assert_eq!(
                (r.moved_in_drive, r.downloaded),
                (1, usize::from(local == "none"))
            );
            assert_eq!(f.mapped("incoming"), physical);
            assert_eq!(f.evidence("incoming").1.selection.as_str(), "other");
            assert_eq!(fs::read(&physical).unwrap(), b"provider");
            assert_move_only(&f.pass().await, 0);
        }
        assert_eq!(f.drive.raw("incoming"), b"provider");
        assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
    }
}

#[tokio::test]
async fn fs03_folder_waits_for_a_free_member_destination() {
    private_volume!();
    use ports::Journal;
    use std::sync::atomic::{AtomicBool, Ordering};
    for outgoing in [false, true] {
        for directory in [false, true] {
            let mut f = two_selections().await;
            writable_share(&f, "other");
            f.pass().await;
            let parent = f.evidence("sub").1;
            let saved = f.evidence("child").1;
            let old = f.mapped("sub");
            let dest = f.mapped("other").join("Sub");
            let local = if outgoing {
                fs::rename(&old, &dest).unwrap();
                &dest
            } else {
                f.drive.move_to("sub", "other");
                &old
            };
            f.drive.rename("child", "private");
            let disputed = local.join("private");
            if directory {
                fs::create_dir(&disputed).unwrap();
            }
            let done = AtomicBool::new(false);
            let first =
                SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
                    .execute(&f.owner, &SyncOptions::default(), &|_| {
                        if !directory && !done.swap(true, Ordering::SeqCst) {
                            fs::write(&disputed, b"local").unwrap();
                        }
                    })
                    .await
                    .unwrap();
            assert!(
                first.failures.is_empty() && first.conflicts.iter().any(|c| c.path == disputed)
            );
            assert_eq!(
                (
                    first.moved,
                    first.moved_in_drive,
                    first.downloaded,
                    first.uploaded
                ),
                (0, 0, 0, 0)
            );
            assert!(
                f.state()
                    .unresolved(&f.owner.id)
                    .unwrap()
                    .iter()
                    .any(|h| h.item.as_ref() == Some(&saved.id)
                        && h.path.ends_with("Sub/private")
                        && h.reason
                            == if directory {
                                "type-clash"
                            } else {
                                "local-version"
                            })
            );
            f.drive = f.drive.with_content("docs", "free", "free", "independent");
            let second = f.pass().await;
            assert_eq!(
                (
                    second.moved,
                    second.moved_in_drive,
                    second.downloaded,
                    second.uploaded
                ),
                (0, 0, 1, 0)
            );
            assert!(!second.conflicts.is_empty());
            assert_eq!(fs::read(f.mapped("free")).unwrap(), b"independent");
            assert!(
                f.drive.requests().is_empty() && f.state().pending(&f.owner.id).unwrap().is_empty()
            );
            assert_eq!(f.evidence("sub").1, parent);
            assert_eq!(f.evidence("child").1, saved);
            assert_eq!(fs::read(local.join("inner")).unwrap(), b"nested");
            if directory {
                assert!(disputed.is_dir());
            } else {
                assert_eq!(fs::read(&disputed).unwrap(), b"local");
            }
            assert_eq!(f.drive.raw("child"), b"nested");
        }
    }
}

#[tokio::test]
async fn fs03_incoming_file_requires_its_original_source_route() {
    private_volume!();
    use ports::Journal;
    use std::sync::atomic::{AtomicBool, Ordering};
    for late in [false, true] {
        let mut f = two_selections().await;
        f.drive = f.drive.with_folder("docs", "p", "P");
        writable_share(&f, "other");
        f.pass().await;
        let saved = f.evidence("child").1;
        let parent = f.evidence("p").1;
        let sub = f.mapped("sub");
        let from = f.mapped("child");
        let aside = f.tmp.path().join("old-parent");
        let exchange = || {
            fs::rename(&sub, &aside).unwrap();
            fs::create_dir(&sub).unwrap();
            fs::rename(aside.join("inner"), &from).unwrap();
        };
        fs::rename(f.mapped("p"), f.mapped("other").join("P")).unwrap();
        f.drive.move_to("child", "p");
        if !late {
            exchange();
        }
        let done = AtomicBool::new(false);
        let first = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {
                if late && !done.swap(true, Ordering::SeqCst) {
                    exchange();
                }
            })
            .await
            .unwrap();
        for r in [first, f.pass().await] {
            assert!(r.failures.is_empty() && !r.conflicts.is_empty());
            assert_eq!(
                (
                    r.moved,
                    r.moved_in_drive,
                    r.trashed,
                    r.removed,
                    r.uploaded,
                    r.downloaded
                ),
                (0, 0, 0, 0, 0, 0)
            );
        }
        assert!(f.drive.requests().is_empty());
        assert_eq!(f.evidence("p").1, parent);
        assert_eq!(f.evidence("child").1, saved);
        assert_eq!(fs::read(from).unwrap(), b"nested");
        assert!(
            f.state()
                .unresolved(&f.owner.id)
                .unwrap()
                .iter()
                .any(|h| h.item.as_ref() == Some(&saved.id) && h.path == saved.path)
        );
        assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
    }
}

#[tokio::test]
async fn fs03_shared_parent_accepts_a_verified_child_swap() {
    private_volume!();
    let mut f = two_selections().await;
    f.drive = f.drive.with_content("sub", "second", "sibling", "two");
    writable_share(&f, "other");
    f.pass().await;
    let dest = f.mapped("other").join("Sub");
    fs::rename(f.mapped("sub"), &dest).unwrap();
    f.drive.rename("child", "sibling");
    f.drive.rename("second", "inner");
    let r = f.pass().await;
    assert!(r.conflicts.is_empty());
    assert_eq!(
        (
            r.moved,
            r.moved_in_drive,
            r.uploaded,
            r.downloaded,
            r.removed,
            r.trashed
        ),
        (2, 1, 0, 0, 0, 0)
    );
    assert_eq!(f.drive.requests(), [("A".into(), "move", "sub".into())]);
    for (id, name, bytes) in [("child", "sibling", "nested"), ("second", "inner", "two")] {
        assert_eq!(f.mapped(id), dest.join(name));
        assert_eq!(fs::read(f.mapped(id)).unwrap(), bytes.as_bytes());
        assert_eq!(f.drive.find("sub", name).unwrap().id.as_str(), id);
    }
    assert_move_only(&f.pass().await, 0);
}

fn assert_creation_tags(f: &Fixture, id: &DriveItemId) {
    use revolution_drive_application::mass_changes::{Change, MassFile, Observation, merge};
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(f.tmp.path().join("profile/installation.json")).unwrap())
            .unwrap();
    let events: Vec<Observation> = serde_json::from_value(record["observations"].clone()).unwrap();
    let file = MassFile::item("root", id).unwrap();
    let wanted = merge(
        &[],
        &f.owner.id,
        &[(file.clone(), Change::Move), (file, Change::Addition)],
        0,
    )
    .unwrap();
    for (tag, kind, _) in wanted {
        assert_eq!(
            events
                .iter()
                .filter(|(key, code, _)| *key == tag && *code == kind)
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn fs03_new_members_count_once_before_the_folder_moves() {
    private_volume!();
    for (outgoing, create) in [(true, false), (false, false), (false, true)] {
        for total in [199, 200] {
            let mut f = two_selections().await;
            f.pass().await;
            let old = f.mapped("sub");
            let dest = f.mapped("other").join("Sub");
            for n in 1..total {
                let name = format!("member-{n}");
                if !create || n != 2 {
                    f.drive = f.drive.with_content("sub", &name, &name, "same");
                }
                fs::write(old.join(&name), b"same").unwrap();
            }
            if outgoing {
                fs::rename(&old, &dest).unwrap();
            } else {
                f.drive.move_to("sub", "other");
            }
            let counts = if total == 200 {
                let counts = blocked_mirror(&f).await;
                assert_eq!(old.exists(), !outgoing);
                assert_eq!(dest.exists(), outgoing);
                let db = rusqlite::Connection::open_with_flags(
                    f.tmp.path().join("profile/state.sqlite3"),
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )
                .unwrap();
                let writes: i64 = db
                    .query_row(
                        "SELECT count(*) FROM operations WHERE intent IN ('move','move-local','create')",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(writes, 0);
                counts
            } else {
                let r = f.pass().await;
                assert!(r.conflicts.is_empty());
                assert_eq!(
                    (r.moved, r.moved_in_drive, r.uploaded, r.downloaded),
                    (
                        usize::from(!outgoing),
                        usize::from(outgoing),
                        usize::from(create),
                        0
                    )
                );
                assert_eq!(f.mapped("member-1"), dest.join("member-1"));
                assert_eq!(f.evidence("member-1").1.selection.as_str(), "other");
                assert_eq!(
                    f.drive.find("sub", "member-1").unwrap().id.as_str(),
                    "member-1"
                );
                assert_eq!(fs::read(f.mapped("member-1")).unwrap(), b"same");
                let counts = observed_counts(&f);
                assert_move_only(&f.pass().await, 0);
                assert_eq!(observed_counts(&f).categories, counts.categories);
                if create {
                    let new = f.drive.find("sub", "member-2").unwrap();
                    assert_eq!(f.mapped(new.id.as_str()), dest.join("member-2"));
                    assert_eq!(f.drive.raw(new.id.as_str()), b"same");
                    assert_creation_tags(&f, &new.id);
                    assert_eq!(f.drive.requests(), [("A".into(), "create", "sub".into())]);
                }
                counts
            };
            assert_eq!(counts.total(), total);
            assert_eq!(counts.by_rule, [total, 0, 0, 0, 0]);
            assert_eq!(counts.categories, [total - 1, 0, 0, 0, 0, total]);
        }
    }
}

#[tokio::test]
async fn fs03_departing_owner_must_be_able_to_release_the_name() {
    private_volume!();
    use ports::Journal;
    for obstacle in ["empty", "file", "directory"] {
        let f = two_selections().await;
        writable_share(&f, "other");
        f.pass().await;
        let child = f.evidence("child").1;
        let sample = f.evidence("sample").1;
        let parent = f.evidence("sub").1;
        let dest = f.mapped("other").join("Sub");
        let target = f.root.join("private");
        fs::rename(f.mapped("sub"), &dest).unwrap();
        f.drive.move_to("child", "docs");
        f.drive.rename("child", "private");
        f.drive.move_to("sample", "sub");
        f.drive.rename("sample", "inner");
        match obstacle {
            "file" => fs::write(&target, b"local").unwrap(),
            "directory" => fs::create_dir(&target).unwrap(),
            _ => (),
        }
        let first = f.pass().await;
        if obstacle == "empty" {
            assert!(first.conflicts.is_empty());
            assert_eq!(
                (
                    first.moved,
                    first.moved_in_drive,
                    first.downloaded,
                    first.uploaded
                ),
                (2, 1, 0, 0)
            );
            assert_eq!(f.mapped("child"), target);
            assert_eq!(f.mapped("sample"), dest.join("inner"));
            assert_eq!(fs::read(&target).unwrap(), b"nested");
            assert_eq!(fs::read(dest.join("inner")).unwrap(), b"first");
            assert_eq!(f.drive.requests(), [("A".into(), "move", "sub".into())]);
            assert_move_only(&f.pass().await, 0);
        } else {
            for r in [first, f.pass().await] {
                assert!(r.conflicts.iter().any(|c| c.path == target));
                assert_eq!(
                    (
                        r.moved,
                        r.moved_in_drive,
                        r.uploaded,
                        r.downloaded,
                        r.removed,
                        r.trashed
                    ),
                    (0, 0, 0, 0, 0, 0)
                );
            }
            assert!(f.drive.requests().is_empty());
            assert_eq!(f.evidence("sub").1, parent);
            assert_eq!(f.evidence("child").1, child);
            assert_eq!(f.evidence("sample").1, sample);
            assert_eq!(fs::read(dest.join("inner")).unwrap(), b"nested");
            assert_eq!(fs::read(f.mapped("sample")).unwrap(), b"first");
            let holds = f.state().unresolved(&f.owner.id).unwrap();
            assert_eq!(holds.len(), 1);
            assert_eq!(holds[0].item.as_ref(), Some(&child.id));
            assert!(holds[0].path.ends_with("Docs/private"));
            if obstacle == "file" {
                assert_eq!(fs::read(&target).unwrap(), b"local");
                assert_eq!(holds[0].reason, "local-version");
            } else {
                assert!(target.is_dir());
                assert_eq!(holds[0].reason, "type-clash");
            }
        }
        assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
        assert_eq!(f.drive.raw("child"), b"nested");
        assert_eq!(f.drive.raw("sample"), b"first");
    }
}

#[tokio::test]
async fn fs03_download_after_release_does_not_inherit_the_previous_copy() {
    private_volume!();
    for outgoing in [false, true] {
        let mut f = two_selections().await;
        f.pass().await;
        let dest = f.mapped("other").join("Sub");
        if outgoing {
            fs::rename(f.mapped("sub"), &dest).unwrap();
        } else {
            f.drive.move_to("sub", "other");
        }
        f.drive.rename("child", "final");
        f.drive = f.drive.with_content("sub", "new", "inner", "different");
        let r = f.pass().await;
        assert!(r.conflicts.is_empty());
        assert_eq!(
            (r.moved, r.moved_in_drive, r.downloaded, r.uploaded),
            (1 + usize::from(!outgoing), usize::from(outgoing), 1, 0)
        );
        assert_eq!(f.mapped("child"), dest.join("final"));
        assert_eq!(f.mapped("new"), dest.join("inner"));
        assert_eq!(fs::read(f.mapped("child")).unwrap(), b"nested");
        assert_eq!(fs::read(f.mapped("new")).unwrap(), b"different");
        let counts = observed_counts(&f);
        assert_eq!(
            counts.categories,
            [1, 0, 0, 1, 0, 1 + usize::from(outgoing)]
        );
        assert_eq!(counts.by_rule, [2, 0, 0, 1, 0]);
        assert_move_only(&f.pass().await, 0);
    }
}

#[tokio::test]
async fn fs03_late_cleanup_cannot_release_an_earlier_destination() {
    private_volume!();
    use ports::Journal;
    for outgoing in [false, true] {
        for missing in [false, true] {
            let mut f = two_selections().await;
            f.drive = f.drive.with_folder("sub", "empty", "Empty");
            writable_share(&f, "other");
            f.pass().await;
            let sample = f.evidence("sample").1;
            let parent = f.evidence("sub").1;
            if missing {
                fs::remove_file(f.mapped("sample")).unwrap();
            }
            let local = if outgoing {
                let dest = f.mapped("other").join("Sub");
                fs::rename(f.mapped("sub"), &dest).unwrap();
                dest
            } else {
                f.drive.move_to("sub", "other");
                f.mapped("sub")
            };
            let folder = local.join("Empty");
            if !missing {
                fs::write(folder.join("private"), b"local").unwrap();
            }
            f.drive.remove("empty");
            f.drive.move_to("sample", "sub");
            f.drive.rename("sample", "Empty");
            for _ in 0..2 {
                let r = f.pass().await;
                assert!(!r.conflicts.is_empty());
                assert_eq!(
                    (
                        r.moved,
                        r.moved_in_drive,
                        r.uploaded,
                        r.downloaded,
                        r.removed,
                        r.trashed
                    ),
                    (0, 0, 0, 0, 0, 0)
                );
                assert!(f.drive.requests().is_empty() && folder.is_dir());
                assert_eq!(f.evidence("sub").1, parent);
                assert_eq!(f.evidence("sample").1, sample);
                assert_eq!(f.drive.raw("sample"), b"first");
                assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
                assert!(
                    f.state()
                        .unresolved(&f.owner.id)
                        .unwrap()
                        .iter()
                        .any(|h| h.item.as_ref() == Some(&sample.id)
                            && h.path.ends_with("Sub/Empty"))
                );
            }
            if !missing {
                assert_eq!(fs::read(folder.join("private")).unwrap(), b"local");
                assert_eq!(fs::read(f.mapped("sample")).unwrap(), b"first");
            }
        }
    }
}

#[tokio::test]
async fn fs03_incoming_parent_retains_the_renamed_child_conflict() {
    private_volume!();
    use ports::Journal;
    use std::os::unix::fs::MetadataExt;
    for same in [false, true] {
        let mut f = two_selections().await;
        f.pass().await;
        let child = f.evidence("child").1;
        let sub = f.evidence("sub").1;
        let source = f.mapped("sub").join("private");
        fs::rename(f.mapped("child"), &source).unwrap();
        let local = if same {
            "edited"
        } else {
            "different local bytes"
        };
        fs::write(&source, local).unwrap();
        if same {
            fs::File::open(&source)
                .unwrap()
                .set_modified(child.local_modified)
                .unwrap();
        }
        f.drive.move_to("sub", "other");
        f.drive.set_content("child", "remote edit");
        let first = f.pass().await;
        assert!(first.conflicts.iter().any(|c| c.path == source));
        assert_eq!((first.moved, first.uploaded, first.downloaded), (0, 0, 0));
        let before = f.state().unresolved(&f.owner.id).unwrap();
        assert!(before.iter().any(|h| h.item.as_ref() == Some(&child.id)
            && h.path == sub.path.join("private")
            && h.inode == fs::metadata(&source).unwrap().ino()
            && h.digest.is_some()
            && h.reason == "local-version"));
        let aside = f.tmp.path().join("saved");
        fs::rename(&source, &aside).unwrap();
        f.drive = f.drive.with_content("docs", "free", "free", "independent");
        let second = f.pass().await;
        assert!(!second.conflicts.is_empty());
        assert_eq!(
            (
                second.moved,
                second.uploaded,
                second.downloaded,
                second.removed,
                second.trashed
            ),
            (0, 0, 1, 0, 0)
        );
        assert_eq!(fs::read(f.mapped("free")).unwrap(), b"independent");
        assert_eq!(fs::read(aside).unwrap(), local.as_bytes());
        assert_eq!(f.drive.raw("child"), b"remote edit");
        assert_eq!(f.evidence("sub").1, sub);
        assert_eq!(f.evidence("child").1, child);
        assert!(!f.mapped("child").exists() && !f.mapped("other").join("Sub").exists());
        assert!(
            f.drive.requests().is_empty() && f.state().pending(&f.owner.id).unwrap().is_empty()
        );
        assert!(
            f.state()
                .unresolved(&f.owner.id)
                .unwrap()
                .iter()
                .any(|h| h.item.as_ref() == Some(&child.id) && h.path == sub.path.join("private"))
        );
    }
}

#[tokio::test]
async fn fs03_late_aside_collision_stops_the_swap_before_sharing() {
    private_volume!();
    use ports::Journal;
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut f = two_selections().await;
    f.drive = f.drive.with_content("sub", "second", "sibling", "two");
    writable_share(&f, "other");
    f.pass().await;
    let dest = f.mapped("other").join("Sub");
    fs::rename(f.mapped("sub"), &dest).unwrap();
    f.drive.rename("child", "sibling");
    f.drive.rename("second", "inner");
    let aside = dest.join(".revolution-drive-move-child");
    let done = AtomicBool::new(false);
    let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {
            if !done.swap(true, Ordering::SeqCst) {
                fs::write(&aside, b"later").unwrap();
            }
        })
        .await
        .unwrap();
    assert!(r.failures.is_empty() && r.conflicts.iter().any(|c| c.path == aside));
    assert_eq!(
        (r.moved, r.moved_in_drive, r.uploaded, r.downloaded),
        (0, 0, 0, 0)
    );
    assert!(f.drive.requests().is_empty() && f.state().pending(&f.owner.id).unwrap().is_empty());
    assert_eq!(fs::read(aside).unwrap(), b"later");
    assert_eq!(fs::read(dest.join("inner")).unwrap(), b"nested");
    assert_eq!(fs::read(dest.join("sibling")).unwrap(), b"two");
}

#[tokio::test]
async fn fs03_displaced_third_owner_keeps_its_saved_slot() {
    private_volume!();
    use ports::Journal;
    for blocked in [false, true] {
        let mut f = two_selections().await;
        f.drive = f
            .drive
            .with_content("docs", "third", "private", "third bytes");
        writable_share(&f, "other");
        f.pass().await;
        let dest = f.mapped("other").join("Sub");
        let mine = f.root.join("mine");
        let target = f.root.join("blocked");
        let saved = f.evidence("third").1;
        fs::rename(f.mapped("sub"), &dest).unwrap();
        fs::rename(f.mapped("third"), &mine).unwrap();
        f.drive.rename("third", "blocked");
        f.drive.move_to("child", "docs");
        f.drive.rename("child", "private");
        f.drive.move_to("sample", "sub");
        f.drive.rename("sample", "inner");
        if blocked {
            fs::write(&target, b"existing").unwrap();
        }
        let r = f.pass().await;
        if blocked {
            assert!(r.conflicts.iter().any(|c| c.path == target));
            assert_eq!(
                (r.moved, r.moved_in_drive, r.uploaded, r.downloaded),
                (0, 0, 0, 0)
            );
            assert!(!f.pass().await.conflicts.is_empty());
            assert!(f.drive.requests().is_empty());
            assert_eq!(fs::read(&target).unwrap(), b"existing");
            assert_eq!(fs::read(&mine).unwrap(), b"third bytes");
            assert_eq!(f.evidence("third").1, saved);
            assert!(f.state().unresolved(&f.owner.id).unwrap().iter().any(|h|h.item.as_ref()==Some(&saved.id) && h.path.ends_with("Docs/blocked")));
        } else {
            assert!(r.conflicts.is_empty());
            assert_eq!((r.moved, r.moved_in_drive), (3, 1));
            assert_eq!(f.mapped("third"), target);
            assert_eq!(fs::read(target).unwrap(), b"third bytes");
            assert_eq!(fs::read(f.root.join("private")).unwrap(), b"nested");
            assert_eq!(fs::read(dest.join("inner")).unwrap(), b"first");
            assert_move_only(&f.pass().await, 0);
        }
        assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
    }
}

#[tokio::test]
async fn fs03_changed_shortcut_cannot_promise_a_release() {
    private_volume!();
    let mut f = two_selections().await;
    f.drive = f.drive.with_item(
        "sub",
        "native",
        "Note",
        revolution_drive_domain::ItemKind::GoogleDoc {
            url: "https://example.invalid/document".into(),
        },
    );
    writable_share(&f, "other");
    f.pass().await;
    let original = f.mapped("native");
    let name = original.file_name().unwrap().to_str().unwrap();
    let bytes = fs::read(&original).unwrap();
    fs::File::open(&original)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    let dest = f.mapped("other").join("Sub");
    fs::rename(f.mapped("sub"), &dest).unwrap();
    f.drive.remove("native");
    f.drive.move_to("sample", "sub");
    f.drive.rename("sample", name);
    let r = f.pass().await;
    assert!(!r.conflicts.is_empty());
    assert_eq!(
        (
            r.moved,
            r.moved_in_drive,
            r.uploaded,
            r.downloaded,
            r.removed
        ),
        (0, 0, 0, 0, 0)
    );
    assert!(f.drive.requests().is_empty());
    assert_eq!(fs::read(dest.join(name)).unwrap(), bytes);
    assert_eq!(fs::read(f.mapped("sample")).unwrap(), b"first");
}

#[tokio::test]
async fn fs03_renamed_child_keeps_remote_deletion_after_parent_move() {
    private_volume!();
    use ports::Journal;
    for outgoing in [false, true] {
        for same in [false, true] {
            let mut f = two_selections().await;
            f.pass().await;
            let (owner, child) = f.evidence("child");
            let private = f.mapped("sub").join("private");
            let dest = f.mapped("other").join("Sub");
            fs::rename(f.mapped("child"), &private).unwrap();
            let bytes = if same {
                "edited"
            } else {
                "different local bytes"
            };
            fs::write(&private, bytes).unwrap();
            if same {
                fs::File::open(&private)
                    .unwrap()
                    .set_modified(child.local_modified)
                    .unwrap();
            }
            if outgoing {
                fs::rename(f.mapped("sub"), &dest).unwrap();
            } else {
                f.drive.move_to("sub", "other");
            }
            f.drive.remove("child");
            let path = if outgoing {
                dest.join("private")
            } else {
                private
            };
            let parent = f.evidence("sub").1;
            let first = f.pass().await;
            let row = f.evidence("child").1;
            assert_eq!(f.evidence("sub").1, parent);
            assert_eq!(row, child);
            let conflict_path = if outgoing {
                f.evidence("other").1.path.join("Sub/private")
            } else {
                row.path.with_file_name("private")
            };
            let held = |f: &Fixture| {
                f.state()
                    .unresolved(&owner)
                    .unwrap()
                    .into_iter()
                    .find(|h| {
                        h.item.as_ref() == Some(&child.id)
                            && h.path == conflict_path
                            && h.reason == "remote-deletion"
                    })
                    .unwrap()
            };
            let before = held(&f);
            assert!(before.inode == child.local_inode && before.digest.is_some());
            let aside = f.tmp.path().join("saved");
            fs::rename(&path, &aside).unwrap();
            f.drive = f.drive.with_content("docs", "free", "free", "independent");
            for (r, downloads) in [(first, 0), (f.pass().await, 1)] {
                assert!(r.conflicts.iter().any(|c|c.path==path && c.reason==revolution_drive_application::use_cases::ConflictReason::RemoteDeletion));
                assert_eq!(
                    (
                        r.moved,
                        r.moved_in_drive,
                        r.uploaded,
                        r.downloaded,
                        r.removed,
                        r.trashed
                    ),
                    (0, 0, 0, downloads, 0, 0)
                );
            }
            assert_eq!(held(&f).digest, before.digest);
            f.check("free", "free", b"independent");
            assert_eq!(f.evidence("child").1, row);
            assert!(!f.mapped("child").exists() && !path.exists());
            assert_eq!(fs::read(aside).unwrap(), bytes.as_bytes());
            assert!(
                f.drive.find("sub", "private").is_none() && f.drive.find("sub", "inner").is_none()
            );
            assert!(f.drive.requests().is_empty());
            assert!(f.state().pending(&owner).unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn fs03_incoming_folder_can_restore_a_chain_of_absent_files() {
    private_volume!();
    use ports::Journal;
    use std::sync::atomic::{AtomicBool, Ordering};
    for late in [false, true] {
        let mut f = two_selections().await;
        f.drive = f.drive.with_content("sub", "second", "beta", "two");
        f.pass().await;
        let parent = f.mapped("sub");
        let beta = f.mapped("second");
        let old = f.evidence("second").1;
        fs::remove_file(f.mapped("child")).unwrap();
        fs::remove_file(&beta).unwrap();
        f.drive.move_to("sub", "other");
        f.drive.rename("child", "beta");
        f.drive.rename("second", "gamma");
        let done = AtomicBool::new(false);
        let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {
                if late && !done.swap(true, Ordering::SeqCst) {
                    fs::write(&beta, b"late").unwrap();
                }
            })
            .await
            .unwrap();
        assert!(r.failures.is_empty() && f.drive.requests().is_empty());
        assert_eq!((r.removed, r.trashed, r.uploaded), (0, 0, 0));
        if late {
            assert!(!r.conflicts.is_empty());
            assert_eq!((r.moved, r.downloaded), (0, 0));
            assert_eq!(fs::read(&beta).unwrap(), b"late");
            assert_eq!(f.mapped("sub"), parent);
            assert_eq!(f.evidence("second").1, old);
            assert!(!f.pass().await.conflicts.is_empty());
        } else {
            let dest = f.mapped("other").join("Sub");
            assert!(r.conflicts.is_empty());
            assert_eq!((r.moved, r.downloaded), (1, 2));
            assert_eq!(f.mapped("sub"), dest);
            assert!(!parent.exists() && !dest.join("inner").exists());
            for (id, name, content) in [("child", "beta", "nested"), ("second", "gamma", "two")] {
                assert_eq!(f.mapped(id), dest.join(name));
                assert_eq!(fs::read(f.mapped(id)).unwrap(), content.as_bytes());
                assert_eq!(f.evidence(id).1.selection.as_str(), "other");
            }
            assert_move_only(&f.pass().await, 0);
        }
        assert!(
            f.drive.requests().is_empty() && f.state().pending(&f.owner.id).unwrap().is_empty()
        );
    }
}

#[tokio::test]
async fn fs03_parent_and_file_renames_keep_a_local_only_edit() {
    private_volume!();
    use ports::Journal;
    for edited in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.mapped("child");
        if edited {
            let fresh = f.tmp.path().join("fresh");
            fs::write(&fresh, b"local edit").unwrap();
            fs::rename(fresh, &path).unwrap();
        } else {
            fs::File::open(&path)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH)
                .unwrap();
        }
        f.drive.rename("sub", "Renamed");
        f.drive.rename("child", "received");
        let r = f.pass().await;
        assert!(r.conflicts.is_empty());
        assert_eq!(
            (
                r.moved,
                r.moved_in_drive,
                r.uploaded,
                r.downloaded,
                r.removed,
                r.trashed
            ),
            (2, 0, usize::from(edited), 0, 0, 0)
        );
        let content = if edited { "local edit" } else { "nested" };
        f.check("child", "Renamed/received", content.as_bytes());
        assert_eq!(f.drive.raw("child"), content.as_bytes());
        assert!(!path.exists());
        assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
        assert_move_only(&f.pass().await, 0);
    }
}

#[tokio::test]
async fn fs03_missing_swap_has_durable_conflicts() {
    private_volume!();
    use ports::Journal;
    use std::sync::atomic::Ordering;
    let mut f = Fixture::new();
    f.drive = f
        .drive
        .with_content("docs", "one", "x", "first")
        .with_content("docs", "two", "z", "second");
    f.pass().await;
    let rows = [f.evidence("one").1, f.evidence("two").1];
    let downloads = f.drive.download_calls.load(Ordering::SeqCst);
    fs::remove_file(f.mapped("one")).unwrap();
    fs::remove_file(f.mapped("two")).unwrap();
    f.drive.rename("one", "z");
    f.drive.rename("two", "x");
    for _ in 0..2 {
        let report = f.pass().await;
        assert_eq!(report.conflicts.len(), 2);
        let holds = f.state().unresolved(&f.owner.id).unwrap();
        assert_eq!(holds.len(), 2);
        for row in &rows {
            assert_eq!(f.evidence(row.id.as_str()).1, *row);
            assert!(holds.iter().any(|h| h.item.as_ref() == Some(&row.id)
                && h.path == row.path
                && h.reason == "local-version"));
            assert!(
                report
                    .conflicts
                    .iter()
                    .any(|c| c.path == f.mapped(row.id.as_str()))
            );
            assert!(!f.mapped(row.id.as_str()).exists());
        }
        assert_eq!(f.drive.raw("one"), b"first");
        assert_eq!(f.drive.raw("two"), b"second");
        assert_eq!(f.drive.download_calls.load(Ordering::SeqCst), downloads);
        assert!(f.drive.requests().is_empty());
        assert_eq!(
            (
                report.downloaded,
                report.uploaded,
                report.removed,
                report.trashed
            ),
            (0, 0, 0, 0)
        );
    }
}

#[tokio::test]
async fn fs03_next_rename_uses_the_verified_destination_selection() {
    private_volume!();
    use ports::Journal;
    for displaced in [false, true] {
        let mut f = Fixture::new();
        f.drive = f.drive.with_folder("root", "other", "Other");
        ChangeSelection::new(&f.tokens(), &f.drive, &f.settings, &Filesystem, &f.state())
            .select(&f.owner, &DriveItemId::new("other"))
            .await
            .unwrap();
        f.pass().await;
        let other = f.mapped("other");
        let target = other.join("first.txt");
        if displaced {
            fs::rename(f.mapped("sample"), f.root.join("Sub/local")).unwrap();
        }
        f.drive.move_to("sample", "other");
        f.drive.rename("sample", "first.txt");
        assert_move_only(&f.pass().await, 1);
        assert_eq!(f.mapped("sample"), target);
        assert_eq!(f.evidence("sample").1.selection.as_str(), "other");
        fs::rename(target, other.join("second.txt")).unwrap();
        let report = f.pass().await;
        assert_eq!(report.moved_in_drive, 1);
        assert!(report.conflicts.is_empty());
        assert_move_only(&f.pass().await, 0);
        assert_eq!(
            f.drive.find("other", "second.txt").unwrap().id.as_str(),
            "sample"
        );
        assert_eq!(f.mapped("sample"), other.join("second.txt"));
        assert_eq!(fs::read(f.mapped("sample")).unwrap(), b"first");
        assert_eq!(f.drive.raw("sample"), b"first");
        assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
        assert_eq!(f.drive.requests(), [("A".into(), "move", "sample".into())]);
    }
}

#[tokio::test]
async fn fs03_missing_local_entry_does_not_release_a_mapped_destination() {
    private_volume!();
    let mut f = Fixture::new();
    f.drive = f
        .drive
        .with_content("docs", "one", "x", "first")
        .with_content("docs", "two", "z", "second");
    f.pass().await;
    let one = f.evidence("one");
    let two = f.evidence("two");
    fs::remove_file(f.mapped("one")).unwrap();
    fs::rename(f.mapped("two"), f.root.join("t")).unwrap();
    f.drive.rename("one", "y");
    f.drive.rename("two", "x");
    for _ in 0..2 {
        let report = f.pass().await;
        assert!(!report.conflicts.is_empty());
        assert_eq!((report.moved, report.removed, report.trashed), (0, 0, 0));
        assert!(!f.root.join("x").exists());
        assert_eq!(fs::read(f.root.join("t")).unwrap(), b"second");
        assert_eq!(f.evidence("one"), one);
        assert_eq!(f.evidence("two"), two);
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn fs03_simultaneous_folder_swap_holds_the_dependent_upload() {
    private_volume!();
    let mut f = Fixture::new();
    f.drive = f
        .drive
        .with_folder("docs", "left", "Left")
        .with_folder("docs", "right", "Right");
    f.pass().await;
    let left = f.evidence("left");
    let right = f.evidence("right");
    fs::write(f.root.join("Left/private"), b"local").unwrap();
    for (from, to) in [("Left", "temp"), ("Right", "Left"), ("temp", "Right")] {
        fs::rename(f.root.join(from), f.root.join(to)).unwrap();
    }
    f.drive.rename("left", "Right");
    f.drive.rename("right", "Left");
    for _ in 0..2 {
        let report = f.pass().await;
        assert!(!report.conflicts.is_empty());
        assert_eq!(
            (report.moved, report.uploaded, report.moved_in_drive),
            (0, 0, 0)
        );
        assert_eq!(fs::read(f.root.join("Right/private")).unwrap(), b"local");
        assert_eq!(f.evidence("left"), left);
        assert_eq!(f.evidence("right"), right);
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn fs03_reuse_waits_for_the_saved_path_in_either_id_order() {
    private_volume!();
    for id in ["a", "z"] {
        let mut f = Fixture::new();
        f.drive = f.drive.with_content("docs", id, "next", "second");
        f.pass().await;
        fs::rename(f.mapped("sample"), f.root.join("Sub/local")).unwrap();
        f.drive.rename("sample", "final");
        f.drive.rename(id, "résumé.txt");
        f.drive = f
            .drive
            .with_folder("docs", "incoming", "next")
            .with_content("incoming", "inside", "nested", "new");
        f.drive.move_to("child", "incoming");
        let report = f.pass().await;
        assert!(report.conflicts.is_empty());
        assert_eq!(
            (report.moved, report.downloaded, report.uploaded),
            (3, 1, 0)
        );
        f.check("child", "next/inner", b"nested");
        f.check("sample", "final", b"first");
        f.check(id, "résumé.txt", b"second");
        f.check("inside", "next/nested", b"new");
        assert_eq!(f.mapped("incoming"), f.root.join("next"));
        assert_move_only(&f.pass().await, 0);
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn fs03_occupied_folder_target_never_authorizes_a_child_upload() {
    private_volume!();
    for replaced in [false, true] {
        let mut f = Fixture::new();
        f.drive = f.drive.with_folder("docs", "left", "Left");
        f.pass().await;
        let left = f.evidence("left");
        if replaced {
            fs::rename(f.mapped("left"), f.root.join("Third")).unwrap();
            fs::create_dir(f.root.join("Left")).unwrap();
        }
        fs::create_dir_all(f.root.join("Right/subfolder")).unwrap();
        fs::write(f.root.join("Right/private"), b"local").unwrap();
        f.drive.rename("left", "Right");
        for _ in 0..2 {
            let report = f.pass().await;
            assert!(!report.conflicts.is_empty());
            assert_eq!(
                (report.moved, report.uploaded, report.moved_in_drive),
                (0, 0, 0)
            );
            assert_eq!(fs::read(f.root.join("Right/private")).unwrap(), b"local");
            assert_eq!(f.evidence("left"), left);
            assert!(f.drive.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn fs03_replaced_folder_stops_the_outgoing_move_before_dispatch() {
    private_volume!();
    let f = Fixture::new();
    f.pass().await;
    let folder = f.evidence("sub");
    let child = f.evidence("child");
    let to = f.root.join("Renamed");
    let kept = f.tmp.path().join("kept");
    fs::rename(f.mapped("sub"), &to).unwrap();
    let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute_confirmed(&f.owner, &SyncOptions::default(), &[], &|_| {
            if !kept.exists() {
                fs::rename(&to, &kept).unwrap();
                fs::write(&to, b"local").unwrap();
            }
        })
        .await
        .unwrap();
    assert!(report.failures.is_empty());
    assert!(report.conflicts.iter().any(|c| c.path == to));
    assert_eq!(report.moved_in_drive, 0);
    assert_eq!(f.evidence("sub"), folder);
    assert_eq!(f.evidence("child"), child);
    assert_eq!(fs::read(&to).unwrap(), b"local");
    assert_eq!(fs::read(kept.join("inner")).unwrap(), b"nested");
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn fs04_atomic_save() {
    private_volume!();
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
    let counts = observed_counts(&f);
    assert_eq!(counts.categories, [0, 1, 0, 0, 0, 0]);
    assert_eq!(counts.total(), 1);
}

#[tokio::test]
async fn tr01_trash_then_restore() {
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    assert_eq!(fs::read(&b_path).unwrap(), b"private");
    assert!(drive_b.requests().is_empty());
    fs::write(&b_path, b"changed on B").unwrap();
    sync_b().await;
    assert_eq!(
        drive_b.requests(),
        [("B".into(), "update", "sample".into())]
    );
    let counts = observed_counts(&f);
    // A deleted sample and added third. B edited a different sample.
    assert_eq!(counts.categories, [1, 1, 1, 0, 0, 0]);
    assert_eq!(counts.total(), 3);
}

#[tokio::test]
async fn ex01_equal_size_and_timestamp_do_not_prove_clean_content() {
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    assert!(f.drive.id_batches.lock().unwrap().is_empty());
    f.idle().await;
}

#[tokio::test]
async fn lc07_replay_actions_under_two_languages() {
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
        assert!(f.drive.id_batches.lock().unwrap().is_empty());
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
                        planned: None,
                        demand: 1,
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
    private_volume!();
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

async fn blocked_mirror(f: &Fixture) -> revolution_drive_application::mass_changes::Counts {
    use revolution_drive_application::mass_changes::MassStatus;
    let state = f.state();
    let result = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
        .execute_confirmed(&f.owner, &SyncOptions::default(), &[], &|_| {})
        .await;
    assert!(result.is_err());
    assert!(f.drive.requests().is_empty());
    let Some(MassStatus::Alarm(counts)) =
        revolution_drive_adapter_sqlite::Profile::mass_status(&f.tmp.path().join("profile"), None)
    else {
        panic!()
    };
    counts
}

#[tokio::test]
async fn second_dot_extension_stops_thirty_provider_renames() {
    private_volume!();
    let mut f = Fixture::new();
    for i in 0..30 {
        let folder = format!("folder{i}");
        f.drive = f.drive.with_folder("docs", &folder, &folder).with_content(
            &folder,
            &format!("item{i}"),
            "..txt",
            "protected",
        );
    }
    f.pass().await;
    for i in 0..30 {
        let folder = f.root.join(format!("folder{i}"));
        fs::rename(folder.join("..txt"), folder.join("..enc")).unwrap();
    }
    assert_eq!(blocked_mirror(&f).await.by_rule, [30, 0, 0, 30, 30]);
    for i in 0..30 {
        assert_eq!(
            fs::read(f.root.join(format!("folder{i}/..enc"))).unwrap(),
            b"protected"
        );
        assert_eq!(f.drive.raw(&format!("item{i}")), b"protected");
    }
}

#[tokio::test]
async fn numbered_projection_still_renames_the_provider_item() {
    private_volume!();
    use ports::{Change, Journal, MassFile};
    let mut f = Fixture::new();
    f.drive = f
        .drive
        .with_content("docs", "second", "résumé.txt", "other");
    f.pass().await;
    let path = f.mapped("second");
    assert_eq!(path.file_name().unwrap(), "résumé (2).txt");
    let to = f.root.join("Sub/résumé (2).txt");
    fs::rename(&path, &to).unwrap();
    let prior: Vec<_> = (0..99)
        .map(|i| {
            (
                MassFile::item("root", &DriveItemId::new(i.to_string())).unwrap(),
                Change::Rename,
            )
        })
        .collect();
    f.state().observe(&f.owner.id, &prior).unwrap();
    assert_eq!(blocked_mirror(&f).await.by_rule, [100, 0, 0, 100, 0]);
    assert_eq!(fs::read(to).unwrap(), b"other");
}

#[tokio::test]
async fn actual_move_source_trips_extension_rule_before_download() {
    private_volume!();
    let mut f = Fixture::new();
    for i in 0..30 {
        f.drive = f.drive.with_content(
            "docs",
            &format!("item{i}"),
            &format!("file{i}.txt"),
            "first",
        );
    }
    f.pass().await;
    for i in 0..30 {
        fs::rename(
            f.root.join(format!("file{i}.txt")),
            f.root.join(format!("file{i}.enc")),
        )
        .unwrap();
        f.drive.set_content(&format!("item{i}"), "other");
    }
    let counts = blocked_mirror(&f).await;
    assert_eq!(counts.by_rule, [30, 30, 0, 30, 30]);
    assert_eq!(counts.categories, [0, 30, 0, 30, 30, 0]);
    for i in 0..30 {
        assert_eq!(
            fs::read(f.root.join(format!("file{i}.enc"))).unwrap(),
            b"first"
        );
    }
}

#[tokio::test]
async fn mass_shortcut_rebuild_retains_both_receipts_for_one_rename() {
    private_volume!();
    let mut f = Fixture::new();
    f.drive = f.drive.with_item("docs", "doc", "a.txt", native_kind());
    f.pass().await;
    let original = f.drive.find("docs", "a.txt").unwrap();
    f.drive.rename("doc", "b.enc");
    assert_eq!(
        f.drive.find("docs", "b.enc").unwrap().modified,
        original.modified
    );
    f.pass().await;
    assert!(!f.root.join("a.txt.html").exists());
    assert_eq!(
        fs::read(f.root.join("b.enc.html")).unwrap(),
        shortcut_bytes("b.enc")
    );
    assert_eq!(observed_counts(&f).by_rule, [1, 0, 0, 1, 1]);
    let events = discoveries(&f);
    let stream = fs::read_to_string(f.tmp.path().join("profile/mass-activity/1-0.data")).unwrap();
    let rows = stream
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    for (action, path) in [("remove-local", "a.txt.html"), ("download", "b.enc.html")] {
        let change = events
            .iter()
            .find(|e| e["identity"] == "doc" && e["step"]["action"] == action)
            .unwrap();
        let proofs = rows
            .iter()
            .filter_map(|row| row.get("Operation"))
            .filter(|w| w["plan"] == change["plan"])
            .collect::<Vec<_>>();
        assert_eq!(proofs.len(), 1, "{action}");
        assert_eq!(proofs[0]["outcome"], "Succeeded");
        assert_eq!(proofs[0]["result"], "doc");
        assert_eq!(proofs[0]["step"]["to"], format!("My Drive/Docs/{path}"));
    }
    assert_move_only(&f.pass().await, 0);
}

#[tokio::test]
async fn shortcut_extensions_agree_for_moved_present_and_missing_copies() {
    private_volume!();
    for local in ["moved", "present", "missing"] {
        let mut f = Fixture::new();
        for i in 0..30 {
            f.drive = f.drive.with_item(
                "docs",
                &format!("doc{i}"),
                &format!("d{i}.txt"),
                revolution_drive_domain::ItemKind::GoogleDoc {
                    url: format!("https://example.invalid/doc/{i}"),
                },
            );
        }
        f.pass().await;
        for i in 0..30 {
            let from = f.root.join(format!("d{i}.txt.html"));
            match local {
                "moved" => fs::rename(from, f.root.join(format!("Sub/d{i}.txt.html"))).unwrap(),
                "missing" => fs::remove_file(from).unwrap(),
                _ => assert!(from.is_file()),
            }
            f.drive.rename(&format!("doc{i}"), &format!("d{i}.enc"));
        }
        let counts = blocked_mirror(&f).await;
        assert_eq!(counts.by_rule, [30, 0, 0, 30, 30], "{local}");
        assert_eq!(counts.categories, [0, 0, 0, 30, 30, 0], "{local}");
        if local == "present" {
            let events = discoveries(&f);
            for action in ["remove-local", "download"] {
                let members = events
                    .iter()
                    .filter(|e| e["step"]["action"] == action)
                    .map(|e| e["identity"].as_str().unwrap())
                    .collect::<std::collections::BTreeSet<_>>();
                assert_eq!(members.len(), 30);
            }
        }
        for i in 0..30 {
            assert!(!f.root.join(format!("d{i}.enc.html")).exists());
            let folder = if local == "moved" {
                f.root.join("Sub")
            } else {
                f.root.clone()
            };
            let original = folder.join(format!("d{i}.txt.html"));
            if local == "missing" {
                assert!(!original.exists());
            } else {
                assert!(
                    fs::read_to_string(original)
                        .unwrap()
                        .contains(&format!("https://example.invalid/doc/{i}"))
                );
            }
        }
    }

    // Ordinary HTML files retain their own suffix.
    let mut f = Fixture::new();
    f.drive = f.drive.with_content("docs", "web", "d.txt.html", "page");
    f.pass().await;
    f.drive.rename("web", "d.enc.html");
    f.pass().await;
    assert_eq!(observed_counts(&f).by_rule, [1, 0, 0, 1, 0]);
    f.check("web", "d.enc.html", b"page");
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn moved_html_retains_its_extension_at_the_rename_limit() {
    private_volume!();
    use ports::{Change, Journal, MassFile};
    let mut f = Fixture::new();
    f.drive = f.drive.with_content("docs", "web", "d.txt.html", "page");
    f.pass().await;
    let saved_path = || {
        let connection = rusqlite::Connection::open_with_flags(
            f.tmp.path().join("profile/state.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        connection
            .query_row(
                "SELECT path FROM synced_items WHERE account_id=?1 AND item_id=?2",
                [f.owner.id.as_str(), "web"],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
    };
    let prior = saved_path();
    assert!(prior.ends_with("/d.txt.html"));
    fs::rename(f.root.join("d.txt.html"), f.root.join("Sub/d.txt.html")).unwrap();
    f.drive.rename("web", "d.enc.html");
    let other_names: Vec<_> = (0..99)
        .map(|i| {
            (
                MassFile::item("root", &DriveItemId::new(i.to_string())).unwrap(),
                Change::Rename,
            )
        })
        .collect();
    f.state().observe(&f.owner.id, &other_names).unwrap();
    assert_eq!(blocked_mirror(&f).await.by_rule, [100, 0, 0, 100, 0]);
    assert_eq!(saved_path(), prior);
    assert_eq!(fs::read(f.root.join("Sub/d.txt.html")).unwrap(), b"page");
    assert_eq!(f.drive.raw("web"), b"page");
    assert!(!f.root.join("d.enc.html").exists());
    assert!(!f.root.join("d.txt.html").exists());
}

#[tokio::test]
async fn shortcut_extensions_compare_original_slashes_and_literal_lookalikes() {
    private_volume!();
    use ports::Journal;
    let mut f = Fixture::new();
    for i in 0..30 {
        f.drive = f.drive.with_item(
            "docs",
            &format!("doc{i}"),
            &format!("d{i}.q/x"),
            revolution_drive_domain::ItemKind::GoogleDoc {
                url: format!("https://example.invalid/doc/{i}"),
            },
        );
    }
    f.pass().await;
    assert_eq!(f.state().shortcut_titles(&f.owner.id).unwrap().len(), 30);
    assert!(
        f.state()
            .shortcut_titles(&revolution_drive_domain::AccountId::new("other"))
            .unwrap()
            .is_empty()
    );
    for i in 0..30 {
        f.drive.rename(&format!("doc{i}"), &format!("r{i}.q/x"));
    }
    assert!(f.pass().await.conflicts.is_empty());
    assert_eq!(observed_counts(&f).by_rule, [30, 0, 0, 30, 0]);
    assert!(f.drive.requests().is_empty());
    for i in 0..30 {
        let path = f.root.join(format!("r{i}.q／x.html"));
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains(&format!("<title>r{i}.q/x</title>"))
        );
        if i < 15 {
            fs::remove_file(path).unwrap();
        }
        f.drive.rename(&format!("doc{i}"), &format!("z{i}.q／x"));
    }
    assert_eq!(blocked_mirror(&f).await.by_rule, [30, 0, 0, 30, 30]);
    for i in 0..30 {
        assert!(!f.root.join(format!("z{i}.q／x.html")).exists());
        assert_eq!(f.root.join(format!("r{i}.q／x.html")).exists(), i >= 15);
    }
}

#[tokio::test]
async fn changed_documents_keep_both_rules_at_an_unchanged_shortcut_path() {
    private_volume!();
    use revolution_drive_domain::{ItemKind, local_name::local_name};
    let doc = |i: usize| ItemKind::GoogleDoc {
        url: format!("https://example.invalid/doc/{i}"),
    };
    for truncated in [false, true] {
        let titles: Vec<_> = (0..30)
            .map(|i| {
                if truncated {
                    let stem = format!("d{i:02}{}", "a".repeat(248));
                    (format!("{stem}.txt"), format!("{stem}.enc"))
                } else {
                    (format!("d{i}.q/x"), format!("d{i}.q／x"))
                }
            })
            .collect();
        let mut f = Fixture::new();
        for (i, (old, new)) in titles.iter().enumerate() {
            assert_ne!(old, new);
            assert_eq!(local_name(old, &doc(i)), local_name(new, &doc(i)));
            f.drive = f.drive.with_item("docs", &format!("doc{i}"), old, doc(i));
        }
        f.pass().await;
        for (i, (old, new)) in titles.iter().enumerate() {
            let path = f.root.join(local_name(old, &doc(i)));
            assert!(
                fs::read_to_string(&path)
                    .unwrap()
                    .contains(&format!("<title>{old}</title>"))
            );
            if i < 15 {
                fs::remove_file(path).unwrap();
            }
            // Same identity and URL, new title and provider modification time.
            f.drive = f.drive.with_item("docs", &format!("doc{i}"), new, doc(i));
        }
        let counts = blocked_mirror(&f).await;
        assert_eq!(counts.by_rule, [30, 30, 0, 30, 30]);
        assert_eq!(counts.categories, [0, 30, 0, 30, 30, 0]);
        for (i, (old, _)) in titles.iter().enumerate() {
            let path = f.root.join(local_name(old, &doc(i)));
            if i < 15 {
                assert!(!path.exists());
            } else {
                assert!(
                    fs::read_to_string(path)
                        .unwrap()
                        .contains(&format!("<title>{old}</title>"))
                );
            }
        }
    }
}

#[tokio::test]
async fn same_path_document_refresh_does_not_invent_a_move() {
    private_volume!();
    let mut f = Fixture::new();
    let doc = revolution_drive_domain::ItemKind::GoogleDoc {
        url: "https://example.invalid/doc/stable".into(),
    };
    f.drive = f.drive.with_item("docs", "stable", "note.q/x", doc.clone());
    f.pass().await;
    f.drive = f.drive.with_item("docs", "stable", "note.q/x", doc);
    f.pass().await;
    let counts = observed_counts(&f);
    assert_eq!(counts.by_rule, [1, 1, 0, 0, 0]);
    assert_eq!(counts.categories, [0, 1, 0, 0, 0, 0]);
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn truncated_shortcuts_use_the_confirmed_title_or_hold_the_plan() {
    private_volume!();
    use ports::Journal;
    let mut f = Fixture::new();
    let source = format!("{}.txt", "a".repeat(251));
    let target = format!("{}.txt", "z".repeat(251));
    let url = "https://example.invalid/doc/native";
    f.drive = f.drive.with_item(
        "docs",
        "native",
        &source,
        revolution_drive_domain::ItemKind::GoogleDoc { url: url.into() },
    );
    f.pass().await;
    let original = f.mapped("native");
    assert_eq!(
        original.file_name().unwrap().to_str().unwrap(),
        format!("{}.html", "a".repeat(250))
    );
    f.drive.rename("native", &target);
    assert!(f.pass().await.conflicts.is_empty());
    assert_eq!(observed_counts(&f).by_rule, [1, 0, 0, 1, 0]);
    assert!(
        fs::read_to_string(f.mapped("native"))
            .unwrap()
            .contains(&target)
    );
    assert!(f.drive.requests().is_empty());

    // An adopted shortcut has no download receipt to reverse truncation.
    let mut f = Fixture::new();
    f.drive = f.drive.with_item(
        "docs",
        "native",
        &source,
        revolution_drive_domain::ItemKind::GoogleDoc { url: url.into() },
    );
    fs::create_dir_all(&f.root).unwrap();
    let path = f.root.join(format!("{}.html", "a".repeat(250)));
    let bytes = revolution_drive_domain::local_name::google_doc_shortcut(&source, url);
    fs::write(&path, bytes.as_bytes()).unwrap();
    assert!(f.pass().await.conflicts.is_empty());
    assert_eq!(f.mapped("native"), path);
    assert!(f.state().shortcut_titles(&f.owner.id).unwrap().is_empty());
    f.drive.rename("native", &target);
    let result = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute_confirmed(&f.owner, &SyncOptions::default(), &[], &|_| {})
        .await;
    assert!(result.is_err());
    assert_eq!(fs::read(&path).unwrap(), bytes.as_bytes());
    assert_eq!(f.mapped("native"), path);
    assert!(!f.root.join(format!("{}.html", "z".repeat(250))).exists());
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn generated_shortcut_numbers_do_not_change_document_extensions() {
    private_volume!();
    let doc = |i: usize| revolution_drive_domain::ItemKind::GoogleDoc {
        url: format!("https://example.invalid/doc/{i}"),
    };
    let mut f = Fixture::new();
    f.drive = f.drive.with_item("sub", "original", "same.txt", doc(0));
    for i in 1..=30 {
        let folder = format!("folder{i}");
        f.drive = f.drive.with_folder("docs", &folder, &folder).with_item(
            &folder,
            &format!("doc{i}"),
            "same.txt",
            doc(i),
        );
    }
    f.pass().await;
    for i in 1..=30 {
        f.drive.move_to(&format!("doc{i}"), "sub");
    }
    assert!(f.pass().await.conflicts.is_empty());
    assert_eq!(observed_counts(&f).categories, [0, 0, 0, 0, 0, 30]);
    assert!(f.drive.requests().is_empty());
    for i in 1..=30 {
        assert!(
            f.root
                .join(format!("Sub/same.txt ({}).html", i + 1))
                .is_file()
        );
        f.drive.rename(&format!("doc{i}"), &format!("new{i}.txt"));
    }
    assert!(f.pass().await.conflicts.is_empty());
    let counts = observed_counts(&f);
    assert_eq!(counts.by_rule, [30, 0, 0, 30, 0]);
    for i in 1..=30 {
        assert!(
            fs::read_to_string(f.root.join(format!("Sub/new{i}.txt.html")))
                .unwrap()
                .contains(&format!("https://example.invalid/doc/{i}"))
        );
    }
    assert!(f.drive.requests().is_empty());

    // A provider title can itself end in a numeric suffix.
    let mut f = Fixture::new();
    f.drive = f
        .drive
        .with_item("docs", "literal", "report.txt (2)", doc(1));
    f.pass().await;
    f.drive.rename("literal", "final.txt");
    f.pass().await;
    assert_eq!(observed_counts(&f).by_rule, [1, 0, 0, 1, 1]);
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn empty_folder_cleanup_and_shortcut_rebuilds_are_not_deletions() {
    private_volume!();
    let mut f = Fixture::new();
    f.drive = f.drive.with_folder("docs", "source", "Source");
    for i in 0..50 {
        f.drive = f
            .drive
            .with_content("source", &format!("file{i}"), &format!("{i}.txt"), "first")
            .with_item(
                "source",
                &format!("doc{i}"),
                &format!("native{i}"),
                revolution_drive_domain::ItemKind::GoogleDoc {
                    url: format!("https://example.invalid/doc/{i}"),
                },
            );
    }
    f.pass().await;
    for i in 0..50 {
        f.drive.move_to(&format!("file{i}"), "sub");
        f.drive.move_to(&format!("doc{i}"), "sub");
    }
    f.drive.remove("source");
    f.pass().await;
    assert_eq!(observed_counts(&f).categories, [0, 0, 0, 0, 0, 100]);
    assert!(f.drive.requests().is_empty());
    assert!(!f.root.join("Source").exists());
    for i in 0..50 {
        assert_eq!(
            fs::read(f.root.join(format!("Sub/{i}.txt"))).unwrap(),
            b"first"
        );
        assert!(
            fs::read_to_string(f.root.join(format!("Sub/native{i}.html")))
                .unwrap()
                .contains(&format!("https://example.invalid/doc/{i}"))
        );
    }
}

#[tokio::test]
async fn compare_source_bytes_before_moves_and_swaps() {
    private_volume!();
    let mut f = Fixture::new();
    for i in 0..100 {
        f.drive = f
            .drive
            .with_content("docs", &format!("file{i}"), &format!("{i}.txt"), "first");
    }
    f.pass().await;
    for i in 0..100 {
        fs::File::open(f.root.join(format!("{i}.txt")))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(123))
            .unwrap();
        f.drive.move_to(&format!("file{i}"), "sub");
    }
    f.pass().await;
    assert!(f.drive.requests().is_empty());
    assert_eq!(observed_counts(&f).categories, [0, 0, 0, 0, 0, 100]);
    let mut f = Fixture::new();
    f.drive = f.drive.with_content("docs", "other", "other.txt", "first");
    f.pass().await;
    fs::write(f.root.join("résumé.txt"), b"edited").unwrap();
    f.drive.rename("sample", "other.txt");
    f.drive.rename("other", "résumé.txt");
    f.pass().await;
    f.check("sample", "other.txt", b"edited");
    f.check("other", "résumé.txt", b"first");
    assert_eq!(observed_counts(&f).categories, [0, 1, 0, 2, 0, 0]);
    // Confirm a different local revision along with a folder move.
    fs::write(f.root.join("Sub/inner"), b"second").unwrap();
    f.drive.rename("sub", "Renamed");
    f.pass().await;
    assert_eq!(observed_counts(&f).categories, [0, 2, 0, 2, 0, 1]);
    f.check("child", "Renamed/inner", b"second");
}
#[tokio::test]
async fn mass_rename_and_extension_stop_the_mirror_batch() {
    private_volume!();
    use revolution_drive_application::mass_changes::MassStatus;
    let mut f = Fixture::new();
    for i in 0..99 {
        f.drive = f
            .drive
            .with_content("docs", &format!("id{i}"), &format!("file{i}.txt"), "data");
    }
    f.pass().await;
    for i in 0..99 {
        fs::rename(
            f.root.join(format!("file{i}.txt")),
            f.root.join(format!("renamed{i}.txt")),
        )
        .unwrap();
    }
    fs::rename(f.root.join("résumé.txt"), f.root.join("résumé.pdf")).unwrap();
    let state = f.state();
    let result = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
        .execute_confirmed(&f.owner, &SyncOptions::default(), &[], &|_| {})
        .await;
    assert!(result.is_err());
    assert!(f.drive.requests().is_empty());
    assert_eq!(fs::read(f.root.join("résumé.pdf")).unwrap(), b"first");
    let Some(MassStatus::Alarm(counts)) =
        revolution_drive_adapter_sqlite::Profile::mass_status(&f.tmp.path().join("profile"), None)
    else {
        panic!()
    };
    assert_eq!(counts.by_rule, [100, 0, 0, 100, 1]);
}

#[tokio::test]
async fn repeated_names_in_different_folders_move_without_renaming() {
    private_volume!();
    let mut f = Fixture::new();
    f.drive = f
        .drive
        .with_folder("docs", "other", "Other")
        .with_folder("docs", "third", "Third")
        .with_content("sub", "one", "same.txt", "first")
        .with_content("other", "two", "same.txt", "second");
    f.pass().await;
    f.drive.move_to("one", "docs");
    f.drive.move_to("two", "third");
    f.pass().await;
    f.idle().await;
    let counts = observed_counts(&f);
    assert_eq!(counts.categories, [0, 0, 0, 0, 0, 2]);
    assert_eq!(counts.total(), 2);
    assert_eq!(fs::read(f.root.join("same.txt")).unwrap(), b"first");
    assert_eq!(fs::read(f.root.join("Third/same.txt")).unwrap(), b"second");
    assert!(f.drive.requests().is_empty());
}

fn observed_counts(f: &Fixture) -> revolution_drive_application::mass_changes::Counts {
    use revolution_drive_application::mass_changes::{Observation, evaluate};
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(f.tmp.path().join("profile/installation.json")).unwrap())
            .unwrap();
    let events: Vec<Observation> = serde_json::from_value(record["observations"].clone()).unwrap();
    evaluate(&events, events.iter().map(|row| row.2).max().unwrap()).unwrap()
}

#[tokio::test]
async fn stream_extension_is_observed_before_the_move_request() {
    private_volume!();
    use ports::{Change, Journal, MassFile};
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::{mass_changes::MassStatus, streaming::IndexedDrive};
    let f = Fixture::new();
    let token = f.tokens().access_token(&f.owner).await.unwrap();
    let parent = DriveItemId::new("docs");
    let root = f.tmp.path().join("profile");
    let (state, index) = Profile::initialize(&root).unwrap();
    let prior: Vec<_> = (0..29)
        .map(|i| {
            (
                MassFile::item("root", &DriveItemId::new(i.to_string())).unwrap(),
                Change::Extension,
            )
        })
        .collect();
    state.observe(&f.owner.id, &prior).unwrap();
    let log = f.drive.mutation_log();
    let drive = IndexedDrive::new(
        f.drive,
        index,
        f.owner.id.clone(),
        fakes::InMemoryAccounts::with([f.owner.clone()]),
    );
    assert!(
        drive
            .move_item(
                &token,
                &DriveItemId::new("sample"),
                &parent,
                &parent,
                "new.pdf"
            )
            .await
            .is_err()
    );
    assert!(log().is_empty());
    let Some(MassStatus::Alarm(counts)) = Profile::mass_status(&root, None) else {
        panic!()
    };
    assert_eq!(counts.by_rule, [30, 0, 0, 30, 30]);
}

#[tokio::test]
async fn metadata_only_replacements_do_not_trigger_a_global_pause() {
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
            route: Vec::new(),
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
async fn restored_children_of_a_moved_folder_keep_their_content_identity() {
    private_volume!();
    let mut f = Fixture::new();
    for i in 0..99 {
        f.drive = f.drive.with_content(
            "sub",
            &format!("new{i}"),
            &format!("file{i}.txt"),
            "unchanged",
        );
    }
    f.pass().await;
    fs::remove_dir_all(f.mapped("sub")).unwrap();
    f.drive.rename("sub", "Renamed");
    assert!(f.pass().await.conflicts.is_empty());
    let counts = observed_counts(&f);
    assert_eq!(counts.total(), 100);
    assert_eq!(counts.categories, [0, 0, 0, 0, 0, 100]);
    assert_eq!(counts.by_rule, [100, 0, 0, 0, 0]);
    assert!(f.drive.requests().is_empty());
    for i in 0..99 {
        assert_eq!(
            fs::read(f.root.join(format!("Renamed/file{i}.txt"))).unwrap(),
            b"unchanged"
        );
    }
    let f = Fixture::new();
    f.pass().await;
    fs::remove_file(f.mapped("sample")).unwrap();
    f.drive.rename("sample", "renamed.pdf");
    f.drive.set_content("sample", "changed");
    f.pass().await;
    let counts = observed_counts(&f);
    assert_eq!(counts.total(), 1);
    assert_eq!(counts.categories, [0, 1, 0, 1, 1, 0]);
    f.check("sample", "renamed.pdf", b"changed");
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn renamed_missing_folder_rebinds_by_id_and_preserves_sibling_progress() {
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
                f.drive
                    .observed_coordinates("sample", provider, &["docs", "other"]);
            } else {
                f.drive.observed_coordinates(
                    "sample",
                    if moved { "a/b" } else { "a／b" },
                    &["docs"],
                );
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
            f.drive.observed_coordinates("sample", provider, &["docs"]);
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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

fn mirror_activity(root: &std::path::Path) -> Vec<serde_json::Value> {
    fs::read_to_string(root.join("mass-activity/1-0.data"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn mass_alarm_after_first_mirror_chunk_keeps_attempt_across_processes() {
    private_volume!();
    use ports::{Change, Journal, MassFile};
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::mass_changes::MassStatus;
    use revolution_drive_domain::AccountId;
    use std::{os::unix::fs::MetadataExt, sync::atomic::Ordering};
    if let Ok(variant) = std::env::var("RD_MIRROR_CHUNK_ALARM") {
        let root = std::env::current_dir().unwrap();
        let other = Profile::open(&root).unwrap().0;
        let account = AccountId::new("other");
        let changes = (0..50)
            .map(|i| {
                (
                    MassFile::item("team", &DriveItemId::new(i.to_string())).unwrap(),
                    Change::Deletion,
                )
            })
            .collect::<Vec<_>>();
        let result = if variant == "expired" {
            other.observe_after_window_fixture(&account, &changes)
        } else {
            other.observe(&account, &changes)
        };
        assert!(result.is_err());
        let Some(MassStatus::Alarm(counts)) = Profile::mass_status(&root, None) else {
            panic!()
        };
        assert_eq!(counts.categories[2], 50);
        assert_eq!(counts.total(), if variant == "expired" { 50 } else { 51 });
        return;
    }
    for variant in ["recent", "expired"] {
        let f = Fixture::new();
        f.pass().await;
        let root = f.tmp.path().join("profile");
        let path = f.root.join("résumé.txt");
        let inode = path.metadata().unwrap().ino();
        let state = f.state();
        let mappings = state.items(&f.owner.id).unwrap();
        let prior = mappings
            .iter()
            .find(|r| r.id.as_str() == "sample")
            .unwrap()
            .revision();
        let calls = f.drive.download_calls.load(Ordering::SeqCst);
        let requests = f.drive.requests();
        f.drive.set_content("sample", "new remote content");
        let profile = root.clone();
        let partial = f.root.join(format!(
            ".résumé.txt{}",
            revolution_drive_adapter_localfs::PARTIAL_SUFFIX
        ));
        let capture = std::sync::Arc::new(std::sync::OnceLock::new());
        let record = capture.clone();
        *f.drive.after_download_chunk.lock().unwrap() = Some(Box::new(move || {
            assert!(fs::read(partial).unwrap().starts_with(b"new"));
            let rows = mirror_activity(&profile);
            let reads: Vec<_> = rows
                .iter()
                .filter_map(|row| row.get("Transfer"))
                .filter(|t| t["outcome"] == "InFlight")
                .collect();
            assert_eq!(reads.len(), 1);
            let t = reads[0];
            assert_eq!(t["account"], "A");
            assert_eq!(t["drive"], "root");
            assert_eq!(t["item"], "sample");
            assert_eq!(t["prior"], prior);
            assert_eq!(t["path"], "My Drive/Docs/résumé.txt");
            assert_eq!(t["step"]["action"], "download");
            assert_eq!(t["source"], t["step"]["source"]);
            assert!(t["plan"].is_string() && t["attempt"].is_string() && t["operation"].is_null());
            assert!(rows.iter().any(|r| r["Observed"]["plan"] == t["plan"]));
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "mass_alarm_after_first_mirror_chunk_keeps_attempt_across_processes",
                ])
                .current_dir(&profile)
                .env("RD_MIRROR_CHUNK_ALARM", variant)
                .output()
                .unwrap();
            assert!(
                out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
                "{out:?}"
            );
            let marker: serde_json::Value =
                serde_json::from_slice(&fs::read(profile.join("installation.json")).unwrap())
                    .unwrap();
            assert_eq!(marker["activity"]["revision"], 1);
            let held = mirror_activity(&profile);
            assert!(held.iter().any(|r| r["Transfer"] == *t));
            assert_eq!(
                held.iter().any(|r| r["Observed"]["plan"] == t["plan"]),
                variant == "recent"
            );
            record.set((t.clone(), marker)).unwrap();
        }));
        let credentials = f.tokens();
        let sync = SyncAccount::new(&credentials, &f.drive, &Filesystem, &f.settings, &state);
        for _ in 0..2 {
            let result = sync
                .execute(&f.owner, &SyncOptions::default(), &|_| {})
                .await;
            assert!(result.is_err() || !result.unwrap().failures.is_empty());
            assert_eq!(f.drive.download_calls.load(Ordering::SeqCst), calls + 1);
            assert_eq!(f.drive.requests(), requests);
            assert!(state.pending(&f.owner.id).unwrap().is_empty());
            assert_eq!(state.items(&f.owner.id).unwrap(), mappings);
            assert!(state.begin_effect().is_err());
        }
        let (attempt, alarm) = capture.get().unwrap();
        drop(state);
        for _ in 0..2 {
            assert!(Profile::open(&root).is_err());
            assert_eq!(fs::read(&path).unwrap(), b"first");
            assert_eq!(path.metadata().unwrap().ino(), inode);
            let marker: serde_json::Value =
                serde_json::from_slice(&fs::read(root.join("installation.json")).unwrap()).unwrap();
            assert_eq!(marker["incident"], alarm["incident"]);
            assert_eq!(marker["mass_summary"], alarm["mass_summary"]);
            assert_eq!(marker["activity"]["revision"], 2);
            let rows = mirror_activity(&root);
            let result: Vec<_> = rows
                .iter()
                .filter_map(|r| r.get("Transfer"))
                .filter(|t| t["attempt"] == attempt["attempt"])
                .collect();
            assert_eq!(result.len(), 1);
            let mut expected = attempt.clone();
            expected["outcome"] = "Uncertain".into();
            expected["at_alarm"] = "InFlight".into();
            assert!(result[0]["finished"].is_u64());
            expected["finished"] = result[0]["finished"].clone();
            assert_eq!(*result[0], expected);
        }
    }
}

#[tokio::test]
async fn mass_alarm_denies_open_allocation_following_chunk_and_displaced_metadata() {
    private_volume!();
    use ports::{Change, FileWriter, Journal, LocalFileSystem, MassFile};
    use revolution_drive_adapter_sqlite::Profile;
    let f = Fixture::new();
    let root = f.tmp.path().join("profile");
    let state = f.state();
    let peer = Profile::open(&root).unwrap().0;
    let current = f.tmp.path().join("current");
    let next = f.tmp.path().join("next");
    let pending = f.tmp.path().join("pending");
    let scratch = |name: &str| {
        f.tmp.path().join(format!(
            ".{name}{}",
            revolution_drive_adapter_localfs::PARTIAL_SUFFIX
        ))
    };
    fs::write(&current, b"original").unwrap();
    let before = Filesystem.metadata(&current).unwrap().unwrap();
    let mut copy = Filesystem
        .begin_staged(&current, Some(&state))
        .await
        .unwrap();
    let mut empty = Filesystem
        .begin_staged(&pending, Some(&state))
        .await
        .unwrap();
    let block = vec![42u8; 65536];
    copy.write(&block).await.unwrap();
    assert_eq!(fs::read(scratch("current")).unwrap(), block);
    drop(state.destination_capacity(&next, 65536).unwrap());
    // Capacity and the first local write succeeded. An unrelated account
    // publishes a stop before opening another file or writing any more.
    let changes = (0..50)
        .map(|i| {
            (
                MassFile::item("d", &DriveItemId::new(i.to_string())).unwrap(),
                Change::Deletion,
            )
        })
        .collect::<Vec<_>>();
    assert!(
        peer.observe(&revolution_drive_domain::AccountId::new("other"), &changes)
            .is_err()
    );
    assert!(Profile::mass_status(&root, None).is_some());
    assert!(Filesystem.begin_staged(&next, Some(&state)).await.is_err());
    assert!(!scratch("next").exists());
    let called = std::cell::Cell::new(false);
    assert!(
        empty
            .allocate(
                || {
                    called.set(true);
                    state.destination_capacity(&pending, 65536)
                },
                65536,
                None
            )
            .is_err()
    );
    assert!(!called.get());
    assert_eq!(fs::metadata(scratch("pending")).unwrap().len(), 0);
    assert!(copy.write(&[1; 4096]).await.is_err());
    assert_eq!(copy.written(), 65536);
    assert_eq!(fs::read(scratch("current")).unwrap(), block);
    assert!(
        Filesystem
            .publish_staged(copy, before.modified, || panic!(
                "no final authorization after a refused flush"
            ))
            .await
            .is_err()
    );
    let decision = ports::Reviewed {
        id: DriveItemId::new("saved"),
        path: "current".into(),
        effect: "local".into(),
        evidence: "reviewed".into(),
    };
    assert!(
        state
            .prepare_displaced(&f.owner.id, &decision, 65536, "digest", None)
            .is_err()
    );
    assert!(!root.join("recovery/displaced-metadata").exists());
    assert_eq!(Filesystem.metadata(&current).unwrap().unwrap(), before);
    assert_eq!(fs::read(&current).unwrap(), b"original");
    assert!(f.drive.requests().is_empty());
    drop(empty);
    drop((peer, state));
    assert!(Profile::open(&root).is_err());
}

#[tokio::test]
async fn final_mirror_publication_rechecks_pause_and_metadata_preserving_edits() {
    private_volume!();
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
                state.check_dispatch().map(|()| None)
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
                        planned: None,
                        demand: 1,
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
            if matches!(mode, "known" | "matching-alias" | "alias") {
                // Identity collisions are now visible before the POST.
                assert_eq!(pending[0].phase, "queued");
                assert_eq!(pending[0].attempts, 0);
                assert!(pending[0].planned.is_none());
                assert_eq!(pending[0].intent.stage.as_deref(), Some("pending"));
                assert!(log().is_empty());
                continue;
            }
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
    private_volume!();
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
async fn rp05_ordinary_mirror_download_respects_a_different_devices_pause_before_transport() {
    use ports::Journal;
    use std::{os::unix::fs::MetadataExt, sync::atomic::Ordering};
    const CHILD: &str = "RD_RP05_ORDINARY_DOWNLOAD";
    if std::env::var_os(CHILD).is_none() {
        // Give the synthetic claims their own ledger, independent of
        // all other test workers. No host capacity is actually consumed.
        let data = tempfile::tempdir().unwrap();
        // Keep the child harness summary out of the parent inventory.
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "rp05_ordinary_mirror_download_respects_a_different_devices_pause_before_transport",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("XDG_DATA_HOME", data.path())
            .current_dir(data.path())
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "child test failed: {}",
            child.status
        );
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed; 0 failed"));
        assert!(data.path().join("checked").exists());
        return;
    }
    let private = std::env::current_dir().unwrap();
    assert_eq!(std::env::var_os("XDG_DATA_HOME").unwrap(), private);
    assert!(
        private
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".tmp")
    );
    let target = tempfile::tempdir_in(std::env::var_os("XDG_RUNTIME_DIR").unwrap()).unwrap();
    let mut f = Fixture::new();
    let mut settings = f.settings.load().unwrap();
    settings.sync_root = target.path().join("mirror");
    f.settings.save(&settings).unwrap();
    f.root = settings.account_dir(&f.owner).join("My Drive/Docs");
    let dev = target.path().metadata().unwrap().dev();
    assert_ne!(dev, f.tmp.path().metadata().unwrap().dev());
    let state = f.state();
    let ledger = ports::capacity_directory()
        .unwrap()
        .join(format!("{dev}.json"));
    let claim = |remaining: u64| {
        let stat = rustix::fs::statvfs(target.path()).unwrap();
        let claimed = (stat.f_bavail * stat.f_frsize)
            .checked_sub(remaining)
            .unwrap();
        fs::write(&ledger, format!(r#"{{"1":{claimed}}}"#)).unwrap();
    };
    claim((2 << 30) - (1 << 20));
    assert!(
        state
            .destination_capacity(&target.path().join("reviewed"), 1)
            .is_err()
    );
    assert!(ledger.with_extension("critical").exists());
    drop(state);
    claim((2 << 30) + (512 << 20));
    let before = f.drive.download_calls.load(Ordering::SeqCst);
    let refused = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await;
    assert_eq!(f.drive.download_calls.load(Ordering::SeqCst), before);
    assert!(refused.is_err() || !refused.unwrap().failures.is_empty());
    assert!(f.drive.requests().is_empty());
    assert!(!f.root.join("résumé.txt").exists());
    assert!(!f.root.join("Sub/inner").exists());
    assert!(ledger.with_extension("critical").exists());
    fs::write(&ledger, b"{}").unwrap();
    let result = f.pass().await;
    assert_eq!(result.downloaded, 2);
    assert_eq!(f.drive.download_calls.load(Ordering::SeqCst), before + 2);
    assert_eq!(fs::read(f.root.join("résumé.txt")).unwrap(), b"first");
    assert_eq!(fs::read(f.root.join("Sub/inner")).unwrap(), b"nested");
    assert!(f.drive.requests().is_empty());
    assert!(!ledger.with_extension("critical").exists());
    fs::write(private.join("checked"), b"ok").unwrap();
}
#[tokio::test]
async fn reviewed_files_survive_restart_and_only_current_decisions_activate() {
    private_volume!();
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
            let evidence = mirror_activity(&root);
            let reads: Vec<_> = evidence
                .iter()
                .filter_map(|row| row.get("Transfer"))
                .filter(|t| t["displaced"] == true && t["item"] == "sample")
                .collect();
            assert_eq!(reads.len(), 1);
            assert!(reads[0]["outcome"]["Verified"].is_string());
            assert!(reads[0]["review"].is_string());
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    private_volume!();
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
    let schedule = state.clone();
    let owner = f.owner.id.clone();
    *f.drive.on_throttled_get.lock().unwrap() = Some(Box::new(move || {
        ports::Journal::throttle(&schedule, &owner, 120, true).unwrap();
    }));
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
        assert_eq!(status.operation.attempts, 1);
        assert!(
            ports::Journal::check_request(&state, &f.owner.id)
                .unwrap_err()
                .deferred_request()
        );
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
            route: Vec::new(),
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
    private_volume!();
    recovery_gap(Gap::Matching, false, false).await
}
#[tokio::test]
async fn r3_background_cursor_restores_existing_root() {
    private_volume!();
    for missing in [true, false] {
        for automatic in [false, true] {
            recovery_gap(Gap::Cursor, missing, automatic).await
        }
    }
}
#[tokio::test]
async fn r4_queued_is_not_a_poll() {
    private_volume!();
    for gap in [Gap::Queued, Gap::Claimed, Gap::Stale] {
        recovery_gap(gap, false, false).await
    }
}
#[tokio::test]
async fn r5_returned_copy_expires_prior_review() {
    private_volume!();
    for missing in [true, false] {
        recovery_gap(Gap::Returned, missing, false).await
    }
}
#[tokio::test]
async fn r8_incomplete_root_blocks_until_rechecked() {
    private_volume!();
    recovery_gap(Gap::Offline, true, false).await
}

#[path = "file_operations/queued_edit.rs"]
mod queued_edit;

#[tokio::test]
async fn up04_bound_receipt_survives_restart_and_idle() {
    private_volume!();
    use std::sync::atomic::Ordering;
    let f = Fixture::new();
    f.pass().await;
    fs::write(f.root.join("pending.txt"), "once").unwrap();
    f.drive.lose_response.store(true, Ordering::Relaxed);
    let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    assert_eq!(r.failures.len(), 1);
    let status = f.state().uploads().unwrap().remove(0);
    let planned = status.operation.planned.unwrap();
    assert_eq!((status.writes, status.probes), (1, 0));
    assert_eq!(f.drive.raw(planned.as_str()), b"once");
    assert!(
        !f.state()
            .items(&f.owner.id)
            .unwrap()
            .iter()
            .any(|i| i.id == planned)
    );
    f.advance_upload_deadline();
    f.pass().await;
    assert!(f.state().uploads().unwrap().is_empty());
    assert_eq!(
        f.state()
            .items(&f.owner.id)
            .unwrap()
            .iter()
            .filter(|i| i.id == planned)
            .count(),
        1
    );
    f.idle().await;
    assert_eq!(*f.drive.id_batches.lock().unwrap(), [1]);
    assert_eq!(f.drive.requests().len(), 1);
}

#[tokio::test]
async fn q01_ready_mirror_batch_binds_five_unique_ids() {
    private_volume!();
    let f = Fixture::new();
    f.pass().await;
    for n in 0..5 {
        fs::write(f.root.join(format!("batch{n}.txt")), "same").unwrap();
    }
    assert_eq!(f.pass().await.uploaded, 5);
    f.idle().await;
    assert_eq!(*f.drive.id_batches.lock().unwrap(), [5]);
    assert_eq!(f.drive.requests().len(), 5);
    let db = rusqlite::Connection::open(f.tmp.path().join("profile/state.sqlite3")).unwrap();
    let total:i64=db.query_row("SELECT count(distinct item_id) FROM operations WHERE intent='create' AND revision LIKE 'drive-create/1/%' AND result_id=item_id AND phase='confirmed'",[],|r|r.get(0)).unwrap();
    assert_eq!(total, 5);
}

#[tokio::test]
async fn up09_restore_bound_create_requires_fresh_approval_and_never_resends() {
    private_volume!();
    for folder in [false, true] {
        restore_bound_create(folder, false, "recovered").await;
    }
}

#[tokio::test]
async fn rp03_approved_create_releases_pre_recovery_pin_after_verified_successor() {
    private_volume!();
    restore_bound_create(false, true, "recovered").await;
}

#[tokio::test]
async fn up09_recovery_uses_the_folder_policy_for_a_file_only_suffix() {
    private_volume!();
    restore_bound_create(true, false, "data.tmp").await;
    let f = Fixture::new();
    f.pass().await;
    fs::write(f.root.join("data.tmp"), "private").unwrap();
    f.idle().await;
    assert!(f.drive.id_batches.lock().unwrap().is_empty());
    assert!(f.drive.requests().is_empty());
    assert_eq!(fs::read(f.root.join("data.tmp")).unwrap(), b"private");
}

#[tokio::test]
async fn up09_recovery_requires_current_parent_access_for_bound_files_and_folders() {
    private_volume!();
    for folder in [true, false] {
        restore_with_parent_check(folder, false, "pending", true).await;
    }
}
async fn restore_bound_create(folder: bool, selected: bool, name: &str) {
    restore_with_parent_check(folder, selected, name, false).await
}
async fn restore_with_parent_check(folder: bool, selected: bool, name: &str, denied: bool) {
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    let f = Fixture::new();
    if denied {
        f.drive
            .recovery_version
            .store(1, std::sync::atomic::Ordering::Relaxed);
    }
    f.pass().await;
    f.state().create_backup().unwrap();
    if folder {
        fs::create_dir(f.root.join(name)).unwrap();
    } else {
        fs::write(f.root.join("recovered.txt"), "once").unwrap();
    }
    f.drive
        .lose_response
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let response = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    assert_eq!(response.failures.len(), 1);
    let planned = f
        .state()
        .uploads()
        .unwrap()
        .remove(0)
        .operation
        .planned
        .unwrap();
    let root = f.tmp.path().join("profile");
    if selected {
        let old = recovery::health(&root)
            .unwrap()
            .backups
            .into_iter()
            .find(|x| x.class == "manual")
            .unwrap();
        recovery::choose(&root, &old.id).unwrap();
    } else {
        fs::remove_file(root.join("state.sqlite3")).unwrap();
    }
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
    if denied {
        denied_parent_blocks_confirmation(&f, &root, capture).await;
    }
    let mut review = recovery::compare(&root, capture().await.unwrap()).unwrap();
    assert_eq!(review.recovered_creates(), 1);
    assert_eq!(review.details().1, 0);
    assert!(!review.ready());
    review.acknowledge();
    assert!(review.ready());
    review.approve(&root, capture().await.unwrap()).unwrap();
    assert!(f.state().uploads().unwrap().is_empty());
    assert_eq!(
        f.state()
            .items(&f.owner.id)
            .unwrap()
            .iter()
            .filter(|m| m.id == planned)
            .count(),
        1
    );
    f.idle().await;
    assert_eq!(f.drive.requests().len(), 1);
    assert_eq!(*f.drive.id_batches.lock().unwrap(), [1]);

    if selected {
        let dir = root.join("backups/pre-recovery");
        let incident = fs::read_dir(root.join("recovery"))
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| p.join("approved.json").is_file())
            .unwrap();
        let pin = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
            .unwrap();
        let bytes = fs::read(pin.with_extension("sqlite3")).unwrap();
        let s = f.state();
        s.maintain().unwrap();
        assert!(pin.exists());
        let marker = root.join("installation.json");
        let mut record: serde_json::Value =
            serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
        record["journal"]["policy"]["captured"] = 1.into();
        fs::write(&marker, serde_json::to_vec(&record).unwrap()).unwrap();
        s.maintain().unwrap();
        assert!(!pin.exists());
        let saved = incident.join("pre-recovery.sqlite3");
        assert_eq!(fs::read(&saved).unwrap(), bytes);
        let incident_usage = || {
            recovery::health(&root)
                .unwrap()
                .protection
                .unwrap()
                .incidents
        };
        let stored = incident_usage();
        assert!(
            stored >= bytes.len() as u64 + saved.with_extension("json").metadata().unwrap().len()
        );
        // Recreate the state at a process stop between the two renames.
        fs::rename(&saved, pin.with_extension("sqlite3")).unwrap();
        s.maintain().unwrap();
        assert_eq!(fs::read(&saved).unwrap(), bytes);
        assert_eq!(incident_usage(), stored);
        assert!(fs::read_dir(&dir).unwrap().next().is_none());
        assert_eq!(f.drive.requests().len(), 1);
    }
}

#[tokio::test]
async fn up14_folder_confirmation_checks_the_original_directory_before_children() {
    private_volume!();
    use std::sync::atomic::Ordering;
    for (replace, moved) in [(false, false), (true, false), (true, true)] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.root.join("Pending");
        fs::create_dir(&path).unwrap();
        f.drive.lose_response.store(true, Ordering::Relaxed);
        let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert_eq!(r.failures.len(), 1);
        let status = f.state().uploads().unwrap().remove(0);
        let planned = status.operation.planned.unwrap();
        assert_eq!((status.writes, status.probes), (1, 0));
        if replace {
            let old = if moved {
                f.root.join("Renamed")
            } else {
                f.tmp.path().join("old")
            };
            fs::rename(&path, &old).unwrap();
            fs::write(old.join("new-child"), b"pending").unwrap();
            fs::create_dir(&path).unwrap();
        }
        fs::write(path.join("child.bin"), "one").unwrap();
        f.advance_upload_deadline();
        f.pass().await;
        let mapped = f
            .state()
            .items(&f.owner.id)
            .unwrap()
            .iter()
            .any(|s| s.id == planned);
        assert_eq!(mapped, !replace);
        if replace {
            assert_eq!(f.drive.requests().len(), 1);
            assert_eq!(f.state().uploads().unwrap()[0].probes, 1);
        } else {
            f.pass().await;
            f.idle().await;
            assert_eq!(f.drive.requests().len(), 2);
            assert!(f.state().uploads().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn up18_stream_reopen_verifies_only_the_bound_revision_and_never_issues_a_second_create() {
    private_volume!();
    use ports::DriveIndex;
    use ports::{StagedFile, StagedTarget, StagingArea};
    use revolution_drive_application::streaming::{
        IndexedDrive, StreamConfig, StreamState, StreamingDrive,
    };
    use std::sync::Arc;
    use std::{sync::atomic::Ordering, time::SystemTime};
    for (changed, stale) in [(false, false), (true, false), (false, true)] {
        let f = Fixture::new();
        let tokens = f.tokens();
        let cache = fakes::InMemoryBlocks::default();
        let staged = fakes::InMemoryStaging::default();
        let parent = DriveItemId::new("docs");
        staged
            .create(&StagedFile {
                pending: true,
                editing: false,
                expected_parent: Some(parent.clone()),
                key: "pending".into(),
                name: "text.bin".into(),
                target: StagedTarget::New { parent },
                modified: SystemTime::now(),
            })
            .unwrap();
        staged.write_at("pending", 0, b"first").unwrap();
        let profile = f.tmp.path().join("profile");
        let (state, index) =
            revolution_drive_adapter_sqlite::Profile::initialize(&profile).unwrap();
        let index = Arc::new(index);
        if stale {
            let token = tokens.access_token(&f.owner).await.unwrap();
            let roots = f.drive.drives(&token).await.unwrap();
            let entries = f.drive.items_in(&token, &roots[0]).await.unwrap();
            let owner = f.owner.id.clone();
            index
                .rebuild(&owner, &roots, &entries, "before", SystemTime::now())
                .unwrap();
            let next = index.clone();
            *f.drive.before_recovery.lock().unwrap() = Some(Box::new(move || {
                next.rebuild(&owner, &roots, &entries, "changed", SystemTime::now())
                    .unwrap();
            }));
        }
        f.drive.lose_response.store(true, Ordering::Relaxed);
        let log = f.drive.mutation_log();
        let lists = f.drive.root_lists.clone();
        let gets = f.drive.root_gets.clone();
        let drive = IndexedDrive::new(
            f.drive,
            index,
            f.owner.id.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        let attempts = || state.uploads().unwrap();
        let mut previous = None;
        for pass in 0..3 {
            let mount = StreamState::new(StreamConfig {
                new_file_quiet: std::time::Duration::ZERO,
                ..Default::default()
            });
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
            client.recover().unwrap();
            let before = lists.load(Ordering::Relaxed);
            let targeted = gets.load(Ordering::Relaxed);
            let results = client.upload_pending().await;
            if pass != 0 {
                assert_eq!(lists.load(Ordering::Relaxed), before);
                if pass == 1 && !changed && !stale {
                    assert!(gets.load(Ordering::Relaxed) > targeted);
                }
            }
            assert_eq!(log().len(), 1);
            if pass == 0 {
                assert!(results[0].1.is_err());
                let status = attempts().remove(0);
                assert_eq!((status.writes, status.probes), (1, 0));
                let id = status.operation.planned.unwrap();
                assert_eq!(
                    drive
                        .item(&tokens.access_token(&f.owner).await.unwrap(), &id)
                        .await
                        .unwrap()
                        .name,
                    "text.bin"
                );
                previous = Some(id);
                assert_eq!(staged.read_at("pending", 0, 5).unwrap(), b"first");
                if changed {
                    staged.write_at("pending", 0, b"later").unwrap();
                }
                let db = rusqlite::Connection::open(profile.join("state.sqlite3")).unwrap();
                assert_eq!(db.execute("UPDATE operations SET retry_at=0 WHERE intent='stream-create' AND phase='uncertain'",[]).unwrap(),1);
            } else if stale {
                let status = attempts().remove(0);
                assert_eq!(status.operation.planned, previous);
                assert_eq!((status.writes, status.probes), (1, 1));
                assert_eq!(staged.read_at("pending", 0, 5).unwrap(), b"first");
            } else if changed {
                let status = attempts().remove(0);
                assert_eq!(status.operation.planned, previous);
                assert_eq!((status.writes, status.probes), (1, 0));
                assert_eq!(staged.read_at("pending", 0, 5).unwrap(), b"later");
            } else {
                assert!(attempts().is_empty());
                if pass == 2 {
                    assert!(results.is_empty())
                } else {
                    assert!(results[0].1.is_ok())
                }
            }
        }
    }
}

#[tokio::test]
async fn up07_identical_file_under_another_id_never_confirms_or_replaces_a_missing_assignment() {
    private_volume!();
    use std::sync::atomic::Ordering;
    let f = Fixture::new();
    f.pass().await;
    fs::write(f.root.join("pending.txt"), "once").unwrap();
    f.drive.lose_response.store(true, Ordering::Relaxed);
    let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    assert_eq!(r.failures.len(), 1);
    let id = f.state().uploads().unwrap()[0]
        .operation
        .planned
        .clone()
        .unwrap();
    let mut f = f;
    f.drive = f.drive.with_content("docs", "twin", "pending.txt", "once");
    assert_eq!(f.drive.raw(id.as_str()), f.drive.raw("twin"));
    f.drive.rename(id.as_str(), "renamed.txt");
    f.advance_upload_deadline();
    f.pass().await;
    f.pass().await;
    assert_eq!(f.drive.requests().len(), 1);
    let status = f.state().uploads().unwrap().remove(0);
    assert_eq!((status.writes, status.probes), (1, 1));
    assert_eq!(status.operation.planned, Some(id.clone()));
    assert_eq!(status.operation.phase, "uncertain");
    assert!(
        f.state()
            .items(&f.owner.id)
            .unwrap()
            .iter()
            .all(|i| i.id != id && i.id.as_str() != "twin")
    );
    assert_eq!(fs::read(f.root.join("pending.txt")).unwrap(), b"once");
    assert_eq!(*f.drive.id_batches.lock().unwrap(), [1]);
}

#[tokio::test]
async fn up17_restore_accepts_only_the_attempted_provider_revision() {
    private_volume!();
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    for competing in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        f.state().create_backup().unwrap();
        fs::write(f.mapped("sample"), "accepted").unwrap();
        f.drive
            .lose_response
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert_eq!(r.failures.len(), 1);
        assert!(f.state().uploads().unwrap()[0].operation.patch.is_some());
        assert_eq!(f.drive.raw("sample"), b"accepted");
        if competing {
            f.drive.set_content("sample", "accepted");
        }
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
        if !competing {
            let other = f.drive.reconnect();
            *f.drive.after_patch_proof.lock().unwrap() = Some(Box::new(move || {
                other.set_capabilities(
                    "docs",
                    revolution_drive_domain::Capabilities {
                        edit: false,
                        ..Default::default()
                    },
                );
            }));
            let mut denied = recovery::compare(&root, capture().await.unwrap()).unwrap();
            assert!(f.drive.after_patch_proof.lock().unwrap().is_none());
            assert_eq!(denied.recovered_creates(), 0);
            denied.acknowledge();
            assert!(!denied.ready());
            assert!(denied.approve(&root, capture().await.unwrap()).is_err());
            f.drive.set_capabilities("docs", Default::default());
        }
        let mut review = recovery::compare(&root, capture().await.unwrap()).unwrap();
        assert!(!review.ready());
        assert_eq!(review.recovered_creates(), usize::from(!competing));
        review.acknowledge();
        assert_ne!(review.ready(), competing);
        if !competing {
            review.approve(&root, capture().await.unwrap()).unwrap();
            assert!(f.state().uploads().unwrap().is_empty());
            f.idle().await;
        }
        assert_eq!(f.drive.requests().len(), 1);
        assert!(f.drive.id_batches.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn up17_competing_edit_or_rename_back_cannot_recover_the_patch() {
    private_volume!();
    for rename in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.mapped("sample");
        let before = f.evidence("sample");
        fs::write(&path, "accepted").unwrap();
        f.drive
            .lose_response
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert_eq!(r.failures.len(), 1);
        assert_eq!(f.drive.raw("sample"), b"accepted");
        if rename {
            f.drive.rename("sample", "other");
            f.drive.rename("sample", "résumé.txt");
        } else {
            f.drive.set_content("sample", "accepted");
        }
        for _ in 0..3 {
            f.advance_upload_deadline();
            assert!(!f.pass().await.conflicts.is_empty());
            assert_eq!(f.evidence("sample"), before);
            assert_eq!(fs::read(&path).unwrap(), b"accepted");
            assert_eq!(f.drive.requests().len(), 1);
        }
        let status = f.state().uploads().unwrap().remove(0);
        assert_eq!((status.writes, status.probes), (1, 3));
        assert!(status.terminal);
        assert_eq!(status.operation.phase, "uncertain");
    }
}

#[tokio::test]
async fn up18_durable_confirmation_before_stage_cleanup_is_read_only_on_restart() {
    private_volume!();
    use ports::{StagedFile, StagedTarget, StagingArea};
    use revolution_drive_application::streaming::{
        IndexedDrive, StreamConfig, StreamState, StreamingDrive,
    };
    use std::time::SystemTime;
    for changed in [false, true] {
        let f = Fixture::new();
        let tokens = f.tokens();
        let cache = fakes::InMemoryBlocks::default();
        let staged = fakes::InMemoryStaging::default();
        let parent = DriveItemId::new("docs");
        staged
            .create(&StagedFile {
                pending: true,
                editing: false,
                expected_parent: Some(parent.clone()),
                key: "pending".into(),
                name: "text.bin".into(),
                target: StagedTarget::New { parent },
                modified: SystemTime::now(),
            })
            .unwrap();
        staged.write_at("pending", 0, b"first").unwrap();
        let profile = f.tmp.path().join("profile");
        let (state, index) =
            revolution_drive_adapter_sqlite::Profile::initialize(&profile).unwrap();
        let image = staged.list().unwrap().remove(0);
        let log = f.drive.mutation_log();
        let drive = IndexedDrive::new(
            f.drive,
            index,
            f.owner.id.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        let attempts = || state.uploads().unwrap();
        for pass in 0..3 {
            let mount = StreamState::new(StreamConfig {
                new_file_quiet: std::time::Duration::ZERO,
                ..Default::default()
            });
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
            client.recover().unwrap();
            let results = client.upload_pending().await;
            assert_eq!(log().len(), 1);
            assert!(attempts().is_empty());
            if pass == 0 {
                assert!(results[0].1.is_ok());
                assert!(staged.list().unwrap().is_empty());
                // Crash image with the data store still at its pre-cleanup state.
                staged.create(&image).unwrap();
                staged
                    .write_at("pending", 0, if changed { b"other" } else { b"first" })
                    .unwrap();
            } else if changed {
                assert!(results[0].1.is_err());
                assert_eq!(staged.read_at("pending", 0, 5).unwrap(), b"other");
            } else {
                if pass == 1 {
                    assert!(results[0].1.is_ok());
                } else {
                    assert!(results.is_empty());
                }
                assert!(staged.list().unwrap().is_empty());
            }
        }
    }
}

#[tokio::test]
async fn up15_separate_docx_keeps_the_native_shortcut_and_bound_id_after_loss() {
    private_volume!();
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
    let bytes = fs::read(&original).unwrap();
    assert!(f.drive.id_batches.lock().unwrap().is_empty());
    let path = f.root.join("Report.docx");
    fs::write(&path, b"separate binary").unwrap();
    f.drive
        .lose_response
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    assert_eq!(r.failures.len(), 1);
    let op = f.state().uploads().unwrap().remove(0);
    let id = op.operation.planned.unwrap();
    assert_ne!(id.as_str(), "native");
    assert_eq!(op.operation.phase, "uncertain");
    assert_eq!(f.drive.raw(id.as_str()), b"separate binary");
    f.advance_upload_deadline();
    f.pass().await;
    f.idle().await;
    f.check(id.as_str(), "Report.docx", b"separate binary");
    fs::write(&path, b"edited binary").unwrap();
    assert_eq!(f.pass().await.uploaded, 1);
    f.idle().await;
    f.check(id.as_str(), "Report.docx", b"edited binary");
    assert_eq!(f.mapped("native"), original);
    assert_eq!(fs::read(original).unwrap(), bytes);
    assert_eq!(*f.drive.id_batches.lock().unwrap(), [1]);
    assert_eq!(
        f.drive.requests(),
        [
            ("A".into(), "create", "docs".into()),
            ("A".into(), "update", id.to_string())
        ]
    );
}

#[tokio::test]
async fn up14_folder_rechecks_source_before_post_and_keeps_a_throttled_receipt_uncertain() {
    private_volume!();
    for late in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.root.join("paused-folder");
        fs::create_dir(&path).unwrap();
        if late {
            f.drive
                .throttle_folder_receipt
                .store(true, std::sync::atomic::Ordering::Relaxed);
        } else {
            let original = path.clone();
            *f.drive.before_session.lock().unwrap() = Some(Box::new(move || {
                fs::rename(&original, original.with_file_name("replaced")).unwrap();
                fs::create_dir(original).unwrap();
            }));
        }
        let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert_eq!(r.failures.len(), 1);
        assert!(r.file_failures.is_empty());
        let status = f.state().uploads().unwrap().remove(0);
        let id = status.operation.planned.unwrap();
        assert_eq!(status.writes, u32::from(late));
        assert_eq!(
            status.operation.phase,
            if late { "uncertain" } else { "retry" }
        );
        assert_eq!(f.drive.requests().len(), usize::from(late));
        if late {
            assert!(status.deadline >= status.last_at + 120);
            assert_eq!(f.drive.find("docs", "paused-folder").unwrap().id, id);
            f.advance_upload_deadline();
            f.pass().await;
            f.idle().await;
            assert_eq!(f.mapped(id.as_str()), path);
            assert!(f.state().uploads().unwrap().is_empty());
            assert_eq!(f.drive.requests().len(), 1);
        } else {
            assert!(f.drive.find("docs", "paused-folder").is_none());
        }
        assert_eq!(*f.drive.id_batches.lock().unwrap(), [1]);
    }
}

#[tokio::test]
async fn up14_stream_retry_reuses_a_preflight_assignment_without_disturbing_a_live_claim() {
    private_volume!();
    use ports::Journal;
    use revolution_drive_application::streaming::{
        IndexedDrive, StreamConfig, StreamState, StreamingDrive,
    };
    for lost in [false, true] {
        let f = Fixture::new();
        let tokens = f.tokens();
        let cache = fakes::InMemoryBlocks::default();
        let staged = fakes::InMemoryStaging::default();
        let parent = DriveItemId::new("docs");
        let profile = f.tmp.path().join("profile");
        let (state, index) =
            revolution_drive_adapter_sqlite::Profile::initialize(&profile).unwrap();
        let log = f.drive.mutation_log();
        let drive = IndexedDrive::new(
            f.drive,
            index,
            f.owner.id.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        let mount = StreamState::new(StreamConfig::default());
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
        let token = tokens.access_token(&f.owner).await.unwrap();
        assert!(
            drive
                .create_reserved_folder(&token, &parent, "pending", None, &|| Err(
                    ports::PortError::isolation()
                ))
                .await
                .is_err()
        );
        let status = state.uploads().unwrap().remove(0);
        let id = status.operation.planned.clone().unwrap();
        assert_eq!(status.operation.phase, "retry");
        assert_eq!(status.writes, 0);
        assert!(log().is_empty());
        let db = rusqlite::Connection::open(profile.join("state.sqlite3")).unwrap();
        db.execute("UPDATE operations SET retry_at=0 WHERE phase='retry'", [])
            .unwrap();
        if lost {
            let claim = state.folder_lease(&f.owner.id).unwrap();
            state.dispatch(&status.operation).unwrap();
            client.upload_pending().await;
            assert_eq!(state.uploads().unwrap()[0].operation.phase, "sending");
            drop(claim);
            client.upload_pending().await;
            assert_eq!(state.uploads().unwrap()[0].operation.phase, "uncertain");
            assert!(log().is_empty());
        } else {
            let result = client.upload_pending().await;
            assert!(result.iter().all(|(_, v)| v.is_ok()), "{result:?}");
            assert_eq!(drive.item(&token, &id).await.unwrap().name, "pending");
            assert!(state.uploads().unwrap().is_empty());
            client.upload_pending().await;
            assert_eq!(log().len(), 1);
        }
    }
}

#[tokio::test]
async fn up18_older_database_confirms_only_an_intact_account_stage_after_approval() {
    private_volume!();
    use ports::{StagedFile, StagedTarget, StagingArea};
    use revolution_drive_adapter_localfs::DiskStaging;
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    use revolution_drive_application::streaming::{
        IndexedDrive, StreamConfig, StreamState, StreamingDrive,
    };
    for (changed, confirmed) in [(false, false), (true, false), (false, true), (true, true)] {
        let f = Fixture::new();
        let mut settings = f.settings.load().unwrap();
        settings.set_mode(&f.owner.id, revolution_drive_domain::SyncMode::Stream);
        settings.selections.clear();
        settings
            .offline
            .entry(f.owner.id.clone())
            .or_default()
            .insert(DriveItemId::new("sample"));
        f.settings.save(&settings).unwrap();
        let root = f.tmp.path().join("profile");
        let (state, index) = Profile::initialize(&root).unwrap();
        state.create_backup().unwrap();
        let staged = DiskStaging::open(&root.join("staging"), &f.owner.id).unwrap();
        let parent = DriveItemId::new("docs");
        staged
            .create(&StagedFile {
                pending: true,
                editing: false,
                expected_parent: None,
                key: "pending".into(),
                name: "text.bin".into(),
                target: StagedTarget::New { parent },
                modified: std::time::SystemTime::now(),
            })
            .unwrap();
        staged.write_at("pending", 0, b"first").unwrap();
        let image = staged.list().unwrap().remove(0);
        let tokens = f.tokens();
        use ports::{BlockCache, BlockKey};
        use revolution_drive_adapter_cache::DiskBlockCache;
        let cache_root = f.tmp.path().join("offline");
        let pin = BlockKey {
            account: f.owner.id.clone(),
            file: DriveItemId::new("sample"),
            version: "v1".into(),
            index: 0,
        };
        let cache = DiskBlockCache::open(&cache_root, 8).unwrap();
        cache.put(&pin, b"first").unwrap();
        cache.pin(&[(pin.account.clone(), pin.file.clone(), pin.version.clone())]);
        let grant = f.drive.reconnect();
        grant
            .lose_response
            .store(!confirmed, std::sync::atomic::Ordering::Relaxed);
        let accounts = || fakes::InMemoryAccounts::with([f.owner.clone()]);
        let mount = || {
            StreamState::new(StreamConfig {
                new_file_quiet: std::time::Duration::ZERO,
                ..Default::default()
            })
        };
        {
            let drive = IndexedDrive::new(grant, index, f.owner.id.clone(), accounts());
            let stream = mount();
            let client = StreamingDrive::new(
                &tokens,
                &drive,
                &cache,
                &f.settings,
                &staged,
                &stream,
                &f.owner,
                "copy".into(),
            );
            client.recover().unwrap();
            assert_eq!(client.upload_pending().await[0].1.is_ok(), confirmed);
        }
        let id = if confirmed {
            assert!(state.uploads().unwrap().is_empty());
            staged.create(&image).unwrap();
            staged.write_at("pending", 0, b"first").unwrap();
            ports::Journal::completed_stage(&state, &f.owner.id, "pending")
                .unwrap()
                .unwrap()
                .planned
                .unwrap()
        } else {
            let status = state.uploads().unwrap().remove(0);
            let id = status.operation.planned.unwrap();
            assert_eq!(f.drive.raw(id.as_str()), b"first");
            assert_eq!((status.writes, status.probes), (1, 0));
            id
        };
        drop(state);
        fs::remove_file(root.join("state.sqlite3")).unwrap();
        assert!(Profile::open(&root).is_err());
        f.drive
            .recovery_version
            .store(7, std::sync::atomic::Ordering::Relaxed);
        let accounts = accounts();
        let gather = || {
            recovery::inventory(
                &root,
                &accounts,
                &f.settings,
                &tokens,
                &f.drive,
                &Filesystem,
            )
        };
        if !changed && !confirmed {
            denied_parent_blocks_confirmation(&f, &root, gather).await;
        }
        let mut review = recovery::compare(&root, gather().await.unwrap()).unwrap();
        assert_eq!(review.recovered_creates(), usize::from(!confirmed));
        assert!(!review.ready());
        review.acknowledge();
        assert!(review.ready());
        let input = gather().await.unwrap();
        if changed {
            staged.write_at("pending", 0, b"later").unwrap();
        }
        let result = review.approve(&root, input);
        if changed {
            assert!(result.is_err());
            let mut r = recovery::compare(&root, gather().await.unwrap()).unwrap();
            r.acknowledge();
            assert!(!r.ready());
            assert_eq!(staged.read_at("pending", 0, 5).unwrap(), b"later");
        } else {
            result.unwrap();
            assert_eq!(staged.read_at("pending", 0, 5).unwrap(), b"first");
            let (state, index) = Profile::open(&root).unwrap();
            assert!(state.uploads().unwrap().is_empty());
            let drive = IndexedDrive::new(
                f.drive.reconnect(),
                index,
                f.owner.id.clone(),
                fakes::InMemoryAccounts::with([f.owner.clone()]),
            );
            let stream = mount();
            let client = StreamingDrive::new(
                &tokens,
                &drive,
                &cache,
                &f.settings,
                &staged,
                &stream,
                &f.owner,
                "copy".into(),
            );
            client.recover().unwrap();
            assert!(client.upload_pending().await[0].1.is_ok());
            assert!(client.upload_pending().await.is_empty());
            assert!(staged.list().unwrap().is_empty());
        }
        assert_eq!(f.drive.requests().len(), 1);
        assert_eq!(f.drive.raw(id.as_str()), b"first");
        assert_eq!(f.settings.load().unwrap().offline, settings.offline);
        drop(cache);
        let reopened = DiskBlockCache::open(&cache_root, 8).unwrap();
        reopened.set_limit(0);
        reopened
            .put(
                &BlockKey {
                    file: DriveItemId::new("other"),
                    ..pin.clone()
                },
                b"pressure",
            )
            .unwrap();
        assert_eq!(reopened.get(&pin).unwrap().unwrap(), b"first");
    }
}

#[tokio::test]
async fn up05_same_id_retry_needs_proof_after_conflict() {
    private_volume!();
    use std::sync::atomic::Ordering;
    async fn attempt(f: &Fixture) -> SyncReport {
        SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap()
    }
    for case in ["matching", "different", "unreadable"] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.root.join("pending.txt");
        fs::write(&path, "once").unwrap();
        f.drive.fail_uploads.store(true, Ordering::Relaxed);
        assert_eq!(attempt(&f).await.failures.len(), 1);
        let status = f.state().uploads().unwrap().remove(0);
        let id = status.operation.planned.unwrap();
        assert_eq!(status.operation.phase, "retry");
        f.drive.fail_uploads.store(false, Ordering::Relaxed);
        f.drive.race_conflict.store(true, Ordering::Relaxed);
        f.advance_upload_deadline();
        assert_eq!(attempt(&f).await.failures.len(), 1);
        let status = f.state().uploads().unwrap().remove(0);
        assert_eq!(status.operation.phase, "uncertain");
        assert_eq!((status.writes, status.probes), (2, 0));
        assert_eq!(f.drive.raw(id.as_str()), b"once");
        match case {
            "different" => f.drive.rename(id.as_str(), "unexpected.txt"),
            "unreadable" => f.drive.remove(id.as_str()),
            _ => {}
        }
        f.advance_upload_deadline();
        attempt(&f).await;
        if case == "matching" {
            assert!(f.state().uploads().unwrap().is_empty());
            f.idle().await;
        } else {
            let held = f.state().uploads().unwrap().remove(0);
            assert_eq!(held.operation.planned.as_ref(), Some(&id));
            assert_eq!(held.operation.phase, "uncertain");
            assert_eq!((held.writes, held.probes), (2, 1));
            attempt(&f).await;
        }
        assert_eq!(
            f.state()
                .items(&f.owner.id)
                .unwrap()
                .iter()
                .filter(|i| i.id == id)
                .count(),
            usize::from(case == "matching")
        );
        assert_eq!(*f.drive.create_ids.lock().unwrap(), [id.clone(), id]);
        assert_eq!(*f.drive.id_batches.lock().unwrap(), [1]);
        assert_eq!(f.drive.requests().len(), 2);
        assert_eq!(f.drive.uploads.load(Ordering::Relaxed), 1);
        assert_eq!(fs::read(path).unwrap(), b"once");
    }
}

#[tokio::test]
async fn up14_stream_older_folder_receipt_and_failed_feed_publication_never_duplicate() {
    private_volume!();
    use ports::DriveIndex;
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    use revolution_drive_application::streaming::IndexedDrive;
    use std::{
        sync::{Arc, atomic::Ordering},
        time::SystemTime,
    };
    for scenario in ["lost", "stale-feed", "renamed"] {
        let f = Fixture::new();
        let mut settings = f.settings.load().unwrap();
        settings.set_mode(&f.owner.id, revolution_drive_domain::SyncMode::Stream);
        settings.selections.clear();
        f.settings.save(&settings).unwrap();
        let root = f.tmp.path().join("profile");
        let (state, index) = Profile::initialize(&root).unwrap();
        state.create_backup().unwrap();
        let index = Arc::new(index);
        let tokens = f.tokens();
        let token = tokens.access_token(&f.owner).await.unwrap();
        let account = f.owner.id.clone();
        let parent = DriveItemId::new("docs");
        let grant = f.drive.reconnect();
        let accounts = || fakes::InMemoryAccounts::with([f.owner.clone()]);
        if scenario == "stale-feed" {
            let roots = grant.drives(&token).await.unwrap();
            let entries = grant.items_in(&token, &roots[0]).await.unwrap();
            index
                .rebuild(&account, &roots, &entries, "before", SystemTime::now())
                .unwrap();
            let other = index.clone();
            let id = account.clone();
            *grant.before_session.lock().unwrap() = Some(Box::new(move || {
                other
                    .rebuild(&id, &roots, &entries, "after", SystemTime::now())
                    .unwrap()
            }));
        } else {
            grant.lose_response.store(true, Ordering::Relaxed);
        }
        let drive = IndexedDrive::new(grant, index, account.clone(), accounts());
        assert!(
            drive
                .create_folder(&token, &parent, "pending")
                .await
                .is_err(),
            "{scenario}"
        );
        let attempt = state.uploads().unwrap().remove(0);
        let id = attempt.operation.planned.unwrap();
        assert_eq!(attempt.operation.phase, "uncertain");
        assert_eq!(attempt.writes, 1);
        assert!(
            drive
                .create_folder(&token, &parent, "pending")
                .await
                .is_err()
        );
        assert_eq!(f.drive.requests().len(), 1);
        drop((drive, state));
        f.drive.recovery_version.store(7, Ordering::Relaxed);
        fs::remove_file(root.join("state.sqlite3")).unwrap();
        assert!(Profile::open(&root).is_err());
        let owners = accounts();
        let gather =
            || recovery::inventory(&root, &owners, &f.settings, &tokens, &f.drive, &Filesystem);
        if scenario == "lost" {
            denied_parent_blocks_confirmation(&f, &root, gather).await;
        }
        let mut review = recovery::compare(&root, gather().await.unwrap()).unwrap();
        assert_eq!(review.recovered_creates(), 1, "{scenario}");
        assert!(!review.ready());
        review.acknowledge();
        assert!(review.ready());
        if scenario == "renamed" {
            f.drive.rename(id.as_str(), "unexpected");
        }
        let result = review.approve(&root, gather().await.unwrap());
        if scenario == "renamed" {
            assert!(result.is_err());
            let mut changed = recovery::compare(&root, gather().await.unwrap()).unwrap();
            changed.acknowledge();
            assert!(!changed.ready());
        } else {
            result.unwrap();
            let (state, index) = Profile::open(&root).unwrap();
            assert!(state.uploads().unwrap().is_empty());
            let drive = IndexedDrive::new(f.drive.reconnect(), index, account, accounts());
            assert!(
                drive
                    .create_folder(&token, &parent, "pending")
                    .await
                    .is_err()
            );
            assert_eq!(drive.item(&token, &id).await.unwrap().name, "pending");
        }
        assert_eq!(f.drive.requests().len(), 1);
    }
}

#[tokio::test]
async fn up16_mirror_rejects_ids_observed_before_filtering_and_selection() {
    private_volume!();
    use ports::Journal;
    for kind in ["unselected", "skipped", "filtered"] {
        for folder in [true, false] {
            let mut f = Fixture::new();
            f.pass().await;
            match kind {
                "unselected" => f.drive.add_shared_drive("new-1", "Team"),
                "skipped" => {
                    f.drive = f.drive.with_item(
                        "docs",
                        "new-1",
                        "Shortcut",
                        revolution_drive_domain::ItemKind::Shortcut,
                    )
                }
                _ => {
                    f.drive = f
                        .drive
                        .with_content("docs", "new-1", "filtered.tmp", "ignored")
                }
            }
            let path = f.root.join("pending");
            if folder {
                fs::create_dir(&path).unwrap();
            } else {
                fs::write(&path, "unchanged").unwrap();
            }
            for _ in 0..2 {
                let state = f.state();
                let result =
                    SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
                        .execute(&f.owner, &SyncOptions::default(), &|_| {})
                        .await
                        .unwrap();
                assert_eq!(*f.drive.id_batches.lock().unwrap(), [1]);
                assert!(f.drive.requests().is_empty(), "{kind} folder={folder}");
                assert!(!result.failures.is_empty());
                let pending = state.pending(&f.owner.id).unwrap();
                assert_eq!(pending.len(), 1);
                assert_eq!(pending[0].attempts, 0);
                assert!(pending[0].planned.is_none());
                if folder {
                    assert!(path.is_dir());
                } else {
                    assert_eq!(fs::read(&path).unwrap(), b"unchanged");
                }
            }
        }
    }
}

#[tokio::test]
async fn up16_unusable_id_uses_one_shared_failure_budget_across_restarts() {
    private_volume!();
    let f = Fixture::new();
    f.pass().await;
    f.drive
        .repeat_reserved_id
        .store(true, std::sync::atomic::Ordering::Relaxed);
    for n in 0..5 {
        fs::write(f.root.join(format!("pending{n}")), "same").unwrap();
    }
    let mut permission_calls = None;
    for _ in 0..2 {
        let result = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert!(!result.failures.is_empty());
        assert_eq!(*f.drive.id_batches.lock().unwrap(), [5]);
        let calls = f
            .drive
            .child_permissions
            .load(std::sync::atomic::Ordering::Relaxed);
        assert!(calls > 0 && calls <= 3);
        assert_eq!(*permission_calls.get_or_insert(calls), calls);
        assert_eq!(f.state().uploads().unwrap().len(), 1);
        assert!(f.drive.requests().is_empty());
        assert!(
            f.state()
                .uploads()
                .unwrap()
                .iter()
                .all(|u| u.writes == 0 && u.operation.planned.is_none())
        );
    }
}

#[tokio::test]
async fn up12_folder_manual_retry_rejects_replacement_then_reuses_the_original_id() {
    private_volume!();
    use ports::AccountRepository;
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_composition::{LocalServices, problems::Request};
    use std::sync::atomic::Ordering;
    let f = Fixture::new();
    f.pass().await;
    let tokens = f.tokens();
    let dir = f.root.join("pending");
    fs::create_dir(&dir).unwrap();
    f.drive.refuse_folder.store(true, Ordering::Relaxed);
    let response = SyncAccount::new(&tokens, &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    assert_eq!(response.failures.len(), 1);
    let id = f.state().uploads().unwrap()[0]
        .operation
        .planned
        .clone()
        .unwrap();
    assert!(f.drive.requests().is_empty());
    f.advance_upload_deadline();
    f.drive.refuse_folder.store(false, Ordering::Relaxed);
    let accounts = revolution_drive_adapter_config::TomlAccountRepository::new(
        f.tmp.path().join("accounts.toml"),
    );
    accounts.save(&f.owner).unwrap();
    let (state, index) = Profile::open(&f.tmp.path().join("profile")).unwrap();
    let services = LocalServices {
        accounts,
        settings: f.settings,
        fs: Filesystem,
        state,
        index: std::sync::Arc::new(index),
    };
    let snapshot = services.problem_snapshot(Request::Inspect).unwrap();
    let issue = snapshot
        .view
        .issues
        .iter()
        .find(|i| i.upload.is_some())
        .unwrap();
    let held = f.tmp.path().join("held");
    fs::rename(&dir, &held).unwrap();
    fs::create_dir(&dir).unwrap();
    let lang = revolution_drive_i18n::Localizer::new("en-US");
    assert!(services.request_retry(&snapshot, issue, &lang).is_err());
    fs::remove_dir(&dir).unwrap();
    fs::rename(held, &dir).unwrap();
    services.request_retry(&snapshot, issue, &lang).unwrap();
    assert!(services.request_retry(&snapshot, issue, &lang).is_err());
    SyncAccount::new(
        &tokens,
        &f.drive,
        &Filesystem,
        &services.settings,
        &services.state,
    )
    .execute(&f.owner, &SyncOptions::default(), &|_| {})
    .await
    .unwrap();
    assert_eq!(
        f.drive
            .item(&tokens.access_token(&f.owner).await.unwrap(), &id)
            .await
            .unwrap()
            .name,
        "pending"
    );
    assert_eq!(f.drive.requests().len(), 1);
    assert_eq!(*f.drive.id_batches.lock().unwrap(), [1]);
}

#[tokio::test]
async fn q01_stream_batch_counts_only_available_writable_parents() {
    private_volume!();
    use ports::{StagedFile, StagedTarget, StagingArea};
    use revolution_drive_application::streaming::{
        IndexedDrive, StreamConfig, StreamState, StreamingDrive,
    };
    let f = Fixture::new();
    let tokens = f.tokens();
    let cache = fakes::InMemoryBlocks::default();
    let staged = fakes::InMemoryStaging::default();
    for (n, folder) in ["docs", "sub", "docs", "sub", "sub"].iter().enumerate() {
        let key = format!("pending{n}");
        staged
            .create(&StagedFile {
                pending: true,
                editing: false,
                expected_parent: None,
                key: key.clone(),
                name: format!("file{n}"),
                target: StagedTarget::New {
                    parent: DriveItemId::new(*folder),
                },
                modified: std::time::SystemTime::now(),
            })
            .unwrap();
        staged.write_at(&key, 0, b"file").unwrap();
    }
    f.drive.set_capabilities(
        "sub",
        revolution_drive_domain::Capabilities {
            edit: false,
            ..Default::default()
        },
    );
    let (_state, index) =
        revolution_drive_adapter_sqlite::Profile::initialize(&f.tmp.path().join("profile"))
            .unwrap();
    let grant = f.drive.reconnect();
    let batches = grant.id_batches.clone();
    let drive = IndexedDrive::new(
        grant,
        index,
        f.owner.id.clone(),
        fakes::InMemoryAccounts::with([f.owner.clone()]),
    );
    let mount = StreamState::new(StreamConfig {
        new_file_quiet: std::time::Duration::ZERO,
        ..Default::default()
    });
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
    client.recover().unwrap();
    client.upload_pending().await;
    assert_eq!(f.drive.requests().len(), 2);
    assert_eq!(staged.list().unwrap().len(), 3);
    assert_eq!(*batches.lock().unwrap(), [2]);
}

#[tokio::test]
async fn up02_stream_mkdir_reopens_unbound_and_bound_queues_under_the_same_lease() {
    private_volume!();
    use ports::{Intent, Journal};
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::{
        IndexedDrive, StreamConfig, StreamState, StreamingDrive,
    };
    for bound in [false, true] {
        let f = Fixture::new();
        let tokens = f.tokens();
        let parent = DriveItemId::new("docs");
        let profile = f.tmp.path().join("profile");
        let (state, index) = Profile::initialize(&profile).unwrap();
        let mut intent =
            Intent::provider(&f.owner.id, "stream-mkdir", None, Some(&parent), "pending");
        intent.drive = "root".into();
        let op = state.enqueue(intent).unwrap();
        let id = DriveItemId::new("reserved");
        if bound {
            state.bind(&op, &id).unwrap();
        }
        drop((state, index));
        let (state, index) = Profile::open(&profile).unwrap();
        let drive = IndexedDrive::new(
            f.drive.reconnect(),
            index,
            f.owner.id.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        let cache = fakes::InMemoryBlocks::default();
        let staged = fakes::InMemoryStaging::default();
        let mount = StreamState::new(StreamConfig::default());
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
        let lock = state.folder_lease(&f.owner.id).unwrap();
        client.upload_pending().await;
        assert!(f.drive.requests().is_empty());
        drop(lock);
        assert!(client.upload_pending().await.is_empty());
        assert!(client.upload_pending().await.is_empty());
        assert_eq!(f.drive.requests().len(), 1);
        assert!(state.pending(&f.owner.id).unwrap().is_empty());
        if bound {
            assert_eq!(f.drive.find("docs", "pending").unwrap().id, id);
        }
    }
}

#[tokio::test]
async fn up08_mirror_move_during_allocation_and_add_child_denial_stop_before_claim() {
    private_volume!();
    use ports::Journal;
    for folder in [true, false] {
        for denied in [true, false] {
            let f = Fixture::new();
            f.pass().await;
            let path = f.root.join("Sub/fresh");
            if folder {
                fs::create_dir(&path).unwrap()
            } else {
                fs::write(&path, b"local").unwrap()
            }
            if denied {
                f.drive
                    .deny_children
                    .store(true, std::sync::atomic::Ordering::Relaxed)
            } else {
                let remote = f.drive.reconnect();
                *f.drive.during_ids.lock().unwrap() =
                    Some(Box::new(move || remote.move_to("sub", "root")));
            }
            let state = f.state();
            let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
                .execute(&f.owner, &SyncOptions::default(), &|_| {})
                .await
                .unwrap();
            assert_eq!(report.failures.len(), 1);
            let held = state.pending(&f.owner.id).unwrap().remove(0);
            assert_eq!(held.attempts, 0);
            assert_eq!(
                held.intent.route,
                [DriveItemId::new("sub"), DriveItemId::new("docs")]
            );
            assert_eq!(held.planned.is_none(), denied);
            assert_eq!(
                f.drive.id_batches.lock().unwrap().len(),
                usize::from(!denied)
            );
            assert!(path.exists());
            assert!(f.drive.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn up14_due_mirror_folder_runs_after_quiet_poll_without_a_new_event() {
    private_volume!();
    use revolution_drive_application::background::{BackgroundSync, TickOptions};
    let f = Fixture::new();
    let state = f.state();
    let tokens = f.tokens();
    let accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
    let sync = BackgroundSync::new(
        &tokens,
        &f.drive,
        &Filesystem,
        &f.settings,
        &state,
        &accounts,
    );
    let quiet = TickOptions::default();
    sync.tick(&quiet, &|_| {}).await.unwrap();
    sync.tick(&quiet, &|_| {}).await.unwrap();
    fs::create_dir(f.root.join("pending")).unwrap();
    f.drive
        .retry_folder
        .store(true, std::sync::atomic::Ordering::Relaxed);
    sync.tick(
        &TickOptions {
            local_changes: true,
            ..Default::default()
        },
        &|_| {},
    )
    .await
    .unwrap();
    let attempt = state.uploads().unwrap().remove(0);
    assert_eq!(attempt.operation.phase, "retry");
    assert!(!attempt.terminal);
    let id = attempt.operation.planned.unwrap();
    sync.tick(&quiet, &|_| {}).await.unwrap();
    assert!(f.drive.requests().is_empty());
    f.advance_upload_deadline();
    sync.tick(&quiet, &|_| {}).await.unwrap();
    assert_eq!(f.drive.find("docs", "pending").unwrap().id, id);
    sync.tick(&quiet, &|_| {}).await.unwrap();
    assert_eq!(f.drive.requests().len(), 1);
    assert!(state.uploads().unwrap().is_empty());
}

#[tokio::test]
async fn up08_mirror_patch_stops_when_its_parent_leaves_the_selection() {
    private_volume!();
    let f = Fixture::new();
    f.pass().await;
    let path = f.root.join("Sub/inner");
    fs::write(&path, b"pending local bytes").unwrap();
    let remote = f.drive.reconnect();
    *f.drive.before_recovery.lock().unwrap() =
        Some(Box::new(move || remote.move_to("sub", "root")));
    let state = f.state();
    let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    assert_eq!(report.failures.len(), 1);
    assert_eq!(fs::read(path).unwrap(), b"pending local bytes");
    assert!(f.drive.requests().is_empty());
    assert_eq!(state.uploads().unwrap()[0].writes, 0);
}

#[tokio::test]
async fn up11_parent_denial_groups_siblings_across_workers_without_charging_writes() {
    private_volume!();
    use revolution_drive_adapter_sqlite::problems::Request;
    use std::sync::atomic::Ordering;
    let f = Fixture::new();
    f.pass().await;
    for n in 0..5 {
        fs::write(f.root.join(format!("pending{n}")), b"pending").unwrap()
    }
    f.drive.deny_children.store(true, Ordering::Relaxed);
    for pass in 0..2 {
        let state = f.state();
        let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert!(!r.failures.is_empty());
        assert_eq!(f.drive.child_permissions.load(Ordering::Relaxed), 1);
        assert!(f.drive.requests().is_empty() && f.drive.id_batches.lock().unwrap().is_empty());
        assert!(
            state
                .uploads()
                .unwrap()
                .iter()
                .all(|u| u.writes == 0 && u.operation.planned.is_none())
        );
        let view = state
            .problems(
                std::slice::from_ref(&f.owner.id),
                "revision",
                Request::Poll(true),
            )
            .unwrap();
        assert_eq!(view.issues.iter().filter(|i| i.allocation()).count(), 1);
        assert_eq!(view.notices.len(), usize::from(pass == 0));
    }
}

#[tokio::test]
async fn up17_rejected_opening_cannot_rebase_a_retry_after_restart() {
    private_volume!();
    use std::sync::atomic::Ordering::Relaxed;
    for version in [7, 8] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.mapped("sample");
        let before = f.evidence("sample");
        fs::write(&path, "edited").unwrap();
        f.drive.recovery_version.store(7, Relaxed);
        f.drive.fail_uploads.store(true, Relaxed);
        let run = async || {
            SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
                .execute(&f.owner, &SyncOptions::default(), &|_| {})
                .await
                .unwrap()
        };
        assert_eq!(run().await.failures.len(), 1);
        let original = f
            .state()
            .uploads()
            .unwrap()
            .remove(0)
            .operation
            .patch
            .unwrap();
        assert_eq!(original.base, 7);
        assert_eq!(f.drive.requests().len(), 1);
        assert_eq!(f.drive.raw("sample"), b"first");
        f.drive.fail_uploads.store(false, Relaxed);
        f.drive.recovery_version.store(version, Relaxed);
        f.advance_upload_deadline();
        let retry = run().await;
        if version == 7 {
            assert!(retry.failures.is_empty());
            assert_eq!(f.drive.raw("sample"), b"edited");
            assert_eq!(f.drive.requests().len(), 2);
            f.idle().await;
        } else {
            assert_eq!(retry.failures.len(), 1);
            let held = f.state().uploads().unwrap().remove(0);
            assert!(held.terminal);
            assert_eq!(held.operation.patch, Some(original));
            let _ = run().await;
            assert_eq!(f.drive.requests().len(), 1);
            assert_eq!(f.drive.raw("sample"), b"first");
            assert_eq!(f.evidence("sample"), before);
            assert_eq!(fs::read(path).unwrap(), b"edited");
        }
    }
}

#[tokio::test]
async fn q01_stream_refill_counts_a_hundred_creates_around_an_update() {
    private_volume!();
    use ports::{StagedFile, StagedTarget, StagingArea};
    use revolution_drive_application::streaming::{
        IndexedDrive, StreamConfig, StreamState, StreamingDrive,
    };
    let f = Fixture::new();
    let tokens = f.tokens();
    let cache = fakes::InMemoryBlocks::default();
    let staged = fakes::InMemoryStaging::default();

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
            key: "001".into(),
            name: original.name,
            target: StagedTarget::Existing { id, base_version },
            modified: std::time::SystemTime::now(),
        })
        .unwrap();
    staged.write_at("001", 0, b"edited").unwrap();
    for n in (0..101).filter(|n| *n != 1) {
        let key = format!("{n:03}");
        staged
            .create(&StagedFile {
                pending: true,
                editing: false,
                expected_parent: None,
                key: key.clone(),
                name: format!("file{n}"),
                target: StagedTarget::New {
                    parent: DriveItemId::new("docs"),
                },
                modified: std::time::SystemTime::now(),
            })
            .unwrap();
        staged.write_at(&key, 0, b"file").unwrap();
    }
    let (_state, index) =
        revolution_drive_adapter_sqlite::Profile::initialize(&f.tmp.path().join("profile"))
            .unwrap();
    let grant = f.drive.reconnect();
    let batches = grant.id_batches.clone();
    let lists = grant.root_lists.clone();
    grant
        .malformed_batch
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let drive = IndexedDrive::new(
        grant,
        index,
        f.owner.id.clone(),
        fakes::InMemoryAccounts::with([f.owner.clone()]),
    );
    let mount = StreamState::new(StreamConfig {
        new_file_quiet: std::time::Duration::ZERO,
        ..Default::default()
    });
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
    client.recover().unwrap();

    client.upload_pending().await;
    client.upload_pending().await;
    assert_eq!(*batches.lock().unwrap(), [100]);
    assert_eq!(f.drive.requests().len(), 1);
    assert_eq!(lists.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert_eq!(f.drive.raw("sample"), b"edited");
    assert_eq!(staged.list().unwrap().len(), 100);
    assert_eq!(_state.uploads().unwrap().len(), 1);
}

#[tokio::test]
async fn up16_stream_rejects_a_generated_root_before_binding_a_file_or_folder() {
    private_volume!();
    check_stream_collision(StreamCollision::Root).await;
}
#[tokio::test]
async fn up16_stream_sibling_veto_survives_the_listing_and_the_next_queue_entry() {
    private_volume!();
    check_stream_collision(StreamCollision::Sibling).await;
}
#[tokio::test]
async fn up16_stream_rejects_a_generated_ancestor_absent_from_the_projection() {
    private_volume!();
    check_stream_collision(StreamCollision::Ancestor).await;
}
#[tokio::test]
async fn up16_stream_feed_collision_after_binding_refuses_a_request() {
    private_volume!();
    check_stream_collision(StreamCollision::Feed).await;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StreamCollision {
    Root,
    Ancestor,
    Sibling,
    Feed,
}
async fn check_stream_collision(case: StreamCollision) {
    use ports::{DriveIndex, Intent, Journal, StagedFile, StagedTarget, StagingArea};
    use revolution_drive_application::streaming::{
        IndexedDrive, StreamConfig, StreamState, StreamingDrive,
    };
    for folder in [true, false] {
        for stale in [false, true] {
            if case == StreamCollision::Feed && !stale {
                continue;
            }
            let mut f = Fixture::new();
            if case == StreamCollision::Ancestor {
                f.drive = f.drive.with_folder("root", "new-1", "Ancestor");
                f.drive.move_to("docs", "new-1");
            }
            let tokens = f.tokens();
            let cache = fakes::InMemoryBlocks::default();
            let staged = fakes::InMemoryStaging::default();

            if !folder {
                let n = 0;
                let key = format!("{n:03}");
                staged
                    .create(&StagedFile {
                        pending: true,
                        editing: false,
                        expected_parent: None,
                        key: key.clone(),
                        name: format!("file{n}"),
                        target: StagedTarget::New {
                            parent: DriveItemId::new("docs"),
                        },
                        modified: std::time::SystemTime::now(),
                    })
                    .unwrap();
                staged.write_at(&key, 0, b"file").unwrap();
            }
            let (state, index) =
                revolution_drive_adapter_sqlite::Profile::initialize(&f.tmp.path().join("profile"))
                    .unwrap();

            let parent = DriveItemId::new("docs");
            if stale {
                let token = tokens.access_token(&f.owner).await.unwrap();
                index
                    .rebuild(
                        &f.owner.id,
                        &f.drive.drives(&token).await.unwrap(),
                        &[if case == StreamCollision::Ancestor {
                            // The projection predates the move beneath new-1.
                            let mut folder = f.drive.item(&token, &parent).await.unwrap();
                            folder.parents = vec![DriveItemId::new("root")];
                            folder
                        } else {
                            f.drive.item(&token, &parent).await.unwrap()
                        }],
                        "before",
                        std::time::SystemTime::now(),
                    )
                    .unwrap();
            }
            if folder || case == StreamCollision::Sibling {
                // In the file variant an earlier queued folder sees a
                // namesake, leaving its raw listing for the file veto.
                let name = if folder { "folder" } else { "résumé.txt" };
                let mut intent =
                    Intent::provider(&f.owner.id, "stream-mkdir", None, Some(&parent), name);
                intent.drive = "root".into();
                state.enqueue(intent).unwrap();
            }
            if case == StreamCollision::Root {
                f.drive.add_shared_drive("new-1", "Team");
            }
            assert!(
                !index
                    .known_ids(&f.owner.id)
                    .unwrap()
                    .contains(&DriveItemId::new("new-1"))
            );
            let index = std::sync::Arc::new(index);
            let grant = f.drive.reconnect();
            if case == StreamCollision::Sibling {
                grant
                    .repeat_reserved_id
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                assert!(
                    !index
                        .known_ids(&f.owner.id)
                        .unwrap()
                        .contains(&DriveItemId::new("sample"))
                );
            }
            if case == StreamCollision::Feed {
                let idx = index.clone();
                let owner = f.owner.id.clone();
                let token = tokens.access_token(&f.owner).await.unwrap();
                let mut item = f
                    .drive
                    .item(&token, &DriveItemId::new("sample"))
                    .await
                    .unwrap();
                item.id = DriveItemId::new("new-1");
                item.name = "unrelated".to_owned();
                *grant.first_parent_after_ids.lock().unwrap() = Some(Box::new(move || {
                    idx.apply(&owner, &[ports::ItemChange::Changed(item)], Some("during"))
                        .unwrap();
                }));
            }
            let batches = grant.id_batches.clone();
            let lists = grant.root_lists.clone();

            let drive = IndexedDrive::new(
                grant,
                index.clone(),
                f.owner.id.clone(),
                fakes::InMemoryAccounts::with([f.owner.clone()]),
            );
            let mount = StreamState::new(StreamConfig {
                new_file_quiet: std::time::Duration::ZERO,
                ..Default::default()
            });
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
            client.recover().unwrap();

            client.upload_pending().await;
            assert_eq!(*batches.lock().unwrap(), [1]);
            assert_eq!(lists.load(std::sync::atomic::Ordering::Relaxed), 1);
            assert!(f.drive.requests().is_empty());
            let pending = state.pending(&f.owner.id).unwrap();
            if case == StreamCollision::Feed {
                assert!(
                    index
                        .known_ids(&f.owner.id)
                        .unwrap()
                        .contains(&DriveItemId::new("new-1"))
                );
                assert_eq!(pending.len(), 1);
                assert_eq!(
                    pending[0].planned.as_ref(),
                    Some(&DriveItemId::new("new-1"))
                );
                assert_eq!(pending[0].attempts, 1);
                let history = state.uploads().unwrap();
                assert_eq!(history.len(), 1);
                assert_eq!(history[0].writes, 0);
            } else {
                if case == StreamCollision::Sibling && !folder {
                    assert_eq!(pending.len(), 2);
                    assert!(
                        pending
                            .iter()
                            .all(|op| op.planned.is_none() && op.attempts == 0)
                    );
                } else {
                    assert_eq!(pending.len(), 1);
                }
                assert_eq!(pending[0].attempts, 0);
                assert!(pending[0].planned.is_none());
            }
            assert_eq!(f.drive.raw("sample"), b"first");
            if !folder {
                assert_eq!(staged.read_at("000", 0, 4).unwrap(), b"file");
                assert!(staged.list().unwrap()[0].pending);
            }
        }
    }
}

#[tokio::test]
async fn up16_stream_readiness_vetoes_another_destination_before_binding() {
    private_volume!();
    use ports::Journal;
    use ports::{StagedFile, StagedTarget, StagingArea};
    use revolution_drive_application::streaming::{
        IndexedDrive, StreamConfig, StreamState, StreamingDrive,
    };
    for folder in [true, false] {
        let mut f = Fixture::new();
        f.drive = f.drive.with_folder("root", "new-1", "Later");
        let tokens = f.tokens();
        let cache = fakes::InMemoryBlocks::default();
        let staged = fakes::InMemoryStaging::default();

        for n in 0..2 {
            if folder && n == 0 {
                continue;
            }
            let key = format!("{n:03}");
            staged
                .create(&StagedFile {
                    pending: true,
                    editing: false,
                    expected_parent: None,
                    key: key.clone(),
                    name: format!("file{n}"),
                    target: StagedTarget::New {
                        parent: DriveItemId::new(if n == 0 { "docs" } else { "new-1" }),
                    },
                    modified: std::time::SystemTime::now(),
                })
                .unwrap();
            staged.write_at(&key, 0, b"file").unwrap();
        }
        let (_state, index) =
            revolution_drive_adapter_sqlite::Profile::initialize(&f.tmp.path().join("profile"))
                .unwrap();
        if folder {
            let mut op = ports::Intent::provider(
                &f.owner.id,
                "stream-mkdir",
                None,
                Some(&DriveItemId::new("docs")),
                "first",
            );
            op.drive = "root".into();
            _state.enqueue(op).unwrap();
        }
        let grant = f.drive.reconnect();
        let batches = grant.id_batches.clone();
        let lists = grant.root_lists.clone();
        let gets = grant.root_gets.clone();
        let drive = IndexedDrive::new(
            grant,
            index,
            f.owner.id.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        let mount = StreamState::new(StreamConfig {
            new_file_quiet: std::time::Duration::ZERO,
            ..Default::default()
        });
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
        client.recover().unwrap();

        client.upload_pending().await;
        assert_eq!(*batches.lock().unwrap(), [2]);
        assert!(gets.load(std::sync::atomic::Ordering::Relaxed) > 0);
        assert_eq!(lists.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert!(f.drive.requests().is_empty());
        let pending = _state.pending(&f.owner.id).unwrap();
        assert!(!pending.is_empty());
        assert!(
            pending
                .iter()
                .all(|op| op.planned.is_none() && op.attempts == 0)
        );
        assert_eq!(staged.list().unwrap().len(), if folder { 1 } else { 2 });
        assert_eq!(staged.read_at("001", 0, 4).unwrap(), b"file");
    }
}

#[tokio::test]
async fn q03_stream_a_hundred_confirmed_creates_use_one_root_inventory() {
    private_volume!();
    use ports::{StagedFile, StagedTarget, StagingArea};
    use revolution_drive_application::streaming::{
        IndexedDrive, StreamConfig, StreamState, StreamingDrive,
    };
    let f = Fixture::new();
    let tokens = f.tokens();
    let cache = fakes::InMemoryBlocks::default();
    let staged = fakes::InMemoryStaging::default();

    for n in 0..100 {
        let key = format!("{n:03}");
        staged
            .create(&StagedFile {
                pending: true,
                editing: false,
                expected_parent: None,
                key: key.clone(),
                name: format!("file{n}"),
                target: StagedTarget::New {
                    parent: DriveItemId::new("docs"),
                },
                modified: std::time::SystemTime::now(),
            })
            .unwrap();
        staged.write_at(&key, 0, b"file").unwrap();
    }
    let (_state, index) =
        revolution_drive_adapter_sqlite::Profile::initialize(&f.tmp.path().join("profile"))
            .unwrap();
    let grant = f.drive.reconnect();
    let batches = grant.id_batches.clone();
    let lists = grant.root_lists.clone();
    let gets = grant.root_gets.clone();
    let drive = IndexedDrive::new(
        grant,
        index,
        f.owner.id.clone(),
        fakes::InMemoryAccounts::with([f.owner.clone()]),
    );
    let mount = StreamState::new(StreamConfig {
        new_file_quiet: std::time::Duration::ZERO,
        ..Default::default()
    });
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
    client.recover().unwrap();

    let results = client.upload_pending().await;
    assert_eq!(results.len(), 100);
    assert!(results.iter().all(|(_, r)| r.is_ok()));
    assert_eq!(*batches.lock().unwrap(), [100]);
    assert_eq!(f.drive.requests().len(), 100);
    assert!(staged.list().unwrap().is_empty());
    assert!(_state.uploads().unwrap().is_empty());
    assert!(gets.load(std::sync::atomic::Ordering::Relaxed) >= 100);
    assert_eq!(lists.load(std::sync::atomic::Ordering::Relaxed), 1);
    client.upload_pending().await;
    assert_eq!(lists.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert_eq!(f.drive.requests().len(), 100);
    let id = f.drive.find("docs", "file99").unwrap().id;
    let item = ports::MassFile::item("root", &id).unwrap();
    let before = observed_counts(&f);
    ports::Journal::observe(&_state, &f.owner.id, &[(item, ports::Change::Rename)]).unwrap();
    let counts = observed_counts(&f);
    assert_eq!(counts.total(), before.total());
    assert_eq!(counts.categories, [before.total(), 0, 0, 1, 0, 0]);
}

#[tokio::test]
async fn up18_stream_rejects_in_place_stage_damage_during_allocation_or_after_a_chunk() {
    private_volume!();
    use ports::{StagedFile, StagedTarget, StagingArea};
    use revolution_drive_adapter_localfs::DiskStaging;
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::{
        IndexedDrive, StreamConfig, StreamState, StreamingDrive,
    };
    use std::sync::atomic::Ordering;
    for mode in ["allocation", "after chunk", "protected parent"] {
        let late = mode == "after chunk";
        let protected = mode == "protected parent";
        let f = Fixture::new();
        let root = f.tmp.path().join("profile");
        let (state, index) = Profile::initialize(&root).unwrap();
        let staged = DiskStaging::open(&root.join("staging"), &f.owner.id).unwrap();
        staged
            .create(&StagedFile {
                pending: true,
                editing: false,
                expected_parent: None,
                key: "pending".into(),
                name: "bytes.bin".into(),
                target: StagedTarget::New {
                    parent: DriveItemId::new("docs"),
                },
                modified: std::time::SystemTime::now(),
            })
            .unwrap();
        staged.write_at("pending", 0, b"known-good").unwrap();
        let path = root
            .join("staging")
            .join(f.owner.id.as_str())
            .join("pending.data");
        let other = f.drive.reconnect();
        let damage = move || {
            if protected {
                other.rename("docs", "hold.revolution-drive-part");
                return;
            }
            use std::os::unix::fs::FileExt;
            fs::OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .write_all_at(b"evil", 6)
                .unwrap();
        };
        let grant = f.drive.reconnect();
        let sent_parts = grant.sent_parts.clone();
        let hook = if late {
            &grant.after_chunk
        } else {
            &grant.during_ids
        };
        *hook.lock().unwrap() = Some(Box::new(damage));
        let drive = IndexedDrive::new(
            grant,
            index,
            f.owner.id.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        let mount = StreamState::new(StreamConfig {
            new_file_quiet: std::time::Duration::ZERO,
            ..Default::default()
        });
        let tokens = f.tokens();
        let cache = fakes::InMemoryBlocks::default();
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
        client.recover().unwrap();
        let result = client.upload_pending().await;
        assert_eq!(result.len(), 1);
        assert!(result[0].1.is_err());
        assert_eq!(
            staged.read_at("pending", 0, 10).unwrap(),
            if protected {
                b"known-good"
            } else {
                b"known-evil"
            }
        );
        if protected {
            assert!(state.uploads().unwrap()[0].operation.planned.is_some());
        }
        assert_eq!(staged.list().unwrap().len(), 1);
        assert_eq!(state.uploads().unwrap().len(), 1);
        assert_eq!(f.drive.requests().len(), usize::from(late));
        assert_eq!(sent_parts.load(Ordering::Relaxed), usize::from(late));
    }
}

#[tokio::test]
async fn up08_mirror_move_during_the_final_response_never_confirms_an_old_selection() {
    private_volume!();
    for mode in ["mkdir", "create", "update"] {
        let f = Fixture::new();
        f.pass().await;
        let path = if mode == "update" {
            f.mapped("child")
        } else {
            f.root.join("Sub/pending")
        };
        let remote = f.drive.reconnect();
        let change = Box::new(move || remote.move_to("sub", "root"));
        if mode == "mkdir" {
            fs::create_dir(&path).unwrap();
            *f.drive.after_folder.lock().unwrap() = Some(change);
        } else {
            fs::write(&path, "last").unwrap();
            *f.drive.after_chunk.lock().unwrap() = Some(change);
        }
        let state = f.state();
        let before = state.items(&f.owner.id).unwrap();
        let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert_eq!(report.failures.len(), 1, "{mode}");
        let hold = state.uploads().unwrap().remove(0);
        assert_eq!(hold.operation.phase, "uncertain");
        assert_eq!(hold.writes, 1);
        assert_eq!(f.drive.requests().len(), 1);
        assert_eq!(state.items(&f.owner.id).unwrap(), before);
        if mode == "mkdir" {
            assert!(path.is_dir());
        } else {
            assert_eq!(fs::read(path).unwrap(), b"last");
        }
    }
}

#[tokio::test]
async fn q02_failed_update_get_charges_one_round_despite_a_new_shared_deadline() {
    private_volume!();
    use ports::Journal;
    use std::sync::atomic::Ordering;
    for project in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.mapped("sample");
        fs::write(&path, b"edited").unwrap();
        f.drive.throttle_item.store(true, Ordering::Relaxed);
        let run = async || {
            SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
                .execute(&f.owner, &SyncOptions::default(), &|_| {})
                .await
                .unwrap()
        };
        for round in 1..=4 {
            let state = f.state();
            let owner = f.owner.id.clone();
            *f.drive.on_throttled_get.lock().unwrap() = Some(Box::new(move || {
                // As in the transport, persist the account/project hold before
                // returning the failed response to the caller.
                state.throttle(&owner, 120, project).unwrap();
            }));
            assert_eq!(run().await.failures.len(), 1);
            let u = f.state().uploads().unwrap().remove(0);
            assert_eq!((u.writes, u.probes, u.operation.attempts), (0, 0, round));
            assert_eq!(u.terminal, round == 4);
            assert!(u.deadline >= u.last_at + 120);
            assert_eq!(u.reason, "preflight");
            assert!(
                f.state()
                    .check_request(&f.owner.id)
                    .unwrap_err()
                    .deferred_request()
            );
            f.advance_upload_deadline();
            let _ = run().await;
            assert_eq!(
                f.drive.throttled_reads.load(Ordering::Relaxed),
                round as usize
            );
            assert_eq!(f.state().uploads().unwrap()[0].operation.attempts, round);
            // Advance only this private fixture's shared schedule.
            let schedule = f.tmp.path().join("profile/drive-schedule.json");
            let mut gates: serde_json::Value =
                serde_json::from_slice(&fs::read(&schedule).unwrap()).unwrap();
            gates["global"]["until"] = 0.into();
            for entry in gates["requests"].as_object_mut().unwrap().values_mut() {
                entry["until"] = 0.into();
            }
            fs::write(schedule, serde_json::to_vec(&gates).unwrap()).unwrap();
        }
        let _ = run().await;
        assert_eq!(f.drive.throttled_reads.load(Ordering::Relaxed), 4);
        assert_eq!(fs::read(path).unwrap(), b"edited");
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn rp01_first_sync_publishes_before_the_next_session_then_finishes_once() {
    private_volume!();
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };
    for elapsed in [false, true] {
        let f = Fixture::new();
        fs::create_dir_all(&f.root).unwrap();
        fs::write(f.root.join("first.bin"), [1; 4096]).unwrap();
        let state = f.state();
        let root = f.tmp.path().join("profile");
        let marker = root.join("installation.json");
        let read =
            || serde_json::from_slice::<serde_json::Value>(&fs::read(&marker).unwrap()).unwrap();
        let mut initial = read();
        // Advance the policy counters, not the physical cut or the wall clock.
        let policy = &mut initial["journal"]["policy"];
        if elapsed {
            policy["captured"] = 1.into();
        } else {
            policy["added"] = ((16u64 << 20) - 1).into();
        }
        fs::write(&marker, serde_json::to_vec(&initial).unwrap()).unwrap();
        let seen = Arc::new(AtomicU64::default());
        let observed = seen.clone();
        let path = marker.clone();
        *f.drive.before_session.lock().unwrap() = Some(Box::new(move || {
            let record =
                serde_json::from_slice::<serde_json::Value>(&fs::read(path).unwrap()).unwrap();
            let policy = &record["journal"]["policy"];
            assert_eq!(policy["finishing"], !elapsed);
            assert!(policy["captured"].as_u64().unwrap() > 1);
            observed.store(policy["last"].as_u64().unwrap(), Ordering::Relaxed);
        }));
        let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert_eq!(report.uploaded, 1);
        assert!(report.failures.is_empty());
        let first = seen.load(Ordering::Relaxed);
        assert!(first > 0);
        let final_policy = &read()["journal"]["policy"];
        assert_eq!(final_policy["finishing"], false);
        assert_eq!(final_policy["last"].as_u64().unwrap() > first, !elapsed);
        let points = || {
            fs::read_dir(root.join("backups/technical"))
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.path().extension().is_some_and(|ext| ext == "sqlite3"))
                .count()
        };
        let expected = if elapsed { 1 } else { 2 };
        assert_eq!(points(), expected);
        ports::Journal::finish_sync(&state).unwrap();
        assert_eq!(points(), expected);
        drop(state);
        f.idle().await;
    }
}

#[tokio::test]
async fn up01_durable_binding_in_both_stores_precedes_session_opening() {
    private_volume!();
    use std::sync::{Arc, Mutex};
    let f = Fixture::new();
    f.pass().await;
    fs::write(f.root.join("publish.bin"), "verified").unwrap();
    let seen = Arc::new(Mutex::new(None));
    let observed = seen.clone();
    let root = f.tmp.path().join("profile");
    *f.drive.before_session.lock().unwrap() = Some(Box::new(move || {
        let db = rusqlite::Connection::open_with_flags(
            root.join("state.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let assigned:String=db.query_row("SELECT item_id FROM operations WHERE intent='create' AND revision LIKE 'drive-create/1/%' AND result_id IS NULL AND phase='sending'",[],|r|r.get(0)).unwrap();
        let status = revolution_drive_adapter_sqlite::segments::status(&root).unwrap();
        assert!(!status.partial);
        let events: Vec<_> = status
            .events
            .iter()
            .filter(|e| e.kind == "upload" && e.path.ends_with("publish.bin"))
            .collect();
        assert_eq!(events.iter().filter(|e| e.result == "sending").count(), 1);
        assert!(events.iter().any(|e| e.result == "queued"));
        assert!(!events.iter().any(|e| e.result == "confirmed"));
        // The independent chain was verified above. Require the exact
        // assigned identity in the binding and the later dispatch frame.
        let mut count = 0;
        for epoch in fs::read_dir(root.join("journal")).unwrap() {
            let directory = epoch.unwrap().path();
            if !directory.is_dir() {
                continue;
            }
            for entry in fs::read_dir(directory).unwrap() {
                let file = entry.unwrap().path();
                if file.extension().is_some_and(|s| s == "bin") {
                    count += fs::read(file)
                        .unwrap()
                        .windows(assigned.len())
                        .filter(|w| *w == assigned.as_bytes())
                        .count();
                }
            }
        }
        assert!(count >= 2);
        *observed.lock().unwrap() = Some(DriveItemId::new(assigned));
    }));
    assert_eq!(f.pass().await.uploaded, 1);
    let id = seen.lock().unwrap().clone().unwrap();
    assert_eq!(*f.drive.id_batches.lock().unwrap(), [1]);
    assert_eq!(
        f.drive.create_ids.lock().unwrap().as_slice(),
        std::slice::from_ref(&id)
    );
    let item = f.drive.find("docs", "publish.bin").unwrap();
    assert_eq!(item.id, id);
    assert_eq!(f.drive.raw(id.as_str()), b"verified");
    assert_eq!(
        f.state()
            .items(&f.owner.id)
            .unwrap()
            .iter()
            .filter(|i| i.id == id)
            .count(),
        1
    );
    f.idle().await;
    assert_eq!(f.drive.requests().len(), 1);
}
#[tokio::test]
async fn up08_late_receipt_requires_unchanged_source_route_access_and_content() {
    private_volume!();
    use std::sync::atomic::Ordering;
    for change in [
        "content",
        "parent",
        "rename",
        "trash",
        "source",
        "permission",
        "missing",
    ] {
        let f = Fixture::new();
        f.pass().await;
        let local = f.root.join("pending.txt");
        fs::write(&local, "first").unwrap();
        f.drive.lose_response.store(true, Ordering::Relaxed);
        let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert_eq!(report.failures.len(), 1);
        let id = f.state().uploads().unwrap()[0]
            .operation
            .planned
            .clone()
            .unwrap();
        let key = id.as_str();
        assert_eq!(f.drive.raw(key), b"first");
        match change {
            "content" => f.drive.set_content(key, "other"),
            "parent" => f.drive.move_to(key, "sub"),
            "rename" => f.drive.rename(key, "another.txt"),
            "trash" => {
                f.drive
                    .trash(&f.tokens().access_token(&f.owner).await.unwrap(), &id)
                    .await
                    .unwrap();
                assert!(f.drive.trashed().contains(&key.to_owned()));
            }
            "source" => fs::write(&local, "newer").unwrap(),
            "permission" => f.drive.set_capabilities(
                key,
                revolution_drive_domain::Capabilities {
                    edit: false,
                    ..Default::default()
                },
            ),
            "missing" => f.drive.remove(key),
            _ => unreachable!(),
        }
        let mutations = f.drive.requests();
        f.drive.recovery_reads.lock().unwrap().clear();
        let lists = f.drive.fresh_reads.load(Ordering::Relaxed);
        f.advance_upload_deadline();
        for _ in 0..2 {
            f.pass().await;
            let pending = f.state().uploads().unwrap().remove(0);
            assert_eq!(pending.operation.planned.as_ref(), Some(&id));
            assert_eq!((pending.writes, pending.probes), (1, 1), "{change}");
            assert!(
                f.state()
                    .items(&f.owner.id)
                    .unwrap()
                    .iter()
                    .all(|i| i.id != id),
                "{change}"
            );
            assert_eq!(f.drive.requests(), mutations);
            assert_eq!(*f.drive.id_batches.lock().unwrap(), [1]);
            assert_eq!(
                fs::read(&local).unwrap(),
                if change == "source" {
                    b"newer"
                } else {
                    b"first"
                }
            );
            assert_eq!(
                f.drive.raw(key),
                if change == "content" {
                    b"other"
                } else {
                    b"first"
                }
            );
        }
        assert_eq!(f.drive.fresh_reads.load(Ordering::Relaxed), lists);
        assert_eq!(
            f.drive
                .recovery_reads
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, read)| read == &id)
                .count(),
            1,
            "{change}"
        );
    }
}

#[tokio::test]
async fn up09_gap_before_the_lost_receipt_requires_a_newer_verified_source() {
    private_volume!();
    use revolution_drive_adapter_sqlite::{
        Profile,
        recovery::{self, Incident},
    };
    let f = Fixture::new();
    f.pass().await;
    let state = f.state();
    state.create_backup().unwrap();
    let root = f.tmp.path().join("profile");
    let file = f.root.join("pending.txt");
    fs::write(&file, b"once").unwrap();
    f.drive
        .lose_response
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let response = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    assert_eq!(response.failures.len(), 1);
    let id = state
        .uploads()
        .unwrap()
        .remove(0)
        .operation
        .planned
        .unwrap();
    assert_eq!(f.drive.raw(id.as_str()), b"once");
    state.create_backup().unwrap();
    let recent = recovery::health(&root).unwrap().backups[0].id.clone();
    let manual = root.join("backups/manual");
    let held = f.tmp.path().join("held");
    fs::create_dir(&held).unwrap();
    for ext in ["json", "sqlite3"] {
        let name = format!("{recent}.{ext}");
        fs::rename(manual.join(&name), held.join(name)).unwrap();
    }
    drop(state);
    let mut missing = Vec::new();
    for folder in fs::read_dir(root.join("journal")).unwrap() {
        let folder = folder.unwrap().path();
        if !folder.is_dir() {
            continue;
        }
        for entry in fs::read_dir(folder).unwrap() {
            let file = entry.unwrap().path();
            if file.extension().is_some_and(|s| s == "bin")
                && fs::read(&file)
                    .unwrap()
                    .windows(id.as_str().len())
                    .any(|w| w == id.as_str().as_bytes())
            {
                missing.push(file);
            }
        }
    }
    assert_eq!(missing.len(), 1);
    fs::rename(&missing[0], f.tmp.path().join("detached.bin")).unwrap();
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
    let mut stale = recovery::compare(&root, capture().await.unwrap()).unwrap();
    assert!(stale.details().0.restored_commits.is_none());
    stale.acknowledge();
    assert!(!stale.ready());
    for entry in fs::read_dir(&held).unwrap() {
        let item = entry.unwrap();
        fs::rename(item.path(), manual.join(item.file_name())).unwrap();
    }
    Incident::redetect(&root).unwrap();
    assert!(stale.approve(&root, capture().await.unwrap()).is_err());
    // Unlike a closed historical range, a missing binding is a live
    // dependency even when the new snapshot contains its pending row.
    let mut partial = recovery::compare(&root, capture().await.unwrap()).unwrap();
    assert_eq!(
        partial.details().0.selected.as_deref(),
        Some(recent.as_str())
    );
    assert_eq!(partial.recovered_creates(), 0);
    partial.acknowledge();
    assert!(!partial.ready());
    assert!(partial.approve(&root, capture().await.unwrap()).is_err());
    assert_eq!(f.drive.requests().len(), 1);
    fs::rename(f.tmp.path().join("detached.bin"), &missing[0]).unwrap();
    Incident::redetect(&root).unwrap();
    let mut current = recovery::compare(&root, capture().await.unwrap()).unwrap();
    assert_eq!(current.recovered_creates(), 1);
    assert!(!current.ready());
    current.acknowledge();
    assert!(current.ready());
    current.approve(&root, capture().await.unwrap()).unwrap();
    assert!(f.state().uploads().unwrap().is_empty());
    assert_eq!(
        f.state()
            .items(&f.owner.id)
            .unwrap()
            .iter()
            .filter(|i| i.id == id)
            .count(),
        1
    );
    f.idle().await;
    assert_eq!(f.drive.requests().len(), 1);
    assert_eq!(*f.drive.id_batches.lock().unwrap(), [1]);
    assert_eq!(fs::read(file).unwrap(), b"once");
}

#[tokio::test]
async fn up12_offline_pause_and_two_retries_cannot_change_the_next_round() {
    private_volume!();
    use std::sync::atomic::Ordering;
    let f = Fixture::new();
    f.pass().await;
    fs::write(f.root.join("pending.txt"), "once").unwrap();
    f.drive.lose_response.store(true, Ordering::Relaxed);
    let response = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    assert_eq!(response.failures.len(), 1);
    let root = f.tmp.path().join("profile");
    let db = rusqlite::Connection::open(root.join("state.sqlite3")).unwrap();
    assert_eq!(
        db.execute(
            "UPDATE operations SET retry_at=retry_at+3600 WHERE phase='uncertain'",
            []
        )
        .unwrap(),
        1
    );
    drop(db);
    let before = f.state().uploads().unwrap().remove(0);
    let id = before.operation.planned.clone().unwrap();
    f.drive.fail_listing("docs");
    let disconnected =
        SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await;
    assert!(disconnected.is_err());
    let state = f.state();
    state.manual_pause(true).unwrap();
    for _ in 0..2 {
        assert!(state.retry_upload(&before.operation).is_err());
        assert!(state.check_dispatch().is_err());
    }
    f.drive.resume_listing("docs");
    state.manual_pause(false).unwrap();
    drop(state);
    f.pass().await;
    let after = f.state().uploads().unwrap().remove(0);
    assert_eq!(
        (after.writes, after.probes, after.deadline),
        (1, 0, before.deadline)
    );
    assert_eq!(after.operation, before.operation);
    assert_eq!(f.drive.requests().len(), 1);
    f.advance_upload_deadline();
    f.pass().await;
    f.idle().await;
    assert!(f.state().uploads().unwrap().is_empty());
    assert_eq!(f.drive.requests().len(), 1);
    assert_eq!(*f.drive.id_batches.lock().unwrap(), [1]);
    f.check(id.as_str(), "pending.txt", b"once");
}

#[tokio::test]
async fn q01_cancelling_inflight_generation_releases_one_lease_without_consuming_any_write() {
    private_volume!();
    use ports::Journal;
    use std::sync::atomic::Ordering;
    let f = Fixture::new();
    f.pass().await;
    for i in 0..5 {
        fs::write(f.root.join(format!("pending{i}.txt")), "bytes").unwrap();
    }
    let state = f.state();
    f.drive.stall_generation.store(true, Ordering::Relaxed);
    {
        let tokens = f.tokens();
        let other = f.state();
        let sync = SyncAccount::new(&tokens, &f.drive, &Filesystem, &f.settings, &state);
        let options = SyncOptions::default();
        let pass = sync.execute(&f.owner, &options, &|_| {});
        tokio::pin!(pass);
        tokio::select! {
            _=f.drive.generation_stalled.notified()=>{},
            _=&mut pass=>panic!("operation completed while allocation was still pending"),
            _=tokio::time::sleep(std::time::Duration::from_secs(30))=>panic!("allocation never started"),
        }
        assert!(other.begin_generation(&f.owner.id).is_err());
        assert!(
            other
                .begin_generation(&revolution_drive_domain::AccountId::new("other"))
                .unwrap()
                .is_some()
        );
        assert!(other.try_lock(&f.owner.id).unwrap().is_none());
        assert_eq!(*f.drive.id_batches.lock().unwrap(), [5]);
    }
    assert!(state.begin_generation(&f.owner.id).unwrap().is_some());
    assert!(
        state
            .uploads()
            .unwrap()
            .iter()
            .all(|u| u.operation.planned.is_none() && u.probes == 0 && u.writes == 0)
    );
    assert!(f.drive.requests().is_empty());
    drop(state);
    assert_eq!(f.pass().await.uploaded, 5);
    f.idle().await;
    assert_eq!(*f.drive.id_batches.lock().unwrap(), [5, 5]);
    assert_eq!(f.drive.requests().len(), 5);
    assert_eq!(
        f.drive
            .create_ids
            .lock()
            .unwrap()
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        5
    );
}
#[tokio::test]
async fn up16_missing_or_timed_out_allocator_keeps_the_whole_batch_local() {
    private_volume!();
    for reason in ["drive.unsupported", "drive.timeout"] {
        let f = Fixture::new();
        f.pass().await;
        for i in 0..5 {
            fs::write(f.root.join(format!("waiting{i}.txt")), "original").unwrap();
        }
        *f.drive.generation_error.lock().unwrap() = Some(reason);
        for _ in 0..2 {
            let _result =
                SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
                    .execute(&f.owner, &SyncOptions::default(), &|_| {})
                    .await;
            assert_eq!(*f.drive.id_batches.lock().unwrap(), [5]);
            assert!(f.drive.requests().is_empty());
            let waiting = f.state().uploads().unwrap();
            assert!(!waiting.is_empty());
            assert!(
                waiting
                    .iter()
                    .all(|u| u.operation.planned.is_none() && u.writes == 0)
            );
            for i in 0..5 {
                assert_eq!(
                    fs::read(f.root.join(format!("waiting{i}.txt"))).unwrap(),
                    b"original"
                );
            }
        }
    }
}

#[tokio::test]
async fn up13_identical_shared_drive_paths_do_not_exchange_ids_grants_or_receipts() {
    private_volume!();
    use std::sync::atomic::Ordering;
    let f = Fixture::new();
    let mut settings = f.settings.load().unwrap();
    settings.selections.clear();
    let mut clients = Vec::new();
    for (number, owner) in [f.owner.clone(), account("B", "b@example.invalid")]
        .into_iter()
        .enumerate()
    {
        let key = owner.id.as_str();
        let root = format!("shared-{key}");
        let docs = format!("docs-{key}");
        let sentinel = format!("sentinel-{key}");
        let mut drive = FakeDrive::new(owner.clone())
            .with_account_guard()
            .with_folder("none", &root, "Team")
            .with_folder(&root, &docs, "Docs")
            .with_content(&docs, &sentinel, "same.txt", key);
        drive.add_shared_drive(&root, "Team");
        drive.set_parents(&root, &[]);
        drive.generated_prefix = format!("account-{number}-");
        settings.select(&owner.id, DriveItemId::new(&docs));
        let tokens = TokenProvider::new(
            FakeAuth::scoped(key),
            InMemoryCredentials::with_token(key, FakeAuth::REFRESH_TOKEN),
        );
        clients.push((owner, drive, tokens, docs, sentinel));
    }
    f.settings.save(&settings).unwrap();
    let mut assigned = Vec::new();
    for (owner, drive, tokens, docs, sentinel) in &clients {
        let state = f.state();
        let sync = SyncAccount::new(tokens, drive, &Filesystem, &f.settings, &state);
        sync.execute(owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        let folder = state
            .items(&owner.id)
            .unwrap()
            .into_iter()
            .find(|i| i.id.as_str() == sentinel)
            .unwrap();
        let path = settings.account_dir(owner).join(folder.path);
        assert_eq!(fs::read(&path).unwrap(), owner.id.as_str().as_bytes());
        fs::write(path.with_file_name("new.txt"), owner.id.as_str()).unwrap();
        drive.lose_response.store(true, Ordering::Relaxed);
        assert_eq!(
            sync.execute(owner, &SyncOptions::default(), &|_| {})
                .await
                .unwrap()
                .failures
                .len(),
            1
        );
        let pending = state
            .uploads()
            .unwrap()
            .into_iter()
            .find(|s| s.operation.intent.account == owner.id)
            .unwrap();
        let id = pending.operation.planned.unwrap();
        assert_eq!(drive.find(docs, "new.txt").unwrap().id, id);
        assert_eq!(
            pending.operation.intent.drive,
            format!("shared-{}", owner.id)
        );
        assert_eq!(drive.raw(id.as_str()), owner.id.as_str().as_bytes());
        assigned.push(id);
    }
    assert_ne!(assigned[0], assigned[1]);
    let db = rusqlite::Connection::open(f.tmp.path().join("profile/state.sqlite3")).unwrap();
    assert_eq!(
        db.execute(
            "UPDATE operations SET retry_at=0 WHERE phase='uncertain'",
            []
        )
        .unwrap(),
        2
    );
    drop(db);
    for (n, (owner, drive, tokens, _, _)) in clients.iter().enumerate().rev() {
        for _ in 0..2 {
            let state = f.state();
            SyncAccount::new(tokens, drive, &Filesystem, &f.settings, &state)
                .execute(owner, &SyncOptions::default(), &|_| {})
                .await
                .unwrap();
            let entries = state.items(&owner.id).unwrap();
            assert!(entries.iter().any(|i| i.id == assigned[n]));
            assert!(entries.iter().all(|i| i.id != assigned[1 - n]));
        }
        assert_eq!(*drive.id_batches.lock().unwrap(), [1]);
        assert_eq!(drive.requests().len(), 1);
        assert!(
            drive
                .recovery_reads
                .lock()
                .unwrap()
                .iter()
                .all(|(which, id)| which == owner.id.as_str() && *id != assigned[1 - n])
        );
    }
    assert!(f.state().uploads().unwrap().is_empty());
}

// Native replacement is unavailable. Even a colliding Office name must
// preserve the identities of the document and its independent binary.
#[tokio::test]
async fn up15_three_office_formats_update_only_the_original_binary() {
    private_volume!();
    let mut f = Fixture::new();
    for (name, extension) in [("Text", "docx"), ("Sheet", "xlsx"), ("Deck", "pptx")] {
        f.drive = f
            .drive
            .with_item(
                "docs",
                name,
                name,
                revolution_drive_domain::ItemKind::GoogleDoc {
                    url: format!("https://example.invalid/{name}"),
                },
            )
            .with_content("docs", extension, &format!("{name}.{extension}"), "binary");
    }
    f.pass().await;
    let mut documents = Vec::new();
    for (name, extension) in [("Text", "docx"), ("Sheet", "xlsx"), ("Deck", "pptx")] {
        documents.push((name, f.evidence(name), fs::read(f.mapped(name)).unwrap()));
        fs::write(f.mapped(extension), format!("edit-{extension}")).unwrap();
    }
    assert_eq!(f.pass().await.uploaded, 3);
    f.idle().await;
    for (name, evidence, bytes) in documents {
        assert_eq!(f.evidence(name), evidence);
        assert_eq!(fs::read(f.mapped(name)).unwrap(), bytes);
        assert_eq!(f.drive.find("docs", name).unwrap().id.as_str(), name);
    }
    let requests = f.drive.requests();
    assert_eq!(requests.len(), 3);
    for extension in ["docx", "xlsx", "pptx"] {
        assert_eq!(
            f.drive.raw(extension),
            format!("edit-{extension}").as_bytes()
        );
        assert_eq!(
            requests
                .iter()
                .filter(|(who, method, id)| who == "A" && *method == "update" && id == extension)
                .count(),
            1
        );
    }
    assert!(f.drive.id_batches.lock().unwrap().is_empty());
    assert!(f.drive.trashed().is_empty());
}

#[tokio::test]
async fn up15_unsupported_native_edits_never_create_or_replace_a_resource() {
    private_volume!();
    use revolution_drive_domain::{Capabilities, ItemKind};
    for variant in ["unsupported", "denied", "missing", "changed"] {
        let mut f = Fixture::new();
        f.drive = f.drive.with_item(
            "docs",
            "native",
            "Report",
            ItemKind::GoogleDoc {
                url: "https://example.invalid/native".into(),
            },
        );
        f.pass().await;
        let path = f.mapped("native");
        let before = f.evidence("native");
        fs::write(&path, b"local edit").unwrap();
        match variant {
            "denied" => f.drive.set_capabilities(
                "native",
                Capabilities {
                    edit: false,
                    ..Default::default()
                },
            ),
            "missing" => f.drive.remove("native"),
            "changed" => f.drive.rename("native", "Updated"),
            _ => {}
        }
        let remote = f.drive.find(
            "docs",
            if variant == "changed" {
                "Updated"
            } else {
                "Report"
            },
        );
        for _ in 0..2 {
            let result = f.pass().await;
            assert!(result.conflicts.iter().any(|c| c.path == path), "{variant}");
            assert_eq!(fs::read(&path).unwrap(), b"local edit");
            assert_eq!(f.evidence("native"), before);
            assert_eq!(
                f.drive.find(
                    "docs",
                    if variant == "changed" {
                        "Updated"
                    } else {
                        "Report"
                    }
                ),
                remote
            );
            assert!(f.drive.requests().is_empty());
            assert!(f.drive.id_batches.lock().unwrap().is_empty());
            assert!(f.state().uploads().unwrap().is_empty());
        }
    }
}

async fn denied_parent_blocks_confirmation<F>(
    f: &Fixture,
    root: &std::path::Path,
    capture: impl Fn() -> F,
) where
    F: std::future::Future<
            Output = Result<
                revolution_drive_adapter_sqlite::recovery::Inventory,
                revolution_drive_adapter_sqlite::recovery::InventoryError,
            >,
        >,
{
    use revolution_drive_adapter_sqlite::{Profile, recovery};
    use std::sync::atomic::Ordering;
    for edit in [false, true] {
        f.drive.set_capabilities(
            "docs",
            revolution_drive_domain::Capabilities {
                edit,
                ..Default::default()
            },
        );
        f.drive.deny_children.store(edit, Ordering::Relaxed);
        let mut blocked = recovery::compare(root, capture().await.unwrap()).unwrap();
        assert_eq!(blocked.recovered_creates(), 0, "parent editable={edit}");
        blocked.acknowledge();
        assert!(!blocked.ready());
        assert!(blocked.approve(root, capture().await.unwrap()).is_err());
        assert_eq!(f.drive.requests().len(), 1);
        assert!(Profile::open(root).is_err());
    }
    f.drive.deny_children.store(false, Ordering::Relaxed);
    f.drive.set_capabilities("docs", Default::default());
}

#[tokio::test]
async fn q02_stream_parent_refusal_survives_ticks_and_restart_without_repeated_gets() {
    private_volume!();
    use ports::{Intent, Journal};
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::{
        IndexedDrive, StreamConfig, StreamState, StreamingDrive,
    };
    use std::sync::atomic::Ordering;
    for (status, lost) in [(403, false), (404, false), (403, true), (404, true)] {
        let f = Fixture::new();
        let tokens = f.tokens();
        let parent = DriveItemId::new("docs");
        let profile = f.tmp.path().join("profile");
        let (state, index) = Profile::initialize(&profile).unwrap();
        let mut intent =
            Intent::provider(&f.owner.id, "stream-mkdir", None, Some(&parent), "pending");
        intent.drive = "root".into();
        let op = state.enqueue(intent).unwrap();
        if lost {
            let op = state.bind(&op, &DriveItemId::new("assigned")).unwrap();
            state.dispatch(&op).unwrap();
            state
                .upload_failed(
                    &op,
                    ports::UploadFailure {
                        before_send: false,
                        rejected: false,
                        permanent: false,
                        delay: 0,
                    },
                )
                .unwrap();
            f.advance_upload_deadline();
        }
        let pending = state.pending(&f.owner.id).unwrap();
        drop((state, index));
        for pass in 0..2 {
            let (state, index) = Profile::open(&profile).unwrap();
            let grant = f.drive.reconnect();
            grant.parent_status.store(status, Ordering::Relaxed);
            let reads = grant.throttled_reads.clone();
            let drive = IndexedDrive::new(
                grant,
                index,
                f.owner.id.clone(),
                fakes::InMemoryAccounts::with([f.owner.clone()]),
            );
            let cache = fakes::InMemoryBlocks::default();
            let staged = fakes::InMemoryStaging::default();
            let mount = StreamState::new(StreamConfig::default());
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
            if pass == 0 {
                let first = client.upload_pending().await;
                assert_eq!(first.len(), 1);
                assert!(first[0].1.is_err());
            }
            for _ in 0..3 {
                assert!(
                    client.upload_pending().await.is_empty(),
                    "{status} lost={lost}"
                );
            }
            assert_eq!(reads.load(Ordering::Relaxed), usize::from(pass == 0));
            assert!(state.parent_ready(&f.owner.id, &parent).is_err());
            assert_eq!(state.pending(&f.owner.id).unwrap(), pending);
            assert!(f.drive.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn q02_stream_defers_stage_hashing_and_notifications_until_eligible() {
    private_volume!();
    use ports::{Intent, Journal, StagedFile, StagedTarget, StagingArea};
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::{
        IndexedDrive, StreamConfig, StreamState, StreamingDrive,
    };
    use std::sync::atomic::Ordering;
    for mode in ["delayed", "terminal", "project"] {
        let f = Fixture::new();
        let tokens = f.tokens();
        let parent = DriveItemId::new("docs");
        let (state, index) = Profile::initialize(&f.tmp.path().join("profile")).unwrap();
        let staged = fakes::InMemoryStaging::default();
        staged
            .create(&StagedFile {
                pending: true,
                editing: false,
                expected_parent: None,
                key: "pending".into(),
                name: "wait.bin".into(),
                target: StagedTarget::New {
                    parent: parent.clone(),
                },
                modified: std::time::SystemTime::now(),
            })
            .unwrap();
        staged.write_at("pending", 0, b"waiting").unwrap();
        let mut intent = Intent::provider(
            &f.owner.id,
            "stream-create",
            None,
            Some(&parent),
            "wait.bin",
        );
        intent.stage = Some("pending".into());
        intent.revision = "7:1".into();
        intent.digest = Some("digest".into());
        intent.drive = "root".into();
        let op = state
            .bind(
                &state.enqueue(intent).unwrap(),
                &DriveItemId::new("assigned"),
            )
            .unwrap();
        state.dispatch(&op).unwrap();
        state
            .upload_failed(
                &op,
                ports::UploadFailure {
                    before_send: false,
                    rejected: false,
                    permanent: mode == "terminal",
                    delay: 120,
                },
            )
            .unwrap();
        if mode != "delayed" {
            f.advance_upload_deadline();
        }
        if mode == "project" {
            state.throttle(&f.owner.id, 120, true).unwrap();
        }
        let before = state.pending(&f.owner.id).unwrap();
        let drive = IndexedDrive::new(
            f.drive.reconnect(),
            index,
            f.owner.id.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        let cache = fakes::InMemoryBlocks::default();
        let mount = StreamState::new(StreamConfig {
            new_file_quiet: std::time::Duration::ZERO,
            ..Default::default()
        });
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
        client.recover().unwrap();
        let initial = staged.2.load(Ordering::Relaxed);
        for _ in 0..3 {
            let results = client.poll_pending().await;
            if mode == "project" {
                assert!(
                    matches!(client.upload_pending().await.as_slice(), [(_,Err(revolution_drive_application::AppError::Drive(e)))] if e.deferred_request())
                );
            }
            assert_eq!(staged.2.load(Ordering::Relaxed), initial, "{mode}");
            assert!(results.is_empty(), "{mode}");
        }
        assert_eq!(state.pending(&f.owner.id).unwrap(), before);
        assert!(f.drive.requests().is_empty());
        assert_eq!(staged.read_at("pending", 0, 7).unwrap(), b"waiting");
    }
}

#[tokio::test]
async fn q02_stream_update_parent_read_is_charged_once_and_then_deferred() {
    private_volume!();
    use ports::{StagedFile, StagedTarget, StagingArea};
    use revolution_drive_application::streaming::{IndexedDrive, StreamState, StreamingDrive};
    use std::{sync::atomic::Ordering, time::SystemTime};
    let stamp = SystemTime::now();
    let f = Fixture::new();
    let staged = fakes::InMemoryStaging::default();
    let tokens = f.tokens();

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

    f.drive.parent_status.store(403, Ordering::Relaxed);
    let drive = IndexedDrive::new(
        f.drive,
        index,
        f.owner.id.clone(),
        fakes::InMemoryAccounts::with([f.owner.clone()]),
    );
    for pass in 0..3 {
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
        client.recover().unwrap();
        let outcomes = client.poll_pending().await;
        assert_eq!(outcomes.len(), usize::from(pass == 0));
        if pass == 0 {
            assert!(outcomes[0].1.is_err());
        }
        let status = state.uploads().unwrap().remove(0);
        assert!(status.terminal);
        assert_eq!(
            (status.writes, status.probes, status.operation.attempts),
            (0, 0, 1)
        );
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        assert_eq!(staged.read_at("edit", 0, 6).unwrap(), b"edited");
    }
}

#[tokio::test]
async fn up08_mirror_rechecks_the_source_after_the_last_receipt_request() {
    private_volume!();
    use std::sync::atomic::Ordering;
    for mode in ["mkdir", "create", "update", "same-metadata"] {
        let f = Fixture::new();
        f.pass().await;
        let path = if mode == "update" {
            f.mapped("sample")
        } else {
            f.root.join("pending")
        };
        if mode == "mkdir" {
            fs::create_dir(&path).unwrap();
        } else {
            fs::write(&path, "accepted").unwrap();
        }
        f.drive.lose_response.store(true, Ordering::Relaxed);
        let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert_eq!(r.failures.len(), 1);
        let before = f.state().items(&f.owner.id).unwrap();
        let original = f.state().uploads().unwrap().remove(0);
        let current = path.clone();
        let held = f.tmp.path().join("held");
        *f.drive.final_parent_read.lock().unwrap() = Some(Box::new(move || {
            if mode == "same-metadata" {
                let timestamp = fs::metadata(&current).unwrap().modified().unwrap();
                fs::write(&current, b"replaced").unwrap();
                fs::File::open(&current)
                    .unwrap()
                    .set_modified(timestamp)
                    .unwrap();
            } else {
                fs::rename(&current, held).unwrap();
                if mode == "mkdir" {
                    fs::create_dir(&current).unwrap();
                    fs::write(current.join("local"), "replaced").unwrap();
                } else {
                    fs::write(&current, "replaced").unwrap();
                }
            }
        }));
        f.advance_upload_deadline();
        f.pass().await;
        assert!(
            f.drive.final_parent_read.lock().unwrap().is_none(),
            "{mode}"
        );
        let bytes = if mode == "mkdir" {
            path.join("local")
        } else {
            path
        };
        assert_eq!(fs::read(bytes).unwrap(), b"replaced");
        assert_eq!(f.state().items(&f.owner.id).unwrap(), before, "{mode}");
        let pending = f.state().uploads().unwrap().remove(0);
        assert_eq!(pending.operation.id, original.operation.id);
        assert_eq!((pending.writes, pending.probes), (1, 1));
        assert_eq!(f.drive.requests().len(), 1);
    }
}

#[tokio::test]
async fn up08_direct_success_rechecks_content_after_the_final_parent_get() {
    private_volume!();
    for update in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        let before = f.state().items(&f.owner.id).unwrap();
        let path = if update {
            f.mapped("sample")
        } else {
            f.root.join("pending")
        };
        fs::write(&path, "accepted").unwrap();
        let current = path.clone();
        *f.drive.uploaded_parent_read.lock().unwrap() = Some(Box::new(move || {
            let timestamp = fs::metadata(&current).unwrap().modified().unwrap();
            fs::write(&current, b"replaced").unwrap();
            fs::File::open(&current)
                .unwrap()
                .set_modified(timestamp)
                .unwrap();
        }));
        let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"replaced");
        assert_eq!(r.failures.len(), 1);
        assert_eq!(f.state().items(&f.owner.id).unwrap(), before);
        let pending = f.state().uploads().unwrap().remove(0);
        let id = pending
            .operation
            .planned
            .as_ref()
            .or(pending.operation.intent.item.as_ref())
            .unwrap();
        assert_eq!(f.drive.raw(id.as_str()), b"accepted");
        assert_eq!((pending.writes, pending.probes), (1, 0));
        assert_eq!(pending.operation.phase, "uncertain");
        assert_eq!(f.drive.requests().len(), 1);
    }
}

#[tokio::test]
async fn rp01_stream_folder_success_finishes_a_large_batch() {
    private_volume!();
    use ports::{Intent, Journal};
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::{
        IndexedDrive, StreamConfig, StreamState, StreamingDrive,
    };
    let f = Fixture::new();
    let tokens = f.tokens();
    let cache = fakes::InMemoryBlocks::default();
    let parent = DriveItemId::new("docs");
    let profile = f.tmp.path().join("profile");
    let (state, index) = Profile::initialize(&profile).unwrap();
    let mut intent = Intent::provider(&f.owner.id, "stream-mkdir", None, Some(&parent), "folder");
    intent.drive = "root".into();
    state.enqueue(intent).unwrap();
    let marker = profile.join("installation.json");
    let read = || serde_json::from_slice::<serde_json::Value>(&fs::read(&marker).unwrap()).unwrap();
    let mut p = read();
    p["journal"]["policy"]["added"] = ((16u64 << 20) - 1).into();
    fs::write(&marker, serde_json::to_vec(&p).unwrap()).unwrap();
    let staged = fakes::InMemoryStaging::default();
    let grant = f.drive.reconnect();
    let batches = grant.id_batches.clone();
    let drive = IndexedDrive::new(
        grant,
        index,
        f.owner.id.clone(),
        fakes::InMemoryAccounts::with([f.owner.clone()]),
    );
    let mount = StreamState::new(StreamConfig {
        new_file_quiet: std::time::Duration::ZERO,
        ..Default::default()
    });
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
    client.recover().unwrap();
    assert!(client.poll_pending().await.is_empty());
    assert_eq!(*batches.lock().unwrap(), [1]);
    assert_eq!(f.drive.requests().len(), 1);
    assert!(state.pending(&f.owner.id).unwrap().is_empty());
    let final_state = read();
    let book = &final_state["journal"];
    assert_eq!(book["policy"]["finishing"], false);
    assert_eq!(book["policy"]["last"], book["cut"]["position"]);
    let count = || {
        fs::read_dir(profile.join("backups/technical"))
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "json"))
            .count()
    };
    assert_eq!(count(), 2);
    assert!(client.poll_pending().await.is_empty());
    assert_eq!(count(), 2);
    assert_eq!(f.drive.requests().len(), 1);
}

#[tokio::test]
async fn q01_stream_reopened_folders_and_files_share_one_eligible_batch() {
    private_volume!();
    use ports::{Intent, Journal, StagedFile, StagedTarget, StagingArea};
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::{
        IndexedDrive, StreamConfig, StreamState, StreamingDrive,
    };
    for folders in [5, 3] {
        let f = Fixture::new();
        let tokens = f.tokens();
        let cache = fakes::InMemoryBlocks::default();
        let parent = DriveItemId::new("docs");
        let profile = f.tmp.path().join("profile");
        let state = Profile::initialize(&profile).unwrap().0;
        let queue = |parent: &DriveItemId, name: &str| {
            let mut intent =
                Intent::provider(&f.owner.id, "stream-mkdir", None, Some(parent), name);
            intent.drive = "root".into();
            state.enqueue(intent).unwrap()
        };
        for n in 0..folders {
            queue(&parent, &format!("folder{n}"));
        }
        let fixed = DriveItemId::new("reserved");
        state.bind(&queue(&parent, "bound"), &fixed).unwrap();
        queue(&parent, "hold.revolution-drive-part");
        let other = DriveItemId::new("sub");
        queue(&other, "denied");
        let waiting = state
            .bind(&queue(&parent, "unknown"), &DriveItemId::new("uncertain"))
            .unwrap();
        state.dispatch(&waiting).unwrap();
        state.uncertain(&waiting).unwrap();
        drop(state);
        f.drive.set_capabilities(
            "sub",
            revolution_drive_domain::Capabilities {
                edit: false,
                ..Default::default()
            },
        );
        let staged = fakes::InMemoryStaging::default();
        for n in folders..5 {
            let key = format!("pending{n}");
            staged
                .create(&StagedFile {
                    pending: true,
                    editing: false,
                    expected_parent: None,
                    key: key.clone(),
                    name: format!("file{n}"),
                    target: StagedTarget::New {
                        parent: parent.clone(),
                    },
                    modified: std::time::SystemTime::now(),
                })
                .unwrap();
            staged.write_at(&key, 0, b"file").unwrap();
        }
        let (state, index) = Profile::open(&profile).unwrap();
        let grant = f.drive.reconnect();
        let batches = grant.id_batches.clone();
        let lists = grant.root_lists.clone();
        let drive = IndexedDrive::new(
            grant,
            index,
            f.owner.id.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        let mount = StreamState::new(StreamConfig {
            new_file_quiet: std::time::Duration::ZERO,
            ..Default::default()
        });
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
        client.recover().unwrap();
        client.upload_pending().await;
        assert_eq!(*batches.lock().unwrap(), [5]);
        assert_eq!(f.drive.requests().len(), 6);
        assert_eq!(lists.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(f.drive.find("docs", "bound").unwrap().id, fixed);
        assert!(staged.list().unwrap().is_empty());
        assert_eq!(state.pending(&f.owner.id).unwrap().len(), 3);
    }
}

#[tokio::test]
async fn q03_mirror_checks_each_receipt_without_enumerating_roots_per_file() {
    private_volume!();
    use std::sync::atomic::Ordering;
    for lost in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        let count = if lost { 1 } else { 5 };
        for n in 0..count {
            fs::write(f.root.join(format!("pending{n}")), b"exact").unwrap();
        }
        f.drive.lose_response.store(lost, Ordering::Relaxed);
        let lists = || f.drive.root_lists.load(Ordering::Relaxed);
        let getters = || f.drive.root_gets.load(Ordering::Relaxed);
        let before = lists();
        let reply = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert_eq!(reply.failures.len(), usize::from(lost));
        assert_eq!(
            lists() - before,
            1,
            "only the initial inventory may list roots"
        );
        assert!(getters() >= count);
        if lost {
            let before = lists();
            let targeted = getters();
            let children = f.drive.fresh_reads.load(Ordering::Relaxed);
            f.advance_upload_deadline();
            f.pass().await;
            assert_eq!(lists() - before, 1);
            assert!(getters() > targeted);
            assert_eq!(f.drive.fresh_reads.load(Ordering::Relaxed), children);
        }
        assert!(f.state().uploads().unwrap().is_empty());
        assert_eq!(f.drive.requests().len(), count);
        assert_eq!(*f.drive.id_batches.lock().unwrap(), [count]);
    }
}

#[tokio::test]
async fn incident_records_folder_before_enqueue_and_earlier_receipt() {
    private_volume!();
    use revolution_drive_adapter_sqlite::Profile;
    use std::collections::BTreeSet;
    let mut f = Fixture::new();
    for i in 1..75 {
        f.drive = f
            .drive
            .with_content("sub", &format!("child{i}"), &format!("extra{i}"), "bytes");
    }
    f.pass().await;
    fs::write(f.root.join("first.txt"), "original").unwrap();
    f.pass().await;
    let attempts = f.drive.requests();
    assert!(!attempts.is_empty());
    let saved = f.evidence("sub");
    let folder = f.mapped("sub");
    let state = f.state();
    let items = state.items(&f.owner.id).unwrap();
    let added = items
        .iter()
        .find(|i| i.path.ends_with("first.txt"))
        .unwrap();
    fs::remove_dir_all(&folder).unwrap();
    let result = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
        .execute_confirmed(&f.owner, &SyncOptions::default(), &[saved], &|_| {})
        .await;
    assert!(result.is_err());
    assert_eq!(f.drive.requests(), attempts);
    assert!(
        state
            .journal()
            .unwrap()
            .pending(&f.owner.id)
            .unwrap()
            .is_empty()
    );
    assert_eq!(state.items(&f.owner.id).unwrap(), items);
    assert_eq!(fs::read(f.root.join("first.txt")).unwrap(), b"original");
    drop(state);
    let root = f.tmp.path().join("profile");
    assert!(Profile::open(&root).is_err());
    let Some(revolution_drive_application::mass_changes::MassStatus::Alarm(counts)) =
        Profile::mass_status(&root, None)
    else {
        panic!()
    };
    assert_eq!(counts.categories[2], 75);
    let evidence = fs::read_to_string(root.join("mass-activity/1-0.data")).unwrap();
    let mut members = BTreeSet::new();
    let mut plans = BTreeSet::new();
    let mut confirmed = None;
    let mut addition = None;
    for line in evidence.lines() {
        let row: serde_json::Value = serde_json::from_str(line).unwrap();
        let event = &row["Observed"];
        if event["step"]["action"] == "trash" {
            assert_eq!(event["step"]["item"], "sub");
            assert!(event["member"].is_array());
            assert!(members.insert(event["identity"].as_str().unwrap().to_owned()));
            plans.insert(event["plan"].as_str().unwrap().to_owned());
        } else if event["step"]["action"] == "create" {
            assert_eq!(event["namespace"], "local");
            addition = event["plan"].as_str().map(str::to_owned);
        }
        let work = &row["Operation"];
        if work["result"] == added.id.as_str() {
            assert_eq!(work["outcome"], "Succeeded");
            assert!(confirmed.is_none());
            confirmed = work["plan"].as_str().map(str::to_owned);
        }
    }
    assert!(confirmed.is_some() && confirmed == addition);
    assert_eq!(plans.len(), 1);
    assert_eq!(members.len(), 75);
    assert!(members.contains("child"));
    for i in 1..75 {
        assert!(members.contains(&format!("child{i}")));
    }
}

// The session check runs after the provider has answered, before an
// IndexedDrive result can be published by the mounted filesystem.
type ResponseAction = Box<dyn Fn() -> bool + Send>;
#[derive(Default)]
struct StreamResponse(std::sync::Mutex<Option<ResponseAction>>);

impl Fixture {
    fn stream_tokens(
        &self,
        response: std::sync::Arc<StreamResponse>,
    ) -> TokenProvider<FakeAuth, InMemoryCredentials> {
        let mut auth = FakeAuth::scoped(self.owner.id.as_str());
        auth.session = Some(response);
        TokenProvider::new(
            auth,
            InMemoryCredentials::with_token(self.owner.id.as_str(), FakeAuth::REFRESH_TOKEN),
        )
    }
}

impl ports::Session for StreamResponse {
    fn check(
        &self,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), ports::PortError>> + Send + '_>> {
        Box::pin(async {
            let mut action = self.0.lock().unwrap();
            if action.as_ref().is_some_and(|run| run()) {
                *action = None;
            }
            Ok(())
        })
    }
}

fn stream_alarm(profile: &std::path::Path) {
    // Don't wait indefinitely for an observer if a future regression
    // starts holding the publication grant across a network response.
    for name in ["executing", "observe"] {
        fs::File::open(profile.join("locks").join(name))
            .unwrap()
            .try_lock()
            .unwrap();
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "mass_alarm_orders_stream_list"])
        .env("RD_STREAM_LIST_OBSERVER", "alarm")
        .current_dir(profile)
        .output()
        .unwrap();
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{output:?}"
    );
}

#[tokio::test]
async fn mass_alarm_orders_stream_list() {
    private_volume!();
    use ports::{Change, Journal, MassFile};
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::mass_changes::MassStatus;
    if std::env::var("RD_STREAM_LIST_OBSERVER").as_deref() == Ok("alarm") {
        let root = std::env::current_dir().unwrap();
        let other = Profile::open(&root).unwrap().0;
        let changes = (0..50)
            .map(|id| {
                (
                    MassFile::item("team", &DriveItemId::new(id.to_string())).unwrap(),
                    Change::Deletion,
                )
            })
            .collect::<Vec<_>>();
        assert!(
            other
                .observe(&revolution_drive_domain::AccountId::new("other"), &changes)
                .is_err()
        );
        let Some(MassStatus::Alarm(counts)) = Profile::mass_status(&root, None) else {
            panic!()
        };
        assert!(counts.categories[2] >= 50);
        return;
    }
    check_stream_listing(false).await;
}

#[tokio::test]
async fn mass_alarm_orders_stream_refresh() {
    private_volume!();
    check_stream_listing(true).await;
}

async fn check_stream_listing(background: bool) {
    use ports::{DriveIndex, Journal};
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::{
        IndexUpdate, IndexedDrive, ROOT, StreamConfig, StreamState, StreamingDrive,
    };
    use revolution_drive_domain::{ItemKind, local_name::google_doc_shortcut};
    use std::sync::{Arc, atomic::Ordering::SeqCst};

    let old = "https://example.invalid/a";
    let new = "https://example.invalid/longer";
    for alarm_first in [true, false] {
        let mut f = Fixture::new();
        f.drive = f.drive.with_item(
            "docs",
            "native",
            "Budget",
            ItemKind::GoogleDoc { url: old.into() },
        );
        let profile = f.tmp.path().join("profile");
        let (state, index) = Profile::initialize(&profile).unwrap();
        assert_eq!(index.status(&f.owner.id).unwrap(), None);
        let response = Arc::new(StreamResponse::default());
        let tokens = f.stream_tokens(response.clone());
        let remote = f.drive.reconnect();
        let fresh = remote.fresh_reads.clone();
        let lists = remote.children_calls.clone();
        let gets = [
            remote.item_calls.clone(),
            remote.download_calls.clone(),
            remote.range_calls.clone(),
        ];
        let mut accounts = fakes::InMemoryAccounts::with([f.owner.clone()]);
        let checks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = checks.clone();
        let root = profile.clone();
        accounts.before_change = Some(Box::new(move || {
            // Alias writes must be inside the grant, not just preceded by a check.
            for lock in ["observe", "executing"] {
                let file = fs::File::open(root.join("locks").join(lock)).unwrap();
                assert!(matches!(
                    file.try_lock(),
                    Err(std::fs::TryLockError::WouldBlock)
                ));
            }
            seen.fetch_add(1, SeqCst);
        }));
        let drive = IndexedDrive::new(remote, index, f.owner.id.clone(), accounts);
        let cache = fakes::InMemoryBlocks::default();
        let staged = fakes::InMemoryStaging::default();
        let mount = StreamState::new(StreamConfig {
            listing_ttl: std::time::Duration::ZERO,
            ..Default::default()
        });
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
        let my = client
            .lookup(ROOT, "My Drive")
            .await
            .unwrap()
            .unwrap()
            .attr
            .id;
        let docs = client.lookup(my, "Docs").await.unwrap().unwrap().attr.id;
        let listing = client.list(docs).await.unwrap();
        let doc = listing.iter().find(|e| e.name == "Budget.html").unwrap();
        let node = doc.attr.id;
        let html = |url| google_doc_shortcut("Budget", url).into_bytes();
        assert_eq!(client.read(node, 0, 4096).await.unwrap(), html(old));
        let folder = DriveItemId::new("docs");
        let aliases = drive.local_names(&folder).unwrap();
        assert_eq!(aliases[&DriveItemId::new("native")], doc.name);
        let before = fresh.load(SeqCst);
        assert_eq!(checks.load(SeqCst), 2);
        assert_eq!(lists.load(SeqCst), before);
        let change = || {
            mount.index_changed(&IndexUpdate {
                folders: vec![folder.clone()],
                ..Default::default()
            })
        };
        let prior = f.drive.find("docs", "Budget").unwrap();
        f.drive
            .set_kind("native", ItemKind::GoogleDoc { url: new.into() });
        let mut expected = prior;
        expected.kind = ItemKind::GoogleDoc { url: new.into() };
        assert_eq!(f.drive.find("docs", "Budget").unwrap(), expected);
        if alarm_first {
            let root = profile.clone();
            let requests = fresh.clone();
            *response.0.lock().unwrap() = Some(Box::new(move || {
                assert_eq!(requests.load(SeqCst), before + 1);
                stream_alarm(&root);
                true
            }));
        }
        let published = if background {
            assert_eq!(client.list(docs).await.unwrap(), listing);
            client.refresh_next().await
        } else {
            change();
            client.list(docs).await.is_ok()
        };
        assert!(response.0.lock().unwrap().is_none());
        assert_eq!(fresh.load(SeqCst), before + 1);
        let bytes = html(if alarm_first { old } else { new });
        assert_eq!(client.read(node, 0, 4096).await.unwrap(), bytes);
        assert_eq!(published, !alarm_first);
        if !alarm_first {
            assert!(!state.stop_transfer());
            stream_alarm(&profile);
        }
        assert!(state.stop_transfer());
        let mut attr = doc.attr.clone();
        attr.size = bytes.len() as u64;
        assert_eq!(client.attr(node), Some(attr.clone()));
        if background || published {
            let mut visible = listing.clone();
            visible.iter_mut().find(|e| e.attr.id == node).unwrap().attr = attr.clone();
            assert_eq!(client.list(docs).await.unwrap(), visible);
        }
        assert_eq!(drive.local_names(&folder).unwrap(), aliases);
        assert_eq!(client.read(node, 0, 4096).await.unwrap(), bytes);
        assert_eq!(lists.load(SeqCst), before + 1);
        // An already active hold must also refuse the next request
        // without fetching a third version, even from a permissive fake.
        f.drive.set_kind(
            "native",
            ItemKind::GoogleDoc {
                url: "https://example.invalid/third".into(),
            },
        );
        if background {
            assert!(!client.refresh_next().await);
        } else {
            change();
            assert!(client.list(docs).await.is_err());
        }
        assert_eq!(client.attr(node), Some(attr));
        assert_eq!(client.read(node, 0, 4096).await.unwrap(), bytes);
        assert_eq!(drive.local_names(&folder).unwrap(), aliases);
        assert_eq!(fresh.load(SeqCst), before + 1);
        assert_eq!(lists.load(SeqCst), before + 1);
        assert_eq!(gets.map(|n| n.load(SeqCst)), [0; 3]);
        assert_eq!(checks.load(SeqCst), 2);
        assert!(f.drive.requests().is_empty());
        assert!(drive.known_children(&folder).is_none());
    }
}

#[tokio::test]
async fn mass_alarm_preserves_stream_trash_view() {
    private_volume!();
    use ports::Journal;
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::{
        IndexedDrive, ROOT, StreamState, StreamingDrive,
    };
    use revolution_drive_domain::ItemKind;
    use std::sync::Arc;
    for restore in [true, false] {
        let mut f = Fixture::new();
        f.drive = f.drive.with_item(
            "docs",
            "native",
            "Budget",
            ItemKind::GoogleDoc {
                url: "https://example.invalid/budget".into(),
            },
        );
        let profile = f.tmp.path().join("profile");
        let (state, index) = Profile::initialize(&profile).unwrap();
        let response = Arc::new(StreamResponse::default());
        let tokens = f.stream_tokens(response.clone());
        let drive = IndexedDrive::new(
            f.drive.reconnect(),
            index,
            f.owner.id.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        let cache = fakes::InMemoryBlocks::default();
        let staged = fakes::InMemoryStaging::default();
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
        let my = client
            .lookup(ROOT, "My Drive")
            .await
            .unwrap()
            .unwrap()
            .attr
            .id;
        let docs = client.lookup(my, "Docs").await.unwrap().unwrap().attr.id;
        let name = "Budget.html";
        let node = client.lookup(docs, name).await.unwrap().unwrap().attr.id;
        let bin = client.mkdir(ROOT, ".Trash-1000").await.unwrap().attr.id;
        let files = client.mkdir(bin, "files").await.unwrap().attr.id;
        let info = client.mkdir(bin, "info").await.unwrap().attr.id;
        let note = client.create(info, "note").await.unwrap().attr.id;
        client.write(note, 0, b"original").unwrap();
        let mut expected = vec![("A".to_owned(), "trash", "native".to_owned())];
        let (from, to) = if restore {
            client.rename(docs, name, files, name).await.unwrap();
            expected.push(("A".to_owned(), "restore", "native".to_owned()));
            (files, docs)
        } else {
            (docs, files)
        };
        let prior = client.attr(node).unwrap();
        let bytes = client.read(node, 0, 4096).await.unwrap();
        assert_eq!(bytes.is_empty(), restore);
        let entries = client.list(files).await.unwrap();
        let log = f.drive.mutation_log();
        let count = expected.len();
        *response.0.lock().unwrap() = Some(Box::new(move || {
            // IndexedDrive checks the session again after the receipt.
            if log().len() != count {
                return false;
            }
            stream_alarm(&profile);
            true
        }));
        let result = client.rename(from, name, to, name).await;
        assert!(response.0.lock().unwrap().is_none());
        assert!(state.stop_transfer());
        assert_eq!(f.drive.has("native"), restore);
        assert_eq!(f.drive.requests(), expected);
        assert_eq!(client.read(node, 0, 4096).await.unwrap(), bytes);
        assert_eq!(client.attr(node), Some(prior));
        assert_eq!(client.list(files).await.unwrap(), entries);
        if !restore {
            assert_eq!(
                client.lookup(docs, name).await.unwrap().unwrap().attr.id,
                node
            );
        }
        assert!(result.is_err());
        assert!(client.write(note, 0, b"bad").is_err());
        assert!(client.set_len(note, 0).await.is_err());
        assert!(client.rename(info, "note", info, "other").await.is_err());
        assert!(client.unlink(info, "note").await.is_err());
        assert!(client.create(info, "new").await.is_err());
        assert_eq!(client.read(note, 0, 4096).await.unwrap(), b"original");
        assert_eq!(
            client.lookup(info, "note").await.unwrap().unwrap().attr.id,
            note
        );
        assert_eq!(f.drive.requests(), expected);
    }
}

#[tokio::test]
async fn mass_alarm_preserves_both_stream_stages() {
    private_volume!();
    use ports::StagingArea;
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::{
        IndexedDrive, ROOT, StreamState, StreamingDrive,
    };
    let f = Fixture::new();
    let profile = f.tmp.path().join("profile");
    let (_state, index) = Profile::initialize(&profile).unwrap();
    let drive = IndexedDrive::new(
        f.drive.reconnect(),
        index,
        f.owner.id.clone(),
        fakes::InMemoryAccounts::with([f.owner.clone()]),
    );
    let tokens = f.tokens();
    let cache = fakes::InMemoryBlocks::default();
    let staged = fakes::InMemoryStaging::default();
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
    let my = client
        .lookup(ROOT, "My Drive")
        .await
        .unwrap()
        .unwrap()
        .attr
        .id;
    let docs = client.lookup(my, "Docs").await.unwrap().unwrap().attr.id;
    let original = client
        .lookup(docs, "résumé.txt")
        .await
        .unwrap()
        .unwrap()
        .attr
        .id;
    client.open_write(original, false).await.unwrap();
    let edit = client.create(docs, "new.txt").await.unwrap().attr.id;
    client.write(edit, 0, b"edited").unwrap();
    let entries = client.list(docs).await.unwrap();
    assert_eq!(client.read(original, 0, 20).await.unwrap(), b"first");
    assert_eq!(client.read(edit, 0, 20).await.unwrap(), b"edited");
    let mut before = staged.snapshot();
    before.sort_by_key(|s| s.key.clone());
    assert_eq!(before.len(), 2);
    assert_eq!(before.iter().filter(|s| s.pending).count(), 1);
    let pending = staged.list().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].name, "new.txt");
    assert!(before.contains(&pending[0]));
    stream_alarm(&profile);
    assert!(
        client
            .rename(docs, "new.txt", docs, "résumé.txt")
            .await
            .is_err()
    );
    assert_eq!(staged.list().unwrap(), pending);
    let mut after = staged.snapshot();
    after.sort_by_key(|s| s.key.clone());
    assert_eq!(after, before);
    assert_eq!(client.list(docs).await.unwrap(), entries);
    assert_eq!(client.read(original, 0, 20).await.unwrap(), b"first");
    assert_eq!(client.read(edit, 0, 20).await.unwrap(), b"edited");
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn mass_alarm_keeps_replaced_handle_filtered() {
    private_volume!();
    use ports::Journal;
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::{
        IndexedDrive, ROOT, StreamState, StreamingDrive,
    };
    use revolution_drive_domain::{
        ItemKind,
        local_name::{TemporaryFiles, google_doc_shortcut},
    };
    use std::sync::atomic::Ordering::SeqCst;

    let mut f = Fixture::new();
    for title in ["Source", "Budget"] {
        f.drive = f.drive.with_item(
            "docs",
            title,
            title,
            ItemKind::GoogleDoc {
                url: format!("https://example.invalid/{title}"),
            },
        );
    }
    let (state, index) = Profile::initialize(&f.tmp.path().join("profile")).unwrap();
    let remote = f.drive.reconnect();
    let gets = remote.item_calls.clone();
    let lists = remote.children_calls.clone();
    let drive = IndexedDrive::new(
        remote,
        index,
        f.owner.id.clone(),
        fakes::InMemoryAccounts::with([f.owner.clone()]),
    );
    let tokens = f.tokens();
    let cache = fakes::InMemoryBlocks::default();
    let staged = fakes::InMemoryStaging::default();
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
    let my = client
        .lookup(ROOT, "My Drive")
        .await
        .unwrap()
        .unwrap()
        .attr
        .id;
    let docs = client.lookup(my, "Docs").await.unwrap().unwrap().attr.id;
    let entry = client.lookup(docs, "Budget.html").await.unwrap().unwrap();
    let node = entry.attr.id;
    let bytes = google_doc_shortcut("Budget", "https://example.invalid/Budget").into_bytes();
    assert_eq!(client.read(node, 0, 4096).await.unwrap(), bytes);
    let folder = DriveItemId::new("docs");
    let aliases = drive.local_names(&folder).unwrap();
    let entries = client.list(docs).await.unwrap();
    state.observe(&f.owner.id, &earlier_deletions(49)).unwrap();
    assert!(
        client
            .rename(docs, "Source.html", docs, "Budget.html")
            .await
            .is_err()
    );
    assert!(state.stop_transfer());
    assert!(state.pending(&f.owner.id).unwrap().is_empty());
    assert!(f.drive.requests().is_empty());
    let before = (gets.load(SeqCst), lists.load(SeqCst));
    assert_eq!(client.list(docs).await.unwrap(), entries);
    let settings = f.settings.load().unwrap();
    for pattern in ["Budget", "Budget.html"] {
        assert_eq!(client.read(node, 0, 4096).await.unwrap(), bytes);
        let mut filtered = settings.clone();
        filtered.temporary = TemporaryFiles::new(false, vec![pattern.to_owned()]).unwrap();
        f.settings.save(&filtered).unwrap();
        assert!(client.read(node, 0, 4096).await.is_err());
        assert!(client.lookup(docs, "Budget.html").await.unwrap().is_none());
        f.settings.save(&settings).unwrap();
    }
    assert_eq!(client.read(node, 0, 4096).await.unwrap(), bytes);
    assert_eq!(client.attr(node), Some(entry.attr));
    assert_eq!(drive.local_names(&folder).unwrap(), aliases);
    assert_eq!((gets.load(SeqCst), lists.load(SeqCst)), before);
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn stream_listing_rechecks_its_own_generation() {
    private_volume!();
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::{
        IndexUpdate, IndexedDrive, ROOT, StreamConfig, StreamState, StreamingDrive,
    };
    use revolution_drive_domain::{ItemKind, local_name::google_doc_shortcut};
    use std::sync::{Arc, atomic::Ordering::SeqCst};

    for (background, event) in [false, true]
        .into_iter()
        .flat_map(|b| ["same", "rebuild", "other"].map(|e| (b, e)))
    {
        let old = "https://example.invalid/a";
        let stale = "https://example.invalid/delayed";
        let latest = "https://example.invalid/current";
        let mut f = Fixture::new();
        let kind = |url: &str| ItemKind::GoogleDoc {
            url: url.to_owned(),
        };
        let html = |url| google_doc_shortcut("Budget", url).into_bytes();
        f.drive = f.drive.with_item("docs", "native", "Budget", kind(old));
        let (_state, index) = Profile::initialize(&f.tmp.path().join("profile")).unwrap();
        let remote = f.drive.reconnect();
        let lists = remote.children_calls.clone();
        let drive = IndexedDrive::new(
            remote,
            index,
            f.owner.id.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        let response = Arc::new(StreamResponse::default());
        let tokens = f.stream_tokens(response.clone());
        let cache = fakes::InMemoryBlocks::default();
        let staged = fakes::InMemoryStaging::default();
        let mount = Arc::new(StreamState::new(StreamConfig {
            listing_ttl: std::time::Duration::ZERO,
            ..Default::default()
        }));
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
        let my = client
            .lookup(ROOT, "My Drive")
            .await
            .unwrap()
            .unwrap()
            .attr
            .id;
        let docs = client.lookup(my, "Docs").await.unwrap().unwrap().attr.id;
        let entries = client.list(docs).await.unwrap();
        let entry = entries.iter().find(|e| e.name == "Budget.html").unwrap();
        let node = entry.attr.id;
        let folder = DriveItemId::new("docs");
        let aliases = drive.local_names(&folder).unwrap();
        let change = IndexUpdate {
            folders: vec![folder.clone()],
            ..Default::default()
        };
        if background {
            assert_eq!(client.list(docs).await.unwrap(), entries);
        } else {
            mount.index_changed(&change);
        }
        let before = lists.load(SeqCst);
        let directory = mount.clone();
        let calls = lists.clone();
        let peer = f.drive.reconnect();
        f.drive.set_kind("native", kind(stale));
        *response.0.lock().unwrap() = Some(Box::new(move || {
            assert_eq!(calls.load(SeqCst), before + 1);
            peer.set_kind(
                "native",
                ItemKind::GoogleDoc {
                    url: latest.to_owned(),
                },
            );
            directory.index_changed(&IndexUpdate {
                rebuilt: event == "rebuild",
                folders: vec![DriveItemId::new(if event == "other" {
                    "root"
                } else {
                    "docs"
                })],
                ..Default::default()
            });
            true
        }));
        let independent = event == "other";
        if background {
            assert!(client.refresh_next().await);
        } else {
            assert_eq!(client.list(docs).await.is_ok(), independent);
        }
        assert!(response.0.lock().unwrap().is_none());
        let expected = html(if independent { stale } else { old });
        assert_eq!(client.read(node, 0, 4096).await.unwrap(), expected);
        let mut attr = entry.attr.clone();
        attr.size = expected.len() as u64;
        assert_eq!(client.attr(node), Some(attr));
        assert_eq!(drive.local_names(&folder).unwrap(), aliases);
        assert_eq!(lists.load(SeqCst), before + 1);
        if independent {
            mount.index_changed(&change);
        }
        let current = client.lookup(docs, "Budget.html").await.unwrap().unwrap();
        assert_eq!(current.attr.id, node);
        assert_eq!(client.read(node, 0, 4096).await.unwrap(), html(latest));
        assert_eq!(lists.load(SeqCst), before + 2);
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn mass_alarm_retains_unsent_stream_bytes_and_vetoes_edits() {
    private_volume!();
    use ports::{Change, Journal, MassFile, StagingArea};
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::{
        IndexedDrive, ROOT, StreamState, StreamingDrive,
    };
    let f = Fixture::new();
    let tokens = f.tokens();
    let cache = fakes::InMemoryBlocks::default();
    let staged = fakes::InMemoryStaging::default();
    let profile = f.tmp.path().join("profile");
    let (state, index) = Profile::initialize(&profile).unwrap();
    let drive = IndexedDrive::new(
        f.drive.reconnect(),
        index,
        f.owner.id.clone(),
        fakes::InMemoryAccounts::with([f.owner.clone()]),
    );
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
    let my = client
        .lookup(ROOT, "My Drive")
        .await
        .unwrap()
        .unwrap()
        .attr
        .id;
    let docs = client.lookup(my, "Docs").await.unwrap().unwrap().attr.id;
    let node = client.create(docs, "urgent.txt").await.unwrap().attr.id;
    assert_eq!(client.write(node, 0, b"unsent").unwrap(), 6);
    let sibling = Profile::open(&profile).unwrap().1;
    let original = staged.list().unwrap().pop().unwrap();
    let alarm = (0..50)
        .map(|id| {
            (
                MassFile::item("shared", &DriveItemId::new(id.to_string())).unwrap(),
                Change::Deletion,
            )
        })
        .collect::<Vec<_>>();
    assert!(
        state
            .observe(&revolution_drive_domain::AccountId::new("other"), &alarm)
            .is_err()
    );
    assert!(state.stop_transfer());
    assert!(client.write(node, 0, b"bad").is_err());
    assert!(client.set_len(node, 1).await.is_err());
    assert!(client.create(docs, "extra.txt").await.is_err());
    let _ = client.poll_pending().await;
    let back = IndexedDrive::new(
        f.drive.reconnect(),
        sibling,
        f.owner.id.clone(),
        fakes::InMemoryAccounts::with([f.owner.clone()]),
    );
    let mounted = StreamState::new(revolution_drive_application::streaming::StreamConfig {
        new_file_quiet: std::time::Duration::ZERO,
        ..Default::default()
    });
    let reconnected = StreamingDrive::new(
        &tokens,
        &back,
        &cache,
        &f.settings,
        &staged,
        &mounted,
        &f.owner,
        "copy".into(),
    );
    assert_eq!(reconnected.recover().unwrap(), 1);
    let _ = reconnected.poll_pending().await;
    assert!(state.pending(&f.owner.id).unwrap().is_empty());
    assert_eq!(staged.read_at(&original.key, 0, 6).unwrap(), b"unsent");
    assert_eq!(staged.list().unwrap(), [original]);
    assert!(f.drive.requests().is_empty());
    assert!(Profile::open(&profile).is_err());
}

#[tokio::test]
async fn stream_alarm_keeps_one_manifest_and_all_nested_members() {
    private_volume!();
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::IndexedDrive;
    use std::collections::{BTreeMap, BTreeSet};
    let mut f = Fixture::new();
    let mut expected = BTreeMap::from([("child".to_owned(), "sub"), ("sample".to_owned(), "docs")]);
    for i in 0..4998 {
        let id = format!("{i:032}");
        let parent = if i % 2 == 0 { "docs" } else { "sub" };
        f.drive = f.drive.with_content(parent, &id, &id, "known");
        expected.insert(id, parent);
    }
    let profile = f.tmp.path().join("profile");
    let (state, index) = Profile::initialize(&profile).unwrap();
    let token = f.tokens().access_token(&f.owner).await.unwrap();
    let folder = f
        .drive
        .item(&token, &DriveItemId::new("docs"))
        .await
        .unwrap();
    let log = f.drive.mutation_log();
    let drive = IndexedDrive::new(
        f.drive,
        index,
        f.owner.id.clone(),
        fakes::InMemoryAccounts::with([f.owner.clone()]),
    );
    assert!(
        drive
            .trash_observed(
                &token,
                &folder,
                &DriveItemId::new("root"),
                ports::TrashScope::Tree
            )
            .await
            .is_err()
    );
    assert!(log().is_empty());
    assert!(
        state
            .journal()
            .unwrap()
            .pending(&f.owner.id)
            .unwrap()
            .is_empty()
    );
    drop((state, drive));
    assert!(Profile::open(&profile).is_err());
    let Some(revolution_drive_application::mass_changes::MassStatus::Alarm(counts)) =
        Profile::mass_status(&profile, None)
    else {
        panic!()
    };
    assert_eq!(counts.by_rule, [5000, 0, 5000, 0, 0]);
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(profile.join("installation.json")).unwrap()).unwrap();
    assert_eq!(record["activity"]["folders"], 2);
    assert_eq!(record["activity"]["revision"], 1);
    let stream = fs::read_to_string(profile.join("mass-activity/1-0.data")).unwrap();
    assert!(stream.len() > 1 << 20 && stream.len() < 16 << 20);
    let mut tree = String::new();
    let mut plans = BTreeSet::new();
    let mut got = BTreeMap::new();
    for line in stream.lines() {
        let row: serde_json::Value = serde_json::from_str(line).unwrap();
        if let Some(t) = row.get("Tree") {
            plans.insert(t["plan"].as_str().unwrap().to_owned());
            tree.push_str(t["ids"].as_str().unwrap());
        } else {
            let e = &row["Observed"];
            assert_eq!(e["step"]["action"], "stream-trash");
            assert_eq!(e["step"]["item"], "docs");
            assert_eq!(e["drive"], "root");
            assert_eq!(e["account"], f.owner.id.as_str());
            assert!(
                e["step"]["source"]
                    .as_str()
                    .unwrap()
                    .contains("tree-sha256/")
            );
            assert!(e["member"][1].as_str().is_some_and(|s| !s.is_empty()));
            plans.insert(e["plan"].as_str().unwrap().to_owned());
            assert!(
                got.insert(
                    e["identity"].as_str().unwrap().to_owned(),
                    e["folder"].as_str().unwrap().to_owned()
                )
                .is_none()
            );
        }
    }
    assert_eq!(plans.len(), 1);
    assert_eq!(got.len(), expected.len());
    for (id, folder) in &expected {
        assert_eq!(&got[id], folder);
    }
    let mut manifest = expected.into_keys().collect::<BTreeSet<_>>();
    manifest.extend(["docs".to_owned(), "sub".to_owned()]);
    assert_eq!(
        tree,
        format!(
            "tree\n{}",
            manifest.into_iter().collect::<Vec<_>>().join("\n")
        )
    );
}

#[tokio::test]
async fn late_stream_move_updates_only_the_frozen_incident_once() {
    private_volume!();
    use ports::{Change, Journal, MassFile};
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::IndexedDrive;
    for lost in [false, true] {
        let mut f = Fixture::new();
        let reply = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let root = f.tmp.path().join("profile");
        let (state, index) = Profile::initialize(&root).unwrap();
        let account = &f.owner.id;
        let token = f.tokens().access_token(&f.owner).await.unwrap();
        let prior = f.drive.find("docs", "résumé.txt").unwrap();
        let parent = DriveItemId::new("docs");
        let peer = f.drive.reconnect();
        f.drive.move_reply = Some(reply.clone());
        f.drive
            .lose_response
            .store(lost, std::sync::atomic::Ordering::Release);
        let drive = IndexedDrive::new(
            f.drive,
            index,
            account.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        let snapshot = || {
            serde_json::from_slice::<serde_json::Value>(
                &fs::read(root.join("installation.json")).unwrap(),
            )
            .unwrap()
        };
        let work = || {
            let rows = fs::read_to_string(root.join("mass-activity/1-0.data")).unwrap();
            let ops = rows
                .lines()
                .filter_map(|line| {
                    serde_json::from_str::<serde_json::Value>(line)
                        .unwrap()
                        .get("Operation")
                        .cloned()
                })
                .collect::<Vec<_>>();
            assert_eq!(ops.len(), 1);
            ops[0].clone()
        };
        let alarm = async {
            reply.wait().await;
            assert_eq!(peer.requests().len(), 1);
            let files = (0..50)
                .map(|i| {
                    (
                        MassFile::item("d", &DriveItemId::new(format!("item{i}"))).unwrap(),
                        Change::Deletion,
                    )
                })
                .collect::<Vec<_>>();
            assert!(
                state
                    .observe(&revolution_drive_domain::AccountId::new("other"), &files)
                    .is_err()
            );
            let active = state.pending(account).unwrap().remove(0);
            let mut original = active.clone();
            original.attempts -= 1;
            original.phase = "queued".into();
            let before = snapshot();
            assert_eq!(before["activity"]["revision"], 1);
            assert_eq!(work()["outcome"], "InFlight");
            let mut wrong = peer.find("docs", "after").unwrap();
            wrong.name = "unrelated".into();
            assert!(state.confirm_provider(&original, &wrong).is_err());
            wrong.name = "after".into();
            wrong.kind = revolution_drive_domain::ItemKind::File {
                size: 5,
                md5: Some("different-version".into()),
            };
            assert!(state.confirm_provider(&original, &wrong).is_err());
            assert_eq!(snapshot(), before);
            reply.wait().await;
            (before, active, original)
        };
        let (done, (before, active, original)) =
            tokio::time::timeout(std::time::Duration::from_secs(30), async {
                tokio::join!(
                    drive.move_observed(&token, &prior, &parent, &parent, "after"),
                    alarm
                )
            })
            .await
            .unwrap();
        assert!(done.is_err());
        let after = snapshot();
        assert_eq!(after["mass_summary"], before["mass_summary"]);
        assert_eq!(after["incident"], before["incident"]);
        assert_eq!(after["activity"]["revision"], 2);
        let evidence = work();
        assert_eq!(evidence["id"], active.id);
        assert_eq!(evidence["attempt"], 1);
        assert_eq!(evidence["at_alarm"], "InFlight");
        if lost {
            assert_eq!(evidence["outcome"], "Uncertain");
            assert!(evidence["result"].is_null());
            assert!(state.uncertain(&original).is_err());
        } else {
            assert_eq!(evidence["outcome"], "Succeeded");
            assert_eq!(evidence["result"], prior.id.as_str());
            assert!(
                evidence["result_version"]
                    .as_str()
                    .unwrap()
                    .contains("after")
            );
            assert!(
                state
                    .confirm_provider(&original, &peer.find("docs", "after").unwrap())
                    .is_err()
            );
        }
        assert_eq!(snapshot(), after);
        assert_eq!(state.pending(account).unwrap(), [active]);
        assert!(state.dispatch(&original).is_err());
        assert_eq!(peer.requests().len(), 1);
        drop((drive, state));
        assert!(Profile::open(&root).is_err());
        assert_eq!(snapshot(), after);
        assert_eq!(work(), evidence);
        assert_eq!(peer.requests().len(), 1);
    }
}

fn earlier_deletions(n: usize) -> Vec<(ports::MassFile, ports::Change)> {
    (0..n)
        .map(|i| {
            (
                ports::MassFile::item("root", &DriveItemId::new(format!("earlier{i}"))).unwrap(),
                ports::Change::Deletion,
            )
        })
        .collect()
}

fn operation_evidence(f: &Fixture, action: &str) -> Vec<serde_json::Value> {
    fs::read_to_string(f.tmp.path().join("profile/mass-activity/1-0.data"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter_map(|row| row.get("Operation").cloned())
        .filter(|op| op["step"]["action"] == action)
        .collect()
}

#[tokio::test]
async fn mass_cross_drive_replacement_shares_a_plan_and_result() {
    private_volume!();
    use ports::Journal;
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::IndexedDrive;
    for phase in ["blocked", "success", "interrupted"] {
        let mut f = Fixture::new();
        f.drive = f
            .drive
            .with_folder("none", "shared", "Team")
            .with_folder("shared", "dest", "Docs")
            .with_content("dest", "other", "second", "other bytes");
        f.drive.add_shared_drive("shared", "Team");
        f.drive.set_parents("shared", &[]);
        let account = &f.owner.id;
        let token = f.tokens().access_token(&f.owner).await.unwrap();
        let from = DriveItemId::new("docs");
        let to = DriveItemId::new("dest");
        let a = f.drive.find("docs", "résumé.txt").unwrap();
        let b = f.drive.find("dest", "second").unwrap();
        let path = f.tmp.path().join("profile");
        let (state, index) = Profile::initialize(&path).unwrap();
        let peer = f.drive.reconnect();
        peer.lose_response
            .store(phase == "interrupted", std::sync::atomic::Ordering::Release);
        let drive = IndexedDrive::new(
            peer,
            index,
            account.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        );
        if phase == "blocked" {
            state.observe(account, &earlier_deletions(49)).unwrap();
        }
        let result = drive
            .replace_observed(&token, &a, &from, &to, &b.name, &b)
            .await;
        assert_eq!(result.is_ok(), phase == "success");
        let mut expected = Vec::new();
        if phase != "blocked" {
            expected.push(("A".to_owned(), "trash", "other".to_owned()));
            if phase == "success" {
                expected.push(("A".into(), "move", "sample".into()));
                assert_eq!(f.drive.find("dest", "second").unwrap().id, a.id);
            } else {
                assert_eq!(f.drive.find("docs", &a.name).unwrap(), a);
                assert!(!f.drive.has("other"));
            }
            assert!(state.observe(account, &earlier_deletions(49)).is_err());
        } else {
            assert_eq!(f.drive.find("dest", "second").unwrap(), b);
        }
        assert_eq!(
            state.pending(account).unwrap().len(),
            usize::from(phase == "interrupted")
        );
        assert!(
            drive
                .replace_observed(&token, &a, &from, &to, &b.name, &b)
                .await
                .is_err()
        );
        drop((drive, state));
        assert!(Profile::open(&path).is_err());
        assert_eq!(f.drive.requests(), expected);
        assert_eq!(observed_counts(&f).by_rule, [51, 0, 50, 1, 1]);
        let members: Vec<_> = discoveries(&f)
            .into_iter()
            .filter(|e| e["step"]["action"] == "stream-replace")
            .collect();
        assert_eq!(members.len(), 2);
        let plan = &members[0]["plan"];
        assert!(plan.is_string());
        for (id, root, folder, name) in [
            ("sample", "root", "docs", &a.name),
            ("other", "shared", "dest", &b.name),
        ] {
            let member = members.iter().find(|e| e["identity"] == id).unwrap();
            assert_eq!(member["drive"], root);
            assert_eq!(member["folder"], folder);
            assert_eq!(member["member"][0], name.as_str());
            assert!(member["member"][1].as_str().unwrap().contains("/moved-1/"));
            assert_eq!(member["plan"], *plan);
        }
        let ops = operation_evidence(&f, "stream-replace");
        if phase == "blocked" {
            assert!(ops.is_empty());
            continue;
        }
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0]["drive"], "root");
        assert_eq!(ops[0]["plan"], *plan);
        assert_eq!(ops[0]["attempt"], 1);
        if phase == "success" {
            assert_eq!(ops[0]["outcome"], "Succeeded");
            assert_eq!(ops[0]["result"], "sample");
        } else {
            assert_eq!(ops[0]["outcome"], "Uncertain");
            assert!(ops[0]["result"].is_null());
        }
    }
}

#[tokio::test]
async fn mass_folder_shortcut_link_alone_changes_the_observed_plan() {
    private_volume!();
    use ports::{Intent, Journal};
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::streaming::IndexedDrive;
    use revolution_drive_domain::ItemKind;
    let f = Fixture::new();
    let account = &f.owner.id;
    let path = f.tmp.path().join("profile");
    let (state, index) = Profile::initialize(&path).unwrap();
    let token = f.tokens().access_token(&f.owner).await.unwrap();
    let parent = DriveItemId::new("root");
    let item = DriveItemId::new("native");
    let folder_id = DriveItemId::new("folder");
    let provider = |suffix: &str| {
        FakeDrive::new(f.owner.clone())
            .with_account_guard()
            .with_folder("root", "folder", "Folder")
            .with_item(
                "folder",
                "native",
                "Document",
                ItemKind::GoogleDoc {
                    url: format!("https://example.invalid/fixture-{suffix}"),
                },
            )
    };
    let first = provider("one");
    let second = provider("two");
    let folder = first.find("root", "Folder").unwrap();
    assert_eq!(second.find("root", "Folder").unwrap(), folder);
    let mut child = first.find("folder", "Document").unwrap();
    let changed = second.find("folder", "Document").unwrap();
    assert_ne!(child.kind, changed.kind);
    child.kind = changed.kind.clone();
    assert_eq!(child, changed);
    let indexed = |drive, index| {
        IndexedDrive::new(
            drive,
            index,
            account.clone(),
            fakes::InMemoryAccounts::with([f.owner.clone()]),
        )
    };
    // An independent local preservation claim prevents the first enqueue.
    let blocker = state
        .enqueue(Intent::provider(
            account,
            "remove-local",
            Some(&item),
            Some(&folder_id),
            "",
        ))
        .unwrap();
    state.dispatch(&blocker).unwrap();
    let before = indexed(first.reconnect(), index);
    assert!(
        before
            .trash_observed(&token, &folder, &parent, ports::TrashScope::Tree)
            .await
            .is_err()
    );
    assert!(first.requests().is_empty());
    let old = discoveries(&f);
    assert_eq!(old.len(), 1);
    state.preserved(&blocker).unwrap();
    drop(before);
    let after = indexed(second.reconnect(), Profile::open(&path).unwrap().1);
    after
        .trash_observed(&token, &folder, &parent, ports::TrashScope::Tree)
        .await
        .unwrap();
    assert_eq!(second.requests(), [("A".into(), "trash", "folder".into())]);
    assert!(state.observe(account, &earlier_deletions(49)).is_err());
    drop((after, state));
    assert!(Profile::open(&path).is_err());
    assert_eq!(observed_counts(&f).by_rule, [50, 0, 50, 0, 0]);
    let children: Vec<_> = discoveries(&f)
        .into_iter()
        .filter(|e| e["identity"] == "native")
        .collect();
    assert_eq!(children.len(), 2);
    let prior = children
        .iter()
        .find(|e| e["plan"] == old[0]["plan"])
        .unwrap();
    let current = children
        .iter()
        .find(|e| e["plan"] != old[0]["plan"])
        .unwrap();
    assert_eq!(prior["step"], current["step"]);
    assert_ne!(prior["member"][1], current["member"][1]);
    let ops = operation_evidence(&f, "stream-trash");
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0]["plan"], current["plan"]);
    assert_eq!(ops[0]["outcome"], "Succeeded");
    assert_eq!(ops[0]["attempt"], 1);
    assert!(
        !fs::read_to_string(path.join("mass-activity/1-0.data"))
            .unwrap()
            .contains("example.invalid/fixture-")
    );
}
