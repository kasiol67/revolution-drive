//! Streaming mounts: an account's whole Drive as a folder, read on demand and
//! written through a staging area.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use revolution_drive_adapter_cache::DiskBlockCache;
use revolution_drive_adapter_fuse::{Mount, StreamBackend};
use revolution_drive_adapter_localfs::DiskStaging;
use revolution_drive_adapter_sqlite::SqliteDriveIndex;
use revolution_drive_application::streaming::{
    Entry, IndexedDrive, NodeAttr, NodeId, StreamConfig, StreamError, StreamState, StreamingDrive,
    UpdateIndex, UploadOutcome,
};
use revolution_drive_domain::{Account, StorageQuota};
use revolution_drive_i18n::Localizer;

use crate::Services;

const QUOTA_TTL: Duration = Duration::from_secs(5 * 60);
/// How often staged files are checked for uploading: new files once quiet
/// (`StreamConfig::new_file_quiet`), failed ones after their backoff.
const UPLOAD_CHECK_INTERVAL: Duration = Duration::from_secs(2);
/// Folders listed at once in the background (stale ones, and subfolders
/// listed ahead of being opened).
const LISTING_WORKERS: usize = 4;

/// Something a mount did that is worth telling, already translated.
#[derive(Debug, Clone)]
pub enum StreamEvent {
    Log(String),
    /// A file changed in Drive while being edited here; this copy kept the edit.
    ConflictCopy {
        account: String,
        name: String,
    },
    /// Uploading failed; the content is safe and will be retried.
    UploadFailed {
        account: String,
        name: String,
        message: String,
    },
}

pub type EventSink = Box<dyn Fn(StreamEvent) + Send + Sync>;

type Drive = IndexedDrive<crate::GoogleDrive, Arc<SqliteDriveIndex>>;

struct AccountStream {
    services: Arc<Services>,
    /// Drive as this mount sees it: listed from the index once it is built.
    drive: Drive,
    cache: Arc<DiskBlockCache>,
    staging: Arc<DiskStaging>,
    account: Account,
    state: StreamState,
    quota: Mutex<Option<(Instant, StorageQuota)>>,
    events: EventSink,
    i18n: Localizer,
    /// Offline items whose folders were listed in this mount already.
    preloaded: Mutex<std::collections::HashSet<revolution_drive_domain::DriveItemId>>,
    /// Wakes the task listing folders in the background.
    refresh: tokio::sync::Notify,
}

type Fs<'a> = StreamingDrive<
    'a,
    crate::GoogleAuthenticator,
    crate::KeyringCredentialStore,
    Drive,
    DiskBlockCache,
    crate::TomlSettingsRepository,
    DiskStaging,
>;

impl AccountStream {
    fn fs(&self) -> Fs<'_> {
        StreamingDrive::new(
            &self.services.tokens,
            &self.drive,
            &*self.cache,
            &self.services.local.settings,
            &*self.staging,
            &self.state,
            &self.account,
            crate::conflict_label(&self.i18n),
        )
    }

    async fn check_session(&self) -> Result<(), StreamError> {
        self.services
            .tokens
            .check_local_session(&self.account)
            .await
            .map_err(StreamError::Failed)
    }
    fn log_outcome(&self, outcome: &UploadOutcome) {
        if let Some(copy) = &outcome.conflict_copy {
            (self.events)(StreamEvent::ConflictCopy {
                account: self.account.email.to_string(),
                name: copy.clone(),
            });
        }
    }

    /// Lets the background task list what browsing queued.
    fn wake_refresh(&self) {
        if self.fs().refresh_pending() {
            self.refresh.notify_one();
        }
    }

    /// Lists queued folders, `LISTING_WORKERS` at a time, until none is left.
    async fn refresh_listings(self: &Arc<Self>) {
        let mut workers = tokio::task::JoinSet::new();
        for _ in 0..LISTING_WORKERS {
            let stream = self.clone();
            workers.spawn(async move { while stream.fs().refresh_next().await {} });
        }
        while workers.join_next().await.is_some() {}
    }

    /// Brings the index up to date and forgets the listings it changed.
    /// Failures (e.g. offline) are told once, until it works again.
    async fn update_index(&self, failing: &mut bool) {
        let index = &*self.services.local.index;
        let result = UpdateIndex::new(
            &self.services.tokens,
            &self.services.drive,
            index,
            &self.services.local.accounts,
        )
        .execute(&self.account)
        .await;
        let _ = record_refresh(
            &self.services.local.state,
            &self.account.id,
            result.as_ref().err(),
        );
        match result {
            Ok(update) => {
                self.state.index_changed(&update);
                *failing = false;
            }
            Err(e) if !*failing => {
                *failing = true;
                self.report(&StreamError::Failed(e));
            }
            Err(_) => {}
        }
    }

    async fn retry_uploads(&self) {
        for (name, result) in self.fs().poll_pending().await {
            match result {
                Ok(outcome) => self.log_outcome(&outcome),
                Err(e) => (self.events)(StreamEvent::UploadFailed {
                    account: self.account.email.to_string(),
                    name,
                    message: self.i18n.app_error(&e),
                }),
            }
        }
    }
}

fn record_refresh(
    state: &revolution_drive_adapter_sqlite::SqliteSyncState,
    owner: &revolution_drive_domain::AccountId,
    error: Option<&revolution_drive_application::AppError>,
) -> Result<(), revolution_drive_application::ports::PortError> {
    use crate::problems::Category;
    use revolution_drive_application::AppError;
    state.signal_refresh(
        owner,
        error.map(|e| match e {
            AppError::Auth(_)
            | AppError::Credentials(_)
            | AppError::MissingCredentials(_)
            | AppError::AccountNotFound(_) => Category::SignIn,
            AppError::Drive(e) if e.is_revoked() || e.is_locked() => Category::SignIn,
            AppError::Drive(_) => Category::Offline,
            _ => Category::Storage,
        }),
    )
}
impl StreamBackend for AccountStream {
    fn attr(&self, id: NodeId) -> Option<NodeAttr> {
        self.fs().attr(id)
    }

    async fn list(&self, dir: NodeId) -> Result<Vec<Entry>, StreamError> {
        self.check_session().await?;
        let entries = self.fs().list(dir).await;
        self.wake_refresh();
        entries
    }

    async fn lookup(&self, dir: NodeId, name: &str) -> Result<Option<Entry>, StreamError> {
        self.check_session().await?;
        let entry = self.fs().lookup(dir, name).await;
        self.wake_refresh();
        entry
    }

    async fn read(&self, id: NodeId, offset: u64, size: u32) -> Result<Vec<u8>, StreamError> {
        self.check_session().await?;
        self.fs().read(id, offset, size).await
    }

    async fn create(&self, dir: NodeId, name: &str) -> Result<Entry, StreamError> {
        self.check_session().await?;
        self.fs().create(dir, name).await
    }

    async fn open_write(&self, id: NodeId, truncate: bool) -> Result<(), StreamError> {
        self.check_session().await?;
        self.fs().open_write(id, truncate).await
    }

    fn write(&self, id: NodeId, offset: u64, data: &[u8]) -> Result<u32, StreamError> {
        self.fs().write(id, offset, data)
    }

    async fn set_len(&self, id: NodeId, len: u64) -> Result<(), StreamError> {
        self.check_session().await?;
        self.fs().set_len(id, len).await
    }

    async fn flush(&self, id: NodeId) -> Result<(), StreamError> {
        if let Some(outcome) = self.fs().flush(id).await? {
            self.log_outcome(&outcome);
        }
        Ok(())
    }

    async fn mkdir(&self, dir: NodeId, name: &str) -> Result<Entry, StreamError> {
        self.check_session().await?;
        self.fs().mkdir(dir, name).await
    }

    async fn unlink(&self, dir: NodeId, name: &str) -> Result<(), StreamError> {
        self.check_session().await?;
        self.fs().unlink(dir, name).await
    }

    async fn rmdir(&self, dir: NodeId, name: &str) -> Result<(), StreamError> {
        self.check_session().await?;
        self.fs().rmdir(dir, name).await
    }

    async fn rename(
        &self,
        dir: NodeId,
        name: &str,
        new_dir: NodeId,
        new_name: &str,
    ) -> Result<(), StreamError> {
        self.check_session().await?;
        self.fs().rename(dir, name, new_dir, new_name).await
    }

    async fn quota(&self) -> Option<StorageQuota> {
        self.check_session().await.ok()?;
        if let Some((at, quota)) = *self.quota.lock().ok()?
            && at.elapsed() < QUOTA_TTL
        {
            return Some(quota);
        }
        let info = self
            .services
            .account_status()
            .execute(&self.account)
            .await
            .ok()?;
        *self.quota.lock().ok()? = Some((Instant::now(), info.quota));
        Some(info.quota)
    }

    fn report(&self, error: &StreamError) {
        let message = match error {
            StreamError::Failed(e) => self.i18n.app_error(e),
            other => format!("{other:?}"),
        };
        (self.events)(StreamEvent::Log(format!(
            "{}: {message}",
            self.account.email
        )));
    }
}

/// Opens the block cache in the XDG cache directory, shared by all accounts.
pub fn open_cache(i18n: &Localizer, limit: u64) -> Result<Arc<DiskBlockCache>, String> {
    let dir = revolution_drive_adapter_config::cache_dir()
        .ok_or_else(|| i18n.tr("error-no-config-dir"))?;
    let active = super::active_data().ok_or_else(|| i18n.tr("recovery-blocked"))?;
    let dir = if Some(&active) == revolution_drive_adapter_config::data_dir().as_ref() {
        dir
    } else {
        dir.join("profiles").join(
            active
                .file_name()
                .ok_or_else(|| i18n.tr("recovery-blocked"))?,
        )
    };
    let journal = revolution_drive_adapter_sqlite::Profile::open(&active)
        .map_err(|_| i18n.tr("recovery-blocked"))?
        .0;
    DiskBlockCache::open(dir.join("blocks-v2"), limit)
        .map(|cache| Arc::new(cache.with_journal(Arc::new(journal))))
        .map_err(|e| i18n.tr_args("error-storage", [("details", e.to_string().into())]))
}

/// A mounted account; dropping it stops retrying uploads and unmounts.
pub struct StreamMount {
    _mount: Mount,
    retry: tokio::task::JoinHandle<()>,
    refresh: tokio::task::JoinHandle<()>,
    index: tokio::task::JoinHandle<()>,
    stream: Arc<AccountStream>,
}

/// Lists offline folders in a mount ahead of time, so they can be browsed
/// without internet.
#[derive(Clone)]
pub struct Preloader(Arc<AccountStream>);

impl Preloader {
    /// Each item once per mount; failures are retried on the next call.
    pub async fn preload(&self, ids: &[revolution_drive_domain::DriveItemId]) {
        for id in ids {
            let done = self.0.preloaded.lock().is_ok_and(|p| p.contains(id));
            if done {
                continue;
            }
            if self.0.fs().preload(id).await.is_ok()
                && let Ok(mut preloaded) = self.0.preloaded.lock()
            {
                preloaded.insert(id.clone());
            }
        }
        self.0.wake_refresh();
    }
}

impl StreamMount {
    pub fn preloader(&self) -> Preloader {
        Preloader(self.stream.clone())
    }
}

impl Drop for StreamMount {
    fn drop(&mut self) {
        self.retry.abort();
        self.refresh.abort();
        self.index.abort();
    }
}

/// Mounts `account`'s Drive at `mountpoint`, answering on the current Tokio
/// runtime. Content written but not uploaded before (e.g. while offline, or
/// before a restart) is shown again and uploaded.
pub fn mount(
    services: Arc<Services>,
    cache: Arc<DiskBlockCache>,
    account: Account,
    mountpoint: &Path,
    i18n: Localizer,
    events: EventSink,
) -> Result<StreamMount, String> {
    use revolution_drive_application::ports::{
        AccountRepository, LocalFileSystem, SettingsRepository, SyncStateStore,
    };
    // Also serialize custom mount setup across different accounts and
    // against sync-root moves. Check ancestors before any mkdir or traversal.
    let storage = |e| i18n.app_error(&revolution_drive_application::AppError::Storage(e));
    let _config = services.local.settings.begin_change().map_err(storage)?;
    services
        .local
        .fs
        .ensure_unmounted(mountpoint)
        .map_err(storage)?;
    if !services
        .local
        .accounts
        .list()
        .map_err(storage)?
        .iter()
        .any(|a| a.id == account.id && a.email == account.email)
    {
        return Err(
            i18n.app_error(&revolution_drive_application::AppError::AccountNotFound(
                account.email.clone(),
            )),
        );
    }
    let _guard = services
        .local
        .state
        .try_lock(&account.id)
        .map_err(|e| i18n.app_error(&revolution_drive_application::AppError::Storage(e)))?
        .ok_or_else(|| i18n.tr("error-sync-in-progress"))?;
    let settings = services
        .local
        .get_settings()
        .execute()
        .map_err(|e| i18n.app_error(&e))?;
    let invalid = || {
        i18n.tr_args(
            "error-mount-not-empty",
            [("path", mountpoint.display().to_string().into())],
        )
    };
    if !allowed_mount(&settings, &account, mountpoint)
        || !services.local.settings.valid_root(mountpoint)
    {
        return Err(invalid());
    }
    let staging = open_staging(&i18n, &account)?;
    staging.acquire_mount().map_err(|_| {
        i18n.tr_args(
            "cli-stream-already-mounted",
            [("email", account.email.to_string().into())],
        )
    })?;
    services
        .local
        .fs
        .create_dir_all(mountpoint)
        .map_err(|_| invalid())?;
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(mountpoint).map_err(|_| invalid())?;
    if !meta.is_dir()
        || meta.uid() != rustix::process::geteuid().as_raw()
        || !is_empty_dir(mountpoint)
        || !services.local.settings.valid_root(mountpoint)
    {
        return Err(invalid());
    }

    let drive = IndexedDrive::new(
        services.drive.clone(),
        services.local.index.clone(),
        account.id.clone(),
        revolution_drive_adapter_config::TomlAccountRepository::new(services.local.accounts.path()),
    );
    let stream = Arc::new(AccountStream {
        drive,
        services,
        cache,
        staging: Arc::new(staging),
        account,
        state: StreamState::new(StreamConfig::default()),
        quota: Mutex::default(),
        events,
        i18n: i18n.clone(),
        preloaded: Mutex::default(),
        refresh: tokio::sync::Notify::new(),
    });
    let pending = stream.fs().recover().map_err(|e| i18n.app_error(&e))?;
    if pending > 0 {
        (stream.events)(StreamEvent::Log(
            i18n.tr_args("stream-pending", [("count", pending.into())]),
        ));
    }
    let mount = revolution_drive_adapter_fuse::mount(
        stream.clone(),
        mountpoint,
        tokio::runtime::Handle::current(),
    )
    .map_err(|e| {
        i18n.tr_args(
            "error-mount",
            [
                ("path", mountpoint.display().to_string().into()),
                ("details", e.to_string().into()),
            ],
        )
    })?;
    let retrying = stream.clone();
    let retry = tokio::spawn(async move {
        loop {
            retrying.retry_uploads().await;
            tokio::time::sleep(UPLOAD_CHECK_INTERVAL).await;
        }
    });
    let indexing = stream.clone();
    let index = tokio::spawn(async move {
        let mut failing = false;
        loop {
            indexing.update_index(&mut failing).await;
            let interval = indexing.services.local.get_settings().execute().map_or(
                revolution_drive_domain::Settings::DEFAULT_POLL_INTERVAL_SECS,
                |s| s.poll_interval_secs,
            );
            tokio::time::sleep(Duration::from_secs(interval)).await;
        }
    });
    let refreshing = stream.clone();
    let refresh = tokio::spawn(async move {
        loop {
            refreshing.refresh.notified().await;
            refreshing.refresh_listings().await;
        }
    });
    Ok(StreamMount {
        _mount: mount,
        retry,
        refresh,
        index,
        stream,
    })
}

/// The account's streamed files not uploaded yet. One folder per account:
/// its pending files belong to its Drive.
pub fn open_staging(i18n: &Localizer, account: &Account) -> Result<DiskStaging, String> {
    let data = super::active_data().ok_or_else(|| i18n.tr("error-no-config-dir"))?;
    DiskStaging::open(&data.join("staging"), &account.id)
        .map_err(|e| i18n.tr_args("error-storage", [("details", e.to_string().into())]))
}

fn allowed_mount(
    settings: &revolution_drive_domain::Settings,
    account: &Account,
    path: &Path,
) -> bool {
    let root = &settings.sync_root;
    (path == settings.account_dir(account)
        && settings.mode(&account.id) == revolution_drive_domain::SyncMode::Stream)
        || (!path.starts_with(root) && !root.starts_with(path))
}

#[test]
fn custom_mount_cannot_cover_another_account() {
    use revolution_drive_domain::{AccountId, Email};
    let a = Account {
        id: AccountId::new("1"),
        email: Email::parse("a@example.invalid").unwrap(),
        display_name: None,
    };
    let b = Account {
        id: AccountId::new("2"),
        ..a.clone()
    };
    let mut s = crate::default_settings(&Localizer::from_system()).unwrap();
    assert!(!allowed_mount(&s, &a, &s.account_dir(&a)));
    s.set_mode(&a.id, revolution_drive_domain::SyncMode::Stream);
    assert!(allowed_mount(&s, &a, &s.account_dir(&a)));
    for p in [
        s.sync_root.clone(),
        s.account_dir(&b),
        s.account_dir(&b).join("nested"),
        s.sync_root.parent().unwrap().to_path_buf(),
    ] {
        assert!(!allowed_mount(&s, &a, &p));
    }
}
/// Whether a folder is empty (or missing), so a Drive can be mounted on it.
pub fn is_empty_dir(path: &Path) -> bool {
    match std::fs::read_dir(path) {
        Ok(mut entries) => entries.next().is_none(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

#[test]
fn refresh_warnings_track_revocation_and_clear_independently_of_mounts() {
    private_volume!();
    use crate::problems::{Category, Request};
    use revolution_drive_adapter_sqlite::Profile;
    use revolution_drive_application::{AppError, ports::PortError};
    use revolution_drive_domain::{AccountId, Email};
    let temp = tempfile::tempdir().unwrap();
    let state = Profile::initialize(temp.path()).unwrap().0;
    let owners = [AccountId::new("one"), AccountId::new("two")];
    let a = &owners[0];
    state.signal(a.as_str(), Some(Category::Mount)).unwrap();
    for (error, kind) in [
        (
            AppError::MissingCredentials(Email::parse("one@example.invalid").unwrap()),
            Category::SignIn,
        ),
        (AppError::Drive(PortError::revoked()), Category::SignIn),
        (
            AppError::Drive(PortError::new("offline")),
            Category::Offline,
        ),
        (AppError::Storage(PortError::isolation()), Category::Storage),
    ] {
        record_refresh(&state, a, Some(&error)).unwrap();
        let view = state.problems(&owners, "1", Request::Inspect).unwrap();
        assert_eq!(view.issues.len(), 2);
        assert!(view.issues.iter().all(|i| i.account == "one"));
        assert!(view.issues.iter().any(|i| i.category == kind));
    }
    drop(state);
    let state = Profile::open(temp.path()).unwrap().0;
    let notice = state.problems(&owners, "1", Request::Poll(true)).unwrap();
    assert_eq!(notice.notices.len(), 2);
    record_refresh(&state, a, None).unwrap();
    let remaining = state.problems(&owners, "1", Request::Poll(true)).unwrap();
    assert_eq!(remaining.issues.len(), 1);
    assert_eq!(remaining.issues[0].category, Category::Mount);
    assert_eq!(remaining.withdraw.len(), 1);
}
