//! Runtime-only desktop OAuth input. No implicit file, environment or build defaults.
use serde::Deserialize;
use std::{io::Read, os::unix::fs::OpenOptionsExt, path::Path};
use zeroize::Zeroizing;
const MAX_INPUT: u64 = 64 * 1024;

#[derive(Clone, Deserialize)]
pub struct ClientConfig {
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Deserialize)]
struct ClientFile {
    installed: ClientConfig,
    #[serde(default)]
    web: Option<serde_json::Value>,
}

impl ClientConfig {
    pub fn manual(client_id: String, client_secret: String) -> Option<Self> {
        let valid = |v: &str| {
            !v.is_empty()
                && v.len() <= 1024
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        (valid(&client_id) && valid(&client_secret)).then_some(Self {
            client_id,
            client_secret,
        })
    }
    pub fn from_desktop_json(input: &[u8]) -> Option<Self> {
        if input.len() > MAX_INPUT as usize {
            return None;
        }
        let file = serde_json::from_slice::<ClientFile>(input).ok()?;
        if file.web.is_some() {
            return None;
        }
        Self::manual(file.installed.client_id, file.installed.client_secret)
    }
    pub fn import(path: &Path) -> Option<Self> {
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(flags.bits() as i32)
            .open(path)
            .ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut input = Zeroizing::new(Vec::new());
        file.take(MAX_INPUT + 1).read_to_end(&mut input).ok()?;
        Self::from_desktop_json(&input)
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

    #[test]
    fn runtime_input_is_bounded_and_read_only() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("input");
        let marker = format!("synthetic-{}", std::process::id());
        let data=serde_json::to_vec(&serde_json::json!({"installed":{"client_id":marker,"client_secret":marker,"token_uri":"ignored"}})).unwrap();
        std::fs::write(&path, &data).unwrap();
        let manual = ClientConfig::manual(marker.clone(), marker.clone()).unwrap();
        let imported = ClientConfig::import(&path).unwrap();
        assert!(
            manual.client_id == imported.client_id
                && manual.client_secret == imported.client_secret
        );
        assert!(std::fs::read(&path).unwrap() == data);
        assert_eq!(tmp.path().read_dir().unwrap().count(), 1);
        for invalid in ["", "  ", "abc\n", "unsafe/"] {
            assert!(ClientConfig::manual(marker.clone(), invalid.into()).is_none());
        }
        assert!(ClientConfig::from_desktop_json(&vec![0; 65537]).is_none());
    }
}
