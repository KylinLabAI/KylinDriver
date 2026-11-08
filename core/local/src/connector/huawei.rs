//! HUAWEI Drive connector: Drive Kit REST + HMS OAuth 2.0 PKCE
//! (tech_design.md §3.5).
//!
//! Sign-in reuses the shared PKCE core in [`crate::connector::cloud`]; only the
//! endpoint set and the REST mapping are HUAWEI-specific. Objects are addressed
//! by `fileId`, so the connector resolves a logical path segment by segment
//! from the drive root exactly like the Google Drive connector does.
//!
//! Version marker: the provider's immutable revision token, read from `etag`
//! and falling back to `version`, replayed verbatim as `If-Match` on optimistic
//! writes. tech_design.md §3.5 lists a single `etag` for HUAWEI Drive, so unlike
//! Google Drive and OneDrive there is no composite marker here: a metadata-only
//! remote change is indistinguishable from a content change.

use crate::connector::cloud::{OAuthClientConfig, DEFAULT_REDIRECT_URI};
use crate::connector::{
    chunk_plan, chunk_range, is_staging_path, staged_part_path, ChunkSession, Connector, KindInfo,
};
use crate::error::{KdError, Result};
use crate::model::{Page, ProbeInfo, RemoteEntry};
use reqwest::blocking::Client;
use reqwest::StatusCode;
use serde::Deserialize;
use std::collections::HashSet;
use std::time::Duration;

pub const HUAWEI_AUTHORIZE: &str = "https://accounts.huawei.com/oauth2/v3/authorize";
pub const HUAWEI_TOKEN: &str = "https://accounts.huawei.com/oauth2/v3/token";
pub const HUAWEI_SCOPE: &str = "https://www.huawei.com/auth/drive";
pub const HUAWEI_DRIVE_API: &str = "https://drive.cloud.huawei.com/api/drive/v1";
pub const HUAWEI_FOLDER_MIME: &str = "application/vnd.huawei.drive.folder";

/// Drive Kit v1 documents only whole-object `form=content` uploads, so chunked
/// uploads stage each part as a sibling file and commit with one final upload.
const HUAWEI_CHUNK_SIZE: u64 = 8 * 1024 * 1024;

/// Fields requested from every Drive Kit metadata call.
const FIELDS: &str = "id,fileName,mimeType,size,version,etag";

/// Resolve the HMS application id from the environment. Public clients are not
/// secrets; the id is supplied by the host app at build or run time.
pub fn huawei_client_id() -> Option<String> {
    std::env::var("KYLINDRIVER_HUAWEI_CLIENT_ID")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| option_env!("KYLINDRIVER_HUAWEI_CLIENT_ID").map(str::to_string))
        .filter(|v| !v.trim().is_empty())
}

/// HMS OAuth client profile (same PKCE core as the other cloud providers).
pub fn huawei_oauth_config(client_id: &str) -> OAuthClientConfig {
    OAuthClientConfig {
        authorize_endpoint: HUAWEI_AUTHORIZE.to_string(),
        token_endpoint: HUAWEI_TOKEN.to_string(),
        client_id: client_id.to_string(),
        scopes: HUAWEI_SCOPE.to_string(),
        redirect_uri: DEFAULT_REDIRECT_URI.to_string(),
    }
}

#[derive(Debug, Deserialize)]
struct DriveKitFile {
    #[serde(default)]
    id: String,
    #[serde(default, rename = "fileName")]
    file_name: Option<String>,
    #[serde(default, rename = "mimeType")]
    mime_type: Option<String>,
    #[serde(default)]
    size: Option<i64>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    etag: Option<String>,
}

impl DriveKitFile {
    fn is_dir(&self) -> bool {
        self.mime_type.as_deref() == Some(HUAWEI_FOLDER_MIME)
    }

    /// The revision token used both as the LWW marker and as `If-Match`. Drive
    /// Kit's `etag` wins; `version` is the fallback for responses that only
    /// carry a revision counter (or carry a blank etag).
    fn marker(&self) -> Option<String> {
        self.etag
            .as_deref()
            .and_then(non_blank)
            .or_else(|| self.version.as_deref().and_then(non_blank))
            .map(str::to_string)
    }
}

/// Trimmed view of a provider string, `None` when it carries no value.
fn non_blank(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

#[derive(Debug, Deserialize)]
struct DriveKitList {
    #[serde(default)]
    files: Vec<DriveKitFile>,
    #[serde(default, rename = "nextCursor")]
    next_cursor: Option<String>,
}

/// HUAWEI Drive connector over the Drive Kit v1 REST API.
#[derive(Debug)]
pub struct HuaweiDriveConnector {
    client: Client,
    access_token: String,
    base: String,
}

impl HuaweiDriveConnector {
    pub fn new(access_token: &str) -> Result<HuaweiDriveConnector> {
        if access_token.trim().is_empty() {
            return Err(KdError::auth("HUAWEI Drive access token is empty"));
        }
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            .build()?;
        Ok(HuaweiDriveConnector {
            client,
            access_token: access_token.to_string(),
            base: HUAWEI_DRIVE_API.to_string(),
        })
    }

    /// Test hook: point the connector at a fake Drive Kit endpoint.
    pub fn with_base(mut self, base: &str) -> HuaweiDriveConnector {
        self.base = base.trim_end_matches('/').to_string();
        self
    }

    fn auth(
        &self,
        request: reqwest::blocking::RequestBuilder,
    ) -> reqwest::blocking::RequestBuilder {
        request.bearer_auth(&self.access_token)
    }

    fn map_error(&self, status: StatusCode, what: &str) -> KdError {
        if status == StatusCode::UNAUTHORIZED {
            return KdError::auth(format!("{what}: access token expired"));
        }
        if status == StatusCode::FORBIDDEN {
            return KdError::auth(format!("{what}: scope or permission denied"));
        }
        if status == StatusCode::NOT_FOUND {
            return KdError::not_found(format!("{what}: not found"));
        }
        if status == StatusCode::PRECONDITION_FAILED || status == StatusCode::CONFLICT {
            return KdError::stale(format!("{what}: version marker mismatch"));
        }
        if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            return KdError::network(format!("{what}: server returned {status}"));
        }
        KdError::storage(format!("{what}: unexpected HTTP {status}"))
    }

    /// All direct children of `parent`, following `nextCursor` to the end.
    /// A repeated cursor ends the walk instead of looping forever.
    fn children(&self, parent: &str) -> Result<Vec<DriveKitFile>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen: HashSet<String> = HashSet::new();
        loop {
            let mut request = self.auth(self.client.get(format!("{}/files", self.base)).query(&[
                ("parentId", parent),
                ("fields", FIELDS),
                ("pageSize", "100"),
            ]));
            if let Some(current) = cursor.as_deref() {
                request = request.query(&[("cursor", current)]);
            }
            let response = request.send()?;
            let status = response.status();
            if !status.is_success() {
                return Err(self.map_error(status, "files.list"));
            }
            let page: DriveKitList = response.json()?;
            out.extend(page.files);
            match page.next_cursor {
                Some(next) if !next.is_empty() => {
                    // A truncated walk would make `write` create a duplicate
                    // file instead of updating the existing one, so a repeated
                    // cursor is an error, never a silent stop.
                    if !seen.insert(next.clone()) {
                        return Err(KdError::network(
                            "files.list: provider repeated a page cursor",
                        ));
                    }
                    cursor = Some(next);
                }
                _ => break,
            }
        }
        Ok(out)
    }

    fn find_child(&self, parent: &str, name: &str) -> Result<Option<DriveKitFile>> {
        Ok(self
            .children(parent)?
            .into_iter()
            .find(|file| file.file_name.as_deref() == Some(name)))
    }

    /// Resolve a logical path to its Drive Kit file entry. `create_folders` is
    /// only used for the parent side of a write, where every missing segment is
    /// a directory that has to exist before the upload.
    fn resolve(&self, path: &str, create_folders: bool) -> Result<Option<DriveKitFile>> {
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return Ok(Some(DriveKitFile {
                id: "root".into(),
                file_name: Some(String::new()),
                mime_type: Some(HUAWEI_FOLDER_MIME.into()),
                size: None,
                version: None,
                etag: None,
            }));
        }
        let mut parent = "root".to_string();
        for (index, segment) in segments.iter().enumerate() {
            let last = index == segments.len() - 1;
            match self.find_child(&parent, segment)? {
                Some(file) => {
                    if last {
                        return Ok(Some(file));
                    }
                    if !file.is_dir() {
                        return Ok(None);
                    }
                    parent = file.id;
                }
                None if create_folders => {
                    let created = self.create_folder(&parent, segment)?;
                    if last {
                        return Ok(Some(created));
                    }
                    parent = created.id;
                }
                None => return Ok(None),
            }
        }
        Ok(None)
    }

    fn create_folder(&self, parent: &str, name: &str) -> Result<DriveKitFile> {
        let body = serde_json::json!({
            "fileName": name,
            "parentFolder": [parent],
            "mimeType": HUAWEI_FOLDER_MIME,
        });
        self.create_entry(&body, "files.create(folder)")
    }

    fn create_file(&self, parent: &str, name: &str) -> Result<DriveKitFile> {
        let body = serde_json::json!({
            "fileName": name,
            "parentFolder": [parent],
            "mimeType": "application/octet-stream",
        });
        self.create_entry(&body, "files.create")
    }

    fn create_entry(&self, body: &serde_json::Value, what: &str) -> Result<DriveKitFile> {
        let response = self
            .auth(
                self.client
                    .post(format!("{}/files", self.base))
                    .query(&[("fields", FIELDS)])
                    .json(body),
            )
            .send()?;
        let status = response.status();
        if !status.is_success() {
            return Err(self.map_error(status, what));
        }
        Ok(response.json()?)
    }

    fn metadata(&self, id: &str) -> Result<DriveKitFile> {
        let response = self
            .auth(
                self.client
                    .get(format!("{}/files/{id}", self.base))
                    .query(&[("fields", FIELDS)]),
            )
            .send()?;
        let status = response.status();
        if !status.is_success() {
            return Err(self.map_error(status, "files.get"));
        }
        Ok(response.json()?)
    }

    /// Upload bytes to an existing file id; `expect` guards against a remote
    /// change that happened after the marker was read.
    fn upload(&self, id: &str, bytes: &[u8], expect: Option<&str>) -> Result<()> {
        let mut request = self.auth(
            self.client
                .post(format!("{}/files/{id}", self.base))
                .query(&[("form", "content")])
                .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
                .body(bytes.to_vec()),
        );
        if let Some(revision) = expect.filter(|marker| !marker.is_empty()) {
            request = request.header(reqwest::header::IF_MATCH, revision);
        }
        let response = request.send()?;
        let status = response.status();
        if status == StatusCode::PRECONDITION_FAILED {
            return Err(KdError::stale(format!(
                "{id}: remote changed during upload"
            )));
        }
        if !status.is_success() {
            return Err(self.map_error(status, "files.update(content)"));
        }
        Ok(())
    }
}

impl Connector for HuaweiDriveConnector {
    fn kind(&self) -> &'static str {
        "huawei_drive"
    }

    fn probe(&self) -> Result<ProbeInfo> {
        let response = self
            .auth(
                self.client
                    .get(format!("{}/abouts", self.base))
                    .query(&[("fields", "user")]),
            )
            .send();
        match response {
            Ok(response) if response.status().is_success() => Ok(ProbeInfo {
                kind: "huawei_drive".into(),
                label: "HUAWEI Drive".into(),
                available: true,
                detail: "authorized".into(),
            }),
            Ok(response) if response.status() == StatusCode::UNAUTHORIZED => Ok(ProbeInfo {
                kind: "huawei_drive".into(),
                label: "HUAWEI Drive".into(),
                available: true,
                detail: "reachable; sign-in required".into(),
            }),
            Ok(response) => Ok(ProbeInfo {
                kind: "huawei_drive".into(),
                label: "HUAWEI Drive".into(),
                available: false,
                detail: format!("server returned {}", response.status()),
            }),
            Err(err) => Ok(ProbeInfo {
                kind: "huawei_drive".into(),
                label: "HUAWEI Drive".into(),
                available: false,
                detail: format!("unreachable: {err}"),
            }),
        }
    }

    fn list(&self, prefix: &str, cursor: Option<&str>) -> Result<Page> {
        let prefix_clean = prefix.trim_matches('/');
        let folder = match self.resolve(prefix_clean, false)? {
            Some(folder) => folder,
            None => return Ok(Page::empty()),
        };
        let mut request = self.auth(self.client.get(format!("{}/files", self.base)).query(&[
            ("parentId", folder.id.as_str()),
            ("fields", FIELDS),
            ("pageSize", "100"),
        ]));
        if let Some(current) = cursor {
            request = request.query(&[("cursor", current)]);
        }
        let response = request.send()?;
        let status = response.status();
        if !status.is_success() {
            return Err(self.map_error(status, "files.list"));
        }
        let page: DriveKitList = response.json()?;
        let entries = page
            .files
            .into_iter()
            .filter_map(|file| {
                // A nameless provider entry would collapse onto its own parent
                // folder once the path is normalized, so drop it here.
                let name = file
                    .file_name
                    .clone()
                    .filter(|name| !name.trim().is_empty())?;
                let path = if prefix_clean.is_empty() {
                    name
                } else {
                    format!("{prefix_clean}/{name}")
                };
                // The staging tree is internal bookkeeping; hide it from callers.
                if is_staging_path(&path) {
                    return None;
                }
                Some(RemoteEntry {
                    path,
                    marker: file.marker(),
                    mtime: None,
                    size: file.size.unwrap_or(0),
                    is_dir: file.is_dir(),
                })
            })
            .collect();
        Ok(Page {
            entries,
            next: page.next_cursor.filter(|next| !next.is_empty()),
        })
    }

    fn read(&self, path: &str) -> Result<Vec<u8>> {
        let file = self
            .resolve(path, false)?
            .ok_or_else(|| KdError::not_found(format!("{path}: not found")))?;
        let response = self
            .auth(
                self.client
                    .get(format!("{}/files/{}", self.base, file.id))
                    .query(&[("form", "content")]),
            )
            .send()?;
        let status = response.status();
        if !status.is_success() {
            return Err(self.map_error(status, "files.get(content)"));
        }
        Ok(response.bytes()?.to_vec())
    }

    fn write(&self, path: &str, bytes: &[u8], expect: Option<&str>) -> Result<Option<String>> {
        let parent_path = path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        let name = path.rsplit('/').next().unwrap_or(path);
        if name.is_empty() {
            return Err(KdError::invalid("HUAWEI Drive path has no file name"));
        }
        let parent = self
            .resolve(parent_path, true)?
            .ok_or_else(|| KdError::not_found("parent folder could not be resolved"))?;
        if !parent.is_dir() {
            return Err(KdError::invalid(format!(
                "{parent_path}: a file already uses this path"
            )));
        }

        let id = match self.find_child(&parent.id, name)? {
            Some(file) => {
                if let (Some(expected), Some(actual)) = (expect, file.marker()) {
                    if expected != actual {
                        return Err(KdError::stale(format!("{path}: remote changed")));
                    }
                }
                file.id
            }
            // The caller expects a remote object that is gone: report the race
            // instead of creating an empty file and failing the upload after it.
            None if expect.is_some() => {
                return Err(KdError::stale(format!(
                    "{path}: remote object no longer exists"
                )));
            }
            None => self.create_file(&parent.id, name)?.id,
        };

        self.upload(&id, bytes, expect)?;
        Ok(self.metadata(&id)?.marker())
    }

    fn delete(&self, path: &str, expect: Option<&str>) -> Result<()> {
        let Some(file) = self.resolve(path, false)? else {
            return Ok(());
        };
        if let (Some(expected), Some(actual)) = (expect, file.marker()) {
            if expected != actual {
                return Err(KdError::stale(format!("{path}: remote changed")));
            }
        }
        let mut request = self.auth(
            self.client
                .delete(format!("{}/files/{}", self.base, file.id)),
        );
        if let Some(revision) = expect.filter(|marker| !marker.is_empty()) {
            request = request.header(reqwest::header::IF_MATCH, revision);
        }
        let response = request.send()?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(());
        }
        if status == StatusCode::PRECONDITION_FAILED {
            return Err(KdError::stale(format!("{path}: remote changed")));
        }
        if !status.is_success() {
            return Err(self.map_error(status, "files.delete"));
        }
        Ok(())
    }

    fn begin_chunked(&self, path: &str, total: u64, _expect: Option<&str>) -> Result<ChunkSession> {
        let parent_path = path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        if path.rsplit('/').next().unwrap_or(path).is_empty() {
            return Err(KdError::invalid("HUAWEI Drive path has no file name"));
        }
        // Fail early when the parent collection cannot be resolved or created.
        let parent = self
            .resolve(parent_path, true)?
            .ok_or_else(|| KdError::not_found("parent folder could not be resolved"))?;
        if !parent.is_dir() {
            return Err(KdError::invalid(format!(
                "{parent_path}: a file already uses this path"
            )));
        }
        let mut session = chunk_plan(path, total, HUAWEI_CHUNK_SIZE)?;
        session.session_ref = format!("staged:{}", session.total_parts);
        Ok(session)
    }

    fn write_chunk(&self, session: &ChunkSession, part: i64, bytes: &[u8]) -> Result<()> {
        let (start, end) = chunk_range(session, part)?;
        if bytes.len() as u64 != end - start {
            return Err(KdError::invalid(format!(
                "{}: part {part} expected {} bytes, got {}",
                session.path,
                end - start,
                bytes.len()
            )));
        }
        let part_path = staged_part_path(&session.path, part);
        let parent_path = part_path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        let part_name = part_path.rsplit('/').next().unwrap_or("");
        let parent = self
            .resolve(parent_path, true)?
            .ok_or_else(|| KdError::not_found("parent folder could not be resolved"))?;
        let id = match self.find_child(&parent.id, part_name)? {
            Some(file) => file.id,
            None => self.create_file(&parent.id, part_name)?.id,
        };
        self.upload(&id, bytes, None)
    }

    fn finish_chunked(
        &self,
        session: &ChunkSession,
        expect: Option<&str>,
    ) -> Result<Option<String>> {
        let mut assembled = Vec::with_capacity(session.total_size as usize);
        for part in 0..session.total_parts {
            let (start, end) = chunk_range(session, part)?;
            let part_path = staged_part_path(&session.path, part);
            let bytes = match self.read(&part_path) {
                Ok(bytes) => bytes,
                Err(err) if err.code == crate::error::KdCode::NotFound => {
                    // A crash between the commit and the manifest update leaves
                    // the target already written but its staging parts gone.
                    // Treat a byte-complete target as a successful commit instead
                    // of failing forever on every retry.
                    if let Some(file) = self.resolve(&session.path, false)? {
                        if file.size.is_some_and(|size| size == session.total_size) {
                            return Ok(file.marker());
                        }
                    }
                    return Err(KdError::network(format!(
                        "{}: missing staged part {part}; resume the upload",
                        session.path
                    )));
                }
                Err(err) => return Err(err),
            };
            if bytes.len() as u64 != end - start {
                return Err(KdError::network(format!(
                    "{}: staged part {part} has {} of {} bytes",
                    session.path,
                    bytes.len(),
                    end - start
                )));
            }
            assembled.extend_from_slice(&bytes);
        }
        if assembled.len() as u64 != session.total_size as u64 {
            return Err(KdError::network(format!(
                "{}: assembled {} of {} bytes",
                session.path,
                assembled.len(),
                session.total_size
            )));
        }
        let marker = match self.write(&session.path, &assembled, expect) {
            Ok(marker) => marker,
            Err(err) if err.code == crate::error::KdCode::Stale => {
                // A crash after a successful commit but before the manifest was
                // cleared replays this finish with the pre-commit marker. If the
                // target already holds exactly the bytes we assembled, the commit
                // is ours; otherwise this is a real conflict.
                if let Ok(written) = self.read(&session.path) {
                    if written == assembled {
                        let file = self.resolve(&session.path, false)?;
                        return Ok(file.and_then(|file| file.marker()));
                    }
                }
                return Err(err);
            }
            Err(err) => return Err(err),
        };
        self.abort_chunked(session)?;
        Ok(marker)
    }

    fn abort_chunked(&self, session: &ChunkSession) -> Result<()> {
        for part in 0..session.total_parts {
            let _ = self.delete(&staged_part_path(&session.path, part), None);
        }
        Ok(())
    }
}

/// Descriptor lookup used by the chooser path.
pub fn huawei_descriptor() -> Option<&'static KindInfo> {
    crate::connector::kind_info("huawei_drive")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, version: Option<&str>) -> DriveKitFile {
        DriveKitFile {
            id: "id-1".into(),
            file_name: Some(name.into()),
            mime_type: Some("application/octet-stream".into()),
            size: Some(3),
            version: version.map(str::to_string),
            etag: None,
        }
    }

    #[test]
    fn etag_wins_and_version_is_the_fallback() {
        // tech_design §3.5 lists a single `etag` for HUAWEI Drive.
        let mut entry = file("a.txt", Some("v1"));
        entry.etag = Some("e1".into());
        assert_eq!(entry.marker(), Some("e1".to_string()));
        // A blank etag must not shadow the version counter.
        let mut blank = file("a.txt", Some("v1"));
        blank.etag = Some("  ".into());
        assert_eq!(blank.marker(), Some("v1".to_string()));
        assert_eq!(file("a.txt", Some("v1")).marker(), Some("v1".to_string()));
        assert_eq!(file("a", None).marker(), None);
        assert_eq!(file("a", Some("   ")).marker(), None);
    }

    #[test]
    fn http_status_maps_to_typed_codes() {
        use crate::error::KdCode;

        let connector = HuaweiDriveConnector::new("token").unwrap();
        for (status, expected) in [
            (401, KdCode::AuthRequired),
            (403, KdCode::AuthRequired),
            (404, KdCode::NotFound),
            (409, KdCode::Stale),
            (412, KdCode::Stale),
            (429, KdCode::Network),
            (503, KdCode::Network),
            (418, KdCode::Storage),
        ] {
            let status = StatusCode::from_u16(status).unwrap();
            assert_eq!(connector.map_error(status, "op").code, expected, "{status}");
        }
    }

    #[test]
    fn unchanged_revision_keeps_the_local_copy() {
        let entry = file("a.txt", Some("v1"));
        let local = crate::model::Record {
            provider_id: "p".into(),
            path: "a.txt".into(),
            content_ref: None,
            size: 0,
            local_mtime: 1,
            remote_marker: entry.marker(),
            remote_mtime: None,
            last_sync_at: None,
            state: crate::model::STATE_LOCAL_DIRTY.into(),
            policy_version: crate::model::POLICY_VERSION,
        };
        let remote = RemoteEntry {
            path: "a.txt".into(),
            marker: file("a.txt", Some("v1")).marker(),
            mtime: None,
            size: 3,
            is_dir: false,
        };
        assert_eq!(
            crate::model::Lww::decide(&local, &remote),
            crate::model::Winner::Local
        );
    }

    #[test]
    fn empty_token_is_rejected() {
        assert_eq!(
            HuaweiDriveConnector::new("  ").unwrap_err().code,
            crate::error::KdCode::AuthRequired
        );
    }

    #[test]
    fn oauth_profile_uses_hms_endpoints_and_drive_scope() {
        let config = huawei_oauth_config("app-id");
        assert_eq!(config.authorize_endpoint, HUAWEI_AUTHORIZE);
        assert_eq!(config.token_endpoint, HUAWEI_TOKEN);
        assert_eq!(config.scopes, HUAWEI_SCOPE);
        assert_eq!(config.redirect_uri, DEFAULT_REDIRECT_URI);
    }

    #[test]
    fn folder_mime_classifies_directories() {
        let mut dir = file("docs", None);
        dir.mime_type = Some(HUAWEI_FOLDER_MIME.into());
        assert!(dir.is_dir());
        assert!(!file("a.txt", None).is_dir());
    }
}
