# test/core — core conformance

Runs the shared golden corpus (`test/case_lists/core.json`) straight through the
raw C ABI, so the Rust kernel itself is proven to produce the golden bytes,
hashes, list ordering and typed errors. No language binding is imported: the
adapter (`test/runners/abi.py`) mirrors the generated `kylindriver.h`.

## Run it

Always through the unified entry point, against the **packaged** artifact:

```bash
python scripts/build.py test --lang rust
```

`build.py` builds, packages, then runs this suite (and `test/wrappers`) before the
QA end-to-end suite. Runtime scratch goes to `%TEMP%/KylinDriver/conformance/`,
never into the repository.

## Layout

| File | Role |
|------|------|
| `test_core_case_list.py` | the corpus run through the C ABI |
| `../runners/abi.py` | raw ctypes adapter mirroring `kylindriver.h` |
| `../runners/case_list.py` | corpus loader/executor shared with `test/wrappers` |
| `../runners/env.py` | packaged-artifact guard, temp dirs, headless credential store |
