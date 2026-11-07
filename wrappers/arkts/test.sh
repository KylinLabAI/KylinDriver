#!/bin/sh
# Manual convenience entry point for the ArkTS suites; delegates to `test/run.sh`.
# `scripts/build.py test --lang arkts` invokes `node --test` directly.

set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)

exec sh "$ROOT/test/run.sh"
