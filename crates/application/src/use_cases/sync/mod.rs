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
                if saved.id != root.id {
                    exact &= matches!(entry.item.parents.as_slice(), [parent]
                        if state.get(parent).is_some_and(|p| p.kind == crate::ports::SyncedKind::Folder
                            && p.path.starts_with(&root.path)
                            && saved.path.parent() == Some(p.path.as_path())
                            && p.selection == saved.selection)
                        && remote.get(parent).is_some_and(|p| p.drive == entry.drive));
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

    pub fn execute<'op>(
        &'op self,
        account: &'op Account,
        options: &'op SyncOptions,
        on_progress: &'op (dyn Fn(&SyncProgress) + Sync),
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<SyncReport, AppError>> + Send + 'op>> {
        self.execute_confirmed(account, options, &[], on_progress)
    }

    /// Only a reviewed snapshot of the original account and mapping can authorize Trash.
    /// A scan, CLI force switch or mass-change acknowledgement alone never suffices.
    pub fn execute_confirmed<'op>(
        &'op self,
        account: &'op Account,
        options: &'op SyncOptions,
        confirmed: &'op [(revolution_drive_domain::AccountId, SyncedItem)],
        on_progress: &'op (dyn Fn(&SyncProgress) + Sync),
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<SyncReport, AppError>> + Send + 'op>> {
        // Check Send once, with the actual lifetime of this execution. Spawning
        // a worker must not require every borrowed path, mapping and local
        // revision held by the executor to have an independent static lifetime.
        Box::pin(self.execute_plan(account, options, confirmed, on_progress))
    }

    async fn execute_plan(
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
        let (mut remote, roots, observed) = remote::list(
            self.drive,
            &token,
            account,
            &settings,
            &state,
            &mut report,
            None,
        )
        .await?;
        let mut local = local::scan(self.fs, &dir, &roots)?;

        // A selected folder that was synced before and is now gone entirely is
        // far more likely an unmounted disk than a wish to delete everything.
        for root in &roots {
            let synced_before = state.values().any(|s| s.selection == root.selection);
            if synced_before && !local.get(&root.path).is_some_and(|meta| meta.is_dir) {
                return Err(AppError::LocalFolderMissing(dir.join(&root.path)));
            }
        }

        // Preserve the complete inventory until both rename endpoints and
        // every mapping have been classified. Suppression is not absence.
        let policy = &settings.temporary;
        let mut hidden: HashSet<PathBuf> = local
            .iter()
            .filter(|(p, m)| !policy.path(p, m.is_dir))
            .map(|(p, _)| p.clone())
            .collect();
        let hidden_inodes: HashSet<_> = hidden
            .iter()
            .filter_map(|p| local.get(p).map(|m| m.inode))
            .collect();
        let mut inactive = HashSet::new();
        let excluded_folders: Vec<_> = remote
            .values()
            .filter(|w| w.item.kind == ItemKind::Folder && !w.permitted(policy))
            .map(|w| w.path.clone())
            .collect();
        for row in remote.values() {
            if !row.permitted(policy) || excluded_folders.iter().any(|p| row.path.starts_with(p)) {
                inactive.insert(row.item.id.clone());
                hidden.insert(row.path.clone());
            }
        }
        let suspended: HashSet<_> = self
            .state
            .filtered(&account.id)
            .map_err(AppError::Storage)?
            .into_iter()
            .collect();
        // Preserve the entire old subtree when the directory inode moved
        // behind a filter. Descendants cannot be inspected there. Require
        // the mapped directory to return before releasing the branch.
        let mut excluded_folders = excluded_folders;
        for folder in state
            .values()
            .filter(|s| s.kind == crate::ports::SyncedKind::Folder)
        {
            let visible = local
                .get(&folder.path)
                .is_some_and(|m| m.is_dir && m.inode == folder.local_inode && m.inode != 0)
                && remote.get(&folder.id).is_some_and(|row| {
                    row.path == folder.path
                        && row.selection == folder.selection
                        && row.item.kind == ItemKind::Folder
                        && row.permitted(policy)
                });
            if inactive.contains(&folder.id)
                || (folder.local_inode != 0 && hidden_inodes.contains(&folder.local_inode))
                || (suspended.contains(&folder.id) && !visible)
            {
                excluded_folders.push(folder.path.clone());
                if let Some(row) = remote.get(&folder.id) {
                    excluded_folders.push(row.path.clone());
                }
            }
        }
        for row in remote.values() {
            if excluded_folders.iter().any(|p| row.path.starts_with(p)) {
                inactive.insert(row.item.id.clone());
                hidden.insert(row.path.clone());
            }
        }
        hidden.extend(
            local
                .keys()
                .filter(|path| excluded_folders.iter().any(|p| path.starts_with(p)))
                .cloned(),
        );
        let mut changed = HashSet::new();
        // When an already published working file replaces another mapped
        // document, preserve the working copy on Drive. Only the document
        // is the destination of this save. Pending sources remain held.
        let finished: HashSet<_> =
            state
                .values()
                .filter(|item| {
                    item.kind == crate::ports::SyncedKind::File
                        && item.local_inode != 0
                        && item
                            .path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| policy.matches_pattern(n))
                        && !local.contains_key(&item.path)
                        && state.values().any(|other| {
                            other.id != item.id
                                && other.selection == item.selection
                                && other.kind == crate::ports::SyncedKind::File
                                && other.path.file_name().and_then(|n| n.to_str()).is_some_and(
                                    |n| policy.permits(n, false) && !policy.matches_pattern(n),
                                )
                                && local
                                    .get(&other.path)
                                    .is_some_and(|m| !m.is_dir && m.inode == item.local_inode)
                        })
                })
                .map(|i| i.id.clone())
                .collect();
        for item in state.values() {
            let folder = item.kind == crate::ports::SyncedKind::Folder;
            let filtered = inactive.contains(&item.id)
                || finished.contains(&item.id)
                || excluded_folders.iter().any(|p| item.path.starts_with(p))
                || !policy.path(&item.path, folder)
                || (item.local_inode != 0 && hidden_inodes.contains(&item.local_inode));
            let mut hold = filtered;
            if filtered && !suspended.contains(&item.id) {
                self.state
                    .filter_boundary(&account.id, item, true)
                    .map_err(AppError::Storage)?;
            } else if !filtered && suspended.contains(&item.id) {
                // A disappeared side is not a deletion observed under this policy.
                if folder {
                    // Both observations and the inode were checked above.
                    self.state
                        .filter_boundary(&account.id, item, false)
                        .map_err(AppError::Storage)?;
                } else if let (Some(w), Some(m)) = (remote.get(&item.id), local.get(&item.path))
                    && w.path == item.path
                    && w.selection == item.selection
                    && !m.is_dir
                    && same_content_kind(item.kind, &w.item.kind)
                    && item.remote_md5.is_some()
                {
                    let digest = self
                        .fs
                        .md5_hex(&dir.join(&item.path))
                        .await
                        .map_err(AppError::Storage)?;
                    if self
                        .fs
                        .metadata(&dir.join(&item.path))
                        .map_err(AppError::Storage)?
                        != Some(*m)
                    {
                        return Err(AppError::Storage(crate::ports::PortError::isolation()));
                    }
                    if Some(&digest) != item.remote_md5.as_ref() {
                        // This digest may be the only indication of an edit.
                        // A crash before publication must force another hash.
                        changed.insert(item.id.clone());
                    } else if apply::baseline(&w.item, &w.selection, &w.path, m)
                        .remote_md5
                        .as_ref()
                        == Some(&digest)
                        && !matches!(&w.item.kind,ItemKind::File{size,..} if *size!=m.size)
                    {
                        self.state
                            .filter_boundary(&account.id, item, false)
                            .map_err(AppError::Storage)?;
                    }
                } else {
                    hold = true;
                    report.conflict(dir.join(&item.path), ConflictReason::LocalVersion);
                }
            }
            if hold {
                inactive.insert(item.id.clone());
                hidden.insert(item.path.clone());
                if let Some(w) = remote.get(&item.id) {
                    hidden.insert(w.path.clone());
                }
                // A former temporary file may now be a finished document.
                // Keep its hidden mapping, but evaluate the destination on
                // its own merits. Pending operations are handled below.
                if item.local_inode != 0
                    && policy.path(&item.path, folder)
                    && !finished.contains(&item.id)
                {
                    hidden.extend(
                        local
                            .iter()
                            .filter(|(_, m)| m.inode == item.local_inode)
                            .map(|(p, _)| p.clone()),
                    );
                }
            }
        }
        // A visible ID can move into a retained path, and another into
        // its old path. Close over both endpoints before suppressing any
        // listing. Otherwise a live ID can look like a remote deletion.
        if !hidden.is_empty() {
            use std::path::Path;
            let mut connected: HashMap<&Path, Vec<&Path>> = HashMap::new();
            for path in state
                .values()
                .map(|s| &s.path)
                .chain(remote.values().map(|w| &w.path))
                .chain(local.keys())
            {
                if let Some(parent) = path.parent() {
                    connected.entry(parent).or_default().push(path);
                }
            }
            let mut inodes: HashMap<u64, Vec<&Path>> = HashMap::new();
            for (p, m) in &local {
                inodes.entry(m.inode).or_default().push(p);
            }
            for item in state.values() {
                let prior = item.path.as_path();
                if let Some(row) = remote.get(&item.id)
                    && item.path != row.path
                {
                    connected.entry(prior).or_default().push(&row.path);
                    connected.entry(&row.path).or_default().push(prior);
                }
                // A former working source may have become the final file.
                // Keep that case eligible as in the direct checks above.
                if item.local_inode != 0
                    && !finished.contains(&item.id)
                    && policy.path(prior, item.kind == crate::ports::SyncedKind::Folder)
                    && let Some(paths) = inodes.get(&item.local_inode)
                {
                    for &path in paths {
                        if prior != path {
                            connected.entry(prior).or_default().push(path);
                            connected.entry(path).or_default().push(prior);
                        }
                    }
                }
            }
            let mut pending: Vec<_> = hidden.iter().cloned().collect();
            while let Some(path) = pending.pop() {
                if let Some(next) = connected.remove(path.as_path()) {
                    for p in next {
                        if hidden.insert(p.to_owned()) {
                            pending.push(p.to_owned());
                        }
                    }
                }
            }
            for item in state.values() {
                if hidden.contains(&item.path) && inactive.insert(item.id.clone()) {
                    self.state
                        .filter_boundary(&account.id, item, true)
                        .map_err(AppError::Storage)?;
                }
            }
            inactive.extend(
                remote
                    .values()
                    .filter(|w| hidden.contains(&w.path))
                    .map(|w| w.item.id.clone()),
            );
        }
        // Repeat the recovery checks on the full listings. A hidden alias or
        // a new sibling with the same provider name invalidates the approval.
        let decisions = self
            .state
            .journal()
            .map(|j| j.reviewed(&account.id))
            .transpose()
            .map_err(AppError::Storage)?
            .unwrap_or_default();
        let pairs = if decisions.is_empty() {
            HashMap::new()
        } else {
            verified_pairs(account, &settings, &state, &remote, &local)
        };
        local.retain(|p, _| !hidden.contains(p));
        remote.retain(|id, w| !inactive.contains(id) && !hidden.contains(&w.path));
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
                let suppressed = operation
                    .intent
                    .item
                    .as_ref()
                    .is_some_and(|id| inactive.contains(id))
                    || hidden.contains(&operation.intent.path)
                    || excluded_folders
                        .iter()
                        .any(|p| operation.intent.path.starts_with(p))
                    || (operation.intent.is_upload()
                        && (!policy.path(&operation.intent.path, false)
                            || operation.intent.provider_name.as_ref().is_some_and(|name| {
                                !policy
                                    .permits_provider(name, &ItemKind::File { size: 0, md5: None })
                            })));
                if suppressed {
                    let intent = &operation.intent;
                    // Hiding a pending source must not free a new destination
                    // for a competing write or consume any retry evidence.
                    if intent.stage.is_none() && intent.is_upload() {
                        let source = intent
                            .local_source()
                            .or_else(|| intent.source.map(|m| m.inode))
                            .or_else(|| {
                                intent
                                    .item
                                    .as_ref()
                                    .and_then(|id| state.get(id))
                                    .map(|s| s.local_inode)
                            });
                        let located = source.is_some_and(|inode| {
                            hidden_inodes.contains(&inode)
                                || local.values().any(|m| !m.is_dir && m.inode == inode)
                        });
                        for (path, meta) in &local {
                            if !meta.is_dir
                                && (source == Some(meta.inode)
                                    || (!located && !state.values().any(|s| s.path == *path)))
                            {
                                protected.push(crate::ports::ConflictHold {
                                    item: intent.item.clone(),
                                    path: path.clone(),
                                    reason: "unknown-outcome".into(),
                                    inode: meta.inode,
                                    digest: intent.digest.clone(),
                                });
                                report.conflict(dir.join(path), ConflictReason::LocalVersion);
                            }
                        }
                    }
                    continue;
                }
                if operation.budgeted()
                    && operation.intent.action != "stream-mkdir"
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
                let upload = operation.budgeted();
                let protect = || crate::ports::ConflictHold {
                    item: target.item.clone().or_else(|| operation.planned.clone()),
                    path: target.path.clone(),
                    reason: "unknown-outcome".into(),
                    inode: 0,
                    digest: target.digest.clone(),
                };
                if target.action == "mkdir" {
                    for (path, meta) in &local {
                        if meta.is_dir
                            && path != &target.path
                            && target.revision
                                == format!("directory/1/{}/{}", meta.device, meta.inode)
                        {
                            protected.push(crate::ports::ConflictHold {
                                path: path.clone(),
                                ..protect()
                            });
                        }
                    }
                }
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
                // The intent survives the worker even before ID binding.
                // A listing cannot transfer
                // it to a namesake, even after a definitive rejection. Hold
                // both projected paths (including descendants) and identities.
                // Uncertain requests still need the targeted checks below.
                if matches!(target.action.as_str(), "create" | "mkdir")
                    && matches!(operation.phase.as_str(), "queued" | "retry")
                {
                    let mut collision = false;
                    for found in remote.values().filter(|w| {
                        operation.planned.as_ref() == Some(&w.item.id)
                            || w.path == target.path
                            || (target.parent.is_some()
                                && target.parent.as_slice() == w.item.parents
                                && target.provider_name.as_ref() == Some(&w.item.name))
                    }) {
                        collision = true;
                        protected.push(crate::ports::ConflictHold {
                            item: Some(found.item.id.clone()),
                            path: found.path.clone(),
                            ..protect()
                        });
                    }
                    if collision {
                        protected.push(protect());
                        report.conflict(dir.join(&target.path), ConflictReason::LocalVersion);
                        continue;
                    }
                }
                if target.action == "update"
                    && target.stage.is_none()
                    && operation.phase == "queued"
                    && !target
                        .item
                        .as_ref()
                        .and_then(|id| state.get(id))
                        .zip(local.get(&target.path))
                        .is_some_and(|(saved, m)| {
                            target.matches_source(saved, m) && target.revision == saved.revision()
                        })
                {
                    report.conflict(dir.join(&target.path), ConflictReason::LocalVersion);
                    protected.push(protect());
                    continue;
                }
                if upload {
                    if target.stage.is_some() || target.action == "stream-mkdir" {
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
                        if operation.planned.is_none()
                            && target.action == "create"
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
                // A folder rename can have completed on either side before
                // acknowledgement. Prove the whole projected tree again. Never
                // repeat a provider move or infer success from one directory.
                if operation.phase == "uncertain"
                    && matches!(target.action.as_str(), "move" | "move-local")
                    && let (Some(id), Some(parent)) = (&target.item, &target.parent)
                    && let (Some(saved), Some(found), Some(meta)) =
                        (state.get(id), remote.get(id), local.get(&target.path))
                    && saved.kind == crate::ports::SyncedKind::Folder
                    && found.item.kind == ItemKind::Folder
                    && saved.remote_modified == found.item.modified
                    && found.item.id == *id
                    && meta.is_dir
                    && meta.inode != 0
                    && meta.inode == saved.local_inode
                    && target.drive == found.drive
                    && target.path == found.path
                    && saved.path != target.path
                    && !local.contains_key(&saved.path)
                    && saved.revision() == target.revision
                    && target.provider_name.as_ref() == Some(&found.item.name)
                    && found.item.parents.as_slice() == std::slice::from_ref(parent)
                    && settings.is_selected(&account.id, &saved.selection)
                    && settings.is_selected(&account.id, &found.selection)
                    && remote
                        .get(&saved.selection)
                        .is_some_and(|root| root.drive == found.drive)
                    && remote
                        .get(parent)
                        .is_some_and(|p| p.selection == found.selection && p.drive == found.drive)
                    && apply::verified_parent(
                        &target.path,
                        parent,
                        meta.device,
                        &state,
                        &remote,
                        |p| local.get(p).copied(),
                    )
                    && !state.values().any(|s| {
                        s.path.starts_with(&target.path)
                            || (s.path.starts_with(&saved.path)
                                && (s.selection != saved.selection
                                    || s.local_inode == 0
                                    || inactive.contains(&s.id)
                                    || protected.iter().any(|h| h.protects(Some(&s.id), &s.path))))
                    })
                {
                    let mut moved = HashMap::new();
                    for prior in state.values().filter(|s| s.path.starts_with(&saved.path)) {
                        let mut row = prior.clone();
                        row.path = plan::replace_prefix(&row.path, &saved.path, &target.path);
                        row.selection = found.selection.clone();
                        moved.insert(row.id.clone(), row);
                    }
                    if self
                        .returned_tree(&moved[id], &token, &dir, &remote, &local, &moved)
                        .await?
                        .exact
                        && apply::verified_parent(
                            &target.path,
                            parent,
                            meta.device,
                            &state,
                            &remote,
                            |p| self.fs.metadata(&dir.join(p)).ok().flatten(),
                        )
                        && moved.values().all(|row| {
                            self.fs
                                .metadata(&dir.join(&row.path))
                                .is_ok_and(|m| m.as_ref() == local.get(&row.path))
                        })
                    {
                        let mappings = moved
                            .values()
                            .cloned()
                            .map(Mapping::Save)
                            .collect::<Vec<_>>();
                        journal
                            .confirm(&operation, id, &mappings)
                            .map_err(AppError::Storage)?;
                        state.extend(moved);
                        continue;
                    }
                }
                let confirmation = async {
                    let path = dir.join(&target.path);
                    let mut content = None;
                    // The last provider request can outlive a replacement or
                    // in-place edit. Bind confirmation to the bytes proved
                    // earlier, even when size and mtime have been restored.
                    let unchanged =
                        async |meta, expected: Option<&String>| -> Result<bool, AppError> {
                            if self.fs.metadata(&path).map_err(AppError::Storage)? != Some(meta) {
                                return Ok(false);
                            }
                            if let Some(expected) = expected {
                                return Ok(self
                                    .fs
                                    .sha256_hex(&path, meta)
                                    .await
                                    .map_err(AppError::Storage)?
                                    == *expected);
                            }
                            Ok(true)
                        };
                    if operation.phase == "uncertain"
                        && let Some(id) = &operation.planned
                        && let Some(parent) = &target.parent
                    {
                        let root =
                            crate::ports::creation_route(self.drive, &token, parent, &target.route)
                                .await
                                .map_err(AppError::Drive)?;
                        if root.root.as_str() != target.drive {
                            return Err(AppError::Storage(crate::ports::PortError::isolation()));
                        }
                        let direct = if target.action == "create"
                            && let Some(meta) = local.get(&target.path).filter(|m| !m.is_dir)
                        {
                            let sha = self
                                .fs
                                .sha256_hex(&dir.join(&target.path), *meta)
                                .await
                                .map_err(AppError::Storage)?;
                            self.drive
                                .recovery_binary(&token, id, &root, content.insert(sha))
                                .await
                        } else {
                            self.drive.recovery_item(&token, id, &root).await
                        }
                        .map_err(AppError::Drive)?
                        .0;
                        if let Some(found) = remote.get(id)
                            && let Some(meta) = local.get(&target.path)
                            && !state.contains_key(id)
                            && found.drive == target.drive
                            && found.path == target.path
                            && found.item.id == *id
                            && found.item.capabilities.edit
                            && target.provider_name.as_ref() == Some(&found.item.name)
                            && target.parent.is_some()
                            && target.parent.as_slice() == found.item.parents
                            && settings.is_selected(&account.id, &found.selection)
                            && meta.inode != 0
                            && direct == found.item
                            && target.route.last() == Some(&found.selection)
                            && match (&found.item.kind, target.action.as_str()) {
                                (ItemKind::Folder, "mkdir") => {
                                    meta.is_dir
                                        && target.revision
                                            == format!("directory/1/{}/{}", meta.device, meta.inode)
                                }
                                (
                                    ItemKind::File {
                                        size,
                                        md5: Some(digest),
                                    },
                                    "create",
                                ) => {
                                    !meta.is_dir
                                        && *size == meta.size
                                        && target.revision
                                            == format!(
                                                "source:{}:{}:{:?}",
                                                meta.inode, meta.size, meta.modified
                                            )
                                        && target.digest.as_ref() == Some(digest)
                                        && self
                                            .fs
                                            .md5_hex(&dir.join(&target.path))
                                            .await
                                            .map_err(AppError::Storage)?
                                            == *digest
                                }
                                _ => false,
                            }
                            && self
                                .fs
                                .metadata(&dir.join(&target.path))
                                .map_err(AppError::Storage)?
                                .as_ref()
                                == Some(meta)
                        {
                            if crate::ports::receipt_route(
                                self.drive,
                                &token,
                                parent,
                                &target.route,
                            )
                            .await
                            .map_err(AppError::Drive)?
                                != root
                                || !unchanged(*meta, content.as_ref()).await?
                            {
                                return Ok(None);
                            }
                            let matched =
                                apply::baseline(&found.item, &found.selection, &found.path, meta);
                            journal
                                .confirm_observed(
                                    &operation,
                                    id,
                                    &[Mapping::Save(matched.clone())],
                                    Some(meta),
                                )
                                .map_err(AppError::Storage)?;
                            return Ok(Some((id.clone(), matched)));
                        }
                    }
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
                        && (found.selection == saved.selection
                            || (matches!(target.action.as_str(), "move" | "move-local")
                                && settings.is_selected(&account.id, &saved.selection)
                                && settings.is_selected(&account.id, &found.selection)
                                && remote
                                    .get(&saved.selection)
                                    .is_some_and(|root| root.drive == found.drive)
                                && target.parent.as_ref().is_some_and(|p| {
                                    remote.get(p).is_some_and(|w| {
                                        w.selection == found.selection && w.drive == found.drive
                                    }) && apply::verified_parent(
                                        &target.path,
                                        p,
                                        meta.device,
                                        &state,
                                        &remote,
                                        |p| self.fs.metadata(&dir.join(p)).ok().flatten(),
                                    )
                                })))
                        && saved.revision() == target.revision
                        && (target.action != "update" || target.matches_source(saved, meta))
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
                        && (target.action != "update"
                            || match operation.patch.as_ref() {
                                Some(proof)
                                    if proof.attempt <= operation.attempts
                                        && proof.root.as_str() == target.drive
                                        && proof.route.last() == Some(&found.selection)
                                        && found.item.capabilities.edit =>
                                {
                                    self.drive
                                        .verified_patch(
                                            &token,
                                            proof,
                                            &found.item,
                                            content.insert(
                                                self.fs
                                                    .sha256_hex(&path, *meta)
                                                    .await
                                                    .map_err(AppError::Storage)?,
                                            ),
                                        )
                                        .await
                                        .map_err(AppError::Drive)?
                                }
                                _ => false,
                            })
                        && self
                            .fs
                            .metadata(&dir.join(&target.path))
                            .map_err(AppError::Storage)?
                            .as_ref()
                            == Some(meta)
                    {
                        if target.action == "update" {
                            let (Some(proof), Some(parent)) = (&operation.patch, &target.parent)
                            else {
                                return Ok(None);
                            };
                            if crate::ports::creation_route(
                                self.drive,
                                &token,
                                parent,
                                &proof.route,
                            )
                            .await
                            .map_err(AppError::Drive)?
                            .root
                                != proof.root
                                || !unchanged(*meta, content.as_ref()).await?
                            {
                                return Ok(None);
                            }
                        }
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
        for decision in decisions {
            let id = &decision.id;
            if inactive.contains(id) || hidden.contains(&decision.path) {
                continue;
            }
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
            let copy_allowed = if decision.effect == "both" {
                hash.as_ref().is_some_and(|digest| {
                    let copy = sibling(&decision.path, digest);
                    // The reviewed copy may already have been published on
                    // disk before an interruption. Only its journal receipt
                    // can authorize reuse. Do not plan an independent upload.
                    protected.push(crate::ports::ConflictHold {
                        item: None,
                        path: copy.clone(),
                        reason: "review-copy".into(),
                        inode: 0,
                        digest: Some(digest.clone()),
                    });
                    policy.path(&copy, false)
                        && !hidden.contains(&copy)
                        && !remote.values().any(|w| w.path == copy)
                        && !state.values().any(|s| s.path == copy)
                })
            } else {
                true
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
                && copy_allowed
                && here.is_some_and(|meta| pairs.get(id) == Some(meta))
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
        let visible = state
            .iter()
            .filter(|(id, s)| !inactive.contains(*id) && !hidden.contains(&s.path))
            .map(|(id, s)| (id.clone(), s.clone()))
            .collect();
        // The planner projects folder moves before scheduling their children.
        // Compare original locations before a swap creates temporary paths.
        let scanned_dirs: BTreeMap<_, _> = local
            .iter()
            .filter(|(_, m)| m.is_dir && m.inode != 0)
            .map(|(p, m)| (p.clone(), *m))
            .collect();
        let directory_inodes: HashSet<_> = scanned_dirs.values().map(|m| m.inode).collect();
        let mut disputed = std::collections::BTreeSet::new();
        let mut inherited = HashMap::new();
        let mut displaced = HashSet::new();
        let mut deferred = HashSet::new();
        for row in state.values() {
            if row.kind == crate::ports::SyncedKind::Folder
                && !inactive.contains(&row.id)
                && let Some(w) = remote.get(&row.id)
                && w.path != row.path
                && match local.get(&row.path) {
                    Some(m) => !m.is_dir || row.local_inode == 0 || m.inode != row.local_inode,
                    None => directory_inodes.contains(&row.local_inode),
                }
            {
                // A rename of an ancestor changes the absolute Drive
                // path without changing this child's name or parent.
                // Exempt it only for a proven separate outgoing move.
                if !local.contains_key(&row.path)
                    && w.selection == row.selection
                    && w.path.file_name() == row.path.file_name()
                    && let [parent] = w.item.parents.as_slice()
                    && state.get(parent).is_some_and(|s| {
                        s.kind == crate::ports::SyncedKind::Folder
                            && Some(s.path.as_path()) == row.path.parent()
                    })
                {
                    let locations: Vec<_> = local
                        .iter()
                        .filter(|(_, m)| m.is_dir && m.inode == row.local_inode)
                        .map(|(p, _)| p.clone())
                        .collect();
                    if let [dest] = locations.as_slice() {
                        inherited.insert(row.id.clone(), (w.path.clone(), dest.clone()));
                        continue;
                    }
                }
                // A collision can prevent even the first MoveLocal from
                // being planned. Both coordinates are still unsafe.
                deferred.insert(w.path.clone());
                deferred.insert(row.path.clone());
                disputed.insert(row.path.clone());
                displaced.insert(row.local_inode);
            }
        }
        deferred.extend(
            local
                .iter()
                .filter(|(_, m)| m.is_dir && m.inode != 0 && displaced.contains(&m.inode))
                .map(|(p, _)| p.clone()),
        );
        let mut plan = plan::plan(
            remote,
            &roots,
            local,
            &visible,
            &is_selected,
            missing,
            (&held_moves, &changed),
        );
        // An outgoing step binds the entire saved subtree. A descendant
        // needs no extra move when both its physical and projected paths
        // preserve the same suffix. The executor verifies each directory.
        for op in &plan.ops {
            if let plan::Op::MoveRemote { id, to } = op
                && state[id].kind == crate::ports::SyncedKind::Folder
            {
                inherited.retain(|child, (_, physical)| {
                    let Ok(suffix) = state[child].path.strip_prefix(&state[id].path) else {
                        return true;
                    };
                    to.join(suffix) != *physical
                        || plan.remote.get(child).is_none_or(|w| w.path != *physical)
                });
            }
        }
        for (id, (target, physical)) in inherited {
            disputed.insert(state[&id].path.clone());
            deferred.extend([state[&id].path.clone(), target, physical]);
        }
        for entry in reviewed.values() {
            plan.ops.retain(|op| {
                apply::op_item(op) != Some(&entry.id)
                    && apply::op_path(op, &plan.remote).as_ref() != Some(&entry.path)
            });
            plan.ops.push(if entry.effect == "local" {
                plan::Op::UploadUpdate {
                    id: entry.id.clone(),
                    source: *pairs
                        .get(&entry.id)
                        .ok_or_else(|| AppError::Storage(crate::ports::PortError::isolation()))?,
                    path: entry.path.clone(),
                }
            } else {
                plan::Op::Download(entry.id.clone())
            });
        }
        // If a move is withheld, neither endpoint can be used as evidence
        // for another move, a child upload, a download or a mapping change.
        let defer_moves = |plan: &mut plan::Plan, mut deferred: HashSet<PathBuf>| {
            let overlaps = |p: &std::path::Path, paths: &HashSet<PathBuf>| {
                paths.iter().any(|h| h.starts_with(p) || p.starts_with(h))
            };
            loop {
                let count = deferred.len();
                for op in &plan.ops {
                    let (id, from, to) = match op {
                        plan::Op::MoveLocal { id, from, to } => (id, Some(from), to),
                        plan::Op::MoveRemote { id, to } => (id, None, to),
                        _ => continue,
                    };
                    let endpoints = [
                        Some(to),
                        from,
                        state.get(id).map(|s| &s.path),
                        plan.remote.get(id).map(|w| &w.path),
                    ];
                    if endpoints.iter().flatten().any(|p| {
                        overlaps(p, &hidden)
                            || overlaps(p, &deferred)
                            || protected.iter().any(|h| h.protects(Some(id), p))
                    }) {
                        deferred.extend(endpoints.into_iter().flatten().cloned());
                    }
                }
                if deferred.len() == count {
                    break;
                }
            }
            plan.ops.retain(|op| {
                let destructive = matches!(
                    op,
                    plan::Op::Trash(_)
                        | plan::Op::Forget(_)
                        | plan::Op::MoveRemote { .. }
                        | plan::Op::MoveLocal { .. }
                        | plan::Op::RemoveLocal { .. }
                );
                let touches = |p: &PathBuf| {
                    deferred.iter().any(|root| p.starts_with(root))
                        || (destructive && (overlaps(p, &hidden) || overlaps(p, &deferred)))
                };
                !(apply::op_path(op, &plan.remote)
                    .as_ref()
                    .is_some_and(touches)
                    || apply::op_item(op)
                        .and_then(|id| state.get(id))
                        .is_some_and(|s| touches(&s.path))
                    || matches!(op,plan::Op::MoveLocal{from,..} if touches(from)))
            });
        };
        // An older interrupted move may still name the deselected source.
        // Absence from the active listing cannot authorize cleanup of that
        // copy, or even identify a drive on which to count a deletion.
        let retained: HashSet<_> = visible
            .values()
            .filter(|s| {
                !is_selected(&s.selection)
                    && !plan.remote.contains_key(&s.id)
                    && roots.iter().any(|r| s.path.starts_with(&r.path))
            })
            .map(|s| s.path.clone())
            .collect();
        let retained_reasons: HashMap<_, _> = plan
            .ops
            .iter()
            .filter_map(|op| match op {
                plan::Op::Keep { path, reason, .. } if retained.contains(path) => {
                    Some((path.clone(), *reason))
                }
                _ => None,
            })
            .collect();
        disputed.extend(retained.iter().cloned());
        deferred.extend(retained.iter().cloned());
        defer_moves(&mut plan, retained);
        let mut discoveries = apply::Discoveries::default();
        if let Some(journal) = self.state.journal() {
            let files = apply::observe(self.fs, &dir, &plan, &state, &account.id, journal).await?;
            journal
                .observe(&account.id, &files)
                .map_err(AppError::Storage)?;
            discoveries.remember(&files)?;
        }
        // Creation and adoption both assign a Drive identity. A directory
        // can belong to another mapped folder even if it had no children.
        // Compare scan identity to the original owners before executing
        // any release, including a confirmed deletion of the old name.
        let mut owners: HashMap<_, Vec<_>> = HashMap::new();
        for row in state
            .values()
            .filter(|s| s.kind == crate::ports::SyncedKind::Folder && s.local_inode != 0)
        {
            owners.entry(row.local_inode).or_default().push(row);
        }
        for op in &plan.ops {
            let (id, meta, target) = match op {
                plan::Op::Record(id, meta) if meta.is_dir => {
                    (Some(id), meta, &plan.remote[id].path)
                }
                plan::Op::MakeRemoteDir { path, source, .. } => (None, source, path),
                _ => continue,
            };
            if let Some(prior) = owners.get(&meta.inode) {
                for row in prior.iter().filter(|s| Some(&s.id) != id) {
                    disputed.insert(row.path.clone());
                    disputed.insert(target.clone());
                    deferred.insert(row.path.clone());
                    deferred.insert(target.clone());
                    if let Some(w) = plan.remote.get(&row.id) {
                        deferred.insert(w.path.clone());
                    }
                }
            }
        }
        // Observation uses even the stalled steps. Report unresolved
        // cycles against committed identities. A projected path may still
        // belong to another item, or not exist on disk yet.
        for op in &plan.stalled {
            if let Some(target) = apply::op_path(op, &plan.remote) {
                deferred.insert(target.clone());
                if let Some(saved) = apply::op_item(op).and_then(|id| state.get(id)) {
                    disputed.insert(saved.path.clone());
                    deferred.insert(saved.path.clone());
                } else if state.values().any(|row| row.path == target) {
                    disputed.insert(target);
                }
            }
        }
        // An occupied destination can leave only a type conflict at
        // the original folder, even when its inode still matches.
        let clashes: HashSet<_> = plan
            .ops
            .iter()
            .filter_map(|op| match op {
                plan::Op::Keep {
                    path,
                    reason: ConflictReason::TypeClash,
                    ..
                } => Some(path),
                _ => None,
            })
            .collect();
        for row in state.values() {
            if row.kind == crate::ports::SyncedKind::Folder
                && let Some(w) = plan.remote.get(&row.id)
                && (plan.folder_clashes.contains_key(&row.id)
                    || (clashes.contains(&row.path) && w.path != row.path))
            {
                disputed.insert(row.path.clone());
                if let Some(projected) = plan.folder_clashes.get(&row.id) {
                    deferred.insert(projected.clone());
                }
                deferred.insert(row.path.clone());
                deferred.insert(w.path.clone());
            }
        }
        // Preserve observation of the original plan, even when execution
        // has to wait for the user to resolve a folder identity conflict.
        if !disputed.is_empty() {
            let disputed_folders: HashSet<_> = plan
                .folder_clashes
                .keys()
                .filter_map(|id| state.get(id).map(|row| &row.path))
                .collect();
            let conflicts: Vec<_> = disputed
                .into_iter()
                .map(|path| {
                    let reason = plan
                        .ops
                        .iter()
                        .find_map(|op| match op {
                            plan::Op::Keep {
                                path: original,
                                reason,
                                ..
                            } if original == &path => Some(*reason),
                            _ => None,
                        })
                        .or_else(|| retained_reasons.get(&path).copied())
                        .unwrap_or(if disputed_folders.contains(&path) {
                            ConflictReason::TypeClash
                        } else {
                            ConflictReason::LocalVersion
                        });
                    plan::Op::Keep {
                        owner: None,
                        path,
                        reason,
                    }
                })
                .collect();
            defer_moves(&mut plan, deferred);
            plan.ops.extend(conflicts);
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
        let current_policy = || {
            self.settings.load().is_ok_and(|s| {
                s.temporary == settings.temporary
                    && s.account_dir(account) == dir
                    && s.mode(&account.id) == settings.mode(&account.id)
                    && s.selections == settings.selections
            })
        };
        let mut executor = apply::Executor {
            discoveries,
            scanned_dirs,
            moving_files: plan.moving_files,
            move_sources: plan.move_sources,
            queued: None,
            ready_creates: 0,
            current_policy: &current_policy,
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
            dir: dir.clone(),
            remote: plan.remote,
            observed,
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
        if executor.report.failures.is_empty()
            && executor.report.conflicts.is_empty()
            && let Some(j) = self.state.journal()
        {
            j.finish_sync().map_err(AppError::Storage)?;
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
    /// Both sides matched, including new objects that have no earlier mapping.
    pub verified_sources: BTreeMap<DriveItemId, crate::ports::LocalMetadata>,
    /// Stable observations for uniquely identified regular Mirror pairs only.
    pub sources: BTreeMap<DriveItemId, crate::ports::LocalMetadata>,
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
    let observation = format!(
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
    );
    // An approval for a legacy overlong name must never be redirected
    // silently to the shortened copy.
    if let Some(hash) = digest
        && wanted
            .path
            .file_name()
            .is_some_and(|n| n.len() > COPY_STEM_BYTES)
    {
        format!("{observation}/copy/{:?}", sibling(&wanted.path, hash))
    } else {
        observation
    }
}

const COPY_STEM_BYTES: usize = revolution_drive_domain::local_name::MAX_NAME_BYTES - 13;

fn sibling(path: &std::path::Path, digest: &str) -> PathBuf {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let suffix: String = digest.chars().take(12).collect();
    if name.len() <= COPY_STEM_BYTES {
        return path.with_file_name(format!("{name}.{suffix}"));
    }
    // Long names can share the entire visible prefix and the same new
    // contents. Distinguish the originals before checking for collisions.
    use sha2::{Digest, Sha256};
    let key = format!("{:x}", Sha256::digest(name.as_bytes()));
    let stem = &name[..name.floor_char_boundary(COPY_STEM_BYTES - 13)];
    path.with_file_name(format!("{stem}~{}.{suffix}", &key[..12]))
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
            || !intent.matches_source(saved, local)
            || self.sources.get(&saved.id) != Some(local)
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
        sources: Default::default(),
        verified_sources: Default::default(),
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
    let (remote, roots, _) = remote::list(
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
        .chain(saved.values().map(|item| item.path.clone()))
        .collect();
    let unique = verified_pairs(account, settings, &saved, &remote, &local);
    let excluded_folders: Vec<_> = remote
        .values()
        .filter(|w| w.item.kind == ItemKind::Folder && !w.permitted(&settings.temporary))
        .map(|w| w.path.clone())
        .collect();
    local.retain(|p, _| !excluded_folders.iter().any(|base| p.starts_with(base)));
    for row in remote.into_values() {
        if excluded_folders
            .iter()
            .any(|base| row.path.starts_with(base))
        {
            continue;
        }
        let item = &row.item;
        if !row.permitted(&settings.temporary) {
            use revolution_drive_domain::local_name::{is_variant, local_name};
            // Re-evaluate the exact assignment with only user patterns
            // lifted. Protected or excluded aliases must stay inaccessible.
            let mut opted_in = settings.temporary.clone();
            opted_in.enabled = true;
            let user_file = row.permitted(&opted_in)
                && row
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| is_variant(n, &local_name(&item.name, &item.kind)))
                && saved.get(&item.id).is_some_and(|prior| {
                    same_content_kind(prior.kind, &item.kind)
                        && prior.path == row.path
                        && prior.selection == row.selection
                });
            if !user_file {
                local.remove(&row.path);
                continue;
            }
        }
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
        if let Some(source) = unique.get(&item.id) {
            result.sources.insert(item.id.clone(), *source);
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
                result.verified_sources.insert(item.id.clone(), m);
                result.verified.push(checked);
                continue;
            }
        }
        let eligible = unique.contains_key(&item.id)
            && matches!(&item.kind,ItemKind::File{md5:Some(hash),..} if !hash.is_empty() && Some(hash)!=digest.as_ref());
        let copy = digest
            .as_ref()
            .map(|d| sibling(&row.path, d))
            .filter(|p| !names.contains(p) && settings.temporary.path(p, false));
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
        if !settings.temporary.path(&path, meta.is_dir) {
            continue;
        }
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
    // A proposed name can also collide with another proposal in this
    // account. Never grant two independent decisions the same destination.
    let mut proposals = HashSet::new();
    let mut collisions = HashSet::new();
    for row in &result.differences {
        if row.eligible
            && let Some(copy) = &row.copy
            && !proposals.insert(copy.clone())
        {
            collisions.insert(copy.clone());
        }
    }
    for row in &mut result.differences {
        if row.copy.as_ref().is_some_and(|p| collisions.contains(p)) {
            row.copy = None;
        }
    }
    token.check().await.map_err(AppError::Auth)?;
    Ok(result)
}

// Reopening a filter requires the same type and a reproducible checksum.
// Generated shortcuts are compared to their generated bytes only.
fn same_content_kind(saved: crate::ports::SyncedKind, current: &ItemKind) -> bool {
    use crate::ports::SyncedKind;
    match (saved, current) {
        (SyncedKind::GoogleDoc, ItemKind::GoogleDoc { .. }) => true,
        (
            SyncedKind::File,
            ItemKind::File {
                md5: Some(digest), ..
            },
        ) => !digest.is_empty(),
        _ => false,
    }
}

fn verified_pairs(
    account: &Account,
    settings: &revolution_drive_domain::Settings,
    saved: &HashMap<DriveItemId, SyncedItem>,
    remote: &BTreeMap<DriveItemId, remote::Wanted>,
    local: &BTreeMap<PathBuf, crate::ports::LocalMetadata>,
) -> HashMap<DriveItemId, crate::ports::LocalMetadata> {
    // Evaluate uniqueness before consuming either listing. A matching path or
    // checksum cannot distinguish a moved original, a duplicate or an alias.
    let mut unique = HashMap::new();
    for row in remote.values() {
        let item = &row.item;
        let (Some(prior), Some(m), [parent]) = (
            saved.get(&item.id),
            local.get(&row.path),
            item.parents.as_slice(),
        ) else {
            continue;
        };
        if !row.permitted(&settings.temporary)
            || m.is_dir
            || m.inode == 0
            || prior.local_inode == 0
            || prior.kind != crate::ports::SyncedKind::File
            || prior.path != row.path
            || prior.selection != row.selection
            || prior.remote_md5.as_ref().is_none_or(String::is_empty)
            || !matches!(item.kind, ItemKind::File { .. })
            || item.name.is_empty()
            || row.path.file_name().and_then(|n| n.to_str()) != Some(item.name.as_str())
            || parent.as_str().is_empty()
            || !item.capabilities.edit
            || !settings.is_selected(&account.id, &prior.selection)
        {
            continue;
        }
        // Walk from this file to the selected root. The immediate
        // directory can survive a replacement of an ancestor intact.
        let mut ancestor = parent;
        let mut path = row.path.parent();
        let scoped = loop {
            let (Some(folder), Some(current)) = (saved.get(ancestor), remote.get(ancestor)) else {
                break false;
            };
            if folder.kind != crate::ports::SyncedKind::Folder
                || folder.selection != row.selection
                || path != Some(folder.path.as_path())
                || folder.local_inode == 0
                || !local.get(&folder.path).is_some_and(|p| {
                    p.is_dir && p.inode == folder.local_inode && p.device == m.device
                })
                || current.path != folder.path
                || current.drive != row.drive
                || current.selection != row.selection
                || current.item.kind != ItemKind::Folder
                || !current.permitted(&settings.temporary)
            {
                break false;
            }
            if ancestor == &row.selection {
                break true;
            }
            let [next] = current.item.parents.as_slice() else {
                break false;
            };
            path = folder.path.parent();
            ancestor = next;
        };
        if !scoped
            || remote.values().any(|r| {
                r.item.id != item.id
                    && (r.path == row.path
                        || (r.item.name == item.name && r.item.parents == item.parents))
            })
            || saved.values().any(|s| {
                s.id != prior.id
                    && (s.path == prior.path
                        || s.local_inode == m.inode
                        || s.local_inode == prior.local_inode)
            })
            || local.iter().any(|(path, other)| {
                path != &row.path && (other.inode == m.inode || other.inode == prior.local_inode)
            })
        {
            continue;
        }
        unique.insert(item.id.clone(), *m);
    }

    unique
}
