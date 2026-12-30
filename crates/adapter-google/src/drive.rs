use std::time::SystemTime;

use oauth2::reqwest::{Method, StatusCode, header};
use revolution_drive_application::ports::{
    AccessToken, ChangedItems, Changes, DriveAccountInfo, DriveService, FileReader, FileWriter,
    ItemChange, PortError, UploadTarget,
};
use revolution_drive_domain::{
    Account, AccountId, Capabilities, Drive, DriveItem, DriveItemId, DriveKind, Email, ItemKind,
    StorageQuota, TrashedItem,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use url::Url;

type TransferReply = Result<oauth2::reqwest::Response, oauth2::reqwest::Error>;
type Transfer = std::pin::Pin<Box<dyn Future<Output = Result<TransferReply, PortError>> + Send>>;

/// The first poll hands the request to the transport. A confirmed reply
/// already available at cancellation wins, so callers can retain evidence.
/// Dropping a pending request never proves a remote failure.
async fn while_running<T>(
    work: impl Future<Output = T>,
    stop: impl Fn() -> bool,
) -> Result<T, PortError> {
    tokio::select! {
        biased;
        reply = work => Ok(reply),
        () = async {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                if stop() {break;}
            }
        } => Err(PortError::isolation()),
    }
}

const API: &str = "https://www.googleapis.com/drive/v3";
const UPLOAD_API: &str = "https://www.googleapis.com/upload/drive/v3";
/// Resumable uploads send content in pieces; Drive wants multiples of 256 KiB.
const UPLOAD_CHUNK: usize = 32 * 256 * 1024;
const ABOUT_FIELDS: &str = "user(displayName,emailAddress,permissionId),storageQuota(limit,usage)";
const FILE_FIELDS: &str = "id,name,trashed,mimeType,size,md5Checksum,modifiedTime,parents,webViewLink,\
     capabilities(canDownload,canEdit,canTrash,canRemoveMyDriveParent,canAddChildren)";
const PROOF_FIELDS: &str = "id,name,trashed,mimeType,size,md5Checksum,sha256Checksum,modifiedTime,parents,webViewLink,driveId,version,lastModifyingUser(me),appProperties,capabilities(canEdit,canDownload,canTrash,canRemoveMyDriveParent)";
const ATTEMPT: &str = "rdUpdateAttempt";
const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
const SHORTCUT_MIME: &str = "application/vnd.google-apps.shortcut";
/// Docs, Sheets, Slides, Forms, Drawings…: no downloadable content.
const GOOGLE_APPS_MIME_PREFIX: &str = "application/vnd.google-apps.";

#[derive(Debug, PartialEq, Eq)]
enum TrashReceipt {
    Acknowledged,
    StatusOnly,
}

// The session transport is private. Production constructs the callbacks
// only after checking the provider URL and resolving the durable claim.
struct SessionChecks<V, I, P> {
    validate: V,
    interrupted: I,
    probe: P,
}

type Pause = (std::time::Instant, u64);
type AccountPauses = std::sync::Arc<std::sync::Mutex<std::collections::BTreeMap<AccountId, Pause>>>;
fn remaining((at, delay): Pause) -> u64 {
    delay.saturating_sub(at.elapsed().as_secs())
}

/// Google Drive API v3 client.
#[derive(Clone)]
pub struct GoogleDrive {
    limits: Option<std::sync::Arc<dyn revolution_drive_application::ports::RequestLimits>>,
    project_pause: std::sync::Arc<std::sync::Mutex<Option<Pause>>>,
    account_pauses: AccountPauses,
    journal: Option<std::sync::Arc<dyn revolution_drive_application::ports::Journal>>,
    http: oauth2::reqwest::Client,
}

impl GoogleDrive {
    pub fn new(http: oauth2::reqwest::Client) -> Self {
        Self {
            http,
            limits: None,
            journal: None,
            project_pause: Default::default(),
            account_pauses: Default::default(),
        }
    }
    pub fn with_limits(
        mut self,
        limits: impl revolution_drive_application::ports::RequestLimits + 'static,
    ) -> Self {
        self.limits = Some(std::sync::Arc::new(limits));
        self
    }
    pub fn with_journal(
        mut self,
        journal: std::sync::Arc<dyn revolution_drive_application::ports::Journal>,
    ) -> Self {
        self.journal = Some(journal);
        self
    }
    fn local_policy(&self, owner: Option<&AccountId>) -> Result<(), PortError> {
        let global = self
            .project_pause
            .lock()
            .map_err(|_| PortError::isolation())?
            .map_or(0, remaining);
        let mut pauses = self
            .account_pauses
            .lock()
            .map_err(|_| PortError::isolation())?;
        pauses.retain(|_, wait| remaining(*wait) > 0);
        let account = owner
            .and_then(|id| pauses.get(id))
            .copied()
            .map_or(0, remaining);
        let delay = global.max(account);
        if delay > 0 {
            return Err(PortError::cooldown(delay));
        }
        Ok(())
    }
    fn check_dispatch(&self, token: &AccessToken) -> Result<(), PortError> {
        self.local_policy(token.owner())?;
        if let (Some(limits), Some(owner)) = (&self.limits, token.owner()) {
            limits.check(owner)?;
        }
        if let (Some(journal), Some(owner)) = (&self.journal, token.owner()) {
            journal.check_request(owner)?;
        }
        if let Some(journal) = &self.journal {
            journal.check()?
        }
        Ok(())
    }

    async fn limited(
        &self,
        owner: Option<&AccountId>,
        response: oauth2::reqwest::Response,
        opening: bool,
    ) -> Result<(PortError, bool), PortError> {
        let status = response.status();
        let retry = response.headers().contains_key(header::RETRY_AFTER);
        let (error, project) = self.receive(provider_failure(response, opening)).await?;
        let failure = error.upload_failure();
        if !failure.permanent
            && (status == StatusCode::FORBIDDEN
                || status == StatusCode::TOO_MANY_REQUESTS
                || status.is_server_error()
                || retry)
        {
            // Gate all local transports before attempting durable publication.
            // A second reply cannot shorten a provider deadline.
            let delay = failure.delay.max(5);
            let wait = (std::time::Instant::now(), delay);
            if project {
                let mut pause = self
                    .project_pause
                    .lock()
                    .map_err(|_| PortError::isolation())?;
                if pause.is_none_or(|old| remaining(old) <= delay) {
                    *pause = Some(wait);
                }
            } else if let Some(id) = owner {
                let mut pauses = self
                    .account_pauses
                    .lock()
                    .map_err(|_| PortError::isolation())?;
                if pauses.get(id).is_none_or(|old| remaining(*old) <= delay) {
                    pauses.insert(id.clone(), wait);
                }
            }
            if let Some(id) = owner {
                let saved = self
                    .journal
                    .as_ref()
                    .map(|j| j.throttle(id, failure.delay, project))
                    .transpose();
                let restored = self
                    .limits
                    .as_ref()
                    .map(|l| l.delay(id, failure.delay, project))
                    .transpose();
                // Do not continue a session on a failed publication. Preserve
                // the original scope and deadline for the caller's budget.
                if saved.is_err() || restored.is_err() {
                    return Err(if project {
                        error.project_limited()
                    } else {
                        error
                    });
                }
            }
        }
        Ok((error, project))
    }
    async fn response(
        &self,
        token: &AccessToken,
        response: oauth2::reqwest::Response,
        opening: bool,
    ) -> Result<oauth2::reqwest::Response, PortError> {
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED {
            token.reject();
            return Err(PortError::revoked());
        }
        if status.is_success() {
            token.accepted();
            return Ok(response);
        }
        let (error, project) = self.limited(token.owner(), response, opening).await?;
        Err(if project {
            error.project_limited()
        } else {
            error
        })
    }
    async fn patch_base(
        &self,
        token: &AccessToken,
        prior: &DriveItem,
        proof: Option<&revolution_drive_application::ports::PatchProof>,
    ) -> Result<(), PortError> {
        let proof = proof.ok_or_else(PortError::isolation)?;
        let active = self
            .journal
            .as_ref()
            .ok_or_else(PortError::isolation)?
            .sending(&prior.id)?;
        if active.patch.as_ref() != Some(proof)
            || (active.intent.action == "update" && !token.has_mirror_route(&proof.route))
        {
            return Err(PortError::isolation());
        }
        let root = revolution_drive_application::ports::creation_route(
            self,
            token,
            prior.parents.first().ok_or_else(PortError::isolation)?,
            &proof.route,
        )
        .await?;
        if root.root != proof.root {
            return Err(PortError::isolation());
        }
        let (current, base) = self.recovery_item(token, &prior.id, &root).await?;
        if base != Some(proof.base) || current != *prior {
            return Err(PortError::isolation());
        }
        Ok(())
    }
    async fn validate_creation(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        parent: &DriveItemId,
        name: &str,
    ) -> Result<(), PortError> {
        let journal = self.journal.as_ref().ok_or_else(PortError::isolation)?;
        let active = journal.sending(id)?;
        if active.planned.as_ref() != Some(id)
            || active.intent.parent.as_ref() != Some(parent)
            || active.intent.provider_name.as_deref() != Some(name)
        {
            return Err(PortError::isolation());
        }
        let root = revolution_drive_application::ports::receipt_route(
            self,
            token,
            parent,
            &active.intent.route,
        )
        .await?;
        if (matches!(active.intent.action.as_str(), "mkdir" | "create")
            && !token.has_mirror_route(&active.intent.route))
            || root.root.as_str() != active.intent.drive
        {
            return Err(PortError::isolation());
        }
        if journal.sending(id)? != active {
            return Err(PortError::isolation());
        }
        Ok(())
    }
    async fn writable_parent(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
    ) -> Result<DriveItem, PortError> {
        let file: LiveFile = self
            .get(
                token,
                endpoint(&["files", parent.as_str()]),
                &[("fields", FILE_FIELDS), ("supportsAllDrives", "true")],
            )
            .await?;
        let allowed = file
            .file
            .capabilities
            .as_ref()
            .and_then(|c| c.can_add_children);
        let item = file.observed(token, Some(parent))?;
        if item.kind != ItemKind::Folder {
            return Err(PortError::isolation());
        }
        if allowed != Some(true) {
            return Err(PortError::new(
                revolution_drive_application::ports::UploadFailure {
                    permanent: allowed == Some(false),
                    rejected: true,
                    before_send: true,
                    delay: 0,
                },
            ));
        }
        Ok(item)
    }

    fn create_metadata(
        planned: Option<&DriveItemId>,
        parent: &DriveItemId,
        name: &str,
        modified: &str,
    ) -> Result<serde_json::Value, PortError> {
        let id = planned
            .filter(|id| revolution_drive_application::ports::valid_id(id))
            .ok_or_else(PortError::isolation)?;
        Ok(
            serde_json::json!({"id":id.as_str(),"name":name,"parents":[parent.as_str()],"modifiedTime":modified}),
        )
    }
    /// Hand off the request under a short installation grant. A delayed
    /// response does not retain the grant. Dropping the future requests
    /// cancellation without claiming the server discarded accepted bytes.
    fn launch(&self, request: oauth2::reqwest::RequestBuilder) -> Transfer {
        // The transport owns its cancellation signal and request. It
        // cannot retain borrowed planner or worker state across a poll.
        let journal = self.journal.clone();
        Box::pin(async move {
            let Some(journal) = journal else {
                return Ok(request.send().await);
            };
            let mut first = true;
            let mut future = std::pin::pin!(async move { request.send().await });
            let reply = std::future::poll_fn(|cx| {
                let _grant = if std::mem::take(&mut first) {
                    Some(journal.begin_effect()?)
                } else {
                    None
                };
                future.as_mut().poll(cx).map(Ok)
            });
            while_running(reply, || journal.stop_transfer()).await?
        })
    }

    async fn receive<T>(&self, work: impl Future<Output = T>) -> Result<T, PortError> {
        match &self.journal {
            Some(j) => while_running(work, || j.stop_transfer()).await,
            None => Ok(work.await),
        }
    }

    async fn start_session(
        &self,
        token: &AccessToken,
        method: Method,
        url: Url,
        metadata: serde_json::Value,
        size: u64,
    ) -> Result<String, PortError> {
        let query = [
            ("uploadType", "resumable"),
            ("fields", PROOF_FIELDS),
            ("supportsAllDrives", "true"),
        ];
        let response = self
            .launch(
                self.http
                    .request(method, url)
                    .query(&query)
                    .bearer_auth(token.secret())
                    .header(header::CONTENT_TYPE, "application/json; charset=UTF-8")
                    .header("X-Upload-Content-Length", size)
                    .body(
                        serde_json::to_vec(&metadata)
                            .map_err(|_| PortError::new("drive.request_failed"))?,
                    ),
            )
            .await?
            .map_err(|_| PortError::new("drive.request_failed"))?;
        let response = self.response(token, response, true).await?;
        let session = response
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| PortError::new("upload session without location"))?
            .to_owned();
        Ok(session)
    }
    async fn generate_at(
        &self,
        token: &AccessToken,
        count: usize,
        url: Url,
    ) -> Result<Vec<DriveItemId>, PortError> {
        if !(1..=100).contains(&count) {
            return Err(PortError::isolation());
        }
        token.check().await?;
        self.check_dispatch(token)?;
        let mut response = self
            .launch(
                self.http
                    .get(url)
                    .query(&[
                        ("space", "drive"),
                        ("type", "files"),
                        ("count", &count.to_string()),
                    ])
                    .bearer_auth(token.secret()),
            )
            .await?
            .map_err(|_| PortError::new("drive.request_failed"))?;
        let status = response.status();
        if !status.is_success() {
            if status == StatusCode::UNAUTHORIZED {
                token.reject();
                return Err(PortError::revoked());
            }
            let (error, project) = self
                .limited(token.owner(), response, true)
                .await
                .unwrap_or_else(|e| {
                    let project = e.is_project_limit();
                    (e, project)
                });
            let error = error.before_upload();
            return Err(if project {
                error.project_limited()
            } else {
                error
            });
        }
        #[derive(Deserialize)]
        struct Generated {
            kind: String,
            space: String,
            ids: Vec<String>,
        }
        let body = self
            .receive(bounded_body(&mut response, 128 * 1024))
            .await??;
        let result: Generated =
            serde_json::from_slice(&body).map_err(|_| PortError::new("drive.invalid_ids"))?;
        let ids = result
            .ids
            .into_iter()
            .map(DriveItemId::new)
            .collect::<Vec<_>>();
        if result.kind != "drive#generatedIds"
            || result.space != "drive"
            || ids.len() != count
            || ids
                .iter()
                .any(|id| !revolution_drive_application::ports::valid_id(id))
            || ids.iter().collect::<std::collections::HashSet<_>>().len() != count
        {
            return Err(PortError::new("drive.invalid_ids"));
        }
        token.check().await?;
        token.accepted();
        Ok(ids)
    }

    async fn personal_root(&self, token: &AccessToken) -> Result<Drive, PortError> {
        let root: LiveFile = self
            .get(
                token,
                endpoint(&["files", "root"]),
                &[("fields", FILE_FIELDS)],
            )
            .await?;
        let root = root.observed(token, None)?;
        if root.kind != ItemKind::Folder || root.id.as_str().is_empty() || !root.parents.is_empty()
        {
            return Err(PortError::new("drive.identity_mismatch"));
        }
        Ok(Drive {
            root: root.id,
            kind: DriveKind::MyDrive,
        })
    }
    async fn item_at(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        url: Url,
    ) -> Result<DriveItem, PortError> {
        let file: LiveFile = self
            .get(
                token,
                url,
                &[("fields", FILE_FIELDS), ("supportsAllDrives", "true")],
            )
            .await?;
        file.observed(token, Some(id))
    }

    async fn children_at(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
        url: Url,
    ) -> Result<Vec<DriveItem>, PortError> {
        let q = format!(
            "'{}' in parents and trashed = false",
            escape_query(folder.as_str())
        );
        let fields = format!("nextPageToken,incompleteSearch,files({FILE_FIELDS})");
        let files = self
            .get_all(
                token,
                url,
                &[
                    ("q", &q),
                    ("fields", &fields),
                    ("pageSize", "1000"),
                    ("corpora", "allDrives"),
                    ("includeItemsFromAllDrives", "true"),
                    ("supportsAllDrives", "true"),
                ],
                |page: FileList| (page.files, page.next_page_token),
            )
            .await?;
        files.into_iter().map(LiveFile::active).collect()
    }

    async fn trash_at(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        url: Url,
    ) -> Result<TrashReceipt, PortError> {
        if id.as_str().is_empty() {
            return Err(PortError::new("drive.identity_mismatch"));
        }
        let query = [("fields", "id,trashed"), ("supportsAllDrives", "true")];
        let before: TrashState = self.get(token, url.clone(), &query).await?;
        if before.id != id.as_str() {
            return Err(PortError::new("drive.identity_mismatch"));
        }
        if before.trashed {
            return Ok(TrashReceipt::StatusOnly);
        }
        let result = self
            .send::<TrashState>(
                token,
                Method::PATCH,
                url.clone(),
                &query,
                &serde_json::json!({"trashed":true}),
            )
            .await;
        // An interrupted response may hide a successful mutation. Never replay here.
        let (after, receipt) = match result {
            Ok(state) => (state, TrashReceipt::Acknowledged),
            Err(_) => (
                self.get(token, url, &query).await?,
                TrashReceipt::StatusOnly,
            ),
        };
        if !after.confirmed(id) {
            return Err(PortError::new("drive.trash_unconfirmed"));
        }
        Ok(receipt)
    }

    async fn get<T: DeserializeOwned>(
        &self,
        token: &AccessToken,
        url: Url,
        query: &[(&str, &str)],
    ) -> Result<T, PortError> {
        token.check().await?;
        self.check_dispatch(token)?;
        let response = self
            .launch(self.http.get(url).query(query).bearer_auth(token.secret()))
            .await?
            .map_err(|_| PortError::new("drive.request_failed"))?;
        let response = self.response(token, response, false).await?;
        let body = self
            .receive(response.bytes())
            .await?
            .map_err(|_| PortError::new("drive.request_failed"))?;
        serde_json::from_slice(&body).map_err(|_| PortError::new("drive.request_failed"))
    }

    /// Sends a JSON request and parses the JSON response.
    async fn send<T: DeserializeOwned>(
        &self,
        token: &AccessToken,
        method: Method,
        url: Url,
        query: &[(&str, &str)],
        body: &serde_json::Value,
    ) -> Result<T, PortError> {
        self.send_checked(token, method, url, query, body, &|| Ok(()))
            .await
    }
    async fn send_checked<T: DeserializeOwned>(
        &self,
        token: &AccessToken,
        method: Method,
        url: Url,
        query: &[(&str, &str)],
        body: &serde_json::Value,
        guard: &(dyn Fn() -> Result<(), PortError> + Sync),
    ) -> Result<T, PortError> {
        let preflight = |e: PortError| {
            if method == Method::PATCH {
                e.before_mutation()
            } else {
                e
            }
        };
        token.check().await.map_err(preflight)?;
        self.check_dispatch(token).map_err(preflight)?;
        guard().map_err(|e| {
            if method == Method::PATCH {
                e.before_mutation()
            } else {
                e.before_upload()
            }
        })?;
        let response = self
            .launch(
                self.http
                    .request(method, url)
                    .query(query)
                    .bearer_auth(token.secret())
                    .header(header::CONTENT_TYPE, "application/json; charset=UTF-8")
                    .body(
                        serde_json::to_vec(body)
                            .map_err(|_| PortError::new("drive.request_failed"))?,
                    ),
            )
            .await?
            .map_err(|_| PortError::new("drive.request_failed"))?;
        let response = self.response(token, response, false).await?;
        let bytes = self
            .receive(response.bytes())
            .await?
            .map_err(|_| PortError::new("drive.request_failed"))?;
        serde_json::from_slice(&bytes).map_err(|_| PortError::new("drive.request_failed"))
    }

    /// Sends the content of a resumable upload session, piece by piece.
    async fn status_at(
        &self,
        session: &str,
        size: u64,
    ) -> Result<oauth2::reqwest::Response, PortError> {
        self.launch(
            self.http
                .put(session)
                .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                .header(header::CONTENT_LENGTH, 0),
        )
        .await?
        .map_err(|_| PortError::new("drive.request_failed"))
    }

    async fn send_content<R: FileReader>(
        &self,
        token: &AccessToken,
        session: &str,
        target: UploadTarget<'_>,
        size: u64,
        content: &mut R,
    ) -> Result<LiveFile, PortError> {
        let location = Url::parse(session).map_err(|_| PortError::new("drive.invalid_session"))?;
        if location.scheme() != "https"
            || location.host_str() != Some("www.googleapis.com")
            || location.port().is_some()
            || !location.username().is_empty()
            || location.password().is_some()
            || !location.path().starts_with("/upload/drive/v3/")
        {
            return Err(PortError::new("drive.invalid_session"));
        }
        let id = match target {
            UploadTarget::Existing(prior, _) => &prior.id,
            UploadTarget::New { planned, .. } => planned.ok_or_else(PortError::isolation)?,
        };
        let journal = self.journal.as_ref().ok_or_else(PortError::isolation)?;
        let op = journal.sending(id)?;
        let proof = content.patch_proof().cloned();
        let checks = SessionChecks {
            validate: || async {
                if let UploadTarget::New { parent, name, .. } = target {
                    self.validate_creation(token, id, parent, name).await?
                }
                if let UploadTarget::Existing(prior, None) = target {
                    target.check_existing(&self.item(token, &prior.id).await?)?
                }
                if let UploadTarget::Existing(prior, _) = target {
                    self.patch_base(token, prior, proof.as_ref()).await?;
                }
                target.check_reviewed(self, token).await?;
                token.check().await?;
                self.check_dispatch(token)?;
                if journal.sending(id)? != op {
                    return Err(PortError::isolation());
                }

                Ok(())
            },
            interrupted: |minimum| journal.interrupted(&op, minimum),
            probe: || journal.probe_session(&op),
        };
        self.transfer_chunks(token, session, size, content, checks)
            .await
    }

    async fn transfer_chunks<R, V, I, P, F>(
        &self,
        token: &AccessToken,
        session: &str,
        size: u64,
        content: &mut R,
        checks: SessionChecks<V, I, P>,
    ) -> Result<LiveFile, PortError>
    where
        R: FileReader,
        V: Fn() -> F + Send + Sync,
        F: std::future::Future<Output = Result<(), PortError>> + Send,
        I: Fn(u64) -> Result<u64, PortError> + Send + Sync,
        P: Fn() -> Result<(), PortError> + Send + Sync,
    {
        let mut status = false;
        use sha2::{Digest, Sha256};
        let mut checksum = Sha256::new();
        let mut buf = vec![0; UPLOAD_CHUNK];
        let mut sent: u64 = 0;
        let mut pending = 0;
        loop {
            let mut read: usize = std::mem::take(&mut pending);
            if !status {
                // A 308 may split a nonfinal chunk at any byte. Retain the
                // suffix and fill the rest from the source, also on short
                // reads. Only newly read bytes contribute to the checksum.
                // A status probe must refer to the prior request alone.
                let remaining = size.checked_sub(sent).ok_or_else(PortError::isolation)?;
                while read < buf.len() && ((read as u64) < remaining || size == 0) {
                    let tail = &mut buf[read..];
                    let n = content.read(tail).await?;
                    if n == 0 {
                        if remaining == 0 {
                            break;
                        }
                        return Err(PortError::new("file shrank during upload"));
                    }
                    let bytes = tail.get(..n).ok_or_else(PortError::isolation)?;
                    read += n;
                    if read as u64 > remaining {
                        return Err(PortError::isolation());
                    }
                    checksum.update(bytes);
                }
            }
            let range = match read {
                0 if sent == size => format!("bytes */{size}"),
                0 => return Err(PortError::new("file shrank during upload")),
                n => format!("bytes {sent}-{}/{size}", sent + n as u64 - 1),
            };
            // The session may already have accepted some bytes. A
            // rejected continuation must retain its uncertain outcome.
            (checks.validate)().await?;
            content.check_source()?;
            let probing = status;
            let response = if probing {
                // A failed probe exits to ordinary read-only object verification.
                (checks.probe)()?;
                token.check().await?;
                self.check_dispatch(token)?;
                content.check_source()?;
                status = false;
                self.status_at(session, size).await?
            } else {
                let result = self
                    .launch(
                        self.http
                            .put(session)
                            .header(header::CONTENT_RANGE, range)
                            .header(header::CONTENT_LENGTH, read)
                            .body(buf[..read].to_vec()),
                    )
                    .await?;
                match result {
                    Ok(reply) => reply,
                    Err(_) => {
                        let wait = (checks.interrupted)(0)?;
                        self.receive(tokio::time::sleep(std::time::Duration::from_secs(wait)))
                            .await?;
                        status = true;
                        pending = read;
                        continue;
                    }
                }
            };
            if !probing && response.status().is_server_error() {
                // Content may have reached Drive even on a server error.
                // Apply the shared policy before recording a status round.
                // A failed probe itself falls back to object verification.
                let (error, _) = self.limited(token.owner(), response, false).await?;
                let failure = error.upload_failure();
                if failure.permanent {
                    return Err(error);
                }
                let wait = (checks.interrupted)(failure.delay).map_err(|_| error)?;
                self.receive(tokio::time::sleep(std::time::Duration::from_secs(wait)))
                    .await?;
                status = true;
                pending = read;
                continue;
            }
            if response.status() == StatusCode::NOT_FOUND {
                // An expired session says nothing about the object.
                return Err(self.receive(provider_failure(response, false)).await?.0);
            }
            let end = sent + read as u64;
            if response.status() == StatusCode::PERMANENT_REDIRECT {
                let offset = acknowledged(response.headers(), sent, end)?;
                if offset >= size || read == 0 {
                    return Err(PortError::isolation());
                }
                if offset == sent && !probing {
                    let wait = (checks.interrupted)(0)?;
                    self.receive(tokio::time::sleep(std::time::Duration::from_secs(wait)))
                        .await?;
                    status = true;
                }
                pending = (end - offset) as usize;
                buf.copy_within(read - pending..read, 0);
                sent = offset;
                continue;
            }
            sent = end;
            if response.status().is_success()
                && !matches!(response.status(), StatusCode::OK | StatusCode::CREATED)
            {
                return Err(PortError::isolation());
            }
            let response = self.response(token, response, false).await?;
            if sent != size {
                return Err(PortError::isolation());
            }
            let mut response = response;
            let bytes = self
                .receive(bounded_body(&mut response, 128 * 1024))
                .await??;
            let receipt: LiveFile = serde_json::from_slice(&bytes)
                .map_err(|_| PortError::new("drive.request_failed"))?;
            if receipt
                .file
                .sha256_checksum
                .as_ref()
                .is_some_and(|v| *v != format!("{:x}", checksum.finalize()))
            {
                return Err(PortError::isolation());
            }
            content.check_source()?;
            return Ok(receipt);
        }
    }

    /// Follows `nextPageToken` until every page of a list request is fetched.
    async fn get_all<T, P>(
        &self,
        token: &AccessToken,
        url: Url,
        query: &[(&str, &str)],
        mut items: impl FnMut(P) -> (Vec<T>, Option<String>),
    ) -> Result<Vec<T>, PortError>
    where
        P: DeserializeOwned,
    {
        let mut all = Vec::new();
        let mut page_token: Option<String> = None;
        let mut seen = std::collections::HashSet::new();
        loop {
            let mut page_query = query.to_vec();
            if let Some(page) = &page_token {
                page_query.push(("pageToken", page));
            }
            let (batch, next) = items(self.get(token, url.clone(), &page_query).await?);
            all.extend(batch);
            match next {
                Some(next) if !next.is_empty() && seen.insert(next.clone()) => {
                    page_token = Some(next)
                }
                Some(_) => return Err(PortError::new("drive.request_failed")),
                None => return Ok(all),
            }
        }
    }
}

/// Turns an error response into a `PortError` without provider-controlled data.
fn backoff(value: &str, now: i64) -> Option<u64> {
    if let Ok(seconds) = value.trim().parse::<u64>() {
        return Some(seconds);
    }
    let date = value.trim().strip_suffix(" GMT")?;
    let time =
        jiff::Timestamp::strptime("%a, %d %b %Y %H:%M:%S %z", format!("{date} +0000")).ok()?;
    Some(time.as_second().saturating_sub(now).max(0) as u64)
}

fn acknowledged(headers: &header::HeaderMap, start: u64, end: u64) -> Result<u64, PortError> {
    let mut ranges = headers.get_all(header::RANGE).iter();
    let next = match ranges.next() {
        None => 0,
        Some(value) => value
            .to_str()
            .ok()
            .and_then(|s| s.strip_prefix("bytes=0-"))
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<u64>().ok())
            .and_then(|n| n.checked_add(1))
            .ok_or_else(PortError::isolation)?,
    };
    if ranges.next().is_some() || !(start..=end).contains(&next) {
        return Err(PortError::isolation());
    }
    Ok(next)
}

async fn bounded_body(
    response: &mut oauth2::reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, PortError> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| PortError::new("drive.request_failed"))?
    {
        if chunk.len() > limit - body.len() {
            return Err(PortError::new("drive.request_failed"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn provider_failure(
    mut response: oauth2::reqwest::Response,
    opening: bool,
) -> (PortError, bool) {
    let status = response.status();
    let mut project = false;
    let mut code = status;
    if matches!(
        status,
        StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS
    ) && let Ok(body) = bounded_body(&mut response, 16 * 1024).await
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body)
        && let Some(errors) = value.pointer("/error/errors").and_then(|v| v.as_array())
        && !errors.is_empty()
        && errors.iter().all(|e| {
            matches!(
                e["reason"].as_str(),
                Some("rateLimitExceeded" | "userRateLimitExceeded")
            )
        })
    {
        project = errors.iter().any(|e| e["reason"] == "rateLimitExceeded");
        code = StatusCode::TOO_MANY_REQUESTS;
    }
    (request_failure(code, response.headers(), opening), project)
}

fn request_failure(status: StatusCode, headers: &header::HeaderMap, opening: bool) -> PortError {
    let delay = headers.get(header::RETRY_AFTER).map_or(Some(0), |header| {
        header
            .to_str()
            .ok()
            .and_then(|value| backoff(value, jiff::Timestamp::now().as_second()))
    });
    // Only a refused session opening proves that no content was dispatched.
    let rejected = opening
        && status.is_client_error()
        && !matches!(status, StatusCode::REQUEST_TIMEOUT | StatusCode::CONFLICT);
    PortError::new(revolution_drive_application::ports::UploadFailure {
        before_send: false,
        rejected,
        permanent: delay.is_none()
            || (status.is_client_error()
                && !matches!(
                    status,
                    StatusCode::TOO_MANY_REQUESTS
                        | StatusCode::REQUEST_TIMEOUT
                        | StatusCode::CONFLICT
                        | StatusCode::NOT_FOUND
                )),
        delay: delay.unwrap_or(0),
    })
}

fn upload_endpoint(segments: &[&str]) -> Url {
    let mut url = Url::parse(UPLOAD_API).expect("valid URL");
    url.path_segments_mut().expect("base URL").extend(segments);
    url
}

#[cfg(test)]
tokio::task_local! { static LOCAL_DRIVE: u16; }

fn endpoint(segments: &[&str]) -> Url {
    let mut url = Url::parse(API).expect("valid URL");
    #[cfg(test)]
    if let Ok(port) = LOCAL_DRIVE.try_with(|port| *port) {
        url = Url::parse(&format!("http://127.0.0.1:{port}/drive/v3")).unwrap();
    }
    // Path segments are percent-encoded, so ids cannot alter the path.
    url.path_segments_mut().expect("base URL").extend(segments);
    url
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct About {
    user: User,
    storage_quota: Quota,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct User {
    display_name: Option<String>,
    email_address: String,
    /// Stable user id, unlike the email.
    permission_id: String,
}

/// The API encodes int64 values as strings.
#[derive(Deserialize)]
struct Quota {
    /// Absent when storage is unlimited.
    limit: Option<String>,
    usage: Option<String>,
}

/// Only ordinary reads and successful mutation receipts use this shape.
/// Trash and change-feed entries have distinct membership semantics.
#[derive(Deserialize)]
struct LiveFile {
    trashed: bool,
    #[serde(flatten)]
    file: File,
}
impl LiveFile {
    fn matches_sha256(&self, expected: &str) -> bool {
        expected.len() == 64
            && expected.bytes().all(|b| b.is_ascii_hexdigit())
            && self
                .file
                .sha256_checksum
                .as_ref()
                .is_none_or(|v| v.eq_ignore_ascii_case(expected))
    }
    fn proves_patch(&self, proof: &revolution_drive_application::ports::PatchProof) -> bool {
        self.file
            .app_properties
            .as_ref()
            .and_then(|props| props.get(ATTEMPT))
            == Some(&proof.marker)
            && self.file.last_modifying_user.as_ref().and_then(|v| v.me) == Some(true)
            && proof.base.checked_add(1).is_some_and(|expected| {
                self.file
                    .version
                    .as_deref()
                    .and_then(|v| v.parse::<u64>().ok())
                    == Some(expected)
            })
    }
    fn checked_receipt(self, id: &DriveItemId, root: &Drive) -> Result<DriveItem, PortError> {
        let (item, _) = self.recovery(id, root)?;
        if !item.capabilities.edit {
            return Err(PortError::isolation());
        }
        Ok(item)
    }

    fn in_drive(&self, root: &Drive) -> bool {
        let expected = match root.kind {
            DriveKind::MyDrive => None,
            DriveKind::Shared { .. } => Some(root.root.as_str()),
        };
        self.file.drive_id.as_deref() == expected
    }
    fn recovery(
        self,
        id: &DriveItemId,
        root: &Drive,
    ) -> Result<(DriveItem, Option<u64>), PortError> {
        let version = self
            .file
            .version
            .as_ref()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0);
        if !self.in_drive(root)
            || version.is_none()
            || self.file.modified_time.is_none()
            || self.file.capabilities.is_none()
        {
            return Err(PortError::new("drive.identity_mismatch"));
        }
        let download = self.file.capabilities.as_ref().and_then(|c| c.can_download);
        let item = self.matching(id)?;
        if matches!(item.kind, ItemKind::File { .. }) && download != Some(true) {
            return Err(PortError::new("drive.request_failed"));
        }
        Ok((item, version))
    }

    // Inspect positive Trash evidence before checksums, versions or
    // attribution can short-circuit a recovery GET. Never apply this to a
    // mutation reply, which may have an uncertain outcome.
    fn check_read(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        root: Option<&Drive>,
    ) -> Result<(), PortError> {
        if self.file.id != id.as_str() || root.is_some_and(|drive| !self.in_drive(drive)) {
            return Err(PortError::new("drive.identity_mismatch"));
        }
        if self.trashed {
            token.check_trashed_item(&self.file.id)?;
        }
        Ok(())
    }
    // Only metadata GETs bind observations to a planned route. A
    // mutation receipt or an unrelated ID cannot establish this change.
    fn observed(
        self,
        token: &AccessToken,
        expected: Option<&DriveItemId>,
    ) -> Result<DriveItem, PortError> {
        if let Some(id) = expected {
            self.check_read(token, id, None)?;
        } else if self.trashed && self.file.mime_type == FOLDER_MIME && self.file.parents.is_empty()
        {
            token.check_trashed_item(&self.file.id)?;
        }
        let item = self.active()?;
        token.check_mirror_item(&item)?;
        Ok(item)
    }

    fn active(self) -> Result<DriveItem, PortError> {
        if self.trashed || self.file.id.is_empty() {
            return Err(PortError::new("drive.identity_mismatch"));
        }
        file_to_item(self.file)
    }
    fn matching(self, id: &DriveItemId) -> Result<DriveItem, PortError> {
        if self.file.id != id.as_str() {
            return Err(PortError::new("drive.identity_mismatch"));
        }
        self.active()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    drive_id: Option<String>,
    version: Option<String>,
    id: String,
    name: String,
    mime_type: String,
    size: Option<String>,
    md5_checksum: Option<String>,
    sha256_checksum: Option<String>,
    app_properties: Option<std::collections::BTreeMap<String, String>>,
    last_modifying_user: Option<Author>,
    modified_time: Option<String>,
    #[serde(default)]
    parents: Vec<String>,
    web_view_link: Option<String>,
    capabilities: Option<FileCapabilities>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Author {
    me: Option<bool>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileCapabilities {
    can_download: Option<bool>,
    can_edit: Option<bool>,
    can_add_children: Option<bool>,
    can_trash: Option<bool>,
    can_remove_my_drive_parent: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrashedFile {
    trashed: bool,
    #[serde(flatten)]
    file: File,
    trashed_time: Option<String>,
    /// False for items trashed only because their folder was.
    explicitly_trashed: Option<bool>,
}

// Do not return any prefix if Drive reports an incomplete search on any page.
// This is a successful HTTP response, even if a whole drive was omitted.
fn require_complete_search<'de, D: serde::Deserializer<'de>>(input: D) -> Result<(), D::Error> {
    if bool::deserialize(input)? {
        return Err(serde::de::Error::custom("drive.request_failed"));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrashList {
    #[serde(
        default,
        rename = "incompleteSearch",
        deserialize_with = "require_complete_search"
    )]
    _complete: (),
    next_page_token: Option<String>,
    #[serde(default)]
    files: Vec<TrashedFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileList {
    #[serde(
        default,
        rename = "incompleteSearch",
        deserialize_with = "require_complete_search"
    )]
    _complete: (),
    next_page_token: Option<String>,
    #[serde(default)]
    files: Vec<LiveFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveList {
    next_page_token: Option<String>,
    #[serde(default)]
    drives: Vec<SharedDrive>,
}

#[derive(Deserialize)]
struct SharedDrive {
    id: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartPageToken {
    start_page_token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangeList {
    next_page_token: Option<String>,
    new_start_page_token: Option<String>,
    #[serde(default)]
    changes: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemChangeList {
    next_page_token: Option<String>,
    new_start_page_token: Option<String>,
    #[serde(default)]
    changes: Vec<Change>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Change {
    /// `file` or `drive` (a shared drive changed).
    change_type: Option<String>,
    file_id: Option<String>,
    /// No longer accessible (deleted, or access lost).
    #[serde(default)]
    removed: bool,
    file: Option<ChangedFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangedFile {
    #[serde(flatten)]
    file: File,
    trashed: bool,
    /// Trashed itself, not along with a folder it is in.
    explicitly_trashed: Option<bool>,
}

#[derive(Deserialize)]
struct TrashState {
    id: String,
    trashed: bool,
}

impl TrashState {
    fn confirmed(&self, id: &DriveItemId) -> bool {
        self.id == id.as_str() && self.trashed
    }
}

impl DriveService for GoogleDrive {
    fn journal(&self) -> Option<&dyn revolution_drive_application::ports::Journal> {
        self.journal.as_deref()
    }
    async fn account_info(&self, token: &AccessToken) -> Result<DriveAccountInfo, PortError> {
        let about: About = self
            .get(token, endpoint(&["about"]), &[("fields", ABOUT_FIELDS)])
            .await?;
        about_to_info(about)
    }

    async fn drive_root(&self, token: &AccessToken, id: &DriveItemId) -> Result<Drive, PortError> {
        let my = self.personal_root(token).await?;
        if my.root == *id {
            return Ok(my);
        }
        if id.as_str().is_empty() {
            return Err(PortError::isolation());
        }
        let shared: SharedDrive = self
            .get(
                token,
                endpoint(&["drives", id.as_str()]),
                &[("fields", "id,name")],
            )
            .await?;
        if shared.id != id.as_str() || shared.name.is_empty() {
            return Err(PortError::isolation());
        }
        token.check_mirror_folder(id, &shared.name)?;
        Ok(Drive {
            root: id.clone(),
            kind: DriveKind::Shared { name: shared.name },
        })
    }

    async fn drives(&self, token: &AccessToken) -> Result<Vec<Drive>, PortError> {
        let mut drives = vec![self.personal_root(token).await?];
        let shared = self
            .get_all(
                token,
                endpoint(&["drives"]),
                &[
                    ("pageSize", "100"),
                    ("fields", "nextPageToken,drives(id,name)"),
                ],
                |page: DriveList| (page.drives, page.next_page_token),
            )
            .await?;
        drives.extend(shared.into_iter().map(|d| Drive {
            root: DriveItemId::new(d.id),
            kind: DriveKind::Shared { name: d.name },
        }));
        Ok(drives)
    }

    async fn children(
        &self,
        token: &AccessToken,
        folder: &DriveItemId,
    ) -> Result<Vec<DriveItem>, PortError> {
        self.children_at(token, folder, endpoint(&["files"])).await
    }

    async fn check_add_children(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
    ) -> Result<(), PortError> {
        self.writable_parent(token, parent).await.map(|_| ())
    }
    async fn creation_parent(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
    ) -> Result<DriveItem, PortError> {
        self.writable_parent(token, parent).await
    }
    async fn item(&self, token: &AccessToken, id: &DriveItemId) -> Result<DriveItem, PortError> {
        self.item_at(token, id, endpoint(&["files", id.as_str()]))
            .await
    }

    async fn verified_patch(
        &self,
        token: &AccessToken,
        proof: &revolution_drive_application::ports::PatchProof,
        item: &DriveItem,
        sha256: &str,
    ) -> Result<bool, PortError> {
        let [parent] = item.parents.as_slice() else {
            return Ok(false);
        };
        let root =
            revolution_drive_application::ports::creation_route(self, token, parent, &proof.route)
                .await?;
        if root.root != proof.root {
            return Ok(false);
        }
        let file: LiveFile = self
            .get(
                token,
                endpoint(&["files", item.id.as_str()]),
                &[("fields", PROOF_FIELDS), ("supportsAllDrives", "true")],
            )
            .await?;
        file.check_read(token, &item.id, Some(&root))?;
        Ok(file.matches_sha256(sha256)
            && file.proves_patch(proof)
            && file.checked_receipt(&item.id, &root)? == *item)
    }
    async fn recovery_binary(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        root: &Drive,
        sha256: &str,
    ) -> Result<(DriveItem, Option<u64>), PortError> {
        let file: LiveFile = self
            .get(
                token,
                endpoint(&["files", id.as_str()]),
                &[("fields", PROOF_FIELDS), ("supportsAllDrives", "true")],
            )
            .await?;
        file.check_read(token, id, Some(root))?;
        if !file.matches_sha256(sha256) {
            return Err(PortError::isolation());
        }
        file.recovery(id, root)
    }
    async fn recovery_item(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        root: &Drive,
    ) -> Result<(DriveItem, Option<u64>), PortError> {
        let fields = format!("{FILE_FIELDS},driveId,version");
        let file: LiveFile = self
            .get(
                token,
                endpoint(&["files", id.as_str()]),
                &[("fields", &fields), ("supportsAllDrives", "true")],
            )
            .await?;
        file.check_read(token, id, Some(root))?;
        file.recovery(id, root)
    }

    async fn changes_since(
        &self,
        token: &AccessToken,
        cursor: Option<&str>,
    ) -> Result<Changes, PortError> {
        let all_drives = [("supportsAllDrives", "true")];
        let Some(cursor) = cursor else {
            let start: StartPageToken = self
                .get(token, endpoint(&["changes", "startPageToken"]), &all_drives)
                .await?;
            if start.start_page_token.trim().is_empty() {
                return Err(PortError::new("drive.request_failed"));
            }
            return Ok(Changes {
                any: true,
                cursor: start.start_page_token,
            });
        };
        if cursor.trim().is_empty() {
            return Err(PortError::new("drive.request_failed"));
        }
        let mut page = cursor.to_owned();
        let mut seen = std::collections::HashSet::from([page.clone()]);
        let mut any = false;
        loop {
            let list: ChangeList = self
                .get(
                    token,
                    endpoint(&["changes"]),
                    &[
                        ("pageToken", page.as_str()),
                        ("pageSize", "1000"),
                        ("supportsAllDrives", "true"),
                        ("includeItemsFromAllDrives", "true"),
                        // Whether anything changed is all we need for now.
                        ("fields", "nextPageToken,newStartPageToken,changes(fileId)"),
                    ],
                )
                .await?;
            any |= !list.changes.is_empty();
            match feed_position(&mut seen, list.next_page_token, list.new_start_page_token)? {
                Position::More(next) => page = next,
                Position::End(cursor) => return Ok(Changes { any, cursor }),
            }
        }
    }

    async fn changed_items(
        &self,
        token: &AccessToken,
        cursor: &str,
    ) -> Result<ChangedItems, PortError> {
        let fields = format!(
            "nextPageToken,newStartPageToken,\
             changes(changeType,fileId,removed,file({FILE_FIELDS},explicitlyTrashed))"
        );
        if cursor.trim().is_empty() {
            return Err(PortError::new("drive.request_failed"));
        }
        let mut page = cursor.to_owned();
        let mut seen = std::collections::HashSet::from([page.clone()]);
        let mut all = ChangedItems {
            changes: Vec::new(),
            drives_changed: false,
            cursor: String::new(),
        };
        loop {
            let list: ItemChangeList = self
                .get(
                    token,
                    endpoint(&["changes"]),
                    &[
                        ("pageToken", page.as_str()),
                        ("pageSize", "1000"),
                        ("supportsAllDrives", "true"),
                        ("includeItemsFromAllDrives", "true"),
                        ("fields", &fields),
                    ],
                )
                .await?;
            let (changes, drives_changed) = changes_to_items(list.changes)?;
            all.changes.extend(changes);
            all.drives_changed |= drives_changed;
            match feed_position(&mut seen, list.next_page_token, list.new_start_page_token)? {
                Position::More(next) => page = next,
                Position::End(cursor) => {
                    all.cursor = cursor;
                    return Ok(all);
                }
            }
        }
    }

    async fn items_in(
        &self,
        token: &AccessToken,
        drive: &Drive,
    ) -> Result<Vec<DriveItem>, PortError> {
        let fields = format!("nextPageToken,incompleteSearch,files({FILE_FIELDS})");
        let mut query = vec![
            ("q", "trashed = false"),
            ("fields", fields.as_str()),
            ("pageSize", "1000"),
            ("supportsAllDrives", "true"),
        ];
        match drive.kind {
            // My Drive, and what others shared with the user.
            DriveKind::MyDrive => query.push(("corpora", "user")),
            DriveKind::Shared { .. } => query.extend([
                ("corpora", "drive"),
                ("driveId", drive.root.as_str()),
                ("includeItemsFromAllDrives", "true"),
            ]),
        }
        let files = self
            .get_all(token, endpoint(&["files"]), &query, |page: FileList| {
                (page.files, page.next_page_token)
            })
            .await?;
        files.into_iter().map(LiveFile::active).collect()
    }

    async fn generate_ids(
        &self,
        token: &AccessToken,
        count: usize,
    ) -> Result<Vec<DriveItemId>, PortError> {
        self.generate_at(token, count, endpoint(&["files", "generateIds"]))
            .await
    }

    async fn create_reserved_folder(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
        name: &str,
        planned: Option<&DriveItemId>,
        guard: &(dyn Fn() -> Result<(), PortError> + Sync),
    ) -> Result<DriveItem, PortError> {
        let id = planned
            .filter(|id| revolution_drive_application::ports::valid_id(id))
            .ok_or_else(PortError::isolation)?;
        self.validate_creation(token, id, parent, name)
            .await
            .map_err(PortError::before_upload)?;
        let body = serde_json::json!({ "id":id.as_str(),"name": name, "mimeType": FOLDER_MIME, "parents": [parent.as_str()] });
        let query = [("fields", PROOF_FIELDS), ("supportsAllDrives", "true")];
        let file: LiveFile = self
            .send_checked(
                token,
                Method::POST,
                endpoint(&["files"]),
                &query,
                &body,
                guard,
            )
            .await?;
        let active = self
            .journal
            .as_ref()
            .ok_or_else(PortError::isolation)?
            .sending(id)?;
        let root = revolution_drive_application::ports::creation_route(
            self,
            token,
            parent,
            &active.intent.route,
        )
        .await
        .map_err(PortError::after_dispatch)?;
        if active.intent.drive != root.root.as_str() {
            return Err(PortError::isolation());
        }
        file.checked_receipt(id, &root)
    }

    async fn upload<R: FileReader>(
        &self,
        token: &AccessToken,
        target: UploadTarget<'_>,
        size: u64,
        modified: SystemTime,
        content: &mut R,
    ) -> Result<DriveItem, PortError> {
        let attempted = content.patch_proof().cloned();
        async {
            let parent = match target {
                UploadTarget::New {
                    parent,
                    planned,
                    name,
                    ..
                } => {
                    self.validate_creation(
                        token,
                        planned.ok_or_else(PortError::isolation)?,
                        parent,
                        name,
                    )
                    .await?;
                    parent
                }
                UploadTarget::Existing(prior, _) => {
                    let [parent] = prior.parents.as_slice() else {
                        return Err(PortError::new("drive.identity_mismatch"));
                    };
                    parent
                }
            };
            // A new upload already validated the parent's live capability,
            // type and ancestry together. Never discard newer route evidence.
            if parent.as_str().is_empty()
                || (matches!(target, UploadTarget::Existing(..))
                    && self.item(token, parent).await?.kind != ItemKind::Folder)
            {
                return Err(PortError::new("drive.identity_mismatch"));
            }
            if let UploadTarget::Existing(prior, None) = target {
                target.check_existing(&self.item(token, &prior.id).await?)?;
            }
            if let UploadTarget::Existing(prior, _) = target {
                self.patch_base(token, prior, attempted.as_ref()).await?;
            }
            target.check_reviewed(self, token).await?;
            Ok::<_, PortError>(())
        }
        .await
        .map_err(PortError::before_upload)?;
        let modified = humantime::format_rfc3339_millis(modified).to_string();
        let (method, url, metadata) = match target {
            UploadTarget::New {
                parent,
                name,
                planned,
                ..
            } => (
                Method::POST,
                upload_endpoint(&["files"]),
                Self::create_metadata(planned, parent, name, &modified)?,
            ),
            UploadTarget::Existing(prior, _) => (
                Method::PATCH,
                upload_endpoint(&["files", prior.id.as_str()]),
                {
                    let proof = content.patch_proof().ok_or_else(PortError::isolation)?;
                    let op = self
                        .journal
                        .as_ref()
                        .ok_or_else(PortError::isolation)?
                        .sending(&prior.id)?;
                    if op.patch.as_ref() != Some(proof) || proof.attempt != op.attempts {
                        return Err(PortError::isolation());
                    }
                    serde_json::json!({"modifiedTime":modified,"appProperties":{(ATTEMPT):proof.marker}})
                },
            ),
        };
        token.check().await.map_err(PortError::before_upload)?;
        self.check_dispatch(token)
            .map_err(PortError::before_upload)?;
        content.check_source().map_err(PortError::before_upload)?;
        let session = self
            .start_session(token, method, url, metadata, size)
            .await?;
        let receipt = self
            .send_content(token, &session, target, size, content)
            .await
            .map_err(PortError::after_dispatch)?;
        let (id, parent) = match target {
            UploadTarget::Existing(prior, _) => {
                let proof = content.patch_proof().ok_or_else(PortError::isolation)?;
                if !receipt.proves_patch(proof) {
                    return Err(PortError::isolation());
                }
                (
                    &prior.id,
                    prior.parents.first().ok_or_else(PortError::isolation)?,
                )
            }
            UploadTarget::New {
                planned, parent, ..
            } => (planned.ok_or_else(PortError::isolation)?, parent),
        };
        let op = self
            .journal
            .as_ref()
            .ok_or_else(PortError::isolation)?
            .sending(id)?;
        let root = revolution_drive_application::ports::creation_route(
            self,
            token,
            parent,
            op.patch.as_ref().map_or(&op.intent.route, |p| &p.route),
        )
        .await
        .map_err(PortError::after_dispatch)?;
        if op
            .patch
            .as_ref()
            .map_or(op.intent.drive.as_str(), |p| p.root.as_str())
            != root.root.as_str()
        {
            return Err(PortError::isolation());
        }
        receipt.checked_receipt(id, &root)
    }

    async fn move_item(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        from: &DriveItemId,
        to: &DriveItemId,
        name: &str,
    ) -> Result<DriveItem, PortError> {
        self.move_checked(token, id, from, to, name, &|| Ok(()))
            .await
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
        let mut query = vec![("fields", FILE_FIELDS), ("supportsAllDrives", "true")];
        if from != to {
            query.extend([
                ("addParents", to.as_str()),
                ("removeParents", from.as_str()),
            ]);
        }
        let body = serde_json::json!({ "name": name });
        let file: LiveFile = self
            .send_checked(
                token,
                Method::PATCH,
                endpoint(&["files", id.as_str()]),
                &query,
                &body,
                guard,
            )
            .await?;
        file.matching(id)
    }

    async fn trash_checked(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        guard: &(dyn Fn() -> Result<(), PortError> + Sync),
    ) -> Result<(), PortError> {
        // verified_trash has already checked the complete current revision
        // and membership. An ambiguous PATCH stays in ID reconciliation.
        let after: TrashState = self
            .send_checked(
                token,
                Method::PATCH,
                endpoint(&["files", id.as_str()]),
                &[("fields", "id,trashed"), ("supportsAllDrives", "true")],
                &serde_json::json!({"trashed":true}),
                guard,
            )
            .await?;
        if !after.confirmed(id) {
            return Err(PortError::new("drive.trash_unconfirmed"));
        }
        Ok(())
    }

    async fn trash(&self, token: &AccessToken, id: &DriveItemId) -> Result<(), PortError> {
        match self
            .trash_at(token, id, endpoint(&["files", id.as_str()]))
            .await?
        {
            TrashReceipt::Acknowledged => Ok(()),
            // Let journal reconciliation verify the revision, name and parent.
            TrashReceipt::StatusOnly => Err(PortError::new("drive.trash_unconfirmed")),
        }
    }

    async fn download_range(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        offset: u64,
        len: u64,
    ) -> Result<Vec<u8>, PortError> {
        if len == 0 {
            return Ok(Vec::new());
        }
        token.check().await?;
        self.check_dispatch(token)?;
        let response = self
            .launch(
                self.http
                    .get(endpoint(&["files", id.as_str()]))
                    .query(&[("alt", "media"), ("supportsAllDrives", "true")])
                    .bearer_auth(token.secret())
                    .header(
                        header::RANGE,
                        format!("bytes={offset}-{}", offset + len - 1),
                    ),
            )
            .await?
            .map_err(|_| PortError::new("drive.request_failed"))?;
        if response.status() == StatusCode::RANGE_NOT_SATISFIABLE {
            return Ok(Vec::new()); // Starts past the end.
        }
        let ranged = response.status() == StatusCode::PARTIAL_CONTENT;
        let response = self.response(token, response, false).await?;
        let bytes = self
            .receive(response.bytes())
            .await?
            .map_err(|_| PortError::new("drive.request_failed"))?;
        if ranged {
            return Ok(bytes.to_vec());
        }
        // The whole file came back: cut out the range.
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(bytes.len());
        let end = start
            .saturating_add(usize::try_from(len).unwrap_or(usize::MAX))
            .min(bytes.len());
        Ok(bytes[start..end].to_vec())
    }

    async fn trashed_items(&self, token: &AccessToken) -> Result<Vec<TrashedItem>, PortError> {
        let fields = format!(
            "nextPageToken,incompleteSearch,files({FILE_FIELDS},trashedTime,explicitlyTrashed)"
        );
        let files = self
            .get_all(
                token,
                endpoint(&["files"]),
                &[
                    ("q", "trashed = true"),
                    // trashedTime only exists for shared drive items; recency
                    // is the closest order Drive offers for the rest.
                    ("orderBy", "recency desc"),
                    ("fields", &fields),
                    ("pageSize", "1000"),
                    ("corpora", "allDrives"),
                    ("includeItemsFromAllDrives", "true"),
                    ("supportsAllDrives", "true"),
                ],
                |page: TrashList| (page.files, page.next_page_token),
            )
            .await?;
        trashed_to_items(files)
    }

    async fn restore(&self, token: &AccessToken, id: &DriveItemId) -> Result<DriveItem, PortError> {
        let body = serde_json::json!({ "trashed": false });
        let query = [("fields", FILE_FIELDS), ("supportsAllDrives", "true")];
        let file: LiveFile = self
            .send(
                token,
                Method::PATCH,
                endpoint(&["files", id.as_str()]),
                &query,
                &body,
            )
            .await?;
        let verified: TrashState = self
            .get(
                token,
                endpoint(&["files", id.as_str()]),
                &[("fields", "id,trashed"), ("supportsAllDrives", "true")],
            )
            .await?;
        if verified.id != id.as_str() || verified.trashed {
            return Err(PortError::new("drive.identity_mismatch"));
        }
        file.matching(id)
    }

    async fn download<W: FileWriter>(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        out: &mut W,
    ) -> Result<(), PortError> {
        token.check().await?;
        self.check_dispatch(token)?;
        let response = self
            .launch(
                self.http
                    .get(endpoint(&["files", id.as_str()]))
                    .query(&[("alt", "media"), ("supportsAllDrives", "true")])
                    .bearer_auth(token.secret()),
            )
            .await?
            .map_err(|_| PortError::new("drive.request_failed"))?;
        let mut response = self.response(token, response, false).await?;
        while let Some(chunk) = self
            .receive(response.chunk())
            .await?
            .map_err(|_| PortError::new("drive.request_failed"))?
        {
            if self.journal.as_ref().is_some_and(|j| j.stop_transfer()) {
                return Err(PortError::isolation());
            }
            out.write(&chunk).await?;
        }
        Ok(())
    }
}

/// Escapes a value inside single quotes in a Drive search query.
fn escape_query(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

fn about_to_info(about: About) -> Result<DriveAccountInfo, PortError> {
    Ok(DriveAccountInfo {
        account: Account {
            id: AccountId::new(about.user.permission_id),
            email: Email::parse(&about.user.email_address)
                .map_err(|_| PortError::new("drive.invalid_identity"))?,
            display_name: about.user.display_name.filter(|name| !name.is_empty()),
        },
        quota: StorageQuota {
            usage: number(about.storage_quota.usage)?.unwrap_or(0),
            limit: number(about.storage_quota.limit)?,
        },
    })
}

fn number(value: Option<String>) -> Result<Option<u64>, PortError> {
    value
        .map(|v| v.parse::<u64>().map_err(PortError::new))
        .transpose()
}

enum Position {
    More(String),
    End(String),
}

fn feed_position(
    seen: &mut std::collections::HashSet<String>,
    next: Option<String>,
    end: Option<String>,
) -> Result<Position, PortError> {
    match (next, end) {
        (Some(page), None) if !page.trim().is_empty() && seen.insert(page.clone()) => {
            Ok(Position::More(page))
        }
        (None, Some(cursor)) if !cursor.trim().is_empty() => Ok(Position::End(cursor)),
        _ => Err(PortError::new("drive.request_failed")),
    }
}

/// Changes as items, and whether a shared drive changed. Trashed items count
/// as removed.
fn changes_to_items(changes: Vec<Change>) -> Result<(Vec<ItemChange>, bool), PortError> {
    let mut items = Vec::new();
    let mut drives_changed = false;
    for change in changes {
        if change.change_type.as_deref() == Some("drive") {
            drives_changed = true;
            continue;
        }
        let id = change
            .file_id
            .filter(|id| !id.is_empty())
            .ok_or_else(|| PortError::new("drive.identity_mismatch"))?;
        if change
            .file
            .as_ref()
            .is_some_and(|entry| entry.file.id != id)
            || (!change.removed && change.file.is_none())
        {
            return Err(PortError::new("drive.identity_mismatch"));
        }
        // Trashing a folder reports everything in it as trashed too. Those
        // stay, under the folder that left: restoring the folder brings them
        // back at once, rather than an empty folder until they are reported
        // again.
        let in_trashed_folder = |f: &ChangedFile| f.explicitly_trashed == Some(false);
        items.push(match change.file {
            Some(file) if !change.removed && (!file.trashed || in_trashed_folder(&file)) => {
                ItemChange::Changed(file_to_item(file.file)?)
            }
            _ => ItemChange::Removed(DriveItemId::new(id)),
        });
    }
    Ok((items, drives_changed))
}

fn trashed_to_items(files: Vec<TrashedFile>) -> Result<Vec<TrashedItem>, PortError> {
    // All pages have been collected. Check identity before filtering children
    // whose parent was trashed, including contradictory explicit flags.
    let mut ids = std::collections::HashSet::new();
    if files
        .iter()
        .any(|entry| !entry.trashed || entry.file.id.is_empty() || !ids.insert(&entry.file.id))
    {
        return Err(PortError::new("drive.trash_unconfirmed"));
    }
    files
        .into_iter()
        .filter(|f| f.explicitly_trashed != Some(false))
        .map(|f| {
            if f.explicitly_trashed != Some(true) {
                return Err(PortError::new("drive.trash_unconfirmed"));
            }
            let trashed_at = f
                .trashed_time
                .as_deref()
                .map(humantime::parse_rfc3339)
                .transpose()
                .map_err(PortError::new)?;
            Ok(TrashedItem {
                item: file_to_item(f.file)?,
                trashed_at,
            })
        })
        .collect()
}

fn file_to_item(file: File) -> Result<DriveItem, PortError> {
    let caps = file.capabilities.as_ref();
    let can =
        |get: fn(&FileCapabilities) -> Option<bool>, default| caps.and_then(get).unwrap_or(default);
    let can_download = can(|c| c.can_download, true);
    let capabilities = Capabilities {
        edit: can(|c| c.can_edit, false),
        trash: can(|c| c.can_trash, false),
        remove_from_my_drive: can(|c| c.can_remove_my_drive_parent, false),
    };
    let kind = match file.mime_type.as_str() {
        FOLDER_MIME => ItemKind::Folder,
        SHORTCUT_MIME => ItemKind::Shortcut,
        mime if mime.starts_with(GOOGLE_APPS_MIME_PREFIX) => match file.web_view_link {
            Some(url) => ItemKind::GoogleDoc { url },
            None => ItemKind::NotDownloadable,
        },
        _ if !can_download => ItemKind::NotDownloadable,
        _ => ItemKind::File {
            size: number(file.size)?.ok_or_else(|| PortError::new("drive.missing_size"))?,
            md5: file.md5_checksum.filter(|value| !value.is_empty()),
        },
    };
    let modified = match file.modified_time {
        Some(time) => humantime::parse_rfc3339(&time).map_err(PortError::new)?,
        None => SystemTime::UNIX_EPOCH,
    };
    Ok(DriveItem {
        id: DriveItemId::new(file.id),
        name: file.name,
        kind,
        modified,
        parents: file.parents.into_iter().map(DriveItemId::new).collect(),
        capabilities,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn parses_about_response() {
        let about = serde_json::from_str(
            r#"{"user":{"displayName":"Ana Souza","emailAddress":"Ana@Example.com","permissionId":"0123"},
                 "storageQuota":{"limit":"16106127360","usage":"5368709120"}}"#,
        )
        .unwrap();
        let info = about_to_info(about).unwrap();
        assert_eq!(info.account.id.as_str(), "0123");
        assert_eq!(info.account.email.as_str(), "ana@example.com");
        assert_eq!(info.account.display_name.as_deref(), Some("Ana Souza"));
        assert_eq!(
            info.quota,
            StorageQuota {
                usage: 5_368_709_120,
                limit: Some(16_106_127_360)
            }
        );
    }

    #[test]
    fn unlimited_storage_has_no_limit() {
        let about = serde_json::from_str(
            r#"{"user":{"emailAddress":"a@x.com","permissionId":"1"},"storageQuota":{"usage":"10"}}"#,
        )
        .unwrap();
        assert_eq!(about_to_info(about).unwrap().quota.limit, None);
    }

    #[test]
    fn invalid_change_pages_never_advance_the_cursor() {
        let mut seen = std::collections::HashSet::from(["old".to_owned()]);
        for (next, end) in [
            (Some("old"), None),
            (Some(""), None),
            (None, Some("  ")),
            (Some("next"), Some("new")),
            (None, None),
        ] {
            assert!(
                feed_position(&mut seen, next.map(str::to_owned), end.map(str::to_owned)).is_err()
            );
        }
        assert!(matches!(
            feed_position(&mut seen, None, Some("old".into())),
            Ok(Position::End(_))
        ));
        for body in [
            r#"[{"fileId":"a","removed":false}]"#,
            r#"[{"fileId":"","removed":true}]"#,
            r#"[{"fileId":"a","file":{"id":"b","name":"B","mimeType":"text/plain","size":"1","trashed":false}}]"#,
        ] {
            assert!(changes_to_items(serde_json::from_str(body).unwrap()).is_err());
        }
    }

    #[test]
    fn reads_the_change_feed_item_by_item() {
        let changes: Vec<Change> = serde_json::from_str(
            r#"[{"changeType":"file","fileId":"1","removed":false,
                 "file":{"id":"1","name":"a.txt","trashed":false,"mimeType":"text/plain","size":"3","parents":["p"]}},
                {"changeType":"file","fileId":"2","removed":false,
                 "file":{"id":"2","name":"b","mimeType":"text/plain","trashed":true}},
                {"changeType":"file","fileId":"3","removed":true},
                {"changeType":"file","fileId":"4","removed":false,
                 "file":{"id":"4","name":"c","mimeType":"text/plain","trashed":true,"explicitlyTrashed":true}},
                {"changeType":"file","fileId":"5","removed":false,
                 "file":{"id":"5","name":"in-folder.txt","mimeType":"text/plain","size":"1","parents":["2"],
                         "trashed":true,"explicitlyTrashed":false}},
                {"changeType":"drive","driveId":"d"}]"#,
        )
        .unwrap();

        let (items, drives_changed) = changes_to_items(changes).unwrap();

        assert!(drives_changed);
        assert!(matches!(&items[0], ItemChange::Changed(i) if i.name == "a.txt"));
        assert_eq!(
            items[1..4],
            [
                ItemChange::Removed(DriveItemId::new("2")),
                ItemChange::Removed(DriveItemId::new("3")),
                ItemChange::Removed(DriveItemId::new("4"))
            ]
        );
        // Trashed along with its folder: kept, for when the folder is restored.
        assert!(matches!(&items[4], ItemChange::Changed(i) if i.name == "in-folder.txt"));
        assert_eq!(items.len(), 5);
    }

    fn item(json: &str) -> DriveItem {
        file_to_item(serde_json::from_str(json).unwrap()).unwrap()
    }

    #[test]
    fn maps_mime_types_to_item_kinds() {
        let folder = item(
            r#"{"id":"f","name":"Docs","mimeType":"application/vnd.google-apps.folder","parents":["root"]}"#,
        );
        assert_eq!(folder.kind, ItemKind::Folder);
        assert_eq!(folder.parents, [DriveItemId::new("root")]);

        let file = item(
            r#"{"id":"1","name":"a.pdf","mimeType":"application/pdf","size":"42","md5Checksum":"abc",
                "modifiedTime":"2024-05-01T12:00:00.500Z"}"#,
        );
        assert_eq!(
            file.kind,
            ItemKind::File {
                size: 42,
                md5: Some("abc".into())
            }
        );
        assert_eq!(
            file.modified,
            SystemTime::UNIX_EPOCH + Duration::from_millis(1_714_564_800_500)
        );

        let doc = item(
            r#"{"id":"2","name":"Budget","mimeType":"application/vnd.google-apps.spreadsheet",
                "webViewLink":"https://docs.google.com/spreadsheets/d/2"}"#,
        );
        assert_eq!(
            doc.kind,
            ItemKind::GoogleDoc {
                url: "https://docs.google.com/spreadsheets/d/2".into()
            }
        );

        let shortcut =
            item(r#"{"id":"3","name":"s","mimeType":"application/vnd.google-apps.shortcut"}"#);
        assert_eq!(shortcut.kind, ItemKind::Shortcut);

        let locked = item(
            r#"{"id":"4","name":"x.zip","mimeType":"application/zip","capabilities":{"canDownload":false}}"#,
        );
        assert_eq!(locked.kind, ItemKind::NotDownloadable);
    }

    #[test]
    fn reads_what_the_user_may_do() {
        let root = Drive {
            root: DriveItemId::new("shared"),
            kind: DriveKind::Shared {
                name: "team".into(),
            },
        };
        let id = DriveItemId::new("item");
        let live = serde_json::json!({"trashed":false,"id":"item","name":"x","size":"42","mimeType":"text/plain","modifiedTime":"2024-01-01T00:00:00Z","driveId":"shared","version":"17","capabilities":{"canDownload":true}});
        let check = |value| {
            serde_json::from_value::<LiveFile>(value)
                .unwrap()
                .recovery(&id, &root)
        };
        assert_eq!(check(live.clone()).unwrap().1, Some(17));
        for key in ["driveId", "version", "capabilities", "modifiedTime"] {
            let mut missing = live.clone();
            missing.as_object_mut().unwrap().remove(key);
            assert!(check(missing).is_err());
        }
        let mut wrong = live.clone();
        wrong["driveId"] = "other".into();
        assert!(check(wrong).is_err());
        let mut denied = live;
        denied["capabilities"] = serde_json::json!({});
        assert!(check(denied).is_err());
        let mine = item(
            r#"{"id":"1","name":"a","mimeType":"text/plain","size":"1",
                "capabilities":{"canEdit":true,"canTrash":true,"canRemoveMyDriveParent":true}}"#,
        );
        assert_eq!(mine.capabilities, Capabilities::default());

        let theirs = item(
            r#"{"id":"2","name":"b","mimeType":"text/plain","size":"1",
                "capabilities":{"canEdit":false,"canTrash":false,"canRemoveMyDriveParent":true}}"#,
        );
        assert_eq!(
            theirs.capabilities,
            Capabilities {
                edit: false,
                trash: false,
                remove_from_my_drive: true
            }
        );
        // Unknown means no: never attempt what Drive did not allow.
        let missing: File =
            serde_json::from_str(r#"{"id":"3","name":"c","mimeType":"text/plain"}"#).unwrap();
        assert!(file_to_item(missing).is_err());
        let unknown = item(r#"{"id":"3","name":"c","mimeType":"text/plain","size":"0"}"#);
        assert!(!unknown.capabilities.trash && !unknown.capabilities.edit);
    }

    #[test]
    fn lists_only_explicitly_trashed_items() {
        let page: TrashList = serde_json::from_str(
            r#"{"files":[
                {"trashed":true,"id":"1","name":"Docs","mimeType":"application/vnd.google-apps.folder",
                 "trashedTime":"2026-10-20T10:00:00Z","explicitlyTrashed":true},
                {"trashed":true,"id":"2","name":"inside.txt","mimeType":"text/plain","explicitlyTrashed":false}]}"#,
        )
        .unwrap();
        let incomplete: TrashList = serde_json::from_str(
            r#"{"files":[{"trashed":true,"id":"3","name":"Doc","mimeType":"text/plain","size":"1"}]}"#,
        )
        .unwrap();
        assert!(trashed_to_items(incomplete.files).is_err());
        let duplicates: TrashList = serde_json::from_str(
            r#"{"files":[
        {"trashed":true,"id":"1","name":"Doc","mimeType":"text/plain","size":"1","explicitlyTrashed":true},
        {"trashed":true,"id":"1","name":"Doc","mimeType":"text/plain","size":"1","explicitlyTrashed":false}]}"#,
        )
        .unwrap();
        assert!(trashed_to_items(duplicates.files).is_err());
        let items = trashed_to_items(page.files).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].item.name, "Docs");
        assert_eq!(
            items[0].trashed_at,
            humantime::parse_rfc3339("2026-10-20T10:00:00Z").ok()
        );
    }

    #[test]
    fn ids_cannot_break_out_of_queries_or_paths() {
        assert_eq!(escape_query(r"a'b\c"), r"a\'b\\c");
        assert_eq!(
            endpoint(&["files", "../about"]).path(),
            "/drive/v3/files/..%2Fabout"
        );
    }
}

#[test]
fn trash_confirmation_requires_both_identity_and_flag() {
    let id = DriveItemId::new("file");
    for (name, trashed, expected) in [
        ("file", true, true),
        ("other", true, false),
        ("file", false, false),
    ] {
        assert_eq!(
            TrashState {
                id: name.into(),
                trashed
            }
            .confirmed(&id),
            expected
        );
    }
}

#[cfg(test)]
mod transport {
    use super::*;
    use std::time::Duration;
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
        time::timeout,
    };

    #[tokio::test]
    async fn q03_root_proof_uses_only_targeted_gets_and_rejects_a_mismatched_drive() {
        for scenario in ["personal", "shared", "mismatch", "protected"] {
            let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = socket.local_addr().unwrap().port();
            let drive = GoogleDrive::new(crate::http_client());
            let token = AccessToken::new(format!("synthetic-{}", std::process::id()));
            let target = if scenario == "personal" {
                "home"
            } else {
                "team"
            };
            let mut paths = Vec::new();
            let server = async {
                loop {
                    let (conn, _) = socket.accept().await.unwrap();
                    let mut stream = BufReader::new(conn);
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    assert!(line.starts_with("GET "));
                    let path = line
                        .split_whitespace()
                        .nth(1)
                        .unwrap()
                        .split('?')
                        .next()
                        .unwrap()
                        .to_string();
                    loop {
                        line.clear();
                        assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                        if line == "\r\n" {
                            break;
                        }
                    }
                    let data=match path.as_str(){
                        "/drive/v3/files/root"|"/drive/v3/files/home"|"/drive/v3/files/team"=>serde_json::json!({
                            "id":if path.ends_with("/root"){"home"}else{target},
                            "name":"Root","parents":[],"trashed":false,"mimeType":FOLDER_MIME,
                            "capabilities":{"canEdit":true,"canAddChildren":true}
                        }),
                        "/drive/v3/drives/team"=>serde_json::json!({
                            "id":if scenario=="mismatch"{"other"}else{"team"},
                            "name":if scenario=="protected"{"hidden.revolution-drive-part"}else{"Projects"}
                        }),
                        _=>panic!("unexpected listing or lookup"),
                    }.to_string();
                    paths.push(path);
                    stream.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{data}",data.len()).as_bytes()).await.unwrap();
                }
            };
            let id = DriveItemId::new(target);
            let client = LOCAL_DRIVE.scope(
                port,
                revolution_drive_application::ports::receipt_route(&drive, &token, &id, &[]),
            );
            let result = timeout(Duration::from_secs(8), async {
                tokio::select! { result=client=>result,_=server=>unreachable!() }
            })
            .await
            .unwrap();
            assert_eq!(result.is_ok(), matches!(scenario, "personal" | "shared"));
            let mut expected = vec![
                format!("/drive/v3/files/{target}"),
                "/drive/v3/files/root".into(),
            ];
            if target == "team" {
                expected.push("/drive/v3/drives/team".into());
            }
            assert_eq!(paths, expected);
        }
    }

    #[tokio::test]
    async fn up08_live_permission_read_cannot_move_a_create_outside_the_selection() {
        for scenario in [
            "moved",
            "read-only",
            "no-add",
            "same",
            "late",
            "parent",
            "ancestor",
            "rename",
            "ancestor-rename",
            "selection-moved",
            "trash",
            "trash-denied",
            "ancestor-trash",
            "unscoped-trash",
            "wrong-trash-id",
            "partial-rename",
            "partial-ancestor",
            "unscoped",
        ] {
            let partial = matches!(scenario, "late" | "partial-rename" | "partial-ancestor");
            let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = socket.local_addr().unwrap().port();
            let mut parent_reads = 0;
            let mut writes = 0;
            let drive = GoogleDrive::new(crate::http_client());
            let token = AccessToken::new(format!("synthetic-{}", std::process::id()));
            let server = async {
                loop {
                    let (conn, _) = socket.accept().await.unwrap();
                    let mut stream = BufReader::new(conn);
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    let path = line
                        .split_whitespace()
                        .nth(1)
                        .unwrap()
                        .split('?')
                        .next()
                        .unwrap()
                        .to_owned();
                    let method = line.split_whitespace().next().unwrap().to_owned();
                    let mut len = 0;
                    loop {
                        line.clear();
                        assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                        if line == "\r\n" {
                            break;
                        }
                        if let Some(size) = line.to_lowercase().strip_prefix("content-length:") {
                            len = size.trim().parse().unwrap();
                        }
                    }
                    stream.read_exact(&mut vec![0; len]).await.unwrap();
                    if path == "/session" {
                        assert_eq!(method, "PUT");
                        writes += 1;
                        assert_eq!(writes, 1, "content continued into a protected subtree");
                        assert_eq!(len, 6);
                        stream.get_mut().write_all(b"HTTP/1.1 308 Resume Incomplete\r\nConnection: close\r\nRange: bytes=0-2\r\nContent-Length: 0\r\n\r\n").await.unwrap();
                        continue;
                    }
                    let reply = if method != "GET" {
                        writes += 1;
                        serde_json::json!({})
                    } else if path == "/drive/v3/drives" {
                        panic!("authorization must not enumerate shared drives")
                    } else {
                        let id = path.strip_prefix("/drive/v3/files/").unwrap();
                        let mut parents = Vec::new();
                        let mut can_edit = true;
                        let mut can_add = true;
                        match id {
                            "root" => {}
                            "S" if scenario == "selection-moved" => parents.push("X"),
                            "S" | "X" => parents.push("root"),
                            "P" => {
                                parent_reads += 1;
                                let changed = parent_reads == 2;
                                parents.push(if changed && scenario == "moved" {
                                    "X"
                                } else {
                                    "S"
                                });
                                can_edit = !(changed && scenario == "read-only");
                                can_add =
                                    !(changed && matches!(scenario, "no-add" | "trash-denied"));
                            }
                            _ => panic!("unexpected route lookup"),
                        }
                        let name = match (id, scenario) {
                            ("P", "late") if parent_reads >= 3 => "hidden.revolution-drive-part",
                            ("P", "parent") if parent_reads >= 2 => "hidden.revolution-drive-part",
                            ("P", "rename" | "unscoped") if parent_reads >= 2 => "another",
                            ("S", "ancestor-rename") => "another",
                            ("P", "partial-rename") if parent_reads >= 3 => "another",
                            ("S", "partial-ancestor") if parent_reads >= 3 => "another",
                            ("S", "ancestor") => "~$reserved",
                            _ => id,
                        };
                        let trashed = (id == "P"
                            && parent_reads >= 2
                            && matches!(
                                scenario,
                                "trash" | "trash-denied" | "unscoped-trash" | "wrong-trash-id"
                            ))
                            || (id == "S" && scenario == "ancestor-trash");
                        // Even another folder on the route is the wrong reply to a GET for P.
                        let reply_id = if trashed && scenario == "wrong-trash-id" {
                            "S"
                        } else {
                            id
                        };
                        serde_json::json!({
                            "id": reply_id, "name": name, "parents": parents, "trashed": trashed,
                            "mimeType": FOLDER_MIME,
                            "capabilities": {"canEdit": can_edit, "canAddChildren": can_add}
                        })
                    };
                    let reply = reply.to_string();
                    stream.get_mut().write_all(format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{reply}",reply.len()).as_bytes()).await.unwrap();
                }
            };
            let client = LOCAL_DRIVE.scope(port, async {
                let p = DriveItemId::new("P");
                let selection = DriveItemId::new("S");
                let first = drive.item(&token, &p).await.unwrap();
                assert_eq!(first.parents, std::slice::from_ref(&selection));
                let route = [p.clone(), selection];
                let unscoped = matches!(scenario, "unscoped" | "unscoped-trash");
                let token = if unscoped {
                    token.clone()
                } else {
                    token.with_mirror_route(vec![
                        first.clone(),
                        DriveItem {
                            id: route[1].clone(),
                            name: "S".into(),
                            parents: vec![DriveItemId::new("root")],
                            ..first.clone()
                        },
                    ])
                };
                assert_eq!(token.has_mirror_route(&route), !unscoped);
                assert!(!token.has_mirror_route(&route[1..]));
                if partial {
                    struct Body;
                    impl FileReader for Body {
                        async fn read(&mut self, out: &mut [u8]) -> Result<usize, PortError> {
                            out[..6].copy_from_slice(b"abcdef");
                            Ok(6)
                        }
                    }
                    let checks = SessionChecks {
                        validate: || async {
                            revolution_drive_application::ports::receipt_route(
                                &drive, &token, &p, &route,
                            )
                            .await
                            .map(|_| ())
                        },
                        interrupted: |_| panic!("unexpected interruption"),
                        probe: || panic!("unexpected probe"),
                    };
                    return drive
                        .transfer_chunks(
                            &token,
                            &format!("http://127.0.0.1:{port}/session"),
                            6,
                            &mut Body,
                            checks,
                        )
                        .await
                        .map(|_| ());
                }
                let root =
                    revolution_drive_application::ports::receipt_route(&drive, &token, &p, &route)
                        .await?;
                assert_eq!(root.root.as_str(), "root");
                drive
                    .send::<serde_json::Value>(
                        &token,
                        Method::POST,
                        endpoint(&["files"]),
                        &[],
                        &serde_json::json!({}),
                    )
                    .await?;
                Ok::<_, PortError>(())
            });
            let result = timeout(Duration::from_secs(8), async {
                tokio::select! { result=client=>result, _=server=>unreachable!() }
            })
            .await
            .unwrap();
            assert_eq!(
                result.is_ok(),
                matches!(scenario, "same" | "unscoped"),
                "{scenario}"
            );
            assert_eq!(
                writes,
                usize::from(partial || matches!(scenario, "same" | "unscoped")),
                "{scenario}"
            );
            if scenario.contains("trash") {
                assert_eq!(
                    result.as_ref().is_err_and(|e| e.is_route_changed()),
                    matches!(scenario, "trash" | "trash-denied" | "ancestor-trash"),
                    "{scenario}"
                );
            }
            assert_eq!(parent_reads, 2 + usize::from(partial), "{scenario}");
        }
    }

    #[test]
    fn up04_and_up17_contradictory_sha256_overrides_matching_length_and_md5() {
        let mut reply = serde_json::json!({"id":"item","name":"file","mimeType":"text/plain","trashed":false,"size":"4","md5Checksum":"abc","sha256Checksum":"a".repeat(64)});
        let accepted = |v: &serde_json::Value| {
            serde_json::from_value::<LiveFile>(v.clone())
                .unwrap()
                .matches_sha256(&"a".repeat(64))
        };
        assert!(accepted(&reply));
        reply["sha256Checksum"] = "b".repeat(64).into();
        assert!(!accepted(&reply));
        reply["sha256Checksum"] = "invalid".into();
        assert!(!accepted(&reply));
        reply.as_object_mut().unwrap().remove("sha256Checksum");
        assert!(accepted(&reply));
    }

    #[test]
    fn up17_marker_alone_or_identical_bytes_do_not_prove_an_update() {
        let proof = revolution_drive_application::ports::PatchProof {
            route: Vec::new(),
            marker: "test".into(),
            attempt: 1,
            base: 9,
            root: DriveItemId::new("root"),
        };
        let mut value = serde_json::json!({"id":"item","name":"file","mimeType":"text/plain","trashed":false,"md5Checksum":"abc","appProperties":{"rdUpdateAttempt":"test"},"lastModifyingUser":{"me":true},"version":"10"});
        let matches = |v: &serde_json::Value| {
            serde_json::from_value::<LiveFile>(v.clone())
                .unwrap()
                .proves_patch(&proof)
        };
        assert!(matches(&value));
        for key in ["appProperties", "lastModifyingUser", "version"] {
            let mut other = value.clone();
            other.as_object_mut().unwrap().remove(key);
            assert!(!matches(&other));
        }
        value["version"] = "11".into();
        assert!(!matches(&value));
        value["version"] = "10".into();
        value["lastModifyingUser"]["me"] = false.into();
        assert!(!matches(&value));
        value["lastModifyingUser"]["me"] = true.into();
        value["appProperties"][ATTEMPT] = "other".into();
        assert!(!matches(&value));
    }

    #[test]
    fn up03_offsets_never_skip_or_roll_back_bytes() {
        let mut h = header::HeaderMap::new();
        assert_eq!(acknowledged(&h, 0, 9).unwrap(), 0);
        assert!(acknowledged(&h, 1, 9).is_err());
        for v in [
            "bytes=1-7",
            "bytes=0-9",
            "bytes=0-18446744073709551615",
            "bytes=0-2,4-5",
            "bytes=0-0",
        ] {
            h.insert(header::RANGE, header::HeaderValue::from_static(v));
            assert!(acknowledged(&h, 3, 9).is_err());
        }
        h.insert(header::RANGE, header::HeaderValue::from_static("bytes=0-6"));
        assert_eq!(acknowledged(&h, 3, 9).unwrap(), 7);
        h.append(header::RANGE, header::HeaderValue::from_static("bytes=0-6"));
        assert!(acknowledged(&h, 3, 9).is_err());
    }

    #[tokio::test]
    async fn mass_cancels_stalled_response_body_without_losing_a_ready_reply() {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/bytes", socket.local_addr().unwrap());
        let client = crate::http_client();
        let server = async move {
            let (conn, _) = socket.accept().await.unwrap();
            let mut conn = BufReader::new(conn);
            let mut line = String::new();
            conn.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("GET /bytes "));
            while line != "\r\n" {
                line.clear();
                assert!(conn.read_line(&mut line).await.unwrap() > 0);
            }
            conn.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 9\r\n\r\nx")
                .await
                .unwrap();
            conn
        };
        timeout(Duration::from_secs(5), async {
            let (socket, reply) = tokio::join!(server, client.get(url).send());
            let mut response = reply.unwrap();
            assert_eq!(response.chunk().await.unwrap().unwrap().as_ref(), b"x");
            let stopped = std::sync::atomic::AtomicBool::new(false);
            let remaining = while_running(response.bytes(), || {
                stopped.load(std::sync::atomic::Ordering::SeqCst)
            });
            tokio::pin!(remaining);
            assert!(
                std::future::poll_fn(|cx| std::task::Poll::Ready(
                    remaining.as_mut().poll(cx).is_pending()
                ))
                .await
            );
            stopped.store(true, std::sync::atomic::Ordering::SeqCst);
            assert!(remaining.await.is_err());
            assert_eq!(while_running(async { 7 }, || true).await.unwrap(), 7);
            drop(socket);
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn up05_opening_conflict_is_never_proof_of_rejection() {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/upload", socket.local_addr().unwrap());
        let server = async move {
            let (conn, _) = socket.accept().await.unwrap();
            let mut stream = BufReader::new(conn);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("POST /upload "));
            while line != "\r\n" {
                line.clear();
                assert!(stream.read_line(&mut line).await.unwrap() > 0);
            }
            stream
                .write_all(
                    b"HTTP/1.1 409 Conflict\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                )
                .await
                .unwrap();
        };
        let request = crate::http_client().post(url).send();
        let (_, reply) = timeout(Duration::from_secs(5), async {
            tokio::join!(server, request)
        })
        .await
        .unwrap();
        let failure = provider_failure(reply.unwrap(), true)
            .await
            .0
            .upload_failure();
        assert!(!failure.before_send && !failure.rejected && !failure.permanent);
    }

    #[tokio::test]
    async fn up03_partial_nonfinal_chunks_refill_without_hashing_or_reading_a_suffix_twice() {
        use sha2::{Digest, Sha256};
        struct Content<'a> {
            source: &'a [u8],
            cursor: usize,
            first_limit: usize,
        }
        impl FileReader for Content<'_> {
            async fn read(&mut self, out: &mut [u8]) -> Result<usize, PortError> {
                let left = &self.source[self.cursor..];
                // Force short reads even before reaching a chunk boundary.
                let n = out.len().min(left.len()).min(if self.cursor == 0 {
                    self.first_limit
                } else {
                    393217
                });
                assert_ne!(n, 0);
                out[..n].copy_from_slice(&left[..n]);
                self.cursor += n;
                Ok(n)
            }
        }
        let drive = GoogleDrive::new(crate::http_client());
        let token = AccessToken::new("synthetic");
        for first_limit in [UPLOAD_CHUNK, 393217] {
            let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/session", socket.local_addr().unwrap());
            let size = UPLOAD_CHUNK * 2;
            let source = (0..size).map(|pos| (pos % 251) as u8).collect::<Vec<_>>();
            let mut reader = Content {
                source: &source,
                cursor: 0,
                first_limit,
            };
            let checks = SessionChecks {
                validate: || async { Ok(()) },
                interrupted: |_| panic!("unexpected interruption"),
                probe: || panic!("unexpected probe"),
            };
            let server = async {
                for (start, ack) in [
                    (0, 7),
                    (7, 9),
                    (9, UPLOAD_CHUNK + 9),
                    (UPLOAD_CHUNK + 9, size),
                ] {
                    let end = (start + UPLOAD_CHUNK).min(size);
                    let (conn, _) = socket.accept().await.unwrap();
                    let mut stream = BufReader::new(conn);
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    assert!(line.starts_with("PUT /session "));
                    let mut headers = vec![];
                    loop {
                        line.clear();
                        assert!(stream.read_line(&mut line).await.unwrap() > 0);
                        if line == "\r\n" {
                            break;
                        }
                        headers.push(line.trim().to_ascii_lowercase());
                    }
                    assert!(headers.contains(&format!("content-length: {}", end - start)));
                    assert!(
                        headers
                            .contains(&format!("content-range: bytes {start}-{}/{size}", end - 1))
                    );
                    let mut data = vec![0; end - start];
                    stream.read_exact(&mut data).await.unwrap();
                    assert!(data == source[start..end]);
                    if end != size {
                        assert_eq!(data.len() % (256 * 1024), 0);
                        stream.write_all(format!("HTTP/1.1 308 Resume Incomplete\r\nConnection: close\r\nRange: bytes=0-{}\r\nContent-Length: 0\r\n\r\n",ack-1).as_bytes()).await.unwrap();
                    } else {
                        let checksum = format!("{:x}", Sha256::digest(&source));
                        let receipt=serde_json::json!({"id":"reserved","name":"content","trashed":false,"size":size.to_string(),"sha256Checksum":checksum,"mimeType":"application/octet-stream","parents":["root"]}).to_string();
                        stream.write_all(format!("HTTP/1.1 201 Created\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{receipt}",receipt.len()).as_bytes()).await.unwrap();
                    }
                }
            };
            let (_, reply) = timeout(Duration::from_secs(30), async {
                tokio::join!(
                    server,
                    drive.transfer_chunks(&token, &url, size as u64, &mut reader, checks)
                )
            })
            .await
            .unwrap();
            assert_eq!(reply.unwrap().file.id, "reserved");
            assert_eq!(reader.cursor, size);
        }
    }

    #[tokio::test]
    async fn up03_interrupted_session_reuses_exact_bytes_and_never_switches_target() {
        private_volume!();
        use revolution_drive_adapter_sqlite::Profile;
        use revolution_drive_application::ports::{Change, Journal, MassFile};
        use sha2::{Digest, Sha256};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        struct Content<'a> {
            changed: &'a AtomicBool,
            reads: usize,
            check: &'a (dyn Fn() + Sync),
        }
        impl FileReader for Content<'_> {
            async fn read(&mut self, out: &mut [u8]) -> Result<usize, PortError> {
                self.reads += 1;
                assert_eq!(self.reads, 1);
                out[..12].copy_from_slice(b"abcdefghijkl");
                Ok(12)
            }
            fn check_source(&self) -> Result<(), PortError> {
                (self.check)();
                if self.changed.load(Ordering::Relaxed) {
                    Err(PortError::isolation())
                } else {
                    Ok(())
                }
            }
        }
        let token = AccessToken::new("synthetic");
        for mode in [
            "resume",
            "server-busy",
            "stop-before-probe",
            "alarm-initial",
            "alarm-probe",
            "alarm-resume",
            "stop-before-resume",
            "probe-busy",
            "absent",
            "invalid",
            "expired",
            "changed",
            "done",
            "bad-digest",
        ] {
            let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/session", socket.local_addr().unwrap());
            let changed = AtomicBool::new(false);
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let state = Profile::initialize(root).unwrap().0;
            let drive = GoogleDrive::new(crate::http_client())
                .with_journal(std::sync::Arc::new(state.clone()));
            let trip = match mode {
                "alarm-initial" => 1,
                "alarm-probe" => 3,
                "alarm-resume" => 4,
                _ => 0,
            };
            let passes = AtomicUsize::new(0);
            let stop = || {
                if passes.fetch_add(1, Ordering::SeqCst) + 1 == trip {
                    // The last source check succeeds. An unrelated account
                    // closes admission before the actual transport handoff.
                    let changes = (0..50)
                        .map(|id| {
                            (
                                MassFile::item("d", &DriveItemId::new(id.to_string())).unwrap(),
                                Change::Deletion,
                            )
                        })
                        .collect::<Vec<_>>();
                    assert!(state.observe(&AccountId::new("other"), &changes).is_err());
                    assert!(state.stop_transfer());
                }
            };
            let mut reader = Content {
                check: &stop,
                changed: &changed,
                reads: 0,
            };
            let interrupted = AtomicUsize::new(0);
            let probes = AtomicUsize::new(0);
            let starts = AtomicUsize::new(0);
            let checks = SessionChecks {
                validate: || async {
                    if mode == "stop-before-resume" && probes.load(Ordering::Relaxed) == 1 {
                        return Err(PortError::isolation());
                    }
                    Ok(())
                },
                interrupted: |minimum| {
                    assert_eq!(
                        minimum,
                        if matches!(mode, "server-busy" | "probe-busy") {
                            65
                        } else {
                            0
                        }
                    );
                    assert_eq!(interrupted.fetch_add(1, Ordering::Relaxed), 0);
                    Ok(0)
                },
                probe: || {
                    assert_eq!(probes.fetch_add(1, Ordering::Relaxed), 0);
                    if mode == "stop-before-probe" {
                        return Err(PortError::isolation());
                    }
                    Ok(())
                },
            };
            let server = async {
                if mode == "alarm-initial" {
                    return;
                }
                for round in 0..3 {
                    let (conn, _) = socket.accept().await.unwrap();
                    let mut stream = BufReader::new(conn);
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    assert!(line.starts_with("PUT /session "));
                    let mut headers = vec![];
                    loop {
                        line.clear();
                        assert!(stream.read_line(&mut line).await.unwrap() > 0);
                        if line == "\r\n" {
                            break;
                        }
                        headers.push(line.trim().to_ascii_lowercase());
                    }
                    assert!(!headers.iter().any(|h| h.starts_with("authorization:")));
                    starts.fetch_add(1, Ordering::Relaxed);
                    let (range, data) = match round {
                        1 => ("*/12", ""),
                        2 if mode != "absent" => ("7-11/12", "hijkl"),
                        _ => ("0-11/12", "abcdefghijkl"),
                    };
                    assert!(headers.contains(&format!("content-range: bytes {range}")));
                    assert!(headers.contains(&format!("content-length: {}", data.len())));
                    let mut body = vec![0u8; data.len()];
                    stream.read_exact(&mut body).await.unwrap();
                    assert_eq!(body, data.as_bytes());
                    if round == 0 {
                        if matches!(mode, "stop-before-probe" | "alarm-probe") {
                            return;
                        }
                        if matches!(mode, "server-busy" | "probe-busy") {
                            stream.write_all(b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 65\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
                        }
                        continue;
                    } // Otherwise the connection closes before a reply.
                    if round == 1 && mode == "probe-busy" {
                        stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\nRetry-After: 93\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
                        return;
                    }
                    if round == 1 && mode != "done" {
                        if mode == "changed" {
                            changed.store(true, Ordering::Relaxed)
                        }
                        let status = if mode == "expired" {
                            "404 Expired"
                        } else {
                            "308 Resume Incomplete"
                        };
                        let extra = match mode {
                            "absent" => "",
                            "invalid" => "Range: bytes=0-18\r\n",
                            _ => "Range: bytes=0-6\r\n",
                        };
                        stream.write_all(format!("HTTP/1.1 {status}\r\nConnection: close\r\n{extra}Content-Length: 0\r\n\r\n").as_bytes()).await.unwrap();
                        if matches!(
                            mode,
                            "expired"
                                | "invalid"
                                | "changed"
                                | "stop-before-resume"
                                | "alarm-resume"
                        ) {
                            return;
                        }
                        continue;
                    }
                    let checksum = if mode == "bad-digest" {
                        "0".repeat(64)
                    } else {
                        format!("{:x}", Sha256::digest(b"abcdefghijkl"))
                    };
                    let receipt=serde_json::json!({"id":"reserved","name":"content","trashed":false,"size":"12","sha256Checksum":checksum,"mimeType":"application/octet-stream","parents":["root"]}).to_string();
                    let status = if mode == "done" {
                        "200 OK"
                    } else {
                        "201 Created"
                    };
                    stream.write_all(format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{receipt}",receipt.len()).as_bytes()).await.unwrap();
                    return;
                }
            };
            let (_, result) = timeout(Duration::from_secs(5), async {
                tokio::join!(
                    server,
                    drive.transfer_chunks(&token, &url, 12, &mut reader, checks)
                )
            })
            .await
            .unwrap();
            assert_eq!(reader.reads, 1);
            if trip != 0 {
                assert_eq!(passes.load(Ordering::SeqCst), trip);
                assert_eq!(
                    starts.load(Ordering::SeqCst),
                    match trip {
                        1 => 0,
                        3 => 1,
                        _ => 2,
                    }
                );
                assert!(Profile::mass_status(root, None).is_some());
                assert!(Profile::open(root).is_err());
            }
            assert_eq!(interrupted.into_inner(), usize::from(trip != 1));
            if mode == "stop-before-probe" {
                assert_eq!(starts.load(Ordering::Relaxed), 1);
            }
            if mode == "stop-before-resume" {
                assert_eq!(starts.load(Ordering::Relaxed), 2);
            }
            assert_eq!(probes.into_inner(), usize::from(trip != 1));
            if mode == "probe-busy" {
                assert_eq!(result.as_ref().err().unwrap().upload_failure().delay, 93);
            }
            if matches!(mode, "resume" | "absent" | "done" | "server-busy") {
                assert_eq!(result.unwrap().file.id, "reserved");
            } else {
                assert!(result.is_err(), "{mode}");
            }
            assert!(
                timeout(Duration::from_millis(10), socket.accept())
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn up03_session_status_is_a_zero_byte_put_and_never_an_object_lookup() {
        for code in [200, 201, 308, 404] {
            let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/session", socket.local_addr().unwrap());
            let server = async move {
                let (conn, _) = socket.accept().await.unwrap();
                let mut stream = BufReader::new(conn);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert!(line.starts_with("PUT /session "));
                let mut headers = vec![];
                loop {
                    line.clear();
                    assert!(stream.read_line(&mut line).await.unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    headers.push(line.trim().to_ascii_lowercase());
                }
                assert!(headers.contains(&"content-length: 0".into()));
                assert!(headers.contains(&"content-range: bytes */12".into()));
                assert!(!headers.iter().any(|h| h.starts_with("authorization:")));
                stream.write_all(format!("HTTP/1.1 {code} Test\r\nConnection: close\r\nRange: bytes=0-6\r\nContent-Length: 0\r\n\r\n").as_bytes()).await.unwrap();
            };
            let drive = GoogleDrive::new(crate::http_client());
            let (_, reply) = timeout(Duration::from_secs(5), async {
                tokio::join!(server, drive.status_at(&url, 12))
            })
            .await
            .unwrap();
            let reply = reply.unwrap();
            assert_eq!(reply.status().as_u16(), code);
            if code == 308 {
                assert_eq!(acknowledged(reply.headers(), 0, 12).unwrap(), 7)
            }
            if code == 404 {
                let failure = provider_failure(reply, false).await.0.upload_failure();
                assert!(!failure.rejected && !failure.permanent)
            }
        }
    }

    #[tokio::test]
    async fn q02_failed_publication_keeps_the_http_deadline_and_scope() {
        struct Full(bool);
        impl revolution_drive_application::ports::RequestLimits for Full {
            fn check(&self, _: &AccountId) -> Result<(), PortError> {
                Ok(())
            }
            fn delay(
                &self,
                owner: &AccountId,
                seconds: u64,
                project: bool,
            ) -> Result<(), PortError> {
                assert_eq!((owner.as_str(), seconds, project), ("one", 120, self.0));
                Err(PortError::new(std::io::Error::from(
                    std::io::ErrorKind::QuotaExceeded,
                )))
            }
        }
        let one = AccountId::new("one");
        let two = AccountId::new("two");
        for (code, reason, project) in [
            (429, "rateLimitExceeded", true),
            (403, "rateLimitExceeded", true),
            (403, "userRateLimitExceeded", false),
        ] {
            let drive = GoogleDrive::new(crate::http_client()).with_limits(Full(project));
            let clone = drive.clone();
            let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!(
                "http://{}/drive/v3/files/item",
                socket.local_addr().unwrap()
            );
            let server = async {
                let (conn, _) = socket.accept().await.unwrap();
                let mut stream = BufReader::new(conn);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert!(line.starts_with("GET /drive/v3/files/item "));
                loop {
                    line.clear();
                    assert!(stream.read_line(&mut line).await.unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                let body = serde_json::json!({"error":{"errors":[{"reason":reason}]}}).to_string();
                stream.write_all(format!("HTTP/1.1 {code} Test\r\nConnection: close\r\nRetry-After: 120\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            };
            let (_, reply) = timeout(Duration::from_secs(5), async {
                tokio::join!(server, drive.http.get(url).send())
            })
            .await
            .unwrap();
            let error = drive
                .limited(Some(&one), reply.unwrap(), false)
                .await
                .unwrap_err();
            assert_eq!(error.is_project_limit(), project);
            assert_eq!(error.upload_failure().delay, 120);
            assert!(
                clone
                    .local_policy(Some(&one))
                    .unwrap_err()
                    .upload_failure()
                    .delay
                    >= 119
            );
            assert_eq!(clone.local_policy(Some(&two)).is_err(), project);
            assert_eq!(
                clone
                    .check_dispatch(&AccessToken::new("synthetic"))
                    .is_err(),
                project
            );
        }
    }

    #[tokio::test]
    async fn up16_generate_ids_transport_validates_context_count_and_quota() {
        for (code, body, ok, permanent) in [
            (
                200,
                r#"{"kind":"drive#generatedIds","space":"drive","ids":["one","two"]}"#,
                true,
                false,
            ),
            (
                200,
                r#"{"kind":"drive#generatedIds","space":"drive","ids":["one","one"]}"#,
                false,
                false,
            ),
            (
                200,
                r#"{"kind":"drive#generatedIds","space":"drive","ids":["one"]}"#,
                false,
                false,
            ),
            (
                200,
                r#"{"kind":"drive#generatedIds","space":"other","ids":["one","two"]}"#,
                false,
                false,
            ),
            (200, "{}", false, false),
            (
                403,
                r#"{"error":{"errors":[{"reason":"userRateLimitExceeded"}]}}"#,
                false,
                false,
            ),
            (
                403,
                r#"{"error":{"errors":[{"reason":"rateLimitExceeded"}]}}"#,
                false,
                false,
            ),
            (
                403,
                r#"{"error":{"errors":[{"reason":"insufficientPermissions"}]}}"#,
                false,
                true,
            ),
            (429, "{}", false, false),
            (503, "{}", false, false),
            (409, "{}", false, false),
        ] {
            let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = Url::parse(&format!(
                "http://{}/drive/v3/files/generateIds",
                socket.local_addr().unwrap()
            ))
            .unwrap();
            let server = async move {
                let (conn, _) = socket.accept().await.unwrap();
                let mut stream = BufReader::new(conn);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert!(line.starts_with(
                    "GET /drive/v3/files/generateIds?space=drive&type=files&count=2 "
                ));
                loop {
                    line.clear();
                    assert!(stream.read_line(&mut line).await.unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                let message = format!(
                    "HTTP/1.1 {code} Test\r\nConnection: close\r\nRetry-After: 71\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(message.as_bytes()).await.unwrap();
            };
            let drive = GoogleDrive::new(crate::http_client());
            let token = AccessToken::new("synthetic");
            let (_, result) = timeout(Duration::from_secs(5), async {
                tokio::join!(server, drive.generate_at(&token, 2, url))
            })
            .await
            .unwrap();
            assert_eq!(result.is_ok(), ok);
            if code != 200 {
                let failure = result.unwrap_err().upload_failure();
                assert_eq!((failure.permanent, failure.delay), (permanent, 71));
                assert_eq!(
                    drive.project_pause.lock().unwrap().is_some(),
                    body.contains("rateLimitExceeded")
                );
            }
        }
        let conflict =
            request_failure(StatusCode::CONFLICT, &header::HeaderMap::new(), true).upload_failure();
        assert!(!conflict.rejected && !conflict.permanent);
    }

    #[tokio::test]
    async fn up01_exact_resumable_metadata_and_up06_negative_lookup_are_single_requests() {
        use tokio::io::AsyncReadExt;
        let id = DriveItemId::new("reserved");
        let parent = DriveItemId::new("folder");
        let stamp = "2026-01-01T00:00:00.000Z";
        let metadata =
            GoogleDrive::create_metadata(Some(&id), &parent, "file.docx", stamp).unwrap();
        assert!(GoogleDrive::create_metadata(None, &parent, "file.docx", stamp).is_err());
        let drive = GoogleDrive::new(crate::http_client());
        let token = AccessToken::new(format!("synthetic-{}", std::process::id()));
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let server = async {
            for opening in [true, false] {
                let (conn, _) = socket.accept().await.unwrap();
                let mut stream = BufReader::new(conn);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert!(line.starts_with(if opening {
                    "POST /upload/drive/v3/files?"
                } else {
                    "GET /drive/v3/files/reserved?"
                }));
                assert!(line.contains("supportsAllDrives=true"));
                if opening {
                    assert!(line.contains("uploadType=resumable"));
                }
                let mut len = 0usize;
                let mut size = false;
                loop {
                    line.clear();
                    assert!(stream.read_line(&mut line).await.unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                    let header = line.to_lowercase();
                    if let Some(value) = header.strip_prefix("content-length:") {
                        len = value.trim().parse().unwrap();
                    }
                    if header.trim() == "x-upload-content-length: 17" {
                        size = true;
                    }
                }
                if opening {
                    assert!(size && len > 0);
                    let mut data = vec![0; len];
                    stream.read_exact(&mut data).await.unwrap();
                    assert_eq!(
                        serde_json::from_slice::<serde_json::Value>(&data).unwrap(),
                        serde_json::json!({"id":"reserved","parents":["folder"],"name":"file.docx","modifiedTime":stamp})
                    );
                    stream.write_all(b"HTTP/1.1 200 OK\r\nLocation: https://example.invalid/synthetic-session\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
                } else {
                    assert_eq!(len, 0);
                    stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await.unwrap();
                }
            }
        };
        let client = async {
            let url = Url::parse(&format!("{base}/upload/drive/v3/files")).unwrap();
            assert_eq!(
                drive
                    .start_session(&token, Method::POST, url, metadata, 17)
                    .await
                    .unwrap(),
                "https://example.invalid/synthetic-session"
            );
            let url = Url::parse(&format!("{base}/drive/v3/files/reserved")).unwrap();
            assert!(drive.item_at(&token, &id, url).await.is_err());
        };
        timeout(Duration::from_secs(5), async {
            tokio::join!(server, client)
        })
        .await
        .unwrap();
        assert!(
            timeout(Duration::from_millis(20), socket.accept())
                .await
                .is_err()
        );
        let reply = serde_json::json!({"id":"reserved","name":"file.docx","size":"17","mimeType":"application/octet-stream","parents":["folder"],"driveId":"one","version":"1","modifiedTime":stamp,"trashed":false,"capabilities":{"canDownload":true,"canEdit":true}});
        for root in ["one", "other"] {
            let drive = Drive {
                root: DriveItemId::new(root),
                kind: DriveKind::Shared {
                    name: "same".into(),
                },
            };
            let file: LiveFile = serde_json::from_value(reply.clone()).unwrap();
            assert_eq!(file.recovery(&id, &drive).is_ok(), root == "one");
        }
    }

    #[tokio::test]
    async fn ordinary_metadata_and_receipts_require_positive_active_identity() {
        let id = DriveItemId::new("leaf");
        for (flag, valid) in [(Some(false), true), (Some(true), false), (None, false)] {
            let mut reply = serde_json::json!({"id":"leaf","name":"A","parents":["parent"],"mimeType":"text/plain","size":"1","md5Checksum":"abc","capabilities":{"canEdit":true}});
            if let Some(value) = flag {
                reply["trashed"] = value.into();
            }
            let body = reply.to_string();
            let receipt = serde_json::from_str::<LiveFile>(&body);
            assert_eq!(receipt.is_ok_and(|f| f.matching(&id).is_ok()), valid);
            if flag == Some(true) {
                let read = serde_json::from_str::<LiveFile>(&body).unwrap();
                let root = Drive {
                    root: DriveItemId::new("root"),
                    kind: DriveKind::MyDrive,
                };
                let token = AccessToken::new(format!("synthetic-{}", std::process::id()))
                    .with_mirror_target(&id);
                let error = read.check_read(&token, &id, Some(&root)).unwrap_err();
                assert!(error.is_route_changed());
                let error = error.before_upload();
                assert!(error.is_isolation() && error.upload_failure().before_send);
                let later = error.after_dispatch();
                assert!(later.is_isolation() && !later.upload_failure().before_send);
                let other = DriveItemId::new("foreign");
                assert!(
                    !read
                        .check_read(&token, &other, None)
                        .unwrap_err()
                        .is_isolation()
                );
                assert!(
                    read.check_read(&token.with_mirror_target(&other), &id, None)
                        .is_ok()
                );
            }
            for bound in [false, true] {
                let body = body.clone();
                let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let url = Url::parse(&format!(
                    "http://{}/drive/v3/files/leaf",
                    socket.local_addr().unwrap()
                ))
                .unwrap();
                let server = async move {
                    let (conn, _) = socket.accept().await.unwrap();
                    let mut stream = BufReader::new(conn);
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    assert!(line.starts_with("GET /drive/v3/files/leaf?"));
                    assert!(line.contains("trashed"));
                    loop {
                        line.clear();
                        assert!(stream.read_line(&mut line).await.unwrap() > 0);
                        if line == "\r\n" {
                            break;
                        }
                    }
                    let message = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(message.as_bytes()).await.unwrap();
                };
                let drive = GoogleDrive::new(crate::http_client());
                let token = AccessToken::new(format!("synthetic-{}", std::process::id()));
                let token = if bound {
                    token.with_mirror_target(&id)
                } else {
                    token
                };
                let (_, result) = timeout(Duration::from_secs(5), async {
                    tokio::join!(server, drive.item_at(&token, &id, url))
                })
                .await
                .unwrap();
                assert_eq!(result.is_ok(), valid);
                assert_eq!(
                    result.as_ref().is_err_and(|e| e.is_route_changed()),
                    bound && flag == Some(true)
                );
            }
        }
    }

    #[tokio::test]
    async fn incomplete_or_repeating_pages_never_publish_a_partial_folder() {
        for (last, complete) in [
            (r#"{"incompleteSearch":true,"files":[]}"#, false),
            (r#"{"nextPageToken":"again","files":[]}"#, false),
            (r#"{"incompleteSearch":false,"files":[]}"#, true),
        ] {
            let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = Url::parse(&format!(
                "http://{}/drive/v3/files",
                socket.local_addr().unwrap()
            ))
            .unwrap();
            let server = async move {
                let first = r#"{"nextPageToken":"again","files":[{"id":"a","name":"A","trashed":false,"mimeType":"application/vnd.google-apps.folder"}]}"#;
                for (i, body) in [first, last].into_iter().enumerate() {
                    let (conn, _) = socket.accept().await.unwrap();
                    let mut stream = BufReader::new(conn);
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    assert!(line.starts_with("GET /drive/v3/files?"));
                    assert!(line.contains("incompleteSearch"));
                    assert!(line.contains("corpora=allDrives"));
                    assert_eq!(line.contains("pageToken=again"), i == 1);
                    loop {
                        line.clear();
                        assert!(stream.read_line(&mut line).await.unwrap() > 0);
                        if line == "\r\n" {
                            break;
                        }
                    }
                    let message = format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(message.as_bytes()).await.unwrap();
                }
                // A repeated token must fail locally without a third request.
                socket
            };
            let drive = GoogleDrive::new(crate::http_client());
            let token = AccessToken::new(format!("synthetic-{}", std::process::id()));
            let folder = DriveItemId::new("root");
            let client = drive.children_at(&token, &folder, url);
            let (_, result) = timeout(Duration::from_secs(5), async {
                tokio::join!(server, client)
            })
            .await
            .unwrap();
            assert_eq!(result.is_ok(), complete);
            if complete {
                let items = result.unwrap();
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].id, DriveItemId::new("a"));
            }
        }
        let partial = r#"{"incompleteSearch":true,"files":[]}"#;
        assert!(serde_json::from_str::<TrashList>(partial).is_err());
    }

    #[tokio::test]
    async fn mirror_patch_guard_prevents_http_dispatch() {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!(
            "http://{}/drive/v3/files/target",
            socket.local_addr().unwrap()
        ))
        .unwrap();
        let drive = GoogleDrive::new(crate::http_client());
        let token = AccessToken::new("synthetic".to_owned());
        let checks = std::sync::atomic::AtomicUsize::new(0);
        for body in [
            serde_json::json!({"trashed":true}),
            serde_json::json!({"name":"next"}),
        ] {
            let blocked = || {
                checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(PortError::isolation())
            };
            let request = drive.send_checked::<TrashState>(
                &token,
                Method::PATCH,
                url.clone(),
                &[],
                &body,
                &blocked,
            );
            assert!(
                timeout(Duration::from_secs(2), request)
                    .await
                    .unwrap()
                    .is_err()
            );
        }
        assert_eq!(checks.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(
            timeout(Duration::from_millis(100), socket.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn trash_http_contract() {
        for (scenario, sequence, success) in [
            ("revoked-after-get", "G", false),
            ("allowed", "GP", true),
            ("already", "G", true),
            ("ambiguous", "G", false),
            ("denied", "GPG", false),
            ("lost", "GPG", true),
            ("unconfirmed", "GP", false),
        ] {
            let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = Url::parse(&format!(
                "http://{}/drive/v3/files/target",
                socket.local_addr().unwrap()
            ))
            .unwrap();
            let marker = format!("synthetic-{}", std::process::id());
            let token = AccessToken::new(marker.clone());
            let granted = token.clone();
            let server = async move {
                for (i, expected) in sequence.chars().enumerate() {
                    let (conn, _) = socket.accept().await.unwrap();
                    let mut stream = BufReader::new(conn);
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    let method = if expected == 'G' { "GET" } else { "PATCH" };
                    assert!(line.starts_with(&format!("{method} /drive/v3/files/target?")));
                    assert!(line.contains("supportsAllDrives=true"));
                    let mut length = 0;
                    let mut authorized = false;
                    loop {
                        line.clear();
                        assert!(stream.read_line(&mut line).await.unwrap() > 0);
                        if line == "\r\n" {
                            break;
                        }
                        if let Some((key, value)) = line.split_once(':') {
                            if key.eq_ignore_ascii_case("content-length") {
                                length = value.trim().parse().unwrap();
                            }
                            if key.eq_ignore_ascii_case("authorization") {
                                authorized = value.trim() == format!("Bearer {marker}");
                            }
                        }
                    }
                    assert!(authorized);
                    let mut data = vec![0; length];
                    stream.read_exact(&mut data).await.unwrap();
                    if expected == 'P' {
                        assert_eq!(
                            serde_json::from_slice::<serde_json::Value>(&data).unwrap(),
                            serde_json::json!({"trashed":true})
                        );
                        if scenario == "lost" {
                            continue;
                        }
                    } else {
                        assert!(data.is_empty());
                    }
                    if scenario == "revoked-after-get" {
                        granted.reject()
                    }
                    let status = if scenario == "denied" && expected == 'P' {
                        "403 Forbidden"
                    } else {
                        "200 OK"
                    };
                    let id = if scenario == "ambiguous" {
                        "other"
                    } else {
                        "target"
                    };
                    let trashed =
                        scenario == "already" || i > 0 && matches!(scenario, "allowed" | "lost");
                    let body = serde_json::json!({"id":id,"trashed":trashed}).to_string();
                    let message = format!(
                        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(message.as_bytes()).await.unwrap();
                }
                if scenario == "revoked-after-get" {
                    assert!(
                        timeout(Duration::from_millis(100), socket.accept())
                            .await
                            .is_err()
                    );
                }
            };
            let drive = GoogleDrive::new(crate::http_client());
            let id = DriveItemId::new("target");
            let client = drive.trash_at(&token, &id, url);
            let (_, result) = timeout(Duration::from_secs(5), async {
                tokio::join!(server, client)
            })
            .await
            .unwrap();
            assert_eq!(result.is_ok(), success, "{scenario}");
            if scenario == "revoked-after-get" {
                assert!(result.as_ref().unwrap_err().is_revoked());
            }
            if let Ok(receipt) = result {
                assert_eq!(receipt == TrashReceipt::Acknowledged, scenario == "allowed");
            }
        }
    }
}

#[test]
fn malformed_identity_never_reaches_diagnostics() {
    let marker = format!("synthetic-{}", std::process::id());
    let info: About = serde_json::from_value(
        serde_json::json!({"user":{"permissionId":"123","emailAddress":marker},"storageQuota":{}}),
    )
    .unwrap();
    let err = about_to_info(info).unwrap_err();
    assert!(!format!("{err:?} {err}").contains(&marker));
}

#[test]
fn retry_after_accepts_seconds_and_provider_dates() {
    let mut headers = header::HeaderMap::new();
    headers.insert(header::RETRY_AFTER, header::HeaderValue::from_static("71"));
    for opening in [false, true] {
        let error =
            request_failure(StatusCode::TOO_MANY_REQUESTS, &headers, opening).upload_failure();
        assert_eq!(
            (error.delay, error.rejected, error.permanent),
            (71, opening, false)
        );
        let before = PortError::new(error).before_upload().upload_failure();
        assert!(before.before_send && before.rejected && before.delay == 71);
    }
    assert_eq!(backoff("47", 0), Some(47));
    assert_eq!(backoff("Thu, 01 Jan 1970 00:01:00 GMT", 1), Some(59));
    assert_eq!(backoff("Thu, 01 Jan 1970 00:01:00 GMT", 80), Some(0));
    assert!(backoff("invalid", 0).is_none());
}
