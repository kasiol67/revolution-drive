use revolution_drive_domain::{Account, Email};

use crate::ports::{
    AccountRepository, Authenticator, CredentialStore, DriveIndex, SettingsRepository,
    SyncStateStore,
};
use crate::{AppError, TokenProvider};

/// Unlinks an account from Revolution Drive: forgets its credentials, folder
/// selection and Drive index. Local files are left untouched.
pub struct RemoveAccount<'a, A, C, R, S, I, T> {
    tokens: &'a TokenProvider<A, C>,
    accounts: &'a R,
    settings: &'a S,
    index: &'a I,
    state: &'a T,
}

impl<'a, A, C, R, S, I, T> RemoveAccount<'a, A, C, R, S, I, T>
where
    A: Authenticator,
    C: CredentialStore,
    R: AccountRepository,
    S: SettingsRepository,
    I: DriveIndex,
    T: SyncStateStore,
{
    pub fn new(
        tokens: &'a TokenProvider<A, C>,
        accounts: &'a R,
        settings: &'a S,
        index: &'a I,
        state: &'a T,
    ) -> Self {
        Self {
            tokens,
            accounts,
            settings,
            index,
            state,
        }
    }

    /// Returns the removed account.
    pub async fn execute(&self, email: &Email) -> Result<Account, AppError> {
        let revision = self.accounts.revision().map_err(AppError::Storage)?;
        let account = self
            .accounts
            .find_by_email(email)
            .map_err(AppError::Storage)?
            .ok_or_else(|| AppError::AccountNotFound(email.clone()))?;
        self.disconnect_confirmed(&account, &revision).await
    }
    pub async fn disconnect(&self, expected: &Account) -> Result<Account, AppError> {
        let revision = self.accounts.revision().map_err(AppError::Storage)?;
        self.disconnect_confirmed(expected, &revision).await
    }

    pub async fn disconnect_confirmed(
        &self,
        expected: &Account,
        revision: &crate::ports::AccountRevision,
    ) -> Result<Account, AppError> {
        let _guard = self.accounts.begin_change().map_err(AppError::Storage)?;
        if !revision() {
            return Err(AppError::Storage(crate::ports::PortError::isolation()));
        }
        let account = self
            .accounts
            .list()
            .map_err(AppError::Storage)?
            .into_iter()
            .find(|a| a.id == expected.id && a.email == expected.email)
            .ok_or_else(|| AppError::AccountNotFound(expected.email.clone()))?;
        // A Mirror worker holds this through planning and local effects.
        // Return busy before changing either credentials or account metadata.
        let _sync = self
            .state
            .try_lock(&account.id)
            .map_err(AppError::Storage)?
            .ok_or_else(|| AppError::SyncInProgress(account.email.clone()))?;
        // Publish the same list with a new revision before deleting any grant.
        // This also invalidates older sign-ins if settings or index cleanup
        // fails after the credential transaction has committed. Keep the row
        // available for a retry until all cleanup succeeds.
        self.accounts.save(&account).map_err(AppError::Storage)?;
        if revision() {
            return Err(AppError::Storage(crate::ports::PortError::isolation()));
        }
        let deletion = self.tokens.credentials().delete(&account.id).await;
        let warning = match deletion {
            Err(e) if e.is_committed() => Some(e),
            Err(e) => return Err(AppError::Credentials(e)),
            Ok(()) => None,
        };
        self.tokens.forget(&account);
        let mut settings = self.settings.load().map_err(AppError::Storage)?;
        let selected = settings.selections.remove(&account.id).is_some();
        let streamed = settings.streamed.remove(&account.id);
        let pinned = settings.offline.remove(&account.id).is_some();
        if selected || streamed || pinned {
            self.settings.save(&settings).map_err(AppError::Storage)?;
        }
        self.index.forget(&account.id).map_err(AppError::Storage)?;
        self.accounts
            .remove(&account.id)
            .map_err(AppError::Storage)?;
        if let Some(e) = warning {
            return Err(AppError::Credentials(e));
        }
        Ok(account)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::use_cases::fakes::{
        FakeAuth, InMemoryAccounts, InMemoryCredentials, InMemoryIndex, InMemorySettings,
        InMemorySyncState, account,
    };
    use revolution_drive_domain::{AccountId, DriveItemId};

    #[tokio::test]
    async fn removes_account_credentials_selection_and_index() {
        let repo = InMemoryAccounts::with([account("1", "ana@x.com"), account("2", "zoe@x.com")]);
        let tokens = TokenProvider::new(
            FakeAuth::default(),
            InMemoryCredentials::with_token("1", "refresh-1"),
        );
        let settings = InMemorySettings::default();
        settings.update(|s| s.select(&AccountId::new("1"), DriveItemId::new("folder")));
        let index = InMemoryIndex::default();
        index
            .rebuild(
                &AccountId::new("1"),
                &[],
                &[],
                "c",
                std::time::SystemTime::now(),
            )
            .unwrap();

        let removed = RemoveAccount::new(
            &tokens,
            &repo,
            &settings,
            &index,
            &InMemorySyncState::default(),
        )
        .execute(&Email::parse("ana@x.com").unwrap())
        .await
        .unwrap();

        assert_eq!(removed.id.as_str(), "1");
        assert_eq!(repo.list().unwrap(), [account("2", "zoe@x.com")]);
        assert!(tokens.credentials().is_empty());
        assert!(settings.load().unwrap().selections.is_empty());
        assert_eq!(index.status(&AccountId::new("1")).unwrap(), None);
    }

    #[tokio::test]
    async fn fails_when_account_does_not_exist() {
        let tokens = TokenProvider::new(FakeAuth::default(), InMemoryCredentials::default());
        let (repo, settings) = (InMemoryAccounts::default(), InMemorySettings::default());

        let result = RemoveAccount::new(
            &tokens,
            &repo,
            &settings,
            &InMemoryIndex::default(),
            &InMemorySyncState::default(),
        )
        .execute(&Email::parse("ana@x.com").unwrap())
        .await;

        assert!(matches!(result, Err(AppError::AccountNotFound(e)) if e.as_str() == "ana@x.com"));
    }
}
