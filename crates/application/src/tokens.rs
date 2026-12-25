use crate::{
    AppError,
    ports::{AccessToken, Authenticator, CredentialStore, PortError, RefreshToken, Rejections},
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
    history: Rejections,
    state: State,
}
enum State {
    Valid(AccessToken, Instant),
    Offline(Instant),
    NeedsRefresh,
    Revoked,
}
impl Cached {
    // The provider already partitions sessions by account. Another process
    // can rotate the secret within this same profile and session generation.
    // Only the exact stored token may supply reusable access credentials.
    fn same_grant(&self, source: &RefreshToken) -> bool {
        self.source == *source
            || (source.session().is_some()
                && self.source.session() == source.session()
                && self.source.profile() == source.profile())
    }

    fn revoked(&self) -> bool {
        matches!(self.state, State::Revoked) || self.history.blocked()
    }
}
#[derive(Default)]
struct Session {
    serial: tokio::sync::Mutex<()>,
    cached: Mutex<Option<Cached>>,
}
impl Session {
    /// Discard warm access while retaining the rejection history and
    /// any existing network retry deadline for the same grant.
    fn suspend_access(&self) {
        let mut cached = self.cached.lock().unwrap();
        if let Some(record) = cached.as_mut()
            && let State::Valid(token, _) = &record.state
        {
            token.invalidate();
            record.state = State::NeedsRefresh;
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
            && cache.same_grant(&source)
            && cache.revoked()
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
        let history = {
            let mut cached = session.cached.lock().unwrap();
            if let Some(record) = cached.as_mut()
                && record.same_grant(&source)
            {
                if record.revoked() {
                    return Err(missing());
                }
                match &record.state {
                    State::Offline(until) if Instant::now() < *until => {
                        return Err(AppError::Auth(PortError::new("auth.offline")));
                    }
                    State::Valid(token, until)
                        if record.source == source
                            && Instant::now() < *until
                            && !token.rejected() =>
                    {
                        return Ok(token.clone());
                    }
                    State::Valid(token, _) => {
                        // An outstanding request may still report a real 401.
                        token.invalidate();
                        record.state = State::NeedsRefresh;
                    }
                    _ => {}
                }
                record.history.clone()
            } else {
                Rejections::default()
            }
        };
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
                    State::Offline(Instant::now() + Duration::from_secs(30))
                };
                *session.cached.lock().unwrap() = Some(Cached {
                    source: source.clone(),
                    history: history.clone(),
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
                history,
                state: State::Offline(Instant::now() + Duration::from_secs(30)),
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

        grant.token.owner = Some(account.id.clone());
        grant.token.track(history.clone());
        self.credentials
            .bind(&account.id, &source, &mut grant.token);
        *session.cached.lock().unwrap() = Some(Cached {
            source,
            history,
            state: State::Valid(grant.token.clone(), until),
        });
        if grant.token.rejected() || !Arc::ptr_eq(&session, &self.session(&account.id)) {
            grant.token.invalidate();
            return Err(missing());
        }
        Ok(grant.token)
    }
    pub fn forget(&self, account: &Account) {
        if let Some(s) = self.sessions.lock().unwrap().remove(&account.id)
            && let Some(Cached {
                state: State::Valid(t, ..),
                ..
            }) = s.cached.lock().unwrap().take()
        {
            t.invalidate();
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
        async fn rotate(
            &self,
            id: &AccountId,
            expected: &RefreshToken,
            new: &RefreshToken,
        ) -> Result<(), PortError> {
            assert_eq!(self.load(id).await?.as_ref(), Some(expected));
            self.store(id, new).await?;
            Err(PortError::durability())
        }
        async fn delete(&self, id: &AccountId) -> Result<(), PortError> {
            self.1.delete(id).await
        }
    }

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

    #[tokio::test]
    async fn overlapping_rejections_follow_the_grant_even_after_token_replacement() {
        let a = account("a", "a@example.invalid");
        let b = account("b", "b@example.invalid");
        let tokens = TokenProvider::new(
            Short(AtomicUsize::new(0), 60, false),
            InMemoryCredentials::with_token("a", "same"),
        );
        let first = tokens.access_token(&a).await.unwrap();
        first.check().await.unwrap();
        first.reject();
        first.clone().reject();
        let second = tokens.access_token(&a).await.unwrap();
        second.check().await.unwrap();
        let third = tokens.access_token(&a).await.unwrap();
        third.check().await.unwrap();
        // The second reply arrives after the third request has left.
        second.reject();
        third.accepted();
        assert!(third.check().await.is_err());
        assert!(tokens.check_local_session(&a).await.is_err());
        for _ in 0..4 {
            assert!(matches!(
                tokens.access_token(&a).await,
                Err(AppError::MissingCredentials(_))
            ));
        }
        assert_eq!(tokens.auth().0.load(Ordering::Relaxed), 3);
        tokens
            .credentials()
            .store(&b.id, &RefreshToken::new("same"))
            .await
            .unwrap();
        let other = tokens.access_token(&b).await.unwrap();
        tokens
            .credentials()
            .store(
                &a.id,
                &RefreshToken::new("same").with_session(Some([4; 16])),
            )
            .await
            .unwrap();
        let fresh = tokens.access_token(&a).await.unwrap();
        third.reject();
        fresh.check().await.unwrap();
        other.check().await.unwrap();
        fresh.reject();
        let replacement = tokens.access_token(&a).await.unwrap();
        replacement.accepted();
        replacement.reject();
        tokens
            .access_token(&a)
            .await
            .unwrap()
            .check()
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn rotation_with_a_durability_warning_preserves_pending_replies() {
        struct Rotating(Short);
        impl Authenticator for Rotating {
            type Pending = FakePending;
            async fn start(&self) -> Result<FakePending, PortError> {
                unreachable!()
            }
            async fn finish(&self, _: FakePending) -> Result<AuthorizedTokens, PortError> {
                unreachable!()
            }
            async fn refresh(&self, source: &RefreshToken) -> Result<AccessGrant, PortError> {
                let mut grant = self.0.refresh(source).await?;
                if self.0.0.load(Ordering::Relaxed) == 3 {
                    grant.rotated = Some(RefreshToken::new("next").bind("client".into()));
                }
                Ok(grant)
            }
        }
        let a = account("a", "a@example.invalid");
        let store = Store(AtomicBool::new(false), InMemoryCredentials::default());
        let first = RefreshToken::new("original")
            .bind("client".into())
            .with_session(Some([1; 16]));
        store.store(&a.id, &first).await.unwrap();
        let tokens = TokenProvider::new(Rotating(Short(AtomicUsize::new(0), 60, false)), store);
        let one = tokens.access_token(&a).await.unwrap();
        one.check().await.unwrap();
        let two = tokens.access_token(&a).await.unwrap();
        two.check().await.unwrap();
        assert!(
            matches!(tokens.access_token(&a).await,Err(AppError::Credentials(e)) if e.is_committed())
        );
        let rotated = tokens.credentials().load(&a.id).await.unwrap().unwrap();
        assert_ne!(rotated, first);
        assert_eq!(rotated.session(), first.session());
        one.reject();
        two.reject();
        assert!(tokens.check_local_session(&a).await.is_err());
        assert!(matches!(
            tokens.access_token(&a).await,
            Err(AppError::MissingCredentials(_))
        ));
        assert_eq!(tokens.auth().0.0.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn rotating_a_secret_keeps_the_pause_but_never_reuses_warm_access() {
        let a = account("a", "a@example.invalid");
        let b = account("b", "b@example.invalid");
        let tokens = TokenProvider::new(
            Short(AtomicUsize::new(0), 3600, false),
            InMemoryCredentials::default(),
        );
        let grant = |value: &str, generation: u8| {
            RefreshToken::new(value)
                .bind("profile".into())
                .with_session(Some([generation; 16]))
        };
        let store = tokens.credentials();
        store.store(&a.id, &grant("initial", 1)).await.unwrap();
        store.store(&b.id, &grant("initial", 1)).await.unwrap();
        let initial = tokens.access_token(&a).await.unwrap();
        // Another process rotated the secret without a new authorization.
        store.store(&a.id, &grant("rotated", 1)).await.unwrap();
        let updated = tokens.access_token(&a).await.unwrap();
        assert_ne!(initial, updated);
        assert!(initial.check().await.is_err());
        updated.reject();
        store.store(&a.id, &grant("second", 1)).await.unwrap();
        tokens.access_token(&a).await.unwrap().reject();
        store.store(&a.id, &grant("third", 1)).await.unwrap();
        assert!(tokens.check_local_session(&a).await.is_err());
        assert!(matches!(
            tokens.access_token(&a).await,
            Err(AppError::MissingCredentials(_))
        ));
        assert_eq!(tokens.auth().0.load(Ordering::Relaxed), 3);
        let other = tokens.access_token(&b).await.unwrap();
        store.store(&a.id, &grant("third", 2)).await.unwrap();
        tokens.check_local_session(&a).await.unwrap();
        tokens
            .access_token(&a)
            .await
            .unwrap()
            .check()
            .await
            .unwrap();
        other.check().await.unwrap();
    }

    #[tokio::test]
    async fn repeated_rejection_pauses_short_grants_even_after_the_refresh_deadline() {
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
