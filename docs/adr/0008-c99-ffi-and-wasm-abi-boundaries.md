---
status: accepted
date: 2026-12-09
---

# ADR-0008 — C99 FFI and WASM ABI Boundaries

## Context and Problem Statement

Native hosts need to load and edit `.dsbin` documents and sample tracks through a stable C ABI. Browser hosts need to retain rendered timeline snapshots across frames. The core owns canonical documents and reusable evaluation and projection buffers. Each adapter needs a lifetime contract suited to its host's memory model.

## Decision Drivers

- Keep the core renderer-agnostic and preserve its prohibition on unsafe code.
- Reuse core document validation, compiled batch binding, and snapshot projection.
- Allow allocation-free batch evaluation after compilation and safe reuse of browser snapshot buffers.
- Give hosts explicit ownership, buffer extents, and error reporting across each boundary.

## Considered Options

- A blanket C binding over Rust internals and allocation layouts.
- A narrow C99 ABI with opaque handles and an independent WASM snapshot boundary that copies into JavaScript-owned storage.
- A WASM snapshot API returning borrowed typed-array views into linear memory.

## Decision Outcome

Use the narrow native ABI and JavaScript-owned snapshots. The native adapter owns the pointer operations and relies on core for document validation and evaluation. A browser adapter can reuse core projection storage while each published snapshot resides in memory the JavaScript host owns.

### Native C99 ownership and validity

[`dopesheet.h`](../../crates/dopesheet-ffi/include/dopesheet.h) defines the versioned ABI. Status codes use `int32_t`, time uses `int64_t` ticks, and array lengths use `size_t`. Tracks use an index and generation together. The document, curve batch, and quaternion batch are opaque handles.

Every non-null handle from `ds_doc_new`, `ds_doc_decode_dsbin`, or a batch compile function transfers to the caller. The caller releases it at most once with the matching `ds_*_free`. The free functions accept `NULL` as a no-op. Using a freed, dangling, or forged pointer is caller undefined behavior. An encoded byte buffer has a separate lifetime. Release it with `ds_bytes_free` using the original pointer and exact length.

The caller supplies correctly aligned pointers to live storage covering the specified ranges, with initialized input and writable output. The caller keeps that storage valid for the duration of the call. A document can be used concurrently for read-only calls, including batch compilation and evaluation, while no thread mutates or frees it. Each batch has mutable span caches. Its caller must externally serialize all uses of that batch, including destruction. Successful document mutations invalidate batches through the core publication identity. A decoded document receives a fresh runtime identity even when its persisted document ID matches.

The batch input and output ranges must be entirely disjoint or start at exactly the same address. The adapter checks addresses and byte extents before forming Rust slices and returns `DS_STATUS_INVALID_ARGUMENT` for partial overlap. In-place evaluation uses a single mutable view of caller storage. Scalar evaluation copies the active base slots into batch-owned scratch before applying writes. Quaternion evaluation applies writes directly to the initialized slots. Disjoint outputs can be uninitialized on entry. Scalar writes are staged in scratch and copied into the output. For quaternions, the adapter seeds the output via a raw copy before creating the mutable slice. Evaluation uses the allocation made at compilation and preserves base values in unused slots.

### Concurrent playback, archive discovery, and budget tightening

`ds_doc_tracks` (O(N) paginated batch enumeration), `ds_doc_track_at`, and `ds_doc_timebase` let native hosts inspect decoded archives without out-of-band manifests, while `ds_decode_limits_tighten` intersects dual-layer decode budgets monotonically across every field.

`ds_curve_plan_compile_with_policy`, `ds_quat_plan_compile_with_policy`, and `ds_group_plan_compile_with_policy` create immutable `DsCurvePlan`, `DsQuatPlan`, and `DsGroupPlan` handles for a document publication. Choose compatible `DS_EVAL_*` flags and query `ds_*_plan_requirements` for capacities and staging bytes. Each reader creates an exclusive `DsPlaybackScratch` with `ds_playback_scratch_create` and calls the matching `ds_playback_scratch_prepare*` before evaluation or after switching plans.

Readers may call `ds_curve_plan_evaluate` or Q64.64 `ds_{curve,quat,group}_plan_evaluate_real(floor_tick, frac_u64)` concurrently against the same read-only document and plan with independent scratch and outputs. Each call accepts disjoint or exactly in-place buffers and preserves unbound base slots. Recompile after publication. Join readers before mutation or destruction, then release each handle once with `ds_playback_scratch_destroy` or `ds_*_plan_destroy`. All destroy calls accept `NULL`.

### C99 error and panic reporting

Each C entry point catches unwinding Rust panics with `catch_unwind` when built with `panic = "unwind"`. Status-returning calls report `DS_STATUS_INTERNAL_PANIC`. Constructors returning a direct pointer return `NULL`, the ABI version query returns zero, and void calls report the error through the thread-local message. The error getter always returns a non-null NUL-terminated UTF-8 string, including an empty string when no error is recorded. Its pointer is valid until the next `ds_*` call on the same thread. The getter leaves the message available for repeated queries.

The caller remains responsible for pointer validity, lifetimes, aliasing, and thread exclusivity. The adapter can detect null pointers, numeric range errors, and partial overlap. A non-null address alone carries no evidence that an allocation exists. Panic containment leaves the state affected by an unexpected panic unspecified. `panic = "abort"` and allocation failures that abort remain process-level events.

### WASM snapshot ownership

The WASM adapter keeps `TimelineViewSnapshot` and its projection scratch inside the module. JavaScript allocates and reuses typed arrays backed by its own `ArrayBuffer` storage. For each snapshot, the adapter checks destination capacities, copies the initialized projected fields into those arrays, and reports the written counts and snapshot identity. JavaScript renders the written ranges and may retain them across later module calls and WASM memory growth. A retained snapshot's contents remain valid until JavaScript overwrites or reuses its buffers.

Keep any temporary view into linear memory inside the synchronous copy and obtain it after operations that may grow memory. Module growth can detach old views, and the next projection can reuse Rust's scratch storage. Carry ticks and 64-bit identities losslessly if exposed to JavaScript. Positions projected into screen space can use floating-point typed arrays.

### Incremental WASM transfer (Schema 2) and compiled evaluation

`SCHEMA_VERSION = 2` retains buffers `0..=36` and adds `row_indices` (37), `row_content_y` (38), and `retime_cage` (39). All discrete JavaScript `Number` inputs (IDs, button/mode codes, capability bits, slot counts, buffer ranges, and the 9 `load_dsbin_with_limits` caps) are validated as finite non-negative integers within width before conversion. Retained revision getters (`snapshot_instance_id`, `static_content_revision`, `non_playhead_revision`, `playhead_revision`, `rows_revision`, `storage_revision`, `header_rows_revision`), axis/row helpers (`value_axis_ticks`, `set_row_height_policy`, `set_track_row_height`, `set_row_height_anchored`, `scroll_to_track`), `KeyMap` preset selection, and capture/commit getters (`capture_effect_code`, `captured_button_code`, `last_commit_*`) mirror the core retained contract. On projection failure, packed arrays and dirty state are cleared until the next successful projection; browser hosts retain an explicit `fullResyncRequired` flag until a full copy and draw succeed.

`update_snapshot` repacks affected layers. Read `dirty_layers_mask` and `dirty_ranges` before the next update. Each triple identifies a buffer, first element and replacement length. The current adapter replaces whole affected buffers, with zero length indicating removal. `copy_range_into` copies a checked element range to the prefix of a matching typed array. The exported binding accepts `id`, `start` and `len` as JavaScript numbers (`f64`). It checks that each is a finite integer in `0..=4294967295` before converting it to an index. This prevents modulo conversion at the Wasm boundary. Invalid indices, types, bounds or capacity return zero and leave the destination intact.

Buffer 36 (`crossfade_envelopes`) supplements buffers 23 and 24 in the same record order. Each 17-word `Uint32Array` record contains the rising clip index and generation, signed tick pairs for phase start, duration and visible overlap offset, a curve tag, and four binary64 parameter pairs. All pairs store the low word first. Tags 0 and 1 denote linear and smoothstep. Tag 2 stores cubic Bézier controls (x1, y1, x2, y2). Tag 3 stores the exponential exponent in the first pair. Unused parameters are zero.

`snapshot_identity` is empty before projection. It then returns low/high `u32` pairs for instance, document, history head, publication revision, preview sequence, lease owner and lease sequence. Committed reads use zero for the last two pairs. Interactive layer changes can occur under the same document identity.

`compile_curve_plan` takes four `u32` values per request (track index, generation, slot, blend), one weight per request and the output slot count. Blend codes 0 and 1 select override and additive writes in request order. `WasmCurvePlan::evaluate` reuses the player's scratch and accepts a signed floor tick and unsigned fractional limb as JavaScript `BigInt` values with `f64` base and output arrays.

### Incremental WASM transfer (Schema 3) and optional slim features

`SCHEMA_VERSION = 3` expands the buffer table to 54 buffers (`0..=53`), separating static geometry (`rows`, `geometry`, `curves`, `ruler`) from dynamic `selection`, `hover`, and `controls` buffers (`m4_spans` 40, `selected_*` 41–46, `summary_selections` 47, `dense_graph_keys` / `dense_graph_key_ids` 48–49, 13-word `hover_target` 50 carrying target identity plus 7 O(1) buffer indices, persistent `curve_ranges` 51, `dirty_ranges` 52, `selected_dense_graph_keys` 53). `curve_data` word 3 packs `SegmentEndpoints` (bits `0..16`) and `SegmentOriginFlags` (bits `16..24`) at zero additional bytes per segment.

`dirty_ranges` emits 4-word patch records `[buffer_id, first_changed_elem, patch_len, new_total_len]` driven by `ProjectionDamage`, allowing same-length single-track edits to copy only the modified sub-range while pure hover touches only interaction buffers and pure playback emits no buffer patches. All discrete JS `Number` inputs (including `set_dense_curve_output`) are validated as finite non-negative integers via `f64`. `dopesheet-wasm` exposes default-on `nle`, `binary`, and `demo` features so curve-only web hosts can compile with `--no-default-features`, and `dopesheet-ffi` preserves `DS_ABI_VERSION = 1` symbols while unifying compiled batches and plans on `EvalPolicy::playback()`.

### Incremental WASM transfer (Schema 5, `0..=87`, 88 Buffers) and `serde`-free panel bridge

`SCHEMA_VERSION = 5` (`BUFFER_COUNT = 88`, exact IDs `0..=87`) exports `buffer_count() -> u32` (asserted `=== 88` at JS boot against a declarative buffer registry) and expands the typed-array protocol across all v0.7.0 visual primitives while preserving zero-allocation partial patching:

- **20 new buffers (`68..=87`)**: `ripple_ghosts` (`68..=69`), `ghost_curves` (`70..=71`), `razor_guide` (`72..=73`), `color_strips/stops` (`74..=76`), `discrete_bands/labels` (`77..=79`), `quat_discontinuities` (`80..=81`), `ruler_markers` (`82..=83`), `curve_flags` (`84`), `overlay_ranges` (`85`), and `clip_warp_points` (`86..=87`). Every buffer declares an explicit layer owner, range table, empty-clear rule, and is verified against a full-rebuild parity oracle (`schema5_partial_patch_matches_full`).
- **Lossless bit-packing and wide strides**: `pack_controls` preserves `KeyframeType` bits `8..=10` via bitwise OR; `curve_data` word 3 byte 3 packs `QuatComponent` role; `row_data` expands to a 10-word stride carrying full `u32` UTF-8 `name_match` byte offsets `(start_u32, end_u32)` without `u16` truncation; `hover_target` adds kind `10 = MarkerEdge` (with `is_end` word), `11 = RazorCut`, and `12 = ClipWarpKey`; `drag_feedback_data` preserves all ticks as full 64-bit dual words alongside `RipplePreviewMode` wiring.
- **`serde`-free low-frequency panel bridge**: `dopesheet-wasm --no-default-features` remains strictly `serde`-free. Low-frequency Studio panel payloads (Outliner, Inspector, Context Menu, History, Toolbar, Breadcrumbs) emit escaped JSON encoding every 64-bit ID and tick as a decimal string (never lossy IEEE-754 JS `Number`). Every panel mutation (`jump_history`, `commit_rename`, `finish_reparent_drop`, `apply_inspector_compound`, `execute_context_action`) validates its `DocumentStamp` or `HistoryJumpStamp` token before mutating, and `resize` preserves the active `YAxisMode`.

### Incremental WASM transfer (Schema 6, `0..=90`, 91 Buffers) & C99 FFI hardening (`v0.8.0`)

`SCHEMA_VERSION = 6` (`BUFFER_COUNT = 91`, exact IDs `0..=90`) extends Schema 5 with three ruler-layer buffers (`88 = secondary_ruler_ticks`, `89 = secondary_ruler_data`, `90 = secondary_ruler_labels`), `row_pinned` in `row_data` word `4` bit `11` (`1 << 11`), `pinned_rows_height_px` on `SnapshotStats`, `WorkRangeEdge` (`13`) / `WorkRangeBody` (`14`) hover codes, `WorkRange` (`14`) / `TimeExtend` (`15`) drag feedback codes, and `WasmStudio::clear_hover` isolating canvas hover clearing from active panel edits. In `dopesheet-ffi`, `DS_ABI_VERSION` remains `1`, `DsTrackKind` is pinned to `#[repr(i32)]`, and `ds_curve_batch_compile` uses fallible `try_reserve_exact` returning `DS_STATUS_CAPACITY_EXCEEDED` on oversized output buffers instead of aborting the host process.

## Consequences

- The C ABI can evolve through explicit versioning without exposing Rust layouts or the allocator to hosts.
- The scalar batch owns scratch sized at compilation. Browser projection adds a copy at the snapshot boundary. Host-owned outputs have independent lifetimes and can be reused to amortize allocations.
- The C99 smoke test compiles against the public header and runs against the built shared library. It exercises archive validation, in-place and disjoint buffers, overlap rejection, and staleness after a committed edit.
