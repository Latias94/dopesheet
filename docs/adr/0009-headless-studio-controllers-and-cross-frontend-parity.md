# ADR-0009: Headless `dopesheet::studio` Controllers and Cross-Frontend Parity

- **Status**: Accepted
- **Date**: 2027-01-02

## Context & Problem Statement

Dopesheet ships three distinct interactive Studio frontends — `dopesheet-egui` (pure-Rust `egui 0.38`), `dopesheet-imgui` (`dear-imgui-rs 0.24` WGPU), and `dopesheet-wasm` + `examples/web-playground` (zero-bundler HTML5 Canvas 2D) — plus custom engine hosts integrating via Rust or WASM.

Before v0.7.0, each frontend independently reimplemented toolbar toggle rules, right-click context menu construction and action routing, Outliner inline rename drafts and filter-chip synchronization, compound RGBA/XYZ inspector drag lifecycles, horizontal/vertical range-bar domain padding, drag-feedback HUD formatting, keyboard `Tab` panel focus rings, and L/R track-name symmetry heuristics. As the feature surface grew to 7 NLE tools, `GhostCurveBank`, `CurveIsolationMode`, `DiscreteKind`/`PayloadMetaTable`, `QuatTrack` Graph Editor modes, `RULER_PINNED` markers, and nested `SequenceWorkspace` breadcrumbs, duplicating these state machines across three toolkits caused behavioral drift, stale-stamp race bugs, split-brain multi-Undo drags, and repeated bug fixes across adapters.

## Decision Drivers

- Maintain **one single source of truth (SSOT)** for all Studio interaction state machines, semantic color tokens, layout math, focus arbitration, and command planning so `egui`, `imgui`, and `web-playground` behave identically.
- Preserve `#![no_std] + alloc` and `#![forbid(unsafe_code)]` portability inside `dopesheet::studio` so custom `no_std` engines and slim WASM targets can reuse the controllers without pulling any UI toolkit or `serde`.
- Keep all mutating controller workflows (`InlineRenameState`, `ContextMenuModel`, `CompoundEditSession`, `OutlinerController`) bound to explicit `DocumentStamp` / `PreviewStamp` validation and compatible with all four `CommitPolicy × HistoryPolicy` combinations.
- Keep `dopesheet-core` focused strictly on canonical model, evaluation, transactions, and projection without polluting the kernel with UI shell idioms (toolbars, breadcrumbs, palette tokens, L/R track naming conventions).

## Considered Options

1. **Keep Studio state machines inside each frontend adapter (`egui`, `imgui`, `web-playground`)**: Rejected due to triple maintenance cost, recurring cross-frontend parity bugs (e.g., Razor guide not clearing on tool switch, multi-Undo color picker drags, inconsistent right-click target locking), and inability for custom Rust engine hosts to reuse tested controllers.
2. **Put Studio UI controllers directly into `dopesheet-core`**: Rejected because UI shell concepts (palette RGB tokens, toolbar groupings, breadcrumb bars, L/R track-name heuristics) do not belong in the minimal runtime/authoring kernel.
3. **Consolidate all headless Studio controllers inside `#![no_std] + alloc` `dopesheet::studio` in the facade crate** *(Chosen)*: Gives every adapter and custom Rust host one tested, toolkit-agnostic controller layer while keeping `dopesheet-core` minimal and adapters strictly thin rendering/input shims.

## Decision Outcome

Consolidate all toolkit-agnostic Studio state machines, formatting, palette tokens, and command planners inside `crates/dopesheet/src/studio/` (`#![no_std] + alloc`, `#![forbid(unsafe_code)]`, gated by `feature = "edit"`):

1. **Palette & Layout SSOT (`palette`, `layout`)**:
   - `TimelinePalette` defines semantic `Rgba8` tokens shared across all 3 frontends, including `marker_color(color_token)` (`0` = default, `1..=8` = curated palette, `0x8000_0000 | RRGGBB` = direct RGB24).
   - `SplitLayout`, `HeaderRowGeometry`, `HoverTracker`, `FocusArbitration`, `key_allows_repeat`, and `StudioFocusRing` (`Toolbar -> [Breadcrumb] -> Outliner -> TimelineCanvas -> Inspector`, automatically skipping `Breadcrumb` when unnested) unify split geometry, keyboard focus arbitration, and `Tab` / `Shift+Tab` panel traversal without leaking keys into text inputs or canvas shortcuts.
2. **Toolbar & Breadcrumb Controllers (`toolbar`, `breadcrumb`)**:
   - `ToolbarState::from_session` projects all active Studio modes (`EditToolMode`, snapping, `ExtrapolationVisibility`, `QuatGraphMode`, `CurveIsolationMode`, `GhostCurveBank`, clip warp overlay, follow mode, loop, retime cage, view mode, pinned count).
   - `apply_toolbar_action` applies declarative `ToolbarAction` transitions consistently across frontends (including clearing stale `RazorPreview` strictly when leaving `EditToolMode::Razor`).
   - `BreadcrumbBarModel::from_nav_stack` projects `SubSequenceNavStack` into clickable breadcrumbs and resolves target pop depths (`target_depth_for_click`).
3. **Outliner & Range-Bar Controllers (`outliner`, `viewport_bars`)**:
   - `OutlinerController` owns Shift range selection, atomic release-commit M/S/L Drag-Paint, and 3-zone track reparenting (`DropZone::{Above, InsideGroup, Below}`) reusing `plan_move_track`.
   - `InlineRenameState` manages `DocumentStamp`-validated `F2` rename drafts via `plan_rename_track`; `FilterChipState` round-trips structured filter chips (`name_query`, `animated_only`, `selected_only`, `has_modifiers_only`, `locked_filter`, `kind_mask`) with `TrackFilter`.
   - `ViewportBarsController` wraps `TimeRangeBar` and `ValueRangeBar` with anchored drag domains, padded content unions, and `value_bar_interactive` (disabling raw Y-bar drags when effective Y-axis is `Normalized`).
4. **Inspector, Single-Undo Compound Editing & Context Menus (`inspector`, `context_menu`, `curve_field`, `history`, `feedback`, `symmetry`)**:
   - `InspectorModel` projects locked snapshots for scalar keys, clips, markers, `DiscreteTrack` metadata, `QuatTrack` hemisphere discontinuities, and multi-channel `ChannelGroup` compounds (`inspect_compound`).
   - `CompoundEditSession` drives `Begin -> Live Update -> Non-Consuming prepare_commit -> Single Commit / Cancel` using a `PreviewWorkspace` multi-key lease so RGBA pickers and XYZ scrubbers show live multi-pane previews while emitting **one** Undo entry under both `Immediate` and `External` policies.
   - `ContextMenuModel` locks right-click targets against `DocumentStamp`, builds declarative `MenuEntry` trees filtered by `EditCapabilities`, and routes execution through `ContextMenuModel::execute_action` returning structured `ContextExecutionPlan::{NoChange, SessionOnly, Copied, Edit, BeginRename, DrillIntoClip}`.
   - `curve_field` (unit-aware parse/format/drag speeds), `history` (`HistoryPanelModel`), `feedback` (`DragFeedbackCapsule` / `format_drag_feedback`), and `symmetry` (`mirror_track_name` / `resolve_mirror_target_tracks`) eliminate remaining formatting and heuristic duplication across frontends.

## Consequences & Trade-offs

- **Gains**: Guaranteed behavioral parity across `dopesheet-egui`, `dopesheet-imgui`, and `dopesheet-wasm` / `web-playground`; single place to enforce `DocumentStamp`, `EditCapabilities`, and `CommitPolicy::External` invariants; reusable by third-party Rust engine editors under `no_std + alloc`.
- **Costs**: Thin adapters must translate toolkit-specific pointer/focus events into `dopesheet::studio` calls rather than mutating widgets ad hoc; WASM exposes low-frequency panel state via a `serde`-free JSON bridge encoding 64-bit IDs/ticks as decimal strings with explicit stamp validation.
