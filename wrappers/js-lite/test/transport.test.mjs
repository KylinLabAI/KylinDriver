// Runtime proof for the host-supplied transport (plan §9.1 R-01).
//
// A synchronous in-memory object stands in for the host's WebDAV client, so this
// test proves the real wasm kernel talks to remote storage through the registered
// connector: a remote read returns the host's bytes, a queued write reaches the
// host on sync, and a host error keeps its ABI code at the JS seam.

import { test } from "node:test";
import assert from "node:assert/strict";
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

/** A synchronous connector object over an in-memory file map. */
function memoryTransport(seed = {}) {
  const files = new Map(Object.entries(seed));
  let rev = 0;
  return {
    files,
    list(prefix) {
      const items = [...files.keys()]
        .filter((p) => p.startsWith(prefix))
        .map((p) => ({ path: p, size: files.get(p).length, marker: `m${rev}`, isDir: false }));
      return { items, next: null };
    },
    read(path) {
      if (!files.has(path)) return null;
      return new TextEncoder().encode(files.get(path));
    },
    write(path, data) {
      assert.ok(data instanceof Uint8Array, "the kernel must hand the host bytes");
      files.set(path, strOf(data));
      rev += 1;
      return `m${rev}`;
    },
    delete(path) {
      files.delete(path);
    },
  };
}

function connect(client) {
  return client.connect_webdav("https://nas.example/dav", "kim", "pw", "My NAS");
}

test("a remote-only read is served through the attached transport", () => {
  const client = new KdClient();
  const id = connect(client);
  const transport = memoryTransport({ "remote.txt": "from the server" });
  client.attach_transport(id, transport);

  const got = client.get(id, "remote.txt");
  assert.equal(strOf(got), "from the server");
  assert.equal(transport.files.get("remote.txt"), "from the server", "the read must not write");
  client.free();
});

test("a queued write reaches the host on sync and drains the queue", () => {
  const client = new KdClient();
  const id = connect(client);
  const transport = memoryTransport();
  client.attach_transport(id, transport);

  client.put(id, "notes/out.txt", bytesOf("queued locally"));
  assert.ok(client.queue_stats().pending >= 1);

  client.sync(id, false);

  assert.equal(transport.files.get("notes/out.txt"), "queued locally");
  assert.equal(client.queue_stats().pending, 0);
  const event = client.last_status();
  assert.ok(event, "a sync pass always ends with a terminal status event");
  assert.equal(event.errorCode, 0, "a real sync must not report the unavailable boundary");
  client.free();
});

test("list merges remote entries the host reports", () => {
  const client = new KdClient();
  const id = connect(client);
  client.attach_transport(id, memoryTransport({ "docs/readme.md": "remote" }));

  const page = client.list(id, "");
  const remote = page.items.find((i) => i.path === "docs/readme.md");
  assert.ok(remote, "remote-only files must appear in the merged listing");
  assert.equal(remote.local, false);
  client.free();
});

test("a host error keeps its ABI code at the JS seam", () => {
  const client = new KdClient();
  const id = connect(client);
  const transport = memoryTransport();
  transport.read = () => {
    const err = new Error("token expired");
    err.code = 5;
    throw err;
  };
  client.attach_transport(id, transport);

  let code = 0;
  try {
    client.get(id, "never-cached.bin");
  } catch (err) {
    code = err.code;
  }
  assert.equal(code, 5, "KD_E_AUTH_REQUIRED must survive the host seam");
  client.free();
});

test("without a transport, a prior remote failure leaves list a local view", () => {
  const client = new KdClient();
  const id = connect(client);
  // A failed remote read must not poison the listing with a typed-unavailable
  // connector: `list` stays the local view, no matter the call order.
  try {
    client.get(id, "never-cached.txt");
  } catch (err) {
    assert.equal(err.code, 4);
  }
  client.put(id, "local.txt", bytesOf("local"));
  const page = client.list(id, "");
  assert.deepEqual(
    page.items.map((i) => i.path),
    ["local.txt"],
    "the listing must not throw or fabricate remote rows without a transport",
  );
  client.free();
});

test("attach_transport rejects a provider that is not configured", () => {
  const client = new KdClient();
  let code = 0;
  try {
    client.attach_transport("no-such-provider", memoryTransport());
  } catch (err) {
    code = err.code;
  }
  assert.equal(code, 3, "an unknown provider is a typed not-found");
  client.free();
});
