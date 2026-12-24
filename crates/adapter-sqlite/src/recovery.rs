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
    use_cases::{Survey, survey},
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
    pub profile: String,
    pub phase: String,
    pub revision: u64,
    pub selected: Option<String>,
    pub generation: Option<i64>,
    pub rejected: Vec<String>,
    pub missing: bool,
    pub candidate_digest: Option<String>,
    pub activation_digest: Option<String>,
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
        || e.is::<rustix::io::Errno>()
        || e.downcast_ref::<rusqlite::Error>()
            .and_then(|e| e.sqlite_error_code())
            .is_some_and(|_| !corrupt(e))
}

impl Incident {
    fn save(&self, root: &Path) -> Result<()> {
        storage::json(&root.join("recovery.json"), self, true)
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

pub(crate) fn isolate(root: &Path, owner: &str) -> Result<()> {
    let installation: Installation = storage::read(&root.join("installation.json"))?;
    let mut report = Incident {
        previous_generation: installation.generation,
        previous_commit: installation.committing,
        previous_inode: installation.state_inode,
        incident: id()?,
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
    };
    // A previous attempt may have stopped while copying evidence or
    // trying to open a transiently inaccessible snapshot. Preserve its record.
    let marker = root.join("recovery.json");
    let retry = storage::inspect(&marker)?;
    if retry {
        let prior: Incident = storage::read(&marker)?;
        if prior.profile != owner
            || !(matches!(prior.phase.as_str(), "preserving" | "selecting") || prior.needs_setup())
        {
            return Err("recovery.phase".into());
        }
        let dir = prior.path(root)?;
        storage::directory(&dir, true)?;
        storage::json(
            &dir.join(format!("incomplete-{}.json", id()?)),
            &prior,
            false,
        )?;
    }
    storage::json(&marker, &report, retry)?;
    let damaged = root.join("recovery/damaged").join(&report.incident);
    let dir = storage::directory(&damaged, true)?;
    for suffix in storage::SUFFIXES {
        let name = format!("state.sqlite3{suffix}");
        let path = root.join(&name);
        if storage::inspect(&path)? {
            storage::reserve(root, path.metadata()?.len())?;
            let mut out = storage::fresh(&damaged.join(&name))?;
            std::io::copy(&mut File::open(&path)?, &mut out)?;
            out.flush()?;
            out.sync_all()?;
            if storage::digest(&path)? != storage::digest(&damaged.join(name))? {
                return Err("recovery.evidence".into());
            }
        }
    }
    storage::json(&damaged.join("unverified.json"), &report, false)?;
    dir.sync_all()?;
    report.phase = "selecting".into();
    report.save(root)?;
    let mut candidates = vec![];
    for path in backup::snapshots(
        root,
        &["hourly", "daily", "pre-migration", "pre-recovery", "manual"],
    )? {
        match backup::verified(&path, Kind::State, owner) {
            Ok((meta, _)) => candidates.push((meta.generation, meta.utc, path)),
            Err(error) if transient(&*error) => return Err(error),
            Err(_) => report.rejected.push(format!(
                "{}: invalid identity, digest or schema",
                path.file_stem().unwrap_or_default().to_string_lossy()
            )),
        }
    }
    candidates.sort();
    let Some((_, _, path)) = candidates.pop() else {
        report.phase = "setup-required".into();
        return report.save(root);
    };
    let (meta, db) = backup::verified(&path, Kind::State, owner)?;
    let folder = report.path(root)?.join("candidate");
    let dir = storage::directory(&folder, true)?;
    let path = folder.join(Kind::State.file());
    backup::copy(&db, &path)?;
    let mut candidate = storage::connect(&path, false, false)?;
    if schema::validate(&candidate, Kind::State, owner)? < Kind::State.version() {
        schema::upgrade(&mut candidate, Kind::State, owner, false)?;
    }
    report.generation = Some(schema::generation(&candidate)?);
    report.selected = Some(meta.snapshot);
    report.captured_at = Some(meta.utc);
    candidate.close().map_err(|(_, e)| e)?;
    schema::validate(&storage::connect(&path, false, true)?, Kind::State, owner)?;
    dir.sync_all()?;
    report.candidate_digest = Some(storage::digest(&path)?);
    report.phase = "comparison-required".into();
    report.save(root)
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
    pub detail: revolution_drive_application::use_cases::Discrepancy,
    pub choice: Choice,
    pub reason: Option<&'static str>,
    key: String,
}
impl Difference {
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
    rows: Vec<Difference>,

    choices: Choices,
    report: Incident,
    inputs: Inventory,
    differences: usize,
    viewed: bool,
}
impl Inventory {
    pub fn matches_settings(&self, settings: &Settings) -> bool {
        self.settings.as_ref() == Some(settings)
    }
}
impl Review {
    pub fn coverage(&self) -> (usize, usize) {
        (self.inputs.accounts.len(), self.inputs.files.len())
    }
    pub fn details(&mut self) -> (&Incident, usize) {
        self.viewed = true;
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
            .filter(|r| r.choice == Choice::Later || !r.allows(r.choice))
            .count()
    }
    pub fn decide(
        &mut self,
        root: &Path,
        indices: &[usize],
        choice: Choice,
    ) -> std::result::Result<usize, PortError> {
        let mut run = || -> Result<usize> {
            let dir = storage::directory(root, false)?;
            dir.try_lock()?;
            if !self.viewed
                || storage::read::<Incident>(&root.join("recovery.json"))? != self.report
            {
                return Err("review.stale".into());
            }
            let path = self.report.path(root)?.join("choices.json");
            if storage::read::<Choices>(&path)? != self.choices {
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
            storage::json(&path, &next, true)?;
            self.choices = next;
            for &i in &accepted {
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
    fn activate(self, root: &Path, current: Inventory) -> Result<()> {
        let dir = storage::directory(root, false)?;
        dir.try_lock()?;
        let mut incident: Incident = storage::read(&root.join("recovery.json"))?;
        if incident.selected.is_none()
            || !self.ready()
            || incident != self.report
            || current != self.inputs
            || has_staging(root)?
        {
            return Err("recovery.stale".into());
        }
        let mut profile: Installation = storage::read(&root.join("installation.json"))?;
        if profile.id != incident.profile
            || !profile.initialized
            || profile.committing.is_some()
            || incident.previous_commit.is_some()
            || profile.generation != incident.previous_generation
            || profile.state_inode != incident.previous_inode
        {
            return Err("recovery.identity".into());
        }
        let folder = incident.path(root)?;
        if storage::read::<Choices>(&folder.join("choices.json"))? != self.choices {
            return Err("review.changed".into());
        }
        let candidate = folder.join("candidate/state.sqlite3");
        storage::standalone(&candidate)?;
        if Some(storage::digest(&candidate)?) != incident.candidate_digest {
            return Err("recovery.changed".into());
        }
        let original = storage::connect(&candidate, false, true)?;
        schema::validate(&original, Kind::State, &profile.id)?;
        let candidate = folder.join(format!("activation-{}.sqlite3", id()?));
        backup::copy(&original, &candidate)?;
        drop(original);
        let c = storage::connect(&candidate, false, false)?;
        schema::validate(&c, Kind::State, &profile.id)?;
        // A restored cursor must never skip the comparison gap.
        let tx = c.unchecked_transaction()?;
        schema::occupancy(&tx)?;
        tx.execute("DELETE FROM cursors", [])?;
        // Matched IDs, paths, selections, inodes and bytes are unchanged.
        // Adopt the verified timestamp in the private activation copy only.
        for ((account, _), observed) in &current.files {
            super::store_item(
                &tx,
                &revolution_drive_domain::AccountId::new(account.clone()),
                observed,
            )?;
        }
        for row in &self.rows {
            let remote = row.detail.remote.as_ref().ok_or("review.identity")?;
            let action = match row.choice {
                Choice::Local => "local",
                Choice::Drive => "drive",
                Choice::Both => "both",
                Choice::Later => return Err("review.later".into()),
            };
            tx.execute("INSERT INTO conflicts(account_id,item_id,path,reason,revision,decision) VALUES(?1,?2,?3,'review',?4,?5)",
                rusqlite::params![row.account,remote.id.as_str(),row.detail.path.to_str(),row.detail.evidence,action])?;
        }
        schema::record_occupancy(&tx)?;
        tx.execute(
            "UPDATE identity SET generation=max(generation,?1)+1",
            [profile.generation],
        )?;
        profile.generation = schema::generation(&tx)?;
        tx.commit()?;
        c.close().map_err(|(_, e)| e)?;
        storage::standalone(&candidate)?;
        incident.activation_digest = Some(storage::digest(&candidate)?);
        incident.phase = "activating".into();
        incident.save(root)?;
        let old = folder.join("previous");
        let previous = storage::directory(&old, true)?;
        let damaged = root.join("recovery/damaged").join(&incident.incident);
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
        storage::json(&root.join("installation.json"), &profile, true)?;
        incident.phase = "approved".into();
        incident.save(root)?;
        #[cfg(test)]
        crate::checks::boundary("verified");
        fs::rename(root.join("recovery.json"), folder.join("approved.json"))?;
        File::open(folder)?.sync_all()?;
        dir.sync_all()?;
        Ok(())
    }
}
pub fn compare(root: &Path, inputs: Inventory) -> std::result::Result<Review, PortError> {
    analysis(root, inputs).map_err(PortError::new)
}
fn analysis(root: &Path, inputs: Inventory) -> Result<Review> {
    let dir = storage::directory(root, false)?;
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
            choice: Choice::Later,
            reason: Some(reason),
            detail: revolution_drive_application::use_cases::Discrepancy {
                path,
                local: None,
                remote: None,
                evidence: String::new(),
                eligible: false,
                copy: None,
            },
        });
    };
    if has_staging(root)? {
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
    if report.previous_commit.is_some()
        || profile.committing.is_some()
        || report.generation.is_none_or(|g| g < profile.generation)
    {
        // A missing generation can also contain a pending operation, a
        // Stream name decision or conflict absent from every live listing.
        block(
            String::new(),
            Kind::State.file().into(),
            "review-generation",
        );
    }
    let choice_path = report.path(root)?.join("choices.json");
    let previous: Choices = if storage::inspect(&choice_path)? {
        storage::read(&choice_path)?
    } else {
        Choices::default()
    };
    let mut choices = Choices::default();
    let mut changes = Vec::new();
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
            let mut change = Difference {
                account: account.id.to_string(),
                reason: (!detail.eligible).then_some("review-identity"),
                detail: detail.clone(),
                key,
                choice: Choice::Later,
            };
            if let Some(choice) = previous.get(&change.key)
                && change.allows(*choice)
            {
                change.choice = *choice;
                choices.insert(change.key.clone(), *choice);
            }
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
    for row in db.prepare("SELECT account_id,path,intent,phase,operation_id FROM operations WHERE phase NOT IN ('confirmed','preserved') UNION ALL SELECT account_id,path,reason,'conflict',revision FROM conflicts WHERE decision IS NULL")?.query_map([],|r|{
        let owner:String=r.get(0)?;
        let path:String=r.get(1)?;
        let proof=(r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?);
        Ok((owner,path,proof))
    })?{
        use sha2::{Digest,Sha256};
        let (account,path,proof)=row?;
        let key=format!("{:x}",Sha256::digest(format!("{:?}",(&report.incident,&account,&path,&proof))));
        changes.push(Difference{account,key,choice:Choice::Later,reason:Some("review-operation"),detail:revolution_drive_application::use_cases::Discrepancy{
            path:path.into(),local:None,remote:None,evidence:format!("{proof:?}"),eligible:false,copy:None,
        }});
    }
    storage::json(&choice_path, &choices, true)?;
    let mut files = inputs.files.clone();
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
    changes.extend(held);
    changes.sort_by(|a, b| (&a.account, &a.detail.path).cmp(&(&b.account, &b.detail.path)));
    Ok(Review {
        report,
        inputs,
        differences: changes.len(),
        rows: changes,
        choices,
        viewed: false,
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
        "preserving" | "selecting" => return isolate(root, &profile.id),
        "activating" | "verifying" | "approved" => {}
        _ => return Ok(()),
    }
    let folder = report.path(root)?;
    let previous = folder.join("previous");
    let old = storage::directory(&previous, true)?;
    let original = root.join("recovery/damaged").join(&report.incident);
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
    storage::json(&root.join("installation.json"), &original_profile, true)?;
    report.activation_digest = None;
    report.save(root)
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
fn prior(root: &Path) -> Result<(String, PriorMappings)> {
    let dir = storage::directory(root, false)?;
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
    Ok((digest, items))
}

/// Collect fresh evidence using only read operations on the configured adapters.
pub async fn inventory<A: Authenticator, C: CredentialStore>(
    root: &Path,
    accounts: &impl AccountRepository,
    settings: &impl SettingsRepository,
    tokens: &TokenProvider<A, C>,
    drive: &impl DriveService,
    fs: &impl LocalFileSystem,
) -> std::result::Result<Inventory, PortError> {
    let (digest, previous) = prior(root).map_err(PortError::new)?;
    let revision = accounts.revision()?;
    let options = settings.load()?;
    if !settings.valid_root(&options.sync_root)
        || root.starts_with(&options.sync_root)
        || options.sync_root.starts_with(root)
    {
        return Err(PortError::isolation());
    }
    let mut inputs = Inventory {
        accounts: Default::default(),
        files: Default::default(),
        pending: Default::default(),
        settings: Some(options.clone()),
        surveys: Vec::new(),
        candidate: Some(digest),
        complete: false,
    };
    for account in accounts.list()? {
        let owner = account.id.as_str().to_owned();
        if owner.is_empty() || !inputs.accounts.insert(owner.clone()) {
            return Err(PortError::isolation());
        }
        let token = tokens
            .access_token(&account)
            .await
            .map_err(|_| PortError::isolation())?;
        let saved = previous
            .iter()
            .filter(|(id, _)| id == &owner)
            .map(|(_, i)| i.clone())
            .collect();
        let data = survey(drive, fs, &token, &account, &options, saved)
            .await
            .map_err(|_| PortError::isolation())?;
        for file in &data.verified {
            if inputs
                .files
                .insert((owner.clone(), file.id.to_string()), file.clone())
                .is_some()
            {
                return Err(PortError::isolation());
            }
        }
        inputs.surveys.push((account, data));
    }
    inputs.surveys.sort_by(|a, b| a.0.id.cmp(&b.0.id));
    inputs.complete = revision() && settings.load()? == options;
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
            let dir = storage::directory(root, false)?;
            dir.try_lock()?;
            let report: Incident = storage::read(&root.join("recovery.json"))?;
            let owner: Installation = storage::read(&root.join("installation.json"))?;
            if !owner.initialized
                || report.profile != owner.id
                || !report.needs_setup()
                || storage::inspect(&root.join("successor.json"))?
            {
                return Err("recovery.phase".into());
            }
            report.check_original(root)?;
            isolate(root, &owner.id)
        }
        run(root).map_err(PortError::new)
    }
    fn check_original(&self, root: &Path) -> Result<()> {
        self.path(root)?;
        let damaged = root.join("recovery/damaged").join(&self.incident);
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
            || self.phase != "setup-required"
            || !prior.initialized
            || prior.id != self.profile
            || storage::inspect(&root.join("successor.json"))?
            || storage::read::<Incident>(&root.join("recovery.json"))? != *self
        {
            return Err("recovery.phase".into());
        }
        self.check_original(root)?;
        for path in backup::snapshots(
            root,
            &["hourly", "daily", "pre-migration", "pre-recovery", "manual"],
        )? {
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
        let dir = storage::directory(root, false)?;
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
        next.storage_paused = previous.storage_paused;
        next.manual_paused =
            previous.manual_paused || storage::inspect(&root.join("manual-pause.json"))?;
        storage::json(&marker, &next, true)?;
        let link = Successor {
            previous: previous.id.clone(),
            child,
            owner: next.id,
        };
        report.check_loss(root)?;
        let destinations = prepare(&path)?;
        if destinations.is_empty() {
            return Err("recovery.no_destinations".into());
        }
        // A returned disk or an independent incident invalidates authorization
        // even if it appeared while the destination was being prepared.
        let current = report.check_loss(root)?;
        if current.mass_paused != previous.mass_paused
            || current.incident != previous.incident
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
        storage::json(&root.join("successor.json"), &link, false)
    };
    run().map_err(PortError::new)
}
