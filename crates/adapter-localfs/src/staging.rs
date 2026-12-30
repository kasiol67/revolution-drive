//! Account-bound Stream queue. Keep ambiguous or legacy records on disk for
//! recovery, but never upload them on the strength of the directory name alone.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use revolution_drive_application::ports::{PortError, StagedFile, StagedTarget, StagingArea};
use revolution_drive_domain::{AccountId, DriveItemId};
use rustix::fs::OFlags;
use serde::{Deserialize, Serialize};

pub struct DiskStaging {
    dir: File,
    account: AccountId,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TargetFile {
    Existing { id: String, base_version: String },
    New { parent: String },
}

#[derive(Serialize, Deserialize)]
struct MetaFile {
    pending: bool,
    #[serde(default)]
    editing: bool,
    #[serde(default)]
    expected_parent: Option<String>,
    account: String,
    inode: u64,
    key: String,
    name: String,
    target: TargetFile,
    modified_nanos: u64,
}

fn private_file(path: &Path, write: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.mode() & 0o077 != 0 {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(file)
}

impl DiskStaging {
    pub fn acquire_mount(&self) -> Result<(), PortError> {
        self.dir
            .try_lock()
            .map_err(|_| PortError::new("stream.in_use"))
    }
    pub fn open(base: &Path, account: &AccountId) -> Result<Self, PortError> {
        Self::open_dir(base, account, true)
    }
    /// Read only validated metadata. Never create a directory, replay a
    /// queue or expose another account's records during recovery.
    pub(super) fn records(base: &Path, account: &AccountId) -> Result<Vec<StagedFile>, PortError> {
        let stage = Self::open_dir(base, account, false)?;
        stage.acquire_mount()?;
        stage.list()
    }
    pub fn inspection(base: &Path, account: &AccountId) -> Result<Vec<(String, u64)>, PortError> {
        let stage = Self::open_dir(base, account, false)?;
        stage.acquire_mount()?;
        let mut rows = Vec::new();
        for file in stage.list()? {
            rows.push((file.name, stage.len(&file.key)?))
        }
        rows.sort();
        Ok(rows)
    }
    fn open_dir(base: &Path, account: &AccountId, create: bool) -> Result<Self, PortError> {
        let id = account.as_str();
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(PortError::new(ErrorKind::InvalidInput.to_string()));
        }
        let parent = super::directory(&base.join(id), create).map_err(PortError::new)?;
        let dir = File::open(super::pinned(&parent)).map_err(PortError::new)?;
        if dir.metadata().map_err(PortError::new)?.mode() & 0o077 != 0 {
            return Err(PortError::new(ErrorKind::PermissionDenied.to_string()));
        }
        Ok(Self {
            dir,
            account: account.clone(),
        })
    }

    fn path(&self, key: &str, extension: &str) -> PathBuf {
        // Preserve the mount's existing generated names without aliasing any
        // other byte sequence to them.
        let safe = if !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            key.to_owned()
        } else {
            format!("~{}", super::hex(key.as_bytes()))
        };
        super::pinned(&self.dir).join(format!("{safe}.{extension}"))
    }

    fn record(&self, path: &Path, write: bool) -> io::Result<(StagedFile, File)> {
        let meta: MetaFile =
            serde_json::from_reader(private_file(path, false)?).map_err(io::Error::other)?;
        if meta.account != self.account.as_str() || self.path(&meta.key, "json") != path {
            return Err(ErrorKind::InvalidData.into());
        }
        let data = private_file(&self.path(&meta.key, "data"), write)?;
        if data.metadata()?.ino() != meta.inode {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok((
            StagedFile {
                pending: meta.pending,
                editing: meta.editing,
                expected_parent: meta.expected_parent.map(DriveItemId::new),
                key: meta.key,
                name: meta.name,
                target: match meta.target {
                    TargetFile::Existing { id, base_version } => StagedTarget::Existing {
                        id: DriveItemId::new(id),
                        base_version,
                    },
                    TargetFile::New { parent } => StagedTarget::New {
                        parent: DriveItemId::new(parent),
                    },
                },
                modified: SystemTime::UNIX_EPOCH + Duration::from_nanos(meta.modified_nanos),
            },
            data,
        ))
    }

    fn data(&self, key: &str, write: bool) -> Result<File, PortError> {
        self.record(&self.path(key, "json"), write)
            .map(|(_, data)| data)
            .map_err(PortError::new)
    }

    // Preserve the overwritten range of the last complete generation before
    // touching the data file. The header records the old length and offset.
    fn before_edit(&self, key: &str, offset: u64, limit: u64) -> Result<File, PortError> {
        fn protect(area: &DiskStaging, key: &str, offset: u64, limit: u64) -> io::Result<File> {
            let (meta, mut data) = area.record(&area.path(key, "json"), true)?;
            if meta.editing {
                let length = data.metadata()?.len();
                let count = length.saturating_sub(offset).min(limit);
                let mut undo = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(area.path(key, "undo"))?;
                undo.write_all(&length.to_le_bytes())?;
                undo.write_all(&offset.to_le_bytes())?;
                data.seek(SeekFrom::Start(offset))?;
                if io::copy(&mut Read::by_ref(&mut data).take(count), &mut undo)? != count {
                    return Err(ErrorKind::UnexpectedEof.into());
                }
                undo.sync_all()?;
                area.dir.sync_all()?;
            }
            Ok(data)
        }
        protect(self, key, offset, limit).map_err(PortError::new)
    }

    fn has_undo(&self, key: &str) -> Result<bool, PortError> {
        match fs::symlink_metadata(self.path(key, "undo")) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(PortError::new(error)),
        }
    }

    fn save_meta(&self, file: &StagedFile, data: File, create: bool) -> io::Result<()> {
        data.sync_all()?;
        let meta = MetaFile {
            pending: file.pending,
            editing: file.editing,
            expected_parent: file.expected_parent.as_ref().map(ToString::to_string),
            account: self.account.to_string(),
            inode: data.metadata()?.ino(),
            key: file.key.clone(),
            name: file.name.clone(),
            target: match &file.target {
                StagedTarget::Existing { id, base_version } => TargetFile::Existing {
                    id: id.to_string(),
                    base_version: base_version.clone(),
                },
                StagedTarget::New { parent } => TargetFile::New {
                    parent: parent.to_string(),
                },
            },
            modified_nanos: u64::try_from(
                file.modified
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos(),
            )
            .unwrap_or(u64::MAX),
        };
        let path = self.path(&file.key, "json");
        let mut tmp = tempfile::NamedTempFile::new_in(super::pinned(&self.dir))?;
        serde_json::to_writer(&mut tmp, &meta).map_err(io::Error::other)?;
        tmp.flush()?;
        tmp.as_file().sync_all()?;
        if create {
            tmp.persist_noclobber(path).map_err(|e| e.error)?;
        } else {
            tmp.persist(path).map_err(|e| e.error)?;
        }
        self.dir.sync_all()
    }
}

impl StagingArea for DiskStaging {
    fn create(&self, file: &StagedFile) -> Result<(), PortError> {
        if self
            .path(&file.key, "json")
            .try_exists()
            .map_err(PortError::new)?
        {
            return Err(PortError::new(ErrorKind::AlreadyExists.to_string()));
        }
        let data = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(self.path(&file.key, "data"))
            .map_err(PortError::new)?;
        self.save_meta(file, data, true).map_err(PortError::new)
    }

    fn update(&self, file: &StagedFile) -> Result<(), PortError> {
        let (previous, data) = self
            .record(&self.path(&file.key, "json"), false)
            .map_err(PortError::new)?;
        if !previous.editing && self.has_undo(&file.key)? {
            return Err(PortError::isolation());
        }
        let publish = previous.editing && !file.editing;
        if publish && !self.has_undo(&file.key)? {
            return Err(PortError::isolation());
        }
        self.save_meta(file, data, false).map_err(PortError::new)?;
        if publish {
            fs::remove_file(self.path(&file.key, "undo")).map_err(PortError::new)?;
            self.dir.sync_all().map_err(PortError::new)?;
        }
        Ok(())
    }

    fn list(&self) -> Result<Vec<StagedFile>, PortError> {
        let mut files = Vec::new();
        for entry in fs::read_dir(super::pinned(&self.dir)).map_err(PortError::new)? {
            let path = entry.map_err(PortError::new)?.path();
            if path.extension().is_some_and(|e| e == "undo") {
                return Err(PortError::isolation());
            }
            if path.extension().is_some_and(|e| e == "json") {
                let file = self.record(&path, false).map_err(PortError::new)?.0;
                if file.editing {
                    return Err(PortError::isolation());
                }
                if file.pending {
                    files.push(file);
                }
            }
        }
        Ok(files)
    }

    fn change_time(&self, key: &str) -> Result<Option<(i64, i64)>, PortError> {
        let metadata = self.data(key, false)?.metadata().map_err(PortError::new)?;
        Ok(Some((metadata.ctime(), metadata.ctime_nsec())))
    }
    fn len(&self, key: &str) -> Result<u64, PortError> {
        self.data(key, false)?
            .metadata()
            .map(|m| m.len())
            .map_err(PortError::new)
    }

    fn read_at(&self, key: &str, offset: u64, size: usize) -> Result<Vec<u8>, PortError> {
        let mut file = self.data(key, false)?;
        file.seek(SeekFrom::Start(offset)).map_err(PortError::new)?;
        let mut data = Vec::with_capacity(size);
        file.take(size as u64)
            .read_to_end(&mut data)
            .map_err(PortError::new)?;
        Ok(data)
    }

    fn write_at(&self, key: &str, offset: u64, data: &[u8]) -> Result<(), PortError> {
        let file = self.before_edit(key, offset, data.len() as u64)?;
        file.write_all_at(data, offset)
            .and_then(|()| file.sync_data())
            .map_err(PortError::new)
    }

    fn set_len(&self, key: &str, len: u64) -> Result<(), PortError> {
        let file = self.before_edit(key, len, u64::MAX)?;
        file.set_len(len)
            .and_then(|()| file.sync_data())
            .map_err(PortError::new)
    }

    fn remove(&self, key: &str) -> Result<(), PortError> {
        let (file, _data) = self
            .record(&self.path(key, "json"), false)
            .map_err(PortError::new)?;
        if file.editing {
            return Err(PortError::isolation());
        }
        if self.has_undo(key)? {
            return Err(PortError::isolation());
        }
        for extension in ["json", "data"] {
            fs::remove_file(self.path(key, extension)).map_err(PortError::new)?;
            self.dir.sync_all().map_err(PortError::new)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(key: &str) -> StagedFile {
        StagedFile {
            pending: true,
            editing: false,
            expected_parent: None,
            key: key.into(),
            name: "relatório.txt".into(),
            target: StagedTarget::Existing {
                id: DriveItemId::new("abc"),
                base_version: "md5".into(),
            },
            modified: SystemTime::UNIX_EPOCH + Duration::from_nanos(1_700_000_000_123_456_789),
        }
    }

    #[test]
    fn unfinished_edits_keep_their_bytes_and_block_replay() {
        let dir = tempfile::tempdir().unwrap();
        let open = || DiskStaging::open(dir.path(), &AccountId::new("A")).unwrap();
        let mut f = file("k");
        let stage = open();
        stage.create(&f).unwrap();
        stage.write_at("k", 0, b"prior").unwrap();
        f.editing = true;
        stage.update(&f).unwrap();
        stage.write_at("k", 0, b"ab").unwrap();
        drop(stage);
        let stage = open();
        assert!(stage.list().is_err());
        assert!(stage.remove("k").is_err());
        assert_eq!(stage.read_at("k", 0, 5).unwrap(), b"abior");
        let undo = fs::read(stage.path("k", "undo")).unwrap();
        assert_eq!(&undo[16..], b"pr");
        f.editing = false;
        stage.update(&f).unwrap();
        assert!(!stage.has_undo("k").unwrap());
        assert_eq!(open().list().unwrap(), [f]);
    }

    #[test]
    fn prefill_is_private_until_an_edit_is_published() {
        let dir = tempfile::tempdir().unwrap();
        let open = || DiskStaging::open(dir.path(), &AccountId::new("A")).unwrap();
        let stage = open();
        let mut f = file("k");
        f.pending = false;
        stage.create(&f).unwrap();
        stage.write_at("k", 0, b"partial").unwrap();
        assert!(open().list().unwrap().is_empty());
        stage.write_at("k", 0, b"edited!").unwrap();
        f.pending = true;
        stage.update(&f).unwrap();
        let reopened = open();
        assert_eq!(reopened.list().unwrap(), [f]);
        assert_eq!(reopened.read_at("k", 0, 7).unwrap(), b"edited!");
    }

    #[test]
    fn keeps_content_and_details_across_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let staging = DiskStaging::open(dir.path(), &AccountId::new("A")).unwrap();
        staging.create(&file("k1")).unwrap();
        staging.write_at("k1", 0, b"hello world").unwrap();
        staging.write_at("k1", 6, b"there").unwrap();
        staging.set_len("k1", 8).unwrap();

        let reopened = DiskStaging::open(dir.path(), &AccountId::new("A")).unwrap();
        assert_eq!(reopened.list().unwrap(), [file("k1")]);
        assert_eq!(reopened.len("k1").unwrap(), 8);
        let inspect = |id| DiskStaging::inspection(dir.path(), &AccountId::new(id));
        assert_eq!(inspect("A").unwrap(), [(file("k1").name, 8)]);
        assert!(inspect("B").is_err());
        assert!(!dir.path().join("B").exists());
        reopened.acquire_mount().unwrap();
        assert!(inspect("A").is_err());
        assert_eq!(reopened.read_at("k1", 4, 100).unwrap(), b"o th");

        reopened.remove("k1").unwrap();
        assert!(reopened.list().unwrap().is_empty());
        assert_eq!(fs::read_dir(dir.path().join("A")).unwrap().count(), 0);
    }

    #[test]
    fn keys_cannot_escape_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let staging = DiskStaging::open(&dir.path().join("staging"), &AccountId::new("A")).unwrap();
        staging.create(&file("../../evil")).unwrap();
        assert!(
            dir.path()
                .join("staging/A")
                .join(staging.path("../../evil", "data").file_name().unwrap())
                .is_file()
        );
        assert_eq!(staging.list().unwrap(), [file("../../evil")]);
    }

    #[test]
    fn pending_bytes_are_bound_to_their_account_and_record() {
        let dir = tempfile::tempdir().unwrap();
        let a = DiskStaging::open(dir.path(), &AccountId::new("A")).unwrap();
        let b = DiskStaging::open(dir.path(), &AccountId::new("B")).unwrap();
        for (stage, bytes) in [(&a, b"one"), (&b, b"two")] {
            stage.create(&file("key")).unwrap();
            stage.write_at("key", 0, bytes).unwrap();
            assert!(stage.create(&file("key")).is_err());
            assert_eq!(stage.read_at("key", 0, 3).unwrap(), bytes);
        }
        let json = b.path("key", "json");
        fs::copy(a.path("key", "json"), &json).unwrap();
        assert!(b.list().is_err());
        assert!(b.remove("key").is_err());
        assert_eq!(fs::read(b.path("key", "data")).unwrap(), b"two");
        assert_eq!(a.list().unwrap(), [file("key")]);
        let mut legacy: serde_json::Value =
            serde_json::from_slice(&fs::read(&json).unwrap()).unwrap();
        legacy.as_object_mut().unwrap().remove("account");
        fs::write(&json, serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(b.list().is_err());
        assert_eq!(fs::read(b.path("key", "data")).unwrap(), b"two");
    }

    #[test]
    fn staging_rejects_traversal_and_linked_data() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        for id in ["", "..", "../B", "B/", "/absolute"] {
            assert!(DiskStaging::open(dir.path(), &AccountId::new(id)).is_err());
        }
        symlink(outside.path(), dir.path().join("B")).unwrap();
        assert!(DiskStaging::open(dir.path(), &AccountId::new("B")).is_err());
        let a = DiskStaging::open(dir.path(), &AccountId::new("A")).unwrap();
        let sentinel = outside.path().join("sentinel");
        fs::write(&sentinel, b"protected").unwrap();
        symlink(&sentinel, a.path("k", "json.tmp")).unwrap();
        a.create(&file("k")).unwrap();
        let data = a.path("k", "data");
        fs::remove_file(&data).unwrap();
        symlink(&sentinel, &data).unwrap();
        assert!(a.list().is_err());
        assert!(a.write_at("k", 0, b"unsafe").is_err());
        fs::remove_file(&data).unwrap();
        fs::hard_link(&sentinel, &data).unwrap();
        assert!(a.set_len("k", 0).is_err());
        assert!(a.remove("k").is_err());
        assert_eq!(fs::read(&sentinel).unwrap(), b"protected");
    }
}

#[test]
fn one_mount_per_account() {
    let t = tempfile::tempdir().unwrap();
    let id = AccountId::new("a");
    let first = DiskStaging::open(t.path(), &id).unwrap();
    first.acquire_mount().unwrap();
    let second = DiskStaging::open(t.path(), &id).unwrap();
    assert!(second.acquire_mount().is_err());
    DiskStaging::open(t.path(), &AccountId::new("b"))
        .unwrap()
        .acquire_mount()
        .unwrap();
    drop(first);
    second.acquire_mount().unwrap();
}
