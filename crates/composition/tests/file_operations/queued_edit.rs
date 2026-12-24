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
    fn dispatch(&self, op: &Operation) -> Result<(), PortError> {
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
        fn abandoned(op: &Operation) -> ();
        fn due(op: &Operation) -> bool;
        fn verify_upload(op: &Operation) -> ();
        fn upload_failed(op: &Operation, error: ports::UploadFailure) -> ();
        fn reviewed(owner: &AccountId) -> Vec<ports::Reviewed>;
        fn unresolved(owner: &AccountId) -> Vec<ConflictHold>;
        fn observe(owner: &AccountId, changes: &[(String, Change)]) -> ();
        fn pending(owner: &AccountId) -> Vec<Operation>;
        fn preserved(op: &Operation) -> ();
        fn uncertain(op: &Operation) -> ();
        fn defer(op: &Operation) -> ();
        fn deletion_prompts(owner: &AccountId) -> Vec<DriveItemId>;
        fn returned(owner: &AccountId, item: &SyncedItem, manifest: &str) -> ();
        fn adopt(owner: &AccountId, prior: &SyncedItem, current: &SyncedItem, digest: &str) -> ();
        fn confirm(op: &Operation, result: &DriveItemId, mappings: &[Mapping]) -> ();
        fn conflict(owner: &AccountId, item: Option<&DriveItemId>, path: &Path, reason: &str, revision: &str) -> ();
        fn check() -> ();
    }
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
        state: Profile::open(&dir.join("profile")).unwrap().0,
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
    let expected = (sent == 1).then_some("sample");
    let row = db
        .prepare(
            "SELECT 1 FROM operations JOIN upload_budget USING(operation_id)
        WHERE operation_id=?1 AND account_id='A' AND drive_id='root' AND item_id='sample'
        AND parent_id='docs' AND provider_name='résumé.txt' AND path=?2 AND revision=?3
        AND digest=?4 AND phase=?5 AND result_id IS ?6 AND attempts=?7 AND writes=?7
        AND probes=0 AND rounds=?7 AND terminal=0 AND intent='update'
        AND (?7=1 OR (last_at=0 AND retry_at=0 AND reason='pending'))",
        )
        .unwrap()
        .exists(rusqlite::params![
            op.id,
            op.intent.path.to_str(),
            op.intent.revision,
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
