use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use md5::{Digest, Md5};

use revolution_drive_domain::{
    Account, AccountId, Capabilities, Drive, DriveItem, DriveItemId, DriveKind, Email, ItemKind,
    Settings, StorageQuota, TrashedItem,
};

use crate::ports::{
    AccessGrant, AccessToken, AccountRepository, Authenticator, AuthorizedTokens, BlockCache,
    BlockKey, ChangedItems, Changes, CredentialStore, DirEntry, DriveAccountInfo, DriveIndex,
    DriveService, FileReader, FileWriter, IndexStatus, ItemChange, LocalFileSystem, LocalMetadata,
    PendingAuthorization, PortError, RefreshToken, SettingsRepository, StagedFile, StagingArea,
    SyncStateStore, SyncedItem, UploadTarget,
};

#[derive(Default)]
pub struct InMemoryAccounts {
    accounts: Mutex<Vec<Account>>,
    revision: Arc<AtomicU64>,
    pub before_change: Option<Box<dyn Fn() + Send + Sync>>,
}

impl InMemoryAccounts {
    pub fn with(accounts: impl IntoIterator<Item = Account>) -> Self {
        Self {
            accounts: Mutex::new(accounts.into_iter().collect()),
            ..Default::default()
        }
    }
}

impl AccountRepository for InMemoryAccounts {
    fn begin_change(&self) -> Result<Option<std::fs::File>, PortError> {
        if let Some(probe) = &self.before_change {
            probe();
        }
        Ok(None)
    }
    fn revision(&self) -> Result<crate::ports::AccountRevision, PortError> {
        let counter = self.revision.clone();
        let value = counter.load(Ordering::SeqCst);
        Ok(Arc::new(move || counter.load(Ordering::SeqCst) == value))
    }
    fn list(&self) -> Result<Vec<Account>, PortError> {
        Ok(self.accounts.lock().unwrap().clone())
    }

    fn find_by_email(&self, email: &Email) -> Result<Option<Account>, PortError> {
        Ok(self
            .accounts
            .lock()
            .unwrap()
            .iter()
            .find(|a| &a.email == email)
            .cloned())
    }

    fn save(&self, account: &Account) -> Result<(), PortError> {
        self.revision.fetch_add(1, Ordering::SeqCst);
        let mut accounts = self.accounts.lock().unwrap();
        match accounts.iter_mut().find(|a| a.id == account.id) {
            Some(existing) => *existing = account.clone(),
            None => accounts.push(account.clone()),
        }
        Ok(())
    }

    fn remove(&self, id: &AccountId) -> Result<(), PortError> {
        self.revision.fetch_add(1, Ordering::SeqCst);
        self.accounts.lock().unwrap().retain(|a| &a.id != id);
        Ok(())
    }
}

pub struct InMemorySettings(Mutex<Settings>);

impl Default for InMemorySettings {
    fn default() -> Self {
        Self(Mutex::new(Settings {
            sync_root: "/home/ana/GoogleDrive".into(),
            my_drive_folder: "My Drive".into(),
            shared_drives_folder: "Shared drives".into(),
            poll_interval_secs: Settings::DEFAULT_POLL_INTERVAL_SECS,
            notifications: true,
            temporary: Default::default(),
            streamed: std::collections::BTreeSet::new(),
            offline: BTreeMap::new(),
            cache_limit: Settings::DEFAULT_CACHE_LIMIT,
            selections: BTreeMap::new(),
        }))
    }
}

impl InMemorySettings {
    pub fn update(&self, change: impl FnOnce(&mut Settings)) {
        change(&mut self.0.lock().unwrap());
    }
}

impl SettingsRepository for InMemorySettings {
    fn load(&self) -> Result<Settings, PortError> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn save(&self, settings: &Settings) -> Result<(), PortError> {
        *self.0.lock().unwrap() = settings.clone();
        Ok(())
    }
}

#[derive(Default)]
pub struct InMemoryCredentials(Mutex<HashMap<AccountId, RefreshToken>>);

impl InMemoryCredentials {
    pub fn with_token(id: &str, token: &str) -> Self {
        Self(Mutex::new(HashMap::from([(
            AccountId::new(id),
            RefreshToken::new(token),
        )])))
    }

    pub fn token(&self, id: &str) -> Option<RefreshToken> {
        self.0.lock().unwrap().get(&AccountId::new(id)).cloned()
    }

    pub fn is_empty(&self) -> bool {
        self.0.lock().unwrap().is_empty()
    }
}

impl CredentialStore for InMemoryCredentials {
    async fn store(&self, account: &AccountId, token: &RefreshToken) -> Result<(), PortError> {
        self.0
            .lock()
            .unwrap()
            .insert(account.clone(), token.clone());
        Ok(())
    }

    async fn load(&self, account: &AccountId) -> Result<Option<RefreshToken>, PortError> {
        Ok(self.0.lock().unwrap().get(account).cloned())
    }

    async fn delete(&self, account: &AccountId) -> Result<(), PortError> {
        self.0.lock().unwrap().remove(account);
        Ok(())
    }
}

/// Signs in immediately, always with the same tokens. Counts refreshes.
#[derive(Default)]
pub struct FakeAuth {
    refreshes: AtomicUsize,
    grant: Option<String>,
    pub session: Option<Arc<dyn crate::ports::Session>>,
}

pub struct FakePending;

impl FakeAuth {
    pub const URL: &str = "https://accounts.example/sign-in";
    pub const REFRESH_TOKEN: &str = "refresh";
    pub const ACCESS_TOKEN: &str = "access";

    pub fn scoped(id: &str) -> Self {
        Self {
            grant: Some(format!("fixture-{id}")),
            ..Self::default()
        }
    }
    pub fn refresh_count(&self) -> usize {
        self.refreshes.load(Ordering::Relaxed)
    }
}

impl PendingAuthorization for FakePending {
    fn url(&self) -> &str {
        FakeAuth::URL
    }
}

impl Authenticator for FakeAuth {
    type Pending = FakePending;

    async fn start(&self) -> Result<FakePending, PortError> {
        Ok(FakePending)
    }

    async fn finish(&self, _: FakePending) -> Result<AuthorizedTokens, PortError> {
        Ok(AuthorizedTokens {
            access: AccessToken::new(Self::ACCESS_TOKEN),
            refresh: RefreshToken::new(Self::REFRESH_TOKEN),
        })
    }

    async fn refresh(&self, token: &RefreshToken) -> Result<AccessGrant, PortError> {
        self.refreshes.fetch_add(1, Ordering::Relaxed);
        if token.secret() == Self::REFRESH_TOKEN {
            let mut token = AccessToken::new(self.grant.as_deref().unwrap_or(Self::ACCESS_TOKEN));
            if let Some(session) = &self.session {
                token.bind_session(session.clone());
            }
            Ok(AccessGrant {
                rotated: None,
                token,
                expires_in: Duration::from_secs(3600),
            })
        } else {
            Err(PortError::new("unknown refresh token"))
        }
    }
}

/// A Drive with one account, a My Drive with root id `root`, and items added
/// with the `with_*` builders. Only accepts [`FakeAuth::ACCESS_TOKEN`].
pub struct FakeDrive {
    pub metadata_barrier: Option<Arc<tokio::sync::Barrier>>,
    account: Account,
    inner: Arc<Mutex<DriveState>>,
    scoped: bool,
    pub recovery_reads: Mutex<Vec<(String, DriveItemId)>>,
    pub root_lists: Arc<AtomicUsize>,
    pub item_calls: Arc<AtomicUsize>,
    pub download_calls: Arc<AtomicUsize>,
    pub before_sub_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub before_move_send: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub after_download_chunk: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub root_gets: Arc<AtomicUsize>,
    pub fresh_reads: Arc<AtomicUsize>,
    pub generation_stalled: tokio::sync::Notify,
    pub stall_generation: std::sync::atomic::AtomicBool,
    pub generation_error: Mutex<Option<&'static str>>,
    pub generated_prefix: String,
    pub id_batches: Arc<Mutex<Vec<usize>>>,
    pub changes_calls: AtomicUsize,
    pub recovery_version: AtomicUsize,
    pub bump_before_session: std::sync::atomic::AtomicBool,
    pub bump_after_chunk: std::sync::atomic::AtomicBool,
    pub uploaded_parent_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub first_parent_after_ids: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub final_parent_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub after_patch_proof: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    proof_read: std::sync::atomic::AtomicBool,
    pub rename_on_base: std::sync::atomic::AtomicBool,
    pub before_recovery: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub during_ids: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub retry_folder: std::sync::atomic::AtomicBool,
    pub child_permissions: AtomicUsize,
    pub deny_children: std::sync::atomic::AtomicBool,
    pub before_session: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub after_folder: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub after_chunk: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub sent_parts: Arc<AtomicUsize>,
    pub throttle_folder_receipt: std::sync::atomic::AtomicBool,
    pub parent_status: AtomicUsize,
    pub throttle_item: std::sync::atomic::AtomicBool,
    pub on_throttled_get: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    pub throttled_reads: std::sync::Arc<AtomicUsize>,
    /// Calls to `children`, to check which listings ask Drive.
    pub children_calls: Arc<AtomicUsize>,
    /// Calls to `download_range`, to check what reads actually fetch.
    pub range_calls: Arc<AtomicUsize>,
    /// Makes every upload fail, as when offline.
    pub malformed_batch: std::sync::atomic::AtomicBool,
    pub repeat_reserved_id: std::sync::atomic::AtomicBool,
    pub refuse_folder: std::sync::atomic::AtomicBool,
    pub race_conflict: std::sync::atomic::AtomicBool,
    pub create_ids: Mutex<Vec<DriveItemId>>,
    pub fail_uploads: std::sync::atomic::AtomicBool,
    pub subtree_race: std::sync::atomic::AtomicUsize,
    pub move_reply: Option<Arc<tokio::sync::Barrier>>,
    pub yield_move: std::sync::atomic::AtomicBool,
    pub divergent_move: AtomicUsize,
    pub divergent_upload: AtomicUsize,
    pub alternate_inventory: AtomicUsize,
    pub trash_listing: AtomicUsize,
    pub divergent_restore: std::sync::atomic::AtomicBool,
    pub yield_item: std::sync::atomic::AtomicBool,
    pub change_before_session: std::sync::atomic::AtomicBool,
    pub rename_sample_on_get: std::sync::atomic::AtomicBool,
    pub trash_sample_on_get: std::sync::atomic::AtomicBool,
    pub move_parent_on_listing: std::sync::atomic::AtomicBool,
    pub change_before_write: std::sync::atomic::AtomicBool,
    pub lose_response: std::sync::atomic::AtomicBool,
    /// Uploads that reached Drive.
    pub uploads: AtomicUsize,
    /// Makes uploads also pause before reading the content, as a resumable
    /// upload first waits for Drive to open its session.
    pub slow_sessions: std::sync::atomic::AtomicBool,
    /// Extra pauses the next upload makes once its content is read, as when
    /// Drive is slow to answer it.
    pub next_upload_lag: AtomicUsize,
}

type Mutation = (String, &'static str, String);

#[derive(Default)]
struct DriveState {
    personal_root: Option<DriveItemId>,
    mutations: Vec<Mutation>,
    patches: BTreeMap<DriveItemId, (crate::ports::PatchProof, DriveItem)>,
    items: BTreeMap<DriveItemId, DriveItem>,
    contents: BTreeMap<DriveItemId, Vec<u8>>,
    /// Folders whose listing fails, to simulate API errors.
    failing: HashSet<DriveItemId>,
    /// File whose download returns content that does not match its MD5.
    corrupt: Option<DriveItemId>,
    clock: u64,
    /// Bumped by every change, like Drive's change feed position.
    version: u64,
    next_id: u64,

    trashed: Vec<DriveItemId>,
    /// Trashed items, by the item the user trashed: everything hidden with it.
    bin: BTreeMap<DriveItemId, (SystemTime, Vec<DriveItem>)>,
    /// Shared drives: (root id, name).
    shared_drives: Vec<(DriveItemId, String)>,
    /// A shared drive was added since the change feed was last read.
    drives_changed: bool,
}

impl DriveState {
    fn tick(&mut self) -> SystemTime {
        self.clock += 1;
        self.version += 1;
        SystemTime::UNIX_EPOCH + Duration::from_secs(self.clock)
    }

    fn item_mut(&mut self, id: &str) -> &mut DriveItem {
        self.patches.remove(&DriveItemId::new(id));
        self.version += 1;
        self.items
            .get_mut(&DriveItemId::new(id))
            .expect("no such item")
    }

    fn new_id(&mut self) -> DriveItemId {
        self.next_id += 1;
        DriveItemId::new(format!("new-{}", self.next_id))
    }

    /// Hides an item and everything inside it, as the trash does, and keeps
    /// them in the bin.
    fn hide(&mut self, id: &DriveItemId) {
        let mut hidden = Vec::new();
        self.collect(id, &mut hidden);
        let at = self.tick();
        self.bin.insert(id.clone(), (at, hidden));
    }

    fn collect(&mut self, id: &DriveItemId, hidden: &mut Vec<DriveItem>) {
        let children: Vec<DriveItemId> = self
            .items
            .values()
            .filter(|i| i.parents.contains(id))
            .map(|i| i.id.clone())
            .collect();
        for child in children {
            self.collect(&child, hidden);
        }
        hidden.extend(self.items.remove(id));
    }
}

pub fn md5_hex(content: &[u8]) -> String {
    Md5::digest(content)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn file_kind(content: &[u8]) -> ItemKind {
    ItemKind::File {
        size: content.len() as u64,
        md5: Some(md5_hex(content)),
    }
}

impl FakeDrive {
    pub const QUOTA: StorageQuota = StorageQuota {
        usage: 5,
        limit: Some(15),
    };

    pub fn new(account: Account) -> Self {
        let root = DriveItem {
            id: DriveItemId::new("root"),
            name: "My Drive".into(),
            kind: ItemKind::Folder,
            modified: SystemTime::UNIX_EPOCH,
            parents: vec![],
            capabilities: Capabilities::default(),
        };
        let mut state = DriveState::default();
        state.items.insert(root.id.clone(), root);
        Self {
            account,
            inner: Arc::new(Mutex::new(state)),
            metadata_barrier: None,
            scoped: false,
            recovery_reads: Default::default(),
            root_lists: Default::default(),
            item_calls: Default::default(),
            download_calls: Default::default(),
            before_sub_read: Default::default(),
            before_move_send: Default::default(),
            after_download_chunk: Default::default(),
            root_gets: Default::default(),
            fresh_reads: Default::default(),
            generation_stalled: Default::default(),
            stall_generation: Default::default(),
            generation_error: Default::default(),
            generated_prefix: String::new(),
            id_batches: Default::default(),
            changes_calls: AtomicUsize::new(0),
            recovery_version: Default::default(),
            bump_before_session: Default::default(),
            bump_after_chunk: Default::default(),
            uploaded_parent_read: Default::default(),
            first_parent_after_ids: Default::default(),
            final_parent_read: Default::default(),
            after_patch_proof: Default::default(),
            proof_read: Default::default(),
            rename_on_base: Default::default(),
            before_recovery: Default::default(),
            during_ids: Default::default(),
            retry_folder: Default::default(),
            child_permissions: Default::default(),
            deny_children: Default::default(),
            before_session: Default::default(),
            after_folder: Mutex::new(None),
            after_chunk: Default::default(),
            sent_parts: Default::default(),
            throttle_folder_receipt: Default::default(),
            parent_status: Default::default(),
            throttle_item: Default::default(),
            on_throttled_get: Mutex::new(None),
            throttled_reads: Default::default(),
            children_calls: Default::default(),
            range_calls: Default::default(),
            malformed_batch: Default::default(),
            repeat_reserved_id: Default::default(),
            refuse_folder: Default::default(),
            race_conflict: Default::default(),
            create_ids: Default::default(),
            fail_uploads: std::sync::atomic::AtomicBool::new(false),
            subtree_race: std::sync::atomic::AtomicUsize::new(0),
            move_reply: None,
            yield_move: std::sync::atomic::AtomicBool::new(false),
            divergent_move: AtomicUsize::new(0),
            divergent_upload: AtomicUsize::new(0),
            alternate_inventory: AtomicUsize::new(0),
            trash_listing: AtomicUsize::new(0),
            divergent_restore: std::sync::atomic::AtomicBool::new(false),
            yield_item: std::sync::atomic::AtomicBool::new(false),
            change_before_session: std::sync::atomic::AtomicBool::new(false),
            rename_sample_on_get: std::sync::atomic::AtomicBool::new(false),
            trash_sample_on_get: std::sync::atomic::AtomicBool::new(false),
            move_parent_on_listing: std::sync::atomic::AtomicBool::new(false),
            change_before_write: std::sync::atomic::AtomicBool::new(false),
            lose_response: std::sync::atomic::AtomicBool::new(false),
            uploads: AtomicUsize::new(0),
            slow_sessions: std::sync::atomic::AtomicBool::new(false),
            next_upload_lag: AtomicUsize::new(0),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, DriveState> {
        self.inner.lock().unwrap()
    }

    pub fn with_item(self, parent: &str, id: &str, name: &str, kind: ItemKind) -> Self {
        {
            let mut state = self.state();
            let modified = state.tick();
            let item = DriveItem {
                id: DriveItemId::new(id),
                name: name.into(),
                kind,
                modified,
                parents: vec![DriveItemId::new(parent)],
                capabilities: Capabilities::default(),
            };
            state.items.insert(item.id.clone(), item);
        }
        self
    }

    pub fn set_personal_root(&self, canonical: &str) {
        let mut state = self.state();
        let alias = DriveItemId::new("root");
        let mut root = state.items.remove(&alias).unwrap();
        root.id = DriveItemId::new(canonical);
        for item in state.items.values_mut() {
            for parent in &mut item.parents {
                if parent == &alias {
                    *parent = root.id.clone()
                }
            }
        }
        state.personal_root = Some(root.id.clone());
        state.items.insert(root.id.clone(), root);
    }

    pub fn with_folder(self, parent: &str, id: &str, name: &str) -> Self {
        self.with_item(parent, id, name, ItemKind::Folder)
    }

    pub fn with_file(self, parent: &str, id: &str, name: &str) -> Self {
        self.with_content(parent, id, name, name)
    }

    pub fn with_content(self, parent: &str, id: &str, name: &str, content: &str) -> Self {
        let drive = self.with_item(parent, id, name, file_kind(content.as_bytes()));
        drive
            .state()
            .contents
            .insert(DriveItemId::new(id), content.as_bytes().to_vec());
        drive
    }

    /// Change only the listed kind, keeping the provider timestamp.
    pub fn set_kind(&self, id: &str, kind: ItemKind) {
        self.state().item_mut(id).kind = kind;
    }

    pub fn hide_content(&self, id: &str) {
        self.set_kind(id, ItemKind::NotDownloadable);
    }

    pub fn set_content(&self, id: &str, content: &str) {
        let mut state = self.state();
        let modified = state.tick();
        let item = state.item_mut(id);
        item.kind = file_kind(content.as_bytes());
        item.modified = modified;
        let id = item.id.clone();
        state.contents.insert(id, content.as_bytes().to_vec());
    }

    /// Synthetic provider response with an absent or empty checksum.
    pub fn undigested(&self, id: &str, bytes: &str, dated: bool, empty: bool) {
        let mut state = self.state();
        let item = state.item_mut(id);
        item.kind = ItemKind::File {
            size: bytes.len() as u64,
            md5: empty.then(String::new),
        };
        item.modified = SystemTime::UNIX_EPOCH + Duration::from_secs(if dated { 60 } else { 0 });
        state
            .contents
            .insert(DriveItemId::new(id), bytes.as_bytes().to_vec());
    }

    /// Inject an inconsistent listing without changing the provider revision.
    pub fn observed_coordinates(&self, id: &str, name: &str, parents: &[&str]) {
        let mut state = self.state();
        state.version += 1;
        let item = state.items.get_mut(&DriveItemId::new(id)).unwrap();
        item.name = name.to_owned();
        item.parents = parents.iter().map(|name| DriveItemId::new(*name)).collect();
    }
    pub fn rename(&self, id: &str, name: &str) {
        self.state().item_mut(id).name = name.into();
    }

    pub fn move_to(&self, id: &str, parent: &str) {
        self.set_parents(id, &[parent]);
    }

    pub fn declare_size(&self, id: &str, value: u64) {
        if let ItemKind::File { size, .. } = &mut self.state().item_mut(id).kind {
            *size = value;
        } else {
            panic!("expected a file")
        }
    }

    pub fn set_parents(&self, id: &str, parents: &[&str]) {
        let name = {
            let mut state = self.state();
            let key = DriveItemId::new(id);
            state.patches.remove(&key);
            state.items[&key].name.clone()
        };
        self.observed_coordinates(id, &name, parents);
    }

    pub fn remove(&self, id: &str) {
        let mut state = self.state();
        state.version += 1;
        state.hide(&DriveItemId::new(id));
    }

    pub fn set_capabilities(&self, id: &str, capabilities: Capabilities) {
        self.state().item_mut(id).capabilities = capabilities;
    }

    /// Adds a shared drive (its root folder is not an item, as in Drive).
    pub fn add_shared_drive(&self, id: &str, name: &str) {
        let mut state = self.state();
        state.version += 1;
        state.drives_changed = true;
        state
            .shared_drives
            .push((DriveItemId::new(id), name.into()));
    }

    pub fn resume_listing(&self, folder: &str) {
        self.state().failing.remove(&DriveItemId::new(folder));
    }
    pub fn fail_listing(&self, folder: &str) {
        self.state().failing.insert(DriveItemId::new(folder));
    }

    pub fn corrupt_download(&self, id: &str) {
        self.state().corrupt = Some(DriveItemId::new(id));
    }

    pub fn content(&self, id: &str) -> Option<String> {
        let state = self.state();
        let bytes = state.contents.get(&DriveItemId::new(id))?;
        Some(String::from_utf8(bytes.clone()).unwrap())
    }

    /// The item named `name` directly inside `parent`, if any.
    pub fn find(&self, parent: &str, name: &str) -> Option<DriveItem> {
        let parent = DriveItemId::new(parent);
        self.state()
            .items
            .values()
            .find(|i| i.parents.contains(&parent) && i.name == name)
            .cloned()
    }

    pub fn has(&self, id: &str) -> bool {
        self.state().items.contains_key(&DriveItemId::new(id))
    }

    /// Independent grant and request controls over the same simulated Drive.
    pub fn reconnect(&self) -> Self {
        let mut next = Self::new(self.account.clone());
        next.inner = self.inner.clone();
        next.scoped = self.scoped;
        next.recovery_version.store(
            self.recovery_version.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        next
    }
    pub fn mutation_log(&self) -> impl Fn() -> Vec<Mutation> + use<> {
        let state = self.reconnect().inner;
        move || state.lock().unwrap().mutations.clone()
    }
    pub fn requests(&self) -> Vec<(String, &'static str, String)> {
        self.state().mutations.clone()
    }
    pub fn raw(&self, id: &str) -> Vec<u8> {
        self.state().contents[&DriveItemId::new(id)].clone()
    }
    fn record(&self, op: &'static str, id: &DriveItemId) {
        self.state()
            .mutations
            .push((self.account.id.as_str().to_owned(), op, id.to_string()));
    }
    pub fn trashed(&self) -> Vec<String> {
        self.state()
            .trashed
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    pub fn with_account_guard(mut self) -> Self {
        self.scoped = true;
        self
    }
    fn check(&self, token: &AccessToken) -> Result<(), PortError> {
        if self.scoped {
            assert!(
                token.secret() == format!("fixture-{}", self.account.id.as_str()),
                "foreign account grant"
            );
            return Ok(());
        }
        if token.secret() == FakeAuth::ACCESS_TOKEN {
            Ok(())
        } else {
            Err(PortError::new("invalid access token"))
        }
    }

    fn snapshot(&self, token: &AccessToken, id: &DriveItemId) -> Result<DriveItem, PortError> {
        self.get(id).or_else(|err| {
            let state = self.state();
            if state
                .bin
                .values()
                .any(|(_, hidden)| hidden.iter().any(|item| &item.id == id))
            {
                token.check_trashed_item(id.as_str())?;
            }
            if state
                .personal_root
                .as_ref()
                .map_or(id.as_str() == "root", |root| root == id)
                || state.shared_drives.iter().any(|(root, _)| root == id)
            {
                return Ok(DriveItem {
                    id: id.clone(),
                    name: "Drive".into(),
                    kind: ItemKind::Folder,
                    modified: std::time::UNIX_EPOCH,
                    parents: vec![],
                    capabilities: Capabilities::default(),
                });
            }
            Err(err)
        })
    }
    fn get(&self, id: &DriveItemId) -> Result<DriveItem, PortError> {
        self.state()
            .items
            .get(id)
            .cloned()
            .ok_or_else(|| PortError::new(format!("no item {id}")))
    }
}

impl DriveService for FakeDrive {
    async fn account_info(&self, token: &AccessToken) -> Result<DriveAccountInfo, PortError> {
        self.check(token)?;
        if let Some(barrier) = &self.metadata_barrier {
            barrier.wait().await;
            barrier.wait().await;
        }
        Ok(DriveAccountInfo {
            account: self.account.clone(),
            quota: Self::QUOTA,
        })
    }

    async fn drive_root(&self, token: &AccessToken, id: &DriveItemId) -> Result<Drive, PortError> {
        self.check(token)?;
        self.root_gets.fetch_add(1, Ordering::Relaxed);
        let state = self.state();
        let my = state
            .personal_root
            .clone()
            .unwrap_or_else(|| DriveItemId::new("root"));
        let mut matches = state.shared_drives.iter().filter(|(root, _)| root == id);
        let shared = matches.next();
        let kind = match (id == &my, shared, matches.next()) {
            (true, None, None) => DriveKind::MyDrive,
            (false, Some((_, name)), None) => DriveKind::Shared { name: name.clone() },
            _ => return Err(PortError::isolation()),
        };
        Ok(Drive {
            root: id.clone(),
            kind,
        })
    }
    async fn drives(&self, token: &AccessToken) -> Result<Vec<Drive>, PortError> {
        self.root_lists.fetch_add(1, Ordering::Relaxed);
        self.check(token)?;
        let mut drives = vec![Drive {
            root: self
                .state()
                .personal_root
                .clone()
                .unwrap_or_else(|| DriveItemId::new("root")),
            kind: DriveKind::MyDrive,
        }];
        drives.extend(self.state().shared_drives.iter().map(|(root, name)| Drive {
            root: root.clone(),
            kind: DriveKind::Shared { name: name.clone() },
        }));
        Ok(drives)
    }

    async fn children(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> Result<Vec<DriveItem>, PortError> {
        self.check(token)?;
        self.children_calls.fetch_add(1, Ordering::Relaxed);
        let children = {
            let state = self.state();
            if state.failing.contains(folder) {
                return Err(PortError::new("listing failed"));
            }
            state
                .items
                .values()
                .filter(|item| item.parents.contains(folder))
                .cloned()
                .collect()
        };
        if folder.as_str() == "deep" {
            match self.subtree_race.swap(0, Ordering::Relaxed) {
                1 => self.set_content("leaf", "new remote edit"),
                2 => self.remove("leaf"),
                3 => {
                    self.state().failing.insert(folder.clone());
                }
                4 => self.move_to("leaf", "deep"),
                5 => self.subtree_race.store(6, Ordering::Relaxed),
                6 => return Err(PortError::new("one incomplete listing")),
                7 => self.subtree_race.store(1, Ordering::Relaxed),
                _ => {}
            }
        }
        // Drive answers a moment later: what changed meanwhile is not in it.
        tokio::task::yield_now().await;
        Ok(children)
    }

    async fn update_base(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        root: &Drive,
    ) -> Result<(DriveItem, u64), PortError> {
        if self.rename_on_base.swap(false, Ordering::Relaxed) {
            self.rename(id.as_str(), "free.txt");
        }
        let (item, v) = self.recovery_item(token, id, root).await?;
        Ok((item, v.unwrap_or_else(|| self.state().version.max(1))))
    }
    async fn verified_patch(
        &self,
        token: &AccessToken,
        proof: &crate::ports::PatchProof,
        item: &DriveItem,
        sha256: &str,
    ) -> Result<bool, PortError> {
        if sha256.len() != 64 {
            return Ok(false);
        }
        let [parent] = item.parents.as_slice() else {
            return Ok(false);
        };
        // Exact simulator receipt including the independent mutation sequence.
        let state = self.state();
        self.check(token)?;
        let valid = state
            .patches
            .get(&item.id)
            .is_some_and(|(saved, accepted)| {
                saved == proof
                    && item == accepted
                    && state.items.get(&item.id) == Some(item)
                    && state.items.contains_key(parent)
            });
        drop(state);
        if let Some(hook) = self.after_patch_proof.lock().unwrap().take() {
            hook();
        }
        self.proof_read.store(true, Ordering::Relaxed);
        Ok(valid)
    }
    async fn fresh_children(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> Result<Vec<DriveItem>, PortError> {
        self.fresh_reads.fetch_add(1, Ordering::Relaxed);
        if folder.as_str() == "deep" && self.move_parent_on_listing.swap(false, Ordering::Relaxed) {
            self.move_to("sub", "root");
        }
        self.children(token, folder).await
    }
    async fn recovery_item(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        _root: &Drive,
    ) -> Result<(DriveItem, Option<u64>), PortError> {
        self.recovery_reads
            .lock()
            .unwrap()
            .push((self.account.id.as_str().to_owned(), id.clone()));
        let current = self.item(token, id).await?;
        if let Some(hook) = self.before_recovery.lock().unwrap().take() {
            hook()
        }
        self.proof_read.store(true, Ordering::Relaxed);
        let revision = self.recovery_version.load(Ordering::Relaxed) as u64;
        Ok((current, (revision != 0).then_some(revision)))
    }

    async fn item(&self, token: &AccessToken, id: &DriveItemId) -> Result<DriveItem, PortError> {
        self.item_calls.fetch_add(1, Ordering::Relaxed);
        self.check(token)?;
        if id.as_str() == "sub"
            && let Some(hook) = self.before_sub_read.lock().unwrap().take()
        {
            hook();
        }
        if id.as_str() == "docs"
            && !self.id_batches.lock().unwrap().is_empty()
            && let Some(hook) = self.first_parent_after_ids.lock().unwrap().take()
        {
            hook();
        }
        if id.as_str() == "docs"
            && self.proof_read.swap(false, Ordering::Relaxed)
            && let Some(hook) = self.final_parent_read.lock().unwrap().take()
        {
            hook();
        }
        let status = self.parent_status.load(Ordering::Relaxed);
        if id.as_str() == "docs" && matches!(status, 403 | 404) {
            self.throttled_reads.fetch_add(1, Ordering::Relaxed);
            return Err(PortError::new(crate::ports::UploadFailure {
                before_send: false,
                rejected: false,
                permanent: status == 403,
                delay: 0,
            }));
        }
        if self.throttle_folder_receipt.load(Ordering::Relaxed)
            && self.get(id).is_ok_and(|i| i.name == "paused-folder")
            && self.throttle_folder_receipt.swap(false, Ordering::Relaxed)
        {
            return Err(PortError::new(crate::ports::UploadFailure {
                delay: 120,
                before_send: true,
                rejected: true,
                permanent: false,
            }));
        }
        if id.as_str() == "sample" && self.throttle_item.load(Ordering::Relaxed) {
            self.throttled_reads.fetch_add(1, Ordering::Relaxed);
            if let Some(record) = self.on_throttled_get.lock().unwrap().take() {
                record();
            }
            return Err(PortError::new(crate::ports::UploadFailure {
                before_send: false,
                rejected: false,
                permanent: false,
                delay: 120,
            }));
        }
        if id.as_str() == "sample" && self.trash_sample_on_get.swap(false, Ordering::Relaxed) {
            self.remove("sample");
        }
        if id.as_str() == "sample" && self.rename_sample_on_get.swap(false, Ordering::Relaxed) {
            self.rename("sample", "sample.pdf");
        }
        if id.as_str() == "sample" && self.change_before_write.swap(false, Ordering::Relaxed) {
            self.set_content("sample", "concurrent edit")
        }
        let reply = self.snapshot(token, id).and_then(|item| {
            token.check_mirror_item(&item)?;
            Ok(item)
        });
        if self.yield_item.swap(false, Ordering::Relaxed) {
            tokio::task::yield_now().await;
        }
        if let Some(barrier) = &self.metadata_barrier {
            barrier.wait().await;
            barrier.wait().await;
        }
        reply
    }

    async fn changes_since(
        &self,
        token: &AccessToken,
        cursor: Option<&str>,
    ) -> Result<Changes, PortError> {
        self.check(token)?;
        self.changes_calls.fetch_add(1, Ordering::Relaxed);
        let current = self.state().version.to_string();
        Ok(Changes {
            any: cursor != Some(current.as_str()),
            cursor: current,
        })
    }

    /// Every item as changed, and everything trashed as removed, unless
    /// nothing changed since `cursor`: more than Drive reports, which is
    /// harmless since applying a change twice changes nothing.
    async fn changed_items(
        &self,
        token: &AccessToken,
        cursor: &str,
    ) -> Result<ChangedItems, PortError> {
        self.check(token)?;
        if let Some(barrier) = &self.metadata_barrier {
            barrier.wait().await;
            barrier.wait().await;
        }
        self.changes_calls.fetch_add(1, Ordering::Relaxed);
        let mut state = self.state();
        let current = state.version.to_string();
        let drives_changed = std::mem::take(&mut state.drives_changed);
        let mut changes = Vec::new();
        if cursor != current {
            changes.extend(
                state
                    .items
                    .values()
                    .filter(|i| i.id.as_str() != "root")
                    .cloned()
                    .map(ItemChange::Changed),
            );
            changes.extend(
                state
                    .bin
                    .values()
                    .flat_map(|(_, hidden)| hidden)
                    .filter(|i| !state.items.contains_key(&i.id))
                    .map(|i| ItemChange::Removed(i.id.clone())),
            );
        }
        Ok(ChangedItems {
            changes,
            drives_changed,
            cursor: current,
        })
    }

    async fn items_in(
        &self,
        token: &AccessToken,
        drive: &Drive,
    ) -> Result<Vec<DriveItem>, PortError> {
        self.check(token)?;
        if let Some(barrier) = &self.metadata_barrier {
            barrier.wait().await;
            barrier.wait().await;
        }
        let state = self.state();
        if state.failing.contains(&drive.root) {
            return Err(PortError::new("listing failed"));
        }
        let mut entries: Vec<_> = state
            .items
            .values()
            .filter(|i| i.id != drive.root)
            .cloned()
            .collect();
        match self.alternate_inventory.load(Ordering::Relaxed) {
            1 => {
                let mut duplicate = state.items[&DriveItemId::new("sample")].clone();
                duplicate.parents = vec![DriveItemId::new("sub")];
                entries.push(duplicate);
            }
            2 => entries.retain(|entry| entry.id.as_str() != "docs"),
            _ => {}
        }
        Ok(entries)
    }

    async fn download<W: FileWriter>(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        out: &mut W,
    ) -> Result<(), PortError> {
        self.check(token)?;
        self.download_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let content = {
            let state = self.state();
            if state.corrupt.as_ref() == Some(id) {
                b"corrupted".to_vec()
            } else {
                state
                    .contents
                    .get(id)
                    .cloned()
                    .ok_or_else(|| PortError::new("no content"))?
            }
        };
        // Several chunks, like a real download.
        for chunk in content.chunks(3) {
            out.write(chunk).await?;
            let hook = self.after_download_chunk.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        Ok(())
    }

    async fn check_add_children(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
    ) -> Result<(), PortError> {
        self.check(token)?;
        self.child_permissions.fetch_add(1, Ordering::Relaxed);
        match self.snapshot(token, parent) {
            Ok(folder) => token.check_mirror_item(&folder)?,
            Err(e) if e.is_isolation() => return Err(e),
            Err(_) => {}
        }
        if self.deny_children.load(Ordering::Relaxed) {
            return Err(PortError::new(crate::ports::UploadFailure {
                permanent: true,
                before_send: true,
                rejected: true,
                delay: 0,
            }));
        }
        Ok(())
    }
    async fn generate_ids(
        &self,
        token: &AccessToken,
        count: usize,
    ) -> Result<Vec<DriveItemId>, PortError> {
        self.check(token)?;
        if !(1..=100).contains(&count) {
            return Err(PortError::isolation());
        }
        if let Some(hook) = self.during_ids.lock().unwrap().take() {
            hook()
        }
        self.id_batches.lock().unwrap().push(count);
        if self.stall_generation.swap(false, Ordering::Relaxed) {
            self.generation_stalled.notify_one();
            return std::future::pending().await;
        }
        if let Some(reason) = *self.generation_error.lock().unwrap() {
            return Err(PortError::new(reason));
        }
        let mut state = self.state();
        if self.malformed_batch.load(Ordering::Relaxed) {
            return Ok(Vec::new());
        }
        if self.repeat_reserved_id.load(Ordering::Relaxed) {
            let mut ids = vec![DriveItemId::new("sample")];
            ids.extend((1..count).map(|_| state.new_id()));
            return Ok(ids);
        }
        Ok((0..count)
            .map(|_| DriveItemId::new(format!("{}{}", self.generated_prefix, state.new_id())))
            .collect())
    }

    async fn create_reserved_folder(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
        name: &str,
        planned: Option<&DriveItemId>,
        guard: &(dyn Fn() -> Result<(), PortError> + Sync),
    ) -> Result<DriveItem, PortError> {
        if let Some(hook) = self.before_session.lock().unwrap().take() {
            hook()
        }
        guard().map_err(PortError::before_upload)?;
        if self.retry_folder.swap(false, Ordering::Relaxed) {
            return Err(PortError::new(crate::ports::UploadFailure {
                before_send: true,
                rejected: true,
                permanent: false,
                delay: 0,
            }));
        }
        if self.refuse_folder.load(Ordering::Relaxed) {
            return Err(PortError::new(crate::ports::UploadFailure {
                before_send: true,
                rejected: true,
                permanent: true,
                delay: 0,
            }));
        }
        self.record("mkdir", parent);
        self.check(token)?;
        let mut state = self.state();
        let modified = state.tick();
        let item = DriveItem {
            id: planned.cloned().unwrap_or_else(|| state.new_id()),
            name: name.into(),
            kind: ItemKind::Folder,
            modified,
            parents: vec![parent.clone()],
            capabilities: Capabilities::default(),
        };
        if state.items.contains_key(&item.id) {
            return Err(PortError::isolation());
        }
        state.items.insert(item.id.clone(), item.clone());
        drop(state);
        if let Some(hook) = self.after_folder.lock().unwrap().take() {
            hook()
        }
        if self.lose_response.swap(false, Ordering::Relaxed) {
            return Err(PortError::new("drive.request_failed"));
        }
        if self.divergent_upload.swap(0, Ordering::Relaxed) == 3 {
            return Ok(DriveItem {
                id: DriveItemId::new("sub"),
                ..item
            });
        }
        Ok(item)
    }

    async fn upload<R: FileReader>(
        &self,
        token: &AccessToken,
        target: UploadTarget<'_>,
        size: u64,
        modified: SystemTime,
        content: &mut R,
    ) -> Result<DriveItem, PortError> {
        match target {
            UploadTarget::New {
                parent, planned, ..
            } => {
                if let Some(hook) = self.before_session.lock().unwrap().take() {
                    hook()
                }
                content.check_source().map_err(PortError::before_upload)?;
                if let Some(id) = planned {
                    self.create_ids.lock().unwrap().push(id.clone());
                }
                self.record("create", parent)
            }
            UploadTarget::Existing(prior, _) => {
                if self.bump_before_session.swap(false, Ordering::Relaxed) {
                    self.recovery_version.fetch_add(1, Ordering::Relaxed);
                }
                target
                    .check_reviewed(self, token)
                    .await
                    .map_err(PortError::before_upload)?;
                if let Some(hook) = self.before_session.lock().unwrap().take() {
                    hook()
                }
                content.check_source().map_err(PortError::before_upload)?;
                if self.change_before_session.swap(false, Ordering::Relaxed) {
                    let mut state = self.state();
                    state.item_mut(prior.id.as_str()).kind = file_kind(b"other");
                    state.contents.insert(prior.id.clone(), b"other".to_vec());
                }
                let live = self
                    .snapshot(token, &prior.id)
                    .map_err(PortError::before_upload)?;
                target.check_existing(&live)?;
                self.record("update", &prior.id)
            }
        }
        self.check(token)?;
        if self.fail_uploads.load(Ordering::Relaxed) {
            return Err(PortError::new(crate::ports::UploadFailure {
                before_send: false,
                rejected: true,
                permanent: false,
                delay: 0,
            }));
        }
        if self.slow_sessions.load(Ordering::Relaxed) {
            tokio::task::yield_now().await;
        }
        let mut bytes = Vec::new();
        let mut buf = [0; 4];
        loop {
            let read = content.read(&mut buf).await?;
            if read == 0 {
                break;
            }
            target.check_reviewed(self, token).await?;
            if !bytes.is_empty()
                && let UploadTarget::Existing(prior, _) = target
            {
                target.check_existing(&self.snapshot(token, &prior.id)?)?;
            }
            content.check_source()?;
            bytes.extend_from_slice(&buf[..read]);
            self.sent_parts.fetch_add(1, Ordering::Relaxed);
            if self.bump_after_chunk.swap(false, Ordering::Relaxed) {
                self.recovery_version.fetch_add(1, Ordering::Relaxed);
            }
            if let Some(hook) = self.after_chunk.lock().unwrap().take() {
                hook()
            }
        }
        if bytes.len() as u64 != size {
            return Err(PortError::new("size mismatch"));
        }
        // A real upload takes time: let other tasks run meanwhile.
        for _ in 0..=self.next_upload_lag.swap(0, Ordering::Relaxed) {
            tokio::task::yield_now().await;
        }
        self.uploads.fetch_add(1, Ordering::Relaxed);
        let mut state = self.state();
        state.version += 1;
        let item = match target {
            UploadTarget::New {
                parent,
                name,
                planned,
                ..
            } => {
                let item = DriveItem {
                    id: planned.cloned().unwrap_or_else(|| state.new_id()),
                    name: name.into(),
                    kind: file_kind(&bytes),
                    modified,
                    parents: vec![parent.clone()],
                    capabilities: Capabilities::default(),
                };
                if state.items.contains_key(&item.id) {
                    return Err(PortError::isolation());
                }
                state.items.insert(item.id.clone(), item.clone());
                item
            }
            UploadTarget::Existing(prior, _) => {
                let item = state
                    .items
                    .get_mut(&prior.id)
                    .ok_or_else(|| PortError::new("no such file"))?;
                if !item.capabilities.edit {
                    return Err(PortError::new("read-only"));
                }
                item.kind = file_kind(&bytes);
                item.modified = modified;
                item.clone()
            }
        };
        state.contents.insert(item.id.clone(), bytes);
        if let Some(proof) = content.patch_proof() {
            state
                .patches
                .insert(item.id.clone(), (proof.clone(), item.clone()));
        }
        if self.lose_response.swap(false, Ordering::Relaxed) {
            return Err(PortError::new("synthetic.ambiguous"));
        }
        // Simulate a competing completion with this exact reserved ID
        // just before the retry receives HTTP 409. Only one object exists.
        if self.race_conflict.swap(false, Ordering::Relaxed) {
            return Err(PortError::new(crate::ports::UploadFailure {
                before_send: false,
                rejected: false,
                permanent: false,
                delay: 0,
            }));
        }
        let mut reply = item;
        match self.divergent_upload.swap(0, Ordering::Relaxed) {
            1 => reply.parents.push(DriveItemId::new("other")),
            2 => reply.name = "other".into(),
            3 => reply.id = DriveItemId::new("child"),
            _ => {}
        }
        if let Some(hook) = self.uploaded_parent_read.lock().unwrap().take() {
            *self.final_parent_read.lock().unwrap() = Some(hook);
            self.proof_read.store(true, Ordering::Relaxed);
        }
        Ok(reply)
    }

    async fn move_checked(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        from: &DriveItemId,
        to: &DriveItemId,
        name: &str,
        guard: &(dyn Fn() -> Result<(), PortError> + Sync),
    ) -> Result<DriveItem, PortError> {
        if let Some(hook) = self.before_move_send.lock().unwrap().take() {
            hook();
        }
        guard().map_err(PortError::before_mutation)?;
        self.move_item(token, id, from, to, name).await
    }

    async fn move_item(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        from: &DriveItemId,
        to: &DriveItemId,
        name: &str,
    ) -> Result<DriveItem, PortError> {
        self.record("move", id);
        if self.yield_move.swap(false, Ordering::Relaxed) {
            tokio::task::yield_now().await
        }
        self.check(token)?;
        let mut reply = {
            let mut state = self.state();
            state.version += 1;
            let item = state
                .items
                .get_mut(id)
                .ok_or_else(|| PortError::new("no such item"))?;
            if !item.parents.contains(from) {
                return Err(PortError::new("not in that folder"));
            }
            item.parents = vec![to.clone()];
            item.name = name.into();
            item.clone()
        };
        if let Some(reply) = &self.move_reply {
            reply.wait().await;
            reply.wait().await;
        }
        if self.lose_response.swap(false, Ordering::Relaxed) {
            return Err(PortError::new("synthetic.ambiguous"));
        }

        match self.divergent_move.swap(0, Ordering::Relaxed) {
            1 => reply.kind = file_kind(b"cloud"),
            2 => reply.parents.push(DriveItemId::new("other")),
            3 => reply.id = DriveItemId::new("other"),
            4 => reply.kind = ItemKind::Folder,
            5 => reply.name = "other".into(),
            6 => reply.modified += Duration::from_secs(1),
            _ => {}
        }
        Ok(reply)
    }

    async fn trash(&self, token: &AccessToken, id: &DriveItemId) -> Result<(), PortError> {
        self.record("trash", id);
        self.check(token)?;
        let mut state = self.state();
        if !self.get_unlocked(&state, id)?.capabilities.trash {
            return Err(PortError::new("not allowed"));
        }
        state.version += 1;
        state.hide(id);
        state.trashed.push(id.clone());
        if self.lose_response.swap(false, Ordering::Relaxed) {
            return Err(PortError::new("synthetic.ambiguous"));
        }
        Ok(())
    }

    async fn download_range(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, PortError> {
        self.check(token)?;
        self.range_calls.fetch_add(1, Ordering::Relaxed);
        let state = self.state();
        let content = state
            .contents
            .get(id)
            .ok_or_else(|| PortError::new("no content"))?;
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(content.len());
        let end = start
            .saturating_add(usize::try_from(len).unwrap_or(usize::MAX))
            .min(content.len());
        Ok(content[start..end].to_vec())
    }

    async fn trashed_items(&self, token: &AccessToken) -> Result<Vec<TrashedItem>, PortError> {
        self.check(token)?;
        let state = self.state();
        let mode = self.trash_listing.load(Ordering::Relaxed);
        let mut entries: Vec<_> = state
            .bin
            .iter()
            .filter_map(|(id, (at, hidden))| {
                let item = hidden.iter().find(|i| &i.id == id)?.clone();
                Some(TrashedItem {
                    item,
                    trashed_at: (mode != 1).then_some(*at),
                })
            })
            .collect();
        if matches!(mode, 2 | 3)
            && let Some(mut entry) = entries.first().cloned()
        {
            if mode == 3 {
                entry.item.name.push_str(".changed");
                entry.item.modified += std::time::Duration::from_secs(5);
            }
            entries.push(entry);
        }
        Ok(entries)
    }

    async fn restore(&self, token: &AccessToken, id: &DriveItemId) -> Result<DriveItem, PortError> {
        self.record("restore", id);
        self.check(token)?;
        let mut state = self.state();
        let (_, hidden) = state
            .bin
            .remove(id)
            .ok_or_else(|| PortError::new("not in the trash"))?;
        state.version += 1;
        let restored = hidden.iter().find(|i| &i.id == id).cloned();
        for item in hidden {
            state.items.insert(item.id.clone(), item);
        }
        if self.lose_response.swap(false, Ordering::Relaxed) {
            return Err(PortError::new("synthetic.ambiguous"));
        }
        let mut reply = restored.ok_or_else(|| PortError::new("not in the trash"))?;
        if self.divergent_restore.swap(false, Ordering::Relaxed) {
            reply.name = "other".into();
        }
        Ok(reply)
    }
}

impl FakeDrive {
    fn get_unlocked<'s>(
        &self,
        state: &'s DriveState,
        id: &DriveItemId,
    ) -> Result<&'s DriveItem, PortError> {
        state
            .items
            .get(id)
            .ok_or_else(|| PortError::new(format!("no item {id}")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Node {
    Dir {
        inode: u64,
    },
    File {
        content: Vec<u8>,
        modified: SystemTime,
        inode: u64,
    },
}

/// In-memory filesystem. Paths must be absolute. Like a real one, renames
/// keep inodes and every write (save) creates a new one.
#[derive(Default)]
pub struct FakeFileSystem {
    pub mkdir_calls: AtomicUsize,
    pub mounted: std::sync::atomic::AtomicBool,
    nodes: Mutex<BTreeMap<PathBuf, Node>>,
    clock: AtomicU64,
    inodes: AtomicU64,
}

pub struct FakeWriter {
    path: PathBuf,
    content: Vec<u8>,
}

impl FileWriter for FakeWriter {
    fn written(&self) -> u64 {
        self.content.len() as u64
    }
    async fn write(&mut self, chunk: &[u8]) -> Result<(), PortError> {
        self.content.extend_from_slice(chunk);
        Ok(())
    }

    fn md5_hex(&self) -> String {
        md5_hex(&self.content)
    }
}

pub struct FakeReader {
    content: Vec<u8>,
    position: usize,
}

impl FileReader for FakeReader {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, PortError> {
        let rest = &self.content[self.position..];
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        self.position += n;
        Ok(n)
    }
}

impl FakeFileSystem {
    fn inode(&self) -> u64 {
        self.inodes.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Simulates the user saving a file, with a new modification time.
    pub fn write_local(&self, path: &str, content: &str) {
        let modified = SystemTime::UNIX_EPOCH
            + Duration::from_secs(1_000_000 + self.clock.fetch_add(1, Ordering::Relaxed));
        let path = PathBuf::from(path);
        self.create_dir_all(path.parent().unwrap()).unwrap();
        let inode = self.inode();
        self.nodes.lock().unwrap().insert(
            path,
            Node::File {
                content: content.as_bytes().to_vec(),
                modified,
                inode,
            },
        );
    }

    /// Simulates the user deleting a file or a whole folder.
    pub fn delete_local(&self, path: &str) {
        self.nodes
            .lock()
            .unwrap()
            .retain(|p, _| !p.starts_with(path));
    }

    /// Simulates the user moving or renaming something.
    pub fn move_local(&self, from: &str, to: &str) {
        let to = PathBuf::from(to);
        self.create_dir_all(to.parent().unwrap()).unwrap();
        self.rename(Path::new(from), &to).unwrap();
    }

    pub fn read(&self, path: &str) -> Option<String> {
        match self.nodes.lock().unwrap().get(Path::new(path)) {
            Some(Node::File { content, .. }) => Some(String::from_utf8(content.clone()).unwrap()),
            _ => None,
        }
    }

    pub fn is_dir(&self, path: &str) -> bool {
        matches!(
            self.nodes.lock().unwrap().get(Path::new(path)),
            Some(Node::Dir { .. })
        )
    }

    /// Every file, relative to `base`.
    pub fn files_under(&self, base: &str) -> Vec<String> {
        self.nodes
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, node)| matches!(node, Node::File { .. }))
            .filter_map(|(path, _)| path.strip_prefix(base).ok())
            .map(|path| path.display().to_string())
            .collect()
    }
}

fn meta(node: &Node) -> LocalMetadata {
    match node {
        Node::Dir { inode } => LocalMetadata {
            device: 1,
            is_dir: true,
            size: 0,
            modified: SystemTime::UNIX_EPOCH,
            inode: *inode,
        },
        Node::File {
            content,
            modified,
            inode,
        } => LocalMetadata {
            device: 1,
            is_dir: false,
            size: content.len() as u64,
            modified: *modified,
            inode: *inode,
        },
    }
}

impl LocalFileSystem for FakeFileSystem {
    fn ensure_unmounted(&self, _: &Path) -> Result<(), PortError> {
        if self.mounted.load(Ordering::Relaxed) {
            Err(PortError::isolation())
        } else {
            Ok(())
        }
    }
    type Writer = FakeWriter;
    type Reader = FakeReader;

    fn metadata(&self, path: &Path) -> Result<Option<LocalMetadata>, PortError> {
        Ok(self.nodes.lock().unwrap().get(path).map(meta))
    }

    fn list_dir(&self, path: &Path) -> Result<Vec<DirEntry>, PortError> {
        Ok(self
            .nodes
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p.parent() == Some(path))
            .map(|(p, node)| DirEntry {
                name: p.file_name().unwrap().to_string_lossy().into_owned(),
                metadata: meta(node),
            })
            .collect())
    }

    async fn open_read(&self, path: &Path) -> Result<FakeReader, PortError> {
        match self.nodes.lock().unwrap().get(path) {
            Some(Node::File { content, .. }) => Ok(FakeReader {
                content: content.clone(),
                position: 0,
            }),
            _ => Err(PortError::new("not a file")),
        }
    }

    fn create_new_dir(&self, path: &Path) -> Result<(), PortError> {
        if self.metadata(path)?.is_some() {
            return Err(PortError::isolation());
        }
        self.create_dir_all(path)
    }

    fn create_dir_all(&self, path: &Path) -> Result<(), PortError> {
        self.mkdir_calls.fetch_add(1, Ordering::Relaxed);
        let missing: Vec<PathBuf> = {
            let nodes = self.nodes.lock().unwrap();
            let mut missing = Vec::new();
            for dir in path.ancestors() {
                match nodes.get(dir) {
                    Some(Node::File { .. }) => {
                        return Err(PortError::new(format!("{} is a file", dir.display())));
                    }
                    Some(Node::Dir { .. }) => {}
                    None => missing.push(dir.to_owned()),
                }
            }
            missing
        };
        for dir in missing {
            let inode = self.inode();
            self.nodes.lock().unwrap().insert(dir, Node::Dir { inode });
        }
        Ok(())
    }

    async fn begin_write(&self, path: &Path) -> Result<FakeWriter, PortError> {
        match self.nodes.lock().unwrap().get(path.parent().unwrap()) {
            Some(Node::Dir { .. }) => Ok(FakeWriter {
                path: path.to_owned(),
                content: Vec::new(),
            }),
            _ => Err(PortError::new("parent is not a directory")),
        }
    }

    async fn finish_write(
        &self,
        writer: FakeWriter,
        modified: SystemTime,
        journal: Option<&dyn crate::ports::Journal>,
        refresh: impl std::future::Future<Output = Result<(), PortError>> + Send,
        check: impl FnOnce() -> Result<Option<Box<dyn Send + Sync>>, PortError> + Send,
    ) -> Result<LocalMetadata, PortError> {
        drop(journal.map(|j| j.begin_effect()).transpose()?);
        let _admission = refresh
            .await
            .and_then(|()| check())
            .map_err(PortError::before_mutation)?;
        let node = Node::File {
            content: writer.content,
            modified,
            inode: self.inode(),
        };
        let metadata = meta(&node);
        self.nodes.lock().unwrap().insert(writer.path, node);
        Ok(metadata)
    }

    async fn md5_hex(&self, path: &Path) -> Result<String, PortError> {
        self.cleanup_digest(path)
    }
    fn cleanup_digest(&self, path: &Path) -> Result<String, PortError> {
        match self.nodes.lock().unwrap().get(path) {
            Some(Node::File { content, .. }) => Ok(md5_hex(content)),
            _ => Err(PortError::new("not a file")),
        }
    }

    async fn has_content(&self, path: &Path, expected: &[u8]) -> Result<bool, PortError> {
        Ok(matches!(
            self.nodes.lock().unwrap().get(path),
            Some(Node::File { content, .. }) if content == expected
        ))
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<(), PortError> {
        let mut nodes = self.nodes.lock().unwrap();
        if nodes.contains_key(to) {
            return Err(PortError::new("target exists"));
        }
        let moved: Vec<PathBuf> = nodes
            .keys()
            .filter(|p| p.starts_with(from))
            .cloned()
            .collect();
        if moved.is_empty() {
            return Err(PortError::new("source missing"));
        }
        for old in moved {
            let node = nodes.remove(&old).unwrap();
            nodes.insert(to.join(old.strip_prefix(from).unwrap()), node);
        }
        Ok(())
    }

    fn remove_verified(
        &self,
        path: &Path,
        expected: &LocalMetadata,
        digest: Option<&str>,
    ) -> Result<bool, PortError> {
        if self.metadata(path)? != Some(*expected) {
            return Err(PortError::new("local.replaced"));
        }
        if expected.is_dir {
            return self.remove_dir_if_empty(path);
        }
        if digest != Some(self.cleanup_digest(path)?.as_str()) {
            return Err(PortError::new("local.changed"));
        }
        Ok(self.nodes.lock().unwrap().remove(path).is_some())
    }

    fn remove_dir_if_empty(&self, path: &Path) -> Result<bool, PortError> {
        let mut nodes = self.nodes.lock().unwrap();
        if nodes.keys().any(|p| p != path && p.starts_with(path)) {
            return Ok(false);
        }
        Ok(nodes.remove(path).is_some())
    }
}

#[derive(Default)]
pub struct InMemorySyncState {
    items: Mutex<HashMap<(AccountId, DriveItemId), SyncedItem>>,
    cursors: Mutex<HashMap<AccountId, String>>,
    locked: Arc<Mutex<HashSet<AccountId>>>,
}

pub struct FakeLock(Arc<Mutex<HashSet<AccountId>>>, AccountId);

impl Drop for FakeLock {
    fn drop(&mut self) {
        self.0.lock().unwrap().remove(&self.1);
    }
}

impl SyncStateStore for InMemorySyncState {
    fn journal(&self) -> Option<&dyn crate::ports::Journal> {
        None
    }
    type Lock = FakeLock;

    fn try_lock(&self, account: &AccountId) -> Result<Option<FakeLock>, PortError> {
        let inserted = self.locked.lock().unwrap().insert(account.clone());
        Ok(inserted.then(|| FakeLock(self.locked.clone(), account.clone())))
    }

    fn cursor(&self, account: &AccountId) -> Result<Option<String>, PortError> {
        Ok(self.cursors.lock().unwrap().get(account).cloned())
    }

    fn set_cursor(&self, account: &AccountId, cursor: &str) -> Result<(), PortError> {
        self.cursors
            .lock()
            .unwrap()
            .insert(account.clone(), cursor.to_owned());
        Ok(())
    }

    fn items(&self, account: &AccountId) -> Result<Vec<SyncedItem>, PortError> {
        Ok(self
            .items
            .lock()
            .unwrap()
            .iter()
            .filter(|((a, _), _)| a == account)
            .map(|(_, item)| item.clone())
            .collect())
    }

    fn upsert(&self, account: &AccountId, item: &SyncedItem) -> Result<(), PortError> {
        self.items
            .lock()
            .unwrap()
            .insert((account.clone(), item.id.clone()), item.clone());
        Ok(())
    }

    fn remove(&self, account: &AccountId, item: &DriveItemId) -> Result<(), PortError> {
        self.items
            .lock()
            .unwrap()
            .remove(&(account.clone(), item.clone()));
        Ok(())
    }
}

pub fn account(id: &str, email: &str) -> Account {
    Account {
        id: AccountId::new(id),
        email: Email::parse(email).unwrap(),
        display_name: None,
    }
}

/// Block cache in memory, without a size limit.
#[derive(Default)]
pub struct InMemoryBlocks(Mutex<HashMap<BlockKey, Vec<u8>>>);

impl BlockCache for InMemoryBlocks {
    fn get(&self, key: &BlockKey) -> Result<Option<Vec<u8>>, PortError> {
        Ok(self.0.lock().unwrap().get(key).cloned())
    }

    fn put(&self, key: &BlockKey, data: &[u8]) -> Result<(), PortError> {
        self.0.lock().unwrap().insert(key.clone(), data.to_vec());
        Ok(())
    }

    fn contains(&self, key: &BlockKey) -> bool {
        self.0.lock().unwrap().contains_key(key)
    }

    /// Nothing is ever evicted here, so pinning changes nothing.
    fn pin(&self, _: &[(AccountId, DriveItemId, String)]) {}

    fn usage(&self) -> u64 {
        self.0
            .lock()
            .unwrap()
            .values()
            .map(|b| b.len() as u64)
            .sum()
    }

    fn clear_except(&self, keep: &[(AccountId, DriveItemId, String)]) -> Result<u64, PortError> {
        let mut blocks = self.0.lock().unwrap();
        let before: u64 = blocks.values().map(|b| b.len() as u64).sum();
        blocks.retain(|key, _| {
            keep.iter().any(|(account, id, version)| {
                *account == key.account && *id == key.file && *version == key.version
            })
        });
        Ok(before - blocks.values().map(|b| b.len() as u64).sum::<u64>())
    }
}

/// Staging area in memory.
#[derive(Default)]
pub struct InMemoryStaging(
    Mutex<HashMap<String, (StagedFile, Vec<u8>)>>,
    std::sync::atomic::AtomicBool,
    pub AtomicUsize,
);

impl InMemoryStaging {
    pub fn fail_next_edit(&self) {
        self.1.store(true, Ordering::Relaxed)
    }
    fn with<T>(
        &self,
        key: &str,
        f: impl FnOnce(&mut (StagedFile, Vec<u8>)) -> T,
    ) -> Result<T, PortError> {
        let mut files = self.0.lock().unwrap();
        files
            .get_mut(key)
            .map(f)
            .ok_or_else(|| PortError::new("not staged"))
    }

    /// Includes clean open files that must never appear in the replay queue.
    pub fn snapshot(&self) -> Vec<StagedFile> {
        self.0
            .lock()
            .unwrap()
            .values()
            .map(|(f, _)| f.clone())
            .collect()
    }

    pub fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

impl StagingArea for InMemoryStaging {
    fn create(&self, file: &StagedFile) -> Result<(), PortError> {
        self.0
            .lock()
            .unwrap()
            .insert(file.key.clone(), (file.clone(), Vec::new()));
        Ok(())
    }

    fn update(&self, file: &StagedFile) -> Result<(), PortError> {
        self.with(&file.key, |entry| entry.0 = file.clone())
    }

    fn list(&self) -> Result<Vec<StagedFile>, PortError> {
        let mut files = self.snapshot();
        if files.iter().any(|file| file.editing) {
            return Err(PortError::isolation());
        }
        files.retain(|file| file.pending);
        Ok(files)
    }

    fn len(&self, key: &str) -> Result<u64, PortError> {
        self.with(key, |entry| entry.1.len() as u64)
    }

    fn read_at(&self, key: &str, offset: u64, size: usize) -> Result<Vec<u8>, PortError> {
        self.2.fetch_add(1, Ordering::Relaxed);
        self.with(key, |entry| {
            let start = usize::try_from(offset)
                .unwrap_or(usize::MAX)
                .min(entry.1.len());
            let end = start.saturating_add(size).min(entry.1.len());
            entry.1[start..end].to_vec()
        })
    }

    fn write_at(&self, key: &str, offset: u64, data: &[u8]) -> Result<(), PortError> {
        let fail = self.1.swap(false, Ordering::Relaxed);
        let data = if fail {
            &data[..data.len().min(2)]
        } else {
            data
        };
        self.with(key, |entry| {
            let start = usize::try_from(offset).unwrap_or(usize::MAX);
            if entry.1.len() < start + data.len() {
                entry.1.resize(start + data.len(), 0);
            }
            entry.1[start..start + data.len()].copy_from_slice(data);
        })?;
        if fail {
            return Err(PortError::isolation());
        }
        Ok(())
    }

    fn set_len(&self, key: &str, len: u64) -> Result<(), PortError> {
        self.with(key, |entry| {
            entry
                .1
                .resize(usize::try_from(len).unwrap_or(usize::MAX), 0)
        })?;
        if self.1.swap(false, Ordering::Relaxed) {
            return Err(PortError::isolation());
        }
        Ok(())
    }

    fn remove(&self, key: &str) -> Result<(), PortError> {
        self.0.lock().unwrap().remove(key);
        Ok(())
    }
}

/// An account's `DriveIndex` in memory.
#[derive(Default)]
pub struct InMemoryIndex {
    inner: Mutex<HashMap<AccountId, IndexedAccount>>,
    /// Makes every write fail, as with a full disk.
    pub fail: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct IndexedAccount {
    status: Option<IndexStatus>,
    drives: Vec<Drive>,
    items: BTreeMap<DriveItemId, DriveItem>,
    /// Kept across rebuilds, as the real index does.
    local_names: HashMap<DriveItemId, HashMap<DriveItemId, String>>,
}

impl InMemoryIndex {
    fn accounts(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<AccountId, IndexedAccount>>, PortError> {
        if self.fail.load(Ordering::Relaxed) {
            return Err(PortError::new("index failed"));
        }
        Ok(self.inner.lock().unwrap())
    }

    pub fn set_built(&self, account: &AccountId, built: SystemTime) {
        let mut accounts = self.inner.lock().unwrap();
        if let Some(status) = accounts.entry(account.clone()).or_default().status.as_mut() {
            status.built = built;
        }
    }
}

impl DriveIndex for InMemoryIndex {
    fn feed_revision(&self) -> Result<i64, PortError> {
        Ok(0)
    }
    fn publish_creation(
        &self,
        account: &AccountId,
        item: &DriveItem,
        _observed: i64,
    ) -> Result<(), PortError> {
        let mut accounts = self.accounts()?;
        let indexed = accounts.entry(account.clone()).or_default();
        if indexed.items.get(&item.id).is_some_and(|old| old != item)
            || indexed
                .items
                .values()
                .any(|entry| entry.parents.contains(&item.id))
            || indexed.drives.iter().any(|drive| drive.root == item.id)
        {
            return Err(PortError::isolation());
        }
        indexed.items.insert(item.id.clone(), item.clone());
        Ok(())
    }
    fn known_ids(&self, account: &AccountId) -> Result<HashSet<DriveItemId>, PortError> {
        let mut ids = HashSet::new();
        if let Some(data) = self.accounts()?.get(account) {
            ids.extend(data.drives.iter().map(|d| d.root.clone()));
            for (folder, aliases) in &data.local_names {
                ids.insert(folder.clone());
                ids.extend(aliases.keys().cloned());
            }
            for item in data.items.values() {
                ids.insert(item.id.clone());
                ids.extend(item.parents.iter().cloned());
            }
        }
        Ok(ids)
    }
    fn projected(
        &self,
        account: &AccountId,
        id: &DriveItemId,
    ) -> Result<Option<DriveItem>, PortError> {
        Ok(self
            .accounts()?
            .get(account)
            .and_then(|a| a.items.get(id).cloned()))
    }
    fn journal(&self) -> Option<&dyn crate::ports::Journal> {
        None
    }
    fn status(&self, account: &AccountId) -> Result<Option<IndexStatus>, PortError> {
        Ok(self.accounts()?.get(account).and_then(|a| a.status.clone()))
    }

    fn rebuild(
        &self,
        account: &AccountId,
        drives: &[Drive],
        items: &[DriveItem],
        cursor: &str,
        built: SystemTime,
    ) -> Result<(), PortError> {
        let mut accounts = self.accounts()?;
        let local_names = accounts
            .remove(account)
            .map(|a| a.local_names)
            .unwrap_or_default();
        accounts.insert(
            account.clone(),
            IndexedAccount {
                status: Some(IndexStatus {
                    cursor: cursor.into(),
                    built,
                }),
                drives: drives.to_vec(),
                items: items.iter().map(|i| (i.id.clone(), i.clone())).collect(),
                local_names,
            },
        );
        Ok(())
    }

    fn apply_batch(
        &self,
        account: &AccountId,
        changes: &[ItemChange],
        cursor: Option<&str>,
        drives: Option<&[Drive]>,
    ) -> Result<Vec<DriveItemId>, PortError> {
        let mut accounts = self.accounts()?;
        let indexed = accounts.entry(account.clone()).or_default();
        if let Some(drives) = drives {
            indexed.drives = drives.to_vec();
        }
        let mut folders = Vec::new();
        for change in changes {
            let (id, new) = match change {
                ItemChange::Changed(item) => (&item.id, Some(item)),
                ItemChange::Removed(id) => (id, None),
            };
            let old = indexed.items.get(id);
            if old == new {
                continue;
            }
            folders.extend(old.iter().chain(new.iter()).flat_map(|i| i.parents.clone()));
            match new {
                Some(item) => indexed.items.insert(id.clone(), item.clone()),
                None => indexed.items.remove(id),
            };
        }
        if let (Some(cursor), Some(status)) = (cursor, indexed.status.as_mut()) {
            status.cursor = cursor.into();
        }
        folders.sort();
        folders.dedup();
        Ok(folders)
    }

    fn drives(&self, account: &AccountId) -> Result<Vec<Drive>, PortError> {
        Ok(self
            .accounts()?
            .get(account)
            .map(|a| a.drives.clone())
            .unwrap_or_default())
    }

    fn children(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
    ) -> Result<Vec<DriveItem>, PortError> {
        Ok(self
            .accounts()?
            .get(account)
            .map(|a| {
                a.items
                    .values()
                    .filter(|i| i.parents.contains(folder))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default())
    }

    fn local_names(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
    ) -> Result<HashMap<DriveItemId, String>, PortError> {
        Ok(self
            .accounts()?
            .get(account)
            .and_then(|a| a.local_names.get(folder).cloned())
            .unwrap_or_default())
    }

    fn compare_local_names(
        &self,
        account: &AccountId,
        folder: &DriveItemId,
        expected: &HashMap<DriveItemId, String>,
        names: &HashMap<DriveItemId, String>,
    ) -> Result<(), PortError> {
        let mut accounts = self.accounts()?;
        let recorded = &mut accounts.entry(account.clone()).or_default().local_names;
        if recorded.get(folder).cloned().unwrap_or_default() != *expected {
            return Err(PortError::isolation());
        }
        if names.is_empty() {
            recorded.remove(folder);
        } else {
            recorded.insert(folder.clone(), names.clone());
        }
        Ok(())
    }

    fn forget(&self, account: &AccountId) -> Result<(), PortError> {
        self.accounts()?.remove(account);
        Ok(())
    }
}
