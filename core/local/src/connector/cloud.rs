//! OAuth2 PKCE core and the Google Drive connector (tech_design.md §3.5).
//!
//! The core is a public OAuth client: no client secret, S256 only, `state`
//! round-trip, loopback or custom-scheme redirect. Every cloud connector shares
//! this PKCE core; Google Drive and OneDrive are implemented in this module and
//! HUAWEI Drive in [`crate::connector::huawei`].

use crate::connector::{chunk_plan, chunk_range, content_range, Connector, KindInfo};
use crate::cred::OAuthCredential;
use crate::error::{KdError, Result};
use crate::model::{now_ms, ChunkSession, Page, ProbeInfo, RemoteEntry};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use rand::RngCore;
use reqwest::blocking::Client;
use reqwest::header::{CONTENT_TYPE, LOCATION};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::Duration;
use url::Url;

/// Google resumable chunks must be a multiple of 256 KiB (last part exempt).
const GOOGLE_CHUNK_SIZE: u64 = 8 * 1024 * 1024;
/// Graph upload-session chunks must be a multiple of 320 KiB (last part exempt).
const ONEDRIVE_CHUNK_SIZE: u64 = 10 * 1024 * 1024;

/// Segments of a OneDrive addressable path are encoded with this set: keep
/// unreserved chars plus `- _ . ~` (and the `:/` `:` delimiters are added
/// literally outside the segments).
const ONEDRIVE_PATH_SET: percent_encoding::AsciiSet = NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

pub const GOOGLE_AUTHORIZE: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const GOOGLE_TOKEN: &str = "https://oauth2.googleapis.com/token";
pub const GOOGLE_SCOPE: &str = "https://www.googleapis.com/auth/drive.file";
pub const GOOGLE_API: &str = "https://www.googleapis.com/drive/v3";
pub const GOOGLE_UPLOAD: &str = "https://www.googleapis.com/upload/drive/v3";
pub const DEFAULT_REDIRECT_URI: &str = "http://127.0.0.1:53682/callback";

/// PKCE verifier, S256 challenge, and CSRF state.
#[derive(Debug, Clone)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

impl Pkce {
    pub fn generate() -> Pkce {
        let mut verifier_bytes = [0u8; 64];
        rand::thread_rng().fill_bytes(&mut verifier_bytes);
        let verifier = URL_SAFE_NO_PAD.encode(verifier_bytes);
        let mut state_bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut state_bytes);
        let state = URL_SAFE_NO_PAD.encode(state_bytes);
        let challenge = s256_challenge(&verifier);
        Pkce {
            verifier,
            challenge,
            state,
        }
    }

    pub fn is_well_formed(&self) -> bool {
        let len = self.verifier.len();
        (43..=128).contains(&len)
            && self
                .verifier
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~'))
    }
}

pub fn s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

#[derive(Debug, Clone)]
pub struct OAuthClientConfig {
    pub authorize_endpoint: String,
    pub token_endpoint: String,
    pub client_id: String,
    pub scopes: String,
    pub redirect_uri: String,
}

impl OAuthClientConfig {
    pub fn google(client_id: &str) -> OAuthClientConfig {
        OAuthClientConfig {
            authorize_endpoint: GOOGLE_AUTHORIZE.to_string(),
            token_endpoint: GOOGLE_TOKEN.to_string(),
            client_id: client_id.to_string(),
            scopes: GOOGLE_SCOPE.to_string(),
            redirect_uri: DEFAULT_REDIRECT_URI.to_string(),
        }
    }

    pub fn onedrive(client_id: &str) -> OAuthClientConfig {
        OAuthClientConfig {
            authorize_endpoint: ONEDRIVE_AUTHORIZE.to_string(),
            token_endpoint: ONEDRIVE_TOKEN.to_string(),
            client_id: client_id.to_string(),
            scopes: ONEDRIVE_SCOPE.to_string(),
            redirect_uri: DEFAULT_REDIRECT_URI.to_string(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.client_id.trim().is_empty() {
            return Err(KdError::invalid(
                "OAuth client id is not configured for this build",
            ));
        }
        Url::parse(&self.authorize_endpoint)?;
        Url::parse(&self.token_endpoint)?;
        Url::parse(&self.redirect_uri)?;
        Ok(())
    }
}

/// Build the authorize URL the host opens in the system browser.
pub fn authorize_url(config: &OAuthClientConfig, pkce: &Pkce) -> Result<String> {
    config.validate()?;
    if !pkce.is_well_formed() {
        return Err(KdError::internal(
            "PKCE verifier is not RFC 7636 conformant",
        ));
    }
    let mut url = Url::parse(&config.authorize_endpoint)?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &config.client_id)
        .append_pair("redirect_uri", &config.redirect_uri)
        .append_pair("scope", &config.scopes)
        .append_pair("state", &pkce.state)
        .append_pair("code_challenge", &pkce.challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent");
    Ok(url.to_string())
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OAuthErrorBody {
    #[serde(default)]
    error: String,
    #[serde(default)]
    error_description: Option<String>,
}

fn token_error(status: StatusCode, body: &str) -> KdError {
    let parsed: Option<OAuthErrorBody> = serde_json::from_str(body).ok();
    let detail = parsed
        .as_ref()
        .map(|e| {
            let desc = e.error_description.clone().unwrap_or_default();
            format!("{} {}", e.error, desc).trim().to_string()
        })
        .unwrap_or_else(|| body.chars().take(120).collect());
    if status == StatusCode::BAD_REQUEST || status == StatusCode::UNAUTHORIZED {
        KdError::auth(format!("token endpoint rejected the grant: {detail}"))
    } else {
        KdError::network(format!("token endpoint returned {status}: {detail}"))
    }
}

fn to_credential(response: TokenResponse, config: &OAuthClientConfig) -> OAuthCredential {
    OAuthCredential {
        access_token: response.access_token,
        refresh_token: response.refresh_token,
        expires_at: response.expires_in.map(|seconds| now_ms() + seconds * 1000),
        token_endpoint: config.token_endpoint.clone(),
        client_id: config.client_id.clone(),
        scope: response.scope.unwrap_or_else(|| config.scopes.clone()),
    }
}

/// Exchange an authorization code for tokens. `state` is verified by the caller
/// against the value stored at `authorize_url` time.
pub fn exchange_code(
    config: &OAuthClientConfig,
    pkce: &Pkce,
    code: &str,
) -> Result<OAuthCredential> {
    config.validate()?;
    if code.trim().is_empty() {
        return Err(KdError::invalid("authorization code is empty"));
    }
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()?;
    let response = client
        .post(&config.token_endpoint)
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", config.client_id.as_str()),
            ("redirect_uri", config.redirect_uri.as_str()),
            ("code_verifier", pkce.verifier.as_str()),
        ])
        .send()?;
    let status = response.status();
    let body = response.text()?;
    if !status.is_success() {
        return Err(token_error(status, &body));
    }
    let token: TokenResponse = serde_json::from_str(&body)
        .map_err(|err| KdError::auth(format!("token response is malformed: {err}")))?;
    Ok(to_credential(token, config))
}

/// Refresh an access token. `invalid_grant` maps to `KD_E_AUTH_REQUIRED`.
pub fn refresh_access_token(
    config: &OAuthClientConfig,
    refresh_token: &str,
) -> Result<OAuthCredential> {
    config.validate()?;
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()?;
    let response = client
        .post(&config.token_endpoint)
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", config.client_id.as_str()),
        ])
        .send()?;
    let status = response.status();
    let body = response.text()?;
    if !status.is_success() {
        return Err(token_error(status, &body));
    }
    let token: TokenResponse = serde_json::from_str(&body)
        .map_err(|err| KdError::auth(format!("refresh response is malformed: {err}")))?;
    Ok(to_credential(token, config))
}

/// Extract the `code` and `state` query parameters from the redirect URL.
pub fn parse_redirect(redirect_url: &str) -> Result<(String, String)> {
    let url = Url::parse(redirect_url)?;
    let mut code = None;
    let mut state = None;
    let mut error = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "code" => code = Some(value.to_string()),
            "state" => state = Some(value.to_string()),
            "error" => error = Some(value.to_string()),
            _ => {}
        }
    }
    if let Some(error) = error {
        return Err(KdError::auth(format!("authorization denied: {error}")));
    }
    match (code, state) {
        (Some(code), Some(state)) => Ok((code, state)),
        _ => Err(KdError::invalid(
            "redirect URL is missing the code or state parameter",
        )),
    }
}

/// Resolve the Google client id from the environment. Public clients are not
/// secrets; the id is supplied by the host app at build or run time.
pub fn google_client_id() -> Option<String> {
    std::env::var("KYLINDRIVER_GOOGLE_CLIENT_ID")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| option_env!("KYLINDRIVER_GOOGLE_CLIENT_ID").map(str::to_string))
        .filter(|v| !v.trim().is_empty())
}

#[derive(Debug, Deserialize)]
struct DriveFile {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(rename = "mimeType", default)]
    mime_type: Option<String>,
    #[serde(rename = "md5Checksum", default)]
    md5: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    size: Option<String>,
    /// Drive's HTTP entity tag, used for conditional `If-Match` requests.
    #[serde(default)]
    etag: Option<String>,
}

impl DriveFile {
    fn is_dir(&self) -> bool {
        self.mime_type.as_deref() == Some("application/vnd.google-apps.folder")
    }

    fn marker(&self) -> Option<String> {
        match (&self.md5, &self.version) {
            (Some(md5), Some(version)) => Some(format!("{md5}:{version}")),
            (Some(md5), None) => Some(md5.clone()),
            (None, Some(version)) => Some(version.clone()),
            (None, None) => None,
        }
    }
}

#[derive(Debug, Deserialize)]
struct DriveList {
    #[serde(default)]
    files: Vec<DriveFile>,
    #[serde(rename = "nextPageToken", default)]
    next_page_token: Option<String>,
}

/// Google Drive connector over the REST v3 API (`drive.file` scope).
pub struct GoogleDriveConnector {
    client: Client,
    access_token: String,
    api_base: String,
    upload_base: String,
}

impl GoogleDriveConnector {
    pub fn new(access_token: &str) -> Result<GoogleDriveConnector> {
        if access_token.trim().is_empty() {
            return Err(KdError::auth("Google Drive access token is empty"));
        }
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            .build()?;
        Ok(GoogleDriveConnector {
            client,
            access_token: access_token.to_string(),
            api_base: GOOGLE_API.to_string(),
            upload_base: GOOGLE_UPLOAD.to_string(),
        })
    }

    /// Test hook: point the connector at a fake Drive endpoint.
    pub fn with_endpoints(mut self, api_base: &str, upload_base: &str) -> GoogleDriveConnector {
        self.api_base = api_base.trim_end_matches('/').to_string();
        self.upload_base = upload_base.trim_end_matches('/').to_string();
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

    fn escape_query(value: &str) -> String {
        value.replace('\\', "\\\\").replace('\'', "\\'")
    }

    fn find_child(&self, parent: &str, name: &str) -> Result<Option<DriveFile>> {
        let query = format!(
            "'{}' in parents and name = '{}' and trashed = false",
            Self::escape_query(parent),
            Self::escape_query(name)
        );
        let response = self
            .auth(self.client.get(format!("{}/files", self.api_base)).query(&[
                ("q", query.as_str()),
                (
                    "fields",
                    "files(id,name,mimeType,md5Checksum,version,size,etag)",
                ),
            ]))
            .send()?;
        let status = response.status();
        if !status.is_success() {
            return Err(self.map_error(status, "files.list"));
        }
        let list: DriveList = response.json()?;
        Ok(list.files.into_iter().next())
    }

    fn resolve(&self, path: &str, create_folders: bool) -> Result<Option<DriveFile>> {
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return Ok(Some(DriveFile {
                id: "root".into(),
                name: Some(String::new()),
                mime_type: Some("application/vnd.google-apps.folder".into()),
                md5: None,
                version: None,
                size: None,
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
                None if create_folders && !last => {
                    let created = self.create_folder(&parent, segment)?;
                    parent = created.id;
                }
                None => return Ok(None),
            }
        }
        Ok(None)
    }

    fn create_folder(&self, parent: &str, name: &str) -> Result<DriveFile> {
        let body = serde_json::json!({
            "name": name,
            "mimeType": "application/vnd.google-apps.folder",
            "parents": [parent],
        });
        let response = self
            .auth(
                self.client
                    .post(format!("{}/files", self.api_base))
                    .query(&[("fields", "id,name,mimeType,md5Checksum,version,size")])
                    .json(&body),
            )
            .send()?;
        let status = response.status();
        if !status.is_success() {
            return Err(self.map_error(status, "files.create(folder)"));
        }
        Ok(response.json()?)
    }

    fn metadata(&self, id: &str) -> Result<DriveFile> {
        let response = self
            .auth(
                self.client
                    .get(format!("{}/files/{id}", self.api_base))
                    .query(&[("fields", "id,name,mimeType,md5Checksum,version,size")]),
            )
            .send()?;
        let status = response.status();
        if !status.is_success() {
            return Err(self.map_error(status, "files.get"));
        }
        Ok(response.json()?)
    }
}

impl Connector for GoogleDriveConnector {
    fn kind(&self) -> &'static str {
        "google_drive"
    }

    fn probe(&self) -> Result<ProbeInfo> {
        let response = self
            .auth(
                self.client
                    .get(format!("{}/about", self.api_base))
                    .query(&[("fields", "user(displayName)")]),
            )
            .send();
        match response {
            Ok(response) if response.status().is_success() => Ok(ProbeInfo {
                kind: "google_drive".into(),
                label: "Google Drive".into(),
                available: true,
                detail: "authorized".into(),
            }),
            Ok(response) if response.status() == StatusCode::UNAUTHORIZED => Ok(ProbeInfo {
                kind: "google_drive".into(),
                label: "Google Drive".into(),
                available: true,
                detail: "reachable; sign-in required".into(),
            }),
            Ok(response) => Ok(ProbeInfo {
                kind: "google_drive".into(),
                label: "Google Drive".into(),
                available: false,
                detail: format!("server returned {}", response.status()),
            }),
            Err(err) => Ok(ProbeInfo {
                kind: "google_drive".into(),
                label: "Google Drive".into(),
                available: false,
                detail: format!("unreachable: {err}"),
            }),
        }
    }

    fn list(&self, prefix: &str, cursor: Option<&str>) -> Result<Page> {
        let folder = match self.resolve(prefix, false)? {
            Some(folder) => folder,
            None => return Ok(Page::empty()),
        };
        let query = format!(
            "'{}' in parents and trashed = false",
            Self::escape_query(&folder.id)
        );
        let mut request = self.auth(self.client.get(format!("{}/files", self.api_base)).query(&[
            ("q", query.as_str()),
            (
                "fields",
                "nextPageToken,files(id,name,mimeType,md5Checksum,version,size)",
            ),
            ("pageSize", "1000"),
        ]));
        if let Some(token) = cursor {
            request = request.query(&[("pageToken", token)]);
        }
        let response = request.send()?;
        let status = response.status();
        if !status.is_success() {
            return Err(self.map_error(status, "files.list"));
        }
        let list: DriveList = response.json()?;
        let prefix_clean = prefix.trim_matches('/');
        let entries = list
            .files
            .into_iter()
            .map(|file| {
                let name = file.name.clone().unwrap_or_default();
                let path = if prefix_clean.is_empty() {
                    name
                } else {
                    format!("{prefix_clean}/{name}")
                };
                let marker = file.marker();
                let size = file.size.as_ref().and_then(|s| s.parse().ok()).unwrap_or(0);
                let is_dir = file.is_dir();
                RemoteEntry {
                    path,
                    marker,
                    mtime: None,
                    size,
                    is_dir,
                }
            })
            .collect();
        Ok(Page {
            entries,
            next: list.next_page_token,
        })
    }

    fn read(&self, path: &str) -> Result<Vec<u8>> {
        let file = self
            .resolve(path, false)?
            .ok_or_else(|| KdError::not_found(format!("{path}: not found")))?;
        let response = self
            .auth(
                self.client
                    .get(format!("{}/files/{}/", self.api_base, file.id))
                    .query(&[("alt", "media")]),
            )
            .send()?;
        let status = response.status();
        if !status.is_success() {
            return Err(self.map_error(status, "files.get(media)"));
        }
        Ok(response.bytes()?.to_vec())
    }

    fn write(&self, path: &str, bytes: &[u8], expect: Option<&str>) -> Result<Option<String>> {
        let parent_path = path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        let name = path.rsplit('/').next().unwrap_or(path);
        if name.is_empty() {
            return Err(KdError::invalid("Google Drive path has no file name"));
        }
        let parent = self
            .resolve(parent_path, true)?
            .ok_or_else(|| KdError::not_found("parent folder could not be resolved"))?;

        let existing = self.find_child(&parent.id, name)?;
        let file_id = match existing {
            Some(file) => {
                if let (Some(expected), Some(actual)) = (expect, file.marker()) {
                    if expected != actual {
                        return Err(KdError::stale(format!("{path}: remote changed")));
                    }
                }
                file.id
            }
            None => {
                let body = serde_json::json!({ "name": name, "parents": [parent.id] });
                let response = self
                    .auth(
                        self.client
                            .post(format!("{}/files", self.api_base))
                            .query(&[("fields", "id")])
                            .json(&body),
                    )
                    .send()?;
                let status = response.status();
                if !status.is_success() {
                    return Err(self.map_error(status, "files.create"));
                }
                let created: DriveFile = response.json()?;
                created.id
            }
        };

        let response = self
            .auth(
                self.client
                    .patch(format!(
                        "{}/files/{}?uploadType=media",
                        self.upload_base, file_id
                    ))
                    .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
                    .body(bytes.to_vec()),
            )
            .send()?;
        let status = response.status();
        if status == StatusCode::PRECONDITION_FAILED {
            return Err(KdError::stale(format!("{path}: remote changed")));
        }
        if !status.is_success() {
            return Err(self.map_error(status, "files.update"));
        }
        let updated = self.metadata(&file_id)?;
        Ok(updated.marker())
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
        let response = self
            .auth(
                self.client
                    .delete(format!("{}/files/{}", self.api_base, file.id)),
            )
            .send()?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(());
        }
        if !status.is_success() {
            return Err(self.map_error(status, "files.delete"));
        }
        Ok(())
    }

    /// Opens a Drive resumable-upload session (`uploadType=resumable`). The
    /// `Location` header is the session URI replayed by every `write_chunk`.
    fn begin_chunked(&self, path: &str, total: u64, expect: Option<&str>) -> Result<ChunkSession> {
        let parent_path = path.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        let name = path.rsplit('/').next().unwrap_or(path);
        if name.is_empty() {
            return Err(KdError::invalid("Google Drive path has no file name"));
        }
        let parent = self
            .resolve(parent_path, true)?
            .ok_or_else(|| KdError::not_found("parent folder could not be resolved"))?;
        let existing = self.find_child(&parent.id, name)?;
        if let Some(expected) = expect {
            // The caller expected a specific remote version; an absent or
            // different file means a peer already changed it.
            match &existing {
                Some(file) if file.marker().as_deref() == Some(expected) => {}
                Some(_) => return Err(KdError::stale(format!("{path}: remote changed"))),
                None => {
                    return Err(KdError::stale(format!(
                        "{path}: expected remote marker {expected} but the file is missing"
                    )))
                }
            }
        }
        let mut session = chunk_plan(path, total, GOOGLE_CHUNK_SIZE)?;

        let body = match &existing {
            Some(_) => serde_json::json!({ "name": name }),
            None => serde_json::json!({ "name": name, "parents": [parent.id] }),
        };
        let request = match &existing {
            Some(file) => {
                let request = self.client.patch(format!(
                    "{}/files/{}?uploadType=resumable",
                    self.upload_base, file.id
                ));
                // Drive's If-Match takes the entity tag, not the SDK's composite
                // md5:version marker.
                match file.etag.as_deref() {
                    Some(etag) => request.header("If-Match", etag),
                    None => request,
                }
            }
            None => self
                .client
                .post(format!("{}/files?uploadType=resumable", self.upload_base)),
        };
        let response = self
            .auth(
                request
                    .header("X-Upload-Content-Type", "application/octet-stream")
                    .header("X-Upload-Content-Length", total.to_string())
                    .header(CONTENT_TYPE, "application/json; charset=UTF-8")
                    .json(&body),
            )
            .send()?;
        let status = response.status();
        if status == StatusCode::PRECONDITION_FAILED {
            return Err(KdError::stale(format!("{path}: remote changed")));
        }
        if !status.is_success() {
            return Err(self.map_error(status, "files.create(resumable)"));
        }
        let location = response
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .ok_or_else(|| {
                KdError::network("Google Drive did not return a resumable session URL")
            })?;
        session.session_ref = location;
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
        let response = self
            .client
            .put(&session.session_ref)
            .bearer_auth(&self.access_token)
            .header(
                "Content-Range",
                content_range(start, end, session.total_size as u64),
            )
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(bytes.to_vec())
            .send()?;
        let status = response.status();
        // 308 Resume Incomplete means the part landed but the object is not
        // committed yet; 200/201 means this was the final part.
        if status.is_success() || status.as_u16() == 308 {
            return Ok(());
        }
        if status == StatusCode::NOT_FOUND || status.as_u16() == 410 {
            return Err(KdError::network(
                "Google Drive resumable session expired; restart the upload",
            ));
        }
        Err(self.map_error(status, "files.update(resumable)"))
    }

    fn finish_chunked(
        &self,
        session: &ChunkSession,
        expect: Option<&str>,
    ) -> Result<Option<String>> {
        let file = self.resolve(&session.path, false)?.ok_or_else(|| {
            KdError::network(format!(
                "{}: resumable upload finished but Drive does not expose the file yet",
                session.path
            ))
        })?;
        if let Some(size) = file.size.as_deref().and_then(|s| s.parse::<u64>().ok()) {
            if size != session.total_size as u64 {
                return Err(KdError::network(format!(
                    "{}: Drive reports {size} of {} bytes",
                    session.path, session.total_size
                )));
            }
        }
        if let (Some(expected), Some(actual)) = (expect, file.marker()) {
            if expected != actual {
                return Err(KdError::stale(format!("{}: remote changed", session.path)));
            }
        }
        Ok(file.marker())
    }

    fn abort_chunked(&self, session: &ChunkSession) -> Result<()> {
        if session.session_ref.is_empty() {
            return Ok(());
        }
        let _ = self
            .client
            .delete(&session.session_ref)
            .bearer_auth(&self.access_token)
            .send();
        Ok(())
    }
}

/// OneDrive (Microsoft Graph, app-folder scope) connector (tech_design.md §3.5).
///
/// Uses the `Files.ReadWrite.AppFolder` scope so all objects live under the
/// app's `/Apps/KylinDriver` folder; `special/approot` addresses that root and
/// Graph auto-creates intermediate folders on upload. The connector only needs
/// the bearer access token from the PKCE core.
pub const ONEDRIVE_AUTHORIZE: &str =
    "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";
pub const ONEDRIVE_TOKEN: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/token";
pub const ONEDRIVE_SCOPE: &str = "Files.ReadWrite.AppFolder offline_access";
pub const ONEDRIVE_GRAPH: &str = "https://graph.microsoft.com/v1.0";

pub fn onedrive_client_id() -> Option<String> {
    std::env::var("KYLINDRIVER_ONEDRIVE_CLIENT_ID")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| option_env!("KYLINDRIVER_ONEDRIVE_CLIENT_ID").map(str::to_string))
        .filter(|v| !v.trim().is_empty())
}

/// Split a stored OneDrive marker (`"{cTag}|{eTag}"`) into the eTag used for the
/// `If-Match` header. Graph compares the immutable eTag on conditional writes,
/// not the mutable cTag, so the eTag is stored after the `|` separator.
fn onedrive_if_match(marker: &str) -> Option<String> {
    marker.split_once('|').map(|(_, e)| e.to_string())
}

#[derive(Debug, Deserialize)]
struct OdItem {
    #[serde(default)]
    #[allow(dead_code)]
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    size: Option<i64>,
    #[serde(rename = "eTag", default)]
    e_tag: Option<String>,
    #[serde(rename = "cTag", default)]
    c_tag: Option<String>,
    #[serde(rename = "file", default)]
    #[allow(dead_code)]
    file: Option<serde_json::Value>,
    #[serde(rename = "folder", default)]
    folder: Option<serde_json::Value>,
}

impl OdItem {
    fn is_dir(&self) -> bool {
        self.folder.is_some()
    }

    /// Stored marker is `"{cTag}|{eTag}"`: the cTag (content version, the LWW
    /// comparison key) comes first and the eTag (immutable, for `If-Match`)
    /// second. Both keep their original quoting so the eTag can be replayed
    /// verbatim. Ordering the content version first means `Lww::decide`, which
    /// compares the part before `|`, treats a metadata-only remote change as
    /// "unchanged" and keeps the local copy.
    fn marker(&self) -> Option<String> {
        let c = self.c_tag.as_deref().unwrap_or("");
        let e = self.e_tag.as_deref().unwrap_or("");
        if c.is_empty() && e.is_empty() {
            None
        } else {
            Some(format!("{c}|{e}"))
        }
    }
}

#[derive(Debug, Deserialize)]
struct OdList {
    #[serde(default)]
    value: Vec<OdItem>,
    #[serde(rename = "@odata.nextLink", default)]
    next_link: Option<String>,
}

pub struct OneDriveConnector {
    client: Client,
    access_token: String,
    base: String,
}

impl OneDriveConnector {
    pub fn new(access_token: &str) -> Result<OneDriveConnector> {
        if access_token.trim().is_empty() {
            return Err(KdError::auth("OneDrive access token is empty"));
        }
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            .build()?;
        Ok(OneDriveConnector {
            client,
            access_token: access_token.to_string(),
            base: ONEDRIVE_GRAPH.to_string(),
        })
    }

    /// Test hook: point the connector at a fake Graph endpoint.
    pub fn with_base(mut self, base: &str) -> OneDriveConnector {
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

    /// Build the Graph addressable path for an app-folder-relative path.
    ///
    /// Every segment is percent-encoded (Graph treats `#`/`?`/space as
    /// fragment/query/separator otherwise); the `:/` … `:` delimiters stay
    /// literal. `..` segments are rejected as defense-in-depth even though the
    /// API boundary already normalizes paths.
    fn item_path(&self, path: &str) -> Result<String> {
        let clean = path.trim_matches('/');
        if clean.split('/').any(|seg| seg == "..") {
            return Err(KdError::invalid("path traversal is not allowed"));
        }
        if clean.is_empty() {
            return Ok("special/approot".to_string());
        }
        let encoded: Vec<String> = clean
            .split('/')
            .map(|seg| utf8_percent_encode(seg, &ONEDRIVE_PATH_SET).to_string())
            .collect();
        Ok(format!("special/approot:/{}:", encoded.join("/")))
    }
}

impl Connector for OneDriveConnector {
    fn kind(&self) -> &'static str {
        "onedrive"
    }

    fn probe(&self) -> Result<ProbeInfo> {
        let response = self
            .auth(
                self.client
                    .get(format!("{}/me/drive/{}", self.base, self.item_path("")?)),
            )
            .send();
        match response {
            Ok(response) if response.status().is_success() => Ok(ProbeInfo {
                kind: "onedrive".into(),
                label: "Microsoft OneDrive".into(),
                available: true,
                detail: "authorized".into(),
            }),
            Ok(response) if response.status() == StatusCode::UNAUTHORIZED => Ok(ProbeInfo {
                kind: "onedrive".into(),
                label: "Microsoft OneDrive".into(),
                available: false,
                detail: "reachable; sign-in required".into(),
            }),
            Ok(response) => Ok(ProbeInfo {
                kind: "onedrive".into(),
                label: "Microsoft OneDrive".into(),
                available: false,
                detail: format!("server returned {}", response.status()),
            }),
            Err(err) => Ok(ProbeInfo {
                kind: "onedrive".into(),
                label: "Microsoft OneDrive".into(),
                available: false,
                detail: format!("unreachable: {err}"),
            }),
        }
    }

    fn list(&self, prefix: &str, cursor: Option<&str>) -> Result<Page> {
        let prefix_clean = prefix.trim_matches('/');
        let url = match cursor {
            Some(link) => link.to_string(),
            None => format!(
                "{}/me/drive/{}/children",
                self.base,
                self.item_path(prefix_clean)?
            ),
        };
        let response = self.auth(self.client.get(&url)).send()?;
        let status = response.status();
        if !status.is_success() {
            return Err(self.map_error(status, "children.list"));
        }
        let list: OdList = response.json()?;
        let entries = list
            .value
            .into_iter()
            .map(|item| {
                let name = item.name.clone().unwrap_or_default();
                let path = if prefix_clean.is_empty() {
                    name
                } else {
                    format!("{prefix_clean}/{name}")
                };
                RemoteEntry {
                    path,
                    marker: item.marker(),
                    mtime: None,
                    size: item.size.unwrap_or(0),
                    is_dir: item.is_dir(),
                }
            })
            .collect();
        Ok(Page {
            entries,
            next: list.next_link,
        })
    }

    fn read(&self, path: &str) -> Result<Vec<u8>> {
        let response = self
            .auth(self.client.get(format!(
                "{}/me/drive/{}/content",
                self.base,
                self.item_path(path)?
            )))
            .send()?;
        let status = response.status();
        if !status.is_success() {
            return Err(self.map_error(status, "item.get(content)"));
        }
        Ok(response.bytes()?.to_vec())
    }

    fn write(&self, path: &str, bytes: &[u8], expect: Option<&str>) -> Result<Option<String>> {
        if path.rsplit('/').next().unwrap_or(path).is_empty() {
            return Err(KdError::invalid("OneDrive path has no file name"));
        }
        let mut request = self
            .auth(self.client.put(format!(
                "{}/me/drive/{}/content",
                self.base,
                self.item_path(path)?
            )))
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(bytes.to_vec());
        if let Some(marker) = expect {
            if let Some(etag) = onedrive_if_match(marker) {
                request = request.header(reqwest::header::IF_MATCH, etag);
            }
        }
        let response = request.send()?;
        let status = response.status();
        if status == StatusCode::PRECONDITION_FAILED {
            return Err(KdError::stale(format!("{path}: remote changed")));
        }
        if !status.is_success() {
            return Err(self.map_error(status, "item.put(content)"));
        }
        let item: OdItem = response.json()?;
        Ok(item.marker())
    }

    fn delete(&self, path: &str, expect: Option<&str>) -> Result<()> {
        let mut request = self.auth(self.client.delete(format!(
            "{}/me/drive/{}",
            self.base,
            self.item_path(path)?
        )));
        if let Some(marker) = expect {
            if let Some(etag) = onedrive_if_match(marker) {
                request = request.header(reqwest::header::IF_MATCH, etag);
            }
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
            return Err(self.map_error(status, "item.delete"));
        }
        Ok(())
    }

    /// Opens a Graph upload session so large files can be sent in 320 KiB
    /// multiples and resumed after a transport failure.
    fn begin_chunked(&self, path: &str, total: u64, expect: Option<&str>) -> Result<ChunkSession> {
        if path.rsplit('/').next().unwrap_or(path).is_empty() {
            return Err(KdError::invalid("OneDrive path has no file name"));
        }
        if let Some(expected) = expect {
            // createUploadSession has no If-Match, so check the current version
            // before opening a session that would otherwise replace it blindly.
            let response = self
                .auth(
                    self.client
                        .get(format!("{}/me/drive/{}", self.base, self.item_path(path)?)),
                )
                .send()?;
            let status = response.status();
            if status == StatusCode::NOT_FOUND {
                return Err(KdError::stale(format!(
                    "{path}: expected remote marker {expected} but the file is missing"
                )));
            }
            if !status.is_success() {
                return Err(self.map_error(status, "item.get(pre-upload)"));
            }
            let item: OdItem = response.json()?;
            if item.marker().as_deref() != Some(expected) {
                return Err(KdError::stale(format!("{path}: remote changed")));
            }
        }
        let mut session = chunk_plan(path, total, ONEDRIVE_CHUNK_SIZE)?;
        let body = serde_json::json!({
            "item": { "@microsoft.graph.conflictBehavior": "replace" }
        });
        let response = self
            .auth(
                self.client
                    .post(format!(
                        "{}/me/drive/{}/createUploadSession",
                        self.base,
                        self.item_path(path)?
                    ))
                    .header(CONTENT_TYPE, "application/json")
                    .json(&body),
            )
            .send()?;
        let status = response.status();
        if !status.is_success() {
            return Err(self.map_error(status, "item.createUploadSession"));
        }
        let reply: UploadSession = response.json()?;
        if reply.upload_url.trim().is_empty() {
            return Err(KdError::network(
                "OneDrive did not return an upload session URL",
            ));
        }
        session.session_ref = reply.upload_url;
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
        let response = self
            .client
            .put(&session.session_ref)
            .header(
                "Content-Range",
                content_range(start, end, session.total_size as u64),
            )
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(bytes.to_vec())
            .send()?;
        let status = response.status();
        // 202 Accepted means the range landed and more parts are expected.
        if status == StatusCode::OK
            || status == StatusCode::CREATED
            || status == StatusCode::ACCEPTED
        {
            return Ok(());
        }
        if status == StatusCode::NOT_FOUND || status.as_u16() == 410 {
            return Err(KdError::network(
                "OneDrive upload session expired; restart the upload",
            ));
        }
        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            // Graph refused the range because the session already holds it; the
            // caller must open a fresh session (`upload_chunked(restart = true)`).
            return Err(KdError::network(
                "OneDrive rejected the chunk range; restart the upload",
            ));
        }
        Err(self.map_error(status, "item.put(range)"))
    }

    fn finish_chunked(
        &self,
        session: &ChunkSession,
        expect: Option<&str>,
    ) -> Result<Option<String>> {
        let response = self
            .auth(self.client.get(format!(
                "{}/me/drive/{}",
                self.base,
                self.item_path(&session.path)?
            )))
            .send()?;
        let status = response.status();
        if !status.is_success() {
            return Err(self.map_error(status, "item.get(after upload)"));
        }
        let item: OdItem = response.json()?;
        let size = item.size.unwrap_or(-1);
        if size >= 0 && size as u64 != session.total_size as u64 {
            return Err(KdError::network(format!(
                "{}: OneDrive reports {size} of {} bytes",
                session.path, session.total_size
            )));
        }
        if let (Some(expected), Some(actual)) = (expect, item.marker()) {
            if expected != actual {
                return Err(KdError::stale(format!("{}: remote changed", session.path)));
            }
        }
        Ok(item.marker())
    }

    fn abort_chunked(&self, session: &ChunkSession) -> Result<()> {
        if session.session_ref.is_empty() {
            return Ok(());
        }
        let _ = self.client.delete(&session.session_ref).send();
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
struct UploadSession {
    #[serde(rename = "uploadUrl")]
    upload_url: String,
}

#[cfg(test)]
mod onedrive_tests {
    use super::*;

    #[test]
    fn item_path_root_and_nested() {
        let c = OneDriveConnector::new("tok").unwrap();
        assert_eq!(c.item_path("").unwrap(), "special/approot");
        assert_eq!(
            c.item_path("notes/a.txt").unwrap(),
            "special/approot:/notes/a.txt:"
        );
        assert_eq!(c.item_path("/notes/").unwrap(), "special/approot:/notes:");
        // spaces and reserved chars are percent-encoded; delimiters stay literal
        assert_eq!(
            c.item_path("my file #1?.txt").unwrap(),
            "special/approot:/my%20file%20%231%3F.txt:"
        );
        assert!(c.item_path("../escape").is_err());
    }

    #[test]
    fn marker_is_composite_etag_then_ctag() {
        let item = OdItem {
            id: "1".into(),
            name: Some("a.txt".into()),
            size: Some(10),
            e_tag: Some("\"e1\"".into()),
            c_tag: Some("\"c1\"".into()),
            file: Some(serde_json::Value::Null),
            folder: None,
        };
        assert_eq!(item.marker(), Some("\"c1\"|\"e1\"".to_string()));
        assert_eq!(
            onedrive_if_match(&item.marker().unwrap()),
            Some("\"e1\"".to_string())
        );
        let item2 = OdItem {
            c_tag: None,
            e_tag: Some("\"e2\"".into()),
            ..item
        };
        assert_eq!(item2.marker(), Some("|\"e2\"".to_string()));
        assert_eq!(
            onedrive_if_match(&item2.marker().unwrap()),
            Some("\"e2\"".to_string())
        );
    }
}

/// Descriptor lookup used by the chooser path.
pub fn google_descriptor() -> Option<&'static KindInfo> {
    crate::connector::kind_info("google_drive")
}

/// Descriptor lookup used by the chooser path.
pub fn onedrive_descriptor() -> Option<&'static KindInfo> {
    crate::connector::kind_info("onedrive")
}

/// Serialize an OAuth credential for the secure store.
#[derive(Debug, Serialize, Deserialize)]
pub struct StoredOAuth {
    pub credential: OAuthCredential,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::KdCode;

    #[test]
    fn rfc7636_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            s256_challenge(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn generated_pkce_is_well_formed() {
        for _ in 0..20 {
            let pkce = Pkce::generate();
            assert!(
                pkce.is_well_formed(),
                "verifier len={}",
                pkce.verifier.len()
            );
            assert_eq!(pkce.challenge, s256_challenge(&pkce.verifier));
            assert!(pkce.state.len() >= 32);
        }
    }

    #[test]
    fn authorize_url_contains_pkce_parameters() {
        let config = OAuthClientConfig::google("test-client-id");
        let pkce = Pkce::generate();
        let url = authorize_url(&config, &pkce).unwrap();
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains(&format!("code_challenge={}", pkce.challenge)));
        assert!(url.contains(&format!("state={}", pkce.state)));
        assert!(url.contains("drive.file"));
        assert!(!url.contains("client_secret"));
    }

    #[test]
    fn empty_client_id_is_rejected() {
        let config = OAuthClientConfig::google("");
        let pkce = Pkce::generate();
        assert_eq!(
            authorize_url(&config, &pkce).unwrap_err().code,
            KdCode::InvalidArg
        );
    }

    #[test]
    fn redirect_parsing() {
        let (code, state) =
            parse_redirect("http://127.0.0.1:53682/callback?code=abc&state=xyz").unwrap();
        assert_eq!(code, "abc");
        assert_eq!(state, "xyz");
        assert!(parse_redirect("http://127.0.0.1:53682/callback?error=access_denied").is_err());
        assert!(parse_redirect("http://127.0.0.1:53682/callback").is_err());
    }
}
