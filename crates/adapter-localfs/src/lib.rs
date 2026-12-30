//! The local side of the sync on a regular Linux filesystem.

mod staging;

pub use staging::DiskStaging;

use rustix::fs::{CWD, Mode, OFlags, RenameFlags, mkdirat, openat, renameat_with};
use std::fs;
use std::io::{self, ErrorKind};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use md5::{Digest, Md5};
use revolution_drive_application::ports::{
    DirEntry, FileReader, FileWriter, LocalFileSystem, LocalMetadata, PortError,
};
/// Files being downloaded are hidden (leading dot) and only renamed to their
/// real name once complete; sync ignores them.
pub use revolution_drive_domain::local_name::PARTIAL_SUFFIX;
use tokio::io::AsyncReadExt;

pub struct Filesystem;

/// Watches a folder tree (inotify) while alive.
pub struct ChangeWatcher {
    _watcher: notify::RecommendedWatcher,
}

/// Calls `on_change` whenever something under `root` is created, changed,
/// moved or deleted, except for protected and metadata names. Let the fresh scan apply live preferences.
pub fn watch(
    root: &Path,
    on_change: impl Fn() + Send + 'static,
) -> Result<ChangeWatcher, PortError> {
    use notify::{EventKind, RecursiveMode, Watcher};

    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else { return };
        if matches!(event.kind, EventKind::Access(_) | EventKind::Other) {
            return;
        }
        let relevant = event.paths.iter().any(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_none_or(|name| {
                    !matches!(
                        revolution_drive_domain::local_name::TemporaryFiles::default()
                            .classify(name, false),
                        revolution_drive_domain::local_name::Eligibility::Protected
                            | revolution_drive_domain::local_name::Eligibility::Excluded
                    )
                })
        });
        if relevant {
            on_change();
        }
    })
    .map_err(PortError::new)?;
    watcher
        .watch(root, RecursiveMode::Recursive)
        .map_err(PortError::new)?;
    Ok(ChangeWatcher { _watcher: watcher })
}

// Resolve directories one component at a time. Never follow a replaced parent,
// including during commit, rollback or Drop after an interrupted download.
fn directory(path: &Path, create: bool) -> io::Result<fs::File> {
    use std::path::Component;
    if !path.is_absolute() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut dir = fs::File::open("/")?;
    for component in path.components() {
        let name = match component {
            Component::RootDir | Component::CurDir => continue,
            Component::Normal(name) => name,
            _ => return Err(ErrorKind::InvalidInput.into()),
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

fn pinned(dir: &fs::File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn entry(path: &Path) -> io::Result<(fs::File, PathBuf)> {
    let dir = directory(path.parent().ok_or(ErrorKind::InvalidInput)?, false)?;
    let name = pinned(&dir).join(path.file_name().ok_or(ErrorKind::InvalidInput)?);
    Ok((dir, name))
}

fn checked_metadata(path: &Path) -> io::Result<Option<LocalMetadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() || meta.is_file() => Ok(Some(to_metadata(&meta)?)),
        Ok(_) => Err(ErrorKind::InvalidInput.into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn change_stamp(path: &Path) -> io::Result<Option<(i64, i64)>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some((meta.ctime(), meta.ctime_nsec()))),
        Ok(_) => Err(ErrorKind::InvalidInput.into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn open_input(path: &Path) -> io::Result<fs::File> {
    let (_parent, name) = entry(path)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(name)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

// Resolve every component afresh. A pinned descriptor alone cannot detect
// a renamed parent or a replacement under the original basename.
fn stable(path: &Path, before: &fs::Metadata, after: &fs::Metadata) -> Result<(), PortError> {
    let identity = |m: &fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.len(),
            m.ctime(),
            m.ctime_nsec(),
            m.mtime(),
            m.mtime_nsec(),
            m.nlink(),
        )
    };
    let live = open_input(path)
        .and_then(|f| f.metadata())
        .map_err(PortError::new)?;
    if identity(before) != identity(after) || identity(after) != identity(&live) {
        return Err(PortError::isolation());
    }
    Ok(())
}

fn move_unique(from: &Path, to: &Path) -> io::Result<()> {
    Ok(renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?)
}

pub struct Writer {
    written: u64,
    reserved: Option<u64>,
    balance: Option<Box<dyn revolution_drive_application::ports::CopyBalance>>,
    parent: fs::File,
    original: Option<LocalMetadata>,
    original_change: Option<(i64, i64)>,
    temporary_inode: u64,
    published: bool,
    target: PathBuf,
    partial: PathBuf,
    file: Option<fs::File>,
    hasher: Md5,
}

/// An unfinished download must not leave its partial file behind.
impl Drop for Writer {
    fn drop(&mut self) {
        if !self.published
            && fs::symlink_metadata(&self.partial).is_ok_and(|m| m.ino() == self.temporary_inode)
        {
            let _ = fs::remove_file(&self.partial);
        }
    }
}

fn error(path: &Path, e: io::Error) -> PortError {
    if matches!(e.kind(), ErrorKind::StorageFull | ErrorKind::QuotaExceeded) {
        return PortError::new(e);
    }
    PortError::new(format!("{}: {e}", path.display()))
}

fn to_metadata(meta: &fs::Metadata) -> io::Result<LocalMetadata> {
    Ok(LocalMetadata {
        device: meta.dev(),
        is_dir: meta.is_dir(),
        size: meta.len(),
        modified: meta.modified()?,
        inode: meta.ino(),
    })
}

pub struct Reader(tokio::fs::File, PathBuf, fs::Metadata);

impl FileReader for Reader {
    fn check_source(&self) -> Result<(), PortError> {
        let current = fs::metadata(format!("/proc/self/fd/{}", self.0.as_raw_fd()))
            .map_err(PortError::new)?;
        stable(&self.1, &self.2, &current)
    }
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, PortError> {
        // `read` may return less than asked; fill the buffer unless at the end.
        let mut filled = 0;
        while filled < buf.len() {
            match self
                .0
                .read(&mut buf[filled..])
                .await
                .map_err(PortError::new)?
            {
                0 => break,
                n => filled += n,
            }
        }
        Ok(filled)
    }
}

fn hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// `dir/name` → `dir/.name.revolution-drive-part`.
fn partial_path(target: &Path) -> PathBuf {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    if 1 + name.len() + PARTIAL_SUFFIX.len() > revolution_drive_domain::local_name::MAX_NAME_BYTES {
        // Only a bounded spelling for the private scratch name. Exclusive
        // creation and inode checks still arbitrate collisions.
        let key = hex(&Md5::digest(name.as_bytes()));
        return target.with_file_name(format!(".rd-{key}{PARTIAL_SUFFIX}"));
    }
    target.with_file_name(format!(".{name}{PARTIAL_SUFFIX}"))
}

/// Never park an admitted operation on the blocking queue. Both desktop
/// clients use the multithread runtime, where another thread can take over
/// this worker's other tasks. On a single-thread runtime finish inline.
fn scratch_io<T>(work: impl FnOnce() -> T) -> T {
    if tokio::runtime::Handle::try_current()
        .is_ok_and(|handle| handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
    {
        tokio::task::block_in_place(work)
    } else {
        work()
    }
}

impl Writer {
    /// Revoke cleanup at the rename, before any fallible directory sync.
    /// From here on even the same inode at the old name is user data.
    fn publish(&mut self, destination: &Path) -> io::Result<()> {
        if self.original.is_none() {
            move_unique(&self.partial, destination)?;
        } else {
            fs::rename(&self.partial, destination)?;
        }
        self.published = true;
        Ok(())
    }

    fn allocate_copy(
        &mut self,
        device: u64,
        len: u64,
        expected: Option<LocalMetadata>,
    ) -> Result<bool, PortError> {
        use rustix::fs::{FallocateFlags, fallocate};
        let file = self.file.as_ref().ok_or_else(PortError::isolation)?;
        let info = rustix::fs::fstat(file).map_err(PortError::new)?;
        if self.reserved.is_some()
            || self.written != 0
            || info.st_size != 0
            || info.st_dev != device
            || info.st_ino != self.temporary_inode
            || info.st_nlink != 1
            || self.original != expected
        {
            return Err(PortError::isolation());
        }
        // Some copy-on-write filesystems acknowledge fallocate with
        // sparse extents. Keep an explicit claim there instead.
        let kind = rustix::fs::fstatfs(file).map_err(PortError::new)?.f_type as u32;
        let native = matches!(kind, 0x01021994 | 0xef53 | 0x58465342);
        if native && len > 0 {
            fallocate(file, FallocateFlags::empty(), 0, len)
                .map_err(|e| PortError::new(io::Error::from(e)))?;
        }
        self.reserved = Some(len);
        Ok(len == 0 || native)
    }
}
impl FileWriter for Writer {
    fn reserve_copy(
        &mut self,
        permit: Box<dyn revolution_drive_application::ports::CopyCapacity>,
        len: u64,
        expected: Option<LocalMetadata>,
    ) -> Result<(), PortError> {
        if !self.allocate_copy(permit.device(), len, expected)? {
            self.balance = Some(permit.track(len)?);
        }
        Ok(())
    }
    fn written(&self) -> u64 {
        self.written
    }
    async fn write(&mut self, chunk: &[u8]) -> Result<(), PortError> {
        let written = self
            .written
            .checked_add(chunk.len() as u64)
            .ok_or_else(PortError::isolation)?;
        if self.reserved.is_some_and(|limit| written > limit) {
            return Err(PortError::isolation());
        }
        if let Some(balance) = &mut self.balance {
            balance.recheck(self.reserved.ok_or_else(PortError::isolation)? - self.written)?;
        }
        let file = self.file.as_mut().expect("writer used after commit");
        // Finish each admitted local chunk in this call. Do not retain
        // buffered bytes for a later poll after the grant has expired.
        scratch_io(|| std::io::Write::write_all(file, chunk))
            .map_err(|e| error(&self.partial, e))?;
        if let Some(balance) = &mut self.balance {
            balance.recheck(self.reserved.ok_or_else(PortError::isolation)? - written)?;
        }
        self.hasher.update(chunk);
        self.written = written;
        Ok(())
    }

    fn md5_hex(&self) -> String {
        hex(&self.hasher.clone().finalize())
    }
}

// Linux mountinfo escapes whitespace and backslashes as octal sequences.
// Inspect the namespace without traversing a potentially dead FUSE mount.
fn contains_mount(root: &Path, info: &[u8]) -> Result<bool, PortError> {
    use std::os::unix::ffi::OsStrExt;
    if info.is_empty() {
        return Err(PortError::isolation());
    }
    for line in info.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let mut encoded = line
            .split(|b| *b == b' ')
            .nth(4)
            .ok_or_else(PortError::isolation)?;
        let mut path = Vec::new();
        while let Some((&first, rest)) = encoded.split_first() {
            if first == b'\\' {
                let digits = rest.get(..3).ok_or_else(PortError::isolation)?;
                let byte = std::str::from_utf8(digits)
                    .ok()
                    .and_then(|v| u8::from_str_radix(v, 8).ok())
                    .ok_or_else(PortError::isolation)?;
                path.push(byte);
                encoded = &rest[3..];
            } else {
                path.push(first);
                encoded = rest;
            }
        }
        let mounted = Path::new(std::ffi::OsStr::from_bytes(&path));
        if mounted.starts_with(root) {
            return Ok(true);
        }
        // Never create a nested root through another account's Stream.
        // Ordinary backing filesystems such as /home are valid ancestors.
        if root.starts_with(mounted) {
            let mut fields = line.split(|b| *b == b' ').skip(6);
            fields
                .find(|f| *f == b"-")
                .ok_or_else(PortError::isolation)?;
            let kind = fields.next().ok_or_else(PortError::isolation)?;
            let source = fields.next().ok_or_else(PortError::isolation)?;
            if kind == b"fuse.revolution-drive"
                || (kind == b"fuse" && source == b"revolution-drive")
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[test]
fn detects_nested_and_escaped_mountpoints() {
    let info = br"4 3 0:1 / /a\040b/account-31/x rw - fuse unit rw";
    assert!(contains_mount(Path::new("/a b/account-31"), info).unwrap());
    assert!(!contains_mount(Path::new("/a b/account-3"), info).unwrap());
    assert!(contains_mount(Path::new("/a"), b"broken").is_err());
    let info = b"1 0 0:1 / / rw - ext4 root rw\n2 1 0:2 / /home rw shared:1 - ext4 disk rw\n3 1 0:3 / /mnt/custom rw - fuse.revolution-drive revolution-drive rw";
    assert!(contains_mount(Path::new("/mnt/custom/My Drive/new"), info).unwrap());
    assert!(!contains_mount(Path::new("/mnt/custom-other/x"), info).unwrap());
    assert!(!contains_mount(Path::new("/home/test/folder"), info).unwrap());
    let legacy = b"4 3 0:1 / /mnt/custom rw - fuse revolution-drive rw";
    assert!(contains_mount(Path::new("/mnt/custom/sub"), legacy).unwrap());
}

fn entries(path: &Path, strict: bool) -> Result<Vec<DirEntry>, PortError> {
    let mut entries = Vec::new();
    let parent = directory(path, false).map_err(|e| error(path, e))?;
    for entry in fs::read_dir(pinned(&parent)).map_err(|e| error(path, e))? {
        let entry = entry.map_err(|e| error(path, e))?;
        let Ok(name) = entry.file_name().into_string() else {
            if strict {
                return Err(PortError::isolation());
            }
            continue; // Not valid UTF-8: Drive names cannot represent it.
        };
        // Symbolic links are not followed: they could point outside the
        // synced folder, or loop.
        let meta = entry.metadata().map_err(|e| error(&entry.path(), e))?;
        if meta.file_type().is_symlink() || !(meta.is_file() || meta.is_dir()) {
            if strict {
                return Err(PortError::isolation());
            }
            continue;
        }
        let metadata = to_metadata(&meta).map_err(|e| error(&entry.path(), e))?;
        entries.push(DirEntry { name, metadata });
    }
    Ok(entries)
}

impl LocalFileSystem for Filesystem {
    fn inspect_stages(
        &self,
        base: &Path,
        account: &revolution_drive_domain::AccountId,
    ) -> Result<Vec<revolution_drive_application::ports::StagedFile>, PortError> {
        DiskStaging::records(base, account)
    }
    fn ensure_unmounted(&self, root: &Path) -> Result<(), PortError> {
        let info = fs::read("/proc/self/mountinfo").map_err(PortError::new)?;
        if contains_mount(root, &info)? {
            return Err(PortError::isolation());
        }
        Ok(())
    }

    type Writer = Writer;
    type Reader = Reader;

    fn list_dir(&self, path: &Path) -> Result<Vec<DirEntry>, PortError> {
        entries(path, false)
    }
    fn move_entries(&self, path: &Path) -> Result<Vec<DirEntry>, PortError> {
        entries(path, true)
    }
    async fn open_read(&self, path: &Path) -> Result<Reader, PortError> {
        let file = tokio::fs::File::from_std(open_input(path).map_err(|e| error(path, e))?);
        let meta = file.metadata().await.map_err(PortError::new)?;
        Ok(Reader(file, path.to_owned(), meta))
    }

    fn metadata(&self, path: &Path) -> Result<Option<LocalMetadata>, PortError> {
        match entry(path) {
            Ok((_dir, name)) => checked_metadata(&name).map_err(|e| error(path, e)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(error(path, e)),
        }
    }

    fn create_dir_all(&self, path: &Path) -> Result<(), PortError> {
        directory(path, true)
            .map(|_| ())
            .map_err(|e| error(path, e))
    }

    fn create_new_dir(&self, path: &Path) -> Result<(), PortError> {
        let parent = directory(path.parent().ok_or_else(PortError::isolation)?, true)
            .map_err(|e| error(path, e))?;
        let name = path.file_name().ok_or_else(PortError::isolation)?;
        mkdirat(&parent, name, Mode::RWXU).map_err(|e| error(path, e.into()))?;
        fs::File::open(pinned(&parent))
            .and_then(|dir| dir.sync_all())
            .map_err(|e| error(path, e))
    }

    async fn begin_write(&self, path: &Path) -> Result<Writer, PortError> {
        let (parent, name) = entry(path).map_err(|e| error(path, e))?;
        let original = checked_metadata(&name).map_err(|e| error(path, e))?;
        let original_change = change_stamp(&name).map_err(|e| error(path, e))?;
        let partial = partial_path(&name);
        let file = scratch_io(|| {
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&partial)
        })
        .map_err(|e| error(&partial, e))?;
        let temporary_inode = file.metadata().map_err(|e| error(path, e))?.ino();
        Ok(Writer {
            written: 0,
            reserved: None,
            balance: None,
            parent,
            original,
            original_change,
            temporary_inode,
            published: false,
            target: path.to_owned(),
            partial,
            file: Some(file),
            hasher: Md5::new(),
        })
    }

    async fn finish_write(
        &self,
        mut writer: Writer,
        modified: SystemTime,
        journal: Option<&dyn revolution_drive_application::ports::Journal>,
        refresh: impl std::future::Future<Output = Result<(), PortError>> + Send,
        check: impl FnOnce() -> Result<Option<Box<dyn Send + Sync>>, PortError> + Send,
    ) -> Result<LocalMetadata, PortError> {
        let staging = journal.map(|j| j.begin_effect()).transpose()?;
        let file = writer.file.take().expect("writer committed twice");
        let partial = writer.partial.clone();
        let mut entered = false;
        let mut refusal = None;
        let result = async {
            use tokio::io::AsyncSeekExt;
            scratch_io(|| {
                let _admission = staging;
                file.sync_all()?;
                if file.metadata()?.len() != writer.written {
                    return Err(io::Error::other("local.length"));
                }
                file.set_modified(modified)?;
                file.sync_all()
            })?;
            let mut file = tokio::fs::File::from_std(file);
            file.rewind().await?;
            let initial = file.metadata().await?;
            let mut verified = Md5::new();
            let mut buffer = vec![0; 64 * 1024];
            loop {
                let got = file.read(&mut buffer).await?;
                if got == 0 {
                    break;
                }
                verified.update(&buffer[..got]);
            }
            let after = file.metadata().await?;
            if (initial.ctime(), initial.ctime_nsec()) != (after.ctime(), after.ctime_nsec())
                || hex(&verified.finalize()) != writer.md5_hex()
            {
                return Err(io::Error::other("local.changed"));
            }
            let file = file.into_std().await;
            let prepared = initial;
            let _admission = refresh.await.and_then(|()| check()).map_err(|e| {
                refusal = Some(e);
                io::Error::other("local.commit_blocked")
            })?;
            let final_meta = file.metadata()?;
            let (now, dest) = entry(&writer.target)?;
            let a = now.metadata()?;
            let b = writer.parent.metadata()?;
            if (a.dev(), a.ino()) != (b.dev(), b.ino())
                || checked_metadata(&dest)? != writer.original
                || change_stamp(&dest)? != writer.original_change
                || (prepared.ctime(), prepared.ctime_nsec())
                    != (final_meta.ctime(), final_meta.ctime_nsec())
                || final_meta.len() != writer.written
                || file.metadata()?.nlink() != 1
                || fs::symlink_metadata(&partial)?.ino() != writer.temporary_inode
            {
                return Err(io::Error::other("local.replaced"));
            }
            // From this point even a failed rename may have taken effect.
            entered = true;
            writer.publish(&dest)?;
            fs::File::open(pinned(&writer.parent))?.sync_all()?;
            to_metadata(&file.metadata()?)
        }
        .await;
        result.map_err(|e| {
            let error = refusal.unwrap_or_else(|| error(&writer.target, e));
            if entered {
                error
            } else {
                error.before_mutation()
            }
        })
    }

    fn cleanup_digest(&self, path: &Path) -> Result<String, PortError> {
        let mut file = open_input(path).map_err(|e| error(path, e))?;
        let before = file.metadata().map_err(PortError::new)?;
        let mut digest = Md5::new();
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let count = std::io::Read::read(&mut file, &mut buffer).map_err(|e| error(path, e))?;
            if count == 0 {
                stable(path, &before, &file.metadata().map_err(PortError::new)?)?;
                return Ok(hex(&digest.finalize()));
            }
            digest.update(&buffer[..count]);
        }
    }

    async fn md5_hex(&self, path: &Path) -> Result<String, PortError> {
        let mut file = tokio::fs::File::from_std(open_input(path).map_err(|e| error(path, e))?);
        let before = file.metadata().await.map_err(PortError::new)?;
        let mut hasher = Md5::new();
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let read = file.read(&mut buffer).await.map_err(|e| error(path, e))?;
            if read == 0 {
                stable(
                    path,
                    &before,
                    &file.metadata().await.map_err(PortError::new)?,
                )?;
                return Ok(hex(&hasher.finalize()));
            }
            hasher.update(&buffer[..read]);
        }
    }

    async fn has_content(&self, path: &Path, expected: &[u8]) -> Result<bool, PortError> {
        // Cheap check first: only read files of the right size.
        match self.metadata(path)? {
            Some(meta) if !meta.is_dir && meta.size == expected.len() as u64 => {}
            _ => return Ok(false),
        }
        let mut content = Vec::new();
        tokio::fs::File::from_std(open_input(path).map_err(|e| error(path, e))?)
            .read_to_end(&mut content)
            .await
            .map_err(|e| error(path, e))?;
        Ok(content == expected)
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<(), PortError> {
        let (_source, source) = entry(from).map_err(|e| error(from, e))?;
        let (_dest, dest) = entry(to).map_err(|e| error(to, e))?;
        move_unique(&source, &dest).map_err(|e| error(from, e))
    }

    fn remove_verified(
        &self,
        path: &Path,
        expected: &LocalMetadata,
        digest: Option<&str>,
    ) -> Result<bool, PortError> {
        // Claim the entry first. If another process replaced it between checks,
        // restore it without overwriting a third item. Never recursively clean up.
        let result = (|| -> io::Result<bool> {
            let (dir, name) = entry(path)?;
            if checked_metadata(&name)? != Some(*expected) {
                return Err(io::Error::other("local.replaced"));
            }
            let held = tempfile::Builder::new()
                .prefix(".cleanup-")
                .suffix(PARTIAL_SUFFIX)
                .tempdir_in(pinned(&dir))?
                .keep();
            let saved = held.join("entry");
            let result = (|| -> io::Result<bool> {
                move_unique(&name, &saved)?;
                if checked_metadata(&saved)? != Some(*expected) {
                    return Err(io::Error::other("local.replaced"));
                }
                if expected.is_dir {
                    match fs::remove_dir(&saved) {
                        Err(e) if e.kind() == ErrorKind::DirectoryNotEmpty => return Ok(false),
                        result => result?,
                    }
                } else {
                    let local = path
                        .parent()
                        .ok_or(ErrorKind::InvalidInput)?
                        .join(held.file_name().ok_or(ErrorKind::InvalidInput)?)
                        .join("entry");
                    let actual = self
                        .cleanup_digest(&local)
                        .map_err(|_| io::Error::other("local.changed"))?;
                    if Some(actual.as_str()) != digest
                        || checked_metadata(&saved)? != Some(*expected)
                    {
                        return Err(io::Error::other("local.changed"));
                    }
                    fs::remove_file(&saved)?;
                }
                Ok(true)
            })();
            if !matches!(result, Ok(true)) && fs::symlink_metadata(&saved).is_ok() {
                move_unique(&saved, &name)?;
            }
            fs::remove_dir(held)?;
            result
        })();
        result.map_err(|e| error(path, e))
    }

    fn remove_dir_if_empty(&self, path: &Path) -> Result<bool, PortError> {
        let (_dir, name) = entry(path).map_err(|e| error(path, e))?;
        match fs::remove_dir(name) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == ErrorKind::DirectoryNotEmpty => Ok(false),
            Err(e) => Err(error(path, e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn rp05_copy_io_preserves_full_and_quota_causes() {
        for cause in [ErrorKind::StorageFull, ErrorKind::QuotaExceeded] {
            let err = error(Path::new("private"), io::Error::from(cause));
            assert_eq!(err.allocation_error(), Some(cause));
            assert!(!err.to_string().contains("private"));
        }
        assert_eq!(
            error(Path::new("private"), io::Error::from(ErrorKind::NotFound)).allocation_error(),
            None
        );
    }
    #[tokio::test]
    async fn rp05_displaced_copy_allocates_before_transfer_and_releases_on_cancellation() {
        // The isolated regression namespace provides a private tmpfs here.
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let dev = fs::metadata(dir.path()).unwrap().dev();
        let target = dir.path().join("evidence");
        let mut writer = Filesystem.begin_write(&target).await.unwrap();
        assert!(writer.allocate_copy(dev ^ 1, 8192, None).is_err());
        assert!(writer.allocate_copy(dev, 8192, None).unwrap());
        let meta = fs::metadata(&writer.partial).unwrap();
        assert_eq!(meta.len(), 8192);
        assert!(meta.blocks() * 512 >= 8192);
        assert_eq!(writer.written(), 0);
        assert!(writer.allocate_copy(dev, 16384, None).is_err());
        writer.write(&[1; 4096]).await.unwrap();
        assert!(writer.write(&[2; 4097]).await.is_err());
        assert_eq!(writer.written(), 4096);
        drop(writer);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        for size in [0, 8192] {
            let target = target.with_extension(size.to_string());
            let mut writer = Filesystem.begin_write(&target).await.unwrap();
            writer.allocate_copy(dev, size, None).unwrap();
            writer.write(&vec![2; size as usize]).await.unwrap();
            assert!(writer.write(&[3]).await.is_err());
            assert!(
                Filesystem
                    .commit_checked(writer, SystemTime::now(), || Err(PortError::isolation()))
                    .await
                    .is_err()
            );
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        }
    }

    #[tokio::test]
    async fn content_appears_only_on_commit() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.txt");
        let mut writer = Filesystem.begin_write(&target).await.unwrap();
        writer.write(b"hello ").await.unwrap();
        writer.write(b"world").await.unwrap();
        assert!(!target.exists());
        assert_eq!(writer.md5_hex(), "5eb63bbbe01eeed093cb22bb8f5acdc3");

        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let meta = Filesystem.commit(writer, modified).await.unwrap();

        assert_eq!(fs::read_to_string(&target).unwrap(), "hello world");
        assert_eq!(meta.size, 11);
        assert_eq!(meta.modified, modified);
        assert!(!partial_path(&target).exists());
        assert_eq!(
            Filesystem.md5_hex(&target).await.unwrap(),
            "5eb63bbbe01eeed093cb22bb8f5acdc3"
        );
    }

    #[tokio::test]
    async fn published_inode_returning_to_the_scratch_name_is_not_cleanup() {
        for replacing in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("document");
            if replacing {
                fs::write(&target, b"previous").unwrap();
            }
            let mut writer = Filesystem.begin_write(&target).await.unwrap();
            writer.write(b"remote").await.unwrap();
            let inode = writer.temporary_inode;
            writer.publish(&target).unwrap();
            assert_eq!(fs::read(&target).unwrap(), b"remote");
            // Interleave after the real rename but before the directory sync.
            let scratch = partial_path(&target);
            fs::rename(&target, &scratch).unwrap();
            fs::write(&scratch, b"local edit").unwrap();
            assert_eq!(fs::metadata(&scratch).unwrap().ino(), inode);
            drop(writer);
            assert_eq!(fs::read(&scratch).unwrap(), b"local edit");
        }
    }

    #[tokio::test]
    async fn dropped_writer_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.txt");
        fs::write(&target, "old").unwrap();
        let mut writer = Filesystem.begin_write(&target).await.unwrap();
        writer.write(b"new").await.unwrap();
        drop(writer);

        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn a_replaced_parent_cannot_redirect_commit_or_rollback() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("sub");
        let moved = base.path().join("saved");
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir(&dir).unwrap();
        let target = dir.join("child");
        let mut writer = Filesystem.begin_write(&target).await.unwrap();
        writer.write(b"remote").await.unwrap();
        fs::rename(&dir, &moved).unwrap();
        std::os::unix::fs::symlink(outside.path(), &dir).unwrap();
        fs::write(&target, b"protected").unwrap();
        fs::write(partial_path(&target), b"protected partial").unwrap();
        assert!(Filesystem.commit(writer, SystemTime::now()).await.is_err());
        assert!(Filesystem.begin_write(&target).await.is_err());
        assert!(Filesystem.open_read(&target).await.is_err());
        assert_eq!(fs::read(&target).unwrap(), b"protected");
        assert_eq!(
            fs::read(partial_path(&target)).unwrap(),
            b"protected partial"
        );
        assert_eq!(fs::read_dir(moved).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn compares_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        fs::write(&path, "same").unwrap();
        assert!(Filesystem.has_content(&path, b"same").await.unwrap());
        assert!(!Filesystem.has_content(&path, b"diff").await.unwrap());
        assert!(!Filesystem.has_content(&path, b"longer").await.unwrap());
        assert!(!Filesystem.has_content(dir.path(), b"").await.unwrap());
    }

    #[tokio::test]
    async fn partial_symlink_cannot_truncate_an_external_file() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let sentinel = other.path().join("sentinel");
        fs::write(&sentinel, b"protected").unwrap();
        let target = dir.path().join("test");
        std::os::unix::fs::symlink(&sentinel, partial_path(&target)).unwrap();
        assert!(Filesystem.begin_write(&target).await.is_err());
        assert_eq!(fs::read(sentinel).unwrap(), b"protected");
    }

    #[tokio::test]
    async fn lists_entries_without_symlinks_and_reads_them() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "hello").unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();

        let mut names: Vec<_> = Filesystem
            .list_dir(dir.path())
            .unwrap()
            .into_iter()
            .map(|e| (e.name, e.metadata.is_dir))
            .collect();
        names.sort();
        assert_eq!(
            names,
            [("a.txt".to_owned(), false), ("sub".to_owned(), true)]
        );

        let mut reader = Filesystem
            .open_read(&dir.path().join("a.txt"))
            .await
            .unwrap();
        let mut buf = [0; 3];
        assert_eq!(reader.read(&mut buf).await.unwrap(), 3);
        assert_eq!(&buf, b"hel");
        assert_eq!(reader.read(&mut buf).await.unwrap(), 2);
        assert_eq!(reader.read(&mut buf).await.unwrap(), 0);
    }

    #[test]
    fn rename_keeps_the_inode() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        fs::write(&a, "a").unwrap();
        let before = Filesystem.metadata(&a).unwrap().unwrap().inode;
        Filesystem.rename(&a, &b).unwrap();
        assert_eq!(Filesystem.metadata(&b).unwrap().unwrap().inode, before);
    }

    #[test]
    fn watcher_reports_changes_but_not_ignored_files() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::channel();
        let _watcher = watch(dir.path(), move || {
            let _ = tx.send(());
        })
        .unwrap();

        fs::write(dir.path().join(".a.txt.revolution-drive-part"), "partial").unwrap();
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "partial file triggered"
        );
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/b.txt"), "b").unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_ok());
    }

    #[test]
    fn rename_never_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();

        assert!(Filesystem.rename(&a, &b).is_err());
        assert_eq!(fs::read_to_string(&b).unwrap(), "b");
    }

    #[test]
    fn removes_only_empty_directories() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("f"), "").unwrap();

        assert!(!Filesystem.remove_dir_if_empty(&sub).unwrap());
        fs::remove_file(sub.join("f")).unwrap();
        assert!(Filesystem.remove_dir_if_empty(&sub).unwrap());
        assert_eq!(Filesystem.metadata(&sub).unwrap(), None);
    }
}

#[test]
fn t06_hash_requires_the_same_open_file_and_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("document");
    fs::write(&path, b"first").unwrap();
    let mut file = open_input(&path).unwrap();
    let before = file.metadata().unwrap();
    let mut hash = Md5::new();
    let mut prefix = [0; 2];
    std::io::Read::read_exact(&mut file, &mut prefix).unwrap();
    hash.update(prefix);
    fs::write(&path, b"changed").unwrap();
    let mut rest = Vec::new();
    std::io::Read::read_to_end(&mut file, &mut rest).unwrap();
    hash.update(rest);
    assert_ne!(hash.finalize(), Md5::digest(b"changed"));
    assert!(stable(&path, &before, &file.metadata().unwrap()).is_err());
    let original = file.metadata().unwrap();
    let temp = dir.path().join("replace.tmp");
    fs::write(&temp, b"changed").unwrap();
    fs::rename(temp, &path).unwrap();
    assert!(stable(&path, &original, &file.metadata().unwrap()).is_err());
}
