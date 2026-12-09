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

## Reference Baseline (`v0.1.0`, post-refactor)

Measured single-threaded under `--profile bench` (`opt-level = 3`, `rustc 1.100`, 30 samples, 1 s warmup / 2 s measurement per case) on a desktop hybrid x86_64 Windows workstation. All numbers in the tables below come from a single full 104-case run (`criterion-results-v2`), with P-core isolated medians noted in parentheses for hybrid-scheduler transparency.

### Optimization Summary (Before → After First-Principles Refactors)

| Bottleneck | Initial Baseline | Post-Refactor | Speedup | Key Algorithmic Fix |
|---|---:|---:|---:|---|
| `nle/solvers/ripple_feasibility_autosplit/500` (1,000 clips) | `293.21 ms` | **`191.5 µs`** | **1,531×** | $O(N \log N)$ two-pointer depth-band $(F_1, F_2, M_1, M_2)$ overlap bounds + analytical `tight_limit` + handle-safety pre-check |
| `nle/solvers/trim_feasibility_and_plan_curve_warp` (200 clips) | `5.14 ms` | **`97–139 µs`** | **37–53×** | $O(\log N + k)$ local neighborhood overlap sweep + pre-resolved warp handles |
| `nle/solvers/roll_feasibility_and_plan_crossfade` (200 clips) | `5.12 ms` | **`110–260 µs`** | **20–47×** | Local neighborhood sweep + skipping invariant `Fixed`–`Fixed` crossfades |
| `eval/events/warped_clip_turning_point_200_markers` | `20.02 ms` | **`47.9–81.0 µs`** | **247–418×** | Direct monotone parameter-space 1D Newton-Bisection (`y(u) = target`, `u -> x(u)`) with warm-started cursor |
| `view/build_view_snapshot/studio_100k_split_10s_m4_pan` | `26.89 ms` | **`1.34–3.63 ms`** | **7.4–20.1×** | Single-pass forward span cursor, boundary sample carry-over, convex-hull rejection, lazy `window.x`, `0 B` alloc |
| `interaction/live_and_hit_test/live_curve_drag_plus_10k_split_snapshot` | `5.73 ms` | **`674 µs`** | **8.5×** | Forward M4 cursor + zero-alloc `PreviewWorkspace` projection |
| `interaction/live_and_hit_test/hit_test_split_view_10k_mocap` | `1.78 ms` | **`2.33 µs`** | **762×** | Read-only cached 4-ary M4 envelope pyramid query + `monotone_span_handles` fast path |
| `curve/recalc_tangents/auto_clamped_local/100000` | `13.01 ms` | **`0.76–1.51 ms`** | **8.6–17.2×** | Streaming in-place `LocalAuto` pass (eliminates 8.8 MB `Knot` scratch buffer) |
| `curve/recalc_tangents/auto_smooth_c2_open/100000` | `21.00 ms` | **`2.11–5.26 ms`** | **4.0–10.0×** | 64 B `Knot` + decoupled L1 open-chain decomposition + fused 16 B division-free Thomas back-sub |
| `eval/batch_curves/unsorted_multi_writer_with_plan/16384` (32,768 reqs) | `7.73 ms` | **`1.02 ms`** | **7.6×** | Removed dead writer-counting pass + single `doc.track` lookup direct to `ScalarRead` (`unplanned`: `15.14 ms -> 846 µs`, **17.9×**) |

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
| `time/time_sig_map/beat_bar_roundtrip/8` | `258.76 ns` | — |
| `time/time_sig_map/beat_bar_roundtrip/64` | `356.22 ns` | — |
| `time/time_sig_map/beat_bar_roundtrip/512` | `630.08 ns` | — |
| `time/ruler_solver_1440px/seconds` | `6.05 µs` | `16.71 Melem/s` |
| `time/ruler_solver_1440px/frames` | `9.60 µs` | `15.62 Melem/s` |
| `time/ruler_solver_1440px/smpte_2997df` | `7.37 µs` | `20.35 Melem/s` |
| `time/ruler_solver_1440px/musical_variable_ramp` | `27.71 µs` | `4.15 Melem/s` |

### 2. Curve Math, Tangent Solvers & Rotation Manifolds (`curve_math`)

| Benchmark | Median | Throughput |
|---|---:|---:|
| `curve/eval_span_at_real/linear` | `10.68 ns` | — |
| `curve/eval_span_at_real/linear_extreme_i64_span` | `10.24 ns` | — |
| `curve/eval_span_at_real/cubic_standard_third` | `21.59 ns` | — |
| `curve/eval_span_at_real/cubic_asymmetric_rtsafe` | `108.79 ns` | — |
| `curve/eval_span_at_real/cubic_triple_root_crossed` | `93.58 ns` | — |
| `curve/eval_span_at_real/easing_bounce_out` | `12.24 ns` | — |
| `curve/eval_span_at_real/easing_elastic_inout` | `36.75 ns` | — |
| `curve/recalc_tangents/auto_clamped_local/100` | `861.9 ns` | `116.0 Melem/s` |
| `curve/recalc_tangents/auto_smooth_c2_open/100` | `2.37 µs` | `42.2 Melem/s` |
| `curve/recalc_tangents/auto_clamped_local/1000` | `8.29 µs` | `120.7 Melem/s` |
| `curve/recalc_tangents/auto_smooth_c2_open/1000` | `35.16 µs` | `28.4 Melem/s` |
| `curve/recalc_tangents/auto_clamped_local/10000` | `86.73 µs` | `115.3 Melem/s` (`75.6 µs` / `132 Melem/s` P-core) |
| `curve/recalc_tangents/auto_smooth_c2_open/10000` | `292.8 µs` | `34.2 Melem/s` (`180 µs` / `55.4 Melem/s` P-core) |
| `curve/recalc_tangents/auto_clamped_local/100000` | `1.51 ms` | `66.0 Melem/s` (`758 µs` / `131.9 Melem/s` P-core) |
| `curve/recalc_tangents/auto_smooth_c2_open/100000` | `5.26 ms` | `19.0 Melem/s` (`2.11 ms` / `47.4 Melem/s` P-core) |
| `curve/subdivision_and_bounds/insert_breakdown_crossed_cubic` | `70.97 ns` | — |
| `curve/subdivision_and_bounds/span_value_bounds_cubic` | `34.70 ns` | — |
| `curve/subdivision_and_bounds/cubic_inflections_and_split` | `29.17 ns` | — |
| `curve/rotation_manifolds/quat_slerp` | `28.65 ns` | — |
| `curve/rotation_manifolds/quat_squad_edge` | `373.89 ns` | — |
| `curve/rotation_manifolds/euler_quat_roundtrip_zyx` | `51.77 ns` | — |
| `curve/rotation_manifolds/euler_unroll_1000_keys` | `2.69 µs` | `372.0 Melem/s` |

### 3. Runtime Evaluation & `CurveBatchPlan` (`eval_runtime`)

| Benchmark | Median | Throughput |
|---|---:|---:|
| `eval/single_curve/sequential_with_cursor/100` | `35.09 ns` | (`26.1 ns` P-core, vs `73.4 ns` stateless) |
| `eval/single_curve/sequential_with_cursor/10000` | `48.97 ns` | (`30.6 ns` P-core, vs `58.0 ns` stateless) |
| `eval/single_curve/sequential_with_cursor/100000` | `39.42 ns` | (beats stateless `51.4 ns`) |
| `eval/single_curve/ping_pong_extrapolated_cursor` | `127.6 ns` | (`36.6 ns` P-core) |
| `eval/batch_curves/sorted_single_writer/1024` | `63.70 µs` | `16.08 Melem/s` (`32.3 µs` P-core) |
| `eval/batch_curves/unsorted_multi_writer_unplanned/1024` | `137.72 µs` | `14.87 Melem/s` (`64.5 µs` P-core) |
| `eval/batch_curves/unsorted_multi_writer_with_plan/1024` | `159.95 µs` | `12.80 Melem/s` (`55.4 µs` P-core) |
| `eval/batch_curves/sorted_single_writer/4096` | `138.71 µs` | `29.53 Melem/s` (`108.3 µs` P-core) |
| `eval/batch_curves/unsorted_multi_writer_unplanned/4096` | `231.82 µs` | `35.34 Melem/s` |
| `eval/batch_curves/unsorted_multi_writer_with_plan/4096` | `493.08 µs` | `16.61 Melem/s` (`224.0 µs` P-core) |
| `eval/batch_curves/sorted_single_writer/16384` | `443.57 µs` | `36.94 Melem/s` |
| `eval/batch_curves/unsorted_multi_writer_unplanned/16384` | `846.43 µs` | `38.71 Melem/s` |
| `eval/batch_curves/unsorted_multi_writer_with_plan/16384` | `1.02 ms` | `32.18 Melem/s` |
| `eval/batch_curves/plan_build_warm_capacity/16384` | `66.71 µs` | `491.2 Melem/s` |
| `eval/sample_clips/crossfade_and_curve_warp/100` | `63.90 ns` | — |
| `eval/sample_clips/crossfade_and_curve_warp/1000` | `76.06 ns` | — |
| `eval/events/point_markers_full_advance_fwd/100` | `340.1 ns` | `294.1 Melem/s` |
| `eval/events/point_markers_full_advance_fwd/1000` | `3.40 µs` | `294.1 Melem/s` |
| `eval/events/point_markers_full_advance_fwd/10000` | `33.71 µs` | `296.7 Melem/s` |
| `eval/events/point_markers_full_advance_rev/10000` | `45.51 µs` | `219.7 Melem/s` |
| `eval/events/discrete_and_markers_5_laps` | `385.44 µs` | `12.97 Melem/s` |
| `eval/events/warped_clip_turning_point_200_markers` | `80.98 µs` | `123.5 Melem/s` (`47.9 µs` P-core, **247–418×** faster) |
| `eval/rotation/quat_squad_1000_keys_cursor` | `477.1 ns` | — |
| `eval/rotation/euler_group_to_quat_1000_keys_cursor` | `149.4 ns` | — |

### 4. NLE Solvers, Atomic History & Persistence (`nle_and_storage`)

| Benchmark | Median | Throughput |
|---|---:|---:|
| `nle/solvers/trim_feasibility_and_plan_curve_warp` | `139.4 µs` | (`97.4 µs` P-core, **37–53×** faster) |
| `nle/solvers/roll_feasibility_and_plan_crossfade` | `260.1 µs` | (`109.7 µs` P-core, **20–47×** faster) |
| `nle/solvers/plan_split_preserving_smoothstep` | `68.37 µs` | **9.2×** faster |
| `nle/solvers/ripple_feasibility_autosplit/20` | `10.45 µs` | `3.83 Melem/s` (**224×** faster) |
| `nle/solvers/ripple_plan_autosplit/20` | `10.35 µs` | `3.86 Melem/s` |
| `nle/solvers/ripple_feasibility_autosplit/100` | `36.85 µs` | `5.43 Melem/s` (**362×** faster) |
| `nle/solvers/ripple_plan_autosplit/100` | `36.37 µs` | `5.50 Melem/s` |
| `nle/solvers/ripple_feasibility_autosplit/500` | `191.5 µs` | `5.22 Melem/s` (**1,531×** faster) |
| `nle/solvers/ripple_plan_autosplit/500` | `268.0 µs` | `3.73 Melem/s` (**2.0×** faster) |
| `transaction/apply_undo_redo/single_key_apply_undo_redo_on_1k_curve` | `19.11 µs` | — |
| `transaction/apply_undo_redo/nle_ripple_commit_undo_redo_200_clips` | `141.3 µs` | — |
| `storage/serde_and_otio/serde_json_serialize/1000` | `402.4 µs` | `530.5 MiB/s` |
| `storage/serde_and_otio/serde_json_validated_deserialize/1000` | `704.6 µs` | `302.9 MiB/s` |
| `storage/serde_and_otio/serde_json_serialize/10000` | `7.16 ms` | `297.6 MiB/s` |
| `storage/serde_and_otio/serde_json_validated_deserialize/10000` | `3.89 ms` | `547.2 MiB/s` |
| `storage/serde_and_otio/otio_export_json/50` | `1.75 ms` | `28.6 Kelem/s` |
| `storage/serde_and_otio/otio_import_json/50` | `1.58 ms` | `31.6 Kelem/s` |
| `storage/serde_and_otio/otio_export_json/250` | `23.93 ms` | `10.4 Kelem/s` |
| `storage/serde_and_otio/otio_import_json/250` | `6.20 ms` | `40.4 Kelem/s` |

### 5. View Snapshot, M4 Envelopes & Live Interaction (`view_and_interaction`)

| Benchmark | Median | Notes |
|---|---:|---|
| `view/m4_envelope_pyramid/cold_build_full_range/10000` | `452.5 µs` | `22.10 Melem/s` |
| `view/m4_envelope_pyramid/warm_cached_10pct_window/10000` | `4.63 µs` | `2.16 Gelem/s` |
| `view/m4_envelope_pyramid/cold_build_full_range/100000` | `7.47 ms` | `13.39 Melem/s` |
| `view/m4_envelope_pyramid/warm_cached_10pct_window/100000` | `7.61 µs` | `13.14 Gelem/s` |
| `view/build_view_snapshot/studio_100k_split_10s_m4_pan` | `3.63 ms` | `1.34 ms` P-core (`644 µs` in live 1440×900 WGPU studio), `0 B` alloc |
| `view/build_view_snapshot/studio_100k_split_1s_m4_zoom` | `599.6 µs` | `545 µs` P-core (**8.5×** faster), `0 B` alloc |
| `view/build_view_snapshot/studio_100k_split_100ms_bezier_zoom` | `144.6 µs` | Direct finite-`f64` clipped cubic Beziers, `0 B` alloc |
| `view/build_view_snapshot/graph_ping_pong_extrapolated_3_cycles` | `13.11 µs` | `0 B` cyclic extrapolation projection |
| `interaction/live_and_hit_test/live_curve_drag_plus_10k_split_snapshot` | `674.3 µs` | **8.5×** faster (`5.73 ms -> 674 µs`), `0 B` alloc |
| `interaction/live_and_hit_test/hit_test_split_view_10k_mocap` | `2.33 µs` | **762×** faster (`1.78 ms -> 2.33 µs`) via read-only M4 cache query |
| `interaction/live_and_hit_test/workspace_live_reflow_100_clips_move_plus_snapshot` | `13.50 µs` | (`7.70 µs` P-core), `0 B` steady-state `LiveReflow` |
