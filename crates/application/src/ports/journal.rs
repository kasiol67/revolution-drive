//! Durable evidence supplied by the local state adapter.
use super::{Change, MassFile, PortError, SyncedItem};
use revolution_drive_domain::{AccountId, DriveItemId};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Intent {
    /// Ordered Mirror ancestry, from the destination parent through
    /// the selected folder. Empty for other operations and legacy rows.
    pub route: Vec<DriveItemId>,
    /// Actual Mirror source. Historical operations can lack this evidence.
    pub source: Option<MirrorSource>,
    pub account: AccountId,
    pub drive: String,
    pub item: Option<DriveItemId>,
    pub parent: Option<DriveItemId>,
    pub replacement: Option<DriveItemId>,
    pub provider_name: Option<String>,
    pub action: String,
    pub path: PathBuf,
    pub revision: String,
    pub stage: Option<String>,
    pub digest: Option<String>,
    pub version: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operation {
    /// Reserved identity. It is never a confirmed mapping by itself.
    pub planned: Option<DriveItemId>,
    pub patch: Option<PatchProof>,
    pub id: String,
    pub intent: Intent,
    pub attempts: u32,
    pub phase: String,
}
/// Private evidence for one update. Never include the marker in UI or logs.
#[derive(Clone, PartialEq, Eq)]
pub struct PatchProof {
    pub route: Vec<DriveItemId>,
    pub marker: String,
    pub base: u64,
    pub attempt: u32,
    pub root: DriveItemId,
}
impl std::fmt::Debug for PatchProof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PatchProof(redacted)")
    }
}
#[derive(Debug)]
pub enum Mapping {
    Save(SyncedItem),
    Remove(DriveItemId),
}

/// Durable content conflicts are distinct from prompts for a fresh Trash
/// confirmation and from operations waiting for positive provider evidence.
#[derive(Clone, Debug)]
pub struct ConflictHold {
    pub item: Option<DriveItemId>,
    pub path: PathBuf,
    pub reason: String,
    pub inode: u64,
    pub digest: Option<String>,
}

impl ConflictHold {
    pub fn protects(&self, id: Option<&DriveItemId>, path: &std::path::Path) -> bool {
        id.is_some_and(|id| self.item.as_ref() == Some(id))
            || path.starts_with(&self.path)
            || self.path.starts_with(path)
    }
}

#[derive(Clone, Debug)]
pub struct Reviewed {
    pub id: DriveItemId,
    pub path: PathBuf,
    pub effect: String,
    pub evidence: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MirrorSource {
    pub device: u64,
    pub inode: u64,
    pub size: u64,
}

impl From<&super::LocalMetadata> for MirrorSource {
    fn from(file: &super::LocalMetadata) -> Self {
        Self {
            device: file.device,
            inode: file.inode,
            size: file.size,
        }
    }
}

impl Intent {
    pub fn matches_source(&self, saved: &SyncedItem, now: &super::LocalMetadata) -> bool {
        !now.is_dir
            && now.inode != 0
            && saved.local_inode != 0
            && self
                .source
                .map_or(now.inode == saved.local_inode, |bound| bound == now.into())
    }

    /// Only a creation with a recorded device may identify an unconfirmed
    /// provider echo with an already counted physical file.
    pub fn matches_creation(&self, now: &super::LocalMetadata) -> bool {
        self.action == "create"
            && !now.is_dir
            && self.local_source() == Some(now.inode)
            && self.source == Some(now.into())
    }

    /// Reopening a retry budget or acknowledging a write requires the
    /// exact queued revision, even though a touch adds no detector event.
    pub fn matches_creation_revision(&self, now: &super::LocalMetadata) -> bool {
        self.action == "create"
            && !now.is_dir
            && now.inode != 0
            && self.source.is_none_or(|s| s == now.into())
            && self.revision == format!("source:{}:{}:{:?}", now.inode, now.size, now.modified)
    }
    /// A late result must describe the same mapping as an ordinary receipt.
    pub fn matches_creation_mapping(&self, now: &super::LocalMetadata, next: &SyncedItem) -> bool {
        self.matches_creation_revision(now)
            && next.kind == super::SyncedKind::File
            && self.route.last() == Some(&next.selection)
            && self.path == next.path
            && self.digest == next.remote_md5
            && now.inode == next.local_inode
            && now.size == next.local_size
            && now.modified == next.local_modified
    }
    pub fn local_source(&self) -> Option<u64> {
        self.revision
            .strip_prefix("source:")?
            .split(':')
            .next()?
            .parse()
            .ok()
            .filter(|n| *n != 0)
    }
    pub fn mirror_transfer(&self) -> bool {
        self.stage.is_none() && matches!(self.action.as_str(), "create" | "update" | "mkdir")
    }
    pub fn is_upload(&self) -> bool {
        matches!(
            self.action.as_str(),
            "update" | "create" | "stream-update" | "stream-create"
        )
    }
}
impl Operation {
    pub fn budgeted(&self) -> bool {
        self.intent.is_upload() || self.planned.is_some()
    }
}
pub trait GenerationLease: Send {
    fn report(
        self: Box<Self>,
        failure: Option<super::UploadFailure>,
        project: bool,
    ) -> Result<(), PortError>;
}
/// Short device lease held only during native allocation. Do not retain
/// this lock across any await, network request or journal operation.
pub trait CopyCapacity: Send {
    fn device(&self) -> u64;
    fn track(self: Box<Self>, bytes: u64) -> Result<Box<dyn CopyBalance>, PortError>;
}
/// A live copy that needs a reservation until its bytes reach the filesystem.
pub trait CopyBalance: Send + Sync {
    fn recheck(&mut self, unwritten: u64) -> Result<(), PortError>;
}
/// Confirmed downloads and local move refreshes for this account's native documents.
/// Keyed by drive root, item and recorded digest. An ambiguous title is absent.
pub type ShortcutTitles = std::collections::BTreeMap<(String, DriveItemId, String), Option<String>>;

/// One binary Mirror read. Its receipt is never permission to publish
/// local bytes or to advance the operation journal.
pub struct DownloadAttempt<'a> {
    pub account: &'a AccountId,
    pub drive: &'a str,
    pub item: &'a revolution_drive_domain::DriveItem,
    pub path: &'a std::path::Path,
    pub prior: Option<String>,
    pub plan: Option<&'a crate::mass_changes::PlannedChange>,
    pub operation: Option<&'a str>,
    pub review: Option<&'a str>,
    pub displaced: bool,
}

pub trait DownloadReceipt: Send {
    /// A checked digest describes the staged response only. None means a
    /// positively invalid response. A dropped guard leaves an uncertain read.
    fn finish(self: Box<Self>, digest: Option<String>) -> Result<(), PortError>;
}

pub trait Journal: Send + Sync {
    fn begin_download(
        &self,
        attempt: DownloadAttempt<'_>,
    ) -> Result<Box<dyn DownloadReceipt + '_>, PortError>;
    /// Acquire immediately before a synchronous effect or first request
    /// poll. Release before awaiting any network response.
    fn begin_effect(&self) -> Result<Box<dyn Send + Sync>, PortError>;
    /// A transport can abandon a pending response. This does not imply
    /// the provider rejected or rolled back a request.
    fn stop_transfer(&self) -> bool {
        self.check().is_err()
    }
    /// A live session may consume only an existing write's shared budget.
    fn prepare_patch(
        &self,
        _op: &Operation,
        _root: &DriveItemId,
        _base: u64,
        _route: &[DriveItemId],
    ) -> Result<PatchProof, PortError> {
        Err(PortError::isolation())
    }
    fn sending(&self, _id: &DriveItemId) -> Result<Operation, PortError> {
        Err(PortError::isolation())
    }
    fn interrupted(&self, _op: &Operation, _minimum: u64) -> Result<u64, PortError> {
        Err(PortError::isolation())
    }
    fn probe_session(&self, _op: &Operation) -> Result<(), PortError> {
        Err(PortError::isolation())
    }
    fn folder_lease(&self, _owner: &AccountId) -> Result<Box<dyn Send + Sync>, PortError> {
        Err(PortError::isolation())
    }
    /// Consult the same shared generation schedule before provider preflight.
    /// A bound identity, a receipt or an existing update needs no new ID.
    fn allocation_ready(&self, _owner: &AccountId) -> Result<(), PortError> {
        Ok(())
    }
    fn parent_ready(&self, _owner: &AccountId, _parent: &DriveItemId) -> Result<(), PortError> {
        Ok(())
    }
    fn parent_result(
        &self,
        _owner: &AccountId,
        _parent: &DriveItemId,
        _failure: Option<super::UploadFailure>,
    ) -> Result<(), PortError> {
        Ok(())
    }
    fn check_request(&self, _owner: &AccountId) -> Result<(), PortError> {
        Ok(())
    }
    fn throttle(&self, _owner: &AccountId, _delay: u64, _project: bool) -> Result<(), PortError> {
        Ok(())
    }
    fn begin_generation(
        &self,
        _owner: &AccountId,
    ) -> Result<Option<Box<dyn GenerationLease>>, PortError> {
        Ok(None)
    }
    fn bind(&self, _op: &Operation, _id: &DriveItemId) -> Result<Operation, PortError> {
        Err(PortError::isolation())
    }
    fn finish_sync(&self) -> Result<(), PortError> {
        Ok(())
    }
    /// Only a new worker holding the same exclusive account or stage claim may
    /// retire the abandoned sending state. It cannot grant dispatch permission.
    fn abandoned(&self, op: &Operation) -> Result<(), PortError>;
    fn due(&self, op: &Operation) -> Result<bool, PortError>;
    /// Claims a read-only round. Never return an uncertain request to dispatch.
    fn verify_upload(&self, op: &Operation) -> Result<(), PortError>;
    /// Record the result of a GET already attempted before opening any
    /// update session. A denied admission never consumes a round.
    fn preflight_failed(
        &self,
        _op: &Operation,
        _failure: super::UploadFailure,
    ) -> Result<(), PortError> {
        Err(PortError::isolation())
    }
    fn upload_failed(&self, op: &Operation, failure: super::UploadFailure)
    -> Result<(), PortError>;

    fn reviewed(&self, _account: &AccountId) -> Result<Vec<Reviewed>, PortError> {
        Ok(vec![])
    }
    fn review_copy_confirmed(&self, _intent: &Intent) -> Result<bool, PortError> {
        Err(PortError::isolation())
    }
    fn copy_error(&self, _path: &std::path::Path, _bytes: u64, error: PortError) -> PortError {
        error
    }
    fn destination_capacity(
        &self,
        _path: &std::path::Path,
        _bytes: u64,
    ) -> Result<Box<dyn CopyCapacity>, PortError> {
        Err(PortError::isolation())
    }
    fn displaced_capacity(&self, _bytes: u64) -> Result<Box<dyn CopyCapacity>, PortError> {
        Err(PortError::isolation())
    }
    fn displaced(
        &self,
        owner: &AccountId,
        row: &Reviewed,
        bytes: u64,
        digest: &str,
    ) -> Result<PathBuf, PortError> {
        self.prepare_displaced(owner, row, bytes, digest, None)
            .map(|p| p.0)
    }
    fn prepare_displaced(
        &self,
        _owner: &AccountId,
        _row: &Reviewed,
        _bytes: u64,
        _digest: &str,
        _follow: Option<(&std::path::Path, u64)>,
    ) -> Result<(PathBuf, bool), PortError> {
        Err(PortError::isolation())
    }

    fn unresolved(&self, account: &AccountId) -> Result<Vec<ConflictHold>, PortError>;
    fn mirror_titles(
        &self,
        account: &AccountId,
    ) -> Result<crate::mass_changes::MirrorTitles, PortError>;
    fn shortcut_titles(&self, account: &AccountId) -> Result<ShortcutTitles, PortError>;
    fn observe(&self, account: &AccountId, changes: &[(MassFile, Change)])
    -> Result<(), PortError>;
    /// Require positive evidence that this account has no synchronization history.
    fn initial_population(&self, account: &AccountId) -> Result<bool, PortError>;
    /// Evaluate every available Mirror plan at one instant before dispatch.
    fn observe_mirror(
        &self,
        batches: &[&crate::mass_changes::MirrorBatch],
    ) -> Result<Vec<crate::mass_changes::Waiting>, PortError>;
    /// Remaining delay of the nearest step that was held on the last scan.
    fn mirror_wait(&self, account: &AccountId) -> Result<Option<std::time::Duration>, PortError>;
    /// Confirmation and removal of a Stream stage use different stores.
    fn completed_stage(
        &self,
        _owner: &AccountId,
        _key: &str,
    ) -> Result<Option<Operation>, PortError> {
        Ok(None)
    }
    fn pending(&self, account: &AccountId) -> Result<Vec<Operation>, PortError>;
    /// Queue the exact intent before any transfer. Replanning cannot replace an uncertain attempt.
    fn enqueue(&self, intent: Intent) -> Result<Operation, PortError>;
    /// Bind exactly the discovery supplied by this planner invocation.
    /// The binding is evidence only and does not authorize dispatch.
    fn enqueue_observed(
        &self,
        intent: Intent,
        _drive: &str,
        _plan: &crate::mass_changes::PlannedChange,
    ) -> Result<Operation, PortError> {
        self.enqueue(intent)
    }
    fn dispatch(&self, operation: &Operation) -> Result<(), PortError>;
    /// The local filesystem positively reported that the entry was kept intact.
    fn preserved(&self, op: &Operation) -> Result<(), PortError>;
    /// A final Mirror guard rejected a provider request or local publication
    /// before the mutation began. It cannot settle an earlier possible effect.
    fn refused_request(&self, operation: &Operation, refusal: &PortError) -> Result<(), PortError>;
    fn uncertain(&self, operation: &Operation) -> Result<(), PortError>;
    /// Only for a proven pre-dispatch failure.
    fn defer(&self, operation: &Operation) -> Result<(), PortError>;
    /// Open deletion prompts whose saved coordinates still match the exact mapping.
    fn deletion_prompts(&self, account: &AccountId) -> Result<Vec<DriveItemId>, PortError>;
    /// A returned tree is byte-verified and has not changed its mapped identities.
    fn returned(
        &self,
        account: &AccountId,
        root: &SyncedItem,
        manifest: &str,
    ) -> Result<(), PortError>;
    /// Record a byte-verified local reappearance without dispatching a transfer.
    fn adopt(
        &self,
        account: &AccountId,
        prior: &SyncedItem,
        current: &SyncedItem,
        digest: &str,
    ) -> Result<(), PortError>;
    fn confirm(
        &self,
        operation: &Operation,
        result: &DriveItemId,
        mappings: &[Mapping],
    ) -> Result<(), PortError> {
        self.confirm_observed(operation, result, mappings, None)
    }
    fn confirm_provider(
        &self,
        operation: &Operation,
        item: &revolution_drive_domain::DriveItem,
    ) -> Result<(), PortError> {
        self.confirm(operation, &item.id, &[])
    }
    /// Include the verified local creation identity only when available.
    fn confirm_observed(
        &self,
        operation: &Operation,
        result: &DriveItemId,
        mappings: &[Mapping],
        local: Option<&super::LocalMetadata>,
    ) -> Result<(), PortError>;
    fn conflict(
        &self,
        account: &AccountId,
        item: Option<&DriveItemId>,
        path: &std::path::Path,
        reason: &str,
        revision: &str,
    ) -> Result<(), PortError>;
    fn check(&self) -> Result<(), PortError>;
}

/// Stream uses stable Drive IDs as coordinates. A staging key is independent of the visible name.
pub(crate) trait ProviderReply {
    fn item(&self) -> Option<&revolution_drive_domain::DriveItem>;
}
impl ProviderReply for revolution_drive_domain::DriveItem {
    fn item(&self) -> Option<&revolution_drive_domain::DriveItem> {
        Some(self)
    }
}
impl ProviderReply for () {
    fn item(&self) -> Option<&revolution_drive_domain::DriveItem> {
        None
    }
}

impl Intent {
    /// Keep a fixed-size commitment to both kind and content. For example
    /// the digest of a binary file alone does not bind its length.
    pub(crate) fn version_commitment(item: &revolution_drive_domain::DriveItem) -> String {
        use sha2::{Digest, Sha256};
        let revision = crate::streaming::staged_version(item);
        let bytes = format!("{:?}/{revision}", item.kind);
        format!("/moved-1/{:x}", Sha256::digest(bytes.as_bytes()))
    }
    pub(crate) fn bind_move_version(&mut self, item: &revolution_drive_domain::DriveItem) {
        self.revision.push_str(&Self::version_commitment(item));
    }
    pub fn accepts_move_version(&self, item: &revolution_drive_domain::DriveItem) -> bool {
        super::revision_evidence(item) && self.revision.ends_with(&Self::version_commitment(item))
    }
    pub fn provider(
        account: &AccountId,
        action: &str,
        id: Option<&DriveItemId>,
        parent: Option<&DriveItemId>,
        name: &str,
    ) -> Self {
        let coordinate = parent.or(id).map_or("", DriveItemId::as_str);
        Self {
            route: Vec::new(),
            source: None,
            account: account.clone(),
            action: action.into(),
            item: id.cloned(),
            parent: parent.cloned(),
            replacement: None,
            provider_name: (!name.is_empty()).then(|| name.to_owned()),
            drive: coordinate.to_owned(),
            path: if name.is_empty()
                && let Some(item) = id
            {
                PathBuf::from("provider-item").join(item.as_str())
            } else {
                PathBuf::from("provider").join(coordinate).join(name)
            },
            revision: String::new(),
            stage: None,
            digest: None,
            version: None,
        }
    }

    /// Stream folder intents use the digest field for the sorted membership
    /// manifest. IDs are opaque and must not contain record delimiters.
    pub(crate) fn reserve_tree(&mut self, ids: &[DriveItemId]) -> Result<(), PortError> {
        if ids.is_empty()
            || ids
                .iter()
                .any(|id| id.as_str().is_empty() || id.as_str().contains(['\n', '\r', '\0']))
        {
            return Err(PortError::isolation());
        }
        self.digest = Some(format!(
            "tree\n{}",
            ids.iter()
                .map(DriveItemId::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        ));
        Ok(())
    }

    pub(crate) async fn send<T: ProviderReply>(
        self,
        journal: Option<&dyn Journal>,
        changes: &[(MassFile, Change)],
        request: impl Future<Output = Result<T, PortError>> + Send,
        identify: impl FnOnce(&T) -> Result<DriveItemId, PortError> + Send,
    ) -> Result<T, PortError> {
        let Some(journal) = journal else {
            let result = request.await?;
            let id = identify(&result)?;
            if id.as_str().is_empty() || self.item.as_ref().is_some_and(|expected| *expected != id)
            {
                return Err(PortError::isolation());
            }
            return Ok(result);
        };
        let operation = self.queue(journal, changes)?;
        Self::execute(journal, operation, request, identify).await
    }

    pub(crate) fn queue(
        &self,
        journal: &dyn Journal,
        changes: &[(MassFile, Change)],
    ) -> Result<Operation, PortError> {
        let plan = crate::mass_changes::PlannedChange::intent(self);
        let mut batch: Vec<_> = changes
            .iter()
            .cloned()
            .map(|(mut file, kind)| {
                if file.folder.is_none() {
                    file.folder = plan.parent.clone();
                }
                (file, kind)
            })
            .collect();
        let plan = std::sync::Arc::new(plan.with_members(&batch));
        for (file, _) in &mut batch {
            file.plan = Some(plan.clone());
        }
        journal.observe(&self.account, &batch)?;
        if let Some(root) = plan.origin.as_deref() {
            journal.enqueue_observed(self.clone(), root, &plan)
        } else if !batch.is_empty() {
            Err(PortError::isolation())
        } else {
            journal.enqueue(self.clone())
        }
    }

    pub(crate) async fn send_queued<T: ProviderReply>(
        &self,
        journal: Option<&dyn Journal>,
        queued: Option<Operation>,
        request: impl Future<Output = Result<T, PortError>> + Send,
        identify: impl FnOnce(&T) -> Result<DriveItemId, PortError> + Send,
    ) -> Result<T, PortError> {
        match queued {
            Some(op) => {
                Self::execute(
                    journal.ok_or_else(PortError::isolation)?,
                    op,
                    request,
                    identify,
                )
                .await
            }
            None if journal.is_none() => self.clone().send(None, &[], request, identify).await,
            None => Err(PortError::isolation()),
        }
    }

    pub(crate) async fn execute<T: ProviderReply>(
        journal: &dyn Journal,
        operation: Operation,
        request: impl Future<Output = Result<T, PortError>> + Send,
        identify: impl FnOnce(&T) -> Result<DriveItemId, PortError> + Send,
    ) -> Result<T, PortError> {
        journal.dispatch(&operation)?;
        // A claim is not permission to start a later transport.
        journal.check()?;
        match request
            .await
            .and_then(|value| Ok((identify(&value)?, value)))
        {
            Ok((id, value)) => {
                let confirmed = match value.item() {
                    Some(item) if item.id == id => journal.confirm_provider(&operation, item),
                    Some(_) => Err(PortError::isolation()),
                    None => journal.confirm(&operation, &id, &[]),
                };
                if let Err(error) = confirmed {
                    journal.uncertain(&operation)?;
                    return Err(error);
                }
                Ok(value)
            }
            Err(error) => {
                if operation.budgeted() {
                    journal.upload_failed(&operation, error.upload_failure())?
                } else {
                    journal.uncertain(&operation)?
                }
                Err(error)
            }
        }
    }
}
