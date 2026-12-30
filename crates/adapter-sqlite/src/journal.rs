//! State transitions use compare-and-set. Unknown outcomes never return to the retry queue.
use super::{
    SqliteSyncState,
    mass::{Event, Outcome, ReceiptEffect},
    profile, store_item,
};
use revolution_drive_application::ports::{
    ConflictHold, Intent, Journal, Mapping, Operation, PortError, ShortcutTitles,
};
use revolution_drive_domain::{AccountId, DriveItemId};
use rusqlite::{Connection, Error, OptionalExtension, Row, params};
use std::path::Path;

fn verified(condition: bool) -> rusqlite::Result<()> {
    if condition {
        Ok(())
    } else {
        Err(Error::InvalidQuery)
    }
}

// Mirror uploads can carry source evidence. Keep the v4 table layout and
// segment preimages intact. Never infer an absent source during replay.
fn revision(intent: &Intent) -> rusqlite::Result<String> {
    if !intent.route.is_empty() {
        verified(
            matches!(intent.action.as_str(), "create" | "mkdir")
                && (intent.source.is_none() || intent.action == "create")
                && intent.route.len() <= 256
                && intent.route.first() == intent.parent.as_ref()
                && intent
                    .route
                    .iter()
                    .all(revolution_drive_application::ports::valid_id),
        )?;
        return Ok(format!(
            "mirror-route/1/{}/{}",
            intent
                .route
                .iter()
                .map(DriveItemId::as_str)
                .collect::<Vec<_>>()
                .join(","),
            source_revision(intent)?
        ));
    }
    source_revision(intent)
}

fn source_revision(intent: &Intent) -> rusqlite::Result<String> {
    if let Some(s) = intent.source {
        verified(
            (intent.action == "update"
                || (intent.action == "create"
                    && !intent.route.is_empty()
                    && intent
                        .revision
                        .starts_with(&format!("source:{}:{}:", s.inode, s.size))))
                && s.inode != 0
                && !intent.revision.is_empty()
                && intent.digest.is_some(),
        )?;
        return Ok(format!(
            "mirror-source/1/{}/{}/{}/{}",
            s.device, s.inode, s.size, intent.revision
        ));
    }
    Ok(intent.revision.clone())
}

fn decode(
    action: &str,
    stored: String,
) -> rusqlite::Result<(
    String,
    Option<revolution_drive_application::ports::MirrorSource>,
)> {
    if !matches!(action, "update" | "create") || !stored.starts_with("mirror-source") {
        return Ok((stored, None));
    }
    let mut fields = stored
        .strip_prefix("mirror-source/1/")
        .ok_or(Error::InvalidQuery)?
        .splitn(4, '/');
    let mut number = || {
        fields
            .next()
            .and_then(|n| n.parse::<u64>().ok().filter(|v| v.to_string() == n))
            .ok_or(Error::InvalidQuery)
    };
    let source = revolution_drive_application::ports::MirrorSource {
        device: number()?,
        inode: number()?,
        size: number()?,
    };
    let prior = fields.next().ok_or(Error::InvalidQuery)?;
    verified(source.inode != 0 && !prior.is_empty() && !prior.starts_with("mirror-source"))?;
    if action == "create" {
        verified(prior.starts_with(&format!("source:{}:{}:", source.inode, source.size)))?;
    }
    Ok((prior.to_owned(), Some(source)))
}

pub(super) fn read(row: &Row<'_>) -> rusqlite::Result<Operation> {
    let action: String = row.get("intent")?;
    let raw: String = row.get("revision")?;
    let mut item = row
        .get::<_, Option<String>>("item_id")?
        .map(DriveItemId::new);
    let (planned, original) = if let Some(prior) = raw.strip_prefix("drive-create/1/") {
        verified(
            matches!(
                action.as_str(),
                "create" | "stream-create" | "mkdir" | "stream-mkdir"
            ) && item
                .as_ref()
                .is_some_and(revolution_drive_application::ports::valid_id)
                && !prior.starts_with("drive-create/"),
        )?;
        (item.take(), prior.to_owned())
    } else {
        verified(!raw.starts_with("drive-create/"))?;
        (None, raw)
    };
    let (patch, original) = if let Some(value) = original.strip_prefix("drive-patch/1/") {
        let mut fields = value.splitn(5, '/');
        let attempt: u32 = fields
            .next()
            .ok_or(Error::InvalidQuery)?
            .parse()
            .map_err(|_| Error::InvalidQuery)?;
        let base: u64 = fields
            .next()
            .ok_or(Error::InvalidQuery)?
            .parse()
            .map_err(|_| Error::InvalidQuery)?;
        let marker = fields.next().ok_or(Error::InvalidQuery)?.to_owned();
        let root = DriveItemId::new(fields.next().ok_or(Error::InvalidQuery)?);
        let prior = fields.next().ok_or(Error::InvalidQuery)?;
        let (route, prior) = if let Some(value) = prior.strip_prefix("patch-route/1/") {
            let (path, raw) = value.split_once('/').ok_or(Error::InvalidQuery)?;
            let route: Vec<_> = path.split(',').take(257).map(DriveItemId::new).collect();
            verified(
                action == "update"
                    && route.len() <= 256
                    && route.first().map(DriveItemId::as_str)
                        == row.get::<_, Option<String>>("parent_id")?.as_deref()
                    && route
                        .iter()
                        .all(revolution_drive_application::ports::valid_id)
                    && route.iter().collect::<std::collections::HashSet<_>>().len() == route.len(),
            )?;
            (route, raw)
        } else {
            (Vec::new(), prior)
        };
        verified(
            !prior.starts_with("patch-route")
                && matches!(action.as_str(), "update" | "stream-update")
                && item.is_some()
                && base > 0
                && base < u64::MAX
                && attempt > 0
                && attempt <= row.get::<_, u32>("attempts")?
                && marker
                    .parse::<u128>()
                    .is_ok_and(|n| n.to_string() == marker)
                && revolution_drive_application::ports::valid_id(&root)
                && !prior.starts_with("drive-patch/")
                && !prior.is_empty(),
        )?;
        (
            Some(revolution_drive_application::ports::PatchProof {
                route,
                base,
                attempt,
                marker,
                root,
            }),
            prior.to_owned(),
        )
    } else {
        verified(!original.starts_with("drive-patch/"))?;
        (None, original)
    };
    let (route, original) = if let Some(value) = original.strip_prefix("mirror-route/1/") {
        let (chain, source) = value.split_once('/').ok_or(Error::InvalidQuery)?;
        let route: Vec<_> = chain.split(',').take(257).map(DriveItemId::new).collect();
        verified(
            matches!(action.as_str(), "create" | "mkdir")
                && route.len() <= 256
                && route.first().map(DriveItemId::as_str)
                    == row.get::<_, Option<String>>("parent_id")?.as_deref()
                && route
                    .iter()
                    .all(revolution_drive_application::ports::valid_id)
                && route.iter().collect::<std::collections::HashSet<_>>().len() == route.len()
                && !source.starts_with("mirror-route"),
        )?;
        (route, source.to_owned())
    } else {
        verified(!original.starts_with("mirror-route"))?;
        (Vec::new(), original)
    };
    let (revision, source) = decode(&action, original)?;
    if action == "create" && source.is_some() {
        verified(!route.is_empty() && row.get::<_, Option<String>>("digest")?.is_some())?;
    }
    Ok(Operation {
        patch,
        planned,
        id: row.get("operation_id")?,
        phase: row.get("phase")?,
        attempts: row.get("attempts")?,
        intent: Intent {
            route,
            account: AccountId::new(row.get::<_, String>("account_id")?),
            drive: row.get("drive_id")?,
            item,
            provider_name: row.get("provider_name")?,
            replacement: row
                .get::<_, Option<String>>("replacement_id")?
                .map(DriveItemId::new),
            parent: row
                .get::<_, Option<String>>("parent_id")?
                .map(DriveItemId::new),
            path: row.get::<_, String>("path")?.into(),
            action,
            revision,
            source,
            stage: row.get("stage")?,
            digest: row.get("digest")?,
            version: row.get("version_id")?,
        },
    })
}
// Reject stale clicks before considering an additional technical
// point. The transition repeats its compare-and-set inside SQLite.
pub(super) fn manual_ready(c: &Connection, op: &Operation, now: i64) -> rusqlite::Result<()> {
    verified(
        lookup(c, op)? == *op
            && op.budgeted()
            && matches!(op.phase.as_str(), "retry" | "uncertain"),
    )?;
    allow_operation(c, &op.intent)?;
    verified(c.prepare("SELECT 1 FROM operations JOIN upload_budget USING(operation_id) WHERE operation_id=? AND terminal=1 AND retry_at<=?")?.exists(params![op.id,now])?)
}
pub(super) fn lookup(db: &Connection, op: &Operation) -> rusqlite::Result<Operation> {
    let found = db.query_row(
        "SELECT * FROM operations WHERE operation_id=?1",
        [&op.id],
        read,
    )?;
    verified(found.intent == op.intent && found.planned == op.planned)?;
    Ok(found)
}

/// Reuse the read-only half of a receipt for evidence after a stop.
/// The late path may neither repair mappings nor advance the SQL journal.
pub(super) fn receipt_baseline(
    c: &Connection,
    op: &Operation,
    actual: &Operation,
    result: &DriveItemId,
    mappings: &[Mapping],
) -> rusqlite::Result<Option<super::SyncedItem>> {
    let account = &op.intent.account;
    let moving = matches!(actual.intent.action.as_str(), "move" | "move-local");
    if moving {
        check_move_receipt(&actual.intent, result, mappings)?;
    }
    if matches!(
        op.intent.action.as_str(),
        "stream-create" | "stream-mkdir" | "create" | "mkdir"
    ) {
        verified(op.intent.item.is_none() && op.intent.parent.as_ref() != Some(result))?;
        // Only a live Stream receipt checked against the prior ID snapshot
        // can coincide with a matching name published by an early feed.
        let live_create = actual.phase == "sending"
            && matches!(op.intent.action.as_str(), "stream-create" | "stream-mkdir");
        check_creation_claims(c, op, result, live_create)?;
        verified(!c.prepare("SELECT 1 FROM synced_items WHERE account_id=?1 AND (item_id=?2 OR selection_id=?2)
                    UNION ALL SELECT 1 FROM stream_names WHERE account_id=?1 AND folder_id=?2
                    UNION ALL SELECT 1 FROM conflicts WHERE account_id=?1 AND item_id=?2
                    UNION ALL SELECT 1 FROM operations WHERE account_id=?1 AND operation_id!=?3
                      AND (item_id=?2 OR replacement_id=?2 OR result_id=?2 OR parent_id=?2 OR drive_id=?2)")?
                    .exists(params![account.as_str(),result.as_str(),op.id])?)?;
    }
    let mut original = None;
    if !mappings.is_empty() {
        original = c
            .query_row(
                "SELECT * FROM synced_items WHERE account_id=?1 AND item_id=?2",
                params![account.as_str(), result.as_str()],
                super::row_to_item,
            )
            .optional()?;
        if op.intent.action == "create"
            && let Some(inode) = op.intent.local_source()
        {
            verified(
                original.is_none()
                    && matches!(mappings,[Mapping::Save(item)] if item.local_inode==inode && item.path==op.intent.path && item.remote_md5==op.intent.digest),
            )?;
        } else if op.intent.action == "mkdir" && op.planned.is_some() {
            let inode = op
                .intent
                .revision
                .strip_prefix("directory/1/")
                .and_then(|v| v.split_once('/'))
                .and_then(|(_, i)| i.parse::<u64>().ok())
                .filter(|i| *i != 0)
                .ok_or(Error::InvalidQuery)?;
            verified(
                original.is_none()
                    && matches!(mappings,[Mapping::Save(item)] if item.kind==super::SyncedKind::Folder && item.local_inode==inode && item.path==op.intent.path),
            )?;
        } else {
            verified(
                original.as_ref().map(|s| s.revision()).unwrap_or_default() == op.intent.revision,
            )?;
        }
        if op.intent.action == "mkdir-local" {
            verified(
                original
                    .as_ref()
                    .is_none_or(|previous| previous.kind == super::SyncedKind::Folder),
            )?;
        }
    }
    if moving {
        check_move_scope(
            c,
            &actual.intent,
            original.as_ref().ok_or(Error::InvalidQuery)?,
            mappings,
        )?;
    }
    if op.intent.action == "mkdir-local" {
        verified(
            matches!(mappings,[Mapping::Save(row)] if row.id==*result && row.path==op.intent.path
                    && row.kind==super::SyncedKind::Folder && row.local_inode!=0 && op.intent.parent.as_ref()==Some(&row.selection)),
        )?;
    }
    if op.intent.action == "trash" {
        let members = trash_members(c, &op.intent)?;
        allow_operation(c, &op.intent)?;
        let holds = unresolved_rows(c, account)?;
        verified(
            !holds
                .iter()
                .any(|h| h.item.as_ref().is_some_and(|id| members.contains(id))),
        )?;
        verified(
            members.len() == mappings.len()
                && members
                    .iter()
                    .zip(mappings)
                    .all(|(id, mapping)| matches!(mapping, Mapping::Remove(actual) if actual==id)),
        )?;
    }
    for mapping in mappings {
        match mapping {
            Mapping::Save(item) => {
                verified(&item.id == result || moving)?;
                if moving {
                    let prior = c.query_row(
                        "SELECT * FROM synced_items WHERE account_id=?1 AND item_id=?2",
                        params![account.as_str(), item.id.as_str()],
                        super::row_to_item,
                    )?;
                    verified(prior.kind == item.kind)?;
                    if &item.id != result {
                        let root = original.as_ref().ok_or(Error::InvalidQuery)?;
                        let suffix = prior
                            .path
                            .strip_prefix(&root.path)
                            .map_err(|_| Error::InvalidQuery)?;
                        verified(
                            root.kind == super::SyncedKind::Folder
                                && !suffix.as_os_str().is_empty()
                                && actual.intent.path.join(suffix).as_os_str()
                                    == item.path.as_os_str(),
                        )?;
                        // Moving the parent grants no new evidence about a child.
                        let mut expected = prior.clone();
                        verified(prior.selection == root.selection)?;
                        expected.path = item.path.clone();
                        expected.selection = item.selection.clone();
                        verified(expected == *item)?;
                    }
                }
            }
            Mapping::Remove(id) => verified(
                op.intent.action == "trash" || (id == result && op.intent.action == "remove-local"),
            )?,
        }
    }
    Ok(original)
}

/// Validate the receipt against the stored step even on an idempotent retry.
/// A later step may already have moved the same ID elsewhere.
fn check_move_receipt(
    intent: &Intent,
    result: &DriveItemId,
    mappings: &[Mapping],
) -> rusqlite::Result<()> {
    verified(intent.item.as_ref() == Some(result))?;
    if let Some(digest) = &intent.digest {
        verified(
            !digest.is_empty()
                && intent.provider_name.is_some()
                && intent.parent.is_some()
                && matches!(mappings, [Mapping::Save(row)]
                    if &row.id == result && row.kind == super::SyncedKind::GoogleDoc
                    && row.local_inode != 0 && row.remote_md5.as_ref() == Some(digest)),
        )?;
    }
    let mut selection = None;
    for mapping in mappings {
        let Mapping::Save(item) = mapping else {
            return Err(Error::InvalidQuery);
        };
        if &item.id == result {
            // A provider move can also record refreshed metadata for this ID.
            verified(
                selection
                    .is_none_or(|previous| intent.action == "move" && previous == &item.selection)
                    && item.path.as_os_str() == intent.path.as_os_str(),
            )?;
            selection = Some(&item.selection);
        } else {
            verified(item.path != intent.path && item.path.starts_with(&intent.path))?;
        }
    }
    let selection = selection.ok_or(Error::InvalidQuery)?;
    verified(
        mappings
            .iter()
            .all(|m| matches!(m, Mapping::Save(s) if &s.selection==selection)),
    )
}

fn check_move_scope(
    db: &Connection,
    intent: &Intent,
    root: &super::SyncedItem,
    mappings: &[Mapping],
) -> rusqlite::Result<()> {
    // Validate the entire step before storing even the first mapping.
    let next = mappings
        .iter()
        .find_map(|m| match m {
            Mapping::Save(item) if item.id == root.id => Some(item),
            _ => None,
        })
        .ok_or(Error::InvalidQuery)?;
    if matches!(intent.action.as_str(), "move-local" | "move")
        && root.kind == super::SyncedKind::GoogleDoc
    {
        if intent.digest.is_some() {
            // Checked replacement publishes a separate, verified inode.
            // Retagging the moved source cannot stand in for that write.
            verified(root.local_inode != 0 && next.local_inode != root.local_inode)?;
        } else {
            // A path-only step cannot establish a different shortcut baseline.
            let mut expected = root.clone();
            expected.path = intent.path.clone();
            verified(mappings.len() == 1 && &expected == next)?;
        }
    }
    let parent = intent.parent.as_ref();
    let destination = intent.path.parent().and_then(Path::to_str);
    let known = db
        .prepare_cached(
            "SELECT selection_id,local_inode FROM synced_items
        WHERE account_id=?1 AND item_id=?2 AND path=?3 AND kind='folder'",
        )?
        .query_row(
            params![
                intent.account.as_str(),
                parent.map(DriveItemId::as_str),
                destination
            ],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?;
    if next.selection != root.selection {
        verified(
            matches!(
                root.kind,
                super::SyncedKind::File | super::SyncedKind::Folder
            ) && parent.is_some_and(|id| id != &root.id)
                && known.as_ref().is_some_and(|(selection, inode)| {
                    selection == next.selection.as_str() && *inode != 0
                }),
        )?;
    } else if let Some((selection, _)) = known {
        verified(selection == next.selection.as_str())?;
    }
    if root.kind != super::SyncedKind::Folder {
        return verified(
            !db.prepare_cached(
                "SELECT 1 FROM synced_items WHERE account_id=?1 AND path=?2 AND item_id!=?3",
            )?
            .exists(params![
                intent.account.as_str(),
                intent.path.to_str(),
                root.id.as_str()
            ])?,
        );
    }
    // Require every saved descendant. A cycle can use a destination only
    // after the preceding step has released its mappings.
    let mut children = std::collections::HashSet::new();
    for mapping in mappings {
        if let Mapping::Save(item) = mapping
            && item.id != root.id
        {
            verified(children.insert(item.id.as_str()))?;
        }
    }
    let mut query =
        db.prepare("SELECT item_id,path FROM synced_items WHERE account_id=?1 AND item_id!=?2")?;
    let mut rows = query.query(params![intent.account.as_str(), root.id.as_str()])?;
    while let Some(row) = rows.next()? {
        let path: String = row.get(1)?;
        let path = Path::new(&path);
        verified(!path.starts_with(&intent.path))?;
        if path.starts_with(&root.path) {
            verified(children.remove(row.get::<_, String>(0)?.as_str()))?;
        }
    }
    verified(children.is_empty())
}

fn trash_members(c: &Connection, intent: &Intent) -> rusqlite::Result<Vec<DriveItemId>> {
    let mut statement = c.prepare("SELECT * FROM synced_items WHERE account_id=?1")?;
    let rows = statement
        .query_map([intent.account.as_str()], super::row_to_item)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let root = rows
        .iter()
        .find(|row| Some(&row.id) == intent.item.as_ref())
        .ok_or(Error::InvalidQuery)?;
    let (manifest, members) = root.trash_manifest(rows.iter());
    verified(
        root.path == intent.path
            && root.revision() == intent.revision
            && intent.digest.as_ref() == Some(&manifest),
    )?;
    Ok(members)
}

#[derive(Clone, Copy)]
struct RetryTime {
    now: i64,
    start: i64,
}
impl RetryTime {
    fn deadline(self, delay: i64) -> i64 {
        // A terminal round without a provider hold allows an immediate manual retry.
        if delay == 0 {
            self.now
        } else {
            self.start.saturating_add(delay)
        }
    }

    fn sample() -> Result<Self, PortError> {
        Self::at(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(PortError::new)?,
        )
    }
    fn at(time: std::time::Duration) -> Result<Self, PortError> {
        Ok(Self {
            now: time.as_secs().try_into().map_err(PortError::new)?,
            start: profile::deadline_base(time)
                .try_into()
                .map_err(PortError::new)?,
        })
    }
}
#[cfg(test)]
impl From<i64> for RetryTime {
    fn from(now: i64) -> Self {
        Self { now, start: now }
    }
}

fn clock() -> Result<i64, PortError> {
    i64::try_from(profile::now().map_err(PortError::new)?).map_err(PortError::new)
}

fn unresolved_rows(c: &Connection, account: &AccountId) -> rusqlite::Result<Vec<ConflictHold>> {
    c.prepare("SELECT item_id,path,reason,revision FROM conflicts WHERE account_id=?1 AND decision IS NULL
        AND reason NOT IN ('deletion-unconfirmed','cannot-delete','unknown-outcome') ORDER BY rowid")?
        .query_map([account.as_str()],|row|{
            let item:String=row.get(0)?;
            let path=std::path::PathBuf::from(row.get::<_,String>(1)?);
            verified(!path.as_os_str().is_empty() && path.components().all(|part|matches!(part,std::path::Component::Normal(_))))?;
            let fingerprint:String=row.get(3)?;
            let inode=fingerprint.strip_prefix("inode=").and_then(|v|v.split_once(':')).and_then(|(i,_)|i.parse().ok()).unwrap_or_default();
            let digest=fingerprint.split(':').nth(1).and_then(|v|v.strip_prefix("digest=")).filter(|v|v.len()==32 && v.bytes().all(|b|b.is_ascii_hexdigit())).map(str::to_owned);
            Ok(ConflictHold{item:(!item.is_empty()).then(||DriveItemId::new(item)),path,reason:row.get(2)?,inode,digest})
        })?.collect()
}

fn tree(intent: &Intent) -> rusqlite::Result<std::collections::BTreeSet<&str>> {
    if !matches!(intent.action.as_str(), "stream-trash" | "stream-replace") {
        return Ok(Default::default());
    }
    let Some(value) = &intent.digest else {
        return Ok(Default::default());
    };
    let text = value.strip_prefix("tree\n").ok_or(Error::InvalidQuery)?;
    let members: std::collections::BTreeSet<_> = text.split('\n').collect();
    let root = intent
        .replacement
        .as_ref()
        .or(intent.item.as_ref())
        .ok_or(Error::InvalidQuery)?;
    verified(
        !members.contains("")
            && members.contains(root.as_str())
            && members.len() == text.split('\n').count(),
    )?;
    Ok(members)
}

fn intersects(members: &std::collections::BTreeSet<&str>, other: &Intent) -> bool {
    [&other.item, &other.parent, &other.replacement]
        .into_iter()
        .flatten()
        .any(|id| members.contains(id.as_str()))
}

// A generated ID must be new even when a rebuilt projection no longer
// lists descendants retained by an earlier owner in the durable journal.
fn check_prior_subtrees(c: &Connection, result: &DriveItemId) -> rusqlite::Result<()> {
    let mut previous=c.prepare("SELECT * FROM operations WHERE intent IN ('stream-trash','stream-replace') AND digest IS NOT NULL")?;
    for previous in previous.query_map([], read)? {
        verified(!tree(&previous?.intent)?.contains(result.as_str()))?;
    }
    Ok(())
}

fn check_creation_claims(
    c: &Connection,
    op: &Operation,
    result: &DriveItemId,
    live: bool,
) -> rusqlite::Result<()> {
    use revolution_drive_domain::{
        ItemKind,
        local_name::{assign_names_keeping, local_name},
    };
    let owner = op.intent.account.as_str();
    check_prior_subtrees(c, result)?;
    let mut aliases =
        c.prepare("SELECT folder_id,name FROM stream_names WHERE account_id=?1 AND item_id=?2")?;
    let mut rows = aliases.query(params![owner, result.as_str()])?;
    if let Some(row) = rows.next()? {
        let folder: String = row.get(0)?;
        let name: String = row.get(1)?;
        verified(
            live && rows.next()?.is_none()
                && op.intent.parent.as_ref().map(DriveItemId::as_str) == Some(folder.as_str()),
        )?;
        let raw = op
            .intent
            .provider_name
            .as_ref()
            .ok_or(Error::InvalidQuery)?;
        let kind = if op.intent.action == "stream-mkdir" {
            ItemKind::Folder
        } else {
            ItemKind::File { size: 0, md5: None }
        };
        let siblings=c.prepare("SELECT item_id,name FROM stream_names WHERE account_id=?1 AND folder_id=?2 AND item_id!=?3")?
            .query_map(params![owner,folder,result.as_str()],|r|Ok((DriveItemId::new(r.get::<_,String>(0)?),r.get::<_,String>(1)?)))?
            .collect::<rusqlite::Result<std::collections::BTreeMap<_,_>>>()?;
        let assigned = assign_names_keeping(
            siblings
                .iter()
                .map(|(id, alias)| (id, alias.clone()))
                .chain([(result, local_name(raw, &kind))]),
            |id| siblings.get(id).cloned(),
        );
        verified(assigned.get(result) == Some(&name))?;
    }
    Ok(())
}

// An ordinary write cannot detach an unanswered prompt from its mapping.
// Verified adoption, moves, restoration and Trash have dedicated transactions.
pub(super) fn guard_prompt(
    c: &Connection,
    account: &AccountId,
    id: &DriveItemId,
) -> rusqlite::Result<()> {
    verified(
        !c.prepare(
            "SELECT 1 FROM conflicts p JOIN synced_items s ON s.account_id=p.account_id
        WHERE p.account_id=?1 AND s.item_id=?2 AND p.decision IS NULL
        AND p.reason IN ('deletion-unconfirmed','cannot-delete')
        AND (p.item_id=s.item_id OR instr(s.path || '/',p.path || '/')=1)",
        )?
        .exists(params![account.as_str(), id.as_str()])?,
    )
}

// Only a verified move of a whole mapped folder can carry the unresolved
// local copy. No file operation can use this exception. Recheck the same
// proof for dispatch and for the atomic mapping and conflict transition.
fn carried_conflicts(
    c: &Connection,
    intent: &Intent,
    holds: &[ConflictHold],
) -> rusqlite::Result<Vec<(usize, String)>> {
    let mut carried = Vec::new();
    if holds.is_empty() || !matches!(intent.action.as_str(), "move" | "move-local") {
        return Ok(carried);
    }
    let Some(id) = &intent.item else {
        return Ok(carried);
    };
    let saved = |key: &DriveItemId| {
        c.query_row(
            "SELECT * FROM synced_items WHERE account_id=?1 AND item_id=?2",
            params![intent.account.as_str(), key.as_str()],
            super::row_to_item,
        )
        .optional()
    };
    let Some(root) = saved(id)? else {
        return Ok(carried);
    };
    if root.kind != super::SyncedKind::Folder
        || root.local_inode == 0
        || root.revision() != intent.revision
    {
        return Ok(carried);
    }
    for (index, h) in holds.iter().enumerate() {
        let Some(child) = h.item.as_ref() else {
            continue;
        };
        let Some(row) = saved(child)? else { continue };
        let Ok(suffix) = row.path.strip_prefix(&root.path) else {
            continue;
        };
        if suffix.as_os_str().is_empty() {
            continue;
        }
        let physical = if intent.action == "move" {
            intent.path.join(suffix)
        } else {
            row.path.clone()
        };
        let digest = h.digest.as_ref().ok_or(Error::InvalidQuery)?;
        let revision = format!("inode={}:digest={digest}:carry:{}", h.inode, row.revision());
        verified(row.kind==super::SyncedKind::File && row.selection==root.selection
            && h.reason=="remote-deletion" && h.inode!=0 && h.inode==row.local_inode && h.path==physical
            && holds.iter().filter(|other|other.item==h.item).count()==1
            && !c.prepare_cached("SELECT 1 FROM synced_items WHERE account_id=? AND local_inode=? AND item_id!=?")?
                .exists(params![intent.account.as_str(),h.inode as i64,child.as_str()])?
            && c.prepare_cached("SELECT 1 FROM conflicts WHERE account_id=? AND item_id=? AND path=? AND reason='remote-deletion' AND revision=? AND decision IS NULL")?
                .exists(params![intent.account.as_str(),child.as_str(),h.path.to_str(),revision])?)?;
        carried.push((index, revision));
    }
    Ok(carried)
}

fn allow_operation(c: &Connection, intent: &Intent) -> rusqlite::Result<()> {
    if intent.action == "remove-local" {
        guard_prompt(
            c,
            &intent.account,
            intent.item.as_ref().ok_or(Error::InvalidQuery)?,
        )?;
    }
    let mut holds = unresolved_rows(c, &intent.account)?;
    for (index, _) in carried_conflicts(c, intent, &holds)?.into_iter().rev() {
        holds.remove(index);
    }
    let members = tree(intent)?;
    verified(!holds.iter().any(|h| {
        h.item
            .as_ref()
            .is_some_and(|id| members.contains(id.as_str()))
    }))?;
    // Check both directions at queue and dispatch, including after a crash.
    let mut statement = c.prepare(
        "SELECT * FROM operations WHERE account_id=?1 AND phase NOT IN ('confirmed','preserved')",
    )?;
    for entry in statement.query_map([intent.account.as_str()], read)? {
        let entry = entry?;
        let other = entry.intent;
        if other != *intent {
            if let Some(id) = &entry.planned {
                verified(
                    intent.parent.as_ref() != Some(id)
                        && intent.item.as_ref() != Some(id)
                        && intent.replacement.as_ref() != Some(id)
                        && !members.contains(id.as_str())
                        && intent.drive != id.as_str(),
                )?;
            }
            if other.action == "mkdir"
                && intent.action == "mkdir"
                && other.revision.starts_with("directory/1/")
            {
                verified(other.revision != intent.revision)?;
            }
            if other.action == "create"
                && intent.action == "create"
                && other.local_source().is_some()
            {
                verified(other.local_source() != intent.local_source())?;
            }
            let prior = tree(&other)?;
            verified(
                !intersects(&members, &other)
                    && !intersects(&prior, intent)
                    && members.is_disjoint(&prior),
            )?;
        }
    }
    if let Some(target) = &intent.replacement {
        verified(!holds.iter().any(|hold| hold.item.as_ref() == Some(target)))?;
        guard_mapping(c, &intent.account, target, None)?;
    }
    for hold in &holds {
        verified(
            !hold.protects(intent.item.as_ref(), &intent.path)
                && intent
                    .parent
                    .as_ref()
                    .is_none_or(|id| hold.item.as_ref() != Some(id)),
        )?;
    }
    if !holds.is_empty()
        && let Some(id) = &intent.item
        && let Some(row) = c
            .query_row(
                "SELECT * FROM synced_items WHERE account_id=?1 AND item_id=?2",
                params![intent.account.as_str(), id.as_str()],
                super::row_to_item,
            )
            .optional()?
    {
        verified(!holds.iter().any(|hold| hold.protects(Some(id), &row.path)))?;
    }
    Ok(())
}

pub(super) fn guard_mapping(
    c: &Connection,
    account: &AccountId,
    id: &DriveItemId,
    next: Option<&super::SyncedItem>,
) -> rusqlite::Result<()> {
    let holds = unresolved_rows(c, account)?;
    if holds.is_empty() {
        return Ok(());
    }
    let prior = c
        .query_row(
            "SELECT * FROM synced_items WHERE account_id=?1 AND item_id=?2",
            params![account.as_str(), id.as_str()],
            super::row_to_item,
        )
        .optional()?;
    // Deselect may revoke the inode without granting any new write authority.
    if let (Some(mut saved), Some(item)) = (prior.clone(), next) {
        saved.local_inode = 0;
        if &saved == item {
            return Ok(());
        }
    }
    for row in prior.iter().chain(next) {
        verified(!holds.iter().any(|hold| hold.protects(Some(id), &row.path)))?;
    }
    Ok(())
}

fn retire_prompt(
    c: &Connection,
    account: &AccountId,
    item: &DriveItemId,
    path: &Path,
    revision: &str,
) -> rusqlite::Result<()> {
    c.execute("UPDATE conflicts SET decision='restored' WHERE account_id=?1 AND item_id=?2 AND path=?3 AND reason IN ('deletion-unconfirmed','cannot-delete') AND revision=?4 AND decision IS NULL",
        params![account.as_str(),item.as_str(),path.to_str(),revision])?;
    Ok(())
}

fn interval(round: i64) -> i64 {
    match round {
        1 => 5,
        2 => 15,
        3 => 30,
        _ => 0,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadStatus {
    pub operation: Operation,
    pub writes: u32,
    pub probes: u32,
    pub last_at: u64,
    pub deadline: u64,
    pub terminal: bool,
    pub reason: String,
}
impl SqliteSyncState {
    pub fn uploads(&self) -> Result<Vec<UploadStatus>, PortError> {
        self.with(|c|c.prepare("SELECT o.*,u.writes,u.probes,u.last_at,u.terminal,u.reason FROM operations o JOIN upload_budget u USING(operation_id) WHERE o.phase NOT IN ('preserved','confirmed') ORDER BY o.operation_id")?
            .query_map([],|r|Ok(UploadStatus{operation:read(r)?,writes:r.get("writes")?,probes:r.get("probes")?,last_at:u64::try_from(r.get::<_,i64>("last_at")?).map_err(|_|Error::InvalidQuery)?,deadline:u64::try_from(r.get::<_,i64>("retry_at")?).map_err(|_|Error::InvalidQuery)?,terminal:r.get("terminal")?,reason:r.get("reason")?}))?.collect())
    }

    /// The caller previews this exact immutable revision. A second click cannot
    /// start another cycle and an unconfirmed request can only be verified.
    pub fn retry_upload(&self, op: &Operation) -> Result<(), PortError> {
        self.retry_at(op, clock()?)
    }
    fn retry_at(&self, op: &Operation, now: i64) -> Result<(), PortError> {
        self.publish_checked(false,false,None,Some((op,now)),|c,_|{
            verified(lookup(c,op)?==*op && op.budgeted() && matches!(op.phase.as_str(),"retry"|"uncertain"))?;
            allow_operation(c,&op.intent)?;
            verified(c.execute("UPDATE upload_budget SET rounds=3,terminal=0,reason='manual' WHERE operation_id=?1 AND terminal=1 AND EXISTS(SELECT 1 FROM operations WHERE operation_id=?1 AND retry_at<=?2)",params![op.id,now])?==1)
        })
    }

    fn claim_upload_at(
        &self,
        op: &Operation,
        time: impl Into<RetryTime>,
        verify: bool,
    ) -> Result<(), PortError> {
        let time = time.into();
        let now = time.now;
        self.check_request(&op.intent.account)?;
        super::storage::reserve(&self.lease.root, 1 << 20).map_err(PortError::new)?;
        self.publish(false,true,|c|{
            verified(op.budgeted() && lookup(c,op)?==*op && op.intent.version.is_none())?;
            verified(if verify {op.phase=="uncertain"}else{matches!(op.phase.as_str(),"queued"|"retry")})?;
            allow_operation(c,&op.intent)?;
            let round:i64=c.query_row("UPDATE upload_budget SET rounds=rounds+1,writes=writes+?2,probes=probes+?3,last_at=?4,reason='in-flight'
                WHERE operation_id=?1 AND rounds<4 AND terminal=0 RETURNING rounds",params![op.id,!verify,verify,now],|r|r.get(0))?;
            verified(c.execute("UPDATE operations SET phase='sending',attempts=attempts+1,retry_at=?3 WHERE operation_id=?1 AND retry_at<=?2",
                params![op.id,now,time.deadline(interval(round))])?==1)
        })
    }
    fn interrupted_at(
        &self,
        op: &Operation,
        minimum: u64,
        time: impl Into<RetryTime>,
    ) -> Result<u64, PortError> {
        let time = time.into();
        let now = time.now;
        // The shared throttle may have a later account or project
        // deadline than this reply (including backoff and jitter).
        let mut minimum = i64::try_from(minimum).unwrap_or(i64::MAX);
        match super::generation::check(
            self,
            &op.intent.account,
            now.try_into().map_err(PortError::new)?,
        ) {
            Err(e) if e.deferred_request() => {
                minimum = minimum.max(i64::try_from(e.upload_failure().delay).unwrap_or(i64::MAX))
            }
            Err(e) => return Err(e),
            Ok(()) => (),
        }
        self.change(|c|{
            verified(lookup(c,op)?==*op && op.phase=="sending" && op.intent.is_upload())?;
            let round:i64=c.query_row("UPDATE upload_budget SET reason='session-wait',last_at=?2 WHERE operation_id=?1 AND reason='in-flight' AND terminal=0 AND rounds BETWEEN 1 AND 3 RETURNING rounds",params![op.id,now],|r|r.get(0))?;
            let due:i64=c.query_row("UPDATE operations SET retry_at=max(retry_at,?2) WHERE operation_id=?1 RETURNING retry_at",params![op.id,time.deadline(interval(round).max(minimum))],|r|r.get(0))?;
            u64::try_from(due.saturating_sub(now)).map_err(|_|Error::InvalidQuery)
        })
    }
    fn probe_session_at(
        &self,
        op: &Operation,
        time: impl Into<RetryTime>,
    ) -> Result<(), PortError> {
        let time = time.into();
        let now = time.now;
        self.check_request(&op.intent.account)?;
        self.check_dispatch()?;
        super::storage::reserve(&self.lease.root, 1 << 20).map_err(PortError::new)?;
        self.publish(false,true,|c|{
            verified(lookup(c,op)?==*op && op.phase=="sending" && op.intent.is_upload())?;
            allow_operation(c,&op.intent)?;
            let round:i64=c.query_row("UPDATE upload_budget SET reason='in-flight',last_at=?2,rounds=rounds+1,probes=probes+1 WHERE operation_id=?1 AND reason='session-wait' AND terminal=0 AND rounds BETWEEN 1 AND 3 RETURNING rounds",params![op.id,now],|r|r.get(0))?;
            verified(c.execute("UPDATE operations SET retry_at=?3 WHERE operation_id=?1 AND retry_at<=?2",params![op.id,now,time.deadline(interval(round))])?==1)
        })
    }
    fn failed_at(
        &self,
        op: &Operation,
        failure: revolution_drive_application::ports::UploadFailure,
        time: impl Into<RetryTime>,
    ) -> Result<(), PortError> {
        let time = time.into();
        let now = time.now;
        self.outcome(op,if failure.before_send && op.phase!="uncertain"{Outcome::Deferred}else if failure.rejected && op.phase!="uncertain"{Outcome::Rejected}else{Outcome::Uncertain},|c| {
            let actual = lookup(c, op)?;
            verified(
                op.budgeted()
                    && actual.attempts == op.attempts + 1
                    && actual.phase == "sending",
            )?;
            let round: i64 = c.query_row(
                "SELECT rounds FROM upload_budget WHERE operation_id=?1",
                [&op.id],
                |r| r.get(0),
            )?;
            if failure.before_send && op.phase!="uncertain"{
                verified(c.execute("UPDATE upload_budget SET writes=writes-1 WHERE operation_id=?1 AND writes>0",[&op.id])?==1)?;
            }
            let retry = failure.rejected && op.phase != "uncertain";
            let phase = if retry { "retry" } else { "uncertain" };
            let reason = if failure.permanent && op.planned.is_some() && !failure.rejected{
                "unconfirmed"
            }else if failure.permanent {
                "permission"
            } else if failure.before_send && retry {"preflight"}else if retry {
                "rejected"
            } else {
                "unconfirmed"
            };
            let delay = interval(round).max(i64::try_from(failure.delay).unwrap_or(i64::MAX));
            c.execute(
                "UPDATE upload_budget SET terminal=?2,reason=?3,last_at=?4 WHERE operation_id=?1",
                params![op.id, round >= 4 || failure.permanent, reason, now],
            )?;
            c.execute(
                "UPDATE operations SET phase=?2,retry_at=max(retry_at,?3) WHERE operation_id=?1",
                params![op.id, phase, time.deadline(delay)],
            )?;
            Ok(())
        })
    }
}
impl SqliteSyncState {
    fn outcome<T>(
        &self,
        op: &Operation,
        outcome: Outcome,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<T>,
    ) -> Result<T, PortError> {
        self.publish_checked(
            false,
            false,
            Some(Event::Phase(op, outcome)),
            None,
            |c, _| f(c),
        )
    }
    fn queue_bound(
        &self,
        intent: Intent,
        binding: Option<(
            &str,
            &revolution_drive_application::mass_changes::PlannedChange,
        )>,
    ) -> Result<Operation, PortError> {
        let id = profile::id().map_err(PortError::new)?;
        // The reused SQL identity can differ from the speculative UUID.
        let queued = std::cell::OnceCell::new();
        let event = binding.map(|(drive, plan)| Event::Link(&queued, drive, plan));
        self.publish_checked(false,false,event,None,|c,_|{
            let item=intent.item.as_ref().map(DriveItemId::as_str);
            let replacement=intent.replacement.as_ref().map(DriveItemId::as_str);
            let parent=intent.parent.as_ref().map(DriveItemId::as_str);
            let account=intent.account.as_str();
            let path=intent.path.to_str().ok_or(Error::InvalidQuery)?;
            verified(!account.is_empty() && !intent.drive.is_empty() && !intent.action.is_empty() && !path.is_empty() && !intent.path.is_absolute()
                && intent.path.components().all(|p|matches!(p,std::path::Component::Normal(_))) &&
                (item.is_some_and(|s|!s.is_empty()) || parent.is_some_and(|s|!s.is_empty())))?;
            // Confirmation can precede removal or retargeting of the staged data.
            // A surviving create with that key is never permission to upload twice.
            if let Some(stage)=&intent.stage{
                verified(!stage.is_empty() && !c.prepare("SELECT 1 FROM operations WHERE account_id=?1 AND stage=?2
                    AND phase='confirmed' AND (revision=?3 OR ?4='stream-create')")?.exists(params![account,stage,intent.revision,intent.action])?)?;
            }
            if let Some(stage)=&intent.stage{
                let mut stmt=c.prepare("SELECT * FROM operations WHERE account_id=?1 AND phase='confirmed' AND stage=?2 AND revision LIKE 'drive-patch/%'")?;
                for prior in stmt.query_map(params![account,stage],read)?{ verified(prior?.intent.revision!=intent.revision)?; }
            }
            let active=c.query_row("SELECT * FROM operations WHERE account_id=?1 AND phase NOT IN ('confirmed','preserved')
                    AND (item_id=?2 OR path=?3 OR stage=?4 OR replacement_id=?2 OR item_id=?5 OR replacement_id=?5) LIMIT 1",params![account,item,path,intent.stage,replacement],read).optional()?;
            if let Some(old)=active{
                // A pre-upgrade in-place update must keep its original ID, evidence and budget.
                let mut proposed=intent;
                if old.intent.action=="update" && old.intent.source.is_none() && let Some(source)=proposed.source {
                    let mapped=old.intent.item.as_ref().ok_or(Error::InvalidQuery)?;
                    let saved=c.query_row("SELECT * FROM synced_items WHERE account_id=? AND item_id=?",params![old.intent.account.as_str(),mapped.as_str()],super::row_to_item)?;
                    verified(saved.revision()==old.intent.revision && source.inode!=0 && saved.local_inode==source.inode)?;
                    proposed.source=None;
                }
                // Keep the original operation and its exact legacy revision.
                // A later scan cannot bind a device retroactively.
                if old.intent.action=="create" && old.intent.source.is_none() {
                    proposed.source=None;
                }
                verified(old.intent==proposed && matches!(old.phase.as_str(),"retry"|"queued"))?;
                // Check collisions with the exact existing operation. Checking
                // the new encoding against its legacy self rejects the retry.
                allow_operation(c,&proposed)?;
                queued.set(old.id.clone()).map_err(|_|Error::InvalidQuery)?;
                return Ok(old)
            }
            allow_operation(c,&intent)?;
            c.execute("INSERT INTO operations(operation_id,account_id,drive_id,item_id,parent_id,intent,path,revision,stage,digest,version_id,replacement_id,provider_name,phase)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'queued')",
                params![id,account,intent.drive,item,parent,intent.action,path,revision(&intent)?,intent.stage,intent.digest,intent.version,replacement,intent.provider_name])?;
            if intent.is_upload(){c.execute("INSERT INTO upload_budget(operation_id) VALUES(?1)",[&id])?;}
            queued.set(id.clone()).map_err(|_|Error::InvalidQuery)?;
            Ok(Operation{patch:None,planned:None,id:id.clone(),intent,phase:"queued".into(),attempts:0})
        })
    }

    fn confirm_result(
        &self,
        op: &Operation,
        result: &DriveItemId,
        mappings: &[Mapping],
        local: Option<&revolution_drive_application::ports::LocalMetadata>,
        provider: Option<&revolution_drive_domain::DriveItem>,
    ) -> Result<(), PortError> {
        let effect = std::cell::Cell::new(ReceiptEffect::Replay);
        self.publish_checked(false,false,Some(Event::Result(op,result,mappings,local,provider,&effect)),None,|c,addition|{
            let actual=lookup(c,op)?;
            let account=&op.intent.account;
            verified(!result.as_str().is_empty() && op.intent.item.as_ref().or(op.planned.as_ref()).is_none_or(|id|id==result))?;
            let moving=matches!(actual.intent.action.as_str(),"move"|"move-local");
            if actual.phase=="confirmed"{
                if moving { check_move_receipt(&actual.intent,result,mappings)?; }
                return verified(c.prepare("SELECT 1 FROM operations WHERE operation_id=?1 AND result_id=?2")?.exists(params![op.id,result.as_str()])?)
            }
            verified((actual.phase=="sending" && actual.attempts==op.attempts+1)
              || (actual.phase=="uncertain" && actual==*op))?;
            // The first receipt for a routed Mirror creation must install
            // this result in the selection authorized by the original route.
            if !actual.intent.route.is_empty() && matches!(actual.intent.action.as_str(),"create"|"mkdir"){
                verified(actual.planned.as_ref()==Some(result)
                    && matches!(mappings,[Mapping::Save(row)] if Some(&row.selection)==actual.intent.route.last()
                        && row.path==actual.intent.path && row.local_inode!=0
                        && matches!((actual.intent.action.as_str(),row.kind),
                            ("create",super::SyncedKind::File)|("mkdir",super::SyncedKind::Folder))))?;
            }
            if actual.intent.action=="create" && !actual.intent.route.is_empty() {
                verified(matches!(mappings,[Mapping::Save(row)] if local.is_some_and(|m|actual.intent.matches_creation_mapping(m,row))))?;
            }
            let original=receipt_baseline(c,op,&actual,result,mappings)?;
            effect.set(ReceiptEffect::First);
            if moving {
                let holds=unresolved_rows(c,account)?;
                for (index,prior) in carried_conflicts(c,&actual.intent,&holds)?{
                    let hold=&holds[index];
                    let child=hold.item.as_ref().ok_or(Error::InvalidQuery)?;
                    let next=mappings.iter().find_map(|m|match m{
                        Mapping::Save(item) if &item.id==child=>Some(item),
                        _=>None,
                    }).ok_or(Error::InvalidQuery)?;
                    let digest=hold.digest.as_ref().ok_or(Error::InvalidQuery)?;
                    let revision=format!("inode={}:digest={digest}:{}",hold.inode,next.revision());
                    verified(c.execute("UPDATE conflicts SET path=?5,revision=?6 WHERE account_id=?1 AND item_id=?2 AND path=?3 AND revision=?4 AND reason='remote-deletion' AND decision IS NULL",
                        params![account.as_str(),child.as_str(),hold.path.to_str(),prior,next.path.to_str(),revision])?==1)?;
                }
            }
            for mapping in mappings{
                match mapping {
                    Mapping::Save(item)=>{
                        if moving {
                            let prior=c.query_row("SELECT * FROM synced_items WHERE account_id=?1 AND item_id=?2",params![account.as_str(),item.id.as_str()],super::row_to_item)?;
                            if prior!=*item {
                                // A move changes the prompt's coordinate, never its decision.
                                c.execute("UPDATE conflicts SET path=?5,revision=?6 WHERE account_id=?1 AND item_id=?2 AND path=?3
                                    AND revision=?4 AND decision IS NULL AND reason IN ('deletion-unconfirmed','cannot-delete')",
                                    params![account.as_str(),item.id.as_str(),prior.path.to_str(),prior.revision(),item.path.to_str(),item.revision()])?;
                            }
                        }
                        store_item(c,account,item)?
                    },
                    Mapping::Remove(id)=>{
                        if op.intent.action=="trash"{
                            // The transaction has already matched every persisted member
                            // and revision against the complete pre-dispatch manifest.
                            let prior=c.query_row("SELECT * FROM synced_items WHERE account_id=?1 AND item_id=?2",params![account.as_str(),id.as_str()],super::row_to_item)?;
                            c.execute("UPDATE conflicts SET decision='confirmed' WHERE account_id=?1 AND item_id=?2 AND path=?3 AND reason IN ('deletion-unconfirmed','cannot-delete') AND revision=?4 AND decision IS NULL",
                                params![account.as_str(),id.as_str(),prior.path.to_str(),prior.revision()])?;
                        }
                        c.execute("DELETE FROM synced_items WHERE account_id=?1 AND item_id=?2",params![account.as_str(),id.as_str()])?;
                    }
                }
            }
            // The previous revision names the prompt. The saved row must
            // match the intended destination, which can have moved in Drive.
            if let Some(prior)=original.map(|row| row.path) && mappings.iter().any(|entry|{
                let Mapping::Save(row)=entry else{return false};
                row.id==*result && row.path==op.intent.path && row.local_inode!=0 &&
                    match op.intent.action.as_str(){
                        "mkdir-local"=>row.kind==super::SyncedKind::Folder,
                        "download"=>op.intent.digest.as_ref().is_some_and(|digest|!digest.is_empty() &&
                            (row.remote_md5.as_ref()==Some(digest) ||
                            (actual.phase=="sending" && row.kind==super::SyncedKind::File && row.remote_md5.is_none()))),
                        "update"=>row.remote_md5.is_some() && row.remote_md5==op.intent.digest,
                        _=>false,
                    }
            }){
                // Only this first validated receipt can end an absence.
                // Replaying it must not clear a later removal of the same ID.
                if matches!(op.intent.action.as_str(),"download"|"mkdir-local"){
                    effect.set(ReceiptEffect::Restored);
                }
                retire_prompt(c,account,result,&prior,&op.intent.revision)?;
            }
            if matches!(op.intent.action.as_str(),"download"|"update"){
                c.execute("UPDATE conflicts SET decision='applied' WHERE account_id=?1 AND item_id=?2 AND path=?3 AND reason='review' AND decision IN ('both','local','drive')",params![account.as_str(),result.as_str(),op.intent.path.to_str()])?;
            }
            c.execute("UPDATE conflicts SET decision='verified' WHERE account_id=?1 AND item_id=?2 AND path=?3 AND reason='unknown-outcome' AND revision=?4 AND decision IS NULL",
                params![account.as_str(),result.as_str(),op.intent.path.to_str(),op.intent.revision])?;
            if actual.budgeted() {
                verified(c.execute("UPDATE upload_budget SET terminal=1,reason='confirmed' WHERE operation_id=?1",[&op.id])?==1)?;
            }
            verified(c.execute("UPDATE operations SET phase='confirmed',result_id=?2 WHERE operation_id=?1",params![op.id,result.as_str()])?==1)?;
            *addition=revolution_drive_application::mass_changes::ConfirmedAddition::from_receipt(&actual.intent,result,local,mappings).map_err(|_|Error::InvalidQuery)?;
            Ok(())
        })
    }
}
impl Journal for SqliteSyncState {
    fn begin_download(
        &self,
        attempt: revolution_drive_application::ports::DownloadAttempt<'_>,
    ) -> Result<Box<dyn revolution_drive_application::ports::DownloadReceipt + '_>, PortError> {
        self.record_download(attempt).map_err(PortError::new)
    }
    fn begin_effect(&self) -> Result<Box<dyn Send + Sync>, PortError> {
        self.enter_effect()
    }
    fn stop_transfer(&self) -> bool {
        super::mass::cancel_active(&self.lease.root, &self.lease.owner).unwrap_or(true)
    }
    fn prepare_patch(
        &self,
        op: &Operation,
        root: &DriveItemId,
        base: u64,
        route: &[DriveItemId],
    ) -> Result<revolution_drive_application::ports::PatchProof, PortError> {
        // Retrying a refused opening can replace the nonce, never the
        // evidence of the provider revision authorized by the original edit.
        if op
            .patch
            .as_ref()
            .is_some_and(|p| p.base != base || p.root != *root || p.route != route)
        {
            return Err(PortError::new(
                revolution_drive_application::ports::UploadFailure {
                    permanent: true,
                    delay: 0,
                    before_send: true,
                    rejected: true,
                },
            ));
        }
        let marker = profile::id().map_err(PortError::new)?;
        self.publish(false,true,|c|{
            verified(lookup(c,op)?==*op && op.phase=="sending" && op.intent.item.is_some() && op.intent.digest.is_some() &&
               op.attempts>0 && base>0 && base<u64::MAX && matches!(op.intent.action.as_str(),"update"|"stream-update")
               && op.patch.as_ref().is_none_or(|p|p.attempt<op.attempts) && revolution_drive_application::ports::valid_id(root)
               && (op.intent.action!="update" || op.intent.drive==root.as_str()))?;
            allow_operation(c,&op.intent)?;
            let raw=revision(&op.intent)?;
            let raw=if op.intent.action=="update"{
                verified(route.first()==op.intent.parent.as_ref() && !route.is_empty())?;
                let path=route.iter().map(DriveItemId::as_str).collect::<Vec<_>>().join(",");
                format!("patch-route/1/{path}/{raw}")
            }else{verified(route.is_empty())?;raw};
            let value=format!("drive-patch/1/{}/{base}/{marker}/{}/{raw}",op.attempts,root.as_str());
            verified(c.execute("UPDATE operations SET revision=?2 WHERE operation_id=?1 AND EXISTS (SELECT 1 FROM upload_budget WHERE operation_id=?1 AND terminal=0 AND reason='in-flight')",params![op.id,value])?==1)?;
            lookup(c,op)?.patch.ok_or(Error::InvalidQuery)
        })
    }
    fn sending(&self, id: &DriveItemId) -> Result<Operation, PortError> {
        self.with(|c|{
            let mut query=c.prepare("SELECT o.* FROM operations o JOIN upload_budget u USING(operation_id) WHERE o.item_id=?1 AND o.phase='sending' AND u.terminal=0 AND o.intent IN ('create','stream-create','update','stream-update','mkdir','stream-mkdir')")?;
            let mut rows=query.query([id.as_str()])?;
            let op=read(rows.next()?.ok_or(Error::InvalidQuery)?)?;
            verified(rows.next()?.is_none() && op.planned.as_ref().or(op.intent.item.as_ref())==Some(id))?;
            Ok(op)
        })
    }
    fn interrupted(&self, op: &Operation, minimum: u64) -> Result<u64, PortError> {
        self.interrupted_at(op, minimum, RetryTime::sample()?)
    }
    fn probe_session(&self, op: &Operation) -> Result<(), PortError> {
        self.probe_session_at(op, RetryTime::sample()?)
    }
    fn folder_lease(&self, owner: &AccountId) -> Result<Box<dyn Send + Sync>, PortError> {
        let file = super::storage::lock(
            &self
                .lock_dir
                .join(format!("stream-folder-{}", super::lock_file_name(owner))),
        )
        .map_err(PortError::new)?;
        file.try_lock().map_err(PortError::new)?;
        Ok(Box::new(file))
    }
    fn parent_ready(&self, owner: &AccountId, parent: &DriveItemId) -> Result<(), PortError> {
        super::generation::parent_ready(
            self,
            owner,
            parent,
            profile::now().map_err(PortError::new)?,
        )
    }
    fn parent_result(
        &self,
        owner: &AccountId,
        parent: &DriveItemId,
        failure: Option<revolution_drive_application::ports::UploadFailure>,
    ) -> Result<(), PortError> {
        super::generation::parent_result(
            self,
            owner,
            parent,
            if failure.is_some() {
                profile::retry_start()
            } else {
                profile::now()
            }
            .map_err(PortError::new)?,
            failure,
        )
    }
    fn check_request(&self, owner: &AccountId) -> Result<(), PortError> {
        super::generation::check(self, owner, profile::now().map_err(PortError::new)?)
    }
    fn throttle(&self, owner: &AccountId, delay: u64, project: bool) -> Result<(), PortError> {
        let now = profile::retry_start().map_err(PortError::new)?;
        let jitter = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(PortError::new)?
            .subsec_nanos();
        super::generation::throttle(self, owner, delay, project, now, jitter.into())
    }
    fn allocation_ready(&self, owner: &AccountId) -> Result<(), PortError> {
        super::generation::admission(
            &self.lease.root,
            owner,
            profile::now().map_err(PortError::new)?,
        )
    }
    fn begin_generation(
        &self,
        owner: &AccountId,
    ) -> Result<Option<Box<dyn revolution_drive_application::ports::GenerationLease>>, PortError>
    {
        self.lease.check().map_err(|_| PortError::isolation())?;
        super::generation::begin(self, owner).map(Some)
    }
    fn bind(&self, op: &Operation, id: &DriveItemId) -> Result<Operation, PortError> {
        self.change(|c|{
            verified(lookup(c,op)?==*op && op.phase=="queued" && op.attempts==0
                && op.planned.is_none() && op.intent.item.is_none()
                && op.intent.parent.is_some() && op.intent.provider_name.as_ref().is_some_and(|n|!n.is_empty())
                && op.intent.version.is_none() && op.intent.replacement.is_none()
                && revolution_drive_application::ports::valid_id(id)
                && match op.intent.action.as_str(){
                    "create"=>op.intent.local_source().is_some() && op.intent.digest.is_some(),
                    "stream-create"=>op.intent.stage.is_some() && !op.intent.revision.is_empty() && op.intent.digest.is_some(),
                    "mkdir"|"stream-mkdir"=>true,
                    _=>false,
                })?;
            allow_operation(c,&op.intent)?;
            verified(!c.prepare("SELECT 1 FROM operations WHERE item_id=?1 OR parent_id=?1 OR drive_id=?1 OR replacement_id=?1 OR result_id=?1
                UNION ALL SELECT 1 FROM synced_items WHERE item_id=?1 OR selection_id=?1
                UNION ALL SELECT 1 FROM conflicts WHERE item_id=?1
                UNION ALL SELECT 1 FROM stream_names WHERE item_id=?1 OR folder_id=?1")?.exists([id.as_str()])?)?;
            check_prior_subtrees(c,id)?;
            verified(c.execute("UPDATE operations SET item_id=?2,revision='drive-create/1/'||revision WHERE operation_id=?1 AND item_id IS NULL AND result_id IS NULL",params![op.id,id.as_str()])?==1)?;
            if !op.intent.is_upload(){
                c.execute("INSERT INTO upload_budget(operation_id) VALUES(?1)",[&op.id])?;
            }
            c.query_row("SELECT * FROM operations WHERE operation_id=?1",[&op.id],read)
        })
    }

    fn finish_sync(&self) -> Result<(), PortError> {
        let c = self.connection.lock().map_err(|_| PortError::isolation())?;
        let writer =
            super::storage::lock(&self.lock_dir.join("authority")).map_err(PortError::new)?;
        writer.try_lock().map_err(PortError::new)?;
        self.lease.check().map_err(|_| PortError::isolation())?;
        super::segments::points::progress(&c, &self.lease.root, true).map_err(PortError::new)
    }
    fn abandoned(&self, op: &Operation) -> Result<(), PortError> {
        self.outcome(op,Outcome::Uncertain,|c|{
            verified(op.budgeted() && op.phase=="sending" && lookup(c,op)?==*op)?;
            verified(c.execute("UPDATE upload_budget SET terminal=rounds>=4,reason='unconfirmed' WHERE operation_id=?1",[&op.id])?==1)?;
            verified(c.execute("UPDATE operations SET phase='uncertain' WHERE operation_id=?1",[&op.id])?==1)
        })
    }
    fn due(&self, op: &Operation) -> Result<bool, PortError> {
        let now = clock()?;
        self.with(|c|c.prepare("SELECT 1 FROM operations JOIN upload_budget USING(operation_id) WHERE operation_id=?1 AND attempts=?2 AND phase=?3 AND retry_at<=?4 AND terminal=0 AND rounds<4")?.exists(params![op.id,op.attempts,op.phase,now]))
    }
    fn verify_upload(&self, op: &Operation) -> Result<(), PortError> {
        self.check_dispatch()?;
        self.claim_upload_at(op, RetryTime::sample()?, true)
    }
    fn preflight_failed(
        &self,
        op: &Operation,
        failure: revolution_drive_application::ports::UploadFailure,
    ) -> Result<(), PortError> {
        let time = RetryTime::sample()?;
        let now = time.now;
        // This records a completed read. A concurrent quota hold prevents
        // new dispatches, but must not prevent accounting for its own cause.
        self.publish_checked(false,false,Some(Event::Pending(op)),None,|c,_|{
            verified(lookup(c,op)?==*op && op.budgeted() && matches!(op.intent.action.as_str(),"update"|"stream-update")
                && matches!(op.phase.as_str(),"queued"|"retry") && failure.before_send && failure.rejected)?;
            allow_operation(c,&op.intent)?;
            let round:i64=c.query_row("UPDATE upload_budget SET rounds=rounds+1,terminal=(rounds>=3 OR ?2),reason=?3,last_at=?4 WHERE operation_id=?1 AND rounds<4 AND terminal=0 RETURNING rounds",
                params![op.id,failure.permanent,if failure.permanent {"permission"}else{"preflight"},now],|r|r.get(0))?;
            let delay=interval(round).max(i64::try_from(failure.delay).unwrap_or(i64::MAX));
            verified(c.execute("UPDATE operations SET phase='retry',attempts=attempts+1,retry_at=?3 WHERE operation_id=?1 AND retry_at<=?2",
                params![op.id,now,time.deadline(delay)])?==1)
        })
    }
    fn upload_failed(
        &self,
        op: &Operation,
        failure: revolution_drive_application::ports::UploadFailure,
    ) -> Result<(), PortError> {
        self.failed_at(op, failure, RetryTime::sample()?)
    }

    fn reviewed(
        &self,
        account: &AccountId,
    ) -> Result<Vec<revolution_drive_application::ports::Reviewed>, PortError> {
        self.with(|c|c.prepare("SELECT item_id,path,decision,revision FROM conflicts WHERE account_id=?1 AND reason='review' AND decision IN ('both','local','drive')")?.query_map([account.as_str()],|r|Ok(revolution_drive_application::ports::Reviewed{id:DriveItemId::new(r.get::<_,String>(0)?),path:r.get::<_,String>(1)?.into(),effect:r.get(2)?,evidence:r.get(3)?}))?.collect())
    }
    fn review_copy_confirmed(&self, intent: &Intent) -> Result<bool, PortError> {
        self.with(|c| {
            verified(intent.action=="review-copy" && intent.item.is_some())?;
            let mut query=c.prepare("SELECT * FROM operations WHERE intent='review-copy'
              AND phase='confirmed' AND account_id=?1 AND item_id=?2 AND result_id=item_id AND revision=?3")?;
            for record in query.query_map(params![intent.account.as_str(), intent.item.as_ref().map(DriveItemId::as_str),intent.revision], read)? {
                if record?.intent==*intent {return Ok(true)}
            }
            Ok(false)
        })
    }
    fn copy_error(&self, path: &Path, bytes: u64, error: PortError) -> PortError {
        if let Some(cause) = error.allocation_error()
            && let Err(failure) = super::storage::copy_failed(&self.lease.root, path, bytes, cause)
        {
            self.lease.hold_failed_storage();
            return PortError::new(failure);
        }
        error
    }
    fn destination_capacity(
        &self,
        path: &Path,
        bytes: u64,
    ) -> Result<Box<dyn revolution_drive_application::ports::CopyCapacity>, PortError> {
        let peak = bytes
            .checked_add(1 << 20)
            .ok_or_else(PortError::isolation)?;
        super::storage::destination(&self.lease.root, path, peak)
            .map(|permit| {
                Box::new(permit) as Box<dyn revolution_drive_application::ports::CopyCapacity>
            })
            .map_err(PortError::new)
    }
    fn displaced_capacity(
        &self,
        bytes: u64,
    ) -> Result<Box<dyn revolution_drive_application::ports::CopyCapacity>, PortError> {
        // Leave headroom for the private metadata and directory changes.
        let peak = bytes
            .checked_add(1 << 20)
            .ok_or_else(PortError::isolation)?;
        super::storage::protect(&self.lease.root, peak)
            .map(|permit| {
                Box::new(permit) as Box<dyn revolution_drive_application::ports::CopyCapacity>
            })
            .map_err(PortError::new)
    }
    fn prepare_displaced(
        &self,
        owner: &AccountId,
        row: &revolution_drive_application::ports::Reviewed,
        bytes: u64,
        digest: &str,
        follow: Option<(&Path, u64)>,
    ) -> Result<(std::path::PathBuf, bool), PortError> {
        use super::storage;
        use sha2::{Digest, Sha256};
        let root = &self.lease.root;
        // The parent of the attempted entry is the quota domain to
        // probe on retry. Create one directory component at a time.
        let mut attempted = root.join("recovery");
        let mut prepare = || -> Result<(std::path::PathBuf, bool), PortError> {
            let _admission = self.begin_effect()?;
            storage::directory(&attempted, true).map_err(PortError::new)?;
            let dir = root.join("recovery/displaced");
            attempted = dir.clone();
            #[cfg(test)]
            if crate::segments::FAULT.get() == "copy-directory-full" {
                return Err(PortError::new(std::io::Error::from(
                    std::io::ErrorKind::StorageFull,
                )));
            }
            storage::directory(&dir, true).map_err(PortError::new)?;
            // Bind the copy to the exact decision. A name alone never proves
            // publication, caller still verifies length, content and revision.
            let record = serde_json::json!({"profile":self.lease.owner,"account":owner.as_str(),
            "item":row.id.as_str(),"decision":row.effect,
            "path":row.path.to_str().ok_or_else(PortError::isolation)?,
            "version":row.evidence,"side":if row.effect=="local"{"drive"}else{"local"},
            "bytes":bytes,"md5":digest});
            let id = format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&record).map_err(PortError::new)?)
            );
            let target = dir.join(&id);
            let metadata = root.join("recovery/displaced-metadata");
            let entry = metadata.join(&id);
            let existing = storage::inspect(&target).map_err(PortError::new)?;
            let _held = storage::review_peak(root, if existing { 0 } else { bytes }, follow)
                .map_err(PortError::new)?;
            attempted = metadata.clone();
            storage::directory(&metadata, true).map_err(PortError::new)?;
            attempted = entry.clone();
            if storage::inspect(&entry).map_err(PortError::new)? {
                let saved: serde_json::Value = storage::read(&entry).map_err(PortError::new)?;
                if saved != record {
                    return Err(PortError::isolation());
                }
            } else if existing {
                return Err(PortError::isolation());
            } else {
                #[cfg(test)]
                if crate::segments::FAULT.get() == "copy-metadata-full" {
                    return Err(PortError::new(std::io::Error::from(
                        std::io::ErrorKind::QuotaExceeded,
                    )));
                }
                storage::json(&entry, &record, false).map_err(PortError::new)?;
            }
            if existing && target.metadata().map_err(PortError::new)?.len() != bytes {
                return Err(PortError::isolation());
            }
            Ok((target, existing))
        };
        // Drop the admission leases before persisting an allocation incident.
        prepare().map_err(|error| self.copy_error(&attempted, bytes, error))
    }

    fn unresolved(&self, account: &AccountId) -> Result<Vec<ConflictHold>, PortError> {
        self.with(|c| unresolved_rows(c, account))
    }
    fn mirror_titles(
        &self,
        account: &AccountId,
    ) -> Result<revolution_drive_application::mass_changes::MirrorTitles, PortError> {
        self.observed_titles(account).map_err(PortError::new)
    }
    fn shortcut_titles(&self, account: &AccountId) -> Result<ShortcutTitles, PortError> {
        self.with(|c| {
            let mut query = c.prepare(
                "SELECT DISTINCT o.drive_id, o.item_id, o.digest, o.provider_name
                 FROM operations o JOIN synced_items s
                   ON s.account_id=o.account_id AND s.item_id=o.item_id AND s.remote_md5=o.digest
                 WHERE o.account_id=?1 AND o.phase='confirmed' AND o.intent IN ('download','move-local','move')
                   AND o.result_id=o.item_id AND s.kind='google_doc' AND o.digest!=''
                   AND o.provider_name IS NOT NULL",
            )?;
            let mut rows = query.query([account.as_str()])?;
            let mut titles = ShortcutTitles::new();
            while let Some(row) = rows.next()? {
                let key = (
                    row.get(0)?,
                    DriveItemId::new(row.get::<_, String>(1)?),
                    row.get(2)?,
                );
                let name: String = row.get(3)?;
                // DISTINCT already coalesced identical receipts. Never choose
                // between conflicting titles by insertion order.
                titles
                    .entry(key)
                    .and_modify(|entry| *entry = None)
                    .or_insert(Some(name));
            }
            Ok(titles)
        })
    }

    fn observe(
        &self,
        account: &AccountId,
        changes: &[(
            revolution_drive_application::ports::MassFile,
            revolution_drive_application::ports::Change,
        )],
    ) -> Result<(), PortError> {
        self.observe_at(account, changes, None)
    }
    fn initial_population(&self, account: &AccountId) -> Result<bool, PortError> {
        if !self.lease.record(false).map_err(PortError::new)?.fresh {
            return Ok(false);
        }
        self.with(|c| {
            c.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM operations WHERE account_id=?1
            UNION ALL SELECT 1 FROM cursors WHERE account_id=?1
            UNION ALL SELECT 1 FROM synced_items WHERE account_id=?1
            UNION ALL SELECT 1 FROM conflicts WHERE account_id=?1)",
                [account.as_str()],
                |r| r.get(0),
            )
        })
    }
    fn observe_mirror(
        &self,
        batches: &[&revolution_drive_application::mass_changes::MirrorBatch],
    ) -> Result<Vec<revolution_drive_application::mass_changes::Waiting>, PortError> {
        self.mirror_scan(batches)
    }
    fn mirror_wait(&self, account: &AccountId) -> Result<Option<std::time::Duration>, PortError> {
        self.remaining_delay(account).map_err(PortError::new)
    }
    fn check(&self) -> Result<(), PortError> {
        self.check_dispatch()
    }
    fn completed_stage(
        &self,
        owner: &AccountId,
        key: &str,
    ) -> Result<Option<Operation>, PortError> {
        self.with(|c| {
            c.query_row(
                "SELECT * FROM operations WHERE account_id=?1 AND stage=?2
            AND phase='confirmed' AND result_id=item_id ORDER BY rowid DESC LIMIT 1",
                params![owner.as_str(), key],
                read,
            )
            .optional()
        })
    }
    fn pending(&self, account: &AccountId) -> Result<Vec<Operation>, PortError> {
        self.with(|c|c.prepare("SELECT * FROM operations WHERE account_id=?1 AND phase NOT IN ('confirmed','preserved') ORDER BY rowid")?
            .query_map([account.as_str()],read)?.collect())
    }

    fn enqueue(&self, intent: Intent) -> Result<Operation, PortError> {
        self.queue_bound(intent, None)
    }
    fn enqueue_observed(
        &self,
        intent: Intent,
        drive: &str,
        plan: &revolution_drive_application::mass_changes::PlannedChange,
    ) -> Result<Operation, PortError> {
        self.queue_bound(intent, Some((drive, plan)))
    }
    fn dispatch(&self, op: &Operation) -> Result<(), PortError> {
        self.check_dispatch()?;
        if op.budgeted() {
            return self.claim_upload_at(op, RetryTime::sample()?, false);
        }
        let now = clock()?;
        if let Err(e) = super::storage::reserve(&self.lease.root, 1 << 20) {
            // No dispatch claim exists yet. The exact unchanged intent may
            // retry with backoff after capacity returns.
            self.defer(op)?;
            return Err(PortError::new(e));
        }
        self.publish(false,true,|c|{
            verified(lookup(c,op)?==*op && op.intent.version.is_none())?;
            allow_operation(c,&op.intent)?;
            if op.intent.action=="trash"{trash_members(c,&op.intent)?;}
            verified(c.execute("UPDATE operations SET phase='sending',attempts=attempts+1
                WHERE operation_id=?1 AND phase IN ('queued','retry') AND retry_at<=?2 AND attempts<8",params![op.id,now])?==1)
        })
    }
    fn preserved(&self, op: &Operation) -> Result<(), PortError> {
        self.outcome(op, Outcome::Cancelled, |c| {
            let actual = lookup(c, op)?;
            verified(
                matches!(actual.intent.action.as_str(), "remove-local" | "move-local")
                    && actual.intent == op.intent
                    && actual.attempts == op.attempts + 1
                    && actual.phase == "sending",
            )?;
            verified(
                c.execute(
                    "UPDATE operations SET phase='preserved' WHERE operation_id=?1",
                    [&op.id],
                )? == 1,
            )
        })
    }
    fn refused_request(&self, op: &Operation, refusal: &PortError) -> Result<(), PortError> {
        if !refusal.mutation_refused() {
            return Err(PortError::isolation());
        }
        self.outcome(op, Outcome::Cancelled, |c| {
            let actual = lookup(c, op)?;
            verified(
                (matches!(actual.intent.action.as_str(), "move" | "trash")
                    || actual.intent.action == "download"
                        && op.phase == "queued"
                        && op.attempts == 0)
                    && actual.intent == op.intent
                    && actual.attempts == op.attempts + 1
                    && actual.phase == "sending",
            )?;
            verified(
                c.execute(
                    "UPDATE operations SET phase='preserved' WHERE operation_id=?1",
                    [&op.id],
                )? == 1,
            )
        })
    }

    fn uncertain(&self, op: &Operation) -> Result<(), PortError> {
        if op.budgeted() {
            return self.upload_failed(op, PortError::isolation().upload_failure());
        }
        self.outcome(op, Outcome::Uncertain, |c| {
            let actual = lookup(c, op)?;
            verified(actual.attempts == op.attempts + 1 && actual.phase == "sending")?;
            c.execute(
                "UPDATE operations SET phase='uncertain' WHERE operation_id=?1",
                [&op.id],
            )?;
            Ok(())
        })
    }
    fn defer(&self, op: &Operation) -> Result<(), PortError> {
        let RetryTime { now, start } = RetryTime::sample()?;
        self.publish_checked(false,false,Some(Event::Pending(op)),None,|c,_|{
            verified(lookup(c,op)?==*op && matches!(op.phase.as_str(),"queued"|"retry"))?;
            let next=start.checked_add(5<<op.attempts.min(7)).ok_or(Error::InvalidQuery)?;
            if op.budgeted(){
                allow_operation(c,&op.intent)?;
                return verified(c.execute("UPDATE operations SET phase='retry',attempts=attempts+1,retry_at=?2 WHERE operation_id=?1 AND retry_at<=?3",params![op.id,next,now])?==1)
            }
            allow_operation(c,&op.intent)?;
            verified(c.execute("UPDATE operations SET phase=CASE WHEN attempts>=7 THEN 'held' ELSE 'retry' END,attempts=attempts+1,retry_at=?2 WHERE operation_id=?1 AND phase IN ('queued','retry') AND retry_at<=?3 AND attempts<8",params![op.id,next,now])?==1)
        })
    }
    fn deletion_prompts(&self, account: &AccountId) -> Result<Vec<DriveItemId>, PortError> {
        self.with(|c|{
            let mut query=c.prepare("SELECT s.*,p.revision FROM synced_items s JOIN conflicts p ON s.account_id=p.account_id AND s.item_id=p.item_id AND s.path=p.path
                WHERE s.account_id=?1 AND p.reason IN ('deletion-unconfirmed','cannot-delete') AND p.decision IS NULL ORDER BY s.item_id")?;
            let mut rows=query.query([account.as_str()])?;
            let mut ids=Vec::new();
            while let Some(row)=rows.next()? {
                let item=super::row_to_item(row)?;
                if item.revision()==row.get::<_,String>("revision")? && ids.last()!=Some(&item.id){
                    ids.push(item.id);
                }
            }
            Ok(ids)
        })
    }

    fn returned(
        &self,
        account: &AccountId,
        root: &super::SyncedItem,
        manifest: &str,
    ) -> Result<(), PortError> {
        self.change(|c|{
            let rows=c.prepare("SELECT * FROM synced_items WHERE account_id=?1")?.query_map([account.as_str()],super::row_to_item)?.collect::<rusqlite::Result<Vec<_>>>()?;
            verified(rows.contains(root) && root.trash_manifest(rows.iter()).0==manifest)?;
            let mut pending=c.prepare("SELECT 1 FROM operations WHERE account_id=?1 AND phase NOT IN ('confirmed','preserved') AND (item_id=?2 OR replacement_id=?2 OR path=?3)")?;
            for item in rows.iter().filter(|row|row.path.starts_with(&root.path)){
                verified(item.local_inode!=0 && (item.kind==super::SyncedKind::Folder || item.remote_md5.as_ref().is_some_and(|digest|!digest.is_empty())))?;
                guard_mapping(c,account,&item.id,Some(item))?;
                verified(!pending.exists(params![account.as_str(),item.id.as_str(),item.path.to_str()])?)?;
                retire_prompt(c,account,&item.id,&item.path,&item.revision())?;
            }
            Ok(())
        })
    }

    fn adopt(
        &self,
        account: &AccountId,
        prior: &super::SyncedItem,
        current: &super::SyncedItem,
        digest: &str,
    ) -> Result<(), PortError> {
        self.change(|c|{
            verified(prior.id==current.id && prior.path==current.path && prior.selection==current.selection
                && current.local_inode!=0 && current.kind==super::SyncedKind::File && prior.kind==current.kind
                && !digest.is_empty() && current.remote_md5.as_deref()==Some(digest))?;
            let saved=c.query_row("SELECT * FROM synced_items WHERE account_id=?1 AND item_id=?2", params![account.as_str(),prior.id.as_str()],super::row_to_item)?;
            verified(saved==*prior)?;
            guard_mapping(c,account,&current.id,Some(current))?;
            verified(!c.prepare("SELECT 1 FROM operations WHERE account_id=?1 AND phase NOT IN ('confirmed','preserved') AND (item_id=?2 OR replacement_id=?2 OR path=?3)")?.exists(params![account.as_str(),prior.id.as_str(),prior.path.to_str()])?)?;
            store_item(c,account,current)?;
            retire_prompt(c,account,&prior.id,&prior.path,&prior.revision())
        })
    }

    fn confirm_observed(
        &self,
        op: &Operation,
        result: &DriveItemId,
        mappings: &[Mapping],
        local: Option<&revolution_drive_application::ports::LocalMetadata>,
    ) -> Result<(), PortError> {
        self.confirm_result(op, result, mappings, local, None)
    }
    fn confirm_provider(
        &self,
        op: &Operation,
        item: &revolution_drive_domain::DriveItem,
    ) -> Result<(), PortError> {
        self.confirm_result(op, &item.id, &[], None, Some(item))
    }
    fn conflict(
        &self,
        account: &AccountId,
        item: Option<&DriveItemId>,
        path: &Path,
        reason: &str,
        revision: &str,
    ) -> Result<(), PortError> {
        self.change(|c|{
            if reason=="remote-deletion" && let Some(id)=item
                && let Some((prefix,source))=revision.split_once(":carry:")
                && let Some(saved)=c.query_row("SELECT * FROM synced_items WHERE account_id=?1 AND item_id=?2",params![account.as_str(),id.as_str()],super::row_to_item).optional()?
                && saved.path!=path && saved.revision()==source
            {
                c.execute("UPDATE conflicts SET path=?5,revision=?6 WHERE account_id=?1 AND item_id=?2 AND path=?3 AND revision=?4 AND reason='remote-deletion' AND decision IS NULL",
                    params![account.as_str(),id.as_str(),saved.path.to_str(),format!("{prefix}:{source}"),path.to_str(),revision])?;
            }
            c.execute("INSERT INTO conflicts(account_id,item_id,path,reason,revision) VALUES(?1,?2,?3,?4,?5)
            ON CONFLICT(account_id,item_id,path,reason) WHERE decision IS NULL DO UPDATE SET revision=excluded.revision WHERE revision!=excluded.revision",
            params![account.as_str(),item.map_or("",DriveItemId::as_str),path.to_str().ok_or(Error::InvalidQuery)?,reason,revision])?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;
    use revolution_drive_application::ports::UploadFailure;

    #[test]
    fn rp05_repeat_decision_checks_the_total_before_preserving_and_reuses_after_restart() {
        private_volume!();
        use crate::{segments::FAULT, storage};
        use revolution_drive_application::ports::Reviewed;
        use std::fs;
        let base = tempfile::tempdir().unwrap();
        let other = crate::test_volume::private_dir_in(base.path());
        let profile = tempfile::tempdir_in(base.path()).unwrap();
        let root = profile.path();
        let target = base.path().join("download");
        let account = AccountId::new("one");
        let mut row = Reviewed {
            id: DriveItemId::new("one"),
            path: "local".into(),
            effect: "drive".into(),
            evidence: "review".into(),
        };
        let mut state = crate::Profile::initialize(root).unwrap().0;
        let saved = FAULT.replace("conflict-volume");
        drop(storage::admit(other.path(), 424 << 20, 0).unwrap());
        for attempt in 0..3 {
            if attempt == 2 {
                drop(state);
                state = crate::Profile::open(root).unwrap().0;
            }
            for effect in ["both", "drive"] {
                row.effect = effect.into();
                for follow in [550 << 20, 1 << 30] {
                    assert!(
                        state
                            .prepare_displaced(
                                &account,
                                &row,
                                100 << 20,
                                "digest",
                                Some((&target, follow))
                            )
                            .is_err()
                    );
                }
            }
            assert_eq!(
                fs::read_dir(root.join("recovery/displaced"))
                    .unwrap()
                    .count(),
                0
            );
            assert!(!root.join("recovery/displaced-metadata").exists());
        }
        let plan = |s: &crate::SqliteSyncState| {
            s.prepare_displaced(&account, &row, 5, "digest", Some((&target, 500 << 20)))
        };
        let (copy, reuse) = plan(&state).unwrap();
        assert!(!reuse);
        assert_eq!(plan(&state).unwrap(), (copy.clone(), false));
        fs::write(&copy, b"local").unwrap();
        FAULT.set("conflict-consumed");
        assert!(plan(&state).is_err());
        assert!(plan(&state).is_err());
        drop(state);
        let state = crate::Profile::open(root).unwrap().0;
        assert!(plan(&state).is_err());
        FAULT.set("conflict-volume");
        assert_eq!(plan(&state).unwrap(), (copy.clone(), true));
        assert_eq!(
            fs::read_dir(root.join("recovery/displaced"))
                .unwrap()
                .count(),
            1
        );
        assert_eq!(
            fs::read_dir(root.join("recovery/displaced-metadata"))
                .unwrap()
                .count(),
            1
        );
        fs::write(&copy, b"tampered").unwrap();
        assert!(plan(&state).is_err());
        assert_eq!(fs::read(&copy).unwrap(), b"tampered");
        storage::admit(other.path(), 0, 0).unwrap().published(0);
        FAULT.set(saved);
    }
    #[test]
    fn rp05_metadata_failure_holds_the_profile_before_any_transfer() {
        private_volume!();
        use crate::segments::FAULT;
        use revolution_drive_application::ports::Reviewed;
        let base = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir_in(base.path()).unwrap();
        let state = crate::Profile::initialize(profile.path()).unwrap().0;
        let row = Reviewed {
            id: DriveItemId::new("one"),
            path: "local".into(),
            effect: "drive".into(),
            evidence: "review".into(),
        };
        for fault in ["copy-directory-full", "copy-metadata-full"] {
            let saved = FAULT.replace(fault);
            let error = state
                .displaced(&AccountId::new("one"), &row, 5, "digest")
                .unwrap_err();
            assert!(error.allocation_error().is_some());
            assert!(state.critical_space());
            FAULT.set("quota-active");
            assert!(state.check_dispatch().is_err());
            FAULT.set("quota-resolved");
            state.check_dispatch().unwrap();
            assert!(!state.critical_space());
            FAULT.set(saved);
        }
    }

    #[test]
    fn rp05_reviewed_sibling_and_download_use_the_actual_destination_volume() {
        private_volume!();
        use crate::{segments::FAULT, storage};
        use std::os::unix::fs::MetadataExt;
        let volume = tempfile::tempdir().unwrap();
        let other = crate::test_volume::private_dir_in(volume.path());
        let profile = tempfile::tempdir_in(volume.path()).unwrap();
        let sync = tempfile::tempdir_in(volume.path()).unwrap();
        let state = crate::Profile::initialize(profile.path()).unwrap().0;
        let sibling = sync.path().join("both");
        let download = sync.path().join("download");
        let fault = FAULT.replace("conflict-volume");
        drop(storage::admit(other.path(), 424 << 20, 0).unwrap());
        // 600 MiB above the reserve. First preserve 400 MiB privately.
        drop(state.displaced_capacity(400 << 20).unwrap());
        FAULT.set("conflict-consumed");
        for path in [&sibling, &download] {
            assert!(state.destination_capacity(path, 400 << 20).is_err());
            assert!(!path.exists());
            let permit = state.destination_capacity(path, 199 << 20).unwrap();
            assert_eq!(permit.device(), sync.path().metadata().unwrap().dev());
            let mut active = permit.track(199 << 20).unwrap();
            assert_eq!(
                storage::reservations(profile.path()).unwrap(),
                (199 << 20, 623 << 20)
            );
            active.recheck(0).unwrap();
            drop(active);
            assert_eq!(
                storage::reservations(profile.path()).unwrap(),
                (0, 424 << 20)
            );
        }
        let external = tempfile::tempdir_in("/tmp").unwrap();
        let external_target = external.path().join("other-disk");
        let dev = external.path().metadata().unwrap().dev();
        if dev != profile.path().metadata().unwrap().dev() {
            let permit = state
                .destination_capacity(&external_target, 400 << 20)
                .unwrap();
            assert_eq!(permit.device(), dev);
            let mut active = permit.track(400 << 20).unwrap();
            assert_eq!(
                storage::reservations(profile.path()).unwrap(),
                (0, 424 << 20)
            );
            assert!(
                state
                    .destination_capacity(&external_target, 300 << 20)
                    .is_err()
            );
            active.recheck(0).unwrap();
            drop(active);
            assert!(
                state
                    .destination_capacity(&external_target, 300 << 20)
                    .is_ok()
            );
            assert_eq!(std::fs::read_dir(external.path()).unwrap().count(), 0);
        }
        storage::admit(other.path(), 0, 0).unwrap().published(0);
        FAULT.set(fault);
    }

    #[test]
    fn rp05_conflict_copy_cannot_spend_another_profiles_claim() {
        private_volume!();
        use crate::{segments::FAULT, storage};
        use revolution_drive_application::ports::Reviewed;
        let volume = tempfile::tempdir().unwrap();
        let a = crate::test_volume::private_dir_in(volume.path());
        let b = tempfile::tempdir_in(volume.path()).unwrap();
        let state = crate::Profile::initialize(b.path()).unwrap().0;
        let row = Reviewed {
            id: DriveItemId::new("one"),
            path: "local".into(),
            effect: "drive".into(),
            evidence: "review".into(),
        };
        let owner = AccountId::new("one");
        let fault = FAULT.replace("conflict-volume");
        drop(storage::admit(a.path(), 768 << 20, 0).unwrap());
        assert_eq!(storage::reservations(b.path()).unwrap(), (0, 768 << 20));
        assert!(state.displaced(&owner, &row, 512 << 20, "digest").is_err());
        assert!(!b.path().join("recovery/displaced-metadata").exists());
        assert_eq!(storage::reservations(b.path()).unwrap(), (0, 768 << 20));
        storage::admit(a.path(), 0, 0).unwrap().published(0);
        let target = state.displaced(&owner, &row, 512 << 20, "digest").unwrap();
        assert!(!target.exists());
        // A sibling may acquire capacity between metadata and allocation.
        drop(storage::admit(a.path(), 768 << 20, 0).unwrap());
        assert!(state.displaced_capacity(512 << 20).is_err());
        assert!(state.displaced_capacity(255 << 20).is_ok());
        // Recheck headroom even after the payload is allocated.
        drop(storage::admit(a.path(), 1 << 30, 0).unwrap());
        assert!(state.displaced_capacity(0).is_err());
        storage::admit(a.path(), 0, 0).unwrap().published(0);
        let slot = state.displaced_capacity(512 << 20).unwrap();
        assert!(storage::reservations(b.path()).is_err());
        let mut live = slot.track(512 << 20).unwrap();
        assert_eq!(
            storage::reservations(b.path()).unwrap(),
            (512 << 20, 512 << 20)
        );
        assert_eq!(storage::reservations(a.path()).unwrap(), (0, 512 << 20));
        assert!(storage::admit(a.path(), 768 << 20, 0).is_err());
        assert!(
            state
                .displaced_capacity(128 << 20)
                .unwrap()
                .track(128 << 20)
                .is_err()
        );
        live.recheck(128 << 20).unwrap();
        assert_eq!(storage::reservations(a.path()).unwrap(), (0, 128 << 20));
        assert!(live.recheck(129 << 20).is_err());
        drop(storage::admit(a.path(), 768 << 20, 0).unwrap());
        live.recheck(0).unwrap();
        drop(live);
        assert_eq!(storage::reservations(b.path()).unwrap(), (0, 768 << 20));
        storage::admit(a.path(), 0, 0).unwrap().published(0);
        let cancelled = state
            .displaced_capacity(512 << 20)
            .unwrap()
            .track(512 << 20)
            .unwrap();
        drop(cancelled);
        assert_eq!(storage::reservations(b.path()).unwrap(), (0, 0));
        FAULT.set(fault);
    }

    #[test]
    fn q02_fractional_retry_never_runs_early_in_another_worker_or_after_restart() {
        private_volume!();
        use std::time::Duration;
        let tmp = tempfile::tempdir().unwrap();
        let state = crate::Profile::initialize(tmp.path()).unwrap().0;
        let other = crate::Profile::open(tmp.path()).unwrap().0;
        let owner = AccountId::new("one");
        let parent = DriveItemId::new("parent");
        let op = state
            .enqueue(Intent::provider(
                &owner,
                "stream-create",
                None,
                Some(&parent),
                "wait",
            ))
            .unwrap();
        let arrival = Duration::from_millis(100_900);
        let at = |time: Duration| RetryTime::at(time).unwrap();
        assert_eq!(at(Duration::from_secs(100)).start, 100);
        assert_eq!(at(Duration::from_nanos(100_000_000_001)).start, 101);
        assert_eq!(at(arrival).now, 100);
        assert_eq!(at(arrival).deadline(interval(4)), 100);
        assert_eq!(at(arrival).deadline(interval(4).max(1)), 102);
        for delay in [5, 15, 30, 120] {
            assert_eq!(at(arrival).start + delay, 101 + delay);
        }
        state.claim_upload_at(&op, at(arrival), false).unwrap();
        let limited = UploadFailure {
            permanent: false,
            rejected: true,
            before_send: false,
            delay: 120,
        };
        state.failed_at(&op, limited, at(arrival)).unwrap();
        let u = other.uploads().unwrap().remove(0);
        assert!(
            other
                .claim_upload_at(&u.operation, at(Duration::from_millis(220_010)), false)
                .is_err()
        );
        assert_eq!(u.deadline, 221);
        let b = AccountId::new("other");
        crate::generation::throttle(&state, &b, 120, false, profile::deadline_base(arrival), 0)
            .unwrap();
        assert!(crate::generation::check(&other, &b, 220).is_err());
        drop((state, other));
        let state = crate::Profile::open(tmp.path()).unwrap().0;
        assert!(crate::generation::check(&state, &b, 220).is_err());
        crate::generation::check(&state, &b, 221).unwrap();
        assert!(
            state
                .claim_upload_at(&u.operation, at(Duration::from_millis(220_999)), false)
                .is_err()
        );
        state
            .claim_upload_at(&u.operation, at(Duration::from_secs(221)), false)
            .unwrap();
    }
    #[test]
    fn q02_mirror_timer_combines_retry_and_shared_deadlines_after_restart() {
        private_volume!();
        let tmp = tempfile::tempdir().unwrap();
        let state = crate::Profile::initialize(tmp.path()).unwrap().0;
        let a = AccountId::new("one");
        let b = AccountId::new("two");
        for (owner, name, at, delay) in [
            (&a, "first", 100, 120),
            (&a, "second", 85, 0),
            (&b, "third", 100, 0),
        ] {
            let op = state
                .enqueue(Intent::provider(
                    owner,
                    "mkdir",
                    None,
                    Some(&DriveItemId::new("parent")),
                    name,
                ))
                .unwrap();
            let op = state.bind(&op, &DriveItemId::new(name)).unwrap();
            state.claim_upload_at(&op, at, false).unwrap();
            state
                .failed_at(
                    &op,
                    UploadFailure {
                        permanent: false,
                        rejected: true,
                        before_send: false,
                        delay,
                    },
                    at,
                )
                .unwrap();
        }
        crate::generation::throttle(&state, &a, 120, false, 100, 0).unwrap();
        drop(state);
        let state = crate::Profile::open(tmp.path()).unwrap().0;
        let deadlines = || {
            let mut d = state.mirror_retry_deadlines().unwrap();
            d.sort();
            d
        };
        assert_eq!(deadlines(), [105, 220, 220]);
        crate::generation::throttle(&state, &b, 150, true, 100, 0).unwrap();
        assert_eq!(deadlines(), [250, 250, 250]);
        assert!(
            state
                .uploads()
                .unwrap()
                .iter()
                .all(|u| u.writes == 1 && u.probes == 0)
        );
    }

    #[test]
    fn throttled_preflight_is_retryable_without_recording_a_send() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let state = crate::Profile::initialize(dir.path()).unwrap().0;
        let owner = AccountId::new("one");
        let op = state
            .enqueue(Intent::provider(
                &owner,
                "stream-create",
                None,
                Some(&DriveItemId::new("parent")),
                "name",
            ))
            .unwrap();
        let limited = UploadFailure {
            before_send: false,
            rejected: false,
            permanent: false,
            delay: 120,
        };
        state.claim_upload_at(&op, 100, false).unwrap();
        state
            .failed_at(
                &op,
                PortError::new(limited).before_upload().upload_failure(),
                101,
            )
            .unwrap();
        let u = state.uploads().unwrap().remove(0);
        assert_eq!(
            (u.writes, u.probes, u.deadline, u.operation.phase.as_str()),
            (0, 0, 221, "retry")
        );
        assert!(state.claim_upload_at(&u.operation, 220, false).is_err());
        state.claim_upload_at(&u.operation, 221, false).unwrap();
        state.failed_at(&u.operation, limited, 222).unwrap();
        let op = state.pending(&owner).unwrap().remove(0);
        state.claim_upload_at(&op, 342, true).unwrap();
        state.failed_at(&op, limited, 343).unwrap();
        let u = state.uploads().unwrap().remove(0);
        assert_eq!(
            (u.writes, u.probes, u.deadline, u.operation.phase.as_str()),
            (1, 1, 463, "uncertain")
        );
        assert!(state.claim_upload_at(&u.operation, 463, false).is_err());
    }
    #[test]
    fn up16_generated_id_cannot_claim_a_prior_subtree_after_projection_loss() {
        private_volume!();
        for action in ["stream-trash", "stream-replace"] {
            for same in [true, false] {
                let tmp = tempfile::tempdir().unwrap();
                let state = crate::Profile::initialize(tmp.path()).unwrap().0;
                let owner = AccountId::new("one");
                let previous = AccountId::new(if same { "one" } else { "former" });
                let parent = DriveItemId::new("parent");
                let replaced = DriveItemId::new("archived");
                let source = DriveItemId::new("source");
                let item = if action == "stream-trash" {
                    &replaced
                } else {
                    &source
                };
                let mut past =
                    Intent::provider(&previous, action, Some(item), Some(&parent), "prior");
                if action == "stream-replace" {
                    past.replacement = Some(replaced.clone());
                }
                past.digest = Some("tree\narchived\nchild".into());
                let prior = state.enqueue(past).unwrap();
                state.dispatch(&prior).unwrap();
                state.confirm(&prior, item, &[]).unwrap();
                drop(state);
                std::fs::remove_file(tmp.path().join("drive-index.sqlite3")).unwrap();
                let state = crate::Profile::open(tmp.path()).unwrap().0;
                let intent = Intent::provider(&owner, "stream-mkdir", None, Some(&parent), "new");
                let queued = state.enqueue(intent).unwrap();
                assert!(state.bind(&queued, &DriveItemId::new("child")).is_err());
                assert_eq!(
                    state.pending(&owner).unwrap(),
                    std::slice::from_ref(&queued)
                );
                assert!(state.uploads().unwrap().is_empty());
                let fresh = DriveItemId::new("unclaimed");
                assert_eq!(state.bind(&queued, &fresh).unwrap().planned, Some(fresh));
            }
        }
    }

    #[test]
    fn up03_server_error_persists_the_later_provider_or_shared_deadline() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let state = crate::Profile::initialize(dir.path()).unwrap().0;
        let owner = AccountId::new("one");
        let mut intent = Intent::provider(
            &owner,
            "stream-create",
            None,
            Some(&DriveItemId::new("parent")),
            "name",
        );
        intent.revision = "4:10".into();
        intent.stage = Some("stage".into());
        intent.digest = Some("digest".into());
        let id = DriveItemId::new("reserved");
        let op = state.bind(&state.enqueue(intent).unwrap(), &id).unwrap();
        assert!(state.sending(&id).is_err());
        state.claim_upload_at(&op, 100, false).unwrap();
        let active = state.sending(&id).unwrap();
        super::super::generation::throttle(&state, &owner, 75, false, 103, 0).unwrap();
        assert_eq!(state.interrupted_at(&active, 65, 103).unwrap(), 75);
        assert!(state.probe_session_at(&active, 177).is_err());
        state.probe_session_at(&active, 178).unwrap();
        assert_eq!(state.interrupted_at(&active, 120, 180).unwrap(), 120);
        assert!(state.probe_session_at(&active, 299).is_err());
        drop(state);
        let state = crate::Profile::open(dir.path()).unwrap().0;
        let status = state.uploads().unwrap().remove(0);
        assert_eq!(status.deadline, 300);
        assert_eq!((status.writes, status.probes), (1, 1));
        assert_eq!(status.operation.phase, "uncertain");
        assert_eq!(status.operation.planned, Some(id));
    }

    #[test]
    fn up03_session_probes_share_the_original_budget_across_restart() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let state = crate::Profile::initialize(dir.path()).unwrap().0;
        let owner = AccountId::new("one");
        let mut intent = Intent::provider(
            &owner,
            "stream-create",
            None,
            Some(&DriveItemId::new("parent")),
            "name",
        );
        intent.revision = "4:10".into();
        intent.stage = Some("stage".into());
        intent.digest = Some("digest".into());
        let id = DriveItemId::new("reserved");
        let op = state.bind(&state.enqueue(intent).unwrap(), &id).unwrap();
        assert!(state.sending(&id).is_err());
        state.claim_upload_at(&op, 100, false).unwrap();
        let active = state.sending(&id).unwrap();
        for (now, delay) in [(103, 5), (111, 15), (129, 30)] {
            assert_eq!(state.interrupted_at(&active, 0, now).unwrap(), delay as u64);
            assert!(state.probe_session_at(&active, now + delay - 1).is_err());
            state.probe_session_at(&active, now + delay).unwrap();
            assert!(state.probe_session_at(&active, now + delay).is_err());
        }
        assert!(state.interrupted_at(&active, 0, 161).is_err());
        drop(state);
        let state = crate::Profile::open(dir.path()).unwrap().0;
        let status = state.uploads().unwrap().remove(0);
        assert!(status.terminal && status.operation.phase == "uncertain");
        assert_eq!((status.writes, status.probes), (1, 3));
        assert_eq!(status.operation.planned, Some(id));
        assert!(!state.due(&status.operation).unwrap());
    }
    #[test]
    fn up04_budget_is_terminal_in_the_same_commit_and_after_replay() {
        private_volume!();
        use crate::{backup, profile::Installation, schema::Kind, segments, storage};
        for action in ["stream-create", "stream-mkdir", "stream-update"] {
            let d = tempfile::tempdir().unwrap();
            let root = d.path();
            let state = crate::Profile::initialize(root).unwrap().0;
            let owner = AccountId::new("one");
            let id = DriveItemId::new("receipt");
            let update = action == "stream-update";
            let mut intent = Intent::provider(
                &owner,
                action,
                update.then_some(&id),
                Some(&DriveItemId::new("parent")),
                "name",
            );
            if action != "stream-mkdir" {
                intent.revision = "4:1".into();
                intent.stage = Some("stage".into());
                intent.digest = Some("digest".into());
            }
            let mut op = state.enqueue(intent).unwrap();
            if !update {
                op = state.bind(&op, &id).unwrap();
            }
            state.claim_upload_at(&op, 100, false).unwrap();
            let probe = action == "stream-create";
            if probe {
                state
                    .failed_at(
                        &op,
                        UploadFailure {
                            before_send: false,
                            rejected: false,
                            permanent: false,
                            delay: 0,
                        },
                        100,
                    )
                    .unwrap();
                op = state.pending(&owner).unwrap().remove(0);
                state.claim_upload_at(&op, 105, true).unwrap();
            }
            let pending = state.uploads().unwrap().remove(0);
            assert!(!pending.terminal);
            assert_eq!(pending.reason, "in-flight");
            assert_eq!((pending.writes, pending.probes), (1, u32::from(probe)));
            state.create_backup().unwrap();
            let manifest = backup::snapshots(root, &["manual"]).unwrap().pop().unwrap();
            state.confirm(&op, &id, &[]).unwrap();
            let proof = |c: &Connection| {
                let ok:bool=c.query_row("SELECT phase='confirmed' AND result_id=?2 AND terminal=1 AND reason='confirmed' AND writes=1 AND probes=?3 AND rounds=1+?3 FROM operations JOIN upload_budget USING(operation_id) WHERE operation_id=?1",params![op.id,id.as_str(),probe],|r|r.get(0)).unwrap();
                assert!(ok, "{action}");
            };
            proof(&state.connection.lock().unwrap());
            let p: Installation = storage::read(&root.join("installation.json")).unwrap();
            let (_, source) = backup::verified(&manifest, Kind::State, &p.id).unwrap();
            let candidate = root.join("replay.sqlite3");
            backup::copy(root, &source, &candidate).unwrap();
            let mut image = storage::connect(&candidate, false, false).unwrap();
            assert_eq!(
                segments::restore(root, &p, &mut image, false, &mut Default::default()).unwrap(),
                1
            );
            proof(&image);
        }
    }

    #[test]
    fn up12_manual_verification_at_full_admission_keeps_earlier_claims_active() {
        private_volume!();
        use crate::{SyncStateStore, segments::FAULT, storage};
        for update in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let root = d.path();
            let state = crate::Profile::initialize(root).unwrap().0;
            let owner = AccountId::new("one");
            let id = DriveItemId::new("receipt");
            let action = if update {
                "stream-update"
            } else {
                "stream-create"
            };
            let mut intent = Intent::provider(
                &owner,
                action,
                update.then_some(&id),
                Some(&DriveItemId::new("parent")),
                "name",
            );
            intent.revision = "4:1".into();
            intent.stage = Some("stage".into());
            intent.digest = Some("digest".into());
            FAULT.set(if update {
                "fourteen-slots"
            } else {
                "eleven-slots"
            });
            let mut op = state.enqueue(intent).unwrap();
            if !update {
                op = state.bind(&op, &id).unwrap();
            }
            let original = op.id.clone();
            for (i, now) in [100, 105, 120, 150].into_iter().enumerate() {
                state.claim_upload_at(&op, now, i > 0).unwrap();
                state
                    .failed_at(
                        &op,
                        UploadFailure {
                            before_send: false,
                            rejected: false,
                            permanent: false,
                            delay: 0,
                        },
                        now,
                    )
                    .unwrap();
                op = state.pending(&owner).unwrap().remove(0);
            }
            let other = AccountId::new("other");
            if update {
                for n in 0..4 {
                    state.set_cursor(&other, &n.to_string()).unwrap();
                }
            }
            assert!(state.set_cursor(&other, "full").is_err());
            assert!(state.uploads().unwrap()[0].terminal);
            for now in [200, 300] {
                state.retry_at(&op, now).unwrap();
                let points = || crate::backup::snapshots(root, &["technical"]).unwrap();
                let previous = points();
                assert!(!previous.is_empty());
                assert!(state.retry_at(&op, now).is_err());
                assert_eq!(points(), previous);
                assert!(state.claim_upload_at(&op, now, false).is_err());
                assert_eq!(original, op.id);
                assert_eq!(op.planned.as_ref().or(op.intent.item.as_ref()), Some(&id));
                let p: serde_json::Value = storage::read(&root.join("installation.json")).unwrap();
                let book = &p["journal"];
                assert_eq!(book["floor"]["position"], 0);
                assert_eq!(
                    book["policy"]["coverage"]["floor"]["position"]
                        .as_i64()
                        .unwrap(),
                    0
                );
                assert_eq!(book["policy"]["coverage"]["excluded"], 0);
                let last = book["policy"]["audit"].as_u64().unwrap();
                let mut work = crate::segments::ArchiveAudit::default();
                let fault = FAULT.replace("cycle-600");
                for elapsed in [600, 900] {
                    if elapsed == 900 {
                        FAULT.set("cycle-900");
                    }
                    assert!(!state.archive_step(&mut work).unwrap());
                    let snapshot: serde_json::Value =
                        storage::read(&root.join("installation.json")).unwrap();
                    assert_eq!(
                        snapshot["journal"]["policy"]["audit"],
                        if elapsed == 600 { last } else { last + 900 }
                    );
                    assert!(!root.join("maintenance.json").exists());
                }
                FAULT.set(fault);
                state.check_dispatch().unwrap();
                state.claim_upload_at(&op, now, true).unwrap();
                if now == 200 {
                    state
                        .failed_at(
                            &op,
                            UploadFailure {
                                before_send: false,
                                rejected: false,
                                permanent: false,
                                delay: 0,
                            },
                            now,
                        )
                        .unwrap();
                    op = state.pending(&owner).unwrap().remove(0);
                } else {
                    state.confirm(&op, &id, &[]).unwrap();
                }
            }
            assert!(state.pending(&owner).unwrap().is_empty());
            drop(state);
            FAULT.set("");
            let state = crate::Profile::open(root).unwrap().0;
            state.check_dispatch().unwrap();
            assert!(state.pending(&owner).unwrap().is_empty());
        }
    }

    #[test]
    fn mass_preflight_retry_keeps_the_verified_root_and_recent_receipt() {
        private_volume!();
        use revolution_drive_application::mass_changes::{Change, MassFile, PlannedChange};
        use std::{fs, sync::Arc};
        for first in [None, Some(99), Some(40), Some(39)] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let state = crate::Profile::initialize(root).unwrap().0;
            let owner = AccountId::new("one");
            let parent = DriveItemId::new("parent");
            let id = DriveItemId::new("item");
            let mut intent =
                Intent::provider(&owner, "stream-update", Some(&id), Some(&parent), "file");
            intent.revision = "base".into();
            intent.digest = Some("digest".into());
            let mut file = MassFile::item("physical-drive", &id).unwrap();
            let plan = Arc::new(PlannedChange::intent(&intent));
            file.plan = Some(plan.clone());
            let input = [(file, Change::Replacement)];
            let op = if let Some(at) = first {
                state.observe_at(&owner, &input, Some(at)).unwrap();
                state
                    .enqueue_observed(intent.clone(), "physical-drive", &plan)
                    .unwrap()
            } else {
                state.enqueue(intent.clone()).unwrap()
            };
            state
                .preflight_failed(
                    &op,
                    UploadFailure {
                        before_send: true,
                        rejected: true,
                        delay: 0,
                        permanent: false,
                    },
                )
                .unwrap();
            state.observe_at(&owner, &input, Some(100)).unwrap();
            let next = state
                .enqueue_observed(intent, "physical-drive", &plan)
                .unwrap();
            assert_eq!(next.id, op.id);
            assert_eq!(next.phase, "retry");
            state
                .claim_upload_at(&next, clock().unwrap() + 120, false)
                .unwrap();
            let result = revolution_drive_domain::DriveItem {
                id: id.clone(),
                parents: vec![parent.clone()],
                name: "file".into(),
                kind: revolution_drive_domain::ItemKind::File {
                    size: 7,
                    md5: Some("digest".into()),
                },
                modified: std::time::UNIX_EPOCH + std::time::Duration::from_secs(17),
                capabilities: Default::default(),
            };
            state.confirm_provider(&next, &result).unwrap();
            let burst = (0..50)
                .map(|i| {
                    (
                        MassFile::item("d", &DriveItemId::new(i.to_string())).unwrap(),
                        Change::Deletion,
                    )
                })
                .collect::<Vec<_>>();
            assert!(state.observe_at(&owner, &burst, Some(160)).is_err());
            drop(state);
            assert!(crate::Profile::open(root).is_err());
            let data = fs::read_to_string(root.join("mass-activity/1-0.data")).unwrap();
            let rows = data
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .collect::<Vec<_>>();
            let event = rows
                .iter()
                .find(|r| r["Observed"]["identity"] == "item")
                .unwrap();
            let ops = rows
                .iter()
                .filter_map(|r| r.get("Operation"))
                .collect::<Vec<_>>();
            assert_eq!(ops.len(), 1);
            let work = ops[0];
            assert_eq!(work["id"], op.id);
            assert_eq!(work["observed"], 100);
            assert_eq!(work["plan"], event["Observed"]["plan"]);
            assert_eq!(work["drive"], "physical-drive");
            assert_eq!(work["coordinate"], "parent");
            assert_eq!(work["result"], "item");
            assert!(work["result_version"].as_str().unwrap().contains("digest"));
            assert_eq!(work["outcome"], "Succeeded");
            assert_eq!(work["attempt"], 2);
        }
    }

    #[test]
    fn mass_results_track_the_claimed_attempt_and_the_exact_plan() {
        private_volume!();
        use revolution_drive_application::mass_changes::{Change, MassFile, PlannedChange};
        use std::{fs, sync::Arc};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let state = crate::Profile::initialize(root).unwrap().0;
        let owner = AccountId::new("one");
        let parent = DriveItemId::new("parent");
        let item = DriveItemId::new("item");
        let mut target =
            Intent::provider(&owner, "stream-update", Some(&item), Some(&parent), "file");
        target.revision = "base".into();
        target.digest = Some("later".into());
        let mut early = target.clone();
        early.digest = Some("earlier".into());
        let make = |intent: &Intent, drive: &str| {
            let mut file = MassFile::item(drive, &item).unwrap();
            file.plan = Some(Arc::new(PlannedChange::intent(intent)));
            (file, Change::Replacement)
        };
        let input = [
            make(&early, "root"),
            make(&target, "other"),
            make(&target, "root"),
        ];
        state.observe(&owner, &input).unwrap();
        let plan = input[2].0.plan.as_deref().unwrap();
        assert!(state.enqueue_observed(early.clone(), "root", plan).is_err());
        assert!(
            state
                .enqueue_observed(target.clone(), "wrong", plan)
                .is_err()
        );
        assert!(state.pending(&owner).unwrap().is_empty());
        // A preflight can have created a queue row before discovering the
        // physical drive. Reuse its identity, never the speculative UUID.
        let prior = state.enqueue(target.clone()).unwrap();
        let op = state
            .enqueue_observed(target.clone(), "root", plan)
            .unwrap();
        assert_eq!(prior, op);
        assert!(
            state
                .enqueue_observed(target.clone(), "other", plan)
                .is_err()
        );
        assert_eq!(state.enqueue_observed(target, "root", plan).unwrap(), op);
        state.claim_upload_at(&op, 100, false).unwrap();
        let live = state.sending(&item).unwrap();
        let patch = state
            .prepare_patch(&live, &DriveItemId::new("root"), 17, &[])
            .unwrap();
        state
            .failed_at(
                &op,
                UploadFailure {
                    before_send: false,
                    rejected: false,
                    permanent: false,
                    delay: 0,
                },
                100,
            )
            .unwrap();
        let prior = state.pending(&owner).unwrap().remove(0);
        assert_eq!((prior.attempts, prior.phase.as_str()), (1, "uncertain"));
        state.claim_upload_at(&prior, 105, true).unwrap();
        state.confirm(&prior, &item, &[]).unwrap();
        state.confirm(&prior, &item, &[]).unwrap();
        let read = || {
            fs::read_to_string(root.join("mass-activity/1-0.data"))
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .collect::<Vec<_>>()
        };
        let mut candidates = 0;
        let mut key = None;
        let mut results = 0;
        let data = read();
        for row in &data {
            if let Some(e) = row.get("Observed") {
                candidates += 1;
                if e["drive"] == "root" && e["step"]["source"].as_str().unwrap().contains("later") {
                    key = Some(e["plan"].clone());
                }
            }
        }
        let key = key.unwrap();
        for row in &data {
            if let Some(work) = row.get("Operation") {
                assert_eq!(work["id"], op.id);
                assert_eq!(work["plan"], key);
                assert_eq!(work["drive"], "root");
                assert_eq!(work["coordinate"], "parent");
                assert_eq!(work["outcome"], "Succeeded");
                assert_eq!(work["attempt"], 2);
                assert_eq!(work["patch"]["base"], 17);
                assert_eq!(work["patch"]["attempt"], patch.attempt);
                assert_eq!(work["patch"]["root"], "root");
                assert_eq!(work["patch"]["marker_digest"].as_str().unwrap().len(), 64);
                results += 1;
            }
        }
        assert_eq!((candidates, results), (3, 1));
        assert!(state.pending(&owner).unwrap().is_empty());
        drop(state);
        drop(crate::Profile::open(root).unwrap());
        assert_eq!(data, read());
    }

    #[test]
    fn deadlines_survive_restart_and_uncertain_rounds_cannot_write() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let owner = AccountId::new("one");
        let intent = Intent::provider(
            &owner,
            "stream-create",
            None,
            Some(&DriveItemId::new("parent")),
            "name",
        );
        let state = crate::Profile::initialize(dir.path()).unwrap().0;
        let mut op = state.enqueue(intent).unwrap();
        let id = op.id.clone();
        assert_eq!([interval(1), interval(2), interval(3)], [5, 15, 30]);
        drop(state);
        for (i, (now, next)) in [(100, 105), (105, 126), (126, 156), (156, 156)]
            .into_iter()
            .enumerate()
        {
            let state = crate::Profile::open(dir.path()).unwrap().0;
            assert_eq!(state.pending(&owner).unwrap(), [op.clone()]);
            assert_eq!(id, op.id);
            let probe = i > 0;
            if probe {
                assert!(state.claim_upload_at(&op, now - 1, true).is_err());
                assert!(state.claim_upload_at(&op, now, false).is_err());
            }
            state.claim_upload_at(&op, now, probe).unwrap();
            assert!(state.claim_upload_at(&op, now, probe).is_err());
            state
                .failed_at(
                    &op,
                    UploadFailure {
                        before_send: false,
                        rejected: probe,
                        permanent: false,
                        delay: if i == 1 { 21 } else { 0 },
                    },
                    now,
                )
                .unwrap();
            let status = state.uploads().unwrap().remove(0);
            assert_eq!(
                (
                    status.writes,
                    status.probes,
                    status.deadline,
                    status.terminal
                ),
                (1, i as u32, next, i == 3)
            );
            op = status.operation;
            assert_eq!(op.phase, "uncertain");
        }
        let state = crate::Profile::open(dir.path()).unwrap().0;
        assert!(state.claim_upload_at(&op, 10000, true).is_err());
        let successes = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| scope.spawn(|| state.retry_at(&op, 10000).is_ok()))
                .collect();
            workers
                .into_iter()
                .map(|w| usize::from(w.join().unwrap()))
                .sum::<usize>()
        });
        assert_eq!(successes, 1);
        assert!(state.claim_upload_at(&op, 10000, false).is_err());
        state.claim_upload_at(&op, 10000, true).unwrap();
        drop(state);
        let state = crate::Profile::open(dir.path()).unwrap().0;
        let status = &state.uploads().unwrap()[0];
        assert!(status.terminal);
        assert!(
            state
                .claim_upload_at(&status.operation, 20000, true)
                .is_err()
        );
        assert_eq!(
            (
                status.writes,
                status.probes,
                status.operation.phase.as_str()
            ),
            (1, 4, "uncertain")
        );
    }

    #[test]
    fn capacity_pause_and_permanent_refusal_do_not_grant_extra_attempts() {
        private_volume!();
        let dir = tempfile::tempdir().unwrap();
        let owner = AccountId::new("two");
        let state = crate::Profile::initialize(dir.path()).unwrap().0;
        let op = state
            .enqueue(Intent::provider(
                &owner,
                "create",
                None,
                Some(&DriveItemId::new("parent")),
                "name",
            ))
            .unwrap();
        state.defer(&op).unwrap();
        let pending = state.uploads().unwrap().remove(0);
        let now = pending.deadline as i64;
        let op = pending.operation;
        state.manual_pause(true).unwrap();
        assert!(state.claim_upload_at(&op, now, false).is_err());
        state.manual_pause(false).unwrap();
        assert_eq!(state.uploads().unwrap()[0].writes, 0);
        state.claim_upload_at(&op, now, false).unwrap();
        state
            .failed_at(
                &op,
                UploadFailure {
                    before_send: false,
                    rejected: true,
                    permanent: true,
                    delay: 900,
                },
                now,
            )
            .unwrap();
        let status = state.uploads().unwrap().remove(0);
        assert!(status.terminal);
        assert_eq!(
            (status.writes, status.probes, status.reason.as_str()),
            (1, 0, "permission")
        );
        assert!(state.retry_at(&status.operation, now + 899).is_err());
        assert!(
            state
                .claim_upload_at(&status.operation, now + 900, false)
                .is_err()
        );
        state.retry_at(&status.operation, now + 900).unwrap();
    }
}

#[test]
fn mirror_source_envelopes_fail_closed() {
    private_volume!();
    for malformed in [
        "mirror-source",
        "mirror-source/2/1/2/3/old",
        "mirror-source/1/0/0/4/revision",
        "mirror-source/1/3/4",
        "mirror-source/1/3/4/2/",
        "mirror-source/1/3/04/2/r",
    ] {
        assert!(decode("update", malformed.into()).is_err());
        assert!(decode("create", malformed.into()).is_err());
    }
    assert_eq!(
        decode("update", "legacy".into()).unwrap(),
        ("legacy".into(), None)
    );
    let (prior, source) = decode("update", "mirror-source/1/5/6/0/old/path".into()).unwrap();
    assert_eq!(prior, "old/path");
    assert_eq!(source.unwrap().inode, 6);
    let prior = "source:6:8:old";
    assert_eq!(
        decode("create", prior.into()).unwrap(),
        (prior.into(), None)
    );
    for raw in ["mirror-source/1/5/7/8/", "mirror-source/1/5/6/9/"] {
        assert!(decode("create", format!("{raw}{prior}")).is_err());
    }
    let (original, source) = decode("create", format!("mirror-source/1/5/6/8/{prior}")).unwrap();
    assert_eq!(original, prior);
    assert_eq!(source.unwrap().device, 5);
}
