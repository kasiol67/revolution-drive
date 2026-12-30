//! Preserve the complete inventory and mark which evidence is usable this pass.
use super::*;

pub(super) struct Scan {
    pub(super) dir: PathBuf,
    pub(super) report: SyncReport,
    pub(super) state: HashMap<DriveItemId, SyncedItem>,
    pub(super) token: crate::ports::AccessToken,
    pub(super) remote: BTreeMap<DriveItemId, remote::Wanted>,
    pub(super) roots: Vec<remote::Root>,
    pub(super) observed: HashSet<DriveItemId>,
    pub(super) provider: ProviderSnapshot,
    pub(super) snapshot: Option<Inventory>,
    pub(super) local: BTreeMap<PathBuf, crate::ports::LocalMetadata>,
    pub(super) omitted: std::collections::BTreeSet<String>,
    pub(super) missing_root: Option<PathBuf>,
    pub(super) hidden: HashSet<PathBuf>,
    pub(super) inactive: HashSet<DriveItemId>,
    pub(super) excluded_folders: Vec<PathBuf>,
    pub(super) bytes: HashMap<DriveItemId, plan::Bytes>,
    pub(super) decisions: Vec<crate::ports::Reviewed>,
    pub(super) pairs: HashMap<DriveItemId, crate::ports::LocalMetadata>,
    pub(super) inventory: BTreeMap<PathBuf, crate::ports::LocalMetadata>,
    pub(super) reservations: history::Reservations,
    pub(super) hidden_inodes: HashSet<u64>,
    pub(super) pending: Vec<crate::ports::Operation>,
    pub(super) prompts: Vec<DriveItemId>,
    pub(super) reconcile: bool,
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
    pub(super) async fn discover(
        &self,
        account: &Account,
        previous: Option<(Inventory, bool)>,
        settings: &revolution_drive_domain::Settings,
    ) -> Result<ControlFlow<Preparation, Scan>, AppError> {
        let reconcile = previous.as_ref().is_some_and(|(_, reconcile)| *reconcile);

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
        let token = match self.tokens.access_token(account).await {
            Ok(token) => token,
            Err(error @ AppError::Storage(_)) => return Err(error),
            Err(error) => return Ok(ControlFlow::Break(Preparation::Unavailable(error))),
        };
        let (mut remote, mut roots, observed) = if let Some((previous, _)) = previous {
            report.skipped = previous.skipped;
            (previous.remote, previous.roots, previous.observed)
        } else {
            let drives = match self.drive.drives(&token).await {
                Ok(drives) => drives,
                Err(error) => {
                    return Ok(ControlFlow::Break(Preparation::Unavailable(
                        AppError::Drive(error),
                    )));
                }
            };
            remote::list_in(
                (self.drive, &token),
                drives,
                account,
                settings,
                &state,
                &mut report,
                None,
            )
            .await?
        };
        let provider: ProviderSnapshot = remote
            .iter()
            .map(|(key, w)| (key.clone(), w.item.clone()))
            .collect();
        let mut pending = Vec::new();
        let mut prompts = Vec::new();
        if let Some(journal) = self.state.journal() {
            pending = journal.pending(&account.id).map_err(AppError::Storage)?;
            prompts = journal
                .deletion_prompts(&account.id)
                .map_err(AppError::Storage)?;
        }
        let reservations = history::Reservations::from_pending(&pending);
        let snapshot = (!reconcile
            && (!prompts.is_empty()
                || pending
                    .iter()
                    .any(|o| matches!(o.phase.as_str(), "uncertain" | "sending" | "held"))))
        .then(|| Inventory {
            remote: remote.clone(),
            roots: roots.clone(),
            observed: observed.clone(),
            skipped: report.skipped.clone(),
        });
        let mut local = local::scan(self.fs, &dir, &roots)?;

        // A missing mapped root may be an unmounted disk. It neither
        // proves deletion nor invalidates observations from healthy roots.
        // Never reconcile or dispatch this account from a partial survey.
        let unavailable: Vec<_> = roots
            .iter()
            .filter(|root| {
                state.values().any(|s| s.selection == root.selection)
                    && !local.get(&root.path).is_some_and(|meta| meta.is_dir)
            })
            .cloned()
            .collect();
        let mut omitted = std::collections::BTreeSet::new();
        let missing_root = unavailable.first().map(|root| dir.join(&root.path));
        if let Some(path) = missing_root.as_ref() {
            if unavailable.len() == roots.len() || reconcile || self.state.journal().is_none() {
                return Err(AppError::LocalFolderMissing(path.clone()));
            }
            let missing = |id: &DriveItemId| unavailable.iter().any(|r| r.selection == *id);
            let outside = |p: &std::path::Path| unavailable.iter().any(|r| p.starts_with(&r.path));
            let absent = |id: &DriveItemId| {
                state.get(id).is_some_and(|s| missing(&s.selection))
                    || remote.get(id).is_some_and(|w| missing(&w.selection))
            };
            let excluded: HashSet<_> = state
                .keys()
                .chain(remote.keys())
                .filter(|id| absent(id))
                .cloned()
                .collect();
            omitted.extend(excluded.iter().map(ToString::to_string));
            roots.retain(|r| !missing(&r.selection));
            local.retain(|path, _| !outside(path));
            pending.retain(|p| {
                !outside(&p.intent.path)
                    && !p
                        .intent
                        .item
                        .as_ref()
                        .is_some_and(|id| excluded.contains(id))
            });
            prompts.retain(|id| !excluded.contains(id));
            state.retain(|id, _| !excluded.contains(id));
            remote.retain(|id, _| !excluded.contains(id));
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
        let mut bytes = HashMap::new();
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
                        bytes.insert(item.id.clone(), plan::Bytes::Edited);
                    } else if fingerprint::baseline(&w.item, &w.selection, &w.path, m)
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
            verified_pairs(account, settings, &state, &remote, &local)
        };
        let inventory = local.clone();
        local.retain(|p, _| !hidden.contains(p));
        remote.retain(|id, w| !inactive.contains(id) && !hidden.contains(&w.path));

        Ok(ControlFlow::Continue(Scan {
            dir,
            report,
            state,
            token,
            remote,
            roots,
            observed,
            provider,
            snapshot,
            local,
            omitted,
            missing_root,
            hidden,
            inactive,
            excluded_folders,
            bytes,
            decisions,
            pairs,
            inventory,
            reservations,
            hidden_inodes,
            pending,
            prompts,
            reconcile,
        }))
    }
}
