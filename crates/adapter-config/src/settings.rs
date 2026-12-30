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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    former: Vec<RootIdentity>,
    binding: Option<RootIdentity>,
    /// Retain the identity of the original root if its path later moves.
    anchor: Option<RootIdentity>,
    my_drive_folder: Option<String>,
    shared_drives_folder: Option<String>,
    poll_interval_secs: Option<u64>,
    notifications: Option<bool>,
    sync_temporary_files: Option<bool>,
    temporary_patterns: Option<Vec<String>>,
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

    fn stored(&self) -> Result<SettingsFile, PortError> {
        match fs::read_to_string(&self.path) {
            Ok(text) => toml::from_str(&text).map_err(|e| self.error(e)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(SettingsFile::default()),
            Err(e) => Err(self.error(e)),
        }
    }

    pub fn check_destination(&self, path: &Path) -> Result<(), PortError> {
        let current = self.load()?;
        let location = identity(path)?;
        let file = self.stored()?;
        if !self.valid_root(path)
            || !disjoint(path, &current.sync_root)
            || file
                .former
                .iter()
                .chain(file.anchor.iter())
                .chain(file.binding.iter())
                .any(|old| {
                    !old.separate(&location)
                        || path.ancestors().skip(1).any(|p| {
                            old.inode.is_some() && identity(p).is_ok_and(|i| i.inode == old.inode)
                        })
                })
        {
            return Err(PortError::isolation());
        }
        Ok(())
    }

    pub fn save_successor(&self, path: &Path, settings: &Settings) -> Result<(), PortError> {
        self.check_destination(&settings.sync_root)?;
        let saved = self.stored()?;
        let mut old = saved.former;
        old.extend(saved.anchor);
        old.extend(saved.binding);
        old.push(identity(&self.load()?.sync_root)?);
        if path.try_exists().map_err(PortError::new)? {
            return Err(PortError::isolation());
        }
        let new = Self::new(path, settings.clone());
        new.save(settings)?;
        let mut file = new.stored()?;
        file.former = old;
        file.binding = Some(identity(&settings.sync_root)?);
        crate::write_atomically(path, &toml::to_string(&file).map_err(PortError::new)?)
            .map_err(PortError::new)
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
        if let Some(binding) = &file.binding {
            let path = file.sync_root.as_deref().ok_or_else(PortError::isolation)?;
            if binding != &identity(path)? {
                return Err(PortError::isolation());
            }
        }
        let defaults = self.defaults.clone();
        let temporary = revolution_drive_domain::local_name::TemporaryFiles::new(
            file.sync_temporary_files.unwrap_or(false),
            file.temporary_patterns.unwrap_or_else(|| {
                revolution_drive_domain::local_name::TemporaryFiles::default()
                    .patterns()
                    .to_vec()
            }),
        )
        .ok_or_else(PortError::isolation)?;
        let settings = Settings {
            temporary,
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
            revolution_drive_application::ports::capacity_directory(),
            crate::config_dir(),
            crate::cache_dir(),
        ];
        let Ok(file) = self.stored() else {
            return false;
        };
        if file.binding.is_some()
            && !identity(root).is_ok_and(|new| file.former.iter().all(|old| old.separate(&new)))
        {
            return false;
        }
        private
            .into_iter()
            .all(|p| p.is_some_and(|p| disjoint(root, &p)))
    }

    /// Writes every value, defaults included, so the folder names chosen
    /// (translated) on first save do not change with the language later.
    fn save(&self, settings: &Settings) -> Result<(), PortError> {
        self.validate(settings)?;
        let saved = self.stored()?;
        let mut former = saved.former;
        let old = saved
            .sync_root
            .unwrap_or_else(|| self.defaults.sync_root.clone());
        if old != settings.sync_root {
            let prior = identity(&old)?;
            if !former.contains(&prior) {
                former.push(prior);
            }
        }
        let current = identity(&settings.sync_root)?;
        if let Some(anchor) = saved.anchor
            && current != anchor
            && !former.contains(&anchor)
        {
            former.push(anchor);
        }
        let file = SettingsFile {
            anchor: current.inode.is_some().then_some(current),
            former,
            binding: if saved.binding.is_some() {
                Some(identity(&settings.sync_root)?)
            } else {
                None
            },
            sync_root: Some(settings.sync_root.clone()),
            my_drive_folder: Some(settings.my_drive_folder.clone()),
            shared_drives_folder: Some(settings.shared_drives_folder.clone()),
            poll_interval_secs: Some(settings.poll_interval_secs),
            notifications: Some(settings.notifications),
            sync_temporary_files: Some(settings.temporary.enabled),
            temporary_patterns: Some(settings.temporary.patterns().to_vec()),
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
            temporary: Default::default(),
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
    fn t01_upgrade_and_restart_preserve_literal_patterns() {
        use revolution_drive_domain::local_name::TemporaryFiles;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let open = || TomlSettingsRepository::new(&path, defaults());
        assert_eq!(open().load().unwrap().temporary, TemporaryFiles::default());
        fs::write(&path, "notifications = false\n").unwrap();
        let mut settings = open().load().unwrap();
        assert_eq!(settings.temporary, TemporaryFiles::default());
        for id in ["A", "B"] {
            settings.select(&AccountId::new(id), DriveItemId::new("root"))
        }
        for patterns in [
            vec!["żółć?.tmp".into(), "żółć?.tmp".into(), "[a]".into()],
            vec![],
        ] {
            settings.temporary = TemporaryFiles::new(true, patterns).unwrap();
            open().save(&settings).unwrap();
            let saved = fs::read(&path).unwrap();
            assert!(TemporaryFiles::new(false, vec!["../*".into()]).is_none());
            assert_eq!(fs::read(&path).unwrap(), saved);
            assert_eq!(open().load().unwrap(), settings);
            assert_eq!(settings.selections.len(), 2);
        }
        assert!(settings.temporary.patterns().is_empty());
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let repo = TomlSettingsRepository::new(dir.path().join("settings.toml"), defaults());
        assert_eq!(repo.load().unwrap(), defaults());
    }

    #[test]
    fn upgrading_cache_settings_preserves_explicit_values_and_fills_missing_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        let open = || TomlSettingsRepository::new(&path, defaults());
        for (text, expected) in [
            ("notifications = false", 5u64 << 30),
            (
                "notifications = false\ncache_limit_bytes = 1073741824",
                1u64 << 30,
            ),
        ] {
            fs::write(&path, text).unwrap();
            let settings = open().load().unwrap();
            assert!(!settings.notifications);
            assert_eq!(settings.cache_limit, expected);
            open().save(&settings).unwrap();
            assert_eq!(open().load().unwrap(), settings);
        }
        fs::write(&path, "cache_limit_bytes = -1").unwrap();
        assert!(open().load().is_err());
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
    if !clean(root) || !clean(private) || root.starts_with(private) || private.starts_with(root) {
        return false;
    }
    let Ok(info) = fs::read("/proc/self/mountinfo") else {
        return false;
    };
    let (Some(a), Some(b)) = (
        backing_location(root, &info),
        backing_location(private, &info),
    ) else {
        return false;
    };
    isolated(&a, &b)
}

fn isolated(a: &(String, PathBuf), b: &(String, PathBuf)) -> bool {
    a.0 != b.0 || (!a.1.starts_with(&b.1) && !b.1.starts_with(&a.1))
}

// Resolve even a proposed directory on an existing bind-mounted ancestor.
// Use the opened directory's mount ID, since stacked mounts can share a path.
fn backing_location(path: &Path, info: &[u8]) -> Option<(String, PathBuf)> {
    use std::os::fd::AsRawFd;
    let mut existing = path;
    while !existing.try_exists().ok()? {
        existing = existing.parent()?;
    }
    let dir = fs::File::open(existing).ok()?;
    let fields = fs::read_to_string(format!("/proc/self/fdinfo/{}", dir.as_raw_fd())).ok()?;
    let id = fields
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:"))?
        .trim();
    mount_location(path, info, id)
}

fn mount_location(path: &Path, info: &[u8], id: &str) -> Option<(String, PathBuf)> {
    fn decode(mut value: &[u8]) -> Option<PathBuf> {
        use std::os::unix::ffi::OsStringExt;
        let mut bytes = Vec::new();
        while let Some((&ch, rest)) = value.split_first() {
            if ch == b'\\' {
                let digits = std::str::from_utf8(rest.get(..3)?).ok()?;
                bytes.push(u8::from_str_radix(digits, 8).ok()?);
                value = &rest[3..];
            } else {
                bytes.push(ch);
                value = rest;
            }
        }
        let path = PathBuf::from(std::ffi::OsString::from_vec(bytes));
        path.is_absolute().then_some(path)
    }
    let mut fields = info
        .split(|c| *c == b'\n')
        .find(|line| line.split(|c| *c == b' ').next() == Some(id.as_bytes()))?
        .split(|c| *c == b' ');
    let device = std::str::from_utf8(fields.nth(2)?).ok()?;
    let base = decode(fields.next()?)?;
    let point = decode(fields.next()?)?;
    Some((device.to_owned(), base.join(path.strip_prefix(point).ok()?)))
}

#[test]
fn same_device_bind_aliases_cannot_hide_private_state() {
    let info = br"1 0 8:1 / / rw - ext4 root rw
2 1 8:1 /Mirror/A/My\040Drive/Docs /profile rw - ext4 root rw
3 1 8:1 /private /alternate rw - ext4 root rw";
    let sync = mount_location(Path::new("/Mirror"), info, "1").unwrap();
    let data = mount_location(Path::new("/profile/revolution-drive"), info, "2").unwrap();
    assert!(!isolated(&sync, &data));
    assert!(!isolated(&data, &sync));
    assert!(isolated(
        &sync,
        &mount_location(Path::new("/alternate/app"), info, "3").unwrap()
    ));
    assert!(mount_location(Path::new("/profile"), info, "4").is_none());
    assert!(mount_location(Path::new("/other"), info, "2").is_none());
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

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RootIdentity {
    path: PathBuf,
    backing: (String, PathBuf),
    inode: Option<String>,
}
impl RootIdentity {
    fn separate(&self, other: &Self) -> bool {
        !self.path.starts_with(&other.path)
            && !other.path.starts_with(&self.path)
            && isolated(&self.backing, &other.backing)
            && (self.inode.is_none() || self.inode != other.inode)
    }
}
fn identity(path: &Path) -> Result<RootIdentity, PortError> {
    use std::os::unix::fs::MetadataExt;
    let backing = backing_location(
        path,
        &fs::read("/proc/self/mountinfo").map_err(PortError::new)?,
    )
    .ok_or_else(PortError::isolation)?;
    let inode = match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => Some(format!("{}-{}", m.dev(), m.ino())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        _ => return Err(PortError::isolation()),
    };
    Ok(RootIdentity {
        path: path.to_owned(),
        backing,
        inode,
    })
}
