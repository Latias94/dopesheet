# dopesheet-core

Zero-allocation, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` headless nonlinear timeline sequencer, dope sheet, and F-Curve evaluation & authoring kernel.

## Feature Profiles

| Profile | Cargo Flags | Included Capabilities |
|---|---|---|
| Slim game runtime | `--no-default-features --features eval` | `time`, `id`, `model`, `curve`, `eval` (compiled batches, modifiers, loops, sub-sequences, `CubicHermite` rotations, `sample_motion_path_2d`) |
| Slim runtime + binary | `--no-default-features --features eval,binary` | Adds zero-dep CRC-32 `.dsbin` v2 archive encoder/decoder (Tags `1..=7`) with lossless v1/legacy migration and `DecodeLimits` |
| Authoring core | `--no-default-features --features edit` | Adds rulers, curve processing/sculpt/Euler filter, M4 envelopes, transactions, interaction, ghost curves, isolation, and view projection |
| Full authoring core (default) | `--features nle` | Adds 7-tool NLE planning (`Trim`, `Roll`, `Slip`, `Slide`, `Razor`, `RippleDelete`, `InsertGap`), live TimeWarp validation, and `LiveReflow` |
| JSON / Serde DTOs | `--features serde` | Validated serde serialization & deserialization with sparse generation high-water marks and payload metadata |

All runtime and authoring profiles build cleanly for `wasm32-unknown-unknown` with MSRV Rust `1.88`.

## Highlights (`0.7.0`)

- **Curves & keyframes**: Sparse `KeyframeType` side-tables (`KEY_METADATA` bypasses `CurveEnvelopeTree` invalidation), weighted vs. non-weighted `TangentFlags` (`KeyTangent == 40 B`), live `0 B` `CurveSculpt`, exact `plan_euler_filter`, session `GhostCurveBank`, and `Styles`-only `CurveIsolationMode`.
- **Multi-type tracks & NLE**: `ColorRgba` HDR gradient strips, `DiscreteKind` + Undo-able `PayloadMetaTable` state bands, `QuatTrack` Graph Editor (`ComponentsXyzw`, `AngularVelocity`, `±q` badges), `RULER_PINNED` marker ribbons with `MarkerEdge` trimming, and 7-tool linked NLE editing with live `ClipTimeWarp::Curve` validation.
- **Zero-alloc projection & persistence**: `InteractionSnapshot` static-vs-interactive layering (`0 B` hover/selection/razor), `16 B` `VisibleM4Span` envelopes, `48 B` `VisibleCurveSegment`s, skinless `TimeRangeBar` / `ValueRangeBar`, opaque `TimelineUndoRecord`, and `.dsbin` v2 Tags `5/6/7`.

See the [Host Integration Best Practices Guide](https://github.com/Latias94/dopesheet/blob/main/docs/HOST_INTEGRATION.md) and [repository README](https://github.com/Latias94/dopesheet) for architecture, integration recipes, and benchmarks.
