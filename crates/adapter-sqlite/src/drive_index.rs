//! The index of streamed accounts' Drives in a SQLite database.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::SystemTime;

use revolution_drive_application::ports::{DriveIndex, IndexStatus, ItemChange, PortError};
use revolution_drive_domain::{
    AccountId, Capabilities, Drive, DriveItem, DriveItemId, DriveKind, ItemKind,
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use crate::{from_nanos, to_nanos};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS index_status (
    account_id TEXT PRIMARY KEY,
    cursor     TEXT NOT NULL,
    built      INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS index_drives (
    account_id TEXT NOT NULL,
    position   INTEGER NOT NULL,
    root_id    TEXT NOT NULL,
    -- NULL for My Drive.
    name       TEXT,
    PRIMARY KEY (account_id, position)
);
CREATE TABLE IF NOT EXISTS index_items (
    account_id TEXT NOT NULL,
    item_id    TEXT NOT NULL,
    name       TEXT NOT NULL,
    kind       TEXT NOT NULL,
    size       INTEGER,
    md5        TEXT,
    url        TEXT,
    modified   INTEGER NOT NULL,
    -- Parent ids in Drive's order, one per line.
    parents    TEXT NOT NULL,
    can_edit   INTEGER NOT NULL,
    can_trash  INTEGER NOT NULL,
    can_remove INTEGER NOT NULL,
    PRIMARY KEY (account_id, item_id)
);
CREATE TABLE IF NOT EXISTS index_parents (
    account_id TEXT NOT NULL,
    parent_id  TEXT NOT NULL,
    item_id    TEXT NOT NULL,
    PRIMARY KEY (account_id, parent_id, item_id)
);
CREATE INDEX IF NOT EXISTS index_parents_by_item ON index_parents (account_id, item_id);
-- Names mounts show for same-name siblings; kept across rebuilds.
CREATE TABLE IF NOT EXISTS index_local_names (
    account_id TEXT NOT NULL,
    folder_id  TEXT NOT NULL,
    item_id    TEXT NOT NULL,
    name       TEXT NOT NULL,
    PRIMARY KEY (account_id, folder_id, item_id)
);
";

const ITEM_COLUMNS: &str = "i.item_id, i.name, i.kind, i.size, i.md5, i.url, i.modified, i.parents, \
     i.can_edit, i.can_trash, i.can_remove";

/// Listings read through their own connection, so they never wait for a
/// write (a rebuild writes the whole Drive in one transaction): with WAL,
/// readers see the last committed state meanwhile.
pub struct SqliteDriveIndex {
    pub(crate) reader: Mutex<Connection>,
    pub(crate) writer: Mutex<Connection>,
    pub(crate) authority: super::SqliteSyncState,
}

impl SqliteDriveIndex {
    fn read<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, PortError> {
        let connection = self
            .reader
            .lock()
            .map_err(|_| PortError::new("index lock poisoned"))?;
        f(&connection).map_err(PortError::new)
    }

    fn write<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<T>,
    ) -> Result<T, PortError> {
        self.authority.check_dispatch()?;
        let mut connection = self
            .writer
            .lock()
            .map_err(|_| PortError::new("index lock poisoned"))?;
        let tx = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(PortError::new)?;
        self.authority
            .lease
            .check_schema(&tx, crate::schema::Kind::Stream)
            .map_err(PortError::new)?;
        let result = f(&tx).map_err(PortError::new)?;
        // Staging is invisible to readers. Order the actual publication
        // against observers only after the entire projection is validated.
        #[cfg(test)]
        if crate::segments::FAULT.get() == "index-before-grant" {
            tests::competing_process(&self.authority.lease.root, "alarm");
        }
        let _grant = self.authority.enter_effect()?;
        #[cfg(test)]
        if crate::segments::FAULT.get() == "index-granted" {
            tests::competing_process(&self.authority.lease.root, "probe");
        }
        tx.commit().map_err(PortError::new)?;
        Ok(result)
    }
}

fn kind_columns(kind: &ItemKind) -> (&'static str, Option<i64>, Option<&str>, Option<&str>) {
    match kind {
        ItemKind::Folder => ("folder", None, None, None),
        ItemKind::File { size, md5 } => (
            "file",
            Some(i64::try_from(*size).unwrap_or(i64::MAX)),
            md5.as_deref(),
            None,
        ),
        ItemKind::GoogleDoc { url } => ("google_doc", None, None, Some(url.as_str())),
        ItemKind::Shortcut => ("shortcut", None, None, None),
        ItemKind::NotDownloadable => ("not_downloadable", None, None, None),
    }
}

fn row_to_item(row: &Row<'_>) -> rusqlite::Result<DriveItem> {
    let kind: String = row.get(2)?;
    let kind = match kind.as_str() {
        "folder" => ItemKind::Folder,
        "file" => ItemKind::File {
            size: u64::try_from(row.get::<_, Option<i64>>(3)?.unwrap_or(0)).unwrap_or(0),
            md5: row.get(4)?,
        },
        "google_doc" => ItemKind::GoogleDoc {
            url: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
        },
        "shortcut" => ItemKind::Shortcut,
        "not_downloadable" => ItemKind::NotDownloadable,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    let parents: String = row.get(7)?;
    Ok(DriveItem {
        id: DriveItemId::new(row.get::<_, String>(0)?),
        name: row.get(1)?,
        kind,
        modified: from_nanos(row.get(6)?),
        parents: parents.lines().map(DriveItemId::new).collect(),
        capabilities: Capabilities {
            edit: row.get(8)?,
            trash: row.get(9)?,
            remove_from_my_drive: row.get(10)?,
        },
    })
}

fn insert_item(tx: &Transaction<'_>, account: &str, item: &DriveItem) -> rusqlite::Result<()> {
    if account.is_empty()
        || item.id.as_str().is_empty()
        || item.parents.iter().any(|id| {
            id.as_str().is_empty() || id.as_str().contains(['\n', '\r']) || id == &item.id
        })
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let (kind, size, md5, url) = kind_columns(&item.kind);
    let parents: Vec<&str> = item.parents.iter().map(DriveItemId::as_str).collect();
    tx.prepare_cached(
        "INSERT INTO index_items
         (account_id, item_id, name, kind, size, md5, url, modified, parents,
          can_edit, can_trash, can_remove)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )?
    .execute(params![
        account,
        item.id.as_str(),
        item.name,
        kind,
        size,
        md5,
        url,
        to_nanos(item.modified),
        parents.join("\n"),
        item.capabilities.edit,
        item.capabilities.trash,
        item.capabilities.remove_from_my_drive,
    ])?;
    let mut parent = tx.prepare_cached(
        "INSERT INTO index_parents (account_id, parent_id, item_id) VALUES (?1, ?2, ?3)",
    )?;
    for id in &parents {
        parent.execute(params![account, id, item.id.as_str()])?;
    }
    Ok(())
}

fn delete_item(tx: &Transaction<'_>, account: &str, id: &DriveItemId) -> rusqlite::Result<()> {
    tx.prepare_cached("DELETE FROM index_items WHERE account_id = ?1 AND item_id = ?2")?
        .execute(params![account, id.as_str()])?;
    tx.prepare_cached("DELETE FROM index_parents WHERE account_id = ?1 AND item_id = ?2")?
        .execute(params![account, id.as_str()])?;
    Ok(())
}

fn get_item(
    tx: &Connection,
    account: &str,
    id: &DriveItemId,
) -> rusqlite::Result<Option<DriveItem>> {
    tx.prepare_cached(&format!(
        "SELECT {ITEM_COLUMNS} FROM index_items i WHERE i.account_id = ?1 AND i.item_id = ?2"
    ))?
    .query_row(params![account, id.as_str()], row_to_item)
    .optional()
}

fn write_drives(tx: &Transaction<'_>, account: &str, drives: &[Drive]) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM index_drives WHERE account_id = ?1",
        params![account],
    )?;
    let mut roots = std::collections::HashSet::new();
    for (position, drive) in drives.iter().enumerate() {
        if drive.root.as_str().is_empty() || !roots.insert(&drive.root) {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let name = match &drive.kind {
            DriveKind::MyDrive => None,
            DriveKind::Shared { name } => Some(name.as_str()),
        };
        tx.execute(
            "INSERT INTO index_drives (account_id, position, root_id, name) VALUES (?1, ?2, ?3, ?4)",
            params![
                account,
                i64::try_from(position).unwrap_or(i64::MAX),
                drive.root.as_str(),
                name
            ],
        )?;
    }
    Ok(())
}

fn delete_account(tx: &Transaction<'_>, account: &str) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM feed_observations WHERE account_id=?1",
        [account],
    )?;
    tx.execute(
        "INSERT INTO feed_observations SELECT ?1,'',generation FROM identity",
        [account],
    )?;
    for table in [
        "index_status",
        "index_drives",
        "index_items",
        "index_parents",
    ] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE account_id = ?1"),
            params![account],
        )?;
    }
    Ok(())
}

impl DriveIndex for SqliteDriveIndex {
    fn feed_revision(&self) -> Result<i64, PortError> {
        self.read(crate::schema::generation)
    }
    fn publish_creation(
        &self,
        account: &AccountId,
        item: &DriveItem,
        observed: i64,
    ) -> Result<(), PortError> {
        self.write(|tx| {
            let owner = account.as_str();
            if tx
                .prepare(
                    "SELECT 1 FROM index_drives WHERE account_id=?1 AND root_id=?2
                UNION ALL SELECT 1 FROM index_parents WHERE account_id=?1 AND parent_id=?2",
                )?
                .exists(params![owner, item.id.as_str()])?
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
            match get_item(tx, owner, &item.id)? {
                Some(current) if &current != item => return Err(rusqlite::Error::InvalidQuery),
                Some(_) => {}
                None if crate::schema::generation(tx)? >= observed &&
                    !tx.prepare("SELECT 1 FROM feed_observations WHERE account_id=?1 AND item_id IN ('',?2) AND generation>?3")?.exists(params![owner,item.id.as_str(),observed])?=>{
                    insert_item(tx, owner, item)?
                }
                None => return Err(rusqlite::Error::InvalidQuery),
            }
            crate::schema::validate_graph(tx, Some(owner))
        })
    }
    fn known_ids(
        &self,
        account: &AccountId,
    ) -> Result<std::collections::HashSet<DriveItemId>, PortError> {
        let mut known: std::collections::HashSet<DriveItemId> = self.read(|c| {
            c.prepare(
                "SELECT item_id FROM index_items WHERE account_id=?1
            UNION ALL SELECT parent_id FROM index_parents WHERE account_id=?1
            UNION ALL SELECT root_id FROM index_drives WHERE account_id=?1",
            )?
            .query_map([account.as_str()], |row| {
                Ok(DriveItemId::new(row.get::<_, String>(0)?))
            })?
            .collect()
        })?;
        self.authority.with(|c| {
            let mut query =
                c.prepare("SELECT folder_id,item_id FROM stream_names WHERE account_id=?1")?;
            let mut rows = query.query([account.as_str()])?;
            while let Some(row) = rows.next()? {
                known.insert(DriveItemId::new(row.get::<_, String>(0)?));
                known.insert(DriveItemId::new(row.get::<_, String>(1)?));
            }
            Ok(())
        })?;
        Ok(known)
    }
    fn projected(
        &self,
        account: &AccountId,
        id: &DriveItemId,
    ) -> Result<Option<DriveItem>, PortError> {
        self.read(|c| get_item(c, account.as_str(), id))
    }
    fn journal(&self) -> Option<&dyn revolution_drive_application::ports::Journal> {
        Some(&self.authority)
    }
    fn status(&self, account: &AccountId) -> Result<Option<IndexStatus>, PortError> {
        self.read(|c| {
            c.query_row(
                "SELECT cursor, built FROM index_status WHERE account_id = ?1",
                params![account.as_str()],
                |row| {
                    Ok(IndexStatus {
                        cursor: row.get(0)?,
                        built: from_nanos(row.get(1)?),
                    })
                },
            )
            .optional()
        })
    }

    fn rebuild(
        &self,
        account: &AccountId,
        drives: &[Drive],
        items: &[DriveItem],
        cursor: &str,
        built: SystemTime,
    ) -> Result<(), PortError> {
        let account = account.as_str();
        self.write(|tx| {
            if account.is_empty() || cursor.trim().is_empty() || drives.is_empty() {
                return Err(rusqlite::Error::InvalidQuery);
            }
            tx.execute("UPDATE identity SET generation=generation+1", [])?;
            delete_account(tx, account)?;
            write_drives(tx, account, drives)?;
            for item in items {
                insert_item(tx, account, item)?;
            }
            tx.execute(
                "INSERT INTO index_status (account_id, cursor, built) VALUES (?1, ?2, ?3)",
                params![account, cursor, to_nanos(built)],
            )?;
            // Readers keep the previous generation until the new membership,
            // cursor, schema and ownership have been checked together.
            crate::schema::validate(tx, crate::schema::Kind::Stream, &self.authority.lease.owner)
                .map(|_| ())
                .map_err(|_| rusqlite::Error::InvalidQuery)
        })
    }

    fn apply_batch(
        &self,
        account: &AccountId,
        changes: &[ItemChange],
        cursor: Option<&str>,
        drives: Option<&[Drive]>,
    ) -> Result<Vec<DriveItemId>, PortError> {
        let account = account.as_str();
        self.write(|tx| {
            if let Some(drives) = drives {
                if drives.is_empty() {
                    return Err(rusqlite::Error::InvalidQuery);
                }
                write_drives(tx, account, drives)?;
            }
            tx.execute("UPDATE identity SET generation=generation+1", [])?;
            let mut folders = Vec::new();
            for change in changes {
                let (id, new) = match change {
                    ItemChange::Changed(item) => (&item.id, Some(item)),
                    ItemChange::Removed(id) => (id, None),
                };
                tx.execute("INSERT OR REPLACE INTO feed_observations SELECT ?1,?2,generation FROM identity",params![account,id.as_str()])?;
                if id.as_str().is_empty() {
                    return Err(rusqlite::Error::InvalidQuery);
                }
                let old = get_item(tx, account, id)?;
                if old.as_ref() == new {
                    continue;
                }
                folders.extend(old.iter().chain(new).flat_map(|i| i.parents.clone()));
                delete_item(tx, account, id)?;
                if let Some(item) = new {
                    insert_item(tx, account, item)?;
                }
            }
            if let Some(cursor) = cursor {
                if cursor.trim().is_empty() {
                    return Err(rusqlite::Error::InvalidQuery);
                }
                if tx.execute(
                    "UPDATE index_status SET cursor = ?2 WHERE account_id = ?1",
                    params![account, cursor],
                )? != 1
                {
                    return Err(rusqlite::Error::InvalidQuery);
                }
            }
            if !changes.is_empty() || drives.is_some() {
                crate::schema::validate_graph(tx, Some(account))?;
            }
            folders.sort();
            folders.dedup();
            Ok(folders)
        })
    }

    fn drives(&self, account: &AccountId) -> Result<Vec<Drive>, PortError> {
        self.read(|c| {
            c.prepare(
                "SELECT root_id, name FROM index_drives WHERE account_id = ?1 ORDER BY position",
            )?
            .query_map(params![account.as_str()], |row| {
                let name: Option<String> = row.get(1)?;
                Ok(Drive {
                    root: DriveItemId::new(row.get::<_, String>(0)?),
                    kind: name.map_or(DriveKind::MyDrive, |name| DriveKind::Shared { name }),
                })
            })?
            .collect()
        })
    }

    fn children(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
    ) -> Result<Vec<DriveItem>, PortError> {
        self.read(|c| {
            c.prepare_cached(&format!(
                "SELECT {ITEM_COLUMNS} FROM index_parents p
                 JOIN index_items i ON i.account_id = p.account_id AND i.item_id = p.item_id
                 WHERE p.account_id = ?1 AND p.parent_id = ?2"
            ))?
            .query_map(params![account.as_str(), folder.as_str()], row_to_item)?
            .collect()
        })
    }

    fn local_names(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
    ) -> Result<HashMap<DriveItemId, String>, PortError> {
        self.authority.with(|c| {
            c.prepare_cached(
                "SELECT item_id, name FROM stream_names
                 WHERE account_id = ?1 AND folder_id = ?2",
            )?
            .query_map(params![account.as_str(), folder.as_str()], |row| {
                Ok((DriveItemId::new(row.get::<_, String>(0)?), row.get(1)?))
            })?
            .collect()
        })
    }

    fn compare_local_names(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
        expected: &HashMap<DriveItemId, String>,
        names: &HashMap<DriveItemId, String>,
    ) -> Result<(), PortError> {
        let (account, folder) = (account.as_str(), folder.as_str());
        self.authority.change(|tx| {
            let current: HashMap<_, _> = tx
                .prepare_cached(
                    "SELECT item_id,name FROM stream_names WHERE account_id=?1 AND folder_id=?2",
                )?
                .query_map(params![account, folder], |row| {
                    Ok((
                        DriveItemId::new(row.get::<_, String>(0)?),
                        row.get::<_, String>(1)?,
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?;
            if current != *expected {
                return Err(rusqlite::Error::InvalidQuery);
            }
            tx.execute(
                "DELETE FROM stream_names WHERE account_id = ?1 AND folder_id = ?2",
                params![account, folder],
            )?;
            {
                let mut insert = tx.prepare_cached(
                    "INSERT INTO stream_names (account_id, folder_id, item_id, name)
                     VALUES (?1, ?2, ?3, ?4)",
                )?;
                for (id, name) in names {
                    insert.execute(params![account, folder, id.as_str(), name])?;
                }
            }
            Ok(())
        })
    }

    fn forget(&self, account: &AccountId) -> Result<(), PortError> {
        self.write(|tx| {
            tx.execute("UPDATE identity SET generation=generation+1", [])?;
            delete_account(tx, account.as_str())
        })?;
        self.authority.change(|tx| {
            tx.execute(
                "DELETE FROM stream_names WHERE account_id=?1 AND NOT EXISTS
                (SELECT 1 FROM operations WHERE account_id=?1 AND phase!='confirmed')",
                [account.as_str()],
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn open() -> (tempfile::TempDir, SqliteDriveIndex) {
        let dir = tempfile::tempdir().unwrap();
        let index = crate::Profile::initialize(dir.path()).unwrap().1;
        (dir, index)
    }

    fn item(id: &str, parent: &str, kind: ItemKind) -> DriveItem {
        DriveItem {
            id: DriveItemId::new(id),
            name: format!("{id}.name"),
            kind,
            modified: SystemTime::UNIX_EPOCH + Duration::from_nanos(1_500_000_123),
            parents: vec![DriveItemId::new(parent)],
            capabilities: Capabilities {
                edit: true,
                trash: false,
                remove_from_my_drive: true,
            },
        }
    }

    fn drives() -> Vec<Drive> {
        vec![
            Drive {
                root: DriveItemId::new("root"),
                kind: DriveKind::MyDrive,
            },
            Drive {
                root: DriveItemId::new("team"),
                kind: DriveKind::Shared {
                    name: "Team".into(),
                },
            },
        ]
    }

    pub(super) fn competing_process(root: &std::path::Path, mode: &str) {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "drive_index::tests::mass_alarm_orders_stream_publication_and_cursor",
            ])
            .env("RD_INDEX_OBSERVER", mode)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
    }

    #[test]
    fn mass_alarm_orders_stream_publication_and_cursor() {
        private_volume!();
        use crate::{Profile, segments::FAULT};
        use revolution_drive_application::ports::{Change, Journal, MassFile};
        use revolution_drive_domain::local_name::google_doc_shortcut;

        if let Ok(mode) = std::env::var("RD_INDEX_OBSERVER") {
            let root = std::env::current_dir().unwrap();
            if mode == "probe" {
                for name in ["executing", "observe"] {
                    let lock =
                        crate::storage::existing_lock(&root.join("locks").join(name)).unwrap();
                    assert!(matches!(
                        lock.try_lock(),
                        Err(std::fs::TryLockError::WouldBlock)
                    ));
                }
                return;
            }
            let peer = Profile::open(&root).unwrap().0;
            let burst = (0..50)
                .map(|id| {
                    (
                        MassFile::item("team", &DriveItemId::new(id.to_string())).unwrap(),
                        Change::Deletion,
                    )
                })
                .collect::<Vec<_>>();
            assert!(peer.observe(&AccountId::new("other"), &burst).is_err());
            assert!(matches!(
                Profile::mass_status(&root, None),
                Some(revolution_drive_application::mass_changes::MassStatus::Alarm(_))
            ));
            return;
        }
        let a = AccountId::new("ana");
        let doc = |url: &str| item("native", "root", ItemKind::GoogleDoc { url: url.into() });
        let old = doc("https://example.invalid/first");
        let new = doc("https://example.invalid/second");
        let html = |entry: &DriveItem| {
            let ItemKind::GoogleDoc { url } = &entry.kind else {
                panic!()
            };
            google_doc_shortcut(&entry.name, url).into_bytes()
        };
        assert_ne!(html(&old), html(&new));
        for mode in ["batch", "rebuild", "create", "forget", "granted"] {
            let (dir, index) = open();
            let root = dir.path();
            index
                .rebuild(
                    &a,
                    &drives(),
                    std::slice::from_ref(&old),
                    "before",
                    SystemTime::now(),
                )
                .unwrap();
            let seen = index.feed_revision().unwrap();
            let feed = |db: &Connection| {
                db.query_row("SELECT count(*) FROM feed_observations", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap()
            };
            let before = feed(&index.reader.lock().unwrap());
            let created = item("late", "root", ItemKind::Folder);
            let granted = mode == "granted";
            FAULT.set(if granted {
                "index-granted"
            } else {
                "index-before-grant"
            });
            let result = match mode {
                "create" => index.publish_creation(&a, &created, seen),
                "rebuild" => index.rebuild(
                    &a,
                    &drives(),
                    std::slice::from_ref(&new),
                    "after",
                    SystemTime::now(),
                ),
                "forget" => index.forget(&a),
                _ => index
                    .apply_batch(&a, &[ItemChange::Changed(new.clone())], Some("after"), None)
                    .map(drop),
            };
            FAULT.set("");
            assert_eq!(result.is_ok(), granted, "{mode}: {result:?}");
            if granted {
                competing_process(root, "alarm");
            }
            assert!(index.authority.check_dispatch().is_err());
            let expected = if granted { &new } else { &old };
            assert_eq!(
                index.projected(&a, &old.id).unwrap().as_ref(),
                Some(expected)
            );
            assert!(index.projected(&a, &created.id).unwrap().is_none());
            drop(index);
            assert!(Profile::open(root).is_err());
            let db = crate::storage::connect(
                &root.join(crate::schema::Kind::Stream.file()),
                false,
                true,
            )
            .unwrap();
            let stored = get_item(&db, a.as_str(), &old.id).unwrap().unwrap();
            assert_eq!(html(&stored), html(expected));
            assert_eq!(&stored, expected);
            assert!(get_item(&db, a.as_str(), &created.id).unwrap().is_none());
            let cursor: String = db
                .query_row(
                    "SELECT cursor FROM index_status WHERE account_id='ana'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(cursor, if granted { "after" } else { "before" });
            assert_eq!(
                crate::schema::generation(&db).unwrap(),
                seen + i64::from(granted)
            );
            assert_eq!(feed(&db), before + i64::from(granted));
            let parent:String=db.query_row("SELECT parent_id FROM index_parents WHERE account_id='ana' AND item_id='native'",[],|r|r.get(0)).unwrap();
            assert_eq!(parent, "root");
        }
    }

    #[test]
    fn removed_before_receipt_and_damaged_projection_survive_restart() {
        private_volume!();
        let (dir, index) = open();
        let a = AccountId::new("ana");
        let target = item("late", "root", ItemKind::Folder);
        index
            .rebuild(&a, &drives(), &[], "before", SystemTime::now())
            .unwrap();
        let seen = index.feed_revision().unwrap();
        let b = AccountId::new("bob");
        index
            .rebuild(&b, &drives(), &[], "other", SystemTime::now())
            .unwrap();
        index.apply_batch(&b, &[], Some("empty"), None).unwrap();
        index
            .apply_batch(
                &a,
                &[ItemChange::Removed(DriveItemId::new("different"))],
                Some("poll"),
                None,
            )
            .unwrap();
        let independent = item("independent", "root", ItemKind::Folder);
        index.publish_creation(&a, &independent, seen).unwrap();
        assert_eq!(
            index.projected(&a, &independent.id).unwrap(),
            Some(independent)
        );
        index
            .apply_batch(
                &a,
                &[ItemChange::Removed(target.id.clone())],
                Some("after"),
                None,
            )
            .unwrap();
        assert!(index.publish_creation(&a, &target, seen).is_err());
        assert_eq!(index.projected(&a, &target.id).unwrap(), None);
        index
            .apply_batch(
                &a,
                &[ItemChange::Changed(target.clone())],
                Some("latest"),
                None,
            )
            .unwrap();
        index.publish_creation(&a, &target, seen).unwrap();
        drop(index);
        let root = dir.path();
        let staging = root.join("staging");
        std::fs::create_dir(&staging).unwrap();
        std::fs::write(staging.join("unsent"), b"private pending").unwrap();
        let file = root.join("drive-index.sqlite3");
        std::fs::write(&file, b"broken projection").unwrap();
        let (_, index) = crate::Profile::open(root).unwrap();
        assert!(index.status(&a).unwrap().is_none());
        assert!(
            index
                .rebuild(
                    &a,
                    &drives(),
                    &[target.clone(), target.clone()],
                    "bad",
                    SystemTime::now()
                )
                .is_err()
        );
        assert!(index.status(&a).unwrap().is_none());
        index
            .rebuild(&a, &drives(), &[target], "final", SystemTime::now())
            .unwrap();
        drop(index);
        let (_, index) = crate::Profile::open(root).unwrap();
        assert_eq!(index.status(&a).unwrap().unwrap().cursor, "final");
        assert_eq!(
            std::fs::read(staging.join("unsent")).unwrap(),
            b"private pending"
        );
        let evidence = std::fs::read_dir(root.join("recovery/damaged"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(
            std::fs::read(evidence.join("drive-index.sqlite3")).unwrap(),
            b"broken projection"
        );
    }

    #[test]
    fn invalid_projection_cannot_replace_the_last_complete_index() {
        private_volume!();
        let (dir, index) = open();
        let account = AccountId::new("ana");
        let parent = DriveItemId::new("docs");
        let first = item("a", "docs", ItemKind::Folder);
        let mut second = first.clone();
        second.parents = vec![DriveItemId::new("other")];
        let now = SystemTime::now();
        index
            .rebuild(
                &account,
                &drives(),
                std::slice::from_ref(&first),
                "stable",
                now,
            )
            .unwrap();
        assert!(
            index
                .rebuild(
                    &account,
                    &drives(),
                    &[first.clone(), second],
                    "duplicate",
                    now
                )
                .is_err()
        );
        for broken in [
            vec![
                item("x", "y", ItemKind::Folder),
                item("y", "x", ItemKind::Folder),
            ],
            vec![
                item("x", "docs", ItemKind::File { size: 1, md5: None }),
                item("y", "x", ItemKind::Folder),
            ],
        ] {
            assert!(
                index
                    .rebuild(&account, &drives(), &broken, "bad", now)
                    .is_err()
            );
            let batch: Vec<_> = broken.into_iter().map(ItemChange::Changed).collect();
            assert!(index.apply(&account, &batch, Some("bad")).is_err());
            assert_eq!(index.status(&account).unwrap().unwrap().cursor, "stable");
            assert!(
                index
                    .projected(&account, &DriveItemId::new("x"))
                    .unwrap()
                    .is_none()
            );
        }
        assert!(index.rebuild(&account, &drives(), &[], "", now).is_err());
        assert!(
            index
                .apply(&account, &[ItemChange::Removed(first.id.clone())], Some(""))
                .is_err()
        );
        assert!(
            index
                .apply_batch(
                    &account,
                    &[ItemChange::Removed(first.id.clone())],
                    Some(""),
                    Some(&drives()[..1])
                )
                .is_err()
        );
        assert_eq!(index.drives(&account).unwrap(), drives());
        assert_eq!(index.children(&account, &parent).unwrap(), [first]);
        assert_eq!(index.status(&account).unwrap().unwrap().cursor, "stable");
        drop(index);
        let (_, index) = crate::Profile::open(dir.path()).unwrap();
        let c = index.writer.lock().unwrap();
        c.execute("DELETE FROM index_parents", []).unwrap();
        assert!(
            crate::schema::validate(
                &c,
                crate::schema::Kind::Stream,
                &index.authority.lease.owner
            )
            .is_err()
        );
    }

    #[test]
    fn keeps_every_item_as_drive_reported_it() {
        private_volume!();
        let (_dir, index) = open();
        let ana = AccountId::new("ana");
        assert_eq!(index.status(&ana).unwrap(), None);
        let items = [
            item("docs", "root", ItemKind::Folder),
            item(
                "a",
                "docs",
                ItemKind::File {
                    size: 20,
                    md5: Some("abc".into()),
                },
            ),
            item(
                "doc",
                "docs",
                ItemKind::GoogleDoc {
                    url: "https://docs.google.com/d".into(),
                },
            ),
            item("link", "docs", ItemKind::Shortcut),
        ];
        let built = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);

        index.rebuild(&ana, &drives(), &items, "c1", built).unwrap();

        assert_eq!(
            index.status(&ana).unwrap(),
            Some(IndexStatus {
                cursor: "c1".into(),
                built
            })
        );
        assert_eq!(index.drives(&ana).unwrap(), drives());
        let mut children = index.children(&ana, &DriveItemId::new("docs")).unwrap();
        children.sort_by(|a, b| a.id.cmp(&b.id));
        let mut expected = items[1..].to_vec();
        expected.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(children, expected);
        assert!(
            index
                .children(&AccountId::new("bob"), &DriveItemId::new("docs"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn changes_report_the_folders_they_touch() {
        private_volume!();
        let (_dir, index) = open();
        let ana = AccountId::new("ana");
        let a = item("a", "docs", ItemKind::Folder);
        index
            .rebuild(
                &ana,
                &drives(),
                std::slice::from_ref(&a),
                "c1",
                SystemTime::now(),
            )
            .unwrap();

        // Unchanged: nothing to list again.
        let same = index
            .apply(&ana, &[ItemChange::Changed(a.clone())], Some("c2"))
            .unwrap();
        assert!(same.is_empty());
        assert_eq!(index.status(&ana).unwrap().unwrap().cursor, "c2");

        // Moved: both folders.
        let moved = DriveItem {
            parents: vec![DriveItemId::new("other")],
            ..a.clone()
        };
        let folders = index
            .apply(&ana, &[ItemChange::Changed(moved)], None)
            .unwrap();
        assert_eq!(
            folders,
            [DriveItemId::new("docs"), DriveItemId::new("other")]
        );
        assert!(
            index
                .children(&ana, &DriveItemId::new("docs"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(index.status(&ana).unwrap().unwrap().cursor, "c2");

        let removed = index
            .apply(&ana, &[ItemChange::Removed(DriveItemId::new("a"))], None)
            .unwrap();
        assert_eq!(removed, [DriveItemId::new("other")]);
        assert!(
            index
                .children(&ana, &DriveItemId::new("other"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn rebuilding_and_forgetting_replace_only_that_account() {
        private_volume!();
        let (_dir, index) = open();
        let (ana, bob) = (AccountId::new("ana"), AccountId::new("bob"));
        let now = SystemTime::now();
        let docs = DriveItemId::new("docs");
        index
            .rebuild(
                &ana,
                &drives(),
                &[item("a", "docs", ItemKind::Folder)],
                "c",
                now,
            )
            .unwrap();
        index
            .rebuild(
                &bob,
                &drives(),
                &[item("b", "docs", ItemKind::Folder)],
                "c",
                now,
            )
            .unwrap();

        index
            .rebuild(
                &ana,
                &drives(),
                &[item("c", "docs", ItemKind::Folder)],
                "d",
                now,
            )
            .unwrap();
        let ids = |account| -> Vec<String> {
            index
                .children(account, &docs)
                .unwrap()
                .into_iter()
                .map(|i| i.id.to_string())
                .collect()
        };
        assert_eq!(ids(&ana), ["c"]);
        assert_eq!(ids(&bob), ["b"]);

        index.forget(&ana).unwrap();
        assert_eq!(index.status(&ana).unwrap(), None);
        assert!(ids(&ana).is_empty());
        assert!(index.drives(&ana).unwrap().is_empty());
        assert_eq!(ids(&bob), ["b"]);
    }

    #[test]
    fn local_names_survive_rebuilds_and_go_with_the_account() {
        private_volume!();
        let (_dir, index) = open();
        let (ana, bob) = (AccountId::new("ana"), AccountId::new("bob"));
        let (docs, other) = (DriveItemId::new("docs"), DriveItemId::new("other"));
        let names = |pairs: &[(&str, &str)]| -> HashMap<DriveItemId, String> {
            pairs
                .iter()
                .map(|(id, name)| (DriveItemId::new(*id), (*name).to_owned()))
                .collect()
        };
        let kept = names(&[("b", "report.txt"), ("a", "report (2).txt")]);
        index.set_local_names(&ana, &docs, &kept).unwrap();
        index
            .set_local_names(&ana, &other, &names(&[("c", "x (2).txt")]))
            .unwrap();
        index
            .set_local_names(&bob, &docs, &names(&[("d", "y (2).txt")]))
            .unwrap();
        index
            .rebuild(&ana, &drives(), &[], "c", SystemTime::now())
            .unwrap();
        assert_eq!(index.local_names(&ana, &docs).unwrap(), kept);

        // Replaced as a whole.
        let one = names(&[("b", "report (2).txt")]);
        index.set_local_names(&ana, &docs, &one).unwrap();
        assert_eq!(index.local_names(&ana, &docs).unwrap(), one);
        index.set_local_names(&ana, &docs, &HashMap::new()).unwrap();
        assert!(index.local_names(&ana, &docs).unwrap().is_empty());

        index.forget(&ana).unwrap();
        assert!(index.local_names(&ana, &other).unwrap().is_empty());
        assert_eq!(index.local_names(&bob, &docs).unwrap().len(), 1);
    }
}
