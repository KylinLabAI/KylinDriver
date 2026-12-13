"""Unit tests for the declared `github-release` publish channel.

The channel is official-only and routes to the EXTERNAL SDK release repo (SDK route C).
These tests pin the three things a regression would silently break: the repo resolution
(script default vs `GITHUB_APP_REPO` override), the refusal to attach nothing, and the
"no gh invocation" contract of the dry-run path.
"""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts"))

import build  # noqa: E402


class GithubReleaseChannelTest(unittest.TestCase):
    def setUp(self):
        self._dry = build.DRY_RUN
        self._env = build.os.environ.get("GITHUB_APP_REPO")
        build.DRY_RUN = True
        build.os.environ.pop("GITHUB_APP_REPO", None)

    def tearDown(self):
        build.DRY_RUN = self._dry
        if self._env is None:
            build.os.environ.pop("GITHUB_APP_REPO", None)
        else:
            build.os.environ["GITHUB_APP_REPO"] = self._env

    def test_default_repo_is_the_external_sdk_repo(self):
        self.assertEqual(build.github_release_repo(), "KylinLabAI/KylinDriver-SDK")
        # Route C: the release lives in the `-SDK` release repo, never the source repo.
        self.assertTrue(build.DEFAULT_GITHUB_RELEASE_REPO.endswith("-SDK"))
        self.assertEqual(build.DEFAULT_GITHUB_RELEASE_REPO.split("/")[0], "KylinLabAI")

    def test_env_override_wins_and_is_stripped(self):
        build.os.environ["GITHUB_APP_REPO"] = "  KylinLabAI/Other-SDK  "
        self.assertEqual(build.github_release_repo(), "KylinLabAI/Other-SDK")

    def test_dry_run_never_invokes_gh(self):
        with tempfile.TemporaryDirectory() as tmp:
            asset = Path(tmp) / "kylindriver-v0.1.0-darwin-arm64.tar.gz"
            asset.write_bytes(b"bytes")
            calls = []

            def fake_run(cmd, cwd=None, check=True, env=None, display=None):
                calls.append(list(cmd))
                return 0

            original = build.run
            build.run = fake_run
            try:
                build.publish_github_release("v0.1.0", [asset], "notes", "unit test")
            finally:
                build.run = original
            self.assertEqual(calls, [], "the dry-run path must not shell out to gh")

    def test_no_staged_asset_is_fatal(self):
        # fail() exits non-zero: a green publish that attached nothing must be impossible.
        with self.assertRaises(SystemExit):
            build.publish_github_release("v0.1.0", [Path("/nonexistent/x.tar.gz")], "", "")


if __name__ == "__main__":
    unittest.main()
