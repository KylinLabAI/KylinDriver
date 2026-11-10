# Case set v1 — C01 to C09

`v1.json` is the single shared baseline every consumer app runs. `abi_major: 1`
is derived from the shipped `kd_version()` encoding (`0x00000100` = ABI 1.0);
the generated header has no ABI-major macro yet, and adding one is a deferred
Part 4 change. Cases are deterministic: no network, no wall clock, no
randomness, no machine-specific state. Local-first `put` / `get` cases use the
in-memory credential store and never contact a provider.

| Case | Public API mapping | What the golden asserts |
|------|--------------------|-------------------------|
| C01 | `kd_client_new` → `kd_version` → `kd_error_message(0)` → `kd_client_free` | non-null handle, `kd_version() == 0x00000100` (ABI 1.0), empty error text. The pinned *artifact* version is asserted separately from `sdk_version` in the environment report. |
| C02 | `kd_put` / `kd_get` with a fixed path and payload | exact byte-for-byte round-trip of `hello KylinDriver\n` — catches an empty/stub wrapper or a wrong core slice. |
| C03 | `kd_put` / `kd_get` with non-ASCII, spaces and a length the wrapper derives | exact UTF-8 string round-trip; catches NUL-termination assumptions and encoding loss. Explicit ABI length parameters are a deferred breaking change. |
| C04 | `kd_put` / `kd_get` with 0, 1, 16 and 64-byte buffers | boundary lengths survive; catches struct padding and buffer truncation. |
| C05 | `kd_put` with an empty path → `kd_error_message(code)` | documented `KD_E_INVALID_ARG` (`1`) plus a non-empty error message, no exception across the ABI, handle still usable. |
| C06 | 100 `create → use → destroy` iterations | no escalating failure, leak or broken `Drop`/`Dispose` bridging. |
| C07 | two independent handles | the current threading restriction. The header does **not** declare handles `Send` today, so the golden is `single-thread-only`; publishing that rule is deferred, and declaring `Send` later requires a new case-set version and re-reviewed goldens. |
| C08 | `--negative-missing-lib` with the native library pointed at a nonexistent path | a hard load error is the expected `ok: true` outcome; any pure-language fallback or silent success is a functional failure. Mobile cells assert `native_loaded: true` in the environment report instead. |
| C09 | one app run against the committed pin | the reported version matches the committed pin exactly — catches a stale machine-level store. The two-pin variant needs two independent consumer checkouts, each with its own declaration and lock; it is a follow-up. |

## Golden and versioning rules

- `golden/v1.json` is the canonical expected results payload. A result row is
  exactly `case_id`, `ok`, `error_code`, `value`; environment metadata is never
  part of the compared bytes.
- Goldens are **fixed literals**, never computed by reimplementing core logic in
  the app or the helper. They must be reviewed against the first real consumer
  app run before being used as release evidence, and must not be regenerated to
  make a failing run pass.
- Adding a case is additive and requires all 11 apps to pass in the same change.
  Changing or deleting a C ABI signature is breaking: bump the ABI major, create
  a new case-set version and review new goldens.
- C05 currently maps to the shipped static `kd_error_message(code)` lookup. The
  `last_error_message()`-style interface and explicit string lengths required by
  `kylin-sdk-architecture.md` section 2.2 are a separate, breaking ABI change.
