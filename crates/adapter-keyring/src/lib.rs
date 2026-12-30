//! Runtime profiles and account grants in a single authenticated, atomically
//! replaced vault. Only the desktop secret service or Secret portal holds a key.
use revolution_drive_application::ports::{
    AccessToken, CredentialStore, PortError, RefreshToken, Session,
};
use revolution_drive_domain::AccountId;
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    hkdf,
    rand::{SecureRandom, SystemRandom},
};
use rustix::fs::{Mode, OFlags, openat};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use zeroize::{ZeroizeOnDrop, Zeroizing};

const APPLICATION: &str = "io.github.kasiol67.RevolutionDrive";
const CONTEXT: &[u8] = b"io.github.kasiol67.RevolutionDrive/vault/v1";
const FILE: &str = "vault.v1";
const MAX: u64 = 4 * 1024 * 1024;
type Result<T> = std::result::Result<T, PortError>;
fn unavailable() -> PortError {
    PortError::locked()
}
fn random<const N: usize>() -> Result<[u8; N]> {
    let mut value = [0; N];
    SystemRandom::new()
        .fill(&mut value)
        .map_err(|_| unavailable())?;
    Ok(value)
}

#[derive(Serialize, Deserialize, ZeroizeOnDrop)]
struct Client {
    id: String,
    secret: String,
}
#[derive(Serialize, Deserialize, ZeroizeOnDrop)]
struct Record {
    session: [u8; 16],
    profile: String,
    token: String,
}
impl Record {
    fn grant(&self) -> RefreshToken {
        RefreshToken::new(&self.token)
            .bind(self.profile.clone())
            .with_session(Some(self.session))
    }
}
#[derive(Default, Serialize, Deserialize)]
struct Vault {
    profiles: BTreeMap<String, Client>,
    accounts: BTreeMap<String, Record>,
}

/// Anchor all opens to directory descriptors. Do not repair or follow an
/// existing public, foreign or redirected credential directory.
fn directory(home: &Path, path: &Path, create: bool) -> Result<Option<File>> {
    if !home.is_absolute()
        || home == Path::new("/")
        || path == home
        || !path.starts_with(home)
        || std::fs::canonicalize(home).ok().as_deref() != Some(home)
    {
        return Err(unavailable());
    }
    let mut dir = File::open(home).map_err(|_| unavailable())?;
    let uid = rustix::process::geteuid().as_raw();
    let check = |dir: &File, private: bool| -> Result<()> {
        let m = dir.metadata().map_err(|_| unavailable())?;
        if m.uid() != uid || m.mode() & 0o022 != 0 || (private && m.mode() & 0o777 != 0o700) {
            return Err(unavailable());
        }
        Ok(())
    };
    check(&dir, false)?;
    for part in path
        .strip_prefix(home)
        .map_err(|_| unavailable())?
        .components()
    {
        let Component::Normal(name) = part else {
            return Err(unavailable());
        };
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = match openat(&dir, name, flags, Mode::empty()) {
            Err(rustix::io::Errno::NOENT) if !create => return Ok(None),
            Err(rustix::io::Errno::NOENT) => {
                match rustix::fs::mkdirat(&dir, name, Mode::RWXU) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(_) => return Err(unavailable()),
                }
                openat(&dir, name, flags, Mode::empty())
            }
            other => other,
        }
        .map_err(|_| unavailable())?;
        dir = File::from(fd);
        check(&dir, false)?;
    }
    check(&dir, true)?;
    Ok(Some(dir))
}

#[derive(Clone)]
pub struct KeyringCredentialStore {
    home: PathBuf,
    path: PathBuf,
    #[cfg(test)]
    fail_directory_sync: bool,
    #[cfg(test)]
    portal: Option<zbus::Connection>,
    #[cfg(test)]
    fake: Option<Arc<std::sync::Mutex<Option<Vec<u8>>>>>,
}

impl KeyringCredentialStore {
    pub fn new(path: PathBuf) -> Result<Self> {
        let home = std::env::home_dir().ok_or_else(unavailable)?;
        Ok(Self {
            home,
            path,
            #[cfg(test)]
            fail_directory_sync: false,
            #[cfg(test)]
            portal: None,
            #[cfg(test)]
            fake: None,
        })
    }

    async fn key(&self, first: bool) -> Result<Zeroizing<Vec<u8>>> {
        #[cfg(test)]
        if let Some(provider) = &self.fake {
            return provider
                .lock()
                .unwrap()
                .clone()
                .map(Zeroizing::new)
                .ok_or_else(unavailable);
        }

        use oo7::ashpd::desktop::secret::Secret;
        #[cfg(test)]
        if let Some(bus) = &self.portal {
            return portal_secret(
                Secret::with_connection(bus.clone())
                    .await
                    .map_err(|_| unavailable())?,
            )
            .await;
        }
        if oo7::ashpd::is_sandboxed() || Path::new("/.flatpak-info").exists() {
            return portal_secret(Secret::new().await.map_err(|_| unavailable())?).await;
        }
        let ring = oo7::Keyring::new().await.map_err(|_| unavailable())?;
        if ring.is_locked().await.map_err(|_| unavailable())? {
            return Err(unavailable());
        }
        let attrs = [("application", APPLICATION), ("purpose", "vault-key-v1")];
        let items = ring.search_items(&attrs).await.map_err(|_| unavailable())?;
        match items.as_slice() {
            [item] => {
                let secret = item.secret().await.map_err(|_| unavailable())?;
                if secret.as_bytes().len() != 32 {
                    return Err(unavailable());
                }
                Ok(Zeroizing::new(secret.as_bytes().to_vec()))
            }
            [] if first => {
                let key = Zeroizing::new(random::<32>()?.to_vec());
                ring.create_item("Revolution Drive", &attrs, oo7::Secret::blob(&*key), false)
                    .await
                    .map_err(|_| unavailable())?;
                Ok(key)
            }
            _ => Err(unavailable()),
        }
    }

    async fn transaction<T>(
        &self,
        write: bool,
        action: impl FnOnce(&mut Vault) -> Result<T>,
    ) -> Result<T> {
        let Some(dir) = directory(&self.home, &self.path, write)? else {
            return action(&mut Vault::default());
        };
        // Never wait on a file lock while occupying an executor thread.
        let mut locked = false;
        for _ in 0..200 {
            if dir.try_lock().is_ok() {
                locked = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if !locked {
            return Err(unavailable());
        }
        let input = match openat(
            &dir,
            FILE,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        ) {
            Ok(fd) => Some(File::from(fd)),
            Err(rustix::io::Errno::NOENT) if write => None,
            Err(rustix::io::Errno::NOENT) => return action(&mut Vault::default()),
            _ => return Err(unavailable()),
        };
        let master = tokio::time::timeout(Duration::from_secs(30), self.key(input.is_none()))
            .await
            .map_err(|_| unavailable())??;
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, CONTEXT).extract(&master);
        let mut bytes = Zeroizing::new([0; 32]);
        prk.expand(&[CONTEXT], &AES_256_GCM)
            .and_then(|k| k.fill(&mut *bytes))
            .map_err(|_| unavailable())?;
        let key =
            LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &*bytes).map_err(|_| unavailable())?);
        let mut vault = if let Some(file) = input {
            let meta = file.metadata().map_err(|_| unavailable())?;
            if !meta.is_file()
                || meta.uid() != rustix::process::geteuid().as_raw()
                || meta.nlink() != 1
                || meta.mode() & 0o777 != 0o600
            {
                return Err(unavailable());
            }
            let mut buf = Zeroizing::new(Vec::new());
            file.take(MAX + 1)
                .read_to_end(&mut buf)
                .map_err(|_| unavailable())?;
            if !(28..=MAX as usize).contains(&buf.len()) {
                return Err(unavailable());
            }
            let (nonce, cipher) = buf.split_at_mut(12);
            let plain = key
                .open_in_place(
                    Nonce::try_assume_unique_for_key(nonce).map_err(|_| unavailable())?,
                    Aad::from(CONTEXT),
                    cipher,
                )
                .map_err(|_| unavailable())?;
            serde_json::from_slice(plain).map_err(|_| unavailable())?
        } else {
            Vault::default()
        };
        let result = action(&mut vault)?;
        if write {
            use std::os::fd::AsRawFd;
            let nonce = random::<12>()?;
            let mut body = Zeroizing::new(serde_json::to_vec(&vault).map_err(|_| unavailable())?);
            key.seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(CONTEXT),
                &mut *body,
            )
            .map_err(|_| unavailable())?;
            if body.len() + 12 > MAX as usize {
                return Err(unavailable());
            }
            let pinned = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
            let mut out = tempfile::NamedTempFile::new_in(&pinned).map_err(|_| unavailable())?;
            out.write_all(&nonce)
                .and_then(|()| out.write_all(&body))
                .and_then(|()| out.as_file().sync_all())
                .map_err(|_| unavailable())?;
            out.persist(pinned.join(FILE)).map_err(|_| unavailable())?;
            // Rename is the commit point. Never roll back the account
            // metadata as if this grant were still the old one.
            #[cfg(test)]
            if self.fail_directory_sync {
                return Err(PortError::durability());
            }
            dir.sync_all().map_err(|_| PortError::durability())?;
        }
        Ok(result)
    }

    /// Local disclosure requires a current account and its OAuth client binding.
    pub async fn has_access(&self, a: &AccountId) -> Result<bool> {
        self.transaction(false, |v| {
            Ok(v.accounts
                .get(a.as_str())
                .is_some_and(|r| !r.token.is_empty() && v.profiles.contains_key(&r.profile)))
        })
        .await
    }

    pub async fn profiles(&self) -> Result<Vec<String>> {
        self.transaction(false, |v| Ok(v.profiles.keys().cloned().collect()))
            .await
    }
    pub async fn add_profile(&self, id: String, secret: String) -> Result<String> {
        self.transaction(true, |v| {
            if id.is_empty() || secret.is_empty() {
                return Err(unavailable());
            }
            if let Some((name, _)) = v
                .profiles
                .iter()
                .find(|(_, p)| p.id == id && p.secret == secret)
            {
                return Ok(name.clone());
            }
            let name = format!("{:032x}", u128::from_be_bytes(random()?));
            if v.profiles.contains_key(&name) {
                return Err(unavailable());
            }
            v.profiles.insert(name.clone(), Client { id, secret });
            Ok(name)
        })
        .await
    }
    pub async fn client(&self, profile: &str) -> Result<(String, String)> {
        self.transaction(false, |v| {
            v.profiles
                .get(profile)
                .map(|p| (p.id.clone(), p.secret.clone()))
                .ok_or_else(unavailable)
        })
        .await
    }
    pub async fn remove_profile(&self, profile: &str) -> Result<()> {
        self.transaction(true, |v| {
            if v.accounts.values().any(|a| a.profile == profile) {
                return Err(PortError::new("profile.in_use"));
            }
            v.profiles.remove(profile).ok_or_else(unavailable)?;
            Ok(())
        })
        .await
    }
    async fn update(
        &self,
        account: &AccountId,
        expected: Option<&RefreshToken>,
        token: &RefreshToken,
    ) -> Result<()> {
        self.transaction(true, |v| {
            let profile = token.profile().ok_or_else(unavailable)?;
            if !v.profiles.contains_key(profile) || !account.valid() || token.secret().is_empty() {
                return Err(unavailable());
            }
            if let Some(old) = expected
                && (v.accounts.get(account.as_str()).map(Record::grant).as_ref() != Some(old)
                    || old.profile() != Some(profile))
            {
                return Err(unavailable());
            }
            v.accounts.insert(
                account.to_string(),
                Record {
                    session: match expected {
                        Some(old) => old.session().ok_or_else(unavailable)?,
                        None => random()?,
                    },
                    profile: profile.to_owned(),
                    token: token.secret().into(),
                },
            );
            Ok(())
        })
        .await
    }
}

struct BoundSession(KeyringCredentialStore, AccountId, RefreshToken);
impl Session for BoundSession {
    fn check(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + '_>> {
        Box::pin(async move {
            if self.0.load(&self.1).await?.as_ref() != Some(&self.2) {
                return Err(PortError::revoked());
            }
            Ok(())
        })
    }
}
impl CredentialStore for KeyringCredentialStore {
    async fn store(&self, account: &AccountId, token: &RefreshToken) -> Result<()> {
        self.update(account, None, token).await
    }
    async fn rotate(
        &self,
        account: &AccountId,
        expected: &RefreshToken,
        new: &RefreshToken,
    ) -> Result<()> {
        self.update(account, Some(expected), new).await
    }
    fn bind(&self, account: &AccountId, refresh: &RefreshToken, access: &mut AccessToken) {
        access.bind_session(Arc::new(BoundSession(
            self.clone(),
            account.clone(),
            refresh.clone(),
        )));
    }
    async fn load(&self, account: &AccountId) -> Result<Option<RefreshToken>> {
        self.transaction(false, |v| {
            Ok(v.accounts.get(account.as_str()).map(Record::grant))
        })
        .await
    }
    async fn delete(&self, account: &AccountId) -> Result<()> {
        self.transaction(true, |v| {
            v.accounts.remove(account.as_str());
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (tempfile::TempDir, KeyringCredentialStore) {
        let home = tempfile::tempdir().unwrap();
        let store = KeyringCredentialStore {
            home: home.path().into(),
            path: home.path().join("data/credentials"),
            fail_directory_sync: false,
            #[cfg(test)]
            portal: None,
            fake: Some(Arc::new(std::sync::Mutex::new(Some(
                random::<32>().unwrap().to_vec(),
            )))),
        };
        (home, store)
    }
    fn marker() -> String {
        format!("{:032x}", u128::from_be_bytes(random().unwrap()))
    }
    #[tokio::test]
    async fn directory_sync_failure_reports_the_live_grant_as_committed() {
        let (_home, reopened) = fixture();
        let name = reopened.add_profile(marker(), marker()).await.unwrap();
        let account = AccountId::new("account-A");
        let mut s = reopened.clone();
        s.fail_directory_sync = true;
        for _ in 0..2 {
            let grant = RefreshToken::new(marker()).bind(name.clone());
            assert!(s.store(&account, &grant).await.unwrap_err().is_committed());
            let live = reopened.load(&account).await.unwrap().unwrap();
            assert!(live.secret() == grant.secret());
            assert_eq!(live.profile(), grant.profile());
        }
        assert!(s.delete(&account).await.unwrap_err().is_committed());
        assert!(reopened.load(&account).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn protected_profiles_reopen_lock_and_reject_tampering() {
        let (_home, s) = fixture();
        assert!(s.profiles().await.unwrap().is_empty());
        assert!(!s.path.exists());
        let (id, secret, refresh) = (marker(), marker(), marker());
        let name = s.add_profile(id.clone(), secret.clone()).await.unwrap();
        let account = AccountId::new("account-A");
        let grant = RefreshToken::new(&refresh).bind(name.clone());
        s.store(&account, &grant).await.unwrap();
        let grant = grant.with_session(s.load(&account).await.unwrap().unwrap().session());
        let path = s.path.join(FILE);
        let raw = std::fs::read(&path).unwrap();
        let key = s.fake.as_ref().unwrap().lock().unwrap().take().unwrap();
        for needle in [id.as_bytes(), secret.as_bytes(), refresh.as_bytes(), &key] {
            assert!(!raw.windows(needle.len()).any(|w| w == needle));
        }
        assert_eq!(std::fs::read_dir(&s.path).unwrap().count(), 1);
        assert_eq!(std::fs::metadata(&s.path).unwrap().mode() & 0o777, 0o700);
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let reopened = s.clone();
        assert!(reopened.load(&account).await.is_err());
        assert!(reopened.delete(&account).await.is_err());
        assert_eq!(raw, std::fs::read(&path).unwrap());
        *s.fake.as_ref().unwrap().lock().unwrap() = Some(key);
        assert_eq!(reopened.load(&account).await.unwrap(), Some(grant));
        assert!(reopened.remove_profile(&name).await.is_err());
        let mut corrupt = raw;
        corrupt[15] ^= 1;
        std::fs::write(&path, corrupt).unwrap();
        assert!(s.profiles().await.is_err());
        assert!(s.add_profile(marker(), marker()).await.is_err());
    }
    #[tokio::test]
    async fn queued_sessions_follow_only_the_original_binding() {
        let (_home, s) = fixture();
        let (a, b) = (AccountId::new("a"), AccountId::new("b"));
        let (pa, pb) = (
            s.add_profile(marker(), marker()).await.unwrap(),
            s.add_profile(marker(), marker()).await.unwrap(),
        );
        let ta = RefreshToken::new(marker()).bind(pa.clone());
        let tb = RefreshToken::new(marker()).bind(pb);
        s.store(&a, &ta).await.unwrap();
        s.store(&b, &tb).await.unwrap();

        assert!(s.has_access(&a).await.unwrap());
        let ta = s.load(&a).await.unwrap().unwrap();
        let tb = tb.with_session(s.load(&b).await.unwrap().unwrap().session());
        let mut pending = AccessToken::new(marker());
        s.bind(&a, &ta, &mut pending);
        pending.check().await.unwrap();
        s.clone().delete(&a).await.unwrap();
        assert!(!s.has_access(&a).await.unwrap());
        assert!(s.has_access(&b).await.unwrap());
        assert!(pending.check().await.is_err());
        assert!(s.rotate(&a, &ta, &ta).await.is_err());

        s.store(&a, &ta).await.unwrap();
        assert!(pending.check().await.is_err());
        let current = s.load(&a).await.unwrap().unwrap();
        assert_ne!(ta.session(), current.session());
        let newer = RefreshToken::new(marker())
            .bind(pa.clone())
            .with_session(current.session());
        s.rotate(&a, &current, &newer).await.unwrap();
        assert_eq!(s.load(&a).await.unwrap(), Some(newer));
        assert!(s.rotate(&a, &current, &ta).await.is_err());
        s.delete(&a).await.unwrap();
        s.remove_profile(&pa).await.unwrap();
        assert_eq!(s.load(&b).await.unwrap(), Some(tb));
        assert!(s.load(&a).await.unwrap().is_none());
    }
    #[tokio::test]
    async fn unsafe_paths_fail_closed() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let (home, s) = fixture();
        std::fs::create_dir(home.path().join("data")).unwrap();
        symlink(home.path(), &s.path).unwrap();
        assert!(s.add_profile(marker(), marker()).await.is_err());
        std::fs::remove_file(&s.path).unwrap();
        std::fs::create_dir(&s.path).unwrap();
        std::fs::set_permissions(&s.path, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(s.add_profile(marker(), marker()).await.is_err());
    }
    /// Explicit desktop-only probe. Use a disposable user and a temporary vault.
    #[tokio::test]
    #[ignore = "needs a running Secret Service; run with --ignored"]
    async fn stores_loads_and_deletes_token() {
        let (home, mut s) = fixture();
        s.fake = None;
        let p = s.add_profile(marker(), marker()).await.unwrap();
        let a = AccountId::new(marker());
        let token = RefreshToken::new(marker()).bind(p);
        s.store(&a, &token).await.unwrap();
        let saved = s.load(&a).await.unwrap().unwrap();
        assert_eq!(token.with_session(saved.session()), saved);
        s.delete(&a).await.unwrap();
        assert!(s.load(&a).await.unwrap().is_none());
        drop(home);
    }
}

async fn portal_secret(proxy: oo7::ashpd::desktop::secret::Secret) -> Result<Zeroizing<Vec<u8>>> {
    use tokio::{io::AsyncReadExt, net::UnixStream};
    let (read, write) = UnixStream::pair().map_err(|_| unavailable())?;
    proxy
        .retrieve(&write, Default::default())
        .await
        .map_err(|_| unavailable())?
        .response()
        .map_err(|_| unavailable())?;
    drop(write);
    let mut bytes = Zeroizing::new(Vec::new());
    read.take(4097)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| unavailable())?;
    if !(32..=4096).contains(&bytes.len()) {
        return Err(unavailable());
    }
    Ok(bytes)
}
#[cfg(test)]
mod portal_tests {
    use super::*;
    use std::{
        collections::HashMap,
        io::BufRead,
        process::{Child, Command, Stdio},
        sync::atomic::{AtomicBool, Ordering},
    };
    use zbus::{
        connection::Builder,
        zvariant::{OwnedFd, OwnedObjectPath, OwnedValue},
    };
    struct Bus(Child);
    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    struct Portal {
        key: [u8; 32],
        locked: Arc<AtomicBool>,
    }
    #[zbus::interface(name = "org.freedesktop.portal.Secret")]
    impl Portal {
        #[zbus(property, name = "version")]
        fn version(&self) -> u32 {
            1
        }
        async fn retrieve_secret(
            &self,
            fd: OwnedFd,
            options: HashMap<String, OwnedValue>,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(connection)] bus: &zbus::Connection,
        ) -> OwnedObjectPath {
            let token = <&str>::try_from(&options["handle_token"]).unwrap();
            let sender = header
                .sender()
                .unwrap()
                .as_str()
                .trim_start_matches(':')
                .replace('.', "_");
            let path = OwnedObjectPath::try_from(format!(
                "/org/freedesktop/portal/desktop/request/{sender}/{token}"
            ))
            .unwrap();
            let out: std::os::fd::OwnedFd = fd.into();
            File::from(out).write_all(&self.key).unwrap();
            // Even if a faulty provider returns bytes, a denied request cannot unlock.
            let status = if self.locked.load(Ordering::SeqCst) {
                2u32
            } else {
                0
            };
            bus.emit_signal(
                None::<&str>,
                path.as_str(),
                "org.freedesktop.portal.Request",
                "Response",
                &(status, HashMap::<String, OwnedValue>::new()),
            )
            .await
            .unwrap();
            path
        }
    }
    #[tokio::test]
    async fn private_secret_portal_handles_lock_and_reopen() {
        let mut bus = Bus(Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap());
        let mut address = String::new();
        std::io::BufReader::new(bus.0.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        let locked = Arc::new(AtomicBool::new(false));
        let portal = Portal {
            key: random().unwrap(),
            locked: locked.clone(),
        };
        let _service = Builder::address(address.trim())
            .unwrap()
            .name("org.freedesktop.portal.Desktop")
            .unwrap()
            .serve_at("/org/freedesktop/portal/desktop", portal)
            .unwrap()
            .build()
            .await
            .unwrap();
        let home = tempfile::tempdir().unwrap();
        let s = KeyringCredentialStore {
            home: home.path().into(),
            path: home.path().join("data/credentials"),
            fake: None,
            fail_directory_sync: false,
            portal: Some(
                Builder::address(address.trim())
                    .unwrap()
                    .build()
                    .await
                    .unwrap(),
            ),
        };
        let marker = format!("{:032x}", u128::from_be_bytes(random().unwrap()));
        let name = s.add_profile(marker.clone(), marker.clone()).await.unwrap();
        locked.store(true, Ordering::SeqCst);
        assert!(s.profiles().await.unwrap_err().is_locked());
        locked.store(false, Ordering::SeqCst);
        assert_eq!(s.clone().profiles().await.unwrap(), vec![name]);
    }
}
