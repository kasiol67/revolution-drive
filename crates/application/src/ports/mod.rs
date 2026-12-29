pub use crate::mass_changes::{Change, MassFile, mass_limit};
pub use allocation::valid_id;
mod account_repository;
mod allocation;
mod auth;
mod block_cache;
mod credentials;
mod drive;
mod drive_index;
mod error;
mod journal;
mod local_fs;
pub use journal::{
    ConflictHold, CopyBalance, CopyCapacity, DownloadAttempt, DownloadReceipt, GenerationLease,
    Intent, Journal, Mapping, MirrorSource, Operation, PatchProof, Reviewed, ShortcutTitles,
};
mod settings;
mod staging;
mod sync_state;

pub use account_repository::{AccountRepository, AccountRevision};
pub use auth::{
    AccessGrant, AccessToken, Authenticator, AuthorizedTokens, PendingAuthorization, RefreshToken,
    Session,
};
pub(crate) use auth::{Rejections, StreamRoots};
pub use block_cache::{BlockCache, BlockKey};
pub use credentials::CredentialStore;
pub use drive::TrashCheck;
pub use drive::{
    ChangedItems, Changes, DriveAccountInfo, DriveService, ItemChange, TrashScope, UploadTarget,
    creation_root, creation_route, receipt_route,
};
pub(crate) use drive::{
    CheckedBody, check_destination, observation_root, observation_route, restore_checked,
    revision_evidence, same_move_content, verified_members, verified_trash,
};
pub use drive_index::{DriveIndex, IndexStatus};
pub use error::{PortError, SpaceDeferred, UploadFailure};
pub use local_fs::{
    DirEntry, FileReader, FileWriter, LocalFileSystem, LocalMetadata, StagedWriter,
};
pub(crate) use local_fs::{ReviewedSource, reviewed_blocks};
pub use settings::SettingsRepository;
pub use staging::{StagedFile, StagedTarget, StagingArea};
pub use sync_state::{SyncStateStore, SyncedItem, SyncedKind};

/// Shared Drive deadlines without a mutation-capable state service.
pub trait RequestLimits: Send + Sync {
    fn check(&self, owner: &revolution_drive_domain::AccountId) -> Result<(), PortError>;
    fn delay(
        &self,
        owner: &revolution_drive_domain::AccountId,
        seconds: u64,
        project: bool,
    ) -> Result<(), PortError>;
}

/// Shared private coordination for state volumes, including profiles
/// reached through different directory names.
pub fn capacity_directory() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|h| h.join(".local/share")))?;
    Some(home.join("revolution-drive-capacity"))
}
