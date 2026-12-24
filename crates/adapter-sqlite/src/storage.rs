//! Validate the filesystem before creating any directory or opening SQLite.
use super::profile::Result;
use rusqlite::{Connection, OpenFlags};
use rustix::fs::{Mode, OFlags, mkdirat, openat};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path};

pub(crate) const RESERVE: u64 = 2 << 30;

pub(crate) fn capacity(available: u64, pending: u64, additional: u64) -> Result<()> {
    let required = additional.checked_add(RESERVE).ok_or("space.overflow")?;
    if available.saturating_sub(pending) < required {
        return Err("space.reserve".into());
    }
    Ok(())
}

pub(crate) fn reserve(root: &Path, bytes: u64) -> Result<()> {
    let stat = rustix::fs::statvfs(root)?;
    let free = stat
        .f_bavail
        .checked_mul(stat.f_frsize)
        .ok_or("space.overflow")?;
    capacity(free, 0, bytes)
}

fn local(fs_type: u32) -> bool {
    // ext, XFS, Btrfs, ZFS, F2FS and local tmpfs (also used by disposable profiles).
    matches!(
        fs_type,
        0xef53 | 0x58465342 | 0x9123683e | 0x2fc12fc1 | 0xf2f52010 | 0x01021994
    )
}
fn mount(file: &File) -> Result<u64> {
    use rustix::fs::{AtFlags, StatxFlags, statx};
    let identity = statx(file, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)?;
    if identity.stx_mask & StatxFlags::MNT_ID.bits() == 0 || identity.stx_mnt_id == 0 {
        return Err("storage.mount".into());
    }
    Ok(identity.stx_mnt_id)
}

fn location(file: &File) -> Result<(u64, u64)> {
    Ok((file.metadata()?.dev(), mount(file)?))
}

fn same_mount(root: (u64, u64), entry: (u64, u64)) -> Result<()> {
    if root != entry {
        return Err("storage.submount".into());
    }
    Ok(())
}

fn backing(file: &File) -> Result<()> {
    if !local(rustix::fs::fstatfs(file)?.f_type as u32) {
        return Err("storage.unverified".into());
    }
    Ok(())
}
pub(crate) fn directory(path: &Path, create: bool) -> Result<File> {
    let parent = walk(path, create)?;
    let meta = parent.metadata()?;
    if meta.uid() != rustix::process::geteuid().as_raw()
        || meta.mode() & 0o022 != 0
        || path.parent().is_none()
    {
        return Err("storage.private".into());
    }
    // A legacy application directory may have inherited the old umask.
    if meta.mode() & 0o077 != 0 {
        if !create {
            return Err("storage.private".into());
        }
        parent.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    Ok(parent)
}

pub(crate) fn inspect(path: &Path) -> Result<bool> {
    let dir = directory(path.parent().ok_or("storage.parent")?, false)?;
    let m = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if !m.is_file()
        || m.nlink() != 1
        || m.dev() != dir.metadata()?.dev()
        || m.uid() != rustix::process::geteuid().as_raw()
        || m.mode() & 0o022 != 0
    {
        return Err("storage.identity".into());
    }
    let entry = File::from(openat(
        &dir,
        path.file_name().ok_or("storage.name")?,
        OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?);
    same_mount(location(&dir)?, location(&entry)?)?;
    let actual = entry.metadata()?;
    if !actual.is_file() || actual.ino() != m.ino() {
        return Err("storage.replaced".into());
    }
    Ok(true)
}

pub(crate) fn fresh(path: &Path) -> Result<File> {
    if inspect(path)? {
        return Err("storage.occupied".into());
    }
    Ok(OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?)
}

fn metadata_limit(path: &Path) -> u64 {
    match path.file_name().and_then(|v| v.to_str()) {
        Some("choices.json" | "pending-choices.json") => 32 << 20,
        _ => 1 << 20,
    }
}
pub(crate) fn json(path: &Path, value: &impl Serialize, replace: bool) -> Result<()> {
    let parent = path.parent().ok_or("storage.parent")?;
    let dir = directory(parent, false)?;
    if inspect(path)? && !replace {
        return Err("storage.occupied".into());
    }
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() as u64 > metadata_limit(path) {
        return Err("storage.metadata".into());
    }
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    if replace {
        temp.persist(path)?;
    } else {
        temp.persist_noclobber(path)?;
    }
    dir.sync_all()?;
    Ok(())
}
pub(crate) fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let limit = metadata_limit(path);
    if !inspect(path)? || path.metadata()?.len() > limit {
        return Err("storage.metadata".into());
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err("storage.metadata".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

pub(crate) fn digest(path: &Path) -> Result<String> {
    if !inspect(path)? {
        return Err("storage.missing".into());
    }
    let mut f = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = [0; 65536];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub(crate) const SUFFIXES: [&str; 4] = ["", "-wal", "-shm", "-journal"];

pub(crate) fn connect(path: &Path, create: bool, readonly: bool) -> Result<Connection> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("storage.name")?;
    for suffix in SUFFIXES {
        let exists = inspect(&path.with_file_name(format!("{name}{suffix}")))?;
        if (create && exists) || (!create && suffix.is_empty() && !exists) {
            return Err("storage.generation".into());
        }
    }
    if create {
        fresh(path)?.sync_all()?;
    }
    let access = if readonly {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let conn = Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    conn.busy_timeout(std::time::Duration::from_millis(750))?;
    conn.execute_batch(
        "PRAGMA temp_store=MEMORY; PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;",
    )?;
    if conn.query_row("PRAGMA temp_store", [], |row| row.get::<_, i64>(0))? != 2 {
        return Err("storage.temp".into());
    }
    Ok(conn)
}

fn walk(path: &Path, create: bool) -> Result<File> {
    let mut parent = File::open("/")?;
    let mut profile_mount = None;
    for part in path.strip_prefix("/")?.components() {
        let Component::Normal(name) = part else {
            return Err("storage.path".into());
        };
        // Once inside an installation, even a local child mount cannot
        // become a separate backing store for backups or SQLite sidecars.
        if profile_mount.is_none() {
            match openat(
                &parent,
                "installation.json",
                OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
            ) {
                Ok(_) => profile_mount = Some(location(&parent)?),
                Err(rustix::io::Errno::NOENT) => {}
                Err(error) => return Err(error.into()),
            }
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = match openat(&parent, name, flags, Mode::empty()) {
            Err(rustix::io::Errno::NOENT) if create => {
                backing(&parent)?;
                mkdirat(&parent, name, Mode::RWXU)?;
                parent.sync_all()?;
                openat(&parent, name, flags, Mode::empty())?
            }
            result => result?,
        };
        parent = File::from(fd);
        if let Some(original) = profile_mount {
            same_mount(original, location(&parent)?)?;
        }
    }
    backing(&parent)?;

    Ok(parent)
}

pub(crate) fn durable(path: &Path) -> Result<()> {
    // Inspect existing ancestors before creating anything. Volatile storage is
    // suitable for isolated fixtures only, never for a client installation.
    let mut existing = path;
    while !existing.try_exists()? {
        existing = existing.parent().ok_or("storage.parent")?;
    }
    if rustix::fs::fstatfs(walk(existing, false)?)?.f_type as u32 == 0x01021994 {
        return Err("storage.volatile".into());
    }
    Ok(())
}

pub(crate) fn identity(path: &Path) -> Result<(u64, u64)> {
    if !inspect(path)? {
        return Err("storage.missing".into());
    }
    let meta = path.metadata()?;
    if meta.len() < 100 {
        return Err("storage.truncated".into());
    }
    Ok((meta.dev(), meta.ino()))
}

pub(crate) fn standalone(path: &Path) -> Result<()> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("storage.name")?;
    for suffix in &SUFFIXES[1..] {
        if inspect(&path.with_file_name(format!("{name}{suffix}")))? {
            return Err("storage.sidecar".into());
        }
    }
    Ok(())
}

/// A just-spawned process can retain a duplicate until exec closes it.
/// End the advisory lock at the owner's scope, independently of such
/// duplicates. Every guard owns a separately opened file description.
#[derive(Debug)]
pub(crate) struct Guard(pub(crate) File);
impl std::ops::Deref for Guard {
    type Target = File;
    fn deref(&self) -> &File {
        &self.0
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        // Closing the descriptor remains the fallback on failure or crash.
        let _ = self.0.unlock();
    }
}

pub(crate) fn lease(path: &Path, create: bool) -> Result<Guard> {
    directory(path, create).map(Guard)
}

pub(crate) fn lock(path: &Path) -> Result<Guard> {
    inspect(path)?;
    let handle = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(OFlags::NOFOLLOW.bits() as i32)
        .open(path)?;
    let a = handle.metadata()?;
    let b = fs::symlink_metadata(path)?;
    if !inspect(path)? || (a.dev(), a.ino()) != (b.dev(), b.ino()) {
        return Err("storage.lock".into());
    }
    Ok(Guard(handle))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_unknown_mounts_links_and_overflow() {
        assert!(same_mount((7, 11), (7, 12)).is_err());
        assert!(same_mount((7, 11), (8, 11)).is_err());
        assert!(same_mount((7, 11), (7, 11)).is_ok());
        for magic in [0, 0xff534d42, 0x6969, 0x794c7630, 0x65735546] {
            assert!(!local(magic));
        }
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(other.path(), root.path().join("link")).unwrap();
        assert!(directory(&root.path().join("link/db"), true).is_err());
        assert!(!other.path().join("db").exists());
        directory(root.path(), true).unwrap();
        std::os::unix::fs::symlink(other.path(), root.path().join("state.sqlite3-wal")).unwrap();
        assert!(connect(&root.path().join("state.sqlite3"), true, false).is_err());
        assert!(!root.path().join("state.sqlite3").exists());
        assert!(capacity(9 << 30, 0, 8 << 30).is_err());
        assert!(capacity(10 << 30, 0, 8 << 30).is_ok());
        assert!(capacity(10 << 30, 1, 8 << 30).is_err());
        assert!(capacity(u64::MAX, 0, u64::MAX).is_err());
    }
}
