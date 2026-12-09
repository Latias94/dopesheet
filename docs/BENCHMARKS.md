# Dopesheet Benchmark Suite (`dopesheet-bench`)

`crates/dopesheet-bench` is a non-published workspace crate housing 5 Criterion benchmark suites (104 measured cases) plus an automated `allocation-counter` steady-state `0 B` regression test (`all_hot_path_benchmarks_allocate_zero_bytes_in_steady_state`).

## Reproducing Benchmarks

```sh
# Run all 5 Criterion suites
cargo bench -p dopesheet-bench

# Run a single suite with quick sampling
cargo bench -p dopesheet-bench --bench eval_runtime -- --warm-up-time 1 --measurement-time 2 --sample-size 30

# Verify all steady-state hot-path benchmark fixtures allocate 0 B
cargo nextest run -p dopesheet-bench
```

## Reference Baseline (`v0.1.0`)

Measured single-threaded under `--profile bench` (`opt-level = 3`, `rustc 1.100`, 30 samples, 1 s warmup / 2 s measurement per case) on a desktop x86_64 Windows workstation. Numbers are reference medians for complexity and regression tracking.

### 1. Time, Musical Maps & Adaptive Ruler (`time_and_ruler`)

| Benchmark | Median | Throughput |
|---|---:|---:|
| `time/arithmetic/tick_real_ratio_wide_span` | `8.92 ns` | — |
| `time/arithmetic/frame_smpte_2997df_roundtrip` | `139.27 ns` | — |
| `time/tempo_map/constant_beat_tick_roundtrip/10` | `104.16 ns` | — |
| `time/tempo_map/linear_ramp_beat_tick_roundtrip/10` | `153.46 ns` | — |
| `time/tempo_map/constant_beat_tick_roundtrip/100` | `104.04 ns` | — |
| `time/tempo_map/linear_ramp_beat_tick_roundtrip/100` | `141.50 ns` | — |
| `time/tempo_map/constant_beat_tick_roundtrip/1000` | `139.17 ns` | — |
| `time/tempo_map/linear_ramp_beat_tick_roundtrip/1000` | `184.00 ns` | — |
| `time/tempo_map/linear_ramp_snap_16th/1000` | `103.16 ns` | — |
| `time/time_sig_map/beat_bar_roundtrip/8` | `262.20 ns` | — |
| `time/time_sig_map/beat_bar_roundtrip/64` | `358.31 ns` | — |
| `time/time_sig_map/beat_bar_roundtrip/512` | `468.67 ns` | — |
| `time/ruler_solver_1440px/seconds` | `3.60 µs` | `28.04 Melem/s` |
| `time/ruler_solver_1440px/frames` | `4.96 µs` | `30.22 Melem/s` |
| `time/ruler_solver_1440px/smpte_2997df` | `5.11 µs` | `29.38 Melem/s` |
| `time/ruler_solver_1440px/musical_variable_ramp` | `28.02 µs` | `4.10 Melem/s` |

### 2. Curve Math, Tangent Solvers & Rotation Manifolds (`curve_math`)

| Benchmark | Median | Throughput |
|---|---:|---:|
| `curve/eval_span_at_real/linear` | `10.92 ns` | — |
| `curve/eval_span_at_real/linear_extreme_i64_span` | `10.91 ns` | — |
| `curve/eval_span_at_real/cubic_standard_third` | `25.57 ns` | — |
| `curve/eval_span_at_real/cubic_asymmetric_rtsafe` | `120.26 ns` | — |
| `curve/eval_span_at_real/cubic_triple_root_crossed` | `117.83 ns` | — |
| `curve/eval_span_at_real/easing_bounce_out` | `17.15 ns` | — |
| `curve/eval_span_at_real/easing_elastic_inout` | `27.64 ns` | — |
| `curve/recalc_tangents/auto_clamped_local/100` | `1.13 µs` | `88.58 Melem/s` |
| `curve/recalc_tangents/auto_smooth_c2_open/100` | `4.00 µs` | `25.00 Melem/s` |
| `curve/recalc_tangents/auto_clamped_local/1000` | `13.55 µs` | `73.82 Melem/s` |
| `curve/recalc_tangents/auto_smooth_c2_open/1000` | `33.26 µs` | `30.07 Melem/s` |
| `curve/recalc_tangents/auto_clamped_local/10000` | `373.31 µs` | `26.79 Melem/s` |
| `curve/recalc_tangents/auto_smooth_c2_open/10000` | `536.63 µs` | `18.64 Melem/s` |
| `curve/recalc_tangents/auto_clamped_local/100000` | `13.01 ms` | `7.69 Melem/s` |
| `curve/recalc_tangents/auto_smooth_c2_open/100000` | `21.00 ms` | `4.76 Melem/s` |
| `curve/subdivision_and_bounds/insert_breakdown_crossed_cubic` | `131.91 ns` | — |
| `curve/subdivision_and_bounds/span_value_bounds_cubic` | `45.73 ns` | — |
| `curve/subdivision_and_bounds/cubic_inflections_and_split` | `44.38 ns` | — |
| `curve/rotation_manifolds/quat_slerp` | `54.84 ns` | — |
| `curve/rotation_manifolds/quat_squad_edge` | `634.17 ns` | — |
| `curve/rotation_manifolds/euler_quat_roundtrip_zyx` | `156.09 ns` | — |
| `curve/rotation_manifolds/euler_unroll_1000_keys` | `5.17 µs` | `193.33 Melem/s` |

### 3. Runtime Evaluation & `CurveBatchPlan` (`eval_runtime`)

| Benchmark | Median | Throughput |
|---|---:|---:|
| `eval/single_curve/sequential_with_cursor/100` | `94.69 ns` | — |
| `eval/single_curve/sequential_with_cursor/10000` | `88.66 ns` | — |
| `eval/single_curve/sequential_with_cursor/100000` | `107.28 ns` | — |
| `eval/single_curve/ping_pong_extrapolated_cursor` | `117.88 ns` | — |
| `eval/batch_curves/sorted_single_writer/1024` | `118.09 µs` | `8.67 Melem/s` |
| `eval/batch_curves/unsorted_multi_writer_unplanned/1024` | `254.87 µs` | `8.04 Melem/s` |
| `eval/batch_curves/unsorted_multi_writer_with_plan/1024` | `225.94 µs` | `9.06 Melem/s` |
| `eval/batch_curves/sorted_single_writer/4096` | `494.45 µs` | `8.28 Melem/s` |
| `eval/batch_curves/unsorted_multi_writer_unplanned/4096` | `1.35 ms` | `6.07 Melem/s` |
| `eval/batch_curves/unsorted_multi_writer_with_plan/4096` | `974.89 µs` | `8.40 Melem/s` |
| `eval/batch_curves/sorted_single_writer/16384` | `2.46 ms` | `6.66 Melem/s` |
| `eval/batch_curves/unsorted_multi_writer_unplanned/16384` | `15.14 ms` | `2.16 Melem/s` |
| `eval/batch_curves/unsorted_multi_writer_with_plan/16384` | `7.73 ms` | `4.24 Melem/s` |
| `eval/batch_curves/plan_build_warm_capacity/16384` | `321.11 µs` | `102.05 Melem/s` |
| `eval/sample_clips/crossfade_and_curve_warp/100` | `605.12 ns` | — |
| `eval/sample_clips/crossfade_and_curve_warp/1000` | `612.95 ns` | — |
| `eval/events/point_markers_full_advance_fwd/100` | `1.84 µs` | `54.44 Melem/s` |
| `eval/events/point_markers_full_advance_fwd/1000` | `25.83 µs` | `38.71 Melem/s` |
| `eval/events/point_markers_full_advance_fwd/10000` | `269.23 µs` | `37.14 Melem/s` |
| `eval/events/point_markers_full_advance_rev/10000` | `354.16 µs` | `28.24 Melem/s` |
| `eval/events/discrete_and_markers_5_laps` | `2.03 ms` | `2.47 Melem/s` |
| `eval/rotation/quat_squad_1000_keys_cursor` | `1.31 µs` | — |
| `eval/rotation/euler_group_to_quat_1000_keys_cursor` | `527.36 ns` | — |

### 4. NLE Solvers, Atomic History & Persistence (`nle_and_storage`)

| Benchmark | Median | Throughput |
|---|---:|---:|
| `nle/solvers/trim_feasibility_and_plan_curve_warp` | `5.14 ms` | — |
| `nle/solvers/roll_feasibility_and_plan_crossfade` | `5.12 ms` | — |
| `nle/solvers/plan_split_preserving_smoothstep` | `629.65 µs` | — |
| `nle/solvers/ripple_plan_autosplit/20` | `32.70 µs` | `1.22 Melem/s` |
| `nle/solvers/ripple_plan_autosplit/100` | `123.51 µs` | `1.62 Melem/s` |
| `nle/solvers/ripple_plan_autosplit/500` | `527.24 µs` | `1.90 Melem/s` |
| `transaction/apply_undo_redo/single_key_apply_undo_redo_on_1k_curve` | `43.27 µs` | — |
| `transaction/apply_undo_redo/nle_ripple_commit_undo_redo_200_clips` | `155.62 µs` | — |
| `storage/serde_and_otio/serde_json_serialize/1000` | `410.57 µs` | `519.90 MiB/s` |
| `storage/serde_and_otio/serde_json_validated_deserialize/1000` | `547.17 µs` | `390.11 MiB/s` |
| `storage/serde_and_otio/serde_json_serialize/10000` | `7.70 ms` | `276.66 MiB/s` |
| `storage/serde_and_otio/serde_json_validated_deserialize/10000` | `7.20 ms` | `295.84 MiB/s` |
| `storage/serde_and_otio/otio_export_json/50` | `4.99 ms` | `10.03 Kelem/s` |
| `storage/serde_and_otio/otio_import_json/50` | `3.05 ms` | `16.39 Kelem/s` |
| `storage/serde_and_otio/otio_export_json/250` | `45.38 ms` | `5.51 Kelem/s` |
| `storage/serde_and_otio/otio_import_json/250` | `19.08 ms` | `13.11 Kelem/s` |

### 5. View Snapshot, M4 Envelopes & Live Interaction (`view_and_interaction`)

| Benchmark | Median | Notes |
|---|---:|---|
| `view/m4_envelope_pyramid/cold_build_full_range/10000` | `502.75 µs` | `19.89 Melem/s` |
| `view/m4_envelope_pyramid/warm_cached_10pct_window/10000` | `6.92 µs` | `1.45 Gelem/s` |
| `view/m4_envelope_pyramid/cold_build_full_range/100000` | `10.24 ms` | `9.76 Melem/s` |
| `view/m4_envelope_pyramid/warm_cached_10pct_window/100000` | `7.45 µs` | `13.43 Gelem/s` |
| `view/build_view_snapshot/studio_100k_split_10s_m4_pan` | `11.28 ms` | `-58.1%` via M4 convex-hull culling (`26.89 ms -> 11.28 ms`) |
| `view/build_view_snapshot/studio_100k_split_1s_m4_zoom` | `4.69 ms` | `-17.7%` via M4 convex-hull culling |
| `view/build_view_snapshot/studio_100k_split_100ms_bezier_zoom` | `470–616 µs` | Direct finite-`f64` clipped cubic Beziers |
| `view/build_view_snapshot/graph_ping_pong_extrapolated_3_cycles` | `42–71 µs` | `0 B` cyclic extrapolation projection |
| `interaction/live_and_hit_test/hit_test_split_view_10k_mocap` | `7.05 µs` | **252× faster** (`1.78 ms -> 7.05 µs`) via read-only M4 cache query |
| `interaction/live_and_hit_test/workspace_live_reflow_100_clips_move_plus_snapshot` | `18.3–19.6 µs` | `0 B` steady-state `LiveReflow` |
