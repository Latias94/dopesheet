# dopesheet-imgui

Dear ImGui adapter and interactive timeline/F-Curve widget suite for [`dopesheet`](https://crates.io/crates/dopesheet), built on [`dear-imgui-rs`](https://crates.io/crates/dear-imgui-rs).

## Highlights

- **Zero-Allocation Draw Path**: Renders curves, M4 envelopes, and grid lines strictly via `DrawListMut::path_clear` / `path_line_to` / `path_stroke` with stack-formatted ruler and timecode labels.
- **Complete Authoring Studio (`TimelineWidget`)**: DopeSheet, GraphEditor (`Raw` / `Normalized` / `GroupedByUnit`), synchronized `Split` view, variable-tempo musical & drop-frame SMPTE rulers, hit-locked context menu, field-diff `TimelineInspector`, filterable/reorderable Track Outliner, `TimelineHistoryPanel`, `ClipContentPainter` waveform/thumbnail hooks, and linked multi-pane `MultiViewHost` support (`show_pane`).
- **Inline `CurveField`**: Compact inspector curve preview with click-to-edit popup curve editor.
- **WGPU Studio Example**: Run `cargo run -p dopesheet-imgui --example studio --release` (supports interactive window mode or offscreen `--screenshot <path.png>` capture).

## Shared panes

Keep a `SessionId` for each pane created by `host.create_pane(viewport)?`. The host owns each pane's session and snapshot. Advance the shared transport once per frame and pass the ID by value.

```rust
let traversal = host.step_playback(dt_secs)?;
let output = widget.show_pane(ui, "timeline", &mut host, pane, &config)?;
```

Process `traversal` first, then each entry of `output.playback_intervals` in order. The first two intervals stay inline in `PlaybackIntervals`. Use `.as_slice()` or `.iter()` to access every interval. The compatibility field `playback_interval` holds only the last event. Use `output.changes` and `output.captured_button` for input routing. `host.editor(pane)?` borrows a `TimelineEditor` for commands. `host.set_edit_policy(pane, EditPolicy::ReadOnly)?` keeps navigation and selection available. `host.reload_doc(doc)?` preserves pane IDs and clears stale interactions.
