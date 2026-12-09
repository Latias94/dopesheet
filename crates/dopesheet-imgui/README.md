# dopesheet-imgui

Flagship Dear ImGui adapter and interactive timeline/F-Curve widget for [`dopesheet`](https://crates.io/crates/dopesheet), built on [`dear-imgui-rs`](https://crates.io/crates/dear-imgui-rs).

## Highlights

- **Zero-Allocation Draw Path**: Renders curves, M4 envelopes, and grid lines strictly via `DrawListMut::path_clear` / `path_line_to` / `path_stroke` (avoiding per-vertex `add_polyline` allocations) with stack-formatted ruler and timecode labels.
- **Full Authoring Widget (`TimelineWidget`)**: DopeSheet, GraphEditor (`Raw` / `Normalized` / `GroupedByUnit`), synchronized `Split` view, variable-tempo musical & SMPTE rulers, NLE crossfade visualization, and live `0 B` steady-state drag previews.
- **Inline `CurveField`**: Compact inspector curve preview with click-to-edit popup curve editor.
- **WGPU Studio Showcase**: Run `cargo run -p dopesheet-imgui --example studio --release` (supports interactive window mode or offscreen `--screenshot <path.png>` capture).
