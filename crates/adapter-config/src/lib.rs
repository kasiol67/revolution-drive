//! Configuration storage adapters, backed by TOML files in the XDG config directory.

mod accounts;
mod settings;

pub use accounts::TomlAccountRepository;
pub use settings::TomlSettingsRepository;

use std::path::{Path, PathBuf};
use std::{fs, io};

const APP_DIR: &str = "revolution-drive";

/// `$XDG_CONFIG_HOME/revolution-drive`, usually `~/.config/revolution-drive`.
pub fn config_dir() -> Option<PathBuf> {
    xdg::BaseDirectories::with_prefix(APP_DIR).get_config_home()
}

/// `$XDG_CACHE_HOME/revolution-drive`, usually `~/.cache/revolution-drive`.
pub fn cache_dir() -> Option<PathBuf> {
    xdg::BaseDirectories::with_prefix(APP_DIR).get_cache_home()
}

/// `$XDG_DATA_HOME/revolution-drive`, usually `~/.local/share/revolution-drive`.
pub fn data_dir() -> Option<PathBuf> {
    xdg::BaseDirectories::with_prefix(APP_DIR).get_data_home()
}

/// Writes to a temporary file first, so a crash never leaves a truncated file behind.
fn write_atomically(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    use std::io::Write;
    let mut tmp =
        tempfile::NamedTempFile::new_in(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    tmp.write_all(text.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    fs::File::open(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?.sync_all()?;
    Ok(())
}

/// Flatpak already namespaces the XDG data home for this app.
pub fn credentials_dir() -> Option<PathBuf> {
    if Path::new("/.flatpak-info").exists() {
        let data = PathBuf::from(std::env::var_os("XDG_DATA_HOME")?);
        if !data.is_absolute() {
            return None;
        }
        Some(data.join("credentials"))
    } else {
        Some(data_dir()?.join("credentials"))
    }
}

/// Accounts and settings live together. Serialize all read-modify-write
/// cycles on the stable parent descriptor, not a replaced TOML inode.
fn config_lock(
    path: &std::path::Path,
) -> Result<std::fs::File, revolution_drive_application::ports::PortError> {
    use revolution_drive_application::ports::PortError;
    let dir = path.parent().ok_or_else(PortError::isolation)?;
    std::fs::create_dir_all(dir).map_err(PortError::new)?;
    let guard = std::fs::File::open(dir).map_err(PortError::new)?;
    guard.try_lock().map_err(|_| PortError::isolation())?;
    Ok(guard)
}
