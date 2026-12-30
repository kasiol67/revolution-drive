//! The desktop trash inside a streamed Drive.
//!
//! File managers do not delete: they move to the trash, which on a mount
//! other than home is `<mount>/.Trash-<uid>/` with `files/` (the items) and
//! `info/` (a `.trashinfo` description of each). Here that folder exists only
//! on this computer, and moving something into `files/` moves it to the Drive
//! trash, so "move to trash" behaves as in Drive. Restoring from the desktop
//! trash restores from the Drive trash. Emptying the desktop trash only
//! forgets the entries: Drive deletes trashed items for good after 30 days,
//! never Revolution Drive.

use std::time::SystemTime;

use revolution_drive_domain::ItemKind;
use revolution_drive_domain::local_name::drive_name;

use super::{Content, Entry, LocalDir, Node, NodeId, ROOT, StreamError, StreamingDrive};
use crate::AppError;
use crate::ports::{
    Authenticator, BlockCache, CredentialStore, DriveService, SettingsRepository, StagedTarget,
    StagingArea,
};

/// `.Trash-<uid>` (or `.Trash`), as the freedesktop.org trash specification names it.
pub(super) fn is_trash_name(name: &str) -> bool {
    name == ".Trash"
        || name
            .strip_prefix(".Trash-")
            .is_some_and(|uid| !uid.is_empty() && uid.chars().all(|c| c.is_ascii_digit()))
}

impl<A, C, D, K, S, G> StreamingDrive<'_, A, C, D, K, S, G>
where
    A: Authenticator,
    C: CredentialStore,
    D: DriveService,
    K: BlockCache,
    S: SettingsRepository,
    G: StagingArea,
{
    pub(super) fn local_dir(&self, node: NodeId) -> Option<LocalDir> {
        match self.state.table().content(node) {
            Some(Content::Local(kind)) => Some(kind),
            _ => None,
        }
    }

    /// The trash folder and its two subfolders; `None` for other names.
    pub(super) fn mkdir_local(
        &self,
        dir: NodeId,
        name: &str,
    ) -> Option<Result<Entry, StreamError>> {
        let kind = match (dir, self.local_dir(dir)) {
            (ROOT, None) if is_trash_name(name) => LocalDir::Trash,
            (_, Some(LocalDir::Trash)) if name == "files" => LocalDir::TrashFiles,
            (_, Some(LocalDir::Trash)) if name == "info" => LocalDir::TrashInfo,
            (_, Some(LocalDir::TrashFiles)) => LocalDir::Placeholder,
            (_, Some(_)) => return Some(Err(StreamError::NotPermitted)),
            _ => return None,
        };
        Some(self.add_local(dir, name, Content::Local(kind)))
    }

    /// A `.trashinfo` description, held in memory, or an empty placeholder
    /// in `files/`: trash-rs (COSMIC Files) creates one before renaming the
    /// trashed item over it, so that two deletions never collide.
    pub(super) fn create_local(
        &self,
        dir: NodeId,
        name: &str,
    ) -> Option<Result<Entry, StreamError>> {
        match self.local_dir(dir)? {
            LocalDir::TrashInfo | LocalDir::TrashFiles => {
                Some(self.add_local(dir, name, Content::TrashInfo(Vec::new())))
            }
            _ => Some(Err(StreamError::NotPermitted)),
        }
    }

    /// Writes into a `.trashinfo`; `None` if the node is not one.
    pub(super) fn write_local(
        &self,
        node: NodeId,
        offset: u64,
        data: &[u8],
    ) -> Result<Option<u32>, StreamError> {
        let _admission;
        let mut table = self.state.table();
        let Some(Content::TrashInfo(bytes)) = table.nodes.get_mut(&node).map(|n| &mut n.content)
        else {
            return Ok(None);
        };
        _admission = self.admit_effect()?;
        let start = usize::try_from(offset).map_err(|_| StreamError::NotPermitted)?;
        let end = start
            .checked_add(data.len())
            .ok_or(StreamError::NotPermitted)?;
        if bytes.len() < end {
            bytes.resize(end, 0);
        }
        bytes[start..end].copy_from_slice(data);
        Ok(Some(u32::try_from(data.len()).unwrap_or(u32::MAX)))
    }

    /// Resizes a `.trashinfo` (`u64::MAX`: leave as is); `false` if the
    /// node is not one.
    pub(super) fn resize_local(&self, node: NodeId, len: u64) -> Result<bool, StreamError> {
        let _admission;
        let mut table = self.state.table();
        match table.nodes.get_mut(&node).map(|n| &mut n.content) {
            Some(Content::TrashInfo(bytes)) => {
                if len != u64::MAX {
                    _admission = self.admit_effect()?;
                    bytes.resize(usize::try_from(len).unwrap_or(usize::MAX), 0);
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Removes an entry of the desktop trash (emptying it, or a deleted
    /// description). Never deletes anything in Drive.
    pub(super) fn remove_local(&self, dir: NodeId, name: &str) -> Result<bool, StreamError> {
        let mut update = self.begin_view_update()?;
        let table = &mut *update.table;
        let Some(children) = table.local_children.get_mut(&dir) else {
            return Ok(false);
        };
        let before = children.len();
        let mut removed = Vec::new();
        children.retain(|(child, id)| {
            let keep = child != name;
            if !keep {
                removed.push(*id);
            }
            keep
        });
        let found = children.len() != before;
        // Whatever was inside goes too.
        while let Some(id) = removed.pop() {
            if let Some(inner) = table.local_children.remove(&id) {
                removed.extend(inner.into_iter().map(|(_, id)| id));
            }
            table.withdrawn.remove(&id);
            table.nodes.remove(&id);
        }
        Ok(found)
    }

    /// Moving something into the desktop trash's `files/`: to the Drive trash.
    pub(super) async fn move_to_trash(
        &self,
        dir: NodeId,
        name: &str,
        trash_files: NodeId,
        new_name: &str,
    ) -> Result<(), StreamError> {
        let source = self.lookup(dir, name).await?.ok_or(StreamError::NotFound)?;
        let content = self
            .state
            .table()
            .content(source.attr.id)
            .ok_or(StreamError::NotFound)?;
        let parent = self.folder_of(dir)?;
        let mut clean_stage = None;
        let (id, is_dir) = match content {
            Content::File { id, .. } | Content::Shortcut { id, .. } => (id, false),
            Content::Folder(id) => (id, true),
            Content::Staged(key) => {
                let target = self
                    .state
                    .table()
                    .staged
                    .get(&key)
                    .map(|s| s.file.target.clone());
                self.protect_stage(&key)?;
                clean_stage = Some(key.clone());
                match target {
                    Some(StagedTarget::Existing { id, .. }) => (id, false),
                    // Never uploaded: nothing in Drive to trash.
                    _ => {
                        self.drop_staged(&key)?;
                        self.state.table().invalidate(dir);
                        return Ok(());
                    }
                }
            }
            _ => return Err(StreamError::NotPermitted),
        };
        let original = self
            .state
            .table()
            .observed
            .get(&source.attr.id)
            .cloned()
            .ok_or(StreamError::NotPermitted)?;
        let _retiring = self
            .trash_item(source.attr.id, &id, &parent, crate::ports::TrashScope::Tree)
            .await?;
        if self.drive.journal().is_some_and(|j| j.stop_transfer()) {
            return Err(StreamError::NotPermitted);
        }
        let token = self.tokens.access_token(self.account).await?;
        let selected = self
            .drive
            .trash_entry(&token, &id)
            .await
            .map_err(AppError::Drive)?;
        if selected.item.id != original.id
            || selected.item.parents != original.parents
            || selected.item.name != original.name
            || !crate::ports::same_move_content(&original, &selected.item)
        {
            return Err(StreamError::NotPermitted);
        }
        let mut update = self.begin_view_update()?;
        if !matches!(
            update.table.content(trash_files),
            Some(Content::Local(LocalDir::TrashFiles))
        ) || update.table.by_key.get(&(dir, id.to_string())) != Some(&source.attr.id)
            || update.table.withdrawn.get(&source.attr.id) != Some(&original)
        {
            return Err(StreamError::NotPermitted);
        }
        if let Some(key) = clean_stage {
            if !matches!(update.table.content(source.attr.id), Some(Content::Staged(current)) if current == key)
            {
                return Err(StreamError::NotPermitted);
            }
            self.discard_stage(&mut update, &key)?;
        }
        let table = &mut *update.table;
        table.invalidate(source.attr.id);
        table.invalidate(dir);
        // Same node: the kernel keeps the moved file's inode under its new name.
        put_local(
            table,
            trash_files,
            new_name,
            source.attr.id,
            Content::Trashed {
                selected: Box::new(selected),
                dir: is_dir,
            },
        );
        Ok(())
    }

    /// Moving something out of the desktop trash: restored from the Drive
    /// trash, then moved if it goes elsewhere than where it was.
    pub(super) async fn restore_from_trash(
        &self,
        dir: NodeId,
        name: &str,
        new_dir: NodeId,
        new_name: &str,
    ) -> Result<(), StreamError> {
        let entry = {
            let table = self.state.table();
            table
                .local_children
                .get(&dir)
                .and_then(|c| c.iter().find(|(n, _)| n == name).map(|(_, id)| *id))
                .and_then(|node| Some((node, table.content(node)?)))
        };
        let Some((
            node,
            Content::Trashed {
                selected,
                dir: is_dir,
            },
        )) = entry
        else {
            return Err(StreamError::NotPermitted);
        };
        let new_parent = self.folder_of(new_dir)?;
        let token = self.tokens.access_token(self.account).await?;
        self.check_folders(&token, &new_parent).await?;
        let [prior] = selected.item.parents.as_slice() else {
            return Err(StreamError::NotPermitted);
        };
        if prior != &new_parent {
            self.check_folders(&token, prior).await?;
        }
        if !self
            .policy()?
            .permits_provider(&selected.item.name, &selected.item.kind)
            || !self.policy()?.permits_provider(
                &drive_name(new_name, &selected.item.kind),
                &selected.item.kind,
            )
            || !self.policy()?.permits(new_name, is_dir)
        {
            return Err(StreamError::NotPermitted);
        }
        let id = selected.item.id.clone();
        let item = self
            .drive
            .restore_observed(&token, &self.account.id, &selected)
            .await
            .map_err(AppError::Drive)?;
        let kind = if is_dir {
            ItemKind::Folder
        } else {
            item.kind.clone()
        };
        let wanted_name = drive_name(new_name, &kind);
        let old_parent = item.parents.first().cloned();
        let item = if old_parent.as_ref() != Some(&new_parent) || item.name != wanted_name {
            let from = old_parent.unwrap_or_else(|| new_parent.clone());
            self.drive
                .move_observed(&token, &item, &from, &new_parent, &wanted_name)
                .await
                .map_err(AppError::Drive)?
        } else {
            item
        };
        let mut update = self.begin_view_update()?;
        let table = &mut *update.table;
        if !matches!(table.content(node), Some(Content::Trashed { selected: current, .. }) if current == selected)
            || !matches!(table.content(new_dir), Some(Content::Folder(parent)) if parent == new_parent)
        {
            return Err(StreamError::NotPermitted);
        }
        let children = table
            .local_children
            .get_mut(&dir)
            .ok_or(StreamError::NotFound)?;
        let slot = children
            .iter()
            .position(|(n, id)| n == name && *id == node)
            .ok_or(StreamError::NotFound)?;
        children.remove(slot);
        // Same node again, now the restored item.
        if let Some(content) = super::content_of(&item) {
            table.nodes.insert(
                node,
                Node {
                    content,
                    modified: item.modified,
                },
            );
        }
        table.invalidate(node);
        table.withdrawn.remove(&node);
        table.observed.insert(node, item);
        table.by_key.insert((new_dir, id.to_string()), node);
        table.invalidate(new_dir);
        Ok(())
    }

    /// Renames an entry within the desktop trash, replacing any of that name.
    pub(super) fn rename_local(
        &self,
        dir: NodeId,
        name: &str,
        new_dir: NodeId,
        new_name: &str,
    ) -> Result<(), StreamError> {
        let mut update = self.begin_view_update()?;
        let table = &mut *update.table;
        let children = table
            .local_children
            .get_mut(&dir)
            .ok_or(StreamError::NotFound)?;
        let index = children
            .iter()
            .position(|(n, _)| n == name)
            .ok_or(StreamError::NotFound)?;
        let (_, id) = children.remove(index);
        let target = table.local_children.entry(new_dir).or_default();
        target.retain(|(n, _)| n != new_name);
        target.push((new_name.to_owned(), id));
        Ok(())
    }

    fn add_local(&self, dir: NodeId, name: &str, content: Content) -> Result<Entry, StreamError> {
        let mut update = self.begin_view_update()?;
        let table = &mut *update.table;
        let id = table.next;
        table.next += 1;
        put_local(table, dir, name, id, content);
        let attr = table.attr(id).expect("just added");
        Ok(Entry {
            name: name.to_owned(),
            attr,
        })
    }
}

/// Puts node `id` with `content` in a local folder, replacing any entry of that name.
fn put_local(table: &mut super::Table, dir: NodeId, name: &str, id: NodeId, content: Content) {
    table.nodes.insert(
        id,
        Node {
            content,
            modified: SystemTime::now(),
        },
    );
    let children = table.local_children.entry(dir).or_default();
    children.retain(|(child, _)| child != name);
    children.push((name.to_owned(), id));
}
