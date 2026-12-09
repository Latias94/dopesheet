# Dopesheet

A pure-Rust (`#![no_std]` + `alloc`, `#![forbid(unsafe_code)]`, `wasm32-unknown-unknown`) headless nonlinear timeline sequencer, dope sheet, and F-Curve curve-editor engine built for 240 Hz multi-view authoring, zero-allocation game-engine runtime playback, interchange (`.dsbin` / glTF 2.0 / OTIO), C99 FFI embedding, and zero-bundler WebAssembly studio visualization.

## Why Dopesheet?

- **Zero-Allocation Hot Paths**: Pre-warmed scalar/rotation/group compiled batches (`CompiledCurveBatch`, `CompiledQuatBatch`, `CompiledGroupBatch`), `ShardedCurveBatch` / `ShardedQuatBatch` (on a warmed Rayon pool), `CurveBatchPlan`, clip sampling, event-edge traversal, `RulerSolver`, live `PreviewWorkspace` key & soft-selection drags, `LiveReflow` NLE previews, and `TimelineViewSnapshot` projection allocate **`0 B`** on the Rust heap (enforced by automated `allocation-counter` tests).
- **Exact Canonical Time**: Persisted timestamps use integer Flicks (`Tick(i64)`, default `705_600_000` ticks/s, dividing 24–240 Hz, audio 44.1–192 kHz, and NTSC 23.976/29.97/59.94 fps exactly); viewport/playback coordinates use limb-safe `TickReal` (`Q64.64`) with wide `i128` ratios, segmented variable-BPM `TempoMap` ramps, and rational `TimeSigMap` meters.
- **Production F-Curve, Modifiers & Rotation Math**: Monotonic 2D cubic Beziers with Bernstein monotonicity preservation, bounded RTSAFE Newton-Bisection inversion, `AutoClamped` / `AutoSmoothC2` tangent solvers, Blender-compatible easing families, offline curve processing (`bake`, `resample`, closed-form & weighted Bezier `simplify`, `smooth`, `clean`), non-destructive `CurveModifier` stacks (`Stepped`, `Noise`, `Wave`, `Limits`) with conservative analytic M4 bounds, and `Quat` Slerp / Squad / native lazy `CubicHermite` + Euler unrolling.
- **Transactional NLE, Loops & Sub-Sequences**: Connected feasibility (`EditFeasibility`) and deterministic `EditPlan` across `Trim`, `Roll`, `Slip`, `Slide`, `Split`, `Ripple` (`AutoSplit`), `Overwrite`, `Insert`, and `RippleDelete` with single-authority crossfades, `ClipLoopMode` (`Loop` / `PingPong`), hierarchical `SubSequenceResolver` with exact rational timebase conversion, and anti-ABA branch-safe `HistoryStack` Undo/Redo (`jump_to`).
- **Interchange, Multi-View Studio UI & Cross-Language ABIs**: Zero-dep `#![no_std]` `.dsbin` v1 binary archive (CRC-32 + `DecodeLimits` peak-RAM/work budgets), zero-new-dep glTF 2.0 `CUBICSPLINE` round-trip, OpenTimelineIO JSON (including `LinearTimeWarp.1`, `FreezeFrame.1`, and nested `Stack.1`), multi-view `dopesheet-imgui` and `dopesheet-egui` studio adapters, strict C99 ABI (`dopesheet-ffi`), and a 100k-key HTML5 Canvas2D WASM playground (`dopesheet-wasm`).
- **Zero-Coupling Core**: `dopesheet-core` has zero UI, GPU, threading, async, clock, math-framework, or copyleft dependencies (verified in CI by `scripts/check_core_dependencies.py`).

## Architecture

```mermaid
flowchart TB
    subgraph Core["dopesheet-core (#![no_std] + alloc, #![forbid(unsafe_code)], wasm32)"]
        direction TB
        subgraph Eval["feature = eval + binary (Slim Game Runtime, MSRV 1.88)"]
            Time["time: Tick(i64), TickReal(Q64.64), FrameRate, TempoMap, TimeSigMap"]
            Id["id: Anti-ABA Generational SlotArena + Runtime InstanceId"]
            Model["model: TimelineDoc, SoA Curve/Quat/Discrete/Clip/Marker, Modifiers, Loops"]
            Curve["curve: Monotonic Bezier, RTSAFE, AutoClamped/C2, Easing, Quat Squad/Hermite"]
            Runtime["eval: CompiledCurve/Quat/GroupBatch, Layers, SubSequences, sample_clips, Events"]
            Binary["binary: Zero-dep .dsbin v1 (CRC-32, max_generation, DecodeLimits)"]
        end
        subgraph Edit["feature = edit (Default Authoring Kernel, MSRV 1.88)"]
            Process["curve::process & interaction::ops (Bake, Simplify, Smooth, SoftSelect, Clipboard)"]
            Ruler["time::ruler & model::envelope (3-tier RulerSolver, Lazy 4-ary M4 Tree)"]
            NLE["nle & transaction (Two-Phase NLE Solvers, Branch-Safe EditDelta & History)"]
            Interact["interaction & view (MultiViewHost, TrackFilter, PreviewWorkspace, 0-B Snapshot)"]
        end
        Edit --> Eval
    end

    subgraph Facade["dopesheet (Facade Crate, MSRV 1.88)"]
        WS["DopesheetWorkspace & format"]
        IO["gltf (glTF 2.0) & otio (OTIO + Stack.1)"]
        Par["parallel (ShardedCurveBatch / ShardedQuatBatch via Rayon)"]
    end

    subgraph UI["Thin Renderer Adapters & ABIs"]
        ImGui["dopesheet-imgui (dear-imgui-rs 0.23 WGPU Studio)"]
        Egui["dopesheet-egui (egui 0.31 Pro Studio, MSRV 1.88)"]
        FFI["dopesheet-ffi (C99 ABI, include/dopesheet.h)"]
        WASM["dopesheet-wasm + examples/web-playground (100k-key Canvas2D)"]
    end

    Facade --> Core
    ImGui --> Facade
    Egui --> Facade
    FFI --> Core
    WASM --> Facade
```

## Workspace Crates & Feature Matrix

| Crate | Purpose | Key Features | `no_std` | WASM | MSRV |
|---|---|---|---|---|---|
| [`dopesheet-core`](crates/dopesheet-core) | Headless kernel (`eval` runtime + `binary` `.dsbin` + `edit` authoring) | `eval`, `binary`, `edit` (default), `std` (default), `serde` | Yes (`+ alloc`) | Yes (`eval`, `eval,binary`, `edit,binary`) | `1.88` |
| [`dopesheet`](crates/dopesheet) | Ergonomic facade, `DopesheetWorkspace`, glTF 2.0, OTIO, Rayon shards | `eval`, `binary`, `edit` (default), `std` (default), `serde`, `gltf`, `otio`, `parallel` | Yes (without `std`) | Yes (without `parallel`) | `1.88` |
| [`dopesheet-imgui`](crates/dopesheet-imgui) | Dear ImGui Pro widget (`TimelineWidget`, `CurveField`, Inspector, History) | `dear-imgui-rs = "0.23.0"` | No (`std`) | — | `1.95` |
| [`dopesheet-egui`](crates/dopesheet-egui) | Pure-Rust egui Pro Studio (`TimelineWidget`, `CurveField`, multi-view) | `egui = "0.31.1"` (`#![forbid(unsafe_code)]`) | No (`std`) | Yes | `1.88` |
| [`dopesheet-ffi`](crates/dopesheet-ffi) | C99 ABI (`cdylib`/`staticlib`/`rlib`, `include/dopesheet.h`, TLS errors) | `dopesheet-core` (`eval,binary`) | No (`std`) | — | `1.88` |
| [`dopesheet-wasm`](crates/dopesheet-wasm) | JS-owned typed-array WASM bridge powering `examples/web-playground` | `wasm-bindgen = "=0.2.130"`, `js-sys` | No (`std`) | Yes (`wasm32`) | `1.88` |
| [`dopesheet-bench`](crates/dopesheet-bench) | 7-suite Criterion benchmark (161 cases), `0 B` allocation gates & industrial stress suite (`publish = false`) | `criterion = "0.5"`, `allocation-counter` | No | — | `1.88` |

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

// Steady-state evaluation verifies (InstanceId, doc_id, history_head, publish_rev)
// in O(1) and allocates 0 B on the Rust heap.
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

### 2. Authoring Workspace, `.dsbin` Binary Archive & OTIO/glTF Interchange

```rust
use dopesheet::binary::{decode_doc, encode_doc};
use dopesheet::otio::export_otio_json;
use dopesheet::{DocId, DopesheetWorkspace, Viewport2D};

let mut ws = DopesheetWorkspace::new(DocId(1), Viewport2D::default());
let _snapshot = ws.rebuild_snapshot().unwrap();
let bytes = encode_doc(ws.doc()).unwrap();
let _restored = decode_doc(&bytes).unwrap();
let (_otio_json, _report) = export_otio_json(ws.doc()).unwrap();
```

### 3. Run the Interactive Studios & Web Playground

```sh
# Dear ImGui WGPU Studio (interactive or deterministic 1440x900 offscreen screenshot)
cargo run -p dopesheet-imgui --example studio --release
cargo run -p dopesheet-imgui --example studio --release -- --mode split --ruler musical --screenshot studio.png

# Pure-Rust egui Studio (offscreen PNG preview)
cargo run -p dopesheet-egui --example egui_studio --release

# Zero-bundler 100k-key HTML5 Canvas2D WASM Playground
cargo build -p dopesheet-wasm --target wasm32-unknown-unknown --release
wasm-bindgen --target web --out-dir examples/web-playground/pkg target/wasm32-unknown-unknown/release/dopesheet_wasm.wasm
python3 -m http.server 8080 --directory examples/web-playground
```

## Performance Benchmarks & Stress Verification

Full 161-case Criterion results, industrial soak stress telemetry (1M keys, 65k tracks, 10k-step state machine, 8-thread C99 FFI), **4.67M** ASan `cargo-fuzz` executions across 5 targets ([`fuzz/`](fuzz/README.md)), and Miri Tree-Borrows verification (`dopesheet-ffi`: 7/7 pass, 0 UB, 0 leaks) are documented in [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md). Selected release medians on a desktop x86_64 CPU:

| Workload | Median Latency | Throughput / Notes | Heap Alloc |
|---|---:|---|---:|
| `TickReal::ratio_in_span` (`Tick::MIN..Tick::MAX`) | **5.0 ns** | Limb-safe `Q64.64` / wide `i128` | `0 B` |
| `eval_span_at_real` (`Linear` / `CubicBezier` 1/3 / RTSAFE) | **3.9 ns / 6.9 ns / 63.5 ns** | Exact monotonic Bezier (`1e-12` IVT) | `0 B` |
| `quat_slerp` / `Euler <-> Quat` round-trip (`f64`, `#![no_std]`) | **19.2 ns / 33.7 ns** | Closed-form 6-order fixed-axis, `0` unsafe | `0 B` |
| `TempoMap` 1,000-seg ramp / `TimeSigMap` 512-change round-trip | **68.4 ns / 75.5 ns** | Analytic log/exp + dyadic prefixes | `0 B` |
| `RulerSolver` 1440 px (`Seconds` / `SMPTE DF` / `Musical` 100-seg) | **6.0 µs / 7.4 µs / 13.4 µs** | 3-tier `C0`-continuous ladder | `0 B` |
| `recalc_tangents` (`LocalAuto` / `C²` open, 100,000 keys) | **0.76–1.51 ms / 2.11–5.26 ms** | Up to **132 M keys/s** in-place | `0 B` |
| `simplify_curve_bezier` (`StandardThird`, 100,000 keys) | **60.2 ms** | **1.66 M keys/s**, closed-form 2×2 fit | — |
| `CompiledCurveBatch` 16,384 shared-track channels (64 curves) | **6.99 µs** | **2.34 G channels/s** (`0.43 ns/ch`) | `0 B` |
| `CompiledCurveBatch` 16,384 **distinct** 1:1 cubic tracks | **161.1 µs** | **101.7 M channels/s** (64 B `CachedSpan`) | `0 B` |
| `ShardedCurveBatch` 65,536 **distinct** tracks (16 Rayon shards) | **1.05 ms** | **62.2 M channels/s** (**`5.55×`** vs `5.86 ms` 1T) | `0 B` (warm pool) |
| `ShardedQuatBatch` 16,384 **distinct** Squad tracks (16 shards) | **274.6 µs** | **59.7 M quats/s** (**`4.09×`** vs `1.12 ms` 1T) | `0 B` (warm pool) |
| `CompiledQuatBatch` 1,024 distinct tracks (`CubicHermite` / `Squad`) | **10.1 µs / 72.8 µs** | **101.4 / 14.1 M quats/s** (**`2.28×`** vs cursors) | `0 B` |
| `CompiledGroupBatch` 1,024 `Euler -> Quat` (64 shared / 3,072 indep.) | **11.3 µs / 32.6 µs** | **91.0 / 31.4 M groups/s** (`2.89×` axis dedup) | `0 B` |
| `LayerCurveRequest` (4,096 anim weights) / `evaluate_view` (Live) | **29.8 µs / 9.1 µs** | **137 M / 451 M ch/s** | `0 B` |
| `SubSequenceResolver` 4-level nested crossfade + events | **9.1 µs** | Exact rational `i128` timebase + ancestor cycle check | — |
| `dopesheet-ffi` C99 16,384-ch batch / 8-thread concurrent FFI | **181.8 µs / 1.24 M fps** | **`1.12×`** vs pure Rust (`162.3 µs`), Miri 7/7 clean | `0 B` |
| `.dsbin` v1 encode / validated decode (100,000 keys, `#![no_std]`) | **10.7 ms / 12.1 ms** | **`4.05×` smaller** (`5.8 MB` vs `23.5 MB` JSON), **`2.3×` faster** | — |
| `gltf` 64-joint `CUBICSPLINE` export / import (`dopesheet::gltf`) | **3.92 ms / 11.35 ms** | **5.87 M / 2.03 M elems/s**, zero new deps | — |
| `sample_clips` on 1,000 crossfaded + curve-warped clips | **76.1 ns** | $O(\log N + k)$ prefix-max index | `0 B` |
| `sample_events_interval` across 10,000 point markers | **33.7 µs** | **297 M events/s**, $O(\log M + N)$ | `0 B` |
| `CurveEnvelopeTree` cold build / warm 10% query on 100,000 keys | **594 µs / 7.6 µs** | **168 M keys/s** cold, **13.1 Gkeys/s** warm | `0 B` |
| `build_view_snapshot` Split view on 100,000-key M4 mocap (10 s) | **1.34–3.63 ms** | **`644 µs`** native WGPU / **`1.20 ms`** WASM Canvas2D | `0 B` |
| `HitTest` Split view on 10,000-key normalized mocap | **2.3 µs** | Reuses cached 4-ary M4 pyramid | `0 B` |
| `apply_delta` + `Undo` + `Redo` on 100k-key Studio document | **2.23 µs** | `O(dirty)` lazy CoW staging | — |
| `ripple_feasibility` (`AutoSplit` + linked A/V + markers, 1,000 clips) | **192 µs** | $O(N \log N)$ depth-band solver (**5.2 M clips/s**) | — |
| `export_otio_json` on 250 crossfaded clips | **997 µs** | Zero-DOM typed serialization (**251k clips/s**) | — |

Run the entire suite locally:

```sh
cargo bench -p dopesheet-bench
```

## Documentation & Architecture Decisions

- System overview: [`ARCHITECTURE.md`](ARCHITECTURE.md)
- Benchmark suite, 161-case baseline & stress/fuzz/Miri report: [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md)
- Release notes: [`CHANGELOG.md`](CHANGELOG.md)
- Architecture Decision Records:
  - [`ADR-0001`](docs/adr/0001-integer-flicks-tickreal-and-segmented-tempomap.md): Integer Flicks, `TickReal`, and Segmented `TempoMap`
  - [`ADR-0002`](docs/adr/0002-soa-curves-monotonic-bezier-and-rotation-manifolds.md): SoA Curves, Monotonic Beziers, and Rotation Manifolds
  - [`ADR-0003`](docs/adr/0003-document-preview-workspace-history-and-multi-view-sessions.md): Document `PreviewWorkspace`, Atomic History, and Multi-View Sessions
  - [`ADR-0004`](docs/adr/0004-transactional-nle-m4-envelopes-and-zero-alloc-projection.md): Transactional NLE, M4 Envelopes, and Zero-Alloc Projection
  - [`ADR-0005`](docs/adr/0005-curve-processing-and-authoring-ops.md): Curve Processing and Authoring Ops
  - [`ADR-0006`](docs/adr/0006-composition-modifiers-loops-hermite-and-instance-identity.md): Composition, Modifiers, Loops, Hermite Rotations, and Instance Identity
  - [`ADR-0007`](docs/adr/0007-dsbin-compact-binary-format.md): `.dsbin` Compact Binary Archive Format
  - [`ADR-0008`](docs/adr/0008-c99-ffi-and-wasm-abi-boundaries.md): C99 FFI and WASM ABI Boundaries

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT), at your option.
