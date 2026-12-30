//! Attribute executable steps and observations withheld by conflicts to
//! the same scanned objects, with no authority to execute either.
use super::*;
use crate::ports::{LocalMetadata, PortError, SyncedKind};
use conflicts::copy_intent;
use delay::{mirror_version, normalized};
use fingerprint::{shortcut_digest, shortcut_refresh};
use history::{TitleHistory, destination_name, initial_member, previous_echo};
use plan::{Op, op_item, op_path, replace_prefix};
use protection::extension_key;
use remote::{Wanted, provider_descendants};
use revolution_drive_domain::DriveItem;
use std::path::Path;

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
            .map(|s| wanted.map_or_else(|| s.to_owned(), |w| destination_name(&path, w, saved)))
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

pub(super) struct Observation {
    pub batch: crate::mass_changes::MirrorBatch,
    pub operations: Vec<Op>,
    pub move_bytes: HashMap<(u64, u64), String>,
}
impl Observation {
    pub fn empty(owner: &revolution_drive_domain::AccountId) -> Self {
        Self {
            batch: crate::mass_changes::MirrorBatch {
                titles: Default::default(),
                omitted: Default::default(),
                // Surveying even a requested account cannot consume a wake.
                // Claim it only when the validated batch reaches dispatch.
                deferred: None,
                owner: owner.clone(),
                files: Vec::new(),
                steps: Vec::new(),
            },
            operations: Vec::new(),
            move_bytes: HashMap::new(),
        }
    }
}

/// Observe the complete available Mirror batch before the independent deletion prompt.
pub(super) async fn observe(
    fs: &impl LocalFileSystem,
    (dir, inventory): (&Path, &BTreeMap<PathBuf, LocalMetadata>),
    plan: &super::plan::Plan,
    state: &HashMap<DriveItemId, SyncedItem>,
    account: &revolution_drive_domain::AccountId,
    (history, versions): (&mut TitleHistory<'_>, &mut LocalVersions),
    reviewed: &HashMap<DriveItemId, crate::ports::Reviewed>,
) -> Result<Observation, AppError> {
    let initial = state.is_empty() && history.initial;
    let binary = history.observed;
    let journal = history.journal;
    let mut observation = Observation::empty(account);
    let mut starts = Vec::new();
    use crate::ports::{Change, MassFile};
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
        if let Op::UploadUpdate { id, .. } = op
            && let Some(w) = plan.remote.get(id)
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
            let path = dir.join(&scanned);
            if let Some(meta) = fs.metadata(&path).map_err(AppError::Storage)?
                && !meta.is_dir
                && meta.size == *size
                && fs.md5_hex(&path).await.map_err(AppError::Storage)? == *digest
                && fs.metadata(&path).map_err(AppError::Storage)? == Some(meta)
            {
                if versions.tracks(id) && inventory.get(&scanned) == Some(&meta) {
                    versions.verified(id, &scanned, meta, digest.clone());
                }
                // Equality exempts this scan from a transfer, but the
                // digest still guards against a later same-metadata edit.
                observation
                    .move_bytes
                    .insert((meta.device, meta.inode), digest.clone());
                continue;
            }
        }
        if let Op::DownloadOrAdopt(id) = op
            && let Some(w) = plan.remote.get(id)
            && let ItemKind::File {
                md5: Some(digest), ..
            } = &w.item.kind
            && let Some(meta) =
                inventory.get(plan.move_sources.get(id).map_or(&w.path, |s| &s.path))
            && !meta.is_dir
        {
            observation
                .move_bytes
                .insert((meta.device, meta.inode), digest.clone());
        }
        let wanted = op_item(op).and_then(|id| plan.remote.get(id));
        let planned = std::sync::Arc::new(describe(op, saved, wanted, plan, dir, fs, &local_moves));
        if !matches!(
            op,
            Op::Keep { .. }
                | Op::Forget(_)
                | Op::Record(..)
                | Op::MakeLocalDir(_)
                | Op::MakeRemoteDir { .. }
        ) {
            starts.push((changes.len(), planned.clone()));
            observation.operations.push(op.clone());
        }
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
                if wanted.is_some_and(|w| {
                    initial_member(initial, binary, w) || previous_echo(binary, w).is_some()
                }) {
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
                let replacement = (!missing
                    && !rebuilt
                    && (prior.kind != SyncedKind::GoogleDoc || reviewed.contains_key(id)))
                    || history.provider_replacement(wanted, prior)?;

                // Different Drive titles can have the very same local name.
                // A download can therefore include a rename as well as a
                // replacement, even without a separate local move operation.
                // Rebuilt shortcuts already contributed their original title.
                let relocated =
                    missing && (prior.path != wanted.path || history.facts.renamed.contains(id));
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
                let w = plan.remote.get(id).ok_or_else(invalid)?;
                Change::provider_movement(&w.item.name, &destination_name(to, w, saved))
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
                    && super::fingerprint::remote_changed(prior, &wanted.item)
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
    for (i, (start, draft)) in starts.iter().enumerate() {
        let end = starts.get(i + 1).map_or(changes.len(), |s| s.0);
        let op = &observation.operations[i];
        let step = changes[*start..end]
            .first()
            .and_then(|(file, _)| file.plan.as_deref())
            .unwrap_or(draft);
        let protected = match op {
            Op::DownloadOrAdopt(_) => false,
            Op::UploadNew { .. } => changes[*start..end]
                .iter()
                .any(|(_, kind)| *kind == Change::Move),
            // Rebuilding an unchanged missing copy is a create-only operation.
            Op::DownloadMissing(_) => changes[*start..end]
                .iter()
                .any(|(_, kind)| *kind != Change::Addition),
            Op::Download(id) => state.contains_key(id),
            _ => true,
        };
        if !protected && end == *start {
            // Initial inventory and byte adoption never replace an existing
            // object. A target that becomes occupied is refused at dispatch.
            observation
                .batch
                .steps
                .push(crate::mass_changes::MirrorStep {
                    subject: None,
                    version: [0; 32],
                    protected,
                    members: *start..end,
                });
            continue;
        }
        let local = delay::LocalVersion::read(fs, dir, op, step, &mut observation.move_bytes)?;
        let mut version = mirror_version(&local, op, step, plan, state, reviewed);
        if matches!(
            op,
            Op::MoveLocal { .. } | Op::MoveRemote { .. } | Op::Trash(_)
        ) {
            // Newly adopted members can have no saved mapping. Include
            // their physical participation separately from provider time.
            use sha2::{Digest, Sha256};
            let mut rows = changes[*start..end]
                .iter()
                .map(|(f, c)| (&f.namespace, &f.identity, *c as u8))
                .collect::<Vec<_>>();
            rows.sort_unstable();
            let mut key = Sha256::new();
            key.update(version);
            key.update(format!("{rows:?}"));
            // Empty directories and adopted identities are absent from
            // the file counters, but travel with the physical source.
            if let Op::MoveLocal { .. } | Op::MoveRemote { .. } = op {
                let root = match op {
                    Op::MoveRemote { to, .. } => to.as_path(),
                    _ => Path::new(&step.from),
                };
                for (path, m) in inventory
                    .range(root.to_owned()..)
                    .take_while(|(path, _)| path.starts_with(root))
                {
                    key.update(format!("{:?}", (path, m.device, m.inode, m.is_dir)));
                    if path != root && !m.is_dir {
                        let digest = fs
                            .cleanup_digest(&dir.join(path))
                            .map_err(AppError::Storage)?;
                        key.update(&digest);
                        observation.move_bytes.insert((m.device, m.inode), digest);
                    }
                }
            }
            version = key.finalize().into();
        }
        observation
            .batch
            .steps
            .push(crate::mass_changes::MirrorStep {
                subject: match op {
                    Op::UploadNew { selection, .. } => Some(selection.to_string()),
                    _ => op_item(op).map(ToString::to_string),
                },
                version,
                protected,
                members: *start..end,
            });
    }
    // A reviewed sibling is known before any displacement or transfer.
    for (id, decision) in reviewed.iter().filter(|(_, r)| r.effect == "both") {
        let row = plan.remote.get(id).ok_or_else(invalid)?;
        let digest = fs
            .cleanup_digest(&dir.join(&row.path))
            .map_err(AppError::Storage)?;
        let publication = copy_intent(account, row, decision, &digest);
        if journal
            .review_copy_confirmed(&publication)
            .map_err(AppError::Storage)?
        {
            continue;
        }
        let mut file =
            MassFile::copy(&row.drive, id, &decision.evidence).map_err(AppError::Storage)?;
        file.plan = Some(std::sync::Arc::new(
            crate::mass_changes::PlannedChange::intent(&publication),
        ));
        use sha2::{Digest, Sha256};
        let version = Sha256::digest(format!("{publication:?}")).into();
        observation
            .batch
            .steps
            .push(crate::mass_changes::MirrorStep {
                subject: Some(id.to_string()),
                version,
                protected: false,
                members: changes.len()..changes.len() + 1,
            });
        changes.push((file, Change::Addition));
    }
    observation.batch.files = changes;
    Ok(observation)
}

/// A conflict can also contain a new file without a mapping. A physical
/// inode already attributed to a saved member remains that same member.
fn held_additions(
    fs: &impl LocalFileSystem,
    (dir, local): (&Path, &BTreeMap<PathBuf, LocalMetadata>),
    plan: &super::plan::Plan,
    state: &HashMap<DriveItemId, SyncedItem>,
    (listed, echoes): (&BTreeMap<DriveItemId, Wanted>, &HashSet<DriveItemId>),
    (initial, binary): (bool, &crate::mass_changes::MirrorTitles),
    batch: &mut crate::mass_changes::MirrorBatch,
) -> Result<(), AppError> {
    use crate::ports::{Change, MassFile};
    use sha2::{Digest, Sha256};
    let mut append = |subject: &DriveItemId,
                      mut file: MassFile,
                      incoming: bool,
                      path: &Path,
                      source: String,
                      item: Option<String>,
                      local_parent: Option<(u64, u64)>| {
        let path = path.to_string_lossy().into_owned();
        let version = Sha256::digest(format!(
            "held-add/{:?}/{:?}/{:?}/{local_parent:?}/{incoming}/{path:?}/{source:?}",
            file.drive, file.identity, file.folder
        ))
        .into();
        let step = crate::mass_changes::PlannedChange {
            action: "held".into(),
            incoming,
            item,
            parent: file.folder.clone(),
            from: path.clone(),
            to: path,
            source,
            target: "unmapped".into(),
            name: None,
            local_parent,
            local_source: None,
            origin: None,
            members: None,
            manifest: None,
            complete: true,
        }
        .with_members(&[(file.clone(), Change::Addition)]);
        file.plan = Some(std::sync::Arc::new(step));
        let start = batch.files.len();
        batch.files.push((file, Change::Addition));
        batch.steps.push(crate::mass_changes::MirrorStep {
            subject: Some(subject.to_string()),
            version,
            protected: false,
            members: start..start + 1,
        });
    };
    let mut paths = HashSet::new();
    for op in &plan.ops {
        if let Op::Keep { owner, path, .. } = op {
            let physical = owner
                .as_ref()
                .and_then(|id| plan.move_sources.get(id))
                .filter(|s| s.scanned.is_some())
                .map_or(path, |s| &s.path);
            paths.insert(physical);
        }
    }
    for (id, w) in listed {
        if w.item.kind == ItemKind::Folder
            || initial_member(initial, binary, w)
            || previous_echo(binary, w).is_some()
            || state.contains_key(id)
            || echoes.contains(id)
            || plan.remote.contains_key(id)
                && !paths.contains(
                    plan.move_sources
                        .get(id)
                        .map_or(&w.path, |source| &source.path),
                )
        {
            continue;
        }
        let mut file = MassFile::item(&w.drive, id).map_err(AppError::Storage)?;
        file.provider = Some((
            w.path.to_string_lossy().into_owned(),
            provider_version(&w.item),
        ));
        file.folder = w.item.parents.first().map(ToString::to_string);
        append(
            id,
            file,
            true,
            &w.path,
            provider_version(&normalized(w.clone()).item),
            Some(id.to_string()),
            None,
        );
    }
    // A mapped destination is reserved even when there is no Keep
    // step. Inspect its actual occupant before admitting siblings. Undo
    // only the parent projection, never the incoming file rename. A
    // displaced original can also leave a new file at its old name.
    // Do this after counting Drive additions so that a verified adoption
    // of an unmapped file still counts once.
    for (id, row) in state {
        let source = plan.move_sources.get(id);
        let mapped = source.and_then(|s| s.mapped.as_ref()).unwrap_or(&row.path);
        let target = source
            .map(|s| &s.target)
            .or_else(|| listed.get(id).map(|w| &w.path));
        for path in std::iter::once(mapped).chain(target) {
            if local.get(path).is_some_and(|m| {
                !m.is_dir && (row.kind == SyncedKind::Folder || m.inode != row.local_inode)
            }) {
                paths.insert(path);
            }
        }
    }
    if paths.is_empty() {
        return Ok(());
    }
    // If the original is still present under a different name, a new
    // unowned occupant is a separate file. Otherwise an editor's atomic
    // replacement remains one logical item at the mapped path.
    let present: HashSet<_> = local
        .values()
        .filter(|m| !m.is_dir && m.inode != 0)
        .map(|m| m.inode)
        .collect();
    let known: HashSet<_> = state
        .values()
        .filter(|s| s.kind != SyncedKind::Folder && !present.contains(&s.local_inode))
        .map(|s| {
            plan.move_sources
                .get(&s.id)
                .and_then(|source| source.mapped.as_ref())
                .unwrap_or(&s.path)
        })
        .collect();
    let inodes: HashSet<_> = state
        .values()
        .filter(|s| s.kind != SyncedKind::Folder)
        .map(|s| s.local_inode)
        .collect();
    let folders: HashMap<_, _> = listed
        .values()
        .filter(|w| w.item.kind == ItemKind::Folder)
        .map(|w| (w.path.as_path(), w))
        .collect();
    for path in paths {
        let Some(meta) = local.get(path) else {
            continue;
        };
        if meta.is_dir
            || known.contains(path)
            || inodes.contains(&meta.inode)
            || echoes
                .iter()
                .any(|id| listed.get(id).is_some_and(|w| w.path == *path))
        {
            continue;
        }
        let Some(folder) = path.ancestors().skip(1).find_map(|p| folders.get(p)) else {
            continue;
        };
        let mut file =
            MassFile::local(&folder.drive, meta.device, meta.inode).map_err(AppError::Storage)?;
        // The nearest listed ancestor identifies the drive, not
        // necessarily the directory that directly contains this file.
        let mut native = None;
        if let Some(parent) = path.parent()
            && let Some(m) = local.get(parent).filter(|m| m.is_dir && m.inode != 0)
        {
            let mut candidates = state.values().filter(|s| {
                s.kind == SyncedKind::Folder
                    && s.local_inode == m.inode
                    && (s.path == parent
                        || plan
                            .remote
                            .get(&s.id)
                            .is_some_and(|w| w.drive == folder.drive && w.path == parent))
            });
            if let Some(saved) = candidates.next()
                && candidates.next().is_none()
            {
                file.folder = Some(saved.id.to_string());
            } else {
                native = Some((m.device, m.inode));
            }
        }
        let hash = fs
            .cleanup_digest(&dir.join(path))
            .map_err(AppError::Storage)?;
        append(&folder.selection, file, false, path, hash, None, native);
    }
    Ok(())
}

fn file_checksum(size: u64, digest: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(format!("file/{size}/{digest}")).into()
}

fn pending_bytes(
    kind: &ItemKind,
    modified: std::time::SystemTime,
    prior: Option<crate::mass_changes::PendingContent>,
) -> crate::mass_changes::PendingContent {
    use sha2::{Digest, Sha256};
    let hash = |value: String| -> [u8; 32] { Sha256::digest(value).into() };
    match kind {
        ItemKind::File { size, md5 } => {
            let fallback = hash(format!("file/{size}/{modified:?}"));
            let checksum = md5
                .as_ref()
                .filter(|v| !v.is_empty())
                .map(|v| file_checksum(*size, v))
                .or_else(|| {
                    prior
                        .filter(|(_, old)| *old == fallback)
                        .and_then(|(v, _)| v)
                });
            (checksum, fallback)
        }
        // Exclude the title from generated shortcut content.
        kind => (None, hash(format!("{kind:?}/{modified:?}"))),
    }
}

/// A second survey of an addition can prove a change before either
/// endpoint has a mapping. These observations never alter executable
/// steps, consume deadlines or authorize a transfer.
fn observe_transition(
    batch: &mut crate::mass_changes::MirrorBatch,
    subject: String,
    file: crate::ports::MassFile,
    proof: crate::mass_changes::PlannedChange,
    changes: Vec<crate::ports::Change>,
) {
    use crate::ports::Change;
    use sha2::{Digest, Sha256};
    let version = Sha256::digest(format!(
        "unpaired/{}/{changes:?}/{:?}/{:?}/{:?}",
        file.tag(&batch.owner),
        proof.from,
        proof.source,
        proof.name
    ))
    .into();
    let start = batch.files.len();
    let mut rows = Vec::new();
    for change in changes {
        let mut evidence = file.clone();
        if change == Change::Extension && !proof.incoming {
            evidence.material = proof.name.as_deref().map(extension_key);
        }
        if change == Change::Move && proof.incoming {
            evidence.material = Some(Sha256::digest(proof.source.as_bytes()).into());
        }
        rows.push((evidence, change));
    }
    let step = std::sync::Arc::new(proof.with_members(&rows));
    for (file, _) in &mut rows {
        file.plan = Some(step.clone());
    }
    batch.files.extend(rows);
    batch.steps.push(crate::mass_changes::MirrorStep {
        subject: Some(subject),
        version,
        protected: false,
        members: start..batch.files.len(),
    });
}

// A missing provider item can still have a mapped local file.
// Its selected root supplies the drive only, never the item's identity.
fn mapped_scope<'a>(
    listed: &'a BTreeMap<DriveItemId, Wanted>,
    saved: &SyncedItem,
) -> Option<&'a Wanted> {
    listed
        .get(&saved.id)
        .or_else(|| listed.get(&saved.selection))
}

// Only for retaining old markers when neither coordinate is listed.
// Multiple historical drives for one ID give no unambiguous scope.
fn prior_drives(previous: &crate::mass_changes::MirrorTitles) -> HashMap<&str, Option<&str>> {
    let mut drives = HashMap::new();
    for (drive, id) in previous.provider.keys() {
        drives
            .entry(id.as_str())
            .and_modify(|d| *d = None)
            .or_insert(Some(drive.as_str()));
    }
    drives
}

/// Physical evidence is valid only for this survey. The persisted marker
/// is scoped to the confirmed bytes, independently of the current path.
pub(super) struct LocalVersions {
    pub(super) bytes: HashMap<DriveItemId, plan::Bytes>,
    initial: HashMap<String, crate::mass_changes::LocalTitle>,
    checked: HashMap<DriveItemId, (PathBuf, LocalMetadata, String)>,
    retained: HashMap<DriveItemId, (String, crate::mass_changes::LocalTitle)>,
}

impl LocalVersions {
    pub(super) fn new(
        owner: &revolution_drive_domain::AccountId,
        previous: &crate::mass_changes::MirrorTitles,
        state: &HashMap<DriveItemId, SyncedItem>,
        listed: &BTreeMap<DriveItemId, Wanted>,
        bytes: HashMap<DriveItemId, plan::Bytes>,
    ) -> Result<Self, AppError> {
        let mut retained = HashMap::new();
        let mut initial = HashMap::new();
        // Keep only deviations that still have the original content base.
        // Never open a hidden path to decide whether to retain a marker.
        if previous.local.keys().any(|key| key.starts_with("mapped:")) {
            let mut hidden = None;
            for (id, s) in state {
                if s.kind == SyncedKind::Folder || s.local_inode == 0 {
                    continue;
                }
                let drive = mapped_scope(listed, s)
                    .map(|w| w.drive.as_str())
                    .or_else(|| {
                        let drives = hidden.get_or_insert_with(|| prior_drives(previous));
                        drives
                            .get(id.as_str())
                            .or_else(|| drives.get(s.selection.as_str()))
                            .copied()
                            .flatten()
                    });
                let Some(drive) = drive else { continue };
                let key = Self::key(owner, drive, s)?;
                let Some(old) = previous.local.get(&key) else {
                    continue;
                };
                if s.remote_md5.is_none() {
                    let first = Self::initial_key(&key);
                    if let Some(record) = previous.local.get(&first) {
                        initial.insert(first, record.clone());
                    }
                }
                retained.insert(id.clone(), (key, old.clone()));
            }
        }
        Ok(Self {
            bytes,
            initial,
            checked: HashMap::new(),
            retained,
        })
    }

    fn initial_key(key: &str) -> String {
        format!("{key}:initial")
    }

    // A weak mapping cannot authorize an overwrite. Use the same
    // comparison for planning and attribution, including a checksum gap
    // at the exact size and time of an already observed version.
    pub(super) fn compare_unchecksummed(
        &mut self,
        s: &SyncedItem,
        w: &Wanted,
        titles: &crate::mass_changes::MirrorTitles,
        actual: &str,
    ) {
        let ItemKind::File { size, md5 } = &w.item.kind else {
            return;
        };
        let prior = titles
            .provider
            .get(&(w.drive.clone(), s.id.to_string()))
            .and_then(|row| row.pending);
        let now = pending_bytes(&w.item.kind, w.item.modified, prior);
        let Some(observed) = now.0 else { return };
        let agrees = |digest: &str| {
            *size == s.local_size
                && match md5.as_deref().filter(|v| !v.is_empty()) {
                    Some(hash) => hash == digest,
                    None => file_checksum(*size, digest) == observed,
                }
        };
        let outcome = if agrees(actual) {
            plan::Bytes::Matched
        } else {
            // A prior physical observation can explain the entire
            // difference when only local bytes demonstrably changed.
            let provider_changed = match prior {
                Some(old) => content_changed(old, now),
                None => {
                    w.item.modified != s.remote_modified
                        || !self.retained.get(&s.id).is_some_and(|(key, old)| {
                            let before = self.initial.get(&Self::initial_key(key)).unwrap_or(old);
                            before.path == s.path.to_string_lossy()
                                && before.selection == s.selection.as_str()
                                && agrees(&before.digest)
                        })
                }
            };
            plan::Bytes::Diverged { provider_changed }
        };
        self.bytes.insert(s.id.clone(), outcome);
    }

    fn matched(&self, id: &DriveItemId) -> bool {
        self.bytes.get(id) == Some(&plan::Bytes::Matched)
    }

    pub(super) fn tracks(&self, id: &DriveItemId) -> bool {
        self.retained.contains_key(id)
    }

    pub(super) fn verified(
        &mut self,
        id: &DriveItemId,
        path: &Path,
        meta: LocalMetadata,
        digest: String,
    ) {
        self.checked
            .insert(id.clone(), (path.to_owned(), meta, digest));
    }

    pub(super) fn key(
        owner: &revolution_drive_domain::AccountId,
        drive: &str,
        s: &SyncedItem,
    ) -> Result<String, AppError> {
        use sha2::{Digest, Sha256};
        let file = crate::ports::MassFile::item(drive, &s.id).map_err(AppError::Storage)?;
        let mut key = Sha256::new().chain_update(file.tag(owner));
        if s.remote_md5.as_deref().is_none_or(str::is_empty) {
            key.update(s.local_inode.to_be_bytes());
        }
        let key = key
            .chain_update(s.local_size.to_be_bytes())
            .chain_update(s.remote_md5.as_deref().unwrap_or_default())
            .finalize();
        Ok(format!("mapped:{key:x}"))
    }

    pub(super) fn planned(&mut self, batch: &crate::mass_changes::MirrorBatch) {
        use crate::ports::Change;
        // Include physical reads for planned replacements,
        // including changes in size. Held observations may supersede them.
        for (file, kind) in &batch.files {
            if *kind == Change::Replacement
                && file.namespace == "item"
                && let Some(step) = file.plan.as_deref()
                && !step.incoming
                && step.item.as_deref() == Some(&file.identity)
                && let Some((meta, digest)) = &step.local_source
            {
                self.verified(
                    &DriveItemId::new(file.identity.clone()),
                    Path::new(&step.from),
                    *meta,
                    digest.clone(),
                );
            }
        }
    }
    // Retain deviations from a known digest. Without a confirmed
    // digest, compare each physical observation with its predecessor.
    // These records cannot prove ownership or authorize a transfer.
    pub(super) fn finish(
        self,
        inactive: &HashSet<DriveItemId>,
        batch: &mut crate::mass_changes::MirrorBatch,
        state: &HashMap<DriveItemId, SyncedItem>,
        listed: &BTreeMap<DriveItemId, Wanted>,
    ) -> Result<(), AppError> {
        use crate::mass_changes::LocalTitle;
        for (id, (key, mut title)) in self.retained {
            // A visible absence retires the old age. Only suppression
            // can carry it forward without a new physical check.
            if !inactive.contains(&id) {
                title.replacement_age = None;
            }
            batch.titles.local.insert(key, title);
        }
        batch.titles.local.extend(self.initial);
        for (id, (path, meta, digest)) in self.checked {
            let Some(s) = state
                .get(&id)
                .filter(|s| s.kind != SyncedKind::Folder && s.local_inode != 0)
            else {
                continue;
            };
            let Some(w) = mapped_scope(listed, s) else {
                continue;
            };
            let base = s.remote_md5.as_ref().filter(|d| !d.is_empty());
            let key = Self::key(&batch.owner, &w.drive, s)?;
            if base.is_none() {
                let first = Self::initial_key(&key);
                let awaiting = batch
                    .titles
                    .provider
                    .get(&(w.drive.clone(), id.to_string()))
                    .is_none_or(|row| row.pending.is_none());
                if !awaiting {
                    batch.titles.local.remove(&first);
                }
                if let Some(old) = batch
                    .titles
                    .local
                    .get(&key)
                    .filter(|old| old.digest != digest)
                    .cloned()
                {
                    content_return(
                        batch,
                        w,
                        s,
                        old.digest.clone(),
                        Some((path.clone(), meta, digest.clone())),
                    )?;
                    // A later first checksum may explain an edit already
                    // counted on disk. Keep at most one pre-edit reading
                    // until a provider observation supersedes it.
                    if awaiting {
                        batch.titles.local.entry(first).or_insert(LocalTitle {
                            replacement_age: None,
                            ..old
                        });
                    }
                }
            }
            if s.local_size != meta.size || base != Some(&digest) {
                batch.titles.local.insert(
                    key,
                    LocalTitle {
                        replacement_age: None,
                        adoption: None,
                        ancestors: Vec::new(),
                        selection: s.selection.to_string(),
                        path: path.to_string_lossy().into_owned(),
                        digest,
                    },
                );
            } else if let Some(old) = batch.titles.local.remove(&key) {
                content_return(batch, w, s, old.digest, Some((path, meta, digest)))?;
            }
        }
        Ok(())
    }
}

/// A verified return has no transfer step when the sides agree. It still
/// contributes to protection on this scan, with no executable deadline.
fn content_return(
    batch: &mut crate::mass_changes::MirrorBatch,
    w: &Wanted,
    s: &SyncedItem,
    previous: String,
    local: Option<(PathBuf, LocalMetadata, String)>,
) -> Result<(), AppError> {
    use crate::ports::{Change, MassFile};
    let id = &s.id;
    let mut file = MassFile::item(&w.drive, id).map_err(AppError::Storage)?;
    file.member = Some((s.path.to_string_lossy().into_owned(), s.revision()));
    // A selected root can identify the drive of a missing file,
    // but it cannot supply a title or a provider version for that file.
    let provider = (&w.item.id == id).then_some(w);
    file.folder = provider
        .and_then(|w| w.item.parents.first())
        .map(ToString::to_string);
    file.provider = provider.map(|w| {
        (
            w.path.to_string_lossy().into_owned(),
            provider_version(&w.item),
        )
    });
    let (path, source, local_source) = match local {
        None => (w.path.clone(), provider_version(&w.item), None),
        Some((path, m, digest)) => (path, format!("{m:?}/{digest}"), Some((m, digest))),
    };
    let proof = crate::mass_changes::PlannedChange {
        action: "held".into(),
        incoming: local_source.is_none(),
        item: Some(id.to_string()),
        parent: file.folder.clone(),
        from: path.to_string_lossy().into_owned(),
        to: path.to_string_lossy().into_owned(),
        source,
        target: previous,
        name: provider.map(|w| w.item.name.clone()),
        local_parent: None,
        local_source,
        origin: None,
        members: None,
        manifest: None,
        complete: true,
    };
    observe_transition(
        batch,
        id.to_string(),
        file,
        proof,
        vec![Change::Replacement],
    );
    Ok(())
}

fn mapped_provider(
    batch: &mut crate::mass_changes::MirrorBatch,
    w: &Wanted,
    s: &SyncedItem,
    history: &mut TitleHistory<'_>,
    matched: bool,
) -> Result<Option<crate::mass_changes::PendingContent>, AppError> {
    let old = history.prior(&w.drive, s).and_then(|row| row.pending);
    let content = match (s.kind, &w.item.kind) {
        (SyncedKind::File, ItemKind::File { .. }) => {
            if old.is_none() && !fingerprint::remote_changed(s, &w.item) {
                return Ok(None);
            }
            let base = saved_bytes(s);
            let content = pending_bytes(&w.item.kind, w.item.modified, old.or(Some(base)));
            // A weak match cannot prove a return or retire an observation.
            if content.1 == base.1 && content.0.is_none() {
                return Ok(old);
            }
            // Later strong versions remain comparable even at the saved time.
            if !matched && (base.0.is_none() || content_changed(base, content)) {
                return Ok(Some(content));
            }
            content
        }
        (SyncedKind::GoogleDoc, ItemKind::GoogleDoc { .. }) => {
            // A title can regenerate the HTML without replacing its target.
            // Compare the target independently and persist only its hash.
            if old.is_none() && shortcut_refresh(s, &w.item).is_none() {
                return Ok(None);
            }
            let content = pending_bytes(&w.item.kind, w.item.modified, old);
            if history.provider_replacement(w, s)? {
                return Ok(Some(content));
            }
            content
        }
        _ => return Ok(None),
    };
    if let Some(prior) = old
        && content_changed(prior, content)
    {
        content_return(batch, w, s, format!("{prior:?}"), None)?;
    }
    // The newly acquired digest is still needed on the next survey.
    Ok(matched.then_some(content))
}

fn saved_bytes(s: &SyncedItem) -> crate::mass_changes::PendingContent {
    pending_bytes(
        &ItemKind::File {
            size: s.local_size,
            md5: s.remote_md5.clone(),
        },
        s.remote_modified,
        None,
    )
}

fn content_changed(
    prior: crate::mass_changes::PendingContent,
    content: crate::mass_changes::PendingContent,
) -> bool {
    match (prior.0, content.0) {
        (Some(a), Some(b)) => a != b,
        _ => prior.1 != content.1,
    }
}

/// A retained row can prove what Drive last contained even though
/// deselection revoked its local binding. Never use that proof to adopt.
fn unpaired_provider(
    history: &mut TitleHistory<'_>,
    batch: &mut crate::mass_changes::MirrorBatch,
    w: &Wanted,
    saved: Option<&SyncedItem>,
    ancestors: &[&Wanted],
) -> Result<crate::mass_changes::PendingContent, AppError> {
    use crate::ports::{Change, MassFile};
    let id = &w.item.id;
    let old = history
        .observed
        .provider
        .get(&(w.drive.clone(), id.to_string()));
    let observed = old.and_then(|row| row.pending);
    let baseline = observed.or_else(|| {
        let s = saved.filter(|s| s.kind == SyncedKind::File)?;
        Some(saved_bytes(s))
    });
    let content = pending_bytes(&w.item.kind, w.item.modified, baseline);
    let mut changes: Vec<_> = history.facts.change(id).movement().into_iter().collect();
    let replaced = if let Some(prior) = baseline {
        content_changed(prior, content)
    } else if let Some(s) = saved {
        history.provider_replacement(w, s)?
    } else {
        false
    };
    if replaced {
        changes.push(Change::Replacement);
    }
    let mut source = provider_version(&w.item);
    if old.is_some() && !ancestors.is_empty() {
        if !changes.contains(&Change::Move) {
            changes.push(Change::Move);
        }
        for folder in ancestors {
            source.push_str(&format!(
                "/ancestor/{}/{}",
                folder.item.id,
                provider_version(&folder.item)
            ));
        }
    }
    if changes.is_empty() {
        return Ok(content);
    }
    let name = old
        .and_then(|row| row.names.first())
        .map_or("", |(_, raw)| raw.as_str());
    let target = match baseline {
        Some(digest) => format!("unmapped/{name:?}/{digest:?}"),
        None => format!("retained/{name:?}"),
    };
    let mut file = MassFile::item(&w.drive, id).map_err(AppError::Storage)?;
    file.provider = Some((w.path.to_string_lossy().into_owned(), source.clone()));
    file.folder = w.item.parents.first().map(ToString::to_string);
    let proof = crate::mass_changes::PlannedChange {
        action: "held".into(),
        incoming: true,
        item: Some(id.to_string()),
        parent: file.folder.clone(),
        from: w.path.to_string_lossy().into_owned(),
        to: w.path.to_string_lossy().into_owned(),
        source,
        target,
        name: Some(w.item.name.clone()),
        local_parent: None,
        local_source: None,
        origin: None,
        members: None,
        manifest: None,
        complete: true,
    };
    observe_transition(batch, id.to_string(), file, proof, changes);
    Ok(content)
}

fn unpaired_local(
    fs: &impl LocalFileSystem,
    plan: &super::plan::Plan,
    (dir, local, visible): (
        &Path,
        &BTreeMap<PathBuf, LocalMetadata>,
        &BTreeMap<PathBuf, LocalMetadata>,
    ),
    batch: &mut crate::mass_changes::MirrorBatch,
    previous: &crate::mass_changes::MirrorTitles,
    listed: &BTreeMap<DriveItemId, Wanted>,
    state: &HashMap<DriveItemId, SyncedItem>,
) -> Result<(), AppError> {
    use crate::ports::{Change, MassFile};
    let mut additions = HashMap::new();
    let mut adoptions = HashMap::new();
    for op in &plan.ops {
        if let Op::DownloadOrAdopt(id) = op
            && !state.contains_key(id)
            && let Some(w) = listed.get(id)
        {
            adoptions.insert(
                plan.move_sources
                    .get(id)
                    .map_or(w.path.as_path(), |s| s.path.as_path()),
                id,
            );
        }
    }
    for (file, kind) in &batch.files {
        if *kind == Change::Addition
            && file.namespace == "local"
            && let Some(plan) = file.plan.as_deref()
        {
            let hash = match &plan.local_source {
                Some((_, hash)) => hash,
                None if plan.action == "held" => &plan.source,
                _ => continue,
            };
            additions.insert(plan.from.clone(), (file.clone(), hash.clone()));
        }
    }
    if additions.is_empty() && previous.local.is_empty() && adoptions.is_empty() {
        return Ok(());
    }
    let folders: HashMap<_, _> = listed
        .values()
        .filter(|w| w.item.kind == ItemKind::Folder)
        .map(|w| (w.path.as_path(), w))
        .collect();
    let mut identities = HashSet::new();
    let mut ambiguous = HashSet::new();
    for m in local.values().filter(|m| !m.is_dir) {
        if !identities.insert((m.device, m.inode)) {
            ambiguous.insert((m.device, m.inode));
        }
    }
    let mapped: HashSet<_> = state.values().map(|s| s.local_inode).collect();
    // A verified directory may already have moved locally. The planned
    // path and the saved path only identify it with the same physical inode.
    let mut directories = HashMap::new();
    for s in state
        .values()
        .filter(|s| s.kind == SyncedKind::Folder && s.local_inode != 0)
    {
        directories.insert((s.path.as_path(), s.local_inode), s);
        if let Some(w) = plan.remote.get(&s.id) {
            directories.insert((w.path.as_path(), s.local_inode), s);
        }
    }
    for (path, meta) in local {
        if meta.is_dir || meta.inode == 0 || mapped.contains(&meta.inode) {
            continue;
        }
        let Some(folder) = path.ancestors().skip(1).find_map(|p| folders.get(p)) else {
            continue;
        };
        let mut file =
            MassFile::local(&folder.drive, meta.device, meta.inode).map_err(AppError::Storage)?;
        let tag = file.tag(&batch.owner);
        let old = previous.local.get(&tag);
        if ambiguous.contains(&(meta.device, meta.inode)) || !visible.contains_key(path) {
            if let Some(old) = old {
                batch.titles.local.insert(tag, old.clone());
            }
            continue;
        }
        let Some(current) = path.to_str() else {
            continue;
        };
        // An identical remote copy can change the plan to adoption.
        // A reserved ID may also explain an echo before confirmation.
        // Neither retires the known physical source during this survey.
        let digest = if let Some((observed, hash)) = additions
            .get(current)
            .filter(|(candidate, _)| candidate == &file)
        {
            file.folder.clone_from(&observed.folder);
            hash.clone()
        } else if old.is_some() || adoptions.contains_key(path.as_path()) {
            let physical = dir.join(path);
            let digest = fs.cleanup_digest(&physical).map_err(AppError::Storage)?;

            if let Some(parent) = path.parent()
                && let Some(m) = local.get(parent).filter(|m| m.is_dir)
            {
                file.folder = directories
                    .get(&(parent, m.inode))
                    .filter(|s| listed.get(&s.id).is_some_and(|w| w.drive == folder.drive))
                    .map(|s| s.id.to_string());
            }
            digest
        } else {
            continue;
        };
        // A digest describes the opened file. Recheck the physical
        // source before assigning its bytes to the scanned inode.
        if digest.is_empty()
            || fs
                .metadata(&dir.join(path))
                .map_err(AppError::Storage)?
                .as_ref()
                != Some(meta)
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        let selection = folder.selection.to_string();
        let adopted = adoptions.get(path.as_path()).copied();
        if let Some(id) = adopted
            && !listed.get(id).is_some_and(|w| {
                w.drive == file.drive
                    && match &w.item.kind {
                        ItemKind::File {
                            size,
                            md5: Some(hash),
                        } => *size == meta.size && *hash == digest,
                        ItemKind::GoogleDoc { url } => shortcut_digest(&w.item.name, url) == digest,
                        _ => false,
                    }
            })
        {
            // The first equality check predates this digest. A later
            // conflicting observation cannot establish an adoption.
            return Err(AppError::Storage(PortError::isolation()));
        }
        batch.titles.local.insert(
            tag,
            crate::mass_changes::LocalTitle {
                replacement_age: None,
                adoption: adopted.map(ToString::to_string),
                ancestors: path
                    .ancestors()
                    .skip(1)
                    .map_while(|dir| {
                        let m = local.get(dir).filter(|m| m.is_dir && m.inode != 0)?;
                        let saved = directories
                            .get(&(dir, m.inode))
                            .filter(|s| listed.get(&s.id).is_some_and(|w| w.drive == folder.drive))
                            .map(|s| s.id.to_string());
                        Some((m.device, m.inode, saved))
                    })
                    .collect(),
                selection: selection.clone(),
                path: current.into(),
                digest: digest.clone(),
            },
        );
        let Some(old) = old else { continue };
        let mut changes = Vec::new();
        if old.path != current {
            changes.push(Change::movement(Path::new(&old.path), path));
        }
        if old.digest != digest {
            changes.push(Change::Replacement);
        }
        if changes.is_empty() {
            continue;
        }
        // The same verified pair can have changed on both sides
        // before adoption. Keep the two directions and one counter ID.
        let mut item = None;
        if let Some(id) = adopted
            && old.adoption.as_deref() == Some(id.as_str())
            && let Some(w) = listed.get(id)
            && w.drive == file.drive
        {
            if matches!(w.item.kind, ItemKind::GoogleDoc { .. }) {
                // Both observations proved the generated bytes. The
                // provider comparison accounts for the title and any
                // independent URL or revision change on this same ID.
                changes.retain(|kind| *kind != Change::Replacement);
                if changes.is_empty() {
                    continue;
                }
            }
            file = MassFile::item(&w.drive, id).map_err(AppError::Storage)?;
            file.folder = w.item.parents.first().map(ToString::to_string);
            file.provider = Some((
                w.path.to_string_lossy().into_owned(),
                provider_version(&w.item),
            ));
            item = Some(id.to_string());
        }
        let proof = crate::mass_changes::PlannedChange {
            action: "held".into(),
            incoming: false,
            item,
            parent: file.folder.clone(),
            from: current.into(),
            to: current.into(),
            source: digest.clone(),
            target: format!("unmapped/{:?}/{}", old.path, old.digest),
            name: path.file_name().and_then(|n| n.to_str()).map(str::to_owned),
            local_parent: if file.folder.is_none() {
                path.parent()
                    .and_then(|p| local.get(p))
                    .filter(|m| m.is_dir && m.inode != 0)
                    .map(|m| (m.device, m.inode))
            } else {
                None
            },
            local_source: Some((*meta, digest)),
            origin: None,
            members: None,
            manifest: None,
            complete: true,
        };
        observe_transition(batch, selection, file, proof, changes);
    }
    Ok(())
}

/// A conflict can remove every executable step for a file. Count the
/// observations on each side independently. In particular, a held subtree
/// is expanded from the selected scan, before the planner quarantined it.
pub(super) async fn observe_held(
    fs: &impl LocalFileSystem,
    (dir, local, visible): (
        &Path,
        &BTreeMap<PathBuf, LocalMetadata>,
        &BTreeMap<PathBuf, LocalMetadata>,
    ),
    plan: &super::plan::Plan,
    state: &HashMap<DriveItemId, SyncedItem>,
    (listed, echoes, history, versions): (
        &BTreeMap<DriveItemId, Wanted>,
        &HashSet<DriveItemId>,
        &mut TitleHistory<'_>,
        &mut LocalVersions,
    ),
    (holds, pending_updates): (
        &[crate::ports::ConflictHold],
        &HashMap<DriveItemId, super::PendingFile>,
    ),
    batch: &mut crate::mass_changes::MirrorBatch,
) -> Result<Vec<Op>, AppError> {
    let mut conflicts = Vec::new();
    let initial = state.is_empty() && history.initial;
    let binary = history.observed;
    let facts = history.facts;
    held_additions(
        fs,
        (dir, visible),
        plan,
        state,
        (listed, echoes),
        (initial, binary),
        batch,
    )?;
    unpaired_local(
        fs,
        plan,
        (dir, local, visible),
        batch,
        binary,
        listed,
        state,
    )?;
    let mut carried_titles = HashMap::new();
    use crate::ports::{Change, MassFile};
    use sha2::{Digest, Sha256};
    for (id, w) in listed {
        if !matches!(
            w.item.kind,
            ItemKind::File { .. } | ItemKind::GoogleDoc { .. } | ItemKind::Folder
        ) {
            continue;
        }
        let Some(leaf) = w.path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        // Do not turn a first observation of a missing or displaced
        // legacy mapping into proof that the old title is unchanged.
        if let Some(s) = state.get(id)
            && s.kind != SyncedKind::GoogleDoc
            && s.local_inode != 0
            && history.mapped(&w.drive, s).is_none()
            && let Some(old) = s.path.file_name().and_then(|n| n.to_str())
            && TitleHistory::ambiguous(&s.path, old)
            && local.get(&s.path).is_none_or(|m| {
                m.inode != s.local_inode || m.is_dir != (s.kind == SyncedKind::Folder)
            })
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        let pending = if w.item.kind == ItemKind::Folder {
            None
        } else {
            let ancestors = facts.changed_ancestors(listed, w);
            let saved = state.get(id);
            if let Some(s) = saved.filter(|s| s.local_inode != 0) {
                if !ancestors.is_empty() {
                    let evidence: Vec<_> = ancestors
                        .into_iter()
                        .map(|a| (&a.item.id, &a.item.name, &a.item.parents))
                        .collect();
                    carried_titles.insert(id.clone(), evidence);
                }
                mapped_provider(batch, w, s, history, versions.matched(id))?
            } else {
                Some(unpaired_provider(history, batch, w, saved, &ancestors)?)
            }
        };
        let mut names = vec![(leaf.to_owned(), w.item.name.clone())];
        if let Some(s) = state.get(id)
            && let Some(old) = s.path.file_name().and_then(|n| n.to_str())
            && (old != leaf
                || facts.renamed.contains(id)
                    && local.get(&s.path).is_none_or(|m| {
                        m.inode == 0
                            || m.inode != s.local_inode
                            || m.is_dir != (s.kind == SyncedKind::Folder)
                    }))
        {
            let raw = match history.mapped(&w.drive, s) {
                Some(raw) => raw.to_owned(),
                None => history.original(&w.drive, s, Some(&w.item))?,
            };
            names.push((old.to_owned(), raw));
        }
        batch.titles.provider.insert(
            (w.drive.clone(), id.to_string()),
            crate::mass_changes::MirrorTitle {
                names,
                initial: initial_member(initial, binary, w),
                creation_echo: if state.contains_key(id) {
                    None
                } else {
                    previous_echo(binary, w).or_else(|| {
                        local
                            .get(&w.path)
                            .filter(|m| echoes.contains(id) && !m.is_dir && m.inode != 0)
                            .map(|m| (m.device, m.inode))
                    })
                },
                pending,
                mapped_inode: state.get(id).map(|s| s.local_inode),
                parent: match w.item.parents.as_slice() {
                    [only] => Some(only.to_string()),
                    _ => None,
                },
                observed_move: pending_updates.get(id).and_then(|p| {
                    let op = p.move_id.as_ref()?;
                    if p.outgoing_move {
                        Some((op.clone(), w.path.clone()))
                    } else {
                        // A listing doesn't say whether a local move ran.
                        let prior = history
                            .prior(&w.drive, state.get(id)?)?
                            .observed_move
                            .as_ref()?;
                        (&prior.0 == op).then(|| prior.clone())
                    }
                }),
                displaced: state.get(id).and_then(|s| {
                    let prior = history.displaced(&w.drive, s)?;
                    Some((
                        s.local_inode,
                        s.path.file_name()?.to_str()?.to_owned(),
                        prior.to_owned(),
                    ))
                }),
            },
        );
    }
    // Previous releases recorded only a leaf. It can prove a rename,
    // but only a relative path can establish a change of parent.
    fn displaced_parent(previous: Option<&Path>, source: &Path, leaf: &str) -> bool {
        previous.is_some_and(|path| {
            path.components().count() > 1
                && path != source
                && path.file_name().and_then(|n| n.to_str()) == Some(leaf)
        })
    }
    let planned_movements: HashSet<_> = batch
        .files
        .iter()
        .filter(|(file, kind)| {
            file.namespace == "item"
                && matches!(kind, Change::Move | Change::Rename | Change::Extension)
        })
        .map(|(file, _)| (file.drive.clone(), file.identity.clone()))
        .collect();
    let mut held = BTreeMap::new();
    let mut missing = HashSet::new();
    let mut moved = HashSet::new();
    moved.extend(pending_updates.keys().filter(|id| {
        holds.iter().any(|h| {
            h.reason == "unknown-outcome"
                && state
                    .get(*id)
                    .is_some_and(|s| h.protects(Some(id), &s.path))
        })
    }));
    for op in &plan.ops {
        match op {
            // A folder move can carry files without a child step.
            // Count changes to their bytes even with the original mtime.
            Op::MoveLocal { id, .. } | Op::MoveRemote { id, .. } => {
                if let Some(row) = state.get(id)
                    && row.kind == SyncedKind::Folder
                {
                    moved.extend(
                        state
                            .values()
                            .filter(|s| {
                                s.kind != SyncedKind::Folder && s.path.starts_with(&row.path)
                            })
                            .map(|s| &s.id),
                    );
                } else {
                    moved.insert(id);
                }
            }
            Op::RemoveLocal { id, .. } | Op::Download(id) => {
                moved.insert(id);
            }
            Op::Forget(id)
                if state.get(id).is_some_and(|s| !local.contains_key(&s.path))
                    && !listed.contains_key(id) =>
            {
                missing.insert(id);
            }
            Op::DownloadMissing(id) => {
                if let Some(s) = state.get(id)
                    && let Some(w) = listed.get(id)
                    && s.kind==SyncedKind::File
                    // A change to the containing folder alone preserves
                    // the identity of its unchanged recovered members.
                    && (super::fingerprint::remote_changed(s, &w.item)
                        || facts.renamed.contains(id)
                        || s.path.file_name()!=w.path.file_name()
                        // After an interrupted folder reconstruction the
                        // old parent path may already have been retired.
                        // A missing binding cannot prove a second deletion.
                        || state.values().any(|p|p.kind==SyncedKind::Folder
                            && Some(p.path.as_path())==s.path.parent()
                            && w.item.parents.as_slice()!=std::slice::from_ref(&p.id)))
                {
                    missing.insert(id);
                }
            }
            Op::Keep {
                owner,
                path,
                reason,
            } => {
                let Some(row) = owner
                    .as_ref()
                    .and_then(|id| state.get(id))
                    .or_else(|| state.values().find(|r| r.path == *path))
                else {
                    continue;
                };
                if row.kind == SyncedKind::Folder {
                    let mapped = plan
                        .move_sources
                        .get(&row.id)
                        .and_then(|s| s.mapped.as_ref())
                        .unwrap_or(&row.path);
                    // A file occupying this directory cannot contain the
                    // old children. Their own identities may still be found.
                    if (*reason == ConflictReason::DeletionUnconfirmed
                        && !local.contains_key(&row.path))
                        || visible.get(mapped).is_some_and(|m| !m.is_dir)
                    {
                        missing.extend(
                            state
                                .values()
                                .filter(|s| s.path.starts_with(&row.path))
                                .map(|s| &s.id),
                        );
                    }
                } else {
                    let physical = plan
                        .move_sources
                        .get(&row.id)
                        .filter(|s| s.scanned.is_some())
                        .map_or(path, |s| &s.path);
                    held.insert(&row.id, (physical, *reason));
                }
            }
            _ => {}
        }
    }
    // The provider inventory can already place a file under a folder
    // while the confirmed local mapping still points outside that folder.
    moved.extend(carried_titles.keys());
    // If both sides have already chosen the same new name the planner
    // may only need a mapping update. Both observations are still real.
    for (id, s) in state {
        if s.kind != SyncedKind::Folder
            && s.local_inode != 0
            && let Some(w) = listed.get(id)
            && (facts.change(id).movement().is_some()
                || history.displaced(&w.drive, s).is_some()
                || shortcut_refresh(s, &w.item).is_some()
                || w.path.file_name() != s.path.file_name()
                    && local
                        .get(&w.path)
                        .is_some_and(|m| !m.is_dir && m.inode == s.local_inode))
        {
            moved.insert(id);
        }
    }
    if held.is_empty() && missing.is_empty() && moved.is_empty() {
        return Ok(conflicts);
    }
    let mut locations = HashMap::new();
    for (path, m) in local.iter().filter(|(_, m)| !m.is_dir && m.inode != 0) {
        locations
            .entry(m.inode)
            .and_modify(|v| *v = None)
            .or_insert(Some(path));
    }
    let mut identities = HashSet::new();
    for row in state.values() {
        // Ambiguity prevents attributing a move but cannot prove absence.
        if !identities.insert(row.local_inode)
            && let Some(location) = locations.get_mut(&row.local_inode)
        {
            *location = None;
        }
    }
    for (id, s) in state {
        let conflict = held.get(id);
        if s.kind == SyncedKind::Folder
            || s.local_inode == 0
            || conflict.is_none() && !missing.contains(id) && !moved.contains(id)
        {
            continue;
        }
        let Some(root) = mapped_scope(listed, s) else {
            continue;
        };
        let current = (&root.item.id == id).then_some(root);
        let unresolved = holds
            .iter()
            .find(|h| h.reason == "unknown-outcome" && h.protects(Some(id), &s.path));
        let path = conflict.map_or(&s.path, |(path, _)| *path);
        let original = locations
            .get(&s.local_inode)
            .copied()
            .flatten()
            .filter(|p| local.get(path).is_none_or(|m| local[*p].device == m.device));
        // A swap leaves both old paths occupied. Read the same unique
        // original whose movement is recorded, never its new neighbour.
        let source = original.unwrap_or(path);
        let meta = local.get(source);
        let mut outgoing = Vec::new();
        let mut incoming = Vec::new();
        let ancestors = carried_titles.get(id);
        let mut local_suffix = None;
        let mut digest = None;
        let pending = unresolved.and_then(|_| pending_updates.get(id));
        let expected = pending.and_then(|intent| intent.destination.as_ref());
        let coordinate = pending.and_then(|intent| intent.coordinate.as_ref());
        // A provider move cannot explain a later change of the local
        // source. A local move cannot explain a new Drive title.
        let outgoing_move = pending.is_some_and(|intent| intent.outgoing_move);
        let observed_path = pending
            .and_then(|intent| intent.move_id.as_ref())
            .and_then(|op| {
                let (prior, path) = history.prior(&root.drive, s)?.observed_move.as_ref()?;
                (prior == op).then_some(path)
            });
        let already_observed = observed_path.is_some();
        if unresolved.is_none() || pending.is_some() {
            if let Some(m) = meta {
                if !m.is_dir {
                    let actual = fs
                        .md5_hex(&dir.join(source))
                        .await
                        .map_err(AppError::Storage)?;
                    if fs
                        .metadata(&dir.join(source))
                        .map_err(AppError::Storage)?
                        .as_ref()
                        != Some(m)
                    {
                        return Err(AppError::Storage(PortError::isolation()));
                    }
                    // A held path may be the only physical read of an
                    // atomic save. Never borrow a neighbouring mapped file.
                    if (versions.tracks(id) || s.remote_md5.as_ref() != Some(&actual))
                        && (original.is_some()
                            || source == &s.path && !identities.contains(&m.inode))
                        && visible.get(source) == Some(m)
                    {
                        versions.verified(id, source, *m, actual.clone());
                    }
                    if pending.and_then(|intent| intent.digest.as_ref()) != Some(&actual)
                        && (s.local_size != m.size
                            || s.remote_md5.as_ref().is_some_and(|prior| prior != &actual))
                    {
                        outgoing.push(Change::Replacement);
                    }
                    // A second rename can arrive before the first one
                    // becomes executable, or return to the saved name.
                    if let Some(source) = original
                        && let Some(leaf) = source.file_name().and_then(|n| n.to_str())
                        && let Some(saved) = s.path.file_name().and_then(|n| n.to_str())
                    {
                        let key = (root.drive.clone(), id.to_string());
                        let exact_local = !outgoing_move && expected == Some(source);
                        let previous_path = history.displaced(&root.drive, s).map(PathBuf::from);
                        let displaced = previous_path
                            .as_deref()
                            .and_then(|path| path.file_name()?.to_str())
                            .map(str::to_owned);
                        let local_move = !outgoing_move && expected.is_some();
                        if leaf != saved
                            || displaced.is_some()
                            || local_move
                            || (conflict.is_some() && source != &s.path)
                        {
                            let old = history.original(&root.drive, s, current.map(|w| &w.item))?;
                            let prior = coordinate
                                .filter(|_| local_move)
                                .map(|(_, _, title)| title.as_str())
                                .unwrap_or(&old);
                            let name = if exact_local {
                                prior
                            } else if leaf == saved {
                                old.as_str()
                            } else {
                                TitleHistory::literal(s, leaf)
                            };
                            local_suffix = Some(extension_key(name));
                            // Once the local source has been observed,
                            // the requested target is not an intermediate
                            // title unless the inode actually arrived there.
                            if !local_move
                                && leaf == saved
                                && source != &s.path
                                && displaced.is_none()
                            {
                                outgoing.push(Change::Move);
                            }
                            if leaf != saved
                                && !exact_local
                                && (expected.is_none() || displaced.is_none())
                            {
                                outgoing.push(Change::provider_movement(&old, name));
                            }
                            if let Some(previous) = displaced
                                .filter(|v| v != leaf && (!exact_local || already_observed))
                            {
                                let previous_name = if local_move
                                    && observed_path.is_some()
                                    && observed_path == expected
                                {
                                    prior
                                } else if previous == saved {
                                    old.as_str()
                                } else {
                                    TitleHistory::literal(s, &previous)
                                };
                                let change = Change::provider_movement(previous_name, name);
                                if !outgoing.contains(&change) {
                                    outgoing.push(change);
                                }
                            }
                            // The local inode is observable even when its
                            // provider ID has disappeared. Only an established
                            // original can seed a missing history entry.
                            let entry = batch.titles.provider.entry(key).or_insert_with(|| {
                                history.prior(&root.drive, s).cloned().unwrap_or_else(|| {
                                    crate::mass_changes::MirrorTitle {
                                        names: vec![(saved.to_owned(), old)],
                                        mapped_inode: Some(s.local_inode),
                                        ..Default::default()
                                    }
                                })
                            });
                            if local_move {
                                // Only an observation on the destination
                                // side can consume a move's possible echo.
                                entry.observed_move = pending
                                    .and_then(|intent| intent.move_id.clone())
                                    .map(|op| (op, source.clone()));
                                if observed_path.map_or(!exact_local && source != &s.path, |path| {
                                    path != source
                                }) && !outgoing.iter().any(|c| {
                                    matches!(c, Change::Rename | Change::Extension | Change::Move)
                                }) {
                                    outgoing.push(Change::Move);
                                }
                            }
                            if !local_move
                                && displaced_parent(previous_path.as_deref(), source, leaf)
                                && !outgoing.contains(&Change::Move)
                            {
                                outgoing.push(Change::Move);
                            }
                            entry.displaced = (source != &s.path || local_move).then(|| {
                                (
                                    s.local_inode,
                                    saved.to_owned(),
                                    source.to_string_lossy().into_owned(),
                                )
                            });
                        } else if source != &s.path && !exact_local {
                            // Even an uncontested move can return to the
                            // saved parent while the first step is waiting.
                            if let Some(entry) = batch.titles.provider.get_mut(&key) {
                                entry.displaced = Some((
                                    s.local_inode,
                                    saved.to_owned(),
                                    source.to_string_lossy().into_owned(),
                                ));
                            }
                            if s.kind != SyncedKind::GoogleDoc || !planned_movements.contains(&key)
                            {
                                outgoing.push(Change::Move);
                            }
                        }
                    }
                    digest = Some(actual);
                } else if !locations.contains_key(&s.local_inode)
                    && !pending.is_some_and(|intent| intent.expects_missing)
                {
                    // This directory is not the tracked file. Observe the
                    // loss while retaining the type conflict and its hold.
                    outgoing.push(Change::Deletion);
                }
            } else if !pending.is_some_and(|intent| intent.expects_missing)
                && (missing.contains(id)
                    || current.is_some() && (conflict.is_some() || pending.is_some()))
            {
                outgoing.push(Change::Deletion);
            }
        }
        // The metadata-only planner can mistake a simultaneous byte edit
        // for an unchanged destination. Retain the observation on both
        // sides, but stop the destructive step before it enters the delay.
        if conflict.is_none()
            && outgoing.contains(&Change::Replacement)
            && moved.contains(id)
            && current.is_none_or(|w| {
                super::fingerprint::remote_changed(s, &w.item)
                    || s.kind == SyncedKind::GoogleDoc && s.path != w.path
            })
            && plan.ops.iter().any(|op| {
                matches!(
                    op,
                    Op::Download(_) | Op::RemoveLocal { .. } | Op::MoveLocal { .. }
                ) && op_item(op) == Some(id)
            })
        {
            conflicts.push(Op::Keep {
                owner: Some(id.clone()),
                path: source.clone(),
                reason: if current.is_none() {
                    ConflictReason::RemoteDeletion
                } else {
                    ConflictReason::LocalVersion
                },
            });
        }
        // A pending operation may explain its own effect, but cannot
        // explain an unrelated name or version returned by the provider.
        if conflict.is_some() || !plan.remote.contains_key(id) || moved.contains(id) {
            if let Some(w) = current {
                if !plan.remote.contains_key(id)
                    && missing.contains(id)
                    && s.kind == SyncedKind::File
                    && super::fingerprint::remote_changed(s, &w.item)
                    && unresolved.is_none()
                {
                    conflicts.push(Op::Keep {
                        owner: Some(id.clone()),
                        path: source.clone(),
                        reason: ConflictReason::LocalVersion,
                    });
                }
                let echo = unresolved.is_some_and(|h| {
                    matches!(&w.item.kind,
                    ItemKind::File{md5:Some(hash),..} if h.digest.as_ref()==Some(hash))
                });
                // An unchanged provider cannot explain a second physical
                // edit when neither side has a confirmed digest.
                let repeated = versions.bytes.get(id)
                    == Some(&plan::Bytes::Diverged {
                        provider_changed: false,
                    });
                if !echo
                    && !versions.matched(id)
                    && !repeated
                    && history.provider_replacement(w, s)?
                {
                    incoming.push(Change::Replacement);
                }
                let transition = facts.change(id).title;
                let at_destination = outgoing_move && expected == Some(&w.path);
                let mut expected_echo = false;
                // After observing either move destination, compare the
                // successive provider titles. The mapping can predate
                // both of them and cannot establish another rename.
                let compare_mapping = !already_observed;
                if compare_mapping
                    && at_destination
                    && let Some((drive, parent, title)) = coordinate
                {
                    expected_echo = drive == &w.drive
                        && w.item.parents.as_slice() == std::slice::from_ref(parent)
                        && *title == w.item.name;
                    if !expected_echo {
                        incoming.push(Change::provider_movement(title, &w.item.name));
                    }
                } else if compare_mapping
                    && (w.path != s.path
                        || transition.is_some()
                        || shortcut_refresh(s, &w.item).is_some())
                {
                    let movement = history.local_movement(&s.path, w, Some(s))?;
                    if movement != Change::Move || w.path != s.path && !at_destination {
                        incoming.push(movement);
                    }
                }
                // Compare successive observations even when both project
                // to the requested leaf. Only the exact echo is exempt.
                if !expected_echo
                    && let Some(change) = transition
                    && !incoming.contains(&change)
                {
                    incoming.push(change);
                }
                if (outgoing_move
                    && transition.is_none()
                    && observed_path.is_some_and(|path| path.parent() != w.path.parent())
                    || !expected_echo && transition.is_none() && facts.change(id).parent)
                    && !incoming.contains(&Change::Move)
                {
                    incoming.push(Change::Move);
                }
            } else if matches!(conflict, Some((_, ConflictReason::RemoteDeletion)))
                || (unresolved.is_none()
                    && (matches!(conflict, Some((_, ConflictReason::TypeClash)))
                        // A preserved local inode outside the held subtree
                        // cannot explain an independent provider deletion.
                        || missing.contains(id)))
            {
                incoming.push(Change::Deletion);
            }
        }
        // Keep a child's own movement key stable when the transient
        // parent observation disappears on the next scan.
        if ancestors.is_some() {
            incoming.insert(0, Change::Move);
        }
        for (inbound, kinds) in [(true, incoming), (false, outgoing)] {
            if kinds.is_empty() {
                continue;
            }
            let mut file = MassFile::item(&root.drive, id).map_err(AppError::Storage)?;
            file.member = Some((s.path.to_string_lossy().into_owned(), s.revision()));
            file.provider = current.map(|w| {
                (
                    w.path.to_string_lossy().into_owned(),
                    provider_version(&w.item),
                )
            });
            file.folder = current
                .and_then(|w| w.item.parents.first().map(ToString::to_string))
                .or_else(|| {
                    state
                        .values()
                        .find(|r| Some(r.path.as_path()) == s.path.parent())
                        .map(|r| r.id.to_string())
                });
            let physical = source.to_string_lossy().into_owned();
            let remote = file
                .provider
                .as_ref()
                .map(|(p, _)| p.clone())
                .unwrap_or_else(|| s.path.to_string_lossy().into_owned());
            let local_version = format!(
                "{:?}/{digest:?}",
                meta.map(|m| (m.device, m.inode, m.size, m.is_dir))
            );
            let remote_version =
                current.map_or_else(|| "absent".into(), |w| provider_version(&w.item));
            let (from, to, source, target) = if inbound {
                (remote, physical, remote_version, local_version.clone())
            } else {
                (physical, remote, local_version.clone(), remote_version)
            };
            let mut version: [u8; 32] = Sha256::digest(format!(
                "held/{id}/{inbound}/{kinds:?}/{from:?}/{to:?}/{local_version}/{:?}/{:?}",
                s.revision(),
                current.cloned().map(normalized)
            ))
            .into();
            let carried = ancestors
                .filter(|_| inbound)
                .map(|pairs| Sha256::digest(format!("{pairs:?}")));
            if let Some(tag) = carried {
                version = Sha256::new()
                    .chain_update(version)
                    .chain_update(tag)
                    .finalize()
                    .into();
            }
            let start = batch.files.len();
            batch.files.extend(kinds.into_iter().map(|kind| {
                let mut member = file.clone();
                if !inbound && kind == Change::Extension {
                    member.material = local_suffix;
                }
                (member, kind)
            }));
            if let Some(tag) = carried {
                let carried_file = &mut batch.files[start].0;
                // The repeated child move may already be outside the
                // window. Its historical context cannot replace a fresh
                // parent movement in the retained incident details.
                if let Some((_, revision)) = &mut carried_file.provider {
                    revision.push_str(&format!("/ancestors/{tag:x}"));
                }
                carried_file.material = Some(tag.into());
            }
            let rows = &mut batch.files[start..];
            let evidence = std::sync::Arc::new(
                crate::mass_changes::PlannedChange {
                    action: "held".into(),
                    incoming: inbound,
                    item: Some(id.to_string()),
                    parent: file.folder,
                    from,
                    to,
                    source,
                    target,
                    name: current.map(|w| w.item.name.clone()),
                    local_parent: None,
                    local_source: meta.copied().zip(digest.clone()),
                    origin: None,
                    members: None,
                    manifest: None,
                    complete: true,
                }
                .with_members(rows),
            );
            for (file, _) in rows {
                file.plan = Some(evidence.clone());
            }
            batch.steps.push(crate::mass_changes::MirrorStep {
                subject: Some(id.to_string()),
                version,
                protected: false,
                members: start..batch.files.len(),
            });
        }
    }
    Ok(conflicts)
}
