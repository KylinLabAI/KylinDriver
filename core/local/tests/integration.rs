//! End-to-end tests through the public Rust API, the connector trait, and the C ABI.
//!
//! These cover the behaviours that unit tests cannot: a real HTTP WebDAV round
//! trip, a HUAWEI Drive REST round trip, local-first reads while offline, durable
//! retry, LWW conflict resolution, vault sealing at the remote boundary, client
//! isolation, and the two-call FFI buffer protocol.

mod common;

use common::{FakeCloudKit, FakeDav, FakeDriveKit, MemoryConnector};
use kylindriver::api::{ClientConfig, ConnectRequest, StorageClient, SyncOptions};
use kylindriver::connector::huawei::HuaweiDriveConnector;
use kylindriver::connector::icloud::ICloudConnector;
use kylindriver::connector::webdav::WebDavConnector;
use kylindriver::connector::Connector;
use kylindriver::content::FsBlobStore;
use kylindriver::cred::{load_json, store_json, CredStore, MemoryCredStore, OAuthCredential};
use kylindriver::error::{KdCode, KdError, KD_E_BUFFER_TOO_SMALL, KD_E_INVALID_ARG, KD_OK};
use kylindriver::logger::NullLogger;
use kylindriver::meta::{MetaStore, SqliteStore};
use kylindriver::model::{
    now_ms, ChunkManifest, ChunkSession, Lww, Page, ProbeInfo, ProviderConfig, QueueItem, Record,
    RemoteEntry, StatusKind, Winner, OP_PUT, STATE_CLEAN,
};
use kylindriver::sync::{CollectingSink, StatusHub, SyncEngine, SyncPolicy};
use std::ffi::CString;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

fn test_client(dir: &Path) -> Arc<StorageClient> {
    let mut config = ClientConfig::new(dir.to_string_lossy().to_string());
    // Request-driven only: tests call flush_all explicitly.
    config.interval_ms = 0;
    config.cred_store = Some(Arc::new(MemoryCredStore::new()));
    config.logger = Some(Arc::new(NullLogger));
    StorageClient::new(config).expect("create client")
}

fn add_provider(client: &StorageClient, id: &str, kind: &str) {
    client
        .meta()
        .upsert_provider(&ProviderConfig::new(id, kind, "Test", "test", None))
        .expect("insert provider");
}

fn wait_for<F: FnMut() -> bool>(what: &str, mut predicate: F) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if predicate() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

#[test]
fn webdav_connector_roundtrip_and_stale_write() {
    let dav = FakeDav::start();
    let connector = WebDavConnector::new(dav.base_url(), "alice", "app-password").unwrap();

    assert!(connector.list("", None).unwrap().entries.is_empty());

    let marker1 = connector
        .write("notes/a.txt", b"one", None)
        .unwrap()
        .expect("WebDAV returns an ETag");
    assert_eq!(dav.bytes_of("notes/a.txt").as_deref(), Some(&b"one"[..]));
    assert_eq!(connector.read("notes/a.txt").unwrap(), b"one");

    let page = connector.list("notes", None).unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].path, "notes/a.txt");
    assert_eq!(page.entries[0].marker.as_deref(), Some(marker1.as_str()));
    assert_eq!(page.entries[0].size, 3);
    assert!(!page.entries[0].is_dir);

    // A stale optimistic marker must fail without touching the remote bytes.
    let err = connector
        .write("notes/a.txt", b"two", Some("\"bogus\""))
        .unwrap_err();
    assert_eq!(err.code, KdCode::Stale);
    assert_eq!(connector.read("notes/a.txt").unwrap(), b"one");

    let marker2 = connector
        .write("notes/a.txt", b"two", Some(&marker1))
        .unwrap()
        .unwrap();
    assert_ne!(marker1, marker2);
    assert_eq!(connector.read("notes/a.txt").unwrap(), b"two");

    assert_eq!(
        connector
            .delete("notes/a.txt", Some("\"bogus\""))
            .unwrap_err()
            .code,
        KdCode::Stale
    );
    connector.delete("notes/a.txt", Some(&marker2)).unwrap();
    assert!(connector.list("notes", None).unwrap().entries.is_empty());
    assert_eq!(
        connector.read("notes/a.txt").unwrap_err().code,
        KdCode::NotFound
    );

    let auth = dav.state.lock().unwrap().auth_headers.clone();
    assert!(!auth.is_empty(), "connector must send credentials");
    assert!(auth.iter().all(|header| header.starts_with("Basic ")));
}

#[test]
fn webdav_digest_supports_conditional_writes_and_deletes() {
    let dav = FakeDav::start();
    dav.digest_only.store(true, Ordering::SeqCst);
    let connector = WebDavConnector::new(dav.base_url(), "u", "p").unwrap();

    let first = connector
        .write("notes/conditional.txt", b"v1", None)
        .unwrap()
        .expect("PUT returns a marker");
    let second = connector
        .write("notes/conditional.txt", b"v2", Some(first.as_str()))
        .unwrap()
        .expect("conditional PUT returns a marker");
    assert_ne!(first, second);

    // A stale marker must still fail as `KD_E_STALE` even though the request is
    // replayed once with a Digest header.
    let err = connector
        .write("notes/conditional.txt", b"v3", Some(first.as_str()))
        .unwrap_err();
    assert_eq!(err.code, KdCode::Stale);
    assert_eq!(connector.read("notes/conditional.txt").unwrap(), b"v2");

    connector
        .delete("notes/conditional.txt", Some(second.as_str()))
        .unwrap();
    assert_eq!(
        connector.read("notes/conditional.txt").unwrap_err().code,
        KdCode::NotFound
    );
}

#[test]
fn webdav_digest_unsupported_algorithm_is_reported_as_unsupported() {
    let dav = FakeDav::start();
    dav.digest_only.store(true, Ordering::SeqCst);
    dav.digest_unsupported.store(true, Ordering::SeqCst);
    let connector = WebDavConnector::new(dav.base_url(), "u", "p").unwrap();

    let err = connector.list("", None).unwrap_err();
    assert_eq!(err.code, KdCode::Unsupported);
    assert!(err.message.to_ascii_lowercase().contains("digest"));
}

#[test]
fn webdav_digest_wrong_credentials_map_to_auth_required() {
    let dav = FakeDav::start();
    dav.digest_only.store(true, Ordering::SeqCst);
    let connector = WebDavConnector::new(dav.base_url(), "u", "wrong").unwrap();

    // Basic fails, the Digest retry fails too; a second 401 after a real Digest
    // attempt means bad credentials, not an unimplemented algorithm.
    let err = connector.list("", None).unwrap_err();
    assert_eq!(err.code, KdCode::AuthRequired);
}

#[test]
fn webdav_digest_only_server_authenticates_after_the_challenge() {
    let dav = FakeDav::start();
    dav.digest_only.store(true, Ordering::SeqCst);
    let connector = WebDavConnector::new(dav.base_url(), "u", "p").unwrap();

    // First call pays the Basic round trip, caches the challenge, and retries
    // with a Digest header the server can verify.
    let marker = connector
        .write("notes/digest.txt", b"secret", None)
        .unwrap()
        .expect("digest-authenticated PUT returns a marker");
    assert_eq!(connector.read("notes/digest.txt").unwrap(), b"secret");
    assert_eq!(connector.list("notes", None).unwrap().entries.len(), 1);

    // The cached challenge means later calls go straight to Digest: one 401, then
    // success for the first call, and no 401 at all afterwards.
    let auth = dav.state.lock().unwrap().auth_headers.clone();
    assert!(auth
        .first()
        .is_some_and(|header| header.starts_with("Basic ")));
    assert!(
        auth.iter().any(|header| header.starts_with("Digest ")),
        "connector must answer the challenge: {auth:?}"
    );
    let before = dav.request_count();
    connector.read("notes/digest.txt").unwrap();
    assert_eq!(
        dav.request_count(),
        before + 1,
        "a cached Digest challenge must not cost an extra 401 round trip"
    );
    assert!(marker.starts_with('"'));
}

#[test]
fn local_first_put_get_works_while_offline() {
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(dir.path());
    let provider = "p-offline";
    add_provider(&client, provider, "webdav");
    let connector = MemoryConnector::offline();
    client
        .sync_engine()
        .register_connector(provider, Arc::new(connector.clone()));

    client.put(provider, "notes/a.txt", b"local bytes").unwrap();

    // Readable immediately, before any successful flush.
    assert_eq!(client.get(provider, "notes/a.txt").unwrap(), b"local bytes");
    wait_for("queued write", || client.queue_stats().unwrap().0 == 1);

    let _ = client.sync_engine().flush_all();
    let (pending, oldest) = client.queue_stats().unwrap();
    assert_eq!(pending, 1, "failed writes stay queued");
    assert!(oldest.is_some());
    assert!(connector.bytes_of("notes/a.txt").is_none());
    let record = client
        .meta()
        .get_record(provider, "notes/a.txt")
        .unwrap()
        .unwrap();
    assert_eq!(record.state, "local_dirty");
}

/// A connector whose remote listing always fails, like an unreachable drive.
struct UnreachableConnector;

impl Connector for UnreachableConnector {
    fn kind(&self) -> &'static str {
        "webdav"
    }

    fn probe(&self) -> kylindriver::error::Result<ProbeInfo> {
        Ok(ProbeInfo {
            kind: "webdav".into(),
            label: "WebDAV".into(),
            available: true,
            detail: String::new(),
        })
    }

    fn list(&self, _prefix: &str, _cursor: Option<&str>) -> kylindriver::error::Result<Page> {
        Err(KdError::network("drive is unreachable"))
    }

    fn read(&self, _path: &str) -> kylindriver::error::Result<Vec<u8>> {
        Err(KdError::network("drive is unreachable"))
    }

    fn write(
        &self,
        _path: &str,
        _bytes: &[u8],
        _expect: Option<&str>,
    ) -> kylindriver::error::Result<Option<String>> {
        Err(KdError::network("drive is unreachable"))
    }

    fn delete(&self, _path: &str, _expect: Option<&str>) -> kylindriver::error::Result<()> {
        Err(KdError::network("drive is unreachable"))
    }
}

/// ui_design.md §4.6: a failed pass must not leave `Syncing` as the retained
/// event — the status card would then show progress that never finishes and
/// drop the "Try again" affordance.
#[test]
fn failed_sync_pass_ends_with_a_terminal_status_event() {
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(dir.path());
    let provider = "p-unreachable";
    add_provider(&client, provider, "webdav");
    client
        .sync_engine()
        .register_connector(provider, Arc::new(UnreachableConnector));

    let sink = Arc::new(CollectingSink::new());
    client.status_hub().set_sink(Some(sink.clone()));

    let err = client
        .sync_engine()
        .sync_pass(provider, false)
        .expect_err("listing fails");
    assert_eq!(err.code, KdCode::Network);

    let events = sink.events();
    assert!(
        events.iter().any(|event| event.kind == StatusKind::Syncing),
        "the pass announces progress before it fails: {events:?}"
    );
    let last = events.last().expect("status events");
    assert_eq!(
        last.kind,
        StatusKind::Error,
        "a failed pass must end with a terminal event: {events:?}"
    );
    assert_eq!(last.provider_id, provider);
    assert_eq!(last.error_code, err.code.as_i32());
    assert!(!last.message.is_empty());
}

#[test]
fn queued_write_retries_after_backoff_and_then_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(dir.path());
    let provider = "p-retry";
    add_provider(&client, provider, "webdav");
    let connector = MemoryConnector::new();
    connector.fail_next(1);
    client
        .sync_engine()
        .register_connector(provider, Arc::new(connector.clone()));

    client.put(provider, "a.txt", b"payload").unwrap();
    wait_for("first failure recorded", || {
        client
            .meta()
            .due_queue(i64::MAX, 10)
            .unwrap()
            .iter()
            .any(|item| item.last_error.is_some())
    });

    let due = client.meta().due_queue(i64::MAX, 10).unwrap();
    assert_eq!(due.len(), 1);
    let item = &due[0];
    assert!(item.attempts >= 1);
    assert!(item
        .last_error
        .as_deref()
        .unwrap_or("")
        .contains("KD_E_NETWORK"));

    // Clear the jittered backoff so the retry is immediately due.
    client.meta().fail_queue(item.id, 0, Some(0), "").unwrap();
    wait_for("successful retry", || {
        let _ = client.sync_engine().flush_all();
        client.queue_stats().unwrap().0 == 0
    });

    assert_eq!(
        connector.bytes_of("a.txt").as_deref(),
        Some(&b"payload"[..])
    );
    let record = client
        .meta()
        .get_record(provider, "a.txt")
        .unwrap()
        .unwrap();
    assert_eq!(record.state, STATE_CLEAN);
    assert!(record.remote_marker.is_some());
}

/// An explicit host sync request (with or without the restore probe) is the
/// reconnect signal: queued writes armed with a future retry time must flush
/// immediately and emit the normal status events instead of waiting for the
/// backoff or the periodic tick.
#[test]
fn explicit_sync_flushes_backed_off_queue_immediately() {
    for restore_probe in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let client = test_client(dir.path());
        let provider = "p-reconnect";
        add_provider(&client, provider, "webdav");
        let connector = MemoryConnector::new();
        connector.fail_next(1);
        client
            .sync_engine()
            .register_connector(provider, Arc::new(connector.clone()));
        let sink = Arc::new(CollectingSink::new());
        client.status_hub().set_sink(Some(sink.clone()));

        client.put(provider, "a.txt", b"payload").unwrap();
        wait_for("first failure recorded", || {
            client
                .meta()
                .due_queue(i64::MAX, 10)
                .unwrap()
                .iter()
                .any(|item| item.last_error.is_some())
        });
        let mut armed = client.meta().due_queue(i64::MAX, 10).unwrap();
        let item = armed.remove(0);
        assert!(
            item.next_retry_at.is_some_and(|at| at > now_ms()),
            "the first failure must arm a future retry: {item:?}"
        );
        // Push the retry far enough out that no timer-based retry can finish
        // the write inside the bound; only the explicit sync can drain it.
        client
            .meta()
            .fail_queue(item.id, item.attempts, Some(now_ms() + 60_000), "")
            .unwrap();

        let started = Instant::now();
        client
            .sync(provider, SyncOptions { restore_probe })
            .unwrap();
        wait_for("reconnect sync drained the queue", || {
            client.queue_stats().unwrap().0 == 0
        });
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "reconnect sync (restore_probe={restore_probe}) took {:?}",
            started.elapsed()
        );
        assert_eq!(
            connector.bytes_of("a.txt").as_deref(),
            Some(&b"payload"[..])
        );
        let events = sink.events();
        assert!(events.iter().any(|event| event.kind == StatusKind::Syncing));
        assert!(events
            .iter()
            .any(|event| event.kind == StatusKind::Progress));
        assert!(events.iter().any(|event| event.kind == StatusKind::Idle));
    }
}

/// Regression (TODO-016): reopening a client over an existing data directory
/// must let the explicit reconnect sync drain a restored queue row even when
/// the worker's retry timer fires before the host reconnects. With an empty
/// in-memory credential store that pre-connect retry fails `KD_E_AUTH_REQUIRED`
/// and parks the row as dead-letter (`attempts > 20`); the reconnect sync must
/// revive and flush it within the documented two-second reconnect bound.
#[test]
fn reopened_client_reconnect_sync_revives_and_flushes_restored_queue_row() {
    let dir = tempfile::tempdir().unwrap();
    let provider = "p-restart";
    {
        let first = test_client(dir.path());
        add_provider(&first, provider, "webdav");
        let offline = MemoryConnector::new();
        offline.fail_next(1);
        first
            .sync_engine()
            .register_connector(provider, Arc::new(offline));
        first.put(provider, "queued.txt", b"after restart").unwrap();
        wait_for("first offline failure recorded", || {
            first
                .meta()
                .due_queue(i64::MAX, 10)
                .unwrap()
                .iter()
                .any(|item| item.last_error.is_some())
        });
        let mut armed = first.meta().due_queue(i64::MAX, 10).unwrap();
        let item = armed.remove(0);
        // Make the retry due immediately so the reopened client's worker runs it
        // before connect() has populated the fresh credential store/connector.
        first
            .meta()
            .fail_queue(item.id, 1, Some(now_ms() - 1), "offline")
            .unwrap();
    }

    let mut config = ClientConfig::new(dir.path().to_string_lossy().to_string());
    config.interval_ms = 60_000;
    config.cred_store = Some(Arc::new(MemoryCredStore::new()));
    config.logger = Some(Arc::new(NullLogger));
    let reopened = StorageClient::new(config).expect("reopen client");
    wait_for("pre-connect retry parked the restored row", || {
        reopened.queue_stats().unwrap().0 == 0
    });

    // Host reconnect: credentials/connector are now available and the host asks
    // for a sync. The parked row must be revived and flushed, not left stuck.
    let connector = MemoryConnector::new();
    reopened
        .sync_engine()
        .register_connector(provider, Arc::new(connector.clone()));
    let started = Instant::now();
    reopened
        .sync(
            provider,
            SyncOptions {
                restore_probe: false,
            },
        )
        .unwrap();
    let mut drained_at = None;
    while started.elapsed() < Duration::from_secs(2) {
        if reopened.queue_stats().unwrap().0 == 0
            && connector.bytes_of("queued.txt").as_deref() == Some(&b"after restart"[..])
        {
            drained_at = Some(started.elapsed());
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        connector.bytes_of("queued.txt").as_deref(),
        Some(&b"after restart"[..]),
        "reconnect sync must revive and flush the restored dead-letter row"
    );
    assert_eq!(reopened.queue_stats().unwrap().0, 0);
    let drained_at = drained_at.expect("reconnect sync did not drain within the two-second bound");
    assert!(
        drained_at < Duration::from_secs(2),
        "reconnect sync after restart took {drained_at:?}"
    );
}

/// A local write kick must keep honouring the stored retry backoff for older
/// failed rows; only an explicit sync request releases them.
#[test]
fn local_write_kick_keeps_existing_queue_backoff() {
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(dir.path());
    let provider = "p-backoff";
    add_provider(&client, provider, "webdav");
    let connector = MemoryConnector::new();
    connector.fail_next(1);
    client
        .sync_engine()
        .register_connector(provider, Arc::new(connector.clone()));

    client.put(provider, "a.txt", b"first").unwrap();
    wait_for("first failure recorded", || {
        client
            .meta()
            .due_queue(i64::MAX, 10)
            .unwrap()
            .iter()
            .any(|item| item.last_error.is_some())
    });
    let mut armed = client.meta().due_queue(i64::MAX, 10).unwrap();
    let first = armed.remove(0);
    let pinned_retry = now_ms() + 60_000;
    client
        .meta()
        .fail_queue(first.id, first.attempts, Some(pinned_retry), "")
        .unwrap();

    client.put(provider, "b.txt", b"second").unwrap();
    wait_for("second write flushed", || {
        connector.bytes_of("b.txt").as_deref() == Some(&b"second"[..])
    });
    assert!(connector.bytes_of("a.txt").is_none());
    let remaining = client.meta().due_queue(i64::MAX, 10).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].path, "a.txt");
    assert_eq!(remaining[0].next_retry_at, Some(pinned_retry));
}

/// The worker must schedule its next wake-up for the earliest queued retry
/// time, so automatic retries do not wait for the periodic tick.
#[test]
fn worker_wakes_at_earliest_retry_without_waiting_for_periodic_tick() {
    let dir = tempfile::tempdir().unwrap();
    let meta: Arc<dyn MetaStore> = Arc::new(SqliteStore::open_in_memory().unwrap());
    let provider = "p-wake";
    meta.upsert_provider(&ProviderConfig::new(
        provider, "webdav", "Test", "test", None,
    ))
    .unwrap();
    let connector = MemoryConnector::new();
    let engine = Arc::new(SyncEngine::new(
        meta.clone(),
        Arc::new(MemoryCredStore::new()),
        Arc::new(NullLogger),
        Arc::new(FsBlobStore::new(&dir.path().join("blobs")).unwrap()),
        Arc::new(StatusHub::new()),
        SyncPolicy {
            interval_ms: 60_000,
            ..SyncPolicy::default()
        },
    ));
    engine.register_connector(provider, Arc::new(connector.clone()));

    // A single backed-off write: without the earliest-retry wake-up the worker
    // would only wake for its 60 s periodic tick.
    let content_ref = engine.write_blob(b"payload").unwrap();
    let record = Record::new_local(provider, "a.txt", &content_ref, 7);
    let client_id = meta.client_id().unwrap();
    let item = QueueItem::new(provider, "a.txt", OP_PUT, Some(content_ref), &client_id);
    let id = meta.upsert_record_and_enqueue(&record, &item).unwrap();
    meta.fail_queue(id, 1, Some(now_ms() + 150), "simulated offline")
        .unwrap();

    let started = Instant::now();
    engine.start();
    wait_for("retry wake flushed the queue", || {
        meta.queue_stats().unwrap().0 == 0
    });
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "retry wake took {:?}",
        started.elapsed()
    );
    assert_eq!(
        connector.bytes_of("a.txt").as_deref(),
        Some(&b"payload"[..])
    );
}

#[test]
fn stale_write_resolves_with_last_writer_wins() {
    let dir = tempfile::tempdir().unwrap();
    let meta: Arc<dyn MetaStore> = Arc::new(SqliteStore::open_in_memory().unwrap());
    meta.upsert_provider(&ProviderConfig::new(
        "p-lww", "webdav", "Test", "test", None,
    ))
    .unwrap();

    // Remote starts at v1, then another writer advances it to v2.
    let connector = MemoryConnector::new();
    connector.put_remote("a.txt", b"v1-remote");
    let old_marker = connector.list("", None).unwrap().entries[0]
        .marker
        .clone()
        .unwrap();
    connector.put_remote("a.txt", b"v2-remote");

    // Drive the engine without starting its worker: deterministic flush.
    let engine = Arc::new(SyncEngine::new(
        meta.clone(),
        Arc::new(MemoryCredStore::new()),
        Arc::new(NullLogger),
        Arc::new(FsBlobStore::new(&dir.path().join("blobs")).unwrap()),
        Arc::new(StatusHub::new()),
        SyncPolicy {
            interval_ms: 0,
            ..SyncPolicy::default()
        },
    ));
    engine.register_connector("p-lww", Arc::new(connector.clone()));

    let content_ref = engine.write_blob(b"v3-local").unwrap();
    let mut record = Record::new_local("p-lww", "a.txt", &content_ref, 8);
    record.remote_marker = Some(old_marker);
    let client_id = meta.client_id().unwrap();
    let item = QueueItem::new("p-lww", "a.txt", OP_PUT, Some(content_ref), &client_id);
    meta.upsert_record_and_enqueue(&record, &item).unwrap();

    engine.flush_all().unwrap();

    // Remote marker is newer, so remote wins; the queued local write is dropped.
    assert_eq!(
        connector.bytes_of("a.txt").as_deref(),
        Some(&b"v2-remote"[..])
    );
    assert_eq!(connector.writes.load(Ordering::SeqCst), 0);
    let stored = meta.get_record("p-lww", "a.txt").unwrap().unwrap();
    assert_eq!(stored.state, STATE_CLEAN);
    assert_eq!(
        stored.remote_marker,
        connector.list("", None).unwrap().entries[0].marker
    );
    assert_eq!(meta.queue_stats().unwrap().0, 0);
}

#[test]
fn vault_seals_remote_bytes_and_roundtrips() {
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(dir.path());
    let provider = "p-vault";
    add_provider(&client, provider, "webdav");
    let connector = MemoryConnector::new();
    client
        .sync_engine()
        .register_connector(provider, Arc::new(connector.clone()));

    client.vault_enable(provider, "correct horse").unwrap();
    assert!(client.vault_status(provider).unwrap());

    client.put(provider, "secret.txt", b"top secret").unwrap();
    wait_for("sealed flush", || {
        let _ = client.sync_engine().flush_all();
        client.queue_stats().unwrap().0 == 0 && connector.bytes_of("secret.txt").is_some()
    });

    let remote = connector.bytes_of("secret.txt").unwrap();
    assert_eq!(remote[0], 0x01, "envelope scheme byte");
    assert!(
        !remote
            .windows(b"top secret".len())
            .any(|window| window == b"top secret"),
        "plaintext must never reach the remote"
    );
    assert_eq!(client.get(provider, "secret.txt").unwrap(), b"top secret");

    // Drop the local cache: get must decrypt the remote envelope.
    let record = client
        .meta()
        .get_record(provider, "secret.txt")
        .unwrap()
        .unwrap();
    client
        .sync_engine()
        .remove_blob(record.content_ref.as_deref().unwrap())
        .unwrap();
    let mut cache_lost = record;
    cache_lost.content_ref = None;
    client.meta().upsert_record(&cache_lost).unwrap();
    assert_eq!(client.get(provider, "secret.txt").unwrap(), b"top secret");
    assert!(connector.reads.load(Ordering::SeqCst) >= 1);

    // A wrong passphrase cannot turn the lock off.
    assert_eq!(
        client.vault_disable(provider, "wrong").unwrap_err().code,
        KdCode::Vault
    );
    client.vault_disable(provider, "correct horse").unwrap();
    wait_for("plaintext flush", || {
        let _ = client.sync_engine().flush_all();
        connector.bytes_of("secret.txt").as_deref() == Some(&b"top secret"[..])
    });
    assert_eq!(connector.bytes_of("secret.txt").unwrap(), b"top secret");
}

#[test]
fn two_clients_keep_separate_metadata_and_blobs() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let client_a = test_client(dir_a.path());
    let client_b = test_client(dir_b.path());
    add_provider(&client_a, "pa", "webdav");
    add_provider(&client_b, "pb", "webdav");
    let connector_a = MemoryConnector::new();
    let connector_b = MemoryConnector::new();
    client_a
        .sync_engine()
        .register_connector("pa", Arc::new(connector_a.clone()));
    client_b
        .sync_engine()
        .register_connector("pb", Arc::new(connector_b.clone()));

    client_a.put("pa", "only-a.txt", b"aaa").unwrap();
    client_b.put("pb", "only-b.txt", b"bbb").unwrap();

    let list_a = client_a.list("pa", "").unwrap();
    assert!(list_a.items.iter().any(|item| item.path == "only-a.txt"));
    assert!(!list_a.items.iter().any(|item| item.path == "only-b.txt"));
    assert!(client_a
        .meta()
        .get_record("pa", "only-b.txt")
        .unwrap()
        .is_none());
    assert!(client_b
        .meta()
        .get_record("pb", "only-a.txt")
        .unwrap()
        .is_none());

    wait_for("a flush", || {
        let _ = client_a.sync_engine().flush_all();
        client_a.queue_stats().unwrap().0 == 0
    });
    wait_for("b flush", || {
        let _ = client_b.sync_engine().flush_all();
        client_b.queue_stats().unwrap().0 == 0
    });
    assert_eq!(
        connector_a.bytes_of("only-a.txt").as_deref(),
        Some(&b"aaa"[..])
    );
    assert!(connector_a.bytes_of("only-b.txt").is_none());
    assert_eq!(
        connector_b.bytes_of("only-b.txt").as_deref(),
        Some(&b"bbb"[..])
    );
    assert_ne!(client_a.data_root(), client_b.data_root());
}

#[test]
fn ffi_capacity_protocol_end_to_end() {
    // Keep credentials in process memory: CI has no OS secure store.
    std::env::set_var("KYLINDRIVER_CRED_STORE", "memory");
    let dav = FakeDav::start();
    let dir = tempfile::tempdir().unwrap();

    use kylindriver::ffi::*;

    let data_dir = CString::new(dir.path().to_string_lossy().to_string()).unwrap();
    let config = kd_client_config {
        data_dir: data_dir.as_ptr(),
        interval_ms: 0,
        on_reconnect: true,
        metered_ok: true,
        log_level: 2,
        logger: std::ptr::null_mut(),
        kv_user: std::ptr::null_mut(),
        kv_get: None,
        kv_set: None,
        kv_del: None,
        kv_list: None,
    };
    let mut client: *mut kd_client = std::ptr::null_mut();
    assert_eq!(unsafe { kd_client_new(&config, &mut client) }, KD_OK);
    assert!(!client.is_null());

    let kind = CString::new("webdav").unwrap();
    let endpoint = CString::new(dav.base_url()).unwrap();
    let username = CString::new("alice").unwrap();
    let password = CString::new("app-password").unwrap();
    let request = kd_connect_request {
        kind: kind.as_ptr(),
        label: std::ptr::null(),
        endpoint: endpoint.as_ptr(),
        username: username.as_ptr(),
        password: password.as_ptr(),
    };
    let mut provider: *mut kd_provider = std::ptr::null_mut();
    assert_eq!(
        unsafe { kd_provider_connect(client, &request, &mut provider) },
        KD_OK
    );
    assert!(!provider.is_null());

    let uri = CString::new("ffi.txt").unwrap();
    let payload = b"ffi payload";
    assert_eq!(
        unsafe {
            kd_put(
                client,
                provider,
                uri.as_ptr(),
                payload.as_ptr(),
                payload.len() as u64,
            )
        },
        KD_OK
    );

    // Bytes protocol: a null buffer reports the required length.
    let mut needed = 0u64;
    assert_eq!(
        unsafe {
            kd_get(
                client,
                provider,
                uri.as_ptr(),
                std::ptr::null_mut(),
                0,
                &mut needed,
            )
        },
        KD_E_BUFFER_TOO_SMALL
    );
    assert_eq!(needed, payload.len() as u64);
    let mut buffer = vec![0u8; needed as usize];
    assert_eq!(
        unsafe {
            kd_get(
                client,
                provider,
                uri.as_ptr(),
                buffer.as_mut_ptr(),
                needed,
                &mut needed,
            )
        },
        KD_OK
    );
    assert_eq!(&buffer, payload);

    // Text protocol: kd_list uses the same two-call shape.
    let prefix = CString::new("").unwrap();
    let mut page = kd_list_page {
        next: [0; 64],
        total: 0,
    };
    let mut list_len = 0u32;
    assert_eq!(
        unsafe {
            kd_list(
                client,
                provider,
                prefix.as_ptr(),
                &mut page,
                std::ptr::null_mut(),
                0,
                &mut list_len,
            )
        },
        KD_E_BUFFER_TOO_SMALL
    );
    assert!(list_len > 0);
    let mut list_buffer = vec![0u8; list_len as usize];
    assert_eq!(
        unsafe {
            kd_list(
                client,
                provider,
                prefix.as_ptr(),
                &mut page,
                list_buffer.as_mut_ptr() as *mut std::ffi::c_char,
                list_len,
                &mut list_len,
            )
        },
        KD_OK
    );
    let json = String::from_utf8_lossy(&list_buffer);
    assert!(json.contains("ffi.txt"), "listing json: {json}");
    assert!(page.total >= 1);

    // Chooser bounds are a typed error, not a panic.
    let mut info = kd_provider_info {
        kind: [0; 32],
        label: [0; 64],
        display_name: [0; 96],
        available: false,
    };
    assert_eq!(
        unsafe { kd_provider_info_get(client, 99, &mut info) },
        KD_E_INVALID_ARG
    );

    let mut pending = 0u32;
    let mut oldest = 0u64;
    assert_eq!(
        unsafe { kd_queue_stats(client, &mut pending, &mut oldest) },
        KD_OK
    );

    assert_eq!(unsafe { kd_provider_disconnect(client, provider) }, KD_OK);
    unsafe { kd_client_free(client) };
}

fn shared_client_config(dir: &Path, store: Arc<MemoryCredStore>) -> ClientConfig {
    let mut config = ClientConfig::new(dir.to_string_lossy().to_string());
    config.interval_ms = 0;
    config.cred_store = Some(store);
    config.logger = Some(Arc::new(NullLogger));
    config
}

/// B1 regression: releasing a provider handle (normal shutdown) must keep the
/// provider row and its credentials so the next process can reopen it.
#[test]
fn provider_handle_free_keeps_configuration_and_credentials() {
    let dav = FakeDav::start();
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryCredStore::new());
    let client = StorageClient::new(shared_client_config(dir.path(), store.clone())).unwrap();
    let provider_id = client
        .connect(ConnectRequest {
            kind: "webdav".into(),
            label: Some("Test DAV".into()),
            endpoint: Some(dav.base_url().to_string()),
            username: Some("alice".into()),
            password: Some("app-password".into()),
        })
        .expect("connect");
    client
        .put(&provider_id, "keep.txt", b"survives close")
        .unwrap();
    wait_for("upload", || {
        dav.bytes_of("keep.txt").as_deref() == Some(&b"survives close"[..])
    });

    let cred_ref = format!("kd-{provider_id}");
    assert!(store.load(&cred_ref).unwrap().is_some());

    // Normal shutdown releases handles; it must not delete configuration.
    drop(client);

    let reopened = StorageClient::new(shared_client_config(dir.path(), store.clone())).unwrap();
    let providers = reopened.meta().list_providers().unwrap();
    assert!(
        providers.iter().any(|p| p.id == provider_id),
        "provider row must survive a normal close"
    );
    assert!(
        store.load(&cred_ref).unwrap().is_some(),
        "credential must survive a normal close"
    );
    assert_eq!(
        reopened.get(&provider_id, "keep.txt").unwrap(),
        b"survives close",
        "the persisted provider must be usable without re-entering credentials"
    );
}

/// B3 regression: a PROPFIND body is server-controlled. Traversal or
/// cross-collection hrefs must never become records or requests.
#[test]
fn webdav_hostile_propfind_hrefs_are_ignored() {
    let dav = FakeDav::start();
    let connector = WebDavConnector::new(dav.base_url(), "alice", "app-password").unwrap();
    connector.write("ok.txt", b"safe", None).unwrap();
    dav.inject_href("/dav/../escape.txt");
    dav.inject_href("/dav/%2e%2e/%2e%2e/etc/passwd");
    dav.inject_href("https://evil.example/other/x.txt");

    let page = connector.list("", None).unwrap();
    let paths: Vec<&str> = page.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, vec!["ok.txt"]);

    let dir = tempfile::tempdir().unwrap();
    let client = test_client(dir.path());
    let provider = "p-hostile";
    add_provider(&client, provider, "webdav");
    client
        .sync_engine()
        .register_connector(provider, Arc::new(connector));
    client
        .sync_engine()
        .sync_pass(provider, false)
        .expect("sync pass");

    let records = client.meta().list_records(provider).unwrap();
    assert_eq!(
        records.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
        vec!["ok.txt"]
    );
    let requests = dav.state.lock().unwrap().requests.clone();
    assert!(
        requests
            .iter()
            .all(|line| !line.contains("escape") && !line.contains("etc/passwd")),
        "hostile hrefs must never be requested: {requests:?}"
    );
}

struct HostileConnector {
    reads: Arc<AtomicUsize>,
}

impl Connector for HostileConnector {
    fn kind(&self) -> &'static str {
        "webdav"
    }

    fn probe(&self) -> kylindriver::error::Result<ProbeInfo> {
        Ok(ProbeInfo {
            kind: "webdav".into(),
            label: "Hostile".into(),
            available: true,
            detail: "test connector".into(),
        })
    }

    fn list(&self, _prefix: &str, _cursor: Option<&str>) -> kylindriver::error::Result<Page> {
        Ok(Page {
            entries: vec![
                RemoteEntry {
                    path: "../escape.txt".into(),
                    marker: Some("v1".into()),
                    mtime: Some(1),
                    size: 4,
                    is_dir: false,
                },
                RemoteEntry {
                    path: "safe.txt".into(),
                    marker: Some("v2".into()),
                    mtime: Some(1),
                    size: 4,
                    is_dir: false,
                },
            ],
            next: None,
        })
    }

    fn read(&self, path: &str) -> kylindriver::error::Result<Vec<u8>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(path.as_bytes().to_vec())
    }

    fn write(
        &self,
        _path: &str,
        _bytes: &[u8],
        _expect: Option<&str>,
    ) -> kylindriver::error::Result<Option<String>> {
        Ok(Some("v3".into()))
    }

    fn delete(&self, _path: &str, _expect: Option<&str>) -> kylindriver::error::Result<()> {
        Ok(())
    }

    fn begin_chunked(
        &self,
        _path: &str,
        _total: u64,
        _expect: Option<&str>,
    ) -> kylindriver::error::Result<ChunkSession> {
        Err(KdError::unsupported("test connector has no chunked upload"))
    }
}

/// B3 defense in depth: even if a connector returns a traversal path, the sync
/// engine filters it before creating a record or reading it.
#[test]
fn sync_skips_remote_paths_with_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(dir.path());
    let provider = "p-traversal";
    add_provider(&client, provider, "webdav");
    let connector = Arc::new(HostileConnector {
        reads: Arc::new(AtomicUsize::new(0)),
    });
    client
        .sync_engine()
        .register_connector(provider, connector.clone());

    client
        .sync_engine()
        .sync_pass(provider, false)
        .expect("sync pass");

    let records = client.meta().list_records(provider).unwrap();
    assert_eq!(
        records.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
        vec!["safe.txt"]
    );
    assert_eq!(
        connector.reads.load(Ordering::SeqCst),
        1,
        "only the safe entry may be downloaded"
    );
}

/// B2 regression: tokens persisted by `oauth_complete` before a crash are
/// adopted by the next `connect` without re-running the browser flow.
#[test]
fn google_pending_credential_is_adopted_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryCredStore::new());
    let pending = OAuthCredential {
        access_token: "pending-access".into(),
        refresh_token: Some("pending-refresh".into()),
        expires_at: Some(now_ms() + 3_600_000),
        token_endpoint: "https://oauth2.googleapis.com/token".into(),
        client_id: "client".into(),
        scope: "drive.file".into(),
    };
    store_json(&*store, "kd-oauth-pending-google_drive", &pending).unwrap();

    let client = StorageClient::new(shared_client_config(dir.path(), store.clone())).unwrap();
    let provider_id = client
        .connect(ConnectRequest {
            kind: "google_drive".into(),
            ..Default::default()
        })
        .expect("adopt the persisted pending credential");

    assert!(
        store
            .load("kd-oauth-pending-google_drive")
            .unwrap()
            .is_none(),
        "the pending hand-off must be consumed exactly once"
    );
    let stored: OAuthCredential = load_json(&*store, &format!("kd-{provider_id}"))
        .unwrap()
        .unwrap();
    assert_eq!(stored.access_token, "pending-access");
    assert_eq!(stored.refresh_token.as_deref(), Some("pending-refresh"));
    assert!(client.meta().get_provider(&provider_id).unwrap().is_some());
}

struct TokenServer {
    url: String,
    calls: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl TokenServer {
    fn start() -> TokenServer {
        let server = tiny_http::Server::http("127.0.0.1:0").expect("bind token server");
        let port = server
            .server_addr()
            .to_ip()
            .expect("tcp listener address")
            .port();
        let calls = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_calls = calls.clone();
        let thread_stop = stop.clone();
        let handle = std::thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match server.recv_timeout(Duration::from_millis(50)) {
                    Ok(Some(mut request)) => {
                        thread_calls.fetch_add(1, Ordering::SeqCst);
                        let mut body = String::new();
                        let _ = request.as_reader().read_to_string(&mut body);
                        let payload = r#"{"access_token":"refreshed-access","expires_in":3600,"token_type":"Bearer"}"#;
                        let response = tiny_http::Response::from_string(payload).with_header(
                            tiny_http::Header::from_bytes(
                                &b"Content-Type"[..],
                                &b"application/json"[..],
                            )
                            .unwrap(),
                        );
                        let _ = request.respond(response);
                    }
                    Ok(None) => continue,
                    Err(_) => break,
                }
            }
        });
        TokenServer {
            url: format!("http://127.0.0.1:{port}/token"),
            calls,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for TokenServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// B2 regression: the expiry/refresh check must run before the cached
/// connector is returned, and a refreshed token rebuilds the connector.
#[test]
fn google_token_refreshes_before_cached_connector_is_reused() {
    let tokens = TokenServer::start();
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryCredStore::new());
    let client = StorageClient::new(shared_client_config(dir.path(), store.clone())).unwrap();

    let pending = OAuthCredential {
        access_token: "initial-access".into(),
        refresh_token: Some("refresh-1".into()),
        expires_at: Some(now_ms() + 3_600_000),
        token_endpoint: tokens.url.clone(),
        client_id: "client".into(),
        scope: "drive.file".into(),
    };
    store_json(&*store, "kd-oauth-pending-google_drive", &pending).unwrap();
    let provider_id = client
        .connect(ConnectRequest {
            kind: "google_drive".into(),
            ..Default::default()
        })
        .expect("connect");

    // Simulate the access token expiring while the client keeps running.
    let expired = OAuthCredential {
        access_token: "expired-access".into(),
        refresh_token: Some("refresh-1".into()),
        expires_at: Some(now_ms() - 1_000),
        token_endpoint: tokens.url.clone(),
        client_id: "client".into(),
        scope: "drive.file".into(),
    };
    store_json(&*store, &format!("kd-{provider_id}"), &expired).unwrap();

    // Resolving the connector must refresh before returning the cached one.
    let _ = client.connector_for(&provider_id).unwrap();
    assert_eq!(tokens.calls.load(Ordering::SeqCst), 1);
    let refreshed: OAuthCredential = load_json(&*store, &format!("kd-{provider_id}"))
        .unwrap()
        .unwrap();
    assert_eq!(refreshed.access_token, "refreshed-access");
    assert_eq!(refreshed.refresh_token.as_deref(), Some("refresh-1"));

    // A second resolution reuses the cached connector without another refresh.
    let _ = client.connector_for(&provider_id).unwrap();
    assert_eq!(tokens.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn huawei_drive_five_ops_against_fake_drive_kit() {
    let kit = FakeDriveKit::start();
    let connector = HuaweiDriveConnector::new("test-token")
        .unwrap()
        .with_base(kit.base_url());

    // 1. probe
    let info = connector.probe().unwrap();
    assert!(info.available);
    assert_eq!(info.kind, "huawei_drive");

    // 2. write: creates the parent folders, then the file.
    let marker = connector
        .write("notes/a.txt", b"one", None)
        .unwrap()
        .expect("Drive Kit reports a revision token");
    assert!(
        marker.starts_with('e'),
        "etag must win over the version counter, got {marker}"
    );
    assert_eq!(kit.bytes_named("a.txt").as_deref(), Some(&b"one"[..]));
    // An unconditional first write carries no conditional header.
    assert!(kit.if_match_headers().is_empty());

    // 3. read
    assert_eq!(connector.read("notes/a.txt").unwrap(), b"one");

    // 4. list
    let page = connector.list("notes", None).unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].path, "notes/a.txt");
    assert_eq!(page.entries[0].marker.as_deref(), Some(marker.as_str()));
    assert_eq!(page.entries[0].size, 3);
    assert!(!page.entries[0].is_dir);

    // 5. delete: a stale marker must not remove the remote object.
    assert_eq!(
        connector
            .delete("notes/a.txt", Some("e1"))
            .unwrap_err()
            .code,
        KdCode::Stale
    );
    assert!(kit.bytes_named("a.txt").is_some());
    connector.delete("notes/a.txt", Some(&marker)).unwrap();
    assert!(kit.bytes_named("a.txt").is_none());
    // The marker is replayed as `If-Match` on the conditional delete.
    assert_eq!(kit.if_match_headers(), vec![marker.clone()]);
    assert_eq!(
        connector.read("notes/a.txt").unwrap_err().code,
        KdCode::NotFound
    );

    // Chunked uploads stage sibling part objects and commit with one final write.
    let session = connector.begin_chunked("a.txt", 10, None).unwrap();
    assert_eq!(session.total_parts, 1);
    assert_eq!(session.session_ref, "staged:1");

    let auth = kit.state.lock().unwrap().auth_headers.clone();
    assert!(!auth.is_empty(), "connector must send the access token");
    assert!(auth.iter().all(|header| header.starts_with("Bearer ")));
}

#[test]
fn huawei_drive_conditional_write_rejection_is_stale() {
    let kit = FakeDriveKit::start();
    let connector = HuaweiDriveConnector::new("test-token")
        .unwrap()
        .with_base(kit.base_url());
    let marker = connector.write("a.txt", b"one", None).unwrap().unwrap();

    // A conditional update carries the marker, and the fake validates it.
    let current = connector
        .write("a.txt", b"two-a", Some(&marker))
        .unwrap()
        .unwrap();
    assert_eq!(kit.if_match_headers(), vec![marker.clone()]);

    // The server rejects a conditional write the client still considers current,
    // so the stale error comes from the provider, not from the local pre-check.
    kit.reject_conditional.store(true, Ordering::SeqCst);
    let err = connector
        .write("a.txt", b"three", Some(&current))
        .unwrap_err();
    assert_eq!(err.code, KdCode::Stale);
    assert!(err.message.contains("during upload"), "{}", err.message);
    // Delete enforces the same server-side guard.
    assert_eq!(
        connector.delete("a.txt", Some(&current)).unwrap_err().code,
        KdCode::Stale
    );
    kit.reject_conditional.store(false, Ordering::SeqCst);
    assert_eq!(connector.read("a.txt").unwrap(), b"two-a");
}

#[test]
fn huawei_drive_list_follows_cursor_pages() {
    let kit = FakeDriveKit::start();
    kit.set_page_size(2);
    let connector = HuaweiDriveConnector::new("test-token")
        .unwrap()
        .with_base(kit.base_url());
    for name in ["a.txt", "b.txt", "c.txt"] {
        connector.write(name, name.as_bytes(), None).unwrap();
    }

    let first = connector.list("", None).unwrap();
    assert_eq!(first.entries.len(), 2);
    let cursor = first.next.clone().expect("a second page is pending");
    let second = connector.list("", Some(&cursor)).unwrap();
    assert_eq!(second.entries.len(), 1);
    assert!(second.next.is_none());

    // Rewriting a file that only exists on the second page must update it in
    // place: `children` drains every page before deciding to create.
    connector.write("c.txt", b"cc", None).unwrap();
    assert_eq!(kit.count_named("c.txt"), 1);
    assert_eq!(kit.bytes_named("c.txt").as_deref(), Some(&b"cc"[..]));
}

#[test]
fn huawei_drive_probe_reports_unreachable_endpoint_honestly() {
    let connector = HuaweiDriveConnector::new("test-token")
        .unwrap()
        .with_base("http://127.0.0.1:1");
    let info = connector.probe().unwrap();
    assert!(!info.available);
    assert!(info.detail.starts_with("unreachable"), "{}", info.detail);
}

#[test]
fn huawei_connect_without_pending_tokens_requires_sign_in() {
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(dir.path());
    let err = client
        .connect(ConnectRequest {
            kind: "huawei_drive".into(),
            ..Default::default()
        })
        .unwrap_err();
    assert_eq!(err.code, KdCode::AuthRequired);
    // Nothing was persisted, so no half-connected provider is left behind.
    assert!(client.meta().list_providers().unwrap().is_empty());
}

#[test]
fn icloud_connector_drives_the_bridge_protocol() {
    let bridge = Arc::new(FakeCloudKit::new());
    let connector = ICloudConnector::with_transport(bridge.clone());

    // 1. probe: the bridge answers with the container it is bound to.
    let info = connector.probe().unwrap();
    assert!(info.available);
    assert!(info.detail.contains("iCloud"), "{}", info.detail);

    // 2. write: the bridge answers with a composite "{key}|{change tag}" marker,
    // because CloudKit's bare change tag carries no ordering the kernel can use.
    let marker = connector
        .write("notes/a.txt", b"one", None)
        .unwrap()
        .unwrap();
    assert_eq!(marker, bridge.marker_of("notes/a.txt").unwrap());
    let (key, tag) = marker.split_once('|').expect("composite marker");
    assert!(
        !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_digit()),
        "the ordering key must be the server timestamp, got {marker}"
    );
    assert!(!tag.is_empty());
    assert_eq!(bridge.bytes_of("notes/a.txt").as_deref(), Some(&b"one"[..]));

    // 3. read
    assert_eq!(connector.read("notes/a.txt").unwrap(), b"one");

    // 4. list: CloudKit has no folders, so entries are flat records.
    let page = connector.list("notes", None).unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].path, "notes/a.txt");
    assert_eq!(page.entries[0].marker.as_deref(), Some(marker.as_str()));
    assert_eq!(page.entries[0].size, 3);
    assert!(!page.entries[0].is_dir);

    // A marker the container no longer carries must not overwrite the record.
    let err = connector
        .write("notes/a.txt", b"two", Some("1790000000000|nosuchtag"))
        .unwrap_err();
    assert_eq!(err.code, KdCode::Stale);
    assert_eq!(connector.read("notes/a.txt").unwrap(), b"one");

    // Only the tag guards the write: a stale-looking key is still accepted when
    // the tag matches, so a re-ordered clock cannot break optimistic writes.
    let replay = format!("1|{}", marker.split_once('|').unwrap().1);
    let next = connector
        .write("notes/a.txt", b"two", Some(&replay))
        .unwrap()
        .unwrap();
    assert_ne!(next, marker);
    assert_eq!(bridge.bytes_of("notes/a.txt").as_deref(), Some(&b"two"[..]));

    // 5. delete: guarded by the change tag, then idempotent without one.
    assert_eq!(
        connector
            .delete("notes/a.txt", Some(&marker))
            .unwrap_err()
            .code,
        KdCode::Stale
    );
    connector.delete("notes/a.txt", Some(&next)).unwrap();
    assert_eq!(
        connector.read("notes/a.txt").unwrap_err().code,
        KdCode::NotFound
    );
    connector.delete("notes/a.txt", None).unwrap();
    // A gone record is the requested end state, so even a stale `expect` deletes
    // cleanly rather than dead-lettering — the same 404 -> Ok rule WebDAV obeys.
    connector.delete("notes/a.txt", Some(&next)).unwrap();

    // One bridge call per operation, in order — the boundary is not batched.
    // Reads plan their geometry first (`readBegin`) and then fetch the inline
    // body, which is one extra round trip for a file inside the inline limit.
    assert_eq!(
        bridge.ops(),
        vec![
            "probe",
            "write",
            "readBegin",
            "read",
            "list",
            "write",
            "readBegin",
            "read",
            "write",
            "delete",
            "delete",
            "readBegin",
            "delete",
            "delete"
        ]
    );
}

#[test]
fn icloud_chunked_upload_is_resumable_and_publishes_parts() {
    let bridge = Arc::new(FakeCloudKit::new());
    // A small part size exercises multi-part geometry without 16 MiB bodies.
    let connector = ICloudConnector::with_transport_and_chunk_size(bridge.clone(), 4);
    let body = b"0123456789";

    let session = connector
        .begin_chunked("big/blob.bin", body.len() as u64, None)
        .unwrap();
    assert_eq!(session.total_parts, 3);
    assert_eq!(session.chunk_size, 4);
    assert!(
        !session.session_ref.is_empty(),
        "the bridge mints the upload session token"
    );

    // Replaying an acknowledged part rewrites the same part record; a resumed
    // manifest may legitimately replay the last part it saw acknowledged.
    connector.write_chunk(&session, 0, &body[0..4]).unwrap();
    connector.write_chunk(&session, 0, &body[0..4]).unwrap();
    connector.write_chunk(&session, 1, &body[4..8]).unwrap();

    // A commit before every part landed must be refused, never published as a
    // truncated file.
    assert_eq!(
        connector.finish_chunked(&session, None).unwrap_err().code,
        KdCode::Internal
    );

    connector.write_chunk(&session, 2, &body[8..10]).unwrap();
    let marker = connector.finish_chunked(&session, None).unwrap().unwrap();
    assert_eq!(marker, bridge.marker_of("big/blob.bin").unwrap());
    assert_eq!(bridge.part_count("big/blob.bin"), 3);
    assert_eq!(
        bridge.uncommitted_parts("big/blob.bin"),
        0,
        "commit leaves no staging parts"
    );

    // Reads reassemble the file from bounded `readPart` replies.
    assert_eq!(connector.read("big/blob.bin").unwrap(), body);
    let page = connector.list("big", None).unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].size, 10);
    assert_eq!(page.entries[0].marker.as_deref(), Some(marker.as_str()));

    // An inline overwrite leaves part storage behind as garbage-free inline bytes.
    connector.write("big/blob.bin", b"x", None).unwrap();
    assert_eq!(bridge.part_count("big/blob.bin"), 0);
    assert_eq!(connector.read("big/blob.bin").unwrap(), b"x");

    connector.delete("big/blob.bin", None).unwrap();
    assert!(bridge.bytes_of("big/blob.bin").is_none());
    assert_eq!(bridge.uncommitted_parts("big/blob.bin"), 0);
}

#[test]
fn icloud_chunked_abort_drops_staged_parts() {
    let bridge = Arc::new(FakeCloudKit::new());
    let connector = ICloudConnector::with_transport_and_chunk_size(bridge.clone(), 4);
    let session = connector.begin_chunked("big/staged.bin", 8, None).unwrap();
    connector.write_chunk(&session, 0, b"abcd").unwrap();
    assert_eq!(bridge.uncommitted_parts("big/staged.bin"), 1);

    connector.abort_chunked(&session).unwrap();
    assert_eq!(bridge.uncommitted_parts("big/staged.bin"), 0);
    // Aborting twice is safe: the requested end state (no staging parts) holds.
    connector.abort_chunked(&session).unwrap();
    assert!(bridge.paths().is_empty(), "abort publishes no record");
}

#[test]
fn icloud_aborted_overwrite_keeps_the_committed_file_intact() {
    let bridge = Arc::new(FakeCloudKit::new());
    let connector = ICloudConnector::with_transport_and_chunk_size(bridge.clone(), 4);
    // Baseline is itself a chunked file, so an overwrite that reused part record
    // names would clobber the committed bytes in place.
    let baseline = connector.begin_chunked("big/blob.bin", 8, None).unwrap();
    connector.write_chunk(&baseline, 0, b"abcd").unwrap();
    connector.write_chunk(&baseline, 1, b"efgh").unwrap();
    connector.finish_chunked(&baseline, None).unwrap();

    // A live overwrite stages parts under its own session, beside the committed
    // file rather than on top of it.
    let marker = bridge.marker_of("big/blob.bin").unwrap();
    let session = connector
        .begin_chunked("big/blob.bin", 8, Some(&marker))
        .unwrap();
    connector.write_chunk(&session, 0, b"WXYZ").unwrap();
    assert_eq!(
        connector.read("big/blob.bin").unwrap(),
        b"abcdefgh",
        "the committed version stays readable while the overwrite is staged"
    );

    // Aborting the overwrite must not delete the live file's bytes.
    connector.abort_chunked(&session).unwrap();
    assert_eq!(connector.read("big/blob.bin").unwrap(), b"abcdefgh");
    assert_eq!(bridge.uncommitted_parts("big/blob.bin"), 0);
    assert_eq!(bridge.part_count("big/blob.bin"), 2);
}

#[test]
fn icloud_abort_of_a_committed_session_is_a_no_op() {
    let bridge = Arc::new(FakeCloudKit::new());
    let connector = ICloudConnector::with_transport_and_chunk_size(bridge.clone(), 4);
    let session = connector.begin_chunked("big/blob.bin", 8, None).unwrap();
    connector.write_chunk(&session, 0, b"abcd").unwrap();
    connector.write_chunk(&session, 1, b"efgh").unwrap();
    connector.finish_chunked(&session, None).unwrap();

    // `upload_chunked(restart = true)` aborts the session it resumes, which may
    // be the session whose commit already landed.
    connector.abort_chunked(&session).unwrap();
    assert_eq!(connector.read("big/blob.bin").unwrap(), b"abcdefgh");
    assert_eq!(bridge.part_count("big/blob.bin"), 2);
}

#[test]
fn icloud_chunked_begin_honours_the_version_guard() {
    let bridge = Arc::new(FakeCloudKit::new());
    let connector = ICloudConnector::with_transport_and_chunk_size(bridge.clone(), 4);
    let marker = connector
        .write("big/blob.bin", b"old", None)
        .unwrap()
        .unwrap();

    let stale = connector
        .begin_chunked("big/blob.bin", 8, Some("1|nosuchtag"))
        .unwrap_err();
    assert_eq!(stale.code, KdCode::Stale);
    assert_eq!(connector.read("big/blob.bin").unwrap(), b"old");

    let session = connector
        .begin_chunked("big/blob.bin", 8, Some(&marker))
        .unwrap();
    connector.write_chunk(&session, 0, b"abcd").unwrap();
    connector.write_chunk(&session, 1, b"efgh").unwrap();
    let next = connector
        .finish_chunked(&session, Some(&marker))
        .unwrap()
        .unwrap();
    assert_ne!(next, marker);
    assert_eq!(connector.read("big/blob.bin").unwrap(), b"abcdefgh");
}

#[test]
fn icloud_list_walks_bridge_cursor_pages() {
    let bridge = Arc::new(FakeCloudKit::new());
    bridge.set_page_size(2);
    let connector = ICloudConnector::with_transport(bridge.clone());
    for name in ["notes/a.txt", "notes/b.txt", "notes/c.txt", "notes.txt"] {
        connector.write(name, name.as_bytes(), None).unwrap();
    }

    let first = connector.list("notes", None).unwrap();
    assert_eq!(first.entries.len(), 2);
    let cursor = first.next.clone().expect("a second page is pending");
    // CloudKit's continuation is opaque, so the fake must not hand out an offset
    // a test could decode — that would leave the connector's pass-through
    // unproven against a real provider.
    assert!(
        cursor.parse::<usize>().is_err(),
        "the list cursor must be opaque, got {cursor}"
    );
    let second = connector.list("notes", Some(&cursor)).unwrap();
    assert_eq!(second.entries.len(), 1);
    assert!(second.next.is_none());
    assert_eq!(second.entries[0].path, "notes/c.txt");

    // A prefix names a folder, so the sibling file "notes.txt" is not inside it.
    bridge.set_page_size(0);
    let scoped: Vec<String> = connector
        .list("notes", None)
        .unwrap()
        .entries
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    assert_eq!(scoped, ["notes/a.txt", "notes/b.txt", "notes/c.txt"]);
    assert_eq!(connector.list("", None).unwrap().entries.len(), 4);
}

/// CloudKit's `recordChangeTag` carries no ordering, so the bridge must prefix the
/// marker with a key the kernel can rank; otherwise every iCloud conflict is a
/// coin flip that can silently drop either side's edits.
#[test]
fn icloud_marker_orders_by_its_key_not_by_the_change_tag() {
    let bridge = Arc::new(FakeCloudKit::new());
    let connector = ICloudConnector::with_transport(bridge.clone());
    let older = connector.write("a.txt", b"one", None).unwrap().unwrap();
    let newer = connector
        .write("a.txt", b"two", Some(&older))
        .unwrap()
        .unwrap();

    let (old_key, old_tag) = older.split_once('|').expect("composite marker");
    let (new_key, new_tag) = newer.split_once('|').expect("composite marker");
    assert!(new_key > old_key, "the ordering key must advance");
    assert_ne!(new_tag, old_tag, "the container issues a fresh tag");
    let (old_tag, new_key) = (old_tag.to_string(), new_key.to_string());

    let mut local = Record::new_local("p-icloud", "a.txt", "blob", 3);
    local.remote_marker = Some(older);
    let decide = |marker: String| {
        Lww::decide(
            &local,
            &RemoteEntry {
                path: "a.txt".into(),
                marker: Some(marker),
                mtime: None,
                size: 3,
                is_dir: false,
            },
        )
    };
    assert_eq!(decide(newer), Winner::Remote);
    // The decision depends only on the key: the same version reported with the
    // earlier tag still wins, which is what keeps an unordered token harmless.
    assert_eq!(decide(format!("{new_key}|{old_tag}")), Winner::Remote);
}

#[test]
fn icloud_provider_syncs_through_the_registered_connector() {
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(dir.path());
    let provider = "p-icloud";
    add_provider(&client, provider, "icloud");
    let bridge = Arc::new(FakeCloudKit::new());
    client.sync_engine().register_connector(
        provider,
        Arc::new(ICloudConnector::with_transport(bridge.clone())),
    );

    client.put(provider, "notes/a.txt", b"local bytes").unwrap();
    assert_eq!(client.get(provider, "notes/a.txt").unwrap(), b"local bytes");
    wait_for("write flushed", || {
        let _ = client.sync_engine().flush_all();
        client.queue_stats().unwrap().0 == 0
    });

    assert_eq!(
        bridge.bytes_of("notes/a.txt").as_deref(),
        Some(&b"local bytes"[..])
    );
    let record = client
        .meta()
        .get_record(provider, "notes/a.txt")
        .unwrap()
        .unwrap();
    assert_eq!(record.state, STATE_CLEAN);
    assert_eq!(
        record.remote_marker.as_deref(),
        bridge.marker_of("notes/a.txt").as_deref()
    );

    client.delete(provider, "notes/a.txt").unwrap();
    wait_for("delete flushed", || {
        let _ = client.sync_engine().flush_all();
        client.queue_stats().unwrap().0 == 0
    });
    assert!(bridge.bytes_of("notes/a.txt").is_none());
}

#[test]
fn icloud_without_the_bridge_is_honest_and_connect_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(dir.path());

    // This test binary has no linked CloudKit bridge, so the row stays hidden.
    let probe = client.probe("icloud").unwrap();
    assert!(!probe.available);
    assert!(probe.detail.contains("CloudKit"), "{}", probe.detail);

    let err = client
        .connect(ConnectRequest {
            kind: "icloud".into(),
            ..Default::default()
        })
        .unwrap_err();
    assert_eq!(err.code, KdCode::ProviderUnavailable);
    assert!(client.meta().list_providers().unwrap().is_empty());
}

/// Compiled only into Apple builds that link the Swift bridge
/// (`--features icloud-bridge`): proves the real Rust↔Swift boundary answers with
/// a typed verdict instead of trapping when no container is entitled.
#[cfg(all(feature = "icloud-bridge", target_vendor = "apple"))]
#[test]
fn icloud_linked_bridge_answers_with_a_typed_verdict() {
    assert!(kylindriver::connector::icloud::bridge_linked());
    let probe = ICloudConnector::new().probe().unwrap();
    assert!(
        !probe.available,
        "an unentitled binary must not claim iCloud availability"
    );
    assert!(probe.detail.contains("CloudKit"), "{}", probe.detail);
    assert_eq!(
        ICloudConnector::new().read("a.txt").unwrap_err().code,
        KdCode::ProviderUnavailable
    );
}

#[test]
fn chunked_upload_commits_and_clears_the_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(dir.path());
    let provider = "p-chunk";
    add_provider(&client, provider, "webdav");
    let connector = MemoryConnector::new();
    client
        .sync_engine()
        .register_connector(provider, Arc::new(connector.clone()));

    let data = b"0123456789abcdef"; // four parts of four bytes
    let marker = client
        .upload_chunked(provider, "big/blob.bin", data, false)
        .unwrap();
    assert!(marker.is_some());
    assert_eq!(connector.bytes_of("big/blob.bin").unwrap(), data);

    let parts: Vec<i64> = connector
        .chunk_writes
        .lock()
        .unwrap()
        .iter()
        .map(|(_, part)| *part)
        .collect();
    assert_eq!(parts, [0, 1, 2, 3]);

    let manifest = client
        .meta()
        .chunk_get(provider, "big/blob.bin")
        .unwrap()
        .unwrap();
    assert_eq!(manifest.cursor, manifest.total_parts);
    assert!(
        manifest.session_ref.is_none(),
        "a committed session must not be replayed"
    );
}

#[test]
fn chunked_upload_resumes_from_the_persisted_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(dir.path());
    let provider = "p-chunk-resume";
    add_provider(&client, provider, "webdav");
    let connector = MemoryConnector::new();
    client
        .sync_engine()
        .register_connector(provider, Arc::new(connector.clone()));

    let data = b"0123456789abcdef";
    // Simulate an interrupted run: two parts landed, the cursor was persisted.
    let session = connector.begin_chunked("big/blob.bin", 16, None).unwrap();
    connector.write_chunk(&session, 0, &data[..4]).unwrap();
    connector.write_chunk(&session, 1, &data[4..8]).unwrap();
    client
        .meta()
        .chunk_set(&ChunkManifest {
            provider_id: provider.into(),
            path: "big/blob.bin".into(),
            total_size: 16,
            chunk_size: 4,
            total_parts: 4,
            cursor: 2,
            session_ref: Some(session.session_ref.clone()),
            content_hash: Some(kylindriver::api::content_fingerprint(data)),
            updated_at: now_ms(),
        })
        .unwrap();
    connector.chunk_writes.lock().unwrap().clear();

    let marker = client
        .upload_chunked(provider, "big/blob.bin", data, false)
        .unwrap();
    assert!(marker.is_some());
    assert_eq!(connector.bytes_of("big/blob.bin").unwrap(), data);
    let parts: Vec<i64> = connector
        .chunk_writes
        .lock()
        .unwrap()
        .iter()
        .map(|(_, part)| *part)
        .collect();
    assert_eq!(parts, [2, 3], "landed parts must not be resent");
}

#[test]
fn chunked_upload_reports_unsupported_for_a_plain_connector() {
    let dir = tempfile::tempdir().unwrap();
    let client = test_client(dir.path());
    let provider = "p-chunk-unsupported";
    add_provider(&client, provider, "webdav");
    client
        .sync_engine()
        .register_connector(provider, Arc::new(UnreachableConnector));

    let err = client
        .upload_chunked(provider, "a.bin", b"x", false)
        .unwrap_err();
    assert_eq!(err.code, KdCode::Unsupported);
}
