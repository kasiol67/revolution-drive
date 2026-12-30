//! Writing through the streaming tree.
//!
//! Rules, the same as two-way sync's:
//! - Written content goes to the staging area first and stays there until it
//!   is in Drive; a failed upload is retried later, also after a restart.
//! - If the file changed in Drive since editing began, the edit is uploaded
//!   as a conflict copy next to it instead of overwriting.
//! - Deleting requires Trash permission. A denial leaves the item in place.
//! - Filtered stages stay local. Renaming one over an eligible file
//!   uploads its content as a new version of that file.
//! - A file uploads once at a time, and so does each Drive file. What
//!   happens to it meanwhile (deleting, renaming, saving over it) is applied
//!   when that upload ends.

use std::time::{Instant, SystemTime};

use revolution_drive_domain::local_name::{
    Eligibility, TemporaryFiles, conflict_copy_name, drive_name,
};
use revolution_drive_domain::{DriveItem, DriveItemId, ItemKind};

use super::{
    Content, Entry, Node, NodeId, Staging, StreamError, StreamState, StreamingDrive, content_of,
    version_of,
};
use crate::AppError;
use crate::ports::{
    AccessToken, Authenticator, BlockCache, BlockKey, CredentialStore, DriveService, FileReader,
    PortError, SettingsRepository, StagedFile, StagedTarget, StagingArea, UploadTarget,
};

/// What uploading a staged file did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UploadOutcome {
    /// Name of the conflict copy created because the file had changed in Drive.
    pub conflict_copy: Option<String>,
}

/// Reads a staged file for uploading.
struct StagedReader<'a, G> {
    expected: &'a StagedFile,
    permitted: &'a (dyn Fn() -> bool + Sync),
    state: &'a StreamState,
    generation: u64,
    staging: &'a G,
    key: String,
    offset: u64,
    stamp: Option<(i64, i64)>,
    digest: Option<String>,
}

impl<G: StagingArea> FileReader for StagedReader<'_, G> {
    fn check_source(&self) -> Result<(), PortError> {
        if !(self.permitted)()
            || self.staging.change_time(&self.key)? != self.stamp
            || self.state.table().staged.get(&self.key).is_none_or(|s| {
                s.file.editing || &s.file != self.expected || s.generation != self.generation
            })
        {
            return Err(PortError::isolation());
        }
        Ok(())
    }
    fn stage_digest(&self) -> Option<&str> {
        self.digest.as_deref()
    }
    fn stage_key(&self) -> Option<&str> {
        Some(&self.key)
    }
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, PortError> {
        self.check_source()?;
        let table = self.state.table();
        if table
            .staged
            .get(&self.key)
            .is_none_or(|s| s.file.editing || s.generation != self.generation)
        {
            return Err(PortError::isolation());
        }
        let data = self.staging.read_at(&self.key, self.offset, buf.len())?;
        buf[..data.len()].copy_from_slice(&data);
        self.offset += data.len() as u64;
        Ok(data.len())
    }
}

/// A staged file's content as sent to Drive, not recorded yet.
struct Sent {
    token: AccessToken,
    item: DriveItem,
    /// Parent and name of the file the upload created, if it created one.
    created: Option<(DriveItemId, String)>,
    /// The original file, when the upload became a conflict copy of it.
    current: Option<DriveItem>,
    len: u64,
}

/// Marks a staged file as uploading until dropped (see `claim_upload`).
struct UploadClaim<'a> {
    state: &'a StreamState,
    key: String,
}

/// Do not hold a table mutex across a provider await. Reservation release
/// also runs when the request is cancelled.
pub(super) struct Retiring<'a> {
    state: &'a StreamState,
    members: std::sync::Mutex<Vec<DriveItemId>>,
}
impl<'a> Retiring<'a> {
    fn new(state: &'a StreamState) -> Self {
        Self {
            state,
            members: std::sync::Mutex::new(Vec::new()),
        }
    }
    fn withdraw(&self) {
        let mut table = self.state.table();
        if let Ok(ids) = self.members.lock() {
            table.withdraw(&ids);
        }
    }

    fn reserve(
        &self,
        ids: &[DriveItemId],
        staging: &impl StagingArea,
        clean: Option<&str>,
    ) -> Result<(), PortError> {
        let mut table = self.state.table();
        let affected = |file: &StagedFile| {
            file.expected_parent
                .as_ref()
                .is_some_and(|p| ids.binary_search(p).is_ok())
                || match &file.target {
                    StagedTarget::Existing { id, .. } => {
                        ids.binary_search(id).is_ok() || file.expected_parent.is_none()
                    }
                    StagedTarget::New { parent } => ids.binary_search(parent).is_ok(),
                }
        };
        if ids.iter().any(|id| table.retiring.contains(id))
            || table.staged.iter().any(|(key, s)| {
                !table.read_only_stages.contains(key)
                    && affected(&s.file)
                    && (clean != Some(key.as_str())
                        || s.dirty()
                        || s.file.pending
                        || s.file.editing
                        || table.uploading.contains_key(key))
            })
            || staging.list()?.iter().any(affected)
        {
            return Err(PortError::isolation());
        }
        let mut members = self.members.lock().map_err(|_| PortError::isolation())?;
        members.extend_from_slice(ids);
        table.retiring.extend(ids.iter().cloned());
        Ok(())
    }
}
impl Drop for Retiring<'_> {
    fn drop(&mut self) {
        if let Ok(mut table) = self.state.table.lock()
            && let Ok(ids) = self.members.get_mut()
        {
            for id in ids {
                table.retiring.remove(id);
            }
        }
    }
}

impl Drop for UploadClaim<'_> {
    fn drop(&mut self) {
        // Not `table()`: a lock poisoned by a panic must not panic again here.
        if let Ok(mut table) = self.state.table.lock() {
            table.uploading.remove(&self.key);
        }
    }
}

impl<A, C, D, K, S, G> StreamingDrive<'_, A, C, D, K, S, G>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
    K: BlockCache,
    S: SettingsRepository,
    G: StagingArea,
{
    pub(super) fn policy(&self) -> Result<TemporaryFiles, AppError> {
        self.settings
            .load()
            .map(|s| s.temporary)
            .map_err(AppError::Storage)
    }
    // A provider name may have a different persistent numbered projection.
    // Recheck both the assignment and any name already shown by this mount.
    pub(super) fn assigned_permitted(
        &self,
        policy: &TemporaryFiles,
        id: &DriveItemId,
        parent: &DriveItemId,
        folder: bool,
    ) -> Result<bool, PortError> {
        if self
            .drive
            .local_names(parent)?
            .get(id)
            .is_some_and(|name| !policy.permits(name, folder))
        {
            return Ok(false);
        }
        let table = self.state.table();
        Ok(table.observed.iter().all(|(node, item)| {
            item.id != *id
                || !item.parents.contains(parent)
                || table
                    .shown
                    .get(node)
                    .is_none_or(|name| policy.permits(name, folder))
        }))
    }

    // A surviving handle or a stage recovered before the first listing
    // can outlive a provider rename. Require a single permitted chain to
    // a known Drive root before any new transfer or remote mutation.
    pub(super) async fn check_folders(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> Result<(), AppError> {
        let policy = self.policy()?;
        let mut id = folder.clone();
        let mut seen = std::collections::HashSet::new();
        let denied = || AppError::Storage(PortError::isolation());
        while seen.len() < 256 && seen.insert(id.clone()) {
            let item = self.drive.item(token, &id).await.map_err(AppError::Drive)?;
            if item.id != id
                || item.kind != ItemKind::Folder
                || !policy.permits_provider(&item.name, &item.kind)
            {
                return Err(denied());
            }
            match item.parents.as_slice() {
                [] => {
                    let root = self
                        .drive
                        .drive_root(token, &id)
                        .await
                        .map_err(AppError::Drive)?;
                    if root.root != id {
                        return Err(denied());
                    }
                    if let revolution_drive_domain::DriveKind::Shared { name } = &root.kind
                        && (!policy.permits_provider(name, &item.kind)
                            || !self
                                .assigned_permitted(
                                    &policy,
                                    &id,
                                    &DriveItemId::new(super::SHARED_DRIVES_NAMES),
                                    true,
                                )
                                .map_err(AppError::Storage)?)
                    {
                        return Err(denied());
                    }
                    return Ok(());
                }
                [parent]
                    if self
                        .assigned_permitted(&policy, &id, parent, true)
                        .map_err(AppError::Storage)? =>
                {
                    id = parent.clone()
                }
                _ => return Err(denied()),
            }
        }
        Err(denied())
    }

    // A restart can leave both folders and files ready to create.
    // Count each eligible destination once, sharing reads per parent
    // only for this estimate. Dispatch repeats all permission checks.
    async fn ready_folders(
        &self,
        policy: &TemporaryFiles,
        token: &AccessToken,
        pending: &[crate::ports::Operation],
        first: (&DriveItemId, &str),
    ) -> std::collections::HashSet<String> {
        use std::collections::{HashMap, HashSet};
        let mut ready = HashSet::new();
        let Some(j) = self.drive.journal() else {
            return ready;
        };
        let owner = &self.account.id;
        let mut parents = HashMap::new();
        let mut seen = HashSet::from([first]);
        for op in pending {
            if ready.len() == 99 {
                break;
            }
            if op.intent.action != "stream-mkdir"
                || op.intent.account != *owner
                || op.planned.is_some()
                || op.phase != "queued"
                || op.attempts != 0
            {
                continue;
            }
            let (Some(name), Some(parent)) = (
                op.intent.provider_name.as_deref(),
                op.intent.parent.as_ref(),
            ) else {
                continue;
            };
            if !policy.permits(name, true) || !seen.insert((parent, name)) {
                continue;
            }
            if j.check_request(owner).is_err() || j.allocation_ready(owner).is_err() {
                break;
            }
            if !parents.contains_key(parent) {
                let route = async {
                    j.parent_ready(owner, parent).map_err(AppError::Storage)?;
                    let failed = |err| self.parent_read_error(parent, err);
                    self.check_folders(token, parent).await.map_err(failed)?;
                    let root = crate::ports::creation_root(self.drive, token, parent)
                        .await
                        .map_err(AppError::Drive)
                        .map_err(failed)?;
                    crate::ports::check_destination(self.drive, j, owner, token, parent)
                        .await
                        .map_err(AppError::Drive)?;
                    let names = self
                        .drive
                        .fresh_children(token, parent)
                        .await
                        .map_err(AppError::Drive)
                        .map_err(failed)?
                        .into_iter()
                        .map(|i| i.name)
                        .collect::<HashSet<_>>();
                    Ok::<_, AppError>((root.root, names))
                }
                .await;
                parents.insert(parent.clone(), route.ok());
            }
            if let Some(Some((root, names))) = parents.get(parent)
                && root.as_str() == op.intent.drive
                && !names.contains(name)
            {
                ready.insert(op.id.clone());
            }
        }
        ready
    }

    // Check a bounded group ahead of a refill without holding the table
    // over an await. Every upload still claims and revalidates its own source.
    async fn ready_creates(
        &self,
        policy: &TemporaryFiles,
        keys: &[(String, String)],
        assigned: &std::collections::HashSet<String>,
        limit: usize,
        roots: &crate::ports::StreamRoots,
    ) -> std::collections::HashSet<String> {
        let mut ready = std::collections::HashSet::new();
        let Some(journal) = self.drive.journal() else {
            return ready;
        };
        let Ok(mut token) = self.tokens.access_token(self.account).await else {
            return ready;
        };
        // An ancestor seen while checking a later file must also veto a
        // colliding ID for the first folder or file in this refill.
        token.stream_roots = Some(roots.clone());
        let mut parents = std::collections::HashMap::new();
        for (key, _) in keys {
            if ready.len() == limit {
                break;
            }
            if assigned.contains(key) {
                continue;
            }
            let (file, len, generation) = {
                let table = self.state.table();
                let Some(stage) = table.staged.get(key) else {
                    continue;
                };
                if table.uploading.contains_key(key)
                    || !stage.dirty()
                    || stage.file.editing
                    || stage.changed.elapsed() < self.state.config.new_file_quiet
                {
                    continue;
                }
                (stage.file.clone(), stage.len, stage.generation)
            };
            let StagedTarget::New { parent } = &file.target else {
                continue;
            };
            if journal.check_request(&self.account.id).is_err() {
                break;
            }
            if journal.parent_ready(&self.account.id, parent).is_err()
                || !self.stage_permitted(policy, &file).unwrap_or(false)
                || !matches!(journal.completed_stage(&self.account.id, key), Ok(None))
                || self.staging.len(key).ok() != Some(len)
                || self.fingerprint(key, len).is_err()
            {
                continue;
            }
            if !parents.contains_key(parent) {
                let eligible = journal.parent_ready(&self.account.id, parent).is_ok()
                    && self
                        .check_folders(&token, parent)
                        .await
                        .map_err(|e| self.parent_read_error(parent, e))
                        .is_ok()
                    && crate::ports::check_destination(
                        self.drive,
                        journal,
                        &self.account.id,
                        &token,
                        parent,
                    )
                    .await
                    .is_ok()
                    && self.drive.item(&token, parent).await.is_ok_and(|i| {
                        i.id == *parent && i.capabilities.edit && i.kind == ItemKind::Folder
                    });
                parents.insert(parent.clone(), eligible);
            }
            if parents.get(parent) == Some(&true)
                && self.check_stage_source(&file, generation).is_ok()
                && !self.state.table().uploading.contains_key(key)
            {
                ready.insert(key.clone());
            }
        }
        ready
    }

    fn stage_permitted(
        &self,
        policy: &TemporaryFiles,
        file: &StagedFile,
    ) -> Result<bool, AppError> {
        if !policy.permits(&file.name, false) {
            return Ok(false);
        }
        if let StagedTarget::Existing { id, .. } = &file.target
            && let Some(parent) = &file.expected_parent
        {
            return self
                .assigned_permitted(policy, id, parent, false)
                .map_err(AppError::Storage);
        }
        Ok(true)
    }

    fn check_stage_source(&self, file: &StagedFile, generation: u64) -> Result<(), AppError> {
        if !self.stage_permitted(&self.policy()?, file)?
            || self
                .state
                .table()
                .staged
                .get(&file.key)
                .is_none_or(|s| &s.file != file || s.file.editing || s.generation != generation)
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        Ok(())
    }

    /// Picks up files staged before a restart, so they are shown and uploaded.
    pub fn recover(&self) -> Result<usize, AppError> {
        let files = self.staging.list().map_err(AppError::Storage)?;
        let mut lens = Vec::with_capacity(files.len());
        for file in &files {
            if file.editing {
                return Err(AppError::Storage(PortError::isolation()));
            }
            lens.push(self.staging.len(&file.key).map_err(AppError::Storage)?);
        }
        let mut table = self.state.table();
        for (file, len) in files.iter().zip(lens) {
            if let StagedTarget::Existing { id, .. } = &file.target {
                table.staged_by_drive.insert(id.clone(), file.key.clone());
            }
            table.staged.insert(
                file.key.clone(),
                Staging {
                    file: file.clone(),
                    len,
                    // Not known to be in Drive: upload.
                    generation: 1,
                    uploaded: 0,
                    changed: Instant::now(),
                    retry_after: None,
                },
            );
        }
        table.invalidate_all();
        Ok(files.len())
    }

    // Account for a failed provider read before any upload claim. The
    // persistent parent schedule also gates other workers and later mounts.
    fn parent_read_error(&self, parent: &DriveItemId, error: AppError) -> AppError {
        if let AppError::Drive(e) = &error
            && !e.deferred_request()
            && !e.contended()
            && let Some(j) = self.drive.journal()
            && let Err(failure) =
                j.parent_result(&self.account.id, parent, Some(e.upload_failure()))
        {
            return AppError::Storage(failure);
        }
        error
    }

    /// Uploads staged files with changes not in Drive yet: edits of existing
    /// files, and new files left unchanged for `new_file_quiet`. Files whose
    /// last upload failed wait for `retry_backoff`.
    pub async fn upload_pending(&self) -> Vec<(String, Result<UploadOutcome, AppError>)> {
        self.upload_queue(false).await
    }

    /// The periodic worker reports actual failures once. A durable wait is
    /// already visible to the caller that initiated it.
    pub async fn poll_pending(&self) -> Vec<(String, Result<UploadOutcome, AppError>)> {
        self.upload_queue(true).await
    }

    async fn upload_queue(
        &self,
        background: bool,
    ) -> Vec<(String, Result<UploadOutcome, AppError>)> {
        let config = self.state.config;
        let policy = match self.policy() {
            Ok(policy) => policy,
            Err(e) => return vec![(String::new(), Err(e))],
        };
        let mut keys: Vec<(String, String)> = {
            let table = self.state.table();
            table
                .staged
                .values()
                .filter(|s| s.dirty() && !s.file.editing && policy.permits(&s.file.name, false))
                .filter(|s| s.retry_after.is_none_or(|at| Instant::now() >= at))
                .filter(|s| match s.file.target {
                    StagedTarget::Existing { .. } => true,
                    StagedTarget::New { .. } => s.changed.elapsed() >= config.new_file_quiet,
                })
                .map(|s| (s.file.key.clone(), s.file.name.clone()))
                .collect()
        };
        // This inventory is scoped to one account and queue pass. It
        // is filled only if a create actually needs collision checks.
        let roots = crate::ports::StreamRoots::default();
        // Keep refill membership stable across retries and HashMap seeds.
        keys.sort_unstable();
        let mut results = Vec::new();
        let mut completed_folder = false;
        let mut remaining = std::collections::HashSet::new();
        let assigned = match self
            .drive
            .journal()
            .map(|j| j.pending(&self.account.id))
            .transpose()
        {
            Ok(ops) => {
                let ops = ops.unwrap_or_default();
                let assigned = ops
                    .iter()
                    .filter(|op| op.planned.is_some() || op.attempts != 0)
                    .filter_map(|op| op.intent.stage.clone())
                    .collect::<std::collections::HashSet<_>>();
                if let Some(j) = self.drive.journal() {
                    if !keys.is_empty()
                        && let Err(e) = j.check_request(&self.account.id)
                    {
                        if background && e.deferred_request() {
                            return Vec::new();
                        }
                        return vec![(keys[0].1.clone(), Err(AppError::Drive(e)))];
                    }
                    // Skip known waits before inspecting or hashing stages.
                    // Dispatch still rechecks the exact operation under its lease.
                    let mut deferred = std::collections::HashSet::new();
                    for op in &ops {
                        if let Some(key) = op.intent.stage.as_ref()
                            && op.intent.is_upload()
                            && matches!(op.phase.as_str(), "retry" | "uncertain" | "held")
                        {
                            match j.due(op) {
                                Ok(true) => {}
                                Ok(false) => {
                                    deferred.insert(key);
                                }
                                Err(e) => return vec![(String::new(), Err(AppError::Storage(e)))],
                            }
                        }
                    }
                    keys.retain(|(key, _)| !deferred.contains(key));
                    let mut folders = std::collections::HashSet::new();
                    for (pos, op) in ops.iter().enumerate().filter(|(_, op)| {
                        op.intent.action == "stream-mkdir"
                            && ((op.phase == "queued" && op.attempts == 0)
                                || matches!(op.phase.as_str(), "sending" | "uncertain" | "retry")
                                    && op.planned.is_some())
                    }) {
                        let (Some(name), Some(parent)) =
                            (&op.intent.provider_name, &op.intent.parent)
                        else {
                            continue;
                        };
                        if !policy.permits(name, true)
                            || (op.phase != "sending"
                                && (j.parent_ready(&self.account.id, parent).is_err()
                                    || j.check_request(&self.account.id).is_err()
                                    || (op.planned.is_none()
                                        && j.allocation_ready(&self.account.id).is_err())))
                        {
                            continue;
                        }
                        let outcome = async {
                            if op.phase == "sending" {
                                // A separate lease spans the live request and its
                                // final journal transition, even across processes.
                                if let Ok(_claim) = j.folder_lease(&self.account.id) {
                                    j.abandoned(op).map_err(AppError::Storage)?;
                                }
                            } else if (op.phase == "queued" && op.attempts == 0)
                                || j.due(op).map_err(AppError::Storage)?
                            {
                                j.check().map_err(AppError::Storage)?;
                                let mut token = self.tokens.access_token(self.account).await?;
                                token.stream_roots = Some(roots.clone());
                                let lookup_failed = |err| self.parent_read_error(parent, err);
                                self.check_folders(&token, parent)
                                    .await
                                    .map_err(lookup_failed)?;
                                if op.phase == "uncertain" {
                                    self.drive
                                        .verify_folder(&token, op)
                                        .await
                                        .map_err(AppError::Drive)?;
                                } else {
                                    let root =
                                        crate::ports::creation_root(self.drive, &token, parent)
                                            .await
                                            .map_err(AppError::Drive)
                                            .map_err(lookup_failed)?;
                                    if root.root.as_str() != op.intent.drive
                                        || self
                                            .drive
                                            .fresh_children(&token, parent)
                                            .await
                                            .map_err(AppError::Drive)
                                            .map_err(lookup_failed)?
                                            .iter()
                                            .any(|i| {
                                                i.name == *name
                                                    || Some(&i.id) == op.planned.as_ref()
                                            })
                                    {
                                        return Err(AppError::Storage(PortError::isolation()));
                                    }
                                    let mut demand = 1;
                                    if op.planned.is_none() {
                                        if !folders.remove(&op.id) {
                                            folders = self
                                                .ready_folders(
                                                    &policy,
                                                    &token,
                                                    &ops[pos + 1..],
                                                    (parent, name),
                                                )
                                                .await;
                                            remaining = if folders.len() < 99 && !keys.is_empty() {
                                                self.ready_creates(
                                                    &policy,
                                                    &keys,
                                                    &assigned,
                                                    99 - folders.len(),
                                                    &roots,
                                                )
                                                .await
                                            } else {
                                                std::collections::HashSet::new()
                                            };
                                        }
                                        demand += folders.len() + remaining.len();
                                    }
                                    self.drive
                                        .create_queued_folder(&token, parent, name, demand, &|| {
                                            if !self.policy().is_ok_and(|p| p.permits(name, true)) {
                                                return Err(PortError::isolation());
                                            }
                                            Ok(())
                                        })
                                        .await
                                        .map_err(AppError::Drive)?;
                                }
                                completed_folder = true;
                            }
                            Ok::<_, AppError>(())
                        }
                        .await;
                        if let Err(e) = outcome {
                            results.push((name.clone(), Err(e)))
                        }
                    }
                }
                assigned
            }
            Err(e) => return vec![(String::new(), Err(AppError::Storage(e)))],
        };
        let mut keys = keys.into_iter();
        while let Some((key, name)) = keys.next() {
            let Some(file) = self.staged_file(&key) else {
                continue;
            };
            if let Some(j) = self.drive.journal() {
                if let Err(e) = j.check_request(&self.account.id) {
                    if !e.deferred_request() {
                        results.push((name, Err(AppError::Storage(e))));
                    }
                    break;
                }
                if let StagedTarget::New { parent } = &file.target
                    && j.parent_ready(&self.account.id, parent).is_err()
                {
                    remaining.remove(&key);
                    continue;
                }
            }
            match self.stage_permitted(&policy, &file) {
                Ok(true) => {
                    let mut demand = 1;
                    if matches!(file.target, StagedTarget::New { .. }) && !assigned.contains(&key) {
                        if let StagedTarget::New { parent } = &file.target
                            && let Some(j) = self.drive.journal()
                            && matches!(j.completed_stage(&self.account.id, &key), Ok(None))
                            && (j.allocation_ready(&self.account.id).is_err()
                                || j.parent_ready(&self.account.id, parent).is_err())
                        {
                            remaining.remove(&key);
                            continue;
                        }
                        if !remaining.remove(&key)
                            && self.drive.journal().is_some()
                            && !keys.as_slice().is_empty()
                        {
                            remaining = self
                                .ready_creates(&policy, keys.as_slice(), &assigned, 99, &roots)
                                .await;
                        }
                        demand += remaining.len();
                    } else {
                        remaining.remove(&key);
                    }
                    if let Some(j) = self.drive.journal() {
                        if j.check_request(&self.account.id).is_err() {
                            break;
                        }
                        if let Err(e) = j.check() {
                            results.push((name, Err(AppError::Storage(e))));
                            break;
                        }
                    }
                    results.push((name, self.upload_ready(&key, demand, &roots).await))
                }
                Ok(false) => {
                    remaining.remove(&key);
                    continue;
                }
                Err(e) => {
                    remaining.remove(&key);
                    results.push((name, Err(e)));
                }
            }
        }
        if (completed_folder || !results.is_empty())
            && results.iter().all(|(_, r)| r.is_ok())
            && let Some(j) = self.drive.journal()
            && let Err(e) = j.finish_sync()
        {
            results.push((String::new(), Err(AppError::Storage(e))));
        }
        results
    }

    pub async fn create(&self, dir: NodeId, name: &str) -> Result<Entry, StreamError> {
        if let Some(result) = self.create_local(dir, name) {
            return result;
        }
        if matches!(
            self.policy()?.classify(name, false),
            Eligibility::Protected | Eligibility::Excluded
        ) {
            return Err(StreamError::NotPermitted);
        }
        let parent = self.folder_of(dir)?;
        let file = StagedFile {
            pending: true,
            editing: false,
            expected_parent: None,
            key: self.new_key(),
            name: name.to_owned(),
            target: StagedTarget::New { parent },
            modified: SystemTime::now(),
        };
        let mut update = self.begin_view_update()?;
        let table = &mut *update.table;
        if let StagedTarget::New { parent } = &file.target
            && table.retiring.contains(parent)
        {
            return Err(StreamError::NotPermitted);
        }
        self.staging.create(&file).map_err(AppError::Storage)?;
        let id = table.node_for(dir, format!("staged:{}", file.key));
        table.nodes.insert(
            id,
            Node {
                content: Content::Staged(file.key.clone()),
                modified: file.modified,
            },
        );
        table.staged.insert(
            file.key.clone(),
            Staging {
                file,
                len: 0,
                // Even an empty new file is uploaded.
                generation: 1,
                uploaded: 0,
                changed: Instant::now(),
                retry_after: None,
            },
        );
        table.invalidate(dir);
        let attr = table.attr(id).expect("just added");
        Ok(Entry {
            name: name.to_owned(),
            attr,
        })
    }

    /// Prepares a file for writing: its content moves to the staging area
    /// (none of it if `truncate`).
    pub async fn open_write(&self, node: NodeId, truncate: bool) -> Result<(), StreamError> {
        if self.resize_local(node, if truncate { 0 } else { u64::MAX })? {
            return Ok(());
        }
        let (content, snapshot) = {
            let table = self.state.table();
            (
                table.content(node).ok_or(StreamError::NotFound)?,
                table.observed.get(&node).cloned(),
            )
        };
        match content {
            Content::Staged(key) => {
                self.state.table().check_stage(&key)?;
                if truncate {
                    self.resize(&key, 0)?;
                }
                Ok(())
            }
            Content::File { id, size, version } => {
                let token = self.tokens.access_token(self.account).await?;
                let item = self
                    .drive
                    .item(&token, &id)
                    .await
                    .map_err(AppError::Drive)?;
                let observed = snapshot.ok_or(StreamError::NotPermitted)?;
                let policy = self.policy()?;
                if !policy.permits_provider(&item.name, &item.kind)
                    || item.id != id
                    || item.parents.len() != 1
                    || !self
                        .assigned_permitted(&policy, &id, &item.parents[0], false)
                        .map_err(AppError::Storage)?
                    || item != observed
                    || version_of(&observed) != version
                    || !matches!(&observed.kind,ItemKind::File{size:n,..} if *n==size)
                {
                    return Err(StreamError::NotPermitted);
                }
                self.check_folders(&token, &item.parents[0]).await?;
                let file = StagedFile {
                    pending: truncate,
                    editing: false,
                    expected_parent: item.parents.first().cloned(),
                    key: self.new_key(),
                    name: item.name,
                    target: StagedTarget::Existing {
                        id: id.clone(),
                        base_version: super::staged_version(&observed),
                    },
                    modified: item.modified,
                };
                let len = if truncate { 0 } else { size };
                if !truncate {
                    {
                        let _admission = self.admit_effect()?;
                        self.staging.create(&file).map_err(AppError::Storage)?;
                    }
                    let digestless = matches!(&observed.kind,ItemKind::File{md5,..} if md5.as_deref().is_none_or(str::is_empty));
                    // A legacy timestamp-only block can refer to different bytes.
                    // Keep it for pinned reads but never seed a write with it.
                    let piece =
                        self.state.config.block_size * self.state.config.readahead_blocks.max(1);
                    let mut offset = 0;
                    while offset < size {
                        let end = (offset + piece).min(size);
                        let data = if digestless {
                            self.drive
                                .download_range(&token, &id, offset, end - offset)
                                .await
                                .map_err(AppError::Drive)?
                        } else {
                            self.read_range(
                                &id,
                                &version,
                                size,
                                offset,
                                end,
                                self.state.config.readahead_blocks,
                            )
                            .await?
                        };
                        if data.len() as u64 != end - offset {
                            return Err(StreamError::NotPermitted);
                        }
                        let _admission = self.admit_effect()?;
                        self.staging
                            .write_at(&file.key, offset, &data)
                            .map_err(AppError::Storage)?;
                        offset = end;
                    }
                    if self.staging.len(&file.key).map_err(AppError::Storage)? != size
                        || (!digestless && self.fingerprint(&file.key, size)? != version)
                        || self
                            .drive
                            .item(&token, &id)
                            .await
                            .map_err(AppError::Drive)?
                            != observed
                    {
                        return Err(StreamError::NotPermitted);
                    }
                }
                let mut update = self.begin_view_update()?;
                let table = &mut *update.table;
                if table.retiring.contains(&id)
                    || observed.parents.iter().any(|p| table.retiring.contains(p))
                    || table.observed.get(&node) != Some(&observed)
                    || table.staged_by_drive.contains_key(&id)
                    || !matches!(table.content(node),Some(Content::File{id:live,version:v,size:n}) if live==id && v==version && n==size)
                {
                    return Err(StreamError::NotPermitted);
                }
                // A competing open must never leave a pending truncation behind.
                if truncate {
                    self.staging.create(&file).map_err(AppError::Storage)?;
                }
                table.staged_by_drive.insert(id, file.key.clone());
                if let Some(node) = table.nodes.get_mut(&node) {
                    node.content = Content::Staged(file.key.clone());
                }
                table.staged.insert(
                    file.key.clone(),
                    Staging {
                        file,
                        len,
                        generation: u64::from(truncate),
                        uploaded: 0,
                        changed: Instant::now(),
                        retry_after: None,
                    },
                );
                Ok(())
            }
            Content::Shortcut { .. } => Err(StreamError::NotPermitted),
            _ => Err(StreamError::IsDir),
        }
    }

    /// Writes into a file opened with [`open_write`](Self::open_write).
    pub fn write(&self, node: NodeId, offset: u64, data: &[u8]) -> Result<u32, StreamError> {
        if let Some(written) = self.write_local(node, offset, data)? {
            return Ok(written);
        }
        let key = self.staged_key(node)?;
        if data.is_empty() {
            return Ok(0);
        }
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or(StreamError::NotPermitted)?;
        let _admission;
        let mut table = self.state.table();
        table.check_stage(&key)?;
        let staging = table.staged.get_mut(&key).ok_or(StreamError::NotFound)?;
        _admission = self.admit_effect()?;
        self.begin_edit(staging)?;
        self.staging
            .write_at(&key, offset, data)
            .map_err(AppError::Storage)?;
        self.publish_edit(staging)?;
        staging.len = staging.len.max(end);
        Ok(u32::try_from(data.len()).unwrap_or(u32::MAX))
    }

    pub async fn set_len(&self, node: NodeId, len: u64) -> Result<(), StreamError> {
        if self.resize_local(node, len)? {
            return Ok(());
        }
        if self.staged_key(node).is_err() {
            self.open_write(node, len == 0).await?;
        }
        let key = self.staged_key(node)?;
        self.resize(&key, len)
    }

    /// Called when a program closes the file: uploads edits of existing files.
    pub async fn flush(&self, node: NodeId) -> Result<Option<UploadOutcome>, StreamError> {
        let Ok(key) = self.staged_key(node) else {
            return Ok(None);
        };
        if self
            .state
            .table()
            .staged
            .get(&key)
            .is_some_and(|s| s.file.editing)
        {
            return Err(StreamError::NotPermitted);
        }
        // New files wait for `upload_pending` (see `new_file_quiet`).
        let edit =
            self.state.table().staged.get(&key).is_some_and(|s| {
                s.dirty() && matches!(s.file.target, StagedTarget::Existing { .. })
            });
        if !edit {
            return Ok(None);
        }
        Ok(Some(self.upload(&key).await?))
    }

    pub async fn mkdir(&self, dir: NodeId, name: &str) -> Result<Entry, StreamError> {
        if let Some(result) = self.mkdir_local(dir, name) {
            return result;
        }
        let parent = self.folder_of(dir)?;
        let token = self.tokens.access_token(self.account).await?;
        self.check_folders(&token, &parent).await?;
        if !self.policy()?.permits(name, true) {
            return Err(StreamError::NotPermitted);
        }
        let item = self
            .drive
            .create_reserved_folder(&token, &parent, name, None, &|| {
                if !self.policy().is_ok_and(|p| p.permits(name, true))
                    || self.folder_of(dir).ok().as_ref() != Some(&parent)
                {
                    return Err(PortError::isolation());
                }
                Ok(())
            })
            .await
            .map_err(AppError::Drive)?;
        let mut update = self.begin_view_update()?;
        let table = &mut *update.table;
        let id = table.node_for(dir, item.id.to_string());
        table.observed.insert(id, item.clone());
        table.nodes.insert(
            id,
            Node {
                content: Content::Folder(item.id),
                modified: item.modified,
            },
        );
        table.invalidate(dir);
        let attr = table.attr(id).expect("just added");
        Ok(Entry {
            name: name.to_owned(),
            attr,
        })
    }

    pub async fn unlink(&self, dir: NodeId, name: &str) -> Result<(), StreamError> {
        // Emptying the desktop trash only forgets its entries.
        if self.local_dir(dir).is_some() {
            return if self.remove_local(dir, name)? {
                Ok(())
            } else {
                Err(StreamError::NotFound)
            };
        }
        let entry = self.lookup(dir, name).await?.ok_or(StreamError::NotFound)?;
        let content = self
            .state
            .table()
            .content(entry.attr.id)
            .ok_or(StreamError::NotFound)?;
        match content {
            Content::Staged(key) => {
                self.protect_stage(&key)?;
                let target = self
                    .state
                    .table()
                    .staged
                    .get(&key)
                    .map(|s| s.file.target.clone());
                let _retiring = if let Some(StagedTarget::Existing { id, .. }) = target {
                    Some(
                        self.trash_item(
                            entry.attr.id,
                            &id,
                            &self.folder_of(dir)?,
                            crate::ports::TrashScope::Entry,
                        )
                        .await?,
                    )
                } else {
                    None
                };
                let mut update = self.begin_view_update()?;
                self.discard_stage(&mut update, &key)?;
                update.table.invalidate(dir);
                return Ok(());
            }
            Content::File { id, .. } | Content::Shortcut { id, .. } => {
                self.trash_item(
                    entry.attr.id,
                    &id,
                    &self.folder_of(dir)?,
                    crate::ports::TrashScope::Entry,
                )
                .await?;
            }
            _ => return Err(StreamError::IsDir),
        }
        self.state.table().invalidate(dir);
        Ok(())
    }

    pub async fn rmdir(&self, dir: NodeId, name: &str) -> Result<(), StreamError> {
        if self.local_dir(dir).is_some()
            || (dir == super::ROOT && super::trash_dir::is_trash_name(name))
        {
            return if self.remove_local(dir, name)? {
                Ok(())
            } else {
                Err(StreamError::NotFound)
            };
        }
        let entry = self.lookup(dir, name).await?.ok_or(StreamError::NotFound)?;
        let content = self
            .state
            .table()
            .content(entry.attr.id)
            .ok_or(StreamError::NotFound)?;
        match content {
            Content::Folder(id) => {
                if !self.list(entry.attr.id).await?.is_empty() {
                    return Err(StreamError::NotEmpty);
                }
                let token = self.tokens.access_token(self.account).await?;
                if !self
                    .drive
                    .fresh_children(&token, &id)
                    .await
                    .map_err(AppError::Drive)?
                    .is_empty()
                {
                    return Err(StreamError::NotEmpty);
                }
                self.trash_item(
                    entry.attr.id,
                    &id,
                    &self.folder_of(dir)?,
                    crate::ports::TrashScope::Entry,
                )
                .await?;
            }
            Content::Root | Content::SharedDrives => return Err(StreamError::NotPermitted),
            _ => return Err(StreamError::NotDir),
        }
        self.state.table().invalidate(dir);
        Ok(())
    }

    pub async fn rename(
        &self,
        dir: NodeId,
        name: &str,
        new_dir: NodeId,
        new_name: &str,
    ) -> Result<(), StreamError> {
        match (self.local_dir(dir), self.local_dir(new_dir)) {
            (None, Some(super::LocalDir::TrashFiles)) => {
                return self.move_to_trash(dir, name, new_dir, new_name).await;
            }
            (Some(super::LocalDir::TrashFiles), None) => {
                return self.restore_from_trash(dir, name, new_dir, new_name).await;
            }
            (None, None) => {}
            // Within the desktop trash (e.g. a description written under a
            // temporary name, then renamed): local only.
            (Some(_), Some(_)) => return self.rename_local(dir, name, new_dir, new_name),
            _ => return Err(StreamError::NotPermitted),
        }
        let source = self.lookup(dir, name).await?.ok_or(StreamError::NotFound)?;
        let source_snapshot = self.state.table().observed.get(&source.attr.id).cloned();
        let old_parent = self.folder_of(dir)?;
        let new_parent = self.folder_of(new_dir)?;
        let target = self
            .lookup(new_dir, new_name)
            .await?
            .filter(|t| t.attr.id != source.attr.id);
        let mut content = self
            .state
            .table()
            .content(source.attr.id)
            .ok_or(StreamError::NotFound)?;

        // With publication enabled a working file can reach Drive before
        // the final rename. Read it through the ordinary verified stage and
        // retarget the edit, never replace the destination ID through Trash.
        let policy = self.policy()?;
        let published_save = target.is_some()
            && !policy.matches_pattern(new_name)
            && source_snapshot.as_ref().is_some_and(|item| {
                matches!(item.kind, ItemKind::File { .. })
                    && (policy.matches_pattern(name) || policy.matches_pattern(&item.name))
            });
        if published_save {
            let item = source_snapshot.as_ref().ok_or(StreamError::NotPermitted)?;
            if item.parents.as_slice() != std::slice::from_ref(&old_parent)
                || !matches!(&item.kind,ItemKind::File{md5:Some(d),..} if !d.is_empty())
                || !policy.permits(new_name, false)
            {
                return Err(StreamError::NotPermitted);
            }
            if matches!(content, Content::File { .. }) {
                self.open_write(source.attr.id, false).await?;
                content = self
                    .state
                    .table()
                    .content(source.attr.id)
                    .ok_or(StreamError::NotFound)?;
            }
            if !matches!(content, Content::Staged(_)) {
                return Err(StreamError::NotPermitted);
            }
        }

        // Values are taken out of the table first: a lock in an `if let` or
        // `match` condition lasts for the whole block, and locking again
        // inside it would deadlock.
        if let Content::Staged(key) = &content
            && self
                .state
                .table()
                .staged
                .get(key)
                .is_none_or(|s| s.file.editing)
        {
            return Err(StreamError::NotPermitted);
        }
        let source_target = match &content {
            Content::Staged(key) => self.staged_target(key),
            _ => None,
        };
        let target_content = target
            .as_ref()
            .and_then(|t| self.state.table().content(t.attr.id));

        let destination = target
            .as_ref()
            .and_then(|entry| self.state.table().observed.get(&entry.attr.id).cloned());
        if let Content::Staged(key) = &content
            && (published_save || matches!(&source_target, Some(StagedTarget::New { .. })))
        {
            let policy = self.policy()?;
            if matches!(
                policy.classify(new_name, false),
                Eligibility::Protected | Eligibility::Excluded
            ) || destination
                .as_ref()
                .is_some_and(|item| !policy.permits(&item.name, false))
                || target.is_some() && !policy.permits(new_name, false)
            {
                return Err(StreamError::NotPermitted);
            }
            let captured = self
                .state
                .table()
                .staged
                .get(key)
                .map(|s| (s.generation, s.file.clone()))
                .ok_or(StreamError::NotFound)?;
            if let Some(entry) = &target {
                let expected_id = match &target_content {
                    Some(Content::File { id, .. }) => Some(id.clone()),
                    Some(Content::Staged(other)) => match self.staged_target(other) {
                        Some(StagedTarget::Existing { id, .. }) => Some(id),
                        Some(StagedTarget::New { .. }) => None,
                        None => return Err(StreamError::NotFound),
                    },
                    _ => return Err(StreamError::NotPermitted),
                };
                if let Some(id) = expected_id {
                    let original = destination.as_ref().ok_or(StreamError::NotPermitted)?;
                    let token = self.tokens.access_token(self.account).await?;
                    if original.id != id
                        || !crate::ports::revision_evidence(original)
                        || original.parents.as_slice() != std::slice::from_ref(&new_parent)
                        || !original.capabilities.edit
                        || self
                            .drive
                            .item(&token, &id)
                            .await
                            .map_err(AppError::Drive)?
                            != *original
                        || self.state.table().observed.get(&entry.attr.id) != Some(original)
                    {
                        return Err(StreamError::NotPermitted);
                    }
                }
            }
            if published_save {
                let prior = source_snapshot.as_ref().ok_or(StreamError::NotPermitted)?;
                let token = self.tokens.access_token(self.account).await?;
                if !matches!(&source_target,Some(StagedTarget::Existing{id,base_version})
                        if *id==prior.id && *base_version==super::staged_version(prior))
                    || !matches!(&target_content,Some(Content::File{id,..}) if *id!=prior.id)
                    || self
                        .drive
                        .item(&token, &prior.id)
                        .await
                        .map_err(AppError::Drive)?
                        != *prior
                    || self.policy()? != policy
                {
                    return Err(StreamError::NotPermitted);
                }
                if let Some(journal) = self.drive.journal() {
                    journal.check().map_err(AppError::Storage)?;
                    if journal
                        .pending(&self.account.id)
                        .map_err(AppError::Storage)?
                        .iter()
                        .any(|op| {
                            op.intent.stage.as_ref() == Some(key)
                                || op.intent.item.as_ref() == Some(&prior.id)
                        })
                    {
                        return Err(StreamError::NotPermitted);
                    }
                }
            }
            let mut displaced = None;
            let new_target = match &target {
                None => StagedTarget::New {
                    parent: new_parent.clone(),
                },
                Some(_) => match target_content {
                    // Saving over a file: its new version, keeping history and sharing.
                    Some(Content::File { id, .. }) => StagedTarget::Existing {
                        id,
                        base_version: super::staged_version(
                            destination.as_ref().ok_or(StreamError::NotPermitted)?,
                        ),
                    },
                    Some(Content::Staged(other)) => {
                        self.protect_stage(&other)?;
                        let replaced = self.staged_target(&other).ok_or(StreamError::NotFound)?;
                        displaced = Some(other);
                        replaced
                    }
                    _ => return Err(StreamError::NotPermitted),
                },
            };
            {
                let mut update = self.begin_view_update()?;
                let table = &mut *update.table;
                table.check_stage(key)?;
                if table.retiring.contains(&new_parent)
                    || published_save
                        && (table.uploading.contains_key(key)
                            || table.observed.get(&source.attr.id) != source_snapshot.as_ref()
                            || matches!(&new_target,StagedTarget::Existing{id,..} if table.staged_by_drive.contains_key(id)))
                    || matches!(&new_target,StagedTarget::Existing{id,..} if table.retiring.contains(id))
                {
                    return Err(StreamError::NotPermitted);
                }
                let staging = table.staged.get_mut(key).ok_or(StreamError::NotFound)?;
                if staging.file.editing
                    || captured.0 != staging.generation
                    || captured.1 != staging.file
                {
                    return Err(StreamError::NotPermitted);
                }
                let mut file = staging.file.clone();
                file.name = destination
                    .as_ref()
                    .map_or_else(|| new_name.to_owned(), |item| item.name.clone());
                file.target = new_target.clone();
                file.expected_parent = matches!(&new_target, StagedTarget::Existing { .. })
                    .then(|| new_parent.clone());
                let generation = if published_save {
                    file.pending = true;
                    staging
                        .generation
                        .checked_add(1)
                        .ok_or(StreamError::NotPermitted)?
                } else {
                    staging.generation
                };
                if let Some(other) = displaced {
                    table.check_stage(&other)?;
                    if other == *key
                        || !matches!(target.as_ref().and_then(|e| table.content(e.attr.id)), Some(Content::Staged(current)) if current == other)
                        || table.staged.get(&other).map(|s| &s.file.target) != Some(&new_target)
                    {
                        return Err(StreamError::NotPermitted);
                    }
                    self.discard_stage(&mut update, &other)?;
                }
                let table = &mut *update.table;
                let staging = table.staged.get_mut(key).ok_or(StreamError::NotFound)?;
                self.staging.update(&file).map_err(AppError::Storage)?;
                staging.file = file;
                staging.generation = generation;
                if published_save && let Some(prior) = &source_snapshot {
                    table.staged_by_drive.remove(&prior.id);
                    table.by_key.remove(&(dir, prior.id.to_string()));
                    table.observed.remove(&source.attr.id);
                    table.shown.insert(source.attr.id, new_name.to_owned());
                }
                if let StagedTarget::Existing { id, .. } = &new_target {
                    table.staged_by_drive.insert(id.clone(), key.clone());
                    table
                        .by_key
                        .insert((new_dir, id.to_string()), source.attr.id);
                } else {
                    table
                        .by_key
                        .insert((new_dir, format!("staged:{key}")), source.attr.id);
                }
                table.invalidate(dir);
                table.invalidate(new_dir);
            }
            // Renamed after it was closed: no flush will come. A failure is
            // retried later; the content is safe in the staging area.
            if self.policy()?.permits(new_name, false) {
                let _ = self.upload(key).await;
            }
            return Ok(());
        }

        let (drive_id, kind) = match &content {
            Content::File { id, .. } => (id.clone(), ItemKind::File { size: 0, md5: None }),
            Content::Shortcut { id, .. } => {
                (id.clone(), ItemKind::GoogleDoc { url: String::new() })
            }
            Content::Folder(id) => (id.clone(), ItemKind::Folder),
            Content::Staged(_) => match source_target {
                Some(StagedTarget::Existing { id, .. }) => {
                    (id, ItemKind::File { size: 0, md5: None })
                }
                _ => return Err(StreamError::NotFound),
            },
            Content::Root
            | Content::SharedDrives
            | Content::Local(_)
            | Content::TrashInfo(_)
            | Content::Trashed { .. } => return Err(StreamError::NotPermitted),
        };
        let original = source_snapshot.ok_or(StreamError::NotPermitted)?;
        let token = self.tokens.access_token(self.account).await?;
        self.check_folders(&token, &old_parent).await?;
        if old_parent != new_parent {
            self.check_folders(&token, &new_parent).await?;
        }
        if original.id != drive_id
            || !original.capabilities.edit
            || !original.parents.contains(&old_parent)
            || self
                .drive
                .item(&token, &drive_id)
                .await
                .map_err(AppError::Drive)?
                != original
        {
            return Err(StreamError::NotPermitted);
        }
        // The name can be rebound while checking the source. Never authorize
        // removal of a new occupant by looking up the destination a second time.
        let name_in_drive = drive_name(new_name, &kind);
        let folder = kind == ItemKind::Folder;
        let permits_move = || {
            self.policy().is_ok_and(|policy| {
                policy.permits_provider(&original.name, &original.kind)
                    && policy.permits_provider(&name_in_drive, &kind)
                    && [name, new_name, &original.name, &name_in_drive]
                        .iter()
                        .all(|n| policy.permits(n, folder))
            })
        };
        if !permits_move() {
            return Err(StreamError::NotPermitted);
        }
        let reservation = Retiring::new(self.state);
        let replacing = target.is_some();
        let moved = if let Some(target) = target {
            let expected = destination.ok_or(StreamError::NotPermitted)?;
            if !expected.parents.contains(&new_parent) || !expected.capabilities.trash {
                return Err(StreamError::NotPermitted);
            }
            match target_content {
                Some(Content::File { id, .. } | Content::Shortcut { id, .. })
                    if id == expected.id && kind != ItemKind::Folder => {}
                Some(Content::Folder(id)) if id == expected.id && kind == ItemKind::Folder => {
                    if !self.list(target.attr.id).await?.is_empty()
                        || !self
                            .drive
                            .fresh_children(&token, &id)
                            .await
                            .map_err(AppError::Drive)?
                            .is_empty()
                    {
                        return Err(StreamError::NotEmpty);
                    }
                }
                Some(Content::Folder(_)) => return Err(StreamError::IsDir),
                _ => return Err(StreamError::NotPermitted),
            }
            {
                let table = self.state.table();
                if table.observed.get(&target.attr.id) != Some(&expected)
                    || table.staged_by_drive.contains_key(&expected.id)
                    || table.staged_by_drive.contains_key(&original.id)
                    || table.observed.get(&source.attr.id) != Some(&original)
                {
                    return Err(StreamError::NotPermitted);
                }
            }
            if self
                .drive
                .item(&token, &expected.id)
                .await
                .map_err(AppError::Drive)?
                != expected
                || self
                    .drive
                    .item(&token, &drive_id)
                    .await
                    .map_err(AppError::Drive)?
                    != original
            {
                return Err(StreamError::NotPermitted);
            }
            if !permits_move() || !self.policy()?.permits(&expected.name, folder) {
                return Err(StreamError::NotPermitted);
            }
            let mut ids = [expected.id.clone(), original.id.clone()];
            ids.sort();
            reservation
                .reserve(&ids, self.staging, None)
                .map_err(AppError::Storage)?;
            let result = self
                .drive
                .replace_observed(
                    &token,
                    &original,
                    &old_parent,
                    &new_parent,
                    &name_in_drive,
                    &expected,
                )
                .await;
            {
                let _admission;
                let mut table = self.state.table();
                // Neither side of a replacement may reuse its old revision.
                // Only an admitted publication can install the confirmed source.
                table.withdraw(&ids);
                if result.is_err()
                    && let Ok(grant) = self.admit_effect()
                {
                    _admission = grant;
                    table.invalidate(dir);
                    table.invalidate(new_dir);
                }
            }
            result.map_err(AppError::Drive)?
        } else {
            self.drive
                .move_observed(&token, &original, &old_parent, &new_parent, &name_in_drive)
                .await
                .map_err(AppError::Drive)?
        };
        {
            let mut update = self.begin_view_update()?;
            let table = &mut *update.table;
            if replacing {
                if table.withdrawn.get(&source.attr.id) != Some(&original) {
                    return Err(StreamError::NotPermitted);
                }
                table.withdrawn.remove(&source.attr.id);
            }
            table.observed.insert(source.attr.id, moved);
            table
                .by_key
                .insert((new_dir, drive_id.to_string()), source.attr.id);
            table.invalidate(dir);
            table.invalidate(new_dir);
            if let Content::Staged(key) = &content
                && let Some(s) = table.staged.get_mut(key)
            {
                if s.file.editing {
                    return Err(StreamError::NotPermitted);
                }
                let mut file = s.file.clone();
                file.name = name_in_drive;
                file.expected_parent = Some(new_parent.clone());
                self.staging.update(&file).map_err(AppError::Storage)?;
                s.file = file;
            }
        }
        Ok(())
    }

    async fn upload(&self, key: &str) -> Result<UploadOutcome, AppError> {
        self.upload_ready(key, 1, &crate::ports::StreamRoots::default())
            .await
    }
    async fn upload_ready(
        &self,
        key: &str,
        demand: usize,
        roots: &crate::ports::StreamRoots,
    ) -> Result<UploadOutcome, AppError> {
        let result = self.try_upload(key, demand, roots).await;
        if result.is_err() && self.drive.journal().is_none() {
            let mut table = self.state.table();
            if let Some(staging) = table.staged.get_mut(key) {
                staging.retry_after = Some(Instant::now() + self.state.config.retry_backoff);
            }
        }
        result
    }

    async fn try_upload(
        &self,
        key: &str,
        demand: usize,
        roots: &crate::ports::StreamRoots,
    ) -> Result<UploadOutcome, AppError> {
        let Some((file, generation, _claim)) = self.claim_upload(key) else {
            return Ok(UploadOutcome::default());
        };
        let start_policy = self.policy()?;
        if !self.stage_permitted(&start_policy, &file)? {
            return Ok(UploadOutcome::default());
        }
        let Sent {
            token,
            item,
            created,
            current,
            len,
        } = match self.send(key, &file, generation, demand, roots).await {
            Ok(sent) => sent,
            // Deleted or saved over meanwhile, and its content with it (which
            // is likely why this failed): nothing is left to upload.
            Err(_) if self.staged_file(key).is_none() => return Ok(UploadOutcome::default()),
            Err(e) => return Err(e),
        };
        // What happened to the staged file while it uploaded.
        let Some(now) = self.staged_file(key) else {
            // Deleted: what was just created must not stay. (For an edit of
            // an existing file, deleting already trashed it.)
            if created.is_some() {
                if !self.policy()?.permits(&item.name, false) {
                    return Err(AppError::Storage(PortError::isolation()));
                }
                let parent = item
                    .parents
                    .first()
                    .ok_or_else(|| AppError::Storage(PortError::isolation()))?;
                self.check_folders(&token, parent).await?;
                self.drive
                    .trash_observed(&token, &item, parent, crate::ports::TrashScope::Entry)
                    .await
                    .map_err(AppError::Drive)?;
            } else if let StagedTarget::Existing { id, base_version } = &file.target {
                // Or saved over by a file whose edit began from the same
                // version: it now continues from this upload.
                self.rebase(id, base_version, &item)?;
            }
            return Ok(UploadOutcome::default());
        };
        // Preserve the receipt for an already completed upload even if
        // policy changed in flight. Any follow-up move or Trash is separate.
        if now == file {
            let outcome = UploadOutcome {
                conflict_copy: current.as_ref().and(created.map(|(_, name)| name)),
            };
            self.finish_upload(key, generation, &item, current.as_ref(), len)?;
            return Ok(outcome);
        }
        if now.editing
            || !self.policy()?.permits(&now.name, false)
            || !self.policy()?.permits(&item.name, false)
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        let item = match (&file.target, &now.target) {
            // Saved over an existing file (see `rename`): the content goes
            // there as its next version. A published working file has
            // independent history, even if the rename raced its receipt.
            (StagedTarget::New { .. }, StagedTarget::Existing { .. }) => {
                if start_policy.matches_pattern(&file.name)
                    || self.policy()?.matches_pattern(&file.name)
                {
                    return Ok(UploadOutcome::default());
                }
                let parent = item
                    .parents
                    .first()
                    .ok_or_else(|| AppError::Storage(PortError::isolation()))?;
                self.check_folders(&token, parent).await?;
                self.drive
                    .trash_observed(&token, &item, parent, crate::ports::TrashScope::Entry)
                    .await
                    .map_err(AppError::Drive)?;
                return Ok(UploadOutcome::default());
            }
            // Renamed or moved: the file just created follows.
            (StagedTarget::New { parent }, StagedTarget::New { parent: to })
                if parent != to || file.name != now.name =>
            {
                self.check_folders(&token, parent).await?;
                if parent != to {
                    self.check_folders(&token, to).await?;
                }
                match self
                    .drive
                    .move_observed(&token, &item, parent, to, &now.name)
                    .await
                {
                    Ok(moved) => moved,
                    Err(e) => {
                        // Its content is in Drive under the old name: record
                        // it, so it is not uploaded twice.
                        self.finish_upload(key, generation, &item, None, len)?;
                        return Err(AppError::Drive(e));
                    }
                }
            }
            _ => item,
        };
        let outcome = UploadOutcome {
            conflict_copy: current.as_ref().and(created.map(|(_, name)| name)),
        };
        self.finish_upload(key, generation, &item, current.as_ref(), len)?;
        Ok(outcome)
    }

    /// Takes a staged file with changes not in Drive for uploading, unless
    /// it is uploading already or another upload updates the same Drive file:
    /// two uploads at once would race, and the older content could land last.
    /// A file passed over stays pending, for `upload_pending` to pick up.
    fn claim_upload(&self, key: &str) -> Option<(StagedFile, u64, UploadClaim<'_>)> {
        let mut table = self.state.table();
        table.check_stage(key).ok()?;
        let staging = table
            .staged
            .get(key)
            .filter(|s| s.dirty() && !s.file.editing)?;
        let (file, generation) = (staging.file.clone(), staging.generation);
        let drive_id = match &file.target {
            StagedTarget::Existing { id, .. } => Some(id.clone()),
            StagedTarget::New { .. } => None,
        };
        let busy = table.uploading.contains_key(key)
            || (drive_id.is_some() && table.uploading.values().any(|other| *other == drive_id));
        if busy {
            return None;
        }
        table.uploading.insert(key.to_owned(), drive_id);
        let claim = UploadClaim {
            state: self.state,
            key: key.to_owned(),
        };
        Some((file, generation, claim))
    }

    /// Sends a staged file's content to Drive: as a new file, a new version
    /// of the file it edits, or a conflict copy if that file changed in Drive
    /// since editing began.
    async fn send(
        &self,
        key: &str,
        file: &StagedFile,
        generation: u64,
        demand: usize,
        roots: &crate::ports::StreamRoots,
    ) -> Result<Sent, AppError> {
        let (len, digest, stamp) = {
            let table = self.state.table();
            if table
                .staged
                .get(key)
                .is_none_or(|s| s.file.editing || s.generation != generation)
            {
                return Err(AppError::Storage(PortError::isolation()));
            }
            let len = self.staging.len(key).map_err(AppError::Storage)?;
            let stamp = self.staging.change_time(key).map_err(AppError::Storage)?;
            let digest = Some(self.fingerprint(key, len)?);
            (len, digest, stamp)
        };
        self.check_stage_source(file, generation)?;
        let mut pending = if let Some(journal) = self.drive.journal() {
            journal
                .pending(&self.account.id)
                .map_err(AppError::Storage)?
                .into_iter()
                .find(|op| op.intent.stage.as_deref() == Some(key))
                .map(|op| (journal, op))
        } else {
            None
        };
        if let Some((journal, op)) = &mut pending
            && op.intent.is_upload()
            && op.phase == "sending"
        {
            journal.abandoned(op).map_err(AppError::Storage)?;
            op.phase = "uncertain".into();
        }
        if let Some((journal, op)) = &pending
            && (op.intent.digest != digest
                || !op.intent.is_upload()
                || !journal.due(op).map_err(AppError::Storage)?
                || op.phase == "sending")
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        if let StagedTarget::New { parent } = &file.target
            && let Some(j) = self.drive.journal()
            && pending
                .as_ref()
                .is_none_or(|(_, op)| op.planned.is_none() && op.attempts == 0)
            && j.completed_stage(&self.account.id, key)
                .map_err(AppError::Storage)?
                .is_none()
        {
            j.allocation_ready(&self.account.id)
                .map_err(AppError::Drive)?;
            j.parent_ready(&self.account.id, parent)
                .map_err(AppError::Drive)?;
        }
        let mut token = self.tokens.access_token(self.account).await?;
        token.stream_roots = Some(roots.clone());
        self.check_stage_source(file, generation)?;
        // An abrupt stop may leave the original stage after a durable
        // confirmation. Recheck only that exact revision. A newer edit of an
        // existing file remains separate work under the normal base checks.
        if pending.is_none()
            && let Some(journal) = self.drive.journal()
            && let Some(op) = journal
                .completed_stage(&self.account.id, key)
                .map_err(AppError::Storage)?
        {
            let same = match &file.target {
                StagedTarget::New { .. } => true,
                StagedTarget::Existing { id, base_version } => {
                    op.intent.item.as_ref() == Some(id)
                        && op.intent.revision.ends_with(&format!(":{base_version}"))
                }
            };
            if same {
                if op.intent.digest != digest {
                    return Err(AppError::Storage(PortError::isolation()));
                }
                pending = Some((journal, op));
            }
        }
        let fresh = pending.is_none();
        if let Some((journal, op)) = pending
            && matches!(op.phase.as_str(), "uncertain" | "confirmed")
        {
            let done = op.phase == "confirmed";
            if !done {
                journal.verify_upload(&op).map_err(AppError::Storage)?;
            }
            let probe_error = |e: PortError| {
                if done {
                    AppError::Drive(e)
                } else {
                    match journal.upload_failed(&op, e.upload_failure()) {
                        Ok(()) => AppError::Drive(e),
                        Err(err) => AppError::Storage(err),
                    }
                }
            };
            let target = &op.intent;
            let stamp = file
                .modified
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            match &file.target {
                StagedTarget::Existing { id, base_version }
                    if target.item.as_ref() == Some(id)
                        && target.action == "stream-update"
                        && !base_version.is_empty()
                        && target.revision.starts_with(&format!("{len}:{stamp}:"))
                        && target.revision.ends_with(&format!(":{base_version}"))
                        && target.parent.is_some()
                        && target.parent == file.expected_parent =>
                {
                    let item = self.drive.item(&token, id).await.map_err(probe_error)?;
                    if let Some(proof) = op.patch.as_ref()
                        && item.id == *id
                        && item.capabilities.edit
                        && self
                            .drive
                            .verified_patch(&token, proof, &item, &self.stage_sha256(key, len)?)
                            .await
                            .map_err(probe_error)?
                        && crate::ports::revision_evidence(&item)
                        && target.provider_name.as_ref() == Some(&item.name)
                        && file.name == item.name
                        && item.parents.as_slice() == target.parent.as_slice()
                        && let Some(parent) = &target.parent
                        && crate::ports::creation_route(self.drive, &token, parent, &proof.route)
                            .await
                            .map_err(probe_error)?
                            .root
                            == proof.root
                        && matches!(&item.kind,ItemKind::File{size,md5:Some(actual)} if *size==len && Some(actual)==digest.as_ref())
                        && self
                            .state
                            .table()
                            .staged
                            .get(key)
                            .is_some_and(|s| s.generation == generation && !s.file.editing)
                        && self.fingerprint(key, len).ok() == digest
                    {
                        if !done {
                            journal
                                .confirm_provider(&op, &item)
                                .map_err(AppError::Storage)?;
                        }
                        return Ok(Sent {
                            token,
                            item,
                            created: None,
                            current: None,
                            len,
                        });
                    }
                }
                StagedTarget::New { parent } if target.parent.as_ref() == Some(parent) => {
                    if let Some(id) = &op.planned
                        && target.action == "stream-create"
                        && target.revision == format!("{len}:{stamp}")
                        && target.provider_name.as_ref() == Some(&file.name)
                    {
                        let root = crate::ports::creation_root(self.drive, &token, parent)
                            .await
                            .map_err(probe_error)?;
                        if root.root.as_str() != target.drive {
                            return Err(probe_error(PortError::isolation()));
                        }
                        let observed = self.drive.creation_revision().map_err(probe_error)?;
                        let item = self
                            .drive
                            .recovery_binary(&token, id, &root, &self.stage_sha256(key, len)?)
                            .await
                            .map_err(probe_error)?
                            .0;
                        if item.id == *id
                            && item.name == file.name
                            && item.capabilities.edit
                            && item.parents.as_slice() == std::slice::from_ref(parent)
                            && crate::ports::revision_evidence(&item)
                            && matches!(&item.kind,ItemKind::File{size,md5:Some(actual)} if *size==len && Some(actual)==digest.as_ref())
                            && self.check_stage_source(file, generation).is_ok()
                            && self.fingerprint(key, len).ok() == digest
                        {
                            if crate::ports::receipt_route(
                                self.drive,
                                &token,
                                parent,
                                &target.route,
                            )
                            .await
                            .map_err(probe_error)?
                                != root
                            {
                                return Err(probe_error(PortError::isolation()));
                            }
                            self.drive
                                .publish_recovered(observed, &token, &item)
                                .await
                                .map_err(probe_error)?;
                            if self.check_stage_source(file, generation).is_err()
                                || self.fingerprint(key, len).ok() != digest
                            {
                                return Err(probe_error(PortError::isolation()));
                            }
                            if !done {
                                journal
                                    .confirm_provider(&op, &item)
                                    .map_err(AppError::Storage)?;
                            }
                            return Ok(Sent {
                                token,
                                item,
                                created: Some((parent.clone(), file.name.clone())),
                                current: None,
                                len,
                            });
                        }
                    }
                }
                _ => {}
            }
            if !done {
                journal.uncertain(&op).map_err(AppError::Storage)?;
            }
            return Err(AppError::Storage(PortError::isolation()));
        }
        // (parent and name of a new file, or the file to update), and what
        // the original file is now if this became a conflict copy.
        let (created, existing, current) = match &file.target {
            StagedTarget::Existing { id, base_version } => {
                if let Some(j) = self.drive.journal() {
                    j.check_request(&self.account.id).map_err(AppError::Drive)?;
                }
                let failed = |e: PortError| -> Result<PortError, AppError> {
                    if e.deferred_request() {
                        return Ok(e);
                    }
                    if let Some(journal) = self.drive.journal() {
                        let mut intent = crate::ports::Intent::provider(
                            &self.account.id,
                            "stream-update",
                            Some(id),
                            file.expected_parent.as_ref(),
                            "",
                        );
                        intent.provider_name = Some(file.name.clone());
                        intent.stage = Some(key.to_owned());
                        intent.digest = digest.clone();
                        intent.revision =
                            super::update_revision(len, file.modified, &file.name, base_version);
                        self.check_stage_source(file, generation)?;
                        let operation = journal.enqueue(intent).map_err(AppError::Storage)?;
                        let error = e.before_upload();
                        journal
                            .preflight_failed(&operation, error.upload_failure())
                            .map_err(AppError::Storage)?;
                        return Ok(error);
                    }
                    Ok(e)
                };
                let current = match self.drive.item(&token, id).await {
                    Ok(item) => item,
                    Err(e) => return Err(AppError::Drive(failed(e)?)),
                };
                if current.id != *id
                    || !self
                        .policy()?
                        .permits_provider(&current.name, &current.kind)
                    || !crate::ports::revision_evidence(&current)
                    || current.parents.len() != 1
                    || base_version.is_empty()
                    || base_version == "t0"
                    || base_version.starts_with("t0:")
                    || !current.capabilities.edit
                    || file
                        .expected_parent
                        .as_ref()
                        .is_none_or(|parent| !current.parents.contains(parent))
                {
                    return Err(AppError::Storage(PortError::isolation()));
                }
                if let Err(e) = self.check_folders(&token, &current.parents[0]).await {
                    return Err(match e {
                        AppError::Drive(cause) => AppError::Drive(failed(cause)?),
                        other => other,
                    });
                }
                if super::staged_version(&current) == *base_version {
                    if current.name != file.name {
                        return Err(AppError::Storage(PortError::isolation()));
                    }
                    if fresh
                        && matches!(&current.kind,ItemKind::File{size,md5:Some(hash)} if *size==len && Some(hash)==digest.as_ref())
                    {
                        self.check_stage_source(file, generation)?;
                        return Ok(Sent {
                            token,
                            item: current,
                            created: None,
                            current: None,
                            len,
                        });
                    }
                    (None, Some(current), None)
                } else {
                    let parent = current
                        .parents
                        .first()
                        .cloned()
                        .ok_or_else(|| AppError::Drive(PortError::new("file has no folder")))?;
                    if let Some(journal) = self.drive.journal() {
                        journal
                            .conflict(
                                &self.account.id,
                                Some(id),
                                std::path::Path::new(key),
                                "staged-divergence",
                                base_version,
                            )
                            .map_err(AppError::Storage)?;
                        return Err(AppError::Storage(PortError::isolation()));
                    }
                    let name = conflict_copy_name(&file.name, &self.conflict_label);
                    (Some((parent, name)), None, Some(current))
                }
            }
            StagedTarget::New { parent } => (Some((parent.clone(), file.name.clone())), None, None),
        };
        let parent = created
            .as_ref()
            .map(|(p, _)| p)
            .or(file.expected_parent.as_ref())
            .ok_or_else(|| AppError::Storage(PortError::isolation()))?;
        if created.is_some() {
            self.check_folders(&token, parent)
                .await
                .map_err(|e| self.parent_read_error(parent, e))?;
        }
        let target = match (&created, &existing) {
            (Some((parent, name)), _) => UploadTarget::New {
                parent,
                name,
                demand,
                planned: None,
            },
            (None, Some(item)) => UploadTarget::Existing(item, None),
            (None, None) => unreachable!("one of them is set"),
        };
        if self
            .state
            .table()
            .staged
            .get(key)
            .is_none_or(|s| s.file.editing || s.generation != generation)
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        self.check_stage_source(file, generation)?;
        let permitted = || {
            self.policy().is_ok_and(|p| {
                self.stage_permitted(&p, file).unwrap_or(false)
                    && created.as_ref().is_none_or(|(_, n)| p.permits(n, false))
            })
        };
        let open = || StagedReader {
            expected: file,
            permitted: &permitted,
            state: self.state,
            generation,
            stamp,
            digest: digest.clone(),
            staging: self.staging,
            key: key.to_owned(),
            offset: 0,
        };
        // The stage can change outside the in-memory generation counter.
        // Verify each whole block before exposing even a short prefix.
        let hashes = crate::ports::reviewed_blocks(
            open(),
            len,
            digest
                .as_deref()
                .ok_or_else(|| AppError::Storage(PortError::isolation()))?,
        )
        .await
        .map_err(AppError::Storage)?;
        let mut reader = crate::ports::ReviewedSource {
            inner: open(),
            hashes,
            buffer: Vec::new(),
            at: 0,
            check: || Ok(()),
        };
        reader.check_source().map_err(AppError::Storage)?;
        let item = self
            .drive
            .upload(&token, target, len, file.modified, &mut reader)
            .await
            .map_err(AppError::Drive)?;
        Ok(Sent {
            token,
            item,
            created,
            current,
            len,
        })
    }

    /// After an upload of an edit of `id` begun from version `replaced`, a
    /// staged file saved over it (see `rename`) began from that version too.
    /// It now continues from the uploaded one, so this upload is not taken
    /// for a change made in Drive by someone else.
    fn rebase(
        &self,
        id: &DriveItemId,
        replaced: &str,
        uploaded: &DriveItem,
    ) -> Result<(), AppError> {
        let _admission;
        let mut table = self.state.table();
        let Some(key) = table.staged_by_drive.get(id).cloned() else {
            return Ok(());
        };
        let Some(staging) = table.staged.get_mut(&key) else {
            return Ok(());
        };
        _admission = self.admit_effect()?;
        match &mut staging.file.target {
            StagedTarget::Existing { base_version, .. } if base_version == replaced => {
                *base_version = super::staged_version(uploaded);
            }
            _ => return Ok(()),
        }
        self.staging
            .update(&staging.file)
            .map_err(AppError::Storage)
    }

    fn fingerprint(&self, key: &str, len: u64) -> Result<String, AppError> {
        use md5::{Digest, Md5};
        let mut hash = Md5::new();
        self.hash_stage(key, len, |part| hash.update(part))?;
        Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }

    fn stage_sha256(&self, key: &str, len: u64) -> Result<String, AppError> {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        self.hash_stage(key, len, |part| hash.update(part))?;
        Ok(format!("{:x}", hash.finalize()))
    }

    fn hash_stage(&self, key: &str, len: u64, mut feed: impl FnMut(&[u8])) -> Result<(), AppError> {
        let mut offset = 0;
        while offset < len {
            let part = self
                .staging
                .read_at(key, offset, (len - offset).min(1 << 20) as usize)
                .map_err(AppError::Storage)?;
            if part.is_empty() {
                return Err(AppError::Storage(PortError::isolation()));
            }
            offset += part.len() as u64;
            feed(&part);
        }
        if offset != len || self.staging.len(key).map_err(AppError::Storage)? != len {
            return Err(AppError::Storage(PortError::isolation()));
        }
        Ok(())
    }

    /// Records an upload. `current` is the original file when the upload
    /// became a conflict copy.
    fn finish_upload(
        &self,
        key: &str,
        generation: u64,
        item: &DriveItem,
        current: Option<&DriveItem>,
        len: u64,
    ) -> Result<(), AppError> {
        if let Some(journal) = self.drive.journal() {
            journal.check().map_err(AppError::Storage)?;
        }
        // The generation check, local bytes, confirmed cache and cleanup form
        // one critical section with write and resize. No network I/O here.
        let _admission;
        let mut table = self.state.table();
        let Some(staging) = table.staged.get_mut(key) else {
            return Ok(());
        };
        if staging.file.editing {
            return Err(AppError::Storage(PortError::isolation()));
        }
        if staging.generation == generation {
            if self.drive.journal().is_some() && self.fingerprint(key, len)? != version_of(item) {
                return Err(AppError::Storage(PortError::isolation()));
            }
            if current.is_none() {
                self.cache_staged(key, item, len);
            }
        }
        _admission = self.admit_effect()?;
        if staging.generation != generation {
            // Written to during the upload: keep it staged, as an edit of what
            // was just uploaded.
            staging.uploaded = generation;
            staging.file.name = item.name.clone();
            staging.file.expected_parent = item.parents.first().cloned();
            let previous = std::mem::replace(
                &mut staging.file.target,
                StagedTarget::Existing {
                    id: item.id.clone(),
                    base_version: super::staged_version(item),
                },
            );
            let file = staging.file.clone();
            // Listing the folder must show this staged content, not Drive's.
            if let StagedTarget::Existing { id, .. } = previous {
                table.staged_by_drive.remove(&id);
            }
            table
                .staged_by_drive
                .insert(item.id.clone(), key.to_owned());
            return self.staging.update(&file).map_err(AppError::Storage);
        }
        let staging = table.staged.remove(key).expect("checked above");
        if let StagedTarget::Existing { id, .. } = &staging.file.target {
            table.staged_by_drive.remove(id);
        }
        if let Some(node) = table.node_of_staged(key) {
            let shown = current.unwrap_or(item);
            table.observed.insert(node, shown.clone());
            if let Some(content) = content_of(shown) {
                table.nodes.insert(
                    node,
                    Node {
                        content,
                        modified: shown.modified,
                    },
                );
            }
            let dirs: Vec<NodeId> = table
                .by_key
                .iter()
                .filter(|(_, n)| **n == node)
                .map(|((dir, _), _)| *dir)
                .collect();
            for dir in dirs {
                table.by_key.insert((dir, shown.id.to_string()), node);
                table.invalidate(dir);
            }
        }
        drop(table);
        self.staging.remove(key).map_err(AppError::Storage)
    }

    /// Puts uploaded content in the block cache, so reading it back does not
    /// download it again. Best effort.
    fn cache_staged(&self, key: &str, item: &DriveItem, len: u64) {
        let block_size = self.state.config.block_size;
        let version = version_of(item);
        for index in 0..len.div_ceil(block_size) {
            let Ok(data) = self
                .staging
                .read_at(key, index * block_size, block_size as usize)
            else {
                return;
            };
            let block = BlockKey {
                account: self.account.id.clone(),
                file: item.id.clone(),
                version: version.clone(),
                index,
            };
            if self.cache.put(&block, &data).is_err() {
                return;
            }
        }
    }

    pub(super) async fn trash_item(
        &self,
        node: NodeId,
        id: &DriveItemId,
        parent: &DriveItemId,
        scope: crate::ports::TrashScope,
    ) -> Result<Retiring<'_>, StreamError> {
        let clean = self.staged_key(node).ok();
        let original = self
            .state
            .table()
            .observed
            .get(&node)
            .cloned()
            .ok_or(StreamError::NotPermitted)?;
        if original.id != *id
            || !crate::ports::revision_evidence(&original)
            || original.parents.as_slice() != std::slice::from_ref(parent)
        {
            return Err(StreamError::NotPermitted);
        }
        let token = self.tokens.access_token(self.account).await?;
        self.check_folders(&token, parent).await?;
        let current = self.drive.item(&token, id).await.map_err(AppError::Drive)?;
        if original != current
            || !current.capabilities.trash
            || !self
                .policy()?
                .permits(&current.name, current.kind == ItemKind::Folder)
        {
            return Err(StreamError::NotPermitted);
        }
        let reservation = Retiring::new(self.state);
        // The visible list omits filtered children. Check every member of
        // the twice-verified tree before reserving it for a Trash request.
        let protect = |entries: &[DriveItem]| {
            let policy = self.policy().map_err(|_| PortError::isolation())?;
            if entries.iter().any(|entry| {
                let folder = entry.kind == ItemKind::Folder;
                !policy.permits_provider(&entry.name, &entry.kind)
                    || entry.parents.iter().any(|parent| {
                        !self
                            .assigned_permitted(&policy, &entry.id, parent, folder)
                            .unwrap_or(false)
                    })
            }) {
                return Err(PortError::isolation());
            }
            let ids: Vec<_> = entries.iter().map(|entry| entry.id.clone()).collect();
            reservation.reserve(&ids, self.staging, clean.as_deref())
        };
        let result = self
            .drive
            .trash_protected(&token, &original, parent, scope, &protect)
            .await;
        // A later failure selecting the desktop Trash entry must not make
        // the pre-Trash revision writable again when the reservation drops.
        reservation.withdraw();
        result.map_err(AppError::Drive)?;
        Ok(reservation)
    }

    pub(super) fn protect_stage(&self, key: &str) -> Result<(), StreamError> {
        self.state.table().check_stage(key)?;
        if self
            .state
            .table()
            .staged
            .get(key)
            .is_some_and(|s| s.file.editing)
        {
            return Err(StreamError::NotPermitted);
        }
        if let Some(journal) = self.drive.journal() {
            journal.check().map_err(AppError::Storage)?;
            let table = self.state.table();
            if table.uploading.contains_key(key) || table.staged.get(key).is_some_and(|s| s.dirty())
            {
                return Err(StreamError::NotPermitted);
            }
        }
        Ok(())
    }

    pub(super) fn drop_staged(&self, key: &str) -> Result<(), StreamError> {
        self.protect_stage(key)?;
        let mut update = self.begin_view_update()?;
        self.discard_stage(&mut update, key)
    }

    // A desktop Trash move must not lose its readable stage between two
    // separate admissions for cleanup and replacement of the same node.
    pub(super) fn discard_stage(
        &self,
        update: &mut super::ViewUpdate<'_>,
        key: &str,
    ) -> Result<(), StreamError> {
        let table = &mut *update.table;
        if table.staged.get(key).is_some_and(|s| s.file.editing)
            || self.drive.journal().is_some()
                && (table.uploading.contains_key(key)
                    || table.staged.get(key).is_none_or(Staging::dirty))
        {
            return Err(StreamError::NotPermitted);
        }
        self.staging.remove(key).map_err(AppError::Storage)?;
        table.read_only_stages.remove(key);
        if let Some(staging) = table.staged.remove(key)
            && let StagedTarget::Existing { id, .. } = staging.file.target
        {
            table.staged_by_drive.remove(&id);
        }
        Ok(())
    }

    // Keep both the table and admission until the edit marker, byte write,
    // sync and publication are complete. No network waits inside the edit.
    fn begin_edit(&self, staging: &mut Staging) -> Result<(), AppError> {
        if staging.file.editing {
            return Err(AppError::Storage(PortError::isolation()));
        }
        staging.file.editing = true;
        self.staging
            .update(&staging.file)
            .map_err(AppError::Storage)
    }

    fn publish_edit(&self, staging: &mut Staging) -> Result<(), AppError> {
        let generation = staging
            .generation
            .checked_add(1)
            .ok_or_else(|| AppError::Storage(PortError::isolation()))?;
        let mut file = staging.file.clone();
        file.pending = true;
        file.editing = false;
        file.modified = SystemTime::now();
        self.staging.update(&file).map_err(AppError::Storage)?;
        staging.file = file;
        staging.generation = generation;
        staging.changed = Instant::now();
        Ok(())
    }

    fn resize(&self, key: &str, len: u64) -> Result<(), StreamError> {
        let _admission;
        let mut table = self.state.table();
        table.check_stage(key)?;
        let staging = table.staged.get_mut(key).ok_or(StreamError::NotFound)?;
        _admission = self.admit_effect()?;
        self.begin_edit(staging)?;
        self.staging.set_len(key, len).map_err(AppError::Storage)?;
        self.publish_edit(staging)?;
        staging.len = len;
        Ok(())
    }

    fn staged_file(&self, key: &str) -> Option<StagedFile> {
        let table = self.state.table();
        table.staged.get(key).map(|s| s.file.clone())
    }

    fn staged_target(&self, key: &str) -> Option<StagedTarget> {
        let table = self.state.table();
        table.staged.get(key).map(|s| s.file.target.clone())
    }

    fn staged_key(&self, node: NodeId) -> Result<String, StreamError> {
        match self.state.table().content(node) {
            Some(Content::Staged(key)) => Ok(key),
            Some(_) => Err(StreamError::NotPermitted),
            None => Err(StreamError::NotFound),
        }
    }

    /// The Drive folder behind a node; only real folders can hold files.
    pub(super) fn folder_of(&self, dir: NodeId) -> Result<DriveItemId, StreamError> {
        let table = self.state.table();
        if table.withdrawn.contains_key(&dir) {
            return Err(StreamError::NotPermitted);
        }
        match table.content(dir) {
            Some(Content::Folder(id)) => Ok(id),
            Some(Content::Root | Content::SharedDrives) => Err(StreamError::NotPermitted),
            Some(_) => Err(StreamError::NotDir),
            None => Err(StreamError::NotFound),
        }
    }

    /// Unique across restarts: the mount time plus a counter.
    fn new_key(&self) -> String {
        let mounted = self
            .state
            .mounted_at
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let mut table = self.state.table();
        let n = table.next;
        table.next += 1;
        format!("{mounted:x}-{n}")
    }
}
