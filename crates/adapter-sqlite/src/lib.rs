//! Sync state, and the index of streamed Drives, in SQLite databases.

#[cfg(test)]
#[macro_use]
mod test_volume;

mod backup;
#[cfg(test)]
mod checks;
mod drive_index;
mod generation;
pub use generation::RecoveryLimits;
mod journal;
mod mass;
pub mod problems;
pub use journal::UploadStatus;
mod profile;
pub mod protection;
pub mod recovery;
mod schema;
pub mod segments;
mod storage;
pub use profile::Profile;
use std::sync::Arc;

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use revolution_drive_application::ports::{PortError, SyncStateStore, SyncedItem, SyncedKind};
use revolution_drive_domain::{AccountId, DriveItemId};
use rusqlite::{Connection, OptionalExtension, Row, params};

pub use drive_index::SqliteDriveIndex;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS synced_items (
    account_id      TEXT NOT NULL,
    item_id         TEXT NOT NULL,
    selection_id    TEXT NOT NULL,
    path            TEXT NOT NULL,
    kind            TEXT NOT NULL,
    remote_modified INTEGER NOT NULL,
    remote_md5      TEXT,
    local_size      INTEGER NOT NULL,
    local_modified  INTEGER NOT NULL,
    local_inode     INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (account_id, item_id)
);
CREATE TABLE IF NOT EXISTS cursors (
    account_id TEXT PRIMARY KEY,
    cursor     TEXT NOT NULL
);
";

#[derive(Clone)]
pub struct SqliteSyncState {
    connection: Arc<Mutex<Connection>>,
    #[cfg(any(test, feature = "legacy-fixtures"))]
    clock: Option<(String, Arc<std::sync::atomic::AtomicU64>, u32)>,
    lease: Arc<profile::Lease>,
    lock_dir: PathBuf,
}

impl SqliteSyncState {
    #[cfg(test)]
    fn open(path: &std::path::Path) -> Result<Self, PortError> {
        Profile::initialize(path.parent().unwrap()).map(|pair| pair.0)
    }
    fn change<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<T>,
    ) -> Result<T, PortError> {
        self.publish(false, false, f)
    }
    fn publish<T>(
        &self,
        technical: bool,
        claim: bool,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<T>,
    ) -> Result<T, PortError> {
        self.publish_checked(technical, claim, None, None, |tx, _| f(tx))
    }
    fn publish_checked<T>(
        &self,
        technical: bool,
        claim: bool,
        receipt: Option<mass::Event<'_>>,
        manual: Option<(&revolution_drive_application::ports::Operation, i64)>,
        f: impl FnOnce(
            &rusqlite::Transaction<'_>,
            &mut Option<revolution_drive_application::mass_changes::ConfirmedAddition>,
        ) -> rusqlite::Result<T>,
    ) -> Result<T, PortError> {
        let result = self.publish_active(technical, claim, receipt, manual, f);
        if result.is_err()
            && let Some(event @ (mass::Event::Phase(..) | mass::Event::Result(..))) = receipt
        {
            // The incident recorder never confirms SQL, issues a new claim
            // or turns the blocked caller's result into permission to continue.
            if self.capture_late(event).is_err() {
                self.lease.hold_failed_storage();
            }
        }
        result
    }
    fn publish_active<T>(
        &self,
        technical: bool,
        claim: bool,
        receipt: Option<mass::Event<'_>>,
        manual: Option<(&revolution_drive_application::ports::Operation, i64)>,
        f: impl FnOnce(
            &rusqlite::Transaction<'_>,
            &mut Option<revolution_drive_application::mass_changes::ConfirmedAddition>,
        ) -> rusqlite::Result<T>,
    ) -> Result<T, PortError> {
        self.lease.check().map_err(|_| PortError::isolation())?;
        let mut connection = self.connection.lock().map_err(|_| PortError::isolation())?;
        let writer = storage::lock(&self.lock_dir.join("authority")).map_err(PortError::new)?;
        writer.try_lock().map_err(PortError::new)?;
        self.lease.check().map_err(|_| PortError::isolation())?;
        let marker = self.lease.root.join("installation.json");
        let mut profile: profile::Installation = storage::read(&marker).map_err(PortError::new)?;
        if schema::generation(&connection).map_err(PortError::new)? < profile.generation {
            return Err(PortError::isolation());
        }
        // A failed copy must never turn a committed dispatch claim into
        // a phantom send. Check due work before claiming and defer a
        // threshold crossed by the claim itself to the next safe boundary.
        if let Some((op, now)) = manual {
            journal::manual_ready(&connection, op, now).map_err(PortError::new)?;
            segments::points::prepare_manual(&connection, &self.lease.root, &mut profile)
                .map_err(PortError::new)?;
        }
        if claim {
            segments::points::checkpoint(
                &connection,
                &self.lease.root,
                &mut profile,
                profile::now().map_err(PortError::new)?,
                false,
            )
            .map_err(PortError::new)?;
        }
        let tx = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(PortError::new)?;
        self.lease
            .check_schema(&tx, schema::Kind::State)
            .map_err(PortError::new)?;
        schema::occupancy(&tx).map_err(PortError::new)?;
        let mut addition = None;
        let result = f(&tx, &mut addition).map_err(PortError::new)?;
        self.lease.check().map_err(|_| PortError::isolation())?;
        let confirmed = receipt
            .map(|event| mass::prepare_receipt(&self.lease.root, &profile, &tx, event))
            .transpose()
            .map_err(PortError::new)?
            .flatten();
        let publish_evidence =
            confirmed.is_some() || (addition.is_some() && !profile.observations.is_empty());
        if publish_evidence {
            mass::reserve(&self.lease.root, &profile).map_err(PortError::new)?;
        }
        segments::commit(
            tx,
            &self.lease.root,
            &mut profile,
            technical,
            None,
            addition,
        )
        .map_err(PortError::new)?;
        if publish_evidence {
            let publication = match confirmed {
                Some(work) => mass::receipt(&self.lease.root, &mut profile, work),
                None => mass::reseal(&self.lease.root, &profile),
            };
            if publication.is_err() {
                // SQL and the journal are committed. The spent witness blocks
                // all subsequent writes, even if the fallback marker fails.
                self.lease.hold_failed_storage();
                return Ok(result);
            }
        }
        // A post-commit protection fault must stop new effects without
        // changing an already durable confirmation into a failed transfer.
        if !claim
            && profile::now()
                .and_then(|now| {
                    segments::points::checkpoint(
                        &connection,
                        &self.lease.root,
                        &mut profile,
                        now,
                        false,
                    )
                })
                .is_err_and(|e| !e.is::<storage::Deferred>())
        {
            let marker = self.lease.root.join("maintenance.json");
            if !storage::inspect(&marker).map_err(|_| PortError::durability())? {
                storage::json(&marker, &self.lease.owner, false)
                    .map_err(|_| PortError::durability())?;
            }
        }
        Ok(result)
    }

    fn with<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, PortError> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| PortError::new("state lock poisoned"))?;
        f(&connection).map_err(PortError::new)
    }
}

/// Nanoseconds since the Unix epoch: exact enough to compare file mtimes.
fn to_nanos(time: SystemTime) -> i64 {
    let nanos = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    i64::try_from(nanos).unwrap_or(i64::MAX)
}

fn from_nanos(nanos: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_nanos(u64::try_from(nanos).unwrap_or(0))
}

fn kind_name(kind: SyncedKind) -> &'static str {
    match kind {
        SyncedKind::Folder => "folder",
        SyncedKind::File => "file",
        SyncedKind::GoogleDoc => "google_doc",
    }
}

fn row_to_item(row: &Row<'_>) -> rusqlite::Result<SyncedItem> {
    let kind: String = row.get("kind")?;
    let kind = match kind.as_str() {
        "folder" => SyncedKind::Folder,
        "google_doc" => SyncedKind::GoogleDoc,
        "file" => SyncedKind::File,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    let unsigned = |name: &str| -> rusqlite::Result<u64> {
        u64::try_from(row.get::<_, i64>(name)?).map_err(|_| rusqlite::Error::InvalidQuery)
    };
    Ok(SyncedItem {
        id: DriveItemId::new(row.get::<_, String>("item_id")?),
        selection: DriveItemId::new(row.get::<_, String>("selection_id")?),
        path: PathBuf::from(row.get::<_, String>("path")?),
        kind,
        remote_modified: from_nanos(row.get("remote_modified")?),
        remote_md5: row.get("remote_md5")?,
        local_size: unsigned("local_size")?,
        local_modified: from_nanos(row.get("local_modified")?),
        local_inode: unsigned("local_inode")?,
    })
}

/// Account ids become file names; keep only safe characters.
fn lock_file_name(account: &AccountId) -> String {
    let safe: String = account
        .as_str()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{safe}.lock")
}

/// Exclusive per-account dispatch lease. Keep it through the whole pass.
pub struct AccountLock {
    _guard: storage::Guard,
}

impl SyncStateStore for SqliteSyncState {
    fn journal(&self) -> Option<&dyn revolution_drive_application::ports::Journal> {
        Some(self)
    }
    /// Drop explicitly releases the lease. A crash still closes the file.
    type Lock = AccountLock;

    fn try_lock(&self, account: &AccountId) -> Result<Option<Self::Lock>, PortError> {
        self.check_dispatch()?;
        let path = self.lock_dir.join(lock_file_name(account));
        let file = storage::lock(&path).map_err(PortError::new)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(AccountLock { _guard: file })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(PortError::new(e)),
        }
    }

    fn filtered(&self, account: &AccountId) -> Result<Vec<DriveItemId>, PortError> {
        self.with(|c|c.prepare("SELECT DISTINCT item_id FROM conflicts WHERE account_id=? AND reason='filter' AND decision='filtered'")?.query_map([account.as_str()],|r|Ok(DriveItemId::new(r.get::<_,String>(0)?)))?.collect())
    }

    fn filter_boundary(
        &self,
        account: &AccountId,
        item: &SyncedItem,
        filtered: bool,
    ) -> Result<(), PortError> {
        self.change(|c|{
            let previous=c.query_row("SELECT * FROM synced_items WHERE account_id=? AND item_id=?",rusqlite::params![account.as_str(),item.id.as_str()],row_to_item)?;
            if previous!=*item{return Err(rusqlite::Error::InvalidQuery)}
            if filtered{
                c.execute("INSERT INTO conflicts(account_id,item_id,path,reason,revision,decision)
                    SELECT ?1,?2,?3,'filter',?4,'filtered' WHERE NOT EXISTS(
                        SELECT 1 FROM conflicts WHERE account_id=?1 AND item_id=?2 AND reason='filter' AND decision='filtered')",
                    rusqlite::params![account.as_str(),item.id.as_str(),item.path.to_str(),item.revision()])?;
            }else{
                c.execute("UPDATE conflicts SET decision='rechecked' WHERE account_id=? AND item_id=? AND reason='filter' AND decision='filtered'",rusqlite::params![account.as_str(),item.id.as_str()])?;
            }
            Ok(())
        })
    }

    fn cursor(&self, account: &AccountId) -> Result<Option<String>, PortError> {
        self.with(|c| {
            c.query_row(
                "SELECT cursor FROM cursors WHERE account_id = ?1",
                [account.as_str()],
                |row| row.get(0),
            )
            .optional()
        })
    }

    fn set_cursor(&self, account: &AccountId, cursor: &str) -> Result<(), PortError> {
        if account.as_str().trim().is_empty() || cursor.trim().is_empty() {
            return Err(PortError::isolation());
        }
        self.publish(true,false,|c| {
            if c.prepare("SELECT 1 FROM operations WHERE account_id=?1 AND phase NOT IN ('confirmed','preserved')
                UNION ALL SELECT 1 FROM conflicts WHERE account_id=?1 AND decision IS NULL")?
                .exists([account.as_str()])?
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
            c.prepare_cached("INSERT INTO cursors (account_id, cursor) VALUES (?1, ?2) ON CONFLICT(account_id) DO UPDATE SET cursor=excluded.cursor WHERE cursor!=excluded.cursor")?
                .execute([account.as_str(), cursor])
                .map(drop)
        })
    }

    fn items(&self, account: &AccountId) -> Result<Vec<SyncedItem>, PortError> {
        self.with(|c| {
            let mut statement =
                c.prepare_cached("SELECT * FROM synced_items WHERE account_id = ?1")?;
            statement
                .query_map([account.as_str()], row_to_item)?
                .collect()
        })
    }

    fn upsert(&self, account: &AccountId, item: &SyncedItem) -> Result<(), PortError> {
        self.change(|c| {
            journal::guard_mapping(c, account, &item.id, Some(item))?;
            journal::guard_prompt(c, account, &item.id)?;
            store_item(c, account, item)
        })
    }

    fn remove(&self, account: &AccountId, item: &DriveItemId) -> Result<(), PortError> {
        self.change(|c| {
            journal::guard_mapping(c, account, item, None)?;
            journal::guard_prompt(c, account, item)?;
            c.prepare_cached("DELETE FROM synced_items WHERE account_id = ?1 AND item_id = ?2")?
                .execute([account.as_str(), item.as_str()])
                .map(drop)
        })
    }
}

impl SqliteSyncState {
    /// Number of items synced for an account.
    pub fn count(&self, account: &AccountId) -> Result<u64, PortError> {
        self.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM synced_items WHERE account_id = ?1",
                [account.as_str()],
                |row| row.get::<_, i64>(0),
            )
            .map(|n| u64::try_from(n).unwrap_or(0))
        })
    }
}

fn store_item(c: &Connection, account: &AccountId, item: &SyncedItem) -> rusqlite::Result<()> {
    let path = item.path.to_str().ok_or(rusqlite::Error::InvalidQuery)?;
    c.prepare_cached(
                "INSERT OR REPLACE INTO synced_items
                 (account_id, item_id, selection_id, path, kind, remote_modified, remote_md5, local_size, local_modified, local_inode)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?
            .execute(params![
                account.as_str(),
                item.id.as_str(),
                item.selection.as_str(),
                path,
                kind_name(item.kind),
                to_nanos(item.remote_modified),
                item.remote_md5,
                i64::try_from(item.local_size).unwrap_or(i64::MAX),
                to_nanos(item.local_modified),
                i64::try_from(item.local_inode).unwrap_or(0),
            ])
            .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, path: &str) -> SyncedItem {
        SyncedItem {
            id: DriveItemId::new(id),
            selection: DriveItemId::new("sel"),
            path: path.into(),
            kind: SyncedKind::File,
            remote_modified: SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789),
            remote_md5: Some("abc".into()),
            local_size: 42,
            local_modified: SystemTime::UNIX_EPOCH + Duration::new(1_700_000_001, 987),
            local_inode: 1234,
        }
    }

    #[test]
    fn stores_items_per_account_with_exact_times() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let state = SqliteSyncState::open(&dir.path().join("nested/state.sqlite3")).unwrap();
        let (ana, bob) = (AccountId::new("ana"), AccountId::new("bob"));

        state.upsert(&ana, &item("1", "My Drive/a.txt")).unwrap();
        state
            .upsert(&ana, &item("1", "My Drive/renamed.txt"))
            .unwrap();
        state.upsert(&bob, &item("2", "My Drive/b.txt")).unwrap();

        assert_eq!(
            state.items(&ana).unwrap(),
            [item("1", "My Drive/renamed.txt")]
        );
        assert_eq!(state.count(&bob).unwrap(), 1);

        state.remove(&ana, &DriveItemId::new("1")).unwrap();
        assert!(state.items(&ana).unwrap().is_empty());
    }

    #[test]
    fn lock_is_exclusive_until_dropped() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite3");
        // Two handles, as two processes would have.
        let (a, b) = (
            SqliteSyncState::open(&path).unwrap(),
            SqliteSyncState::open(&path).unwrap(),
        );
        let ana = AccountId::new("ana");

        let held = a.try_lock(&ana).unwrap();
        assert!(held.is_some());
        assert!(b.try_lock(&ana).unwrap().is_none());
        assert!(b.try_lock(&AccountId::new("bob")).unwrap().is_some());
        drop(held);
        assert!(b.try_lock(&ana).unwrap().is_some());
    }

    #[test]
    fn stores_change_feed_cursor() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let state = SqliteSyncState::open(&dir.path().join("state.sqlite3")).unwrap();
        let ana = AccountId::new("ana");
        assert_eq!(state.cursor(&ana).unwrap(), None);
        state.set_cursor(&ana, "41").unwrap();
        state.set_cursor(&ana, "42").unwrap();
        assert_eq!(state.cursor(&ana).unwrap().as_deref(), Some("42"));
    }

    #[test]
    fn upgrades_databases_without_inodes() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite3");
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE synced_items (account_id TEXT NOT NULL, item_id TEXT NOT NULL, selection_id TEXT NOT NULL,
                 path TEXT NOT NULL, kind TEXT NOT NULL, remote_modified INTEGER NOT NULL, remote_md5 TEXT,
                 local_size INTEGER NOT NULL, local_modified INTEGER NOT NULL, PRIMARY KEY (account_id, item_id));
                 INSERT INTO synced_items VALUES ('ana', '1', 'sel', 'a', 'file', 0, NULL, 1, 0);",
            )
            .unwrap();

        let state = SqliteSyncState::open(&path).unwrap();

        assert_eq!(
            state.items(&AccountId::new("ana")).unwrap()[0].local_inode,
            0
        );
        state
            .upsert(&AccountId::new("ana"), &item("2", "b"))
            .unwrap();
    }

    #[test]
    fn state_survives_reopening() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.sqlite3");
        SqliteSyncState::open(&path)
            .unwrap()
            .upsert(&AccountId::new("ana"), &item("1", "a"))
            .unwrap();
        assert_eq!(
            SqliteSyncState::open(&path)
                .unwrap()
                .items(&AccountId::new("ana"))
                .unwrap(),
            [item("1", "a")]
        );
    }
}
