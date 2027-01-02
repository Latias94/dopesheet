# dopesheet-imgui

Dear ImGui renderer and interactive timeline, dope sheet, and F-Curve studio adapter for [`dopesheet`](https://crates.io/crates/dopesheet), built on [`dear-imgui-rs`](https://crates.io/crates/dear-imgui-rs) (`0.24`) and shared `dopesheet::studio` controllers (MSRV Rust `1.97.1`). See the [Host Integration Guide](https://github.com/Latias94/dopesheet/blob/main/docs/HOST_INTEGRATION.md) for external Undo, host-clock playback, and multi-sequence playbooks.

## Highlights (`0.8.0`)

- **Zero-Allocation Draw Path**: Streams polylines, dashed extrapolation curves, ghost curves, sticky-clipped rows/ghosts, Dual Ruler ticks, `WorkRange` handles, and on-clip TimeWarp overlays through `DrawListMut::path_clear` / `path_line_to` / `path_stroke` with `0 B` heap allocations on warmed frames, plus `add_rect_filled_multicolor` for `ColorRgba` HDR gradient strips and `DenseCurveOutput::Envelope` M4 columns.
- **Full Cross-Frontend Studio Parity**: 7-tool NLE & Graph toolbar with `Auto-Key`, `Retime Pivot` (`Edge`/`Center`/`Playhead`/`Custom`), and Dual Ruler controls, `BreadcrumbBar` with double-click `SubSequence` drill-in (`show_sequence_with_painter_into`), `ViewportRangeBars`, Outliner with sticky top-row pinning, two-pass non-occluded `F2` inline rename, filter chips, M/S/L drag-paint, and `Tab` focus ring.
- **Safe Host-Managed Inspector & Menus**: `FrameEditGate`-guarded single-frame external-commit safety, live `CompoundEditSession` sliders with tick invalidation & masked dirty writes, `DiscreteKind`/`PayloadMeta`, `Quat` `±q` fixup, Marker palette tokens, Clip TimeWarp controls, hit-locked recursive `ContextMenuModel` (including empty-area `Paste` & `TimeExtend`), `TimelineHistoryPanel`, and inline `CurveField`.
- **WGPU Studio Example**: Run `cargo run -p dopesheet-imgui --example studio --release` (interactive window or offscreen `--screenshot <path.png>` capture).

## Clock Ownership & Output Reuse

By default, `PlaybackDrive::Widget` advances single-workspace playback with ImGui's frame delta; set `config.playback_drive = PlaybackDrive::Host` when your engine steps playback.

Keep a `TimelineWidgetOutput` across frames so `widget.show_into(ui, "timeline", &mut workspace, &config, &mut output)?` (and `show_pane_into` / `*_with_painter_into`) clears and reuses interval capacity without allocating. With `CommitPolicy::External`, inspect `output.pending_transaction` and accept or reject on the host; with `HistoryPolicy::External`, drain `drain_undo_records()` FIFO after immediate edits.

## Shared Multi-Pane Host

```rust
let traversal = host.step_playback(dt_secs)?;
widget.show_pane_into(ui, "timeline", &mut host, pane, &config, &mut output)?;
```

Process `traversal` first, then each entry of `output.playback_intervals` in order (`as_slice()` / `iter()`). Use `host.editor(pane)?` for commands, `host.set_edit_policy(pane, EditPolicy::ReadOnly)?` for read-only panes, and `host.reload_doc(doc)?` to preserve pane IDs across reloads.
