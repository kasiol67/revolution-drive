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
use crate::{AppError, TokenProvider};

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

    async fn before_create(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
    ) -> Result<std::collections::HashSet<DriveItemId>, PortError> {
        let mut known = self.index.known_ids(&self.account)?;
        known.insert(parent.clone());
        if self.index.journal().is_some() {
            for root in self.drive.drives(token).await? {
                known.insert(root.root);
            }
            for item in self.drive.fresh_children(token, parent).await? {
                known.insert(item.id);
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
        if self.ready() {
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

    async fn fresh_drives(&self, token: &AccessToken) -> Result<Vec<Drive>, PortError> {
        self.drive.fresh_drives(token).await
    }

    async fn fresh_children(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> Result<Vec<DriveItem>, PortError> {
        self.drive.fresh_children(token, folder).await
    }

    async fn children(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> Result<Vec<DriveItem>, PortError> {
        match self.known_children(folder) {
            Some(children) => Ok(children),
            None => self.drive.children(token, folder).await,
        }
    }

    /// Always from Drive: callers ask to check what is there now.
    async fn item(&self, token: &AccessToken, id: &DriveItemId) -> Result<DriveItem, PortError> {
        self.drive.item(token, id).await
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

    async fn create_folder(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
        name: &str,
    ) -> Result<DriveItem, PortError> {
        let observed = self.index.feed_revision()?;
        let known = self.before_create(token, parent).await?;
        let item = Intent::provider(&self.account, "stream-mkdir", None, Some(parent), name)
            .send(
                self.journal(),
                async {
                    let item = self.drive.create_folder(token, parent, name).await?;
                    self.verify_create(token, &known, &item).await?;
                    Ok(item)
                },
                |item| {
                    if item.kind != revolution_drive_domain::ItemKind::Folder {
                        return Err(PortError::isolation());
                    }
                    destination(item, parent, name)
                },
            )
            .await?;
        self.publish_creation(observed, token, &item).await?;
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
            UploadTarget::New { parent, name } => {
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
        let upload = async {
            let known = match target {
                UploadTarget::New { parent, .. } => Some(
                    self.before_create(token, parent)
                        .await
                        .map_err(PortError::before_upload)?,
                ),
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
            let item = self
                .drive
                .upload(token, target, size, modified, content)
                .await?;
            if let Some(ids) = &known {
                self.verify_create(token, ids, &item).await?;
                if !matches!(&item.kind,revolution_drive_domain::ItemKind::File{size:n,md5:Some(hash)} if *n==size && expected.as_ref()==Some(hash))
                {
                    return Err(PortError::isolation());
                }
                if let UploadTarget::New { parent, name } = target {
                    destination(&item, parent, name)?;
                }
                // Confirm the journal only after the projection has accepted
                // this revision. A stale receipt stays visible for verification.
                self.publish_creation(observed, token, &item).await?;
            }
            Ok(item)
        };
        let item=intent.send(self.journal(),upload,|item|{
            if !matches!(&item.kind,revolution_drive_domain::ItemKind::File{size:n,md5:Some(hash)} if *n==size && expected.as_ref()==Some(hash)){return Err(PortError::isolation())}
            match target{
                UploadTarget::Existing(prior, _)=>{
                    if item.id!=prior.id || item.parents!=prior.parents || item.name!=prior.name{return Err(PortError::isolation())}
                    Ok(item.id.clone())
                },
                UploadTarget::New{parent,name}=>destination(item,parent,name)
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
        let item = intent
            .send(
                self.journal(),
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
            "{from:?}:{:?}:{:?}:{}:{to:?}:{:?}:{:?}:{}",
            source.name,
            source.modified,
            super::staged_version(source),
            target.name,
            target.modified,
            super::staged_version(target)
        );
        let item = intent
            .send(
                self.journal(),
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
            "{scope:?}:{:?}:{}",
            item.modified,
            super::staged_version(item)
        );
        intent
            .send(
                self.journal(),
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
