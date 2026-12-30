//! Independent, sealed transaction segments. Only the typed SQLite projection can
//! be reconstructed. Nothing decoded here is executable or sent to a provider.
use super::{
    backup,
    profile::{self, Installation, Result},
    schema::{self, Kind},
    storage,
};
use rusqlite::{Connection, Transaction, params, params_from_iter, types::Value};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

mod group;
pub(crate) mod points;
pub use points::ArchiveAudit;
const MAGIC: &[u8; 8] = b"RDJ\0\x01\0\0\0";
const MAX: usize = 8 << 20;
const WINDOW: usize = 65536;
const TABLES: [&str; 6] = [
    "synced_items",
    "cursors",
    "stream_names",
    "operations",
    "upload_budget",
    "conflicts",
];
pub(super) const DDL: &str = "
CREATE TABLE journal_cut(singleton INTEGER PRIMARY KEY CHECK(singleton=1),
epoch TEXT NOT NULL, position INTEGER NOT NULL CHECK(position>=0),
technical_generation INTEGER NOT NULL CHECK(technical_generation>=0),
sync_generation INTEGER NOT NULL CHECK(sync_generation>=0),
anchor BLOB NOT NULL CHECK(length(anchor)=32));";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Cut {
    epoch: String,
    position: i64,
    technical_generation: i64,
    sync_generation: i64,
    anchor: [u8; 32],
}
impl Cut {
    pub(super) fn path(&self, root: &Path) -> Result<PathBuf> {
        if let Some(a) = self.group()? {
            return Ok(root
                .join("journal")
                .join(a.id)
                .join(format!("{:020}.bin", a.start)));
        }
        if self.epoch.parse::<u128>()?.to_string() != self.epoch
            || self.position < 0
            || self.position % 2 != 0
        {
            return Err("journal.position".into());
        }
        Ok(root
            .join("journal")
            .join(&self.epoch)
            .join(format!("{:020}.bin", self.position)))
    }
    fn save(&self, c: &Connection) -> Result<()> {
        c.execute(
            "INSERT OR REPLACE INTO journal_cut VALUES(1,?1,?2,?3,?4,?5)",
            params![
                self.epoch,
                self.position,
                self.technical_generation,
                self.sync_generation,
                self.anchor
            ],
        )?;
        Ok(())
    }
}
pub(super) fn initial(c: &Connection, owner: &str) -> Result<()> {
    let epoch = profile::id()?;
    Cut {
        anchor: Sha256::digest(format!("RDJ1/{owner}/{epoch}/{}", schema::generation(c)?)).into(),
        epoch,
        position: 0,
        technical_generation: 0,
        sync_generation: 0,
    }
    .save(c)
}
pub(super) fn cut(c: &Connection) -> Result<Cut> {
    Ok(c.query_row("SELECT epoch,position,technical_generation,sync_generation,anchor FROM journal_cut WHERE singleton=1",[],|r|Ok(Cut{epoch:r.get(0)?,position:r.get(1)?,technical_generation:r.get(2)?,sync_generation:r.get(3)?,anchor:r.get(4)?}))?)
}
pub(super) fn snapshot(c: &Connection, kind: Kind) -> Result<Option<(Cut, String)>> {
    snapshot_version(c, kind, true)
}
pub(super) fn snapshot_version(
    c: &Connection,
    kind: Kind,
    grants: bool,
) -> Result<Option<(Cut, String)>> {
    if kind != Kind::State || schema::version(c)? < 4 {
        return Ok(None);
    }
    let mut hash = Sha256::new();
    let mut stmt=c.prepare("SELECT o.operation_id, o.phase, o.stage, o.attempts, o.retry_at, b.rounds, b.last_at,o.revision,o.item_id,o.account_id,o.drive_id,o.parent_id,o.intent,o.path,o.digest,o.provider_name,b.writes,b.probes,b.terminal,b.reason FROM operations o LEFT JOIN upload_budget b USING(operation_id) WHERE phase NOT IN ('confirmed','preserved') ORDER BY o.operation_id")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        // Preserve the digest of historical manifests for unbound rows.
        let raw = row.get::<_, String>(7)?;
        let bound = raw.starts_with("drive-create/") || raw.starts_with("drive-patch/");
        if bound {
            hash.update(b"drive-create/1\0");
        }
        for i in 0..if bound { 20 } else { 7 } {
            hash.update(format!("{:?}\0", row.get_ref(i)?));
        }
    }
    let mut prefix = "";
    if grants {
        let mut stmt=c.prepare("SELECT account_id,item_id,path,reason,revision,decision FROM conflicts WHERE decision IS NULL OR (reason='review' AND decision IN ('both','local','drive')) ORDER BY account_id,item_id,path,reason,revision,decision")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            prefix = "dependencies/2/";
            hash.update(b"review/1\0");
            for i in 0..6 {
                hash.update(format!("{:?}\0", row.get_ref(i)?));
            }
        }
    }
    Ok(Some((cut(c)?, format!("{prefix}{:x}", hash.finalize()))))
}

// These private TEMP triggers are installed only on the writer connection.
// The table number and column order are part of the versioned schema, never SQL from disk.
pub(super) fn watch(c: &Connection) -> Result<()> {
    c.execute_batch("PRAGMA recursive_triggers=ON;
        CREATE TEMP TABLE delta(t INTEGER, k INTEGER, old_row TEXT, new_row TEXT);
        CREATE TEMP TABLE quota(bytes INTEGER CHECK(bytes BETWEEN 0 AND 8388608));
        INSERT INTO quota VALUES(0);
        CREATE TEMP TRIGGER charge AFTER INSERT ON delta BEGIN
          UPDATE quota SET bytes=bytes+96+coalesce(length(CAST(new.old_row AS BLOB)),0)+coalesce(length(CAST(new.new_row AS BLOB)),0);
        END;")?;
    for (t, name) in TABLES.iter().enumerate() {
        let cols = columns(c, t)?;
        for (verb, key) in [("INSERT", "new"), ("UPDATE", "new"), ("DELETE", "old")] {
            let image = |alias: &str| {
                if (alias == "old" && verb == "INSERT") || (alias == "new" && verb == "DELETE") {
                    return "NULL".to_owned();
                }
                // Never log provider cursor values. Recovery rebuilds them from a full scan.
                let fields = cols
                    .iter()
                    .take(if t == 1 { 1 } else { cols.len() })
                    .map(|s| format!("{alias}.{s}"))
                    .collect::<Vec<_>>()
                    .join(",");
                format!("json_array({fields})")
            };
            c.execute_batch(&format!(
                "CREATE TEMP TRIGGER track_{t}_{verb} AFTER {verb} ON main.{name}
                BEGIN INSERT INTO delta VALUES({t},{key}.rowid,{},{}); END;",
                image("old"),
                image("new")
            ))?;
        }
    }
    Ok(())
}
fn columns(c: &Connection, t: usize) -> Result<Vec<String>> {
    Ok(
        c.prepare("SELECT name FROM pragma_table_info(?1,'main') ORDER BY cid")?
            .query_map([TABLES.get(t).ok_or("journal.table")?], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?,
    )
}

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
enum Field {
    Null,
    Number(i64),
    Text(String),
}
type Image = Option<Vec<Field>>;
fn decode_row(data: Option<String>) -> Result<Image> {
    use serde_json::Value as Json;
    let Some(text) = data else { return Ok(None) };
    let fields: Vec<Json> = serde_json::from_str(&text)?;
    Ok(Some(
        fields
            .into_iter()
            .map(|field| {
                Ok(match field {
                    Json::Null => Field::Null,
                    Json::Number(n) => Field::Number(n.as_i64().ok_or("journal.number")?),
                    Json::String(s) => Field::Text(s),
                    _ => return Err("journal.field".into()),
                })
            })
            .collect::<Result<_>>()?,
    ))
}
#[derive(Serialize, Deserialize, Debug)]
struct Change {
    table: u8,
    row: i64,
    before: Image,
    after: Image,
}
fn take_delta(c: &Connection) -> Result<Vec<Change>> {
    let mut delta = BTreeMap::new();
    let mut stmt = c.prepare("SELECT t,k,old_row,new_row FROM temp.delta ORDER BY rowid")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let table = r.get(0)?;
        let row = r.get(1)?;
        let before = decode_row(r.get(2)?)?;
        let after = decode_row(r.get(3)?)?;
        let entry = delta.entry((table, row)).or_insert(Change {
            table,
            row,
            before,
            after: None,
        });
        entry.after = after;
    }
    c.execute_batch("DELETE FROM temp.delta; UPDATE temp.quota SET bytes=0")?;
    Ok(delta
        .into_values()
        .filter(|d| d.table == 1 || d.before != d.after)
        .collect())
}

#[derive(Serialize, Deserialize, Debug)]
struct Prepare {
    owner: String,
    epoch: String,
    prior: Cut,
    first: i64,
    transaction: String,
    generation: i64,
    utc: u64,
    technical: bool,
    changes: Vec<Change>,
}
#[derive(Serialize, Deserialize)]
struct Seal {
    last: i64,
    transaction: String,
    count: u8,
    digest: [u8; 32],
}

fn frame<T: Serialize>(tag: u8, value: &T) -> Result<Vec<u8>> {
    let body = postcard::to_allocvec(value).map_err(|_| "journal.encode")?;
    if body.len() > MAX {
        return Err("journal.length".into());
    }
    let mut bytes = MAGIC.to_vec();
    bytes.extend([tag, 1]);
    bytes.extend(u32::try_from(body.len())?.to_le_bytes());
    bytes.extend(body);
    bytes.extend(Sha256::digest(&bytes));
    Ok(bytes)
}
fn unpack<T: serde::de::DeserializeOwned>(data: &[u8], tag: u8) -> Result<(T, &[u8])> {
    if data.len() < 46 || &data[..8] != MAGIC || data[8..10] != [tag, 1] {
        return Err("journal.format".into());
    }
    let size = u32::from_le_bytes(data[10..14].try_into()?) as usize;
    if size > MAX
        || size + 46 > data.len()
        || Sha256::digest(&data[..14 + size])[..] != data[14 + size..46 + size]
    {
        return Err("journal.checksum".into());
    }
    let (value, tail) =
        postcard::take_from_bytes(&data[14..14 + size]).map_err(|_| "journal.decode")?;
    if !tail.is_empty() {
        return Err("journal.trailing".into());
    }
    Ok((value, &data[46 + size..]))
}
fn increment(n: i64) -> Result<i64> {
    Ok(n.checked_add(1).ok_or("journal.overflow")?)
}
impl Prepare {
    fn encode(&self) -> Result<(Vec<u8>, Vec<u8>, Cut)> {
        if self.first != increment(self.prior.position)?
            || self.generation < 1
            || self.transaction.parse::<u128>().is_err()
            || self
                .changes
                .iter()
                .any(|d| usize::from(d.table) >= TABLES.len() || (self.technical && d.table != 1))
        {
            return Err("journal.sequence".into());
        }
        let bytes = frame(1, self)?;
        let mut next = self.prior.clone();
        next.epoch = self.epoch.clone();
        next.position = increment(self.first)?;
        if self.technical {
            next.technical_generation = increment(next.technical_generation)?
        } else {
            next.sync_generation = increment(next.sync_generation)?
        }
        let seal = frame(
            2,
            &Seal {
                last: next.position,
                transaction: self.transaction.clone(),
                count: 2,
                digest: Sha256::digest(&bytes).into(),
            },
        )?;
        next.anchor = Sha256::new()
            .chain_update(&bytes)
            .chain_update(&seal)
            .finalize()
            .into();
        Ok((bytes, seal, next))
    }
}
fn read_bytes(path: &Path) -> Result<Vec<u8>> {
    use std::os::unix::fs::PermissionsExt;
    if !storage::inspect(path)? || path.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err("journal.missing".into());
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take((group::LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > group::LIMIT {
        return Err("journal.limit".into());
    }
    Ok(bytes)
}
fn read(root: &Path, owner: &str, end: &Cut, generation: i64) -> Result<Prepare> {
    if end.group()?.is_some() {
        return group::Segment::load(root, owner, end, false)?
            .records(end, generation)?
            .pop()
            .ok_or_else(|| "journal.empty".into());
    }
    let bytes = read_bytes(&end.path(root)?)?;
    if bytes.len() > MAX + 1024 {
        return Err("journal.limit".into());
    }
    let (p, tail) = unpack::<Prepare>(&bytes, 1)?;
    let (body, seal, expected) = p.encode()?;
    if p.owner != owner
        || generation != p.generation
        || &expected != end
        || tail != seal
        || bytes[..bytes.len() - tail.len()] != body
    {
        return Err("journal.link".into());
    }
    Ok(p)
}

// SQLite, the installation record and the sealed segment must agree. Keep the
// unsealed file as evidence if a power loss occurs before COMMIT.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Book {
    pub cut: Cut,
    #[serde(default)]
    policy: points::Policy,
    #[serde(default)]
    pub(super) format2: bool,
    #[serde(default)]
    closing: bool,
    #[serde(default)]
    reservation: Option<group::Reservation>,
    pending: Option<Cut>,
    rotate: bool,
    floor: Cut,
    bytes: u64,
}
pub(crate) fn interval(book: &Book) -> (i64, i64) {
    (
        book.floor.position,
        book.pending.as_ref().unwrap_or(&book.cut).position,
    )
}
fn boundary(_point: &str) {
    #[cfg(test)]
    crate::checks::boundary(_point)
}
#[cfg(test)]
thread_local! { pub(crate) static FAULT:std::cell::Cell<&'static str>=const {std::cell::Cell::new("")}; }
fn seal_segment(path: &Path, body: &[u8], seal: &[u8]) -> Result<()> {
    // Atomically publish the sealed bytes. A partial temporary must never
    // replace a valid prepare or be mistaken for a completion.
    let dir = storage::directory(path.parent().ok_or("journal.path")?, false)?;
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    temp.write_all(body)?;
    temp.write_all(seal)?;
    #[cfg(test)]
    if FAULT.get() == "seal" {
        return Err(std::io::Error::from(std::io::ErrorKind::ReadOnlyFilesystem).into());
    }
    temp.as_file().sync_all()?;
    boundary("journal-seal");
    temp.persist_noclobber(path)?;
    dir.sync_all()?;
    boundary("journal-published");
    Ok(())
}
fn clean_prepare(path: &Path, body: &[u8]) -> Result<()> {
    let pending = path.with_extension("prepare");
    if storage::inspect(&pending)? && read_bytes(&pending)? == body {
        fs::remove_file(pending)?;
        storage::directory(path.parent().unwrap(), false)?.sync_all()?;
    }
    Ok(())
}
// The installation marker can itself be restored from an old copy. Search
// every epoch for later evidence, including a prepare whose result was lost.
// An unused reservation is proved by the exclusive startup tombstone. A
// private activation branch cannot have dispatched without approved.json.
fn tail(root: &Path, p: &Installation) -> Result<()> {
    let dir = root.join("journal");
    if let Some(b) = &p.journal {
        points::verify_head(root, b)?;
    } else if storage::inspect(&root.join("journal-head.json"))? {
        return Err("journal.rollback".into());
    } else if !dir.try_exists()? {
        return Ok(());
    }
    storage::directory(&dir, false)?;
    let head = p.journal.as_ref().map_or(0, |b| b.cut.position);
    // A previous marker may point into the middle of today's open file.
    if let Some(b) = &p.journal
        && let Some(a) = b.cut.group()?
    {
        let path = b.cut.path(root)?;
        if path.parent().unwrap().try_exists()?
            && storage::inspect(&path)?
            && path.metadata()?.len() > a.len as u64
        {
            group::Segment::load(root, &p.id, &b.cut, false)?;
        }
    }
    for epoch in fs::read_dir(&dir)? {
        let epoch = epoch?.path();
        storage::directory(&epoch, false)?;
        for entry in fs::read_dir(&epoch)? {
            let path = entry?.path();
            let ext = path.extension().and_then(|s| s.to_str());
            if !matches!(ext, Some("bin" | "prepare")) {
                continue;
            }
            let n = path
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or("journal.path")?
                .parse::<i64>()?;
            if n < head
                || (n == head
                    && p.journal.as_ref().is_some_and(|b| {
                        b.cut.path(root).ok().as_ref() == Some(&path.with_extension("bin"))
                    }))
            {
                continue;
            }
            if !storage::inspect(&path)? {
                return Err("journal.tail".into());
            }
            if ext == Some("bin") && group::unused(&path)? {
                continue;
            }
            let tomb = path.with_extension("aborted");
            if ext == Some("prepare") && storage::inspect(&tomb)? {
                let unused: Cut = storage::read(&tomb)?;
                if unused.path(root)?.with_extension("prepare") == path
                    && !storage::inspect(&unused.path(root)?)?
                {
                    continue;
                }
            }
            let private = path.with_extension("branch");
            if storage::inspect(&private)? {
                let (incident, at): (String, Cut) = storage::read(&private)?;
                incident.parse::<u128>()?;
                let folder = root.join("recovery").join(incident);
                let approved = folder.join("approved.json");
                if at.path(root)? == path.with_extension("bin")
                    && (!storage::inspect(&approved)?
                        || storage::read::<crate::recovery::Incident>(&approved)?
                            .activation_cut
                            .as_ref()
                            != Some(&at))
                {
                    continue;
                }
            }
            return Err("journal.tail".into());
        }
    }
    Ok(())
}

pub(super) fn ensure_origin(c: &Connection, root: &Path, p: &Installation) -> Result<()> {
    let b = p.journal.as_ref().ok_or("journal.required")?;
    if b.cut.position == 0
        && !backup::snapshots(root, &["hourly"])?.iter().any(|path| {
            backup::verified(path, Kind::State, &p.id).is_ok_and(|(m, _)| {
                m.generation == p.generation && m.cut.is_some_and(|(at, _)| at == b.cut)
            })
        })
    {
        boundary("journal-origin");
        backup::capture(c, root, Kind::State, &p.id, "hourly")?;
    }
    Ok(())
}
fn span(root: &Path, at: &Cut, base: &Cut) -> Result<u64> {
    if let Some(a) = at.group()? {
        let prefix = base.group()?.filter(|b| b.id == a.id).map_or(0, |b| b.len);
        return Ok(u64::try_from(
            a.len.checked_sub(prefix).ok_or("journal.extent")?,
        )?);
    }
    Ok(at.path(root)?.symlink_metadata()?.len())
}
// Reserve the outstanding claim/result pairs from enqueue. Allow for a
// crash transition and keep a full-size completion lane for each in-flight
// claim and at least one queued attempt. Recompute under the writer barrier.
fn remaining(c: &Connection) -> Result<(u64, u64)> {
    let (steps, inflight, waiting): (i64, i64, bool) = c.query_row(
        "SELECT coalesce(sum(CASE WHEN item_id IS NULL AND phase='queued' AND attempts=0
             AND intent IN ('create','stream-create','mkdir','stream-mkdir') THEN 10
          WHEN b.rounds IS NULL THEN
             CASE phase WHEN 'queued' THEN 3 WHEN 'retry' THEN 3 WHEN 'sending' THEN 2 ELSE 1 END
          WHEN intent IN ('update','stream-update') THEN 3*(4-b.rounds)+1+2*(phase='sending')
          ELSE 2*(4-b.rounds)+1+(phase='sending') END),0),
          coalesce(sum(CASE phase WHEN 'sending' THEN 2 WHEN 'uncertain' THEN 1 ELSE 0 END),0),
          coalesce(max(phase IN ('queued','retry')),0)
          FROM operations LEFT JOIN upload_budget b USING(operation_id)
          WHERE phase IN ('queued','retry','sending','uncertain')",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let frames = u64::try_from(inflight)?.max(if waiting { 2 } else { 0 });
    // Independent cursor changes may not consume the last space needed
    // to close a conflict. An unconsumed grant can also require a queued
    // upload, its attempts and the decision's retirement.
    // A Drive choice needs the download lifecycle, never four PATCH
    // attempts. Budget the compact grant separately from an actual queued
    // operation. On enqueue its concrete task takes over this reservation.
    let (decisions,bytes):(i64,i64)=c.query_row("SELECT
        coalesce(sum(CASE WHEN decision IS NULL THEN 1 WHEN decision='drive' THEN 4 WHEN decision='both' THEN 8 ELSE 14 END),0),
        coalesce(sum(24576+4*(length(CAST(path AS BLOB))+length(CAST(revision AS BLOB))+length(CAST(item_id AS BLOB)))),0)
        FROM conflicts h WHERE (decision IS NULL OR (reason='review' AND decision IN ('both','local','drive')))
        AND NOT EXISTS(SELECT 1 FROM operations o WHERE o.account_id=h.account_id AND o.item_id=h.item_id AND o.path=h.path
          AND o.phase IN ('queued','retry','sending','uncertain') AND o.intent IN ('update','download'))",[],|row|Ok((row.get(0)?,row.get(1)?)))?;
    let frames = frames.max(if decisions > 0 { 2 } else { 0 });
    let reserve = u64::try_from(steps)?
        .checked_add(u64::try_from(decisions)?)
        .ok_or("journal.limit")?;
    let extra = allowance(u64::try_from(steps)?, frames)?
        .checked_add(u64::try_from(bytes)?)
        .ok_or("journal.limit")?;
    Ok((reserve, extra))
}

fn allowance(reserve: u64, frames: u64) -> Result<u64> {
    frames
        .checked_mul((MAX + 1024) as u64)
        .and_then(|bytes| bytes.checked_add(reserve.checked_mul(256 << 10)?))
        .ok_or_else(|| "journal.limit".into())
}
pub(crate) fn outstanding(c: &Connection) -> Result<u64> {
    remaining(c)?
        .1
        .checked_mul(2)
        .ok_or_else(|| "journal.limit".into())
}
#[cfg(test)]
fn room(b: &Book, len: u64, reserve: u64, frames: u64) -> Result<u64> {
    admission(b, len, reserve, allowance(reserve, frames)?)
}
fn admission(b: &Book, len: u64, reserve: u64, extra: u64) -> Result<u64> {
    let (start, size) = b.admission_range()?;
    let slots = u64::try_from(b.cut.position.checked_sub(start).ok_or("journal.limit")?)? / 2;

    let window = WINDOW as u64;
    #[cfg(test)]
    let window = match FAULT.get() {
        "last-slot" => 1,
        "ten-slots" => 10,
        "eleven-slots" => 11,
        "fourteen-slots" => 14,
        _ => window,
    };
    if slots
        .checked_add(1)
        .and_then(|v| v.checked_add(reserve))
        .is_none_or(|v| v > window)
        || size
            .checked_add(len)
            .and_then(|v| v.checked_add(extra))
            .is_none_or(|v| v > 1 << 30)
        || b.cut
            .position
            .checked_add(2)
            .and_then(|n| n.checked_add(i64::try_from(reserve).ok()?.checked_mul(2)?))
            .is_none()
    {
        return Err("journal.limit".into());
    }
    Ok(extra * 2)
}
pub(crate) fn verify(c: &Connection, root: &Path, p: &Installation) -> Result<()> {
    let b = p.journal.as_ref().ok_or("journal.required")?;
    if b.pending.is_some()
        || b.closing
        || b.reservation.is_some()
        || p.committing.is_some()
        || cut(c)? != b.cut
        || schema::generation(c)? != p.generation
    {
        return Err("journal.boundary".into());
    }
    if b.cut.position > 0 {
        if b.cut.group()?.is_some() {
            group::Segment::load(root, &p.id, &b.cut, b.rotate)?;
        } else {
            read(root, &p.id, &b.cut, p.generation)?;
        }
    }
    Ok(())
}
pub(super) fn hold_damage<T>(root: &Path, owner: &str, result: Result<T>) -> Result<T> {
    if result.is_err() {
        let marker = root.join("maintenance.json");
        if !storage::inspect(&marker)? {
            storage::json(&marker, &owner, false)?;
        }
    }
    result
}
/// Audit the retained interval even if no floor will move. An ordinary
/// SQLite read only checks the immediate cut. Effects need the full proof.
pub(super) fn audit(root: &Path) -> Result<()> {
    let p: Installation = storage::read(&root.join("installation.json"))?;
    points::check(root, &p)
}
// Called under the profile authority barrier. A stable segment digest covers
// every byte up to the exact cut including each interior transaction.
pub(super) fn guard(root: &Path, owner: &str) -> Result<()> {
    // A selected recovery captures the exact book, including audit times.
    // Even an overdue cycle must not change its evidence.
    if storage::inspect(&root.join("recovery.json"))? {
        return Err("recovery.review".into());
    }
    let mut p: Installation = storage::read(&root.join("installation.json"))?;
    if p.id != owner || p.committing.is_some() {
        return Err("journal.boundary".into());
    }
    let b = p.journal.as_ref().ok_or("journal.required")?;
    if !b.format2 || b.closing || b.pending.is_some() || b.reservation.is_some() {
        return Err("journal.pending".into());
    }
    let mut check = || -> Result<()> {
        points::ensure_audit(root, &mut p, profile::now()?)?;
        let b = p.journal.as_ref().unwrap();
        points::verify_head(root, b)?;
        points::guard_image(root, &p)?;
        if b.cut.group()?.is_none() {
            tail(root, &p)?
        }
        // The lease independently reads the latest physical file. Its loss
        // must latch under this barrier even when a checkpoint just covered it.
        if b.cut.position > 0 && b.active() == &b.cut {
            if b.cut.group()?.is_some() {
                group::Segment::load(root, owner, &b.cut, b.rotate)?;
            } else {
                read(root, owner, &b.cut, p.generation)?;
            }
        }
        let mut at = b.cut.clone();
        let mut sealed = b.rotate;
        let mut n = p.generation;
        let mut bytes = 0u64;
        while &at != b.active() {
            if at.position <= b.active().position {
                return Err("journal.range".into());
            }
            bytes = bytes
                .checked_add(span(root, &at, b.active())?)
                .ok_or("journal.size")?;
            if let Some(a) = at.group()? {
                let segment = group::Segment::load(root, owner, &at, sealed)?;
                if segment.prior().position < b.active().position {
                    verify_chain(root, &p, b.active(), |_| Ok(()))?;
                    return Ok(());
                }
                n = n
                    .checked_sub(i64::try_from(a.count)?)
                    .ok_or("journal.generation")?;
                sealed = !segment.branch();
                at = segment.prior().clone();
            } else {
                at = read(root, owner, &at, n)?.prior;
                n = n.checked_sub(1).ok_or("journal.generation")?;
            }
        }
        if bytes != b.active_size()? {
            return Err("journal.size".into());
        }
        Ok(())
    };
    if let Err(e) = check() {
        let marker = root.join("maintenance.json");
        if !storage::inspect(&marker)? {
            storage::json(&marker, &owner, false)?;
        }
        return Err(e);
    }
    Ok(())
}
pub(super) fn start(c: &Connection, root: &Path, p: &mut Installation) -> Result<()> {
    let marker = root.join("installation.json");
    let here = cut(c)?;
    if p.journal.is_none() {
        if here.position != 0 || p.committing.is_some() || p.generation != schema::generation(c)? {
            return Err("journal.origin".into());
        }
        // The zero cut contains an epoch for v1 compatibility, but no
        // physical records. Only a published group needs a child directory.
        storage::directory(&root.join("journal"), true)?;
        p.journal = Some(Book {
            cut: here.clone(),
            floor: here.clone(),
            bytes: 0,
            policy: Default::default(),
            format2: true,
            closing: false,
            reservation: None,
            pending: None,
            rotate: false,
        });
        storage::json(&marker, p, true)?;
    }
    if p.journal.as_ref().unwrap().reservation.is_none() {
        points::verify_head(root, p.journal.as_ref().unwrap())?;
    }
    if p.journal.as_ref().unwrap().closing {
        group::close(root, p)?;
    }
    if p.journal.as_ref().unwrap().reservation.is_some() {
        group::interrupted(root, p, &here, schema::generation(c)?)?;
    }
    let b = p.journal.as_mut().unwrap();
    if let Some(next) = b.pending.take() {
        if next.group()?.is_some() {
            return Err("journal.reservation".into());
        }
        let n = increment(p.generation)?;
        if p.committing != Some(n) || next.position != increment(increment(b.cut.position)?)? {
            return Err("journal.reservation".into());
        }
        let path = next.path(root)?;
        if here == next && schema::generation(c)? == n {
            if !storage::inspect(&path)? {
                let data = read_bytes(&path.with_extension("prepare"))?;
                let (prep, tail) = unpack::<Prepare>(&data, 1)?;
                let (body, seal, expected) = prep.encode()?;
                if !tail.is_empty()
                    || body != data
                    || expected != next
                    || prep.prior != b.cut
                    || prep.generation != n
                    || prep.owner != p.id
                {
                    return Err("journal.preparation".into());
                }
                seal_segment(&path, &body, &seal)?;
            }
            let prep = read(root, &p.id, &next, n)?;
            if prep.prior != b.cut {
                return Err("journal.predecessor".into());
            }
            clean_prepare(&path, &prep.encode()?.0)?;
            b.bytes = b
                .bytes
                .checked_add(path.symlink_metadata()?.len())
                .ok_or("journal.limit")?;
            b.cut = next;
            b.rotate = false;
            p.generation = n;
        } else if here == b.cut && schema::generation(c)? == p.generation && !path.try_exists()? {
            // Reserve a fresh epoch on the next write. Never reuse this slot.
            storage::json(&path.with_extension("aborted"), &next, true)?;
            b.rotate = true;
        } else {
            return Err("journal.uncertain".into());
        }
        p.committing = None;
        storage::json(&marker, p, true)?;
    }
    verify(c, root, p)?;
    points::check(root, p)?;
    if !p.journal.as_ref().unwrap().format2 {
        let saved = backup::capture(c, root, Kind::State, &p.id, "pre-migration")?;
        let (_, test) = backup::verified(&saved, Kind::State, &p.id)?;
        verify(&test, root, p)?;
        let mut trial: Installation = storage::read(&marker)?;
        trial.journal.as_mut().unwrap().format2 = true;
        let checked: Installation = serde_json::from_slice(&serde_json::to_vec(&trial)?)?;
        verify(&test, root, &checked)?;
        boundary("journal-upgrade");
        storage::json(&marker, &checked, true)?;
        *p = checked;
        backup::migration_complete(&saved, &p.id)?;
    }
    // Finish recovered Mirror receipts before the existing attestation.
    // Even the final slot in a full journal suffices for activation.
    for id in recovered_creations(root, p)? {
        super::mass::recovered_creation(root, p, c, &id)?;
    }
    points::activate(p, profile::now()?)?;
    points::attest(root, p.journal.as_ref().unwrap())?;
    storage::json(&marker, p, true)
}
/// Only the exact approved activation may still have the preceding
/// head as its witness. Extract its confirmed creations, never historical
/// successes from an earlier activation or a previous use of an inode.
pub(super) fn recovered_creations(root: &Path, p: &Installation) -> Result<Vec<String>> {
    let b = p.journal.as_ref().ok_or("journal.required")?;
    if b.cut.group()?.is_none() || points::witness(root, &b.cut)? {
        return Ok(Vec::new());
    }
    points::verify_head(root, b)?;
    let (steps, branch) = records(root, &p.id, &b.cut, p.generation, true)?;
    let [activation] = steps.as_slice() else {
        return Err("journal.activation".into());
    };
    if !branch {
        return Err("journal.activation".into());
    }
    let mut ids = Vec::new();
    for change in &activation.changes {
        if change.table == 3
            && let (Some(old), Some(new)) = (&change.before, &change.after)
            && matches!(field(new, 5), "create" | "mkdir")
            && field(new, 13) == "confirmed"
            && matches!(field(old, 13), "uncertain" | "sending")
        {
            ids.push(field(new, 0).to_owned());
        }
    }
    Ok(ids)
}

// Activation has already begun a private, page-limited transaction.
// Its device lock must survive through the journal and SQLite commit.
pub(super) struct Activation<'a> {
    pub incident: &'a str,
    pub volume: &'a mut storage::Volume,
    pub space: &'a mut ReplaySpace,
}
pub(super) fn commit(
    tx: Transaction<'_>,
    root: &Path,
    p: &mut Installation,
    technical: bool,
    branch: Option<Activation<'_>>,
    addition: Option<revolution_drive_application::mass_changes::ConfirmedAddition>,
) -> Result<()> {
    let activation = branch.is_some();
    let changes = take_delta(&tx)?;
    if changes.is_empty() && !activation {
        tx.commit()?;
        return Ok(());
    }
    if !activation
        && changes.iter().any(|d| {
            d.table == 3
                && d.after
                    .as_ref()
                    .is_some_and(|row| field(row, 13) == "sending")
        })
    {
        guard(root, &p.id)?;
    }
    schema::record_occupancy(&tx)?;
    let current = cut(&tx)?;
    if activation && p.journal.is_none() && current.position == 0 {
        p.journal = Some(Book {
            cut: current.clone(),
            policy: Default::default(),
            format2: true,
            closing: false,
            reservation: None,
            pending: None,
            rotate: true,
            floor: current.clone(),
            bytes: 0,
        });
    }
    if !activation {
        hold_damage(
            root,
            &p.id,
            points::verify_head(root, p.journal.as_ref().ok_or("journal.required")?),
        )?;
        verify(&tx, root, p)?;
    } else if p.committing.is_some()
        || p.journal
            .as_ref()
            .is_none_or(|b| b.pending.is_some() || b.cut != current)
        || schema::generation(&tx)? != p.generation
    {
        return Err("journal.activation".into());
    }
    let b = p.journal.as_ref().unwrap();
    if !activation && b.admission_range()?.0 != b.active().position {
        hold_damage(root, &p.id, points::guard_image(root, p))?;
    }
    if b.cut
        .position
        .checked_sub(b.admission_range()?.0)
        .ok_or("journal.limit")?
        >= 2 * WINDOW as i64
    {
        return Err("journal.limit".into());
    }
    let next = increment(p.generation)?;
    let prep = Prepare {
        owner: p.id.clone(),
        epoch: if b.rotate || activation {
            profile::id()?
        } else {
            b.cut.epoch.clone()
        },
        prior: b.cut.clone(),
        first: increment(b.cut.position)?,
        transaction: profile::id()?,
        generation: next,
        utc: profile::now()?,
        technical: technical && changes.iter().all(|d| d.table == 1),
        changes,
    };
    if !b.format2 && !activation {
        return Err("journal.upgrade".into());
    }
    p.journal.as_mut().unwrap().format2 = true;
    group::publish(tx, root, p, prep, branch, addition)
}
fn records(
    root: &Path,
    owner: &str,
    end: &Cut,
    generation: i64,
    closed: bool,
) -> Result<(Vec<Prepare>, bool)> {
    if end.group()?.is_some() {
        let segment = group::Segment::load(root, owner, end, closed)?;
        Ok((segment.records(end, generation)?, segment.branch()))
    } else {
        Ok((vec![read(root, owner, end, generation)?], false))
    }
}
fn verify_chain(
    root: &Path,
    p: &Installation,
    base: &Cut,
    visit: impl FnMut(&Prepare) -> Result<()>,
) -> Result<u64> {
    walk_chain(root, p, base, visit, |_, _| Ok(()))
}
fn walk_chain(
    root: &Path,
    p: &Installation,
    base: &Cut,
    mut visit: impl FnMut(&Prepare) -> Result<()>,
    mut segment: impl FnMut(&Cut, i64) -> Result<()>,
) -> Result<u64> {
    let book = p.journal.as_ref().ok_or("journal.legacy")?;
    if book.pending.is_some() || p.committing.is_some() {
        return Err("journal.pending".into());
    }
    let mut at = book.cut.clone();
    let mut generation = p.generation;

    let mut scanned = 0u64;
    let mut closed = book.rotate && !book.closing;
    while &at != base {
        if at.position <= base.position {
            return Err("journal.interval".into());
        }
        scanned = scanned
            .checked_add(span(root, &at, base)?)
            .ok_or("journal.limit")?;
        let (batch, branch) = records(root, &p.id, &at, generation, closed)?;
        segment(&at, generation)?;
        closed = !branch;
        for prep in batch.into_iter().rev() {
            if &at == base {
                break;
            }
            if at.position <= base.position {
                return Err("journal.interval".into());
            }
            visit(&prep)?;
            at = prep.prior;
            generation = generation.checked_sub(1).ok_or("journal.generation")?;
        }
    }
    if base == &book.floor && scanned != book.bytes {
        return Err("journal.size".into());
    }
    Ok(scanned)
}

// Replaying in commit order requires walking the physical file descriptors
// backwards. Spill them into an anonymous file inside the private profile.
// Each entry includes its predecessor digest. The final digest and file
// extent stay in memory, so a damaged scratch file cannot select a new cut.
struct ReplayOrder {
    file: File,
    end: u64,
    digest: [u8; 32],
}
impl ReplayOrder {
    fn new(root: &Path) -> Result<Self> {
        let mut volume = storage::protect(root, 1 << 20)?;
        Ok(Self {
            file: volume.allocate_at(root, 1 << 20, |_| Ok(tempfile::tempfile_in(root)?))?,
            end: 0,
            digest: [0; 32],
        })
    }
    fn push(&mut self, root: &Path, at: &Cut, generation: i64) -> Result<()> {
        let data =
            postcard::to_allocvec(&(at, generation, self.digest)).map_err(|_| "journal.order")?;
        if data.len() > 512 {
            return Err("journal.order".into());
        }
        let len = u16::try_from(data.len())?.to_le_bytes();
        let next = self
            .end
            .checked_add(u64::try_from(data.len())? + 2)
            .ok_or("journal.order")?;
        // Do not monopolize admission while verifying the preceding
        // physical segment. The scratch bytes are charged as written.
        storage::protect(root, 1 << 20)?.allocate_at(root, 1 << 20, |_| {
            self.file.write_all(&data)?;
            self.file.write_all(&len)?;
            Ok(())
        })?;
        self.end = next;
        self.digest = Sha256::digest(data).into();
        Ok(())
    }
    fn pop(&mut self) -> Result<Option<(Cut, i64)>> {
        use std::io::{Seek, SeekFrom};
        if self.end == 0 {
            if self.digest != [0; 32] {
                return Err("journal.order".into());
            }
            return Ok(None);
        }
        let at = self.end.checked_sub(2).ok_or("journal.order")?;
        self.file.seek(SeekFrom::Start(at))?;
        let mut size = [0; 2];
        self.file.read_exact(&mut size)?;
        let len = u16::from_le_bytes(size);
        if len > 512 {
            return Err("journal.order".into());
        }
        self.end = at.checked_sub(u64::from(len)).ok_or("journal.order")?;
        self.file.seek(SeekFrom::Start(self.end))?;
        let mut data = vec![0; usize::from(len)];
        self.file.read_exact(&mut data)?;
        if Sha256::digest(&data)[..] != self.digest {
            return Err("journal.order".into());
        }
        let (cut, generation, prior) = postcard::from_bytes(&data).map_err(|_| "journal.order")?;
        self.digest = prior;
        Ok(Some((cut, generation)))
    }
}

fn row_values(row: &[Field]) -> Vec<Value> {
    row.iter()
        .map(|v| match v {
            Field::Null => Value::Null,
            Field::Number(n) => Value::Integer(*n),
            Field::Text(s) => Value::Text(s.clone()),
        })
        .collect()
}
fn apply(c: &Connection, changes: &[Change]) -> Result<()> {
    // Remove all preimages first, children before parents. This also handles
    // renames that exchange two unique names. Reinsert in dependency order.
    for d in changes
        .iter()
        .rev()
        .filter(|d| d.table != 1 && d.before.is_some())
    {
        let i = usize::from(d.table);
        let fields = columns(c, i)?;
        let before = d.before.as_ref().unwrap();
        if fields.len() != before.len() {
            return Err("journal.layout".into());
        }
        let conditions = fields
            .iter()
            .map(|s| format!("{s} IS ?"))
            .collect::<Vec<_>>()
            .join(" AND ");
        let mut values = vec![Value::Integer(d.row)];
        values.extend(row_values(before));
        if i == 3
            && let Some(after) = &d.after
        {
            if after.len() != before.len() || before.first() != after.first() {
                return Err("journal.operation".into());
            }
            let assign = fields
                .iter()
                .map(|s| format!("{s}=?"))
                .collect::<Vec<_>>()
                .join(",");
            let mut args = row_values(after);
            args.extend(values);
            if c.execute(
                &format!("UPDATE operations SET {assign} WHERE rowid=? AND {conditions}"),
                params_from_iter(args),
            )? != 1
            {
                return Err("journal.parent".into());
            }
            continue;
        }
        if c.execute(
            &format!("DELETE FROM {} WHERE rowid=? AND {conditions}", TABLES[i]),
            params_from_iter(values),
        )? != 1
        {
            return Err("journal.preimage".into());
        }
    }
    for d in changes
        .iter()
        .filter(|d| d.table != 1 && d.after.is_some() && !(d.table == 3 && d.before.is_some()))
    {
        let i = usize::from(d.table);
        let after = d.after.as_ref().unwrap();
        if columns(c, i)?.len() != after.len() {
            return Err("journal.layout".into());
        }
        let args = std::iter::repeat_n("?", after.len() + 1)
            .collect::<Vec<_>>()
            .join(",");
        let mut values = vec![Value::Integer(d.row)];
        values.extend(row_values(after));
        c.execute(
            &format!(
                "INSERT INTO {}(rowid,{}) VALUES({args})",
                TABLES[i],
                columns(c, i)?.join(",")
            ),
            params_from_iter(values),
        )?;
    }
    Ok(())
}
/// Bound the unverified interval for display only. Walk back from the
/// independent tip and exclude the verified suffix. No part of a failed
/// replay can authorize an effect. Old snapshots without a cut stay unknown.
pub(super) fn unverified(
    root: &Path,
    p: &Installation,
    c: &Connection,
    source: Option<&Cut>,
) -> Option<(i64, i64)> {
    let b = p.journal.as_ref()?;
    let at = source?;
    let start = if points::live(c).unwrap_or(true) {
        &b.floor
    } else {
        at
    };
    let mut through = interval(b).1;
    if let Ok(witness) = storage::read::<Cut>(&root.join("journal-head.json"))
        && witness.position > through
    {
        through = witness.position;
    }
    let mut from = start.position.checked_add(1)?;
    if from > through {
        return None;
    }
    if through == b.cut.position && points::verify_head(root, b).is_ok() {
        let mut edge = b.cut.clone();
        let result = verify_chain(root, p, start, |pair| {
            edge = pair.prior.clone();
            Ok(())
        });
        if result.is_err() && edge.position >= from && edge.position <= through {
            // The independently witnessed successor identifies the entire
            // missing group, even when there are earlier unvisited groups.
            through = edge.position;
            if let Ok(group) = edge.group() {
                from = from.max(group.map_or(edge.position, |g| g.start) - 1);
            }
        }
    }
    Some((from, through))
}

pub(super) fn retained_size(root: &Path, p: &Installation) -> Result<u64> {
    let b = p.journal.as_ref().ok_or("journal.required")?;
    let mut bytes = 0u64;
    let floor = (b.floor.position > 0)
        .then(|| b.floor.path(root))
        .transpose()?;
    let mut included = false;
    let mut count = |at: &Cut| -> Result<()> {
        let path = at.path(root)?;
        bytes = bytes
            .checked_add(path.metadata()?.len())
            .ok_or("journal.size")?;
        let branch = path.with_extension("branch");
        if storage::inspect(&branch)? {
            let (_, end): (String, Cut) = storage::read(&branch)?;
            if end != *at {
                return Err("journal.branch".into());
            }
            bytes = bytes
                .checked_add(branch.metadata()?.len())
                .ok_or("journal.size")?;
        }
        Ok(())
    };
    walk_chain(
        root,
        p,
        &b.floor,
        |_| Ok(()),
        |at, _| {
            if let Some(path) = &floor {
                included |= *path == at.path(root)?;
            }
            count(at)
        },
    )?;
    // A cut on a segment boundary leaves its physical file in place.
    // A cut inside a group already shares a file with the verified suffix.
    if let Some(path) = floor
        && !included
        && storage::inspect(&path)?
    {
        let span = b
            .cut
            .position
            .checked_sub(b.floor.position)
            .ok_or("journal.interval")?;
        let generation = p
            .generation
            .checked_sub(span / 2)
            .ok_or("journal.generation")?;
        read(root, &p.id, &b.floor, generation)?;
        count(&b.floor)?;
    }
    Ok(bytes)
}

// Diagnostics never authorize replay. Record exactly which cuts were
// reached while walking back from the independently witnessed head.
pub(super) fn diagnose(
    root: &Path,
    p: &Installation,
    health: &mut crate::recovery::Health,
    routes: &[(Option<Cut>, bool)],
) -> Result<()> {
    let Some(b) = p.journal.as_ref() else {
        return Ok(());
    };
    let witnessed = tail(root, p).is_ok() && p.committing.is_none() && b.pending.is_none();
    let active = witnessed
        && points::validate_image(root, p).is_ok()
        && verify_chain(root, p, b.active(), |_| Ok(())).is_ok();
    let mut candidates: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for (index, (cut, _)) in routes.iter().enumerate() {
        if let Some(at) = cut {
            candidates.entry(at.position).or_default().push(index)
        }
    }
    let mut reached = vec![false; routes.len()];
    let mut see = |at: &Cut| {
        if let Some(indexes) = candidates.remove(&at.position) {
            for index in indexes {
                reached[index] = routes[index].0.as_ref() == Some(at);
            }
        }
    };
    see(&b.cut);
    let mut edge = b.cut.clone();
    let complete = witnessed
        && verify_chain(root, p, &b.floor, |pair| {
            see(&pair.prior);
            edge = pair.prior.clone();
            Ok(())
        })
        .is_ok();
    for (i, copy) in health.backups.iter_mut().enumerate() {
        if routes[i].0.is_some() && witnessed {
            copy.continuous = Some(reached[i] && (complete || !routes[i].1));
        }
    }
    health.active_valid = Some(active);
    if b.active().position > b.floor.position && active {
        health.archive_valid = Some(complete);
    }
    if !complete || !active {
        if !health.recovery {
            let marker = root.join("maintenance.json");
            if !storage::inspect(&marker)? {
                storage::json(&marker, &p.id, false)?
            }
            health.maintenance = true;
            health.storage = true;
        }
        if witnessed
            && !complete
            && edge.position > b.floor.position
            && let Ok(group) = edge.group()
        {
            health.interval = Some((
                (group.map_or(edge.position, |g| g.start) - 1).max(b.floor.position + 1),
                edge.position,
            ));
        }
    }
    Ok(())
}
// The private image is a standalone DELETE-mode database. Its rollback
// journal can contain each original page once, plus its 8-byte record
// overhead, a padded sector header and alignment at each spill. Reserve
// that peak separately. SQLite enforces the remaining growth budget even
// for index splits and overflow pages not predictable from encoded rows.
pub(super) struct ReplaySpace {
    previous_limit: u64,
    wal: bool,
    original: u64,
    page: u64,
    sidecar: u64,
    maximum: u64,
    peak: u64,
    directory: PathBuf,
}
impl ReplaySpace {
    pub(super) fn admit(root: &Path, c: &Connection, volume: &mut storage::Volume) -> Result<Self> {
        let limit: u64 = c.query_row("PRAGMA max_page_count", [], |row| {
            row.get::<_, u32>(0).map(u64::from)
        })?;
        let (page, pages): (u64, u64) = c.query_row(
            "SELECT page_size,page_count FROM pragma_page_size,pragma_page_count",
            [],
            |r| {
                Ok((
                    u64::from(r.get::<_, u32>(0)?),
                    u64::from(r.get::<_, u32>(1)?),
                ))
            },
        )?;
        let original = pages.checked_mul(page).ok_or("space.overflow")?;
        let sidecar = pages
            .checked_mul(page + 2 * 4096 + 8)
            .and_then(|n| n.checked_add(1 << 20))
            .ok_or("space.overflow")?;
        let extra = volume.remaining(root, sidecar)?;
        // In WAL mode new pages can occupy both the log (frame header
        // plus payload) and the main file at checkpoint. Existing pages
        // and sidecar setup are covered by the original rollback allowance.
        let mode: String = c.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
        let wal = mode.eq_ignore_ascii_case("wal");
        let cost = if wal {
            page.checked_mul(2)
                .and_then(|n| n.checked_add(24))
                .ok_or("space.overflow")?
        } else {
            page
        };
        let allowed = limit.min(pages.checked_add(extra / cost).ok_or("space.overflow")?);
        let actual: u64 = c.query_row(&format!("PRAGMA max_page_count={allowed}"), [], |r| {
            r.get::<_, u32>(0).map(u64::from)
        })?;
        if actual != allowed || actual < pages {
            return Err("space.maximum".into());
        }
        Ok(Self {
            previous_limit: limit,
            wal,
            original,
            page,
            sidecar,
            maximum: actual.checked_mul(page).ok_or("space.overflow")?,
            peak: sidecar.checked_add(page).ok_or("space.overflow")?,
            directory: Path::new(c.path().ok_or("space.path")?)
                .parent()
                .ok_or("space.path")?
                .to_owned(),
        })
    }
    // The page ceiling is a guard, not a request to probe all free space.
    // A row whose text alone exceeds the entire capped image cannot fit.
    // Reject that known limit separately from ambiguous SQLITE_FULL.
    fn account_batch(&mut self, root: &Path, c: &Connection, changes: &[Change]) -> Result<()> {
        let mut payload = 0u64;
        for row in changes
            .iter()
            .filter(|d| d.table != 1)
            .filter_map(|d| d.after.as_ref())
        {
            let text = row
                .iter()
                .try_fold(0u64, |sum, value| match value {
                    Field::Text(s) => sum.checked_add(s.len() as u64),
                    _ => Some(sum),
                })
                .ok_or("space.overflow")?;
            if text > self.maximum {
                storage::allocation_failed(root, 0)?;
                return Err("space.reserve".into());
            }
            payload = payload.checked_add(text).ok_or("space.overflow")?;
        }
        let pages: u64 = c.query_row("PRAGMA page_count", [], |row| {
            row.get::<_, u32>(0).map(u64::from)
        })?;
        self.observe(pages, payload)
    }
    fn observe(&mut self, pages: u64, payload: u64) -> Result<()> {
        let growth = pages
            .checked_mul(self.page)
            .ok_or("space.overflow")?
            .saturating_sub(self.original);
        let growth = growth
            .checked_add(self.wal_growth(pages)?)
            .ok_or("space.overflow")?;
        let needed = self
            .sidecar
            .checked_add(growth)
            .and_then(|n| n.checked_add(payload))
            .and_then(|n| n.checked_add(self.page))
            .ok_or("space.overflow")?;
        self.peak = self.peak.max(needed);
        Ok(())
    }
    pub(super) fn finish(&self, volume: &mut storage::Volume, result: Result<()>) -> Result<()> {
        match volume.allocate_at(&self.directory, self.peak, |_| result) {
            Err(e)
                if e.downcast_ref::<rusqlite::Error>()
                    .and_then(rusqlite::Error::sqlite_error_code)
                    == Some(rusqlite::ErrorCode::DiskFull) =>
            {
                Err("space.reserve".into())
            }
            result => result,
        }
    }
    fn wal_growth(&self, pages: u64) -> Result<u64> {
        if !self.wal {
            return Ok(0);
        }
        Ok(pages
            .saturating_sub(self.original / self.page)
            .checked_mul(self.page + 24)
            .ok_or("space.overflow")?)
    }
    pub(super) fn restore_limit(&self, c: &Connection) -> Result<()> {
        let actual = c.query_row(
            &format!("PRAGMA max_page_count={}", self.previous_limit),
            [],
            |r| r.get::<_, u32>(0),
        )?;
        if u64::from(actual) != self.previous_limit {
            return Err("space.maximum".into());
        }
        Ok(())
    }
    pub(super) fn before_commit(
        &mut self,
        root: &Path,
        c: &Connection,
        volume: &mut storage::Volume,
    ) -> Result<()> {
        volume.remaining(root, self.outstanding(c)?)?;
        Ok(())
    }
    fn outstanding(&mut self, c: &Connection) -> Result<u64> {
        let pages: u64 = c.query_row("PRAGMA page_count", [], |row| {
            row.get::<_, u32>(0).map(u64::from)
        })?;
        let path = Path::new(c.path().ok_or("space.path")?);
        let mut rollback = path.as_os_str().to_os_string();
        rollback.push("-journal");
        let written = if storage::inspect(Path::new(&rollback))? {
            fs::symlink_metadata(rollback)?.len()
        } else {
            0
        };
        self.observe(pages, 0)?;
        let size = pages.checked_mul(self.page).ok_or("space.overflow")?;
        let growth = size.saturating_sub(fs::symlink_metadata(path)?.len().max(self.original));
        let remaining = self
            .sidecar
            .saturating_sub(written)
            .checked_add(self.wal_growth(pages)?)
            .and_then(|n| n.checked_add(growth))
            .ok_or("space.overflow")?;
        Ok(remaining)
    }
}

// Automatic selection may skip a checked but disconnected source. An
// explicit selection remains visible with its missing interval instead.
pub(super) fn source_route(
    root: &Path,
    p: &Installation,
    c: &Connection,
    at: Option<&Cut>,
) -> Result<()> {
    tail(root, p)?;
    let image = schema::generation(c)?;
    let Some(base) = at else {
        return if image == p.generation
            && p.journal.as_ref().is_none_or(|b| {
                b.pending.is_none()
                    && !b.closing
                    && b.reservation.is_none()
                    && b.cut.position == 0
                    && b.cut == b.floor
                    && b.cut.technical_generation == 0
                    && b.cut.sync_generation == 0
            }) {
            Ok(())
        } else {
            Err("journal.legacy".into())
        };
    };
    let book = p.journal.as_ref().ok_or("journal.required")?;
    let distance = book
        .cut
        .position
        .checked_sub(base.position)
        .ok_or("journal.range")?
        / 2;
    if image.checked_add(distance) != Some(p.generation) {
        return Err("journal.range".into());
    }
    if points::live(c)? {
        verify_chain(root, p, &book.floor, |_| Ok(()))?;
    }
    verify_chain(root, p, base, |_| Ok(()))?;
    Ok(())
}

pub(super) fn restore(
    root: &Path,
    p: &Installation,
    c: &mut Connection,
    legacy: bool,
    owners: &mut std::collections::BTreeSet<String>,
) -> Result<usize> {
    if p.committing.is_some() {
        return Err("journal.pending".into());
    }
    tail(root, p)?;
    if legacy || p.journal.is_none() {
        if !legacy || schema::generation(c)? != p.generation {
            return Err("journal.legacy".into());
        }
        if let Some(b) = &p.journal {
            // Only a gapless pre-migration image can be compared at the
            // attested origin. The old manifest is never rewritten.
            if b.pending.is_some()
                || b.closing
                || b.reservation.is_some()
                || b.cut.position != 0
                || b.cut != b.floor
                || b.cut.technical_generation != 0
                || b.cut.sync_generation != 0
            {
                return Err("journal.legacy".into());
            }
            let mut volume = storage::protect(root, 1 << 20)?;
            let space = ReplaySpace::admit(root, c, &mut volume)?;
            space.finish(&mut volume, b.cut.save(c))?;
        }
        return Ok(0);
    }
    let base = cut(c)?;
    // An image can carry a live claim whose reservation precedes its
    // cut. Require the complete retained chain in that case.
    if points::live(c)? {
        verify_chain(
            root,
            p,
            &p.journal.as_ref().ok_or("journal.required")?.floor,
            |_| Ok(()),
        )?;
    }
    let mut order = ReplayOrder::new(root)?;
    walk_chain(root, p, &base, |_| Ok(()), |at, n| order.push(root, at, n))?;
    let distance = p
        .journal
        .as_ref()
        .unwrap()
        .cut
        .position
        .checked_sub(base.position)
        .ok_or("journal.range")?
        / 2;
    if schema::generation(c)?.checked_add(distance) != Some(p.generation) {
        return Err("journal.range".into());
    }
    let mut volume = storage::replay(root)?;
    let mut space = ReplaySpace::admit(root, c, &mut volume)?;
    let result = (|| -> Result<()> {
        let tx = c.transaction()?;
        // Foreign key cascades must not erase a still-active budget when an
        // operation changes phase. Use UPDATE for surviving parent rows.
        // Keep every cursor owner until comparison. No provider token is
        // recovered or dispatched. The incident holds just the owner IDs.
        for id in tx
            .prepare("SELECT account_id FROM cursors")?
            .query_map([], |r| r.get::<_, String>(0))?
        {
            owners.insert(id?);
        }
        tx.execute("DELETE FROM cursors", [])?;
        while let Some((end, n)) = order.pop()? {
            for prep in records(root, &p.id, &end, n, false)?.0 {
                if prep.first <= base.position {
                    continue;
                }
                for change in prep.changes.iter().filter(|d| d.table == 1) {
                    for row in [change.before.as_deref(), change.after.as_deref()]
                        .into_iter()
                        .flatten()
                    {
                        let owner = field(row, 0);
                        if owner.is_empty() || row.len() != 1 {
                            return Err("journal.cursor".into());
                        }
                        owners.insert(owner.to_owned());
                    }
                }
                space.account_batch(root, &tx, &prep.changes)?;
                apply(&tx, &prep.changes)?;
            }
        }
        let head = &p.journal.as_ref().unwrap().cut;
        head.save(&tx)?;
        tx.execute("UPDATE identity SET generation=?1", [p.generation])?;
        schema::record_occupancy(&tx)?;
        schema::validate(&tx, Kind::State, &p.id)?;
        space.before_commit(root, &tx, &mut volume)?;
        #[cfg(test)]
        if FAULT.get() == "quota-replay" {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL),
                None,
            )
            .into());
        }
        tx.commit()?;
        Ok(())
    })();
    space.finish(&mut volume, result)?;
    Ok(usize::try_from(distance)?)
}
pub(super) fn continuation(
    root: &Path,
    p: &mut Installation,
    source: Option<&Cut>,
    c: &Connection,
) -> Result<()> {
    if let Some(b) = &p.journal
        && verify_chain(root, p, &b.floor, |_| Ok(())).is_err()
    {
        let at = source.ok_or("journal.dependency")?;
        let bytes = verify_chain(root, p, at, |_| Ok(()))?;
        let b = p.journal.as_mut().unwrap();
        b.bytes = bytes;
        b.floor = at.clone();
        b.policy = Default::default();
    } else if p.journal.is_some() && points::validate_image(root, p).is_err() {
        // A superseded technical image cannot pin activation to a broken
        // coverage witness. Revalidate every retained byte and restore the
        // full active range inside the isolated candidate.
        let b = p.journal.as_ref().ok_or("journal.required")?;
        let bytes = verify_chain(root, p, &b.floor, |_| Ok(()))?;
        let b = p.journal.as_mut().ok_or("journal.required")?;
        b.bytes = bytes;
        b.policy = Default::default();
    }
    points::replacement(root, p, c)
}
pub(super) fn covered(root: &Path, p: &Installation, c: &Connection, source: Option<&Cut>) -> bool {
    if p.committing.is_some()
        || tail(root, p).is_err()
        || schema::generation(c).ok() != Some(p.generation)
    {
        return false;
    }
    match &p.journal {
        Some(b) => {
            cut(c).is_ok_and(|at| at == b.cut)
                && source.is_none_or(|s| s.position <= b.cut.position)
                && {
                    // Only at distance zero does the candidate itself still
                    // describe the original snapshot's dependencies.
                    let start = match source {
                        Some(at) if at != &b.cut || matches!(points::live(c), Ok(false)) => at,
                        _ => &b.floor,
                    };
                    verify_chain(root, p, start, |_| Ok(())).is_ok()
                }
        }
        None => cut(c).is_ok_and(|at| at.position == 0),
    }
}

// Called with exclusive profile ownership or maintenance + authority locks.
// Advance the independent floor first. A crash can leak an obsolete prefix,
// never unlink a prerequisite of a retained snapshot.
pub(super) fn retire(root: &Path, c: &Connection) -> Result<()> {
    let path = root.join("installation.json");
    let mut p: Installation = storage::read(&path)?;
    if p.journal.is_none()
        || storage::inspect(&root.join("recovery.json"))?
        || p.committing.is_some()
        || p.incident.is_some()
        || points::live(c)?
    {
        return Ok(());
    }
    let b = p.journal.as_ref().unwrap();
    let mut limit = b.cut.clone();
    let classes = backup::CLASSES;
    // Persist directory removals from any prior interrupted rotation as
    // well, before computing which old segments may be unlinked.
    let base = root.join("backups");
    storage::directory(&base, false)?.sync_all()?;
    for class in classes {
        let path = base.join(class);
        if path.try_exists()? {
            storage::directory(&path, false)?.sync_all()?;
        }
    }
    if backup::incomplete(root)? {
        return Ok(());
    }
    for manifest in backup::snapshots(root, &classes)? {
        let Ok((m, db)) = backup::verified(&manifest, Kind::State, &p.id) else {
            if backup::verified(&manifest, Kind::Stream, &p.id).is_ok() {
                continue;
            }
            return Ok(());
        };
        if let Some((at, _)) = m.cut {
            if points::live(&db)? {
                return Ok(());
            }
            if at.position < limit.position {
                limit = at
            }
        }
    }
    if limit.position <= b.floor.position {
        return Ok(());
    }
    let mut order = ReplayOrder::new(root)?;
    let mut boundary_cut = None;
    let oldest = limit.path(root)?;
    walk_chain(
        root,
        &p,
        &b.floor,
        |_| Ok(()),
        |end, n| {
            if end.path(root)? == oldest {
                if end.group()?.is_some()
                    && (end != &limit || end.group()?.is_some_and(|a| a.count > 1))
                {
                    let segment = group::Segment::load(root, &p.id, end, false)?;
                    if end != &limit && !segment.records(end, n)?.iter().any(|r| r.prior == limit) {
                        return Err("journal.retention".into());
                    }
                    boundary_cut = Some(segment.prior().clone());
                } else if end == &limit {
                    boundary_cut = Some(end.clone());
                }
            }
            order.push(root, end, n)
        },
    )?;
    limit = boundary_cut.ok_or("journal.retention")?;
    if limit.position <= b.floor.position {
        return Ok(());
    }
    if b.floor.position > 0 && storage::inspect(&b.floor.path(root)?)? {
        let n = p
            .generation
            .checked_sub((b.cut.position - b.floor.position) / 2)
            .ok_or("journal.generation")?;
        if read(root, &p.id, &b.floor, n).is_ok() {
            order.push(root, &b.floor, n)?
        }
    }
    let bytes = verify_chain(root, &p, &limit, |_| Ok(()))?;
    p.journal.as_mut().unwrap().move_retention(&limit, bytes)?;
    match storage::publish_json(root, &path, &p, true) {
        Err(err) if err.is::<storage::Deferred>() => return Ok(()),
        result => result?,
    }
    boundary("journal-floor");
    while let Some((at, n)) = order.pop()? {
        if at.position >= limit.position {
            break;
        }
        if at.path(root)? == limit.path(root)? {
            continue;
        }
        read(root, &p.id, &at, n)?;
        let name = at.path(root)?;
        fs::remove_file(&name)?;
        boundary("journal-retired");
        let dir = name.parent().ok_or("journal.path")?;
        storage::directory(dir, false)?.sync_all()?;
        // A v2 group owns a separate directory. Remove only an empty
        // directory of this verified retired file, never additional evidence.
        if at.group()?.is_some() {
            match fs::remove_dir(dir) {
                Ok(()) => storage::directory(&root.join("journal"), false)?.sync_all()?,
                Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => {}
                Err(error) => return Err(error.into()),
            }
        }
        boundary("journal-retire");
    }
    Ok(())
}

#[derive(Default, Debug, Clone)]
pub struct Status {
    pub technical_generation: i64,
    pub sync_generation: i64,
    pub position: i64,
    pub first: i64,
    pub bytes: u64,
    pub active_bytes: u64,
    pub last_audit: u64,
    pub events: Vec<Event>,
    pub partial: bool,
}
#[derive(Debug, Clone)]
pub struct Event {
    pub utc: u64,
    pub position: i64,
    pub account: String,
    pub path: String,
    pub kind: &'static str,
    pub result: &'static str,
}
fn field(row: &[Field], at: usize) -> &str {
    match row.get(at) {
        Some(Field::Text(s)) => s,
        _ => "",
    }
}
pub fn status(root: &Path) -> Result<Status> {
    let dir = storage::lease(root, false)?;
    dir.try_lock_shared()?;
    let lock = root.join("locks/authority");
    if !storage::inspect(&lock)? {
        return Err("journal.lock".into());
    }
    let guard = storage::Guard(File::open(lock)?);
    guard.try_lock_shared()?;
    let p: Installation = storage::read(&root.join("installation.json"))?;
    let b = p.journal.as_ref().ok_or("journal.legacy")?;
    let mut result = Status {
        technical_generation: b.cut.technical_generation,
        sync_generation: b.cut.sync_generation,
        position: b.cut.position,
        first: b.floor.position,
        active_bytes: b.active_size()?,
        last_audit: b.policy.audit,
        ..Status::default()
    };
    hold_damage(
        root,
        &p.id,
        (|| {
            tail(root, &p)?;
            points::validate_image(root, &p)?;
            verify_chain(root, &p, &b.floor, |prep| {
                for change in &prep.changes {
                    if result.events.len() >= 10000 {
                        result.partial = true;
                        break;
                    }
                    let Some(row) = change.after.as_ref().or(change.before.as_ref()) else {
                        continue;
                    };
                    let (account, path, kind, phase) = match change.table {
                        0 => (field(row, 0), field(row, 3), "mapping", "saved"),
                        1 => (field(row, 0), "", "cursor", "saved"),
                        2 => (field(row, 0), field(row, 3), "name", "saved"),
                        3 => (
                            field(row, 1),
                            field(row, 6),
                            match field(row, 5) {
                                "create" | "update" | "stream-create" | "stream-update" => "upload",
                                "trash" | "stream-trash" => "trash",
                                "download" => "download",
                                _ => "operation",
                            },
                            match field(row, 13) {
                                "confirmed" => "confirmed",
                                "queued" => "queued",
                                "sending" => "sending",
                                "uncertain" => "uncertain",
                                "held" => "held",
                                "preserved" => "preserved",
                                "retry" => "retry",
                                _ => "saved",
                            },
                        ),
                        5 => (field(row, 0), field(row, 2), "conflict", "saved"),
                        _ => continue,
                    };
                    result.events.push(Event {
                        utc: prep.utc,
                        position: prep.first,
                        account: account.to_owned(),
                        path: path.to_owned(),
                        kind,
                        result: phase,
                    });
                }
                Ok(())
            })?;
            Ok(())
        })(),
    )?;
    let journal = root.join("journal");
    storage::directory(&journal, false)?;

    for epoch in fs::read_dir(journal)? {
        let path = epoch?.path();
        storage::directory(&path, false)?;
        for entry in fs::read_dir(path)? {
            let item = entry?.path();
            if !storage::inspect(&item)? {
                return Err("journal.limit".into());
            }
            result.bytes = result
                .bytes
                .checked_add(item.metadata()?.len())
                .ok_or("journal.size")?;
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountId, Profile, SyncStateStore};
    use tempfile::tempdir;
    #[test]
    fn rp05_native_page_limit_guards_growth_even_without_a_known_large_text_field() {
        private_volume!();
        let volume = tempdir().unwrap();
        let own = crate::test_volume::private_dir_in(volume.path());
        let peer = crate::test_volume::private_dir_in(volume.path());
        let root = own.path();
        let c = storage::connect(&root.join("candidate.sqlite3"), true, false).unwrap();
        c.execute_batch("PRAGMA journal_mode=DELETE;CREATE TABLE growth(data BLOB);")
            .unwrap();
        let prior = FAULT.replace("replay-capacity");
        drop(storage::admit(peer.path(), 32 << 20, 1).unwrap());
        let mut lease = storage::replay(root).unwrap();
        let space = ReplaySpace::admit(root, &c, &mut lease).unwrap();
        assert!(space.maximum < 5 << 20);
        let denied = c
            .execute("INSERT INTO growth VALUES(zeroblob(?1))", [5 << 20])
            .unwrap_err();
        assert_eq!(
            denied.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DiskFull)
        );
        assert_eq!(
            c.query_row("SELECT count(*) FROM growth", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        drop(lease);
        assert_eq!(storage::reservations(root).unwrap(), (0, 32 << 20));
        storage::protect(peer.path(), 1).unwrap().published(0);
        FAULT.set(prior);
    }
    #[test]
    fn j1_fixed_format_rejects_bad_frames() {
        private_volume!();
        let bytes = frame(1, &300u32).unwrap();
        let hex = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(
            hex,
            "52444a0001000000010102000000ac02fe07b0cce41e495d449a978fa5ec256b69d5ce6c1ce55e042430e3c625a20934"
        );
        assert_eq!(unpack::<u32>(&bytes, 1).unwrap(), (300, &[][..]));
        for i in 0..bytes.len() {
            let mut damaged = bytes.clone();
            damaged[i] ^= 0x80;
            assert!(unpack::<u32>(&damaged, 1).is_err());
            assert!(unpack::<u32>(&bytes[..i], 1).is_err());
        }
        assert!(increment(i64::MAX).is_err());
        let d = tempdir().unwrap();
        let s = Profile::initialize(d.path()).unwrap().0;
        s.set_cursor(&AccountId::new("one"), "sensitive-cursor")
            .unwrap();
        let p: Installation = storage::read(&d.path().join("installation.json")).unwrap();
        let at = p.journal.unwrap().cut;
        assert!(read(d.path(), "foreign", &at, 1).is_err());
        assert!(read(d.path(), &p.id, &at, 2).is_err());
        let bytes = read_bytes(&at.path(d.path()).unwrap()).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("sensitive-cursor"));
        let mut wrong = at.clone();
        wrong.anchor[0] ^= 1;
        assert!(read(d.path(), &p.id, &wrong, 1).is_err());
        wrong.epoch = "123".into();
        assert!(read(d.path(), &p.id, &wrong, 1).is_err());
    }
    #[test]
    fn j3_snapshot_and_writer_serialize_at_cut() {
        private_volume!();
        // These fixtures remove or replace distinct physical files.
        FAULT.set("rotate");
        for step in ["snapshot", "manifest", "journal-floor", "journal-retired"] {
            let d = tempfile::Builder::new()
                .prefix("rd-worker-")
                .tempdir()
                .unwrap();
            let root = d.path();
            let s = Profile::initialize(root).unwrap().0;
            let first = profile::now().unwrap();
            for day in 1..=9 {
                s.set_cursor(&AccountId::new("one"), &day.to_string())
                    .unwrap();
                backup::due(
                    &s.connection.lock().unwrap(),
                    root,
                    &s.lease.owner,
                    first + day * 86400,
                )
                .unwrap();
            }
            drop(s);
            crate::checks::kill_at(root, step);
            for _ in 0..2 {
                let s = Profile::open(root).unwrap().0;
                s.check_dispatch().unwrap();
                let p: Installation = storage::read(&root.join("installation.json")).unwrap();
                for m in backup::snapshots(root, &["daily", "hourly", "manual"]).unwrap() {
                    let (meta, _) = backup::verified(&m, Kind::State, &p.id).unwrap();
                    verify_chain(root, &p, &meta.cut.unwrap().0, |_| Ok(())).unwrap();
                }
            }
        }
        let d = tempdir().unwrap();
        let root = d.path();
        let s = Profile::initialize(root).unwrap().0;
        let other = Profile::open(root).unwrap().0;
        let guard = storage::lock(&root.join("locks/authority")).unwrap();
        guard.try_lock().unwrap();
        assert!(s.create_backup().is_err());
        let owner = AccountId::new("one");
        assert!(other.set_cursor(&owner, "uncommitted").is_err());
        drop(guard);
        other.set_cursor(&owner, "before").unwrap();
        s.create_backup().unwrap();
        let at = cut(&s.connection.lock().unwrap()).unwrap();
        other.set_cursor(&owner, "after").unwrap();
        let path = backup::snapshots(root, &["manual"]).unwrap().pop().unwrap();
        let (m, c) = backup::verified(&path, Kind::State, &s.lease.owner).unwrap();
        assert_eq!(m.cut.unwrap().0, at);
        assert_eq!(cut(&c).unwrap(), at);
        assert_eq!(status(root).unwrap().position, at.position + 2);
    }
    #[test]
    fn j4_manual_anchor_pins_then_releases_old_prefix() {
        private_volume!();
        // These fixtures remove or replace distinct physical files.
        FAULT.set("rotate");
        let d = tempdir().unwrap();
        let root = d.path();
        let s = Profile::initialize(root).unwrap().0;
        assert!(fs::read_dir(root.join("journal")).unwrap().next().is_none());
        s.create_backup().unwrap();
        let first = profile::now().unwrap();
        let db = storage::connect(&root.join(Kind::Stream.file()), false, true).unwrap();
        backup::capture(&db, root, Kind::Stream, &s.lease.owner, "pre-migration").unwrap();
        drop(db);
        let mut head = None;
        for day in 1..=9 {
            s.set_cursor(&AccountId::new("one"), &day.to_string())
                .unwrap();
            let c = s.connection.lock().unwrap();
            if day == 1 {
                head = Some(cut(&c).unwrap().path(root).unwrap());
            }
            backup::due(&c, root, &s.lease.owner, first + day * 86400).unwrap();
        }
        let c = s.connection.lock().unwrap();
        retire(root, &c).unwrap();
        let path = head.unwrap();
        assert!(path.exists());
        let manual = root.join("backups/manual");
        let manifest = backup::snapshots(root, &["manual"]).unwrap().pop().unwrap();
        let hidden = root.join("delayed-manifest");
        fs::rename(&manifest, &hidden).unwrap();
        assert!(
            crate::protection::inspect(root, Some(&c))
                .unwrap()
                .incomplete
        );
        retire(root, &c).unwrap();
        assert!(path.exists());
        fs::rename(&hidden, &manifest).unwrap();
        assert!(
            !crate::protection::inspect(root, Some(&c))
                .unwrap()
                .incomplete
        );
        let (meta, _) = backup::verified(&manifest, Kind::State, &s.lease.owner).unwrap();
        let record: Installation = storage::read(&root.join("installation.json")).unwrap();
        verify_chain(root, &record, &meta.cut.unwrap().0, |_| Ok(())).unwrap();
        fs::rename(&manual, root.join("held-for-test")).unwrap();
        retire(root, &c).unwrap();
        assert!(!path.exists());
        assert!(!path.parent().unwrap().exists());
        assert!(status(root).unwrap().first > 0);
        let old = storage::read::<Installation>(&root.join("installation.json"))
            .unwrap()
            .journal
            .unwrap()
            .floor;
        assert!(old.path(root).unwrap().exists());
        let installed: Installation = storage::read(&root.join("installation.json")).unwrap();
        let mut usage = crate::protection::inspect(root, Some(&c)).unwrap();
        assert_eq!(retained_size(root, &installed).unwrap(), usage.journal);
        usage.backups = (1 << 30) + 1;
        crate::protection::assess(root, &mut usage, false).unwrap();
        assert!(usage.investigate && !usage.abnormal);
        usage.journal += 1;
        crate::protection::assess(root, &mut usage, false).unwrap();
        assert!(usage.abnormal);
        drop(c);
        s.set_cursor(&AccountId::new("one"), "day ten").unwrap();
        let c = s.connection.lock().unwrap();
        backup::due(&c, root, &s.lease.owner, first + 10 * 86400).unwrap();
        retire(root, &c).unwrap();
        assert!(status(root).unwrap().first > old.position);
        assert!(!old.path(root).unwrap().exists());
        assert!(!old.path(root).unwrap().parent().unwrap().exists());
        for entry in fs::read_dir(root.join("journal")).unwrap() {
            let item = entry.unwrap();
            if item.file_type().unwrap().is_dir() {
                assert!(fs::read_dir(item.path()).unwrap().next().is_some());
            }
        }
        for f in backup::snapshots(root, &["daily", "hourly"]).unwrap() {
            let (m, _) = backup::verified(&f, Kind::State, &s.lease.owner).unwrap();
            let p: Installation = storage::read(&root.join("installation.json")).unwrap();
            verify_chain(root, &p, &m.cut.unwrap().0, |_| Ok(())).unwrap();
        }
    }
    #[test]
    fn j5_short_write_or_lost_flush_never_authorizes_dispatch() {
        private_volume!();
        let tmp = tempdir().unwrap();
        let state = Profile::initialize(tmp.path()).unwrap().0;
        let mut b = storage::read::<Installation>(&tmp.path().join("installation.json"))
            .unwrap()
            .journal
            .unwrap();
        b.bytes = (1 << 30) - 100;
        assert!(room(&b, 101, 0, 0).is_err());
        assert!(room(&b, 100, 2, 2).is_err());
        assert!(room(&b, 100, 0, 0).is_ok());
        b.bytes = 0;
        b.cut.position = 2 * (WINDOW as i64 - 1);
        assert!(room(&b, 100, 2, 2).is_err());
        assert!(room(&b, 100, 0, 0).is_ok());
        use revolution_drive_application::ports::{Intent, Journal};
        let owner = AccountId::new("one");
        let intent = || {
            let mut intent = Intent::provider(
                &owner,
                "stream-create",
                None,
                Some(&crate::DriveItemId::new("parent")),
                "revision",
            );
            intent.revision = "4:1".into();
            intent.stage = Some("stage".into());
            intent.digest = Some("digest".into());
            intent
        };
        FAULT.set("last-slot");
        assert!(state.enqueue(intent()).is_err());
        assert!(state.pending(&owner).unwrap().is_empty());
        FAULT.set("ten-slots");
        assert!(state.enqueue(intent()).is_err());
        assert!(state.pending(&owner).unwrap().is_empty());
        FAULT.set("eleven-slots");
        let op = state.enqueue(intent()).unwrap();
        let op = state
            .bind(&op, &crate::DriveItemId::new("receipt"))
            .unwrap();
        assert!(
            state
                .set_cursor(&AccountId::new("other"), "competing")
                .is_err()
        );
        state.dispatch(&op).unwrap();
        state
            .confirm(&op, &crate::DriveItemId::new("receipt"), &[])
            .unwrap();
        assert!(state.pending(&owner).unwrap().is_empty());
        FAULT.set("");
        drop(state);
        for fault in ["write", "flush", "seal"] {
            let d = tempdir().unwrap();
            let root = d.path();
            let s = Profile::initialize(root).unwrap().0;
            let owner = AccountId::new("one");
            FAULT.set(fault);
            let result = s.set_cursor(&owner, "committed");
            FAULT.set("");
            assert!(result.is_err());
            assert!(s.check_dispatch().is_err());
            drop(s);
            let s = Profile::open(root).unwrap().0;
            assert_eq!(s.cursor(&owner).unwrap().is_some(), fault == "seal");
            s.set_cursor(&owner, "verified").unwrap();
            s.check_dispatch().unwrap();
            assert!(status(root).is_ok());
        }
    }
    #[test]
    fn up16_failed_binding_never_opens_a_transport_or_substitutes_an_id() {
        private_volume!();
        use revolution_drive_application::ports::{Intent, Journal};
        let owner = AccountId::new("one");
        let parent = crate::DriveItemId::new("parent");
        let assigned = crate::DriveItemId::new("assigned");
        for fault in ["write", "flush", "seal"] {
            let tmp = tempdir().unwrap();
            let root = tmp.path();
            let s = Profile::initialize(root).unwrap().0;
            let mut intent = Intent::provider(&owner, "stream-create", None, Some(&parent), "one");
            intent.revision = "4:1".into();
            intent.stage = Some("stage".into());
            intent.digest = Some("digest".into());
            let op = s.enqueue(intent).unwrap();
            FAULT.set(fault);
            let result = s.bind(&op, &assigned);
            FAULT.set("");
            assert!(result.is_err());
            assert!(s.check_dispatch().is_err());
            drop(s);
            let state = Profile::open(root).unwrap().0;
            let queued = state.uploads().unwrap().remove(0);
            assert_eq!(queued.operation.id, op.id);
            assert_eq!(queued.operation.intent, op.intent);
            assert_eq!((queued.probes, queued.writes), (0, 0));
            assert_eq!(
                queued.operation.planned.as_ref(),
                (fault == "seal").then_some(&assigned)
            );
            let bound = if fault == "seal" {
                queued.operation
            } else {
                state.bind(&op, &assigned).unwrap()
            };
            assert!(
                state
                    .bind(&bound, &crate::DriveItemId::new("substitute"))
                    .is_err()
            );
            assert!(
                state
                    .bind(&op, &crate::DriveItemId::new("substitute"))
                    .is_err()
            );
            state.dispatch(&bound).unwrap();
            assert_eq!(state.uploads().unwrap()[0].writes, 1);
        }
    }
    #[test]
    fn j6_pre_journal_cut_is_never_invented() {
        private_volume!();
        let d = tempfile::Builder::new()
            .prefix("rd-worker-")
            .tempdir()
            .unwrap();
        let root = d.path();
        let s = Profile::initialize(root).unwrap().0;
        let owner = s.lease.owner.clone();
        let path = root.join("installation.json");
        let mut p: Installation = storage::read(&path).unwrap();
        p.journal = None;
        storage::json(&path, &p, true).unwrap();
        s.with(|c| c.execute_batch("DROP TABLE journal_cut; PRAGMA user_version=3;"))
            .unwrap();
        drop(s);
        crate::checks::kill_at(root, "journal-origin");
        let s = Profile::open(root).unwrap().0;
        let expected = cut(&s.connection.lock().unwrap()).unwrap();
        assert!(
            backup::snapshots(root, &["hourly"])
                .unwrap()
                .into_iter()
                .any(|path| backup::verified(&path, Kind::State, &owner)
                    .unwrap()
                    .0
                    .cut
                    .is_some_and(|(at, _)| at == expected))
        );
        let saved = backup::snapshots(root, &["pre-migration"])
            .unwrap()
            .pop()
            .unwrap();
        let (m, _) = backup::verified(&saved, Kind::State, &owner).unwrap();
        assert!(m.cut.is_none() && m.schema == 3);
        assert_eq!(status(root).unwrap().position, 0);
        assert!(
            storage::read::<Installation>(&path)
                .unwrap()
                .journal
                .is_some()
        );
        s.set_cursor(&AccountId::new("one"), "after").unwrap();
        drop(s);
        for class in ["daily", "hourly"] {
            fs::rename(root.join("backups").join(class), root.join(class)).unwrap()
        }
        fs::remove_file(root.join("state.sqlite3")).unwrap();
        assert!(Profile::open(root).is_err());
        let inc = crate::recovery::Incident::status(root).unwrap().unwrap();
        assert!(!inc.needs_setup());
        assert!(inc.restored_commits.is_none());
        assert!(crate::recovery::Incident::redetect(root).is_ok());
    }
    #[test]
    fn j7_gaps_torn_frames_and_marker_rollback_are_not_polls() {
        private_volume!();
        // These fixtures remove or replace distinct physical files.
        FAULT.set("rotate");
        // Two clients remain open while the interior disappears. A
        // maintenance pass with a pinned floor must still detect the gap.
        {
            use revolution_drive_application::ports::{Intent, Journal};
            let tmp = tempdir().unwrap();
            let root = tmp.path();
            let first = Profile::initialize(root).unwrap().0;
            let owner = AccountId::new("one");
            first.set_cursor(&owner, "before").unwrap();
            let interior = cut(&first.connection.lock().unwrap())
                .unwrap()
                .path(root)
                .unwrap();
            let op = first
                .enqueue(Intent::provider(
                    &owner,
                    "stream-create",
                    None,
                    Some(&crate::DriveItemId::new("docs")),
                    "file",
                ))
                .unwrap();
            let second = Profile::open(root).unwrap().0;
            let held = root.join("held");
            fs::rename(&interior, &held).unwrap();
            assert!(first.check_dispatch().is_err());
            assert!(second.dispatch(&op).is_err());
            assert_eq!(first.pending(&owner).unwrap()[0].attempts, 0);
            assert!(Profile::open(root).is_err());
            assert!(first.maintain().is_err());
            assert!(root.join("maintenance.json").is_file());
            fs::rename(&held, &interior).unwrap();
            assert!(second.check_dispatch().is_err());
            drop((first, second));
            let reopened = Profile::open(root).unwrap().0;
            reopened.check_dispatch().unwrap();
            assert_eq!(reopened.pending(&owner).unwrap()[0].attempts, 0);
        }
        // A healthy live database with a damaged tail still permits a
        // deliberate selection in Diagnostics. Never offer reconfiguration.
        for missing_row in [false, true] {
            let tmp = tempdir().unwrap();
            let root = tmp.path();
            let state = Profile::initialize(root).unwrap().0;
            state.set_cursor(&AccountId::new("one"), "first").unwrap();
            state.create_backup().unwrap();
            let path = cut(&state.connection.lock().unwrap())
                .unwrap()
                .path(root)
                .unwrap();
            drop(state);
            if missing_row {
                storage::connect(&root.join("state.sqlite3"), false, false)
                    .unwrap()
                    .execute("DELETE FROM journal_cut", [])
                    .unwrap();
            } else {
                fs::remove_file(path).unwrap();
            }
            assert!(Profile::open(root).is_err());
            let image = crate::recovery::health(root)
                .unwrap()
                .backups
                .into_iter()
                .find(|b| b.class == "manual")
                .unwrap();
            crate::recovery::choose(root, &image.id).unwrap();
            let incident = crate::recovery::Incident::status(root).unwrap().unwrap();
            assert!(!incident.needs_setup() && !incident.missing);
            assert_eq!(incident.restored_commits, Some(0));
            let mut inv = crate::checks::empty();
            inv.accounts.insert("one".into());
            let mut review = crate::recovery::compare(root, inv.clone()).unwrap();
            review.acknowledge();
            review.approve(root, inv).unwrap();
            Profile::open(root).unwrap().0.check_dispatch().unwrap();
        }
        // A newer verified image covers the lost prefix. Do not waive
        // evidence for any transaction after the image.
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let s = Profile::initialize(root).unwrap().0;
        s.set_cursor(&AccountId::new("one"), "first").unwrap();
        let file = cut(&s.connection.lock().unwrap())
            .unwrap()
            .path(root)
            .unwrap();
        s.create_backup().unwrap();
        let manual = root.join("backups/manual");
        let held = root.join("detached");
        fs::rename(&manual, &held).unwrap();
        s.set_cursor(&AccountId::new("one"), "second").unwrap();
        drop(s);
        fs::remove_file(file).unwrap();
        fs::remove_file(root.join("state.sqlite3")).unwrap();
        assert!(Profile::open(root).is_err());
        assert!(
            crate::recovery::Incident::status(root)
                .unwrap()
                .unwrap()
                .restored_commits
                .is_none()
        );
        let first = crate::recovery::Incident::status(root).unwrap().unwrap();
        assert_eq!(first.unverified, Some((1, 2)));
        let mut old = crate::recovery::compare(root, crate::checks::empty()).unwrap();
        old.acknowledge();
        assert!(!old.ready());
        fs::rename(&held, &manual).unwrap();
        crate::recovery::Incident::redetect(root).unwrap();
        assert!(old.approve(root, crate::checks::empty()).is_err());
        assert_eq!(
            crate::recovery::Incident::status(root)
                .unwrap()
                .unwrap()
                .unverified,
            None
        );
        let mut r = crate::recovery::compare(root, crate::checks::empty()).unwrap();
        assert_eq!(r.details().0.restored_commits, Some(1));
        r.acknowledge();
        assert!(!r.ready());
        let mut inputs = crate::checks::empty();
        inputs.accounts.insert("one".into());
        let mut r = crate::recovery::compare(root, inputs.clone()).unwrap();
        r.acknowledge();
        r.approve(root, inputs).unwrap();
        Profile::open(root).unwrap().0.check_dispatch().unwrap();

        // A rolled-back marker can conceal a newer claimed send even
        // when SQLite is lost and the last surviving snapshot matches.
        {
            use revolution_drive_application::ports::{Intent, Journal};
            let tmp = tempdir().unwrap();
            let root = tmp.path();
            let s = Profile::initialize(root).unwrap().0;
            let owner = AccountId::new("one");
            s.set_cursor(&owner, "prior").unwrap();
            s.create_backup().unwrap();
            let path = root.join("installation.json");
            let prior = fs::read(&path).unwrap();
            let op = s
                .enqueue(Intent::provider(
                    &owner,
                    "stream-create",
                    None,
                    Some(&crate::DriveItemId::new("docs")),
                    "revision",
                ))
                .unwrap();
            s.dispatch(&op).unwrap();
            drop(s);
            fs::write(&path, prior).unwrap();
            fs::remove_file(root.join("state.sqlite3")).unwrap();
            assert!(Profile::open(root).is_err());
            let mut inv = crate::checks::empty();
            inv.accounts.insert("one".into());
            let mut review = crate::recovery::compare(root, inv.clone()).unwrap();
            assert!(
                review
                    .rows()
                    .iter()
                    .any(|r| r.reason == Some("review-generation"))
            );
            review.acknowledge();
            assert!(!review.ready());
            assert!(review.approve(root, inv).is_err());
        }
        for fault in 0..6 {
            let d = tempdir().unwrap();
            let root = d.path();
            let s = Profile::initialize(root).unwrap().0;
            let owner = AccountId::new("one");
            s.set_cursor(&owner, "before").unwrap();
            let first = cut(&s.connection.lock().unwrap())
                .unwrap()
                .path(root)
                .unwrap();
            let marker = root.join("installation.json");
            let previous = fs::read(&marker).unwrap();
            s.set_cursor(&owner, "after").unwrap();
            let second = cut(&s.connection.lock().unwrap())
                .unwrap()
                .path(root)
                .unwrap();
            drop(s);
            let bytes = fs::read(&second).unwrap();
            match fault {
                0 => fs::remove_file(&first).unwrap(),
                1 => fs::remove_file(&second).unwrap(),
                2 => fs::write(&second, &bytes[..bytes.len() - 1]).unwrap(),
                3 => fs::write(&second, &bytes[..14]).unwrap(),
                4 => fs::write(&second, fs::read(&first).unwrap()).unwrap(),
                _ => fs::write(&marker, previous).unwrap(),
            }
            assert!(Profile::open(root).is_err());
            fs::remove_file(root.join("state.sqlite3")).unwrap();
            assert!(Profile::open(root).is_err());
            let inc = crate::recovery::Incident::status(root).unwrap().unwrap();
            assert!(inc.restored_commits.is_none());
            assert!(!inc.needs_setup());
            for _ in 0..2 {
                assert!(crate::recovery::Incident::redetect(root).is_ok());
                assert_eq!(
                    fs::read_dir(root.join("recovery/damaged")).unwrap().count(),
                    1
                );
            }
        }
    }
}
