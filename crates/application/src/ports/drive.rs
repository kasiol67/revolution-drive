use std::collections::HashMap;
use std::future::Future;

use revolution_drive_domain::{Account, Drive, DriveItem, DriveItemId, StorageQuota, TrashedItem};

use std::time::SystemTime;

use super::{AccessToken, FileReader, FileWriter, PortError};

/// Only an explicit move to Trash can include a nonempty directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrashScope {
    Entry,
    Tree,
}

/// The mount holds these identities through the final provider mutation.
pub type TrashCheck<'a> = dyn Fn(&[DriveItem]) -> Result<(), PortError> + Sync + 'a;

/// Account details as reported by Google Drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveAccountInfo {
    pub account: Account,
    pub quota: StorageQuota,
}

/// Result of reading Drive's change feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changes {
    /// Whether anything changed since the given cursor (always true without one).
    pub any: bool,
    /// Where to continue reading next time.
    pub cursor: String,
}

/// One entry of Drive's change feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemChange {
    /// Created or changed: how it is now.
    Changed(DriveItem),
    /// Trashed, deleted, or no longer accessible. What was in a trashed
    /// folder is `Changed` instead (unchanged, under that folder), so a
    /// restored folder comes back with its content.
    Removed(DriveItemId),
}

/// What changed since a change feed position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedItems {
    pub changes: Vec<ItemChange>,
    /// A shared drive was added, renamed or removed.
    pub drives_changed: bool,
    /// Where to continue reading next time.
    pub cursor: String,
}

/// Where uploaded content goes.
#[derive(Debug, Clone, Copy)]
pub enum UploadTarget<'a> {
    New {
        parent: &'a DriveItemId,
        name: &'a str,
    },
    /// The exact provider revision selected for replacement, including its identity.
    /// Reviewed updates also bind the drive and monotonic version through
    /// the provider adapter's final pre-session read.
    Existing(&'a DriveItem, Option<(&'a Drive, u64)>),
}

impl UploadTarget<'_> {
    /// Keep a reviewed update bound to its provider coordinates across
    /// resumable session creation and every content request.
    pub async fn check_reviewed(
        self,
        drive: &impl DriveService,
        token: &AccessToken,
    ) -> Result<(), PortError> {
        if let Self::Existing(prior, Some((root, expected))) = self {
            let (fresh, current) = drive.recovery_item(token, &prior.id, root).await?;
            if current != Some(expected) {
                return Err(PortError::isolation());
            }
            self.check_existing(&fresh)?;
        }
        Ok(())
    }
    /// Compare the last provider read before opening an update session.
    pub fn check_existing(self, observed: &DriveItem) -> Result<(), PortError> {
        let Self::Existing(expected, _) = self else {
            return Err(PortError::isolation());
        };
        if expected != observed
            || !revision_evidence(expected)
            || !expected.capabilities.edit
            || expected.parents.len() != 1
            || expected.parents[0].as_str().is_empty()
            || !matches!(
                expected.kind,
                revolution_drive_domain::ItemKind::File { .. }
            )
        {
            return Err(PortError::isolation());
        }
        Ok(())
    }
}

/// Google Drive API.
pub trait DriveService: Sync {
    fn journal(&self) -> Option<&dyn super::Journal> {
        None
    }
    fn account_info(
        &self,
        token: &AccessToken,
    ) -> impl Future<Output = Result<DriveAccountInfo, PortError>> + Send;

    /// My Drive first, then the shared drives the account can access.
    fn drives(
        &self,
        token: &AccessToken,
    ) -> impl Future<Output = Result<Vec<Drive>, PortError>> + Send;

    /// Bypass the projection before changing a shared drive name binding.
    fn fresh_drives(
        &self,
        token: &AccessToken,
    ) -> impl Future<Output = Result<Vec<Drive>, PortError>> + Send {
        self.drives(token)
    }

    /// The folder's children if known without asking Drive (e.g. from an
    /// index); then no access token is needed, so they show offline too.
    fn known_children(&self, _folder: &DriveItemId) -> Option<Vec<DriveItem>> {
        None
    }

    /// The drives, if known without asking Drive, as `known_children`.
    fn known_drives(&self) -> Option<Vec<Drive>> {
        None
    }

    /// Local names recorded for items in `folder`, where there is an index
    /// (see `DriveIndex::local_names`).
    fn local_names(
        &self,
        _folder: &DriveItemId,
    ) -> Result<HashMap<DriveItemId, String>, PortError> {
        Ok(HashMap::new())
    }

    /// Records them, where there is an index (see `DriveIndex::set_local_names`).
    fn set_local_names(
        &self,
        _folder: &DriveItemId,
        _expected: &HashMap<DriveItemId, String>,
        _names: &HashMap<DriveItemId, String>,
    ) -> Result<(), PortError> {
        Ok(())
    }

    /// Items directly inside a folder, excluding trashed ones.
    /// Read all pages directly from the provider, including non-displayable children.
    fn fresh_children(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> impl Future<Output = Result<Vec<DriveItem>, PortError>> + Send {
        self.children(token, folder)
    }

    fn children(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> impl Future<Output = Result<Vec<DriveItem>, PortError>> + Send;

    fn item(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send;

    /// Positive membership and a provider revision for a recovery inventory.
    /// Adapters without a version counter still compare the entire item.
    fn recovery_item(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        _root: &Drive,
    ) -> impl Future<Output = Result<(DriveItem, Option<u64>), PortError>> + Send {
        async move { self.item(token, id).await.map(|item| (item, None)) }
    }

    /// Reads the change feed from `cursor`, or just gets the current position
    /// when there is no cursor yet.
    fn changes_since(
        &self,
        token: &AccessToken,
        cursor: Option<&str>,
    ) -> impl Future<Output = Result<Changes, PortError>> + Send;

    /// What changed since `cursor` (from `changes_since`), item by item.
    fn changed_items(
        &self,
        token: &AccessToken,
        cursor: &str,
    ) -> impl Future<Output = Result<ChangedItems, PortError>> + Send;

    /// Every item in a drive, at any depth, excluding trashed ones. For My
    /// Drive it may include items shared with the user that are elsewhere.
    fn items_in(
        &self,
        token: &AccessToken,
        drive: &Drive,
    ) -> impl Future<Output = Result<Vec<DriveItem>, PortError>> + Send;

    /// Streams a file's content into `out`.
    fn download<W: FileWriter>(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        out: &mut W,
    ) -> impl Future<Output = Result<(), PortError>> + Send;

    fn create_folder(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
        name: &str,
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send;

    /// Uploads `size` bytes from `content`; Drive records `modified` as the
    /// file's modification time.
    fn upload<R: FileReader>(
        &self,
        token: &AccessToken,
        target: UploadTarget<'_>,
        size: u64,
        modified: SystemTime,
        content: &mut R,
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send;

    /// Moves an item from one folder to another and/or renames it.
    fn move_item(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        from: &DriveItemId,
        to: &DriveItemId,
        name: &str,
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send;

    /// Check the exact source again immediately before dispatch.
    fn move_observed(
        &self,
        token: &AccessToken,
        item: &DriveItem,
        from: &DriveItemId,
        to: &DriveItemId,
        name: &str,
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send {
        async move {
            if !revision_evidence(item)
                || !item.parents.contains(from)
                || self.item(token, &item.id).await? != *item
            {
                return Err(PortError::isolation());
            }
            self.move_item(token, &item.id, from, to, name).await
        }
    }

    /// An admitted replacement still needs fresh provider evidence for both IDs.
    /// Any partial result is for reconciliation, never an instruction to repeat Trash.
    fn replace_observed(
        &self,
        token: &AccessToken,
        source: &DriveItem,
        from: &DriveItemId,
        to: &DriveItemId,
        name: &str,
        target: &DriveItem,
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send {
        async move {
            use revolution_drive_domain::ItemKind;
            let folder = source.kind == ItemKind::Folder;
            if source.id == target.id
                || !revision_evidence(source)
                || !revision_evidence(target)
                || !source.capabilities.edit
                || !target.capabilities.trash
                || source.parents.as_slice() != std::slice::from_ref(from)
                || target.parents.as_slice() != std::slice::from_ref(to)
                || folder != (target.kind == ItemKind::Folder)
                || name.is_empty()
                || name.contains('/')
                || target.name != name
            {
                return Err(PortError::isolation());
            }
            if folder {
                let mut ancestor = to.clone();
                let mut seen = std::collections::HashSet::new();
                loop {
                    if ancestor == source.id
                        || ancestor == target.id
                        || !seen.insert(ancestor.clone())
                    {
                        return Err(PortError::isolation());
                    }
                    if &ancestor == from {
                        break;
                    }
                    let dir = self.item(token, &ancestor).await?;
                    if dir.id != ancestor || dir.kind != ItemKind::Folder {
                        return Err(PortError::isolation());
                    }
                    match dir.parents.as_slice() {
                        [] => break,
                        [parent] => ancestor = parent.clone(),
                        _ => return Err(PortError::isolation()),
                    }
                }
            }
            let listing = self.fresh_children(token, to).await?;
            if !listing.contains(target)
                || listing
                    .iter()
                    .any(|entry| entry.name == name && entry.id != target.id)
                || (folder && !self.fresh_children(token, &target.id).await?.is_empty())
                || self.item(token, &source.id).await? != *source
            {
                return Err(PortError::isolation());
            }
            if let Some(journal) = self.journal() {
                journal.check()?;
            }
            self.trash_observed(token, target, to, TrashScope::Entry)
                .await?;
            if let Some(journal) = self.journal() {
                journal.check()?;
            }
            let moved = self.move_observed(token, source, from, to, name).await?;
            if moved.id != source.id
                || moved.parents.as_slice() != std::slice::from_ref(to)
                || moved.name != name
                || !same_move_content(source, &moved)
            {
                return Err(PortError::isolation());
            }
            Ok(moved)
        }
    }

    /// Moves an item to the trash, from which it can be restored for 30 days.
    /// Revolution Drive never deletes anything permanently.
    fn trash(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
    ) -> impl Future<Output = Result<(), PortError>> + Send;

    /// Require the identity and metadata originally shown at the specific parent.
    fn trash_observed(
        &self,
        token: &AccessToken,
        item: &DriveItem,
        parent: &DriveItemId,
        scope: TrashScope,
    ) -> impl Future<Output = Result<(), PortError>> + Send {
        self.trash_protected(token, item, parent, scope, &|_| Ok(()))
    }

    fn trash_protected(
        &self,
        token: &AccessToken,
        item: &DriveItem,
        parent: &DriveItemId,
        scope: TrashScope,
        guard: &TrashCheck<'_>,
    ) -> impl Future<Output = Result<(), PortError>> + Send {
        async move {
            let entries = verified_trash(self, token, item, parent, scope).await?;
            guard(&entries)?;
            self.trash(token, &item.id).await
        }
    }

    /// Items the user trashed themselves; what was inside a trashed folder
    /// is not listed separately (restoring the folder brings it back).
    fn trashed_items(
        &self,
        token: &AccessToken,
    ) -> impl Future<Output = Result<Vec<TrashedItem>, PortError>> + Send;

    fn trash_entry(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
    ) -> impl Future<Output = Result<TrashedItem, PortError>> + Send {
        async move {
            let mut matching = self
                .trashed_items(token)
                .await?
                .into_iter()
                .filter(|entry| entry.item.id == *id);
            let selected = matching.next().ok_or_else(PortError::isolation)?;
            if matching.next().is_some()
                || !revision_evidence(&selected.item)
                || selected.item.parents.len() != 1
            {
                return Err(PortError::isolation());
            }
            Ok(selected)
        }
    }

    fn restore_observed(
        &self,
        token: &AccessToken,
        account: &revolution_drive_domain::AccountId,
        entry: &TrashedItem,
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send {
        restore_checked(self, self.journal(), token, account, entry)
    }

    /// Takes an item (and everything inside it) out of the trash, back where it was.
    fn restore(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send;

    /// Up to `len` bytes of a file's content from `offset`; fewer at the end.
    fn download_range(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        offset: u64,
        len: u64,
    ) -> impl Future<Output = Result<Vec<u8>, PortError>> + Send;
}

/// A stable URL, folder kind or file size cannot prove a revision by itself.
pub(crate) fn same_move_content(before: &DriveItem, after: &DriveItem) -> bool {
    before.kind == after.kind
        && (matches!(&before.kind,revolution_drive_domain::ItemKind::File{md5:Some(hash),..} if !hash.is_empty())
            || (before.modified != SystemTime::UNIX_EPOCH && before.modified == after.modified))
}

pub(crate) fn revision_evidence(item: &DriveItem) -> bool {
    !item.id.as_str().is_empty()
        && (matches!(&item.kind,revolution_drive_domain::ItemKind::File{md5:Some(hash),..} if !hash.is_empty())
            || item.modified > SystemTime::UNIX_EPOCH)
}

// Desktop Trash can include folders which have never been opened in Stream.
// Inspect unfiltered listings, including children hidden by the projection.
pub(crate) async fn verified_trash<D: DriveService + ?Sized>(
    drive: &D,
    token: &AccessToken,
    root: &DriveItem,
    parent: &DriveItemId,
    scope: TrashScope,
) -> Result<Vec<DriveItem>, PortError> {
    use revolution_drive_domain::ItemKind;
    if !root.capabilities.trash
        || !revision_evidence(root)
        || root.parents.as_slice() != std::slice::from_ref(parent)
        || drive.item(token, &root.id).await? != *root
    {
        return Err(PortError::isolation());
    }
    if root.kind != ItemKind::Folder {
        return Ok(vec![root.clone()]);
    }
    let mut previous = None;
    for _ in 0..2 {
        let mut entries = HashMap::from([(root.id.clone(), root.clone())]);
        let mut folders = vec![root.id.clone()];
        while let Some(parent) = folders.pop() {
            for child in drive.fresh_children(token, &parent).await? {
                if scope == TrashScope::Entry
                    || !revision_evidence(&child)
                    || child.parents.as_slice() != std::slice::from_ref(&parent)
                    || entries.contains_key(&child.id)
                {
                    return Err(PortError::isolation());
                }
                if child.kind == ItemKind::Folder {
                    folders.push(child.id.clone());
                }
                entries.insert(child.id.clone(), child);
            }
        }
        if previous.as_ref().is_some_and(|earlier| *earlier != entries) {
            return Err(PortError::isolation());
        }
        previous = Some(entries);
    }
    if drive.item(token, &root.id).await? != *root {
        return Err(PortError::isolation());
    }
    let mut entries: Vec<_> = previous
        .ok_or_else(PortError::isolation)?
        .into_values()
        .collect();
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(entries)
}

/// One journal owner even when the Stream projection wraps the provider.
pub(crate) async fn restore_checked<D: DriveService + ?Sized>(
    drive: &D,
    journal: Option<&dyn super::Journal>,
    token: &AccessToken,
    account: &revolution_drive_domain::AccountId,
    expected: &TrashedItem,
) -> Result<DriveItem, PortError> {
    let original = &expected.item;
    let id = &original.id;
    let [parent] = original.parents.as_slice() else {
        return Err(PortError::isolation());
    };
    if parent.as_str().is_empty()
        || !revision_evidence(original)
        || drive.trash_entry(token, id).await? != *expected
    {
        return Err(PortError::isolation());
    }
    let mut intent = super::Intent::provider(account, "restore", Some(id), Some(parent), "");
    intent.provider_name = Some(original.name.clone());
    let kind = match &original.kind {
        revolution_drive_domain::ItemKind::File { size, md5 } => {
            intent.digest = md5.clone().filter(|s| !s.is_empty());
            format!("file:{size}")
        }
        revolution_drive_domain::ItemKind::GoogleDoc { .. } => "document".to_owned(),
        revolution_drive_domain::ItemKind::Folder => "folder".to_owned(),
        revolution_drive_domain::ItemKind::Shortcut => "shortcut".to_owned(),
        revolution_drive_domain::ItemKind::NotDownloadable => "unavailable".to_owned(),
    };
    intent.revision = format!("{kind}:{:?}:{:?}", original.modified, expected.trashed_at);
    let request = async {
        if drive.trash_entry(token, id).await? != *expected {
            return Err(PortError::isolation());
        }
        if let Some(journal) = journal {
            journal.check()?;
        }
        drive.restore(token, id).await
    };
    intent
        .send(journal, request, |item| {
            if item.id != *id
                || item.parents != original.parents
                || item.name != original.name
                || !same_move_content(original, item)
            {
                return Err(PortError::isolation());
            }
            Ok(item.id.clone())
        })
        .await
}
