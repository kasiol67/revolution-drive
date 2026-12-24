//! Two-way sync of an account's selected folders.
//!
//! Safety rules, in order of importance:
//! 1. Only a confirmed account and mapping can authorize remote Trash.
//!    A missing local path alone never authorizes removal.
//! 2. A conflicting local edit remains on disk while the remote version
//!    stays in Drive. Await a decision before publishing either version.
//! 3. The whole remote tree is listed and the local one scanned before
//!    anything changes, so a failing API call cannot look like deletions.
//! 4. If a synced folder vanished entirely (e.g. an unmounted disk), or many
//!    files were deleted at once, nothing is trashed without confirmation.
//! 5. Files are replaced only once their content is fully downloaded and its
//!    MD5 matches Drive's, and only an item's own copy is ever replaced: a
//!    local move never overwrites, and an item whose move failed is left
//!    alone until the next sync.

mod apply;
mod local;
mod plan;
mod remote;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use revolution_drive_domain::{Account, DriveItemId, ItemKind};

use crate::ports::{
    Authenticator, CredentialStore, DriveService, LocalFileSystem, SettingsRepository,
    SyncStateStore, SyncedItem,
};
use crate::{AppError, TokenProvider};

/// Above this threshold a separate mass-change confirmation may also be required.
pub const MASS_DELETION_MIN: usize = 20;

#[derive(Debug, Default)]
pub struct SyncReport {
    pub downloaded: usize,
    pub downloaded_bytes: u64,
    pub uploaded: usize,
    pub uploaded_bytes: u64,
    /// Local items moved or renamed to follow Drive.
    pub moved: usize,
    /// Drive items moved or renamed to follow local changes.
    pub moved_in_drive: usize,
    /// Local copies removed because their items were deleted in Drive.
    pub removed: usize,
    /// Drive items moved to the trash because they were
    /// deleted locally.
    pub trashed: usize,
    /// Local versions of files that also changed in Drive, kept under a new
    /// name (and uploaded).
    pub conflict_copies: Vec<PathBuf>,
    /// Items left alone.
    pub conflicts: Vec<Conflict>,
    /// Drive items that have no local counterpart.
    pub skipped: Vec<(PathBuf, SkipReason)>,
    /// Items that failed; the rest of the sync went on.
    pub failures: Vec<(PathBuf, AppError)>,
    /// Account-relative paths and version evidence for the private notice ledger.
    pub file_failures: Vec<(PathBuf, String)>,
}

impl SyncReport {
    fn conflict(&mut self, path: PathBuf, reason: ConflictReason) {
        self.conflicts.push(Conflict { path, reason });
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub path: PathBuf,
    pub reason: ConflictReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictReason {
    /// A file where Drive has a folder, or the other way around.
    TypeClash,
    /// Changed locally, but the user may not edit it in Drive.
    ReadOnly,
    /// Deleted locally, but the user may not delete it in Drive; restored.
    CannotDelete,
    DeletionUnconfirmed,
    RemoteDeletion,
    LocalVersion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    Shortcut,
    NotDownloadable,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncProgress {
    pub files_done: usize,
    pub files_total: usize,
    pub bytes_done: u64,
    pub bytes_total: u64,
}

/// What to do with files deleted on this computer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Deletions {
    /// Require item evidence and stop with [`AppError::MassDeletion`]
    /// when a large deletion needs an additional decision.
    #[default]
    Ask,
    /// The batch size was confirmed. Each item still needs its own evidence.
    Trash,
    /// Download them again.
    Restore,
}

#[derive(Debug, Clone)]
pub struct SyncOptions {
    /// Retained for caller compatibility. Mirror waits for a decision before copying.
    pub conflict_label: String,
    pub deletions: Deletions,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            conflict_label: "conflicted copy".into(),
            deletions: Deletions::Ask,
        }
    }
}

struct ReturnedTree {
    exact: bool,
    conflicts: Vec<crate::ports::ConflictHold>,
}

pub struct SyncAccount<'a, A, C, D, F, S, T> {
    tokens: &'a TokenProvider<A, C>,
    drive: &'a D,
    fs: &'a F,
    settings: &'a S,
    state: &'a T,
}

impl<'a, A, C, D, F, S, T> SyncAccount<'a, A, C, D, F, S, T>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
    F: LocalFileSystem,
    S: SettingsRepository,
    T: SyncStateStore,
{
    pub fn new(
        tokens: &'a TokenProvider<A, C>,
        drive: &'a D,
        fs: &'a F,
        settings: &'a S,
        state: &'a T,
    ) -> Self {
        Self {
            tokens,
            drive,
            fs,
            settings,
            state,
        }
    }

    // A rename out and back can leave every planning attribute unchanged.
    // Reconcile prompts separately, without granting permission to delete.
    async fn returned_tree(
        &self,
        root: &SyncedItem,
        token: &crate::ports::AccessToken,
        dir: &std::path::Path,
        remote: &BTreeMap<DriveItemId, remote::Wanted>,
        local: &BTreeMap<PathBuf, crate::ports::LocalMetadata>,
        state: &HashMap<DriveItemId, SyncedItem>,
    ) -> Result<ReturnedTree, AppError> {
        let members: Vec<_> = state
            .values()
            .filter(|s| s.path.starts_with(&root.path))
            .collect();
        let mut exact = members.len()
            == local
                .keys()
                .filter(|path| path.starts_with(&root.path))
                .count()
            && members.len()
                == remote
                    .values()
                    .filter(|entry| entry.path.starts_with(&root.path))
                    .count();
        let mut conflicts = Vec::new();
        for saved in members {
            let Some(meta) = local.get(&saved.path) else {
                exact = false;
                continue;
            };
            let found = remote.get(&saved.id);
            if let Some(entry) = found {
                if self
                    .drive
                    .item(token, &saved.id)
                    .await
                    .map_err(AppError::Drive)?
                    != entry.item
                {
                    return Err(AppError::Drive(crate::ports::PortError::isolation()));
                }
                exact &=
                    apply::baseline(&entry.item, &entry.selection, &entry.path, meta) == *saved;
            } else {
                exact = false;
            }
            let path = dir.join(&saved.path);
            let digest = if meta.is_dir {
                None
            } else {
                Some(self.fs.md5_hex(&path).await.map_err(AppError::Storage)?)
            };
            if self.fs.metadata(&path).map_err(AppError::Storage)?.as_ref() != Some(meta) {
                return Err(AppError::Storage(crate::ports::PortError::isolation()));
            }
            // Inspect every present descendant even if membership already differs.
            // A missing sibling must not hide an edit with the old size and mtime.
            let matches = meta.inode != 0
                && meta.is_dir == (saved.kind == crate::ports::SyncedKind::Folder)
                && (meta.is_dir
                    || (digest.as_ref().is_some_and(|actual| !actual.is_empty())
                        && saved.remote_md5 == digest
                        && saved.local_size == meta.size));
            if !matches {
                exact = false;
                conflicts.push(crate::ports::ConflictHold {
                    item: Some(saved.id.clone()),
                    path: saved.path.clone(),
                    inode: meta.inode,
                    digest,
                    reason: "local-version".into(),
                });
            } else if found.is_some_and(
                |entry| matches!(&entry.item.kind,ItemKind::File{size,..} if *size!=meta.size),
            ) {
                exact = false;
            }
        }
        Ok(ReturnedTree { exact, conflicts })
    }

    pub async fn execute(
        &self,
        account: &Account,
        options: &SyncOptions,
        on_progress: &(dyn Fn(&SyncProgress) + Sync),
    ) -> Result<SyncReport, AppError> {
        self.execute_confirmed(account, options, &[], on_progress)
            .await
    }

    /// Only a reviewed snapshot of the original account and mapping can authorize Trash.
    /// A scan, CLI force switch or mass-change acknowledgement alone never suffices.
    pub async fn execute_confirmed(
        &self,
        account: &Account,
        options: &SyncOptions,
        confirmed: &[(revolution_drive_domain::AccountId, SyncedItem)],
        on_progress: &(dyn Fn(&SyncProgress) + Sync),
    ) -> Result<SyncReport, AppError> {
        let _lock = self
            .state
            .try_lock(&account.id)
            .map_err(AppError::Storage)?
            .ok_or_else(|| AppError::SyncInProgress(account.email.clone()))?;
        let settings = self.settings.load().map_err(AppError::Storage)?;
        let dir = settings.account_dir(account);
        if settings.mode(&account.id) != revolution_drive_domain::SyncMode::Mirror {
            return Err(AppError::SyncInProgress(account.email.clone()));
        }
        self.fs.ensure_unmounted(&dir).map_err(AppError::Storage)?;
        let mut report = SyncReport::default();

        let mut state: HashMap<DriveItemId, SyncedItem> = self
            .state
            .items(&account.id)
            .map_err(AppError::Storage)?
            .into_iter()
            .map(|item| (item.id.clone(), item))
            .collect();
        let token = self.tokens.access_token(account).await?;
        let (remote, roots) = remote::list(
            self.drive,
            &token,
            account,
            &settings,
            &state,
            &mut report,
            None,
        )
        .await?;
        let local = local::scan(self.fs, &dir, &roots)?;

        // A selected folder that was synced before and is now gone entirely is
        // far more likely an unmounted disk than a wish to delete everything.
        for root in &roots {
            let synced_before = state.values().any(|s| s.selection == root.selection);
            if synced_before && !local.get(&root.path).is_some_and(|meta| meta.is_dir) {
                return Err(AppError::LocalFolderMissing(dir.join(&root.path)));
            }
        }

        let mut protected = Vec::new();
        let mut held_moves = HashMap::new();
        if let Some(journal) = self.state.journal() {
            use crate::ports::Mapping;
            for hold in journal.unresolved(&account.id).map_err(AppError::Storage)? {
                let reason = match hold.reason.as_str() {
                    "remote-deletion" => ConflictReason::RemoteDeletion,
                    "type-clash" => ConflictReason::TypeClash,
                    "read-only" => ConflictReason::ReadOnly,
                    _ => ConflictReason::LocalVersion,
                };
                let mut affected = vec![hold.path.clone()];
                if let Some(id) = &hold.item {
                    if let Some(saved) = state.get(id) {
                        affected.push(saved.path.clone())
                    }
                    if let Some(current) = remote.get(id) {
                        affected.push(current.path.clone())
                    }
                }
                if hold.inode != 0 {
                    affected.extend(
                        local
                            .iter()
                            .filter(|(_, meta)| meta.inode == hold.inode)
                            .map(|(path, _)| path.clone()),
                    );
                }
                // Only a unique, unchanged, already quarantined local version
                // can explain a missing path without implicating other edits.
                if let Some(id) = &hold.item
                    && let Some(saved) = state.get(id)
                    && hold.inode != 0
                    && saved.local_inode == hold.inode
                    && saved.path == hold.path
                    && !local.contains_key(&hold.path)
                    && let Some(hash) = &hold.digest
                {
                    let mut matches = local
                        .iter()
                        .filter(|(_, meta)| !meta.is_dir && meta.inode == hold.inode);
                    if let Some((path, meta)) = matches.next()
                        && matches.next().is_none()
                        && !state.values().any(|row| {
                            row.path == *path || (row.id != *id && row.local_inode == hold.inode)
                        })
                        && !remote.values().any(|entry| entry.path == *path)
                        && self
                            .fs
                            .cleanup_digest(&dir.join(path))
                            .as_ref()
                            .is_ok_and(|value| value == hash)
                        && self
                            .fs
                            .metadata(&dir.join(path))
                            .is_ok_and(|after| after.as_ref() == Some(meta))
                    {
                        held_moves.insert(id.clone(), path.clone());
                    }
                }
                affected.sort();
                affected.dedup();
                for path in affected {
                    let absolute = dir.join(&path);
                    if !report
                        .conflicts
                        .iter()
                        .any(|entry| entry.path == absolute && entry.reason == reason)
                    {
                        report.conflict(absolute, reason);
                    }
                    protected.push(crate::ports::ConflictHold {
                        path,
                        ..hold.clone()
                    });
                }
            }
            for mut operation in journal.pending(&account.id).map_err(AppError::Storage)? {
                if operation.intent.is_upload()
                    && operation.intent.stage.is_none()
                    && operation.phase == "sending"
                {
                    journal.abandoned(&operation).map_err(AppError::Storage)?;
                    operation.phase = "uncertain".into();
                }
                let target = &operation.intent;
                if protected
                    .iter()
                    .any(|hold| hold.protects(target.item.as_ref(), &target.path))
                {
                    continue;
                }
                let upload = target.is_upload();
                let protect = || crate::ports::ConflictHold {
                    item: target.item.clone(),
                    path: target.path.clone(),
                    reason: "unknown-outcome".into(),
                    inode: 0,
                    digest: target.digest.clone(),
                };
                if target.action == "create" {
                    let source = target.local_source();
                    let at_origin = source.is_some_and(|inode| {
                        local.get(&target.path).is_some_and(|m| m.inode == inode)
                    });
                    let located = source
                        .is_some_and(|inode| local.values().any(|m| !m.is_dir && m.inode == inode));
                    for (path, meta) in &local {
                        if meta.is_dir || path == &target.path {
                            continue;
                        }
                        // A moved source remains part of the same intent. If no
                        // identity survives, hold all otherwise unassigned files.
                        if Some(meta.inode) == source
                            || (!located && !state.values().any(|s| s.path == *path))
                        {
                            protected.push(crate::ports::ConflictHold {
                                path: path.clone(),
                                ..protect()
                            });
                        }
                    }
                    if !at_origin {
                        protected.push(protect());
                    }
                }
                if upload {
                    if target.stage.is_some() {
                        continue;
                    }
                    if !journal.due(&operation).map_err(AppError::Storage)?
                        || operation.phase == "sending"
                    {
                        protected.push(protect());
                        if operation.phase == "uncertain" {
                            report.conflict(dir.join(&target.path), ConflictReason::LocalVersion);
                        }
                        continue;
                    }
                    if operation.phase == "uncertain" {
                        journal
                            .verify_upload(&operation)
                            .map_err(AppError::Storage)?;
                        // A create without a stable receipt cannot be inferred from
                        // a listing, even when it contains exactly one matching name.
                        if target.action == "create"
                            && let Some(parent) = &target.parent
                            && let Err(e) = self.drive.fresh_children(&token, parent).await
                        {
                            journal
                                .upload_failed(&operation, e.upload_failure())
                                .map_err(AppError::Storage)?;
                            protected.push(protect());
                            report.conflict(dir.join(&target.path), ConflictReason::LocalVersion);
                            continue;
                        }
                    }
                }
                if !matches!(operation.phase.as_str(), "uncertain" | "sending" | "held") {
                    continue;
                }
                let confirmation = async {
                    if operation.phase == "uncertain"
                        && matches!(
                            target.action.as_str(),
                            "update" | "move" | "download" | "move-local"
                        )
                        && let Some(id) = &target.item
                        && let Some(saved) = state.get(id)
                        && let Some(found) = remote.get(id)
                        && let Some(meta) = local.get(&target.path)
                        && !meta.is_dir
                        && meta.inode != 0
                        && target.drive == found.drive
                        && target.path == found.path
                        && found.item.id == *id
                        && target.provider_name.as_ref() == Some(&found.item.name)
                        && target.parent.as_ref().is_some_and(|parent| {
                            found.item.parents.as_slice() == std::slice::from_ref(parent)
                        })
                        && found.selection == saved.selection
                        && saved.revision() == target.revision
                        && let ItemKind::File {
                            md5: Some(digest),
                            size,
                        } = &found.item.kind
                        && meta.size == *size
                        && target.digest.as_ref().or(saved.remote_md5.as_ref()) == Some(digest)
                        && (!matches!(target.action.as_str(), "move" | "move-local")
                            || (saved.local_inode == meta.inode && saved.local_size == meta.size))
                        && self
                            .fs
                            .md5_hex(&dir.join(&target.path))
                            .await
                            .map_err(AppError::Storage)?
                            == *digest
                        && self.drive.item(&token, id).await.map_err(AppError::Drive)? == found.item
                        && self
                            .fs
                            .metadata(&dir.join(&target.path))
                            .map_err(AppError::Storage)?
                            .as_ref()
                            == Some(meta)
                    {
                        let matched =
                            apply::baseline(&found.item, &found.selection, &found.path, meta);
                        journal
                            .confirm(&operation, id, &[Mapping::Save(matched.clone())])
                            .map_err(AppError::Storage)?;
                        return Ok::<_, AppError>(Some((id.clone(), matched)));
                    }
                    Ok(None)
                }
                .await;
                match confirmation {
                    Ok(Some((id, matched))) => {
                        state.insert(id, matched);
                        continue;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        if upload {
                            if let AppError::Drive(error) = &e {
                                journal
                                    .upload_failed(&operation, error.upload_failure())
                                    .map_err(AppError::Storage)?;
                                protected.push(protect());
                                report
                                    .conflict(dir.join(&target.path), ConflictReason::LocalVersion);
                                continue;
                            }
                            journal.uncertain(&operation).map_err(AppError::Storage)?
                        }
                        return Err(e);
                    }
                }
                if upload {
                    journal.uncertain(&operation).map_err(AppError::Storage)?;
                    report.conflict(dir.join(&target.path), ConflictReason::LocalVersion);
                    protected.push(protect());
                    continue;
                }
                // Never repeat an ambiguous mutation. A matching Trash listing is positive
                // evidence. Absence from a listing is not evidence of deletion.
                if operation.phase == "uncertain"
                    && target.action == "trash"
                    && let Some(id) = &target.item
                    && let Some(saved) = state.get(id)
                    && saved.path == target.path
                    && !remote.contains_key(id)
                    && !local.contains_key(&target.path)
                    && settings.is_selected(&account.id, &saved.selection)
                    && apply::revision(saved) == target.revision
                    && let (manifest, affected) = saved.trash_manifest(state.values())
                    && target.digest.as_ref() == Some(&manifest)
                    && affected.iter().all(|child| {
                        !remote.contains_key(child)
                            && state.get(child).is_some_and(apply::saved_trash_evidence)
                    })
                    && !remote.values().any(|w| w.path.starts_with(&target.path))
                    && !local.keys().any(|path| path.starts_with(&target.path))
                    && let [entry] = self
                        .drive
                        .trashed_items(&token)
                        .await
                        .map_err(AppError::Drive)?
                        .into_iter()
                        .filter(|entry| entry.item.id == *id)
                        .collect::<Vec<_>>()
                        .as_slice()
                    && apply::trash_revision(saved, &entry.item)
                    && target.provider_name.as_ref() == Some(&entry.item.name)
                    && target.parent.as_ref().is_some_and(|parent| {
                        entry.item.parents.as_slice() == std::slice::from_ref(parent)
                    })
                {
                    let changes: Vec<_> = affected.iter().cloned().map(Mapping::Remove).collect();
                    journal
                        .confirm(&operation, id, &changes)
                        .map_err(AppError::Storage)?;
                    for child in affected {
                        state.remove(&child);
                    }
                    continue;
                }
                report.conflict(dir.join(&target.path), ConflictReason::LocalVersion);
                journal
                    .conflict(
                        &account.id,
                        target.item.as_ref(),
                        &target.path,
                        "unknown-outcome",
                        &target.revision,
                    )
                    .map_err(AppError::Storage)?;
                return Ok(report);
            }
            for id in journal
                .deletion_prompts(&account.id)
                .map_err(AppError::Storage)?
            {
                let Some(saved) = state.get(&id) else {
                    continue;
                };
                // An unanswered deletion is not evidence that Drive removed a file.
                // Keep all affected identities, including missing descendants, until
                // the provider can positively identify the complete tree again.
                let unavailable = state.values().any(|entry| {
                    entry.path.starts_with(&saved.path) && !remote.contains_key(&entry.id)
                });
                if !unavailable && !local.contains_key(&saved.path) {
                    continue;
                }
                let returned = self
                    .returned_tree(saved, &token, &dir, &remote, &local, &state)
                    .await?;
                for hold in returned.conflicts {
                    let Some(entry) = hold.item.as_ref().and_then(|i| state.get(i)) else {
                        return Err(AppError::Storage(crate::ports::PortError::isolation()));
                    };
                    if protected
                        .iter()
                        .any(|existing| existing.protects(hold.item.as_ref(), &hold.path))
                    {
                        continue;
                    }
                    let revision = format!(
                        "inode={}:digest={}:{}",
                        hold.inode,
                        hold.digest.as_deref().unwrap_or_default(),
                        entry.revision()
                    );
                    journal
                        .conflict(
                            &account.id,
                            hold.item.as_ref(),
                            &hold.path,
                            &hold.reason,
                            &revision,
                        )
                        .map_err(AppError::Storage)?;
                    report.conflict(dir.join(&hold.path), ConflictReason::LocalVersion);
                    protected.push(hold);
                }
                if unavailable {
                    report.conflict(dir.join(&saved.path), ConflictReason::DeletionUnconfirmed);
                    for entry in state
                        .values()
                        .filter(|entry| entry.path.starts_with(&saved.path))
                    {
                        let mut paths = vec![entry.path.clone()];
                        if let Some(found) = remote.get(&entry.id) {
                            paths.push(found.path.clone())
                        }
                        if entry.local_inode != 0 {
                            paths.extend(
                                local
                                    .iter()
                                    .filter(|(_, meta)| meta.inode == entry.local_inode)
                                    .map(|(path, _)| path.clone()),
                            );
                        }
                        for path in paths {
                            protected.push(crate::ports::ConflictHold {
                                item: Some(entry.id.clone()),
                                path,
                                reason: "deletion-unconfirmed".into(),
                                inode: entry.local_inode,
                                digest: entry.remote_md5.clone(),
                            });
                        }
                    }
                    continue;
                }
                if returned.exact
                    && !protected
                        .iter()
                        .any(|hold| hold.protects(Some(&id), &saved.path))
                {
                    journal
                        .returned(&account.id, saved, &saved.trash_manifest(state.values()).0)
                        .map_err(AppError::Storage)?;
                }
            }
        }
        let missing = match options.deletions {
            Deletions::Restore => plan::MissingFiles::Restore,
            Deletions::Ask | Deletions::Trash => plan::MissingFiles::Trash,
        };
        let is_selected = |selection: &DriveItemId| settings.is_selected(&account.id, selection);
        let mut reviewed = HashMap::new();
        if let Some(journal) = self.state.journal() {
            for decision in journal.reviewed(&account.id).map_err(AppError::Storage)? {
                let id = &decision.id;
                let here = local.get(&decision.path);
                let hash = if here.is_some_and(|m| !m.is_dir) {
                    Some(
                        self.fs
                            .md5_hex(&dir.join(&decision.path))
                            .await
                            .map_err(AppError::Storage)?,
                    )
                } else {
                    None
                };
                let mut version = None;
                if decision.evidence.starts_with("provider/")
                    && let Some(w) = remote.get(id)
                {
                    let drives = self.drive.drives(&token).await.map_err(AppError::Drive)?;
                    let root = drives
                        .iter()
                        .find(|r| r.root.as_str() == w.drive)
                        .ok_or_else(|| AppError::Storage(crate::ports::PortError::isolation()))?;
                    let (fresh, current) = self
                        .drive
                        .recovery_item(&token, id, root)
                        .await
                        .map_err(AppError::Drive)?;
                    if fresh == w.item {
                        version = current
                    }
                }
                if let Some(w) = remote.get(id)
                    && w.path == decision.path
                    && state
                        .get(id)
                        .is_some_and(|s| s.path == w.path && s.selection == w.selection)
                    && binding(&versioned_proof(
                        version,
                        proof(state.get(id), w, here, hash.as_deref()),
                    )) == decision.evidence
                    && !protected
                        .iter()
                        .any(|h| h.protects(Some(id), &decision.path))
                {
                    reviewed.insert(id.clone(), decision);
                } else {
                    report.conflict(dir.join(&decision.path), ConflictReason::LocalVersion);
                    protected.push(crate::ports::ConflictHold {
                        item: Some(id.clone()),
                        path: decision.path,
                        reason: "stale-review".into(),
                        inode: here.map_or(0, |m| m.inode),
                        digest: hash,
                    });
                }
            }
        }
        let mut plan = plan::plan(
            remote,
            &roots,
            local,
            &state,
            &is_selected,
            missing,
            &held_moves,
        );
        for entry in reviewed.values() {
            plan.ops.retain(|op| {
                apply::op_item(op) != Some(&entry.id)
                    && apply::op_path(op, &plan.remote).as_ref() != Some(&entry.path)
            });
            plan.ops.push(if entry.effect == "local" {
                plan::Op::UploadUpdate {
                    id: entry.id.clone(),
                    path: entry.path.clone(),
                }
            } else {
                plan::Op::Download(entry.id.clone())
            });
        }
        if let Some(journal) = self.state.journal() {
            journal
                .observe(
                    &account.id,
                    &apply::observe(self.fs, &dir, &plan, &state).await?,
                )
                .map_err(AppError::Storage)?;
        }
        if options.deletions == Deletions::Ask
            && plan.deletions > MASS_DELETION_MIN
            && plan.deletions * 2 > plan.tracked_files
        {
            return Err(AppError::MassDeletion {
                count: plan.deletions,
            });
        }

        let folders: BTreeMap<PathBuf, DriveItemId> = plan
            .remote
            .values()
            .filter(|w| w.item.kind == ItemKind::Folder)
            .map(|w| (w.path.clone(), w.item.id.clone()))
            .collect();
        let mut executor = apply::Executor {
            reviewed,
            active: None,
            protected,
            effects: Vec::new(),
            confirmed,
            tokens: self.tokens,
            drive: self.drive,
            fs: self.fs,
            store: self.state,
            account,
            dir,
            remote: plan.remote,
            state,
            folders,
            report,
            progress: SyncProgress::default(),
            held: HashSet::new(),
        };
        executor.run(plan.ops, on_progress).await?;
        // Never advance a cursor past a prompt still awaiting an explicit decision.
        if let Some(journal) = self.state.journal() {
            for id in journal
                .deletion_prompts(&account.id)
                .map_err(AppError::Storage)?
            {
                if let Some(saved) = executor.state.get(&id) {
                    let path = executor.dir.join(&saved.path);
                    if !executor
                        .report
                        .conflicts
                        .iter()
                        .any(|entry| entry.path.starts_with(&path) || path.starts_with(&entry.path))
                    {
                        executor
                            .report
                            .conflict(path, ConflictReason::DeletionUnconfirmed)
                    }
                }
            }
        }
        Ok(executor.report)
    }
}

/// Read-only recovery inventory. Never call the planner, mutate a mapping,
/// advance a cursor or download content while the profile is quarantined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Survey {
    pub differences: Vec<Discrepancy>,
    pub verified: Vec<SyncedItem>,
    pub unresolved: usize,
    pub metadata: Vec<(String, revolution_drive_domain::DriveItem)>,
    pub versions: std::collections::BTreeMap<DriveItemId, u64>,
    pub roots: Vec<revolution_drive_domain::Drive>,
    /// IDs whose parent chain was validated by the Stream survey or Mirror traversal.
    pub connected: HashSet<DriveItemId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discrepancy {
    pub path: PathBuf,
    pub local: Option<crate::ports::LocalMetadata>,
    pub remote: Option<revolution_drive_domain::DriveItem>,
    pub evidence: String,
    pub eligible: bool,
    pub copy: Option<PathBuf>,
}

impl Discrepancy {
    /// Commit the full observation without duplicating long paths and metadata
    /// in every conflict image. Keep the provider version for a fresh GET.
    pub fn binding(&self) -> String {
        binding(&self.evidence)
    }
}
fn binding(evidence: &str) -> String {
    use sha2::{Digest, Sha256};
    let compact = format!("sha256/{:x}", Sha256::digest(evidence.as_bytes()));
    versioned_proof(review_version(evidence), compact)
}
fn review_version(evidence: &str) -> Option<u64> {
    evidence
        .strip_prefix("provider/")?
        .split_once('/')?
        .0
        .parse()
        .ok()
}

fn versioned_proof(version: Option<u64>, proof: String) -> String {
    match version {
        Some(v) => format!("provider/{v}/{proof}"),
        None => proof,
    }
}

fn proof(
    saved: Option<&SyncedItem>,
    wanted: &remote::Wanted,
    local: Option<&crate::ports::LocalMetadata>,
    digest: Option<&str>,
) -> String {
    format!(
        "{:?}",
        (
            saved,
            &wanted.drive,
            &wanted.item,
            &wanted.path,
            &wanted.selection,
            local,
            digest
        )
    )
}

fn sibling(path: &std::path::Path, digest: &str) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!(
        "{name}.{}",
        digest.chars().take(12).collect::<String>()
    ))
}

impl Survey {
    /// Match the exact observation made by the Mirror survey. Recompute its
    /// proof with the queued local digest, never infer bytes from a copy name.
    pub fn edited_update(
        &self,
        saved: &SyncedItem,
        intent: &crate::ports::Intent,
    ) -> Option<&Discrepancy> {
        let digest = intent.digest.as_deref()?;
        let mut rows = self.differences.iter().filter(|d| {
            d.path == saved.path || d.remote.as_ref().is_some_and(|r| r.id == saved.id)
        });
        let row = rows.next()?;
        let local = row.local.as_ref()?;
        let item = row.remote.as_ref()?;
        let ItemKind::File {
            size,
            md5: Some(hash),
        } = &item.kind
        else {
            return None;
        };
        if rows.next().is_some()
            || !row.eligible
            || self.unresolved != 0
            || intent.action != "update"
            || saved.kind != crate::ports::SyncedKind::File
            || saved.local_inode == 0
            || local.is_dir
            || local.inode != saved.local_inode
            || saved.path.as_os_str() != intent.path.as_os_str()
            || row.path != saved.path
            || saved.id != item.id
            || intent.item.as_ref() != Some(&item.id)
            || saved.revision() != intent.revision
            || saved.remote_modified != item.modified
            || *size != saved.local_size
            || hash.is_empty()
            || saved.remote_md5.as_ref() != Some(hash)
            || digest.is_empty()
            || digest == hash
            || !item.capabilities.edit
            || item.name.is_empty()
            || intent.provider_name.as_ref() != Some(&item.name)
            || !matches!(item.parents.as_slice(), [parent] if !parent.as_str().is_empty() && Some(parent) == intent.parent.as_ref())
            || !self.connected.contains(&item.id)
            || !self
                .metadata
                .iter()
                .any(|(drive, observed)| *drive == intent.drive && observed == item)
        {
            return None;
        }
        let wanted = remote::Wanted {
            drive: intent.drive.clone(),
            item: item.clone(),
            path: saved.path.clone(),
            selection: saved.selection.clone(),
        };
        let observed = proof(Some(saved), &wanted, Some(local), Some(digest));
        (versioned_proof(self.versions.get(&item.id).copied(), observed) == row.evidence)
            .then_some(row)
    }

    fn validate_stream(&self) -> Result<HashSet<DriveItemId>, AppError> {
        let invalid = || AppError::Drive(crate::ports::PortError::isolation());
        let roots: HashSet<_> = self.roots.iter().map(|root| &root.root).collect();
        let mut items = HashMap::new();
        for (drive, item) in &self.metadata {
            if item.id.as_str().is_empty()
                || item.id.as_str().contains(['\n', '\r'])
                || item.parents.len() > 1
                || item.parents.iter().any(|id| {
                    id.as_str().is_empty() || id.as_str().contains(['\n', '\r']) || *id == item.id
                })
                || (roots.contains(&item.id)
                    && (item.id.as_str() != drive
                        || item.kind != ItemKind::Folder
                        || !item.parents.is_empty()))
                || items.insert(&item.id, (drive, item)).is_some()
            {
                return Err(invalid());
            }
        }
        let mut resolved: HashMap<&DriveItemId, bool> = HashMap::new();
        for (drive, item) in &self.metadata {
            let mut chain = HashSet::new();
            let mut id = &item.id;
            let connected = loop {
                if roots.contains(id) {
                    if id.as_str() != drive {
                        return Err(invalid());
                    }
                    break true;
                }
                let Some(&(owner, current)) = items.get(id) else {
                    break false;
                };
                if owner != drive
                    || (id != &item.id && current.kind != ItemKind::Folder)
                    || !chain.insert(id)
                {
                    return Err(invalid());
                }
                if let Some(known) = resolved.get(id) {
                    break *known;
                }
                let Some(parent) = current.parents.first() else {
                    break false;
                };
                id = parent;
            };
            for entry in chain {
                resolved.insert(entry, connected);
            }
        }
        Ok(resolved
            .into_iter()
            .filter(|(_, connected)| *connected)
            .map(|(id, _)| id.clone())
            .collect())
    }
}

pub async fn survey(
    drive: &impl DriveService,
    fs: &impl LocalFileSystem,
    token: &crate::ports::AccessToken,
    account: &Account,
    settings: &revolution_drive_domain::Settings,
    previous: Vec<SyncedItem>,
) -> Result<Survey, AppError> {
    let info = drive.account_info(token).await.map_err(AppError::Drive)?;
    if info.account.id != account.id {
        return Err(AppError::Storage(crate::ports::PortError::isolation()));
    }
    let mut result = Survey {
        differences: vec![],
        verified: vec![],
        connected: HashSet::new(),
        unresolved: 0,
        metadata: vec![],
        versions: Default::default(),
        roots: drive.drives(token).await.map_err(AppError::Drive)?,
    };
    result.roots.sort_by(|a, b| a.root.cmp(&b.root));
    if result.roots.is_empty()
        || result
            .roots
            .iter()
            .any(|r| r.root.as_str().is_empty() || r.root.as_str().contains(['\n', '\r']))
        || result
            .roots
            .windows(2)
            .any(|pair| pair[0].root == pair[1].root)
        || result
            .roots
            .iter()
            .filter(|r| r.kind == revolution_drive_domain::DriveKind::MyDrive)
            .count()
            != 1
    {
        return Err(AppError::Storage(crate::ports::PortError::isolation()));
    }
    if settings.mode(&account.id) == revolution_drive_domain::SyncMode::Stream {
        for root in &result.roots {
            for item in drive.items_in(token, root).await.map_err(AppError::Drive)? {
                result.metadata.push((root.root.to_string(), item));
            }
        }
        token.check().await.map_err(AppError::Auth)?;
        result.connected = result.validate_stream()?;
        for pin in settings.offline_items(&account.id) {
            if result.roots.iter().any(|r| &r.root == pin) {
                continue;
            }
            let root = result
                .metadata
                .iter()
                .find(|(_, item)| &item.id == pin)
                .and_then(|(owner, _)| result.roots.iter().find(|r| r.root.as_str() == owner))
                .ok_or_else(|| AppError::Storage(crate::ports::PortError::isolation()))?;
            let (current, version) = drive
                .recovery_item(token, pin, root)
                .await
                .map_err(AppError::Drive)?;
            if let Some(v) = version {
                result.versions.insert(pin.clone(), v);
            }
            if !result.connected.contains(pin)
                || !result.metadata.iter().any(|(_, item)| item == &current)
            {
                return Err(AppError::Storage(crate::ports::PortError::isolation()));
            }
        }
        result
            .metadata
            .sort_by(|a, b| (&a.0, &a.1.id).cmp(&(&b.0, &b.1.id)));
        return Ok(result);
    }
    let dir = settings.account_dir(account);
    fs.ensure_unmounted(&dir).map_err(AppError::Storage)?;
    if !previous.is_empty()
        && !fs
            .metadata(&dir)
            .map_err(AppError::Storage)?
            .is_some_and(|m| m.is_dir)
    {
        return Err(AppError::LocalFolderMissing(dir));
    }
    let saved = previous.into_iter().map(|s| (s.id.clone(), s)).collect();
    let mut report = SyncReport::default();
    let (remote, roots) = remote::list(
        drive,
        token,
        account,
        settings,
        &saved,
        &mut report,
        Some(&result.roots),
    )
    .await?;
    let mut local = local::scan(fs, &dir, &roots)?;
    for root in &roots {
        if saved.values().any(|s| s.selection == root.selection)
            && !local.get(&root.path).is_some_and(|m| m.is_dir)
        {
            return Err(AppError::LocalFolderMissing(dir.join(&root.path)));
        }
    }
    for (path, reason) in report.skipped {
        result.differences.push(Discrepancy {
            path,
            evidence: format!("{reason:?}"),
            local: None,
            remote: None,
            eligible: false,
            copy: None,
        });
    }
    let names: HashSet<_> = remote
        .values()
        .map(|w| w.path.clone())
        .chain(local.keys().cloned())
        .collect();
    for row in remote.into_values() {
        let item = &row.item;
        let root = result
            .roots
            .iter()
            .find(|r| r.root.as_str() == row.drive)
            .ok_or_else(|| AppError::Storage(crate::ports::PortError::isolation()))?;
        let (current, version) = drive
            .recovery_item(token, &item.id, root)
            .await
            .map_err(AppError::Drive)?;
        if let Some(v) = version {
            result.versions.insert(item.id.clone(), v);
        }
        if current != *item {
            return Err(AppError::Drive(crate::ports::PortError::isolation()));
        }
        result.connected.insert(item.id.clone());
        result.metadata.push((row.drive.clone(), item.clone()));
        let prior = saved.get(&item.id);
        let meta = local.remove(&row.path);
        let absolute = dir.join(&row.path);
        let digest = if meta.is_some_and(|m| !m.is_dir) {
            Some(fs.md5_hex(&absolute).await.map_err(AppError::Storage)?)
        } else {
            None
        };
        if fs.metadata(&absolute).map_err(AppError::Storage)? != meta {
            return Err(AppError::Storage(crate::ports::PortError::isolation()));
        }
        if let Some(m) = meta
            && m.inode != 0
            && m.is_dir == (item.kind == ItemKind::Folder)
        {
            let checked = apply::baseline(item, &row.selection, &row.path, &m);
            if m.is_dir
                || (checked.remote_md5.is_some()
                    && checked.remote_md5 == digest
                    && !matches!(&item.kind,ItemKind::File{size,..} if *size!=m.size))
            {
                result.verified.push(checked);
                continue;
            }
        }
        let eligible = prior.is_some_and(|p| {
            p.path == row.path
                && p.selection == row.selection
                && p.kind == crate::ports::SyncedKind::File
                && p.local_inode != 0
                && meta.is_none_or(|m| !m.is_dir && m.inode == p.local_inode)
        }) && item.parents.len() == 1
            && matches!(&item.kind,ItemKind::File{md5:Some(hash),..} if !hash.is_empty() && Some(hash)!=digest.as_ref());
        let copy = digest
            .as_ref()
            .map(|d| sibling(&row.path, d))
            .filter(|p| !names.contains(p));
        result.differences.push(Discrepancy {
            evidence: versioned_proof(
                version,
                proof(prior, &row, meta.as_ref(), digest.as_deref()),
            ),
            eligible,
            path: row.path,
            local: meta,
            remote: Some(row.item),
            copy,
        });
    }
    for (path, meta) in local {
        let full = dir.join(&path);
        let evidence = if meta.is_dir {
            String::new()
        } else {
            fs.md5_hex(&full).await.map_err(AppError::Storage)?
        };
        if fs.metadata(&full).map_err(AppError::Storage)? != Some(meta) {
            return Err(AppError::Storage(crate::ports::PortError::isolation()));
        }
        result.differences.push(Discrepancy {
            path,
            local: Some(meta),
            remote: None,
            evidence,
            eligible: false,
            copy: None,
        });
    }
    token.check().await.map_err(AppError::Auth)?;
    Ok(result)
}
