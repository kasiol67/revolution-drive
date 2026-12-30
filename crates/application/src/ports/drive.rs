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
        planned: Option<&'a DriveItemId>,
        demand: usize,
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

/// Resolve the live parent chain. Never use a display name to select a root.
pub async fn creation_root(
    drive: &impl DriveService,
    token: &AccessToken,
    parent: &DriveItemId,
) -> Result<Drive, PortError> {
    creation_route(drive, token, parent, &[]).await
}
/// Add permission is independent of permission to edit the directory.
/// Check it for creation receipts only, never for a PATCH of an existing file.
pub async fn receipt_route(
    drive: &impl DriveService,
    token: &AccessToken,
    parent: &DriveItemId,
    expected: &[DriveItemId],
) -> Result<Drive, PortError> {
    checked_route(drive, token, parent, expected, Route::Receipt, &|_| true).await
}

/// Verify every selected ancestor, even when both the old and new
/// locations share one Drive root.
pub async fn creation_route(
    drive: &impl DriveService,
    token: &AccessToken,
    parent: &DriveItemId,
    expected: &[DriveItemId],
) -> Result<Drive, PortError> {
    checked_route(drive, token, parent, expected, Route::Creation, &|_| true).await
}

enum Route {
    Creation,
    Receipt,
    Observation,
}

/// Mirror has a projected name for each folder in the selected path.
pub(crate) async fn mirror_route(
    drive: &impl DriveService,
    token: &AccessToken,
    parent: &DriveItemId,
    expected: &[DriveItemId],
    creation: bool,
    matches: &(dyn Fn(&DriveItem) -> bool + Sync),
) -> Result<Drive, PortError> {
    let purpose = if creation {
        Route::Creation
    } else {
        Route::Observation
    };
    checked_route(drive, token, parent, expected, purpose, matches).await
}

/// Identify the source drive without treating a parent ID as a drive or
/// requiring permission to add a child. This read never authorizes a write.
pub(crate) async fn observation_root<D: DriveService + ?Sized>(
    drive: &D,
    token: &AccessToken,
    parent: &DriveItemId,
) -> Result<DriveItemId, PortError> {
    Ok(
        checked_route(drive, token, parent, &[], Route::Observation, &|_| true)
            .await?
            .root,
    )
}

async fn checked_route<D: DriveService + ?Sized>(
    drive: &D,
    token: &AccessToken,
    parent: &DriveItemId,
    expected: &[DriveItemId],
    purpose: Route,
    matches: &(dyn Fn(&DriveItem) -> bool + Sync),
) -> Result<Drive, PortError> {
    // Folder exclusions apply even when temporary files are permitted.
    // The same ID can acquire a protected name during a resumable upload.
    let policy = revolution_drive_domain::local_name::TemporaryFiles::default();
    let mut seen = std::collections::HashSet::new();
    let mut id = parent.clone();
    for depth in 0..256 {
        if expected.get(depth).is_some_and(|want| want != &id) {
            return Err(PortError::route_changed());
        }
        if id.as_str().is_empty() || !seen.insert(id.clone()) {
            return Err(PortError::isolation());
        }
        let folder = if depth == 0 && matches!(purpose, Route::Receipt) {
            drive.creation_parent(token, &id).await?
        } else {
            drive.item(token, &id).await?
        };
        token.check_mirror_item(&folder)?;
        if depth < expected.len() && folder.id == id && !matches(&folder) {
            return Err(PortError::route_changed());
        }
        if folder.id != id
            || folder.kind != revolution_drive_domain::ItemKind::Folder
            || !policy.permits_provider(&folder.name, &folder.kind)
            || (!matches!(purpose, Route::Observation)
                && id == *parent
                && !folder.capabilities.edit)
        {
            return Err(PortError::isolation());
        }
        if folder.parents.is_empty() {
            if depth + 1 < expected.len() {
                return Err(PortError::route_changed());
            }
            let root = drive.drive_root(token, &id).await?;
            if matches!(&root.kind, revolution_drive_domain::DriveKind::Shared{name} if !policy.permits_provider(name, &folder.kind))
                || root.root != id
            {
                return Err(PortError::isolation());
            }
            return Ok(root);
        }
        let [ancestor] = folder.parents.as_slice() else {
            return Err(PortError::isolation());
        };
        id = ancestor.clone();
    }
    Err(PortError::isolation())
}

pub(crate) struct CheckedBody<'a, R> {
    pub bytes: &'a mut R,
    pub proof: Option<super::PatchProof>,
}
impl<R: FileReader> FileReader for CheckedBody<'_, R> {
    fn patch_proof(&self) -> Option<&super::PatchProof> {
        self.proof.as_ref()
    }
    fn check_source(&self) -> Result<(), PortError> {
        self.bytes.check_source()
    }
    fn stage_key(&self) -> Option<&str> {
        self.bytes.stage_key()
    }
    fn stage_digest(&self) -> Option<&str> {
        self.bytes.stage_digest()
    }
    async fn read(&mut self, out: &mut [u8]) -> Result<usize, PortError> {
        self.bytes.read(out).await
    }
}
impl UploadTarget<'_> {
    pub(crate) async fn prepare(
        self,
        drive: &impl DriveService,
        token: &AccessToken,
        journal: Option<&dyn super::Journal>,
        owner: &revolution_drive_domain::AccountId,
        route: &[DriveItemId],
        matches: &(dyn Fn(&DriveItem) -> bool + Sync),
    ) -> Result<Option<super::PatchProof>, PortError> {
        let (Self::Existing(..), Some(journal)) = (self, journal) else {
            return Ok(None);
        };
        let (observed, root, base) = self.read_update(drive, token, route, matches).await?;
        self.check_existing(&observed)?;
        self.bind_update(drive, token, (journal, owner), route, matches, (root, base))
            .await
    }

    /// The provider read is independent of the queue claim. Mirror must
    /// be able to replan a rename before charging its first write.
    pub(crate) async fn read_update(
        self,
        drive: &impl DriveService,
        token: &AccessToken,
        route: &[DriveItemId],
        matches: &(dyn Fn(&DriveItem) -> bool + Sync),
    ) -> Result<(DriveItem, Drive, u64), PortError> {
        let Self::Existing(prior, _) = self else {
            return Err(PortError::isolation());
        };
        let [parent] = prior.parents.as_slice() else {
            return Err(PortError::isolation());
        };
        let root = mirror_route(drive, token, parent, route, true, matches).await?;
        let (observed, base) = drive.update_base(token, &prior.id, &root).await?;
        Ok((observed, root, base))
    }

    pub(crate) async fn bind_update(
        self,
        drive: &impl DriveService,
        token: &AccessToken,
        (journal, owner): (&dyn super::Journal, &revolution_drive_domain::AccountId),
        route: &[DriveItemId],
        matches: &(dyn Fn(&DriveItem) -> bool + Sync),
        (root, base): (Drive, u64),
    ) -> Result<Option<super::PatchProof>, PortError> {
        let Self::Existing(prior, reviewed) = self else {
            return Err(PortError::isolation());
        };
        let [parent] = prior.parents.as_slice() else {
            return Err(PortError::isolation());
        };
        if reviewed.is_some_and(|(r, v)| *r != root || v != base) {
            return Err(PortError::isolation());
        }
        let op = journal.sending(&prior.id)?;
        if &op.intent.account != owner
            || op.intent.parent.as_ref() != Some(parent)
            || op.intent.provider_name.as_ref() != Some(&prior.name)
        {
            return Err(PortError::isolation());
        }
        if op.intent.action == "update"
            && (route.is_empty()
                || mirror_route(drive, token, parent, route, true, matches)
                    .await?
                    .root
                    != root.root)
        {
            return Err(PortError::isolation());
        }
        journal
            .prepare_patch(&op, &root.root, base, route)
            .map(Some)
    }
}

/// A denied destination must not consume an ID, a write round or all
/// sibling requests. Keep the parent schedule separate from account quota.
pub(crate) async fn check_destination(
    drive: &impl DriveService,
    journal: &dyn super::Journal,
    owner: &revolution_drive_domain::AccountId,
    token: &AccessToken,
    parent: &DriveItemId,
) -> Result<(), PortError> {
    journal.check_request(owner)?;
    journal.parent_ready(owner, parent)?;
    let result = drive.check_add_children(token, parent).await;
    // The response disproved the old plan. It did not deny permission
    // and cannot clear or consume an independent retry budget.
    if result.as_ref().is_err_and(|e| e.is_route_changed()) {
        return result;
    }
    journal.parent_result(
        owner,
        parent,
        result.as_ref().err().map(PortError::upload_failure),
    )?;
    result
}
/// Google Drive API.
pub trait DriveService: Sync {
    fn journal(&self) -> Option<&dyn super::Journal> {
        None
    }
    /// Distinct from editing the parent folder itself. Providers with
    /// separate child permissions must supply the live capability here.
    fn check_add_children(
        &self,
        _token: &AccessToken,
        _parent: &DriveItemId,
    ) -> impl Future<Output = Result<(), PortError>> + Send {
        async { Ok(()) }
    }
    /// Use the same observation for permissions and ancestry when the
    /// provider exposes them in one response.
    fn creation_parent(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send {
        async {
            self.check_add_children(token, parent).await?;
            self.item(token, parent).await
        }
    }
    fn creation_revision(&self) -> Result<i64, PortError> {
        Ok(0)
    }
    fn publish_recovered(
        &self,
        _observed: i64,
        _token: &AccessToken,
        _item: &DriveItem,
    ) -> impl Future<Output = Result<(), PortError>> + Send {
        async { Ok(()) }
    }
    fn verify_folder(
        &self,
        _token: &AccessToken,
        _op: &super::Operation,
    ) -> impl Future<Output = Result<(), PortError>> + Send {
        async { Err(PortError::isolation()) }
    }
    fn update_base(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        root: &Drive,
    ) -> impl Future<Output = Result<(DriveItem, u64), PortError>> + Send {
        async move {
            let (item, v) = self.recovery_item(token, id, root).await?;
            Ok((item, v.filter(|v| *v > 0).ok_or_else(PortError::isolation)?))
        }
    }
    fn verified_patch(
        &self,
        _token: &AccessToken,
        _proof: &super::PatchProof,
        _item: &DriveItem,
        _sha256: &str,
    ) -> impl Future<Output = Result<bool, PortError>> + Send {
        async { Ok(false) }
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

    /// Resolve exactly one observed top-level folder with a live read.
    /// Full drive enumeration is reserved for inventory and discovery.
    fn drive_root(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
    ) -> impl Future<Output = Result<Drive, PortError>> + Send;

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

    /// Confirm provider checksums for an attempted binary upload. Providers
    /// exposing additional checksums must compare them on this same response.
    fn recovery_binary(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        root: &Drive,
        _sha256: &str,
    ) -> impl Future<Output = Result<(DriveItem, Option<u64>), PortError>> + Send {
        self.recovery_item(token, id, root)
    }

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

    fn generate_ids(
        &self,
        _token: &AccessToken,
        _count: usize,
    ) -> impl Future<Output = Result<Vec<DriveItemId>, PortError>> + Send {
        async { Err(PortError::isolation()) }
    }

    fn create_folder(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
        name: &str,
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send {
        self.create_reserved_folder(token, parent, name, None, &|| Ok(()))
    }

    /// Share the visible Stream backlog when the adapter owns the
    /// persistent bindings. Other callers have no queue to draw from.
    fn create_queued_folder(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
        name: &str,
        _demand: usize,
        guard: &(dyn Fn() -> Result<(), PortError> + Sync),
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send {
        self.create_reserved_folder(token, parent, name, None, guard)
    }

    fn create_reserved_folder(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
        name: &str,
        planned: Option<&DriveItemId>,
        guard: &(dyn Fn() -> Result<(), PortError> + Sync),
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
        self.move_protected(token, item, from, to, name, &|| Ok(()))
    }

    fn move_protected(
        &self,
        token: &AccessToken,
        item: &DriveItem,
        from: &DriveItemId,
        to: &DriveItemId,
        name: &str,
        guard: &(dyn Fn() -> Result<(), PortError> + Sync),
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send {
        async move {
            if !revision_evidence(item)
                || !item.parents.contains(from)
                || self
                    .item(token, &item.id)
                    .await
                    .map_err(PortError::before_mutation)?
                    != *item
            {
                return Err(PortError::isolation().before_mutation());
            }
            self.move_checked(token, &item.id, from, to, name, guard)
                .await
        }
    }

    fn move_checked(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        from: &DriveItemId,
        to: &DriveItemId,
        name: &str,
        guard: &(dyn Fn() -> Result<(), PortError> + Sync),
    ) -> impl Future<Output = Result<DriveItem, PortError>> + Send {
        async move {
            guard().map_err(PortError::before_mutation)?;
            self.move_item(token, id, from, to, name).await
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
            self.trash_checked(token, &item.id, &|| guard(&entries))
                .await
        }
    }
    fn trash_checked(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        guard: &(dyn Fn() -> Result<(), PortError> + Sync),
    ) -> impl Future<Output = Result<(), PortError>> + Send {
        async move {
            guard().map_err(PortError::before_mutation)?;
            self.trash(token, id).await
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
    if !root.capabilities.trash
        || !revision_evidence(root)
        || root.parents.as_slice() != std::slice::from_ref(parent)
        || drive.item(token, &root.id).await? != *root
    {
        return Err(PortError::isolation());
    }
    verified_members(drive, token, root, scope).await
}

/// Membership evidence only. Permission and disposition stay with the caller.
pub(crate) async fn verified_members<D: DriveService + ?Sized>(
    drive: &D,
    token: &AccessToken,
    root: &DriveItem,
    scope: TrashScope,
) -> Result<Vec<DriveItem>, PortError> {
    use revolution_drive_domain::ItemKind;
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
    intent.bind_move_version(original);
    let request = async {
        if drive.trash_entry(token, id).await? != *expected {
            return Err(PortError::isolation());
        }
        if let Some(journal) = journal {
            journal.check()?;
        }
        drive.restore(token, id).await
    };
    let mut changes = Vec::new();
    if journal.is_some() && original.kind != revolution_drive_domain::ItemKind::Folder {
        let root = observation_root(drive, token, parent).await?;
        changes.push((
            super::MassFile::item(root.as_str(), id)?,
            super::Change::Addition,
        ));
    }
    intent
        .send(journal, &changes, request, |item| {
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
