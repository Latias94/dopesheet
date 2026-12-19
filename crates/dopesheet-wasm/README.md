# dopesheet-wasm

WebAssembly bindings for Dopesheet's single-view authoring workspace. The crate uses `wasm-bindgen` and `js-sys` and leaves rendering to the host. See the [Canvas2D studio playground](../../examples/web-playground/) for build commands and a complete browser adapter.

## Studio lifecycle

1. Initialize the generated ES module and call `WasmStudio.new_studio_demo(width, height)` with logical pixels.
2. Forward input, viewport changes, and playback deltas. Pointer buttons use DOM numbers and keyboard commands use `KeyboardEvent.code`. The host supplies elapsed seconds. The studio uses `performance.now()` to measure snapshot rebuilds in the browser.
3. Call `rebuild_snapshot()` after a change. Read the `SnapshotStats` fields and `playhead_readout`, then call `stats.free()`. `rebuild_us` includes projection and Rust-side buffer packing.
4. Query the desired `*_len()` and `*_stride()`, grow the destination when needed, and call `copy_*_into(dst)`. The returned length is the number of elements written. An undersized destination returns zero and stays unchanged. Oversized destinations retain the unused suffix. Out-of-bounds positions and rejected edits are reported through JavaScript errors or unconsumed input.

The host owns each destination array. Its contents remain valid across Rust reallocations, new snapshots, and WebAssembly memory growth. Each rebuild replaces the contents available from the extractors. An import clears them until the next rebuild. `playhead_x_px()` is projected geometry. `playhead_tick()` and `playhead_subtick()` return the signed whole-tick floor and unsigned Q64.64 fraction as JavaScript `bigint` values.

`load_dsbin(bytes, max_bytes)` checks the byte length and uses the core's bounded decoder. The original workspace survives rejection. A successful import starts fresh history and selection and fits the loaded document. `export_dsbin()` returns a JS-owned `Uint8Array` of the committed archive.

`fit_all()` frames time and scalar values. Shift+F calls `frame_selection()`. `scroll_tracks(delta)` accepts logical pixels in every view mode. `move_sibling(index, generation, forward)` and `toggle_track_flag(index, generation, flag)` use the same lock checks as the desktop editors. Flag codes 0, 1 and 2 toggle mute, solo and lock. Bake has an independent one-million-key output budget.

## Snapshot layouts

Each table row names an extractor family. The length and stride count array elements. Geometry and metadata with matching record counts use the same record order. A pair named `track`, `key`, `clip`, `marker`, or `transition` is the exact `(index, generation)` as two `u32` elements. A label is two `u32` elements `(byte offset, byte length)` into the indicated UTF-8 buffer. Point and media offsets count records.

Signed ticks and laps use two's-complement `(lo, hi)` words. Reconstruct a signed tick with `BigInt.asIntN(64, (BigInt(hi) << 32n) | BigInt(lo))`. Media source times use four little-endian `u32` words for signed Q64.64, with the fractional words first. Payloads use unsigned `(lo, hi)` words.

| Buffer | Element | Record fields in order |
| --- | --- | --- |
| `rows` | `f32` | Top Y, height |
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

Row kinds `0` through `5` denote group, scalar curve, quaternion, discrete, clip, and marker. Row flag bits `0` through `4` denote selected, collapsed, muted, solo, and locked. Bit `5` reports an effective lock from the track or an ancestor. Interpolation codes `0` through `3` denote constant, linear, cubic Bézier, and easing. Curve primitive codes `0` through `3` denote line, step, cubic Bézier, and polyline. Clip loop modes `0` through `2` denote clamp, loop, and ping-pong. The first two flags in key, graph key, tangent, and clip records denote selected and hovered. Bit `2` denotes a dual-valued Dope Sheet key or a warped clip. Ruler tiers `0` through `2` denote small, medium, and big. Snap kinds `0` through `5` denote playhead, frame grid, musical grid, marker, clip edge, and key.
