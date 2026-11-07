// Runtime proof for host-supplied persistence (plan §9.2 R-02).
//
// Two plain JS Maps stand in for IndexedDB/OPFS: everything written by one client
// instance must still be there for the next one, which is exactly what the web
// build lacked while it was all in process memory.

import { test } from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const wasmDir =
  process.env.KYLINDRIVER_WASM_DIR ||
  path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "pkg");
const { default: binding } = await import(
  pathToFileURL(path.join(wasmDir, "kylindriver_js_lite.js")).href
);

const { KdClient } = binding;

const bytesOf = (s) => new TextEncoder().encode(s);
const strOf = (u8) => new TextDecoder().decode(u8);

/** Synchronous stand-ins for a persistent kv map and content files. */
function persistentStores() {
  const kv = new Map();
  const files = new Map();
  const kvStore = {
    get: (key) => (kv.has(key) ? kv.get(key) : null),
    set: (key, value) => {
      kv.set(key, value);
    },
    del: (key) => {
      kv.delete(key);
    },
    list: (prefix) => [...kv.keys()].filter((key) => key.startsWith(prefix)),
  };
  const blobStore = {
    put: (ref, bytes) => {
      files.set(ref, new Uint8Array(bytes));
    },
    get: (ref) => (files.has(ref) ? files.get(ref) : null),
    has: (ref) => files.has(ref),
    del: (ref) => {
      files.delete(ref);
    },
  };
  return { kv, files, kvStore, blobStore };
}

test("metadata, content and the queue survive a client restart", () => {
  const stores = persistentStores();

  const first = KdClient.withStorage(stores.kvStore, stores.blobStore);
  const id = first.connect_webdav("https://nas.example/dav", "kim", "pw", "My NAS");
  first.put(id, "doc.txt", bytesOf("persisted bytes"));
  assert.equal(first.queue_stats().pending, 1, "no transport, so the write is queued");
  first.free();

  const second = KdClient.withStorage(stores.kvStore, stores.blobStore);
  const providers = second.configured_providers();
  assert.equal(providers.length, 1, "the provider row is persisted");
  assert.equal(providers[0].label, "My NAS");
  assert.equal(strOf(second.get(providers[0].id, "doc.txt")), "persisted bytes");
  assert.equal(second.queue_stats().pending, 1, "the durable queue survives the restart");
  second.free();
});

test("content is stored under the kernel's content-addressed ref", () => {
  const stores = persistentStores();
  const client = KdClient.withStorage(stores.kvStore, stores.blobStore);
  const id = client.connect_webdav("https://nas.example/dav", "kim", "pw", "My NAS");
  client.put(id, "hashed.txt", bytesOf("hashed payload"));

  const expected = crypto.createHash("sha256").update("hashed payload").digest("hex");
  assert.ok(stores.files.has(expected), "the host must receive the sha256 content ref");
  assert.equal(strOf(stores.files.get(expected)), "hashed payload");
  client.free();
});

test("without withStorage the state stays in process memory", () => {
  const stores = persistentStores();
  const client = new KdClient();
  const id = client.connect_webdav("https://nas.example/dav", "kim", "pw", "My NAS");
  client.put(id, "volatile.txt", bytesOf("volatile"));
  client.free();

  const reloaded = KdClient.withStorage(stores.kvStore, stores.blobStore);
  assert.equal(reloaded.configured_providers().length, 0, "a plain client must not write to host storage");
  reloaded.free();
});
