# Dopesheet C99 ABI

`dopesheet-ffi` exposes timeline documents, `.dsbin` archives, and scalar and quaternion evaluation to native hosts. The ABI is declared in [`include/dopesheet.h`](https://github.com/Latias94/dopesheet/blob/main/crates/dopesheet-ffi/include/dopesheet.h); see the [Host Integration Guide](https://github.com/Latias94/dopesheet/blob/main/docs/HOST_INTEGRATION.md) for cross-thread plan + scratch integration patterns. Compare `ds_abi_version()` with `DS_ABI_VERSION` before using the loaded library.

## Build and link

```sh
cargo build -p dopesheet-ffi
```

The build produces dynamic and static libraries for the Rust target. Use a C compiler and header layout compatible with that target. Link the shared library's import library on Windows and make the DLL available to the loader. C99 `double` must match Rust `f64` on the target.

## Document and evaluation lifetime

Create a document with `ds_doc_new`, or load it with `ds_doc_decode_dsbin`. Pass `NULL` for the decoder defaults or populate every field of `DsDecodeLimits` for a custom budget (use `ds_decode_limits_tighten` to intersect dual-layer budgets). Inspect decoded archives with `ds_doc_track_count`, O(N) paginated `ds_doc_tracks`, `ds_doc_track_at`, and `ds_doc_timebase`. The encoded archive returned by `ds_doc_encode_dsbin` has its own lifetime. Release it with `ds_bytes_free` using the original pointer and byte length.

Batches and plans with `DS_EVAL_PLAYBACK` use the same playback policy. They respect ancestor mute and solo, and only effective solos in the request activate solo filtering. Explicit plan flags can override this behavior.

Mutating a document invalidates its compiled batches and plans. For single-threaded batches, compile a `DsCurveBatch` or `DsQuatBatch` and serialize access per handle; for concurrent multi-threaded playback, share immutable `DsCurvePlan` / `DsQuatPlan` / `DsGroupPlan` handles with one exclusive `DsPlaybackScratch` per reader (including Q64.64 `ds_*_plan_evaluate_real`). Curve output slots contain one double each. Quaternion slots contain four doubles in x, y, z, w order. Batch inputs and outputs can use separate ranges or the same writable buffer. Read or copy `ds_last_error()` before calling another function in the ABI.

## Run the C99 smoke test

On Windows with an MSVC Rust target and a matching MinGW GCC, run these commands from the workspace root. Substitute your Cargo target directory if configured.

```powershell
cargo build -p dopesheet-ffi
gcc -std=c99 -Wall -Wextra -Werror -I crates/dopesheet-ffi/include crates/dopesheet-ffi/tests/c99_smoke.c target/debug/dopesheet_ffi.dll.lib -o target/debug/c99_smoke.exe
.\target\debug\c99_smoke.exe
```

On Linux, link the shared library and set the loader path for the test.

```sh
cargo build -p dopesheet-ffi
gcc -std=c99 -Wall -Wextra -Werror -I crates/dopesheet-ffi/include crates/dopesheet-ffi/tests/c99_smoke.c -L target/debug -ldopesheet_ffi -lm -Wl,-rpath,'$ORIGIN' -o target/debug/c99_smoke
./target/debug/c99_smoke
```
