# Dopesheet Benchmark Suite (`dopesheet-bench`)

`crates/dopesheet-bench` is a non-published workspace crate housing 7 Criterion benchmark suites (161 measured cases), two centralized `allocation-counter` steady-state `0 B` regression gates (`all_hot_path_benchmarks_allocate_zero_bytes_in_steady_state` + `all_v02_hot_paths_allocate_zero_bytes_in_steady_state`), and an industrial stress/soak suite (`tests/stress_suite.rs`).

## Reproducing Benchmarks & Stress Soaks

```sh
# Run all 7 Criterion suites
cargo bench -p dopesheet-bench

# Run a single suite with quick sampling
cargo bench -p dopesheet-bench --bench eval_runtime -- --warm-up-time 1 --measurement-time 2 --sample-size 30

# Verify all centralized 0 B steady-state allocation gates & default stress tests
cargo nextest run -p dopesheet-bench -p dopesheet-ffi

# Run heavy release industrial soak tests (1M keys, 65k tracks, 10k state-machine steps, 10k parser bombs, 8-thread FFI)
cargo test --release -p dopesheet-bench --test stress_suite -- --ignored --nocapture --test-threads=1
cargo test --release -p dopesheet-ffi --test ffi_stress -- --ignored --nocapture --test-threads=1
```

## Reference Baseline (`v0.1.0`, post-refactor)

Measured single-threaded under `--profile bench` (`opt-level = 3`, `rustc 1.100`, 1 s warmup / 2 s measurement per case) on a desktop hybrid x86_64 Windows workstation. P-core isolated medians are noted in parentheses where hybrid scheduling introduces variance.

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
| `curve/eval_span_at_real/cubic_standard_third` | `21.59 ns` | **`6.91 ns`** | **3.1×** | Exact `2^-64` `TickReal` mul, division-free standard-1/3 handle check, single endpoint-anchored division, outlined general solver |
| `curve/rotation_manifolds/euler_quat_roundtrip_zyx` | `51.77 ns` | **`33.68 ns`** | **1.54×** | Closed-form 6-order fixed-axis `euler_to_quat`, 1-div `normalize_quat`, `sqrt` replacing `hypot` (`quat_slerp`: `28.65 ns -> 20.83 ns`) |
| `eval/single_curve/sequential_with_cursor/100000` | `107.0 ns` | **`21.86 ns`** | **4.9×** | Galloping cursor skipping unchanged 36 B binding/index stores + outlined extrapolation + fast `eval_span_at_real` (`100 keys`: `12.80 ns`) |
| `eval/batch_curves/sorted_single_writer/16384` (uncompiled) | `443.6 µs` | **`191.5 µs`** | **2.3×** | Incremental `solo_track_count` enables single-pass validation + 1× arena lookup (`85.6 Melem/s`, `0 B` alloc) |
| `eval/batch_curves/compiled_shared_64_tracks/16384` | `443.6 µs` | **`6.99 µs`** | **63.4×** | Ownership-first `CompiledCurveBatch`: unique-track dedup, 64 B cache-line `CachedSpan`, 16 B L1-tiled writes, skip-`base` copy (`2.34 Gelem/s`, `0 B`) |
| `eval/batch_curves/compiled_unsorted_multi_writer/16384` (32,768 reqs) | `7.73 ms` | **`17.73 µs`** | **436×** | `CompiledCurveBatch` dedup + 16 B L1-tiled blend scatter (`1.85 Gelem/s`, `0 B` alloc; uncompiled `evaluate_curves_batch`: `15.14 ms -> 454 µs`) |
| `eval/batch_curves/compiled_unique_1to1/16384` (16,384 distinct tracks) | `1.26 ms` | **`161.1 µs`** | **7.8×** | 64 B `CachedSpan` eliminates 4-level pointer chase across 36 MB track arenas (`101.7 Melem/s`, `9.8 ns/ch`, `0 ULP` exact, `0 B`) |
| `time/time_sig_map/beat_bar_roundtrip/512` | `630.1 ns` | **`75.5 ns`** | **8.4×** | Precomputed `f64`/split prefixes + hardware `i64` Euclidean div + dyadic fast path (`musical_variable_ramp`: `27.7 -> 13.4 µs`) |
| `view/m4_envelope_pyramid/cold_build_full_range/100000` | `7.47 ms` | **`593.8 µs`** | **12.6×** | Unclipped leaf-range accumulator + Bernstein convex-hull / handle-contraction zero-root fast path (`168.4 M keys/s`) |
| `storage/serde_and_otio/otio_export_json/250` | `23.93 ms` | **`997.4 µs`** | **24.0×** | Zero-DOM typed `Serialize` structs + exact canonical-rate integer-frame fast path + `O(1)` pre-indexed marker scopes |
| `transaction/apply_undo_redo/single_key_apply_undo_redo_on_100k_studio_doc` | `O(doc)` | **`2.23 µs`** | **O(dirty)** | Lazy copy-on-write track-local overlay + untouched key-track & arena elision in `Staging` (`200-clip ripple`: `141.3 -> 84.6 µs`) |
| `eval/rotation/quat_squad_1000_keys_cursor` | `477.1 ns` | **`157.0 ns`** | **3.0×** | Hardware `sqrt` replacing `hypot` in `quat_log`/`quat_exp`, shared interior-edge `log` reuse, single `quat_dot` Slerp |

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

| Benchmark | Median | Throughput |
|---|---:|---:|
| `curve/eval_span_at_real/linear` | `3.94 ns` | — |
| `curve/eval_span_at_real/linear_extreme_i64_span` | `8.53 ns` | — |
| `curve/eval_span_at_real/cubic_standard_third` | `6.91 ns` | — |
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
| `curve/rotation_manifolds/euler_quat_roundtrip_zyx` | `33.68 ns` | — |
| `curve/rotation_manifolds/euler_unroll_1000_keys` | `1.93 µs` | `519.1 Melem/s` |

### 3. Runtime Evaluation, `CurveBatchPlan` & `CompiledCurveBatch` (`eval_runtime`)

| Benchmark | Median | Throughput |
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
| `eval/events/warped_clip_turning_point_200_markers` | `80.98 µs` | `123.5 Melem/s` (`47.9 µs` P-core, **247–418×** faster) |
| `eval/rotation/quat_squad_1000_keys_cursor` | `156.95 ns` | — |
| `eval/rotation/euler_group_to_quat_1000_keys_cursor` | `41.38 ns` | — |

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
| `transaction/apply_undo_redo/single_key_apply_undo_redo_on_1k_curve` | `9.54 µs` | — |
| `transaction/apply_undo_redo/single_key_apply_undo_redo_on_100k_studio_doc` | `2.23 µs` | `O(dirty)` CoW overlay (zero clone of 100k mocap) |
| `transaction/apply_undo_redo/nle_ripple_commit_undo_redo_200_clips` | `84.62 µs` | — |
| `storage/serde_and_otio/serde_json_serialize/1000` | `402.4 µs` | `530.5 MiB/s` |
| `storage/serde_and_otio/serde_json_validated_deserialize/1000` | `704.6 µs` | `302.9 MiB/s` |
| `storage/serde_and_otio/serde_json_serialize/10000` | `7.16 ms` | `297.6 MiB/s` |
| `storage/serde_and_otio/serde_json_validated_deserialize/10000` | `3.89 ms` | `547.2 MiB/s` |
| `storage/serde_and_otio/otio_export_json/50` | `211.3 µs` | `236.7 Kelem/s` |
| `storage/serde_and_otio/otio_import_json/50` | `1.58 ms` | `31.6 Kelem/s` |
| `storage/serde_and_otio/otio_export_json/250` | `997.4 µs` | `250.7 Kelem/s` (**24.0×** faster) |
| `storage/serde_and_otio/otio_import_json/250` | `6.20 ms` | `40.4 Kelem/s` |

### 5. View Snapshot, M4 Envelopes & Live Interaction (`view_and_interaction`)

| Benchmark | Median | Notes |
|---|---:|---|
| `view/m4_envelope_pyramid/cold_build_full_range/10000` | `30.68 µs` | `326.0 Melem/s` (**14.8×** faster) |
| `view/m4_envelope_pyramid/warm_cached_10pct_window/10000` | `4.63 µs` | `2.16 Gelem/s` |
| `view/m4_envelope_pyramid/cold_build_full_range/100000` | `593.8 µs` | `168.4 Melem/s` (**12.6×** faster) |
| `view/m4_envelope_pyramid/warm_cached_10pct_window/100000` | `7.61 µs` | `13.14 Gelem/s` |
| `view/build_view_snapshot/studio_100k_split_10s_m4_pan` | `3.63 ms` | `1.34 ms` P-core (`644 µs` in live 1440×900 WGPU studio), `0 B` alloc |
| `view/build_view_snapshot/studio_100k_split_1s_m4_zoom` | `599.6 µs` | `545 µs` P-core (**8.5×** faster), `0 B` alloc |
| `view/build_view_snapshot/studio_100k_split_100ms_bezier_zoom` | `144.6 µs` | Direct finite-`f64` clipped cubic Beziers, `0 B` alloc |
| `view/build_view_snapshot/graph_ping_pong_extrapolated_3_cycles` | `13.11 µs` | `0 B` cyclic extrapolation projection |
| `interaction/live_and_hit_test/live_curve_drag_plus_10k_split_snapshot` | `674.3 µs` | **8.5×** faster (`5.73 ms -> 674 µs`), `0 B` alloc |
| `interaction/live_and_hit_test/hit_test_split_view_10k_mocap` | `2.33 µs` | **762×** faster (`1.78 ms -> 2.33 µs`) via read-only M4 cache query |
| `interaction/live_and_hit_test/workspace_live_reflow_100_clips_move_plus_snapshot` | `13.50 µs` | (`7.70 µs` P-core), `0 B` steady-state `LiveReflow` |

### 6. v0.2 Curve Processing, Modifiers, Composition, `.dsbin`, Parallel Shards & Interop (`v02_features`, `v02_interop_and_abi`)

Measured under `--profile bench` (`opt-level = 3`, 1 s warmup / 1–2 s measurement, 15–20 samples) on the same desktop hybrid x86_64 Windows workstation:

| Benchmark | Median | Throughput / Comparison |
|---|---:|---|
| `v02/curve_process/simplify_bezier_standard_third_100k` | `60.23 ms` | `1.66 Melem/s` (closed-form 2×2 Bezier fit + recursive error split) |
| `v02/curve_process/simplify_bezier_free_weighted_100k` | `4.42 s` | `22.6 Kelem/s` (2D weighted cubic fit + RTSAFE verification) |
| `v02/curve_process/bake_curve_100k_60fps` | `331.7 µs` | `18.10 Melem/s` (6,000 baked samples across 100k-key curve) |
| `v02/curve_process/resample_curve_10k_to_24fps` | `13.13 µs` | `18.35 Melem/s` |
| `v02/curve_process/smooth_curve_c2_chain_10k` | `3.64 ms` | `2.75 Melem/s` (full C² chain tangent solve) |
| `v02/curve_process/clean_redundant_keys_100k` | `3.83 ms` | `26.12 Melem/s` |
| `v02/curve_process/soft_selection_live_drag_10k_keys` | `1.00 ms` | `9.98 Melem/s` (`0 B` steady-state `PreviewWorkspace` drag) |
| `v02/curve_process/bulk_ops_mirror_quantize_breakdown_10k` | `2.07 ms` | `4.82 Melem/s` |
| `v02/modifiers_and_envelopes/eval_curve_with_modifier_stack_10k` | `2.44 ms` | `4.10 Melem/s` (`Wave` + `Noise` + `Stepped` + `Limits`) |
| `v02/modifiers_and_envelopes/m4_envelope_cold_build_with_modifiers_100k` | `513.1 µs` | **`194.9 Melem/s`** (conservative analytic modifier bounds) |
| `v02/modifiers_and_envelopes/build_view_snapshot_with_modifiers_100k` | `578.3 µs` | **`172.9 Melem/s`** (`0 B` steady-state) |
| `v02/layers_loops_subseq/compiled_layer_curve_batch_4096_animated_weights` | `29.84 µs` | **`137.3 Melem/s`** (`0 B` steady-state) |
| `v02/layers_loops_subseq/compiled_curve_batch_evaluate_view_live_preview_4096` | `9.07 µs` | **`451.4 Melem/s`** (`ReadView::Preview`, `0 B` steady-state) |
| `v02/layers_loops_subseq/sample_clips_pingpong_loop_1000` | `177.4 µs` | `5.64 Melem/s` (`ClipLoopMode::PingPong` + `ClipTimeWarp`, `0 B`) |
| `v02/layers_loops_subseq/sample_events_unfolded_pingpong_loop_50_cycles` | `192.2 µs` | `260.2 Kelem/s` (unfolded loop + warp turning-point events, `0 B`) |
| `v02/layers_loops_subseq/subsequence_resolver_4_level_nested_crossfade_and_events` | `9.10 µs` | `109.9 Kelem/s` (4-level rational timebase + crossfade + events) |
| `v02/eval_rotation/compiled_quat_batch/squad_1024` | `72.83 µs` | **`14.06 Melem/s`** (`2.28×` faster vs `166.05 µs` uncompiled cursors, `0 B`) |
| `v02/eval_rotation/compiled_quat_batch/cubic_hermite_1024` | `10.10 µs` | **`101.4 Melem/s`** (`2.29×` faster vs `23.16 µs` uncompiled cursors, `0 B`) |
| `v02/eval_group/compiled_1024_euler_independent_3072_axes` | `32.59 µs` | `31.42 Melem/s` (`31.8 ns/group`, `0 B` alloc) |
| `v02/eval_group/compiled_1024_euler_shared_64_axes` | `11.26 µs` | **`90.95 Melem/s`** (`2.89×` faster via shared-axis dedup, `0 B`) |
| `v02/binary_dsbin/dsbin_encode_reuse/10000` | `976.4 µs` | `566.8 MiB/s` (`580 KB` vs `2.28 MB` JSON — **`3.93×` smaller**, **`2.48×` faster**) |
| `v02/binary_dsbin/dsbin_decode_validated/10000` | `1.08 ms` | `511.3 MiB/s` (**`2.46×` faster** vs `2.66 ms` validated `serde_json` decode) |
| `v02/binary_dsbin/dsbin_encode_reuse/100000` | `10.66 ms` | `518.7 MiB/s` (`5.80 MB` vs `23.51 MB` JSON — **`4.05×` smaller**, **`2.18×` faster**) |
| `v02/binary_dsbin/dsbin_decode_validated/100000` | `12.14 ms` | `455.6 MiB/s` (**`2.34×` faster** vs `28.38 ms` validated `serde_json` decode) |
| `v02/parallel_sharded/serial_compiled_65536_distinct` | `5.86 ms` | `11.19 Melem/s` (single-threaded `CompiledCurveBatch`, 65,536 distinct tracks) |
| `v02/parallel_sharded/sharded_65536_distinct/4` | `1.92 ms` | `34.10 Melem/s` (**`3.05×` speedup**, `0 B` on warmed pool) |
| `v02/parallel_sharded/sharded_65536_distinct/8` | `1.58 ms` | `41.45 Melem/s` (**`3.70×` speedup**, `0 B` on warmed pool) |
| `v02/parallel_sharded/sharded_65536_distinct/16` | `1.05 ms` | **`62.15 Melem/s`** (**`5.55×` speedup**, `0 B` on warmed pool) |
| `v02/parallel_sharded/serial_compiled_quat_16384_distinct` | `1.12 ms` | `14.58 Melem/s` (single-threaded `CompiledQuatBatch` Squad, 16,384 tracks) |
| `v02/parallel_sharded/sharded_quat_16384_distinct/4` | `666.5 µs` | `24.58 Melem/s` (**`1.69×` speedup**, `0 B` on warmed pool) |
| `v02/parallel_sharded/sharded_quat_16384_distinct/8` | `406.1 µs` | `40.34 Melem/s` (**`2.77×` speedup**, `0 B` on warmed pool) |
| `v02/parallel_sharded/sharded_quat_16384_distinct/16` | `274.6 µs` | **`59.67 Melem/s`** (**`4.09×` speedup**, `0 B` on warmed pool) |
| `v02/interop_gltf/gltf_export_64_joints_cubicspline` | `3.92 ms` | `5.87 Melem/s` (64 joints × TRS × 120 `CUBICSPLINE` keys) |
| `v02/interop_gltf/gltf_import_64_joints_cubicspline` | `11.35 ms` | `2.03 Melem/s` (full glTF 2.0 base64 + accessor + `CubicHermite` import) |
| `v02/interop_otio/otio_bundle_export_nested` | `28.63 µs` | `594.7 MiB/s` (3-level nested `Stack.1` + `LinearTimeWarp.1` + `FreezeFrame.1`) |
| `v02/interop_otio/otio_bundle_import_nested` | `133.4 µs` | `29.0 MiB/s` |
| `v02/multiview_and_filter/multiview_2pane_filtered_snapshot_100k` | `3.01 ms` | `664.4 snaps/s` (2 linked panes + active `TrackFilter`, `0 B` steady-state) |
| `v02/wasm_bridge/wasm_studio_100k_rebuild_snapshot_native` | `1.72 ms` | 100k-key `WasmStudio` snapshot rebuild + typed-array pack (`0 B` steady-state) |

### 7. Industrial Stress Soaks, ASan Fuzzing & Miri Verification

#### Heavy Release Soak Telemetry (`--release -- --ignored --nocapture --test-threads=1`)

| Soak Test | Scale | Measured Result |
|---|---|---|
| `soak_1m_keys_end_to_end_pipeline` | **1,000,000 keys** single curve | Insert `80.7 ms`, `recalc_tangents` `41.3 ms`, M4 cold build **`6.65 ms`**, 50k evals `23.6 ms` (`2.12 M/s`), snapshot **`0 B` alloc**, 58 MB `.dsbin` encode `140.8 ms` / decode `150.6 ms`, `bit_exact` |
| `soak_65k_tracks_sharded_and_hot_recompile` | **65,536 distinct tracks**, 200 frames, 20 hot recompiles | Verified across `1/4/8/16` shards (`161 -> 216 fps` with serial parity verification), `bit_exact` |
| `soak_10k_step_randomized_state_machine` | **10,000 mixed steps**, 500 live lease invalidations, 20 `.dsbin` + JSON checkpoints | **`57.98 ms`** (`172,479 steps/s`), `final_head = 14456`, `bit_exact` (caught & fixed a real IEEE-754 `-0.0` inversion bug in `bezier.rs`) |
| `soak_10k_adversarial_parser_bombs` | **5,000 `.dsbin` + 2,500 glTF + 2,500 OTIO** malformed/bomb inputs | `326.6 ms` (`30,617 cases/s`), **`0` panics**, 100% cleanly rejected under tight limits |
| `soak_ffi_8_threads_50k_evals_and_overhead_report` | **8 threads × 50,000 frames** (400k evals) + 5k `.dsbin` cycles + 16,384-ch overhead | `322.6 ms` (**`1.24 M frames/s`**, `bit_exact`), `.dsbin` `53,292 cycles/s`, C99 FFI vs pure Rust **`181.8 µs` vs `162.3 µs` (`1.12×`)** |

#### Coverage-Guided ASan `cargo-fuzz` Runs (`fuzz/`, x86_64-unknown-linux-gnu)

| Fuzz Target | ASan Executions | Coverage (`cov` / `ft`) | Exec/s | Crashes / Violations |
|---|---:|---:|---:|---:|
| `dsbin_decode` (raw framing + CRC-32 framed inner decoder) | **2,587,027** | `2,204` / `4,031` | `30.5k–85.4k` | **0** |
| `gltf_import` (JSON + base64 + sparse/strided + round-trip) | **820,302** | `1,567` / `3,774` | `39.1k` | **0** |
| `otio_import` (`import_otio_json` + `import_otio_bundle`) | **750,618** | `1,037` / `3,308` | `35.7k` | **0** |
| `curve_simplify` (monotonicity + pin survival + `max_error` oracle) | **330,556** | `694` / `2,839` | `15.7k` | **0** |
| `nle_ops` (`Trim`/`Slip`/`Roll`/`Slide`/`Split`/`Ripple` + Undo/Redo) | **180,583** | `3,218` / `14,951` | `6.9k` | **0** |

#### Miri Verification (`dopesheet-ffi`, `-Zmiri-strict-provenance -Zmiri-tree-borrows`)

- All **7/7** `dopesheet-ffi` unit + multithreaded shared-`DsDoc*` / in-place aliasing / partial-overlap / `.dsbin` lifecycle stress tests pass under Miri Strict Provenance + Tree Borrows + Leak Detection with **0 UB, 0 data races, and 0 memory leaks**.
