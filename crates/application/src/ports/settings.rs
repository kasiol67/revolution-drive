use revolution_drive_domain::Settings;

use super::PortError;

/// Persists user settings. Loading before anything was saved yields defaults.
pub trait SettingsRepository: Sync {
    fn load(&self) -> Result<Settings, PortError>;

    fn valid_root(&self, root: &std::path::Path) -> bool {
        root.is_absolute()
    }
    fn save(&self, settings: &Settings) -> Result<(), PortError>;
}
