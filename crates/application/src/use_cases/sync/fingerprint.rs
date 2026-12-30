//! Logical version, physical bytes and the last confirmed mapping.
use super::*;
use crate::ports::{LocalMetadata, SyncedKind};
use revolution_drive_domain::{DriveItem, local_name::google_doc_shortcut};
use std::path::Path;
pub(super) fn shortcut_digest(name: &str, url: &str) -> String {
    use md5::{Digest, Md5};
    use revolution_drive_domain::local_name::google_doc_shortcut;
    let bytes = google_doc_shortcut(name, url);
    Md5::digest(bytes.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A title can change without a new provider timestamp, even when both
/// titles project to the same numbered, escaped or truncated local name.
pub(super) fn shortcut_refresh(saved: &SyncedItem, item: &DriveItem) -> Option<String> {
    let ItemKind::GoogleDoc { url } = &item.kind else {
        return None;
    };
    let digest = shortcut_digest(&item.name, url);
    (saved.remote_md5.as_ref() != Some(&digest) || remote_changed(saved, item)).then_some(digest)
}

pub(super) fn remote_changed(synced: &SyncedItem, item: &DriveItem) -> bool {
    match &item.kind {
        ItemKind::File { md5: Some(md5), .. } if !md5.is_empty() => {
            synced.remote_md5.as_ref() != Some(md5)
        }
        ItemKind::File { size, .. } => {
            *size != synced.local_size || synced.remote_modified != item.modified
        }
        _ => synced.remote_modified != item.modified,
    }
}

pub(super) async fn same_content(
    fs: &impl LocalFileSystem,
    item: &DriveItem,
    path: &Path,
) -> Result<bool, AppError> {
    Ok(match &item.kind {
        ItemKind::File { md5: Some(md5), .. } => {
            fs.md5_hex(path).await.map_err(AppError::Storage)? == *md5
        }
        // Shortcuts have a deterministic local representation.
        ItemKind::GoogleDoc { url } => {
            let shortcut = google_doc_shortcut(&item.name, url);
            fs.has_content(path, shortcut.as_bytes())
                .await
                .map_err(AppError::Storage)?
        }
        _ => false,
    })
}

pub(super) fn baseline(
    item: &DriveItem,
    selection: &DriveItemId,
    path: &Path,
    local: &LocalMetadata,
) -> SyncedItem {
    SyncedItem {
        id: item.id.clone(),
        selection: selection.clone(),
        path: path.to_owned(),
        kind: match item.kind {
            ItemKind::Folder => SyncedKind::Folder,
            ItemKind::GoogleDoc { .. } => SyncedKind::GoogleDoc,
            _ => SyncedKind::File,
        },
        remote_modified: item.modified,
        remote_md5: match &item.kind {
            ItemKind::File { md5, .. } => md5.clone().filter(|value| !value.is_empty()),
            // Derive the baseline from the generator, never from an editable path.
            ItemKind::GoogleDoc { url } => Some(shortcut_digest(&item.name, url)),
            _ => None,
        },
        local_size: if local.is_dir { 0 } else { local.size },
        local_modified: if local.is_dir {
            item.modified
        } else {
            local.modified
        },
        local_inode: local.inode,
    }
}

pub(super) fn saved_trash_evidence(saved: &SyncedItem) -> bool {
    saved.local_inode != 0
        && (saved.remote_modified > std::time::UNIX_EPOCH
            || (saved.kind == SyncedKind::File
                && saved
                    .remote_md5
                    .as_ref()
                    .is_some_and(|digest| !digest.is_empty())))
}

pub(super) fn trash_revision(saved: &SyncedItem, item: &DriveItem) -> bool {
    if item.id != saved.id
        || !saved_trash_evidence(saved)
        || !crate::ports::revision_evidence(item)
        || item.parents.len() != 1
        || saved.remote_modified != item.modified
    {
        return false;
    }
    match &item.kind {
        ItemKind::File { size, md5 } => {
            saved.kind == SyncedKind::File
                && saved.local_size == *size
                && saved.remote_md5.as_ref() == md5.as_ref().filter(|s| !s.is_empty())
        }
        ItemKind::Folder => saved.kind == SyncedKind::Folder,
        ItemKind::GoogleDoc { .. } => {
            saved.kind == SyncedKind::GoogleDoc && shortcut_refresh(saved, item).is_none()
        }
        _ => false,
    }
}
