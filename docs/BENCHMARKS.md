# Dopesheet benchmark and verification report

Criterion lists **184 unique benchmarks across 8 suites** in `dopesheet-bench`, paired with **30 Release `0 B` / bounded-memory allocation gates** (`incremental::`) and **5 ignored release soaks**. The v0.7.0 table below records the expanded release allocation gates; the v0.4.0 and v0.1.0 tables preserve historical timings and verification results.

## v0.7.0 Release `0 B` Allocation Gates (`incremental::`)

Measured via `cargo test --release -p dopesheet-bench --lib incremental:: -- --nocapture --test-threads=1` (`allocation-counter`, 30/30 passed):

| Gate | Workload | Measured Rust Heap |
|---|---|---:|
| `v08_color_rgba_strip_and_channel_drag_zero_alloc` | Warmed `ColorRgba` gradient ramp strip + live single-channel drag update | `0 B` |
| `v08_discrete_bands_and_text_pool_zero_alloc` | Warmed `DiscreteTrack` (`Bool` / `Enum` + `PayloadMetaTable`) state bands + sticky `SnapshotTextPool` labels | `0 B` |
| `v08_quat_graph_modes_and_discontinuity_zero_alloc` | Warmed `QuatTrack` Graph Editor (`ComponentsXyzw` + `±q` badges & `AngularVelocityDeg`) | `0 B` |
| `v08_ghost_curve_bank_toggle_zero_alloc` | Warmed `GhostCurveBank` overlay toggle (`Overlay`-only, zero `static_content`/`storage` bumps) | `0 B` |
| `v08_razor_hover_preview_zero_alloc` | Warmed `Razor` hover preview projection (`interaction`-only damage, zero `static_content`/`storage` bumps) | `0 B` |
| `v08_curve_isolation_toggle_styles_only_zero_alloc` | Warmed `CurveIsolationMode::Off <-> DimUnpinned` toggle (`Styles`-only, zero curve re-tessellation) | `0 B` |
| `v08_key_metadata_no_envelope_invalidation_zero_alloc` | Warmed `TrackChangeMask::KEY_METADATA` in-place `KeyframeType` update (zero `CurveEnvelopeTree` invalidation / curve re-tessellation) | `0 B` |
| `v08_curve_sculpt_local_auto_push_pull_budget` | 100k-key `CurveSculpt` (`LocalAuto` `PushPull`) live lease update & sparse commit | `0 B` live / `5,772 B` commit (`< 64 KiB`) |
| `v08_slip_and_slide_live_reflow_zero_alloc` | Warmed `Slip` & `Slide` `LiveReflow` preview updates | `0 B` |
| `v08_sample_motion_path_2d_zero_alloc` | Warmed `sample_motion_path_2d` buffer-reusing 128-sample trajectory evaluation | `0 B` |
| Existing 20 gates (`local_drag_budget`, `hover_10k_curves_isolated`, `m4_envelope_100k_zero_alloc`, `external_undo_incremental_budget`, `live_drag_overlay_100k_zero_alloc`, etc.) | All existing `0 B` hot paths & `< 64 KiB` sparse commit / external Undo budgets | `0 B` / `5,684–15,323 B` (`< 64 KiB`) |

## Reproducing Benchmarks & Stress Soaks

```sh
# Enumerate cases, then run all eight suites
cargo bench -p dopesheet-bench --all-features -- --list
cargo bench -p dopesheet-bench

# Reproduce the v0.4.0 timings and allocation checks
cargo bench -p dopesheet-bench --all-features --bench incremental -- --warm-up-time 1 --measurement-time 2 --sample-size 30 --noplot
cargo test --release -p dopesheet-bench --lib incremental:: -- --nocapture --test-threads=1

# Sample the runtime suite
cargo bench -p dopesheet-bench --bench eval_runtime -- --warm-up-time 1 --measurement-time 2 --sample-size 30

# Verify centralized 0 B steady-state allocation gates & default stress tests
cargo nextest run -p dopesheet-bench -p dopesheet-ffi

# Run the five ignored release soaks one at a time, with telemetry
cargo nextest run --release -p dopesheet-bench -p dopesheet-ffi --all-features --run-ignored only --test-threads 1 --success-output immediate
```

### Counting cases

The listing produced 179 lines ending in `: benchmark` and 179 distinct names. In PowerShell, count only those lines so setup diagnostics and test listings cannot affect the result.

```powershell
$cases = @(cargo bench -p dopesheet-bench --all-features -- --list | Where-Object { $_ -match ': benchmark$' })
$cases.Count
($cases | Sort-Object -Unique).Count
```

## v0.4.0 measurements · 2026-12-20

Measured on Windows x86-64 with Rust 1.100.0 and Criterion 0.8.2 in the optimized bench profile. Each case used 1 s warmup, 2 s measurement and 30 samples. Times are Criterion point estimates with 95% confidence intervals. Rust heap bytes come from separate release tests using `allocation-counter`. A dash indicates that the new tests did not measure that entire operation.

| Criterion case | Estimate | 95% interval | Heap |
|---|---:|---:|---:|
| `edit/local_100k/live` | 22.58 ns | 22.31–22.79 ns | 0 B |
| `edit/local_100k/commit_record` | 689.88 ns | 680.86–702.02 ns | 5,012 B |
| `view/grouped_16384/rebuild` | 128.39 µs | 125.37–131.88 µs | 0 B |
| `view/grouped_16384/window` | 11.36 ns | 10.29–12.35 ns | 0 B |
| `view/incremental/hover` | 200.00 ns | 199.07–201.26 ns | 0 B |
| `view/incremental/marquee` | 135.50 ns | 134.95–136.11 ns | 0 B |
| `view/incremental/scroll_y` | 198.39 ns | 197.50–199.51 ns | 0 B |
| `view/incremental/committed_peer` | 107.15 ns | 106.66–107.70 ns | 0 B |
| `view/incremental/wasm_update_snapshot` | 339.79 ns | 313.45–366.69 ns | 0 B |
| `playback/4096/legacy_batch` | 21.34 µs | 21.22–21.47 µs | — |
| `playback/4096/prepared_plan` | 22.02 µs | 21.57–22.60 µs | 0 B |
| `playback/4096/shared_plan_2_readers` | 34.19 µs | 33.24–35.61 µs | — |
| `subsequence/prepared/curves` | 151.93 ns | 151.16–152.56 ns | 0 B |
| `subsequence/prepared/events` | 2.608 µs | 2.602–2.615 µs | 0 B |

### What each measurement includes

- **Single-key edit.** A local lease moves the middle key of a 100,000-key curve by one tick in alternating directions, with default `LocalEditIntent` and no collision. Live times `update_local_lease`. Commit times `prepare_lease`, `publish_prepared` and `HistoryStack::record` into an empty stack. The allocation gate requires less than 64 KiB for that sequence.
- **Grouped rows.** Each of 8,192 parent groups has one child. Rebuild runs `FilterWorkspace::rebuild` with the default filter and an existing `TopologyIndex`. The window case queries 40 visible rows through `ExpandedRowIndex` at changing offsets with 20 px rows and an 800 px pane.
- **Incremental projection.** A 400 × 280 split view contains one two-key curve. The four `update_view_snapshot` cases check hover styles and overlay, marquee overlay, 7 px vertical scrolling, and committed identity refresh during another session's preview. The last case updates zero layers. The WASM case runs `WasmStudio::update_snapshot` natively on the 100k-key demo after a 1/60 s playback step. Only the playhead layer changes. Browser execution and JS transfer are outside this measurement.
- **Timing boundaries.** Commit and incremental snapshot cases use per-operation `Instant` timing inside Criterion. Lease acquisition, trigger dispatch and teardown occur outside the measured interval. Timer overhead is included.
- **Prepared playback.** Each reader samples 4,096 distinct eight-key curves. The two-reader figure covers two complete evaluations and Rayon dispatch on a two-thread pool. The allocation test measures each reader inside its thread and checks bitwise parity against `CompiledCurveBatch`. The nested plan traverses two clip levels to one 128-key curve or eight event hits using a warmed `SubSequenceWorkspace`.

### Release soaks

All five release soaks passed. The parser corpus rejected 5,000 `.dsbin`, 2,500 glTF and 2,500 OTIO inputs with zero panics. Binary cases cover v1 compatibility and v2 section headers, manifests, payload counts, oversized lengths and empty-section floods. Structural mutations carry a fresh CRC. Each `.dsbin` rejection checks the measured peak against 128 KiB. The million-key pipeline retained bitwise parity and allocated 0 B for warmed snapshots. The 65,536-track recompile, 10,000-step history and eight-thread FFI workloads also passed their parity checks.

## Historical reference baseline (`v0.1.0`)

Measured under `--profile bench` (`opt-level = 3`, 1 s warmup / 1–2 s measurement per case) on a desktop hybrid x86_64 Windows workstation. P-core isolated medians are noted in parentheses where hybrid scheduling introduces variance.

### 1. Time, Musical Maps & Adaptive Ruler (`time_and_ruler`)

| Benchmark | Median | Throughput |
|---|---:|---:|
| `time/arithmetic/tick_real_ratio_wide_span` | `4.97 ns` | — |
| `time/arithmetic/frame_smpte_2997df_roundtrip` | `41.88 ns` | — |
| `time/tempo_map/constant_beat_tick_roundtrip/10` | `28.03 ns` | — |
| `time/tempo_map/linear_ramp_beat_tick_roundtrip/10` | `40.46 ns` | — |
| `time/tempo_map/constant_beat_tick_roundtrip/100` | `35.27 ns` | — |
| `time/tempo_map/linear_ramp_beat_tick_roundtrip/100` | `46.79 ns` | — |
| `time/tempo_map/constant_beat_tick_roundtrip/1000` | `52.75 ns` | — |
| `time/tempo_map/linear_ramp_beat_tick_roundtrip/1000` | `68.37 ns` | — |
| `time/tempo_map/linear_ramp_snap_16th/1000` | `71.66 ns` | — |
| `time/time_sig_map/beat_bar_roundtrip/8` | `53.49 ns` | — |
| `time/time_sig_map/beat_bar_roundtrip/64` | `61.81 ns` | — |
| `time/time_sig_map/beat_bar_roundtrip/512` | `75.46 ns` | — |
| `time/ruler_solver_1440px/seconds` | `6.05 µs` | `16.71 Melem/s` |
| `time/ruler_solver_1440px/frames` | `9.60 µs` | `15.62 Melem/s` |
| `time/ruler_solver_1440px/smpte_2997df` | `7.37 µs` | `20.35 Melem/s` |
| `time/ruler_solver_1440px/musical_variable_ramp` | `13.41 µs` | `8.58 Melem/s` |

### 2. Curve Math, Tangent Solvers & Rotation Manifolds (`curve_math`)

| Benchmark | Median | Throughput / Notes |
|---|---:|---:|
| `curve/eval_span_at_real/linear` | `3.94 ns` | — |
| `curve/eval_span_at_real/linear_extreme_i64_span` | `8.53 ns` | — |
| `curve/eval_span_at_real/cubic_standard_third` | `6.91 ns` | Division-free 1/3 fast path |
| `curve/eval_span_at_real/cubic_asymmetric_rtsafe` | `63.5–84.7 ns` | `1e-12` IVT-certified Newton-Bisection |
| `curve/eval_span_at_real/cubic_triple_root_crossed` | `60.73 ns` | — |
| `curve/eval_span_at_real/easing_bounce_out` | `6.19 ns` | — |
| `curve/eval_span_at_real/easing_elastic_inout` | `14.10 ns` | — |
| `curve/recalc_tangents/auto_clamped_local/100` | `861.9 ns` | `116.0 Melem/s` |
| `curve/recalc_tangents/auto_smooth_c2_open/100` | `2.37 µs` | `42.2 Melem/s` |
| `curve/recalc_tangents/auto_clamped_local/1000` | `8.29 µs` | `120.7 Melem/s` |
| `curve/recalc_tangents/auto_smooth_c2_open/1000` | `35.16 µs` | `28.4 Melem/s` |
| `curve/recalc_tangents/auto_clamped_local/10000` | `86.73 µs` | `115.3 Melem/s` (`75.6 µs` / `132 Melem/s` P-core) |
| `curve/recalc_tangents/auto_smooth_c2_open/10000` | `292.8 µs` | `34.2 Melem/s` (`180 µs` / `55.4 Melem/s` P-core) |
| `curve/recalc_tangents/auto_clamped_local/100000` | `1.51 ms` | `66.0 Melem/s` (`758 µs` / `131.9 Melem/s` P-core) |
| `curve/recalc_tangents/auto_smooth_c2_open/100000` | `5.26 ms` | `19.0 Melem/s` (`2.11 ms` / `47.4 Melem/s` P-core) |
| `curve/subdivision_and_bounds/insert_breakdown_crossed_cubic` | `70.97 ns` | — |
| `curve/subdivision_and_bounds/span_value_bounds_cubic` | `0.37 ns` | Convex-hull fast path (`34.7 ns` overshoot fallback) |
| `curve/subdivision_and_bounds/cubic_inflections_and_split` | `29.17 ns` | — |
| `curve/rotation_manifolds/quat_slerp` | `20.83 ns` | — |
| `curve/rotation_manifolds/quat_squad_edge` | `225.04 ns` | — |
| `curve/rotation_manifolds/euler_quat_roundtrip_zyx` | `33.68 ns` | Closed-form 6-order fixed-axis |
| `curve/rotation_manifolds/euler_unroll_1000_keys` | `1.93 µs` | `519.1 Melem/s` |

### 3. Runtime Evaluation, `CurveBatchPlan` & `CompiledCurveBatch` (`eval_runtime`)

| Benchmark | Median | Throughput / Notes |
|---|---:|---:|
| `eval/single_curve/sequential_with_cursor/100` | `12.80 ns` | (vs `21.89 ns` stateless) |
| `eval/single_curve/sequential_with_cursor/10000` | `13.44 ns` | (vs `31.89 ns` stateless) |
| `eval/single_curve/sequential_with_cursor/100000` | `21.86 ns` | (vs `42.34 ns` stateless) |
| `eval/single_curve/ping_pong_extrapolated_cursor` | `29.27 ns` | — |
| `eval/batch_curves/sorted_single_writer/1024` | `12.69 µs` | `80.68 Melem/s` |
| `eval/batch_curves/compiled_shared_64_tracks/1024` | `784.3 ns` | **`1.31 Gelem/s`** (`0 B` alloc) |
| `eval/batch_curves/compiled_unique_1to1/1024` | `6.45 µs` | **`158.8 Melem/s`** (`6.3 ns/ch`, 1,024 distinct tracks) |
| `eval/batch_curves/unsorted_multi_writer_unplanned/1024` | `24.74 µs` | `82.77 Melem/s` |
| `eval/batch_curves/unsorted_multi_writer_with_plan/1024` | `27.12 µs` | `75.51 Melem/s` |
| `eval/batch_curves/compiled_unsorted_multi_writer/1024` | `1.64 µs` | **`1.25 Gelem/s`** (2,048 reqs, `0 B` alloc) |
| `eval/batch_curves/compiled_warm_recompile/1024` | `6.52 µs` | `314.3 Melem/s` (`0 B` warm recompile) |
| `eval/batch_curves/sorted_single_writer/4096` | `49.51 µs` | `82.74 Melem/s` |
| `eval/batch_curves/compiled_shared_64_tracks/4096` | `2.01 µs` | **`2.04 Gelem/s`** (`0 B` alloc) |
| `eval/batch_curves/compiled_unique_1to1/4096` | `29.90 µs` | **`137.0 Melem/s`** (`7.3 ns/ch`, 4,096 distinct tracks) |
| `eval/batch_curves/unsorted_multi_writer_unplanned/4096` | `103.64 µs` | `79.04 Melem/s` |
| `eval/batch_curves/unsorted_multi_writer_with_plan/4096` | `123.97 µs` | `66.08 Melem/s` |
| `eval/batch_curves/compiled_unsorted_multi_writer/4096` | `15.09 µs` | `542.7 Melem/s` (8,192 reqs, `0 B` alloc) |
| `eval/batch_curves/sorted_single_writer/16384` | `191.51 µs` | `85.55 Melem/s` |
| `eval/batch_curves/compiled_shared_64_tracks/16384` | `6.99 µs` | **`2.34 Gelem/s`** (`0.43 ns/ch`, `0 B` alloc) |
| `eval/batch_curves/compiled_unique_1to1/16384` | `161.10 µs` | **`101.7 Melem/s`** (`9.8 ns/ch`, 16,384 distinct tracks) |
| `eval/batch_curves/unsorted_multi_writer_unplanned/16384` | `453.84 µs` | `72.20 Melem/s` |
| `eval/batch_curves/unsorted_multi_writer_with_plan/16384` | `640.09 µs` | `51.19 Melem/s` |
| `eval/batch_curves/plan_build_warm_capacity/16384` | `51.60 µs` | `635.1 Melem/s` |
| `eval/batch_curves/compiled_unsorted_multi_writer/16384` | `17.73 µs` | **`1.85 Gelem/s`** (32,768 reqs, `0 B` alloc) |
| `eval/batch_curves/compiled_warm_recompile/16384` | `198.27 µs` | `165.3 Melem/s` (`0 B` warm recompile) |
| `eval/sample_clips/crossfade_and_curve_warp/100` | `63.90 ns` | — |
| `eval/sample_clips/crossfade_and_curve_warp/1000` | `76.06 ns` | — |
| `eval/events/point_markers_full_advance_fwd/100` | `340.1 ns` | `294.1 Melem/s` |
| `eval/events/point_markers_full_advance_fwd/1000` | `3.40 µs` | `294.1 Melem/s` |
| `eval/events/point_markers_full_advance_fwd/10000` | `33.71 µs` | `296.7 Melem/s` |
| `eval/events/point_markers_full_advance_rev/10000` | `45.51 µs` | `219.7 Melem/s` |
| `eval/events/discrete_and_markers_5_laps` | `385.44 µs` | `12.97 Melem/s` |
| `eval/events/warped_clip_turning_point_200_markers` | `80.98 µs` | `123.5 Melem/s` (`47.9 µs` P-core) |
| `eval/rotation/quat_squad_1000_keys_cursor` | `156.95 ns` | — |
| `eval/rotation/euler_group_to_quat_1000_keys_cursor` | `41.38 ns` | — |

### 4. NLE Solvers, Atomic History & Persistence (`nle_and_storage`)

| Benchmark | Median | Throughput / Notes |
|---|---:|---:|
| `nle/solvers/trim_feasibility_and_plan_curve_warp` | `139.4 µs` | (`97.4 µs` P-core, $O(\log N + k)$ neighborhood sweep) |
| `nle/solvers/roll_feasibility_and_plan_crossfade` | `260.1 µs` | (`109.7 µs` P-core) |
| `nle/solvers/plan_split_preserving_smoothstep` | `68.37 µs` | — |
| `nle/solvers/ripple_feasibility_autosplit/20` | `10.45 µs` | `3.83 Melem/s` |
| `nle/solvers/ripple_plan_autosplit/20` | `10.35 µs` | `3.86 Melem/s` |
| `nle/solvers/ripple_feasibility_autosplit/100` | `36.85 µs` | `5.43 Melem/s` |
| `nle/solvers/ripple_plan_autosplit/100` | `36.37 µs` | `5.50 Melem/s` |
| `nle/solvers/ripple_feasibility_autosplit/500` | `191.5 µs` | `5.22 Melem/s` (1,000 clips, $O(N \log N)$ depth-band) |
| `nle/solvers/ripple_plan_autosplit/500` | `268.0 µs` | `3.73 Melem/s` |
| `transaction/apply_undo_redo/single_key_apply_undo_redo_on_1k_curve` | `9.54 µs` | — |
| `transaction/apply_undo_redo/single_key_apply_undo_redo_on_100k_studio_doc` | `2.23 µs` | `O(dirty)` lazy CoW staging |
| `transaction/apply_undo_redo/nle_ripple_commit_undo_redo_200_clips` | `84.62 µs` | — |
| `storage/serde_and_otio/serde_json_serialize/1000` | `402.4 µs` | `530.5 MiB/s` |
| `storage/serde_and_otio/serde_json_validated_deserialize/1000` | `704.6 µs` | `302.9 MiB/s` |
| `storage/serde_and_otio/serde_json_serialize/10000` | `7.16 ms` | `297.6 MiB/s` |
| `storage/serde_and_otio/serde_json_validated_deserialize/10000` | `3.89 ms` | `547.2 MiB/s` |
| `storage/serde_and_otio/otio_export_json/50` | `211.3 µs` | `236.7 Kelem/s` |
| `storage/serde_and_otio/otio_import_json/50` | `1.58 ms` | `31.6 Kelem/s` |
| `storage/serde_and_otio/otio_export_json/250` | `997.4 µs` | `250.7 Kelem/s` (zero-DOM typed serialization) |
| `storage/serde_and_otio/otio_import_json/250` | `6.20 ms` | `40.4 Kelem/s` |

### 5. View Snapshot, M4 Envelopes & Live Interaction (`view_and_interaction`)

| Benchmark | Median | Notes |
|---|---:|---|
| `view/m4_envelope_pyramid/cold_build_full_range/10000` | `30.68 µs` | `326.0 Melem/s` |
| `view/m4_envelope_pyramid/warm_cached_10pct_window/10000` | `4.63 µs` | `2.16 Gelem/s` |
| `view/m4_envelope_pyramid/cold_build_full_range/100000` | `593.8 µs` | `168.4 Melem/s` |
| `view/m4_envelope_pyramid/warm_cached_10pct_window/100000` | `7.61 µs` | `13.14 Gelem/s` |
| `view/build_view_snapshot/studio_100k_split_10s_m4_pan` | `3.63 ms` | `1.34 ms` P-core (`644 µs` in live 1440×900 WGPU studio), `0 B` alloc |
| `view/build_view_snapshot/studio_100k_split_1s_m4_zoom` | `599.6 µs` | `545 µs` P-core, `0 B` alloc |
| `view/build_view_snapshot/studio_100k_split_100ms_bezier_zoom` | `144.6 µs` | Direct finite-`f64` clipped cubic Beziers, `0 B` alloc |
| `view/build_view_snapshot/graph_ping_pong_extrapolated_3_cycles` | `13.11 µs` | `0 B` cyclic extrapolation projection |
| `interaction/live_and_hit_test/live_curve_drag_plus_10k_split_snapshot` | `674.3 µs` | `0 B` steady-state preview projection |
| `interaction/live_and_hit_test/hit_test_split_view_10k_mocap` | `2.33 µs` | Read-only 4-ary M4 envelope query |
| `interaction/live_and_hit_test/workspace_live_reflow_100_clips_move_plus_snapshot` | `13.50 µs` | (`7.70 µs` P-core), `0 B` steady-state `LiveReflow` |

### 6. Curve Processing, Modifiers, Composition, `.dsbin`, Parallel Shards & Interop (`composition_and_parallel`, `interop_and_abi`)

| Benchmark | Median | Throughput / Notes |
|---|---:|---|
| `curve_process/simplify_bezier_standard_third_100k` | `60.23 ms` | `1.66 Melem/s` (closed-form 2×2 Bezier fit + recursive error split) |
| `curve_process/simplify_bezier_free_weighted_100k` | `4.42 s` | `22.6 Kelem/s` (2D weighted cubic fit + RTSAFE verification) |
| `curve_process/bake_curve_100k_60fps` | `331.7 µs` | `18.10 Melem/s` (6,000 baked samples across 100k-key curve) |
| `curve_process/resample_curve_10k_to_24fps` | `13.13 µs` | `18.35 Melem/s` |
| `curve_process/smooth_curve_c2_chain_10k` | `3.64 ms` | `2.75 Melem/s` (full C² chain tangent solve) |
| `curve_process/clean_redundant_keys_100k` | `3.83 ms` | `26.12 Melem/s` |
| `curve_process/soft_selection_live_drag_10k_keys` | `1.00 ms` | `9.98 Melem/s` (`0 B` steady-state `PreviewWorkspace` drag) |
| `curve_process/bulk_ops_mirror_quantize_breakdown_10k` | `2.07 ms` | `4.82 Melem/s` |
| `modifiers_and_envelopes/eval_curve_with_modifier_stack_10k` | `2.44 ms` | `4.10 Melem/s` (`Wave` + `Noise` + `Stepped` + `Limits`) |
| `modifiers_and_envelopes/m4_envelope_cold_build_with_modifiers_100k` | `513.1 µs` | **`194.9 Melem/s`** (conservative analytic modifier bounds) |
| `modifiers_and_envelopes/build_view_snapshot_with_modifiers_100k` | `578.3 µs` | **`172.9 Melem/s`** (`0 B` steady-state) |
| `layers_loops_subseq/compiled_layer_curve_batch_4096_animated_weights` | `29.84 µs` | **`137.3 Melem/s`** (`0 B` steady-state) |
| `layers_loops_subseq/compiled_curve_batch_evaluate_view_live_preview_4096` | `9.07 µs` | **`451.4 Melem/s`** (`ReadView::Preview`, `0 B` steady-state) |
| `layers_loops_subseq/sample_clips_pingpong_loop_1000` | `177.4 µs` | `5.64 Melem/s` (`ClipLoopMode::PingPong` + `ClipTimeWarp`, `0 B`) |
| `layers_loops_subseq/sample_events_unfolded_pingpong_loop_50_cycles` | `192.2 µs` | `260.2 Kelem/s` (unfolded loop + warp turning-point events, `0 B`) |
| `layers_loops_subseq/subsequence_resolver_4_level_nested_crossfade_and_events` | `9.10 µs` | `109.9 Kelem/s` (4-level rational timebase + crossfade + events) |
| `eval_rotation/compiled_quat_batch/squad_1024` | `72.83 µs` | **`14.06 Melem/s`** (`2.28×` faster vs `166.05 µs` uncompiled cursors, `0 B`) |
| `eval_rotation/compiled_quat_batch/cubic_hermite_1024` | `10.10 µs` | **`101.4 Melem/s`** (`2.29×` faster vs `23.16 µs` uncompiled cursors, `0 B`) |
| `eval_group/compiled_1024_euler_independent_3072_axes` | `32.59 µs` | `31.42 Melem/s` (`31.8 ns/group`, `0 B` alloc) |
| `eval_group/compiled_1024_euler_shared_64_axes` | `11.26 µs` | **`90.95 Melem/s`** (`2.89×` faster via shared-axis dedup, `0 B`) |
| `binary_dsbin/dsbin_encode_reuse/10000` | `976.4 µs` | `566.8 MiB/s` (`580 KB` vs `2.28 MB` JSON — **`3.93×` smaller**, **`2.48×` faster**) |
| `binary_dsbin/dsbin_decode_validated/10000` | `1.08 ms` | `511.3 MiB/s` (**`2.46×` faster** vs `2.66 ms` validated `serde_json` decode) |
| `binary_dsbin/dsbin_encode_reuse/100000` | `10.66 ms` | `518.7 MiB/s` (`5.80 MB` vs `23.51 MB` JSON — **`4.05×` smaller**, **`2.18×` faster**) |
| `binary_dsbin/dsbin_decode_validated/100000` | `12.14 ms` | `455.6 MiB/s` (**`2.34×` faster** vs `28.38 ms` validated `serde_json` decode) |
| `parallel_sharded/serial_compiled_65536_distinct` | `5.86 ms` | `11.19 Melem/s` (single-threaded `CompiledCurveBatch`, 65,536 distinct tracks) |
| `parallel_sharded/sharded_65536_distinct/4` | `1.92 ms` | `34.10 Melem/s` (**`3.05×` speedup**, `0 B` on warmed pool) |
| `parallel_sharded/sharded_65536_distinct/8` | `1.58 ms` | `41.45 Melem/s` (**`3.70×` speedup**, `0 B` on warmed pool) |
| `parallel_sharded/sharded_65536_distinct/16` | `1.05 ms` | **`62.15 Melem/s`** (**`5.55×` speedup**, `0 B` on warmed pool) |
| `parallel_sharded/serial_compiled_quat_16384_distinct` | `1.12 ms` | `14.58 Melem/s` (single-threaded `CompiledQuatBatch` Squad, 16,384 tracks) |
| `parallel_sharded/sharded_quat_16384_distinct/4` | `666.5 µs` | `24.58 Melem/s` (**`1.69×` speedup**, `0 B` on warmed pool) |
| `parallel_sharded/sharded_quat_16384_distinct/8` | `406.1 µs` | `40.34 Melem/s` (**`2.77×` speedup**, `0 B` on warmed pool) |
| `parallel_sharded/sharded_quat_16384_distinct/16` | `274.6 µs` | **`59.67 Melem/s`** (**`4.09×` speedup**, `0 B` on warmed pool) |
| `interop_gltf/gltf_export_64_joints_cubicspline` | `3.92 ms` | `5.87 Melem/s` (64 joints × TRS × 120 `CUBICSPLINE` keys) |
| `interop_gltf/gltf_import_64_joints_cubicspline` | `11.35 ms` | `2.03 Melem/s` (full glTF 2.0 base64 + accessor + `CubicHermite` import) |
| `interop_otio/otio_bundle_export_nested` | `28.63 µs` | `594.7 MiB/s` (3-level nested `Stack.1` + `LinearTimeWarp.1` + `FreezeFrame.1`) |
| `interop_otio/otio_bundle_import_nested` | `133.4 µs` | `29.0 MiB/s` |
| `multiview_and_filter/multiview_2pane_filtered_snapshot_100k` | `3.01 ms` | `664.4 snaps/s` (2 linked panes + active `TrackFilter`, `0 B` steady-state) |
| `wasm_bridge/wasm_studio_100k_rebuild_snapshot_native` | `1.72 ms` | 100k-key `WasmStudio` snapshot rebuild + typed-array pack (`0 B` steady-state) |

## Historical stress soaks, ASan fuzzing and Miri (`v0.1.0`)

### Heavy Release Soak Telemetry (`--release -- --ignored --nocapture --test-threads=1`)

| Soak Test | Scale | Measured Result |
|---|---|---|
| `soak_1m_keys_end_to_end_pipeline` | **1,000,000 keys** single curve | Insert `80.7 ms`, `recalc_tangents` `41.3 ms`, M4 cold build **`6.65 ms`**, 50k evals `23.6 ms` (`2.12 M/s`), snapshot **`0 B` alloc**, 58 MB `.dsbin` encode `140.8 ms` / decode `150.6 ms`, `bit_exact` |
| `soak_65k_tracks_sharded_and_hot_recompile` | **65,536 distinct tracks**, 200 frames, 20 hot recompiles | Verified across `1/4/8/16` shards (`161 -> 216 fps` with serial parity verification), `bit_exact` |
| `soak_10k_step_randomized_state_machine` | **10,000 mixed steps**, 500 live lease invalidations, 20 `.dsbin` + JSON checkpoints | **`57.98 ms`** (`172,479 steps/s`), `final_head = 14456`, `bit_exact` |
| `soak_10k_adversarial_parser_bombs` | **5,000 `.dsbin` + 2,500 glTF + 2,500 OTIO** malformed/bomb inputs | `326.6 ms` (`30,617 cases/s`), **`0` panics**, 100% cleanly rejected under tight limits |
| `soak_ffi_8_threads_50k_evals_and_overhead_report` | **8 threads × 50,000 frames** (400k evals) + 5k `.dsbin` cycles + 16,384-ch overhead | `322.6 ms` (**`1.24 M frames/s`**, `bit_exact`), `.dsbin` `53,292 cycles/s`, C99 FFI vs pure Rust **`181.8 µs` vs `162.3 µs` (`1.12×`)** |

### Coverage-Guided ASan `cargo-fuzz` Runs (`fuzz/`, `x86_64-unknown-linux-gnu`)

| Fuzz Target | ASan Executions | Coverage (`cov` / `ft`) | Exec/s | Crashes / Violations |
|---|---:|---:|---:|---:|
| `dsbin_decode` (raw framing + CRC-32 framed inner decoder) | **2,587,027** | `2,204` / `4,031` | `30.5k–85.4k` | **0** |
| `gltf_import` (JSON + base64 + sparse/strided + round-trip) | **820,302** | `1,567` / `3,774` | `39.1k` | **0** |
| `otio_import` (`import_otio_json` + `import_otio_bundle`) | **750,618** | `1,037` / `3,308` | `35.7k` | **0** |
| `curve_simplify` (monotonicity + pin survival + `max_error` oracle) | **330,556** | `694` / `2,839` | `15.7k` | **0** |
| `nle_ops` (`Trim`/`Slip`/`Roll`/`Slide`/`Split`/`Ripple` + Undo/Redo) | **180,583** | `3,218` / `14,951` | `6.9k` | **0** |

### Miri Verification (`dopesheet-ffi`, `-Zmiri-strict-provenance -Zmiri-tree-borrows`)

All **7/7** `dopesheet-ffi` unit and multithreaded shared-`DsDoc*` / in-place aliasing / partial-overlap / `.dsbin` lifecycle stress tests pass under Miri Strict Provenance + Tree Borrows + Leak Detection with **0 UB, 0 data races, and 0 memory leaks**.
