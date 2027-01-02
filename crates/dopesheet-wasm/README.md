# dopesheet-wasm

WebAssembly bindings for Dopesheet's multi-sequence studio workspace and renderer-independent Schema 6 snapshot. The crate uses only `wasm-bindgen` and `js-sys` (zero `serde` dependency under `--no-default-features`) and leaves rendering to the host. See the [Canvas2D 3-column studio playground](https://github.com/Latias94/dopesheet/tree/main/examples/web-playground) for build commands and a complete browser adapter, and the [Host Integration Guide](https://github.com/Latias94/dopesheet/blob/main/docs/HOST_INTEGRATION.md) for retained rendering and clock-sync best practices.

The default features are `nle` (nonlinear editing), `binary` (archive I/O) and `demo` (the 0.8.0 flagship showcase scene). Each is optional. Use `new WasmStudio(width, height)` for an empty workspace with any feature set.

## Studio lifecycle

1. Initialize the generated ES module and call `WasmStudio.new_studio_demo(width, height)` with logical pixels.
2. Assert `studio.schema_version() === 6` and `studio.buffer_count() === 91` against your host buffer registry.
3. Forward input (`pointer_down`, `pointer_double_click`, `pointer_move`, `pointer_up`, `pointer_wheel` with `WheelGranularity`, `key_down`), viewport/range-bar events, and frame steps (`advance_frame(dt_secs)` / `advance_view(dt_secs)`). Drive `requestAnimationFrame` on demand from `repaint_hint_code()` / `repaint_after_ms()` (`0 = Idle`, `1 = Continuous`, `2 = AfterMs`).
4. Call `update_snapshot()` after a change or `rebuild_snapshot()` to force a full refresh. Read the read-only `SnapshotStats` fields (including `pinned_rows_height_px` and `secondary_ruler_ticks`), then call `stats.free()`.
5. Apply `dirty_ranges` (buffer `52`) patches via `copy_range_into(id, start, len, dst)` into caller-owned typed arrays.

## Schema 6 host contract (`0..=90`, 91 buffers)

Check `SCHEMA_VERSION === 6` and `BUFFER_COUNT === 91` (`studio.schema_version() === 6 && studio.buffer_count() === 91`):

- **`row_data` (buffer `1`, stride `10`)**: `[track_idx, track_gen, depth, kind, flags, count, name_offset, name_len, name_match_start, name_match_end]`.
  - `flags`: bit 1 `collapsed`, bit 2 `muted`, bit 3 `solo`, bit 4 `locked`, bit 5 `effective_locked`, bit 6 `inherited_muted`, bit 7 `solo_dimmed`, bit 8 `has_modifiers`, **bit 9 `curve_pinned`**, **bit 10 `ruler_pinned`**, **bit 11 `row_pinned`**, bits `12..=15` `channel_role` (`0 = None`, `1..=4 = AxisX..W`, `5..=8 = ColorR..A`).
  - `name_match_start` / `name_match_end`: UTF-8 byte offsets (`0xFFFFFFFF` when absent, zero `u16` truncation).
- **`key_ids` (buffer `4`, stride `8`) word 7**: bit `2` = `has_dual_value`, **bits `8..=10` = `KeyframeType`** (`0 = Keyframe`, `1 = Breakdown`, `2 = Extreme`, `3 = Jitter`, `4 = MovingHold`).
- **`graph_key_ids` (`15`, stride `6`) word 5**: static buffer packing **bits `8..=10` = `KeyframeType`** only (selection/hover live in buffers `46`/`50` so selection and hover never invalidate static curve storage). **`dense_graph_key_ids` (`49`, stride `6`) word 5**: dynamic controls buffer packing bit `0` = `selected`, bit `1` = `hovered`, and **bits `8..=10` = `KeyframeType`** (preserved via `|=`).
- **`tangent_data` (buffer `17`, stride `6`) word 5**: bit `0` = `selected`, bit `1` = `hovered`, **bit `2` = `weighted`**, bits `4..=7` = `TangentMode` (`0..=4`).
- **`curve_data` (buffer `10`, stride `6`) word 3**: LE bytes `[start_endpoint_flags, end_endpoint_flags, origin_flags, graph_series_kind]` (`0 = ScalarCurve`, `1..=4 = QuatComponent(X..W)`, `5 = QuatAngularVelocity`).
- **`hover_target` (buffer `50`, stride `13`)**: kinds `1..=9` plus **`10 = MarkerEdge`** (word 5 = `is_end`), **`11 = RazorCut`** (word 5 bit 0 = `allowed`, bit 1 = `all_tracks`), **`12 = ClipWarpKey`**, **`13 = WorkRangeEdge`** (word 5 = `is_end`), and **`14 = WorkRangeBody`**.
- **`drag_feedback_data` (buffer `67`, stride `11`)**: `[kind (1..=15), flags, tick0_lo, tick0_hi, tick1_lo, tick1_hi, tick2_lo, tick2_hi, tick3_lo, tick3_hi, aux]` preserving all ticks as full `i64` dual words plus `ClipEditKind` (`0..=6`) / `CurveSculptMode` (`0..=3`) in `aux`, **`14 = WorkRange`** (`tick0 = start`, `tick1 = end`), and **`15 = TimeExtend`** (`flags = side (0 = Left, 1 = Right)`, `tick0 = pivot`, `tick1 = delta`).

### Schema 6 buffers (`68..=90`)

| ID | Layer | Name | Element | Stride | Record fields in order |
| --- | --- | --- | --- | --- | --- |
| 68 | `overlay` | `ripple_ghosts` | `f32` | 4 | `x0`, `x1`, `row_y`, `height` |
| 69 | `overlay` | `ripple_ghost_data` | `u32` | 5 | `track (idx, gen)`, `clip (idx, gen)`, `row_index` |
| 70 | `overlay` | `ghost_curve_segments` | `u32` | 14 | `track (idx, gen)`, `kind`, `flags`, `point_start`, `point_len`, `p0..p3 (8 × f32::to_bits)` |
| 71 | `overlay` | `ghost_polyline_points` | `f32` | 2 | `x`, `y` |
| 72 | `hover` | `razor_guide` | `f32` | 3 | `x_px`, `y_top`, `y_bottom` (empty when inactive) |
| 73 | `hover` | `razor_guide_data` | `u32` | 7 | `tick (lo, hi)`, `flags` (`allowed \| all_tracks<<1 \| has_track<<2 \| has_clip<<3`), `track (idx, gen)`, `clip (idx, gen)` |
| 74 | `geometry` | `color_strips` | `f32` | 4 | `x0`, `x1`, `row_y_px`, `height_px` |
| 75 | `geometry` | `color_strip_data` | `u32` | 5 | `group (idx, gen)`, `row_index`, `stop_start`, `stop_len` |
| 76 | `geometry` | `color_stops` | `f32` | 6 | `u_frac`, `r`, `g`, `b`, `a` (`0..=1`), `hdr` (`0.0` or `1.0`) |
| 77 | `geometry` | `discrete_bands` | `f32` | 4 | `x0`, `x1`, `row_y_px`, `height_px` |
| 78 | `geometry` | `discrete_band_data` | `u32` | 13 | `track (idx, gen)`, `key (idx, gen)`, `row_index`, `kind_flags`, `color_token`, `payload (lo, hi)`, `label_offset`, `label_len`, `start_tick (lo, hi)` |
| 79 | `geometry` | `discrete_labels` | `u8` | 1 | UTF-8 label bytes for `discrete_bands` |
| 80 | `curves` | `quat_discontinuities` | `f32` | 1 | `x_px` |
| 81 | `curves` | `quat_discontinuity_data` | `u32` | 5 | `track (idx, gen)`, `key (idx, gen)`, `kind` (`0 = AutoAligned`, `1 = HermiteFlip`) |
| 82 | `geometry` | `ruler_markers` | `u32` | 10 | `x0_bits`, `x1_bits`, `track (idx, gen)`, `marker (idx, gen)`, `lane`, `color_token`, `label_offset`, `label_len` |
| 83 | `geometry` | `ruler_marker_labels` | `u8` | 1 | UTF-8 label bytes for `ruler_markers` |
| 84 | `curves` | `curve_flags` | `u8` | 1 | `CurveVisualFlags` (`PINNED=1, ISOLATION_DIMMED=2, MUTED=4, SOLO_DIMMED=8`) per curve; updated on lightweight `Styles` pass |
| 85 | `overlay` | `overlay_ranges` | `f32` | 6 | `has_context`, `ctx_x0`, `ctx_x1`, `has_media_bounds`, `media_x0`, `media_x1` (empty when both absent) |
| 86 | `geometry` | `clip_warp_points` | `f32` | 3 | `x_px`, `y_norm`, `speed_ratio` |
| 87 | `geometry` | `clip_warp_point_data` | `u32` | 8 | `track (idx, gen)`, `clip (idx, gen)`, `warp_track (idx, gen)`, `key (idx, gen)` |
| 88 | `ruler` | `secondary_ruler_ticks` | `f32` | 3 | `x_px`, `line_strength`, `label_alpha` |
| 89 | `ruler` | `secondary_ruler_data` | `u32` | 5 | `tick (lo, hi)`, `tier (0..=2)`, `label_offset`, `label_len` |
| 90 | `ruler` | `secondary_ruler_labels` | `u8` | 1 | UTF-8 label bytes for `secondary_ruler_ticks` |

## Headless Studio Panel Bridge (`serde`-free)

- **Palette**: `palette_json(preset)` delegates directly to `dopesheet::studio::TimelinePalette::to_json_string()`.
- **Toolbar & Modes**: `toolbar_state_json()`, `apply_toolbar_action(action_code, arg)`, `set_tool_mode(0..=6)`, `set_ripple_preview_mode(0..=1)`, `set_y_axis_mode(0..=2)`, `set_secondary_ruler_mode(0..=4)`, `set_auto_key_mode(0..=2)`, `set_retime_pivot_mode(0..=3, custom_tick)`.
- **SubSequence Breadcrumbs**: `breadcrumb_json()`, `drill_into_clip(...)`, `pop_subsequence()`, `pop_to_depth(depth)`.
- **Outliner & Sticky Pinned Rows**: `outliner_json()`, `set_filter_chips(...)`, `begin_rename` / `commit_rename(stamp_token, name)` / `cancel_rename`, `toggle_pin_row(track_idx, track_gen)` / `clear_pinned_rows()` / `is_row_pinned(track_idx, track_gen)` / `pinned_rows_height_px()`, `toggle_pin_curve`, `toggle_ruler_pinned`, M/S/L drag-paint (`begin_flag_paint`, `paint_visit_track`, `finish_flag_paint`, `cancel_flag_paint`), and 3-zone reparent (`begin_reparent_drag`, `finish_reparent_drop`, `cancel_reparent_drag`).
- **Inspector, Curve Sculpt & TimeExtend**: `inspector_json()`, `apply_inspector_compound`, `begin_compound_edit` / `update_compound_edit` / `commit_compound_edit` / `cancel_compound_edit`, `align_quat_hemispheres`, `euler_filter`, `set_key_type`, `tangent_op`, `enable_clip_warp_curve`, `set_discrete_payload`, `set_marker_properties`, `begin/update/commit/cancel_curve_sculpt`, `begin/update/commit/cancel_time_extend`.
- **Context Menu & History**: `context_menu_json(x_px, y_px)` / `execute_context_action(stamp_token, action_id, arg)` / `close_context_menu`, `history_json(max_entries)` / `jump_history(jump_stamp_token, position)`.
- **Viewport Bars & Focus Ring**: `time_bar_geometry_json` / `value_bar_geometry_json` + pointer handlers, `focus_tab` / `set_focus_region` / `focus_region`.
