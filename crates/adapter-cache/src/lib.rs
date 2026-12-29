//! Account-scoped Stream blocks. Only completed blocks in this layout are
//! counted or evicted. Older unscoped blocks are left in their original root.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use revolution_drive_application::ports::{BlockCache, BlockKey, PortError};
use revolution_drive_domain::{AccountId, DriveItemId};
use rustix::fs::{Mode, OFlags, mkdirat, openat};

type Pin = (AccountId, DriveItemId, String);

pub struct DiskBlockCache {
    journal: Option<std::sync::Arc<dyn revolution_drive_application::ports::Journal>>,
    root: File,
    limit: AtomicU64,
    used: AtomicU64,
    // None protects all existing blocks while a restarted or offline host
    // cannot reconstruct the full set of pinned versions.
    pinned: Mutex<Option<HashSet<PathBuf>>>,
    pinned_bytes: AtomicU64,
}

fn component(value: &str) -> String {
    use std::fmt::Write;
    let mut name = String::from("x");
    for byte in value.bytes() {
        write!(name, "{byte:02x}").expect("writing to a string");
    }
    name
}

fn version_dir(account: &AccountId, file: &DriveItemId, version: &str) -> PathBuf {
    PathBuf::from(component(account.as_str()))
        .join(component(file.as_str()))
        .join(component(version))
}

fn versions(files: &[Pin]) -> HashSet<PathBuf> {
    files.iter().map(|(a, f, v)| version_dir(a, f, v)).collect()
}

fn directory(mut dir: File, path: &Path, create: bool) -> io::Result<File> {
    for part in path.components() {
        let Component::Normal(name) = part else {
            return Err(ErrorKind::InvalidInput.into());
        };
        let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::PATH | OFlags::CLOEXEC;
        let mut next = openat(&dir, name, flags, Mode::empty());
        if create && matches!(next, Err(rustix::io::Errno::NOENT)) {
            match mkdirat(&dir, name, Mode::RWXU) {
                Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                Err(e) => return Err(e.into()),
            }
            next = openat(&dir, name, flags, Mode::empty());
        }
        dir = next?.into();
    }
    Ok(dir)
}

fn pinned_path(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn open_block(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(file)
}

impl DiskBlockCache {
    pub fn open(root: impl Into<PathBuf>, limit: u64) -> Result<Self, PortError> {
        let root = root.into();
        let relative = root.strip_prefix("/").map_err(PortError::new)?;
        let root = directory(File::open("/").map_err(PortError::new)?, relative, true)
            .map_err(PortError::new)?;
        let cache = Self {
            journal: None,
            root,
            limit: AtomicU64::new(limit),
            used: AtomicU64::new(0),
            pinned: Mutex::new(None),
            pinned_bytes: AtomicU64::new(0),
        };
        // An empty directory says nothing about pins another process may
        // populate later. Only a complete pin discovery authorizes eviction.
        cache.usage();
        Ok(cache)
    }

    pub fn with_journal(
        mut self,
        journal: std::sync::Arc<dyn revolution_drive_application::ports::Journal>,
    ) -> Self {
        self.journal = Some(journal);
        self
    }

    fn admission(&self) -> io::Result<Option<Box<dyn Send + Sync>>> {
        self.journal
            .as_ref()
            .map(|j| j.begin_effect())
            .transpose()
            .map_err(|_| io::Error::other("cache.paused"))
    }

    pub fn limit(&self) -> u64 {
        self.limit.load(Ordering::Relaxed)
    }

    pub fn set_limit(&self, limit: u64) {
        self.limit.store(limit, Ordering::Relaxed);
        self.evict();
    }

    pub fn used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }

    /// The caller holds the settings lock for this one complete snapshot.
    /// No later put or limit change may reuse stale pin information.
    pub fn trim_with_pins(&self, files: &[Pin]) {
        self.pin(files);
        self.protect_until_refresh();
    }

    pub fn protect_until_refresh(&self) {
        if let Ok(mut pinned) = self.pinned.lock() {
            *pinned = None;
        }
    }

    fn path(&self, key: &BlockKey) -> PathBuf {
        version_dir(&key.account, &key.file, &key.version).join(key.index.to_string())
    }

    fn parent(&self, path: &Path, create: bool) -> io::Result<(File, PathBuf)> {
        let dir = directory(
            self.root.try_clone()?,
            path.parent().ok_or(ErrorKind::InvalidInput)?,
            create,
        )?;
        let leaf = pinned_path(&dir).join(path.file_name().ok_or(ErrorKind::InvalidInput)?);
        Ok((dir, leaf))
    }

    fn block(&self, key: &BlockKey) -> io::Result<File> {
        let (_dir, path) = self.parent(&self.path(key), false)?;
        open_block(&path)
    }

    fn blocks(&self) -> Vec<(SystemTime, u64, PathBuf)> {
        let mut found = Vec::new();
        let mut pending = vec![PathBuf::new()];
        while let Some(path) = pending.pop() {
            let Ok(dir) = self
                .root
                .try_clone()
                .and_then(|root| directory(root, &path, false))
            else {
                continue;
            };
            let Ok(entries) = fs::read_dir(pinned_path(&dir)) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(meta) = entry.metadata() else { continue };
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if path.components().count() < 3 {
                    if meta.is_dir()
                        && name.strip_prefix('x').is_some_and(|s| {
                            s.len().is_multiple_of(2)
                                && s.bytes()
                                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                        })
                    {
                        pending.push(path.join(name));
                    }
                } else if meta.is_file()
                    && meta.nlink() == 1
                    && name.parse::<u64>().is_ok_and(|n| n.to_string() == name)
                {
                    found.push((
                        meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                        meta.len(),
                        path.join(name),
                    ));
                }
            }
        }
        found
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        let (_dir, leaf) = self.parent(path, false)?;
        let _block = open_block(&leaf)?;
        let _admission = self.admission()?;
        fs::remove_file(leaf)
    }

    fn evictable(&self) -> u64 {
        self.used()
            .saturating_sub(self.pinned_bytes.load(Ordering::Relaxed))
    }

    fn evict(&self) {
        let Ok(guard) = self.pinned.lock() else {
            return;
        };
        let Some(pinned) = guard.as_ref() else { return };
        let is_pinned = |path: &Path| path.parent().is_some_and(|dir| pinned.contains(dir));
        let mut all = self.blocks();
        self.used
            .store(all.iter().map(|(_, size, _)| size).sum(), Ordering::Relaxed);
        self.pinned_bytes.store(
            all.iter()
                .filter(|(_, _, p)| is_pinned(p))
                .map(|(_, size, _)| size)
                .sum(),
            Ordering::Relaxed,
        );
        if self.evictable() <= self.limit() {
            return;
        }
        let target = self.limit() / 10 * 9;
        all.retain(|(_, _, path)| !is_pinned(path));
        all.sort();
        for (_, size, path) in all {
            if self.evictable() <= target {
                break;
            }
            if self.remove(&path).is_ok() {
                self.adjust(size, 0);
            }
        }
    }

    fn adjust(&self, removed: u64, added: u64) {
        let _ = self
            .used
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |size| {
                Some(size.saturating_sub(removed).saturating_add(added))
            });
    }

    fn store(&self, key: &BlockKey, data: &[u8]) -> io::Result<u64> {
        let staging = self.admission()?;
        let (dir, path) = self.parent(&self.path(key), true)?;
        let previous = match open_block(&path) {
            Ok(file) => file.metadata()?.len(),
            Err(e) if e.kind() == ErrorKind::NotFound => 0,
            Err(e) => return Err(e),
        };
        let mut tmp = tempfile::NamedTempFile::new_in(pinned_path(&dir))?;
        tmp.write_all(data)?;
        tmp.as_file().sync_all()?;
        // Never reuse admission for staging as permission to publish.
        drop(staging);
        let _admission = self.admission()?;
        tmp.persist(path).map_err(|e| e.error)?;
        Ok(previous)
    }
}

impl BlockCache for DiskBlockCache {
    fn get(&self, key: &BlockKey) -> Result<Option<Vec<u8>>, PortError> {
        match self.block(key) {
            Ok(mut file) => {
                let mut data = Vec::new();
                file.read_to_end(&mut data).map_err(PortError::new)?;
                if let Ok(_admission) = self.admission() {
                    let _ = file.set_modified(SystemTime::now());
                }
                Ok(Some(data))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(PortError::new(e)),
        }
    }

    fn put(&self, key: &BlockKey, data: &[u8]) -> Result<(), PortError> {
        let previous = self.store(key, data).map_err(PortError::new)?;
        self.adjust(previous, data.len() as u64);
        if self.evictable() > self.limit() {
            self.evict()
        }
        Ok(())
    }

    fn usage(&self) -> u64 {
        let used = self.blocks().iter().map(|(_, size, _)| size).sum();
        self.used.store(used, Ordering::Relaxed);
        used
    }

    fn clear_except(&self, keep: &[Pin]) -> Result<u64, PortError> {
        let keep = versions(keep);
        let mut freed = 0;
        for (_, size, path) in self.blocks() {
            if path.parent().is_some_and(|dir| keep.contains(dir)) {
                continue;
            }
            match self.remove(&path) {
                Ok(()) => freed += size,
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(PortError::new(e)),
            }
        }
        self.adjust(freed, 0);
        Ok(freed)
    }

    fn contains(&self, key: &BlockKey) -> bool {
        self.block(key).is_ok()
    }

    fn pin(&self, files: &[Pin]) {
        if let Ok(mut pinned) = self.pinned.lock() {
            *pinned = Some(versions(files));
        }
        self.evict();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use revolution_drive_domain::DriveItemId;

    use super::*;

    fn key(file: &str, index: u64) -> BlockKey {
        BlockKey {
            account: AccountId::new("one"),
            file: DriveItemId::new(file),
            version: "md5".into(),
            index,
        }
    }

    #[test]
    fn stores_and_returns_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskBlockCache::open(dir.path(), 1 << 20).unwrap();

        assert_eq!(cache.get(&key("a", 0)).unwrap(), None);
        cache.put(&key("a", 0), b"hello").unwrap();
        assert_eq!(
            cache.get(&key("a", 0)).unwrap().as_deref(),
            Some(&b"hello"[..])
        );
        assert_eq!(cache.used(), 5);

        // Reopening finds what is on disk.
        assert_eq!(DiskBlockCache::open(dir.path(), 1 << 20).unwrap().used(), 5);
    }

    #[test]
    fn evicts_least_recently_used_blocks_past_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskBlockCache::open(dir.path(), 100).unwrap();
        cache.pin(&[]); // Complete discovery with no offline selections.
        cache.put(&key("old", 0), &[0; 40]).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        cache.put(&key("used", 0), &[0; 40]).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        // Reading "old" makes it the most recently used.
        cache.get(&key("old", 0)).unwrap();
        std::thread::sleep(Duration::from_millis(20));

        cache.put(&key("new", 0), &[0; 40]).unwrap();

        assert!(cache.used() <= 90, "{}", cache.used());
        assert!(cache.get(&key("used", 0)).unwrap().is_none());
        assert!(cache.get(&key("old", 0)).unwrap().is_some());
        assert!(cache.get(&key("new", 0)).unwrap().is_some());
    }

    #[test]
    fn pinned_files_are_never_evicted_and_do_not_count() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskBlockCache::open(dir.path(), 100).unwrap();
        cache.put(&key("offline", 0), &[0; 80]).unwrap();
        cache.pin(&[(
            AccountId::new("one"),
            DriveItemId::new("offline"),
            "md5".into(),
        )]);
        std::thread::sleep(Duration::from_millis(20));

        // 80 pinned + 90 more is past the limit only if pinned counted.
        cache.put(&key("a", 0), &[0; 45]).unwrap();
        cache.put(&key("b", 0), &[0; 45]).unwrap();
        assert!(cache.contains(&key("a", 0)) && cache.contains(&key("b", 0)));

        cache.put(&key("c", 0), &[0; 45]).unwrap();
        assert!(cache.contains(&key("offline", 0)), "pinned blocks stay");
        assert!(!cache.contains(&key("a", 0)), "oldest unpinned block goes");

        // Unpinned, it is an ordinary (old) block again.
        cache.pin(&[]);
        assert!(!cache.contains(&key("offline", 0)));
    }

    #[test]
    fn clears_all_but_the_kept_files_and_follows_a_new_limit() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskBlockCache::open(dir.path(), 1000).unwrap();
        cache.pin(&[]); // Complete discovery with no offline selections.
        cache.put(&key("keep", 0), &[0; 10]).unwrap();
        cache.put(&key("drop", 0), &[0; 20]).unwrap();
        cache.put(&key("drop", 1), &[0; 30]).unwrap();
        assert_eq!(cache.usage(), 60);

        let freed = cache
            .clear_except(&[(
                AccountId::new("one"),
                DriveItemId::new("keep"),
                "md5".into(),
            )])
            .unwrap();

        assert_eq!(freed, 50);
        assert_eq!(cache.usage(), 10);
        assert!(cache.contains(&key("keep", 0)));

        cache.put(&key("x", 0), &[0; 40]).unwrap();
        cache.set_limit(30);
        assert!(cache.usage() <= 30, "{}", cache.usage());
    }

    #[test]
    fn keys_cannot_escape_the_cache_folder() {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskBlockCache::open(dir.path().join("cache"), 1 << 20).unwrap();
        let evil = BlockKey {
            account: AccountId::new("one"),
            file: DriveItemId::new("../../etc"),
            version: "../x".into(),
            index: 0,
        };
        cache.put(&evil, b"x").unwrap();
        assert!(
            cache
                .path(&evil)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        );
        assert_eq!(cache.get(&evil).unwrap().unwrap(), b"x");
        assert!(!dir.path().join("etc").exists());
    }

    #[test]
    fn concurrent_empty_handles_cannot_evict_another_accounts_pins() {
        let dir = tempfile::tempdir().unwrap();
        let standalone = DiskBlockCache::open(dir.path(), 0).unwrap();
        let host = DiskBlockCache::open(dir.path(), 0).unwrap();
        let a = key("same", 0);
        let b = BlockKey {
            account: AccountId::new("other"),
            ..a.clone()
        };
        let pin = (b.account.clone(), b.file.clone(), b.version.clone());
        host.pin(std::slice::from_ref(&pin));
        host.put(&b, b"offline").unwrap();
        standalone.put(&a, b"transient").unwrap();
        standalone.set_limit(0);
        assert_eq!(host.get(&b).unwrap().unwrap(), b"offline");
        host.trim_with_pins(std::slice::from_ref(&pin));
        assert!(host.contains(&b));
        assert!(!host.contains(&a));
        // A later pin can be made from a different process.
        standalone.put(&a, b"new pin").unwrap();
        host.set_limit(0);
        assert!(host.contains(&a) && host.contains(&b));
        let next = (a.account.clone(), a.file.clone(), a.version.clone());
        host.trim_with_pins(&[next]);
        assert_eq!(standalone.get(&a).unwrap().unwrap(), b"new pin");
        assert!(!standalone.contains(&b));
    }

    #[test]
    fn account_pins_survive_restart_pressure_and_incomplete_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let a = key("same", 0);
        let b = BlockKey {
            account: AccountId::new("other"),
            ..a.clone()
        };
        let pin = (a.account.clone(), a.file.clone(), a.version.clone());
        let cache = DiskBlockCache::open(dir.path(), 100).unwrap();
        cache.put(&a, b"first").unwrap();
        assert_eq!(cache.get(&b).unwrap(), None);
        cache.put(&b, b"second").unwrap();
        cache.pin(std::slice::from_ref(&pin));
        drop(cache);
        let cache = DiskBlockCache::open(dir.path(), 0).unwrap();
        cache.set_limit(0);
        assert_eq!(cache.get(&a).unwrap().unwrap(), b"first");
        assert_eq!(cache.get(&b).unwrap().unwrap(), b"second");
        cache.pin(std::slice::from_ref(&pin));
        assert!(cache.contains(&a));
        assert!(!cache.contains(&b));
        cache.protect_until_refresh();
        cache.put(&b, b"second").unwrap();
        assert_eq!(cache.clear_except(&[pin]).unwrap(), 6);
        assert_eq!(cache.get(&a).unwrap().unwrap(), b"first");
        assert_eq!(cache.usage(), 5);
    }

    #[test]
    fn cache_paths_do_not_alias_or_follow_links() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let cache = DiskBlockCache::open(dir.path(), 100).unwrap();
        let a = key("a/b", 0);
        let b = key("a_b", 0);
        cache.put(&a, b"first").unwrap();
        assert!(!cache.contains(&b));
        let path = dir.path().join(cache.path(&a));
        let sentinel = outside.path().join("sentinel");
        fs::write(&sentinel, b"protected").unwrap();
        fs::remove_file(&path).unwrap();
        symlink(&sentinel, &path).unwrap();
        assert!(cache.get(&a).is_err());
        assert!(cache.put(&a, b"unsafe").is_err());
        fs::remove_file(&path).unwrap();
        fs::hard_link(&sentinel, &path).unwrap();
        assert!(cache.get(&a).is_err());
        assert!(cache.put(&a, b"unsafe").is_err());
        let alias = dir.path().join("alias");
        symlink(outside.path(), &alias).unwrap();
        assert!(DiskBlockCache::open(alias.join("nested"), 100).is_err());
        assert!(!outside.path().join("nested").exists());
        assert_eq!(cache.clear_except(&[]).unwrap(), 0);
        assert_eq!(fs::read(&sentinel).unwrap(), b"protected");
    }
}
