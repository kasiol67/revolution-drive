//! Files and folders of a streamed account made available offline: kept in
//! full in the block cache, never evicted, and refreshed when they change.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Component, Path};

use revolution_drive_domain::local_name::{assign_names_keeping, local_name};
use revolution_drive_domain::{
    Account, AccountId, DriveItem, DriveItemId, DriveKind, ItemKind, Settings,
};

use crate::ports::{
    AccessToken, Authenticator, BlockCache, BlockKey, CredentialStore, DriveIndex, DriveService,
    PortError, SettingsRepository,
};
use crate::streaming::{SHARED_DRIVES_NAMES, version_of};
use crate::{AppError, TokenProvider};

struct FolderNames {
    folder: DriveItemId,
    expected: HashMap<DriveItemId, String>,
    assigned: HashMap<DriveItemId, String>,
}

/// Blocks fetched per request when downloading for offline use.
const BLOCKS_PER_REQUEST: u64 = 8;

/// A file to keep in the cache, at its current version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineFile {
    name: String,
    protected: bool,
    parents: Vec<DriveItemId>,
    pub account: AccountId,
    pub id: DriveItemId,
    pub version: String,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheUsage {
    pub used: u64,
    /// Part of `used` that belongs to offline items (never evicted).
    pub offline: u64,
}

/// An item marked available offline, and how much of it is on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineItem {
    // Bind a UI action to the original row, even across a relink of the same ID.
    account: AccountId,
    issuing_token: AccessToken,
    pub item: DriveItem,
    pub files: usize,
    pub bytes_total: u64,
    pub bytes_cached: u64,
}

impl OfflineItem {
    pub fn complete(&self) -> bool {
        self.bytes_cached >= self.bytes_total
    }
}

pub struct Offline<'a, A, C, D, K, S, I> {
    tokens: &'a TokenProvider<A, C>,
    drive: &'a D,
    cache: &'a K,
    settings: &'a S,
    /// Where mounts record the names they keep for same-name siblings.
    index: &'a I,
    /// Must be the streaming block size, so both use the same cached blocks.
    block_size: u64,
}

impl<'a, A, C, D, K, S, I> Offline<'a, A, C, D, K, S, I>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
    K: BlockCache,
    S: SettingsRepository,
    I: DriveIndex,
{
    pub fn new(
        tokens: &'a TokenProvider<A, C>,
        drive: &'a D,
        cache: &'a K,
        settings: &'a S,
        index: &'a I,
        block_size: u64,
    ) -> Self {
        Self {
            tokens,
            drive,
            cache,
            settings,
            index,
            block_size,
        }
    }

    /// Marks the item at `path` (relative to the account folder, e.g.
    /// `My Drive/Docs/report.pdf`) available offline.
    pub async fn add(&self, account: &Account, path: &Path) -> Result<DriveItem, AppError> {
        let (token, item, bindings) = self.resolve(account, path).await?;
        let _config = self.settings.begin_change().map_err(AppError::Storage)?;
        // The metadata request may have outlived a disconnect or a relink.
        token.check().await.map_err(AppError::Auth)?;
        let mut settings = self.settings.load().map_err(AppError::Storage)?;
        if settings.mode(&account.id) != revolution_drive_domain::SyncMode::Stream {
            return Err(AppError::Storage(crate::ports::PortError::isolation()));
        }
        // Preserve the first naming decision even when pinning preceded the first mount.
        for binding in bindings {
            if binding.expected != binding.assigned {
                self.index
                    .compare_local_names(
                        &account.id,
                        &binding.folder,
                        &binding.expected,
                        &binding.assigned,
                    )
                    .map_err(AppError::Storage)?;
            } else if self
                .index
                .local_names(&account.id, &binding.folder)
                .map_err(AppError::Storage)?
                != binding.expected
            {
                return Err(AppError::Storage(PortError::isolation()));
            }
        }
        settings
            .offline
            .entry(account.id.clone())
            .or_default()
            .insert(item.id.clone());
        self.settings.save(&settings).map_err(AppError::Storage)?;
        Ok(item)
    }

    /// Unmarks the item at `path` (relative to the account folder).
    pub async fn remove_path(&self, account: &Account, path: &Path) -> Result<DriveItem, AppError> {
        let (token, item, _) = self.resolve(account, path).await?;
        self.unpin(account, &item.id, &token).await?;
        Ok(item)
    }

    /// Its blocks become ordinary cache entries again.
    pub async fn remove(&self, account: &Account, item: &OfflineItem) -> Result<(), AppError> {
        if item.account != account.id {
            return Err(AppError::Storage(PortError::isolation()));
        }
        self.unpin(account, &item.item.id, &item.issuing_token)
            .await
    }

    async fn unpin(
        &self,
        account: &Account,
        id: &DriveItemId,
        token: &AccessToken,
    ) -> Result<(), AppError> {
        let _config = self.settings.begin_change().map_err(AppError::Storage)?;
        token.check().await.map_err(AppError::Auth)?;
        let mut settings = self.settings.load().map_err(AppError::Storage)?;
        if settings.mode(&account.id) != revolution_drive_domain::SyncMode::Stream {
            return Err(AppError::Storage(crate::ports::PortError::isolation()));
        }
        if let Some(items) = settings.offline.get_mut(&account.id) {
            items.remove(id);
            if items.is_empty() {
                settings.offline.remove(&account.id);
            }
        }
        self.settings.save(&settings).map_err(AppError::Storage)
    }

    /// Every file under the account's offline items, at its current version.
    pub async fn files(&self, account: &Account) -> Result<Vec<OfflineFile>, AppError> {
        let settings = self.settings.load().map_err(AppError::Storage)?;
        self.files_for_snapshot(account, &settings).await
    }

    /// Resolve every account against the same immutable pin selection.
    /// A temporary unpin followed by a repin must never shrink this list.
    pub async fn files_for_snapshot(
        &self,
        account: &Account,
        settings: &Settings,
    ) -> Result<Vec<OfflineFile>, AppError> {
        Ok(self.status_and_files(account, settings).await?.1)
    }

    /// Each offline item, with how much of it is cached.
    pub async fn status(&self, account: &Account) -> Result<Vec<OfflineItem>, AppError> {
        let settings = self.settings.load().map_err(AppError::Storage)?;
        Ok(self.status_and_files(account, &settings).await?.0)
    }

    // A pin can point directly at a descendant, bypassing a folder walk.
    // Check the current ownership chain before fetching missing content.
    async fn permitted_chain(
        &self,
        token: &AccessToken,
        file: &OfflineFile,
    ) -> Result<bool, AppError> {
        let mut current = self
            .drive
            .item(token, &file.id)
            .await
            .map_err(AppError::Drive)?;
        if current.id != file.id
            || current.name != file.name
            || current.parents != file.parents
            || !matches!(&current.kind,ItemKind::File{size,..} if *size==file.size)
            || version_of(&current) != file.version
        {
            return Ok(false);
        }
        let policy = self.settings.load().map_err(AppError::Storage)?.temporary;
        let mut seen = HashSet::new();
        loop {
            let folder = current.kind == ItemKind::Folder;
            if !seen.insert(current.id.clone())
                || !policy.permits_provider(&current.name, &current.kind)
            {
                return Ok(false);
            }
            let parent = match current.parents.as_slice() {
                [] => return Ok(folder),
                [parent] => parent.clone(),
                _ => return Ok(false),
            };
            if self
                .index
                .local_names(&file.account, &parent)
                .map_err(AppError::Storage)?
                .get(&current.id)
                .is_some_and(|alias| !policy.permits(alias, folder))
            {
                return Ok(false);
            }
            current = self
                .drive
                .item(token, &parent)
                .await
                .map_err(AppError::Drive)?;
            if current.id != parent || current.kind != ItemKind::Folder {
                return Ok(false);
            }
        }
    }

    /// Downloads the blocks of `files` that are not cached yet. Returns the
    /// bytes downloaded.
    pub async fn download(
        &self,
        account: &Account,
        files: &[OfflineFile],
    ) -> Result<u64, AppError> {
        if files.iter().any(|file| file.account != account.id) {
            return Err(AppError::Storage(PortError::isolation()));
        }
        let token = self.tokens.access_token(account).await?;
        let mut downloaded = 0;
        for file in files {
            let blocks = file.size.div_ceil(self.block_size);
            let mut index = 0;
            while index < blocks {
                // Keep offline pins even while publication and fetching are filtered.
                let policy = self.settings.load().map_err(AppError::Storage)?.temporary;
                if file.protected
                    || !policy.permits_provider(
                        &file.name,
                        &ItemKind::File {
                            size: file.size,
                            md5: None,
                        },
                    )
                    || file.parents.iter().any(|parent| {
                        self.index
                            .local_names(&account.id, parent)
                            .map(|aliases| {
                                aliases
                                    .get(&file.id)
                                    .is_some_and(|name| !policy.permits(name, false))
                            })
                            .unwrap_or(true)
                    })
                {
                    break;
                }
                if self.cache.contains(&self.key(file, index)) {
                    index += 1;
                    continue;
                }
                if !self.permitted_chain(&token, file).await? {
                    break;
                }
                // A run of missing blocks, fetched in one request.
                let mut count = 1;
                while count < BLOCKS_PER_REQUEST
                    && index + count < blocks
                    && !self.cache.contains(&self.key(file, index + count))
                {
                    count += 1;
                }
                let data = self
                    .drive
                    .download_range(
                        &token,
                        &file.id,
                        index * self.block_size,
                        count * self.block_size,
                    )
                    .await
                    .map_err(AppError::Drive)?;
                let expected = (file.size - index * self.block_size).min(count * self.block_size);
                if data.len() as u64 != expected {
                    // Changed meanwhile; the next round fetches the new version.
                    break;
                }
                let block = usize::try_from(self.block_size).unwrap_or(usize::MAX);
                for (n, chunk) in data.chunks(block).enumerate() {
                    self.cache
                        .put(&self.key(file, index + n as u64), chunk)
                        .map_err(AppError::Storage)?;
                }
                downloaded += data.len() as u64;
                index += count;
            }
        }
        Ok(downloaded)
    }

    /// Empties the cache of streamed files, except what `accounts` keep
    /// offline. Nothing in Drive is touched; removed content is downloaded
    /// again when opened. Returns the bytes freed.
    pub async fn clear_cache(&self, accounts: &[Account]) -> Result<u64, AppError> {
        let settings = self.settings.load().map_err(AppError::Storage)?;
        if settings
            .offline
            .keys()
            .any(|id| !accounts.iter().any(|account| &account.id == id))
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        let mut keep = Vec::new();
        for account in accounts {
            keep.extend(
                self.files_for_snapshot(account, &settings)
                    .await?
                    .into_iter()
                    .map(|f| (f.account, f.id, f.version)),
            );
        }
        let _config = self.settings.begin_change().map_err(AppError::Storage)?;
        if self.settings.load().map_err(AppError::Storage)?.offline != settings.offline {
            return Err(AppError::Storage(PortError::isolation()));
        }
        self.cache.clear_except(&keep).map_err(AppError::Storage)
    }

    /// Bytes in the cache, and how many of them are offline items of `accounts`.
    pub async fn cache_usage(&self, accounts: &[Account]) -> Result<CacheUsage, AppError> {
        let mut offline = 0;
        for account in accounts {
            offline += self
                .status(account)
                .await?
                .iter()
                .map(|i| i.bytes_cached)
                .sum::<u64>();
        }
        Ok(CacheUsage {
            used: self.cache.usage(),
            offline,
        })
    }

    fn key(&self, file: &OfflineFile, index: u64) -> BlockKey {
        BlockKey {
            account: file.account.clone(),
            file: file.id.clone(),
            version: file.version.clone(),
            index,
        }
    }

    fn cached_bytes(&self, file: &OfflineFile) -> u64 {
        (0..file.size.div_ceil(self.block_size))
            .filter(|index| self.cache.contains(&self.key(file, *index)))
            .map(|index| (file.size - index * self.block_size).min(self.block_size))
            .sum()
    }

    async fn status_and_files(
        &self,
        account: &Account,
        settings: &Settings,
    ) -> Result<(Vec<OfflineItem>, Vec<OfflineFile>), AppError> {
        let ids: Vec<DriveItemId> = settings.offline_items(&account.id).cloned().collect();
        if ids.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let token = self.tokens.access_token(account).await?;
        let mut items = Vec::new();
        let mut all = Vec::new();
        let mut seen = HashSet::new();
        for id in ids {
            // Missing metadata can be a transient failure. Never interpret it as an unpin.
            let item = self
                .drive
                .item(&token, &id)
                .await
                .map_err(AppError::Drive)?;
            if item.id != id {
                return Err(AppError::Drive(PortError::isolation()));
            }
            let files = self.files_under(&token, &account.id, &item).await?;
            items.push(OfflineItem {
                account: account.id.clone(),
                issuing_token: token.clone(),
                files: files.len(),
                bytes_total: files.iter().map(|f| f.size).sum(),
                bytes_cached: files.iter().map(|f| self.cached_bytes(f)).sum(),
                item,
            });
            all.extend(files.into_iter().filter(|f| seen.insert(f.id.clone())));
        }
        token.check().await.map_err(AppError::Auth)?;
        Ok((items, all))
    }

    async fn files_under(
        &self,
        token: &AccessToken,
        account: &AccountId,
        item: &DriveItem,
    ) -> Result<Vec<OfflineFile>, AppError> {
        let mut files = Vec::new();
        // Keep pins for the entire tree. A protected ancestor prevents
        // fetching its descendants, even when their own names look normal.
        let policy = revolution_drive_domain::local_name::TemporaryFiles::default();
        let mut queue = VecDeque::from([(item.clone(), false)]);
        let mut seen = HashSet::new();
        while let Some((item, protected)) = queue.pop_front() {
            if !seen.insert(item.id.clone()) {
                return Err(AppError::Drive(PortError::isolation()));
            }
            match &item.kind {
                ItemKind::File { size, .. } => files.push(OfflineFile {
                    parents: item.parents.clone(),
                    name: item.name.clone(),
                    protected,
                    account: account.clone(),
                    version: version_of(&item),
                    size: *size,
                    id: item.id,
                }),
                ItemKind::Folder => {
                    let children = self
                        .drive
                        .children(token, &item.id)
                        .await
                        .map_err(AppError::Drive)?;
                    let protected = protected
                        || !policy.permits_provider(&item.name, &ItemKind::Folder)
                        || item.parents.iter().any(|parent| {
                            self.index
                                .local_names(account, parent)
                                .map(|aliases| {
                                    aliases
                                        .get(&item.id)
                                        .is_some_and(|n| !policy.permits(n, true))
                                })
                                .unwrap_or(true)
                        });
                    queue.extend(children.into_iter().map(|child| (child, protected)));
                }
                // Google Docs' shortcuts are generated: nothing to download.
                _ => {}
            }
        }
        Ok(files)
    }

    /// The Drive item at a path relative to the account folder, following the
    /// same naming as the streamed tree, with the names its mount recorded.
    async fn resolve(
        &self,
        account: &Account,
        path: &Path,
    ) -> Result<(AccessToken, DriveItem, Vec<FolderNames>), AppError> {
        let mut bindings = Vec::new();
        let not_found = || {
            AppError::Drive(PortError::new(format!(
                "not in this Google Drive: {}",
                path.display()
            )))
        };
        // A lexical prefix identifies the account, so never discard a
        // parent step or an unrepresentable name from the remainder.
        // Validate the entire path before asking for a credential.
        let invalid = || AppError::Storage(PortError::isolation());
        let parts = path
            .components()
            .map(|component| match component {
                Component::Normal(name) => name
                    .to_str()
                    .filter(|s| !s.contains('\0'))
                    .ok_or_else(invalid),
                _ => Err(invalid()),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut parts = parts.into_iter();
        let top = parts.next().ok_or_else(invalid)?;
        let settings = self.settings.load().map_err(AppError::Storage)?;
        let token = self.tokens.access_token(account).await?;
        let shared_before = if top == settings.shared_drives_folder {
            self.index
                .local_names(&account.id, &DriveItemId::new(SHARED_DRIVES_NAMES))
                .map_err(AppError::Storage)?
        } else {
            HashMap::new()
        };
        let drives = self
            .drive
            .fresh_drives(&token)
            .await
            .map_err(AppError::Drive)?;
        let root = if top == settings.my_drive_folder {
            drives
                .iter()
                .find(|d| d.kind == DriveKind::MyDrive)
                .map(|d| d.root.clone())
        } else if top == settings.shared_drives_folder {
            let name = parts.next().ok_or_else(not_found)?;
            let shared: Vec<(DriveItemId, String)> = drives
                .iter()
                .filter_map(|d| match &d.kind {
                    DriveKind::Shared { name } => {
                        Some((d.root.clone(), local_name(name, &ItemKind::Folder)))
                    }
                    DriveKind::MyDrive => None,
                })
                .collect();
            let recorded = shared_before;
            let names = assign_names_keeping(shared.iter().map(|(id, n)| (id, n.clone())), |id| {
                recorded.get(id).cloned()
            });
            if names.len() != shared.len() {
                return Err(invalid());
            }
            bindings.push(FolderNames {
                folder: DriveItemId::new(SHARED_DRIVES_NAMES),
                expected: recorded,
                assigned: names.clone().into_iter().collect(),
            });
            names.into_iter().find(|(_, n)| n == name).map(|(id, _)| id)
        } else {
            None
        };
        let mut current = self
            .drive
            .item(&token, &root.ok_or_else(not_found)?)
            .await
            .map_err(AppError::Drive)?;
        for name in parts {
            let recorded = self
                .index
                .local_names(&account.id, &current.id)
                .map_err(AppError::Storage)?;
            let children = self
                .drive
                .fresh_children(&token, &current.id)
                .await
                .map_err(AppError::Drive)?;
            let mut ids = HashSet::new();
            if children.iter().any(|i| {
                i.id.as_str().is_empty() || !ids.insert(&i.id) || !i.parents.contains(&current.id)
            }) {
                return Err(invalid());
            }
            let mut visible = HashSet::new();
            let names = assign_names_keeping(
                children.iter().filter_map(|i| {
                    if matches!(
                        i.kind,
                        ItemKind::Folder | ItemKind::File { .. } | ItemKind::GoogleDoc { .. }
                    ) {
                        visible.insert(&i.id);
                        Some((&i.id, local_name(&i.name, &i.kind)))
                    } else {
                        // A hidden ID may reserve its existing name but is never a pin target.
                        recorded.get(&i.id).cloned().map(|name| (&i.id, name))
                    }
                }),
                |id| recorded.get(id).cloned(),
            );
            bindings.push(FolderNames {
                folder: current.id.clone(),
                expected: recorded,
                assigned: names.clone().into_iter().collect(),
            });
            let id = names
                .into_iter()
                .find(|(id, n)| n == name && visible.contains(id))
                .map(|(id, _)| id)
                .ok_or_else(not_found)?;
            current = children
                .into_iter()
                .find(|i| i.id == id)
                .ok_or_else(not_found)?;
        }
        Ok((token, current, bindings))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::use_cases::fakes::{
        FakeAuth, FakeDrive, InMemoryBlocks, InMemoryCredentials, InMemoryIndex, InMemorySettings,
        account,
    };

    struct World {
        ana: Account,
        tokens: TokenProvider<FakeAuth, InMemoryCredentials>,
        drive: FakeDrive,
        cache: InMemoryBlocks,
        settings: InMemorySettings,
        index: InMemoryIndex,
    }

    fn world() -> World {
        let ana = account("1", "ana@x.com");
        let settings = InMemorySettings::default();
        settings.update(|s| s.set_mode(&ana.id, revolution_drive_domain::SyncMode::Stream));
        World {
            tokens: TokenProvider::new(
                FakeAuth::default(),
                InMemoryCredentials::with_token("1", FakeAuth::REFRESH_TOKEN),
            ),
            drive: FakeDrive::new(ana.clone())
                .with_folder("root", "docs", "Docs")
                .with_content("docs", "a", "a.txt", "0123456789abcdefghij")
                .with_folder("docs", "sub", "Sub")
                .with_content("sub", "b", "b.txt", "beta")
                .with_content("root", "c", "c.txt", "gamma"),
            ana,
            cache: InMemoryBlocks::default(),
            settings,
            index: InMemoryIndex::default(),
        }
    }

    impl World {
        fn offline(
            &self,
        ) -> Offline<
            '_,
            FakeAuth,
            InMemoryCredentials,
            FakeDrive,
            InMemoryBlocks,
            InMemorySettings,
            InMemoryIndex,
        > {
            Offline::new(
                &self.tokens,
                &self.drive,
                &self.cache,
                &self.settings,
                &self.index,
                8,
            )
        }
    }

    #[tokio::test]
    async fn ambiguous_offline_paths_never_select_an_account_or_change_pins() {
        use crate::ports::RefreshToken;
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let w = world();
        let other = account("2", "other@example.invalid");
        w.tokens
            .credentials()
            .store(&other.id, &RefreshToken::new(FakeAuth::REFRESH_TOKEN))
            .await
            .unwrap();
        w.settings.update(|s| {
            for a in [&w.ana, &other] {
                s.set_mode(&a.id, revolution_drive_domain::SyncMode::Stream);
                s.offline
                    .insert(a.id.clone(), [DriveItemId::new("docs")].into());
            }
        });
        let before = w.settings.load().unwrap();
        let offline = w.offline();
        for a in [&w.ana, &other] {
            for path in [
                Path::new("My Drive/Docs/.."),
                Path::new("My Drive/Docs/../../../account-32/My Drive/Docs"),
                Path::new("../account-31/My Drive/Docs"),
                Path::new("My Drive/Docs/../Sub/b.txt"),
                Path::new("/My Drive/Docs"),
                Path::new(OsStr::from_bytes(b"My Drive/Docs/\xff")),
                Path::new(""),
            ] {
                for result in [
                    offline.remove_path(a, path).await,
                    offline.add(a, path).await,
                ] {
                    assert!(matches!(result,Err(AppError::Storage(e)) if e.is_isolation()));
                    assert_eq!(w.settings.load().unwrap(), before);
                }
            }
        }
        assert_eq!(w.tokens.auth().refresh_count(), 0);
        assert_eq!(w.drive.children_calls.load(Ordering::Relaxed), 0);
        assert!(w.drive.requests().is_empty());
    }

    #[tokio::test]
    async fn t05_protected_ancestors_and_long_names_never_fetch_content() {
        for enabled in [false, true] {
            let w = world();
            w.drive.rename("sub", "cache.revolution-drive-part");
            w.drive
                .rename("a", &format!("{}.revolution-drive-part", "x".repeat(240)));
            w.settings.update(|s| {
                s.temporary.enabled = enabled;
                s.offline
                    .insert(w.ana.id.clone(), [DriveItemId::new("docs")].into());
            });
            let offline = w.offline();
            let files = offline.files(&w.ana).await.unwrap();
            assert_eq!(files.len(), 2);
            assert_eq!(offline.download(&w.ana, &files).await.unwrap(), 0);
            assert!(files.iter().all(|f| offline.cached_bytes(f) == 0));
            assert_eq!(offline.files(&w.ana).await.unwrap(), files);
            w.settings.update(|s| {
                s.offline
                    .insert(w.ana.id.clone(), [DriveItemId::new("b")].into());
            });
            let direct = offline.files(&w.ana).await.unwrap();
            assert_eq!(direct.len(), 1);
            assert_eq!(offline.download(&w.ana, &direct).await.unwrap(), 0);
            assert_eq!(w.drive.range_calls.load(Ordering::Relaxed), 0);
        }
    }

    #[tokio::test]
    async fn adds_items_by_their_local_path() {
        let w = world();

        let docs = w
            .offline()
            .add(&w.ana, Path::new("My Drive/Docs"))
            .await
            .unwrap();
        let b = w
            .offline()
            .add(&w.ana, Path::new("My Drive/Docs/Sub/b.txt"))
            .await
            .unwrap();

        assert_eq!((docs.id.as_str(), b.id.as_str()), ("docs", "b"));
        let settings = w.settings.load().unwrap();
        let ids: Vec<_> = settings
            .offline_items(&w.ana.id)
            .map(ToString::to_string)
            .collect();
        assert_eq!(ids, ["b", "docs"]);
        assert!(
            w.offline()
                .add(&w.ana, Path::new("My Drive/nope.txt"))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn downloads_everything_under_a_folder_once() {
        let w = world();
        w.offline()
            .add(&w.ana, Path::new("My Drive/Docs"))
            .await
            .unwrap();

        let files = w.offline().files(&w.ana).await.unwrap();
        let downloaded = w.offline().download(&w.ana, &files).await.unwrap();

        assert_eq!(files.len(), 2);
        assert_eq!(downloaded, 24);
        let status = w.offline().status(&w.ana).await.unwrap();
        assert!(status[0].complete(), "{status:?}");
        let calls = w.drive.range_calls.load(Ordering::Relaxed);
        assert_eq!(w.offline().download(&w.ana, &files).await.unwrap(), 0);
        assert_eq!(
            w.drive.range_calls.load(Ordering::Relaxed),
            calls,
            "nothing fetched again"
        );
    }

    #[tokio::test]
    async fn a_changed_file_is_fetched_again_at_its_new_version() {
        let w = world();
        w.offline()
            .add(&w.ana, Path::new("My Drive/c.txt"))
            .await
            .unwrap();
        let files = w.offline().files(&w.ana).await.unwrap();
        w.offline().download(&w.ana, &files).await.unwrap();

        w.drive.set_content("c", "gamma v2");
        let files = w.offline().files(&w.ana).await.unwrap();

        assert!(!w.offline().status(&w.ana).await.unwrap()[0].complete());
        assert_eq!(w.offline().download(&w.ana, &files).await.unwrap(), 8);
    }

    #[tokio::test]
    async fn the_streamed_folder_reads_offline_files_without_the_network() {
        use crate::streaming::{ROOT, StreamConfig, StreamState, StreamingDrive};
        use crate::use_cases::fakes::InMemoryStaging;

        let w = world();
        w.offline()
            .add(&w.ana, Path::new("My Drive/Docs"))
            .await
            .unwrap();
        let files = w.offline().files(&w.ana).await.unwrap();
        w.offline().download(&w.ana, &files).await.unwrap();
        let calls = w.drive.range_calls.load(Ordering::Relaxed);

        let state = StreamState::new(StreamConfig {
            block_size: 8,
            ..StreamConfig::default()
        });
        let staging = InMemoryStaging::default();
        let fs = StreamingDrive::new(
            &w.tokens,
            &w.drive,
            &w.cache,
            &w.settings,
            &staging,
            &state,
            &w.ana,
            String::new(),
        );
        let mut dir = ROOT;
        for name in ["My Drive", "Docs", "a.txt"] {
            dir = fs.lookup(dir, name).await.unwrap().unwrap().attr.id;
        }

        assert_eq!(fs.read(dir, 0, 100).await.unwrap(), b"0123456789abcdefghij");
        assert_eq!(w.drive.range_calls.load(Ordering::Relaxed), calls);
    }

    #[tokio::test]
    async fn interleaved_unpin_and_repin_keeps_both_accounts_offline() {
        use crate::ports::RefreshToken;
        let mut w = world();
        let b = account("2", "b@example.invalid");
        w.tokens
            .credentials()
            .store(&b.id, &RefreshToken::new(FakeAuth::REFRESH_TOKEN))
            .await
            .unwrap();
        let selected = DriveItemId::new("c");
        w.settings.update(|s| {
            s.offline
                .insert(w.ana.id.clone(), [DriveItemId::new("a")].into());
            s.offline.insert(
                b.id.clone(),
                [DriveItemId::new("b"), selected.clone()].into(),
            );
        });
        let initial = w.settings.load().unwrap();
        let accounts = [w.ana.clone(), b.clone()];
        for account in &accounts {
            let files = w.offline().files(account).await.unwrap();
            w.offline().download(account, &files).await.unwrap();
        }
        let bytes = w.cache.usage();
        assert_eq!(bytes, 29);
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        w.drive.metadata_barrier = Some(barrier.clone());
        let offline = w.offline();
        let interleave = async {
            // A is awaiting its first metadata reply.
            barrier.wait().await;
            w.settings.update(|s| {
                s.offline.get_mut(&b.id).unwrap().remove(&selected);
            });
            barrier.wait().await;
            // B is awaiting its first reply. Restore the original snapshot.
            barrier.wait().await;
            w.settings.save(&initial).unwrap();
            barrier.wait().await;
            // Release the remaining metadata request if the snapshot was complete.
            loop {
                barrier.wait().await;
            }
        };
        let freed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::select! {
                result = offline.clear_cache(&accounts) => result.unwrap(),
                () = interleave => unreachable!(),
            }
        })
        .await
        .unwrap();
        assert_eq!(w.settings.load().unwrap(), initial);
        assert_eq!(freed, 0);
        assert_eq!(w.cache.usage(), bytes);
        w.drive.metadata_barrier = None;
        for account in &accounts {
            assert!(
                w.offline()
                    .status(account)
                    .await
                    .unwrap()
                    .iter()
                    .all(OfflineItem::complete)
            );
        }
    }

    #[tokio::test]
    async fn clearing_the_cache_keeps_offline_items() {
        use crate::streaming::{ROOT, StreamConfig, StreamState, StreamingDrive};
        use crate::use_cases::fakes::InMemoryStaging;

        let w = world();
        w.offline()
            .add(&w.ana, Path::new("My Drive/Docs/Sub"))
            .await
            .unwrap();
        let files = w.offline().files(&w.ana).await.unwrap();
        w.offline().download(&w.ana, &files).await.unwrap();
        // Something read while streaming, not kept offline.
        let state = StreamState::new(StreamConfig {
            block_size: 8,
            ..StreamConfig::default()
        });
        let staging = InMemoryStaging::default();
        let fs = StreamingDrive::new(
            &w.tokens,
            &w.drive,
            &w.cache,
            &w.settings,
            &staging,
            &state,
            &w.ana,
            String::new(),
        );
        let c = fs
            .lookup(
                fs.lookup(ROOT, "My Drive").await.unwrap().unwrap().attr.id,
                "c.txt",
            )
            .await
            .unwrap()
            .unwrap();
        fs.read(c.attr.id, 0, 100).await.unwrap();
        let usage = w
            .offline()
            .cache_usage(std::slice::from_ref(&w.ana))
            .await
            .unwrap();
        assert_eq!((usage.used, usage.offline), (9, 4));

        let freed = w
            .offline()
            .clear_cache(std::slice::from_ref(&w.ana))
            .await
            .unwrap();

        assert_eq!(freed, 5);
        assert!(
            w.offline().status(&w.ana).await.unwrap()[0].complete(),
            "offline item untouched"
        );
    }

    #[tokio::test]
    async fn delayed_metadata_cannot_restore_disconnected_selections_or_pins() {
        use crate::ports::AccountRepository;
        use crate::use_cases::fakes::{FakeFileSystem, InMemoryAccounts, InMemorySyncState};
        use crate::use_cases::{ChangeSelection, RemoveAccount};
        for pin in [true, false] {
            let mut w = world();
            let b = account("2", "b@example.invalid");
            let accounts = InMemoryAccounts::with([w.ana.clone(), b.clone()]);
            let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
            w.drive.metadata_barrier = Some(barrier.clone());
            let before = InMemorySettings::default().load().unwrap();
            if !pin {
                w.settings.save(&before).unwrap();
            }
            let delayed = async {
                if pin {
                    w.offline()
                        .add(&w.ana, Path::new("My Drive"))
                        .await
                        .map(|_| ())
                } else {
                    ChangeSelection::new(
                        &w.tokens,
                        &w.drive,
                        &w.settings,
                        &FakeFileSystem::default(),
                        &InMemorySyncState::default(),
                    )
                    .select(&w.ana, &DriveItemId::new("docs"))
                    .await
                }
            };
            let disconnect = async {
                barrier.wait().await;
                RemoveAccount::new(
                    &w.tokens,
                    &accounts,
                    &w.settings,
                    &w.index,
                    &InMemorySyncState::default(),
                )
                .disconnect(&w.ana)
                .await
                .unwrap();
                barrier.wait().await;
            };
            let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::join!(delayed, disconnect)
            })
            .await
            .unwrap();
            assert!(matches!(result,Err(AppError::Auth(e)) if e.is_revoked()));
            assert_eq!(before, w.settings.load().unwrap());
            assert_eq!(accounts.list().unwrap(), std::slice::from_ref(&b));
            assert_eq!(w.offline().clear_cache(&[b]).await.unwrap(), 0);
            assert!(w.drive.requests().is_empty());
        }
    }

    #[tokio::test]
    async fn responses_for_the_previous_mode_cannot_restore_selections_or_pins() {
        use crate::use_cases::ChangeSelection;
        use crate::use_cases::fakes::{FakeFileSystem, InMemorySyncState};
        use revolution_drive_domain::SyncMode;
        for pin in [true, false] {
            let mut w = world();
            if !pin {
                w.settings
                    .update(|s| s.set_mode(&w.ana.id, SyncMode::Mirror));
            }
            let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
            w.drive.metadata_barrier = Some(barrier.clone());
            let request = async {
                if pin {
                    w.offline()
                        .add(&w.ana, Path::new("My Drive"))
                        .await
                        .map(|_| ())
                } else {
                    ChangeSelection::new(
                        &w.tokens,
                        &w.drive,
                        &w.settings,
                        &FakeFileSystem::default(),
                        &InMemorySyncState::default(),
                    )
                    .select(&w.ana, &DriveItemId::new("docs"))
                    .await
                }
            };
            let change = async {
                barrier.wait().await;
                w.settings.update(|s| {
                    s.set_mode(
                        &w.ana.id,
                        if pin {
                            SyncMode::Mirror
                        } else {
                            SyncMode::Stream
                        },
                    )
                });
                barrier.wait().await;
            };
            let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::join!(request, change)
            })
            .await
            .unwrap();
            assert!(matches!(result,Err(AppError::Storage(e)) if e.is_isolation()));
            let after = w.settings.load().unwrap();
            assert!(after.offline.is_empty() && after.selections.is_empty());
            assert!(w.drive.requests().is_empty());
        }
    }

    #[tokio::test]
    async fn stale_unpin_cannot_change_a_new_session() {
        use crate::ports::{AccountRepository, RefreshToken};
        use crate::use_cases::RemoveAccount;
        use crate::use_cases::fakes::{InMemoryAccounts, InMemorySyncState};
        let mut w = world();
        let path = Path::new("My Drive");
        let accounts = InMemoryAccounts::with([w.ana.clone()]);
        w.offline().add(&w.ana, path).await.unwrap();
        let row = w.offline().status(&w.ana).await.unwrap().pop().unwrap();
        let before = w.settings.load().unwrap();
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        w.drive.metadata_barrier = Some(barrier.clone());
        let offline = w.offline();
        let relink = async {
            barrier.wait().await;
            RemoveAccount::new(
                &w.tokens,
                &accounts,
                &w.settings,
                &w.index,
                &InMemorySyncState::default(),
            )
            .disconnect(&w.ana)
            .await
            .unwrap();
            accounts.save(&w.ana).unwrap();
            w.tokens
                .credentials()
                .store(&w.ana.id, &RefreshToken::new(FakeAuth::REFRESH_TOKEN))
                .await
                .unwrap();
            w.settings.save(&before).unwrap();
            barrier.wait().await;
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(offline.remove_path(&w.ana, path), relink)
        })
        .await
        .unwrap();
        assert!(matches!(result, Err(AppError::Auth(e)) if e.is_revoked()));
        assert!(offline.remove(&w.ana, &row).await.is_err());
        assert!(
            offline
                .remove(&account("2", "b@example.invalid"), &row)
                .await
                .is_err()
        );
        assert_eq!(before, w.settings.load().unwrap());
        assert!(w.drive.requests().is_empty());
    }

    #[tokio::test]
    async fn foreign_offline_batch_is_rejected_before_fetching_any_block() {
        let w = world();
        let offline = w.offline();
        offline
            .add(&w.ana, Path::new("My Drive/Docs"))
            .await
            .unwrap();
        let mut files = offline.files(&w.ana).await.unwrap();
        assert_eq!(files.len(), 2);
        files[1].account = AccountId::new("other");
        assert!(offline.download(&w.ana, &files).await.is_err());
        assert_eq!(w.drive.range_calls.load(Ordering::Relaxed), 0);
        assert_eq!(w.cache.usage(), 0);
    }

    #[tokio::test]
    async fn incomplete_pinned_subfolder_preserves_all_cached_descendants() {
        let w = world();
        let offline = w.offline();
        offline
            .add(&w.ana, Path::new("My Drive/Docs"))
            .await
            .unwrap();
        let files = offline.files(&w.ana).await.unwrap();
        assert_eq!(files.len(), 2);
        offline.download(&w.ana, &files).await.unwrap();
        assert_eq!(w.cache.usage(), 24);
        w.drive.fail_listing("sub");
        assert!(
            offline
                .clear_cache(std::slice::from_ref(&w.ana))
                .await
                .is_err()
        );
        assert_eq!(w.cache.usage(), 24);
        for file in files {
            assert_eq!(offline.cached_bytes(&file), file.size);
        }
        assert!(w.drive.requests().is_empty());
    }

    #[tokio::test]
    async fn incomplete_pin_listing_does_not_clear_saved_blocks() {
        let w = world();
        let offline = w.offline();
        offline
            .add(&w.ana, Path::new("My Drive/c.txt"))
            .await
            .unwrap();
        let files = offline.files(&w.ana).await.unwrap();
        offline.download(&w.ana, &files).await.unwrap();
        assert!(offline.clear_cache(&[]).await.is_err());
        w.drive.remove("c");
        assert!(
            offline
                .clear_cache(std::slice::from_ref(&w.ana))
                .await
                .is_err()
        );
        assert_eq!(
            w.cache.get(&offline.key(&files[0], 0)).unwrap().unwrap(),
            b"gamma"
        );
    }

    #[tokio::test]
    async fn removing_forgets_the_item() {
        let w = world();
        let c = w
            .offline()
            .add(&w.ana, Path::new("My Drive/c.txt"))
            .await
            .unwrap();
        let row = w.offline().status(&w.ana).await.unwrap().pop().unwrap();
        assert_eq!(row.item.id, c.id);
        w.offline().remove(&w.ana, &row).await.unwrap();
        assert!(w.offline().files(&w.ana).await.unwrap().is_empty());
    }
}
