# Dopesheet

**A pure-Rust (`#![no_std]` + `alloc`, `#![forbid(unsafe_code)]`, `wasm32-unknown-unknown`) headless nonlinear timeline sequencer, dope sheet, and F-Curve curve-editor engine** built for 240 Hz multi-view authoring and zero-allocation game-engine runtime playback.

- **Renderer-agnostic kernel** (`dopesheet-core`): zero UI, GPU, threading, async, ambient-clock, math-framework, or copyleft dependencies (enforced in CI).
- **Zero-allocation hot paths**: pre-warmed scalar/quaternion/group compiled batches, Rayon sharded batches (on a warmed pool), clip/event sampling, adaptive rulers, live drag previews, and `TimelineViewSnapshot` projection allocate **`0 B`** on the Rust heap.
- **Verification** includes 179 Criterion benchmarks across 8 suites, allocation gates, a million-key pipeline, 10,000-step edit and parser soaks, and concurrent C99 playback.

---

## v0.5.0 highlights

- **Retained-layer snapshot contract, variable rows & `ValueAxis`.** `TimelineViewSnapshot` exposes monotonic anti-ABA `LayerRevisions` (`snapshot_id`, `static_content`, `non_playhead`, `ruler`, `rows`, `geometry`, `curves`, `playhead`, `overlay`, `storage`), single-SSOT `visible_rows` across all three `ViewMode`s with variable row heights (`RowHeightPolicy::ByKind` + per-track overrides), `RowMetrics`, scroll-independent `VisibleTrackRow::{row_index, content_y_px}`, O(1) `RowPrimitiveRanges` & Graph `CurvePrimitiveRanges`, optional `0 B` `SnapshotTextPool`, and public `ValueAxis` / `TrackValueAxis` / `ValueTickSolver` (1-2-5 ticks).
- **Unified multi-track Live preview, `PropertyEdit`, coalesced history & `KeyMap` presets.** `PreviewWorkspace` unifies `Curve`, `Quat`, `Discrete`, `Marker`, and `Clip` `LiveReflow` previews at `0 B` steady-state (paired with `ReadView`-aware `evaluate_quat_at_view`, `sample_clips_view`, and `sample_events_interval_view`), enabling multi-track DopeSheet/Group summary drags, Retime Cage across all timed tracks, and interactive Marker body/edge drags. Authoritative `PropertyEdit` planners, O(1)-memory `HistoryStack::record_coalesced`, data-driven `KeyMap` presets (`default`, `blender`, `maya`, `daw`), workspace clipboard, and `serde` session persistence (`SessionPreferences`, `Viewport2D`, `KeyMap`, `TrackFilter`) eliminate host boilerplate.
- **Structured host effects, symmetric axes & budget tightening.** `InputOutcome` reports `CaptureEffect`, fine-grained `InputChanges` (`zoom_changed`, `scroll_changed`), semantic `CommitSummary`, and mutually exclusive `PendingAction` (`Clipboard`, `Curve`, `Timeline`, `History`) alongside `OutlinerCommand`, `PaneQuery`, and auto-linking pane mutators. `TimeAxis` and `RowAxis<'_>` unify projection, picking, anchored scaling, and `ScrollAlignment`; all five resource-budget structs (`DecodeLimits`, `HistoryLimits`, `PreviewLimits`, `SubSequenceBudgets`, `GltfImportLimits`) implement compiler-enforced `const fn intersect` / `tighten`.
- **Desktop UI craft, C99 FFI & WASM Schema 2.** `dopesheet-egui` and `dopesheet-imgui` ship Light Studio & High Contrast themes, draggable Split/Outliner sashes, unified clipboards, coalesced Inspectors with Marker/Fade draft editing, dynamic playhead readouts, and `ValueAxis` grids. `dopesheet-ffi` adds O(N) track discovery (`ds_doc_tracks`, `ds_doc_track_at`, `ds_doc_timebase`), Q64.64 real-time evaluation (`*_evaluate_real`), and `ds_decode_limits_tighten`; `dopesheet-wasm` + `examples/web-playground/` ship Schema 2 (40 buffers, incremental `dirty_ranges`, offscreen `staticCanvas` caching with `0.00 ms` rebuild during 100k-key playback); `dopesheet-bench` enforces 14 Release `0 B` / bounded-memory gates.

## Core Capabilities

- **Exact Canonical Time & Musical Maps**: Integer Flicks (`Tick(i64)`, default `705_600_000` ticks/s dividing 24–240 Hz, 44.1–192 kHz audio, and NTSC 23.976/29.97/59.94 fps exactly), limb-safe `TickReal` (`Q64.64`) with wide `i128` ratios, segmented variable-BPM `TempoMap` ramps, rational `TimeSigMap` meters, drop-frame SMPTE timecode, and a 3-tier `C0`-continuous `RulerSolver`.
- **Production F-Curves, Processing & Modifiers**: Monotonic 2D cubic Beziers with Bernstein monotonicity preservation, bounded RTSAFE Newton-Bisection inversion, `AutoClamped` & `AutoSmoothC2` tangent solvers, Blender-compatible easing families, wide-`i128` extrapolation, offline curve processing (`bake`, `resample`, closed-form & weighted Bezier `simplify`, `smooth`, `clean`), bulk authoring ops (`KeyClipboard`, `Mirror`, `Quantize`, `Breakdown`, `SoftSelection`), non-destructive `CurveModifier` stacks (`Stepped`, `Noise`, `Wave`, `Limits`) with conservative analytic M4 bounds, and `Quat` Slerp / Squad / native lazy `CubicHermite` + Euler unrolling.
- **Transactional NLE, Loops & Sub-Sequences**: Two-phase connected feasibility (`EditFeasibility`) and deterministic `EditPlan` across `Trim`, `Roll`, `Slip`, `Slide`, `Split`, `Ripple` (`AutoSplit`), `Overwrite`, `Insert`, and `RippleDelete`, single-authority crossfades, half-open `ClipLoopMode` (`Clamp`, `Loop`, `PingPong`), hierarchical `SubSequenceResolver` with exact rational `i128` timebase conversion and cycle detection, document-owned `PreviewWorkspace` leases, and anti-ABA branch-safe `HistoryStack` Undo/Redo (`jump_to`).
- **Compiled & Parallel Runtime Evaluation**: Ownership-first `CompiledCurveBatch` (64 B cache-line `CachedSpan` + L1-tiled blending + animated `LayerCurveRequest` + live `ReadView`), `CompiledQuatBatch`, `CompiledGroupBatch` (shared-axis deduplication), and opt-in Rayon `ShardedCurveBatch` / `ShardedQuatBatch` with bitwise parity across shard counts.
- **Compact Binary & Industry Interchange**: Zero-dependency `#![no_std]` `.dsbin` v2 binary archive with v1 compatibility (CRC-32 framing, sparse generation high-water marks, `DecodeLimits` peak-memory and validation-work budgets), zero-new-dependency glTF 2.0 `CUBICSPLINE` round-trip (`dopesheet::gltf`), and OpenTimelineIO JSON including `LinearTimeWarp.1`, `FreezeFrame.1`, and nested `Stack.1` bundles (`dopesheet::otio`).
- **Multi-View Studio UI & Cross-Language ABIs**: Flagship adapters for Dear ImGui (`dopesheet-imgui`) and pure-Rust `egui` (`dopesheet-egui`) with synchronized `MultiViewHost` panes, Inspector, History panel, Outliner filtering/reordering, and `ClipContentPainter` hooks; strict C99 ABI (`dopesheet-ffi`, `include/dopesheet.h`) and JS-owned typed-array WebAssembly bindings (`dopesheet-wasm`) powering a zero-bundler 100k-key HTML5 Canvas2D playground (`examples/web-playground/`).

---

## Workspace Crates

| Crate | Purpose | Features | `no_std` | WASM | MSRV |
|---|---|---|:-:|:-:|:-:|
| [`dopesheet-core`](crates/dopesheet-core) | Headless runtime & authoring kernel | `eval`, `binary`, `edit` *(default)*, `std` *(default)*, `serde` | Yes (`+ alloc`) | Yes | `1.88` |
| [`dopesheet`](crates/dopesheet) | Ergonomic facade, workspaces, glTF 2.0, OTIO, Rayon shards | `eval`, `binary`, `edit` *(default)*, `std` *(default)*, `serde`, `gltf`, `otio`, `parallel` | Yes (no `std`) | Yes (no `parallel`) | `1.88` |
| [`dopesheet-imgui`](crates/dopesheet-imgui) | Dear ImGui Pro widget suite (`dear-imgui-rs 0.24`) & WGPU studio | `dear-imgui-rs` | No | — | `1.97.1` |
| [`dopesheet-egui`](crates/dopesheet-egui) | Pure-Rust `egui 0.38` Pro Studio (`#![forbid(unsafe_code)]`) | `egui` | No | Yes | `1.95` |
| [`dopesheet-ffi`](crates/dopesheet-ffi) | C99 ABI (`cdylib`/`staticlib`/`rlib`, `include/dopesheet.h`, TLS errors) | `eval`, `binary` | No | — | `1.88` |
| [`dopesheet-wasm`](crates/dopesheet-wasm) | JS-owned typed-array WASM bridge for `examples/web-playground` | `wasm-bindgen`, `js-sys` | No | Yes | `1.88` |
| [`dopesheet-bench`](crates/dopesheet-bench) | 8-suite Criterion harness (179 cases), `0 B` gates & soak suite *(unpublished)* | `criterion`, `allocation-counter` | No | — | `1.88` |

Standalone companions (excluded from the main workspace): [`examples/web-playground/`](examples/web-playground/README.md) (100k-key zero-bundler Canvas2D app) and [`fuzz/`](fuzz/README.md) (5 `cargo-fuzz` libFuzzer targets).

---

## Architecture

```mermaid
flowchart TB
    subgraph Core["dopesheet-core (#![no_std] + alloc, #![forbid(unsafe_code)], wasm32)"]
        direction TB
        subgraph Eval["eval + binary (Slim Game Runtime, MSRV 1.88)"]
            Time["time: Tick(i64), TickReal(Q64.64), FrameRate, TempoMap, TimeSigMap"]
            Id["id: Generational SlotArena + Runtime InstanceId"]
            Model["model: TimelineDoc, SoA Curve/Quat/Discrete/Clip/Marker, Modifiers, Loops"]
            Curve["curve: Monotonic Bezier, RTSAFE, AutoClamped/C2, Easing, Quat Squad/Hermite"]
            Runtime["eval: Immutable plans, PlaybackScratch, batches, nested sequences, clips, events"]
            Binary["binary: .dsbin v2, v1 migration, CRC-32, DecodeLimits"]
        end
        subgraph Edit["edit (Default Authoring Kernel, MSRV 1.88)"]
            Process["curve::process & interaction::ops (Bake, Simplify, Smooth, SoftSelect, Clipboard)"]
            Ruler["time::ruler & model::envelope (3-tier RulerSolver, Lazy 4-ary M4 Pyramid)"]
            NLE["nle & transaction (Two-Phase NLE Solvers, Branch-Safe EditDelta & History)"]
            Interact["interaction & view (MultiViewHost, TrackFilter, PreviewWorkspace, 0-B Snapshot)"]
        end
        Edit --> Eval
    end

    subgraph Facade["dopesheet (Facade Crate, MSRV 1.88)"]
        WS["DopesheetWorkspace, MultiViewHost & format"]
        IO["gltf (glTF 2.0 CUBICSPLINE) & otio (OTIO + Stack.1)"]
        Par["parallel (ShardedCurveBatch / ShardedQuatBatch via Rayon)"]
    end

    subgraph Adapters["Renderer Adapters & Cross-Language ABIs"]
        ImGui["dopesheet-imgui (dear-imgui-rs 0.24 WGPU Studio)"]
        Egui["dopesheet-egui (egui 0.38 Pure-Rust Studio)"]
        FFI["dopesheet-ffi (C99 ABI, include/dopesheet.h)"]
        WASM["dopesheet-wasm + examples/web-playground (100k-key Canvas2D)"]
    end

    Facade --> Core
    ImGui --> Facade
    Egui --> Facade
    FFI --> Core
    WASM --> Facade
```

---

## Quick Start

### 1. Slim Runtime Evaluation (`dopesheet-core`, `no_std + alloc`)

```toml
[dependencies]
dopesheet-core = { version = "0.5", default-features = false, features = ["eval", "binary"] }
```

```rust
use dopesheet_core::curve::{Interpolation, KeyTangent};
use dopesheet_core::eval::{BlendMode, CompiledCurveBatch, CurveEvalRequest};
use dopesheet_core::model::{CurveKey, CurveTrack, TimelineDoc, TrackKind};
use dopesheet_core::{DocId, FLICKS_PER_SECOND, Tick, TickReal};

let mut doc = TimelineDoc::new(DocId(1));
let mut curve = CurveTrack::default();
let linear = KeyTangent {
    interpolation: Interpolation::Linear,
    ..KeyTangent::default()
};
curve.insert_key(CurveKey::new(Tick(0), 0.0, linear)).unwrap();
curve
    .insert_key(CurveKey::new(Tick(FLICKS_PER_SECOND), 10.0, linear))
    .unwrap();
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

### 2. Authoring Workspace, `.dsbin` Archive & OTIO/glTF Interchange

```toml
[dependencies]
dopesheet = { version = "0.5", features = ["edit", "binary", "gltf", "otio", "parallel"] }
```

```rust
use dopesheet::binary::{decode_doc, encode_doc};
use dopesheet::otio::export_otio_json;
use dopesheet::view::Viewport2D;
use dopesheet::{DocId, DopesheetWorkspace};

let mut ws = DopesheetWorkspace::new(DocId(1), Viewport2D::default());
let _snapshot = ws.rebuild_snapshot().unwrap();
let archive = encode_doc(ws.doc()).unwrap();
let _restored = decode_doc(&archive).unwrap();
let (_otio_json, _report) = export_otio_json(ws.doc()).unwrap();
```

### 3. Run the Interactive Studios, Web Playground & C99 Smoke Test

```sh
# Dear ImGui WGPU Studio (interactive or deterministic 1440x900 offscreen screenshot)
cargo run -p dopesheet-imgui --example studio --release
cargo run -p dopesheet-imgui --example studio --release -- --mode split --ruler musical --screenshot studio.png

# Pure-Rust egui Studio (offscreen software-rasterized preview)
cargo run -p dopesheet-egui --example egui_studio --release

# Zero-bundler 100k-key HTML5 Canvas2D WASM Playground
cargo build -p dopesheet-wasm --target wasm32-unknown-unknown --release
wasm-bindgen --target web --out-dir examples/web-playground/pkg target/wasm32-unknown-unknown/release/dopesheet_wasm.wasm
python3 -m http.server 8080 --directory examples/web-playground

# Strict C99 FFI smoke test (Linux example; see crates/dopesheet-ffi/README.md for Windows)
cargo build -p dopesheet-ffi
gcc -std=c99 -pedantic-errors -Wall -Wextra -Werror \
  -I crates/dopesheet-ffi/include crates/dopesheet-ffi/tests/c99_smoke.c \
  -L target/debug -ldopesheet_ffi -lm -Wl,-rpath,'$ORIGIN' -o target/debug/c99_smoke
./target/debug/c99_smoke
```

---

## Performance & Verification

The v0.4.0 development run measured a single-key Live update on a 100,000-key curve at **22.58 ns and 0 B**. Preparing, publishing and recording the edit took **689.88 ns and 5,012 B**. Rebuilding 16,384 grouped rows took **128.39 µs** and querying a 40-row window took **11.36 ns**, both at **0 B**. The report includes the full measurement conditions, confidence intervals and commands for enumerating all 179 cases. [Benchmark report](docs/BENCHMARKS.md)

### Historical v0.1.0 release medians

The following measurements and hardening results were recorded for v0.1.0 on a desktop x86-64 CPU.

| Workload | Median | Throughput / Notes | Heap Alloc |
|---|---:|---|---:|
| `eval_span_at_real` (`Linear` / `CubicBezier` 1/3 / RTSAFE) | **3.9 ns / 6.9 ns / 63.5 ns** | Exact monotonic Bezier (`1e-12` IVT) | `0 B` |
| `CompiledCurveBatch` 16,384 shared / distinct tracks | **6.99 µs / 161.1 µs** | **2.34 G / 101.7 M ch/s** (64 B `CachedSpan`) | `0 B` |
| `ShardedCurveBatch` 65,536 distinct tracks (16 shards) | **1.05 ms** | **62.2 M ch/s** (`5.55×` vs `5.86 ms` 1T) | `0 B` (warm pool) |
| `CompiledQuatBatch` 1,024 distinct (`CubicHermite` / `Squad`) | **10.1 µs / 72.8 µs** | **101.4 / 14.1 M quats/s** (`2.28×` vs cursors) | `0 B` |
| `ShardedQuatBatch` 16,384 distinct Squad tracks (16 shards) | **274.6 µs** | **59.7 M quats/s** (`4.09×` vs `1.12 ms` 1T) | `0 B` (warm pool) |
| `CompiledGroupBatch` 1,024 `Euler -> Quat` (64 shared / 3,072 indep.) | **11.3 µs / 32.6 µs** | **91.0 / 31.4 M groups/s** (`2.89×` axis dedup) | `0 B` |
| `LayerCurveRequest` (4,096 anim weights) / `evaluate_view` (Live) | **29.8 µs / 9.1 µs** | **137 M / 451 M ch/s** | `0 B` |
| `SubSequenceResolver` 4-level nested crossfade + events | **9.1 µs** | Exact rational `i128` timebase + cycle guard | — |
| `CurveEnvelopeTree` cold build / warm query (100k keys) | **594 µs / 7.6 µs** | **168 M keys/s** cold (`6.65 ms` on 1M keys) | `0 B` |
| `build_view_snapshot` Split view on 100k-key M4 mocap | **1.34–3.63 ms** | **`644 µs`** native WGPU / **`1.20 ms`** WASM | `0 B` |
| `simplify_curve_bezier` (`StandardThird`, 100,000 keys) | **60.2 ms** | **1.66 M keys/s**, closed-form 2×2 fit | — |
| `.dsbin` v1 encode / validated decode (100,000 keys) | **10.7 ms / 12.1 ms** | **`4.05×` smaller** (`5.8 MB` vs `23.5 MB` JSON) | — |
| `dopesheet::gltf` 64-joint `CUBICSPLINE` export / import | **3.92 ms / 11.35 ms** | **5.87 M / 2.03 M elems/s**, zero new deps | — |
| `dopesheet-ffi` 16,384-ch C99 batch / 8-thread concurrent | **181.8 µs / 1.24 M fps** | **`1.12×`** vs pure Rust (`162.3 µs`) | `0 B` |

### Historical v0.1.0 verification

- **Industrial Soak Suite** (`--release -- --ignored`): 1,000,000-key end-to-end pipeline (`bit_exact`, `0 B` snapshot), 65,536-track × 20 hot recompiles, 10,000-step randomized edit/undo/preview state machine (`172k steps/s`, `bit_exact`), 10,000 adversarial parser bombs (`0` panics), and 8-thread × 50,000-frame C99 FFI concurrency (`bit_exact`).
- **ASan Fuzzing** ([`fuzz/`](fuzz/README.md)): **4,668,586** coverage-guided libFuzzer + ASan executions across `dsbin_decode`, `gltf_import`, `otio_import`, `curve_simplify`, and `nle_ops` with **0 crashes and 0 invariant violations**.
- **Miri**: All **7/7** `dopesheet-ffi` unit and multithreaded/aliasing/lifecycle stress tests pass under `-Zmiri-strict-provenance -Zmiri-tree-borrows` with **0 UB, 0 data races, and 0 memory leaks**.

---

## Documentation & Architecture Decision Records

- System overview: [`ARCHITECTURE.md`](ARCHITECTURE.md)
- Benchmark suite & verification report: [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md)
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
