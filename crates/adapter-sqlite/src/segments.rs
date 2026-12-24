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
    fn path(&self, root: &Path) -> Result<PathBuf> {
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
    if kind != Kind::State || schema::version(c)? < 4 {
        return Ok(None);
    }
    let mut hash = Sha256::new();
    let mut stmt=c.prepare("SELECT o.operation_id, o.phase, o.stage, o.attempts, o.retry_at, b.rounds, b.last_at FROM operations o LEFT JOIN upload_budget b USING(operation_id) WHERE phase NOT IN ('confirmed','preserved') ORDER BY o.operation_id")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        for i in 0..7 {
            hash.update(format!("{:?}\0", row.get_ref(i)?));
        }
    }
    Ok(Some((cut(c)?, format!("{:x}", hash.finalize()))))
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
        .take((MAX + 1025) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX + 1024 {
        return Err("journal.limit".into());
    }
    Ok(bytes)
}
fn read(root: &Path, owner: &str, end: &Cut, generation: i64) -> Result<Prepare> {
    let bytes = read_bytes(&end.path(root)?)?;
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
thread_local! { static FAULT:std::cell::Cell<&'static str>=const {std::cell::Cell::new("")}; }
fn write_segment(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = storage::directory(path.parent().ok_or("journal.path")?, true)?;
    let mut f = storage::fresh(path)?;
    #[cfg(test)]
    if FAULT.get() == "write" {
        f.write_all(&bytes[..bytes.len() / 2])?;
        return Err(std::io::Error::from(std::io::ErrorKind::WriteZero).into());
    }
    f.write_all(bytes)?;
    #[cfg(test)]
    if FAULT.get() == "flush" {
        return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
    }
    boundary("journal-append");
    f.sync_all()?;
    dir.sync_all()?;
    Ok(())
}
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
    if p.journal.is_none() && !dir.try_exists()? {
        return Ok(());
    }
    storage::directory(&dir, false)?;
    let head = p.journal.as_ref().map_or(0, |b| b.cut.position);
    let mut budget = 4 * WINDOW;
    for epoch in fs::read_dir(&dir)? {
        budget = budget.checked_sub(1).ok_or("journal.limit")?;
        let epoch = epoch?.path();
        storage::directory(&epoch, false)?;
        for entry in fs::read_dir(&epoch)? {
            budget = budget.checked_sub(1).ok_or("journal.limit")?;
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
fn chain_size(root: &Path, chain: &[(Cut, i64)], floor: &Cut) -> Result<u64> {
    chain
        .iter()
        .take_while(|(at, _)| at.position > floor.position)
        .try_fold(0u64, |size, (at, _)| {
            size.checked_add(at.path(root)?.symlink_metadata()?.len())
                .ok_or_else(|| "journal.limit".into())
        })
}
// Reserve the outstanding claim/result pairs from enqueue. Allow for a
// crash transition and keep a full-size completion lane for each in-flight
// claim and at least one queued attempt. Recompute under the writer barrier.
fn remaining(c: &Connection) -> Result<(u64, u64)> {
    let (steps, inflight, waiting): (i64, i64, bool) = c.query_row(
        "SELECT coalesce(sum(CASE WHEN b.rounds IS NULL THEN
             CASE phase WHEN 'queued' THEN 3 WHEN 'retry' THEN 3 WHEN 'sending' THEN 2 ELSE 1 END
          ELSE 2*(4-b.rounds)+1+(phase='sending') END),0),
          coalesce(sum(CASE phase WHEN 'sending' THEN 2 WHEN 'uncertain' THEN 1 ELSE 0 END),0),
          coalesce(max(phase IN ('queued','retry')),0)
          FROM operations LEFT JOIN upload_budget b USING(operation_id)
          WHERE phase IN ('queued','retry','sending','uncertain')",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let frames = u64::try_from(inflight)?.max(if waiting { 2 } else { 0 });
    Ok((u64::try_from(steps)?, frames))
}

fn room(b: &Book, len: u64, reserve: u64, frames: u64) -> Result<u64> {
    let slots = u64::try_from(
        b.cut
            .position
            .checked_sub(b.floor.position)
            .ok_or("journal.limit")?,
    )? / 2;
    let extra = frames
        .checked_mul((MAX + 1024) as u64)
        .and_then(|bytes| bytes.checked_add(reserve.checked_mul(256 << 10)?))
        .ok_or("journal.limit")?;
    let window = WINDOW as u64;
    #[cfg(test)]
    let window = match FAULT.get() {
        "last-slot" => 1,
        "ten-slots" => 10,
        _ => window,
    };
    if slots
        .checked_add(1)
        .and_then(|v| v.checked_add(reserve))
        .is_none_or(|v| v > window)
        || b.bytes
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
        || p.committing.is_some()
        || cut(c)? != b.cut
        || schema::generation(c)? != p.generation
    {
        return Err("journal.boundary".into());
    }
    if b.cut.position > 0 {
        read(root, &p.id, &b.cut, p.generation)?;
    }
    Ok(())
}
/// Audit the retained interval even if no floor will move. An ordinary
/// SQLite read only checks the immediate cut. Effects need the full proof.
pub(super) fn audit(root: &Path) -> Result<()> {
    let p: Installation = storage::read(&root.join("installation.json"))?;
    tail(root, &p)?;
    let b = p.journal.as_ref().ok_or("journal.required")?;
    verify_chain(root, &p, &b.floor, |_| Ok(()))?;
    Ok(())
}
pub(super) fn start(c: &Connection, root: &Path, p: &mut Installation) -> Result<()> {
    let marker = root.join("installation.json");
    let here = cut(c)?;
    if p.journal.is_none() {
        if here.position != 0 || p.committing.is_some() || p.generation != schema::generation(c)? {
            return Err("journal.origin".into());
        }
        storage::directory(&root.join("journal").join(&here.epoch), true)?;
        p.journal = Some(Book {
            cut: here.clone(),
            floor: here.clone(),
            bytes: 0,
            pending: None,
            rotate: false,
        });
        storage::json(&marker, p, true)?;
    }
    let b = p.journal.as_mut().unwrap();
    if let Some(next) = b.pending.take() {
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
    tail(root, p)?;
    verify_chain(root, p, &p.journal.as_ref().unwrap().floor, |_| Ok(()))?;
    Ok(())
}
pub(super) fn commit(
    tx: Transaction<'_>,
    root: &Path,
    p: &mut Installation,
    technical: bool,
    branch: Option<&str>,
) -> Result<()> {
    let activation = branch.is_some();
    let marker = root.join("installation.json");
    let changes = take_delta(&tx)?;
    if changes.is_empty() && !activation {
        tx.commit()?;
        return Ok(());
    }
    schema::record_occupancy(&tx)?;
    let current = cut(&tx)?;
    if activation && p.journal.is_none() && current.position == 0 {
        p.journal = Some(Book {
            cut: current.clone(),
            pending: None,
            rotate: true,
            floor: current.clone(),
            bytes: 0,
        });
    }
    if !activation {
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
    if b.cut
        .position
        .checked_sub(b.floor.position)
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
    let (body, seal, end) = prep.encode()?;
    let path = end.path(root)?;
    let len = u64::try_from(body.len() + seal.len())?;
    // One segment to persist an uncertain outcome after a crash and a
    // second to reconcile it. Keep these slots free across all writers.
    let (reserve, frames) = remaining(&tx)?;
    let extra = room(b, len, reserve, frames)?;
    storage::reserve(root, 2 * len + (2 << 20) + extra)?;
    storage::directory(path.parent().unwrap(), true)?;
    tx.execute("UPDATE identity SET generation=?1", [next])?;
    end.save(&tx)?;
    p.committing = Some(next);
    p.journal.as_mut().unwrap().pending = Some(end.clone());
    // An activation is a private, unreachable branch until recovery.json
    // advances to activating. It cannot change the active writer's record.
    if let Some(incident) = branch {
        storage::json(&path.with_extension("branch"), &(incident, &end), false)?;
    } else {
        storage::json(&marker, p, true)?;
    }
    boundary("journal-reserved");
    write_segment(&path.with_extension("prepare"), &body)?;
    boundary("journal-flushed");
    storage::reserve(root, len + (1 << 20) + extra)?;
    tx.commit()?;
    boundary("commit");
    seal_segment(&path, &body, &seal)?;
    read(root, &p.id, &end, next)?;
    p.committing = None;
    p.generation = next;
    let b = p.journal.as_mut().unwrap();
    b.bytes = b.bytes.checked_add(len).ok_or("journal.limit")?;
    b.cut = end;
    b.pending = None;
    b.rotate = false;
    if !activation {
        storage::json(&marker, p, true)?;
    }
    boundary("journal-marker");
    clean_prepare(&path, &body)?;
    Ok(())
}
fn verify_chain(
    root: &Path,
    p: &Installation,
    base: &Cut,
    mut visit: impl FnMut(&Prepare) -> Result<()>,
) -> Result<Vec<(Cut, i64)>> {
    let book = p.journal.as_ref().ok_or("journal.legacy")?;
    if book.pending.is_some() || p.committing.is_some() {
        return Err("journal.pending".into());
    }
    let mut at = book.cut.clone();
    let mut generation = p.generation;
    let mut chain = Vec::new();
    let mut scanned = 0u64;
    while &at != base {
        if at.position <= base.position || chain.len() >= WINDOW {
            return Err("journal.interval".into());
        }
        scanned = scanned
            .checked_add(at.path(root)?.symlink_metadata()?.len())
            .ok_or("journal.limit")?;
        if scanned > 1 << 30 {
            return Err("journal.limit".into());
        }
        let prep = read(root, &p.id, &at, generation)?;
        visit(&prep)?;
        chain.push((at, generation));
        at = prep.prior;
        generation = generation.checked_sub(1).ok_or("journal.generation")?;
    }
    if base == &book.floor && scanned != book.bytes {
        return Err("journal.size".into());
    }
    Ok(chain)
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
                || b.cut.position != 0
                || b.cut != b.floor
                || b.cut.technical_generation != 0
                || b.cut.sync_generation != 0
            {
                return Err("journal.legacy".into());
            }
            b.cut.save(c)?;
        }
        return Ok(0);
    }
    let base = cut(c)?;
    let chain = verify_chain(root, p, &base, |_| Ok(()))?;
    if schema::generation(c)?.checked_add(i64::try_from(chain.len())?) != Some(p.generation) {
        return Err("journal.range".into());
    }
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
    for (end, n) in chain.iter().rev() {
        let prep = read(root, &p.id, end, *n)?;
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
        apply(&tx, &prep.changes)?;
    }
    let head = &p.journal.as_ref().unwrap().cut;
    head.save(&tx)?;
    tx.execute("UPDATE identity SET generation=?1", [p.generation])?;
    schema::record_occupancy(&tx)?;
    schema::validate(&tx, Kind::State, &p.id)?;
    tx.commit()?;
    Ok(chain.len())
}
pub(super) fn continuation(root: &Path, p: &mut Installation, source: Option<&Cut>) -> Result<()> {
    if let (Some(b), Some(at)) = (&p.journal, source)
        && verify_chain(root, p, &b.floor, |_| Ok(())).is_err()
    {
        let chain = verify_chain(root, p, at, |_| Ok(()))?;
        let b = p.journal.as_mut().unwrap();
        b.bytes = chain_size(root, &chain, at)?;
        b.floor = at.clone();
    }
    Ok(())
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
                && verify_chain(root, p, source.unwrap_or(&b.floor), |_| Ok(())).is_ok()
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
        || c.prepare("SELECT 1 FROM operations WHERE phase NOT IN ('confirmed','preserved')")?
            .exists([])?
    {
        return Ok(());
    }
    let b = p.journal.as_ref().unwrap();
    let mut limit = b.cut.clone();
    let classes = [
        "hourly",
        "daily",
        "manual",
        "pre-migration",
        "pre-recovery",
        "epoch",
    ];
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
    for manifest in backup::snapshots(root, &classes)? {
        let Ok((m, db)) = backup::verified(&manifest, Kind::State, &p.id) else {
            if backup::verified(&manifest, Kind::Stream, &p.id).is_ok() {
                continue;
            }
            return Ok(());
        };
        if let Some((at, _)) = m.cut {
            if db
                .prepare("SELECT 1 FROM operations WHERE phase NOT IN ('confirmed','preserved')")?
                .exists([])?
            {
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
    let mut chain = verify_chain(root, &p, &b.floor, |_| Ok(()))?;
    // The chain stops just above its trusted floor. Retire that previous
    // anchor file too when it exists and is still verifiable.
    if b.floor.position > 0 && storage::inspect(&b.floor.path(root)?)? {
        let generation = p
            .generation
            .checked_sub(i64::try_from(chain.len())?)
            .ok_or("journal.generation")?;
        if read(root, &p.id, &b.floor, generation).is_ok() {
            chain.push((b.floor.clone(), generation));
        }
    }
    if !chain.iter().any(|(at, _)| at == &limit) {
        return Err("journal.retention".into());
    }
    let b = p.journal.as_mut().unwrap();
    b.bytes = chain_size(root, &chain, &limit)?;
    b.floor = limit.clone();
    storage::json(&path, &p, true)?;
    boundary("journal-floor");
    for (at, n) in chain
        .into_iter()
        .rev()
        .take_while(|(at, _)| at.position < limit.position)
    {
        read(root, &p.id, &at, n)?;
        let name = at.path(root)?;
        fs::remove_file(&name)?;
        boundary("journal-retired");
        storage::directory(name.parent().unwrap(), false)?.sync_all()?;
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
        ..Status::default()
    };
    tail(root, &p)?;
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
    let journal = root.join("journal");
    storage::directory(&journal, false)?;
    let mut files = 0usize;
    for epoch in fs::read_dir(journal)? {
        let path = epoch?.path();
        storage::directory(&path, false)?;
        for entry in fs::read_dir(path)? {
            let item = entry?.path();
            files += 1;
            if files > WINDOW * 4 || !storage::inspect(&item)? {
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
    fn j1_fixed_format_rejects_bad_frames() {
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
        let d = tempdir().unwrap();
        let root = d.path();
        let s = Profile::initialize(root).unwrap().0;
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
        fs::rename(&manual, root.join("held-for-test")).unwrap();
        retire(root, &c).unwrap();
        assert!(!path.exists());
        assert!(status(root).unwrap().first > 0);
        let old = storage::read::<Installation>(&root.join("installation.json"))
            .unwrap()
            .journal
            .unwrap()
            .floor;
        assert!(old.path(root).unwrap().exists());
        drop(c);
        s.set_cursor(&AccountId::new("one"), "day ten").unwrap();
        let c = s.connection.lock().unwrap();
        backup::due(&c, root, &s.lease.owner, first + 10 * 86400).unwrap();
        retire(root, &c).unwrap();
        assert!(status(root).unwrap().first > old.position);
        assert!(!old.path(root).unwrap().exists());
        for f in backup::snapshots(root, &["daily", "hourly"]).unwrap() {
            let (m, _) = backup::verified(&f, Kind::State, &s.lease.owner).unwrap();
            let p: Installation = storage::read(&root.join("installation.json")).unwrap();
            verify_chain(root, &p, &m.cut.unwrap().0, |_| Ok(())).unwrap();
        }
    }
    #[test]
    fn j5_short_write_or_lost_flush_never_authorizes_dispatch() {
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
            Intent::provider(
                &owner,
                "stream-create",
                None,
                Some(&crate::DriveItemId::new("parent")),
                "revision",
            )
        };
        FAULT.set("last-slot");
        assert!(state.enqueue(intent()).is_err());
        assert!(state.pending(&owner).unwrap().is_empty());
        FAULT.set("ten-slots");
        let op = state.enqueue(intent()).unwrap();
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
    fn j6_pre_journal_cut_is_never_invented() {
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
        fs::rename(&held, &manual).unwrap();
        crate::recovery::Incident::redetect(root).unwrap();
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
