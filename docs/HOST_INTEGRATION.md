# Dopesheet Host Integration Best Practices (`v0.6.0`)

This guide captures the production patterns for embedding `dopesheet` inside a game engine, custom GPU/SDF curve editor, desktop DCC tool, browser WebAssembly studio, or native C/C++ runtime. Every pattern below maps directly to a zero-allocation, branch-safe contract enforced by the `v0.6.0` test and release-allocation gates.

---

## 1. Choose the Right Feature Profile

Select the smallest profile matching your host so you never pay compile-time or binary-size overhead for unused subsystems.

| Host Role | Recommended Cargo Dependency | Included | Excluded |
|---|---|---|---|
| **Game runtime player (`no_std + alloc`)** | `dopesheet-core = { version = "0.6", default-features = false, features = ["eval", "binary"] }` | `time`, `id`, `model`, `curve`, `eval`, `.dsbin` v2/v1 | Authoring, rulers, M4, NLE, `std` |
| **Curve & DopeSheet editor (no clip NLE)** | `dopesheet = { version = "0.6", default-features = false, features = ["edit", "binary", "std"] }` | `DopesheetWorkspace`, `MultiViewHost`, `InteractionSnapshot`, `TimeRangeBar`, M4 `Envelope`, `.dsbin` v2 | 3,240-LOC NLE solver, clip drag gestures, `LiveReflow` (`-12.6%` wasm32 core code section) |
| **Full desktop/engine studio** | `dopesheet = { version = "0.6", features = ["edit", "nle", "binary", "gltf", "otio", "parallel"] }` | Everything including NLE solvers, OTIO, glTF 2.0, Rayon shards | — |
| **Slim curve-only WASM studio** | `dopesheet-wasm = { version = "0.6", default-features = false }` | Schema 3 bridge, curve/dopesheet authoring, `TimeRangeBar` | `nle`, `binary`, `demo` (`-16.3%` / `-547 KB` raw release `.wasm`) |

> **Archive portability guarantee**: Disabling `nle` only omits NLE planning, clip drag gestures, and `LiveReflow`. `ClipTrack`, `ClipFades`, `TransitionEnvelope`, `sample_clips`, clip projection, and `.dsbin` v2 encode/decode remain 100% lossless across all profiles.

---

## 2. Single-Stack External Undo & Host-Controlled Commits

Mature editors (Unreal Sequencer, Godot `EditorUndoRedoManager`, Blender) never maintain two competing Undo stacks. When your engine already owns a global Undo stack (for example combining **timeline key edits + 3D Gizmo transforms + Inspector property changes** into one compound command), configure both orthogonal policies on `MultiViewHost` or `DopesheetWorkspace`:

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

Ideal for ECS schedules (Bevy, custom engines) or multi-pass UI frameworks where input dispatch and command approval happen in separate phases:

1. Route events through `dispatch_input` / `execute_command` / `execute_outliner_command` / `apply_*_field_edit`. Under `CommitPolicy::External`, persistent edits stage a single `PendingTransaction` instead of mutating the committed document.
2. Inspect `host.pending_transaction()` (zero-copy access to `delta()`, `edit_plan()`, `origin()`, `kind()`, `label()`, `required_capabilities()`, `base_stamp()`).
3. Run your host validation (e.g., locked ECS entity, schema constraints, collaborative lock):
   - **Accept**: `let Some(published) = host.accept_pending()? else { ... };` — atomically publishes the sparse `PreparedEdit` (`<64 KiB` even on 100k-key curves), broadcasts `ApplyReceipt` through `PublicationLog` to all panes incrementally, and returns `published.undo: Option<TimelineUndoRecord>`.
   - **Reject**: `let cancelled = host.reject_pending()?;` — validates the matching `LeaseId` (never cancelling another pane's newer lease), rolls back the live preview across all linked `ActivePreview` observers, clears drag overlays/capture, and leaves the committed document and Redo branch untouched.

### Pattern B — Synchronous Gate (`dispatch_input_with_gate`)

Zero boilerplate when your host can decide synchronously at the event boundary:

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

Store the opaque, move-only `TimelineUndoRecord` inside your engine's compound Undo entry. Direct publication APIs (`accept_pending`, `dispatch_input_with_gate`, `apply_external_delta`, `replay_undo`) return `PublishedTransaction { undo: Some(record), .. }` directly; when mixing `CommitPolicy::Immediate` with `HistoryPolicy::External` (e.g., via `dispatch_input`, `egui`/`imgui` widgets, or `apply_edit`), drain all records emitted during the frame in exact FIFO publication order via `host.drain_undo_records()` (retaining queue capacity at `0 B` steady state, never dropping multi-commit frames).

When the user triggers Undo or Redo, replay each record back through `try_replay_undo` (which returns your record intact on a recoverable stamp mismatch so history is never lost):

```rust
match host.try_replay_undo(record) {
    Ok(replayed) => {
        // Store the swapped inverse record for Redo (or Undo on Redo).
        let inverse_for_redo = replayed.undo.expect("external history yields inverse");
        engine_redo_stack.push_timeline_record(replayed.summary, inverse_for_redo);
        // Every pane receives an incremental PublicationLog diff — NO full rebuild!
    }
    Err((err, recovered_record)) => {
        // Recoverable stamp/order mismatch: keep recovered_record safely.
        engine_undo_stack.restore(recovered_record);
        return Err(err);
    }
}
```

> **Critical Anti-Pattern — Never use `doc_mut()` for Undo/Redo**: Direct writes through `doc_mut()` + `reconcile_external_doc_edit()` are treated as untracked out-of-band mutations that clear `PublicationLog` and force every pane to run a full snapshot rebuild. Always route external edits through `apply_external_delta` and external Undo/Redo through `replay_undo` / `try_replay_undo`.

---

## 3. Retained GPU & Custom Renderer Pipeline

`TimelineViewSnapshot` separates **low-frequency static geometry** from **high-frequency interactive state** so a 10,000-curve GPU editor never re-uploads static vertex buffers on hover, selection, or scrubbing.

### The 4-Pass Retained Draw Architecture

Call `let update = editor.update_snapshot_detailed()?;` (or `host.update_snapshot_detailed(pane)?`) once per frame and inspect `update.snapshot.layer_revisions`:

| Pass | Cache Key (`LayerRevisions`) | What to Upload / Draw | Typical Frequency |
|---|---|---|---|
| **Pass 1 — Static Base** | `(snapshot_id, static_content, storage)` | `ruler_ticks`, `visible_rows`, `dopesheet_keys`, `summary_keys`, `density_spans`, `curve_segments`, `polyline_points`, `m4_strips`/`m4_points`/`m4_spans`, `graph_keys`, `clips`, `crossfades`, `markers` | Only on doc edit, zoom/pan/scroll, or filter/collapse change |
| **Pass 2 — Dynamic Interaction** | `(snapshot_id, interaction, control_storage)` | `snapshot.interaction`: `hovered` (`HoverTarget`), O(1) `hovered_indices` (`HoveredIndices`), `selected_*` index lists, `summary_selections`, `dense_graph_keys` (+ `selected_dense_graph_keys`), `tangent_handles` | Hover & selection changes (**0 B**, O(1) lookup, never touches Pass 1!) |
| **Pass 3 — Transient Overlays** | `(snapshot_id, overlay)` | `loop_range_x_px`, `snap_guides_px`, `selection_rect`, `retime_cage_px`, `ripple_ghosts_px` | Marquee drags, snapping, live cage |
| **Pass 4 — Playhead** | `(snapshot_id, playhead)` | `playhead_x_px` | 60–240 Hz playback & scrub (**O(1)**, **0 B**) |

For fine-grained GPU sub-buffer patching during single-track live edits, inspect `update.damage`:
- If `update.full_rebuild` or `ProjectionDamage::StorageRebased` is present, re-upload Pass 1 static buffers.
- If only `ProjectionDamage::Track(track_id)` is present (same-length edit), look up `snapshot.curve_ranges_for_track(track_id)` (or `snapshot.curve_segments_for_track(track_id)` / `snapshot.m4_spans_for_track(track_id)`) in O(1) and `queue.write_buffer` only that sub-slice.

### GPU SDF Cubic Bézier Caps (`SegmentEndpoints`)

`dopesheet` splits cubic curves at inflection points, monotonic extrema, and viewport boundaries so GPU SDF solvers receive well-conditioned arcs. To avoid double-alpha round-cap dots at internal splits on translucent or sub-pixel curves, read `seg.endpoints()` and `seg.origin()` on every `VisibleCurveSegment` (48 B total, zero extra memory):

```rust
use dopesheet::{SegmentOriginFlags, VisibleCurveSegment};

if let VisibleCurveSegment::CubicBezier { p0, p1, p2, p3, .. } = seg {
    // Only draw round caps on true authored endpoints that are neither internal splits nor viewport cuts.
    let ends = seg.endpoints();
    let round_start = ends.start.is_authored_cap();
    let round_end = ends.end.is_authored_cap();
    let is_extrapolated = seg.origin().contains(SegmentOriginFlags::EXTRAPOLATED);
    // Feed (p0..p3, round_start, round_end, is_extrapolated) into your GPU SDF instance buffer.
}
```

### Direct GPU Column Envelopes (`DenseCurveOutput::Envelope`)

By default (`DenseCurveOutput::Polyline`), dense curves (`> 2 spans/px`) emit octave-locked M4 polylines (`m4_points`) optimized for CPU stroke renderers. For GPU instanced envelope rendering, switch the viewport once:

```rust
editor.set_dense_curve_output(dopesheet::DenseCurveOutput::Envelope)?;
```

- Skips `m4_points`, `extremum_span` pyramid searches, and 48-iteration `easing_extremum` bisections completely.
- Emits pre-merged 16 B `#[repr(C)] VisibleM4Span { x0, x1, min_y, max_y }` slices (`snapshot.m4_spans_for(curve_index)`) aligned directly to integer screen columns — upload straight to a GPU instance buffer with zero renderer-side `floor()` re-bucketing!
- Combine with `YAxisMode::Raw` / `GroupedByUnit` to get automatic **3-tier Y-axis viewport culling** (O(1) cached track root → envelope subtree skip → pre-projection span hull reject) while keeping `CurveModifier` authored-key and evaluated-curve visibility independent.

---

## 4. Playback Clocks, RAF / Fixed-Step Loops & `TransportRevisions`

### Solving the "Seek While Playing" Frame-Jump Bug

In any `requestAnimationFrame` or game-loop host, if the user clicks/drags the ruler to seek while `is_playing() == true`, adding the pre-seek frame `dt` on the next tick causes a visible playhead jump. **Never detect seeks by comparing `playhead` coordinates** (that misses same-position seeks, double-seeks `A -> B -> A` in one frame, and false-triggers on normal playback or X-zoom).

Instead, compare the monotonic `playhead_seek_revision()`:

```rust
let seek_rev = editor.playhead_seek_revision();
if seek_rev != self.last_seek_rev {
    self.last_seek_rev = seek_rev;
    self.last_frame_instant = now; // Reset dt baseline cleanly!
    self.audio_engine.flush_and_resync(editor.playback().playhead(), editor.last_seek_cause());
}
```

- `TransportRevisions::seek` increments on **every** explicit seek (`Scrub`, `Programmatic`, `FrameStep`, `KeyJump`, `MarkerJump`, `RangeStart`, `RangeEnd`, `Stop` — including seeking to the exact same tick) and **never** increments on `step_playback`, loop wraps, or reverse playback.
- Inspect `EvalInterval::{is_seek, direction, wrap_count, normalized_destination}` to distinguish explicit seeks, forward/reverse playback, and exact multi-lap loop wraps in audio, physics, and particle event dispatchers.

### Decoupled Multi-Pane Clocks (`ClockBinding`) & Zero-Alloc Stepping

Joining a `PaneLinkPolicy` group (e.g., `SELECTION | TIME_WINDOW`) no longer detaches a pane from the shared clock. Assign clock ownership explicitly via `MultiViewHost::set_clock_binding(pane, binding)`:

- `ClockBinding::Shared` *(default)*: Driven by the host's primary shared clock.
- `ClockBinding::Independent`: Owns a private clock.
- `ClockBinding::Group(ClockGroupId)`: Shares one clock across explicit group members.
- `ClockBinding::External`: Driven solely by external host time (`step_playback` skips it).

Drive transport directly through first-class clock-aware methods on `MultiViewHost` (taking `SessionId`), `DopesheetWorkspace`, and `TimelineEditor` (`play`, `pause`, `toggle_playback`, `seek`, `seek_with_cause`, `set_speed`, `set_loop_enabled`, `set_loop_range`, `step_frame`, plus `MultiViewHost::pane_playback`) — they automatically route to the pane's bound clock, sync group peers, and propagate `PaneLinkPolicy::PLAYHEAD`.

Step all active clocks once per frame without allocating by reusing a `Vec<PanePlaybackInterval>`:

```rust
// Stored on host struct across frames:
let mut stepped = Vec::<dopesheet::PanePlaybackInterval>::new();

// Each frame (0 B once warmed):
let _primary = host.step_playback_into(dt_secs, &mut stepped)?;
for entry in &stepped {
    evaluate_pane_audio_and_events(entry.session_id, entry.interval);
}
```

When embedding `dopesheet-egui` or `dopesheet-imgui` inside an engine that already advances playback, set `config.playback_drive = PlaybackDrive::Host` and call `widget.show_into(..., &mut output)` (reusing `TimelineWidgetOutput` so `PlaybackIntervals` retains its overflow capacity at `0 B`). Both adapters expose `output.pending_transaction` for `CommitPolicy::External` approval checks.

---

## 5. Skinless Navigation: `TimeBounds`, `work_range`, & `TimeRangeBar`

`TimeRangeBar` (horizontal time) and `ValueRangeBar` (vertical Graph Editor axis) compute exact thumb geometry, handle hit zones, clamped drags, and trough center-jumps without any UI toolkit dependency:

```rust
use dopesheet::{BoundsScope, RangeBarConfig, Tick, TickReal};

// 1. Compute domain once (O(tracks), never scans all keys).
let window = editor.time_window()?;
let domain = editor
    .time_bounds(BoundsScope::Document)?
    .map_or(window, |c| c.union(window));

// 2. Project thumb and hit regions into your scrollbar track pixels.
let cfg = RangeBarConfig {
    track_px: 800.0,
    min_thumb_px: 24.0,
    handle_hit_px: 8.0,
};
let geom = editor.time_range_bar(domain, cfg)?;

// 3. On pointer down: thumb/handle returns Some(drag) with frozen `domain`;
//    empty trough returns None, ready for a one-line center-jump.
if let Some(drag) = editor.begin_time_range_drag(domain, cfg, pointer_x_px)? {
    // 4. On pointer move, apply clamped window safely (handles Q64.64 rounding & linked TIME_WINDOW).
    editor.apply_time_range_drag(&drag, next_x_px, TickReal::from_tick(Tick(1)))?;
} else {
    editor.jump_time_range_bar(domain, cfg, pointer_x_px)?;
}
```

Symmetric `value_window`, `value_range_bar`, `begin_value_range_drag`, `apply_value_range_drag`, and `jump_value_range_bar` drive the vertical Graph Editor range bar. Set `editor.set_work_range(Some(range))` to unify `Stop` target resolution (`work_range.start() -> loop_range.start() -> filtered content start -> 0`) consistently across native and WebAssembly hosts.

---

## 6. WASM Schema 3 & C99 FFI Integration

### Browser WASM (`dopesheet-wasm` Schema 3)

1. Check `studio.schema_version() === 3` at startup.
2. Call `studio.update_snapshot()` and read `studio.dirty_ranges_len()` + `studio.copy_dirty_ranges_into(patchBuf)`.
3. Process 4-word patch records `[bufferId, firstElem, patchLen, newTotalLen]`:
   - Resize / grow your JS typed array to `newTotalLen`, then call `studio.copy_range_into(bufferId, firstElem, patchLen, dstSubarray)`!
   - On pure playback, `dirty_ranges_len() === 0` — read `studio.playhead_x_px()` directly.
   - On pure hover, only `hover` / `controls` buffers appear in `dirty_ranges` — skip redrawing your offscreen static canvas whenever `studio.static_content_revision()` is unchanged, and read the 7 O(1) hovered buffer indices directly from `hover_target[6..13]` (`0xFFFFFFFF` = absent) with zero static-buffer scanning!
4. Read `SegmentEndpoints` (`bits 0..8` start, `bits 8..16` end) and `SegmentOriginFlags` (`bits 16..24`) directly from `curve_data` word 3.
5. Use `time_range_bar` / `begin_time_range_drag` / `apply_time_range_drag` / `jump_time_range_bar` (and symmetric `value_range_bar` / `begin_value_range_drag` / `apply_value_range_drag` / `jump_value_range_bar`) for scrollbar widgets.
6. For slim `--no-default-features` bundles, feature-detect `WasmStudio.new_studio_demo`, `studio.load_dsbin`, and `studio.export_dsbin` before wiring demo or archive buttons.

### Native C/C++ (`dopesheet-ffi`, `DS_ABI_VERSION = 1`)

- Compare `ds_abi_version() == DS_ABI_VERSION` on load.
- For multi-threaded runtime playback (e.g., animation worker threads), compile immutable `DsCurvePlan` / `DsQuatPlan` / `DsGroupPlan` handles once per document publication and allocate one exclusive `DsPlaybackScratch` per worker thread (`ds_playback_scratch_prepare*`).
- Both single-threaded batches (`DsCurveBatch` / `DsQuatBatch`) and plans with `DS_EVAL_PLAYBACK` share identical `EvalPolicy::playback()` semantics.

---

## 7. Zero-Allocation Hot-Path Checklist

| Do (Zero-Allocation Steady State) | Don't (Hidden Allocation or Invalidation Trap) |
|---|---|
| Reuse `TimelineViewSnapshot` + `update_snapshot_detailed()` | Rebuild or clone snapshots every frame |
| Gate Pass 1 VBO rebuilds on `layer_revisions.static_content` | Rebuild static curves when `hover` or `selection` changes |
| Use `DenseCurveOutput::Envelope` for GPU dense curves | Re-bucket `m4_points` with `x.floor()` in the renderer |
| Use `Compiled*Plan` + per-thread `PlaybackScratch` | Call one-shot `evaluate_layers_batch` or `evaluate_subsequence_*` in a 240 Hz loop |
| Use `CurveProcessingWorkspace` (`*_curve_into`) for live filter sliders | Allocate fresh `Vec<CurveKey>` on every slider drag tick |
| Use `widget.show_into(..., &mut out)` + `PlaybackIntervals::clear()` | Construct `TimelineWidgetOutput::default()` every frame |
| Use `replay_undo` / `try_replay_undo` for external Undo/Redo | Mutate `doc_mut()` + `reconcile_external_doc_edit()` for Undo |
| Compare `playhead_seek_revision()` to reset RAF/audio clocks | Compare `playhead` timestamps to guess whether a seek occurred |
