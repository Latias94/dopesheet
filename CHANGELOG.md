# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.5.0] - 2026-12-23

Retained-layer UI architecture, structured host effects & semantic commit summaries, symmetric coordinate-axis and row-scaling abstractions, compiler-enforced budget tightening, WASM Schema 2, expanded C99 FFI track discovery & Q64.64 real-time evaluation, modularized session/WASM crates, and full cross-model adversarial audit hardening — preserving `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` in `dopesheet-core`, `0 B` steady-state hot paths, `.dsbin` v2/v1 compatibility, and tiered MSRV (`1.88` core/facade/ffi/wasm/bench, `1.95` egui, `1.97.1` imgui).

### Added

- **Retained-Layer Snapshot Contract (`dopesheet-core`, `dopesheet`, `dopesheet-egui`, `dopesheet-imgui`, `dopesheet-wasm`)**:
  - Added anti-ABA monotonic `LayerRevisions` (`snapshot_id`, `ruler`, `rows`, `geometry`, `curves`, `playhead`, `overlay`, `static_content`, `non_playhead`, `storage`) on `TimelineViewSnapshot`, advancing on `clear()` and rebasing cleanly on every buffer shift — letting retained hosts skip static-layer rebuilds in O(1) during 60 Hz playback without cloning snapshots.
  - Added scroll-independent `VisibleTrackRow::{row_index, content_y_px}`, `TimelineViewSnapshot::row_metrics`, `RowPrimitiveRanges` + O(1) slice accessors (`row_ranges`, `row_dopesheet_keys`, `row_summary_keys`, `row_density_spans`, `row_clips`, `row_crossfades`, `row_markers`), and `row_index` on all dopesheet primitives.
  - Enriched projected primitives with `VisibleGraphKey::{tick, value}`, `VisibleClip::{range, media_segments_truncated}`, `VisibleMarker::range`, `VisibleCrossfade::{left_clip, right_clip, visible_start_local, visible_end_local, weight_for_clip}`, `VisibleRetimeCage::sheet_y_range_px`, `PreviewWorkspace::active_track_ids()`, `TimelineViewSnapshot::mark_rows_updated()`, `ProjectionDamage::{Layout, StorageRebased}`, and anti-ABA `header_rows_revision` / `header_row_metrics` on `MultiViewHost` and `DopesheetWorkspace`.
- **Structured Host Effects, Semantic Commits & Zero-Alloc Queries (`dopesheet-core`, `dopesheet`)**:
  - Added `CaptureEffect { NoChange, Acquire(PointerButton), Release(PointerButton) }` (with deferred delivery via `take_pending_capture_release()` when cross-pane publications cancel an active drag), `InputChanges::{zoom_changed, scroll_changed}` (backed by unified `Viewport2D::zoom_changed_from`), and `CommitSummary` (`CommitKind`, `CommitCounts`, `CommitPrimary`, `label`, `stamp`, `0 B` on non-commit frames) surfaced on `InputOutcome` and `last_commit()`.
  - Added mutually exclusive `PendingAction { Commit(CommitProposal), Plan(EditPlan), History(HistoryCommand) }` replacing three overlapping `Option` fields on `InputOutcome`, plus `SessionPreferences`, `OutlinerCommand`, `PaneQuery`, `reconcile_viewport()`, `primary_editable_curve()`, and zero-allocation `HistoryStack::{entry_at, entries_iter}`.
- **Symmetric Coordinate Axes, Anchored Row Scaling & Budget Semilattice (`dopesheet-core`, `dopesheet`)**:
  - Added first-class `TimeAxis` (`delta_ticks_f64`, exact `[0, width_px]` endpoint clamping, `range_x`) and `RowAxis` (`row_y`, `row_index_at_y`, `scroll_y_for_row`) with `ScrollAlignment { Nearest, Top, Center, Bottom }`, `Viewport2D::{MIN_SPLIT_RATIO, MAX_SPLIT_RATIO, clamp_split_ratio, time_axis, row_axis, set_row_height_anchored, set_layout_anchored}`, `RowLayoutConfig::scaled`, `HitRadii::scaled`, `RulerMode::resolve_for_timebase`, `scroll_to_track`, and `Geometry::with_resolved_axis`.
  - Tightened `Viewport2D::validate_for_projection()` to reject non-finite `px_per_tick()` and out-of-range `ViewMode::Split { split_ratio }` (`!(0.1..=0.9)`).
  - Implemented compiler-enforced exhaustive-destructure `const fn intersect` & `tighten` across all five budget structs (`DecodeLimits`, `HistoryLimits`, `PreviewLimits`, `SubSequenceBudgets` + `PartialEq, Eq`, `GltfImportLimits`), and hoisted `png` and `rayon` to `[workspace.dependencies]`.
- **C99 FFI & WASM Schema 2 (`dopesheet-ffi`, `dopesheet-wasm`, `dopesheet-bench`)**:
  - `dopesheet-ffi`: added `DsTrackKind`, `ds_doc_track_at`, O(N) paginated `ds_doc_tracks`, `ds_doc_timebase`, `DsQuatPlan` / `DsGroupPlan` + Q64.64 `ds_{curve,quat,group}_plan_evaluate_real`, and `ds_decode_limits_tighten` with strict `-std=c99 -pedantic-errors -Wall -Wextra -Werror` smoke coverage.
  - `dopesheet-wasm`: upgraded to `SCHEMA_VERSION = 2` (40 buffers adding `row_indices`, `row_content_y`, and `retime_cage`), checked `f64` JS integer validation across all exported entry points, `capture_effect_code()`, `last_commit_*()`, retained revision & row-metric getters, `set_row_height_anchored`, `scroll_to_track`, `retime_cage_enabled` / `set_retime_cage_enabled`, `load_dsbin_with_limits`, and `WasmStudio` modularization (`lib.rs` reduced from 2,042 to 98 LOC across 14 modules).
  - `dopesheet-egui` & `dopesheet-imgui`: surfaced `layer_revisions`, `header_rows_revision`, `row_metrics`, `capture`, and `committed` on `TimelineWidgetOutput`, adopted `OutlinerCommand`, `HistoryStack::entries_iter`, `sheet_y_range_px`, `weight_for_clip`, and `RulerMode::resolve_for_timebase`.
  - `dopesheet-bench`: expanded Release zero-allocation gates to 9 tests (covering 60 Hz retained static-content revisions, scrolled multi-curve `RowPrimitiveRanges` + `PaneQuery` + `entries_iter`, and post-edit storage rebasing).

### Changed (**Breaking**)

- Replaced `InputOutcome`'s three separate pending fields (`pending_commit`, `pending_plan`, `pending_history`) with a single `pending: Option<PendingAction>` and added `capture: CaptureEffect` and `committed: Option<CommitSummary>`.
- `Viewport2D::validate_for_projection()` now rejects non-finite `px_per_tick()` and `ViewMode::Split { split_ratio }` outside `0.1..=0.9` (use `Viewport2D::clamp_split_ratio`).
- Upgraded `MultiViewHost`'s `PublicationLog` to `VecDeque` (`PendingPaneChanges::Incremental(PublicationChanges<'_>)`) and modularized `dopesheet-core::interaction::session` into focused submodules without altering public paths.
- `dopesheet-wasm` bumped `SCHEMA_VERSION` from `1` to `2` (buffers `0..=36` keep identical layouts; buffers `37..=39` add `row_indices`, `row_content_y`, and `retime_cage`; discrete JS `Number` parameters reject negative, fractional, non-finite, or out-of-width inputs).

### Fixed

- **P0**: Fixed Split-mode downward marquee dragging across the pane boundary dropping clips, and prevented invalid linked peers from leaving partial state during atomic host publications.
- **P1**: Fixed `PaneQuery` cross-document `RefCell` borrow panics across `hit_test_point`, `project_track_rows`, `hit_test`, `curve_selection`, and `geometry` (returning `Err` on fallible APIs and falling back to uncached visibility on infallible APIs).
- **P1**: Clipped horizontal marquee selection hit bounds to `[0, canvas_px.0]` while preserving the raw drag overlay rectangle, and fixed clip vertical half-open row intersection (`hi > rect.min_y`) on shared row and Split boundaries.
- **P1**: Fixed DopeSheet `VisibleRetimeCage::sheet_y_range_px` going stale on group collapse, track reorder, filter changes, and same-value cross-track selection switches.
- **P1**: Fixed unoriginated publications (`apply_edit`, `undo`, `redo`, `jump_history`) failing to propagate restored marquee selection to linked peers, and fixed cross-pane publications / early `sync_document` swallowing `CaptureEffect::Release`.
- **P1**: Fixed `reload_doc` leaving incompatible SMPTE drop-frame rulers on non-drop-frame timebases, propagated capability-change cancellations to linked peers, and restored `WasmStudio::playhead_x_px()`.
- **P2**: Unified `TimeAxis::delta_ticks_f64` 1-ULP rounding across picking/pan/drag and exact `[0, width_px]` endpoint clamping; eliminated large-offset `pan_y` false-positive `zoom_changed`; marked per-track `graph::restyle` control-point migrations and zero-body-height DopeSheet clears as `StorageRebased`; recorded `ProjectionDamage::Rows` on GraphEditor independent header updates; eliminated `ScrollAlignment::Nearest` oscillation on rows taller than the pane; preserved precision in `VisibleCrossfade::weight_for_clip` past `2^53` ticks; clipped `egui`/`ImGui` retime cages strictly to their owning panes and rendered degenerate zero-width/zero-height cage handles cleanly in `egui`.

## [0.4.0] - 2026-12-20

Major evaluation architecture, local-cost editing, phase-preserving NLE envelopes, incremental retained view projection, customizable interaction/snap/capability policies, and `.dsbin` v2 tagged-section archive release across all crates while preserving `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` in `dopesheet-core`, `0 B` steady-state hot paths, transparent `.dsbin` v1 & legacy JSON migration, and tiered MSRV (`1.88` core/facade/ffi/wasm/bench, `1.95` egui, `1.97.1` imgui).

### Added

- **Immutable Concurrent Evaluation Plans & Unified `EvalPolicy` (`dopesheet-core`, `dopesheet`, `dopesheet-ffi`, `dopesheet-wasm`)**:
  - Split compiled playback topology from per-player mutable state: immutable `CompiledCurvePlan`, `CompiledQuatPlan`, and `CompiledGroupPlan` (carrying process-unique `PlanId`, `PublicationStamp`, `EvalPolicy`, `WriteLayout`, and `PlaybackRequirements`) share safely across threads/windows while each reader prepares an exclusive `0 B` `PlaybackScratch` + `PlaybackParams`.
  - Added orthogonal `EvalPolicy` (`MuteBehavior`, `LockEvalBehavior`, `SoloScope`, `SoloInheritance`, `SoloActivation`, `ZeroWeightEventPolicy`) with `EvalPolicy::playback()` (default: `SelfAndAncestors` mute, `EditOnly` lock, `Request` effective solo with ancestor inheritance), `EvalPolicy::raw()`, and `EvalPolicy::legacy_v03_*()` presets.
  - Added `PublishedPlayback` in `dopesheet`, concurrent C99 `DsCurvePlan` / `DsPlaybackScratch` handles in `dopesheet-ffi`, and compiled scalar batch evaluation (integer ticks & Q64.64 `TickReal`) in `dopesheet-wasm`.
- **SubSequence Composition Redesign (`dopesheet-core`)**:
  - Added document-level `LayerOrderPolicy { TrackTreePreorder, Explicit, LegacySlotOrder }` and `LayerStackDirection { TopDown, BottomUp }` (new docs default to `TrackTreePreorder`; migrated v1 docs preserve `LegacySlotOrder`).
  - Added 2D logical bindings (`LogicalSubSequenceBinding` with `InstanceSelector` × `ChannelSelector`), deterministic `InstancePathId` on `NestedEventHit`, pre-compiled `CompiledSubSequencePlan`, and pre-warmed `0 B` `SubSequenceWorkspace` with sparse `written_bits` / `touched_slots` preserving unbound slots bit-for-bit under clip fades.
- **Selection-Scoped Local Preview, Sparse Restore & Byte-Bounded History (`dopesheet-core`, `dopesheet`)**:
  - Added revision-bound SoA preview mirrors (`PreviewLimits`), `begin_local_lease` / `update_local_lease` (`22.6 ns` / `0 B` Live on 100k-key tracks), `PreparedEdit` bound to `PublicationStamp + Option<PreviewStamp>`, `prepare_lease` / `publish_prepared` (`690 ns` / `5,012 B` commit + history record; `5,825 B` end-to-end through `DopesheetWorkspace` & `WasmStudio`), `apply_owned`, and atomic simultaneous `EditOp::UpdateCurveKeys`.
  - Added full sparse `RestoreBatch` variants (`CurvePoints`, `QuatPoints`, `DiscretePoints`, `TrackProperties`, `TrackFlags`, `SiblingMove`, `Reparent`, `MarkerValue`, `ClipFields`, `TransitionValue`, `LinkMembership`, `ChannelGroupSlot`, `TimebaseSwap`) decoupling dirty `ChangeSet` from undo storage.
  - Added dual-bounded `HistoryLimits { max_entries, max_bytes, oversized_entry }` (`KeepNewest` / `DropAndReset`), `HeapFootprint` accounting (including `CurveEnvelopeTree::retained_bytes`), `HistoryJumpStamp` / `jump_to_stamped`, `Arc::try_unwrap` swap replay, and `clear_and_release`.
- **Decoupled NLE `FadeEnvelope` & `TransitionEnvelope` (`dopesheet-core`, `dopesheet`)**:
  - Added `FadeCurve { Linear, SmoothStep, CubicBezier, Exponential }`, clip-local signed-offset `FadeEnvelope`, `ClipFades`, and directed `TransitionEnvelope { phase, rising_clip }`.
  - Added customizable `NleEditOptions` (`FadeSplitPolicy { PreserveEnvelopePhase, RefitToClipBounds, RejectInsideFade }` and `CrossfadeEditPolicy { PreserveEnvelopePhase, RefitOverlap, RejectInsideTransition }`) shared across all NLE planners, feasibility bounds, `LiveReflow`, and `sample_clips`, plus OTIO split lineage & downgrade diagnostics.
- **Shared Row/Filter Index, Per-Layer Incremental Projection & Customizable Interaction (`dopesheet-core`, `dopesheet`, `dopesheet-egui`, `dopesheet-imgui`, `dopesheet-wasm`)**:
  - Added `TopologyIndex`, bottom-up `0 B` `FilterWorkspace` (`subtree_match` + `expanded_match` + temporary search expansion), `ExpandedRowIndex` (`128.4 µs` rebuild on 16,384 grouped rows, `11.4 ns` scroll window), and unified `TrackVisibilityScope` / `VisibilityQuery`.
  - Added owned `ChangeSet` + borrowed `ChangeScope<'a>`, bounded `PublicationLog` on `MultiViewHost` (preserving pane snapshots across commits), `ProjectionDamage` + `ViewUpdate<'a>`, and `0 B` per-layer fast paths (`107–200 ns` for hover, marquee, vertical scroll, Committed peer preview isolation, and WASM `update_snapshot`).
  - Added customizable `SnapPolicy`, `SnapScope`, `SnapTargetId`, `HysteresisPolicy`, `EditCapabilities` bitflags, `InteractionProfile` (`PendingDrag`, live axis-lock/temp-unsnap/fine-drag modifiers, `PlayheadHitMode`, `ArrowStepMode`, `MarqueeTargetMask`, `TimelineCommand`), `PaneLinkPolicy` with per-field echo prevention, and WASM `update_snapshot` / `snapshot_identity` / `dirty_ranges` / `copy_range_into`.
- **`.dsbin` v2 Tagged Sections & Bounded JSON v2 (`dopesheet-core`)**:
  - Added `.dsbin` v2 with length-delimited required/optional sections (`Core`, `FadeEnvelopes`, `TransitionEnvelopes`, `Composition`) under shared cumulative `DecodeLimits`, explicit `encode_doc_v1_compatible` (rejecting lossy downgrades), JSON `schema_version: 2`, and `TimelineDoc::from_json_str_with_limits` / `from_json_slice_with_limits`.
  - Expanded `dopesheet-bench` with the `incremental` Criterion suite (`179` total benchmarks across 8 suites) and 7 Release allocation gates.

### Changed (**Breaking**)

- Migrated canonical `Clip` to own `fades: ClipFades` and `CrossfadeEdge` to own `envelope: TransitionEnvelope` (legacy `fade_in`/`fade_out` and `TransitionCurve` remain via helpers and `LegacyClipDto`/`LegacyTransitionDto`).
- Default `.dsbin` encoding (`encode_doc`) now emits v2 (while `decode_doc` transparently auto-migrates v1 archives to `LegacySlotOrder` + linear envelopes); new `TimelineDoc`s default to `LayerOrderPolicy::TrackTreePreorder` and `NleEditOptions::preserve_phase()`.
- Deprecated `CompiledCurveBatch::evaluate_sync` in favor of immutable `CompiledCurvePlan` + explicit recompilation on topology changes.
- `TimelineHistoryPanel::jump_to` (ImGui) and stamped host jump APIs now accept `HistoryJumpStamp` to reject stale clicks after `HistoryLimits` eviction; WASM `copy_range_into` validates JS numeric parameters via `f64` before `usize` conversion.

### Fixed

- **P0**: Fixed `CompiledCurveBatch` / `ShardedCurveBatch` / C FFI silent unwritten output slots when distinct tracks issued duplicate full-weight `Override` writes to the same slot (replaced overlapping booleans with mutually exclusive `WriteLayout`).
- **P1**: Fixed `CurveBatchPlan::build` corrupting previous valid plans on out-of-bounds rebuilds and inverting write order on cross-1024-block slot remapping with equal request count.
- **P1**: Fixed multi-level non-divisible SubSequence timebases (`3 -> 1 -> 3 ticks/s`) dropping nested events depending on playback step size, eliminated 1-ULP unbound slot drift under clip fades, and preserved caller root `tracks` order & error atomicity.
- **P1**: Fixed overflow to `+∞` in partial-weight scalar `blend_override` for large finite inputs (`-1e308` / `+1e308` / `0.5`).
- **P1**: Fixed positive half-frame snap tie-break asymmetry, `Tick::MAX` frame bracketing, sub-tick Q64.64 ranking, long marker culling via `max_end()`, candidate feasibility filtering before snap ranking, multi-anchor `BothEdges`/`SelectionBounds` ranking, and grid fallback on infeasible grid points.
- **P1**: Fixed non-contiguous selection negative-scale reflection, post-reorder/collision auto-tangent neighbor recalculation, direct `replace_clip` losing reversed crossfade identity/phase, controlled `HistoryCommand` stale `DocumentStamp`, per-field tangent capability enforcement on `ReplaceCurveRange`/`SetCurveTrackKeys` and non-controlled gestures, linked-pane playback dropping `EvalInterval`s, and WASM curve buffer retention when leaving Graph/Split modes.
- Decoupled Time Snap vs Value Snap toggles, unified shortcuts/wheel scaling, fixed Graph marquee survivor consistency, and eliminated redundant per-frame row re-projection across `dopesheet-egui` and `dopesheet-imgui`.

## [0.3.0] - 2026-12-19

Host-ergonomics, anti-ABA runtime identity, NLE consolidation, and O(1) zero-allocation incremental playback snapshot release across `dopesheet-core`, `dopesheet`, `dopesheet-egui`, `dopesheet-imgui`, and `dopesheet-wasm` while keeping `.dsbin` v1 / JSON compatibility and tiered MSRV (`1.88` core/facade/ffi/wasm, `1.95` egui, `1.97.1` imgui).

### Added

- **Native Read-Only Interaction & Gesture Control (`dopesheet-core`, `dopesheet`)**:
  - Added `EditPolicy { Editable, ReadOnly }`, `GestureKind`, `GestureCancellation`, and `TimelineSession::edit_policy` / `set_edit_policy` / `active_gesture` / `has_active_mutation` / `captured_button` / `cancel_gesture`.
  - Added fine-grained zero-allocation `InputChanges` (`document`, `selection`, `playhead`, `playback`, `viewport`, `visibility`, `preview`, `overlay`) and `InputOutcome::captured_button` / `capture_active()`.
  - Added explicit `frame_all`, `frame_selection`, and `frame_visible` framing APIs with extreme-tick padding clamping, plus customizable `FrameKeyBehavior` (default DCC `F` = Frame All, `Shift+F` = Frame Selection) and `ShiftClickBehavior` (`Extend` / `Toggle`, preserving `Shift + ClipEdge` Roll).
  - Added `SelectionScope` aligning Retime Cage bounds and curve drags with active `TrackFilter` visibility, `SelectionSet` primary-item & mutator helpers, `PlaybackController` transport helpers, and inline zero-allocation `PlaybackIntervals`.
- **Runtime Instance Anti-ABA, Validation & Ownership (`dopesheet-core`, `dopesheet`)**:
  - Added first-class `DocumentStamp { instance_id, doc_id, history_head }` and `TimelineDoc::stamp()` / `validate_stamp()` across `LeaseId`, `EditDelta`, `EditPlan`, `CommitProposal`, `RestoreEdit`, `HistoryStack` (including `jump_to`), `TimelineSession`, and `update_view_snapshot`.
  - Added `DecodeLimits::intersect`, unified `Viewport2D::validate_for_projection`, `TimelineDoc::locking_track` / `ensure_track_editable` / O(1) `clip_owner` / `marker_owner`, and `HistoryStack::is_current` / `clear` / `reset_to_document`.
  - Added `MultiViewHost::reload_doc` (preserving pane `SessionId`s, preferences, and warm snapshot capacities), `close_pane` (releasing active leases), `reconcile_external_doc_edit`, and unified `TimelineEditor<'a>` borrowed facade.
- **NLE & Authoring Planners (`dopesheet-core`)**:
  - Hoisted `nle::move_feasibility` and `nle::plan_move` from interaction gestures into `nle`, eliminating the quadratic Cartesian event buffer and bounding `RigidWithHandles` boundary scans.
  - Added lock-enforcing, `NoChange`-aware field and structural planners (`plan_update_curve_key`, `plan_update_clip`, `plan_set_curve_settings`, `plan_set_curve_modifiers`, `plan_set_track_flags`, `plan_toggle_track_flag`, `plan_move_track`, `plan_move_sibling`, `plan_replace_curve_keys`, `plan_commit_proposal`) plus `BakeOptions::max_output_keys`, `ModifierBakePolicy`, and `estimate_bake_samples`.
- **Independent Row Projection & O(1) Pure-Playback Snapshots (`dopesheet-core`, `dopesheet`)**:
  - Added `project_track_rows` (`RowMetrics`, `VisibleTrackRow::effective_locked`) and `scroll_tracks` / `clamp_track_scroll`.
  - Added two-tier monotonic revisions (`DocumentRevisions { structure, data, timebase }` + `ViewRevisions { viewport, visibility, selection, playhead, overlay }` + `Tracked<T>`), `ViewStamp`, and `update_view_snapshot` with a `0 B` O(1) pure-playback fast path (~89 ns on 100k-key timelines).

### Changed (**Breaking**)

- Generalized `EditOutcome<T = EditDelta>` (`PlanOutcome = EditOutcome<EditPlan>`); `transaction::apply_delta`, `nle::apply_plan`, and all 10 NLE planners now return `EditOutcome::NoChange` on empty ops, zero-delta edits (after handle and ancestor-lock validation), same-position `MoveTrack`, and empty-effect edits without bumping `history_head`, clearing Redo, or invalidating peer leases.
- Split `SelectionRemap` into `replaced_keys` (broadcast to all panes including Redo/forward jumps) and `initiating_view` (originating pane only, including mixed collision + newly-inserted Duplicate/Paste destinations).
- Refactored `MultiViewHost` to own its panes keyed by `SessionId` (`create_pane -> Result<SessionId>`); `DopesheetWorkspace::from_doc` and `MultiViewHost::from_doc` now return `Result<Self>` and automatically invalidate dangling preview leases; `HistoryStack::record` returns `Result<()>` and `jump_to` / `jump_history` require `DocumentStamp`.
- Updated `dopesheet-egui`, `dopesheet-imgui`, and `dopesheet-wasm` to use `SessionId`-indexed `MultiViewHost` panes, `TimelineEditor`, `DocumentStamp`, `project_track_rows`, `frame_all`, `cancel_gesture`, and inline `PlaybackIntervals` (eliminating duplicate `DocumentStamp` / `EditTarget` / `ViewAccess`, Fit All selection hacks, GraphEditor double-snapshot hacks, and per-frame playback `Vec` allocations).

### Fixed

- Preserved `CubicHermite` incoming/outgoing quaternion derivatives across clipboard copy/paste/duplicate, time-axis mirror (swap + negate), and deletion of the last Hermite key when non-Hermite endpoints retain authored derivatives.
- Enforced ancestor `TrackFlags::LOCKED` across all curve processing planners (`bake`, `resample`, `simplify`, `smooth`, `clean`) and WASM processing entry points.
- Rejected crossfade-start boundary splits (`SplitInsideTransition`) that would invert transition fade direction due to `ClipId` ordering.
- Clicking a `HitTarget::TangentHandle` now auto-selects its parent key cleanly (and Toggle-click penetrates an active Retime Cage); `TimelineSession::sync_document` now prunes stale `ripple_tracks`.
- Fixed `CurveField::from_curve` panicking on valid extreme `Tick::MAX` curves, ImGui `CurvePreset` duplicate-click history/preview-viewport desync, false `preview_changed` on ordinary commits with no active lease, and WASM `Escape` / `cancel_interaction` leaving stale hover highlights.

## [0.2.0] - 2026-12-18

Major dependency modernization across the UI adapters, benchmark harness, and workspace crates while preserving MSRV `1.88` for the headless runtime and ABI crates.

### Changed

- **`dopesheet-egui`** (`egui 0.31` → `0.38`, MSRV `1.88` → `1.95`, **breaking**):
  - Upgraded `egui` to `0.38` (adopting `skrifa` + `vello_cpu` text rendering), migrating widgets, `egui_studio`, and headless tests to `Context::run_ui`, unified `egui::Panel`, `Ui::close()`, `Ui::scope_id()`, `TextEdit::align`, `Event::ModifiersChanged`, `Event::MouseWheel` (`phase`/`source`), and batched `TexturesDelta` handling.
  - Kept the library dependency on default-empty `egui = "0.38"` so host applications control font loading, while enabling `egui/default_fonts` and `png 0.18` in `[dev-dependencies]` for headless tests and `egui_studio`.
- **`dopesheet-imgui`** (`dear-imgui-rs 0.23.0` → `0.24.0`, MSRV `1.95` → `1.97.1`, **breaking**):
  - Upgraded `dear-imgui-rs`, `dear-app`, and `dear-imgui-wgpu` to `0.24.0` (Dear ImGui `1.93.1` + `wgpu 30`), migrating draw calls to closure-scoped `Ui::with_window_draw_list`, updated `Drag::build` and `ChildWindow::build` builders, `png 0.18`, and `pollster 1.0`.
- **Workspace Dependencies & Tiered MSRV**:
  - Upgraded `criterion` `0.5` → `0.8` (`dopesheet-bench`), `libm` `0.2.15` → `0.2.16`, `proptest` `1.7` → `1.12`, and `rayon` `1.10` → `1.12`.
  - Maintained MSRV `1.88` across `dopesheet-core`, `dopesheet`, `dopesheet-ffi`, `dopesheet-wasm`, and `dopesheet-bench`, and added dedicated CI MSRV verification for `dopesheet-egui` (`1.95.0`) and `dopesheet-imgui` (`1.97.1`).

## [0.1.0] - 2026-12-09

Initial public release of the Dopesheet timeline sequencer, dope sheet, and F-Curve curve-editor workspace.

### Added

- **`dopesheet-core`** (`#![no_std]` + `alloc`, `#![forbid(unsafe_code)]`, `wasm32-unknown-unknown`, MSRV 1.88):
  - **Canonical Time & Musical Maps**: Integer Flicks (`Tick(i64)`, default `705_600_000` ticks/s), limb-safe `TickReal` (`Q64.64`), rational `FrameRate`, NTSC drop-frame SMPTE timecode, segmented variable-BPM `TempoMap` ramps, rational `TimeSigMap` meters, and 3-tier `C0`-continuous `RulerSolver`.
  - **Curves, Processing, Modifiers & Rotations**: Monotonic 2D cubic Beziers with Bernstein monotonicity preservation, bounded RTSAFE Newton-Bisection inversion, `AutoClamped` and `AutoSmoothC2` tangent solvers, Blender-compatible easing families, wide-`i128` extrapolation, offline curve processing (`bake_curve`, `resample_curve`, closed-form & weighted `simplify_curve_bezier`, `smooth_curve`, `clean_redundant_keys`), non-destructive `CurveModifier` stacks (`Stepped`, `Noise`, `Wave`, `Limits`) with conservative analytic M4 bounds, and `Quat` Slerp / Squad / native lazy `CubicHermite` + Euler unrolling.
  - **Document Model, Preview Isolation & Atomic History**: Generational `SlotArena` with anti-ABA sparse `max_generation` high-water marks, process-unique `InstanceId`, SoA tracks (`CurveTrack`, `QuatTrack`, `DiscreteTrack`, `ClipTrack` with `max_end` and `ClipLoopMode`, `MarkerTrack` with `max_end`), lazy 4-ary M4 `CurveEnvelopeTree`, document-owned `PreviewWorkspace` leases (including ephemeral blank-tick scrubbing and `0 B` `SoftSelection` drags), atomic `EditDelta` (`ReplaceCurveRange`, `MoveTrack`, `EditOutcome::NoChange`), and `HistoryStack` (`entries`, `jump_to`).
  - **Transactional Two-Phase NLE**: Connected feasibility (`EditFeasibility`) and deterministic `EditPlan` across `Trim`, `Roll`, `Slip`, `Slide`, `Split` (`SplitInsideTransition` guard), `Ripple` (`AutoSplit`), `Overwrite`, `Insert`, and `RippleDelete` with single-authority crossfades and unified source-map handle validation.
  - **Zero-Allocation Runtime Evaluation**: `EvalCursor`, `CompiledCurveBatch` (64 B `CachedSpan`, L1-tiled blending, animated `LayerCurveRequest`, live `evaluate_view`), `CompiledQuatBatch`, `CompiledGroupBatch` (shared-axis deduplication), `SubSequenceResolver` (rational `i128` timebase conversion, ancestor-only cycle checks, crossfade blending, child events), `sample_clips`, and unfolded loop + curve-warp `sample_events_interval`.
  - **Authoring Sessions & Projection**: Multi-view `TimelineSession`, `TrackFilter`, bulk authoring ops (`KeyClipboard`, `Mirror`, `Quantize`, `BulkTangents`, `Breakdown`), `HitTest` (`hit_test_point`), `SnapEngine`, `RetimeCage`, `PlaybackController`, `LiveReflow` & `GhostOverlay` ripple previews, and `0 B` reusable `TimelineViewSnapshot` with `VisibleClipMediaSegment`, finite-`f64` Bezier clipping, and octave-locked M4 strips.
  - **Compact Binary & Serde Persistence**: Zero-dependency `#![no_std]` `.dsbin` v1 binary archive (`binary` feature) with CRC-32 framing, sparse generation high-water marks, and `DecodeLimits` peak-memory / validation-work budgets, plus validated `serde` DTO adapters.
- **`dopesheet`** (facade crate, MSRV 1.88):
  - `DopesheetWorkspace`, linked `MultiViewHost` + `TimelinePaneView`, and zero-allocation `format` label helpers.
  - Zero-new-dependency glTF 2.0 animation import/export (`gltf` feature) supporting `CUBICSPLINE` scalar/quaternion round-trip and strided/normalized/sparse accessors.
  - OpenTimelineIO JSON interchange (`otio` feature) with `LinearTimeWarp.1`, `FreezeFrame.1`, split metadata propagation, unknown `Effect` passthrough, and nested `Stack.1` `OtioBundle`.
  - Rayon-backed parallel batch evaluation (`parallel` feature: `ShardedCurveBatch` & `ShardedQuatBatch`) with global `SOLO` resolution, bitwise serial parity, and `0 B` steady-state allocation on warmed pools.
- **`dopesheet-imgui`** (`dear-imgui-rs 0.23`, MSRV 1.95):
  - `TimelineWidget` (`show` & `show_pane`), inline `CurveField`, hit-locked context menu, field-diff `TimelineInspector`, filterable/reorderable Track Outliner, `TimelineHistoryPanel`, `ClipContentPainter` waveform/thumbnail hooks, `0 B` `DrawListMut::path_*` rendering, and interactive/offscreen WGPU `studio` example.
- **`dopesheet-egui`** (`egui 0.31`, `#![forbid(unsafe_code)]`, MSRV 1.88):
  - Pure-Rust `egui` studio suite (`TimelineWidget`, `CurveField`, `TimelineInspector`, `TimelineHistoryPanel`, `ClipContentPainter`, multi-view support) with headless software-rasterized tests and `egui_studio` example.
- **`dopesheet-ffi`** (C99 ABI, MSRV 1.88):
  - `cdylib`/`staticlib`/`rlib` crate with strict C99 header (`include/dopesheet.h`), 22 ABI entry points, fixed-width `DsStatus`, TLS `ds_last_error()`, `catch_unwind` panic containment, explicit in-place vs disjoint buffer aliasing checks, C99 `c99_smoke.c` integration test, and Miri Tree-Borrows verification.
- **`dopesheet-wasm`** & **`examples/web-playground/`** (MSRV 1.88):
  - Safe `#![forbid(unsafe_code)]` JS-owned reusable typed-array bridge preserving exact `u32` generational IDs and `i64` ticks with bounded `.dsbin` import/export, plus a standalone zero-bundler 100k-key HTML5 Canvas2D studio web app.
- **`dopesheet-bench`** & **`fuzz/`** (unpublished verification suites):
  - 7 Criterion benchmark suites (161 measured cases), centralized `0 B` allocation gates, industrial soak stress tests (1M keys, 65k tracks, 10k-step state machine, 10k parser bombs, 8-thread C99 FFI), and 5 `cargo-fuzz` ASan libFuzzer targets.
