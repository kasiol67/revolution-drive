//! Decide from the recovered facts before admitting any effects.
use super::*;
use recovery::Recovered;
impl<'a, A, C, D, F, S, T> SyncAccount<'a, A, C, D, F, S, T>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
    F: LocalFileSystem,
    S: SettingsRepository,
    T: SyncStateStore,
{
    pub(super) async fn assess(
        &self,
        account: &Account,
        options: &SyncOptions,
        settings: revolution_drive_domain::Settings,
        recovered: Recovered,
    ) -> Result<Preparation, AppError> {
        let Recovered {
            dir,
            mut report,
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
            mut protected,
            creation_echoes,
            pending_updates,
            mut returned_holds,
            held_moves,
            needs_reconciliation,
            observation_only,
        } = recovered;
        let policy = &settings.temporary;
        // The same missing files must reach the detector in every mode,
        // even on the first invocation of --restore-deletions.
        let missing = if options.deletions == Deletions::Restore && self.state.journal().is_none() {
            plan::MissingFiles::Restore
        } else {
            plan::MissingFiles::Trash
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
                if fresh != w.item {
                    return Err(AppError::Storage(crate::ports::PortError::isolation()));
                }
                version = current;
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
        let visible: HashMap<_, _> = state
            .iter()
            .filter(|(id, s)| !inactive.contains(*id) && !hidden.contains(&s.path))
            .map(|(id, s)| (id.clone(), s.clone()))
            .collect();
        // Keep the journal and timer bound to the saved revision. For
        // planning alone, reconcile timestamps in both directions. Equal
        // attributes can conceal an edit, and a touch can leave bytes
        // unchanged even when Drive deleted or renamed the file.
        let titles = self
            .state
            .journal()
            .map(|j| j.mirror_titles(&account.id))
            .transpose()
            .map_err(AppError::Storage)?
            .unwrap_or_default();
        let mut versions =
            observation::LocalVersions::new(&account.id, &titles, &state, &remote, bytes)?;
        let mut comparison = visible.clone();
        if self.state.journal().is_some() {
            let mut locations = HashMap::new();
            for (p, m) in local.iter().filter(|(_, m)| !m.is_dir && m.inode != 0) {
                locations
                    .entry(m.inode)
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some((p, m)));
            }
            for (id, s) in &mut comparison {
                if s.local_inode == 0
                    || s.kind == crate::ports::SyncedKind::Folder
                    || versions.bytes.contains_key(id)
                {
                    continue;
                }
                let Some((path, m)) = local
                    .get_key_value(&s.path)
                    .or_else(|| locations.get(&s.local_inode).copied().flatten())
                else {
                    continue;
                };
                if m.inode != s.local_inode || m.is_dir || m.size != s.local_size {
                    continue;
                }
                let prior = s.remote_md5.as_ref().filter(|v| !v.is_empty());
                // Never promote newly available evidence into the mapping.
                // Compare at the exact original coordinates only.
                let weak = prior.is_none();
                if weak
                    && (s.kind != crate::ports::SyncedKind::File
                        || path != &s.path
                        || !locations.get(&s.local_inode).is_some_and(Option::is_some))
                {
                    continue;
                }
                let file = dir.join(path);
                let actual = self.fs.md5_hex(&file).await.map_err(AppError::Storage)?;
                if self.fs.metadata(&file).map_err(AppError::Storage)?.as_ref() != Some(m) {
                    return Err(AppError::Storage(crate::ports::PortError::isolation()));
                }
                let Some(prior) = prior else {
                    if !reviewed.contains_key(id)
                        && let Some(w) = remote.get(id)
                        && w.selection == s.selection
                        && w.path == s.path
                    {
                        versions.compare_unchecksummed(s, w, &titles, &actual);
                    }
                    versions.verified(id, path, *m, actual);
                    continue;
                };
                if &actual != prior || versions.tracks(id) {
                    versions.verified(id, path, *m, actual.clone());
                }
                if &actual != prior {
                    versions.bytes.insert(id.clone(), plan::Bytes::Edited);
                } else if s.kind == crate::ports::SyncedKind::File
                    && !reviewed.contains_key(id)
                    && s.local_modified != m.modified
                    && locations.get(&s.local_inode).is_some_and(Option::is_some)
                    && remote
                        .get(id)
                        .is_none_or(|w| matches!(w.item.kind, ItemKind::File { .. }))
                {
                    // A touch alone creates no rename ambiguity. Keep the
                    // checked adoption at an intact path, so late edits are
                    // verified and any previous prompt can be retired.
                    if path == &s.path
                        && remote.get(id).is_some_and(|w| {
                            w.path == s.path && !fingerprint::remote_changed(s, &w.item)
                        })
                    {
                        versions.bytes.insert(id.clone(), plan::Bytes::Touched);
                    }
                    s.local_modified = m.modified;
                }
            }
        }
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
        // The planner may quarantine entire subtrees. Their visible file
        // changes remain evidence independently of executable steps.
        let listed = remote.clone();
        let visible_inventory = local.clone();
        let facts =
            history::ProviderFacts::classify(&listed, &comparison, &titles, &pending_updates);
        let mut plan = plan::plan(
            remote,
            &roots,
            local,
            &comparison,
            &is_selected,
            missing,
            (&held_moves, &versions.bytes, &facts.renamed),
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
                plan::op_item(op) != Some(&entry.id)
                    && plan::op_path(op, &plan.remote).as_ref() != Some(&entry.path)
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
        // Retained and excluded entries are outside the current selection.
        // Conflicts only withhold execution, not detection of visible changes.
        // A hidden sibling prevents a physical move only after counting
        // the visible members. Never hash the hidden file as a participant.
        defer_moves(&mut plan, retained, &state, &HashSet::new(), &[]);
        let mut byte_conflicts = Vec::new();
        let mut observation = if let Some(journal) = self.state.journal() {
            // A new name on both sides is safe to adopt only when both
            // copies match. Do this even if this account is surveyed only.
            for op in &mut plan.ops {
                let plan::Op::DownloadOrAdopt(id) = op else {
                    continue;
                };
                let item = &plan.remote[&*id];
                let path = plan.move_sources.get(id).map_or(&item.path, |s| &s.path);
                if let Some(meta) = inventory.get(path)
                    && !meta.is_dir
                    // A collision with an unresolved creation is not a
                    // byte adoption. Keep the two counting identities apart.
                    && ((reservations.contains(item) && !creation_echoes.contains(id))
                        || !fingerprint::same_content(self.fs, &item.item, &dir.join(path)).await?)
                {
                    *op = plan::Op::Keep {
                        owner: Some(id.clone()),
                        path: path.clone(),
                        reason: ConflictReason::LocalVersion,
                    };
                }
            }
            // DownloadOrAdopt survived only if the physical file also
            // matches the provider digest. Keep it quarantined until the
            // ordinary reconciliation path confirms the receipt by ID.
            plan.ops.retain(|op| {
                let plan::Op::DownloadOrAdopt(id) = op else {
                    return true;
                };
                let path = &plan.remote[id].path;
                !creation_echoes.contains(id)
                    || plan.move_sources.get(id).is_some_and(|s| s.path != *path)
                    || inventory.get(path).is_none_or(|m| m.is_dir)
                    || !self
                        .fs
                        .metadata(&dir.join(path))
                        .is_ok_and(|m| m.as_ref() == inventory.get(path))
            });
            let mut history = history::TitleHistory::new(
                &titles,
                &account.id,
                journal,
                &facts,
                visible.is_empty(),
            )?;
            let mut observed_plan = observation::observe(
                self.fs,
                (&dir, &visible_inventory),
                &plan,
                &state,
                &account.id,
                (&mut history, &mut versions),
                &reviewed,
            )
            .await?;
            versions.planned(&observed_plan.batch);
            byte_conflicts = observation::observe_held(
                self.fs,
                (&dir, &inventory, &visible_inventory),
                &plan,
                &visible,
                (&listed, &creation_echoes, &mut history, &mut versions),
                (&protected, &pending_updates),
                &mut observed_plan.batch,
            )
            .await?;
            versions.finish(&inactive, &mut observed_plan.batch, &state, &listed)?;
            history::Retention {
                reservations: &reservations,
                state: &state,
                inactive: &inactive,
                observed: &observed,
                listed: &listed,
                hidden: &hidden,
                inventory: &inventory,
                excluded_folders: &excluded_folders,
            }
            .retain(&mut observed_plan.batch.titles, titles);
            protection::detection_keys(&mut observed_plan.batch, &listed, &visible)?;
            // Reviewed decisions already bind both versions. Without
            // one, a newly proven byte conflict also holds parent moves.
            byte_conflicts
                .retain(|op| plan::op_item(op).is_none_or(|id| !reviewed.contains_key(id)));
            // Moving the whole directory can preserve a local edit whose
            // provider copy disappeared. This is safe only when the file
            // keeps its exact relative path and has no competing owner.
            let mut carried = HashSet::new();
            let mut blocked_swaps = HashSet::new();
            let removed = |op: &plan::Op| match op {
                plan::Op::RemoveLocal { id, .. }
                | plan::Op::Keep {
                    owner: Some(id),
                    reason: ConflictReason::RemoteDeletion,
                    ..
                } => Some(id.clone()),
                _ => None,
            };
            for op in byte_conflicts.iter().chain(&plan.ops) {
                let plan::Op::Keep {
                    owner: Some(id),
                    path,
                    reason: ConflictReason::RemoteDeletion,
                } = op
                else {
                    continue;
                };
                let Some(row) = state.get(id) else { continue };
                let path = plan
                    .move_sources
                    .get(id)
                    .filter(|s| s.scanned.is_some())
                    .map_or(path, |s| &s.path);
                let Some(meta) = inventory.get(path) else {
                    continue;
                };
                if observed.contains(id)
                    || row.kind != crate::ports::SyncedKind::File
                    || meta.is_dir
                    || meta.inode == 0
                    || meta.inode != row.local_inode
                    || inventory.values().filter(|m| m.inode == meta.inode).count() != 1
                    || state
                        .values()
                        .any(|s| s.id != *id && s.local_inode == meta.inode)
                    || !plan
                        .ops
                        .iter()
                        .any(|step| removed(step).as_ref() == Some(id))
                {
                    continue;
                }
                let mut parents = plan.ops.iter().filter_map(|step| {
                    let (folder, to, outgoing) = match step {
                        plan::Op::MoveLocal { id, from, to } if state[id].path == *from => {
                            (id, to, false)
                        }
                        plan::Op::MoveRemote { id, to } => (id, to, true),
                        _ => return None,
                    };
                    let root = &state[folder];
                    let suffix = row.path.strip_prefix(&root.path).ok()?;
                    if root.kind != crate::ports::SyncedKind::Folder
                        || root.selection != row.selection
                        || suffix.as_os_str().is_empty()
                    {
                        return None;
                    }
                    let after = to.join(suffix);
                    (path == if outgoing { &after } else { &row.path }).then_some((folder, after))
                });
                let Some((folder, after)) = parents.next() else {
                    continue;
                };
                // One verified prefix change cannot authorize a second
                // move from an intermediate name. Hold the entire connected
                // swap before any temporary step or dependent publication.
                let root = &state[folder];
                if plan.ops.iter().any(|step|matches!(step,
                    plan::Op::MoveLocal{id,from,to} if id==folder &&
                    (from!=&root.path || plan::is_aside(to) || state.values().any(|s|s.id!=*folder && s.path==*to))))
                {
                    blocked_swaps.insert(root.path.clone());
                    continue;
                }
                if parents.next().is_some()
                    || plan.ops.iter().any(|step| {
                        let key = plan::op_item(step);
                        key != Some(folder)
                            && removed(step).as_ref() != Some(id)
                            && (key == Some(id)
                                || plan::op_path(step, &plan.remote)
                                    .is_some_and(|p| p == row.path || p == after))
                    })
                {
                    continue;
                }
                let digest = self
                    .fs
                    .cleanup_digest(&dir.join(path))
                    .map_err(AppError::Storage)?;
                if protected.iter().any(|h| {
                    h.item.as_ref() == Some(id)
                        && (h.reason != "remote-deletion"
                            || h.inode != meta.inode
                            || h.digest.as_ref() != Some(&digest)
                            || h.path != *path && h.path != row.path)
                }) {
                    continue;
                }
                let revision = format!(
                    "inode={}:digest={digest}:carry:{}",
                    meta.inode,
                    row.revision()
                );
                let hold = crate::ports::ConflictHold {
                    item: Some(id.clone()),
                    path: path.clone(),
                    reason: "remote-deletion".into(),
                    inode: meta.inode,
                    digest: Some(digest),
                };
                // Persist before admission (including observation-only
                // passes). The journal authorizes only this prefix change.
                returned_holds.push((hold, revision));
                report.conflicts.retain(|c| {
                    c.reason != ConflictReason::RemoteDeletion
                        || c.path != dir.join(&row.path) && c.path != dir.join(path)
                });
                report.conflict(dir.join(path), ConflictReason::RemoteDeletion);
                protected.retain(|h| h.item.as_ref() != Some(id));
                carried.insert(id.clone());
            }
            if !blocked_swaps.is_empty() {
                defer_moves(&mut plan, blocked_swaps, &state, &hidden, &protected);
            }
            if !carried.is_empty() {
                plan.ops
                    .retain(|op| removed(op).is_none_or(|id| !carried.contains(&id)));
                for id in &carried {
                    if let Some(s) = plan.move_sources.get_mut(id) {
                        s.deleted_aliases.clear();
                    }
                }
                byte_conflicts
                    .retain(|op| plan::op_item(op).is_none_or(|id| !carried.contains(id)));
                for (s, op) in observed_plan
                    .batch
                    .steps
                    .iter_mut()
                    .zip(&observed_plan.operations)
                {
                    if matches!(op,plan::Op::RemoveLocal{id,..} if carried.contains(id)) {
                        s.protected = false;
                    }
                }
            }
            for op in &byte_conflicts {
                if let plan::Op::Keep {
                    owner: Some(id),
                    path,
                    ..
                } = op
                {
                    deferred.insert(path.clone());
                    deferred.extend(state.get(id).map(|row| row.path.clone()));
                    deferred.extend(plan.remote.get(id).map(|w| w.path.clone()));
                }
            }
            observed_plan
        } else {
            observation::Observation::empty(&account.id)
        };
        defer_moves(&mut plan, HashSet::new(), &state, &hidden, &protected);
        observation.batch.omitted = omitted;
        let deletion_scope = {
            use sha2::{Digest, Sha256};
            let mut versions = Vec::new();
            for (step, op) in observation
                .batch
                .steps
                .iter_mut()
                .zip(&observation.operations)
            {
                if matches!(op, plan::Op::Trash(_)) {
                    versions.push(step.version);
                    // The detector always receives the original deletion. The
                    // approved reconstruction itself must be create-only.
                    if matches!(
                        options.deletions,
                        Deletions::Restore | Deletions::RestoreBatch(_)
                    ) {
                        step.protected = false;
                    }
                }
            }
            versions.sort_unstable();
            let mut digest = Sha256::new();
            digest.update(account.id.as_str().as_bytes());
            for version in versions {
                digest.update(version);
            }
            digest.finalize().into()
        };
        // A missing tracked file with an independently edited Drive version
        // is a conflict. Preserve its counted observations, even though its
        // reconstruction and any parent moves must stop. A group Restore
        // answers only the missing, unchanged objects listed in the prompt.
        if self.state.journal().is_some() {
            for op in &plan.ops {
                if let plan::Op::DownloadMissing(id) = op
                    && let (Some(saved), Some(wanted)) = (state.get(id), plan.remote.get(id))
                    && saved.local_inode != 0
                    && saved.kind == crate::ports::SyncedKind::File
                    && !inventory.contains_key(&saved.path)
                    && fingerprint::remote_changed(saved, &wanted.item)
                {
                    deferred.extend([saved.path.clone(), wanted.path.clone()]);
                    byte_conflicts.push(plan::Op::Keep {
                        owner: Some(id.clone()),
                        path: saved.path.clone(),
                        reason: ConflictReason::LocalVersion,
                    });
                }
            }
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
            if let Some(target) = plan::op_path(op, &plan.remote) {
                deferred.insert(target.clone());
                if let Some(saved) = plan::op_item(op).and_then(|id| state.get(id)) {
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
        if !disputed.is_empty() || !byte_conflicts.is_empty() {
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
                        owner: state
                            .values()
                            .find(|row| row.path == path)
                            .map(|row| row.id.clone()),
                        path,
                        reason,
                    }
                })
                .collect();
            defer_moves(&mut plan, deferred, &state, &hidden, &protected);
            plan.ops.extend(conflicts);
        }
        plan.ops.extend(byte_conflicts);
        let result = if observation_only {
            Preparation::Observed
        } else {
            Preparation::Ready
        };
        Ok(result(Box::new(Prepared {
            missing_root,
            returned_holds,
            provider,
            deletion_scope,
            reconcile: snapshot.filter(|_| needs_reconciliation),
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
        })))
    }
}
