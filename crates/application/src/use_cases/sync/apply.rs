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

use super::plan::{Op, is_aside, replace_prefix, shortcut_digest, shortcut_refresh};
use super::remote::Wanted;
use super::{ConflictReason, SyncProgress, SyncReport};
use crate::ports::{
    Authenticator, CredentialStore, DriveService, FileWriter, LocalFileSystem, LocalMetadata,
    PortError, SyncStateStore, SyncedItem, SyncedKind, UploadTarget,
};
use crate::ports::{Intent, Mapping, Operation};
use crate::use_cases::local_copies::{Removal, remove_local_copy, unchanged};
use crate::{AppError, TokenProvider};

pub(super) fn revision(item: &SyncedItem) -> String {
    item.revision()
}

/// A planned Drive path cannot authorize a write until every local
/// directory in its route has reached that path with the expected ID.
pub(super) fn verified_parent(
    path: &Path,
    parent: &DriveItemId,
    device: u64,
    state: &HashMap<DriveItemId, SyncedItem>,
    remote: &BTreeMap<DriveItemId, Wanted>,
    metadata: impl Fn(&Path) -> Option<LocalMetadata>,
) -> bool {
    let Some(target) = remote.get(parent) else {
        return false;
    };
    let mut current = parent;
    let mut expected = path.parent();
    loop {
        let (Some(row), Some(folder)) = (state.get(current), remote.get(current)) else {
            return false;
        };
        if row.kind != SyncedKind::Folder
            || folder.item.kind != ItemKind::Folder
            || folder.item.id != *current
            || row.local_inode == 0
            || folder.drive != target.drive
            || folder.selection != target.selection
            || row.selection != target.selection
            || row.path != folder.path
            || expected != Some(folder.path.as_path())
            || !metadata(&row.path)
                .is_some_and(|m| m.is_dir && m.inode == row.local_inode && m.device == device)
        {
            return false;
        }
        if current == &target.selection {
            return true;
        }
        let [next] = folder.item.parents.as_slice() else {
            return false;
        };
        current = next;
        expected = folder.path.parent();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MemberCheck {
    Folder,
    Local,
    Provider,
}

type DiscoveryKey = (String, Option<String>, String);
#[derive(Default)]
pub(super) struct Discoveries(
    HashMap<DiscoveryKey, (String, std::sync::Arc<crate::mass_changes::PlannedChange>)>,
);
impl Discoveries {
    pub fn remember(
        &mut self,
        files: &[(crate::ports::MassFile, crate::ports::Change)],
    ) -> Result<(), AppError> {
        for (file, _) in files {
            if let Some(plan) = &file.plan {
                let key = (plan.action.clone(), plan.item.clone(), plan.to.clone());
                let (drive, record) = self
                    .0
                    .entry(key)
                    .or_insert_with(|| (file.drive.clone(), plan.clone()));
                if *drive != file.drive || !std::sync::Arc::ptr_eq(record, plan) {
                    return Err(AppError::Storage(PortError::isolation()));
                }
            }
        }
        Ok(())
    }
}

pub(super) struct Executor<'a, A, C, D, F, T> {
    pub discoveries: Discoveries,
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
    pub scanned_dirs: BTreeMap<PathBuf, LocalMetadata>,
    pub moving_files: HashMap<DriveItemId, LocalMetadata>,
    pub move_sources: HashMap<DriveItemId, super::plan::MoveSource>,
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
                Op::Download(id) | Op::DownloadMissing(id) | Op::DownloadOrAdopt(id) => {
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
        self.check_policy()?;
        self.protect_moving_files(&ops).await?;
        // An empty directory entry is not proof that a previous owner
        // released its path. Recheck a contested path at execution time,
        // after any preceding moves, deletions or holds.
        let mut prior_paths: Option<HashSet<PathBuf>> = None;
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
                    | Op::DownloadMissing(_)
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
                    || matches!(&op,Op::MoveLocal{id,..} if self.remote.get(id).is_some_and(|w|touches(&w.path)))
                    || saved.is_some_and(|row| touches(&row.path))
                    || matches!(&op,Op::MoveLocal{from,..} if touches(from))
            });
            let moving = matches!(&op, Op::MoveLocal { .. } | Op::MoveRemote { .. });
            if affected && !moving && !matches!(&op, Op::Keep { .. }) {
                continue;
            }
            if let Op::Keep { path, reason, .. } = &op
                && self
                    .report
                    .conflicts
                    .iter()
                    .any(|c| c.path == self.dir.join(path) && c.reason == *reason)
            {
                continue;
            }
            let from = match &op {
                Op::MoveLocal { from, .. } => Some(from.clone()),
                _ => None,
            };
            let blocked_path = |p: &PathBuf| blocked.iter().any(|root| p.starts_with(root));
            let prior = self.report.conflicts.len();
            let previous_holds = self.protected.len();
            let mut held = item.as_ref().is_some_and(|id| self.held.contains(id))
                || label.as_ref().is_some_and(blocked_path)
                || (moving
                    && (affected
                        || from.as_ref().is_some_and(blocked_path)
                        || saved.is_some_and(|row| blocked_path(&row.path))));
            if !held
                && matches!(
                    &op,
                    Op::MakeLocalDir(_)
                        | Op::Download(_)
                        | Op::DownloadMissing(_)
                        | Op::DownloadOrAdopt(_)
                        | Op::Record(..)
                )
                && let (Some(id), Some(path)) = (&item, &label)
                && saved.is_none_or(|s| s.path != *path)
                && prior_paths
                    .get_or_insert_with(|| self.state.values().map(|s| s.path.clone()).collect())
                    .contains(path)
                && self.state.values().any(|s| &s.id != id && s.path == *path)
            {
                // A missing file cannot borrow the identity of the folder
                // still occupying its target. Let verified cleanup proceed
                // and restore the file on the next scan.
                if remaining.as_slice().iter().any(|other| matches!(other,
                    Op::RemoveLocal{id:owner,path:p} if p==path && owner!=id && self.state.get(owner).is_some_and(|s|s.path==*p))) {
                    continue;
                }
                blocked.push(path.clone());
                held = true;
                let origin = saved.map_or(path, |s| &s.path);
                self.report
                    .conflict(self.dir.join(origin), ConflictReason::LocalVersion);
            }
            let updating = matches!(&op, Op::UploadUpdate { .. });
            let allocating = matches!(&op, Op::UploadNew { .. } | Op::MakeRemoteDir { .. });
            let failed_trash = match &op {
                Op::Trash(id) => self.state.get(id).map(|s| (id.clone(), s.path.clone())),
                _ => None,
            };
            let previous_revision = saved.map(revision);
            let previous_path = saved.map(|entry| entry.path.clone());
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
                            m.is_some_and(|m| match candidate {
                                Op::MakeRemoteDir { source, .. } => {
                                    self.unclaimed_directory(source, &m)
                                }
                                _ => !m.is_dir && m.inode != 0,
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
            let creation = match &op {
                Op::UploadNew { source, .. } => Some(*source),
                _ => None,
            };
            let result = if held {
                Ok(())
            } else if let Some(e) = allocation_error {
                Err(AppError::Drive(e))
            } else {
                self.apply(op).await
            };
            if moving {
                // A folder move can change the path of any descendant.
                prior_paths = None;
            }
            // A refused move has not released any name. Propagate this
            // through skipped steps as well, including a new ID attempting
            // to take the old path or create a subtree there.
            if moving
                && let Some(id) = &item
                && (held || result.is_err() || self.held.contains(id))
            {
                if let Some(path) = &previous_path {
                    self.hold(id, path);
                    blocked.push(path.clone());
                }
                // An incoming member of a refused Drive folder can
                // still be outside its former local prefix.
                if matches!(self.state.get(id),Some(s) if s.kind==SyncedKind::Folder) {
                    self.held.extend(self.provider_descendants(id));
                }
                blocked.extend(from);
                blocked.extend(label.iter().cloned());
                blocked.extend(self.remote.get(id).map(|w| w.path.clone()));
            }
            if let Some(journal) = self.store.journal() {
                for conflict in &self.report.conflicts[prior..] {
                    let relative = conflict
                        .path
                        .strip_prefix(&self.dir)
                        .map_err(|_| AppError::Storage(PortError::isolation()))?;
                    // A late subtree check can already have committed
                    // this file's own evidence. Do not copy it to the
                    // moving parent under a second, incorrect ID.
                    if moving
                        && self.protected[previous_holds..]
                            .iter()
                            .any(|h| h.path == relative && h.item != item)
                    {
                        continue;
                    }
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
                        .confirm_observed(&active, id, &self.effects, creation.as_ref())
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
                    if let Some((id, from)) = failed_trash {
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
        journal.check().map_err(AppError::Storage)?;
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
            .or_else(|| {
                saved
                    .and_then(|s| self.remote.get(&s.selection))
                    .map(|w| w.drive.clone())
            })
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
        let destination = if action == "move-local" {
            id.and_then(|id| self.remote.get(id))
                .map_or(path, |w| w.path.as_path())
        } else {
            path
        };
        let key = (
            action.to_owned(),
            id.map(ToString::to_string),
            destination.to_string_lossy().into_owned(),
        );
        let op = if let Some((root, plan)) = self.discoveries.0.get(&key) {
            if matches!(action, "create"|"update") && !matches!(&plan.local_source,Some((expected,md5)) if Some(expected)==source && intent.digest.as_ref()==Some(md5)){
                return Err(AppError::Storage(PortError::isolation()));
            }
            journal.enqueue_observed(intent, root, plan)
        } else {
            journal.enqueue(intent)
        }
        .map_err(AppError::Storage)?;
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
        if self.local_meta(path)? != *source || self.folder_id(path)? != parent {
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
            || self.folder_id(path)? != parent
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
        journal.check().map_err(AppError::Storage)?;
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
            Op::Keep { path, reason, .. } => {
                self.report.conflict(self.dir.join(path), reason);
                Ok(())
            }
            Op::RemoveLocal { id, path } => self.remove_local(&id, &path),
            Op::Trash(id) => self.trash(&id).await,
            Op::MoveLocal { id, from, to } => self.move_local(&id, &from, &to).await,
            Op::MoveRemote { id, to } => self.move_remote(&id, &to).await,
            Op::MakeLocalDir(id) => self.make_local_dir(&id),
            Op::MakeRemoteDir {
                path,
                selection,
                source,
            } => self.make_remote_dir(&path, &selection, &source).await,
            Op::Download(id) | Op::DownloadMissing(id) => self.download(&id).await,
            Op::DownloadOrAdopt(id) => self.download_or_adopt(&id).await,
            Op::UploadUpdate { id, path, source } => {
                // Inherited folder moves need the scan's evidence too.
                // A legal save-by-replacement already present at scan
                // time need not have the old mapping's inode.
                if self.local_meta(&path)? != source
                    || (self.moving_files.contains_key(&id)
                        && !self.scanned_file_matches(&id, &source))
                {
                    self.hold(&id, &path);
                    self.report
                        .conflict(self.dir.join(path), ConflictReason::LocalVersion);
                    return Ok(());
                }
                let w = self.wanted(&id)?.clone();
                let selection = w.selection.clone();
                // Editor replace and timestamp changes can leave every byte intact.
                if let ItemKind::File {
                    md5: Some(expected),
                    ..
                } = &w.item.kind
                {
                    let before = source;
                    let actual = self
                        .fs
                        .md5_hex(&self.dir.join(&path))
                        .await
                        .map_err(AppError::Storage)?;
                    if &actual == expected {
                        let after = self.local_meta(&path)?;
                        if before != after {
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
                self.upload(UploadKind::Update(&id), &path, &selection, source)
                    .await
            }
            Op::UploadNew {
                path,
                selection,
                source,
            } => {
                if self.store.journal().is_some() && self.local_meta(&path)? != source {
                    return Err(AppError::Storage(PortError::isolation()));
                }
                self.upload(UploadKind::New, &path, &selection, source)
                    .await
            }
            Op::Record(id, scanned) => {
                let w = self.wanted(&id)?.clone();
                let saved = self.state.get(&id);
                let current = self.local_meta(&w.path)?;
                let already_mapped = saved.is_some_and(|s| {
                    s.path == w.path && s.selection == w.selection && s.local_inode != 0
                });
                // A directory may gain children during execution. Its device
                // and inode must still match both scan and previous mapping.
                // Repath already moved the evidence, including descendants.
                if (scanned.is_dir
                    && (!current.is_dir
                        || current.device != scanned.device
                        || current.inode == 0
                        || current.inode != scanned.inode
                        || saved
                            .is_some_and(|s| s.local_inode != 0 && s.local_inode != current.inode)))
                    || (!scanned.is_dir && !already_mapped && current != scanned)
                {
                    self.hold(&id, &w.path);
                    self.report
                        .conflict(self.dir.join(&w.path), ConflictReason::LocalVersion);
                    return Ok(());
                }
                if already_mapped {
                    return Ok(());
                }
                self.record(&w.item, &w.selection, &w.path, &current)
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
        let source = self.local_meta(path)?;
        path.parent()
            .and_then(|parent| self.folders.get(parent))
            .filter(|id| {
                !self.held.contains(*id)
                    && verified_parent(path, id, source.device, &self.state, &self.remote, |p| {
                        self.local_meta(p).ok()
                    })
            })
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
        // Only a confirmed step can make a projected path authoritative.
        // Absence at a future destination says nothing about the old copy.
        if synced.path != path {
            self.hold(id, &synced.path);
            self.report
                .conflict(self.dir.join(&synced.path), ConflictReason::RemoteDeletion);
            return Ok(());
        }
        let absolute = self.dir.join(&synced.path);
        self.begin("remove-local", Some(id), None, path, None)?;
        match remove_local_copy(self.fs, &absolute, &synced, self.store.journal()) {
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

    /// A step can use a path released earlier in a swap, but a missing
    /// directory entry alone never releases another item's mapping.
    /// A file can move between two selected folders on the same drive.
    /// Bind a change of selection to a known parent at the exact destination.
    fn move_selection(
        &self,
        id: &DriveItemId,
        to: &Path,
        outgoing: Option<&DriveItemId>,
        device: u64,
    ) -> Result<Option<DriveItemId>, AppError> {
        let saved = self
            .state
            .get(id)
            .ok_or_else(|| AppError::Storage(PortError::isolation()))?;
        let w = self.wanted(id)?;
        let occupied = self.state.values().any(|row| {
            (&row.id != id
                && (row.path == to
                    || (saved.kind == SyncedKind::Folder && row.path.starts_with(to))))
                || (row.kind != SyncedKind::Folder && row.path != to && to.starts_with(&row.path))
        });
        if occupied
            || (saved.kind == SyncedKind::Folder) != (w.item.kind == ItemKind::Folder)
            || (outgoing.is_some() && saved.selection != w.selection)
        {
            return Ok(None);
        }
        if saved.kind == SyncedKind::Folder
            && self
                .state
                .values()
                .any(|row| row.path.starts_with(&saved.path) && row.selection != saved.selection)
        {
            return Ok(None);
        }
        let temporary = outgoing.is_none() && to != w.path && is_aside(to);
        // An intermediate local step uses the physical directory of its
        // source. The remote item's eventual parent may be somewhere else.
        let parent = match (outgoing, w.item.parents.as_slice()) {
            (Some(p), _) => p,
            (None, _) if temporary => {
                let Some(p) = to.parent().and_then(|p| self.folders.get(p)) else {
                    return Ok(None);
                };
                p
            }
            (None, [p]) if to == w.path && id != &w.selection => p,
            (None, _) if to == w.path && id == &w.selection && saved.selection == w.selection => {
                return Ok(Some(saved.selection.clone()));
            }
            _ => return Ok(None),
        };
        let Some(target) = self.remote.get(parent) else {
            return Ok(None);
        };
        if target.drive != w.drive
            || target.item.kind != ItemKind::Folder
            || to.parent() != Some(target.path.as_path())
            || (!temporary && outgoing.is_none() && w.selection != target.selection)
            || self.held.contains(parent)
            || !verified_parent(to, parent, device, &self.state, &self.remote, |p| {
                self.local_meta(p).ok()
            })
            || (saved.selection != target.selection
                && (!matches!(saved.kind, SyncedKind::File | SyncedKind::Folder)
                    || self.remote.get(&saved.selection).is_none_or(|root| {
                        root.drive != w.drive || root.selection != saved.selection
                    })))
        {
            return Ok(None);
        }
        Ok(Some(target.selection.clone()))
    }

    /// A step changes paths, never the identity of a saved subdirectory.
    /// Inspect its physical location, which may be ahead of the journal.
    fn directory_tree_matches(
        &self,
        id: &DriveItemId,
        physical: &Path,
        device: u64,
    ) -> Result<bool, AppError> {
        let root = &self.state[id];
        for row in self
            .state
            .values()
            .filter(|s| s.kind == SyncedKind::Folder && s.path.starts_with(&root.path))
        {
            let path = replace_prefix(&row.path, &root.path, physical);
            if !self
                .fs
                .metadata(&self.dir.join(path))
                .map_err(AppError::Storage)?
                .is_some_and(|m| {
                    m.is_dir && m.device == device && m.inode != 0 && m.inode == row.local_inode
                })
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The provider's new parent says nothing about the old local route.
    /// Walk the current confirmed parents, including completed swap steps.
    /// A displaced file may also have an untracked intermediate directory
    /// from this scan, but still needs independent inode and byte checks.
    fn local_source_matches(
        &self,
        saved: &SyncedItem,
        from: &Path,
        device: u64,
    ) -> Result<bool, AppError> {
        if saved.id == saved.selection {
            return Ok(saved.kind == SyncedKind::Folder && saved.path == from);
        }
        let displaced = saved.path != from;
        for path in from.ancestors().skip(1) {
            let Some(meta) = self
                .fs
                .metadata(&self.dir.join(path))
                .map_err(AppError::Storage)?
            else {
                return Ok(false);
            };
            if !meta.is_dir || meta.device != device || meta.inode == 0 {
                return Ok(false);
            }
            let mut owners = self.state.values().filter(|s| s.path == path);
            if let Some(row) = owners.next() {
                if owners.next().is_some()
                    || row.kind != SyncedKind::Folder
                    || row.local_inode != meta.inode
                    || self.held.contains(&row.id)
                {
                    return Ok(false);
                }
                if row.id == row.selection {
                    return Ok(displaced || row.id == saved.selection);
                }
            } else if !displaced
                || !self
                    .scanned_dirs
                    .get(path)
                    .is_some_and(|s| s.device == device && s.inode == meta.inode)
            {
                return Ok(false);
            }
        }
        Ok(false)
    }

    fn scanned_file_matches(&self, id: &DriveItemId, current: &LocalMetadata) -> bool {
        current.inode != 0
            && self.moving_files.get(id) == Some(current)
            && !self
                .state
                .values()
                .any(|s| &s.id != id && s.local_inode == current.inode)
    }

    /// A parent rename carries its contents even if the plan has no
    /// separate move for them. An in-place edit can travel with it
    /// without becoming the new synchronized baseline.
    fn changed_member(&self, from: &Path, at: &Path) -> Result<Option<DriveItemId>, AppError> {
        for (child, source) in &self.move_sources {
            if !source.path.starts_with(from)
                || (source.path == from && source.scanned.is_some_and(|m| m.is_dir))
            {
                continue;
            }
            let Some(scan) = source.scanned else {
                continue;
            };
            let path = replace_prefix(&source.path, from, at);
            let current = self
                .fs
                .metadata(&self.dir.join(path))
                .map_err(AppError::Storage)?;
            if !current.is_some_and(|m| {
                m.is_dir == scan.is_dir
                    && m.device == scan.device
                    && m.inode != 0
                    && m.inode == scan.inode
            }) {
                return Ok(Some(child.clone()));
            }
        }
        Ok(None)
    }

    async fn move_local(
        &mut self,
        id: &DriveItemId,
        from: &Path,
        to: &Path,
    ) -> Result<(), AppError> {
        let before = self.local_meta(from)?;
        let selection = self.move_selection(id, to, None, before.device)?;
        if before.is_dir && !self.local_dependents_match(id).await? {
            self.hold(id, from);
            return Ok(());
        }
        if before.is_dir
            && let Some(child) = self.changed_member(from, from)?
        {
            self.member_conflict(&child, ConflictReason::LocalVersion)?;
            self.hold(id, from);
            return Ok(());
        }
        let saved = &self.state[id];
        // An editor may replace a file before the scan. A different
        // source after the scan or a second owner cannot authorize a
        // move, even at the saved path within the same selection.
        let displaced = saved.path != from;
        let doc = saved.kind == SyncedKind::GoogleDoc;
        let wanted = self.wanted(id)?;
        let verify_bytes =
            !before.is_dir && (doc || displaced || selection.as_ref() != Some(&saved.selection));
        let source = self.dir.join(from);
        if selection.is_none()
            || doc != matches!(wanted.item.kind, ItemKind::GoogleDoc { .. })
            || (doc && self.reviewed.contains_key(id))
            || before.is_dir != (saved.kind == SyncedKind::Folder)
            || (!before.is_dir && !self.scanned_file_matches(id, &before))
            || !self.local_source_matches(saved, from, before.device)?
            || (before.is_dir && !self.directory_tree_matches(id, from, before.device)?)
            || (verify_bytes
                && (saved.local_inode == 0
                    || before.inode != saved.local_inode
                    || !unchanged(saved, &before)
                    || !self.safe_to_replace(id, &source, Some(before))?
                    || self.local_meta(from)? != before))
        {
            self.hold(id, from);
            self.report.conflict(source, ConflictReason::LocalVersion);
            return Ok(());
        }
        let selection = selection.ok_or_else(|| AppError::Storage(PortError::isolation()))?;
        let dest = self.dir.join(to);
        if let Some(parent) = dest.parent() {
            {
                let _admission = self
                    .store
                    .journal()
                    .map(|j| j.begin_effect())
                    .transpose()
                    .map_err(AppError::Storage)?;
                self.fs.create_dir_all(parent).map_err(AppError::Storage)?;
            }
        }
        if self
            .fs
            .metadata(&dest)
            .map_err(AppError::Storage)?
            .is_some()
        {
            self.hold(id, from);
            self.report.conflict(dest, ConflictReason::LocalVersion);
            // Retain the operation failure without starting an
            // uncertain journal entry for a known occupied target.
            return Err(AppError::Storage(PortError::new(std::io::Error::from(
                std::io::ErrorKind::AlreadyExists,
            ))));
        }
        let temporary = to != wanted.path && is_aside(to);
        let step_parent = if temporary {
            to.parent().and_then(|p| self.folders.get(p)).cloned()
        } else {
            None
        };
        // The intermediate name in a cycle still carries the old bytes.
        // Bind the final step to the generated HTML before touching the file.
        let refresh = if doc && !temporary {
            shortcut_refresh(saved, &wanted.item)
        } else {
            None
        };
        let rebuild = refresh.is_some();
        self.begin("move-local", Some(id), step_parent.as_ref(), to, refresh)?;
        {
            let _admission = self
                .store
                .journal()
                .map(|j| j.begin_effect())
                .transpose()
                .map_err(AppError::Storage)?;
            self.fs.rename(&source, &dest).map_err(AppError::Storage)?;
        }
        if (before.is_dir && self.changed_member(from, to)?.is_some())
            || (verify_bytes && !self.safe_to_replace(id, &dest, Some(before))?)
            || self.local_meta(to)? != before
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        if rebuild {
            // Keep the old row for byte checks. Only the final baseline
            // may be saved by this move, together with its acknowledgement.
            self.download_to(id, Some(before)).await?;
        } else {
            self.repath(id, to, &selection)?;
        }
        // A step aside is half of one move, not a move of its own.
        if !temporary {
            self.report.moved += 1;
        }
        // These are physical coordinates, so only a completed local
        // step changes them, including a temporary step in a swap.
        if before.is_dir {
            super::plan::rename_prefix(&mut self.scanned_dirs, from, to);
            for source in self.move_sources.values_mut() {
                if let Some(mapped) = &mut source.mapped
                    && mapped.starts_with(from)
                {
                    *mapped = replace_prefix(mapped, from, to);
                }
                if let Some(aside) = &mut source.temporary
                    && aside.starts_with(from)
                {
                    *aside = replace_prefix(aside, from, to);
                }
                if source.target != from && source.target.starts_with(from) {
                    source.target = replace_prefix(&source.target, from, to);
                }
                if source.path.starts_with(from) {
                    source.path = replace_prefix(&source.path, from, to);
                }
            }
        }
        if let Some(source) = self.move_sources.get_mut(id) {
            source.path = to.to_owned();
            source.mapped = Some(to.to_owned());
            source.temporary = None;
            if !temporary {
                source.release = None;
            }
        }
        Ok(())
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

    /// The ID identifies the moved item even when the user has already moved
    /// its local copy. Record this step's destination, including a temporary one.
    fn repath(
        &mut self,
        id: &DriveItemId,
        to: &Path,
        selection: &DriveItemId,
    ) -> Result<(), AppError> {
        let mut root = self
            .state
            .get(id)
            .cloned()
            .ok_or_else(|| AppError::Storage(PortError::isolation()))?;
        let folder = root.kind == SyncedKind::Folder;
        if folder && !self.directory_tree_matches(id, to, self.local_meta(to)?.device)? {
            return Err(AppError::Storage(PortError::isolation()));
        }
        root.selection = selection.clone();
        let from = std::mem::replace(&mut root.path, to.to_owned());
        self.save(&root)?;
        self.state.insert(id.clone(), root);

        if folder {
            // Only saved descendants inherit the prefix change. The planner
            // already indexed Drive parents by their final paths in folders.
            let children: Vec<_> = self
                .state
                .values()
                .filter(|s| &s.id != id && s.path != from && s.path.starts_with(&from))
                .map(|s| s.id.clone())
                .collect();
            for child in children {
                let mut row = self.state[&child].clone();
                row.path = replace_prefix(&row.path, &from, to);
                row.selection = selection.clone();
                self.save(&row)?;
                self.state.insert(child, row);
            }
        }
        Ok(())
    }

    fn provider_descendants(&self, id: &DriveItemId) -> Vec<DriveItemId> {
        provider_descendants(&self.remote, id)
    }

    fn moved_selection(&mut self, id: &DriveItemId, selection: &DriveItemId) {
        for child in self.provider_descendants(id) {
            if let Some(row) = self.remote.get_mut(&child) {
                row.selection = selection.clone();
            }
        }
    }

    /// Recheck scan anchors from the selected root down. A file in
    /// place of a directory must be reported before looking below it.
    fn route_intact(&self, path: &Path) -> Result<bool, AppError> {
        let mut prefix = PathBuf::new();
        for part in path.parent().unwrap_or(Path::new("")).components() {
            prefix.push(part);
            if let Some(scan) = self.scanned_dirs.get(&prefix) {
                let current = self
                    .fs
                    .metadata(&self.dir.join(&prefix))
                    .map_err(AppError::Storage)?;
                if !current.is_some_and(|m| {
                    m.is_dir && m.inode != 0 && m.inode == scan.inode && m.device == scan.device
                }) || self.state.values().any(|row| {
                    row.kind == SyncedKind::Folder
                        && row.path == prefix
                        && row.local_inode != scan.inode
                }) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// A file already on its own route may have an unsent local edit.
    /// Only the exact update scheduled for this scan can follow that
    /// rename. It cannot authorize moving a folder on Drive.
    fn local_update_matches(
        &self,
        check: MemberCheck,
        saved: &SyncedItem,
        meta: &LocalMetadata,
    ) -> bool {
        let source = &self.move_sources[&saved.id];
        check == MemberCheck::Local
            && source.update
            && !source.remote_edit
            && saved.kind == SyncedKind::File
            && source.path == saved.path
            && source.mapped.as_ref() == Some(&saved.path)
            && source.scanned == Some(*meta)
            && self.scanned_file_matches(&saved.id, meta)
    }

    /// Trace ownership to the end of the chain before any containing
    /// folder can move. A fully checked cycle is a swap. An unrelated
    /// obstacle belongs to the step that would actually encounter it.
    fn blocked_target(
        &self,
        first: &DriveItemId,
        check: MemberCheck,
    ) -> Result<Option<(DriveItemId, PathBuf)>, AppError> {
        let mut current = first.clone();
        let mut seen = HashSet::new();
        while seen.insert(current.clone()) {
            let step = &self.move_sources[&current];
            let path = &step.target;
            if let Some(aside) = &step.temporary
                && !matches!(self.fs.metadata(&self.dir.join(aside)), Ok(None))
            {
                return Ok(Some((current, aside.clone())));
            }
            if path == &step.path && !step.awaits_release {
                break;
            }
            let blocked = || Some((current.clone(), path.clone()));
            if !self.route_intact(path)? {
                return Ok(blocked());
            }
            let absolute = self.dir.join(path);
            let Ok(occupant) = self.fs.metadata(&absolute) else {
                return Ok(blocked());
            };
            let mut owners = self.move_sources.iter().filter(|(id, s)| {
                *id != &current
                    && self.state.contains_key(*id)
                    && (&s.path == path || s.mapped.as_ref() == Some(path))
            });
            let Some((id, source)) = owners.next() else {
                return Ok(if occupant.is_some() { blocked() } else { None });
            };
            let saved = &self.state[id];
            if owners.next().is_some() || (path != &source.path && occupant.is_some()) {
                return Ok(blocked());
            }
            let owner_blocked = || Some((id.clone(), source.path.clone()));
            if source.conflict.is_some()
                || self.held.contains(id)
                || self
                    .protected
                    .iter()
                    .any(|h| h.protects(Some(id), path) || h.protects(Some(id), &source.path))
                || !self.route_intact(&source.path)?
            {
                return Ok(owner_blocked());
            }
            // Only a later restoration can depend on rebinding an
            // absent file. Follow its owner to a verified free end.
            if let (Some(a), Some(b)) = (source.restore, step.restore)
                && a < b
                && source.target != source.path
                && source.mapped.as_ref() == Some(path)
                && &source.path == path
                && source.scanned.is_none()
                && self.remote.contains_key(id)
            {
                if occupant.is_some() {
                    return Ok(owner_blocked());
                }
                current = id.clone();
                continue;
            }
            if !matches!((source.release,step.claim),(Some(a),Some(b)) if a<b) {
                return Ok(blocked());
            }
            let absolute = self.dir.join(&source.path);
            let Ok(Some(meta)) = self.fs.metadata(&absolute) else {
                return Ok(owner_blocked());
            };
            let update = self.local_update_matches(check, saved, &meta);
            if meta.inode == 0
                || (!update && meta.inode != saved.local_inode)
                || !self.local_source_matches(saved, &source.path, meta.device)?
            {
                return Ok(owner_blocked());
            }
            if meta.is_dir {
                if saved.kind != SyncedKind::Folder
                    || source
                        .scanned
                        .is_none_or(|s| s.inode != meta.inode || s.device != meta.device)
                {
                    return Ok(owner_blocked());
                }
            } else if source.scanned != Some(meta)
                || (!update
                    && (!unchanged(saved, &meta)
                        || !self.safe_to_replace(id, &absolute, Some(meta))?))
                || self.fs.metadata(&absolute).map_err(AppError::Storage)? != Some(meta)
                || (self.moving_files.contains_key(id) && !self.scanned_file_matches(id, &meta))
            {
                return Ok(owner_blocked());
            }
            // A removal has no destination. A moving owner, even one
            // outside the provider subtree, has a further dependency.
            if source.target == source.path {
                return Ok(if self.remote.contains_key(id) {
                    blocked()
                } else {
                    None
                });
            }
            current = id.clone();
        }
        Ok(None)
    }

    /// A member can enter a folder on Drive before its local copy
    /// follows. Check both endpoints before carrying the folder.
    fn member_paths_match(
        &mut self,
        child: &DriveItemId,
        check: MemberCheck,
    ) -> Result<bool, AppError> {
        let Some(source) = self.move_sources.get(child) else {
            return Ok(false);
        };
        if !self.route_intact(&source.path)? {
            self.member_conflict(child, ConflictReason::LocalVersion)?;
            return Ok(false);
        }
        if (check != MemberCheck::Folder || source.temporary.is_some())
            && let Some((blocked, target)) = self.blocked_target(child, check)?
        {
            if self.held.contains(&blocked)
                || self
                    .protected
                    .iter()
                    .any(|h| h.protects(Some(&blocked), &target))
            {
                return Ok(false);
            }
            let folder = self
                .remote
                .get(&blocked)
                .is_some_and(|w| w.item.kind == ItemKind::Folder);
            let reason = if self
                .fs
                .metadata(&self.dir.join(&target))
                .ok()
                .flatten()
                .is_some_and(|m| m.is_dir != folder)
            {
                ConflictReason::TypeClash
            } else {
                ConflictReason::LocalVersion
            };
            self.member_conflict_at(&blocked, &target, reason)?;
            return Ok(false);
        }
        let Some(saved) = self.state.get(child) else {
            return Ok(true);
        };
        if let Some(scan) = source.scanned
            && ((saved.kind == SyncedKind::Folder
                && !self
                    .fs
                    .metadata(&self.dir.join(&source.path))
                    .map_err(AppError::Storage)?
                    .is_some_and(|m| {
                        m.is_dir
                            && m.inode != 0
                            && m.inode == saved.local_inode
                            && m.inode == scan.inode
                            && m.device == scan.device
                    }))
                || (source.release.is_some()
                    && !self.local_source_matches(saved, &source.path, scan.device)?))
        {
            self.member_conflict(child, ConflictReason::LocalVersion)?;
            return Ok(false);
        }
        Ok(true)
    }

    async fn local_dependents_match(&mut self, id: &DriveItemId) -> Result<bool, AppError> {
        // Keep can refer only to a new local name. Preserve the ID and
        // physical evidence before a parent changes the saved prefix.
        // Include files that have already left this parent on Drive.
        let root = &self.state[id].path;
        let mut members = self.provider_descendants(id);
        members.extend(
            self.move_sources
                .iter()
                .filter(|(_, s)| s.path.starts_with(root) && s.conflict.is_some())
                .map(|(id, _)| id.clone()),
        );
        members.sort();
        members.dedup();
        let mut matches = true;
        for child in members {
            let Some(source) = self.move_sources.get(&child) else {
                continue;
            };
            if let Some(reason) = source.conflict {
                if !self
                    .protected
                    .iter()
                    .any(|h| h.item.as_ref() == Some(&child))
                {
                    self.member_conflict(&child, reason)?;
                }
                matches = false;
            } else if (source.release.is_some()
                || source.awaits_release
                || (source.claim.is_some()
                    && (source.target != source.path
                        || source.remote_edit
                        || !self.state.contains_key(&child))))
                && self
                    .disputed_member(&child, MemberCheck::Local, false)
                    .await?
            {
                matches = false;
            }
        }
        Ok(matches)
    }

    async fn protect_moving_files(&mut self, ops: &[Op]) -> Result<(), AppError> {
        // Bind releases to the final, filtered schedule. In a swap the
        // first step vacates the saved name and the last claims the new
        // one. Directory cleanup runs last and is never a promise that
        // the name will be free for an earlier dependent operation.
        for (index, op) in ops.iter().enumerate() {
            let Some(id) = op_item(op) else {
                continue;
            };
            let Some(source) = self.move_sources.get_mut(id) else {
                continue;
            };
            match op {
                Op::MoveLocal { to, .. } => {
                    source.release.get_or_insert(index);
                    source.claim = Some(index);
                    if is_aside(to) && *to != self.remote[id].path {
                        source.temporary =
                            to.file_name().map(|name| source.path.with_file_name(name));
                    }
                }
                Op::RemoveLocal { .. } if self.state[id].kind != SyncedKind::Folder => {
                    source.release = Some(index);
                }
                Op::UploadUpdate {
                    source: meta, path, ..
                } if source.scanned == Some(*meta)
                    && self.remote.get(id).is_some_and(|w| w.path == *path) =>
                {
                    source.update = true;
                }
                Op::DownloadMissing(_) | Op::MakeLocalDir(_) => {
                    source.restore = Some(index);
                    source.claim.get_or_insert(index);
                }
                Op::Download(_) | Op::DownloadOrAdopt(_) | Op::Record(..) => {
                    source.claim.get_or_insert(index);
                }
                _ => {}
            }
        }
        // A renamed child which disappeared from Drive has no provider
        // parent left to visit. Keep each physical name and its original
        // ID before even a temporary step can change the stored prefix.
        let mut paths = Vec::new();
        let aliases: Vec<_> = self
            .move_sources
            .iter()
            .filter(|(_, s)| !s.deleted_aliases.is_empty())
            .map(|(id, s)| (id.clone(), s.deleted_aliases.clone()))
            .collect();
        for (child, names) in aliases {
            self.held.insert(child.clone());
            paths.push(self.state[&child].path.clone());
            for name in names {
                if !self
                    .protected
                    .iter()
                    .any(|h| h.item.as_ref() == Some(&child) && h.path == name)
                {
                    self.member_conflict_at(&child, &name, ConflictReason::RemoteDeletion)?;
                }
                paths.push(name);
            }
        }
        for op in ops {
            let (Op::MoveRemote { id, .. } | Op::MoveLocal { id, .. }) = op else {
                continue;
            };
            if self.state[id].kind != SyncedKind::Folder {
                continue;
            }
            if !self.member_paths_match(id, MemberCheck::Folder)? {
                self.held.insert(id.clone());
                continue;
            }
            if matches!(op, Op::MoveLocal { .. }) {
                let from = &self.state[id].path;
                if let Some(child) = self.changed_member(from, from)? {
                    if !self
                        .protected
                        .iter()
                        .any(|h| h.item.as_ref() == Some(&child))
                    {
                        self.member_conflict(&child, ConflictReason::LocalVersion)?;
                    }
                    self.held.insert(id.clone());
                } else if !self.local_dependents_match(id).await? {
                    self.held.insert(id.clone());
                }
            } else {
                for child in self.provider_descendants(id) {
                    if self
                        .disputed_member(&child, MemberCheck::Provider, false)
                        .await?
                    {
                        self.held.insert(id.clone());
                    }
                }
            }
        }
        // A later refusal in a swap must also hold the first step
        // aside. Close the set of connected moves before any mutation.
        if !self.held.is_empty() {
            let mut added = HashSet::new();
            loop {
                let prior = added.len();
                for op in ops {
                    let (id, from, to) = match op {
                        Op::MoveLocal { id, from, to } => (id, Some(from), to),
                        Op::MoveRemote { id, to } => (id, None, to),
                        _ => continue,
                    };
                    let ends = [
                        Some(to),
                        from,
                        self.state.get(id).map(|s| &s.path),
                        self.remote.get(id).map(|w| &w.path),
                    ];
                    if (self.held.contains(id)
                        || ends.iter().flatten().any(|p| {
                            paths
                                .iter()
                                .any(|q: &PathBuf| p.starts_with(q) || q.starts_with(p))
                        }))
                        && added.insert(id.clone())
                    {
                        self.held.insert(id.clone());
                        paths.extend(ends.into_iter().flatten().cloned());
                    }
                }
                if prior == added.len() {
                    break;
                }
            }
        }
        Ok(())
    }

    async fn disputed_member(
        &mut self,
        child: &DriveItemId,
        check: MemberCheck,
        changed_since_scan: bool,
    ) -> Result<bool, AppError> {
        if !self.member_paths_match(child, check)? {
            return Ok(true);
        }
        let Some(wanted) = self.remote.get(child) else {
            return Ok(true);
        };
        let prior = self.state.get(child);
        let source = self.move_sources.get(child);
        if self.protected.iter().any(|h| {
            h.protects(Some(child), &wanted.path)
                || prior.is_some_and(|s| h.protects(Some(child), &s.path))
                || source.is_some_and(|s| h.protects(Some(child), &s.path))
        }) {
            return Ok(true);
        }
        let Some(source) = source else {
            return Ok(true);
        };
        let absolute = self.dir.join(&source.path);
        let before = self.fs.metadata(&absolute).map_err(AppError::Storage)?;
        let mut reason = source.conflict;
        if source.awaits_release && reason.is_none() && !changed_since_scan {
            // The checked occupant is a predecessor, not an adoption.
            return Ok(false);
        }
        if let Some(meta) = before
            && meta.is_dir != (wanted.item.kind == ItemKind::Folder)
        {
            reason = Some(ConflictReason::TypeClash);
        }
        if reason.is_none() && !changed_since_scan {
            let compatible = if let Some(saved) = prior {
                // A file brought into this folder on Drive may still
                // have a displaced local source. Check the move's byte
                // evidence before dispatching its provider parent.
                let moving = self.moving_files.contains_key(child);
                let same_identity = match (source.scanned, before) {
                    (None, None) => true,
                    (Some(scan), Some(meta)) => {
                        scan.is_dir == meta.is_dir
                            && scan.device == meta.device
                            && scan.inode != 0
                            && scan.inode == meta.inode
                    }
                    _ => false,
                };
                if before.is_some_and(|meta| self.local_update_matches(check, saved, &meta)) {
                    true
                } else if !moving
                    && (!source.remote_edit || (source.scanned.is_none() && before.is_none()))
                {
                    // Restoring an absent copy does not replace local bytes.
                    same_identity
                } else {
                    before == source.scanned
                        && before.is_some_and(|m| {
                            !moving
                                || (unchanged(saved, &m) && self.scanned_file_matches(child, &m))
                        })
                        && self.safe_to_replace(child, &absolute, before)?
                }
            } else {
                // Use the very same comparison as adoption, before
                // exposing any bytes to another selected directory.
                match before {
                    None => source.scanned.is_none(),
                    Some(meta) if meta.is_dir => source
                        .scanned
                        .is_some_and(|scan| self.unclaimed_directory(&scan, &meta)),
                    Some(meta) => {
                        meta.inode != 0
                            && before == source.scanned
                            && self.same_content(&wanted.item, &absolute).await?
                    }
                }
            };
            if compatible && self.fs.metadata(&absolute).map_err(AppError::Storage)? == before {
                return Ok(false);
            }
        }
        self.member_conflict(child, reason.unwrap_or(ConflictReason::LocalVersion))?;
        Ok(true)
    }

    fn member_conflict(
        &mut self,
        child: &DriveItemId,
        reason: ConflictReason,
    ) -> Result<(), AppError> {
        let path = self.move_sources[child].path.clone();
        self.member_conflict_at(child, &path, reason)
    }

    fn member_conflict_at(
        &mut self,
        child: &DriveItemId,
        path: &Path,
        reason: ConflictReason,
    ) -> Result<(), AppError> {
        let source = &self.move_sources[child];
        let saved = self.state.get(child);
        let absolute = self.dir.join(path);
        // An invalid ancestor can itself prevent reading the leaf.
        // Missing evidence never authorizes a write.
        let before = self.fs.metadata(&absolute).ok().flatten();
        let inode = before.map_or(0, |m| m.inode);
        let digest = before
            .filter(|m| !m.is_dir)
            .and_then(|_| self.fs.cleanup_digest(&absolute).ok());
        let key = match reason {
            ConflictReason::TypeClash => "type-clash",
            ConflictReason::ReadOnly => "read-only",
            ConflictReason::RemoteDeletion => "remote-deletion",
            _ => "local-version",
        };
        let revision = format!(
            "inode={inode}:digest={}:{}",
            digest.as_deref().unwrap_or_default(),
            saved.map(revision).unwrap_or_default()
        );
        if let Some(journal) = self.store.journal() {
            journal
                .conflict(&self.account.id, Some(child), path, key, &revision)
                .map_err(AppError::Storage)?;
        }
        self.report.conflict(absolute, reason);
        for path in [path, &source.path, &source.target]
            .into_iter()
            .chain(saved.map(|s| s.path.as_path()))
            .chain(self.remote.get(child).map(|w| w.path.as_path()))
        {
            self.protected.push(crate::ports::ConflictHold {
                item: Some(child.clone()),
                path: path.to_owned(),
                reason: key.into(),
                inode,
                digest: digest.clone(),
            });
        }
        Ok(())
    }

    /// The provider moves every actual member. Reconcile fresh, unfiltered
    /// child listings with the current ID graph, including earlier receipts.
    async fn provider_tree_matches(
        &mut self,
        token: &crate::ports::AccessToken,
        id: &DriveItemId,
    ) -> Result<bool, AppError> {
        let mut expected: HashSet<_> = self.provider_descendants(id).into_iter().collect();
        let mut pending = vec![id.clone()];
        let mut consistent = true;
        while let Some(parent) = pending.pop() {
            for item in self
                .drive
                .fresh_children(token, &parent)
                .await
                .map_err(AppError::Drive)?
            {
                if !expected.remove(&item.id) {
                    self.held.insert(item.id.clone());
                    consistent = false;
                    continue;
                }
                let changed = self.remote[&item.id].item != item;
                let disputed = self
                    .disputed_member(&item.id, MemberCheck::Provider, changed)
                    .await?;
                if item.parents.as_slice() != std::slice::from_ref(&parent)
                    || disputed
                    || changed
                    || self.held.contains(&item.id)
                {
                    consistent = false;
                }
                if item.kind == ItemKind::Folder {
                    pending.push(item.id);
                }
            }
        }
        Ok(consistent && expected.is_empty())
    }

    /// Drive moves a directory with its contents in a single request.
    /// A later file move cannot undo temporary exposure of a file the
    /// user already took out. Check saved members still present on Drive,
    /// without demanding a local copy of newly arriving Drive children.
    fn outgoing_tree_matches(
        &self,
        id: &DriveItemId,
        physical: &Path,
        device: u64,
    ) -> Result<bool, AppError> {
        if !self.directory_tree_matches(id, physical, device)? {
            return Ok(false);
        }
        let from = &self.state[id].path;
        for row in self.state.values().filter(|s| {
            s.kind != SyncedKind::Folder
                && s.path.starts_with(from)
                && self.remote.contains_key(&s.id)
        }) {
            let path = replace_prefix(&row.path, from, physical);
            if !self
                .fs
                .metadata(&self.dir.join(path))
                .map_err(AppError::Storage)?
                .is_some_and(|m| {
                    !m.is_dir && m.device == device && m.inode != 0 && m.inode == row.local_inode
                })
            {
                return Ok(false);
            }
        }
        Ok(true)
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
        let from_parent = w
            .item
            .parents
            .first()
            .cloned()
            .ok_or_else(|| AppError::Drive(PortError::new(format!("{id} has no parent"))))?;
        let to_parent = self.folder_id(to)?;
        let selection = self.move_selection(id, to, Some(&to_parent), before.device)?;
        if selection.is_none()
            || before.is_dir != (w.item.kind == ItemKind::Folder)
            || (before.is_dir && !self.outgoing_tree_matches(id, to, before.device)?)
        {
            self.hold(id, &w.path);
            self.report
                .conflict(self.dir.join(to), ConflictReason::LocalVersion);
            return Ok(());
        }
        let selection = selection.ok_or_else(|| AppError::Storage(PortError::isolation()))?;
        let name = destination_name(to, &w.item.kind);
        let token = self.tokens.access_token(self.account).await?;
        if self.store.journal().is_some()
            && (!crate::ports::revision_evidence(&w.item)
                || !w.item.capabilities.edit
                || w.item.parents.len() != 1)
            || self.local_meta(to)? != before
        {
            self.hold(id, &w.path);
            self.report
                .conflict(self.dir.join(to), ConflictReason::LocalVersion);
            return Ok(());
        }
        if let Some(journal) = self.store.journal() {
            // The child can still point at the same parent after that
            // parent has left the selected source. Check both live routes.
            let source = self.selected_route(Some(&from_parent), &w.drive)?;
            let origin = crate::ports::observation_route(self.drive, &token, &from_parent, &source)
                .await
                .map_err(AppError::Drive)?;
            if origin.root.as_str() != w.drive || source.last() != Some(&w.selection) {
                return Err(AppError::Storage(PortError::isolation()));
            }
            if from_parent != to_parent {
                let route = self.selected_route(Some(&to_parent), &w.drive)?;
                crate::ports::check_destination(
                    self.drive,
                    journal,
                    &self.account.id,
                    &token,
                    &to_parent,
                )
                .await
                .map_err(AppError::Drive)?;
                let dest = crate::ports::creation_route(self.drive, &token, &to_parent, &route)
                    .await
                    .map_err(AppError::Drive)?;
                if dest.root.as_str() != w.drive || route.last() != Some(&selection) {
                    return Err(AppError::Storage(PortError::isolation()));
                }
            }
            if (before.is_dir && !self.provider_tree_matches(&token, id).await?)
                || self.drive.item(&token, id).await.map_err(AppError::Drive)? != w.item
                || self.local_meta(to)? != before
                || self.folder_id(to)? != to_parent
            {
                self.hold(id, &w.path);
                self.report
                    .conflict(self.dir.join(to), ConflictReason::LocalVersion);
                return Ok(());
            }
        }
        if before.is_dir && !self.outgoing_tree_matches(id, to, before.device)? {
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
        self.repath(id, to, &selection)?;
        if let Some(w) = self.remote.get_mut(id) {
            w.selection = selection.clone();
            w.item = item.clone();
            w.path = to.to_owned();
        }
        if item.kind == ItemKind::Folder {
            self.folders.insert(to.to_owned(), id.clone());
            if w.selection != selection {
                self.moved_selection(id, &selection);
            }
        }
        if matches!(item.kind, ItemKind::GoogleDoc { .. }) {
            // A confirmed rename updates the generated title. Revalidate
            // against the old baseline even after the remote move.
            return self.download(id).await;
        }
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
        {
            let _admission = self
                .store
                .journal()
                .map(|j| j.begin_effect())
                .transpose()
                .map_err(AppError::Storage)?;
            self.fs.create_new_dir(&dest).map_err(AppError::Storage)?;
        }
        self.folders.insert(w.path.clone(), id.clone());
        let meta = self.local_meta(&w.path)?;
        if !meta.is_dir || meta.inode == 0 || w.item.kind != ItemKind::Folder {
            return Err(AppError::Storage(PortError::isolation()));
        }
        self.record(&w.item, &w.selection, &w.path, &meta)
    }

    fn unclaimed_directory(&self, scanned: &LocalMetadata, current: &LocalMetadata) -> bool {
        current.is_dir
            && current.inode != 0
            && current.inode == scanned.inode
            && current.device == scanned.device
            && !self
                .state
                .values()
                .any(|s| s.kind == SyncedKind::Folder && s.local_inode == current.inode)
    }

    async fn make_remote_dir(
        &mut self,
        path: &Path,
        selection: &DriveItemId,
        scanned: &LocalMetadata,
    ) -> Result<(), AppError> {
        let token = self.tokens.access_token(self.account).await?;
        let source = self.local_meta(path)?;
        if !self.unclaimed_directory(scanned, &source) {
            self.report
                .conflict(self.dir.join(path), ConflictReason::LocalVersion);
            return Ok(());
        }
        let parent = self.folder_id(path)?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.begin_checked("mkdir", None, Some(&parent), path, None, Some(&source))?;
        let planned = self.reserve_create(&token, path, &source).await?;
        let item = self
            .drive
            .create_reserved_folder(&token, &parent, &name, planned.as_ref(), &|| {
                if self.check_policy().is_err()
                    || !self.unclaimed_directory(scanned, &source)
                    || self.local_meta(path).ok() != Some(source)
                    || self.folder_id(path).ok().as_ref() != Some(&parent)
                {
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

    fn begin_download(
        &self,
        row: &Wanted,
        displaced: bool,
    ) -> Result<Option<Box<dyn crate::ports::DownloadReceipt + '_>>, AppError> {
        let Some(journal) = self.store.journal() else {
            return Ok(None);
        };
        let id = &row.item.id;
        let action = if displaced {
            "update"
        } else if self
            .active
            .as_ref()
            .is_some_and(|op| op.intent.action == "move-local")
        {
            "move-local"
        } else {
            "download"
        };
        let key = (
            action.to_owned(),
            Some(id.to_string()),
            row.path.to_string_lossy().into_owned(),
        );
        let plan = match self.discoveries.0.get(&key) {
            Some((drive, plan)) if drive == &row.drive => Some(plan.as_ref()),
            Some(_) => return Err(AppError::Storage(PortError::isolation())),
            None => None,
        };
        self.check_policy()?;
        journal
            .begin_download(crate::ports::DownloadAttempt {
                account: &self.account.id,
                drive: &row.drive,
                item: &row.item,
                path: &row.path,
                prior: self.state.get(id).map(SyncedItem::revision),
                plan,
                operation: self.active.as_ref().map(|op| op.id.as_str()),
                review: self.reviewed.get(id).map(|d| d.evidence.as_str()),
                displaced,
            })
            .map(Some)
            .map_err(AppError::Storage)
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
            let mut out = self
                .fs
                .begin_staged(&target, Some(journal))
                .await
                .map_err(copy_error)?;
            {
                // Allocate or register the entire outstanding copy under
                // the device lock. Never retain that lock during transfer.
                out.allocate(|| journal.displaced_capacity(size), size, None)
                    .map_err(copy_error)?;
            }
            drop(journal.displaced_capacity(0).map_err(copy_error)?);
            if decision.effect == "local" {
                let receipt = self.begin_download(row, true)?;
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
                let checked =
                    (out.written() == size && out.md5_hex() == digest).then(|| digest.clone());
                if let Some(receipt) = receipt {
                    receipt.finish(checked).map_err(AppError::Storage)?;
                }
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
                .publish_staged(out, modified, || {
                    journal.check()?;
                    drop(journal.displaced_capacity(0)?);
                    journal.begin_effect().map(Some)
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
            let evidence =
                std::sync::Arc::new(crate::mass_changes::PlannedChange::intent(&publication));
            journal
                .observe(
                    &self.account.id,
                    &[(
                        {
                            let mut file =
                                crate::ports::MassFile::copy(&row.drive, id, &decision.evidence)
                                    .map_err(AppError::Storage)?;
                            file.plan = Some(evidence.clone());
                            file
                        },
                        crate::ports::Change::Addition,
                    )],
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
            let mut out = self
                .fs
                .begin_staged(&sibling, Some(journal))
                .await
                .map_err(sibling_error)?;
            out.allocate(|| journal.destination_capacity(&sibling, size), size, None)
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
            let op = journal
                .enqueue_observed(publication, &row.drive, &evidence)
                .map_err(AppError::Storage)?;
            journal.dispatch(&op).map_err(AppError::Storage)?;
            let result = self
                .fs
                .publish_staged(out, modified, || {
                    journal.check()?;
                    drop(journal.destination_capacity(&sibling, 0)?);
                    if self.fs.metadata(&sibling)?.is_some() {
                        return Err(PortError::isolation());
                    }
                    self.check_review(id).map_err(|_| PortError::isolation())?;
                    journal.begin_effect().map(Some)
                })
                .await
                .map_err(sibling_error);
            if result.is_err() || self.fs.cleanup_digest(&sibling).ok().as_ref() != Some(&digest) {
                journal.uncertain(&op).map_err(AppError::Storage)?;
                return Err(invalid());
            }
            journal
                .confirm_observed(&op, id, &[], Some(&result?))
                .map_err(AppError::Storage)?;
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
        self.download_to(id, None).await
    }

    async fn download_to(
        &mut self,
        id: &DriveItemId,
        moved: Option<LocalMetadata>,
    ) -> Result<(), AppError> {
        self.preserve_review(id).await?;
        let w = self.wanted(id)?.clone();
        let path = self.dir.join(&w.path);
        // Only the item's own copy may be replaced. Anything else there is
        // another item's file that could not move away, or the user's.
        let own = moved.is_some() || self.state.get(id).is_some_and(|s| s.path == w.path);
        let existing = self.fs.metadata(&path).map_err(AppError::Storage)?;
        // Once rename has run a refusal must leave an uncertain operation.
        // Never recreate a vanished source or confirm a move without a save.
        let refused = || {
            if moved.is_some() {
                Err(AppError::Storage(PortError::isolation()))
            } else {
                Ok(())
            }
        };
        if (moved.is_some() && existing != moved)
            || (own && existing.is_some() && !self.safe_to_replace(id, &path, existing)?)
        {
            self.report.conflict(path, ConflictReason::LocalVersion);
            return refused();
        }
        if !own && existing.is_some() {
            return Err(AppError::Storage(PortError::new(format!(
                "{} is in the way",
                path.display()
            ))));
        }
        if let Some(parent) = path.parent() {
            {
                let _admission = self
                    .store
                    .journal()
                    .map(|j| j.begin_effect())
                    .transpose()
                    .map_err(AppError::Storage)?;
                self.fs.create_dir_all(parent).map_err(AppError::Storage)?;
            }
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
        let mut writer = self
            .fs
            .begin_staged(&path, self.store.journal())
            .await
            .map_err(download_error)?;
        if let Some((journal, size)) = reservation {
            writer
                .allocate(|| journal.destination_capacity(&path, size), size, existing)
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
                if moved.is_some() {
                    let token = self.tokens.access_token(self.account).await?;
                    if self.drive.item(&token, id).await.map_err(AppError::Drive)? != w.item {
                        return Err(AppError::Drive(PortError::isolation()));
                    }
                }
            }
            ItemKind::File { md5, size } => {
                let token = self.tokens.access_token(self.account).await?;
                let receipt = self.begin_download(&w, false)?;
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
                let matching = writer.written() == *size
                    && self.drive.item(&token, id).await.map_err(AppError::Drive)? == w.item;
                let digest = writer.md5_hex();
                let checksum = md5
                    .as_ref()
                    .is_none_or(|expected| expected.is_empty() || *expected == digest);
                if let Some(receipt) = receipt {
                    receipt
                        .finish((matching && checksum).then_some(digest))
                        .map_err(AppError::Storage)?;
                }
                if !matching {
                    return Err(AppError::Drive(PortError::isolation()));
                }
                if !checksum {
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
            return refused();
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
            .publish_staged(writer, w.item.modified, || {
                if let Some(source) = moved {
                    self.check_policy().map_err(|_| PortError::isolation())?;
                    if self
                        .move_selection(id, &w.path, None, source.device)
                        .map_err(|_| PortError::isolation())?
                        .as_ref()
                        != Some(&w.selection)
                    {
                        return Err(PortError::isolation());
                    }
                }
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
                self.store.journal().map(|j| j.begin_effect()).transpose()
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
        if let Some(source) = moved {
            if meta.device != source.device
                || meta.inode == 0
                || !self.same_content(&w.item, &path).await?
                || self.local_meta(&w.path)? != meta
            {
                return Err(AppError::Storage(PortError::isolation()));
            }
        } else {
            self.progress.bytes_done += meta.size;
            self.report.downloaded += 1;
            self.report.downloaded_bytes += meta.size;
        }
        self.record(&w.item, &w.selection, &w.path, &meta)
    }

    async fn download_or_adopt(&mut self, id: &DriveItemId) -> Result<(), AppError> {
        let w = self.wanted(id)?.clone();
        let path = self.dir.join(&w.path);
        let before = self.local_meta(&w.path)?;
        let identical = self.same_content(&w.item, &path).await?;
        if identical && self.local_meta(&w.path)? == before {
            return self.record(&w.item, &w.selection, &w.path, &before);
        }
        self.report.conflict(path, ConflictReason::LocalVersion);
        Ok(())
    }

    async fn same_content(&self, item: &DriveItem, path: &Path) -> Result<bool, AppError> {
        Ok(match &item.kind {
            ItemKind::File { md5: Some(md5), .. } => {
                self.fs.md5_hex(path).await.map_err(AppError::Storage)? == *md5
            }
            // Shortcuts have a deterministic local representation.
            ItemKind::GoogleDoc { url } => {
                let shortcut = google_doc_shortcut(&item.name, url);
                self.fs
                    .has_content(path, shortcut.as_bytes())
                    .await
                    .map_err(AppError::Storage)?
            }
            _ => false,
        })
    }

    async fn upload(
        &mut self,
        kind: UploadKind<'_>,
        path: &Path,
        selection: &DriveItemId,
        meta: LocalMetadata,
    ) -> Result<(), AppError> {
        // The source is fixed before any asynchronous digest or adoption
        // check. Reopening the file must not establish a new identity.
        if self.local_meta(path)? != meta {
            self.report
                .conflict(self.dir.join(path), ConflictReason::LocalVersion);
            return Ok(());
        }
        let mut reader = self
            .fs
            .open_read(&self.dir.join(path))
            .await
            .map_err(AppError::Storage)?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let directory = self.folder_id(path)?;
        let parent = match kind {
            UploadKind::New => Some(directory.clone()),
            UploadKind::Update(id) => {
                if self.wanted(id)?.item.parents.as_slice() != std::slice::from_ref(&directory) {
                    return Err(AppError::Storage(PortError::isolation()));
                }
                None
            }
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
                    if self.folder_id(path).ok().as_ref() != Some(&directory) {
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
        | Op::DownloadMissing(id)
        | Op::DownloadOrAdopt(id)
        | Op::Record(id, _)
        | Op::RemoveLocal { id, .. }
        | Op::MoveLocal { id, .. }
        | Op::MoveRemote { id, .. }
        | Op::UploadUpdate { id, .. } => Some(id),
        Op::Keep { owner, .. } => owner.as_ref(),
        Op::MakeRemoteDir { .. } | Op::UploadNew { .. } => None,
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
        | Op::DownloadMissing(id)
        | Op::DownloadOrAdopt(id)
        | Op::Record(id, _) => of(id),
    }
}

fn file_size(item: &DriveItem) -> u64 {
    match item.kind {
        ItemKind::File { size, .. } => size,
        _ => 0,
    }
}

fn destination_name(to: &Path, kind: &ItemKind) -> String {
    let local = to.file_name().unwrap_or_default().to_string_lossy();
    drive_name(&local, kind)
}

struct ShortcutHistory<'a> {
    account: &'a revolution_drive_domain::AccountId,
    journal: &'a dyn crate::ports::Journal,
    titles: Option<crate::ports::ShortcutTitles>,
}

impl ShortcutHistory<'_> {
    /// Compare both native document titles in Drive coordinates. A generated
    /// suffix, collision number, substituted slash or truncated stem is not
    /// evidence of an extension change.
    fn local_movement(
        &mut self,
        from: &Path,
        wanted: &Wanted,
        saved: Option<&SyncedItem>,
    ) -> Result<crate::ports::Change, AppError> {
        use crate::ports::Change;
        use revolution_drive_domain::local_name::{is_variant, local_name};
        let item = &wanted.item;
        let ItemKind::GoogleDoc { url } = &item.kind else {
            return Ok(Change::movement(from, &wanted.path));
        };
        let invalid = || AppError::Storage(PortError::isolation());
        let prior = saved.ok_or_else(invalid)?;
        let name = from
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(invalid)?;
        let source = drive_name(name, &item.kind);
        if prior.path.file_name() != from.file_name() {
            // A distinct local rename has its own literal outgoing title.
            return Ok(Change::provider_movement(&source, &item.name));
        }
        let digest = prior.remote_md5.as_ref().ok_or_else(invalid)?;
        let confirmed = |title: &str| {
            is_variant(name, &local_name(title, &item.kind))
                && shortcut_digest(title, url) == *digest
        };
        if confirmed(&item.name) {
            return Ok(Change::Move);
        }
        if confirmed(&source) {
            return Ok(Change::provider_movement(&source, &item.name));
        }
        if let Some((title, _)) = source.rsplit_once(" (")
            && confirmed(title)
        {
            return Ok(Change::provider_movement(title, &item.name));
        }
        // At most one history read per plan. A projected component alone
        // cannot recover a lossy name, even when the shortcut is missing.
        if self.titles.is_none() {
            self.titles = Some(
                self.journal
                    .shortcut_titles(self.account)
                    .map_err(AppError::Storage)?,
            );
        }
        let key = (wanted.drive.clone(), item.id.clone(), digest.clone());
        let original = self
            .titles
            .as_ref()
            .and_then(|titles| titles.get(&key))
            .and_then(Option::as_deref)
            .filter(|title| confirmed(title))
            .ok_or_else(invalid)?;
        Ok(Change::provider_movement(original, &item.name))
    }
}

/// The plan already contains final paths. Only provider parent edges
/// identify which items travelled with this particular folder.
fn provider_descendants(
    remote: &BTreeMap<DriveItemId, Wanted>,
    id: &DriveItemId,
) -> Vec<DriveItemId> {
    let mut descendants = Vec::new();
    let mut children: HashMap<_, Vec<_>> = HashMap::new();
    for row in remote.values() {
        if row.item.id == row.selection || row.item.id == *id {
            continue;
        }
        // Include every possible edge when withholding a move. The
        // live listing below must prove a single parent for dispatch.
        for parent in &row.item.parents {
            children
                .entry(parent.clone())
                .or_default()
                .push(row.item.id.clone());
        }
    }
    let mut seen = HashSet::new();
    let mut pending = vec![id.clone()];
    while let Some(folder) = pending.pop() {
        for child in children.remove(&folder).into_iter().flatten() {
            if !seen.insert(child.clone()) {
                continue;
            }
            if remote[&child].item.kind == ItemKind::Folder {
                pending.push(child.clone());
            }
            descendants.push(child);
        }
    }
    descendants
}

fn provider_version(item: &DriveItem) -> String {
    let content = match &item.kind {
        ItemKind::GoogleDoc { url } => shortcut_digest(&item.name, url),
        ItemKind::File { size, md5 } => format!("{size}/{md5:?}"),
        ItemKind::Folder => "folder".into(),
        _ => "other".into(),
    };
    format!(
        "{:?}/{:?}/{:?}/{}",
        item.parents, item.name, item.modified, content
    )
}

fn describe(
    op: &Op,
    saved: Option<&SyncedItem>,
    wanted: Option<&Wanted>,
    plan: &super::plan::Plan,
    dir: &Path,
    fs: &impl LocalFileSystem,
    moves: &[(&Path, &Path)],
) -> crate::mass_changes::PlannedChange {
    let (action, incoming) = match op {
        Op::Trash(_) => ("trash", false),
        Op::UploadNew { .. } => ("create", false),
        Op::UploadUpdate { .. } => ("update", false),
        Op::MoveRemote { .. } => ("move", false),
        Op::MoveLocal { .. } => ("move-local", true),
        Op::RemoveLocal { .. } => ("remove-local", true),
        Op::MakeLocalDir(_) => ("mkdir-local", true),
        Op::MakeRemoteDir { .. } => ("mkdir", false),
        Op::Download(_) | Op::DownloadMissing(_) | Op::DownloadOrAdopt(_) => ("download", true),
        _ => ("held", false),
    };
    // A swap's first local leg can target a private temporary name.
    // The logical operation ends at the provider's final projection.
    let path = match op {
        Op::MoveLocal { .. } => wanted.map(|w| w.path.clone()),
        _ => op_path(op, &plan.remote),
    }
    .unwrap_or_default();
    let physical = |mut projected: PathBuf| {
        for &(old, new) in moves.iter().rev() {
            projected = replace_prefix(&projected, new, old);
        }
        projected
    };
    let from = match op {
        Op::MoveLocal { from, .. } => physical(from.clone()),
        Op::UploadNew { .. } | Op::UploadUpdate { .. } => physical(path.clone()),
        // Only a projected path can be reversed. A saved mapping is
        // historical and may now belong to the opposite side of a swap.
        Op::Download(id) | Op::DownloadOrAdopt(id) | Op::RemoveLocal { id, .. } => plan
            .move_sources
            .get(id)
            .filter(|s| s.scanned.is_some())
            .map(|s| s.path.clone())
            .unwrap_or_else(|| saved.map_or_else(|| physical(path.clone()), |s| s.path.clone())),
        _ => saved.map_or_else(|| path.clone(), |s| s.path.clone()),
    };
    let prior = saved.map_or_else(|| "unmapped".into(), SyncedItem::revision);
    let remote = wanted.map_or_else(|| "absent".into(), |w| provider_version(&w.item));
    let mut complete = true;
    let mut local_source = None;
    let local = match op {
        Op::UploadNew { source, .. } | Op::UploadUpdate { source, .. } => {
            // A missing physical source is evidence of uncertainty. Execution
            // still has to revalidate the file after any preceding moves.
            let physical = dir.join(&from);
            let digest = fs.cleanup_digest(&physical).ok();
            complete = digest.as_ref().is_some_and(|s| !s.is_empty());
            local_source = digest.clone().map(|bytes| (*source, bytes));
            format!("{source:?}/{digest:?}/{prior}")
        }
        _ => prior,
    };
    let publishing = matches!(
        op,
        Op::UploadNew { .. } | Op::MoveRemote { .. } | Op::MakeRemoteDir { .. }
    );
    let parent = if publishing {
        path.parent().and_then(|dir| {
            plan.ops
                .iter()
                .find_map(|op| match op {
                    Op::MoveRemote { id, to }
                        if to == dir
                            && plan
                                .remote
                                .get(id)
                                .is_some_and(|w| w.item.kind == ItemKind::Folder) =>
                    {
                        Some(id.to_string())
                    }
                    _ => None,
                })
                .or_else(|| {
                    plan.remote
                        .values()
                        .find(|w| w.item.kind == ItemKind::Folder && w.path == dir)
                        .map(|w| w.item.id.to_string())
                })
        })
    } else {
        wanted.and_then(|w| match w.item.parents.as_slice() {
            [only] => Some(only.to_string()),
            _ => None,
        })
    };
    let local_parent = if publishing && parent.is_none() {
        plan.ops.iter().find_map(|op| match op {
            Op::MakeRemoteDir {
                path: dir, source, ..
            } if path.parent() == Some(dir.as_path()) && source.is_dir && source.inode != 0 => {
                Some((source.device, source.inode))
            }
            _ => None,
        })
    } else {
        None
    };
    let name = if publishing {
        path.file_name()
            .and_then(|s| s.to_str())
            .map(|s| wanted.map_or_else(|| s.to_owned(), |w| drive_name(s, &w.item.kind)))
    } else {
        wanted.map(|w| w.item.name.clone())
    };
    let (source, target) = if incoming {
        (remote, local)
    } else {
        (local, remote)
    };
    crate::mass_changes::PlannedChange {
        origin: None,
        members: None,
        local_parent,
        local_source,
        manifest: None,
        complete: complete && (!publishing || parent.is_some() || local_parent.is_some()),
        action: action.into(),
        incoming,
        item: op_item(op).map(ToString::to_string),
        parent,
        from: from.to_string_lossy().into_owned(),
        to: path.to_string_lossy().into_owned(),
        source,
        target,
        name,
    }
}

/// Observe the complete available Mirror batch before the independent deletion prompt.
pub(super) async fn observe(
    fs: &impl LocalFileSystem,
    dir: &Path,
    plan: &super::plan::Plan,
    state: &HashMap<DriveItemId, SyncedItem>,
    account: &revolution_drive_domain::AccountId,
    journal: &dyn crate::ports::Journal,
) -> Result<Vec<(crate::ports::MassFile, crate::ports::Change)>, AppError> {
    use crate::ports::{Change, MassFile};
    let mut history = ShortcutHistory {
        account,
        journal,
        titles: None,
    };
    let invalid = || AppError::Storage(PortError::isolation());
    let drive = |id: &DriveItemId| {
        plan.remote
            .get(id)
            .or_else(|| state.get(id).and_then(|s| plan.remote.get(&s.selection)))
            .map(|w| w.drive.as_str())
            .ok_or_else(invalid)
    };
    let mut changes = Vec::new();
    let mut local_moves: Vec<(&Path, &Path)> = Vec::new();
    let mut moved = HashSet::new();
    let mut shortcuts = HashMap::new();
    for op in &plan.ops {
        let saved = op_item(op).and_then(|id| state.get(id));
        if matches!(op, Op::UploadUpdate { .. })
            && let Some(w) = op_item(op).and_then(|id| plan.remote.get(id))
            && let ItemKind::File {
                md5: Some(digest),
                size,
            } = &w.item.kind
            && let Some(relative) = op_path(op, &plan.remote)
        {
            // The plan uses post-move paths. Compare bytes on the scanned
            // source, including nested folder moves and temporary swap steps.
            let mut scanned = relative;
            for &(from, to) in local_moves.iter().rev() {
                if scanned.starts_with(to) {
                    scanned = replace_prefix(&scanned, to, from);
                }
            }
            let path = dir.join(scanned);
            if let Some(meta) = fs.metadata(&path).map_err(AppError::Storage)?
                && !meta.is_dir
                && meta.size == *size
                && fs.md5_hex(&path).await.map_err(AppError::Storage)? == *digest
                && fs.metadata(&path).map_err(AppError::Storage)? == Some(meta)
            {
                continue;
            }
        }
        let wanted = op_item(op).and_then(|id| plan.remote.get(id));
        let planned = std::sync::Arc::new(describe(op, saved, wanted, plan, dir, fs, &local_moves));
        let mut emit = |(mut file, kind): (MassFile, Change)| {
            if file.namespace == "item" {
                let key = DriveItemId::new(file.identity.clone());
                let prior = state.get(&key);
                let current = plan.remote.get(&key);
                file.member = prior.map(|s| (s.path.to_string_lossy().into_owned(), s.revision()));
                file.provider = current.map(|w| {
                    (
                        w.path.to_string_lossy().into_owned(),
                        provider_version(&w.item),
                    )
                });
                file.folder = current
                    .and_then(|w| match w.item.parents.as_slice() {
                        [parent] => Some(parent.to_string()),
                        _ => None,
                    })
                    .or_else(|| {
                        prior
                            .and_then(|s| s.path.parent())
                            .and_then(|dir| {
                                state
                                    .values()
                                    .find(|s| s.kind == SyncedKind::Folder && s.path == dir)
                            })
                            .map(|s| s.id.to_string())
                    });
            } else {
                file.folder = planned.parent.clone();
            }
            file.plan = Some(planned.clone());
            changes.push((file, kind));
        };
        let kind = match op {
            Op::UploadNew {
                selection,
                source,
                path,
            } => {
                let key = MassFile::local(drive(selection)?, source.device, source.inode)
                    .map_err(AppError::Storage)?;
                // A local file can travel in a folder before its create.
                if local_moves.iter().any(|(_, to)| path.starts_with(to)) {
                    emit((key.clone(), Change::Move));
                }
                emit((key, Change::Addition));
                continue;
            }
            Op::UploadUpdate { .. } => Change::Replacement,
            // The new provider identity is an addition even when an
            // identical copy needs no transfer. An existing pair being
            // verified contributes no replacement.
            Op::DownloadOrAdopt(_) if saved.is_some() => continue,
            Op::DownloadOrAdopt(_) | Op::Download(_) if saved.is_none() => {
                if state.is_empty() {
                    continue;
                }
                Change::Addition
            }
            Op::Download(id) | Op::DownloadMissing(id) => {
                let prior = saved.ok_or_else(invalid)?;
                let wanted = plan.remote.get(id).ok_or_else(invalid)?;
                let missing = matches!(op, Op::DownloadMissing(_));
                let rebuilt = shortcuts.contains_key(id);
                // Both the removal and the final regenerated shortcut are
                // evidence for a single movement, never two renamed files.
                if let Some(kind) = shortcuts.get(id) {
                    emit((
                        MassFile::item(&wanted.drive, id).map_err(AppError::Storage)?,
                        *kind,
                    ));
                }
                // Recreating missing bytes or rebuilding a shortcut after a
                // move is not itself proof of a separate content change.
                let replacement =
                    (!missing && !rebuilt) || super::plan::remote_changed(prior, &wanted.item);

                // Different Drive titles can have the very same local name.
                // A download can therefore include a rename as well as a
                // replacement, even without a separate local move operation.
                // Rebuilt shortcuts already contributed their original title.
                let relocated = missing && prior.path != wanted.path;
                if relocated || (prior.kind == SyncedKind::GoogleDoc && !rebuilt) {
                    let movement = history.local_movement(&prior.path, wanted, saved)?;
                    if movement != Change::Move || relocated {
                        emit((
                            MassFile::item(&wanted.drive, id).map_err(AppError::Storage)?,
                            movement,
                        ));
                        if !replacement {
                            continue;
                        }
                    }
                }
                if replacement {
                    Change::Replacement
                } else if missing {
                    Change::Addition
                } else {
                    continue;
                }
            }
            // Folder cleanup only removes an empty directory. Its actual file
            // removals, moves and retained conflicts were planned individually.
            Op::RemoveLocal { .. } if saved.is_some_and(|s| s.kind == SyncedKind::Folder) => {
                continue;
            }
            Op::RemoveLocal { id, path }
                if saved.is_some_and(|s| s.kind == SyncedKind::GoogleDoc)
                    && plan.remote.contains_key(id) =>
            {
                // Mirror rebuilds an HTML shortcut when a native document moves.
                let wanted = &plan.remote[id];
                let movement = history.local_movement(path, wanted, saved)?;
                shortcuts.insert(id, movement);
                movement
            }
            Op::Trash(_) | Op::RemoveLocal { .. } => Change::Deletion,
            Op::MoveRemote { id, to } => {
                let item = &plan.remote.get(id).ok_or_else(invalid)?.item;
                Change::provider_movement(&item.name, &destination_name(to, &item.kind))
            }
            Op::MoveLocal { id, from, to } => {
                local_moves.push((from, to));
                // One observation from the actual source to the final name.
                if !moved.insert(id) {
                    continue;
                }
                let wanted = plan.remote.get(id).ok_or_else(invalid)?;
                let movement = history.local_movement(from, wanted, saved)?;
                // A rebuilt title is part of the move. Keep an independent
                // provider revision change even without a separate Download.
                if let Some(prior) = saved
                    && prior.kind == SyncedKind::GoogleDoc
                    && super::plan::remote_changed(prior, &wanted.item)
                {
                    emit((
                        MassFile::item(&wanted.drive, id).map_err(AppError::Storage)?,
                        Change::Replacement,
                    ));
                }
                movement
            }
            _ => continue,
        };
        let id = op_item(op).ok_or_else(invalid)?;
        let root = drive(id)?;
        if let Some(item) = saved
            && item.kind == SyncedKind::Folder
        {
            // Moving a folder changes its descendants' location, not their names.
            if matches!(op, Op::MoveRemote { .. }) {
                // The provider carries actual members, including files
                // without a saved mapping. The same key may also be new.
                for child in provider_descendants(&plan.remote, id) {
                    let w = &plan.remote[&child];
                    if w.item.kind != ItemKind::Folder {
                        emit((
                            MassFile::item(&w.drive, &child).map_err(AppError::Storage)?,
                            Change::Move,
                        ));
                    }
                }
                continue;
            }
            if let Op::MoveLocal { from, .. } = op {
                // For new files, determine presence at this step from
                // the scan and the preceding moves, not the final path.
                for (child, source) in &plan.move_sources {
                    if state.contains_key(child) || source.scanned.is_none_or(|m| m.is_dir) {
                        continue;
                    }
                    let mut path = source.path.clone();
                    for &(old, new) in &local_moves[..local_moves.len() - 1] {
                        path = replace_prefix(&path, old, new);
                    }
                    if path.starts_with(from) {
                        emit((
                            MassFile::item(drive(child)?, child).map_err(AppError::Storage)?,
                            Change::Move,
                        ));
                    }
                }
            }
            let effect = if kind == Change::Deletion {
                kind
            } else {
                Change::Move
            };
            for child in state
                .values()
                .filter(|s| s.kind != SyncedKind::Folder && s.path.starts_with(&item.path))
            {
                emit((
                    MassFile::item(root, &child.id).map_err(AppError::Storage)?,
                    effect,
                ));
            }
        } else {
            emit((MassFile::item(root, id).map_err(AppError::Storage)?, kind));
        }
    }
    // Each planner step emits adjacent rows, even when one member
    // contributes several categories. Commit to their versions once.
    for rows in changes.chunk_by_mut(|(x,_),(y,_)|matches!((&x.plan,&y.plan),(Some(a),Some(b)) if std::sync::Arc::ptr_eq(a,b))){
        let Some(plan)=rows[0].0.plan.as_deref() else{return Err(invalid())};
        let group=std::sync::Arc::new(plan.clone().with_members(rows));
        for (file,_) in rows{file.plan=Some(group.clone());}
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
        ItemKind::GoogleDoc { .. } => saved.kind == SyncedKind::GoogleDoc,
        _ => false,
    }
}
