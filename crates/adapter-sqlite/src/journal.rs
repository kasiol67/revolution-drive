//! State transitions use compare-and-set. Unknown outcomes never return to the retry queue.
use super::{SqliteSyncState, profile, store_item};
use revolution_drive_application::ports::{
    ConflictHold, Intent, Journal, Mapping, Operation, PortError,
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

// Only Mirror updates use this envelope. Keep the v4 table layout and
// segment preimages intact. Never infer an absent source during replay.
fn revision(intent: &Intent) -> rusqlite::Result<String> {
    if let Some(s) = intent.source {
        verified(
            intent.action == "update"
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
    if action != "update" || !stored.starts_with("mirror-source") {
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
    Ok((prior.to_owned(), Some(source)))
}

pub(super) fn read(row: &Row<'_>) -> rusqlite::Result<Operation> {
    let action: String = row.get("intent")?;
    let (revision, source) = decode(&action, row.get("revision")?)?;
    Ok(Operation {
        id: row.get("operation_id")?,
        phase: row.get("phase")?,
        attempts: row.get("attempts")?,
        intent: Intent {
            account: AccountId::new(row.get::<_, String>("account_id")?),
            drive: row.get("drive_id")?,
            item: row
                .get::<_, Option<String>>("item_id")?
                .map(DriveItemId::new),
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
fn lookup(db: &Connection, op: &Operation) -> rusqlite::Result<Operation> {
    let found = db.query_row(
        "SELECT * FROM operations WHERE operation_id=?1",
        [&op.id],
        read,
    )?;
    verified(found.intent == op.intent)?;
    Ok(found)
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
    let mut previous=c.prepare("SELECT * FROM operations WHERE account_id=?1 AND intent IN ('stream-trash','stream-replace') AND digest IS NOT NULL")?;
    for previous in previous.query_map([owner], read)? {
        verified(!tree(&previous?.intent)?.contains(result.as_str()))?;
    }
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

fn allow_operation(c: &Connection, intent: &Intent) -> rusqlite::Result<()> {
    if intent.action == "remove-local" {
        guard_prompt(
            c,
            &intent.account,
            intent.item.as_ref().ok_or(Error::InvalidQuery)?,
        )?;
    }
    let holds = unresolved_rows(c, &intent.account)?;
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
        let other = entry?.intent;
        if other != *intent {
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
        self.change(|c|{
            verified(lookup(c,op)?==*op && op.intent.is_upload() && matches!(op.phase.as_str(),"retry"|"uncertain"))?;
            allow_operation(c,&op.intent)?;
            verified(c.execute("UPDATE upload_budget SET rounds=0,terminal=0,reason='manual' WHERE operation_id=?1 AND terminal=1 AND EXISTS(SELECT 1 FROM operations WHERE operation_id=?1 AND retry_at<=?2)",params![op.id,now])?==1)
        })
    }

    fn claim_upload_at(&self, op: &Operation, now: i64, verify: bool) -> Result<(), PortError> {
        super::storage::reserve(&self.lease.root, 1 << 20).map_err(PortError::new)?;
        self.change(|c|{
            verified(op.intent.is_upload() && lookup(c,op)?==*op && op.intent.version.is_none())?;
            verified(if verify {op.phase=="uncertain"}else{matches!(op.phase.as_str(),"queued"|"retry")})?;
            allow_operation(c,&op.intent)?;
            let round:i64=c.query_row("UPDATE upload_budget SET rounds=rounds+1,writes=writes+?2,probes=probes+?3,last_at=?4,reason='in-flight'
                WHERE operation_id=?1 AND rounds<4 AND terminal=0 RETURNING rounds",params![op.id,!verify,verify,now],|r|r.get(0))?;
            verified(c.execute("UPDATE operations SET phase='sending',attempts=attempts+1,retry_at=?3 WHERE operation_id=?1 AND retry_at<=?2",
                params![op.id,now,now.saturating_add(interval(round))])?==1)
        })
    }
    fn failed_at(
        &self,
        op: &Operation,
        failure: revolution_drive_application::ports::UploadFailure,
        now: i64,
    ) -> Result<(), PortError> {
        self.change(|c| {
            let actual = lookup(c, op)?;
            verified(
                op.intent.is_upload()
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
            let reason = if failure.permanent {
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
                params![op.id, phase, now.saturating_add(delay)],
            )?;
            Ok(())
        })
    }
}
impl Journal for SqliteSyncState {
    fn abandoned(&self, op: &Operation) -> Result<(), PortError> {
        self.change(|c|{
            verified(op.intent.is_upload() && op.phase=="sending" && lookup(c,op)?==*op)?;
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
        self.claim_upload_at(op, clock()?, true)
    }
    fn upload_failed(
        &self,
        op: &Operation,
        failure: revolution_drive_application::ports::UploadFailure,
    ) -> Result<(), PortError> {
        self.failed_at(op, failure, clock()?)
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
    fn displaced(
        &self,
        owner: &AccountId,
        row: &revolution_drive_application::ports::Reviewed,
        bytes: u64,
        digest: &str,
    ) -> Result<std::path::PathBuf, PortError> {
        self.check_dispatch()?;
        let dir = self.lease.root.join("recovery/displaced");
        super::storage::directory(&dir, true).map_err(PortError::new)?;
        super::storage::reserve(&dir, bytes).map_err(PortError::new)?;
        let id = profile::id().map_err(PortError::new)?;
        let metadata = self.lease.root.join("recovery/displaced-metadata");
        super::storage::directory(&metadata, true).map_err(PortError::new)?;
        // An interrupted preservation may leave a reservation. Only a
        // separately verified payload is evidence of a complete copy.
        let record = serde_json::json!({"account":owner.as_str(),"item":row.id.as_str(),
            "path":row.path.to_str().ok_or_else(PortError::isolation)?,
            "version":row.evidence,"side":if row.effect=="local"{"drive"}else{"local"},
            "bytes":bytes,"md5":digest});
        super::storage::json(&metadata.join(&id), &record, false).map_err(PortError::new)?;
        Ok(dir.join(id))
    }

    fn unresolved(&self, account: &AccountId) -> Result<Vec<ConflictHold>, PortError> {
        self.with(|c| unresolved_rows(c, account))
    }
    fn observe(
        &self,
        account: &AccountId,
        changes: &[(String, revolution_drive_application::ports::Change)],
    ) -> Result<(), PortError> {
        use revolution_drive_application::ports::mass_limit;
        use sha2::{Digest, Sha256};
        if changes.is_empty() {
            return self.check();
        }
        let writer =
            super::storage::lock(&self.lock_dir.join("authority")).map_err(PortError::new)?;
        writer.try_lock().map_err(PortError::new)?;
        self.check()?;
        let marker = self.lease.root.join("installation.json");
        let mut record: profile::Installation =
            super::storage::read(&marker).map_err(PortError::new)?;
        let now = profile::now().map_err(PortError::new)?;
        record
            .observations
            .retain(|(_, _, time)| now.saturating_sub(*time) <= 60);
        let mut observations: std::collections::BTreeMap<_, _> = record
            .observations
            .into_iter()
            .map(|(key, kind, time)| ((key, kind), time))
            .collect();
        for (key, change) in changes {
            let tag = format!(
                "{:x}",
                Sha256::digest(format!("{:?}:{key}", account.as_str()))
            );
            observations
                .entry((tag, *change as u8))
                .and_modify(|t| *t = (*t).max(now))
                .or_insert(now);
            if observations.len() >= 1000 {
                break;
            }
        }
        record.observations = observations
            .into_iter()
            .map(|((key, kind), time)| (key, kind, time))
            .collect();
        record.mass_paused = mass_limit(&record.observations, now);
        if record.mass_paused {
            record.incident = Some(profile::id().map_err(PortError::new)?)
        }
        super::storage::json(&marker, &record, true).map_err(PortError::new)?;
        self.check()
    }
    fn check(&self) -> Result<(), PortError> {
        self.check_dispatch()
    }
    fn pending(&self, account: &AccountId) -> Result<Vec<Operation>, PortError> {
        self.with(|c|c.prepare("SELECT * FROM operations WHERE account_id=?1 AND phase NOT IN ('confirmed','preserved') ORDER BY rowid")?
            .query_map([account.as_str()],read)?.collect())
    }

    fn enqueue(&self, intent: Intent) -> Result<Operation, PortError> {
        let id = profile::id().map_err(PortError::new)?;
        self.change(|c|{
            allow_operation(c,&intent)?;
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
                verified(old.intent==proposed && matches!(old.phase.as_str(),"retry"|"queued"))?;
                return Ok(old)
            }
            c.execute("INSERT INTO operations(operation_id,account_id,drive_id,item_id,parent_id,intent,path,revision,stage,digest,version_id,replacement_id,provider_name,phase)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,'queued')",
                params![id,account,intent.drive,item,parent,intent.action,path,revision(&intent)?,intent.stage,intent.digest,intent.version,replacement,intent.provider_name])?;
            if intent.is_upload(){c.execute("INSERT INTO upload_budget(operation_id) VALUES(?1)",[&id])?;}
            Ok(Operation{id,intent,phase:"queued".into(),attempts:0})
        })
    }

    fn dispatch(&self, op: &Operation) -> Result<(), PortError> {
        self.check_dispatch()?;
        let now = clock()?;
        if op.intent.is_upload() {
            return self.claim_upload_at(op, now, false);
        }
        if let Err(e) = super::storage::reserve(&self.lease.root, 1 << 20) {
            // No dispatch claim exists yet. The exact unchanged intent may
            // retry with backoff after capacity returns.
            self.defer(op)?;
            return Err(PortError::new(e));
        }
        self.change(|c|{
            verified(lookup(c,op)?==*op && op.intent.version.is_none())?;
            allow_operation(c,&op.intent)?;
            if op.intent.action=="trash"{trash_members(c,&op.intent)?;}
            verified(c.execute("UPDATE operations SET phase='sending',attempts=attempts+1
                WHERE operation_id=?1 AND phase IN ('queued','retry') AND retry_at<=?2 AND attempts<8",params![op.id,now])?==1)
        })
    }
    fn preserved(&self, op: &Operation) -> Result<(), PortError> {
        self.change(|c| {
            let actual = lookup(c, op)?;
            verified(
                actual.intent.action == "remove-local"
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
        if op.intent.is_upload() {
            return self.upload_failed(op, PortError::isolation().upload_failure());
        }
        self.change(|c| {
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
        let now = clock()?;
        self.change(|c|{
            verified(lookup(c,op)?==*op && matches!(op.phase.as_str(),"queued"|"retry"))?;
            let next=now.checked_add(5<<op.attempts.min(7)).ok_or(Error::InvalidQuery)?;
            if op.intent.is_upload(){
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

    fn confirm(
        &self,
        op: &Operation,
        result: &DriveItemId,
        mappings: &[Mapping],
    ) -> Result<(), PortError> {
        self.change(|c|{
            let actual=lookup(c,op)?;
            let account=&op.intent.account;
            verified(!result.as_str().is_empty() && op.intent.item.as_ref().is_none_or(|id|id==result))?;
            if actual.phase=="confirmed"{
                return verified(c.prepare("SELECT 1 FROM operations WHERE operation_id=?1 AND result_id=?2")?.exists(params![op.id,result.as_str()])?)
            }
            verified((actual.phase=="sending" && actual.attempts==op.attempts+1)
              || (actual.phase=="uncertain" && actual==*op))?;
            if matches!(op.intent.action.as_str(),"stream-create"|"stream-mkdir"|"create"|"mkdir"){
                verified(op.intent.item.is_none() && op.intent.parent.as_ref()!=Some(result))?;
                // Only a live Stream receipt checked against the prior ID snapshot
                // can coincide with a matching name published by an early feed.
                let live_create=actual.phase=="sending" && matches!(op.intent.action.as_str(),"stream-create"|"stream-mkdir");
                check_creation_claims(c,op,result,live_create)?;
                verified(!c.prepare("SELECT 1 FROM synced_items WHERE account_id=?1 AND (item_id=?2 OR selection_id=?2)
                    UNION ALL SELECT 1 FROM stream_names WHERE account_id=?1 AND folder_id=?2
                    UNION ALL SELECT 1 FROM conflicts WHERE account_id=?1 AND item_id=?2
                    UNION ALL SELECT 1 FROM operations WHERE account_id=?1 AND operation_id!=?3
                      AND (item_id=?2 OR replacement_id=?2 OR result_id=?2 OR parent_id=?2 OR drive_id=?2)")?
                    .exists(params![account.as_str(),result.as_str(),op.id])?)?;
            }
            let mut original_path=None;
            if !mappings.is_empty(){
                let original=c.query_row("SELECT * FROM synced_items WHERE account_id=?1 AND item_id=?2",params![account.as_str(),result.as_str()],super::row_to_item).optional()?;
                if op.intent.action=="create" && let Some(inode)=op.intent.local_source(){
                verified(original.is_none() && matches!(mappings,[Mapping::Save(item)] if item.local_inode==inode && item.path==op.intent.path && item.remote_md5==op.intent.digest))?;
            }else{
                verified(original.as_ref().map(|s|s.revision()).unwrap_or_default()==op.intent.revision)?;
            }
                if op.intent.action=="mkdir-local"{
                    verified(original.as_ref().is_none_or(|previous|previous.kind==super::SyncedKind::Folder))?;
                }
                original_path=original.map(|previous|previous.path);
            }
            if op.intent.action=="mkdir-local" {
                verified(matches!(mappings,[Mapping::Save(row)] if row.id==*result && row.path==op.intent.path
                    && row.kind==super::SyncedKind::Folder && row.local_inode!=0 && op.intent.parent.as_ref()==Some(&row.selection)))?;
            }
            if op.intent.action=="trash" {
                let members=trash_members(c,&op.intent)?;
                allow_operation(c,&op.intent)?;
                let holds=unresolved_rows(c,account)?;
                verified(!holds.iter().any(|h|h.item.as_ref().is_some_and(|id|members.contains(id))))?;
                verified(members.len()==mappings.len() && members.iter().zip(mappings)
                    .all(|(id,mapping)|matches!(mapping, Mapping::Remove(actual) if actual==id)))?;
            }
            for mapping in mappings{
                match mapping {
                    Mapping::Save(item)=>{
                        verified(&item.id==result || (matches!(op.intent.action.as_str(),"move"|"move-local") &&
                          item.path.starts_with(&op.intent.path) && c.prepare("SELECT 1 FROM synced_items WHERE account_id=?1 AND item_id=?2 AND selection_id=?3")?
                            .exists(params![account.as_str(),item.id.as_str(),item.selection.as_str()])?))?;
                        if matches!(op.intent.action.as_str(),"move"|"move-local") {
                            let prior=c.query_row("SELECT * FROM synced_items WHERE account_id=?1 AND item_id=?2",params![account.as_str(),item.id.as_str()],super::row_to_item)?;
                            verified(prior.kind==item.kind && (&item.id==result || prior.selection==item.selection))?;
                            if prior.path!=item.path {
                                // A move changes the prompt's coordinate, never its decision.
                                c.execute("UPDATE conflicts SET path=?5,revision=?6 WHERE account_id=?1 AND item_id=?2 AND path=?3
                                    AND revision=?4 AND decision IS NULL AND reason IN ('deletion-unconfirmed','cannot-delete')",
                                    params![account.as_str(),item.id.as_str(),prior.path.to_str(),prior.revision(),item.path.to_str(),item.revision()])?;
                            }
                        }
                        store_item(c,account,item)?
                    },
                    Mapping::Remove(id)=>{
                        verified(op.intent.action=="trash" || (id==result && op.intent.action=="remove-local"))?;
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
            if let Some(prior)=original_path && mappings.iter().any(|entry|{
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
                retire_prompt(c,account,result,&prior,&op.intent.revision)?;
            }
            if matches!(op.intent.action.as_str(),"download"|"update"){
                c.execute("UPDATE conflicts SET decision='applied' WHERE account_id=?1 AND item_id=?2 AND path=?3 AND reason='review' AND decision IN ('both','local','drive')",params![account.as_str(),result.as_str(),op.intent.path.to_str()])?;
            }
            c.execute("UPDATE conflicts SET decision='verified' WHERE account_id=?1 AND item_id=?2 AND path=?3 AND reason='unknown-outcome' AND revision=?4 AND decision IS NULL",
                params![account.as_str(),result.as_str(),op.intent.path.to_str(),op.intent.revision])?;
            verified(c.execute("UPDATE operations SET phase='confirmed',result_id=?2 WHERE operation_id=?1",params![op.id,result.as_str()])?==1)
        })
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
    fn throttled_preflight_is_retryable_without_recording_a_send() {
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
    fn deadlines_survive_restart_and_uncertain_rounds_cannot_write() {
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
    for malformed in [
        "mirror-source",
        "mirror-source/2/1/2/3/old",
        "mirror-source/1/0/0/4/revision",
        "mirror-source/1/3/4",
        "mirror-source/1/3/4/2/",
        "mirror-source/1/3/04/2/r",
    ] {
        assert!(decode("update", malformed.into()).is_err());
    }
    assert_eq!(
        decode("update", "legacy".into()).unwrap(),
        ("legacy".into(), None)
    );
    let (prior, source) = decode("update", "mirror-source/1/5/6/0/old/path".into()).unwrap();
    assert_eq!(prior, "old/path");
    assert_eq!(source.unwrap().inode, 6);
}
