//! No normal services, planner or change dispatch during a recovery review.
use super::{
    Filesystem, GoogleDrive, LocalServices, Localizer, Tokens, TomlAccountRepository,
    TomlSettingsRepository, active_data, active_settings, client_storage, http_client,
    recovery_tokens,
};
use revolution_drive_adapter_sqlite::recovery::{self, Incident, Inventory, Review};
use revolution_drive_application::ports::{AccountRepository, AccountRevision, SettingsRepository};
use std::path::PathBuf;

pub use recovery::{Choice, Difference};

/// The preview, saved decision and interactive CLI must explain the same effect.
pub fn choice_effect(choice: Choice, queued: bool) -> &'static str {
    match (choice, queued) {
        (Choice::Local, true) => "review-queued-local",
        (Choice::Drive, true) => "review-queued-drive",
        (Choice::Both, true) => "review-queued-both",
        (Choice::Later, true) => "review-queued-later",
        (Choice::Local, false) => "review-local-body",
        (Choice::Drive, false) => "review-drive-body",
        (Choice::Both, false) => "review-both-body",
        (Choice::Later, false) => "recovery-keep",
    }
}

pub struct Session {
    root: PathBuf,
    accounts: TomlAccountRepository,
    settings: TomlSettingsRepository,
    tokens: Tokens,
    drive: GoogleDrive,
    valid: AccountRevision,
    report: Option<Review>,
    independent_pause: bool,
}
impl Session {
    pub fn needs_setup() -> bool {
        active_data()
            .is_some_and(|root| matches!(Incident::status(&root),Ok(Some(r)) if r.needs_setup()))
    }
    pub fn redetect(i18n: &Localizer) -> Result<(), String> {
        let blocked = || i18n.tr("recovery-blocked");
        Incident::redetect(&active_data().ok_or_else(blocked)?).map_err(|_| blocked())
    }
    pub fn available() -> bool {
        active_data().is_some_and(|root| {
            client_storage(&root).is_ok()
                && matches!(Incident::status(&root),Ok(Some(r)) if r.phase=="comparison-required")
        })
    }
    async fn gather(&self, i18n: &Localizer) -> Result<Inventory, String> {
        recovery::inventory(
            &self.root,
            &self.accounts,
            &self.settings,
            &self.tokens,
            &self.drive,
            &Filesystem,
        )
        .await
        .map_err(|cause| {
            use recovery::InventoryError;
            i18n.tr(match cause {
                InventoryError::Local => "review-access",
                InventoryError::Drive => "review-provider",
                InventoryError::Account => "review-owner",
                InventoryError::Changed => "review-changed",
            })
        })
    }
    pub async fn analyze(i18n: &Localizer) -> Result<Self, String> {
        let blocked = || i18n.tr("recovery-blocked");
        if !Self::available() {
            return Err(blocked());
        }
        let accounts = TomlAccountRepository::in_config_dir().ok_or_else(blocked)?;
        let valid = accounts.revision().map_err(|_| blocked())?;
        let root = active_data().ok_or_else(blocked)?;
        let limits = revolution_drive_adapter_sqlite::RecoveryLimits(root.clone());
        let mut session = Self {
            root,
            accounts,
            valid,
            settings: active_settings(i18n)?,
            tokens: recovery_tokens(i18n)?,
            drive: GoogleDrive::new(http_client()).with_limits(limits),
            report: None,
            independent_pause: true,
        };
        session.settings.load().map_err(|_| blocked())?;
        let inputs = session.gather(i18n).await?;
        session.report = Some(recovery::compare(&session.root, inputs).map_err(|_| blocked())?);
        session.independent_pause =
            recovery::health(&session.root).map_or(true, |h| h.manual || h.mass || h.storage);
        Ok(session)
    }
    pub fn details(&self, i18n: &Localizer) -> String {
        let Some(report) = self.report.as_ref() else {
            return i18n.tr("recovery-blocked");
        };
        let (accounts, matched) = report.coverage();
        let (r, count) = report.details();
        let when = r
            .captured_at
            .and_then(|v| std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(v)))
            .map(|t| i18n.date_time(t))
            .unwrap_or_else(|| "-".into());
        let summary = i18n.tr_args(
            "analysis-report",
            [
                ("incident", r.incident.clone().into()),
                ("revision", r.revision.to_string().into()),
                ("date", when.into()),
                ("rejected", r.rejected.len().to_string().into()),
                ("accounts", accounts.to_string().into()),
                ("verified", matched.to_string().into()),
                ("differences", count.to_string().into()),
            ],
        );
        let interval = r.restored_commits.map_or_else(
            || {
                r.unverified.map_or_else(
                    || i18n.tr("review-generation"),
                    |(start, end)| {
                        i18n.tr_args(
                            "diag-gap",
                            [
                                ("start", start.to_string().into()),
                                ("end", end.to_string().into()),
                            ],
                        )
                    },
                )
            },
            |n| i18n.tr_args("diag-recovered", [("count", n.into())]),
        );
        let receipts = i18n.tr_args(
            "diag-recovered-creates",
            [("count", report.recovered_creates().into())],
        );
        format!("{summary}\n{interval}\n{receipts}")
    }
    pub fn description(d: &Difference, lang: &Localizer) -> String {
        if let Some(key) = d.reason
            && d.account.is_empty()
        {
            return lang.tr(key);
        }
        let version = |size, time| format!("{} B · {}", size, lang.date_time(time));
        let local = d
            .detail
            .local
            .map(|m| version(m.size, m.modified))
            .unwrap_or_else(|| "—".into());
        let drive = d
            .detail
            .remote
            .as_ref()
            .map(|r| {
                let size = match r.kind {
                    revolution_drive_domain::ItemKind::File { size, .. } => size,
                    _ => 0,
                };
                format!(
                    "{:?} · {:?} · {}",
                    r.id.as_str(),
                    r.name,
                    version(size, r.modified)
                )
            })
            .unwrap_or_else(|| "—".into());
        let mut description = format!(
            "{:?} · {:?}\n{} ↔ {}",
            d.account, d.detail.path, local, drive
        );
        if d.has_queued_update() {
            description.push('\n');
            description.push_str(&lang.tr("review-queued"));
        }
        description
    }
    pub fn decisions(&self, lang: &Localizer) -> Vec<String> {
        self.rows()
            .iter()
            .map(|d| {
                let title = match d.choice {
                    Choice::Local => "review-local",
                    Choice::Drive => "review-drive",
                    Choice::Both => "review-both",
                    Choice::Later => "review-later",
                };
                let action = d
                    .reason
                    .unwrap_or_else(|| choice_effect(d.choice, d.has_queued_update()));
                let mut description = format!(
                    "{}\n{} · {}",
                    Self::description(d, lang),
                    lang.tr(title),
                    lang.tr(action)
                );
                if d.choice == Choice::Both
                    && let Some(path) = &d.detail.copy
                {
                    description.push_str(&format!(" {path:?}"))
                }
                description
            })
            .collect()
    }
    pub fn rows(&self) -> &[Difference] {
        self.report.as_ref().map_or(&[], Review::rows)
    }
    pub fn unresolved(&self) -> usize {
        self.report.as_ref().map_or(0, Review::unresolved)
    }
    pub fn inspect(&mut self, indices: &[usize], choice: Choice) -> Vec<usize> {
        self.report
            .as_mut()
            .map_or_else(Vec::new, |r| r.inspect(indices, choice))
    }
    pub fn acknowledge(&mut self) {
        if (self.valid)()
            && let Some(r) = &mut self.report
        {
            r.acknowledge()
        }
    }
    pub fn other_hold(&self) -> bool {
        self.independent_pause
    }
    pub fn decide(&mut self, indices: &[usize], choice: Choice) -> Result<usize, PortError> {
        if !(self.valid)() {
            return Err(PortError::isolation());
        }
        self.report
            .as_mut()
            .ok_or_else(PortError::isolation)?
            .decide(&self.root, indices, choice)
    }
    pub fn ready(&self) -> bool {
        self.report.as_ref().is_some_and(Review::ready)
    }
    pub async fn approve(mut self, i18n: &Localizer) -> Result<Option<String>, String> {
        let blocked = || i18n.tr("analysis-incomplete");
        let inputs = self.gather(i18n).await?;
        let _guard = self.accounts.begin_change().map_err(|_| blocked())?;
        if !(self.valid)()
            || !inputs.matches_settings(&self.settings.load().map_err(|_| blocked())?)
        {
            return Err(blocked());
        }
        self.report
            .take()
            .ok_or_else(blocked)?
            .approve(&self.root, inputs)
            .map_err(|_| blocked())?;
        Ok(LocalServices::pause_status(i18n))
    }
}

use revolution_drive_application::ports::{LocalFileSystem, PortError};
use revolution_drive_domain::{Account, Settings};
use std::fs::File;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

pub(super) fn settings_path(data: &Path) -> Option<PathBuf> {
    Some(
        revolution_drive_adapter_config::config_dir()?
            .join(format!("settings-{}.toml", data.file_name()?.to_str()?)),
    )
}

/// Pin the reviewed folder. No service, keyring, cache or Drive is opened here.
pub struct Setup {
    root: PathBuf,
    report: Incident,
    accounts: TomlAccountRepository,
    settings: TomlSettingsRepository,
    valid: AccountRevision,
    before: Settings,
    users: Vec<Account>,
    folder: PathBuf,
    held: File,
}
impl Setup {
    pub fn preview(folder: PathBuf, i18n: &Localizer) -> Result<Self, String> {
        let blocked = || i18n.tr("setup-invalid");
        Self::plan(
            active_data().ok_or_else(blocked)?,
            TomlAccountRepository::in_config_dir().ok_or_else(blocked)?,
            active_settings(i18n)?,
            folder,
        )
        .map_err(|_| blocked())
    }
    fn plan(
        root: PathBuf,
        accounts: TomlAccountRepository,
        settings: TomlSettingsRepository,
        folder: PathBuf,
    ) -> Result<Self, PortError> {
        let report = Incident::status(&root)?
            .filter(Incident::needs_setup)
            .ok_or_else(PortError::isolation)?;
        let valid = accounts.revision()?;
        let before = settings.load()?;
        let users = accounts.list()?;
        if users.is_empty()
            || !valid()
            || before
                .selections
                .keys()
                .chain(before.offline.keys())
                .chain(before.streamed.iter())
                .any(|owner| !users.iter().any(|a| &a.id == owner))
            || folder.starts_with(&root)
            || root.starts_with(&folder)
        {
            return Err(PortError::isolation());
        }
        settings.check_destination(&folder)?;
        Filesystem.ensure_unmounted(&folder)?;
        let held = Self::empty(&folder)?;
        Ok(Self {
            root,
            report,
            accounts,
            settings,
            valid,
            before,
            users,
            folder,
            held,
        })
    }
    fn empty(path: &Path) -> Result<File, PortError> {
        if path.canonicalize().map_err(PortError::new)? != path
            || std::fs::read_dir(path)
                .map_err(PortError::new)?
                .next()
                .is_some()
        {
            return Err(PortError::isolation());
        }
        File::open(path).map_err(PortError::new)
    }
    pub fn has_pending(&self) -> bool {
        self.root.join("staging").try_exists().unwrap_or(true)
    }
    pub async fn inspect_pending(&self, lang: &Localizer) -> Result<Vec<String>, String> {
        let locked = || lang.tr("gui-keyring-body");
        let stale = || lang.tr("setup-invalid");
        if !(self.valid)()
            || Some(&self.root) != active_data().as_ref()
            || Incident::status(&self.root).ok().flatten().as_ref() != Some(&self.report)
        {
            return Err(stale());
        }
        let vault = crate::KeyringCredentialStore::new(
            revolution_drive_adapter_config::credentials_dir().ok_or_else(locked)?,
        )
        .map_err(|_| locked())?;
        let base = self.root.join("staging");
        let mut result = vec![lang.tr("setup-protected")];
        for user in &self.users {
            if !vault.has_access(&user.id).await.map_err(|_| locked())? {
                return Err(locked());
            }
            if !base
                .join(user.id.as_str())
                .try_exists()
                .map_err(|_| stale())?
            {
                continue;
            }
            let entries =
                revolution_drive_adapter_localfs::DiskStaging::inspection(&base, &user.id)
                    .map_err(|_| lang.tr("setup-protected"))?;
            for (name, size) in entries {
                result.push(format!(
                    "{:?} · {name:?} · {}",
                    user.email.to_string(),
                    lang.bytes(size)
                ))
            }
        }
        if !(self.valid)() || Some(&self.root) != active_data().as_ref() {
            return Err(stale());
        }
        Ok(result)
    }
    pub fn bindings(&self) -> Vec<String> {
        self.users
            .iter()
            .map(|user| {
                format!(
                    "{}  {:?}  →  {:?}",
                    user.email,
                    self.before.account_dir(user),
                    self.folder.join(user.storage_name())
                )
            })
            .collect()
    }
    pub fn confirm(&self, i18n: &Localizer) -> Result<(), String> {
        let blocked = || i18n.tr("setup-invalid");
        if Some(&self.root) != active_data().as_ref() {
            return Err(blocked());
        }
        self.commit(settings_path).map_err(|_| blocked())
    }
    fn commit(&self, path_for: impl FnOnce(&Path) -> Option<PathBuf>) -> Result<(), PortError> {
        let _lock = self.accounts.begin_change()?;
        let verify = || -> Result<(), PortError> {
            if !(self.valid)()
                || self.accounts.list()? != self.users
                || self.settings.load()? != self.before
            {
                return Err(PortError::isolation());
            }
            self.settings.check_destination(&self.folder)?;
            Filesystem.ensure_unmounted(&self.folder)?;
            let held = self.held.metadata().map_err(PortError::new)?;
            let actual = File::open(&self.folder)
                .and_then(|f| f.metadata())
                .map_err(PortError::new)?;
            if (held.dev(), held.ino()) != (actual.dev(), actual.ino()) {
                return Err(PortError::isolation());
            }
            Ok(())
        };
        verify()?;
        recovery::replace(&self.root, &self.report, |next| {
            verify()?;
            Self::empty(&self.folder)?;
            let mut fresh = self.before.clone();
            fresh.sync_root = self.folder.clone();
            fresh.selections.clear();
            fresh.streamed.clear();
            fresh.offline.clear();
            let path = path_for(next).ok_or_else(PortError::isolation)?;
            self.settings.save_successor(&path, &fresh)?;
            use std::os::fd::AsRawFd;
            use std::os::unix::fs::DirBuilderExt;
            let pinned = PathBuf::from(format!("/proc/self/fd/{}", self.held.as_raw_fd()));
            let mut created = Vec::new();
            for user in &self.users {
                let child = pinned.join(user.storage_name());
                std::fs::DirBuilder::new()
                    .mode(0o700)
                    .create(&child)
                    .map_err(PortError::new)?;
                created.push((
                    fresh.account_dir(user),
                    File::open(child).map_err(PortError::new)?,
                ));
            }
            self.held.sync_all().map_err(PortError::new)?;
            verify()?;
            if std::fs::read_dir(&pinned).map_err(PortError::new)?.count() != created.len() {
                return Err(PortError::isolation());
            }
            for (child, file) in &created {
                let a = Self::empty(child)?.metadata().map_err(PortError::new)?;
                let b = file.metadata().map_err(PortError::new)?;
                if (a.dev(), a.ino()) != (b.dev(), b.ino())
                    || a.dev() != self.held.metadata().map_err(PortError::new)?.dev()
                {
                    return Err(PortError::isolation());
                }
            }
            Ok(created)
        })
    }
}

#[test]
fn fresh_locations_are_checked_again_for_every_account() {
    private_volume!();
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_domain::{AccountId, Email};
    use std::fs;
    let t = tempfile::tempdir().unwrap();
    let data = t.path().join("data");
    let old = t.path().join("old");
    let new = t.path().join("new");
    let link = t.path().join("link");
    let a = TomlAccountRepository::new(t.path().join("accounts.toml"));
    for id in ["one", "two"] {
        a.save(&Account {
            id: AccountId::new(id),
            display_name: None,
            email: Email::parse(&format!("{id}@example.invalid")).unwrap(),
        })
        .unwrap();
    }
    let mut defaults = super::default_settings(&Localizer::from_system()).unwrap();
    defaults.sync_root = old.clone();
    let plan = |folder: &Path| {
        Setup::plan(
            data.clone(),
            TomlAccountRepository::new(a.path()),
            TomlSettingsRepository::new(t.path().join("settings.toml"), defaults.clone()),
            folder.to_owned(),
        )
    };
    drop(Profile::initialize(&data).unwrap());
    fs::create_dir(&old).unwrap();
    fs::create_dir(&new).unwrap();
    TomlSettingsRepository::new(t.path().join("settings.toml"), defaults.clone())
        .save(&defaults)
        .unwrap();
    fs::create_dir(data.join("staging")).unwrap();
    fs::write(data.join("staging/unsent"), b"only copy").unwrap();
    fs::remove_dir_all(data.join("backups")).unwrap();
    fs::remove_file(data.join("state.sqlite3")).unwrap();
    assert!(Profile::open(&data).is_err());
    std::os::unix::fs::symlink(&new, &link).unwrap();
    for path in [
        &old,
        &link,
        &old.join("child"),
        &t.path().to_owned(),
        &t.path().join("absent"),
    ] {
        assert!(plan(path).is_err())
    }
    let moved = t.path().join("moved");
    fs::rename(&old, &moved).unwrap();
    assert!(plan(&moved).is_err());
    let child = moved.join("inside");
    fs::create_dir(&child).unwrap();
    assert!(plan(&child).is_err());
    fs::rename(&moved, &old).unwrap();
    fs::write(old.join("work"), b"old").unwrap();
    fs::write(new.join("file"), b"unknown").unwrap();
    assert!(plan(&new).is_err());
    fs::remove_file(new.join("file")).unwrap();
    drop(plan(&new).unwrap());
    assert!(Profile::open(&data).is_err());
    let preview = plan(&new).unwrap();
    fs::rename(&new, t.path().join("swapped")).unwrap();
    fs::create_dir(&new).unwrap();
    assert!(preview.commit(|_| None).is_err());
    assert_eq!(recovery::current(&data).unwrap(), data);
    assert!(plan(&new).unwrap().commit(|_| None).is_err());
    assert_eq!(recovery::current(&data).unwrap(), data);
    assert!(Profile::open(&data).is_err());
    assert!(plan(&data.join("staging")).is_err());
    assert_eq!(fs::read(data.join("staging/unsent")).unwrap(), b"only copy");
    let next = plan(&new).unwrap();
    assert_eq!(next.bindings().len(), 2);
    let settings = t.path().join("fresh.toml");
    next.commit(|_| Some(settings.clone())).unwrap();
    let current = recovery::current(&data).unwrap();
    assert_ne!(current, data);
    assert!(!current.join("staging").exists());
    drop(Profile::open(&current).unwrap());
    assert!(Profile::open(&data).is_err());
    let fresh = TomlSettingsRepository::new(settings, defaults)
        .load()
        .unwrap();
    for user in a.list().unwrap() {
        assert!(Setup::empty(&fresh.account_dir(&user)).is_ok())
    }
    assert_eq!(fs::read(old.join("work")).unwrap(), b"old");
    assert_eq!(fs::read(data.join("staging/unsent")).unwrap(), b"only copy");
}
