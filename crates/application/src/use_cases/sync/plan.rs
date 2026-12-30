//! Deciding what to do: a pure function of what Drive has, what exists
//! locally, and what was true at the last sync (the "base").
//!
//! Unresolved changes stay local for review. A missing path is never enough
//! to authorize Trash. An exclusion may outlive the original selection, so
//! re-evaluate retained mappings under every currently scanned root.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::fingerprint::{remote_changed, shortcut_refresh};
use revolution_drive_domain::{DriveItemId, ItemKind};

use super::ConflictReason;
use super::remote::{Root, Wanted};
use crate::ports::{LocalMetadata, SyncedItem, SyncedKind};
use crate::use_cases::local_copies::unchanged;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Op {
    /// Stop tracking (deselected, or gone on both sides).
    Forget(DriveItemId),
    /// Gone from Drive: remove the local copy if it is unchanged.
    RemoveLocal {
        id: DriveItemId,
        path: PathBuf,
    },
    /// Deleted locally: move to the Drive trash.
    Trash(DriveItemId),
    /// Moved in Drive: move the local copy.
    MoveLocal {
        id: DriveItemId,
        from: PathBuf,
        to: PathBuf,
    },
    /// Moved locally: move it in Drive to `to`.
    MoveRemote {
        id: DriveItemId,
        to: PathBuf,
    },
    MakeLocalDir(DriveItemId),
    MakeRemoteDir {
        path: PathBuf,
        selection: DriveItemId,
        source: LocalMetadata,
    },
    Download(DriveItemId),
    /// A known file has no local copy at the time of the scan. Restoring
    /// its bytes does not by itself prove a change of content.
    DownloadMissing(DriveItemId),
    /// An untracked local file is where a Drive file goes: take it over if
    /// identical, otherwise keep it as a conflict copy.
    DownloadOrAdopt(DriveItemId),
    UploadUpdate {
        id: DriveItemId,
        path: PathBuf,
        source: LocalMetadata,
    },
    UploadNew {
        source: LocalMetadata,
        path: PathBuf,
        selection: DriveItemId,
    },
    /// Record a directory or a selection change using the scan's identity.
    Record(DriveItemId, LocalMetadata),
    /// Leave it alone and report it.
    Keep {
        owner: Option<DriveItemId>,
        path: PathBuf,
        reason: ConflictReason,
    },
}

/// Physical source of an edit that can conflict before a folder move.
pub(super) struct MoveSource {
    pub path: PathBuf,
    /// The final name expressed under the current physical parent.
    pub target: PathBuf,
    /// Saved coordinate projected back into the physical scan. A
    /// displacement can leave a mapped name empty but still owned.
    pub mapped: Option<PathBuf>,
    pub release: Option<usize>,
    /// Only an earlier restoration may release a missing mapping.
    pub restore: Option<usize>,
    /// A planned update can travel with a local rename of its own file.
    pub update: bool,
    /// Keep every locally renamed version, including hard links.
    pub deleted_aliases: Vec<PathBuf>,
    pub claim: Option<usize>,
    pub temporary: Option<PathBuf>,
    /// A predecessor owns this name until a checked local release.
    pub awaits_release: bool,
    pub remote_edit: bool,
    pub scanned: Option<LocalMetadata>,
    pub conflict: Option<ConflictReason>,
}

pub(super) struct Plan {
    /// Original file identity follows the ID through every local step.
    pub moving_files: HashMap<DriveItemId, LocalMetadata>,
    pub move_sources: HashMap<DriveItemId, MoveSource>,
    pub folder_clashes: HashMap<DriveItemId, PathBuf>,
    /// Moves and restorations whose dependencies never became ready.
    pub stalled: Vec<Op>,
    pub ops: Vec<Op>,
    /// Drive's view after the planned moves, by item.
    pub remote: BTreeMap<DriveItemId, Wanted>,
    /// Files (Google Docs included) that would go to the trash.
    pub deletions: usize,
    /// Files tracked before this sync, to judge whether deletions are massive.
    pub tracked_files: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MissingFiles {
    /// Local deletions go to the Drive trash.
    Trash,
    /// Local deletions are undone by downloading again.
    Restore,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Bytes {
    Edited,
    Touched,
    /// The physical bytes agree with the latest comparable observation.
    /// A checksum gap at that same size and time grants no new rights.
    Matched,
    /// Neither current side can establish which changed from the mapping.
    Diverged {
        provider_changed: bool,
    },
}

pub(super) fn plan(
    mut remote: BTreeMap<DriveItemId, Wanted>,
    roots: &[Root],
    mut local: BTreeMap<PathBuf, LocalMetadata>,
    state: &HashMap<DriveItemId, SyncedItem>,
    is_selected: &dyn Fn(&DriveItemId) -> bool,
    missing: MissingFiles,
    observations: (
        &HashMap<DriveItemId, PathBuf>,
        &HashMap<DriveItemId, Bytes>,
        &HashSet<DriveItemId>,
    ),
) -> Plan {
    let (held_moves, bytes, renamed) = observations;
    // Projection can hide a provider rename. Decide direction and Trash
    // eligibility from the mapped provider title before rewriting paths.
    let mut planner = Planner {
        renamed: renamed.clone(),
        ..Default::default()
    };
    let mut base: BTreeMap<DriveItemId, SyncedItem> = BTreeMap::new();
    for item in state.values() {
        // A parent or a narrower root can bring a retained file back into
        // scope. Keep its saved identity even if the old selection is gone.
        if is_selected(&item.selection) || root_of(roots, &item.path).is_some() {
            base.insert(item.id.clone(), item.clone());
        }
    }
    let tracked_files = base
        .values()
        .filter(|b| b.kind != SyncedKind::Folder)
        .count();

    // Check before rewriting paths for folder moves. A folder confirmation
    // does not cover a child that may have left it since the last scan.
    if missing == MissingFiles::Trash {
        hold_moved_children(&mut planner, &mut base, &mut remote, &local);
    }
    follow_folder_moves(&mut planner, &mut base, &mut remote, &mut local);

    // A brand-new Drive item at a local destination cannot prove that the
    // file already there belongs to it. Keep such paths in the collision
    // check, but never plan a remote move onto an occupied destination.
    let tracked: HashSet<_> = base.values().map(|b| &b.path).collect();
    let known: HashSet<PathBuf> = tracked
        .iter()
        .map(|path| (*path).clone())
        .chain(remote.values().map(|w| w.path.clone()))
        .collect();
    let mut by_inode: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    let mut unassigned = Vec::new();
    for (path, meta) in &local {
        if !meta.is_dir && !tracked.contains(path) && root_of(roots, path).is_some() {
            if !held_moves.values().any(|held| held == path) {
                unassigned.push(path);
            }
            if meta.inode != 0 && !known.contains(path) {
                by_inode.entry(meta.inode).or_default().push(path.clone());
            }
        }
    }

    // A file can be renamed across selection boundaries while excluded.
    // If its old path is outside this scan we cannot prove a deletion or a
    // new upload. Only the original account's retained records apply here.
    // Recreating the old path is not a resolution. The edit can now be at
    // another tracked path, even if the original path is occupied again.
    let unresolved_identity = state
        .values()
        .any(|b| b.local_inode == 0 && b.kind != SyncedKind::Folder);
    let uncertain_destination = |item: &SyncedItem, meta: &LocalMetadata| {
        item.kind != SyncedKind::Folder
            && !meta.is_dir
            && (item.local_inode == 0 || meta.inode != item.local_inode || !unchanged(item, meta))
    };
    // A selected root may need a new folder record after cleanup. The
    // folder itself cannot be the destination of a moved regular file.
    let has_candidates = !unassigned.is_empty()
        || (unresolved_identity
            && base.values().any(|b| {
                b.local_inode != 0
                    && local
                        .get(&b.path)
                        .is_some_and(|meta| uncertain_destination(b, meta))
            }));

    let ambiguous = occupied_moves(&base, &local, held_moves);
    let handled = trash_deleted_folders(&mut planner, &base, &remote, &local, missing);
    // A save-by-replacement can destroy the last inode before the rename.
    // Consider every scanned root. Even a confirmed old path cannot justify
    // publishing the edit as new and trashing the original in the same scan.
    let unmatched = |b: &SyncedItem| {
        b.kind != SyncedKind::Folder
            && !handled.contains(&b.id)
            && !local.contains_key(&b.path)
            && !by_inode.contains_key(&b.local_inode)
    };
    let has_unassigned = !unassigned.is_empty();
    let uncertain_rename = has_unassigned && base.values().any(unmatched);
    for b in base.values().filter(|b| !handled.contains(&b.id)) {
        let r = remote.get(&b.id);
        if ambiguous.contains(&b.id) {
            planner.keep_for(
                Some(b.id.clone()),
                &b.path,
                if r.is_none() {
                    ConflictReason::RemoteDeletion
                } else {
                    ConflictReason::LocalVersion
                },
            );
            continue;
        }
        if b.kind == SyncedKind::Folder {
            planner.tracked_folder(b, r, local.get(&b.path));
        } else {
            let alternatives = by_inode.get(&b.local_inode).map_or(&[][..], Vec::as_slice);
            let current = local.get(&b.path);
            // The original file can be anywhere in this account's scan.
            // A new name under another selected root is still a candidate.
            // An inode can be reused after a save by replacement. A
            // different size or modification time also invalidates identity.
            let replaced = current.is_some_and(|meta| {
                !alternatives.is_empty()
                    || !unchanged(b, meta)
                    || meta.inode != b.local_inode
                    || b.local_inode == 0
            });
            if has_unassigned && (replaced || unmatched(b)) {
                let reason = if r.is_none() {
                    ConflictReason::RemoteDeletion
                } else {
                    ConflictReason::LocalVersion
                };
                planner.keep_for(Some(b.id.clone()), &b.path, reason);
                for path in unassigned.drain(..) {
                    planner.keep(path, reason);
                }
                continue;
            }
            if b.local_inode == 0
                && (has_candidates
                    || (current.is_none() && (r.is_none() || !is_selected(&b.selection))))
            {
                // An empty scan cannot disprove a rename out of a narrower
                // selection. Never forget a retained row on absence alone.
                planner.keep_for(
                    Some(b.id.clone()),
                    &b.path,
                    if r.is_none() {
                        ConflictReason::RemoteDeletion
                    } else {
                        ConflictReason::LocalVersion
                    },
                );
                continue;
            }
            if unresolved_identity
                && b.local_inode != 0
                && current.is_some_and(|meta| uncertain_destination(b, meta))
            {
                planner.keep_for(Some(b.id.clone()), &b.path, ConflictReason::LocalVersion);
                continue;
            }
            if !local.contains_key(&b.path)
                && !alternatives.is_empty()
                && (alternatives.len() != 1 || !unchanged(b, &local[&alternatives[0]]))
            {
                // A rename during exclusion may carry an unsent edit. Preserve the
                // original identity even when metadata changed or links are ambiguous.
                for path in alternatives {
                    planner.keep_for(
                        Some(b.id.clone()),
                        path,
                        if r.is_none() {
                            ConflictReason::RemoteDeletion
                        } else {
                            ConflictReason::LocalVersion
                        },
                    );
                }
                continue;
            }
            planner.tracked_file(
                b,
                r,
                local.get(&b.path),
                alternatives.first(),
                missing,
                bytes.get(&b.id).copied(),
            );
        }
    }

    for (id, w) in remote.iter().filter(|(id, _)| !base.contains_key(*id)) {
        if state
            .get(id)
            .is_some_and(|b| b.local_inode == 0 && root_of(roots, &b.path).is_none())
        {
            planner.keep(&w.path, ConflictReason::LocalVersion);
        } else {
            planner.new_remote(id, w, local.get(&w.path));
        }
    }

    let mut new_local: Vec<(&PathBuf, &LocalMetadata)> = local
        .iter()
        .filter(|(path, _)| !known.contains(*path) && !planner.claimed.contains(*path))
        .collect();
    new_local.sort_by_key(|(path, _)| path.components().count());
    for (path, meta) in new_local {
        let Some(root) = root_of(roots, path) else {
            continue;
        };
        if unresolved_identity || uncertain_rename || !ambiguous.is_empty() {
            planner.keep(path, ConflictReason::LocalVersion);
            continue;
        }
        let selection = root.selection.clone();
        let path = path.clone();
        if meta.is_dir {
            planner.dirs.push(Op::MakeRemoteDir {
                path,
                selection,
                source: *meta,
            });
        } else {
            planner.files.push(Op::UploadNew {
                path,
                selection,
                source: *meta,
            });
        }
    }

    let moves = {
        let occupied: HashSet<&Path> = local
            .keys()
            .map(PathBuf::as_path)
            .chain(remote.values().map(|w| w.path.as_path()))
            .chain(tracked.iter().map(|path| path.as_path()))
            .collect();
        order_local_moves(std::mem::take(&mut planner.moves), &|path| {
            occupied.contains(path)
        })
    };
    planner.dirs.extend(moves);

    planner.finish(remote, tracked_files, &base, state, &local)
}

/// Local file moves in an order where none waits on a path another move has
/// yet to leave. Files that trade places (a cycle) cannot be ordered: one of
/// them steps aside under a temporary name first.
fn order_local_moves(mut pending: Vec<LocalMove>, occupied: &dyn Fn(&Path) -> bool) -> Vec<Op> {
    let mut ops = Vec::with_capacity(pending.len());
    let mut asides: HashSet<PathBuf> = HashSet::new();
    while !pending.is_empty() {
        // The physical source can differ only for an untracked local name
        // outside the set of possible targets. Wait on the stored path in
        // that case too. A file can return to its own path immediately,
        // but must step aside before its name can become a directory.
        let sources: HashSet<PathBuf> = pending.iter().map(|m| m.saved.clone()).collect();
        let (ready, blocked): (Vec<_>, Vec<_>) = pending
            .into_iter()
            .partition(|m| m.to == m.saved || !m.to.ancestors().any(|p| sources.contains(p)));
        pending = blocked;
        if !ready.is_empty() {
            ops.extend(ready.into_iter().map(|m| Op::MoveLocal {
                id: m.id,
                from: m.from,
                to: m.to,
            }));
            continue;
        }
        // Each remaining move waits on another one's source, so following
        // what they wait on from any of them ends up going round a cycle.
        let on_cycle = {
            let by_source: HashMap<&Path, usize> = pending
                .iter()
                .enumerate()
                .map(|(i, m)| (m.saved.as_path(), i))
                .collect();
            let mut seen = HashSet::new();
            let mut i = 0;
            while seen.insert(i) {
                i = pending[i]
                    .to
                    .ancestors()
                    .find_map(|p| by_source.get(p))
                    .copied()
                    .expect("every blocked step waits on a source");
            }
            i
        };
        let m = &mut pending[on_cycle];
        let aside = aside_path(&m.from, &m.id, &|path| {
            occupied(path) || asides.contains(path)
        });
        asides.insert(aside.clone());
        m.saved = aside.clone();
        ops.push(Op::MoveLocal {
            id: m.id.clone(),
            from: std::mem::replace(&mut m.from, aside.clone()),
            to: aside,
        });
    }
    ops
}

const ASIDE_PREFIX: &str = ".revolution-drive-move-";

/// Temporary place next to `from` for an item that must make way before it
/// can take its own new place. Not an ignored name: if the sync stops in
/// between, the next one finds the item there and moves it on.
fn aside_path(from: &Path, id: &DriveItemId, occupied: &dyn Fn(&Path) -> bool) -> PathBuf {
    let name = format!("{ASIDE_PREFIX}{id}");
    let mut candidate = from.with_file_name(&name);
    let mut n = 2;
    while occupied(&candidate) {
        candidate = from.with_file_name(format!("{name}-{n}"));
        n += 1;
    }
    candidate
}

/// Whether a path is a temporary place from [`aside_path`].
pub(super) fn is_aside(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(ASIDE_PREFIX))
}

#[derive(Default)]
struct Planner {
    renamed: HashSet<DriveItemId>,
    folder_clashes: HashMap<DriveItemId, PathBuf>,
    /// Phases, run in this order.
    delete: Vec<Op>,
    dirs: Vec<Op>,
    files: Vec<Op>,
    /// Folders removed after their content is gone, deepest first.
    cleanup: Vec<(PathBuf, Op)>,
    /// Local file moves; they open the files phase, in the order
    /// `order_local_moves` gives them.
    moves: Vec<LocalMove>,
    /// Local paths already accounted for.
    claimed: HashSet<PathBuf>,
    /// Local copies gone before anything is downloaded (removed in the delete
    /// phase, or moved by the local moves that open the files phase): a new
    /// Drive item with the same name may take their place in the same sync.
    freed: HashSet<PathBuf>,
    deletions: usize,
}

struct LocalMove {
    id: DriveItemId,
    saved: PathBuf,
    from: PathBuf,
    to: PathBuf,
}

impl Planner {
    fn tracked_folder(
        &mut self,
        b: &SyncedItem,
        r: Option<&Wanted>,
        local: Option<&LocalMetadata>,
    ) {
        match (local, r) {
            (Some(meta), Some(w)) if meta.is_dir => {
                self.claimed.insert(b.path.clone());
                if w.path != b.path {
                    // Drive moved it but the local move was not possible.
                    self.folder_clashes.insert(b.id.clone(), b.path.clone());
                    self.keep_for(Some(b.id.clone()), &b.path, ConflictReason::TypeClash);
                } else if w.selection != b.selection || b.local_inode == 0 {
                    self.files.push(Op::Record(b.id.clone(), *meta));
                }
            }
            (Some(meta), None) if meta.is_dir => {
                self.claimed.insert(b.path.clone());
                self.cleanup.push((
                    b.path.clone(),
                    Op::RemoveLocal {
                        id: b.id.clone(),
                        path: b.path.clone(),
                    },
                ));
            }
            (Some(_), _) => self.keep_for(Some(b.id.clone()), &b.path, ConflictReason::TypeClash),
            (None, None) => self.delete.push(Op::Forget(b.id.clone())),
            // Deleted locally but not trashed (see `trash_deleted_folders`): recreate.
            (None, Some(_)) => self.dirs.push(Op::MakeLocalDir(b.id.clone())),
        }
    }

    fn tracked_file(
        &mut self,
        b: &SyncedItem,
        r: Option<&Wanted>,
        local: Option<&LocalMetadata>,
        moved_to: Option<&PathBuf>,
        missing: MissingFiles,
        bytes: Option<Bytes>,
    ) {
        let doc = b.kind == SyncedKind::GoogleDoc;
        let id = || b.id.clone();
        match local {
            Some(meta) if meta.is_dir => {
                self.keep_for(Some(b.id.clone()), &b.path, ConflictReason::TypeClash)
            }
            Some(meta) => {
                self.claimed.insert(b.path.clone());
                // An editor can preserve both the size and timestamp while
                // replacing the inode. The executor compares the bytes before
                // recording the new identity or publishing an edit.
                let changed_locally = bytes == Some(Bytes::Edited)
                    || b.local_inode != meta.inode
                    || !unchanged(b, meta);
                let Some(w) = r else {
                    if changed_locally && !doc {
                        self.keep_for(Some(b.id.clone()), &b.path, ConflictReason::RemoteDeletion);
                    } else {
                        self.delete.push(Op::RemoveLocal {
                            id: id(),
                            path: b.path.clone(),
                        });
                        self.free(&b.path);
                    }
                    return;
                };
                let moved = w.path != b.path;
                // Resolve an unchecksummed mapping only for this file,
                // after the full inventory was checked for ambiguous moves.
                if !moved && b.local_inode == meta.inode && b.local_size == meta.size {
                    match bytes {
                        Some(Bytes::Matched) => return,
                        Some(Bytes::Diverged { .. }) => {
                            self.keep_for(Some(id()), &b.path, ConflictReason::LocalVersion);
                            return;
                        }
                        _ => {}
                    }
                }
                let changed_remotely = remote_changed(b, &w.item);
                if moved {
                    self.claimed.insert(w.path.clone());
                }
                if b.local_inode == 0 {
                    // After exclusion or migration, a path and timestamp cannot
                    // re-establish identity. Adopt only byte-verified matches.
                    if moved {
                        self.keep_for(Some(b.id.clone()), &b.path, ConflictReason::LocalVersion);
                    } else {
                        self.files.push(Op::DownloadOrAdopt(id()));
                    }
                    return;
                }
                if doc {
                    // Editing a generated shortcut never authorizes an overwrite.
                    if changed_locally {
                        self.keep_for(Some(b.id.clone()), &b.path, ConflictReason::LocalVersion);
                        return;
                    }
                    if moved {
                        self.delete.push(Op::RemoveLocal {
                            id: id(),
                            path: b.path.clone(),
                        });
                        self.free(&b.path);
                    }
                    if moved || shortcut_refresh(b, &w.item).is_some() {
                        self.files.push(Op::Download(id()));
                    }
                } else if changed_locally && changed_remotely {
                    self.keep_for(Some(b.id.clone()), &b.path, ConflictReason::LocalVersion);
                } else {
                    if moved {
                        self.moves.push(LocalMove {
                            id: id(),
                            saved: b.path.clone(),
                            from: b.path.clone(),
                            to: w.path.clone(),
                        });
                        self.free(&b.path);
                    }
                    if changed_remotely {
                        self.files.push(Op::Download(id()));
                    } else if changed_locally && w.item.capabilities.edit
                        || !moved && bytes == Some(Bytes::Touched)
                    {
                        // Equal bytes use checked adoption even on a read-only
                        // item. That branch must never send an update.
                        self.files.push(Op::UploadUpdate {
                            source: *meta,
                            id: id(),
                            path: w.path.clone(),
                        });
                    } else if changed_locally {
                        self.keep_for(Some(id()), &w.path, ConflictReason::ReadOnly);
                    } else if !moved && w.selection != b.selection {
                        self.files.push(Op::Record(id(), *meta));
                    }
                }
            }
            None => match (moved_to, r) {
                (Some(to), None) => {
                    // Neither the saved path nor the provider listing
                    // can recover this ID from the local name. Keep the
                    // same binding even for a metadata-preserving edit.
                    self.keep_for(Some(id()), to, ConflictReason::RemoteDeletion);
                }
                (Some(to), Some(w))
                    if w.path == b.path
                        && !self.renamed.contains(&b.id)
                        && !remote_changed(b, &w.item)
                        && shortcut_refresh(b, &w.item).is_none() =>
                {
                    self.claimed.insert(to.clone());
                    self.files.push(Op::MoveRemote {
                        id: id(),
                        to: to.clone(),
                    });
                }
                // Moved on both sides, or moved here and changed in Drive: follow Drive.
                (Some(to), Some(w)) => {
                    self.claimed.insert(to.clone());
                    self.claimed.insert(w.path.clone());
                    self.moves.push(LocalMove {
                        id: id(),
                        saved: b.path.clone(),
                        from: to.clone(),
                        to: w.path.clone(),
                    });
                    // The final local move publishes a refreshed shortcut
                    // under the same intent, including a changed revision.
                    if !doc && remote_changed(b, &w.item) {
                        self.files.push(Op::Download(id()));
                    }
                }
                (None, None) => self.delete.push(Op::Forget(id())),
                // Changed or moved in Drive since: someone still wants it.
                (None, Some(w))
                    if missing == MissingFiles::Restore
                        || self.renamed.contains(&b.id)
                        || w.path != b.path
                        || remote_changed(b, &w.item)
                        || doc && shortcut_refresh(b, &w.item).is_some() =>
                {
                    self.claimed.insert(w.path.clone());
                    self.files.push(Op::DownloadMissing(id()));
                }
                (None, Some(_)) => {
                    self.deletions += 1;
                    self.delete.push(Op::Trash(id()));
                }
            },
        }
    }

    /// The local copy at `path` leaves before any download: it is removed in
    /// the delete phase, or moved by the local moves that open the files phase.
    fn free(&mut self, path: &Path) {
        self.claimed.remove(path);
        self.freed.insert(path.to_owned());
    }

    fn new_remote(&mut self, id: &DriveItemId, w: &Wanted, local: Option<&LocalMetadata>) {
        let local = if self.freed.contains(&w.path) {
            None
        } else {
            local
        };
        let taken = self.claimed.contains(&w.path);
        self.claimed.insert(w.path.clone());
        let folder = w.item.kind == ItemKind::Folder;
        match local {
            _ if taken => self.keep(&w.path, ConflictReason::TypeClash),
            None if folder => self.dirs.push(Op::MakeLocalDir(id.clone())),
            None => self.files.push(Op::Download(id.clone())),
            Some(meta) if meta.is_dir && folder => self.dirs.push(Op::Record(id.clone(), *meta)),
            Some(meta) if !meta.is_dir && !folder => {
                self.files.push(Op::DownloadOrAdopt(id.clone()))
            }
            Some(_) => self.keep(&w.path, ConflictReason::TypeClash),
        }
    }

    fn keep(&mut self, path: &Path, reason: ConflictReason) {
        self.keep_for(None, path, reason);
    }

    fn keep_for(&mut self, owner: Option<DriveItemId>, path: &Path, reason: ConflictReason) {
        self.claimed.insert(path.to_owned());
        self.files.push(Op::Keep {
            owner,
            path: path.to_owned(),
            reason,
        });
    }

    fn finish(
        mut self,
        remote: BTreeMap<DriveItemId, Wanted>,
        tracked_files: usize,
        base: &BTreeMap<DriveItemId, SyncedItem>,
        original: &HashMap<DriveItemId, SyncedItem>,
        local: &BTreeMap<PathBuf, LocalMetadata>,
    ) -> Plan {
        // Folder projection has already updated these paths in the scan.
        // A temporary file step must keep the original file's evidence.
        let mut moving_files = HashMap::new();
        for op in &self.dirs {
            if let Op::MoveLocal { id, from, .. } = op
                && base[id].kind != SyncedKind::Folder
                && let Some(source) = local.get(from)
            {
                moving_files.entry(id.clone()).or_insert(*source);
            }
        }
        // Preserve the actual file coordinate before a deferred folder
        // move can invalidate a projected Keep. Only local folder steps
        // change where the scan found a file.
        let mut move_sources = HashMap::new();
        if self.dirs.iter().any(|op| {
            matches!(op, Op::MoveRemote { .. })
                || matches!(op, Op::MoveLocal {id,..} if base[id].kind==SyncedKind::Folder)
        }) {
            let mut locations: HashMap<u64, Vec<&PathBuf>> = HashMap::new();
            for (p, m) in local.iter().filter(|(_, m)| !m.is_dir && m.inode != 0) {
                locations.entry(m.inode).or_default().push(p);
            }
            let conflicts: HashMap<_, _> = self
                .files
                .iter()
                .filter_map(|op| match op {
                    Op::Keep { path, reason, .. }
                        if matches!(
                            reason,
                            ConflictReason::LocalVersion
                                | ConflictReason::TypeClash
                                | ConflictReason::ReadOnly
                        ) =>
                    {
                        Some((path, *reason))
                    }
                    _ => None,
                })
                .collect();
            // The scan's view was projected through local folder moves.
            // Undo only these projections to get physical coordinates.
            let physical = |mut path: PathBuf| {
                for op in self.dirs.iter().rev() {
                    if let Op::MoveLocal { id, from, to } = op
                        && base[id].kind == SyncedKind::Folder
                        && path.starts_with(to)
                    {
                        path = replace_prefix(&path, to, from);
                    }
                }
                path
            };
            let mut deleted_aliases: HashMap<_, Vec<_>> = HashMap::new();
            for op in &self.files {
                if let Op::Keep {
                    owner: Some(id),
                    path,
                    reason: ConflictReason::RemoteDeletion,
                } = op
                {
                    deleted_aliases
                        .entry(id)
                        .or_default()
                        .push(physical(path.clone()));
                }
            }
            // These IDs do not yet have a row. A conflicting local file
            // may still occupy the path of a new provider member.
            for (id, w) in remote.iter().filter(|(id, _)| !base.contains_key(*id)) {
                move_sources.insert(
                    id.clone(),
                    MoveSource {
                        path: physical(w.path.clone()),
                        target: physical(w.path.clone()),
                        mapped: None,
                        release: None,
                        restore: None,
                        update: false,
                        deleted_aliases: Vec::new(),
                        claim: None,
                        temporary: None,
                        awaits_release: self.freed.contains(&w.path),
                        // The file currently here belongs to the departing
                        // ID. A later download cannot inherit that move.
                        scanned: if self.freed.contains(&w.path) {
                            None
                        } else {
                            local.get(&w.path).copied()
                        },
                        conflict: conflicts.get(&w.path).copied(),
                        remote_edit: false,
                    },
                );
            }
            for row in base.values() {
                // Resolve the local side independently of its provider
                // parent. A renamed file can be a planned Keep or the
                // source of a later move with unchanged size and time.
                let locations = locations
                    .get(&row.local_inode)
                    .map_or(&[][..], Vec::as_slice);
                let path = match locations {
                    [only] => *only,
                    _ => &row.path,
                };
                let conflict = conflicts
                    .get(&row.path)
                    .or_else(|| conflicts.get(path))
                    .copied()
                    .or_else(|| {
                        (locations.len() > 1
                            || (path != &row.path && local.contains_key(&row.path)))
                        .then_some(ConflictReason::LocalVersion)
                    });
                let remote_edit = row.kind != SyncedKind::Folder
                    && remote
                        .get(&row.id)
                        .is_some_and(|w| remote_changed(row, &w.item));
                let scanned = local.get(path).copied();
                let path = physical(path.clone());
                // Project the parent only. Reversing the child's own
                // rename would hide an unrelated occupant of its target.
                let target = remote
                    .get(&row.id)
                    .and_then(|w| {
                        Some(physical(w.path.parent()?.to_owned()).join(w.path.file_name()?))
                    })
                    .unwrap_or_else(|| path.clone());
                move_sources.insert(
                    row.id.clone(),
                    MoveSource {
                        path,
                        conflict,
                        target,
                        mapped: Some(physical(row.path.clone())),
                        release: None,
                        restore: None,
                        update: false,
                        deleted_aliases: deleted_aliases.remove(&row.id).unwrap_or_default(),
                        claim: None,
                        temporary: None,
                        awaits_release: false,
                        remote_edit,
                        scanned,
                    },
                );
            }
            // The folder may be held before it gets to its destination.
            // New files do not yet have a row or a move source from which
            // to recover the name seen in the physical inventory.
            for op in &mut self.files {
                if let Op::Keep {
                    owner: None, path, ..
                } = op
                {
                    *path = physical(path.clone());
                }
            }
        }
        // A projected removal must follow the move establishing its parent
        // and precede the next owner of that name. Keep the original order
        // of unrelated removals and perform directory cleanup last.
        let (removals, earlier): (Vec<_>, Vec<_>) = self
            .delete
            .into_iter()
            .partition(|op| matches!(op, Op::RemoveLocal { .. }));
        let (restore, files): (Vec<_>, Vec<_>) = self
            .files
            .into_iter()
            .partition(|op| matches!(op, Op::DownloadMissing(_)));
        let steps = removals
            .into_iter()
            .chain(self.dirs)
            .chain(restore)
            .collect();
        let (steps, stalled) = order_steps(steps, &remote, base, original);
        self.cleanup
            .sort_by_key(|(path, _)| std::cmp::Reverse(path.components().count()));
        let ops: Vec<_> = earlier
            .into_iter()
            .chain(steps)
            .chain(files)
            .chain(self.cleanup.into_iter().map(|(_, op)| op))
            .collect();
        Plan {
            stalled,
            moving_files,
            move_sources,
            folder_clashes: self.folder_clashes,
            ops,
            remote,
            deletions: self.deletions,
            tracked_files,
        }
    }
}

/// Preserve the planner's order among ready steps. A directory can be
/// created, adopted or moved into place, sometimes only after a file
/// has released its old mapping. A step aside releases that name once.
fn order_steps(
    steps: Vec<Op>,
    remote: &BTreeMap<DriveItemId, Wanted>,
    base: &BTreeMap<DriveItemId, SyncedItem>,
    original: &HashMap<DriveItemId, SyncedItem>,
) -> (Vec<Op>, Vec<Op>) {
    let mut folders = HashMap::new();
    let mut restored = HashMap::new();
    let mut releases = HashMap::new();
    // A folder already taken out locally must leave its committed
    // prefix before a local move can rebind the remaining subtree.
    let mut departures: HashMap<&Path, Vec<usize>> = HashMap::new();
    let mut targets = Vec::new();
    for (i, op) in steps.iter().enumerate() {
        if let Op::MoveRemote { id, .. } = op {
            for ancestor in original[id].path.ancestors().skip(1) {
                departures.entry(ancestor).or_default().push(i);
            }
        }
        let path = match op {
            Op::RemoveLocal { path, .. } => {
                releases.insert(path.as_path(), i);
                path
            }
            Op::MoveLocal { id, from, to } => {
                let prior = &base[id];
                let folder = prior.kind == SyncedKind::Folder;
                if folder {
                    if !folders.contains_key(from.as_path()) {
                        releases.entry(from.as_path()).or_insert(i);
                    }
                    folders.insert(to.as_path(), i);
                } else {
                    releases.entry(prior.path.as_path()).or_insert(i);
                }
                to
            }
            Op::MakeLocalDir(id) | Op::Record(id, _) | Op::DownloadMissing(id) => {
                let path = &remote[id].path;
                if !matches!(op, Op::DownloadMissing(_)) {
                    folders.insert(path.as_path(), i);
                }
                // Restoring an absent item releases its own mapping only.
                // A missing folder still owns its name, as do its children.
                if let Some(old) = base.get(id)
                    && old.path != *path
                {
                    restored.insert(old.path.as_path(), i);
                }
                path
            }
            Op::MakeRemoteDir { path, .. } | Op::MoveRemote { to: path, .. } => {
                folders.insert(path.as_path(), i);
                path
            }
            _ => unreachable!("only releases, moves and restorations are ordered here"),
        };
        targets.push(path.as_path());
    }
    let mut next = vec![Vec::new(); steps.len()];
    let mut waiting = vec![0usize; steps.len()];
    let mut ready = std::collections::BTreeSet::new();
    let mut previous = HashMap::new();
    for (i, op) in steps.iter().enumerate() {
        let mut require = |j: usize| {
            if i != j {
                next[j].push(i);
                waiting[i] += 1;
            }
        };
        for parent in targets[i].ancestors().skip(1) {
            if let Some(&j) = folders.get(parent) {
                require(j);
            }
        }
        if let Some(&j) = releases.get(targets[i]) {
            require(j);
        }
        // An existing physical move cannot assume a missing copy's
        // restoration. Such a collision still requires the identity check.
        if matches!(op, Op::MakeLocalDir(_) | Op::DownloadMissing(_))
            && let Some(&j) = restored.get(targets[i])
        {
            require(j);
        }
        if let Op::MoveLocal { id, from, to } = op {
            if let Some(exits) = departures.get(original[id].path.as_path()) {
                for &j in exits {
                    if !targets[j].starts_with(to) {
                        require(j);
                    }
                }
            }
            if let Some(j) = previous.insert(id, i) {
                require(j);
            }
            for parent in from.ancestors().skip(1) {
                if let Some(&j) = folders.get(parent)
                    && j < i
                {
                    require(j);
                }
            }
        }
        if waiting[i] == 0 {
            ready.insert(i);
        }
    }
    let mut order = Vec::new();
    while let Some(i) = ready.pop_first() {
        order.push(i);
        for &j in &next[i] {
            waiting[j] -= 1;
            if waiting[j] == 0 {
                ready.insert(j);
            }
        }
    }
    // Preserve all observations. A residual cycle is held by the caller
    // before execution, never interpreted as an absent source.
    let mut stalled = Vec::new();
    for (i, deps) in waiting.into_iter().enumerate() {
        if deps != 0 {
            stalled.push(steps[i].clone());
            order.push(i);
        }
    }
    let mut steps: Vec<_> = steps.into_iter().map(Some).collect();
    (
        order
            .into_iter()
            .map(|i| steps[i].take().expect("unique step"))
            .collect(),
        stalled,
    )
}

/// Folder moves are resolved first, shallowest first, and every path below a
/// moved folder is rewritten, so the items inside do not look moved one by one.
///
/// A move in Drive waits while a folder above it has a move pending, or while
/// its destination is a folder that is itself about to move away. Folders
/// that trade places (a cycle) cannot wait on each other: one of them steps
/// aside under a temporary name first.
fn follow_folder_moves(
    planner: &mut Planner,
    base: &mut BTreeMap<DriveItemId, SyncedItem>,
    remote: &mut BTreeMap<DriveItemId, Wanted>,
    local: &mut BTreeMap<PathBuf, LocalMetadata>,
) {
    let mut pending: Vec<DriveItemId> = base
        .values()
        .filter(|b| b.kind == SyncedKind::Folder)
        .map(|b| b.id.clone())
        .collect();
    // A folder may have three different parents. Settle its ancestors
    // in the saved, Drive and physical trees before interpreting the
    // remainder as an independent move. Keep these edges by ID so they
    // survive intermediate names and prefix changes.
    let by_path: HashMap<_, _> = pending
        .iter()
        .map(|id| (base[id].path.as_path(), id))
        .collect();
    let provider: HashMap<_, _> = remote
        .iter()
        .filter(|(_, w)| w.item.kind == ItemKind::Folder)
        .map(|(id, w)| (w.path.as_path(), id))
        .collect();
    let by_inode: HashMap<_, _> = pending
        .iter()
        .filter(|id| base[*id].local_inode != 0)
        .map(|id| (base[id].local_inode, id))
        .collect();
    let mut ancestors: HashMap<DriveItemId, HashSet<DriveItemId>> = HashMap::new();
    for id in &pending {
        let edges = ancestors.entry(id.clone()).or_default();
        edges.extend(
            base[id]
                .path
                .ancestors()
                .skip(1)
                .filter_map(|p| by_path.get(p).copied())
                .cloned(),
        );
        if let Some(w) = remote.get(id) {
            edges.extend(
                w.path
                    .ancestors()
                    .skip(1)
                    .filter_map(|p| provider.get(p).copied())
                    .cloned(),
            );
        }
    }
    for (path, meta) in local.iter().filter(|(_, m)| m.is_dir) {
        if let Some(&id) = by_inode.get(&meta.inode) {
            let edges = ancestors.entry(id.clone()).or_default();
            for parent in path.ancestors().skip(1) {
                if let Some(other) = local.get(parent).and_then(|m| by_inode.get(&m.inode))
                    && *other != id
                {
                    edges.insert((*other).clone());
                }
            }
        }
    }
    while !pending.is_empty() {
        pending.sort_by_key(|id| base[id].path.components().count());
        let prior_count = pending.len();
        // Not decided yet in this round or an earlier one.
        let mut open: HashSet<DriveItemId> = pending.iter().cloned().collect();
        // A waiting move, and the folder whose place it waits for.
        let mut waits_on: HashMap<DriveItemId, DriveItemId> = HashMap::new();
        let mut waiting = Vec::new();
        let mut progress = false;
        for id in std::mem::take(&mut pending) {
            let (b_path, inode) = (base[&id].path.clone(), base[&id].local_inode);
            let Some(w_path) = remote.get(&id).map(|w| w.path.clone()) else {
                open.remove(&id);
                continue;
            };
            if !ancestors[&id].is_disjoint(&open) {
                waiting.push(id);
                continue;
            }
            let here = local.get(&b_path).is_some_and(|m| m.is_dir);
            if w_path != b_path && here {
                // Moved in Drive.
                if !local.contains_key(&w_path) {
                    move_folder(planner, base, local, &id, &b_path, &w_path);
                    open.remove(&id);
                    progress = true;
                } else if let Some(leaving) = base
                    .values()
                    .find(|o| {
                        o.path == w_path
                            && o.kind == SyncedKind::Folder
                            && open.contains(&o.id)
                            && moves_in_drive(&o.id, base, remote, local)
                    })
                    .map(|o| o.id.clone())
                {
                    waits_on.insert(id.clone(), leaving);
                    waiting.push(id);
                } else {
                    // Something stays there: reported as a clash.
                    open.remove(&id);
                }
                continue;
            }
            open.remove(&id);
            if w_path == b_path && !here {
                // Moved locally?
                let known: HashSet<&PathBuf> = remote.values().map(|w| &w.path).collect();
                let found = local
                    .iter()
                    .find(|(path, meta)| {
                        meta.is_dir && meta.inode == inode && !known.contains(path)
                    })
                    .map(|(path, _)| path.clone());
                if let Some(to) = found {
                    if planner.renamed.contains(&id) {
                        // Both sides changed the folder name. The old
                        // prefix still owns the saved children. Keep both
                        // trees in conflict without releasing either name.
                        planner.folder_clashes.insert(id.clone(), to.clone());
                        planner.keep_for(Some(id.clone()), &b_path, ConflictReason::LocalVersion);
                        continue;
                    }
                    planner.dirs.push(Op::MoveRemote {
                        id: id.clone(),
                        to: to.clone(),
                    });
                    for w in remote.values_mut() {
                        w.path = replace_prefix(&w.path, &b_path, &to);
                    }
                    for b in base.values_mut() {
                        b.path = replace_prefix(&b.path, &b_path, &to);
                    }
                }
            }
        }
        pending = waiting;
        if pending.is_empty() || progress || pending.len() < prior_count {
            continue;
        }
        // Nothing could move: folders trading places, unless what they wait
        // for will not leave after all.
        let Some(id) = on_cycle(&pending, &waits_on) else {
            break;
        };
        let from = base[&id].path.clone();
        let aside = aside_path(&from, &id, &|path| {
            local.contains_key(path) || remote.values().any(|w| w.path == path)
        });
        move_folder(planner, base, local, &id, &from, &aside);
    }
}

/// Whether a tracked folder that is here moved in Drive.
fn moves_in_drive(
    id: &DriveItemId,
    base: &BTreeMap<DriveItemId, SyncedItem>,
    remote: &BTreeMap<DriveItemId, Wanted>,
    local: &BTreeMap<PathBuf, LocalMetadata>,
) -> bool {
    let path = &base[id].path;
    remote.get(id).is_some_and(|w| &w.path != path) && local.get(path).is_some_and(|m| m.is_dir)
}

/// Plans a local folder move and rewrites every path below it.
fn move_folder(
    planner: &mut Planner,
    base: &mut BTreeMap<DriveItemId, SyncedItem>,
    local: &mut BTreeMap<PathBuf, LocalMetadata>,
    id: &DriveItemId,
    from: &Path,
    to: &Path,
) {
    planner.dirs.push(Op::MoveLocal {
        id: id.clone(),
        from: from.to_owned(),
        to: to.to_owned(),
    });
    rename_prefix(local, from, to);
    for b in base.values_mut() {
        b.path = replace_prefix(&b.path, from, to);
    }
}

/// A waiting folder move that is part of a cycle of moves waiting on each
/// other, if there is one.
fn on_cycle(
    waiting: &[DriveItemId],
    waits_on: &HashMap<DriveItemId, DriveItemId>,
) -> Option<DriveItemId> {
    waiting.iter().find_map(|start| {
        let mut seen = HashSet::from([start]);
        let mut current = start;
        while let Some(next) = waits_on.get(current) {
            if !seen.insert(next) {
                return Some(next.clone());
            }
            current = next;
        }
        None
    })
}

/// An occupied path is not a new file. Check both ends of a move before
/// the planner can interpret them as an independent deletion and update.
/// Keep a lone atomic save eligible for normal content verification.
fn occupied_moves(
    base: &BTreeMap<DriveItemId, SyncedItem>,
    local: &BTreeMap<PathBuf, LocalMetadata>,
    held_moves: &HashMap<DriveItemId, PathBuf>,
) -> HashSet<DriveItemId> {
    let files = || {
        base.values()
            .filter(|b| b.kind != SyncedKind::Folder && b.local_inode != 0)
    };
    let mut missing = Vec::new();
    let mut replaced = Vec::new();
    let mut changed = Vec::new();
    let mut incoming = HashSet::new();
    for b in files() {
        match local.get(&b.path) {
            None if held_moves.contains_key(&b.id) => {}
            None => missing.push(&b.id),
            Some(meta) if meta.is_dir || meta.inode != b.local_inode => {
                replaced.push(&b.id);
                if !meta.is_dir && meta.inode != 0 {
                    incoming.insert(meta.inode);
                }
            }
            // A recreated source may reuse the inode after the edit moved.
            Some(meta) if !unchanged(b, meta) => changed.push(&b.id),
            _ => {}
        }
    }
    if replaced.is_empty() && (missing.is_empty() || changed.is_empty()) {
        return HashSet::new();
    }
    // A cross-item rename or hard link can leave the old name in place.
    let mut held: HashSet<_> = files()
        .filter(|b| incoming.contains(&b.local_inode))
        .map(|b| b.id.clone())
        .collect();
    if !held.is_empty() || !missing.is_empty() || replaced.len() + changed.len() > 1 {
        // With a save-by-replacement the source inode may already be gone.
        // Preserve both records until the destination can be identified.
        held.extend(missing.into_iter().chain(replaced).chain(changed).cloned());
    }
    held
}

/// Quarantine a missing subtree when a descendant still has a possible
/// local destination. Atomic saves can erase inode evidence. Keep ambiguous
/// paths out of the new-upload pass and retain the original SQLite records.
fn hold_moved_children(
    planner: &mut Planner,
    base: &mut BTreeMap<DriveItemId, SyncedItem>,
    remote: &mut BTreeMap<DriveItemId, Wanted>,
    local: &BTreeMap<PathBuf, LocalMetadata>,
) {
    let folders: Vec<_> = base
        .values()
        .filter(|b| {
            b.kind == SyncedKind::Folder
                && !local.contains_key(&b.path)
                && remote.get(&b.id).is_some_and(|w| w.path == b.path)
        })
        .map(|b| (b.path.clone(), b.local_inode))
        .collect();
    if folders.is_empty() {
        return;
    }
    let original: HashMap<_, _> = base.values().map(|b| (&b.path, b)).collect();
    let remote_paths: HashSet<_> = remote.values().map(|w| &w.path).collect();
    // A rename can replace a different tracked file. An atomic save can
    // also change the inode. Neither name nor path grants write authority.
    let mut candidates: HashSet<&PathBuf> = local
        .iter()
        .filter_map(|(path, meta)| {
            let prior = original.get(path);
            prior
                .is_none_or(|b| {
                    b.local_inode == 0
                        || meta.inode != b.local_inode
                        || meta.is_dir != (b.kind == SyncedKind::Folder)
                        || (!meta.is_dir && !unchanged(b, meta))
                })
                .then_some(path)
        })
        .collect();
    let mut held = HashSet::new();
    for (folder, inode) in folders {
        if inode != 0
            && candidates.iter().any(|path| {
                !remote_paths.contains(*path)
                    && !original.contains_key(*path)
                    && local[*path].is_dir
                    && local[*path].inode == inode
            })
        {
            continue; // An ordinary whole-folder move is handled separately.
        }
        let identities: HashSet<_> = base
            .values()
            .filter(|b| b.path != folder && b.path.starts_with(&folder))
            .map(|b| b.local_inode)
            .collect();
        if identities.is_empty() {
            continue;
        }
        candidates.extend(
            local
                .iter()
                .filter(|(_, meta)| meta.inode != 0 && identities.contains(&meta.inode))
                .map(|(path, _)| path),
        );
        if candidates.is_empty() && !identities.contains(&0) {
            continue;
        }
        planner.keep_for(
            base.values()
                .find(|row| row.path == folder)
                .map(|row| row.id.clone()),
            &folder,
            ConflictReason::DeletionUnconfirmed,
        );
        held.extend(
            base.values()
                .filter(|b| b.path.starts_with(&folder))
                .map(|b| b.id.clone()),
        );
        held.extend(
            remote
                .iter()
                .filter(|(_, w)| w.path.starts_with(&folder))
                .map(|(id, _)| id.clone()),
        );
    }
    if held.is_empty() {
        return;
    }
    held.extend(
        base.values()
            .filter(|b| candidates.contains(&b.path))
            .map(|b| b.id.clone()),
    );
    held.extend(
        remote
            .iter()
            .filter(|(_, w)| candidates.contains(&w.path))
            .map(|(id, _)| id.clone()),
    );
    for path in local.keys().filter(|path| candidates.contains(*path)) {
        planner.keep(path, ConflictReason::LocalVersion);
    }
    for id in held {
        if let Some(item) = base.remove(&id) {
            planner.claimed.insert(item.path);
        }
        remote.remove(&id);
    }
}

/// A folder deleted locally goes to the trash as one item, but only if all
/// of it is gone and nothing in it changed in Drive meanwhile (that change
/// would be lost). Returns the items handled here.
fn trash_deleted_folders(
    planner: &mut Planner,
    base: &BTreeMap<DriveItemId, SyncedItem>,
    remote: &BTreeMap<DriveItemId, Wanted>,
    local: &BTreeMap<PathBuf, LocalMetadata>,
    missing: MissingFiles,
) -> HashSet<DriveItemId> {
    let mut handled = HashSet::new();
    if missing == MissingFiles::Restore {
        return handled;
    }
    let mut folders: Vec<&SyncedItem> = base
        .values()
        .filter(|b| b.kind == SyncedKind::Folder && !local.contains_key(&b.path))
        .filter(|b| remote.get(&b.id).is_some_and(|w| w.path == b.path))
        .collect();
    folders.sort_by_key(|b| b.path.components().count());
    let mut protected = Vec::<PathBuf>::new();
    for folder in folders {
        if handled.contains(&folder.id) || protected.iter().any(|p| folder.path.starts_with(p)) {
            continue; // Inside a folder already trashed.
        }
        let inside = |path: &Path| path != folder.path && path.starts_with(&folder.path);
        let tracked: Vec<&SyncedItem> = base.values().filter(|b| inside(&b.path)).collect();
        let untouched = tracked.iter().all(|b| {
            !local.contains_key(&b.path)
                && remote.get(&b.id).is_some_and(|w| {
                    w.path == b.path
                        && w.selection == b.selection
                        && !remote_changed(b, &w.item)
                        && !planner.renamed.contains(&b.id)
                        && shortcut_refresh(b, &w.item).is_none()
                })
        });
        let added_in_drive = remote.iter().any(|(id, w)| {
            inside(&w.path)
                && !base
                    .get(id)
                    .is_some_and(|prior| prior.path == w.path && prior.selection == w.selection)
        });
        if !untouched
            || added_in_drive
            || planner.renamed.contains(&folder.id)
            || remote_changed(folder, &remote[&folder.id].item)
        {
            protected.push(folder.path.clone());
            planner.keep_for(
                Some(folder.id.clone()),
                &folder.path,
                ConflictReason::DeletionUnconfirmed,
            );
            for b in tracked {
                if !remote.contains_key(&b.id) && !local.contains_key(&b.path) {
                    // Incomplete provider trees never authorize forgetting an identity.
                    handled.insert(b.id.clone());
                }
                if b.kind != SyncedKind::Folder
                    && !local.contains_key(&b.path)
                    && remote.get(&b.id).is_some_and(|w| w.path == b.path)
                {
                    handled.insert(b.id.clone());
                    planner.files.push(Op::DownloadMissing(b.id.clone()));
                }
            }
            continue;
        }
        planner.deletions += tracked
            .iter()
            .filter(|b| b.kind != SyncedKind::Folder)
            .count();
        planner.delete.push(Op::Trash(folder.id.clone()));
        handled.insert(folder.id.clone());
        for b in tracked {
            handled.insert(b.id.clone());
        }
    }
    handled
}

fn root_of<'r>(roots: &'r [Root], path: &Path) -> Option<&'r Root> {
    roots
        .iter()
        .filter(|root| path.starts_with(&root.path))
        .max_by_key(|root| root.path.components().count())
}

pub(super) fn replace_prefix(path: &Path, from: &Path, to: &Path) -> PathBuf {
    match path.strip_prefix(from) {
        Ok(rest) if rest.as_os_str().is_empty() => to.to_owned(),
        Ok(rest) => to.join(rest),
        Err(_) => path.to_owned(),
    }
}

pub(super) fn rename_prefix(local: &mut BTreeMap<PathBuf, LocalMetadata>, from: &Path, to: &Path) {
    let moved: Vec<PathBuf> = local
        .keys()
        .filter(|p| p.starts_with(from))
        .cloned()
        .collect();
    for path in moved {
        if let Some(meta) = local.remove(&path) {
            local.insert(replace_prefix(&path, from, to), meta);
        }
    }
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
