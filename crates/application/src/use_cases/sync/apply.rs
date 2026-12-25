//! Apply a plan. Ambiguous writes stop the pass and require reconciliation.
//! Independent preparation failures block their affected paths.
//!
//! An item whose local move failed is left alone for the rest of the sync:
//! its other operations were planned for the path it did not reach, where
//! another item's file may still be. For the same reason a download only
//! ever replaces the item's own copy.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use revolution_drive_domain::local_name::{drive_name, google_doc_shortcut};
use revolution_drive_domain::{Account, DriveItem, DriveItemId, ItemKind};

use super::plan::{Op, is_aside, replace_prefix};
use super::remote::Wanted;
use super::{ConflictReason, SyncProgress, SyncReport};
use crate::ports::{
    Authenticator, CredentialStore, DriveService, FileWriter, LocalFileSystem, LocalMetadata,
    PortError, SyncStateStore, SyncedItem, SyncedKind, UploadTarget,
};
use crate::ports::{Intent, Mapping, Operation};
use crate::use_cases::local_copies::{Removal, remove_local_copy};
use crate::{AppError, TokenProvider};

pub(super) fn revision(item: &SyncedItem) -> String {
    item.revision()
}

pub(super) struct Executor<'a, A, C, D, F, T> {
    pub current_policy: &'a (dyn Fn() -> bool + Sync),
    pub reviewed: HashMap<DriveItemId, crate::ports::Reviewed>,
    pub active: Option<Operation>,
    pub ready_creates: usize,
    pub queued: Option<Operation>,
    pub protected: Vec<crate::ports::ConflictHold>,
    pub effects: Vec<Mapping>,
    pub tokens: &'a TokenProvider<A, C>,
    pub drive: &'a D,
    pub fs: &'a F,
    pub store: &'a T,
    pub account: &'a Account,
    pub confirmed: &'a [(revolution_drive_domain::AccountId, SyncedItem)],
    /// Absolute account folder; every other path is relative to it.
    pub dir: PathBuf,
    pub remote: BTreeMap<DriveItemId, Wanted>,
    pub observed: HashSet<DriveItemId>,
    pub state: HashMap<DriveItemId, SyncedItem>,
    /// Drive folder id for each local folder path.
    pub folders: BTreeMap<PathBuf, DriveItemId>,
    pub report: SyncReport,
    pub progress: SyncProgress,
    /// Items whose local move failed, and what is inside such folders.
    pub held: HashSet<DriveItemId>,
}

impl<A, C, D, F, T> Executor<'_, A, C, D, F, T>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
    F: LocalFileSystem,
    T: SyncStateStore,
{
    pub async fn run(
        &mut self,
        ops: Vec<Op>,
        on_progress: &(dyn Fn(&SyncProgress) + Sync),
    ) -> Result<(), AppError> {
        for op in &ops {
            match op {
                Op::Download(id) | Op::DownloadOrAdopt(id) => {
                    self.progress.files_total += 1;
                    self.progress.bytes_total +=
                        self.remote.get(id).map_or(0, |w| file_size(&w.item));
                }
                Op::UploadNew { path, .. } | Op::UploadUpdate { path, .. } => {
                    self.progress.files_total += 1;
                    let meta = self.fs.metadata(&self.dir.join(path)).ok().flatten();
                    self.progress.bytes_total += meta.map_or(0, |m| m.size);
                }
                _ => {}
            }
        }
        on_progress(&self.progress);
        let mut allowed_parents = HashMap::new();
        let mut blocked: Vec<PathBuf> = Vec::new();
        let mut recreated = HashSet::new();
        let assigned = self
            .store
            .journal()
            .map(|j| j.pending(&self.account.id))
            .transpose()
            .map_err(AppError::Storage)?
            .unwrap_or_default()
            .into_iter()
            .filter(|op| op.planned.is_some() || op.attempts != 0)
            .map(|op| op.intent.path)
            .collect::<HashSet<_>>();
        let mut remaining = ops.into_iter();
        while let Some(op) = remaining.next() {
            self.check_policy()?;
            let counted = matches!(
                op,
                Op::Download(_)
                    | Op::DownloadOrAdopt(_)
                    | Op::UploadNew { .. }
                    | Op::UploadUpdate { .. }
            );
            let label = op_path(&op, &self.remote);
            let item = op_item(&op).cloned();
            let saved = item.as_ref().and_then(|id| self.state.get(id));
            let affected = self.protected.iter().any(|hold| {
                let touches = |path: &PathBuf| hold.protects(item.as_ref(), path);
                label.as_ref().is_some_and(touches)
                    || saved.is_some_and(|row| touches(&row.path))
                    || matches!(&op,Op::MoveLocal{from,..} if touches(from))
            });
            if affected && !matches!(&op, Op::Keep { .. }) {
                continue;
            }
            if let Op::Keep { path, reason } = &op
                && self
                    .report
                    .conflicts
                    .iter()
                    .any(|c| c.path == self.dir.join(path) && c.reason == *reason)
            {
                continue;
            }
            let held = op_item(&op).is_some_and(|id| self.held.contains(id))
                || label
                    .as_ref()
                    .is_some_and(|p| blocked.iter().any(|parent| p.starts_with(parent)));
            let updating = matches!(&op, Op::UploadUpdate { .. });
            let allocating = matches!(&op, Op::UploadNew { .. } | Op::MakeRemoteDir { .. });
            let failed_move = match &op {
                Op::MoveLocal { id, from, .. } => Some((id.clone(), from.clone())),
                Op::Trash(id) => self.state.get(id).map(|s| (id.clone(), s.path.clone())),
                _ => None,
            };
            let previous_revision = saved.map(revision);
            let previous_path = saved.map(|entry| entry.path.clone());
            let prior = self.report.conflicts.len();
            let needs_id =
                !held && allocating && label.as_ref().is_some_and(|p| !assigned.contains(p));
            let allocation_error = if needs_id {
                self.store
                    .journal()
                    .and_then(|j| j.allocation_ready(&self.account.id).err())
            } else {
                None
            };
            if needs_id && allocation_error.is_none() {
                let mut ready = HashSet::new();
                for candidate in std::iter::once(&op).chain(remaining.as_slice()) {
                    let (Op::UploadNew { path, .. } | Op::MakeRemoteDir { path, .. }) = candidate
                    else {
                        continue;
                    };
                    if !assigned.contains(path)
                        && !blocked.iter().any(|b| path.starts_with(b))
                        && !self.protected.iter().any(|h| h.protects(None, path))
                        && self.folder_id(path).is_ok_and(|id| {
                            self.remote
                                .get(&id)
                                .is_some_and(|p| p.item.capabilities.edit)
                        })
                        && self.fs.metadata(&self.dir.join(path)).is_ok_and(|m| {
                            m.is_some_and(|m| {
                                m.inode != 0
                                    && m.is_dir == matches!(candidate, Op::MakeRemoteDir { .. })
                            })
                        })
                    {
                        let id = self.folder_id(path)?;
                        if let Some(journal) = self.store.journal() {
                            if !allowed_parents.contains_key(&id) {
                                let token = self.tokens.access_token(self.account).await?;
                                let allowed = crate::ports::check_destination(
                                    self.drive,
                                    journal,
                                    &self.account.id,
                                    &token,
                                    &id,
                                )
                                .await
                                .is_ok();
                                allowed_parents.insert(id.clone(), allowed);
                            }
                            if allowed_parents.get(&id) != Some(&true) {
                                continue;
                            }
                        }
                        ready.insert(path);
                        if ready.len() == 100 {
                            break;
                        }
                    }
                }
                self.ready_creates = ready.len();
            }
            let result = if held {
                Ok(())
            } else if let Some(e) = allocation_error {
                Err(AppError::Drive(e))
            } else {
                self.apply(op).await
            };
            if let Some(journal) = self.store.journal() {
                for conflict in &self.report.conflicts[prior..] {
                    let relative = conflict
                        .path
                        .strip_prefix(&self.dir)
                        .map_err(|_| AppError::Storage(PortError::isolation()))?;
                    if conflict.reason == ConflictReason::DeletionUnconfirmed
                        && recreated.contains(relative)
                    {
                        // This pass already verified and acknowledged recreation.
                        // Keep the immediate warning without reopening the prompt.
                        continue;
                    }
                    let record = item
                        .as_ref()
                        .and_then(|id| self.state.get(id))
                        .or_else(|| self.state.values().find(|saved| saved.path == relative));
                    let owner = item.as_ref().or_else(|| record.map(|s| &s.id)).or_else(|| {
                        self.remote
                            .values()
                            .find(|entry| entry.path == relative)
                            .map(|entry| &entry.item.id)
                    });
                    let reason = match conflict.reason {
                        ConflictReason::LocalVersion => "local-version",
                        ConflictReason::DeletionUnconfirmed => "deletion-unconfirmed",
                        ConflictReason::TypeClash => "type-clash",
                        ConflictReason::CannotDelete => "cannot-delete",
                        ConflictReason::ReadOnly => "read-only",
                        ConflictReason::RemoteDeletion => "remote-deletion",
                    };
                    let mut revision = previous_revision
                        .clone()
                        .or_else(|| record.map(revision))
                        .unwrap_or_default();
                    // A planned parent move can change the displayed path before the
                    // mapping moves. Store the prompt against the committed revision.
                    let coordinate = if matches!(
                        conflict.reason,
                        ConflictReason::DeletionUnconfirmed | ConflictReason::CannotDelete
                    ) {
                        previous_path.as_deref().unwrap_or(relative)
                    } else {
                        let inode = self
                            .fs
                            .metadata(&conflict.path)
                            .ok()
                            .flatten()
                            .map_or(0, |m| m.inode);
                        let digest = if inode != 0 {
                            self.fs.cleanup_digest(&conflict.path).ok()
                        } else {
                            None
                        };
                        revision = format!(
                            "inode={inode}:digest={}:{revision}",
                            digest.as_deref().unwrap_or_default()
                        );
                        self.protected.push(crate::ports::ConflictHold {
                            item: owner.cloned(),
                            path: relative.to_owned(),
                            inode,
                            digest,
                            reason: reason.into(),
                        });
                        relative
                    };
                    journal
                        .conflict(&self.account.id, owner, coordinate, reason, &revision)
                        .map_err(AppError::Storage)?;
                }
                if let Some(active) = self.active.take() {
                    if let Err(error) = result {
                        if active.budgeted() {
                            let failure = match &error {
                                AppError::Drive(e) => e.upload_failure(),
                                // A contradictory receipt is positive evidence
                                // of an identity problem. A later matching item
                                // cannot silently override it.
                                AppError::Storage(_) if active.planned.is_some() => {
                                    crate::ports::UploadFailure {
                                        permanent: true,
                                        ..PortError::isolation().upload_failure()
                                    }
                                }
                                _ => PortError::isolation().upload_failure(),
                            };
                            journal
                                .upload_failed(&active, failure)
                                .map_err(AppError::Storage)?;
                            blocked.push(active.intent.path.clone());
                            self.report
                                .failures
                                .push((self.dir.join(active.intent.path), error));
                            self.effects.clear();
                            continue;
                        }
                        journal.uncertain(&active).map_err(AppError::Storage)?;
                        self.report
                            .file_failures
                            .push((active.intent.path.clone(), active.id.clone()));
                        let path = self.dir.join(active.intent.path);
                        self.report.failures.push((path, error));
                        break;
                    }
                    if active.intent.action == "remove-local" && self.effects.is_empty() {
                        journal.preserved(&active).map_err(AppError::Storage)?;
                        continue;
                    }
                    let id = active
                        .intent
                        .item
                        .as_ref()
                        .or_else(|| {
                            self.effects.iter().find_map(|effect| match effect {
                                Mapping::Save(item) => Some(&item.id),
                                Mapping::Remove(_) => None,
                            })
                        })
                        .ok_or_else(|| AppError::Storage(PortError::isolation()))?;
                    journal
                        .confirm(&active, id, &self.effects)
                        .map_err(AppError::Storage)?;
                    if active.intent.action == "mkdir-local" {
                        recreated.insert(active.intent.path.clone());
                    }
                    self.effects.clear();
                }
            }
            match result {
                Ok(()) => {}
                // Bookkeeping failures make the state unreliable: stop.
                Err(e @ AppError::Storage(_)) if label.is_none() => return Err(e),
                Err(e) => {
                    if let Some((id, from)) = failed_move {
                        self.hold(&id, &from);
                    }
                    if let Some(path) = &label {
                        blocked.push(path.clone());
                    }
                    if !(allocating || updating && matches!(&e, AppError::Drive(_)))
                        && let Some(path) = &label
                    {
                        let proof = item
                            .as_ref()
                            .and_then(|id| self.remote.get(id))
                            .map(|row| &row.item);
                        self.report
                            .file_failures
                            .push((path.clone(), format!("{item:?}{proof:?}")));
                    }
                    let path = self.dir.join(label.unwrap_or_default());
                    self.report.failures.push((path, e));
                }
            }
            if counted {
                self.progress.files_done += 1;
                on_progress(&self.progress);
            }
        }
        Ok(())
    }

    fn check_policy(&self) -> Result<(), AppError> {
        if !(self.current_policy)() {
            return Err(AppError::Storage(PortError::isolation()));
        }
        Ok(())
    }
    fn begin(
        &mut self,
        action: &str,
        id: Option<&DriveItemId>,
        parent: Option<&DriveItemId>,
        path: &Path,
        digest: Option<String>,
    ) -> Result<(), AppError> {
        self.begin_checked(action, id, parent, path, digest, None)
    }

    fn selected_route(
        &self,
        parent: Option<&DriveItemId>,
        drive: &str,
    ) -> Result<Vec<DriveItemId>, AppError> {
        let mut route = Vec::new();
        let mut id = parent.ok_or_else(|| AppError::Storage(PortError::isolation()))?;
        let selected = &self
            .remote
            .get(id)
            .ok_or_else(|| AppError::Storage(PortError::isolation()))?
            .selection;
        loop {
            let w = self
                .remote
                .get(id)
                .ok_or_else(|| AppError::Storage(PortError::isolation()))?;
            if route.len() >= 256
                || route.contains(id)
                || w.drive != drive
                || w.item.kind != ItemKind::Folder
            {
                return Err(AppError::Storage(PortError::isolation()));
            }
            route.push(id.clone());
            if id == selected {
                break;
            }
            let [ancestor] = w.item.parents.as_slice() else {
                return Err(AppError::Storage(PortError::isolation()));
            };
            id = ancestor;
        }
        Ok(route)
    }

    fn begin_checked(
        &mut self,
        action: &str,
        id: Option<&DriveItemId>,
        parent: Option<&DriveItemId>,
        path: &Path,
        digest: Option<String>,
        source: Option<&LocalMetadata>,
    ) -> Result<(), AppError> {
        let Some(journal) = self.store.journal() else {
            return Ok(());
        };
        let op = self.enqueue_checked(action, id, parent, path, digest, source)?;
        if matches!(action, "create" | "mkdir") {
            self.queued = Some(op);
            return Ok(());
        }
        journal.dispatch(&op).map_err(AppError::Storage)?;
        self.active = Some(op);
        Ok(())
    }

    fn enqueue_checked(
        &mut self,
        action: &str,
        id: Option<&DriveItemId>,
        parent: Option<&DriveItemId>,
        path: &Path,
        digest: Option<String>,
        source: Option<&LocalMetadata>,
    ) -> Result<Operation, AppError> {
        let journal = self
            .store
            .journal()
            .ok_or_else(|| AppError::Storage(PortError::isolation()))?;
        if self.active.is_some() {
            return Err(AppError::Storage(PortError::isolation()));
        }
        let saved = id.and_then(|i| self.state.get(i));
        let drive = id
            .or(parent)
            .and_then(|i| self.remote.get(i))
            .map(|w| w.drive.clone())
            .or_else(|| saved.map(|s| s.selection.to_string()))
            .ok_or_else(|| AppError::Storage(PortError::isolation()))?;
        let revision = if action == "create" {
            let meta = self.local_meta(path)?;
            if meta.is_dir || meta.inode == 0 {
                return Err(AppError::Storage(PortError::isolation()));
            }
            format!("source:{}:{}:{:?}", meta.inode, meta.size, meta.modified)
        } else if action == "mkdir" {
            let meta = self.local_meta(path)?;
            if !meta.is_dir || meta.inode == 0 {
                return Err(AppError::Storage(PortError::isolation()));
            }
            format!("directory/1/{}/{}", meta.device, meta.inode)
        } else {
            saved.map(revision).unwrap_or_default()
        };
        let remote = id
            .and_then(|id| self.remote.get(id))
            .map(|entry| &entry.item);
        // Local projections can be truncated, numbered or contain replacement
        // characters. Keep the actual provider coordinate for reconciliation.
        let provider_name = match action {
            "move" | "mkdir" | "create" => {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or_else(|| AppError::Storage(PortError::isolation()))?;
                Some(remote.map_or_else(|| name.to_owned(), |item| drive_name(name, &item.kind)))
            }
            _ => remote.map(|item| item.name.clone()),
        };
        let parent = parent.or_else(|| {
            remote.and_then(|item| match item.parents.as_slice() {
                [only] => Some(only),
                _ => None,
            })
        });
        if let Some(expected) = source
            && self.local_meta(path)? != *expected
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        let route = if matches!(action, "create" | "mkdir") {
            self.selected_route(parent, &drive)?
        } else {
            Vec::new()
        };
        let intent = Intent {
            route,
            source: source.filter(|_| action == "update").map(Into::into),
            account: self.account.id.clone(),
            drive,
            item: id.cloned(),
            parent: parent.cloned(),
            replacement: None,
            provider_name,
            action: action.into(),
            path: path.into(),
            revision,
            digest,
            stage: None,
            version: None,
        };
        self.check_policy()?;
        let op = journal.enqueue(intent).map_err(AppError::Storage)?;
        self.check_policy()?;
        if let Some(expected) = source
            && self.local_meta(path)? != *expected
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        Ok(op)
    }

    async fn confirm_route(
        &self,
        token: &crate::ports::AccessToken,
        item: &DriveItem,
        selection: &DriveItemId,
    ) -> Result<(), AppError> {
        let Some(journal) = self.store.journal() else {
            return Ok(());
        };
        let op = journal.sending(&item.id).map_err(AppError::Storage)?;
        let route = op
            .patch
            .as_ref()
            .map_or(&op.intent.route, |proof| &proof.route);
        let parent = op
            .intent
            .parent
            .as_ref()
            .ok_or_else(|| AppError::Storage(PortError::isolation()))?;
        if route.last() != Some(selection) || route.first() != Some(parent) {
            return Err(AppError::Drive(PortError::isolation()));
        }
        let root = if op.planned.is_some() {
            crate::ports::receipt_route(self.drive, token, parent, route).await
        } else {
            crate::ports::creation_route(self.drive, token, parent, route).await
        }
        .map_err(|e| AppError::Drive(e.after_dispatch()))?;
        if root.root.as_str() != op.intent.drive {
            return Err(AppError::Drive(PortError::isolation()));
        }
        self.check_policy()
    }
    async fn reserve_create(
        &mut self,
        token: &crate::ports::AccessToken,
        path: &Path,
        source: &LocalMetadata,
    ) -> Result<Option<DriveItemId>, AppError> {
        let Some(journal) = self.store.journal() else {
            return Ok(None);
        };
        let queued = self
            .queued
            .take()
            .ok_or_else(|| AppError::Storage(PortError::isolation()))?;
        let parent = queued
            .intent
            .parent
            .clone()
            .ok_or_else(|| AppError::Storage(PortError::isolation()))?;
        crate::ports::check_destination(self.drive, journal, &self.account.id, token, &parent)
            .await
            .map_err(AppError::Drive)?;
        let root = crate::ports::creation_route(self.drive, token, &parent, &queued.intent.route)
            .await
            .map_err(AppError::Drive)?;
        if queued.intent.route.is_empty() || root.root.as_str() != queued.intent.drive {
            return Err(AppError::Storage(PortError::isolation()));
        }
        self.check_policy()?;
        if self.local_meta(path)? != *source {
            return Err(AppError::Storage(PortError::isolation()));
        }
        let op = token
            .bind_create(self.drive, journal, queued, self.ready_creates, |id| {
                std::future::ready(Ok(self.observed.contains(&id)
                    || self.state.contains_key(&id)
                    || self.remote.contains_key(&id)))
            })
            .await
            .map_err(AppError::Drive)?;
        self.check_policy()?;
        let current = crate::ports::creation_route(self.drive, token, &parent, &op.intent.route)
            .await
            .map_err(AppError::Drive)?;
        crate::ports::check_destination(self.drive, journal, &self.account.id, token, &parent)
            .await
            .map_err(AppError::Drive)?;
        self.check_policy()?;
        if current.root != root.root
            || self.local_meta(path)? != *source
            || op.planned.as_ref().is_none_or(|id| {
                self.observed.contains(id)
                    || self.remote.contains_key(id)
                    || self.state.contains_key(id)
            })
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        journal.dispatch(&op).map_err(AppError::Storage)?;
        let planned = op.planned.clone();
        self.active = Some(op);
        Ok(planned)
    }

    fn save(&mut self, item: &SyncedItem) -> Result<(), AppError> {
        if self.active.is_some() {
            self.effects.push(Mapping::Save(item.clone()));
            Ok(())
        } else {
            self.store
                .upsert(&self.account.id, item)
                .map_err(AppError::Storage)
        }
    }

    async fn apply(&mut self, op: Op) -> Result<(), AppError> {
        match op {
            Op::Forget(id) => self.forget(&id),
            Op::Keep { path, reason } => {
                self.report.conflict(self.dir.join(path), reason);
                Ok(())
            }
            Op::RemoveLocal { id, path } => self.remove_local(&id, &path),
            Op::Trash(id) => self.trash(&id).await,
            Op::MoveLocal { id, from, to } => self.move_local(&id, &from, &to),
            Op::MoveRemote { id, to } => self.move_remote(&id, &to).await,
            Op::MakeLocalDir(id) => self.make_local_dir(&id),
            Op::MakeRemoteDir { path, selection } => self.make_remote_dir(&path, &selection).await,
            Op::Download(id) => self.download(&id).await,
            Op::DownloadOrAdopt(id) => self.download_or_adopt(&id).await,
            Op::UploadUpdate { id, path } => {
                let w = self.wanted(&id)?.clone();
                let selection = w.selection.clone();
                // Editor replace and timestamp changes can leave every byte intact.
                if let ItemKind::File {
                    md5: Some(expected),
                    ..
                } = &w.item.kind
                {
                    let before = self.local_meta(&path)?;
                    let actual = self
                        .fs
                        .md5_hex(&self.dir.join(&path))
                        .await
                        .map_err(AppError::Storage)?;
                    if &actual == expected {
                        let after = self.local_meta(&path)?;
                        if before.modified != after.modified
                            || before.inode != after.inode
                            || before.size != after.size
                        {
                            return Err(AppError::Storage(PortError::new(
                                "local.changed_while_reading",
                            )));
                        }
                        if let Some(journal) = self.store.journal()
                            && let Some(prior) = self.state.get(&id)
                            && prior.path == path
                            && prior.selection == selection
                        {
                            let token = self.tokens.access_token(self.account).await?;
                            if after.inode == 0
                                || after.size != file_size(&w.item)
                                || self
                                    .drive
                                    .item(&token, &id)
                                    .await
                                    .map_err(AppError::Drive)?
                                    != w.item
                                || self
                                    .fs
                                    .md5_hex(&self.dir.join(&path))
                                    .await
                                    .map_err(AppError::Storage)?
                                    != actual
                                || self.local_meta(&path)? != after
                            {
                                return Err(AppError::Storage(PortError::isolation()));
                            }
                            let verified = baseline(&w.item, &selection, &path, &after);
                            journal
                                .adopt(&self.account.id, prior, &verified, &actual)
                                .map_err(AppError::Storage)?;
                            self.state.insert(id, verified);
                            return Ok(());
                        }
                        return self.record(&w.item, &selection, &path, &after);
                    }
                } else {
                    // Without a Drive digest we cannot distinguish a real
                    // edit from an identical replacement. Keep both versions.
                    self.report
                        .conflict(self.dir.join(&path), ConflictReason::LocalVersion);
                    return Ok(());
                }
                if self
                    .state
                    .get(&id)
                    .is_some_and(|prior| prior.local_inode == 0)
                {
                    self.report
                        .conflict(self.dir.join(&path), ConflictReason::LocalVersion);
                    return Ok(());
                }
                self.upload(UploadKind::Update(&id), &path, &selection)
                    .await
            }
            Op::UploadNew { path, selection } => {
                self.upload(UploadKind::New, &path, &selection).await
            }
            Op::Record(id) => {
                let w = self.wanted(&id)?.clone();
                let meta = self.local_meta(&w.path)?;
                self.record(&w.item, &w.selection, &w.path, &meta)
            }
        }
    }

    fn wanted(&self, id: &DriveItemId) -> Result<&Wanted, AppError> {
        self.remote
            .get(id)
            .ok_or_else(|| AppError::Drive(PortError::new(format!("no longer in Drive: {id}"))))
    }

    fn local_meta(&self, path: &Path) -> Result<LocalMetadata, AppError> {
        self.fs
            .metadata(&self.dir.join(path))
            .map_err(AppError::Storage)?
            .ok_or_else(|| {
                AppError::Storage(PortError::new(format!("{} disappeared", path.display())))
            })
    }

    fn folder_id(&self, path: &Path) -> Result<DriveItemId, AppError> {
        path.parent()
            .and_then(|parent| self.folders.get(parent))
            .cloned()
            .ok_or_else(|| {
                AppError::Drive(PortError::new(format!(
                    "no Drive folder for {}",
                    path.display()
                )))
            })
    }

    fn forget(&mut self, id: &DriveItemId) -> Result<(), AppError> {
        self.state.remove(id);
        if self.active.is_some() {
            self.effects.push(Mapping::Remove(id.clone()));
            return Ok(());
        }
        self.store
            .remove(&self.account.id, id)
            .map_err(AppError::Storage)
    }

    fn record(
        &mut self,
        item: &DriveItem,
        selection: &DriveItemId,
        path: &Path,
        local: &LocalMetadata,
    ) -> Result<(), AppError> {
        let synced = baseline(item, selection, path, local);
        if self
            .active
            .as_ref()
            .is_some_and(|op| matches!(op.intent.action.as_str(), "download" | "mkdir-local"))
            || self.state.get(&synced.id) != Some(&synced)
        {
            self.save(&synced)?;
            self.state.insert(synced.id.clone(), synced);
        }
        Ok(())
    }

    fn remove_local(&mut self, id: &DriveItemId, path: &Path) -> Result<(), AppError> {
        let Some(synced) = self.state.get(id).cloned() else {
            return Ok(());
        };
        let absolute = self.dir.join(path);
        self.begin("remove-local", Some(id), None, path, None)?;
        match remove_local_copy(
            self.fs,
            &absolute,
            &SyncedItem {
                path: path.to_owned(),
                ..synced
            },
        ) {
            Ok(Removal::Removed) => self.report.removed += 1,
            Ok(Removal::KeptChanged | Removal::KeptNotEmpty) => {
                self.hold(id, path);
                self.report
                    .conflict(absolute, ConflictReason::RemoteDeletion);
                return Ok(());
            }
            Ok(Removal::Absent) => {}
            Err(e) => {
                self.hold(id, path);
                return Err(AppError::Storage(e));
            }
        }
        self.forget(id)
    }

    async fn trash_evidence(
        &self,
        token: &crate::ports::AccessToken,
        root: &Wanted,
    ) -> Result<bool, AppError> {
        let id = &root.item.id;
        let tracked: Vec<_> = self
            .state
            .values()
            .filter(|s| s.path.starts_with(&root.path))
            .collect();
        if tracked.iter().any(|s| {
            !self.remote.get(&s.id).is_some_and(|entry| {
                entry.path == s.path
                    && entry.selection == s.selection
                    && s.selection == root.selection
                    && entry.drive == root.drive
                    && trash_revision(s, &entry.item)
            })
        }) {
            return Ok(false);
        }
        let mut expected: BTreeMap<_, _> = self
            .remote
            .iter()
            .filter(|(item, w)| *item != id && w.path.starts_with(&root.path))
            .map(|(id, w)| (id.clone(), &w.item))
            .collect();
        if expected.len() + 1 != tracked.len() {
            return Ok(false);
        }
        let mut folders = Vec::new();
        if root.item.kind == ItemKind::Folder {
            folders.push(id.clone())
        }
        while let Some(parent) = folders.pop() {
            for child in self
                .drive
                .children(token, &parent)
                .await
                .map_err(AppError::Drive)?
            {
                if child.parents.as_slice() != std::slice::from_ref(&parent)
                    || expected.remove(&child.id) != Some(&child)
                {
                    return Ok(false);
                }
                if child.kind == ItemKind::Folder {
                    folders.push(child.id)
                }
            }
        }
        Ok(expected.is_empty()
            && self.drive.item(token, id).await.map_err(AppError::Drive)? == root.item
            && self
                .fs
                .metadata(&self.dir.join(&root.path))
                .map_err(AppError::Storage)?
                .is_none())
    }
    async fn trash(&mut self, id: &DriveItemId) -> Result<(), AppError> {
        let w = self.wanted(id)?.clone();
        // A denied, failed or unconfirmed folder operation must also retain its children.
        let verified = self.state.get(id).is_some_and(|saved| {
            saved.local_inode != 0
                && saved.path == w.path
                && saved.selection == w.selection
                && self
                    .confirmed
                    .iter()
                    .any(|(account, record)| account == &self.account.id && saved == record)
                && self
                    .state
                    .values()
                    .filter(|other| other.path == saved.path)
                    .count()
                    == 1
        });
        let incomplete_folder = w.item.kind == ItemKind::Folder
            && self
                .report
                .skipped
                .iter()
                .any(|(path, _)| path.starts_with(&w.path));
        if !verified
            || incomplete_folder
            || self
                .fs
                .metadata(&self.dir.join(&w.path))
                .map_err(AppError::Storage)?
                .is_some()
        {
            self.hold(id, &w.path);
            self.report
                .conflict(self.dir.join(&w.path), ConflictReason::DeletionUnconfirmed);
            return Ok(());
        }
        let token = self.tokens.access_token(self.account).await?;
        let caps = w.item.capabilities;
        let (manifest, affected) = self.state[id].trash_manifest(self.state.values());
        let result = if caps.trash {
            if self.store.journal().is_some() {
                let checked = self.trash_evidence(&token, &w).await;
                if !matches!(checked, Ok(true)) {
                    self.hold(id, &w.path);
                    self.report
                        .conflict(self.dir.join(&w.path), ConflictReason::DeletionUnconfirmed);
                    return checked.map(drop);
                }
            }
            self.begin("trash", Some(id), None, &w.path, Some(manifest))?;
            self.drive.trash(&token, id).await
        } else {
            // Not ours to delete: put the local copy back.
            self.report
                .conflict(self.dir.join(&w.path), ConflictReason::CannotDelete);
            self.hold(id, &w.path);
            return if w.item.kind == ItemKind::Folder {
                self.make_local_dir(id)
            } else {
                self.download(id).await
            };
        };
        result.map_err(AppError::Drive)?;
        self.report.trashed += 1;
        for removed in affected {
            self.forget(&removed)?;
        }
        Ok(())
    }

    fn move_local(&mut self, id: &DriveItemId, from: &Path, to: &Path) -> Result<(), AppError> {
        if let Some(parent) = self.dir.join(to).parent() {
            self.fs.create_dir_all(parent).map_err(AppError::Storage)?;
        }
        self.begin("move-local", Some(id), None, to, None)?;
        self.fs
            .rename(&self.dir.join(from), &self.dir.join(to))
            .map_err(AppError::Storage)?;
        // A step aside is half of one move, not a move of its own.
        if !is_aside(to) {
            self.report.moved += 1;
        }
        self.repath(id, from, to)
    }

    /// Leaves an item whose move from `from` failed, and everything inside it
    /// if it is a folder, untouched for the rest of this sync.
    fn hold(&mut self, id: &DriveItemId, from: &Path) {
        self.held.insert(id.clone());
        if self
            .state
            .get(id)
            .is_some_and(|s| s.kind == SyncedKind::Folder)
        {
            let inside = self
                .state
                .values()
                .filter(|s| s.path.starts_with(from))
                .map(|s| s.id.clone());
            self.held.extend(inside.collect::<Vec<_>>());
        }
    }

    /// Records new paths for an item and, for folders, everything inside it.
    fn repath(&mut self, id: &DriveItemId, from: &Path, to: &Path) -> Result<(), AppError> {
        let folder = self
            .state
            .get(id)
            .is_some_and(|s| s.kind == SyncedKind::Folder);
        let ids: Vec<DriveItemId> = self
            .state
            .values()
            .filter(|s| &s.id == id || (folder && s.path.starts_with(from)))
            .map(|s| s.id.clone())
            .collect();
        for moved in ids {
            if let Some(mut synced) = self.state.get(&moved).cloned() {
                synced.path = replace_prefix(&synced.path, from, to);
                // Reparenting alone cannot authenticate a replacement or restore
                // an identity invalidated during an earlier exclusion.
                self.save(&synced)?;
                self.state.insert(moved, synced);
            }
        }
        if folder {
            let inside: Vec<PathBuf> = self
                .folders
                .keys()
                .filter(|p| p.starts_with(from))
                .cloned()
                .collect();
            for path in inside {
                if let Some(folder_id) = self.folders.remove(&path) {
                    self.folders
                        .insert(replace_prefix(&path, from, to), folder_id);
                }
            }
        }
        Ok(())
    }

    async fn move_remote(&mut self, id: &DriveItemId, to: &Path) -> Result<(), AppError> {
        let w = self.wanted(id)?.clone();
        let before = self.local_meta(to)?;
        if w.item.kind != ItemKind::Folder {
            let dest = self.dir.join(to);
            let current = before;
            if !self.safe_to_replace(id, &dest, Some(current))? {
                self.hold(id, &w.path);
                self.report.conflict(dest, ConflictReason::LocalVersion);
                return Ok(());
            }
        }
        let from_path = self
            .state
            .get(id)
            .map(|s| s.path.clone())
            .unwrap_or_else(|| w.path.clone());
        let from_parent = w
            .item
            .parents
            .first()
            .cloned()
            .ok_or_else(|| AppError::Drive(PortError::new(format!("{id} has no parent"))))?;
        let to_parent = self.folder_id(to)?;
        let local_name = to
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = drive_name(&local_name, &w.item.kind);
        let token = self.tokens.access_token(self.account).await?;
        if self.store.journal().is_some()
            && (!crate::ports::revision_evidence(&w.item)
                || !w.item.capabilities.edit
                || w.item.parents.len() != 1
                || self.drive.item(&token, id).await.map_err(AppError::Drive)? != w.item)
        {
            self.hold(id, &w.path);
            self.report
                .conflict(self.dir.join(to), ConflictReason::LocalVersion);
            return Ok(());
        }
        self.begin("move", Some(id), Some(&to_parent), to, None)?;
        let item = self
            .drive
            .move_item(&token, id, &from_parent, &to_parent, &name)
            .await
            .map_err(AppError::Drive)?;
        if &item.id != id
            || item.parents.as_slice() != std::slice::from_ref(&to_parent)
            || item.name != name
            || !crate::ports::same_move_content(&w.item, &item)
            || self.local_meta(to)? != before
            || (item.kind != ItemKind::Folder
                && !self.safe_to_replace(id, &self.dir.join(to), Some(before))?)
            || self.local_meta(to)? != before
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        self.report.moved_in_drive += 1;
        self.repath(id, &from_path, to)?;
        if let Some(w) = self.remote.get_mut(id) {
            w.item = item.clone();
            w.path = to.to_owned();
        }
        if item.kind == ItemKind::Folder {
            self.folders.insert(to.to_owned(), id.clone());
        }
        if matches!(item.kind, ItemKind::GoogleDoc { .. }) {
            // A confirmed rename updates the generated title. Revalidate
            // against the old baseline even after the remote move.
            return self.download(id).await;
        }
        let selection = self.wanted(id)?.selection.clone();
        self.record(&item, &selection, to, &before)
    }

    fn make_local_dir(&mut self, id: &DriveItemId) -> Result<(), AppError> {
        let w = self.wanted(id)?.clone();
        let dest = self.dir.join(&w.path);
        if self
            .fs
            .metadata(&dest)
            .map_err(AppError::Storage)?
            .is_some()
        {
            self.hold(id, &w.path);
            self.report.conflict(dest, ConflictReason::TypeClash);
            return Ok(());
        }
        self.begin("mkdir-local", Some(id), Some(&w.selection), &w.path, None)?;
        self.fs.create_new_dir(&dest).map_err(AppError::Storage)?;
        self.folders.insert(w.path.clone(), id.clone());
        let meta = self.local_meta(&w.path)?;
        if !meta.is_dir || meta.inode == 0 || w.item.kind != ItemKind::Folder {
            return Err(AppError::Storage(PortError::isolation()));
        }
        self.record(&w.item, &w.selection, &w.path, &meta)
    }

    async fn make_remote_dir(
        &mut self,
        path: &Path,
        selection: &DriveItemId,
    ) -> Result<(), AppError> {
        let parent = self.folder_id(path)?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let token = self.tokens.access_token(self.account).await?;
        let source = self.local_meta(path)?;
        self.begin_checked("mkdir", None, Some(&parent), path, None, Some(&source))?;
        let planned = self.reserve_create(&token, path, &source).await?;
        let item = self
            .drive
            .create_reserved_folder(&token, &parent, &name, planned.as_ref(), &|| {
                if self.check_policy().is_err() || self.local_meta(path).ok() != Some(source) {
                    return Err(PortError::isolation());
                }
                Ok(())
            })
            .await
            .map_err(AppError::Drive)?;
        if item.id.as_str().is_empty()
            || planned.as_ref().is_some_and(|id| item.id != *id)
            || item.parents.as_slice() != std::slice::from_ref(&parent)
            || self.remote.contains_key(&item.id)
            || self.state.contains_key(&item.id)
            || item.name != name
            || item.kind != ItemKind::Folder
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        if planned.is_some()
            && (self.local_meta(path)? != source
                || !item.capabilities.edit
                || self
                    .drive
                    .item(&token, &item.id)
                    .await
                    .map_err(|e| AppError::Drive(e.after_dispatch()))?
                    != item)
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        self.check_policy()?;
        if self.local_meta(path)? != source {
            return Err(AppError::Storage(PortError::isolation()));
        }
        self.confirm_route(&token, &item, selection).await?;
        if self.local_meta(path)? != source {
            return Err(AppError::Storage(PortError::isolation()));
        }
        self.folders.insert(path.to_owned(), item.id.clone());
        self.track_remote(&item, path, selection);
        let meta = self.local_meta(path)?;
        self.record(&item, selection, path, &meta)
    }

    /// Makes an item created in Drive during this sync known to later operations.
    fn track_remote(&mut self, item: &DriveItem, path: &Path, selection: &DriveItemId) {
        self.remote.insert(
            item.id.clone(),
            Wanted {
                drive: self
                    .remote
                    .get(selection)
                    .map(|w| w.drive.clone())
                    .unwrap_or_else(|| selection.to_string()),
                item: item.clone(),
                path: path.to_owned(),
                selection: selection.clone(),
            },
        );
    }

    // The local callback is synchronous and may run under a filesystem
    // lock. Provider checks must finish before entering that callback.
    async fn review_version(
        &self,
        id: &DriveItemId,
    ) -> Result<Option<(revolution_drive_domain::Drive, u64)>, AppError> {
        let Some(decision) = self.reviewed.get(id) else {
            return Ok(None);
        };
        let Some(version) = super::review_version(&decision.evidence) else {
            return Ok(None);
        };
        let row = self.wanted(id)?;
        let token = self.tokens.access_token(self.account).await?;
        let drives = self.drive.drives(&token).await.map_err(AppError::Drive)?;
        let root = drives
            .iter()
            .find(|r| r.root.as_str() == row.drive)
            .ok_or_else(|| AppError::Storage(PortError::isolation()))?;
        let (live, current) = self
            .drive
            .recovery_item(&token, id, root)
            .await
            .map_err(AppError::Drive)?;
        if live != row.item || current != Some(version) {
            return Err(AppError::Storage(PortError::isolation()));
        }
        Ok(Some((root.clone(), version)))
    }

    fn check_review(&self, id: &DriveItemId) -> Result<(), AppError> {
        self.check_policy()?;
        let Some(decision) = self.reviewed.get(id) else {
            return Ok(());
        };
        let row = self.wanted(id)?;
        let path = self.dir.join(&row.path);
        let meta = self.fs.metadata(&path).map_err(AppError::Storage)?;
        // Repeat the ancestor check at each effect, including after
        // provider preflight and during reads. A moved parent can retain
        // its inode while the selection root itself has been replaced.
        let invalid = || AppError::Storage(PortError::isolation());
        let mut child = row;
        loop {
            let [parent] = child.item.parents.as_slice() else {
                return Err(invalid());
            };
            let saved = self.state.get(parent).ok_or_else(invalid)?;
            let folder = self.wanted(parent)?;
            if saved.local_inode == 0
                || saved.kind != SyncedKind::Folder
                || saved.selection != row.selection
                || saved.path != folder.path
                || child.path.parent() != Some(folder.path.as_path())
                || !self
                    .fs
                    .metadata(&self.dir.join(&folder.path))
                    .map_err(AppError::Storage)?
                    .is_some_and(|p| {
                        p.is_dir
                            && p.inode == saved.local_inode
                            && meta.is_some_and(|m| m.device == p.device)
                    })
            {
                return Err(invalid());
            }
            if parent == &row.selection {
                break;
            }
            child = folder;
        }
        let hash = if meta.is_some() {
            Some(self.fs.cleanup_digest(&path).map_err(AppError::Storage)?)
        } else {
            None
        };
        let current = super::proof(self.state.get(id), row, meta.as_ref(), hash.as_deref());
        if super::binding(&super::versioned_proof(
            super::review_version(&decision.evidence),
            current,
        )) != decision.evidence
            || self.fs.metadata(&path).map_err(AppError::Storage)? != meta
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        Ok(())
    }

    async fn review_copy_target(&self, id: &DriveItemId, digest: &str) -> Result<(), AppError> {
        let row = self.wanted(id)?;
        let copy = super::sibling(&row.path, digest);
        let [parent] = row.item.parents.as_slice() else {
            return Err(AppError::Storage(PortError::isolation()));
        };
        let token = self.tokens.access_token(self.account).await?;
        let children = self
            .drive
            .fresh_children(&token, parent)
            .await
            .map_err(AppError::Drive)?;
        if children.iter().any(|entry| {
            let name = revolution_drive_domain::local_name::local_name(&entry.name, &entry.kind);
            copy.file_name().and_then(|n| n.to_str()) == Some(name.as_str())
        }) {
            return Err(AppError::Storage(PortError::isolation()));
        }
        self.check_review(id)
    }

    /// Keep a private, independently verified copy before any reviewed overwrite.
    async fn preserve_review(&self, id: &DriveItemId) -> Result<(), AppError> {
        use crate::ports::FileReader;
        let Some(decision) = self.reviewed.get(id) else {
            return Ok(());
        };
        self.check_review(id)?;
        self.review_version(id).await?;
        let invalid = || AppError::Storage(PortError::isolation());
        let journal = self.store.journal().ok_or_else(invalid)?;
        journal.check().map_err(AppError::Storage)?;
        let row = self.wanted(id)?;
        let token = self.tokens.access_token(self.account).await?;
        if self.drive.item(&token, id).await.map_err(AppError::Drive)? != row.item {
            return Err(invalid());
        }
        let local = self.dir.join(&row.path);
        let (size, digest, modified) = if decision.effect == "local" {
            let ItemKind::File {
                size,
                md5: Some(hash),
            } = &row.item.kind
            else {
                return Err(invalid());
            };
            (*size, hash.clone(), row.item.modified)
        } else if let Some(meta) = self.fs.metadata(&local).map_err(AppError::Storage)? {
            (
                meta.size,
                self.fs.cleanup_digest(&local).map_err(AppError::Storage)?,
                meta.modified,
            )
        } else {
            return Ok(());
        };
        if decision.effect == "both" {
            self.review_copy_target(id, &digest).await?;
        }
        let sibling_plan = if decision.effect == "both" {
            let copy = super::sibling(&row.path, &digest);
            let publication = Intent {
                route: Vec::new(),
                source: None,
                account: self.account.id.clone(),
                drive: row.drive.clone(),
                item: Some(id.clone()),
                parent: row.item.parents.first().cloned(),
                replacement: None,
                provider_name: Some(row.item.name.clone()),
                action: "review-copy".into(),
                path: copy.clone(),
                revision: decision.evidence.clone(),
                stage: None,
                digest: Some(digest.clone()),
                version: None,
            };
            let sibling = self.dir.join(&copy);
            let published = journal
                .review_copy_confirmed(&publication)
                .map_err(AppError::Storage)?;
            Some((sibling, publication, published))
        } else {
            None
        };
        let follow = if decision.effect == "local" {
            None
        } else {
            let download = match &row.item.kind {
                ItemKind::GoogleDoc { url } => {
                    google_doc_shortcut(&row.item.name, url).len() as u64
                }
                ItemKind::File { size, .. } => *size,
                _ => return Err(invalid()),
            };
            let additional = if matches!(sibling_plan, Some((_, _, false))) {
                download.checked_add(size).ok_or_else(invalid)?
            } else {
                download
            };
            Some((local.as_path(), additional))
        };
        let (target, reuse) = journal
            .prepare_displaced(&self.account.id, decision, size, &digest, follow)
            .map_err(AppError::Storage)?;
        if !reuse {
            let copy_error = |e| AppError::Storage(journal.copy_error(&target, size, e));
            let mut out = self.fs.begin_write(&target).await.map_err(copy_error)?;
            {
                // Allocate or register the entire outstanding copy under
                // the device lock. Never retain that lock during transfer.
                let permit = journal.displaced_capacity(size).map_err(copy_error)?;
                out.reserve_copy(permit, size, None).map_err(copy_error)?;
            }
            drop(journal.displaced_capacity(0).map_err(copy_error)?);
            if decision.effect == "local" {
                self.drive
                    .download(&token, id, &mut out)
                    .await
                    .map_err(|e| {
                        if e.allocation_error().is_some() {
                            copy_error(e)
                        } else {
                            AppError::Drive(e)
                        }
                    })?;
            } else {
                let mut reader = self.fs.open_read(&local).await.map_err(AppError::Storage)?;
                let mut buf = vec![0; 65536];
                loop {
                    let n = reader.read(&mut buf).await.map_err(AppError::Storage)?;
                    if n == 0 {
                        break;
                    }
                    out.write(&buf[..n]).await.map_err(copy_error)?;
                }
            }
            if out.written() != size || out.md5_hex() != digest {
                return Err(invalid());
            }
            self.fs
                .commit_checked(out, modified, || {
                    journal.check()?;
                    journal.displaced_capacity(0).map(drop)
                })
                .await
                .map_err(copy_error)?;
        } else if decision.effect != "local" {
            // The local source is still available. Compare the complete
            // revisions independently of the provider's MD5.
            let meta = |p: &Path| {
                self.fs
                    .metadata(p)
                    .map_err(AppError::Storage)?
                    .ok_or_else(invalid)
            };
            if self
                .fs
                .sha256_hex(&local, meta(&local)?)
                .await
                .map_err(AppError::Storage)?
                != self
                    .fs
                    .sha256_hex(&target, meta(&target)?)
                    .await
                    .map_err(AppError::Storage)?
            {
                return Err(invalid());
            }
        }
        if self.fs.cleanup_digest(&target).map_err(AppError::Storage)? != digest {
            return Err(invalid());
        }
        self.check_review(id)?;
        if let Some((sibling, publication, published)) = sibling_plan {
            let copy = publication.path.clone();
            if published {
                // Publication committed before a previous interruption. Do
                // not create a second copy, or replace a missing/edited one.
                if self
                    .fs
                    .cleanup_digest(&sibling)
                    .map_err(AppError::Storage)?
                    != digest
                {
                    return Err(invalid());
                }
                return self.check_review(id);
            }
            if self.remote.values().any(|w| w.path == copy)
                || self.state.values().any(|s| s.path == copy)
            {
                return Err(invalid());
            }
            journal
                .observe(
                    &self.account.id,
                    &[(format!("new:{copy:?}"), crate::ports::Change::Addition)],
                )
                .map_err(AppError::Storage)?;
            journal.check().map_err(AppError::Storage)?;
            // Keep the private recovery copy even after publishing a sibling.
            // A user may remove the sibling before the next pass.
            if self
                .fs
                .metadata(&sibling)
                .map_err(AppError::Storage)?
                .is_some()
            {
                return Err(invalid());
            }
            // The private preservation already consumes space. The sibling
            // and replacement may be on a different device from the profile.
            drop(
                journal
                    .destination_capacity(&sibling, size)
                    .map_err(AppError::Storage)?,
            );
            let mut reader = self
                .fs
                .open_read(&target)
                .await
                .map_err(AppError::Storage)?;
            let sibling_error = |e| AppError::Storage(journal.copy_error(&sibling, size, e));
            let mut out = self.fs.begin_write(&sibling).await.map_err(sibling_error)?;
            let permit = journal
                .destination_capacity(&sibling, size)
                .map_err(sibling_error)?;
            out.reserve_copy(permit, size, None)
                .map_err(sibling_error)?;
            drop(
                journal
                    .destination_capacity(&sibling, 0)
                    .map_err(sibling_error)?,
            );
            let mut bytes = vec![0; 65536];
            loop {
                let got = reader.read(&mut bytes).await.map_err(AppError::Storage)?;
                if got == 0 {
                    break;
                }
                out.write(&bytes[..got]).await.map_err(sibling_error)?;
            }
            if out.written() != size || out.md5_hex() != digest {
                return Err(invalid());
            }
            self.review_version(id).await?;
            self.review_copy_target(id, &digest).await?;
            let op = journal.enqueue(publication).map_err(AppError::Storage)?;
            journal.dispatch(&op).map_err(AppError::Storage)?;
            let result = self
                .fs
                .commit_checked(out, modified, || {
                    journal.check()?;
                    drop(journal.destination_capacity(&sibling, 0)?);
                    if self.fs.metadata(&sibling)?.is_some() {
                        return Err(PortError::isolation());
                    }
                    self.check_review(id).map_err(|_| PortError::isolation())
                })
                .await
                .map_err(sibling_error);
            if result.is_err() || self.fs.cleanup_digest(&sibling).ok().as_ref() != Some(&digest) {
                journal.uncertain(&op).map_err(AppError::Storage)?;
                return Err(invalid());
            }
            journal.confirm(&op, id, &[]).map_err(AppError::Storage)?;
        }
        Ok(())
    }

    fn safe_to_replace(
        &self,
        id: &DriveItemId,
        path: &Path,
        original: Option<LocalMetadata>,
    ) -> Result<bool, AppError> {
        let current = self.fs.metadata(path).map_err(AppError::Storage)?;
        if current != original {
            return Ok(false);
        }
        if let Some(decision) = self.reviewed.get(id) {
            self.check_review(id)?;
            if decision.effect == "both" {
                let digest = self.fs.cleanup_digest(path).map_err(AppError::Storage)?;
                let copy = super::sibling(path, &digest);
                if self.fs.cleanup_digest(&copy).map_err(AppError::Storage)? != digest {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        let Some(meta) = current else {
            return Ok(true);
        };
        let Some(saved) = self.state.get(id) else {
            return Ok(false);
        };
        if meta.is_dir
            || saved.local_inode == 0
            || saved.local_inode != meta.inode
            || saved.local_size != meta.size
        {
            return Ok(false);
        }
        let Some(digest) = &saved.remote_md5 else {
            return Ok(false);
        };
        Ok(self.fs.cleanup_digest(path).map_err(AppError::Storage)? == *digest)
    }

    async fn download(&mut self, id: &DriveItemId) -> Result<(), AppError> {
        self.preserve_review(id).await?;
        let w = self.wanted(id)?.clone();
        let path = self.dir.join(&w.path);
        // Only the item's own copy may be replaced. Anything else there is
        // another item's file that could not move away, or the user's.
        let own = self.state.get(id).is_some_and(|s| s.path == w.path);
        let existing = self.fs.metadata(&path).map_err(AppError::Storage)?;
        if own && existing.is_some() && !self.safe_to_replace(id, &path, existing)? {
            self.report.conflict(path, ConflictReason::LocalVersion);
            return Ok(());
        }
        if !own && existing.is_some() {
            return Err(AppError::Storage(PortError::new(format!(
                "{} is in the way",
                path.display()
            ))));
        }
        if let Some(parent) = path.parent() {
            self.fs.create_dir_all(parent).map_err(AppError::Storage)?;
        }
        // An ordinary download and a reviewed replacement use the same
        // physical device. Neither may bypass its reservations or holds.
        let reservation = if let Some(journal) = self.store.journal() {
            let size = match &w.item.kind {
                ItemKind::GoogleDoc { url } => google_doc_shortcut(&w.item.name, url).len() as u64,
                ItemKind::File { size, .. } => *size,
                _ => return Err(AppError::NotAFolder(id.clone())),
            };
            drop(
                journal
                    .destination_capacity(&path, size)
                    .map_err(AppError::Storage)?,
            );
            Some((journal, size))
        } else if self.reviewed.contains_key(id) {
            return Err(AppError::Storage(PortError::isolation()));
        } else {
            None
        };
        let record_failure = |e| match reservation {
            Some((journal, size)) => journal.copy_error(&path, size, e),
            None => e,
        };
        let download_error = |e| AppError::Storage(record_failure(e));
        let mut writer = self.fs.begin_write(&path).await.map_err(download_error)?;
        if let Some((journal, size)) = reservation {
            let permit = journal
                .destination_capacity(&path, size)
                .map_err(download_error)?;
            writer
                .reserve_copy(permit, size, existing)
                .map_err(download_error)?;
            drop(
                journal
                    .destination_capacity(&path, 0)
                    .map_err(download_error)?,
            );
        }
        match &w.item.kind {
            ItemKind::GoogleDoc { url } => {
                let shortcut = google_doc_shortcut(&w.item.name, url);
                writer
                    .write(shortcut.as_bytes())
                    .await
                    .map_err(download_error)?;
            }
            ItemKind::File { md5, size } => {
                let token = self.tokens.access_token(self.account).await?;
                self.drive
                    .download(&token, id, &mut writer)
                    .await
                    .map_err(|e| {
                        if e.allocation_error().is_some() {
                            download_error(e)
                        } else {
                            AppError::Drive(e)
                        }
                    })?;
                if writer.written() != *size
                    || self.drive.item(&token, id).await.map_err(AppError::Drive)? != w.item
                {
                    return Err(AppError::Drive(PortError::isolation()));
                }
                if let Some(expected) = md5
                    && !expected.is_empty()
                    && writer.md5_hex() != *expected
                {
                    return Err(AppError::Drive(PortError::new(
                        "downloaded content does not match its checksum",
                    )));
                }
            }
            _ => return Err(AppError::NotAFolder(id.clone())),
        }
        self.review_version(id).await?;
        if self.reviewed.get(id).is_some_and(|d| d.effect == "both") {
            let digest = self.fs.cleanup_digest(&path).map_err(AppError::Storage)?;
            self.review_copy_target(id, &digest).await?;
        }
        if !self.safe_to_replace(id, &path, existing)? {
            self.report.conflict(path, ConflictReason::LocalVersion);
            return Ok(());
        }
        if self.active.is_none() {
            self.begin("download", Some(id), None, &w.path, Some(writer.md5_hex()))?
        }
        if let Some(journal) = self.store.journal() {
            journal.check().map_err(AppError::Storage)?;
        }
        let expected_len = writer.written();
        let meta = self
            .fs
            .commit_checked(writer, w.item.modified, || {
                if !self
                    .safe_to_replace(id, &path, existing)
                    .map_err(|_| PortError::isolation())?
                {
                    return Err(PortError::isolation());
                }
                if let Some(journal) = self.store.journal() {
                    journal.check()?;
                }
                if let Some((journal, _)) = reservation {
                    drop(journal.destination_capacity(&path, 0)?);
                }
                Ok(())
            })
            .await
            .map_err(download_error)?;
        if meta.size != expected_len {
            return Err(AppError::Storage(PortError::isolation()));
        }
        if let Some(active) = &self.active
            && matches!(&w.item.kind,ItemKind::File{md5,..} if md5.as_deref().is_none_or(str::is_empty))
        {
            let digest = self.fs.md5_hex(&path).await.map_err(AppError::Storage)?;
            if digest.is_empty()
                || active.intent.digest.as_ref() != Some(&digest)
                || self.local_meta(&w.path)? != meta
            {
                return Err(AppError::Storage(PortError::isolation()));
            }
        }
        self.progress.bytes_done += meta.size;
        self.report.downloaded += 1;
        self.report.downloaded_bytes += meta.size;
        self.record(&w.item, &w.selection, &w.path, &meta)
    }

    async fn download_or_adopt(&mut self, id: &DriveItemId) -> Result<(), AppError> {
        let w = self.wanted(id)?.clone();
        let path = self.dir.join(&w.path);
        let before = self.local_meta(&w.path)?;
        let identical = match &w.item.kind {
            ItemKind::File { md5: Some(md5), .. } => {
                self.fs.md5_hex(&path).await.map_err(AppError::Storage)? == *md5
            }
            // Shortcuts are generated, so the expected content is known exactly.
            ItemKind::GoogleDoc { url } => {
                let shortcut = google_doc_shortcut(&w.item.name, url);
                self.fs
                    .has_content(&path, shortcut.as_bytes())
                    .await
                    .map_err(AppError::Storage)?
            }
            _ => false,
        };
        if identical && self.local_meta(&w.path)? == before {
            return self.record(&w.item, &w.selection, &w.path, &before);
        }
        self.report.conflict(path, ConflictReason::LocalVersion);
        Ok(())
    }

    async fn upload(
        &mut self,
        kind: UploadKind<'_>,
        path: &Path,
        selection: &DriveItemId,
    ) -> Result<(), AppError> {
        // Taken before reading: if the file changes during the upload, its
        // new mtime marks it as changed for the next sync.
        let meta = self.local_meta(path)?;
        let mut reader = self
            .fs
            .open_read(&self.dir.join(path))
            .await
            .map_err(AppError::Storage)?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let parent = match kind {
            UploadKind::New => Some(self.folder_id(path)?),
            UploadKind::Update(_) => None,
        };
        let original = match kind {
            UploadKind::Update(id) => Some(self.wanted(id)?.item.clone()),
            UploadKind::New => None,
        };
        let target = match (&original, &parent) {
            (Some(item), _) => UploadTarget::Existing(item, None),
            (None, Some(parent)) => UploadTarget::New {
                planned: None,
                demand: self.ready_creates,
                parent,
                name: &name,
            },
            (None, None) => unreachable!("new uploads have a parent"),
        };
        let token = self.tokens.access_token(self.account).await?;
        let id = match kind {
            UploadKind::New => None,
            UploadKind::Update(id) => Some(id),
        };
        let digest = if self.store.journal().is_some() {
            Some(
                self.fs
                    .md5_hex(&self.dir.join(path))
                    .await
                    .map_err(AppError::Storage)?,
            )
        } else {
            None
        };
        if let Some(journal) = self.store.journal() {
            if let Some(id) = id {
                journal
                    .check_request(&self.account.id)
                    .map_err(AppError::Drive)?;
                let preparation = async {
                    self.preserve_review(id).await?;
                    self.drive.item(&token, id).await.map_err(AppError::Drive)
                }
                .await;
                let current = match preparation {
                    Ok(item) => item,
                    Err(AppError::Drive(error)) if error.deferred_request() => {
                        return Err(AppError::Drive(error));
                    }
                    Err(AppError::Drive(error)) => {
                        // Persist a failed read in the very same budget. It
                        // never counts as a content dispatch.
                        crate::ports::FileReader::check_source(&reader)
                            .map_err(AppError::Storage)?;
                        let op = self.enqueue_checked(
                            "update",
                            Some(id),
                            parent.as_ref(),
                            path,
                            digest.clone(),
                            Some(&meta),
                        )?;
                        let error = error.before_upload();
                        journal
                            .preflight_failed(&op, error.upload_failure())
                            .map_err(AppError::Storage)?;
                        return Err(AppError::Drive(error));
                    }
                    Err(error) => return Err(error),
                };
                if target.check_existing(&current).is_err() {
                    self.hold(id, path);
                    self.report
                        .conflict(self.dir.join(path), ConflictReason::LocalVersion);
                    return Ok(());
                }
            }
            if self.local_meta(path)? != meta {
                self.report
                    .conflict(self.dir.join(path), ConflictReason::LocalVersion);
                return Ok(());
            }
        }
        let binding = if let Some(id) = id {
            let pin = self.review_version(id).await?;
            self.check_review(id)?;
            pin
        } else {
            None
        };
        let target = match (target, &binding) {
            (UploadTarget::Existing(item, _), Some((root, version))) => {
                UploadTarget::Existing(item, Some((root, *version)))
            }
            _ => target,
        };
        let guarded = if self.store.journal().is_some() {
            let source = self
                .fs
                .open_read(&self.dir.join(path))
                .await
                .map_err(AppError::Storage)?;
            let hashes = crate::ports::reviewed_blocks(
                source,
                meta.size,
                digest
                    .as_deref()
                    .ok_or_else(|| AppError::Storage(PortError::isolation()))?,
            )
            .await
            .map_err(AppError::Storage)?;
            if let Some(id) = id {
                self.check_review(id)?;
            }
            crate::ports::FileReader::check_source(&reader).map_err(AppError::Storage)?;
            Some(hashes)
        } else {
            None
        };
        self.begin_checked(
            if id.is_some() { "update" } else { "create" },
            id,
            parent.as_ref(),
            path,
            digest.clone(),
            Some(&meta),
        )?;
        let planned = if id.is_none() {
            self.reserve_create(&token, path, &meta).await?
        } else {
            None
        };
        let target = match target {
            UploadTarget::New {
                parent,
                name,
                demand,
                ..
            } => UploadTarget::New {
                parent,
                name,
                demand,
                planned: planned.as_ref(),
            },
            existing => existing,
        };
        let item = if let Some(hashes) = guarded {
            let mut source = crate::ports::ReviewedSource {
                inner: reader,
                hashes,
                buffer: Vec::new(),
                at: 0,
                check: || {
                    self.check_policy().map_err(|_| PortError::isolation())?;
                    if self.fs.metadata(&self.dir.join(path))? != Some(meta) {
                        return Err(PortError::isolation());
                    }
                    if let Some(id) = id {
                        self.check_review(id).map_err(|_| PortError::isolation())?;
                    }
                    Ok(())
                },
            };
            let route = if let Some(id) = id {
                let file = self.wanted(id)?;
                let route = self.selected_route(file.item.parents.first(), &file.drive)?;
                if route.last() != Some(&file.selection) {
                    return Err(AppError::Storage(PortError::isolation()));
                }
                route
            } else {
                Vec::new()
            };
            let proof = target
                .prepare(
                    self.drive,
                    &token,
                    self.store.journal(),
                    &self.account.id,
                    &route,
                )
                .await
                .map_err(|e| AppError::Drive(e.before_upload()))?;
            let mut body = crate::ports::CheckedBody {
                bytes: &mut source,
                proof,
            };
            self.drive
                .upload(&token, target, meta.size, meta.modified, &mut body)
                .await
        } else {
            self.drive
                .upload(&token, target, meta.size, meta.modified, &mut reader)
                .await
        }
        .map_err(AppError::Drive)?;
        let matches_target = if let Some(id) = id {
            let original = &self.wanted(id)?.item;
            item.id == *id
                && item.name == original.name
                && item.parents == original.parents
                && item.parents.len() == 1
        } else {
            parent
                .as_ref()
                .is_some_and(|p| item.parents.as_slice() == std::slice::from_ref(p))
                && item.name == name
                && !self.remote.contains_key(&item.id)
                && !self.state.contains_key(&item.id)
        };
        if !matches_target || !item.capabilities.edit || item.id.as_str().is_empty() || planned.as_ref().is_some_and(|id|item.id!=*id)
            || digest.as_ref().is_some_and(|d| !matches!(&item.kind,ItemKind::File{md5:Some(actual),size} if *size==meta.size && actual==d))
{
            return Err(AppError::Storage(PortError::isolation()))
        }
        self.confirm_route(&token, &item, selection).await?;
        // The last provider read can outlive an in-place edit with
        // restored timestamps. Prove the bytes after that await.
        if self.store.journal().is_some()
            && (self.local_meta(path)? != meta
                || self
                    .fs
                    .md5_hex(&self.dir.join(path))
                    .await
                    .map_err(AppError::Storage)?
                    .as_str()
                    != digest.as_deref().unwrap_or_default()
                || self.local_meta(path)? != meta)
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        self.progress.bytes_done += meta.size;
        self.report.uploaded += 1;
        self.report.uploaded_bytes += meta.size;
        self.track_remote(&item, path, selection);
        self.record(&item, selection, path, &meta)
    }
}

#[derive(Clone, Copy)]
enum UploadKind<'a> {
    New,
    Update(&'a DriveItemId),
}

/// The item an operation acts on, if any.
pub(super) fn op_item(op: &Op) -> Option<&DriveItemId> {
    match op {
        Op::Forget(id)
        | Op::Trash(id)
        | Op::MakeLocalDir(id)
        | Op::Download(id)
        | Op::DownloadOrAdopt(id)
        | Op::Record(id)
        | Op::RemoveLocal { id, .. }
        | Op::MoveLocal { id, .. }
        | Op::MoveRemote { id, .. }
        | Op::UploadUpdate { id, .. } => Some(id),
        Op::MakeRemoteDir { .. } | Op::UploadNew { .. } | Op::Keep { .. } => None,
    }
}

/// Path an operation is about, for failure reports.
pub(super) fn op_path(op: &Op, remote: &BTreeMap<DriveItemId, Wanted>) -> Option<PathBuf> {
    let of = |id: &DriveItemId| remote.get(id).map(|w| w.path.clone());
    match op {
        Op::Forget(_) => None,
        Op::RemoveLocal { path, .. }
        | Op::MakeRemoteDir { path, .. }
        | Op::UploadUpdate { path, .. }
        | Op::UploadNew { path, .. }
        | Op::Keep { path, .. } => Some(path.clone()),
        Op::MoveLocal { to, .. } | Op::MoveRemote { to, .. } => Some(to.clone()),
        Op::Trash(id)
        | Op::MakeLocalDir(id)
        | Op::Download(id)
        | Op::DownloadOrAdopt(id)
        | Op::Record(id) => of(id),
    }
}

fn file_size(item: &DriveItem) -> u64 {
    match item.kind {
        ItemKind::File { size, .. } => size,
        _ => 0,
    }
}

/// Observe the complete available Mirror batch before the independent deletion prompt.
pub(super) async fn observe(
    fs: &impl LocalFileSystem,
    dir: &Path,
    plan: &super::plan::Plan,
    state: &HashMap<DriveItemId, SyncedItem>,
) -> Result<Vec<(String, crate::ports::Change)>, AppError> {
    use crate::ports::Change;
    let mut changes = Vec::new();
    for op in &plan.ops {
        let saved = op_item(op).and_then(|id| state.get(id));
        if matches!(op, Op::UploadUpdate { .. } | Op::DownloadOrAdopt(_))
            && let Some(w) = op_item(op).and_then(|id| plan.remote.get(id))
            && let ItemKind::File {
                md5: Some(digest),
                size,
            } = &w.item.kind
            && let Some(relative) = op_path(op, &plan.remote)
        {
            let path = dir.join(relative);
            if let Some(meta) = fs.metadata(&path).map_err(AppError::Storage)?
                && !meta.is_dir
                && meta.size == *size
                && fs.md5_hex(&path).await.map_err(AppError::Storage)? == *digest
                && fs.metadata(&path).map_err(AppError::Storage)? == Some(meta)
            {
                continue;
            }
        }
        let kind = match op {
            Op::UploadNew { .. } => Change::Addition,
            Op::UploadUpdate { .. } => Change::Replacement,
            Op::Download(_) | Op::DownloadOrAdopt(_) if saved.is_some() => Change::Replacement,
            Op::Download(_) | Op::DownloadOrAdopt(_) if !state.is_empty() => Change::Addition,
            Op::Trash(_) | Op::RemoveLocal { .. } => Change::Deletion,
            Op::MoveLocal { to, .. } | Op::MoveRemote { to, .. } => {
                if saved.is_some_and(|s| s.path.extension() != to.extension()) {
                    Change::Extension
                } else {
                    Change::Rename
                }
            }
            _ => continue,
        };
        if let Some(item) = saved
            && item.kind == SyncedKind::Folder
        {
            for child in state
                .values()
                .filter(|s| s.kind != SyncedKind::Folder && s.path.starts_with(&item.path))
            {
                changes.push((format!("id:{}", child.id), kind))
            }
        } else if let Some(id) = op_item(op) {
            changes.push((format!("id:{id}"), kind))
        } else if let Some(path) = op_path(op, &plan.remote) {
            changes.push((format!("new:{path:?}"), kind))
        }
    }
    Ok(changes)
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
            ItemKind::GoogleDoc { url } => {
                use md5::{Digest, Md5};
                let bytes = google_doc_shortcut(&item.name, url);
                Some(
                    Md5::digest(bytes.as_bytes())
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect(),
                )
            }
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
        ItemKind::GoogleDoc { .. } => saved.kind == SyncedKind::GoogleDoc,
        _ => false,
    }
}
