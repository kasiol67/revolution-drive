//! The index: the metadata of every item in an account's Drive kept on this
//! computer (`ports::DriveIndex`), so streamed folders open without asking
//! Drive, also offline and right after a restart.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use revolution_drive_domain::{Account, AccountId, Drive, DriveItem, DriveItemId};

use crate::ports::{
    AccessToken, AccountRepository, Authenticator, ChangedItems, Changes, CredentialStore,
    DriveAccountInfo, DriveIndex, DriveService, FileReader, FileWriter, Intent, ItemChange,
    PortError, UploadTarget,
};
use crate::ports::{Change, MassFile, observation_root};
use crate::{AppError, TokenProvider};

// A shortcut can change bytes without changing its provider timestamp.
// Keep the full kind commitment, never the raw link, in member evidence.
fn observed_member(root: &DriveItemId, item: &DriveItem) -> Result<MassFile, PortError> {
    let mut file = MassFile::item(root.as_str(), &item.id)?;
    file.folder = item.parents.first().map(ToString::to_string);
    file.member = Some((
        item.name.clone(),
        format!(
            "{:?}/{:?}/{}{}",
            item.parents,
            item.modified,
            super::staged_version(item),
            Intent::version_commitment(item)
        ),
    ));
    Ok(file)
}

/// The whole Drive is listed again this often, a safety net for anything
/// the change feed missed.
pub const REBUILD_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// What an index update changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexUpdate {
    /// Everything was listed again: any folder may have changed.
    pub rebuilt: bool,
    /// Folders whose content changed.
    pub folders: Vec<DriveItemId>,
    /// The list of shared drives may have changed.
    pub drives_changed: bool,
}

// Only serialize the local commit. The network request must not keep
// disconnect waiting. Return the guard to retain it through the index write.
fn linked_guard(
    accounts: &dyn AccountRepository,
    id: &AccountId,
) -> Result<Option<std::fs::File>, PortError> {
    let guard = accounts.begin_change()?;
    if !accounts.list()?.iter().any(|a| a.id == *id) {
        return Err(PortError::revoked());
    }
    Ok(guard)
}

/// Brings an account's index up to date: lists the whole Drive the first
/// time (and every `REBUILD_INTERVAL`), then reads only the change feed.
pub struct UpdateIndex<'a, A, C, D, I> {
    tokens: &'a TokenProvider<A, C>,
    drive: &'a D,
    index: &'a I,
    accounts: &'a dyn AccountRepository,
}

impl<'a, A, C, D, I> UpdateIndex<'a, A, C, D, I>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
    I: DriveIndex,
{
    pub fn new(
        tokens: &'a TokenProvider<A, C>,
        drive: &'a D,
        index: &'a I,
        accounts: &'a dyn AccountRepository,
    ) -> Self {
        Self {
            tokens,
            drive,
            index,
            accounts,
        }
    }

    pub async fn execute(&self, account: &Account) -> Result<IndexUpdate, AppError> {
        let token = self.tokens.access_token(account).await?;
        let status = self.index.status(&account.id).map_err(AppError::Storage)?;
        // A build time in the future (clock changed) also rebuilds.
        let current = status.filter(|s| s.built.elapsed().is_ok_and(|age| age < REBUILD_INTERVAL));
        let Some(status) = current else {
            self.rebuild(&token, account).await?;
            return Ok(IndexUpdate {
                rebuilt: true,
                ..IndexUpdate::default()
            });
        };
        let changed = self
            .drive
            .changed_items(&token, &status.cursor)
            .await
            .map_err(AppError::Drive)?;
        let drives = if changed.drives_changed {
            Some(self.drive.drives(&token).await.map_err(AppError::Drive)?)
        } else {
            None
        };
        let _guard = linked_guard(self.accounts, &account.id).map_err(AppError::Storage)?;
        token.check().await.map_err(AppError::Auth)?;
        let folders = self
            .index
            .apply_batch(
                &account.id,
                &changed.changes,
                Some(&changed.cursor),
                drives.as_deref(),
            )
            .map_err(AppError::Storage)?;
        Ok(IndexUpdate {
            rebuilt: false,
            folders,
            drives_changed: changed.drives_changed,
        })
    }

    async fn rebuild(&self, token: &AccessToken, account: &Account) -> Result<(), AppError> {
        // The feed position is taken first, so what changes while listing
        // is read from the feed afterwards.
        let cursor = self
            .drive
            .changes_since(token, None)
            .await
            .map_err(AppError::Drive)?
            .cursor;
        let drives = self.drive.drives(token).await.map_err(AppError::Drive)?;
        let mut items = Vec::new();
        for drive in &drives {
            items.extend(
                self.drive
                    .items_in(token, drive)
                    .await
                    .map_err(AppError::Drive)?,
            );
        }
        let _guard = linked_guard(self.accounts, &account.id).map_err(AppError::Storage)?;
        token.check().await.map_err(AppError::Auth)?;
        self.index
            .rebuild(&account.id, &drives, &items, &cursor, SystemTime::now())
            .map_err(AppError::Storage)
    }
}

/// Drive for a streamed account: listings come from the index once it is
/// built, and what this computer changes in Drive is recorded there at once,
/// so the index never lags behind local writes. The rest goes to Drive.
pub struct IndexedDrive<D, I> {
    drive: D,
    index: I,
    account: AccountId,
    accounts: Box<dyn AccountRepository + Send>,
}

impl<D: DriveService, I: DriveIndex> IndexedDrive<D, I> {
    pub fn new(
        drive: D,
        index: I,
        account: AccountId,
        accounts: impl AccountRepository + Send + 'static,
    ) -> Self {
        Self {
            drive,
            index,
            accounts: Box::new(accounts),
            account,
        }
    }

    #[cfg(test)]
    pub(crate) fn inner(&self) -> (&D, &I) {
        (&self.drive, &self.index)
    }

    fn ready(&self) -> bool {
        matches!(self.index.status(&self.account), Ok(Some(_)))
    }

    // Keep raw observations even if a name check, filtering or a skipped
    // operation discards the listing. Never use them as proof of absence.
    fn observe_items(token: &AccessToken, children: &[DriveItem]) -> Result<(), PortError> {
        if let Some(inventory) = &token.stream_roots {
            let mut observed = inventory
                .observed
                .lock()
                .map_err(|_| PortError::isolation())?;
            for item in children {
                observed.insert(item.id.clone());
                observed.extend(item.parents.iter().cloned());
            }
        }
        Ok(())
    }

    fn observed_id(token: &AccessToken, id: &DriveItemId) -> Result<bool, PortError> {
        let Some(inventory) = &token.stream_roots else {
            return Ok(false);
        };
        Ok(inventory
            .observed
            .lock()
            .map_err(|_| PortError::isolation())?
            .contains(id))
    }

    async fn movement(
        &self,
        token: &AccessToken,
        source: &DriveItem,
        from: &DriveItemId,
        name: &str,
    ) -> Result<Vec<(MassFile, Change)>, PortError> {
        if self.journal().is_none() {
            return Ok(Vec::new());
        }
        let root = observation_root(&self.drive, token, from).await?;
        if source.kind == revolution_drive_domain::ItemKind::Folder {
            return crate::ports::verified_members(
                &self.drive,
                token,
                source,
                crate::ports::TrashScope::Tree,
            )
            .await?
            .into_iter()
            .filter(|item| item.kind != revolution_drive_domain::ItemKind::Folder)
            .map(|item| Ok((observed_member(&root, &item)?, Change::Move)))
            .collect();
        }
        let change = Change::provider_movement(&source.name, name);
        Ok(vec![(observed_member(&root, source)?, change)])
    }

    async fn bind_create(
        &self,
        token: &AccessToken,
        intent: &Intent,
        demand: usize,
    ) -> Result<Option<crate::ports::Operation>, PortError> {
        let Some(journal) = self.index.journal() else {
            return Ok(None);
        };
        let parent = intent.parent.as_ref().ok_or_else(PortError::isolation)?;
        crate::ports::check_destination(&self.drive, journal, &self.account, token, parent).await?;
        let changes = match intent.action.as_str() {
            "stream-mkdir" => Vec::new(),
            "stream-create" => vec![(
                MassFile::stage(
                    &intent.drive,
                    intent.stage.as_deref().ok_or_else(PortError::isolation)?,
                )?,
                Change::Addition,
            )],
            _ => return Err(PortError::isolation()),
        };
        let queued = intent.queue(journal, &changes)?;
        token
            .bind_create(&self.drive, journal, queued, demand, |id| async move {
                Ok(self.known_creation_ids(token, parent).await?.contains(&id)
                    || Self::observed_id(token, &id)?)
            })
            .await
            .map(Some)
    }

    async fn check_bound_route(
        &self,
        token: &AccessToken,
        intent: &Intent,
        planned: Option<&DriveItemId>,
        known: &std::collections::HashSet<DriveItemId>,
    ) -> Result<(), PortError> {
        if self.journal().is_some() {
            let parent = intent.parent.as_ref().ok_or_else(PortError::isolation)?;
            let root = crate::ports::receipt_route(self, token, parent, &intent.route).await?;
            let id = planned.ok_or_else(PortError::isolation)?;
            // A feed transaction can finish while we await the route. Keep
            // both the earlier vetoes and the projection at dispatch.
            if root.root.as_str() != intent.drive
                || known.contains(id)
                || Self::observed_id(token, id)?
                || self.index.known_ids(&self.account)?.contains(id)
            {
                return Err(PortError::isolation());
            }
        }
        Ok(())
    }

    fn create_scope(token: &AccessToken) -> AccessToken {
        // Direct calls outside the queue share one inventory only for
        // the duration of this operation, including receipt validation.
        let mut scoped = token.clone();
        scoped.stream_roots.get_or_insert_with(Default::default);
        scoped
    }

    async fn known_creation_ids(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
    ) -> Result<std::collections::HashSet<DriveItemId>, PortError> {
        let mut known = std::collections::HashSet::from([parent.clone()]);
        if self.index.journal().is_some() {
            // Reject collisions with roots visible before this batch,
            // even when the local index is stale or uninitialized. This
            // snapshot can only veto an ID. Verify live routes separately.
            if token.owner().is_some_and(|owner| owner != &self.account) {
                return Err(PortError::isolation());
            }
            let (owner, roots) = token
                .stream_roots
                .as_deref()
                .ok_or_else(PortError::isolation)?
                .roots
                .get_or_try_init(|| async {
                    let roots = self
                        .drive
                        .drives(token)
                        .await?
                        .into_iter()
                        .map(|d| d.root)
                        .collect();
                    Ok::<_, PortError>((self.account.clone(), roots))
                })
                .await?;
            if owner != &self.account {
                return Err(PortError::isolation());
            }
            known.extend(roots.iter().cloned());
        }
        // Read the current index after any wait for the provider.
        known.extend(self.index.known_ids(&self.account)?);
        Ok(known)
    }

    async fn before_create(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
    ) -> Result<std::collections::HashSet<DriveItemId>, PortError> {
        let known = self.known_creation_ids(token, parent).await?;
        if self.index.journal().is_some() {
            let folder = self.item(token, parent).await?;
            if folder.id != *parent
                || folder.kind != revolution_drive_domain::ItemKind::Folder
                || !revolution_drive_domain::local_name::TemporaryFiles::default()
                    .permits_provider(&folder.name, &folder.kind)
                || !folder.capabilities.edit
            {
                return Err(PortError::isolation());
            }
        }
        Ok(known)
    }

    async fn verify_create(
        &self,
        token: &AccessToken,
        known: &std::collections::HashSet<DriveItemId>,
        item: &DriveItem,
    ) -> Result<(), PortError> {
        if item.id.as_str().is_empty()
            || known.contains(&item.id)
            || self.drive.item(token, &item.id).await? != *item
            || !self.index.children(&self.account, &item.id)?.is_empty()
            || (item.parents.len() == 1
                && self
                    .index
                    .local_names(&self.account, &item.parents[0])?
                    .contains_key(&item.id)
                && self.index.projected(&self.account, &item.id)?.as_ref() != Some(item))
            || self
                .index
                .projected(&self.account, &item.id)?
                .is_some_and(|current| current != *item)
            || self
                .index
                .drives(&self.account)?
                .iter()
                .any(|root| root.root == item.id)
        {
            return Err(PortError::isolation());
        }
        if let Some(journal) = self.journal() {
            let op = journal.sending(&item.id)?;
            let parent = op.intent.parent.as_ref().ok_or_else(PortError::isolation)?;
            if op.planned.as_ref() != Some(&item.id)
                || crate::ports::receipt_route(self, token, parent, &op.intent.route)
                    .await?
                    .root
                    .as_str()
                    != op.intent.drive
            {
                return Err(PortError::isolation());
            }
        }
        Ok(())
    }

    async fn publish_creation(
        &self,
        observed: i64,
        token: &AccessToken,
        item: &DriveItem,
    ) -> Result<(), PortError> {
        let _guard = linked_guard(&*self.accounts, &self.account)?;
        token.check().await?;
        if self.index.status(&self.account)?.is_some() {
            self.index.publish_creation(&self.account, item, observed)?;
        }
        Ok(())
    }

    /// Ahead of the change feed. If recording fails, the feed brings the
    /// change a little later.
    async fn record(&self, token: &AccessToken, change: ItemChange) {
        if let Ok(_guard) = linked_guard(&*self.accounts, &self.account)
            && token.check().await.is_ok()
            && self.ready()
        {
            let _ = self.index.apply(&self.account, &[change], None);
        }
    }
}

impl<D: DriveService, I: DriveIndex> DriveService for IndexedDrive<D, I> {
    fn journal(&self) -> Option<&dyn crate::ports::Journal> {
        self.index.journal()
    }
    async fn account_info(&self, token: &AccessToken) -> Result<DriveAccountInfo, PortError> {
        self.drive.account_info(token).await
    }

    fn known_drives(&self) -> Option<Vec<Drive>> {
        let drives = self
            .ready()
            .then(|| self.index.drives(&self.account).ok())??;
        (!drives.is_empty()).then_some(drives)
    }

    fn known_children(&self, folder: &DriveItemId) -> Option<Vec<DriveItem>> {
        self.ready()
            .then(|| self.index.children(&self.account, folder).ok())?
    }

    /// Unlike listings, recorded before the index is built too.
    fn local_names(&self, folder: &DriveItemId) -> Result<HashMap<DriveItemId, String>, PortError> {
        self.index.local_names(&self.account, folder)
    }
    fn set_local_names(
        &self,
        folder: &DriveItemId,
        expected: &HashMap<DriveItemId, String>,
        names: &HashMap<DriveItemId, String>,
    ) -> Result<(), PortError> {
        let _guard = linked_guard(&*self.accounts, &self.account)?;
        self.index
            .compare_local_names(&self.account, folder, expected, names)
    }

    async fn drives(&self, token: &AccessToken) -> Result<Vec<Drive>, PortError> {
        match self.known_drives() {
            Some(drives) => Ok(drives),
            None => self.drive.drives(token).await,
        }
    }

    async fn drive_root(&self, token: &AccessToken, id: &DriveItemId) -> Result<Drive, PortError> {
        self.drive.drive_root(token, id).await
    }
    async fn fresh_drives(&self, token: &AccessToken) -> Result<Vec<Drive>, PortError> {
        self.drive.fresh_drives(token).await
    }

    async fn fresh_children(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> Result<Vec<DriveItem>, PortError> {
        let items = self.drive.fresh_children(token, folder).await?;
        Self::observe_items(token, &items)?;
        Ok(items)
    }

    async fn children(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> Result<Vec<DriveItem>, PortError> {
        let items = match self.known_children(folder) {
            Some(children) => children,
            None => self.drive.children(token, folder).await?,
        };
        Self::observe_items(token, &items)?;
        Ok(items)
    }

    /// Always from Drive: callers ask to check what is there now.
    async fn item(&self, token: &AccessToken, id: &DriveItemId) -> Result<DriveItem, PortError> {
        let item = self.drive.item(token, id).await?;
        Self::observe_items(token, std::slice::from_ref(&item))?;
        Ok(item)
    }

    async fn verified_patch(
        &self,
        token: &AccessToken,
        proof: &crate::ports::PatchProof,
        item: &DriveItem,
        sha256: &str,
    ) -> Result<bool, PortError> {
        self.drive.verified_patch(token, proof, item, sha256).await
    }
    async fn check_add_children(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
    ) -> Result<(), PortError> {
        self.drive.check_add_children(token, parent).await
    }
    async fn creation_parent(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
    ) -> Result<DriveItem, PortError> {
        let item = self.drive.creation_parent(token, parent).await?;
        Self::observe_items(token, std::slice::from_ref(&item))?;
        Ok(item)
    }
    fn creation_revision(&self) -> Result<i64, PortError> {
        self.index.feed_revision()
    }
    async fn publish_recovered(
        &self,
        observed: i64,
        token: &AccessToken,
        item: &DriveItem,
    ) -> Result<(), PortError> {
        self.publish_creation(observed, token, item).await
    }
    async fn recovery_binary(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        root: &Drive,
        sha256: &str,
    ) -> Result<(DriveItem, Option<u64>), PortError> {
        self.drive.recovery_binary(token, id, root, sha256).await
    }
    async fn recovery_item(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        root: &Drive,
    ) -> Result<(DriveItem, Option<u64>), PortError> {
        self.drive.recovery_item(token, id, root).await
    }

    async fn verify_folder(
        &self,
        token: &AccessToken,
        op: &crate::ports::Operation,
    ) -> Result<(), PortError> {
        let journal = self.journal().ok_or_else(PortError::isolation)?;
        let intent = &op.intent;
        let (Some(id), Some(parent), Some(name)) =
            (&op.planned, &intent.parent, &intent.provider_name)
        else {
            return Err(PortError::isolation());
        };
        if intent.account != self.account
            || intent.action != "stream-mkdir"
            || op.phase != "uncertain"
        {
            return Err(PortError::isolation());
        }
        let _claim = journal.folder_lease(&self.account)?;
        journal.verify_upload(op)?;
        let result = async {
            let observed = self.index.feed_revision()?;
            let root = crate::ports::creation_root(self, token, parent).await?;
            if root.root.as_str() != intent.drive {
                return Err(PortError::isolation());
            }
            let (item, _) = self.drive.recovery_item(token, id, &root).await?;
            if item.id != *id
                || item.kind != revolution_drive_domain::ItemKind::Folder
                || !item.capabilities.edit
            {
                return Err(PortError::isolation());
            }
            destination(&item, parent, name)?;
            if crate::ports::receipt_route(self, token, parent, &intent.route).await? != root {
                return Err(PortError::isolation());
            }
            self.publish_creation(observed, token, &item)
                .await
                .map_err(PortError::after_dispatch)?;
            journal.confirm_provider(op, &item)
        }
        .await;
        if let Err(e) = &result {
            journal.upload_failed(op, e.upload_failure())?
        }
        result
    }

    async fn changes_since(
        &self,
        token: &AccessToken,
        cursor: Option<&str>,
    ) -> Result<Changes, PortError> {
        self.drive.changes_since(token, cursor).await
    }

    async fn changed_items(
        &self,
        token: &AccessToken,
        cursor: &str,
    ) -> Result<ChangedItems, PortError> {
        self.drive.changed_items(token, cursor).await
    }

    async fn items_in(
        &self,
        token: &AccessToken,
        drive: &Drive,
    ) -> Result<Vec<DriveItem>, PortError> {
        self.drive.items_in(token, drive).await
    }

    async fn download<W: FileWriter>(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        out: &mut W,
    ) -> Result<(), PortError> {
        self.drive.download(token, id, out).await
    }

    async fn create_reserved_folder(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
        name: &str,
        external: Option<&DriveItemId>,
        guard: &(dyn Fn() -> Result<(), PortError> + Sync),
    ) -> Result<DriveItem, PortError> {
        if external.is_some() {
            return Err(PortError::isolation());
        }
        self.create_queued_folder(token, parent, name, 1, guard)
            .await
    }

    async fn create_queued_folder(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
        name: &str,
        demand: usize,
        guard: &(dyn Fn() -> Result<(), PortError> + Sync),
    ) -> Result<DriveItem, PortError> {
        if let Some(j) = self.journal()
            && !j.pending(&self.account)?.iter().any(|op| {
                op.intent.action == "stream-mkdir"
                    && op.intent.parent.as_ref() == Some(parent)
                    && op.intent.provider_name.as_deref() == Some(name)
                    && op.planned.is_some()
            })
        {
            j.allocation_ready(&self.account)?;
            j.parent_ready(&self.account, parent)?;
        }
        let observed = self.index.feed_revision()?;
        let token = &Self::create_scope(token);
        let known = self.before_create(token, parent).await?;
        let mut intent = Intent::provider(&self.account, "stream-mkdir", None, Some(parent), name);
        if self.journal().is_some() {
            intent.drive = crate::ports::creation_root(self, token, parent)
                .await?
                .root
                .to_string();
        }
        let _claim = self
            .journal()
            .map(|j| j.folder_lease(&self.account))
            .transpose()?;
        // The operation may already have completed on a previous mount.
        // A missing projection is not permission to create a namesake.
        if self.journal().is_some()
            && self
                .fresh_children(token, parent)
                .await?
                .iter()
                .any(|entry| entry.name == name)
        {
            return Err(PortError::isolation());
        }
        let queued = self.bind_create(token, &intent, demand).await?;
        let planned = queued.as_ref().and_then(|op| op.planned.clone());
        let item = intent
            .send_queued(
                self.journal(),
                queued,
                async {
                    self.check_bound_route(token, &intent, planned.as_ref(), &known)
                        .await
                        .map_err(PortError::before_upload)?;
                    let item = self
                        .drive
                        .create_reserved_folder(token, parent, name, planned.as_ref(), guard)
                        .await?;
                    if planned.as_ref().is_some_and(|id| *id != item.id) {
                        return Err(PortError::isolation());
                    }
                    self.verify_create(token, &known, &item)
                        .await
                        .map_err(PortError::after_dispatch)?;
                    if item.kind != revolution_drive_domain::ItemKind::Folder
                        || !item.capabilities.edit
                    {
                        return Err(PortError::isolation());
                    }
                    destination(&item, parent, name)?;
                    self.publish_creation(observed, token, &item)
                        .await
                        .map_err(PortError::after_dispatch)?;
                    Ok(item)
                },
                |item| destination(item, parent, name),
            )
            .await?;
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
        let mut intent = match target {
            UploadTarget::Existing(source, _) => {
                let id = &source.id;
                Intent::provider(
                    &self.account,
                    "stream-update",
                    Some(id),
                    source.parents.first(),
                    "",
                )
            }
            UploadTarget::New { parent, name, .. } => {
                Intent::provider(&self.account, "stream-create", None, Some(parent), name)
            }
        };
        intent.stage = content.stage_key().map(str::to_owned);
        intent.digest = content.stage_digest().map(str::to_owned);
        let expected = intent.digest.clone();
        if self.journal().is_some() && (expected.is_none() || intent.stage.is_none()) {
            return Err(PortError::isolation());
        }
        intent.revision = format!(
            "{}:{}",
            size,
            modified
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        if let UploadTarget::Existing(source, _) = target {
            intent.provider_name = Some(source.name.clone());
            intent.revision = super::update_revision(
                size,
                modified,
                &source.name,
                &super::staged_version(source),
            );
        }
        let observed = self.index.feed_revision()?;
        let token = &Self::create_scope(token);
        let queued = if let UploadTarget::New {
            demand,
            planned,
            parent,
            ..
        } = target
        {
            if planned.is_some() {
                return Err(PortError::isolation());
            }
            if self.journal().is_some() {
                intent.drive = crate::ports::creation_root(self, token, parent)
                    .await?
                    .root
                    .to_string();
            }
            content.check_source()?;
            self.bind_create(token, &intent, demand).await?
        } else if let Some(journal) = self.journal() {
            let parent = intent.parent.as_ref().ok_or_else(PortError::isolation)?;
            let id = intent.item.as_ref().ok_or_else(PortError::isolation)?;
            let root = match observation_root(&self.drive, token, parent).await {
                Ok(root) => root,
                Err(error) if error.deferred_request() => return Err(error),
                Err(error) => {
                    let op = journal.enqueue(intent.clone())?;
                    let error = error.before_upload();
                    journal.preflight_failed(&op, error.upload_failure())?;
                    return Err(error);
                }
            };
            Some(intent.queue(
                journal,
                &[(MassFile::item(root.as_str(), id)?, Change::Replacement)],
            )?)
        } else {
            None
        };
        let planned = queued.as_ref().and_then(|op| op.planned.clone());
        let target = match target {
            UploadTarget::New {
                parent,
                name,
                demand,
                ..
            } => UploadTarget::New {
                parent,
                name,
                demand,
                planned: planned.as_ref(),
            },
            existing => existing,
        };
        let upload = async {
            let known = match target {
                UploadTarget::New { parent, .. } => {
                    let known = self
                        .before_create(token, parent)
                        .await
                        .map_err(PortError::before_upload)?;
                    self.check_bound_route(token, &intent, planned.as_ref(), &known)
                        .await
                        .map_err(PortError::before_upload)?;
                    Some(known)
                }
                UploadTarget::Existing(source, _) => {
                    let current = self
                        .drive
                        .item(token, &source.id)
                        .await
                        .map_err(PortError::before_upload)?;
                    target
                        .check_existing(&current)
                        .map_err(PortError::before_upload)?;
                    None
                }
            };
            let proof = target
                .prepare(
                    &self.drive,
                    token,
                    self.journal(),
                    &self.account,
                    &[],
                    &|_| true,
                )
                .await
                .map_err(PortError::before_upload)?;
            let mut body = crate::ports::CheckedBody {
                bytes: content,
                proof,
            };
            let item = self
                .drive
                .upload(token, target, size, modified, &mut body)
                .await?;
            if let Some(ids) = &known {
                if planned.as_ref().is_some_and(|id| *id != item.id) {
                    return Err(PortError::isolation());
                }
                self.verify_create(token, ids, &item)
                    .await
                    .map_err(PortError::after_dispatch)?;
                if !matches!(&item.kind,revolution_drive_domain::ItemKind::File{size:n,md5:Some(hash)} if *n==size && expected.as_ref()==Some(hash))
                {
                    return Err(PortError::isolation());
                }
                if let UploadTarget::New { parent, name, .. } = target {
                    destination(&item, parent, name)?;
                }
                // Confirm the journal only after the projection has accepted
                // this revision. A stale receipt stays visible for verification.
                self.publish_creation(observed, token, &item)
                    .await
                    .map_err(PortError::after_dispatch)?;
            }
            Ok(item)
        };
        let item=intent.send_queued(self.journal(),queued,upload,|item|{
            if !matches!(&item.kind,revolution_drive_domain::ItemKind::File{size:n,md5:Some(hash)} if *n==size && expected.as_ref()==Some(hash)){return Err(PortError::isolation())}
            match target{
                UploadTarget::Existing(prior, _)=>{
                    if item.id!=prior.id || item.parents!=prior.parents || item.name!=prior.name{return Err(PortError::isolation())}
                    Ok(item.id.clone())
                },
                UploadTarget::New{parent,name,..}=>destination(item,parent,name)
            }
        }).await?;
        if matches!(target, UploadTarget::Existing(_, _)) {
            self.record(token, ItemChange::Changed(item.clone())).await;
        }
        Ok(item)
    }

    async fn move_item(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        from: &DriveItemId,
        to: &DriveItemId,
        name: &str,
    ) -> Result<DriveItem, PortError> {
        let original = self.drive.item(token, id).await?;
        if original.id != *id {
            return Err(PortError::isolation());
        }
        self.move_observed(token, &original, from, to, name).await
    }

    async fn move_observed(
        &self,
        token: &AccessToken,
        original: &DriveItem,
        from: &DriveItemId,
        to: &DriveItemId,
        name: &str,
    ) -> Result<DriveItem, PortError> {
        if !crate::ports::revision_evidence(original)
            || original.id.as_str().is_empty()
            || !original.capabilities.edit
            || original.parents.as_slice() != std::slice::from_ref(from)
            || self.drive.item(token, &original.id).await? != *original
        {
            return Err(PortError::isolation());
        }
        let mut intent = Intent::provider(
            &self.account,
            "stream-move",
            Some(&original.id),
            Some(to),
            name,
        );
        intent.revision = format!(
            "{from}:{:?}:{:?}:{}",
            original.name,
            original.modified,
            super::staged_version(original)
        );
        intent.bind_move_version(original);
        let item = intent
            .send(
                self.journal(),
                &self.movement(token, original, from, name).await?,
                self.drive.move_observed(token, original, from, to, name),
                |item| moved_item(original, item, to, name),
            )
            .await?;
        self.record(token, ItemChange::Changed(item.clone())).await;
        Ok(item)
    }

    async fn replace_observed(
        &self,
        token: &AccessToken,
        source: &DriveItem,
        from: &DriveItemId,
        to: &DriveItemId,
        name: &str,
        target: &DriveItem,
    ) -> Result<DriveItem, PortError> {
        if source.id == target.id
            || !crate::ports::revision_evidence(source)
            || !crate::ports::revision_evidence(target)
            || source.parents.as_slice() != std::slice::from_ref(from)
            || target.parents.as_slice() != std::slice::from_ref(to)
            || !source.capabilities.edit
            || !target.capabilities.trash
            || target.name != name
        {
            return Err(PortError::isolation());
        }
        let mut intent = Intent::provider(
            &self.account,
            "stream-replace",
            Some(&source.id),
            Some(to),
            name,
        );
        intent.replacement = Some(target.id.clone());
        if target.kind == revolution_drive_domain::ItemKind::Folder {
            intent.reserve_tree(std::slice::from_ref(&target.id))?;
        }
        intent.revision = format!(
            "{from:?}:{:?}:{:?}:{}:{to:?}:{:?}:{:?}:{}{}",
            source.name,
            source.modified,
            super::staged_version(source),
            target.name,
            target.modified,
            super::staged_version(target),
            Intent::version_commitment(target)
        );
        intent.bind_move_version(source);
        let mut changes = self.movement(token, source, from, name).await?;
        if self.journal().is_some() && target.kind != revolution_drive_domain::ItemKind::Folder {
            let root = observation_root(&self.drive, token, to).await?;
            let file = observed_member(&root, target)?;
            changes.push((file, Change::Deletion));
        }
        let item = intent
            .send(
                self.journal(),
                &changes,
                self.drive
                    .replace_observed(token, source, from, to, name, target),
                |item| moved_item(source, item, to, name),
            )
            .await?;
        self.record(token, ItemChange::Removed(target.id.clone()))
            .await;
        self.record(token, ItemChange::Changed(item.clone())).await;
        Ok(item)
    }

    async fn trash(&self, token: &AccessToken, id: &DriveItemId) -> Result<(), PortError> {
        let current = self.drive.item(token, id).await?;
        let [parent] = current.parents.as_slice() else {
            return Err(PortError::isolation());
        };
        if current.id != *id
            || (self.journal().is_some()
                && self
                    .known_children(parent)
                    .is_none_or(|entries| !entries.contains(&current)))
        {
            return Err(PortError::isolation());
        }
        self.trash_observed(token, &current, parent, crate::ports::TrashScope::Tree)
            .await
    }

    async fn trash_protected(
        &self,
        token: &AccessToken,
        item: &DriveItem,
        parent: &DriveItemId,
        scope: crate::ports::TrashScope,
        guard: &crate::ports::TrashCheck<'_>,
    ) -> Result<(), PortError> {
        let entries = crate::ports::verified_trash(&self.drive, token, item, parent, scope).await?;
        guard(&entries)?;
        let members: Vec<_> = entries.iter().map(|item| item.id.clone()).collect();
        let id = &item.id;
        let mut intent =
            Intent::provider(&self.account, "stream-trash", Some(id), Some(parent), "");
        intent.provider_name = Some(item.name.clone());
        if item.kind == revolution_drive_domain::ItemKind::Folder {
            intent.reserve_tree(&members)?;
        }
        intent.revision = format!(
            "{scope:?}:{:?}:{}{}",
            item.modified,
            super::staged_version(item),
            Intent::version_commitment(item)
        );
        let mut changes = Vec::new();
        if self.journal().is_some() {
            let root = observation_root(&self.drive, token, parent).await?;
            for entry in &entries {
                if entry.kind != revolution_drive_domain::ItemKind::Folder {
                    let file = observed_member(&root, entry)?;
                    changes.push((file, Change::Deletion));
                }
            }
        }
        intent
            .send(
                self.journal(),
                &changes,
                async {
                    token.check().await?;
                    if self.drive.item(token, id).await? != *item {
                        return Err(PortError::isolation());
                    }
                    if let Some(journal) = self.journal() {
                        journal.check()?;
                        if journal.unresolved(&self.account)?.iter().any(|hold| {
                            hold.item
                                .as_ref()
                                .is_some_and(|entry| members.binary_search(entry).is_ok())
                        }) {
                            return Err(PortError::isolation());
                        }
                    }
                    self.drive.trash(token, id).await
                },
                |_| Ok(id.clone()),
            )
            .await?;
        self.record(token, ItemChange::Removed(id.clone())).await;
        Ok(())
    }

    async fn trashed_items(
        &self,
        token: &AccessToken,
    ) -> Result<Vec<revolution_drive_domain::TrashedItem>, PortError> {
        self.drive.trashed_items(token).await
    }

    /// What was inside a restored folder is still in the index: trashing
    /// removes only the trashed item from it.
    async fn restore(&self, token: &AccessToken, id: &DriveItemId) -> Result<DriveItem, PortError> {
        let entry = self.trash_entry(token, id).await?;
        self.restore_observed(token, &self.account, &entry).await
    }

    async fn restore_observed(
        &self,
        token: &AccessToken,
        account: &AccountId,
        entry: &revolution_drive_domain::TrashedItem,
    ) -> Result<DriveItem, PortError> {
        if *account != self.account {
            return Err(PortError::isolation());
        }
        let item =
            crate::ports::restore_checked(&self.drive, self.journal(), token, account, entry)
                .await?;
        self.record(token, ItemChange::Changed(item.clone())).await;
        Ok(item)
    }

    async fn download_range(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, PortError> {
        self.drive.download_range(token, id, offset, len).await
    }
}

fn moved_item(
    original: &DriveItem,
    item: &DriveItem,
    parent: &DriveItemId,
    name: &str,
) -> Result<DriveItemId, PortError> {
    if original.id != item.id || !crate::ports::same_move_content(original, item) {
        return Err(PortError::isolation());
    }
    destination(item, parent, name)
}

fn destination(
    item: &DriveItem,
    parent: &DriveItemId,
    name: &str,
) -> Result<DriveItemId, PortError> {
    if item.id.as_str().is_empty()
        || item.name != name
        || item.parents.as_slice() != std::slice::from_ref(parent)
    {
        return Err(PortError::isolation());
    }
    Ok(item.id.clone())
}
