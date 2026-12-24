//! The installation record and incident locks are deliberately outside SQLite.
use super::{
    SqliteDriveIndex, SqliteSyncState, backup, recovery,
    schema::{self, Kind},
    storage,
};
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
    pub mass_paused: bool,
    pub observations: Vec<(String, u8, u64)>,
    pub incident: Option<String>,
    pub manual_paused: bool,
    pub storage_paused: bool,
}

pub(crate) struct Lease {
    pub root: PathBuf,
    pub owner: String,
    pub guard: storage::Guard,
    files: [(u64, u64); 2],
    pins: [i64; 2],
    failed_pause: Mutex<Option<storage::Guard>>,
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
    pub fn check(&self) -> Result<()> {
        self.validate(false)
    }
    fn validate(&self, allow_manual: bool) -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let dir = storage::directory(&self.root, false)?;
        let current = dir.metadata()?;
        let original = self.guard.metadata()?;
        if !allow_manual && self.pausing.load(std::sync::atomic::Ordering::Acquire) {
            return Err("profile.paused".into());
        }
        let record: Installation = storage::read(&self.root.join("installation.json"))?;
        if (current.dev(), current.ino()) != (original.dev(), original.ino())
            || !record.initialized
            || record.committing.is_some()
            || self.owner != record.id
            || record.incident.is_some()
            || record.mass_paused
            || (record.manual_paused && !allow_manual)
            || record.storage_paused
            || storage::inspect(&self.root.join("maintenance.json"))?
            || storage::inspect(&self.root.join("recovery.json"))?
        {
            return Err("profile.paused".into());
        }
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
                super::segments::verify(&snapshot, &self.root, &record)?;
            }
        }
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
    schema::upgrade(&mut db, kind, owner, true)?;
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
        if record.id.is_empty()
            || (!record.initialized && !exclusive)
            || record.generation < 0
            || ((!record.initialized || !exclusive)
                && (record.incident.is_some() || record.mass_paused))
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
            mass_paused: false,
            observations: Vec::new(),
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
    let can_repair = !setup
        && exclusive
        && state_version.is_some_and(|v| v > 0)
        && !installation.mass_paused
        && installation.incident.is_none();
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
        if installation.mass_paused || installation.incident.is_some() {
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
        schema::transfer_names(&mut state, &index)?;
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
    if setup {
        installation.initialized = true;
        installation.state_inode = Some(storage::identity(&state_path)?.1);
        installation.generation = schema::generation(&state)?;
        storage::json(&marker, &installation, true)?;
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
        super::segments::commit(tx, root, &mut installation, false, None)?;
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
        failed_pause: Mutex::new(None),
        pausing: std::sync::atomic::AtomicBool::new(false),
        pins,
        files: [
            storage::identity(&state_path)?,
            storage::identity(&index_path)?,
        ],
    });
    lease.validate(true)?;
    if !exclusive {
        super::segments::audit(root)?;
    }
    let reader = storage::connect(&index_path, false, true)?;
    let state = SqliteSyncState {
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
                || record.mass_paused
                || record.storage_paused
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
    pub fn check_dispatch(&self) -> std::result::Result<(), PortError> {
        self.lease
            .check()
            .and_then(|_| super::segments::audit(&self.lease.root))
            .and_then(|_| self.lease.check())
            .map_err(|_| PortError::isolation())
    }
    pub fn maintain(&self) -> std::result::Result<(), PortError> {
        fn run(state: &SqliteSyncState) -> Result<()> {
            state.lease.validate(true)?;
            let maintenance = storage::lock(&state.lock_dir.join("maintenance"))?;
            maintenance.try_lock()?;
            let owner = &state.lease.owner;
            let root = &state.lease.root;
            let writer = storage::lock(&state.lock_dir.join("authority"))?;
            writer.try_lock()?;
            state.lease.validate(true)?;
            let marker = root.join("maintenance.json");
            storage::json(&marker, owner, false)?;
            let c = storage::connect(&root.join(Kind::State.file()), false, true)?;
            schema::validate(&c, Kind::State, owner)?;
            existing(&root.join(Kind::Stream.file()), Kind::Stream, owner)?;
            super::segments::audit(root)?;
            backup::due(&c, root, owner, now()?)?;
            super::segments::retire(root, &c)?;
            fs::remove_file(marker)?;
            state.lease.guard.sync_all()?;
            state.lease.validate(true)
        }
        run(self).map_err(PortError::new)
    }
    pub fn create_backup(&self) -> std::result::Result<(), PortError> {
        self.check_dispatch()?;
        let maintenance =
            storage::lock(&self.lock_dir.join("maintenance")).map_err(PortError::new)?;
        maintenance.try_lock().map_err(PortError::new)?;
        let db = self.connection.lock().map_err(|_| PortError::isolation())?;
        let writer = storage::lock(&self.lock_dir.join("authority")).map_err(PortError::new)?;
        writer.try_lock().map_err(PortError::new)?;
        self.check_dispatch()?;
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
