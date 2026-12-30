//! Keep previous observations separate from confirmed pairs and in-flight work.
use super::*;
use crate::mass_changes::MirrorTitles;
use crate::ports::{Change, LocalMetadata, PortError, SyncedKind};
use fingerprint::{shortcut_digest, shortcut_refresh};
use remote::Wanted;
use revolution_drive_domain::{DriveItem, local_name::drive_name};
use std::path::Path;

/// Keys are scoped to one account. Reservations can preserve evidence,
/// but cannot manufacture an observation or match a local file.
pub(super) struct Reservations(HashSet<(String, String)>);
impl Reservations {
    pub(super) fn contains(&self, w: &Wanted) -> bool {
        self.0.contains(&(w.drive.clone(), w.item.id.to_string()))
    }

    pub(super) fn from_pending(ops: &[crate::ports::Operation]) -> Self {
        Self(
            ops.iter()
                .filter(|op| {
                    op.intent.stage.is_none()
                        && matches!(op.intent.action.as_str(), "create" | "mkdir")
                })
                .filter_map(|op| Some((op.intent.drive.clone(), op.planned.as_ref()?.to_string())))
                .collect(),
        )
    }
}
/// Retain only evidence that this inventory cannot retire.
pub(super) struct Retention<'a> {
    pub(super) reservations: &'a Reservations,
    pub(super) state: &'a HashMap<DriveItemId, SyncedItem>,
    pub(super) inactive: &'a HashSet<DriveItemId>,
    pub(super) observed: &'a HashSet<DriveItemId>,
    pub(super) listed: &'a BTreeMap<DriveItemId, Wanted>,
    pub(super) hidden: &'a HashSet<PathBuf>,
    pub(super) inventory: &'a BTreeMap<PathBuf, LocalMetadata>,
    pub(super) excluded_folders: &'a [PathBuf],
}
impl Retention<'_> {
    pub(super) fn retain(self, next: &mut MirrorTitles, titles: MirrorTitles) {
        let Self {
            reservations,
            state,
            inactive,
            observed,
            listed,
            hidden,
            inventory,
            excluded_folders,
        } = self;
        // A missing listing is not a retired mapping. Keep the last
        // raw name across absence, including a return to the same
        // projected leaf. Omitted selections are retained by the store.
        // The local scan must not descend into suspended folders.
        // Keep the last eligible source without opening hidden bytes.
        let hidden_directories: HashSet<_> = hidden
            .iter()
            .filter_map(|path| {
                inventory
                    .get(path)
                    .filter(|m| m.is_dir && m.inode != 0)
                    .map(|m| (m.device, m.inode))
            })
            .collect();
        for (tag, prior) in titles.local {
            if prior
                .ancestors
                .iter()
                .any(|(device, inode, _)| hidden_directories.contains(&(*device, *inode)))
                || excluded_folders
                    .iter()
                    .any(|dir| std::path::Path::new(&prior.path).starts_with(dir))
            {
                next.local.entry(tag).or_insert(prior);
            }
        }
        for (key, names) in titles.provider {
            let id = DriveItemId::new(key.1.clone());
            if state.contains_key(&id)
                || reservations.0.contains(&key)
                || inactive.contains(&id)
                || (observed.contains(&id) && !listed.contains_key(&id))
            {
                next.provider.entry(key).or_insert(names);
            }
        }
    }
}

/// A parent change can accompany a name change. Neither implies a
/// mapping, and only the file's own title determines its extension.
#[derive(Clone, Copy, Default)]
pub(super) struct Transition {
    pub(super) title: Option<Change>,
    pub(super) parent: bool,
}
impl Transition {
    pub(super) fn movement(self) -> Option<Change> {
        self.title.or(self.parent.then_some(Change::Move))
    }
}
#[derive(Default)]
pub(super) struct ProviderFacts {
    pub(super) renamed: HashSet<DriveItemId>,
    changes: HashMap<DriveItemId, Transition>,
}
impl ProviderFacts {
    pub(super) fn classify(
        listed: &BTreeMap<DriveItemId, Wanted>,
        state: &HashMap<DriveItemId, SyncedItem>,
        titles: &MirrorTitles,
        pending: &HashMap<DriveItemId, PendingFile>,
    ) -> Self {
        let mut facts = Self::default();
        for (id, w) in listed {
            let Some(prior) = titles.provider.get(&(w.drive.clone(), id.to_string())) else {
                continue;
            };
            if state
                .get(id)
                .and_then(|s| prior.mapped(s))
                .is_some_and(|raw| raw != w.item.name)
            {
                facts.renamed.insert(id.clone());
            }
            let title = prior.names.first().and_then(|(_, raw)| {
                (raw != &w.item.name).then(|| Change::provider_movement(raw, &w.item.name))
            });
            let parent = matches!(w.item.parents.as_slice(),[only] if prior.parent.as_deref().is_some_and(|p|p!=only.as_str()));
            // The first exact result of our own folder move does not move
            // the children a second time. A later return is independent.
            if w.item.kind == ItemKind::Folder
                && let Some(effect) = pending.get(id)
                && effect.outgoing_move
                && effect.destination.as_ref() == Some(&w.path)
                && let Some((drive, parent_id, raw)) = &effect.coordinate
                && drive == &w.drive
                && *raw == w.item.name
                && w.item.parents.as_slice() == std::slice::from_ref(parent_id)
                && let Some(op) = &effect.move_id
                && prior
                    .observed_move
                    .as_ref()
                    .is_none_or(|(last, _)| last != op)
            {
                continue;
            }
            if title.is_some() || parent {
                facts
                    .changes
                    .insert(id.clone(), Transition { title, parent });
            }
        }
        facts
    }
    /// One interpretation of the visible provider route for every file.
    /// Ambiguous edges can withhold work but cannot prove a movement.
    pub(super) fn changed_ancestors<'a>(
        &self,
        listed: &'a BTreeMap<DriveItemId, Wanted>,
        w: &'a Wanted,
    ) -> Vec<&'a Wanted> {
        let mut current = w;
        let mut changed = Vec::new();
        let mut visited = HashSet::new();
        // Overlapping selections can give consecutive folders different roots.
        // Follow only observed edges on this drive. This grants no dispatch rights.
        while let [parent] = current.item.parents.as_slice()
            && visited.insert(parent)
            && let Some(folder) = listed.get(parent)
            && folder.item.kind == ItemKind::Folder
            && folder.drive == w.drive
        {
            if self.change(parent).movement().is_some() {
                changed.push(folder);
            }
            current = folder;
        }
        changed.sort_by_key(|folder| &folder.item.id);
        changed
    }

    pub(super) fn change(&self, id: &DriveItemId) -> Transition {
        self.changes.get(id).copied().unwrap_or_default()
    }
}
pub(super) fn destination_name(to: &Path, wanted: &Wanted, saved: Option<&SyncedItem>) -> String {
    if saved.is_some_and(|s| to.file_name() == s.path.file_name())
        && to.file_name().and_then(|n| n.to_str()).is_some_and(|leaf| {
            leaf == revolution_drive_domain::local_name::local_name(
                &wanted.item.name,
                &wanted.item.kind,
            )
        })
    {
        // Preserve the plain projection when changing parents. An assigned
        // collision number, by contrast, becomes part of the outgoing name.
        return wanted.item.name.clone();
    }
    let local = to.file_name().unwrap_or_default().to_string_lossy();
    drive_name(&local, &wanted.item.kind)
}

pub(super) struct TitleHistory<'a> {
    pub(super) facts: &'a ProviderFacts,
    pub(super) initial: bool,
    pub(super) observed: &'a crate::mass_changes::MirrorTitles,
    account: &'a revolution_drive_domain::AccountId,
    pub(super) journal: &'a dyn crate::ports::Journal,
    titles: Option<crate::ports::ShortcutTitles>,
}

impl<'a> TitleHistory<'a> {
    pub(super) fn new(
        observed: &'a MirrorTitles,
        account: &'a revolution_drive_domain::AccountId,
        journal: &'a dyn crate::ports::Journal,
        facts: &'a ProviderFacts,
        empty: bool,
    ) -> Result<Self, AppError> {
        let initial = empty
            && journal
                .initial_population(account)
                .map_err(AppError::Storage)?;
        Ok(Self {
            facts,
            observed,
            account,
            journal,
            titles: None,
            initial,
        })
    }

    pub(super) fn prior(
        &self,
        drive: &str,
        s: &SyncedItem,
    ) -> Option<&'a crate::mass_changes::MirrorTitle> {
        self.observed
            .provider
            .get(&(drive.to_owned(), s.id.to_string()))
    }

    pub(super) fn mapped(&self, drive: &str, s: &SyncedItem) -> Option<&str> {
        self.prior(drive, s)?.mapped(s)
    }

    pub(super) fn displaced(&self, drive: &str, s: &SyncedItem) -> Option<&str> {
        let (inode, saved, previous) = self.prior(drive, s)?.displaced.as_ref()?;
        (*inode == s.local_inode && saved == s.path.file_name()?.to_str()?)
            .then_some(previous.as_str())
    }

    pub(super) fn literal<'n>(s: &SyncedItem, name: &'n str) -> &'n str {
        use revolution_drive_domain::local_name::GOOGLE_DOC_EXTENSION;
        if s.kind == SyncedKind::GoogleDoc {
            name.strip_suffix(&format!(".{GOOGLE_DOC_EXTENSION}"))
                .unwrap_or(name)
        } else {
            name
        }
    }

    // A legacy mapping has no raw title. A literal fallback cannot
    // distinguish slash substitution, truncation or collision numbering.
    pub(super) fn ambiguous(path: &Path, leaf: &str) -> bool {
        use revolution_drive_domain::local_name::MAX_NAME_BYTES;
        super::plan::is_aside(path)
            || leaf.contains('／')
            || matches!(leaf, "_" | "_." | "_..")
            || leaf.len() > MAX_NAME_BYTES - 4
            || leaf.match_indices(" (").any(|(at, _)| {
                let Some(end) = leaf[at..].find(')') else {
                    return false;
                };
                let original = format!("{}{}", &leaf[..at], &leaf[at + end + 1..]);
                revolution_drive_domain::local_name::is_variant(leaf, &original)
            })
    }

    /// The original used for a planned effect is separate from the last
    /// observation. A shortcut always needs generator or receipt evidence.
    pub(super) fn original(
        &mut self,
        drive: &str,
        saved: &SyncedItem,
        live: Option<&DriveItem>,
    ) -> Result<String, AppError> {
        use revolution_drive_domain::local_name::{is_variant, local_name};
        let invalid = || AppError::Storage(PortError::isolation());
        let leaf = saved
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(invalid)?;
        if saved.kind != SyncedKind::GoogleDoc {
            return self
                .mapped(drive, saved)
                .or_else(|| (!Self::ambiguous(&saved.path, leaf)).then_some(leaf))
                .map(str::to_owned)
                .ok_or_else(invalid);
        }
        let digest = saved.remote_md5.as_ref().ok_or_else(invalid)?;
        let Some(item) = live else {
            return self
                .confirmed_title(drive, saved)?
                .map(str::to_owned)
                .ok_or_else(invalid);
        };
        let ItemKind::GoogleDoc { url } = &item.kind else {
            return Err(invalid());
        };
        let confirmed = |title: &str| {
            is_variant(leaf, &local_name(title, &item.kind))
                && shortcut_digest(title, url) == *digest
        };
        let source = Self::literal(saved, leaf);
        for title in [
            Some(item.name.as_str()),
            Some(source),
            source.rsplit_once(" (").map(|(name, _)| name),
        ]
        .into_iter()
        .flatten()
        {
            if confirmed(title) {
                return Ok(title.to_owned());
            }
        }
        // The current URL or projection can have changed. The unique
        // receipt already binds the original title to this saved digest.
        self.confirmed_title(drive, saved)?
            .map(str::to_owned)
            .ok_or_else(invalid)
    }

    pub(super) fn provider_replacement(
        &mut self,
        w: &Wanted,
        saved: &SyncedItem,
    ) -> Result<bool, AppError> {
        if super::fingerprint::remote_changed(saved, &w.item) {
            return Ok(true);
        }
        // Regenerate with the verified old title. A title alone changes
        // the HTML but not the target. An independent URL change replaces
        // the shortcut even when Drive reports the same modification time.
        if saved.kind == SyncedKind::GoogleDoc
            && let ItemKind::GoogleDoc { url } = &w.item.kind
            && shortcut_refresh(saved, &w.item).is_some()
        {
            let title = self.original(&w.drive, saved, Some(&w.item))?;
            return Ok(saved.remote_md5.as_ref() != Some(&shortcut_digest(&title, url)));
        }
        Ok(false)
    }

    pub(super) fn local_movement(
        &mut self,
        from: &Path,
        wanted: &Wanted,
        saved: Option<&SyncedItem>,
    ) -> Result<crate::ports::Change, AppError> {
        use crate::ports::Change;
        let Some(prior) = saved.filter(|s| s.kind != SyncedKind::Folder) else {
            return Ok(Change::movement(from, &wanted.path));
        };
        let source = if prior.path.file_name() == from.file_name() {
            self.original(&wanted.drive, prior, Some(&wanted.item))?
        } else {
            // A distinct local rename has its own literal outgoing title.
            let name = from
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| AppError::Storage(PortError::isolation()))?;
            Self::literal(prior, name).to_owned()
        };
        Ok(Change::provider_movement(&source, &wanted.item.name))
    }

    fn confirmed_title(
        &mut self,
        drive: &str,
        saved: &SyncedItem,
    ) -> Result<Option<&str>, AppError> {
        let Some(digest) = &saved.remote_md5 else {
            return Ok(None);
        };
        // At most one history read per plan. A projected component alone
        // cannot recover a lossy name, even when the shortcut is missing.
        if self.titles.is_none() {
            self.titles = Some(
                self.journal
                    .shortcut_titles(self.account)
                    .map_err(AppError::Storage)?,
            );
        }
        let key = (drive.to_owned(), saved.id.clone(), digest.clone());
        Ok(self
            .titles
            .as_ref()
            .and_then(|titles| titles.get(&key))
            .and_then(Option::as_deref))
    }
}

pub(super) fn previous_echo(
    history: &crate::mass_changes::MirrorTitles,
    w: &Wanted,
) -> Option<(u64, u64)> {
    history
        .provider
        .get(&(w.drive.clone(), w.item.id.to_string()))
        .filter(|row| row.mapped_inode.is_none() && row.pending.is_some())
        .and_then(|row| row.creation_echo)
}

// A survey for another account can finish the initial inventory
// before the first mapping or operation is written. Later arrivals do
// not belong to it, even while the SQL profile is still empty.
pub(super) fn initial_member(
    initial: bool,
    history: &crate::mass_changes::MirrorTitles,
    w: &Wanted,
) -> bool {
    initial
        && (history.provider.is_empty()
            || history
                .provider
                .get(&(w.drive.clone(), w.item.id.to_string()))
                .is_some_and(|entry| entry.initial))
}
