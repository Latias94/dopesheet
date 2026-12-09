# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- **Curve Processing & Pro Authoring Ops (ADR-0005)**:
  - Offline curve processing (`bake_curve`, `resample_curve`, closed-form & weighted `simplify_curve_bezier` preserving dual-valued jumps, `smooth_curve` full C² chain, `clean_redundant_keys`), atomic `EditOp::ReplaceCurveRange`, `EditOutcome::NoChange` Redo preservation, and `track_survivor_map`.
  - Bulk authoring ops (`KeyClipboard`, `Mirror`, `Quantize`, `BulkTangents`, `Breakdown/Tween`), zero-allocation `SoftSelection` live drag, and ephemeral blank-tick key scrubbing in `PreviewWorkspace`.
- **Composition, Modifiers, Loops, Hermite Rotations & Compiled Batches (ADR-0006)**:
  - Runtime `InstanceId` preventing cross-document cache aliasing; non-destructive `CurveModifier` stacks (`Stepped`, `Noise`, `Wave`, `Limits`) with conservative analytic M4 envelope bounds and `ClipTimeWarp::Curve` isolation; `plan_bake_modifiers`.
  - Half-open `ClipLoopMode` (`Loop`, `PingPong`) with `fold_media_tick`, `SplitInsideTransition` guard, and unfolded loop+warp event traversal.
  - Native lazy `QuatInterp::CubicHermite` derivatives on `QuatTrack`, animated `LayerCurveRequest`, `SubSequenceResolver` with exact rational `i128` timebase conversion and ancestor-only cycle check, `CompiledQuatBatch`, `CompiledGroupBatch`, and `CompiledCurveBatch::evaluate_view`.
- **Interchange & Compact Binary Format (ADR-0007)**:
  - Zero-dep `#![no_std]` `dopesheet-core::binary` (`.dsbin` v1) with CRC-32 framing, sparse live-slot `max_generation` preservation (shared with JSON DTOs), and `DecodeLimits` peak-RAM / validation-work budgets.
  - Zero-new-dep `dopesheet::gltf` (glTF 2.0 `CUBICSPLINE` round-trip, strided/normalized/sparse accessors) and enhanced `dopesheet::otio` (`LinearTimeWarp.1`, `FreezeFrame.1`, `OtioMetadata::propagate_split`, nested `Stack.1` `OtioBundle`).
- **Multi-View Studio UI (`dopesheet-imgui` Pro & `dopesheet-egui`)**:
  - `MultiViewHost`, `TimelinePaneView`, session-owned `TrackFilter`, undoable `EditOp::MoveTrack`, `HistoryStack::jump_to`, `VisibleClipMediaSegment`, `hit_test_point`, and shared `dopesheet::format`.
  - `dopesheet-imgui` Pro panels (context menu, field-diff Inspector, Outliner filter/reorder, History panel, `ClipContentPainter` waveform) and brand-new pure-Rust `#![forbid(unsafe_code)]` `dopesheet-egui` (`egui 0.31.1`, MSRV 1.88).
- **Parallel Evaluation, C99 FFI & WASM Canvas2D Playground (ADR-0008)**:
  - `dopesheet::parallel` (`ShardedCurveBatch` / `ShardedQuatBatch` via Rayon with global `SOLO`, contiguous whole-slot sharding, and `0 B` steady-state allocation on warmed pools).
  - `dopesheet-ffi` strict C99 ABI (`cdylib`/`staticlib`/`rlib`, `include/dopesheet.h`, TLS `ds_last_error()`, exact in-place vs disjoint aliasing checks, `c99_smoke.c`).
  - `dopesheet-wasm` safe JS-owned typed-array bridge and zero-bundler 100k-key HTML5 Canvas2D `examples/web-playground/`.
- **`dopesheet-bench`**:
  - Added 6th Criterion suite `v02_features` (137 total measured cases) covering curve simplification, `CompiledQuatBatch`, `CompiledGroupBatch`, `.dsbin` vs JSON, and 65,536-track Rayon sharding.

## [0.1.0] - 2026-12-09

### Added
- **`dopesheet-core`** (`#![no_std]` + `alloc`, `#![forbid(unsafe_code)]`, `wasm32-unknown-unknown`, MSRV 1.88):
  - Canonical `Tick(i64)` Flicks (`705_600_000` ticks/s), limb-safe `TickReal` (`Q64.64`), rational `FrameRate`, NTSC drop-frame SMPTE timecode, segmented variable `TempoMap` (constant + linear BPM-in-beat ramps), rational `TimeSigMap`, and 3-tier `C0`-continuous `RulerSolver`.
  - Monotonic 2D cubic Bezier evaluation with Bernstein monotonicity preservation for breakdown sub-segments, bounded RTSAFE Newton-Bisection inversion, `AutoClamped` and `AutoSmoothC2` (`ContinuousAccel`) tangent solvers, Blender-compatible easing families, wide-`i128` extrapolation (`Hold`, `Linear`, `Cycle`, `CycleWithOffset`, `PingPong`), and `Quat` Slerp/Squad + Euler unrolling.
  - Generational `SlotArena` with anti-ABA high-water generation tracking across Undo/Redo branches, SoA tracks (`CurveTrack`, `QuatTrack`, `DiscreteTrack`, `ClipTrack` with `max_end`, `MarkerTrack` with `max_end`), lazy 4-ary M4 `CurveEnvelopeTree`, document-owned `PreviewWorkspace` leases, and validated `serde` DTOs.
  - Two-phase structural NLE solver (`Trim`, `Roll`, `Slip`, `Slide`, `Split`, `Ripple`, `Overwrite`, `Insert`, `RippleDelete`) with connected feasibility, `AutoSplit`, crossfade curve preservation, and unified clip source-map handle validation.
  - Branch-safe atomic `EditDelta` transactions and `HistoryStack` Undo/Redo.
  - Zero-allocation steady-state runtime evaluation (`EvalCursor`, `evaluate_curves_batch`, pre-indexed `CurveBatchPlan`, `sample_clips`, unfolded `sample_events_interval`, warped clip turning-point events).
  - Multi-view `TimelineSession`, `HitTest`, `SnapEngine`, `RetimeCage`, per-track normalized extremum locks, `LiveReflow` & `GhostOverlay` ripple previews, and `0 B` reusable `TimelineViewSnapshot` with finite-`f64` pixel-space Bezier clipping and octave-locked M4 envelope strips.
- **`dopesheet`** facade crate:
  - Ergonomic `DopesheetWorkspace` combining `TimelineDoc`, `TimelineSession`, `HistoryStack`, and reusable `TimelineViewSnapshot`.
  - OpenTimelineIO (OTIO) JSON import/export with explicit diagnostics and exact 1× split/trim source-range round-trip.
- **`dopesheet-imgui`** flagship adapter (`dear-imgui-rs` 0.23):
  - Interactive `TimelineWidget` and inline `CurveField` using `path_clear`/`path_line_to`/`path_stroke` and stack-formatted labels (`0 B` steady-state draw path).
  - Interactive and offscreen-capture WGPU `studio` example featuring 100k-key M4 mocap, variable `TempoMap`/`TimeSigMap`, and NLE crossfades.
- **`dopesheet-bench`**:
  - Comprehensive 5-suite Criterion benchmark harness and steady-state `0 B` allocation regression gate.
