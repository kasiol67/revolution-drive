use super::*;
use crate::schema::Kind;
use revolution_drive_application::ports::DriveIndex;
use std::collections::BTreeMap;
use std::fs;
use tempfile::tempdir;

pub(crate) fn empty() -> recovery::Inventory {
    recovery::Inventory {
        staged: Default::default(),
        updates: Default::default(),
        creates: Default::default(),
        accounts: Default::default(),
        settings: None,
        surveys: Vec::new(),
        candidate: None,
        files: BTreeMap::new(),
        pending: Default::default(),
        complete: true,
    }
}

#[test]
fn existing_profile_never_reinitializes_missing_state() {
    private_volume!();
    let dir = tempdir().unwrap();
    let path = dir.path();
    assert!(Profile::open(path).is_err());
    assert!(!path.join("state.sqlite3").exists());
    drop(Profile::initialize(path).unwrap());
    fs::remove_file(path.join("state.sqlite3")).unwrap();
    assert!(Profile::initialize(path).is_err());
    assert!(!path.join("state.sqlite3").exists());
    let incident = recovery::Incident::status(path).unwrap().unwrap();
    assert!(incident.missing);
    assert_eq!(incident.phase, "comparison-required");
    assert!(Profile::open(path).is_err());
    let mut stale = recovery::compare(path, empty()).unwrap();
    assert!(!stale.ready());
    assert_eq!(stale.details().1, 0);
    assert!(!stale.ready());
    stale.acknowledge();
    assert!(stale.ready());
    let mut current = recovery::compare(path, empty()).unwrap();
    assert!(stale.approve(path, empty()).is_err());
    current.acknowledge();
    let mut changed = empty();
    changed.pending.insert("new".into());
    assert!(current.approve(path, changed).is_err());
    assert!(Profile::open(path).is_err());
    let mut latest = recovery::compare(path, empty()).unwrap();
    latest.acknowledge();
    latest.approve(path, empty()).unwrap();
    assert!(recovery::Incident::status(path).unwrap().is_none());
    Profile::open(path).unwrap();
}

#[test]
fn incompatible_or_foreign_layout_is_untouched() {
    private_volume!();
    for sql in [
        "PRAGMA user_version=54",
        "CREATE INDEX unexpected ON synced_items(path)",
        "CREATE TRIGGER synced_items AFTER INSERT ON synced_items BEGIN SELECT 1; END",
        "ALTER TABLE synced_items RENAME COLUMN remote_md5 TO remote_md5TEXT",
        "UPDATE identity SET profile='other'",
        "DROP TABLE cursors",
        "INSERT INTO cursors VALUES ('','invalid')",
        "INSERT INTO cursors VALUES ('external','unrecorded')",
        "DELETE FROM occupancy",
    ] {
        let dir = tempdir().unwrap();
        drop(Profile::initialize(dir.path()).unwrap());
        let path = dir.path().join("state.sqlite3");
        storage::connect(&path, false, false)
            .unwrap()
            .execute_batch(sql)
            .unwrap();
        let before = storage::digest(&path).unwrap();
        assert!(Profile::open(dir.path()).is_err());
        assert_eq!(storage::digest(&path).unwrap(), before);
        assert!(recovery::Incident::status(dir.path()).unwrap().is_none());
    }
}

#[test]
fn legacy_names_outlive_index_loss_and_failed_migration_rolls_back() {
    private_volume!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    storage::directory(root, true).unwrap();
    let mut state = storage::connect(&root.join("state.sqlite3"), true, false).unwrap();
    state.execute_batch(SCHEMA).unwrap();
    state
        .execute_batch("INSERT INTO cursors VALUES('a','hello');")
        .unwrap();
    state.pragma_update(None, "query_only", true).unwrap();
    assert!(schema::migrate(root, &mut state, Kind::State, "test").is_err());
    assert_eq!(schema::validate(&state, Kind::State, "test").unwrap(), 0);
    drop(state);
    let path = root.join("drive-index.sqlite3");
    let stream = storage::connect(&path, true, false).unwrap();
    stream.execute_batch(drive_index::SCHEMA).unwrap();
    stream.execute_batch("INSERT INTO index_local_names VALUES('a','root','a1','copy (2)'),('b','root','a1','copy')").unwrap();
    stream
        .execute_batch(
            "INSERT INTO index_status VALUES('a','cursor',1);
        INSERT INTO index_items VALUES('a','a1','copy','file',1,NULL,NULL,1,'root',1,1,1),
            ('a','z9','copy','file',1,NULL,NULL,1,'root',1,1,1),
            ('a','sheet','report','google_doc',NULL,NULL,'link',1,'root',1,1,1);
        INSERT INTO index_parents VALUES('a','root','a1'),('a','root','z9'),('a','root','sheet');
        INSERT INTO index_drives VALUES('a',1,'shared','Team');",
        )
        .unwrap();
    drop(stream);
    let (state, index) = Profile::open(root).unwrap();
    let a = AccountId::new("a");
    assert_eq!(state.cursor(&a).unwrap().as_deref(), Some("hello"));
    assert_eq!(
        schema::version(&state.connection.lock().unwrap()).unwrap(),
        4
    );
    assert_eq!(schema::version(&index.reader.lock().unwrap()).unwrap(), 2);
    assert_eq!(
        backup::snapshots(root, &["pre-migration"]).unwrap().len(),
        3
    );
    drop((state, index));
    fs::remove_file(path).unwrap();
    // A disconnected projection must never adopt this detached generation.
    let orphan = root.join("drive-index.sqlite3-journal");
    fs::write(&orphan, b"detached").unwrap();
    let (_, index) = Profile::open(root).unwrap();
    assert!(
        fs::read_dir(root.join("recovery/damaged"))
            .unwrap()
            .flatten()
            .any(
                |entry| fs::read(entry.path().join("drive-index.sqlite3-journal"))
                    .is_ok_and(|bytes| bytes == b"detached")
            )
    );
    let root_folder = DriveItemId::new("root");
    let stored = index.local_names(&a, &root_folder).unwrap();
    assert_eq!(stored[&DriveItemId::new("z9")], "copy");
    assert_eq!(stored[&DriveItemId::new("sheet")], "report.html");
    assert_eq!(
        index
            .local_names(&a, &DriveItemId::new(":shared-drives"))
            .unwrap()[&DriveItemId::new("shared")],
        "Team"
    );
    assert!(
        index
            .compare_local_names(&a, &root_folder, &Default::default(), &Default::default())
            .is_err()
    );
    assert_eq!(stored, index.local_names(&a, &root_folder).unwrap());
    for (account, name) in [("a", "copy (2)"), ("b", "copy")] {
        let names = index
            .local_names(&AccountId::new(account), &DriveItemId::new("root"))
            .unwrap();
        assert_eq!(names[&DriveItemId::new("a1")], name);
    }
}

#[test]
fn live_wal_backup_and_fallback_keep_originals() {
    private_volume!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    let (state, index) = Profile::initialize(root).unwrap();
    let owner = state.lease.owner.clone();
    let account = AccountId::new("synthetic");
    state.set_cursor(&account, "first").unwrap();
    assert!(root.join("state.sqlite3-wal").exists());
    state.create_backup().unwrap();
    let path = backup::snapshots(root, &["manual"]).unwrap().pop().unwrap();
    let (m, c) = backup::verified(&path, Kind::State, &owner).unwrap();
    assert_eq!(
        c.query_row("SELECT cursor FROM cursors", [], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "first"
    );
    drop(c);
    state.set_cursor(&account, "second").unwrap();
    state.create_backup().unwrap();
    let last = backup::snapshots(root, &["manual"])
        .unwrap()
        .into_iter()
        .find(|p| p != &path)
        .unwrap();
    fs::write(last.with_extension("sqlite3"), b"incomplete").unwrap();
    drop((index, state));
    let live = root.join("state.sqlite3");
    fs::write(&live, b"malformed database").unwrap();
    assert!(Profile::open(root).is_err());
    let incident = recovery::Incident::status(root).unwrap().unwrap();
    assert_eq!(incident.selected, Some(m.snapshot));
    assert_eq!(incident.rejected.len(), 1);
    assert_eq!(fs::read(live).unwrap(), b"malformed database");
    assert_eq!(
        fs::read(
            root.join("recovery/damaged")
                .join(incident.incident)
                .join("state.sqlite3")
        )
        .unwrap(),
        b"malformed database"
    );
}

#[test]
fn unseen_report_and_independent_pause_block_resume() {
    private_volume!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    drop(Profile::initialize(root).unwrap());
    fs::write(root.join("state.sqlite3"), []).unwrap();
    assert!(Profile::open(root).is_err());
    assert!(
        recovery::compare(root, empty())
            .unwrap()
            .approve(root, empty())
            .is_err()
    );
    let marker = root.join("installation.json");
    let mut profile: profile::Installation = storage::read(&marker).unwrap();
    profile.mass_paused = true;
    profile.manual_paused = true;
    storage::json(&marker, &profile, true).unwrap();
    let mut review = recovery::compare(root, empty()).unwrap();
    review.acknowledge();
    review.approve(root, empty()).unwrap();
    assert!(Profile::open(root).is_err());
    let checked: profile::Installation = storage::read(&marker).unwrap();
    assert!(checked.mass_paused && checked.manual_paused);
}

#[test]
fn journal_transactions_survive_reopen_and_reject_stale_acknowledgements() {
    private_volume!();
    use revolution_drive_application::ports::{Intent, Journal, Mapping};
    let dir = tempdir().unwrap();
    let owner = AccountId::new("owner");
    let id = DriveItemId::new("local");
    let intent = Intent {
        route: Vec::new(),
        account: owner.clone(),
        drive: "shared".into(),
        item: Some(id.clone()),
        parent: None,
        replacement: None,
        provider_name: None,
        path: "root/name".into(),
        action: "update".into(),
        revision: String::new(),
        digest: Some("proof".into()),
        stage: None,
        version: None,
        source: None,
    };
    let row = SyncedItem {
        id: id.clone(),
        selection: DriveItemId::new("root"),
        path: intent.path.clone(),
        kind: SyncedKind::File,
        remote_modified: SystemTime::UNIX_EPOCH,
        remote_md5: Some("proof".into()),
        local_size: 5,
        local_modified: SystemTime::UNIX_EPOCH,
        local_inode: 123,
    };
    let state = Profile::initialize(dir.path()).unwrap().0;
    let first = state.enqueue(intent.clone()).unwrap();
    state.defer(&first).unwrap();
    let retry = state.enqueue(intent.clone()).unwrap();
    assert_eq!(first.id, retry.id);
    assert!(state.dispatch(&first).is_err());
    assert!(state.dispatch(&retry).is_err());
    state
        .change(|tx| tx.execute("UPDATE operations SET retry_at=0", []))
        .unwrap();
    state.dispatch(&retry).unwrap();
    assert!(state.dispatch(&retry).is_err());
    assert!(state.set_cursor(&owner, "too-early").is_err());
    state
        .conflict(&owner, Some(&id), &intent.path, "local-version", "one")
        .unwrap();
    drop(state);
    let state = Profile::open(dir.path()).unwrap().0;
    let op = state.pending(&owner).unwrap().pop().unwrap();
    assert_eq!(op.phase, "uncertain");
    assert!(state.enqueue(intent).is_err());
    assert!(state.pending(&AccountId::new("other")).unwrap().is_empty());
    assert!(state.confirm(&retry, &id, &[]).is_err());
    let mut invalid = op.clone();
    invalid.intent.account = AccountId::new("other");
    assert!(state.confirm(&invalid, &id, &[]).is_err());
    assert!(
        state
            .confirm(
                &op,
                &id,
                &[
                    Mapping::Save(row.clone()),
                    Mapping::Remove(DriveItemId::new("wrong"))
                ]
            )
            .is_err()
    );
    assert!(state.items(&owner).unwrap().is_empty());
    assert_eq!(state.pending(&owner).unwrap(), std::slice::from_ref(&op));
    state
        .confirm(&op, &id, &[Mapping::Save(row.clone())])
        .unwrap();
    state.confirm(&op, &id, &[]).unwrap();
    assert_eq!(state.items(&owner).unwrap(), [row]);
    assert!(state.pending(&owner).unwrap().is_empty());
    assert!(state.set_cursor(&owner, "unresolved").is_err());
    assert!(state.with(|c|c.prepare("SELECT 1 FROM conflicts WHERE account_id='owner' AND item_id='local' AND decision IS NULL")?.exists([])).unwrap());
    state
        .set_cursor(&AccountId::new("other"), "independent")
        .unwrap();
    // Simulate an explicit decision only after checking the original unresolved row.
    assert_eq!(state.change(|c|c.execute("UPDATE conflicts SET decision='verified' WHERE account_id='owner' AND item_id='local' AND reason='local-version' AND decision IS NULL",[])).unwrap(),1);
    state.set_cursor(&owner, "complete").unwrap();
    assert_eq!(state.cursor(&owner).unwrap().as_deref(), Some("complete"));
}

#[test]
fn replaced_file_stops_dispatch_and_interrupted_upgrade_resumes() {
    private_volume!();
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    storage::directory(root, true).unwrap();
    let state_path = root.join("state.sqlite3");
    let source = storage::connect(&state_path, true, false).unwrap();
    source.execute_batch(SCHEMA).unwrap();
    source
        .execute_batch("INSERT INTO cursors VALUES('ana','original')")
        .unwrap();
    drop(source);
    let marker = root.join("installation.json");
    let in_progress = profile::Installation {
        id: profile::id().unwrap(),
        initialized: false,
        fresh: false,
        had_index: false,
        activity: None,
        mass_paused: false,
        observations: Vec::new(),
        mass_summary: None,
        incident: None,
        manual_paused: false,
        storage_paused: false,
        generation: 0,
        committing: None,
        journal: None,
        state_inode: None,
    };
    storage::json(&marker, &in_progress, false).unwrap();
    let (state, index) = Profile::open(root).unwrap();
    let account = AccountId::new("ana");
    assert_eq!(state.cursor(&account).unwrap().as_deref(), Some("original"));
    fs::rename(&state_path, root.join("disconnected")).unwrap();
    fs::write(&state_path, vec![0; 4096]).unwrap();
    assert!(state.check_dispatch().is_err());
    assert!(state.set_cursor(&account, "invalid").is_err());
    drop((index, state));
}

#[test]
fn approval_refuses_an_unreviewed_candidate_sidecar() {
    private_volume!();
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    drop(Profile::initialize(root).unwrap());
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(root).is_err());
    let mut review = recovery::compare(root, empty()).unwrap();
    let incident = review.details().0.incident.clone();
    review.acknowledge();
    let evidence = root
        .join("recovery")
        .join(incident)
        .join("candidate/state.sqlite3-wal");
    fs::write(&evidence, b"unknown").unwrap();
    assert!(review.approve(root, empty()).is_err());
    assert!(!root.join("state.sqlite3").exists());
    assert_eq!(fs::read(evidence).unwrap(), b"unknown");
    assert!(Profile::open(root).is_err());
}

#[test]
fn interrupted_activation_restores_the_original_set_and_invalidates_consent() {
    private_volume!();
    for step in ["before-marker", "verifying", "approved"] {
        let dir = tempdir().unwrap();
        let root = dir.path();
        drop(Profile::initialize(root).unwrap());
        let main = root.join("state.sqlite3");
        fs::write(&main, b"damaged").unwrap();
        assert!(Profile::open(root).is_err());
        let mut review = recovery::compare(root, empty()).unwrap();
        let mut report: recovery::Incident = storage::read(&root.join("recovery.json")).unwrap();
        review.acknowledge();
        let folder = root.join("recovery").join(&report.incident);
        let old = folder.join("previous");
        storage::directory(&old, true).unwrap();
        fs::rename(&main, old.join("state.sqlite3")).unwrap();
        fs::copy(folder.join("candidate/state.sqlite3"), &main).unwrap();
        report.activation_digest = Some(storage::digest(&main).unwrap());
        report.phase = if step == "before-marker" {
            "verifying"
        } else {
            step
        }
        .into();
        if step != "before-marker" {
            let marker = root.join("installation.json");
            let mut profile: profile::Installation = storage::read(&marker).unwrap();
            profile.state_inode = Some(storage::identity(&main).unwrap().1);
            profile.generation += 1;
            storage::json(&marker, &profile, true).unwrap();
        }
        storage::json(&root.join("recovery.json"), &report, true).unwrap();
        assert!(Profile::open(root).is_err());
        assert_eq!(fs::read(&main).unwrap(), b"damaged");
        assert!(review.approve(root, empty()).is_err());
        let mut current = recovery::compare(root, empty()).unwrap();
        current.acknowledge();
        current.approve(root, empty()).unwrap();
        Profile::open(root).unwrap();
    }
}

fn observed_file(drive: &str, id: usize) -> revolution_drive_application::ports::MassFile {
    revolution_drive_application::ports::MassFile::item(drive, &DriveItemId::new(id.to_string()))
        .unwrap()
}

#[test]
fn historical_counts_survive_expiry_but_incomplete_evidence_stays_unknown() {
    private_volume!();
    use revolution_drive_application::mass_changes::{Change, Counts, MassStatus, evaluate};
    let temp = tempdir().unwrap();
    let root = temp.path();
    let state = Profile::initialize(root).unwrap().0;
    let path = root.join("installation.json");
    let owner = AccountId::new("one");
    state
        .observe_at(
            &owner,
            &[(observed_file("drive", 1), Change::Deletion)],
            Some(1),
        )
        .unwrap();
    let mut batch: Vec<_> = (0..99)
        .map(|i| (observed_file("drive", i), Change::Rename))
        .collect();
    batch.push((observed_file("drive", 99), Change::Extension));
    assert!(state.observe_at(&owner, &batch, Some(32)).is_err());
    drop(state);
    let record: profile::Installation = storage::read(&path).unwrap();
    let expected = Counts {
        categories: [0, 0, 1, 100, 1, 0],
        by_rule: [100, 0, 0, 100, 1],
    };
    assert_eq!(evaluate(&record.observations, 32).unwrap(), expected);
    assert_eq!(evaluate(&record.observations, 93).unwrap().total(), 0);
    assert!(Profile::open(root).is_err());
    assert_eq!(
        Profile::mass_status(root, None),
        Some(MassStatus::Alarm(expected))
    );
    assert!(Profile::mass_status(root, Some("stale")).is_none());
    let saved = serde_json::to_value(&record).unwrap();
    for variant in [
        "missing",
        "changed",
        "unknown",
        "incident-only",
        "summary-only",
        "truncated",
    ] {
        let mut data = saved.clone();
        match variant {
            "missing" => {
                data.as_object_mut().unwrap().remove("mass_summary");
            }
            "changed" => data["mass_summary"]["at"] = 123.into(),
            "unknown" => data["mass_summary"]["version"] = 2.into(),
            "incident-only" => {
                data["mass_paused"] = false.into();
                data["mass_summary"] = serde_json::Value::Null;
            }
            "summary-only" => {
                data["mass_paused"] = false.into();
                data["incident"] = serde_json::Value::Null;
            }
            _ => {
                data["observations"].as_array_mut().unwrap().pop();
            }
        }
        storage::json(&path, &data, true).unwrap();
        assert_eq!(
            Profile::mass_status(root, None),
            Some(MassStatus::Unavailable)
        );
        assert!(Profile::paused(root).unwrap());
        assert!(Profile::open(root).is_err());
    }
}

#[test]
fn invalid_clock_or_kind_holds_without_a_fictitious_limit() {
    private_volume!();
    use revolution_drive_application::mass_changes::{Change, MassStatus};
    use revolution_drive_application::ports::Journal;
    for (kind, time) in [(0, u64::MAX), (200, 1)] {
        let temp = tempdir().unwrap();
        let root = temp.path();
        let state = Profile::initialize(root).unwrap().0;
        let path = root.join("installation.json");
        let mut record: profile::Installation = storage::read(&path).unwrap();
        record.observations = vec![("a".repeat(64), kind, time)];
        storage::json(&path, &record, true).unwrap();
        assert!(
            state
                .observe(
                    &AccountId::new("one"),
                    &[(observed_file("d", 0), Change::Move)]
                )
                .is_err()
        );
        assert!(state.check().is_err());
        drop(state);
        assert_eq!(
            Profile::mass_status(root, None),
            Some(MassStatus::Unavailable)
        );
        assert!(Profile::open(root).is_err());
    }
}

#[test]
fn additions_and_moves_share_a_single_cross_account_limit() {
    private_volume!();
    use revolution_drive_application::mass_changes::{Change, Counts, MassStatus};
    use revolution_drive_application::ports::Journal;
    let temp = tempdir().unwrap();
    let root = temp.path();
    let state = Profile::initialize(root).unwrap().0;
    let batch: Vec<_> = ["personal", "shared"]
        .into_iter()
        .flat_map(|drive| {
            (0..50).map(move |i| {
                (
                    observed_file(drive, i),
                    if i % 2 == 0 {
                        Change::Addition
                    } else {
                        Change::Move
                    },
                )
            })
        })
        .collect();
    for _ in 0..2 {
        state.observe(&AccountId::new("one"), &batch).unwrap();
    }
    drop(state);
    let state = Profile::open(root).unwrap().0;
    state.observe(&AccountId::new("two"), &batch[..99]).unwrap();
    assert!(Profile::mass_status(root, None).is_none());
    assert!(state.observe(&AccountId::new("two"), &batch).is_err());
    assert_eq!(
        Profile::mass_status(root, None),
        Some(MassStatus::Alarm(Counts {
            categories: [100, 0, 0, 0, 0, 100],
            by_rule: [200, 0, 0, 0, 0]
        }))
    );
    assert!(state.set_cursor(&AccountId::new("one"), "blocked").is_err());
}

#[test]
fn complete_batch_counts_precede_bounded_detail_storage() {
    private_volume!();
    use revolution_drive_application::mass_changes::{Change, MassStatus};
    use revolution_drive_application::ports::Journal;
    let temp = tempdir().unwrap();
    let root = temp.path();
    let state = Profile::initialize(root).unwrap().0;
    let mut batch: Vec<_> = (0..1001)
        .map(|i| (observed_file("d", i), Change::Addition))
        .collect();
    batch.extend((0..30).map(|i| (observed_file("d", i), Change::Extension)));
    assert!(state.observe(&AccountId::new("one"), &batch).is_err());
    drop(state);
    let Some(MassStatus::Alarm(counts)) = Profile::mass_status(root, None) else {
        panic!()
    };
    assert_eq!(counts.by_rule, [1001, 0, 0, 30, 30]);
    assert_eq!(counts.categories, [1001, 0, 0, 30, 30, 0]);
    assert!(Profile::open(root).is_err());
}

#[test]
fn observed_thresholds_survive_restart_and_stop_every_account() {
    private_volume!();
    use revolution_drive_application::ports::{Change, Journal, mass_limit};
    for (kind, count, window) in [
        (Change::Deletion, 50, 30),
        (Change::Replacement, 100, 30),
        (Change::Rename, 100, 30),
        (Change::Extension, 30, 30),
        (Change::Addition, 200, 60),
    ] {
        let mut entries: Vec<_> = (0..count)
            .map(|id| (id.to_string(), kind as u8, 1))
            .collect();
        assert!(!mass_limit(&entries[1..], window + 1));
        assert!(mass_limit(&entries, window + 1));
        assert!(!mass_limit(&entries, window + 2));
        entries[0] = entries[1].clone();
        assert!(!mass_limit(&entries, window + 1));
    }
    let dir = tempdir().unwrap();
    let state = Profile::initialize(dir.path()).unwrap().0;
    let burst: Vec<_> = (0..49)
        .map(|id| (observed_file("drive", id), Change::Deletion))
        .collect();
    state.observe(&AccountId::new("one"), &burst).unwrap();
    state.observe(&AccountId::new("one"), &burst).unwrap();
    drop(state);
    let state = Profile::open(dir.path()).unwrap().0;
    assert!(state.observe(&AccountId::new("two"), &burst[..1]).is_err());
    assert!(
        state
            .set_cursor(&AccountId::new("one"), "forbidden")
            .is_err()
    );
    drop(state);
    assert!(Profile::open(dir.path()).is_err());
    assert!(Profile::paused(dir.path()).unwrap());
}

#[test]
fn unfinished_marker_is_resolved_on_both_sides_of_commit() {
    private_volume!();
    for committed in [false, true] {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let state = Profile::initialize(root).unwrap().0;
        let marker = root.join("installation.json");
        let mut installation: profile::Installation = storage::read(&marker).unwrap();
        state
            .with(|c| c.execute_batch("DROP TABLE journal_cut; PRAGMA user_version=3;"))
            .unwrap();
        installation.journal = None;
        installation.committing = Some(installation.generation + 1);
        storage::json(&marker, &installation, true).unwrap();
        assert!(state.check_dispatch().is_err());
        if committed {
            state
                .with(|c| c.execute("UPDATE identity SET generation=generation+1", []))
                .unwrap();
        }
        drop(state);
        let state = Profile::open(root).unwrap().0;
        let installed: profile::Installation = storage::read(&marker).unwrap();
        assert!(installed.committing.is_none());
        assert_eq!(installed.generation, i64::from(committed));
        state.check_dispatch().unwrap();
    }
}

#[test]
fn missing_state_during_provisional_commit_cannot_approve_an_older_snapshot() {
    private_volume!();
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let state = Profile::initialize(root).unwrap().0;
    let marker = root.join("installation.json");
    let mut profile: profile::Installation = storage::read(&marker).unwrap();
    profile.committing = Some(1);
    storage::json(&marker, &profile, true).unwrap();
    state.with(|c|c.execute_batch("BEGIN; INSERT INTO conflicts VALUES('ana','id','file','unresolved','v1',NULL);UPDATE identity SET generation=1;COMMIT;")).unwrap();
    drop(state);
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(root).is_err());
    let mut review = recovery::compare(root, empty()).unwrap();
    assert!(review.details().1 > 0);
    review.acknowledge();
    assert!(review.approve(root, empty()).is_err());
    assert!(!root.join("state.sqlite3").exists());
}

#[test]
fn manual_pause_survives_restart_and_a_recovery_approval() {
    private_volume!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    let state = Profile::initialize(root).unwrap().0;
    let competing = Profile::open(root).unwrap().0;
    let writer = storage::lock(&root.join("locks/authority")).unwrap();
    writer.try_lock().unwrap();
    state.manual_pause(true).unwrap();
    assert!(competing.check_dispatch().is_err());
    assert!(Profile::paused(root).unwrap());
    assert!(state.manual_pause(false).is_err());
    drop(writer);
    assert!(
        competing
            .set_cursor(&AccountId::new("other"), "blocked")
            .is_err()
    );
    assert!(state.check_dispatch().is_err());
    drop(competing);
    drop(state);
    let state = Profile::open(root).unwrap().0;
    assert!(state.check_dispatch().is_err());
    drop(state);
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(root).is_err());
    let mut review = recovery::compare(root, empty()).unwrap();
    review.acknowledge();
    review.approve(root, empty()).unwrap();
    let state = Profile::open(root).unwrap().0;
    assert!(state.check_dispatch().is_err());
    state.manual_pause(false).unwrap();
    state.check_dispatch().unwrap();
}

#[test]
fn no_backup_requires_deliberate_reconstruction_and_a_separate_review() {
    private_volume!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    let state = Profile::initialize(root).unwrap().0;
    state.set_cursor(&AccountId::new("ana"), "newer").unwrap();
    drop(state);
    assert!(recovery::reconstruct(root).is_err());
    fs::rename(root.join("backups"), root.join("detached")).unwrap();
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(root).is_err());
    assert_eq!(
        recovery::Incident::status(root).unwrap().unwrap().phase,
        "setup-required"
    );
    assert!(recovery::compare(root, empty()).is_err());
    assert!(recovery::reconstruct(root).is_err());
    let report = recovery::Incident::status(root).unwrap().unwrap();
    assert!(report.needs_setup());
    assert!(
        !root
            .join("recovery")
            .join(&report.incident)
            .join("candidate")
            .exists()
    );
    assert!(recovery::compare(root, empty()).is_err());
    assert!(Profile::open(root).is_err());
    assert!(recovery::reconstruct(root).is_err());
    assert_eq!(report, recovery::Incident::status(root).unwrap().unwrap());
    assert!(root.join("detached/hourly").exists());
    assert!(!root.join("state.sqlite3").exists());
    assert!(Profile::open(root).is_err());
}

#[test]
fn verified_rotation_keeps_daily_hourly_and_manual_generations_separate() {
    private_volume!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    let state = Profile::initialize(root).unwrap().0;
    let owner = &state.lease.owner;
    state.create_backup().unwrap();
    let first = profile::now().unwrap();
    let count = |class| backup::snapshots(root, &[class]).unwrap().len();
    backup::due(&state.connection.lock().unwrap(), root, owner, first + 3601).unwrap();
    assert_eq!(count("hourly"), 1);
    for day in 1..=9 {
        state
            .set_cursor(&AccountId::new("ana"), &day.to_string())
            .unwrap();
        backup::due(
            &state.connection.lock().unwrap(),
            root,
            owner,
            first + day * 86400,
        )
        .unwrap();
    }
    assert_eq!(count("hourly"), 6);
    assert_eq!(count("daily"), 7);
    assert_eq!(count("manual"), 1);
    for path in backup::snapshots(root, &["hourly", "daily", "manual"]).unwrap() {
        backup::verified(&path, Kind::State, owner).unwrap();
    }
}

#[test]
fn failed_maintenance_stops_other_clients_until_exclusive_validation() {
    private_volume!();
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let state = Profile::initialize(root).unwrap().0;
    let second = Profile::open(root).unwrap().0;
    state
        .with(|c| c.execute_batch("CREATE INDEX unexpected ON synced_items(path)"))
        .unwrap();
    assert!(state.maintain().is_err());
    assert!(
        second
            .set_cursor(&AccountId::new("ana"), "forbidden")
            .is_err()
    );
    assert!(second.manual_pause(false).is_err());
    assert!(Profile::open(root).is_err());
    state
        .with(|c| c.execute_batch("DROP INDEX unexpected"))
        .unwrap();
    drop((state, second));
    let state = Profile::open(root).unwrap().0;
    state.check_dispatch().unwrap();
    assert!(!root.join("maintenance.json").exists());
}

#[test]
fn busy_maintenance_preserves_newer_state_and_previous_backup() {
    private_volume!();
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let state = Profile::initialize(root).unwrap().0;
    let owner = AccountId::new("ana");
    state.set_cursor(&owner, "older").unwrap();
    state.create_backup().unwrap();
    let copies = backup::snapshots(root, &["manual"]).unwrap();
    state.set_cursor(&owner, "newer").unwrap();
    let guard = storage::lock(&state.lock_dir.join("maintenance")).unwrap();
    guard.try_lock().unwrap();
    assert!(state.maintain().is_err());
    assert!(state.create_backup().is_err());
    drop((guard, state));
    let state = Profile::open(root).unwrap().0;
    assert_eq!(state.cursor(&owner).unwrap().as_deref(), Some("newer"));
    assert_eq!(backup::snapshots(root, &["manual"]).unwrap(), copies);
    assert!(recovery::Incident::status(root).unwrap().is_none());
}

#[test]
fn legacy_upgrade_preserves_stream_evidence_before_creating_an_index() {
    private_volume!();
    for mode in 0..3 {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        storage::directory(root, true).unwrap();
        let path = root.join("state.sqlite3");
        storage::connect(&path, true, false)
            .unwrap()
            .execute_batch(SCHEMA)
            .unwrap();
        let before = storage::digest(&path).unwrap();
        if mode == 1 {
            let staging = root.join("staging/ana");
            storage::directory(&staging, true).unwrap();
            fs::write(staging.join("pending.data"), "pending").unwrap();
        }
        if mode == 2 {
            fs::write(root.join("drive-index.sqlite3-wal"), "pending").unwrap();
        }
        assert!(Profile::open_configured(root, mode == 0).is_err());
        assert_eq!(storage::digest(&path).unwrap(), before);
        assert!(!root.join("installation.json").exists());
        assert!(!root.join("drive-index.sqlite3").exists());
    }
}

#[test]
fn premature_capacity_checks_cannot_consume_the_retry_budget() {
    private_volume!();
    use revolution_drive_application::ports::{Intent, Journal};
    let temp = tempdir().unwrap();
    let owner = AccountId::new("ana");
    let intent = Intent::provider(
        &owner,
        "stream-create",
        None,
        Some(&DriveItemId::new("parent")),
        "name",
    );
    let state = Profile::initialize(temp.path()).unwrap().0;
    let op = state.enqueue(intent.clone()).unwrap();
    state.defer(&op).unwrap();
    let deadline = i64::MAX;
    state
        .change(|tx| tx.execute("UPDATE operations SET retry_at=?1", [deadline]))
        .unwrap();
    drop(state);
    let state = Profile::open(temp.path()).unwrap().0;
    for _ in 0..10 {
        let retry = state.enqueue(intent.clone()).unwrap();
        assert_eq!(retry.phase, "retry");
        assert_eq!(retry.attempts, 1);
        assert!(state.defer(&retry).is_err());
        assert!(state.dispatch(&retry).is_err());
        assert_eq!(
            state
                .with(
                    |c| c.query_row("SELECT retry_at FROM operations", [], |row| row
                        .get::<_, i64>(0))
                )
                .unwrap(),
            deadline
        );
    }
    state
        .change(|tx| tx.execute("UPDATE operations SET retry_at=0", []))
        .unwrap();
    let retry = state.enqueue(intent).unwrap();
    state.dispatch(&retry).unwrap();
    assert_eq!(state.pending(&owner).unwrap()[0].attempts, 2);
}

#[test]
fn uncertain_stream_item_keeps_sibling_ids_independent_and_named_destinations_reserved() {
    private_volume!();
    use revolution_drive_application::ports::{Intent, Journal};
    for action in ["stream-update", "stream-trash"] {
        let dir = tempdir().unwrap();
        let state = Profile::initialize(dir.path()).unwrap().0;
        let owner = AccountId::new("ana");
        let parent = DriveItemId::new("parent");
        let a = DriveItemId::new("A");
        let b = DriveItemId::new("B");
        let first = Intent::provider(&owner, action, Some(&a), Some(&parent), "");
        let op = state.enqueue(first.clone()).unwrap();
        state.dispatch(&op).unwrap();
        state.uncertain(&op).unwrap();
        drop(state);
        let state = Profile::open(dir.path()).unwrap().0;
        assert!(state.enqueue(first).is_err());
        let next = state
            .enqueue(Intent::provider(
                &owner,
                action,
                Some(&b),
                Some(&parent),
                "",
            ))
            .unwrap();
        state.dispatch(&next).unwrap();
        state.confirm(&next, &b, &[]).unwrap();
        let create = state
            .enqueue(Intent::provider(
                &owner,
                "stream-create",
                None,
                Some(&parent),
                "same",
            ))
            .unwrap();
        state.dispatch(&create).unwrap();
        state.uncertain(&create).unwrap();
        assert!(
            state
                .enqueue(Intent::provider(
                    &owner,
                    "stream-move",
                    Some(&b),
                    Some(&parent),
                    "same"
                ))
                .is_err()
        );
        assert_eq!(state.pending(&owner).unwrap().len(), 2);
    }
}

#[test]
fn logical_loss_cannot_be_adopted_as_a_first_sync() {
    private_volume!();
    for pending in [false, true] {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let owner = AccountId::new("one");
        let state = Profile::initialize(root).unwrap().0;
        state.set_cursor(&owner, "saved").unwrap();
        state.create_backup().unwrap();
        let path = root.join("state.sqlite3");
        let db = storage::connect(&path, false, false).unwrap();
        let generation = schema::generation(&db).unwrap();
        db.execute_batch("DELETE FROM cursors; DELETE FROM synced_items; DELETE FROM stream_names; DELETE FROM conflicts; DELETE FROM operations;").unwrap();
        assert!(state.set_cursor(&owner, "unsafe").is_err());
        assert!(state.create_backup().is_err());
        assert_eq!(schema::generation(&db).unwrap(), generation);
        drop(db);
        drop(state);
        if pending {
            let marker = root.join("installation.json");
            let mut profile: profile::Installation = storage::read(&marker).unwrap();
            profile.committing = Some(generation + 1);
            storage::json(&marker, &profile, true).unwrap();
        }
        assert!(Profile::initialize(root).is_err());
        let report = recovery::Incident::status(root).unwrap().unwrap();
        assert_eq!(report.phase, "comparison-required");
        assert_eq!(report.generation, Some(generation));
        assert!(path.exists());
        assert!(Profile::open(root).is_err());
    }
}

#[test]
fn mass_pause_predating_loss_survives_candidate_and_approval() {
    private_volume!();
    use revolution_drive_application::ports::{Change, Journal};
    let dir = tempdir().unwrap();
    let root = dir.path();
    let state = Profile::initialize(root).unwrap().0;
    state.create_backup().unwrap();
    let burst: Vec<_> = (0..50)
        .map(|id| (observed_file("drive", id), Change::Deletion))
        .collect();
    assert!(state.observe(&AccountId::new("one"), &burst).is_err());
    drop(state);
    let marker = root.join("installation.json");
    let previous: profile::Installation = storage::read(&marker).unwrap();
    assert!(previous.mass_paused && previous.incident.is_some());
    assert_eq!(
        Profile::mass_status(root, None),
        Some(
            revolution_drive_application::mass_changes::MassStatus::Alarm(
                revolution_drive_application::mass_changes::Counts {
                    categories: [0, 0, 50, 0, 0, 0],
                    by_rule: [50, 0, 50, 0, 0]
                }
            )
        )
    );
    assert!(Profile::mass_status(root, Some("unknown")).is_none());
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(root).is_err());
    let mut review = recovery::compare(root, empty()).unwrap();
    assert_eq!(review.details().1, 0);
    assert!(!review.ready());
    review.acknowledge();
    review.approve(root, empty()).unwrap();
    assert!(root.join("state.sqlite3").exists());
    assert!(Profile::open(root).is_err());
    let current: profile::Installation = storage::read(&marker).unwrap();
    assert!(current.mass_paused);
    assert_eq!(current.incident, previous.incident);
    assert_eq!(
        Profile::mass_status(root, None),
        Some(
            revolution_drive_application::mass_changes::MassStatus::Alarm(
                revolution_drive_application::mass_changes::Counts {
                    categories: [0, 0, 50, 0, 0, 0],
                    by_rule: [50, 0, 50, 0, 0]
                }
            )
        )
    );
    assert_eq!(current.observations, previous.observations);
}

#[test]
fn legacy_alarm_and_manual_pause_outlive_sql_recovery_and_profile_replacement() {
    private_volume!();
    use revolution_drive_application::ports::{Change, Journal};
    let dir = tempdir().unwrap();
    let root = dir.path();
    let state = Profile::initialize(root).unwrap().0;
    state.create_backup().unwrap();
    let changes: Vec<_> = (0..1001)
        .map(|id| (observed_file("drive", id), Change::Deletion))
        .collect();
    assert!(state.observe(&AccountId::new("one"), &changes).is_err());
    state.manual_pause(true).unwrap();
    drop(state);
    // The old release has counts but no independent activity stream.
    let marker = root.join("installation.json");
    let mut previous: profile::Installation = storage::read(&marker).unwrap();
    previous.activity = None;
    // The historical cap was applied before sealing the counts. An
    // independent truncation of even that projection is a damaged record.
    assert_eq!(previous.observations.len(), 1000);
    let mut damaged: profile::Installation = storage::read(&marker).unwrap();
    damaged.observations.truncate(3);
    assert!(matches!(
        damaged.mass_status(),
        revolution_drive_application::mass_changes::MassStatus::Unavailable
    ));
    storage::json(&marker, &previous, true).unwrap();
    fs::remove_dir_all(root.join("mass-activity")).unwrap();
    fs::remove_file(root.join("locks/observe")).unwrap();
    fs::remove_file(root.join("locks/executing")).unwrap();
    fs::remove_dir(root.join("locks/detections")).unwrap();
    let notice = Profile::mass_notice(root, None).unwrap();
    assert!(notice.incomplete && notice.revision == 0);
    assert!(matches!(
        notice.status,
        revolution_drive_application::mass_changes::MassStatus::Alarm(_)
    ));
    assert!(Profile::open(root).is_err());
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(root).is_err());
    let mut review = recovery::compare(root, empty()).unwrap();
    review.acknowledge();
    review.approve(root, empty()).unwrap();
    assert_eq!(Profile::mass_notice(root, None).unwrap().key, notice.key);
    assert!(root.join("manual-pause.json").exists());
    assert!(Profile::open(root).is_err());
    fs::rename(root.join("backups"), root.join("detached")).unwrap();
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(root).is_err());
    let loss = recovery::Incident::status(root).unwrap().unwrap();
    assert!(loss.needs_setup());
    let fresh = tempdir().unwrap();
    let folder = fresh.path().join("empty");
    let pin = storage::directory(&folder, true).unwrap();
    recovery::replace(root, &loss, |_| Ok(vec![(folder, pin)])).unwrap();
    let next = recovery::current(root).unwrap();
    assert_ne!(next, root);
    let current: profile::Installation = storage::read(&next.join("installation.json")).unwrap();
    assert!(current.manual_paused && current.mass_paused);
    assert_eq!(current.incident, previous.incident);
    assert_eq!(current.observations, previous.observations);
    for _ in 0..2 {
        assert!(Profile::open(&next).is_err());
        let again = Profile::mass_notice(&next, None).unwrap();
        assert_eq!(again.status, notice.status);
        assert!(again.incomplete && Profile::paused(&next).unwrap());
    }
}

#[test]
fn resolved_prompts_survive_reuse_of_an_identical_revision() {
    private_volume!();
    use revolution_drive_application::ports::Journal;
    let dir = tempdir().unwrap();
    let account = AccountId::new("one");
    let id = DriveItemId::new("child");
    let path = std::path::Path::new("root/child");
    let state = Profile::initialize(dir.path()).unwrap().0;
    for _ in 0..2 {
        state
            .conflict(&account, Some(&id), path, "deletion-unconfirmed", "v1")
            .unwrap();
        state
            .conflict(&account, Some(&id), path, "deletion-unconfirmed", "v1")
            .unwrap();
        assert_eq!(state.change(|c|c.execute("UPDATE conflicts SET decision='restored' WHERE account_id='one' AND item_id='child' AND path='root/child' AND revision='v1' AND reason='deletion-unconfirmed' AND decision IS NULL",[])).unwrap(),1);
    }
    drop(state);
    let state = Profile::open(dir.path()).unwrap().0;
    state
        .conflict(&account, Some(&id), path, "deletion-unconfirmed", "v1")
        .unwrap();
    let counts: (u32, u32) = state
        .with(|c| {
            c.query_row(
                "SELECT sum(decision='restored'), sum(decision IS NULL) FROM conflicts",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
        })
        .unwrap();
    assert_eq!(counts, (2, 1));
}

#[test]
fn mixed_occupancy_changes_never_select_a_backup() {
    private_volume!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    let owner = AccountId::new("one");
    let state = Profile::initialize(root).unwrap().0;
    state.set_cursor(&owner, "saved").unwrap();
    state.create_backup().unwrap();
    drop(state);
    let path = root.join("state.sqlite3");
    storage::connect(&path,false,false).unwrap().execute_batch(
        "BEGIN; DELETE FROM cursors; INSERT INTO stream_names VALUES('one','root','other','unrecorded'); COMMIT;"
    ).unwrap();
    let before = storage::digest(&path).unwrap();
    assert!(Profile::open(root).is_err());
    assert!(Profile::initialize(root).is_err());
    assert_eq!(storage::digest(&path).unwrap(), before);
    assert!(recovery::Incident::status(root).unwrap().is_none());
}

#[test]
fn interrupted_move_preserves_the_original_prompt_until_verified() {
    private_volume!();
    use revolution_drive_application::ports::{Intent, Journal, Mapping};
    let dir = tempdir().unwrap();
    let owner = AccountId::new("one");
    let row = SyncedItem {
        id: DriveItemId::new("child"),
        selection: DriveItemId::new("root"),
        path: "old/child".into(),
        kind: SyncedKind::File,
        remote_modified: SystemTime::UNIX_EPOCH,
        remote_md5: Some("proof".into()),
        local_size: 5,
        local_modified: SystemTime::UNIX_EPOCH,
        local_inode: 123,
    };
    let mut moved = row.clone();
    moved.path = "new/child".into();
    let state = Profile::initialize(dir.path()).unwrap().0;
    state.upsert(&owner, &row).unwrap();
    state
        .conflict(
            &owner,
            Some(&row.id),
            &row.path,
            "deletion-unconfirmed",
            &row.revision(),
        )
        .unwrap();
    let mut intent = Intent::provider(&owner, "move-local", Some(&row.id), None, "");
    intent.path = moved.path.clone();
    intent.revision = row.revision();
    let operation = state.enqueue(intent).unwrap();
    state.dispatch(&operation).unwrap();
    drop(state);
    let state = Profile::open(dir.path()).unwrap().0;
    let prompt = || {
        state
            .with(|c| {
                c.query_row(
                    "SELECT path,revision FROM conflicts WHERE decision IS NULL",
                    [],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
            })
            .unwrap()
    };
    assert_eq!(prompt(), ("old/child".into(), row.revision()));
    assert_eq!(
        state.items(&owner).unwrap().as_slice(),
        std::slice::from_ref(&row)
    );
    let pending = state.pending(&owner).unwrap();
    assert_eq!(pending[0].phase, "uncertain");
    state
        .confirm(&pending[0], &row.id, &[Mapping::Save(moved.clone())])
        .unwrap();
    assert_eq!(prompt(), ("new/child".into(), moved.revision()));
    assert_eq!(state.items(&owner).unwrap(), [moved]);
}

#[test]
fn legacy_column_boundaries_and_same_name_objects_are_not_ignored() {
    private_volume!();
    for ddl in [
        SCHEMA.replace("remote_md5      TEXT", "remote_md5TEXT"),
        format!(
            "{SCHEMA} CREATE TRIGGER synced_items AFTER INSERT ON synced_items BEGIN SELECT 1; END"
        ),
    ] {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        storage::directory(root, true).unwrap();
        let path = root.join("state.sqlite3");
        storage::connect(&path, true, false)
            .unwrap()
            .execute_batch(&ddl)
            .unwrap();
        let before = storage::digest(&path).unwrap();
        assert!(Profile::open(root).is_err());
        assert_eq!(storage::digest(&path).unwrap(), before);
        assert_eq!(
            schema::version(&storage::connect(&path, false, true).unwrap()).unwrap(),
            0
        );
        for name in [
            "installation.json",
            "recovery.json",
            "drive-index.sqlite3",
            "backups",
        ] {
            assert!(!root.join(name).exists());
        }
    }
}

#[test]
fn previous_alter_table_upgrade_still_migrates_with_its_cursor() {
    private_volume!();
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    storage::directory(root, true).unwrap();
    let path = root.join("state.sqlite3");
    let old = SCHEMA.replace("    local_inode     INTEGER NOT NULL DEFAULT 0,", "");
    storage::connect(&path, true, false)
        .unwrap()
        .execute_batch(&format!(
            "{old}
        INSERT INTO synced_items VALUES('owner','item','root','file','file',1,'digest',17,2);
        INSERT INTO cursors VALUES('owner','original');
        ALTER TABLE synced_items ADD COLUMN local_inode INTEGER NOT NULL DEFAULT 0;"
        ))
        .unwrap();
    let account = AccountId::new("owner");
    let state = Profile::open(root).unwrap().0;
    assert_eq!(state.cursor(&account).unwrap().as_deref(), Some("original"));
    let items = state.items(&account).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].remote_md5.as_deref(), Some("digest"));
    assert_eq!(items[0].local_inode, 0);
    drop(state);
    assert_eq!(
        Profile::open(root).unwrap().0.items(&account).unwrap(),
        items
    );
}

#[test]
fn live_clients_stop_on_each_schema_or_version_change() {
    private_volume!();
    for (kind, sql) in [
        (Kind::State, "PRAGMA user_version=54"),
        (Kind::State, "CREATE INDEX unexpected ON synced_items(path)"),
        (Kind::Stream, "PRAGMA user_version=54"),
        (Kind::Stream, "CREATE INDEX unexpected ON index_items(name)"),
    ] {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let first = Profile::initialize(root).unwrap();
        let second = Profile::open(root).unwrap();
        let owner = AccountId::new("one");
        let row = SyncedItem {
            id: DriveItemId::new("child"),
            selection: DriveItemId::new("root"),
            path: "old/child".into(),
            kind: SyncedKind::File,
            remote_modified: SystemTime::UNIX_EPOCH,
            remote_md5: Some("proof".into()),
            local_size: 5,
            local_modified: SystemTime::UNIX_EPOCH,
            local_inode: 123,
        };
        first.0.set_cursor(&owner, "saved").unwrap();
        first.0.upsert(&owner, &row).unwrap();
        let generation = || {
            schema::generation(
                &storage::connect(&root.join(Kind::State.file()), false, true).unwrap(),
            )
            .unwrap()
        };
        let before = generation();
        storage::connect(&root.join(kind.file()), false, false)
            .unwrap()
            .execute_batch(sql)
            .unwrap();
        for (state, index) in [&first, &second] {
            assert!(state.check_dispatch().is_err());
            assert!(state.set_cursor(&owner, "forbidden").is_err());
            assert!(state.remove(&owner, &row.id).is_err());
            assert!(
                index
                    .rebuild(&owner, &[], &[], "forbidden", SystemTime::now())
                    .is_err()
            );
            assert!(state.create_backup().is_err());
            assert_eq!(state.cursor(&owner).unwrap().as_deref(), Some("saved"));
            assert_eq!(
                state.items(&owner).unwrap().as_slice(),
                std::slice::from_ref(&row)
            );
            assert!(index.status(&owner).unwrap().is_none());
        }
        assert_eq!(generation(), before);
        drop((first, second));
        assert!(Profile::open(root).is_err());
        assert!(recovery::Incident::status(root).unwrap().is_none());
    }
}

#[test]
fn maintenance_preserves_a_stop_marker_after_invalid_record_detection() {
    private_volume!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    let state = Profile::initialize(root).unwrap().0;
    let second = Profile::open(root).unwrap().0;
    let owner = AccountId::new("one");
    state.set_cursor(&owner, "known").unwrap();
    state
        .with(|c| c.execute("UPDATE cursors SET cursor=''", []))
        .unwrap();
    assert!(state.maintain().is_err());
    assert!(root.join("maintenance.json").exists());
    assert!(second.set_cursor(&owner, "forbidden").is_err());
    state
        .with(|c| c.execute("UPDATE cursors SET cursor='known'", []))
        .unwrap();
    assert!(second.check_dispatch().is_err());
    drop((state, second));
    Profile::open(root).unwrap().0.check_dispatch().unwrap();
    assert!(!root.join("maintenance.json").exists());
}

#[test]
fn ambiguous_legacy_names_roll_back_the_entire_transfer() {
    private_volume!();
    let dir = tempdir().unwrap();
    let (state, _index) = Profile::initialize(dir.path()).unwrap();
    let mut conn = state.connection.lock().unwrap();
    let legacy = Connection::open_in_memory().unwrap();
    legacy.execute_batch(drive_index::SCHEMA).unwrap();
    legacy
        .execute_batch(
            "INSERT INTO index_status VALUES('a','next',1);
        INSERT INTO index_local_names VALUES('a','root','kept','copy (3)');
        INSERT INTO index_items VALUES('a','a','copy','file',1,NULL,NULL,1,'root',1,1,1),
            ('a','b','copy','file',1,NULL,NULL,1,'root',1,1,1);
        INSERT INTO index_parents VALUES('a','root','a'),('a','root','b');",
        )
        .unwrap();
    assert!(schema::transfer_names(dir.path(), &mut conn, &legacy).is_err());
    assert!(
        !conn
            .prepare("SELECT 1 FROM stream_names")
            .unwrap()
            .exists([])
            .unwrap()
    );
    assert_eq!(schema::version(&legacy).unwrap(), 0);
    legacy
        .execute(
            "INSERT INTO index_local_names VALUES('a','root','a','copy (2)')",
            [],
        )
        .unwrap();
    schema::transfer_names(dir.path(), &mut conn, &legacy).unwrap();
    assert!(
        conn.prepare("SELECT 1 FROM stream_names WHERE item_id='b' AND name='copy'")
            .unwrap()
            .exists([])
            .unwrap()
    );
}

#[test]
fn pause_waits_for_a_slow_shared_reader_and_blocks_the_other_client() {
    private_volume!();
    let dir = tempdir().unwrap();
    let (state, _) = Profile::initialize(dir.path()).unwrap();
    let (second, _) = Profile::open(dir.path()).unwrap();
    let reader = storage::lock(&dir.path().join("locks/manual")).unwrap();
    reader.try_lock_shared().unwrap();
    let sender = state.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let job = std::thread::spawn(move || {
        tx.send(()).unwrap();
        sender.manual_pause(true)
    });
    rx.recv().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(550));
    assert!(!job.is_finished());
    assert!(state.check_dispatch().is_err());
    drop(reader);
    job.join().unwrap().unwrap();
    assert!(second.check_dispatch().is_err());
    second.manual_pause(false).unwrap();
    state.check_dispatch().unwrap();
}

#[test]
fn empty_cursors_cannot_invalidate_a_reopenable_profile() {
    private_volume!();
    let dir = tempdir().unwrap();
    let owner = AccountId::new("one");
    let state = Profile::initialize(dir.path()).unwrap().0;
    state.set_cursor(&owner, "saved").unwrap();
    for invalid in ["", "  "] {
        assert!(state.set_cursor(&owner, invalid).is_err());
        assert!(state.set_cursor(&AccountId::new(invalid), "bad").is_err());
    }
    drop(state);
    let state = Profile::open(dir.path()).unwrap().0;
    assert_eq!(state.cursor(&owner).unwrap().as_deref(), Some("saved"));
}

#[test]
fn prior_tree_claims_prevent_stream_creation_even_after_index_loss() {
    private_volume!();
    use revolution_drive_application::ports::{Intent, Journal};
    let temp = tempdir().unwrap();
    let root = temp.path();
    let account = AccountId::new("owner");
    let state = Profile::initialize(root).unwrap().0;
    let folder = DriveItemId::new("folder");
    let mut trash = Intent::provider(
        &account,
        "stream-trash",
        Some(&folder),
        Some(&DriveItemId::new("root")),
        "old",
    );
    trash.digest = Some("tree\nfolder\nnew-1".into());
    let op = state.enqueue(trash).unwrap();
    state.dispatch(&op).unwrap();
    state.uncertain(&op).unwrap();
    drop(state);
    fs::remove_file(root.join("drive-index.sqlite3")).unwrap();
    let state = Profile::open(root).unwrap().0;
    for action in ["stream-create", "stream-mkdir"] {
        let intent = Intent::provider(
            &account,
            action,
            None,
            Some(&DriveItemId::new("docs")),
            action,
        );
        let create = state.enqueue(intent).unwrap();
        state.dispatch(&create).unwrap();
        assert!(
            state
                .confirm(&create, &DriveItemId::new("new-1"), &[])
                .is_err()
        );
        state.uncertain(&create).unwrap();
    }
    let distinct = Intent::provider(
        &account,
        "stream-mkdir",
        None,
        Some(&DriveItemId::new("docs")),
        "near",
    );
    let create = state.enqueue(distinct).unwrap();
    state.dispatch(&create).unwrap();
    state
        .confirm(&create, &DriveItemId::new("new-10"), &[])
        .unwrap();
    assert_eq!(state.pending(&account).unwrap().len(), 3);
}

#[test]
fn partial_loss_and_rehearsed_upgrade_distinguish_recorded_retirement() {
    private_volume!();
    for table in [
        "synced_items",
        "operations",
        "cursors",
        "upload_budget",
        "conflicts",
        "stream_names",
    ] {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let state = Profile::initialize(root).unwrap().0;
        state.change(|tx|tx.execute_batch("
            INSERT INTO cursors VALUES('ana','v1'),('bob','v2');
            INSERT INTO conflicts VALUES('ana','one','a','local','abc',NULL),('ana','two','b','local','abc',NULL);
            INSERT INTO stream_names VALUES('ana','root','one','a'),('ana','root','two','b');
            INSERT INTO synced_items VALUES('ana','one','root','a','file',1,'x',4,1,1),('ana','two','root','b','file',1,'y',4,1,2);
            INSERT INTO operations(operation_id,account_id,drive_id,item_id,intent,path,revision,phase)
            VALUES('1','ana','drive','one','update','a','1','queued'),('2','ana','drive','two','update','b','1','queued');")).unwrap();
        drop(state);
        let path = root.join("state.sqlite3");
        legacy_marker(root);
        storage::connect(&path, false, false)
            .unwrap()
            .execute_batch(
                "DROP TABLE journal_cut; DROP TABLE upload_budget; DROP TABLE record_counts; PRAGMA user_version=1;",
            )
            .unwrap();
        let state = Profile::open(root).unwrap().0;
        assert_eq!(
            backup::snapshots(root, &["pre-migration"]).unwrap().len(),
            1
        );
        state.create_backup().unwrap();
        let sql = format!("DELETE FROM {table} WHERE rowid=(SELECT min(rowid) FROM {table})");
        state.with(|c| c.execute_batch(&sql)).unwrap();
        assert!(state.check_dispatch().is_err());
        assert!(state.create_backup().is_err());
        drop(state);
        assert!(Profile::open(root).is_err());
        let report = recovery::Incident::status(root).unwrap().unwrap();
        assert_eq!(report.phase, "comparison-required");
        assert!(report.selected.is_some());
    }
}

#[test]
fn paused_maintenance_coalesces_missed_periods_and_preserves_a_failed_publication() {
    private_volume!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    let state = Profile::initialize(root).unwrap().0;
    state.set_cursor(&AccountId::new("ana"), "new").unwrap();
    state.manual_pause(true).unwrap();
    state.maintain().unwrap();
    assert!(state.check_dispatch().is_err());
    let owner = &state.lease.owner;
    let before = backup::snapshots(root, &["hourly"]).unwrap();
    let at = profile::now().unwrap() + 100 * 86400;
    let c = state.connection.lock().unwrap();
    let dir = root.join("backups/hourly");
    fs::rename(&dir, root.join("detached")).unwrap();
    std::os::unix::fs::symlink("missing", &dir).unwrap();
    assert!(backup::due(&c, root, owner, at).is_err());
    fs::remove_file(&dir).unwrap();
    fs::rename(root.join("detached"), &dir).unwrap();
    for file in before {
        backup::verified(&file, Kind::State, owner).unwrap();
    }
    for t in [at, at, at - 86400] {
        backup::due(&c, root, owner, t).unwrap();
    }
    assert_eq!(backup::snapshots(root, &["hourly"]).unwrap().len(), 2);
    assert_eq!(backup::snapshots(root, &["daily"]).unwrap().len(), 2);
}

#[test]
fn rp07_busy_images_never_establish_loss_or_allow_replacement() {
    private_volume!();
    for (returning, rescan) in [(false, false), (true, true), (false, true)] {
        let dir = tempdir().unwrap();
        let root = dir.path();
        drop(Profile::initialize(root).unwrap());
        let images = backup::snapshots(root, &backup::CLASSES).unwrap();
        assert!(!images.is_empty());
        let readers: Vec<_> = images
            .iter()
            .map(|path| {
                let f = fs::File::open(path).unwrap();
                f.try_lock().unwrap();
                f
            })
            .collect();
        if returning {
            fs::rename(root.join("backups"), root.join("held")).unwrap();
        }
        fs::remove_file(root.join("state.sqlite3")).unwrap();
        assert!(Profile::open(root).is_err());
        let report = recovery::Incident::status(root).unwrap().unwrap();
        if returning {
            assert!(report.needs_setup());
            let other = tempdir().unwrap();
            let folder = other.path().join("empty");
            let pin = storage::directory(&folder, true).unwrap();
            let result = recovery::replace(root, &report, |_| {
                fs::rename(root.join("held"), root.join("backups")).unwrap();
                Ok(vec![(folder, pin)])
            });
            assert!(result.unwrap_err().contended());
            assert!(root.join("backups").exists());
            assert!(
                recovery::replace(root, &report, |_| panic!("busy copy"))
                    .unwrap_err()
                    .contended()
            );
            assert!(recovery::Incident::redetect(root).is_err());
        } else {
            assert!(!report.needs_setup());
            assert_eq!(report.phase, "selecting");
        }
        assert!(!root.join("successor.json").exists());
        assert!(!root.join("state.sqlite3").exists());
        drop(readers);
        if rescan {
            recovery::Incident::redetect(root).unwrap();
        } else {
            assert!(Profile::open(root).is_err());
        }
        let current = recovery::Incident::status(root).unwrap().unwrap();
        assert!(current.selected.is_some());
        assert!(!current.needs_setup());
        assert!(images.iter().all(|p| p.exists()));
    }
}
#[test]
fn inaccessible_backup_and_returned_copy_prevent_reconfiguration() {
    private_volume!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    drop(Profile::initialize(root).unwrap());
    fs::rename(root.join("backups"), root.join("held")).unwrap();
    std::os::unix::fs::symlink("held", root.join("backups")).unwrap();
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(root).is_err());
    assert_eq!(
        recovery::Incident::status(root).unwrap().unwrap().phase,
        "selecting"
    );
    fs::remove_file(root.join("backups")).unwrap();
    assert!(Profile::open(root).is_err());
    let report = recovery::Incident::status(root).unwrap().unwrap();
    assert!(report.needs_setup());
    fs::rename(root.join("held"), root.join("backups")).unwrap();
    assert!(recovery::replace(root, &report, |_| panic!("usable copy")).is_err());
    recovery::Incident::redetect(root).unwrap();
    assert!(
        recovery::Incident::status(root)
            .unwrap()
            .unwrap()
            .selected
            .is_some()
    );
    assert!(
        recovery::compare(root, empty())
            .unwrap()
            .approve(root, empty())
            .is_err()
    );
}

// Test binaries only. Stop a child after the precise durability boundary
// and let the parent kill it without an opportunity for cleanup.
pub(crate) fn boundary(point: &str) {
    if std::env::var("RD_KILL_BOUNDARY").as_deref() == Ok(point) {
        use std::io::Write;
        println!("reached-{point}");
        std::io::stdout().flush().unwrap();
        std::thread::sleep(Duration::from_secs(30));
        panic!("child was not terminated")
    }
}

#[test]
fn process_death_at_sqlite_publication_upgrade_activation_and_rollback() {
    private_volume!();
    if let Ok(step) = std::env::var("RD_KILL_BOUNDARY") {
        let root = std::env::current_dir().unwrap();
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("rd-worker-")
        );
        match step.as_str() {
            "mass-announced" | "mass-waiting" | "mass-armed" | "mass-synced" | "mass-data"
            | "mass-marker" => {
                use revolution_drive_application::ports::{Change, Journal};
                let state = Profile::open(&root).unwrap().0;
                let changes: Vec<_> = (0..50)
                    .map(|id| (observed_file("drive", id), Change::Deletion))
                    .collect();
                let _ = state.observe(&AccountId::new("one"), &changes);
            }
            "schedule-synced" | "schedule-renamed" => {
                let state = Profile::open(&root).unwrap().0;
                crate::generation::throttle(&state, &AccountId::new("one"), 120, true, 100, 0)
                    .unwrap();
            }
            "copy-claim" | "copy-published" | "copy-result" => {
                use revolution_drive_application::ports::Journal;
                use std::io::Write;
                let state = Profile::open(&root).unwrap().0;
                let op = state.enqueue(copy_intent()).unwrap();
                state.dispatch(&op).unwrap();
                boundary("copy-claim");
                let mut file = storage::fresh(&root.join("sibling")).unwrap();
                file.write_all(b"kept").unwrap();
                file.sync_all().unwrap();
                storage::directory(&root, false)
                    .unwrap()
                    .sync_all()
                    .unwrap();
                boundary("copy-published");
                state
                    .confirm(&op, &DriveItemId::new("source"), &[])
                    .unwrap();
                boundary("copy-result");
            }
            "claim" | "accepted" | "result" => {
                use revolution_drive_application::ports::{Intent, Journal};
                let state = Profile::open(&root).unwrap().0;
                let account = AccountId::new("one");
                let intent = Intent::provider(
                    &account,
                    "stream-create",
                    None,
                    Some(&DriveItemId::new("docs")),
                    "revision",
                );
                let op = state.enqueue(intent).unwrap();
                state.dispatch(&op).unwrap();
                boundary("claim");
                let mut receipt = storage::fresh(&root.join("fake-provider")).unwrap();
                use std::io::Write;
                receipt.write_all(b"received-once").unwrap();
                receipt.sync_all().unwrap();
                boundary("accepted");
                state
                    .confirm(&op, &DriveItemId::new("stable"), &[])
                    .unwrap();
                boundary("result");
            }
            "journal-floor" | "journal-retired" => {
                let state = Profile::open(&root).unwrap().0;
                let c = state.connection.lock().unwrap();
                segments::retire(&root, &c).unwrap();
            }
            "snapshot" | "manifest" => {
                Profile::open(&root).unwrap().0.create_backup().unwrap();
            }
            "journal-closing" | "journal-closed" | "journal-created" | "journal-directory"
            | "point-verified" | "point-published" => {
                segments::FAULT.set("rotate");
                let state = Profile::open(&root).unwrap().0;
                for n in 1..=8 {
                    state
                        .set_cursor(&AccountId::new("one"), &n.to_string())
                        .unwrap();
                }
            }
            "migrate" | "rollback" | "rebuild" | "journal-origin" | "journal-upgrade" => {
                let _ = Profile::open(&root);
            }
            "journal-before-reservation"
            | "journal-seal-append"
            | "journal-verified"
            | "journal-witness"
            | "commit"
            | "journal-reserved"
            | "journal-append"
            | "journal-flushed"
            | "journal-seal"
            | "journal-published"
            | "journal-marker" => {
                Profile::open(&root)
                    .unwrap()
                    .0
                    .set_cursor(&AccountId::new("one"), "new")
                    .unwrap();
            }
            "activating" | "verified" => {
                let mut review = recovery::compare(&root, empty()).unwrap();
                review.acknowledge();
                review.approve(&root, empty()).unwrap();
            }
            _ => panic!("unknown test boundary"),
        }
        panic!("boundary not reached")
    }
    for point in [
        "snapshot",
        "migrate",
        "commit",
        "rebuild",
        "activating",
        "verified",
    ] {
        let dir = tempfile::Builder::new()
            .prefix("rd-worker-")
            .tempdir()
            .unwrap();
        let root = dir.path();
        let state = Profile::initialize(root).unwrap().0;
        state.create_backup().unwrap();
        let saved = backup::snapshots(root, &["manual"]).unwrap().pop().unwrap();
        let owner = state.lease.owner.clone();
        let path = root.join("state.sqlite3");
        drop(state);
        if point == "migrate" {
            legacy_marker(root)
        }
        match point {
            "migrate" => storage::connect(&path, false, false)
                .unwrap()
                .execute_batch(
                    "DROP TABLE journal_cut; DROP TABLE upload_budget; PRAGMA user_version=2;",
                )
                .unwrap(),
            "activating" | "verified" => {
                fs::write(&path, b"damaged").unwrap();
                assert!(Profile::open(root).is_err());
            }
            "rebuild" => fs::write(root.join("drive-index.sqlite3"), b"damaged").unwrap(),
            _ => {}
        }
        kill_at(root, point);
        backup::verified(&saved, Kind::State, &owner).unwrap();
        if point == "snapshot" {
            assert_eq!(backup::snapshots(root, &["manual"]).unwrap().len(), 1)
        }
        if matches!(point, "activating" | "verified") {
            kill_at(root, "rollback");
            assert!(Profile::open(root).is_err());
            assert_eq!(fs::read(&path).unwrap(), b"damaged");
            let mut review = recovery::compare(root, empty()).unwrap();
            assert!(!review.ready());
            review.acknowledge();
            review.approve(root, empty()).unwrap();
        }
        let state = Profile::open(root).unwrap().0;
        assert_eq!(state.lease.owner, owner);
        state.check_dispatch().unwrap();
        assert_eq!(
            state.cursor(&AccountId::new("one")).unwrap().as_deref(),
            (point == "commit").then_some("new")
        );
        backup::verified(&saved, Kind::State, &owner).unwrap();
    }
}

#[test]
fn one_hundred_pending_uploads_and_thirty_renames_keep_duplicate_accounts_apart() {
    private_volume!();
    let t = tempdir().unwrap();
    let root = t.path();
    let state = Profile::initialize(root).unwrap().0;
    state.change(|tx|{
        for owner in ["one","two"]{
            for n in 0..65{
                let action=if n<50{"update"}else{"move"};
                tx.execute("INSERT INTO operations(operation_id,account_id,drive_id,item_id,intent,path,revision,phase) VALUES(?1,?2,'drive',?3,?4,?5,'base','queued')",
                    params![format!("{owner}-{n}"),owner,format!("item-{n}"),action,format!("folder/file-{n}")])?;
                if n<50{tx.execute("INSERT INTO upload_budget(operation_id) VALUES(?1)",[format!("{owner}-{n}")])?;}
            }
        }
        Ok(())
    }).unwrap();
    state.create_backup().unwrap();
    drop(state);
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(root).is_err());
    let mut inputs = empty();
    inputs.accounts.extend(["one".to_owned(), "two".to_owned()]);
    let mut report = recovery::compare(root, inputs.clone()).unwrap();
    assert_eq!(report.details().1, 130);
    assert_eq!(report.rows().len(), 130);
    for account in ["one", "two"] {
        assert_eq!(
            report
                .rows()
                .iter()
                .filter(|r| r.account == account)
                .count(),
            65
        );
    }
    let all: Vec<_> = (0..130).collect();
    assert!(report.inspect(&all, recovery::Choice::Drive).is_empty());
    assert_eq!(
        report.decide(root, &all, recovery::Choice::Drive).unwrap(),
        0
    );
    assert_eq!(report.unresolved(), 130);
    assert!(report.approve(root, inputs).is_err());
    assert!(!root.join("state.sqlite3").exists());
    assert!(Profile::open(root).is_err());
}

#[test]
fn stream_v1_upgrade_preserves_names_and_cursor_before_receipts() {
    private_volume!();
    let dir = tempdir().unwrap();
    let root = dir.path();
    let (state, index) = Profile::initialize(root).unwrap();
    let a = AccountId::new("one");
    let folder = DriveItemId::new("root");
    let names = std::collections::HashMap::from([(DriveItemId::new("known"), "kept".to_owned())]);
    index
        .compare_local_names(&a, &folder, &Default::default(), &names)
        .unwrap();
    let owner = state.lease.owner.clone();
    drop((state, index));
    let db = storage::connect(&root.join("drive-index.sqlite3"), false, false).unwrap();
    db.execute_batch("DROP TABLE feed_observations;INSERT INTO index_status VALUES('one','before',1);PRAGMA user_version=1;").unwrap();
    assert_eq!(schema::validate(&db, Kind::Stream, &owner).unwrap(), 1);
    drop(db);
    let (_state, index) = Profile::open(root).unwrap();
    assert_eq!(schema::version(&index.reader.lock().unwrap()).unwrap(), 2);
    assert_eq!(index.local_names(&a, &folder).unwrap(), names);
    assert_eq!(index.status(&a).unwrap().unwrap().cursor, "before");
    index.apply_batch(&a, &[], Some("next"), None).unwrap();
    assert_eq!(index.status(&a).unwrap().unwrap().cursor, "next");
}

fn legacy_marker(root: &std::path::Path) {
    // A pre-v4 installation has neither a journal book nor segment files.
    // Preserve the fixture's modern files outside the simulated legacy tree.
    fs::rename(root.join("journal"), root.join("fixture-v4")).unwrap();
    let witness = root.join("journal-head.json");
    if witness.exists() {
        fs::rename(witness, root.join("fixture-v4/head.json")).unwrap();
    }
    let marker = root.join("installation.json");
    let mut p: profile::Installation = storage::read(&marker).unwrap();
    p.journal = None;
    storage::json(&marker, &p, true).unwrap();
}

#[test]
fn r2_only_complete_loss_allows_new_locations() {
    private_volume!();
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let state = Profile::initialize(root).unwrap().0;
    state.set_cursor(&AccountId::new("one"), "marker").unwrap();
    let staging = root.join("staging/one");
    storage::directory(&staging, true).unwrap();
    fs::write(staging.join("protected"), b"pending").unwrap();
    drop(state);
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(root).is_err());
    let inc = recovery::Incident::status(root).unwrap().unwrap();
    assert!(!inc.needs_setup());
    fs::rename(root.join("backups"), root.join("detached")).unwrap();
    assert!(recovery::Incident::redetect(root).is_err());
    assert_eq!(recovery::Incident::status(root).unwrap(), Some(inc));
    assert_eq!(fs::read(staging.join("protected")).unwrap(), b"pending");
    no_backup_requires_deliberate_reconstruction_and_a_separate_review();
    inaccessible_backup_and_returned_copy_prevent_reconfiguration();
}

#[test]
fn r6_two_account_mixed_gap_keeps_all_claims() {
    private_volume!();
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let state = Profile::initialize(root).unwrap().0;
    let before = segments::status(root).unwrap();
    state.change(|tx|{
        tx.execute("INSERT INTO cursors VALUES('one','technical')",[])?;
        for owner in ["one","two"]{
            for n in 0..65 {
                let action=if n<50{"update"}else{"move"};
                let key=format!("{owner}-{n}");
                tx.execute("INSERT INTO operations(operation_id,account_id,drive_id,item_id,intent,path,revision,phase) VALUES(?1,?2,'drive',?3,?4,?5,'base','queued')",params![key,owner,format!("item-{n}"),action,format!("folder/file-{n}")])?;
                if action=="update"{tx.execute("INSERT INTO upload_budget(operation_id) VALUES(?1)",[key])?;}
            }
        }
        Ok(())
    }).unwrap();
    let after = segments::status(root).unwrap();
    assert_eq!(before.technical_generation, after.technical_generation);
    assert_eq!(before.sync_generation + 1, after.sync_generation);
    drop(state);
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(root).is_err());
    let mut inputs = empty();
    inputs.accounts.extend(["one".to_owned(), "two".to_owned()]);
    let mut restricted = inputs.clone();
    restricted.accounts.remove("two");
    let hidden = recovery::compare(root, restricted).unwrap();
    assert!(hidden.unresolved() >= 130);
    assert_eq!(
        hidden
            .rows()
            .iter()
            .filter(|r| r.reason == Some("review-owner"))
            .count(),
        66
    );
    for row in hidden
        .rows()
        .iter()
        .filter(|r| r.reason == Some("review-owner"))
    {
        assert!(
            row.account.is_empty()
                && row.detail.path.as_os_str().is_empty()
                && row.detail.evidence.is_empty()
                && !row.detail.eligible
        );
    }
    let mut report = recovery::compare(root, inputs).unwrap();
    assert_eq!(report.details().0.restored_commits, Some(1));
    for owner in ["one", "two"] {
        assert_eq!(
            report
                .rows()
                .iter()
                .filter(|row| row.account == owner && row.reason == Some("review-operation"))
                .count(),
            65
        );
    }
    report.acknowledge();
    assert!(!report.ready());
}

#[test]
fn r7_stream_attempt_and_stage_survive_gap() {
    private_volume!();
    use revolution_drive_application::ports::{Intent, Journal};
    let temp = tempdir().unwrap();
    let root = temp.path();
    let state = Profile::initialize(root).unwrap().0;
    let account = AccountId::new("one");
    let mut intent = Intent::provider(
        &account,
        "stream-create",
        None,
        Some(&DriveItemId::new("docs")),
        "revision",
    );
    intent.stage = Some("protected".into());
    let folder = root.join("staging/one");
    storage::directory(&folder, true).unwrap();
    fs::write(folder.join("protected"), b"new edit").unwrap();
    let op = state.enqueue(intent).unwrap();
    state.create_backup().unwrap();
    state.dispatch(&op).unwrap();
    drop(state);
    let state = Profile::open(root).unwrap().0;
    let pending = state.uploads().unwrap().remove(0);
    assert_eq!(pending.operation.phase, "uncertain");
    drop(state);
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(root).is_err());
    let incident = recovery::Incident::status(root).unwrap().unwrap();
    assert!(incident.restored_commits.is_some());
    let path = root
        .join("recovery")
        .join(incident.incident)
        .join("candidate/state.sqlite3");
    let c = storage::connect(&path, false, true).unwrap();
    assert!(c.prepare("SELECT 1 FROM operations JOIN upload_budget USING(operation_id) WHERE operation_id=? AND phase='uncertain' AND retry_at=? AND writes=? AND stage='protected'").unwrap().exists(params![op.id,i64::try_from(pending.deadline).unwrap(),pending.writes]).unwrap());
    assert_eq!(fs::read(folder.join("protected")).unwrap(), b"new edit");
    assert!(!recovery::compare(root, empty()).unwrap().ready());
}

fn three_rows() -> recovery::Inventory {
    use revolution_drive_application::use_cases::{Discrepancy, Survey};
    use revolution_drive_domain::{Account, DriveItem, Email, ItemKind};
    let mut inv = empty();
    for (owner, total) in [("A", 2), ("B", 1)] {
        let account = Account {
            id: AccountId::new(owner),
            email: Email::parse(&format!("{owner}@example.invalid")).unwrap(),
            display_name: None,
        };
        let differences = (0..total)
            .map(|id| Discrepancy {
                path: format!("file-{id}").into(),
                eligible: true,
                evidence: format!("rev-{owner}-{id}"),
                local: Some(revolution_drive_application::ports::LocalMetadata {
                    device: 1,
                    size: 5,
                    is_dir: false,
                    inode: 11,
                    modified: SystemTime::UNIX_EPOCH,
                }),
                remote: Some(DriveItem {
                    id: DriveItemId::new(id.to_string()),
                    name: "duplicate".into(),
                    kind: ItemKind::File {
                        size: 4,
                        md5: Some("remote".into()),
                    },
                    parents: vec![DriveItemId::new("docs")],
                    modified: SystemTime::UNIX_EPOCH,
                    capabilities: Default::default(),
                }),
                copy: Some(format!("copy-{id}").into()),
            })
            .collect();
        inv.accounts.insert(owner.into());
        inv.surveys.push((
            account,
            Survey {
                sources: Default::default(),
                verified_sources: Default::default(),
                differences,
                verified: vec![],
                unresolved: 0,
                metadata: vec![],
                versions: Default::default(),
                roots: vec![],
                connected: Default::default(),
            },
        ));
    }
    inv
}
fn incident_fixture() -> tempfile::TempDir {
    let dir = tempdir().unwrap();
    drop(Profile::initialize(dir.path()).unwrap());
    fs::remove_file(dir.path().join("state.sqlite3")).unwrap();
    assert!(Profile::open(dir.path()).is_err());
    dir
}

#[test]
fn u1_three_decisions_span_two_accounts() {
    private_volume!();
    use recovery::Choice;
    let dir = incident_fixture();
    let root = dir.path();
    let mut r = recovery::compare(root, three_rows()).unwrap();
    assert_eq!(r.coverage().0, 2);
    assert_eq!(r.details().1, 3);
    assert_eq!(r.inspect(&[0, 1], Choice::Drive), [0, 1]);
    assert_eq!(r.decide(root, &[0, 1], Choice::Drive).unwrap(), 2);
    r.inspect(&[2], Choice::Later);
    r.decide(root, &[2], Choice::Later).unwrap();
    assert_eq!(r.unresolved(), 1);
    r.acknowledge();
    assert!(!r.ready());
    drop(r);
    assert!(Profile::open(root).is_err());
    let mut r = recovery::compare(root, three_rows()).unwrap();
    assert_eq!(
        r.rows()
            .iter()
            .filter(|d| d.account == "A" && d.choice == Choice::Later)
            .count(),
        0
    );
    assert_eq!(r.unresolved(), 1);
    r.inspect(&[2], Choice::Both);
    r.decide(root, &[2], Choice::Both).unwrap();
    assert_eq!(r.unresolved(), 0);
    assert!(!r.ready());
    r.acknowledge();
    assert!(r.ready());
    assert!(Profile::open(root).is_err());
    r.approve(root, three_rows()).unwrap();
    let state = Profile::open(root).unwrap().0;
    state.check_dispatch().unwrap();
    assert_eq!(
        state
            .with(|c| c.query_row(
                "SELECT COUNT(*) FROM conflicts WHERE reason='review' AND decision IS NOT NULL",
                [],
                |row| row.get::<_, i64>(0)
            ))
            .unwrap(),
        3
    );
}
#[test]
fn u2_exact_preview_failed_save_and_stale_activation() {
    private_volume!();
    use recovery::Choice;
    use std::os::unix::fs::PermissionsExt;
    let bulk = incident_fixture();
    let mut inv = three_rows();
    let sample = inv.surveys[0].1.differences[0].clone();
    inv.surveys.truncate(1);
    inv.surveys[0].1.differences = (0..15000)
        .map(|i| {
            let mut row = sample.clone();
            row.remote.as_mut().unwrap().id = DriveItemId::new(format!("stable-{i}"));
            row.path = format!("folder/file-{i}").into();
            row.evidence = format!("provider/44/{i}-{}", "x".repeat(512));
            row
        })
        .collect();
    let ids: Vec<_> = (0..15000).collect();
    let mut batch = recovery::compare(bulk.path(), inv.clone()).unwrap();
    assert_eq!(batch.inspect(&ids, Choice::Drive), ids);
    assert_eq!(
        batch.decide(bulk.path(), &ids, Choice::Drive).unwrap(),
        15000
    );
    drop(batch);
    let mut reopened = recovery::compare(bulk.path(), inv.clone()).unwrap();
    assert_eq!(reopened.unresolved(), 0);
    reopened.acknowledge();
    reopened.approve(bulk.path(), inv).unwrap();
    let state = Profile::open(bulk.path()).unwrap().0;
    assert_eq!(state.with(|c|c.query_row("SELECT COUNT(*) FROM conflicts WHERE decision='drive' AND revision LIKE 'provider/44/sha256/%'",[],|r|r.get::<_,i64>(0))).unwrap(),15000);
    // This standalone fixture bypasses profile initialization. Request a
    // private directory even when the runner uses a permissive umask.
    let large = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let path = large.path().join("choices.json");
    let rows = (0..15000)
        .map(|i| (format!("{i:064x}"), Choice::Drive))
        .collect::<BTreeMap<_, _>>();
    storage::json(&path, &rows, false).unwrap();
    assert!(path.metadata().unwrap().len() > 1 << 20);
    assert_eq!(
        storage::read::<BTreeMap<String, Choice>>(&path).unwrap(),
        rows
    );
    let dir = incident_fixture();
    let root = dir.path();
    let mut r = recovery::compare(root, three_rows()).unwrap();
    r.inspect(&[0, 1], Choice::Drive);
    assert!(r.decide(root, &[0, 2], Choice::Drive).is_err());
    let saved = root
        .join("recovery")
        .join(&r.details().0.incident)
        .join("choices.json");
    fs::rename(&saved, saved.with_extension("held")).unwrap();
    r.inspect(&[0], Choice::Local);
    assert!(r.decide(root, &[0], Choice::Local).is_err());
    assert_eq!(r.unresolved(), 3);
    fs::rename(saved.with_extension("held"), &saved).unwrap();
    let group = [0, 1, 2];
    r.inspect(&group, Choice::Drive);
    r.decide(root, &group, Choice::Drive).unwrap();
    r.acknowledge();
    assert!(r.ready());
    // A failed reservation never enables Save. A failure at the first
    // save lock after a successful reservation survives restart.
    let lease = storage::lease(root, false).unwrap();
    lease.try_lock_shared().unwrap();
    assert!(r.inspect(&[0], Choice::Later).is_empty());
    drop(lease);
    assert_eq!(r.inspect(&[0], Choice::Later), [0]);
    let lease = storage::lease(root, false).unwrap();
    lease.try_lock_shared().unwrap();
    assert!(r.decide(root, &[0], Choice::Later).is_err());
    drop(lease);
    drop(r);
    let mut r = recovery::compare(root, three_rows()).unwrap();
    assert_eq!(r.unresolved(), 1);
    assert_eq!(r.rows()[0].choice, Choice::Later);
    r.inspect(&[0], Choice::Drive);
    r.decide(root, &[0], Choice::Drive).unwrap();
    fs::rename(&saved, saved.with_extension("held")).unwrap();
    assert_eq!(r.inspect(&[0], Choice::Later), [0]);
    assert!(r.decide(root, &[0], Choice::Later).is_err());
    fs::rename(saved.with_extension("held"), &saved).unwrap();
    r.acknowledge();
    assert!(!r.ready());
    assert_eq!(r.unresolved(), 1);
    r.inspect(&[1], Choice::Drive);
    r.decide(root, &[1], Choice::Drive).unwrap();
    r.acknowledge();
    assert!(!r.ready());
    drop(r);
    let mut r = recovery::compare(root, three_rows()).unwrap();
    r.acknowledge();
    assert_eq!(r.unresolved(), 1);
    assert_eq!(r.rows()[0].choice, Choice::Later);
    assert!(!r.ready());
    r.inspect(&[0], Choice::Drive);
    r.decide(root, &[0], Choice::Drive).unwrap();
    r.acknowledge();
    assert!(r.ready());
    let pending = saved.with_file_name("pending-choices.json");
    fs::remove_file(&pending).unwrap();
    assert!(r.approve(root, three_rows()).is_err());
    let mut r = recovery::compare(root, three_rows()).unwrap();
    assert_eq!(r.unresolved(), 3);
    r.inspect(&group, Choice::Drive);
    r.decide(root, &group, Choice::Drive).unwrap();
    r.acknowledge();
    let mut changed = three_rows();
    changed.surveys[0].1.differences[0].evidence.push('!');
    assert!(r.approve(root, changed.clone()).is_err());
    let next = recovery::compare(root, changed).unwrap();
    assert_eq!(next.unresolved(), 1);
    assert!(!next.ready());
    assert!(Profile::open(root).is_err());
}
#[test]
fn u3_status_and_restarts_never_grant_consent() {
    private_volume!();
    // A duplicate models the open file description inherited by a child
    // between spawn and exec. It must not extend the owner's critical section.
    let restart = tempdir().unwrap();
    let root = restart.path();
    let live = Profile::initialize(root).unwrap();
    let inherited = live.0.lease.guard.try_clone().unwrap();
    let guard = storage::lock(&root.join("locks/notices")).unwrap();
    guard.try_lock().unwrap();
    let duplicate = guard.try_clone().unwrap();
    let other = storage::lock(&root.join("locks/notices")).unwrap();
    assert!(other.try_lock().is_err());
    drop(guard);
    other.try_lock().unwrap();
    drop(live);
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(root).is_err());
    let review = recovery::compare(root, empty()).unwrap();
    assert!(!review.ready());
    drop((inherited, duplicate, other));
    let dir = incident_fixture();
    let root = dir.path();
    let mut incomplete = empty();
    incomplete.complete = false;
    let mut blocked = recovery::compare(root, incomplete).unwrap();
    blocked.acknowledge();
    assert!(!blocked.ready());
    assert_eq!(blocked.unresolved(), 1);
    assert_eq!(blocked.rows()[0].reason, Some("review-changed"));
    let report = recovery::compare(root, empty()).unwrap();
    for _ in 0..2 {
        assert!(Profile::paused(root).unwrap());
        assert!(recovery::health(root).unwrap().recovery);
        assert!(Profile::open(root).is_err());
        assert_eq!(report.details().1, 0);
        assert!(!report.ready());
    }
    assert!(report.approve(root, empty()).is_err());
    manual_pause_survives_restart_and_a_recovery_approval();
    mass_pause_predating_loss_survives_candidate_and_approval();
}
pub(crate) fn kill_at(root: &std::path::Path, step: &str) {
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
    };
    let mut worker = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "checks::process_death_at_sqlite_publication_upgrade_activation_and_rollback",
            "--nocapture",
        ])
        .env("RD_KILL_BOUNDARY", step)
        .current_dir(root)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let marker = format!("reached-{step}");
    let reached = BufReader::new(worker.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .any(|line| line.contains(&marker));
    if reached {
        worker.kill().unwrap()
    }
    let result = worker.wait().unwrap();
    assert!(reached && !result.success(), "{step}");
}

fn copy_intent() -> revolution_drive_application::ports::Intent {
    let mut intent = revolution_drive_application::ports::Intent::provider(
        &AccountId::new("one"),
        "review-copy",
        Some(&DriveItemId::new("source")),
        Some(&DriveItemId::new("docs")),
        "file",
    );
    intent.revision = format!("sha256/{}", "a".repeat(64));
    intent.path = "sibling".into();
    intent.digest = Some("4d8b6084f3d167b76cac66a22a91be02".into());
    intent
}

#[test]
fn j2_termination_across_reserved_prepared_and_sealed_records() {
    private_volume!();
    use revolution_drive_application::ports::Journal;
    for step in ["copy-claim", "copy-published", "copy-result"] {
        let d = tempfile::Builder::new()
            .prefix("rd-worker-")
            .tempdir()
            .unwrap();
        let root = d.path();
        drop(Profile::initialize(root).unwrap());
        kill_at(root, step);
        for _ in 0..2 {
            let state = Profile::open(root).unwrap().0;
            let pending = state.pending(&AccountId::new("one")).unwrap();
            assert_eq!(
                state.review_copy_confirmed(&copy_intent()).unwrap(),
                step == "copy-result"
            );
            if step == "copy-result" {
                assert!(pending.is_empty())
            } else {
                assert_eq!(pending.len(), 1);
                assert_eq!(pending[0].phase, "uncertain");
                assert_eq!(pending[0].attempts, 1);
                assert!(state.dispatch(&pending[0]).is_err());
                assert!(state.enqueue(copy_intent()).is_err());
            }
            let copy = root.join("sibling");
            assert_eq!(copy.exists(), step != "copy-claim");
            if copy.exists() {
                assert_eq!(fs::read(copy).unwrap(), b"kept")
            }
        }
    }
    for step in ["claim", "accepted", "result"] {
        let d = tempfile::Builder::new()
            .prefix("rd-worker-")
            .tempdir()
            .unwrap();
        let root = d.path();
        drop(Profile::initialize(root).unwrap());
        kill_at(root, step);
        for _ in 0..2 {
            let state = Profile::open(root).unwrap().0;
            let pending = state.pending(&AccountId::new("one")).unwrap();
            if step == "result" {
                assert!(pending.is_empty());
                state.with(|c|c.prepare("SELECT 1 FROM operations WHERE phase='confirmed' AND result_id='stable' AND attempts=1")?.exists([])).map(|ok|assert!(ok)).unwrap();
            } else {
                assert_eq!(pending.len(), 1);
                assert_eq!(pending[0].phase, "uncertain");
                assert_eq!(pending[0].attempts, 1);
                assert!(state.dispatch(&pending[0]).is_err());
            }
            let receipt = root.join("fake-provider");
            assert_eq!(receipt.exists(), step != "claim");
            if receipt.exists() {
                assert_eq!(fs::read(&receipt).unwrap(), b"received-once");
            }
        }
    }
    for step in [
        "journal-reserved",
        "journal-append",
        "journal-flushed",
        "commit",
        "journal-seal",
        "journal-published",
        "journal-marker",
    ] {
        let d = tempfile::Builder::new()
            .prefix("rd-worker-")
            .tempdir()
            .unwrap();
        let root = d.path();
        drop(Profile::initialize(root).unwrap());
        kill_at(root, step);
        let committed = matches!(
            step,
            "commit" | "journal-seal" | "journal-published" | "journal-marker"
        );
        for _ in 0..2 {
            let state = Profile::open(root).unwrap().0;
            assert_eq!(
                state.cursor(&AccountId::new("one")).unwrap().is_some(),
                committed
            );
            assert_eq!(
                segments::status(root).unwrap().position,
                if committed { 2 } else { 0 }
            );
            state.check_dispatch().unwrap();
        }
    }
}
#[test]
fn j8_second_reviewer_cannot_reuse_a_grant() {
    private_volume!();
    let tmp = tempdir().unwrap();
    let live = Profile::initialize(tmp.path()).unwrap();
    let id = recovery::health(tmp.path()).unwrap().backups[0].id.clone();
    recovery::choose(tmp.path(), &id).unwrap();
    assert!(live.0.check_dispatch().is_err());
    assert!(Profile::open(tmp.path()).is_err());
    drop(live);
    assert!(Profile::open(tmp.path()).is_err());
    let record = recovery::Incident::status(tmp.path()).unwrap().unwrap();
    assert_eq!(record.phase, "comparison-required");
    assert_eq!(record.selected, Some(id));
    let before = backup::snapshots(tmp.path(), &["pre-recovery"]).unwrap();
    assert_eq!(before.len(), 1);
    let mut ready = recovery::compare(tmp.path(), empty()).unwrap();
    ready.acknowledge();
    ready.approve(tmp.path(), empty()).unwrap();
    assert!(
        backup::snapshots(tmp.path(), &["pre-recovery"])
            .unwrap()
            .is_empty()
    );
    assert!(
        tmp.path()
            .join("recovery")
            .join(record.incident)
            .join("pre-recovery.sqlite3")
            .is_file()
    );
    let dir = incident_fixture();
    let root = dir.path();
    let mut first = recovery::compare(root, empty()).unwrap();
    first.acknowledge();
    let mut second = recovery::compare(root, empty()).unwrap();
    assert!(first.approve(root, empty()).is_err());
    second.acknowledge();
    second.approve(root, empty()).unwrap();
    assert!(recovery::compare(root, empty()).is_err());
    let state = Profile::open(root).unwrap().0;
    state.check_dispatch().unwrap();
    assert_eq!(segments::status(root).unwrap().sync_generation, 1);
}

#[test]
fn b07_mixed_groups_keep_blockers_across_restart() {
    private_volume!();
    use recovery::Choice;
    let dir = incident_fixture();
    let root = dir.path();
    let mut inv = three_rows();
    inv.surveys[0].1.differences[1].eligible = false;
    let mut r = recovery::compare(root, inv.clone()).unwrap();
    assert_eq!(r.coverage().0, 2);
    assert_eq!(r.rows()[1].reason, Some("review-identity"));
    assert_eq!(r.inspect(&[0, 1, 2], Choice::Drive), [0, 2]);
    assert!(r.decide(root, &[0], Choice::Drive).is_err());
    assert_eq!(r.inspect(&[0, 2], Choice::Drive), [0, 2]);
    assert_eq!(r.decide(root, &[0, 2], Choice::Drive).unwrap(), 2);
    assert_eq!(r.unresolved(), 1);
    assert_eq!(r.inspect(&[2], Choice::Later), [2]);
    r.decide(root, &[2], Choice::Later).unwrap();
    r.acknowledge();
    assert!(!r.ready());
    drop(r);
    let mut r = recovery::compare(root, inv.clone()).unwrap();
    assert_eq!(r.rows()[0].choice, Choice::Drive);
    assert!(!r.rows()[1].allows(Choice::Drive));
    assert_eq!(r.rows()[2].choice, Choice::Later);
    assert_eq!(r.unresolved(), 2);
    r.acknowledge();
    assert!(!r.ready());
    assert!(r.approve(root, inv).is_err());
    assert!(Profile::open(root).is_err());
}

#[test]
fn b06_low_space_cannot_record_a_displaced_version() {
    private_volume!();
    use recovery::Choice;
    use revolution_drive_application::ports::Journal;
    let dir = incident_fixture();
    let root = dir.path();
    let mut review = recovery::compare(root, three_rows()).unwrap();
    let ids = [0, 1, 2];
    assert_eq!(review.inspect(&ids, Choice::Drive), ids);
    assert_eq!(review.decide(root, &ids, Choice::Drive).unwrap(), 3);
    review.acknowledge();
    review.approve(root, three_rows()).unwrap();
    let state = Profile::open(root).unwrap().0;
    let owner = AccountId::new("A");
    let rows = state.reviewed(&owner).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        state
            .displaced(&owner, &rows[0], 1_u64 << 62, "remote")
            .is_err()
    );
    assert_eq!(
        fs::read_dir(root.join("recovery/displaced"))
            .unwrap()
            .count(),
        0
    );
    assert!(!root.join("recovery/displaced-metadata").exists());
    assert_eq!(state.reviewed(&owner).unwrap().len(), 2);
}

#[test]
fn rp07_pre_repair_is_discoverable_and_an_unpaired_image_never_establishes_loss() {
    private_volume!();
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let state = Profile::initialize(root).unwrap().0;
    state.set_cursor(&AccountId::new("one"), "first").unwrap();
    let point = backup::capture(
        &state.connection.lock().unwrap(),
        root,
        Kind::State,
        &state.lease.owner,
        "pre-repair",
    )
    .unwrap();
    drop(state);
    for class in backup::CLASSES {
        let dir = root.join("backups").join(class);
        if class != "pre-repair" && dir.exists() {
            fs::rename(dir, root.join(class)).unwrap();
        }
    }
    assert!(
        recovery::health(root)
            .unwrap()
            .backups
            .iter()
            .any(|b| b.class == "pre-repair")
    );
    let held = root.join("missing");
    fs::rename(&point, &held).unwrap();
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    assert!(Profile::open(root).is_err());
    let partial = recovery::Incident::status(root).unwrap().unwrap();
    assert_eq!(partial.phase, "incomplete-search");
    assert!(!partial.needs_setup());
    assert!(recovery::replace(root, &partial, |_| panic!("incomplete")).is_err());
    fs::rename(&held, &point).unwrap();
    recovery::Incident::redetect(root).unwrap();
    let complete = recovery::Incident::status(root).unwrap().unwrap();
    assert_eq!(
        complete.selected.as_deref(),
        point.file_stem().and_then(|s| s.to_str())
    );
    assert_eq!(complete.restored_commits, Some(0));
    let mut inputs = empty();
    inputs.accounts.insert("one".into());
    let mut reviewed = recovery::compare(root, inputs.clone()).unwrap();
    assert!(!reviewed.ready());
    reviewed.acknowledge();
    reviewed.approve(root, inputs).unwrap();
    Profile::open(root).unwrap().0.check_dispatch().unwrap();
}

#[test]
fn rp05_activation_protects_the_transaction_and_the_sibling_claim() {
    private_volume!();
    use crate::{recovery::Choice, segments::FAULT};
    for fault in [
        "quota-activation",
        "limited-activation",
        "falling-activation",
    ] {
        let volume = tempdir().unwrap();
        let own = tempfile::tempdir_in(volume.path()).unwrap();
        let peer = tempfile::tempdir_in(volume.path()).unwrap();
        let root = own.path();
        storage::directory(peer.path(), true).unwrap();
        drop(Profile::initialize(root).unwrap());
        let live = root.join("state.sqlite3");
        fs::write(&live, b"original damage").unwrap();
        assert!(Profile::open(root).is_err());
        let mut inv = three_rows();
        let sample = inv.surveys[0].1.differences[0].clone();
        inv.surveys.truncate(1);
        inv.surveys[0].1.differences = (0..1024)
            .map(|i| {
                let mut row = sample.clone();
                row.remote.as_mut().unwrap().id = DriveItemId::new(format!("stable-{i}"));
                row.path = format!("folder/file-{i}").into();
                row.evidence = format!("provider/44/{i}");
                row
            })
            .collect();
        let ids: Vec<_> = (0..1024).collect();
        let mut r = recovery::compare(root, inv.clone()).unwrap();
        assert_eq!(r.inspect(&ids, Choice::Drive), ids);
        assert_eq!(r.decide(root, &ids, Choice::Drive).unwrap(), 1024);
        r.acknowledge();
        let id = r.details().0.incident.clone();
        let folder = root.join("recovery").join(&id);
        let candidate = folder.join("candidate/state.sqlite3");
        let before = storage::digest(&candidate).unwrap();
        let report = storage::digest(&root.join("recovery.json")).unwrap();
        let original = FAULT.replace(fault);
        drop(storage::admit(peer.path(), 32 << 20, 0).unwrap());
        let err = r.approve(root, inv.clone()).unwrap_err();
        assert!(
            err.to_string().contains("space") || err.space_deferred(),
            "{fault} {err:?}"
        );
        assert_eq!(fs::read(&live).unwrap(), b"original damage");
        assert_eq!(
            fs::read(root.join("recovery/damaged").join(id).join("state.sqlite3")).unwrap(),
            b"original damage"
        );
        assert_eq!(storage::digest(&candidate).unwrap(), before);
        assert_eq!(
            storage::digest(&root.join("recovery.json")).unwrap(),
            report
        );
        assert!(!folder.join("approved.json").exists());
        if fault == "quota-activation" {
            FAULT.set("quota-active");
            assert!(storage::protect(peer.path(), 1).is_err());
        } else {
            assert_eq!(FAULT.get(), "migrate-low");
        }
        FAULT.set("quota-resolved");
        drop(storage::protect(peer.path(), 1).unwrap());
        assert_eq!(storage::reservations(peer.path()).unwrap().0, 32 << 20);
        let mut retry = recovery::compare(root, inv.clone()).unwrap();
        assert!(!retry.ready());
        retry.acknowledge();
        retry.approve(root, inv).unwrap();
        let state = Profile::open(root).unwrap().0;
        assert_eq!(
            state
                .with(|c| c.query_row(
                    "SELECT COUNT(*) FROM conflicts WHERE decision='drive'",
                    [],
                    |row| row.get::<_, i64>(0)
                ))
                .unwrap(),
            1024
        );
        assert_eq!(storage::reservations(peer.path()).unwrap().0, 32 << 20);
        storage::admit(peer.path(), 0, 1).unwrap().published(0);
        FAULT.set(original);
    }
}
