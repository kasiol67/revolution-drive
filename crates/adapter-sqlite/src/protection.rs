//! Read-only accounting for owned recovery evidence. One pass at maintenance
//! or on explicit diagnosis. A size threshold never authorizes removal.
use super::{profile::Result, storage};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const MIB: u64 = 1 << 20;
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    pub journal: u64,
    pub backups: u64,
    pub allocated: u64,
    #[serde(default)]
    pub incidents: u64,
    #[serde(default)]
    pub incident_allocated: u64,
    /// Unwritten bytes claimed by this installation and by the volume
    /// (the latter includes the former). Never add them to disk usage.
    #[serde(default)]
    pub reserved: Option<(u64, u64)>,
    /// Largest individual shortfall. Free space on different devices cannot be pooled.
    #[serde(default)]
    pub shortfall: u64,
    pub wal: u64,
    pub pinned: bool,
    #[serde(default)]
    pub retention_waiting: bool,
    #[serde(default)]
    pub incomplete: bool,
    #[serde(default)]
    pub interrupted_trial: bool,
    #[serde(default)]
    pub incomplete_backup: bool,
    pub investigate: bool,
    pub abnormal: bool,
}
fn level(total: u64, unexplained: bool) -> (bool, bool) {
    (total > 512 * MIB, total > 1024 * MIB && unexplained)
}
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Backup,
    Trial,
    Journal,
    Incident,
}
fn tree(dir: &Path, depth: u8, usage: &mut Usage, kind: Kind, unknown: &mut bool) -> Result<()> {
    storage::directory(dir, false)?;
    for item in fs::read_dir(dir)? {
        let item = item?;
        let path = item.path();
        if item.file_type()?.is_dir() && depth > 0 {
            tree(&path, depth - 1, usage, kind, unknown)?;
            continue;
        }
        if !storage::inspect(&path)? {
            return Err("storage.unknown".into());
        }
        let meta = path.symlink_metadata()?;
        let (size, allocated) = match kind {
            Kind::Backup | Kind::Trial => (&mut usage.backups, &mut usage.allocated),
            Kind::Journal => (&mut usage.journal, &mut usage.allocated),
            Kind::Incident => (&mut usage.incidents, &mut usage.incident_allocated),
        };
        *size = size.checked_add(meta.len()).ok_or("space.overflow")?;
        *allocated = allocated
            .checked_add(meta.blocks().checked_mul(512).ok_or("space.overflow")?)
            .ok_or("space.overflow")?;
        if kind == Kind::Incident {
            continue;
        }
        if kind == Kind::Trial {
            // A rehearsal is not a committed image. Its filename, even if
            // paired, cannot authorize cleanup or explain retained growth.
            usage.interrupted_trial = true;
            *unknown = true;
            continue;
        }
        let ext = path.extension().and_then(|v| v.to_str());
        if kind == Kind::Backup {
            *unknown |= match ext {
                Some("sqlite3") => !storage::inspect(&path.with_extension("json"))?,
                Some("json") => !storage::inspect(&path.with_extension("sqlite3"))?,
                Some("success") => false,
                _ => true,
            };
        } else {
            *unknown |= !matches!(ext, Some("bin" | "branch" | "aborted"));
        }
    }
    Ok(())
}
pub(crate) fn inspect(root: &Path, c: Option<&Connection>) -> Result<Usage> {
    let mut usage = Usage::default();
    let mut unknown = false;
    tree(
        &root.join("backups"),
        1,
        &mut usage,
        Kind::Backup,
        &mut unknown,
    )?;
    tree(
        &root.join("journal"),
        1,
        &mut usage,
        Kind::Journal,
        &mut unknown,
    )?;
    for class in ["migration", "retention"] {
        let path = root.join(class);
        match path.symlink_metadata() {
            Ok(_) => tree(&path, 1, &mut usage, Kind::Trial, &mut unknown)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    let incidents = root.join("recovery");
    if incidents.try_exists()? {
        tree(&incidents, 4, &mut usage, Kind::Incident, &mut unknown)?;
    }
    usage.reserved = storage::reservations(root).ok();
    usage.shortfall = storage::shortfall(root)?;
    for name in [
        "state.sqlite3-wal",
        "drive-index.sqlite3-wal",
        "versions.sqlite3-wal",
    ] {
        let path = root.join(name);
        if storage::inspect(&path)? {
            usage.wal = usage
                .wal
                .checked_add(path.symlink_metadata()?.len())
                .ok_or("space.overflow")?;
        }
    }
    usage.incomplete_backup = super::backup::incomplete(root)?;
    usage.incomplete = usage.incomplete_backup || usage.interrupted_trial;
    usage.pinned = storage::inspect(&root.join("recovery.json"))?
        || match c {
            Some(c) => super::segments::points::live(c)?,
            None => false,
        };
    assess(root, &mut usage, unknown)?;
    Ok(usage)
}
pub(super) fn assess(root: &Path, usage: &mut Usage, unknown: bool) -> Result<()> {
    let total = usage
        .journal
        .checked_add(usage.backups)
        .and_then(|v| v.checked_add(usage.incidents))
        .ok_or("space.overflow")?;
    let (waiting, unexplained) = super::backup::rotation_status(root)?;
    usage.retention_waiting = waiting;
    (usage.investigate, usage.abnormal) = level(total, unknown || unexplained);
    if usage.investigate && !unknown {
        // A matching pair of names is insufficient to explain growth.
        let installation: super::profile::Installation =
            storage::read(&root.join("installation.json"))?;
        // Include old files left by interrupted retirement and unknown
        // branches. A suffix alone is never evidence of retained history.
        // An unknown file is a growth diagnostic. A failed walk is positive
        // evidence of damage, even if an earlier audit in this pass succeeded.
        let retained = super::segments::hold_damage(
            root,
            &installation.id,
            super::segments::retained_size(root, &installation),
        )?;
        if retained != usage.journal {
            usage.abnormal = total > 1024 * MIB;
        }
        let classes = super::backup::CLASSES;
        for path in super::backup::snapshots(root, &classes)? {
            if [super::schema::Kind::State, super::schema::Kind::Stream]
                .into_iter()
                .all(|kind| super::backup::verified(&path, kind, &installation.id).is_err())
            {
                usage.abnormal = total > 1024 * MIB;
                break;
            }
        }
    }
    Ok(())
}
pub(crate) fn record(root: &Path, c: &Connection) -> Result<()> {
    let usage = inspect(root, Some(c))?;
    storage::json(&root.join("protection-usage.json"), &usage, true)
}
pub(crate) fn warning(root: &Path) -> Result<bool> {
    let path = root.join("protection-usage.json");
    if !storage::inspect(&path)? {
        return Ok(false);
    }
    let sample = storage::read::<Usage>(&path)?;
    Ok(sample.abnormal || sample.incomplete)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rp06_interrupted_migration_and_retention_images_are_protected_and_counted() {
        private_volume!();
        use std::os::unix::fs::symlink;
        for class in ["migration", "retention"] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let state = crate::Profile::initialize(root).unwrap().0;
            let c = state.connection.lock().unwrap();
            let dir = root.join(class);
            storage::directory(&dir, true).unwrap();
            let start = inspect(root, Some(&c)).unwrap();
            assert!(!start.incomplete);
            assert!(!start.interrupted_trial && !start.incomplete_backup);
            let image = dir.join("trial-stop.sqlite3");
            let log = dir.join("trial-stop.sqlite3-journal");
            let mut file = storage::fresh(&image).unwrap();
            use std::io::Write;
            file.write_all(b"kept").unwrap();
            file.set_len(512 * MIB + 1).unwrap();
            file.sync_all().unwrap();
            let midway = inspect(root, Some(&c)).unwrap();
            assert!(midway.incomplete && midway.investigate && !midway.abnormal);
            assert!(midway.interrupted_trial && !midway.incomplete_backup);
            record(root, &c).unwrap();
            let saved: Usage = storage::read(&root.join("protection-usage.json")).unwrap();
            assert!(saved.interrupted_trial && !saved.incomplete_backup && warning(root).unwrap());
            let mut sidecar = storage::fresh(&log).unwrap();
            sidecar.write_all(b"journal").unwrap();
            sidecar.set_len(512 * MIB).unwrap();
            sidecar.sync_all().unwrap();
            record(root, &c).unwrap();
            let end = inspect(root, Some(&c)).unwrap();
            assert_eq!(end.backups - start.backups, 1024 * MIB + 1);
            assert_eq!(
                end.allocated - start.allocated,
                (file.metadata().unwrap().blocks() + sidecar.metadata().unwrap().blocks()) * 512
            );
            assert!(end.abnormal && end.incomplete && warning(root).unwrap());
            assert!(image.is_file() && log.is_file());
            let backup = root.join("backups/manual");
            storage::directory(&backup, true).unwrap();
            let half = storage::fresh(&backup.join("orphan.sqlite3")).unwrap();
            half.sync_all().unwrap();
            let both = inspect(root, Some(&c)).unwrap();
            assert!(both.interrupted_trial && both.incomplete_backup && both.incomplete);
            symlink(&image, dir.join("untrusted")).unwrap();
            assert!(inspect(root, Some(&c)).is_err());
            assert_eq!(file.metadata().unwrap().len(), 512 * MIB + 1);
        }
    }
    #[test]
    fn rp05_growth_is_diagnostic_and_counts_physical_files_once() {
        private_volume!();
        for d in [-1, 0, 1] {
            let low = (512 * MIB).checked_add_signed(d).unwrap();
            let high = (1024 * MIB).checked_add_signed(d).unwrap();
            assert_eq!(level(low, true), (d > 0, false));
            assert_eq!(level(high, true), (true, d > 0));
            assert_eq!(level(high, false), (true, false));
            assert_eq!(
                storage::capacity((2u64 << 30).checked_add_signed(d).unwrap(), 0, 0).is_ok(),
                d >= 0
            );
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let s = crate::Profile::initialize(root).unwrap().0;
        let c = s.connection.lock().unwrap();
        let dir = root.join("journal/9");
        storage::directory(&dir, true).unwrap();
        let excess = dir.join("0.bin");
        storage::fresh(&excess)
            .unwrap()
            .set_len(1024 * MIB + 1)
            .unwrap();
        record(root, &c).unwrap();
        assert!(warning(root).unwrap() && excess.exists());
        fs::remove_file(excess).unwrap();
        let before = inspect(root, Some(&c)).unwrap();
        let path = root.join("backups/hourly/interrupted.sqlite3");
        storage::fresh(&path)
            .unwrap()
            .set_len(1024 * MIB + 1)
            .unwrap();
        let after = inspect(root, Some(&c)).unwrap();
        assert!(after.investigate && after.abnormal);
        assert_eq!(after.backups - before.backups, 1024 * MIB + 1);
        assert!(after.allocated < after.backups);
        assert!(path.exists());
        storage::json(&path.with_extension("json"), &"broken", false).unwrap();
        let paired = inspect(root, Some(&c)).unwrap();
        assert!(paired.investigate && paired.abnormal);
        fs::hard_link(&path, root.join("backups/hourly/alias.sqlite3")).unwrap();
        assert!(inspect(root, Some(&c)).is_err());
        assert!(path.exists());
    }

    #[test]
    fn rp05_outstanding_claims_are_distinct_from_stored_and_incident_bytes() {
        private_volume!();
        use revolution_drive_application::ports::{Intent, Journal};
        // Use a private shared ledger for two real profiles. A held lease
        // must be reported as unavailable, even when held by the other
        // profile, without depending on the timing of unrelated fixtures.
        let volume = tempfile::tempdir().unwrap();
        let temp = tempfile::tempdir_in(volume.path()).unwrap();
        let other = tempfile::tempdir_in(volume.path()).unwrap();
        crate::segments::FAULT.set("sample-volume");
        let root = temp.path();
        let state = crate::Profile::initialize(root).unwrap().0;
        let second = crate::Profile::initialize(other.path()).unwrap().0;
        let guard = storage::admit(other.path(), 4096, 1).unwrap();
        assert_eq!(inspect(root, None).unwrap().reserved, None);
        drop(guard);
        assert_eq!(inspect(root, None).unwrap().reserved, Some((0, 4096)));
        let sample = || {
            for _ in 0..500 {
                let usage = inspect(root, None).unwrap();
                if let Some((own, total)) = usage.reserved {
                    assert!(total >= own);
                    return own;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("no reservation sample");
        };
        assert_eq!(sample(), 0);
        let account = crate::AccountId::new("one");
        let mut intent = Intent::provider(
            &account,
            "stream-create",
            None,
            Some(&crate::DriveItemId::new("parent")),
            "name",
        );
        intent.revision = "4:1".into();
        intent.stage = Some("stage".into());
        intent.digest = Some("digest".into());
        let op = state.enqueue(intent).unwrap();
        assert!(sample() > 0);
        let id = crate::DriveItemId::new("receipt");
        let op = state.bind(&op, &id).unwrap();
        state.dispatch(&op).unwrap();
        let pending = sample();
        assert!(pending > 0);
        assert_eq!(
            inspect(root, None).unwrap().reserved,
            Some((pending, pending + 4096))
        );
        storage::admit(other.path(), 0, 1).unwrap().published(0);
        second.check_dispatch().unwrap();
        assert_eq!(
            inspect(root, None).unwrap().reserved,
            Some((pending, pending))
        );
        let held = storage::protect(root, 0).unwrap();
        assert_eq!(inspect(root, None).unwrap().reserved, None);
        drop(held);
        assert_eq!(sample(), pending);
        state.confirm(&op, &id, &[]).unwrap();
        assert_eq!(sample(), 0);
        let folder = root.join("recovery/1");
        storage::directory(&folder, true).unwrap();
        let image = folder.join("pre-recovery.sqlite3");
        storage::fresh(&image)
            .unwrap()
            .set_len(512 * MIB + 1)
            .unwrap();
        let usage = inspect(root, None).unwrap();
        assert_eq!(usage.incidents, 512 * MIB + 1);
        assert_eq!(
            usage.incident_allocated,
            image.metadata().unwrap().blocks() * 512
        );
        assert!(usage.investigate && !usage.abnormal);
        fs::hard_link(&image, root.join("backups/hourly/alias.sqlite3")).unwrap();
        assert!(inspect(root, None).is_err());
        crate::segments::FAULT.set("");
    }
}
