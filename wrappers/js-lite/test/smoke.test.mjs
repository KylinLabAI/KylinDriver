// Node smoke test for the js-lite WASM wrapper. It is a REAL runtime proof:
// it loads the wasm-bindgen output under `pkg/` and exercises the in-memory core.
//
// Run:  npm test   (after `npm run build` has produced pkg/)
//
// It asserts three things a fake test could not:
//   1. the local-first pipeline (put → get → list) returns exact bytes;
//   2. the honest capability boundary — a not-cached read and a sync pass report
//      KD_E_PROVIDER_UNAVAILABLE (code 4) rather than silently pretending to work;
//   3. the §4.1 / §4.6 UI copy is byte-identical to the other wrappers.

import { test } from "node:test";
import assert from "node:assert/strict";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import {
  CHOOSER_HEADLINE,
  CHOOSER_INTRO,
  CONTINUE_LABEL,
  CURRENT_BADGE,
  providerDescriptor,
  providerTitle,
  renderChooser,
  canContinue,
} from "../ui/chooser.js";
import {
  Code,
  StatusKind,
  UI,
  lockGlyph,
  plainStatusDetail,
  statusCardText,
  statusDetailLines,
  uiStatusFor,
} from "../ui/status-card.js";

// wasm-bindgen output lives under the repo build root, not next to the sources;
// `scripts/build.py test` passes KYLINDRIVER_WASM_DIR, while a bare `npm test`
// after `npm run build` falls back to the local `pkg/`.
const wasmDir =
  process.env.KYLINDRIVER_WASM_DIR || path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "pkg");
const { default: binding } = await import(
  pathToFileURL(path.join(wasmDir, "kylindriver_js_lite.js")).href
);

const { KdClient } = binding;

const bytesOf = (s) => new TextEncoder().encode(s);
const strOf = (u8) => new TextDecoder().decode(u8);

test("local-first put/get/list round-trips exact bytes", () => {
  const client = new KdClient();
  const id = client.connect_webdav("https://nas.example/dav", "kim", "pw", "My NAS");
  assert.equal(typeof id, "string");
  assert.ok(id.length > 0);

  const payload = "hello kylin — ünïcode ✓";
  client.put(id, "notes/a.txt", bytesOf(payload));
  const got = client.get(id, "notes/a.txt");
  assert.ok(got instanceof Uint8Array);
  assert.equal(strOf(got), payload); // exact round trip, not a stub

  const page = client.list(id, "");
  assert.equal(page.items.length, 1);
  assert.equal(page.items[0].path, "notes/a.txt");
  assert.equal(page.items[0].local, true);
  client.free();
});

test("a not-cached read reports the typed-unavailable boundary (code 4)", () => {
  const client = new KdClient();
  const id = client.connect_webdav("https://nas.example/dav", "kim", "pw");
  let code = 0;
  try {
    client.get(id, "never-put.txt"); // no local blob, no remote transport
  } catch (err) {
    code = err.code;
  }
  assert.equal(
    code,
    Code.ProviderUnavailable,
    "remote reads must fail typed, not hang or fabricate bytes",
  );
  client.free();
});

test("sync flushes against the unavailable connector and posts a problem card", () => {
  const client = new KdClient();
  const id = client.connect_webdav("https://nas.example/dav", "kim", "pw");
  client.put(id, "pending.txt", bytesOf("queued"));

  // The queue holds the local write until a transport exists (step 2).
  assert.ok(client.queue_stats().pending >= 1);

  // A sync pass must reach the server; with no transport it surfaces the typed
  // boundary as a throw (code 4) AND leaves a terminal problem event on the hub.
  assert.throws(
    () => client.sync(id, false),
    (err) => err.code === Code.ProviderUnavailable,
    "a remote sync must fail typed, not report silent success",
  );
  const event = client.last_status();
  assert.ok(event, "a sync pass must always end with a terminal status event");
  assert.equal(event.errorCode, Code.ProviderUnavailable);
  assert.equal(uiStatusFor(event), UI.Problem);
  const card = statusCardText({ status: uiStatusFor(event), detail: "" });
  assert.equal(card.headline, "Problem syncing");
  client.free();
});

test("a sync on an empty queue still reports the boundary, never idle success", () => {
  const client = new KdClient();
  const id = client.connect_webdav("https://nas.example/dav", "kim", "pw");
  // Nothing queued: the pass still tries to reach the server and must not fake an
  // "all caught up" Idle when it never actually talked to the provider.
  assert.equal(client.queue_stats().pending, 0);
  assert.throws(
    () => client.sync(id, false),
    (err) => err.code === Code.ProviderUnavailable,
  );
  const event = client.last_status();
  assert.equal(event.errorCode, Code.ProviderUnavailable);
  assert.equal(uiStatusFor(event), UI.Problem);
  client.free();
});

test("a status callback that re-enters sync cannot trap the wasm instance", () => {
  const client = new KdClient();
  const id = client.connect_webdav("https://nas.example/dav", "kim", "pw");
  let innerThrew = false;
  let innerCode = 0;
  let depth = 0;
  let maxDepth = 0;
  // The callback fires from inside the outer sync's emit, on the same thread, for
  // EVERY event (flush window and the lock-free remote pass). Each re-entrant sync
  // must be rejected by the whole-pass guard, not recurse into a wasm stack overflow.
  client.subscribe_status(() => {
    depth += 1;
    maxDepth = Math.max(maxDepth, depth);
    try {
      client.sync(id, false);
    } catch (err) {
      innerThrew = true;
      innerCode = err.code;
    } finally {
      depth -= 1;
    }
  });
  client.put(id, "reentrant.txt", bytesOf("x"));
  // The outer pass throws the code-4 boundary too; guard it — the point is that the
  // instance is still alive afterward, not that the remote sync succeeds.
  let outerCode = 0;
  try {
    client.sync(id, false); // outer pass; its emits drive the re-entering callback
  } catch (err) {
    outerCode = err.code;
  }
  client.unsubscribe_status();
  // If we got here the instance is alive. A follow-up op must still work.
  assert.equal(strOf(client.get(id, "reentrant.txt")), "x");
  assert.equal(outerCode, Code.ProviderUnavailable, "outer pass reports the boundary");
  assert.ok(innerThrew, "the re-entrant sync must be refused, not silently run");
  assert.equal(innerCode, Code.Internal, "re-entry must be refused typed (code 12), not crash");
  assert.equal(maxDepth, 1, "the guard must reject re-entry, never recurse");
  // Two-sided proof the guard is released: a fresh pass reports the boundary (4),
  // not a stuck in_sync flag (12).
  let afterCode = 0;
  try {
    client.sync(id, false);
  } catch (err) {
    afterCode = err.code;
  }
  assert.equal(afterCode, Code.ProviderUnavailable, "the whole-pass guard must be released");
  client.free();
});

test("the privacy lock seals transparently and rejects a wrong passphrase", () => {
  const client = new KdClient();
  const id = client.connect_webdav("https://nas.example/dav", "kim", "pw");
  client.vault_enable(id, "correct horse");
  assert.equal(client.vault_status(id), true);

  client.put(id, "secret.txt", bytesOf("top secret"));
  assert.equal(strOf(client.get(id, "secret.txt")), "top secret");

  let code = 0;
  try {
    client.vault_disable(id, "wrong");
  } catch (err) {
    code = err.code;
  }
  assert.equal(code, Code.Vault, "a wrong passphrase cannot turn the lock off");
  client.vault_disable(id, "correct horse");
  assert.equal(client.vault_status(id), false);
  client.free();
});

test("§4.1 chooser copy is byte-identical across wrappers", () => {
  assert.equal(CHOOSER_HEADLINE, "Choose where your data is saved");
  assert.equal(
    CHOOSER_INTRO,
    "This app will store its data in the place you pick. You can change it anytime.",
  );
  assert.equal(CONTINUE_LABEL, "Continue");
  assert.equal(CURRENT_BADGE, "currently saving here");
  assert.equal(providerDescriptor("webdav"), "Synology · QNAP · TrueNAS · Jianguoyun · …");
  // §3.12: never imply whole-Drive iCloud access.
  assert.equal(providerDescriptor("icloud"), "No access to the rest of iCloud Drive");
  assert.equal(providerTitle({ kind: "icloud", displayName: "ignored" }), "This app's space in your iCloud");

  const client = new KdClient();
  const panel = renderChooser(client.providers(), "", "webdav");
  assert.equal(panel.headline, "Choose where your data is saved");
  assert.equal(panel.rows.length, 5);
  assert.equal(canContinue(client.providers(), "webdav"), true);
  client.free();
});

test("§4.6 status-card copy and detail lines are byte-identical", () => {
  assert.deepEqual(
    statusCardText({ status: UI.Idle, targetName: "My NAS", pending: 0 }),
    { glyph: "✓", headline: "All caught up", subtitle: "Saved to My NAS" },
  );
  assert.equal(statusCardText({ status: UI.Syncing, pending: 0 }).subtitle, "Checking for changes…");
  assert.equal(statusCardText({ status: UI.Syncing, pending: 1 }).subtitle, "1 item waiting");
  assert.equal(statusCardText({ status: UI.Syncing, pending: 3 }).subtitle, "3 items waiting");
  assert.equal(plainStatusDetail(StatusKind.Error, Code.Network), "Couldn't reach the drive.");
  assert.equal(plainStatusDetail(StatusKind.Error, Code.Vault), "Your privacy passphrase is needed.");
  assert.equal(plainStatusDetail(StatusKind.AuthRequired, Code.OK), "Please sign in again.");
  assert.equal(lockGlyph({ vaultOn: true }), "🔒");
  assert.deepEqual(statusDetailLines({ targetName: "NAS", pending: 2 }), [
    "Target: NAS",
    "Pending: 2",
  ]);
});
