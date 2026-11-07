"""Linux x64 Python sample: the shared runner over the Python binding.

    python3 test/e2e/sample_stub.py --json       (copy dav_url / control_url)
    export KYLINDRIVER_E2E_STUB=<dav_url>
    python3 main.py --self-test --report build/reports/report-linux-x64-python.json
"""

from __future__ import annotations

import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "samples" / "e2e" / "python"))

from kylindriver_e2e import main  # noqa: E402

if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
