//! Composition root shared by the front-ends: builds the concrete adapters.
//! Each failure is returned as a localized message, ready to show.

#[cfg(all(feature = "isolated-fixtures", not(debug_assertions)))]
compile_error!("isolated-fixtures is restricted to regression debug builds");
#[cfg(test)]
#[macro_use]
#[path = "../../adapter-sqlite/src/test_volume.rs"]
mod test_volume;

pub mod diagnostics;
pub mod host;
pub mod recovery;
pub mod stream;

use std::collections::BTreeMap;
use std::sync::Arc;

use revolution_drive_adapter_config::{TomlAccountRepository, TomlSettingsRepository};

pub use revolution_drive_adapter_google::ClientConfig;
use revolution_drive_adapter_google::{CallbackPage, GoogleDrive, http_client};
pub mod problems;
mod profiles;
pub use profiles::{GoogleAuthenticator, PendingSignIn};
use revolution_drive_adapter_keyring::KeyringCredentialStore;
use revolution_drive_adapter_localfs::Filesystem;
use revolution_drive_adapter_sqlite::{Profile, SqliteDriveIndex, SqliteSyncState};
use revolution_drive_application::TokenProvider;
use revolution_drive_application::background::BackgroundSync;
use revolution_drive_application::ports::SettingsRepository;
use revolution_drive_application::use_cases::{
    AddAccount, BrowseDrive, ChangeSelection, DriveTrash, GetAccountStatus, GetSettings,
    ListAccounts, RemoveAccount, SetCacheLimit, SetNotifications, SetSyncMode, SetSyncRoot,
    SyncAccount,
};
use revolution_drive_domain::Settings;
use revolution_drive_i18n::Localizer;

pub type Tokens = TokenProvider<GoogleAuthenticator, KeyringCredentialStore>;

/// Default sync folder, inside the home directory.
const DEFAULT_SYNC_DIR: &str = "RevolutionDrive";

/// Adapters that only touch local files. Enough for commands that need no
/// network or keyring access.
pub struct LocalServices {
    pub accounts: TomlAccountRepository,
    pub settings: TomlSettingsRepository,
    pub fs: Filesystem,
    pub state: SqliteSyncState,
    /// Shared with the mounts of streamed accounts.
    pub index: Arc<SqliteDriveIndex>,
}

fn client_storage(
    path: &std::path::Path,
) -> Result<(), revolution_drive_application::ports::PortError> {
    #[cfg(all(debug_assertions, any(test, feature = "isolated-fixtures")))]
    if (path.starts_with("/tmp") || path.starts_with("/home/test"))
        && std::fs::read_to_string("/proc/net/dev").is_ok_and(|s| {
            s.lines()
                .skip(2)
                .filter_map(|line| line.split_once(':').map(|v| v.0.trim()))
                .eq(["lo"])
        })
    {
        // No real home, network or credentials. All profile and SQLite checks
        // still run on the private, volatile filesystem of the test container.
        return Ok(());
    }
    Profile::require_durable(path)
}

fn active_data() -> Option<std::path::PathBuf> {
    let base = revolution_drive_adapter_config::data_dir()?;
    client_storage(&base).ok()?;
    revolution_drive_adapter_sqlite::recovery::current(&base).ok()
}
fn active_settings(i18n: &Localizer) -> Result<TomlSettingsRepository, String> {
    let blocked = || i18n.tr("recovery-blocked");
    let base = revolution_drive_adapter_config::data_dir().ok_or_else(blocked)?;
    let active = active_data().ok_or_else(blocked)?;
    let defaults = default_settings(i18n)?;
    if active == base {
        return TomlSettingsRepository::in_config_dir(defaults).ok_or_else(blocked);
    }
    let path = recovery::settings_path(&active).ok_or_else(blocked)?;
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(blocked());
    }
    Ok(TomlSettingsRepository::new(path, defaults))
}

impl LocalServices {
    pub fn new(i18n: &Localizer) -> Result<Self, String> {
        Self::open(i18n, false)
    }
    pub fn initialize(i18n: &Localizer) -> Result<(), String> {
        Self::open(i18n, true).map(drop)
    }
    pub fn first_setup() -> bool {
        use revolution_drive_adapter_config::{config_dir, credentials_dir, data_dir};
        let (Some(data), Some(config), Some(credentials)) =
            (data_dir(), config_dir(), credentials_dir())
        else {
            return false;
        };
        let absent = |p: &std::path::Path| matches!(std::fs::symlink_metadata(p),Err(e) if e.kind()==std::io::ErrorKind::NotFound);
        client_storage(&data).is_ok()
            && [
                config.join("accounts.toml"),
                config.join("settings.toml"),
                credentials,
            ]
            .iter()
            .all(|p| absent(p))
            && (absent(&data) || std::fs::read_dir(data).is_ok_and(|mut dir| dir.next().is_none()))
    }
    /// Available even when service startup, Drive and the keyring are unavailable.
    pub fn incident_warning(lang: &Localizer, target: Option<&str>) -> Option<String> {
        let root = active_data()?;
        client_storage(&root).ok()?;
        let notice = Profile::mass_notice(&root, target)?;
        Some(Self::format_incident(lang, &notice))
    }
    /// The startup alert has no live services or writable notice ledger.
    /// Its opaque action is resolved against the current revision on click.
    pub fn incident_notification(lang: &Localizer) -> Option<String> {
        let settings = active_settings(lang).ok()?;
        if !GetSettings::new(&settings).execute().ok()?.notifications {
            return None;
        }
        let root = active_data()?;
        client_storage(&root).ok()?;
        Some(Profile::mass_notice(&root, None)?.key)
    }
    pub fn format_incident(
        lang: &Localizer,
        notice: &revolution_drive_adapter_sqlite::problems::MassNotice,
    ) -> String {
        use revolution_drive_application::mass_changes::{MassStatus, Rule, TOTAL_WINDOW};
        let MassStatus::Alarm(counts) = notice.status else {
            return lang.tr("mass-unavailable");
        };
        let mut lines = vec![lang.tr("mass-notification")];
        let files = lang.tr_args("mass-count", [("count", counts.total().into())]);
        lines.push(lang.tr_args(
            "mass-total",
            [("files", files.into()), ("seconds", TOTAL_WINDOW.into())],
        ));
        lines.push(
            lang.tr_args(
                "mass-breakdown",
                ["add", "replace", "remove", "rename", "extension", "move"]
                    .into_iter()
                    .zip(
                        counts
                            .categories
                            .map(revolution_drive_i18n::FluentValue::from),
                    ),
            ),
        );
        for result in counts.rules() {
            let name = lang.tr(match result.rule {
                Rule::All => "mass-all",
                Rule::Content => "mass-content",
                Rule::Deletions => "mass-deletions",
                Rule::Renames => "mass-renames",
                Rule::Extensions => "mass-extensions",
            });
            lines.push(lang.tr_args(
                if result.reached() {
                    "mass-trigger"
                } else {
                    "mass-rule"
                },
                [
                    ("name", name.into()),
                    ("count", result.count.into()),
                    ("threshold", result.threshold.into()),
                    ("seconds", result.seconds.into()),
                ],
            ));
        }
        lines.push(lang.tr("mass-detected"));
        if notice.incomplete {
            lines.push(lang.tr("mass-limited"));
        }
        if let Some(at) = notice
            .detected
            .and_then(|t| std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(t)))
        {
            lines.push(lang.tr_args(
                "mass-scope",
                [
                    ("when", lang.date_time(at).into()),
                    ("accounts", notice.accounts.into()),
                ],
            ));
            if notice.incoming {
                lines.push(lang.tr("mass-incoming"));
            }
            if notice.outgoing {
                lines.push(lang.tr("mass-outgoing"));
            }
            lines.push(lang.tr_args(
                "mass-revision",
                [
                    ("revision", notice.revision.into()),
                    ("folders", notice.folders.into()),
                ],
            ));
        }
        lines.join("\n")
    }
    pub fn open_maintenance(token: &str) -> Option<String> {
        let root = active_data()?;
        client_storage(&root).ok()?;
        Profile::open_maintenance(&root, token)
    }
    pub fn pause_status(i18n: &Localizer) -> Option<String> {
        use revolution_drive_adapter_sqlite::recovery::Incident;
        let blocked = || Some(i18n.tr("recovery-blocked"));
        let Some(data) = active_data() else {
            return blocked();
        };
        if client_storage(&data).is_err() {
            return blocked();
        }
        let warning = Self::incident_warning(i18n, None);
        let recovery = match Incident::status(&data) {
            Ok(Some(incident)) if incident.phase == "incomplete-search" => {
                Some(i18n.tr("diag-incomplete-copy"))
            }
            Ok(Some(incident)) if incident.needs_setup() => {
                let reason = if !incident.missing {
                    "setup-damaged"
                } else if incident.rejected.is_empty() {
                    "setup-missing"
                } else {
                    "setup-rejected"
                };
                Some(format!(
                    "{} {}",
                    i18n.tr(reason),
                    i18n.tr("reconstruct-needed")
                ))
            }
            Ok(Some(incident)) if incident.phase == "comparison-required" => {
                Some(i18n.tr("recovery-paused"))
            }
            Ok(None) if matches!(Profile::paused(&data), Ok(false)) => None,
            Ok(None) if warning.is_some() => None,
            Ok(None) => blocked(),
            _ => blocked(),
        };
        match (warning, recovery) {
            (Some(mass), Some(recovery)) => Some(format!("{mass}\n{recovery}")),
            (warning, recovery) => warning.or(recovery),
        }
    }
    fn open(i18n: &Localizer, setup: bool) -> Result<Self, String> {
        let no_config_dir = || i18n.tr("error-no-config-dir");
        let data = active_data().ok_or_else(|| i18n.tr("recovery-blocked"))?;
        client_storage(&data).map_err(|_| i18n.tr("recovery-blocked"))?;
        let accounts = TomlAccountRepository::in_config_dir().ok_or_else(no_config_dir)?;
        let settings = active_settings(i18n)?;
        let current = settings.load().map_err(|_| i18n.tr("error-isolation"))?;
        let stream_evidence = !current.streamed.is_empty() || !current.offline.is_empty();
        let root = current.sync_root;
        if !settings.valid_root(&root)
            || !root.is_absolute()
            || root.starts_with(&data)
            || data.starts_with(&root)
            || root
                .canonicalize()
                .is_ok_and(|r| r.starts_with(&data) || data.starts_with(r))
        {
            return Err(i18n.tr("error-isolation"));
        }
        let opened = if setup {
            if !Self::first_setup() {
                return Err(i18n.tr("recovery-blocked"));
            }
            Profile::initialize(&data)
        } else {
            if Self::first_setup() {
                return Err(i18n.tr("profile-needed"));
            }
            Profile::open_configured(&data, stream_evidence)
        };
        let (state, index) = opened
            .map_err(|_| Self::pause_status(i18n).unwrap_or_else(|| i18n.tr("recovery-blocked")))?;
        Ok(Self {
            accounts,
            settings,
            fs: Filesystem,
            state,
            index: Arc::new(index),
        })
    }

    pub fn list_accounts(&self) -> ListAccounts<'_, TomlAccountRepository> {
        ListAccounts::new(&self.accounts)
    }

    pub fn get_settings(&self) -> GetSettings<'_, TomlSettingsRepository> {
        GetSettings::new(&self.settings)
    }

    /// `staging` is the account's (see [`stream::open_staging`]).
    pub fn set_sync_mode<'a>(
        &'a self,
        staging: &'a revolution_drive_adapter_localfs::DiskStaging,
    ) -> SetSyncMode<
        'a,
        TomlSettingsRepository,
        SqliteSyncState,
        Filesystem,
        revolution_drive_adapter_localfs::DiskStaging,
    > {
        SetSyncMode::new(
            &self.settings,
            &self.state,
            &self.fs,
            staging,
            &self.accounts,
        )
    }

    /// Mark every affected identity before publishing the new policy. A
    /// failed settings write leaves a conservative recheck, never a deletion.
    pub fn set_temporary_files(
        &self,
        previous: &revolution_drive_domain::local_name::TemporaryFiles,
        next: revolution_drive_domain::local_name::TemporaryFiles,
    ) -> Result<(), revolution_drive_application::ports::PortError> {
        use revolution_drive_application::ports::{
            AccountRepository, PortError, SyncStateStore, SyncedKind,
        };
        let _lock = self.settings.begin_change()?;
        let mut settings = self.settings.load()?;
        if settings.temporary != *previous {
            return Err(PortError::isolation());
        }
        let mut leases = Vec::new();
        for account in self.accounts.list()? {
            if settings.mode(&account.id) != revolution_drive_domain::SyncMode::Mirror {
                continue;
            }
            leases.push(
                self.state
                    .try_lock(&account.id)?
                    .ok_or_else(PortError::isolation)?,
            );
            for item in self.state.items(&account.id)? {
                if item.kind != SyncedKind::Folder && previous.recheck_assignment(&next, &item.path)
                {
                    self.state.filter_boundary(&account.id, &item, true)?;
                }
            }
        }
        settings.temporary = next;
        self.settings.save(&settings)
    }

    pub fn set_notifications(&self) -> SetNotifications<'_, TomlSettingsRepository> {
        SetNotifications::new(&self.settings)
    }

    pub fn set_cache_limit(&self) -> SetCacheLimit<'_, TomlSettingsRepository> {
        SetCacheLimit::new(&self.settings)
    }

    pub fn set_sync_root(
        &self,
    ) -> SetSyncRoot<'_, TomlSettingsRepository, TomlAccountRepository, Filesystem, SqliteSyncState>
    {
        SetSyncRoot::new(&self.settings, &self.accounts, &self.fs, &self.state)
    }
}

/// Every adapter, including Google and the keyring.
pub struct Services {
    pub local: LocalServices,
    pub tokens: Tokens,
    pub drive: GoogleDrive,
}

impl Services {
    pub async fn new(i18n: &Localizer) -> Result<Self, String> {
        let language = i18n.clone();
        let local = tokio::task::spawn_blocking(move || LocalServices::new(&language))
            .await
            .map_err(|_| i18n.tr("recovery-blocked"))??;

        local
            .get_settings()
            .execute()
            .map_err(|e| i18n.app_error(&e))?;
        let tokens = recovery_tokens(i18n)?;
        let http = http_client();
        let drive = GoogleDrive::new(http).with_journal(Arc::new(local.state.clone()));
        Ok(Self {
            local,
            tokens,
            drive,
        })
    }

    pub fn add_account(
        &self,
    ) -> AddAccount<
        '_,
        GoogleAuthenticator,
        KeyringCredentialStore,
        GoogleDrive,
        TomlAccountRepository,
        TomlSettingsRepository,
        Filesystem,
    > {
        AddAccount::new(
            &self.tokens,
            &self.drive,
            &self.local.accounts,
            &self.local.settings,
            &self.local.fs,
        )
    }

    pub fn account_status(
        &self,
    ) -> GetAccountStatus<
        '_,
        GoogleAuthenticator,
        KeyringCredentialStore,
        GoogleDrive,
        TomlAccountRepository,
    > {
        GetAccountStatus::new(&self.tokens, &self.drive, &self.local.accounts)
    }

    pub fn remove_account(
        &self,
    ) -> RemoveAccount<
        '_,
        GoogleAuthenticator,
        KeyringCredentialStore,
        TomlAccountRepository,
        TomlSettingsRepository,
        Arc<SqliteDriveIndex>,
        SqliteSyncState,
    > {
        RemoveAccount::new(
            &self.tokens,
            &self.local.accounts,
            &self.local.settings,
            &self.local.index,
            &self.local.state,
        )
    }

    pub fn browse_drive(
        &self,
    ) -> BrowseDrive<
        '_,
        GoogleAuthenticator,
        KeyringCredentialStore,
        GoogleDrive,
        TomlSettingsRepository,
    > {
        BrowseDrive::new(&self.tokens, &self.drive, &self.local.settings)
    }

    #[allow(clippy::type_complexity)]
    pub fn change_selection(
        &self,
    ) -> ChangeSelection<
        '_,
        GoogleAuthenticator,
        KeyringCredentialStore,
        GoogleDrive,
        TomlSettingsRepository,
        Filesystem,
        SqliteSyncState,
    > {
        ChangeSelection::new(
            &self.tokens,
            &self.drive,
            &self.local.settings,
            &self.local.fs,
            &self.local.state,
        )
    }
}

impl Services {
    #[allow(clippy::type_complexity)]
    pub fn sync_account(
        &self,
    ) -> SyncAccount<
        '_,
        GoogleAuthenticator,
        KeyringCredentialStore,
        GoogleDrive,
        Filesystem,
        TomlSettingsRepository,
        SqliteSyncState,
    > {
        SyncAccount::new(
            &self.tokens,
            &self.drive,
            &self.local.fs,
            &self.local.settings,
            &self.local.state,
        )
        .with_accounts(&self.local.accounts)
    }
}

impl Services {
    #[allow(clippy::type_complexity)]
    pub fn background_sync(
        &self,
    ) -> BackgroundSync<
        '_,
        GoogleAuthenticator,
        KeyringCredentialStore,
        GoogleDrive,
        Filesystem,
        TomlSettingsRepository,
        SqliteSyncState,
        TomlAccountRepository,
    > {
        BackgroundSync::new(
            &self.tokens,
            &self.drive,
            &self.local.fs,
            &self.local.settings,
            &self.local.state,
            &self.local.accounts,
        )
    }
}

impl Services {
    /// `cache` is the shared block cache (see [`stream::open_cache`]).
    pub fn offline<'a>(
        &'a self,
        cache: &'a revolution_drive_adapter_cache::DiskBlockCache,
    ) -> revolution_drive_application::use_cases::Offline<
        'a,
        GoogleAuthenticator,
        KeyringCredentialStore,
        GoogleDrive,
        revolution_drive_adapter_cache::DiskBlockCache,
        TomlSettingsRepository,
        Arc<SqliteDriveIndex>,
    > {
        let block_size =
            revolution_drive_application::streaming::StreamConfig::default().block_size;
        revolution_drive_application::use_cases::Offline::new(
            &self.tokens,
            &self.drive,
            cache,
            &self.local.settings,
            &self.local.index,
            block_size,
        )
    }

    pub fn drive_trash(
        &self,
    ) -> DriveTrash<
        '_,
        GoogleAuthenticator,
        KeyringCredentialStore,
        GoogleDrive,
        TomlSettingsRepository,
    > {
        DriveTrash::new(&self.tokens, &self.drive, &self.local.settings)
    }
}

/// Label for conflict copies, with the local date and time:
/// `report (conflicted copy 2026-10-23 14-30).pdf`.
pub fn conflict_label(_i18n: &Localizer) -> String {
    let now = jiff::ZonedDateTime::now()
        .strftime("%Y-%m-%d %H-%M")
        .to_string();
    format!("conflict-{now}")
}

/// `~/RevolutionDrive`, with stable first-run folder names.
fn default_settings(i18n: &Localizer) -> Result<Settings, String> {
    let home = std::env::home_dir().ok_or_else(|| i18n.tr("error-no-config-dir"))?;
    Ok(Settings {
        sync_root: home.join(DEFAULT_SYNC_DIR),
        my_drive_folder: "My Drive".into(),
        shared_drives_folder: "Shared drives".into(),
        poll_interval_secs: Settings::DEFAULT_POLL_INTERVAL_SECS,
        notifications: true,
        temporary: Default::default(),
        streamed: std::collections::BTreeSet::new(),
        offline: BTreeMap::new(),
        cache_limit: Settings::DEFAULT_CACHE_LIMIT,
        selections: BTreeMap::new(),
    })
}

fn recovery_tokens(i18n: &Localizer) -> Result<Tokens, String> {
    let page = CallbackPage {
        success: i18n.tr("auth-callback-success"),
        failure: i18n.tr("auth-callback-failure"),
    };
    let credentials = KeyringCredentialStore::new(
        revolution_drive_adapter_config::credentials_dir()
            .ok_or_else(|| i18n.tr("error-no-config-dir"))?,
    )
    .map_err(|_| i18n.tr("gui-keyring-body"))?;
    Ok(TokenProvider::new(
        GoogleAuthenticator::new(credentials.clone(), page),
        credentials,
    ))
}

#[test]
fn same_incident_explanation_in_gui_and_cli_status() {
    private_volume!();
    use revolution_drive_application::ports::{Change, Journal, MassFile};
    use revolution_drive_domain::{AccountId, DriveItemId};
    let root = revolution_drive_adapter_config::data_dir().unwrap();
    let state = Profile::initialize(&root).unwrap().0;
    let changes: Vec<_> = (0..100)
        .map(|id| {
            (
                MassFile::item(
                    "private-drive",
                    &DriveItemId::new(format!("private-file-{id}")),
                )
                .unwrap(),
                if id == 99 {
                    Change::Extension
                } else {
                    Change::Rename
                },
            )
        })
        .collect();
    assert!(
        state
            .observe(&AccountId::new("private-account"), &changes)
            .is_err()
    );
    drop(state);
    let path = root.join("installation.json");
    let original = std::fs::read(&path).unwrap();
    for tag in ["en-US", "pl", "es", "pt-BR"] {
        let lang = Localizer::new(tag);
        let gui = LocalServices::incident_warning(&lang, None).unwrap();
        assert_eq!(
            LocalServices::pause_status(&lang).as_deref(),
            Some(gui.as_str())
        );
        let token = LocalServices::incident_notification(&lang).unwrap();
        assert!(!token.contains("private-"));
        assert_eq!(
            LocalServices::incident_warning(&lang, Some(&token)),
            Some(gui.clone())
        );
        assert!(gui.contains(&lang.tr("mass-detected")));
        assert!(gui.contains(&lang.tr("mass-limited")));
        assert!(gui.starts_with(&lang.tr("mass-notification")));
        assert!(!gui.contains("private-") && !gui.contains("mass-") && !gui.contains('$'));
        assert!(gui.contains(&lang.tr_args("mass-count", [("count", 100.into())])));
        let expected = lang.tr_args(
            "mass-trigger",
            [
                ("name", lang.tr("mass-renames").into()),
                ("count", 100.into()),
                ("threshold", 100.into()),
                ("seconds", 30.into()),
            ],
        );
        assert!(gui.lines().any(|line| line == expected));
        let extension = lang.tr_args(
            "mass-rule",
            [
                ("name", lang.tr("mass-extensions").into()),
                ("count", 1.into()),
                ("threshold", 30.into()),
                ("seconds", 30.into()),
            ],
        );
        assert!(gui.lines().any(|line| line == extension));
        assert!(LocalServices::incident_warning(&lang, Some("stale")).is_none());
    }
    assert_eq!(std::fs::read(path).unwrap(), original);
    assert!(Profile::open(&root).is_err());
}
