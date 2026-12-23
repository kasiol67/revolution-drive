//! Composition root shared by the front-ends: builds the concrete adapters.
//! Each failure is returned as a localized message, ready to show.

pub mod host;
pub mod stream;

use std::collections::BTreeMap;
use std::sync::Arc;

use revolution_drive_adapter_config::{TomlAccountRepository, TomlSettingsRepository};

pub use revolution_drive_adapter_google::ClientConfig;
use revolution_drive_adapter_google::{CallbackPage, GoogleDrive, http_client};
mod profiles;
pub use profiles::{GoogleAuthenticator, PendingSignIn};
use revolution_drive_adapter_keyring::KeyringCredentialStore;
use revolution_drive_adapter_localfs::Filesystem;
use revolution_drive_adapter_sqlite::{SqliteDriveIndex, SqliteSyncState};
use revolution_drive_application::TokenProvider;
use revolution_drive_application::background::BackgroundSync;
use revolution_drive_application::use_cases::{
    AddAccount, BrowseDrive, ChangeSelection, DriveTrash, GetAccountStatus, GetSettings,
    ListAccounts, RemoveAccount, SetCacheLimit, SetNotifications, SetSyncMode, SetSyncRoot,
    SyncAccount,
};
use revolution_drive_domain::Settings;
use revolution_drive_i18n::Localizer;

pub type Tokens = TokenProvider<GoogleAuthenticator, KeyringCredentialStore>;

const STATE_FILE: &str = "state.sqlite3";
const INDEX_FILE: &str = "drive-index.sqlite3";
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

impl LocalServices {
    pub fn new(i18n: &Localizer) -> Result<Self, String> {
        let no_config_dir = || i18n.tr("error-no-config-dir");
        let data = revolution_drive_adapter_config::data_dir().ok_or_else(no_config_dir)?;
        let state = SqliteSyncState::open(&data.join(STATE_FILE))
            .map_err(|e| i18n.tr_args("error-storage", [("details", e.to_string().into())]))?;
        let index = SqliteDriveIndex::open(&data.join(INDEX_FILE))
            .map_err(|e| i18n.tr_args("error-storage", [("details", e.to_string().into())]))?;
        Ok(Self {
            accounts: TomlAccountRepository::in_config_dir().ok_or_else(no_config_dir)?,
            settings: TomlSettingsRepository::in_config_dir(default_settings(i18n)?)
                .ok_or_else(no_config_dir)?,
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
        let local = LocalServices::new(i18n)?;

        local
            .get_settings()
            .execute()
            .map_err(|e| i18n.app_error(&e))?;
        let page = CallbackPage {
            success: i18n.tr("auth-callback-success"),
            failure: i18n.tr("auth-callback-failure"),
        };
        let credentials = KeyringCredentialStore::new(
            revolution_drive_adapter_config::credentials_dir()
                .ok_or_else(|| i18n.tr("error-no-config-dir"))?,
        )
        .map_err(|_| i18n.tr("gui-keyring-body"))?;
        let http = http_client();
        Ok(Self {
            local,
            tokens: TokenProvider::new(
                GoogleAuthenticator::new(credentials.clone(), page),
                credentials,
            ),
            drive: GoogleDrive::new(http),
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
        streamed: std::collections::BTreeSet::new(),
        offline: BTreeMap::new(),
        cache_limit: Settings::DEFAULT_CACHE_LIMIT,
        selections: BTreeMap::new(),
    })
}
