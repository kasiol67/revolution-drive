//! Validate the filesystem before creating any directory or opening SQLite.
use super::profile::Result;
use revolution_drive_application::ports::{CopyBalance, CopyCapacity, PortError};
use rusqlite::{Connection, OpenFlags};
use rustix::fs::{Mode, OFlags, mkdirat, openat};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::FileExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path};

pub(crate) const RESERVE: u64 = 2 << 30;

pub(crate) fn capacity(available: u64, pending: u64, additional: u64) -> Result<()> {
    let required = additional.checked_add(RESERVE).ok_or("space.overflow")?;
    if available.saturating_sub(pending) < required {
        return Err("space.reserve".into());
    }
    Ok(())
}

pub(crate) fn reserve(root: &Path, bytes: u64) -> Result<()> {
    capacity(available(root)?, 0, bytes)
}
fn available(root: &Path) -> Result<u64> {
    available_at(root, None)
}
fn available_at(root: &Path, pinned: Option<&File>) -> Result<u64> {
    #[cfg(test)]
    if matches!(
        super::segments::FAULT.get(),
        "quota-active"
            | "quota-resolved"
            | "point-boundary"
            | "schedule-before-intent"
            | "quota-schedule"
            | "quota-selected"
            | "quota-activation"
            | "limited-activation"
            | "falling-activation"
            | "quota-migrate-test"
            | "quota-migrate-live"
            | "falling-migrate-test"
            | "falling-migrate-live"
            | "quota-trial"
            | "quota-replay"
            | "quota-preserve"
            | "quota-journal"
            | "quota-seal"
            | "quota-image"
            | "quota-manifest"
            | "quota-daily"
            | "quota-daily-manifest"
    ) {
        return Ok(6 << 30);
    }
    #[cfg(test)]
    if super::segments::FAULT.get() == "conflict-consumed" {
        return Ok((3 << 30) - (400 << 20));
    }
    #[cfg(test)]
    if super::segments::FAULT.get() == "conflict-volume" {
        return Ok(3 << 30);
    }
    #[cfg(test)]
    if super::segments::FAULT.get() == "waiting-image" {
        return Ok(RESERVE + (512 << 20));
    }
    #[cfg(test)]
    if matches!(
        super::segments::FAULT.get(),
        "falling-step" | "falling-publication" | "falling-journal" | "falling-footer"
    ) {
        return Ok(RESERVE + (36 << 20));
    }
    #[cfg(test)]
    if super::segments::FAULT.get() == "fallen" {
        return Ok(RESERVE + (32 << 20) + (512 << 10));
    }
    #[cfg(test)]
    if super::segments::FAULT.get() == "replay-capacity" {
        return Ok(RESERVE + (36 << 20));
    }
    #[cfg(test)]
    if super::segments::FAULT.get() == "migrate-low" {
        return Ok(RESERVE + (32 << 20) + 4096);
    }
    #[cfg(test)]
    if super::segments::FAULT.get() == "retention-room" {
        return Ok(RESERVE + (1 << 20) + 4096);
    }
    #[cfg(test)]
    if super::segments::FAULT.get() == "small-headroom" {
        return Ok(RESERVE + (512 << 10));
    }
    #[cfg(test)]
    if super::segments::FAULT.get() == "small-recovered" {
        return Ok(3 << 30);
    }
    #[cfg(test)]
    if super::segments::FAULT.get() == "critical-image" {
        return Ok(RESERVE - 1);
    }
    #[cfg(test)]
    if super::segments::FAULT.get() == "image-capacity" {
        return Ok(RESERVE + (1 << 20));
    }
    #[cfg(test)]
    if pinned.is_some() {
        match super::segments::FAULT.get() {
            "separate-critical" => return Ok(RESERVE - 1),
            "separate-half" => return Ok(RESERVE + (512 << 20)),
            "separate-below" => return Ok((3 << 30) - 1),
            "separate-resume" => return Ok(3 << 30),
            "separate-low" => return Ok((5 << 30) - 1),
            "separate-equal" => return Ok(5 << 30),
            "separate-ok" => return Ok((5 << 30) + 1),
            "separate-clear" => return Ok(6 << 30),
            _ => {}
        }
    }
    #[cfg(test)]
    if pinned.is_none() && super::segments::FAULT.get().starts_with("separate-") {
        return Ok(6 << 30);
    }
    let stat = match pinned {
        Some(dir) => rustix::fs::fstatvfs(dir)?,
        None => rustix::fs::statvfs(root)?,
    };
    let free = stat
        .f_bavail
        .checked_mul(stat.f_frsize)
        .ok_or("space.overflow")?;
    Ok(free)
}

#[derive(Serialize, serde::Deserialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Pressure {
    device: u64,
    critical: bool,
    low: bool,
    pending: u64,
    peak: u64,
    #[serde(default)]
    shortfall: u64,
    #[serde(default)]
    waiting: u64,
}
fn assess(free: u64, pending: u64, additional: u64, was_critical: bool) -> (bool, bool) {
    let effective = free.saturating_sub(pending);
    (
        capacity(free, pending, additional).is_err() || was_critical && effective < 3 << 30,
        effective <= 5 << 30,
    )
}

pub(crate) use revolution_drive_application::ports::SpaceDeferred as Deferred;
/// A real allocation error is different from a declined estimate. A
/// failure after opening a destination must keep any maintenance hold.
pub(super) fn allocation_failed(root: &Path, peak: u64) -> Result<()> {
    let path = root.join("space-pressure.json");
    let device = directory(root, false)?.metadata()?.dev();
    let mut record: Pressure = if inspect(&path)? {
        read(&path)?
    } else {
        Pressure {
            device,
            critical: false,
            low: false,
            pending: 0,
            peak: 0,
            shortfall: 0,
            waiting: 0,
        }
    };
    if record.device != device {
        return Err("space.volume".into());
    }
    record.critical = true;
    record.low = true;
    record.peak = record.peak.max(peak);
    json(&path, &record, true)
}

pub(super) fn waiting(root: &Path, error: &(dyn std::error::Error + 'static)) -> Result<bool> {
    Ok(error.is::<Deferred>() && !pressure(root)?.0)
}

#[cfg(test)]
thread_local! {
    static QUOTA_DIRECTORY:std::cell::Cell<Option<(u64,u64)>>=const{std::cell::Cell::new(None)};
}

// An unchanged statvfs counter cannot clear ENOSPC or a project quota.
// Probe the actual peak on the affected directory without a directory
// entry. Never use a sparse truncate or touch an existing user file.
fn probe_allocation(dir: &File, bytes: u64) -> Result<()> {
    #[cfg(test)]
    if let Some(identity) = QUOTA_DIRECTORY.get() {
        let meta = dir.metadata()?;
        if identity == (meta.dev(), meta.ino()) {
            return Err(std::io::Error::from(std::io::ErrorKind::QuotaExceeded).into());
        }
    }
    #[cfg(test)]
    let bytes = match super::segments::FAULT.get() {
        "quota-active" => {
            return Err(std::io::Error::from(std::io::ErrorKind::QuotaExceeded).into());
        }
        "quota-boundary" => {
            assert_eq!(bytes, 3 << 30);
            4096
        }
        _ => bytes,
    };
    let mut file = File::from(openat(
        dir,
        ".",
        OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )?);
    let mut left = bytes.max(4096);
    let kind = rustix::fs::fstatfs(dir)?.f_type as u32;
    if matches!(kind, 0x01021994 | 0xef53 | 0x58465342) {
        rustix::fs::fallocate(&file, rustix::fs::FallocateFlags::empty(), 0, left)?;
        left = left.min(4096);
    }
    let mut buf = vec![0u8; 65536];
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        getrandom::fill(&mut buf[..n]).map_err(|_| "space.probe")?;
        file.write_all(&buf[..n])?;
        left -= n as u64;
    }
    file.sync_all()?;
    Ok(())
}

#[derive(Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CopyFault {
    directory: std::path::PathBuf,
    inode: u64,
    peak: u64,
    quota: bool,
}

pub(crate) fn copy_failed(
    root: &Path,
    target: &Path,
    bytes: u64,
    cause: std::io::ErrorKind,
) -> Result<()> {
    let parent = target.parent().ok_or("space.destination")?;
    let volume = Volume::acquire_at(root, &ledger_directory(root)?, false, Some(parent))?;
    let peak = bytes.checked_add(1 << 20).ok_or("space.overflow")?;
    volume.record_failure(parent, peak, cause)
}

impl Volume {
    // Capture publication already holds the device lock. Never reacquire
    // it on error or release it before the failed directory is durable.
    pub(crate) fn allocate_at<T>(
        &mut self,
        parent: &Path,
        peak: u64,
        write: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        use std::io::ErrorKind;
        let result = write(self);
        if let Err(e) = &result {
            let cause = if let Some(io) = e.downcast_ref::<std::io::Error>() {
                io.kind()
            } else if let Some(errno) = e.downcast_ref::<rustix::io::Errno>() {
                std::io::Error::from(*errno).kind()
            } else if e
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code)
                == Some(rusqlite::ErrorCode::DiskFull)
            {
                ErrorKind::StorageFull
            } else {
                return result;
            };
            if matches!(cause, ErrorKind::StorageFull | ErrorKind::QuotaExceeded) {
                self.record_failure(parent, peak, cause)?;
            }
        }
        result
    }
    // Account for an unsuccessful mkdir in the directory that would
    // have received the new entry, even part way down an incident path.
    pub(crate) fn incident_directory(&mut self, dir: &Path, peak: u64) -> Result<File> {
        let mut current = self.root.clone();
        let mut opened = None;
        for part in dir.strip_prefix(&self.root)?.components() {
            let Component::Normal(name) = part else {
                return Err("space.destination".into());
            };
            let child = current.join(name);
            opened = Some(self.allocate_at(&current, peak, |_| directory(&child, true))?);
            current = child;
        }
        opened.ok_or_else(|| "space.destination".into())
    }
    fn record_failure(&self, parent: &Path, peak: u64, cause: std::io::ErrorKind) -> Result<()> {
        let dir = walk(parent, false)?.metadata()?;
        if dir.dev() != self.device {
            return Err("space.volume".into());
        }
        let path = self.ledger.with_extension("failure");
        let mut faults: Vec<CopyFault> = if inspect(&path)? {
            read(&path)?
        } else {
            vec![]
        };
        let quota = cause == std::io::ErrorKind::QuotaExceeded;
        if let Some(record) = faults.iter_mut().find(|f| f.inode == dir.ino()) {
            record.peak = record.peak.max(peak);
            record.quota |= quota;
        } else {
            faults.push(CopyFault {
                directory: parent.to_owned(),
                inode: dir.ino(),
                peak,
                quota,
            });
        }
        json(&path, &faults, true)?;
        if !self.foreign {
            // The device record retains the full failed peak and directory.
            allocation_failed(&self.root, 0)?;
        } else {
            // A real quota error can occur even with ample free bytes.
            self.destination_pressure(None)?;
        }
        Ok(())
    }
}

fn account(root: &Path, free: u64, pending: u64, additional: u64) -> Result<()> {
    let path = root.join("space-pressure.json");
    let device = directory(root, false)?.metadata()?.dev();
    let prior: Option<Pressure> = if inspect(&path)? {
        Some(read(&path)?)
    } else {
        None
    };
    if prior.as_ref().is_some_and(|p| p.device != device) {
        return Err("space.volume".into());
    }
    let effective = free.saturating_sub(pending);
    let held = prior.as_ref().filter(|p| p.critical);
    let failed_peak = held.map_or(0, |p| p.peak);
    let critical = effective < RESERVE
        || held.is_some()
            && (effective < 3 << 30
                || capacity(free, pending, failed_peak).is_err()
                || failed_peak > 0
                    && probe_allocation(&directory(root, false)?, failed_peak).is_err());
    let (denied, low) = assess(free, pending, additional, held.is_some());
    let requested = prior.as_ref().map_or(0, |p| p.waiting).max(additional);
    let shortfall = requested
        .checked_add(RESERVE)
        .ok_or("space.overflow")?
        .saturating_sub(effective);
    let current = Pressure {
        device,
        critical,
        low,
        pending: if critical || shortfall > 0 {
            pending
        } else {
            0
        },
        peak: if critical { failed_peak } else { 0 },
        waiting: if shortfall > 0 { requested } else { 0 },
        shortfall,
    };
    if (low || critical || shortfall > 0 || prior.is_some()) && prior.as_ref() != Some(&current) {
        json(&path, &current, true)?;
    }
    if critical || denied {
        return Err(Deferred.into());
    }
    Ok(())
}
// A synchronization destination may have a different device from
// the private profile. Keep one independent observation per device.
// No destination path or device number is exported to the interface.
#[derive(Serialize, serde::Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct DestinationPressure {
    low: bool,
    waiting: u64,
    shortfall: u64,
}
impl Volume {
    fn destination_pressure(&self, sample: Option<(u64, u64, bool)>) -> Result<()> {
        let base = self.root.join("destination-space");
        let path = base.join(format!("{}.json", self.device));
        let prior: DestinationPressure = if base.try_exists()? && inspect(&path)? {
            read(&path)?
        } else {
            DestinationPressure::default()
        };
        let next = if let Some((effective, additional, held)) = sample {
            let peak = prior.waiting.max(additional);
            let shortfall = peak
                .checked_add(RESERVE)
                .ok_or("space.overflow")?
                .saturating_sub(effective);
            DestinationPressure {
                low: held || effective <= 5 << 30,
                waiting: if shortfall > 0 { peak } else { 0 },
                shortfall,
            }
        } else {
            DestinationPressure { low: true, ..prior }
        };
        if next != prior {
            directory(&base, true)?;
            json(&path, &next, true)?;
        }
        Ok(())
    }
}
pub(super) fn destination_warning(root: &Path) -> Result<(bool, u64)> {
    let base = root.join("destination-space");
    if !base.try_exists()? {
        return Ok((false, 0));
    }
    directory(&base, false)?;
    let mut low = false;
    let mut largest = 0;
    for entry in fs::read_dir(&base)? {
        let path = entry?.path();
        // Atomic publication can leave temporary names during a sample.
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        path.file_stem()
            .and_then(|n| n.to_str())
            .ok_or("space.volume")?
            .parse::<u64>()?;
        let notice: DestinationPressure = read(&path)?;
        low |= notice.low || notice.shortfall > 0;
        largest = largest.max(notice.shortfall);
    }
    Ok((low, largest))
}
pub(super) fn shortfall(root: &Path) -> Result<u64> {
    let (_, other) = destination_warning(root)?;
    let path = root.join("space-pressure.json");
    if !inspect(&path)? {
        return Ok(other);
    }
    let record: Pressure = read(&path)?;
    if record.device != directory(root, false)?.metadata()?.dev() {
        return Err("space.volume".into());
    }
    Ok(record.shortfall.max(other))
}
fn ledger_directory(_root: &Path) -> Result<std::path::PathBuf> {
    // Parallel test profiles must not spend any of the fixture's simulated
    // free space. Both participants still use the same real lock and ledger.
    #[cfg(test)]
    match super::segments::FAULT.get() {
        "migrate-low"
        | "retention-room"
        | "small-headroom"
        | "small-recovered"
        | "separate-critical"
        | "separate-half"
        | "separate-below"
        | "separate-resume"
        | "separate-low"
        | "separate-equal"
        | "separate-ok"
        | "separate-clear"
        | "sample-volume"
        | "conflict-volume"
        | "copy-metadata-full"
        | "copy-directory-full"
        | "conflict-consumed"
        | "quota-active"
        | "quota-resolved"
        | "point-boundary"
        | "schedule-before-intent"
        | "quota-schedule"
        | "quota-selected"
        | "quota-activation"
        | "limited-activation"
        | "falling-activation"
        | "quota-migrate-test"
        | "quota-migrate-live"
        | "falling-migrate-test"
        | "falling-migrate-live"
        | "quota-trial"
        | "quota-replay"
        | "quota-preserve"
        | "quota-journal"
        | "quota-seal"
        | "quota-image"
        | "quota-manifest"
        | "quota-daily"
        | "quota-daily-manifest"
        | "replay-capacity"
        | "falling-step"
        | "falling-publication"
        | "falling-journal"
        | "falling-footer"
        | "fallen" => {
            return Ok(_root.parent().ok_or("space.home")?.join("test-volume"));
        }
        "flush" | "image-copy" | "image-close" | "image-digest" | "image-manifest"
        | "image-verify" | "waiting-image" | "waiting-room" | "image-capacity"
        | "critical-image" => {
            return Ok(_root.join("test-volume"));
        }
        _ => {}
    }
    revolution_drive_application::ports::capacity_directory().ok_or_else(|| "space.home".into())
}
// The volume ledger lock is always acquired last. Hold it through physical
// publication, so competing writers see the actual reduced free count.
// Only future, unwritten outcomes survive the lock and process lifetime.
type Claims = std::collections::BTreeMap<u64, u64>;
// Keep at most one ongoing non-preallocated transfer per profile and
// device. The device lease serializes registration and accounting, not
// network I/O. Slots are reused, never removed. Only locked counters
// can be live, so process exit and cancellation release capacity.
struct Copies {
    total: u64,
    own: Option<(u64, u64)>,
    slot: std::path::PathBuf,
}
fn current_copies(ledger: &Path, profile: (u64, u64)) -> Result<Copies> {
    let mut total = 0u64;
    let mut own = None;
    let mut free = None;
    let mut index = 0u64;
    loop {
        let path = if index == 0 {
            ledger.with_extension("copy")
        } else {
            ledger.with_extension(format!("copy-{index}"))
        };
        if !inspect(&path)? {
            return Ok(Copies {
                total,
                own,
                slot: free.unwrap_or(path),
            });
        }
        let slot = Guard(
            OpenOptions::new()
                .read(true)
                .custom_flags(OFlags::NOFOLLOW.bits() as i32)
                .open(&path)?,
        );
        let status = slot.try_lock_shared();
        let ino = slot.metadata()?.ino();
        if ino != path.symlink_metadata()?.ino() {
            return Err("space.slot".into());
        }
        match status {
            Ok(()) => {
                free.get_or_insert(path);
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                let mut data = [0; 24];
                slot.read_exact_at(&mut data, 0)?;
                let owner = (
                    u64::from_le_bytes(data[16..].try_into()?),
                    u64::from_le_bytes(data[..8].try_into()?),
                );
                let left = u64::from_le_bytes(data[8..16].try_into()?);
                total = total.checked_add(left).ok_or("space.overflow")?;
                if owner == profile && own.replace((ino, left)).is_some() {
                    return Err("space.slot".into());
                }
            }
            Err(e) => return Err(e.into()),
        }
        index = index.checked_add(1).ok_or("space.overflow")?;
    }
}
struct Transfer {
    destination: Option<std::path::PathBuf>,
    device: u64,
    root: std::path::PathBuf,
    slot: Guard,
    owner: (u64, u64),
    left: u64,
}
impl Transfer {
    fn record(&self) -> Result<()> {
        let mut data = [0; 24];
        data[..8].copy_from_slice(&self.owner.1.to_le_bytes());
        data[8..16].copy_from_slice(&self.left.to_le_bytes());
        data[16..].copy_from_slice(&self.owner.0.to_le_bytes());
        self.slot.write_all_at(&data, 0)?;
        Ok(())
    }
    fn advance(&mut self, left: u64) -> Result<()> {
        let root = &self.root;
        let mut v = Volume::acquire_at(
            root,
            &ledger_directory(root)?,
            false,
            self.destination.as_deref(),
        )?;
        if v.device != self.device
            || v.profile != self.owner
            || left > self.left
            || v.copies.own != Some((self.slot.metadata()?.ino(), self.left))
        {
            return Err("space.slot".into());
        }
        if left != self.left {
            v.copies.total -= self.left - left;
            self.left = left;
            self.record()?;
        }
        v.remaining(root, 1 << 20)?;
        Ok(())
    }
}
impl CopyBalance for Transfer {
    fn recheck(&mut self, unwritten: u64) -> std::result::Result<(), PortError> {
        self.advance(unwritten).map_err(PortError::new)
    }
}
/// A diagnostic sample never creates the ledger, waits behind a writer
/// or treats unreadable coordination data as zero.
pub(crate) fn reservations(root: &Path) -> Result<(u64, u64)> {
    let meta = directory(root, false)?.metadata()?;
    let device = meta.dev();
    let base = ledger_directory(root)?;
    let path = base.join(format!("{device}.lock"));
    if !inspect(&path)? {
        return Err("space.lock".into());
    }
    let guard = Guard(
        OpenOptions::new()
            .read(true)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(&path)?,
    );
    guard.try_lock_shared()?;
    if !inspect(&path)? || guard.metadata()?.ino() != path.symlink_metadata()?.ino() {
        return Err("space.lock".into());
    }
    let ledger = base.join(format!("{device}.json"));
    let claims: Claims = if inspect(&ledger)? {
        read(&ledger)?
    } else {
        Claims::new()
    };
    let copies = current_copies(&ledger, (meta.dev(), meta.ino()))?;
    let total = claims
        .values()
        .try_fold(copies.total, |sum, &v| sum.checked_add(v))
        .ok_or("space.overflow")?;
    let own = claims.get(&meta.ino()).copied().unwrap_or(0);
    Ok((
        own.checked_add(copies.own.map_or(0, |(_, n)| n))
            .ok_or("space.overflow")?,
        total,
    ))
}
pub(crate) struct Volume {
    _guard: Guard,
    replay: Option<Guard>,
    claims: Claims,
    ledger: std::path::PathBuf,
    inode: u64,
    device: u64,
    root: std::path::PathBuf,
    profile: (u64, u64),
    copies: Copies,
    destination: Option<std::path::PathBuf>,
    foreign: bool,
}
impl CopyCapacity for Volume {
    fn device(&self) -> u64 {
        self.device
    }
    fn track(
        mut self: Box<Self>,
        bytes: u64,
    ) -> std::result::Result<Box<dyn CopyBalance>, PortError> {
        if self.copies.own.is_some() {
            return Err(PortError::new(std::fs::TryLockError::WouldBlock));
        }
        let slot = lock(&self.copies.slot).map_err(PortError::new)?;
        slot.try_lock().map_err(PortError::new)?;
        let transfer = Transfer {
            destination: self.destination.clone(),
            device: self.device,
            root: self.root.clone(),
            slot,
            owner: self.profile,
            left: bytes,
        };
        self.copies.total = self
            .copies
            .total
            .checked_add(bytes)
            .ok_or_else(PortError::isolation)?;
        self.remaining(&transfer.root, 1 << 20)
            .map_err(PortError::new)?;
        transfer.record().map_err(PortError::new)?;
        Ok(Box::new(transfer))
    }
}
impl Volume {
    #[cfg(test)]
    pub(crate) fn pending_for_test(&self, other: &Path) -> Option<u64> {
        self.claims.get(&other.metadata().unwrap().ino()).copied()
    }
    fn open(root: &Path, base: &Path) -> Result<Self> {
        Self::acquire(root, base, false)
    }
    fn acquire(root: &Path, base: &Path, replaying: bool) -> Result<Self> {
        Self::acquire_at(root, base, replaying, None)
    }
    fn acquire_at(
        root: &Path,
        base: &Path,
        replaying: bool,
        destination: Option<&Path>,
    ) -> Result<Self> {
        Self::acquire_checked(root, base, replaying, destination, None)
    }
    fn acquire_checked(
        root: &Path,
        base: &Path,
        replaying: bool,
        destination: Option<&Path>,
        expected: Option<u64>,
    ) -> Result<Self> {
        let meta = directory(root, false)?.metadata()?;
        let device = match destination {
            Some(dir) => walk(dir, false)?.metadata()?.dev(),
            None => meta.dev(),
        };
        if expected.is_some_and(|id| id != device) {
            return Err("space.volume".into());
        }
        let foreign = device != meta.dev();
        directory(base, true)?;
        // Long replays never modify the ledger. Serialize them with each
        // other first, then exclude all allocating writers with a shared
        // ledger lease. Read-only diagnostics can still sample reservations.
        let replay = if replaying {
            let slot = lock(&base.join(format!("{device}.replay")))?;
            slot.lock()?;
            Some(slot)
        } else {
            None
        };
        let guard = lock(&base.join(format!("{device}.lock")))?;
        if replaying {
            guard.lock_shared()?;
        } else {
            guard.lock()?;
        }
        let ledger = base.join(format!("{device}.json"));
        let claims = if inspect(&ledger)? {
            read(&ledger)?
        } else {
            Claims::new()
        };
        Ok(Self {
            _guard: guard,
            root: root.to_owned(),
            profile: (meta.dev(), meta.ino()),
            copies: current_copies(&ledger, (meta.dev(), meta.ino()))?,
            replay,
            claims,
            ledger,
            // An inode from a different mount cannot identify a claim
            // on this device. Charge all its profiles as other owners.
            inode: if foreign { 0 } else { meta.ino() },
            destination: destination.map(Path::to_owned),
            foreign,
            device,
        })
    }
    // Every profile and destination on this volume shares one pause.
    // Count only existing claims. A proposed job cannot latch pressure.
    // The device lock excludes all other writers. The exclusive replay
    // slot serializes the only clients with a shared device lock that
    // can report pressure. They never alter the claims ledger.
    fn check_device_pause(&self, free: u64, pending: u64) -> Result<()> {
        let path = self.ledger.with_extension("critical");
        let effective = free.saturating_sub(pending);
        if inspect(&path)? {
            let held: u64 = read(&path)?;
            if held != self.device {
                return Err("space.volume".into());
            }
            if effective < 3 << 30 {
                return Err(Deferred.into());
            }
            fs::remove_file(&path)?;
            directory(path.parent().ok_or("space.home")?, false)?.sync_all()?;
        } else if effective < RESERVE {
            json(&path, &self.device, false)?;
            return Err(Deferred.into());
        }
        Ok(())
    }
    fn check_copy_faults(&self, free: u64, pending: u64) -> Result<()> {
        let path = self.ledger.with_extension("failure");
        if !inspect(&path)? {
            return Ok(());
        }
        if self.replay.is_some() || free.saturating_sub(pending) < 3 << 30 {
            return Err(Deferred.into());
        }
        let faults: Vec<CopyFault> = read(&path)?;
        if faults.is_empty() {
            return Err("space.fault".into());
        }
        for fault in faults {
            let dir = walk(&fault.directory, false)?;
            let info = dir.metadata()?;
            if self.device != info.dev() || fault.inode != info.ino() || fault.peak == 0 {
                return Err("space.volume".into());
            }
            let current = available_at(&fault.directory, Some(&dir))?;
            if current.saturating_sub(pending) < 3 << 30
                || capacity(current, pending, fault.peak).is_err()
                || probe_allocation(&dir, fault.peak).is_err()
            {
                return Err(Deferred.into());
            }
        }
        fs::remove_file(&path)?;
        directory(path.parent().ok_or("space.home")?, false)?.sync_all()?;
        Ok(())
    }
    fn claim(&mut self, root: &Path, free: u64, pending: u64, additional: u64) -> Result<()> {
        let mut total = pending
            .checked_add(self.copies.total)
            .ok_or("space.overflow")?;
        for (&inode, &bytes) in &self.claims {
            if inode != self.inode {
                total = total.checked_add(bytes).ok_or("space.overflow")?
            }
        }
        // Only outstanding claims reduce effective free space. A proposed
        // increase belongs to this request until admission succeeds.
        let increase =
            pending.saturating_sub(self.claims.get(&self.inode).copied().unwrap_or_default());
        let existing = total - increase;
        let pause = self.check_device_pause(free, existing);
        if self.foreign {
            if increase != 0 {
                return Err("space.owner".into());
            }
            let ready = pause.and_then(|_| self.check_copy_faults(free, existing));
            self.destination_pressure(Some((
                free.saturating_sub(existing),
                additional,
                ready.is_err(),
            )))?;
            ready?;
            return capacity(free, total, additional);
        }
        if let Err(error) = pause {
            // Preserve the local diagnostics of the profile observing
            // the shortage, independently of other profiles' holds.
            if free.saturating_sub(existing) < RESERVE && error.is::<Deferred>() {
                account(
                    root,
                    free,
                    existing,
                    additional.checked_add(increase).ok_or("space.overflow")?,
                )?;
            }
            return Err(error);
        }
        self.check_copy_faults(free, total - increase)?;
        account(
            root,
            free,
            total - increase,
            additional.checked_add(increase).ok_or("space.overflow")?,
        )?;
        if self.claims.get(&self.inode).copied().unwrap_or(0) < pending {
            self.update(pending)?
        }
        Ok(())
    }
    // Activation is private until later installation. Its journal
    // must not spend any of the current installation's reservations.
    pub(crate) fn held(&self) -> u64 {
        self.claims.get(&self.inode).copied().unwrap_or_default()
    }
    // A closing transition may release part of this profile's old
    // estimate. Keep that claim durable until publication, but charge
    // the proposed remainder exactly once along with all other profiles.
    pub(crate) fn recheck(&mut self, root: &Path, pending: u64, additional: u64) -> Result<()> {
        self.claim(root, available(root)?, pending, additional)
    }
    // Called with the device locked. The anonymous ordering file and
    // other completed writes are already reflected in the new free count.
    pub(crate) fn remaining(&mut self, root: &Path, additional: u64) -> Result<u64> {
        let free = match &self.destination {
            Some(parent) => {
                let dir = walk(parent, false)?;
                if dir.metadata()?.dev() != self.device {
                    return Err("space.volume".into());
                }
                available_at(parent, Some(&dir))?
            }
            None => available(root)?,
        };
        self.claim(root, free, self.held(), additional)?;
        self.claims.values().try_fold(
            free - RESERVE - additional - self.copies.total,
            |left, n| left.checked_sub(*n).ok_or_else(|| "space.overflow".into()),
        )
    }
    fn update(&mut self, pending: u64) -> Result<()> {
        if self.replay.is_some() {
            return Err("space.ledger".into());
        }
        if self.claims.get(&self.inode).copied().unwrap_or(0) == pending {
            return Ok(());
        }
        if pending == 0 {
            self.claims.remove(&self.inode);
        } else {
            self.claims.insert(self.inode, pending);
        }
        json(&self.ledger, &self.claims, true)
    }
    pub(crate) fn published(mut self, pending: u64) {
        // Failure to release can only leave an over-reservation. Never
        // report a committed operation as failed or retry its effect.
        let _ = self.update(pending);
    }
}
pub(crate) fn admit(root: &Path, pending: u64, additional: u64) -> Result<Volume> {
    let base = ledger_directory(root)?;
    let mut lease = Volume::open(root, &base)?;
    lease.claim(root, available(root)?, pending, additional)?;
    Ok(lease)
}
// Copies and evidence preservation cannot borrow an outstanding
// operation's headroom, including the same installation's claims.
pub(crate) fn replay(root: &Path) -> Result<Volume> {
    Volume::acquire(root, &ledger_directory(root)?, true)
}
// Verify the complete peak before publishing any part of a decision.
// Keep both leases until the binding is durable. Subsequent allocations
// recheck their own device against the now physically consumed space.
pub(crate) fn review_peak(
    root: &Path,
    private: u64,
    follow: Option<(&Path, u64)>,
) -> Result<Vec<Volume>> {
    let base = ledger_directory(root)?;
    let own = directory(root, false)?.metadata()?.dev();
    let mut peaks = vec![(
        own,
        None,
        private.checked_add(1 << 20).ok_or("space.overflow")?,
    )];
    if let Some((path, bytes)) = follow {
        let parent = path.parent().ok_or("space.destination")?;
        let dev = walk(parent, false)?.metadata()?.dev();
        let wanted = bytes.checked_add(1 << 20).ok_or("space.overflow")?;
        if dev == own {
            peaks[0].2 = peaks[0].2.checked_add(wanted).ok_or("space.overflow")?;
        } else {
            peaks.push((dev, Some(parent), wanted));
        }
    }
    peaks.sort_by_key(|(dev, _, _)| *dev);
    let mut held = Vec::new();
    for (dev, dir, required) in peaks {
        let mut lease = Volume::acquire_checked(root, &base, false, dir, Some(dev))?;
        lease.remaining(root, required)?;
        held.push(lease);
    }
    Ok(held)
}
pub(crate) fn destination(root: &Path, path: &Path, additional: u64) -> Result<Volume> {
    let parent = path.parent().ok_or("space.destination")?;
    let mut volume = Volume::acquire_at(root, &ledger_directory(root)?, false, Some(parent))?;
    volume.remaining(root, additional)?;
    Ok(volume)
}
pub(crate) fn protect(root: &Path, additional: u64) -> Result<Volume> {
    let base = ledger_directory(root)?;
    let mut volume = Volume::open(root, &base)?;
    let own = volume
        .claims
        .get(&volume.inode)
        .copied()
        .unwrap_or_default();
    volume.claim(root, available(root)?, own, additional)?;
    Ok(volume)
}
pub(crate) fn recheck(root: &Path, pending: u64) -> Result<()> {
    admit(root, pending, 1 << 20).map(drop)
}

/// Compare independent initialization with two copies of a closed test image.
/// The image is never a runtime profile and never leaves this disposable case.
#[cfg(test)]
fn compare_fixture() {
    use crate::schema::{self, Kind};
    use crate::test_volume::{home, measured};
    use rusqlite::Connection;
    use std::{fs, time::Instant};
    let root = home();
    let file = |name: &str| root.path().join(name);
    let owner = "0123456789abcdef0123456789abcdef";
    let started = Instant::now();
    let mut db = Connection::open(file("template")).unwrap();
    schema::initialize(&mut db, Kind::State, owner).unwrap();
    drop(db);
    measured("sqlite_init", started.elapsed());
    let original = fs::read(file("template")).unwrap();
    let started = Instant::now();
    for name in ["one", "two"] {
        fs::copy(file("template"), file(name)).unwrap();
        let db = Connection::open(file(name)).unwrap();
        schema::validate(&db, Kind::State, owner).unwrap();
    }
    measured("sqlite_copy_pair", started.elapsed());
    let mut one = Connection::open(file("one")).unwrap();
    one.execute_batch(
        "CREATE TABLE fixture_writes(v INTEGER); INSERT INTO fixture_writes VALUES(1)",
    )
    .unwrap();
    {
        let pending = one.transaction().unwrap();
        pending
            .execute("INSERT INTO fixture_writes VALUES(2)", [])
            .unwrap();
    }
    drop(one);
    let reopened = Connection::open(file("one")).unwrap();
    let count: i64 = reopened
        .query_row("SELECT count(*) FROM fixture_writes", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);
    let two = Connection::open(file("two")).unwrap();
    schema::validate(&two, Kind::State, owner).unwrap();
    assert_eq!(fs::read(file("two")).unwrap(), original);
    assert_eq!(fs::read(file("template")).unwrap(), original);
    let started = Instant::now();
    for name in ["fresh-a", "fresh-b"] {
        let mut db = Connection::open(file(name)).unwrap();
        schema::initialize(&mut db, Kind::State, owner).unwrap();
    }
    measured("sqlite_fresh_pair", started.elapsed());
}

#[test]
fn rp05_disposable_cases_isolate_claims_and_keep_shared_volume_holds() {
    use crate::test_volume::{GROUP, home, run};
    let Some(group) = std::env::var_os(GROUP) else {
        compare_fixture();
        let shared = home();
        let other = home();
        // A synthetic root that skips profile initialization must already
        // be private. A read-only check must never repair a public directory.
        let empty = crate::test_volume::private_dir_in(shared.path());
        let mode = || empty.path().metadata().unwrap().mode() & 0o777;
        assert_eq!(mode(), 0o700);
        directory(empty.path(), false).unwrap();
        fs::set_permissions(empty.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            directory(empty.path(), false).unwrap_err().to_string(),
            "storage.private"
        );
        assert_eq!(mode(), 0o755);

        for (dir, step) in [
            (&shared, "reserve"),
            (&shared, "reopen"),
            (&other, "independent"),
            (&shared, "recheck"),
        ] {
            std::fs::write(dir.path().join("step"), step).unwrap();
            run(dir.path());
        }
        return;
    };
    assert_eq!(std::env::var_os("XDG_DATA_HOME").as_ref(), Some(&group));
    let group = Path::new(&group);
    let step = std::fs::read_to_string(group.join("step")).unwrap();
    let a = group.join("profile-a");
    let b = group.join("profile-b");
    let free = RESERVE + 100;
    let open = |p: &Path| Volume::open(p, &ledger_directory(p).unwrap()).unwrap();
    match step.as_str() {
        "reserve" => {
            directory(&a, true).unwrap();
            open(&a).claim(&a, free, 60, 40).unwrap();
        }
        "reopen" | "recheck" => {
            let alias = a.join(".");
            let mut same = open(&alias);
            assert_eq!(same.pending_for_test(&a), Some(60));
            if step == "reopen" {
                same.claim(&alias, free, 60, 40).unwrap();
            }
            drop(same);
            directory(&b, true).unwrap();
            let mut second = open(&b);
            assert_eq!(second.pending_for_test(&a), Some(60));
            assert!(second.claim(&b, free, 40, 1).is_err());
        }
        "independent" => {
            directory(&b, true).unwrap();
            let mut fresh = open(&b);
            assert!(fresh.claims.is_empty());
            fresh.claim(&b, free, 40, 1).unwrap();
        }
        _ => panic!("unknown capacity scenario"),
    }
}

#[test]
fn rp05_volume_lock_serializes_profiles_and_counts_each_future_claim_once() {
    private_volume!();
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    let base = tmp.path().join("coordination");
    directory(&a, true).unwrap();
    directory(&b, true).unwrap();
    let mut one = Volume::open(&a, &base).unwrap();
    let free = RESERVE + 100;
    one.claim(&a, free, 60, 40).unwrap();
    let lock_path = one.ledger.with_extension("lock");
    std::thread::scope(|s| {
        s.spawn(|| {
            assert!(matches!(
                lock(&lock_path).unwrap().try_lock(),
                Err(std::fs::TryLockError::WouldBlock)
            ))
        })
        .join()
        .unwrap();
    });
    drop(one);
    let mut same = Volume::open(&a.join("."), &base).unwrap();
    same.claim(&a, free, 60, 40).unwrap();
    drop(same);
    let mut two = Volume::open(&b, &base).unwrap();
    assert!(two.claim(&b, free, 40, 1).is_err());
    // Re-evaluate the independent pause above the resume threshold.
    two.claim(&b, 4 << 30, 40, 0).unwrap();
    two.claim(&b, free, 40, 0).unwrap();
    two.published(0);
    Volume::open(&a, &base).unwrap().published(0);
    let mut empty = Volume::open(&b, &base).unwrap();
    empty.claim(&b, free, 0, 100).unwrap();
    empty.claim(&b, 5 << 30, 1 << 30, 0).unwrap();
    drop(empty);
    let mut other = Volume::open(&a, &base).unwrap();
    assert!(other.claim(&a, (3 << 30) - 1, 0, 1).is_err());
    drop(other);
    Volume::open(&b, &base).unwrap().published(0);
    let mut first = Volume::open(&a, &base).unwrap();
    first.claim(&a, 3 << 30, 0, 1).unwrap();
    assert_eq!(pressure(&a).unwrap(), (false, true));
}
pub(crate) fn pressure(root: &Path) -> Result<(bool, bool)> {
    let path = root.join("space-pressure.json");
    if !inspect(&path)? {
        return Ok((false, false));
    }
    let p: Pressure = read(&path)?;
    if directory(root, false)?.metadata()?.dev() != p.device {
        return Err("space.volume".into());
    }
    Ok((p.critical, p.low || p.shortfall > 0))
}

#[test]
fn rp05_copy_failures_hold_the_device_until_a_real_write_succeeds() {
    private_volume!();
    use crate::segments::FAULT;
    use revolution_drive_application::ports::Journal;
    use std::io::ErrorKind;
    let base = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir_in(base.path()).unwrap();
    let root = tmp.path();
    let other = tempfile::tempdir_in(base.path()).unwrap();
    let sync = tempfile::tempdir_in(base.path()).unwrap();
    let target = sync.path().join("replacement");
    let state = crate::Profile::initialize(root).unwrap().0;
    let second = crate::Profile::open(root).unwrap().0;
    let prior = FAULT.replace("quota-active");
    for kind in [ErrorKind::StorageFull, ErrorKind::QuotaExceeded] {
        let error = state.copy_error(&target, 32768, PortError::new(std::io::Error::from(kind)));
        assert_eq!(error.allocation_error(), Some(kind));
        assert!(pressure(root).unwrap().0);
        let path = ledger_directory(root)
            .unwrap()
            .join(format!("{}.failure", root.metadata().unwrap().dev()));
        let records: Vec<CopyFault> = read(&path).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].quota, kind == ErrorKind::QuotaExceeded);
        assert!(second.check_dispatch().is_err());
        assert!(protect(other.path(), 1).is_err());
        assert!(path.exists());
        FAULT.set("quota-resolved");
        second.check_dispatch().unwrap();
        assert!(!path.exists());
        assert!(!pressure(root).unwrap().0);
        assert_eq!(fs::read_dir(sync.path()).unwrap().count(), 0);
        FAULT.set("quota-active");
    }
    FAULT.set(prior);
}

#[test]
fn rp05_displaced_binding_retries_in_the_failed_directory_even_when_the_root_is_writable() {
    private_volume!();
    use crate::segments::FAULT;
    use revolution_drive_application::ports::{Journal, Reviewed};
    use revolution_drive_domain::{AccountId, DriveItemId};
    let base = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir_in(base.path()).unwrap();
    let root = tmp.path();
    let state = crate::Profile::initialize(root).unwrap().0;
    let row = Reviewed {
        id: DriveItemId::new("one"),
        path: "local".into(),
        effect: "drive".into(),
        evidence: "review".into(),
    };
    let recovery = root.join("recovery");
    directory(&recovery, true).unwrap();
    let old = FAULT.replace("copy-directory-full");
    for (fault, parent) in [
        ("copy-directory-full", recovery.clone()),
        ("copy-metadata-full", recovery.join("displaced-metadata")),
    ] {
        FAULT.set(fault);
        let refused = state
            .displaced(&AccountId::new("one"), &row, 4, "digest")
            .unwrap_err();
        assert!(refused.allocation_error().is_some());
        let meta = parent.metadata().unwrap();
        QUOTA_DIRECTORY.set(Some((meta.dev(), meta.ino())));
        FAULT.set("quota-resolved");
        probe_allocation(&directory(root, false).unwrap(), 4096).unwrap();
        assert!(state.check_dispatch().is_err(), "{fault}");
        assert!(state.critical_space());
        let path = ledger_directory(root)
            .unwrap()
            .join(format!("{}.failure", meta.dev()));
        let records: Vec<CopyFault> = read(&path).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].directory, parent);
        assert_eq!(records[0].inode, meta.ino());
        QUOTA_DIRECTORY.set(None);
        state.check_dispatch().unwrap();
        assert!(!state.critical_space());
        assert!(!path.exists());
    }
    FAULT.set(old);
}

#[cfg(test)]
pub(crate) fn check_quota_hold(root: &Path, peer: &Path, child: &Path, peak: u64) {
    let meta = child.metadata().unwrap();
    QUOTA_DIRECTORY.set(Some((meta.dev(), meta.ino())));
    probe_allocation(&directory(root, false).unwrap(), peak).unwrap();
    for dir in [peer, root] {
        assert!(admit(dir, 0, 1).is_err());
        assert!(replay(dir).unwrap().remaining(dir, 1).is_err());
        assert!(protect(dir, 1).is_err());
    }
    assert!(pressure(root).unwrap().0);
    let path = ledger_directory(root)
        .unwrap()
        .join(format!("{}.failure", meta.dev()));
    let records: Vec<CopyFault> = read(&path).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].directory, child);
    assert_eq!(records[0].inode, meta.ino());
    assert_eq!(records[0].peak, peak);
    assert!(records[0].quota);
    QUOTA_DIRECTORY.set(None);
    drop(admit(peer, 0, 1).unwrap());
    assert!(!path.exists());
    replay(root).unwrap().remaining(root, 1).unwrap();
    assert!(!pressure(root).unwrap().0);
}

#[test]
fn rp05_concurrent_transfers_share_capacity_across_profiles_without_exchanging_owners() {
    private_volume!();
    use crate::segments::FAULT;
    let base = tempfile::tempdir().unwrap();
    let first = crate::test_volume::private_dir_in(base.path());
    let second = crate::test_volume::private_dir_in(base.path());
    let a = first.path();
    let b = second.path();
    let old = FAULT.replace("conflict-volume");
    let start = |dir: &Path, len: u64| Box::new(protect(dir, len).unwrap()).track(len);
    let mut one = start(a, 300 << 20).unwrap();
    let mut two = start(b, 400 << 20).unwrap();
    assert_eq!(reservations(a).unwrap(), (300 << 20, 700 << 20));
    assert_eq!(reservations(b).unwrap(), (400 << 20, 700 << 20));
    assert!(start(a, 1).is_err());
    assert!(protect(b, 325 << 20).is_err());
    one.recheck(100 << 20).unwrap();
    assert_eq!(reservations(b).unwrap(), (400 << 20, 500 << 20));
    drop(one);
    let mut three = start(a, 500 << 20).unwrap();
    two.recheck(200 << 20).unwrap();
    assert_eq!(reservations(a).unwrap(), (500 << 20, 700 << 20));
    assert_eq!(reservations(b).unwrap(), (200 << 20, 700 << 20));
    drop(two);
    assert_eq!(reservations(b).unwrap(), (0, 500 << 20));
    three.recheck(0).unwrap();
    assert_eq!(reservations(a).unwrap(), (0, 0));
    drop(three);
    FAULT.set(old);
}

#[test]
fn rp05_group_allocation_errors_hold_the_exact_journal_directory_across_profiles() {
    private_volume!();
    use crate::{AccountId, Profile, SyncStateStore, segments::FAULT};
    for fault in ["quota-journal", "quota-seal"] {
        let volume = tempfile::tempdir().unwrap();
        let own = tempfile::tempdir_in(volume.path()).unwrap();
        let peer = tempfile::tempdir_in(volume.path()).unwrap();
        let root = own.path();
        let owner = AccountId::new("one");
        let s = Profile::initialize(root).unwrap().0;
        let other = Profile::initialize(peer.path()).unwrap().0;
        let prior = FAULT.replace(fault);
        assert!(s.set_cursor(&owner, "change").is_err());
        assert!(s.check_dispatch().is_err());
        drop(s);
        let marker = root.join("installation.json");
        let original = fs::read(&marker).unwrap();
        let children = fs::read_dir(root.join("journal"))
            .unwrap()
            .map(|item| item.unwrap().path())
            .filter(|p| p.is_dir())
            .collect::<Vec<_>>();
        assert_eq!(children.len(), 1);
        let child = children[0].clone();
        let meta = child.metadata().unwrap();
        QUOTA_DIRECTORY.set(Some((meta.dev(), meta.ino())));
        FAULT.set("quota-resolved");
        probe_allocation(&directory(root, false).unwrap(), 1 << 20).unwrap();
        assert!(protect(peer.path(), 1).is_err());
        assert!(other.check_dispatch().is_err());
        assert!(Profile::open(root).is_err());
        assert_eq!(fs::read(&marker).unwrap(), original);
        let path = ledger_directory(root)
            .unwrap()
            .join(format!("{}.failure", meta.dev()));
        let records: Vec<CopyFault> = read(&path).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].directory, child);
        assert_eq!(records[0].inode, meta.ino());
        assert!((1 << 20..=34 << 20).contains(&records[0].peak));
        assert_eq!(records[0].quota, fault == "quota-seal");
        QUOTA_DIRECTORY.set(None);
        other.check_dispatch().unwrap();
        assert!(!path.exists());
        let again = Profile::open(root).unwrap().0;
        assert_eq!(
            again.cursor(&owner).unwrap().is_some(),
            fault == "quota-seal"
        );
        again.check_dispatch().unwrap();
        FAULT.set(prior);
    }
}

#[test]
fn rp05_failed_preservation_holds_the_actual_incident_directory_until_rescan() {
    private_volume!();
    use crate::{Profile, recovery, segments::FAULT};
    let volume = tempfile::tempdir().unwrap();
    let own = tempfile::tempdir_in(volume.path()).unwrap();
    let peer = tempfile::tempdir_in(volume.path()).unwrap();
    let root = own.path();
    let s = Profile::initialize(root).unwrap().0;
    let owner = s.lease.owner.clone();
    drop(s);
    drop(Profile::initialize(peer.path()).unwrap());
    let source = root.join("state.sqlite3");
    let original = digest(&source).unwrap();
    let peak = SUFFIXES
        .iter()
        .map(|suffix| {
            root.join(format!("state.sqlite3{suffix}"))
                .metadata()
                .map_or(0, |m| m.len())
        })
        .sum::<u64>()
        + (1 << 20);
    let prior = FAULT.replace("quota-preserve");
    assert!(recovery::isolate(root, &owner).is_err());
    let report = recovery::Incident::status(root).unwrap().unwrap();
    assert_eq!(report.phase, "preserving");
    let damaged = root.join("recovery/damaged").join(report.incident);
    let partial = damaged.join("state.sqlite3");
    assert!(partial.exists());
    let stopped = digest(&partial).unwrap();
    FAULT.set("quota-resolved");
    check_quota_hold(root, peer.path(), &damaged, peak);
    recovery::Incident::redetect(root).unwrap();
    let current = recovery::Incident::status(root).unwrap().unwrap();
    assert_eq!(current.phase, "comparison-required");
    assert!(current.selected.is_some());
    assert_eq!(digest(&source).unwrap(), original);
    assert_eq!(digest(&partial).unwrap(), stopped);
    assert!(!root.join("successor.json").exists());
    FAULT.set(prior);
}

#[cfg(test)]
pub(crate) fn check_metadata_hold(root: &Path, peer: &Path, quota: bool) {
    use crate::segments::FAULT;
    let prior = FAULT.replace("quota-active");
    assert!(protect(peer, 1).is_err());
    assert!(admit(root, 0, 1).is_err());
    assert!(replay(peer).unwrap().remaining(peer, 1).is_err());
    let info = root.metadata().unwrap();
    let path = ledger_directory(root)
        .unwrap()
        .join(format!("{}.failure", info.dev()));
    let records: Vec<CopyFault> = read(&path).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].directory, root);
    assert_eq!(records[0].inode, info.ino());
    assert_eq!(records[0].peak, 1 << 20);
    assert_eq!(records[0].quota, quota);
    FAULT.set("quota-resolved");
    drop(protect(peer, 1).unwrap());
    assert!(!path.exists());
    drop(protect(root, 1).unwrap());
    assert!(!pressure(root).unwrap().0);
    FAULT.set(prior);
}

#[test]
fn rp05_selected_candidate_metadata_holds_peer_until_reprobe() {
    private_volume!();
    use crate::{Profile, recovery, segments::FAULT};
    let base = tempfile::tempdir().unwrap();
    let own = tempfile::tempdir_in(base.path()).unwrap();
    let peer = tempfile::tempdir_in(base.path()).unwrap();
    let root = own.path();
    let state = Profile::initialize(root).unwrap().0;
    let owner = state.lease.owner.clone();
    drop(state);
    drop(Profile::initialize(peer.path()).unwrap());
    let source = root.join("state.sqlite3");
    let original = digest(&source).unwrap();
    let old = FAULT.replace("quota-selected");
    let error = recovery::isolate(root, &owner).unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::QuotaExceeded
    );
    let status = recovery::Incident::status(root).unwrap().unwrap();
    assert_eq!(status.phase, "selecting");
    assert!(status.selected.is_none());
    check_metadata_hold(root, peer.path(), true);
    FAULT.set("quota-resolved");
    recovery::Incident::redetect(root).unwrap();
    let next = recovery::Incident::status(root).unwrap().unwrap();
    assert_eq!(next.phase, "comparison-required");
    assert!(next.selected.is_some());
    assert_eq!(digest(&source).unwrap(), original);
    FAULT.set(old);
}

#[test]
fn rp05_migration_guards_trial_and_live_commits_and_preserves_a_sibling() {
    private_volume!();
    use crate::{AccountId, Profile, SyncStateStore, schema::Kind, segments::FAULT};
    for (fault, trial, quota) in [
        ("quota-migrate-test", true, true),
        ("quota-migrate-live", false, true),
        ("falling-migrate-test", true, false),
        ("falling-migrate-live", false, false),
    ] {
        let volume = tempfile::tempdir().unwrap();
        let own = tempfile::tempdir_in(volume.path()).unwrap();
        let peer = tempfile::tempdir_in(volume.path()).unwrap();
        let root = own.path();
        directory(root, true).unwrap();
        directory(peer.path(), true).unwrap();
        let path = root.join(Kind::State.file());
        let db = connect(&path, true, false).unwrap();
        if !trial {
            db.pragma_update(None, "journal_mode", "WAL").unwrap();
        }
        db.execute_batch(crate::SCHEMA).unwrap();
        db.execute_batch("INSERT INTO cursors VALUES('a','kept')")
            .unwrap();
        drop(db);
        let old = FAULT.replace(fault);
        drop(admit(peer.path(), 32 << 20, 0).unwrap());
        let err = Profile::open(root).err().expect("migration must stop");
        assert!(
            err.to_string().contains("space") || err.space_deferred(),
            "{err:?}"
        );
        let db = connect(&path, false, true).unwrap();
        assert_eq!(crate::schema::version(&db).unwrap(), 0);
        let value: String = db
            .query_row("SELECT * FROM cursors", [], |row| row.get(1))
            .unwrap();
        assert_eq!(value, "kept");
        drop(db);
        if quota {
            FAULT.set("quota-active");
            assert!(protect(peer.path(), 1).is_err());
            let failed = if trial {
                root.join("migration")
            } else {
                root.to_path_buf()
            };
            let meta = failed.metadata().unwrap();
            let log = ledger_directory(root)
                .unwrap()
                .join(format!("{}.failure", meta.dev()));
            let records: Vec<CopyFault> = read(&log).unwrap();
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].directory, failed);
            assert_eq!(records[0].inode, meta.ino());
            assert!(records[0].peak >= 1 << 20);
        } else {
            assert_eq!(FAULT.get(), "migrate-low");
        }
        FAULT.set("quota-resolved");
        drop(protect(peer.path(), 1).unwrap());
        assert_eq!(reservations(peer.path()).unwrap().0, 32 << 20);
        let state = Profile::open(root).unwrap().0;
        assert_eq!(
            state.cursor(&AccountId::new("a")).unwrap().as_deref(),
            Some("kept")
        );
        assert_eq!(reservations(peer.path()).unwrap().0, 32 << 20);
        admit(peer.path(), 0, 1).unwrap().published(0);
        FAULT.set(old);
    }
}

#[test]
fn rp05_simulated_replay_full_records_a_bounded_peak_on_the_candidate_device() {
    private_volume!();
    use crate::{Profile, recovery, segments::FAULT};
    let base = tempfile::tempdir().unwrap();
    let own = tempfile::tempdir_in(base.path()).unwrap();
    let peer = tempfile::tempdir_in(base.path()).unwrap();
    let root = own.path();
    let s = Profile::initialize(root).unwrap().0;
    let owner = s.lease.owner.clone();
    drop(s);
    drop(Profile::initialize(peer.path()).unwrap());
    fs::remove_file(root.join("state.sqlite3")).unwrap();
    let prior = FAULT.replace("quota-replay");
    let problem = recovery::isolate(root, &owner).unwrap_err();
    assert!(problem.to_string().starts_with("space."), "{problem}");
    let report = recovery::Incident::status(root).unwrap().unwrap();
    assert_eq!(report.phase, "selecting");
    assert!(report.restored_commits.is_none());
    let candidate = root
        .join("recovery")
        .join(report.incident)
        .join("candidate");
    let meta = candidate.metadata().unwrap();
    QUOTA_DIRECTORY.set(Some((meta.dev(), meta.ino())));
    FAULT.set("quota-resolved");
    probe_allocation(&directory(root, false).unwrap(), 1 << 20).unwrap();
    assert!(protect(peer.path(), 1).is_err());
    assert!(protect(root, 1).is_err());
    assert!(
        replay(peer.path())
            .unwrap()
            .remaining(peer.path(), 1)
            .is_err()
    );
    assert!(recovery::Incident::redetect(root).is_err());
    let path = ledger_directory(root)
        .unwrap()
        .join(format!("{}.failure", meta.dev()));
    let records: Vec<CopyFault> = read(&path).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].directory, candidate);
    assert_eq!(records[0].inode, meta.ino());
    assert!((1 << 20..=16 << 20).contains(&records[0].peak));
    assert!(!records[0].quota);
    QUOTA_DIRECTORY.set(None);
    drop(protect(peer.path(), 1).unwrap());
    assert!(!path.exists());
    recovery::Incident::redetect(root).unwrap();
    assert!(!pressure(root).unwrap().0);
    let current = recovery::Incident::status(root).unwrap().unwrap();
    assert_eq!(current.phase, "comparison-required");
    assert!(current.selected.is_some());
    assert!(current.restored_commits.is_some());
    assert!(!root.join("state.sqlite3").exists());
    FAULT.set(prior);
}

#[test]
fn rp05_persistent_quota_refuses_recovery_despite_free_counters() {
    private_volume!();
    use crate::segments::FAULT;
    let base = tempfile::tempdir().unwrap();
    let tmp = tempfile::tempdir_in(base.path()).unwrap();
    let root = tmp.path();
    let state = crate::Profile::initialize(root).unwrap().0;
    let prior = FAULT.replace("quota-active");
    allocation_failed(root, 100 << 20).unwrap();
    assert!(pressure(root).unwrap().0);
    assert!(state.check_dispatch().is_err());
    assert!(protect(root, 1).is_err());
    assert!(pressure(root).unwrap().0);
    FAULT.set("quota-resolved");
    state.check_dispatch().unwrap();
    assert!(!pressure(root).unwrap().0);
    FAULT.set(prior);
}

#[test]
fn rp05_maintenance_retries_a_small_shortfall_and_another_profiles_quota_without_restart() {
    private_volume!();
    use crate::segments::FAULT;
    let base = tempfile::tempdir().unwrap();
    let first = tempfile::tempdir_in(base.path()).unwrap();
    let second = tempfile::tempdir_in(base.path()).unwrap();
    let root = first.path();
    let state = crate::Profile::initialize(root).unwrap().0;
    let client = crate::Profile::open(root).unwrap().0;
    let other = crate::Profile::initialize(second.path()).unwrap().0;
    let old = FAULT.replace("small-headroom");
    for (low, enough) in [
        ("small-headroom", "small-recovered"),
        ("quota-active", "quota-resolved"),
    ] {
        FAULT.set(low);
        if low == "quota-active" {
            copy_failed(
                second.path(),
                &second.path().join("download"),
                4096,
                std::io::ErrorKind::QuotaExceeded,
            )
            .unwrap();
            assert!(other.critical_space());
        }
        for s in [&state, &client] {
            let error = s.maintain().unwrap_err();
            assert!(!root.join("maintenance.json").exists(), "{low} {error}");
            assert!(error.space_deferred());
            assert!(!s.critical_space());
            assert!(s.check_dispatch().unwrap_err().space_deferred());
        }
        FAULT.set(enough);
        client.maintain().unwrap();
        state.check_dispatch().unwrap();
        client.check_dispatch().unwrap();
        other.check_dispatch().unwrap();
    }
    FAULT.set(old);
}

#[test]
fn rp05_profile_and_sync_clients_share_actual_pressure_in_both_directions() {
    private_volume!();
    let tmp = tempfile::tempdir().unwrap();
    let a = crate::test_volume::private_dir_in(tmp.path());
    let b = crate::test_volume::private_dir_in(tmp.path());
    let remote = crate::test_volume::private_dir_in(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    let base = tmp.path().join("ledger");
    let (a, b, other) = (a.path(), b.path(), remote.path());
    assert_eq!(a.metadata().unwrap().dev(), b.metadata().unwrap().dev());
    assert_ne!(a.metadata().unwrap().dev(), other.metadata().unwrap().dev());
    let ask = |root: &Path, dest: Option<&Path>, free, bytes| {
        let mut v = Volume::acquire_at(root, &base, false, dest).unwrap();
        v.claim(root, free, 0, bytes)
    };
    let mid = RESERVE + (512 << 20);
    assert!(ask(a, None, mid, 1 << 30).is_err());
    ask(b, None, mid, 1).unwrap();
    ask(other, Some(a), mid, 1).unwrap();
    assert!(ask(a, None, RESERVE - 1, 1).is_err());
    assert!(pressure(a).unwrap().0);
    for f in [mid, (3 << 30) - 1] {
        assert!(ask(b, None, f, 1).is_err());
        assert!(ask(other, Some(a), f, 1).is_err());
        ask(other, None, f, 1).unwrap();
    }
    ask(b, None, 3 << 30, 1).unwrap();
    ask(a, None, 3 << 30, 1).unwrap();
    assert!(!pressure(a).unwrap().0);
    assert!(ask(other, Some(a), RESERVE - 1, 1).is_err());
    assert!(ask(b, None, mid, 1).is_err());
    assert!(ask(a, None, mid, 1).is_err());
    ask(other, Some(a), 3 << 30, 1).unwrap();
    ask(a, None, mid, 1).unwrap();
    ask(b, None, mid, 1).unwrap();
    assert!(!pressure(other).unwrap().0);
}

#[test]
fn rp05_foreign_volume_pause_survives_restart_and_is_shared_until_three_gib() {
    private_volume!();
    use crate::segments::FAULT;
    let tmp = tempfile::tempdir().unwrap();
    let first = tempfile::tempdir_in(tmp.path()).unwrap();
    let second = tempfile::tempdir_in(tmp.path()).unwrap();
    let remote = tempfile::tempdir_in(std::env::var_os("XDG_RUNTIME_DIR").unwrap()).unwrap();
    let a = first.path();
    let b = second.path();
    let path = remote.path().join("download");
    assert_ne!(
        a.metadata().unwrap().dev(),
        remote.path().metadata().unwrap().dev()
    );
    let saved = FAULT.replace("separate-critical");
    let state = crate::Profile::initialize(a).unwrap().0;
    let other = crate::Profile::initialize(b).unwrap().0;
    assert!(review_peak(a, 1, Some((&path, 1))).is_err());
    drop(state);
    FAULT.set("separate-half");
    let reopened = crate::Profile::open(a).unwrap().0;
    for fault in ["separate-half", "separate-below"] {
        FAULT.set(fault);
        assert!(destination(b, &path, 1).is_err());
        assert!(review_peak(a, 1, Some((&path, 1))).is_err());
        // Unrelated allocations on the profile device are still safe.
        drop(protect(b, 1).unwrap());
    }
    FAULT.set("separate-resume");
    assert!(destination(a, &path, (1 << 30) + 1).is_err());
    drop(destination(b, &path, 1 << 30).unwrap());
    FAULT.set("separate-half");
    drop(review_peak(a, 1, Some((&path, 1))).unwrap());
    assert_eq!(fs::read_dir(remote.path()).unwrap().count(), 0);
    use crate::problems::{Category, Request};
    let read = || reopened.problems(&[], "test", Request::Poll(true)).unwrap();
    let shortage = || crate::protection::inspect(a, None).unwrap().shortfall;
    FAULT.set("separate-ok");
    drop(destination(a, &path, 1).unwrap());
    assert!(read().issues.is_empty());
    assert_eq!(shortage(), 0);
    for boundary in ["separate-low", "separate-equal"] {
        FAULT.set(boundary);
        drop(destination(a, &path, 1).unwrap());
        drop(protect(a, 1).unwrap());
        assert_eq!(pressure(a).unwrap(), (false, false));
        let notice = read();
        assert_eq!(notice.issues.len(), 1);
        assert!(notice.issues[0].path.is_empty());
        assert_eq!(notice.issues[0].category, Category::Storage);
        assert_eq!(notice.notices.len(), 1);
        assert!(read().notices.is_empty());
        assert_eq!(shortage(), 0);
        FAULT.set("separate-ok");
        drop(destination(a, &path, 1).unwrap());
        let cleared = read();
        assert!(cleared.issues.is_empty());
        assert_eq!(cleared.withdraw, [notice.notices[0].0.clone()]);
    }
    assert!(destination(a, &path, (3 << 30) + 9).is_err());
    assert_eq!(shortage(), 8);
    assert_eq!(read().notices.len(), 1);
    drop(protect(a, 1).unwrap());
    assert_eq!(shortage(), 8);
    assert!(!pressure(a).unwrap().0);
    // Sampling another profile does not silently withdraw this report.
    FAULT.set("separate-clear");
    drop(destination(b, &path, 1).unwrap());
    assert_eq!(shortage(), 8);
    drop(destination(a, &path, 1).unwrap());
    assert_eq!(shortage(), 0);
    assert!(read().issues.is_empty());
    assert_eq!(fs::read_dir(remote.path()).unwrap().count(), 0);
    drop((other, reopened));
    FAULT.set(saved);
}

#[test]
fn rp05_unwritten_bytes_and_resume_hysteresis_are_shared_by_clients() {
    private_volume!();
    for d in [-1, 0, 1] {
        let at = |n: u64| (n << 30).checked_add_signed(d).unwrap();
        assert_eq!(assess(at(2) + 8192, 4096, 4096, false), (d < 0, true));
        assert_eq!(assess(at(3) + 4096, 4096, 1, true), (d < 0, true));
        assert_eq!(assess(at(5) + 4096, 4096, 1, false), (false, d <= 0));
        assert_eq!(assess(at(3), 0, (1 << 30) + 2, true), (true, true));
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let a = crate::Profile::initialize(root).unwrap().0;
    let b = crate::Profile::open(root).unwrap().0;
    assert!(account(root, 2 << 30, 4096, 1).is_err());
    assert_eq!(pressure(&b.lease.root).unwrap(), (true, true));
    assert!(crate::Profile::paused(root).unwrap());
    assert!(crate::recovery::health(root).unwrap().storage);
    assert!(account(&b.lease.root, (3 << 30) - 1, 0, 1).is_err());
    assert!(account(&b.lease.root, 3 << 30, 4096, 1).is_err());
    account(&b.lease.root, 3 << 30, 0, 1).unwrap();
    assert!(account(&b.lease.root, 2 << 30, 4096, 1).is_err());
    account(&b.lease.root, (3 << 30) + 4096, 4096, 1).unwrap();
    assert_eq!(pressure(&a.lease.root).unwrap(), (false, true));
    assert!(!crate::Profile::paused(root).unwrap());
    assert!(!crate::recovery::health(root).unwrap().storage);
    account(root, (5 << 30) + 1, 0, 1).unwrap();
    assert_eq!(pressure(&b.lease.root).unwrap(), (false, false));
    assert!(assess(u64::MAX, u64::MAX, u64::MAX, false).0);
    assert!(account(root, 4 << 30, 0, 3 << 30).is_err());
    assert!(!pressure(root).unwrap().0);
    account(root, 4 << 30, 0, 1).unwrap();
    assert_eq!(shortfall(root).unwrap(), 1 << 30);
    assert!(account(root, 4 << 30, 0, 3 << 30).is_err());
    // An actual failed write still requires rechecking its full peak.
    allocation_failed(root, 3 << 30).unwrap();
    assert!(account(root, 4 << 30, 0, 1).is_err());
    // The boundary fixture models a 3 GiB peak without consuming the
    // real disk. The copy tests also execute a native anonymous probe.
    let saved = crate::segments::FAULT.replace("quota-boundary");
    account(root, 5 << 30, 0, 1).unwrap();
    crate::segments::FAULT.set(saved);
    assert_eq!(pressure(root).unwrap(), (false, true));
}

fn local(fs_type: u32) -> bool {
    // ext, XFS, Btrfs, ZFS, F2FS and local tmpfs (also used by disposable profiles).
    matches!(
        fs_type,
        0xef53 | 0x58465342 | 0x9123683e | 0x2fc12fc1 | 0xf2f52010 | 0x01021994
    )
}
fn mount(file: &File) -> Result<u64> {
    use rustix::fs::{AtFlags, StatxFlags, statx};
    let identity = statx(file, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)?;
    if identity.stx_mask & StatxFlags::MNT_ID.bits() == 0 || identity.stx_mnt_id == 0 {
        return Err("storage.mount".into());
    }
    Ok(identity.stx_mnt_id)
}

fn location(file: &File) -> Result<(u64, u64)> {
    Ok((file.metadata()?.dev(), mount(file)?))
}

fn same_mount(root: (u64, u64), entry: (u64, u64)) -> Result<()> {
    if root != entry {
        return Err("storage.submount".into());
    }
    Ok(())
}

fn backing(file: &File) -> Result<()> {
    if !local(rustix::fs::fstatfs(file)?.f_type as u32) {
        return Err("storage.unverified".into());
    }
    Ok(())
}
pub(crate) fn directory(path: &Path, create: bool) -> Result<File> {
    let parent = walk(path, create)?;
    let meta = parent.metadata()?;
    if meta.uid() != rustix::process::geteuid().as_raw()
        || meta.mode() & 0o022 != 0
        || path.parent().is_none()
    {
        return Err("storage.private".into());
    }
    // A legacy application directory may have inherited the old umask.
    if meta.mode() & 0o077 != 0 {
        if !create {
            return Err("storage.private".into());
        }
        parent.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    Ok(parent)
}

pub(crate) fn inspect(path: &Path) -> Result<bool> {
    let dir = directory(path.parent().ok_or("storage.parent")?, false)?;
    let m = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if !m.is_file()
        || m.nlink() != 1
        || m.dev() != dir.metadata()?.dev()
        || m.uid() != rustix::process::geteuid().as_raw()
        || m.mode() & 0o022 != 0
    {
        return Err("storage.identity".into());
    }
    let entry = File::from(openat(
        &dir,
        path.file_name().ok_or("storage.name")?,
        OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?);
    same_mount(location(&dir)?, location(&entry)?)?;
    let actual = entry.metadata()?;
    if !actual.is_file() || actual.ino() != m.ino() {
        return Err("storage.replaced".into());
    }
    Ok(true)
}

pub(crate) fn fresh(path: &Path) -> Result<File> {
    if inspect(path)? {
        return Err("storage.occupied".into());
    }
    Ok(OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?)
}

fn metadata_limit(path: &Path) -> u64 {
    match path.file_name().and_then(|v| v.to_str()) {
        Some("choices.json" | "pending-choices.json") => 32 << 20,
        _ => 1 << 20,
    }
}
// Standalone metadata publications acquire the device last. A caller
// already inside allocate_at must instead use json under its existing lease.
pub(crate) fn publish_json(
    root: &Path,
    path: &Path,
    value: &impl Serialize,
    replace: bool,
) -> Result<()> {
    let dir = path.parent().ok_or("storage.parent")?;
    let peak = metadata_limit(path);
    protect(root, peak)?.allocate_at(dir, peak, |_| json(path, value, replace))
}

pub(crate) fn json(path: &Path, value: &impl Serialize, replace: bool) -> Result<()> {
    #[cfg(test)]
    if path.ends_with("maintenance.json")
        && matches!(
            crate::segments::FAULT.get(),
            "mass-full" | "mass-preflight-full" | "mass-after-commit" | "mass-announce-full"
        )
    {
        return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
    }
    let parent = path.parent().ok_or("storage.parent")?;
    let dir = directory(parent, false)?;
    if inspect(path)? && !replace {
        return Err("storage.occupied".into());
    }
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() as u64 > metadata_limit(path) {
        return Err("storage.metadata".into());
    }
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    if replace {
        temp.persist(path).map_err(|e| e.error)?;
    } else {
        temp.persist_noclobber(path).map_err(|e| e.error)?;
    }
    dir.sync_all()?;
    Ok(())
}
pub(crate) fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let limit = metadata_limit(path);
    if !inspect(path)? || path.metadata()?.len() > limit {
        return Err("storage.metadata".into());
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err("storage.metadata".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

pub(crate) fn digest(path: &Path) -> Result<String> {
    if !inspect(path)? {
        return Err("storage.missing".into());
    }
    let mut f = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = [0; 65536];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub(crate) const SUFFIXES: [&str; 4] = ["", "-wal", "-shm", "-journal"];

pub(crate) fn connect(path: &Path, create: bool, readonly: bool) -> Result<Connection> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("storage.name")?;
    for suffix in SUFFIXES {
        let exists = inspect(&path.with_file_name(format!("{name}{suffix}")))?;
        if (create && exists) || (!create && suffix.is_empty() && !exists) {
            return Err("storage.generation".into());
        }
    }
    if create {
        fresh(path)?.sync_all()?;
    }
    let access = if readonly {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let conn = Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    conn.busy_timeout(std::time::Duration::from_millis(750))?;
    conn.execute_batch(
        "PRAGMA temp_store=MEMORY; PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;",
    )?;
    if conn.query_row("PRAGMA temp_store", [], |row| row.get::<_, i64>(0))? != 2 {
        return Err("storage.temp".into());
    }
    Ok(conn)
}

fn walk(path: &Path, create: bool) -> Result<File> {
    let mut parent = File::open("/")?;
    let mut profile_mount = None;
    for part in path.strip_prefix("/")?.components() {
        let Component::Normal(name) = part else {
            return Err("storage.path".into());
        };
        // Once inside an installation, even a local child mount cannot
        // become a separate backing store for backups or SQLite sidecars.
        if profile_mount.is_none() {
            match openat(
                &parent,
                "installation.json",
                OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
            ) {
                Ok(_) => profile_mount = Some(location(&parent)?),
                Err(rustix::io::Errno::NOENT) => {}
                Err(error) => return Err(error.into()),
            }
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = match openat(&parent, name, flags, Mode::empty()) {
            Err(rustix::io::Errno::NOENT) if create => {
                backing(&parent)?;
                match mkdirat(&parent, name, Mode::RWXU) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => (),
                    Err(error) => return Err(std::io::Error::from(error).into()),
                }
                parent.sync_all()?;
                openat(&parent, name, flags, Mode::empty())?
            }
            result => result?,
        };
        parent = File::from(fd);
        if let Some(original) = profile_mount {
            same_mount(original, location(&parent)?)?;
        }
    }
    backing(&parent)?;

    Ok(parent)
}

pub(crate) fn durable(path: &Path) -> Result<()> {
    // Inspect existing ancestors before creating anything. Volatile storage is
    // suitable for isolated fixtures only, never for a client installation.
    let mut existing = path;
    while !existing.try_exists()? {
        existing = existing.parent().ok_or("storage.parent")?;
    }
    if rustix::fs::fstatfs(walk(existing, false)?)?.f_type as u32 == 0x01021994 {
        return Err("storage.volatile".into());
    }
    Ok(())
}

pub(crate) fn identity(path: &Path) -> Result<(u64, u64)> {
    if !inspect(path)? {
        return Err("storage.missing".into());
    }
    let meta = path.metadata()?;
    if meta.len() < 100 {
        return Err("storage.truncated".into());
    }
    Ok((meta.dev(), meta.ino()))
}

pub(crate) fn standalone(path: &Path) -> Result<()> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("storage.name")?;
    for suffix in &SUFFIXES[1..] {
        if inspect(&path.with_file_name(format!("{name}{suffix}")))? {
            return Err("storage.sidecar".into());
        }
    }
    Ok(())
}

/// A just-spawned process can retain a duplicate until exec closes it.
/// End the advisory lock at the owner's scope, independently of such
/// duplicates. Every guard owns a separately opened file description.
#[derive(Debug)]
pub(crate) struct Guard(pub(crate) File);
impl std::ops::Deref for Guard {
    type Target = File;
    fn deref(&self) -> &File {
        &self.0
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        // Closing the descriptor remains the fallback on failure or crash.
        let _ = self.0.unlock();
    }
}

pub(crate) fn lease(path: &Path, create: bool) -> Result<Guard> {
    directory(path, create).map(Guard)
}

pub(crate) fn lock(path: &Path) -> Result<Guard> {
    open_lock(path, true)
}
pub(crate) fn existing_lock(path: &Path) -> Result<Guard> {
    open_lock(path, false)
}
fn open_lock(path: &Path, create: bool) -> Result<Guard> {
    inspect(path)?;
    let handle = OpenOptions::new()
        .create(create)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(OFlags::NOFOLLOW.bits() as i32)
        .open(path)?;
    let a = handle.metadata()?;
    let b = fs::symlink_metadata(path)?;
    if !inspect(path)? || (a.dev(), a.ino()) != (b.dev(), b.ino()) {
        return Err("storage.lock".into());
    }
    Ok(Guard(handle))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_unknown_mounts_links_and_overflow() {
        private_volume!();
        assert!(same_mount((7, 11), (7, 12)).is_err());
        assert!(same_mount((7, 11), (8, 11)).is_err());
        assert!(same_mount((7, 11), (7, 11)).is_ok());
        for magic in [0, 0xff534d42, 0x6969, 0x794c7630, 0x65735546] {
            assert!(!local(magic));
        }
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(other.path(), root.path().join("link")).unwrap();
        assert!(directory(&root.path().join("link/db"), true).is_err());
        assert!(!other.path().join("db").exists());
        directory(root.path(), true).unwrap();
        std::os::unix::fs::symlink(other.path(), root.path().join("state.sqlite3-wal")).unwrap();
        assert!(connect(&root.path().join("state.sqlite3"), true, false).is_err());
        assert!(!root.path().join("state.sqlite3").exists());
        assert!(capacity(9 << 30, 0, 8 << 30).is_err());
        assert!(capacity(10 << 30, 0, 8 << 30).is_ok());
        assert!(capacity(10 << 30, 1, 8 << 30).is_err());
        assert!(capacity(u64::MAX, 0, u64::MAX).is_err());
    }
}
