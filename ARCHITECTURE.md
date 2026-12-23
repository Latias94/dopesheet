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
|  - `eval`   : EvalCursor, immutable curve/quat/group plans, PlaybackScratch,    |
|               EvalPolicy, CompiledSubSequencePlan, SubSequenceWorkspace,        |
|               sample_clips (prefix-max + loop/warp), sample_events_interval     |
|                                                                                 |
|  [feature = "binary"]  (Zero-dep `.dsbin` v2 archive and v1 migration)          |
|  - `binary` : CRC-32 framed binary archive preserving sparse live-slot          |
|               `max_generation` marks under `DecodeLimits` peak-RAM/work budgets |
|                                                                                 |
|  [feature = "edit"]  (Default authoring & projection profile)                   |
|  - `time::ruler` : 3-tier smooth adaptive RulerSolver (Sec/Frame/SMPTE/Music)   |
|  - `curve::process`: bake, resample, Bezier simplify, C2 smooth, clean keys     |
|  - `model::envelope`: Lazy 4-ary M4 CurveEnvelopeTree (analytic modifier bounds)|
|  - `nle`         : Two-phase feasibility + deterministic structural EditPlan    |
|  - `transaction` : EditDelta, PreparedEdit, sparse restore, HistoryLimits,      |
|                    `EditOutcome::NoChange`, `HistoryStack::jump_to`             |
|  - `interaction` : TimelineSession, PreviewWorkspace leases (+ ephemeral drag), |
|                    SoftSelection, Clipboard/Mirror/Quantize/Breakdown, HitTest  |
|  - `view`        : FilterWorkspace, ExpandedRowIndex, ProjectionDamage          |
+----------------------------------------+----------------------------------------+
                                         |
        +--------------------------------+--------------------------------+
        v                                v                                v
+------------------------------+ +------------------------------+ +------------------------------+
|  dopesheet (Facade Crate)    | |  Thin Studio UI Adapters     | |  Native & Web ABI Crates     |
|  - Re-exports dopesheet-core | |  - `dopesheet-imgui`         | |  - `dopesheet-ffi` (C99 ABI, |
|  - Workspace, MultiViewHost  | |    (dear-imgui-rs 0.24 WGPU) | |    `include/dopesheet.h`)    |
|  - `format` (shared readouts)| |  - `dopesheet-egui`          | |  - `dopesheet-wasm` (JS-owned|
|  - `gltf` (glTF 2.0 I/O)     | |    (egui 0.38, MSRV 1.95)    | |    typed-array bridge)       |
|  - `otio` (OTIO + Stack.1)   | |  - Custom engines / Bevy ... | |  - `examples/web-playground` |
|  - `parallel` (Rayon shards) | |                              | |    (100k-key Canvas2D app)   |
+------------------------------+ +------------------------------+ +------------------------------+
```

## Core Ownership & Lifecycle Contracts

1. **Single Authoritative Document + Document-Owned Preview (`ADR-0003`)**:
   - `TimelineDoc` owns committed canonical tracks, clips, markers, and an optional pre-allocated `PreviewWorkspace` covering `Curve`, `Quat`, `Discrete`, `Marker`, and `Clip` `LiveReflow` leases under one revision-bound model.
   - `MultiViewHost` owns panes by `SessionId`, a shared key clipboard, and advances shared playback once per frame. `TimelineEditor` borrows a pane or single-view workspace. `reload_doc` preserves pane IDs, preferences and snapshot capacity while resetting history, transport and transient interaction state; safe mutators (`mutate_viewport`, `set_view_mode`, `set_ruler_mode`, `set_retime_cage_enabled`, `set_row_height_policy`, `set_track_row_height`, `set_key_map`) enforce invariants and propagate linked-pane changes automatically.
   - `EditPolicy::ReadOnly` preserves selection, navigation and playback. `InputChanges` records actual effects (including `zoom_changed` and `scroll_changed`), `CaptureEffect` reports net pointer-capture transitions (preserving cross-pane cancellation releases until delivered), `CommitSummary` describes committed edits/Undo/Redo without host-side selection diffing, and `PendingAction` keeps controlled clipboard, commit proposal, NLE plan, and history actions mutually exclusive with explicit stamp, session, and `required_capabilities` guards. Data-driven `KeyMap` presets (`default`, `blender`, `maya`, `daw`), authoritative `PropertyEdit` planners, `SessionPreferences` (with `serde` persistence), `OutlinerCommand`, and `PaneQuery` provide zero-allocation host configuration and visibility queries. After publication, `SelectionRemap::replaced_keys` follows disappeared identities in every pane. `initiating_view` redirects only the origin when a duplicate or paste leaves the source alive.
   - `Live` gestures (including soft-selection drags, blank-tick ephemeral scrubbing, multi-track/Group summary drags, Retime Cage across all timed tracks, Marker body/edge drags, and Clip `LiveReflow`) mutate only `PreviewWorkspace` via short `&mut TimelineDoc` calls; readers explicitly choose `ReadView::Committed`, `ReadView::Preview(lease_id)`, or `ReadView::ActivePreview` across scalar, quaternion (`evaluate_quat_at_view`), clip/warp (`sample_clips_view`), and event (`sample_events_interval_view`) evaluators.
   - Local leases reuse track mirrors and transform selected keys in Begin order. All affected tracks stage changes before a Live update becomes visible. Committed mutations invalidate active leases before publication.
   - `EditCapabilities` controls which operations a session accepts. `PaneLinkPolicy` controls shared navigation, selection, visibility and preview following.
2. **Strict Separation of Gesture Keys vs. Projected Eval Spans (`ADR-0002`, `ADR-0003`, `ADR-0005`)**:
   - Coincident keys created while box-scaling through `0.0` (across Curve, Quat, and Discrete tracks) retain all `KeyId`s in `PreviewWorkspace`'s gesture buffer while projecting into a strictly increasing (`t[i] < t[i+1]`) eval view shared identically by 3D eval, GraphEditor, DopeSheet, and M4 envelopes.
   - Offline curve processing (`bake_curve`, `resample_curve`, `simplify_curve_bezier`, `smooth_curve`, `clean_redundant_keys`) and bulk authoring ops commit atomically via `EditOp::ReplaceCurveRange`, returning `EditOutcome::NoChange` without clearing Redo on genuine no-ops.
3. **Branch-Safe Atomic Transactions & Runtime Identity (`ADR-0003`, `ADR-0006`)**:
   - `DocumentStamp { instance_id, doc_id, history_head }` binds leases, deltas, plans, proposals, history and sessions. `apply_delta` validates identity even for empty input. `EditOutcome<T>::NoChange` leaves history, Redo, revisions and peer leases intact.
   - `prepare_lease` captures the publication and exact `PreviewStamp` (emitting sparse updates for collision-free, order-preserving Curve/Quat/Discrete edits). `publish_prepared` revalidates both before applying the staged `PreparedEdit`. Sparse `RestoreBatch` records support Undo, Redo, and O(1)-memory `HistoryStack::record_coalesced` (`CoalesceKey` + `break_coalescing`) under entry and estimated byte limits.
   - The facade's bounded `PublicationLog` (`VecDeque`-backed) supplies contiguous `PublicationChanges<'_>` to lagging panes. A gap forces a full rebuild. `DocumentRevisions` and `ViewRevisions` drive layer invalidation, while `TimelineViewSnapshot` exposes monotonic anti-ABA `LayerRevisions` (`snapshot_id`, `static_content`, `non_playhead`, `storage`, and per-layer counters), single-SSOT `visible_rows` across all three `ViewMode`s with variable row heights (`RowHeightPolicy::ByKind` + per-track overrides), `RowMetrics`, scroll-independent `VisibleTrackRow::{row_index, content_y_px}`, O(1) `RowPrimitiveRanges` and Graph `CurvePrimitiveRanges` slices, and optional `0 B` `SnapshotTextPool`. `TimeAxis`, `RowAxis<'_>`, and `ValueAxis` / `TrackValueAxis` / `ValueTickSolver` share exact coordinate transforms across viewport layout, hit testing, marquee selection, anchored row scaling, and `ScrollAlignment`. `update_view_snapshot` can advance a committed peer's preview identity without geometry work or move just the playhead in O(1). Detailed updates expose truthful `ProjectionDamage` (including `Layout` and `StorageRebased`). `HistoryStack::entries_iter` yields Undo/Redo entries without allocation.
   - `FilterWorkspace` uses a shared `TopologyIndex` to populate `ExpandedRowIndex`. Vertical scroll queries a visible window in the retained order.
   - `CompiledCurvePlan`, `CompiledQuatPlan` and `CompiledGroupPlan` are immutable and publication-bound. Each reader supplies exclusive `PlaybackScratch` prepared for the plan's requirements. `EvalPolicy` controls mute, locks, solo and zero-gain events. Mutable compatibility batches retain their own scratch and legacy policies.
4. **Transactional Two-Phase NLE, Loops, Composition & Spike-Exact Visualization (`ADR-0004`, `ADR-0006`)**:
   - `move_feasibility` and `plan_move` share the NLE boundary search with other clip edits. NLE operators validate unified clip source maps `phi(u)` (including interior warp extrema, loop/ping-pong source folds, and crossfade handle margins), link groups, and spanning-clip policies to emit a deterministic structural `EditPlan` with explicit `ClipId` and `LinkGroupId` maps.
   - `CurveModifier` stacks (`Stepped`, `Noise`, `Wave`, `Limits`) compose cleanly onto scalar curves while preserving conservative analytic M4 envelope bounds (`CurveEnvelopeTree`) and excluding modifier noise from `ClipTimeWarp::Curve`.
   - Clip-local `FadeEnvelope` values and directed, overlap-local `TransitionEnvelope` values retain their phase through structural edits by default. `NleEditOptions` selects refit or rejection policies independently.
   - `LayerOrderPolicy` and stack direction define composition order. `CompiledSubSequencePlan` resolves logical bindings through `SubSequenceResolver` with ancestor-only cycle checks. Warmed `SubSequenceWorkspace` storage serves nested curves and interval events. Directed event projection carries exact rational times through linear rate changes (ADR-0001).
5. **Bounded Binary Persistence & Explicit FFI/WASM ABI Contracts (`ADR-0007`, `ADR-0008`)**:
   - `.dsbin` writes tagged v2 sections and migrates flat v1 inputs. Both share CRC-32 framing, sparse `max_generation` preservation and `DecodeLimits` budgets. All resource-budget types (`DecodeLimits`, `HistoryLimits`, `PreviewLimits`, `SubSequenceBudgets`, `GltfImportLimits`) implement exhaustive `const fn intersect` / `tighten`. `encode_doc_v1_compatible` checks lossless representability. Bounded JSON readers share the canonical migration and validation path.
   - `dopesheet-ffi` isolates all `unsafe` code behind explicit C99 ownership/aliasing/concurrency/`panic=unwind` contracts, rejecting partially overlapping `base`/`out` buffers while safely supporting exact in-place mode.
   - C99 readers share immutable `DsCurvePlan`, `DsQuatPlan`, and `DsGroupPlan` handles with one `DsPlaybackScratch` per player (including Q64.64 `*_evaluate_real`), discover archive tracks via `ds_doc_tracks` / `ds_doc_track_at` / `ds_doc_timebase`, and tighten budgets via `ds_decode_limits_tighten`. `dopesheet-wasm` exposes Schema 2 (40 buffers with checked JS numeric boundaries, retained revision counters, capture transitions, commit metadata, and compiled playback) for `copy_range_into` transfers into JS-owned arrays.

## Non-Goals

- Audio/video decoding, DSP mixing, 3D FK/IK solving, font shaping, OS clocks, background threads, and UI toolkit widgets live strictly outside `dopesheet-core`.
