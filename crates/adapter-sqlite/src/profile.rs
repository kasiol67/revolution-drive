//! The installation record and incident locks are deliberately outside SQLite.
use super::{
    SqliteDriveIndex, SqliteSyncState, backup, recovery,
    schema::{self, Kind},
    storage,
};
use revolution_drive_application::mass_changes::{self, Counts, Incomplete, MassStatus};
use revolution_drive_application::ports::PortError;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub(crate) type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub(crate) fn id() -> Result<String> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|_| "storage.random")?;
    Ok(u128::from_le_bytes(random).to_string())
}
/// Relative provider waits start at an instant, but the durable format
/// stores whole seconds. Round only the deadline base up. Eligibility and
/// observed timestamps continue to use elapsed whole seconds.
pub(super) fn deadline_base(elapsed: std::time::Duration) -> u64 {
    elapsed
        .as_secs()
        .saturating_add(u64::from(elapsed.subsec_nanos() != 0))
}
pub(super) fn retry_start() -> Result<u64> {
    Ok(deadline_base(
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?,
    ))
}
pub(crate) fn now() -> Result<u64> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Installation {
    pub id: String,
    pub initialized: bool,
    pub fresh: bool,
    pub had_index: bool,
    pub generation: i64,
    pub committing: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub journal: Option<super::segments::Book>,
    pub state_inode: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<super::mass::Seal>,
    pub mass_paused: bool,
    pub observations: Vec<mass_changes::Observation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mass_summary: Option<MassSummary>,
    pub incident: Option<String>,
    pub manual_paused: bool,
    pub storage_paused: bool,
}

/// Compatible projection for existing clients. Complete evidence lives
/// outside the installation marker and never grants dispatch permission.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MassSummary {
    version: u8,
    at: u64,
    categories: [usize; 6],
    by_rule: [usize; 5],
    checksum: String,
}

impl Installation {
    pub(crate) fn mass_held(&self) -> bool {
        self.mass_paused || self.incident.is_some() || self.mass_summary.is_some()
    }

    fn mass_checksum(&self, at: u64, counts: Counts) -> Result<String> {
        use sha2::{Digest, Sha256};
        let rules = counts
            .rules()
            .map(|r| (r.rule as u8, r.count, r.threshold, r.seconds));
        let bytes = serde_json::to_vec(&(
            "mass-v1",
            &self.incident,
            at,
            counts.categories,
            rules,
            &self.observations,
        ))?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }

    pub(crate) fn mass_status(&self) -> MassStatus {
        if self.mass_paused
            && self.incident.as_ref().is_some_and(|s| !s.is_empty())
            && let Some(s) = &self.mass_summary
            && s.version == 1
        {
            let counts = Counts {
                categories: s.categories,
                by_rule: s.by_rule,
            };
            if counts.triggered()
                && self
                    .mass_checksum(s.at, counts)
                    .is_ok_and(|hash| hash == s.checksum)
            {
                return MassStatus::Alarm(counts);
            }
        }
        MassStatus::Unavailable
    }

    pub(crate) fn observe<'a>(
        &mut self,
        changes: impl Iterator<
            Item = (
                &'a revolution_drive_domain::AccountId,
                &'a mass_changes::MassFile,
                mass_changes::Change,
            ),
        >,
        at: u64,
    ) -> Result<()> {
        if self.mass_held() {
            return Err("profile.paused".into());
        }
        let result = match mass_changes::merge_batch(&self.observations, changes, at) {
            Ok(rows) => {
                self.observations = rows;
                mass_changes::evaluate(&self.observations, at)
            }
            Err(Incomplete::LegacyWindow) => return Err("profile.legacy_window".into()),
            Err(reason) => Err(reason),
        };
        if matches!(result,Ok(counts) if !counts.triggered()) {
            return Ok(());
        }
        self.mass_paused = true;
        self.incident = Some(id()?);
        if let Ok(counts) = result {
            // The compatibility view has a fixed budget. Snapshot publication
            // independently consumes the original unabridged batch.
            self.observations.truncate(1000);
            self.mass_summary = Some(MassSummary {
                version: 1,
                at,
                categories: counts.categories,
                by_rule: counts.by_rule,
                checksum: self.mass_checksum(at, counts)?,
            });
        }
        Ok(())
    }
}

pub(crate) struct Lease {
    pub root: PathBuf,
    pub owner: String,
    pub guard: storage::Guard,
    pub observation: Mutex<storage::Guard>,
    pub emergency: storage::Guard,
    files: [(u64, u64); 2],
    pins: [i64; 2],
    failed_pause: Mutex<Option<storage::Guard>>,
    storage_failed: std::sync::atomic::AtomicBool,
    pausing: std::sync::atomic::AtomicBool,
}
pub(crate) fn manual_marker(root: &Path, owner: &str) -> Result<bool> {
    let path = root.join("manual-pause.json");
    if !storage::inspect(&path)? {
        return Ok(false);
    }
    if storage::read::<String>(&path)? != owner {
        return Err("profile.manual_owner".into());
    }
    Ok(true)
}

impl Lease {
    pub(crate) fn check_schema(&self, c: &Connection, kind: Kind) -> Result<()> {
        let pinned = self.pins[match kind {
            Kind::State => 0,
            Kind::Stream => 1,
        }];
        schema::verify_pin(c, kind, &self.owner, pinned)
    }
    pub(crate) fn hold_failed_storage(&self) {
        // A failed incident write cannot authorize effects. Keep this
        // handle paused even if the shared emergency marker also fails.
        self.storage_failed
            .store(true, std::sync::atomic::Ordering::Release);
        let _ = storage::json(&self.root.join("maintenance.json"), &self.owner, false);
    }
    pub fn check(&self) -> Result<()> {
        self.validate(false)
    }
    fn validate(&self, allow_manual: bool) -> Result<()> {
        self.validate_for(allow_manual, false)
    }
    pub(crate) fn record(&self, allow_manual: bool) -> Result<Installation> {
        use std::os::unix::fs::MetadataExt;
        let dir = storage::directory(&self.root, false)?;
        let current = dir.metadata()?;
        let original = self.guard.metadata()?;
        if self
            .storage_failed
            .load(std::sync::atomic::Ordering::Acquire)
            || !allow_manual && self.pausing.load(std::sync::atomic::Ordering::Acquire)
        {
            return Err("profile.paused".into());
        }
        let record: Installation = storage::read(&self.root.join("installation.json"))?;
        if (current.dev(), current.ino()) != (original.dev(), original.ino())
            || !record.initialized
            || record.committing.is_some()
            || self.owner != record.id
            || record.mass_held()
            || (record.manual_paused && !allow_manual)
            || record.storage_paused
            || storage::inspect(&self.root.join("maintenance.json"))?
            || storage::inspect(&self.root.join("recovery.json"))?
        {
            return Err("profile.paused".into());
        }
        super::mass::check(&self.root, &record, true)?;
        Ok(record)
    }
    pub(crate) fn validate_files(&self, record: &Installation, effect: bool) -> Result<()> {
        for (kind, identity) in [Kind::State, Kind::Stream].into_iter().zip(self.files) {
            let path = self.root.join(kind.file());
            for suffix in &storage::SUFFIXES[1..] {
                storage::inspect(&self.root.join(format!("{}{suffix}", kind.file())))?;
            }
            if storage::identity(&path)? != identity
                || (kind == Kind::State && record.state_inode != Some(identity.1))
            {
                return Err("profile.lost".into());
            }
            let db = storage::connect(&path, false, true)?;
            let snapshot = db.unchecked_transaction()?;
            self.check_schema(&snapshot, kind)?;
            if kind == Kind::State {
                if schema::generation(&snapshot)? < record.generation {
                    return Err("profile.rollback".into());
                }
                schema::occupancy(&snapshot)?;
                if effect {
                    storage::recheck(&self.root, super::segments::outstanding(&snapshot)?)?;
                }
                if let Err(error) = super::segments::verify(&snapshot, &self.root, record) {
                    // An unlocked read may race an append. Before latching a
                    // fault, distinguish that race from stable group damage.
                    let barrier = storage::lock(&self.root.join("locks/authority"))?;
                    if barrier.try_lock().is_ok() {
                        super::segments::guard(&self.root, &self.owner)?;
                    }
                    return Err(error);
                }
            }
        }
        Ok(())
    }
    fn validate_for(&self, allow_manual: bool, effect: bool) -> Result<()> {
        let record = self.record(allow_manual)?;
        self.validate_files(&record, effect)?;
        if !allow_manual {
            // No SQLite probe while a shared manual lock is held.
            storage::directory(&self.root.join("locks"), false)?;
            let guard = storage::lock(&self.root.join("locks/manual"))?;
            guard.try_lock_shared()?;
            if self.pausing.load(std::sync::atomic::Ordering::Acquire)
                || manual_marker(&self.root, &self.owner)?
            {
                return Err("profile.paused".into());
            }
        }
        Ok(())
    }
}

fn existing(path: &Path, kind: Kind, owner: &str) -> Result<i64> {
    let c = storage::connect(path, false, true)?;
    let snapshot = c.unchecked_transaction()?;
    schema::validate(&snapshot, kind, owner)
}

fn create(path: &Path, kind: Kind, owner: &str) -> Result<Connection> {
    let mut db = storage::connect(path, true, false)?;
    schema::initialize(&mut db, kind, owner)?;
    Ok(db)
}

fn check_legacy_source(root: &Path, stream_evidence: bool) -> Result<()> {
    if stream_evidence || recovery::has_staging(root)? {
        return Err("migration.index_missing".into());
    }
    storage::standalone(&root.join(Kind::Stream.file()))
}

// The replacement has no account cursor. UpdateIndex publishes each complete
// account inventory in one transaction before it can serve as a projection.
fn repair_projection(root: &Path, owner: &str, dir: &File, interrupted: bool) -> Result<()> {
    let marker = root.join("projection-repair.json");
    let kind = Kind::Stream;
    let active = root.join(kind.file());
    let key = if interrupted {
        storage::read::<String>(&marker)?
    } else {
        id()?
    };
    key.parse::<u128>()?;
    let folder = root.join("recovery/damaged").join(&key);
    let held = storage::directory(&folder, true)?;
    let trial = folder.join("replacement.sqlite3");
    if !interrupted {
        let db = create(&trial, kind, owner)?;
        db.close().map_err(|(_, e)| e)?;
        storage::standalone(&trial)?;
        existing(&trial, kind, owner)?;
        File::open(&trial)?.sync_all()?;
        held.sync_all()?;
        storage::json(&marker, &key, false)?;
    }
    if storage::inspect(&trial)? {
        storage::standalone(&trial)?;
        if existing(&trial, kind, owner)? != kind.version() {
            return Err("index.candidate".into());
        }
        for suffix in storage::SUFFIXES {
            let name = format!("{}{suffix}", kind.file());
            let from = root.join(&name);
            let to = folder.join(&name);
            if storage::inspect(&from)? {
                if storage::inspect(&to)? {
                    return Err("index.changed".into());
                }
                fs::rename(from, to)?;
                held.sync_all()?;
                dir.sync_all()?;
            }
        }
        #[cfg(test)]
        crate::checks::boundary("rebuild");
        fs::rename(&trial, &active)?;
        dir.sync_all()?;
        held.sync_all()?;
    }
    if existing(&active, kind, owner)? != kind.version() {
        return Err("index.verify".into());
    }
    fs::remove_file(marker)?;
    dir.sync_all()?;
    Ok(())
}

pub(crate) fn start(
    root: &Path,
    first_setup: bool,
    stream_evidence: bool,
) -> Result<(SqliteSyncState, SqliteDriveIndex)> {
    let dir = storage::lease(root, true)?;
    let exclusive = match dir.try_lock() {
        Ok(()) => true,
        Err(std::fs::TryLockError::WouldBlock) => {
            dir.try_lock_shared()?;
            false
        }
        Err(e) => return Err(e.into()),
    };
    let _joining = if !exclusive {
        let path = root.join("locks/authority");
        if !storage::inspect(&path)? {
            return Err("profile.authority".into());
        }
        let view = storage::lock(&path)?;
        view.try_lock_shared()?;
        Some(view)
    } else {
        None
    };
    let marker = root.join("installation.json");
    let state_path = root.join(Kind::State.file());
    let index_path = root.join(Kind::Stream.file());
    let initialized = storage::inspect(&marker)?;
    if storage::inspect(&root.join("manual-pause.json"))? {
        let saved: Installation = storage::read(&marker)?;
        if !saved.initialized || saved.id.is_empty() || !manual_marker(root, &saved.id)? {
            return Err("profile.manual_owner".into());
        }
    }
    let incident = storage::inspect(&root.join("recovery.json"))?;
    if incident {
        if exclusive {
            recovery::resume(root)?
        }
        return Err("recovery.review".into());
    }
    let maintenance = root.join("maintenance.json");
    let interrupted = storage::inspect(&maintenance)?;
    if interrupted && (!initialized || !exclusive) {
        return Err("maintenance.interrupted".into());
    }
    let has_state = storage::inspect(&state_path)?;
    let mut has_index = storage::inspect(&index_path)?;
    let mut fresh =
        first_setup && !initialized && exclusive && fs::read_dir(root)?.next().is_none();
    if !initialized && !fresh && !has_index {
        check_legacy_source(root, stream_evidence)?;
    }
    let mut installation: Installation = if initialized {
        let record: Installation = storage::read(&marker)?;
        // An older process can still issue v1 transactions under a
        // shared lease. Only exclusive startup may cross the format fence.
        if !exclusive && !record.journal.as_ref().is_some_and(|b| b.format2) {
            return Err("journal.upgrade".into());
        }
        if record.id.is_empty()
            || (!record.initialized && !exclusive)
            || record.generation < 0
            || ((!record.initialized || !exclusive) && record.mass_held())
            || record.storage_paused
        {
            return Err("profile.paused".into());
        }
        record
    } else {
        if !exclusive
            || (!fresh
                && (!has_state
                    || existing(&state_path, Kind::State, "")? != 0
                    || (has_index && existing(&index_path, Kind::Stream, "")? != 0)
                    || root.join("backups").try_exists()?
                    || root.join("recovery").try_exists()?))
        {
            return Err("profile.unknown".into());
        }
        Installation {
            id: id()?,
            initialized: false,
            fresh,
            had_index: has_index,
            generation: 0,
            committing: None,
            journal: None,
            state_inode: None,
            activity: None,
            mass_paused: false,
            observations: Vec::new(),
            mass_summary: None,
            incident: None,
            manual_paused: false,
            storage_paused: false,
        }
    };
    let setup = !installation.initialized;
    if initialized && setup {
        if !installation.fresh && !installation.had_index {
            check_legacy_source(root, stream_evidence)?;
        }
        // A failed migration can resume only with the original required files
        // and their recognized version-zero or already upgraded layouts.
        if (!installation.fresh && !has_state) || (installation.had_index && !has_index) {
            return Err("migration.source_lost".into());
        }
        fresh = installation.fresh && !has_state;
    }
    super::mass::check(root, &installation, true)?;
    if exclusive {
        super::mass::settle_interrupted(root, &mut installation)?;
    }
    if !exclusive && installation.activity.is_none() {
        return Err("mass.upgrade".into());
    }
    let owner_id = installation.id.clone();
    let owner = &owner_id;
    if !setup && exclusive && (!has_state || state_path.metadata()?.len() == 0) {
        recovery::isolate(root, owner)?;
        return Err("recovery.review".into());
    }
    let state_version = if fresh {
        None
    } else {
        match existing(&state_path, Kind::State, owner) {
            Ok(v) => Some(v),
            Err(e) if !setup && exclusive && recovery::corrupt(&*e) => {
                recovery::isolate(root, owner)?;
                return Err("recovery.review".into());
            }
            Err(e) => return Err(e),
        }
    };
    let repair_marker = root.join("projection-repair.json");
    let interrupted_repair = storage::inspect(&repair_marker)?;
    let can_repair =
        !setup && exclusive && state_version.is_some_and(|v| v > 0) && !installation.mass_held();
    if interrupted_repair && !can_repair {
        return Err("index.interrupted".into());
    }
    let mut repair = interrupted_repair;
    let mut index_version = if has_index && !repair {
        match existing(&index_path, Kind::Stream, owner) {
            Ok(v) => Some(v),
            Err(error)
                if can_repair
                    && (recovery::corrupt(&*error)
                        || error.to_string() == "schema.index"
                        || index_path.metadata()?.len() == 0) =>
            {
                repair = true;
                None
            }
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    if !exclusive
        && (state_version != Some(Kind::State.version())
            || index_version != Some(Kind::Stream.version()))
    {
        return Err("maintenance.required".into());
    }
    if !setup && (state_version == Some(0) || index_version == Some(0)) {
        return Err("profile.replaced".into());
    }
    if !setup {
        let source = storage::connect(&state_path, false, true)?;
        if installation.state_inode != Some(storage::identity(&state_path)?.1)
            || schema::generation(&source)? < installation.generation
        {
            drop(source);
            if exclusive {
                recovery::isolate(root, owner)?
            }
            return Err("profile.rollback".into());
        }
        // The independent incident permits preparing an isolated candidate only.
        if installation.mass_held() {
            return Err("profile.paused".into());
        }
        let current = schema::generation(&source)?;
        if installation.journal.is_some() && state_version != Some(Kind::State.version()) {
            return Err("journal.downgrade".into());
        }
        if installation.journal.is_none()
            && let Some(reserved) = installation.committing
        {
            if !exclusive
                || (current != installation.generation && current != reserved)
                || installation.generation.checked_add(1) != Some(reserved)
            {
                return Err("profile.pending".into());
            }
            installation.generation = current;
            installation.committing = None;
            storage::json(&marker, &installation, true)?;
        }
    }
    if repair {
        repair_projection(root, owner, &dir, interrupted_repair)?;
        has_index = true;
        index_version = Some(Kind::Stream.version());
    }
    if !initialized {
        storage::reserve(root, 4 << 20)?;
        storage::json(&marker, &installation, false)?;
    }
    let mut state = if fresh {
        create(&state_path, Kind::State, owner)?
    } else {
        storage::connect(&state_path, false, false)?
    };
    if !has_index && initialized && exclusive && state_version.is_some_and(|v| v > 0) {
        // Name decisions are already authoritative. Keep any detached index
        // WAL, SHM and rollback journal together, away from the new generation.
        let evidence = root.join("recovery/damaged").join(id()?);
        for suffix in &storage::SUFFIXES[1..] {
            let name = format!("drive-index.sqlite3{suffix}");
            let source = root.join(&name);
            if storage::inspect(&source)? {
                let folder = storage::directory(&evidence, true)?;
                fs::rename(source, evidence.join(name))?;
                folder.sync_all()?;
                dir.sync_all()?;
            }
        }
    }
    let mut index = if !has_index {
        create(&index_path, Kind::Stream, owner)?
    } else {
        storage::connect(&index_path, false, false)?
    };
    let migrated = state_version.is_some_and(|v| v < Kind::State.version());
    if migrated {
        backup::migrate(&mut state, root, Kind::State, owner)?
    }
    if index_version == Some(0) {
        schema::transfer_names(root, &mut state, &index)?;
        backup::capture(&state, root, Kind::State, owner, "pre-migration")?;
    }
    if index_version.is_some_and(|v| v < Kind::Stream.version()) {
        backup::migrate(&mut index, root, Kind::Stream, owner)?;
    }
    let pins = [
        schema::pin(&state, Kind::State, owner)?,
        schema::pin(&index, Kind::Stream, owner)?,
    ];
    for (db, kind, pin) in [
        (&state, Kind::State, pins[0]),
        (&index, Kind::Stream, pins[1]),
    ] {
        schema::verify_pin(db, kind, owner, pin)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "FULL")?;
    }
    let locks = root.join("locks");
    storage::directory(&locks, true)?;
    drop(storage::lock(&locks.join("authority"))?);
    if installation.activity.is_none() {
        for name in ["observe", "executing"] {
            let lock = storage::lock(&locks.join(name))?;
            if name == "observe" {
                lock.set_len(1)?;
                lock.sync_all()?;
            }
        }
        storage::directory(&locks, false)?.sync_all()?;
    }
    if setup {
        installation.initialized = true;
        installation.state_inode = Some(storage::identity(&state_path)?.1);
        installation.generation = schema::generation(&state)?;
        storage::json(&marker, &installation, true)?;
    }
    if exclusive && installation.activity.is_none() {
        super::mass::initialize(root, &mut installation)?;
    }
    super::segments::watch(&state)?;
    if exclusive {
        super::segments::start(&state, root, &mut installation)?;
        // Repeat the origin check even after an interrupted migration.
        // Old same-period manifests must never suppress the first v4 image.
        super::segments::ensure_origin(&state, root, &installation)?;
        // Exclusive acquisition proves no process retains an active dispatch.
        let tx = state.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        schema::verify_pin(&tx, Kind::State, owner, pins[0])?;
        schema::occupancy(&tx)?;
        tx.execute("UPDATE upload_budget SET terminal=rounds>=4,reason='unconfirmed' WHERE operation_id IN (SELECT operation_id FROM operations WHERE phase='sending')",[])?;
        tx.execute(
            "UPDATE operations SET phase='uncertain' WHERE phase='sending'",
            [],
        )?;
        super::segments::commit(tx, root, &mut installation, false, None, None)?;
        super::segments::points::progress(&state, root, false)?;
        backup::due(&state, root, owner, now()?)?;
        if interrupted {
            if storage::read::<String>(&maintenance)? != *owner {
                return Err("maintenance.foreign".into());
            }
            fs::remove_file(&maintenance)?;
            dir.sync_all()?;
        }
        dir.try_lock_shared()?;
    }
    let lease = Arc::new(Lease {
        root: root.into(),
        owner: owner.clone(),
        guard: dir,
        observation: Mutex::new(storage::existing_lock(&locks.join("observe"))?),
        emergency: storage::existing_lock(&locks.join("observe"))?,
        failed_pause: Mutex::new(None),
        storage_failed: std::sync::atomic::AtomicBool::new(false),
        pausing: std::sync::atomic::AtomicBool::new(false),
        pins,
        files: [
            storage::identity(&state_path)?,
            storage::identity(&index_path)?,
        ],
    });
    if !exclusive && let Err(error) = super::segments::audit(root) {
        // The joining reader holds shared authority. Publish the stop
        // before any existing writer can regain exclusive dispatch.
        if !storage::inspect(&maintenance)? {
            storage::json(&maintenance, owner, false)?
        }
        return Err(error);
    }
    // A verified, pending approval needs exclusive startup. Damage to
    // its witness must still stop clients already holding shared leases.
    if !exclusive
        && !super::segments::hold_damage(
            root,
            owner,
            super::segments::recovered_creations(root, &installation),
        )?
        .is_empty()
    {
        return Err("mass.recovery_pending".into());
    }
    lease.validate(true)?;
    let reader = storage::connect(&index_path, false, true)?;
    let state = SqliteSyncState {
        #[cfg(any(test, feature = "legacy-fixtures"))]
        clock: None,
        connection: Arc::new(Mutex::new(state)),
        lock_dir: locks,
        lease,
    };
    let index = SqliteDriveIndex {
        reader: Mutex::new(reader),
        writer: Mutex::new(index),
        authority: state.clone(),
    };
    Ok((state, index))
}

pub struct Profile;
impl Profile {
    pub fn require_durable(root: &Path) -> std::result::Result<(), PortError> {
        storage::durable(root).map_err(PortError::new)
    }
    pub fn paused(root: &Path) -> std::result::Result<bool, PortError> {
        if !root
            .join("installation.json")
            .try_exists()
            .map_err(PortError::new)?
        {
            if root
                .join("mass-activity")
                .try_exists()
                .map_err(PortError::new)?
            {
                return Ok(true);
            }
            if root.try_exists().map_err(PortError::new)?
                && storage::inspect(&root.join("manual-pause.json")).map_err(PortError::new)?
            {
                return Err(PortError::isolation());
            }
            return Ok(false);
        }
        let record: Installation =
            storage::read(&root.join("installation.json")).map_err(PortError::new)?;
        Ok(
            storage::inspect(&root.join("recovery.json")).map_err(PortError::new)?
                || record.mass_held()
                || super::mass::check(root, &record, true).is_err()
                || record.storage_paused
                || storage::pressure(root).map_err(PortError::new)?.0
                || record.manual_paused
                || manual_marker(root, &record.id).map_err(PortError::new)?
                || record.committing.is_some()
                || storage::inspect(&root.join("maintenance.json")).map_err(PortError::new)?,
        )
    }
    /// Explicit first setup. Requires an empty private application directory.
    pub fn initialize(
        root: &Path,
    ) -> std::result::Result<(SqliteSyncState, SqliteDriveIndex), PortError> {
        start(root, true, false).map_err(PortError::new)
    }
    /// Never create missing authoritative state on this path.
    pub fn open(
        root: &Path,
    ) -> std::result::Result<(SqliteSyncState, SqliteDriveIndex), PortError> {
        Self::open_configured(root, false)
    }
    /// The caller loads and validates the current mode and offline assignments.
    pub fn open_configured(
        root: &Path,
        stream_evidence: bool,
    ) -> std::result::Result<(SqliteSyncState, SqliteDriveIndex), PortError> {
        start(root, false, stream_evidence).map_err(PortError::new)
    }
}

impl SqliteSyncState {
    pub fn manual_pause(&self, paused: bool) -> std::result::Result<(), PortError> {
        fn change(state: &SqliteSyncState, paused: bool) -> Result<()> {
            use std::os::unix::fs::MetadataExt;
            let root = &state.lease.root;
            let dir = storage::directory(root, false)?;
            let actual = dir.metadata()?;
            let expected = state.lease.guard.metadata()?;
            if (actual.dev(), actual.ino()) != (expected.dev(), expected.ino()) {
                return Err("profile.replaced".into());
            }
            storage::directory(&state.lock_dir, false)?;
            let mut failed = state
                .lease
                .failed_pause
                .lock()
                .map_err(|_| "profile.lock")?;
            let retrying = failed.is_some();
            let guard = if let Some(lock) = failed.take() {
                lock
            } else {
                let lock = storage::lock(&state.lock_dir.join("manual"))?;
                // This lock never waits for a database writer. Existing short
                // dispatch checks finish before the pause is published.
                lock.lock()?;
                lock
            };
            let marker = root.join("manual-pause.json");
            let owner = &state.lease.owner;
            let installation = root.join("installation.json");
            let result = (|| -> Result<()> {
                let profile: Installation = storage::read(&installation)?;
                if !profile.initialized || profile.id != *owner {
                    return Err("profile.manual_owner".into());
                }
                let exists = manual_marker(root, owner)?;
                if paused {
                    if !exists {
                        storage::json(&marker, owner, false)?;
                    }
                    dir.sync_all()?;
                    return Ok(());
                }
                let writer = storage::lock(&state.lock_dir.join("authority"))?;
                writer.try_lock()?;
                state.lease.validate(true)?;
                let mut current: Installation = storage::read(&installation)?;
                if current.manual_paused {
                    current.manual_paused = false;
                    storage::json(&installation, &current, true)?;
                }
                if exists {
                    fs::remove_file(&marker)?;
                    dir.sync_all()?;
                }
                Ok(())
            })();
            if result.is_err() && (paused || retrying) {
                // Keep all cooperating clients stopped if publication fails.
                *failed = Some(guard);
            }
            result
        }
        use std::sync::atomic::Ordering;
        if paused {
            self.lease.pausing.store(true, Ordering::Release);
        }
        change(self, paused).map_err(PortError::new)?;
        self.lease.pausing.store(false, Ordering::Release);
        Ok(())
    }
    /// An observer announces itself before waiting for work already at
    /// its linearization point. New admissions fail instead of queuing
    /// behind the observer with permissions from a previous decision.
    pub(crate) fn enter_effect(&self) -> std::result::Result<Box<dyn Send + Sync>, PortError> {
        let observing =
            storage::existing_lock(&self.lock_dir.join("observe")).map_err(PortError::new)?;
        observing.try_lock_shared().map_err(PortError::new)?;
        let executing =
            storage::existing_lock(&self.lock_dir.join("executing")).map_err(PortError::new)?;
        executing.try_lock_shared().map_err(PortError::new)?;
        drop(observing);
        self.check_dispatch()?;
        let manual = storage::lock(&self.lock_dir.join("manual")).map_err(PortError::new)?;
        manual.try_lock_shared().map_err(PortError::new)?;
        if self
            .lease
            .pausing
            .load(std::sync::atomic::Ordering::Acquire)
            || manual_marker(&self.lease.root, &self.lease.owner).map_err(PortError::new)?
        {
            return Err(PortError::isolation());
        }
        #[cfg(test)]
        if crate::segments::FAULT.get() == "interrupt-before-handoff" {
            crate::checks::kill_at(&self.lease.root, "mass-waiting");
        }
        // Recheck priority after slow validation. A waiting alarm wins.
        let priority =
            storage::existing_lock(&self.lock_dir.join("observe")).map_err(PortError::new)?;
        priority.try_lock_shared().map_err(PortError::new)?;
        use std::os::unix::fs::MetadataExt;
        let original = self.lease.emergency.metadata().map_err(PortError::new)?;
        let current = priority.metadata().map_err(PortError::new)?;
        if current.len() != 1 || (original.dev(), original.ino()) != (current.dev(), current.ino())
        {
            return Err(PortError::isolation());
        }
        // Exclude a concurrent witness rollover between validation and handoff.
        let writer =
            storage::existing_lock(&self.lock_dir.join("authority")).map_err(PortError::new)?;
        writer.try_lock_shared().map_err(PortError::new)?;
        self.lease.record(false).map_err(PortError::new)?;
        // The digest check above can take time. A new request may have
        // arrived while the observer lock was held, even if its owner died.
        if priority.metadata().map_err(PortError::new)?.len() != 1
            || std::fs::read_dir(self.lock_dir.join("detections"))
                .map_err(PortError::new)?
                .next()
                .is_some()
        {
            return Err(PortError::isolation());
        }
        Ok(Box::new((executing, manual, priority)))
    }
    pub fn check_dispatch(&self) -> std::result::Result<(), PortError> {
        let writer =
            storage::existing_lock(&self.lock_dir.join("authority")).map_err(PortError::new)?;
        writer.try_lock().map_err(PortError::new)?;
        self.dispatch_locked()
    }
    pub(crate) fn dispatch_locked(&self) -> std::result::Result<(), PortError> {
        let root = &self.lease.root;
        super::segments::guard(root, &self.lease.owner).map_err(|_| PortError::isolation())?;
        if let Err(error) = self.lease.validate_for(false, true) {
            // The final lease validation can also observe a damaged newest
            // group. Only the journal guard may latch that distinct cause.
            super::segments::guard(root, &self.lease.owner).map_err(|_| PortError::isolation())?;
            if error.is::<storage::Deferred>() {
                return Err(PortError::new(error));
            }
            return Err(PortError::isolation());
        }
        Ok(())
    }
    /// Only a space pause can be retried automatically. A successful
    /// allocation check never substitutes for the full dispatch guard.
    pub fn critical_space(&self) -> bool {
        storage::pressure(&self.lease.root).is_ok_and(|(blocked, _)| blocked)
    }
    pub fn maintain(&self) -> std::result::Result<(), PortError> {
        fn run(state: &SqliteSyncState) -> Result<()> {
            // The authority may currently be publishing a valid transaction.
            // Classify contention before interpreting its provisional state.
            let maintenance = storage::lock(&state.lock_dir.join("maintenance"))?;
            maintenance.try_lock()?;
            let owner = &state.lease.owner;
            let root = &state.lease.root;
            let writer = storage::lock(&state.lock_dir.join("authority"))?;
            writer.try_lock()?;
            let record = state.lease.record(true)?;
            // This client already owns authority. Publish the shared hold
            // before the first pinned schema, database or journal probe.
            let marker = root.join("maintenance.json");
            storage::json(&marker, owner, false)?;
            // Keep the inode pinned throughout the audit. Even another
            // marker for the same installation must survive this pass.
            use rustix::fs::{Mode, OFlags, openat};
            use std::os::unix::fs::MetadataExt;
            let pinned = File::from(openat(
                &*state.lease.guard,
                "maintenance.json",
                OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )?);
            let owns_marker = || -> Result<bool> {
                let original = pinned.metadata()?;
                let current = marker.symlink_metadata()?;
                Ok(original.is_file()
                    && (original.dev(), original.ino()) == (current.dev(), current.ino())
                    && storage::read::<String>(&marker)? == *owner)
            };
            let pending = || super::mass::maintenance_pending(root, &record);
            let maintenance_pass = || -> Result<()> {
                state.lease.validate_files(&record, true)?;
                let c = storage::connect(&root.join(Kind::State.file()), false, true)?;
                schema::validate(&c, Kind::State, owner)?;
                existing(&root.join(Kind::Stream.file()), Kind::Stream, owner)?;
                super::segments::audit(root)?;
                if pending()? {
                    return Ok(());
                }
                super::segments::points::progress(&c, root, false)?;
                if pending()? {
                    return Ok(());
                }
                backup::due(&c, root, owner, now()?)?;
                if pending()? {
                    return Ok(());
                }
                super::recovery::release_approved(root, owner)?;
                if pending()? {
                    return Ok(());
                }
                super::segments::retire(root, &c)?;
                super::protection::record(root, &c)
            };
            let result = maintenance_pass();
            // The final retention rehearsal or order file may be refused
            // after earlier work succeeded. Only a proven refusal before
            // allocation may release our own marker. Latch all other errors.
            if let Err(error) = &result
                && !error.is::<storage::Deferred>()
            {
                return result;
            }
            let current: Installation = storage::read(&root.join("installation.json"))?;
            if current.id != *owner || current.committing.is_some() {
                return Err("maintenance.changed".into());
            }
            super::mass::maintenance_pending(root, &current)?;
            state.lease.validate_files(&current, false)?;
            if result.is_err() {
                super::segments::audit(root)?;
            }
            if !owns_marker()? {
                return Err("maintenance.changed".into());
            }
            fs::remove_file(marker)?;
            state.lease.guard.sync_all()?;
            result
        }
        run(self).map_err(PortError::new)
    }
    #[cfg(any(test, feature = "legacy-fixtures"))]
    pub fn create_backup(&self) -> std::result::Result<(), PortError> {
        self.check_dispatch()?;
        let maintenance =
            storage::lock(&self.lock_dir.join("maintenance")).map_err(PortError::new)?;
        maintenance.try_lock().map_err(PortError::new)?;
        let db = self.connection.lock().map_err(|_| PortError::isolation())?;
        let writer =
            storage::existing_lock(&self.lock_dir.join("authority")).map_err(PortError::new)?;
        writer.try_lock().map_err(PortError::new)?;
        self.dispatch_locked()?;
        backup::capture(
            &db,
            &self.lease.root,
            Kind::State,
            &self.lease.owner,
            "manual",
        )
        .map(drop)
        .map_err(PortError::new)
    }
}
