# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.6.0] - 2026-12-31

Dopesheet 0.6 makes single-stack engine Undo and host-gated commits first-class, separates interactive hover/selection/tangent controls from static snapshot geometry for zero-rebuild GPU curve editors, adds 48 B curve endpoint topology flags, direct M4 column envelope spans, 3-tier Y-axis viewport culling, skinless `TimeRangeBar`/`ValueRangeBar` geometry, explicit transport seek revisions, and optional `nle` feature slimming with WASM Schema 3 partial dirty ranges. See [`docs/HOST_INTEGRATION.md`](docs/HOST_INTEGRATION.md) for end-to-end engine, GPU, WASM, and C99 integration patterns.

### Highlights

- **Single-stack external engine Undo & host-gated commits**: Hosts can inspect, approve, or atomically roll back every persistent timeline mutation across linked panes and embed sparse `TimelineUndoRecord` values into their own Undo stack without full snapshot rebuilds.
- **Zero-rebuild static vs. interactive snapshot layering**: Hovering or changing selection (without `selected_only`) now updates only `TimelineViewSnapshot::interaction` at `0 B` while leaving static geometry buffers, `static_content`, and `storage` untouched.
- **GPU SDF curve endpoints, direct M4 column envelopes & 3-tier Y-axis culling**: Every curve segment carries 16-bit `SegmentEndpoints` and 8-bit `SegmentOriginFlags` within the existing `48 B` layout, `DenseCurveOutput::Envelope` emits pre-merged `16 B` `VisibleM4Span`s directly without X-bisection, and 3-tier Y-axis culling skips off-screen curves while keeping modifier control vs. evaluated curve visibility independent.
- **Explicit seek revisions, decoupled clocks & skinless range bars**: Monotonic `TransportRevisions` eliminate RAF/game-loop seek-while-playing frame jumps, `ClockBinding` decouples playback clocks from `PaneLinkPolicy`, and `TimeRangeBar` / `ValueRangeBar` provide toolkit-free range-slider geometry.
- **Optional `nle` slimming & WASM Schema 3 partial patches**: Curve-only builds can disable the default-on `nle` solver (`-12.6%` wasm32 core code section; `-16.3%` / `-547 KB` raw release `dopesheet-wasm --no-default-features`) while preserving 100% lossless `.dsbin` v2 archives, and WASM Schema 3 upgrades `dirty_ranges` to true 4-word sub-range patches across 54 separated buffers.

### Breaking Changes & Migration

- **Uniform controlled vs. policy-routed input**: `DopesheetWorkspace::handle_input` is now controlled (matching `MultiViewHost::handle_input` and `TimelineEditor::handle_input`) and never auto-publishes; use `dispatch_input` or `dispatch_input_with_gate` for policy-routed publishing, and remove calls to the deleted `handle_input_controlled` / `dispatch_input_controlled` aliases.

```rust
// Before (0.5): DopesheetWorkspace::handle_input auto-published
let outcome = workspace.handle_input(input)?;

// After (0.6): handle_input is always controlled; dispatch_input follows CommitPolicy
let outcome = workspace.dispatch_input(input)?;
// Or gate synchronously with host validation:
let (outcome, published) = workspace.dispatch_input_with_gate(input, |tx| decision(tx))?;
```

- **Static primitives split from `InteractionSnapshot`**: Removed embedded `selected` / `hovered` fields from `VisibleTrackRow`, `VisibleKeyMarker`, `VisibleCurveSegment`, `VisibleGraphKey`, `VisibleClip`, and `VisibleMarker`, and removed `all_selected` / `any_selected` from `SummaryKeyMarker`. Read selection, hover (`HoverTarget`), `dense_graph_keys`, `selected_dense_graph_keys`, and `tangent_handles` from `snapshot.interaction` (`InteractionSnapshot`). `UpdatedLayers` and `LayerRevisions` add `selection`, `hover`, `controls`, `interaction`, and `control_storage`.

```rust
// Before (0.5): selection lived on every static segment and key
for seg in &snapshot.curve_segments {
    let selected = matches!(seg, VisibleCurveSegment::CubicBezier { selected: true, .. });
}

// After (0.6): static geometry is immutable; query snapshot.interaction
for (idx, seg) in snapshot.curve_segments.iter().enumerate() {
    let selected = snapshot.interaction.is_curve_segment_selected(idx);
}
```

- **`VisibleCurveSegment` endpoint metadata & `Viewport2D::dense_curve_output`**: All four `VisibleCurveSegment` variants add `endpoints: SegmentEndpoints` and `origin: SegmentOriginFlags` (maintaining `size_of::<VisibleCurveSegment>() == 48`), and `Viewport2D` adds `dense_curve_output: DenseCurveOutput` (default `Polyline`).
- **Encapsulated `PlaybackController` & decoupled `ClockBinding`**: Direct field writes on `PlaybackController` and `TimelineSession::playback` are replaced with getters (`playhead()`, `state()`, `speed()`, `loop_mode()`, `revisions()`, `last_seek_cause()`) and tracked mutators (`seek`, `seek_with_cause`, `set_speed`, `set_loop_range`, `stop_at`, `adopt_state_preserving_revisions`, `reset_for_reload`). Linking panes with `PaneLinkPolicy` no longer changes clock ownership; configure clocks explicitly via `MultiViewHost::set_clock_binding`.

```rust
// Before (0.5): direct field read/write
let t = session.playback.playhead;
session.playback.speed = 2.0;

// After (0.6): tracked getters and mutators
let t = session.playback().playhead();
session.playback_mut().set_speed(2.0);
let seek_rev = session.playhead_seek_revision();
```

- **Removed `EvalPolicy::legacy_v03_*` presets**: Removed `legacy_v03_curve`, `legacy_v03_layer`, `legacy_v03_rotation`, and `legacy_v03_group`. `CompiledCurveBatch`, `CompiledQuatBatch`, `CompiledGroupBatch`, `evaluate_layers_batch`, `ShardedCurveBatch`, `ShardedQuatBatch`, and `dopesheet-ffi` batches now uniformly default to `EvalPolicy::playback()`; pass explicit `EvalPolicy` via `*_with_policy` constructors when custom mute/lock/solo rules are needed.
- **Optional `nle` feature**: `default` features in `dopesheet-core` and `dopesheet` are now `["edit", "nle", "std"]`; `edit` no longer enables `nle` automatically, and `otio` depends on `nle`.
- **WASM Schema 3**: `dopesheet-wasm` bumped `SCHEMA_VERSION` from `2` to `3` (54 buffers `0..=53`, separating static buffers from `selection`/`hover`/`controls` buffers, packing `SegmentEndpoints` and `SegmentOriginFlags` into `curve_data` word 3, adding `m4_spans`, persistent `curve_ranges`, and 4-word partial `dirty_ranges` `[buffer_id, offset, patch_len, new_total_len]`). `dopesheet-wasm` now exposes default-on `nle`, `binary`, and `demo` Cargo features.

```js
// Before (0.5, Schema 2): 3-word whole-buffer dirty_ranges
// [bufferId, start, len]

// After (0.6, Schema 3): 4-word true sub-range patches
for (let i = 0; i < patchLen; i += 4) {
  const [bufId, offset, len, newTotalLen] = [
    patches[i], patches[i + 1], patches[i + 2], patches[i + 3],
  ];
  // Resize JS buffer to newTotalLen, then copy_range_into(bufId, offset, len, dst.subarray(offset, offset + len))
}
```

### Added

- **Core & Workspace — Host-controlled transactions & external Undo**: Added `PreparedEdit::{delta, publication_stamp, preview_stamp}`, opaque move-only `TimelineUndoRecord` (`replay`, `try_replay`, `check_replay`, `can_coalesce_with`, `coalesce`, `estimated_bytes`), `HistoryStack::{jump_to_into, jump_to_stamped_into}`, `encode_doc_v1_compatible_into`, `CommitPolicy`, `HistoryPolicy`, `CommitDecision`, `PendingTransaction`, `PublishedTransaction`, `MultiViewHost::{pending_transaction, accept_pending, reject_pending, dispatch_input_with_gate, execute_command_with_gate, execute_outliner_command_with_gate, apply_external_delta, replay_undo, try_replay_undo, check_replay_undo, pending_undo_count, take_undo_record, drain_undo_records}` (lossless FIFO queue for multi-commit frames), and `SnapshotUpdate<'_>` (`update_snapshot_detailed`).
- **Core & Workspace — Transport, clocks, bounds & range bars**: Added `TransportRevisions`, `SeekCause`, `EvalInterval::{is_seek, direction, wrap_count, normalized_destination}`, `TimelineCommand::{JumpPrevMarker, JumpNextMarker}`, `ClockGroupId`, `ClockBinding`, `PanePlaybackInterval`, `MultiViewHost::step_playback_into`, clock-aware first-class transport methods on `MultiViewHost`, `DopesheetWorkspace`, and `TimelineEditor` (`pane_playback`, `play`, `pause`, `toggle_playback`, `seek`, `seek_with_cause`, `set_speed`, `set_loop_enabled`, `set_loop_range`, `step_frame`), complete reusable `PlaybackIntervals` (`clear`, `len`, `is_empty`, `capacity`, `reserve`, `with_capacity`, `Extend`, `FromIterator`, `IntoIterator`), O(tracks) `TimelineDoc::content_bounds`, `TimeBounds`, `BoundsScope`, session `work_range` / `set_work_range`, and pure-geometry `TimeRangeBar` / `ValueRangeBar` (`RangeBarConfig`, `RangeBarGeometry`, `RangeBarHit`, `TimeRangeDrag`, `ValueRangeDrag`, `jump_to`, plus workspace `time_window` / `value_window` / `begin_*_range_drag` / `jump_*_range_bar`).
- **Core — Layered projection, GPU curve metadata, M4 envelopes & zero-alloc authoring**: Added `HoverTarget` (covering `Key`, `TangentHandle` side, `ClipBody`, `ClipEdge`, `Marker`, and `Row`), O(1) `HoveredIndices` (`InteractionSnapshot::hovered_indices`, eliminating Pass-2 static-buffer scans), `InteractionSnapshot`, `SummarySelection`, `SegmentEndpointFlags` (`is_authored_cap`, `continues`, `is_internal_split`, `is_clipped`), `SegmentEndpoints`, `SegmentOriginFlags`, `VisibleCurveSegment::{track_id, color_token, endpoints, origin}`, `TimelineViewSnapshot::{curve_segments_for_track, m4_strips_for_track, graph_keys_for_track, m4_spans_for_track}`, `DenseCurveOutput::{Polyline, Envelope, Both}`, 16 B `VisibleM4Span`, `CurveEnvelopeTree::cached_full_bounds`, 3-tier Y-axis viewport culling, `CurveProcessingWorkspace` (`*_curve_into` zero-alloc curve processors), `TimelineSession::curve_selection_into`, and `ShardedQuatBatch::{compile_with_policy, compile_into_with_policy}`.
- **Desktop UI (`dopesheet-egui`, `dopesheet-imgui`)**: Added `PlaybackDrive::{Widget, Host}` for host-driven clocks, reusable `TimelineWidgetOutput::clear()` with `show_into` / `show_pane_into` preserving `PlaybackIntervals` overflow capacity at `0 B`, `DenseCurveOutput::Envelope` rendering, symmetric `TimelineWidgetOutput::pending_transaction` for `CommitPolicy::External` / `HistoryPolicy::External` across both adapters, and batched `egui::Mesh` rendering for keyframe diamonds, polylines, and M4 envelopes.
- **WebAssembly & Playground (`dopesheet-wasm`, `examples/web-playground/`)**: Upgraded to Schema 3 with true partial sub-range `dirty_ranges`, persistent `curve_ranges`, `m4_spans`, 13-word `hover_target` with O(1) buffer indices (eliminating `app.js` linear hover scans), `set_dense_curve_output`, `playhead_seek_revision`, `transport_revisions`, `time_bounds`, `set_work_range`, `time_range_bar` / `begin_time_range_drag` / `apply_time_range_drag` / `jump_time_range_bar`, symmetric `value_range_bar` / `begin_value_range_drag` / `apply_value_range_drag` / `jump_value_range_bar`, `JumpPrevMarker` / `JumpNextMarker`, slim `--no-default-features` support, and upgraded `wasm-bindgen` to `0.2.132` (`js-sys` `0.3.109`).

### Changed

- **Performance & memory compactness**: Replaced O(D×N) per-track `replace_tail` shifts with in-place same-length overwrites and batched multi-track staging; eliminated quadratic preview survivor scans, O(T×S) hit-test selection filters, O(T²) `TrackValueAxis` lookups, and O(N²) multi-track preview slot scans; compacted `CurveWrite` (`48 B -> 40 B` on x64, `32 B -> 24 B` on wasm32) and snapshot `segment_spans` (`16 B -> 8 B` via `Option<NonZeroUsize>`); reused committed span caches for untouched tracks during preview playback; and decomposed `staging::prepare`, `TimelineSession::pointer_move`, and `SnapEngine` to eliminate WASM monomorphization bloat (`pointer_move` `35.7 KB -> 2.0 KB`, `staging::prepare` `54.8 KB -> 3.3 KB` in wasm32 `.rlib` code section).

### Fixed

- **Core & Workspace**: Fixed reversed `Extrapolation::PingPong` spans omitting dual-value vertical jump connectors, stopped modifier-only edits from invalidating raw authored `CurveEnvelopeTree` caches, returned exact `0.0` / `width_px` in `TimeAxis::tick_to_x` for exact viewport boundary ticks, stopped `apply_*_field_edit` from requiring `EditCapabilities::HISTORY` (restoring `review_markers_only()` and external-history property edits), fixed `EditPolicy::from_capabilities` classifying `HISTORY`/`CLIPBOARD`-only sets as editable, and unified `Stop` target resolution (`work_range -> loop_range -> filtered content -> 0`) across native and WASM.
- **Desktop UI**: Eliminated per-keyframe diamond and per-polyline `Vec` allocations in `dopesheet-egui` via batched `egui::Mesh` rendering while preserving exact snapshot z-order across `CubicBezierShape` flushes.

Full diff: https://github.com/Latias94/dopesheet/compare/v0.5.0...v0.6.0

## [0.5.0] - 2026-12-23

Dopesheet 0.5 makes retained UI integration zero-diff, brings live zero-allocation editing to every track type, adds customizable keymaps and coalesced undo history, and ships major usability upgrades across the `egui`, Dear ImGui, WebAssembly, and C99 adapters.

### Highlights

- **Retained-layer snapshots without cloning**: `TimelineViewSnapshot` now exposes monotonic per-layer revisions, scroll-independent row coordinates, and O(1) per-row and per-curve slices so renderers can cache static layers and redraw only the playhead at 60 Hz.
- **Variable row heights and numeric Y-axis grids**: Tracks now support per-kind and per-track heights (`>= 1.0 px`) across Dope Sheet, Graph Editor, and Split views, paired with a public 1-2-5 `ValueAxis` tick solver.
- **Multi-track live editing across every track kind**: Live zero-allocation previews now cover quaternion, discrete, marker, and clip reflow drags alongside scalar curves, with live-aware runtime evaluators (`evaluate_quat_at_view`, `sample_clips_view`, `sample_events_interval_view`).
- **Unified property editing, coalesced undo, and keymaps**: Inspectors now share authoritative field planners and constant-memory undo coalescing (`CoalesceKey`), while sessions gain `KeyMap` presets (`default`, `blender`, `maya`, `daw`), a shared key clipboard, and `serde` persistence.
- **Upgraded desktop, WebAssembly, and C99 adapters**: `dopesheet-egui` and `dopesheet-imgui` gain Light Studio / High Contrast themes and draggable Split/Outliner sashes; `dopesheet-wasm` ships Schema 2 with offscreen static-layer caching in `examples/web-playground/`; `dopesheet-ffi` adds archive track discovery and Q64.64 real-time evaluation.

### Breaking Changes & Migration

- **`InputOutcome` pending actions**: The three separate pending fields (`pending_commit`, `pending_plan`, `pending_history`) are replaced by a single `pending_action: Option<PendingAction>` (`Clipboard`, `Curve`, `Timeline`, `History`), and `InputOutcome` adds `capture: CaptureEffect` and `committed: Option<CommitSummary>`. Match on `outcome.pending_action` (or use `DopesheetWorkspace::dispatch_input` / `MultiViewHost::dispatch_input`) when upgrading.
- **`dopesheet-imgui::ClipFieldEdit`**: Now re-exports `dopesheet::ClipFieldEdit`, where `FadeEnvelope` accepts `Option<FadeEnvelope>` so callers can also clear fades:

```rust
// Before (0.4)
ClipFieldEdit::FadeEnvelope { incoming, envelope }
// After (0.5)
ClipFieldEdit::FadeEnvelope { incoming, envelope: Some(envelope) }
```

- **Stricter viewport validation**: `Viewport2D::validate_for_projection()` now rejects non-finite `px_per_tick()`, row heights below `1.0 px`, and `ViewMode::Split { split_ratio }` outside `0.1..=0.9` (use `Viewport2D::clamp_split_ratio`). `Viewport2D::set_layout_anchored` is limited to uniform row heights; use `TimelineSession` for variable-height anchoring.
- **Cross-instance paste safety**: `TrackMapping::SameTracks` now requires matching `InstanceId` in addition to `DocId`; pass `TrackMapping::SingleTargetTrack` or `TrackMapping::Remap` when pasting across distinct document instances.
- **WASM Schema 2**: `dopesheet-wasm` bumped `SCHEMA_VERSION` from `1` to `2`. Existing buffers `0..=36` keep the same layout, while buffers `37..=39` add `row_indices`, `row_content_y`, and `retime_cage`. Discrete JS number arguments now reject negative, fractional, non-finite, or out-of-range values.

### Added

- **Core — Retained projection & axes**: Added `LayerRevisions` (`static_content`, `non_playhead`, `ruler`, `rows`, `geometry`, `curves`, `playhead`, `overlay`, `storage`), `RowHeightPolicy` (`Uniform`, `ByKind`), per-track height overrides, unified `TimelineViewSnapshot::visible_rows` across all view modes, `VisibleTrackRow::{row_index, content_y_px}`, `RowPrimitiveRanges`, `CurvePrimitiveRanges`, optional zero-allocation `SnapshotTextPool`, `TimeAxis`, `RowAxis`, `ScrollAlignment`, `ValueAxis` / `TrackValueAxis` / `ValueTickSolver`, and `format_axis_value_with_step`.
- **Core — Multi-track live preview & evaluation**: Extended `PreviewWorkspace` with live leases for `Quat`, `Discrete`, `Marker`, and `Clip` (`LiveReflow`), added `evaluate_quat_at_view`, `sample_clips_view` (reading live curve time-warps), and `sample_events_interval_view`, and enabled multi-track/group summary dragging, Retime Cage across all timed tracks (with Hermite derivative scaling on quaternion tracks), and interactive marker body/edge dragging.
- **Core & Workspace — Property edits, coalescing & keymaps**: Added `KeyFieldEdit`, `ClipFieldEdit`, and `MarkerFieldEdit` planners, constant-memory `HistoryStack::record_coalesced` (`CoalesceKey` + `break_coalescing`), `KeyMap` presets (`default`, `blender`, `maya`, `daw`), 13 new `TimelineCommand`s, workspace-owned key clipboard, `serde` persistence for `Viewport2D`, `KeyMap`, `TrackFilter`, and `SessionPreferences`, auto-linking pane mutators (`mutate_viewport`, `set_view_mode`, `set_ruler_mode`, `set_retime_cage_enabled`, `set_row_height_policy`, `set_track_row_height`, `set_key_map`), `OutlinerCommand`, `PaneQuery`, zero-allocation `HistoryStack::entries_iter`, and `const fn intersect` / `tighten` across all five resource-budget types (`DecodeLimits`, `HistoryLimits`, `PreviewLimits`, `SubSequenceBudgets`, `GltfImportLimits`).
- **Desktop UI (`dopesheet-egui`, `dopesheet-imgui`)**: Added Light Studio and High Contrast themes, draggable Split and Outliner sashes, variable-height zebra striping and markers, 1-2-5 `ValueAxis` grids, dynamic-width playhead readouts, clip label scrims, unified context-menu and shortcut clipboards, coalesced Inspector editing with `Esc` cancel, and retained metadata (`layer_revisions`, `row_metrics`, `capture`, `committed`) on `TimelineWidgetOutput`.
- **C99 FFI (`dopesheet-ffi`)**: Added archive track discovery (`ds_doc_tracks`, `ds_doc_track_at`, `ds_doc_timebase`), Q64.64 real-time evaluation across curve, quaternion, and group plans (`*_evaluate_real`), and `ds_decode_limits_tighten`.
- **WebAssembly (`dopesheet-wasm`, `examples/web-playground/`)**: Upgraded to Schema 2 (40 buffers), added retained revision/capture/commit getters, `value_axis_ticks`, row-height and keymap APIs, and offscreen static-layer caching in the playground.

### Fixed

- **Core & Workspace**: Fixed Split-mode downward marquee drags dropping clips across the pane boundary, clipped horizontal marquee hit bounds to the canvas, preserved atomicity when a linked peer has an invalid viewport, propagated restored marquee selections on unoriginated edits (`apply_edit`, `undo`, `redo`, `jump_history`), resolved incompatible SMPTE drop-frame rulers on `reload_doc`, and preserved `VisibleCrossfade` weight precision past `2^53` ticks.
- **Desktop UI**: Fixed `dopesheet-egui` missing `egui-winit` native `Event::Copy` / `Event::Paste` and `Esc` / arrow focus retention during canvas drags, prevented two `dopesheet-imgui` timelines in one window from both executing destructive shortcuts, unified context-menu and shortcut clipboards, refreshed hover/cursor state when the timeline moves under a stationary pointer, clipped retime cages strictly to their owning panes, and bound `Shift+=` (`+`) to zoom in on US keyboards.
- **WebAssembly & Playground**: Restored `WasmStudio::playhead_x_px()`, fixed chorded mouse-button drag release when another button remains held, and blocked keyboard auto-repeat from re-firing destructive edit shortcuts.

Full diff: https://github.com/Latias94/dopesheet/compare/v0.4.0...v0.5.0

## [0.4.0] - 2026-12-20

Major evaluation architecture, local-cost editing, phase-preserving NLE envelopes, incremental retained view projection, customizable interaction/snap/capability policies, and `.dsbin` v2 tagged-section archive release across all crates while preserving `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` in `dopesheet-core`, `0 B` steady-state hot paths, transparent `.dsbin` v1 & legacy JSON migration, and tiered MSRV (`1.88` core/facade/ffi/wasm/bench, `1.95` egui, `1.97.1` imgui).

### Added

- **Immutable Concurrent Evaluation Plans & Unified `EvalPolicy` (`dopesheet-core`, `dopesheet`, `dopesheet-ffi`, `dopesheet-wasm`)**:
  - Split compiled playback topology from per-player mutable state: immutable `CompiledCurvePlan`, `CompiledQuatPlan`, and `CompiledGroupPlan` share safely across threads/windows while each reader prepares an exclusive `0 B` `PlaybackScratch` + `PlaybackParams`.
  - Added orthogonal `EvalPolicy` (`EvalPolicy::playback()`, `EvalPolicy::raw()`, and `EvalPolicy::legacy_v03_*()` presets), `PublishedPlayback` in `dopesheet`, concurrent C99 `DsCurvePlan` / `DsPlaybackScratch` handles in `dopesheet-ffi`, and compiled scalar batch evaluation in `dopesheet-wasm`.
- **SubSequence Composition Redesign (`dopesheet-core`)**:
  - Added document-level `LayerOrderPolicy` and `LayerStackDirection`, 2D logical bindings (`LogicalSubSequenceBinding`), deterministic `InstancePathId` on `NestedEventHit`, pre-compiled `CompiledSubSequencePlan`, and pre-warmed `0 B` `SubSequenceWorkspace`.
- **Selection-Scoped Local Preview, Sparse Restore & Byte-Bounded History (`dopesheet-core`, `dopesheet`)**:
  - Added revision-bound SoA preview mirrors (`PreviewLimits`), `begin_local_lease` / `update_local_lease` (`22.6 ns` / `0 B` Live on 100k-key tracks), `PreparedEdit` (`prepare_lease` / `publish_prepared`), and atomic simultaneous `EditOp::UpdateCurveKeys`.
  - Added full sparse `RestoreBatch` variants, dual-bounded `HistoryLimits` (entry count + estimated bytes), `HistoryJumpStamp` / `jump_to_stamped`, and `clear_and_release`.
- **Decoupled NLE `FadeEnvelope` & `TransitionEnvelope` (`dopesheet-core`, `dopesheet`)**:
  - Added `FadeCurve` (`Linear`, `SmoothStep`, `CubicBezier`, `Exponential`), clip-local `FadeEnvelope`, `ClipFades`, directed `TransitionEnvelope`, customizable `NleEditOptions` (`PreserveEnvelopePhase` / refit / reject), and OTIO split lineage & downgrade diagnostics.
- **Shared Row/Filter Index, Incremental Projection & Customizable Interaction (`dopesheet-core`, `dopesheet`, `dopesheet-egui`, `dopesheet-imgui`, `dopesheet-wasm`)**:
  - Added `TopologyIndex`, `0 B` `FilterWorkspace`, `ExpandedRowIndex`, `ChangeSet` / `PublicationLog`, `ProjectionDamage` + `0 B` per-layer fast paths, customizable `SnapPolicy`, `EditCapabilities`, `InteractionProfile`, `PaneLinkPolicy`, and incremental WASM `update_snapshot` / `dirty_ranges` / `copy_range_into`.
- **`.dsbin` v2 Tagged Sections & Bounded JSON v2 (`dopesheet-core`)**:
  - Added `.dsbin` v2 with length-delimited required/optional sections under shared cumulative `DecodeLimits`, explicit `encode_doc_v1_compatible`, JSON `schema_version: 2`, and bounded JSON readers.

### Changed (**Breaking**)

- Migrated canonical `Clip` to own `fades: ClipFades` and `CrossfadeEdge` to own `envelope: TransitionEnvelope` (legacy helpers and DTOs remain for migration).
- Default `.dsbin` encoding (`encode_doc`) now emits v2 while `decode_doc` transparently auto-migrates v1 archives; new `TimelineDoc`s default to `LayerOrderPolicy::TrackTreePreorder` and `NleEditOptions::preserve_phase()`.
- Deprecated `CompiledCurveBatch::evaluate_sync` in favor of immutable `CompiledCurvePlan`.
- `TimelineHistoryPanel::jump_to` (ImGui) and stamped host jump APIs now accept `HistoryJumpStamp`; WASM `copy_range_into` validates JS numeric parameters via `f64` before `usize` conversion.

### Fixed

- Fixed `CompiledCurveBatch`, `ShardedCurveBatch`, and C FFI leaving output slots unwritten when distinct tracks issued duplicate full-weight `Override` writes to the same slot, and fixed `CurveBatchPlan::build` error atomicity and cross-block write ordering.
- Fixed nested SubSequence event drops across non-divisible timebases, eliminated 1-ULP unbound slot drift under clip fades, and prevented `+∞` overflow in large finite scalar `blend_override`.
- Fixed snap tie-break symmetry, `Tick::MAX` frame bracketing, long marker culling, feasibility filtering before snap ranking, and grid fallback on infeasible snap targets.
- Fixed non-contiguous negative-scale reflection, auto-tangent neighbor recalculation after reordering, reversed crossfade preservation in `replace_clip`, tangent capability enforcement, linked-pane `EvalInterval` forwarding, and WASM curve buffer cleanup when leaving Graph/Split modes.
- Decoupled Time Snap and Value Snap toggles, unified shortcuts and wheel scaling, fixed Graph marquee survivor consistency, and removed redundant per-frame row re-projection in `dopesheet-egui` and `dopesheet-imgui`.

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
