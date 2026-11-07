# test/case_lists/

Shared, language-agnostic golden cases. Every wrapper runs `core.json` against
an empty provider root and must return byte-identical values, equal hashes, and
the same list ordering (tech_design.md §3.11, TASK-407/TASK-505).

## Format

Schema 2 adds the behavioural cases on top of the op cases (schema 1 documents
remain readable by `test/runners/case_list.py`):

```json
{
  "schema": 2,
  "cases": [
    {
      "id": "XLANG-PUT-1",
      "op": "put",
      "path": "notes/hello.txt",
      "payload_utf8": "hello KylinDriver\n",
      "size": 18,
      "sha256": "…"
    }
  ],
  "e2e": {
    "version": 1,
    "local_only": ["XE-01", "XE-06"],
    "cases": [
      { "id": "XE-06", "title": "PUT/GET ASCII", "steps": "…", "refs": ["XLANG-PUT-1"] }
    ]
  }
}
```

`e2e.cases` is the cross-language behavioural corpus (`XE-01` … `XE-20`, fixed
ids and order). `refs` point at op cases, which stay the single source of truth
for payloads, hashes and list ordering. `e2e.local_only` lists the cases a
WASM host can run; the report diff uses it for the `XL-03`/`XL-04` subset modes.

| Field | Meaning |
|-------|---------|
| `id` | Unique case name; quote it in failure output |
| `op` | `put`, `get`, `list`, or `delete` |
| `path` | Logical path (`""` means the provider root for `list`) |
| `payload_utf8` / `payload_base64` | Exactly one, for `put` |
| `size` | Expected payload byte length |
| `sha256` | Expected content hash for `put` / `get` |
| `expected_paths` | Exact ordered path list for `list` |
| `expect_error` | A `KD_E_*` code; the op must fail with it |

Cases run in file order. A runner must stop on the first mismatch and report the
case `id`. `python scripts/build.py test` validates the corpus itself (schema,
hashes, unique ids, error-code parity with the generated header and the Python
binding), then executes it through the raw C ABI (`test/core`) and compares the
Python binding against those observations (`test/wrappers`). Each binding's
conformance status is tracked in `test/wrappers/wrappers.json`.
