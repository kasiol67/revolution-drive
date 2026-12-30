//! Independent, installation-scoped discovery and outcome evidence.
//! Authority serializes publication. The clean witness is consumed before
//! evaluation, including when a later ENOSPC prevents recording the alarm.
use crate::{
    SqliteSyncState, journal,
    profile::{self, Installation, Result},
    storage,
};
use revolution_drive_application::{
    mass_changes::{
        Change, Counts, LocalTitle, MIRROR_DELAY, MassFile, MirrorBatch, MirrorTitles,
        PlannedChange, TOTAL_WINDOW, Waiting,
    },
    ports::{DownloadAttempt, DownloadReceipt, Operation, PortError},
};
use revolution_drive_domain::AccountId;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
};

const DIR: &str = "mass-activity";
const READY: &str = "1.json";
const DATA: &str = "1-0.data";
const MAX_RECORD: u64 = 4 << 20;
const MAX_ROWS: usize = 250_000;
const MAX_BYTES: u64 = 512 << 20;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Seal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timeline: Option<Timeline>,
    format: u8,
    origin: String,
    incident: Option<String>,
    pub revision: u64,
    pub first: u64,
    pub at: u64,
    pub accounts: usize,
    pub incoming: bool,
    pub outgoing: bool,
    pub folders: usize,
    rules: [(u8, usize, usize, u64); 5],
    categories: [usize; 6],
    pub incomplete: bool,
    rows: usize,
    bytes: u64,
    digest: String,
}

impl Seal {
    fn new(p: &Installation, now: u64) -> Self {
        let counts = Counts {
            categories: [0; 6],
            by_rule: [0; 5],
        };
        Self {
            timeline: None,
            format: 1,
            origin: p.id.clone(),
            incident: p.incident.clone(),
            revision: u64::from(p.mass_held()),
            first: now,
            at: now,
            accounts: 0,
            incoming: false,
            outgoing: false,
            folders: 0,
            rules: counts
                .rules()
                .map(|r| (r.rule as u8, r.count, r.threshold, r.seconds)),
            categories: counts.categories,
            incomplete: false,
            rows: 0,
            bytes: 0,
            digest: String::new(),
        }
    }
}

fn hash<T: Serialize>(v: &T) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(v)?)))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    complete: bool,
    action: String,
    incoming: bool,
    item: Option<String>,
    local_parent: Option<(u64, u64)>,
    parent: Option<String>,
    from: String,
    to: String,
    source: String,
    target: String,
    name: Option<String>,
}
impl From<&PlannedChange> for Step {
    fn from(p: &PlannedChange) -> Self {
        Self {
            complete: p.complete,
            action: p.action.clone(),
            incoming: p.incoming,
            item: p.item.clone(),
            local_parent: p.local_parent,
            parent: p.parent.clone(),
            from: p.from.clone(),
            to: p.to.clone(),
            source: p.source.clone(),
            target: p.target.clone(),
            name: p.name.clone(),
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Discovery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<[u8; 32]>,
    // False on a 4.2 receipt, which did not have per-version timers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    timed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tick: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    context: bool,
    account: String,
    drive: String,
    plan: String,
    step: Step,
    namespace: String,
    identity: String,
    member: Option<(String, String)>,
    provider: Option<(String, String)>,
    folder: Option<String>,
    fingerprint: String,
    kind: u8,
    at: u64,
}

impl Discovery {
    fn new(account: &AccountId, file: &MassFile, kind: Change, at: u64) -> Result<Self> {
        let step = file
            .plan
            .as_deref()
            .map(Step::from)
            .unwrap_or_else(|| Step {
                complete: false,
                action: "observation".into(),
                incoming: false,
                item: Some(file.identity.clone()),
                local_parent: None,
                parent: None,
                from: String::new(),
                to: String::new(),
                source: String::new(),
                target: String::new(),
                name: None,
            });
        let plan = hash(&(
            account.as_str(),
            file.plan
                .as_ref()
                .and_then(|p| p.origin.as_deref())
                .unwrap_or(&file.drive),
            &step,
            file.plan.as_ref().and_then(|p| p.members),
        ))?;
        Ok(Self {
            version: None,
            timed: false,
            tick: None,
            context: false,
            account: account.to_string(),
            drive: file.drive.clone(),
            plan,
            step,
            namespace: file.namespace.clone(),
            identity: file.identity.clone(),
            member: file.member.clone(),
            provider: file.provider.clone(),
            folder: file.folder.clone(),
            fingerprint: file.tag(account),
            kind: kind as u8,
            at,
        })
    }
    fn dedup(&self) -> Result<String> {
        hash(&(
            &self.plan,
            &self.fingerprint,
            self.kind,
            &self.member,
            &self.provider,
            &self.folder,
        ))
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Outcome {
    Deferred,
    Held,
    InFlight,
    Succeeded,
    Rejected,
    Cancelled,
    Uncertain,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Patch {
    route: Vec<String>,
    root: String,
    base: u64,
    attempt: u32,
    marker_digest: String,
}

/// Only a new, validated SQL transition may advance mapping evidence.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReceiptEffect {
    Replay,
    First,
    Restored,
}

#[derive(Clone, Copy)]
pub(crate) enum Event<'a> {
    Link(&'a std::cell::OnceCell<String>, &'a str, &'a PlannedChange),
    Pending(&'a Operation),
    Phase(&'a Operation, Outcome),
    Result(
        &'a Operation,
        &'a DriveItemId,
        &'a [Mapping],
        Option<&'a LocalMetadata>,
        Option<&'a DriveItem>,
        &'a std::cell::Cell<ReceiptEffect>,
    ),
}
use revolution_drive_application::ports::{LocalMetadata, Mapping};
use revolution_drive_domain::{DriveItem, DriveItemId, ItemKind};

fn version(item: &DriveItem) -> String {
    let content = match &item.kind {
        ItemKind::File { size, md5 } => format!("{size}/{md5:?}"),
        ItemKind::Folder => "folder".into(),
        ItemKind::GoogleDoc { url } => format!("native/{:x}", Sha256::digest(url.as_bytes())),
        _ => "other".into(),
    };
    format!(
        "{:?}/{:?}/{:?}/{content}",
        item.parents, item.name, item.modified
    )
}

/// An attempt is a separate record. Joining by plan key never changes
/// the trigger count and never authorizes another dispatch.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Work {
    id: String,
    attempt: u32,
    account: String,
    drive: String,
    step: Step,
    reserved: Option<String>,
    coordinate: String,
    patch: Option<Patch>,
    at_alarm: Option<Outcome>,
    result_version: Option<String>,
    saved: Vec<(String, Option<String>)>,
    proof: String,
    plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tick: Option<u64>,
    observed: u64,
    outcome: Outcome,
    result: Option<String>,
}
impl Work {
    fn record(
        &mut self,
        id: &DriveItemId,
        mappings: &[Mapping],
        local: Option<&LocalMetadata>,
        provider: Option<&DriveItem>,
    ) {
        self.result = Some(id.to_string());
        self.outcome = Outcome::Succeeded;
        self.saved = mappings
            .iter()
            .map(|m| match m {
                Mapping::Save(item) => (item.id.to_string(), Some(item.revision())),
                Mapping::Remove(id) => (id.to_string(), None),
            })
            .collect();
        self.result_version = provider
            .map(version)
            .or_else(|| {
                self.saved
                    .iter()
                    .rev()
                    .find(|(key, _)| key == id.as_str())
                    .and_then(|(_, v)| v.clone())
            })
            .or_else(|| local.map(|v| format!("{v:?}")));
    }
    fn inherit(&mut self, previous: &Self) -> Result<()> {
        if self.proof != previous.proof
            || self.attempt < previous.attempt
            || previous.reserved.is_some() && self.reserved != previous.reserved
        {
            return Err("mass.mismatch".into());
        }
        if !previous.drive.is_empty() {
            if self
                .patch
                .as_ref()
                .is_some_and(|p| p.root != previous.drive)
            {
                return Err("mass.root".into());
            }
            self.drive.clone_from(&previous.drive);
        }
        self.plan.clone_from(&previous.plan);
        self.observed = previous.observed;
        self.tick = previous.tick;
        Ok(())
    }
    fn new(op: &Operation, at: u64, result: Option<String>) -> Result<Self> {
        let step = Step::from(&PlannedChange::intent(&op.intent));
        let reserved = op.planned.as_ref().map(ToString::to_string);
        let proof = hash(&(&op.id, op.intent.account.as_str(), &op.intent.drive, &step))?;
        Ok(Self {
            id: op.id.clone(),
            attempt: op.attempts,
            account: op.intent.account.to_string(),
            drive: if matches!(
                op.intent.action.as_str(),
                "stream-update" | "stream-move" | "stream-trash" | "stream-replace" | "restore"
            ) {
                op.patch
                    .as_ref()
                    .map(|p| p.root.to_string())
                    .unwrap_or_default()
            } else {
                op.intent.drive.clone()
            },
            step,
            reserved,
            coordinate: op.intent.drive.clone(),
            patch: op.patch.as_ref().map(|p| Patch {
                attempt: p.attempt,
                root: p.root.to_string(),
                route: p.route.iter().map(ToString::to_string).collect(),
                base: p.base,
                marker_digest: format!("{:x}", Sha256::digest(p.marker.as_bytes())),
            }),
            at_alarm: None,
            result_version: None,
            saved: Vec::new(),
            proof,
            plan: None,
            observed: at,
            tick: None,
            outcome: match op.phase.as_str() {
                "sending" => Outcome::InFlight,
                "uncertain" => Outcome::Uncertain,
                "confirmed" => Outcome::Succeeded,
                "preserved" => Outcome::Cancelled,
                "retry" => Outcome::Deferred,
                _ => Outcome::Held,
            },
            result,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct TitleRecord {
    drive: String,
    id: String,
    names: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<revolution_drive_application::mass_changes::PendingContent>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    initial: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    creation_echo: Option<(u64, u64)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    displaced: Option<(u64, String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observed_move: Option<(String, std::path::PathBuf)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mapped_inode: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct LocalTitleRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replacement_age: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    adoption: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ancestors: Vec<(u64, u64, Option<String>)>,
    tag: String,
    selection: String,
    path: String,
    digest: String,
}
#[derive(Serialize, Deserialize)]
enum Row {
    LocalTitles {
        owner: String,
        entries: Vec<LocalTitleRecord>,
    },
    Titles {
        owner: String,
        entries: Vec<TitleRecord>,
    },
    Mirror(Timer),
    Transfer(Box<Transfer>),
    Observed(Discovery),
    Operation(Work),
    Tree {
        plan: String,
        at: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tick: Option<u64>,
        part: usize,
        ids: String,
    },
}

fn witness(p: &Installation) -> Result<String> {
    hash(&(
        "mass-ready/2",
        &p.id,
        &p.activity,
        &p.observations,
        p.mass_paused,
        &p.incident,
        &p.mass_summary,
    ))
}

fn read_rows(root: &Path, seal: &Seal, mut visit: impl FnMut(Row) -> Result<()>) -> Result<()> {
    let path = root.join(DIR).join(DATA);
    if seal.rows == 0 && !storage::inspect(&path)? && seal.digest.is_empty() && seal.bytes == 0 {
        return Ok(());
    }
    if !storage::inspect(&path)?
        || seal.bytes > MAX_BYTES
        || path.metadata()?.len() != seal.bytes
        || seal.rows > MAX_ROWS
    {
        return Err("mass.size".into());
    }
    let mut reader = BufReader::new(File::open(&path)?);
    let mut sum = Sha256::new();
    let mut buf = Vec::new();
    for _ in 0..seal.rows {
        buf.clear();
        (&mut reader)
            .take(MAX_RECORD + 1)
            .read_until(b'\n', &mut buf)?;
        if buf.len() as u64 > MAX_RECORD || buf.last() != Some(&b'\n') {
            return Err("mass.frame".into());
        }
        sum.update(&buf);
        visit(serde_json::from_slice(&buf)?)?;
    }
    if !reader.fill_buf()?.is_empty() || format!("{:x}", sum.finalize()) != seal.digest {
        return Err("mass.integrity".into());
    }
    Ok(())
}

pub(crate) fn check(root: &Path, p: &Installation, full: bool) -> Result<()> {
    if p.activity.is_some()
        && (root.join("locks/observe").metadata()?.len() != 1
            || std::fs::read_dir(root.join(REQUESTS))?.next().is_some())
    {
        return Err("mass.interrupted".into());
    }
    check_seal(root, p, full)
}

/// Only for releasing maintenance's own provisional marker. The desktop
/// must not retain a second hold just because a live detector arrived
/// during an audit. Never treat pending detection as permission to rotate.
pub(super) fn maintenance_pending(root: &Path, p: &Installation) -> Result<bool> {
    check_seal(root, p, true)?;
    if root.join("locks/observe").metadata()?.len() != 1 {
        return Err("mass.interrupted".into());
    }
    Ok(std::fs::read_dir(root.join(REQUESTS))?
        .next()
        .transpose()?
        .is_some())
}

fn check_seal(root: &Path, p: &Installation, full: bool) -> Result<()> {
    let dir = root.join(DIR);
    let Some(s) = &p.activity else {
        return if dir.try_exists()?
            || root.join("locks/observe").try_exists()?
            || root.join(REQUESTS).try_exists()?
        {
            Err("mass.missing".into())
        } else {
            Ok(())
        };
    };
    if !storage::inspect(&root.join("locks/observe"))?
        || !storage::inspect(&root.join("locks/executing"))?
        || s.format != 1
        || s.origin.is_empty()
        || s.first > s.at
        || s.rows > MAX_ROWS
        || s.bytes > MAX_BYTES
        || storage::read::<String>(&dir.join(READY))? != witness(p)?
        || (s.incident.is_some() && (s.incident != p.incident || !p.mass_paused || s.revision == 0))
        || (s.incident.is_none() && s.revision != 0)
    {
        return Err("mass.pending".into());
    }
    if s.incident.is_some() {
        let counts = Counts {
            categories: s.categories,
            by_rule: s.rules.map(|r| r.1),
        };
        if !counts.triggered()
            || s.rules
                != counts
                    .rules()
                    .map(|r| (r.rule as u8, r.count, r.threshold, r.seconds))
            || p.mass_status()
                != revolution_drive_application::mass_changes::MassStatus::Alarm(counts)
        {
            return Err("mass.summary".into());
        }
    }
    if full {
        read_rows(root, s, |_| Ok(()))?;
    } else if s.rows != 0
        && (!storage::inspect(&dir.join(DATA))? || dir.join(DATA).metadata()?.len() != s.bytes)
    {
        return Err("mass.data".into());
    }
    Ok(())
}

pub(crate) fn initialize(root: &Path, p: &mut Installation) -> Result<()> {
    if p.activity.is_some() {
        return check(root, p, true);
    }
    if root.join(DIR).try_exists()? {
        return Err("mass.missing".into());
    }
    let mut seal = Seal::new(p, 0);
    seal.incomplete = !p.observations.is_empty();
    p.activity = Some(seal);
    storage::directory(&root.join(REQUESTS), true)?;
    storage::directory(&root.join(DIR), true)?;
    storage::json(&root.join("installation.json"), p, true)?;
    storage::json(&root.join(DIR).join(READY), &witness(p)?, false)?;
    check(root, p, true)
}

fn arm(root: &Path, p: &Installation) -> Result<()> {
    check_seal(root, p, true)?;
    if p.activity.is_none() {
        return Err("mass.upgrade".into());
    }
    // Consume an existing, independently synchronized file. No allocation
    // of an emergency marker is required for a later process to detect loss.
    let ready = root.join(DIR).join(READY);
    let f = storage::lock(&ready)?;
    f.set_len(0)?;
    f.sync_all()?;
    boundary("mass-armed");
    Ok(())
}

fn boundary(_point: &str) {
    #[cfg(test)]
    crate::checks::boundary(_point);
}

struct Output<'a> {
    root: &'a Path,
    volume: &'a mut storage::Volume,
    temp: tempfile::NamedTempFile,
    seal: Seal,
    sum: Sha256,
    owners: BTreeSet<String>,
    admitted: u64,
}
impl<'a> Output<'a> {
    fn new(root: &'a Path, volume: &'a mut storage::Volume, mut seal: Seal) -> Result<Self> {
        seal.rows = 0;
        seal.bytes = 0;
        let temp = tempfile::NamedTempFile::new_in(root.join(DIR))?;
        Ok(Self {
            root,
            volume,
            temp,
            seal,
            sum: Sha256::new(),
            owners: BTreeSet::new(),
            admitted: 0,
        })
    }
    fn push(&mut self, row: &Row) -> Result<()> {
        if let Row::Observed(event) = row
            && !event.context
        {
            self.owners.insert(hash(&event.account)?);
            if event.step.action != "observation" {
                self.seal.incoming |= event.step.incoming;
                self.seal.outgoing |= !event.step.incoming;
            }
        }
        if matches!(row,Row::Operation(op) if op.drive.is_empty()) {
            self.seal.incomplete = true;
        }
        let mut bytes = serde_json::to_vec(row)?;
        bytes.push(b'\n');
        let n = bytes.len() as u64;
        if n > MAX_RECORD || self.seal.rows >= MAX_ROWS || self.seal.bytes + n > MAX_BYTES {
            return Err("mass.capacity".into());
        }
        if n > self.admitted {
            self.admitted = n.max(1 << 20);
            self.volume
                .remaining(self.root, self.admitted + (2 << 20))?;
        }
        self.admitted -= n;
        self.temp.write_all(&bytes)?;
        self.sum.update(&bytes);
        self.seal.rows += 1;
        self.seal.bytes += n;
        Ok(())
    }
    fn stage(mut self) -> Result<Prepared> {
        self.seal.accounts = self.owners.len();
        self.seal.digest = format!("{:x}", self.sum.finalize());
        self.temp.as_file().sync_all()?;
        boundary("mass-synced");
        Ok(Prepared {
            temp: self.temp,
            seal: self.seal,
        })
    }
    fn finish(self, p: &mut Installation) -> Result<()> {
        self.volume.remaining(self.root, 2 << 20)?;
        let root = self.root;
        self.stage()?.publish(root, p)
    }
}

/// A journal confirmation prepares and syncs the complete stream before
/// committing SQL. Only publication metadata remains after that boundary.
pub(crate) struct Prepared {
    temp: tempfile::NamedTempFile,
    seal: Seal,
}
impl Prepared {
    fn publish(self, root: &Path, p: &mut Installation) -> Result<()> {
        let dir = root.join(DIR);
        self.temp.persist(dir.join(DATA)).map_err(|e| e.error)?;
        storage::directory(&dir, false)?.sync_all()?;
        boundary("mass-data");
        read_rows(root, &self.seal, |_| Ok(()))?;
        p.activity = Some(self.seal);
        storage::json(&root.join("installation.json"), p, true)?;
        boundary("mass-marker");
        reseal(root, p)
    }
}

fn discover(
    out: &mut Output<'_>,
    event: Discovery,
    seen: &mut BTreeSet<String>,
    folders: &mut BTreeSet<String>,
) -> Result<()> {
    if !seen.insert(event.dedup()?) {
        return Ok(());
    }
    if event.context {
        return out.push(&Row::Observed(event));
    }
    let s = &event.step;
    if !s.complete {
        out.seal.incomplete = true;
    }
    if let Some(dir) = event.folder.as_ref().or(s.parent.as_ref()) {
        folders.insert(hash(&(&event.account, &event.drive, "id", dir))?);
    } else if let Some(native) = s.local_parent {
        folders.insert(hash(&(&event.account, &event.drive, "native", native))?);
    } else if let Some(dir) = Path::new(&s.to).parent() {
        // There is no provider ID for an uncreated local parent.
        folders.insert(hash(&(&event.account, &event.drive, "path", dir))?);
    }
    out.seal.first = out.seal.first.min(event.at);
    out.push(&Row::Observed(event))
}

const SECOND: u64 = 1_000_000_000;

struct Clock {
    epoch: String,
    tick: u64,
    delay: u32,
}

impl SqliteSyncState {
    #[cfg(any(test, feature = "legacy-fixtures"))]
    pub fn mirror_clock_fixture(&mut self, boot: &str, tick: u64, seconds: u32) {
        self.clock = Some((
            boot.into(),
            std::sync::Arc::new(std::sync::atomic::AtomicU64::new(tick)),
            seconds,
        ));
    }

    #[cfg(feature = "legacy-fixtures")]
    pub fn advance_mirror_fixture(&self, tick: u64) {
        self.clock
            .as_ref()
            .expect("synthetic clock")
            .1
            .store(tick, std::sync::atomic::Ordering::SeqCst);
    }

    fn clock(&self) -> Result<Clock> {
        #[cfg(any(test, feature = "legacy-fixtures"))]
        if let Some((epoch, tick, delay)) = &self.clock {
            return Ok(Clock {
                epoch: epoch.clone(),
                tick: tick.load(std::sync::atomic::Ordering::SeqCst),
                delay: *delay,
            });
        }
        // CLOCK_MONOTONIC is shared only within one boot and time namespace.
        // On restricted desktops the fallback survives only this process.
        static LOCAL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let epoch = match (
            std::fs::read_to_string("/proc/sys/kernel/random/boot_id"),
            std::fs::read_link("/proc/self/ns/time"),
        ) {
            (Ok(boot), Ok(ns)) if boot.trim().len() == 36 => hash(&(&self.lease.owner, boot, ns))?,
            _ => {
                if LOCAL.get().is_none() {
                    let _ = LOCAL.set(profile::id()?);
                }
                LOCAL.get().ok_or("mass.clock")?.clone()
            }
        };
        let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let tick = u64::try_from(t.tv_sec)?
            .checked_mul(SECOND)
            .and_then(|s| s.checked_add(t.tv_nsec as u64))
            .ok_or("mass.clock")?;
        Ok(Clock {
            epoch,
            tick,
            delay: MIRROR_DELAY,
        })
    }

    pub(crate) fn observed_titles(
        &self,
        account: &AccountId,
    ) -> Result<revolution_drive_application::mass_changes::MirrorTitles> {
        let p = self.lease.record(false)?;
        let mut titles = MirrorTitles::default();
        read_rows(
            &self.lease.root,
            p.activity.as_ref().ok_or("mass.upgrade")?,
            |row| {
                if let Row::LocalTitles { owner, entries } = row {
                    if owner == account.as_str() {
                        for e in entries {
                            if e.selection.is_empty()
                                || e.path.is_empty()
                                || e.digest.is_empty()
                                || titles
                                    .local
                                    .insert(
                                        e.tag,
                                        LocalTitle {
                                            replacement_age: e.replacement_age,
                                            adoption: e.adoption,
                                            ancestors: e.ancestors,
                                            selection: e.selection,
                                            path: e.path,
                                            digest: e.digest,
                                        },
                                    )
                                    .is_some()
                            {
                                return Err("mass.titles".into());
                            }
                        }
                    }
                    return Ok(());
                }
                if let Row::Titles { owner, entries } = row
                    && owner == account.as_str()
                {
                    for entry in entries {
                        if !(1..=2).contains(&entry.names.len())
                            || titles
                                .provider
                                .insert(
                                    (entry.drive, entry.id),
                                    revolution_drive_application::mass_changes::MirrorTitle {
                                        names: entry.names,
                                        pending: entry.pending,
                                        initial: entry.initial,
                                        creation_echo: entry.creation_echo,
                                        displaced: entry.displaced,
                                        observed_move: entry.observed_move,
                                        mapped_inode: entry.mapped_inode,
                                        parent: entry.parent,
                                    },
                                )
                                .is_some()
                        {
                            return Err("mass.titles".into());
                        }
                    }
                }
                Ok(())
            },
        )?;
        Ok(titles)
    }
    pub(crate) fn remaining_delay(
        &self,
        account: &AccountId,
    ) -> Result<Option<std::time::Duration>> {
        let now = self.clock()?;
        let p = self.lease.record(false)?;
        let mut next = None;
        read_rows(
            &self.lease.root,
            p.activity.as_ref().ok_or("mass.upgrade")?,
            |row| {
                if let Row::Mirror(timer) = row
                    && timer.owner == account.as_str()
                    && timer.waiting
                {
                    // A missing epoch requests an immediate fresh scan to rearm.
                    let remaining = timer.remaining(&now).unwrap_or_default();
                    next = Some(next.map_or(remaining, |v: u64| v.min(remaining)));
                }
                Ok(())
            },
        )?;
        Ok(next.map(std::time::Duration::from_nanos))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Timer {
    // A verified restoration ends the absence even if there is no
    // intervening scan before the same ID disappears again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    local_absence: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subject: Option<String>,
    owner: String,
    version: [u8; 32],
    epoch: String,
    since: u64,
    first: u64,
    // Follows the counting timeline even when the owner cannot be scanned.
    detected: Option<u64>,
    expired: bool,
    waiting: bool,
}

impl Timer {
    fn restored_by(&self, receipt: Option<(&str, &str)>) -> bool {
        self.local_absence
            && receipt.is_some_and(|(owner, id)| {
                self.owner == owner && self.subject.as_deref() == Some(id)
            })
    }
    fn remaining(&self, now: &Clock) -> Option<u64> {
        if self.epoch != now.epoch {
            return None;
        }
        Some((u64::from(now.delay) * SECOND).saturating_sub(now.tick.checked_sub(self.since)?))
    }
}

// One monotonic instant per compact observation, in the same order. Creation
// receipts can change a tag in place, without changing its observation time.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Timeline {
    epoch: String,
    sampled: u64,
    ticks: Vec<Option<u64>>,
}

type EventRef<'a> = (&'a AccountId, &'a MassFile, Change);

type Detail<'a> = (EventRef<'a>, u64, Option<u64>, bool, Option<[u8; 32]>);
struct Collected<'a> {
    timers: Vec<Timer>,
    fresh: Vec<EventRef<'a>>,
    details: Vec<Detail<'a>>,
}

struct Scan<'a> {
    batches: &'a [&'a MirrorBatch],
    other: Vec<EventRef<'a>>,
    waiting: Vec<Waiting>,
}

impl<'a> Scan<'a> {
    fn collect(
        &mut self,
        root: &Path,
        old: &Seal,
        clock: &Clock,
        now: u64,
    ) -> Result<Collected<'a>> {
        let mut owners = BTreeSet::new();
        for b in self.batches {
            if b.owner.as_str().is_empty() || !owners.insert(b.owner.as_str()) {
                return Err("mass.account".into());
            }
        }
        let mut prior = BTreeMap::new();
        let mut legacy = BTreeMap::new();
        let mut settled = BTreeSet::new();
        let mut timers = Vec::new();
        read_rows(root, old, |row| {
            if let Row::Observed(event) = &row
                && !event.timed
                && !event.context
                && owners.contains(event.account.as_str())
            {
                legacy.insert(
                    event.dedup()?,
                    (
                        event.plan.clone(),
                        event.at,
                        clock.rebase(old, now, event.tick, event.at),
                    ),
                );
            }
            if let Row::Operation(work) = &row
                && matches!(work.outcome, Outcome::Succeeded | Outcome::Cancelled)
            {
                settled.extend(work.plan.iter().cloned());
            }
            if let Row::Mirror(mut t) = row {
                // Expiry is permanent for this detection, even if a reboot
                // requires the independent safety delay to start again.
                // Even an absent owner must rearm when the current sample
                // regresses relative to our most recent observation.
                if old
                    .timeline
                    .as_ref()
                    .is_some_and(|s| s.epoch != clock.epoch || s.sampled > clock.moment())
                {
                    t.epoch.clear();
                }
                t.detected = clock.rebase(old, now, t.detected, t.first);
                t.expired |= !clock.recent(now, t.detected, t.first);
                if owners.contains(t.owner.as_str()) {
                    prior.insert((t.owner.clone(), t.version), t);
                } else {
                    timers.push(t);
                }
            }
            Ok(())
        })?;
        let mut fresh = self.other.clone();
        let mut details: Vec<_> = fresh
            .iter()
            .copied()
            .map(|event| (event, now, Some(clock.moment()), false, None))
            .collect();
        for batch in self.batches {
            let mut held = Waiting::new();
            let mut start = 0;
            let mut versions = BTreeSet::new();
            let mut ages = BTreeMap::new();
            for step in &batch.steps {
                if step.members.start != start {
                    return Err("mass.members".into());
                }
                let rows = batch
                    .files
                    .get(step.members.clone())
                    .ok_or("mass.members")?;
                start = step.members.end;
                if rows.is_empty() && !step.protected {
                    continue;
                }
                // Both legs of a temporary swap may name one logical version.
                if !versions.insert(step.version) {
                    continue;
                }
                let key = (batch.owner.to_string(), step.version);
                let mut new_step = false;
                let mut timer = if let Some(t) = prior.remove(&key) {
                    t
                } else {
                    // Import the age of an exact, still pending 4.2 discovery once.
                    // A change in the plan or membership is a new detection.
                    let mut imported = None;
                    if !legacy.is_empty() {
                        for (f, c) in rows {
                            let tag = Discovery::new(&batch.owner, f, *c, now)?.dedup()?;
                            let Some((plan, at, tick)) = legacy.get(&tag) else {
                                imported = None;
                                break;
                            };
                            if settled.contains(plan)
                                || imported.is_some_and(|age| age != (*at, *tick))
                            {
                                imported = None;
                                break;
                            }
                            imported = Some((*at, *tick));
                        }
                    }
                    new_step = imported.is_none();
                    let (first, detected) = imported.unwrap_or((now, Some(clock.moment())));
                    Timer {
                        local_absence: false,
                        subject: None,
                        owner: key.0,
                        version: step.version,
                        epoch: clock.epoch.clone(),
                        since: clock.tick,
                        first,
                        detected,
                        expired: false,
                        waiting: false,
                    }
                };
                let absence = |(f, k): &(MassFile, Change)| {
                    *k == Change::Deletion && f.plan.as_ref().is_some_and(|p| !p.incoming)
                };
                timer.local_absence = rows.iter().any(absence);
                timer.subject.clone_from(&step.subject);
                if timer.remaining(clock).is_none() {
                    timer.epoch.clone_from(&clock.epoch);
                    timer.since = clock.tick;
                }
                let pending = step.protected && timer.remaining(clock) != Some(0);
                timer.waiting = pending
                    || timer.waiting
                        && batch
                            .deferred
                            .as_ref()
                            .is_none_or(|held| held.contains(&step.version));
                if pending {
                    held.insert(step.version);
                }
                // Replanning a step can change its shape, direction of repair
                // or membership without observing any new file version.
                // Member ages use a separate namespace and never schedule work.
                for row @ (file, kind) in rows {
                    let event = (&batch.owner, file, *kind);
                    let mut changed = new_step;
                    let age = if let Some(material) = file.material {
                        // Accept the existing per-member key on the first
                        // scan after upgrade. Keep only the best new age.
                        let (tag, weak) = if *kind == Change::Replacement
                            && file.namespace == "item"
                            && file.plan.as_ref().is_some_and(|step| step.incoming)
                        {
                            batch
                                .titles
                                .provider
                                .get(&(file.drive.clone(), file.identity.clone()))
                                .and_then(|entry| entry.replacement_ages(&file.tag(&batch.owner)))
                        } else {
                            None
                        }
                        .unwrap_or((material, material));
                        changed = false;
                        ages.entry(tag).or_insert_with(|| {
                            let mut marker = [tag, weak, material]
                                .into_iter()
                                .find_map(|k| prior.remove(&(batch.owner.to_string(), k)))
                                .unwrap_or_else(|| {
                                    changed = new_step;
                                    timer.clone()
                                });
                            marker.version = tag;
                            marker.local_absence = absence(row);
                            marker.waiting = false;
                            marker.subject = if file.namespace == "item" {
                                Some(file.identity.clone())
                            } else {
                                step.subject.clone()
                            };
                            marker
                        })
                    } else {
                        &timer
                    };
                    if changed {
                        fresh.push(event);
                    }
                    details.push((
                        event,
                        age.first,
                        age.detected,
                        age.expired,
                        Some(step.version),
                    ));
                }
                timers.push(timer);
            }
            // Suppression, pending adoption or an unconfirmed echo can
            // omit an Addition without retiring its observed identity.
            // Retain only the non-scheduling age, never the vanished plan.
            let mut retain_age = |tag, fallback: Option<[u8; 32]>| {
                if !ages.contains_key(&tag)
                    && let Some(mut marker) = std::iter::once(tag)
                        .chain(fallback)
                        .find_map(|key| prior.remove(&(batch.owner.to_string(), key)))
                {
                    // A stronger observation can replace the key even when
                    // the held file has no newly scheduled step.
                    marker.version = tag;
                    timers.push(marker);
                }
            };
            for (tag, entry) in &batch.titles.local {
                if !tag.starts_with("mapped:") {
                    retain_age(MassFile::pending_addition(tag), None);
                } else if !tag.ends_with(":initial")
                    && let Some(age) = entry.replacement_age
                {
                    // Only the exact prior replacement, never the vanished step.
                    retain_age(age, None);
                }
            }
            for ((drive, id), entry) in &batch.titles.provider {
                if entry.pending.is_some() {
                    let file = MassFile::item(drive, &DriveItemId::new(id.clone()))
                        .map_err(|_| "mass.identity")?;
                    let key = file.tag(&batch.owner);
                    if entry.mapped_inode.is_none() {
                        retain_age(MassFile::pending_addition(&key), None);
                    } else if let Some((tag, weak)) = entry.replacement_ages(&key) {
                        retain_age(tag, Some(weak));
                    }
                }
            }
            timers.extend(ages.into_values());
            if start != batch.files.len() {
                return Err("mass.members".into());
            }
            self.waiting.push(held);
        }
        // Preserve only timers of objects not surveyed. A change or
        // a clean scan of an available sibling must still retire its old
        // version, even if a different destination used to be unavailable.
        timers.extend(prior.into_values().filter(|t| {
            t.subject.as_ref().is_some_and(|id| {
                self.batches
                    .iter()
                    .any(|b| b.owner.as_str() == t.owner && b.omitted.contains(id))
            })
        }));
        Ok(Collected {
            timers,
            fresh,
            details,
        })
    }
}

fn count(
    p: &mut Installation,
    old: &Seal,
    fresh: &[EventRef<'_>],
    now: u64,
    clock: Option<&Clock>,
) -> Result<Option<Timeline>> {
    let Some(clock) = clock else {
        p.observe(fresh.iter().copied(), now)?;
        return Ok(None);
    };
    let mut ticks = BTreeMap::new();
    if let Some(timeline) = &old.timeline {
        if timeline.ticks.len() != p.observations.len() {
            return Err("mass.clock".into());
        }
        for ((key, kind, at), prior) in p.observations.iter_mut().zip(&timeline.ticks) {
            let Some(prior) = prior else { continue };
            let tick = clock.translate(timeline, *prior);
            // Ceiling preserves the exact inclusive boundary for integer
            // windows even across a scan one nanosecond past the deadline.
            *at = now.saturating_sub((clock.moment() - tick).div_ceil(SECOND));
            let t = ticks.entry((key.clone(), *kind)).or_insert(tick);
            *t = (*t).max(tick);
        }
    }
    for (owner, f, kind) in fresh {
        ticks.insert((f.tag(owner), *kind as u8), clock.moment());
    }
    p.observe(fresh.iter().copied(), now)?;
    Ok(Some(Timeline {
        sampled: clock.moment(),
        epoch: clock.epoch.clone(),
        ticks: p
            .observations
            .iter()
            .map(|(key, kind, at)| {
                ticks
                    .get(&(key.clone(), *kind))
                    .copied()
                    .or_else(|| legacy_tick(clock, now, *at))
            })
            .collect(),
    }))
}

// A 4.2 snapshot has seconds only. Import its existing age once.
fn legacy_tick(clock: &Clock, now: u64, at: u64) -> Option<u64> {
    clock
        .moment()
        .checked_sub(now.checked_sub(at)?.checked_mul(SECOND)?)
}

impl Clock {
    // Leave room for an entire previous window even one tick into a new
    // boot. Transfer deadlines use the raw clock and restart independently.
    fn moment(&self) -> u64 {
        self.tick.saturating_add((TOTAL_WINDOW + 1) * SECOND)
    }
    fn translate(&self, timeline: &Timeline, tick: u64) -> u64 {
        let now = self.moment();
        if timeline.epoch == self.epoch && timeline.sampled <= now && tick <= now {
            return tick;
        }
        // Elapsed time across epochs is unknown. Preserve only the age
        // already measured. Resetting that age can create a false alarm.
        now.saturating_sub(timeline.sampled.saturating_sub(tick))
    }
    fn rebase(&self, old: &Seal, now: u64, tick: Option<u64>, at: u64) -> Option<u64> {
        match (tick, &old.timeline) {
            (Some(t), Some(timeline)) => Some(self.translate(timeline, t)),
            _ => legacy_tick(self, now, at),
        }
    }
    fn recent(&self, now: u64, tick: Option<u64>, at: u64) -> bool {
        tick.map_or_else(
            || now.saturating_sub(at) <= TOTAL_WINDOW,
            |t| self.moment().saturating_sub(t) <= TOTAL_WINDOW * SECOND,
        )
    }
}

fn snapshot(
    root: &Path,
    p: &mut Installation,
    db: &Connection,
    scan: &mut Scan<'_>,
    now: u64,
    clock: &Clock,
    explicit: bool,
) -> Result<()> {
    let old = p.activity.clone().ok_or("mass.upgrade")?;
    let prior = p.observations.clone();
    let Collected {
        timers,
        fresh,
        details,
    } = scan.collect(root, &old, clock, now)?;
    if details.len() > MAX_ROWS || timers.len() > MAX_ROWS {
        return Err("mass.capacity".into());
    }
    // Unavailable accounts use the same timeline as compact counters.
    let live_tick = |tick, at| {
        if explicit {
            None
        } else {
            clock.rebase(&old, now, tick, at)
        }
    };
    let recent = |tick, at| clock.recent(now, tick, at);
    let timeline = count(p, &old, &fresh, now, (!explicit).then_some(clock))?;
    #[cfg(test)]
    if crate::segments::FAULT.get() == "mass-full" {
        return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
    }
    let mut seal = Seal::new(p, now);
    seal.timeline = timeline;
    if let revolution_drive_application::mass_changes::MassStatus::Alarm(counts) = p.mass_status() {
        seal.rules = counts
            .rules()
            .map(|r| (r.rule as u8, r.count, r.threshold, r.seconds));
        seal.categories = counts.categories;
    } else if p.mass_held() {
        storage::json(&root.join("installation.json"), p, true)?;
        return Err("mass.unknown".into());
    }
    seal.incomplete = old.incomplete
        && prior
            .iter()
            .any(|r| now.saturating_sub(r.2) <= TOTAL_WINDOW);
    let mut volume = storage::protect(root, 3 << 20)?;
    volume.allocate_at(root,3<<20,|volume|{
        let mut out=Output::new(root,volume,seal)?;
        let mut folders=BTreeSet::new();
        let mut seen=BTreeSet::new();
        let mut retained=BTreeSet::new();
        let mut trees=BTreeSet::new();
        for t in timers{out.push(&Row::Mirror(t))?;}
        // Replace only the accounts in this inventory. Keep title evidence
        // independent of expiring counters and bound each serialized block.
        for batch in scan.batches {
            let mut entries=Vec::new();
            for ((drive,id),title) in &batch.titles.provider {
                entries.push(TitleRecord{drive:drive.clone(),id:id.clone(),names:title.names.clone(),pending:title.pending,initial:title.initial,creation_echo:title.creation_echo,displaced:title.displaced.clone(),observed_move:title.observed_move.clone(),mapped_inode:title.mapped_inode,parent:title.parent.clone()});
                if entries.len()==128{
                    out.push(&Row::Titles{owner:batch.owner.to_string(),entries:std::mem::take(&mut entries)})?;
                }
            }
            if !entries.is_empty(){out.push(&Row::Titles{owner:batch.owner.to_string(),entries})?;}
            let mut entries=Vec::new();
            for (tag,current) in &batch.titles.local {
                entries.push(LocalTitleRecord{replacement_age:current.replacement_age,adoption:current.adoption.clone(),ancestors:current.ancestors.clone(),tag:tag.clone(),selection:current.selection.clone(),path:current.path.clone(),digest:current.digest.clone()});
                if entries.len()==128{
                    out.push(&Row::LocalTitles{owner:batch.owner.to_string(),entries:std::mem::take(&mut entries)})?;
                }
            }
            if !entries.is_empty(){out.push(&Row::LocalTitles{owner:batch.owner.to_string(),entries})?;}
        }
        for ((account,file,kind),at,since,expired,version) in details {
            let mut event=Discovery::new(account,file,kind,at)?;
            let tick=if explicit{None}else{since};
            event.timed = !explicit; event.version=version;
            event.tick=tick;
            // Delays longer than the window still need exact receipt bindings.
            event.context=expired || !recent(tick,at);
            if let Some(tree)=file.plan.as_ref().and_then(|p|p.manifest.as_deref())
                && trees.insert(event.plan.clone()){
                // Split on UTF-8 boundaries. The hash of the original sorted
                // manifest binds every member, including empty directories.
                let mut ids=tree;
                let mut part=0;
                while !ids.is_empty(){
                    let cut=ids.floor_char_boundary(ids.len().min(256<<10));
                    out.push(&Row::Tree{plan:event.plan.clone(),at,tick,part,ids:ids[..cut].into()})?;
                    ids=&ids[cut..];
                    part+=1;
                }
            }
            discover(&mut out,event,&mut seen,&mut folders)?;
        }
        // A rescan preserves the first detection and the full current proof.
        read_rows(root,&old,|row|{
            match row {
                Row::LocalTitles{owner,mut entries}=>{
                    if let Some(batch)=scan.batches.iter().find(|b|b.owner.as_str()==owner){
                        entries.retain(|e|batch.omitted.contains(&e.selection) && !batch.titles.local.contains_key(&e.tag));
                    }
                    if !entries.is_empty(){out.push(&Row::LocalTitles{owner,entries})?;}
                }
                Row::Titles{owner,mut entries}=>{
                    if let Some(batch)=scan.batches.iter().find(|b|b.owner.as_str()==owner){
                        entries.retain(|e|batch.omitted.contains(&e.id) && !batch.titles.provider.contains_key(&(e.drive.clone(),e.id.clone())));
                    }
                    if !entries.is_empty(){out.push(&Row::Titles{owner,entries})?;}
                }
                Row::Observed(mut event) if !event.context && recent(live_tick(event.tick,event.at),event.at)=>{
                    event.tick=live_tick(event.tick,event.at);
                    // The first complete plan consumes the migration opportunity,
                    // including when the account no longer has this change.
                    event.timed |= scan.batches.iter().any(|b| b.owner.as_str()==event.account
                        && (b.omitted.is_empty() || event.namespace=="item" && !b.omitted.contains(&event.identity)));
                    discover(&mut out,event,&mut seen,&mut folders)?;
                },
                Row::Tree{plan,at,tick,part,ids} if recent(live_tick(tick,at),at) && !trees.contains(&plan)=>{
                    out.push(&Row::Tree{plan,at,tick:live_tick(tick,at),part,ids})?;
                },
                Row::Transfer(mut t)=>{
                    // An in-flight row is bound by its exact hash until the
                    // receiver settles. Never mutate it during observation.
                    if let Some(at)=t.finished {
                        t.tick=live_tick(t.tick,at);
                        if !recent(t.tick,at){return Ok(());}
                    }
                    out.push(&Row::Transfer(t))?;
                }
                Row::Operation(mut work)=>{
                    work.tick=live_tick(work.tick,work.observed);
                    let recent=recent(work.tick,work.observed);
                    if matches!(work.outcome,Outcome::Succeeded|Outcome::Cancelled){
                        if recent{out.push(&Row::Operation(work))?;}
                    }else{
                        let op=db.query_row("SELECT * FROM operations WHERE operation_id=?1",[&work.id],journal::read).optional()?;
                        if let Some(op)=op{
                            let mut current=Work::new(&op,now,None)?;
                            current.inherit(&work)?;
                            if op.phase=="retry" && op.attempts==work.attempt{current.outcome=work.outcome;}
                            if !recent{current.plan=None;}
                            retained.insert(current.id.clone());
                            out.push(&Row::Operation(current))?;
                        }else if recent{
                            out.seal.incomplete=true;
                            out.push(&Row::Operation(work))?;
                        }
                    }
                },
                _=>{}
            }
            Ok(())
        })?;
        out.seal.folders=folders.len();
        if p.mass_held(){
            let mut query=db.prepare("SELECT * FROM operations WHERE phase NOT IN ('confirmed','preserved') ORDER BY rowid")?;
            for op in query.query_map([],journal::read)? {
                let op=op?;
                if !retained.contains(&op.id){out.push(&Row::Operation(Work::new(&op,now,None)?))?;}
            }
        }
        out.finish(p)
    })
}

const REQUESTS: &str = "locks/detections";

/// Each caller publishes its own durable request before waiting on any
/// other observer. A peer can never clear our request, even on process
/// death. A pre-existing, pinned byte is the fallback on a full volume.
struct Request {
    path: std::path::PathBuf,
    dir: File,
    _active: storage::Guard,
}
impl Request {
    fn announce(root: &Path) -> Result<Self> {
        #[cfg(test)]
        if crate::segments::FAULT.get() == "mass-announce-full" {
            return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
        }
        let dir = storage::directory(&root.join(REQUESTS), false)?;
        let path = root.join(REQUESTS).join(profile::id()?);
        let temp = tempfile::NamedTempFile::new_in(root.join("locks"))?;
        temp.as_file().try_lock()?;
        temp.as_file().sync_all()?;
        let active = storage::Guard(temp.persist_noclobber(&path).map_err(|e| e.error)?);
        dir.sync_all()?;
        Ok(Self {
            path,
            dir,
            _active: active,
        })
    }
    fn complete(self) -> Result<()> {
        std::fs::remove_file(self.path)?;
        self.dir.sync_all()?;
        Ok(())
    }
}

/// A live announcement revokes new grants immediately. An operation
/// already handed off is cancelled on a stable stop, not on normal
/// publication of a below-threshold window.
pub(crate) fn publishing(root: &Path) -> Result<bool> {
    for entry in std::fs::read_dir(root.join(REQUESTS))? {
        let path = entry?.path();
        match storage::existing_lock(&path) {
            Ok(guard) => match guard.try_lock_shared() {
                Err(std::fs::TryLockError::WouldBlock) => return Ok(true),
                Err(e) => return Err(e.into()),
                Ok(()) => {}
            },
            Err(e) if path.try_exists()? => return Err(e),
            Err(_) => {}
        }
    }
    Ok(false)
}

pub(crate) fn cancel_active(root: &Path, owner: &str) -> Result<bool> {
    let held =
        |p: &Installation| p.id != owner || p.mass_held() || p.manual_paused || p.storage_paused;
    if root.join("manual-pause.json").try_exists()?
        || root.join("recovery.json").try_exists()?
        || held(&Installation::load(root)?)
    {
        return Ok(true);
    }
    let authority = storage::existing_lock(&root.join("locks/authority"))?;
    match authority.try_lock_shared() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
        Err(e) => return Err(e.into()),
    }
    let p = Installation::load(root)?;
    // Maintenance pins authority before creating its provisional marker.
    // Once we own a shared lock a surviving marker is a stable veto.
    if held(&p)
        || root.join("maintenance.json").try_exists()?
        || root.join("locks/observe").metadata()?.len() != 1
    {
        return Ok(true);
    }
    check_seal(root, &p, true)?;
    Ok(std::fs::read_dir(root.join(REQUESTS))?.next().is_some()
        && !publishing(root)?
        && std::fs::read_dir(root.join(REQUESTS))?.next().is_some())
}

struct Observer<'a>(&'a File);

impl Drop for Observer<'_> {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

impl SqliteSyncState {
    pub(crate) fn observe_at(
        &self,
        account: &AccountId,
        changes: &[(MassFile, Change)],
        now: Option<u64>,
    ) -> std::result::Result<(), PortError> {
        if changes.is_empty() {
            return self.check_dispatch();
        }
        self.observe_scan(
            Scan {
                batches: &[],
                other: changes
                    .iter()
                    .map(|(file, kind)| (account, file, *kind))
                    .collect(),
                waiting: Vec::new(),
            },
            now,
        )
        .map(drop)
    }

    pub(crate) fn mirror_scan(
        &self,
        batches: &[&MirrorBatch],
    ) -> std::result::Result<Vec<Waiting>, PortError> {
        self.observe_scan(
            Scan {
                batches,
                other: Vec::new(),
                waiting: Vec::new(),
            },
            None,
        )
    }

    fn observe_scan(
        &self,
        mut scan: Scan<'_>,
        now: Option<u64>,
    ) -> std::result::Result<Vec<Waiting>, PortError> {
        let request = Request::announce(&self.lease.root).map_err(|e| {
            let emergency = &self.lease.emergency;
            let _ = emergency.set_len(0).and_then(|()| emergency.sync_all());
            self.lease.hold_failed_storage();
            PortError::new(e)
        })?;
        boundary("mass-announced");
        let priority = self
            .lease
            .observation
            .lock()
            .map_err(|_| PortError::isolation())?;
        priority.lock().map_err(PortError::new)?;
        let _release = Observer(&priority);
        if priority.metadata().map_err(PortError::new)?.len() != 1 {
            return Err(PortError::isolation());
        }
        boundary("mass-waiting");
        let executing =
            storage::existing_lock(&self.lock_dir.join("executing")).map_err(PortError::new)?;
        executing.lock().map_err(PortError::new)?;
        let db = self.connection.lock().map_err(|_| PortError::isolation())?;
        let authority =
            storage::existing_lock(&self.lock_dir.join("authority")).map_err(PortError::new)?;
        authority.lock().map_err(PortError::new)?;
        let root = &self.lease.root;
        let mut p: Installation =
            storage::read(&root.join("installation.json")).map_err(PortError::new)?;
        // Validate ownership before consuming the witness. Capacity checks,
        // maintenance and SQL probes may themselves need space. None may
        // discard a known observation before the durable interlock is set.
        if self.lease.owner != p.id || !p.initialized {
            return Err(PortError::isolation());
        }
        if p.mass_held() {
            check_seal(root, &p, true).map_err(PortError::new)?;
            request.complete().map_err(PortError::new)?;
            return Err(PortError::isolation());
        }
        let outcome = (|| -> Result<()> {
            arm(root, &p)?;
            #[cfg(test)]
            if crate::segments::FAULT.get() == "mass-preflight-full" {
                return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
            }
            self.lease.validate_files(&p, false)?;
            let instant = match now {
                Some(t) => t,
                None => profile::now()?.max(p.activity.as_ref().map_or(0, |s| s.at)),
            };
            snapshot(
                root,
                &mut p,
                &db,
                &mut scan,
                instant,
                &self.clock()?,
                now.is_some(),
            )
        })();
        if let Err(e) = outcome {
            if e.to_string() == "profile.legacy_window" {
                storage::json(
                    &root.join(DIR).join(READY),
                    &witness(&p).map_err(PortError::new)?,
                    true,
                )
                .map_err(PortError::new)?;
                request.complete().map_err(PortError::new)?;
            } else {
                self.lease.hold_failed_storage();
            }
            return Err(PortError::new(e));
        }
        request.complete().map_err(PortError::new)?;
        self.dispatch_locked()?;
        Ok(scan.waiting)
    }
}

/// Carry the independent evidence through a reviewed profile replacement.
/// A broken chain never becomes a new empty observation window.
pub(crate) fn inherit(
    root: &Path,
    previous: &Installation,
    child: &Path,
    next: &mut Installation,
) -> Result<()> {
    check(root, previous, true)?;
    let Some(seal) = &previous.activity else {
        if !previous.observations.is_empty() {
            next.activity.as_mut().ok_or("mass.upgrade")?.incomplete = true;
        }
        storage::json(&child.join(DIR).join(READY), &witness(next)?, true)?;
        return Ok(());
    };
    arm(child, &Installation::load(child)?)?;
    let peak = seal.bytes.checked_add(3 << 20).ok_or("mass.size")?;
    storage::protect(child, peak)?.allocate_at(child, peak, |v| {
        let mut out = Output::new(child, v, seal.clone())?;
        read_rows(root, seal, |row| out.push(&row))?;
        out.finish(next)
    })?;
    check(child, next, true)
}

impl Installation {
    fn load(root: &Path) -> Result<Self> {
        storage::read(&root.join("installation.json"))
    }
}

/// Activation can roll back until recovery.json is retired. Publish the
/// verified operation only on exclusive startup after that point, including
/// empty folders without an operation in the counter history.
pub(crate) fn recovered_creation(
    root: &Path,
    p: &mut Installation,
    db: &Connection,
    key: &str,
) -> Result<()> {
    use revolution_drive_application::mass_changes::ConfirmedAddition;
    let op = db.query_row(
        "SELECT o.* FROM operations o JOIN upload_budget b USING(operation_id)
            WHERE o.operation_id=? AND o.phase='confirmed' AND o.item_id=o.result_id
            AND o.attempts>0 AND b.terminal=1 AND b.reason='recovered' AND b.writes>0",
        [key],
        journal::read,
    )?;
    if p.mass_held() {
        return Err("mass.recovery_pending".into());
    }
    let intent = &op.intent;
    let id = op.planned.as_ref().ok_or("mass.recovery")?;
    let saved = db.query_row(
        "SELECT * FROM synced_items WHERE account_id=? AND item_id=?",
        rusqlite::params![intent.account.as_str(), id.as_str()],
        super::row_to_item,
    )?;
    // Activation verified the complete source revision. Its timestamp
    // may predate the range of the SQL mapping. Never reconstruct it.
    if saved.path != intent.path
        || saved.local_inode == 0
        || Some(&saved.selection) != intent.route.last()
        || saved.path.file_name().and_then(|n| n.to_str()) != intent.provider_name.as_deref()
    {
        return Err("mass.recovery".into());
    }
    let local = match (intent.action.as_str(), saved.kind) {
        ("mkdir", crate::SyncedKind::Folder) => None,
        ("create", crate::SyncedKind::File)
            if saved.remote_md5 == intent.digest
                && intent.local_source() == Some(saved.local_inode) =>
        {
            intent.source.map(|s| LocalMetadata {
                device: s.device,
                inode: saved.local_inode,
                size: saved.local_size,
                modified: saved.local_modified,
                is_dir: false,
            })
        }
        _ => return Err("mass.recovery".into()),
    };
    let mappings = [Mapping::Save(saved)];
    let binding = ConfirmedAddition::from_receipt(intent, id, local.as_ref(), &mappings)
        .map_err(|_| "mass.identity")?;
    if local.is_some() && binding.is_none() {
        return Err("mass.recovery".into());
    }
    let proof = std::cell::Cell::new(ReceiptEffect::First);
    // No intervening worker can run between sealing this receipt and
    // acknowledging recovery. A restart can see an already sealed result.
    if let Some(work) = prepare_receipt(
        root,
        p,
        db,
        Event::Result(&op, id, &mappings, local.as_ref(), None, &proof),
    )? {
        reserve(root, p)?;
        if let Some(binding) = binding {
            binding.apply(&mut p.observations);
        }
        receipt(root, p, work)?;
    }
    Ok(())
}

/// Called with SQL and installation authority still pinned. Do not copy
/// arbitrary historical operations into the short observation window.
pub(crate) fn prepare_receipt(
    root: &Path,
    p: &Installation,
    db: &Connection,
    event: Event<'_>,
) -> Result<Option<Prepared>> {
    let Some(s) = &p.activity else {
        return Ok(None);
    };
    if s.rows == 0
        && !matches!(event, Event::Result(op, _, _, _, _, proof)
        if proof.get() == ReceiptEffect::First && matches!(op.intent.action.as_str(), "create" | "move" | "mkdir"))
    {
        if matches!(event, Event::Link(..)) {
            return Err("mass.unbound".into());
        }
        return Ok(None);
    }
    let id = match &event {
        Event::Link(id, ..) => id.get().ok_or("mass.unbound")?,
        Event::Pending(op) | Event::Phase(op, _) | Event::Result(op, ..) => &op.id,
    };
    let Some(actual) = db
        .query_row(
            "SELECT * FROM operations WHERE operation_id=?1",
            [id],
            journal::read,
        )
        .optional()?
    else {
        return Err("mass.missing_operation".into());
    };
    let restored = match event {
        Event::Result(_, id, _, _, _, proof) if proof.get() == ReceiptEffect::Restored => {
            Some((actual.intent.account.as_str(), id.as_str()))
        }
        _ => None,
    };
    // The scan predates the new provider ID or leaf. Publish its exact
    // pair with the mapping, even if the next scan sees a different raw
    // title with the same projection. Never learn from a replay or a
    // response that only reached the late evidence log.
    let intent = &actual.intent;
    // A verified local move consumes the independent displacement even
    // when the destination equals the old mapping and inode. A temporary
    // leg is never a new provider title.
    let moved = match event {
        Event::Result(_, id, mappings, _, _, proof)
            if proof.get() == ReceiptEffect::Restored
                || proof.get() == ReceiptEffect::First
                    && matches!(
                        intent.action.as_str(),
                        "move-local" | "update" | "download" | "mkdir-local"
                    ) =>
        {
            mappings.iter().find_map(|m| match m {
                Mapping::Save(item) if &item.id == id && item.path == intent.path => {
                    Some((intent, item))
                }
                _ => None,
            })
        }
        _ => None,
    };
    let mut title = match event {
        Event::Result(_, id, mappings, _, _, proof)
            if proof.get() == ReceiptEffect::First
                && matches!(intent.action.as_str(), "create" | "move" | "mkdir") =>
        {
            mappings
                .iter()
                .rev()
                .find_map(|m| match m {
                    Mapping::Save(item) if &item.id == id => Some(item),
                    _ => None,
                })
                .filter(|item| {
                    item.path == intent.path
                        && (matches!(
                            item.kind,
                            crate::SyncedKind::File | crate::SyncedKind::Folder
                        ) || item.kind == crate::SyncedKind::GoogleDoc
                            && intent.action == "move"
                            && intent.digest.is_some())
                })
                .and_then(|item| {
                    let raw = intent.provider_name.as_ref().filter(|v| !v.is_empty())?;
                    let leaf = item.path.file_name()?.to_str()?;
                    Some((
                        intent.account.as_str(),
                        TitleRecord {
                            drive: intent.drive.clone(),
                            id: id.to_string(),
                            names: vec![(leaf.to_owned(), raw.clone())],
                            pending: None,
                            initial: false,
                            creation_echo: None,
                            displaced: None,
                            observed_move: None,
                            mapped_inode: None,
                            parent: intent.parent.as_ref().map(ToString::to_string),
                        },
                    ))
                })
        }
        _ => None,
    };
    let binding = match event {
        Event::Result(_, id, mappings, local, _, proof)
            if proof.get() == ReceiptEffect::First && intent.action == "create" =>
        {
            revolution_drive_application::mass_changes::ConfirmedAddition::from_receipt(
                intent, id, local, mappings,
            )
            .map_err(|_| "mass.identity")?
        }
        _ => None,
    };
    let local_tag = binding
        .as_ref()
        .and_then(|b| b.local_tag())
        .map(|tag| (intent.account.as_str(), tag));
    let mut work = Work::new(&actual, profile::now()?, None)?;
    let link = match event {
        Event::Link(_, root, plan) => {
            let step = Step::from(plan);
            if plan.action != actual.intent.action
                || plan.item != work.step.item
                || root.is_empty()
                || plan.origin.as_deref().is_some_and(|origin| origin != root)
            {
                return Err("mass.plan".into());
            }
            if plan.action.starts_with("stream-")
                || matches!(plan.action.as_str(), "restore" | "review-copy")
            {
                if hash(&step)? != hash(&work.step)? {
                    return Err("mass.intent".into());
                }
            } else if root != actual.intent.drive
                || (plan.action != "move-local" && plan.to != work.step.to)
            {
                return Err("mass.drive".into());
            }
            work.drive = root.to_owned();
            Some(hash(&(
                actual.intent.account.as_str(),
                root,
                &step,
                plan.members,
            ))?)
        }
        Event::Result(_, result, mappings, local, provider, _) => {
            work.record(result, mappings, local, provider);
            None
        }
        Event::Pending(_) => {
            work.outcome = Outcome::Deferred;
            None
        }
        Event::Phase(_, phase) => {
            work.outcome = phase;
            None
        }
    };
    if work.step.action == "mkdir" && work.outcome == Outcome::Succeeded && work.result.is_some() {
        return bind_directory(root, s, &actual, work, title);
    }
    let mut found = false;
    let mut prior = None;
    let mut versions = BTreeMap::new();
    let mut clear = moved.is_some_and(|(intent, item)| {
        intent.action == "move-local" && item.kind == crate::SyncedKind::Folder
    });
    read_rows(root, s, |row| {
        // A move receipt confirms a coordinate, not a transfer. Preserve
        // the independently observed provider bytes across that rename.
        if intent.action == "move"
            && let Some((account, next)) = &mut title
            && let Row::Titles { owner, entries } = &row
            && owner == *account
            && let Some(old) = entries
                .iter()
                .find(|e| e.drive == next.drive && e.id == next.id && e.mapped_inode.is_some())
        {
            next.pending = old.pending;
            if old.pending.is_some() {
                next.mapped_inode = old.mapped_inode;
            }
        }
        clear |= matches!(&row,Row::Mirror(t) if t.restored_by(restored));
        if let Some((intent, result)) = moved
            && let Row::Titles { owner, entries } = &row
            && owner == intent.account.as_str()
            && entries.iter().any(|e| {
                e.drive == intent.drive
                    && e.id == result.id.as_str()
                    && (e.names.len() > 1
                        || e.pending.is_some()
                        || e.displaced.is_some()
                        || e.observed_move.is_some())
            })
        {
            clear = true;
        }
        // Keep the full exact attempt evidence, while allowing a fresh
        // timestamp for the same proven material update on retry.
        if link.is_some()
            && actual.intent.action == "update"
            && let Row::Observed(e) = &row
            && e.step.action == "update"
            && e.account == actual.intent.account.as_str()
            && e.drive == work.drive
            && e.step.item == work.step.item
            && let Some(version) = e.version
        {
            versions.insert(e.plan.clone(), version);
        }
        match row {
            Row::Operation(earlier) if earlier.id == actual.id => {
                if prior.replace(earlier).is_some() {
                    return Err("mass.duplicate".into());
                }
            }
            Row::Observed(e) if Some(&e.plan) == link.as_ref() && e.drive == work.drive => {
                if !found || e.at >= work.observed {
                    work.observed = e.at;
                    work.tick = e.tick;
                }
                work.plan = Some(e.plan);
                found = true;
            }
            _ => {}
        }
        Ok(())
    })?;
    if let Some(previous) = prior {
        if matches!(previous.outcome, Outcome::Succeeded | Outcome::Cancelled) {
            return Ok(None);
        }
        if let Some(key) = link {
            if !found
                || previous.proof != work.proof
                || previous.plan.as_ref().is_some_and(|p| {
                    p != &key
                        && !matches!((versions.get(p),versions.get(&key)),(Some(a),Some(b)) if a==b)
                })
                || (!previous.drive.is_empty() && previous.drive != work.drive)
            {
                return Err("mass.rebind".into());
            }
            if previous.attempt == work.attempt {
                work.outcome = previous.outcome;
            }
        } else {
            work.inherit(&previous)?;
        }
    } else if !found {
        // No guessed joins for old profiles or for operations that were
        // never part of a counted plan. Preserve relevant explicit outcomes.
        if link.is_some() {
            return Err("mass.unbound".into());
        }
        // A restore into a vacant name can have no linked download
        // observation. Retire the timers without inventing a work row.
        return if clear || title.is_some() || local_tag.is_some() {
            replace_work(root, s, None, restored, title, moved, local_tag).map(Some)
        } else {
            Ok(None)
        };
    }
    replace_work(root, s, Some(work), restored, title, moved, local_tag).map(Some)
}

/// Bind a pending native parent only to its own confirmed directory.
/// A path reused by a different inode or a later creation cannot rebind it.
fn bind_directory(
    root: &Path,
    s: &Seal,
    op: &Operation,
    work: Work,
    title: Option<(&str, TitleRecord)>,
) -> Result<Option<Prepared>> {
    storage::protect(root, 3 << 20)?.allocate_at(root, 3 << 20, |volume| {
        let mut out = Output::new(root, volume, s.clone())?;
        let mut changed = false;
        let mut folders = BTreeSet::new();
        let mut seen = BTreeSet::new();
        read_rows(root, s, |row| match row {
            Row::Observed(mut event) => {
                if let Some((device, inode)) = event.step.local_parent
                    && event.folder.is_none()
                    && event.account == work.account
                    && event.drive == work.drive
                    && Path::new(&event.step.to).parent() == Some(op.intent.path.as_path())
                    && op.intent.revision == format!("directory/1/{device}/{inode}")
                {
                    event.folder.clone_from(&work.result);
                    changed = true;
                }
                discover(&mut out, event, &mut seen, &mut folders)
            }
            Row::Titles { owner, mut entries } => {
                if let Some((account, next)) = &title
                    && owner == *account
                {
                    entries.retain(|e| e.drive != next.drive || e.id != next.id);
                }
                if entries.is_empty() {
                    return Ok(());
                }
                out.push(&Row::Titles { owner, entries })
            }
            other => out.push(&other),
        })?;
        if changed {
            out.seal.folders = folders.len();
            out.push(&Row::Operation(work))?;
        }
        // A newly created directory may not have any observed children.
        // Persist its own receipt without inventing a linked operation.
        if let Some((owner, next)) = title {
            out.push(&Row::Titles {
                owner: owner.to_owned(),
                entries: vec![next],
            })?;
        } else if !changed {
            return Ok(None);
        }
        out.stage().map(Some)
    })
}

fn replace_work(
    root: &Path,
    s: &Seal,
    work: Option<Work>,
    restored: Option<(&str, &str)>,
    title: Option<(&str, TitleRecord)>,
    moved: Option<(
        &revolution_drive_application::ports::Intent,
        &crate::SyncedItem,
    )>,
    local_tag: Option<(&str, &str)>,
) -> Result<Prepared> {
    storage::protect(root, 3 << 20)?.allocate_at(root, 3 << 20, |volume| {
        let mut out = Output::new(root, volume, s.clone())?;
        read_rows(root, s, |row| match row {
            Row::Operation(ref old) if work.as_ref().is_some_and(|w| w.id == old.id) => Ok(()),
            Row::Mirror(ref t)
                if t.restored_by(restored)
                    || local_tag.is_some_and(|(owner, tag)| {
                        owner == t.owner && t.version == MassFile::pending_addition(tag)
                    }) =>
            {
                Ok(())
            }
            Row::LocalTitles { owner, mut entries } => {
                // Publication of a verified directory move also transports
                // still-unpaired physical sources. Only an ancestor bound
                // to this Drive ID and inode can explain a prefix change.
                if let Some((intent, folder)) = moved
                    && owner == intent.account.as_str()
                    && intent.action == "move-local"
                    && folder.kind == crate::SyncedKind::Folder
                {
                    for entry in &mut entries {
                        if let Some(depth) = entry.ancestors.iter().position(|(_, inode, id)| {
                            *inode == folder.local_inode
                                && id.as_deref() == Some(folder.id.as_str())
                        }) {
                            let path = Path::new(&entry.path);
                            let prefix = path.ancestors().nth(depth + 1).ok_or("mass.titles")?;
                            let next = folder.path.join(path.strip_prefix(prefix)?);
                            entry.path = next.to_str().ok_or("mass.titles")?.to_owned();
                            entry.selection = folder.selection.to_string();
                            entry.ancestors.truncate(depth + 1);
                        }
                    }
                }
                entries.retain(|entry| Some((owner.as_str(), entry.tag.as_str())) != local_tag);
                if entries.is_empty() {
                    return Ok(());
                }
                out.push(&Row::LocalTitles { owner, entries })
            }
            Row::Titles { owner, mut entries } => {
                if let Some((intent, saved)) = moved
                    && owner == intent.account.as_str()
                    && let Some(entry) = entries
                        .iter_mut()
                        .find(|e| e.drive == intent.drive && e.id == saved.id.as_str())
                {
                    if intent.action != "move-local" || entry.mapped_inode.is_none() {
                        entry.pending = None;
                    }
                    entry.creation_echo = None;
                    entry.displaced = None;
                    entry.observed_move = None;
                    entry.mapped_inode = entry.pending.and(entry.mapped_inode);
                    if let Some((leaf, raw)) = entry.names.first()
                        && Some(raw) == intent.provider_name.as_ref()
                        && let Some(mapped) = intent.path.file_name().and_then(|v| v.to_str())
                    {
                        if leaf == mapped {
                            entry.names.truncate(1);
                        } else if intent.action == "move-local"
                            && let Some((_, prior)) = entry.names.last()
                        {
                            // Interrupted swap. Only the local coordinate
                            // changes on the temporary leg.
                            let alias = (mapped.to_owned(), prior.clone());
                            entry.names.truncate(1);
                            entry.names.push(alias);
                        }
                    }
                }
                if let Some((account, next)) = &title
                    && owner == *account
                {
                    entries.retain(|e| e.drive != next.drive || e.id != next.id);
                }
                if entries.is_empty() {
                    return Ok(());
                }
                out.push(&Row::Titles { owner, entries })
            }
            other => out.push(&other),
        })?;
        if let Some((owner, next)) = title {
            out.push(&Row::Titles {
                owner: owner.to_owned(),
                entries: vec![next],
            })?;
        }
        if let Some(work) = work {
            out.push(&Row::Operation(work))?;
        }
        out.stage()
    })
}

/// Only a result for the claimed kind of operation can advance the
/// incident. In particular a local stat is never a Drive upload receipt.
fn late_evidence(
    current: &Operation,
    id: &DriveItemId,
    mappings: &[Mapping],
    local: Option<&LocalMetadata>,
    provider: Option<&DriveItem>,
) -> bool {
    use crate::SyncedKind;
    let intent = &current.intent;
    let digest = intent.digest.as_ref().filter(|v| !v.is_empty());
    if let Some(item) = provider {
        if item.id != *id
            || !mappings.is_empty()
            || local.is_some()
            || intent.provider_name.as_ref() != Some(&item.name)
            || intent
                .parent
                .as_ref()
                .is_none_or(|parent| item.parents.as_slice() != std::slice::from_ref(parent))
        {
            return false;
        }
        let matches_file =
            matches!(&item.kind,ItemKind::File{md5:Some(hash),..} if digest==Some(hash));
        return match intent.action.as_str() {
            "stream-update" | "stream-create" => {
                matches_file
                    && matches!(&item.kind,ItemKind::File{size,..} if intent.revision.split_once(':').and_then(|(v,_)|v.parse::<u64>().ok())==Some(*size))
            }
            "stream-mkdir" => item.kind == ItemKind::Folder,
            "stream-move" | "stream-replace" | "restore" => intent.accepts_move_version(item),
            _ => false,
        };
    }
    match intent.action.as_str() {
        "stream-trash" => mappings.is_empty() && local.is_none(),
        "review-copy" => {
            mappings.is_empty()
                && digest.is_some()
                && local.is_some_and(|row| row.inode != 0 && !row.is_dir)
        }
        "remove-local" => matches!(mappings,[Mapping::Remove(key)] if key==id),
        "download" | "update" | "create" => {
            matches!(mappings,[Mapping::Save(row)] if row.id==*id && row.path==intent.path && row.kind!=SyncedKind::Folder && row.local_inode!=0 && digest.is_some() && row.remote_md5.as_ref()==digest)
        }
        "mkdir" | "mkdir-local" => {
            matches!(mappings,[Mapping::Save(row)] if row.id==*id && row.path==intent.path && row.kind==SyncedKind::Folder && row.local_inode!=0)
        }
        // The shared SQL checks validate the entire manifest and every child.
        "move" | "move-local" | "trash" => !mappings.is_empty(),
        _ => false,
    }
}

/// A new mapping is evidence of this upload only if the physical source
/// and selection still agree with the captured intent and its baseline.
fn late_mapping(
    current: &Operation,
    original: Option<&crate::SyncedItem>,
    mappings: &[Mapping],
    local: Option<&LocalMetadata>,
) -> bool {
    use crate::SyncedKind;
    let [Mapping::Save(next)] = mappings else {
        return true;
    };
    let intent = &current.intent;
    match intent.action.as_str() {
        "update" => {
            let Some(source) = intent.source else {
                return false;
            };
            next.kind == SyncedKind::File
                && next.local_inode == source.inode
                && next.local_size == source.size
                && original.is_some_and(|prior| {
                    prior.kind == SyncedKind::File && prior.selection == next.selection
                })
                && local.is_none_or(|file| {
                    !file.is_dir
                        && file.device == source.device
                        && file.inode == source.inode
                        && file.size == source.size
                })
        }
        "create" => local.is_some_and(|file| intent.matches_creation_mapping(file, next)),
        "download" => original
            .is_none_or(|prior| prior.kind == next.kind && prior.selection == next.selection),
        "mkdir" => intent.route.last() == Some(&next.selection),
        _ => true,
    }
}

/// Reconcile a reply against the immutable row frozen at the alarm. This
/// path uses a read-only SQL snapshot. It cannot change queue, retry budget,
/// mapping, stream staging or the original detection window.
impl SqliteSyncState {
    pub(crate) fn capture_late(&self, event: Event<'_>) -> Result<()> {
        let root = &self.lease.root;
        let (op, reply) = match event {
            Event::Pending(_) | Event::Link(..) => return Ok(()),
            Event::Phase(op, _) | Event::Result(op, ..) => (op, event),
        };
        // A busy writer, ordinary validation error or a manual pause is
        // not a reason to take the late-result path. Wait only for observers
        // which were already publishing at the time of this reply.
        if !Installation::load(root)?.mass_held() {
            for entry in std::fs::read_dir(root.join(REQUESTS))? {
                let path = entry?.path();
                match storage::existing_lock(&path) {
                    Ok(file) => file.lock_shared()?,
                    Err(e) if path.try_exists()? => return Err(e),
                    Err(_) => {}
                }
            }
            if !Installation::load(root)?.mass_held() {
                return Ok(());
            }
        }
        let priority = storage::existing_lock(&root.join("locks/observe"))?;
        priority.lock_shared()?;
        let db = self.connection.lock().map_err(|_| "mass.sql")?;
        let authority = storage::existing_lock(&root.join("locks/authority"))?;
        authority.lock()?;
        let mut p = Installation::load(root)?;
        if p.id != self.lease.owner || !p.mass_held() || p.committing.is_some() {
            return Ok(());
        }
        let Some(seal) = p.activity.as_ref() else {
            return Ok(());
        };
        // An observer waiting behind this already frozen incident still
        // vetoes every grant. It cannot revoke a read-only SQL receipt.
        check_seal(root, &p, true)?;
        self.lease.validate_files(&p, false)?;
        let Ok(current) = journal::lookup(&db, op) else {
            return Ok(());
        };
        if current.phase != "sending"
            || op.attempts.checked_add(1) != Some(current.attempts)
            || !matches!(op.phase.as_str(), "queued" | "retry" | "uncertain")
        {
            return Ok(());
        }
        let mut candidate = Work::new(&current, profile::now()?, None)?;
        let mut found = false;
        read_rows(root, seal, |row| {
            if let Row::Operation(prior) = row
                && prior.id == current.id
                && prior.attempt == current.attempts
                && prior.patch == candidate.patch
                && prior.reserved == candidate.reserved
                && prior.proof == candidate.proof
                && matches!(prior.outcome, Outcome::InFlight | Outcome::Uncertain)
            {
                candidate.inherit(&prior)?;
                candidate.at_alarm = Some(prior.at_alarm.unwrap_or(prior.outcome));
                found = match reply {
                    Event::Phase(_, phase) => {
                        prior.outcome != phase && prior.outcome == Outcome::InFlight
                    }
                    Event::Result(..) => true,
                    _ => false,
                };
            }
            Ok(())
        })?;
        if !found {
            return Ok(());
        }
        match reply {
            Event::Result(_, id, mappings, local, provider, _) => {
                if current.intent.item.as_ref().or(current.planned.as_ref()) != Some(id)
                    || !late_evidence(&current, id, mappings, local, provider)
                {
                    return Ok(());
                }
                let Ok(original) = journal::receipt_baseline(&db, op, &current, id, mappings)
                else {
                    return Ok(());
                };
                if !late_mapping(&current, original.as_ref(), mappings, local) {
                    return Ok(());
                }
                if matches!(current.intent.action.as_str(), "move" | "move-local") {
                    let Some(old) = original else { return Ok(()) };
                    let mut roots = 0;
                    for mapping in mappings {
                        let Mapping::Save(new) = mapping else {
                            return Ok(());
                        };
                        if new.id != *id {
                            continue;
                        }
                        roots += 1;
                        if roots > 2 {
                            return Ok(());
                        }
                        if roots == 1 && current.intent.digest.is_none() {
                            let mut expected = old.clone();
                            expected.selection = new.selection.clone();
                            expected.path.clone_from(&new.path);
                            if &expected != new {
                                return Ok(());
                            }
                        } else if new.kind == crate::SyncedKind::File
                            && (old.remote_md5 != new.remote_md5
                                || old.local_inode != new.local_inode
                                || old.local_size != new.local_size)
                        {
                            return Ok(());
                        }
                    }
                }
                candidate.record(id, mappings, local, provider);
            }
            Event::Phase(_, outcome) => {
                match outcome {
                    Outcome::Uncertain => {}
                    Outcome::Cancelled if current.intent.action == "remove-local" => {}
                    Outcome::Deferred | Outcome::Rejected
                        if op.budgeted() && op.phase != "uncertain" => {}
                    _ => return Ok(()),
                }
                candidate.outcome = outcome
            }
            _ => return Ok(()),
        }
        let mut staged = replace_work(root, seal, Some(candidate), None, None, None, None)?;
        staged.seal.revision = seal.revision.checked_add(1).ok_or("mass.revision")?;
        arm(root, &p)?;
        receipt(root, &mut p, staged)
    }
}

/// A binary read can precede any SQL mutation. Keep the attempt independent
/// of the queue, including the read of a displaced version before an upload.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
enum Reception {
    InFlight,
    Verified(String),
    Invalid,
    Uncertain,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Transfer {
    attempt: String,
    account: String,
    drive: String,
    item: String,
    path: String,
    source: String,
    prior: Option<String>,
    plan: Option<String>,
    step: Option<Step>,
    operation: Option<String>,
    review: Option<String>,
    displaced: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tick: Option<u64>,
    started: u64,
    finished: Option<u64>,
    at_alarm: Option<Reception>,
    outcome: Reception,
}
impl Transfer {
    fn new(a: DownloadAttempt<'_>) -> Result<Self> {
        let path = a.path.to_str().ok_or("mass.path")?;
        if a.drive.is_empty() || !matches!(a.item.kind, ItemKind::File { .. }) {
            return Err("mass.download".into());
        }
        let source = version(a.item);
        let mut plan = None;
        let mut step = None;
        if let Some(p) = a.plan {
            let from = p.origin.as_deref().unwrap_or(a.drive);
            if from != a.drive
                || p.item.as_deref() != Some(a.item.id.as_str())
                || p.to != path
                || if a.displaced {
                    p.incoming || p.action != "update" || p.target != source
                } else {
                    !p.incoming
                        || !matches!(p.action.as_str(), "download" | "move-local")
                        || p.source != source
                }
            {
                return Err("mass.plan".into());
            }
            let record = Step::from(p);
            plan = Some(hash(&(a.account.as_str(), from, &record, p.members))?);
            step = Some(record);
        }
        Ok(Self {
            attempt: profile::id()?,
            account: a.account.to_string(),
            drive: a.drive.into(),
            item: a.item.id.to_string(),
            path: path.into(),
            source,
            prior: a.prior,
            plan,
            step,
            operation: a.operation.map(Into::into),
            review: a.review.map(|v| hash(&v)).transpose()?,
            displaced: a.displaced,
            started: profile::now()?,
            tick: None,
            finished: None,
            at_alarm: None,
            outcome: Reception::InFlight,
        })
    }
    fn complete(&mut self, outcome: Reception, held: bool) -> Result<()> {
        self.finished = Some(profile::now()?);
        self.at_alarm = held.then_some(Reception::InFlight);
        self.outcome = outcome;
        Ok(())
    }
}

/// One-use proof of the complete original attempt. No lock spans a GET.
struct PendingDownload<'a> {
    state: &'a SqliteSyncState,
    key: Option<(String, String)>,
}
impl DownloadReceipt for PendingDownload<'_> {
    fn finish(mut self: Box<Self>, digest: Option<String>) -> std::result::Result<(), PortError> {
        let outcome = digest.map_or(Reception::Invalid, Reception::Verified);
        self.settle(outcome).map_err(PortError::new)
    }
}
impl Drop for PendingDownload<'_> {
    fn drop(&mut self) {
        // Losing a future or receiving an isolation error proves neither
        // cancellation nor delivery. The durable fallback is still InFlight.
        if self.key.is_some() {
            let _ = self.settle(Reception::Uncertain);
        }
    }
}
impl PendingDownload<'_> {
    fn settle(&mut self, result: Reception) -> Result<()> {
        let (attempt, expected) = self.key.take().ok_or("mass.used")?;
        let root = &self.state.lease.root;
        let priority = storage::existing_lock(&root.join("locks/observe"))?;
        priority.lock_shared()?;
        let authority = storage::existing_lock(&root.join("locks/authority"))?;
        authority.lock()?;
        let mut p = Installation::load(root)?;
        if p.id != self.state.lease.owner || p.committing.is_some() {
            return Err("mass.owner".into());
        }
        check_seal(root, &p, true)?;
        self.state.lease.validate_files(&p, false)?;
        let seal = p.activity.as_ref().ok_or("mass.upgrade")?;
        let mut staged = storage::protect(root, 3 << 20)?.allocate_at(root, 3 << 20, |v| {
            let mut out = Output::new(root, v, seal.clone())?;
            let mut pending = Some(result);
            read_rows(root, seal, |mut row| {
                if let Row::Transfer(t) = &mut row
                    && t.attempt == attempt
                {
                    if t.outcome != Reception::InFlight || hash(t)? != expected {
                        return Err("mass.attempt".into());
                    }
                    t.complete(pending.take().ok_or("mass.duplicate")?, p.mass_held())?;
                    if !p.mass_held() && seal.timeline.is_some() {
                        t.tick = Some(self.state.clock()?.moment());
                    }
                }
                out.push(&row)
            })?;
            if pending.is_some() {
                return Err("mass.missing".into());
            }
            out.stage()
        })?;
        if p.mass_held() {
            staged.seal.revision = seal.revision.checked_add(1).ok_or("mass.revision")?;
        }
        arm(root, &p)?;
        receipt(root, &mut p, staged)
    }
}

impl SqliteSyncState {
    pub(crate) fn record_download(
        &self,
        attempt: DownloadAttempt<'_>,
    ) -> Result<Box<dyn DownloadReceipt + '_>> {
        let root = &self.lease.root;
        let authority = storage::existing_lock(&self.lock_dir.join("authority"))?;
        authority.try_lock()?;
        self.dispatch_locked().map_err(|_| "mass.paused")?;
        let mut p = Installation::load(root)?;
        let seal = p.activity.as_ref().ok_or("mass.upgrade")?;
        let transfer = Transfer::new(attempt)?;
        let clock = self.clock()?;
        let key = (transfer.attempt.clone(), hash(&transfer)?);
        let staged = storage::protect(root, 3 << 20)?.allocate_at(root, 3 << 20, |v| {
            let mut out = Output::new(root, v, seal.clone())?;
            read_rows(root, seal, |row| {
                if let Row::Transfer(t) = &row
                    && let Some(at) = t.finished
                    && !clock.recent(
                        transfer.started,
                        clock.rebase(seal, transfer.started, t.tick, at),
                        at,
                    )
                {
                    return Ok(());
                }
                if let Row::Transfer(t) = &row
                    && t.attempt == transfer.attempt
                {
                    return Err("mass.duplicate".into());
                }
                out.push(&row)
            })?;
            out.push(&Row::Transfer(Box::new(transfer)))?;
            out.stage()
        })?;
        arm(root, &p)?;
        receipt(root, &mut p, staged)?;
        Ok(Box::new(PendingDownload {
            state: self,
            key: Some(key),
        }))
    }

    #[cfg(feature = "legacy-fixtures")]
    pub fn observe_after_window_fixture(
        &self,
        account: &AccountId,
        changes: &[(MassFile, Change)],
    ) -> std::result::Result<(), PortError> {
        self.observe_at(
            account,
            changes,
            Some(profile::now().map_err(PortError::new)? + TOTAL_WINDOW + 1),
        )
    }
}

/// Exclusive installation ownership proves there is no live sender. An
/// interrupted handoff can still have reached the provider.
pub(crate) fn settle_interrupted(root: &Path, p: &mut Installation) -> Result<()> {
    let Some(s) = p.activity.as_ref() else {
        return Ok(());
    };
    let mut pending = false;
    read_rows(root, s, |r| {
        pending |= match r {
            Row::Transfer(t) => t.outcome == Reception::InFlight,
            Row::Operation(w) => p.mass_held() && w.outcome == Outcome::InFlight,
            _ => false,
        };
        Ok(())
    })?;
    if !pending {
        return Ok(());
    }
    let mut staged = storage::protect(root, 3 << 20)?.allocate_at(root, 3 << 20, |v| {
        let mut out = Output::new(root, v, s.clone())?;
        read_rows(root, s, |mut r| {
            match &mut r {
                Row::Operation(w) if p.mass_held() && w.outcome == Outcome::InFlight => {
                    w.at_alarm = Some(Outcome::InFlight);
                    w.outcome = Outcome::Uncertain;
                }
                Row::Transfer(t) if t.outcome == Reception::InFlight => {
                    t.complete(Reception::Uncertain, p.mass_held())?
                }
                _ => {}
            }
            out.push(&r)
        })?;
        out.stage()
    })?;
    if p.mass_held() {
        staged.seal.revision = s.revision.checked_add(1).ok_or("mass.revision")?;
    }
    arm(root, p)?;
    receipt(root, p, staged)
}

pub(crate) fn reserve(root: &Path, p: &Installation) -> Result<()> {
    arm(root, p)
}

pub(crate) fn reseal(root: &Path, p: &Installation) -> Result<()> {
    storage::json(&root.join(DIR).join(READY), &witness(p)?, true)?;
    check_seal(root, p, true)
}

pub(crate) fn receipt(root: &Path, p: &mut Installation, work: Prepared) -> Result<()> {
    #[cfg(test)]
    if crate::segments::FAULT.get() == "mass-after-commit" {
        return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
    }
    storage::protect(root, 2 << 20)?.allocate_at(root, 2 << 20, |_| work.publish(root, p))
}

#[cfg(feature = "legacy-fixtures")]
impl crate::Profile {
    /// Age the single synthetic title change and its matching evidence together.
    pub fn age_title_fixture(root: &Path) -> Result<()> {
        let dir = storage::lease(root, false)?;
        dir.try_lock()?;
        let mut p = Installation::load(root)?;
        check(root, &p, true)?;
        if p.mass_held() || p.observations.len() != 1 {
            return Err("fixture.window".into());
        }
        let mut s = p.activity.clone().ok_or("fixture.empty")?;
        let delta = TOTAL_WINDOW + 1;
        arm(root, &p)?;
        p.observations[0].2 -= delta;
        let old = s.clone();
        s.timeline = None;
        s.first -= delta;
        s.at -= delta;
        storage::protect(root, 3 << 20)?.allocate_at(root, 3 << 20, |v| {
            let mut out = Output::new(root, v, s)?;
            read_rows(root, &old, |mut row| {
                match &mut row {
                    Row::Mirror(_) | Row::Titles { .. } | Row::LocalTitles { .. } => {}
                    Row::Observed(e) => {
                        e.at -= delta;
                        e.tick = None;
                    }
                    Row::Tree { at, tick, .. } => {
                        *at -= delta;
                        *tick = None;
                    }
                    Row::Transfer(t) => {
                        t.tick = None;
                        t.started = t.started.saturating_sub(delta);
                        t.finished = t.finished.map(|time| time.saturating_sub(delta));
                    }
                    Row::Operation(op) => {
                        op.observed -= delta;
                        op.tick = None;
                    }
                }
                out.push(&row)
            })?;
            out.finish(&mut p)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Profile;
    use revolution_drive_application::{
        mass_changes::MassStatus,
        ports::{Intent, Journal},
    };
    use revolution_drive_domain::DriveItemId;
    use std::{fs, process::Command, sync::Arc};

    fn files(drive: &str, n: usize, change: Change) -> Vec<(MassFile, Change)> {
        (0..n)
            .map(|i| {
                let mut file = MassFile::item(drive, &DriveItemId::new(i.to_string())).unwrap();
                file.plan = Some(Arc::new(PlannedChange {
                    origin: None,
                    members: None,
                    local_parent: None,
                    local_source: None,
                    manifest: None,
                    complete: true,
                    action: "move".into(),
                    incoming: false,
                    item: Some(i.to_string()),
                    parent: Some("parent".into()),
                    from: format!("folder/{i}"),
                    to: format!("dest/{i}"),
                    source: format!("source-{i}"),
                    target: format!("target-{i}"),
                    name: Some(i.to_string()),
                }));
                (file, change)
            })
            .collect()
    }
    fn batch(owner: &str, n: usize, kind: Change) -> MirrorBatch {
        MirrorBatch {
            titles: Default::default(),
            omitted: Default::default(),
            deferred: Some(Default::default()),
            owner: AccountId::new(owner),
            files: files("drive", n, kind),
            steps: (0..n)
                .map(|i| revolution_drive_application::mass_changes::MirrorStep {
                    subject: Some(i.to_string()),
                    version: [i as u8; 32],
                    protected: kind != Change::Addition,
                    members: i..i + 1,
                })
                .collect(),
        }
    }

    #[test]
    fn mirror_delay_is_per_version_across_reopen_and_clock_discontinuity() {
        private_volume!();
        for delay in [0, 10, 30, 60, 90] {
            let tmp = tempfile::tempdir().unwrap();
            let at = SECOND - 1;
            let mut scan = batch("one", 2, Change::Replacement);
            let mut check = |boot: &str, t: u64, version: u8, expected: &[u8]| {
                scan.steps[0].version = [version; 32];
                let mut state = Profile::initialize(tmp.path()).unwrap().0;
                state.mirror_clock_fixture(boot, t, delay);
                let held = state.observe_mirror(&[&scan]).unwrap();
                assert_eq!(held[0], expected.iter().map(|n| [*n; 32]).collect());
                state.mirror_wait(&scan.owner).unwrap()
            };
            if delay == 0 {
                assert_eq!(check("a", at, 0, &[]), None);
                continue;
            }
            let end = at + SECOND * u64::from(delay);
            let both = &[0, 1];
            assert_eq!(
                check("a", at, 0, both),
                Some(std::time::Duration::from_secs(delay.into()))
            );
            assert_eq!(
                check("a", end - 1, 0, both),
                Some(std::time::Duration::from_nanos(1))
            );
            check("a", end - 1, 2, &[1, 2]);
            check("a", end, 0, &[0]);
            check("a", end + 1, 0, &[0]);
            check("b", end * 3, 0, both);
            check("b", 1, 0, both);
            check("b", end + 1, 0, &[]);
        }
    }

    #[test]
    fn mirror_first_detection_and_completed_evidence_survive_wall_time_jumps() {
        private_volume!();
        for elapsed in [30, 61] {
            let tmp = tempfile::tempdir().unwrap();
            let state = Profile::initialize(tmp.path()).unwrap().0;
            let mut p = Installation::load(tmp.path()).unwrap();
            let db = state.connection.lock().unwrap();
            let prior = batch("prior", 49, Change::Deletion);
            let done = batch("completed", 1, Change::Addition);
            let new = batch("new", if elapsed == 30 { 1 } else { 50 }, Change::Deletion);
            let base = profile::now().unwrap();
            for (t, wall, batches) in [
                (0, base, vec![&prior, &done]),
                (elapsed, base + 3600, vec![&prior, &new]),
            ] {
                let mut scan = Scan {
                    batches: &batches,
                    other: Vec::new(),
                    waiting: Vec::new(),
                };
                arm(tmp.path(), &p).unwrap();
                snapshot(
                    tmp.path(),
                    &mut p,
                    &db,
                    &mut scan,
                    wall,
                    &Clock {
                        epoch: "same".into(),
                        tick: t * SECOND,
                        delay: 90,
                    },
                    false,
                )
                .unwrap();
            }
            let seal = p.activity.as_ref().unwrap();
            assert!(p.mass_held());
            assert_eq!(seal.accounts, if elapsed == 30 { 3 } else { 1 });
            assert_eq!(seal.first, if elapsed == 30 { base } else { base + 3600 });
            let mut seen = 0;
            read_rows(tmp.path(), seal, |r| {
                if let Row::Observed(e) = r
                    && e.account != "new"
                {
                    assert_eq!(e.at, base);
                    assert_eq!(e.context, elapsed > 60);
                    seen += 1;
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(seen, if elapsed == 30 { 50 } else { 49 });
        }
    }

    #[test]
    fn mirror_legacy_age_and_expired_context_survive_rearming() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let state = Profile::initialize(tmp.path()).unwrap().0;
        let mut p = Installation::load(tmp.path()).unwrap();
        let db = state.connection.lock().unwrap();
        let legacy = batch("old", 199, Change::Addition);
        let one = batch("one", 1, Change::Addition);
        let prior = batch("prior", 49, Change::Deletion);
        let alarm = batch("alarm", 50, Change::Deletion);
        let base = profile::now().unwrap();
        for (t, epoch, batches) in [
            (0, "a", vec![&legacy]),
            (59, "a", vec![]),
            (61, "a", vec![&one]),
            (63, "a", vec![&prior]),
            (124, "a", vec![&prior]),
            (125, "b", vec![&prior, &alarm]),
        ] {
            let mut scan = Scan {
                batches: &batches,
                other: Vec::new(),
                waiting: Vec::new(),
            };
            arm(tmp.path(), &p).unwrap();
            snapshot(
                tmp.path(),
                &mut p,
                &db,
                &mut scan,
                base + t,
                &Clock {
                    epoch: epoch.into(),
                    tick: (120 + t) * SECOND,
                    delay: 90,
                },
                t == 0,
            )
            .unwrap();
            assert_eq!(p.mass_held(), t == 125);
            if t == 61 {
                assert_eq!(p.observations.len(), 1);
            }
        }
        let seal = p.activity.unwrap();
        assert_eq!((seal.first, seal.accounts), (base + 125, 1));
    }

    #[test]
    fn mirror_upgrade_and_absent_owner_keep_original_window() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let state = Profile::initialize(tmp.path()).unwrap().0;
        let mut p = Installation::load(tmp.path()).unwrap();
        let db = state.connection.lock().unwrap();
        let a = batch("a", 49, Change::Deletion);
        let b = batch("b", 1, Change::Deletion);
        let c = batch("c", 50, Change::Deletion);
        let base = profile::now().unwrap();
        for (t, epoch, batches) in [
            (0, "boot", vec![]),
            (59, "boot", vec![&a, &b]),
            (60, "restart", vec![&b]),
            (121, "restart", vec![&b]),
            (122, "restart", vec![&a, &c]),
        ] {
            let mut scan = Scan {
                batches: &batches,
                other: if t == 0 {
                    a.files.iter().map(|(f, k)| (&a.owner, f, *k)).collect()
                } else {
                    vec![]
                },
                waiting: vec![],
            };
            arm(tmp.path(), &p).unwrap();
            snapshot(
                tmp.path(),
                &mut p,
                &db,
                &mut scan,
                base + t,
                &Clock {
                    epoch: epoch.into(),
                    tick: if t < 60 {
                        (t + 120) * SECOND
                    } else {
                        (t - 60) * SECOND
                    },
                    delay: 90,
                },
                t == 0,
            )
            .unwrap();
            assert_eq!(p.mass_held(), t == 122);
            if t == 59 {
                assert_eq!(scan.waiting[0].len(), 49);
                assert_eq!(p.observations.len(), 50);
            }
            if t == 121 {
                assert!(p.observations.is_empty());
            }
        }
        let seal = p.activity.unwrap();
        assert_eq!((seal.first, seal.accounts), (base + 122, 1));
    }

    #[test]
    fn mirror_clean_scan_ends_import_and_partial_rollback_rearms() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let mut state = Profile::initialize(tmp.path()).unwrap().0;
        let a = batch("a", 49, Change::Deletion);
        let empty = batch("a", 0, Change::Deletion);
        let b = batch("b", 1, Change::Deletion);
        let mut p = Installation::load(tmp.path()).unwrap();
        let base = profile::now().unwrap();
        for (t, batches) in [(0, vec![]), (10, vec![&empty]), (40, vec![&a, &b])] {
            let mut scan = Scan {
                batches: &batches,
                other: if t == 0 {
                    a.files.iter().map(|(f, c)| (&a.owner, f, *c)).collect()
                } else {
                    vec![]
                },
                waiting: vec![],
            };
            arm(tmp.path(), &p).unwrap();
            snapshot(
                tmp.path(),
                &mut p,
                &state.connection.lock().unwrap(),
                &mut scan,
                base + t,
                &Clock {
                    epoch: "stable".into(),
                    tick: t * SECOND,
                    delay: 30,
                },
                t == 0,
            )
            .unwrap();
            assert_eq!(p.mass_held(), t == 40);
        }
        drop(state);
        let tmp = tempfile::tempdir().unwrap();
        state = Profile::initialize(tmp.path()).unwrap().0;
        for (time, waiting) in [(10, 1), (35, 1), (30, 1), (40, 1), (59, 1), (60, 0)] {
            state.mirror_clock_fixture("stable", time * SECOND, 30);
            assert_eq!(state.observe_mirror(&[&b]).unwrap()[0].len(), waiting);
        }
    }

    #[test]
    fn mirror_rediscovery_does_not_extend_deletion_window() {
        private_volume!();
        for age in [30 * SECOND, 30 * SECOND + 1] {
            let tmp = tempfile::tempdir().unwrap();
            let mut state = Profile::initialize(tmp.path()).unwrap().0;
            let first = batch("one", 49, Change::Deletion);
            let last = batch("two", 1, Change::Deletion);
            state.mirror_clock_fixture("boot", SECOND - 1, 30);
            assert_eq!(state.observe_mirror(&[&first]).unwrap()[0].len(), 49);
            state.mirror_clock_fixture("boot", SECOND - 1 + age, 30);
            let r = state.observe_mirror(&[&first, &last]);
            let p = Installation::load(tmp.path()).unwrap();
            assert_eq!(p.mass_held(), age == 30 * SECOND);
            if p.mass_held() {
                assert!(r.is_err());
                let MassStatus::Alarm(c) = p.mass_status() else {
                    panic!()
                };
                assert_eq!(c.by_rule, [50, 0, 50, 0, 0]);
            } else {
                assert_eq!(
                    r.unwrap().iter().map(Waiting::len).collect::<Vec<_>>(),
                    [0, 1]
                );
                let c = revolution_drive_application::mass_changes::evaluate(
                    &p.observations,
                    p.activity.unwrap().at,
                )
                .unwrap();
                assert_eq!(c.by_rule, [50, 0, 1, 0, 0]);
                assert_eq!(c.categories[2], 50);
            }
        }
    }

    fn pending(state: &SqliteSyncState) -> Operation {
        state
            .enqueue(Intent::provider(
                &AccountId::new("third"),
                "stream-trash",
                Some(&DriveItemId::new("unrelated")),
                Some(&DriveItemId::new("parent")),
                "safe",
            ))
            .unwrap()
    }

    #[test]
    fn folder_receipt_follows_member_versions_even_within_one_second() {
        private_volume!();
        for first in [100, 159] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let state = Profile::initialize(root).unwrap().0;
            let owner = AccountId::new("one");
            let id = DriveItemId::new("folder");
            let mut intent = Intent::provider(
                &owner,
                "stream-trash",
                Some(&id),
                Some(&DriveItemId::new("parent")),
                "name",
            );
            intent.digest = Some("tree\na\nb\nfolder".into());
            intent.revision = "stable-folder".into();
            let observe = |at, version: &str| {
                let mut files = vec![];
                for (key, stamp) in [("a", version), ("b", "unchanged")] {
                    let mut member = MassFile::item("d", &DriveItemId::new(key)).unwrap();
                    member.folder = Some(id.to_string());
                    member.member = Some((key.into(), stamp.into()));
                    files.push((member, Change::Deletion));
                }
                let plan = Arc::new(PlannedChange::intent(&intent).with_members(&files));
                files.reverse();
                assert_eq!(
                    PlannedChange::intent(&intent).with_members(&files).members,
                    plan.members
                );
                for (child, _) in &mut files {
                    child.plan = Some(plan.clone());
                }
                state.observe_at(&owner, &files, Some(at)).unwrap();
                plan
            };
            let old = observe(first, "rev1");
            let new = observe(159, "rev2");
            assert_ne!(old.members, new.members);
            let op = state.enqueue_observed(intent.clone(), "d", &new).unwrap();
            state.dispatch(&op).unwrap();
            state.confirm(&op, &id, &[]).unwrap();
            let validate = |expired: bool| {
                let mut prior = None;
                let mut latest = None;
                let mut successors = vec![];
                let mut receipt = None;
                let seal = Installation::load(root).unwrap().activity.unwrap();
                read_rows(root, &seal, |entry| {
                    match entry {
                        Row::Observed(row) if row.identity == "a" => {
                            let version = row.member.unwrap().1;
                            if version == "rev1" {
                                assert!(prior.replace(row.plan).is_none());
                            } else {
                                assert_eq!(version, "rev2");
                                assert!(latest.replace(row.plan).is_none());
                            }
                        }
                        Row::Observed(row) if row.identity == "b" => successors.push(row.plan),
                        Row::Operation(work) => {
                            assert!(receipt.replace(work).is_none());
                        }
                        _ => {}
                    }
                    Ok(())
                })
                .unwrap();
                let result = receipt.unwrap();
                assert_eq!(result.id, op.id);
                assert_eq!(result.outcome, Outcome::Succeeded);
                assert_eq!(result.observed, 159);
                assert_eq!(result.plan, latest);
                assert_ne!(result.plan, prior);
                assert_eq!(prior.is_none(), expired);
                assert_eq!(successors.len(), if expired { 1 } else { 2 });
                assert!(successors.contains(&latest.unwrap()));
                if let Some(key) = prior {
                    assert!(successors.contains(&key));
                }
            };
            validate(false);
            assert!(
                state
                    .observe_at(&owner, &files("d", 50, Change::Deletion), Some(161))
                    .is_err()
            );
            drop(state);
            assert!(Profile::open(root).is_err());
            validate(first == 100);
        }
    }

    #[test]
    fn late_mirror_creation_rejects_a_retimed_mapping_before_accepting_the_receipt() {
        private_volume!();
        use revolution_drive_application::ports::{SyncStateStore, SyncedItem, SyncedKind};
        use std::time::{Duration, UNIX_EPOCH};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        let owner = AccountId::new("one");
        let parent = DriveItemId::new("parent");
        let id = DriveItemId::new("created");
        let local = LocalMetadata {
            device: 7,
            inode: 123,
            size: 11,
            is_dir: false,
            modified: UNIX_EPOCH,
        };
        let mut intent = Intent::provider(&owner, "create", None, Some(&parent), "file");
        intent.path = "file".into();
        intent.route = vec![parent.clone()];
        intent.source = Some((&local).into());
        intent.revision = format!("source:123:11:{:?}", local.modified);
        intent.digest = Some("digest".into());
        let op = state.bind(&state.enqueue(intent).unwrap(), &id).unwrap();
        state.dispatch(&op).unwrap();
        assert!(
            state
                .observe(&owner, &files("d", 50, Change::Deletion))
                .is_err()
        );
        let evidence = || Installation::load(root).unwrap().activity.unwrap();
        let alarm = evidence();
        let before = state.pending(&owner).unwrap();
        let mut row = SyncedItem {
            id: id.clone(),
            selection: parent,
            path: op.intent.path.clone(),
            kind: SyncedKind::File,
            remote_modified: UNIX_EPOCH,
            remote_md5: op.intent.digest.clone(),
            local_size: local.size,
            local_modified: local.modified + Duration::from_secs(1),
            local_inode: local.inode,
        };
        assert!(
            state
                .confirm_observed(&op, &id, &[Mapping::Save(row.clone())], Some(&local))
                .is_err()
        );
        assert_eq!(evidence().digest, alarm.digest);
        row.local_modified = local.modified;
        let mappings = [Mapping::Save(row)];
        for _ in 0..2 {
            assert!(
                state
                    .confirm_observed(&op, &id, &mappings, Some(&local))
                    .is_err()
            );
            assert_eq!(evidence().revision, alarm.revision + 1);
        }
        let mut count = 0;
        read_rows(root, &evidence(), |entry| {
            if let Row::Operation(work) = entry
                && work.id == op.id
            {
                assert_eq!(work.outcome, Outcome::Succeeded);
                assert_eq!(work.at_alarm, Some(Outcome::InFlight));
                count += 1;
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 1);
        assert!(state.items(&owner).unwrap().is_empty());
        assert_eq!(state.pending(&owner).unwrap(), before);
        assert!(state.check().is_err());
    }

    #[test]
    fn late_receipts_require_the_exact_result_even_during_another_detection() {
        private_volume!();
        use revolution_drive_application::ports::{SyncStateStore, SyncedItem, SyncedKind};
        use std::{sync::Barrier, time::UNIX_EPOCH};
        for action in ["download", "trash", "stream-update", "move-local", "update"] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let state = Profile::initialize(root).unwrap().0;
            let owner = AccountId::new("one");
            let parent = DriveItemId::new("root");
            let id = DriveItemId::new("object");
            let row = SyncedItem {
                id: id.clone(),
                selection: parent.clone(),
                path: "tree".into(),
                kind: if action == "trash" {
                    SyncedKind::Folder
                } else {
                    SyncedKind::File
                },
                remote_modified: UNIX_EPOCH,
                remote_md5: (action != "trash").then(|| "old".into()),
                local_size: 7,
                local_modified: UNIX_EPOCH,
                local_inode: 123,
            };
            state.upsert(&owner, &row).unwrap();
            let mut intent = Intent::provider(&owner, action, Some(&id), Some(&parent), "tree");
            intent.path = row.path.clone();
            intent.revision = row.revision();
            intent.digest = Some("digest".into());
            let mut mappings = Vec::new();
            if action == "trash" {
                let child = SyncedItem {
                    id: DriveItemId::new("child"),
                    path: "tree/file".into(),
                    kind: SyncedKind::File,
                    remote_md5: Some("child".into()),
                    local_inode: 124,
                    ..row.clone()
                };
                state.upsert(&owner, &child).unwrap();
                let (manifest, ids) = row.trash_manifest([&row, &child].into_iter());
                assert_eq!(ids.len(), 2);
                intent.digest = Some(manifest);
                mappings.extend(ids.into_iter().map(Mapping::Remove));
            } else if action == "move-local" {
                intent.path = "moved".into();
                intent.digest = None;
                mappings.push(Mapping::Save(SyncedItem {
                    path: intent.path.clone(),
                    ..row.clone()
                }));
            } else if action == "update" {
                intent.source = Some(revolution_drive_application::ports::MirrorSource {
                    device: 1,
                    inode: 234,
                    size: 11,
                });
                mappings.push(Mapping::Save(SyncedItem {
                    local_inode: 234,
                    local_size: 11,
                    remote_md5: intent.digest.clone(),
                    ..row.clone()
                }));
            } else if action == "download" {
                mappings.push(Mapping::Save(SyncedItem {
                    remote_md5: intent.digest.clone(),
                    local_inode: 234,
                    ..row.clone()
                }));
            } else {
                intent.revision = "7:0:file:base".into();
            }
            let op = state.enqueue(intent).unwrap();
            state.dispatch(&op).unwrap();
            assert!(
                state
                    .observe(&owner, &files("d", 50, Change::Deletion))
                    .is_err()
            );
            let before = state.pending(&owner).unwrap();
            let baselines = state.items(&owner).unwrap();
            let evidence = || Installation::load(root).unwrap().activity.unwrap();
            let alarm = evidence();
            assert_eq!(alarm.revision, 1);
            let mut provider = DriveItem {
                id: id.clone(),
                name: "tree".into(),
                kind: ItemKind::File {
                    size: 7,
                    md5: Some("digest".into()),
                },
                parents: vec![parent],
                modified: UNIX_EPOCH,
                capabilities: Default::default(),
            };
            assert!(state.preserved(&op).is_err());
            assert!(state.defer(&op).is_err());
            assert!(state.confirm(&op, &id, &[]).is_err());
            match action {
                "trash" => {
                    assert!(state.confirm(&op, &id, &mappings[..1]).is_err());
                    assert!(
                        state
                            .confirm(
                                &op,
                                &id,
                                &[
                                    Mapping::Remove(id.clone()),
                                    Mapping::Remove(DriveItemId::new("other"))
                                ]
                            )
                            .is_err()
                    );
                }
                "move-local" => assert!(
                    state
                        .confirm(
                            &op,
                            &id,
                            &[Mapping::Save(SyncedItem {
                                path: op.intent.path.clone(),
                                remote_md5: Some("foreign".into()),
                                ..row.clone()
                            })]
                        )
                        .is_err()
                ),
                "update" => {
                    let Mapping::Save(expected) = &mappings[0] else {
                        unreachable!()
                    };
                    for foreign in [
                        SyncedItem {
                            local_inode: 999,
                            ..expected.clone()
                        },
                        SyncedItem {
                            local_size: 12,
                            ..expected.clone()
                        },
                        SyncedItem {
                            selection: DriveItemId::new("other"),
                            ..expected.clone()
                        },
                        SyncedItem {
                            kind: SyncedKind::GoogleDoc,
                            ..expected.clone()
                        },
                    ] {
                        assert!(state.confirm(&op, &id, &[Mapping::Save(foreign)]).is_err());
                        assert_eq!(evidence().digest, alarm.digest);
                    }
                }
                "download" => assert!(
                    state
                        .confirm(&op, &id, &[Mapping::Save(row.clone())])
                        .is_err()
                ),
                _ => {
                    let local = LocalMetadata {
                        device: 1,
                        inode: 123,
                        size: 7,
                        is_dir: false,
                        modified: UNIX_EPOCH,
                    };
                    assert!(state.confirm_observed(&op, &id, &[], Some(&local)).is_err());
                    provider.name = "wrong".into();
                    assert!(state.confirm_provider(&op, &provider).is_err());
                    provider.name = "tree".into();
                    let mut different = provider.clone();
                    different.kind = ItemKind::File {
                        size: 42,
                        md5: Some("digest".into()),
                    };
                    assert!(state.confirm_provider(&op, &different).is_err());
                }
            }
            assert_eq!(evidence().digest, alarm.digest);
            let ready = Barrier::new(2);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let observer = Request::announce(root).unwrap();
                    ready.wait();
                    ready.wait();
                    observer.complete().unwrap();
                });
                ready.wait();
                for _ in 0..2 {
                    assert!(
                        if action == "stream-update" {
                            state.confirm_provider(&op, &provider)
                        } else {
                            state.confirm(&op, &id, &mappings)
                        }
                        .is_err()
                    );
                }
                ready.wait();
            });
            assert!(!root.join("maintenance.json").exists());
            assert_eq!(state.pending(&owner).unwrap(), before);
            assert_eq!(state.items(&owner).unwrap(), baselines);
            let updated = evidence();
            assert_eq!(updated.incident, alarm.incident);
            assert_eq!(updated.revision, 2, "{action}");
            let mut found = 0;
            read_rows(root, &updated, |entry| {
                if let Row::Operation(work) = entry {
                    assert_eq!(work.id, op.id);
                    assert_eq!(work.at_alarm, Some(Outcome::InFlight));
                    assert_eq!(work.outcome, Outcome::Succeeded);
                    assert_eq!(work.saved.len(), mappings.len());
                    assert_eq!(work.result_version.is_some(), action != "trash");
                    found += 1;
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(found, 1);
            assert!(state.check().is_err());
            drop(state);
            assert!(Profile::open(root).is_err());
            assert_eq!(evidence().digest, updated.digest);
        }
    }

    #[test]
    fn exclusive_restart_settles_interrupted_mirror_read_once() {
        private_volume!();
        if let Ok(phase) = std::env::var("RD_INTERRUPTED_READ") {
            let root = std::env::current_dir().unwrap();
            let state = Profile::open(&root).unwrap().0;
            let file = DriveItem {
                id: DriveItemId::new("download"),
                name: "copy".into(),
                kind: ItemKind::File { size: 5, md5: None },
                modified: std::time::UNIX_EPOCH,
                parents: vec![DriveItemId::new("parent")],
                capabilities: Default::default(),
            };
            let _guard = state
                .begin_download(DownloadAttempt {
                    account: &AccountId::new("owner"),
                    drive: "root",
                    item: &file,
                    path: Path::new("copy"),
                    prior: None,
                    plan: None,
                    operation: None,
                    review: None,
                    displaced: false,
                })
                .unwrap();
            if phase == "held" {
                assert!(
                    state
                        .observe(
                            &AccountId::new("peer"),
                            &files("team", 50, Change::Deletion)
                        )
                        .is_err()
                );
                assert!(matches!(
                    Profile::mass_status(&root, None),
                    Some(MassStatus::Alarm(_))
                ));
            }
            // Process exit without dropping the receipt. No power-loss claim.
            std::process::exit(83);
        }
        for phase in ["held", "normal"] {
            let tmp = crate::test_volume::home();
            let root = tmp.path();
            drop(Profile::initialize(root).unwrap());
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "mass::tests::exclusive_restart_settles_interrupted_mirror_read_once",
                ])
                .env("RD_INTERRUPTED_READ", phase)
                .current_dir(root)
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(83));
            let read = || {
                let p = Installation::load(root).unwrap();
                check(root, &p, true).unwrap();
                let seal = p.activity.unwrap();
                let mut transfer = None;
                read_rows(root, &seal, |row| {
                    if let Row::Transfer(t) = row {
                        assert!(transfer.replace(t).is_none());
                    }
                    Ok(())
                })
                .unwrap();
                (seal, transfer.unwrap())
            };
            let (before, t) = read();
            assert!(t.outcome == Reception::InFlight && t.finished.is_none());
            let held = phase == "held";
            assert_eq!(before.revision, u64::from(held));
            let mut last = None;
            for _ in 0..2 {
                let open = Profile::open(root);
                assert_eq!(open.is_err(), held);
                if let Ok((state, _)) = open {
                    state.check_dispatch().unwrap();
                }
                let (s, current) = read();
                assert_eq!(s.revision, if held { 2 } else { 0 });
                assert_eq!(s.incident, before.incident);
                assert_eq!(s.rules, before.rules);
                assert_eq!(current.attempt, t.attempt);
                assert!(current.outcome == Reception::Uncertain && current.finished.is_some());
                assert!(current.at_alarm == held.then_some(Reception::InFlight));
                if let Some(previous) = last.replace(s.digest.clone()) {
                    assert_eq!(s.digest, previous);
                }
            }
        }
    }

    #[test]
    fn exact_window_across_processes_keeps_queue_separate() {
        private_volume!();
        if std::env::var_os("RD_MASS_SECOND").is_some() {
            let root = std::env::current_dir().unwrap();
            let state = Profile::open(&root).unwrap().0;
            state
                .observe_at(
                    &AccountId::new("two"),
                    &files("shared", 79, Change::Move),
                    Some(160),
                )
                .unwrap();
            assert!(Profile::mass_status(&root, None).is_none());
            return;
        }
        for last in [160, 161] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let state = Profile::initialize(root).unwrap().0;
            let other = pending(&state);
            let one = AccountId::new("one");
            let additions = files("personal", 120, Change::Addition);
            for _ in 0..2 {
                state.observe_at(&one, &additions, Some(100)).unwrap();
            }
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "mass::tests::exact_window_across_processes_keeps_queue_separate",
                ])
                .env("RD_MASS_SECOND", "1")
                .current_dir(root)
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{output:?}"
            );
            let two = AccountId::new("two");
            let moved = files("shared", 80, Change::Move);
            let result = state.observe_at(&two, &moved[79..], Some(last));
            if last == 161 {
                result.unwrap();
                assert!(Profile::mass_status(root, None).is_none());
                state.check_dispatch().unwrap();
                continue;
            }
            assert!(result.is_err() && state.dispatch(&other).is_err());
            assert_eq!(
                state.pending(&other.intent.account).unwrap().as_slice(),
                std::slice::from_ref(&other)
            );
            assert!(state.pending(&two).unwrap().is_empty());
            drop(state);
            assert!(Profile::open(root).is_err());
            let p = Installation::load(root).unwrap();
            check(root, &p, true).unwrap();
            let seal = p.activity.unwrap();
            assert_eq!(
                (seal.first, seal.at, seal.revision, seal.folders, seal.rows),
                (100, 160, 1, 2, 201)
            );
            assert_eq!(seal.rules[0].1, 200);
            let mut keys = BTreeSet::new();
            let mut held = Vec::new();
            read_rows(root, &seal, |row| {
                match row {
                    Row::Observed(e) => {
                        assert!(keys.insert((e.account, e.drive, e.identity)));
                    }
                    Row::Mirror(_)
                    | Row::LocalTitles { .. }
                    | Row::Titles { .. }
                    | Row::Tree { .. }
                    | Row::Transfer(_) => {
                        panic!()
                    }
                    Row::Operation(w) => held.push((w.id, w.outcome, w.plan)),
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(held, [(other.id, Outcome::Held, None)]);
            assert_eq!(keys.len(), 200);
            assert!(keys.contains(&("two".into(), "shared".into(), "79".into())));
        }
    }

    #[test]
    fn every_discovery_survives_large_alarm_and_detects_damage() {
        private_volume!();
        for padding in [0, 1500] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let state = Profile::initialize(root).unwrap().0;
            let mut batch = files("shared", 1001, Change::Addition);
            for (file, _) in &mut batch {
                Arc::make_mut(file.plan.as_mut().unwrap())
                    .source
                    .push_str(&"v".repeat(padding));
            }
            batch.extend(files("shared", 30, Change::Extension));
            batch.push(batch[1000].clone());
            assert!(
                state
                    .observe_at(&AccountId::new("one"), &batch, Some(20))
                    .is_err()
            );
            drop(state);
            assert!(Profile::open(root).is_err());
            let p = Installation::load(root).unwrap();
            check(root, &p, true).unwrap();
            let s = p.activity.as_ref().unwrap();
            assert_eq!(s.rules.map(|r| r.1), [1001, 0, 0, 30, 30]);
            assert_eq!(s.categories, [1001, 0, 0, 30, 30, 0]);
            assert_eq!(s.rows, 1031);
            if padding != 0 {
                assert!(s.bytes > 1 << 20);
            }
            let mut got = BTreeSet::new();
            read_rows(root, s, |row| {
                let Row::Observed(e) = row else { panic!() };
                assert_eq!(e.account, "one");
                assert_eq!(e.drive, "shared");
                assert_eq!(e.step.target, format!("target-{}", e.identity));
                assert_eq!(e.step.to, format!("dest/{}", e.identity));
                assert!(got.insert((e.identity, e.kind, e.step.source)));
                Ok(())
            })
            .unwrap();
            let expected = batch
                .iter()
                .map(|(f, k)| {
                    (
                        f.identity.clone(),
                        *k as u8,
                        f.plan.as_ref().unwrap().source.clone(),
                    )
                })
                .collect::<BTreeSet<_>>();
            assert_eq!(got, expected);
            if padding == 0 {
                let mut changed = p;
                changed.activity.as_mut().unwrap().revision += 1;
                storage::json(&root.join("installation.json"), &changed, true).unwrap();
            } else {
                let data = root.join(DIR).join(DATA);
                let mut bytes = fs::read(&data).unwrap();
                bytes[100] ^= 1;
                fs::write(data, bytes).unwrap();
            }
            assert_eq!(
                Profile::mass_status(root, None),
                Some(MassStatus::Unavailable)
            );
            assert!(Profile::paused(root).unwrap() && Profile::open(root).is_err());
        }
    }

    #[test]
    fn interrupted_publication_vetoes_peer_and_restart() {
        private_volume!();
        for step in [
            "mass-announced",
            "mass-waiting",
            "mass-armed",
            "mass-synced",
            "mass-data",
            "mass-marker",
        ] {
            let tmp = tempfile::Builder::new()
                .prefix("rd-worker-")
                .tempdir()
                .unwrap();
            let root = tmp.path();
            let peer = Profile::initialize(root).unwrap().0;
            crate::checks::kill_at(root, step);
            assert!(peer.check_dispatch().is_err());
            drop(peer);
            for _ in 0..2 {
                assert!(Profile::open(root).is_err() && Profile::paused(root).unwrap());
                assert_eq!(
                    Profile::mass_status(root, None),
                    Some(MassStatus::Unavailable)
                );
            }
        }
    }

    #[test]
    fn decisions_do_not_conflate_local_preservation_deferral_or_rejection() {
        private_volume!();
        use revolution_drive_application::ports::UploadFailure;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        let owner = AccountId::new("one");
        let mut expected = std::collections::BTreeMap::new();
        for (i, (action, outcome)) in [
            ("remove-local", Outcome::Cancelled),
            ("stream-trash", Outcome::Deferred),
            ("stream-update", Outcome::Rejected),
        ]
        .into_iter()
        .enumerate()
        {
            let id = DriveItemId::new(i.to_string());
            let mut intent = Intent::provider(
                &owner,
                action,
                Some(&id),
                Some(&DriveItemId::new("parent")),
                id.as_str(),
            );
            intent.drive = "d".into();
            let plan = Arc::new(PlannedChange::intent(&intent));
            let mut file = MassFile::item("d", &id).unwrap();
            file.plan = Some(plan.clone());
            state
                .observe(&owner, &[(file, Change::Replacement)])
                .unwrap();
            let op = state.enqueue_observed(intent, "d", &plan).unwrap();
            if i == 1 {
                state.defer(&op).unwrap();
            } else {
                state.dispatch(&op).unwrap();
                if i == 0 {
                    state.preserved(&op).unwrap();
                } else {
                    state
                        .upload_failed(
                            &op,
                            UploadFailure {
                                before_send: false,
                                rejected: true,
                                delay: 1,
                                permanent: false,
                            },
                        )
                        .unwrap();
                }
            }
            expected.insert(op.id, outcome);
        }
        assert!(
            state
                .observe(&owner, &files("another", 50, Change::Deletion))
                .is_err()
        );
        drop(state);
        assert!(Profile::open(root).is_err());
        let p = Installation::load(root).unwrap();
        check(root, &p, true).unwrap();
        read_rows(root, &p.activity.unwrap(), |row| {
            if let Row::Operation(work) = row {
                assert_eq!(work.attempt, 1);
                assert!(work.plan.is_some());
                assert_eq!(expected.remove(&work.id), Some(work.outcome));
            }
            Ok(())
        })
        .unwrap();
        assert!(expected.is_empty());
    }

    #[test]
    fn failed_receipt_publication_keeps_the_committed_result_and_stops_writes() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        let peer = Profile::open(root).unwrap().0;
        let owner = AccountId::new("third");
        let item = DriveItemId::new("unrelated");
        let intent = Intent::provider(
            &owner,
            "stream-trash",
            Some(&item),
            Some(&DriveItemId::new("parent")),
            "safe",
        );
        let mut file = MassFile::item("parent", &item).unwrap();
        let plan = Arc::new(PlannedChange::intent(&intent));
        file.plan = Some(plan.clone());
        state.observe(&owner, &[(file, Change::Deletion)]).unwrap();
        let op = state.enqueue_observed(intent, "parent", &plan).unwrap();
        state.dispatch(&op).unwrap();
        crate::segments::FAULT.set("mass-after-commit");
        let confirmed = state.confirm(&op, &item, &[]);
        crate::segments::FAULT.set("");
        confirmed.unwrap();
        assert!(!root.join("maintenance.json").exists());
        assert_eq!(root.join(DIR).join(READY).metadata().unwrap().len(), 0);
        let row: (String, String, i64) = state
            .connection
            .lock()
            .unwrap()
            .query_row(
                "SELECT phase,result_id,attempts FROM operations WHERE operation_id=?1",
                [&op.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(row, ("confirmed".into(), item.to_string(), 1));
        assert!(peer.begin_effect().is_err() && peer.dispatch(&op).is_err());
        drop((state, peer));
        assert!(Profile::open(root).is_err());
        assert_eq!(
            Profile::mass_status(root, None),
            Some(MassStatus::Unavailable)
        );
    }

    #[test]
    fn observer_death_during_final_validation_never_grants_handoff() {
        private_volume!();
        let dir = tempfile::Builder::new()
            .prefix("rd-worker-")
            .tempdir()
            .unwrap();
        let root = dir.path();
        let state = Profile::initialize(root).unwrap().0;
        let path = root.join("synthetic");
        fs::write(&path, b"saved").unwrap();
        crate::segments::FAULT.set("interrupt-before-handoff");
        if let Ok(_grant) = state.begin_effect() {
            fs::write(&path, b"changed").unwrap();
        }
        crate::segments::FAULT.set("");
        assert_eq!(fs::read(path).unwrap(), b"saved");
        assert_eq!(std::fs::read_dir(root.join(REQUESTS)).unwrap().count(), 1);
        assert!(state.begin_effect().is_err());
        drop(state);
        assert!(Profile::open(root).is_err());
    }

    #[test]
    fn only_a_surviving_maintenance_marker_stops_active_transfers() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let state = Profile::initialize(root).unwrap().0;
        let marker = root.join("maintenance.json");
        for abandoned in [false, true] {
            let maintenance = storage::lock(&root.join("locks/maintenance")).unwrap();
            maintenance.try_lock().unwrap();
            let authority = storage::lock(&root.join("locks/authority")).unwrap();
            authority.try_lock().unwrap();
            let record = Installation::load(root).unwrap();
            storage::json(&marker, &record.id, false).unwrap();
            assert!(state.begin_effect().is_err());
            assert!(!state.stop_transfer());
            assert!(!maintenance_pending(root, &record).unwrap());
            let request = Request::announce(root).unwrap();
            assert!(maintenance_pending(root, &record).unwrap());
            assert!(state.mass_notice().is_none());
            request.complete().unwrap();
            if !abandoned {
                fs::remove_file(&marker).unwrap();
            }
            drop(authority);
            drop(maintenance);
            assert_eq!(state.stop_transfer(), abandoned);
            assert_eq!(state.begin_effect().is_err(), abandoned);
            if !abandoned {
                state.maintain().unwrap();
            }
        }
    }

    #[test]
    fn unavailable_notification_opens_only_for_the_current_missing_evidence() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let state = Profile::initialize(root).unwrap().0;
        let path = root.join("installation.json");
        let bytes = fs::read(&path).unwrap();
        fs::write(&path, b"{").unwrap();
        let notice = state.mass_notice().unwrap();
        assert_eq!(notice.status, MassStatus::Unavailable);
        assert!(notice.incomplete);
        assert_eq!(
            Profile::mass_notice(root, Some(&notice.key)),
            Some(notice.clone())
        );
        assert!(Profile::mass_notice(root, Some("unrelated")).is_none());
        assert!(state.stop_transfer());
        fs::write(&path, bytes).unwrap();
        assert!(Profile::mass_notice(root, Some(&notice.key)).is_none());
        assert!(!state.stop_transfer());
    }

    #[test]
    fn live_observation_denies_new_grants_without_cancelling_existing_transfers() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let state = Profile::initialize(root).unwrap().0;
        let request = Request::announce(root).unwrap();
        assert!(state.begin_effect().is_err());
        assert!(!state.stop_transfer());
        request.complete().unwrap();
        assert!(!state.stop_transfer());
        state.begin_effect().unwrap();
        let abandoned = Request::announce(root).unwrap();
        drop(abandoned);
        assert!(state.stop_transfer());
        assert!(state.begin_effect().is_err());
    }

    #[test]
    fn exclusive_restart_can_only_mark_an_abandoned_handoff_uncertain() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let state = Profile::initialize(root).unwrap().0;
        let op = pending(&state);
        state.dispatch(&op).unwrap();
        assert!(
            state
                .observe(
                    &AccountId::new("other"),
                    &files("drive", 50, Change::Deletion)
                )
                .is_err()
        );
        let before = Installation::load(root).unwrap();
        assert_eq!(before.activity.as_ref().unwrap().revision, 1);
        assert!(Profile::open(root).is_err());
        assert_eq!(
            Installation::load(root).unwrap().activity.unwrap().revision,
            1
        );
        drop(state);
        for _ in 0..2 {
            assert!(Profile::open(root).is_err());
            let p = Installation::load(root).unwrap();
            check(root, &p, true).unwrap();
            assert_eq!(p.incident, before.incident);
            assert!(p.mass_summary == before.mass_summary);
            let seal = p.activity.unwrap();
            assert_eq!(seal.revision, 2);
            let mut matched = 0;
            read_rows(root, &seal, |row| {
                if let Row::Operation(work) = row {
                    assert_eq!(work.id, op.id);
                    assert_eq!(work.at_alarm, Some(Outcome::InFlight));
                    assert_eq!(work.outcome, Outcome::Uncertain);
                    assert!(work.plan.is_none() && work.result.is_none());
                    matched += 1;
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(matched, 1);
        }
    }

    #[test]
    fn lost_waiter_cannot_be_cleared_by_another_observer() {
        private_volume!();
        let dir = tempfile::Builder::new()
            .prefix("rd-worker-")
            .tempdir()
            .unwrap();
        let root = dir.path();
        let state = Profile::initialize(root).unwrap().0;
        state
            .observe(
                &AccountId::new("one"),
                &files("drive", 49, Change::Deletion),
            )
            .unwrap();
        let priority = storage::existing_lock(&root.join("locks/observe")).unwrap();
        priority.try_lock().unwrap();
        crate::checks::kill_at(root, "mass-announced");
        drop(priority);
        assert!(state.begin_effect().is_err());
        assert!(
            state
                .observe(&AccountId::new("two"), &files("d", 1, Change::Move))
                .is_err()
        );
        assert_eq!(std::fs::read_dir(root.join(REQUESTS)).unwrap().count(), 1);
        drop(state);
        assert!(Profile::open(root).is_err());
        assert_eq!(
            Profile::mass_status(root, None),
            Some(MassStatus::Unavailable)
        );
    }

    #[test]
    fn incomplete_window_or_same_size_damage_vetoes_maintenance_and_effects() {
        private_volume!();
        for mode in ["lost", "time", "bytes", "missing", "reset"] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let state = Profile::initialize(root).unwrap().0;
            let one = AccountId::new("one");
            let batch = files("drive", 50, Change::Deletion);
            state.observe_at(&one, &batch[..49], Some(100)).unwrap();
            let mut p = Installation::load(root).unwrap();
            assert_eq!(p.observations.len(), 49);
            match mode {
                "lost" => {
                    p.observations.pop();
                }
                "time" => p.observations[0].2 = 69,
                "bytes" => {
                    let path = root.join(DIR).join(DATA);
                    let mut data = fs::read(&path).unwrap();
                    let pos = data.windows(5).position(|w| w == b"drive").unwrap();
                    data[pos] = b'D';
                    fs::write(path, data).unwrap();
                }
                "reset" => {
                    p.activity = None;
                    fs::remove_dir_all(root.join(DIR)).unwrap();
                }
                _ => fs::remove_file(root.join("locks/observe")).unwrap(),
            }
            storage::json(&root.join("installation.json"), &p, true).unwrap();
            assert!(state.maintain().is_err());
            assert!(state.begin_effect().is_err());
            if mode == "missing" {
                assert!(!root.join("locks/observe").exists());
            }
            assert!(state.observe_at(&one, &batch[49..], Some(100)).is_err());
            drop(state);
            for _ in 0..2 {
                assert!(Profile::open(root).is_err());
                assert_eq!(
                    Profile::mass_status(root, None),
                    Some(MassStatus::Unavailable)
                );
            }
        }
    }

    #[test]
    fn failed_evidence_and_emergency_marker_do_not_reopen() {
        private_volume!();
        for point in ["mass-announce-full", "mass-full", "mass-preflight-full"] {
            failed_write(point);
        }
    }

    fn failed_write(point: &'static str) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        let peer = Profile::open(root).unwrap().0;
        crate::segments::FAULT.set(point);
        assert!(
            state
                .observe(&AccountId::new("one"), &files("d", 50, Change::Deletion))
                .is_err()
        );
        crate::segments::FAULT.set("");
        assert!(!root.join("maintenance.json").exists());
        if point == "mass-announce-full" {
            assert_eq!(root.join("locks/observe").metadata().unwrap().len(), 0);
        } else {
            assert_eq!(root.join(DIR).join(READY).metadata().unwrap().len(), 0);
        }
        assert!(peer.check_dispatch().is_err());
        drop((state, peer));
        assert!(Profile::open(root).is_err());
        assert_eq!(
            Profile::mass_status(root, None),
            Some(MassStatus::Unavailable)
        );
    }

    #[test]
    fn legacy_upgrade_and_successor_preserve_independent_evidence() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        drop(Profile::initialize(root).unwrap());
        let mut p = Installation::load(root).unwrap();
        p.activity = None;
        storage::json(&root.join("installation.json"), &p, true).unwrap();
        fs::remove_dir_all(root.join(DIR)).unwrap();
        fs::remove_file(root.join("locks/observe")).unwrap();
        fs::remove_file(root.join("locks/executing")).unwrap();
        fs::remove_dir(root.join(REQUESTS)).unwrap();
        drop(Profile::open(root).unwrap());
        let live = Profile::open(root).unwrap().0;
        live.check_dispatch().unwrap();
        assert!(
            live.observe(&AccountId::new("one"), &files("d", 50, Change::Deletion))
                .is_err()
        );
        drop(live);
        let old = Installation::load(root).unwrap();
        let child = tempfile::tempdir().unwrap();
        drop(Profile::initialize(child.path()).unwrap());
        let mut next = Installation::load(child.path()).unwrap();
        next.mass_paused = true;
        next.incident = old.incident.clone();
        next.mass_summary = old.mass_summary.clone();
        next.observations = old.observations.clone();
        inherit(root, &old, child.path(), &mut next).unwrap();
        assert!(next.activity == old.activity);
        assert_eq!(
            Profile::mass_status(child.path(), None),
            Profile::mass_status(root, None)
        );
        assert!(Profile::open(child.path()).is_err());
        let mut legacy = old;
        legacy.activity = None;
        storage::json(&root.join("installation.json"), &legacy, true).unwrap();
        fs::remove_dir_all(root.join(DIR)).unwrap();
        fs::remove_file(root.join("locks/observe")).unwrap();
        fs::remove_file(root.join("locks/executing")).unwrap();
        fs::remove_dir(root.join(REQUESTS)).unwrap();
        assert!(Profile::open(root).is_err() && Profile::paused(root).unwrap());
        assert!(matches!(
            Profile::mass_status(root, None),
            Some(MassStatus::Alarm(_))
        ));
    }
}
