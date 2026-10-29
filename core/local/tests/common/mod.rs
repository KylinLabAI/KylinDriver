//! Shared integration-test fixtures: a tiny WebDAV server, a fake HUAWEI Drive
//! Kit endpoint, and an in-memory connector that can simulate network failures.

#![allow(dead_code)]

use kylindriver::connector::Connector;
use kylindriver::error::{KdError, Result};
use kylindriver::model::{ChunkSession, Page, ProbeInfo, RemoteEntry};
use std::collections::HashMap;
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

        let thread_state = state.clone();
        let thread_stop = stop.clone();
        let thread_digest = digest_only.clone();
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match server.recv_timeout(Duration::from_millis(50)) {
                    Ok(Some(request)) => handle_request(request, &thread_state, &thread_digest),
                    Ok(None) => continue,
                    Err(_) => break,
                }
            }
        });

        FakeDav {
            base_url: format!("http://127.0.0.1:{port}/dav/"),
            state,
            digest_only,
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
) {
    let method = request.method().as_str().to_string();
    let path = logical_path(request.url());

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
        let mut response = Response::empty(StatusCode(401));
        response.add_header(
            Header::from_bytes(
                &b"WWW-Authenticate"[..],
                &b"Digest realm=\"test\", nonce=\"abc\", qop=\"auth\""[..],
            )
            .unwrap(),
        );
        let _ = request.respond(response);
        return;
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

/// In-memory connector with controllable write failures.
#[derive(Clone)]
pub struct MemoryConnector {
    pub files: Arc<Mutex<HashMap<String, MemoryFile>>>,
    /// Remaining write failures; `usize::MAX` means "always offline".
    pub fail_writes: Arc<AtomicUsize>,
    pub writes: Arc<AtomicUsize>,
    pub reads: Arc<AtomicUsize>,
    pub marker_seq: Arc<AtomicUsize>,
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

    fn begin_chunked(&self, _path: &str, _total: u64) -> Result<ChunkSession> {
        Err(KdError::unsupported("test connector has no chunked upload"))
    }
}

fn marker_for(version: u64) -> String {
    format!("v{version:08}")
}
