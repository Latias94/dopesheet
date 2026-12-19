# dopesheet-egui

A renderer adapter for the headless `dopesheet` timeline engine using egui 0.38. It runs on
Rust 1.95 or later and works with any egui backend, including a headless `Context::run_ui` loop.

## Single view

Keep a widget and workspace across frames. They retain the input session and reusable view
snapshot. The widget publishes each completed gesture to the workspace history.

```rust
use dopesheet::{DocId, DopesheetWorkspace, view::Viewport2D};
use dopesheet_egui::TimelineWidget;

let mut workspace = DopesheetWorkspace::new(DocId(1), Viewport2D::default());
let mut timeline = TimelineWidget::new();
```

Use the retained instances inside the host's UI frame:

```rust
let output = timeline.show(ui, &mut workspace)?;
// Sample each traversal in output.playback_intervals in order.
```

The toolbar controls view, snapping, playback and history. The outliner shares the session's
track filter with rendering, hit-testing and marquee selection. Drag a track name to reorder it
among its siblings. Right-click a key to open its authoring menu. Drag to pose keys or edit clips,
middle-drag to pan, use Ctrl/Command + wheel to zoom time, and Alt + wheel in the graph to zoom
values. The canvas supports Space, Home, End, arrow keys, F, Delete, Escape and Undo/Redo.
Drop-frame timecode is available at NTSC 29.97 and 59.94 fps. A changed timebase that no longer
supports drop-frame timecode switches the ruler to ordinary SMPTE.

`TimelineInspector` edits one selected scalar key or clip. Numeric time fields retain exact
canonical ticks. Press Enter or leave a field to commit one undoable transaction. Escape cancels
the draft. Curve-based clip warps require the explicit conversion control before editing speed.
`TimelineHistoryPanel` jumps between retained history positions. `CurveField` supplies a compact
inline scalar curve preview with a floating preset and graph editor.

## Shared transport and independent panes

Keep a `SessionId` for each pane created by `host.create_pane(viewport)?`. The host owns each pane's session and snapshot. Advance the shared transport once per frame and pass the ID by value.

```rust
let traversal = host.step_playback(dt_secs)?;
let output = widget.show_pane(ui, &mut host, pane)?;
```

Process `traversal` first, then each entry of `output.playback_intervals` in order. The first two intervals stay inline in `PlaybackIntervals`. Use `.as_slice()` or `.iter()` to access every interval. The compatibility field `playback_interval` holds only the last event. Use `output.changes` and `output.captured_button` for input routing. `host.editor(pane)?` borrows a `TimelineEditor` for commands. `host.set_edit_policy(pane, EditPolicy::ReadOnly)?` keeps navigation and selection available. `host.reload_doc(doc)?` preserves pane IDs and clears stale interactions.

## Custom rendering

Call `render_snapshot_to_painter` with a projected snapshot and its matching document and
viewport. The canvas rectangle starts at the time area, excluding the track header column. The
headers occupy `viewport.layout.header_width_px` logical points immediately to its left.
Graph-only projections obtain filtered outliner rows independently with `project_track_rows`.
`show_with_painter`, `show_pane_with_painter`, and
`render_snapshot_to_painter_with_clip_painter` accept a `ClipContentPainter` for host media.
The painter clips callback geometry to the visible clip body. The callback receives the core's
ordered continuous media spans, including loop seams, reversed media and live ripple splits.
For each segment, `rect.left() + segment.x0 - clip.x0` is its screen-space left edge.

The dark studio palette matches the companion ImGui adapter. Apply the matching egui visuals
with `TimelineTheme::dark_studio().apply_visuals(&ctx)` when desired.

## Headless studio

```sh
cargo run -p dopesheet-egui --example egui_studio
cargo nextest run -p dopesheet-egui --all-features
```

The example builds a rich studio scene and tessellates it without a GPU or windowing system.
The software screenshot test rasterizes the actual egui meshes and font texture into RGBA pixels.
Set `DOPESHEET_EGUI_SCREENSHOT_OUT` to a PNG filename to save the rendered frame.
