//! Build per-rule observation keys independently of the dispatch deadline.
use super::*;
use delay::normalized;
use plan::replace_prefix;
use remote::Wanted;
use std::path::Path;
// Use the very same suffix as the classifier, including the
// distinction between "name" and "name.". A new stem changes the
// rename observation and plan, but does not refresh the suffix window.
pub(super) fn extension_key(title: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let suffix = crate::ports::Change::extension(title.as_bytes());
    Sha256::new()
        .chain_update([u8::from(suffix.is_some())])
        .chain_update(suffix.unwrap_or_default())
        .finalize()
        .into()
}

/// Reclassification must neither age an authorization nor refresh a counter.
/// Only the changing side supplies the evidence. A folder operation and
/// individual holds on its children describe the same missing files.
pub(super) fn detection_keys(
    batch: &mut crate::mass_changes::MirrorBatch,
    listed: &BTreeMap<DriveItemId, Wanted>,
    state: &HashMap<DriveItemId, SyncedItem>,
) -> Result<(), AppError> {
    use crate::ports::Change;
    use sha2::{Digest, Sha256};
    for (file, kind) in &mut batch.files {
        // Apply the same alias to every observation of this ID,
        // including descendants carried by moves in either direction.
        if file.namespace == "item"
            && let Some((device, inode)) = batch
                .titles
                .provider
                .get(&(file.drive.clone(), file.identity.clone()))
                .and_then(|row| row.creation_echo)
        {
            file.count_creation(device, inode)
                .map_err(AppError::Storage)?;
        }
        let Some(step) = &file.plan else { continue };
        if *kind == Change::Addition
            && (file.namespace == "local"
                && batch.titles.local.contains_key(&file.tag(&batch.owner))
                || file.namespace == "item"
                    && step.incoming
                    && batch
                        .titles
                        .provider
                        .get(&(file.drive.clone(), file.identity.clone()))
                        .is_some_and(|t| t.mapped_inode.is_none() && t.pending.is_some()))
        {
            file.material = Some(crate::ports::MassFile::pending_addition(
                &file.tag(&batch.owner),
            ));
            continue;
        }
        let mut key = Sha256::new()
            .chain_update(b"mirror-member-v1")
            .chain_update(file.tag(&batch.owner))
            .chain_update([*kind as u8, step.incoming as u8]);
        let id = DriveItemId::new(file.identity.clone());
        match *kind {
            Change::Extension => {
                let suffix = if step.incoming {
                    listed.get(&id).map(|w| extension_key(&w.item.name))
                } else if step.action == "held" {
                    // Saved during classification, before local projection
                    // or the provider's independent name could replace it.
                    file.material
                } else {
                    step.name.as_deref().map(extension_key)
                };
                let Some(suffix) = suffix else {
                    continue;
                };
                key.update(suffix);
            }
            Change::Deletion => {}
            _ if step.incoming => {
                let Some(w) = listed.get(&id) else { continue };
                match *kind {
                    Change::Replacement => {
                        key.update(format!("{:?}", normalized(w.clone()).item.kind))
                    }
                    Change::Addition => key.update(format!("{:?}", normalized(w.clone()))),
                    // Moving a parent changes the combined count, but
                    // does not change any child's title or extension.
                    Change::Rename => key.update(&w.item.name),
                    _ => {
                        if let Some(ancestors) = file.material {
                            key.update(ancestors);
                        }
                        key.update(format!("{:?}", (&w.path, &w.item.name, &w.item.parents)));
                    }
                }
                if matches!(kind, Change::Replacement)
                    && !matches!(&w.item.kind,ItemKind::File{md5:Some(d),..} if !d.is_empty())
                {
                    key.update(format!("{:?}", w.item.modified));
                }
            }
            Change::Addition if file.namespace == "local" => {
                let digest = step
                    .local_source
                    .as_ref()
                    .map_or(&step.source, |(_, hash)| hash);
                key.update(format!("{:?}", (&step.from, digest)));
            }
            Change::Addition => continue,
            Change::Replacement => {
                let Some((m, digest)) = &step.local_source else {
                    continue;
                };
                key.update(format!("{:?}", (m.device, m.inode, m.size, digest)));
                let material = key.finalize().into();
                file.material = Some(material);
                // Link only the checked local version to its observation age.
                // A filter must not keep a deadline or an unrelated member.
                if file.namespace == "item"
                    && let Some(saved) = state.get(&id)
                    && let Some(title) = batch.titles.local.get_mut(
                        &observation::LocalVersions::key(&batch.owner, &file.drive, saved)?,
                    )
                    && &title.digest == digest
                {
                    title.replacement_age = Some(material);
                }
                continue;
            }
            _ => {
                let path = if step.action == "held" {
                    PathBuf::from(&step.from)
                } else if step.item.as_ref() == Some(&file.identity) {
                    PathBuf::from(&step.to)
                } else if let Some(s) = state.get(&id) {
                    replace_prefix(&s.path, Path::new(&step.from), Path::new(&step.to))
                } else {
                    continue;
                };
                if matches!(kind, Change::Rename) {
                    key.update(path.file_name().unwrap_or_default().as_encoded_bytes());
                } else {
                    key.update(format!("{path:?}"));
                }
            }
        }
        file.material = Some(key.finalize().into());
    }
    Ok(())
}
