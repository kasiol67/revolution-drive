use std::future::Future;

use revolution_drive_domain::AccountId;

use super::{PortError, RefreshToken};

/// Keeps each account's refresh token in secure storage.
pub trait CredentialStore: Sync {
    /// Stores the token, replacing any previous token for the account.
    fn store(
        &self,
        account: &AccountId,
        token: &RefreshToken,
    ) -> impl Future<Output = Result<(), PortError>> + Send;

    fn load(
        &self,
        account: &AccountId,
    ) -> impl Future<Output = Result<Option<RefreshToken>, PortError>> + Send;

    /// A production store compares and swaps under the same cross-process lock.
    fn rotate(
        &self,
        _account: &AccountId,
        _expected: &RefreshToken,
        _new: &RefreshToken,
    ) -> impl Future<Output = Result<(), PortError>> + Send {
        async { Err(PortError::new("credentials.rotation_unsupported")) }
    }
    fn bind(
        &self,
        _account: &AccountId,
        _refresh: &RefreshToken,
        _access: &mut super::AccessToken,
    ) {
    }

    /// Deleting a missing token is not an error.
    fn delete(&self, account: &AccountId) -> impl Future<Output = Result<(), PortError>> + Send;
}
