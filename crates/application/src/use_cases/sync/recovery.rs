//! Recheck unresolved operations against the original unprojected scan.
use super::*;
use crate::ports::{ConflictHold, Operation};
use discovery::Scan;

fn target_hold(op: &Operation) -> ConflictHold {
    ConflictHold {
        item: op.intent.item.clone().or_else(|| op.planned.clone()),
        path: op.intent.path.clone(),
        reason: "unknown-outcome".into(),
        inode: 0,
        digest: op.intent.digest.clone(),
    }
}

/// Preserve both endpoints in every observation of an unresolved move.
/// Otherwise a projected child can look like a second, independent conflict
/// at the old path and prevent verification of the original operation.
fn protect_pending(
    holds: &mut Vec<ConflictHold>,
    op: &Operation,
    state: &HashMap<DriveItemId, SyncedItem>,
) {
    if matches!(op.intent.action.as_str(), "move" | "move-local")
        && let Some(row) = op.intent.item.as_ref().and_then(|id| state.get(id))
    {
        holds.push(ConflictHold {
            item: Some(row.id.clone()),
            path: row.path.clone(),
            reason: "unknown-outcome".into(),
            inode: row.local_inode,
            digest: row.remote_md5.clone(),
        });
    }
    holds.push(target_hold(op));
}

pub(super) struct Recovered {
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
    pub(super) protected: Vec<crate::ports::ConflictHold>,
    pub(super) creation_echoes: HashSet<DriveItemId>,
    pub(super) pending_updates: HashMap<DriveItemId, PendingFile>,
    pub(super) returned_holds: Vec<(crate::ports::ConflictHold, String)>,
    pub(super) held_moves: HashMap<DriveItemId, PathBuf>,
    pub(super) needs_reconciliation: bool,
    pub(super) observation_only: bool,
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
                exact &= fingerprint::baseline(&entry.item, &entry.selection, &entry.path, meta)
                    == *saved;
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

    pub(super) async fn reconcile_scan(
        &self,
        account: &Account,
        settings: &revolution_drive_domain::Settings,
        scan: Scan,
    ) -> Result<ControlFlow<Preparation, Recovered>, AppError> {
        let Scan {
            dir,
            mut report,
            mut state,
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
        } = scan;
        let policy = &settings.temporary;
        let mut needs_reconciliation = false;
        let mut observation_only = false;
        let mut protected = Vec::new();
        let mut creation_echoes = HashSet::new();
        let mut pending_updates: HashMap<_, _> = pending
            .iter()
            .filter_map(|op| {
                let i = &op.intent;
                if matches!(i.action.as_str(), "update" | "download") && i.stage.is_none() {
                    Some((
                        i.item.clone()?,
                        PendingFile {
                            coordinate: None,
                            outgoing_move: false,
                            move_id: None,
                            digest: i.digest.clone(),
                            destination: None,
                            expects_missing: false,
                        },
                    ))
                } else {
                    None
                }
            })
            .collect();
        // An uncertain rename may explain the name, never a later edit
        // to the same physical file or one of its descendants.
        for op in &pending {
            let deletion = matches!(op.intent.action.as_str(), "trash" | "remove-local");
            if (deletion || matches!(op.intent.action.as_str(), "move" | "move-local"))
                && let Some(root) = op.intent.item.as_ref().and_then(|id| state.get(id))
            {
                for row in state.values().filter(|s| s.path.starts_with(&root.path)) {
                    if row.kind != crate::ports::SyncedKind::Folder
                        || (row.id == root.id
                            && op.intent.action == "move"
                            && op.intent.revision == root.revision()
                            && matches!(op.phase.as_str(), "sending" | "uncertain" | "held"))
                    {
                        let effect = pending_updates.entry(row.id.clone()).or_default();
                        if deletion {
                            effect.expects_missing = true;
                        } else {
                            effect.outgoing_move = op.intent.action == "move";
                            effect.move_id = Some(op.id.clone());
                            effect.destination =
                                Some(plan::replace_prefix(&row.path, &root.path, &op.intent.path));
                            if row.id == root.id
                                && let (Some(parent), Some(name)) =
                                    (&op.intent.parent, &op.intent.provider_name)
                            {
                                effect.coordinate =
                                    Some((op.intent.drive.clone(), parent.clone(), name.clone()));
                            }
                        }
                        if effect.digest.is_none() {
                            effect.digest = row.remote_md5.clone();
                        }
                    }
                }
            }
        }
        let mut returned_holds = Vec::new();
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
            for mut operation in pending {
                let suppressed = operation
                    .intent
                    .item
                    .as_ref()
                    .is_some_and(|id| inactive.contains(id))
                    || operation
                        .planned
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
                    // A suppressed Mirror creation still owns its reservation.
                    // Keep the new projection visible for observation, without
                    // permitting an adoption, a retry or a dependent move.
                    if intent.stage.is_none()
                        && matches!(intent.action.as_str(), "create" | "mkdir")
                        && let Some(id) = &operation.planned
                    {
                        let current = remote
                            .get(id)
                            .filter(|w| w.drive == intent.drive && w.item.id == *id);
                        for path in std::iter::once(&intent.path)
                            .chain(current.map(|w| &w.path).filter(|p| **p != intent.path))
                        {
                            protected.push(crate::ports::ConflictHold {
                                item: Some(id.clone()),
                                path: path.clone(),
                                reason: "unknown-outcome".into(),
                                inode: 0,
                                digest: None,
                            });
                        }
                    }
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
                if let Some((id, path)) =
                    identity::creation_echo(self.fs, &dir, &operation, &remote, &local, &state)
                        .await?
                {
                    held_moves.insert(id.clone(), path);
                    creation_echoes.insert(id);
                }
                if observation_only
                    || !reconcile
                        && matches!(operation.phase.as_str(), "uncertain" | "sending" | "held")
                {
                    needs_reconciliation = true;
                    protect_pending(&mut protected, &operation, &state);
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
                let protect = || target_hold(&operation);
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
                    && matches!(operation.phase.as_str(), "queued" | "retry")
                    && let Some(w) = target.item.as_ref().and_then(|id| remote.get(id))
                    && (target.path != w.path
                        || target.drive != w.drive
                        || target.provider_name.as_ref() != Some(&w.item.name)
                        || target.parent.as_slice() != w.item.parents)
                {
                    // This is an existing charged or queued intent. Do not
                    // implicitly move it to a new route, reset its budget,
                    // or let a conflicting move claim the same ID.
                    report.conflict(dir.join(&target.path), ConflictReason::LocalVersion);
                    protected.push(crate::ports::ConflictHold {
                        path: w.path.clone(),
                        ..protect()
                    });
                    protected.push(protect());
                    continue;
                }
                if target.action == "update"
                    && target.stage.is_none()
                    && matches!(operation.phase.as_str(), "queued" | "retry")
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
                        {
                            let e = match self.drive.fresh_children(&token, parent).await {
                                Ok(listed) if same_children(&provider, parent, &listed) => None,
                                Ok(_) => return Ok(ControlFlow::Break(Preparation::Refresh)),
                                Err(e) => Some(e),
                            };
                            if let Some(e) = e {
                                journal
                                    .upload_failed(&operation, e.upload_failure())
                                    .map_err(AppError::Storage)?;
                                return Err(AppError::Drive(e));
                            }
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
                    && identity::verified_parent(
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
                    let exact = self
                        .returned_tree(&moved[id], &token, &dir, &remote, &local, &moved)
                        .await?
                        .exact;
                    if exact {
                        check_descendants(self.drive, &token, id, &provider)
                            .await
                            .map_err(AppError::Drive)?;
                    }
                    if exact
                        && identity::verified_parent(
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
                let mut stale = false;
                let confirmation = async {
                    let token = match target.action.as_str() {
                        "mkdir" | "create" if operation.planned.is_some() => {
                            identity::bind_route(&token, &target.route, &remote)?
                        }
                        "update" => {
                            if let Some(proof) = &operation.patch {
                                identity::bind_route(&token, &proof.route, &remote)?
                            } else {
                                token.clone()
                            }
                        }
                        _ => token.clone(),
                    };
                    // A verification GET can contradict the listing before
                    // the adapter has enough evidence to confirm a receipt.
                    let token = match operation.planned.as_ref().or(target.item.as_ref()) {
                        Some(id) if upload && provider.contains_key(id) => {
                            token.with_mirror_target(id)
                        }
                        _ => token,
                    };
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
                        if provider.get(id) != Some(&direct) {
                            stale = true;
                            return Ok(None);
                        }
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
                                    target.matches_creation_revision(meta)
                                        && *size == meta.size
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
                                stale = true;
                                return Ok(None);
                            }
                            let matched = fingerprint::baseline(
                                &found.item,
                                &found.selection,
                                &found.path,
                                meta,
                            );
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
                                    }) && identity::verified_parent(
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
                        && {
                            stale = self.drive.item(&token, id).await.map_err(AppError::Drive)?
                                != found.item;
                            !stale
                        }
                        && (target.action != "update"
                            || match operation.patch.as_ref() {
                                Some(proof)
                                    if proof.attempt <= operation.attempts
                                        && proof.root.as_str() == target.drive
                                        && proof.route.last() == Some(&found.selection)
                                        && found.item.capabilities.edit =>
                                {
                                    stale = !self
                                        .drive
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
                                        .map_err(AppError::Drive)?;
                                    !stale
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
                                stale = true;
                                return Ok(None);
                            }
                        }
                        let matched =
                            fingerprint::baseline(&found.item, &found.selection, &found.path, meta);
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
                                if error.is_isolation() {
                                    return Ok(ControlFlow::Break(Preparation::Recheck(report)));
                                }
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
                    if stale {
                        return Ok(ControlFlow::Break(Preparation::Recheck(report)));
                    }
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
                    && saved.revision() == target.revision
                    && let (manifest, affected) = saved.trash_manifest(state.values())
                    && target.digest.as_ref() == Some(&manifest)
                    && affected.iter().all(|child| {
                        !remote.contains_key(child)
                            && state
                                .get(child)
                                .is_some_and(fingerprint::saved_trash_evidence)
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
                    && fingerprint::trash_revision(saved, &entry.item)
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
                if stale {
                    return Ok(ControlFlow::Break(Preparation::Recheck(report)));
                }
                // No probe contradicted the original Drive listing. This
                // is a fresh local scan, not another Drive observation.
                // The scan may already
                // contain another file version that the first batch lacked.
                // Keep all remaining operations as holds, without probing,
                // settling a prompt or dispatching anything on this account.
                protect_pending(&mut protected, &operation, &state);
                observation_only = true;
            }
            for id in prompts.into_iter().take_while(|_| !observation_only) {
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
                    returned_holds.push((hold.clone(), revision));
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
                    needs_reconciliation = true;
                    if reconcile {
                        journal
                            .returned(&account.id, saved, &saved.trash_manifest(state.values()).0)
                            .map_err(AppError::Storage)?;
                    }
                }
            }
        }
        Ok(ControlFlow::Continue(Recovered {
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
            protected,
            creation_echoes,
            pending_updates,
            returned_holds,
            held_moves,
            needs_reconciliation,
            observation_only,
        }))
    }
}
