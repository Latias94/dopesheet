# ADR-0004: Transactional Two-Phase NLE Algebra, Event-Edge Traversal, M4 Envelopes, and Zero-Alloc Projection

- **Status**: Accepted
- **Date**: 2026-12-09

## Context & Decision Drivers
- Multi-track NLE edits (`Trim`, `Ripple`, `Roll`, `Slip`, `Slide`, `Split`, `Overwrite`, `Insert`) routinely corrupt production timelines when linked A/V clips clamp independently, spanning clips break sync, crossfades exhaust media handles or form 3-clip overlaps, or time-warped clips lose warp phase upon splitting.
- Point-time evaluation drops events at `t = 0`, double-fires on direction reversal, misses whole-cycle wraps when `delta == k * period`, and breaks under non-linear Time Warp turning points.
- Rendering 144k-key mocap tracks or extreme-zoom F-Curves at 240 Hz hits `3.53 × 10^8` anisotropic GPU AA cliffs, `f32` precision bars past 1 hour, panning bin shimmer, and per-point heap allocations in UI adapters (`dear-imgui-rs`'s `add_polyline`).

## Decision Outcome
1. **Flat-Arena `ClipTrack`, Prefix-Max Queries, and Single Crossfade Authority**:
   - `ClipTrack` stores sorted clip intervals with **implicit gaps** (explicit OTIO `Gap`s exist only in optional OTIO JSON export).
   - A maintained `max_end: Vec<Tick>` prefix-maximum array guarantees `O(log N + k)` active-clip queries even when short clips nest inside long spanning clips (`A=[0,100), B=[1,2), C=[3,4)`).
   - `ClipPlacementPolicy::{StrictNonOverlapping, AllowCrossfadeOverlap}` enforces at most 2 overlapping clips at any tick (validated against sorted `(tick, End before Start)` half-open boundaries).
   - `ClipFades` stores optional incoming and outgoing `FadeEnvelope { start, duration, curve }` values in clip-local time. A positive-duration phase can extend beyond the visible clip bounds. During an overlap, `TransitionEnvelope { phase, rising_clip }` owns the blend. Its phase uses overlap-local time and the explicit rising ID preserves direction across structural edits. Clip fades apply outside the overlap.
   - `NleEditOptions` independently selects `FadeSplitPolicy` and `CrossfadeEditPolicy`. Both default to `PreserveEnvelopePhase`. Cutting a fragment shifts the local origin so the surviving portion keeps its original gain. Hosts can opt into `RefitToClipBounds` or `RefitOverlap`, or reject edits inside a fade or transition.
2. **Unified Clip Source Map `φ(u)` & Typed Acyclic Time Warp**:
   - Every clip defines one authoritative source-time map `φ(u)` over clip-local `u ∈ [0, duration]` combining `source_in`, `source_rate`, `warp_phase_offset`, and `ClipTimeWarp::{Linear(f64), Curve(ScalarCurveRef)}`.
   - `ScalarCurveRef` references only a generational scalar leaf `CurveTrack` (excluding recursion by type), registered in a reverse-dependency table so editing or deleting a warp curve re-validates dependent clips atomically in the same transaction.
   - `available_range` validation verifies the **full image `φ([0, duration])`** (plus transition handle margins and interior curve extrema). `Split` and head `Trim` advance `warp_phase_offset` so right-half playback is bit-identical to the parent clip.
3. **Two-Phase Structural NLE Solver**:
   - Phase 1 computes `EditFeasibility` returning the **connected legal range containing `0`** (`contiguous_delta_range: (i64, i64)`) for continuous drags (preventing teleportation across 3-clip barriers), and planners return `PlanResult<PlanOutcome>` where `PlanOutcome` is `EditOutcome<EditPlan>`. Validate handles, scope and locks before returning `NoChange` for stationary gestures. Ripple validates linked and marker participants even at zero displacement. Structural edits can publish at delta zero.
   - `move_feasibility` and `plan_move` use the shared draft, shift motion and binary searches over boundary events. Analytical depth bounds cover rigid overlap. Only crossings involving a handle-sensitive clip require event probes, and each probe scans the smaller boundary set.
   - `EditPlan` is an explicit, deterministic structural operation list recording `SplitMap { original, left, right }`, split `LinkGroupId` ownership (left fragments retain original link group; right fragments receive deterministic new link group; non-spanning linked peers follow explicit policy), deduplicated `ClipId` targets, `SpanningClipPolicy::{Block, ShiftDownstreamOnly, AutoSplit}`, and `MarkerRipplePolicy::{Fixed, RippleWithTrack, RippleAll}`.
   - Ripple preview supports `RipplePreviewMode::{GhostOverlay, LiveReflow}` without altering transaction semantics.
4. **Unfolded Event-Edge Traversal & Explicit Blend Semantics**:
   - `sample_events_interval` accepts an **unfolded traversal** `(start: TickReal, delta: TickReal, loop_window: Option<TickRange>, mode: TraversalMode::{Advance, Seek})`.
   - `CursorState::Unstarted` evaluates closed `[start, end]` (never skipping `Tick(0)`). Forward `Advance` evaluates `(a, b]`; reverse evaluates `[b, a)`; multi-lap loop traversals iterate exact wrap counts without folding away full-period steps. `Seek` evaluates continuous curves and latched `DiscreteTrack` states while suppressing one-shot `Marker` impulses.
   - Non-linear Time Warp partitions `[t_a, t_b]` at key boundaries, discontinuities, plateaus, and sign-changing extrema into directed monotone sub-segments (with documented `JumpEventPolicy::{Seek, Cross}`).
   - `evaluate_curves_batch` explicitly defines per-channel base value, weight, and `BlendMode::{Override, Additive}`; the single-writer fast path activates strictly when a single active writer has `weight == 1.0 && BlendMode::Override`.
5. **Left-Key M4 Envelope Pyramid & Finite-`f64` Pixel-Space Projection (`edit` feature)**:
   - `CurveEnvelopeTree` (4-ary pyramid, 64-key leaves, `~0.83%` overhead) assigns every span `[i, i+1]` to **left key `i`'s leaf** (eliminating inter-leaf crack misses) and includes closed-form quadratic derivative `y'(u) = 0` interior extrema.
   - Viewport queries always include boundary spans intersecting `[view_min, view_max]` even when zero keys lie inside the viewport, computing exact clipped extrema on partial leaf/bucket overlaps.
   - `TimelineViewSnapshot` subtracts `view_min` in `TickReal`/`f64`, performs De Casteljau viewport clipping and inflection splitting in **finite local `f64`** BEFORE projecting to isotropic pixel-space `f32` into reusable dynamic buffers (handling up to 3 disconnected visible cubic sub-arcs per span cleanly).
   - Above `2 spans/px`, projection switches seamlessly to **octave-locked `Tick` bins** (`bin_ticks = 1 << floor(log2(ticks_per_half_px))` aligned to `Tick(0)`) emitting chronological M4 `(first, min, max, last)` strips with zero panning shimmer.
   - `dopesheet-imgui` renders polylines/envelopes strictly via `DrawListMut::path_clear()` + `path_line_to()` + `path_stroke()` (bypassing `add_polyline`'s per-vertex `format!` allocation).

6. **Projection and invalidation**
   - `TimeAxis`, `RowAxis<'_>`, and `ValueAxis` / `TrackValueAxis` / `ValueTickSolver` share one coordinate projection across viewport transforms, hit testing, marquee selection, 1-2-5 numeric value grids, anchored row-height/layout scaling (`set_row_height_anchored`, `set_layout_anchored`), and direction-rounded `ScrollAlignment`. `Viewport2D::validate_for_projection()` enforces finite `px_per_tick()`, minimum `1.0 px` row heights, and `split_ratio` in `0.1..=0.9`.
   - `TimelineViewSnapshot::visible_rows` is the single source of truth across `DopeSheet`, `GraphEditor`, and `Split`, populated from `ExpandedRowIndex` with variable row heights (`RowHeightPolicy::{Uniform, ByKind}` + per-track overrides), scroll-independent `row_index` and `content_y_px`, own/effective locks, and `RowMetrics` (eliminating Graph-only `header_rows` split-brain).
   - `DocumentRevisions` holds per-domain publication watermarks, including fresh stamps on restore. `ViewRevisions` separates viewport, visibility, selection, playhead and overlay changes. `ViewStamp` complements document-scoped `SnapshotIdentity`. `TimelineViewSnapshot` additionally exposes anti-ABA `LayerRevisions` (`snapshot_id`, `static_content`, `non_playhead`, `storage`, and per-layer counters), O(1) `RowPrimitiveRanges` (`row_ranges` / `row_*`), Graph-side `CurvePrimitiveRanges` (`curve_ranges` / `*_for`), and optional `0 B` `SnapshotTextPool` so retained UI hosts skip static-layer rebuilds in O(1) without cloning snapshots.
   - `TopologyIndex` supplies the shared tree traversal. `FilterWorkspace` applies filters and collapse state to build an `ExpandedRowIndex` with generational lookup and half-open `visible_window` queries. Scrolling reuses the expanded order. A warmed filter rebuild and window lookup allocate 0 B.
   - `update_view_snapshot` validates the viewport and read view and returns `UpdatedLayers` for ruler, rows, geometry, curves, playhead and overlay. A pure playhead update takes O(1). Hover updates styles and overlay, marquee motion updates the overlay, and vertical scroll updates visible rows and dependent geometry. A committed peer advances snapshot identity through another pane's Live updates with no layer damage.
   - `update_view_snapshot_detailed` returns a `ViewUpdate` with borrowed `ProjectionDamage` records for rows, individual tracks or handles, styles, transforms, layout, storage rebasing, overlays, playhead or a full rebuild. `update_view_snapshot_with_changes` consumes contiguous change scopes (`PublicationChanges<'_>`). Missing history or incompatible identity forces conservative reprojection. Errors clear the snapshot and bump anti-ABA layer revisions.

### v0.6.0 Evolution: Layered Interaction Snapshots, 48 B Endpoint Metadata, M4 Envelopes, 3-Tier Y-Culling, and Optional `nle`

- Static geometry primitives (`VisibleTrackRow`, `VisibleKeyMarker`, `SummaryKeyMarker`, `VisibleCurveSegment`, `VisibleGraphKey`, `VisibleClip`, `VisibleMarker`) carry zero `selected`/`hovered` state; all interactive state (`HoverTarget` across all 6 target kinds plus O(1) `HoveredIndices`, sorted selection index tables, `SummarySelection`, `dense_graph_keys`, `selected_dense_graph_keys`, and `tangent_handles`) lives in `TimelineViewSnapshot::interaction` behind dedicated `selection`/`hover`/`controls`/`interaction`/`control_storage` revisions so hover and selection (without `selected_only`) never bump `static_content` or `storage`.
- All four `VisibleCurveSegment` variants embed 16-bit `SegmentEndpoints` (`AUTHORED_KNOT`, `INFLECTION_SPLIT`, `MONOTONIC_SPLIT`, `CLIPPED_X`, `CLIPPED_Y`, `CYCLE_SEAM`, `DISCONTINUITY`, `CONTINUES`) and 8-bit `SegmentOriginFlags` while preserving `size_of::<VisibleCurveSegment>() == 48` on x64 and wasm32.
- `DenseCurveOutput::{Polyline, Envelope, Both}` adds direct integer-column bounds queries emitting merged 16 B `VisibleM4Span`s without `extremum_span` or `easing_extremum` X-bisection.
- 3-tier Y-axis viewport culling (cached root bounds, envelope subtree skip, and pre-projection span hull reject) skips off-screen curves while keeping `CurveModifier` authored-control visibility independent from evaluated-curve visibility; partial track updates use O(1) in-place overwrites for same-length edits and batched staging for multi-track length changes.
- The 3,240-LOC NLE solver, interactive clip drag gestures, and `LiveReflow` preview sit behind the default-on `nle` Cargo feature, keeping `ClipTrack`, `sample_clips`, and `.dsbin` v2 100% lossless when disabled.

## Consequences & Trade-offs
- **Gains**: Eliminates NLE feasibility, event-edge, mocap-rendering, and ImGui-allocation failure modes mechanically by design.
- **Costs**: Slightly richer `EditPlan` and `ClipTrack` prefix-max bookkeeping, repaid immediately by deterministic Undo/Replay and `O(log N + k)` clip sampling.

## Considered Options
- **Single `(min_delta, max_delta)` feasibility interval**: Rejected because max-2 overlap feasible sets can be disconnected (`[0..8] ∪ [16..∞)`), where taking `(min, max)` illegally admits blocked intermediate deltas.
- **OTIO explicit `Gap` items**: Rejected to eliminate mixed-rate gap bugs and gap-coalescing churn inside the real-time editing core.
