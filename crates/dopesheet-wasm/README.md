# dopesheet-wasm

WebAssembly bindings for Dopesheet's single-view authoring workspace. The crate uses `wasm-bindgen` and `js-sys` and leaves rendering to the host. See the [Canvas2D studio playground](../../examples/web-playground/) for build commands and a complete browser adapter, and [`docs/HOST_INTEGRATION.md`](../../docs/HOST_INTEGRATION.md) for retained rendering and clock-sync best practices.

The default features are `nle` (nonlinear editing), `binary` (archive I/O) and `demo` (the sample scene). Each is optional. Use `new WasmStudio(width, height)` for an empty workspace with any feature set.

## Studio lifecycle

1. Initialize the generated ES module and call `WasmStudio.new_studio_demo(width, height)` with logical pixels.
2. Forward input (`pointer_down`, `pointer_double_click`, `pointer_move`, `pointer_up`, `pointer_wheel` with `WheelGranularity`, `key_down`), viewport changes, and frame steps (`advance_frame(dt_secs)` / `advance_view(dt_secs)`). Drive `requestAnimationFrame` on demand from `repaint_hint_code()` / `repaint_after_ms()` (`0 = Idle`, `1 = Continuous`, `2 = AfterMs`).
3. Call `update_snapshot()` after a change or `rebuild_snapshot()` to force a full refresh. Read the read-only `SnapshotStats` fields (`repaint_hint`, `repaint_after_ms`, `hold_spans`, `playhead_readout`, etc.), then call `stats.free()`.
4. Query the desired `*_len()` and `*_stride()`, grow the destination when needed, and call `copy_*_into(dst)` or `copy_range_into(id, start, len, dst)`.

## Schema 4 host contract

Check `SCHEMA_VERSION` in Rust or `studio.schema_version() === 4` in JavaScript. Schema 4 exposes 68 typed-array buffers (`0..=67`) with full partial-row patch parity across all 8 `RowPrimitiveRanges` slots (including `hold_spans` and `clip_fades`) plus per-curve `curve_key_lod_alpha`:

- **`row_data` word 4 (`flags`)**: bits `1..=8` pack `collapsed`, `muted`, `solo`, `locked`, `effective_locked`, `inherited_muted`, `solo_dimmed`, and `has_modifiers`; bits `12..=15` pack `channel_role` (`0 = None`, `1..=4 = AxisX..W`, `5..=8 = ColorR..A`).
- **`summary_data` word 5**: bit `0` packs `collapsed`.
- **`tangent_data` word 5 (`flags`)**: bit `0` = `selected`, bit `1` = `hovered`, bits `4..=7` = `TangentMode` (`0 = AutoClamped`, `1 = Auto`, `2 = Vector`, `3 = Aligned`, `4 = Free`).
- **`hover_target` (buffer `50`)**: kinds `1..=9` cover key, tangent handle, clip body, clip edge, marker, row, clip fade handle (`7`), loop range edge (`8`), and loop range body (`9`).

### Schema 4 buffers (`54..=67`)

| ID | Layer | Name | Element | Record fields in order |
| --- | --- | --- | --- | --- |
| 54 | `geometry` | `hold_spans` | `f32` | `x0`, `x1`, `row_y_px` |
| 55 | `geometry` | `hold_span_data` | `u32` | Track `(idx, gen)`, `row_index`, `start_tick (lo, hi)`, `end_tick (lo, hi)` |
| 56 | `geometry` | `clip_fades` | `f32` | `in_x0`, `in_x1`, `in_handle_x`, `in_exponent`, `out_x0`, `out_x1`, `out_handle_x`, `out_exponent` |
| 57 | `geometry` | `clip_fade_data` | `u32` | `in_flags`, `out_flags` (bit `0` = `has_fade`, bit `1` = `handle_visible`, bits `4..=7` = `FadeCurve` kind `0..=3`) |
| 58 | `curves` | `curve_key_lod_alpha` | `u8` | Deterministic `[0, 255]` unselected-key alpha per visible curve |
| 59 | `overlay` | `ghost_keys` | `f32` | `x_px`, `sheet_y_px`, `graph_y_px` |
| 60 | `overlay` | `ghost_key_data` | `u32` | Track `(idx, gen)`, key `(idx, gen)`, `row_index` (`0xFFFFFFFF` if absent), flags (bit `0` = `has_sheet_y`, bit `1` = `has_graph_y`, bit `2` = `has_row_index`) |
| 61 | `overlay` | `value_snap_guide` | `f32` | `y_px`, `value`, `kind` (or empty) |
| 62 | `overlay` | `loop_selection` | `f32` | `x0`, `x1`, `loop_enabled` (`0.0` or `1.0`), or empty |
| 63 | `overlay` | `work_range` | `f32` | `x0`, `x1`, or empty |
| 64 | `hover` | `hover_time` | `f32` | `x_px`, or empty |
| 65 | `hover` | `hover_time_data` | `u32` | `tick (lo, hi)`, or empty |
| 66 | `overlay` | `drag_feedback` | `f32` | `anchor_x`, `anchor_y`, `v0`, `v1`, `v2`, `v3` (or empty) |
| 67 | `overlay` | `drag_feedback_data` | `u32` | `kind (1..=12)`, `flags`, `tick0 (lo, hi)`, `tick1 (lo, hi)` (or empty) |

### Motion, modes, input & palette APIs

- `pointer_wheel(x, y, dx, dy, shift, ctrl, alt, granularity)` accepts `WheelGranularity` (`0`/omitted = `Pixel`, `1` = `Line`, `2` = `Page`).
- `pointer_double_click(x, y, button, shift, ctrl, alt)` dispatches shape-preserving Bézier span key insertion.
- `key_allows_repeat(code)` exposes the canonical `dopesheet::studio::key_allows_repeat` rule.
- `advance_view(dt_secs)` / `advance_frame(dt_secs)` return `WasmFrameOutcome { needs_redraw, needs_tick, repaint_hint, repaint_after_ms }` (free with `.free()`).
- `set_reduced_motion(bool)` / `reduced_motion()`, `set_follow_mode(u8)` / `follow_mode()`, `set_tool_mode(u8)` / `tool_mode()`, and `set_retime_pivot_mode(u8)` / `retime_pivot_mode()`.
- `palette_json(preset)` exports the `dopesheet::studio::TimelinePalette` JSON tokens for Dark Studio (`0`), Light Studio (`1`), and High Contrast (`2`).
