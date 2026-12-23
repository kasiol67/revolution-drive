use crate::{
    AppError,
    ports::{AccessToken, Authenticator, CredentialStore, PortError, RefreshToken},
};
use revolution_drive_domain::{Account, AccountId};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const EXPIRY_MARGIN: Duration = Duration::from_secs(60);
struct Cached {
    source: RefreshToken,
    state: State,
}
enum State {
    Valid(AccessToken, Instant, bool),
    Offline(Instant),
    Revoked,
}
#[derive(Default)]
struct Session {
    serial: tokio::sync::Mutex<()>,
    cached: Mutex<Option<Cached>>,
}
/// Every use case shares this cache. A refresh in one account never locks another.
pub struct TokenProvider<A, C> {
    auth: A,
    credentials: C,
    sessions: Mutex<HashMap<AccountId, Arc<Session>>>,
}
impl<A: Authenticator, C: CredentialStore> TokenProvider<A, C> {
    pub fn new(auth: A, credentials: C) -> Self {
        Self {
            auth,
            credentials,
            sessions: Mutex::default(),
        }
    }
    pub fn auth(&self) -> &A {
        &self.auth
    }
    pub fn credentials(&self) -> &C {
        &self.credentials
    }
    fn session(&self, id: &AccountId) -> Arc<Session> {
        self.sessions
            .lock()
            .unwrap()
            .entry(id.clone())
            .or_default()
            .clone()
    }
    pub async fn access_token(&self, account: &Account) -> Result<AccessToken, AppError> {
        let session = self.session(&account.id);
        let _serial = session.serial.lock().await;
        let missing = || AppError::MissingCredentials(account.email.clone());
        let mut source = match self.credentials.load(&account.id).await {
            Ok(Some(t)) => t,
            other => {
                self.forget(account);
                return Err(other
                    .err()
                    .map(AppError::Credentials)
                    .unwrap_or_else(missing));
            }
        };
        let mut after_rejection = false;
        {
            let mut cached = session.cached.lock().unwrap();
            if let Some(record) = cached.as_mut()
                && record.source == source
            {
                match &record.state {
                    State::Revoked => return Err(missing()),
                    State::Offline(until) if Instant::now() < *until => {
                        return Err(AppError::Auth(PortError::new("auth.offline")));
                    }
                    State::Valid(token, until, had_rejection) if token.rejected() => {
                        if *had_rejection && Instant::now() < *until {
                            record.state = State::Revoked;
                            return Err(missing());
                        }
                        after_rejection = true;
                    }
                    State::Valid(token, until, _) if Instant::now() < *until => {
                        return Ok(token.clone());
                    }
                    _ => {}
                }
            }
        }
        let result = self.auth.refresh(&source).await;
        // Disconnect, reauthorization and an independently running daemon may race the network.
        if self
            .credentials
            .load(&account.id)
            .await
            .map_err(AppError::Credentials)?
            .as_ref()
            != Some(&source)
            || !Arc::ptr_eq(&session, &self.session(&account.id))
        {
            return Err(missing());
        }
        let mut grant = match result {
            Ok(grant) => grant,
            Err(e) => {
                let revoked = e.is_revoked();
                let state = if revoked {
                    State::Revoked
                } else {
                    State::Offline(Instant::now() + Duration::from_secs(30))
                };
                *session.cached.lock().unwrap() = Some(Cached { source, state });
                return Err(if revoked {
                    missing()
                } else {
                    AppError::Auth(e)
                });
            }
        };
        if grant.expires_in.is_zero() || grant.token.secret().trim().is_empty() {
            return Err(missing());
        }
        if let Some(new) = grant.rotated {
            self.credentials
                .rotate(&account.id, &source, &new)
                .await
                .map_err(AppError::Credentials)?;
            source = new;
        }
        let until = Instant::now()
            .checked_add(grant.expires_in.saturating_sub(EXPIRY_MARGIN))
            .ok_or_else(missing)?;
        self.credentials
            .bind(&account.id, &source, &mut grant.token);
        *session.cached.lock().unwrap() = Some(Cached {
            source,
            state: State::Valid(grant.token.clone(), until, after_rejection),
        });
        Ok(grant.token)
    }
    pub fn forget(&self, account: &Account) {
        if let Some(s) = self.sessions.lock().unwrap().remove(&account.id)
            && let Some(Cached {
                state: State::Valid(t, ..),
                ..
            }) = s.cached.lock().unwrap().take()
        {
            t.reject();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::use_cases::fakes::{FakeAuth, InMemoryCredentials, account};

    #[tokio::test]
    async fn caches_token_until_expiry() {
        let tokens = TokenProvider::new(
            FakeAuth::default(),
            InMemoryCredentials::with_token("1", FakeAuth::REFRESH_TOKEN),
        );
        let ana = account("1", "ana@x.com");

        tokens.access_token(&ana).await.unwrap();
        tokens.access_token(&ana).await.unwrap();
        assert_eq!(tokens.auth().refresh_count(), 1);

        tokens.forget(&ana);
        tokens.access_token(&ana).await.unwrap();
        assert_eq!(tokens.auth().refresh_count(), 2);
    }

    #[tokio::test]
    async fn fails_without_credentials() {
        let tokens = TokenProvider::new(FakeAuth::default(), InMemoryCredentials::default());
        let result = tokens.access_token(&account("1", "ana@x.com")).await;
        assert!(matches!(result, Err(AppError::MissingCredentials(_))));
    }

    #[tokio::test]
    async fn expiry_revocation_and_offline_backoff_are_account_bound() {
        use crate::ports::{AccessGrant, AuthorizedTokens};
        use crate::use_cases::fakes::FakePending;
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Sequence(AtomicUsize);
        impl Authenticator for Sequence {
            type Pending = FakePending;
            async fn start(&self) -> Result<FakePending, PortError> {
                unreachable!()
            }
            async fn finish(&self, _: FakePending) -> Result<AuthorizedTokens, PortError> {
                unreachable!()
            }
            async fn refresh(&self, source: &RefreshToken) -> Result<AccessGrant, PortError> {
                let n = self.0.fetch_add(1, Ordering::Relaxed);
                if n == 1 {
                    return Err(PortError::new("network"));
                }
                if n == 3 {
                    return Err(PortError::revoked());
                }
                Ok(AccessGrant {
                    token: AccessToken::new(format!("{}-{n}", source.secret())),
                    expires_in: Duration::from_secs(if n == 0 { 1 } else { 3600 }),
                    rotated: None,
                })
            }
        }
        let tokens = TokenProvider::new(
            Sequence(AtomicUsize::new(0)),
            InMemoryCredentials::with_token("a", "first"),
        );
        let a = account("a", "a@example.invalid");
        let b = account("b", "b@example.invalid");
        let first = tokens.access_token(&a).await.unwrap();
        for _ in 0..3 {
            assert!(matches!(
                tokens.access_token(&a).await,
                Err(AppError::Auth(_))
            ));
        }
        assert_eq!(tokens.auth().0.load(Ordering::Relaxed), 2);
        let session = tokens.session(&a.id);
        session.cached.lock().unwrap().as_mut().unwrap().state = State::Offline(Instant::now());
        let recovered = tokens.access_token(&a).await.unwrap();
        assert_ne!(first, recovered);
        recovered.reject();
        for _ in 0..3 {
            assert!(matches!(
                tokens.access_token(&a).await,
                Err(AppError::MissingCredentials(_))
            ));
        }
        assert_eq!(tokens.auth().0.load(Ordering::Relaxed), 4);
        tokens
            .credentials()
            .store(&b.id, &RefreshToken::new("other"))
            .await
            .unwrap();
        let other = tokens.access_token(&b).await.unwrap();
        tokens
            .credentials()
            .store(&a.id, &RefreshToken::new("new"))
            .await
            .unwrap();
        let linked = tokens.access_token(&a).await.unwrap();
        assert_ne!(linked, other);
        linked.reject();
        tokens.access_token(&a).await.unwrap().reject();
        assert!(matches!(
            tokens.access_token(&a).await,
            Err(AppError::MissingCredentials(_))
        ));
        assert_eq!(tokens.access_token(&b).await.unwrap(), other);
    }
}
