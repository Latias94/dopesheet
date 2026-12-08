# Dopesheet Architecture

`dopesheet` is a pure-Rust (`no_std + alloc`, `#![forbid(unsafe_code)]`, `wasm32-unknown-unknown`) headless sequencer, dope sheet, and F-Curve curve-editor engine built for 240 Hz multi-view authoring and lightweight zero-allocation game-engine runtime playback.

## Subsystem Boundaries

```text
+-------------------------------------------------------------------------------+
|  dopesheet-core  (#![no_std] + alloc, #![forbid(unsafe_code)], 0 UI deps)     |
|                                                                               |
|  [feature = "eval"]  (Slim shipping runtime profile)                          |
|  - `time`   : Tick(i64), TickRange, TickReal(Q64.64), FrameRate, TempoMap,    |
|               TimeSigMap                                                      |
|  - `id`     : Generational SlotId (Track/Key/Clip/Marker/Link/BindingSlot)    |
|  - `model`  : TimelineDoc, TrackTree, SoA CurveTrack, QuatTrack, ClipTrack,   |
|               DiscreteTrack, MarkerTrack, ChannelGroup, validated serde DTOs  |
|  - `curve`  : correct_bezpart, RTSAFE Newton-Bisection, AutoClamped,          |
|               segmented AutoSmoothC2, Easing, i128 extrapolation, Quat Squad  |
|  - `eval`   : EvalCursor, evaluate_curves_batch (explicit blend),             |
|               sample_clips (prefix-max + unified phi(u)),                     |
|               sample_events_interval (unfolded + turning-point split)         |
|                                                                               |
|  [feature = "edit"]  (Default authoring & projection profile)                 |
|  - `time::ruler` : 3-tier smooth adaptive RulerSolver (Sec/Frame/SMPTE/Music) |
|  - `model::envelope` : Lazy 4-ary M4 CurveEnvelopeTree (left-key ownership)   |
|  - `nle`         : Two-phase feasibility + deterministic structural EditPlan  |
|  - `transaction` : Branch-safe EditDelta (doc_id + HistoryHeadId) & History   |
|  - `interaction` : TimelineSession, Document-owned PreviewWorkspace leases,   |
|                    HitTest oracle, SnapEngine, RetimeCage, PlaybackController |
|  - `view`        : Viewport2D, 0-B TimelineViewSnapshot, f64-clipped pixel    |
|                    Beziers, octave-locked M4 strips, DopeSheet summaries      |
+---------------------------------------+---------------------------------------+
                                        |
        +-------------------------------+-------------------------------+
        v                                                               v
+----------------------------------+    +---------------------------------------+
|  dopesheet (Facade Crate)        |    |  Thin UI Adapters (Zero Core Coupling)|
|  - Re-exports dopesheet-core     |    |  - `dopesheet-imgui` (dear-imgui-rs)  |
|  - `DopesheetWorkspace` helper   |    |  - `dopesheet-fret`  (Fret DrawList)  |
|  - Opt-in `serde` / OTIO JSON    |    |  - `dopesheet-gpui`  (gpui-kit)       |
+----------------------------------+    +---------------------------------------+
```

## Core Ownership & Lifecycle Contracts

1. **Single Authoritative Document + Document-Owned Preview (`ADR-0003`)**:
   - `TimelineDoc` owns committed canonical tracks, clips, markers, and an optional pre-allocated `PreviewWorkspace`.
   - Multiple `TimelineSession` views attach to one `TimelineDoc` with independent viewports, playheads, selections, fold overrides, and Y-axis normalization modes.
   - `Live` gestures mutate only `PreviewWorkspace` via short `&mut TimelineDoc` calls; readers explicitly choose `ReadView::Committed` or `ReadView::Preview(lease_id)` (or `ReadView::ActivePreview`).
   - Any committed mutation or host Undo invalidates active leases first, preventing stale `Cancel` rollbacks from clobbering host edits.
2. **Strict Separation of Gesture Keys vs. Projected Eval Spans (`ADR-0002`, `ADR-0003`)**:
   - Coincident keys created while box-scaling through `0.0` retain all `KeyId`s in `PreviewWorkspace`'s gesture buffer while projecting into a strictly increasing (`t[i] < t[i+1]`) eval view shared identically by 3D eval, GraphEditor, DopeSheet, and M4 envelopes.
3. **Branch-Safe Atomic Transactions (`ADR-0003`)**:
   - Every `EditDelta` validates `(doc_id, expected_head)` and pre-validates every op and capacity before mutating state, producing a fresh monotonic `HistoryHeadId`.
   - Controlled hosts receive a `CommitProposal` on gesture end and invoke `doc.apply_delta` once; uncontrolled apps use the built-in `HistoryStack`.
4. **Transactional Two-Phase NLE & Spike-Exact Visualization (`ADR-0004`)**:
   - NLE operators validate unified clip source maps `phi(u)` (including interior warp extrema and crossfade handle margins), link groups, and spanning-clip policies to emit a deterministic structural `EditPlan` with explicit `ClipId` and `LinkGroupId` maps.
   - Dense curves transition seamlessly from finite-`f64`-clipped pixel-space cubic Beziers to octave-locked M4 envelope strips backed by a lazy 4-ary pyramid.

## Non-Goals

- Audio/video decoding, DSP mixing, 3D FK/IK solving, font shaping, OS clocks, background threads, and UI toolkit widgets live strictly outside `dopesheet-core`.
