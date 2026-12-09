# Dopesheet

A pure-Rust (`#![no_std]` + `alloc`, `#![forbid(unsafe_code)]`, `wasm32-unknown-unknown`) headless nonlinear timeline sequencer, dope sheet, and F-Curve curve-editor engine built for 240 Hz multi-view authoring and zero-allocation game-engine runtime playback.

## Why Dopesheet?

- **Zero-Allocation Hot Paths**: Pre-warmed curve evaluation, ownership-first `CompiledCurveBatch` (`CachedSpan` + L1-tiled blending), `CurveBatchPlan`, clip sampling, event-edge traversal, `RulerSolver`, live `PreviewWorkspace` key drags, `LiveReflow` NLE previews, and `TimelineViewSnapshot` projection allocate **`0 B`** on the Rust heap (enforced by automated `allocation-counter` tests).
- **Exact Canonical Time**: Persisted timestamps use integer Flicks (`Tick(i64)`, default `705_600_000` ticks/s, dividing 24–240 Hz, audio 44.1–192 kHz, and NTSC 23.976/29.97/59.94 fps exactly); viewport/playback coordinates use limb-safe `TickReal` (`Q64.64`) with wide `i128` ratios, segmented variable-BPM `TempoMap` ramps, and rational `TimeSigMap` meters.
- **Production F-Curve & Rotation Math**: Monotonic 2D cubic Beziers with Bernstein monotonicity preservation for De Casteljau breakdown sub-segments, bounded RTSAFE Newton-Bisection inversion, `AutoClamped` and `AutoSmoothC2` (`ContinuousAccel`) tangent solvers, Blender-compatible easing families, wide-`i128` extrapolation (`Hold`, `Linear`, `Cycle`, `CycleWithOffset`, `PingPong`), and `Quat` Slerp/Squad + Euler unrolling.
- **Transactional Two-Phase NLE**: Connected feasibility (`EditFeasibility`) and deterministic `EditPlan` across `Trim`, `Roll`, `Slip`, `Slide`, `Split`, `Ripple` (`AutoSplit`), `Overwrite`, `Insert`, and `RippleDelete` with single-authority crossfades, unified clip source-map handle validation, and anti-ABA branch-safe `HistoryStack` Undo/Redo.
- **Spike-Exact 100k-Key Visualization**: Lazy 4-ary M4 `CurveEnvelopeTree` pyramid + octave-locked M4 envelope strips + finite-`f64` pixel-space Bezier clipping, decoupled cleanly from any UI toolkit.
- **Zero-Coupling Core**: `dopesheet-core` has zero UI, GPU, async, clock, math-framework, or copyleft dependencies (verified in CI by `scripts/check_core_dependencies.py`).

## Architecture

```mermaid
flowchart TB
    subgraph Core["dopesheet-core (#![no_std] + alloc, #![forbid(unsafe_code)], wasm32)"]
        direction TB
        subgraph Eval["feature = eval (Slim Game Runtime, MSRV 1.88)"]
            Time["time: Tick(i64), TickReal(Q64.64), FrameRate, TempoMap, TimeSigMap"]
            Id["id: Anti-ABA Generational SlotArena"]
            Model["model: TimelineDoc, SoA Curve/Quat/Discrete/Clip/Marker Tracks, serde DTOs"]
            Curve["curve: Monotonic Bezier, RTSAFE, AutoClamped/C2, Easing, Quat Squad"]
            Runtime["eval: EvalCursor, CompiledCurveBatch, CurveBatchPlan, sample_clips, Events"]
        end
        subgraph Edit["feature = edit (Default Authoring Kernel, MSRV 1.88)"]
            Ruler["time::ruler & model::envelope (3-tier RulerSolver, Lazy 4-ary M4 Tree)"]
            NLE["nle & transaction (Two-Phase NLE Solvers, Branch-Safe EditDelta & History)"]
            Interact["interaction (TimelineSession, PreviewWorkspace, HitTest, SnapEngine)"]
            View["view (Viewport2D, 0-B TimelineViewSnapshot, f64 Bezier Clip & M4 Strips)"]
        end
        Edit --> Eval
    end

    subgraph Facade["dopesheet (Facade Crate, MSRV 1.88)"]
        WS["DopesheetWorkspace (Single-View Doc + Session + History + Snapshot)"]
        OTIO["otio: OpenTimelineIO JSON Import / Export + Diagnostics"]
    end

    subgraph UI["Thin Renderer Adapters (Zero Core Coupling)"]
        ImGui["dopesheet-imgui (dear-imgui-rs 0.23, path_clear/line_to/stroke, WGPU Studio)"]
        Custom["Your Engine / Custom UI (egui, gpui, wgpu, Bevy, Godot, ...)"]
    end

    Facade --> Core
    ImGui --> Facade
    Custom --> Facade
```

## Workspace Crates & Feature Matrix

| Crate | Purpose | Key Features | `no_std` | WASM | MSRV |
|---|---|---|---|---|---|
| [`dopesheet-core`](crates/dopesheet-core) | Headless kernel (`eval` runtime + `edit` authoring) | `eval`, `edit` (default), `std` (default), `serde` | Yes (`+ alloc`) | Yes (`eval` & `edit`) | `1.88` |
| [`dopesheet`](crates/dopesheet) | Ergonomic facade, `DopesheetWorkspace`, OTIO JSON I/O | `eval`, `edit` (default), `std` (default), `serde`, `otio` | Yes (without `std`) | Yes | `1.88` |
| [`dopesheet-imgui`](crates/dopesheet-imgui) | Flagship Dear ImGui widget (`TimelineWidget`, `CurveField`) & WGPU studio | `dear-imgui-rs = "0.23.0"` | No (`std`) | — | `1.95` |
| [`dopesheet-bench`](crates/dopesheet-bench) | 5-suite Criterion benchmark & `0 B` allocation gate (`publish = false`) | `criterion = "0.5"` | No | — | `1.88` |

## Quick Start

### 1. Slim Game Runtime Evaluation (`--no-default-features --features eval`)

```rust
use dopesheet_core::curve::{Interpolation, KeyTangent};
use dopesheet_core::eval::{BlendMode, CompiledCurveBatch, CurveEvalRequest};
use dopesheet_core::model::{CurveKey, CurveTrack, TimelineDoc, TrackKind};
use dopesheet_core::{DocId, FLICKS_PER_SECOND, Tick, TickReal};

let mut doc = TimelineDoc::new(DocId(1));
let mut curve = CurveTrack::default();
let linear = KeyTangent { interpolation: Interpolation::Linear, ..KeyTangent::default() };
curve.insert_key(CurveKey::new(Tick(0), 0.0, linear)).unwrap();
curve.insert_key(CurveKey::new(Tick(FLICKS_PER_SECOND), 10.0, linear)).unwrap();
let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

let requests = [CurveEvalRequest {
    track,
    slot: 0,
    weight: 1.0,
    blend: BlendMode::Override,
}];
let mut batch = CompiledCurveBatch::new();
batch.compile(&doc, &requests, 1).unwrap();
let mut out = [0.0];

// Steady-state evaluation verifies (doc_id, history_head, publish_rev) in O(1)
// and allocates 0 B on the Rust heap.
batch
    .evaluate(
        &doc,
        TickReal::from_tick(Tick(FLICKS_PER_SECOND / 2)),
        &[0.0],
        &mut out,
    )
    .unwrap();
assert!((out[0] - 5.0).abs() < 1e-12);
```

### 2. Authoring Workspace, Atomic Undo/Redo & OTIO Export

```rust
use dopesheet::{DocId, DopesheetWorkspace, Viewport2D};
use dopesheet::otio::export_otio_json;

let mut ws = DopesheetWorkspace::new(DocId(1), Viewport2D::default());
let _snapshot = ws.rebuild_snapshot().unwrap();
let (_otio_json, _report) = export_otio_json(ws.doc()).unwrap();
```

### 3. Run the Interactive Dear ImGui WGPU Studio

```sh
cargo run -p dopesheet-imgui --example studio --release
```

To capture a deterministic offscreen 1440×900 GPU screenshot (with live `0 B` snapshot telemetry HUD):

```sh
cargo run -p dopesheet-imgui --example studio --release -- --mode split --ruler musical --screenshot studio.png
```

## Performance Benchmarks

Full 117-case Criterion results and methodology are documented in [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md). Selected single-threaded release medians on a desktop x86_64 CPU:

| Workload | Median Latency | Throughput / Notes | Heap Alloc |
|---|---:|---|---:|
| `TickReal::ratio_in_span` (`Tick::MIN..Tick::MAX`) | **5.0 ns** | Limb-safe `Q64.64` / wide `i128` | `0 B` |
| `eval_span_at_real` (`Linear` / `CubicBezier` 1/3 / RTSAFE) | **3.9 ns / 6.9 ns / 63.5 ns** | Exact monotonic Bezier (`1e-12` IVT) | `0 B` |
| `quat_slerp` / `Euler <-> Quat` round-trip (`f64`, `#![no_std]`) | **19.2 ns / 33.7 ns** | Closed-form 6-order fixed-axis, `0` unsafe | `0 B` |
| `TempoMap` 1,000-seg ramp / `TimeSigMap` 512-change round-trip | **68.4 ns / 75.5 ns** | Analytic log/exp + dyadic prefixes | `0 B` |
| `RulerSolver` 1440 px (`Seconds` / `SMPTE DF` / `Musical` 100-seg) | **6.0 µs / 7.4 µs / 13.4 µs** | 3-tier `C0`-continuous ladder | `0 B` |
| `recalc_tangents` (`LocalAuto` / `C²` open, 100,000 keys) | **0.76–1.51 ms / 2.11–5.26 ms** | Up to **132 M keys/s** in-place | `0 B` |
| `evaluate_curve_at` on 100 / 100,000 keys (galloping cursor) | **12.8 ns / 21.9 ns** | 45.7–78.1 M evals/s | `0 B` |
| `CompiledCurveBatch` 16,384 shared-track channels (64 curves) | **6.99 µs** | **2.34 G channels/s** (`0.43 ns/ch`) | `0 B` |
| `CompiledCurveBatch` 16,384 **distinct** 1:1 cubic tracks | **161.1 µs** | **101.7 M channels/s** (64 B `CachedSpan`) | `0 B` |
| `CompiledCurveBatch` 16,384 unsorted multi-writer (32,768 reqs) | **17.7 µs** | **1.85 G reqs/s** (16 B L1-tiled scatter) | `0 B` |
| `evaluate_curves_batch` 16,384 sorted channels (uncompiled) | **191.5 µs** | **85.6 M channels/s** | `0 B` |
| `sample_clips` on 1,000 crossfaded + curve-warped clips | **76.1 ns** | $O(\log N + k)$ prefix-max index | `0 B` |
| `sample_events_interval` across 10,000 point markers | **33.7 µs** | **297 M events/s**, $O(\log M + N)$ | `0 B` |
| `sample_warped_clip_events` (turning-point cubic, 200 markers) | **48–81 µs** | Direct 1D Newton-Bisection in `u` | `0 B` |
| `CurveEnvelopeTree` cold build / warm 10% query on 100,000 keys | **594 µs / 7.6 µs** | **168 M keys/s** cold, **13.1 Gkeys/s** warm | `0 B` |
| `build_view_snapshot` Split view on 100,000-key M4 mocap (10 s) | **1.34–3.63 ms** | **`644 µs`** in 1440×900 WGPU Studio | `0 B` |
| `HitTest` Split view on 10,000-key normalized mocap | **2.3 µs** | Reuses cached 4-ary M4 pyramid | `0 B` |
| `DopesheetWorkspace` `LiveReflow` 100-clip drag + snapshot | **7.7–13.5 µs** | AutoSplit + marker live reflow | `0 B` |
| `apply_delta` + `Undo` + `Redo` on 100k-key Studio document | **2.23 µs** | `O(dirty)` lazy CoW staging | — |
| `ripple_feasibility` (`AutoSplit` + linked A/V + markers, 1,000 clips) | **192 µs** | $O(N \log N)$ depth-band solver (**5.2 M clips/s**) | — |
| `trim_feasibility` + `plan_trim` (curve-warped, 200 clips) | **97–139 µs** | $O(\log N + k)$ local neighborhood sweep | — |
| `export_otio_json` on 250 crossfaded clips | **997 µs** | Zero-DOM typed serialization (**251k clips/s**) | — |

Run the entire suite locally:

```sh
cargo bench -p dopesheet-bench
```

## Documentation & Architecture Decisions

- System overview: [`ARCHITECTURE.md`](ARCHITECTURE.md)
- Benchmark suite & full 117-case baseline: [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md)
- Release notes: [`CHANGELOG.md`](CHANGELOG.md)
- Architecture Decision Records:
  - [`ADR-0001`](docs/adr/0001-integer-flicks-tickreal-and-segmented-tempomap.md): Integer Flicks, `TickReal`, and Segmented `TempoMap`
  - [`ADR-0002`](docs/adr/0002-soa-curves-monotonic-bezier-and-rotation-manifolds.md): SoA Curves, Monotonic Beziers, and Rotation Manifolds
  - [`ADR-0003`](docs/adr/0003-document-preview-workspace-history-and-multi-view-sessions.md): Document `PreviewWorkspace`, Atomic History, and Multi-View Sessions
  - [`ADR-0004`](docs/adr/0004-transactional-nle-m4-envelopes-and-zero-alloc-projection.md): Transactional NLE, M4 Envelopes, and Zero-Alloc Projection

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT), at your option.
