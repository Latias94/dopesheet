# Dopesheet Host Integration Best Practices (`v0.8.0`)

This guide captures production patterns for embedding `dopesheet` inside a game engine, custom GPU/SDF curve editor, desktop DCC tool, browser WebAssembly studio, or native C/C++ runtime. Every pattern below maps directly to a zero-allocation, branch-safe contract enforced by the release-allocation gates.

---

## 1. Choose the Right Feature Profile

Select the smallest profile matching your host so you never pay compile-time or binary-size overhead for unused subsystems.

| Host Role | Recommended Cargo Dependency | Included | Excluded |
|---|---|---|---|
| **Game runtime player (`no_std + alloc`)** | `dopesheet-core = { version = "0.7", default-features = false, features = ["eval", "binary"] }` | `time`, `id`, `model`, `curve`, `eval`, `sample_motion_path_2d`, `.dsbin` v2 Tags `1..=7` & v1 | Authoring, rulers, M4, NLE, `std` |
| **Curve & DopeSheet editor + headless `studio` (`no_std + alloc`)** | `dopesheet = { version = "0.7", default-features = false, features = ["edit", "binary"] }` | `DopesheetWorkspace`, `MultiViewHost`, `SequenceWorkspace`, `dopesheet::studio` controllers, `InteractionSnapshot`, M4 `Envelope`, `.dsbin` v2 | NLE solver, clip drag gestures, `LiveReflow`, `std` |
| **Full desktop/engine studio** | `dopesheet = { version = "0.7", features = ["edit", "nle", "binary", "gltf", "otio", "parallel"] }` | Everything including 7-tool NLE solvers, live TimeWarp validation, OTIO, glTF 2.0, Rayon shards | — |
| **Slim curve-only WASM studio** | `dopesheet-wasm = { version = "0.7", default-features = false }` | Schema 6 bridge (`serde`-free), curve/dopesheet authoring, range bars | `nle`, `binary`, `demo` |

> **Archive portability guarantee**: Disabling `nle` only omits NLE planning, clip drag gestures, and `LiveReflow`. `ClipTrack`, `ClipFades`, `TransitionEnvelope`, `sample_clips`, clip projection, and `.dsbin` v2 Tags `1..=7` remain 100% lossless across all profiles.

---

## 2. Single-Stack External Undo & Host-Controlled Commits

When your engine already owns a global Undo stack (combining timeline key edits + 3D Gizmo transforms + Inspector property changes into one compound command), configure both orthogonal policies on `MultiViewHost` or `DopesheetWorkspace`:

```rust
use dopesheet::{
    CommitDecision, CommitPolicy, DocId, HistoryPolicy, MultiViewHost,
    PublishedTransaction, TimelineUndoRecord,
};

let mut host = MultiViewHost::new(DocId(1));
host.set_commit_policy(CommitPolicy::External);
host.set_history_policy(HistoryPolicy::External);
```

### Pattern A — Deferred Approval (`CommitPolicy::External`)

1. Route events through `dispatch_input` / `execute_command` / `execute_outliner_command` / `apply_*_field_edit`. Under `CommitPolicy::External`, persistent edits (including NLE `Move`/`Trim`/`Roll`/`Slip`/`Slide`/`Ripple`, `CurveSculpt`, `TimeExtend`, and `CompoundEditSession`) stage a single non-consuming `PendingTransaction` bound via `PendingPreviewOwnership` while `GestureLifecycle::Frozen` keeps live preview intact.
2. Guard multi-widget UI frames with `dopesheet::studio::FrameEditGate` (`FrameEditGate::from_host(&host)` + `gate.try_submit_with(&mut host, ...)`): once a widget stages a `PendingTransaction`, the gate latches closed for all remaining widgets in that frame while staying open for multiple edits under `CommitPolicy::Immediate`.
3. Inspect `host.pending_transaction()` (`delta()`, `edit_plan()`, `origin()`, `kind()`, `label()`, `required_capabilities()`, `base_stamp()`).
4. Run host validation:
   - **Accept**: `let Some(published) = host.accept_pending()? else { ... };` — atomically publishes the sparse `PreparedEdit` (`< 64 KiB` even on 100k-key curves; `Staging` snapshots only `owned ∩ dirty` tracks into `Tracks::Entries`, keeping `TrackEntry.revision` monotonic), broadcasts `ApplyReceipt` through `PublicationLog` to all panes incrementally, and returns `published.undo: Option<TimelineUndoRecord>`.
   - **Reject**: `let cancelled = host.reject_pending()?;` — validates the matching `LeaseId` / `PendingPreviewOwnership`, rolls back live preview across all linked `ActivePreview` observers, clears overlays/capture, and leaves the committed document and Redo branch untouched.
   - **Pane & document lifecycle cleanup**: `host.close_pane(id)` automatically rejects any pane-owned `PendingTransaction` and cancels pane-owned compound/gesture sessions; `host.reload_doc(doc)` calls `clear_transient_state()` atomically; `host.advance_view(id, dt)` observes edge-auto-pan preview mutations and synchronizes linked panes.

### Pattern B — Synchronous Gate (`dispatch_input_with_gate`)

```rust
use dopesheet::{CommitDecision, TimelineInput};

let (outcome, published) = host.dispatch_input_with_gate(pane_id, input, |tx| {
    if host_allows_edit(tx.label(), tx.delta()) {
        CommitDecision::Accept
    } else {
        CommitDecision::Reject
    }
})?;

if let Some(published) = published {
    if let Some(undo_record) = published.undo {
        engine_undo_stack.push_timeline_record(published.summary, undo_record);
    }
}
```

### Replaying External Undo / Redo Without Full Projection Rebuilds

Direct publication APIs (`accept_pending`, `dispatch_input_with_gate`, `apply_external_delta`, `replay_undo`) return `PublishedTransaction { undo: Some(record), .. }` directly; when mixing `CommitPolicy::Immediate` with `HistoryPolicy::External`, drain all records emitted during the frame in FIFO order via `host.drain_undo_records()`. Replay each record through `try_replay_undo` (which returns your record intact on a recoverable stamp mismatch):

```rust
match host.try_replay_undo(record) {
    Ok(replayed) => {
        let inverse_for_redo = replayed.undo.expect("external history yields inverse");
        engine_redo_stack.push_timeline_record(replayed.summary, inverse_for_redo);
    }
    Err((err, recovered_record)) => {
        engine_undo_stack.restore(recovered_record);
        return Err(err);
    }
}
```

> **Never use `doc_mut()` for Undo/Redo**: Untracked writes via `doc_mut()` + `reconcile_external_doc_edit()` clear `PublicationLog` and force every pane to run a full snapshot rebuild. Always use `apply_external_delta` and `replay_undo` / `try_replay_undo`.

---

## 3. Multi-Host `SequenceWorkspace` Drill-In (All 4 Policy Combos)

`SequenceWorkspace` owns one complete `MultiViewHost` per registered `DocId` (`slots: BTreeMap<DocId, SequenceSlot>`), eliminating split-brain history, pending commits, or clock state during nested sub-sequence drill-in across all four `CommitPolicy × HistoryPolicy` combinations:

```rust
use dopesheet::eval::SubSequenceRef;
use dopesheet::model::{Clip, ClipTrack, TimelineDoc, TrackKind};
use dopesheet::time::{FrameRate, Tick, TickRange};
use dopesheet::view::Viewport2D;
use dopesheet::{
    CommitPolicy, DocId, HistoryPolicy, MultiViewHost, PayloadId, SequenceWorkspace,
};

let mut root = TimelineDoc::new(DocId(1));
let lane = root.add_track(None, TrackKind::Clip(ClipTrack::default()))?;
let clip_id = root.add_clip(
    lane,
    Clip::new(
        TickRange::try_new(Tick(0), Tick(705_600_000 * 4))?,
        Tick::ZERO,
        FrameRate::FPS_24,
        PayloadId(100),
    )?,
)?;

let mut root_host = MultiViewHost::from_doc(root)?;
root_host.set_commit_policy(CommitPolicy::External);
root_host.set_history_policy(HistoryPolicy::External);

let mut seq = SequenceWorkspace::from_root_host(root_host, "Master")?;
let mut child_host = MultiViewHost::new(DocId(2));
child_host.set_commit_policy(CommitPolicy::External);
child_host.set_history_policy(HistoryPolicy::External);
let child_doc_id = seq.register_doc(child_host, "Shot 010")?;

// Bind SubSequenceRef -> child DocId and drill into the clip.
seq.bind_subsequence(
    SubSequenceRef {
        scope_doc_id: DocId(1),
        target_key: PayloadId(100),
    },
    child_doc_id,
);
let root_pane = seq.active_primary_pane().expect("root primary pane");
seq.drill_into_clip(root_pane, lane, clip_id)?;

// Child slot has its own independent MultiViewHost, HistoryStack, PendingTransaction,
// and dimmed parent `context_range` curtain in the Overlay layer.
// Popping when the child playhead did not move restores exact saved parent `TickReal`
// (zero rounding drift); moving the child playhead maps back via `ParentTimeMap`.
let _popped_to = seq.pop_subsequence()?;
```

- **Host-side Undo routing**: Because each `DocId` has its own `MultiViewHost`, tag your engine's external Undo records with `seq.active_doc_id()` so Undo/Redo routes cleanly to `seq.host_mut(doc_id)` without losing child history when drilling in or popping out.
- **DAG & cycle protection**: `SubSequenceFrame` carries full generational `InstancePathId` paths (`InstancePathId::new` / `try_child`) and enforces ancestor-only cycle checks and max depth `min(budget.max_depth, 16)`.
- **Zero-clone evaluation**: `SequenceWorkspace` implements `SubSequenceResolver` directly by borrowing registered hosts (`&self`). Use `seq.missing_references()` to surface broken bindings in UI diagnostics.

---

## 4. Single-Undo Compound Editing (`CompoundEditSession`)

For multi-channel Inspector controls (`ColorRgba` pickers, `Vec2`/`Vec3`/`Vec4`/`Euler` scrubbers), use `dopesheet::studio::CompoundEditSession` so dragging a color wheel shows live multi-pane previews (`0 B` strip updates) and collapses the entire drag into **one** Undo entry under both `Immediate` and `External` policies:

```rust
use dopesheet::studio::InspectorModel;
use dopesheet::time::Tick;

// 1. Inspect a locked (ChannelGroupId, member TrackIds, Tick) snapshot from the pane selection.
let selection = &host.pane(pane).expect("pane").session().selection;
if let Some(snapshot) = InspectorModel::inspect_compound(host.doc(), selection, fallback_tick) {
    // 2. Begin: registers one host-managed CompoundEditSession so live preview updates
    //    are visible across all panes and survive snapshot rebuilds.
    host.begin_compound_edit(pane, &snapshot)?;

    // 3. Live drag frames: update only touched channels (`dirty_mask`); untouched channels stay raw.
    host.update_compound_edit(pane, &[0.9, 0.2, 0.1, 1.0], 0b0111)?;

    // 4. Release: works identically under CommitPolicy::{Immediate, External} and
    //    HistoryPolicy::{Internal, External} with a single Undo record.
    //    - Immediate: publishes atomically and records 1 Undo entry (or queues 1 TimelineUndoRecord).
    //    - External: freezes the live preview in one PendingTransaction until
    //      `host.accept_pending()` (1 Undo record) or `host.reject_pending()` (restores Begin cleanly).
    //    - To abort mid-drag (e.g., Escape): call `host.cancel_compound_edit()?`.
    let _receipt = host.commit_compound_edit(pane, "Edit RGBA")?;
}
```

- **One-shot masked updates & Auto-Key**: For non-drag numeric edits (e.g., typing into a single X/Y/Z or R/G/B/A field), call `plan_set_compound_values_masked(doc, group_id, tick, &values, dirty_mask)` so untouched channels are neither modified nor spuriously keyed. For engine-driven property listeners (3D Gizmo / Inspector changes), route batches through `plan_auto_key(doc, AutoKeyMode::{Off, ReplaceOnly, InsertOrReplace}, tick, &changes)`. Retime Cage scaling supports `RetimePivotMode::Custom(Tick)` alongside edge/center/playhead pivots, and `begin_time_extend` / `update_time_extend` shift `Curve`, `Quat`, and `Discrete` keys live at `0 B` relative to a stationary pivot.

---

## 5. Headless `dopesheet::studio` Controllers (`no_std + alloc`)

All Studio interaction state machines live in `dopesheet::studio` so `dopesheet-egui`, `dopesheet-imgui`, `dopesheet-wasm`, and custom engine UIs share identical behavior without duplicating domain logic:

| Controller | Responsibility | Key Entry Points |
|---|---|---|
| **`ToolbarState` / `apply_toolbar_action`** | Declarative toolbar toggles for all 7 NLE tools, snapping, `ExtrapolationVisibility`, `QuatGraphMode`, `CurveIsolationMode`, `GhostCurveBank`, clip warp overlay, follow mode, loop, retime cage, and view mode | `ToolbarState::from_session`, `apply_toolbar_action` |
| **`BreadcrumbBarModel`** | Projects `SubSequenceNavStack` into clickable breadcrumbs and resolves click depth | `BreadcrumbBarModel::from_nav_stack`, `target_depth_for_click`, `is_nested`, `can_pop` |
| **`ViewportBarsController`** | Stateful horizontal time & vertical value range-bar drag controller with anchored domains and normalized-Y disable detection | `time_bar_geometry`, `value_bar_geometry`, `value_bar_interactive`, `pointer_down_time_bar`, `cancel_all` |
| **`InlineRenameState`** | `DocumentStamp`-validated Outliner inline track rename draft (`F2`) reusing `plan_rename_track` | `begin`, `set_buffer`, `commit`, `cancel` |
| **`FilterChipState`** | Round-trips structured Outliner filter chips (`name_query`, `animated_only`, `selected_only`, `has_modifiers_only`, `locked_filter`, `kind_mask`) with `TrackFilter` | `from_filter`, `to_filter`, `toggle_kind`, `cycle_locked_filter` |
| **`StudioFocusRing`** | Cyclic `Tab` / `Shift+Tab` panel focus traversal (`Toolbar -> [Breadcrumb] -> Outliner -> TimelineCanvas -> Inspector`), skipping `Breadcrumb` when unnested | `StudioFocusRing::new`, `set_has_breadcrumb`, `next`, `prev` |
| **`ContextMenuModel`** | Right-click target locking (`DocumentStamp`-bound) + declarative `MenuEntry` tree + unified execution across session toggles, clipboard copy, `BeginRename`, `DrillIntoClip`, and document `EditDelta`s | `lock_target`, `build_menu_entries`, `execute_action` |
| **`FrameEditGate`** | Per-frame submission latch preventing same-frame double-apply while a `PendingTransaction` awaits approval under `CommitPolicy::External` | `from_host`, `from_workspace`, `can_submit`, `try_submit_with`, `sync_host` |

```rust
use dopesheet::studio::{
    ContextExecutionPlan, ContextMenuModel, FilterChipState, InlineRenameState,
    StudioContextAction, StudioFocusRing, ToolbarAction, ToolbarState, apply_toolbar_action,
};
use dopesheet::interaction::EditToolMode;

// 1. Declarative toolbar toggle (automatically clears Razor guide when leaving Razor mode).
let _changed = apply_toolbar_action(session, doc, ToolbarAction::SetToolMode(EditToolMode::Slip))?;
let _tb = ToolbarState::from_session(session);

// 2. Outliner inline rename (stamp-validated).
let mut rename = InlineRenameState::new();
if rename.begin(doc, track_id) {
    rename.set_buffer("Camera.FOV");
    if let Some(delta) = rename.commit(doc)? {
        host.apply_edit(&delta, "Rename track")?;
    }
}

// 3. Context menu target lock + unified execution.
let mut menu = ContextMenuModel::new();
menu.lock_target(doc, session, pointer_px)?;
match menu.execute_action(doc, session, Some(clipboard), StudioContextAction::ToggleGhostCurves)? {
    ContextExecutionPlan::SessionOnly | ContextExecutionPlan::NoChange => {}
    ContextExecutionPlan::Edit { delta, label } => {
        host.apply_edit(&delta, label)?;
    }
    ContextExecutionPlan::BeginRename(track) => {
        rename.begin(doc, track);
    }
    ContextExecutionPlan::DrillIntoClip(clip) => {
        if let Some(track) = menu.locked().and_then(|t| t.track) {
            seq.drill_into_clip(pane, track, clip)?;
        }
    }
    ContextExecutionPlan::Copied(copied) => {
        *clipboard = copied;
    }
}

// 4. Region Tab focus ring & structured filter chips.
let mut focus = StudioFocusRing::new(false);
let _next = focus.next();
let mut chips = FilterChipState::from_filter(&session.track_filter);
chips.toggle_modifiers_only();
session.track_filter = chips.to_filter();
```

---

## 6. Retained GPU & Custom Renderer Pipeline

`TimelineViewSnapshot` separates **low-frequency static geometry** from **high-frequency interactive state** so a 10,000-curve GPU editor never re-uploads static vertex buffers on hover, selection, `Razor` preview, or scrubbing.

### The 4-Pass Retained Draw Architecture

Call `let update = editor.update_snapshot_detailed()?;` once per frame and key GPU buffers on `update.snapshot.layer_revisions`:

| Pass | Cache Key (`LayerRevisions`) | What to Upload / Draw | Typical Frequency |
|---|---|---|---|
| **Pass 1 — Static Base** | `(snapshot_id, static_content, storage)` | `ruler_ticks`, `secondary_ruler_ticks` (when `secondary_ruler_mode` is `Some`), `visible_rows` (`row_pinned`, `pinned_rows_height_px` via `StickyRowLayout` SSOT), `dopesheet_keys`, `summary_keys`, `density_spans`, `color_ramp_strips`/`color_ramp_stops`, `discrete_spans` (+ `text_pool`), `curve_segments`, `curve_flags`, `polyline_points`, `m4_strips`/`m4_points`/`m4_spans`, `graph_keys`, `quat_discontinuities`, `clips`, `clip_warp_points`, `crossfades`, `markers`, `ruler_markers` | Only on doc edit, zoom/pan/scroll, or filter/collapse change |
| **Pass 2 — Dynamic Interaction** | `(snapshot_id, interaction, control_storage)` | `snapshot.interaction`: `hovered` (`HoverTarget`, incl. `MarkerEdge`, `WorkRangeEdge`/`WorkRangeBody`), O(1) `hovered_indices`, `razor_guide`, `selected_*` index lists, `summary_selections`, `dense_graph_keys`, `tangent_handles` (`TangentHandleFlags` incl. weighted bit) | Hover (`GraphSpatialIndex` 32×16 CSR + Y-cull), Razor hover & selection (**0 B**, never touches Pass 1!) |
| **Pass 3 — Transient Overlays** | `(snapshot_id, overlay)` | `loop_range_x_px`, `work_range_x_px` (live `WorkRangeEdge`/`WorkRangeBody` drag), `context_range_x_px`, `clip_media_bounds_px`, `ghost_curve_segments` / `ghost_polyline_points`, `snap_guides_px`, `selection_rect`, `retime_cage_px`, `ripple_ghosts_px` | Marquee drags, WorkRange drags, Ghost curve toggles, Slip rails, subsequence curtains (**0 B**, never touches Pass 1!) |
| **Pass 4 — Playhead** | `(snapshot_id, playhead)` | `playhead_x_px` | 60–240 Hz playback & scrub (**O(1)**, **0 B**) |

Fine-grained GPU sub-buffer patching via `update.damage`:
- `ProjectionDamage::Styles` only (e.g., `CurveIsolationMode::Off <-> DimUnpinned`): upload `curve_flags` only — zero curve re-tessellation, zero `storage` rebase!
- `TrackChangeMask::KEY_METADATA` only (`EditOp::SetKeyTypes`): `CurveEnvelopeTree` stays valid and curve segments stay untouched — patch key glyphs in place at `0 B`.
- `ProjectionDamage::Track(track_id)` (same-length edit): look up `snapshot.curve_ranges_for_track(track_id)` or `snapshot.row_ranges(row_idx)` in O(1) and `queue.write_buffer` only that sub-slice.

### Sticky Rows, Dual Ruler & 10k-Curve Spatial Hit-Testing

- **Sticky top-row pinning (`StickyRowLayout` SSOT)**: Pin tracks with `session.toggle_pin_row(track_id)`. `snapshot.pinned_rows_height_px` reserves the scroll-invariant sticky band at the top of the `DopeSheet`/Outliner pane; render rows with `row.row_pinned == true` above the clip line `pane_top + snapshot.pinned_rows_height_px` and clip unpinned scrolled rows strictly below it so Paint, Hit-Test, and Marquee stay aligned at `0 B`.
- **Dual Ruler**: Configure `viewport.secondary_ruler_mode = Some(RulerMode::Seconds)` (or `host.set_secondary_ruler_mode(...)`) and reserve `viewport.effective_ruler_height_px()` at the top of the canvas; `snapshot.secondary_ruler_ticks` populates alongside `snapshot.ruler_ticks` at `0 B`.
- **10k-Curve Graph Editor Hover**: `TimelineSession::hit_test` / `hit_test_point` automatically maintains a reusable `32×16` flat CSR `GraphSpatialIndex` paired with `CurveEnvelopeTree` Y-culling, executing steady-state hover sweeps over 10,000 curves at `0 B` with bit-for-bit parity against `hit_test_brute_force`.

### GPU SDF Cubic Bézier Caps (`SegmentEndpoints`) & Direct Column Envelopes (`DenseCurveOutput::Envelope`)

- Read `seg.endpoints()` and `seg.origin()` on every 48 B `VisibleCurveSegment`: draw round caps only when `ends.start.is_authored_cap()` / `ends.end.is_authored_cap()`; style `SegmentOriginFlags::EXTRAPOLATED` with dashed low-alpha stroke and `SegmentOriginFlags::GHOST_REFERENCE` in the Overlay pass.
- Set `editor.set_dense_curve_output(DenseCurveOutput::Envelope)?` for GPU instanced rendering of pre-merged 16 B `#[repr(C)] VisibleM4Span` slices directly aligned to integer screen columns (`0 B` on 100k keys), paired with 3-tier Y-axis viewport culling.

---

## 7. Playback Clocks, RAF / Fixed-Step Loops & `TransportRevisions`

- **Solve "Seek While Playing" with `playhead_seek_revision()`**: Never compare `playhead` timestamps to detect seeks (that misses same-tick seeks and double-seeks). Compare the monotonic `editor.playhead_seek_revision()`, which increments on every explicit seek and never increments on `step_playback`, loop wraps, or reverse playback.
- **Decoupled Multi-Pane Clocks (`ClockBinding`)**: Assign `ClockBinding::{Shared, Independent, Group(ClockGroupId), External}` independently of `PaneLinkPolicy`. Step all clocks at `0 B` via `host.step_playback_into(dt_secs, &mut stepped)?`.
- **Host-Driven Widget Embedding**: Set `config.playback_drive = PlaybackDrive::Host` and call `widget.show_into(..., &mut output)` (reusing `TimelineWidgetOutput` / `PlaybackIntervals` at `0 B`).

---

## 8. WASM Typed-Array Bridge & C99 FFI Integration

### Browser WASM (`dopesheet-wasm`)

1. Verify `studio.schema_version() === 6` and `studio.buffer_count() === 91` at boot against your JS typed-array registry (`0..=90`).
2. Call `studio.update_snapshot()` and read `studio.dirty_ranges_len()` + `studio.copy_dirty_ranges_into(patchBuf)`.
3. Apply 4-word patch records `[bufferId, firstElem, patchLen, newTotalLen]` with `studio.copy_range_into(bufferId, firstElem, patchLen, dstSubarray)`.
   - **Buffers `68..=87`**: `ripple_ghosts` (`68..=69`), `ghost_curves` (`70..=71`), `razor_guide` (`72..=73`), `color_strips/stops` (`74..=76`), `discrete_bands/labels` (`77..=79`), `quat_discontinuities` (`80..=81`), `ruler_markers` (`82..=83`), `curve_flags` (`84`), `overlay_ranges` (`85`), `clip_warp_points` (`86..=87`).
   - **Buffers `88..=90`** (Schema 6): `secondary_ruler_ticks` (`88`), `secondary_ruler_data` (`89`), `secondary_ruler_labels` (`90`), plus `row_pinned` in `row_data` word `4` bit `11` (`1 << 11`) and `pinned_rows_height_px()` / `secondary_ruler_height_px()` / `effective_ruler_height_px()`.
   - `row_data` uses a 10-word stride (words `8..=9` carry UTF-8 byte `name_match` `(start_u32, end_u32)` without `u16` truncation); `curve_data` word 3 byte 3 packs `QuatComponent` role; `hover_target` includes `10 = MarkerEdge`, `11 = RazorCut`, `12 = ClipWarpKey`, `13 = WorkRangeEdge`, and `14 = WorkRangeBody`; `drag_feedback_data` preserves full 64-bit ticks as dual words (including `14 = WorkRange` and `15 = TimeExtend`).
   - Pure playback produces `dirty_ranges_len() === 0`; pure hover / Razor hover touches only interaction buffers; `GhostCurveBank` toggles touch only overlay buffers (`70..=71`); `CurveIsolationMode::Off <-> DimUnpinned` patches `curve_flags` (`84`) only.
4. **Safe Low-Frequency Panel Bridge (`--no-default-features` stays `serde`-free)**: All 64-bit IDs and ticks in panel JSON payloads are encoded as decimal strings (never lossy JS `Number`). Every panel mutation (`jump_history`, `commit_rename`, `finish_reparent_drop`, `apply_inspector_compound`, `execute_context_action`) validates its `DocumentStamp` / `HistoryJumpStamp` token before mutating.

### Native C/C++ (`dopesheet-ffi`, `DS_ABI_VERSION = 1`)

- Verify `ds_abi_version() == DS_ABI_VERSION` on load (`DsDecodeLimits` ABI is unchanged across `.dsbin` v2 Tags `1..=7`).
- For multi-threaded runtime playback, compile immutable `DsCurvePlan` / `DsQuatPlan` / `DsGroupPlan` handles once per publication and allocate one exclusive `DsPlaybackScratch` per worker thread (`ds_playback_scratch_prepare*`).

---

## 9. Zero-Allocation Hot-Path Checklist

| Do (Zero-Allocation Steady State) | Don't (Hidden Allocation or Invalidation Trap) |
|---|---|
| Reuse `TimelineViewSnapshot` + `update_snapshot_detailed()` | Rebuild or clone snapshots every frame |
| Gate Pass 1 VBO rebuilds on `layer_revisions.static_content` | Rebuild static curves when hover, Razor guide, selection, or Ghost curves change |
| Patch `curve_flags` alone on `ProjectionDamage::Styles` | Re-tessellate curves when toggling `CurveIsolationMode::DimUnpinned` |
| Emit `EditOp::SetKeyTypes` for semantic key classification | Rewrite full `CurveKey`s and unnecessarily invalidate `CurveEnvelopeTree` |
| Use `DenseCurveOutput::Envelope` for GPU dense curves | Re-bucket `m4_points` with `x.floor()` in the renderer |
| Use `Compiled*Plan` + per-thread `PlaybackScratch` | Call one-shot `evaluate_layers_batch` or `evaluate_subsequence_*` in a 240 Hz loop |
| Reuse caller `Vec<MotionPathSample>` with `sample_motion_path_2d` | Allocate fresh path vectors every frame |
| Use `CompoundEditSession` for RGBA / XYZ drags and `plan_set_compound_values_masked` for single-field edits | Push one Undo step per slider drag tick or spuriously key untouched channels |
| Guard multi-widget frames with `studio::FrameEditGate` under `CommitPolicy::External` | Allow two widgets in one frame to collide on `PendingTransaction` |
| Render `visible_rows` clipped by `snapshot.pinned_rows_height_px` (`StickyRowLayout` SSOT) and reserve `viewport.effective_ruler_height_px()` | Recompute row Y offsets or ruler heights separately in frontend code |
| Use `replay_undo` / `try_replay_undo` for external Undo/Redo | Mutate `doc_mut()` + `reconcile_external_doc_edit()` for Undo |
| Compare `playhead_seek_revision()` to reset RAF/audio clocks | Compare `playhead` timestamps to guess whether a seek occurred |
