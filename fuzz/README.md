# Dopesheet Fuzzing Targets (`cargo-fuzz` / libFuzzer)

Standalone fuzzing package (excluded from the main Cargo workspace so `libfuzzer-sys` never enters regular builds).

## Targets

| Target | Surface Under Test | Invariants Checked |
|---|---|---|
| `dsbin_decode` | `dopesheet::binary::{inspect_header, decode_doc_with_limits, encode_doc}` | Zero panics/OOM under `DecodeLimits`; valid inputs re-encode & re-decode cleanly |
| `gltf_import` | `dopesheet::gltf::{import_gltf_json_with_resolver, export_gltf_json}` | Zero panics/OOM on untrusted JSON, base64, sparse/strided accessors under `GltfImportLimits` |
| `otio_import` | `dopesheet::otio::{import_otio_json, import_otio_bundle, export_otio_*}` | Zero panics on untrusted OTIO schemas, `Stack.1` nesting cycles, and time warps |
| `curve_simplify` | `dopesheet::curve::simplify_curve_bezier` | Monotonic ticks, pinned-key survival, jump preservation, and `max_error` accuracy |
| `nle_ops` | `dopesheet::nle::{plan_trim, plan_slip, plan_roll, plan_split, plan_ripple}` | Feasibility/plan consistency, atomic `EditDelta` application, Undo/Redo preservation |

## Running Locally (Linux / macOS / WSL with nightly)

```sh
cargo +nightly fuzz run dsbin_decode -- -max_total_time=60
cargo +nightly fuzz run gltf_import -- -max_total_time=60
cargo +nightly fuzz run otio_import -- -max_total_time=60
cargo +nightly fuzz run curve_simplify -- -max_total_time=60
cargo +nightly fuzz run nle_ops -- -max_total_time=60
```
