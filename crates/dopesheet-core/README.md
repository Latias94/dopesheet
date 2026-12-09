# dopesheet-core

Zero-allocation, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` headless nonlinear timeline sequencer, dope sheet, and F-Curve curve-editor kernel.

## Feature Profiles

| Profile | Cargo Flags | Included Modules |
|---|---|---|
| Slim game runtime | `--no-default-features --features eval` | `time`, `id`, `model`, `curve`, `eval` |
| Full authoring core (default) | `--features edit` | Adds `time::ruler`, `model::envelope`, `nle`, `transaction`, `interaction`, `view` |
| Persistence | `--features serde` | Exact validated DTO serialization/deserialization |

Both `eval` and `edit` profiles build cleanly for `wasm32-unknown-unknown` with MSRV Rust `1.88`.

See the [workspace README](https://github.com/Latias94/dopesheet) for architecture diagrams, quick-start examples, and benchmarks.
