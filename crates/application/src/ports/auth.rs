use std::fmt;
use std::future::Future;
use std::time::Duration;

use super::PortError;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use zeroize::Zeroizing;

/// The profile identifier travels with the credential, never with the active view.
#[derive(Clone, PartialEq, Eq)]
pub struct RefreshToken(Zeroizing<String>, Option<String>, Option<[u8; 16]>);

impl RefreshToken {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()), None, None)
    }

    pub fn session(&self) -> Option<[u8; 16]> {
        self.2
    }
    pub fn with_session(mut self, session: Option<[u8; 16]>) -> Self {
        self.2 = session;
        self
    }
    pub fn bind(mut self, profile: String) -> Self {
        self.1 = Some(profile);
        self
    }
    pub fn profile(&self) -> Option<&str> {
        self.1.as_deref()
    }
    pub fn secret(&self) -> &str {
        &self.0
    }
}

/// Check the issuing session again before a queued HTTP request leaves the process.
pub trait Session: Send + Sync {
    fn check(&self) -> std::pin::Pin<Box<dyn Future<Output = Result<(), PortError>> + Send + '_>>;
}

/// Shared only by access tokens from one account grant. A delayed 401
/// must still reach a newer token issued while the request was in flight.
#[derive(Clone, Default)]
pub(crate) struct Rejections(Arc<std::sync::Mutex<u8>>);

impl Rejections {
    pub(crate) fn blocked(&self) -> bool {
        *self.0.lock().unwrap() >= 2
    }
}

/// Only a queue-local token clone carries this negative collision set.
/// Fresh permission and ancestry checks must never consult it.
#[derive(Default)]
pub(crate) struct StreamInventory {
    pub(crate) roots: tokio::sync::OnceCell<(
        revolution_drive_domain::AccountId,
        Vec<revolution_drive_domain::DriveItemId>,
    )>,
    pub(crate) observed:
        std::sync::Mutex<std::collections::HashSet<revolution_drive_domain::DriveItemId>>,
}
pub(crate) type StreamRoots = Arc<StreamInventory>;

#[derive(Clone)]
pub struct AccessToken {
    mirror_folders: Option<Arc<[revolution_drive_domain::DriveItem]>>,
    mirror_target: Option<Arc<revolution_drive_domain::DriveItemId>>,
    pub(crate) stream_roots: Option<StreamRoots>,
    pub(crate) owner: Option<revolution_drive_domain::AccountId>,
    pub(super) ids: Arc<tokio::sync::Mutex<super::allocation::Available>>,
    secret: Arc<Zeroizing<String>>,
    invalidated: Arc<AtomicBool>,
    rejected: Arc<AtomicBool>,
    history: Rejections,
    session: Option<Arc<dyn Session>>,
}
impl AccessToken {
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            owner: None,
            ids: Arc::default(),
            stream_roots: None,
            mirror_folders: None,
            mirror_target: None,
            secret: Arc::new(Zeroizing::new(token.into())),
            invalidated: Arc::default(),
            rejected: Arc::default(),
            history: Rejections::default(),
            session: None,
        }
    }
    pub fn secret(&self) -> &str {
        &self.secret
    }
    pub fn owner(&self) -> Option<&revolution_drive_domain::AccountId> {
        self.owner.as_ref()
    }
    /// Bind one Mirror request and its retries to this inventory. The
    /// credential, session and ID allocation remain shared with the caller.
    pub fn with_mirror_route(&self, folders: Vec<revolution_drive_domain::DriveItem>) -> Self {
        Self {
            mirror_folders: Some(folders.into()),
            ..self.clone()
        }
    }
    pub fn has_mirror_route(&self, route: &[revolution_drive_domain::DriveItemId]) -> bool {
        !route.is_empty()
            && self
                .mirror_folders
                .as_ref()
                .is_some_and(|folders| folders.iter().map(|f| &f.id).eq(route.iter()))
    }
    /// Bind one observed upload target independently of the parent route.
    /// This grants no authority to open a session or change the item.
    pub fn with_mirror_target(mut self, id: &revolution_drive_domain::DriveItemId) -> Self {
        self.mirror_target = Some(Arc::new(id.clone()));
        self
    }
    /// Only a positive Trash observation of a bound item proves that
    /// the current Mirror inventory has changed. Missing access cannot.
    pub fn check_trashed_item(&self, id: &str) -> Result<(), PortError> {
        if !id.is_empty()
            && (self
                .mirror_target
                .as_ref()
                .is_some_and(|item| item.as_str() == id)
                || self
                    .mirror_folders
                    .as_ref()
                    .is_some_and(|folders| folders.iter().any(|folder| folder.id.as_str() == id)))
        {
            return Err(PortError::route_changed());
        }
        Ok(())
    }
    /// A permission GET also observes the folder's current coordinates.
    /// Include the selection itself even when it is the only route entry.
    pub fn check_mirror_item(
        &self,
        item: &revolution_drive_domain::DriveItem,
    ) -> Result<(), PortError> {
        if self.mirror_folders.as_ref().is_some_and(|folders| {
            folders.iter().any(|f| {
                f.id == item.id
                    && (f.name != item.name || f.parents != item.parents || f.kind != item.kind)
            })
        }) {
            return Err(PortError::route_changed());
        }
        Ok(())
    }
    pub fn check_mirror_folder(
        &self,
        id: &revolution_drive_domain::DriveItemId,
        name: &str,
    ) -> Result<(), PortError> {
        if self
            .mirror_folders
            .as_ref()
            .is_some_and(|folders| folders.iter().any(|f| &f.id == id && f.name != name))
        {
            return Err(PortError::route_changed());
        }
        Ok(())
    }
    pub fn bind_session(&mut self, session: Arc<dyn Session>) {
        self.session = Some(session);
    }
    pub(crate) fn track(&mut self, history: Rejections) {
        self.history = history;
    }
    /// Stop local dispatch without manufacturing a provider rejection.
    pub(crate) fn invalidate(&self) {
        self.invalidated.store(true, Ordering::Release);
    }
    /// Count a rejected token once even if multiple requests used its clones.
    pub fn reject(&self) {
        let mut count = self.history.0.lock().unwrap();
        if !self.rejected.swap(true, Ordering::AcqRel) {
            *count = count.saturating_add(1);
        }
    }
    /// A successful call with a live token ends a single rejection streak.
    /// A late success must never resume a revoked grant.
    pub fn accepted(&self) {
        let mut count = self.history.0.lock().unwrap();
        if *count == 1
            && !self.invalidated.load(Ordering::Acquire)
            && !self.rejected.load(Ordering::Acquire)
        {
            *count = 0;
        }
    }
    pub fn rejected(&self) -> bool {
        self.invalidated.load(Ordering::Acquire)
            || self.rejected.load(Ordering::Acquire)
            || self.history.blocked()
    }
    pub async fn check(&self) -> Result<(), PortError> {
        if let Some(session) = &self.session {
            session.check().await?;
        }
        if self.rejected() {
            return Err(PortError::revoked());
        }
        Ok(())
    }
}
impl PartialEq for AccessToken {
    fn eq(&self, other: &Self) -> bool {
        self.secret == other.secret
    }
}
impl Eq for AccessToken {}
impl fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccessToken(<redacted>)")
    }
}
impl fmt::Debug for RefreshToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RefreshToken(<redacted>)")
    }
}

#[derive(Debug, Clone)]
pub struct AuthorizedTokens {
    pub access: AccessToken,
    pub refresh: RefreshToken,
}

/// A fresh access token and how long it stays valid.
#[derive(Debug, Clone)]
pub struct AccessGrant {
    pub token: AccessToken,
    pub expires_in: Duration,
    pub rotated: Option<RefreshToken>,
}

/// An authorization started with [`Authenticator::start`], waiting for the
/// user to sign in.
pub trait PendingAuthorization: Send {
    /// URL the user must open in a browser to sign in.
    fn url(&self) -> &str;
}

/// Signs users in to their Google account (OAuth 2.0).
pub trait Authenticator: Sync {
    type Pending: PendingAuthorization;

    fn start(&self) -> impl Future<Output = Result<Self::Pending, PortError>> + Send;

    /// Waits for the user to complete sign-in in the browser.
    fn finish(
        &self,
        pending: Self::Pending,
    ) -> impl Future<Output = Result<AuthorizedTokens, PortError>> + Send;

    fn refresh(
        &self,
        token: &RefreshToken,
    ) -> impl Future<Output = Result<AccessGrant, PortError>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_redacted_in_debug_output() {
        assert_eq!(
            format!(
                "{:?}",
                RefreshToken::new(format!("synthetic-{}", std::process::id()))
            ),
            "RefreshToken(<redacted>)"
        );
        assert_eq!(
            format!(
                "{:?}",
                AccessToken::new(format!("synthetic-{}", std::process::id()))
            ),
            "AccessToken(<redacted>)"
        );
    }
}
