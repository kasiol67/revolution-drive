use std::future::Future;
use std::path::Path;
use std::time::SystemTime;

use super::PortError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalMetadata {
    pub device: u64,
    pub is_dir: bool,
    pub size: u64,
    pub modified: SystemTime,
    /// Survives renames and moves within a filesystem, which is how moved
    /// files are recognized.
    pub inode: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub metadata: LocalMetadata,
}

/// Content of a local file being uploaded.
pub trait FileReader: Send {
    fn patch_proof(&self) -> Option<&super::PatchProof> {
        None
    }
    /// Recheck a reviewed source after preflight and before sending a chunk.
    fn check_source(&self) -> Result<(), PortError> {
        Ok(())
    }
    fn stage_digest(&self) -> Option<&str> {
        None
    }
    fn stage_key(&self) -> Option<&str> {
        None
    }
    /// Fills `buf` as far as possible; returns 0 at the end of the file.
    fn read(&mut self, buf: &mut [u8]) -> impl Future<Output = Result<usize, PortError>> + Send;
}

/// A file being written. Its content only appears at the target path once
/// [`LocalFileSystem::commit`] succeeds; dropping it discards the content.
pub trait FileWriter: Send {
    /// Reserve all bytes on the verified device and prohibit extension.
    fn reserve_copy(
        &mut self,
        _permit: Box<dyn super::CopyCapacity>,
        _len: u64,
        _expected: Option<LocalMetadata>,
    ) -> Result<(), PortError> {
        Err(PortError::isolation())
    }
    /// Count accepted bytes independently of provider checksum availability.
    fn written(&self) -> u64;

    fn write(&mut self, chunk: &[u8]) -> impl Future<Output = Result<(), PortError>> + Send;

    /// MD5 of everything written so far, in lowercase hex (as Google Drive reports it).
    fn md5_hex(&self) -> String;
}

/// The transport only sees a FileWriter. Each chunk obtains its own local
/// grant after it arrives. No grant spans a remote read or a retry wait.
pub struct StagedWriter<'a, W> {
    inner: W,
    journal: Option<&'a dyn super::Journal>,
}
impl<W: FileWriter> StagedWriter<'_, W> {
    /// Take installation admission before the device lease. Reversing this
    /// order could make the capacity check wait for its own reservation.
    pub fn allocate(
        &mut self,
        capacity: impl FnOnce() -> Result<Box<dyn super::CopyCapacity>, PortError>,
        len: u64,
        expected: Option<LocalMetadata>,
    ) -> Result<(), PortError> {
        let _admission = self.journal.map(|j| j.begin_effect()).transpose()?;
        self.inner.reserve_copy(capacity()?, len, expected)
    }
}
impl<W: FileWriter> FileWriter for StagedWriter<'_, W> {
    fn written(&self) -> u64 {
        self.inner.written()
    }
    fn md5_hex(&self) -> String {
        self.inner.md5_hex()
    }
    async fn write(&mut self, chunk: &[u8]) -> Result<(), PortError> {
        let _admission = self.journal.map(|j| j.begin_effect()).transpose()?;
        self.inner.write(chunk).await
    }
}
/// The local side of the sync. Paths are absolute.
pub trait LocalFileSystem: Sync {
    /// Validate private, account-bound Stream metadata without starting a mount.
    fn inspect_stages(
        &self,
        _base: &Path,
        _account: &revolution_drive_domain::AccountId,
    ) -> Result<Vec<super::StagedFile>, PortError> {
        Err(PortError::isolation())
    }
    /// Reject a mounted account tree before any mirror traversal or cleanup.
    fn ensure_unmounted(&self, root: &Path) -> Result<(), PortError>;
    type Writer: FileWriter;
    type Reader: FileReader;

    /// Files and directories directly inside `path`. Symbolic links and names
    /// that are not valid UTF-8 are left out: they cannot be synced.
    fn list_dir(&self, path: &Path) -> Result<Vec<DirEntry>, PortError>;
    /// Fail when any entry that would travel with a rename cannot be surveyed.
    fn move_entries(&self, path: &Path) -> Result<Vec<DirEntry>, PortError> {
        self.list_dir(path)
    }

    fn open_read(
        &self,
        path: &Path,
    ) -> impl Future<Output = Result<Self::Reader, PortError>> + Send;

    /// `None` if nothing exists at the path.
    fn metadata(&self, path: &Path) -> Result<Option<LocalMetadata>, PortError>;

    fn create_dir_all(&self, path: &Path) -> Result<(), PortError>;

    /// Create only the leaf, rejecting an existing destination.
    fn create_new_dir(&self, path: &Path) -> Result<(), PortError>;

    fn begin_write(
        &self,
        path: &Path,
    ) -> impl Future<Output = Result<Self::Writer, PortError>> + Send;

    fn begin_staged<'j>(
        &self,
        path: &Path,
        journal: Option<&'j dyn super::Journal>,
    ) -> impl Future<Output = Result<StagedWriter<'j, Self::Writer>, PortError>> + Send {
        async move {
            let _admission = journal.map(|j| j.begin_effect()).transpose()?;
            Ok(StagedWriter {
                inner: self.begin_write(path).await?,
                journal,
            })
        }
    }

    fn publish_staged(
        &self,
        writer: StagedWriter<'_, Self::Writer>,
        modified: SystemTime,
        check: impl FnOnce() -> Result<Option<Box<dyn Send + Sync>>, PortError> + Send,
    ) -> impl Future<Output = Result<LocalMetadata, PortError>> + Send {
        self.publish_refreshed(writer, modified, std::future::ready(Ok(())), check)
    }

    /// Refresh the provider after the potentially slow scratch read and
    /// before the synchronous target and admission checks.
    fn publish_refreshed(
        &self,
        writer: StagedWriter<'_, Self::Writer>,
        modified: SystemTime,
        refresh: impl std::future::Future<Output = Result<(), PortError>> + Send,
        check: impl FnOnce() -> Result<Option<Box<dyn Send + Sync>>, PortError> + Send,
    ) -> impl Future<Output = Result<LocalMetadata, PortError>> + Send {
        self.finish_write(writer.inner, modified, writer.journal, refresh, check)
    }

    /// Moves the written content into place (replacing any file there) and
    /// sets its modification time.
    fn commit(
        &self,
        writer: Self::Writer,
        modified: SystemTime,
    ) -> impl Future<Output = Result<LocalMetadata, PortError>> + Send {
        self.commit_checked(writer, modified, || Ok(None))
    }

    /// Revalidate the original bytes and dispatch permission after all slow
    /// preparation, with no asynchronous gap between this check and rename.
    fn commit_checked(
        &self,
        writer: Self::Writer,
        modified: SystemTime,
        check: impl FnOnce() -> Result<Option<Box<dyn Send + Sync>>, PortError> + Send,
    ) -> impl Future<Output = Result<LocalMetadata, PortError>> + Send {
        self.finish_write(writer, modified, None, std::future::ready(Ok(())), check)
    }
    fn finish_write(
        &self,
        writer: Self::Writer,
        modified: SystemTime,
        journal: Option<&dyn super::Journal>,
        refresh: impl std::future::Future<Output = Result<(), PortError>> + Send,
        check: impl FnOnce() -> Result<Option<Box<dyn Send + Sync>>, PortError> + Send,
    ) -> impl Future<Output = Result<LocalMetadata, PortError>> + Send;

    /// Verify a local copy just before synchronous cleanup.
    fn cleanup_digest(&self, path: &Path) -> Result<String, PortError>;

    /// MD5 of an existing file, in lowercase hex.
    fn md5_hex(&self, path: &Path) -> impl Future<Output = Result<String, PortError>> + Send;

    /// Hash the same regular file revision that supplied the original evidence.
    fn sha256_hex(
        &self,
        path: &Path,
        expected: LocalMetadata,
    ) -> impl Future<Output = Result<String, PortError>> + Send {
        async move {
            use sha2::{Digest, Sha256};
            if expected.is_dir || expected.inode == 0 || self.metadata(path)? != Some(expected) {
                return Err(PortError::isolation());
            }
            let mut reader = self.open_read(path).await?;
            let mut sum = Sha256::new();
            let mut left = expected.size;
            let mut buf = vec![0; 65536];
            while left != 0 {
                let n = reader.read(&mut buf).await?;
                if n == 0 || n as u64 > left {
                    return Err(PortError::isolation());
                }
                sum.update(buf.get(..n).ok_or_else(PortError::isolation)?);
                left -= n as u64;
            }
            if reader.read(&mut buf).await? != 0 || self.metadata(path)? != Some(expected) {
                return Err(PortError::isolation());
            }
            Ok(format!("{:x}", sum.finalize()))
        }
    }

    /// Whether an existing file holds exactly `expected`.
    fn has_content(
        &self,
        path: &Path,
        expected: &[u8],
    ) -> impl Future<Output = Result<bool, PortError>> + Send;

    /// Fails if something already exists at `to`.
    fn rename(&self, from: &Path, to: &Path) -> Result<(), PortError>;

    /// Revalidate the claimed entry before removing it. Never unlink a replacement.
    fn remove_verified(
        &self,
        path: &Path,
        expected: &LocalMetadata,
        digest: Option<&str>,
    ) -> Result<bool, PortError>;

    /// Removes the directory only if it is empty. Returns whether it was removed.
    fn remove_dir_if_empty(&self, path: &Path) -> Result<bool, PortError>;
}

// A live file descriptor is mutable. Verify complete blocks against a
// preflight pass over the approved content before exposing any of their
// bytes to the provider, even if an edit preserves length and timestamps.
pub(crate) struct ReviewedSource<R, C> {
    pub(crate) inner: R,
    pub(crate) check: C,
    pub(crate) hashes: std::collections::VecDeque<[u8; 32]>,
    pub(crate) buffer: Vec<u8>,
    pub(crate) at: usize,
}
const REVIEW_BLOCK: usize = 1024 * 1024;
pub(crate) async fn reviewed_blocks(
    mut source: impl crate::ports::FileReader,
    size: u64,
    digest: &str,
) -> Result<std::collections::VecDeque<[u8; 32]>, PortError> {
    use sha2::{Digest, Sha256};
    let mut list = std::collections::VecDeque::new();
    let mut buffer = vec![0; REVIEW_BLOCK];
    use md5::Digest as _;
    let mut full = md5::Md5::new();
    let mut left = size;
    while left > 0 {
        let n = source.read(&mut buffer).await?;
        if n == 0 || n as u64 > left || (n < REVIEW_BLOCK && n as u64 != left) {
            return Err(PortError::isolation());
        }
        list.try_reserve(1).map_err(|_| PortError::isolation())?;
        list.push_back(Sha256::digest(&buffer[..n]).into());
        full.update(&buffer[..n]);
        left -= n as u64;
    }
    if source.read(&mut buffer).await? != 0
        || full
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            != digest
    {
        return Err(PortError::isolation());
    }
    Ok(list)
}
impl<R: crate::ports::FileReader, C: Fn() -> Result<(), PortError> + Send> crate::ports::FileReader
    for ReviewedSource<R, C>
{
    fn stage_digest(&self) -> Option<&str> {
        self.inner.stage_digest()
    }
    fn stage_key(&self) -> Option<&str> {
        self.inner.stage_key()
    }
    fn check_source(&self) -> Result<(), PortError> {
        self.inner.check_source()?;
        (self.check)()
    }
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, PortError> {
        use sha2::{Digest, Sha256};
        self.check_source()?;
        let mut copied = 0;
        while copied < buf.len() {
            if self.at == self.buffer.len() {
                let Some(expected) = self.hashes.pop_front() else {
                    break;
                };
                self.buffer.resize(REVIEW_BLOCK, 0);
                let read = self.inner.read(&mut self.buffer).await?;
                self.buffer.truncate(read);
                if read == 0 || <[u8; 32]>::from(Sha256::digest(&self.buffer)) != expected {
                    return Err(PortError::isolation());
                }
                self.at = 0;
            }
            let n = (buf.len() - copied).min(self.buffer.len() - self.at);
            buf[copied..copied + n].copy_from_slice(&self.buffer[self.at..self.at + n]);
            self.at += n;
            copied += n;
        }
        self.check_source()?;
        Ok(copied)
    }
}
