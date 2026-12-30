use revolution_drive_domain::{Account, AccountId, Email};

use super::PortError;

/// Retains the exact account list seen before presenting a confirmation.
/// Test validity again while holding the configuration change lock.
pub type AccountRevision = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// Persists the accounts linked to Revolution Drive.
pub trait AccountRepository: Sync {
    /// Serialize link, account metadata refresh and disconnect across front-ends.
    fn begin_change(&self) -> Result<Option<std::fs::File>, PortError> {
        Ok(None)
    }
    fn revision(&self) -> Result<AccountRevision, PortError>;
    fn list(&self) -> Result<Vec<Account>, PortError>;

    fn find_by_email(&self, email: &Email) -> Result<Option<Account>, PortError>;

    /// Inserts the account, or replaces the stored account with the same id.
    /// Even a same-value save must invalidate all prior revisions.
    fn save(&self, account: &Account) -> Result<(), PortError>;

    /// Removes the account with the given id. Removing a missing account is not an error.
    fn remove(&self, id: &AccountId) -> Result<(), PortError>;
}
