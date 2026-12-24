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

const API: &str = "https://www.googleapis.com/drive/v3";
const UPLOAD_API: &str = "https://www.googleapis.com/upload/drive/v3";
/// Resumable uploads send content in pieces; Drive wants multiples of 256 KiB.
const UPLOAD_CHUNK: usize = 32 * 256 * 1024;
const ABOUT_FIELDS: &str = "user(displayName,emailAddress,permissionId),storageQuota(limit,usage)";
const FILE_FIELDS: &str = "id,name,trashed,mimeType,size,md5Checksum,modifiedTime,parents,webViewLink,\
     capabilities(canDownload,canEdit,canTrash,canRemoveMyDriveParent)";
const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
const SHORTCUT_MIME: &str = "application/vnd.google-apps.shortcut";
/// Docs, Sheets, Slides, Forms, Drawings…: no downloadable content.
const GOOGLE_APPS_MIME_PREFIX: &str = "application/vnd.google-apps.";

#[derive(Debug, PartialEq, Eq)]
enum TrashReceipt {
    Acknowledged,
    StatusOnly,
}

/// Google Drive API v3 client.
#[derive(Clone)]
pub struct GoogleDrive {
    journal: Option<std::sync::Arc<dyn revolution_drive_application::ports::Journal>>,
    http: oauth2::reqwest::Client,
}

impl GoogleDrive {
    pub fn new(http: oauth2::reqwest::Client) -> Self {
        Self {
            http,
            journal: None,
        }
    }
    pub fn with_journal(
        mut self,
        journal: std::sync::Arc<dyn revolution_drive_application::ports::Journal>,
    ) -> Self {
        self.journal = Some(journal);
        self
    }
    fn check_dispatch(&self) -> Result<(), PortError> {
        if let Some(journal) = &self.journal {
            journal.check()?
        }
        Ok(())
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
        file.matching(id)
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
        self.check_dispatch()?;
        let response = self
            .http
            .get(url)
            .query(query)
            .bearer_auth(token.secret())
            .send()
            .await
            .map_err(|_| PortError::new("drive.request_failed"))?;
        let response = check_status(token, response).await?;
        let body = response
            .bytes()
            .await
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
        token.check().await?;
        self.check_dispatch()?;
        let response = self
            .http
            .request(method, url)
            .query(query)
            .bearer_auth(token.secret())
            .header(header::CONTENT_TYPE, "application/json; charset=UTF-8")
            .body(serde_json::to_vec(body).map_err(|_| PortError::new("drive.request_failed"))?)
            .send()
            .await
            .map_err(|_| PortError::new("drive.request_failed"))?;
        let response = check_status(token, response).await?;
        let bytes = response
            .bytes()
            .await
            .map_err(|_| PortError::new("drive.request_failed"))?;
        serde_json::from_slice(&bytes).map_err(|_| PortError::new("drive.request_failed"))
    }

    /// Sends the content of a resumable upload session, piece by piece.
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
        let mut buf = vec![0; UPLOAD_CHUNK];
        let mut sent: u64 = 0;
        loop {
            let read = content.read(&mut buf).await?;
            if (read as u64) > size.saturating_sub(sent) {
                return Err(PortError::isolation());
            }
            let range = match read {
                0 if sent == size => format!("bytes */{size}"),
                0 => return Err(PortError::new("file shrank during upload")),
                n => format!("bytes {sent}-{}/{size}", sent + n as u64 - 1),
            };
            // The session may already have accepted some bytes. A
            // rejected continuation must retain its uncertain outcome.
            target.check_reviewed(self, token).await?;
            token.check().await?;
            self.check_dispatch()?;
            content.check_source()?;
            let response = self
                .http
                .put(session)
                .header(header::CONTENT_RANGE, range)
                // Not implied for an empty body, and Drive requires it.
                .header(header::CONTENT_LENGTH, read)
                .body(buf[..read].to_vec())
                .send()
                .await
                .map_err(|_| PortError::new("drive.request_failed"))?;
            sent += read as u64;
            if response.status() == StatusCode::PERMANENT_REDIRECT {
                if read == 0
                    || sent >= size
                    || response
                        .headers()
                        .get(header::RANGE)
                        .and_then(|v| v.to_str().ok())
                        != Some(format!("bytes=0-{}", sent - 1).as_str())
                {
                    return Err(PortError::isolation());
                }
                continue;
            }
            let response = upload_status(token, response, false).await?;
            if sent != size {
                return Err(PortError::isolation());
            }
            let bytes = response
                .bytes()
                .await
                .map_err(|_| PortError::new("drive.request_failed"))?;
            return serde_json::from_slice(&bytes)
                .map_err(|_| PortError::new("drive.request_failed"));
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

async fn upload_status(
    token: &AccessToken,
    response: oauth2::reqwest::Response,
    opening: bool,
) -> Result<oauth2::reqwest::Response, PortError> {
    let status = response.status();
    if status.is_success() || status == StatusCode::UNAUTHORIZED {
        return check_status(token, response).await;
    }
    Err(request_failure(status, response.headers(), opening))
}
fn request_failure(status: StatusCode, headers: &header::HeaderMap, opening: bool) -> PortError {
    let delay = headers.get(header::RETRY_AFTER).map_or(Some(0), |header| {
        header
            .to_str()
            .ok()
            .and_then(|value| backoff(value, jiff::Timestamp::now().as_second()))
    });
    // Only a refused session opening proves that no content was dispatched.
    let rejected = opening && status.is_client_error() && status != StatusCode::REQUEST_TIMEOUT;
    PortError::new(revolution_drive_application::ports::UploadFailure {
        before_send: false,
        rejected,
        permanent: delay.is_none()
            || (status.is_client_error()
                && !matches!(
                    status,
                    StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
                )),
        delay: delay.unwrap_or(0),
    })
}

async fn check_status(
    token: &AccessToken,
    response: oauth2::reqwest::Response,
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
    if response.headers().contains_key(header::RETRY_AFTER)
        || matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::FORBIDDEN
        )
    {
        return Err(request_failure(status, response.headers(), false));
    }
    Err(PortError::new(format!("HTTP {status}")))
}

fn upload_endpoint(segments: &[&str]) -> Url {
    let mut url = Url::parse(UPLOAD_API).expect("valid URL");
    url.path_segments_mut().expect("base URL").extend(segments);
    url
}

fn endpoint(segments: &[&str]) -> Url {
    let mut url = Url::parse(API).expect("valid URL");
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
    fn recovery(
        self,
        id: &DriveItemId,
        root: &Drive,
    ) -> Result<(DriveItem, Option<u64>), PortError> {
        let expected = match root.kind {
            DriveKind::MyDrive => None,
            DriveKind::Shared { .. } => Some(root.root.as_str()),
        };
        let version = self
            .file
            .version
            .as_ref()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0);
        if self.file.drive_id.as_deref() != expected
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
    modified_time: Option<String>,
    #[serde(default)]
    parents: Vec<String>,
    web_view_link: Option<String>,
    capabilities: Option<FileCapabilities>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileCapabilities {
    can_download: Option<bool>,
    can_edit: Option<bool>,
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

    async fn drives(&self, token: &AccessToken) -> Result<Vec<Drive>, PortError> {
        let root: LiveFile = self
            .get(
                token,
                endpoint(&["files", "root"]),
                &[("fields", FILE_FIELDS)],
            )
            .await?;
        let root = root.active()?;
        if root.kind != ItemKind::Folder {
            return Err(PortError::new("drive.identity_mismatch"));
        }
        let mut drives = vec![Drive {
            root: root.id,
            kind: DriveKind::MyDrive,
        }];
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

    async fn item(&self, token: &AccessToken, id: &DriveItemId) -> Result<DriveItem, PortError> {
        self.item_at(token, id, endpoint(&["files", id.as_str()]))
            .await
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

    async fn create_folder(
        &self,
        token: &AccessToken,
        parent: &DriveItemId,
        name: &str,
    ) -> Result<DriveItem, PortError> {
        let body = serde_json::json!({ "name": name, "mimeType": FOLDER_MIME, "parents": [parent.as_str()] });
        let query = [("fields", FILE_FIELDS), ("supportsAllDrives", "true")];
        let file: LiveFile = self
            .send(token, Method::POST, endpoint(&["files"]), &query, &body)
            .await?;
        file.active()
    }

    async fn upload<R: FileReader>(
        &self,
        token: &AccessToken,
        target: UploadTarget<'_>,
        size: u64,
        modified: SystemTime,
        content: &mut R,
    ) -> Result<DriveItem, PortError> {
        async {
            let parent = match target {
                UploadTarget::New { parent, .. } => parent,
                UploadTarget::Existing(prior, _) => {
                    let [parent] = prior.parents.as_slice() else {
                        return Err(PortError::new("drive.identity_mismatch"));
                    };
                    parent
                }
            };
            if parent.as_str().is_empty()
                || self.item(token, parent).await?.kind != ItemKind::Folder
            {
                return Err(PortError::new("drive.identity_mismatch"));
            }
            if let UploadTarget::Existing(prior, None) = target {
                target.check_existing(&self.item(token, &prior.id).await?)?;
            }
            target.check_reviewed(self, token).await?;
            Ok::<_, PortError>(())
        }
        .await
        .map_err(PortError::before_upload)?;
        let modified = humantime::format_rfc3339_millis(modified).to_string();
        let (method, url, metadata) = match target {
            UploadTarget::New { parent, name } => (
                Method::POST,
                upload_endpoint(&["files"]),
                serde_json::json!({ "name": name, "parents": [parent.as_str()], "modifiedTime": modified }),
            ),
            UploadTarget::Existing(prior, _) => (
                Method::PATCH,
                upload_endpoint(&["files", prior.id.as_str()]),
                serde_json::json!({ "modifiedTime": modified }),
            ),
        };
        let query = [
            ("uploadType", "resumable"),
            ("fields", FILE_FIELDS),
            ("supportsAllDrives", "true"),
        ];
        token.check().await.map_err(PortError::before_upload)?;
        self.check_dispatch().map_err(PortError::before_upload)?;
        content.check_source().map_err(PortError::before_upload)?;
        let response = self
            .http
            .request(method, url)
            .query(&query)
            .bearer_auth(token.secret())
            .header(header::CONTENT_TYPE, "application/json; charset=UTF-8")
            .header("X-Upload-Content-Length", size)
            .body(
                serde_json::to_vec(&metadata)
                    .map_err(|_| PortError::new("drive.request_failed"))?,
            )
            .send()
            .await
            .map_err(|_| PortError::new("drive.request_failed"))?;
        let response = upload_status(token, response, true).await?;
        let session = response
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| PortError::new("upload session without location"))?
            .to_owned();
        let receipt = self
            .send_content(token, &session, target, size, content)
            .await?;
        match target {
            UploadTarget::Existing(prior, _) => receipt.matching(&prior.id),
            UploadTarget::New { .. } => receipt.active(),
        }
    }

    async fn move_item(
        &self,
        token: &AccessToken,
        id: &DriveItemId,
        from: &DriveItemId,
        to: &DriveItemId,
        name: &str,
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
            .send(
                token,
                Method::PATCH,
                endpoint(&["files", id.as_str()]),
                &query,
                &body,
            )
            .await?;
        file.matching(id)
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
        self.check_dispatch()?;
        let response = self
            .http
            .get(endpoint(&["files", id.as_str()]))
            .query(&[("alt", "media"), ("supportsAllDrives", "true")])
            .bearer_auth(token.secret())
            .header(
                header::RANGE,
                format!("bytes={offset}-{}", offset + len - 1),
            )
            .send()
            .await
            .map_err(|_| PortError::new("drive.request_failed"))?;
        if response.status() == StatusCode::RANGE_NOT_SATISFIABLE {
            return Ok(Vec::new()); // Starts past the end.
        }
        let ranged = response.status() == StatusCode::PARTIAL_CONTENT;
        let bytes = check_status(token, response)
            .await?
            .bytes()
            .await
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
        self.check_dispatch()?;
        let response = self
            .http
            .get(endpoint(&["files", id.as_str()]))
            .query(&[("alt", "media"), ("supportsAllDrives", "true")])
            .bearer_auth(token.secret())
            .send()
            .await
            .map_err(|_| PortError::new("drive.request_failed"))?;
        let mut response = check_status(token, response).await?;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| PortError::new("drive.request_failed"))?
        {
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
            let (_, result) = timeout(Duration::from_secs(5), async {
                tokio::join!(server, drive.item_at(&token, &id, url))
            })
            .await
            .unwrap();
            assert_eq!(result.is_ok(), valid);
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
