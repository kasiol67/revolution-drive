//! Capture and retention have separate watermarks. All updates run with
//! exclusive authority or on the exclusive startup lease.
use super::*;

const PERIOD: u64 = 15 * 60;
const VOLUME: u64 = 16 << 20;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Coverage {
    floor: Cut,
    image: Cut,
    snapshot: String,
    digest: String,
    #[serde(default)]
    manifest: Option<String>,
    excluded: u64,
    #[serde(default)]
    window: bool,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    coverage: Option<Coverage>,
    last: i64,
    captured: u64,
    pub sealed: u64,
    pub added: u64,
    finishing: bool,
    pub audit: u64,
    uptime: u64,
}
fn uptime() -> Result<u64> {
    let s = fs::read_to_string("/proc/uptime")?;
    Ok(s.split('.').next().ok_or("journal.clock")?.parse()?)
}
impl Policy {
    fn volume(&self, pos: i64) -> bool {
        self.sealed >= 8 || pos.saturating_sub(self.last) >= 4096 || self.added >= VOLUME
    }
    fn capture(&self, pos: i64, utc: u64, end: bool) -> bool {
        pos > self.last
            && (self.volume(pos)
                || utc.saturating_sub(self.captured) >= PERIOD
                || self.captured > utc
                || (end && self.finishing))
    }
    fn overdue(&self, utc: u64, ticks: u64) -> bool {
        let (Some(wall), Some(elapsed)) =
            (utc.checked_sub(self.audit), ticks.checked_sub(self.uptime))
        else {
            return true;
        };
        self.audit == 0 || wall >= PERIOD || elapsed >= PERIOD || wall.abs_diff(elapsed) > 2
    }
}
impl Book {
    pub(crate) fn protected_snapshot(&self) -> Option<&str> {
        self.policy.coverage.as_ref().map(|c| c.snapshot.as_str())
    }
    pub(super) fn active(&self) -> &Cut {
        self.policy
            .coverage
            .as_ref()
            .map_or(&self.floor, |c| &c.floor)
    }
    pub(super) fn active_size(&self) -> Result<u64> {
        self.bytes
            .checked_sub(self.policy.coverage.as_ref().map_or(0, |c| c.excluded))
            .ok_or_else(|| "journal.coverage".into())
    }
    // Admission may start a fresh bounded window at a verified image.
    // The dependency floor used by J7 and retirement does not move.
    pub(super) fn admission_range(&self) -> Result<(i64, u64)> {
        if let Some(c) = &self.policy.coverage
            && c.window
            && self.policy.last == c.image.position
        {
            if c.image.position < self.active().position || c.image.position > self.cut.position {
                return Err("journal.coverage".into());
            }
            return Ok((c.image.position, self.policy.added));
        }
        Ok((self.active().position, self.active_size()?))
    }
    pub(super) fn move_retention(&mut self, limit: &Cut, bytes: u64) -> Result<()> {
        if let Some(c) = &mut self.policy.coverage {
            if limit.position >= c.floor.position {
                self.policy.coverage = None;
            } else {
                c.excluded = c
                    .excluded
                    .checked_sub(self.bytes.checked_sub(bytes).ok_or("journal.retention")?)
                    .ok_or("journal.coverage")?;
            }
        }
        self.floor = limit.clone();
        self.bytes = bytes;
        Ok(())
    }
}
// Unchanged bytes retain the structural and dependency checks performed
// at publication. The archived journal is the only deferred input.
pub(super) fn guard_image(root: &Path, p: &Installation) -> Result<()> {
    let b = p.journal.as_ref().ok_or("journal.required")?;
    let Some(c) = b.policy.coverage.as_ref() else {
        return Ok(());
    };
    let Some(digest) = c.manifest.as_ref() else {
        return validate_image(root, p);
    };
    if c.snapshot.parse::<u128>()?.to_string() != c.snapshot
        || c.floor.position > b.cut.position
        || c.floor.position < b.floor.position
        || c.image.position < c.floor.position
        || c.image.position > b.cut.position
    {
        return Err("journal.coverage".into());
    }
    let dir = root.join("backups/technical");
    storage::directory(&dir, false)?;
    let path = dir.join(format!("{}.json", c.snapshot));
    let image = path.with_extension("sqlite3");
    storage::standalone(&image)?;
    let meta: backup::Snapshot = storage::read(&path)?;
    if meta.profile != p.id
        || meta.snapshot != c.snapshot
        || meta.database != Kind::State.file()
        || meta.cut.as_ref().map(|x| &x.0) != Some(&c.image)
        || meta.sha256 != c.digest
        || storage::digest(&path)? != *digest
        || storage::digest(&image)? != c.digest
    {
        return Err("journal.coverage".into());
    }
    Ok(())
}
pub(crate) fn validate_image(root: &Path, p: &Installation) -> Result<()> {
    let b = p.journal.as_ref().ok_or("journal.required")?;
    if let Some(c) = &b.policy.coverage {
        if c.floor.position > b.cut.position
            || c.floor.position < b.floor.position
            || c.image.position < c.floor.position
            || c.image.position > b.cut.position
            || c.snapshot.parse::<u128>()?.to_string() != c.snapshot
        {
            return Err("journal.coverage".into());
        }
        if let Some(expected) = &c.manifest
            && storage::digest(
                &root
                    .join("backups/technical")
                    .join(format!("{}.json", c.snapshot)),
            )? != *expected
        {
            return Err("journal.coverage".into());
        }
        let (image, _) = backup::verified(
            &root
                .join("backups/technical")
                .join(format!("{}.json", c.snapshot)),
            Kind::State,
            &p.id,
        )?;
        if image.sha256 != c.digest || image.cut.as_ref().map(|x| &x.0) != Some(&c.image) {
            return Err("journal.coverage".into());
        }
        let size = verify_chain(root, p, &c.floor, |_| Ok(()))?;
        if size != b.active_size()? {
            return Err("journal.extent".into());
        }
    }
    Ok(())
}
pub(super) fn check(root: &Path, p: &Installation) -> Result<()> {
    validate_image(root, p)?;
    let b = p.journal.as_ref().ok_or("journal.required")?;
    tail(root, p)?;
    verify_chain(root, p, &b.floor, |_| Ok(()))?;
    Ok(())
}
// A pre-allocation refusal after a successful scan leaves both clocks
// unchanged. The next guard must redo any overdue check. Never interpret
// damage or failure after starting publication as a space deferral.
fn record_audit(root: &Path, p: &mut Installation, at: u64, ticks: u64) -> Result<()> {
    let reservation = storage::protect(root, 1 << 20);
    if uptime()?.saturating_sub(ticks) >= PERIOD {
        return Err("journal.deadline".into());
    }
    let mut device = match reservation {
        Err(err) if err.is::<storage::Deferred>() => return Ok(()),
        result => result?,
    };
    let policy = &mut p.journal.as_mut().unwrap().policy;
    policy.audit = at;
    policy.uptime = ticks;
    device.allocate_at(root, 1 << 20, |_| {
        storage::json(&root.join("installation.json"), p, true)
    })
}
pub(super) fn ensure_audit(root: &Path, p: &mut Installation, at: u64) -> Result<()> {
    let ticks = uptime()?;
    let b = p.journal.as_ref().ok_or("journal.required")?;
    if b.policy.overdue(at, ticks) {
        check(root, p)?;
        record_audit(root, p, at, ticks)?;
    }
    Ok(())
}
pub(super) fn activate(p: &mut Installation, at: u64) -> Result<()> {
    let b = p.journal.as_mut().ok_or("journal.required")?;
    if b.policy.captured == 0 {
        b.policy.captured = at;
    }
    b.policy.audit = at;
    b.policy.uptime = uptime()?;
    Ok(())
}
pub(crate) fn live(c: &Connection) -> Result<bool> {
    Ok(c.prepare("SELECT 1 FROM operations WHERE phase NOT IN ('confirmed','preserved') UNION ALL SELECT 1 FROM conflicts WHERE decision IS NULL OR (reason='review' AND decision IN ('both','local','drive'))")?.exists([])?)
}
fn capture_policy(
    c: &Connection,
    root: &Path,
    p: &Installation,
    now: u64,
    end: bool,
    rearm: bool,
) -> Result<(Policy, String)> {
    let b = p.journal.as_ref().ok_or("journal.required")?;
    let trigger = b.policy.volume(b.cut.position);
    let expected = snapshot(c, Kind::State)?.ok_or("journal.image")?;
    let manifest = backup::capture_at(c, root, Kind::State, &p.id, "technical", now)?;
    let (meta, image) = backup::verified(&manifest, Kind::State, &p.id)?;
    if meta.generation != p.generation
        || meta.cut.as_ref() != Some(&expected)
        || b.cut != expected.0
    {
        return Err("journal.image".into());
    }
    verify(&image, root, p)?;
    let mut floor = b.active().clone();
    if !live(&image)? && !live(c)? {
        let eligible = if b.rotate || b.cut.group()?.is_none() {
            b.cut.clone()
        } else {
            group::Segment::load(root, &p.id, &b.cut, false)?
                .prior()
                .clone()
        };
        if eligible.position > floor.position {
            floor = eligible;
        }
    }
    let size = verify_chain(root, p, &floor, |_| Ok(()))?;
    let excluded = b.bytes.checked_sub(size).ok_or("journal.size")?;
    let mut policy = b.policy.clone();
    let window = rearm
        || (floor.position == b.active().position
            && b.policy.coverage.as_ref().is_some_and(|c| c.window));
    if floor.position > b.floor.position || window {
        policy.coverage = Some(Coverage {
            window,
            floor,
            image: b.cut.clone(),
            snapshot: meta.snapshot.clone(),
            digest: meta.sha256,
            manifest: Some(storage::digest(&manifest)?),
            excluded,
        });
    }
    policy.captured = now;
    policy.last = b.cut.position;
    policy.added = 0;
    policy.sealed = 0;
    policy.finishing = !end && (trigger || policy.finishing);
    drop(image);
    Ok((policy, meta.snapshot))
}

// Approval already verified the isolated source and replayed the suffix.
// Rebuild active coverage without publishing a replacement installation
// or rotating the old images before the activation commits.
pub(super) fn replacement(root: &Path, p: &mut Installation, c: &Connection) -> Result<()> {
    let Some(b) = &p.journal else { return Ok(()) };
    if (b.cut.position.saturating_sub(b.active().position) >= 2 * (WINDOW as i64 - 256)
        || b.active_size()? >= (1 << 30) - VOLUME)
        && !live(c)?
    {
        verify(c, root, p)?;
        check(root, p)?;
        let (policy, _) = capture_policy(c, root, p, profile::now()?, true, false)?;
        p.journal.as_mut().unwrap().policy = policy;
        check(root, p)?;
    }
    Ok(())
}
pub(crate) fn checkpoint(
    c: &Connection,
    root: &Path,
    p: &mut Installation,
    now: u64,
    end: bool,
) -> Result<()> {
    run_checkpoint(c, root, p, now, end, false)
}
pub(crate) fn prepare_manual(c: &Connection, root: &Path, p: &mut Installation) -> Result<()> {
    let b = p.journal.as_ref().ok_or("journal.required")?;
    let (steps, bytes) = remaining(c)?;
    // Rearm, one claim, optional PATCH proof and an outcome. Count space
    // for the pending transfer as well as a large completion frame.
    if admission(
        b,
        MAX as u64,
        steps.checked_add(5).ok_or("journal.limit")?,
        bytes.checked_add(allowance(5, 2)?).ok_or("journal.limit")?,
    )
    .is_err()
    {
        run_checkpoint(c, root, p, profile::now()?, false, true)?;
    }
    Ok(())
}
fn run_checkpoint(
    c: &Connection,
    root: &Path,
    p: &mut Installation,
    now: u64,
    end: bool,
    rearm: bool,
) -> Result<()> {
    if p.mass_held() || storage::inspect(&root.join("recovery.json"))? {
        return Err("journal.held".into());
    }
    let audited = ensure_audit(root, p, now);
    hold_damage(root, &p.id, audited)?;
    let b = p.journal.as_ref().ok_or("journal.required")?;
    // Every v1 pair already ends in a complete immutable file. Establish
    // coverage on upgrade even if its old writer did not request rotation,
    // before enforcing admission on the first v2 append.
    let legacy = b.cut.position > b.active().position && b.cut.group()?.is_none() && !live(c)?;
    let closing_pressure = b.cut.position > b.policy.last
        && (b.cut.position.saturating_sub(b.active().position) >= 2 * (WINDOW as i64 - 256)
            || b.active_size()? >= (1 << 30) - VOLUME)
        && !live(c)?;
    if !rearm && !legacy && !closing_pressure && !b.policy.capture(b.cut.position, now, end) {
        if end && b.policy.finishing {
            p.journal.as_mut().unwrap().policy.finishing = false;
            storage::publish_json(root, &root.join("installation.json"), p, true)?;
        }
        return Ok(());
    }
    verify(c, root, p)?;
    hold_damage(root, &p.id, check(root, p))?;
    let (policy, snapshot_id) = match capture_policy(c, root, p, now, end, rearm) {
        // Keep the old deadline and policy. Admission of each new journal
        // entry still enforces the active window and reserved outcomes.
        Err(e) if !rearm && !legacy && !closing_pressure && storage::waiting(root, &*e)? => {
            return Ok(());
        }
        result => result?,
    };
    verify(c, root, p)?;
    let mut candidate: Installation = storage::read(&root.join("installation.json"))?;
    if candidate.journal != p.journal
        || candidate.id != p.id
        || candidate.generation != p.generation
        || candidate.committing.is_some()
    {
        return Err("journal.changed".into());
    }
    candidate.journal.as_mut().unwrap().policy = policy;
    hold_damage(root, &candidate.id, check(root, &candidate))?;
    boundary("point-verified");
    storage::protect(root, 1 << 20)?.allocate_at(root, 1 << 20, |_| {
        #[cfg(test)]
        if FAULT.get() == "point-boundary" {
            return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
        }
        storage::json(&root.join("installation.json"), &candidate, true)
    })?;
    *p = candidate;
    boundary("point-published");
    backup::rotate_technical(root, &p.id, &snapshot_id)?;
    crate::protection::record(root, c)
}
pub(crate) fn progress(c: &Connection, root: &Path, end: bool) -> Result<()> {
    let mut p: Installation = storage::read(&root.join("installation.json"))?;
    checkpoint(c, root, &mut p, profile::now()?, end)
}

// The witness follows every durable completion, including appends in
// the same physical file. A missing newer group must not make an older
// installation record authoritative at startup or during recovery.
pub(super) fn attest(root: &Path, b: &Book) -> Result<()> {
    if b.cut.group()?.is_some() {
        storage::json(&root.join("journal-head.json"), &b.cut, true)?;
    }
    Ok(())
}
pub(super) fn witness(root: &Path, at: &Cut) -> Result<bool> {
    let path = root.join("journal-head.json");
    if at.group()?.is_some() {
        Ok(storage::inspect(&path)? && storage::read::<Cut>(&path)? == *at)
    } else {
        Ok(!storage::inspect(&path)?)
    }
}
pub(super) fn verify_head(root: &Path, b: &Book) -> Result<()> {
    if witness(root, &b.cut)? {
        return Ok(());
    }
    // An approved activation is private until recovery.json is durably
    // renamed. Its original witness remains valid only for this exact
    // one-step transition, never for a subsequent ordinary mutation.
    if b.cut.group()?.is_some() {
        let path = b.cut.path(root)?.with_extension("branch");
        if storage::inspect(&path)? {
            let (incident, at): (String, Cut) = storage::read(&path)?;
            if incident.parse::<u128>()?.to_string() != incident || at != b.cut {
                return Err("journal.branch".into());
            }
            let approved = root.join("recovery").join(&incident).join("approved.json");
            let report: crate::recovery::Incident = storage::read(&approved)?;
            if report.incident == incident
                && report.phase == "approved"
                && report.activation_cut.as_ref() == Some(&at)
            {
                let segment = group::Segment::load(root, &report.profile, &at, true)?;
                let prior = segment.prior();
                let linked = report
                    .previous_journal
                    .as_ref()
                    .map_or(prior.position == 0, |previous| &previous.cut == prior);
                if segment.branch()
                    && linked
                    && witness(root, prior)?
                    && at.position == increment(increment(prior.position)?)?
                {
                    return Ok(());
                }
            }
        }
    }
    Err("journal.rollback".into())
}

// In-memory progress is disposable. Only a complete, still-current audit
// advances the shared clock, measured from the start of the scan.
#[derive(Default)]
pub struct ArchiveAudit(Option<Progress>);
struct Progress {
    closed: bool,
    owner: String,
    base: Cut,
    coverage: Coverage,
    at: Cut,
    generation: i64,
    previous: u64,
    started: u64,
    ticks: u64,
    bytes: u64,
}
impl ArchiveAudit {
    fn step(&mut self, root: &Path, p: &mut Installation, now: u64, ticks: u64) -> Result<bool> {
        let b = p.journal.as_ref().ok_or("journal.required")?;
        if b.policy.overdue(now, ticks) {
            self.0 = None;
            ensure_audit(root, p, now)?;
            return Ok(false);
        }
        let Some(coverage) = &b.policy.coverage else {
            self.0 = None;
            return Ok(false);
        };
        // Leave five minutes for a slow scan. If it cannot finish, the
        // existing dispatch deadline forces a complete synchronous check.
        if now.saturating_sub(b.policy.audit) < 600 {
            self.0 = None;
            return Ok(false);
        }
        if self.0.as_ref().is_none_or(|work| {
            work.owner != p.id
                || work.base != b.floor
                || work.coverage != *coverage
                || work.previous != b.policy.audit
        }) {
            validate_image(root, p)?;
            verify_head(root, b)?;
            // A rearm image can bound new admissions while J7 still pins
            // every record. There is no archived segment to consume. Keep
            // the original deadline for the full check of active history.
            if coverage.floor == b.floor && coverage.excluded == 0 {
                self.0 = None;
                return Ok(false);
            }
            self.0 = Some(Progress {
                closed: true,
                owner: p.id.clone(),
                base: b.floor.clone(),
                coverage: coverage.clone(),
                at: coverage.floor.clone(),
                generation: p
                    .generation
                    .checked_sub((b.cut.position - coverage.floor.position) / 2)
                    .ok_or("journal.generation")?,
                previous: b.policy.audit,
                started: now,
                ticks,
                bytes: 0,
            });
        }
        let work = self.0.as_mut().unwrap();
        if work.at.position <= work.base.position {
            return Err("journal.range".into());
        }
        work.bytes = work
            .bytes
            .checked_add(span(root, &work.at, &work.base)?)
            .ok_or("journal.size")?;
        let (batch, branch) = records(root, &work.owner, &work.at, work.generation, work.closed)?;
        work.closed = !branch;
        for prep in batch.into_iter().rev() {
            if work.at == work.base {
                break;
            }
            work.at = prep.prior;
            work.generation = work.generation.checked_sub(1).ok_or("journal.generation")?;
        }
        if work.at != work.base {
            return Ok(true);
        }
        if work.bytes != coverage.excluded || ticks.saturating_sub(work.ticks) >= PERIOD {
            return Err("journal.audit".into());
        }
        validate_image(root, p)?;
        verify_head(root, b)?;
        record_audit(root, p, work.started, work.ticks)?;
        self.0 = None;
        Ok(false)
    }
}
impl crate::SqliteSyncState {
    /// Background progress, at most one archived physical segment per turn
    /// before the deadline. Contention cannot extend the protected deadline.
    pub fn archive_step(&self, work: &mut ArchiveAudit) -> Result<bool> {
        let writer = storage::lock(&self.lock_dir.join("authority"))?;
        if writer.try_lock().is_err() {
            return Ok(true);
        }
        let root = &self.lease.root;
        let marker = root.join("maintenance.json");
        if storage::inspect(&marker)? || storage::inspect(&root.join("recovery.json"))? {
            return Ok(false);
        }
        let mut p: Installation = storage::read(&root.join("installation.json"))?;
        if p.id != self.lease.owner || p.committing.is_some() || p.incident.is_some() {
            return Ok(false);
        }
        let clock = (profile::now()?, uptime()?);
        #[cfg(test)]
        let clock = match FAULT.get() {
            "cycle-600" | "cycle-900" => {
                let elapsed = if FAULT.get() == "cycle-600" { 600 } else { 900 };
                let policy = &p.journal.as_ref().ok_or("journal.required")?.policy;
                (policy.audit + elapsed, policy.uptime + elapsed)
            }
            _ => clock,
        };
        match work.step(root, &mut p, clock.0, clock.1) {
            Ok(more) => Ok(more),
            Err(error) => {
                storage::json(&marker, &self.lease.owner, false)?;
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountId, Profile, SyncStateStore};
    #[test]
    fn rp01_independent_thresholds_and_missed_ticks() {
        private_volume!();
        let mut policy = Policy {
            captured: 1000,
            ..Default::default()
        };
        assert!(!policy.capture(0, 100000, true));
        assert!(!policy.capture(2, 1899, false));
        assert!(policy.capture(2, 1900, false));
        assert!(!policy.capture(4094, 1001, false));
        assert!(policy.capture(4096, 1001, false));
        policy.sealed = 7;
        policy.added = VOLUME - 1;
        assert!(!policy.capture(2, 1001, false));
        policy.added += 1;
        assert!(policy.capture(2, 1001, false));
        policy.added = 0;
        policy.sealed += 1;
        assert!(policy.capture(2, 1001, false));
        policy.sealed = 0;
        policy.finishing = true;
        assert!(policy.capture(2, 1001, true));
        assert!(!policy.capture(2, 1001, false));
    }
    #[test]
    fn rp02_failed_due_backup_never_charges_a_dispatch() {
        private_volume!();
        use revolution_drive_application::ports::{Intent, Journal};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        let account = AccountId::new("one");
        let mut intent = Intent::provider(
            &account,
            "stream-create",
            None,
            Some(&crate::DriveItemId::new("parent")),
            "one",
        );
        intent.revision = "3:1".into();
        intent.digest = Some("digest".into());
        intent.stage = Some("pending".into());
        let op = state.enqueue(intent).unwrap();
        let bound = state
            .bind(&op, &crate::DriveItemId::new("reserved"))
            .unwrap();
        let marker = root.join("installation.json");
        let mut p: Installation = storage::read(&marker).unwrap();
        p.journal.as_mut().unwrap().policy.captured = profile::now().unwrap() - PERIOD;
        storage::json(&marker, &p, true).unwrap();
        let point = root.join("backups/technical");
        std::os::unix::fs::symlink("missing", &point).unwrap();
        assert!(state.dispatch(&bound).is_err());
        let u = state.uploads().unwrap().remove(0);
        assert_eq!(u.operation, bound);
        assert_eq!((u.probes, u.writes), (0, 0));
        fs::remove_file(point).unwrap();
        state.dispatch(&bound).unwrap();
        assert_eq!(state.uploads().unwrap()[0].writes, 1);
        assert_eq!(backup::snapshots(root, &["technical"]).unwrap().len(), 1);
    }
    #[test]
    fn rp02_post_commit_capture_failure_does_not_reverse_the_receipt() {
        private_volume!();
        use revolution_drive_application::ports::{Intent, Journal};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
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
        let marker = root.join("installation.json");
        let mut p: Installation = storage::read(&marker).unwrap();
        p.journal.as_mut().unwrap().policy.captured = profile::now().unwrap() - PERIOD;
        storage::json(&marker, &p, true).unwrap();
        let point = root.join("backups/technical");
        std::os::unix::fs::symlink("missing", &point).unwrap();
        state.confirm(&bound, &id, &[]).unwrap();
        assert!(state.check_dispatch().is_err());
        assert!(state.uploads().unwrap().is_empty());
        fs::remove_file(point).unwrap();
        drop(state);
        let reopened = Profile::open(root).unwrap().0;
        reopened.check_dispatch().unwrap();
        assert!(reopened.pending(&account).unwrap().is_empty());
    }
    #[test]
    fn j7_accounting_after_audit_cannot_suppress_retained_chain_damage() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let s = Profile::initialize(root).unwrap().0;
        s.create_backup().unwrap();
        let other = Profile::open(root).unwrap().0;
        let account = AccountId::new("one");
        FAULT.set("rotate");
        s.set_cursor(&account, "first").unwrap();
        let p: Installation = storage::read(&root.join("installation.json")).unwrap();
        let path = p.journal.unwrap().cut.path(root).unwrap();
        for n in 2..=8 {
            s.set_cursor(&account, &n.to_string()).unwrap();
        }
        FAULT.set("");
        let old = read_bytes(&path).unwrap();
        let extra = root.join("journal/9");
        storage::directory(&extra, true).unwrap();
        let excess = extra.join("0.bin");
        storage::fresh(&excess)
            .unwrap()
            .set_len((512 << 20) + 1)
            .unwrap();
        {
            let c = s.connection.lock().unwrap();
            let guard = storage::lock(&root.join("locks/authority")).unwrap();
            guard.try_lock().unwrap();
            crate::segments::audit(root).unwrap();
            let mut bad = old.clone();
            bad[22] ^= 1;
            fs::write(&path, bad).unwrap();
            assert!(crate::protection::record(root, &c).is_err());
            assert!(root.join("maintenance.json").is_file());
        }
        assert!(other.check_dispatch().is_err());
        drop((other, s));
        fs::remove_file(excess).unwrap();
        assert!(Profile::open(root).is_err());
    }
    #[test]
    fn j7_maintenance_as_first_observer_persists_the_hold() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let writer = Profile::initialize(root).unwrap().0;
        writer.set_cursor(&AccountId::new("one"), "first").unwrap();
        let client = Profile::open(root).unwrap().0;
        let p: Installation = storage::read(&root.join("installation.json")).unwrap();
        let path = p.journal.unwrap().cut.path(root).unwrap();
        let bytes = read_bytes(&path).unwrap();
        let mut bad = bytes.clone();
        bad[22] ^= 1;
        fs::write(&path, bad).unwrap();
        assert!(writer.maintain().is_err());
        assert!(root.join("maintenance.json").is_file());
        fs::write(&path, bytes).unwrap();
        assert!(client.check_dispatch().is_err());
        assert!(writer.maintain().is_err());
        drop((writer, client));
        Profile::open(root).unwrap().0.check_dispatch().unwrap();
    }
    #[test]
    fn j7_newest_interior_damage_latches_even_after_restoring_bytes() {
        private_volume!();
        for before_claim in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let first = Profile::initialize(root).unwrap().0;
            let second = Profile::open(root).unwrap().0;
            let account = AccountId::new("one");
            for n in 1..=3 {
                first.set_cursor(&account, &n.to_string()).unwrap();
            }
            let p: Installation = storage::read(&root.join("installation.json")).unwrap();
            let path = p.journal.unwrap().cut.path(root).unwrap();
            let bytes = fs::read(&path).unwrap();
            let mut damaged = bytes.clone();
            damaged[bytes.len() / 2] ^= 1;
            fs::write(&path, damaged).unwrap();
            if before_claim {
                assert!(first.lease.check().is_err())
            } else {
                assert!(first.check_dispatch().is_err())
            }
            fs::write(&path, bytes).unwrap();
            assert!(storage::inspect(&root.join("maintenance.json")).unwrap());
            assert!(first.check_dispatch().is_err() && second.check_dispatch().is_err());
            drop((first, second));
            Profile::open(root).unwrap().0.check_dispatch().unwrap();
        }
    }

    #[test]
    fn rp07_newer_verified_source_replaces_broken_coverage_on_approval() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        FAULT.set("rotate");
        let account = AccountId::new("one");
        for i in 1..=9 {
            state.set_cursor(&account, &i.to_string()).unwrap();
        }
        FAULT.set("");
        state.create_backup().unwrap();
        let p: Installation = storage::read(&root.join("installation.json")).unwrap();
        let snapshot = p.journal.unwrap().policy.coverage.unwrap().snapshot;
        let damaged = root
            .join("backups/technical")
            .join(format!("{snapshot}.sqlite3"));
        drop(state);
        let mut bytes = fs::read(&damaged).unwrap();
        bytes[0] ^= 1;
        fs::write(&damaged, &bytes).unwrap();
        fs::remove_file(root.join("state.sqlite3")).unwrap();
        assert!(Profile::open(root).is_err());
        let inventory = || {
            let mut input = crate::checks::empty();
            input.accounts.insert(account.to_string());
            input
        };
        let mut review = crate::recovery::compare(root, inventory()).unwrap();
        assert_eq!(review.details().1, 0);
        assert!(!review.ready());
        review.acknowledge();
        review.approve(root, inventory()).unwrap();
        let active = Profile::open(root).unwrap().0;
        active.check_dispatch().unwrap();
        assert_eq!(fs::read(&damaged).unwrap(), bytes);
    }

    #[test]
    fn j7_unconsumed_review_grants_pin_the_cut_and_bind_the_snapshot() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        FAULT.set("rotate");
        state.change(|tx|{
            tx.execute("INSERT INTO conflicts(account_id,item_id,path,reason,revision,decision) VALUES('one','file','f','review','approved','local')",[])?;
            Ok(())
        }).unwrap();
        let p: Installation = storage::read(&root.join("installation.json")).unwrap();
        let grant = p.journal.unwrap().cut.path(root).unwrap();
        let c = state.connection.lock().unwrap();
        assert!(live(&c).unwrap());
        assert!(
            snapshot(&c, Kind::State)
                .unwrap()
                .unwrap()
                .1
                .starts_with("dependencies/2/")
        );
        drop(c);
        for n in 1..=16 {
            state
                .set_cursor(&AccountId::new("other"), &n.to_string())
                .unwrap();
        }
        FAULT.set("");
        let p: Installation = storage::read(&root.join("installation.json")).unwrap();
        assert_eq!(p.journal.unwrap().active().position, 0);
        fs::remove_file(grant).unwrap();
        assert!(state.check_dispatch().is_err());
        assert!(root.join("maintenance.json").is_file());
    }

    #[test]
    fn j7_shared_join_and_dispatch_latch_a_damaged_tip_or_coverage_before_poll() {
        private_volume!();
        for damage in ["tip", "head", "json", "sqlite3"] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let first = Profile::initialize(root).unwrap().0;
            FAULT.set("rotate");
            for i in 1..=9 {
                first
                    .set_cursor(&AccountId::new("one"), &i.to_string())
                    .unwrap();
            }
            FAULT.set("");
            let p: Installation = storage::read(&root.join("installation.json")).unwrap();
            let b = p.journal.unwrap();
            let image = b.policy.coverage.unwrap().snapshot;
            let file = if damage == "head" {
                root.join("journal-head.json")
            } else if damage == "tip" {
                b.cut.path(root).unwrap()
            } else {
                root.join("backups/technical")
                    .join(format!("{image}.{damage}"))
            };
            let original = fs::read(&file).unwrap();
            if damage == "json" {
                fs::rename(&file, root.join("displaced")).unwrap()
            } else {
                let mut bad = original.clone();
                bad[22] ^= 1;
                fs::write(&file, bad).unwrap();
            }
            if matches!(damage, "tip" | "head") {
                assert!(Profile::open(root).is_err());
            } else {
                assert!(first.check_dispatch().is_err());
            }
            assert!(root.join("maintenance.json").is_file(), "{damage}");
            if damage == "json" {
                fs::rename(root.join("displaced"), &file).unwrap()
            } else {
                fs::write(&file, original).unwrap()
            }
            assert!(first.check_dispatch().is_err());
            drop(first);
            Profile::open(root).unwrap().0.check_dispatch().unwrap();
        }
    }

    #[test]
    fn j7_rejected_coverage_in_diagnostics_latches_both_handles() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let first = Profile::initialize(root).unwrap().0;
        let second = Profile::open(root).unwrap().0;
        FAULT.set("rotate");
        for n in 1..=9 {
            first
                .set_cursor(&AccountId::new("one"), &n.to_string())
                .unwrap();
        }
        FAULT.set("");
        let p: Installation = storage::read(&root.join("installation.json")).unwrap();
        let image = p.journal.unwrap().policy.coverage.unwrap().snapshot;
        let path = root
            .join("backups/technical")
            .join(format!("{image}.sqlite3"));
        assert!(!crate::recovery::health(root).unwrap().storage);
        let original = fs::read(&path).unwrap();
        let mut changed = original.clone();
        changed[20] ^= 1;
        fs::write(&path, changed).unwrap();
        let health = crate::recovery::health(root).unwrap();
        assert!(health.storage && health.rejected >= 1);
        assert!(status(root).is_err());
        assert!(second.check_dispatch().is_err());
        fs::write(&path, original).unwrap();
        assert!(first.check_dispatch().is_err());
        drop((first, second));
        Profile::open(root).unwrap().0.check_dispatch().unwrap();
    }
    #[test]
    fn j7_conflict_can_still_resolve_after_independent_admission_stops() {
        private_volume!();
        use revolution_drive_application::ports::Journal;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        let account = AccountId::new("one");
        let other = AccountId::new("other");
        FAULT.set("rotate");
        state
            .conflict(
                &account,
                None,
                Path::new("f"),
                "unknown-outcome",
                "revision",
            )
            .unwrap();
        FAULT.set("ten-slots");
        for i in 1..=8 {
            state.set_cursor(&other, &i.to_string()).unwrap();
        }
        assert!(state.set_cursor(&other, "full").is_err());
        assert_eq!(state.cursor(&other).unwrap().as_deref(), Some("8"));
        state
            .change(|tx| {
                assert_eq!(
                    tx.execute(
                        "UPDATE conflicts SET decision='verified' WHERE decision IS NULL",
                        []
                    )?,
                    1
                );
                Ok(())
            })
            .unwrap();
        let mut p: Installation = storage::read(&root.join("installation.json")).unwrap();
        let now = profile::now().unwrap() + PERIOD;
        checkpoint(&state.connection.lock().unwrap(), root, &mut p, now, false).unwrap();
        assert!(p.journal.unwrap().active().position > 0);
        state.set_cursor(&other, "progress").unwrap();
        FAULT.set("");
        state.check_dispatch().unwrap();
    }
    #[test]
    fn j7_conflict_without_pending_operation_pins_retirement() {
        private_volume!();
        use revolution_drive_application::ports::Journal;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        FAULT.set("rotate");
        let account = AccountId::new("one");
        let first = profile::now().unwrap();
        state.set_cursor(&account, "baseline").unwrap();
        let p: Installation = storage::read(&root.join("installation.json")).unwrap();
        let old = p.journal.unwrap().cut.path(root).unwrap();
        state
            .conflict(
                &account,
                None,
                Path::new("file"),
                "unknown-outcome",
                "revision",
            )
            .unwrap();
        for day in 1..=10 {
            state
                .set_cursor(&AccountId::new("other"), &day.to_string())
                .unwrap();
            backup::due(
                &state.connection.lock().unwrap(),
                root,
                &p.id,
                first + day * 86400,
            )
            .unwrap();
        }
        let c = state.connection.lock().unwrap();
        assert!(state.lease.check().is_ok());
        assert!(live(&c).unwrap());
        retire(root, &c).unwrap();
        let p: Installation = storage::read(&root.join("installation.json")).unwrap();
        assert_eq!(p.journal.unwrap().floor.position, 0);
        assert!(old.exists());
        FAULT.set("");
    }

    #[test]
    fn j7_open_dependency_cannot_be_hidden_by_a_matching_snapshot() {
        private_volume!();
        use revolution_drive_application::ports::{Intent, Journal};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        FAULT.set("rotate");
        let account = AccountId::new("one");
        let mut intent = Intent::provider(
            &account,
            "stream-create",
            None,
            Some(&crate::DriveItemId::new("parent")),
            "one",
        );
        intent.revision = "3:1".into();
        intent.digest = Some("digest".into());
        intent.stage = Some("pending".into());
        let op = state.enqueue(intent).unwrap();
        let bound = state
            .bind(&op, &crate::DriveItemId::new("reserved"))
            .unwrap();
        let at: Installation = storage::read(&root.join("installation.json")).unwrap();
        let binding = at.journal.unwrap().cut.path(root).unwrap();
        state.dispatch(&bound).unwrap();
        state.uncertain(&bound).unwrap();
        for n in 0..12 {
            state
                .set_cursor(&AccountId::new("independent"), &n.to_string())
                .unwrap()
        }
        let p: Installation = storage::read(&root.join("installation.json")).unwrap();
        let b = p.journal.as_ref().unwrap();
        assert_eq!(b.active().position, 0);
        assert_eq!(backup::snapshots(root, &["technical"]).unwrap().len(), 2);
        let u = state.uploads().unwrap().remove(0);
        assert_eq!(u.operation.planned, bound.planned);
        assert_eq!(u.operation.phase, "uncertain");
        assert_eq!((u.writes, u.probes, u.operation.attempts), (1, 0, 1));
        assert!(state.dispatch(&u.operation).is_err());
        assert!(
            state
                .bind(&u.operation, &crate::DriveItemId::new("other"))
                .is_err()
        );
        state.create_backup().unwrap();
        let path = backup::snapshots(root, &["manual"]).unwrap().pop().unwrap();
        let (_, mut copy) = backup::verified(&path, Kind::State, &p.id).unwrap();
        assert!(covered(root, &p, &copy, Some(&b.cut)));
        fs::remove_file(binding).unwrap();
        assert!(!covered(root, &p, &copy, Some(&b.cut)));
        assert!(restore(root, &p, &mut copy, false, &mut Default::default()).is_err());
        assert!(state.check_dispatch().is_err());
        FAULT.set("");
    }

    #[test]
    fn j7_damage_at_the_exact_technical_cut_requires_exclusive_restart() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let first = Profile::initialize(root).unwrap().0;
        let second = Profile::open(root).unwrap().0;
        FAULT.set("rotate");
        for i in 1..=8 {
            first
                .set_cursor(&AccountId::new("one"), &i.to_string())
                .unwrap();
        }
        FAULT.set("");
        let p: Installation = storage::read(&root.join("installation.json")).unwrap();
        let b = p.journal.unwrap();
        assert_eq!(b.active(), &b.cut);
        let path = b.cut.path(root).unwrap();
        let original = read_bytes(&path).unwrap();
        let mut bad = original.clone();
        bad[20] ^= 1;
        fs::write(&path, bad).unwrap();
        assert!(first.check_dispatch().is_err());
        assert!(root.join("maintenance.json").is_file());
        fs::write(&path, original).unwrap();
        assert!(second.check_dispatch().is_err());
        assert!(first.check_dispatch().is_err());
        drop((first, second));
        Profile::open(root).unwrap().0.check_dispatch().unwrap();
    }
    #[test]
    fn j7_observed_damage_holds_existing_clients_before_the_deadline() {
        private_volume!();
        for diagnostic in [true, false] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let state = Profile::initialize(root).unwrap().0;
            FAULT.set("rotate");
            let owner = AccountId::new("one");
            state.set_cursor(&owner, "1").unwrap();
            let p: Installation = storage::read(&root.join("installation.json")).unwrap();
            let old = p.journal.unwrap().cut.path(root).unwrap();
            for i in 2..=8 {
                state.set_cursor(&owner, &i.to_string()).unwrap()
            }
            FAULT.set("");
            let original = read_bytes(&old).unwrap();
            let mut bad = original.clone();
            bad[20] ^= 1;
            fs::write(&old, bad).unwrap();
            state.check_dispatch().unwrap();
            if diagnostic {
                assert!(status(root).is_err())
            } else {
                assert!(Profile::open(root).is_err())
            }
            assert!(root.join("maintenance.json").is_file());
            fs::write(old, original).unwrap();
            assert!(state.check_dispatch().is_err());
            drop(state);
            Profile::open(root).unwrap().0.check_dispatch().unwrap();
        }
    }

    #[test]
    fn j7_lost_newest_group_cannot_erase_the_independent_witness() {
        private_volume!();
        use revolution_drive_application::ports::{Intent, Journal};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        FAULT.set("rotate");
        let account = AccountId::new("one");
        let op = state
            .enqueue(Intent::provider(
                &account,
                "create",
                None,
                Some(&crate::DriveItemId::new("parent")),
                "one",
            ))
            .unwrap();
        state.create_backup().unwrap();
        let marker = root.join("installation.json");
        let older = fs::read(&marker).unwrap();
        state.dispatch(&op).unwrap();
        let current: Installation = storage::read(&marker).unwrap();
        let path = current.journal.unwrap().cut.path(root).unwrap();
        let witness = fs::read(root.join("journal-head.json")).unwrap();
        drop(state);
        fs::remove_file(path).unwrap();
        fs::write(marker, older).unwrap();
        fs::remove_file(root.join("state.sqlite3")).unwrap();
        assert!(Profile::open(root).is_err());
        let report = crate::recovery::Incident::status(root).unwrap().unwrap();
        assert!(report.restored_commits.is_none());
        assert_eq!(fs::read(root.join("journal-head.json")).unwrap(), witness);
        FAULT.set("");
    }

    #[test]
    fn rp05_waiting_image_does_not_consume_a_reserved_receipt() {
        private_volume!();
        use revolution_drive_application::ports::{Intent, Journal};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        FAULT.set("waiting-room");
        let state = Profile::initialize(root).unwrap().0;
        let account = AccountId::new("one");
        let parent = crate::DriveItemId::new("parent");
        let id = crate::DriveItemId::new("reserved");
        let op = state
            .enqueue(Intent::provider(
                &account,
                "stream-mkdir",
                None,
                Some(&parent),
                "new",
            ))
            .unwrap();
        let op = state.bind(&op, &id).unwrap();
        state.dispatch(&op).unwrap();
        {
            let protection = storage::replay(root).unwrap();
            let (own, total) = storage::reservations(root).unwrap();
            assert!(own > 0);
            assert_eq!(own, total);
            assert_eq!(protection.pending_for_test(root), Some(own));
        }
        let marker = root.join("installation.json");
        let mut p: Installation = storage::read(&marker).unwrap();
        let before = profile::now().unwrap() - PERIOD;
        p.journal.as_mut().unwrap().policy.captured = before;
        storage::json(&marker, &p, true).unwrap();
        FAULT.set("waiting-image");
        let maintenance = state.maintain();
        state.confirm(&op, &id, &[]).unwrap();
        maintenance.unwrap();
        assert!(storage::shortfall(root).unwrap() >= 88 << 20);
        assert!(state.pending(&account).unwrap().is_empty());
        let p: Installation = storage::read(&marker).unwrap();
        assert_eq!(p.journal.unwrap().policy.captured, before);
        assert!(!state.critical_space());
        assert!(!root.join("maintenance.json").exists());
        state.check_dispatch().unwrap();
        state.manual_pause(true).unwrap();
        state.maintain().unwrap();
        assert!(state.check_dispatch().is_err());
        FAULT.set("waiting-room");
        state.maintain().unwrap();
        assert!(state.check_dispatch().is_err());
        state.manual_pause(false).unwrap();
        state.check_dispatch().unwrap();
        let p: Installation = storage::read(&marker).unwrap();
        assert!(p.journal.unwrap().policy.captured > before);
        FAULT.set("");
    }
    #[test]
    fn rp05_pre_copy_refusal_is_retryable_and_recovery_freezes_overdue_audit() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        state.set_cursor(&AccountId::new("one"), "first").unwrap();
        let marker = root.join("installation.json");
        let mut p: Installation = storage::read(&marker).unwrap();
        p.journal.as_mut().unwrap().policy.captured = profile::now().unwrap() - PERIOD;
        storage::json(&marker, &p, true).unwrap();
        FAULT.set("image-capacity");
        state.maintain().unwrap();
        assert!(!state.critical_space());
        assert!(storage::shortfall(root).unwrap() > 0);
        assert!(!root.join("maintenance.json").exists());
        state.check_dispatch().unwrap();
        FAULT.set("critical-image");
        assert!(state.maintain().is_err());
        assert!(state.critical_space());
        assert!(!root.join("maintenance.json").exists());
        assert!(state.check_dispatch().is_err());
        FAULT.set("");
        state.maintain().unwrap();
        state.check_dispatch().unwrap();
        assert!(!state.critical_space());
        let image = backup::snapshots(root, &["technical"])
            .unwrap()
            .pop()
            .unwrap();
        let id = storage::read::<backup::Snapshot>(&image).unwrap().snapshot;
        let mut p: Installation = storage::read(&marker).unwrap();
        p.journal.as_mut().unwrap().policy.audit = profile::now().unwrap() - PERIOD;
        storage::json(&marker, &p, true).unwrap();
        let before = fs::read(&marker).unwrap();
        crate::recovery::choose(root, &id).unwrap();
        assert!(state.check_dispatch().is_err());
        assert_eq!(before, fs::read(&marker).unwrap());
        drop(state);
        assert!(Profile::open(root).is_err());
        let report = crate::recovery::Incident::status(root).unwrap().unwrap();
        assert_eq!(report.selected, Some(id));
        assert_eq!(report.restored_commits, Some(0));
    }
    #[test]
    fn j7_cold_start_checks_covered_bytes_even_with_a_newer_image() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let s = Profile::initialize(root).unwrap().0;
        FAULT.set("rotate");
        for i in 1..=8 {
            s.set_cursor(&AccountId::new("one"), &i.to_string())
                .unwrap();
        }
        FAULT.set("");
        let p: Installation = storage::read(&root.join("installation.json")).unwrap();
        let b = p.journal.unwrap();
        assert_eq!(b.active(), &b.cut);
        let path = group::Segment::load(root, &p.id, &b.cut, true)
            .unwrap()
            .prior()
            .path(root)
            .unwrap();
        let image = backup::snapshots(root, &["technical"])
            .unwrap()
            .pop()
            .unwrap();
        drop(s);
        let original = read_bytes(&path).unwrap();
        let mut bad = original.clone();
        bad[22] ^= 1;
        fs::write(&path, &bad).unwrap();
        assert!(Profile::open(root).is_err());
        assert_eq!(read_bytes(&path).unwrap(), bad);
        let health = crate::recovery::health(root).unwrap();
        assert!(health.maintenance);
        assert_eq!(health.active_valid, Some(true));
        assert_eq!(health.archive_valid, Some(false));
        assert_eq!(health.interval, Some((13, 14)));
        assert!(
            health
                .backups
                .iter()
                .any(|b| b.class == "technical" && b.continuous == Some(true))
        );
        assert!(health.backups.iter().any(|b| b.continuous == Some(false)));
        let (_, copy) = backup::verified(&image, Kind::State, &p.id).unwrap();
        assert_eq!(
            copy.query_row("SELECT COUNT(*) FROM cursors", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        drop(copy);
        fs::write(&path, original).unwrap();
        Profile::open(root).unwrap().0.check_dispatch().unwrap();
    }
    #[test]
    fn j7_archive_deadline_and_exclusive_restart() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let s = Profile::initialize(root).unwrap().0;
        let other = Profile::open(root).unwrap().0;
        let owner = AccountId::new("one");
        FAULT.set("rotate");
        for i in 1..=8 {
            s.set_cursor(&owner, &i.to_string()).unwrap();
        }
        FAULT.set("");
        let marker = root.join("installation.json");
        let p: Installation = storage::read(&marker).unwrap();
        let b = p.journal.unwrap();
        assert_eq!(b.active(), &b.cut);
        let path = b.cut.path(root).unwrap();
        let previous = group::Segment::load(root, &p.id, &b.cut, true)
            .unwrap()
            .prior()
            .path(root)
            .unwrap();
        assert_ne!(path, previous);
        s.set_cursor(&owner, "following").unwrap();
        progress(&s.connection.lock().unwrap(), root, true).unwrap();
        assert_eq!(backup::snapshots(root, &["technical"]).unwrap().len(), 2);
        let mut p: Installation = storage::read(&marker).unwrap();
        let bytes = read_bytes(&previous).unwrap();
        let mut bad = bytes.clone();
        bad[22] ^= 1;
        fs::write(&previous, bad).unwrap();
        s.check_dispatch().unwrap();
        p.journal.as_mut().unwrap().policy.audit = profile::now().unwrap() - PERIOD;
        storage::json(&marker, &p, true).unwrap();
        assert!(other.check_dispatch().is_err());
        assert!(root.join("maintenance.json").is_file());
        fs::write(previous, bytes).unwrap();
        assert!(s.check_dispatch().is_err());
        drop((s, other));
        Profile::open(root).unwrap().0.check_dispatch().unwrap();
    }
    #[test]
    fn rp05_refused_audit_timestamp_does_not_move_the_deadline() {
        private_volume!();
        let volume = tempfile::tempdir().unwrap();
        let own = tempfile::tempdir_in(volume.path()).unwrap();
        let root = own.path();
        let state = Profile::initialize(root).unwrap().0;
        let marker = root.join("installation.json");
        let mut p: Installation = storage::read(&marker).unwrap();
        let now = profile::now().unwrap();
        p.journal.as_mut().unwrap().policy.audit = now - PERIOD;
        storage::json(&marker, &p, true).unwrap();
        let prior = std::fs::read(&marker).unwrap();
        let old = FAULT.replace("small-headroom");
        let mut work = ArchiveAudit::default();
        for _ in 0..2 {
            assert!(!state.archive_step(&mut work).unwrap());
            assert_eq!(std::fs::read(&marker).unwrap(), prior);
            assert!(!root.join("maintenance.json").exists());
        }
        FAULT.set("small-recovered");
        assert!(!state.archive_step(&mut work).unwrap());
        let next: Installation = storage::read(&marker).unwrap();
        assert!(next.journal.unwrap().policy.audit >= now);
        state.check_dispatch().unwrap();
        FAULT.set(old);
    }
    #[test]
    fn j7_background_cycle_rechecks_coverage_and_never_renews_a_partial_scan() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        FAULT.set("rotate");
        for i in 1..=8 {
            state
                .set_cursor(&AccountId::new("one"), &i.to_string())
                .unwrap()
        }
        FAULT.set("");
        let path = root.join("installation.json");
        let mut record: Installation = storage::read(&path).unwrap();
        let mut work = ArchiveAudit::default();
        let b = record.journal.as_ref().unwrap();
        let old = b.policy.audit;
        let ticks = b.policy.uptime;
        assert!(
            work.step(root, &mut record, old + 600, ticks + 600)
                .unwrap()
        );
        assert_eq!(record.journal.as_ref().unwrap().policy.audit, old);
        drop(work);
        let mut restarted = ArchiveAudit::default();
        for n in 0..8 {
            assert_eq!(
                restarted
                    .step(root, &mut record, old + 601 + n, ticks + 601 + n)
                    .unwrap(),
                n != 7
            );
        }
        let published: Installation = storage::read(&path).unwrap();
        assert_eq!(published.journal.unwrap().policy.audit, old + 601);
    }

    #[test]
    fn j7_starved_audit_restarts_on_new_coverage_and_never_renews_a_damaged_range() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let s = Profile::initialize(root).unwrap().0;
        let other = Profile::open(root).unwrap().0;
        let owner = AccountId::new("one");
        let marker = root.join("installation.json");
        let current = || storage::read::<Installation>(&marker).unwrap();
        let mut work = ArchiveAudit::default();
        FAULT.set("rotate");
        for i in 1..=8 {
            s.set_cursor(&owner, &i.to_string()).unwrap();
        }
        let mut p = current();
        let original = p.journal.as_ref().unwrap();
        let first = original.active().path(root).unwrap();
        let old = original.policy.audit;
        let ticks = original.policy.uptime;
        assert!(work.step(root, &mut p, old + 600, ticks + 600).unwrap());
        for i in 9..=16 {
            // The profile writer is busy on every scheduled audit turn.
            let lock = storage::lock(&s.lock_dir.join("authority")).unwrap();
            lock.lock().unwrap();
            assert!(other.archive_step(&mut work).unwrap());
            drop(lock);
            s.set_cursor(&owner, &i.to_string()).unwrap();
            assert_eq!(current().journal.unwrap().policy.audit, old);
        }
        FAULT.set("");
        let mut p = current();
        assert_ne!(
            p.journal.as_ref().unwrap().active().path(root).unwrap(),
            first
        );
        assert!(work.step(root, &mut p, old + 850, ticks + 850).unwrap());
        assert_eq!(work.0.as_ref().unwrap().started, old + 850);
        assert_eq!(current().journal.unwrap().policy.audit, old);
        let mut bytes = read_bytes(&first).unwrap();
        bytes[22] ^= 1;
        fs::write(&first, bytes).unwrap();
        p.journal.as_mut().unwrap().policy.audit = profile::now().unwrap() - PERIOD;
        storage::json(&marker, &p, true).unwrap();
        assert!(other.archive_step(&mut work).is_err());
        assert!(work.0.is_none());
        assert_eq!(
            current().journal.unwrap().policy.audit,
            p.journal.unwrap().policy.audit
        );
        assert!(root.join("maintenance.json").is_file());
        assert!(s.check_dispatch().is_err());
        assert!(other.check_dispatch().is_err());
    }
    #[test]
    fn j7_audit_clock_and_sleep() {
        private_volume!();
        let p = Policy {
            audit: 1100,
            uptime: 400,
            ..Default::default()
        };
        assert!(!p.overdue(1999, 1299));
        for (now, tick) in [
            (2000, 1300),
            (1999, 1300),
            (1100, 1301),
            (1000, 401),
            (1500, 401),
            (1100, 399),
        ] {
            assert!(p.overdue(now, tick));
        }
    }
}
