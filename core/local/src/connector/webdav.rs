//! WebDAV connector (tech_design.md §3.4).
//!
//! Supported: PROPFIND Depth 1 list, GET/PUT/DELETE, MKCOL parent creation,
//! HEAD marker refresh, Basic **and Digest** auth over TLS, `If-Match`
//! optimistic writes, and resumable uploads staged under `.kylindriver-staging/`.
//! Digest (RFC 7616) covers `MD5` / `SHA-256` with `qop=auth`
//! or no `qop`; an `*-sess` algorithm or `qop=auth-int` is reported as
//! `KD_E_UNSUPPORTED` instead of silently sending a Basic header.

use crate::connector::{
    chunk_plan, chunk_range, is_staging_path, staged_part_path, ChunkSession, Connector,
};
use crate::error::{KdCode, KdError, Result};
use crate::model::{now_ms, Page, ProbeInfo, RemoteEntry};
use percent_encoding::percent_decode_str;
use reqwest::blocking::{Client, Response};
use reqwest::header::{AUTHORIZATION, ETAG, LAST_MODIFIED, WWW_AUTHENTICATE};
use reqwest::{Method, StatusCode};
use std::sync::Mutex;
use std::time::Duration;
use url::Url;

/// WebDAV has no standard resumable-session protocol, so chunked uploads stage
/// each part as a sibling resource and commit with one final PUT.
const WEBDAV_CHUNK_SIZE: u64 = 8 * 1024 * 1024;

const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:">
  <d:prop>
    <d:resourcetype/>
    <d:getetag/>
    <d:getlastmodified/>
    <d:getcontentlength/>
  </d:prop>
</d:propfind>"#;

#[derive(Debug)]
pub struct WebDavConnector {
    client: Client,
    base: Url,
    username: String,
    password: String,
    /// Digest challenge cached after the first 401, with its nonce counter.
    digest: Mutex<Option<DigestChallenge>>,
}

impl WebDavConnector {
    pub fn new(endpoint: &str, username: &str, password: &str) -> Result<WebDavConnector> {
        let mut base = Url::parse(endpoint)?;
        if base.scheme() != "http" && base.scheme() != "https" {
            return Err(KdError::invalid("WebDAV endpoint must be http(s)"));
        }
        // Basic auth is only safe over TLS. Loopback is exempt so local test
        // servers and on-device development work without a certificate.
        let loopback = matches!(
            base.host_str(),
            Some("127.0.0.1") | Some("localhost") | Some("::1")
        );
        if base.scheme() == "http" && !loopback {
            return Err(KdError::invalid(
                "WebDAV endpoint must use https; Basic credentials are never sent in cleartext",
            ));
        }
        if !base.path().ends_with('/') {
            let path = format!("{}/", base.path());
            base.set_path(&path);
        }
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()?;
        Ok(WebDavConnector {
            client,
            base,
            username: username.to_string(),
            password: password.to_string(),
            digest: Mutex::new(None),
        })
    }

    fn url_for(&self, path: &str) -> Result<Url> {
        let relative = path.trim_matches('/');
        if relative.contains('\0') {
            return Err(KdError::invalid("path contains a NUL byte"));
        }
        if relative
            .split('/')
            .any(|segment| segment == ".." || segment == ".")
        {
            return Err(KdError::invalid("path traversal is not allowed"));
        }
        let mut url = self.base.clone();
        // Build the path manually: `path_segments_mut().push()` keeps the
        // base's trailing empty segment and produces `/dav//a.txt`, which some
        // servers treat as a different collection.
        let base = url.path().trim_end_matches('/').to_string();
        let joined = format!("{}/{}", base, relative);
        url.set_path(&joined);
        // Defense in depth: the resolved request must stay inside the
        // configured collection even if `set_path` normalizes dot segments.
        let root = format!("{}/", base);
        if url.path() != root && !url.path().starts_with(&root) {
            return Err(KdError::invalid(
                "resolved URL escapes the configured WebDAV collection",
            ));
        }
        Ok(url)
    }

    fn build(
        &self,
        method: &Method,
        url: &Url,
        body: Option<&[u8]>,
        headers: &[(&str, &str)],
        authorization: Option<&str>,
    ) -> reqwest::blocking::RequestBuilder {
        let mut request = self.client.request(method.clone(), url.clone());
        match authorization {
            Some(value) => request = request.header(AUTHORIZATION, value),
            // No cached Digest challenge yet: try Basic, which is what most NAS
            // boxes accept. A 401 with a Digest header upgrades the session.
            None => request = request.basic_auth(&self.username, Some(&self.password)),
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        if let Some(bytes) = body {
            request = request.body(bytes.to_vec());
        }
        request
    }

    /// Send once, and transparently retry once when a Digest-only server answers
    /// 401: the challenge is cached, so later calls skip the Basic round trip.
    fn send(
        &self,
        method: Method,
        url: Url,
        body: Option<&[u8]>,
        headers: &[(&str, &str)],
    ) -> Result<Response> {
        let authorization = self.digest_header(&method, &url);
        let response = self
            .build(&method, &url, body, headers, authorization.as_deref())
            .send()?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return Ok(response);
        }
        let Some(challenge) = parse_digest_challenge(&response) else {
            return Ok(response);
        };
        if let Ok(mut guard) = self.digest.lock() {
            *guard = Some(challenge);
        }
        let authorization = self.digest_header(&method, &url);
        self.build(&method, &url, body, headers, authorization.as_deref())
            .send()
            .map_err(Into::into)
    }

    /// Build the `Authorization: Digest` value from the cached challenge, bumping
    /// the nonce counter. `None` means "no Digest challenge yet".
    fn digest_header(&self, method: &Method, url: &Url) -> Option<String> {
        let mut guard = self.digest.lock().ok()?;
        let challenge = guard.as_mut()?;
        challenge.nc = challenge.nc.wrapping_add(1);
        let uri = match url.query() {
            Some(query) => format!("{}?{}", url.path(), query),
            None => url.path().to_string(),
        };
        let cnonce = random_hex(16);
        let nc = format!("{:08x}", challenge.nc);
        let qop = challenge.qop.as_deref();
        let response = digest_response(
            challenge.algorithm,
            &self.username,
            &self.password,
            &challenge.realm,
            &challenge.nonce,
            &nc,
            &cnonce,
            method.as_str(),
            &uri,
            qop,
        );
        let mut header = format!(
            "Digest username=\"{}\", realm=\"{}\", nonce=\"{}\", uri=\"{}\", algorithm={}, response=\"{}\"",
            quoted(&self.username),
            quoted(&challenge.realm),
            quoted(&challenge.nonce),
            quoted(&uri),
            challenge.algorithm.name(),
            response
        );
        if let Some(qop) = qop {
            header.push_str(&format!(", qop={qop}, nc={nc}, cnonce=\"{cnonce}\""));
        }
        if let Some(opaque) = &challenge.opaque {
            header.push_str(&format!(", opaque=\"{}\"", quoted(opaque)));
        }
        Some(header)
    }

    /// Convert a server `<href>` into a path relative to the configured
    /// collection. Returns `None` for hrefs outside the collection or carrying
    /// traversal segments, so hostile server output is ignored instead of
    /// becoming a record or a write target.
    fn relative_path(&self, href: &str) -> Option<String> {
        let raw_path = if href.starts_with("http://") || href.starts_with("https://") {
            Url::parse(href)
                .map(|u| u.path().to_string())
                .unwrap_or_else(|_| href.to_string())
        } else {
            href.to_string()
        };
        let decoded = percent_decode_str(&raw_path)
            .decode_utf8_lossy()
            .to_string();
        // Compare against a decoded base so collections with spaces or
        // non-ASCII characters still match.
        let base = percent_decode_str(self.base.path())
            .decode_utf8_lossy()
            .to_string();
        let stripped = decoded.strip_prefix(&base)?;
        let mut parts = Vec::new();
        for part in stripped.split('/') {
            if part.is_empty() || part == "." {
                continue;
            }
            if part == ".." || part.contains('\0') || part.contains('\\') {
                return None;
            }
            parts.push(part);
        }
        Some(parts.join("/"))
    }

    fn map_response_error(&self, response: &Response, what: &str) -> KdError {
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            // Scan every header, like `parse_digest_challenge` does: a server may
            // advertise `Basic` first and `Digest` second.
            let digest_only = response
                .headers()
                .get_all(WWW_AUTHENTICATE)
                .iter()
                .filter_map(|value| value.to_str().ok())
                .any(|value| {
                    value
                        .trim()
                        .split(|c: char| c.is_ascii_whitespace())
                        .next()
                        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("digest"))
                });
            // Only blame the algorithm when the challenge could not be used at
            // all; with a cached challenge a second 401 means bad credentials.
            let digest_attempted = self
                .digest
                .lock()
                .map(|guard| guard.is_some())
                .unwrap_or(false);
            if digest_only && status == StatusCode::UNAUTHORIZED && !digest_attempted {
                return KdError::unsupported(
                    "server requires a Digest algorithm/qop this client does not implement (supported: MD5 or SHA-256 with qop=auth)",
                );
            }
            return KdError::auth(format!("{what}: authentication required"));
        }
        if status == StatusCode::NOT_FOUND {
            return KdError::not_found(format!("{what}: not found"));
        }
        if status == StatusCode::PRECONDITION_FAILED {
            return KdError::stale(format!("{what}: version marker mismatch"));
        }
        if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            return KdError::network(format!("{what}: server returned {status}"));
        }
        KdError::storage(format!("{what}: unexpected HTTP {status}"))
    }

    fn ensure_parents(&self, path: &str) -> Result<()> {
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if segments.len() <= 1 {
            return Ok(());
        }
        let mut current = String::new();
        for segment in &segments[..segments.len() - 1] {
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(segment);
            let url = self.url_for(&current)?;
            let response = self.send(Method::from_bytes(b"MKCOL").unwrap(), url, None, &[])?;
            let status = response.status();
            // 201 created, 405 already exists, 301/302 redirect, 200 some servers.
            if !(status.is_success()
                || status == StatusCode::METHOD_NOT_ALLOWED
                || status.is_redirection())
            {
                return Err(self.map_response_error(&response, "MKCOL"));
            }
        }
        Ok(())
    }

    fn head_marker(&self, path: &str) -> Result<(Option<String>, Option<i64>)> {
        let url = self.url_for(path)?;
        let response = self.send(Method::HEAD, url, None, &[])?;
        if !response.status().is_success() {
            return Ok((None, None));
        }
        let marker = response
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.to_string());
        let mtime = response
            .headers()
            .get(LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_http_date_ms);
        Ok((marker, mtime))
    }

    fn listing(&self, prefix: &str) -> Result<Page> {
        let url = self.url_for(prefix)?;
        let response = self.send(
            Method::from_bytes(b"PROPFIND").unwrap(),
            url.clone(),
            Some(PROPFIND_BODY.as_bytes()),
            &[
                ("Depth", "1"),
                ("Content-Type", "application/xml; charset=utf-8"),
            ],
        )?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(Page::empty());
        }
        if !response.status().is_success() {
            return Err(self.map_response_error(&response, "PROPFIND"));
        }
        let body = response.text()?;
        let base_path = url.path().to_string();
        let self_rel = self.relative_path(&base_path).unwrap_or_default();

        let mut entries = Vec::new();
        for dav in parse_multistatus(&body) {
            let Some(rel) = self.relative_path(&dav.href) else {
                continue;
            };
            if rel.is_empty() || rel == self_rel {
                continue;
            }
            // The staging tree is internal bookkeeping; hide it from callers.
            if is_staging_path(&rel) {
                continue;
            }
            entries.push(RemoteEntry {
                path: rel,
                marker: dav.etag,
                mtime: dav.last_modified.as_deref().and_then(parse_http_date_ms),
                size: dav.content_length.unwrap_or(0) as i64,
                is_dir: dav.is_dir,
            });
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(Page {
            entries,
            next: None,
        })
    }
}

impl Connector for WebDavConnector {
    fn kind(&self) -> &'static str {
        "webdav"
    }

    fn probe(&self) -> Result<ProbeInfo> {
        let url = self.url_for("")?;
        let response = self.send(
            Method::from_bytes(b"PROPFIND").unwrap(),
            url,
            Some(PROPFIND_BODY.as_bytes()),
            &[("Depth", "0")],
        );
        match response {
            Ok(response) => {
                let status = response.status();
                if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                    return Ok(ProbeInfo {
                        kind: "webdav".into(),
                        label: "WebDAV / NAS".into(),
                        available: true,
                        detail: "reachable; credentials required".into(),
                    });
                }
                if status.is_success() {
                    return Ok(ProbeInfo {
                        kind: "webdav".into(),
                        label: "WebDAV / NAS".into(),
                        available: true,
                        detail: "reachable".into(),
                    });
                }
                Ok(ProbeInfo {
                    kind: "webdav".into(),
                    label: "WebDAV / NAS".into(),
                    available: false,
                    detail: format!("server returned {status}"),
                })
            }
            Err(err) => Ok(ProbeInfo {
                kind: "webdav".into(),
                label: "WebDAV / NAS".into(),
                available: false,
                detail: format!("unreachable: {err}"),
            }),
        }
    }

    fn list(&self, prefix: &str, cursor: Option<&str>) -> Result<Page> {
        if cursor.is_some() {
            // WebDAV has no continuation token: one response contains the folder.
            return Ok(Page::empty());
        }
        self.listing(prefix)
    }

    fn read(&self, path: &str) -> Result<Vec<u8>> {
        let url = self.url_for(path)?;
        let response = self.send(Method::GET, url, None, &[])?;
        if response.status() == StatusCode::NOT_FOUND {
            return Err(KdError::not_found(format!("{path}: not found")));
        }
        if !response.status().is_success() {
            return Err(self.map_response_error(&response, "GET"));
        }
        Ok(response.bytes()?.to_vec())
    }

    fn write(&self, path: &str, bytes: &[u8], expect: Option<&str>) -> Result<Option<String>> {
        self.ensure_parents(path)?;
        let url = self.url_for(path)?;
        let mut headers = vec![("Content-Type", "application/octet-stream")];
        if let Some(marker) = expect {
            if !marker.is_empty() {
                headers.push(("If-Match", marker));
            }
        }
        let response = self.send(Method::PUT, url, Some(bytes), &headers)?;
        let status = response.status();
        if status == StatusCode::PRECONDITION_FAILED {
            return Err(KdError::stale(format!("{path}: remote changed")));
        }
        if !status.is_success() {
            return Err(self.map_response_error(&response, "PUT"));
        }
        let (marker, _) = self.head_marker(path)?;
        Ok(marker)
    }

    fn delete(&self, path: &str, expect: Option<&str>) -> Result<()> {
        let url = self.url_for(path)?;
        let mut headers = Vec::new();
        if let Some(marker) = expect {
            if !marker.is_empty() {
                headers.push(("If-Match", marker));
            }
        }
        let response = self.send(Method::DELETE, url, None, &headers)?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(());
        }
        if status == StatusCode::PRECONDITION_FAILED {
            return Err(KdError::stale(format!("{path}: remote changed")));
        }
        if !status.is_success() {
            return Err(self.map_response_error(&response, "DELETE"));
        }
        Ok(())
    }

    fn begin_chunked(&self, path: &str, total: u64, _expect: Option<&str>) -> Result<ChunkSession> {
        self.ensure_parents(path)?;
        let mut session = chunk_plan(path, total, WEBDAV_CHUNK_SIZE)?;
        // Staged parts are addressed by path; no server-side session id exists.
        session.session_ref = format!("staged:{}", session.total_parts);
        Ok(session)
    }

    fn write_chunk(&self, session: &ChunkSession, part: i64, bytes: &[u8]) -> Result<()> {
        let (start, end) = chunk_range(session, part)?;
        if bytes.len() as u64 != end - start {
            return Err(KdError::invalid(format!(
                "{}.kdpart{part}: expected {} bytes, got {}",
                session.path,
                end - start,
                bytes.len()
            )));
        }
        let part_path = staged_part_path(&session.path, part);
        self.ensure_parents(&part_path)?;
        let url = self.url_for(&part_path)?;
        let response = self.send(
            Method::PUT,
            url,
            Some(bytes),
            &[("Content-Type", "application/octet-stream")],
        )?;
        if !response.status().is_success() {
            return Err(self.map_response_error(&response, "PUT chunk"));
        }
        Ok(())
    }

    fn finish_chunked(
        &self,
        session: &ChunkSession,
        expect: Option<&str>,
    ) -> Result<Option<String>> {
        // Assemble the staged siblings and commit with one conditional PUT.
        // Parts stay in place until the commit succeeds, so a failed commit is
        // resumable instead of losing uploaded bytes.
        let mut assembled = Vec::with_capacity(session.total_size as usize);
        for part in 0..session.total_parts {
            let (start, end) = chunk_range(session, part)?;
            let part_path = staged_part_path(&session.path, part);
            let bytes = match self.read(&part_path) {
                Ok(bytes) => bytes,
                Err(err) if err.code == KdCode::NotFound => {
                    // A crash between the commit and the manifest update leaves
                    // the target already written but its staging parts gone.
                    // Treat a byte-complete target as a successful commit instead
                    // of failing forever on every retry.
                    if let Ok(written) = self.read(&session.path) {
                        if written.len() as u64 == session.total_size as u64 {
                            let (marker, _) =
                                self.head_marker(&session.path).unwrap_or((None, None));
                            return Ok(marker);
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
            Err(err) if err.code == KdCode::Stale => {
                // A crash after a successful commit but before the manifest was
                // cleared replays this finish with the pre-commit marker. If the
                // target already holds exactly the bytes we assembled, the commit
                // is ours; otherwise this is a real conflict.
                if let Ok(written) = self.read(&session.path) {
                    if written == assembled {
                        let (marker, _) = self.head_marker(&session.path).unwrap_or((None, None));
                        return Ok(marker);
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

/// Digest algorithm this client can compute. RFC 7616 defines `MD5` and
/// `SHA-256`; the `*-sess` variants and `auth-int` qop are rejected up front so
/// the caller reports `KD_E_UNSUPPORTED` instead of guessing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DigestAlgorithm {
    Md5,
    Sha256,
}

impl DigestAlgorithm {
    fn name(self) -> &'static str {
        match self {
            DigestAlgorithm::Md5 => "MD5",
            DigestAlgorithm::Sha256 => "SHA-256",
        }
    }

    fn parse(value: &str) -> Option<DigestAlgorithm> {
        match value.trim().to_ascii_lowercase().as_str() {
            "md5" => Some(DigestAlgorithm::Md5),
            "sha-256" => Some(DigestAlgorithm::Sha256),
            _ => None,
        }
    }
}

/// One server challenge, cached for the lifetime of the connector so only the
/// first request pays the extra Basic round trip.
#[derive(Debug, Clone)]
struct DigestChallenge {
    realm: String,
    nonce: String,
    opaque: Option<String>,
    /// Selected qop (`auth`), or `None` for legacy RFC 2069 challenges.
    qop: Option<String>,
    algorithm: DigestAlgorithm,
    /// Nonce count; starts at zero and is bumped before every Digest request.
    nc: u32,
}

/// Pick the `Digest` challenge out of the `WWW-Authenticate` headers. Additional
/// challenges (Basic, Bearer, ...) are ignored.
fn parse_digest_challenge(response: &Response) -> Option<DigestChallenge> {
    for value in response.headers().get_all(WWW_AUTHENTICATE).iter() {
        let Ok(text) = value.to_str() else {
            continue;
        };
        let mut parts = text.trim().splitn(2, |c: char| c.is_ascii_whitespace());
        let Some(scheme) = parts.next() else {
            continue;
        };
        if !scheme.eq_ignore_ascii_case("digest") {
            continue;
        }
        if let Some(challenge) =
            challenge_from_params(parse_auth_params(parts.next().unwrap_or("")))
        {
            return Some(challenge);
        }
    }
    None
}

fn challenge_from_params(params: Vec<(String, String)>) -> Option<DigestChallenge> {
    let mut realm = None;
    let mut nonce = None;
    let mut opaque = None;
    let mut algorithm = DigestAlgorithm::Md5;
    let mut qop = None;
    for (key, value) in params {
        match key.as_str() {
            "realm" => realm = Some(value),
            "nonce" => nonce = Some(value),
            "opaque" => opaque = Some(value),
            "algorithm" => algorithm = DigestAlgorithm::parse(&value)?,
            "qop" => {
                // Only `auth` is implementable; `auth-int` needs a body hash and
                // `auth-conf` needs channel binding, so any other token means the
                // challenge cannot be answered.
                if value
                    .split(',')
                    .map(str::trim)
                    .any(|token| token.eq_ignore_ascii_case("auth"))
                {
                    qop = Some("auth".to_string());
                } else {
                    return None;
                }
            }
            _ => {}
        }
    }
    let realm = realm?;
    let nonce = nonce?;
    // Header values are interpolated into a quoted-string below; refuse control
    // characters so a hostile server cannot smuggle CR/LF into the header.
    if contains_control(&realm)
        || contains_control(&nonce)
        || opaque.as_deref().is_some_and(contains_control)
    {
        return None;
    }
    Some(DigestChallenge {
        realm,
        nonce,
        opaque,
        qop,
        algorithm,
        nc: 0,
    })
}

fn contains_control(value: &str) -> bool {
    value.chars().any(char::is_control)
}

/// Split an auth-param list (`realm="a", nonce="b", qop=auth`) into key/value
/// pairs. Quoted values may contain commas, which is why a plain `split(',')`
/// is not enough.
fn parse_auth_params(input: &str) -> Vec<(String, String)> {
    let bytes = input.as_bytes();
    let mut params = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key_start = i;
        while i < bytes.len()
            && bytes[i] != b'='
            && bytes[i] != b','
            && !bytes[i].is_ascii_whitespace()
        {
            i += 1;
        }
        let key = input[key_start..i].trim().to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            while i < bytes.len() && bytes[i] != b',' {
                i += 1;
            }
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = if i < bytes.len() && bytes[i] == b'"' {
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            let raw = input[start..i].replace("\\\"", "\"").replace("\\\\", "\\");
            if i < bytes.len() {
                i += 1;
            }
            raw
        } else {
            let start = i;
            while i < bytes.len() && bytes[i] != b',' && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            input[start..i].to_string()
        };
        if !key.is_empty() {
            params.push((key, value));
        }
        while i < bytes.len() && bytes[i] != b',' {
            i += 1;
        }
    }
    params
}

/// RFC 7616 §3.4 response digest over `HA1`, `HA2` and the qop material.
#[allow(clippy::too_many_arguments)]
fn digest_response(
    algorithm: DigestAlgorithm,
    username: &str,
    password: &str,
    realm: &str,
    nonce: &str,
    nc: &str,
    cnonce: &str,
    method: &str,
    uri: &str,
    qop: Option<&str>,
) -> String {
    let ha1 = hex_encode(&hash_bytes(
        algorithm,
        format!("{username}:{realm}:{password}").as_bytes(),
    ));
    let ha2 = hex_encode(&hash_bytes(algorithm, format!("{method}:{uri}").as_bytes()));
    let material = match qop {
        Some(qop) => format!("{ha1}:{nonce}:{nc}:{cnonce}:{qop}:{ha2}"),
        None => format!("{ha1}:{nonce}:{ha2}"),
    };
    hex_encode(&hash_bytes(algorithm, material.as_bytes()))
}

fn hash_bytes(algorithm: DigestAlgorithm, data: &[u8]) -> Vec<u8> {
    match algorithm {
        DigestAlgorithm::Md5 => {
            use md5::{Digest, Md5};
            let mut hasher = Md5::new();
            hasher.update(data);
            hasher.finalize().to_vec()
        }
        DigestAlgorithm::Sha256 => {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            hasher.update(data);
            hasher.finalize().to_vec()
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Client nonce: fresh random bytes per request, hex encoded.
fn random_hex(len: usize) -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let bytes: Vec<u8> = (0..len).map(|_| rng.gen::<u8>()).collect();
    hex_encode(&bytes)
}

/// Escape a value for the quoted-string slot of a Digest header.
fn quoted(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn parse_http_date_ms(value: &str) -> Option<i64> {
    httpdate::parse_http_date(value)
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
}

#[derive(Debug, Default)]
struct DavResponse {
    href: String,
    is_dir: bool,
    etag: Option<String>,
    last_modified: Option<String>,
    content_length: Option<u64>,
}

/// Minimal namespace-agnostic WebDAV multistatus parser.
///
/// It only extracts the five fields this connector needs; unknown elements and
/// namespaces are ignored. This keeps the core dependency-free while accepting
/// `D:`, `d:`, or unprefixed element names from different NAS vendors.
fn parse_multistatus(xml: &str) -> Vec<DavResponse> {
    let bytes = xml.as_bytes();
    let mut entries = Vec::new();
    let mut current: Option<DavResponse> = None;
    let mut capture: Option<&'static str> = None;
    let mut text = String::new();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            let Some(offset) = xml[i..].find('>') else {
                break;
            };
            let end = i + offset;
            let tag = &xml[i + 1..end];
            let closing = tag.starts_with('/');
            let self_closing = tag.ends_with('/');
            let name = local_name(tag);

            match (closing, name.as_str()) {
                (false, "response") => {
                    current = Some(DavResponse::default());
                    capture = None;
                }
                (true, "response") => {
                    if let Some(entry) = current.take() {
                        entries.push(entry);
                    }
                    capture = None;
                }
                (false, "collection") => {
                    if let Some(entry) = current.as_mut() {
                        entry.is_dir = true;
                    }
                }
                (false, "href") if !self_closing => begin_capture(&mut capture, &mut text, "href"),
                (true, "href") => assign_capture(&mut current, "href", &mut text, &mut capture),
                (false, "getetag") if !self_closing => {
                    begin_capture(&mut capture, &mut text, "etag")
                }
                (true, "getetag") => assign_capture(&mut current, "etag", &mut text, &mut capture),
                (false, "getlastmodified") if !self_closing => {
                    begin_capture(&mut capture, &mut text, "last_modified")
                }
                (true, "getlastmodified") => {
                    assign_capture(&mut current, "last_modified", &mut text, &mut capture)
                }
                (false, "getcontentlength") if !self_closing => {
                    begin_capture(&mut capture, &mut text, "content_length")
                }
                (true, "getcontentlength") => {
                    assign_capture(&mut current, "content_length", &mut text, &mut capture)
                }
                _ => {}
            }
            i = end + 1;
        } else {
            let next = xml[i..].find('<').map(|n| i + n).unwrap_or(bytes.len());
            if capture.is_some() {
                text.push_str(&xml[i..next]);
            }
            i = next;
        }
    }
    entries
}

fn begin_capture(capture: &mut Option<&'static str>, text: &mut String, field: &'static str) {
    *capture = Some(field);
    text.clear();
}

fn assign_capture(
    current: &mut Option<DavResponse>,
    field: &str,
    text: &mut String,
    capture: &mut Option<&'static str>,
) {
    if *capture != Some(field) {
        return;
    }
    let value = unescape_xml(text.trim());
    if let Some(entry) = current.as_mut() {
        match field {
            "href" => entry.href = value,
            "etag" => {
                if !value.is_empty() {
                    entry.etag = Some(value)
                }
            }
            "last_modified" => {
                if !value.is_empty() {
                    entry.last_modified = Some(value)
                }
            }
            "content_length" => entry.content_length = value.parse().ok(),
            _ => {}
        }
    }
    *capture = None;
    text.clear();
}

fn local_name(tag: &str) -> String {
    let name = tag.trim_start_matches('/');
    let name = name.split_whitespace().next().unwrap_or("");
    let name = name.rsplit(':').next().unwrap_or(name);
    name.trim_end_matches('/').to_ascii_lowercase()
}

fn unescape_xml(value: &str) -> String {
    value
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

/// Error helper shared with tests.
pub fn is_auth_error(err: &KdError) -> bool {
    err.code == KdCode::AuthRequired
}

/// Current time helper kept local to avoid an extra import in callers.
pub fn now() -> i64 {
    now_ms()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MULTISTATUS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/dav/</D:href>
    <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat>
  </D:response>
  <D:response>
    <D:href>/dav/notes/</D:href>
    <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat>
  </D:response>
  <D:response>
    <D:href>/dav/notes/a%20b.txt</D:href>
    <D:propstat><D:prop>
      <D:resourcetype/>
      <D:getetag>"abc123"</D:getetag>
      <D:getlastmodified>Wed, 21 Oct 2015 07:28:00 GMT</D:getlastmodified>
      <D:getcontentlength>42</D:getcontentlength>
    </D:prop></D:propstat>
  </D:response>
</D:multistatus>"#;

    #[test]
    fn parser_reads_vendor_namespaces() {
        let parsed = parse_multistatus(MULTISTATUS);
        assert_eq!(parsed.len(), 3);
        assert!(parsed[0].is_dir);
        assert_eq!(parsed[1].href, "/dav/notes/");
        assert!(parsed[1].is_dir);
        assert_eq!(parsed[2].href, "/dav/notes/a%20b.txt");
        assert_eq!(parsed[2].etag.as_deref(), Some("\"abc123\""));
        assert_eq!(parsed[2].content_length, Some(42));
        assert!(parsed[2].last_modified.is_some());
    }

    #[test]
    fn parser_accepts_unprefixed_lowercase() {
        let xml = r#"<multistatus><response><href>/dav/x</href><prop><getetag>e1</getetag></prop></response></multistatus>"#;
        let parsed = parse_multistatus(xml);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].etag.as_deref(), Some("e1"));
    }

    #[test]
    fn relative_paths_strip_the_base() {
        let c = WebDavConnector::new("https://nas.local/dav/", "u", "p").unwrap();
        assert_eq!(
            c.relative_path("/dav/notes/a%20b.txt").as_deref(),
            Some("notes/a b.txt")
        );
        assert_eq!(c.relative_path("/dav/").as_deref(), Some(""));
        assert_eq!(
            c.relative_path("https://nas.local/dav/x/y.txt").as_deref(),
            Some("x/y.txt")
        );
    }

    #[test]
    fn hostile_hrefs_are_rejected() {
        let c = WebDavConnector::new("https://nas.local/dav/", "u", "p").unwrap();
        assert!(c.relative_path("/dav/../secret.txt").is_none());
        assert!(c.relative_path("/dav/%2e%2e/%2e%2e/etc/passwd").is_none());
        assert!(c.relative_path("/dav/a/../b.txt").is_none());
        assert!(c.relative_path("/other/secret.txt").is_none());
        assert!(c.relative_path("/davish/secret.txt").is_none());
        assert!(c.relative_path("https://evil.example/dav/../x").is_none());
    }

    #[test]
    fn url_for_rejects_traversal() {
        let c = WebDavConnector::new("https://nas.local/dav/", "u", "p").unwrap();
        for path in [
            "../secret.txt",
            "a/../../secret.txt",
            "./a.txt",
            "a/../b.txt",
        ] {
            let err = c.url_for(path).unwrap_err();
            assert_eq!(err.code, KdCode::InvalidArg, "path={path}");
        }
    }

    #[test]
    fn http_dates_parse_to_ms() {
        let ms = parse_http_date_ms("Wed, 21 Oct 2015 07:28:00 GMT").unwrap();
        assert!(ms > 1_400_000_000_000);
        assert!(parse_http_date_ms("not a date").is_none());
    }

    #[test]
    fn endpoint_must_be_http() {
        assert_eq!(
            WebDavConnector::new("ftp://example.com", "u", "p")
                .unwrap_err()
                .code,
            KdCode::InvalidArg
        );
    }

    #[test]
    fn url_for_keeps_single_slashes() {
        let c = WebDavConnector::new("https://nas.local/dav/", "u", "p").unwrap();
        assert_eq!(
            c.url_for("notes/a.txt").unwrap().as_str(),
            "https://nas.local/dav/notes/a.txt"
        );
        assert_eq!(c.url_for("").unwrap().as_str(), "https://nas.local/dav/");
        assert_eq!(
            c.url_for("文档/笔记.txt").unwrap().as_str(),
            "https://nas.local/dav/%E6%96%87%E6%A1%A3/%E7%AC%94%E8%AE%B0.txt"
        );
    }

    #[test]
    fn basic_auth_requires_tls_except_on_loopback() {
        let err = WebDavConnector::new("http://nas.example.com/dav/", "u", "p")
            .expect_err("cleartext Basic auth must be rejected");
        assert_eq!(err.code, KdCode::InvalidArg);
        assert!(WebDavConnector::new("https://nas.example.com/dav/", "u", "p").is_ok());
        assert!(WebDavConnector::new("http://127.0.0.1:8080/dav/", "u", "p").is_ok());
        assert!(WebDavConnector::new("http://localhost:8080/dav/", "u", "p").is_ok());
    }

    #[test]
    fn digest_matches_rfc_2617_md5_vector() {
        let response = digest_response(
            DigestAlgorithm::Md5,
            "Mufasa",
            "Circle Of Life",
            "testrealm@host.com",
            "dcd98b7102dd2f0e8b11d0f600bfb0c093",
            "00000001",
            "0a4f113b",
            "GET",
            "/dir/index.html",
            Some("auth"),
        );
        assert_eq!(response, "6629fae49393a05397450978507c4ef1");
    }

    #[test]
    fn digest_matches_rfc_7616_sha256_vector() {
        let response = digest_response(
            DigestAlgorithm::Sha256,
            "Mufasa",
            "Circle of Life",
            "http-auth@example.org",
            "7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v",
            "00000001",
            "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ",
            "GET",
            "/dir/index.html",
            Some("auth"),
        );
        assert_eq!(
            response,
            "753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1"
        );
    }

    #[test]
    fn digest_without_qop_uses_the_legacy_formula() {
        let without_qop = digest_response(
            DigestAlgorithm::Md5,
            "Mufasa",
            "Circle Of Life",
            "testrealm@host.com",
            "dcd98b7102dd2f0e8b11d0f600bfb0c093",
            "00000001",
            "c",
            "GET",
            "/dir/index.html",
            None,
        );
        assert_eq!(without_qop, "670fd8c2df070c60b045671b8b24ff02");
    }

    #[test]
    fn auth_params_survive_commas_inside_quotes() {
        let params = parse_auth_params(
            "realm=\"a, b\", nonce=\"n1\", qop=\"auth,auth-int\", algorithm=SHA-256",
        );
        let map: std::collections::HashMap<_, _> = params.into_iter().collect();
        assert_eq!(map.get("realm").map(String::as_str), Some("a, b"));
        assert_eq!(map.get("qop").map(String::as_str), Some("auth,auth-int"));
        assert_eq!(map.get("algorithm").map(String::as_str), Some("SHA-256"));
    }

    #[test]
    fn digest_challenge_selects_qop_auth_and_algorithm() {
        let challenge = challenge_from_params(parse_auth_params(
            "realm=\"r\", nonce=\"n\", qop=\"auth-int,auth\", algorithm=SHA-256, opaque=\"o\"",
        ))
        .expect("challenge");
        assert_eq!(challenge.algorithm, DigestAlgorithm::Sha256);
        assert_eq!(challenge.qop.as_deref(), Some("auth"));
        assert_eq!(challenge.opaque.as_deref(), Some("o"));
        assert_eq!(challenge.nc, 0);
    }

    #[test]
    fn digest_challenge_rejects_unsupported_modes() {
        for header in [
            "realm=\"r\", nonce=\"n\", algorithm=MD5-sess",
            "realm=\"r\", nonce=\"n\", algorithm=SHA-256-sess",
            "realm=\"r\", nonce=\"n\", qop=\"auth-int\"",
            "realm=\"r\", nonce=\"n\", qop=\"auth-conf\"",
            "realm=\"r\", nonce=\"n\r\nX-Injected: 1\"",
            "realm=\"r\"",
            "nonce=\"n\"",
        ] {
            assert!(
                challenge_from_params(parse_auth_params(header)).is_none(),
                "header={header}"
            );
        }
    }

    #[test]
    fn digest_accepts_legacy_challenges_without_qop() {
        let challenge = challenge_from_params(parse_auth_params("realm=\"r\", nonce=\"n\""))
            .expect("legacy challenge");
        assert_eq!(challenge.qop, None);
        assert_eq!(challenge.algorithm, DigestAlgorithm::Md5);
    }
}
