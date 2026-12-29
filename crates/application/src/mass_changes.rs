//! Count an observation batch once, independently of dispatch and presentation.
use crate::ports::PortError;
use revolution_drive_domain::{AccountId, DriveItemId};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Stable installation marker codes. A move alone has no rename threshold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Change {
    Addition = 0,
    Replacement = 1,
    Deletion = 2,
    Rename = 3,
    Extension = 4,
    Move = 5,
}

const KINDS: [Change; 6] = [
    Change::Addition,
    Change::Replacement,
    Change::Deletion,
    Change::Rename,
    Change::Extension,
    Change::Move,
];

impl Change {
    pub(crate) fn movement(from: &Path, to: &Path) -> Self {
        Self::names(
            from.file_name().unwrap_or_default().as_encoded_bytes(),
            to.file_name().unwrap_or_default().as_encoded_bytes(),
        )
    }

    /// Provider names are single components, even when they contain slashes.
    pub(crate) fn provider_movement(from: &str, to: &str) -> Self {
        Self::names(from.as_bytes(), to.as_bytes())
    }

    fn names(from: &[u8], to: &[u8]) -> Self {
        fn extension(name: &[u8]) -> Option<&[u8]> {
            // A leading dot alone does not start a suffix. A second dot
            // can be the separator, even immediately after the first.
            if name == b".." {
                return None;
            }
            let dot = name.iter().rposition(|b| *b == b'.')?;
            (dot != 0).then_some(&name[dot + 1..])
        }
        if from == to {
            Self::Move
        } else if extension(from) != extension(to) {
            Self::Extension
        } else {
            Self::Rename
        }
    }

    fn includes(self, kind: Self) -> bool {
        self == kind || (self == Self::Extension && kind == Self::Rename)
    }
}

/// Domain-separated identities. Neither the visible path nor a parent folder
/// substitutes for the drive root. The journal adds its account at observation.
#[derive(Clone)]
pub struct MassFile {
    fingerprint: [u8; 32],
    pub drive: String,
    pub namespace: String,
    pub identity: String,
    pub member: Option<(String, String)>,
    /// Current provider evidence, independent of the last synchronized pair.
    pub provider: Option<(String, String)>,
    /// Immediate containing folder, using a provider identity across clients.
    pub folder: Option<String>,
    pub plan: Option<std::sync::Arc<PlannedChange>>,
}

impl PartialEq for MassFile {
    fn eq(&self, other: &Self) -> bool {
        self.fingerprint == other.fingerprint
    }
}
impl Eq for MassFile {}

/// Private coordinates at discovery. Never a dispatch capability. A folder
/// operation shares one description across all of its counted descendants.
#[derive(Clone)]
pub struct PlannedChange {
    /// The drive of the operation. Each member still carries its own root.
    pub origin: Option<String>,
    /// Commitment to the exact observed versions for this step, independent
    /// of traversal order and duplicate discoveries.
    pub members: Option<[u8; 32]>,
    /// Native identity of a parent whose Drive creation is still pending.
    pub local_parent: Option<(u64, u64)>,
    pub local_source: Option<(crate::ports::LocalMetadata, String)>,
    /// One manifest per plan, never per file or per category.
    pub manifest: Option<std::sync::Arc<str>>,
    pub complete: bool,
    pub action: String,
    pub incoming: bool,
    pub item: Option<String>,
    pub parent: Option<String>,
    pub from: String,
    pub to: String,
    pub source: String,
    pub target: String,
    pub name: Option<String>,
}

impl PlannedChange {
    pub fn with_members(mut self, files: &[(MassFile, Change)]) -> Self {
        let mut keys = std::collections::BTreeSet::<[u8; 32]>::new();
        for (file, kind) in files {
            let mut item = Sha256::new();
            item.update(file.fingerprint);
            item.update([*kind as u8]);
            for value in [
                file.folder.as_ref(),
                file.member.as_ref().map(|m| &m.0),
                file.member.as_ref().map(|m| &m.1),
                file.provider.as_ref().map(|m| &m.0),
                file.provider.as_ref().map(|m| &m.1),
            ] {
                if let Some(value) = value {
                    item.update([1]);
                    item.update((value.len() as u64).to_be_bytes());
                    item.update(value.as_bytes());
                } else {
                    item.update([0]);
                }
            }
            keys.insert(item.finalize().into());
        }
        let mut batch = Sha256::new();
        for key in keys {
            batch.update(key);
        }
        // A replacement may move across drives. Derive the operation root
        // from the moving side, independently of the order of its members.
        self.origin = files
            .iter()
            .find(|(_, kind)| self.action != "stream-replace" || *kind != Change::Deletion)
            .map(|(file, _)| file.drive.clone());
        self.members = Some(batch.finalize().into());
        self
    }

    pub fn intent(i: &crate::ports::Intent) -> Self {
        let tree = i.digest.as_deref().filter(|d| d.starts_with("tree\n"));
        let commitment =
            tree.map(|data| format!("tree-sha256/{:x}", Sha256::digest(data.as_bytes())));
        Self {
            origin: None,
            members: None,
            local_parent: None,
            local_source: None,
            manifest: tree.map(Into::into),
            complete: true,
            action: i.action.clone(),
            incoming: matches!(
                i.action.as_str(),
                "move-local" | "remove-local" | "mkdir-local" | "download" | "review-copy"
            ),
            item: i.item.as_ref().map(ToString::to_string),
            parent: i.parent.as_ref().map(ToString::to_string),
            from: i
                .stage
                .clone()
                .or_else(|| i.item.as_ref().map(ToString::to_string))
                .unwrap_or_default(),
            to: i.path.to_string_lossy().into_owned(),
            source: format!(
                "{:?}/{:?}/{:?}/{}",
                i.source,
                commitment.as_ref().or(i.digest.as_ref()),
                i.version,
                i.revision
            ),
            target: format!(
                "{:?}/{:?}/{:?}/{}",
                i.replacement, i.parent, i.route, i.revision
            ),
            name: i.provider_name.clone(),
        }
    }
}

impl MassFile {
    fn new(drive: &str, domain: &str, parts: &[&str]) -> Result<Self, PortError> {
        if drive.is_empty() || parts.iter().any(|part| part.is_empty()) {
            return Err(PortError::isolation());
        }
        let mut digest = Sha256::new();
        for part in [drive, domain].into_iter().chain(parts.iter().copied()) {
            digest.update((part.len() as u64).to_be_bytes());
            digest.update(part.as_bytes());
        }
        Ok(Self {
            fingerprint: digest.finalize().into(),
            drive: drive.into(),
            namespace: domain.into(),
            identity: parts.join(":"),
            member: None,
            provider: None,
            folder: None,
            plan: None,
        })
    }
    pub fn item(drive: &str, id: &DriveItemId) -> Result<Self, PortError> {
        Self::new(drive, "item", &[id.as_str()])
    }
    pub(crate) fn stage(drive: &str, key: &str) -> Result<Self, PortError> {
        Self::new(drive, "stage", &[key])
    }
    pub(crate) fn local(drive: &str, device: u64, inode: u64) -> Result<Self, PortError> {
        if inode == 0 {
            return Err(PortError::isolation());
        }
        Self::new(drive, "local", &[&device.to_string(), &inode.to_string()])
    }
    pub(crate) fn copy(drive: &str, id: &DriveItemId, evidence: &str) -> Result<Self, PortError> {
        Self::new(drive, "review-copy", &[id.as_str(), evidence])
    }
    pub fn tag(&self, owner: &AccountId) -> String {
        let hash = Sha256::new()
            .chain_update(self.fingerprint)
            .chain_update(owner.as_str())
            .finalize();
        format!("v1:{hash:x}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    All,
    Content,
    Deletions,
    Renames,
    Extensions,
}

use Rule::*;
const RULES: [(Rule, usize, u64); 5] = [
    (All, 200, 60),
    (Content, 100, 30),
    (Deletions, 50, 30),
    (Renames, 100, 30),
    (Extensions, 30, 30),
];
pub const TOTAL_WINDOW: u64 = RULES[0].2;
impl Rule {
    fn matches(self, change: Change) -> bool {
        match self {
            All => true,
            Content => change == Change::Replacement,
            Deletions => change == Change::Deletion,
            Renames => change.includes(Change::Rename),
            Extensions => change == Change::Extension,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleCount {
    pub rule: Rule,
    pub count: usize,
    pub threshold: usize,
    pub seconds: u64,
}
impl RuleCount {
    pub fn reached(self) -> bool {
        self.count >= self.threshold
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    /// Distinct files per category in the combined observation window.
    pub categories: [usize; 6],
    /// In RULES order, each within its own window.
    pub by_rule: [usize; 5],
}
impl Counts {
    pub fn total(&self) -> usize {
        self.by_rule[0]
    }
    pub fn rules(&self) -> [RuleCount; 5] {
        std::array::from_fn(|i| {
            let (rule, threshold, seconds) = RULES[i];
            RuleCount {
                rule,
                count: self.by_rule[i],
                threshold,
                seconds,
            }
        })
    }
    pub fn triggered(&self) -> bool {
        self.rules().into_iter().any(RuleCount::reached)
    }
}

/// A positive creation receipt can rekey an addition and the movement
/// of the same local source. Preserve the time of each observation.
/// A planned ID alone is never evidence of a successful upload.
pub struct ConfirmedAddition {
    old: String,
    new: String,
    mirror_create: bool,
}

impl ConfirmedAddition {
    pub fn from_receipt(
        intent: &crate::ports::Intent,
        result: &DriveItemId,
        local: Option<&crate::ports::LocalMetadata>,
    ) -> Result<Option<Self>, PortError> {
        let drive = &intent.drive;
        let local_file = |meta: &crate::ports::LocalMetadata| {
            if meta.is_dir {
                return Err(PortError::isolation());
            }
            MassFile::local(drive, meta.device, meta.inode)
        };
        let (old, new) = match (intent.action.as_str(), local) {
            ("review-copy", Some(meta)) => (
                MassFile::copy(drive, result, &intent.revision)?,
                local_file(meta)?,
            ),
            ("create", Some(meta)) if intent.local_source() == Some(meta.inode) => {
                (local_file(meta)?, MassFile::item(drive, result)?)
            }
            ("stream-create", _) => {
                let Some(key) = intent.stage.as_deref() else {
                    return Ok(None);
                };
                (MassFile::stage(drive, key)?, MassFile::item(drive, result)?)
            }
            _ => return Ok(None),
        };
        Ok(Some(Self {
            old: old.tag(&intent.account),
            new: new.tag(&intent.account),
            mirror_create: intent.action == "create",
        }))
    }

    pub fn apply(self, rows: &mut [Observation]) {
        for (key, code, _) in rows {
            if *key == self.old
                && (*code == Change::Addition as u8
                    || (self.mirror_create && *code == Change::Move as u8))
            {
                key.clone_from(&self.new);
            }
        }
    }
}

pub type Observation = (String, u8, u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Incomplete {
    Identity,
    Clock,
    Kind,
    LegacyWindow,
}

fn validate(row: &Observation, now: u64) -> Result<(Change, u64), Incomplete> {
    if row.0.is_empty() {
        return Err(Incomplete::Identity);
    }
    let kind = *KINDS.get(usize::from(row.1)).ok_or(Incomplete::Kind)?;
    Ok((kind, now.checked_sub(row.2).ok_or(Incomplete::Clock)?))
}

/// Keep the newest sighting per file and category. Validate before expiry or
/// deduplication so a later valid row cannot conceal inconsistent evidence.
pub fn merge(
    history: &[Observation],
    owner: &AccountId,
    changes: &[(MassFile, Change)],
    now: u64,
) -> Result<Vec<Observation>, Incomplete> {
    if owner.as_str().is_empty() {
        return Err(Incomplete::Identity);
    }
    let mut latest = BTreeMap::new();
    let mut legacy = false;
    for row @ (key, kind, time) in history {
        let (_, age) = validate(row, now)?;
        let hex = key.strip_prefix("v1:").unwrap_or(key);
        if hex.len() != 64
            || !hex
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return Err(Incomplete::Identity);
        }
        if age <= TOTAL_WINDOW {
            legacy |= !key.starts_with("v1:");
            let entry = latest.entry((key.clone(), *kind)).or_insert(*time);
            *entry = (*entry).max(*time);
        }
    }
    // Old hashes omit the drive. Wait out the remaining window without
    // discarding evidence, inventing aliases or counting both formats.
    if legacy {
        return Err(Incomplete::LegacyWindow);
    }
    for (file, change) in changes {
        latest.insert((file.tag(owner), *change as u8), now);
    }
    Ok(latest
        .into_iter()
        .map(|((key, kind), time)| (key, kind, time))
        .collect())
}

pub fn evaluate(history: &[Observation], now: u64) -> Result<Counts, Incomplete> {
    let mut categories: [BTreeSet<&str>; 6] = Default::default();
    let mut rules: [BTreeSet<&str>; 5] = Default::default();
    for row in history {
        let (change, age) = validate(row, now)?;
        if age <= TOTAL_WINDOW {
            for kind in KINDS {
                if change.includes(kind) {
                    categories[kind as usize].insert(&row.0);
                }
            }
        }
        for (files, (rule, _, seconds)) in rules.iter_mut().zip(RULES) {
            if age <= seconds && rule.matches(change) {
                files.insert(&row.0);
            }
        }
    }
    Ok(Counts {
        categories: categories.map(|g| g.len()),
        by_rule: rules.map(|g| g.len()),
    })
}

/// Boolean callers must stop on incomplete evidence as well as a reached limit.
pub fn mass_limit(history: &[Observation], now: u64) -> bool {
    !matches!(evaluate(history,now),Ok(counts) if !counts.triggered())
}

/// A missing explanation never means the installation is free to resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MassStatus {
    Alarm(Counts),
    Unavailable,
}

#[cfg(test)]
mod tests {
    use super::*;
    use Change::*;

    fn rows(count: usize, change: Change, at: u64) -> Vec<Observation> {
        (0..count)
            .map(|id| (id.to_string(), change as u8, at))
            .collect()
    }

    #[test]
    fn inclusive_rule_boundaries_and_overlapping_files() {
        for (kind, rule, threshold, seconds) in [
            (Replacement, Content, 100, 30),
            (Deletion, Deletions, 50, 30),
            (Rename, Renames, 100, 30),
            (Extension, Extensions, 30, 30),
            (Addition, All, 200, 60),
        ] {
            for n in [threshold - 1, threshold, threshold + 1] {
                let mut events = rows(n, kind, 100);
                events.extend(vec![events[0].clone(); 40]);
                for age in [0, seconds - 1, seconds, seconds + 1] {
                    let result = evaluate(&events, 100 + age).unwrap();
                    let actual = result.rules().into_iter().find(|r| r.rule == rule).unwrap();
                    assert_eq!((actual.threshold, actual.seconds), (threshold, seconds));
                    assert_eq!(actual.count, if age <= seconds { n } else { 0 });
                    let alarm = n >= threshold && age <= seconds;
                    assert_eq!(actual.reached(), alarm);
                    assert_eq!(mass_limit(&events, 100 + age), alarm);
                    assert_eq!(result.total(), if age <= 60 { n } else { 0 });
                }
            }
        }
        let mut events = rows(99, Rename, 70);
        events.push(("last".into(), Extension as u8, 100));
        events.extend(vec![events.last().unwrap().clone(); 40]);
        let result = evaluate(&events, 100).unwrap();
        assert_eq!(result.by_rule, [100, 0, 0, 100, 1]);
        assert_eq!(result.categories, [0, 0, 0, 100, 1, 0]);
        assert_eq!(
            result
                .rules()
                .into_iter()
                .filter(|r| r.reached())
                .map(|r| r.rule)
                .collect::<Vec<_>>(),
            [Renames]
        );
        assert_eq!(evaluate(&events, 101).unwrap().by_rule, [100, 0, 0, 1, 1]);
    }

    #[test]
    fn separate_windows_and_simultaneous_causes() {
        let mut events = rows(200, Move, 40);
        events.extend(rows(100, Replacement, 70));
        events.extend(rows(50, Deletion, 70));
        events.extend(rows(100, Rename, 70));
        events.extend(rows(30, Extension, 70));
        events.extend(rows(1, Addition, 41));
        let result = evaluate(&events, 100).unwrap();
        assert_eq!(result.categories, [1, 100, 50, 100, 30, 200]);
        assert_eq!(result.by_rule, [200, 100, 50, 100, 30]);
        assert!(result.rules().into_iter().all(RuleCount::reached));
        let later = evaluate(&events, 101).unwrap();
        assert_eq!(later.categories, [1, 100, 50, 100, 30, 0]);
        assert_eq!(later.by_rule, [100, 0, 0, 0, 0]);
        assert_eq!(evaluate(&events, 131).unwrap().total(), 0);
    }

    #[test]
    fn local_and_provider_extensions_use_the_same_last_dot() {
        for (from, to, change) in [
            ("..txt", "..enc", Extension),
            ("..txt", "other.txt", Rename),
            (".hidden", ".other", Rename),
            (".hidden", ".hidden.txt", Extension),
            ("a.", "a", Extension),
            ("résumé.txt", "résumé.enc", Extension),
            ("a.tar.gz", "b.txt.gz", Rename),
            ("same", "same", Move),
        ] {
            assert_eq!(Change::movement(Path::new(from), Path::new(to)), change);
            assert_eq!(Change::provider_movement(from, to), change);
            assert_eq!(
                change == Extension,
                Path::new(from).extension() != Path::new(to).extension()
            );
        }
        let events = rows(30, Change::provider_movement("..txt", "..enc"), 10);
        let counts = evaluate(&events, 40).unwrap();
        assert_eq!(counts.by_rule, [30, 0, 0, 30, 30]);
        assert!(counts.triggered());
    }

    #[test]
    fn names_stages_and_scoped_identities() {
        for (to, kind) in [
            ("b/report.txt", Move),
            ("b/new.txt", Rename),
            ("a/report.pdf", Extension),
        ] {
            assert_eq!(
                Change::movement(Path::new("a/report.txt"), Path::new(to)),
                kind
            );
        }
        assert_eq!(Change::provider_movement("a/b.txt", "b.txt"), Rename);
        assert_eq!(Change::provider_movement("a.b/c", "c"), Extension);
        assert_eq!(Change::provider_movement(".hidden", "plain"), Rename);
        let id = DriveItemId::new("same");
        let account = AccountId::new("one");
        let other = AccountId::new("two");
        let files = [
            MassFile::item("d1", &id).unwrap(),
            MassFile::item("d2", &id).unwrap(),
            MassFile::item("d1", &DriveItemId::new("other")).unwrap(),
            MassFile::local("d1", 1, 7).unwrap(),
            MassFile::local("d1", 2, 7).unwrap(),
            MassFile::stage("d1", "same").unwrap(),
            MassFile::copy("d1", &id, "same").unwrap(),
        ];
        let changes = files.map(|f| (f, Addition));
        let first = merge(&[], &account, &changes, 1).unwrap();
        let repeated = merge(&first, &account, &changes, 2).unwrap();
        let both = merge(&repeated, &other, &changes, 2).unwrap();
        assert_eq!(evaluate(&both, 62).unwrap().total(), 14);
        assert!(MassFile::item("", &id).is_err());
        assert!(MassFile::local("d1", 1, 0).is_err());
        assert!(MassFile::stage("d1", "").is_err());
    }

    #[test]
    fn inconsistent_evidence_never_allows_a_write() {
        let owner = AccountId::new("owner");
        let valid = MassFile::stage("d", "key").unwrap().tag(&owner);
        for (row, reason) in [
            ((valid.clone(), 255, 1), Incomplete::Kind),
            ((valid.clone(), 0, 101), Incomplete::Clock),
            ((String::new(), 0, 100), Incomplete::Identity),
        ] {
            let history = [row, (valid.clone(), 0, 100)];
            assert_eq!(evaluate(&history, 100), Err(reason));
            assert_eq!(merge(&history, &owner, &[], 100), Err(reason));
            assert!(mass_limit(&history, 100));
        }
        let legacy = [("a".repeat(64), 0, 40)];
        assert_eq!(
            merge(&legacy, &owner, &[], 100),
            Err(Incomplete::LegacyWindow)
        );
        assert!(merge(&legacy, &owner, &[], 101).unwrap().is_empty());
        let repeated = [(valid.clone(), 0, 99), (valid, 0, 50)];
        assert_eq!(merge(&repeated, &owner, &[], 100).unwrap(), repeated[..1]);
    }
}
