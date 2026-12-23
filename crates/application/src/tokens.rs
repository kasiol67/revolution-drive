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
    Offline(Instant, bool),
    AfterRejection,
    Revoked,
}

impl State {
    fn revoked(&self) -> bool {
        // The early refresh deadline controls reuse, not a confirmed 401.
        matches!(self, Self::Revoked)
            || matches!(self, Self::Valid(token, _, true) if token.rejected())
    }
}
#[derive(Default)]
struct Session {
    serial: tokio::sync::Mutex<()>,
    cached: Mutex<Option<Cached>>,
}
impl Session {
    /// A failed read invalidates warm access, not the grant's rejection
    /// history or retry deadline. Never count the lock as an HTTP 401.
    fn suspend_access(&self) {
        let mut cached = self.cached.lock().unwrap();
        if let Some(record) = cached.as_mut()
            && let State::Valid(token, _, prior) = &record.state
        {
            let revoked = record.state.revoked();
            let retry = *prior || token.rejected();
            token.reject();
            if revoked {
                record.state = State::Revoked;
            } else if retry {
                record.state = State::AfterRejection;
            } else {
                *cached = None;
            }
        }
    }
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

    async fn read_grant(
        &self,
        account: &Account,
        session: &Session,
    ) -> Result<RefreshToken, AppError> {
        match self.credentials.load(&account.id).await {
            Ok(Some(source)) => Ok(source),
            Ok(None) => {
                session.suspend_access();
                Err(AppError::MissingCredentials(account.email.clone()))
            }
            Err(error) => {
                session.suspend_access();
                Err(AppError::Credentials(error))
            }
        }
    }

    /// Offline cache access still requires a local, unlocked session. Never
    /// turn this check into a network request.
    pub async fn check_local_session(&self, account: &Account) -> Result<(), AppError> {
        let session = self.session(&account.id);
        let source = self.read_grant(account, &session).await?;
        if !Arc::ptr_eq(&session, &self.session(&account.id)) {
            return Err(AppError::MissingCredentials(account.email.clone()));
        }
        let mut state = session.cached.lock().unwrap();
        if let Some(cache) = state.as_mut()
            && cache.source == source
            && cache.state.revoked()
        {
            cache.state = State::Revoked;
            return Err(AppError::MissingCredentials(account.email.clone()));
        }
        Ok(())
    }
    pub async fn access_token(&self, account: &Account) -> Result<AccessToken, AppError> {
        let session = self.session(&account.id);
        let _serial = session.serial.lock().await;
        let missing = || AppError::MissingCredentials(account.email.clone());
        let mut source = self.read_grant(account, &session).await?;
        // A waiter may have queued on a session that was replaced while a
        // different task refreshed it. Never refresh the new grant for it.
        if !Arc::ptr_eq(&session, &self.session(&account.id)) {
            return Err(missing());
        }
        let mut after_rejection = false;
        {
            let mut cached = session.cached.lock().unwrap();
            if let Some(record) = cached.as_mut()
                && record.source == source
            {
                match &record.state {
                    State::Revoked => return Err(missing()),
                    State::AfterRejection => after_rejection = true,
                    State::Offline(until, _) if Instant::now() < *until => {
                        return Err(AppError::Auth(PortError::new("auth.offline")));
                    }
                    State::Valid(token, _, had_rejection) if token.rejected() => {
                        if *had_rejection {
                            record.state = State::Revoked;
                            return Err(missing());
                        }
                        after_rejection = true;
                    }
                    State::Valid(token, until, _) if Instant::now() < *until => {
                        return Ok(token.clone());
                    }
                    State::Valid(token, ..) => {
                        // Invalidate queued clones before the refresh can block,
                        // fail or learn that the grant was revoked.
                        token.reject();
                        *cached = None;
                    }
                    State::Offline(_, prior) => after_rejection = *prior,
                }
            }
        }
        let result = self.auth.refresh(&source).await;
        // Remember the response for this grant even when the keyring locks
        // during the request. A different grant will not match this record.
        if let Err(e) = &result {
            if e.is_locked() {
                session.suspend_access();
            } else {
                let state = if e.is_revoked() {
                    State::Revoked
                } else {
                    State::Offline(Instant::now() + Duration::from_secs(30), after_rejection)
                };
                *session.cached.lock().unwrap() = Some(Cached {
                    source: source.clone(),
                    state,
                });
            }
        }
        // Disconnect, reauthorization and an independently running daemon may race the network.
        if self.read_grant(account, &session).await? != source
            || !Arc::ptr_eq(&session, &self.session(&account.id))
        {
            return Err(missing());
        }
        let mut grant = result.map_err(|e| {
            if e.is_revoked() {
                missing()
            } else if e.is_locked() {
                AppError::Credentials(e)
            } else {
                AppError::Auth(e)
            }
        })?;

        let until = Instant::now().checked_add(grant.expires_in.saturating_sub(EXPIRY_MARGIN));
        let Some(until) = until
            .filter(|_| !grant.expires_in.is_zero() && !grant.token.secret().trim().is_empty())
        else {
            *session.cached.lock().unwrap() = Some(Cached {
                source,
                state: State::Offline(Instant::now() + Duration::from_secs(30), after_rejection),
            });
            return Err(AppError::Auth(PortError::new("auth.invalid_response")));
        };
        if let Some(new) = grant.rotated {
            let new = new.with_session(source.session());
            self.credentials
                .rotate(&account.id, &source, &new)
                .await
                .map_err(AppError::Credentials)?;
            source = new;
        }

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
        assert!(first.check().await.is_err());
        let session = tokens.session(&a.id);
        session.cached.lock().unwrap().as_mut().unwrap().state =
            State::Offline(Instant::now(), false);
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

    use std::sync::atomic::{AtomicBool, Ordering};
    struct Store(AtomicBool, InMemoryCredentials);
    impl CredentialStore for Store {
        async fn load(&self, id: &AccountId) -> Result<Option<RefreshToken>, PortError> {
            if self.0.load(Ordering::SeqCst) {
                return Err(PortError::locked());
            }
            self.1.load(id).await
        }
        async fn store(&self, id: &AccountId, t: &RefreshToken) -> Result<(), PortError> {
            self.1.store(id, t).await
        }
        async fn delete(&self, id: &AccountId) -> Result<(), PortError> {
            self.1.delete(id).await
        }
    }

    #[tokio::test]
    async fn repeated_rejection_pauses_short_grants_even_after_the_refresh_deadline() {
        use crate::ports::{AccessGrant, AuthorizedTokens};
        use crate::use_cases::fakes::FakePending;
        use std::sync::atomic::AtomicUsize;
        struct Short(AtomicUsize, u64, bool);
        impl Authenticator for Short {
            type Pending = FakePending;
            async fn start(&self) -> Result<FakePending, PortError> {
                unreachable!()
            }
            async fn finish(&self, _: FakePending) -> Result<AuthorizedTokens, PortError> {
                unreachable!()
            }
            async fn refresh(&self, _: &RefreshToken) -> Result<AccessGrant, PortError> {
                let n = self.0.fetch_add(1, Ordering::Relaxed);
                if self.2 && n == 1 {
                    return Err(PortError::new("network"));
                }
                Ok(AccessGrant {
                    token: AccessToken::new(format!("synthetic-{n}")),
                    expires_in: Duration::from_secs(self.1),
                    rotated: None,
                })
            }
        }
        let a = account("a", "a@example.invalid");
        for (seconds, local_first, outage) in
            [(1, true, false), (60, false, false), (1, false, true)]
        {
            let tokens = TokenProvider::new(
                Short(AtomicUsize::new(0), seconds, outage),
                Store(
                    AtomicBool::new(false),
                    InMemoryCredentials::with_token("a", "original"),
                ),
            );
            tokens.access_token(&a).await.unwrap().reject();
            if outage {
                assert!(matches!(
                    tokens.access_token(&a).await,
                    Err(AppError::Auth(_))
                ));
                let session = tokens.session(&a.id);
                let mut saved = session.cached.lock().unwrap();
                let State::Offline(until, ..) = &mut saved.as_mut().unwrap().state else {
                    panic!("expected backoff")
                };
                *until = Instant::now();
            }
            tokens.access_token(&a).await.unwrap().reject();
            let attempts = 2 + usize::from(outage);
            if local_first {
                assert!(matches!(
                    tokens.check_local_session(&a).await,
                    Err(AppError::MissingCredentials(_))
                ));
            }
            for _ in 0..3 {
                assert!(matches!(
                    tokens.access_token(&a).await,
                    Err(AppError::MissingCredentials(_))
                ));
            }
            tokens.credentials().0.store(true, Ordering::SeqCst);
            assert!(matches!(
                tokens.access_token(&a).await,
                Err(AppError::Credentials(_))
            ));
            tokens.credentials().0.store(false, Ordering::SeqCst);
            assert!(tokens.check_local_session(&a).await.is_err());
            assert!(matches!(
                tokens.access_token(&a).await,
                Err(AppError::MissingCredentials(_))
            ));
            assert_eq!(tokens.auth().0.load(Ordering::Relaxed), attempts);
            tokens
                .credentials()
                .store(
                    &a.id,
                    &RefreshToken::new("original").with_session(Some([3; 16])),
                )
                .await
                .unwrap();
            tokens.check_local_session(&a).await.unwrap();
            tokens.access_token(&a).await.unwrap();
            assert_eq!(tokens.auth().0.load(Ordering::Relaxed), attempts + 1);
        }
    }

    #[tokio::test]
    async fn lock_preserves_revocation_until_a_new_session() {
        let a = account("a", "a@example.invalid");
        let b = account("b", "b@example.invalid");
        let source = RefreshToken::new(FakeAuth::REFRESH_TOKEN);
        let tokens = TokenProvider::new(
            FakeAuth::default(),
            Store(AtomicBool::new(false), InMemoryCredentials::default()),
        );
        let store = tokens.credentials();
        store
            .store(&a.id, &source.clone().with_session(Some([1; 16])))
            .await
            .unwrap();
        store.store(&b.id, &source).await.unwrap();
        for _ in 0..2 {
            tokens.access_token(&a).await.unwrap().reject();
        }
        assert!(matches!(
            tokens.access_token(&a).await,
            Err(AppError::MissingCredentials(_))
        ));
        assert_eq!(tokens.auth().refresh_count(), 2);
        store.0.store(true, Ordering::SeqCst);
        assert!(
            matches!(tokens.access_token(&a).await,Err(AppError::Credentials(e)) if e.is_locked())
        );
        store.0.store(false, Ordering::SeqCst);
        assert!(matches!(
            tokens.check_local_session(&a).await,
            Err(AppError::MissingCredentials(_))
        ));
        assert!(matches!(
            tokens.access_token(&a).await,
            Err(AppError::MissingCredentials(_))
        ));
        assert_eq!(tokens.auth().refresh_count(), 2);
        let other = tokens.access_token(&b).await.unwrap();
        store
            .store(&a.id, &source.clone().with_session(Some([2; 16])))
            .await
            .unwrap();
        tokens.check_local_session(&a).await.unwrap();
        let recovered = tokens.access_token(&a).await.unwrap();
        assert_eq!(tokens.auth().refresh_count(), 4);
        store.0.store(true, Ordering::SeqCst);
        assert!(tokens.check_local_session(&a).await.is_err());
        assert!(recovered.rejected());
        store.0.store(false, Ordering::SeqCst);
        assert!(!other.rejected());
        assert_eq!(tokens.access_token(&b).await.unwrap(), other);
        assert_eq!(tokens.auth().refresh_count(), 4);
    }

    #[tokio::test]
    async fn revocation_survives_a_lock_during_the_refresh_reply() {
        use crate::ports::{AccessGrant, AuthorizedTokens};
        use crate::use_cases::fakes::FakePending;
        use std::sync::atomic::AtomicUsize;
        struct Revoked(AtomicUsize);
        impl Authenticator for Revoked {
            type Pending = FakePending;
            async fn start(&self) -> Result<FakePending, PortError> {
                unreachable!()
            }
            async fn finish(&self, _: FakePending) -> Result<AuthorizedTokens, PortError> {
                unreachable!()
            }
            async fn refresh(&self, _: &RefreshToken) -> Result<AccessGrant, PortError> {
                self.0.fetch_add(1, Ordering::Relaxed);
                tokio::task::yield_now().await;
                Err(PortError::revoked())
            }
        }
        let a = account("a", "a@example.invalid");
        let tokens = TokenProvider::new(
            Revoked(AtomicUsize::new(0)),
            Store(
                AtomicBool::new(false),
                InMemoryCredentials::with_token("a", "original"),
            ),
        );
        let (result, ()) = tokio::join!(biased; tokens.access_token(&a), async {
            assert_eq!(tokens.auth().0.load(Ordering::Relaxed),1);
            tokens.credentials().0.store(true,Ordering::SeqCst);
        });
        assert!(matches!(result,Err(AppError::Credentials(e)) if e.is_locked()));
        tokens.credentials().0.store(false, Ordering::SeqCst);
        assert!(tokens.check_local_session(&a).await.is_err());
        assert!(matches!(
            tokens.access_token(&a).await,
            Err(AppError::MissingCredentials(_))
        ));
        assert_eq!(tokens.auth().0.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn storage_lock_does_not_reset_network_backoff() {
        let a = account("a", "a@example.invalid");
        let tokens = TokenProvider::new(
            FakeAuth::default(),
            Store(
                AtomicBool::new(false),
                InMemoryCredentials::with_token("a", "offline"),
            ),
        );
        assert!(matches!(
            tokens.access_token(&a).await,
            Err(AppError::Auth(_))
        ));
        tokens.credentials().0.store(true, Ordering::SeqCst);
        assert!(matches!(
            tokens.access_token(&a).await,
            Err(AppError::Credentials(_))
        ));
        tokens.credentials().0.store(false, Ordering::SeqCst);
        assert!(matches!(
            tokens.access_token(&a).await,
            Err(AppError::Auth(_))
        ));
        assert_eq!(tokens.auth().refresh_count(), 1);
    }

    #[tokio::test]
    async fn a_waiter_on_a_forgotten_session_cannot_refresh_the_new_grant() {
        let a = account("a", "a@example.invalid");
        let tokens = TokenProvider::new(
            FakeAuth::default(),
            InMemoryCredentials::with_token("a", FakeAuth::REFRESH_TOKEN),
        );
        let old = tokens.session(&a.id);
        let guard = old.serial.lock().await;
        let (stale, ()) = tokio::join!(biased; tokens.access_token(&a), async {
            tokens.forget(&a);
            tokens.credentials().store(&a.id,&RefreshToken::new(FakeAuth::REFRESH_TOKEN).with_session(Some([2;16]))).await.unwrap();
            drop(guard);
        });
        assert!(matches!(stale, Err(AppError::MissingCredentials(_))));
        assert_eq!(tokens.auth().refresh_count(), 0);
        tokens.access_token(&a).await.unwrap();
        assert_eq!(tokens.auth().refresh_count(), 1);
    }

    #[tokio::test]
    async fn locked_warm_session_and_disconnect_during_refresh() {
        use crate::ports::{AccessGrant, AuthorizedTokens};
        use crate::use_cases::fakes::FakePending;
        let a = account("a", "a@example.invalid");
        let tokens = TokenProvider::new(
            FakeAuth::default(),
            Store(
                AtomicBool::new(false),
                InMemoryCredentials::with_token("a", FakeAuth::REFRESH_TOKEN),
            ),
        );
        let warm = tokens.access_token(&a).await.unwrap();
        tokens.credentials().0.store(true, Ordering::SeqCst);
        assert!(tokens.check_local_session(&a).await.is_err());
        assert!(matches!(
            tokens.access_token(&a).await,
            Err(AppError::Credentials(_))
        ));
        assert!(warm.rejected());
        assert_eq!(tokens.auth().refresh_count(), 1);
        tokens.credentials().0.store(false, Ordering::SeqCst);
        tokens.access_token(&a).await.unwrap();
        assert_eq!(tokens.auth().refresh_count(), 2);
        struct Paused(tokio::sync::Notify, tokio::sync::Notify);
        impl Authenticator for Paused {
            type Pending = FakePending;
            async fn start(&self) -> Result<FakePending, PortError> {
                unreachable!()
            }
            async fn finish(&self, _: FakePending) -> Result<AuthorizedTokens, PortError> {
                unreachable!()
            }
            async fn refresh(&self, token: &RefreshToken) -> Result<AccessGrant, PortError> {
                self.0.notify_one();
                self.1.notified().await;
                FakeAuth::default().refresh(token).await
            }
        }
        let provider = TokenProvider::new(
            Paused(Default::default(), Default::default()),
            InMemoryCredentials::with_token("a", FakeAuth::REFRESH_TOKEN),
        );
        let (grant, ()) = tokio::join!(provider.access_token(&a), async {
            provider.auth().0.notified().await;
            provider.credentials().delete(&a.id).await.unwrap();
            provider.forget(&a);
            provider.auth().1.notify_one();
        });
        assert!(grant.is_err());
        assert!(provider.access_token(&a).await.is_err());
    }
}
