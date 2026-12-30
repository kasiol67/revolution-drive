//! Version 2 groups. A cut includes its own stable byte extent. No directory
//! lookup table or mutable offset index is needed to validate a snapshot.
use super::*;
use rustix::fs::{Mode, OFlags, openat};
use std::os::unix::fs::MetadataExt;

const FORMAT: &[u8; 8] = b"RDJ\0\x02\0\0\0";
pub(super) const LIMIT: usize = 16 << 20;
const FOOTER: usize = 8 + 8 + 4 + 4 + 32;
const TARGET: usize = 256;

#[derive(Debug, Serialize, Deserialize)]
struct Header {
    owner: String,
    segment: String,
    first: i64,
    prior: Cut,
    predecessor: [u8; 32],
    branch: bool,
}
#[derive(Debug)]
pub(super) struct Address<'a> {
    pub id: &'a str,
    pub start: i64,
    pub len: usize,
    pub count: usize,
}
impl Cut {
    pub(super) fn group(&self) -> Result<Option<Address<'_>>> {
        let Some(rest) = self.epoch.strip_prefix("2.") else {
            return Ok(None);
        };
        let mut fields = rest.split('.');
        let id = fields.next().ok_or("journal.epoch")?;
        let start: i64 = fields.next().ok_or("journal.start")?.parse()?;
        let len: usize = fields.next().ok_or("journal.extent")?.parse()?;
        if id.parse::<u128>()?.to_string() != id
            || start < 2
            || start % 2 != 0
            || self.position < start
            || self.position % 2 != 0
            || !(1..=LIMIT - FOOTER).contains(&len)
            || self.epoch != format!("2.{id}.{start}.{len:08}")
        {
            return Err("journal.address".into());
        }
        let count = usize::try_from((self.position - start) / 2 + 1)?;
        if count > 512 {
            return Err("journal.count".into());
        }
        Ok(Some(Address {
            id,
            start,
            len,
            count,
        }))
    }
    fn footer(&self) -> Result<Vec<u8>> {
        let a = self.group()?.ok_or("journal.format")?;
        let mut bytes = FORMAT.to_vec();
        bytes.extend(self.position.to_le_bytes());
        bytes.extend(u32::try_from(a.len)?.to_le_bytes());
        bytes.extend(u32::try_from(a.count)?.to_le_bytes());
        bytes.extend(self.anchor);
        Ok(bytes)
    }
    fn link(&self) -> Result<[u8; 32]> {
        if self.group()?.is_some() {
            Ok(Sha256::digest(self.footer()?).into())
        } else {
            Ok(self.anchor)
        }
    }
}
fn header(bytes: &[u8]) -> Result<(Header, &[u8])> {
    let (h, rest) = unpack::<Header>(bytes.strip_prefix(FORMAT).ok_or("journal.version")?, 3)?;
    if h.predecessor != h.prior.link()? || h.first != increment(h.prior.position)? {
        return Err("journal.predecessor".into());
    }
    Ok((h, rest))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Reservation {
    pub offset: usize,
    pub prepared: usize,
    pub digest: [u8; 32],
}
#[derive(Serialize, Deserialize)]
struct Abandoned {
    prior: Cut,
    reserved: Cut,
    length: usize,
    digest: [u8; 32],
}
fn abandoned(path: &Path, data: &[u8], prior: Option<&Cut>) -> Result<bool> {
    let mark = path.with_extension("aborted");
    if !storage::inspect(&mark)? {
        return Ok(false);
    }
    let a: Abandoned = storage::read(&mark)?;
    if prior.is_some_and(|p| p != &a.prior)
        || a.reserved
            .path(path.parent().unwrap().parent().unwrap().parent().unwrap())?
            != path
        || a.length != data.len()
        || Sha256::digest(data)[..] != a.digest
        || a.reserved.position != increment(increment(a.prior.position)?)?
    {
        return Err("journal.abandoned".into());
    }
    Ok(true)
}
pub(super) fn unused(path: &Path) -> Result<bool> {
    if !storage::inspect(&path.with_extension("aborted"))? {
        return Ok(false);
    }
    let a: Abandoned = storage::read(&path.with_extension("aborted"))?;
    Ok(a.reserved.group()?.is_some_and(|g| g.count == 1)
        && abandoned(path, &read_bytes(path)?, None)?)
}

pub(super) struct Segment {
    bytes: Vec<u8>,
    header: Header,
    pub closed: bool,
}
impl Segment {
    pub fn load(root: &Path, owner: &str, end: &Cut, require_closed: bool) -> Result<Self> {
        let path = end.path(root)?;
        let a = end.group()?.ok_or("journal.format")?;
        let mut bytes = read_bytes(&path)?;
        let prefix = bytes.get(..a.len).ok_or("journal.truncated")?;
        if Sha256::digest(prefix)[..] != end.anchor {
            return Err("journal.checksum".into());
        }
        let (h, _) = header(prefix)?;
        if h.owner != owner || h.segment != a.id || h.first != a.start - 1 {
            return Err("journal.header".into());
        }
        let suffix = &bytes[a.len..];
        let closed = if suffix == end.footer()? {
            true
        } else if !suffix.is_empty() || require_closed {
            if !abandoned(&path, &bytes, Some(end))? {
                return Err("journal.suffix".into());
            }
            true
        } else {
            false
        };
        bytes.truncate(a.len);
        Ok(Self {
            bytes,
            header: h,
            closed,
        })
    }
    pub fn prior(&self) -> &Cut {
        &self.header.prior
    }
    pub fn branch(&self) -> bool {
        self.header.branch
    }
    pub fn records(&self, end: &Cut, generation: i64) -> Result<Vec<Prepare>> {
        let a = end.group()?.ok_or("journal.format")?;
        let (_, mut rest) = header(&self.bytes)?;
        let mut hash = Sha256::new();
        hash.update(&self.bytes[..self.bytes.len() - rest.len()]);
        let mut prior = self.header.prior.clone();
        let mut n = generation
            .checked_sub(i64::try_from(a.count)?)
            .ok_or("journal.generation")?;
        let mut records = Vec::with_capacity(a.count);
        while !rest.is_empty() {
            if records.len() >= a.count {
                return Err("journal.extra".into());
            }
            let (p, tail) = unpack::<Prepare>(rest, 1)?;
            let (body, seal, mut next) = p.encode()?;
            n = increment(n)?;
            let after = tail.strip_prefix(&seal[..]).ok_or("journal.completion")?;
            let len = self.bytes.len() - after.len();
            if p.owner != self.header.owner
                || p.generation != n
                || p.prior != prior
                || body != rest[..rest.len() - tail.len()]
                || p.epoch != format!("2.{}.{}.{len:08}", a.id, a.start)
            {
                return Err("journal.link".into());
            }
            hash.update(&rest[..rest.len() - after.len()]);
            next.anchor = hash.clone().finalize().into();
            prior = next;
            records.push(p);
            rest = after;
        }
        if prior != *end || generation != n {
            return Err("journal.cut".into());
        }
        Ok(records)
    }
}
fn append(path: &Path, offset: usize, data: &[u8], prepare: bool) -> Result<()> {
    let parent = storage::directory(path.parent().ok_or("journal.path")?, false)?;
    let mut file = if offset == 0 {
        let created = storage::fresh(path)?;
        boundary("journal-created");
        created
    } else {
        let expected = storage::identity(path)?;
        let f = File::from(openat(
            &parent,
            path.file_name().ok_or("journal.path")?,
            OFlags::APPEND | OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )?);
        let m = f.metadata()?;
        if expected != (m.dev(), m.ino())
            || m.len() != u64::try_from(offset)?
            || m.nlink() != 1
            || m.mode() & 0o077 != 0
        {
            return Err("journal.replaced".into());
        }
        f
    };
    #[cfg(test)]
    if prepare && FAULT.get() == "write" {
        file.write_all(&data[..data.len() / 2])?;
        return Err(std::io::Error::from(std::io::ErrorKind::WriteZero).into());
    }
    file.write_all(data)?;
    if prepare {
        #[cfg(test)]
        if matches!(FAULT.get(), "flush" | "quota-journal") {
            return Err(std::io::Error::from(std::io::ErrorKind::StorageFull).into());
        }
        boundary("journal-append");
    } else {
        #[cfg(test)]
        if FAULT.get() == "quota-seal" {
            return Err(std::io::Error::from(std::io::ErrorKind::QuotaExceeded).into());
        }
        boundary("journal-seal-append");
    }
    file.sync_all()?;
    if offset == 0 {
        parent.sync_all()?;
        boundary("journal-directory")
    }
    Ok(())
}
pub(super) fn close(root: &Path, p: &mut Installation) -> Result<()> {
    let mut lease = storage::protect(root, 1 << 20)?;
    close_locked(root, p, &mut lease, |v| {
        v.remaining(root, 1 << 20).map(|_| ())
    })
}
fn close_locked(
    root: &Path,
    p: &mut Installation,
    volume: &mut storage::Volume,
    mut check: impl FnMut(&mut storage::Volume) -> Result<()>,
) -> Result<()> {
    let b = p.journal.as_ref().ok_or("journal.required")?;
    let end = b.cut.clone();
    let Some(a) = end.group()? else { return Ok(()) };
    let path = end.path(root)?;
    let footer = end.footer()?;
    if !b.closing {
        if Segment::load(root, &p.id, &end, false)?.closed {
            return Ok(());
        }
        check(volume)?;
        p.journal.as_mut().unwrap().closing = true;
        volume.allocate_at(root, 1 << 20, |_| {
            storage::json(&root.join("installation.json"), p, true)
        })?;
        boundary("journal-closing");
        #[cfg(test)]
        if FAULT.get() == "falling-footer" {
            FAULT.set("fallen");
        }
    }
    let data = read_bytes(&path)?;
    if data.len() < a.len
        || Sha256::digest(&data[..a.len])[..] != end.anchor
        || !footer.starts_with(&data[a.len..])
    {
        return Err("journal.closing".into());
    }
    check(volume)?;
    volume.allocate_at(path.parent().ok_or("journal.path")?, 1 << 20, |_| {
        append(&path, data.len(), &footer[data.len() - a.len..], false)
    })?;
    boundary("journal-closed");
    Segment::load(root, &p.id, &end, true)?;
    let b = p.journal.as_mut().unwrap();
    // Publication volume counts physical bytes. The admission ledger
    // tracks the independently encoded transaction extent.
    b.policy.added = b
        .policy
        .added
        .checked_add(footer.len() as u64)
        .ok_or("journal.size")?;
    b.policy.sealed = b.policy.sealed.checked_add(1).ok_or("journal.limit")?;
    b.closing = false;
    b.rotate = true;
    volume.allocate_at(root, 1 << 20, |_| {
        storage::json(&root.join("installation.json"), p, true)
    })
}
fn limit() -> usize {
    #[cfg(test)]
    if FAULT.get() == "rotate" {
        return 1;
    }
    TARGET
}
fn fits(count: usize, extent: usize, pair: usize) -> bool {
    count < limit()
        && extent
            .checked_add(pair)
            .and_then(|v| v.checked_add(FOOTER))
            .is_some_and(|v| v <= LIMIT)
}
pub(super) fn publish(
    tx: Transaction<'_>,
    root: &Path,
    p: &mut Installation,
    mut prep: Prepare,
    activation: Option<Activation<'_>>,
    addition: Option<revolution_drive_application::mass_changes::ConfirmedAddition>,
) -> Result<()> {
    let branch = activation.as_ref().map(|a| a.incident);
    let b = p.journal.as_ref().unwrap();
    let first = increment(prep.first)?;
    let mut prefix = vec![];
    let mut start = first;
    let mut id = profile::id()?;
    if branch.is_none()
        && !b.rotate
        && let Some(a) = b.cut.group()?
    {
        let last = Segment::load(root, &p.id, &b.cut, false)?;
        prep.epoch = format!("2.{}.{}.{:08}", a.id, a.start, 0);
        let (body, seal, _) = prep.encode()?;
        if !last.closed && fits(a.count, a.len, body.len() + seal.len()) {
            prefix = last.bytes;
            id = a.id.to_owned();
            start = a.start;
        } else if !last.closed {
            close(root, p)?;
        }
    }
    let mut head = vec![];
    if prefix.is_empty() {
        head.extend(FORMAT);
        head.extend(frame(
            3,
            &Header {
                owner: p.id.clone(),
                segment: id.clone(),
                first: prep.first,
                prior: prep.prior.clone(),
                predecessor: prep.prior.link()?,
                branch: branch.is_some(),
            },
        )?);
    }
    let offset = prefix.len();
    prep.epoch = format!("2.{id}.{start}.00000000");
    let (body, seal, _) = prep.encode()?;
    let length = offset + head.len() + body.len() + seal.len();
    if length > LIMIT - FOOTER {
        return Err("journal.segment_size".into());
    }
    prep.epoch = format!("2.{id}.{start}.{length:08}");
    let (body, seal, mut end) = prep.encode()?;
    head.extend(body);
    if offset + head.len() + seal.len() != length {
        return Err("journal.length".into());
    }
    end.anchor = Sha256::new()
        .chain_update(&prefix)
        .chain_update(&head)
        .chain_update(&seal)
        .finalize()
        .into();
    let path = end.path(root)?;
    let added = u64::try_from(length - offset)?;
    let (reserve, bytes) = remaining(&tx)?;
    let extra = admission(p.journal.as_ref().unwrap(), added, reserve, bytes)?;
    let peak = 2 * added + (2 << 20);
    let mut acquired = None;
    let (volume, budget, extra) = if let Some(a) = activation {
        let demand = extra.max(a.volume.held());
        let sql = a.space.outstanding(&tx)?;
        a.volume
            .recheck(root, demand, peak.checked_add(sql).ok_or("space.overflow")?)?;
        (a.volume, Some(a.space), demand)
    } else {
        (
            acquired.insert(storage::admit(root, extra, peak)?),
            None,
            extra,
        )
    };
    let segment = path.parent().ok_or("journal.path")?;
    let journal = segment.parent().ok_or("journal.path")?;
    let db = Path::new(tx.path().ok_or("space.path")?)
        .parent()
        .ok_or("space.path")?
        .to_owned();
    volume.allocate_at(root, peak, |_| storage::directory(journal, true))?;
    volume.allocate_at(journal, peak, |_| storage::directory(segment, true))?;
    volume.allocate_at(&db, peak, |_| {
        tx.execute("UPDATE identity SET generation=?1", [prep.generation])?;
        end.save(&tx)
    })?;
    p.committing = Some(prep.generation);
    let b = p.journal.as_mut().unwrap();
    b.pending = Some(end.clone());
    b.reservation = Some(Reservation {
        offset,
        prepared: head.len(),
        digest: Sha256::digest(&head).into(),
    });
    let marker = root.join("installation.json");
    boundary("journal-before-reservation");
    if let Some(incident) = branch {
        volume.allocate_at(segment, peak, |_| {
            storage::json(&path.with_extension("branch"), &(incident, &end), false)
        })?;
    } else {
        volume.allocate_at(root, peak, |_| storage::json(&marker, p, true))?;
    }
    boundary("journal-reserved");
    volume.allocate_at(segment, peak, |_| append(&path, offset, &head, true))?;
    boundary("journal-flushed");
    #[cfg(test)]
    if branch.is_some() && FAULT.get() == "falling-activation" {
        FAULT.set("migrate-low");
    }
    #[cfg(test)]
    if FAULT.get() == "falling-journal" {
        FAULT.set("fallen");
    }
    let sql = match budget {
        Some(space) => space.outstanding(&tx)?,
        None => 0,
    };
    volume.recheck(
        root,
        extra,
        (added + (1 << 20))
            .checked_add(sql)
            .ok_or("space.overflow")?,
    )?;
    volume.allocate_at(&db, peak, |_| Ok(tx.commit()?))?;
    boundary("commit");
    #[cfg(test)]
    if FAULT.get() == "seal" {
        return Err(std::io::Error::from(std::io::ErrorKind::ReadOnlyFilesystem).into());
    }
    boundary("journal-seal");
    volume.allocate_at(segment, peak, |_| {
        append(&path, offset + head.len(), &seal, false)
    })?;
    boundary("journal-published");
    let seal_now =
        branch.is_some() || end.group()?.unwrap().count >= limit() || length == LIMIT - FOOTER;
    if branch.is_some() {
        volume.allocate_at(segment, peak, |_| {
            append(&path, length, &end.footer()?, false)
        })?;
    }
    Segment::load(root, &p.id, &end, branch.is_some())?;
    boundary("journal-verified");
    finish(p, end, added)?;
    if branch.is_some() {
        let b = p.journal.as_mut().unwrap();
        b.rotate = true;
        b.policy.added = b
            .policy
            .added
            .checked_add(FOOTER as u64)
            .ok_or("journal.size")?;
    } else {
        volume.allocate_at(root, peak, |_| {
            points::attest(root, p.journal.as_ref().unwrap())
        })?;
        // The reservation must retain the old observation until SQL has
        // committed and the publication has been independently verified.
        if let Some(binding) = addition {
            binding.apply(&mut p.observations);
        }
        boundary("journal-witness");
        volume.allocate_at(root, peak, |_| storage::json(&marker, p, true))?;
        if seal_now {
            close_locked(root, p, volume, |v| v.recheck(root, extra, 1 << 20))?;
        }
    }
    if let Some(lease) = acquired {
        lease.published(extra)
    }
    boundary("journal-marker");
    Ok(())
}
fn finish(p: &mut Installation, end: Cut, added: u64) -> Result<()> {
    p.generation = p.committing.take().ok_or("journal.reservation")?;
    let b = p.journal.as_mut().unwrap();
    b.policy.added = b.policy.added.checked_add(added).ok_or("journal.size")?;
    b.bytes = b.bytes.checked_add(added).ok_or("journal.size")?;
    b.rotate = false;
    b.cut = end;
    b.pending = None;
    b.reservation = None;
    Ok(())
}
pub(super) fn interrupted(
    root: &Path,
    p: &mut Installation,
    here: &Cut,
    generation: i64,
) -> Result<()> {
    let b = p.journal.as_ref().unwrap();
    let pending = b.pending.clone().ok_or("journal.reservation")?;
    let a = pending.group()?.ok_or("journal.format")?;
    let r = b.reservation.clone().ok_or("journal.reservation")?;
    if !(points::witness(root, &b.cut)? || here == &pending && points::witness(root, &pending)?) {
        return Err("journal.rollback".into());
    }
    let n = increment(p.generation)?;
    if p.committing != Some(n)
        || pending.position != increment(increment(b.cut.position)?)?
        || r.offset.checked_add(r.prepared).is_none_or(|s| s >= a.len)
        || (r.offset == 0) != (a.count == 1)
    {
        return Err("journal.reservation".into());
    }
    let path = pending.path(root)?;
    // Resolve a failed allocation on the original device before
    // appending the completion or publishing an abandonment witness.
    let segment = path.parent().ok_or("journal.path")?;
    let mut volume = storage::protect(root, 1 << 20)?;
    let present = storage::inspect(&path)?;
    let data = if present { read_bytes(&path)? } else { vec![] };
    if r.offset > 0
        && (b.cut.path(root)? != path
            || b.cut.group()?.is_none_or(|g| g.len != r.offset)
            || data.len() < r.offset
            || Sha256::digest(&data[..r.offset])[..] != b.cut.anchor)
    {
        return Err("journal.prefix".into());
    }
    let body_end = r.offset + r.prepared;
    if data.len() >= body_end && Sha256::digest(&data[r.offset..body_end])[..] != r.digest {
        return Err("journal.preparation".into());
    }
    if here == &pending && generation == n && data.len() >= body_end {
        let raw = &data[r.offset..body_end];
        let raw = if r.offset == 0 { header(raw)?.1 } else { raw };
        let (prep, tail) = unpack::<Prepare>(raw, 1)?;
        let (body, seal, expected) = prep.encode()?;
        if !tail.is_empty()
            || body != raw
            || prep.prior != b.cut
            || prep.owner != p.id
            || prep.generation != n
            || expected.epoch != pending.epoch
            || expected.position != pending.position
            || !seal.starts_with(&data[body_end..])
            || Sha256::new()
                .chain_update(&data[..body_end])
                .chain_update(&seal)
                .finalize()[..]
                != pending.anchor
        {
            return Err("journal.uncertain".into());
        }
        volume.allocate_at(segment, 1 << 20, |_| {
            append(&path, data.len(), &seal[data.len() - body_end..], false)
        })?;
        Segment::load(root, &p.id, &pending, false)?.records(&pending, n)?;
        let added = u64::try_from(a.len - r.offset)?;
        finish(p, pending, added)?;
        volume.allocate_at(root, 1 << 20, |_| {
            points::attest(root, p.journal.as_ref().unwrap())
        })?;
    } else if here == &b.cut && generation == p.generation && data.len() <= body_end {
        if present {
            let mark = Abandoned {
                prior: b.cut.clone(),
                reserved: pending,
                length: data.len(),
                digest: Sha256::digest(&data).into(),
            };
            volume.allocate_at(segment, 1 << 20, |_| {
                storage::json(&path.with_extension("aborted"), &mark, true)
            })?;
        }
        let b = p.journal.as_mut().unwrap();
        b.pending = None;
        b.rotate = true;
        b.reservation = None;
        p.committing = None;
    } else {
        return Err("journal.uncertain".into());
    }
    volume.allocate_at(root, 1 << 20, |_| {
        storage::json(&root.join("installation.json"), p, true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AccountId, DriveItemId, Profile, SyncStateStore};
    use revolution_drive_application::ports::{Intent, Journal};
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    fn current(root: &Path) -> Installation {
        storage::read(&root.join("installation.json")).unwrap()
    }

    #[test]
    fn rp05_falling_capacity_between_prepare_and_commit_or_footer_honors_sibling() {
        private_volume!();
        for mode in ["falling-journal", "falling-footer"] {
            let d = tempfile::tempdir().unwrap();
            let a = tempfile::tempdir_in(d.path()).unwrap();
            let b = tempfile::tempdir_in(d.path()).unwrap();
            let owner = AccountId::new("one");
            let first = Profile::initialize(a.path()).unwrap().0;
            let root = b.path();
            let state = Profile::initialize(root).unwrap().0;
            state.set_cursor(&owner, "before").unwrap();
            let mut p = current(root);
            let before = p.journal.as_ref().unwrap().cut.clone();
            let path = before.path(root).unwrap();
            let len = path.metadata().unwrap().len();
            FAULT.set(mode);
            drop(storage::admit(a.path(), 32 << 20, 1).unwrap());
            if mode == "falling-journal" {
                assert!(state.set_cursor(&owner, "blocked").is_err());
            } else {
                assert!(close(root, &mut p).is_err());
                assert_eq!(path.metadata().unwrap().len(), len);
            }
            assert_eq!(FAULT.get(), "fallen");
            assert_eq!(storage::reservations(root).unwrap(), (0, 32 << 20));
            assert_eq!(cut(&state.connection.lock().unwrap()).unwrap(), before);
            storage::admit(a.path(), 0, 1).unwrap().published(0);
            FAULT.set("");
            drop(state);
            let state = Profile::open(root).unwrap().0;
            assert_eq!(state.cursor(&owner).unwrap().as_deref(), Some("before"));
            state.set_cursor(&owner, "after").unwrap();
            assert_eq!(state.cursor(&owner).unwrap().as_deref(), Some("after"));
            state.check_dispatch().unwrap();
            first.check_dispatch().unwrap();
        }
    }

    // Build valid closed segments without simulating 65k separate durable
    // writes. The reader and the image replay below are the production paths.
    #[test]
    fn jv04_pinned_image_crosses_the_old_transaction_limit() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        state.create_backup().unwrap();
        let pinned = backup::snapshots(root, &["manual"]).unwrap().pop().unwrap();
        let (original, _) = backup::verified(&pinned, Kind::State, &state.lease.owner).unwrap();
        let mut p = current(root);
        let b = p.journal.as_mut().unwrap();
        let mut n = 0usize;
        while n <= WINDOW {
            let id = (1_000_000 + n).to_string();
            let start = b.cut.position + 2;
            let mut data = FORMAT.to_vec();
            data.extend(
                frame(
                    3,
                    &Header {
                        owner: p.id.clone(),
                        segment: id.clone(),
                        first: start - 1,
                        prior: b.cut.clone(),
                        predecessor: b.cut.link().unwrap(),
                        branch: false,
                    },
                )
                .unwrap(),
            );
            let mut hash = Sha256::new().chain_update(&data);
            for _ in 0..TARGET.min(WINDOW + 1 - n) {
                n += 1;
                p.generation += 1;
                let mut record = Prepare {
                    owner: p.id.clone(),
                    epoch: format!("2.{id}.{start}.00000000"),
                    prior: b.cut.clone(),
                    first: b.cut.position + 1,
                    transaction: n.to_string(),
                    generation: p.generation,
                    utc: 1,
                    technical: true,
                    changes: vec![Change {
                        table: 1,
                        row: 1,
                        before: None,
                        after: Some(vec![Field::Text("one".into())]),
                    }],
                };
                let (body, seal, _) = record.encode().unwrap();
                let len = data.len() + body.len() + seal.len();
                record.epoch = format!("2.{id}.{start}.{len:08}");
                let (body, seal, mut end) = record.encode().unwrap();
                hash.update(&body);
                hash.update(&seal);
                data.extend(body);
                data.extend(seal);
                assert_eq!(data.len(), len);
                end.anchor = hash.clone().finalize().into();
                b.cut = end;
            }
            let path = b.cut.path(root).unwrap();
            storage::directory(path.parent().unwrap(), true).unwrap();
            seal_segment(&path, &data, &b.cut.footer().unwrap()).unwrap();
            b.bytes += data.len() as u64;
        }
        b.rotate = true;
        points::attest(root, b).unwrap();
        assert_eq!(b.cut.position, 131074);
        assert!(room(b, 1, 0, 0).is_err());
        let mut owners = std::collections::BTreeSet::new();
        let mut copy = state.connection.lock().unwrap();
        assert_eq!(original.cut.unwrap().0, cut(&copy).unwrap());
        let started = std::time::Instant::now();
        let restored = restore(root, &p, &mut copy, false, &mut owners).unwrap();
        assert_eq!(restored, WINDOW + 1);
        assert_eq!(owners.len(), 1);
        assert_eq!(cut(&copy).unwrap(), p.journal.as_ref().unwrap().cut);
        let bytes = p.journal.as_ref().unwrap().bytes;
        println!(
            "JV04 tx={restored} bytes={bytes} replay_ms={}",
            started.elapsed().as_millis()
        );
        storage::json(&root.join("installation.json"), &p, true).unwrap();
        let started = std::time::Instant::now();
        points::checkpoint(&copy, root, &mut p, profile::now().unwrap(), false).unwrap();
        println!("JV04 checkpoint_ms={}", started.elapsed().as_millis());
        let b = p.journal.as_ref().unwrap();
        assert_eq!(b.active(), &b.cut);
        assert!(room(b, 1, 0, 0).is_ok());
        assert_eq!(b.floor.position, 0);
        let started = std::time::Instant::now();
        points::check(root, &p).unwrap();
        println!("JV04 audit_ms={}", started.elapsed().as_millis());
        drop(copy);
        state.set_cursor(&AccountId::new("one"), "next").unwrap();
        state.check_dispatch().unwrap();
        assert_eq!(current(root).journal.unwrap().cut.position, 131076);
        assert!(backup::verified(&pinned, Kind::State, &state.lease.owner).is_ok());
        backup::capture(
            &state.connection.lock().unwrap(),
            root,
            Kind::State,
            &p.id,
            "daily",
        )
        .unwrap();
        drop(state);
        let point = backup::snapshots(root, &["technical"])
            .unwrap()
            .pop()
            .unwrap()
            .with_extension("sqlite3");
        fs::write(&point, b"damaged").unwrap();
        fs::remove_file(root.join("state.sqlite3")).unwrap();
        assert!(Profile::open(root).is_err());
        let inventory = || {
            let mut inv = crate::checks::empty();
            inv.accounts.insert("one".into());
            inv
        };
        let mut review = crate::recovery::compare(root, inventory()).unwrap();
        assert_eq!(review.details().1, 0);
        review.acknowledge();
        review.approve(root, inventory()).unwrap();
        let active = Profile::open(root).unwrap().0;
        active.check_dispatch().unwrap();
        active
            .set_cursor(&AccountId::new("one"), "recovered")
            .unwrap();
        assert_eq!(current(root).journal.unwrap().floor.position, 0);
        backup::verified(&pinned, Kind::State, &p.id).unwrap();
        assert_eq!(fs::read(&point).unwrap(), b"damaged");
    }
    #[test]
    fn jv03_real_pairs_across_the_byte_threshold_include_the_footer() {
        private_volume!();
        for difference in [-1, 0, 1] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let s = Profile::initialize(root).unwrap().0;
            let mut connection = s.connection.lock().unwrap();
            let barrier = storage::lock(&root.join("locks/authority")).unwrap();
            barrier.try_lock().unwrap();
            let mut p = current(root);
            let mut first = None;
            for step in 1..=3 {
                let key = format!("account{step}");
                let prior = p.journal.as_ref().unwrap().cut.clone();
                let mut record = Prepare {
                    owner: p.id.clone(),
                    epoch: String::new(),
                    first: prior.position + 1,
                    prior,
                    transaction: step.to_string(),
                    generation: step,
                    utc: 1,
                    technical: true,
                    changes: vec![Change {
                        table: 1,
                        row: step,
                        before: None,
                        after: Some(vec![
                            Field::Text(key.clone()),
                            Field::Text("x".repeat(5 << 20)),
                        ]),
                    }],
                };
                if step == 3 {
                    let a = record.prior.group().unwrap().unwrap();
                    record.epoch = format!("2.{}.{}.{:08}", a.id, a.start, 0);
                    let (body, seal, _) = record.encode().unwrap();
                    let delta = LIMIT.checked_add_signed(difference).unwrap()
                        - (a.len + body.len() + seal.len() + FOOTER);
                    record.changes[0].after.as_mut().unwrap()[1] =
                        Field::Text("x".repeat((5 << 20) + delta));
                }
                let Field::Text(value) = &record.changes[0].after.as_ref().unwrap()[1] else {
                    unreachable!()
                };
                let tx = connection.transaction().unwrap();
                tx.execute(
                    "INSERT INTO cursors(account_id,cursor) VALUES(?1,?2)",
                    params![key, value],
                )
                .unwrap();
                schema::record_occupancy(&tx).unwrap();
                publish(tx, root, &mut p, record, None, None).unwrap();
                let b = p.journal.as_ref().unwrap();
                let path = b.cut.path(root).unwrap();
                let initial = first.get_or_insert_with(|| path.clone());
                if step < 3 {
                    assert_eq!(&path, initial);
                    assert!(!b.rotate);
                } else {
                    assert_eq!(path != *initial, difference > 0);
                    assert_eq!(b.rotate, difference == 0);
                    if difference < 0 {
                        close(root, &mut p).unwrap();
                    }
                    let actual = initial.metadata().unwrap().len();
                    if difference > 0 {
                        assert!(actual < LIMIT as u64);
                    } else {
                        assert_eq!(actual, LIMIT.checked_add_signed(difference).unwrap() as u64);
                    }
                    let b = p.journal.as_ref().unwrap();
                    assert_eq!(
                        b.cut.group().unwrap().unwrap().count,
                        if difference > 0 { 1 } else { 3 }
                    );
                    let mut seen = 0;
                    verify_chain(root, &p, &b.floor, |_| {
                        seen += 1;
                        Ok(())
                    })
                    .unwrap();
                    assert_eq!(seen, 3);
                }
            }
        }
    }
    #[test]
    fn jv03_exact_extent_rotation_and_snapshot_prefix() {
        private_volume!();
        assert!(fits(255, 1, LIMIT - FOOTER - 2));
        assert!(fits(255, 1, LIMIT - FOOTER - 1));
        assert!(!fits(255, 1, LIMIT - FOOTER));
        assert!(!fits(256, 0, 1));
        assert!(!fits(0, usize::MAX, 1));
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let s = Profile::initialize(root).unwrap().0;
        let owner = AccountId::new("one");
        for i in 1..=255 {
            s.set_cursor(&owner, &i.to_string()).unwrap();
        }
        let p = current(root);
        let at = p.journal.unwrap().cut;
        let before = read_bytes(&at.path(root).unwrap()).unwrap();
        let manifest = backup::capture(
            &s.connection.lock().unwrap(),
            root,
            Kind::State,
            &s.lease.owner,
            "manual",
        )
        .unwrap();
        s.set_cursor(&owner, "256").unwrap();
        let closed = current(root).journal.unwrap();
        let full = closed.cut;
        assert_eq!(
            closed.policy.added,
            fs::metadata(full.path(root).unwrap()).unwrap().len()
        );
        assert_eq!(full.path(root).unwrap(), at.path(root).unwrap());
        assert!(
            Segment::load(root, &s.lease.owner, &full, true)
                .unwrap()
                .closed
        );
        s.set_cursor(&owner, "257").unwrap();
        let p = current(root);
        assert_ne!(
            p.journal.as_ref().unwrap().cut.path(root).unwrap(),
            at.path(root).unwrap()
        );
        let after = read_bytes(&at.path(root).unwrap()).unwrap();
        assert!(after.starts_with(&before));
        let (meta, source) = backup::verified(&manifest, Kind::State, &p.id).unwrap();
        assert_eq!(meta.cut.unwrap().0, at);
        let candidate = root.join("replay.sqlite3");
        backup::copy(root, &source, &candidate).unwrap();
        let mut image = storage::connect(&candidate, false, false).unwrap();
        assert_eq!(
            restore(root, &p, &mut image, false, &mut Default::default()).unwrap(),
            2
        );
        assert_eq!(cut(&image).unwrap(), p.journal.unwrap().cut);
        s.check_dispatch().unwrap();
    }

    #[test]
    fn j7_process_barrier_rotation_and_interior_loss() {
        private_volume!();
        let owner = AccountId::new("one");
        if let Ok(mode) = std::env::var("RD_GROUP_CHILD") {
            let path = std::env::current_dir().unwrap();
            assert!(
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("rd-group-")
            );
            let s = Profile::open(&path).unwrap().0;
            let op = s.pending(&owner).unwrap().pop().unwrap();
            println!("reader-ready");
            std::io::stdout().flush().unwrap();
            let mut start = [0];
            std::io::stdin().read_exact(&mut start).unwrap();
            assert_eq!(s.dispatch(&op).is_ok(), mode == "healthy");
            return;
        }
        for mode in ["lost", "healthy"] {
            let tmp = tempfile::Builder::new()
                .prefix("rd-group-")
                .tempdir()
                .unwrap();
            let root = tmp.path();
            let s = Profile::initialize(root).unwrap().0;
            s.set_cursor(&owner, "one").unwrap();
            let at = current(root).journal.unwrap().cut;
            s.set_cursor(&owner, "two").unwrap();
            let op = s
                .enqueue(Intent::provider(
                    &owner,
                    "stream-create",
                    None,
                    Some(&DriveItemId::new("docs")),
                    "revision",
                ))
                .unwrap();
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "segments::group::tests::j7_process_barrier_rotation_and_interior_loss",
                    "--nocapture",
                ])
                .env("RD_GROUP_CHILD", mode)
                .current_dir(root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdout = BufReader::new(child.stdout.take().unwrap());
            assert!(
                stdout
                    .by_ref()
                    .lines()
                    .map_while(std::result::Result::ok)
                    .any(|l| l.contains("reader-ready"))
            );
            let mut p = current(root);
            {
                let lock = storage::lock(&root.join("locks/authority")).unwrap();
                lock.try_lock().unwrap();
                close(root, &mut p).unwrap();
            }
            s.set_cursor(&AccountId::new("two"), "next").unwrap();
            let path = at.path(root).unwrap();
            let bytes = read_bytes(&path).unwrap();
            if mode == "lost" {
                let mut changed = bytes.clone();
                changed[at.group().unwrap().unwrap().len + 16] ^= 1;
                fs::write(&path, changed).unwrap();
            }
            child.stdin.take().unwrap().write_all(b"!").unwrap();
            let mut rest = String::new();
            stdout.read_to_string(&mut rest).unwrap();
            assert!(child.wait().unwrap().success(), "{rest}");
            assert!(s.dispatch(&op).is_err());
            assert_eq!(
                s.pending(&owner).unwrap()[0].attempts,
                u32::from(mode == "healthy")
            );
            if mode == "lost" {
                assert!(root.join("maintenance.json").is_file());
                fs::write(path, bytes).unwrap();
                assert!(s.check_dispatch().is_err());
                drop(s);
                Profile::open(root).unwrap().0.check_dispatch().unwrap();
            }
        }
    }

    #[test]
    fn jv02_interrupted_append_preserves_committed_prefix() {
        private_volume!();
        for step in [
            "journal-before-reservation",
            "journal-seal-append",
            "journal-verified",
            "journal-witness",
            "journal-reserved",
            "journal-append",
            "journal-flushed",
            "commit",
            "journal-seal",
            "journal-published",
            "journal-marker",
        ] {
            let tmp = tempfile::Builder::new()
                .prefix("rd-worker-")
                .tempdir()
                .unwrap();
            let root = tmp.path();
            let s = Profile::initialize(root).unwrap().0;
            let owner = AccountId::new("one");
            s.set_cursor(&owner, "old").unwrap();
            let path = current(root).journal.unwrap().cut.path(root).unwrap();
            let prefix = read_bytes(&path).unwrap();
            drop(s);
            crate::checks::kill_at(root, step);
            let s = Profile::open(root).unwrap().0;
            let committed = matches!(
                step,
                "commit"
                    | "journal-seal"
                    | "journal-seal-append"
                    | "journal-verified"
                    | "journal-witness"
                    | "journal-published"
                    | "journal-marker"
            );
            assert_eq!(
                s.cursor(&owner).unwrap().as_deref(),
                Some(if committed { "new" } else { "old" })
            );
            s.set_cursor(&owner, "resumed").unwrap();
            assert!(read_bytes(&path).unwrap().starts_with(&prefix));
            s.check_dispatch().unwrap();
        }
    }
    #[test]
    fn j7_interrupted_first_directory_footer_and_capture_continue_once() {
        private_volume!();
        for step in [
            "journal-directory",
            "journal-created",
            "journal-closing",
            "journal-closed",
            "point-verified",
            "point-published",
        ] {
            let tmp = tempfile::Builder::new()
                .prefix("rd-worker-")
                .tempdir()
                .unwrap();
            let root = tmp.path();
            drop(Profile::initialize(root).unwrap());
            crate::checks::kill_at(root, step);
            let state = Profile::open(root).unwrap().0;
            let owner = AccountId::new("one");
            let expected = match step {
                "journal-directory" | "journal-created" => None,
                "journal-closing" | "journal-closed" => Some("1"),
                _ => Some("8"),
            };
            assert_eq!(state.cursor(&owner).unwrap().as_deref(), expected);
            state.set_cursor(&owner, "resumed").unwrap();
            state.check_dispatch().unwrap();
            drop(state);
            let reopened = Profile::open(root).unwrap().0;
            assert_eq!(reopened.cursor(&owner).unwrap().as_deref(), Some("resumed"));
            reopened.check_dispatch().unwrap();
        }
    }

    #[test]
    fn jv01_fixed_header_rejects_foreign_types_and_incomplete_or_reordered_segments() {
        private_volume!();
        let hex = "52444a000200000052444a000100000003014b000000014101310201300000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000ce8ba74893a0ff414bbea843f414ba8e4e4918b38871f6b0a377cc8b9651bc3e";
        let bytes: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|p| u8::from_str_radix(&hex[p..p + 2], 16).unwrap())
            .collect();
        let (h, tail) = header(&bytes).unwrap();
        assert_eq!(
            (&*h.owner, &*h.segment, h.first, h.prior.position, h.branch),
            ("A", "1", 1, 0, false)
        );
        assert!(tail.is_empty());
        assert_eq!([FORMAT.to_vec(), frame(3, &h).unwrap()].concat(), bytes);
        for i in 0..bytes.len() {
            let mut corrupted = bytes.clone();
            corrupted[i] ^= 0x40;
            assert!(header(&corrupted).is_err());
            assert!(header(&bytes[..i]).is_err());
        }
        let mut oversized = bytes.clone();
        oversized[18..22].fill(0xff);
        assert!(header(&oversized).is_err());
        assert!(header(&[FORMAT.to_vec(), frame(9, &h).unwrap()].concat()).is_err());
        let mut bad = h;
        bad.first += 2;
        assert!(header(&[FORMAT.to_vec(), frame(3, &bad).unwrap()].concat()).is_err());
        bad.first = 1;
        bad.predecessor[7] ^= 1;
        assert!(header(&[FORMAT.to_vec(), frame(3, &bad).unwrap()].concat()).is_err());
    }
    #[test]
    fn up07_legacy_unassigned_attempt_survives_upgrade_and_loss_without_guessing_an_id() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        state.create_backup().unwrap();
        let mut p = current(root);
        let b = p.journal.as_mut().unwrap();
        let mut c = state.connection.lock().unwrap();
        let tx = c.transaction().unwrap();
        tx.execute_batch("INSERT INTO operations(operation_id,account_id,drive_id,parent_id,intent,path,revision,digest,provider_name,phase,attempts) VALUES('legacy','one','root','parent','create','duplicate','source:123:4:1','digest','duplicate','uncertain',1);
        INSERT INTO upload_budget(operation_id,rounds,writes,reason) VALUES('legacy',1,1,'unconfirmed');").unwrap();
        let prep = Prepare {
            owner: p.id.clone(),
            epoch: b.cut.epoch.clone(),
            prior: b.cut.clone(),
            first: 1,
            transaction: "123".into(),
            generation: 1,
            utc: 1,
            technical: false,
            changes: take_delta(&tx).unwrap(),
        };
        assert!(prep.changes.iter().any(|change| change.table == 3));
        let (body, seal, end) = prep.encode().unwrap();
        let path = end.path(root).unwrap();
        storage::directory(path.parent().unwrap(), true).unwrap();
        seal_segment(&path, &body, &seal).unwrap();
        let original = read_bytes(&path).unwrap();
        b.rotate = false;
        b.cut = end.clone();
        b.bytes = original.len() as u64;
        p.generation = 1;
        let mut old = serde_json::to_value(&p).unwrap();
        for field in ["format2", "closing", "reservation", "policy"] {
            old["journal"].as_object_mut().unwrap().remove(field);
        }
        tx.execute_batch("UPDATE identity SET generation=1;")
            .unwrap();
        schema::record_occupancy(&tx).unwrap();
        end.save(&tx).unwrap();
        tx.commit().unwrap();
        drop(c);
        storage::json(&root.join("installation.json"), &old, true).unwrap();
        drop(state);
        let s = Profile::open(root).unwrap().0;
        let status = s.uploads().unwrap().remove(0);
        let op = status.operation;
        assert_eq!((status.writes, status.probes), (1, 0));
        assert!(op.planned.is_none());
        assert_eq!(op.phase, "uncertain");
        for name in ["twin-one", "twin-two"] {
            assert!(s.bind(&op, &DriveItemId::new(name)).is_err());
        }
        assert!(s.dispatch(&op).is_err());
        assert_eq!(s.uploads().unwrap()[0].writes, 1);
        drop(s);
        fs::remove_file(root.join("state.sqlite3")).unwrap();
        assert!(Profile::open(root).is_err());
        let inventory = || {
            let mut input = crate::checks::empty();
            input.accounts.insert("one".into());
            input
        };
        let mut review = crate::recovery::compare(root, inventory()).unwrap();
        assert_eq!(review.recovered_creates(), 0);
        assert!(
            review
                .rows()
                .iter()
                .any(|r| r.reason == Some("review-operation"))
        );
        review.acknowledge();
        assert!(!review.ready());
        assert!(review.approve(root, inventory()).is_err());
        assert_eq!(read_bytes(&path).unwrap(), original);
    }
    #[test]
    fn jv01_mixed_format_and_in_file_rollback() {
        private_volume!();
        mixed_rollback(false);
    }
    #[test]
    fn j7_mixed_downgrade_after_dispatch_without_live_database() {
        private_volume!();
        mixed_rollback(true);
    }
    fn mixed_rollback(lost_database: bool) {
        let tmp = tempfile::Builder::new()
            .prefix("rd-worker-")
            .tempdir()
            .unwrap();
        let root = tmp.path();
        let state = Profile::initialize(root).unwrap().0;
        state.create_backup().unwrap();
        let mut p = current(root);
        let b = p.journal.as_mut().unwrap();
        let prep = Prepare {
            owner: p.id.clone(),
            epoch: b.cut.epoch.clone(),
            prior: b.cut.clone(),
            first: 1,
            transaction: "123".into(),
            generation: 1,
            utc: 1,
            technical: true,
            changes: vec![Change {
                table: 1,
                row: 1,
                before: None,
                after: Some(vec![Field::Text("one".into())]),
            }],
        };
        let (body, seal, end) = prep.encode().unwrap();
        let path = end.path(root).unwrap();
        // Recreate the legacy layout, including the directory owned by v1.
        storage::directory(path.parent().unwrap(), true).unwrap();
        seal_segment(&path, &body, &seal).unwrap();
        let original = read_bytes(&path).unwrap();
        b.rotate = false;
        b.cut = end.clone();
        b.bytes = original.len() as u64;
        p.generation = 1;
        let mut old = serde_json::to_value(&p).unwrap();
        for field in ["format2", "closing", "reservation", "policy"] {
            old["journal"].as_object_mut().unwrap().remove(field);
        }
        let marker = root.join("installation.json");
        storage::json(&marker, &old, true).unwrap();
        {
            let c = state.connection.lock().unwrap();
            c.execute_batch(
                "INSERT INTO cursors VALUES('one','value'); UPDATE identity SET generation=1;",
            )
            .unwrap();
            schema::record_occupancy(&c).unwrap();
            end.save(&c).unwrap();
        }
        drop(state);
        let legacy = fs::read(&marker).unwrap();
        // An older live client owns a shared profile lease until it exits.
        let running = storage::lease(root, false).unwrap();
        running.try_lock_shared().unwrap();
        assert!(Profile::open(root).is_err());
        assert_eq!(fs::read(&marker).unwrap(), legacy);
        assert_eq!(read_bytes(&path).unwrap(), original);
        drop(running);
        crate::checks::kill_at(root, "journal-upgrade");
        let state = Profile::open(root).unwrap().0;
        let owner = AccountId::new("one");
        let b = current(root).journal.unwrap();
        assert_eq!(b.active(), &end);
        assert_eq!(b.active_size().unwrap(), 0);
        assert_eq!(b.floor.position, 0);
        assert_eq!(backup::snapshots(root, &["manual"]).unwrap().len(), 1);
        state.set_cursor(&owner, "two").unwrap();
        let p = current(root);
        assert!(p.journal.as_ref().unwrap().format2);
        let at = p.journal.unwrap().cut;
        assert_eq!(read(root, &p.id, &at, 2).unwrap().prior, end);
        assert_eq!(original, read_bytes(&path).unwrap());
        assert_eq!(
            &read_bytes(&at.path(root).unwrap()).unwrap()[..8],
            &[82, 68, 74, 0, 2, 0, 0, 0]
        );
        if lost_database {
            FAULT.set("rotate");
            let mut intent = Intent::provider(
                &owner,
                "stream-create",
                None,
                Some(&DriveItemId::new("parent")),
                "one",
            );
            intent.revision = "4:1".into();
            intent.stage = Some("stage".into());
            intent.digest = Some("digest".into());
            let op = state.enqueue(intent).unwrap();
            let assigned = state.bind(&op, &DriveItemId::new("reserved")).unwrap();
            state.dispatch(&assigned).unwrap();
            FAULT.set("");
            assert_eq!(state.uploads().unwrap()[0].writes, 1);
            let witness = fs::read(root.join("journal-head.json")).unwrap();
            let later = current(root).journal.unwrap().cut.path(root).unwrap();
            assert_ne!(later, at.path(root).unwrap());
            let bytes = fs::read(&later).unwrap();
            drop(state);
            fs::write(&marker, &legacy).unwrap();
            fs::remove_file(root.join("state.sqlite3")).unwrap();
            assert!(Profile::open(root).is_err());
            assert_eq!(fs::read(root.join("journal-head.json")).unwrap(), witness);
            assert_eq!(fs::read(later).unwrap(), bytes);
            assert_eq!(read_bytes(&path).unwrap(), original);
            assert!(
                crate::recovery::Incident::status(root)
                    .unwrap()
                    .unwrap()
                    .restored_commits
                    .is_none()
            );
            return;
        }
        let old = fs::read(&marker).unwrap();
        state.set_cursor(&owner, "three").unwrap();
        state.check_dispatch().unwrap();
        assert_eq!(
            at.path(root).unwrap(),
            current(root).journal.unwrap().cut.path(root).unwrap()
        );
        drop(state);
        fs::write(&marker, old).unwrap();
        assert!(tail(root, &current(root)).is_err());
        assert!(Profile::open(root).is_err());
    }
}
