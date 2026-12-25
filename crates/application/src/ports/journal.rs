//! Durable evidence supplied by the local state adapter.
use super::{PortError, SyncedItem};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Change {
    Addition,
    Replacement,
    Deletion,
    Rename,
    Extension,
}

/// Distinct identities, across all accounts, including observations on the boundary.
pub fn mass_limit(history: &[(String, u8, u64)], now: u64) -> bool {
    use std::collections::BTreeSet;
    let mut groups: [BTreeSet<&str>; 5] = Default::default();
    for (key, kind, time) in history {
        let Some(age) = now.checked_sub(*time) else {
            return true;
        };
        if age <= 60 {
            groups[0].insert(key);
        }
        let rule = usize::from(*kind);
        if rule >= groups.len() {
            return true;
        }
        if age <= 30 && rule > 0 {
            groups[rule].insert(key);
            if *kind == Change::Extension as u8 {
                groups[Change::Rename as usize].insert(key);
            }
        }
    }
    groups
        .iter()
        .zip([200, 100, 50, 100, 30])
        .any(|(set, n)| set.len() >= n)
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
pub trait Journal: Send + Sync {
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
    fn observe(&self, account: &AccountId, changes: &[(String, Change)]) -> Result<(), PortError>;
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
    fn dispatch(&self, operation: &Operation) -> Result<(), PortError>;
    /// The local filesystem positively reported that the entry was kept intact.
    fn preserved(&self, op: &Operation) -> Result<(), PortError>;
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
impl Intent {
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

    pub async fn send<T>(
        self,
        journal: Option<&dyn Journal>,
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
        let operation = self.queue(journal)?;
        Self::execute(journal, operation, request, identify).await
    }

    pub(crate) fn queue(&self, journal: &dyn Journal) -> Result<Operation, PortError> {
        let kind = match self.action.as_str() {
            "stream-update" => Change::Replacement,
            "stream-trash" => Change::Deletion,
            "stream-move" | "stream-replace" => Change::Rename,
            _ => Change::Addition,
        };
        let key = self
            .item
            .as_ref()
            .map(|id| format!("id:{id}"))
            .or_else(|| self.stage.clone())
            .unwrap_or_else(|| format!("{:?}", self.path));
        let mut changes = vec![(key, kind)];
        if let Some(id) = &self.replacement {
            changes.push((format!("id:{id}"), Change::Deletion));
        }
        journal.observe(&self.account, &changes)?;
        journal.enqueue(self.clone())
    }

    pub(crate) async fn send_queued<T>(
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
            None => self.clone().send(journal, request, identify).await,
        }
    }

    pub(crate) async fn execute<T>(
        journal: &dyn Journal,
        operation: Operation,
        request: impl Future<Output = Result<T, PortError>> + Send,
        identify: impl FnOnce(&T) -> Result<DriveItemId, PortError> + Send,
    ) -> Result<T, PortError> {
        journal.dispatch(&operation)?;
        match request
            .await
            .and_then(|value| Ok((identify(&value)?, value)))
        {
            Ok((id, value)) => {
                if let Err(error) = journal.confirm(&operation, &id, &[]) {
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
