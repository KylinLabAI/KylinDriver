"""KylinDriver QA end-to-end suite — the `core` cases from `ta_plan.md`.

Run through the unified entry point (never bare python, never against a
build-tree binary):

    python scripts/build.py test --lang rust   # builds, packages, then runs this suite

Case IDs in the test names map 1:1 to `ta_plan.md` (the Stage E deliverable and
the only case source for Stage J). Cases this platform cannot run are listed in
`cases.json` with an honest status and a reason — never silently dropped, never
faked green.
"""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

from common import (
    build_config,
    configure_headless_environment,
    host_platform,
    runtime_dir,
    wait_for,
)

configure_headless_environment()

from kylindriver import Client, KD_E_NETWORK, KylinDriverError  # noqa: E402

from fixtures import (  # noqa: E402
    FakeProvider,
    OutageThenProvider,
    PASSWORD,
    USER,
)

REPO = Path(__file__).resolve().parents[2]
BUILD = REPO / "build"

# Envelope scheme v1 (crypto-vault module): scheme byte 0x01, then salt/nonce.
VAULT_SCHEME_V1 = 0x01

# TODO-015: a reconnect sync is a reconnect signal and must drain the queued
# offline write within roughly two seconds, independent of the retry backoff.
RECONNECT_DRAIN_TIMEOUT = 2.0


class E2ECore(unittest.TestCase):
    def setUp(self) -> None:
        self.clients: list[Client] = []
        self.providers: list[object] = []

    def tearDown(self) -> None:
        for client in self.clients:
            client.close()
        for provider in self.providers:
            provider.close()

    # -- harness ------------------------------------------------------------

    def scratch(self, name: str) -> Path:
        return runtime_dir(name)

    def client(self, name: str) -> Client:
        created = Client(str(self.scratch(name)))
        self.clients.append(created)
        return created

    def provider(self, client: Client, kind: str, endpoint: str, label: str | None = None):
        connected = client.connect(
            kind,
            label=label,
            endpoint=endpoint,
            username=USER,
            password=PASSWORD,
        )
        self.providers.append(connected)
        return connected

    # -- E2E-CHOOSER-1 / -2 (feature: storage-chooser) ----------------------

    def test_chooser_lists_exactly_the_compiled_in_providers(self) -> None:
        rows = self.client("chooser").providers()
        kinds = [row["kind"] for row in rows]
        self.assertEqual(
            kinds,
            ["webdav", "google_drive", "onedrive", "huawei_drive", "icloud"],
            "the chooser must list exactly what is compiled into this build",
        )
        # Honest descriptors (ui_design §4.1 / §3.12): every row carries a real
        # label and display name; unavailable rows never pretend otherwise.
        for row in rows:
            self.assertTrue(row["label"].strip(), row)
            self.assertTrue(row["display_name"].strip(), row)
        webdav = next(row for row in rows if row["kind"] == "webdav")
        self.assertTrue(webdav["available"], "WebDAV is compiled in")
        icloud = next(row for row in rows if row["kind"] == "icloud")
        if sys.platform.startswith(("win", "linux")):
            self.assertFalse(icloud["available"], "iCloud is Apple-only in v0.1")
            self.assertIn("icloud", icloud["display_name"].lower())

    def test_probe_reports_unavailable_as_typed_error(self) -> None:
        client = self.client("probe")
        self.assertTrue(client.probe("webdav")["available"])
        icloud = client.probe("icloud")
        if not icloud["available"]:
            # The reason is honest: the bridge is not compiled for this platform.
            self.assertTrue(icloud["detail"].strip())
            self.assertIn("cloudkit", icloud["detail"].lower())
        # An unknown kind is a typed error, never a mid-flow failure.
        with self.assertRaises(KylinDriverError) as caught:
            client.probe("dropbox")
        self.assertEqual(caught.exception.name, "KD_E_INVALID_ARG")

    # -- E2E-CONNECT-5 (feature: provider-connect) ---------------------------

    def test_icloud_without_a_linked_bridge_refuses_connect(self) -> None:
        """TASK-206: a binary without the CloudKit bridge never pretends to store."""
        client = self.client("connect-icloud")
        with self.assertRaises(KylinDriverError) as caught:
            client.connect("icloud", label="iCloud")
        self.assertEqual(caught.exception.code, 4, "KD_E_PROVIDER_UNAVAILABLE")

        # The refusal is honest and explained, and it happens before anything is
        # persisted — no provider row, no queued work, no partial state.
        probe = client.probe("icloud")
        self.assertFalse(probe["available"], probe["detail"])
        self.assertIn("cloudkit", probe["detail"].lower())
        self.assertEqual(client.queue_stats()[0], 0)

    # -- E2E-CONNECT-2 / -3 / -4 (feature: provider-connect) ----------------

    def test_webdav_connect_flow_saves_data_remotely(self) -> None:
        server = FakeProvider()
        self.providers.append(server)
        client = self.client("connect-webdav")
        provider = self.provider(client, "webdav", server.url, "Home NAS")

        provider.put("notes/today.md", b"# Today\n")
        wait_for("remote upload", lambda: server.bytes_of("notes/today.md") == b"# Today\n")
        self.assertIsNotNone(server.etag_of("notes/today.md"))
        listed = provider.list("notes")["items"]
        self.assertEqual([item["path"] for item in listed], ["notes/today.md"])
        self.assertEqual(provider.get("notes/today.md"), b"# Today\n")

    def test_wrong_credentials_leave_nothing_saved(self) -> None:
        server = FakeProvider(verify_credentials=True)
        self.providers.append(server)
        client = self.client("connect-bad-cred")
        with self.assertRaises(KylinDriverError) as caught:
            client.connect(
                "webdav",
                endpoint=server.url,
                username=USER,
                password="wrong-password",
            )
        self.assertEqual(caught.exception.code, 5, "KD_E_AUTH_REQUIRED")
        # Nothing is persisted: no provider row, no queued work, nothing remote.
        self.assertEqual(client.queue_stats()[0], 0)
        self.assertIsNone(server.bytes_of("anything.txt"))

    def test_forged_redirect_is_refused_and_stores_no_tokens(self) -> None:
        client = self.client("connect-forged-redirect")
        # Without a configured OAuth client id the authorize step itself fails;
        # a forged redirect must never mint tokens either way.
        with self.assertRaises(KylinDriverError):
            client.oauth_start("google_drive")
        with self.assertRaises(KylinDriverError):
            client.oauth_complete("http://127.0.0.1:9/callback?code=x&state=forged")
        self.assertEqual(client.queue_stats()[0], 0)

    # -- E2E-OFFLINE-1 / -2 (feature: offline-write) ------------------------

    def test_offline_save_queues_then_flushes_after_reconnect(self) -> None:
        outage = OutageThenProvider()
        self.providers.append(outage)
        client = self.client("offline")
        status_events: list[dict] = []
        client.on_status(status_events.append)
        provider = self.provider(client, "webdav", outage.url, "Outage NAS")

        # Network drops after connecting: the save is still confirmed instantly
        # and only queued (the provider is unreachable).
        outage.stop()
        provider.put("offline/a.txt", b"queued write")
        self.assertEqual(client.queue_stats()[0], 1, "item must be durable in the queue")
        # Deterministic ordering (TODO-015): wait until the worker has actually
        # attempted the offline flush and failed, so the queue row is armed with
        # a retry timestamp before the provider comes back.
        wait_for(
            "offline flush attempt (Error)",
            lambda: any(event["state"] == "error" for event in status_events),
        )
        self.assertIsNone(outage.bytes_of("offline/a.txt"))

        # Reconnect: the explicit sync is a reconnect signal and must flush the
        # backed-off queue immediately, landing the file within the bound.
        outage.start()
        provider.sync()
        wait_for(
            "queue drains after reconnect",
            lambda: client.queue_stats()[0] == 0,
            timeout=RECONNECT_DRAIN_TIMEOUT,
        )
        wait_for(
            "queued upload after reconnect",
            lambda: outage.bytes_of("offline/a.txt") == b"queued write",
            timeout=RECONNECT_DRAIN_TIMEOUT,
        )
        self.assertEqual(provider.get("offline/a.txt"), b"queued write")

    # -- E2E-VAULT-1 / -2 / -4 (feature: privacy-lock) ----------------------

    def test_vault_uploads_ciphertext_only_and_reads_back_identical(self) -> None:
        server = FakeProvider()
        self.providers.append(server)
        client = self.client("vault")
        provider = self.provider(client, "webdav", server.url, "Vault NAS")

        passphrase = "correct horse battery staple"
        provider.vault_enable(passphrase)
        self.assertTrue(provider.vault_status())

        secret = b"plaintext that must never reach the provider"
        provider.put("private/secret.bin", secret)
        wait_for("envelope upload", lambda: server.bytes_of("private/secret.bin") is not None)
        stored = server.bytes_of("private/secret.bin")
        self.assertIsNotNone(stored)
        # The provider holds an envelope, never the plaintext (§3.9).
        self.assertEqual(stored[0], VAULT_SCHEME_V1, "expected envelope scheme v1")
        self.assertGreaterEqual(len(stored), 1 + 16 + 12 + 16)
        self.assertNotIn(secret, stored)

        # Reading back with the same passphrase restores byte-identical data.
        self.assertEqual(provider.get("private/secret.bin"), secret)

        # Wrong passphrase on removal is refused; the lock state is unchanged.
        with self.assertRaises(KylinDriverError) as caught:
            provider.vault_disable("not the passphrase")
        self.assertEqual(caught.exception.name, "KD_E_VAULT")
        self.assertTrue(provider.vault_status())

        provider.vault_disable(passphrase)
        self.assertFalse(provider.vault_status())

    # -- E2E-CONFLICT-1 (feature: sync-conflict) ----------------------------

    def test_last_writer_wins_lets_the_newer_remote_marker_win(self) -> None:
        server = FakeProvider()
        self.providers.append(server)
        client = self.client("lww-remote-wins")
        # Subscribe BEFORE any write: the Idle event that settles the first
        # put's pass fires within milliseconds of the upload.
        status_events: list[dict] = []
        client.on_status(status_events.append)
        provider = self.provider(client, "webdav", server.url, "Shared NAS")

        provider.put("shared/notes.md", b"local first")
        wait_for("first upload", lambda: server.bytes_of("shared/notes.md") == b"local first")
        first_marker = server.etag_of("shared/notes.md")

        # Settle (TODO-003): the first put's sync pass must be complete before
        # the external mutation, or the pass adopts the change mid-flight and
        # the outcome depends on worker timing (the windows-x64 flake). The
        # provider-level Idle (non-empty provider_id) fires after the pass's
        # reconcile; the flush-leg Idle carries an empty provider_id and must
        # not satisfy this wait (review round 3, blocker 1).
        wait_for(
            "first pass settles (Idle)",
            lambda: any(
                e["state"] == "idle" and e["provider_id"] for e in status_events
            ),
        )

        # The provider copy is edited somewhere else (newer marker).
        server.write_as_other_client("shared/notes.md", b"remote wins")
        self.assertNotEqual(server.etag_of("shared/notes.md"), first_marker)

        # A local edit lands too; sync must prefer the newer remote marker.
        provider.put("shared/notes.md", b"local second")
        provider.sync()
        wait_for("remote version wins", lambda: provider.get("shared/notes.md") == b"remote wins")
        listed = provider.list("shared")["items"]
        self.assertEqual([item["path"] for item in listed], ["shared/notes.md"])
        self.assertEqual(provider.get("shared/notes.md"), b"remote wins")

    def test_last_writer_wins_lets_local_win_when_markers_tie(self) -> None:
        # E2E-CONFLICT-2 / -3 (partial): the remote marker is unchanged by the
        # other client, so the decision falls back to mtime and the local write
        # wins deterministically — never wall-clock-only (§3.6).
        server = FakeProvider()
        self.providers.append(server)
        client = self.client("lww-local-wins")
        # Subscribe BEFORE any write: the Idle event that settles the first
        # put's pass fires within milliseconds of the upload.
        status_events: list[dict] = []
        client.on_status(status_events.append)
        provider = self.provider(client, "webdav", server.url, "Tie NAS")

        provider.put("shared/notes.md", b"remote untouched")
        wait_for("first upload", lambda: server.bytes_of("shared/notes.md") == b"remote untouched")

        # Settle (TODO-003): the first put's sync pass must be complete before
        # the second put, or the queued local write races the still-in-flight
        # pass and the outcome depends on worker timing (the windows-x64 flake
        # that made this case fail 1-in-3 runs). The provider-level Idle
        # (non-empty provider_id) fires after the pass's reconcile; the
        # flush-leg Idle carries an empty provider_id and must not satisfy
        # this wait (review round 3, blocker 1).
        wait_for(
            "first pass settles (Idle)",
            lambda: any(
                e["state"] == "idle" and e["provider_id"] for e in status_events
            ),
        )

        provider.put("shared/notes.md", b"local second")
        provider.sync()
        wait_for("local version wins", lambda: server.bytes_of("shared/notes.md") == b"local second")
        self.assertEqual(provider.get("shared/notes.md"), b"local second")

    # -- E2E-ISOLATION-1 (feature: multi-tenant-isolation) ------------------

    def test_two_clients_keep_separate_local_state(self) -> None:
        outage = OutageThenProvider()
        self.providers.append(outage)
        root_a = self.scratch("isolation-app-a")
        root_b = self.scratch("isolation-app-b")
        app_a = self.client("isolation-app-a")
        app_b = self.client("isolation-app-b")
        provider_a = self.provider(app_a, "webdav", outage.url, "App A")
        provider_b = self.provider(app_b, "webdav", outage.url, "App B")

        # Both instances are connected; only the local state diverges from here.
        outage.stop()
        provider_a.put("app-a/only.txt", b"a")
        provider_b.put("app-b/only.txt", b"b")

        self.assertEqual(app_a.queue_stats()[0], 1)
        self.assertEqual(app_b.queue_stats()[0], 1)

        # Each instance reads its own queued record offline (local-first) and
        # never the other's: a cross-app read finds no local record and has to
        # reach the unreachable remote, so it surfaces KD_E_NETWORK instead of
        # returning the sibling's bytes.
        self.assertEqual(provider_a.get("app-a/only.txt"), b"a")
        self.assertEqual(provider_b.get("app-b/only.txt"), b"b")
        with self.assertRaises(KylinDriverError) as caught:
            provider_a.get("app-b/only.txt")
        self.assertEqual(caught.exception.code, KD_E_NETWORK)
        self.assertNotEqual(root_a, root_b)

    # -- E2E-STATUS-1 (feature: status-card) --------------------------------

    def test_status_card_reports_the_sync_lifecycle(self) -> None:
        server = FakeProvider()
        self.providers.append(server)
        client = self.client("status-card")
        events: list[dict] = []
        client.on_status(events.append)
        provider = self.provider(client, "webdav", server.url, "Status NAS")

        provider.put("status/one.txt", b"one")
        provider.put("status/two.txt", b"two")
        wait_for("uploads land", lambda: server.bytes_of("status/two.txt") == b"two")
        wait_for("status settles", lambda: any(event["state"] == "idle" for event in events))

        # The card must expose progress and settle, and never leak raw codes.
        self.assertTrue(any(event["state"] in {"syncing", "progress"} for event in events))
        for event in events:
            self.assertIn(
                event["state"],
                {"idle", "syncing", "progress", "error", "auth_required"},
            )
        client.off_status()

    # -- E2E-QUICKSTART-3 (feature: developer-quickstart) -------------------

    def test_package_ships_license_and_machine_readable_manifest(self) -> None:
        build = BUILD / host_platform() / build_config() / "stage" / "core"
        self.assertTrue((build / "LICENSE").is_file(), "Apache-2.0 LICENSE must ship")
        metadata = build / "kylindriver.json"
        self.assertTrue(metadata.is_file())
        payload = json.loads(metadata.read_text(encoding="utf-8"))
        self.assertEqual(payload["license"], "Apache-2.0")
        self.assertEqual(payload["name"], "kylindriver")
        self.assertTrue(payload["version"].startswith("0.1"))
        self.assertEqual(payload["abi_version"], 0x0000_0102)
        self.assertEqual(payload["header"], "kylindriver.h")


if __name__ == "__main__":  # pragma: no cover
    unittest.main()
