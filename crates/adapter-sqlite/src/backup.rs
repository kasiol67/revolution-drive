//! Verified generations. A manifest is the final publication step.
use super::{
    profile::{Result, id, now},
    schema::{self, Kind},
    storage,
};
use rusqlite::{
    Connection,
    backup::{Backup, StepResult},
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::{fs, time::Duration};

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(crate) struct Snapshot {
    pub profile: String,
    pub database: String,
    pub schema: i64,
    pub snapshot: String,
    pub utc: u64,
    pub generation: i64,
    pub length: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cut: Option<(super::segments::Cut, String)>,
}

fn size_hint(from: &Connection) -> Result<u64> {
    let n: i64 = from.query_row(
        "SELECT page_size*page_count FROM pragma_page_size,pragma_page_count",
        [],
        |row| row.get(0),
    )?;
    u64::try_from(n)?
        .checked_add(1 << 20)
        .ok_or_else(|| "space.overflow".into())
}
pub(crate) fn copy(root: &Path, from: &Connection, path: &Path) -> Result<()> {
    let peak = size_hint(from)?;
    let mut volume = storage::protect(root, peak)?;
    volume.allocate_at(path.parent().ok_or("space.destination")?, peak, |volume| {
        copy_locked(root, volume, from, path)
    })
}
#[cfg(test)]
fn inject_capture(point: &str) -> Result<()> {
    if matches!(
        (super::segments::FAULT.get(), point),
        ("quota-image", "image-copy")
            | ("quota-manifest", "image-manifest")
            | ("quota-daily", "daily-copy")
            | ("quota-daily-manifest", "daily-manifest")
    ) {
        return Err(std::io::Error::from(std::io::ErrorKind::QuotaExceeded).into());
    }
    if super::segments::FAULT.get() == point {
        return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
    }
    Ok(())
}
// Keep the device lease through each bounded extension. Page progress
// may refer to dirty cache pages, so credit only bytes already allocated
// to this destination and reserve space for finalization and the manifest.
fn extend(root: &Path, volume: &mut storage::Volume, path: &Path, size: u64) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    if !storage::inspect(path)? {
        return Err("storage.missing".into());
    }
    let meta = path.symlink_metadata()?;
    let allocated = meta
        .blocks()
        .checked_mul(512)
        .ok_or("space.overflow")?
        .min(meta.len());
    let remaining = size
        .saturating_sub(allocated)
        .checked_add(1 << 20)
        .ok_or("space.overflow")?;
    volume.remaining(root, remaining)?;
    Ok(())
}
fn copy_locked(
    root: &Path,
    volume: &mut storage::Volume,
    from: &Connection,
    path: &Path,
) -> Result<()> {
    let peak = size_hint(from)?;
    volume.remaining(root, peak)?;
    copy_pages(
        root,
        volume,
        from,
        path,
        peak - (1 << 20),
        storage::connect(path, true, false)?,
    )
}
fn copy_pages(
    root: &Path,
    volume: &mut storage::Volume,
    from: &Connection,
    path: &Path,
    size: u64,
    mut dst: Connection,
) -> Result<()> {
    {
        let handle = Backup::new(from, &mut dst)?;
        let mut retries = 0;
        let started = std::time::Instant::now();
        loop {
            if started.elapsed() > Duration::from_secs(300) {
                return Err("backup.timeout".into());
            }
            extend(root, volume, path, size)?;
            #[cfg(test)]
            inject_capture("image-copy")?;
            #[cfg(test)]
            if super::segments::FAULT.get() == "quota-trial"
                && !path.starts_with(root.join("backups"))
            {
                return Err(std::io::Error::from(std::io::ErrorKind::QuotaExceeded).into());
            }
            match handle.step(128)? {
                StepResult::Done => break,
                StepResult::More => {
                    #[cfg(test)]
                    if super::segments::FAULT.get() == "falling-step" {
                        super::segments::FAULT.set("fallen");
                    }
                    std::thread::yield_now()
                }
                StepResult::Busy | StepResult::Locked if retries < 8 => {
                    retries += 1;
                    std::thread::sleep(Duration::from_millis(25));
                }
                _ => return Err("backup.incomplete".into()),
            }
        }
    }
    dst.pragma_update(None, "journal_mode", "DELETE")?;
    #[cfg(test)]
    inject_capture("image-close")?;
    dst.close().map_err(|(_, e)| e)?;
    fs::File::open(path)?.sync_all()?;
    volume.remaining(root, 1 << 20)?;
    Ok(())
}

/// Keep a shared file lease until the last verification reader closes.
pub(crate) struct Image {
    db: Connection,
    _reader: storage::Guard,
}
impl std::ops::Deref for Image {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.db
    }
}
impl std::ops::DerefMut for Image {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.db
    }
}
pub(crate) fn verified(path: &Path, kind: Kind, owner: &str) -> Result<(Snapshot, Image)> {
    if !storage::inspect(path)? {
        return Err("backup.identity".into());
    }
    let reader = storage::Guard(fs::File::open(path)?);
    reader.try_lock_shared()?;
    let meta: Snapshot = storage::read(path)?;
    if meta.profile != owner
        || meta.database != kind.file()
        || path.file_stem().and_then(|s| s.to_str()) != Some(meta.snapshot.as_str())
    {
        return Err("backup.identity".into());
    }
    let file = path.with_extension("sqlite3");
    for suffix in &storage::SUFFIXES[1..] {
        if storage::inspect(&file.with_extension(format!("sqlite3{suffix}")))? {
            return Err("backup.sidecar".into());
        }
    }
    if storage::digest(&file)? != meta.sha256 || file.metadata()?.len() != meta.length {
        return Err("backup.digest".into());
    }
    let c = storage::connect(&file, false, true)?;
    if schema::validate(&c, kind, owner)? != meta.schema
        || schema::generation(&c)? != meta.generation
        || super::segments::snapshot_version(
            &c,
            kind,
            meta.cut
                .as_ref()
                .is_some_and(|(_, digest)| digest.starts_with("dependencies/2/")),
        )? != meta.cut
    {
        return Err("backup.invalid".into());
    }
    Ok((
        meta,
        Image {
            db: c,
            _reader: reader,
        },
    ))
}

pub(crate) const CLASSES: [&str; 8] = [
    "technical",
    "hourly",
    "daily",
    "manual",
    "pre-migration",
    "pre-recovery",
    "pre-repair",
    "epoch",
];

// A single surviving partner can belong to a protected route. Discovery
// for recovery may skip unpaired files, but retirement may not.
pub(crate) fn incomplete(root: &Path) -> Result<bool> {
    let base = root.join("backups");
    if matches!(fs::symlink_metadata(&base),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
        return Ok(false);
    }
    storage::directory(&base, false)?;
    for directory in fs::read_dir(&base)? {
        let dir = directory?.path();
        if !dir
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|class| CLASSES.contains(&class))
        {
            return Ok(true);
        }
        storage::directory(&dir, false)?;
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            if !matches!(
                path.extension().and_then(|s| s.to_str()),
                Some("sqlite3" | "json" | "success")
            ) || !storage::inspect(&path.with_extension("json"))?
                || !storage::inspect(&path.with_extension("sqlite3"))?
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(crate) fn snapshots(root: &Path, classes: &[&str]) -> Result<Vec<PathBuf>> {
    let mut files = vec![];
    let base = root.join("backups");
    if !matches!(fs::symlink_metadata(&base),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
        storage::directory(&base, false)?;
    }
    for class in classes {
        let dir = root.join("backups").join(class);
        if matches!(fs::symlink_metadata(&dir),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
            continue;
        }
        storage::directory(&dir, false)?;
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|s| s == "json") {
                files.push(path)
            }
        }
    }
    Ok(files)
}

pub(crate) fn capture(
    c: &Connection,
    root: &Path,
    kind: Kind,
    owner: &str,
    class: &str,
) -> Result<PathBuf> {
    capture_at(c, root, kind, owner, class, now()?)
}

fn backup_directory(
    volume: &mut storage::Volume,
    root: &Path,
    dir: &Path,
    peak: u64,
) -> Result<fs::File> {
    let base = root.join("backups");
    volume.allocate_at(root, peak, |_| storage::directory(&base, true))?;
    volume.allocate_at(&base, peak, |_| storage::directory(dir, true))
}

pub(crate) fn capture_at(
    c: &Connection,
    root: &Path,
    kind: Kind,
    owner: &str,
    class: &str,
    utc: u64,
) -> Result<PathBuf> {
    let dir = root.join("backups").join(class);
    let snapshot = id()?;
    let file = dir.join(format!("{snapshot}.sqlite3"));
    let bytes = size_hint(c)?;
    #[cfg(test)]
    let bytes = if super::segments::FAULT.get() == "waiting-image" {
        600 << 20
    } else {
        bytes
    };
    let mut volume = if kind == Kind::State && schema::validate(c, kind, owner)? == kind.version() {
        storage::admit(root, super::segments::outstanding(c)?, bytes)?
    } else {
        storage::protect(root, bytes)?
    };
    let _parent = backup_directory(&mut volume, root, &dir, bytes)?;
    volume.allocate_at(&dir, bytes, |volume| {
        copy_locked(root, volume, c, &file)?;
        let check = storage::connect(&file, false, true)?;
        #[cfg(test)]
        inject_capture("image-digest")?;
        let meta = Snapshot {
            profile: owner.into(),
            database: kind.file().into(),
            schema: schema::validate(&check, kind, owner)?,
            snapshot,
            cut: super::segments::snapshot(&check, kind)?,
            utc,
            generation: schema::generation(&check)?,
            length: file.metadata()?.len(),
            sha256: storage::digest(&file)?,
        };
        check.close().map_err(|(_, e)| e)?;
        let manifest = file.with_extension("json");
        #[cfg(test)]
        if class == "manual" {
            crate::checks::boundary("snapshot");
        }
        #[cfg(test)]
        inject_capture("image-manifest")?;
        #[cfg(test)]
        if super::segments::FAULT.get() == "falling-publication" {
            super::segments::FAULT.set("fallen");
        }
        volume.remaining(root, 1 << 20)?;
        storage::json(&manifest, &meta, false)?;
        #[cfg(test)]
        inject_capture("image-verify")?;
        verified(&manifest, kind, owner)?;
        #[cfg(test)]
        if class == "manual" {
            crate::checks::boundary("manifest");
        }
        Ok(manifest)
    })
}

/// Coincident schedules keep independent names and manifests. Ask the
/// filesystem for copy-on-write extents. Never use hard links.
fn daily_from_hourly(root: &Path, owner: &str, path: &Path) -> Result<()> {
    let (mut meta, _reader) = verified(path, Kind::State, owner)?;
    let dir = root.join("backups/daily");
    let input = fs::File::open(path.with_extension("sqlite3"))?;
    meta.snapshot = id()?;
    let file = dir.join(format!("{}.sqlite3", meta.snapshot));
    let peak = meta.length.checked_add(1 << 20).ok_or("space.overflow")?;
    let mut volume = storage::admit(root, super::segments::outstanding(&_reader)?, peak)?;
    let parent = backup_directory(&mut volume, root, &dir, peak)?;
    volume.allocate_at(&dir, peak, |volume| {
        let mut output = storage::fresh(&file)?;
        #[cfg(test)]
        inject_capture("daily-copy")?;
        match rustix::fs::ioctl_ficlone(&output, &input) {
            Ok(()) => (),
            Err(
                rustix::io::Errno::OPNOTSUPP
                | rustix::io::Errno::NOTTY
                | rustix::io::Errno::INVAL
                | rustix::io::Errno::NOSYS,
            ) => {
                use std::io::Read;
                if output.metadata()?.len() != 0 {
                    return Err("backup.incomplete".into());
                }
                let mut left = meta.length;
                while left != 0 {
                    extend(root, volume, &file, meta.length)?;
                    let n = left.min(512 << 10);
                    if std::io::copy(&mut (&input).take(n), &mut output)? != n {
                        return Err("backup.incomplete".into());
                    }
                    left -= n;
                }
                if input.metadata()?.len() != meta.length {
                    return Err("backup.incomplete".into());
                }
            }
            Err(e) => return Err(e.into()),
        }
        output.sync_all()?;
        drop(output);
        parent.sync_all()?;
        if storage::digest(&file)? != meta.sha256 {
            return Err("backup.digest".into());
        }
        let manifest = file.with_extension("json");
        volume.remaining(root, 1 << 20)?;
        #[cfg(test)]
        inject_capture("daily-manifest")?;
        storage::json(&manifest, &meta, false)?;
        verified(&manifest, Kind::State, owner)?;
        Ok(())
    })
}

pub(crate) fn due(c: &Connection, root: &Path, owner: &str, at: u64) -> Result<()> {
    match scheduled(c, root, owner, at) {
        Err(e) if storage::waiting(root, &*e)? => Ok(()),
        result => result,
    }
}
fn daily_credit(root: &Path, image: String, day: u64) -> Result<bool> {
    let path = root.join("daily-rollback.json");
    if storage::inspect(&path)? {
        let (prior, covered): (String, u64) = storage::read(&path)?;
        if prior == image {
            return Ok(covered == day);
        }
    }
    storage::publish_json(root, &path, &(image, day), true)?;
    Ok(true)
}
fn scheduled(c: &Connection, root: &Path, owner: &str, at: u64) -> Result<()> {
    resume_release(root, owner)?;
    // Reader locks and interrupted post-publication rotation can leave
    // extra copies behind. Retry even without another database change.
    if !incomplete(root)? && !storage::inspect(&root.join("recovery.json"))? {
        let p: crate::profile::Installation = storage::read(&root.join("installation.json"))?;
        if p.id != owner || p.committing.is_some() || p.incident.is_some() {
            return Err("backup.owner".into());
        }
        let current = p.journal.as_ref().and_then(|b| b.protected_snapshot());
        if snapshots(root, &["technical"])?.len() > 2 {
            rotate_technical(root, owner, current.unwrap_or_default())?;
        }
    }
    let generation = schema::generation(c)?;
    let mut captured: Option<PathBuf> = None;
    for (class, period, keep) in [("hourly", 3600, 6), ("daily", 86400, 7)] {
        let mut copies = vec![];
        let mut complete = true;
        let mut future = None;
        for path in snapshots(root, &[class])? {
            if let Ok((m, _)) = verified(&path, Kind::State, owner) {
                // A wall-clock correction must neither consume a retention
                // slot nor suppress captures in the current time frame.
                if m.utc <= at {
                    copies.push((m.utc, m.generation, path));
                } else if generation == m.generation
                    && m.cut.is_some()
                    && m.cut == super::segments::snapshot(c, Kind::State)?
                {
                    future = future.max(Some((m.utc, m.snapshot)));
                }
            } else {
                complete = false;
            }
        }
        copies.sort();
        let current = copies.last().is_some_and(|(utc, prior, _)| {
            at / period == utc / period || (class == "hourly" && generation == *prior)
        });
        let covered_after_rollback = match future {
            None => false,
            Some(_) if current || class == "hourly" => true,
            // A revalidated image of this exact state may stand in for
            // only one day after a rollback, including across restart.
            Some((_, image)) => daily_credit(root, image, at / period)?,
        };
        if current || covered_after_rollback {
            if complete
                && copies.len() > keep
                && !incomplete(root)?
                && !storage::inspect(&root.join("recovery.json"))?
            {
                for (_, _, path) in copies.iter().rev().skip(keep) {
                    release(path, Kind::State, owner)?;
                }
            }
            continue;
        }
        if let Some(ref path) = captured {
            daily_from_hourly(root, owner, path)?;
        } else {
            captured = Some(capture_at(c, root, Kind::State, owner, class, at)?);
        }
        if !complete || incomplete(root)? || storage::inspect(&root.join("recovery.json"))? {
            continue;
        }
        for (_, _, path) in copies.iter().rev().skip(keep - 1) {
            // Forget only a revalidated generation, after the new commit point.
            release(path, Kind::State, owner)?;
        }
        storage::directory(&root.join("backups").join(class), false)?.sync_all()?;
    }
    prune_migrations(root, owner, at)
}

// A failed allocation pins its exact parent directory until reprobed.
// Keep that private directory stable, and scope only the individual DB
// to this rehearsal. SQLite must close before its TempPath is dropped.
fn trial_copy(root: &Path, from: &Connection, class: &str) -> Result<tempfile::TempPath> {
    let dir = root.join(class);
    let peak = size_hint(from)?;
    let mut volume = storage::protect(root, peak)?;
    volume.incident_directory(&dir, peak)?;
    storage::directory(root, false)?.sync_all()?;
    volume.allocate_at(&dir, peak, |volume| {
        let path = tempfile::Builder::new()
            .prefix("trial-")
            .suffix(".sqlite3")
            .tempfile_in(&dir)?
            .into_temp_path();
        let db = storage::connect(&path, false, false)?;
        copy_pages(root, volume, from, &path, peak - (1 << 20), db)?;
        Ok(path)
    })
}

pub(crate) fn migrate(c: &mut Connection, root: &Path, kind: Kind, owner: &str) -> Result<()> {
    let saved = capture(c, root, kind, owner, "pre-migration")?;
    let (_, source) = verified(&saved, kind, owner)?;
    let path = trial_copy(root, &source, "migration")?;
    let mut test = storage::connect(&path, false, false)?;
    schema::migrate(root, &mut test, kind, owner)?;
    test.close().map_err(|(_, e)| e)?;
    schema::validate(&storage::connect(&path, false, true)?, kind, owner)?;
    schema::migrate(root, c, kind, owner)?;
    schema::validate(c, kind, owner)?;
    migration_complete(&saved, owner)
}

pub(crate) fn migration_complete(path: &Path, owner: &str) -> Result<()> {
    let m: Snapshot = storage::read(path)?;
    if m.profile != owner {
        return Err("migration.owner".into());
    }
    let root = path.ancestors().nth(3).ok_or("backup.path")?;
    storage::publish_json(
        root,
        &path.with_extension("success"),
        &(m.snapshot, m.sha256, now()?),
        false,
    )
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Retirement {
    class: String,
    image: Snapshot,
    identity: (u64, u64),
    proof: Option<String>,
}

// Removing the manifest is the commit point. If it survived a stop,
// cancel and recompute eligibility. Otherwise finish only the exact
// image and completion record identified under the exclusive lease.
fn resume_release(root: &Path, owner: &str) -> Result<()> {
    let path = root.join("retirement.json");
    if !storage::inspect(&path)? {
        return Ok(());
    }
    let r: Retirement = storage::read(&path)?;
    let id = &r.image.snapshot;
    if r.image.profile != owner
        || id.parse::<u128>()?.to_string() != *id
        || !matches!(
            r.class.as_str(),
            "hourly" | "daily" | "technical" | "pre-migration"
        )
        || !matches!(r.image.database.as_str(),db if db==Kind::State.file()||db==Kind::Stream.file())
    {
        return Err("backup.retirement".into());
    }
    let folder = root.join("backups").join(&r.class);
    let dir = storage::directory(&folder, false)?;
    dir.sync_all()?;
    let manifest = folder.join(format!("{id}.json"));
    if !storage::inspect(&manifest)? {
        let file = manifest.with_extension("sqlite3");
        let proof = manifest.with_extension("success");
        if storage::inspect(&proof)? && Some(storage::digest(&proof)?) != r.proof {
            return Err("backup.retirement".into());
        }
        if storage::inspect(&file)? {
            storage::standalone(&file)?;
            if storage::identity(&file)? != r.identity
                || storage::digest(&file)? != r.image.sha256
                || file.metadata()?.len() != r.image.length
            {
                return Err("backup.retirement".into());
            }
            fs::remove_file(file)?;
        }
        if storage::inspect(&proof)? {
            fs::remove_file(proof)?;
        }
        dir.sync_all()?;
    }
    fs::remove_file(path)?;
    storage::directory(root, false)?.sync_all()?;
    Ok(())
}
fn release(path: &Path, kind: Kind, owner: &str) -> Result<()> {
    let (meta, image) = verified(path, kind, owner)?;
    drop(image);
    let writer = storage::Guard(fs::File::open(path)?);
    match writer.try_lock() {
        Ok(()) => (),
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    let folder = path.parent().ok_or("backup.path")?;
    let root = folder
        .parent()
        .and_then(Path::parent)
        .ok_or("backup.path")?;
    let class = folder
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("backup.path")?;
    let proof = path.with_extension("success");
    let file = path.with_extension("sqlite3");
    if !matches!(class, "hourly" | "daily" | "pre-migration" | "technical")
        || storage::digest(&file)? != meta.sha256
    {
        return Err("backup.retirement".into());
    }
    let r = Retirement {
        class: class.into(),
        image: meta,
        identity: storage::identity(&file)?,
        proof: storage::inspect(&proof)?
            .then(|| storage::digest(&proof))
            .transpose()?,
    };
    storage::publish_json(root, &root.join("retirement.json"), &r, false)?;
    fs::remove_file(path)?;
    resume_release(root, owner)
}

// Historical claims are not permanent pins once replay against the
// independent head proves a terminal outcome and a current successor
// carries that exact generation. Missing evidence always retains the pin.
pub(crate) fn resolved(root: &Path, owner: &str, prior: &Connection) -> Result<bool> {
    use super::segments;
    if !segments::points::live(prior)? {
        return Ok(true);
    }
    let p: crate::profile::Installation = storage::read(&root.join("installation.json"))?;
    if p.id != owner || p.committing.is_some() || p.incident.is_some() || p.mass_paused {
        return Ok(false);
    }
    let mut current = false;
    for file in snapshots(root, &["technical", "daily", "hourly"])? {
        if let Ok((m, c)) = verified(&file, Kind::State, owner)
            && m.generation == p.generation
            && m.schema == Kind::State.version()
            && segments::verify(&c, root, &p).is_ok()
            && !segments::points::live(&c)?
        {
            current = true;
            break;
        }
    }
    if !current {
        return Ok(false);
    }
    let path = trial_copy(root, prior, "retention")?;
    let mut trial = storage::connect(&path, false, false)?;
    segments::restore(root, &p, &mut trial, false, &mut Default::default())?;
    segments::verify(&trial, root, &p)?;
    Ok(!segments::points::live(&trial)?)
}
fn prune_migrations(root: &Path, owner: &str, at: u64) -> Result<()> {
    if incomplete(root)? || storage::inspect(&root.join("recovery.json"))? {
        return Ok(());
    }
    let paths = snapshots(root, &["pre-migration"])?;
    if paths.is_empty() {
        return Ok(());
    }
    for kind in [Kind::State, Kind::Stream] {
        let mut valid = vec![];
        for path in &paths {
            let proof = path.with_extension("success");
            if !storage::inspect(&proof)? {
                continue;
            }
            let Ok((m, db)) = verified(path, kind, owner) else {
                continue;
            };
            let (id, digest, utc): (String, String, u64) = storage::read(&proof)?;
            if id != m.snapshot || digest != m.sha256 || utc > at || m.utc > utc {
                continue;
            }
            if kind == Kind::State && (m.cut.is_none() || !resolved(root, owner, &db)?) {
                continue;
            }
            valid.push((utc, m.generation, path))
        }
        valid.sort();
        for (i, (when, generation, path)) in valid.iter().rev().enumerate() {
            if i >= 3 || at.saturating_sub(*when) > 30 * 86400 {
                let newer = valid.iter().any(|(t, g, _)| t > when && g >= generation)
                    || snapshots(root, &["technical", "daily", "hourly"])?
                        .iter()
                        .any(|f| {
                            verified(f, kind, owner).is_ok_and(|(m, _)| {
                                m.utc >= *when
                                    && m.utc <= at
                                    && m.generation >= *generation
                                    && m.schema == kind.version()
                            })
                        });
                if newer {
                    release(path, kind, owner)?;
                }
            }
        }
    }
    Ok(())
}
pub(crate) fn rotate_technical(root: &Path, owner: &str, current: &str) -> Result<()> {
    resume_release(root, owner)?;
    if incomplete(root)? || storage::inspect(&root.join("recovery.json"))? {
        return Ok(());
    }
    let mut copies = vec![];
    for path in snapshots(root, &["technical"])? {
        let Ok((m, _)) = verified(&path, Kind::State, owner) else {
            // A partial inventory is not proof of safe retirement.
            return Ok(());
        };
        copies.push((m.generation, m.utc, m.snapshot == current, path));
    }
    copies.sort();
    for (_, _, protected, path) in copies.iter().rev().skip(2) {
        if !protected {
            release(path, Kind::State, owner)?;
        }
    }
    Ok(())
}

// Inspection takes no deletion action. A held reader and the installed
// coverage image explain an excess copy. An idle, unlocked surplus does not.
pub(super) fn rotation_status(root: &Path) -> Result<(bool, bool)> {
    let mut waiting = false;
    let at = now()?;
    for (class, keep) in [("technical", 2), ("hourly", 6), ("daily", 7)] {
        let paths = snapshots(root, &[class])?;
        if paths.len() <= keep {
            continue;
        }
        waiting = true;
        let p: crate::profile::Installation = storage::read(&root.join("installation.json"))?;
        if p.incident.is_some() || storage::inspect(&root.join("recovery.json"))? {
            continue;
        }
        let current = p.journal.as_ref().and_then(|b| b.protected_snapshot());
        let mut copies = vec![];
        for path in paths {
            let Ok((m, _)) = verified(&path, Kind::State, &p.id) else {
                return Ok((true, true));
            };
            if class != "technical" && m.utc > at {
                continue;
            }
            let protected = class == "technical" && current == Some(&m.snapshot);
            let order = if class == "technical" {
                (m.generation as i128, m.utc as i128)
            } else {
                (m.utc as i128, m.generation as i128)
            };
            copies.push((order, protected, path));
        }
        copies.sort();
        for (_, protected, path) in copies.iter().rev().skip(keep) {
            if *protected {
                continue;
            }
            let lock = storage::Guard(fs::File::open(path)?);
            match lock.try_lock() {
                Ok(()) => return Ok((true, true)),
                Err(std::fs::TryLockError::WouldBlock) => (),
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok((waiting, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountId, Profile, SyncStateStore};
    #[test]
    fn rp03_maintenance_retries_reader_protected_points_without_a_write() {
        private_volume!();
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let state = Profile::initialize(root).unwrap().0;
        crate::segments::FAULT.set("rotate");
        let advance = |from: i32, to: i32| {
            for n in from..=to {
                state
                    .set_cursor(&AccountId::new("one"), &n.to_string())
                    .unwrap();
            }
        };
        advance(1, 8);
        let all = || snapshots(root, &["technical"]).unwrap();
        let oldest = all().pop().unwrap();
        let (_, reader) = verified(&oldest, Kind::State, &state.lease.owner).unwrap();
        advance(9, 24);
        crate::segments::FAULT.set("");
        assert_eq!(all().len(), 3);
        state.maintain().unwrap();
        assert!(oldest.exists());
        let before = crate::segments::status(root).unwrap().position;
        let mut usage = crate::protection::inspect(root, None).unwrap();
        usage.backups = (1 << 30) + 1;
        crate::protection::assess(root, &mut usage, false).unwrap();
        assert!(usage.retention_waiting && !usage.abnormal);
        drop(reader);
        crate::protection::assess(root, &mut usage, false).unwrap();
        assert!(usage.abnormal);
        state.maintain().unwrap();
        assert_eq!(crate::segments::status(root).unwrap().position, before);
        assert_eq!(all().len(), 2);
        assert!(!oldest.exists());
        assert!(
            !crate::protection::inspect(root, None)
                .unwrap()
                .retention_waiting
        );
        state.check_dispatch().unwrap();
        // Leave a verified extra pair as if rotation was interrupted.
        capture(
            &state.connection.lock().unwrap(),
            root,
            Kind::State,
            &state.lease.owner,
            "technical",
        )
        .unwrap();
        assert_eq!(all().len(), 3);
        drop(state);
        let reopened = Profile::open(root).unwrap().0;
        assert_eq!(all().len(), 2);
        assert_eq!(crate::segments::status(root).unwrap().position, before);
        reopened.check_dispatch().unwrap();
    }

    #[test]
    fn rp05_recovery_copy_respects_another_profiles_future_outcome() {
        private_volume!();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let one = Profile::initialize(a.path()).unwrap().0;
        let two = Profile::initialize(b.path()).unwrap().0;
        let target = b.path().join("candidate.sqlite3");
        let from = two.connection.lock().unwrap();
        let bytes = size_hint(&from).unwrap();
        let hold = storage::admit(a.path(), bytes, 1).unwrap();
        drop(hold);
        let lock = storage::protect(b.path(), bytes).unwrap();
        assert_eq!(lock.pending_for_test(a.path()), Some(bytes));
        drop(lock);
        storage::admit(a.path(), 0, 1).unwrap().published(0);
        copy(b.path(), &from, &target).unwrap();
        storage::standalone(&target).unwrap();
        one.check_dispatch().unwrap();
    }
    #[test]
    fn rp05_replay_reserves_growth_without_borrowing_another_profiles_outcome() {
        private_volume!();
        use crate::{recovery, segments::FAULT};
        let volume = tempfile::tempdir().unwrap();
        let a = tempfile::tempdir_in(volume.path()).unwrap();
        let b = tempfile::tempdir_in(volume.path()).unwrap();
        let root = b.path();
        let first = Profile::initialize(a.path()).unwrap().0;
        let second = Profile::initialize(root).unwrap().0;
        second.set_cursor(&AccountId::new("one"), "base").unwrap();
        second.create_backup().unwrap();
        let owner = second.lease.owner.clone();
        let image = snapshots(root, &["manual"]).unwrap().pop().unwrap();
        let (_, original) = verified(&image, Kind::State, &owner).unwrap();
        assert!(size_hint(&original).unwrap() < 2 << 20);
        drop(original);
        second
            .change(|tx| {
                tx.execute(
                    "INSERT INTO stream_names VALUES('one','root','file',?1)",
                    ["x".repeat(5 << 20)],
                )?;
                Ok(())
            })
            .unwrap();
        drop(second);
        fs::remove_file(root.join("state.sqlite3")).unwrap();
        FAULT.set("replay-capacity");
        drop(storage::admit(a.path(), 32 << 20, 1).unwrap());
        assert_eq!(storage::reservations(root).unwrap(), (0, 32 << 20));
        let attempt = recovery::isolate(root, &owner);
        let held = storage::protect(a.path(), 1).unwrap();
        assert_eq!(held.pending_for_test(a.path()), Some(32 << 20));
        held.published(0);
        FAULT.set("");
        let reason = attempt.unwrap_err();
        assert!(reason.to_string().starts_with("space."), "{reason}");
        let incident = recovery::Incident::status(root).unwrap().unwrap();
        assert_ne!(incident.phase, "comparison-required");
        assert!(incident.restored_commits.is_none());
        assert!(
            root.join("recovery")
                .join(&incident.incident)
                .join("candidate/state.sqlite3")
                .is_file()
        );
        assert!(storage::pressure(root).unwrap().0);
        assert!(verified(&image, Kind::State, &owner).is_ok());
        recovery::isolate(root, &owner).unwrap();
        let incident = recovery::Incident::status(root).unwrap().unwrap();
        assert_eq!(incident.phase, "comparison-required");
        assert_eq!(incident.restored_commits, Some(1));
        first.check_dispatch().unwrap();
    }

    #[test]
    fn rp05_falling_capacity_during_backup_preserves_another_profiles_claim() {
        private_volume!();
        use crate::segments::FAULT;
        for mode in ["falling-step", "falling-publication"] {
            let volume = tempfile::tempdir().unwrap();
            let a = tempfile::tempdir_in(volume.path()).unwrap();
            let b = tempfile::tempdir_in(volume.path()).unwrap();
            let root = b.path();
            let first = Profile::initialize(a.path()).unwrap().0;
            let second = Profile::initialize(root).unwrap().0;
            second.set_cursor(&AccountId::new("one"), "base").unwrap();
            second.create_backup().unwrap();
            let before = snapshots(root, &["manual"]).unwrap();
            assert_eq!(before.len(), 1);
            second
                .set_cursor(&AccountId::new("one"), &"x".repeat(2 << 20))
                .unwrap();
            let c = second.connection.lock().unwrap();
            assert!((1 << 20..4 << 20).contains(&size_hint(&c).unwrap()));
            FAULT.set(mode);
            drop(storage::admit(a.path(), 32 << 20, 1).unwrap());
            let attempt = capture(&c, root, Kind::State, &second.lease.owner, "manual");
            assert_eq!(FAULT.get(), "fallen");
            assert_eq!(storage::reservations(root).unwrap(), (0, 32 << 20));
            storage::admit(a.path(), 0, 1).unwrap().published(0);
            FAULT.set("");
            assert_eq!(attempt.unwrap_err().to_string(), "space.reserve");
            assert_eq!(snapshots(root, &["manual"]).unwrap(), before);
            assert!(verified(&before[0], Kind::State, &second.lease.owner).is_ok());
            assert!(storage::shortfall(root).unwrap() > 0);
            assert!(!second.critical_space());
            capture(&c, root, Kind::State, &second.lease.owner, "manual").unwrap();
            assert_eq!(snapshots(root, &["manual"]).unwrap().len(), 2);
            first.check_dispatch().unwrap();
        }
    }

    #[test]
    fn rp04_existing_manual_image_stays_selectable() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let s = Profile::initialize(root).unwrap().0;
        s.set_cursor(&AccountId::new("one"), "first").unwrap();
        s.create_backup().unwrap();
        let manual = snapshots(root, &["manual"]).unwrap().pop().unwrap();
        let original = fs::read(&manual).unwrap();
        let (image, c) = verified(&manual, Kind::State, &s.lease.owner).unwrap();
        drop(c);
        s.set_cursor(&AccountId::new("one"), "second").unwrap();
        due(
            &s.connection.lock().unwrap(),
            root,
            &s.lease.owner,
            now().unwrap() + 365 * 86400,
        )
        .unwrap();
        drop(s);
        let info = crate::recovery::health(root).unwrap();
        assert!(
            info.backups
                .iter()
                .any(|b| b.id == image.snapshot && b.class == "manual")
        );
        crate::recovery::choose(root, &image.snapshot).unwrap();
        let incident = crate::recovery::Incident::status(root).unwrap().unwrap();
        assert_eq!(incident.restored_commits, Some(1));
        assert_eq!(fs::read(manual).unwrap(), original);
    }
    #[test]
    fn rp05_backup_child_quota_holds_other_profiles_and_replay_until_a_fresh_probe() {
        private_volume!();
        use crate::segments::FAULT;
        for fault in [
            "quota-image",
            "quota-manifest",
            "quota-daily",
            "quota-daily-manifest",
        ] {
            let base = tempfile::tempdir().unwrap();
            let own = tempfile::tempdir_in(base.path()).unwrap();
            let peer = tempfile::tempdir_in(base.path()).unwrap();
            let root = own.path();
            let s = Profile::initialize(root).unwrap().0;
            let other = Profile::initialize(peer.path()).unwrap().0;
            let c = s.connection.lock().unwrap();
            let owner = &s.lease.owner;
            let peak = size_hint(&c).unwrap();
            let daily = fault.starts_with("quota-daily");
            let hourly = daily.then(|| capture(&c, root, Kind::State, owner, "hourly").unwrap());
            let prior = FAULT.replace(fault);
            let failure = if let Some(source) = hourly {
                daily_from_hourly(root, owner, &source)
            } else {
                capture(&c, root, Kind::State, owner, "technical").map(drop)
            };
            assert_eq!(
                failure
                    .unwrap_err()
                    .downcast_ref::<std::io::Error>()
                    .unwrap()
                    .kind(),
                std::io::ErrorKind::QuotaExceeded
            );
            drop(c);
            drop(s);
            drop(other);
            FAULT.set("quota-resolved");
            let child = root.join(if daily {
                "backups/daily"
            } else {
                "backups/technical"
            });
            storage::check_quota_hold(root, peer.path(), &child, peak);
            FAULT.set(prior);
        }
    }

    #[test]
    fn rp02_faults_before_publication_preserve_both_routes_and_capture_clock() {
        private_volume!();
        for failure in [
            "image-copy",
            "image-close",
            "image-digest",
            "image-manifest",
            "image-verify",
            "point-boundary",
        ] {
            let base = tempfile::tempdir().unwrap();
            let tmp = tempfile::tempdir_in(base.path()).unwrap();
            let peer = tempfile::tempdir_in(base.path()).unwrap();
            if failure == "point-boundary" {
                drop(Profile::initialize(peer.path()).unwrap());
            }
            let root = tmp.path();
            let s = Profile::initialize(root).unwrap().0;
            let marker = root.join("installation.json");
            for i in 0..3 {
                crate::segments::FAULT.set("rotate");
                s.set_cursor(&AccountId::new("one"), &i.to_string())
                    .unwrap();
                crate::segments::FAULT.set("");
                let c = s.connection.lock().unwrap();
                let mut status: serde_json::Value = storage::read(&marker).unwrap();
                status["journal"]["policy"]["captured"] = (now().unwrap() - 901).into();
                storage::json(&marker, &status, true).unwrap();
                let mut p: crate::profile::Installation = storage::read(&marker).unwrap();
                let earlier = snapshots(root, &["technical"]).unwrap();
                if i == 2 {
                    assert_eq!(earlier.len(), 2);
                    crate::segments::FAULT.set(failure);
                }
                let result =
                    crate::segments::points::checkpoint(&c, root, &mut p, now().unwrap(), false);
                crate::segments::FAULT.set("");
                if i < 2 {
                    result.unwrap();
                    continue;
                }
                assert!(result.is_err(), "{failure}");
                let after: serde_json::Value = storage::read(&marker).unwrap();
                assert_eq!(status["journal"], after["journal"], "{failure}");
                for path in earlier {
                    let (meta, _reader) = verified(&path, Kind::State, &s.lease.owner).unwrap();
                    assert!(meta.cut.is_some());
                }
                if failure == "point-boundary" {
                    storage::check_metadata_hold(root, peer.path(), false);
                }
                crate::segments::audit(root).unwrap();
            }
        }
    }
    #[test]
    fn rp02_failed_third_point_preserves_both_images_and_deadline() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let s = Profile::initialize(root).unwrap().0;
        let marker = root.join("installation.json");
        for i in 0..3 {
            s.set_cursor(&AccountId::new("one"), &i.to_string())
                .unwrap();
            let c = s.connection.lock().unwrap();
            let mut at: serde_json::Value = storage::read(&marker).unwrap();
            at["journal"]["policy"]["captured"] = (now().unwrap() - 901).into();
            storage::json(&marker, &at, true).unwrap();
            let mut p: crate::profile::Installation = storage::read(&marker).unwrap();
            let before = fs::read(&marker).unwrap();
            let point = root.join("backups/technical");
            if i == 2 {
                fs::rename(&point, root.join("held")).unwrap();
                std::os::unix::fs::symlink("missing", &point).unwrap();
            }
            let r = crate::segments::points::checkpoint(&c, root, &mut p, now().unwrap(), false);
            if i == 2 {
                assert!(r.is_err());
                fs::remove_file(&point).unwrap();
                fs::rename(root.join("held"), &point).unwrap();
                let after: crate::profile::Installation = storage::read(&marker).unwrap();
                let old: crate::profile::Installation = serde_json::from_slice(&before).unwrap();
                assert_eq!(after.journal, old.journal);
            } else {
                r.unwrap();
            }
        }
        let files = snapshots(root, &["technical"]).unwrap();
        assert_eq!(files.len(), 2);
        for f in files {
            verified(&f, Kind::State, &s.lease.owner).unwrap();
        }
    }

    #[test]
    fn rp03_coincident_copies_and_active_readers_rotate_independently() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        let owner = &state.lease.owner;
        let first = now().unwrap();
        let manual = capture(
            &state.connection.lock().unwrap(),
            root,
            Kind::State,
            owner,
            "manual",
        )
        .unwrap();
        let original = snapshots(root, &["hourly"]).unwrap().pop().unwrap();
        let (_, reader) = verified(&original, Kind::State, owner).unwrap();
        let count = |class| snapshots(root, &[class]).unwrap().len();
        for day in [1, 2, 3, 4, 5, 6, 7, 30, 90, 365] {
            state
                .set_cursor(&AccountId::new("one"), &day.to_string())
                .unwrap();
            let at = first + day * 86400;
            due(&state.connection.lock().unwrap(), root, owner, at).unwrap();
            let recent = |class| {
                snapshots(root, &[class])
                    .unwrap()
                    .iter()
                    .find_map(|path| {
                        let (meta, _) = verified(path, Kind::State, owner).unwrap();
                        (meta.utc == at).then_some(meta)
                    })
                    .unwrap()
            };
            let a = recent("hourly");
            let b = recent("daily");
            assert_eq!(a.sha256, b.sha256);
            assert_ne!(a.snapshot, b.snapshot);
            assert!(original.exists() && manual.exists());
        }
        assert_eq!((count("hourly"), count("daily")), (7, 7));
        // Coincident captures can have identical content with independent
        // physical objects. Count each inode once across all schedules.
        let verify_size = || {
            use std::os::unix::fs::MetadataExt;
            let mut stored = std::collections::BTreeMap::new();
            for entry in fs::read_dir(root.join("backups")).unwrap() {
                for file in fs::read_dir(entry.unwrap().path()).unwrap() {
                    let meta = file.unwrap().metadata().unwrap();
                    stored.insert((meta.dev(), meta.ino()), meta.len());
                }
            }
            assert_eq!(
                crate::protection::inspect(root, None).unwrap().backups,
                stored.values().sum::<u64>()
            );
        };
        verify_size();
        let waiting = crate::protection::inspect(root, None)
            .unwrap()
            .retention_waiting;
        drop(reader);
        due(
            &state.connection.lock().unwrap(),
            root,
            owner,
            first + 365 * 86400,
        )
        .unwrap();
        assert_eq!((count("hourly"), count("daily")), (6, 7));
        assert!(
            waiting
                && !crate::protection::inspect(root, None)
                    .unwrap()
                    .retention_waiting
        );
        state.set_cursor(&AccountId::new("one"), "next").unwrap();
        due(
            &state.connection.lock().unwrap(),
            root,
            owner,
            first + 366 * 86400,
        )
        .unwrap();
        assert_eq!((count("hourly"), count("daily")), (6, 7));
        verify_size();
        assert!(!original.exists());
        verified(&manual, Kind::State, owner).unwrap();
    }

    #[test]
    fn rp05_trial_migration_can_reprobe_after_a_failed_copy() {
        private_volume!();
        use crate::segments::FAULT;
        let base = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir_in(base.path()).unwrap();
        let peer = tempfile::tempdir_in(base.path()).unwrap();
        drop(Profile::initialize(peer.path()).unwrap());
        let root = tmp.path();
        storage::directory(root, true).unwrap();
        let path = root.join(Kind::State.file());
        let db = storage::connect(&path, true, false).unwrap();
        db.execute_batch(crate::SCHEMA).unwrap();
        db.execute_batch("INSERT INTO cursors VALUES('a','kept')")
            .unwrap();
        let peak = size_hint(&db).unwrap();
        drop(db);
        let original = storage::digest(&path).unwrap();
        let old = FAULT.replace("quota-trial");
        assert!(Profile::open(root).is_err());
        assert_eq!(storage::digest(&path).unwrap(), original);
        assert_eq!(snapshots(root, &["pre-migration"]).unwrap().len(), 1);
        FAULT.set("quota-resolved");
        storage::check_quota_hold(root, peer.path(), &root.join("migration"), peak);
        let state = Profile::open(root).unwrap().0;
        assert_eq!(
            state.cursor(&AccountId::new("a")).unwrap().as_deref(),
            Some("kept")
        );
        assert_eq!(fs::read_dir(root.join("migration")).unwrap().count(), 0);
        FAULT.set(old);
    }
    #[test]
    fn rp05_trial_retention_copy_can_reprobe_after_restart() {
        private_volume!();
        retention_failure("quota-trial");
    }
    #[test]
    fn rp05_trial_retention_replay_can_reprobe_after_restart() {
        private_volume!();
        retention_failure("quota-replay");
    }
    fn retention_failure(fault: &'static str) {
        use crate::segments::FAULT;
        use revolution_drive_application::ports::{Intent, Journal};
        let base = tempfile::tempdir().unwrap();
        let peer = tempfile::tempdir_in(base.path()).unwrap();
        let tmp = tempfile::tempdir_in(base.path()).unwrap();
        drop(Profile::initialize(peer.path()).unwrap());
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        let owner = &state.lease.owner;
        let account = AccountId::new("one");
        let mut intent = Intent::provider(
            &account,
            "stream-create",
            None,
            Some(&crate::DriveItemId::new("parent")),
            "one",
        );
        intent.revision = "3:1".into();
        intent.stage = Some("stage".into());
        intent.digest = Some("digest".into());
        let id = crate::DriveItemId::new("planned");
        let bound = state.bind(&state.enqueue(intent).unwrap(), &id).unwrap();
        state.dispatch(&bound).unwrap();
        let file = capture(
            &state.connection.lock().unwrap(),
            root,
            Kind::State,
            owner,
            "pre-migration",
        )
        .unwrap();
        migration_complete(&file, owner).unwrap();
        let when = now().unwrap() + 31 * 86400;
        due(&state.connection.lock().unwrap(), root, owner, when).unwrap();
        assert!(file.exists());
        state.confirm(&bound, &id, &[]).unwrap();

        capture(
            &state.connection.lock().unwrap(),
            root,
            Kind::State,
            owner,
            "hourly",
        )
        .unwrap();
        let source = file.with_extension("sqlite3");
        let original = storage::digest(&source).unwrap();
        let (_, prior) = verified(&file, Kind::State, owner).unwrap();
        let old = FAULT.replace(fault);
        assert!(resolved(root, owner, &prior).is_err());
        drop(prior);
        drop(state);
        assert_eq!(storage::digest(&source).unwrap(), original);
        FAULT.set("quota-active");
        assert!(storage::protect(peer.path(), 1).is_err());
        assert!(storage::protect(root, 1).is_err());
        FAULT.set("quota-resolved");
        drop(storage::protect(peer.path(), 1).unwrap());
        let state = Profile::open(root).unwrap().0;
        let owner = &state.lease.owner;
        let (_, prior) = verified(&file, Kind::State, owner).unwrap();
        assert!(resolved(root, owner, &prior).unwrap());
        assert_eq!(storage::digest(&source).unwrap(), original);
        assert_eq!(fs::read_dir(root.join("retention")).unwrap().count(), 0);
        FAULT.set(old);
    }
    #[test]
    fn rp03_restarts_committed_retirement_and_expires_replayed_claims() {
        private_volume!();
        use revolution_drive_application::ports::{Intent, Journal};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        let owner = &state.lease.owner;
        let account = AccountId::new("one");
        let mut intent = Intent::provider(
            &account,
            "stream-create",
            None,
            Some(&crate::DriveItemId::new("parent")),
            "one",
        );
        intent.revision = "3:1".into();
        intent.stage = Some("stage".into());
        intent.digest = Some("digest".into());
        let id = crate::DriveItemId::new("planned");
        let bound = state.bind(&state.enqueue(intent).unwrap(), &id).unwrap();
        state.dispatch(&bound).unwrap();
        let file = capture(
            &state.connection.lock().unwrap(),
            root,
            Kind::State,
            owner,
            "pre-migration",
        )
        .unwrap();
        migration_complete(&file, owner).unwrap();
        let when = now().unwrap() + 31 * 86400;
        due(&state.connection.lock().unwrap(), root, owner, when).unwrap();
        assert!(file.exists());
        state.confirm(&bound, &id, &[]).unwrap();
        due(&state.connection.lock().unwrap(), root, owner, when + 86400).unwrap();
        assert!(!file.exists());
        let path = capture(
            &state.connection.lock().unwrap(),
            root,
            Kind::State,
            owner,
            "hourly",
        )
        .unwrap();
        let db = path.with_extension("sqlite3");
        let r = Retirement {
            class: "hourly".into(),
            image: storage::read(&path).unwrap(),
            identity: storage::identity(&db).unwrap(),
            proof: None,
        };
        let record = root.join("retirement.json");
        storage::json(&record, &r, false).unwrap();
        resume_release(root, owner).unwrap();
        assert!(path.exists() && db.exists() && !record.exists());
        storage::json(&record, &r, false).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(incomplete(root).unwrap());
        resume_release(root, owner).unwrap();
        assert!(!incomplete(root).unwrap() && !db.exists() && !record.exists());
        state.check_dispatch().unwrap();
    }
    #[test]
    fn rp03_clock_rollback_keeps_future_images_and_resumes_both_schedules() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        let owner = &state.lease.owner;
        let base = now().unwrap();
        let tick = |at| due(&state.connection.lock().unwrap(), root, owner, at).unwrap();
        for day in [40, 1, 2, 3, 4, 5, 6, 7, 8, 9] {
            if day == 1 {
                // Same rollback, first without and then with a state change.
                tick(base + 86400);
                for class in ["hourly", "daily"] {
                    assert_eq!(snapshots(root, &[class]).unwrap().len(), 2);
                }
            }
            state
                .set_cursor(&AccountId::new("one"), &day.to_string())
                .unwrap();
            let at = base + day * 86400;
            tick(at);
            tick(at);
            for (class, keep) in [("hourly", 6), ("daily", 7)] {
                let times = snapshots(root, &[class])
                    .unwrap()
                    .into_iter()
                    .map(|path| verified(&path, Kind::State, owner).unwrap().0.utc)
                    .collect::<Vec<_>>();
                assert_eq!(times.iter().filter(|&&t| t == at).count(), 1);
                assert!(times.contains(&(base + 40 * 86400)));
                if day == 9 {
                    assert_eq!(times.len(), keep + 1);
                }
            }
        }
        tick(base + 40 * 86400);
        for (class, keep) in [("hourly", 6), ("daily", 7)] {
            assert_eq!(snapshots(root, &[class]).unwrap().len(), keep);
        }
    }

    #[test]
    fn rp03_unchanged_daily_schedule_after_rollback_survives_restart() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let state = Profile::initialize(root).unwrap().0;
        state
            .set_cursor(&AccountId::new("one"), "before rollback")
            .unwrap();
        let owner = state.lease.owner.clone();
        let base = now().unwrap();
        let tick = |s: &crate::SqliteSyncState, day: u64| {
            due(
                &s.connection.lock().unwrap(),
                root,
                &owner,
                base + day * 86400,
            )
            .unwrap()
        };
        tick(&state, 40);
        tick(&state, 1);
        tick(&state, 1);
        let count = |class| snapshots(root, &[class]).unwrap().len();
        assert_eq!((count("hourly"), count("daily")), (2, 2));
        drop(state);
        let state = Profile::open(root).unwrap().0;
        for day in [2, 3, 4, 5, 6, 7, 8, 9] {
            tick(&state, day);
            tick(&state, day);
            let daily = snapshots(root, &["daily"])
                .unwrap()
                .into_iter()
                .map(|p| verified(&p, Kind::State, &owner).unwrap().0.utc)
                .collect::<Vec<_>>();
            assert_eq!(
                daily
                    .iter()
                    .filter(|&&utc| utc == base + day * 86400)
                    .count(),
                1
            );
            assert!(daily.contains(&(base + 40 * 86400)));
            assert_eq!(daily.len(), 1 + (day as usize).min(7));
            assert_eq!(count("hourly"), 2);
        }
    }

    #[test]
    fn rp03_missing_manual_partner_blocks_migration_retirement() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let s = Profile::initialize(root).unwrap().0;
        let owner = &s.lease.owner;
        let c = s.connection.lock().unwrap();
        let file = capture(&c, root, Kind::State, owner, "pre-migration").unwrap();
        migration_complete(&file, owner).unwrap();
        let manual = capture(&c, root, Kind::State, owner, "manual").unwrap();
        let at = now().unwrap() + 31 * 86400;
        let image = manual.with_extension("sqlite3");
        let held = root.join("held.sqlite3");
        fs::rename(&image, &held).unwrap();
        assert!(incomplete(root).unwrap());
        due(&c, root, owner, at).unwrap();
        assert!(file.exists() && file.with_extension("success").exists());
        verified(&file, Kind::State, owner).unwrap();
        fs::rename(held, &image).unwrap();
        assert!(!incomplete(root).unwrap());
        due(&c, root, owner, at).unwrap();
        assert!(
            !file.exists()
                && !file.with_extension("success").exists()
                && !file.with_extension("sqlite3").exists()
        );
        verified(&manual, Kind::State, owner).unwrap();
    }

    #[test]
    fn rp03_age_starts_only_after_a_successful_upgrade() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let s = Profile::initialize(root).unwrap().0;
        let owner = &s.lease.owner;
        let c = s.connection.lock().unwrap();
        let first = now().unwrap();
        let unfinished = capture(&c, root, Kind::State, owner, "pre-migration").unwrap();
        let manual = capture(&c, root, Kind::State, owner, "manual").unwrap();
        for n in 1..=4 {
            let time = first + n;
            let file = capture_at(&c, root, Kind::State, owner, "pre-migration", time).unwrap();
            let m: Snapshot = storage::read(&file).unwrap();
            storage::json(
                &file.with_extension("success"),
                &(m.snapshot, m.sha256, time),
                false,
            )
            .unwrap();
        }
        let count = || snapshots(root, &["pre-migration"]).unwrap().len();
        for day in [1, 7, 30, 90, 365] {
            due(&c, root, owner, first + day * 86400).unwrap();
            assert_eq!(count(), if day <= 30 { 4 } else { 1 });
            verified(&manual, Kind::State, owner).unwrap();
            verified(&unfinished, Kind::State, owner).unwrap();
        }
        assert_eq!(snapshots(root, &["hourly"]).unwrap().len(), 1);
        assert!(snapshots(root, &["daily"]).unwrap().len() <= 7);
    }
}
