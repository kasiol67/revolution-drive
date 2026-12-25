//! Match full DDL against known layouts, including keys, constraints and indexes.
use super::profile::Result;
use rusqlite::{Connection, params};
use std::collections::BTreeMap;

const STATE_VERSION: i64 = 4;
const BUDGET: &str = "
CREATE TABLE upload_budget(
    operation_id TEXT PRIMARY KEY NOT NULL REFERENCES operations(operation_id) ON DELETE CASCADE,
    rounds INTEGER NOT NULL DEFAULT 0 CHECK(rounds BETWEEN 0 AND 4),
    writes INTEGER NOT NULL DEFAULT 0 CHECK(writes>=0),
    probes INTEGER NOT NULL DEFAULT 0 CHECK(probes>=0),
    last_at INTEGER NOT NULL DEFAULT 0 CHECK(last_at>=0),
    reason TEXT NOT NULL DEFAULT 'pending',
    terminal INTEGER NOT NULL DEFAULT 0 CHECK(terminal IN (0,1))
);";

const COUNTS: &str = "
CREATE TABLE record_counts(singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    mappings INTEGER NOT NULL, cursors INTEGER NOT NULL, names INTEGER NOT NULL,
    operations INTEGER NOT NULL, conflicts INTEGER NOT NULL);
";
const TOTALS: &str = "(SELECT count(*) FROM synced_items), (SELECT count(*) FROM cursors),
    (SELECT count(*) FROM stream_names), (SELECT count(*) FROM operations), (SELECT count(*) FROM conflicts)";
const STREAM_VERSION: i64 = 2;
const OBSERVED: &str = "
CREATE TABLE feed_observations (
    account_id TEXT NOT NULL, item_id TEXT NOT NULL, generation INTEGER NOT NULL,
    PRIMARY KEY (account_id,item_id)
);";
const META:&str="
CREATE TABLE identity(singleton INTEGER PRIMARY KEY CHECK(singleton=1),profile TEXT NOT NULL, generation INTEGER NOT NULL CHECK(generation>=0));
";
const DURABLE:&str="
CREATE TABLE occupancy(singleton INTEGER PRIMARY KEY CHECK(singleton=1), mask INTEGER NOT NULL CHECK(mask BETWEEN 0 AND 31));
CREATE TABLE stream_names(account_id TEXT NOT NULL,folder_id TEXT NOT NULL,item_id TEXT NOT NULL,name TEXT NOT NULL,
    PRIMARY KEY(account_id,folder_id,item_id), UNIQUE(account_id,folder_id,name));
CREATE TABLE operations(
    operation_id TEXT PRIMARY KEY NOT NULL,
    account_id TEXT NOT NULL,drive_id TEXT NOT NULL,item_id TEXT,parent_id TEXT,
    intent TEXT NOT NULL,path TEXT NOT NULL,revision TEXT NOT NULL,
    stage TEXT,digest TEXT,version_id TEXT,replacement_id TEXT,provider_name TEXT,
    phase TEXT NOT NULL CHECK(phase IN ('queued','sending','uncertain','retry','confirmed','held','preserved')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts>=0),
    retry_at INTEGER NOT NULL DEFAULT 0,result_id TEXT,
    CHECK(item_id IS NOT NULL OR parent_id IS NOT NULL),
    CHECK((intent='stream-replace' AND replacement_id IS NOT NULL AND replacement_id!=''
        AND item_id IS NOT NULL AND parent_id IS NOT NULL AND replacement_id!=item_id)
        OR (intent!='stream-replace' AND replacement_id IS NULL)));
CREATE INDEX operation_queue ON operations(account_id,phase,retry_at);
CREATE TABLE conflicts(account_id TEXT NOT NULL,item_id TEXT NOT NULL,path TEXT NOT NULL,
    reason TEXT NOT NULL,revision TEXT NOT NULL,decision TEXT);
CREATE UNIQUE INDEX open_conflict ON conflicts(account_id,item_id,path,reason) WHERE decision IS NULL;
";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    State,
    Stream,
}
impl Kind {
    pub fn file(self) -> &'static str {
        match self {
            Self::State => "state.sqlite3",
            Self::Stream => "drive-index.sqlite3",
        }
    }
    pub fn version(self) -> i64 {
        match self {
            Self::State => STATE_VERSION,
            Self::Stream => STREAM_VERSION,
        }
    }
    fn ddl(self) -> String {
        match self {
            Self::State => format!(
                "{}{}{}{}{}{}",
                super::SCHEMA,
                META,
                DURABLE,
                COUNTS,
                BUDGET,
                super::segments::DDL
            ),
            Self::Stream => format!(
                "{}{}{}",
                super::drive_index::SCHEMA
                    .split("-- Names mounts")
                    .next()
                    .unwrap(),
                META,
                OBSERVED
            ),
        }
    }
}

#[derive(PartialEq, Eq)]
struct Column {
    position: i64,
    name: String,
    declared: String,
    required: bool,
    default: Option<String>,
    key: i64,
    hidden: i64,
}

#[derive(PartialEq, Eq)]
struct Definition {
    tokens: Vec<String>,
    columns: Vec<Column>,
}

type Layout = BTreeMap<(String, String, String), Definition>;

// The accepted DDL uses plain identifiers, single-quoted literals and line
// comments. Preserve token boundaries and complete literals and comments.
fn tokens(sql: &str) -> Vec<String> {
    let mut chars = sql.chars().peekable();
    let mut result = Vec::new();
    while let Some(ch) = chars.next() {
        if ch.is_ascii_whitespace() {
            continue;
        }
        let mut token = String::from(ch);
        if ch == '-' && chars.peek() == Some(&'-') {
            token.extend(chars.by_ref().take_while(|c| *c != '\n'));
        } else if ch == '\'' {
            while let Some(c) = chars.next() {
                token.push(c);
                if c == '\'' {
                    if chars.next_if_eq(&'\'').is_none() {
                        break;
                    }
                    token.push('\'');
                }
            }
        } else if ch.is_ascii_alphanumeric() || ch == '_' {
            while let Some(c) = chars.next_if(|c| c.is_ascii_alphanumeric() || *c == '_') {
                token.push(c);
            }
        }
        result.push(token);
    }
    result
}

fn layout(c: &Connection) -> rusqlite::Result<Layout> {
    let mut result = Layout::new();
    let mut catalog =
        c.prepare("SELECT type,name,tbl_name,sql FROM main.sqlite_schema WHERE sql IS NOT NULL")?;
    let mut rows = catalog.query([])?;
    let mut columns=c.prepare("SELECT cid,name,type,\"notnull\",dflt_value,pk,hidden FROM pragma_table_xinfo(?1,'main') ORDER BY cid")?;
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        let name: String = row.get(1)?;
        let table: String = row.get(2)?;
        let sql: String = row.get(3)?;
        let definition = Definition {
            tokens: tokens(&sql),
            columns: if kind == "table" {
                columns
                    .query_map([&name], |r| {
                        Ok(Column {
                            position: r.get(0)?,
                            name: r.get(1)?,
                            declared: r.get(2)?,
                            required: r.get(3)?,
                            default: r.get(4)?,
                            key: r.get(5)?,
                            hidden: r.get(6)?,
                        })
                    })?
                    .collect::<rusqlite::Result<_>>()?
            } else {
                Vec::new()
            },
        };
        if result.insert((kind, name, table), definition).is_some() {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    Ok(result)
}
fn template(sql: &str) -> Result<Layout> {
    let db = Connection::open_in_memory()?;
    db.execute_batch("PRAGMA temp_store=MEMORY;")?;
    db.execute_batch(sql)?;
    Ok(layout(&db)?)
}
pub(crate) fn version(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row("PRAGMA user_version", [], |r| r.get(0))
}
fn cookie(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row("PRAGMA main.schema_version", [], |row| row.get(0))
}

pub(crate) fn pin(c: &Connection, kind: Kind, owner: &str) -> Result<i64> {
    let snapshot = c.unchecked_transaction()?;
    if validate(&snapshot, kind, owner)? != kind.version() {
        return Err("schema.unsupported".into());
    }
    Ok(cookie(&snapshot)?)
}

pub(crate) fn verify_pin(c: &Connection, kind: Kind, owner: &str, pinned: i64) -> Result<()> {
    if version(c)? != kind.version()
        || cookie(c)? != pinned
        || !c
            .prepare("SELECT 1 FROM identity WHERE singleton=1 AND profile=?1")?
            .exists([owner])?
    {
        return Err("schema.changed".into());
    }
    Ok(())
}

pub(crate) fn generation(c: &Connection) -> rusqlite::Result<i64> {
    if version(c)? == 0 {
        return Ok(0);
    }
    c.query_row(
        "SELECT generation FROM identity WHERE singleton=1",
        [],
        |r| r.get(0),
    )
}

// Constant-number existence probes avoid scanning the full account on each write.
// Authorization to empty a table must be committed with the operation that did it.
const OCCUPIED: &str = "SELECT EXISTS(SELECT 1 FROM synced_items)
    + 2 * EXISTS(SELECT 1 FROM cursors)
    + 4 * EXISTS(SELECT 1 FROM stream_names)
    + 8 * EXISTS(SELECT 1 FROM operations)
    + 16 * EXISTS(SELECT 1 FROM conflicts)";

pub(crate) fn occupancy(c: &Connection) -> Result<()> {
    let (expected, actual): (u8, u8) = c.query_row(
        &format!("SELECT mask, ({OCCUPIED}) FROM occupancy WHERE singleton=1"),
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    // Nonempty tables without matching commit evidence are not proof of loss.
    if expected > 31 || actual & !expected != 0 {
        return Err("schema.unrecorded".into());
    }
    if version(c)? >= 3 && c.prepare("SELECT 1 FROM operations o LEFT JOIN upload_budget u USING(operation_id) WHERE (o.intent IN ('update','create','stream-update','stream-create') OR o.revision LIKE 'drive-create/%') AND u.operation_id IS NULL")?.exists([])?{
        return Err("schema.occupancy".into())
    }
    if version(c)? >= 2 {
        let query = format!(
            "SELECT mappings,cursors,names,operations,conflicts,{TOTALS} FROM record_counts WHERE singleton=1"
        );
        let delta = c.query_row(&query, [], |row| {
            let mut lost = false;
            for n in 0..5 {
                let prior = row.get::<_, i64>(n)?;
                let present = row.get::<_, i64>(n + 5)?;
                if prior < present {
                    return Ok(None);
                }
                lost |= prior > present;
            }
            Ok(Some(lost))
        })?;
        match delta {
            None => return Err("schema.unrecorded".into()),
            Some(true) => return Err("schema.occupancy".into()),
            _ => {}
        }
    }
    if expected != actual {
        return Err("schema.occupancy".into());
    }
    Ok(())
}

pub(crate) fn record_occupancy(c: &Connection) -> Result<()> {
    c.execute(
        &format!("INSERT OR REPLACE INTO record_counts SELECT 1,{TOTALS}"),
        [],
    )?;
    if c.execute(
        &format!("UPDATE occupancy SET mask=({OCCUPIED}) WHERE singleton=1"),
        [],
    )? != 1
    {
        return Err("schema.unrecorded".into());
    }
    Ok(())
}

pub(crate) fn validate(c: &Connection, kind: Kind, profile: &str) -> Result<i64> {
    let v = version(c)?;
    if !(0..=kind.version()).contains(&v) {
        return Err("schema.unsupported".into());
    }
    let actual = layout(c)?;
    let legacy = if kind == Kind::State {
        super::SCHEMA
    } else {
        super::drive_index::SCHEMA
    };
    if v == 0 {
        if actual != template(legacy)? {
            let old = super::SCHEMA.replace("    local_inode     INTEGER NOT NULL DEFAULT 0,", "");
            if kind != Kind::State
                || (actual != template(&old)?
                    && actual
                        != template(
                            old.split("CREATE TABLE IF NOT EXISTS cursors")
                                .next()
                                .unwrap(),
                        )?)
            {
                return Err("schema.unknown".into());
            }
        }
    } else {
        let ddl = if kind == Kind::Stream && v == 1 {
            kind.ddl().strip_suffix(OBSERVED).unwrap().to_owned()
        } else if kind == Kind::State && v == 1 {
            format!("{}{}{}", super::SCHEMA, META, DURABLE)
        } else if kind == Kind::State && v == 2 {
            format!("{}{}{}{}", super::SCHEMA, META, DURABLE, COUNTS)
        } else if kind == Kind::State && v == 3 {
            kind.ddl()
                .strip_suffix(super::segments::DDL)
                .unwrap()
                .to_owned()
        } else {
            kind.ddl()
        };
        if actual != template(&ddl)? {
            return Err("schema.unknown".into());
        }
        let (owner, generation): (String, i64) = c.query_row(
            "SELECT profile,generation FROM identity WHERE singleton=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if owner != profile || generation < 0 {
            return Err("schema.foreign".into());
        }
    }
    for check in ["PRAGMA quick_check", "PRAGMA integrity_check"] {
        let rows: Vec<String> = c
            .prepare(check)?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if rows != ["ok"] {
            return Err("schema.integrity".into());
        }
    }
    if c.prepare("PRAGMA foreign_key_check")?.exists([])? {
        return Err("schema.foreign_key".into());
    }
    let invalid = |sql: &str| -> rusqlite::Result<bool> { c.prepare(sql)?.exists([]) };
    if kind==Kind::State {
        if invalid("SELECT 1 FROM synced_items WHERE account_id='' OR item_id='' OR selection_id='' OR kind NOT IN ('file','folder','google_doc')
            OR local_size<0 OR local_modified<0 OR remote_modified<0 OR path='' OR path LIKE '/%' OR '/'||path||'/' LIKE '%/../%' OR instr(path,char(0))>0")?
            || (actual.keys().any(|(kind,name,_)|kind=="table" && name=="cursors") && invalid("SELECT 1 FROM cursors WHERE account_id IS NULL OR account_id='' OR cursor=''")?)
            || (v>0 && (invalid("SELECT 1 FROM operations WHERE account_id='' OR operation_id='' OR intent='' OR path='' OR drive_id='' OR path LIKE '/%' OR '/'||path||'/' LIKE '%/../%' OR instr(path,char(0))>0
                OR item_id='' OR parent_id='' OR stage IN ('','.','..') OR instr(stage,'/')>0 OR instr(stage,char(0))>0 OR retry_at<0 OR (attempts>8 AND intent NOT IN ('create','update','stream-create','stream-update') AND NOT (intent IN ('mkdir','stream-mkdir') AND revision LIKE 'drive-create/1/%' AND item_id IS NOT NULL))
                OR intent NOT IN ('trash','remove-local','mkdir-local','mkdir','move','move-local','download','update','create','stream-create','stream-update','stream-trash','stream-move','stream-replace','stream-mkdir','restore','review-copy')
                OR (intent='review-copy' AND (item_id IS NULL OR parent_id IS NULL OR digest IS NULL OR digest='' OR revision NOT LIKE '%sha256/%' OR stage IS NOT NULL))
                OR (revision LIKE 'drive-create/%' AND (revision NOT LIKE 'drive-create/1/%' OR item_id IS NULL OR parent_id IS NULL OR item_id=parent_id OR intent NOT IN ('mkdir','stream-mkdir','create','stream-create')))
                OR (phase='confirmed' AND (result_id IS NULL OR result_id='' OR result_id!=item_id))
                OR (phase!='confirmed' AND result_id IS NOT NULL) OR (phase IN ('sending','uncertain','confirmed') AND attempts=0)")?
                ||invalid("SELECT 1 FROM synced_items WHERE local_inode<0")?
                ||invalid("SELECT 1 FROM stream_names WHERE account_id='' OR item_id='' OR folder_id='' OR name IN ('','.','..') OR instr(name,'/')>0")?)){
            return Err("schema.mapping".into())
        }
    }else if invalid("SELECT 1 FROM index_items WHERE account_id='' OR item_id='' OR modified<0 OR size<0
        OR kind NOT IN ('folder','file','google_doc','shortcut','not_downloadable') OR can_edit NOT IN (0,1) OR can_trash NOT IN (0,1) OR can_remove NOT IN (0,1)")?
        ||invalid("SELECT 1 FROM index_status WHERE account_id IS NULL OR account_id='' OR cursor=''")?
        ||invalid("SELECT 1 FROM index_drives WHERE account_id='' OR root_id='' GROUP BY account_id,root_id
          UNION ALL SELECT 1 FROM index_drives GROUP BY account_id,root_id HAVING COUNT(*)>1")?
        ||invalid("SELECT 1 FROM index_parents p LEFT JOIN index_items i USING(account_id,item_id)
          WHERE p.parent_id='' OR instr(p.parent_id,char(13))>0 OR p.parent_id=p.item_id OR instr(p.parent_id,char(10))>0 OR i.item_id IS NULL
          OR instr(char(10)||i.parents||char(10),char(10)||p.parent_id||char(10))=0")?
        ||invalid("SELECT 1 FROM index_items i WHERE
            (SELECT COUNT(*) FROM index_parents p WHERE p.account_id=i.account_id AND p.item_id=i.item_id)
             != CASE WHEN i.parents='' THEN 0 ELSE 1+length(i.parents)-length(replace(i.parents,char(10),'')) END")? {
        return Err("schema.index".into())
    }
    if kind == Kind::Stream {
        match validate_graph(c, None) {
            Err(rusqlite::Error::InvalidQuery) => return Err("schema.index".into()),
            other => other?,
        }
    }
    if kind == Kind::State && v != 0 {
        occupancy(c)?;
    }
    Ok(v)
}

/// Validate the final directed graph, including disconnected components.
/// Remove leaves iteratively so a deep tree cannot exhaust the call stack.
pub(crate) fn validate_graph(c: &Connection, account: Option<&str>) -> rusqlite::Result<()> {
    use std::collections::HashMap;
    type Key = (String, String);
    #[derive(Default)]
    struct Node {
        children: usize,
        parents: Vec<Key>,
    }
    let mut nodes = HashMap::<Key, Node>::new();
    let mut statement=c.prepare("SELECT e.account_id,e.item_id,e.parent_id,p.kind
        FROM index_parents e LEFT JOIN index_items p ON p.account_id=e.account_id AND p.item_id=e.parent_id
        WHERE ?1 IS NULL OR e.account_id=?1")?;
    let mut rows = statement.query([account])?;
    while let Some(row) = rows.next()? {
        if row
            .get::<_, Option<String>>(3)?
            .is_some_and(|kind| kind != "folder")
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let owner: String = row.get(0)?;
        let child = (owner.clone(), row.get(1)?);
        let parent = (owner, row.get(2)?);
        nodes.entry(parent.clone()).or_default().children += 1;
        nodes.entry(child).or_default().parents.push(parent);
    }
    let mut leaves: Vec<_> = nodes
        .iter()
        .filter(|(_, node)| node.children == 0)
        .map(|(key, _)| key.clone())
        .collect();
    while let Some(key) = leaves.pop() {
        let node = nodes.remove(&key).ok_or(rusqlite::Error::InvalidQuery)?;
        for parent in node.parents {
            let entry = nodes
                .get_mut(&parent)
                .ok_or(rusqlite::Error::InvalidQuery)?;
            entry.children -= 1;
            if entry.children == 0 {
                leaves.push(parent)
            }
        }
    }
    if !nodes.is_empty() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

pub(crate) fn initialize(c: &mut Connection, kind: Kind, profile: &str) -> Result<()> {
    apply_upgrade(c, kind, profile, true, |_| Ok(()))
}

// A verified image does not reserve the next transaction. Hold the
// device lease through validation and COMMIT on each independent DB.
pub(crate) fn migrate(
    root: &std::path::Path,
    c: &mut Connection,
    kind: Kind,
    profile: &str,
) -> Result<()> {
    guarded_change(root, c, |c, check| {
        apply_upgrade(c, kind, profile, false, check)
    })
}
fn guarded_change(
    root: &std::path::Path,
    c: &mut Connection,
    change: impl FnOnce(&mut Connection, &mut dyn FnMut(&Connection) -> Result<()>) -> Result<()>,
) -> Result<()> {
    let mut device = super::storage::protect(root, 1 << 20)?;
    let mut space = super::segments::ReplaySpace::admit(root, c, &mut device)?;
    let outcome = change(c, &mut |tx| {
        #[cfg(test)]
        migration_fault(tx)?;
        space.before_commit(root, tx, &mut device)
    });
    let outcome = space.finish(&mut device, outcome);
    space.restore_limit(c)?;
    outcome
}

fn apply_upgrade(
    c: &mut Connection,
    kind: Kind,
    profile: &str,
    new: bool,
    before_commit: impl FnOnce(&Connection) -> Result<()>,
) -> Result<()> {
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if !new {
        match (kind, validate(&tx, kind, profile)?) {
            (Kind::Stream, 1) => {
                tx.execute_batch(OBSERVED)?;
                tx.pragma_update(None, "user_version", kind.version())?;
                validate(&tx, kind, profile)?;
                before_commit(&tx)?;
                tx.commit()?;
                return Ok(());
            }
            (Kind::State, old @ (1..=3)) => {
                if old < 3 {
                    if old == 1 {
                        tx.execute_batch(COUNTS)?;
                        record_occupancy(&tx)?;
                    }
                    tx.execute_batch(BUDGET)?;
                    // Legacy attempts may include capacity deferrals. Never grant a new
                    // automatic budget to an operation whose history is ambiguous.
                    tx.execute("INSERT INTO upload_budget(operation_id,rounds,writes,terminal,reason)
                    SELECT operation_id,min(attempts,4),attempts,attempts>0,'legacy' FROM operations WHERE intent IN ('create','update','stream-create','stream-update')",[])?;
                }
                tx.execute_batch(super::segments::DDL)?;
                super::segments::initial(&tx, profile)?;
                #[cfg(test)]
                if tx.path().is_some_and(|p| !p.contains("/migration/")) {
                    crate::checks::boundary("migrate");
                }
                tx.pragma_update(None, "user_version", kind.version())?;
                validate(&tx, kind, profile)?;
                before_commit(&tx)?;
                tx.commit()?;
                return Ok(());
            }
            (_, 0) => {}
            _ => return Err("schema.version".into()),
        }
    }
    if !new {
        match kind {
            Kind::State => {
                let inode = tx
                    .prepare(
                        "SELECT 1 FROM pragma_table_info('synced_items') WHERE name='local_inode'",
                    )?
                    .exists([])?;
                if !inode {
                    tx.execute_batch("ALTER TABLE synced_items RENAME TO old_items;")?;
                    tx.execute_batch(super::SCHEMA)?;
                    tx.execute_batch(
                        "INSERT INTO synced_items SELECT *,0 FROM old_items; DROP TABLE old_items;",
                    )?;
                }
            }
            Kind::Stream => tx.execute_batch("DROP TABLE index_local_names;")?,
        }
    }
    tx.execute_batch(&kind.ddl())?;
    tx.execute("INSERT INTO identity VALUES(1,?1,0)", [profile])?;
    if kind == Kind::State {
        super::segments::initial(&tx, profile)?;
        tx.execute("INSERT INTO occupancy VALUES(1,0)", [])?;
        record_occupancy(&tx)?;
    }
    tx.pragma_update(None, "user_version", kind.version())?;
    validate(&tx, kind, profile)?;
    before_commit(&tx)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
fn migration_fault(tx: &Connection) -> Result<()> {
    let trial = tx.path().is_some_and(|p| p.contains("/migration/"));
    let fault = crate::segments::FAULT.get();
    if matches!(
        (fault, trial),
        ("quota-migrate-test", true) | ("quota-migrate-live", false)
    ) {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL),
            None,
        )
        .into());
    }
    if matches!(
        (fault, trial),
        ("falling-migrate-test", true) | ("falling-migrate-live", false)
    ) {
        crate::segments::FAULT.set("migrate-low");
    }
    Ok(())
}
// Legacy listings recorded only numbered exceptions. Recover implicit plain
// bindings from a complete projection before it becomes disposable. A unique
// name collision without a recorded decision cannot safely be guessed.
fn implicit_names(tx: &Connection, index: &Connection) -> Result<()> {
    use revolution_drive_domain::{ItemKind, local_name::local_name};
    let mut insert = tx.prepare(
        "INSERT INTO stream_names VALUES (?1,?2,?3,?4)
        ON CONFLICT(account_id,folder_id,item_id) DO NOTHING",
    )?;
    let mut source = index.prepare(
        "SELECT i.account_id,i.item_id,i.name,i.kind,i.parents
        FROM index_items i JOIN index_status USING(account_id)
        UNION ALL SELECT d.account_id,d.root_id,d.name,'shared',':shared-drives'
        FROM index_drives d JOIN index_status USING(account_id) WHERE d.name IS NOT NULL",
    )?;
    let mut rows = source.query([])?;
    let mut membership = index.prepare(
        "SELECT 1 FROM index_parents WHERE account_id=?1 AND parent_id=?2 AND item_id=?3",
    )?;
    while let Some(row) = rows.next()? {
        let (account, id, name, kind, parents): (String, String, String, String, String) = (
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
        );
        if id.is_empty() {
            return Err("schema.name".into());
        }
        let local = match kind.as_str() {
            "google_doc" => local_name(&name, &ItemKind::GoogleDoc { url: String::new() }),
            "folder" | "file" | "shared" => local_name(&name, &ItemKind::Folder),
            _ => continue,
        };
        for folder in parents.lines() {
            if folder.is_empty()
                || (kind != "shared" && !membership.exists(params![account, folder, id])?)
            {
                return Err("schema.index".into());
            }
            insert.execute(params![account, folder, id, local])?;
        }
    }
    Ok(())
}

pub(crate) fn transfer_names(
    root: &std::path::Path,
    state: &mut Connection,
    index: &Connection,
) -> Result<()> {
    guarded_change(root, state, |state, check| transfer(state, index, check))
}
fn transfer(
    state: &mut Connection,
    index: &Connection,
    before_commit: impl FnOnce(&Connection) -> Result<()>,
) -> Result<()> {
    let source = index.unchecked_transaction()?;
    let index = &source;
    if validate(index, Kind::Stream, "")? != 0 {
        return Err("schema.unsupported".into());
    }

    let tx = state.transaction()?;
    occupancy(&tx)?;
    let mut names =
        index.prepare("SELECT account_id,folder_id,item_id,name FROM index_local_names")?;
    let mut rows = names.query([])?;
    while let Some(row) = rows.next()? {
        let (a, f, i, n): (String, String, String, String) =
            (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
        if a.is_empty()
            || f.is_empty()
            || i.is_empty()
            || matches!(n.as_str(), "" | "." | "..")
            || n.contains('/')
        {
            return Err("schema.name".into());
        }
        tx.execute("INSERT INTO stream_names VALUES (?1,?2,?3,?4) ON CONFLICT(account_id,folder_id,item_id) DO NOTHING",params![a,f,i,n])?;
        if !tx.prepare("SELECT 1 FROM stream_names WHERE account_id=?1 AND folder_id=?2 AND item_id=?3 AND name=?4")?.exists(params![a,f,i,n])?{
            return Err("schema.name_conflict".into())
        }
    }
    implicit_names(&tx, index)?;
    record_occupancy(&tx)?;
    tx.execute("UPDATE identity SET generation=generation+1", [])?;
    before_commit(&tx)?;
    tx.commit()?;
    Ok(())
}
