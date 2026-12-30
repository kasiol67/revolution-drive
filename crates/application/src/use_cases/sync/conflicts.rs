//! Preserve both versions and hold dependent operations as one decision.
use super::*;
pub(super) fn reason_key(reason: ConflictReason) -> &'static str {
    match reason {
        ConflictReason::LocalVersion => "local-version",
        ConflictReason::DeletionUnconfirmed => "deletion-unconfirmed",
        ConflictReason::TypeClash => "type-clash",
        ConflictReason::CannotDelete => "cannot-delete",
        ConflictReason::ReadOnly => "read-only",
        ConflictReason::RemoteDeletion => "remote-deletion",
    }
}

struct ConflictSource<'a> {
    item: Option<&'a DriveItemId>,
    saved: Option<&'a SyncedItem>,
    physical: &'a PathBuf,
    reason: ConflictReason,
}

impl Prepared {
    /// Resolve ownership against the original plan, before persisting any
    /// new hold. A projected destination is not the physical conflict source.
    fn conflict_source<'a>(&'a self, op: &'a plan::Op) -> Option<ConflictSource<'a>> {
        let plan::Op::Keep {
            owner,
            path,
            reason,
        } = op
        else {
            return None;
        };
        if matches!(
            reason,
            ConflictReason::CannotDelete | ConflictReason::DeletionUnconfirmed
        ) {
            return None;
        }

        let saved = owner
            .as_ref()
            .and_then(|id| self.state.get(id))
            .or_else(|| self.state.values().find(|s| s.path == *path));
        let item = owner.as_ref().or_else(|| saved.map(|s| &s.id)).or_else(|| {
            self.plan
                .remote
                .values()
                .find(|w| w.path == *path)
                .map(|w| &w.item.id)
        });
        let physical = item
            .and_then(|id| self.plan.move_sources.get(id))
            .filter(|s| s.scanned.is_some())
            .map(|s| &s.path)
            .unwrap_or(path);
        // A pending operation may explain the discrepancy at either
        // end. Only a positive reconciliation can settle it.
        if self.protected.iter().any(|h| h.protects(item, physical)) {
            return None;
        }
        Some(ConflictSource {
            item,
            saved,
            physical,
            reason: *reason,
        })
    }

    pub(super) fn remember_conflicts(
        &mut self,
        fs: &impl LocalFileSystem,
        journal: &dyn crate::ports::Journal,
    ) -> Result<(), AppError> {
        for (hold, revision) in &self.returned_holds {
            journal
                .conflict(
                    &self.observation.batch.owner,
                    hold.item.as_ref(),
                    &hold.path,
                    &hold.reason,
                    revision,
                )
                .map_err(AppError::Storage)?;
        }
        let mut discovered = Vec::new();
        for op in &self.plan.ops {
            let Some(ConflictSource {
                item,
                saved,
                physical,
                reason,
            }) = self.conflict_source(op)
            else {
                continue;
            };
            let absolute = self.dir.join(physical);
            let meta = fs.metadata(&absolute).ok().flatten();
            let inode = meta.map_or(0, |m| m.inode);
            let digest = if meta.is_some_and(|m| !m.is_dir) {
                fs.cleanup_digest(&absolute).ok()
            } else {
                None
            };
            let revision = format!(
                "inode={inode}:digest={}:{}",
                digest.as_deref().unwrap_or_default(),
                saved.map(SyncedItem::revision).unwrap_or_default()
            );
            let key = conflicts::reason_key(reason);
            journal
                .conflict(
                    &self.observation.batch.owner,
                    item,
                    physical,
                    key,
                    &revision,
                )
                .map_err(AppError::Storage)?;
            discovered.push(crate::ports::ConflictHold {
                item: item.cloned(),
                path: physical.clone(),
                inode,
                digest,
                reason: key.into(),
            });
            // The held parent may prevent this Keep from ever reaching
            // the executor. Report the same physical path we persist.
            if !self
                .report
                .conflicts
                .iter()
                .any(|c| c.path == absolute && c.reason == reason)
            {
                self.report.conflict(absolute, reason);
            }
        }
        // Install together so a new parent hold cannot mask an
        // independent child in the same scan.
        self.plan.ops.retain(|op| {
            let plan::Op::Keep {
                owner,
                path,
                reason,
            } = op
            else {
                return true;
            };
            !discovered.iter().any(|h| {
                h.reason == conflicts::reason_key(*reason)
                    && (h.path == *path || owner.is_some() && owner == &h.item)
            })
        });
        self.protected.extend(discovered);
        Ok(())
    }
}
// If a move is withheld, neither endpoint can be used as evidence
// for another move, a child upload, a download or a mapping change.
pub(super) fn expand_moves(
    plan: &plan::Plan,
    deferred: &mut HashSet<PathBuf>,
    state: &HashMap<DriveItemId, SyncedItem>,
    hidden: &HashSet<PathBuf>,
    protected: &[crate::ports::ConflictHold],
) {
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
                overlaps(p, hidden)
                    || overlaps(p, deferred)
                    || protected.iter().any(|h| h.protects(Some(id), p))
            }) {
                deferred.extend(endpoints.into_iter().flatten().cloned());
            }
        }
        if deferred.len() == count {
            break;
        }
    }
}
pub(super) fn defer_moves(
    plan: &mut plan::Plan,
    mut deferred: HashSet<PathBuf>,
    state: &HashMap<DriveItemId, SyncedItem>,
    hidden: &HashSet<PathBuf>,
    protected: &[crate::ports::ConflictHold],
) {
    let overlaps = |p: &std::path::Path, paths: &HashSet<PathBuf>| {
        paths.iter().any(|h| h.starts_with(p) || p.starts_with(h))
    };
    expand_moves(plan, &mut deferred, state, hidden, protected);
    // Preserve conflicts at the actual location even when a preceding
    // directory move and all of its dependent writes have to wait.
    let mut conflicts = Vec::new();
    plan.ops.retain(|op| {
        if let plan::Op::Keep {
            owner,
            path,
            reason,
        } = op
            && deferred.iter().any(|root| path.starts_with(root))
        {
            let id = owner
                .clone()
                .or_else(|| {
                    state
                        .values()
                        .find(|row| row.path == *path)
                        .map(|row| row.id.clone())
                })
                .or_else(|| {
                    plan.remote
                        .iter()
                        .find(|(_, w)| w.path == *path)
                        .map(|(id, _)| id.clone())
                });
            let actual = id
                .as_ref()
                .and_then(|id| {
                    plan.move_sources
                        .get(id)
                        .filter(|s| s.scanned.is_some())
                        .map(|s| &s.path)
                })
                .unwrap_or(path);
            conflicts.push(plan::Op::Keep {
                owner: id,
                path: actual.clone(),
                reason: *reason,
            });
            return false;
        }
        true
    });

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
                || (destructive && (overlaps(p, hidden) || overlaps(p, &deferred)))
        };
        !(plan::op_path(op, &plan.remote)
            .as_ref()
            .is_some_and(touches)
            || plan::op_item(op)
                .and_then(|id| state.get(id))
                .is_some_and(|s| touches(&s.path))
            || matches!(op,plan::Op::MoveLocal{from,..} if touches(from)))
    });
    plan.ops.extend(conflicts);
}

use crate::ports::Intent;
use remote::Wanted;
pub(super) fn copy_intent(
    owner: &revolution_drive_domain::AccountId,
    row: &Wanted,
    decision: &crate::ports::Reviewed,
    digest: &str,
) -> Intent {
    Intent {
        route: Vec::new(),
        source: None,
        account: owner.clone(),
        drive: row.drive.clone(),
        item: Some(row.item.id.clone()),
        parent: row.item.parents.first().cloned(),
        replacement: None,
        provider_name: Some(row.item.name.clone()),
        action: "review-copy".into(),
        path: super::sibling(&row.path, digest),
        revision: decision.evidence.clone(),
        stage: None,
        digest: Some(digest.to_owned()),
        version: None,
    }
}
