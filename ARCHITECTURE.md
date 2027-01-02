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
|  - `model`  : TimelineDoc, TrackTree, SoA CurveTrack (+ CurveModifier stack +   |
|               sparse KeyframeType side-table), QuatTrack (+ lazy CubicHermite), |
|               ClipTrack (+ Loop / PingPong), DiscreteTrack (+ DiscreteKind &    |
|               PayloadMetaTable), MarkerTrack (+ RULER_PINNED), ChannelGroup     |
|               (Vec2/Vec3/Vec4/Euler/ColorRgba), serde DTOs                      |
|  - `curve`  : correct_bezpart, unified weighted/non-weighted TangentFlags +     |
|               monotone solver, RTSAFE Newton-Bisection, AutoClamped, segmented  |
|               AutoSmoothC2, Easing, i128 extrapolation, Quat Squad / Hermite,   |
|               CurveModifier (Stepped/Noise/Wave/Limits)                         |
|  - `eval`   : EvalCursor, immutable curve/quat/group plans, PlaybackScratch,    |
|               EvalPolicy, CompiledSubSequencePlan, InstancePathId,              |
|               ParentTimeMap, SubSequenceWorkspace, sample_clips,                |
|               sample_events_interval, 0 B sample_motion_path_2d                 |
|                                                                                 |
|  [feature = "binary"]  (Zero-dep `.dsbin` v2 archive and v1 migration)          |
|  - `binary` : CRC-32 framed binary archive with Tags 1..=7 (Fades, Transitions, |
|               Composition, KEY_TYPES, TANGENT_FLAGS, DISCRETE_META) preserving  |
|               sparse `max_generation` under `DecodeLimits` peak-RAM/work caps   |
|                                                                                 |
|  [feature = "edit"]  (Default curve/dopesheet authoring & projection profile)   |
|  - `time::ruler` : 3-tier smooth adaptive RulerSolver (Sec/Frame/SMPTE/Music)   |
|  - `curve::process`: bake, resample, Bezier simplify, C2 smooth, clean keys     |
|                    (+ 0 B `CurveProcessingWorkspace` `_into` reuse APIs)        |
|  - `model::envelope`: Lazy 4-ary M4 CurveEnvelopeTree (analytic modifier bounds,|
|                    bypassed on `TrackChangeMask::KEY_METADATA`)                 |
|  - `transaction` : EditDelta, PreparedEdit, TimelineUndoRecord, sparse restore, |
|                    HistoryLimits, `EditOutcome::NoChange`, `jump_to_into`,      |
|                    `PayloadMetaTable` / `SetKeyTypes` atomic ops                |
|  - `interaction` : TimelineSession, GestureLifecycle (Idle|Active|Frozen),       |
|                    PreviewWorkspace leases, TransportRevisions, SoftSelection,  |
|                    CurveSculpt (PushPull/Breakdown/Blend), TimeExtend,          |
|                    WorkRangeEdge/Body, AutoKeyMode/plan_auto_key,               |
|                    RetimePivotMode::Custom(Tick), masked compound edits,        |
|                    exact `plan_euler_filter`, GhostCurveBank, curve pinning /   |
|                    CurveIsolationMode, PasteOptions, HitTest + 32x16 CSR        |
|                    GraphSpatialIndex (CurveEnvelopeTree Y-cull)                 |
|  - `view`        : Static geometry vs InteractionSnapshot layering, 48 B curve  |
|                    endpoints, M4 Polyline/Envelope spans, 3-tier Y-cull,        |
|                    StickyRowLayout SSOT (`pinned_rows`, `pinned_rows_height_px`)|
|                    Dual Ruler (`secondary_ruler_mode`, `effective_ruler_height`),|
|                    ColorRgba gradient strips, DiscreteTrack state bands +       |
|                    sticky SnapshotTextPool labels, QuatTrack Graph Editor       |
|                    (ComponentsXyzw / AngularVelocity + ±q badges), RULER_PINNED |
|                    ribbon, TimeRangeBar/ValueRangeBar, structured TrackFilter   |
|                                                                                 |
|  [feature = "nle"]  (Default-on optional NLE authoring & reflow solver)         |
|  - `nle`         : Two-phase feasibility + deterministic structural EditPlan    |
|                    across 7 tools (Select/Trim/Roll/Ripple/Razor/Slip/Slide),   |
|                    RippleDelete/InsertGap, live ClipTimeWarp::Curve validation, |
|                    External non-consuming clip freeze, and LiveReflow preview   |
+----------------------------------------+----------------------------------------+
                                         |
        +--------------------------------+--------------------------------+
        v                                v                                v
+------------------------------+ +------------------------------+ +------------------------------+
|  dopesheet (Facade Crate)    | |  Thin Studio UI Adapters     | |  Native & Web ABI Crates     |
|  - Re-exports dopesheet-core | |  - `dopesheet-imgui`         | |  - `dopesheet-ffi` (C99 ABI, |
|  - DopesheetWorkspace,       | |    (dear-imgui-rs 0.24 WGPU) | |    `include/dopesheet.h`)    |
|    MultiViewHost, Multi-Host | |  - `dopesheet-egui`          | |  - `dopesheet-wasm` (Schema 6|
|    `SequenceWorkspace`       | |    (egui 0.38, MSRV 1.95)    | |    91 buffers `0..=90`,      |
|  - `studio` (`no_std+alloc`  | |  - Custom engines / Bevy ... | |    serde-free panel JSON)    |
|    headless controllers SSOT)| |                              | |  - `examples/web-playground` |
|  - `format`, `gltf`, `otio`, | |                              | |    (3-col Canvas2D Studio)   |
|    `parallel` (Rayon shards) | |                              | |                              |
+------------------------------+ +------------------------------+ +------------------------------+
```

## v0.8.0 Architecture Contracts & First-Principles Abstractions

- **Type-Safe Gesture & Host Preview Lifecycle (`ADR-0003`)**:
  - `GestureLifecycle` (`Idle | Active(Gesture) | Frozen(Gesture)`) makes `gesture == None && awaiting_commit == true` unrepresentable at compile time.
  - `PendingPreviewOwnership` (`None | FrozenGesture { token, preview } | CompoundEdit { preview }`) explicitly binds every `PendingTransaction` to its live preview or frozen gesture; `MultiViewHost::clear_transient_state` clears pending approval, preview, compound-edit, commit-summary, and incremental publication state atomically on document replacement; `MultiViewHost::advance_view` observes edge-auto-pan preview mutations and synchronizes linked panes; `MultiViewHost::close_pane` rejects pane-owned pending transactions and cancels active compound/gesture sessions before removing the pane.
- **Staging Read-Only vs. Mutated Track Separation (`ADR-0003`)**: `StatePatch::from_staged` snapshots only `owned ∩ dirty` into `Tracks::Entries`, excluding read-only staging dependencies (such as clip warp curves inspected during media validation) from Undo records and keeping `TrackEntry.revision` strictly monotonic.
- **Paint / Hit / Marquee SSOT & 2D Spatial Pruning (`ADR-0004`)**:
  - `StickyRowLayout` is the single layout source of truth shared across projection, hit-testing, and marquee selection: `pinned_rows` render in a scroll-invariant sticky band (`pinned_rows_height_px`) above a contiguous scrollable band with zero vertical gaps (`0 B` steady state).
  - Dual Ruler (`Viewport2D::secondary_ruler_mode`, `effective_ruler_height_px()`) projects synchronized `ruler_ticks` + `secondary_ruler_ticks` across pan/zoom at `0 B`.
  - `GraphSpatialIndex` (`32×16` flat CSR screen-tile grid combined with `CurveEnvelopeTree` Y-culling) accelerates 10k-curve Graph Editor key and cubic Bézier hit-testing at `0 B` with bit-for-bit parity against `hit_test_brute_force`.
- **v0.8.0 Authoring Primitives & Studio Frame Gate (`ADR-0005`, `ADR-0009`)**:
  - Direct ruler-ribbon `WorkRangeEdge` / `WorkRangeBody` live drag (`0 B`) and multi-track (`Curve`/`Quat`/`Discrete`) `TimeExtend` live shift (`0 B`).
  - `AutoKeyMode::{Off, ReplaceOnly, InsertOrReplace}` + `plan_auto_key`, `RetimePivotMode::Custom(Tick)`, and `plan_set_compound_values_masked(dirty_mask)` (mutating/keying only touched channels).
  - `dopesheet::studio::FrameEditGate` guards native and web studio widgets against same-frame double-submit while a `PendingTransaction` awaits approval under `CommitPolicy::External`.

## Five-Pillar v0.7.0 Architecture Contracts

### Pillar 1 — Advanced Curve Editor & Keyframe Authoring (`ADR-0002`, `ADR-0003`, `ADR-0005`)

- **Sparse `KeyframeType` & `KEY_METADATA` Invalidation Bypass**: `KeyframeType::{Keyframe, Breakdown, Extreme, Jitter, MovingHold}` is stored in a sparse sorted side-table `key_types: Vec<(KeyId, KeyframeType)>` (omitting default `Keyframe`) on `CurveTrack`, `QuatTrack`, and `DiscreteTrack` with zero growth to `CurveKey`, `PreviewKey`, `VisibleGraphKey` (`48 B`), or `VisibleKeyMarker` (`40 B` via `KeyMarkerFlags`). Metadata-only commits tag `TrackChangeMask::KEY_METADATA`, skipping `CurveEnvelopeTree` invalidation and curve segment re-tessellation while patching key glyphs in place at `0 B`.
- **Weighted vs. Non-Weighted Tangents (`TangentFlags`)**: `TangentFlags(u8)` (`WEIGHTED`, `MIRRORED_WEIGHT`) packs inside `KeyTangent`'s existing tail padding (`size_of::<KeyTangent>() == 40`). Handle monotonicity validation is unified across `ContinuousAccel`, Bezier evaluation, and M4 envelopes, while fixed-side masks preserve pinned boundary handles bit-for-bit. `VisibleTangentHandle` packs `selected | hovered | weighted` into 1-byte `TangentHandleFlags` (`36 B`). Handle ops cover `plan_break_tangents`, `plan_unify_tangents`, `plan_flatten_tangents`, and `plan_set_tangent_weighted`.
- **Interactive `CurveSculpt` & Mathematically Exact `plan_euler_filter`**: `CurveSculptMode::{BreakdownSelection, BlendToNeighbor, PushPull, BlendToDefault}` runs on `begin_local_lease` / `update_local_lease` / `prepare_lease` (non-consuming under `CommitPolicy::External`), keeping `LocalAuto` live updates at `0 B` and single-key commits `< 64 KiB`. `plan_euler_filter` provides lossless per-axis `±360°` / `±2π` unwrap by default and optional coupled 3-axis alternate-branch flips strictly at aligned ticks where all 3 axes verify quaternion-equivalent.
- **Extrapolation, `GhostCurveBank`, Curve Pinning & Isolation**: `ExtrapolationVisibility::{Hidden, NonHoldOnly, Always}` controls exterior projection across all output paths. Ephemeral session ghost curves (`capture_ghost_curves` / `toggle_ghost_curves`, capped at 64 tracks / 200k keys) project in the `Overlay` pass with `SegmentOriginFlags::GHOST_REFERENCE` in `Normalized` and `Raw` modes without bumping `static_content` or `storage`, paired with one-way Undo-able `plan_restore_ghost_curve`. Document-level `TrackFlags::RULER_PINNED` is disjoint from pane-local `pinned_curves` + `CurveIsolationMode::{Off, SoloPinned, DimUnpinned}` (`DimUnpinned` emits a lightweight `ProjectionDamage::Styles` update without curve re-tessellation). Extended `PasteOptions` runs `mirror_time -> value_flip -> MergeKeys/ReplaceSpan -> repeat_count` with overflow preflight.

### Pillar 2 — Professional NLE Suite, Live TimeWarp & Multi-Host `SequenceWorkspace` (`ADR-0003`, `ADR-0004`, `ADR-0006`)

- **All 7 NLE Tools & External Non-Consuming Freeze**: `EditToolMode::{Select, Trim, Roll, Ripple, Razor, Slip, Slide}` share unified two-phase feasibility and deterministic structural `EditPlan` generation. Linked Trim/Slip expands `LinkEditPolicy::{FollowLinks, IgnoreLinks}` inside one `Draft`; `Slip` transforms from immutable Begin snapshots (`0 B` `LiveReflow`) and surfaces `clip_media_bounds_px` even at zero slack. `Razor` hover emits interaction-only `razor_guide` (`0 B`) and supports WYSIWYG single-track or `Shift+Click` multi-track cuts; `RippleDelete` and `InsertGap` wire directly into atomic plans. NLE drag releases route through non-consuming `Payload::Plan` bound to exact `PreviewStamp` so `CommitPolicy::External` freezes previews cleanly until approval or rollback.
- **Live `ClipTimeWarp::Curve` Validation**: `plan_enable_clip_time_warp_curve` seeds warp curves across full extended crossfade windows with checked `i128` arithmetic and explicit `TimeWarpConvertPolicy::{ExactOnly, Approximate}`. Dragging any warp-dependent curve validates the post-tangent-solve candidate curve against `validate_clip_source_bounds` + `validate_crossfade_pair`, clamping at `constraint_wall` on interior Bézier overshoot, alongside opt-in on-clip `HitTarget::ClipWarpKey` editing.
- **Multi-Host `SequenceWorkspace` & DAG Drill-In**: `SequenceWorkspace` maps each registered `DocId` to its own complete `MultiViewHost` (preserving independent `HistoryStack`, `PublicationLog`, `PendingTransaction`, clocks, and links across all four `CommitPolicy × HistoryPolicy` combinations) and implements `SubSequenceResolver` by borrowing slots directly (zero clones). `SubSequenceFrame` tracks full generational `InstancePathId` (`InstancePathId::new` / `try_child`), `pinned_lap`, and `saved_parent_playhead`; popping an unmoved child playhead restores exact `TickReal` with zero drift, while moved playheads map via rational `ParentTimeMap::{Unique, NearestBranch, Frozen, OutOfBounds}`. Parent windows project as dimmed outer `context_range` curtains in the `Overlay` layer.

### Pillar 3 — Multi-Type Tracks, Range Markers & Outliner Ergonomics (`ADR-0004`, `ADR-0009`)

- **`ColorRgba` Gradient Strips**: `ChannelGroup::ColorRgba([r, g, b, a])` projects `VisibleColorRampStrip` + `VisibleColorStop` (capped at `<= 64` stops/row with HDR flags and `Constant`-step preservation) onto an unambiguous common `Group` parent or fallback first channel row, updating incrementally at `0 B` on single-channel drags.
- **`DiscreteKind` & `PayloadMetaTable`**: `DiscreteTrack` carries `DiscreteKind::{Opaque, Bool, Enum, String}` alongside document-owned sorted `PayloadMetaTable` (global `PayloadId` and track-scoped `(TrackId, PayloadId)` namespaces) wired through `EditOp::{SetDiscreteKind, UpsertPayloadMeta, RemovePayloadMeta}`, `RestoreBatch`, `HistoryStack`, and `ChangeSet::payload_meta_changed`, plus optional `PayloadDisplayResolver`. Projection emits `VisibleDiscreteSpan` state bands and sticky UTF-8 labels via `SnapshotTextPool` at `0 B`.
- **`QuatTrack` Graph Editor & Motion Paths**: `QuatGraphMode::{ComponentsXyzw, AngularVelocityDeg, AngularVelocityRad}` projects quaternion curves into `GraphSeriesKind::{QuatComponent(0..=3), QuatAngularVelocity}` (retaining `VisibleCurveSegment == 48 B`) with `±q` `VisibleQuatDiscontinuity` badges distinguishing lossless `Slerp`/`Squad` sign flips from trajectory-changing `CubicHermite` flips (repaired explicitly via Undo-able `plan_align_quat_hemispheres`). `sample_motion_path_2d` evaluates paired `(X, Y)` trajectories into reusable buffers at `0 B`.
- **Range Markers & Outliner Ergonomics**: `HoverTarget::MarkerEdge` enables start/end range trimming, `TrackFlags::RULER_PINNED` projects overlap-stacked `VisibleRulerMarker` ribbons in the ruler, and `TrackFilter` supports structured kind/modifier/lock chips plus UTF-8 byte `name_match` ranges (`Option<(u32, u32)>`).

### Pillar 4 — Consolidated `#![no_std] + alloc` `dopesheet::studio` & WASM Schema 6 (`ADR-0008`, `ADR-0009`)

- **Headless Studio Single Source of Truth (`dopesheet::studio`)**: `no_std + alloc` `#![forbid(unsafe_code)]` controllers consolidate `TimelinePalette`, `SplitLayout`, `StudioFocusRing` / `FocusArbitration`, `OutlinerController` (`InlineRenameState`, `FilterChipState`, M/S/L Drag-Paint, 3-zone reparent), `InspectorModel` + `CompoundEditSession` (single-Undo live Begin -> Update -> Prepare -> Commit), `ContextMenuModel::execute_action`, `ToolbarState`, `BreadcrumbBarModel`, `ViewportBarsController`, `HistoryPanelModel`, `DragFeedbackCapsule`, `FrameEditGate`, `curve_field`, and `symmetry` so `dopesheet-egui`, `dopesheet-imgui`, and `dopesheet-wasm` / `web-playground` share identical interaction state machines.
- **WASM Schema 6 (`0..=90`, 91 Buffers) & `serde`-Free Panel Bridge**: `dopesheet-wasm` exports `SCHEMA_VERSION = 6` and `buffer_count() == 91`, extending Schema 5 (`68..=87`) with buffers `88..=90` (`secondary_ruler_ticks`, `secondary_ruler_data`, `secondary_ruler_labels`), `row_pinned` bit `1 << 11` in `row_data` word `4`, `pinned_rows_height_px` in snapshot stats, `WorkRangeEdge`/`WorkRangeBody` hover codes (`13`/`14`), and `WorkRange`/`TimeExtend` drag feedback codes (`14`/`15`), while preserving 10-word `row_data` stride and full 64-bit ticks/IDs in `drag_feedback_data` and low-frequency panel JSON strings (`--no-default-features` remains `serde`-free, with `DocumentStamp` / `HistoryJumpStamp` validation on every panel mutation).

### Pillar 5 — Lossless `.dsbin` v2 Tags `5/6/7` & Bounded Persistence (`ADR-0007`)

- `.dsbin` v2 adds three required singleton sections: **`KEY_TYPES` (Tag 5, mask bit 3)**, **`TANGENT_FLAGS` (Tag 6, mask bit 4)**, and **`DISCRETE_META` (Tag 7, mask bit 5)**.
- **Compatibility**: New decoders read v1 and pre-v0.7.0 v2/JSON archives losslessly (migrating legacy `Aligned | Free` keys to `TangentFlags::WEIGHTED`). Older decoders reject v0.7.0 archives carrying required Tags `5/6/7` instead of silently dropping metadata. `encode_doc_v1_compatible` strictly rejects any document with non-default key types, non-legacy tangent flags, non-opaque discrete kinds, or payload metadata.
- All new streams enforce `DecodeLimits` (`max_total_keys`, `max_string_bytes`, `max_peak_memory_bytes`, `max_validation_work_units`) with `try_reserve_exact` without altering the C99 `DsDecodeLimits` ABI.

## Core Ownership & Lifecycle Invariants

1. **Single Authoritative Document + Document-Owned Preview (`ADR-0003`)**: `TimelineDoc` owns committed tracks/clips/markers and one reusable `PreviewWorkspace` (`Curve`, `Quat`, `Discrete`, `Marker`, `TimeExtend`, and `Clip` `LiveReflow` leases). Sessions enforce `GestureLifecycle` (`Idle | Active | Frozen`); `Staging` snapshots only `owned ∩ dirty` into `Tracks::Entries` so `TrackEntry.revision` stays monotonic. `MultiViewHost` decouples `ClockBinding` from `PaneLinkPolicy`, separates `CommitPolicy` (`Immediate` / `External`) from `HistoryPolicy` (`Internal` / `External`), tracks monotonic `TransportRevisions`, and binds `PendingTransaction` previews explicitly via `PendingPreviewOwnership` with full cleanup across `clear_transient_state`, `advance_view`, and `close_pane`.
2. **Gesture Buffer vs. Strictly Increasing Projected Eval Spans (`ADR-0002`, `ADR-0003`, `ADR-0005`)**: Coincident keys during box-scale through `0.0` preserve every `KeyId` in the gesture buffer while projecting into a strictly increasing (`t[i] < t[i+1]`) eval view shared identically across 3D eval, GraphEditor, DopeSheet, and M4 envelopes.
3. **Concurrent Compiled Playback (`ADR-0006`, `ADR-0008`)**: Immutable publication-bound `CompiledCurvePlan`, `CompiledQuatPlan`, and `CompiledGroupPlan` share across concurrent readers with one exclusive `PlaybackScratch` per player and unified `EvalPolicy::playback()` semantics across Rust batches, Rayon shards, and C99 FFI (`DS_ABI_VERSION = 1`).

## Non-Goals

- Audio/video decoding, DSP mixing, 3D FK/IK solving, skinning/constraints, property reflection/Auto-Key listeners, AnimGraph blend trees, font shaping, OS clocks, background threads, and UI toolkit widgets live strictly outside `dopesheet-core`.
