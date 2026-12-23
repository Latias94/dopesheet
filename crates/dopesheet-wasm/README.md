# dopesheet-wasm

WebAssembly bindings for Dopesheet's single-view authoring workspace. The crate uses `wasm-bindgen` and `js-sys` and leaves rendering to the host. See the [Canvas2D studio playground](../../examples/web-playground/) for build commands and a complete browser adapter.

## Studio lifecycle

1. Initialize the generated ES module and call `WasmStudio.new_studio_demo(width, height)` with logical pixels.
2. Forward input, viewport changes, and playback deltas. Pointer buttons use DOM numbers and keyboard commands use `KeyboardEvent.code`. The host supplies elapsed seconds. The studio uses `performance.now()` to measure snapshot rebuilds in the browser.
3. Call `update_snapshot()` after a change or `rebuild_snapshot()` to force a full refresh. Read the read-only `SnapshotStats` fields and `playhead_readout`, then call `stats.free()`. `rebuild_us` includes projection and Rust-side buffer packing.
4. Query the desired `*_len()` and `*_stride()`, grow the destination when needed, and call `copy_*_into(dst)`. The returned length is the number of elements written. An undersized destination returns zero and stays unchanged. Oversized destinations retain the unused suffix. Out-of-bounds positions and rejected edits are reported through JavaScript errors or unconsumed input.

The host owns each destination array. Its contents remain valid across Rust reallocations, new snapshots, and WebAssembly memory growth. Each rebuild replaces the contents available from the extractors. An import clears them until the next rebuild. `playhead_x_px()` is projected geometry. `playhead_tick()` and `playhead_subtick()` return the signed whole-tick floor and unsigned Q64.64 fraction as JavaScript `bigint` values.

`load_dsbin(bytes, max_bytes)` checks the byte length and uses the core's bounded decoder. The original workspace survives rejection. A successful import starts fresh history and selection and fits the loaded document. `export_dsbin()` returns a JS-owned `Uint8Array` of the committed archive.

`fit_all()` frames time and scalar values. Shift+F calls `frame_selection()`. `retime_cage_enabled()` / `set_retime_cage_enabled(enabled)` control the multi-key retime cage overlay (disabling cancels any active retime drag). `scroll_tracks(delta)` accepts logical pixels in every view mode. `move_sibling(index, generation, forward)` and `toggle_track_flag(index, generation, flag)` use the same lock checks as the desktop editors. Flag codes 0, 1 and 2 toggle mute, solo and lock. Bake has an independent one-million-key output budget.

## Keyboard and commands

`set_key_map_preset(preset)` installs Default (0), Blender (1), Maya (2), or DAW (3) bindings. Forward the physical `KeyboardEvent.code` and modifiers to `key_down`. The studio accepts KeyA/C/V/D/R/K/S, both brackets, Comma, Period, Equal or NumpadAdd, Minus or NumpadSubtract, Digit0 and Backspace in addition to the navigation, transport and history keys. The active preset determines which combinations are bound.

`execute_command(command_code)` bypasses keyboard bindings and returns whether the workspace consumed the command. Codes 0 through 5 select all, clear selection, copy selection, paste at the playhead, duplicate selection and split at the playhead, respectively. Clipboard commands use the workspace clipboard. Unknown command and preset codes throw.

## Schema 2 host contract

Check `SCHEMA_VERSION` in Rust or `studio.schema_version() === 2` in JavaScript. Buffer IDs 0 through 36 retain their layouts. IDs 37 and 38 add row coordinates, and ID 39 contains the retime cage.

Discrete Number inputs must be finite, nonnegative integers within their field width. This includes button and mode codes, capability bits, handle components, slot counts, buffer ranges and decoder caps. The maximum wasm32 count is 4,294,967,295. Pass a `Float64Array` of four-element records to `compile_curve_plan(requests, weights, slots)` so the binding can validate each track index, generation, slot and blend code. An invalid `buffer_name(id)` returns `undefined`. An invalid `copy_range_into(id, start, len, dst)` returns zero without writing.

`load_dsbin_with_limits` takes the archive bytes followed by nine caps in this order.

1. Input bytes
2. Track slots
3. Total key slots
4. Total clip slots
5. Total marker slots
6. Modifiers per track
7. Bytes per UTF-8 string
8. Peak memory bytes
9. Validation work units

Both load methods apply the smaller of each requested cap and its core default. Zero grants no capacity.

Read `capture_effect_code()` immediately after each mutation, including rejected commands, before projecting. Codes 0, 1 and 2 mean unchanged, acquire and release. `captured_button_code()` returns the current DOM button or -1. `last_commit_label()` and `last_commit_total_count()` report the last publication. `last_commit_kind_code()` returns 0 before a commit, 1 for undo, 2 for redo, and 3 through 13 for edit, delete, insert, move, trim, roll, ripple, retime, tangent edit, breakdown and reorder. Code 255 is reserved for unknown kinds.

### Retained rendering

Compare revision getters as JavaScript `bigint` values within one `snapshot_instance_id()`. `static_content_revision()` covers the ruler, rows, geometry and curves. `non_playhead_revision()` also covers overlays. Track `playhead_revision()` separately and refresh cached array offsets when `storage_revision()` changes. Use `rows_revision()` and `header_rows_revision()` to follow row updates, including the graph-only outliner.

After projection, `total_rows()`, `content_height_px()` and `max_scroll_y_px()` describe the expanded, filtered tree. `set_row_height_anchored(height, y)` scales around a canvas Y coordinate. `scroll_to_track(index, generation, alignment)` accepts nearest (0), top (1), center (2) or bottom (3).

Read `dirty_ranges()` before the next update. Each triple gives the buffer ID, first element and replacement length. A zero length clears the previous buffer. On projection failure the studio clears its packed arrays and dirty mask. Discard retained copies and retry after correcting the input. The next successful projection repopulates all arrays.

### Row heights and graph queries

The following setters return whether the layout changed. Heights must be finite and positive. The finite anchor is a logical canvas Y coordinate. Per-track overrides survive changes to the base policy.

- `set_row_height_policy_uniform(height_px, anchor_y_px)` sets the default height for all kinds.
- `set_row_height_policy_by_kind(group, curve, quat, discrete, clip, marker, anchor_y_px)` sets the six kind defaults.
- `set_track_row_height(index, generation, height_px, anchor_y_px)` sets an absolute override. Pass `undefined` or `null` for the height to inherit the default again.

After projection, `value_axis_ticks(target_spacing_px)` returns a `Float64Array` of [value, canvas Y, fraction from the minimum, zero bit] records. Invalid spacing or an absent graph pane produces an empty array.

`curve_ranges()` returns a `Uint32Array` with 14 words per visible curve. Each record starts with the track index and generation, followed by six (start, length) pairs for `curve_lines`, `polyline_points`, `m4_strips`, `m4_points`, `graph_keys` and `tangent_handles` in that order. Multiply by each buffer's stride to convert record ranges to element ranges.

## Snapshot layouts

Each table row names an extractor family. The length and stride count array elements. Geometry and metadata with matching record counts use the same record order. A pair named `track`, `key`, `clip`, `marker`, or `transition` is the exact `(index, generation)` as two `u32` elements. A label is two `u32` elements `(byte offset, byte length)` into the indicated UTF-8 buffer. Point and media offsets count records.

Signed ticks and laps use two's-complement `(lo, hi)` words. Reconstruct a signed tick with `BigInt.asIntN(64, (BigInt(hi) << 32n) | BigInt(lo))`. Media source times use four little-endian `u32` words for signed Q64.64, with the fractional words first. Payloads use unsigned `(lo, hi)` words.

| Buffer | Element | Record fields in order |
| --- | --- | --- |
| `rows` | `f32` | Top Y, height |
| `row_indices` | `u32` | Zero-based expanded row index, independent of scroll |
| `row_content_y` | `f32` | Row top in pixels from the content origin, independent of scroll |
| `row_data` | `u32` | Track, tree depth, kind, flags, track item count, name in `track_names` |
| `track_names` | `u8` | UTF-8 bytes |
| `keys_xy` | `f32` | X, center Y |
| `key_ids` | `u32` | Track, key, tick, interpolation, flags |
| `summary_keys` | `f32` | X, center Y |
| `summary_data` | `u32` | Group track, tick, key count, all-selected and any-selected bits |
| `density_spans` | `f32` | Left X, right X, center Y, normalized density |
| `density_data` | `u32` | Track, key count |
| `curve_lines` | `f32` | Four XY points, zero-filled where unused |
| `curve_data` | `u32` | Track, primitive kind, selected bit, polyline start, polyline count |
| `polyline_points` | `f32` | X, Y |
| `m4_strips` | `u32` | Track, point start, point count |
| `m4_points` | `f32` | X, Y |
| `graph_keys` | `f32` | X, Y |
| `graph_key_ids` | `u32` | Track, key, interpolation, flags |
| `tangent_handles` | `f32` | Knot X, knot Y, handle X, handle Y |
| `tangent_data` | `u32` | Track, key, outgoing bit, flags |
| `clips` | `f32` | Left X, right X, row Y, height |
| `clip_data` | `u32` | Track, clip, loop mode, flags, media start, media count, label in `clip_labels`, payload |
| `clip_labels` | `u8` | UTF-8 bytes |
| `media_segments` | `f32` | Left X, right X |
| `media_segment_data` | `u32` | Source start (four words), source end (four words), lap, reversed bit |
| `crossfades` | `f32` | Left X, right X, row Y, height |
| `crossfade_data` | `u32` | Track, transition, SmoothStep bit |
| `crossfade_envelopes` | `u32` | Rising clip, phase start and duration, visible offset, curve tag and four f64 bit pairs ([layout](../../docs/adr/0008-c99-ffi-and-wasm-abi-boundaries.md#incremental-wasm-transfer-and-compiled-evaluation)) |
| `markers` | `f32` | Left X, right X, row Y |
| `marker_data` | `u32` | Track, marker, RGB token, selected bit, range bit, label in `marker_labels`, payload |
| `marker_labels` | `u8` | UTF-8 bytes |
| `ruler_ticks` | `f32` | X, line strength, label alpha |
| `ruler_data` | `u32` | Tick, tier, label in `ruler_labels` |
| `ruler_labels` | `u8` | UTF-8 bytes |
| `playhead_x` | `f32` | X |
| `loop_range` | `f32` | Left X, right X, or empty |
| `snap_guides` | `f32` | X |
| `snap_guide_data` | `u32` | Tick, target kind |
| `marquee_rect` | `f32` | Minimum X/Y, maximum X/Y, or empty |
| `retime_cage` | `f32` | Left X, right X, pivot X, graph present, graph top, graph bottom, sheet present, sheet top, sheet bottom. Empty without a cage. Each absent range uses three zeros. |

Row kinds `0` through `5` denote group, scalar curve, quaternion, discrete, clip, and marker. Row flag bits `0` through `4` denote selected, collapsed, muted, solo, and locked. Bit `5` reports an effective lock from the track or an ancestor. Interpolation codes `0` through `3` denote constant, linear, cubic Bézier, and easing. Curve primitive codes `0` through `3` denote line, step, cubic Bézier, and polyline. Clip loop modes `0` through `2` denote clamp, loop, and ping-pong. The first two flags in key, graph key, tangent, and clip records denote selected and hovered. Bit `2` denotes a dual-valued Dope Sheet key or a warped clip. Ruler tiers `0` through `2` denote small, medium, and big. Snap kinds `0` through `5` denote playhead, frame grid, musical grid, marker, clip edge, and key.
