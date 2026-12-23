//! Select a protected profile at the point of use. No global current client.
use super::{CallbackPage, ClientConfig, KeyringCredentialStore, http_client};
use revolution_drive_adapter_google::{GoogleAuthenticator as Google, GooglePendingAuthorization};
use revolution_drive_application::ports::{
    AccessGrant, Authenticator, AuthorizedTokens, PendingAuthorization, PortError, RefreshToken,
};

pub struct GoogleAuthenticator {
    store: KeyringCredentialStore,
    page: CallbackPage,
}
pub struct PendingSignIn {
    profile: String,
    client: Google,
    pending: GooglePendingAuthorization,
}
impl PendingAuthorization for PendingSignIn {
    fn url(&self) -> &str {
        self.pending.url()
    }
}
impl GoogleAuthenticator {
    pub(super) fn new(store: KeyringCredentialStore, page: CallbackPage) -> Self {
        Self { store, page }
    }
    async fn client(&self, profile: &str) -> Result<Google, PortError> {
        let (id, secret) = self.store.client(profile).await?;
        let config = ClientConfig::manual(id, secret).ok_or_else(PortError::revoked)?;
        Ok(Google::new(config, http_client(), self.page.clone()))
    }
    pub async fn start_profile(&self, profile: String) -> Result<PendingSignIn, PortError> {
        let client = self.client(&profile).await?;
        let pending = client.start().await?;
        Ok(PendingSignIn {
            profile,
            client,
            pending,
        })
    }
}
impl Authenticator for GoogleAuthenticator {
    type Pending = PendingSignIn;
    async fn start(&self) -> Result<PendingSignIn, PortError> {
        let profiles = self.store.profiles().await?;
        let [profile] = profiles.as_slice() else {
            return Err(PortError::new("profile.select"));
        };
        self.start_profile(profile.clone()).await
    }
    async fn finish(&self, pending: PendingSignIn) -> Result<AuthorizedTokens, PortError> {
        let mut grant = pending.client.finish(pending.pending).await?;
        grant.refresh = grant.refresh.bind(pending.profile);
        Ok(grant)
    }
    async fn refresh(&self, token: &RefreshToken) -> Result<AccessGrant, PortError> {
        let profile = token.profile().ok_or_else(PortError::revoked)?;
        let mut grant = self.client(profile).await?.refresh(token).await?;
        grant.rotated = grant.rotated.map(|r| r.bind(profile.to_owned()));
        Ok(grant)
    }
}
