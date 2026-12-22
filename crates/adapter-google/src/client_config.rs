//! Runtime-only desktop OAuth input. No implicit file, environment or build defaults.
use serde::Deserialize;

#[derive(Clone, Deserialize)]
pub struct ClientConfig {
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Deserialize)]
struct ClientFile {
    installed: ClientConfig,
}

impl ClientConfig {
    pub fn from_desktop_json(input: &[u8]) -> Option<Self> {
        let config = serde_json::from_slice::<ClientFile>(input).ok()?.installed;
        (!config.client_id.trim().is_empty() && !config.client_secret.trim().is_empty())
            .then_some(config)
    }

    /// Fail closed until an encrypted profile can be opened without plaintext fallback.
    pub fn protected_profile() -> Option<Self> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_google_desktop_client_file() {
        let marker = format!("synthetic-{}", std::process::id());
        let json = serde_json::json!({"installed":{"client_id":marker,"client_secret":marker}});
        let config = ClientConfig::from_desktop_json(json.to_string().as_bytes()).unwrap();
        assert_eq!(config.client_id, marker);
        assert_eq!(config.client_secret, marker);
    }

    #[test]
    fn rejects_web_client_file() {
        for input in [br#"{"web":{}}"#.as_slice(), b"{}", b"invalid"] {
            assert!(ClientConfig::from_desktop_json(input).is_none());
        }
    }

    #[test]
    fn no_implicit_client() {
        assert!(ClientConfig::protected_profile().is_none());
    }
}
