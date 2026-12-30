//! Kill a real Mirror worker at the durable queue boundary, before the first claim.
use super::*;
use ports::{
    Change, ConflictHold, Intent, Journal, LocalFileSystem, Mapping, Operation, PortError,
    SyncedItem,
};
use revolution_drive_adapter_sqlite::{
    Profile,
    recovery::{self, Choice, Incident, Review},
};
use revolution_drive_domain::{AccountId, Capabilities};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::Ordering,
};

const EDIT: &[u8] = b"unsent local revision";
const CHILD: &str = "RD_R4_WORKER";

struct AtDispatch<'a> {
    state: SqliteSyncState,
    drive: &'a FakeDrive,
    alarm: Option<&'a Path>,
    edit: Option<&'a Path>,
    reparent: Option<(&'a str, &'a str)>,
    download_change: Option<(&'a str, &'a str)>,
    at_capacity: Option<(&'a Path, &'a Path)>,
}

// Keep the real SQLite implementation on both sides of the test boundary.
macro_rules! delegate {
    ($(fn $name:ident($($arg:ident: $ty:ty),*) -> $out:ty;)*) => {$(
        fn $name(&self, $($arg: $ty),*) -> Result<$out, PortError> {
            self.state.$name($($arg),*)
        }
    )*};
}

impl SyncStateStore for AtDispatch<'_> {
    type Lock = <SqliteSyncState as SyncStateStore>::Lock;
    fn journal(&self) -> Option<&dyn Journal> {
        Some(self)
    }
    delegate! {
        fn try_lock(owner: &AccountId) -> Option<Self::Lock>;
        fn cursor(owner: &AccountId) -> Option<String>;
        fn set_cursor(owner: &AccountId, value: &str) -> ();
        fn items(owner: &AccountId) -> Vec<SyncedItem>;
        fn upsert(owner: &AccountId, item: &SyncedItem) -> ();
        fn remove(owner: &AccountId, id: &DriveItemId) -> ();
    }
}

impl Journal for AtDispatch<'_> {
    fn destination_capacity(
        &self,
        path: &Path,
        bytes: u64,
    ) -> Result<Box<dyn ports::CopyCapacity>, PortError> {
        if let Some((from, to)) = self.at_capacity
            && from.exists()
        {
            assert!(path == from || path == to);
            fs::rename(from, to).unwrap();
        }
        self.state.destination_capacity(path, bytes)
    }
    fn begin_download(
        &self,
        attempt: ports::DownloadAttempt<'_>,
    ) -> Result<Box<dyn ports::DownloadReceipt + '_>, PortError> {
        self.state.begin_download(attempt)
    }
    fn bind(&self, op: &Operation, id: &DriveItemId) -> Result<Operation, PortError> {
        let directory = matches!(
            std::env::var(CHILD).as_deref(),
            Ok("reserved-folder" | "before-folder")
        );
        assert_eq!(op.intent.action, if directory { "mkdir" } else { "create" });
        assert!(self.drive.requests().is_empty());
        assert_eq!(*self.drive.id_batches.lock().unwrap(), [1]);
        if matches!(
            std::env::var(CHILD).as_deref(),
            Ok("before" | "before-folder" | "before-file")
        ) {
            stop_worker()
        }
        self.state.bind(op, id)
    }
    fn dispatch(&self, op: &Operation) -> Result<(), PortError> {
        if let Some((id, content)) = self.download_change {
            assert_eq!(op.intent.action, "download");
            assert_eq!(op.intent.item.as_ref().unwrap().as_str(), id);
            self.state.dispatch(op)?;
            self.drive.set_content(id, content);
            return Ok(());
        }
        if let Some((id, parent)) = self.reparent {
            assert_eq!(op.intent.action, "move");
            self.state.dispatch(op)?;
            self.drive.move_to(id, parent);
            return Ok(());
        }
        if let Some(edit) = self.edit {
            assert_eq!(op.intent.action, "move-local");
            self.state.dispatch(op)?;
            rewrite_in_place(edit, b"edited");
            return Ok(());
        }
        if let Some(root) = self.alarm {
            assert_eq!(op.intent.action, "trash");
            self.state.dispatch(op)?;
            competing_observers(root);
            return Ok(());
        }
        if matches!(op.intent.action.as_str(), "create" | "mkdir") {
            assert!(op.planned.is_some() && self.drive.requests().is_empty());
            assert_eq!(
                self.state.pending(&op.intent.account).unwrap().as_slice(),
                std::slice::from_ref(op)
            );
            if std::env::var(CHILD).as_deref() == Ok("sending") {
                self.state.dispatch(op)?;
            }
            stop_worker()
        }
        assert_eq!(op.intent.action, "update");
        assert_eq!(
            self.state.pending(&op.intent.account).unwrap().as_slice(),
            std::slice::from_ref(op)
        );
        assert!(self.drive.requests().is_empty());
        println!("queued-before-claim");
        std::io::stdout().flush().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(30));
        panic!("worker was not killed")
    }
    delegate! {
        fn enqueue(intent: Intent) -> Operation;
        fn enqueue_observed(intent: Intent,drive:&str,plan:&revolution_drive_application::mass_changes::PlannedChange) -> Operation;
        fn abandoned(op: &Operation) -> ();
        fn due(op: &Operation) -> bool;
        fn verify_upload(op: &Operation) -> ();
        fn upload_failed(op: &Operation, error: ports::UploadFailure) -> ();
        fn reviewed(owner: &AccountId) -> Vec<ports::Reviewed>;
        fn unresolved(owner: &AccountId) -> Vec<ConflictHold>;
        fn mirror_titles(owner:&AccountId) -> revolution_drive_application::mass_changes::MirrorTitles;
        fn shortcut_titles(owner: &AccountId) -> ports::ShortcutTitles;
        fn observe(owner: &AccountId, changes: &[(revolution_drive_application::ports::MassFile, Change)]) -> ();
        fn initial_population(account:&AccountId)->bool;
        fn observe_mirror(batches: &[&revolution_drive_application::mass_changes::MirrorBatch]) -> Vec<revolution_drive_application::mass_changes::Waiting>;
        fn mirror_wait(owner: &AccountId) -> Option<std::time::Duration>;
        fn pending(owner: &AccountId) -> Vec<Operation>;
        fn preserved(op: &Operation) -> ();
        fn refused_request(op:&Operation,refusal:&PortError)->();
        fn uncertain(op: &Operation) -> ();
        fn defer(op: &Operation) -> ();
        fn deletion_prompts(owner: &AccountId) -> Vec<DriveItemId>;
        fn returned(owner: &AccountId, item: &SyncedItem, manifest: &str) -> ();
        fn adopt(owner: &AccountId, prior: &SyncedItem, current: &SyncedItem, digest: &str) -> ();
        fn confirm_observed(op: &Operation, result: &DriveItemId, mappings: &[Mapping], local: Option<&ports::LocalMetadata>) -> ();
        fn conflict(owner: &AccountId, item: Option<&DriveItemId>, path: &Path, reason: &str, revision: &str) -> ();
        fn check() -> ();
        fn begin_effect() -> Box<dyn Send+Sync>;
    }
}

#[tokio::test]
async fn mirror_download_cannot_switch_between_creation_and_replacement() {
    private_volume!();
    use revolution_drive_application::use_cases::Deletions;
    use std::os::unix::fs::MetadataExt;
    for restore in [false, true] {
        let f = Fixture::new();
        at_tick(&f, 0, &[]).await.unwrap();
        let path = f.mapped("sample");
        let ino = fs::metadata(&path).unwrap().ino();
        let parked = f.tmp.path().join("parked");
        let mut options = SyncOptions::default();
        if restore {
            fs::rename(&path, &parked).unwrap();
            options.deletions = Deletions::Restore;
        } else {
            f.drive.set_content("sample", "next");
            assert_eq!(at_tick(&f, 0, &[]).await.unwrap().delayed, 1);
        }
        let mut state = f.state();
        state.mirror_clock_fixture("synthetic", 30 * SECOND, 30);
        let (from, to) = if restore {
            (&parked, &path)
        } else {
            (&path, &parked)
        };
        let state = AtDispatch {
            state,
            drive: &f.drive,
            alarm: None,
            edit: None,
            reparent: None,
            download_change: None,
            at_capacity: Some((from, to)),
        };
        let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
            .execute(&f.owner, &options, &|_| {})
            .await
            .unwrap();
        assert_eq!((r.downloaded, r.trashed), (0, 0));
        assert!(!from.exists());
        assert_eq!(fs::metadata(to).unwrap().ino(), ino);
        assert_eq!(fs::read(to).unwrap(), b"first");
        assert!(state.pending(&f.owner.id).unwrap().is_empty());
        assert!(f.drive.requests().is_empty());
        at_tick(&f, 61 * SECOND, &[]).await.unwrap();
        assert!(!from.exists());
        assert_eq!(fs::metadata(to).unwrap().ino(), ino);
    }
}

#[tokio::test]
async fn mirror_last_get_refuses_publication_without_pinning_the_account() {
    private_volume!();
    let mut f = Fixture::new();
    at_tick(&f, 0, &[]).await.unwrap();
    f.drive.set_content("sample", "first change");
    assert_eq!(at_tick(&f, 0, &[]).await.unwrap().delayed, 1);
    let mut state = f.state();
    state.mirror_clock_fixture("synthetic", 30 * SECOND, 30);
    let state = AtDispatch {
        state,
        drive: &f.drive,
        alarm: None,
        edit: None,
        reparent: None,
        download_change: Some(("sample", "latest bytes")),
        at_capacity: None,
    };
    let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    assert_eq!(r.downloaded, 0);
    assert_eq!(fs::read(f.mapped("sample")).unwrap(), b"first");
    assert!(state.pending(&f.owner.id).unwrap().is_empty());
    assert!(state.unresolved(&f.owner.id).unwrap().is_empty());
    assert_eq!(f.drive.raw("sample"), b"latest bytes");
    drop(state);
    f.drive = f.drive.with_content("docs", "free", "free", "new");
    assert_eq!(
        at_tick(&f, 60 * SECOND - 1, &[]).await.unwrap().downloaded,
        1
    );
    f.check("free", "free", b"new");
    assert_eq!(fs::read(f.mapped("sample")).unwrap(), b"first");
    assert_eq!(at_tick(&f, 60 * SECOND, &[]).await.unwrap().downloaded, 1);
    f.check("sample", "résumé.txt", b"latest bytes");
    assert_move_only(&at_tick(&f, 61 * SECOND, &[]).await.unwrap(), 0);
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn mirror_provider_move_rechecks_both_routes_and_members_after_claim() {
    private_volume!();
    for folder in [true, false] {
        let f = Fixture::new();
        at_tick(&f, 0, &[]).await.unwrap();
        let (from, to, change) = if folder {
            (
                f.root.join("Sub"),
                f.root.join("Renamed"),
                ("sample", "sub"),
            )
        } else {
            (
                f.mapped("sample"),
                f.root.join("Sub/résumé.txt"),
                ("sub", "root"),
            )
        };
        fs::rename(&from, &to).unwrap();
        assert!(at_tick(&f, 0, &[]).await.unwrap().delayed > 0);
        let mut state = f.state();
        state.mirror_clock_fixture("synthetic", 30 * SECOND, 30);
        let state = AtDispatch {
            state,
            drive: &f.drive,
            edit: None,
            alarm: None,
            reparent: Some(change),
            download_change: None,
            at_capacity: None,
        };
        let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert_eq!(report.moved_in_drive, 0);
        assert!(
            f.drive
                .find(change.1, if folder { "résumé.txt" } else { "Sub" })
                .is_some()
        );
        assert!(f.drive.requests().is_empty());
        assert!(
            state
                .pending(&f.owner.id)
                .unwrap()
                .iter()
                .all(|op| op.intent.action != "move")
        );
        assert!(!from.exists() && to.exists());
        assert_eq!(f.drive.raw("child"), b"nested");
    }
}

#[tokio::test]
async fn mirror_final_move_grant_recounts_edits_after_the_durable_claim() {
    private_volume!();
    for folder in [false, true] {
        let f = Fixture::new();
        at_tick(&f, 0, &[]).await.unwrap();
        let path = f.mapped("child");
        let prior = f.evidence("child");
        if folder {
            f.drive.rename("sub", "Moved");
        } else {
            f.drive.rename("child", "latest");
        }
        let mut state = f.state();
        state.mirror_clock_fixture("synthetic", 0, 30);
        let events: Vec<_> = (0..99)
            .map(|i| {
                (
                    ports::MassFile::item("root", &DriveItemId::new(format!("earlier{i}")))
                        .unwrap(),
                    Change::Replacement,
                )
            })
            .collect();
        state.observe(&f.owner.id, &events).unwrap();
        assert!(at_tick(&f, 0, &[]).await.unwrap().delayed > 0);
        state.mirror_clock_fixture("synthetic", 30 * SECOND, 30);
        let state = AtDispatch {
            state,
            drive: &f.drive,
            edit: Some(&path),
            reparent: None,
            download_change: None,
            at_capacity: None,
            alarm: None,
        };
        let r = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await;
        assert!(r.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"edited");
        assert_eq!(f.drive.raw("child"), b"nested");
        assert!(!f.root.join("Moved").exists() && !f.root.join("Sub/latest").exists());
        assert!(f.drive.requests().is_empty());
        drop(state);
        let Some(revolution_drive_application::mass_changes::MassStatus::Alarm(c)) =
            Profile::mass_status(&f.tmp.path().join("profile"), None)
        else {
            panic!()
        };
        assert_eq!(c.by_rule[1], 100);
        let db = rusqlite::Connection::open_with_flags(
            f.tmp.path().join("profile/state.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let saved: String = db
            .query_row(
                "SELECT path FROM synced_items WHERE account_id=?1 AND item_id=?2",
                [f.owner.id.as_str(), "child"],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(Path::new(&saved), prior.1.path);
        let phase:String=db.query_row("SELECT phase FROM operations WHERE intent='move-local' ORDER BY rowid DESC LIMIT 1",[],|row|row.get(0)).unwrap();
        assert_eq!(phase, "preserved");
    }
}

fn stop_worker() -> ! {
    println!("reserved-before-transport");
    std::io::stdout().flush().unwrap();
    std::thread::sleep(std::time::Duration::from_secs(30));
    panic!("worker was not stopped")
}
async fn worker() {
    let dir = std::env::current_dir().unwrap();
    assert_eq!(dir, std::env::temp_dir());
    assert!(
        dir.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".tmp")
    );
    let f = Fixture::new();
    let settings = TomlSettingsRepository::new(
        dir.join("settings.toml"),
        InMemorySettings::default().load().unwrap(),
    );
    assert_eq!(settings.load().unwrap().sync_root, dir.join("mirror"));
    let state = AtDispatch {
        alarm: None,
        edit: None,
        reparent: None,
        download_change: None,
        at_capacity: None,
        state: super::immediate(Profile::open(&dir.join("profile")).unwrap().0),
        drive: &f.drive,
    };
    SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &settings, &state)
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    panic!("worker did not reach the queue")
}

fn interrupt(f: &Fixture) {
    use std::os::unix::process::ExitStatusExt;
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "queued_edit::r4_mirror_edit_choices",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("TMPDIR", f.tmp.path())
        .current_dir(f.tmp.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let reached = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .any(|line| line.unwrap().ends_with("queued-before-claim"));
    if reached {
        child.kill().unwrap();
    }
    let status = child.wait().unwrap();
    assert!(
        reached && status.signal() == Some(9),
        "worker status {status}"
    );
}

fn check_budget(root: &Path, op: &Operation, phase: &str) {
    let db = rusqlite::Connection::open_with_flags(
        root.join("state.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let sent = i64::from(phase == "confirmed");
    let original = match op.intent.source {
        Some(s) => format!(
            "mirror-source/1/{}/{}/{}/{}",
            s.device, s.inode, s.size, op.intent.revision
        ),
        None => op.intent.revision.clone(),
    };
    let stored = if sent == 1 {
        let raw: String = db
            .query_row(
                "SELECT revision FROM operations WHERE operation_id=?1",
                [&op.id],
                |r| r.get(0),
            )
            .unwrap();
        let mut fields = raw.strip_prefix("drive-patch/1/1/").unwrap().splitn(4, '/');
        assert!(fields.next().unwrap().parse::<u64>().unwrap() > 0);
        fields.next().unwrap().parse::<u128>().unwrap();
        assert_eq!(fields.next(), Some("root"));
        let prior = fields.next().unwrap();
        assert_eq!(
            prior.strip_prefix("patch-route/1/docs/"),
            Some(original.as_str())
        );
        raw
    } else {
        original
    };
    let expected = (sent == 1).then_some("sample");
    let row = db
        .prepare(
            "SELECT 1 FROM operations JOIN upload_budget USING(operation_id)
        WHERE operation_id=?1 AND account_id='A' AND drive_id='root' AND item_id='sample'
        AND parent_id='docs' AND provider_name='résumé.txt' AND path=?2 AND revision=?3
        AND digest=?4 AND phase=?5 AND result_id IS ?6 AND attempts=?7 AND writes=?7
        AND probes=0 AND rounds=?7 AND intent='update'
        AND ((?7=1 AND terminal=1 AND last_at>0 AND reason='confirmed')
          OR (?7=0 AND terminal=0 AND last_at=0 AND retry_at=0 AND reason='pending'))",
        )
        .unwrap()
        .exists(rusqlite::params![
            op.id,
            op.intent.path.to_str(),
            stored,
            op.intent.digest,
            phase,
            expected,
            sent
        ])
        .unwrap();
    assert!(row, "wrong operation or budget in {phase}");
}

struct Recovery {
    f: Fixture,
    file: PathBuf,
    root: PathBuf,
    op: Operation,
}

impl Recovery {
    async fn interrupted(missing: bool) -> Self {
        let f = Fixture::new();
        f.pass().await;
        let file = f.mapped("sample");
        let root = f.tmp.path().join("profile");
        let (_, prior) = f.evidence("sample");
        f.state().create_backup().unwrap();
        fs::write(&file, EDIT).unwrap();
        interrupt(&f);
        let state = Profile::open(&root).unwrap().0;
        let ops = state.pending(&f.owner.id).unwrap();
        assert_eq!(ops.len(), 1);
        let op = ops.into_iter().next().unwrap();
        assert_eq!(op.intent.revision, prior.revision());
        assert_eq!(op.intent.path, prior.path);
        assert_eq!(
            op.intent.digest,
            Some(Filesystem.md5_hex(&file).await.unwrap())
        );
        assert_ne!(op.intent.digest, prior.remote_md5);
        check_budget(&root, &op, "queued");
        state.manual_pause(true).unwrap();
        drop(state);
        let db = root.join("state.sqlite3");
        if missing {
            fs::remove_file(db).unwrap()
        } else {
            fs::write(db, b"damaged").unwrap()
        }
        assert!(Profile::open(&root).is_err());
        let incident = Incident::status(&root).unwrap().unwrap();
        assert!(!incident.needs_setup() && incident.restored_commits.is_some_and(|n| n > 0));
        f.drive.recovery_version.store(7, Ordering::Relaxed);
        Self { f, file, root, op }
    }
    async fn inventory(&self) -> recovery::Inventory {
        let f = &self.f;
        recovery::inventory(
            &self.root,
            &fakes::InMemoryAccounts::with([f.owner.clone()]),
            &f.settings,
            &f.tokens(),
            &f.drive,
            &Filesystem,
        )
        .await
        .unwrap()
    }
    async fn review(&self) -> Review {
        recovery::compare(&self.root, self.inventory().await).unwrap()
    }
    fn unchanged(&self) {
        assert!(self.f.drive.requests().is_empty());
        assert_eq!(fs::read(&self.file).unwrap(), EDIT);
        assert_eq!(self.f.drive.raw("sample"), b"first");
        assert!(!self.root.join("recovery/displaced").exists());
    }
    fn choose(&self, r: &mut Review, c: Choice) {
        assert_eq!(r.rows().len(), 1);
        assert_eq!(r.rows()[0].detail.path, self.op.intent.path);
        assert!(r.rows()[0].has_queued_update());
        for tag in ["en-US", "pl", "es", "pt-BR"] {
            let lang = revolution_drive_i18n::Localizer::new(tag);
            let text =
                revolution_drive_composition::recovery::Session::description(&r.rows()[0], &lang);
            assert!(text.contains(&lang.tr("review-queued")));
        }
        assert_eq!(r.inspect(&[0], c), [0]);
        assert_eq!(r.decide(&self.root, &[0], c).unwrap(), 1);
        assert!(!r.ready());
    }
    fn unpause(&self) {
        let state = Profile::open(&self.root).unwrap().0;
        assert!(state.check_dispatch().is_err());
        assert!(recovery::health(&self.root).unwrap().manual);
        state.manual_pause(false).unwrap();
        state.check_dispatch().unwrap();
    }
}

#[tokio::test]
async fn r4_mirror_edit_choices() {
    private_volume!();
    if std::env::var_os(CHILD).is_some() {
        return worker().await;
    }
    for missing in [false, true] {
        for choice in [Choice::Local, Choice::Drive, Choice::Both] {
            let case = Recovery::interrupted(missing).await;
            let root = &case.root;
            let f = &case.f;
            let mut r = case.review().await;
            case.choose(&mut r, Choice::Later);
            r.acknowledge();
            assert!(!r.ready());
            assert!(r.approve(root, case.inventory().await).is_err());
            let mut r = case.review().await;
            assert_eq!(r.inspect(&[0], choice), [0]);
            r.acknowledge();
            assert_eq!(r.unresolved(), 1);
            assert!(!r.ready());
            drop(r);
            let mut r = case.review().await;
            case.choose(&mut r, choice);
            assert!(r.approve(root, case.inventory().await).is_err());
            assert!(Profile::open(root).is_err());
            let mut r = case.review().await;
            assert_eq!(r.rows()[0].choice, choice);
            assert!(!r.ready());
            r.acknowledge();
            assert!(r.ready());
            drop(r);
            Incident::redetect(root).unwrap();
            let mut r = case.review().await;
            assert_eq!(r.rows()[0].choice, choice);
            assert_eq!(r.unresolved(), 0);
            assert!(!r.ready());
            let copy = r.rows()[0].detail.copy.clone().unwrap();
            r.acknowledge();
            assert!(r.ready());
            case.unchanged();
            assert!(Profile::open(root).is_err());
            r.approve(root, case.inventory().await).unwrap();
            case.unchanged();
            let local = choice == Choice::Local;
            check_budget(root, &case.op, if local { "queued" } else { "preserved" });
            case.unpause();
            let pass = f.pass().await;
            assert_eq!(
                (pass.uploaded, pass.downloaded, pass.conflicts.len()),
                (usize::from(local), usize::from(!local), 0)
            );
            let original = if local { EDIT } else { b"first" };
            f.check("sample", "résumé.txt", original);
            let mut requests: Vec<(String, &str, String)> = vec![];
            if local {
                requests.push(("A".into(), "update", "sample".into()));
            }
            assert_eq!(f.drive.requests(), requests);
            let private = fs::read_dir(root.join("recovery/displaced"))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(private.len(), 1);
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                private[0].metadata().unwrap().permissions().mode() & 0o077,
                0
            );
            let metadata: serde_json::Value = serde_json::from_slice(
                &fs::read(
                    root.join("recovery/displaced-metadata")
                        .join(private[0].file_name()),
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(metadata["account"], "A");
            assert_eq!(metadata["item"], "sample");
            assert_eq!(metadata["side"], if local { "drive" } else { "local" });
            assert_eq!(metadata["path"], case.op.intent.path.to_str().unwrap());
            assert_eq!(
                fs::read(private[0].path()).unwrap(),
                if local { b"first" } else { EDIT }
            );
            let sibling = f.settings.load().unwrap().account_dir(&f.owner).join(&copy);
            if choice == Choice::Both {
                assert_eq!(fs::read(&sibling).unwrap(), EDIT);
                let name = copy.file_name().unwrap().to_str().unwrap();
                assert!(f.drive.find("docs", name).is_none());
                let next = f.pass().await;
                assert_eq!(
                    (next.uploaded, next.downloaded, next.conflicts.len()),
                    (1, 0, 0)
                );
                requests.push(("A".into(), "create", "docs".into()));
                let created = f.drive.find("docs", name).unwrap();
                assert_ne!(created.id.as_str(), "sample");
                assert_eq!(observed_counts(f).categories[0], 1);
                f.check(created.id.as_str(), name, EDIT);
            } else {
                assert!(!sibling.exists());
            }
            f.idle().await;
            assert_eq!(f.drive.requests(), requests);
            f.check("sample", "résumé.txt", original);
            assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
            assert!(f.state().reviewed(&f.owner.id).unwrap().is_empty());
            check_budget(
                root,
                &case.op,
                if local { "confirmed" } else { "preserved" },
            );
        }
    }
}

#[tokio::test]
async fn r4_changed_evidence_holds_the_upload() {
    private_volume!();
    let case = Recovery::interrupted(true).await;
    let f = &case.f;
    for change in [
        "permission",
        "bytes",
        "inode",
        "version",
        "parent",
        "remote",
    ] {
        let mut r = case.review().await;
        case.choose(&mut r, Choice::Local);
        r.acknowledge();
        match change {
            "permission" => f.drive.set_capabilities(
                "sample",
                Capabilities {
                    edit: false,
                    ..Default::default()
                },
            ),
            "bytes" => {
                let timestamp = fs::metadata(&case.file).unwrap().modified().unwrap();
                fs::write(&case.file, b"newer local revision!").unwrap();
                fs::File::open(&case.file)
                    .unwrap()
                    .set_modified(timestamp)
                    .unwrap();
            }
            "inode" => {
                fs::rename(&case.file, f.tmp.path().join("original")).unwrap();
                fs::write(&case.file, EDIT).unwrap();
            }
            "version" => f.drive.recovery_version.store(8, Ordering::Relaxed),
            "parent" => f.drive.move_to("sample", "sub"),
            _ => f.drive.set_content("sample", "other"),
        }
        assert!(r.approve(&case.root, case.inventory().await).is_err());
        let mut stale = case.review().await;
        assert!(stale.rows().iter().all(|d| d.choice == Choice::Later));
        if change != "version" {
            assert!(
                stale
                    .rows()
                    .iter()
                    .any(|d| d.reason == Some("review-operation"))
            );
        }
        stale.acknowledge();
        assert!(!stale.ready());
        assert!(stale.approve(&case.root, case.inventory().await).is_err());
        assert!(f.drive.requests().is_empty());
        assert!(!case.root.join("recovery/displaced").exists());
        match change {
            "permission" => f.drive.set_capabilities("sample", Capabilities::default()),
            "bytes" => {
                assert_eq!(fs::read(&case.file).unwrap(), b"newer local revision!");
                fs::write(&case.file, EDIT).unwrap()
            }
            "inode" => fs::rename(f.tmp.path().join("original"), &case.file).unwrap(),
            "parent" => f.drive.move_to("sample", "docs"),
            _ => (),
        }
    }
    assert_eq!(fs::read(&case.file).unwrap(), EDIT);
    assert_eq!(f.drive.raw("sample"), b"other");
}

#[tokio::test]
async fn r4_rechecks_after_approval() {
    private_volume!();
    for choice in [Choice::Local, Choice::Drive, Choice::Both] {
        let case = Recovery::interrupted(false).await;
        let mut r = case.review().await;
        case.choose(&mut r, choice);
        r.acknowledge();
        r.approve(&case.root, case.inventory().await).unwrap();
        case.unpause();
        case.f.drive.recovery_version.store(9, Ordering::Relaxed);
        case.f.idle().await;
        case.unchanged();
        check_budget(
            &case.root,
            &case.op,
            if choice == Choice::Local {
                "queued"
            } else {
                "preserved"
            },
        );
    }
}

#[tokio::test]
async fn r4_unproven_updates_remain_blocked() {
    private_volume!();
    for fault in [
        "owner",
        "drive",
        "item",
        "parent",
        "name",
        "path",
        "revision",
        "digest",
        "claimed",
        "uncertain",
        "conflict",
    ] {
        let f = Fixture::new();
        f.pass().await;
        let root = f.tmp.path().join("profile");
        let file = f.mapped("sample");
        let (_, prior) = f.evidence("sample");
        let state = f.state();
        state.create_backup().unwrap();
        fs::write(&file, EDIT).unwrap();
        let mut intent = Intent {
            route: Vec::new(),
            account: f.owner.id.clone(),
            drive: "root".into(),
            item: Some(prior.id.clone()),
            parent: Some(DriveItemId::new("docs")),
            replacement: None,
            provider_name: Some("résumé.txt".into()),
            action: "update".into(),
            path: prior.path.clone(),
            revision: prior.revision(),
            stage: None,
            digest: Some(Filesystem.md5_hex(&file).await.unwrap()),
            version: None,
            source: None,
        };
        match fault {
            "owner" => intent.account = AccountId::new("B"),
            "drive" => intent.drive = "other".into(),
            "item" => intent.item = Some(DriveItemId::new("child")),
            "parent" => intent.parent = None,
            "name" => intent.provider_name = None,
            "path" => intent.path = "elsewhere".into(),
            "revision" => intent.revision.push('!'),
            "digest" => intent.digest = prior.remote_md5,
            _ => (),
        }
        let op = state.enqueue(intent).unwrap();
        if matches!(fault, "claimed" | "uncertain") {
            state.dispatch(&op).unwrap();
            if fault == "uncertain" {
                state.uncertain(&op).unwrap();
            }
        }
        if fault == "conflict" {
            state
                .conflict(
                    &f.owner.id,
                    Some(&prior.id),
                    &prior.path,
                    "local-version",
                    "other",
                )
                .unwrap();
        }
        drop(state);
        fs::remove_file(root.join("state.sqlite3")).unwrap();
        assert!(Profile::open(&root).is_err());
        let case = Recovery { f, file, root, op };
        let mut r = case.review().await;
        assert!(
            r.rows()
                .iter()
                .any(|d| matches!(d.reason, Some("review-operation" | "review-owner"))),
            "{fault}"
        );
        let all: Vec<_> = (0..r.rows().len()).collect();
        let chosen = r.inspect(&all, Choice::Drive);
        assert!(chosen.len() < all.len());
        assert_eq!(
            r.decide(&case.root, &all, Choice::Drive).unwrap(),
            chosen.len()
        );
        r.acknowledge();
        assert!(!r.ready() && r.unresolved() > 0, "{fault}");
        assert!(r.approve(&case.root, case.inventory().await).is_err());
        case.unchanged();
    }
}

fn replace_file(path: &Path, bytes: &[u8]) {
    use std::os::unix::fs::MetadataExt;
    let before = fs::metadata(path).unwrap().ino();
    let scratch = path.with_file_name(".goutputstream-saving");
    fs::write(&scratch, bytes).unwrap();
    fs::rename(scratch, path).unwrap();
    assert_ne!(before, fs::metadata(path).unwrap().ino());
}

async fn capture(f: &Fixture, root: &Path) -> recovery::Inventory {
    recovery::inventory(
        root,
        &fakes::InMemoryAccounts::with([f.owner.clone()]),
        &f.settings,
        &f.tokens(),
        &f.drive,
        &Filesystem,
    )
    .await
    .unwrap()
}

fn lose(root: &Path, missing: bool) {
    let db = root.join("state.sqlite3");
    if missing {
        fs::remove_file(db).unwrap()
    } else {
        fs::write(db, b"damaged").unwrap()
    }
    assert!(Profile::open(root).is_err());
    let incident = Incident::status(root).unwrap().unwrap();
    assert!(!incident.needs_setup() && incident.restored_commits.is_some());
}

async fn run_pair(atomic: bool, missing: bool, queued: bool, choice: Choice) {
    named_pair(atomic, missing, queued, choice, "résumé.txt").await;
}

#[tokio::test]
async fn b06_long_copy_names_fit_the_destination_and_private_writer() {
    private_volume!();
    for name in ["x".repeat(225), "文".repeat(85)] {
        named_pair(true, false, false, Choice::Both, &name).await;
    }
}

async fn named_pair(atomic: bool, missing: bool, queued: bool, choice: Choice, original: &str) {
    use std::os::unix::fs::MetadataExt;
    let f = Fixture::new();
    if original != "résumé.txt" {
        f.drive.rename("sample", original);
    }
    f.pass().await;
    let file = f.mapped("sample");
    let (_, prior) = f.evidence("sample");
    let root = f.tmp.path().join("profile");
    f.state().create_backup().unwrap();
    if atomic {
        replace_file(&file, EDIT)
    } else {
        fs::write(&file, EDIT).unwrap()
    }
    let edited = fs::metadata(&file).unwrap();
    assert_eq!(prior.local_inode != edited.ino(), atomic);
    if queued {
        interrupt(&f)
    }
    let ops = f.state().pending(&f.owner.id).unwrap();
    assert_eq!(ops.len(), usize::from(queued));
    if let Some(op) = ops.first() {
        assert_eq!(op.intent.revision, prior.revision());
        assert_eq!(op.intent.item.as_ref(), Some(&prior.id));
        assert_eq!(op.intent.path, prior.path);
        assert_eq!(
            op.intent.digest,
            Some(Filesystem.md5_hex(&file).await.unwrap())
        );
        assert_ne!(op.intent.digest, prior.remote_md5);
        assert_eq!(
            op.intent.source,
            Some(ports::MirrorSource {
                device: edited.dev(),
                inode: edited.ino(),
                size: edited.len()
            })
        );
        check_budget(&root, op, "queued");
    }
    assert_eq!(f.evidence("sample").1, prior);
    f.state().manual_pause(true).unwrap();
    lose(&root, missing);
    let review = async || recovery::compare(&root, capture(&f, &root).await).unwrap();
    let untouched = || {
        assert_eq!(fs::read(&file).unwrap(), EDIT);
        assert_eq!(fs::metadata(&file).unwrap().ino(), edited.ino());
        assert_eq!(f.drive.raw("sample"), b"first");
        assert!(f.drive.requests().is_empty());
        assert!(!root.join("recovery/displaced").exists());
    };
    let mut r = review().await;
    assert_eq!(r.rows().len(), 1);
    let row = &r.rows()[0];
    assert_eq!(row.account, "A");
    assert_eq!(row.detail.path, prior.path);
    assert_eq!(row.detail.remote.as_ref().unwrap().id, prior.id);
    assert_eq!(row.detail.local.unwrap().inode, edited.ino());
    assert_eq!(row.has_queued_update(), queued);
    for c in [Choice::Local, Choice::Drive, Choice::Both, Choice::Later] {
        assert!(row.allows(c))
    }
    let copy = row.detail.copy.clone().unwrap();
    assert!(r.decide(&root, &[0], choice).is_err());
    assert_eq!(r.inspect(&[0], Choice::Later), [0]);
    assert_eq!(r.decide(&root, &[0], Choice::Later).unwrap(), 1);
    r.acknowledge();
    assert!(!r.ready() && r.unresolved() == 1);
    assert!(r.approve(&root, capture(&f, &root).await).is_err());
    untouched();
    assert!(Profile::open(&root).is_err());
    Incident::redetect(&root).unwrap();
    let mut r = review().await;
    assert_eq!(r.inspect(&[0], choice), [0]);
    assert_eq!(r.rows()[0].detail.copy.as_ref(), Some(&copy));
    assert_eq!(r.decide(&root, &[0], choice).unwrap(), 1);
    assert!(!r.ready());
    assert!(r.approve(&root, capture(&f, &root).await).is_err());
    assert!(Profile::open(&root).is_err());
    let mut r = review().await;
    assert_eq!(r.rows()[0].choice, choice);
    assert_eq!(r.unresolved(), 0);
    assert!(!r.ready());
    r.acknowledge();
    assert!(r.ready());
    untouched();
    r.approve(&root, capture(&f, &root).await).unwrap();
    untouched();
    let local = choice == Choice::Local;
    if let Some(op) = ops.first() {
        check_budget(&root, op, if local { "queued" } else { "preserved" })
    }
    {
        let state = Profile::open(&root).unwrap().0;
        assert!(state.check_dispatch().is_err());
        assert!(recovery::health(&root).unwrap().manual);
        state.manual_pause(false).unwrap();
        state.check_dispatch().unwrap();
    }
    let report = f.pass().await;
    assert_eq!(
        (
            report.uploaded,
            report.downloaded,
            report.trashed,
            report.conflicts.len()
        ),
        (usize::from(local), usize::from(!local), 0, 0)
    );
    let bytes = if local { EDIT } else { b"first" };
    f.check("sample", original, bytes);
    let mut requests: Vec<(String, &str, String)> = vec![];
    if local {
        requests.push(("A".into(), "update", "sample".into()))
    }
    assert_eq!(f.drive.requests(), requests);
    let private = fs::read_dir(root.join("recovery/displaced"))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(private.len(), 1);
    assert_eq!(private[0].metadata().unwrap().mode() & 0o077, 0);
    assert_eq!(
        fs::read(private[0].path()).unwrap(),
        if local { b"first" } else { EDIT }
    );
    let sibling = f.settings.load().unwrap().account_dir(&f.owner).join(copy);
    if choice == Choice::Both {
        assert_eq!(fs::read(&sibling).unwrap(), EDIT);
        let name = sibling.file_name().unwrap().to_str().unwrap();
        assert!(f.drive.find("docs", name).is_none());
        assert_eq!(f.pass().await.uploaded, 1);
        requests.push(("A".into(), "create", "docs".into()));
        let new = f.drive.find("docs", name).unwrap();
        assert_ne!(new.id, prior.id);
        f.check(new.id.as_str(), name, EDIT);
    } else {
        assert!(!sibling.exists())
    }
    f.idle().await;
    assert_eq!(f.drive.requests(), requests);
    f.check("sample", original, bytes);
    assert!(f.state().pending(&f.owner.id).unwrap().is_empty());
    assert!(f.state().reviewed(&f.owner.id).unwrap().is_empty());
    if let Some(op) = ops.first() {
        check_budget(&root, op, if local { "confirmed" } else { "preserved" })
    }
}

macro_rules! pair {
    ($atomic:ident,$control:ident,$missing:literal,$queued:literal,$choice:ident) => {
        #[tokio::test]
        async fn $atomic() {
            private_volume!();
            run_pair(true, $missing, $queued, Choice::$choice).await
        }
        #[tokio::test]
        async fn $control() {
            private_volume!();
            run_pair(false, $missing, $queued, Choice::$choice).await
        }
    };
}
pair!(a01_atomic, a01_in_place, false, false, Local);
pair!(a02_atomic, a02_in_place, false, false, Drive);
pair!(a03_atomic, a03_in_place, false, false, Both);
pair!(a04_atomic, a04_in_place, true, false, Local);
pair!(a05_atomic, a05_in_place, true, false, Drive);
pair!(a06_atomic, a06_in_place, true, false, Both);
pair!(a07_atomic, a07_in_place, false, true, Local);
pair!(a08_atomic, a08_in_place, false, true, Drive);
pair!(a09_atomic, a09_in_place, false, true, Both);
pair!(a10_atomic, a10_in_place, true, true, Local);
pair!(a11_atomic, a11_in_place, true, true, Drive);
pair!(a12_atomic, a12_in_place, true, true, Both);

#[tokio::test]
async fn b01_verified_refresh_requires_review() {
    private_volume!();
    for atomic in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.mapped("sample");
        let root = f.tmp.path().join("profile");
        f.state().create_backup().unwrap();
        if atomic {
            replace_file(&path, b"first")
        } else {
            fs::write(&path, b"first").unwrap()
        }
        fs::File::open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(123))
            .unwrap();
        let meta = Filesystem.metadata(&path).unwrap().unwrap();
        lose(&root, atomic);
        let mut r = recovery::compare(&root, capture(&f, &root).await).unwrap();
        assert_eq!(r.rows().len(), 0);
        assert!(!r.ready());
        r.acknowledge();
        assert!(r.ready() && Profile::open(&root).is_err());
        r.approve(&root, capture(&f, &root).await).unwrap();
        assert_eq!(f.evidence("sample").1.local_inode, meta.inode);
        assert_eq!(f.evidence("sample").1.local_modified, meta.modified);
        f.idle().await;
        assert!(f.drive.requests().is_empty());
        assert_eq!(Filesystem.metadata(&path).unwrap(), Some(meta));
        assert!(!root.join("recovery/displaced").exists());
    }
}

#[tokio::test]
async fn b02_replacement_at_each_review_boundary() {
    private_volume!();
    for when in 0..4 {
        for bytes in [EDIT, b"different"] {
            let f = Fixture::new();
            f.pass().await;
            let file = f.mapped("sample");
            let root = f.tmp.path().join("profile");
            f.state().create_backup().unwrap();
            replace_file(&file, EDIT);
            interrupt(&f);
            let op = f.state().pending(&f.owner.id).unwrap().remove(0);
            lose(&root, true);
            let case = Recovery { f, file, root, op };
            if when > 0 {
                let mut r = case.review().await;
                assert_eq!(r.inspect(&[0], Choice::Local), [0]);
                if when >= 2 {
                    r.decide(&case.root, &[0], Choice::Local).unwrap();
                    r.acknowledge();
                }
                if when == 3 {
                    r.approve(&case.root, case.inventory().await).unwrap()
                } else {
                    replace_file(&case.file, bytes);
                    if when == 1 {
                        r.decide(&case.root, &[0], Choice::Local).unwrap();
                        r.acknowledge();
                    }
                    assert!(r.approve(&case.root, case.inventory().await).is_err());
                }
            }
            if when == 0 || when == 3 {
                replace_file(&case.file, bytes)
            }
            if when == 3 {
                case.f.idle().await;
                check_budget(&case.root, &case.op, "queued");
            } else {
                let mut stale = case.review().await;
                assert!(
                    stale
                        .rows()
                        .iter()
                        .any(|r| r.reason == Some("review-operation"))
                );
                assert!(
                    stale
                        .rows()
                        .iter()
                        .all(|r| r.choice == Choice::Later && !r.allows(Choice::Local))
                );
                stale.acknowledge();
                assert!(!stale.ready());
                assert!(stale.approve(&case.root, case.inventory().await).is_err());
            }
            assert_eq!(fs::read(&case.file).unwrap(), bytes);
            assert_eq!(case.f.drive.raw("sample"), b"first");
            assert!(case.f.drive.requests().is_empty());
            assert!(!case.root.join("recovery/displaced").exists());
        }
    }
}

#[tokio::test]
async fn b03_ambiguous_pairs_never_authorize_writes() {
    private_volume!();
    for fault in [
        "moved",
        "alias",
        "duplicate",
        "missing",
        "symlink",
        "root",
        "permission",
        "parent",
        "other-id",
    ] {
        let mut f = Fixture::new();
        f.pass().await;
        let path = f.mapped("sample");
        let root = f.tmp.path().join("profile");
        f.state().create_backup().unwrap();
        let other = f.root.join("original");
        if fault == "moved" {
            fs::rename(&path, &other).unwrap();
            fs::write(&path, EDIT).unwrap()
        } else {
            replace_file(&path, EDIT)
        }
        match fault {
            "alias" => fs::hard_link(&path, &other).unwrap(),
            "duplicate" => f.drive = f.drive.with_content("docs", "dup", "résumé.txt", "other"),
            "missing" => fs::remove_file(&path).unwrap(),
            "symlink" => {
                fs::rename(&path, &other).unwrap();
                std::os::unix::fs::symlink(&other, &path).unwrap()
            }
            "root" => fs::rename(&f.root, f.tmp.path().join("absent")).unwrap(),
            "permission" => f.drive.set_capabilities(
                "sample",
                Capabilities {
                    edit: false,
                    ..Default::default()
                },
            ),
            "parent" => f.drive.move_to("sample", "sub"),
            "other-id" => {
                f.drive.rename("sample", "original.txt");
                f.drive = f.drive.with_content("docs", "new", "résumé.txt", "other")
            }
            _ => (),
        }
        lose(&root, true);
        if let Ok(inputs) = recovery::inventory(
            &root,
            &fakes::InMemoryAccounts::with([f.owner.clone()]),
            &f.settings,
            &f.tokens(),
            &f.drive,
            &Filesystem,
        )
        .await
        {
            let mut r = recovery::compare(&root, inputs).unwrap();
            assert!(r.rows().iter().all(|d| !d.allows(Choice::Local)), "{fault}");
            r.acknowledge();
            assert!(!r.ready(), "{fault}");
        }
        assert!(Profile::open(&root).is_err());
        assert!(!Incident::status(&root).unwrap().unwrap().needs_setup());
        assert!(f.drive.requests().is_empty());
        assert_eq!(f.drive.raw("sample"), b"first");
    }
}

#[tokio::test]
async fn b04_concurrent_edit_needs_a_fresh_choice() {
    private_volume!();
    let f = Fixture::new();
    f.pass().await;
    let path = f.mapped("sample");
    let root = f.tmp.path().join("profile");
    f.state().create_backup().unwrap();
    replace_file(&path, EDIT);
    f.drive.set_content("sample", "concurrent");
    lose(&root, true);
    let mut r = recovery::compare(&root, capture(&f, &root).await).unwrap();
    assert_eq!(r.rows().len(), 1);
    for c in [Choice::Local, Choice::Drive, Choice::Both] {
        assert!(r.rows()[0].allows(c))
    }
    r.acknowledge();
    assert!(!r.ready());
    assert!(f.drive.requests().is_empty());
    assert_eq!(f.drive.raw("sample"), b"concurrent");
    assert_eq!(fs::read(path).unwrap(), EDIT);
}

#[tokio::test]
async fn b05_legacy_updates_cannot_guess_replacements() {
    private_volume!();
    for atomic in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        let path = f.mapped("sample");
        let root = f.tmp.path().join("profile");
        let (_, prior) = f.evidence("sample");
        f.state().create_backup().unwrap();
        if atomic {
            replace_file(&path, EDIT)
        } else {
            fs::write(&path, EDIT).unwrap()
        }
        let mut i = Intent::provider(
            &f.owner.id,
            "update",
            Some(&prior.id),
            Some(&DriveItemId::new("docs")),
            "résumé.txt",
        );
        i.path = prior.path.clone();
        i.drive = "root".into();
        i.revision = prior.revision();
        i.digest = Some(Filesystem.md5_hex(&path).await.unwrap());
        let op = f.state().enqueue(i).unwrap();
        check_budget(&root, &op, "queued");
        lose(&root, true);
        let mut r = recovery::compare(&root, capture(&f, &root).await).unwrap();
        if atomic {
            assert!(
                r.rows()
                    .iter()
                    .any(|d| d.reason == Some("review-operation"))
            );
            r.acknowledge();
            assert!(!r.ready());
            assert!(f.drive.requests().is_empty());
        } else {
            assert_eq!(r.inspect(&[0], Choice::Local), [0]);
            r.decide(&root, &[0], Choice::Local).unwrap();
            r.acknowledge();
            r.approve(&root, capture(&f, &root).await).unwrap();
            f.pass().await;
            f.idle().await;
            check_budget(&root, &op, "confirmed");
            assert_eq!(
                f.drive.requests(),
                vec![("A".into(), "update", "sample".into())]
            );
        }
    }
}

#[tokio::test]
async fn b06_occupied_preview_and_private_failure_preserve_both() {
    private_volume!();
    for collision in [false, true] {
        let case = Recovery::interrupted(true).await;
        let mut r = case.review().await;
        case.choose(&mut r, Choice::Both);
        let copy = case
            .f
            .settings
            .load()
            .unwrap()
            .account_dir(&case.f.owner)
            .join(r.rows()[0].detail.copy.as_ref().unwrap());
        r.acknowledge();
        if collision {
            fs::write(&copy, b"occupied").unwrap();
            assert!(r.approve(&case.root, case.inventory().await).is_err());
            assert_eq!(fs::read(copy).unwrap(), b"occupied");
            case.unchanged();
        } else {
            r.approve(&case.root, case.inventory().await).unwrap();
            case.unpause();
            fs::write(case.root.join("recovery/displaced"), b"occupied").unwrap();
            let f = &case.f;
            let state = f.state();
            let result = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
                .execute(&f.owner, &SyncOptions::default(), &|_| {})
                .await;
            assert!(result.is_err() || !result.unwrap().failures.is_empty());
            assert_eq!(fs::read(&case.file).unwrap(), EDIT);
            assert!(!copy.exists());
            assert!(f.drive.requests().is_empty());
            assert_eq!(f.drive.raw("sample"), b"first");
        }
    }
}

fn policy(f: &Fixture, enabled: bool, patterns: Option<Vec<String>>) {
    use revolution_drive_domain::local_name::TemporaryFiles;
    let mut options = f.settings.load().unwrap();
    options.temporary = TemporaryFiles::new(
        enabled,
        patterns.unwrap_or_else(|| TemporaryFiles::default().patterns().to_vec()),
    )
    .unwrap();
    f.settings.save(&options).unwrap();
    assert_eq!(f.settings.load().unwrap(), options);
}

#[tokio::test]
async fn t02_filtered_files_and_user_companions_are_independent() {
    private_volume!();
    for enabled in [false, true] {
        let mut f = Fixture::new();
        let long = format!("{}.revolution-drive-part", "x".repeat(240));
        f.drive = f
            .drive
            .with_content("docs", "long", &long, "internal")
            .with_content("docs", "temp", "cloud.tmp", "remote")
            .with_content("docs", "private", "x.revolution-drive-part", "internal");
        policy(&f, enabled, None);
        f.pass().await;
        assert_eq!(f.root.join("cloud.tmp").exists(), enabled);
        assert!(!f.root.join("x.revolution-drive-part").exists());
        assert!(!f.root.join("x".repeat(255)).exists());
        assert!(
            !f.state()
                .items(&f.owner.id)
                .unwrap()
                .iter()
                .any(|s| s.id.as_str() == "long")
        );
        for name in [
            "map.gpkg",
            "map.gpkg-wal",
            "map.gpkg-shm",
            "map.gpkg-journal",
            ".ordinary",
            "work.tmp",
            "secret.revolution-drive-part",
            "Thumbs.db",
        ] {
            fs::write(f.root.join(name), b"synthetic").unwrap();
        }
        fs::create_dir(f.root.join("data.tmp")).unwrap();
        fs::write(f.root.join("data.tmp/final"), b"finished").unwrap();
        f.pass().await;
        for name in [
            "map.gpkg",
            "map.gpkg-wal",
            "map.gpkg-shm",
            "map.gpkg-journal",
            ".ordinary",
        ] {
            let item = f.drive.find("docs", name).unwrap();
            assert_eq!(f.drive.raw(item.id.as_str()), b"synthetic");
        }
        assert_eq!(f.drive.find("docs", "work.tmp").is_some(), enabled);
        assert!(
            f.drive
                .find("docs", "secret.revolution-drive-part")
                .is_none()
        );
        assert!(f.drive.find("docs", "Thumbs.db").is_none());
        let folder = f.drive.find("docs", "data.tmp").unwrap();
        assert!(f.drive.find(folder.id.as_str(), "final").is_some());
        f.idle().await;
    }
}

#[tokio::test]
async fn t03_rename_endpoints_rescan_without_transient_deletion() {
    private_volume!();
    let f = Fixture::new();
    f.pass().await;
    let file = f.mapped("sample");
    let prior = f.evidence("sample");
    let first = f.root.join("write.tmp");
    let second = f.root.join("write.part");
    fs::rename(&file, &first).unwrap();
    f.run(std::slice::from_ref(&prior)).await;
    fs::rename(&first, &second).unwrap();
    f.idle().await;
    assert_eq!(prior, f.evidence("sample"));
    assert!(f.drive.requests().is_empty());
    let time = fs::metadata(&second).unwrap().modified().unwrap();
    fs::write(&second, b"other").unwrap();
    fs::File::open(&second).unwrap().set_modified(time).unwrap();
    fs::rename(&second, &file).unwrap();
    assert_eq!(f.pass().await.uploaded, 1);
    f.check("sample", "résumé.txt", b"other");
    f.idle().await;
    assert_eq!(
        f.drive.requests(),
        [("A".into(), "update", "sample".into())]
    );
    fs::rename(&file, f.root.join("final.txt")).unwrap();
    f.pass().await;
    f.check("sample", "final.txt", b"other");
    fs::write(&first, b"").unwrap();
    fs::rename(first, f.root.join("empty")).unwrap();
    assert_eq!(f.pass().await.uploaded, 1);
    let id = f.drive.find("docs", "empty").unwrap().id;
    f.check(id.as_str(), "empty", b"");
    f.idle().await;
    assert!(f.drive.requests().iter().all(|(_, op, _)| *op != "trash"));
    for enabled in [false, true] {
        let f = Fixture::new();
        policy(&f, enabled, None);
        f.pass().await;
        let file = f.mapped("sample");
        replace_file(&file, b"other");
        f.pass().await;
        f.idle().await;
        f.check("sample", "résumé.txt", b"other");
        assert_eq!(
            f.drive.requests(),
            [("A".into(), "update", "sample".into())]
        );
    }
}

#[tokio::test]
async fn t04_filter_changes_hold_work_and_never_grant_trash() {
    private_volume!();
    let f = Fixture::new();
    f.pass().await;
    let file = f.mapped("sample");
    replace_file(&file, EDIT);
    interrupt(&f);
    let op = f.state().pending(&f.owner.id).unwrap().remove(0);
    policy(&f, false, Some(vec!["*.txt".into()]));
    f.idle().await;
    check_budget(&f.tmp.path().join("profile"), &op, "queued");
    assert_eq!(fs::read(&file).unwrap(), EDIT);
    assert_eq!(f.drive.raw("sample"), b"first");
    policy(&f, false, None);
    f.pass().await;
    f.idle().await;
    assert_eq!(
        f.drive.requests(),
        [("A".into(), "update", "sample".into())]
    );
    check_budget(&f.tmp.path().join("profile"), &op, "confirmed");
    for remote in [false, true] {
        let f = Fixture::new();
        f.pass().await;
        let old = f.evidence("sample");
        let file = f.mapped("sample");
        policy(&f, false, Some(vec!["*.txt".into()]));
        f.idle().await;
        if remote {
            f.drive.remove("sample")
        } else {
            fs::remove_file(&file).unwrap()
        }
        f.run(std::slice::from_ref(&old)).await;
        policy(&f, true, None);
        f.run(std::slice::from_ref(&old)).await;
        f.idle().await;
        assert_eq!(old, f.evidence("sample"));
        assert!(f.drive.requests().is_empty());
        if remote {
            assert_eq!(fs::read(file).unwrap(), b"first")
        } else {
            assert_eq!(f.drive.raw("sample"), b"first")
        }
    }
    let mut f = Fixture::new();
    f.drive = f.drive.with_content("docs", "temp", "work.tmp", "saved");
    policy(&f, true, None);
    f.pass().await;
    let evidence = f.evidence("temp");
    fs::remove_file(f.mapped("temp")).unwrap();
    f.run(&[evidence]).await;
    f.idle().await;
    assert_eq!(f.drive.requests(), [("A".into(), "trash", "temp".into())]);
}

#[tokio::test]
async fn t05_stream_retains_dirty_bytes_and_pins_across_restart() {
    private_volume!();
    use ports::{BlockCache, BlockKey, StagingArea};
    use revolution_drive_adapter_cache::DiskBlockCache;
    use revolution_drive_adapter_localfs::DiskStaging;
    use revolution_drive_application::streaming::{ROOT, StreamState, StreamingDrive};
    let f = Fixture::new();
    f.drive.rename("child", "hidden.tmp");
    let tokens = f.tokens();
    let base = f.tmp.path().join("staging");
    let cache_dir = f.tmp.path().join("cache");
    let pin = BlockKey {
        account: f.owner.id.clone(),
        file: DriveItemId::new("sample"),
        version: "v1".into(),
        index: 0,
    };
    for restart in [false, true] {
        let state = StreamState::new(revolution_drive_application::streaming::StreamConfig {
            new_file_quiet: std::time::Duration::ZERO,
            ..Default::default()
        });
        let cache = DiskBlockCache::open(&cache_dir, 8).unwrap();
        let staging = DiskStaging::open(&base, &f.owner.id).unwrap();
        let client = StreamingDrive::new(
            &tokens,
            &f.drive,
            &cache,
            &f.settings,
            &staging,
            &state,
            &f.owner,
            "copy".into(),
        );
        assert_eq!(client.recover().unwrap(), usize::from(restart));
        let root = client
            .lookup(ROOT, "My Drive")
            .await
            .unwrap()
            .unwrap()
            .attr
            .id;
        let docs = client.lookup(root, "Docs").await.unwrap().unwrap().attr.id;
        assert!(
            client
                .create(docs, "internal.revolution-drive-part")
                .await
                .is_err()
        );
        if !restart {
            let sub = client.lookup(docs, "Sub").await.unwrap().unwrap().attr.id;
            assert!(client.list(sub).await.unwrap().is_empty());
            assert!(client.rmdir(docs, "Sub").await.is_err());
            let trash = client.mkdir(ROOT, ".Trash-1000").await.unwrap().attr.id;
            let files = client.mkdir(trash, "files").await.unwrap().attr.id;
            assert!(client.rename(docs, "Sub", files, "Sub").await.is_err());
            assert!(f.drive.requests().is_empty());
            assert_eq!(f.drive.raw("child"), b"nested");
            cache.put(&pin, b"pinned").unwrap();
            cache.pin(&[(pin.account.clone(), pin.file.clone(), pin.version.clone())]);
            let node = client.create(docs, "working.tmp").await.unwrap().attr.id;
            client.write(node, 0, EDIT).unwrap();
            client.flush(node).await.unwrap();
        }
        cache.set_limit(0);
        cache
            .put(
                &BlockKey {
                    index: 1,
                    file: DriveItemId::new("other"),
                    ..pin.clone()
                },
                b"pressure",
            )
            .unwrap();
        assert_eq!(cache.get(&pin).unwrap().unwrap(), b"pinned");
        assert!(client.upload_pending().await.is_empty());
        let stage = staging.list().unwrap().remove(0);
        assert_eq!(staging.read_at(&stage.key, 0, EDIT.len()).unwrap(), EDIT);
        assert!(f.drive.requests().is_empty());
        if restart {
            client
                .rename(docs, "working.tmp", docs, "résumé.txt")
                .await
                .unwrap();
            assert_eq!(f.drive.raw("sample"), EDIT);
            assert_eq!(
                f.drive.requests(),
                [("A".into(), "update", "sample".into())]
            );
            assert!(client.upload_pending().await.is_empty());
            policy(&f, true, None);
            assert!(
                client
                    .create(docs, "internal.revolution-drive-part")
                    .await
                    .is_err()
            );
            let node = client.create(docs, "opt-in.tmp").await.unwrap().attr.id;
            client.write(node, 0, b"opted in").unwrap();
            client.flush(node).await.unwrap();
            let published = client.upload_pending().await;
            assert_eq!(published.len(), 1);
            assert!(published[0].1.is_ok());
            assert!(client.upload_pending().await.is_empty());
            assert!(f.drive.find("docs", "opt-in.tmp").is_some());
            assert_eq!(
                f.drive.requests(),
                [
                    ("A".into(), "update", "sample".into()),
                    ("A".into(), "create", "docs".into())
                ]
            );
            let temporary = f.drive.find("docs", "opt-in.tmp").unwrap();
            client
                .rename(docs, "opt-in.tmp", docs, "résumé.txt")
                .await
                .unwrap();
            assert!(client.upload_pending().await.is_empty());
            assert_eq!(f.drive.raw("sample"), b"opted in");
            assert_eq!(f.drive.raw(temporary.id.as_str()), b"opted in");
            assert!(f.drive.trashed().is_empty());
            assert_eq!(
                f.drive.requests(),
                [
                    ("A".into(), "update", "sample".into()),
                    ("A".into(), "create", "docs".into()),
                    ("A".into(), "update", "sample".into()),
                ]
            );
        }
    }
}

#[tokio::test]
async fn t06_replacement_before_session_sends_no_bytes() {
    private_volume!();
    let f = Fixture::new();
    f.pass().await;
    let file = f.mapped("sample");
    fs::write(&file, EDIT).unwrap();
    let target = file.clone();
    *f.drive.before_session.lock().unwrap() = Some(Box::new(move || replace_file(&target, EDIT)));
    let state = f.state();
    let result = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    assert!(!result.failures.is_empty());
    assert_eq!(f.drive.sent_parts.load(Ordering::Relaxed), 0);
    assert!(f.drive.requests().is_empty());
    assert_eq!(f.drive.raw("sample"), b"first");
    assert_eq!(fs::read(file).unwrap(), EDIT);
    let status = state.uploads().unwrap().remove(0);
    assert_eq!((status.writes, status.probes), (0, 0));
    assert_eq!(status.operation.attempts, 1);
}

#[tokio::test]
async fn b03_duplicate_after_approval_invalidates_the_pair() {
    private_volume!();
    let mut case = Recovery::interrupted(false).await;
    let mut r = case.review().await;
    case.choose(&mut r, Choice::Local);
    r.acknowledge();
    r.approve(&case.root, case.inventory().await).unwrap();
    case.unpause();
    case.f.drive = case
        .f
        .drive
        .with_content("docs", "dup", "résumé.txt", "other");
    let f = &case.f;
    let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    assert!(!report.conflicts.is_empty());
    assert_eq!(fs::read(&case.file).unwrap(), EDIT);
    assert_eq!(f.drive.raw("sample"), b"first");
    assert_eq!(f.drive.raw("dup"), b"other");
    assert!(f.drive.requests().is_empty());
    check_budget(&case.root, &case.op, "queued");
    assert!(!case.root.join("recovery/displaced").exists());
}

#[tokio::test]
async fn t02_custom_names_extensions_and_an_external_sentinel() {
    private_volume!();
    let mut f = Fixture::new();
    f.drive = f
        .drive
        .with_content("docs", "temp", "cloud.working", "private")
        .with_content("docs", "exact", "żółć", "other");
    policy(
        &f,
        false,
        Some(vec!["*.working".into(), "żółć".into(), "draft-?".into()]),
    );
    f.pass().await;
    assert!(!f.root.join("cloud.working").exists() && !f.root.join("żółć").exists());
    let sentinel = f.tmp.path().join("outside");
    fs::write(&sentinel, b"private sentinel").unwrap();
    std::os::unix::fs::symlink(&sentinel, f.root.join("link")).unwrap();
    for name in ["draft-ę", "żółć", "mine.working"] {
        fs::write(f.root.join(name), b"local").unwrap();
    }
    f.idle().await;
    assert!(f.drive.requests().is_empty());
    assert_eq!(fs::read(f.root.join("żółć")).unwrap(), b"local");
    assert_eq!(f.drive.raw("exact"), b"other");
    assert_eq!(f.drive.raw("temp"), b"private");
    assert_eq!(fs::read(&sentinel).unwrap(), b"private sentinel");
    assert!(f.drive.find("docs", "link").is_none());
    fs::rename(f.root.join("draft-ę"), f.root.join("draft-ęę")).unwrap();
    f.pass().await;
    f.idle().await;
    assert_eq!(f.drive.requests(), [("A".into(), "create", "docs".into())]);
    assert_eq!(
        f.drive
            .raw(f.drive.find("docs", "draft-ęę").unwrap().id.as_str()),
        b"local"
    );
    assert_eq!(fs::read(&sentinel).unwrap(), b"private sentinel");
}

#[tokio::test]
async fn b04_converged_versions_refresh_the_verified_mapping() {
    private_volume!();
    let f = Fixture::new();
    f.pass().await;
    let path = f.mapped("sample");
    let root = f.tmp.path().join("profile");
    f.state().create_backup().unwrap();
    replace_file(&path, b"both changed");
    f.drive.set_content("sample", "both changed");
    lose(&root, true);
    let mut r = recovery::compare(&root, capture(&f, &root).await).unwrap();
    assert!(r.rows().is_empty() && !r.ready());
    r.acknowledge();
    r.approve(&root, capture(&f, &root).await).unwrap();
    f.check("sample", "résumé.txt", b"both changed");
    f.idle().await;
    assert!(f.drive.requests().is_empty() && !root.join("recovery/displaced").exists());
}

#[tokio::test]
async fn b03_selection_replaced_above_a_preserved_parent() {
    private_volume!();
    let f = Fixture::new();
    f.pass().await;
    let path = f.mapped("child");
    let root = f.tmp.path().join("profile");
    f.state().create_backup().unwrap();
    replace_file(&path, EDIT);
    lose(&root, true);
    let mut r = recovery::compare(&root, capture(&f, &root).await).unwrap();
    assert_eq!(r.inspect(&[0], Choice::Local), [0]);
    r.decide(&root, &[0], Choice::Local).unwrap();
    r.acknowledge();
    r.approve(&root, capture(&f, &root).await).unwrap();
    let old = f.tmp.path().join("moved");
    fs::rename(&f.root, &old).unwrap();
    fs::create_dir(&f.root).unwrap();
    for entry in fs::read_dir(old).unwrap() {
        let entry = entry.unwrap();
        fs::rename(entry.path(), f.root.join(entry.file_name())).unwrap();
    }
    let report = f.pass().await;
    assert!(!report.conflicts.is_empty());
    assert_eq!(fs::read(path).unwrap(), EDIT);
    assert_eq!(f.drive.raw("child"), b"nested");
    assert!(f.drive.requests().is_empty() && !root.join("recovery/displaced").exists());
}

#[tokio::test]
async fn b06_approved_copy_rechecks_policy_and_cloud_occupancy() {
    private_volume!();
    for fault in ["policy", "occupied", "both"] {
        let mut case = Recovery::interrupted(false).await;
        let mut r = case.review().await;
        case.choose(&mut r, Choice::Both);
        let copy = r.rows()[0].detail.copy.clone().unwrap();
        let name = copy.file_name().unwrap().to_str().unwrap();
        r.acknowledge();
        r.approve(&case.root, case.inventory().await).unwrap();
        if fault != "occupied" {
            policy(&case.f, false, Some(vec![name.into()]));
        }
        if fault != "policy" {
            case.f.drive = case.f.drive.with_content("docs", "taken", name, "occupied");
        }
        case.unpause();
        let report = case.f.pass().await;
        assert!(!report.conflicts.is_empty());
        assert_eq!(fs::read(&case.file).unwrap(), EDIT);
        assert_eq!(case.f.drive.raw("sample"), b"first");
        assert!(!case.f.root.join(name).exists());
        assert!(
            case.f.drive.requests().is_empty() && !case.root.join("recovery/displaced").exists()
        );
        check_budget(&case.root, &case.op, "preserved");
    }
}

#[tokio::test]
async fn t04_unchanged_filtered_mapping_survives_recovery() {
    private_volume!();
    for changed in [false, true] {
        let mut f = Fixture::new();
        f.drive = f.drive.with_content("docs", "temp", "work.tmp", "same");
        policy(&f, true, None);
        f.pass().await;
        let path = f.mapped("temp");
        let prior = f.evidence("temp");
        policy(&f, false, None);
        f.idle().await;
        f.state().create_backup().unwrap();
        let root = f.tmp.path().join("profile");
        if changed {
            fs::write(&path, EDIT).unwrap();
        }
        lose(&root, true);
        let mut r = recovery::compare(&root, capture(&f, &root).await).unwrap();
        assert!(!r.ready());
        r.acknowledge();
        if changed {
            assert!(!r.ready() && r.unresolved() > 0);
            assert!(r.rows().iter().all(|d| !d.allows(Choice::Local)));
            assert_eq!(fs::read(&path).unwrap(), EDIT);
        } else {
            assert!(r.rows().is_empty());
            r.approve(&root, capture(&f, &root).await).unwrap();
            assert_eq!(f.evidence("temp"), prior);
            assert!(
                f.state()
                    .filtered(&f.owner.id)
                    .unwrap()
                    .contains(&prior.1.id)
            );
            f.idle().await;
        }
        assert_eq!(f.drive.raw("temp"), b"same");
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn t03_former_temporary_mapping_does_not_hide_the_final_save() {
    private_volume!();
    for (replace, enabled) in [(false, false), (true, false), (true, true)] {
        let mut f = Fixture::new();
        f.drive = f.drive.with_content("docs", "temp", "work.tmp", "draft");
        policy(&f, true, None);
        f.pass().await;
        let original = f.evidence("temp");
        let source = f.mapped("temp");
        policy(&f, enabled, None);
        f.idle().await;
        fs::write(&source, EDIT).unwrap();
        let dest = if replace {
            f.mapped("sample")
        } else {
            f.root.join("final.pdf")
        };
        fs::rename(source, &dest).unwrap();
        f.pass().await;
        f.idle().await;
        assert_eq!(f.evidence("temp"), original);
        assert_eq!(f.drive.raw("temp"), b"draft");
        let (action, target) = if replace {
            f.check("sample", "résumé.txt", EDIT);
            ("update", "sample")
        } else {
            let item = f.drive.find("docs", "final.pdf").unwrap();
            f.check(item.id.as_str(), "final.pdf", EDIT);
            ("create", "docs")
        };
        assert_eq!(f.drive.requests(), [("A".into(), action, target.into())]);
    }
}

#[tokio::test]
async fn t04_filtered_uncertain_create_still_protects_the_moved_source() {
    private_volume!();
    for replace in [false, true] {
        let f = Fixture::new();
        policy(&f, true, None);
        f.pass().await;
        let source = f.root.join("work.tmp");
        fs::write(&source, EDIT).unwrap();
        f.drive.lose_response.store(true, Ordering::Relaxed);
        let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert_eq!(report.failures.len(), 1);
        let before = f.state().uploads().unwrap();
        assert_eq!(before[0].operation.phase, "uncertain");
        policy(&f, false, None);
        let destination = if replace {
            f.mapped("sample")
        } else {
            replace_file(&source, EDIT);
            f.root.join("final.pdf")
        };
        fs::rename(source, &destination).unwrap();
        f.idle().await;
        f.idle().await;
        assert_eq!(f.drive.requests(), [("A".into(), "create", "docs".into())]);
        assert_eq!(f.drive.raw("sample"), b"first");
        assert_eq!(fs::read(destination).unwrap(), EDIT);
        assert_eq!(before, f.state().uploads().unwrap());
    }
}

#[tokio::test]
async fn t04_manual_retry_requires_the_exact_bound_source() {
    private_volume!();
    use ports::AccountRepository;
    use revolution_drive_composition::{LocalServices, problems::Request};
    let f = Fixture::new();
    f.pass().await;
    let file = f.mapped("sample");
    replace_file(&file, EDIT);
    f.drive.fail_uploads.store(true, Ordering::Relaxed);
    for round in 0..4 {
        if round > 0 {
            f.advance_upload_deadline();
        }
        let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await
            .unwrap();
        assert_eq!(report.failures.len(), 1);
    }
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
    let prior = services.state.uploads().unwrap();
    assert!(prior[0].terminal);
    let held = f.tmp.path().join("held");
    fs::rename(&file, &held).unwrap();
    fs::write(&file, EDIT).unwrap();
    let lang = revolution_drive_i18n::Localizer::new("en-US");
    assert!(services.request_retry(&snapshot, issue, &lang).is_err());
    assert_eq!(services.state.uploads().unwrap(), prior);
    fs::rename(held, &file).unwrap();
    services.request_retry(&snapshot, issue, &lang).unwrap();
    assert!(!services.state.uploads().unwrap()[0].terminal);
    assert_eq!(f.drive.requests().len(), 4);
}

#[tokio::test]
async fn t05_numbered_stream_edit_stays_filtered_across_remount() {
    private_volume!();
    use ports::StagingArea;
    use revolution_drive_adapter_cache::DiskBlockCache;
    use revolution_drive_adapter_localfs::DiskStaging;
    use revolution_drive_application::streaming::{
        IndexedDrive, ROOT, StreamState, StreamingDrive,
    };
    let f = Fixture::new();
    let tokens = f.tokens();
    let drive = f.drive.with_content("sub", "another", "inner", "other");
    let log = drive.mutation_log();
    let (_lease, index) = Profile::initialize(&f.tmp.path().join("profile")).unwrap();
    let drive = IndexedDrive::new(
        drive,
        index,
        f.owner.id.clone(),
        fakes::InMemoryAccounts::with([f.owner.clone()]),
    );
    for restart in [false, true] {
        let cache = DiskBlockCache::open(f.tmp.path().join("cache"), 128).unwrap();
        let staging = DiskStaging::open(&f.tmp.path().join("staging"), &f.owner.id).unwrap();
        let state = StreamState::new(Default::default());
        let client = StreamingDrive::new(
            &tokens,
            &drive,
            &cache,
            &f.settings,
            &staging,
            &state,
            &f.owner,
            "copy".into(),
        );
        assert_eq!(client.recover().unwrap(), usize::from(restart));
        if !restart {
            let root = client
                .lookup(ROOT, "My Drive")
                .await
                .unwrap()
                .unwrap()
                .attr
                .id;
            let docs = client.lookup(root, "Docs").await.unwrap().unwrap().attr.id;
            let sub = client.lookup(docs, "Sub").await.unwrap().unwrap().attr.id;
            let node = client
                .lookup(sub, "inner (2)")
                .await
                .unwrap()
                .unwrap()
                .attr
                .id;
            client.open_write(node, true).await.unwrap();
            client.write(node, 0, EDIT).unwrap();
            let mut s = f.settings.load().unwrap();
            s.temporary = revolution_drive_domain::local_name::TemporaryFiles::new(
                false,
                vec!["inner (2)".into()],
            )
            .unwrap();
            f.settings.save(&s).unwrap();
            client.flush(node).await.unwrap();
        }
        assert!(client.upload_pending().await.is_empty());
        let stage = staging.list().unwrap().remove(0);
        assert_eq!(staging.read_at(&stage.key, 0, EDIT.len()).unwrap(), EDIT);
        assert!(log().is_empty());
    }
}

#[tokio::test]
async fn t04_interruption_before_enqueue_preserves_the_digest_recheck() {
    private_volume!();
    let f = std::sync::Arc::new(Fixture::new());
    f.pass().await;
    let path = f.mapped("sample");
    let timestamp = fs::metadata(&path).unwrap().modified().unwrap();
    policy(&f, false, Some(vec!["*.txt".into()]));
    f.idle().await;
    fs::write(&path, b"other").unwrap();
    fs::File::open(&path)
        .unwrap()
        .set_modified(timestamp)
        .unwrap();
    policy(&f, true, None);
    let worker = f.clone();
    let interrupted = tokio::spawn(async move {
        SyncAccount::new(
            &worker.tokens(),
            &worker.drive,
            &Filesystem,
            &worker.settings,
            &worker.state(),
        )
        .execute(&worker.owner, &SyncOptions::default(), &|_| {
            panic!("interrupted at first progress")
        })
        .await
    })
    .await;
    assert!(interrupted.unwrap_err().is_panic());
    assert!(f.drive.requests().is_empty() && f.state().pending(&f.owner.id).unwrap().is_empty());
    assert!(
        f.state()
            .filtered(&f.owner.id)
            .unwrap()
            .contains(&DriveItemId::new("sample"))
    );
    f.pass().await;
    f.idle().await;
    f.check("sample", "résumé.txt", b"other");
    assert_eq!(
        f.drive.requests(),
        [("A".into(), "update", "sample".into())]
    );
    assert!(f.state().filtered(&f.owner.id).unwrap().is_empty());
}

#[tokio::test]
async fn t06_selection_replaced_during_reviewed_preflight_sends_no_parts() {
    private_volume!();
    let f = Fixture::new();
    f.pass().await;
    let path = f.mapped("child");
    let root = f.tmp.path().join("profile");
    f.state().create_backup().unwrap();
    replace_file(&path, EDIT);
    lose(&root, true);
    let mut r = recovery::compare(&root, capture(&f, &root).await).unwrap();
    assert_eq!(r.inspect(&[0], Choice::Local), [0]);
    r.decide(&root, &[0], Choice::Local).unwrap();
    r.acknowledge();
    r.approve(&root, capture(&f, &root).await).unwrap();
    let old = f.tmp.path().join("moved");
    let selected = f.root.clone();
    *f.drive.before_session.lock().unwrap() = Some(Box::new(move || {
        fs::rename(&selected, &old).unwrap();
        fs::create_dir(&selected).unwrap();
        for entry in fs::read_dir(old).unwrap() {
            let entry = entry.unwrap();
            fs::rename(entry.path(), selected.join(entry.file_name())).unwrap();
        }
    }));
    let report = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
        .execute(&f.owner, &SyncOptions::default(), &|_| {})
        .await
        .unwrap();
    assert!(!report.failures.is_empty());
    assert_eq!(f.drive.sent_parts.load(Ordering::Relaxed), 0);
    assert_eq!(f.drive.raw("child"), b"nested");
    assert_eq!(fs::read(path).unwrap(), EDIT);
    assert!(f.drive.requests().is_empty());
}

#[tokio::test]
async fn t05_protected_parent_holds_recovered_stages_and_open_handles() {
    private_volume!();
    use ports::StagingArea;
    use revolution_drive_adapter_cache::DiskBlockCache;
    use revolution_drive_adapter_localfs::DiskStaging;
    use revolution_drive_application::streaming::{ROOT, StreamState, StreamingDrive};
    for existing in [false, true] {
        let f = Fixture::new();

        let tokens = f.tokens();
        let base = f.tmp.path().join("staging");
        let cache_dir = f.tmp.path().join("cache");
        for restart in [false, true] {
            let state = StreamState::new(revolution_drive_application::streaming::StreamConfig {
                new_file_quiet: std::time::Duration::ZERO,
                ..Default::default()
            });
            let cache = DiskBlockCache::open(&cache_dir, 8).unwrap();
            let staging = DiskStaging::open(&base, &f.owner.id).unwrap();
            let client = StreamingDrive::new(
                &tokens,
                &f.drive,
                &cache,
                &f.settings,
                &staging,
                &state,
                &f.owner,
                "copy".into(),
            );
            assert_eq!(client.recover().unwrap(), usize::from(restart));

            if !restart {
                let root = client
                    .lookup(ROOT, "My Drive")
                    .await
                    .unwrap()
                    .unwrap()
                    .attr
                    .id;
                let docs = client.lookup(root, "Docs").await.unwrap().unwrap().attr.id;
                let held = client
                    .lookup(docs, "résumé.txt")
                    .await
                    .unwrap()
                    .unwrap()
                    .attr
                    .id;
                let sub = client.lookup(docs, "Sub").await.unwrap().unwrap().attr.id;
                let node = if existing {
                    let child = client.lookup(sub, "inner").await.unwrap().unwrap().attr.id;
                    client.open_write(child, true).await.unwrap();
                    child
                } else {
                    client.create(sub, "working.tmp").await.unwrap().attr.id
                };
                client.write(node, 0, EDIT).unwrap();
                policy(&f, false, Some(vec!["inner".into(), "*.tmp".into()]));
                client.flush(node).await.unwrap();
                assert!(client.upload_pending().await.is_empty());
                f.drive.rename("docs", "cache.revolution-drive-part");
                policy(&f, true, None);
                assert!(client.read(held, 0, 4).await.is_err());
                assert_eq!(f.drive.range_calls.load(Ordering::Relaxed), 0);
                assert!(client.mkdir(sub, "folder").await.is_err());
            }
            assert!(matches!(
                client.upload_pending().await.as_slice(),
                [(_, Err(_))]
            ));
            let stage = staging.list().unwrap().remove(0);
            assert_eq!(staging.read_at(&stage.key, 0, EDIT.len()).unwrap(), EDIT);
            assert!(f.drive.requests().is_empty());
            assert_eq!(f.drive.raw("child"), b"nested");
        }
    }
}

#[tokio::test]
async fn t03_protected_directory_move_holds_the_mapped_subtree() {
    private_volume!();
    let f = Fixture::new();
    f.pass().await;
    let old = [f.evidence("sub"), f.evidence("child")];
    let path = f.root.join("Sub.revolution-drive-part");
    fs::rename(f.root.join("Sub"), &path).unwrap();
    for enabled in [false, true] {
        policy(&f, enabled, None);
        f.run(&old).await;
        f.idle().await;
        assert_eq!(f.evidence("sub"), old[0]);
        assert_eq!(f.evidence("child"), old[1]);
        assert_eq!(fs::read(path.join("inner")).unwrap(), b"nested");
        assert_eq!(f.drive.raw("child"), b"nested");
        assert!(f.drive.requests().is_empty());
        assert!(!f.root.join("Sub").exists());
    }
    fs::rename(path, f.root.join("Sub")).unwrap();
    f.idle().await;
    assert!(f.state().filtered(&f.owner.id).unwrap().is_empty());
}

#[tokio::test]
async fn t02_selected_descendant_cannot_bypass_a_truncated_protected_ancestor() {
    private_volume!();
    let f = Fixture::new();
    f.drive.rename(
        "docs",
        &format!("{}.revolution-drive-part", "x".repeat(240)),
    );
    let mut settings = f.settings.load().unwrap();
    settings.deselect(&f.owner.id, &DriveItemId::new("docs"));
    settings.select(&f.owner.id, DriveItemId::new("sub"));
    for enabled in [false, true] {
        settings.temporary.enabled = enabled;
        f.settings.save(&settings).unwrap();
        let result = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await;
        assert!(result.is_err());
        assert!(f.state().items(&f.owner.id).unwrap().is_empty());
        assert!(!f.root.parent().unwrap().exists());
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn t04_rule_change_precedes_disappearance_of_a_numbered_mapping() {
    private_volume!();
    use ports::AccountRepository;
    use revolution_drive_adapter_config::TomlAccountRepository;
    use revolution_drive_composition::LocalServices;
    use revolution_drive_domain::local_name::TemporaryFiles;
    for removed in ["none", "cloud", "local"] {
        let mut f = Fixture::new();
        f.drive = f.drive.with_content("sub", "another", "inner", "other");
        f.pass().await;
        let old = f.evidence("child");
        let file = f.mapped("child");
        assert!(file.ends_with("inner (2)"));
        let root = f.tmp.path().join("profile");
        {
            let (state, index) = Profile::initialize(&root).unwrap();
            let accounts = TomlAccountRepository::new(f.tmp.path().join("accounts.toml"));
            accounts.save(&f.owner).unwrap();
            let settings = TomlSettingsRepository::new(
                f.tmp.path().join("settings.toml"),
                f.settings.load().unwrap(),
            );
            let services = LocalServices {
                accounts,
                settings,
                fs: Filesystem,
                state,
                index: index.into(),
            };
            let filtered = TemporaryFiles::new(false, vec!["inner".into()]).unwrap();
            services
                .set_temporary_files(&TemporaryFiles::default(), filtered.clone())
                .unwrap();
            assert!(
                services
                    .state
                    .filtered(&f.owner.id)
                    .unwrap()
                    .contains(&old.1.id)
            );
            match removed {
                "cloud" => f.drive.remove("child"),
                "local" => {
                    fs::remove_file(&file).unwrap();
                    services
                        .set_temporary_files(&filtered, TemporaryFiles::default())
                        .unwrap();
                }
                _ => {}
            }
        }
        f.run(std::slice::from_ref(&old)).await;
        f.idle().await;
        if removed == "none" {
            f.state().create_backup().unwrap();
            lose(&root, true);
            let mut r = recovery::compare(&root, capture(&f, &root).await).unwrap();
            assert!(r.rows().is_empty());
            r.acknowledge();
            r.approve(&root, capture(&f, &root).await).unwrap();
        }
        assert_eq!(old, f.evidence("child"));
        if removed != "local" {
            assert_eq!(fs::read(file).unwrap(), b"nested");
        }
        if removed != "cloud" {
            assert_eq!(f.drive.raw("child"), b"nested");
        }
        assert!(f.drive.requests().is_empty());
    }
}

#[tokio::test]
async fn b06_equal_edits_with_a_shared_long_prefix_reserve_distinct_copies() {
    private_volume!();
    let first = format!("{}a", "x".repeat(242));
    let mut second = format!("{}b", "x".repeat(242));
    for collision in [false, true] {
        let mut f = Fixture::new();
        f.drive.rename("sample", &first);
        f.drive = f.drive.with_content("docs", "another", &second, "second");
        f.pass().await;
        let root = f.tmp.path().join("profile");
        f.state().create_backup().unwrap();
        for id in ["sample", "another"] {
            fs::write(f.mapped(id), EDIT).unwrap();
        }
        lose(&root, true);
        let mut r = recovery::compare(&root, capture(&f, &root).await).unwrap();
        assert_eq!(r.rows().len(), 2);
        if collision {
            assert!(
                r.rows()
                    .iter()
                    .all(|d| d.allows(Choice::Local) && !d.allows(Choice::Both))
            );
            assert!(r.inspect(&[0, 1], Choice::Both).is_empty());
            r.acknowledge();
            assert!(!r.ready());
            assert!(f.drive.requests().is_empty());
            assert_eq!(fs::read(f.root.join(&first)).unwrap(), EDIT);
            assert_eq!(fs::read(f.root.join(&second)).unwrap(), EDIT);
            continue;
        }
        let copies: Vec<_> = r
            .rows()
            .iter()
            .map(|d| {
                d.detail
                    .copy
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_ne!(copies[0], copies[1]);
        assert_eq!(r.inspect(&[0, 1], Choice::Both), [0, 1]);
        assert_eq!(r.decide(&root, &[0, 1], Choice::Both).unwrap(), 2);
        r.acknowledge();
        r.approve(&root, capture(&f, &root).await).unwrap();
        assert_eq!(f.pass().await.downloaded, 2);
        assert!(f.drive.requests().is_empty());
        assert_eq!(f.pass().await.uploaded, 2);
        f.idle().await;
        assert_eq!(f.drive.requests().len(), 2);
        f.check("sample", &first, b"first");
        f.check("another", &second, b"second");
        for name in &copies {
            let item = f.drive.find("docs", name).unwrap();
            f.check(item.id.as_str(), name, EDIT);
        }
        // A shorter, literal source name can still spell the generated stem.
        // On the next fixture both proposals must be unavailable.
        second = copies[0].rsplit_once('.').unwrap().0.to_owned();
    }
}

#[tokio::test]
async fn t03_remote_rename_chain_into_a_filtered_path_preserves_every_copy() {
    private_volume!();
    let mut f = Fixture::new();
    f.drive = f
        .drive
        .with_content("docs", "another", "v2.pdf", "second")
        .with_content("docs", "third", "v3.pdf", "third");
    f.pass().await;
    let prior = [
        f.evidence("sample"),
        f.evidence("another"),
        f.evidence("third"),
    ];
    f.drive.rename("sample", "résumé.txt~");
    f.drive.rename("another", "résumé.txt");
    f.drive.rename("third", "v2.pdf");
    for _ in 0..2 {
        let report = f.pass().await;
        assert_eq!(
            (
                report.removed,
                report.moved,
                report.downloaded,
                report.trashed,
                report.uploaded
            ),
            (0, 0, 0, 0, 0)
        );
        assert_eq!(
            prior,
            [
                f.evidence("sample"),
                f.evidence("another"),
                f.evidence("third")
            ]
        );
        assert!(f.drive.requests().is_empty());
        f.check("sample", "résumé.txt", b"first");
        f.check("another", "v2.pdf", b"second");
        f.check("third", "v3.pdf", b"third");
    }
}

#[tokio::test]
async fn t04_filtered_generated_shortcut_can_only_return_with_verified_bytes() {
    private_volume!();
    for edited in [false, true] {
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
        let prior = f.evidence("native");
        let path = f.mapped("native");
        let mut bytes = fs::read(&path).unwrap();
        policy(&f, false, Some(vec!["*.html".into()]));
        f.idle().await;
        assert!(
            f.state()
                .filtered(&f.owner.id)
                .unwrap()
                .contains(&prior.1.id)
        );
        if edited {
            bytes[0] = b'!';
            fs::write(&path, &bytes).unwrap();
            fs::File::open(&path)
                .unwrap()
                .set_modified(prior.1.local_modified)
                .unwrap();
        } else {
            let root = f.tmp.path().join("profile");
            f.state().create_backup().unwrap();
            lose(&root, true);
            let mut r = recovery::compare(&root, capture(&f, &root).await).unwrap();
            assert!(r.rows().is_empty());
            assert!(!r.ready());
            r.acknowledge();
            r.approve(&root, capture(&f, &root).await).unwrap();
        }
        policy(&f, false, None);
        for _ in 0..2 {
            let pass = f.pass().await;
            assert_eq!(pass.conflicts.iter().any(|c| c.path == path), edited);
            assert_eq!(
                f.state()
                    .filtered(&f.owner.id)
                    .unwrap()
                    .contains(&prior.1.id),
                edited
            );
            assert_eq!(
                (pass.removed, pass.downloaded, pass.uploaded, pass.trashed),
                (0, 0, 0, 0)
            );
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert_eq!(f.evidence("native"), prior);
            assert!(f.drive.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn t03_suppressed_folder_move_never_publishes_to_the_previous_parent() {
    private_volume!();
    let mut f = Fixture::new();
    f.drive = f.drive.with_folder("docs", "private", "Private");
    f.pass().await;
    let old = [f.evidence("sub"), f.evidence("child")];
    let moved = f.root.join("Private/Sub");
    fs::rename(f.root.join("Sub"), &moved).unwrap();
    fs::write(moved.join("draft.tmp"), b"draft").unwrap();
    fs::write(moved.join("final.txt"), EDIT).unwrap();
    for _ in 0..2 {
        let report = f.pass().await;
        assert_eq!(
            (
                report.removed,
                report.moved,
                report.downloaded,
                report.trashed,
                report.uploaded,
                report.moved_in_drive
            ),
            (0, 0, 0, 0, 0, 0)
        );
        assert_eq!(old, [f.evidence("sub"), f.evidence("child")]);
        assert!(f.drive.find("docs", "Sub").is_some());
        assert!(f.drive.find("sub", "final.txt").is_none());
        assert_eq!(fs::read(moved.join("final.txt")).unwrap(), EDIT);
        assert!(f.drive.requests().is_empty());
    }
    fs::remove_file(moved.join("draft.tmp")).unwrap();
    f.pass().await;
    f.idle().await;
    assert_eq!(
        f.drive.requests(),
        [
            ("A".into(), "move", "sub".into()),
            ("A".into(), "create", "sub".into())
        ]
    );
    assert!(f.drive.find("private", "Sub").is_some());
    let saved = f.drive.find("sub", "final.txt").unwrap();
    assert_eq!(f.drive.raw(saved.id.as_str()), EDIT);
}

#[tokio::test]
async fn up02_stop_before_and_after_binding_keeps_one_identity_across_processes() {
    private_volume!();
    use std::os::unix::process::ExitStatusExt;
    if std::env::var_os(CHILD).is_some() {
        return worker().await;
    }
    for mode in ["before", "bound", "sending", "restore"] {
        let f = Fixture::new();
        f.pass().await;
        f.state().create_backup().unwrap();
        let file = f.root.join("reserved.bin");
        fs::write(&file, b"local").unwrap();
        let root = f.tmp.path().join("profile");
        let mut child=Command::new(std::env::current_exe().unwrap())
            .args(["--exact","queued_edit::up02_stop_before_and_after_binding_keeps_one_identity_across_processes","--nocapture"])
            .env(CHILD,mode).env("TMPDIR",f.tmp.path()).current_dir(f.tmp.path())
            .stdout(Stdio::piped()).spawn().unwrap();
        let reached = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .any(|l| l.unwrap().ends_with("reserved-before-transport"));
        assert!(reached, "{mode}");
        let other = f.state();
        assert!(other.try_lock(&f.owner.id).unwrap().is_none());
        let op = other.pending(&f.owner.id).unwrap().remove(0);
        let id = op.planned.clone();
        assert_eq!(id.is_some(), mode != "before");
        assert_eq!(op.attempts, u32::from(mode == "sending"));
        assert!(other.retry_upload(&op).is_err());
        let rescan = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &other)
            .execute(&f.owner, &SyncOptions::default(), &|_| {})
            .await;
        assert!(matches!(
            rescan,
            Err(revolution_drive_application::AppError::SyncInProgress(_))
        ));
        assert!(other.retry_upload(&op).is_err());
        assert_eq!(
            other.pending(&f.owner.id).unwrap().as_slice(),
            std::slice::from_ref(&op)
        );
        assert!(f.drive.id_batches.lock().unwrap().is_empty());
        assert!(f.drive.requests().is_empty());
        assert!(
            other
                .items(&f.owner.id)
                .unwrap()
                .iter()
                .all(|i| Some(&i.id) != id.as_ref())
        );
        drop(other);
        child.kill().unwrap();
        assert_eq!(child.wait().unwrap().signal(), Some(9));
        if mode == "restore" {
            // The previous backup predates the create. Only independent
            // replay can supply this exact assignment.
            fs::remove_file(root.join("state.sqlite3")).unwrap();
            assert!(Profile::open(&root).is_err());
            let inventory = capture(&f, &root).await;
            let mut r = recovery::compare(&root, inventory).unwrap();
            r.acknowledge();
            assert!(!r.ready());
            let candidate = fs::read_dir(root.join("recovery"))
                .unwrap()
                .filter_map(|d| {
                    let p = d.unwrap().path().join("candidate/state.sqlite3");
                    p.is_file().then_some(p)
                })
                .next()
                .unwrap();
            let db = rusqlite::Connection::open_with_flags(
                candidate,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            assert!(db.prepare("SELECT 1 FROM operations WHERE operation_id=? AND item_id=? AND attempts=0 AND phase='queued' AND result_id IS NULL AND revision LIKE 'drive-create/1/%'").unwrap().exists(rusqlite::params![op.id,id.unwrap().as_str()]).unwrap());
        } else if mode == "sending" {
            let u = f.state().uploads().unwrap().remove(0);
            assert_eq!(u.operation.planned, id);
            assert_eq!(u.operation.phase, "uncertain");
            f.advance_upload_deadline();
            f.pass().await;
            let u = f.state().uploads().unwrap().remove(0);
            assert_eq!(u.operation.planned, id);
            assert_eq!((u.writes, u.probes), (1, 1));
            assert!(f.drive.id_batches.lock().unwrap().is_empty());
        } else {
            assert_eq!(f.pass().await.uploaded, 1);
            f.idle().await;
            let remote = f.drive.find("docs", "reserved.bin").unwrap();
            f.check(remote.id.as_str(), "reserved.bin", b"local");
            if let Some(id) = id {
                assert_eq!(remote.id, id);
            }
            assert_eq!(
                f.drive.id_batches.lock().unwrap().len(),
                usize::from(mode == "before")
            );
            assert_eq!(f.drive.requests().len(), 1);
            continue;
        }
        assert!(f.drive.requests().is_empty());
        assert_eq!(fs::read(&file).unwrap(), b"local");
    }
}

#[tokio::test]
async fn up14_reserved_namesake_blocks_adoption_and_child_upload_after_restart() {
    private_volume!();
    use std::os::unix::process::ExitStatusExt;
    if std::env::var_os(CHILD).is_some() {
        return worker().await;
    }
    for mode in [
        "before-folder",
        "before-file",
        "reserved-folder",
        "retry-folder",
        "reserved-file",
    ] {
        let mut f = Fixture::new();
        f.pass().await;
        let path = f.root.join("pending");
        let folder = mode.ends_with("-folder");
        if folder {
            fs::create_dir(&path).unwrap();
        } else {
            fs::write(&path, EDIT).unwrap();
        }
        if mode == "retry-folder" {
            f.drive.retry_folder.store(true, Ordering::Relaxed);
            let report =
                SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
                    .execute(&f.owner, &SyncOptions::default(), &|_| {})
                    .await
                    .unwrap();
            assert_eq!(report.failures.len(), 1);
            f.advance_upload_deadline();
        } else {
            let mut child=Command::new(std::env::current_exe().unwrap())
                .args(["--exact","queued_edit::up14_reserved_namesake_blocks_adoption_and_child_upload_after_restart","--nocapture"])
                .env(CHILD,mode).env("TMPDIR",f.tmp.path()).current_dir(f.tmp.path())
                .stdout(Stdio::piped()).spawn().unwrap();
            assert!(
                BufReader::new(child.stdout.take().unwrap())
                    .lines()
                    .any(|l| l.unwrap().ends_with("reserved-before-transport")),
                "{mode}"
            );
            child.kill().unwrap();
            assert_eq!(child.wait().unwrap().signal(), Some(9));
        }
        let pending = f.state().pending(&f.owner.id).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].planned.is_some(), !mode.starts_with("before-"));
        assert_eq!(
            pending[0].phase,
            if mode == "retry-folder" {
                "retry"
            } else {
                "queued"
            }
        );
        let prior = f.state().items(&f.owner.id).unwrap();
        // Only the rejected attempt ran in this process. Allocations by the
        // killed worker belong to its own simulator.
        let prior_batches = f.drive.id_batches.lock().unwrap().clone();
        assert_eq!(
            prior_batches,
            if mode == "retry-folder" {
                vec![1]
            } else {
                vec![]
            }
        );
        let local = if folder {
            f.drive = f.drive.with_folder("docs", "namesake", "pending");
            let file = path.join("private.txt");
            fs::write(&file, EDIT).unwrap();
            file
        } else {
            f.drive = f
                .drive
                .with_content("docs", "namesake", "pending", "unsent local revision");
            path.clone()
        };
        for _ in 0..2 {
            let report =
                SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &f.state())
                    .execute(&f.owner, &SyncOptions::default(), &|_| {})
                    .await
                    .unwrap();
            assert!(
                report.failures.is_empty(),
                "{mode} {} failures, writes {:?}, bound to other ID {}",
                report.failures.len(),
                f.drive.requests(),
                f.state()
                    .items(&f.owner.id)
                    .unwrap()
                    .iter()
                    .any(|i| i.id.as_str() == "namesake")
            );
            assert!(
                f.drive.requests().is_empty(),
                "{mode} {:?}",
                f.drive.requests()
            );
            assert!(report.conflicts.iter().any(|c| c.path == path), "{mode}");
            assert_eq!(fs::read(&local).unwrap(), EDIT);
            assert_eq!(f.state().pending(&f.owner.id).unwrap(), pending);
            assert_eq!(*f.drive.id_batches.lock().unwrap(), prior_batches);
            assert_eq!(f.state().items(&f.owner.id).unwrap(), prior);
        }
    }
}

const ALARM_CHILD: &str = "RD_PROCESS_ALARM";

fn competing_observers(root: &Path) {
    // Each child has opened the installation before either may observe.
    let mut peers = Vec::new();
    for account in ["second", "third"] {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "queued_edit::process_alarm_between_claim_and_effect",
                "--nocapture",
            ])
            .env(ALARM_CHILD, account)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        assert!(
            (&mut output)
                .lines()
                .map_while(Result::ok)
                .any(|s| s.contains("observer-ready"))
        );
        peers.push((child, output));
    }
    for (child, _) in &mut peers {
        child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    }
    for (mut child, mut output) in peers {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut output, &mut text).unwrap();
        assert!(
            child.wait().unwrap().success() && text.contains("1 passed"),
            "{text}"
        );
    }
}

#[tokio::test]
async fn process_alarm_between_claim_and_effect() {
    private_volume!();
    use ports::{BlockCache, BlockKey, FileWriter};
    use revolution_drive_adapter_cache::DiskBlockCache;
    use revolution_drive_application::mass_changes::MassStatus;
    if let Ok(account) = std::env::var(ALARM_CHILD) {
        assert!(matches!(account.as_str(), "second" | "third"));
        let root = std::env::current_dir().unwrap();
        assert!(root.ends_with("profile"));
        let state = Profile::open(&root).unwrap().0;
        println!("observer-ready");
        std::io::stdout().flush().unwrap();
        let mut go = String::new();
        std::io::stdin().read_line(&mut go).unwrap();
        assert_eq!(go.trim(), "go");
        let files = (0..50)
            .map(|id| {
                (
                    ports::MassFile::item("shared", &DriveItemId::new(id.to_string())).unwrap(),
                    Change::Deletion,
                )
            })
            .collect::<Vec<_>>();
        assert!(state.observe(&AccountId::new(account), &files).is_err());
        return;
    }
    let f = Fixture::new();
    f.pass().await;
    let root = f.tmp.path().join("profile");
    let victim = f.mapped("sample");
    let evidence = f.evidence("sample");
    fs::remove_file(&victim).unwrap();
    let state = AtDispatch {
        state: f.state(),
        drive: &f.drive,
        alarm: Some(&root),
        edit: None,
        reparent: None,
        download_change: None,
        at_capacity: None,
    };
    let saved = state.items(&f.owner.id).unwrap();
    let peer = f.state();
    let cache = DiskBlockCache::open(f.tmp.path().join("cache"), 4096)
        .unwrap()
        .with_journal(std::sync::Arc::new(peer.clone()));
    let key = BlockKey {
        account: f.owner.id.clone(),
        file: DriveItemId::new("cached"),
        version: "v1".into(),
        index: 0,
    };
    cache.put(&key, b"retained").unwrap();
    let path = f.mapped("child");
    let meta = Filesystem.metadata(&path).unwrap().unwrap();
    let mut write = Filesystem.begin_write(&path).await.unwrap();
    write.write(b"remote").await.unwrap();
    drop(peer.begin_effect().unwrap());
    let owner = AccountId::new("retry-owner");
    let previous = peer
        .enqueue(Intent::provider(
            &owner,
            "stream-create",
            None,
            Some(&DriveItemId::new("folder")),
            "old",
        ))
        .unwrap();
    peer.defer(&previous).unwrap();
    let db = rusqlite::Connection::open(root.join("state.sqlite3")).unwrap();
    assert_eq!(
        db.execute(
            "UPDATE operations SET retry_at=0 WHERE operation_id=? AND phase='retry'",
            [&previous.id]
        )
        .unwrap(),
        1
    );
    drop(db);
    let retry = peer.pending(&owner).unwrap().pop().unwrap();
    assert!(peer.due(&retry).unwrap());
    let result = SyncAccount::new(&f.tokens(), &f.drive, &Filesystem, &f.settings, &state)
        .execute_confirmed(&f.owner, &SyncOptions::default(), &[evidence], &|_| {})
        .await;
    assert!(result.is_err());
    let Some(MassStatus::Alarm(counts)) = Profile::mass_status(&root, None) else {
        panic!()
    };
    assert_eq!(counts.categories[2], 51);
    assert_eq!(state.pending(&f.owner.id).unwrap()[0].phase, "sending");
    assert_eq!(state.items(&f.owner.id).unwrap(), saved);
    assert!(peer.stop_transfer() && peer.dispatch(&retry).is_err());
    assert_eq!(peer.pending(&owner).unwrap(), [retry]);
    assert!(
        Filesystem
            .commit_checked(write, meta.modified, || peer.begin_effect().map(Some))
            .await
            .is_err()
    );
    assert_eq!(fs::read(path).unwrap(), b"nested");
    cache.set_limit(0);
    let untouched = || fs::read_dir(f.tmp.path().join("cache")).unwrap().count();
    let prior = untouched();
    let other = BlockKey {
        account: AccountId::new("other"),
        file: DriveItemId::new("new"),
        version: "v1".into(),
        index: 0,
    };
    assert!(cache.put(&other, b"new").is_err());
    assert_eq!(untouched(), prior);
    assert!(cache.put(&key, b"replacement").is_err() && cache.clear_except(&[]).is_err());
    assert_eq!(cache.get(&key).unwrap().unwrap(), b"retained");
    assert!(f.drive.requests().is_empty() && f.drive.trashed().is_empty());
    assert_eq!(f.drive.raw("sample"), b"first");
    drop((state, peer, cache));
    assert!(Profile::open(&root).is_err());
    assert_eq!(
        Profile::mass_status(&root, None),
        Some(MassStatus::Alarm(counts))
    );
}
