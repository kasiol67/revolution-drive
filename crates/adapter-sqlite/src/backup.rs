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

pub(crate) fn copy(from: &Connection, path: &Path) -> Result<()> {
    let size: i64 = from.query_row(
        "SELECT page_size*page_count FROM pragma_page_size,pragma_page_count",
        [],
        |r| r.get(0),
    )?;
    let parent = path.parent().ok_or("backup.path")?;
    storage::reserve(
        parent,
        u64::try_from(size)?
            .checked_add(1 << 20)
            .ok_or("space.overflow")?,
    )?;
    let mut dst = storage::connect(path, true, false)?;
    {
        let handle = Backup::new(from, &mut dst)?;
        let mut retries = 0;
        let started = std::time::Instant::now();
        loop {
            if started.elapsed() > Duration::from_secs(300) {
                return Err("backup.timeout".into());
            }
            storage::reserve(parent, 1 << 20)?;
            match handle.step(128)? {
                StepResult::Done => break,
                StepResult::More => std::thread::yield_now(),
                StepResult::Busy | StepResult::Locked if retries < 8 => {
                    retries += 1;
                    std::thread::sleep(Duration::from_millis(25));
                }
                _ => return Err("backup.incomplete".into()),
            }
        }
    }
    dst.pragma_update(None, "journal_mode", "DELETE")?;
    dst.close().map_err(|(_, e)| e)?;
    fs::File::open(path)?.sync_all()?;
    storage::reserve(parent, 0)?;
    Ok(())
}

pub(crate) fn verified(path: &Path, kind: Kind, owner: &str) -> Result<(Snapshot, Connection)> {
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
        || super::segments::snapshot(&c, kind)? != meta.cut
    {
        return Err("backup.invalid".into());
    }
    Ok((meta, c))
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

fn capture_at(
    c: &Connection,
    root: &Path,
    kind: Kind,
    owner: &str,
    class: &str,
    utc: u64,
) -> Result<PathBuf> {
    let dir = root.join("backups").join(class);
    storage::directory(&dir, true)?;
    let snapshot = id()?;
    let file = dir.join(format!("{snapshot}.sqlite3"));
    copy(c, &file)?;
    let check = storage::connect(&file, false, true)?;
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
    storage::json(&manifest, &meta, false)?;
    verified(&manifest, kind, owner)?;
    #[cfg(test)]
    if class == "manual" {
        crate::checks::boundary("manifest");
    }
    if class == "pre-migration" {
        let mut valid = Vec::new();
        for path in snapshots(root, &[class])? {
            if path != manifest
                && let Ok((m, _)) = verified(&path, kind, owner)
            {
                valid.push((m.utc, m.generation, path));
            }
        }
        valid.sort();
        for (_, _, path) in valid.iter().rev().skip(2) {
            verified(path, kind, owner)?;
            fs::remove_file(path)?;
            fs::remove_file(path.with_extension("sqlite3"))?;
        }
        storage::directory(&dir, false)?.sync_all()?;
    }
    Ok(manifest)
}

pub(crate) fn due(c: &Connection, root: &Path, owner: &str, at: u64) -> Result<()> {
    let generation = schema::generation(c)?;
    for (class, period, keep) in [("hourly", 3600, 6), ("daily", 86400, 7)] {
        let mut copies = vec![];
        for path in snapshots(root, &[class])? {
            if let Ok((m, _)) = verified(&path, Kind::State, owner) {
                copies.push((m.utc, m.generation, path))
            }
        }
        copies.sort();
        if let Some((utc, prior, _)) = copies.last()
            && (at / period <= utc / period || (class == "hourly" && generation == *prior))
        {
            continue;
        }
        capture_at(c, root, Kind::State, owner, class, at)?;
        for (_, _, path) in copies.iter().rev().skip(keep - 1) {
            // Forget only a revalidated generation, after the new commit point.
            verified(path, Kind::State, owner)?;
            fs::remove_file(path)?;
            fs::remove_file(path.with_extension("sqlite3"))?;
        }
        storage::directory(&root.join("backups").join(class), false)?.sync_all()?;
    }
    Ok(())
}

pub(crate) fn migrate(c: &mut Connection, root: &Path, kind: Kind, owner: &str) -> Result<()> {
    let saved = capture(c, root, kind, owner, "pre-migration")?;
    let (_, source) = verified(&saved, kind, owner)?;
    let trial = root.join("migration");
    storage::directory(&trial, true)?;
    let tmp = tempfile::Builder::new()
        .prefix("trial-")
        .tempdir_in(trial)?;
    storage::directory(tmp.path(), true)?;
    let path = tmp.path().join(kind.file());
    copy(&source, &path)?;
    let mut test = storage::connect(&path, false, false)?;
    schema::upgrade(&mut test, kind, owner, false)?;
    test.close().map_err(|(_, e)| e)?;
    schema::validate(&storage::connect(&path, false, true)?, kind, owner)?;
    schema::upgrade(c, kind, owner, false)
}
