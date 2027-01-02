# dopesheet-egui

Pure-Rust (`#![forbid(unsafe_code)]`) `egui 0.38` renderer and interactive timeline, dope sheet, and F-Curve studio adapter for [`dopesheet`](https://crates.io/crates/dopesheet), built on the shared `#![no_std]` `dopesheet::studio` controllers (MSRV Rust `1.95`). See the [Host Integration Guide](https://github.com/Latias94/dopesheet/blob/main/docs/HOST_INTEGRATION.md) for single-stack external Undo, host-clock playback, and multi-sequence playbooks.

## Highlights (`0.8.0`)

- **Complete Studio UX**: 7-tool NLE & Graph toolbar with `Auto-Key`, `Retime Pivot` (`Edge`/`Center`/`Playhead`/`Custom`), and Dual Ruler (`2nd Ruler`) controls, clickable `SequenceWorkspace` breadcrumb drill-in, Outliner with sticky top-row pinning (`pinned_rows`), structured filter chips, UTF-8 match highlight, `F2`/double-click inline rename, M/S/L drag-paint, curve pinning, and `Tab` region focus traversal.
- **Rich Visuals & Batched Rendering**: Clipped sticky top rows with divider, Dual Ruler strip, interactive `WorkRange` ruler handles & HUD, `TimeExtend` HUD, all 5 `KeyframeType` glyphs, dashed extrapolated & translucent ghost curves, `ColorRgba` HDR gradient mesh strips, `Discrete` stepped state bands with sticky UTF-8 labels, `QuatTrack` XYZW/angular-velocity curves with `±q` seam badges, `RULER_PINNED` marker ribbons, on-clip TimeWarp overlays, SubSequence curtains, and `ViewportBarsController` range bars.
- **Safe Multi-Type Inspector**: `FrameEditGate`-guarded single-frame external-commit safety, host-managed live `CompoundEditSession` sliders (`ColorRgba` HDR-safe, `Vec2`/`Vec3`/`Vec4`/`Euler`) with masked dirty channel writes, `DiscreteKind`/`PayloadMeta`, `Quat` `±q` fixup, Marker palette tokens, Clip TimeWarp controls, `TimelineHistoryPanel`, and inline `CurveField`.

## Quick Start

Keep a `TimelineWidget`, `DopesheetWorkspace` (or `MultiViewHost` / `SequenceWorkspace`), and reusable `TimelineWidgetOutput` across frames:

```rust
use dopesheet::{DocId, DopesheetWorkspace, view::Viewport2D};
use dopesheet_egui::{TimelineWidget, TimelineWidgetOutput};

let mut workspace = DopesheetWorkspace::new(DocId(1), Viewport2D::default());
let mut timeline = TimelineWidget::new();
let mut output = TimelineWidgetOutput::default();
```

Render inside your egui frame (reusing `output.playback_intervals` capacity at `0 B`):

```rust
timeline.show_into(ui, &mut workspace, &mut output)?;
// Sample each traversal in output.playback_intervals in order.
```

- **Host clocks**: Set `timeline.config.playback_drive = PlaybackDrive::Host` and advance playback yourself; user seeks still appear in `output.playback_intervals`.
- **External commits & Undo**: Under `CommitPolicy::External`, inspect `output.pending_transaction` and call `accept_pending()` or `reject_pending()`. Under `HistoryPolicy::External`, keep the inverse from `accept_pending()` or drain `drain_undo_records()` FIFO after immediate edits.
- **Multi-pane & custom media**: Use `show_pane_into` with `MultiViewHost` (`host.create_pane(viewport)?`), or pass a `ClipContentPainter` via `show_with_painter_into` / `show_pane_with_painter_into` to render waveforms and thumbnails clipped to continuous loop/reflow spans.
- **Theme parity**: Call `TimelineTheme::dark_studio().apply_visuals(&ctx)` (or `light_studio()` / `high_contrast()`) to match `dopesheet-imgui` and the Web Studio.

## Headless Studio & Offscreen Screenshot

```sh
cargo run -p dopesheet-egui --example egui_studio
cargo nextest run -p dopesheet-egui --all-features
```

Set `DOPESHEET_EGUI_SCREENSHOT_OUT` (or `DOPESHEET_EGUI_LIGHT_SCREENSHOT_OUT`) when running `studio_software_offscreen_screenshot` to write an RGBA PNG without a GPU or windowing system.
