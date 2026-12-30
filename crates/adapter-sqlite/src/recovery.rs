//! Preserve quiescent originals and prepare a verified candidate. Never dispatch here.
use super::{
    backup,
    profile::{Installation, Result, id},
    schema::{self, Kind},
    storage,
};
use revolution_drive_application::{
    TokenProvider,
    ports::{
        AccountRepository, Authenticator, CredentialStore, DriveService, LocalFileSystem,
        PortError, SettingsRepository,
    },
    use_cases::{Discrepancy, Survey, survey},
};
use revolution_drive_domain::{Account, Settings};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Incident {
    pub incident: String,
    #[serde(default)]
    original: Option<String>,
    #[serde(default)]
    before_restore: Option<String>,
    pub profile: String,
    pub phase: String,
    pub revision: u64,
    pub selected: Option<String>,
    pub generation: Option<i64>,
    pub rejected: Vec<String>,
    pub missing: bool,
    pub candidate_digest: Option<String>,
    pub activation_digest: Option<String>,
    #[serde(default)]
    pub(crate) previous_journal: Option<super::segments::Book>,
    #[serde(default)]
    source_cut: Option<super::segments::Cut>,
    // A replay can both create and retire live claims. Only the original
    // image can establish independence from the retained prefix. Older
    // incidents must keep the entire history until the next selection.
    #[serde(default)]
    independent_source: bool,
    #[serde(default)]
    pub(crate) activation_cut: Option<super::segments::Cut>,
    #[serde(default)]
    cursor_owners: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub restored_commits: Option<usize>,
    #[serde(default)]
    pub unverified: Option<(i64, i64)>,
    previous_generation: i64,
    previous_commit: Option<i64>,
    previous_inode: Option<u64>,
    pub captured_at: Option<u64>,
}
pub(crate) fn corrupt(e: &(dyn std::error::Error + 'static)) -> bool {
    matches!(
        e.downcast_ref::<rusqlite::Error>()
            .and_then(|e| e.sqlite_error_code()),
        Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
    ) || matches!(
        e.to_string().as_str(),
        "schema.integrity" | "schema.occupancy"
    )
}
fn transient(e: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(io) = e.downcast_ref::<std::io::Error>() {
        return io.kind() != std::io::ErrorKind::NotFound;
    }
    (e.to_string().starts_with("storage.") && e.to_string() != "storage.missing")
        // An unavailable reader lease cannot prove that a backup is
        // invalid. Stop both the initial search and any final loss check.
        || e.is::<std::fs::TryLockError>()
        || e.is::<rustix::io::Errno>()
        || e.downcast_ref::<rusqlite::Error>()
            .and_then(|e| e.sqlite_error_code())
            .is_some_and(|_| !corrupt(e))
}

impl Incident {
    fn required_start(&self) -> Option<&super::segments::Cut> {
        self.source_cut.as_ref().filter(|_| self.independent_source)
    }

    fn save(&self, root: &Path) -> Result<()> {
        storage::protect(root, 1 << 20)?.allocate_at(root, 1 << 20, |_| {
            #[cfg(test)]
            if super::segments::FAULT.get() == "quota-selected"
                && self.phase == "comparison-required"
            {
                return Err(std::io::Error::from(std::io::ErrorKind::QuotaExceeded).into());
            }
            storage::json(&root.join("recovery.json"), self, true)
        })
    }
    fn damaged(&self, root: &Path) -> Result<PathBuf> {
        let id = self.original.as_ref().unwrap_or(&self.incident);
        id.parse::<u128>()?;
        Ok(root.join("recovery/damaged").join(id))
    }
    fn path(&self, root: &Path) -> Result<PathBuf> {
        self.incident.parse::<u128>()?;
        Ok(root.join("recovery").join(&self.incident))
    }
    pub fn status(root: &Path) -> std::result::Result<Option<Self>, PortError> {
        fn load(root: &Path) -> Result<Option<Incident>> {
            if !root.try_exists()? || !storage::inspect(&root.join("recovery.json"))? {
                return Ok(None);
            }
            let record = storage::read(&root.join("recovery.json"))?;
            Ok(Some(record))
        }
        load(root).map_err(PortError::new)
    }
}

fn initial_incident(root: &Path, installation: &Installation, owner: &str) -> Result<Incident> {
    Ok(Incident {
        previous_generation: installation.generation,
        previous_journal: installation.journal.clone(),
        source_cut: None,
        independent_source: false,
        activation_cut: None,
        cursor_owners: Default::default(),
        restored_commits: None,
        unverified: None,
        previous_commit: installation.committing,
        previous_inode: installation.state_inode,
        incident: id()?,
        original: None,
        before_restore: None,
        profile: owner.into(),
        phase: "preserving".into(),
        revision: 1,
        selected: None,
        generation: None,
        rejected: vec![],
        missing: !storage::inspect(&root.join(Kind::State.file()))?,
        candidate_digest: None,
        activation_digest: None,
        captured_at: None,
    })
}
pub(crate) fn isolate(root: &Path, owner: &str) -> Result<()> {
    select(root, owner, None, None, true)
}
fn preserve(root: &Path, report: &mut Incident, automatic: bool) -> Result<()> {
    let damaged = root.join("recovery/damaged").join(&report.incident);
    let mut peak = 1u64 << 20;
    for suffix in storage::SUFFIXES {
        let file = root.join(format!("state.sqlite3{suffix}"));
        if storage::inspect(&file)? {
            peak = peak
                .checked_add(file.metadata()?.len())
                .ok_or("space.overflow")?
        }
    }
    let mut volume = storage::protect(root, peak)?;
    let dir = volume.incident_directory(&damaged, peak)?;
    volume.allocate_at(&damaged, peak, |volume| {
        let mut remaining = peak;
        for suffix in storage::SUFFIXES {
            let name = format!("state.sqlite3{suffix}");
            let path = root.join(&name);
            if storage::inspect(&path)? {
                let expected = path.metadata()?.len();
                if expected > remaining.saturating_sub(1 << 20) {
                    return Err("recovery.evidence".into());
                }
                volume.remaining(root, remaining)?;
                let mut out = storage::fresh(&damaged.join(&name))?;
                #[cfg(test)]
                if super::segments::FAULT.get() == "quota-preserve" {
                    out.write_all(&[1])?;
                    return Err(std::io::Error::from(std::io::ErrorKind::QuotaExceeded).into());
                }
                use std::io::Read;
                let source = File::open(&path)?;
                let mut left = expected;
                while left != 0 {
                    let step = left.min(512 << 10);
                    volume.remaining(root, remaining)?;
                    if std::io::copy(&mut (&source).take(step), &mut out)? != step {
                        return Err("recovery.evidence".into());
                    }
                    out.flush()?;
                    out.sync_data()?;
                    left -= step;
                    remaining -= step;
                }
                out.sync_all()?;
                if storage::digest(&path)? != storage::digest(&damaged.join(name))? {
                    return Err("recovery.evidence".into());
                }
            }
        }
        volume.remaining(root, 1 << 20)?;
        storage::json(&damaged.join("unverified.json"), &report, false)?;
        dir.sync_all()?;
        Ok(())
    })?;
    report.phase = "selecting".into();
    if automatic {
        volume.allocate_at(root, 1 << 20, |_| {
            storage::json(&root.join("recovery.json"), report, true)
        })?;
    }
    Ok(())
}
fn select(
    root: &Path,
    owner: &str,
    prior_choice: Option<&Incident>,
    specific: Option<&str>,
    automatic: bool,
) -> Result<()> {
    let installation: Installation = storage::read(&root.join("installation.json"))?;
    let mut report = initial_incident(root, &installation, owner)?;
    // A previous attempt may have stopped while copying evidence or
    // trying to open a transiently inaccessible snapshot. Preserve its record.
    let marker = root.join("recovery.json");
    let retry = storage::inspect(&marker)?;
    if retry && prior_choice.is_none() {
        let prior: Incident = storage::read(&marker)?;
        if prior.profile != owner
            || !(matches!(
                prior.phase.as_str(),
                "preserving" | "selecting" | "requested"
            ) || prior.needs_setup())
        {
            return Err("recovery.phase".into());
        }
        let dir = prior.path(root)?;
        let mut volume = storage::protect(root, 1 << 20)?;
        volume.incident_directory(&dir, 1 << 20)?;
        volume.allocate_at(&dir, 1 << 20, |_| {
            storage::json(
                &dir.join(format!("incomplete-{}.json", id()?)),
                &prior,
                false,
            )
        })?;
    }
    if automatic {
        storage::protect(root, 1 << 20)?
            .allocate_at(root, 1 << 20, |_| storage::json(&marker, &report, retry))?;
        preserve(root, &mut report, true)?;
    }
    // An incident already has a verified set of originals. Search before
    // allocating another one, including on repeated read-only checks.
    let mut candidates = vec![];
    for path in backup::snapshots(root, &backup::CLASSES)? {
        match backup::verified(&path, Kind::State, owner) {
            Ok((meta, _))
                if meta.generation <= installation.generation
                    && specific.is_none_or(|id| id == meta.snapshot) =>
            {
                candidates.push((meta.generation, meta.cut.is_some(), meta.utc, path))
            }
            Ok((meta, _)) if specific.is_some() && meta.generation <= installation.generation => {
                continue;
            }
            Ok(_) => return Err("recovery.marker_rollback".into()),
            Err(error) if transient(&*error) => return Err(error),
            Err(_) if backup::verified(&path, Kind::Stream, owner).is_ok() => continue,
            Err(_) => report.rejected.push(format!(
                "{}: invalid identity, digest or schema",
                path.file_stem().unwrap_or_default().to_string_lossy()
            )),
        }
    }
    candidates.sort();
    let blocked = prior_choice.is_some_and(|old| old.restored_commits.is_none());
    let mut superseded = false;
    if specific.is_none() && (candidates.len() > 1 || blocked) {
        // Keep the newest blocked image when none can replay. Do not
        // discard evidence or downgrade because a location is inaccessible.
        let mut rejected = Vec::new();
        let mut selected = None;
        for (index, (_, _, _, path)) in candidates.iter().enumerate().rev() {
            let (meta, image) = backup::verified(path, Kind::State, owner)?;
            match super::segments::source_route(
                root,
                &installation,
                &image,
                meta.cut.as_ref().map(|(at, _)| at),
            ) {
                Ok(()) => {
                    selected = Some(index);
                    break;
                }
                Err(e) if transient(&*e) || e.to_string().starts_with("space.") => return Err(e),
                Err(_) => rejected.push(meta.snapshot),
            }
        }
        if let Some(index) = selected {
            superseded = blocked;
            candidates.truncate(index + 1);
            for name in rejected {
                superseded |= prior_choice.and_then(|old| old.selected.as_ref()) == Some(&name);
                report
                    .rejected
                    .push(format!("{name}: incomplete journal route"));
            }
        }
    }
    let Some((generation, _, _, path)) = candidates.pop() else {
        if specific.is_some()
            || (!automatic && prior_choice.is_none())
            || prior_choice.is_some_and(|r| r.selected.is_some())
        {
            return Err("recovery.no_better_copy".into());
        }
        if let Some(old) = prior_choice {
            old.check_original(root)?;
            report.original = Some(old.original.clone().unwrap_or_else(|| old.incident.clone()));
            report.missing = old.missing;
            report.before_restore = old.before_restore.clone();
        }
        report.phase = if backup::incomplete(root)? {
            "incomplete-search"
        } else {
            "setup-required"
        }
        .into();
        return report.save(root);
    };
    let (meta, db) = backup::verified(&path, Kind::State, owner)?;
    if let Some(old) = prior_choice
        && old.selected.is_some()
        && specific.is_none()
        && ((!superseded && old.generation.is_some_and(|n| n > generation))
            || (old.selected.as_ref() == Some(&meta.snapshot)
                && old.restored_commits.is_some()
                && old.candidate_digest.as_ref().is_some_and(|expected| {
                    old.path(root)
                        .ok()
                        .and_then(|d| storage::digest(&d.join("candidate/state.sqlite3")).ok())
                        .as_ref()
                        == Some(expected)
                })))
    {
        return Ok(());
    }
    if let Some(old) = prior_choice {
        old.check_original(root)?;
        report.original = Some(old.original.clone().unwrap_or_else(|| old.incident.clone()));
        report.missing = old.missing;
        report.before_restore = old.before_restore.clone();
    } else if !automatic {
        // Only a healthy, verified lineage can create a new source. When
        // just the journal is damaged, preserve the original set as evidence
        // and compare an independently verified existing snapshot instead.
        let live = storage::connect(&root.join(Kind::State.file()), false, true)?;
        if super::segments::verify(&live, root, &installation).is_ok()
            && super::segments::audit(root).is_ok()
        {
            let manifest = backup::capture(&live, root, Kind::State, owner, "pre-recovery")?;
            report.before_restore =
                Some(backup::verified(&manifest, Kind::State, owner)?.0.snapshot);
        }
        drop(live);
        preserve(root, &mut report, false)?;
    }
    let folder = report.path(root)?.join("candidate");
    let dir = storage::protect(root, 1 << 20)?.incident_directory(&folder, 1 << 20)?;
    let path = folder.join(Kind::State.file());
    backup::copy(root, &db, &path)?;
    let mut candidate = storage::connect(&path, false, false)?;
    if schema::validate(&candidate, Kind::State, owner)? < Kind::State.version() {
        schema::migrate(root, &mut candidate, Kind::State, owner)?;
    }
    report.generation = Some(schema::generation(&candidate)?);
    report.independent_source = meta.cut.is_some() && !super::segments::points::live(&candidate)?;
    report.restored_commits = match super::segments::restore(
        root,
        &installation,
        &mut candidate,
        meta.cut.is_none(),
        &mut report.cursor_owners,
    ) {
        Ok(count) => Some(count),
        Err(error) if error.to_string().starts_with("space.") || transient(&*error) => {
            return Err(error);
        }
        Err(_) => None,
    };
    report.source_cut = meta.cut.map(|(at, _)| at);
    if report.restored_commits.is_none() {
        report.unverified = super::segments::unverified(
            root,
            &installation,
            &candidate,
            report.source_cut.as_ref(),
        );
    }
    report.selected = Some(meta.snapshot);
    report.captured_at = Some(meta.utc);
    candidate.close().map_err(|(_, e)| e)?;
    schema::validate(&storage::connect(&path, false, true)?, Kind::State, owner)?;
    dir.sync_all()?;
    report.candidate_digest = Some(storage::digest(&path)?);
    report.phase = "comparison-required".into();
    report.save(root)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CreateProof {
    Folder,
    Binary(String),
}

/// Read-only inputs gathered for all accounts. Missing or ambiguous evidence blocks activation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inventory {
    pub(crate) accounts: std::collections::BTreeSet<String>,
    pub(crate) settings: Option<Settings>,
    pub(crate) surveys: Vec<(Account, Survey)>,
    pub(crate) candidate: Option<String>,
    pub(crate) files: std::collections::BTreeMap<(String, String), super::SyncedItem>,
    pub(crate) pending: std::collections::BTreeSet<String>,
    pub(crate) complete: bool,
    pub(crate) staged: std::collections::BTreeMap<String, StageEvidence>,
    pub(crate) updates: std::collections::BTreeMap<String, String>,
    pub(crate) creates: std::collections::BTreeMap<String, CreateProof>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Choice {
    Local,
    Drive,
    Both,
    Later,
}

#[derive(Debug)]
pub struct Difference {
    pub account: String,
    pub detail: Discrepancy,
    pub choice: Choice,
    pub reason: Option<&'static str>,
    key: String,
    queued_update: Option<String>,
}
impl Difference {
    pub fn has_queued_update(&self) -> bool {
        self.queued_update.is_some()
    }

    pub fn allows(&self, choice: Choice) -> bool {
        if choice == Choice::Later {
            return self.detail.eligible;
        }
        self.detail.eligible
            && self.detail.remote.as_ref().is_some_and(|r| match choice {
                Choice::Local => self.detail.local.is_some() && r.capabilities.edit,
                Choice::Both => self.detail.copy.is_some() && r.capabilities.edit,
                Choice::Drive => true,
                Choice::Later => true,
            })
    }
}
type Choices = std::collections::BTreeMap<String, Choice>;
#[derive(Debug)]
pub struct Review {
    root: PathBuf,
    rows: Vec<Difference>,

    choices: Choices,
    report: Incident,
    inputs: Inventory,
    differences: usize,
    viewed: bool,
    inspected: Option<(Vec<usize>, Choice)>,
    unsaved: std::collections::BTreeSet<usize>,
    redundant: Vec<String>,
    recovered: Vec<String>,
}
impl Inventory {
    pub fn matches_settings(&self, settings: &Settings) -> bool {
        self.settings.as_ref() == Some(settings)
    }
}
impl Review {
    /// Pending creations proven by both inventories. They are adopted
    /// only in the private activation transaction after explicit approval.
    pub fn recovered_creates(&self) -> usize {
        self.recovered.len()
    }
    pub fn coverage(&self) -> (usize, usize) {
        (self.inputs.accounts.len(), self.inputs.files.len())
    }
    pub fn inspect(&mut self, indices: &[usize], choice: Choice) -> Vec<usize> {
        self.viewed = false;
        self.inspected = None;
        let mut seen = std::collections::BTreeSet::new();
        let allowed: Vec<_> = indices
            .iter()
            .copied()
            .filter(|&i| self.rows.get(i).is_some_and(|r| r.allows(choice)) && seen.insert(i))
            .collect();
        if allowed.is_empty() {
            // An entirely excluded group is a reviewed no-op. It has no
            // replacements to reserve and cannot acknowledge any row.
            if indices.iter().all(|i| *i < self.rows.len()) {
                self.inspected = Some((indices.to_vec(), choice));
            }
            return allowed;
        }
        // Reserve replacements before the UI can offer Save. A rejected
        // preview cannot be submitted. Once offered, even failure to acquire
        // the first save lock cannot revive the superseded choice on restart.
        let mut reserve = || -> Result<()> {
            let dir = storage::lease(&self.root, false)?;
            dir.try_lock()?;
            if storage::read::<Incident>(&self.root.join("recovery.json"))? != self.report {
                return Err("review.stale".into());
            }
            let mut next = self.unsaved.clone();
            next.extend(allowed.iter().copied());
            let keys: std::collections::BTreeSet<_> =
                next.iter().map(|&i| &self.rows[i].key).collect();
            let pending = self.report.path(&self.root)?.join("pending-choices.json");
            storage::publish_json(&self.root, &pending, &keys, true)?;
            self.unsaved = next;
            for &i in &allowed {
                self.rows[i].choice = Choice::Later;
            }
            Ok(())
        };
        if reserve().is_err() {
            return Vec::new();
        }
        self.inspected = Some((indices.to_vec(), choice));
        allowed
    }
    pub fn acknowledge(&mut self) {
        self.viewed = self.inspected.is_none() && self.inputs.complete && self.unresolved() == 0;
    }
    pub fn details(&self) -> (&Incident, usize) {
        (&self.report, self.differences)
    }
    pub fn ready(&self) -> bool {
        self.viewed && self.unresolved() == 0 && self.inputs.complete
    }
    pub fn rows(&self) -> &[Difference] {
        &self.rows
    }
    pub fn unresolved(&self) -> usize {
        self.rows
            .iter()
            .enumerate()
            .filter(|(index, r)| {
                self.unsaved.contains(index) || r.choice == Choice::Later || !r.allows(r.choice)
            })
            .count()
    }
    pub fn decide(
        &mut self,
        root: &Path,
        indices: &[usize],
        choice: Choice,
    ) -> std::result::Result<usize, PortError> {
        self.viewed = false;
        let mut run = || -> Result<usize> {
            let dir = storage::lease(root, false)?;
            dir.try_lock()?;
            self.viewed = false;
            if root != self.root
                || self.inspected.take() != Some((indices.to_vec(), choice))
                || storage::read::<Incident>(&root.join("recovery.json"))? != self.report
            {
                return Err("review.stale".into());
            }
            if indices
                .iter()
                .all(|&i| self.rows.get(i).is_some_and(|r| !r.allows(choice)))
            {
                return Ok(0);
            }
            let folder = self.report.path(root)?;
            let path = folder.join("choices.json");
            let pending_path = folder.join("pending-choices.json");
            let mut pending: std::collections::BTreeSet<_> = self
                .unsaved
                .iter()
                .map(|&i| self.rows[i].key.clone())
                .collect();
            if storage::read::<std::collections::BTreeSet<String>>(&pending_path)? != pending
                || storage::read::<Choices>(&path)? != self.choices
            {
                return Err("review.changed".into());
            }
            let mut next = self.choices.clone();
            let mut accepted = std::collections::BTreeSet::new();
            for &i in indices {
                let row = self.rows.get(i).ok_or("review.index")?;
                if row.allows(choice) {
                    next.insert(row.key.clone(), choice);
                    accepted.insert(i);
                }
            }
            storage::publish_json(&self.root, &path, &next, true)?;
            for &i in &accepted {
                pending.remove(&self.rows[i].key);
            }
            storage::publish_json(&self.root, &pending_path, &pending, true)?;
            self.choices = next;
            for &i in &accepted {
                self.unsaved.remove(&i);
                self.rows[i].choice = choice;
            }
            Ok(accepted.len())
        };
        run().map_err(PortError::new)
    }
    /// The caller must take a second complete inventory for the deliberate approval action.
    pub fn approve(self, root: &Path, current: Inventory) -> std::result::Result<(), PortError> {
        self.activate(root, current).map_err(PortError::new)
    }
    fn activation_changes<'db>(
        &self,
        c: &'db rusqlite::Connection,
        current: &Inventory,
    ) -> Result<rusqlite::Transaction<'db>> {
        // A restored cursor must never skip the comparison gap.
        super::segments::watch(c)?;
        let tx = c.unchecked_transaction()?;
        schema::occupancy(&tx)?;
        #[cfg(test)]
        assert_ne!(
            crate::segments::FAULT.get(),
            "migrate-low",
            "activation reached its first change without sufficient headroom"
        );
        tx.execute("DELETE FROM cursors", [])?;
        // Preserve the history and budget. Only a provider receipt can
        // confirm a send. A local choice reuses the original queued intent.
        let preserve = |id: &str| -> Result<()> {
            let count = tx.execute(
                "UPDATE operations SET phase='preserved'
                WHERE operation_id=?1 AND phase='queued' AND attempts=0
                AND intent='update' AND stage IS NULL AND result_id IS NULL",
                [id],
            )?;
            if count != 1 {
                return Err("review.operation".into());
            }
            Ok(())
        };
        for (key, proof) in &current.staged {
            if proof.op.phase == "confirmed" && !stage_verified(&tx, current, key)? {
                return Err("review.changed".into());
            }
        }
        for key in &self.recovered {
            if current.staged.contains_key(key) {
                if !stage_verified(&tx, current, key)? {
                    return Err("review.stage".into());
                }
            } else {
                let (owner, item) = recovered_create(&tx, current, key)?.ok_or("review.create")?;
                super::store_item(&tx, &owner.id, item)?;
            }
            if tx.execute("UPDATE operations SET phase='confirmed',result_id=item_id WHERE operation_id=? AND phase IN ('uncertain','sending')",[key])?!=1{
                return Err("review.create".into())
            }
            if tx.execute(
                "UPDATE upload_budget SET terminal=1,reason='recovered' WHERE operation_id=?",
                [key],
            )? != 1
            {
                return Err("review.budget".into());
            }
        }
        // The comparison approved the exact observed bytes and identity.
        // Adopt metadata only in the private activation copy.
        for ((account, _), observed) in &current.files {
            tx.prepare_cached("UPDATE synced_items SET local_modified=?3,local_inode=?4,remote_modified=?5,remote_md5=?6,local_size=?7
                WHERE account_id=?1 AND item_id=?2 AND (local_modified!=?3 OR local_inode!=?4 OR remote_modified!=?5 OR remote_md5 IS NOT ?6 OR local_size!=?7)")?.execute(
                rusqlite::params![account,observed.id.as_str(),super::to_nanos(observed.local_modified),i64::try_from(observed.local_inode)?,
                     super::to_nanos(observed.remote_modified),observed.remote_md5,i64::try_from(observed.local_size)?])?;
        }
        for id in &self.redundant {
            preserve(id)?;
        }
        // An approval belongs to one incident. Supersede unexecuted
        // decisions from an older activation, retaining their evidence.
        tx.execute("UPDATE conflicts SET decision='superseded' WHERE reason='review' AND decision IN ('both','local','drive')",[])?;
        let mut granted = std::collections::BTreeSet::new();
        for row in &self.rows {
            let remote = row.detail.remote.as_ref().ok_or("review.identity")?;
            if !granted.insert((&row.account, &remote.id)) {
                return Err("review.duplicate".into());
            }
            if let Some(id) = &row.queued_update {
                let path = row.detail.path.to_str().ok_or("review.path")?;
                if !matches!(checked_unsent(&tx, current, &row.account, id, path)?,
                    Some(Unsent::Edit(detail)) if detail == &row.detail)
                {
                    return Err("review.operation".into());
                }
                if matches!(row.choice, Choice::Drive | Choice::Both) {
                    preserve(id)?;
                }
            }
            let action = match row.choice {
                Choice::Local => "local",
                Choice::Drive => "drive",
                Choice::Both => "both",
                Choice::Later => return Err("review.later".into()),
            };
            tx.execute("INSERT INTO conflicts(account_id,item_id,path,reason,revision,decision) VALUES(?1,?2,?3,'review',?4,?5)",
                rusqlite::params![row.account,remote.id.as_str(),row.detail.path.to_str(),row.detail.binding(),action])?;
        }
        Ok(tx)
    }

    fn activate(self, root: &Path, current: Inventory) -> Result<()> {
        let dir = storage::lease(root, false)?;
        dir.try_lock()?;
        let mut incident: Incident = storage::read(&root.join("recovery.json"))?;
        if incident.selected.is_none()
            || !self.ready()
            || incident != self.report
            || current != self.inputs
        {
            return Err("recovery.stale".into());
        }
        let _stages = stage_leases(root, &current)?;
        let mut profile: Installation = storage::read(&root.join("installation.json"))?;
        if profile.id != incident.profile
            || !profile.initialized
            || profile.committing.is_some()
            || incident.previous_commit.is_some()
            || profile.generation != incident.previous_generation
            || profile.state_inode != incident.previous_inode
            || profile.journal != incident.previous_journal
        {
            return Err("recovery.identity".into());
        }
        let folder = incident.path(root)?;
        let pending = folder.join("pending-choices.json");
        if !storage::read::<std::collections::BTreeSet<String>>(&pending)?.is_empty()
            || storage::read::<Choices>(&folder.join("choices.json"))? != self.choices
        {
            return Err("review.changed".into());
        }
        let candidate = folder.join("candidate/state.sqlite3");
        storage::standalone(&candidate)?;
        if Some(storage::digest(&candidate)?) != incident.candidate_digest {
            return Err("recovery.changed".into());
        }
        let original = storage::connect(&candidate, false, true)?;
        schema::validate(&original, Kind::State, &profile.id)?;
        if incident.restored_commits.is_none()
            || !super::segments::covered(root, &profile, &original, incident.required_start())
        {
            return Err("journal.interval".into());
        }
        // A newer verified image may cover an already damaged prefix.
        // Leave the entire old lineage on disk and preserve its original floor
        // in the incident for rollback. Never skip a gap after this image.
        super::segments::continuation(root, &mut profile, incident.required_start(), &original)?;
        let candidate = folder.join(format!("activation-{}.sqlite3", id()?));
        backup::copy(root, &original, &candidate)?;
        drop(original);
        let c = storage::connect(&candidate, false, false)?;
        schema::validate(&c, Kind::State, &profile.id)?;
        #[cfg(test)]
        if crate::segments::FAULT.get() == "limited-activation" {
            crate::segments::FAULT.set("migrate-low");
        }
        {
            let mut device = storage::protect(root, 1 << 20)?;
            let mut space = super::segments::ReplaySpace::admit(root, &c, &mut device)?;
            let changes = self.activation_changes(&c, &current).and_then(|tx| {
                space.before_commit(root, &tx, &mut device)?;
                #[cfg(test)]
                if crate::segments::FAULT.get() == "quota-activation" {
                    return Err(rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL),
                        None,
                    )
                    .into());
                }
                super::segments::commit(
                    tx,
                    root,
                    &mut profile,
                    false,
                    Some(super::segments::Activation {
                        incident: &incident.incident,
                        volume: &mut device,
                        space: &mut space,
                    }),
                    None,
                )
            });
            // The journal accounts for its own directory on I/O errors.
            // SQLite can report FULL while growing a page before publication.
            let outcome = match changes {
                Err(e) if e.is::<rusqlite::Error>() => space.finish(&mut device, Err(e)),
                result => result,
            };
            space.restore_limit(&c)?;
            outcome?;
        }
        c.close().map_err(|(_, e)| e)?;
        storage::standalone(&candidate)?;
        incident.activation_cut = profile.journal.as_ref().map(|b| b.cut.clone());
        incident.activation_digest = Some(storage::digest(&candidate)?);
        incident.phase = "activating".into();
        incident.save(root)?;
        let old = folder.join("previous");
        let previous = storage::directory(&old, true)?;
        let damaged = incident.damaged(root)?;
        for suffix in storage::SUFFIXES {
            let name = format!("state.sqlite3{suffix}");
            let path = root.join(&name);
            let evidence = damaged.join(&name);
            if storage::inspect(&old.join(&name))? {
                return Err("recovery.previous".into());
            }
            if storage::inspect(&path)? != storage::inspect(&evidence)?
                || (path.exists() && storage::digest(&path)? != storage::digest(&evidence)?)
            {
                return Err("recovery.original_changed".into());
            }
        }
        for suffix in storage::SUFFIXES {
            let name = format!("state.sqlite3{suffix}");
            let path = root.join(&name);
            if storage::inspect(&path)? {
                fs::rename(path, old.join(name))?;
            }
        }
        previous.sync_all()?;
        dir.sync_all()?;
        let active = root.join(Kind::State.file());
        fs::rename(&candidate, &active)?;
        #[cfg(test)]
        crate::checks::boundary("activating");
        dir.sync_all()?;
        File::open(candidate.parent().unwrap())?.sync_all()?;
        incident.phase = "verifying".into();
        incident.save(root)?;
        if Some(storage::digest(&active)?) != incident.activation_digest {
            return Err("recovery.activation".into());
        }
        schema::validate(
            &storage::connect(&active, false, true)?,
            Kind::State,
            &profile.id,
        )?;
        profile.state_inode = Some(storage::identity(&active)?.1);
        profile.committing = None;
        storage::publish_json(root, &root.join("installation.json"), &profile, true)?;
        incident.phase = "approved".into();
        incident.save(root)?;
        #[cfg(test)]
        crate::checks::boundary("verified");
        fs::rename(root.join("recovery.json"), folder.join("approved.json"))?;
        File::open(&folder)?.sync_all()?;
        dir.sync_all()?;
        // After durable approval retire only this incident's temporary pin.
        // Leave the bytes with the preserved originals. Cleanup failure may
        // retain a redundant pin but must never reverse approval.
        let _ = incident.archive_previous(root);
        Ok(())
    }
}
impl Incident {
    fn archive_previous(&self, root: &Path) -> Result<()> {
        let Some(id) = &self.before_restore else {
            return Ok(());
        };
        id.parse::<u128>()?;
        let source = root.join("backups/pre-recovery");
        let manifest = source.join(format!("{id}.json"));
        let folder = self.path(root)?;
        let saved = folder.join("pre-recovery.json");
        let file = manifest.with_extension("sqlite3");
        if !storage::inspect(&file)? {
            return Ok(());
        }
        // A crash between the two renames leaves an unpublished pair.
        // Reunite only the exact manifest from this approved incident.
        if !storage::inspect(&manifest)? && storage::inspect(&saved)? {
            let previous: backup::Snapshot = storage::read(&saved)?;
            if previous.profile != self.profile
                || previous.snapshot != *id
                || previous.generation != self.previous_generation
                || previous.sha256 != storage::digest(&file)?
                || storage::inspect(&saved.with_extension("sqlite3"))?
            {
                return Err("recovery.changed".into());
            }
            fs::rename(&saved, &manifest)?;
            File::open(&source)?.sync_all()?;
            File::open(&folder)?.sync_all()?;
        }
        let proof = storage::digest(&manifest)?;
        let (meta, db) = backup::verified(&manifest, Kind::State, &self.profile)?;
        if meta.snapshot != *id
            || meta.generation != self.previous_generation
            || !backup::resolved(root, &self.profile, &db)?
        {
            return Ok(());
        }
        drop(db);
        let lock = storage::Guard(File::open(&manifest)?);
        if lock.try_lock().is_err() {
            return Ok(());
        }
        if storage::digest(&manifest)? != proof
            || storage::digest(&file)? != meta.sha256
            || storage::inspect(&saved)?
            || storage::inspect(&saved.with_extension("sqlite3"))?
        {
            return Err("recovery.changed".into());
        }
        for ext in ["json", "sqlite3"] {
            fs::rename(manifest.with_extension(ext), saved.with_extension(ext))?;
            File::open(&folder)?.sync_all()?;
            File::open(&source)?.sync_all()?;
        }
        Ok(())
    }
}
/// A pre-recovery copy may still record work confirmed during approval.
/// Retry only under authority, after successor capture and before retirement.
pub(crate) fn release_approved(root: &Path, owner: &str) -> Result<()> {
    let source = root.join("backups/pre-recovery");
    if !source.try_exists()? {
        return Ok(());
    }
    storage::directory(&source, false)?;
    if fs::read_dir(source)?.next().is_none() {
        return Ok(());
    }
    let base = root.join("recovery");
    if !base.try_exists()? {
        return Ok(());
    }
    storage::directory(&base, false)?;
    for item in fs::read_dir(&base)? {
        let item = item?;
        if !item.file_type()?.is_dir()
            || item.file_name().to_string_lossy().parse::<u128>().is_err()
        {
            continue;
        }
        let approved = item.path().join("approved.json");
        if !storage::inspect(&approved)? {
            continue;
        }
        let report: Incident = storage::read(&approved)?;
        if report.phase == "approved"
            && report.profile == owner
            && report.path(root)? == item.path()
        {
            report.archive_previous(root)?;
        }
    }
    Ok(())
}
pub fn compare(root: &Path, inputs: Inventory) -> std::result::Result<Review, PortError> {
    analysis(root, inputs).map_err(PortError::new)
}
fn analysis(root: &Path, inputs: Inventory) -> Result<Review> {
    let dir = storage::lease(root, false)?;
    dir.try_lock()?;
    let mut report: Incident = storage::read(&root.join("recovery.json"))?;
    if report.phase != "comparison-required" || report.selected.is_none() {
        return Err("recovery.phase".into());
    }
    report.revision = report.revision.checked_add(1).ok_or("recovery.revision")?;
    report.save(root)?;
    let path = report.path(root)?.join("candidate/state.sqlite3");
    storage::standalone(&path)?;
    if Some(storage::digest(&path)?) != report.candidate_digest {
        return Err("recovery.changed".into());
    }
    let db = storage::connect(&path, false, true)?;
    schema::validate(&db, Kind::State, &report.profile)?;
    let profile: Installation = storage::read(&root.join("installation.json"))?;
    if profile.id != report.profile
        || !profile.initialized
        || (inputs.settings.is_some() && inputs.candidate != report.candidate_digest)
    {
        return Err("recovery.identity".into());
    }
    let mut held = Vec::new();
    let mut block = |account: String, path: PathBuf, reason: &'static str| {
        held.push(Difference {
            account,
            key: String::new(),
            queued_update: None,
            choice: Choice::Later,
            reason: Some(reason),
            detail: Discrepancy {
                path,
                local: None,
                remote: None,
                evidence: String::new(),
                eligible: false,
                copy: None,
            },
        });
    };
    for id in report.cursor_owners.difference(&inputs.accounts) {
        block(id.clone(), PathBuf::new(), "review-owner")
    }
    if stage_leases(root, &inputs).is_err() {
        block(String::new(), "staging".into(), "review-operation")
    }
    for (account, survey) in &inputs.surveys {
        for _ in 0..survey.unresolved {
            block(
                account.id.to_string(),
                PathBuf::new(),
                "analysis-incomplete",
            )
        }
    }
    for owner in db.prepare("SELECT account_id FROM cursors UNION SELECT account_id FROM operations UNION SELECT account_id FROM stream_names")?
        .query_map([],|r|r.get::<_,String>(0))?{
        let owner=owner?;if !inputs.accounts.contains(&owner){block(owner,PathBuf::new(),"review-owner")}
    }
    for name in db
        .prepare("SELECT account_id,folder_id,item_id,name FROM stream_names")?
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?
    {
        let (account, parent, item, assigned) = name?;
        if !inputs.surveys.iter().any(|(a, s)| {
            use revolution_drive_domain::{
                DriveKind, ItemKind,
                local_name::{assign_names_keeping, local_name},
            };
            if a.id.as_str() != account {
                return false;
            }
            let pair = if parent == ":shared-drives" {
                s.roots.iter().find_map(|root| match &root.kind {
                    DriveKind::Shared { name } if root.root.as_str() == item => {
                        Some((&root.root, local_name(name, &ItemKind::Folder)))
                    }
                    _ => None,
                })
            } else {
                s.metadata.iter().find_map(|(_, i)| {
                    (i.id.as_str() == item
                        && s.connected.contains(&i.id)
                        && i.parents.iter().any(|v| v.as_str() == parent))
                    .then(|| (&i.id, local_name(&i.name, &i.kind)))
                })
            };
            pair.is_some_and(|(id, name)| {
                assign_names_keeping([(id, name)], |_| Some(assigned.clone())).get(id)
                    == Some(&assigned)
            })
        }) {
            block(account, assigned.into(), "review-identity");
        }
    }
    let covered = report.previous_commit.is_none()
        && profile.committing.is_none()
        && report.restored_commits.is_some()
        && profile.journal == report.previous_journal
        && super::segments::covered(root, &profile, &db, report.required_start());
    if !covered {
        // A missing generation can also contain a pending operation, a
        // Stream name decision or conflict absent from every live listing.
        block(
            String::new(),
            Kind::State.file().into(),
            "review-generation",
        );
    }
    for (key, proof) in &inputs.staged {
        if proof.op.phase == "confirmed" && (!covered || !stage_verified(&db, &inputs, key)?) {
            block(String::new(), "staging".into(), "review-operation")
        }
    }
    let choice_path = report.path(root)?.join("choices.json");
    let mut previous: Choices = if storage::inspect(&choice_path)? {
        storage::read(&choice_path)?
    } else {
        Choices::default()
    };
    let pending = report.path(root)?.join("pending-choices.json");
    if storage::inspect(&pending)? {
        for key in storage::read::<std::collections::BTreeSet<String>>(&pending)? {
            previous.remove(&key);
        }
    } else {
        // Loss of the replacement reservation cannot revive old choices.
        previous.clear();
    }
    let mut choices = Choices::default();
    let mut changes = Vec::new();
    let mut redundant = Vec::new();
    let mut recovered = Vec::new();
    let mut files = inputs.files.clone();
    let mut represented = std::collections::BTreeSet::new();
    for (account, survey) in &inputs.surveys {
        for detail in &survey.differences {
            use sha2::{Digest, Sha256};
            let key = format!(
                "{:x}",
                Sha256::digest(format!(
                    "{:?}",
                    (&report.incident, &report.candidate_digest, account, detail)
                ))
            );
            let change = Difference {
                account: account.id.to_string(),
                reason: (!detail.eligible).then_some("review-identity"),
                detail: detail.clone(),
                key,
                queued_update: None,
                choice: Choice::Later,
            };
            // An unsupported or unverified discrepancy does not account
            // for a saved identity. Keep both pieces of missing evidence.
            if detail.eligible
                && let Some(item) = &detail.remote
            {
                represented.insert((change.account.clone(), item.id.to_string()));
            }
            changes.push(change);
        }
    }
    let mut pending_work = db.prepare(
        "SELECT account_id,path,intent,phase,operation_id FROM operations
         WHERE phase NOT IN ('confirmed','preserved')
         UNION ALL SELECT account_id,path,reason,'conflict',revision FROM conflicts
         WHERE decision IS NULL",
    )?;
    for row in pending_work.query_map([], |r| {
        let owner: String = r.get(0)?;
        let path: String = r.get(1)?;
        let proof = (
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        );
        Ok((owner, path, proof))
    })? {
        use sha2::{Digest, Sha256};
        let (account, path, proof) = row?;
        if covered
            && inputs.complete
            && inputs.staged.contains_key(&proof.2)
            && stage_verified(&db, &inputs, &proof.2)?
        {
            recovered.push(proof.2);
            continue;
        }
        if covered
            && matches!(proof.0.as_str(), "create" | "update" | "mkdir")
            && matches!(proof.1.as_str(), "uncertain" | "sending")
            && let Some((owner, item)) = recovered_create(&db, &inputs, &proof.2)?
            && files
                .remove(&(owner.id.to_string(), item.id.to_string()))
                .is_some()
        {
            represented.insert((owner.id.to_string(), item.id.to_string()));
            recovered.push(proof.2);
            continue;
        }
        if covered
            && proof.1 == "queued"
            && proof.0 == "update"
            && let Some(matched) = checked_unsent(&db, &inputs, &account, &proof.2, &path)?
        {
            match matched {
                Unsent::Redundant => {
                    redundant.push(proof.2);
                    continue;
                }
                Unsent::Edit(detail) => {
                    if let Some(row) = changes.iter_mut().find(|row| {
                        row.account == account
                            && &row.detail == detail
                            && row.queued_update.is_none()
                    }) {
                        // An old file-only choice did not cover this upload.
                        row.key = format!(
                            "{:x}",
                            Sha256::digest(format!("{:?}", (&row.key, &proof.2)))
                        );
                        row.queued_update = Some(proof.2);
                        continue;
                    }
                }
            }
        }
        for row in &mut changes {
            if row.account == account && row.detail.path == Path::new(&path) {
                row.detail.eligible = false;
                row.reason = Some("review-operation");
            }
        }
        let key = format!(
            "{:x}",
            Sha256::digest(format!("{:?}", (&report.incident, &account, &path, &proof)))
        );
        changes.push(Difference {
            account,
            key,
            choice: Choice::Later,
            queued_update: None,
            reason: Some("review-operation"),
            detail: Discrepancy {
                path: path.into(),
                local: None,
                remote: None,
                evidence: format!("{proof:?}"),
                eligible: false,
                copy: None,
            },
        });
    }
    for change in &mut changes {
        if let Some(choice) = previous.get(&change.key)
            && change.allows(*choice)
        {
            change.choice = *choice;
            choices.insert(change.key.clone(), *choice);
        }
    }
    storage::publish_json(root, &choice_path, &choices, true)?;
    storage::publish_json(root, &pending, &Vec::<String>::new(), true)?;
    let mut stmt = db.prepare("SELECT * FROM synced_items")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let account: String = row.get("account_id")?;
        let item = super::row_to_item(row)?;
        if represented.contains(&(account.clone(), item.id.to_string())) {
            continue;
        }
        let observed = files.remove(&(account.clone(), item.id.to_string()));
        let mut baseline = item.clone();
        if let Some(other) = &observed
            && item.local_inode != 0
            && item.kind == super::SyncedKind::File
            && item.remote_md5.as_ref().is_some_and(|s| !s.is_empty())
        {
            baseline.local_modified = other.local_modified;
            if covered
                && inputs.complete
                && inputs.surveys.iter().any(|(owner, survey)| {
                    owner.id.as_str() == account
                        && survey.sources.get(&item.id).is_some_and(|m| {
                            m.inode == other.local_inode && m.size == other.local_size
                        })
                })
            {
                // Both live sides agree and this is the unique, stable
                // regular pair. They may have converged on newer bytes.
                baseline.local_inode = other.local_inode;
                baseline.remote_modified = other.remote_modified;
                baseline.remote_md5 = other.remote_md5.clone();
                baseline.local_size = other.local_size;
            }
        }
        if !inputs.accounts.contains(&account) || observed.as_ref() != Some(&baseline) {
            block(account, item.path, "review-identity");
        }
    }
    for ((account, _), item) in files {
        block(account, item.path, "review-identity")
    }
    for pending in &inputs.pending {
        block(String::new(), pending.into(), "review-operation")
    }
    if !inputs.complete {
        block(String::new(), PathBuf::new(), "review-changed");
    }
    changes.extend(held);
    for row in &mut changes {
        if !row.account.is_empty() && !inputs.accounts.contains(&row.account) {
            // Keep the hold and count. The verified candidate remains private.
            row.account.clear();
            row.detail.path.clear();
            row.detail.evidence.clear();
            row.detail.remote = None;
            row.detail.local = None;
            row.detail.copy = None;
            row.detail.eligible = false;
            row.key.clear();
            row.reason = Some("review-owner");
            row.choice = Choice::Later;
        }
    }
    changes.sort_by(|a, b| (&a.account, &a.detail.path).cmp(&(&b.account, &b.detail.path)));
    Ok(Review {
        root: root.to_owned(),
        report,
        inputs,
        differences: changes.len(),
        rows: changes,
        choices,
        viewed: false,
        inspected: None,
        unsaved: Default::default(),
        redundant,
        recovered,
    })
}

/// Called only under the exclusive profile lock. A crash cancels consent.
/// Return an activation attempt to the exact preserved generation for a new review.
pub(crate) fn resume(root: &Path) -> Result<()> {
    let mut report: Incident = storage::read(&root.join("recovery.json"))?;
    let profile: Installation = storage::read(&root.join("installation.json"))?;
    if report.profile != profile.id || !profile.initialized {
        return Err("recovery.identity".into());
    }
    match report.phase.as_str() {
        "requested" => {
            if report.previous_generation != profile.generation
                || report.previous_journal != profile.journal
                || profile.committing.is_some()
                || profile.state_inode != report.previous_inode
            {
                return Err("recovery.changed".into());
            }
            return choose_quiet(
                root,
                &profile,
                None,
                Some(report.selected.as_deref().ok_or("recovery.selection")?),
            );
        }
        "preserving" | "selecting" => return isolate(root, &profile.id),
        "activating" | "verifying" | "approved" => {}
        _ => return Ok(()),
    }
    let folder = report.path(root)?;
    let previous = folder.join("previous");
    let old = storage::directory(&previous, true)?;
    let original = report.damaged(root)?;
    let active = root.join(Kind::State.file());
    let dir = storage::directory(root, false)?;
    if storage::inspect(&active)? && Some(storage::digest(&active)?) == report.activation_digest {
        storage::standalone(&active)?;
        fs::rename(
            &active,
            folder.join(format!("interrupted-{}.sqlite3", id()?)),
        )?;
        File::open(&folder)?.sync_all()?;
        dir.sync_all()?;
    }
    for suffix in storage::SUFFIXES {
        let name = format!("state.sqlite3{suffix}");
        let before = original.join(&name);
        let held = previous.join(&name);
        let path = root.join(&name);
        let exists = storage::inspect(&path)?;
        if exists && storage::inspect(&held)? {
            return Err("recovery.ambiguous".into());
        }
        let source = if exists { &path } else { &held };
        if storage::inspect(source)? != storage::inspect(&before)?
            || (storage::inspect(source)? && storage::digest(source)? != storage::digest(&before)?)
        {
            return Err("recovery.changed".into());
        }
        if !exists && storage::inspect(&held)? {
            fs::rename(held, path)?;
            #[cfg(test)]
            crate::checks::boundary("rollback");
            old.sync_all()?;
            dir.sync_all()?;
        }
    }
    let candidate = folder.join("candidate/state.sqlite3");
    storage::standalone(&candidate)?;
    if Some(storage::digest(&candidate)?) != report.candidate_digest {
        return Err("recovery.changed".into());
    }
    report.revision = report.revision.checked_add(1).ok_or("recovery.revision")?;
    report.phase = "comparison-required".into();
    let mut original_profile = profile;
    original_profile.state_inode = report.previous_inode;
    original_profile.generation = report.previous_generation;
    original_profile.committing = report.previous_commit;
    original_profile.journal = report.previous_journal.clone();
    storage::publish_json(
        root,
        &root.join("installation.json"),
        &original_profile,
        true,
    )?;
    report.activation_digest = None;
    report.save(root)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StageEvidence {
    op: revolution_drive_application::ports::Operation,
    meta: String,
    data: String,
    version: Option<u64>,
}

fn stage_verified(c: &rusqlite::Connection, inventory: &Inventory, key: &str) -> Result<bool> {
    use rusqlite::OptionalExtension;
    let Some(proof) = inventory.staged.get(key) else {
        return Ok(false);
    };
    let row=c.query_row("SELECT o.* FROM operations o JOIN upload_budget b USING(operation_id)
        WHERE o.operation_id=?1 AND o.attempts>0 AND b.writes>0
        AND ((o.phase IN ('uncertain','sending') AND o.result_id IS NULL) OR (o.phase='confirmed' AND o.result_id=o.item_id AND o.stage IS NOT NULL))
        AND ((o.stage IS NOT NULL AND o.intent IN ('stream-create','stream-update')) OR (o.stage IS NULL AND o.intent='stream-mkdir'))
        AND o.version_id IS NULL AND o.replacement_id IS NULL
        AND NOT EXISTS(SELECT 1 FROM operations a WHERE a.account_id=o.account_id AND a.operation_id!=o.operation_id
          AND a.phase NOT IN ('confirmed','preserved') AND (a.stage=o.stage OR a.item_id=o.item_id OR a.parent_id=o.item_id OR a.replacement_id=o.item_id))
        AND NOT EXISTS(SELECT 1 FROM conflicts h WHERE h.account_id=o.account_id AND h.decision IS NULL)
        AND NOT EXISTS(SELECT 1 FROM synced_items f WHERE f.account_id=o.account_id AND f.item_id=o.item_id)",
        [key],super::journal::read).optional()?;
    Ok(inventory.complete && row.as_ref() == Some(&proof.op))
}

// A verified stage remains on disk through activation. Normal Stream cleanup
// rechecks the exact confirmed revision. Unknown files always veto approval.
fn stage_leases(root: &Path, inputs: &Inventory) -> Result<Vec<File>> {
    let mut expected = std::collections::BTreeMap::new();
    for proof in inputs.staged.values() {
        let intent = &proof.op.intent;
        if intent.action == "stream-mkdir" && intent.stage.is_none() {
            continue;
        }
        let key = intent.stage.as_deref().ok_or("review.stage")?;
        let dir = root.join("staging").join(intent.account.as_str());
        for (ext, digest) in [("json", &proof.meta), ("data", &proof.data)] {
            if expected
                .insert(dir.join(format!("{key}.{ext}")), digest)
                .is_some()
            {
                return Err("review.duplicate".into());
            }
        }
    }
    let mut held = Vec::new();
    for name in ["staging", "versioning/pending"] {
        let dir = root.join(name);
        if matches!(fs::symlink_metadata(&dir),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
            continue;
        }
        storage::directory(&dir, false)?;
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let lease = storage::directory(&path, false)?;
            lease.try_lock()?;
            for file in fs::read_dir(&path)? {
                let file = file?.path();
                if expected.remove(&file) != Some(&storage::digest(&file)?) {
                    return Err("review.stage".into());
                }
            }
            held.push(lease);
        }
    }
    if !expected.is_empty() {
        return Err("review.missing".into());
    }
    Ok(held)
}

async fn stream_folder_proof(
    op: &revolution_drive_application::ports::Operation,
    survey: &Survey,
    options: &Settings,
    provider: &impl DriveService,
    token: &revolution_drive_application::ports::AccessToken,
) -> Option<StageEvidence> {
    use revolution_drive_domain::ItemKind;
    let intent = &op.intent;
    let id = op.planned.as_ref()?;
    let name = intent.provider_name.as_ref()?;
    let parent = intent.parent.as_ref()?;
    if intent.action != "stream-mkdir"
        || intent.stage.is_some()
        || !intent.revision.is_empty()
        || intent.digest.is_some()
        || intent.item.is_some()
        || name.is_empty()
        || !options.temporary.permits(name, true)
        || id == parent
        || !survey.connected.contains(id)
        || intent.path != Path::new("provider").join(parent.as_str()).join(name)
    {
        return None;
    }
    let origin = revolution_drive_application::ports::creation_root(provider, token, parent)
        .await
        .ok()?;
    if origin.root.as_str() != intent.drive || !survey.roots.contains(&origin) {
        return None;
    }
    let (item, version) = provider.recovery_item(token, id, &origin).await.ok()?;
    if revolution_drive_application::ports::receipt_route(provider, token, parent, &intent.route)
        .await
        .ok()?
        != origin
        || !matches!(version, Some(1..))
        || item.id != *id
        || item.kind != ItemKind::Folder
        || !item.capabilities.edit
        || item.name != *name
        || item.parents.as_slice() != std::slice::from_ref(parent)
        || !survey
            .metadata
            .iter()
            .any(|(r, i)| r == &intent.drive && i == &item)
    {
        return None;
    }
    Some(StageEvidence {
        op: op.clone(),
        meta: String::new(),
        data: String::new(),
        version,
    })
}

async fn stage_proof(
    root: &Path,
    op: &revolution_drive_application::ports::Operation,
    records: &[revolution_drive_application::ports::StagedFile],
    survey: &Survey,
    options: &Settings,
    fs: &impl LocalFileSystem,
    (provider, token): (
        &impl DriveService,
        &revolution_drive_application::ports::AccessToken,
    ),
) -> Option<(String, StageEvidence)> {
    use revolution_drive_application::ports::StagedTarget;
    use revolution_drive_domain::ItemKind;
    let intent = &op.intent;
    let key = intent.stage.as_deref()?;
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let file = records
        .iter()
        .find(|f| f.key == key && f.pending && !f.editing)?;
    let parent = intent.parent.as_ref()?;
    if intent.provider_name.as_ref() != Some(&file.name)
        || file
            .expected_parent
            .as_ref()
            .is_some_and(|known| known != parent)
        || (matches!(&file.target, StagedTarget::Existing { .. }) && file.expected_parent.is_none())
        || !options.temporary.permits(&file.name, false)
    {
        return None;
    }
    let dir = root.join("staging").join(intent.account.as_str());
    let json = dir.join(format!("{key}.json"));
    let data = dir.join(format!("{key}.data"));
    let meta = storage::digest(&json).ok()?;
    let content = storage::digest(&data).ok()?;
    let size = fs.metadata(&data).ok()??.size;
    let stamp = file
        .modified
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let (id, drive) = match &file.target {
        StagedTarget::New { parent: expected }
            if intent.action == "stream-create"
                && parent == expected
                && intent.revision == format!("{size}:{stamp}") =>
        {
            (op.planned.as_ref()?, intent.drive.as_str())
        }
        StagedTarget::Existing { id, base_version }
            if intent.action == "stream-update"
                && !base_version.is_empty()
                && intent.item.as_ref() == Some(id)
                && intent.revision == format!("{size}:{stamp}:{:?}:{base_version}", file.name) =>
        {
            (id, op.patch.as_ref()?.root.as_str())
        }
        _ => return None,
    };
    let digest = intent.digest.as_deref()?;
    if digest.is_empty()
        || fs.md5_hex(&data).await.ok()? != digest
        || !survey.connected.contains(id)
    {
        return None;
    }
    let origin = survey.roots.iter().find(|r| r.root.as_str() == drive)?;
    let create = matches!(&file.target, StagedTarget::New { .. });
    if create
        && &revolution_drive_application::ports::creation_route(
            provider,
            token,
            parent,
            &intent.route,
        )
        .await
        .ok()?
            != origin
    {
        return None;
    }
    let (item, version) = provider
        .recovery_binary(token, id, origin, &content)
        .await
        .ok()?;
    if !matches!(version, Some(1..))
        || item.id != *id
        || !item.capabilities.edit
        || item.name != file.name
        || item.parents.as_slice() != std::slice::from_ref(parent)
        || !matches!(&item.kind,ItemKind::File{size:n,md5:Some(hash)} if *n==size && hash==digest)
        || !survey
            .metadata
            .iter()
            .any(|(r, i)| r == drive && i == &item)
        || item.id.as_str().is_empty()
    {
        return None;
    }
    if create
        && &revolution_drive_application::ports::receipt_route(
            provider,
            token,
            parent,
            &intent.route,
        )
        .await
        .ok()?
            != origin
    {
        return None;
    }
    if let Some(proof) = &op.patch
        && (!provider
            .verified_patch(token, proof, &item, &content)
            .await
            .ok()?
            || &revolution_drive_application::ports::creation_route(
                provider,
                token,
                parent,
                &proof.route,
            )
            .await
            .ok()?
                != origin)
    {
        return None;
    }
    if storage::digest(&json).ok()? != meta || storage::digest(&data).ok()? != content {
        return None;
    }
    Some((
        op.id.clone(),
        StageEvidence {
            op: op.clone(),
            meta,
            data: content,
            version,
        },
    ))
}

/// Unrecognized, orphaned and unacknowledged staging records all need review.
pub(crate) fn has_staging(root: &Path) -> Result<bool> {
    for child in ["staging", "versioning/pending"] {
        let path = root.join(child);
        if matches!(fs::symlink_metadata(&path),Err(e) if e.kind()==std::io::ErrorKind::NotFound) {
            continue;
        }
        storage::directory(&path, false)?;
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                return Ok(true);
            }
            storage::directory(&entry.path(), false)?;
            if fs::read_dir(entry.path())?.next().is_some() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

type PriorMappings = Vec<(String, super::SyncedItem)>;
fn prior(
    root: &Path,
) -> Result<(
    String,
    PriorMappings,
    Vec<revolution_drive_application::ports::Operation>,
)> {
    let dir = storage::lease(root, false)?;
    dir.try_lock_shared()?;
    let report: Incident = storage::read(&root.join("recovery.json"))?;
    if report.phase != "comparison-required" || report.selected.is_none() {
        return Err("recovery.phase".into());
    }
    let path = report.path(root)?.join("candidate/state.sqlite3");
    storage::standalone(&path)?;
    let digest = storage::digest(&path)?;
    if Some(&digest) != report.candidate_digest.as_ref() {
        return Err("recovery.changed".into());
    }
    let db = storage::connect(&path, false, true)?;
    schema::validate(&db, Kind::State, &report.profile)?;
    let items = db
        .prepare("SELECT * FROM synced_items")?
        .query_map([], |row| {
            Ok((row.get("account_id")?, super::row_to_item(row)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let updates=db.prepare("SELECT * FROM operations WHERE (phase IN ('uncertain','sending') OR (phase='confirmed' AND stage IS NOT NULL AND result_id=item_id))
        AND ((intent IN ('update','stream-update') AND revision LIKE 'drive-patch/1/%') OR (intent IN ('stream-create','stream-mkdir','create','mkdir') AND revision LIKE 'drive-create/1/%'))")?
        .query_map([],super::journal::read)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((digest, items, updates))
}

/// Public recovery errors never expose adapter responses or private coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InventoryError {
    Account,
    Local,
    Drive,
    Changed,
}
/// Collect fresh evidence using only read operations on the configured adapters.
pub async fn inventory<A: Authenticator, C: CredentialStore>(
    root: &Path,
    accounts: &impl AccountRepository,
    settings: &impl SettingsRepository,
    tokens: &TokenProvider<A, C>,
    drive: &impl DriveService,
    fs: &impl LocalFileSystem,
) -> std::result::Result<Inventory, InventoryError> {
    let (digest, previous, updates) = prior(root).map_err(|_| InventoryError::Changed)?;
    let revision = accounts.revision().map_err(|_| InventoryError::Account)?;
    let options = settings.load().map_err(|_| InventoryError::Local)?;
    if !settings.valid_root(&options.sync_root)
        || root.starts_with(&options.sync_root)
        || options.sync_root.starts_with(root)
    {
        return Err(InventoryError::Local);
    }
    let mut inputs = Inventory {
        staged: Default::default(),
        updates: Default::default(),
        creates: Default::default(),
        accounts: Default::default(),
        files: Default::default(),
        pending: Default::default(),
        settings: Some(options.clone()),
        surveys: Vec::new(),
        candidate: Some(digest),
        complete: false,
    };
    for account in accounts.list().map_err(|_| InventoryError::Account)? {
        let owner = account.id.as_str().to_owned();
        if owner.is_empty() || !inputs.accounts.insert(owner.clone()) {
            return Err(InventoryError::Account);
        }
        let token = tokens
            .access_token(&account)
            .await
            .map_err(|_| InventoryError::Account)?;
        let saved = previous
            .iter()
            .filter(|(id, _)| id == &owner)
            .map(|(_, i)| i.clone())
            .collect();
        let data = survey(drive, fs, &token, &account, &options, saved)
            .await
            .map_err(|err| {
                use revolution_drive_application::AppError;
                match err {
                    AppError::Auth(_)
                    | AppError::Credentials(_)
                    | AppError::MissingCredentials(_) => InventoryError::Account,
                    AppError::Drive(e) if e.is_revoked() || e.is_locked() => {
                        InventoryError::Account
                    }
                    AppError::Drive(_) => InventoryError::Drive,
                    AppError::LocalFolderMissing(_)
                    | AppError::Storage(_)
                    | AppError::InvalidSyncRoot(_) => InventoryError::Local,
                    _ => InventoryError::Changed,
                }
            })?;
        for file in &data.verified {
            if inputs
                .files
                .insert((owner.clone(), file.id.to_string()), file.clone())
                .is_some()
            {
                return Err(InventoryError::Changed);
            }
        }
        if options.mode(&account.id) == revolution_drive_domain::SyncMode::Stream
            && data.unresolved == 0
            && let Ok(records) = fs.inspect_stages(&root.join("staging"), &account.id)
        {
            for op in updates
                .iter()
                .filter(|op| op.intent.account == account.id && op.intent.stage.is_some())
            {
                if let Some((id, proof)) =
                    stage_proof(root, op, &records, &data, &options, fs, (drive, &token)).await
                {
                    inputs.staged.insert(id, proof);
                }
            }
        }
        for op in updates.iter().filter(|op| op.intent.account == account.id) {
            if op.intent.action == "stream-mkdir"
                && data.unresolved == 0
                && options.mode(&account.id) == revolution_drive_domain::SyncMode::Stream
                && let Some(proof) = stream_folder_proof(op, &data, &options, drive, &token).await
            {
                inputs.staged.insert(op.id.clone(), proof);
            }
            if op.phase == "confirmed"
                || !matches!(op.intent.action.as_str(), "update" | "create" | "mkdir")
            {
                continue;
            }
            let Some(id) = op.intent.item.as_ref().or(op.planned.as_ref()) else {
                continue;
            };
            let directory = op.intent.action == "mkdir";
            let kind = if directory {
                super::SyncedKind::Folder
            } else {
                super::SyncedKind::File
            };
            let Some(saved) = data
                .verified
                .iter()
                .find(|f| f.id == *id && f.path == op.intent.path && f.kind == kind)
            else {
                continue;
            };
            let Some(source) = data.verified_sources.get(id) else {
                continue;
            };
            let Some((_, item)) = data
                .metadata
                .iter()
                .find(|(root, item)| root == &op.intent.drive && item.id == *id)
            else {
                continue;
            };
            let path = options.account_dir(&account).join(&saved.path);
            if let Some(proof) = op.patch.as_ref() {
                let checksum = fs
                    .sha256_hex(&path, *source)
                    .await
                    .map_err(|_| InventoryError::Local)?;
                if let Some(parent) = &op.intent.parent
                    && proof.route.first() == Some(parent)
                    && proof.route.last() == Some(&saved.selection)
                    && drive
                        .verified_patch(&token, proof, item, &checksum)
                        .await
                        .map_err(|_| InventoryError::Drive)?
                    && revolution_drive_application::ports::creation_route(
                        drive,
                        &token,
                        parent,
                        &proof.route,
                    )
                    .await
                    .is_ok_and(|r| r.root == proof.root && data.roots.contains(&r))
                    && fs
                        .sha256_hex(&path, *source)
                        .await
                        .is_ok_and(|current| current == checksum)
                {
                    inputs.updates.insert(op.id.clone(), checksum);
                }
                continue;
            }
            // A saved mapping alone cannot certify today's ancestry or
            // access. Check both sides of the targeted receipt lookup.
            let (Some(parent), Some(planned)) = (&op.intent.parent, &op.planned) else {
                continue;
            };
            let route = &op.intent.route;
            if planned != id
                || route.first() != Some(parent)
                || route.last() != Some(&saved.selection)
                || !options.is_selected(&account.id, &saved.selection)
                || item.parents.as_slice() != std::slice::from_ref(parent)
                || !item.capabilities.edit
            {
                continue;
            }
            let Ok(origin) =
                revolution_drive_application::ports::creation_route(drive, &token, parent, route)
                    .await
            else {
                continue;
            };
            if origin.root.as_str() != op.intent.drive || !data.roots.contains(&origin) {
                continue;
            }
            let (observed, proof) = if directory {
                (
                    drive.recovery_item(&token, id, &origin).await,
                    CreateProof::Folder,
                )
            } else {
                let checksum = fs
                    .sha256_hex(&path, *source)
                    .await
                    .map_err(|_| InventoryError::Local)?;
                (
                    drive.recovery_binary(&token, id, &origin, &checksum).await,
                    CreateProof::Binary(checksum),
                )
            };
            let (confirmed, version) = observed.map_err(|_| InventoryError::Drive)?;
            // The Google adapter requires a positive revision. Other
            // providers may omit it consistently in both observations.
            if confirmed == *item
                && version == data.versions.get(id).copied()
                && version != Some(0)
                && revolution_drive_application::ports::receipt_route(drive, &token, parent, route)
                    .await
                    .is_ok_and(|root| root == origin)
                && fs
                    .metadata(&path)
                    .is_ok_and(|current| current == Some(*source))
                && match &proof {
                    CreateProof::Folder => source.is_dir,
                    CreateProof::Binary(expected) => fs
                        .sha256_hex(&path, *source)
                        .await
                        .is_ok_and(|current| current == *expected),
                }
            {
                inputs.creates.insert(op.id.clone(), proof);
            }
        }
        inputs.surveys.push((account, data));
    }
    inputs.surveys.sort_by(|a, b| a.0.id.cmp(&b.0.id));
    inputs.complete = revision()
        && settings.load().map_err(|_| InventoryError::Local)? == options
        && options
            .selections
            .keys()
            .chain(options.streamed.iter())
            .chain(options.offline.keys())
            .all(|id| inputs.accounts.contains(id.as_str()));
    Ok(inputs)
}

/// Compatibility barrier for older clients. A blank candidate can never
/// re-establish identity or ownership of unsent operations.
pub fn reconstruct(_root: &Path) -> std::result::Result<(), PortError> {
    Err(PortError::isolation())
}

impl Incident {
    pub fn needs_setup(&self) -> bool {
        self.selected.is_none()
            && matches!(
                self.phase.as_str(),
                "setup-required" | "reconstruction-required" | "comparison-required"
            )
    }
    pub fn redetect(root: &Path) -> std::result::Result<(), PortError> {
        fn run(root: &Path) -> Result<()> {
            let dir = storage::lease(root, false)?;
            dir.try_lock()?;
            let report: Incident = storage::read(&root.join("recovery.json"))?;
            let owner: Installation = storage::read(&root.join("installation.json"))?;
            if !owner.initialized
                || report.profile != owner.id
                || storage::inspect(&root.join("successor.json"))?
            {
                return Err("recovery.phase".into());
            }
            if matches!(report.phase.as_str(), "preserving" | "selecting") {
                // A rescan under the exclusive lease can restart only
                // evidence preservation and selection, never activation.
                if report.previous_generation != owner.generation
                    || report.previous_journal != owner.journal
                    || report.previous_inode != owner.state_inode
                    || report.previous_commit != owner.committing
                {
                    return Err("recovery.changed".into());
                }
                if report.phase == "selecting" {
                    report.check_original(root)?;
                }
                return resume(root);
            }
            if report.phase == "requested" {
                // A failed manual selection can be replaced by a newly
                // verified snapshot, never by an automatic return to sync.
                return choose_quiet(root, &owner, None, None);
            }
            if !(report.needs_setup()
                || report.phase == "incomplete-search"
                || (report.phase == "comparison-required" && report.selected.is_some()))
            {
                return Err("recovery.phase".into());
            }
            report.check_original(root)?;
            select(root, &owner.id, Some(&report), None, false)
        }
        run(root).map_err(PortError::new)
    }
    fn check_original(&self, root: &Path) -> Result<()> {
        self.path(root)?;
        let damaged = self.damaged(root)?;
        for suffix in storage::SUFFIXES {
            let name = format!("state.sqlite3{suffix}");
            let source = root.join(&name);
            let held = damaged.join(name);
            if storage::inspect(&source)? != storage::inspect(&held)?
                || (storage::inspect(&source)?
                    && storage::digest(&source)? != storage::digest(&held)?)
            {
                return Err("recovery.changed".into());
            }
        }
        Ok(())
    }
    fn check_loss(&self, root: &Path) -> Result<Installation> {
        let prior: Installation = storage::read(&root.join("installation.json"))?;
        if !self.needs_setup()
            || backup::incomplete(root)?
            || self.phase != "setup-required"
            || !prior.initialized
            || prior.id != self.profile
            || storage::inspect(&root.join("successor.json"))?
            || storage::read::<Incident>(&root.join("recovery.json"))? != *self
        {
            return Err("recovery.phase".into());
        }
        self.check_original(root)?;
        for path in backup::snapshots(root, &backup::CLASSES)? {
            match backup::verified(&path, Kind::State, &prior.id) {
                Ok(_) => return Err("recovery.backup_returned".into()),
                Err(error) if transient(&*error) => return Err(error),
                _ => {}
            }
        }
        Ok(prior)
    }
}

/// A successor is unreachable by services until its single durable publication.
/// Each preserved profile stays locked in recovery and retains its own queue.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Successor {
    previous: String,
    child: String,
    owner: String,
}

pub fn current(base: &Path) -> std::result::Result<PathBuf, PortError> {
    fn resolve(base: &Path) -> Result<PathBuf> {
        let mut path = base.to_owned();
        if !base.try_exists()? {
            return Ok(path);
        }
        while match fs::symlink_metadata(path.join("successor.json")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
            Ok(_) => storage::inspect(&path.join("successor.json"))?,
        } {
            let next: Successor = storage::read(&path.join("successor.json"))?;
            let old: Installation = storage::read(&path.join("installation.json"))?;
            let incident: Incident = storage::read(&path.join("recovery.json"))?;
            next.child.parse::<u128>()?;
            if old.id != next.previous || !incident.needs_setup() || incident.profile != old.id {
                return Err("recovery.lineage".into());
            }
            path = path.join("profiles").join(next.child);
            let new: Installation = storage::read(&path.join("installation.json"))?;
            if !new.initialized || new.id != next.owner || new.id == old.id {
                return Err("recovery.successor".into());
            }
        }
        Ok(path)
    }
    resolve(base).map_err(PortError::new)
}

/// Publish only after the client has secured distinct empty roots, saved
/// separate settings and rechecked the entire reviewed account list.
pub fn replace(
    root: &Path,
    report: &Incident,
    prepare: impl FnOnce(&Path) -> std::result::Result<Vec<(PathBuf, File)>, PortError>,
) -> std::result::Result<(), PortError> {
    let run = || -> Result<()> {
        let dir = storage::lease(root, false)?;
        dir.try_lock()?;
        let previous = report.check_loss(root)?;
        let child = id()?;
        let path = root.join("profiles").join(&child);
        if path.try_exists()? {
            return Err("recovery.occupied".into());
        }
        drop(super::Profile::initialize(&path)?);
        let marker = path.join("installation.json");
        let mut next: Installation = storage::read(&marker)?;
        next.mass_paused = previous.mass_paused;
        next.incident = previous.incident.clone();
        next.observations = previous.observations.clone();
        next.mass_summary = previous.mass_summary.clone();
        super::mass::inherit(root, &previous, &path, &mut next)?;
        next.storage_paused = previous.storage_paused;
        next.manual_paused =
            previous.manual_paused || storage::inspect(&root.join("manual-pause.json"))?;
        storage::json(&marker, &next, true)?;
        let link = Successor {
            previous: previous.id.clone(),
            child,
            owner: next.id.clone(),
        };
        report.check_loss(root)?;
        let destinations = prepare(&path)?;
        if destinations.is_empty() {
            return Err("recovery.no_destinations".into());
        }
        // A returned disk or an independent incident invalidates authorization
        // even if it appeared while the destination was being prepared.
        let current = report.check_loss(root)?;
        super::mass::check(root, &current, true)?;
        super::mass::check(&path, &next, true)?;
        if current.activity != previous.activity
            || current.mass_paused != previous.mass_paused
            || current.incident != previous.incident
            || current.mass_summary != previous.mass_summary
            || current.observations != previous.observations
            || current.manual_paused != previous.manual_paused
            || current.storage_paused != previous.storage_paused
            || current.generation != previous.generation
            || current.committing != previous.committing
        {
            return Err("recovery.changed".into());
        }
        use std::os::unix::fs::MetadataExt;
        let mut identities = std::collections::BTreeSet::new();
        let parent = destinations[0].0.parent().ok_or("recovery.root")?;
        if fs::read_dir(parent)?.count() != destinations.len() {
            return Err("recovery.contents".into());
        }
        for (child, pin) in &destinations {
            let a = pin.metadata()?;
            let b = fs::symlink_metadata(child)?;
            if child.parent() != Some(parent)
                || child.canonicalize()? != *child
                || !b.is_dir()
                || b.mode() & 0o077 != 0
                || (a.dev(), a.ino()) != (b.dev(), b.ino())
                || !identities.insert((a.dev(), a.ino()))
                || fs::read_dir(child)?.next().is_some()
            {
                return Err("recovery.changed".into());
            }
        }
        storage::publish_json(root, &root.join("successor.json"), &link, false)
    };
    run().map_err(PortError::new)
}

// Only an independently verified, unique Mirror pair can close a dispatched
// create. No provider request, synthetic receipt or edit of the source image.
fn recovered_create<'a>(
    db: &rusqlite::Connection,
    inputs: &'a Inventory,
    key: &str,
) -> Result<Option<(&'a Account, &'a super::SyncedItem)>> {
    use rusqlite::OptionalExtension;
    if inputs.updates.contains_key(key) {
        let Some(op)=db.query_row("SELECT o.* FROM operations o JOIN upload_budget b USING(operation_id)
            WHERE o.operation_id=?1 AND o.intent='update' AND o.phase IN ('uncertain','sending')
            AND o.attempts>0 AND b.writes>0 AND o.result_id IS NULL AND o.stage IS NULL AND o.version_id IS NULL AND o.replacement_id IS NULL
            AND NOT EXISTS(SELECT 1 FROM operations a WHERE a.operation_id!=o.operation_id AND a.account_id=o.account_id AND a.phase NOT IN ('confirmed','preserved') AND (a.item_id=o.item_id OR a.path=o.path OR a.replacement_id=o.item_id))
            AND NOT EXISTS(SELECT 1 FROM conflicts h WHERE h.account_id=o.account_id AND h.decision IS NULL)",
            [key],super::journal::read).optional()? else{return Ok(None)};
        let t = &op.intent;
        let (Some(proof), Some(id), Some(parent), Some(name), Some(digest)) =
            (&op.patch, &t.item, &t.parent, &t.provider_name, &t.digest)
        else {
            return Ok(None);
        };
        let Some((owner, survey)) = inputs.surveys.iter().find(|(o, _)| o.id == t.account) else {
            return Ok(None);
        };
        let Some(item) = inputs.files.get(&(t.account.to_string(), id.to_string())) else {
            return Ok(None);
        };
        let Some(saved) = db
            .query_row(
                "SELECT * FROM synced_items WHERE account_id=?1 AND item_id=?2",
                rusqlite::params![t.account.as_str(), id.as_str()],
                super::row_to_item,
            )
            .optional()?
        else {
            return Ok(None);
        };
        if inputs.complete && survey.unresolved==0 && survey.connected.contains(id)
            && saved.path==t.path && saved.selection==item.selection && item.path==t.path && saved.revision()==t.revision
            && item.kind==super::SyncedKind::File && !digest.is_empty() && item.remote_md5.as_ref()==Some(digest)
            && survey.sources.get(id).is_some_and(|m|t.matches_source(&saved,m) && item.local_inode==m.inode && item.local_size==m.size)
            && inputs.settings.as_ref().is_some_and(|s|s.is_selected(&owner.id,&item.selection) && s.temporary.path(&item.path,false) && s.temporary.permits(name,false))
            && survey.verified.iter().filter(|v|v.local_inode==item.local_inode||v.path==item.path).count()==1
            && !survey.differences.iter().any(|d|d.path==item.path)
            && survey.metadata.iter().any(|(root,i)|*root==t.drive && root==proof.root.as_str() && i.id==*id && i.name==*name
                && i.capabilities.edit && i.parents.as_slice()==std::slice::from_ref(parent)
                && matches!(&i.kind,revolution_drive_domain::ItemKind::File{size,md5:Some(hash)} if *size==item.local_size && hash==digest)){
                    return Ok(Some((owner,item)))
            }
        return Ok(None);
    }
    let Some(op)=db.query_row("SELECT o.* FROM operations o JOIN upload_budget b USING(operation_id)
      WHERE o.operation_id=?1 AND o.phase IN ('uncertain','sending') AND o.intent IN ('create','mkdir')
      AND o.revision LIKE 'drive-create/1/%' AND o.result_id IS NULL AND o.attempts>0 AND b.writes>0
      AND o.stage IS NULL AND o.version_id IS NULL AND o.replacement_id IS NULL
      AND NOT EXISTS(SELECT 1 FROM synced_items s WHERE s.account_id=o.account_id AND (s.item_id=o.item_id OR s.path=o.path OR s.selection_id=o.item_id))
      AND NOT EXISTS(SELECT 1 FROM operations a WHERE a.operation_id!=o.operation_id AND (a.result_id=o.item_id OR a.item_id=o.item_id OR a.replacement_id=o.item_id OR a.parent_id=o.item_id))
      AND NOT EXISTS(SELECT 1 FROM stream_names n WHERE n.item_id=o.item_id OR n.folder_id=o.item_id)
      AND NOT EXISTS(SELECT 1 FROM conflicts h WHERE h.account_id=o.account_id AND h.decision IS NULL)",
        [key],super::journal::read).optional()? else{return Ok(None)};
    let intent = &op.intent;
    let (Some(id), Some(parent), Some(name)) = (&op.planned, &intent.parent, &intent.provider_name)
    else {
        return Ok(None);
    };
    let directory = intent.action == "mkdir";
    if !matches!(
        (directory, inputs.creates.get(&op.id)),
        (true, Some(CreateProof::Folder)) | (false, Some(CreateProof::Binary(_)))
    ) {
        return Ok(None);
    }
    let Some((owner, survey)) = inputs
        .surveys
        .iter()
        .find(|(owner, _)| owner.id == intent.account)
    else {
        return Ok(None);
    };
    let account = intent.account.to_string();
    let Some(item) = inputs.files.get(&(account.clone(), id.to_string())) else {
        return Ok(None);
    };
    if !inputs.complete || survey.unresolved!=0 || !survey.connected.contains(id)
        || intent.route.first()!=Some(parent) || intent.route.last()!=Some(&item.selection)
        || item.path!=intent.path || item.local_inode==0
        || if directory{
            item.kind!=super::SyncedKind::Folder || !survey.verified_sources.get(id).is_some_and(|m|m.is_dir && item.local_inode==m.inode && intent.revision==format!("directory/1/{}/{}",m.device,m.inode))
        }else{
            item.kind!=super::SyncedKind::File || intent.revision!=format!("source:{}:{}:{:?}",item.local_inode,item.local_size,item.local_modified)
            || intent.source.is_some_and(|s| !survey.verified_sources.get(id).is_some_and(|m|!m.is_dir && s==m.into()))
            || intent.digest.as_ref().is_none_or(|d|d.is_empty() || item.remote_md5.as_ref()!=Some(d))
        }
        || intent.path.file_name().and_then(|n|n.to_str())!=Some(name)
        || !inputs.settings.as_ref().is_some_and(|s|s.is_selected(&owner.id,&item.selection)
            && s.temporary.path(&item.path,directory) && s.temporary.permits(name,directory))
        || survey.verified.iter().filter(|v|v.local_inode==item.local_inode||v.path==item.path).count()!=1
        || survey.differences.iter().any(|d|d.path==item.path || d.local.is_some_and(|m|m.inode==item.local_inode))
        || !survey.metadata.iter().any(|(drive,i)|*drive==intent.drive && i.id==*id && i.name==*name
            && i.capabilities.edit && i.parents.as_slice()==std::slice::from_ref(parent)
            && if directory{i.kind==revolution_drive_domain::ItemKind::Folder}else{matches!(&i.kind,revolution_drive_domain::ItemKind::File{size,md5:Some(hash)} if *size==item.local_size && Some(hash)==intent.digest.as_ref())}){
        return Ok(None)
    }
    let Some(folder) = inputs.files.get(&(account.clone(), parent.to_string())) else {
        return Ok(None);
    };
    if folder.kind!=super::SyncedKind::Folder || folder.selection!=item.selection
        || item.path.parent()!=Some(folder.path.as_path()) || folder.local_inode==0
        || !db.prepare("SELECT 1 FROM synced_items WHERE account_id=?1 AND item_id=?2 AND selection_id=?3 AND path=?4 AND local_inode=?5 AND kind='folder'")?
            .exists(rusqlite::params![account,parent.as_str(),item.selection.as_str(),folder.path.to_str(),i64::try_from(folder.local_inode)?])?{
        return Ok(None)
    }
    Ok(Some((owner, item)))
}

enum Unsent<'a> {
    Redundant,
    Edit(&'a Discrepancy),
}

fn checked_unsent<'a>(
    db: &rusqlite::Connection,
    inputs: &'a Inventory,
    account: &str,
    operation: &str,
    path: &str,
) -> Result<Option<Unsent<'a>>> {
    use rusqlite::OptionalExtension;
    let Some(op) = db.query_row(
        "SELECT o.* FROM operations o JOIN upload_budget b USING(operation_id)
         WHERE o.operation_id=?1 AND o.account_id=?2 AND o.path=?3
         AND o.operation_id!='' AND o.drive_id!=''
         AND o.phase='queued' AND o.intent='update' AND o.attempts=0 AND o.retry_at=0
         AND o.stage IS NULL AND o.version_id IS NULL AND o.replacement_id IS NULL
         AND o.result_id IS NULL AND o.revision!='' AND o.item_id!='' AND o.digest!=''
         AND b.writes=0 AND b.rounds=0 AND b.probes=0 AND b.terminal=0 AND b.last_at=0 AND b.reason='pending'
         AND NOT EXISTS (SELECT 1 FROM conflicts c WHERE c.account_id=o.account_id AND c.decision IS NULL AND (c.item_id=o.item_id OR c.path=o.path))
         AND NOT EXISTS (SELECT 1 FROM operations other WHERE other.account_id=o.account_id
             AND other.operation_id!=o.operation_id AND other.phase NOT IN ('confirmed','preserved')
             AND (other.item_id=o.item_id OR other.replacement_id=o.item_id OR other.path=o.path))",
        [operation, account, path], super::journal::read,
    ).optional()? else {return Ok(None)};
    let intent = &op.intent;
    if inputs.settings.as_ref().is_some_and(|s| {
        !s.temporary.path(&intent.path, false)
            || intent
                .provider_name
                .as_deref()
                .is_some_and(|name| !s.temporary.permits(name, false))
    }) {
        return Ok(None);
    }
    let (Some(id), Some(digest)) = (&intent.item, &intent.digest) else {
        return Ok(None);
    };
    let Some(saved) = db
        .query_row(
            "SELECT * FROM synced_items WHERE account_id=? AND item_id=?",
            [account, id.as_str()],
            super::row_to_item,
        )
        .optional()?
    else {
        return Ok(None);
    };
    let Some((owner, survey)) = inputs
        .surveys
        .iter()
        .find(|(owner, _)| owner.id == intent.account)
    else {
        return Ok(None);
    };
    if let Some(local) = inputs.files.get(&(account.into(), id.to_string())) {
        // The original R4 case also supports older intents without a recorded name or parent.
        let same = intent.revision == saved.revision() && intent.revision == local.revision()
            && (intent.source.is_none() || survey.sources.get(id).is_some_and(|m|intent.matches_source(&saved,m)))
            && local.local_inode != 0 && local.path == Path::new(path)
            && local.remote_md5.as_ref() == Some(digest)
            && survey.metadata.iter().any(|(root,item)| {
                *root == intent.drive && item.id == *id && item.capabilities.edit
                && intent.provider_name.as_ref().is_none_or(|name| name == &item.name)
                && item.parents.len() == 1 && intent.parent.as_ref().is_none_or(|parent| item.parents[0] == *parent)
                && matches!(&item.kind,revolution_drive_domain::ItemKind::File{md5:Some(hash),size,..} if hash==digest && *size==local.local_size)
            });
        return Ok(same.then_some(Unsent::Redundant));
    }
    if !inputs.complete
        || !inputs.accounts.contains(account)
        || !inputs.settings.as_ref().is_some_and(|s| {
            s.mode(&owner.id) == revolution_drive_domain::SyncMode::Mirror
                && s.is_selected(&owner.id, &saved.selection)
        })
    {
        return Ok(None);
    }
    Ok(survey.edited_update(&saved, intent).map(Unsent::Edit))
}

/// A database inspection never opens an ordinary profile or starts a worker.
#[derive(Clone, Debug, Default)]
pub struct Health {
    pub active_valid: Option<bool>,
    pub archive_valid: Option<bool>,
    pub protection: Option<super::protection::Usage>,
    pub state: Option<u64>,
    pub index: Option<u64>,
    pub recovery: bool,
    pub interval: Option<(i64, i64)>,
    pub review_revision: Option<u64>,
    pub manual: bool,
    pub mass: bool,
    pub maintenance: bool,
    pub storage: bool,
    pub backups: Vec<CopyInfo>,
    pub rejected: usize,
}
#[derive(Clone, Debug)]
pub struct CopyInfo {
    pub continuous: Option<bool>,
    pub id: String,
    pub class: &'static str,
    pub utc: u64,
    pub size: u64,
    pub generation: i64,
}
pub fn health(root: &Path) -> Result<Health> {
    let dir = storage::lease(root, false)?;
    dir.try_lock_shared()?;
    let guard = storage::lock(&root.join("locks/authority"))?;
    guard.try_lock_shared()?;
    let p: Installation = storage::read(&root.join("installation.json"))?;
    if p.journal.is_some() && !storage::inspect(&root.join("recovery.json"))? {
        // Keep diagnostics readable when the current coverage image is lost.
        // Latch the fault before any other client can dispatch.
        if super::segments::points::validate_image(root, &p).is_err() {
            let marker = root.join("maintenance.json");
            if !storage::inspect(&marker)? {
                storage::json(&marker, &p.id, false)?;
            }
        }
    }
    health_under_lock(root)
}
fn health_under_lock(root: &Path) -> Result<Health> {
    let p: Installation = storage::read(&root.join("installation.json"))?;
    if !p.initialized || p.id.is_empty() {
        return Err("profile.incomplete".into());
    }
    let recovery = storage::inspect(&root.join("recovery.json"))?;
    let source = if recovery {
        None
    } else {
        storage::connect(&root.join(Kind::State.file()), false, true).ok()
    };
    let mut health = Health {
        protection: super::protection::inspect(root, source.as_ref()).ok(),
        recovery,
        interval: Incident::status(root)?
            .and_then(|r| r.unverified)
            .or_else(|| p.journal.as_ref().map(super::segments::interval)),
        review_revision: Incident::status(root).ok().flatten().map(|r| r.revision),
        manual: p.manual_paused || storage::inspect(&root.join("manual-pause.json"))?,
        mass: p.mass_held() || super::mass::check(root, &p, true).is_err(),
        maintenance: storage::inspect(&root.join("maintenance.json"))?,
        storage: p.storage_paused
            || storage::pressure(root)?.0
            || p.committing.is_some()
            || storage::inspect(&root.join("maintenance.json"))?,
        ..Default::default()
    };
    for kind in [Kind::State, Kind::Stream] {
        if recovery && kind == Kind::State {
            continue;
        }
        let file = root.join(kind.file());
        if let Ok(db) = storage::connect(&file, false, true)
            && let Ok(tx) = db.unchecked_transaction()
            && schema::validate(&tx, kind, &p.id).ok() == Some(kind.version())
        {
            let size = Some(file.metadata()?.len());
            if kind == Kind::State {
                if storage::identity(&file)?.1 == p.state_inode.ok_or("profile.identity")?
                    && super::segments::verify(&tx, root, &p).is_ok()
                {
                    health.state = size
                }
            } else {
                health.index = size
            }
        }
    }
    let mut routes = Vec::new();
    for class in backup::CLASSES {
        for path in backup::snapshots(root, &[class])? {
            match backup::verified(&path, Kind::State, &p.id) {
                Ok((m, db)) if m.generation <= p.generation => {
                    routes.push((
                        m.cut.map(|pair| pair.0),
                        super::segments::points::live(&db).unwrap_or(true),
                    ));
                    health.backups.push(CopyInfo {
                        continuous: None,
                        id: m.snapshot,
                        class,
                        utc: m.utc,
                        size: m.length,
                        generation: m.generation,
                    })
                }
                Err(_) if backup::verified(&path, Kind::Stream, &p.id).is_ok() => continue,
                _ => health.rejected += 1,
            }
        }
    }
    super::segments::diagnose(root, &p, &mut health, &routes)?;
    health
        .backups
        .sort_by_key(|m| std::cmp::Reverse((m.generation, m.utc)));
    Ok(health)
}
/// Active clients hold a shared lease. Publish the pause under the
/// same gates as dispatch, then defer copying to exclusive startup.
pub fn choose(root: &Path, id: &str) -> Result<()> {
    let dir = storage::lease(root, false)?;
    let quiet = match dir.try_lock() {
        Ok(()) => true,
        Err(std::fs::TryLockError::WouldBlock) => {
            dir.try_lock_shared()?;
            false
        }
        Err(e) => return Err(e.into()),
    };
    let manual = storage::lock(&root.join("locks/manual"))?;
    manual.try_lock()?;
    let writer = storage::lock(&root.join("locks/authority"))?;
    writer.try_lock()?;
    let p: Installation = storage::read(&root.join("installation.json"))?;
    if !p.initialized || p.committing.is_some() || storage::inspect(&root.join("successor.json"))? {
        return Err("profile.paused".into());
    }
    let current = Incident::status(root)?;
    if !quiet {
        if current.is_some() || !health_under_lock(root)?.backups.iter().any(|b| b.id == id) {
            return Err("recovery.selection".into());
        }
        let mut request = initial_incident(root, &p, &p.id)?;
        request.phase = "requested".into();
        request.selected = Some(id.into());
        return storage::publish_json(root, &root.join("recovery.json"), &request, false);
    }
    choose_quiet(root, &p, current.as_ref(), Some(id))
}
fn choose_quiet(
    root: &Path,
    p: &Installation,
    current: Option<&Incident>,
    id: Option<&str>,
) -> Result<()> {
    if let Some(incident) = current {
        if incident.phase != "comparison-required" || incident.profile != p.id {
            return Err("recovery.phase".into());
        }
        incident.check_original(root)?;
    } else {
        let path = root.join(Kind::State.file());
        if Some(storage::identity(&path)?.1) != p.state_inode {
            return Err("recovery.identity".into());
        }
        let db = storage::connect(&path, false, true)?;
        schema::validate(&db, Kind::State, &p.id)?;
        if schema::generation(&db)? != p.generation {
            return Err("recovery.generation".into());
        }
    }
    select(root, &p.id, current, id, false)
}

#[cfg(test)]
mod source_dependencies {
    use super::*;
    use crate::{AccountId, Profile, SyncStateStore, segments::FAULT};
    use revolution_drive_application::ports::{Intent, Journal};
    use revolution_drive_domain::DriveItemId;

    #[test]
    fn j7_up09_recovery_uses_the_claims_of_the_image_before_replay() {
        private_volume!();
        for (earlier_claim, extra) in [(true, false), (false, false), (false, true)] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let state = Profile::initialize(root).unwrap().0;
            let tip = || {
                let p: Installation = storage::read(&root.join("installation.json")).unwrap();
                p.journal.unwrap().cut.path(root).unwrap()
            };
            let owner = AccountId::new("one");
            let parent = DriveItemId::new("parent");
            let id = DriveItemId::new("bound");
            FAULT.set("rotate");
            state.set_cursor(&owner, "old").unwrap();
            let old = tip();
            state.set_cursor(&owner, "before").unwrap();
            assert_ne!(old, tip());
            if !earlier_claim {
                state.create_backup().unwrap();
            }
            let intent = Intent::provider(&owner, "stream-mkdir", None, Some(&parent), "new");
            let op = state.bind(&state.enqueue(intent).unwrap(), &id).unwrap();
            let binding = tip();
            state.dispatch(&op).unwrap();
            state.uncertain(&op).unwrap();
            let pending = state.pending(&owner).unwrap().remove(0);
            assert_eq!(pending.phase, "uncertain");
            assert_ne!(binding, tip());
            let newer = if extra {
                state.create_backup().unwrap();
                Some(health(root).unwrap().backups[0].id.clone())
            } else {
                None
            };
            if earlier_claim {
                state.create_backup().unwrap();
                state.confirm(&pending, &id, &[]).unwrap();
            }
            FAULT.set("");
            drop(state);
            if !earlier_claim {
                fs::remove_file(old).unwrap();
            }
            fs::remove_file(root.join("state.sqlite3")).unwrap();
            assert!(Profile::open(root).is_err());
            let inventory = || {
                let mut inputs = crate::checks::empty();
                inputs.accounts.insert(owner.to_string());
                if !earlier_claim {
                    inputs.staged.insert(
                        pending.id.clone(),
                        StageEvidence {
                            op: pending.clone(),
                            meta: String::new(),
                            data: String::new(),
                            version: None,
                        },
                    );
                }
                inputs
            };
            if let Some(newer) = newer {
                let initial = Incident::status(root).unwrap().unwrap();
                assert_ne!(initial.selected.as_ref(), Some(&newer));
                assert!(initial.rejected.iter().any(|r| r.contains(&newer)));
                assert!(initial.restored_commits.is_some());
                let mut stale = compare(root, inventory()).unwrap();
                stale.acknowledge();
                assert!(stale.ready());
                choose(root, &newer).unwrap();
                let explicit = Incident::status(root).unwrap().unwrap();
                assert_eq!(explicit.selected, Some(newer));
                assert!(explicit.restored_commits.is_none());
                Incident::redetect(root).unwrap();
                let fallback = Incident::status(root).unwrap().unwrap();
                assert_eq!(fallback.selected, initial.selected);
                assert!(fallback.restored_commits.is_some());
                assert!(stale.approve(root, inventory()).is_err());
            }
            let mut review = compare(root, inventory()).unwrap();
            assert!(review.details().0.restored_commits.unwrap() > 0);
            assert_eq!(review.recovered_creates(), usize::from(!earlier_claim));
            assert!(!review.ready());
            review.acknowledge();
            assert!(review.ready());
            if earlier_claim {
                fs::remove_file(binding).unwrap();
                assert!(review.approve(root, inventory()).is_err());
                let mut blocked = compare(root, inventory()).unwrap();
                blocked.acknowledge();
                assert!(!blocked.ready());
            } else {
                review.approve(root, inventory()).unwrap();
                let active = Profile::open(root).unwrap().0;
                active.check_dispatch().unwrap();
                assert!(active.pending(&owner).unwrap().is_empty());
            }
        }
    }
}

#[test]
fn rp05_late_retention_deferral_retries_without_stranding_the_marker() {
    private_volume!();
    use crate::segments::FAULT;
    use crate::{AccountId, Profile, backup::capture};
    use revolution_drive_application::ports::{Intent, Journal};
    let base = tempfile::tempdir().unwrap();
    let peer = tempfile::tempdir_in(base.path()).unwrap();
    let tmp = tempfile::tempdir_in(base.path()).unwrap();
    drop(Profile::initialize(peer.path()).unwrap());
    let root = tmp.path();
    let state = Profile::initialize(root).unwrap().0;
    let owner = &state.lease.owner;
    let account = AccountId::new("one");
    let mut intent = Intent::provider(
        &account,
        "stream-create",
        None,
        Some(&crate::DriveItemId::new("parent")),
        "one",
    );
    intent.revision = "3:1".into();
    intent.stage = Some("stage".into());
    intent.digest = Some("digest".into());
    let id = crate::DriveItemId::new("planned");
    let bound = state.bind(&state.enqueue(intent).unwrap(), &id).unwrap();
    state.dispatch(&bound).unwrap();
    let file = capture(
        &state.connection.lock().unwrap(),
        root,
        Kind::State,
        owner,
        "pre-recovery",
    )
    .unwrap();

    let p: Installation = storage::read(&root.join("installation.json")).unwrap();
    let mut report = initial_incident(root, &p, owner).unwrap();
    report.before_restore = Some(storage::read::<backup::Snapshot>(&file).unwrap().snapshot);
    report.phase = "approved".into();
    let folder = report.path(root).unwrap();
    storage::directory(&folder, true).unwrap();
    storage::json(&folder.join("approved.json"), &report, false).unwrap();
    state.confirm(&bound, &id, &[]).unwrap();
    capture(
        &state.connection.lock().unwrap(),
        root,
        Kind::State,
        owner,
        "hourly",
    )
    .unwrap();
    let source = file.with_extension("sqlite3");
    let original = storage::digest(&source).unwrap();
    let old = FAULT.replace("retention-room");
    state.check_dispatch().unwrap();
    for _ in 0..2 {
        assert!(state.maintain().unwrap_err().space_deferred());
        assert!(!root.join("maintenance.json").exists());
        assert!(file.is_file());
        assert_eq!(storage::digest(&source).unwrap(), original);
        state.check_dispatch().unwrap();
    }
    FAULT.set("small-recovered");
    state.maintain().unwrap();
    state.check_dispatch().unwrap();
    assert!(!file.exists());
    assert_eq!(
        storage::digest(&folder.join("pre-recovery.sqlite3")).unwrap(),
        original
    );
    FAULT.set(old);
}
