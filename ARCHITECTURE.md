# Dopesheet Architecture

`dopesheet` is a pure-Rust (`no_std + alloc`, `#![forbid(unsafe_code)]`, `wasm32-unknown-unknown`) headless sequencer, dope sheet, and F-Curve curve-editor engine built for 240 Hz multi-view authoring, zero-allocation game-engine runtime playback, interchange (`.dsbin` / glTF 2.0 / OTIO), C99 FFI embedding, and zero-bundler WebAssembly studio playback.

## Subsystem Boundaries

```text
+---------------------------------------------------------------------------------+
|  dopesheet-core  (#![no_std] + alloc, #![forbid(unsafe_code)], 0 UI/thread deps)|
|                                                                                 |
|  [feature = "eval"]  (Slim shipping runtime profile)                            |
|  - `time`   : Tick(i64), TickRange, TickReal(Q64.64), FrameRate, TempoMap,      |
|               TimeSigMap                                                        |
|  - `id`     : Anti-ABA Generational SlotId + Runtime InstanceId                 |
|  - `model`  : TimelineDoc, TrackTree, SoA CurveTrack (+ CurveModifier stack),   |
|               QuatTrack (+ lazy CubicHermite derivatives), ClipTrack (+ Loop /  |
|               PingPong), DiscreteTrack, MarkerTrack, ChannelGroup, serde DTOs   |
|  - `curve`  : correct_bezpart, RTSAFE Newton-Bisection, AutoClamped,            |
|               segmented AutoSmoothC2, Easing, i128 extrapolation, Quat Squad /  |
|               CubicHermite, CurveModifier (Stepped/Noise/Wave/Limits)           |
|  - `eval`   : EvalCursor, CompiledCurveBatch (+ LayerCurveRequest + ReadView),  |
|               CompiledQuatBatch, CompiledGroupBatch, SubSequenceResolver,       |
|               sample_clips (prefix-max + loop/warp), sample_events_interval     |
|                                                                                 |
|  [feature = "binary"]  (Zero-dep compact runtime & editable `.dsbin` v1)        |
|  - `binary` : CRC-32 framed binary archive preserving sparse live-slot          |
|               `max_generation` marks under `DecodeLimits` peak-RAM/work budgets |
|                                                                                 |
|  [feature = "edit"]  (Default authoring & projection profile)                   |
|  - `time::ruler` : 3-tier smooth adaptive RulerSolver (Sec/Frame/SMPTE/Music)   |
|  - `curve::process`: bake, resample, Bezier simplify, C2 smooth, clean keys     |
|  - `model::envelope`: Lazy 4-ary M4 CurveEnvelopeTree (analytic modifier bounds)|
|  - `nle`         : Two-phase feasibility + deterministic structural EditPlan    |
|  - `transaction` : Branch-safe EditDelta (`ReplaceCurveRange`, `MoveTrack`),    |
|                    `EditOutcome::NoChange`, `HistoryStack::jump_to`             |
|  - `interaction` : TimelineSession, PreviewWorkspace leases (+ ephemeral drag), |
|                    SoftSelection, Clipboard/Mirror/Quantize/Breakdown, HitTest  |
|  - `view`        : Viewport2D, MultiViewHost, TrackFilter, 0-B ViewSnapshot     |
+----------------------------------------+----------------------------------------+
                                         |
        +--------------------------------+--------------------------------+
        v                                v                                v
+------------------------------+ +------------------------------+ +------------------------------+
|  dopesheet (Facade Crate)    | |  Thin Studio UI Adapters     | |  Native & Web ABI Crates     |
|  - Re-exports dopesheet-core | |  - `dopesheet-imgui`         | |  - `dopesheet-ffi` (C99 ABI, |
|  - `DopesheetWorkspace`      | |    (dear-imgui-rs 0.24 WGPU) | |    `include/dopesheet.h`)    |
|  - `format` (shared readouts)| |  - `dopesheet-egui`          | |  - `dopesheet-wasm` (JS-owned|
|  - `gltf` (glTF 2.0 I/O)     | |    (egui 0.38, MSRV 1.95)    | |    typed-array bridge)       |
|  - `otio` (OTIO + Stack.1)   | |  - Custom engines / Bevy ... | |  - `examples/web-playground` |
|  - `parallel` (Rayon shards) | |                              | |    (100k-key Canvas2D app)   |
+------------------------------+ +------------------------------+ +------------------------------+
```

## Core Ownership & Lifecycle Contracts

1. **Single Authoritative Document + Document-Owned Preview (`ADR-0003`)**:
   - `TimelineDoc` owns committed canonical tracks, clips, markers, and an optional pre-allocated `PreviewWorkspace`.
   - `MultiViewHost` owns panes by `SessionId` and advances shared playback once per frame. `TimelineEditor` borrows a pane or single-view workspace. `reload_doc` preserves pane IDs, preferences and snapshot capacity while resetting history, transport and transient interaction state.
   - `EditPolicy::ReadOnly` preserves selection, navigation and playback. `InputChanges` records actual effects, and `captured_button` reports the final capture state. After publication, `SelectionRemap::replaced_keys` follows disappeared identities in every pane. `initiating_view` redirects only the origin when a duplicate or paste leaves the source alive.
   - `Live` gestures (including soft-selection drags and blank-tick ephemeral scrubbing) mutate only `PreviewWorkspace` via short `&mut TimelineDoc` calls; readers explicitly choose `ReadView::Committed` or `ReadView::Preview(lease_id)` (or `ReadView::ActivePreview`).
   - Any committed mutation or host Undo invalidates active leases first, preventing stale `Cancel` rollbacks from clobbering host edits.
2. **Strict Separation of Gesture Keys vs. Projected Eval Spans (`ADR-0002`, `ADR-0003`, `ADR-0005`)**:
   - Coincident keys created while box-scaling through `0.0` retain all `KeyId`s in `PreviewWorkspace`'s gesture buffer while projecting into a strictly increasing (`t[i] < t[i+1]`) eval view shared identically by 3D eval, GraphEditor, DopeSheet, and M4 envelopes.
   - Offline curve processing (`bake_curve`, `resample_curve`, `simplify_curve_bezier`, `smooth_curve`, `clean_redundant_keys`) and bulk authoring ops commit atomically via `EditOp::ReplaceCurveRange`, returning `EditOutcome::NoChange` without clearing Redo on genuine no-ops.
3. **Branch-Safe Atomic Transactions & Runtime Identity (`ADR-0003`, `ADR-0006`)**:
   - `DocumentStamp { instance_id, doc_id, history_head }` binds leases, deltas, plans, proposals, history and sessions. `apply_delta` validates identity even for empty input. `EditOutcome<T>::NoChange` leaves history, Redo, revisions and peer leases intact.
   - `DocumentRevisions` tracks structure, data and timebase publication watermarks. `ViewRevisions` tracks viewport, visibility, selection, playhead and overlays. `project_track_rows` supplies a filtered hierarchy in any view mode. With unchanged dependencies, `update_view_snapshot` moves the playhead in O(1) and allocates 0 B.
   - `TimelineDoc` carries a process-unique runtime `InstanceId`; compiled batches (`CompiledCurveBatch`, `CompiledQuatBatch`, `CompiledGroupBatch`, `ShardedCurveBatch`, `ShardedQuatBatch`) validate `(InstanceId, doc_id, history_head, publish_rev)` in $O(1)$ before reusing cached spans.
4. **Transactional Two-Phase NLE, Loops, Composition & Spike-Exact Visualization (`ADR-0004`, `ADR-0006`)**:
   - `move_feasibility` and `plan_move` share the NLE boundary search with other clip edits. NLE operators validate unified clip source maps `phi(u)` (including interior warp extrema, loop/ping-pong source folds, and crossfade handle margins), link groups, and spanning-clip policies to emit a deterministic structural `EditPlan` with explicit `ClipId` and `LinkGroupId` maps.
   - `CurveModifier` stacks (`Stepped`, `Noise`, `Wave`, `Limits`) compose cleanly onto scalar curves while preserving conservative analytic M4 envelope bounds (`CurveEnvelopeTree`) and excluding modifier noise from `ClipTimeWarp::Curve`.
   - `SubSequenceResolver` evaluates nested sequences with exact rational `i128` timebase conversion, ancestor-only cycle checks, separate-branch crossfade blending, and interval child event propagation.
5. **Bounded Binary Persistence & Explicit FFI/WASM ABI Contracts (`ADR-0007`, `ADR-0008`)**:
   - `.dsbin` v1 enforces CRC-32 framing, sparse `max_generation` preservation, and `DecodeLimits` peak-RAM/work budgets with `try_reserve_exact`.
   - `dopesheet-ffi` isolates all `unsafe` code behind explicit C99 ownership/aliasing/concurrency/`panic=unwind` contracts, rejecting partially overlapping `base`/`out` buffers while safely supporting exact in-place mode.
   - `dopesheet-wasm` copies snapshots into JS-owned reusable `Float32Array`/`Uint32Array` buffers with exact `u32` generational IDs and `i64` ticks, avoiding linear-memory UAF views.

## Non-Goals

- Audio/video decoding, DSP mixing, 3D FK/IK solving, font shaping, OS clocks, background threads, and UI toolkit widgets live strictly outside `dopesheet-core`.
