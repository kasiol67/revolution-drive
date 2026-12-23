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
}
