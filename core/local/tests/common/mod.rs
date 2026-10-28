//! Shared integration-test fixtures: a tiny WebDAV server and an in-memory
//! connector that can simulate network failures.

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
