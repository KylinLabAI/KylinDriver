//! Metadata store: SQLite on native, host-callback KV on wasm (tech_design.md §2.1).

use crate::error::{KdError, Result};
#[cfg(feature = "native")]
use crate::model::SCHEMA_VERSION;
use crate::model::{now_ms, ChunkManifest, ProviderConfig, QueueItem, Record};
#[cfg(feature = "native")]
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::collections::HashMap;
#[cfg(feature = "native")]
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The persistence contract used by the sync engine. No raw SQL escapes this module.
pub trait MetaStore: Send + Sync {
    fn get_record(&self, pid: &str, path: &str) -> Result<Option<Record>>;
    fn upsert_record(&self, r: &Record) -> Result<()>;
    fn delete_record(&self, pid: &str, path: &str) -> Result<()>;
    fn list_records(&self, pid: &str) -> Result<Vec<Record>>;

    fn enqueue(&self, item: QueueItem) -> Result<i64>;
    fn due_queue(&self, now: i64, limit: usize) -> Result<Vec<QueueItem>>;
    fn complete_queue(&self, id: i64) -> Result<()>;
    fn fail_queue(
        &self,
        id: i64,
        attempts: i64,
        next_retry_at: Option<i64>,
        last_error: &str,
    ) -> Result<()>;
    fn queue_stats(&self) -> Result<(u32, Option<i64>)>;

    /// Release every queued write of `provider_id` for an explicit reconnect
    /// sync: clear any retry timestamp and revive dead-letter rows
    /// (`attempts > 20`) so a reconnect/manual sync retries writes parked while
    /// credentials or the transport were unavailable. Live rows keep their
    /// `attempts` so automatic retries still back off and stay capped. Returns
    /// how many parked/dead-letter rows were revived for trace logging.
    fn clear_queue_backoff(&self, provider_id: &str) -> Result<u32>;

    /// Earliest scheduled retry time across live queue rows, or `None` when no
    /// row is waiting on a retry timer.
    fn earliest_retry_at(&self) -> Result<Option<i64>>;

    /// Drop every pending write row for `(provider_id, path)` — the local
    /// operations a sync pass has judged to lose (§6.4: a losing queued write
    /// must never be flushed after the decision; `flush_item`'s conditional
    /// write would otherwise succeed, because the record already carries the
    /// adopted remote marker). Returns the dropped rows' blob content refs so
    /// the caller can free them.
    fn drop_pending_writes(&self, provider_id: &str, path: &str) -> Result<Vec<String>>;

    fn chunk_get(&self, pid: &str, path: &str) -> Result<Option<ChunkManifest>>;
    fn chunk_set(&self, m: &ChunkManifest) -> Result<()>;

    fn get_meta(&self, key: &str) -> Result<Option<String>>;
    fn set_meta(&self, key: &str, value: &str) -> Result<()>;

    fn upsert_provider(&self, p: &ProviderConfig) -> Result<()>;
    fn get_provider(&self, id: &str) -> Result<Option<ProviderConfig>>;
    fn list_providers(&self) -> Result<Vec<ProviderConfig>>;
    fn delete_provider(&self, id: &str) -> Result<()>;

    fn client_id(&self) -> Result<String>;

    /// Record upsert and queue enqueue in one transaction (tech_design.md §4.1).
    fn upsert_record_and_enqueue(&self, r: &Record, q: &QueueItem) -> Result<i64>;
    /// Queue completion and record upsert in one transaction.
    fn complete_and_upsert(&self, id: i64, r: &Record) -> Result<()>;
}

#[cfg(feature = "native")]
const DDL: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
  key          TEXT PRIMARY KEY,
  value        TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS providers (
  id             TEXT PRIMARY KEY,
  kind           TEXT NOT NULL,
  label          TEXT NOT NULL,
  root_uri       TEXT NOT NULL,
  auth_kind      TEXT NOT NULL,
  cred_ref       TEXT,
  vault_enabled  INTEGER NOT NULL DEFAULT 0,
  vault_salt     BLOB,
  status         TEXT NOT NULL,
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS idx_providers_root ON providers(root_uri);

CREATE TABLE IF NOT EXISTS records (
  provider_id    TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
  path           TEXT NOT NULL,
  content_ref    TEXT,
  size           INTEGER NOT NULL DEFAULT 0,
  local_mtime    INTEGER NOT NULL,
  remote_marker  TEXT,
  remote_mtime   INTEGER,
  last_sync_at   INTEGER,
  state          TEXT NOT NULL,
  policy_version INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY (provider_id, path)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_records_state ON records(provider_id, state);
CREATE INDEX IF NOT EXISTS idx_records_dirty ON records(state) WHERE state <> 'clean';

CREATE TABLE IF NOT EXISTS queue_items (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  provider_id   TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
  path          TEXT NOT NULL,
  op            TEXT NOT NULL,
  content_ref   TEXT,
  enqueued_at   INTEGER NOT NULL,
  attempts      INTEGER NOT NULL DEFAULT 0,
  next_retry_at INTEGER,
  last_error    TEXT,
  client_id     TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_queue_due ON queue_items(next_retry_at);
CREATE UNIQUE INDEX IF NOT EXISTS idx_queue_path_op ON queue_items(provider_id, path, op)
  WHERE op = 'delete';

CREATE TABLE IF NOT EXISTS chunk_manifests (
  provider_id  TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
  path         TEXT NOT NULL,
  total_size   INTEGER NOT NULL,
  chunk_size   INTEGER NOT NULL,
  total_parts  INTEGER NOT NULL,
  cursor       INTEGER NOT NULL DEFAULT 0,
  session_ref  TEXT,
  content_hash TEXT,
  updated_at   INTEGER NOT NULL,
  PRIMARY KEY (provider_id, path)
) STRICT;
"#;

#[cfg(feature = "native")]
fn row_to_record(row: &Row<'_>) -> rusqlite::Result<Record> {
    Ok(Record {
        provider_id: row.get(0)?,
        path: row.get(1)?,
        content_ref: row.get(2)?,
        size: row.get(3)?,
        local_mtime: row.get(4)?,
        remote_marker: row.get(5)?,
        remote_mtime: row.get(6)?,
        last_sync_at: row.get(7)?,
        state: row.get(8)?,
        policy_version: row.get(9)?,
    })
}

#[cfg(feature = "native")]
fn row_to_provider(row: &Row<'_>) -> rusqlite::Result<ProviderConfig> {
    Ok(ProviderConfig {
        id: row.get(0)?,
        kind: row.get(1)?,
        label: row.get(2)?,
        root_uri: row.get(3)?,
        auth_kind: row.get(4)?,
        cred_ref: row.get(5)?,
        vault_enabled: row.get::<_, i64>(6)? != 0,
        vault_salt: row.get(7)?,
        status: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

#[cfg(feature = "native")]
fn row_to_queue(row: &Row<'_>) -> rusqlite::Result<QueueItem> {
    Ok(QueueItem {
        id: row.get(0)?,
        provider_id: row.get(1)?,
        path: row.get(2)?,
        op: row.get(3)?,
        content_ref: row.get(4)?,
        enqueued_at: row.get(5)?,
        attempts: row.get(6)?,
        next_retry_at: row.get(7)?,
        last_error: row.get(8)?,
        client_id: row.get(9)?,
    })
}

/// SQLite-backed metadata store (native backend).
#[cfg(feature = "native")]
pub struct SqliteStore {
    conn: Mutex<Connection>,
    path: PathBuf,
}

#[cfg(feature = "native")]
impl SqliteStore {
    pub fn open(path: &Path) -> Result<SqliteStore> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        Self::initialize(&conn)?;
        Ok(SqliteStore {
            conn: Mutex::new(conn),
            path: path.to_path_buf(),
        })
    }

    pub fn open_in_memory() -> Result<SqliteStore> {
        let conn = Connection::open_in_memory()?;
        Self::initialize(&conn)?;
        Ok(SqliteStore {
            conn: Mutex::new(conn),
            path: PathBuf::from(":memory:"),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn initialize(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON;",
        )?;
        conn.execute_batch(DDL)?;

        let existing: Option<String> = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(version) = existing {
            let version: i64 = version
                .parse()
                .map_err(|_| KdError::storage("schema_version is not an integer"))?;
            if version > SCHEMA_VERSION {
                return Err(KdError::storage(format!(
                    "database schema v{version} is newer than this SDK (v{SCHEMA_VERSION})"
                )));
            }
            if version < SCHEMA_VERSION {
                // v1 → v2: resumable upload manifests gained a content fingerprint
                // so a resume cannot splice a stale cursor onto different bytes.
                // Keep the whole step idempotent and atomic: a crash between the
                // column addition and the version bump must not brick the store.
                let tx = conn.unchecked_transaction()?;
                let has_column: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('chunk_manifests')
                     WHERE name = 'content_hash'",
                    [],
                    |r| r.get(0),
                )?;
                if has_column == 0 {
                    tx.execute(
                        "ALTER TABLE chunk_manifests ADD COLUMN content_hash TEXT",
                        [],
                    )?;
                }
                tx.execute(
                    "UPDATE meta SET value = ?1 WHERE key = 'schema_version'",
                    params![SCHEMA_VERSION.to_string()],
                )?;
                tx.commit()?;
            }
        } else {
            conn.execute(
                "INSERT INTO meta(key, value) VALUES ('schema_version', ?1)",
                params![SCHEMA_VERSION.to_string()],
            )?;
        }
        conn.execute(
            "INSERT OR IGNORE INTO meta(key, value) VALUES ('policy_version', ?1)",
            params![crate::model::POLICY_VERSION.to_string()],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO meta(key, value) VALUES ('client_id', ?1)",
            params![uuid::Uuid::new_v4().to_string()],
        )?;
        Ok(())
    }

    fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let guard = self
            .conn
            .lock()
            .map_err(|_| KdError::internal("metadata store mutex poisoned"))?;
        f(&guard)
    }
}

#[cfg(feature = "native")]
fn upsert_record_conn(conn: &Connection, r: &Record) -> Result<()> {
    conn.execute(
        "INSERT INTO records
           (provider_id, path, content_ref, size, local_mtime, remote_marker,
            remote_mtime, last_sync_at, state, policy_version)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(provider_id, path) DO UPDATE SET
           content_ref   = excluded.content_ref,
           size          = excluded.size,
           local_mtime   = excluded.local_mtime,
           remote_marker = excluded.remote_marker,
           remote_mtime  = excluded.remote_mtime,
           last_sync_at  = excluded.last_sync_at,
           state         = excluded.state,
           policy_version= excluded.policy_version",
        params![
            r.provider_id,
            r.path,
            r.content_ref,
            r.size,
            r.local_mtime,
            r.remote_marker,
            r.remote_mtime,
            r.last_sync_at,
            r.state,
            r.policy_version
        ],
    )?;
    Ok(())
}

#[cfg(feature = "native")]
fn enqueue_conn(conn: &Connection, item: &QueueItem) -> Result<i64> {
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM queue_items
             WHERE provider_id = ?1 AND path = ?2 AND op = ?3 AND attempts <= 20
             LIMIT 1",
            params![item.provider_id, item.path, item.op],
            |r| r.get(0),
        )
        .optional()?;

    if let Some(id) = existing {
        conn.execute(
            "UPDATE queue_items
             SET content_ref = ?1, enqueued_at = ?2, next_retry_at = NULL
             WHERE id = ?3",
            params![item.content_ref, item.enqueued_at, id],
        )?;
        return Ok(id);
    }

    conn.execute(
        "INSERT INTO queue_items
           (provider_id, path, op, content_ref, enqueued_at, attempts,
            next_retry_at, last_error, client_id)
         VALUES (?1, ?2, ?3, ?4, ?5, 0, NULL, NULL, ?6)",
        params![
            item.provider_id,
            item.path,
            item.op,
            item.content_ref,
            item.enqueued_at,
            item.client_id
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

#[cfg(feature = "native")]
impl MetaStore for SqliteStore {
    fn get_record(&self, pid: &str, path: &str) -> Result<Option<Record>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT provider_id, path, content_ref, size, local_mtime, remote_marker,
                        remote_mtime, last_sync_at, state, policy_version
                 FROM records WHERE provider_id = ?1 AND path = ?2",
            )?;
            Ok(stmt
                .query_row(params![pid, path], row_to_record)
                .optional()?)
        })
    }

    fn upsert_record(&self, r: &Record) -> Result<()> {
        self.with_conn(|conn| upsert_record_conn(conn, r))
    }

    fn delete_record(&self, pid: &str, path: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM records WHERE provider_id = ?1 AND path = ?2",
                params![pid, path],
            )?;
            Ok(())
        })
    }

    fn list_records(&self, pid: &str) -> Result<Vec<Record>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT provider_id, path, content_ref, size, local_mtime, remote_marker,
                        remote_mtime, last_sync_at, state, policy_version
                 FROM records WHERE provider_id = ?1 ORDER BY path",
            )?;
            let rows = stmt.query_map(params![pid], row_to_record)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    fn enqueue(&self, item: QueueItem) -> Result<i64> {
        self.with_conn(|conn| enqueue_conn(conn, &item))
    }

    fn due_queue(&self, now: i64, limit: usize) -> Result<Vec<QueueItem>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, provider_id, path, op, content_ref, enqueued_at, attempts,
                        next_retry_at, last_error, client_id
                 FROM queue_items
                 WHERE attempts <= 20
                   AND (next_retry_at IS NULL OR next_retry_at <= ?1)
                 ORDER BY id
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![now, limit as i64], row_to_queue)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    fn complete_queue(&self, id: i64) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM queue_items WHERE id = ?1", params![id])?;
            Ok(())
        })
    }

    fn drop_pending_writes(&self, provider_id: &str, path: &str) -> Result<Vec<String>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, content_ref FROM queue_items
                 WHERE provider_id = ?1 AND path = ?2 AND op IN ('put', 'delete')",
            )?;
            let rows = stmt.query_map(params![provider_id, path], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
            })?;
            let mut ids = Vec::new();
            let mut blobs = Vec::new();
            for row in rows {
                let (id, content_ref) = row?;
                ids.push(id);
                if let Some(content_ref) = content_ref {
                    blobs.push(content_ref);
                }
            }
            for id in &ids {
                conn.execute("DELETE FROM queue_items WHERE id = ?1", params![id])?;
            }
            Ok(blobs)
        })
    }

    fn fail_queue(
        &self,
        id: i64,
        attempts: i64,
        next_retry_at: Option<i64>,
        last_error: &str,
    ) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE queue_items
                 SET attempts = ?1, next_retry_at = ?2, last_error = ?3
                 WHERE id = ?4",
                params![attempts, next_retry_at, last_error, id],
            )?;
            Ok(())
        })
    }

    fn queue_stats(&self) -> Result<(u32, Option<i64>)> {
        self.with_conn(|conn| {
            let (count, oldest): (i64, Option<i64>) = conn.query_row(
                "SELECT COUNT(*), MIN(enqueued_at) FROM queue_items WHERE attempts <= 20",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok((count as u32, oldest))
        })
    }

    fn clear_queue_backoff(&self, provider_id: &str) -> Result<u32> {
        self.with_conn(|conn| {
            let revived: u32 = conn.query_row(
                "SELECT COUNT(*) FROM queue_items WHERE provider_id = ?1 AND attempts > 20",
                params![provider_id],
                |r| r.get(0),
            )?;
            conn.execute(
                "UPDATE queue_items
                 SET next_retry_at = NULL,
                     attempts = CASE WHEN attempts > 20 THEN 0 ELSE attempts END
                 WHERE provider_id = ?1
                   AND (next_retry_at IS NOT NULL OR attempts > 20)",
                params![provider_id],
            )?;
            Ok(revived)
        })
    }

    fn earliest_retry_at(&self) -> Result<Option<i64>> {
        self.with_conn(|conn| {
            let earliest: Option<i64> = conn.query_row(
                "SELECT MIN(next_retry_at) FROM queue_items
                 WHERE attempts <= 20 AND next_retry_at IS NOT NULL",
                [],
                |r| r.get(0),
            )?;
            Ok(earliest)
        })
    }

    fn chunk_get(&self, pid: &str, path: &str) -> Result<Option<ChunkManifest>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT provider_id, path, total_size, chunk_size, total_parts, cursor,
                        session_ref, content_hash, updated_at
                 FROM chunk_manifests WHERE provider_id = ?1 AND path = ?2",
            )?;
            Ok(stmt
                .query_row(params![pid, path], |row| {
                    Ok(ChunkManifest {
                        provider_id: row.get(0)?,
                        path: row.get(1)?,
                        total_size: row.get(2)?,
                        chunk_size: row.get(3)?,
                        total_parts: row.get(4)?,
                        cursor: row.get(5)?,
                        session_ref: row.get(6)?,
                        content_hash: row.get(7)?,
                        updated_at: row.get(8)?,
                    })
                })
                .optional()?)
        })
    }

    fn chunk_set(&self, m: &ChunkManifest) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO chunk_manifests
                   (provider_id, path, total_size, chunk_size, total_parts, cursor,
                    session_ref, content_hash, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(provider_id, path) DO UPDATE SET
                   total_size = excluded.total_size,
                   chunk_size = excluded.chunk_size,
                   total_parts = excluded.total_parts,
                   cursor = excluded.cursor,
                   session_ref = excluded.session_ref,
                   content_hash = excluded.content_hash,
                   updated_at = excluded.updated_at",
                params![
                    m.provider_id,
                    m.path,
                    m.total_size,
                    m.chunk_size,
                    m.total_parts,
                    m.cursor,
                    m.session_ref,
                    m.content_hash,
                    m.updated_at
                ],
            )?;
            Ok(())
        })
    }

    fn get_meta(&self, key: &str) -> Result<Option<String>> {
        self.with_conn(|conn| {
            Ok(conn
                .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
                    r.get(0)
                })
                .optional()?)
        })
    }

    fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO meta(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
            Ok(())
        })
    }

    fn upsert_provider(&self, p: &ProviderConfig) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO providers
                   (id, kind, label, root_uri, auth_kind, cred_ref, vault_enabled,
                    vault_salt, status, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(id) DO UPDATE SET
                   kind = excluded.kind,
                   label = excluded.label,
                   root_uri = excluded.root_uri,
                   auth_kind = excluded.auth_kind,
                   cred_ref = excluded.cred_ref,
                   vault_enabled = excluded.vault_enabled,
                   vault_salt = excluded.vault_salt,
                   status = excluded.status,
                   updated_at = excluded.updated_at",
                params![
                    p.id,
                    p.kind,
                    p.label,
                    p.root_uri,
                    p.auth_kind,
                    p.cred_ref,
                    p.vault_enabled as i64,
                    p.vault_salt,
                    p.status,
                    p.created_at,
                    p.updated_at
                ],
            )?;
            Ok(())
        })
    }

    fn get_provider(&self, id: &str) -> Result<Option<ProviderConfig>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, kind, label, root_uri, auth_kind, cred_ref, vault_enabled,
                        vault_salt, status, created_at, updated_at
                 FROM providers WHERE id = ?1",
            )?;
            Ok(stmt.query_row(params![id], row_to_provider).optional()?)
        })
    }

    fn list_providers(&self) -> Result<Vec<ProviderConfig>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, kind, label, root_uri, auth_kind, cred_ref, vault_enabled,
                        vault_salt, status, created_at, updated_at
                 FROM providers ORDER BY created_at",
            )?;
            let rows = stmt.query_map([], row_to_provider)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    fn delete_provider(&self, id: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM providers WHERE id = ?1", params![id])?;
            Ok(())
        })
    }

    fn client_id(&self) -> Result<String> {
        if let Some(id) = self.get_meta("client_id")? {
            return Ok(id);
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.set_meta("client_id", &id)?;
        Ok(id)
    }

    fn upsert_record_and_enqueue(&self, r: &Record, q: &QueueItem) -> Result<i64> {
        let guard = self
            .conn
            .lock()
            .map_err(|_| KdError::internal("metadata store mutex poisoned"))?;
        let conn = &*guard;
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let result = (|| -> Result<i64> {
            upsert_record_conn(conn, r)?;
            enqueue_conn(conn, q)
        })();
        match result {
            Ok(id) => {
                conn.execute_batch("COMMIT")?;
                Ok(id)
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    fn complete_and_upsert(&self, id: i64, r: &Record) -> Result<()> {
        let guard = self
            .conn
            .lock()
            .map_err(|_| KdError::internal("metadata store mutex poisoned"))?;
        let conn = &*guard;
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let result = (|| -> Result<()> {
            upsert_record_conn(conn, r)?;
            conn.execute("DELETE FROM queue_items WHERE id = ?1", params![id])?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                conn.execute_batch("COMMIT")?;
                Ok(())
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }
}

/// Key/value backend supplied by the host on wasm (tech_design.md Q4).
pub trait HostKv: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>>;
    fn set(&self, key: &str, value: &str) -> Result<()>;
    fn del(&self, key: &str) -> Result<()>;
    fn list(&self, prefix: &str) -> Result<Vec<String>>;
}

/// In-memory `HostKv` used by tests and by hosts that do not persist.
#[derive(Default)]
pub struct MemoryKv {
    map: Mutex<HashMap<String, String>>,
}

impl MemoryKv {
    pub fn new() -> MemoryKv {
        MemoryKv::default()
    }
}

impl HostKv for MemoryKv {
    fn get(&self, key: &str) -> Result<Option<String>> {
        let map = self
            .map
            .lock()
            .map_err(|_| KdError::internal("kv poisoned"))?;
        Ok(map.get(key).cloned())
    }

    fn set(&self, key: &str, value: &str) -> Result<()> {
        let mut map = self
            .map
            .lock()
            .map_err(|_| KdError::internal("kv poisoned"))?;
        map.insert(key.to_string(), value.to_string());
        Ok(())
    }

    fn del(&self, key: &str) -> Result<()> {
        let mut map = self
            .map
            .lock()
            .map_err(|_| KdError::internal("kv poisoned"))?;
        map.remove(key);
        Ok(())
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let map = self
            .map
            .lock()
            .map_err(|_| KdError::internal("kv poisoned"))?;
        let mut out: Vec<String> = map
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect();
        out.sort();
        Ok(out)
    }
}

/// Host-KV implementation of `MetaStore` for wasm targets.
pub struct HostKvStore {
    kv: Arc<dyn HostKv>,
}

impl HostKvStore {
    pub fn new(kv: Arc<dyn HostKv>) -> HostKvStore {
        HostKvStore { kv }
    }

    fn get_json<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        match self.kv.get(key)? {
            Some(raw) => Ok(Some(serde_json::from_str(&raw)?)),
            None => Ok(None),
        }
    }

    fn set_json<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let raw = serde_json::to_string(value)?;
        self.kv.set(key, &raw)
    }

    fn next_id(&self) -> Result<i64> {
        let key = "meta:qseq";
        let next = match self.kv.get(key)? {
            Some(raw) => raw.parse::<i64>().unwrap_or(0) + 1,
            None => 1,
        };
        self.kv.set(key, &next.to_string())?;
        Ok(next)
    }
}

fn record_key(pid: &str, path: &str) -> String {
    format!("rec:{pid}:{path}")
}

impl MetaStore for HostKvStore {
    fn get_record(&self, pid: &str, path: &str) -> Result<Option<Record>> {
        self.get_json(&record_key(pid, path))
    }

    fn upsert_record(&self, r: &Record) -> Result<()> {
        self.set_json(&record_key(&r.provider_id, &r.path), r)
    }

    fn delete_record(&self, pid: &str, path: &str) -> Result<()> {
        self.kv.del(&record_key(pid, path))
    }

    fn list_records(&self, pid: &str) -> Result<Vec<Record>> {
        let prefix = format!("rec:{pid}:");
        let mut out = Vec::new();
        for key in self.kv.list(&prefix)? {
            if let Some(record) = self.get_json::<Record>(&key)? {
                out.push(record);
            }
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    fn enqueue(&self, item: QueueItem) -> Result<i64> {
        // Coalesce the same (provider, path, op) like the SQLite backend.
        for key in self.kv.list("q:")? {
            if let Some(mut existing) = self.get_json::<QueueItem>(&key)? {
                if existing.provider_id == item.provider_id
                    && existing.path == item.path
                    && existing.op == item.op
                    && existing.attempts <= 20
                {
                    existing.content_ref = item.content_ref;
                    existing.enqueued_at = item.enqueued_at;
                    existing.next_retry_at = None;
                    self.set_json(&key, &existing)?;
                    return Ok(existing.id);
                }
            }
        }
        let id = self.next_id()?;
        let mut item = item;
        item.id = id;
        self.set_json(&format!("q:{id}"), &item)?;
        Ok(id)
    }

    fn due_queue(&self, now: i64, limit: usize) -> Result<Vec<QueueItem>> {
        let mut out = Vec::new();
        for key in self.kv.list("q:")? {
            if let Some(item) = self.get_json::<QueueItem>(&key)? {
                let due = item.next_retry_at.map(|t| t <= now).unwrap_or(true);
                if item.attempts <= 20 && due {
                    out.push(item);
                }
            }
        }
        out.sort_by_key(|i| i.id);
        out.truncate(limit);
        Ok(out)
    }

    fn complete_queue(&self, id: i64) -> Result<()> {
        self.kv.del(&format!("q:{id}"))
    }

    fn drop_pending_writes(&self, provider_id: &str, path: &str) -> Result<Vec<String>> {
        let mut blobs = Vec::new();
        let mut keys = Vec::new();
        for key in self.kv.list("q:")? {
            if let Some(item) = self.get_json::<QueueItem>(&key)? {
                if item.provider_id == provider_id
                    && item.path == path
                    && (item.op == crate::model::OP_PUT || item.op == crate::model::OP_DELETE)
                {
                    if let Some(content_ref) = item.content_ref {
                        blobs.push(content_ref);
                    }
                    keys.push(key);
                }
            }
        }
        for key in keys {
            self.kv.del(&key)?;
        }
        Ok(blobs)
    }

    fn fail_queue(
        &self,
        id: i64,
        attempts: i64,
        next_retry_at: Option<i64>,
        last_error: &str,
    ) -> Result<()> {
        let key = format!("q:{id}");
        if let Some(mut item) = self.get_json::<QueueItem>(&key)? {
            item.attempts = attempts;
            item.next_retry_at = next_retry_at;
            item.last_error = Some(last_error.to_string());
            self.set_json(&key, &item)?;
        }
        Ok(())
    }

    fn queue_stats(&self) -> Result<(u32, Option<i64>)> {
        let mut count = 0u32;
        let mut oldest: Option<i64> = None;
        for key in self.kv.list("q:")? {
            if let Some(item) = self.get_json::<QueueItem>(&key)? {
                if item.attempts <= 20 {
                    count += 1;
                    oldest = Some(oldest.map_or(item.enqueued_at, |o| o.min(item.enqueued_at)));
                }
            }
        }
        Ok((count, oldest))
    }

    fn clear_queue_backoff(&self, provider_id: &str) -> Result<u32> {
        let mut revived = 0u32;
        for key in self.kv.list("q:")? {
            if let Some(mut item) = self.get_json::<QueueItem>(&key)? {
                if item.provider_id == provider_id
                    && (item.next_retry_at.is_some() || item.attempts > 20)
                {
                    item.next_retry_at = None;
                    if item.attempts > 20 {
                        item.attempts = 0;
                        revived += 1;
                    }
                    self.set_json(&key, &item)?;
                }
            }
        }
        Ok(revived)
    }

    fn earliest_retry_at(&self) -> Result<Option<i64>> {
        let mut earliest: Option<i64> = None;
        for key in self.kv.list("q:")? {
            if let Some(item) = self.get_json::<QueueItem>(&key)? {
                if item.attempts <= 20 {
                    if let Some(at) = item.next_retry_at {
                        earliest = Some(earliest.map_or(at, |e| e.min(at)));
                    }
                }
            }
        }
        Ok(earliest)
    }

    fn chunk_get(&self, pid: &str, path: &str) -> Result<Option<ChunkManifest>> {
        self.get_json(&format!("chunk:{pid}:{path}"))
    }

    fn chunk_set(&self, m: &ChunkManifest) -> Result<()> {
        self.set_json(&format!("chunk:{}:{}", m.provider_id, m.path), m)
    }

    fn get_meta(&self, key: &str) -> Result<Option<String>> {
        self.kv.get(&format!("meta:{key}"))
    }

    fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.kv.set(&format!("meta:{key}"), value)
    }

    fn upsert_provider(&self, p: &ProviderConfig) -> Result<()> {
        self.set_json(&format!("prov:{}", p.id), p)
    }

    fn get_provider(&self, id: &str) -> Result<Option<ProviderConfig>> {
        self.get_json(&format!("prov:{id}"))
    }

    fn list_providers(&self) -> Result<Vec<ProviderConfig>> {
        let mut out = Vec::new();
        for key in self.kv.list("prov:")? {
            if let Some(p) = self.get_json::<ProviderConfig>(&key)? {
                out.push(p);
            }
        }
        out.sort_by_key(|p| p.created_at);
        Ok(out)
    }

    fn delete_provider(&self, id: &str) -> Result<()> {
        self.kv.del(&format!("prov:{id}"))?;
        for key in self.kv.list(&format!("rec:{id}:"))? {
            self.kv.del(&key)?;
        }
        for key in self.kv.list("q:")? {
            if let Some(item) = self.get_json::<QueueItem>(&key)? {
                if item.provider_id == id {
                    self.kv.del(&key)?;
                }
            }
        }
        for key in self.kv.list(&format!("chunk:{id}:"))? {
            self.kv.del(&key)?;
        }
        Ok(())
    }

    fn client_id(&self) -> Result<String> {
        if let Some(id) = self.get_meta("client_id")? {
            return Ok(id);
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.set_meta("client_id", &id)?;
        Ok(id)
    }

    fn upsert_record_and_enqueue(&self, r: &Record, q: &QueueItem) -> Result<i64> {
        self.upsert_record(r)?;
        self.enqueue(q.clone())
    }

    fn complete_and_upsert(&self, id: i64, r: &Record) -> Result<()> {
        self.upsert_record(r)?;
        self.complete_queue(id)
    }
}

/// Convenience constructor for a fresh client id (used by tests and by `api`).
pub fn new_client_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Current wall clock, re-exported so callers do not need `model`.
pub fn clock_ms() -> i64 {
    now_ms()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Record, STATE_CLEAN, STATE_LOCAL_DIRTY};

    #[test]
    fn drop_pending_writes_removes_only_that_paths_rows() {
        let store = SqliteStore::open_in_memory().unwrap();
        provider(&store, "p1");
        let item = |path: &str, op: &str, content: Option<String>| QueueItem {
            id: 0,
            provider_id: "p1".into(),
            path: path.into(),
            op: op.into(),
            content_ref: content,
            enqueued_at: now_ms(),
            attempts: 0,
            next_retry_at: None,
            last_error: None,
            client_id: new_client_id(),
        };
        store
            .enqueue(item(
                "shared/notes.md",
                crate::model::OP_PUT,
                Some("blob-a".into()),
            ))
            .unwrap();
        store
            .enqueue(item("shared/notes.md", crate::model::OP_DELETE, None))
            .unwrap();
        store
            .enqueue(item(
                "other/file.md",
                crate::model::OP_PUT,
                Some("blob-b".into()),
            ))
            .unwrap();

        let dropped = store.drop_pending_writes("p1", "shared/notes.md").unwrap();
        assert_eq!(dropped, vec!["blob-a".to_string()]);

        // Only the untouched path's row survives; the losers are gone.
        let due = store.due_queue(now_ms(), 100).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].path, "other/file.md");

        // Dropping again is a no-op.
        assert!(store
            .drop_pending_writes("p1", "shared/notes.md")
            .unwrap()
            .is_empty());
    }

    fn provider(store: &dyn MetaStore, id: &str) {
        store
            .upsert_provider(&ProviderConfig::new(id, "webdav", "Test", "basic", None))
            .unwrap();
    }

    fn record(pid: &str, path: &str) -> Record {
        Record {
            provider_id: pid.into(),
            path: path.into(),
            content_ref: Some("abc".into()),
            size: 3,
            local_mtime: 1,
            remote_marker: None,
            remote_mtime: None,
            last_sync_at: None,
            state: STATE_LOCAL_DIRTY.into(),
            policy_version: 1,
        }
    }

    #[cfg(feature = "native")]
    #[test]
    fn sqlite_migration_creates_schema_and_bootstrap_rows() {
        let store = SqliteStore::open_in_memory().unwrap();
        assert_eq!(
            store.get_meta("schema_version").unwrap().as_deref(),
            Some("2")
        );
        assert_eq!(
            store.get_meta("policy_version").unwrap().as_deref(),
            Some("1")
        );
        assert!(store.get_meta("client_id").unwrap().is_some());
    }

    #[cfg(feature = "native")]
    #[test]
    fn sqlite_migrates_v1_chunk_manifests_to_v2() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kd.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO meta VALUES ('schema_version', '1');
                 CREATE TABLE chunk_manifests (
                   provider_id TEXT NOT NULL,
                   path        TEXT NOT NULL,
                   total_size  INTEGER NOT NULL,
                   chunk_size  INTEGER NOT NULL,
                   total_parts INTEGER NOT NULL,
                   cursor      INTEGER NOT NULL DEFAULT 0,
                   session_ref TEXT,
                   updated_at  INTEGER NOT NULL,
                   PRIMARY KEY (provider_id, path));",
            )
            .unwrap();
        }
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(
            store.get_meta("schema_version").unwrap().as_deref(),
            Some("2")
        );
        let manifest = ChunkManifest {
            provider_id: "p".into(),
            path: "a.bin".into(),
            total_size: 8,
            chunk_size: 4,
            total_parts: 2,
            cursor: 1,
            session_ref: Some("mem:a.bin".into()),
            content_hash: Some("fingerprint".into()),
            updated_at: 7,
        };
        store.chunk_set(&manifest).unwrap();
        assert_eq!(store.chunk_get("p", "a.bin").unwrap().unwrap(), manifest);
    }

    #[cfg(feature = "native")]
    #[test]
    fn sqlite_reopen_preserves_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meta.db");
        {
            let store = SqliteStore::open(&path).unwrap();
            provider(&store, "p1");
            store.upsert_record(&record("p1", "a.txt")).unwrap();
        }
        let store = SqliteStore::open(&path).unwrap();
        let rec = store.get_record("p1", "a.txt").unwrap().unwrap();
        assert_eq!(rec.path, "a.txt");
        assert_eq!(rec.state, STATE_LOCAL_DIRTY);
    }

    #[cfg(feature = "native")]
    #[test]
    fn sqlite_queue_coalesces_put() {
        let store = SqliteStore::open_in_memory().unwrap();
        provider(&store, "p1");
        let cid = store.client_id().unwrap();
        let id1 = store
            .enqueue(QueueItem::new(
                "p1",
                "a.txt",
                "put",
                Some("b1".into()),
                &cid,
            ))
            .unwrap();
        let id2 = store
            .enqueue(QueueItem::new(
                "p1",
                "a.txt",
                "put",
                Some("b2".into()),
                &cid,
            ))
            .unwrap();
        assert_eq!(id1, id2);
        let due = store.due_queue(i64::MAX, 10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].content_ref.as_deref(), Some("b2"));
    }

    #[cfg(feature = "native")]
    #[test]
    fn sqlite_record_and_queue_are_transactional() {
        let store = SqliteStore::open_in_memory().unwrap();
        provider(&store, "p1");
        let cid = store.client_id().unwrap();
        let rec = record("p1", "a.txt");
        let item = QueueItem::new("p1", "a.txt", "put", Some("abc".into()), &cid);
        let id = store.upsert_record_and_enqueue(&rec, &item).unwrap();
        assert!(id > 0);
        assert_eq!(store.due_queue(i64::MAX, 10).unwrap().len(), 1);
        let mut clean = rec.clone();
        clean.state = STATE_CLEAN.into();
        store.complete_and_upsert(id, &clean).unwrap();
        assert_eq!(store.due_queue(i64::MAX, 10).unwrap().len(), 0);
        assert_eq!(
            store.get_record("p1", "a.txt").unwrap().unwrap().state,
            STATE_CLEAN
        );
    }

    #[test]
    fn hostkv_conformance() {
        let kv = Arc::new(MemoryKv::new());
        let store = HostKvStore::new(kv);
        provider(&store, "p1");
        let cid = store.client_id().unwrap();
        store.upsert_record(&record("p1", "a.txt")).unwrap();
        assert_eq!(
            store.get_record("p1", "a.txt").unwrap().unwrap().path,
            "a.txt"
        );
        assert_eq!(store.list_records("p1").unwrap().len(), 1);

        let id = store
            .enqueue(QueueItem::new(
                "p1",
                "a.txt",
                "put",
                Some("b1".into()),
                &cid,
            ))
            .unwrap();
        let id2 = store
            .enqueue(QueueItem::new(
                "p1",
                "a.txt",
                "put",
                Some("b2".into()),
                &cid,
            ))
            .unwrap();
        assert_eq!(id, id2);
        let due = store.due_queue(i64::MAX, 10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].content_ref.as_deref(), Some("b2"));

        store.fail_queue(id, 3, Some(0), "network").unwrap();
        let due = store.due_queue(i64::MAX, 10).unwrap();
        assert_eq!(due[0].attempts, 3);
        store.complete_queue(id).unwrap();
        assert!(store.due_queue(i64::MAX, 10).unwrap().is_empty());
        assert_eq!(store.queue_stats().unwrap().0, 0);
    }

    #[cfg(feature = "native")]
    #[test]
    fn sqlite_clear_queue_backoff_is_provider_scoped_and_tracks_earliest_retry() {
        let store = SqliteStore::open_in_memory().unwrap();
        provider(&store, "p1");
        provider(&store, "p2");
        let cid = store.client_id().unwrap();
        let a = store
            .enqueue(QueueItem::new(
                "p1",
                "a.txt",
                "put",
                Some("b1".into()),
                &cid,
            ))
            .unwrap();
        let b = store
            .enqueue(QueueItem::new(
                "p1",
                "b.txt",
                "put",
                Some("b2".into()),
                &cid,
            ))
            .unwrap();
        let c = store
            .enqueue(QueueItem::new(
                "p2",
                "c.txt",
                "put",
                Some("b3".into()),
                &cid,
            ))
            .unwrap();
        let d = store
            .enqueue(QueueItem::new(
                "p1",
                "d.txt",
                "put",
                Some("b4".into()),
                &cid,
            ))
            .unwrap();
        store.fail_queue(a, 1, Some(500), "network").unwrap();
        store.fail_queue(b, 1, Some(900), "network").unwrap();
        store.fail_queue(c, 1, Some(300), "network").unwrap();
        store.fail_queue(d, 21, None, "auth").unwrap();
        assert_eq!(store.earliest_retry_at().unwrap(), Some(300));

        assert_eq!(store.clear_queue_backoff("p1").unwrap(), 1);
        // Only p1 is released; p2 stays armed and still drives the earliest retry.
        // The p1 dead-letter row is revived while live attempts stay untouched.
        assert_eq!(store.earliest_retry_at().unwrap(), Some(300));
        let due: Vec<QueueItem> = store.due_queue(100, 10).unwrap();
        assert_eq!(due.len(), 3);
        assert!(due.iter().all(|i| i.provider_id == "p1"));
        assert!(due.iter().all(|i| i.next_retry_at.is_none()));
        assert_eq!(
            due.iter().filter(|i| i.attempts == 1).count(),
            2,
            "live rows keep their attempt count"
        );
        assert_eq!(
            due.iter().filter(|i| i.attempts == 0).count(),
            1,
            "dead-letter row is revived"
        );

        assert_eq!(store.clear_queue_backoff("p2").unwrap(), 0);
        assert_eq!(store.earliest_retry_at().unwrap(), None);
        assert_eq!(store.due_queue(100, 10).unwrap().len(), 4);
    }

    #[test]
    fn hostkv_clear_queue_backoff_is_provider_scoped_and_tracks_earliest_retry() {
        let store = HostKvStore::new(Arc::new(MemoryKv::new()));
        provider(&store, "p1");
        provider(&store, "p2");
        let cid = store.client_id().unwrap();
        let a = store
            .enqueue(QueueItem::new(
                "p1",
                "a.txt",
                "put",
                Some("b1".into()),
                &cid,
            ))
            .unwrap();
        let b = store
            .enqueue(QueueItem::new(
                "p1",
                "b.txt",
                "put",
                Some("b2".into()),
                &cid,
            ))
            .unwrap();
        let c = store
            .enqueue(QueueItem::new(
                "p2",
                "c.txt",
                "put",
                Some("b3".into()),
                &cid,
            ))
            .unwrap();
        let d = store
            .enqueue(QueueItem::new(
                "p1",
                "d.txt",
                "put",
                Some("b4".into()),
                &cid,
            ))
            .unwrap();
        store.fail_queue(a, 1, Some(500), "network").unwrap();
        store.fail_queue(b, 1, Some(900), "network").unwrap();
        store.fail_queue(c, 1, Some(300), "network").unwrap();
        store.fail_queue(d, 21, None, "auth").unwrap();
        assert_eq!(store.earliest_retry_at().unwrap(), Some(300));

        assert_eq!(store.clear_queue_backoff("p1").unwrap(), 1);
        assert_eq!(store.earliest_retry_at().unwrap(), Some(300));
        let due: Vec<QueueItem> = store.due_queue(100, 10).unwrap();
        assert_eq!(due.len(), 3);
        assert!(due.iter().all(|i| i.provider_id == "p1"));
        assert!(due.iter().all(|i| i.next_retry_at.is_none()));
        assert_eq!(due.iter().filter(|i| i.attempts == 1).count(), 2);
        assert_eq!(due.iter().filter(|i| i.attempts == 0).count(), 1);

        assert_eq!(store.clear_queue_backoff("p2").unwrap(), 0);
        assert_eq!(store.earliest_retry_at().unwrap(), None);
        assert_eq!(store.due_queue(100, 10).unwrap().len(), 4);
    }
}
