# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.5.0] - 2026-12-23

Dopesheet 0.5 focuses on making retained UI integration effortless, bringing multi-track live editing to all track types, and polishing the desktop (`egui` / Dear ImGui), WebAssembly, and C99 adapters.

### Added

#### Retained Rendering & Coordinate Axes
- **Per-layer snapshot revisions (`LayerRevisions`)**: `TimelineViewSnapshot` now tracks monotonic revisions per layer (`static_content`, `non_playhead`, `ruler`, `rows`, `geometry`, `curves`, `playhead`, `overlay`, `storage`), allowing renderers to cache static layers and redraw only the playhead at 60 Hz without cloning snapshots.
- **Variable row heights & unified row list**: Added `RowHeightPolicy` (`Uniform` / `ByKind`) and per-track height overrides (`>= 1.0 px`). `TimelineViewSnapshot::visible_rows` is now shared across Dope Sheet, Graph Editor, and Split modes, with scroll-independent `row_index` and `content_y_px` fields.
- **O(1) per-row and per-curve primitive slicing**: Added `RowPrimitiveRanges` and Graph-side `CurvePrimitiveRanges` (`row_ranges`, `row_*`, `curve_ranges`, `*_for`), plus an optional zero-allocation `SnapshotTextPool` for packed labels.
- **Numeric `ValueAxis` & 1-2-5 grid ticks**: Added `ValueAxis`, `TrackValueAxis`, `ValueTickSolver`, and step-aware `format_axis_value_with_step`, alongside symmetric `TimeAxis`, `RowAxis`, `ScrollAlignment`, and anchored row-height scaling (`set_row_height_anchored`).

#### Multi-Track Live Editing & Evaluation
- **Unified live previews across all track kinds**: `PreviewWorkspace` now supports live, zero-allocation dragging for `Quat`, `Discrete`, `Marker`, and `Clip` (`LiveReflow`) tracks in addition to scalar curves.
- **Live-aware runtime evaluators**: Added `evaluate_quat_at_view`, `sample_clips_view` (including live curve time-warps), and `sample_events_interval_view` so runtime playback can read directly from an active preview lease.
- **Multi-track & marker gestures**: Added Dope Sheet multi-track key and group summary dragging, Retime Cage across all timed tracks (preserving quaternion Hermite curve shapes under time scaling and negative reversal), and interactive marker body drag and range-marker edge trimming.

#### Property Editing, History Coalescing & Keymaps
- **Unified property edits**: Added `KeyFieldEdit`, `ClipFieldEdit`, and `MarkerFieldEdit` planners and workspace helpers so inspectors edit keys, clips, fades, and markers through one validated path.
- **Coalesced undo history**: Added `HistoryStack::record_coalesced` (`CoalesceKey` + `break_coalescing`) so continuous inspector scrubs fold into a single undo entry with constant memory usage.
- **Customizable keymaps & session persistence**: Added `KeyMap` with built-in `default`, `blender`, `maya`, and `daw` presets, 13 new `TimelineCommand`s (copy/paste, duplicate, jump key, nudge, zoom, split, retime cage toggle, select/clear all), a shared workspace key clipboard, and `serde` support for `Viewport2D`, `KeyMap`, `TrackFilter`, and `SessionPreferences`.

#### Host Ergonomics & Safety
- **Structured input effects**: `InputOutcome` now reports pointer-capture transitions (`CaptureEffect`), fine-grained `InputChanges` (`zoom_changed`, `scroll_changed`), and semantic `CommitSummary` (operation kind, counts, primary item, and label) without requiring hosts to snapshot and diff selections.
- **Safe pane helpers & budget tightening**: Added auto-linking pane mutators (`mutate_viewport`, `set_view_mode`, `set_ruler_mode`, `set_retime_cage_enabled`, `set_row_height_policy`, `set_track_row_height`, `set_key_map`), `OutlinerCommand`, `PaneQuery`, zero-allocation `HistoryStack::entries_iter`, and `const fn intersect` / `tighten` across all five resource-budget structs (`DecodeLimits`, `HistoryLimits`, `PreviewLimits`, `SubSequenceBudgets`, `GltfImportLimits`).

#### Desktop UI, C99 FFI & WebAssembly
- **`dopesheet-egui` & `dopesheet-imgui`**: Added Light Studio and High Contrast themes, draggable Split and Outliner sashes, variable-height zebra striping and markers, 1-2-5 `ValueAxis` grids with badge collision avoidance, dynamic-width playhead readouts, clip label scrims, unified context-menu and shortcut clipboards, coalesced Inspector editing with `Esc` cancel, and full retained metadata on `TimelineWidgetOutput`.
- **`dopesheet-ffi`**: Added archive track discovery (`ds_doc_tracks`, `ds_doc_track_at`, `ds_doc_timebase`), Q64.64 real-time evaluation for curve, quaternion, and group plans (`*_evaluate_real`), and `ds_decode_limits_tighten`.
- **`dopesheet-wasm` & Web Playground**: Upgraded to `SCHEMA_VERSION = 2` (40 buffers adding `row_indices`, `row_content_y`, and `retime_cage`), strict JS numeric boundary checks, retained revision and capture getters, `value_axis_ticks`, and offscreen static-layer caching in `examples/web-playground/` (`0.00 ms` static rebuild during 100k-key playback).

### Changed (**Breaking**)

- **`InputOutcome` pending actions**: Replaced the three separate pending fields (`pending_commit`, `pending_plan`, `pending_history`) with a single `pending_action: Option<PendingAction>` (`Clipboard`, `Curve`, `Timeline`, `History`), and added `capture: CaptureEffect` and `committed: Option<CommitSummary>`.
- **`dopesheet-imgui::ClipFieldEdit`**: Now re-exports `dopesheet::ClipFieldEdit`. Update `ClipFieldEdit::FadeEnvelope { incoming, envelope }` call sites to pass `envelope: Some(envelope)` (or `None` to remove the fade).
- **Stricter viewport & paste validation**:
  - `Viewport2D::validate_for_projection()` now rejects non-finite `px_per_tick()`, row heights below `1.0 px`, and Split ratios outside `0.1..=0.9` (use `Viewport2D::clamp_split_ratio`).
  - `Viewport2D::set_layout_anchored` is limited to uniform row heights; use `TimelineSession` for variable-height anchoring.
  - `TrackMapping::SameTracks` paste now requires matching `InstanceId` as well as `DocId`; use `SingleTargetTrack` or `Remap` across document instances.
- **WASM Schema 2**: `dopesheet-wasm` bumped `SCHEMA_VERSION` from `1` to `2`. Buffers `0..=36` keep their existing layout; buffers `37..=39` add `row_indices`, `row_content_y`, and `retime_cage`. Discrete JS number inputs now reject negative, fractional, non-finite, or out-of-range values.
- **Internal layout**: `MultiViewHost`'s publication log now uses `VecDeque`, and Graph-only header rows now share `TimelineViewSnapshot::visible_rows`.

### Fixed

#### Core & Multi-View Workspace
- **Selection & marquee**: Fixed Split-mode downward marquee drags dropping clips across the pane boundary, clipped horizontal marquee bounds to the canvas, unified marquee and rendering row centers, excluded ephemeral breakdown keys from `SelectAll`, and kept live peer-pane marquee selections aligned with active previews.
- **Retime Cage & previews**: Kept Dope Sheet cage bounds synchronized across collapse, reorder, filter, and selection changes; ignored scrolled-off cages during hit testing; matched Ripple AutoSplit live crossfade phase with committed NLE results; validated crossfade media handles in `update_clip_preview_lease`; and kept single-key `Quat`/`Discrete` commits sparse.
- **Controlled editing & capabilities**: Allowed marker-only sessions (`MARKER_EDIT`) to approve marker drags, re-checked command capabilities (`CLIPBOARD`) on controlled `DuplicateSelection`, bound delayed clipboard actions to their original document stamp and playhead tick, and avoided wiping the key clipboard when copying clip/marker-only selections.
- **Axis math, history & multi-pane sync**: Fixed `ValueAxis` precision under large offsets and extreme zoom, direction-aware scroll rounding for `ScrollAlignment`, SMPTE drop-frame reconciliation on `reload_doc`, cross-pane `CaptureEffect::Release` delivery, external preview reconciliation on empty history jumps and `TickDt`, and bounded memory for coalesced transition edits.

#### Desktop UI (`egui` / `ImGui`) & Web Playground
- **Inspector safety**: Prevented active ImGui marker text inputs from overwriting edits from another pane or reload, staged marker/fade keyboard edits so `Esc` discards cleanly without leaving reverse undo entries, preserved full `i64` tick precision in egui fade fields, guarded embedded NUL characters in ImGui labels, and fixed dynamic incoming/outgoing fade ID collisions.
- **Shortcuts, focus & hit testing**: Handled `egui` native `Event::Copy`/`Paste` alongside raw shortcuts, kept `Esc` drag cancellation and arrow stepping working under `egui` focus management, scoped ImGui shortcuts to one active timeline per window, prevented Split sash right-clicks from reopening stale context menus, clamped short-row `M/S/L` buttons (exposing flags in row menus when collapsed), and refreshed hover/cursor state when the scene moves under a stationary pointer.
- **Rendering & Web resilience**: Fixed variable-height marker painting, Light Studio selected range-marker text contrast, narrow-window Outliner width preservation, short/deep-zoom Y-axis labels, and Web Playground chorded mouse-button drag release, key-repeat filtering, and post-error full buffer resync.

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
