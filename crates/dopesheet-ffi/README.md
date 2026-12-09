# Dopesheet C99 ABI

`dopesheet-ffi` exposes timeline documents, `.dsbin` archives, and scalar and quaternion evaluation to native hosts. The ABI is declared in [`include/dopesheet.h`](include/dopesheet.h). Compare `ds_abi_version()` with `DS_ABI_VERSION` before using the loaded library.

## Build and link

```sh
cargo build -p dopesheet-ffi
```

The build produces dynamic and static libraries for the Rust target. Use a C compiler and header layout compatible with that target. Link the shared library's import library on Windows and make the DLL available to the loader. C99 `double` must match Rust `f64` on the target.

## Document and evaluation lifetime

Create a document with `ds_doc_new`, or load it with `ds_doc_decode_dsbin`. Pass `NULL` for the decoder defaults or populate every field of `DsDecodeLimits` for a custom budget. The encoded archive returned by `ds_doc_encode_dsbin` has its own lifetime. Release it with `ds_bytes_free` using the original pointer and byte length.

Mutating a document invalidates its compiled batches. Compile a new batch for the current document publication and give each concurrently evaluating thread its own batch or synchronize access to the shared batch. Curve output slots contain one double each. Quaternion slots contain four doubles in x, y, z, w order. Batch inputs and outputs can use separate ranges or the same writable buffer. Read or copy `ds_last_error()` before calling another function in the ABI.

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
