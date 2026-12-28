//! Local navigation and explicit retry are separate. Opening details never starts a host.
use crate::LocalServices;
pub use revolution_drive_adapter_sqlite::problems::{Category, Issue, Request, View};
use revolution_drive_application::ports::{
    AccountRepository, AccountRevision, DriveIndex, LocalFileSystem, PortError, SettingsRepository,
    StagingArea, SyncStateStore,
};
use revolution_drive_domain::{Account, SyncMode};
use revolution_drive_i18n::Localizer;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

pub struct Snapshot {
    pub view: View,
    pub accounts: Vec<Account>,
    pub valid: AccountRevision,
}

pub fn title(category: Category) -> &'static str {
    match category {
        Category::Pending => "problem-wait",
        Category::Offline => "problem-offline",
        Category::Transfer => "problem-failed",
        Category::Unconfirmed => "problem-unconfirmed",
        Category::Conflict => "problem-conflict",
        Category::Download => "problem-download",
        Category::SignIn => "problem-signin",
        Category::Storage => "problem-storage",
        Category::Mount => "problem-mount",
        Category::Schedule => "problem-schedule",
        Category::Deletions => "problem-deletions",
        Category::Mass => "mass-held",
    }
}

impl LocalServices {
    pub async fn authorize_problems(
        &self,
        target: Option<&str>,
        lang: &Localizer,
    ) -> Result<Snapshot, String> {
        let stale = || lang.tr("problem-stale");
        let locked = || lang.tr("gui-keyring-body");
        let snapshot = self
            .problem_snapshot(Request::Resolve(target))
            .map_err(|_| stale())?;
        if snapshot.view.stale || !(snapshot.valid)() {
            return Err(stale());
        }
        for account in &snapshot.accounts {
            if snapshot
                .view
                .issues
                .iter()
                .any(|i| i.account == account.id.as_str())
            {
                let vault = crate::KeyringCredentialStore::new(
                    revolution_drive_adapter_config::credentials_dir().ok_or_else(locked)?,
                )
                .map_err(|_| locked())?;
                if !vault.has_access(&account.id).await.map_err(|_| locked())? {
                    return Err(locked());
                }
            }
        }
        if !(snapshot.valid)() {
            return Err(stale());
        }
        Ok(snapshot)
    }
    pub fn acknowledge(
        &self,
        target: Option<&str>,
        checked: &Snapshot,
    ) -> Result<Snapshot, PortError> {
        let _lock = self.accounts.begin_change()?;
        if !(checked.valid)() {
            return Err(PortError::isolation());
        }
        let current = self.problem_snapshot(Request::Acknowledge(target, &checked.view.issues))?;
        if !(checked.valid)() || current.view.stale {
            return Err(PortError::isolation());
        }
        Ok(current)
    }
    pub fn problem_snapshot(&self, request: Request<'_>) -> Result<Snapshot, PortError> {
        let valid = self.accounts.revision()?;
        let accounts = self.accounts.list()?;
        let generation = match self.accounts.path().symlink_metadata() {
            Ok(meta) if meta.is_file() => format!(
                "{}-{}-{}-{}",
                meta.dev(),
                meta.ino(),
                meta.ctime(),
                meta.ctime_nsec()
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && accounts.is_empty() => {
                String::new()
            }
            _ => return Err(PortError::isolation()),
        };
        if !valid() {
            return Err(PortError::isolation());
        }
        let view = self.state.problems(
            &accounts.iter().map(|a| a.id.clone()).collect::<Vec<_>>(),
            &generation,
            request,
        )?;
        if !valid() {
            return Err(PortError::isolation());
        }
        Ok(Snapshot {
            view,
            accounts,
            valid,
        })
    }
    pub fn problem_path(&self, snapshot: &Snapshot, issue: &Issue) -> Option<PathBuf> {
        let account = snapshot
            .accounts
            .iter()
            .find(|a| a.id.as_str() == issue.account)?;
        if !(snapshot.valid)()
            || issue.path.is_empty()
            || issue
                .upload
                .as_ref()
                .is_some_and(|s| s.operation.intent.stage.is_some())
        {
            return None;
        }
        let settings = self.settings.load().ok()?;
        if settings.mode(&account.id) != SyncMode::Mirror
            || !self.settings.valid_root(&settings.sync_root)
        {
            return None;
        }
        let root = settings.account_dir(account);
        let path = root.join(&issue.path);
        let folder = issue
            .upload
            .as_ref()
            .is_some_and(|s| s.operation.intent.action == "mkdir" && s.operation.planned.is_some());
        (path.starts_with(&root)
            && path.canonicalize().ok()? == path
            && if folder {
                path.is_dir()
            } else {
                path.is_file()
            })
        .then_some(path)
    }

    pub fn request_retry(
        &self,
        snapshot: &Snapshot,
        issue: &Issue,
        i18n: &Localizer,
    ) -> Result<(), PortError> {
        let _lock = self.accounts.begin_change()?;
        if issue.allocation() && (snapshot.valid)() {
            let owner = snapshot
                .accounts
                .iter()
                .find(|a| a.id.as_str() == issue.account)
                .ok_or_else(PortError::isolation)?;
            return self.state.retry_allocation(&owner.id, issue);
        }
        let upload = issue
            .upload
            .as_ref()
            .filter(|s| s.terminal)
            .ok_or_else(PortError::isolation)?;
        let op = &upload.operation;
        let account = snapshot
            .accounts
            .iter()
            .find(|a| a.id == op.intent.account && a.id.as_str() == issue.account)
            .ok_or_else(PortError::isolation)?;
        if !(snapshot.valid)() {
            return Err(PortError::isolation());
        }
        let policy = self.settings.load()?.temporary;
        let folder = matches!(op.intent.action.as_str(), "mkdir" | "stream-mkdir");
        if op
            .intent
            .provider_name
            .as_ref()
            .is_some_and(|name| !policy.permits(name, folder))
            || (op.intent.stage.is_none() && !policy.path(&op.intent.path, folder))
        {
            return Err(PortError::isolation());
        }
        if let (Some(_), Some(parent), Some(id)) =
            (&op.intent.stage, &op.intent.parent, &op.intent.item)
            && self
                .index
                .local_names(&account.id, parent)?
                .get(id)
                .is_some_and(|name| !policy.permits(name, false))
        {
            return Err(PortError::isolation());
        }
        let _worker = if op.intent.stage.is_none() && op.intent.action != "stream-mkdir" {
            Some(
                self.state
                    .try_lock(&account.id)?
                    .ok_or_else(PortError::isolation)?,
            )
        } else {
            None
        };
        if op.intent.action == "stream-mkdir"
            && matches!(op.phase.as_str(), "uncertain" | "retry")
            && op.planned.is_some()
            && self.settings.load()?.mode(&account.id) == SyncMode::Stream
            && (snapshot.valid)()
        {
            let _claim = revolution_drive_application::ports::Journal::folder_lease(
                &self.state,
                &account.id,
            )?;
            return self.state.retry_upload(op);
        }
        let path = if let Some(key) = &op.intent.stage {
            if self.settings.load()?.mode(&account.id) != SyncMode::Stream {
                return Err(PortError::isolation());
            }
            let stage =
                crate::stream::open_staging(i18n, account).map_err(|_| PortError::isolation())?;
            if !stage.list()?.iter().any(|f| {
                f.key == *key
                    && !f.editing
                    && f.pending
                    && op.intent.provider_name.as_ref() == Some(&f.name)
            }) {
                return Err(PortError::isolation());
            }
            crate::active_data()
                .ok_or_else(PortError::isolation)?
                .join("staging")
                .join(account.id.as_str())
                .join(format!("{key}.data"))
        } else {
            self.problem_path(snapshot, issue)
                .ok_or_else(PortError::isolation)?
        };
        let meta = self.fs.metadata(&path)?.ok_or_else(PortError::isolation)?;
        if op.intent.stage.is_none() {
            if op.intent.action == "mkdir"
                && matches!(op.phase.as_str(), "retry" | "uncertain")
                && op.planned.is_some()
                && meta.is_dir
                && op.intent.revision == format!("directory/1/{}/{}", meta.device, meta.inode)
                && op.intent.path == std::path::Path::new(&issue.path)
                && (snapshot.valid)()
            {
                return self.state.retry_upload(op);
            }
            let valid = match op.intent.action.as_str() {
                "create" => op.intent.local_source() == Some(meta.inode),
                "update" => self.state.items(&account.id)?.iter().any(|saved| {
                    Some(&saved.id) == op.intent.item.as_ref()
                        && saved.path == op.intent.path
                        && op.intent.revision == saved.revision()
                        && op.intent.matches_source(saved, &meta)
                }),
                _ => false,
            };
            if !valid || meta.is_dir || op.intent.path != std::path::Path::new(&issue.path) {
                return Err(PortError::isolation());
            }
        }
        if op.intent.digest.as_ref() != Some(&self.fs.cleanup_digest(&path)?)
            || self.fs.metadata(&path)? != Some(meta)
            || !(snapshot.valid)()
        {
            return Err(PortError::isolation());
        }
        self.state.retry_upload(op)
    }

    pub fn describe_issue(&self, snapshot: &Snapshot, issue: &Issue, i18n: &Localizer) -> String {
        let mut lines = vec![i18n.tr(title(issue.category))];
        if let Some(a) = snapshot
            .accounts
            .iter()
            .find(|a| a.id.as_str() == issue.account)
        {
            lines.push(format!("{:?}", a.email.to_string()));
        }
        if issue.category == Category::Schedule {
            lines.push(i18n.tr("problem-schedule-detail"));
        }
        if issue.protection() {
            lines.push(i18n.tr("diag-protection-check"));
        }
        if issue.allocation() {
            lines.push(i18n.tr(if issue.parent_permission() {
                "problem-parent-access"
            } else {
                "problem-allocation"
            }));
        }
        let mut bytes = None;
        if let Some(path) = self.problem_path(snapshot, issue) {
            bytes = path.metadata().ok().map(|m| m.len());
            lines.push(format!("{path:?}"));
        } else if !issue.path.is_empty() {
            lines.push(format!("{:?}", issue.path))
        }
        if let Some(status) = &issue.upload {
            let intent = &status.operation.intent;
            if intent.stage.is_some() {
                bytes = intent
                    .revision
                    .split(':')
                    .next()
                    .and_then(|v| v.parse().ok());
            }
            if let Some(size) = bytes {
                lines.push(i18n.bytes(size))
            }
            lines.push(format!(
                "Google Drive · {:?} / {:?} / {:?}",
                intent.drive,
                intent.parent.as_ref().map_or("", |p| p.as_str()),
                intent.provider_name.as_deref().unwrap_or_default()
            ));
            let date = |s| {
                UNIX_EPOCH
                    .checked_add(Duration::from_secs(s))
                    .filter(|_| s > 0 && s < 253402300800)
                    .map_or_else(|| "—".to_owned(), |t| i18n.date_time(t))
            };
            lines.push(i18n.tr_args(
                "problem-rounds",
                [
                    ("writes", status.writes.to_string().into()),
                    ("checks", status.probes.to_string().into()),
                    ("time", date(status.last_at).into()),
                    ("next", date(status.deadline).into()),
                ],
            ));
            lines.push(i18n.tr(match status.reason.as_str() {
                "permission" => "problem-permissions",
                "unconfirmed" | "legacy" => "problem-verify",
                "rejected" | "preflight" => "problem-rejected",
                _ => "problem-wait",
            }));
        }
        lines.join("\n")
    }
}
