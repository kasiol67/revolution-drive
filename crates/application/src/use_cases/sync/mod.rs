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
mod assessment;
mod conflicts;
mod delay;
mod discovery;
mod fingerprint;
mod history;
mod identity;
mod observation;
mod protection;
mod recovery;

use conflicts::defer_moves;
use identity::{same_content_kind, verified_pairs};
use std::ops::ControlFlow;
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
    /// Plan steps waiting for their own or a prerequisite safety delay.
    pub delayed: usize,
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
    /// Restore the currently observed missing copies (explicit CLI operation).
    Restore,
    /// Accept only the set shown by this particular deletion question.
    RestoreBatch([u8; 32]),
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

enum Preparation {
    Recheck(SyncReport),
    Unavailable(AppError),
    Refresh,
    // A complete survey without permission to dispatch or reconcile again.
    Observed(Box<Prepared>),
    Ready(Box<Prepared>),
}

// Retain the original Drive listing only when this account may have to
// reconcile a previous request. Reconciliation still checks the exact
// receipt by ID. Re-planning never enumerates the account's roots twice.
struct Inventory {
    remote: BTreeMap<DriveItemId, remote::Wanted>,
    roots: Vec<remote::Root>,
    observed: HashSet<DriveItemId>,
    skipped: Vec<(PathBuf, SkipReason)>,
}

type ProviderSnapshot = BTreeMap<DriveItemId, revolution_drive_domain::DriveItem>;

// Every provider listing is a discovery point. Compare with the actual
// selection inventory, including rows hidden from the execution plan.
fn same_children(
    scan: &ProviderSnapshot,
    parent: &DriveItemId,
    listed: &[revolution_drive_domain::DriveItem],
) -> bool {
    let mut ids = HashSet::new();
    for item in listed.iter().filter(|w| remote::has_local_copy(w)) {
        if !ids.insert(&item.id) || scan.get(&item.id) != Some(item) {
            return false;
        }
    }
    scan.values()
        .filter(|w| w.parents.contains(parent))
        .all(|w| ids.contains(&w.id))
}

/// The selected inventory contains the original entries, including
/// those the planner withheld. New descendants after a claim invalidate
/// the whole movement, even when the moved ID itself is unchanged.
async fn check_descendants(
    drive: &impl crate::ports::DriveService,
    token: &crate::ports::AccessToken,
    root: &DriveItemId,
    provider: &ProviderSnapshot,
) -> Result<(), crate::ports::PortError> {
    let mut pending = vec![root.clone()];
    let mut seen = HashSet::new();
    while let Some(folder) = pending.pop() {
        if !seen.insert(folder.clone()) {
            return Err(crate::ports::PortError::isolation());
        }
        let children = drive.fresh_children(token, &folder).await?;
        if !same_children(provider, &folder, &children) {
            return Err(crate::ports::PortError::isolation());
        }
        for item in children {
            if item.parents.as_slice() != std::slice::from_ref(&folder)
                || !remote::has_local_copy(&item)
            {
                return Err(crate::ports::PortError::isolation());
            }
            if item.kind == ItemKind::Folder {
                pending.push(item.id);
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct PendingFile {
    /// Only the moved item owns this intent. Folder descendants retain
    /// their own raw names and do not inherit their parent's title.
    coordinate: Option<(String, DriveItemId, String)>,
    outgoing_move: bool,
    move_id: Option<String>,
    digest: Option<String>,
    destination: Option<PathBuf>,
    expects_missing: bool,
}

struct Prepared {
    missing_root: Option<PathBuf>,
    returned_holds: Vec<(crate::ports::ConflictHold, String)>,
    provider: ProviderSnapshot,
    deletion_scope: [u8; 32],
    reconcile: Option<Inventory>,
    dir: PathBuf,
    settings: revolution_drive_domain::Settings,
    report: SyncReport,
    plan: plan::Plan,
    observation: observation::Observation,
    inventory: BTreeMap<PathBuf, crate::ports::LocalMetadata>,
    scanned_dirs: BTreeMap<PathBuf, crate::ports::LocalMetadata>,
    reviewed: HashMap<DriveItemId, crate::ports::Reviewed>,
    protected: Vec<crate::ports::ConflictHold>,
    observed: HashSet<DriveItemId>,
    state: HashMap<DriveItemId, SyncedItem>,
}

// Only expand the exact, still eligible canonical deletion steps. A
// conflict or missing prerequisite cannot become a restore authorization.
fn restore_missing(
    ops: Vec<plan::Op>,
    remote: &BTreeMap<DriveItemId, remote::Wanted>,
    state: &HashMap<DriveItemId, SyncedItem>,
) -> Result<Vec<plan::Op>, AppError> {
    let invalid = || AppError::Storage(crate::ports::PortError::isolation());
    // A provider rename may repath a missing child. Complete its
    // prerequisites before restoring bytes to the projected coordinates.
    let (mut result, missing): (Vec<_>, Vec<_>) = ops
        .into_iter()
        .partition(|op| !matches!(op, plan::Op::Trash(_)));
    let mut restores = Vec::new();
    for op in missing {
        let plan::Op::Trash(id) = op else {
            return Err(invalid());
        };
        let root = state.get(&id).ok_or_else(invalid)?;
        let mut rows = state
            .values()
            .filter(|s| s.path.starts_with(&root.path))
            .collect::<Vec<_>>();
        rows.sort_by_key(|s| &s.path);
        for saved in rows {
            let w = remote.get(&saved.id).ok_or_else(invalid)?;
            let mut projected = saved.path.clone();
            for step in &result {
                if let plan::Op::MoveLocal { from, to, .. } = step {
                    projected = plan::replace_prefix(&projected, from, to);
                }
            }
            if w.selection != saved.selection
                || w.path != projected
                || fingerprint::remote_changed(saved, &w.item)
            {
                return Err(invalid());
            }
            restores.push(if saved.kind == crate::ports::SyncedKind::Folder {
                plan::Op::MakeLocalDir(saved.id.clone())
            } else {
                plan::Op::DownloadMissing(saved.id.clone())
            });
        }
    }
    result.extend(restores);
    Ok(result)
}

pub struct SyncAccount<'a, A, C, D, F, S, T> {
    tokens: &'a TokenProvider<A, C>,
    drive: &'a D,
    fs: &'a F,
    settings: &'a S,
    state: &'a T,
    accounts: Option<&'a dyn crate::ports::AccountRepository>,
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
            accounts: None,
            tokens,
            drive,
            fs,
            settings,
            state,
        }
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
        Box::pin(async move {
            let requests = [(account.clone(), options.clone())];
            self.run_batch(&requests, confirmed, &|_, p| on_progress(p))
                .await?
                .remove(0)
        })
    }

    /// The account picker limits execution, never detection. Production
    /// entry points provide the complete linked account repository.
    pub fn with_accounts(mut self, accounts: &'a dyn crate::ports::AccountRepository) -> Self {
        self.accounts = Some(accounts);
        self
    }

    pub async fn run_batch(
        &self,
        requests: &[(Account, SyncOptions)],
        confirmed: &[(revolution_drive_domain::AccountId, SyncedItem)],
        on_progress: &(dyn Fn(&Account, &SyncProgress) + Sync),
    ) -> Result<Vec<Result<SyncReport, AppError>>, AppError> {
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        let invalid = || AppError::Storage(crate::ports::PortError::isolation());
        let revision = self
            .accounts
            .map(|r| r.revision())
            .transpose()
            .map_err(AppError::Storage)?;
        let mut scope = requests.to_vec();
        let settings = self.settings.load().map_err(AppError::Storage)?;
        if let Some(repo) = self.accounts {
            let all = repo.list().map_err(AppError::Storage)?;
            if requests.iter().any(|(a, _)| !all.contains(a)) {
                return Err(invalid());
            }
            for peer in all {
                if settings.mode(&peer.id) == revolution_drive_domain::SyncMode::Mirror
                    && settings.selection(&peer.id).next().is_some()
                    && !scope.iter().any(|(a, _)| a.id == peer.id)
                {
                    scope.push((peer, SyncOptions::default()));
                }
            }
        }
        // Acquire the complete reservation before inspecting any account.
        // Another process must never dispatch a complementary partial batch.
        let mut ids = scope.iter().map(|(a, _)| a).collect::<Vec<_>>();
        ids.sort_by_key(|a| a.id.as_str());
        let mut locks = Vec::new();
        for a in ids {
            locks.push(
                self.state
                    .try_lock(&a.id)
                    .map_err(AppError::Storage)?
                    .ok_or_else(|| AppError::SyncInProgress(a.email.clone()))?,
            );
        }
        let validate = || {
            if revision.as_ref().is_some_and(|current| !current())
                || self.settings.load().map_err(AppError::Storage)? != settings
            {
                return Err(invalid());
            }
            Ok(())
        };
        validate()?;
        let mut scans = Vec::new();
        for (account, options) in &scope {
            scans.push(self.prepare(account, options, None, settings.clone()).await);
            validate()?;
        }
        let mut waiting = self.admit(&mut scans)?;
        // Only requested accounts may reconcile a prior uncertain effect.
        // A probe may change the plan. Evaluate it again before any dispatch.
        let mut changed = false;
        let mut paused = HashMap::new();
        for ((account, options), scan) in requests.iter().zip(scans.iter_mut()) {
            if let Ok(Preparation::Ready(plan)) = scan
                && let Some(inventory) = plan.reconcile.take()
            {
                *scan = self
                    .prepare(account, options, Some((inventory, true)), settings.clone())
                    .await;
                validate()?;
                if matches!(scan, Ok(Preparation::Recheck(_))) {
                    // A direct probe invalidated its listing. Survey this
                    // account again without consuming another attempt.
                    let fresh = self.prepare(account, options, None, settings.clone()).await;
                    validate()?;
                    if !matches!(fresh, Ok(Preparation::Ready(_))) {
                        return Err(invalid());
                    }
                    if let Ok(Preparation::Recheck(report)) = std::mem::replace(scan, fresh) {
                        paused.insert(account.id.clone(), report);
                    }
                }
                if matches!(scan, Ok(Preparation::Refresh)) {
                    *scan = self.prepare(account, options, None, settings.clone()).await;
                    validate()?;
                    // A verification attempt was consumed. Observe the new
                    // batch without replaying or charging that attempt.
                    self.admit(&mut scans)?;
                    return Err(invalid());
                }
                changed = true;
            }
        }
        if changed {
            waiting = self.admit(&mut scans)?;
        }
        let mut results = Vec::new();
        for ((account, options), scan) in requests.iter().zip(scans) {
            if let Some(report) = paused.remove(&account.id) {
                results.push(Ok(report));
                continue;
            }
            let result = match scan {
                Err(e) => Err(e),
                Ok(Preparation::Unavailable(e)) => Err(e),
                Ok(Preparation::Refresh | Preparation::Recheck(_)) => return Err(invalid()),
                Ok(Preparation::Observed(held)) => Ok(held.report),
                Ok(Preparation::Ready(mut ready)) => {
                    if let Some(held) = waiting.remove(&account.id) {
                        if let Some(journal) = self.state.journal()
                            && journal
                                .mirror_wait(&account.id)
                                .map_err(AppError::Storage)?
                                .is_some_and(|d| d.is_zero())
                        {
                            let batch = &mut ready.observation.batch;
                            batch.deferred = Some(held.clone());
                            let claimed = journal
                                .observe_mirror(&[batch])
                                .map_err(AppError::Storage)?;
                            // A clock reset while gathering peers must not
                            // release any additional version in this pass.
                            if !matches!(claimed.as_slice(),[current] if current.is_subset(&held)) {
                                return Err(invalid());
                            }
                        }
                        ready.hold(&held);
                    }
                    let progress = |p: &SyncProgress| on_progress(account, p);
                    self.dispatch(
                        *ready,
                        account,
                        options,
                        confirmed,
                        &progress,
                        revision.as_ref(),
                    )
                    .await
                }
            };
            if let Err(e @ AppError::Storage(_)) = result {
                return Err(e);
            }
            results.push(result);
        }
        drop(locks);
        Ok(results)
    }
    fn admit(
        &self,
        scans: &mut [Result<Preparation, AppError>],
    ) -> Result<HashMap<revolution_drive_domain::AccountId, crate::mass_changes::Waiting>, AppError>
    {
        let invalid = || AppError::Storage(crate::ports::PortError::isolation());
        let mut waiting = HashMap::new();
        if let Some(journal) = self.state.journal() {
            // The incident seals the profile. Save independent conflicts
            // while it is still writable, and count the complete inventory
            // even if one of these durable holds cannot be recorded.
            let mut conflicts = Ok(());
            for scan in scans.iter_mut() {
                if let Ok(Preparation::Ready(ready) | Preparation::Observed(ready)) = scan
                    && let Err(error) = ready.remember_conflicts(self.fs, journal)
                {
                    conflicts = Err(error);
                }
            }
            let batches: Vec<_> = scans
                .iter()
                .filter_map(|s| match s {
                    Ok(Preparation::Ready(plan) | Preparation::Observed(plan)) => {
                        Some(&plan.observation.batch)
                    }
                    _ => None,
                })
                .collect();
            if !batches.is_empty() {
                let decisions = journal
                    .observe_mirror(&batches)
                    .map_err(AppError::Storage)?;
                if decisions.len() != batches.len() {
                    return Err(invalid());
                }
                for (b, held) in batches.into_iter().zip(decisions) {
                    if waiting.insert(b.owner.clone(), held).is_some() {
                        return Err(invalid());
                    }
                }
            }
            conflicts?;
            for scan in scans.iter_mut() {
                if let Ok(Preparation::Ready(ready) | Preparation::Observed(ready)) = scan
                    && let Some(path) = ready.missing_root.take()
                {
                    *scan = Ok(Preparation::Unavailable(AppError::LocalFolderMissing(path)));
                }
            }
        }
        // An unavailable provider is independent. A local failure during
        // assessment of an available plan cannot authorize a peer.
        if scans.iter().any(|s| {
            matches!(s, Err(AppError::Storage(_)))
                || scans.len() > 1
                    && s.is_err()
                    && !matches!(s, Err(AppError::LocalFolderMissing(_)))
        }) {
            return Err(invalid());
        }
        Ok(waiting)
    }

    async fn prepare(
        &self,
        account: &Account,
        options: &SyncOptions,
        previous: Option<(Inventory, bool)>,
        settings: revolution_drive_domain::Settings,
    ) -> Result<Preparation, AppError> {
        let scan = match self.discover(account, previous, &settings).await? {
            ControlFlow::Break(stop) => return Ok(stop),
            ControlFlow::Continue(scan) => scan,
        };
        let recovered = match self.reconcile_scan(account, &settings, scan).await? {
            ControlFlow::Break(stop) => return Ok(stop),
            ControlFlow::Continue(result) => result,
        };
        self.assess(account, options, settings, recovered).await
    }
    async fn dispatch(
        &self,
        ready: Prepared,
        account: &Account,
        options: &SyncOptions,
        confirmed: &[(revolution_drive_domain::AccountId, SyncedItem)],
        on_progress: &(dyn Fn(&SyncProgress) + Sync),
        revision: Option<&crate::ports::AccountRevision>,
    ) -> Result<SyncReport, AppError> {
        let Prepared {
            missing_root: _,
            returned_holds,
            provider,
            deletion_scope,
            reconcile: _,
            dir,
            settings,
            report,
            plan,
            observation,
            inventory,
            scanned_dirs,
            reviewed,
            protected,
            observed,
            state,
        } = ready;

        let mut discoveries = apply::Discoveries::default();
        discoveries.remember(&observation.batch.files)?;
        let changed_choice =
            matches!(options.deletions,Deletions::RestoreBatch(prior) if prior!=deletion_scope);
        let prompt = options.deletions == Deletions::Ask
            && plan.deletions > MASS_DELETION_MIN
            && plan.deletions * 2 > plan.tracked_files;
        let mut ops = plan.ops;
        if prompt || changed_choice {
            // Unrelated conflicts must survive even if the user dismisses
            // the question, restarts or the provider changes back.
            ops.retain(|op| matches!(op, plan::Op::Keep { .. }));
        } else if matches!(
            options.deletions,
            Deletions::Restore | Deletions::RestoreBatch(_)
        ) && self.state.journal().is_some()
        {
            ops = restore_missing(ops, &plan.remote, &state)?;
        }

        let folders: BTreeMap<PathBuf, DriveItemId> = plan
            .remote
            .values()
            .filter(|w| w.item.kind == ItemKind::Folder)
            .map(|w| (w.path.clone(), w.item.id.clone()))
            .collect();
        let current_policy = || {
            revision.is_none_or(|current| current())
                && self.fs.ensure_unmounted(&dir).is_ok()
                && self.settings.load().is_ok_and(|s| {
                    s.temporary == settings.temporary
                        && s.account_dir(account) == dir
                        && s.streamed == settings.streamed
                        && s.my_drive_folder == settings.my_drive_folder
                        && s.shared_drives_folder == settings.shared_drives_folder
                        && s.selections == settings.selections
                })
        };
        let mut executor = apply::Executor {
            replan: None,
            refresh: Default::default(),
            provider,
            move_bytes: observation.move_bytes,
            carried: returned_holds
                .into_iter()
                .filter_map(|(h, _)| (h.reason == "remote-deletion").then_some(h))
                .collect(),
            discoveries,
            settings: &settings,
            inventory,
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
        if prompt || changed_choice {
            executor.run(ops, &|_| {}).await?;
            if !prompt && plan.deletions == 0 {
                return Ok(executor.report);
            }
            return Err(AppError::MassDeletion {
                count: plan.deletions,
                scope: deletion_scope,
            });
        }
        executor.run(ops, on_progress).await?;
        if executor.refresh.into_inner() || executor.replan.is_some() {
            // The verification listing exposed a new batch. Plan it before
            // any further effects and leave execution to a fresh pass.
            if !current_policy() {
                return Err(AppError::Storage(crate::ports::PortError::isolation()));
            }
            let fresh = self
                .prepare(
                    account,
                    options,
                    executor.replan.take().map(|inventory| (inventory, false)),
                    settings.clone(),
                )
                .await
                .map_err(|_| AppError::Storage(crate::ports::PortError::isolation()))?;
            if !current_policy() {
                return Err(AppError::Storage(crate::ports::PortError::isolation()));
            }
            if !matches!(fresh, Preparation::Ready(_)) {
                return Err(AppError::Storage(crate::ports::PortError::isolation()));
            }
            let mut scanned = [Ok(fresh)];
            self.admit(&mut scanned)?;
            if !matches!(&scanned[0], Ok(Preparation::Ready(_))) {
                return Err(AppError::Storage(crate::ports::PortError::isolation()));
            }
            if executor.report.delayed > 0
                || !executor.report.conflicts.is_empty()
                || !executor.report.failures.is_empty()
            {
                return Ok(executor.report);
            }
            return Err(AppError::Storage(crate::ports::PortError::isolation()));
        }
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
        if executor.report.delayed == 0
            && executor.report.failures.is_empty()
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
            let checked = fingerprint::baseline(item, &row.selection, &row.path, &m);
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
