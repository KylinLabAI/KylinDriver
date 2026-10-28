//! WebDAV connector (tech_design.md §3.4).
//!
//! Supported: PROPFIND Depth 1 list, GET/PUT/DELETE, MKCOL parent creation,
//! HEAD marker refresh, Basic auth over TLS, `If-Match` optimistic writes.
//! Digest auth is not implemented in v0.1; a Digest-only server is reported as
//! `KD_E_UNSUPPORTED` instead of silently sending a Basic header.

use crate::connector::Connector;
use crate::error::{KdCode, KdError, Result};
use crate::model::{now_ms, Page, ProbeInfo, RemoteEntry};
use percent_encoding::percent_decode_str;
use reqwest::blocking::{Client, Response};
use reqwest::header::{HeaderMap, HeaderValue, ETAG, IF_MATCH, LAST_MODIFIED};
use reqwest::{Method, StatusCode};
use std::time::Duration;
use url::Url;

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

    fn request(&self, method: Method, url: Url) -> reqwest::blocking::RequestBuilder {
        self.client
            .request(method, url)
            .basic_auth(&self.username, Some(&self.password))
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
            let digest_only = response
                .headers()
                .get(reqwest::header::WWW_AUTHENTICATE)
                .and_then(|v| v.to_str().ok())
                .map(|v| v.to_ascii_lowercase().starts_with("digest"))
                .unwrap_or(false);
            if digest_only && status == StatusCode::UNAUTHORIZED {
                return KdError::unsupported(
                    "server requires Digest authentication; v0.1 supports Basic over TLS only",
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
            let response = self
                .request(Method::from_bytes(b"MKCOL").unwrap(), url)
                .send()?;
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
        let response = self.request(Method::HEAD, url).send()?;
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
        let mut headers = HeaderMap::new();
        headers.insert("Depth", HeaderValue::from_static("1"));
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_static("application/xml; charset=utf-8"),
        );
        let response = self
            .request(Method::from_bytes(b"PROPFIND").unwrap(), url.clone())
            .headers(headers)
            .body(PROPFIND_BODY)
            .send()?;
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
        let mut headers = HeaderMap::new();
        headers.insert("Depth", HeaderValue::from_static("0"));
        let response = self
            .request(Method::from_bytes(b"PROPFIND").unwrap(), url)
            .headers(headers)
            .body(PROPFIND_BODY)
            .send();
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
        let response = self.request(Method::GET, url).send()?;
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
        let mut request = self
            .request(Method::PUT, url)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(bytes.to_vec());
        if let Some(marker) = expect {
            if !marker.is_empty() {
                request = request.header(IF_MATCH, marker);
            }
        }
        let response = request.send()?;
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
        let mut request = self.request(Method::DELETE, url);
        if let Some(marker) = expect {
            if !marker.is_empty() {
                request = request.header(IF_MATCH, marker);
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
            return Err(self.map_response_error(&response, "DELETE"));
        }
        Ok(())
    }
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
}
