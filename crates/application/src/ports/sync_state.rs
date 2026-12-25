use std::path::PathBuf;
use std::time::SystemTime;

use revolution_drive_domain::{AccountId, DriveItemId};

use super::PortError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncedKind {
    Folder,
    File,
    GoogleDoc,
}

/// What was true of an item when it was last synced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedItem {
    pub id: DriveItemId,
    /// Selected folder this item was synced under. Tells "removed from
    /// Drive" apart from "folder deselected" when the item disappears.
    pub selection: DriveItemId,
    /// Relative to the account folder.
    pub path: PathBuf,
    pub kind: SyncedKind,
    pub remote_modified: SystemTime,
    pub remote_md5: Option<String>,
    /// Size and modification time of the local copy right after syncing. If
    /// either differs now, the user changed the file locally.
    pub local_size: u64,
    pub local_modified: SystemTime,
    pub local_inode: u64,
}

/// Remembers the state of synced items, per account.
pub trait SyncStateStore: Sync {
    fn journal(&self) -> Option<&dyn super::Journal>;
    /// Re-entry after filtering requires a fresh two-sided observation.
    fn filtered(&self, _account: &AccountId) -> Result<Vec<DriveItemId>, PortError> {
        Ok(Vec::new())
    }
    fn filter_boundary(
        &self,
        _account: &AccountId,
        _item: &SyncedItem,
        _filtered: bool,
    ) -> Result<(), PortError> {
        Ok(())
    }
    fn check_cleanup(&self, account: &AccountId) -> Result<(), PortError> {
        if let Some(journal) = self.journal() {
            journal.check()?;
            if !journal.pending(account)?.is_empty()
                || !journal.deletion_prompts(account)?.is_empty()
            {
                return Err(PortError::isolation());
            }
        }
        Ok(())
    }
    /// Held while an account is being synced; released on drop.
    type Lock: Send;

    /// Exclusive right to change an account's synced files and state, across
    /// processes. `None` if someone else holds it.
    fn try_lock(&self, account: &AccountId) -> Result<Option<Self::Lock>, PortError>;

    /// Position in Drive's change feed up to which the account is synced.
    fn cursor(&self, account: &AccountId) -> Result<Option<String>, PortError>;

    fn set_cursor(&self, account: &AccountId, cursor: &str) -> Result<(), PortError>;

    fn items(&self, account: &AccountId) -> Result<Vec<SyncedItem>, PortError>;

    fn upsert(&self, account: &AccountId, item: &SyncedItem) -> Result<(), PortError>;

    fn remove(&self, account: &AccountId, item: &DriveItemId) -> Result<(), PortError>;
}

impl SyncedItem {
    /// Canonical evidence for one Trash request, including every saved descendant.
    /// Recompute in the write transaction to reject stale or partial removals.
    pub fn trash_manifest<'a>(
        &self,
        items: impl Iterator<Item = &'a SyncedItem>,
    ) -> (String, Vec<DriveItemId>) {
        let mut rows: Vec<_> = items
            .filter(|row| row.path.starts_with(&self.path))
            .map(|row| (row.id.clone(), row.revision()))
            .collect();
        rows.sort_unstable();
        let evidence = format!("{rows:?}");
        (evidence, rows.into_iter().map(|(id, _)| id).collect())
    }

    /// Stable local and remote evidence captured at planning and checked inside acknowledgement.
    pub fn revision(&self) -> String {
        format!(
            "{:?}:{:?}:{:?}:{:?}:{:?}:{}:{:?}:{}",
            self.selection,
            self.path,
            self.kind,
            self.remote_modified,
            self.remote_md5,
            self.local_size,
            self.local_modified,
            self.local_inode
        )
    }
}
