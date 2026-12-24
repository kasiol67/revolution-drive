use std::error::Error;

use thiserror::Error;

/// Failure of an adapter behind a port. Opaque to the application layer.
#[derive(Debug, Error)]
#[error(transparent)]
pub struct PortError(Box<dyn Error + Send + Sync>);

impl PortError {
    pub fn new(source: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self(source.into())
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
        self.0.is::<Revoked>()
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
        self.0.is::<Unavailable>()
    }
}

#[derive(Debug, Error)]
#[error("storage.isolation")]
struct Isolation;

#[derive(Debug, Error)]
#[error("storage.durability")]
struct Durability;

impl PortError {
    pub fn isolation() -> Self {
        Self::new(Isolation)
    }
    pub fn is_isolation(&self) -> bool {
        self.0.is::<Isolation>()
    }

    /// The new file is live after rename. Only crash durability is uncertain.
    pub fn durability() -> Self {
        Self::new(Durability)
    }
    pub fn is_committed(&self) -> bool {
        self.0.is::<Durability>()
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
        Self::new(UploadFailure {
            before_send: true,
            rejected: true,
            ..self.upload_failure()
        })
    }
    pub fn upload_failure(&self) -> UploadFailure {
        self.0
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
