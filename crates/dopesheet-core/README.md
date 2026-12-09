# dopesheet-core

Zero-allocation, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` headless nonlinear timeline sequencer, dope sheet, and F-Curve evaluation & authoring kernel.

## Feature Profiles

| Profile | Cargo Flags | Included Capabilities |
|---|---|---|
| Slim game runtime | `--no-default-features --features eval` | `time`, `id`, `model`, `curve`, `eval` (compiled batches, modifiers, loops, sub-sequences, `CubicHermite` rotations) |
| Slim runtime + binary | `--no-default-features --features eval,binary` | Adds zero-dep CRC-32 `.dsbin` v1 archive encoder/decoder with `DecodeLimits` |
| Full authoring core (default) | `--features edit` | Adds `time::ruler`, `curve::process`, `model::envelope` (M4 pyramid), `nle`, `transaction`, `interaction`, `view` |
| JSON / Serde DTOs | `--features serde` | Exact validated serde serialization & deserialization with sparse generation high-water marks |

All runtime and authoring profiles build cleanly for `wasm32-unknown-unknown` with MSRV Rust `1.88`.

See the [repository README](https://github.com/Latias94/dopesheet) for architecture overview, examples, and benchmark/stress reports.
