# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
