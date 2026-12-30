use std::error::Error;

use thiserror::Error;

/// Failure of an adapter behind a port. Opaque to the application layer.
#[derive(Debug, Error)]
#[error("{source}")]
pub struct PortError {
    source: Box<dyn Error + Send + Sync>,
    mutation_refused: bool,
}

/// A capacity check declined an allocation before creating its destination.
/// Retry only after all dispatch guards have been checked again.
#[derive(Debug, Error)]
#[error("space.reserve")]
pub struct SpaceDeferred;
#[derive(Debug, Error)]
#[error("upload.cooldown")]
struct Cooldown(u64);
impl PortError {
    /// A shared schedule rejected the call before it reached the provider.
    pub fn cooldown(seconds: u64) -> Self {
        Self::new(Cooldown(seconds))
    }
    pub fn deferred_request(&self) -> bool {
        self.source.is::<Cooldown>()
    }
    pub fn allocation_error(&self) -> Option<std::io::ErrorKind> {
        match self.source.downcast_ref::<std::io::Error>()?.kind() {
            cause @ (std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded) => {
                Some(cause)
            }
            _ => None,
        }
    }
    pub fn space_deferred(&self) -> bool {
        self.source.is::<SpaceDeferred>()
    }
    pub fn contended(&self) -> bool {
        matches!(
            self.source.downcast_ref::<std::fs::TryLockError>(),
            Some(std::fs::TryLockError::WouldBlock)
        )
    }
    pub fn new(source: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self {
            source: source.into(),
            mutation_refused: false,
        }
    }
    /// Affirmative evidence for this mutation only. A failed preflight
    /// read may itself have reached Drive, but the mutation never started.
    pub fn before_mutation(mut self) -> Self {
        self.mutation_refused = true;
        self
    }
    pub fn mutation_refused(&self) -> bool {
        self.mutation_refused
    }
}

#[derive(Debug, Error)]
#[error("authorization.revoked")]
struct Revoked;
impl PortError {
    pub fn revoked() -> Self {
        Self::new(Revoked)
    }
    pub fn is_revoked(&self) -> bool {
        self.source.is::<Revoked>()
    }
}

#[derive(Debug, Error)]
#[error("credentials.unavailable")]
struct Unavailable;
impl PortError {
    pub fn locked() -> Self {
        Self::new(Unavailable)
    }
    pub fn is_locked(&self) -> bool {
        self.source.is::<Unavailable>()
    }
}

#[derive(Debug, Error)]
#[error("storage.isolation")]
struct Isolation;

#[derive(Debug, Error)]
#[error("storage.isolation")]
struct RouteChanged;

// Preserve the reason for a refused upload when classifying its retry
// budget. A changed provider observation requires re-planning before
// any independent request, even if no session was opened.
#[derive(Debug, Error)]
#[error("upload.request")]
struct Refused(UploadFailure);

#[derive(Debug, Error)]
#[error("storage.durability")]
struct Durability;

impl PortError {
    pub fn isolation() -> Self {
        Self::new(Isolation)
    }
    pub fn is_isolation(&self) -> bool {
        self.source.is::<Isolation>() || self.source.is::<Refused>() || self.is_route_changed()
    }
    // A successful live read disproved the planned route. A failed
    // request still uses the provider retry budget and its deadline.
    pub(crate) fn route_changed() -> Self {
        Self::new(RouteChanged)
    }
    pub fn is_route_changed(&self) -> bool {
        self.source.is::<RouteChanged>()
    }

    /// The new file is live after rename. Only crash durability is uncertain.
    pub fn durability() -> Self {
        Self::new(Durability)
    }
    pub fn is_committed(&self) -> bool {
        self.source.is::<Durability>()
    }
}

/// Only positive evidence that a session did not commit can permit a new send.
#[derive(Debug, Error, Clone, Copy)]
#[error("upload.request")]
pub struct UploadFailure {
    pub before_send: bool,
    pub rejected: bool,
    pub permanent: bool,
    pub delay: u64,
}
impl PortError {
    /// The provider adapter has not tried to open a session or send content.
    pub fn before_upload(self) -> Self {
        let failure = UploadFailure {
            before_send: true,
            rejected: true,
            ..self.upload_failure()
        };
        if self.is_isolation() {
            Self::new(Refused(failure))
        } else {
            Self::new(failure)
        }
    }
    /// A later verification failure cannot erase an earlier possible effect.
    pub fn after_dispatch(mut self) -> Self {
        self.mutation_refused = false;
        let f = self.upload_failure();
        if !f.before_send && !f.rejected {
            return self;
        }
        let failure = UploadFailure {
            before_send: false,
            rejected: false,
            ..f
        };
        if self.is_isolation() {
            Self::new(Refused(failure))
        } else {
            Self::new(failure)
        }
    }
    pub fn project_limited(self) -> Self {
        Self::new(Project(self.upload_failure()))
    }
    pub fn is_project_limit(&self) -> bool {
        self.source.is::<Project>()
    }
    pub fn upload_failure(&self) -> UploadFailure {
        if let Some(refusal) = self.source.downcast_ref::<Refused>() {
            return refusal.0;
        }
        if let Some(wait) = self.source.downcast_ref::<Cooldown>() {
            return UploadFailure {
                delay: wait.0,
                permanent: false,
                before_send: false,
                rejected: false,
            };
        }
        if let Some(project) = self.source.downcast_ref::<Project>() {
            return project.0;
        }
        self.source
            .downcast_ref::<UploadFailure>()
            .copied()
            .unwrap_or(UploadFailure {
                before_send: false,
                rejected: false,
                permanent: self.is_revoked() || self.is_locked(),
                delay: 0,
            })
    }
}

#[derive(Debug, Error)]
#[error("upload.quota")]
struct Project(UploadFailure);
