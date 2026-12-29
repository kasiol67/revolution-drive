//! Private notification state. A desktop target is never a filename or an account.
use super::{SqliteSyncState, UploadStatus, profile, storage};
use revolution_drive_application::ports::PortError;
use revolution_drive_domain::AccountId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Category {
    Pending,
    Offline,
    Transfer,
    Unconfirmed,
    Download,
    Conflict,
    Deletions,
    SignIn,
    Storage,
    Mount,
    Schedule,
    Mass,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub account: String,
    pub category: Category,
    pub path: String,
    pub upload: Option<UploadStatus>,
    proof: String,
}
impl Issue {
    pub fn protection(&self) -> bool {
        self.category == Category::Storage
            && self.account.is_empty()
            && (self.proof == hash("protection") || self.proof == hash("maintenance"))
    }
    pub fn parent_permission(&self) -> bool {
        self.allocation() && self.proof.starts_with("allocation-parent-")
    }
    pub fn allocation(&self) -> bool {
        self.category == Category::Transfer
            && self.upload.is_none()
            && self.proof.starts_with("allocation-")
    }
}
#[derive(Debug, Default)]
pub struct View {
    pub issues: Vec<Issue>,
    pub protection_targets: BTreeSet<String>,
    pub notices: Vec<(String, String, Category, usize)>,
    pub withdraw: Vec<String>,
    pub stale: bool,
    pub reminder: u32,
}
#[derive(Clone, Copy)]
pub enum Request<'a> {
    Inspect,
    Poll(bool),
    Open(Option<&'a str>),
    Resolve(Option<&'a str>),
    Acknowledge(Option<&'a str>, &'a [Issue]),
    SetReminder(u32),
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Group {
    owner: String,
    category: Category,
    id: String,
    target: String,
    proofs: BTreeSet<String>,
    seen: BTreeSet<String>,
    first: Option<u64>,
    last: u64,
    visible: bool,
}
#[derive(Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Ledger {
    profile: String,
    #[serde(default)]
    revision: String,
    groups: Vec<Group>,
    #[serde(default)]
    withdrawn: BTreeSet<String>,
    signals: BTreeMap<String, Category>,
    #[serde(default)]
    refresh: BTreeMap<String, Category>,
    #[serde(default)]
    files: BTreeMap<String, Vec<(String, String)>>,
    reminder: u32,
}

fn due(policy: u32, first: u64, last: u64, now: u64) -> bool {
    let elapsed = now.saturating_sub(first);
    let at = match policy {
        0 => match elapsed {
            0..300 => return false,
            300..1800 => 300,
            1800..3600 => 1800,
            _ => 3600 + (elapsed - 3600) / 14400 * 14400,
        },
        1..=4 => {
            let interval = [0, 300, 900, 1800, 3600][policy as usize];
            elapsed / interval * interval
        }
        _ => return false,
    };
    first.saturating_add(at) > last
}

fn hash(input: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(input.as_bytes()))
}

impl Ledger {
    fn reconcile(
        &mut self,
        issues: Vec<Issue>,
        revision: &str,
        request: Request<'_>,
        now: u64,
    ) -> profile::Result<View> {
        let request = if let Request::Acknowledge(target, expected) = request {
            let current =
                self.reconcile(issues.clone(), revision, Request::Resolve(target), now)?;
            if current.stale || current.issues != expected {
                return Err("problems.stale".into());
            }
            Request::Open(target)
        } else {
            request
        };
        let mut view = View::default();
        if let Request::SetReminder(option) = request {
            if option > 5 {
                return Err("problems.policy".into());
            }
            self.reminder = option;
        }
        view.reminder = self.reminder;
        let mut sets: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
        for issue in &issues {
            if issue.category != Category::Pending {
                sets.entry((issue.account.clone(), issue.category))
                    .or_default()
                    .insert(issue.proof.clone());
            }
        }
        let mut selected = None;
        self.groups.retain(|g| {
            if !sets.contains_key(&(g.owner.clone(), g.category)) {
                view.withdraw.push(g.id.clone());
                false
            } else {
                true
            }
        });
        for ((owner, category), proofs) in sets {
            let group = if let Some(g) = self
                .groups
                .iter_mut()
                .find(|g| g.owner == owner && g.category == category)
            {
                g
            } else {
                self.groups.push(Group {
                    owner,
                    category,
                    id: profile::id()?,
                    target: String::new(),
                    proofs: BTreeSet::new(),
                    seen: BTreeSet::new(),
                    first: None,
                    last: 0,
                    visible: false,
                });
                self.groups.last_mut().ok_or("problems.group")?
            };
            let changed = group.proofs != proofs || revision != self.revision;
            if changed {
                group.target = profile::id()?;
                if revision != self.revision || !proofs.is_subset(&group.proofs) {
                    group.first = None;
                    group.last = 0;
                }
                if revision != self.revision {
                    group.seen.clear()
                }
                group.seen.retain(|id| proofs.contains(id));
                group.proofs = proofs;
                if group.visible {
                    view.withdraw.push(group.id.clone());
                    group.visible = false;
                    group.first = None;
                }
            }
            if let Request::Open(target) | Request::Resolve(target) = request
                && target.is_none_or(|t| t == group.target)
            {
                if matches!(request, Request::Open(_)) {
                    group.seen = group.proofs.clone();
                }
                selected = Some((group.owner.clone(), category));
            }
            if group.seen == group.proofs || matches!(request, Request::Poll(false)) {
                if group.visible {
                    view.withdraw.push(group.id.clone());
                    group.visible = false;
                }
                continue;
            }
            if matches!(request, Request::Poll(true))
                && group
                    .first
                    .is_none_or(|first| due(self.reminder, first, group.last, now))
            {
                group.first.get_or_insert(now);
                group.last = now;
                group.visible = true;
                if category == Category::Storage
                    && group.owner.is_empty()
                    && (group.proofs.contains(&hash("protection"))
                        || group.proofs.contains(&hash("maintenance")))
                {
                    view.protection_targets.insert(group.target.clone());
                }
                view.notices.push((
                    group.id.clone(),
                    group.target.clone(),
                    category,
                    group.proofs.len(),
                ));
            }
        }
        self.withdrawn.extend(view.withdraw.drain(..));
        if matches!(request, Request::Poll(_) | Request::Open(_)) {
            view.withdraw = std::mem::take(&mut self.withdrawn).into_iter().collect();
        }
        self.revision = revision.to_owned();
        if matches!(request, Request::Open(Some(_)) | Request::Resolve(Some(_))) {
            view.stale = selected.is_none();
            view.issues = issues
                .into_iter()
                .filter(|i| {
                    selected.as_ref().is_some_and(|(owner, category)| {
                        owner == &i.account && *category == i.category
                    })
                })
                .collect();
        } else {
            view.issues = issues
        }
        Ok(view)
    }
}

/// Only aggregate information may leave the private profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MassNotice {
    pub key: String,
    pub status: revolution_drive_application::mass_changes::MassStatus,
    pub detected: Option<u64>,
    pub accounts: usize,
    pub incoming: bool,
    pub outgoing: bool,
    pub revision: u64,
    pub folders: usize,
    pub incomplete: bool,
}
impl MassNotice {
    fn unavailable() -> Self {
        Self {
            key: hash("missing-evidence"),
            status: revolution_drive_application::mass_changes::MassStatus::Unavailable,
            detected: None,
            accounts: 0,
            incoming: false,
            outgoing: false,
            revision: 0,
            folders: 0,
            incomplete: true,
        }
    }
    fn issue(&self) -> Issue {
        Issue {
            account: String::new(),
            category: Category::Mass,
            path: String::new(),
            proof: self.key.clone(),
            upload: None,
        }
    }
}

impl super::Profile {
    /// Validate and acknowledge only the current maintenance notice. No service,
    /// SQLite connection or provider access is needed under a protection hold.
    pub fn open_maintenance(root: &std::path::Path, token: &str) -> Option<String> {
        let maintenance = storage::lock(&root.join("locks/maintenance")).ok()?;
        maintenance.try_lock_shared().ok()?;
        let guard = storage::lock(&root.join("locks/notices")).ok()?;
        guard.try_lock().ok()?;
        let record: profile::Installation = storage::read(&root.join("installation.json")).ok()?;
        if !record.initialized
            || storage::read::<String>(&root.join("maintenance.json")).ok()? != record.id
        {
            return None;
        }
        let path = root.join("notices.json");
        let mut ledger: Ledger = storage::read(&path).ok()?;
        if ledger.profile != record.id {
            return None;
        }
        let group = ledger.groups.iter_mut().find(|g| {
            g.category == Category::Storage
                && g.owner.is_empty()
                && g.target == token
                && g.proofs == BTreeSet::from([hash("maintenance")])
        })?;
        let id = group.id.clone();
        group.seen = group.proofs.clone();
        group.visible = false;
        storage::json(&path, &ledger, true).ok()?;
        Some(id)
    }
    /// A mass incident deliberately prevents opening the ordinary services.
    /// Use only the protected marker, without attaching either database.
    pub fn mass_status(
        root: &std::path::Path,
        target: Option<&str>,
    ) -> Option<revolution_drive_application::mass_changes::MassStatus> {
        Self::mass_notice(root, target).map(|notice| notice.status)
    }
    pub fn mass_notice(root: &std::path::Path, target: Option<&str>) -> Option<MassNotice> {
        let unavailable = || {
            (target.is_none_or(|key| key == MassNotice::unavailable().key)
                && (root.join("mass-activity").try_exists().unwrap_or(true)
                    || root.join("locks/observe").try_exists().unwrap_or(true)))
            .then(MassNotice::unavailable)
        };
        let marker = root.join("installation.json");
        let Ok(mut record) = storage::read::<profile::Installation>(&marker) else {
            return unavailable();
        };
        if !record.initialized {
            return None;
        }
        let mut guard = None;
        if record.activity.is_some() {
            let Ok(writer) = storage::existing_lock(&root.join("locks/authority")) else {
                return unavailable();
            };
            match writer.try_lock_shared() {
                Ok(()) => {}
                Err(std::fs::TryLockError::WouldBlock) if !record.mass_held() => return None,
                // Never wait behind a writer in a status reader. A published
                // alarm remains held while its revision is being updated.
                Err(std::fs::TryLockError::WouldBlock) => return unavailable(),
                Err(_) => return unavailable(),
            }
            guard = Some(writer);
            let Ok(latest) = storage::read::<profile::Installation>(&marker) else {
                return unavailable();
            };
            record = latest;
        }
        let broken = super::mass::check(root, &record, true).is_err();
        if !record.mass_held() && (!broken || super::mass::publishing(root).unwrap_or(false)) {
            return None;
        }
        drop(guard);
        let seal = record.activity.as_ref();
        let revision = seal.map_or(0, |s| s.revision);
        let key = hash(&format!(
            "{:?}",
            (&record.id, &record.incident, revision, broken)
        ));
        if let Some(token) = target
            && token != key
        {
            let ledger: Ledger = storage::read(&root.join("notices.json")).ok()?;
            if ledger.profile != record.id
                || !ledger.groups.iter().any(|g| {
                    g.category == Category::Mass
                        && g.owner.is_empty()
                        && g.target == token
                        && g.proofs.contains(&key)
                })
            {
                return None;
            }
        }
        Some(MassNotice {
            key,
            revision,
            status: if broken {
                revolution_drive_application::mass_changes::MassStatus::Unavailable
            } else {
                record.mass_status()
            },
            detected: seal.filter(|s| s.revision > 0).map(|s| s.at),
            accounts: seal.map_or(0, |s| s.accounts),
            incoming: seal.is_some_and(|s| s.incoming),
            outgoing: seal.is_some_and(|s| s.outgoing),
            folders: seal.map_or(0, |s| s.folders),
            incomplete: broken || seal.is_none_or(|s| s.incomplete || s.revision == 0),
        })
    }
}
impl SqliteSyncState {
    pub fn mass_notice(&self) -> Option<MassNotice> {
        super::Profile::mass_notice(&self.lease.root, None)
    }
    fn ledger<T>(
        &self,
        apply: impl FnOnce(&mut Ledger) -> profile::Result<T>,
    ) -> Result<T, PortError> {
        let run = || -> profile::Result<T> {
            let root = &self.lease.root;
            let file = storage::lock(&self.lock_dir.join("notices"))?;
            file.try_lock()?;
            let installation: profile::Installation =
                storage::read(&root.join("installation.json"))?;
            if self.lease.owner != installation.id || !installation.initialized {
                return Err("problems.profile".into());
            }
            let path = root.join("notices.json");
            let mut ledger = if storage::inspect(&path)? {
                storage::read::<Ledger>(&path)?
            } else {
                Ledger {
                    profile: self.lease.owner.clone(),
                    ..Ledger::default()
                }
            };
            if ledger.profile != self.lease.owner {
                return Err("problems.profile".into());
            }
            let old = serde_json::to_vec(&ledger)?;
            let result = apply(&mut ledger)?;
            let updated = serde_json::to_vec(&ledger)?;
            if old != updated {
                if updated.len() > 1 << 20 {
                    return Err("problems.size".into());
                }
                storage::json(&path, &ledger, true)?;
            }
            Ok(result)
        };
        run().map_err(PortError::new)
    }
    pub fn file_failures(
        &self,
        owner: &str,
        entries: &[(std::path::PathBuf, String)],
    ) -> Result<(), PortError> {
        self.ledger(|ledger| {
            let mut rows = Vec::new();
            for (file, revision) in entries {
                if file.is_absolute()
                    || file
                        .components()
                        .any(|p| !matches!(p, std::path::Component::Normal(_)))
                {
                    return Err("problems.path".into());
                }
                let path = file.to_str().ok_or("problems.path")?.to_owned();
                rows.push((path.clone(), hash(&format!("{path:?}{revision:?}"))));
            }
            if rows.is_empty() {
                ledger.files.remove(owner);
            } else {
                rows.sort();
                rows.dedup();
                ledger.files.insert(owner.to_owned(), rows);
            }
            Ok(())
        })
    }
    pub fn signal_refresh(
        &self,
        owner: &AccountId,
        category: Option<Category>,
    ) -> Result<(), PortError> {
        self.ledger(|ledger| {
            if let Some(kind) = category {
                ledger.refresh.insert(owner.to_string(), kind);
            } else {
                ledger.refresh.remove(owner.as_str());
            }
            Ok(())
        })
    }
    pub fn signal(&self, owner: &str, category: Option<Category>) -> Result<(), PortError> {
        self.ledger(|ledger| {
            if let Some(kind) = category {
                ledger.signals.insert(owner.to_owned(), kind);
            } else {
                ledger.signals.remove(owner);
            }
            Ok(())
        })
    }

    pub fn retry_allocation(&self, owner: &AccountId, issue: &Issue) -> Result<(), PortError> {
        if !issue.allocation() || issue.account != owner.as_str() {
            return Err(PortError::isolation());
        }
        self.check_dispatch()?;
        super::generation::retry(
            self,
            owner,
            &issue.proof,
            profile::now().map_err(PortError::new)?,
        )
    }

    pub fn problems(
        &self,
        accounts: &[AccountId],
        revision: &str,
        request: Request<'_>,
    ) -> Result<View, PortError> {
        // The marker is provisional throughout a running pass. Leave
        // notifications untouched until maintenance has released the lock.
        let maintenance =
            storage::lock(&self.lock_dir.join("maintenance")).map_err(PortError::new)?;
        maintenance.try_lock_shared().map_err(PortError::new)?;
        let mass = self.mass_notice();
        self.ledger(|ledger|{
            let active=|id:&str| id.is_empty() || accounts.iter().any(|a|a.as_str()==id);
            let record:profile::Installation=storage::read(&self.lease.root.join("installation.json"))?;
            let mut issues=Vec::new();
            if let Some(notice)=mass{issues.push(notice.issue());}
            if storage::inspect(&self.lease.root.join("maintenance.json"))? {
                // Do not infer the resolution of unrelated issues from an inaccessible database.
                let (visible,hidden): (Vec<_>,Vec<_>)=std::mem::take(&mut ledger.groups).into_iter().partition(|g| g.owner.is_empty() && matches!(g.category,Category::Storage|Category::Mass));
                ledger.groups=visible;
                issues.push(Issue{account:String::new(),category:Category::Storage,path:String::new(),proof:hash("maintenance"),upload:None});
                let prior=ledger.revision.clone();
                let result=ledger.reconcile(issues,&prior,request,profile::now()?);
                ledger.groups.extend(hidden);
                return result;
            }
            match super::generation::issues(self,accounts) {
                Ok(items)=>for (account,proof) in items{
                    issues.push(Issue{account,category:Category::Transfer,path:String::new(),proof,upload:None});
                },
                Err(_)=>issues.push(Issue{account:String::new(),category:Category::Schedule,path:String::new(),proof:hash("schedule-uncertain"),upload:None})
            }
            for upload in self.uploads()?{
                let op=&upload.operation;
                let owner=op.intent.account.to_string();
                if !active(&owner){continue}
                let category=if !upload.terminal{Category::Pending}else if op.phase=="uncertain"{Category::Unconfirmed}else{Category::Transfer};
                issues.push(Issue{account:owner,category,path:op.intent.path.to_string_lossy().into_owned(),proof:hash(&format!("{op:?}")),upload:Some(upload)});
            }
            let conflicts=self.with(|c|c.prepare("SELECT account_id,path,item_id,reason,revision FROM conflicts WHERE decision IS NULL AND reason!='unknown-outcome'")?.query_map([],|r|{
                let owner:String=r.get(0)?;
                let path:String=r.get(1)?;
                let key=(r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?);
                Ok(Issue{account:owner,category:Category::Conflict,proof:hash(&format!("{path:?}{key:?}")),path,upload:None})
            })?.collect::<rusqlite::Result<Vec<_>>>())?;
            issues.extend(conflicts.into_iter().filter(|i|active(&i.account)));
            ledger.files.retain(|owner,_|active(owner));
            for (owner,rows) in &ledger.files{
                for (path,proof) in rows{
                    issues.push(Issue{account:owner.clone(),category:Category::Download,path:path.clone(),proof:proof.clone(),upload:None});
                }
            }
            ledger.refresh.retain(|owner,_|active(owner));
            for (owner,kind) in &ledger.refresh{
                issues.push(Issue{account:owner.clone(),category:*kind,path:String::new(),proof:hash(&format!("refresh{kind:?}")),upload:None});
            }
            ledger.signals.retain(|owner,_|active(owner));
            for (owner,kind) in &ledger.signals{
                // Older hosts used Mass for an account's deletion-ratio prompt.
                let kind=if *kind==Category::Mass && !owner.is_empty(){&Category::Deletions}else{kind};
                issues.push(Issue{account:owner.clone(),category:*kind,path:String::new(),proof:hash(&format!("signal{kind:?}")),upload:None});
            }
            let (critical,low)=storage::pressure(&self.lease.root)?;
            if super::protection::warning(&self.lease.root)? || storage::inspect(&self.lease.root.join("maintenance.json"))?{
                issues.push(Issue{account:String::new(),category:Category::Storage,path:String::new(),proof:hash("protection"),upload:None});
            }
            if record.storage_paused || critical || low || storage::destination_warning(&self.lease.root)?.0{
                issues.push(Issue{account:String::new(),category:Category::Storage,path:String::new(),proof:hash("storage"),upload:None});
            }
            issues.sort_by_key(|i|std::cmp::Reverse(i.category));
            ledger.reconcile(issues,revision,request,profile::now()?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fake(owner: &str, n: usize) -> Issue {
        Issue {
            account: owner.into(),
            category: Category::Transfer,
            path: format!("private/{n}"),
            upload: None,
            proof: hash(&n.to_string()),
        }
    }

    #[test]
    fn account_deletion_prompt_does_not_claim_a_global_hold() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let state = crate::Profile::initialize(dir.path()).unwrap().0;
        for category in [Category::Mass, Category::Deletions] {
            state.signal("one", Some(category)).unwrap();
            let view = state
                .problems(&[AccountId::new("one")], "generation", Request::Inspect)
                .unwrap();
            assert_eq!(view.issues.len(), 1);
            assert_eq!(view.issues[0].category, Category::Deletions);
            assert_eq!(view.issues[0].account, "one");
            assert!(crate::Profile::mass_status(dir.path(), None).is_none());
            state.check_dispatch().unwrap();
        }
    }

    #[test]
    fn maintenance_and_failed_delivery_never_hide_or_release_the_incident() {
        private_volume!();
        use revolution_drive_application::ports::{Change, Journal, MassFile};
        use revolution_drive_domain::DriveItemId;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let state = crate::Profile::initialize(root).unwrap().0;
        let owner = AccountId::new("hidden");
        let burst = (0..50)
            .map(|id| {
                (
                    MassFile::item("redacted", &DriveItemId::new(id.to_string())).unwrap(),
                    Change::Deletion,
                )
            })
            .collect::<Vec<_>>();
        let inspect = |request| {
            state
                .problems(std::slice::from_ref(&owner), "now", request)
                .unwrap()
        };
        // A transient publication is not a permanent unavailable notice.
        let writer = storage::existing_lock(&root.join("locks/authority")).unwrap();
        writer.try_lock().unwrap();
        let ready = root.join("mass-activity/1.json");
        let saved = std::fs::read(&ready).unwrap();
        std::fs::write(&ready, []).unwrap();
        assert!(state.mass_notice().is_none());
        std::fs::write(&ready, saved).unwrap();
        drop(writer);
        assert!(state.observe(&owner, &burst).is_err());
        let first = state.mass_notice().unwrap();
        assert_eq!(first.revision, 1);
        for t in [1, u64::MAX] {
            assert!(state.observe_at(&owner, &burst, Some(t)).is_err());
            assert_eq!(state.mass_notice(), Some(first.clone()));
        }
        assert!(first.incomplete);
        storage::json(&root.join("maintenance.json"), &state.lease.owner, false).unwrap();
        let view = inspect(Request::Poll(true));
        assert_eq!(view.issues[0].category, Category::Mass);
        assert!(view.issues.iter().any(|i| i.category == Category::Storage));
        let (_, token, _, _) = view
            .notices
            .iter()
            .find(|row| row.2 == Category::Mass)
            .unwrap();
        // Simulate the notification service discarding the signal.
        assert!(!token.contains("hidden") && !token.contains("redacted"));
        assert!(state.check_dispatch().is_err());
        assert_eq!(
            crate::Profile::mass_notice(root, Some(token)),
            Some(first.clone())
        );
        let _ = inspect(Request::Open(Some(token)));
        let _ = inspect(Request::Poll(false));
        assert_eq!(state.mass_notice(), Some(first.clone()));
        assert!(state.manual_pause(false).is_err());
        assert!(state.check_dispatch().is_err());
        drop(state);
        assert!(crate::Profile::open(root).is_err());
        assert_eq!(crate::Profile::mass_notice(root, None), Some(first));
    }

    #[test]
    fn permission_denial_and_new_file_evidence_do_not_acknowledge_unseen_issues() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let state = crate::Profile::initialize(dir.path()).unwrap().0;
        let owners = [AccountId::new("one")];
        macro_rules! query {
            ($r:expr) => {
                state.problems(&owners, "generation", $r)
            };
        }
        let fail = |file: &str, version: &str| {
            state
                .file_failures("one", &[(file.into(), version.into())])
                .unwrap()
        };
        fail("x", "v1");
        let first = query!(Request::Poll(true)).unwrap();
        let id = &first.notices[0].1;
        let seen = query!(Request::Resolve(Some(id))).unwrap();
        assert_eq!(seen.issues[0].path, "x");
        assert!(seen.withdraw.is_empty());
        assert!(query!(Request::Acknowledge(Some(id), &[])).is_err());
        let accepted = query!(Request::Acknowledge(Some(id), &seen.issues)).unwrap();
        assert_eq!(accepted.withdraw, [first.notices[0].0.clone()]);
        assert!(query!(Request::Poll(true)).unwrap().notices.is_empty());
        fail("y", "v1");
        assert!(query!(Request::Resolve(Some(id))).unwrap().stale);
        let second = query!(Request::Poll(true)).unwrap();
        assert_eq!(second.notices.len(), 1);
        assert_eq!(second.issues[0].path, "y");
        fail("y", "v2");
        assert!(
            query!(Request::Resolve(Some(&second.notices[0].1)))
                .unwrap()
                .stale
        );
        assert_eq!(query!(Request::Poll(true)).unwrap().notices.len(), 1);
        state.file_failures("one", &[]).unwrap();
        assert!(query!(Request::Inspect).unwrap().issues.is_empty());
    }
    #[test]
    fn mount_failure_survives_restart_until_the_owner_recovers() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let state = crate::Profile::initialize(dir.path()).unwrap().0;
        let owners = [AccountId::new("one"), AccountId::new("two")];
        for owner in &owners {
            state.signal(owner.as_str(), Some(Category::Mount)).unwrap()
        }
        let view = state
            .problems(&owners, "generation", Request::Poll(true))
            .unwrap();
        assert_eq!(view.notices.len(), 2);
        let token = &view.notices[0].1;
        drop(state);
        let state = crate::Profile::open(dir.path()).unwrap().0;
        let view = state
            .problems(&owners, "generation", Request::Resolve(Some(token)))
            .unwrap();
        assert_eq!(view.issues.len(), 1);
        assert_eq!(view.issues[0].account, "one");
        assert_eq!(view.issues[0].category, Category::Mount);
        state.signal("one", None).unwrap();
        assert!(
            state
                .problems(&owners, "generation", Request::Resolve(Some(token)))
                .unwrap()
                .stale
        );
        let after = state
            .problems(&owners, "generation", Request::Poll(false))
            .unwrap();
        assert_eq!(after.issues.len(), 1);
        assert_eq!(after.issues[0].account, "two");
    }
    #[test]
    fn rp06_protection_incident_is_grouped_without_redirecting_account_storage_alerts() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let state = crate::Profile::initialize(dir.path()).unwrap().0;
        let owners = [AccountId::new("one")];
        let query = |req| state.problems(&owners, "generation", req).unwrap();
        let usage = dir.path().join("protection-usage.json");
        let mut sample = crate::protection::Usage {
            investigate: true,
            backups: (1 << 30) + 1,
            ..Default::default()
        };
        storage::json(&usage, &sample, true).unwrap();
        assert!(query(Request::Poll(true)).notices.is_empty());
        sample.abnormal = true;
        storage::json(&usage, &sample, true).unwrap();
        state.signal("one", Some(Category::Storage)).unwrap();
        let current = query(Request::Poll(true));
        assert_eq!(current.notices.len(), 2);
        assert_eq!(current.protection_targets.len(), 1);
        for (_, target, category, count) in &current.notices {
            assert_eq!((*category, *count), (Category::Storage, 1));
            let view = query(Request::Resolve(Some(target)));
            assert_eq!(view.issues.len(), 1);
            assert_eq!(
                view.issues[0].account.is_empty(),
                current.protection_targets.contains(target)
            );
        }
        assert!(query(Request::Poll(true)).notices.is_empty());
        sample.abnormal = false;
        storage::json(&usage, &sample, true).unwrap();
        let after = query(Request::Poll(false));
        assert_eq!(after.issues.len(), 1);
        assert_eq!(after.issues[0].account, "one");
    }
    #[test]
    fn rp06_maintenance_notification_is_acknowledged_only_for_the_active_hold() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let state = crate::Profile::initialize(root).unwrap().0;
        let owners = [AccountId::new("one")];
        let query = |req| state.problems(&owners, "generation", req).unwrap();
        state.signal("one", Some(Category::Storage)).unwrap();
        let ordinary = query(Request::Poll(true)).notices.remove(0);
        let marker = root.join("maintenance.json");
        {
            let running = storage::lock(&root.join("locks/maintenance")).unwrap();
            running.try_lock().unwrap();
            let ledger = std::fs::read(root.join("notices.json")).unwrap();
            storage::json(&marker, &state.lease.owner, false).unwrap();
            for _ in 0..2 {
                assert!(
                    state
                        .problems(&owners, "generation", Request::Poll(true))
                        .is_err()
                );
                assert_eq!(std::fs::read(root.join("notices.json")).unwrap(), ledger);
            }
            std::fs::remove_file(&marker).unwrap();
        }
        assert!(query(Request::Poll(true)).notices.is_empty());
        storage::json(&marker, &state.lease.owner, false).unwrap();
        let alert = query(Request::Poll(true));
        assert_eq!(alert.notices.len(), 1);
        assert!(alert.issues[0].protection());
        let target = &alert.notices[0].1;
        assert!(crate::Profile::open_maintenance(root, &ordinary.1).is_none());
        assert!(crate::Profile::open_maintenance(root, "unknown").is_none());
        assert_eq!(
            crate::Profile::open_maintenance(root, target),
            Some(alert.notices[0].0.clone())
        );
        assert!(query(Request::Poll(true)).notices.is_empty());
        std::fs::remove_file(marker).unwrap();
        assert!(crate::Profile::open_maintenance(root, target).is_none());
        assert!(query(Request::Resolve(Some(target))).stale);
        assert!(!query(Request::Resolve(Some(&ordinary.1))).stale);
    }
    #[test]
    fn grouped_targets_cannot_follow_a_switched_account_or_changed_revision() {
        private_volume!();
        let mut data = Ledger::default();
        let mut issues = (0..200).map(|n| fake("a", n)).collect::<Vec<_>>();
        let first = data
            .reconcile(issues.clone(), "generation", Request::Poll(true), 0)
            .unwrap();
        assert_eq!(first.notices.len(), 1);
        let (id, token, _, count) = &first.notices[0];
        assert_eq!(*count, 200);
        assert!(token.bytes().all(|b| b.is_ascii_digit()));
        assert_ne!(id, token);
        issues.push(fake("b", 0));
        let next = data
            .reconcile(issues.clone(), "generation", Request::Poll(true), 1)
            .unwrap();
        assert_eq!(next.notices.len(), 1);
        assert_eq!(next.notices[0].3, 1);
        let single = &next.notices[0].1;
        for _ in 0..2 {
            let view = data
                .reconcile(issues.clone(), "generation", Request::Open(Some(token)), 2)
                .unwrap();
            assert_eq!(view.issues.len(), 200);
            assert!(view.issues.iter().all(|i| i.account == "a"));
        }
        let one = data
            .reconcile(issues.clone(), "generation", Request::Open(Some(single)), 3)
            .unwrap();
        assert_eq!(one.issues.len(), 1);
        assert_eq!(one.issues[0].account, "b");
        assert_eq!(one.issues[0].path, "private/0");
        issues[0].proof = hash("changed");
        assert!(
            data.reconcile(issues.clone(), "generation", Request::Open(Some(token)), 4)
                .unwrap()
                .stale
        );
        issues.pop();
        assert!(
            data.reconcile(issues.clone(), "generation", Request::Open(Some(single)), 5)
                .unwrap()
                .stale
        );
        let replacement = data
            .reconcile(issues.clone(), "generation", Request::Poll(true), 6)
            .unwrap();
        assert_eq!(&replacement.notices[0].0, id);
        assert_ne!(&replacement.notices[0].1, token);
        let old = &replacement.notices[0].1;
        let switch = data
            .reconcile(issues, "new", Request::Open(Some(old)), 7)
            .unwrap();
        assert!(switch.stale && switch.issues.is_empty());
        assert!(
            data.reconcile(vec![], "new", Request::Open(Some(old)), 8)
                .unwrap()
                .stale
        );
    }

    #[test]
    fn automatic_fixed_and_quiet_reminders_survive_restart_and_coalesce() {
        private_volume!();
        let mut data = Ledger::default();
        let issues = vec![fake("a", 0)];
        for minute in [0, 5, 30, 60, 300, 540] {
            let now = 36000 + minute * 60;
            if minute != 0 {
                assert!(
                    data.reconcile(issues.clone(), "1", Request::Poll(true), now - 1)
                        .unwrap()
                        .notices
                        .is_empty()
                );
            }
            assert_eq!(
                data.reconcile(issues.clone(), "1", Request::Poll(true), now)
                    .unwrap()
                    .notices
                    .len(),
                1
            );
            data = serde_json::from_slice(&serde_json::to_vec(&data).unwrap()).unwrap();
            assert!(
                data.reconcile(issues.clone(), "1", Request::Poll(true), now)
                    .unwrap()
                    .notices
                    .is_empty()
            );
        }
        assert!(
            data.reconcile(issues.clone(), "1", Request::Poll(false), 100000)
                .unwrap()
                .notices
                .is_empty()
        );
        assert_eq!(
            data.reconcile(issues.clone(), "1", Request::Poll(true), 200000)
                .unwrap()
                .notices
                .len(),
            1
        );
        assert!(
            data.reconcile(issues.clone(), "1", Request::Poll(true), 200000)
                .unwrap()
                .notices
                .is_empty()
        );
        data.reconcile(issues.clone(), "1", Request::Open(None), 200001)
            .unwrap();
        let read = data
            .reconcile(issues.clone(), "1", Request::Poll(true), 300000)
            .unwrap();
        assert_eq!(read.issues.len(), 1);
        assert!(read.notices.is_empty());
        for (index, minutes) in [(1, 5), (2, 15), (3, 30), (4, 60), (5, 10000)] {
            let mut data = Ledger::default();
            data.reconcile(issues.clone(), "1", Request::SetReminder(index), 100)
                .unwrap();
            assert_eq!(
                data.reconcile(issues.clone(), "1", Request::Poll(true), 100)
                    .unwrap()
                    .notices
                    .len(),
                1
            );
            assert!(
                data.reconcile(issues.clone(), "1", Request::Poll(true), 99 + minutes * 60)
                    .unwrap()
                    .notices
                    .is_empty()
            );
            assert_eq!(
                data.reconcile(issues.clone(), "1", Request::Poll(true), 100 + minutes * 60)
                    .unwrap()
                    .notices
                    .len(),
                usize::from(index != 5)
            );
            let complete = data
                .reconcile(vec![], "1", Request::Poll(true), 9999999)
                .unwrap();
            assert_eq!(complete.withdraw.len(), 1);
        }
    }

    #[test]
    fn reading_a_real_pending_operation_is_navigation_only() {
        private_volume!();
        use revolution_drive_application::ports::{Intent, Journal, UploadFailure};
        use revolution_drive_domain::DriveItemId;
        let dir = tempfile::tempdir().unwrap();
        let state = crate::Profile::initialize(dir.path()).unwrap().0;
        let owners = [AccountId::new("one")];
        let op = state
            .enqueue(Intent::provider(
                &owners[0],
                "stream-create",
                None,
                Some(&DriveItemId::new("folder")),
                "name",
            ))
            .unwrap();
        state.dispatch(&op).unwrap();
        assert!(
            state
                .problems(&owners, "1", Request::Poll(true))
                .unwrap()
                .notices
                .is_empty()
        );
        state
            .upload_failed(
                &op,
                UploadFailure {
                    before_send: false,
                    permanent: true,
                    delay: 0,
                    rejected: false,
                },
            )
            .unwrap();
        state.manual_pause(true).unwrap();
        let token = state
            .problems(&owners, "1", Request::Poll(true))
            .unwrap()
            .notices[0]
            .1
            .clone();
        let before = state.pending(&owners[0]).unwrap();
        drop(state);
        let state = crate::Profile::open(dir.path()).unwrap().0;
        for _ in 0..2 {
            let view = state
                .problems(&owners, "1", Request::Open(Some(&token)))
                .unwrap();
            assert_eq!(view.issues[0].category, Category::Unconfirmed);
            assert!(crate::Profile::paused(dir.path()).unwrap());
            assert_eq!(before, state.pending(&owners[0]).unwrap());
        }
        assert!(
            state
                .problems(&[], "2", Request::Open(Some(&token)))
                .unwrap()
                .stale
        );
        assert_eq!(before, state.pending(&owners[0]).unwrap());
    }
}
