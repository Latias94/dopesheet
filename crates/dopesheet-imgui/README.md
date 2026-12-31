# dopesheet-imgui

Dear ImGui adapter and interactive timeline/F-Curve widget suite for [`dopesheet`](https://crates.io/crates/dopesheet), built on [`dear-imgui-rs`](https://crates.io/crates/dear-imgui-rs).

## Highlights

- **Zero-Allocation Draw Path**: Streams polylines through `DrawListMut::path_clear` / `path_line_to` / `path_stroke`. Set `viewport.dense_curve_output` to `DenseCurveOutput::Envelope` for filled extrema or `Both` to layer the polyline over the envelope.
- **Complete Authoring Studio (`TimelineWidget`)**: DopeSheet, GraphEditor (`Raw` / `Normalized` / `GroupedByUnit`), synchronized `Split` view, variable-tempo musical & drop-frame SMPTE rulers, hit-locked context menu, field-diff `TimelineInspector`, filterable/reorderable Track Outliner, `TimelineHistoryPanel`, `ClipContentPainter` waveform/thumbnail hooks, and linked multi-pane `MultiViewHost` support (`show_pane`).
- **Inline `CurveField`**: Compact inspector curve preview with click-to-edit popup curve editor.
- **WGPU Studio Example**: Run `cargo run -p dopesheet-imgui --example studio --release` (supports interactive window mode or offscreen `--screenshot <path.png>` capture).

## Clock ownership and output reuse

For a single workspace, `PlaybackDrive::Widget` advances playback with the ImGui frame delta by default. If your engine already steps playback, set `config.playback_drive = PlaybackDrive::Host`. The widget still handles transport controls and reports user seeks. Host steps are excluded from the widget output.

Keep a `TimelineWidgetOutput` alongside the widget. Each call to `widget.show_into(ui, "timeline", &mut workspace, &config, &mut output)?` clears the previous frame and retains interval capacity. The same applies to `show_pane_into` and the `_with_painter_into` variants. With `CommitPolicy::External`, check `output.pending_transaction`, inspect `pending_transaction()`, and accept or reject the proposal on the host; with `HistoryPolicy::External`, drain `drain_undo_records()` (FIFO) after immediate publications.

## Shared panes

Keep a `SessionId` for each pane created by `host.create_pane(viewport)?`. The host owns each pane's session and snapshot. Advance the shared transport once per frame and pass the ID by value.

```rust
let traversal = host.step_playback(dt_secs)?;
widget.show_pane_into(ui, "timeline", &mut host, pane, &config, &mut output)?;
```

Process `traversal` first, then each entry of `output.playback_intervals` in order. The first two intervals stay inline in `PlaybackIntervals`. Use `.as_slice()` or `.iter()` to access every interval. The compatibility field `playback_interval` holds only the last event. Use `output.changes` and `output.captured_button` for input routing. `host.editor(pane)?` borrows a `TimelineEditor` for commands. `host.set_edit_policy(pane, EditPolicy::ReadOnly)?` keeps navigation and selection available. `host.reload_doc(doc)?` preserves pane IDs and clears stale interactions.
