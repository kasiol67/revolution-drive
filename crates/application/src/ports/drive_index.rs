use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use revolution_drive_domain::{AccountId, Drive, DriveItem, DriveItemId};

use super::{ItemChange, PortError};

/// Where an account's index stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexStatus {
    /// Change feed position the index is up to date with.
    pub cursor: String,
    /// When the whole Drive was last listed into it.
    pub built: SystemTime,
}

/// A local copy of the metadata of every item in an account's Drive (no
/// content), so its folders can be listed without asking Drive. Kept up to
/// date from Drive's change feed and by what this computer changes there.
pub trait DriveIndex: Sync {
    fn journal(&self) -> Option<&dyn super::Journal>;
    /// Capture before the provider request. A newer event can remove even an unseen ID.
    fn feed_revision(&self) -> Result<i64, PortError>;
    /// Publish only if the projection is still absent or already identical.
    fn publish_creation(
        &self,
        account: &AccountId,
        item: &DriveItem,
        observed: i64,
    ) -> Result<(), PortError>;
    /// Identities already observed before dispatching a create.
    fn known_ids(
        &self,
        account: &AccountId,
    ) -> Result<std::collections::HashSet<DriveItemId>, PortError>;
    /// A concurrent feed event may have arrived before the creation receipt.
    fn projected(
        &self,
        account: &AccountId,
        id: &DriveItemId,
    ) -> Result<Option<DriveItem>, PortError>;
    /// `None` until the whole Drive was listed into it once.
    fn status(&self, account: &AccountId) -> Result<Option<IndexStatus>, PortError>;

    /// Replaces everything known about the account.
    fn rebuild(
        &self,
        account: &AccountId,
        drives: &[Drive],
        items: &[DriveItem],
        cursor: &str,
        built: SystemTime,
    ) -> Result<(), PortError>;

    /// Records changed and removed items, and the feed position reached
    /// (`None` for changes made here, ahead of the feed). Returns the folders
    /// whose content changed: old and new parents of what changed.
    fn apply(
        &self,
        account: &AccountId,
        changes: &[ItemChange],
        cursor: Option<&str>,
    ) -> Result<Vec<DriveItemId>, PortError> {
        self.apply_batch(account, changes, cursor, None)
    }

    /// The drive roots, ordered changes and cursor belong to the same feed batch.
    fn apply_batch(
        &self,
        account: &AccountId,
        changes: &[ItemChange],
        cursor: Option<&str>,
        drives: Option<&[Drive]>,
    ) -> Result<Vec<DriveItemId>, PortError>;

    /// My Drive first, then shared drives, as `DriveService::drives`.
    fn drives(&self, account: &AccountId) -> Result<Vec<Drive>, PortError>;

    fn children(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
    ) -> Result<Vec<DriveItem>, PortError>;

    /// The local names recorded for items in `folder` (see `set_local_names`).
    fn local_names(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
    ) -> Result<HashMap<DriveItemId, String>, PortError>;

    /// Store the full assignment, including plain names. Reject stale listings
    /// so an older reader cannot replace a newer naming decision.
    fn compare_local_names(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
        expected: &HashMap<DriveItemId, String>,
        names: &HashMap<DriveItemId, String>,
    ) -> Result<(), PortError>;

    /// Replace the current assignments if there is no intervening writer.
    fn set_local_names(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
        names: &HashMap<DriveItemId, String>,
    ) -> Result<(), PortError> {
        self.compare_local_names(account, folder, &self.local_names(account, folder)?, names)
    }

    /// Deletes the account's index (when the account is removed).
    fn forget(&self, account: &AccountId) -> Result<(), PortError>;
}

impl<T: DriveIndex + Send> DriveIndex for Arc<T> {
    fn feed_revision(&self) -> Result<i64, PortError> {
        (**self).feed_revision()
    }
    fn publish_creation(
        &self,
        account: &AccountId,
        item: &DriveItem,
        observed: i64,
    ) -> Result<(), PortError> {
        (**self).publish_creation(account, item, observed)
    }
    fn journal(&self) -> Option<&dyn super::Journal> {
        (**self).journal()
    }
    fn status(&self, account: &AccountId) -> Result<Option<IndexStatus>, PortError> {
        (**self).status(account)
    }
    fn known_ids(
        &self,
        account: &AccountId,
    ) -> Result<std::collections::HashSet<DriveItemId>, PortError> {
        (**self).known_ids(account)
    }
    fn projected(
        &self,
        account: &AccountId,
        id: &DriveItemId,
    ) -> Result<Option<DriveItem>, PortError> {
        (**self).projected(account, id)
    }

    fn rebuild(
        &self,
        account: &AccountId,
        drives: &[Drive],
        items: &[DriveItem],
        cursor: &str,
        built: SystemTime,
    ) -> Result<(), PortError> {
        (**self).rebuild(account, drives, items, cursor, built)
    }

    fn apply_batch(
        &self,
        account: &AccountId,
        changes: &[ItemChange],
        cursor: Option<&str>,
        drives: Option<&[Drive]>,
    ) -> Result<Vec<DriveItemId>, PortError> {
        (**self).apply_batch(account, changes, cursor, drives)
    }

    fn drives(&self, account: &AccountId) -> Result<Vec<Drive>, PortError> {
        (**self).drives(account)
    }

    fn children(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
    ) -> Result<Vec<DriveItem>, PortError> {
        (**self).children(account, folder)
    }

    fn local_names(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
    ) -> Result<HashMap<DriveItemId, String>, PortError> {
        (**self).local_names(account, folder)
    }

    fn compare_local_names(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
        expected: &HashMap<DriveItemId, String>,
        names: &HashMap<DriveItemId, String>,
    ) -> Result<(), PortError> {
        (**self).compare_local_names(account, folder, expected, names)
    }

    fn forget(&self, account: &AccountId) -> Result<(), PortError> {
        (**self).forget(account)
    }
}
