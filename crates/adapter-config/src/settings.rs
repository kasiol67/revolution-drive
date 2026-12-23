use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use revolution_drive_application::ports::{PortError, SettingsRepository};
use revolution_drive_domain::{AccountId, DriveItemId, Settings};
use serde::{Deserialize, Serialize};

/// Stores settings in a TOML file. Missing values take the given defaults, so
/// a missing file means default settings.
pub struct TomlSettingsRepository {
    path: PathBuf,
    defaults: Settings,
}

#[derive(Default, Serialize, Deserialize)]
struct SettingsFile {
    sync_root: Option<PathBuf>,
    my_drive_folder: Option<String>,
    shared_drives_folder: Option<String>,
    poll_interval_secs: Option<u64>,
    notifications: Option<bool>,
    cache_limit_bytes: Option<u64>,
    /// Keyed by account id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    accounts: BTreeMap<String, AccountSettings>,
}

#[derive(Default, Serialize, Deserialize)]
struct AccountSettings {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    selected_folders: BTreeSet<String>,
    /// "stream", or absent for mirroring.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    offline: BTreeSet<String>,
}

const STREAM: &str = "stream";

fn ids(values: &BTreeSet<String>) -> BTreeSet<DriveItemId> {
    values.iter().cloned().map(DriveItemId::new).collect()
}

impl TomlSettingsRepository {
    pub fn new(path: impl Into<PathBuf>, defaults: Settings) -> Self {
        Self {
            path: path.into(),
            defaults,
        }
    }

    /// Uses `settings.toml` in the default config directory.
    pub fn in_config_dir(defaults: Settings) -> Option<Self> {
        crate::config_dir().map(|dir| Self::new(dir.join("settings.toml"), defaults))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn error(&self, source: impl std::fmt::Display) -> PortError {
        PortError::new(format!("{}: {source}", self.path.display()))
    }
}

impl SettingsRepository for TomlSettingsRepository {
    fn begin_change(&self) -> Result<Option<fs::File>, PortError> {
        crate::config_lock(&self.path).map(Some)
    }

    fn load(&self) -> Result<Settings, PortError> {
        let file: SettingsFile = match fs::read_to_string(&self.path) {
            Ok(text) => toml::from_str(&text).map_err(|e| self.error(e))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => SettingsFile::default(),
            Err(e) => return Err(self.error(e)),
        };
        let defaults = self.defaults.clone();
        let settings = Settings {
            sync_root: file.sync_root.unwrap_or(defaults.sync_root),
            my_drive_folder: file.my_drive_folder.unwrap_or(defaults.my_drive_folder),
            shared_drives_folder: file
                .shared_drives_folder
                .unwrap_or(defaults.shared_drives_folder),
            // A zero interval would make background sync spin.
            poll_interval_secs: file
                .poll_interval_secs
                .filter(|secs| *secs > 0)
                .unwrap_or(defaults.poll_interval_secs),
            notifications: file.notifications.unwrap_or(defaults.notifications),
            cache_limit: file.cache_limit_bytes.unwrap_or(defaults.cache_limit),
            selections: file
                .accounts
                .iter()
                .filter(|(_, a)| !a.selected_folders.is_empty())
                .map(|(id, a)| (AccountId::new(id.clone()), ids(&a.selected_folders)))
                .collect(),
            streamed: file
                .accounts
                .iter()
                .filter(|(_, a)| a.mode.as_deref() == Some(STREAM))
                .map(|(id, _)| AccountId::new(id.clone()))
                .collect(),
            offline: file
                .accounts
                .iter()
                .filter(|(_, a)| !a.offline.is_empty())
                .map(|(id, a)| (AccountId::new(id.clone()), ids(&a.offline)))
                .collect(),
        };
        self.validate(&settings)?;
        Ok(settings)
    }

    fn valid_root(&self, root: &std::path::Path) -> bool {
        let private = [
            crate::credentials_dir(),
            crate::data_dir(),
            crate::config_dir(),
            crate::cache_dir(),
        ];
        private
            .into_iter()
            .all(|p| p.is_some_and(|p| disjoint(root, &p)))
    }

    /// Writes every value, defaults included, so the folder names chosen
    /// (translated) on first save do not change with the language later.
    fn save(&self, settings: &Settings) -> Result<(), PortError> {
        self.validate(settings)?;
        let file = SettingsFile {
            sync_root: Some(settings.sync_root.clone()),
            my_drive_folder: Some(settings.my_drive_folder.clone()),
            shared_drives_folder: Some(settings.shared_drives_folder.clone()),
            poll_interval_secs: Some(settings.poll_interval_secs),
            notifications: Some(settings.notifications),
            cache_limit_bytes: Some(settings.cache_limit),
            accounts: BTreeMap::new(),
        };
        let mut file = file;
        let strings =
            |items: &BTreeSet<DriveItemId>| items.iter().map(ToString::to_string).collect();
        for (id, folders) in &settings.selections {
            file.accounts
                .entry(id.to_string())
                .or_default()
                .selected_folders = strings(folders);
        }
        for id in &settings.streamed {
            file.accounts.entry(id.to_string()).or_default().mode = Some(STREAM.into());
        }
        for (id, items) in &settings.offline {
            file.accounts.entry(id.to_string()).or_default().offline = strings(items);
        }
        let text = toml::to_string(&file).map_err(|e| self.error(e))?;
        crate::write_atomically(&self.path, &text).map_err(|e| self.error(e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> Settings {
        Settings {
            sync_root: "/home/ana/GoogleDrive".into(),
            my_drive_folder: "Meu Drive".into(),
            shared_drives_folder: "Drives compartilhados".into(),
            poll_interval_secs: 60,
            notifications: true,
            streamed: BTreeSet::new(),
            offline: BTreeMap::new(),
            cache_limit: Settings::DEFAULT_CACHE_LIMIT,
            selections: BTreeMap::new(),
        }
    }

    #[test]
    fn settings_and_account_updates_share_a_cross_process_lock() {
        use revolution_drive_application::ports::AccountRepository;
        let temp = tempfile::tempdir().unwrap();
        let settings = TomlSettingsRepository::new(temp.path().join("settings.toml"), defaults());
        let accounts = crate::TomlAccountRepository::new(temp.path().join("accounts.toml"));
        let held = accounts.begin_change().unwrap();
        assert!(settings.begin_change().is_err());
        drop(held);
        let _held = settings.begin_change().unwrap();
        assert!(accounts.begin_change().is_err());
        assert!(settings.begin_change().is_err());
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let repo = TomlSettingsRepository::new(dir.path().join("settings.toml"), defaults());
        assert_eq!(repo.load().unwrap(), defaults());
    }

    #[test]
    fn round_trips_and_pins_folder_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let mut settings = defaults();
        settings.sync_root = "/data/drive".into();
        settings.select(&AccountId::new("1"), DriveItemId::new("folder-a"));
        settings.set_mode(
            &AccountId::new("2"),
            revolution_drive_domain::SyncMode::Stream,
        );
        settings
            .offline
            .insert(AccountId::new("2"), [DriveItemId::new("doc")].into());
        settings.cache_limit = 123;
        TomlSettingsRepository::new(&path, defaults())
            .save(&settings)
            .unwrap();

        // Later run in another language: saved names win over new defaults.
        let english = Settings {
            my_drive_folder: "My Drive".into(),
            ..defaults()
        };
        assert_eq!(
            TomlSettingsRepository::new(&path, english).load().unwrap(),
            settings
        );
    }
}

fn disjoint(root: &Path, private: &Path) -> bool {
    fn clean(path: &Path) -> bool {
        if !path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return false;
        }
        path.ancestors()
            .all(|parent| match fs::symlink_metadata(parent) {
                Ok(m) => m.is_dir(),
                Err(e) => e.kind() == io::ErrorKind::NotFound,
            })
    }
    clean(root) && clean(private) && !root.starts_with(private) && !private.starts_with(root)
}
impl TomlSettingsRepository {
    fn validate(&self, s: &Settings) -> Result<(), PortError> {
        let single = |value: &str| Path::new(value).file_name().is_some_and(|n| n == value);
        if !self.valid_root(&s.sync_root)
            || !single(&s.my_drive_folder)
            || !single(&s.shared_drives_folder)
            || s.my_drive_folder == s.shared_drives_folder
            || s.streamed
                .iter()
                .chain(s.selections.keys())
                .chain(s.offline.keys())
                .any(|id| !id.valid())
        {
            return Err(PortError::isolation());
        }
        Ok(())
    }
}
#[test]
fn rejects_parent_descendant_and_redirected_storage() {
    use std::os::unix::fs::symlink;
    let t = tempfile::tempdir().unwrap();
    let vault = t.path().join("data/credentials");
    fs::create_dir_all(&vault).unwrap();
    let link = t.path().join("mirror");
    symlink(&vault, &link).unwrap();
    for path in [
        t.path().to_owned(),
        vault.clone(),
        vault.join("child"),
        link,
        t.path().join("other/../data"),
    ] {
        assert!(!disjoint(&path, &vault));
    }
    assert!(disjoint(&t.path().join("independent"), &vault));
}
