use revolution_drive_domain::Account;

use crate::ports::{
    AccountRepository, Authenticator, CredentialStore, DriveAccountInfo, DriveService,
};
use crate::{AppError, TokenProvider};

/// Fetches an account's current details (including storage quota) from Google
/// Drive, and updates the stored account if its email or name changed.
pub struct GetAccountStatus<'a, A, C, D, R> {
    tokens: &'a TokenProvider<A, C>,
    drive: &'a D,
    accounts: &'a R,
}

impl<'a, A, C, D, R> GetAccountStatus<'a, A, C, D, R>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
    R: AccountRepository,
{
    pub fn new(tokens: &'a TokenProvider<A, C>, drive: &'a D, accounts: &'a R) -> Self {
        Self {
            tokens,
            drive,
            accounts,
        }
    }

    pub async fn execute(&self, account: &Account) -> Result<DriveAccountInfo, AppError> {
        let access = self.tokens.access_token(account).await?;
        let info = self
            .drive
            .account_info(&access)
            .await
            .map_err(AppError::Drive)?;

        let _guard = self.accounts.begin_change().map_err(AppError::Storage)?;
        access.check().await.map_err(AppError::Auth)?;
        if info.account.id != account.id {
            access.reject();
            return Err(AppError::MissingCredentials(account.email.clone()));
        }
        let accounts = self.accounts.list().map_err(AppError::Storage)?;
        let stored = accounts
            .iter()
            .find(|a| a.id == account.id)
            .ok_or_else(|| AppError::MissingCredentials(account.email.clone()))?;
        if *stored != info.account {
            // A mount can outlive an email change. A stale local snapshot
            // cannot overwrite newer metadata or count as an HTTP rejection.
            if stored != account {
                return Err(AppError::Storage(crate::ports::PortError::isolation()));
            }
            self.accounts
                .save(&info.account)
                .map_err(AppError::Storage)?;
        }
        Ok(info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::use_cases::fakes::{
        FakeAuth, FakeDrive, InMemoryAccounts, InMemoryCredentials, account,
    };

    #[tokio::test]
    async fn returns_quota_and_updates_changed_details() {
        let stored = account("1", "ana@x.com");
        let current = Account {
            display_name: Some("Ana".into()),
            ..stored.clone()
        };
        let tokens = TokenProvider::new(
            FakeAuth::default(),
            InMemoryCredentials::with_token("1", FakeAuth::REFRESH_TOKEN),
        );
        let (drive, repo) = (
            FakeDrive::new(current.clone()),
            InMemoryAccounts::with([stored.clone()]),
        );

        let info = GetAccountStatus::new(&tokens, &drive, &repo)
            .execute(&stored)
            .await
            .unwrap();

        assert_eq!(info.quota, FakeDrive::QUOTA);
        assert_eq!(repo.list().unwrap(), [current]);
    }

    #[tokio::test]
    async fn quota_from_a_mount_with_an_old_email_never_rejects_live_access() {
        let old = account("a", "old@example.invalid");
        let new = account("a", "new@example.invalid");
        let repo = InMemoryAccounts::with([old.clone()]);
        let tokens = TokenProvider::new(
            FakeAuth::default(),
            InMemoryCredentials::with_token("a", FakeAuth::REFRESH_TOKEN),
        );
        let drive = FakeDrive::new(new.clone());
        let status = GetAccountStatus::new(&tokens, &drive, &repo);
        let warm = tokens.access_token(&old).await.unwrap();
        assert_eq!(status.execute(&old).await.unwrap().account, new);
        let revision = repo.revision().unwrap();
        assert_eq!(status.execute(&old).await.unwrap().account, new);
        let stale = FakeDrive::new(old.clone());
        assert!(
            GetAccountStatus::new(&tokens, &stale, &repo)
                .execute(&old)
                .await
                .is_err()
        );
        assert!(revision());
        assert_eq!(repo.list().unwrap().as_slice(), std::slice::from_ref(&new));
        warm.check().await.unwrap();
        assert_eq!(tokens.auth().refresh_count(), 1);
        warm.reject();
        let replacement = tokens.access_token(&new).await.unwrap();
        replacement.check().await.unwrap();
        tokens.check_local_session(&new).await.unwrap();
        assert_eq!(tokens.auth().refresh_count(), 2);
        assert!(drive.requests().is_empty() && stale.requests().is_empty());
    }

    #[tokio::test]
    async fn old_quota_reply_cannot_overwrite_relinked_account() {
        use crate::ports::RefreshToken;
        let a = account("a", "a@example.invalid");
        let current = account("a", "new@example.invalid");
        let repo = InMemoryAccounts::with([a.clone()]);
        let tokens = TokenProvider::new(
            FakeAuth::default(),
            InMemoryCredentials::with_token("a", FakeAuth::REFRESH_TOKEN),
        );
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let mut drive = FakeDrive::new(account("a", "old@example.invalid"));
        drive.metadata_barrier = Some(barrier.clone());
        let status = GetAccountStatus::new(&tokens, &drive, &repo);
        let relink = async {
            barrier.wait().await;
            tokens.credentials().delete(&a.id).await.unwrap();
            tokens.forget(&a);
            repo.remove(&a.id).unwrap();
            repo.save(&current).unwrap();
            tokens
                .credentials()
                .store(&a.id, &RefreshToken::new(FakeAuth::REFRESH_TOKEN))
                .await
                .unwrap();
            barrier.wait().await;
        };
        let (reply, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(status.execute(&a), relink)
        })
        .await
        .unwrap();
        assert!(matches!(reply, Err(AppError::Auth(e)) if e.is_revoked()));
        assert_eq!(repo.list().unwrap(), [current]);
    }

    #[tokio::test]
    async fn cannot_update_another_account_or_restore_a_disconnected_one() {
        let a = account("a", "a@example.invalid");
        let b = account("b", "b@example.invalid");
        let repo = InMemoryAccounts::with([a.clone(), b.clone()]);
        let tokens = TokenProvider::new(
            FakeAuth::default(),
            InMemoryCredentials::with_token("a", FakeAuth::REFRESH_TOKEN),
        );
        let foreign = FakeDrive::new(b.clone());
        assert!(
            GetAccountStatus::new(&tokens, &foreign, &repo)
                .execute(&a)
                .await
                .is_err()
        );
        assert_eq!(repo.list().unwrap(), vec![a.clone(), b.clone()]);
        repo.remove(&a.id).unwrap();
        let original = FakeDrive::new(a.clone());
        assert!(
            GetAccountStatus::new(&tokens, &original, &repo)
                .execute(&a)
                .await
                .is_err()
        );
        assert_eq!(repo.list().unwrap(), [b]);
    }
}
