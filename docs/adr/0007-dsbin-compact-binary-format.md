# ADR-0007 — Compact Binary Runtime and Editable Archive Format (`.dsbin` v1)

- **Status**: Accepted
- **Date**: 2026-12-09

## Context and Decision Drivers

- Shipping 3D game engines and WebAssembly runtimes (`--no-default-features --features eval,binary`) need a compact, fast-loading binary timeline asset without pulling `serde`, `serde_json`, or text float formatting into the runtime binary.
- Desktop and embedded studio tools (`--features edit,binary`) benefit from a single unified archive format that preserves full authoring fidelity — including generational handle high-water marks across undone history branches — so a `.dsbin` file can be both loaded directly in runtime playback and reopened for safe continued editing.
- Untrusted `.dsbin` files loaded from user mods, networks, or browser uploads must never panic, abort on OOM, or trigger quadratic validation complexity.

## Decision Outcome

### 1. Fixed Framing and Integrity Envelope (`DSBT` v1)

Every `.dsbin` file begins with a fixed 16-byte little-endian header:

| Offset | Size | Field | Rule |
|---:|---:|---|---|
| `0` | 4 B | `magic` | Exact ASCII `"DSBT"` |
| `4` | 2 B | `version` | `u16` LE = `1` (unknown versions rejected) |
| `6` | 2 B | `flags` | `u16` LE = `0` (unknown non-zero flags rejected) |
| `8` | 4 B | `payload_len` | Exact byte length following the 16-byte header (`bytes.len() == 16 + payload_len`) |
| `12` | 4 B | `crc32` | IEEE 802.3 CRC-32 (`0xEDB88320`) over the payload bytes |

`inspect_header` validates all framing fields and the CRC-32 checksum with `0 B` heap allocation before decoding begins.

### 2. SoA-First Canonical Little-Endian Payload (Unified Runtime + Editable Scope, T2-A)

- The payload encodes the exact canonical `TimelineDocDto` fields (including all `CurveModifier` stacks, `ClipLoopMode`, lazy `QuatInterp::CubicHermite` derivatives, `TrackProperties`, `Timebase` maps, and sparse `high_water` / `key_high_water` generation records from ADR-0006) as raw little-endian integers and IEEE-754 `f64` bit patterns — zero field names, zero ASCII formatting, and zero external crate dependencies.
- `CurveTrack`, `QuatTrack`, and `DiscreteTrack` stream dense Structure-of-Arrays vectors directly. When a `QuatTrack` has no `CubicHermite` keys, a single `0u8` flag omits tangent streams completely (`0 B` on wire and in memory).
- Decoding reuses the serde-free canonical validator (`model::dto::try_from_dto_with_work_budget`), issuing a fresh runtime `InstanceId` on every load and skipping edit-only `CurveEnvelopeTree` prewarming automatically when built with `--no-default-features --features eval,binary`.

### 3. Hostile-Input Defense (`DecodeLimits`: Peak Memory + Memoized Validation Work)

Checking remaining input bytes alone does not bound peak memory or validation CPU work: an archive can trigger temporary sparse restore tables, derived indices, `edit`-profile envelope trees, or quadratic scans when thousands of clips reference a single dense `ClipTimeWarp::Curve` track.

`decode_doc_with_limits` enforces explicit `DecodeLimits` across four layers:

1. **Input & Object Caps**: `max_input_bytes`, `max_tracks`, `max_total_keys`, `max_total_clips`, `max_total_markers`, `max_modifiers_per_track`, and `max_string_bytes`.
2. **Conservative Peak Memory Budget (`max_peak_memory_bytes`)**: Every container allocation checks wire-byte sufficiency, computes checked peak bytes covering DTO storage + `ArenaDto::restore` sparse tables + final arenas + derived indices + optional `edit` M4 envelope trees, charges the budget before allocating, and uses fallible `Vec::try_reserve_exact`.
3. **Validation Work Budget (`max_validation_work_units`)**: Restoration charges cumulative validation units across tracks, keys, hierarchy, clips, transitions, and warp curve scans before executing unbounded work.
4. **Memoized Shared Warp-Curve Validation**: `model::dto::rebuild_document_indices` caches `(warp_track_id, start_tick, end_tick) -> SpanValueBounds` across clip and transition validation, charging the full span scan count on cache miss and `1` unit on cache hit. Thousands of clips sharing a dense warp window validate in linear time, while distinct adversarial windows trip `max_validation_work_units` atomically before returning any document.

## Consequences and Trade-offs

- `dopesheet-core` with `--no-default-features --features eval,binary` has zero serialization crate dependencies (`libm` only) and builds cleanly for `wasm32-unknown-unknown`.
- Persisting sparse `high_water` pairs adds `0 B` for ordinary unbranched documents while guaranteeing safe handle uniqueness if a `.dsbin` archive is reopened in an editor.
- Raw `f64` streams prioritize load speed, exact IEEE-754 bit fidelity, and zero-dependency simplicity over entropy compression; hosts needing smaller transport payloads may wrap `.dsbin` externally with `zstd` or `lz4`.

## Considered Options

- **Separate read-only playback binary schema**: Rejected because maintaining two divergent restore validators increases maintenance risk and prevents studio tools from reopening runtime `.dsbin` assets without losing generation uniqueness.
- **`bincode` / `postcard` via `serde`**: Rejected to keep `--features eval,binary` completely free of `serde` proc-macro/derive dependencies and to enforce fine-grained per-stream `DecodeLimits` and `try_reserve_exact` budgets before allocation.
