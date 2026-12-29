//! Safe removal of local copies, shared by sync and deselection so both
//! follow the same rule: only what is exactly as last synced is removed.

use std::path::Path;

use crate::ports::{LocalFileSystem, LocalMetadata, PortError, SyncedItem, SyncedKind};

pub(crate) enum Removal {
    Removed,
    /// Changed since the last sync; left in place.
    KeptChanged,
    /// A folder that still holds files that were not removed.
    KeptNotEmpty,
    Absent,
}

pub(crate) fn remove_local_copy<F: LocalFileSystem>(
    fs: &F,
    path: &Path,
    synced: &SyncedItem,
    journal: Option<&dyn crate::ports::Journal>,
) -> Result<Removal, PortError> {
    Ok(match (synced.kind, fs.metadata(path)?) {
        (_, None) => Removal::Absent,
        (_, Some(meta))
            if synced.local_inode == 0
                || meta.inode != synced.local_inode
                || meta.is_dir != (synced.kind == SyncedKind::Folder) =>
        {
            Removal::KeptChanged
        }
        (SyncedKind::Folder, Some(meta)) => {
            let _admission = journal.map(|j| j.begin_effect()).transpose()?;
            if fs.remove_verified(path, &meta, None)? {
                Removal::Removed
            } else {
                Removal::KeptNotEmpty
            }
        }
        (_, Some(meta)) if unchanged(synced, &meta) => {
            let Some(expected) = synced.remote_md5.as_ref() else {
                return Ok(Removal::KeptChanged);
            };
            if fs.cleanup_digest(path)? != *expected
                || !fs
                    .metadata(path)?
                    .is_some_and(|latest| unchanged(synced, &latest) && latest.inode == meta.inode)
            {
                return Ok(Removal::KeptChanged);
            }
            let _admission = journal.map(|j| j.begin_effect()).transpose()?;
            if fs.remove_verified(path, &meta, Some(expected))? {
                Removal::Removed
            } else {
                Removal::KeptChanged
            }
        }
        (_, Some(_)) => Removal::KeptChanged,
    })
}

/// Whether the local copy is still exactly what was written at the last sync.
pub(crate) fn unchanged(synced: &SyncedItem, local: &LocalMetadata) -> bool {
    !local.is_dir && local.size == synced.local_size && local.modified == synced.local_modified
}
