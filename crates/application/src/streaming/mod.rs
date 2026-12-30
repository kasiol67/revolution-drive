//! Streaming: an account's whole Drive shown as a folder tree whose file
//! contents are fetched only when read, in blocks kept in a cache.
//!
//! This is the logic behind the virtual filesystem; the FUSE adapter only
//! translates kernel requests into these calls. Writes (see `write.rs`) go
//! to a staging area first and are uploaded when the file is closed.
//!
//! Same-name siblings are numbered (`report (2).txt`), and each keeps the
//! name it is shown under while that name still fits (`assign_names_keeping`),
//! so siblings joining or leaving never give a path to another file: a
//! program saving by path would otherwise write into that other file. The
//! full set of assignments is persisted before showing a listing
//! (`DriveService::set_local_names`), so they stay after a restart and
//! `Offline` resolves paths the same way.

mod index;
mod trash_dir;
mod write;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use revolution_drive_domain::local_name::{
    assign_names_keeping, google_doc_shortcut, is_variant, local_name,
};
use revolution_drive_domain::{Account, DriveItem, DriveItemId, DriveKind, ItemKind};

use crate::ports::{
    Authenticator, BlockCache, BlockKey, CredentialStore, DriveService, PortError,
    SettingsRepository, StagedFile, StagedTarget, StagingArea,
};
use crate::{AppError, TokenProvider};

pub use index::{IndexUpdate, IndexedDrive, REBUILD_INTERVAL, UpdateIndex};
pub use write::UploadOutcome;

/// Identifies a node for the lifetime of a mount (the FUSE inode number).
pub type NodeId = u64;

/// The account folder itself.
pub const ROOT: NodeId = 1;

/// Where the local names of shared drives are recorded in the index, in place
/// of a folder id (never a Drive id: those have no colon).
pub(crate) const SHARED_DRIVES_NAMES: &str = ":shared-drives";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    Dir,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeAttr {
    pub id: NodeId,
    pub kind: NodeKind,
    pub size: u64,
    pub modified: SystemTime,
    /// Only the owner may enter it (the desktop trash requires that).
    pub private: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub attr: NodeAttr,
}

/// Why a filesystem request failed; the FUSE adapter turns it into an errno.
#[derive(Debug)]
pub enum StreamError {
    NotFound,
    /// The item exists but the user may not do that (e.g. editing a Google
    /// Doc's shortcut, deleting someone else's file in a shared drive).
    NotPermitted,
    NotEmpty,
    IsDir,
    NotDir,
    Failed(AppError),
}

impl From<AppError> for StreamError {
    fn from(error: AppError) -> Self {
        Self::Failed(error)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct StreamConfig {
    /// How long a folder listing is trusted before asking Drive again. An
    /// older one is still shown at once, and refreshed in the background.
    pub listing_ttl: Duration,
    /// Content is fetched and cached in blocks of this many bytes.
    pub block_size: u64,
    /// While a file is read sequentially, a missing block is fetched together
    /// with the next ones, up to this many, in a single request.
    pub readahead_blocks: u64,
    /// New files are uploaded once unchanged for this long, not on every
    /// close: programs often close a file more than once while creating it,
    /// and save through a temporary file they rename over the original.
    pub new_file_quiet: Duration,
    /// After a failed upload (e.g. offline), wait this long before retrying.
    pub retry_backoff: Duration,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            listing_ttl: Duration::from_secs(30),
            block_size: 1 << 20,
            readahead_blocks: 8,
            new_file_quiet: Duration::from_secs(2),
            retry_backoff: Duration::from_secs(60),
        }
    }
}

#[derive(Debug, Clone)]
enum Content {
    /// The account folder: My Drive and, if any, the shared drives folder.
    Root,
    SharedDrives,
    Folder(DriveItemId),
    File {
        id: DriveItemId,
        size: u64,
        version: String,
    },
    /// A Google Doc, shown as its generated `.html` shortcut.
    Shortcut {
        id: DriveItemId,
        bytes: Vec<u8>,
    },
    /// Content held in the staging area (being edited, or not uploaded yet).
    Staged(String),
    /// A folder that exists only on this computer: the desktop trash
    /// (`.Trash-<uid>` with `files/` and `info/`), see `trash_dir.rs`.
    Local(LocalDir),
    /// A desktop trash description (`info/*.trashinfo`), kept in memory.
    TrashInfo(Vec<u8>),
    /// Something moved to the desktop trash, i.e. to the Drive trash.
    Trashed {
        selected: Box<revolution_drive_domain::TrashedItem>,
        dir: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalDir {
    Trash,
    TrashFiles,
    TrashInfo,
    /// An empty folder some trash implementations create in `files/` before
    /// renaming the trashed folder over it.
    Placeholder,
}

#[derive(Debug, Clone)]
struct Node {
    content: Content,
    modified: SystemTime,
}

/// A staged file, as this mount knows it.
#[derive(Debug, Clone)]
struct Staging {
    file: StagedFile,
    len: u64,
    /// Bumped by every write; the content is uploaded when it differs from
    /// `uploaded`, so writes during an upload are not lost.
    generation: u64,
    uploaded: u64,
    /// Last write, for `new_file_quiet`.
    changed: Instant,
    /// Set after a failed upload, for `retry_backoff`.
    retry_after: Option<Instant>,
}

impl Staging {
    fn dirty(&self) -> bool {
        self.generation != self.uploaded
    }
}

#[derive(Default)]
struct Table {
    nodes: HashMap<NodeId, Node>,
    observed: HashMap<NodeId, DriveItem>,
    /// Withdrawn observations still identify old handles for filtering.
    /// No mutation may use them, even if a later listing reuses the Drive ID.
    withdrawn: HashMap<NodeId, DriveItem>,
    read_only_stages: HashSet<String>,
    /// (parent, what the child is) → node, so a node keeps its id when its
    /// folder is listed again, even if it was renamed.
    by_key: HashMap<(NodeId, String), NodeId>,
    /// The name each node was last shown under, which it keeps while it
    /// still fits (also once its folder's listing is forgotten).
    shown: HashMap<NodeId, String>,
    listings: HashMap<NodeId, Listing>,
    /// Folders to list in the background (see `refresh_next`): stale ones
    /// shown first, then those listed ahead of being opened.
    refresh: VecDeque<NodeId>,
    /// Only changes to this directory or a full rebuild supersede a fetch.
    rebuilt: u64,
    revisions: HashMap<NodeId, u64>,
    /// Where the last read of each file ended, to recognize sequential reads.
    read_ends: HashMap<NodeId, u64>,
    /// Reserved until the provider returns or the request is cancelled.
    retiring: std::collections::HashSet<DriveItemId>,
    staged: HashMap<String, Staging>,
    /// Drive files being edited → their staging key.
    staged_by_drive: HashMap<DriveItemId, String>,
    /// Uploads in flight: staging key → the Drive file it updates, if any.
    /// Kept apart from `staged`, as a staged file can be deleted or replaced
    /// while it uploads.
    uploading: HashMap<String, Option<DriveItemId>>,
    /// Children that exist only on this computer, per folder.
    local_children: HashMap<NodeId, Vec<(String, NodeId)>>,
    next: NodeId,
}

/// Children of a listed folder, with their names.
#[derive(Debug, Clone)]
struct Listing {
    at: Instant,
    children: Vec<(String, NodeId)>,
    /// Whether its subfolders were queued to be listed ahead.
    expanded: bool,
}

impl Table {
    fn check_stage(&self, key: &str) -> Result<(), StreamError> {
        if self.read_only_stages.contains(key)
            || self.staged.get(key).is_some_and(|s| match &s.file.target {
                StagedTarget::Existing { id, .. } => self.retiring.contains(id),
                StagedTarget::New { parent } => self.retiring.contains(parent),
            })
        {
            return Err(StreamError::NotPermitted);
        }
        Ok(())
    }

    fn attr(&self, id: NodeId) -> Option<NodeAttr> {
        let node = self.nodes.get(&id)?;
        let private = matches!(node.content, Content::Local(_));
        let (kind, size, modified) = match &node.content {
            Content::Root | Content::SharedDrives | Content::Folder(_) | Content::Local(_) => {
                (NodeKind::Dir, 0, node.modified)
            }
            Content::TrashInfo(bytes) => (NodeKind::File, bytes.len() as u64, node.modified),
            Content::Trashed { dir: true, .. } => (NodeKind::Dir, 0, node.modified),
            Content::Trashed { dir: false, .. } => (NodeKind::File, 0, node.modified),
            Content::File { size, .. } => (NodeKind::File, *size, node.modified),
            Content::Shortcut { bytes, .. } => (NodeKind::File, bytes.len() as u64, node.modified),
            Content::Staged(key) => {
                let staging = self.staged.get(key)?;
                (NodeKind::File, staging.len, staging.file.modified)
            }
        };
        Some(NodeAttr {
            id,
            kind,
            size,
            modified,
            private,
        })
    }

    fn content(&self, id: NodeId) -> Option<Content> {
        self.nodes.get(&id).map(|n| n.content.clone())
    }

    /// The node for `key` under `dir`, created if new.
    fn node_for(&mut self, dir: NodeId, key: String) -> NodeId {
        if let Some(id) = self.by_key.get(&(dir, key.clone()))
            && !self.withdrawn.contains_key(id)
        {
            return *id;
        }
        let id = self.next;
        self.next += 1;
        self.by_key.insert((dir, key), id);
        id
    }

    /// Where the node of a staged file is, if it was listed.
    fn node_of_staged(&self, key: &str) -> Option<NodeId> {
        self.nodes
            .iter()
            .find(|(_, node)| matches!(&node.content, Content::Staged(k) if k == key))
            .map(|(id, _)| *id)
    }

    fn visible(&self, node: NodeId) -> Option<&DriveItem> {
        self.observed
            .get(&node)
            .or_else(|| self.withdrawn.get(&node))
    }

    /// Revocation must work even when publication is forbidden. Keep the
    /// old handle and listing readable, but discard responses already in flight.
    fn withdraw(&mut self, ids: &[DriveItemId]) {
        if ids.is_empty() {
            return;
        }
        let retired: Vec<_> = self
            .observed
            .extract_if(|_, item| ids.binary_search(&item.id).is_ok())
            .collect();
        let mut affected = HashSet::new();
        for (node, item) in retired {
            affected.extend(item.parents.iter().cloned());
            self.supersede(node);
            if let Some(Node {
                content: Content::Staged(key),
                ..
            }) = self.nodes.get(&node)
            {
                self.read_only_stages.insert(key.clone());
                self.staged_by_drive.remove(&item.id);
            }
            self.withdrawn.insert(node, item);
        }
        let parents: Vec<_> = self
            .nodes
            .iter()
            .filter_map(|(node, n)| match &n.content {
                Content::Folder(folder) if affected.contains(folder) => Some(*node),
                _ => None,
            })
            .collect();
        for parent in parents {
            self.supersede(parent);
        }
    }

    fn generation(&self, dir: NodeId) -> (u64, u64) {
        (
            self.rebuilt,
            self.revisions.get(&dir).copied().unwrap_or_default(),
        )
    }

    fn supersede(&mut self, dir: NodeId) {
        *self.revisions.entry(dir).or_default() += 1;
    }

    /// Forgets a folder listing, so the next request asks Drive again.
    fn invalidate(&mut self, dir: NodeId) {
        self.listings.remove(&dir);
        self.supersede(dir);
    }

    fn invalidate_all(&mut self) {
        self.listings.clear();
        self.revisions.clear();
        self.rebuilt += 1;
    }

    /// Queues `dir` to be listed in the background; `urgent` ones go first.
    fn queue_refresh(&mut self, dir: NodeId, urgent: bool) {
        let queued = self.refresh.iter().position(|d| *d == dir);
        match (queued, urgent) {
            (Some(at), true) => {
                self.refresh.remove(at);
                self.refresh.push_front(dir);
            }
            (Some(_), false) => {}
            (None, true) => self.refresh.push_front(dir),
            (None, false) => self.refresh.push_back(dir),
        }
    }

    /// A folder's listing, even if stale (then queued to be refreshed). The
    /// first time it is shown, its subfolders not listed yet are queued, so
    /// they open at once.
    fn shown_listing(&mut self, dir: NodeId, ttl: Duration) -> Option<Vec<(String, NodeId)>> {
        let listing = self.listings.get_mut(&dir)?;
        let stale = listing.at.elapsed() >= ttl;
        let expand = !std::mem::replace(&mut listing.expanded, true);
        let children = listing.children.clone();
        if stale {
            self.queue_refresh(dir, true);
        }
        if expand {
            for (_, id) in &children {
                let folder = self.nodes.get(id).is_some_and(|n| {
                    matches!(n.content, Content::Folder(_) | Content::SharedDrives)
                });
                if folder && !self.listings.contains_key(id) {
                    self.queue_refresh(*id, false);
                }
            }
        }
        Some(children)
    }
}

/// What a mount remembers between requests. Shared by all of them.
pub struct StreamState {
    config: StreamConfig,
    /// Shown as the modification time of folders Drive gives none for.
    mounted_at: SystemTime,
    table: Mutex<Table>,
}

impl StreamState {
    pub fn new(config: StreamConfig) -> Self {
        let mounted_at = SystemTime::now();
        let mut table = Table {
            next: ROOT + 1,
            ..Table::default()
        };
        table.nodes.insert(
            ROOT,
            Node {
                content: Content::Root,
                modified: mounted_at,
            },
        );
        Self {
            config,
            mounted_at,
            table: Mutex::new(table),
        }
    }

    fn table(&self) -> std::sync::MutexGuard<'_, Table> {
        self.table.lock().expect("stream table poisoned")
    }

    /// Forgets the listings an index update made out of date, so they are
    /// listed again (from the index) when next asked for.
    pub fn index_changed(&self, update: &IndexUpdate) {
        let mut table = self.table();
        if update.rebuilt {
            table.invalidate_all();
            return;
        }
        let stale: Vec<NodeId> = table
            .nodes
            .iter()
            .filter(|(_, node)| match &node.content {
                Content::Folder(id) => update.folders.contains(id),
                Content::Root | Content::SharedDrives => update.drives_changed,
                _ => false,
            })
            .map(|(id, _)| *id)
            .collect();
        for dir in stale {
            table.invalidate(dir);
        }
    }
}

/// A synchronous publication. Fields drop in declaration order, so readers
/// can observe the entire change before an alarm can overtake it.
struct ViewUpdate<'a> {
    table: std::sync::MutexGuard<'a, Table>,
    _admission: Option<Box<dyn Send + Sync>>,
}

/// One request against a mounted account.
pub struct StreamingDrive<'a, A, C, D, K, S, G> {
    tokens: &'a TokenProvider<A, C>,
    drive: &'a D,
    cache: &'a K,
    settings: &'a S,
    staging: &'a G,
    state: &'a StreamState,
    account: &'a Account,
    /// Inserted in the names of conflict copies.
    conflict_label: String,
}

impl<'a, A, C, D, K, S, G> StreamingDrive<'a, A, C, D, K, S, G>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
    K: BlockCache,
    S: SettingsRepository,
    G: StagingArea,
{
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tokens: &'a TokenProvider<A, C>,
        drive: &'a D,
        cache: &'a K,
        settings: &'a S,
        staging: &'a G,
        state: &'a StreamState,
        account: &'a Account,
        conflict_label: String,
    ) -> Self {
        Self {
            tokens,
            drive,
            cache,
            settings,
            staging,
            state,
            account,
            conflict_label,
        }
    }

    fn admit_effect(&self) -> Result<Option<Box<dyn Send + Sync>>, AppError> {
        self.drive
            .journal()
            .map(|j| j.begin_effect())
            .transpose()
            .map_err(AppError::Storage)
    }

    fn begin_view_update(&self) -> Result<ViewUpdate<'_>, AppError> {
        Ok(ViewUpdate {
            table: self.state.table(),
            _admission: self.admit_effect()?,
        })
    }

    /// `None` for ids this mount never handed out.
    pub fn attr(&self, id: NodeId) -> Option<NodeAttr> {
        self.state.table().attr(id)
    }

    pub async fn list(&self, dir: NodeId) -> Result<Vec<Entry>, StreamError> {
        let local_dir = matches!(self.state.table().content(dir), Some(Content::Local(_)));
        let children = if local_dir {
            Vec::new()
        } else {
            let ttl = self.state.config.listing_ttl;
            let (shown, generation) = {
                let mut table = self.state.table();
                (table.shown_listing(dir, ttl), table.generation(dir))
            };
            match shown {
                Some(children) => children,
                None => {
                    if self.drive.journal().is_some_and(|j| j.stop_transfer()) {
                        return Err(StreamError::NotPermitted);
                    }
                    let fetched = self.fetch_children(dir).await?;
                    let mut update = self.begin_view_update()?;
                    if update.table.generation(dir) == generation {
                        self.store_listing(&mut update, dir, fetched)?;
                    }
                    update
                        .table
                        .shown_listing(dir, ttl)
                        .ok_or(StreamError::NotFound)?
                }
            }
        };
        let policy = self.policy()?;
        let table = self.state.table();
        let local = table.local_children.get(&dir).cloned().unwrap_or_default();
        Ok(children
            .into_iter()
            .chain(local)
            .filter_map(|(name, id)| {
                // Keep all provider identities reserved, even when hidden. The
                // editor must still be able to open and rename a local stage.
                if !matches!(table.content(id), Some(Content::Staged(key)) if !table.read_only_stages.contains(&key))
                    && table.visible(id).is_some_and(|item| {
                        let folder = item.kind == ItemKind::Folder;
                        !policy.permits(&name, folder)
                            || !policy.permits_provider(&item.name, &item.kind)
                    })
                {
                    return None;
                }
                Some(Entry {
                    name,
                    attr: table.attr(id)?,
                })
            })
            .collect())
    }

    /// Lists every folder from the account folder down to the item `target`,
    /// and every folder inside it, so all of it can be browsed offline.
    pub async fn preload(&self, target: &DriveItemId) -> Result<(), StreamError> {
        let token = self.tokens.access_token(self.account).await?;
        // The chain of folders from the drive's root down to `target`.
        let drives = self.drive.drives(&token).await.map_err(AppError::Drive)?;
        // For a file, the folder holding it.
        let item = self
            .drive
            .item(&token, target)
            .await
            .map_err(AppError::Drive)?;
        let target = match item.kind {
            ItemKind::Folder => item.id,
            _ => item.parents.first().cloned().ok_or(StreamError::NotFound)?,
        };
        let mut chain = vec![target];
        loop {
            let top = chain.last().expect("never empty").clone();
            if drives.iter().any(|d| d.root == top) {
                break;
            }
            let item = self
                .drive
                .item(&token, &top)
                .await
                .map_err(AppError::Drive)?;
            match item.parents.first() {
                Some(parent) if chain.len() < 256 => chain.push(parent.clone()),
                _ => return Err(StreamError::NotFound),
            }
        }
        chain.reverse();
        // Walk down from the account folder, through "Shared drives" if needed.
        let mut node = ROOT;
        let shared = drives
            .iter()
            .any(|d| d.root == chain[0] && matches!(d.kind, DriveKind::Shared { .. }));
        if shared {
            node = self
                .child(node, |c| matches!(c, Content::SharedDrives))
                .await?;
        }
        for id in &chain {
            node = self
                .child(node, |c| matches!(c, Content::Folder(f) if f == id))
                .await?;
        }
        // Then everything inside.
        let mut pending = vec![node];
        while let Some(dir) = pending.pop() {
            for entry in self.list(dir).await? {
                if entry.attr.kind == NodeKind::Dir {
                    pending.push(entry.attr.id);
                }
            }
        }
        Ok(())
    }

    /// The child of `dir` whose content matches.
    async fn child(
        &self,
        dir: NodeId,
        matches: impl Fn(&Content) -> bool,
    ) -> Result<NodeId, StreamError> {
        let entries = self.list(dir).await?;
        let table = self.state.table();
        entries
            .iter()
            .map(|e| e.attr.id)
            .find(|id| table.nodes.get(id).is_some_and(|n| matches(&n.content)))
            .ok_or(StreamError::NotFound)
    }

    pub async fn lookup(&self, dir: NodeId, name: &str) -> Result<Option<Entry>, StreamError> {
        let mut matches = self.list(dir).await?.into_iter().filter(|e| e.name == name);
        let first = matches.next();
        if matches.next().is_some() {
            return Err(StreamError::NotPermitted);
        }
        Ok(first)
    }

    /// Up to `size` bytes from `offset`, fetching only the blocks not cached yet.
    pub async fn read(&self, node: NodeId, offset: u64, size: u32) -> Result<Vec<u8>, StreamError> {
        let policy = self.policy()?;
        let (content, observed) = {
            let table = self.state.table();
            let content = table.content(node);
            let observed = match &content {
                Some(Content::File { id, .. } | Content::Shortcut { id, .. }) => {
                    let item = table
                        .visible(node)
                        .filter(|item| item.id == *id)
                        .ok_or(StreamError::NotPermitted)?;
                    Some(item.clone())
                }
                Some(Content::Staged(key)) if table.read_only_stages.contains(key) => Some(
                    table
                        .withdrawn
                        .get(&node)
                        .ok_or(StreamError::NotPermitted)?
                        .clone(),
                ),
                _ => None,
            };
            if observed.is_some()
                && table
                    .shown
                    .get(&node)
                    .is_some_and(|name| !policy.permits(name, false))
            {
                return Err(StreamError::NotPermitted);
            }
            (content, observed)
        };
        if let Some(item) = observed
            && (!policy.permits_provider(&item.name, &item.kind)
                || item.parents.iter().any(|p| {
                    !self
                        .assigned_permitted(&policy, &item.id, p, false)
                        .unwrap_or(false)
                }))
        {
            return Err(StreamError::NotPermitted);
        }
        match content {
            Some(Content::Shortcut { bytes, .. }) => {
                let start = usize::try_from(offset)
                    .unwrap_or(usize::MAX)
                    .min(bytes.len());
                let end = start.saturating_add(size as usize).min(bytes.len());
                Ok(bytes[start..end].to_vec())
            }
            Some(Content::TrashInfo(bytes)) => {
                let start = usize::try_from(offset)
                    .unwrap_or(usize::MAX)
                    .min(bytes.len());
                let end = start.saturating_add(size as usize).min(bytes.len());
                Ok(bytes[start..end].to_vec())
            }
            // Its content is in the Drive trash.
            Some(Content::Trashed { .. }) => Ok(Vec::new()),
            Some(Content::Staged(key)) => Ok(self
                .staging
                .read_at(&key, offset, size as usize)
                .map_err(AppError::Storage)?),
            Some(Content::File {
                id,
                size: file_size,
                version,
            }) => {
                let config = self.state.config;
                let end = offset.saturating_add(u64::from(size)).min(file_size);
                let sequential = {
                    let mut table = self.state.table();
                    let previous = table.read_ends.insert(node, end);
                    previous == Some(offset) && offset > 0
                };
                let ahead = if sequential {
                    config.readahead_blocks.max(1)
                } else {
                    1
                };
                Ok(self
                    .read_range(&id, &version, file_size, offset, end, ahead)
                    .await?)
            }
            Some(_) => Err(StreamError::IsDir),
            None => Err(StreamError::NotFound),
        }
    }

    /// Bytes `offset..end` of a Drive file, block by block.
    async fn read_range(
        &self,
        id: &DriveItemId,
        version: &str,
        file_size: u64,
        offset: u64,
        end: u64,
        ahead: u64,
    ) -> Result<Vec<u8>, AppError> {
        let end = end.min(file_size);
        if offset >= end {
            return Ok(Vec::new());
        }
        let block_size = self.state.config.block_size;
        let mut out = Vec::with_capacity(usize::try_from(end - offset).unwrap_or(0));
        for index in offset / block_size..=(end - 1) / block_size {
            let block = self.block(id, version, index, file_size, ahead).await?;
            let block_start = index * block_size;
            let from = usize::try_from(offset.max(block_start) - block_start).unwrap_or(0);
            let to = usize::try_from(end.min(block_start + block_size) - block_start).unwrap_or(0);
            out.extend_from_slice(&block[from.min(block.len())..to.min(block.len())]);
        }
        Ok(out)
    }

    /// Block `index`, from the cache or else from Drive together with the
    /// following blocks, `ahead` in all (fewer at the end of the file).
    async fn block(
        &self,
        id: &DriveItemId,
        version: &str,
        index: u64,
        file_size: u64,
        ahead: u64,
    ) -> Result<Vec<u8>, AppError> {
        let block_size = self.state.config.block_size;
        let key = |index| BlockKey {
            account: self.account.id.clone(),
            file: id.clone(),
            version: version.to_owned(),
            index,
        };
        let expected = |index: u64| file_size.saturating_sub(index * block_size).min(block_size);
        // A short block (e.g. a cache entry cut off by a crash) is refetched.
        if let Some(block) = self.cache.get(&key(index)).map_err(AppError::Storage)?
            && block.len() as u64 == expected(index)
        {
            return Ok(block);
        }
        let last = file_size.saturating_sub(1) / block_size;
        let count = ahead.min(last.saturating_sub(index) + 1);
        let token = self.tokens.access_token(self.account).await?;
        // Keep cached reads offline. A new range request needs a fresh
        // identity and a current chain even for an already open handle.
        let current = self.drive.item(&token, id).await.map_err(AppError::Drive)?;
        let [parent] = current.parents.as_slice() else {
            return Err(AppError::Storage(PortError::isolation()));
        };
        self.check_folders(&token, parent).await?;
        let policy = self.policy()?;
        if current.id != *id
            || version_of(&current) != version
            || !matches!(current.kind,ItemKind::File{size,..} if size==file_size)
            || !policy.permits_provider(&current.name, &current.kind)
            || !self
                .assigned_permitted(&policy, id, parent, false)
                .map_err(AppError::Storage)?
        {
            return Err(AppError::Storage(PortError::isolation()));
        }
        let data = self
            .drive
            .download_range(&token, id, index * block_size, count * block_size)
            .await
            .map_err(AppError::Drive)?;
        let wanted: u64 = (index..index + count).map(expected).sum();
        if data.len() as u64 != wanted {
            return Err(AppError::Drive(PortError::new(
                "file changed while being read",
            )));
        }
        let mut first = None;
        for (n, chunk) in data
            .chunks(usize::try_from(block_size).unwrap_or(usize::MAX))
            .enumerate()
        {
            self.cache
                .put(&key(index + n as u64), chunk)
                .map_err(AppError::Storage)?;
            first.get_or_insert_with(|| chunk.to_vec());
        }
        Ok(first.unwrap_or_default())
    }

    /// Lists the next folder waiting to be listed in the background, if any
    /// (`false` once none is left). One that became fresh meanwhile is
    /// skipped; if listing fails (e.g. offline), the stale listing is kept
    /// and trusted for another `listing_ttl` before trying again.
    pub async fn refresh_next(&self) -> bool {
        let (dir, generation) = {
            let mut table = self.state.table();
            let Some(dir) = table.refresh.pop_front() else {
                return false;
            };
            let ttl = self.state.config.listing_ttl;
            let fresh = table
                .listings
                .get(&dir)
                .is_some_and(|l| l.at.elapsed() < ttl);
            if fresh {
                return true;
            }
            (dir, table.generation(dir))
        };
        if self.drive.journal().is_some_and(|j| j.stop_transfer()) {
            return false;
        }
        let Ok(fetched) = self.fetch_children(dir).await else {
            let mut table = self.state.table();
            if table.generation(dir) == generation
                && let Some(listing) = table.listings.get_mut(&dir)
            {
                listing.at = Instant::now();
            }
            return true;
        };
        let Ok(mut update) = self.begin_view_update() else {
            return false;
        };
        update.table.generation(dir) != generation
            || self.store_listing(&mut update, dir, fetched).is_ok()
    }

    /// Whether folders are waiting to be listed in the background.
    pub fn refresh_pending(&self) -> bool {
        !self.state.table().refresh.is_empty()
    }

    /// A folder's children in Drive, not numbered yet.
    async fn fetch_children(&self, dir: NodeId) -> Result<Fetched, StreamError> {
        let content = self
            .state
            .table()
            .content(dir)
            .ok_or(StreamError::NotFound)?;
        let mut children: Vec<Child> = Vec::new();
        match content {
            Content::Root => {
                let settings = self.settings.load().map_err(AppError::Storage)?;
                let drives = self.drives().await?;
                for drive in &drives {
                    if drive.kind == DriveKind::MyDrive {
                        children.push((
                            "my-drive".into(),
                            settings.my_drive_folder.clone(),
                            Content::Folder(drive.root.clone()),
                            self.state.mounted_at,
                        ));
                    }
                }
                if drives
                    .iter()
                    .any(|d| matches!(d.kind, DriveKind::Shared { .. }))
                {
                    children.push((
                        "shared-drives".into(),
                        settings.shared_drives_folder.clone(),
                        Content::SharedDrives,
                        self.state.mounted_at,
                    ));
                }
            }
            Content::SharedDrives => {
                let names_at = DriveItemId::new(SHARED_DRIVES_NAMES);
                let recorded = self
                    .drive
                    .local_names(&names_at)
                    .map_err(AppError::Storage)?;
                let mut drives = self.drives().await?;
                let renamed=drives.iter().any(|drive|matches!(&drive.kind,DriveKind::Shared{name}
                    if recorded.get(&drive.root).is_some_and(|prior|!is_variant(prior,&local_name(name,&ItemKind::Folder)))));
                let present: std::collections::HashSet<_> =
                    drives.iter().map(|d| &d.root).collect();
                let mut authoritative = false;
                if renamed || recorded.keys().any(|id| !present.contains(id)) {
                    let live = async {
                        let token = self.tokens.access_token(self.account).await?;
                        let drives = self
                            .drive
                            .fresh_drives(&token)
                            .await
                            .map_err(AppError::Drive)?;
                        token.check().await.map_err(AppError::Auth)?;
                        Ok::<_, AppError>(drives)
                    }
                    .await;
                    match live {
                        Ok(list) => {
                            drives = list;
                            authoritative = true;
                        }
                        Err(e) if renamed => return Err(e.into()),
                        Err(_) => {}
                    }
                }
                let shared: Vec<(DriveItemId, String)> = drives
                    .into_iter()
                    .filter_map(|d| match d.kind {
                        DriveKind::Shared { name } => Some((d.root, name)),
                        DriveKind::MyDrive => None,
                    })
                    .collect();
                for (id, name) in shared {
                    children.push((
                        id.to_string(),
                        local_name(&name, &ItemKind::Folder),
                        Content::Folder(id),
                        self.state.mounted_at,
                    ));
                }
                return Ok(Fetched {
                    children,
                    evidence: HashMap::new(),
                    recorded,
                    authoritative,
                    names_at: Some(names_at),
                });
            }
            Content::Folder(folder) => {
                let recorded = self.drive.local_names(&folder).map_err(AppError::Storage)?;
                let (items, authoritative) = match self.drive.known_children(&folder) {
                    Some(cached) => {
                        // A feed rename or one missing ID needs evidence for that
                        // item, not a second read of every child in the folder.
                        let indexed: HashMap<_, _> = cached.iter().map(|i| (&i.id, i)).collect();
                        if indexed.len() != cached.len() {
                            return Err(StreamError::NotPermitted);
                        }
                        let mut verified = true;
                        for (id, prior) in &recorded {
                            let shown = indexed.get(id).copied();
                            if shown.is_some_and(|item| {
                                content_of(item).is_none()
                                    || is_variant(prior, &local_name(&item.name, &item.kind))
                            }) {
                                continue;
                            }
                            let token = match self.tokens.access_token(self.account).await {
                                Ok(t) => t,
                                Err(e) if shown.is_some() => return Err(e.into()),
                                Err(_) => {
                                    verified = false;
                                    continue;
                                }
                            };
                            let live = self.drive.item(&token, id).await.ok();
                            if let Some(item)=shown {
                                if live.as_ref()!=Some(item) || item.parents.as_slice()!=std::slice::from_ref(&folder){
                                    return Err(StreamError::NotPermitted);
                                }
                            } else if !live.as_ref().is_some_and(|item|item.id==*id && matches!(item.parents.as_slice(),[p] if !p.as_str().is_empty() && *p!=folder))
                                && !self.drive.trash_entry(&token,id).await.is_ok_and(|entry|entry.item.parents.as_slice()==std::slice::from_ref(&folder)
                                && is_variant(prior,&local_name(&entry.item.name,&entry.item.kind))){
                                verified=false;
                            }
                            token.check().await.map_err(AppError::Auth)?;
                        }
                        (cached, verified)
                    }
                    None => {
                        let token = self.tokens.access_token(self.account).await?;
                        let items = self
                            .drive
                            .fresh_children(&token, &folder)
                            .await
                            .map_err(AppError::Drive)?;
                        token.check().await.map_err(AppError::Auth)?;
                        (items, true)
                    }
                };
                // Keep undisplayed IDs in the evidence. Losing download
                // access does not release a previously assigned name.
                let mut evidence = HashMap::with_capacity(items.len());
                for item in items {
                    if item.id.as_str().is_empty()
                        || !item.parents.contains(&folder)
                        || evidence.insert(item.id.to_string(), item.clone()).is_some()
                    {
                        return Err(StreamError::NotPermitted);
                    }
                    let Some(content) = content_of(&item) else {
                        continue;
                    };
                    children.push((
                        item.id.to_string(),
                        local_name(&item.name, &item.kind),
                        content,
                        item.modified,
                    ));
                }
                return Ok(Fetched {
                    children,
                    evidence,
                    recorded,
                    authoritative,
                    names_at: Some(folder),
                });
            }
            _ => return Err(StreamError::NotDir),
        }
        // The account folder: its two entries are never numbered.
        Ok(Fetched {
            children,
            evidence: HashMap::new(),
            names_at: None,
            authoritative: false,
            recorded: HashMap::new(),
        })
    }

    /// Known ones (from the index) need no token: they are shown offline
    /// even when it cannot be renewed.
    async fn drives(&self) -> Result<Vec<revolution_drive_domain::Drive>, StreamError> {
        if let Some(drives) = self.drive.known_drives() {
            return Ok(drives);
        }
        let token = self.tokens.access_token(self.account).await?;
        Ok(self.drive.drives(&token).await.map_err(AppError::Drive)?)
    }

    /// Persist the complete assignment before publishing any nodes.
    fn store_listing(
        &self,
        update: &mut ViewUpdate<'_>,
        dir: NodeId,
        fetched: Fetched,
    ) -> Result<(), StreamError> {
        let table = &mut *update.table;
        let Fetched {
            mut evidence,
            children,
            names_at,
            authoritative,
            recorded,
        } = fetched;
        let folder_id = match table.content(dir) {
            Some(Content::Folder(folder)) if names_at.as_ref() == Some(&folder) => Some(folder),
            Some(Content::Root) if names_at.is_none() => None,
            Some(Content::SharedDrives)
                if names_at
                    .as_ref()
                    .is_some_and(|id| id.as_str() == SHARED_DRIVES_NAMES) =>
            {
                None
            }
            _ => return Err(StreamError::NotPermitted),
        };
        if evidence
            .values()
            .any(|item| table.retiring.contains(&item.id))
        {
            return Err(StreamError::NotPermitted);
        }
        let mut names: Vec<String> = children.iter().map(|c| c.1.clone()).collect();
        if let Some(names_at) = names_at {
            let items: Vec<(DriveItemId, String)> = children
                .iter()
                .map(|(key, name, ..)| (DriveItemId::new(key.as_str()), name.clone()))
                .collect();
            // The projection can predate an offline pin. Missing rows do not
            // release paths. Reserve their names without showing phantom nodes.
            let ids: std::collections::HashSet<_> = items.iter().map(|(id, _)| id).collect();
            if ids.len() != items.len() || ids.iter().any(|id| id.as_str().is_empty()) {
                table.invalidate(dir);
                return Err(StreamError::NotPermitted);
            }
            let missing: Vec<_> = recorded
                .iter()
                .filter(|(id, _)| {
                    (!authoritative || evidence.contains_key(id.as_str())) && !ids.contains(id)
                })
                .map(|(id, n)| (id, n.clone()))
                .collect();
            let expected_len = items.len() + missing.len();
            // The mount may remember an earlier owner of a path that was
            // subsequently assigned during a live pin. Durable claims win.
            let reserved: std::collections::HashSet<_> = recorded.values().collect();
            let assigned = assign_names_keeping(
                items.iter().map(|(id, n)| (id, n.clone())).chain(missing),
                |id| {
                    recorded
                        .get(id)
                        .or_else(|| {
                            table
                                .by_key
                                .get(&(dir, id.to_string()))
                                .and_then(|node| table.shown.get(node))
                                .filter(|name| !reserved.contains(name))
                        })
                        .cloned()
                },
            );
            if assigned.len() != expected_len {
                table.invalidate(dir);
                return Err(StreamError::NotPermitted);
            }
            names = items.iter().map(|(id, _)| assigned[id].clone()).collect();
            let wanted: HashMap<_, _> = assigned.into_iter().collect();
            let published = if wanted != recorded {
                self.drive.set_local_names(&names_at, &recorded, &wanted)
            } else {
                self.drive.local_names(&names_at).and_then(|current| {
                    if current == recorded {
                        Ok(())
                    } else {
                        Err(PortError::isolation())
                    }
                })
            };
            if let Err(error) = published {
                table.invalidate(dir);
                return Err(AppError::Storage(error).into());
            }
        }
        let mut listing = Vec::with_capacity(children.len());
        for ((key, _, mut content, modified), name) in children.into_iter().zip(names) {
            let snapshot = evidence.remove(&key);
            let id = table.node_for(dir, key);
            if let Some(item) = snapshot {
                table.observed.insert(id, item);
            }
            table.shown.insert(id, name.clone());
            // A file being edited shows its staged content, not Drive's.
            if let Content::File { id: drive_id, .. } = &content
                && let Some(staged) = table.staged_by_drive.get(drive_id)
            {
                content = Content::Staged(staged.clone());
            }
            if let Some(Content::Folder(old)) = table.nodes.get(&id).map(|node| &node.content)
                && !matches!(&content,Content::Folder(new) if new==old)
            {
                table.invalidate(id);
            }
            table.nodes.insert(id, Node { content, modified });
            listing.push((name, id));
        }
        // New files not uploaded yet (or never: editors' temporary files).
        if let Some(folder) = folder_id {
            let pending: Vec<(String, String)> = table
                .staged
                .values()
                .filter(
                    |s| matches!(&s.file.target, StagedTarget::New { parent } if *parent == folder),
                )
                .map(|s| (s.file.key.clone(), s.file.name.clone()))
                .collect();
            for (key, name) in pending {
                let id = table.node_for(dir, format!("staged:{key}"));
                table.nodes.insert(
                    id,
                    Node {
                        content: Content::Staged(key),
                        modified: self.state.mounted_at,
                    },
                );
                listing.push((name, id));
            }
        }
        table.supersede(dir);
        table.listings.insert(
            dir,
            Listing {
                at: Instant::now(),
                children: listing,
                expanded: false,
            },
        );
        Ok(())
    }
}

/// A folder's child as Drive lists it: (key, name, content, modified). For
/// Drive items the key is their id and the name their local name, before
/// same-name siblings are numbered.
type Child = (String, String, Content, SystemTime);

/// A folder's children, and where the names kept for them are recorded.
struct Fetched {
    evidence: HashMap<String, DriveItem>,
    children: Vec<Child>,
    /// `None` for the account folder, whose entries are never numbered.
    names_at: Option<DriveItemId>,
    /// Live membership or positive item evidence is required to retire a binding.
    authoritative: bool,
    /// The names recorded there.
    recorded: HashMap<DriveItemId, String>,
}

/// Drive's version of a file's content: its MD5, or else its modification time.
pub(crate) fn version_of(item: &DriveItem) -> String {
    match &item.kind {
        ItemKind::File { md5: Some(md5), .. } if !md5.is_empty() => md5.clone(),
        _ => {
            let nanos = item
                .modified
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            format!("t{nanos}")
        }
    }
}

/// The first provider read may itself be throttled. Bind its deadline to
/// the exact immutable staged edit, even before fresh metadata is available.
fn update_revision(size: u64, modified: std::time::SystemTime, name: &str, base: &str) -> String {
    let stamp = modified
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{size}:{stamp}:{name:?}:{base}")
}

/// A legacy offline cache key is insufficient evidence for a write.
pub(crate) fn staged_version(item: &DriveItem) -> String {
    let version = version_of(item);
    match &item.kind {
        ItemKind::File { size, md5 } if md5.as_deref().is_none_or(str::is_empty) => {
            format!("{version}:{size}")
        }
        _ => version,
    }
}

/// How a Drive item appears in the tree; `None` for items not shown.
fn content_of(item: &DriveItem) -> Option<Content> {
    match &item.kind {
        ItemKind::Folder => Some(Content::Folder(item.id.clone())),
        ItemKind::File { size, .. } => Some(Content::File {
            id: item.id.clone(),
            size: *size,
            version: version_of(item),
        }),
        ItemKind::GoogleDoc { url } => Some(Content::Shortcut {
            id: item.id.clone(),
            bytes: google_doc_shortcut(&item.name, url).into_bytes(),
        }),
        ItemKind::Shortcut | ItemKind::NotDownloadable => None,
    }
}
