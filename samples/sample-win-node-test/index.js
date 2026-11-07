// Windows x64 Node sample: the shared runner over the Node binding.
//
//   python test/e2e/sample_stub.py --json        (keep running; copy dav_url)
//   set KYLINDRIVER_E2E_STUB=<dav_url>
//   node index.js --self-test --report build/reports/report-windows-x64-node.json
'use strict';

require('../../e2e/node/runner.js');
