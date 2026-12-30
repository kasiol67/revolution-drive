//! Google adapters: OAuth 2.0 sign-in and the Google Drive API.

mod auth;
mod client_config;
#[cfg(test)]
#[macro_use]
#[path = "../../adapter-sqlite/src/test_volume.rs"]
mod test_volume;
mod drive;

pub use auth::{CallbackPage, GoogleAuthenticator, GooglePendingAuthorization};
pub use client_config::ClientConfig;
pub use drive::GoogleDrive;

/// HTTP client shared by the adapters. Redirects are disabled, as required
/// by OAuth token requests.
pub fn http_client() -> oauth2::reqwest::Client {
    oauth2::reqwest::Client::builder()
        .redirect(oauth2::reqwest::redirect::Policy::none())
        .retry(oauth2::reqwest::retry::never())
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .expect("TLS backend is available")
}
