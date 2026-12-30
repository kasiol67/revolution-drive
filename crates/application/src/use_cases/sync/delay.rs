//! Bind the delay to an operation version, including moves and their dependencies.
use super::*;
use crate::ports::{PortError, SyncedKind};
use conflicts::expand_moves;
use plan::{Op, op_item};
use remote::provider_descendants;
use std::path::Path;
impl Prepared {
    pub(super) fn hold(&mut self, waiting: &crate::mass_changes::Waiting) {
        if waiting.is_empty() {
            return;
        }
        let mut paths = HashSet::new();
        for (step, op) in self
            .observation
            .batch
            .steps
            .iter()
            .zip(&self.observation.operations)
        {
            if waiting.contains(&step.version) {
                paths.extend(plan::op_path(op, &self.plan.remote));
                if let Some(id) = plan::op_item(op) {
                    paths.extend(self.state.get(id).map(|s| s.path.clone()));
                    paths.extend(self.plan.remote.get(id).map(|w| w.path.clone()));
                }
                if let plan::Op::MoveLocal { from, .. } = op {
                    paths.insert(from.clone());
                }
            }
        }
        // Creating a prerequisite can advance a mapped parent to a new
        // prefix or replace a local parent identity with an allocated ID.
        // Keep both coordinates stable until the dependent step is ready.
        loop {
            let count = paths.len();
            expand_moves(
                &self.plan,
                &mut paths,
                &self.state,
                &HashSet::new(),
                &self.protected,
            );
            for op in &self.plan.ops {
                if !matches!(
                    op,
                    plan::Op::MakeLocalDir(_)
                        | plan::Op::MakeRemoteDir { .. }
                        | plan::Op::DownloadMissing(_)
                ) {
                    continue;
                }
                let endpoints = [
                    plan::op_path(op, &self.plan.remote),
                    plan::op_item(op)
                        .and_then(|id| self.state.get(id))
                        .map(|s| s.path.clone()),
                ];
                if endpoints
                    .iter()
                    .flatten()
                    .any(|root| paths.iter().any(|p| p.starts_with(root)))
                {
                    paths.extend(endpoints.into_iter().flatten());
                }
            }
            if paths.len() == count {
                break;
            }
        }
        let before = self.plan.ops.len();
        defer_moves(
            &mut self.plan,
            paths,
            &self.state,
            &HashSet::new(),
            &self.protected,
        );
        // Some real steps (e.g. a folder with a filtered sibling)
        // are already blocked by other rules. Include them once.
        self.report.delayed = (before - self.plan.ops.len()).max(waiting.len());
    }
}

pub(super) fn normalized(mut w: remote::Wanted) -> remote::Wanted {
    if matches!(&w.item.kind,ItemKind::File{md5:Some(d),..} if !d.is_empty()) {
        w.item.modified = std::time::UNIX_EPOCH;
    }
    w
}

/// A failed read and an absent entry must never produce the same version.
pub(super) struct LocalVersion {
    entry: Result<Option<crate::ports::LocalMetadata>, ()>,
    digest: Option<String>,
    parent: Option<(u64, u64)>,
}

impl LocalVersion {
    pub(super) fn read(
        fs: &impl LocalFileSystem,
        dir: &Path,
        op: &Op,
        step: &crate::mass_changes::PlannedChange,
        move_bytes: &mut HashMap<(u64, u64), String>,
    ) -> Result<Self, AppError> {
        let physical = match op {
            Op::MoveRemote { to, .. } => to.as_path(),
            _ => Path::new(&step.from),
        };
        let path = dir.join(physical);
        let entry = fs.metadata(&path).map_err(|_| ());
        let digest = if let Ok(Some(meta)) = entry
            && !meta.is_dir
        {
            let hash = if let Some((source, digest)) = &step.local_source {
                if source != &meta {
                    return Err(AppError::Storage(PortError::isolation()));
                }
                digest.clone()
            } else {
                fs.cleanup_digest(&path).map_err(AppError::Storage)?
            };
            move_bytes.insert((meta.device, meta.inode), hash.clone());
            Some(hash)
        } else {
            None
        };
        let parent = path
            .parent()
            .and_then(|p| fs.metadata(p).ok().flatten())
            .map(|m| (m.device, m.inode));
        Ok(Self {
            entry,
            digest,
            parent,
        })
    }
}

/// Compute a process-independent version of the logical change. In particular
/// mtime alone does not distinguish two observations of the same local bytes.
pub(super) fn mirror_version(
    local: &LocalVersion,
    op: &Op,
    step: &crate::mass_changes::PlannedChange,
    plan: &super::plan::Plan,
    state: &HashMap<DriveItemId, SyncedItem>,
    reviewed: &HashMap<DriveItemId, crate::ports::Reviewed>,
) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let id = op_item(op);
    let known = id.and_then(|id| state.get(id));
    let remote = id
        .and_then(|id| plan.remote.get(id))
        .cloned()
        .map(normalized);
    let review = id.and_then(|id| reviewed.get(id));
    let mut sha = Sha256::new();
    sha.update(format!(
        "{:?}",
        (
            &step.action,
            step.incoming,
            id,
            &step.parent,
            step.local_parent,
            &step.from,
            &step.to,
            &step.name,
            &remote,
            known,
            review
        )
    ));
    if let Some(s) = known
        && s.kind == SyncedKind::Folder
    {
        // Keep full provider revisions in the receipt. A timestamp alone is
        // not a different member when Drive also supplies a byte digest.
        let mut members = state
            .values()
            .filter(|r| r.path.starts_with(&s.path))
            .collect::<Vec<_>>();
        members.sort_by_key(|r| r.id.as_str());
        for r in members {
            sha.update(format!(
                "{:?}",
                (r, plan.remote.get(&r.id).cloned().map(normalized))
            ));
        }
        if remote
            .as_ref()
            .is_some_and(|w| w.item.kind == ItemKind::Folder)
        {
            for child in provider_descendants(&plan.remote, &s.id) {
                sha.update(format!("{:?}", normalized(plan.remote[&child].clone())));
            }
        }
    }
    // Preserve the existing byte order and representation across upgrades.
    match local.entry {
        Err(()) => sha.update(b"inaccessible"),
        Ok(Some(meta)) => {
            sha.update(format!("{:?}", (meta.device, meta.inode, meta.is_dir)));
            if let Some(digest) = &local.digest {
                sha.update(digest);
            }
        }
        Ok(None) => {}
    }
    if let Some(parent) = local.parent {
        sha.update(format!("{parent:?}"));
    }
    sha.finalize().into()
}
