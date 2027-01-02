# Dopesheet

**A pure-Rust (`#![no_std]` + `alloc`, `#![forbid(unsafe_code)]`, `wasm32-unknown-unknown`) headless nonlinear timeline sequencer, dope sheet, and F-Curve curve-editor engine** built for 240 Hz multi-view authoring, zero-allocation game-engine runtime playback, and cross-frontend Studio parity.

- **Renderer-agnostic kernel & studio SSOT**: `dopesheet-core` and `dopesheet::studio` both compile under `#![no_std]` + `alloc` with `#![forbid(unsafe_code)]` and zero UI, GPU, threading, async, ambient-clock, math-framework, or copyleft dependencies (enforced in CI).
- **Zero-allocation hot paths**: pre-warmed scalar/quaternion/group compiled batches, Rayon sharded batches (on a warmed pool), clip/event/motion-path sampling, adaptive rulers, live drag/sculpt/`LiveReflow` previews, and `TimelineViewSnapshot` projection allocate **`0 B`** on the Rust heap.
- **Verification**: 184 Criterion benchmarks across 8 suites, 30 Release `0 B` / bounded-memory allocation gates, a million-key pipeline, 10,000-step edit and parser soaks, strengthened `.dsbin` round-trip fuzzing, Miri Strict Provenance checks, and concurrent C99 playback.

---

## v0.8 Flagship Highlights

- **Advanced Curve Editor & Keyframe Authoring**: Sparse `KeyframeType` side-table (`Keyframe`, `Breakdown`, `Extreme`, `Jitter`, `MovingHold`) with `TrackChangeMask::KEY_METADATA` bypassing `CurveEnvelopeTree` invalidation and curve re-tessellation (`0 B`); `TangentFlags` weighted vs. non-weighted tangents with unified monotone validation (`KeyTangent == 40 B`); live `CurveSculpt` (`PushPull`, `BreakdownSelection`, `BlendToNeighbor`, `BlendToDefault` at `0 B` Live / `< 64 KiB` commit); mathematically exact `plan_euler_filter` (lossless per-axis unwrap + aligned 3-axis quaternion-verified branch flip); `ExtrapolationVisibility`, session `GhostCurveBank` overlay (`0 B` toggle, zero `static_content`/`storage` bump) + Undo-able restore; pane-local curve pinning & `CurveIsolationMode` (`Styles`-only `DimUnpinned` at `0 B`); extended `PasteOptions`.
- **Complete 7-Tool NLE Suite, Live TimeWarp & Multi-Host `SequenceWorkspace`**: All 7 tools (`Select`, `Trim`, `Roll`, `Ripple`, `Razor`, `Slip`, `Slide`), `RippleDelete`, and `InsertGap` with linked-closure drafts, `0 B` `Slip`/`Slide` `LiveReflow`, interaction-only `Razor` hover preview (`0 B`), and non-consuming `CommitPolicy::External` clip freeze. Live post-tangent-solve `ClipTimeWarp::Curve` validation prevents interior Bézier source-bound overshoot during drag. Multi-host `SequenceWorkspace` gives every nested `DocId` its own complete `MultiViewHost` (preserving history, pending commits, and clocks across all 4 `CommitPolicy × HistoryPolicy` combos) with DAG `InstancePathId`, zero-drift unmoved-playhead pop, rational `ParentTimeMap`, and dimmed `context_range` curtains.
- **Multi-Type Tracks, Range Markers & Outliner Ergonomics**: `ChannelGroup::ColorRgba` HDR gradient ramp strips (`0 B` live channel drag), `DiscreteKind::{Opaque, Bool, Enum, String}` + Undo-able `PayloadMetaTable` state bands & sticky `SnapshotTextPool` labels (`0 B`), `QuatTrack` Graph Editor (`ComponentsXyzw`, `AngularVelocityDeg`/`Rad`, `±q` discontinuity badges, Undo-able `plan_align_quat_hemispheres`), `0 B` `sample_motion_path_2d`, `TrackFlags::RULER_PINNED` overlap-stacked section ribbons + `MarkerEdge` trimming, Outliner inline rename (`F2`), structured filter chips with UTF-8 `name_match` ranges, and `Tab` region focus traversal.
- **Consolidated `dopesheet::studio` & WASM Schema 5 (`0..=87`, 88 Buffers)**: All Studio state machines (`ToolbarState`, `BreadcrumbBarModel`, `ViewportBarsController`, `InlineRenameState`, `FilterChipState`, `StudioFocusRing`, `CompoundEditSession`, `ContextMenuModel::execute_action`, `TimelinePalette`) live in `#![no_std] + alloc` `dopesheet::studio` shared across `dopesheet-egui`, `dopesheet-imgui`, and `dopesheet-wasm` / `web-playground`. WASM Schema 5 exposes 88 typed-array buffers (`buffer_count() == 88`) plus a `serde`-free low-frequency panel JSON bridge with `DocumentStamp`/`HistoryJumpStamp` validation.
- **Lossless `.dsbin` v2 Tags `5/6/7`**: Required singleton sections `KEY_TYPES` (Tag 5), `TANGENT_FLAGS` (Tag 6), and `DISCRETE_META` (Tag 7) keep backward-compatible v1/legacy reads (`Aligned | Free -> WEIGHTED`), strict v1 downgrade rejection, and bounded `DecodeLimits` enforcement without changing the C99 `DsDecodeLimits` ABI.

> Building a custom engine, GPU curve renderer, or web studio? Start with the [**Host Integration Best Practices Guide**](docs/HOST_INTEGRATION.md).

## Core Capabilities

- **Exact Canonical Time & Musical Maps**: Integer Flicks (`Tick(i64)`, default `705_600_000` ticks/s dividing 24–240 Hz, 44.1–192 kHz audio, and NTSC 23.976/29.97/59.94 fps exactly), limb-safe `TickReal` (`Q64.64`) with wide `i128` ratios, segmented variable-BPM `TempoMap` ramps, rational `TimeSigMap` meters, drop-frame SMPTE timecode, and a 3-tier `C0`-continuous `RulerSolver`.
- **Production F-Curves, Processing & Modifiers**: Monotonic 2D cubic Beziers with weighted/non-weighted `TangentFlags`, bounded RTSAFE Newton-Bisection inversion, `AutoClamped` & `AutoSmoothC2` tangent solvers, Blender-compatible easing families, wide-`i128` extrapolation, offline curve processing (`bake`, `resample`, closed-form & weighted Bezier `simplify`, `smooth`, `clean`), bulk authoring & sculpt ops (`CurveSculpt`, `plan_euler_filter`, `KeyClipboard`, `Mirror`, `Quantize`, `Breakdown`, `SoftSelection`), non-destructive `CurveModifier` stacks (`Stepped`, `Noise`, `Wave`, `Limits`) with conservative analytic M4 bounds, `Quat` Slerp / Squad / native lazy `CubicHermite`, and `sample_motion_path_2d`.
- **Transactional NLE, Loops & Sub-Sequences**: Two-phase connected feasibility (`EditFeasibility`) and deterministic `EditPlan` across `Trim`, `Roll`, `Slip`, `Slide`, `Split`, `Razor`, `Ripple` (`AutoSplit`), `Overwrite`, `Insert`, `InsertGap`, and `RippleDelete`, single-authority crossfades, live TimeWarp validation, half-open `ClipLoopMode` (`Clamp`, `Loop`, `PingPong`), hierarchical `SubSequenceResolver` + multi-host `SequenceWorkspace` drill-in, document-owned `PreviewWorkspace` leases, and branch-safe `HistoryStack` / external `TimelineUndoRecord`.
- **Compiled & Parallel Runtime Evaluation**: Ownership-first `CompiledCurveBatch` (64 B cache-line `CachedSpan` + L1-tiled blending + animated `LayerCurveRequest` + live `ReadView`), `CompiledQuatBatch`, `CompiledGroupBatch` (shared-axis deduplication), immutable `Compiled*Plan` + per-reader `PlaybackScratch`, and opt-in Rayon `ShardedCurveBatch` / `ShardedQuatBatch` with bitwise parity across shard counts.
- **Compact Binary & Industry Interchange**: Zero-dependency `#![no_std]` `.dsbin` v2 binary archive (Tags `1..=7`) with v1 compatibility, CRC-32 framing, sparse generation high-water marks, and `DecodeLimits` peak-memory/work budgets; zero-new-dependency glTF 2.0 `CUBICSPLINE` round-trip (`dopesheet::gltf`); OpenTimelineIO JSON including `LinearTimeWarp.1`, `FreezeFrame.1`, and nested `Stack.1` bundles (`dopesheet::otio`).
- **Multi-View Studio UI & Cross-Language ABIs**: Flagship adapters for Dear ImGui (`dopesheet-imgui`) and pure-Rust `egui` (`dopesheet-egui`) backed by `dopesheet::studio`, strict C99 ABI (`dopesheet-ffi`, `include/dopesheet.h`), and JS-owned typed-array WebAssembly bindings (`dopesheet-wasm` Schema 5) powering a zero-bundler 3-column 100k-key HTML5 Canvas2D Studio (`examples/web-playground/`).

---

## Workspace Crates

| Crate | Purpose | Features | `no_std` | WASM | MSRV |
|---|---|---|:-:|:-:|:-:|
| [`dopesheet-core`](crates/dopesheet-core) | Headless runtime & authoring kernel | `eval`, `binary`, `edit` *(default)*, `nle` *(default)*, `std` *(default)*, `serde` | Yes (`+ alloc`) | Yes | `1.88` |
| [`dopesheet`](crates/dopesheet) | Ergonomic facade, workspaces, `SequenceWorkspace`, `studio` controllers, glTF 2.0, OTIO, Rayon shards | `eval`, `binary`, `edit` *(default)*, `nle` *(default)*, `std` *(default)*, `serde`, `gltf`, `otio`, `parallel` | Yes (no `std`) | Yes (no `parallel`) | `1.88` |
| [`dopesheet-imgui`](crates/dopesheet-imgui) | Dear ImGui Pro widget suite (`dear-imgui-rs 0.24`) & WGPU studio | `dear-imgui-rs` | No | — | `1.97.1` |
| [`dopesheet-egui`](crates/dopesheet-egui) | Pure-Rust `egui 0.38` Pro Studio (`#![forbid(unsafe_code)]`) | `egui` | No | Yes | `1.95` |
| [`dopesheet-ffi`](crates/dopesheet-ffi) | C99 ABI (`cdylib`/`staticlib`/`rlib`, `include/dopesheet.h`, TLS errors) | `eval`, `binary` | No | — | `1.88` |
| [`dopesheet-wasm`](crates/dopesheet-wasm) | JS-owned Schema 5 WASM bridge (88 buffers `0..=87`, partial `dirty_ranges`, serde-free panel bridge) | `nle` *(default)*, `binary` *(default)*, `demo` *(default)* | No | Yes | `1.88` |
| [`dopesheet-bench`](crates/dopesheet-bench) | 8-suite Criterion harness (184 cases), 30 Release `0 B` / bounded-memory gates & soak suite *(unpublished)* | `criterion`, `allocation-counter` | No | — | `1.88` |

Standalone companions (excluded from the main workspace): [`examples/web-playground/`](examples/web-playground/README.md) (100k-key zero-bundler 3-column Canvas2D Studio) and [`fuzz/`](fuzz/README.md) (5 `cargo-fuzz` libFuzzer targets).

---

## Architecture

```mermaid
flowchart TB
    subgraph Core["dopesheet-core (#![no_std] + alloc, #![forbid(unsafe_code)], wasm32)"]
        direction TB
        subgraph Eval["eval + binary (Slim Game Runtime, MSRV 1.88)"]
            Time["time: Tick(i64), TickReal(Q64.64), FrameRate, TempoMap, TimeSigMap"]
            Id["id: Generational SlotArena + Runtime InstanceId"]
            Model["model: TimelineDoc, SoA Curve/Quat/Discrete/Clip/Marker, KeyframeType, PayloadMetaTable, Modifiers, Loops"]
            Curve["curve: Weighted/Non-Weighted Bezier, RTSAFE, AutoClamped/C2, Easing, Quat Squad/Hermite"]
            Runtime["eval: Immutable plans, PlaybackScratch, batches, nested sequences, clips, events, motion_path_2d"]
            Binary["binary: .dsbin v2 Tags 1..=7, v1 migration, CRC-32, DecodeLimits"]
        end
        subgraph Edit["edit (Curve & DopeSheet Authoring Kernel, MSRV 1.88)"]
            Process["curve::process & ops (CurveSculpt, plan_euler_filter, SoftSelect, Clipboard, PasteOptions)"]
            Ruler["time::ruler & model::envelope (3-tier RulerSolver, Lazy 4-ary M4 Pyramid, KEY_METADATA bypass)"]
            Tx["transaction (PreparedEdit, TimelineUndoRecord, Branch-Safe History)"]
            Interact["interaction & view (InteractionSnapshot, GhostCurveBank, Isolation, ColorRgba, Discrete, Quat Graph, Ruler Ribbon)"]
        end
        subgraph NLE["nle (Default-On Optional NLE Solver)"]
            NleOps["7 NLE Tools, Live TimeWarp Validation, Structural EditPlan, External Clip Freeze & LiveReflow"]
        end
        NLE --> Edit
        Edit --> Eval
    end

    subgraph Facade["dopesheet (Facade Crate, MSRV 1.88)"]
        WS["DopesheetWorkspace, MultiViewHost, Multi-Host SequenceWorkspace"]
        Studio["studio (no_std+alloc SSOT: Toolbar, Breadcrumb, Outliner, Inspector, CompoundEditSession, ContextMenu, FocusRing)"]
        IO["gltf (glTF 2.0 CUBICSPLINE) & otio (OTIO + Stack.1)"]
        Par["parallel (ShardedCurveBatch / ShardedQuatBatch via Rayon)"]
    end

    subgraph Adapters["Renderer Adapters & Cross-Language ABIs"]
        ImGui["dopesheet-imgui (dear-imgui-rs 0.24 WGPU Studio, show_into, PlaybackDrive)"]
        Egui["dopesheet-egui (egui 0.38 Pure-Rust Studio, Batched Mesh, show_into)"]
        FFI["dopesheet-ffi (C99 ABI v1, include/dopesheet.h)"]
        WASM["dopesheet-wasm Schema 5 + examples/web-playground (88 Buffers 0..=87, Partial Patches)"]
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
dopesheet-core = { version = "0.6", default-features = false, features = ["eval", "binary"] }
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

### 2. Custom Engine / GPU Curve Editor (External Undo + Layered Snapshots + M4 Envelope)

```toml
[dependencies]
# Omit "nle" for a leaner curve/dopesheet-only build while keeping .dsbin v2 lossless:
dopesheet = { version = "0.6", default-features = false, features = ["edit", "binary", "std"] }
```

```rust
use dopesheet::{
    CommitPolicy, DenseCurveOutput, DocId, EditDelta, HistoryPolicy, MultiViewHost,
    model::TrackKind, transaction::EditOp, view::Viewport2D,
};

let mut host = MultiViewHost::new(DocId(1));
host.set_commit_policy(CommitPolicy::External);
host.set_history_policy(HistoryPolicy::External);
let pane = host.create_pane(Viewport2D::default()).unwrap();
host.set_dense_curve_output(pane, DenseCurveOutput::Envelope).unwrap();

// Stage, approve, and embed the opaque TimelineUndoRecord into your engine Undo stack:
let delta = EditDelta::new(host.doc(), vec![EditOp::AddTrack { parent: None, kind: TrackKind::Group }]);
assert!(host.apply_edit(&delta, "Add group").unwrap().is_none());
let published = host.accept_pending().unwrap().unwrap();
let undone = host.try_replay_undo(published.undo.unwrap()).unwrap();
let _redone = host.try_replay_undo(undone.undo.unwrap()).unwrap();

// Retained 4-pass draw: static VBOs key on (snapshot_id, static_content, storage);
// hover/selection/handles live in snapshot.interaction at 0 B without touching static VBOs.
let update = host.update_snapshot_detailed(pane).unwrap();
let _static_key = (update.snapshot.layer_revisions.snapshot_id, update.snapshot.layer_revisions.static_content);
let _seek_rev = host.playhead_seek_revision(pane).unwrap();
```

### 3. Multi-Host Sub-Sequence Drill-In & Headless Studio Controllers

```rust
use dopesheet::studio::{BreadcrumbBarModel, StudioFocusRing, ToolbarState};
use dopesheet::view::Viewport2D;
use dopesheet::{DocId, SequenceWorkspace, TimelineDoc};

let mut seq = SequenceWorkspace::with_name(
    TimelineDoc::new(DocId(1)),
    "Master Sequence",
    Viewport2D::default(),
)
.unwrap();
let _child = seq
    .add_document_named(TimelineDoc::new(DocId(2)), "Shot A", Viewport2D::default())
    .unwrap();
let crumbs = BreadcrumbBarModel::from_nav_stack(seq.nav_stack());
let _toolbar = ToolbarState::from_session(seq.active_session().unwrap());
let mut focus = StudioFocusRing::new(crumbs.is_nested());
let _next_region = focus.next();
```

### 4. Run the Interactive Studios, Web Playground & C99 Smoke Test

```sh
# Dear ImGui WGPU Studio (interactive or deterministic 1440x900 offscreen screenshot)
cargo run -p dopesheet-imgui --example studio --release
cargo run -p dopesheet-imgui --example studio --release -- --mode split --ruler musical --screenshot studio.png

# Pure-Rust egui Studio (offscreen software-rasterized preview)
cargo run -p dopesheet-egui --example egui_studio --release

# Zero-bundler 100k-key HTML5 Canvas2D WASM Studio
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

The release allocation suite enforces **30 Release `0 B` / bounded-memory gates** across **184 Criterion benchmarks** (covering 10k-curve hover, `Razor` hover preview, `GhostCurveBank` toggles, `CurveIsolationMode::Off <-> DimUnpinned`, `KEY_METADATA` in-place updates without envelope invalidation, `ColorRgba` strips + live channel drags, `DiscreteTrack` state bands + text pool, `QuatTrack` Graph Editor modes + `±q` badges, `CurveSculpt` `LocalAuto` `PushPull`, `Slip`/`Slide` `LiveReflow`, `sample_motion_path_2d`, 100k-key M4 `Envelope`, 100k-key Local Live, and two-pane external Undo/Redo). [Benchmark report](docs/BENCHMARKS.md)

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

- **Host integration best practices**: [`docs/HOST_INTEGRATION.md`](docs/HOST_INTEGRATION.md)
- System overview: [`ARCHITECTURE.md`](ARCHITECTURE.md)
- Benchmark suite & verification report: [`docs/BENCHMARKS.md`](docs/BENCHMARKS.md)
- Release notes: [`CHANGELOG.md`](CHANGELOG.md)
- Architecture Decision Records:
  - [`ADR-0001`](docs/adr/0001-integer-flicks-tickreal-and-segmented-tempomap.md): Integer Flicks, `TickReal`, and Segmented `TempoMap`
  - [`ADR-0002`](docs/adr/0002-soa-curves-monotonic-bezier-and-rotation-manifolds.md): SoA Curves, Monotonic Beziers, `KeyframeType`, `TangentFlags`, and Rotation Manifolds
  - [`ADR-0003`](docs/adr/0003-document-preview-workspace-history-and-multi-view-sessions.md): Document `PreviewWorkspace`, Atomic History, Multi-View Sessions, and Multi-Host `SequenceWorkspace`
  - [`ADR-0004`](docs/adr/0004-transactional-nle-m4-envelopes-and-zero-alloc-projection.md): Transactional NLE, M4 Envelopes, Multi-Type Track Projection, and Zero-Alloc Projection
  - [`ADR-0005`](docs/adr/0005-curve-processing-and-authoring-ops.md): Curve Processing and Authoring Ops
  - [`ADR-0006`](docs/adr/0006-composition-modifiers-loops-hermite-and-instance-identity.md): Composition, Modifiers, Loops, Hermite Rotations, and Instance Identity
  - [`ADR-0007`](docs/adr/0007-dsbin-compact-binary-format.md): `.dsbin` Compact Binary Archive Format (v1 & v2 Tags `1..=7`)
  - [`ADR-0008`](docs/adr/0008-c99-ffi-and-wasm-abi-boundaries.md): C99 FFI and WASM Schema 5 ABI Boundaries
  - [`ADR-0009`](docs/adr/0009-headless-studio-controllers-and-cross-frontend-parity.md): Headless `dopesheet::studio` Controllers and Cross-Frontend Parity

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT License](LICENSE-MIT), at your option.
