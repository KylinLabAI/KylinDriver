"""Producer to consumer round-trip for the additive-only manifest contract.

A published manifest entry is a public API: readers tolerate unknown fields and
never rename or delete depended-upon fields
(``kylin-sdk-architecture.md`` section 7.3). ``filename`` / ``platform`` /
``sha256`` must survive the round-trip byte-for-byte, and the
``schema_version`` compatibility guard must refuse an unknown major.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "e2e" / "consumer" / "scripts"))
from canonical import ContractError, canonical_json  # noqa: E402

ENTRY_FIELDS = ("product", "version", "git_tag", "assets")
ASSET_FIELDS = ("filename", "platform", "sha256", "layer")
SUPPORTED_MAJORS = (1,)


def validate_entry(entry: dict) -> None:
    missing = [key for key in ENTRY_FIELDS if key not in entry]
    if missing:
        raise ContractError("manifest entry is missing %s" % missing)
    schema = entry.get("schema_version")
    if schema is not None:
        try:
            major = int(str(schema).split(".")[0])
        except ValueError:
            raise ContractError("unreadable schema_version %r" % schema)
        if major not in SUPPORTED_MAJORS:
            raise ContractError("incompatible manifest schema major %d" % major)
    if not isinstance(entry["assets"], list) or not entry["assets"]:
        raise ContractError("manifest entry assets must be a non-empty array")
    for asset in entry["assets"]:
        missing_asset = [key for key in ASSET_FIELDS if key not in asset]
        if missing_asset:
            raise ContractError("manifest asset is missing %s" % missing_asset)


def producer_write(entry: dict) -> bytes:
    """Serialise one published entry the way the producer emits it."""
    validate_entry(entry)
    return canonical_json(entry).encode("utf-8")


def consumer_read(raw: bytes) -> dict:
    """Read a published entry back; unknown fields are preserved, not dropped."""
    entry = json.loads(raw.decode("utf-8"))
    validate_entry(entry)
    return entry


def consumer_lock(entry: dict) -> dict:
    """Derive committed evidence from a published entry (additive-only)."""
    validate_entry(entry)
    lock = dict(entry)
    lock.pop("assets", None)
    lock.setdefault("schema", 1)
    lock["kind"] = "published-asset-evidence"
    lock["source"] = "KylinArtifacts/manifest.json"
    # Unknown asset fields survive too; only the fields we own are normalised.
    lock["assets"] = [dict(asset) for asset in entry["assets"]]
    return lock


def round_trip(entry: dict) -> dict:
    return consumer_lock(consumer_read(producer_write(entry)))
