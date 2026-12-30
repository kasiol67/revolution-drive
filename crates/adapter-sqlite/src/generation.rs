//! Coordinate generation across grants without a SQLite transaction during HTTP.
//! Persist deadlines only. Unassigned identifiers never enter this file.
use super::{SqliteSyncState, profile, storage};
use revolution_drive_application::ports::{GenerationLease, PortError, UploadFailure};
use revolution_drive_domain::AccountId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Schedule {
    accounts: BTreeMap<String, Wait>,
    project: Wait,
    #[serde(default)]
    requests: BTreeMap<String, Wait>,
    #[serde(default)]
    global: Wait,
    #[serde(default)]
    parents: BTreeMap<String, BTreeMap<String, Wait>>,
}
#[derive(Default, Serialize, Deserialize)]
struct Wait {
    until: u64,
    failures: u32,
    #[serde(default)]
    stopped: bool,
}
impl Wait {
    fn record(&mut self, now: u64, delay: u64, jitter: u64) {
        let exponential = 5_u64 << self.failures.min(5);
        self.until = self
            .until
            .max(now.saturating_add(delay.max(exponential + jitter % 4)));
        self.failures = self.failures.saturating_add(1);
    }
}
struct Ticket {
    root: PathBuf,
    key: String,
    _flight: storage::Guard,
}
// A pending file is a complete, synced successor with absolute deadlines.
// The shared policy lock orders normal clients and recovery. No reader may
// consult the old policy until the successor is published and synced.
fn publish(
    root: &Path,
    pending: &Path,
    path: &Path,
    next: Option<&Schedule>,
    durable: &mut bool,
) -> profile::Result<()> {
    let peak = 1 << 20;
    storage::protect(root, peak)?.allocate_at(root, peak, |_| {
        if let Some(state) = next {
            #[cfg(test)]
            if crate::segments::FAULT.get() == "schedule-before-intent" {
                return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
            }
            storage::json(pending, state, true)?;
            *durable = true;
            #[cfg(test)]
            crate::checks::boundary("schedule-synced");
        }
        #[cfg(test)]
        if crate::segments::FAULT.get() == "quota-schedule" {
            return Err(std::io::Error::from(std::io::ErrorKind::QuotaExceeded).into());
        }
        storage::inspect(path)?;
        std::fs::rename(pending, path)?;
        #[cfg(test)]
        crate::checks::boundary("schedule-renamed");
        storage::directory(root, false)?.sync_all()?;
        Ok(())
    })
}
fn edit<T>(
    root: &Path,
    f: impl FnOnce(&mut Schedule) -> Result<(T, bool), PortError>,
) -> Result<T, PortError> {
    edit_policy(root, false, f)
}

fn hold(guard: &storage::Guard, locks: &Path) -> profile::Result<()> {
    // Do not allocate a data block when the filesystem is already full.
    guard.set_len(1)?;
    guard.sync_all()?;
    storage::directory(locks, false)?.sync_all()?;
    Ok(())
}
fn load(path: &Path, pending: &Path) -> profile::Result<(Schedule, bool)> {
    if storage::inspect(pending)? {
        Ok((storage::read(pending)?, true))
    } else if storage::inspect(path)? {
        Ok((storage::read(path)?, false))
    } else {
        Ok((Schedule::default(), false))
    }
}
fn edit_policy<T>(
    root: &Path,
    provider_wait: bool,
    f: impl FnOnce(&mut Schedule) -> Result<(T, bool), PortError>,
) -> Result<T, PortError> {
    let locks = root.join("locks");
    let guard = storage::lock(&locks.join("generation-policy")).map_err(PortError::new)?;
    guard.lock().map_err(PortError::new)?;
    if guard.metadata().map_err(PortError::new)?.len() != 0 {
        return Err(PortError::isolation());
    }
    let path = root.join("drive-schedule.json");
    let pending = root.join("drive-schedule.pending.json");
    let (mut state, retry) = match load(&path, &pending) {
        Ok(value) => value,
        Err(e) => {
            // A transient read failure must not discard an incoming wait.
            if provider_wait {
                hold(&guard, &locks).map_err(PortError::new)?;
            }
            return Err(PortError::new(e));
        }
    };
    // A concurrent reply may extend an unpublished deadline. Merge it
    // under the same lock, even when the previous rename failed.
    let result = f(&mut state);
    let dirty = matches!(result, Ok((_, true)));
    if dirty || retry {
        let mut durable = false;
        if let Err(error) = publish(root, &pending, &path, dirty.then_some(&state), &mut durable) {
            if dirty && !durable {
                // Storage could not even retain the new intent. Persist an
                // ambiguous state without allocating a data block. Do not
                // grant requests on the strength of an older valid file.
                hold(&guard, &locks).map_err(PortError::new)?;
            }
            return Err(PortError::new(error));
        }
    }
    result.map(|(value, _)| value)
}
fn owner_key(owner: &AccountId) -> String {
    format!("{:x}", Sha256::digest(owner.as_str().as_bytes()))
}

fn request_until(s: &Schedule, key: &str) -> u64 {
    s.requests
        .get(key)
        .map_or(0, |w| w.until)
        .max(s.global.until)
}

impl SqliteSyncState {
    /// Snapshot for the host timer only. Dispatch still checks the live policy.
    pub fn mirror_retry_deadlines(&self) -> Result<Vec<u64>, PortError> {
        let pending: Vec<_> = self
            .uploads()?
            .into_iter()
            .filter(|s| {
                !s.terminal
                    && s.operation.intent.mirror_transfer()
                    && matches!(s.operation.phase.as_str(), "retry" | "uncertain")
            })
            .collect();
        if pending.is_empty() {
            return Ok(Vec::new());
        }
        edit(&self.lease.root, |schedule| {
            let deadlines = pending
                .iter()
                .map(|u| {
                    let key = owner_key(&u.operation.intent.account);
                    u.deadline.max(request_until(schedule, &key))
                })
                .collect();
            Ok((deadlines, false))
        })
    }
}

fn guard(s: &Schedule, key: &str, now: u64) -> Result<(), PortError> {
    let until = request_until(s, key);
    if now < until {
        return Err(PortError::cooldown(until - now));
    }
    Ok(())
}
pub(super) fn check(state: &SqliteSyncState, owner: &AccountId, now: u64) -> Result<(), PortError> {
    edit(&state.lease.root, |s| {
        guard(s, &owner_key(owner), now)?;
        Ok(((), false))
    })
}
pub(super) fn throttle(
    state: &SqliteSyncState,
    owner: &AccountId,
    delay: u64,
    project: bool,
    now: u64,
    jitter: u64,
) -> Result<(), PortError> {
    throttle_root(&state.lease.root, owner, delay, project, now, jitter)
}
fn throttle_root(
    root: &Path,
    owner: &AccountId,
    delay: u64,
    project: bool,
    now: u64,
    jitter: u64,
) -> Result<(), PortError> {
    edit_policy(root, true, |s| {
        s.requests.retain(|_, w| w.until.saturating_add(900) >= now);
        let wait = if project {
            &mut s.global
        } else {
            s.requests.entry(owner_key(owner)).or_default()
        };
        if now < wait.until {
            // Concurrent replies from one wave can only extend the deadline.
            wait.until = wait.until.max(now.saturating_add(delay));
        } else {
            if now > wait.until.saturating_add(900) {
                wait.failures = 0;
            }
            wait.record(now, delay, jitter);
        }
        Ok(((), true))
    })
}
/// Recovery reads use the same policy file without opening a normal profile.
pub struct RecoveryLimits(pub PathBuf);
impl revolution_drive_application::ports::RequestLimits for RecoveryLimits {
    fn check(&self, owner: &AccountId) -> Result<(), PortError> {
        let now = profile::now().map_err(PortError::new)?;
        edit(&self.0, |s| {
            guard(s, &owner_key(owner), now)?;
            Ok(((), false))
        })
    }
    fn delay(&self, owner: &AccountId, seconds: u64, project: bool) -> Result<(), PortError> {
        let now = profile::retry_start().map_err(PortError::new)?;
        let jitter = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(PortError::new)?
            .subsec_nanos();
        throttle_root(&self.0, owner, seconds, project, now, jitter.into())
    }
}
fn proof(w: &Wait) -> String {
    format!(
        "allocation-{:x}",
        Sha256::digest(format!("{}-{}", w.until, w.failures))
    )
}
fn parent_key(parent: &revolution_drive_domain::DriveItemId) -> String {
    format!("{:x}", Sha256::digest(parent.as_str()))
}
pub(super) fn parent_ready(
    state: &SqliteSyncState,
    owner: &AccountId,
    parent: &revolution_drive_domain::DriveItemId,
    now: u64,
) -> Result<(), PortError> {
    edit(&state.lease.root, |s| {
        if let Some(wait) = s
            .parents
            .get(&owner_key(owner))
            .and_then(|parents| parents.get(&parent_key(parent)))
            && (wait.stopped || wait.until > now)
        {
            return Err(PortError::new(UploadFailure {
                permanent: wait.stopped,
                delay: wait.until.saturating_sub(now),
                before_send: true,
                rejected: true,
            }));
        }
        Ok(((), false))
    })
}
pub(super) fn parent_result(
    state: &SqliteSyncState,
    owner: &AccountId,
    parent: &revolution_drive_domain::DriveItemId,
    now: u64,
    failure: Option<UploadFailure>,
) -> Result<(), PortError> {
    edit(&state.lease.root, |s| {
        let key = owner_key(owner);
        let id = parent_key(parent);
        let parents = s.parents.entry(key.clone()).or_default();
        if let Some(w) = parents.get(&id)
            && (w.stopped || w.until > now)
        {
            return Err(PortError::isolation());
        }
        if let Some(reason) = failure {
            let wait = parents.entry(id).or_default();
            let mut randomness = [0u8; 1];
            getrandom::fill(&mut randomness).map_err(|_| PortError::isolation())?;
            wait.record(now, reason.delay, u64::from(randomness[0]));
            wait.stopped = reason.permanent || wait.failures >= 4;
            return Ok(((), true));
        }
        let changed = parents.remove(&id).is_some();
        if parents.is_empty() {
            s.parents.remove(&key);
        }
        Ok(((), changed))
    })
}
fn parent_proof(waits: &BTreeMap<String, Wait>) -> Option<String> {
    let mut digest = Sha256::new();
    let mut stopped = false;
    for (key, w) in waits.iter().filter(|(_, w)| w.stopped) {
        stopped = true;
        digest.update(key);
        digest.update(proof(w));
    }
    stopped.then(|| format!("allocation-parent-{:x}", digest.finalize()))
}
pub(super) fn issues(
    state: &SqliteSyncState,
    owners: &[AccountId],
) -> Result<Vec<(String, String)>, PortError> {
    // Reading the Problems list must never publish a schedule, clear
    // uncertainty or allow a retry. Keep this snapshot under the policy lock.
    let root = &state.lease.root;
    let guard = storage::lock(&root.join("locks/generation-policy")).map_err(PortError::new)?;
    guard.lock().map_err(PortError::new)?;
    if guard.metadata().map_err(PortError::new)?.len() != 0 {
        return Err(PortError::isolation());
    }
    let (s, _) = load(
        &root.join("drive-schedule.json"),
        &root.join("drive-schedule.pending.json"),
    )
    .map_err(PortError::new)?;
    let mut items: Vec<_> = owners
        .iter()
        .filter_map(|a| {
            let wait = s.accounts.get(&owner_key(a)).filter(|w| w.stopped)?;
            Some((a.to_string(), proof(wait)))
        })
        .collect();
    for owner in owners {
        if let Some(receipt) = s.parents.get(&owner_key(owner)).and_then(parent_proof) {
            items.push((owner.to_string(), receipt))
        }
    }
    Ok(items)
}
pub(super) fn retry(
    state: &SqliteSyncState,
    owner: &AccountId,
    expected: &str,
    now: u64,
) -> Result<(), PortError> {
    edit(&state.lease.root, |s| {
        let key = owner_key(owner);
        guard(s, &key, now)?;
        if let Some(parents) = s.parents.get_mut(&key)
            && parent_proof(parents).as_deref() == Some(expected)
        {
            if parents.values().any(|w| w.stopped && w.until > now) {
                return Err(PortError::isolation());
            }
            for w in parents.values_mut().filter(|w| w.stopped) {
                w.stopped = false;
                w.failures = 3;
            }
            return Ok(((), true));
        }
        let w = s
            .accounts
            .get_mut(&key)
            .filter(|w| {
                w.stopped && proof(w) == expected && w.until <= now && s.project.until <= now
            })
            .ok_or_else(PortError::isolation)?;
        w.stopped = false;
        w.failures = 3;
        Ok(((), true))
    })
}
pub(super) fn admission(
    root: &std::path::Path,
    owner: &AccountId,
    now: u64,
) -> Result<(), PortError> {
    let key = owner_key(owner);
    edit(root, |s| {
        guard(s, &key, now)?;
        if s.accounts.get(&key).is_some_and(|w| w.stopped) {
            return Err(PortError::isolation());
        }
        let until = s
            .accounts
            .get(&key)
            .map_or(0, |w| w.until)
            .max(s.project.until);
        if now < until {
            return Err(PortError::new(UploadFailure {
                delay: until - now,
                permanent: false,
                before_send: true,
                rejected: true,
            }));
        }
        Ok(((), false))
    })
}
impl Ticket {
    fn start(state: &SqliteSyncState, owner: &AccountId, now: u64) -> Result<Self, PortError> {
        let key = format!("{:x}", Sha256::digest(owner.as_str().as_bytes()));
        let root = state.lease.root.clone();
        let flight = storage::lock(&state.lock_dir.join(format!("generate-{key}")))
            .map_err(PortError::new)?;
        flight.try_lock().map_err(PortError::new)?;
        admission(&root, owner, now)?;
        Ok(Self {
            root,
            key,
            _flight: flight,
        })
    }
    fn finish(
        self,
        failure: Option<UploadFailure>,
        project: bool,
        now: u64,
        jitter: u64,
    ) -> Result<(), PortError> {
        edit(&self.root, |s| {
            if let Some(reason) = failure {
                if project {
                    s.project.record(now, reason.delay, jitter);
                }
                let w = s.accounts.entry(self.key.clone()).or_default();
                if project {
                    // One project incident must not also extend a user-only limit.
                    w.until = w.until.max(s.project.until);
                    w.failures = w.failures.saturating_add(1);
                } else {
                    w.record(now, reason.delay, jitter);
                }
                w.stopped = reason.permanent || w.failures >= 4;
                return Ok(((), true));
            }
            let mut changed = s.accounts.remove(&self.key).is_some();
            if s.project.until != 0 && s.project.until <= now {
                s.project = Wait::default();
                changed = true
            }
            Ok(((), changed))
        })
    }
}
impl GenerationLease for Ticket {
    fn report(
        self: Box<Self>,
        failure: Option<UploadFailure>,
        project: bool,
    ) -> Result<(), PortError> {
        let now = if failure.is_some() {
            profile::retry_start()
        } else {
            profile::now()
        }
        .map_err(PortError::new)?;
        let jitter = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(PortError::new)?
            .subsec_nanos();
        self.finish(failure, project, now, jitter.into())
    }
}
pub(super) fn begin(
    state: &SqliteSyncState,
    owner: &AccountId,
) -> Result<Box<dyn GenerationLease>, PortError> {
    Ok(Box::new(Ticket::start(
        state,
        owner,
        profile::now().map_err(PortError::new)?,
    )?))
}

#[test]
fn q02_deadlines_survive_clients_and_do_not_mix_account_and_project() {
    private_volume!();
    let tmp = tempfile::tempdir().unwrap();
    let state = crate::Profile::initialize(tmp.path()).unwrap().0;
    let other = crate::Profile::open(tmp.path()).unwrap().0;
    let a = AccountId::new("one");
    let b = AccountId::new("two");
    let mut fail = UploadFailure {
        permanent: false,
        rejected: true,
        before_send: true,
        delay: 121,
    };
    let flight = Ticket::start(&state, &a, 10).unwrap();
    assert!(Ticket::start(&other, &a, 10).is_err());
    flight.finish(Some(fail), false, 11, 2).unwrap();
    assert!(Ticket::start(&other, &a, 131).is_err());
    Ticket::start(&other, &b, 12)
        .unwrap()
        .finish(None, false, 15, 0)
        .unwrap();
    drop((other, state));
    let state = crate::Profile::open(tmp.path()).unwrap().0;
    assert!(Ticket::start(&state, &a, 131).is_err());
    fail.delay = 0;
    Ticket::start(&state, &a, 132)
        .unwrap()
        .finish(Some(fail), false, 134, 3)
        .unwrap();
    assert!(Ticket::start(&state, &a, 146).is_err());
    Ticket::start(&state, &a, 147)
        .unwrap()
        .finish(Some(fail), true, 150, 1)
        .unwrap();
    assert!(Ticket::start(&state, &b, 155).is_err());
    Ticket::start(&state, &b, 156)
        .unwrap()
        .finish(None, false, 156, 0)
        .unwrap();
    assert!(Ticket::start(&state, &a, 157).is_ok());
}

#[test]
fn q02_project_and_user_limits_cover_reads_and_claims_and_keep_one_retry() {
    private_volume!();
    use crate::problems::{Category, Request};
    let tmp = tempfile::tempdir().unwrap();
    let state = crate::Profile::initialize(tmp.path()).unwrap().0;
    let other = crate::Profile::open(tmp.path()).unwrap().0;
    let a = AccountId::new("one");
    let b = AccountId::new("two");
    throttle(&state, &a, 120, false, 30, 3).unwrap();
    throttle(&other, &a, 1, false, 31, 2).unwrap();
    edit(&other.lease.root, |schedule| {
        assert_eq!(request_until(schedule, &owner_key(&a)), 150);
        assert_eq!(request_until(schedule, &owner_key(&b)), 0);
        Ok(((), false))
    })
    .unwrap();
    assert!(check(&other, &a, 149).is_err());
    assert!(Ticket::start(&state, &a, 149).is_err());
    check(&other, &b, 31).unwrap();
    check(&other, &a, 150).unwrap();
    throttle(&state, &b, 0, true, 150, 3).unwrap();
    assert!(check(&other, &a, 157).is_err());
    assert!(Ticket::start(&state, &b, 157).is_err());
    check(&other, &a, 158).unwrap();
    let fail = UploadFailure {
        permanent: false,
        rejected: true,
        before_send: true,
        delay: 0,
    };
    for t in [160, 165, 175, 195] {
        Ticket::start(&state, &a, t)
            .unwrap()
            .finish(Some(fail), false, t, 0)
            .unwrap();
    }
    drop((state, other));
    let state = crate::Profile::open(tmp.path()).unwrap().0;
    let owners = [a.clone(), b.clone()];
    let result = state
        .problems(&owners, "generation", Request::Poll(true))
        .unwrap();
    assert_eq!(result.notices.len(), 1);
    let issue = &result.issues[0];
    assert!(issue.allocation() && issue.upload.is_none() && issue.category == Category::Transfer);
    assert_eq!(issue.account, a.as_str());
    assert!(
        state
            .problems(&owners, "generation", Request::Poll(true))
            .unwrap()
            .notices
            .is_empty()
    );
    assert!(Ticket::start(&state, &a, 240).is_err());
    assert!(Ticket::start(&state, &b, 240).is_ok());
    assert!(state.uploads().unwrap().is_empty());
    let id = issues(&state, &owners).unwrap().remove(0).1;
    assert!(retry(&state, &a, &id, 234).is_err());
    retry(&state, &a, &id, 235).unwrap();
    assert!(retry(&state, &a, &id, 235).is_err());
    Ticket::start(&state, &a, 236)
        .unwrap()
        .finish(Some(fail), false, 236, 0)
        .unwrap();
    assert!(Ticket::start(&state, &a, 400).is_err());
    assert!(retry(&state, &a, &id, 400).is_err());
    assert!(
        !std::fs::read_to_string(tmp.path().join("drive-schedule.json"))
            .unwrap()
            .contains("one")
    );
}

#[test]
fn q02_sleep_never_grants_new_rounds_and_recovery_observes_account_deadlines() {
    private_volume!();
    use revolution_drive_application::ports::RequestLimits;
    let tmp = tempfile::tempdir().unwrap();
    let state = crate::Profile::initialize(tmp.path()).unwrap().0;
    let owner = AccountId::new("one");
    let other = AccountId::new("two");
    let fail = UploadFailure {
        permanent: false,
        rejected: true,
        before_send: true,
        delay: 0,
    };
    for t in [10, 2010, 4010, 6010] {
        Ticket::start(&state, &owner, t)
            .unwrap()
            .finish(Some(fail), false, t, 0)
            .unwrap();
    }
    let key = issues(&state, std::slice::from_ref(&owner))
        .unwrap()
        .remove(0)
        .1;
    assert!(Ticket::start(&state, &owner, 9000).is_err());
    retry(&state, &owner, &key, 9000).unwrap();
    Ticket::start(&state, &owner, 12000)
        .unwrap()
        .finish(Some(fail), false, 12000, 0)
        .unwrap();
    assert!(Ticket::start(&state, &owner, 15000).is_err());
    let recovery = RecoveryLimits(tmp.path().to_owned());
    recovery.delay(&owner, 120, false).unwrap();
    let now = profile::now().unwrap();
    let e = check(&state, &owner, now).unwrap_err().upload_failure();
    assert!(!e.rejected && !e.before_send && e.delay >= 119);
    recovery.check(&other).unwrap();
    throttle(&state, &other, 120, true, now, 1).unwrap();
    assert!(recovery.check(&other).is_err());
}

#[test]
fn q02_unpublished_throttle_holds_a_peer_and_replays_its_original_scope() {
    private_volume!();
    use crate::{Profile, segments::FAULT};
    use revolution_drive_application::ports::RequestLimits;
    for project in [true, false] {
        let volume = tempfile::tempdir().unwrap();
        let own = tempfile::tempdir_in(volume.path()).unwrap();
        let peer = tempfile::tempdir_in(volume.path()).unwrap();
        let root = own.path();
        let state = Profile::initialize(root).unwrap().0;
        let other = Profile::open(root).unwrap().0;
        drop(Profile::initialize(peer.path()).unwrap());
        let a = AccountId::new("one");
        let b = AccountId::new("two");
        let now = profile::now().unwrap();
        throttle(&state, &a, 10, false, now - 30, 0).unwrap();
        let old = FAULT.replace("quota-schedule");
        assert!(throttle(&state, &a, 120, project, now, 0).is_err());
        assert!(root.join("drive-schedule.pending.json").exists());
        assert!(issues(&other, &[a.clone(), b.clone()]).unwrap().is_empty());
        assert!(root.join("drive-schedule.pending.json").exists());
        FAULT.set("quota-active");
        assert!(check(&other, &a, now + 119).is_err());
        assert!(check(&other, &b, now + 119).is_err());
        assert!(storage::protect(peer.path(), 1).is_err());
        drop((state, other));
        let recovery = RecoveryLimits(root.to_path_buf());
        assert!(recovery.check(&b).is_err());
        FAULT.set("quota-resolved");
        let reopen = Profile::open(root).unwrap().0;
        assert!(
            check(&reopen, &a, now + 119)
                .unwrap_err()
                .deferred_request()
        );
        assert_eq!(check(&reopen, &b, now + 119).is_err(), project);
        assert!(recovery.check(&a).unwrap_err().deferred_request());
        assert_eq!(recovery.check(&b).is_err(), project);
        check(&reopen, &b, now + 120).unwrap();
        check(&reopen, &a, now + 120).unwrap();
        assert!(!root.join("drive-schedule.pending.json").exists());
        drop(reopen);
        let fresh = Profile::open(root).unwrap().0;
        assert_eq!(check(&fresh, &b, now + 119).is_err(), project);
        FAULT.set(old);
    }
}

#[test]
fn q02_later_reply_can_only_extend_a_pending_deadline() {
    private_volume!();
    use crate::{Profile, segments::FAULT};
    let tmp = tempfile::tempdir().unwrap();
    let own = tempfile::tempdir_in(tmp.path()).unwrap();
    let root = own.path();
    let state = Profile::initialize(root).unwrap().0;
    let other = Profile::open(root).unwrap().0;
    let a = AccountId::new("one");
    let b = AccountId::new("two");
    let previous = FAULT.replace("quota-schedule");
    assert!(throttle(&state, &a, 120, true, 30, 0).is_err());
    FAULT.set("quota-resolved");
    throttle(&other, &b, 10, true, 31, 0).unwrap();
    assert!(check(&other, &b, 149).unwrap_err().deferred_request());
    check(&state, &a, 150).unwrap();
    FAULT.set("quota-schedule");
    assert!(throttle(&state, &a, 120, false, 160, 0).is_err());
    FAULT.set("quota-resolved");
    throttle(&other, &b, 180, true, 165, 0).unwrap();
    assert!(check(&state, &b, 344).unwrap_err().deferred_request());
    check(&state, &a, 345).unwrap();
    FAULT.set(previous);
}
#[test]
fn q02_missing_intent_cannot_reenable_dispatch_on_a_stale_policy() {
    private_volume!();
    use crate::{Profile, segments::FAULT};
    use revolution_drive_application::ports::RequestLimits;
    let tmp = tempfile::tempdir().unwrap();
    let own = tempfile::tempdir_in(tmp.path()).unwrap();
    let root = own.path();
    let state = Profile::initialize(root).unwrap().0;
    let a = AccountId::new("one");
    let b = AccountId::new("two");
    throttle(&state, &a, 1, false, 10, 0).unwrap();
    let previous = FAULT.replace("schedule-before-intent");
    assert!(throttle(&state, &a, 120, true, 30, 0).is_err());
    FAULT.set("quota-resolved");
    drop(state);
    let state = Profile::open(root).unwrap().0;
    assert!(check(&state, &b, 149).unwrap_err().is_isolation());
    let recovery = RecoveryLimits(root.to_path_buf());
    assert!(recovery.check(&b).unwrap_err().is_isolation());
    assert!(Ticket::start(&state, &b, 149).is_err());
    FAULT.set(previous);
}

#[test]
fn q02_process_death_before_and_after_schedule_rename_keeps_the_project_wait() {
    private_volume!();
    for step in ["schedule-synced", "schedule-renamed"] {
        let d = tempfile::Builder::new()
            .prefix("rd-worker-")
            .tempdir()
            .unwrap();
        let root = d.path();
        let other = AccountId::new("two");
        let state = crate::Profile::initialize(root).unwrap().0;
        throttle(&state, &other, 5, false, 10, 0).unwrap();
        drop(state);
        crate::checks::kill_at(root, step);
        assert_eq!(
            root.join("drive-schedule.pending.json").exists(),
            step == "schedule-synced"
        );
        let state = crate::Profile::open(root).unwrap().0;
        let error = check(&state, &other, 219).unwrap_err();
        assert!(error.deferred_request());
        assert_eq!(error.upload_failure().delay, 1);
        assert!(Ticket::start(&state, &other, 219).is_err());
        check(&state, &other, 220).unwrap();
        assert!(!root.join("drive-schedule.pending.json").exists());
    }
}

#[test]
fn q02_unreadable_previous_schedule_does_not_discard_a_project_wait() {
    private_volume!();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let state = crate::Profile::initialize(root).unwrap().0;
    let a = AccountId::new("one");
    let b = AccountId::new("two");
    let path = root.join("drive-schedule.json");
    throttle(&state, &a, 5, false, 10, 0).unwrap();
    let old = std::fs::read(&path).unwrap();
    std::fs::write(&path, b"{").unwrap();
    assert!(throttle(&state, &a, 120, true, 30, 0).is_err());
    std::fs::write(&path, old).unwrap();
    assert!(check(&state, &b, 149).unwrap_err().is_isolation());
}

#[test]
fn q02_unavailable_schedule_retains_other_problems_and_never_grants_a_retry() {
    private_volume!();
    use crate::{
        Profile,
        problems::{Category, Request},
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let owners = [AccountId::new("one"), AccountId::new("two")];
    let state = Profile::initialize(root).unwrap().0;
    state
        .file_failures("two", &[("private".into(), "version".into())])
        .unwrap();
    let first = state
        .problems(&owners, "generation", Request::Poll(true))
        .unwrap();
    let other = first
        .notices
        .iter()
        .find(|notice| notice.2 == Category::Download)
        .unwrap();
    let path = root.join("drive-schedule.json");
    std::fs::write(&path, b"{").unwrap();
    assert!(throttle(&state, &owners[0], 120, true, 30, 0).is_err());
    drop(state);
    let reopened = Profile::open(root).unwrap().0;
    let query = |request| reopened.problems(&owners, "generation", request).unwrap();
    let alert = query(Request::Poll(true));
    assert_eq!(alert.notices.len(), 1);
    let (_, target, category, count) = &alert.notices[0];
    assert_eq!(*count, 1);
    assert_eq!(*category, Category::Schedule);
    assert!(alert.withdraw.is_empty());
    assert!(query(Request::Poll(true)).notices.is_empty());
    let visible = query(Request::Resolve(Some(target)));
    assert_eq!(visible.issues.len(), 1);
    let issue = &visible.issues[0];
    assert_eq!(&issue.category, category);
    assert!(issue.account.is_empty() && issue.path.is_empty() && issue.upload.is_none());
    assert!(!issue.allocation() && !issue.protection());
    assert!(reopened.retry_allocation(&owners[0], issue).is_err());
    query(Request::Acknowledge(Some(target), &visible.issues));
    let unrelated = query(Request::Resolve(Some(&other.1)));
    assert_eq!(unrelated.issues.len(), 1);
    assert_eq!(unrelated.issues[0].path, "private");
    assert_eq!(query(Request::Inspect).issues.len(), 2);
    assert!(
        check(&reopened, &owners[1], 150)
            .unwrap_err()
            .is_isolation()
    );
}
