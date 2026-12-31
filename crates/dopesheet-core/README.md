# dopesheet-core

Zero-allocation, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` headless nonlinear timeline sequencer, dope sheet, and F-Curve evaluation & authoring kernel.

## Feature Profiles

| Profile | Cargo Flags | Included Capabilities |
|---|---|---|
| Slim game runtime | `--no-default-features --features eval` | `time`, `id`, `model`, `curve`, `eval` (compiled batches, modifiers, loops, sub-sequences, `CubicHermite` rotations) |
| Slim runtime + binary | `--no-default-features --features eval,binary` | Adds zero-dep CRC-32 `.dsbin` v2 archive encoder/decoder with v1 decoding with `DecodeLimits` |
| Authoring core | `--no-default-features --features edit` | Adds rulers, curve processing, M4 envelopes, transactions, interaction, and view projection including clips and crossfades |
| Full authoring core (default) | `--features nle` | Adds clip planning, drag gestures, and live reflow. Archive contents are independent of this feature. |
| JSON / Serde DTOs | `--features serde` | Exact validated serde serialization & deserialization with sparse generation high-water marks |

All runtime and authoring profiles build cleanly for `wasm32-unknown-unknown` with MSRV Rust `1.88`.

Key `v0.6.0` primitives include `InteractionSnapshot` static-vs-interactive layering (`0 B` hover/selection without touching `static_content` or `storage`), 48 B `VisibleCurveSegment` with 16-bit `SegmentEndpoints` + 8-bit `SegmentOriginFlags`, 16 B `VisibleM4Span` direct column envelopes (`DenseCurveOutput::Envelope`), 3-tier Y-axis viewport culling, skinless `TimeRangeBar` / `ValueRangeBar`, opaque sparse `TimelineUndoRecord`, monotonic `TransportRevisions` / `SeekCause`, and `CurveProcessingWorkspace` (`0 B` `_into` curve filters).

See the [Host Integration Best Practices Guide](https://github.com/Latias94/dopesheet/blob/main/docs/HOST_INTEGRATION.md) and [repository README](https://github.com/Latias94/dopesheet) for architecture overview, recipes, and benchmark reports.
