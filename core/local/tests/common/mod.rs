//! Shared integration-test fixtures: a tiny WebDAV server, a fake HUAWEI Drive
//! Kit endpoint, and an in-memory connector that can simulate network failures.

#![allow(dead_code)]

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use kylindriver::connector::icloud::CloudKitTransport;
use kylindriver::connector::{chunk_plan, chunk_range, Connector};
use kylindriver::error::{KdError, Result};
use kylindriver::model::{now_ms, ChunkSession, Page, ProbeInfo, RemoteEntry};
use md5::{Digest as _, Md5};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tiny_http::{Header, Response, Server, StatusCode};

#[derive(Debug, Clone)]
pub struct DavFile {
    pub bytes: Vec<u8>,
    pub etag: String,
    pub modified: String,
}

#[derive(Debug, Default)]
pub struct DavState {
    pub files: HashMap<String, DavFile>,
    pub etag_seq: u64,
    pub requests: Vec<String>,
    pub auth_headers: Vec<String>,
    /// Server-controlled hrefs injected to exercise traversal hardening.
    pub hostile_hrefs: Vec<String>,
}

/// A loopback WebDAV server implementing exactly what the connector uses:
/// PROPFIND Depth 0/1, GET, HEAD, PUT (with If-Match), DELETE, MKCOL.
pub struct FakeDav {
    base_url: String,
    pub state: Arc<Mutex<DavState>>,
    pub digest_only: Arc<AtomicBool>,
    /// Advertise an algorithm this client cannot implement.
    pub digest_unsupported: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl FakeDav {
    pub fn start() -> FakeDav {
        let server = Server::http("127.0.0.1:0").expect("bind test WebDAV server");
        let port = server
            .server_addr()
            .to_ip()
            .expect("tcp listener address")
            .port();
        let state = Arc::new(Mutex::new(DavState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let digest_only = Arc::new(AtomicBool::new(false));
        let digest_unsupported = Arc::new(AtomicBool::new(false));

        let thread_state = state.clone();
        let thread_stop = stop.clone();
        let thread_digest = digest_only.clone();
        let thread_unsupported = digest_unsupported.clone();
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match server.recv_timeout(Duration::from_millis(50)) {
                    Ok(Some(request)) => {
                        handle_request(request, &thread_state, &thread_digest, &thread_unsupported)
                    }
                    Ok(None) => continue,
                    Err(_) => break,
                }
            }
        });

        FakeDav {
            base_url: format!("http://127.0.0.1:{port}/dav/"),
            state,
            digest_only,
            digest_unsupported,
            stop,
            handle: Some(handle),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn etag_of(&self, path: &str) -> Option<String> {
        self.state
            .lock()
            .unwrap()
            .files
            .get(path)
            .map(|f| f.etag.clone())
    }

    pub fn bytes_of(&self, path: &str) -> Option<Vec<u8>> {
        self.state
            .lock()
            .unwrap()
            .files
            .get(path)
            .map(|f| f.bytes.clone())
    }

    /// Bump the ETag without touching the bytes, simulating another client
    /// writing the same path.
    pub fn bump_etag(&self, path: &str) -> String {
        let mut state = self.state.lock().unwrap();
        let next = state.etag_seq + 1;
        state.etag_seq = next;
        let etag = format!("\"v{next}\"");
        let file = state.files.get_mut(path).expect("file must exist");
        file.etag = etag.clone();
        file.modified = "Wed, 21 Oct 2015 07:28:00 GMT".to_string();
        etag
    }

    pub fn request_count(&self) -> usize {
        self.state.lock().unwrap().requests.len()
    }

    /// Add a server-controlled href to every PROPFIND response. Used to prove
    /// that traversal or cross-collection hrefs never reach the sync engine.
    pub fn inject_href(&self, href: &str) {
        self.state
            .lock()
            .unwrap()
            .hostile_hrefs
            .push(href.to_string());
    }
}

impl Drop for FakeDav {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_request(
    mut request: tiny_http::Request,
    state: &Arc<Mutex<DavState>>,
    digest_only: &Arc<AtomicBool>,
    digest_unsupported: &Arc<AtomicBool>,
) {
    let method = request.method().as_str().to_string();
    let url = request.url().to_string();
    let path = logical_path(&url);

    {
        let mut state = state.lock().unwrap();
        state.requests.push(format!("{method} {path}"));
        if let Some(header) = request
            .headers()
            .iter()
            .find(|h| h.field.equiv("Authorization"))
        {
            state.auth_headers.push(header.value.as_str().to_string());
        }
    }

    if digest_only.load(Ordering::SeqCst) {
        let authorization = request
            .headers()
            .iter()
            .find(|h| h.field.equiv("Authorization"))
            .map(|h| h.value.as_str().to_string());
        let digest = authorization
            .as_deref()
            .filter(|value| value.starts_with("Digest "));
        let authorized = digest.is_some_and(|header| {
            // The fake knows the credentials the tests use; verifying the digest
            // here proves the client hashed the right realm/nonce/uri/method.
            digest_valid(header, method.as_str(), &url, "u", "p")
        });
        if !authorized {
            let challenge = if digest_unsupported.load(Ordering::SeqCst) {
                "Digest realm=\"test\", nonce=\"abc\", qop=\"auth\", algorithm=MD5-sess"
            } else {
                "Digest realm=\"test\", nonce=\"abc\", qop=\"auth,auth-int\", algorithm=MD5, opaque=\"kylin\""
            };
            let mut response = Response::empty(StatusCode(401));
            response.add_header(
                Header::from_bytes(&b"WWW-Authenticate"[..], challenge.as_bytes()).unwrap(),
            );
            let _ = request.respond(response);
            return;
        }
    }

    match method.as_str() {
        "PROPFIND" => {
            let depth = request
                .headers()
                .iter()
                .find(|h| h.field.equiv("Depth"))
                .and_then(|h| h.value.as_str().parse::<u32>().ok())
                .unwrap_or(1);
            let body = {
                let state = state.lock().unwrap();
                multistatus(&state, &path, depth)
            };
            let response = Response::from_data(body.into_bytes())
                .with_status_code(StatusCode(207))
                .with_header(xml_header());
            let _ = request.respond(response);
        }
        "HEAD" => {
            let file = state.lock().unwrap().files.get(&path).cloned();
            match file {
                Some(file) => {
                    let response = Response::empty(StatusCode(200))
                        .with_header(etag_header(&file.etag))
                        .with_header(last_modified_header(&file.modified));
                    let _ = request.respond(response);
                }
                None => {
                    let _ = request.respond(Response::empty(StatusCode(404)));
                }
            }
        }
        "GET" => {
            let file = state.lock().unwrap().files.get(&path).cloned();
            match file {
                Some(file) => {
                    let response = Response::from_data(file.bytes)
                        .with_status_code(StatusCode(200))
                        .with_header(etag_header(&file.etag));
                    let _ = request.respond(response);
                }
                None => {
                    let _ = request.respond(Response::empty(StatusCode(404)));
                }
            }
        }
        "PUT" => {
            let mut body = Vec::new();
            let _ = request.as_reader().read_to_end(&mut body);
            let if_match = request
                .headers()
                .iter()
                .find(|h| h.field.equiv("If-Match"))
                .map(|h| h.value.as_str().to_string());

            let mut state = state.lock().unwrap();
            let current = state.files.get(&path).map(|f| f.etag.clone());
            if let Some(expected) = if_match {
                if current.as_deref() != Some(expected.as_str()) {
                    let _ = request.respond(Response::empty(StatusCode(412)));
                    return;
                }
            }
            state.etag_seq += 1;
            let etag = format!("\"v{}\"", state.etag_seq);
            state.files.insert(
                path,
                DavFile {
                    bytes: body,
                    etag: etag.clone(),
                    modified: "Wed, 21 Oct 2015 07:28:00 GMT".to_string(),
                },
            );
            let response = Response::empty(StatusCode(201)).with_header(etag_header(&etag));
            let _ = request.respond(response);
        }
        "DELETE" => {
            let if_match = request
                .headers()
                .iter()
                .find(|h| h.field.equiv("If-Match"))
                .map(|h| h.value.as_str().to_string());
            let mut state = state.lock().unwrap();
            if let Some(expected) = if_match {
                let current = state.files.get(&path).map(|f| f.etag.clone());
                if current.as_deref() != Some(expected.as_str()) {
                    drop(state);
                    let _ = request.respond(Response::empty(StatusCode(412)));
                    return;
                }
            }
            let removed = state.files.remove(&path);
            drop(state);
            let response = match removed {
                Some(_) => Response::empty(StatusCode(204)),
                None => Response::empty(StatusCode(404)),
            };
            let _ = request.respond(response);
        }
        "MKCOL" => {
            let _ = request.respond(Response::empty(StatusCode(201)));
        }
        _ => {
            let _ = request.respond(Response::empty(StatusCode(405)));
        }
    }
}

fn logical_path(url: &str) -> String {
    let raw = url.split('?').next().unwrap_or("");
    let decoded = decode_percent(raw);
    let relative = decoded.strip_prefix("/dav").unwrap_or(&decoded);
    relative.trim_matches('/').to_string()
}

/// Recompute the RFC 7616 MD5 response from a client `Authorization: Digest`
/// header. The fake only accepts the realm/nonce it issued and the uri the
/// request actually used, so a client that echoes arbitrary values or hashes the
/// wrong method fails here.
fn digest_valid(header: &str, method: &str, url: &str, username: &str, password: &str) -> bool {
    let Some(realm) = digest_param(header, "realm") else {
        return false;
    };
    if realm != "test" {
        return false;
    }
    let Some(nonce) = digest_param(header, "nonce") else {
        return false;
    };
    if nonce != "abc" {
        return false;
    }
    let Some(uri) = digest_param(header, "uri") else {
        return false;
    };
    if uri != url {
        return false;
    }
    let Some(nc) = digest_param(header, "nc") else {
        return false;
    };
    let Some(cnonce) = digest_param(header, "cnonce") else {
        return false;
    };
    let Some(response) = digest_param(header, "response") else {
        return false;
    };
    let algorithm = digest_param(header, "algorithm").unwrap_or_else(|| "MD5".to_string());
    if !algorithm.eq_ignore_ascii_case("MD5") {
        return false;
    }
    let ha1 = md5_hex(format!("{username}:{realm}:{password}").as_bytes());
    let ha2 = md5_hex(format!("{method}:{uri}").as_bytes());
    let expected = md5_hex(format!("{ha1}:{nonce}:{nc}:{cnonce}:auth:{ha2}").as_bytes());
    response == expected
}

fn digest_param(header: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=");
    let start = header.find(&needle)? + needle.len();
    let rest = &header[start..];
    if let Some(stripped) = rest.strip_prefix('"') {
        let end = stripped.find('"')?;
        Some(stripped[..end].to_string())
    } else {
        let end = rest
            .find(|c: char| c == ',' || c.is_ascii_whitespace())
            .unwrap_or(rest.len());
        Some(rest[..end].to_string())
    }
}

fn md5_hex(data: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(data);
    let digest = hasher.finalize();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parent_of(path: &str) -> &str {
    path.rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or("")
}

fn multistatus(state: &DavState, prefix: &str, depth: u32) -> String {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">",
    );
    xml.push_str(&response_xml(prefix, true, None));
    if depth > 0 {
        let mut children: Vec<(&String, &DavFile)> = state
            .files
            .iter()
            .filter(|(path, _)| parent_of(path) == prefix)
            .collect();
        children.sort_by(|a, b| a.0.cmp(b.0));
        for (path, file) in children {
            xml.push_str(&response_xml(path, false, Some(file)));
        }
    }
    for href in &state.hostile_hrefs {
        xml.push_str(&hostile_response_xml(href));
    }
    xml.push_str("</D:multistatus>");
    xml
}

fn response_xml(path: &str, is_dir: bool, file: Option<&DavFile>) -> String {
    let href = if path.is_empty() {
        "/dav/".to_string()
    } else {
        format!("/dav/{}", encode_path(path))
    };
    let mut out = format!("<D:response><D:href>{href}</D:href><D:propstat><D:prop>");
    if is_dir {
        out.push_str("<D:resourcetype><D:collection/></D:resourcetype>");
    } else {
        out.push_str("<D:resourcetype/>");
        if let Some(file) = file {
            out.push_str(&format!(
                "<D:getetag>{}</D:getetag><D:getlastmodified>{}</D:getlastmodified><D:getcontentlength>{}</D:getcontentlength>",
                xml_escape(&file.etag),
                file.modified,
                file.bytes.len()
            ));
        }
    }
    out.push_str("</D:prop></D:propstat></D:response>");
    out
}

fn hostile_response_xml(href: &str) -> String {
    format!(
        "<D:response><D:href>{}</D:href><D:propstat><D:prop><D:resourcetype/>\
         <D:getetag>\"evil\"</D:getetag><D:getcontentlength>4</D:getcontentlength>\
         </D:prop></D:propstat></D:response>",
        xml_escape(href)
    )
}

fn xml_header() -> Header {
    Header::from_bytes(&b"Content-Type"[..], &b"application/xml; charset=utf-8"[..]).unwrap()
}

fn etag_header(etag: &str) -> Header {
    Header::from_bytes(&b"ETag"[..], etag.as_bytes()).unwrap()
}

fn last_modified_header(value: &str) -> Header {
    Header::from_bytes(&b"Last-Modified"[..], value.as_bytes()).unwrap()
}

fn encode_path(path: &str) -> String {
    path.replace(' ', "%20")
}

fn decode_percent(value: &str) -> String {
    value
        .replace("%20", " ")
        .replace("%2F", "/")
        .replace("%2f", "/")
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Drive Kit folder mime type, mirrored from the connector on purpose: the fake
/// server must agree with the client about what a directory looks like.
const KIT_FOLDER: &str = "application/vnd.huawei.drive.folder";

/// One Drive Kit entry. Directories are entries with an empty body.
#[derive(Debug, Clone)]
pub struct KitEntry {
    pub id: String,
    pub name: String,
    pub parent: String,
    pub dir: bool,
    pub bytes: Vec<u8>,
    pub version: u64,
}

#[derive(Debug, Default)]
pub struct DriveKitState {
    pub entries: Vec<KitEntry>,
    pub seq: u64,
    pub requests: Vec<String>,
    pub auth_headers: Vec<String>,
    /// Conditional headers sent by the client, in request order.
    pub if_match: Vec<String>,
    /// Page size the list endpoint enforces; 0 means "all children in one page".
    pub page_size: usize,
}

/// A loopback Drive Kit v1 endpoint implementing exactly what the connector
/// uses: `abouts`, `files.list` (paged), `files.create`, `files.get` (metadata
/// and content), `files.update(content)` and `files.delete`.
pub struct FakeDriveKit {
    base_url: String,
    pub state: Arc<Mutex<DriveKitState>>,
    /// Answer every conditional write with 412, like a racing third-party write.
    pub reject_conditional: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl FakeDriveKit {
    pub fn start() -> FakeDriveKit {
        let server = Server::http("127.0.0.1:0").expect("bind test Drive Kit server");
        let port = server
            .server_addr()
            .to_ip()
            .expect("tcp listener address")
            .port();
        let state = Arc::new(Mutex::new(DriveKitState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let reject_conditional = Arc::new(AtomicBool::new(false));

        let thread_state = state.clone();
        let thread_stop = stop.clone();
        let thread_reject = reject_conditional.clone();
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match server.recv_timeout(Duration::from_millis(50)) {
                    Ok(Some(request)) => handle_kit_request(request, &thread_state, &thread_reject),
                    Ok(None) => continue,
                    Err(_) => break,
                }
            }
        });

        FakeDriveKit {
            base_url: format!("http://127.0.0.1:{port}/api/drive/v1"),
            state,
            reject_conditional,
            stop,
            handle: Some(handle),
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn set_page_size(&self, size: usize) {
        self.state.lock().unwrap().page_size = size;
    }

    pub fn entry_named(&self, name: &str) -> Option<KitEntry> {
        self.state
            .lock()
            .unwrap()
            .entries
            .iter()
            .find(|entry| entry.name == name)
            .cloned()
    }

    pub fn count_named(&self, name: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .entries
            .iter()
            .filter(|entry| entry.name == name)
            .count()
    }

    pub fn bytes_named(&self, name: &str) -> Option<Vec<u8>> {
        self.entry_named(name).map(|entry| entry.bytes)
    }

    pub fn request_count(&self) -> usize {
        self.state.lock().unwrap().requests.len()
    }

    /// Every `If-Match` value the client sent, in request order.
    pub fn if_match_headers(&self) -> Vec<String> {
        self.state.lock().unwrap().if_match.clone()
    }
}

impl Drop for FakeDriveKit {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn handle_kit_request(
    mut request: tiny_http::Request,
    state: &Arc<Mutex<DriveKitState>>,
    reject_conditional: &Arc<AtomicBool>,
) {
    let method = request.method().as_str().to_string();
    let raw_url = request.url().to_string();
    let (path, query) = match raw_url.split_once('?') {
        Some((path, query)) => (path.to_string(), query.to_string()),
        None => (raw_url.clone(), String::new()),
    };
    let if_match = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("If-Match"))
        .map(|h| h.value.as_str().to_string());

    {
        let mut state = state.lock().unwrap();
        state.requests.push(format!("{method} {path}"));
        if let Some(header) = request
            .headers()
            .iter()
            .find(|h| h.field.equiv("Authorization"))
        {
            state.auth_headers.push(header.value.as_str().to_string());
        }
        if let Some(revision) = if_match.clone() {
            state.if_match.push(revision);
        }
    }

    let Some(rest) = path.strip_prefix("/api/drive/v1") else {
        let _ = request.respond(Response::empty(StatusCode(404)));
        return;
    };

    match (method.as_str(), rest) {
        ("GET", "/abouts") => {
            let body = serde_json::json!({"user": {"displayName": "Test User"}});
            let _ = request.respond(kit_json_response(200, &body.to_string()));
        }
        ("GET", "/files") => {
            let parent = kit_param(&query, "parentId").unwrap_or_else(|| "root".to_string());
            let offset: usize = kit_param(&query, "cursor")
                .and_then(|cursor| cursor.parse().ok())
                .unwrap_or(0);
            let body = {
                let state = state.lock().unwrap();
                let children: Vec<&KitEntry> = state
                    .entries
                    .iter()
                    .filter(|entry| entry.parent == parent)
                    .collect();
                let limit = if state.page_size == 0 {
                    children.len()
                } else {
                    state.page_size
                };
                let end = (offset + limit).min(children.len());
                let slice: &[&KitEntry] = if offset < children.len() {
                    &children[offset..end]
                } else {
                    &[]
                };
                let files: Vec<serde_json::Value> = slice.iter().map(|e| kit_json(e)).collect();
                let mut page = serde_json::json!({"files": files});
                if end < children.len() {
                    page["nextCursor"] = serde_json::Value::String(end.to_string());
                }
                page.to_string()
            };
            let _ = request.respond(kit_json_response(200, &body));
        }
        ("POST", "/files") => {
            let mut raw = Vec::new();
            let _ = request.as_reader().read_to_end(&mut raw);
            let Ok(body) = serde_json::from_slice::<serde_json::Value>(&raw) else {
                let _ = request.respond(Response::empty(StatusCode(400)));
                return;
            };
            let name = body
                .get("fileName")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
                .to_string();
            let parent = body
                .get("parentFolder")
                .and_then(|value| value.as_array())
                .and_then(|folders| folders.first())
                .and_then(|value| value.as_str())
                .unwrap_or("root")
                .to_string();
            let dir = body.get("mimeType").and_then(|value| value.as_str()) == Some(KIT_FOLDER);
            let payload = {
                let mut state = state.lock().unwrap();
                state.seq += 1;
                let entry = KitEntry {
                    id: format!("f{}", state.seq),
                    name,
                    parent,
                    dir,
                    bytes: Vec::new(),
                    version: 1,
                };
                let payload = kit_json(&entry).to_string();
                state.entries.push(entry);
                payload
            };
            let _ = request.respond(kit_json_response(200, &payload));
        }
        ("GET", rest) if rest.starts_with("/files/") => {
            let id = rest.trim_start_matches("/files/").to_string();
            let entry = state
                .lock()
                .unwrap()
                .entries
                .iter()
                .find(|entry| entry.id == id)
                .cloned();
            let Some(entry) = entry else {
                let _ = request.respond(Response::empty(StatusCode(404)));
                return;
            };
            if kit_param(&query, "form").as_deref() == Some("content") {
                let response = Response::from_data(entry.bytes)
                    .with_status_code(StatusCode(200))
                    .with_header(
                        Header::from_bytes(&b"Content-Type"[..], &b"application/octet-stream"[..])
                            .unwrap(),
                    );
                let _ = request.respond(response);
            } else {
                let _ = request.respond(kit_json_response(200, &kit_json(&entry).to_string()));
            }
        }
        ("POST", rest) if rest.starts_with("/files/") => {
            let id = rest.trim_start_matches("/files/").to_string();
            let mut raw = Vec::new();
            let _ = request.as_reader().read_to_end(&mut raw);
            let reject = reject_conditional.load(Ordering::SeqCst);
            let mut state = state.lock().unwrap();
            let Some(pos) = state.entries.iter().position(|entry| entry.id == id) else {
                drop(state);
                let _ = request.respond(Response::empty(StatusCode(404)));
                return;
            };
            let current = kit_etag(state.entries[pos].version);
            if reject || if_match.as_deref().is_some_and(|tag| tag != current) {
                drop(state);
                let _ = request.respond(Response::empty(StatusCode(412)));
                return;
            }
            state.entries[pos].bytes = raw;
            state.entries[pos].version += 1;
            let payload = kit_json(&state.entries[pos]).to_string();
            drop(state);
            let _ = request.respond(kit_json_response(200, &payload));
        }
        ("DELETE", rest) if rest.starts_with("/files/") => {
            let id = rest.trim_start_matches("/files/").to_string();
            let reject = reject_conditional.load(Ordering::SeqCst);
            let mut state = state.lock().unwrap();
            let Some(pos) = state.entries.iter().position(|entry| entry.id == id) else {
                drop(state);
                let _ = request.respond(Response::empty(StatusCode(404)));
                return;
            };
            let current = kit_etag(state.entries[pos].version);
            if reject || if_match.as_deref().is_some_and(|tag| tag != current) {
                drop(state);
                let _ = request.respond(Response::empty(StatusCode(412)));
                return;
            }
            state.entries.remove(pos);
            drop(state);
            let _ = request.respond(Response::empty(StatusCode(204)));
        }
        _ => {
            let _ = request.respond(Response::empty(StatusCode(405)));
        }
    }
}

fn kit_json(entry: &KitEntry) -> serde_json::Value {
    // `etag` and `version` deliberately differ so a test can prove which field
    // the connector treats as the revision marker.
    serde_json::json!({
        "id": entry.id,
        "fileName": entry.name,
        "mimeType": if entry.dir { KIT_FOLDER } else { "application/octet-stream" },
        "size": entry.bytes.len(),
        "version": format!("v{}", entry.version),
        "etag": kit_etag(entry.version),
    })
}

fn kit_etag(version: u64) -> String {
    format!("e{version}")
}

fn kit_json_response(status: u16, body: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(body)
        .with_status_code(StatusCode(status))
        .with_header(Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap())
}

fn kit_param(query: &str, name: &str) -> Option<String> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| decode_percent(value))
}

// ---------------------------------------------------------------------------
// Fake CloudKit bridge
// ---------------------------------------------------------------------------

/// One record in the fake container, addressed exactly like the Swift bridge: by
/// a name derived from the path, with `path` kept as a plain field.
#[derive(Debug, Clone)]
pub struct CloudRecord {
    pub path: String,
    /// Inline bytes; empty for a record whose bytes live in `KDFilePart`
    /// records (kept in `CloudState::parts`).
    pub bytes: Vec<u8>,
    pub mtime_ms: i64,
    /// Mirrors CloudKit's `recordChangeTag`.
    pub tag: String,
    /// `chunked = 1` records keep their bytes in part records, not in `bytes`.
    pub chunked: bool,
    pub chunk_size: i64,
    pub chunk_session: Option<String>,
    pub chunk_count: i64,
}

impl CloudRecord {
    fn inline(path: String, bytes: Vec<u8>, mtime_ms: i64, tag: String) -> CloudRecord {
        CloudRecord {
            path,
            bytes,
            mtime_ms,
            tag,
            chunked: false,
            chunk_size: 0,
            chunk_session: None,
            chunk_count: 0,
        }
    }
}

/// The record name is a pure function of the path, so a write to a known path can
/// never mint a second record. The real bridge uses SHA-256 hex; what the tests
/// depend on is determinism, which this mimics.
fn cloud_record_name(path: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    format!("{hash:016x}")
}

#[derive(Debug)]
struct CloudState {
    records: BTreeMap<String, CloudRecord>,
    /// Acknowledged `writePart` bytes, keyed by `(path, session, part)` — the
    /// same identity the Swift bridge derives its part record name from. Parts
    /// are written immediately and stay invisible to `read` until the metadata
    /// record names their session; a newer session therefore stages beside the
    /// committed file instead of overwriting it.
    parts: BTreeMap<(String, String, i64), Vec<u8>>,
    tag_seq: u64,
    last_mtime: i64,
    page_size: usize,
    available: bool,
    detail: String,
    requests: Vec<String>,
}

impl CloudState {
    fn new() -> CloudState {
        CloudState {
            records: BTreeMap::new(),
            parts: BTreeMap::new(),
            tag_seq: 0,
            last_mtime: 0,
            page_size: 0,
            available: true,
            detail: "CloudKit container iCloud.test.container \u{2014} this app's own iCloud space"
                .to_string(),
            requests: Vec::new(),
        }
    }

    /// CloudKit's change tag is server-assigned and carries no ordering, so the
    /// fake must not hand out a monotonic counter: that would manufacture the
    /// ordering the real token lacks and hide a marker-ranking bug.
    fn next_tag(&mut self) -> String {
        self.tag_seq += 1;
        let mut mix = self
            .tag_seq
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .wrapping_add(0x1234_5678);
        mix ^= mix >> 29;
        mix = mix.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mix ^= mix >> 32;
        format!("{:08x}", mix & 0xffff_ffff)
    }

    /// Strictly increasing so two writes in one millisecond still order by the
    /// marker's timestamp key, the way a server clock would.
    fn next_mtime(&mut self) -> i64 {
        let now = now_ms();
        self.last_mtime = now.max(self.last_mtime + 1);
        self.last_mtime
    }

    /// The bridge owns the marker format: "{ordering key}|{change tag}", the key
    /// zero-padded to a fixed width so lexicographic ranking equals numeric.
    fn marker(record: &CloudRecord) -> String {
        format!("{:013}|{}", record.mtime_ms, record.tag)
    }

    /// Only the part after the first `|` is the change tag the container guards
    /// on; a marker with no `|` is treated as a bare tag.
    fn change_tag(marker: &str) -> &str {
        match marker.split_once('|') {
            Some((_, tag)) => tag,
            None => marker,
        }
    }

    fn stored(&self, path: &str) -> Option<&CloudRecord> {
        self.records.get(&cloud_record_name(path))
    }

    /// Bytes `read` / `list` report: the committed session's parts for a chunked
    /// file, inline bytes otherwise.
    fn size_of(&self, record: &CloudRecord) -> usize {
        if record.chunked {
            self.committed_parts(record)
                .iter()
                .map(|(_, bytes)| bytes.len())
                .sum()
        } else {
            record.bytes.len()
        }
    }

    fn committed_parts<'a>(&'a self, record: &CloudRecord) -> Vec<(i64, &'a Vec<u8>)> {
        let Some(session) = record.chunk_session.as_deref() else {
            return Vec::new();
        };
        let mut parts: Vec<(i64, &Vec<u8>)> = self
            .parts
            .iter()
            .filter(|((path, part_session, _), _)| path == &record.path && part_session == session)
            .map(|((_, _, index), bytes)| (*index, bytes))
            .collect();
        parts.sort_by_key(|(index, _)| *index);
        parts
    }
}

/// In-memory stand-in for the Swift bridge: it speaks the same JSON request/reply
/// protocol, so the Rust side of the boundary is exercised for real (paths,
/// base64 content, change tags as markers, typed error codes).
pub struct FakeCloudKit {
    state: Arc<Mutex<CloudState>>,
}

impl FakeCloudKit {
    pub fn new() -> FakeCloudKit {
        FakeCloudKit {
            state: Arc::new(Mutex::new(CloudState::new())),
        }
    }

    /// A bridge whose container is missing or not entitled: `probe` and every
    /// operation fail with KD_E_PROVIDER_UNAVAILABLE (code 4).
    pub fn unavailable(detail: &str) -> FakeCloudKit {
        let fake = FakeCloudKit::new();
        {
            let mut state = fake.state.lock().unwrap();
            state.available = false;
            state.detail = detail.to_string();
        }
        fake
    }

    pub fn set_page_size(&self, size: usize) {
        self.state.lock().unwrap().page_size = size;
    }

    /// The full version marker the container reports for `path`.
    pub fn marker_of(&self, path: &str) -> Option<String> {
        self.state
            .lock()
            .unwrap()
            .stored(path)
            .map(CloudState::marker)
    }

    pub fn tag_of(&self, path: &str) -> Option<String> {
        self.state
            .lock()
            .unwrap()
            .stored(path)
            .map(|record| record.tag.clone())
    }

    pub fn bytes_of(&self, path: &str) -> Option<Vec<u8>> {
        let state = self.state.lock().unwrap();
        state.stored(path).map(|record| {
            if record.chunked {
                state
                    .committed_parts(record)
                    .iter()
                    .flat_map(|(_, bytes)| bytes.iter().copied())
                    .collect()
            } else {
                record.bytes.clone()
            }
        })
    }

    /// Committed part count; zero for an inline record.
    pub fn part_count(&self, path: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .stored(path)
            .map(|record| record.chunk_count as usize)
            .unwrap_or(0)
    }

    /// Parts written by a session that is not the file's committed one. A live
    /// overwrite stages here; abort must empty it without touching the file.
    pub fn uncommitted_parts(&self, path: &str) -> usize {
        let state = self.state.lock().unwrap();
        let committed = state
            .stored(path)
            .and_then(|record| record.chunk_session.clone());
        state
            .parts
            .keys()
            .filter(|(part_path, session, _)| {
                part_path == path && Some(session) != committed.as_ref()
            })
            .count()
    }

    /// Paths currently held by the container, sorted by record name.
    pub fn paths(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .records
            .values()
            .map(|record| record.path.clone())
            .collect()
    }

    /// Another device writes this path: same record, new bytes and change tag.
    pub fn put_remote(&self, path: &str, bytes: &[u8]) -> String {
        let mut state = self.state.lock().unwrap();
        let tag = state.next_tag();
        let mtime_ms = state.next_mtime();
        let name = cloud_record_name(path);
        let record = CloudRecord::inline(path.to_string(), bytes.to_vec(), mtime_ms, tag);
        let marker = CloudState::marker(&record);
        state
            .parts
            .retain(|(part_path, _, _), _| part_path.as_str() != path);
        state.records.insert(name, record);
        marker
    }

    /// Operation names the connector sent, in order.
    pub fn ops(&self) -> Vec<String> {
        self.state.lock().unwrap().requests.clone()
    }
}

impl Default for FakeCloudKit {
    fn default() -> Self {
        Self::new()
    }
}

/// CloudKit error codes the bridge reports (tech_design.md §3.8).
const KD_CLOUD_INVALID: i32 = 1;
const KD_CLOUD_NOT_FOUND: i32 = 3;
const KD_CLOUD_UNAVAILABLE: i32 = 4;
const KD_CLOUD_STALE: i32 = 7;
const KD_CLOUD_STORAGE: i32 = 10;
const KD_CLOUD_UNSUPPORTED: i32 = 11;
const KD_CLOUD_INTERNAL: i32 = 12;

/// Part limit the real bridge enforces on `writePart`.
const CLOUD_PART_BYTES: usize = 16 * 1024 * 1024;

fn cloud_chunk_size(record: &CloudRecord) -> i64 {
    if record.chunked && record.chunk_size > 0 {
        record.chunk_size
    } else {
        CLOUD_PART_BYTES as i64
    }
}

fn cloud_expected_count(total: i64, chunk_size: i64) -> i64 {
    if total <= 0 || chunk_size <= 0 {
        0
    } else {
        (total + chunk_size - 1) / chunk_size
    }
}

fn cloud_part_count(state: &CloudState, record: &CloudRecord, chunk_size: i64) -> i64 {
    if record.chunked {
        record.chunk_count
    } else {
        cloud_expected_count(state.size_of(record) as i64, chunk_size)
    }
}

fn cloud_ok(payload: serde_json::Value) -> String {
    let mut object = match payload {
        serde_json::Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    object.insert("ok".to_string(), serde_json::Value::Bool(true));
    serde_json::Value::Object(object).to_string()
}

fn cloud_fail(code: i32, message: &str) -> String {
    serde_json::json!({"ok": false, "code": code, "message": message}).to_string()
}

/// CloudKit hands out an opaque continuation cursor, so the fake encodes one too:
/// a test that asserted a plain offset would be pinning the mock's invention.
fn cloud_encode_cursor(offset: usize) -> String {
    BASE64.encode(format!("page:{offset}"))
}

fn cloud_decode_cursor(cursor: &str) -> Option<usize> {
    let decoded = BASE64.decode(cursor.as_bytes()).ok()?;
    let text = String::from_utf8(decoded).ok()?;
    text.strip_prefix("page:")?.parse().ok()
}

impl CloudKitTransport for FakeCloudKit {
    fn call(&self, request: &str) -> Result<String> {
        let Ok(payload) = serde_json::from_str::<serde_json::Value>(request) else {
            return Ok(cloud_fail(KD_CLOUD_INVALID, "malformed bridge request"));
        };
        let Some(op) = payload.get("op").and_then(|value| value.as_str()) else {
            return Ok(cloud_fail(KD_CLOUD_INVALID, "malformed bridge request"));
        };
        let op = op.to_string();
        let mut state = self.state.lock().unwrap();
        state.requests.push(op.clone());

        let field = |key: &str| {
            payload
                .get(key)
                .and_then(|value| value.as_str())
                .map(str::to_string)
        };
        let number = |key: &str| payload.get(key).and_then(|value| value.as_i64());

        if op == "probe" {
            if !state.available {
                return Ok(cloud_fail(KD_CLOUD_UNAVAILABLE, &state.detail));
            }
            return Ok(cloud_ok(serde_json::json!({
                "available": true,
                "detail": state.detail,
            })));
        }
        if !state.available {
            return Ok(cloud_fail(KD_CLOUD_UNAVAILABLE, &state.detail));
        }

        match op.as_str() {
            "list" => {
                let prefix = field("prefix").unwrap_or_default();
                let offset = field("cursor")
                    .as_deref()
                    .and_then(cloud_decode_cursor)
                    .unwrap_or(0);
                // A prefix names a folder, so a child is the folder itself or
                // anything under `<prefix>/` — never a sibling like "notes.txt".
                let mut matching: Vec<&CloudRecord> = state
                    .records
                    .values()
                    .filter(|record| {
                        prefix.is_empty()
                            || record.path == prefix
                            || record.path.starts_with(&format!("{prefix}/"))
                    })
                    .collect();
                // The real query sorts by path, so paging must see a stable order.
                matching.sort_by(|a, b| a.path.cmp(&b.path));
                let limit = if state.page_size == 0 {
                    matching.len()
                } else {
                    state.page_size
                };
                let end = (offset + limit).min(matching.len());
                let slice = if offset < matching.len() {
                    &matching[offset..end]
                } else {
                    &[]
                };
                let entries: Vec<serde_json::Value> = slice
                    .iter()
                    .map(|record| {
                        serde_json::json!({
                            "path": record.path,
                            "size": state.size_of(record),
                            "mtimeMs": record.mtime_ms,
                            "marker": CloudState::marker(record),
                        })
                    })
                    .collect();
                let mut reply = serde_json::json!({"entries": entries});
                if end < matching.len() {
                    reply["next"] = serde_json::Value::String(cloud_encode_cursor(end));
                }
                Ok(cloud_ok(reply))
            }
            "read" => {
                let Some(path) = field("path") else {
                    return Ok(cloud_fail(
                        KD_CLOUD_INVALID,
                        "the bridge request is missing 'path'",
                    ));
                };
                match state.stored(&path) {
                    Some(record) => Ok(cloud_ok(serde_json::json!({
                        "data": BASE64.encode(&record.bytes),
                    }))),
                    None => Ok(cloud_fail(
                        KD_CLOUD_NOT_FOUND,
                        &format!("{path}: no such record"),
                    )),
                }
            }
            "write" => {
                let (Some(path), Ok(bytes)) = (
                    field("path"),
                    BASE64.decode(field("data").unwrap_or_default().as_bytes()),
                ) else {
                    return Ok(cloud_fail(KD_CLOUD_INVALID, "bad write request"));
                };
                let expect = field("expect");
                // Resolve the optimistic guard against the change tag before
                // mutating: a conditional write must fail without touching the
                // stored bytes.
                if expect.is_some() {
                    match state.stored(&path).map(|record| record.tag.clone()) {
                        None => {
                            return Ok(cloud_fail(
                                KD_CLOUD_STALE,
                                &format!("{path}: the record no longer exists"),
                            ))
                        }
                        Some(tag)
                            if expect.as_deref().map(CloudState::change_tag)
                                != Some(tag.as_str()) =>
                        {
                            return Ok(cloud_fail(
                                KD_CLOUD_STALE,
                                &format!("{path}: the record changed on another device"),
                            ))
                        }
                        Some(_) => {}
                    }
                }
                let tag = state.next_tag();
                let mtime_ms = state.next_mtime();
                let record = CloudRecord::inline(path.clone(), bytes, mtime_ms, tag);
                let marker = CloudState::marker(&record);
                state
                    .parts
                    .retain(|(part_path, _, _), _| part_path.as_str() != path);
                state
                    .records
                    .insert(cloud_record_name(&record.path), record);
                Ok(cloud_ok(serde_json::json!({"marker": marker})))
            }
            "delete" => {
                let Some(path) = field("path") else {
                    return Ok(cloud_fail(
                        KD_CLOUD_INVALID,
                        "the bridge request is missing 'path'",
                    ));
                };
                let expect = field("expect");
                let current = state.stored(&path).map(|record| record.tag.clone());
                let Some(current) = current else {
                    return Ok(cloud_fail(
                        KD_CLOUD_NOT_FOUND,
                        &format!("{path}: no such record"),
                    ));
                };
                if expect
                    .as_deref()
                    .map(CloudState::change_tag)
                    .is_some_and(|tag| tag != current)
                {
                    return Ok(cloud_fail(
                        KD_CLOUD_STALE,
                        &format!("{path}: the record changed on another device"),
                    ));
                }
                state.records.remove(&cloud_record_name(&path));
                state
                    .parts
                    .retain(|(part_path, _, _), _| part_path.as_str() != path);
                Ok(cloud_ok(serde_json::json!({})))
            }
            "readBegin" => {
                let Some(path) = field("path") else {
                    return Ok(cloud_fail(
                        KD_CLOUD_INVALID,
                        "the bridge request is missing 'path'",
                    ));
                };
                let Some(record) = state.stored(&path).cloned() else {
                    return Ok(cloud_fail(
                        KD_CLOUD_NOT_FOUND,
                        &format!("{path}: no such record"),
                    ));
                };
                let chunk_size = cloud_chunk_size(&record);
                let size = state.size_of(&record) as i64;
                let count = cloud_part_count(&state, &record, chunk_size);
                Ok(cloud_ok(serde_json::json!({
                    "size": size,
                    "chunked": record.chunked,
                    "count": count,
                    "chunkSize": chunk_size,
                    "marker": CloudState::marker(&record),
                })))
            }
            "readPart" => {
                let (Some(path), Some(part)) = (field("path"), number("part")) else {
                    return Ok(cloud_fail(KD_CLOUD_INVALID, "bad readPart request"));
                };
                let Some(record) = state.stored(&path).cloned() else {
                    return Ok(cloud_fail(
                        KD_CLOUD_NOT_FOUND,
                        &format!("{path}: no such record"),
                    ));
                };
                let chunk_size = cloud_chunk_size(&record);
                let count = cloud_part_count(&state, &record, chunk_size);
                if part < 0 || part >= count {
                    return Ok(cloud_fail(
                        KD_CLOUD_INVALID,
                        &format!("{path}: part {part} is outside 0..<{count}"),
                    ));
                }
                if record.chunked {
                    // Only the committed session's parts are file content; a
                    // staging overwrite lives under its own session key.
                    let Some(session) = record.chunk_session.as_deref() else {
                        return Ok(cloud_fail(
                            KD_CLOUD_STORAGE,
                            &format!("{path}: the metadata names no upload session"),
                        ));
                    };
                    match state.parts.get(&(path.clone(), session.to_string(), part)) {
                        Some(bytes) => Ok(cloud_ok(serde_json::json!({
                            "data": BASE64.encode(bytes),
                        }))),
                        None => Ok(cloud_fail(
                            KD_CLOUD_STORAGE,
                            &format!("{path}: part {part} is missing from the committed upload"),
                        )),
                    }
                } else {
                    let start = (part * chunk_size) as usize;
                    let end = ((part + 1) * chunk_size).min(record.bytes.len() as i64) as usize;
                    Ok(cloud_ok(serde_json::json!({
                        "data": BASE64.encode(&record.bytes[start..end]),
                    })))
                }
            }
            "writeBegin" => {
                let (Some(path), Some(total), Some(count), Some(chunk_size)) = (
                    field("path"),
                    number("total"),
                    number("count"),
                    number("chunkSize"),
                ) else {
                    return Ok(cloud_fail(KD_CLOUD_INVALID, "bad writeBegin request"));
                };
                if total <= 0 || chunk_size <= 0 || count != cloud_expected_count(total, chunk_size)
                {
                    return Ok(cloud_fail(
                        KD_CLOUD_INVALID,
                        &format!("{path}: {total} bytes do not fit {count} parts of {chunk_size}"),
                    ));
                }
                if let Some(expect) = field("expect") {
                    match state.stored(&path).map(|record| record.tag.clone()) {
                        None => {
                            return Ok(cloud_fail(
                                KD_CLOUD_STALE,
                                &format!("{path}: the record no longer exists"),
                            ))
                        }
                        Some(tag) if CloudState::change_tag(&expect) != tag => {
                            return Ok(cloud_fail(
                                KD_CLOUD_STALE,
                                &format!("{path}: the record changed on another device"),
                            ))
                        }
                        Some(_) => {}
                    }
                }
                let session = format!("session-{}", state.next_tag());
                Ok(cloud_ok(serde_json::json!({"session": session})))
            }
            "writePart" => {
                let (Some(path), Some(session), Some(part)) =
                    (field("path"), field("session"), number("part"))
                else {
                    return Ok(cloud_fail(KD_CLOUD_INVALID, "bad writePart request"));
                };
                let Ok(bytes) = BASE64.decode(field("data").unwrap_or_default().as_bytes()) else {
                    return Ok(cloud_fail(
                        KD_CLOUD_INVALID,
                        &format!("{path}: bad part content"),
                    ));
                };
                if part < 0 || session.is_empty() || bytes.len() > CLOUD_PART_BYTES {
                    return Ok(cloud_fail(KD_CLOUD_INVALID, "bad writePart request"));
                }
                // The real bridge writes the part record immediately, named by
                // (path, session, part), so a staging overwrite cannot replace
                // the committed file's parts.
                state.parts.insert((path, session, part), bytes);
                Ok(cloud_ok(serde_json::json!({})))
            }
            "writeCommit" => {
                let (Some(path), Some(session), Some(count), Some(total), Some(chunk_size)) = (
                    field("path"),
                    field("session"),
                    number("count"),
                    number("total"),
                    number("chunkSize"),
                ) else {
                    return Ok(cloud_fail(KD_CLOUD_INVALID, "bad writeCommit request"));
                };
                if count <= 0
                    || total <= 0
                    || chunk_size <= 0
                    || count != cloud_expected_count(total, chunk_size)
                {
                    return Ok(cloud_fail(
                        KD_CLOUD_INVALID,
                        &format!("{path}: {total} bytes do not fit {count} parts of {chunk_size}"),
                    ));
                }
                if let Some(expect) = field("expect") {
                    match state.stored(&path).map(|record| record.tag.clone()) {
                        None => {
                            return Ok(cloud_fail(
                                KD_CLOUD_STALE,
                                &format!("{path}: the record no longer exists"),
                            ))
                        }
                        Some(tag) if CloudState::change_tag(&expect) != tag => {
                            return Ok(cloud_fail(
                                KD_CLOUD_STALE,
                                &format!("{path}: the record changed on another device"),
                            ))
                        }
                        Some(_) => {}
                    }
                }
                let name = cloud_record_name(&path);
                let mut assembled = 0usize;
                for index in 0..count {
                    let Some(bytes) = state.parts.get(&(path.clone(), session.clone(), index))
                    else {
                        return Ok(cloud_fail(
                            KD_CLOUD_INTERNAL,
                            &format!(
                                "{path}: part {index} of this upload is missing; restart the upload"
                            ),
                        ));
                    };
                    assembled += bytes.len();
                }
                if assembled as i64 != total {
                    return Ok(cloud_fail(
                        KD_CLOUD_INTERNAL,
                        &format!("{path}: parts assemble {assembled} of {total} bytes"),
                    ));
                }
                let tag = state.next_tag();
                let mtime_ms = state.next_mtime();
                let record = CloudRecord {
                    path: path.clone(),
                    bytes: Vec::new(),
                    mtime_ms,
                    tag,
                    chunked: true,
                    chunk_size,
                    chunk_session: Some(session.clone()),
                    chunk_count: count,
                };
                let marker = CloudState::marker(&record);
                // This session is the file's bytes now. Parts of a superseded
                // session are unreachable garbage and are dropped, mirroring the
                // bridge's best-effort cleanup.
                state.parts.retain(|(part_path, part_session, _), _| {
                    part_path != &path || part_session == &session
                });
                state.records.insert(name, record);
                Ok(cloud_ok(serde_json::json!({"marker": marker})))
            }
            "writeAbort" => {
                let (Some(path), Some(session)) = (field("path"), field("session")) else {
                    return Ok(cloud_fail(KD_CLOUD_INVALID, "bad writeAbort request"));
                };
                // A session that is already committed owns the live bytes: a
                // caller retrying an upload whose commit ack was lost may abort
                // the very session that succeeded.
                if state
                    .stored(&path)
                    .filter(|record| record.chunked)
                    .and_then(|record| record.chunk_session.as_deref())
                    == Some(session.as_str())
                {
                    return Ok(cloud_ok(serde_json::json!({})));
                }
                state.parts.retain(|(part_path, part_session, _), _| {
                    part_path != &path || part_session.as_str() != session
                });
                Ok(cloud_ok(serde_json::json!({})))
            }
            other => Ok(cloud_fail(
                KD_CLOUD_UNSUPPORTED,
                &format!("unsupported bridge operation: {other}"),
            )),
        }
    }
}

/// In-memory connector with controllable write failures.
#[derive(Clone)]
pub struct MemoryConnector {
    pub files: Arc<Mutex<HashMap<String, MemoryFile>>>,
    /// Remaining write failures; `usize::MAX` means "always offline".
    pub fail_writes: Arc<AtomicUsize>,
    pub writes: Arc<AtomicUsize>,
    pub reads: Arc<AtomicUsize>,
    pub marker_seq: Arc<AtomicUsize>,
    /// Uncommitted chunk parts keyed by `<session_ref>#<part>`.
    pub chunks: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    /// Every `write_chunk` call, so tests can prove a resume skips landed parts.
    pub chunk_writes: Arc<Mutex<Vec<(String, i64)>>>,
}

#[derive(Debug, Clone)]
pub struct MemoryFile {
    pub bytes: Vec<u8>,
    pub version: u64,
}

impl MemoryConnector {
    pub fn new() -> MemoryConnector {
        MemoryConnector {
            files: Arc::new(Mutex::new(HashMap::new())),
            fail_writes: Arc::new(AtomicUsize::new(0)),
            writes: Arc::new(AtomicUsize::new(0)),
            reads: Arc::new(AtomicUsize::new(0)),
            marker_seq: Arc::new(AtomicUsize::new(0)),
            chunks: Arc::new(Mutex::new(HashMap::new())),
            chunk_writes: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn offline() -> MemoryConnector {
        let connector = MemoryConnector::new();
        connector.fail_writes.store(usize::MAX, Ordering::SeqCst);
        connector
    }

    pub fn fail_next(&self, count: usize) {
        self.fail_writes.store(count, Ordering::SeqCst);
    }

    pub fn bytes_of(&self, path: &str) -> Option<Vec<u8>> {
        self.files
            .lock()
            .unwrap()
            .get(path)
            .map(|f| f.bytes.clone())
    }

    /// Simulate another client writing this path: new bytes, new marker.
    pub fn put_remote(&self, path: &str, bytes: &[u8]) {
        let version = self.marker_seq.fetch_add(1, Ordering::SeqCst) as u64 + 1;
        self.files.lock().unwrap().insert(
            path.to_string(),
            MemoryFile {
                bytes: bytes.to_vec(),
                version,
            },
        );
    }

    fn store(&self, path: &str, bytes: &[u8]) -> String {
        let version = self.marker_seq.fetch_add(1, Ordering::SeqCst) as u64 + 1;
        self.files.lock().unwrap().insert(
            path.to_string(),
            MemoryFile {
                bytes: bytes.to_vec(),
                version,
            },
        );
        marker_for(version)
    }
}

impl Connector for MemoryConnector {
    fn kind(&self) -> &'static str {
        "memory"
    }

    fn probe(&self) -> Result<ProbeInfo> {
        Ok(ProbeInfo {
            kind: "memory".into(),
            label: "Memory".into(),
            available: true,
            detail: "test connector".into(),
        })
    }

    fn list(&self, prefix: &str, _cursor: Option<&str>) -> Result<Page> {
        let files = self.files.lock().unwrap();
        let mut entries: Vec<RemoteEntry> = files
            .iter()
            .filter(|(path, _)| parent_of(path) == prefix.trim_matches('/'))
            .map(|(path, file)| RemoteEntry {
                path: path.clone(),
                marker: Some(marker_for(file.version)),
                mtime: Some(1_600_000_000_000),
                size: file.bytes.len() as i64,
                is_dir: false,
            })
            .collect();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(Page {
            entries,
            next: None,
        })
    }

    fn read(&self, path: &str) -> Result<Vec<u8>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.files
            .lock()
            .unwrap()
            .get(path)
            .map(|f| f.bytes.clone())
            .ok_or_else(|| KdError::not_found(format!("{path}: not found")))
    }

    fn write(&self, path: &str, bytes: &[u8], expect: Option<&str>) -> Result<Option<String>> {
        let remaining = self.fail_writes.load(Ordering::SeqCst);
        if remaining > 0 {
            if remaining != usize::MAX {
                self.fail_writes.store(remaining - 1, Ordering::SeqCst);
            }
            return Err(KdError::network("simulated offline"));
        }
        if let Some(expected) = expect {
            let current = self
                .files
                .lock()
                .unwrap()
                .get(path)
                .map(|f| marker_for(f.version));
            if current.as_deref() != Some(expected) {
                return Err(KdError::stale(format!("{path}: remote changed")));
            }
        }
        let marker = self.store(path, bytes);
        self.writes.fetch_add(1, Ordering::SeqCst);
        Ok(Some(marker))
    }

    fn delete(&self, path: &str, _expect: Option<&str>) -> Result<()> {
        self.files.lock().unwrap().remove(path);
        Ok(())
    }

    fn begin_chunked(&self, path: &str, total: u64, _expect: Option<&str>) -> Result<ChunkSession> {
        self.chunks
            .lock()
            .unwrap()
            .retain(|key, _| !key.starts_with(&format!("mem:{path}#")));
        let mut session = chunk_plan(path, total, 4)?;
        session.session_ref = format!("mem:{path}");
        Ok(session)
    }

    fn write_chunk(&self, session: &ChunkSession, part: i64, bytes: &[u8]) -> Result<()> {
        chunk_range(session, part)?;
        let key = format!("{}#{}", session.session_ref, part);
        self.chunk_writes
            .lock()
            .unwrap()
            .push((session.path.clone(), part));
        self.chunks.lock().unwrap().insert(key, bytes.to_vec());
        Ok(())
    }

    fn finish_chunked(
        &self,
        session: &ChunkSession,
        _expect: Option<&str>,
    ) -> Result<Option<String>> {
        let mut assembled = Vec::new();
        for part in 0..session.total_parts {
            let key = format!("{}#{}", session.session_ref, part);
            let bytes = self
                .chunks
                .lock()
                .unwrap()
                .get(&key)
                .cloned()
                .ok_or_else(|| KdError::network(format!("missing chunk part {part}")))?;
            assembled.extend_from_slice(&bytes);
        }
        self.chunks
            .lock()
            .unwrap()
            .retain(|key, _| !key.starts_with(&format!("{}#", session.session_ref)));
        let marker = self.store(&session.path, &assembled);
        self.writes.fetch_add(1, Ordering::SeqCst);
        Ok(Some(marker))
    }
}

fn marker_for(version: u64) -> String {
    format!("v{version:08}")
}
