//! Criterion benchmarks for zero-allocation runtime evaluation: `EvalCursor` vs stateless,
//! `evaluate_curves_batch` vs `CurveBatchPlan` across 1k..16k channels, `sample_clips`,
//! indexed `sample_events_interval`, warped clip events, and Quat/Euler evaluation.

#![forbid(unsafe_code)]

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use dopesheet::curve::{Extrapolation, KeyTangent};
use dopesheet::eval::{
    CompiledCurveBatch, CurveBatchPlan, EvalCursor, EvalInterval, EvalPolicy, evaluate_curve_at,
    evaluate_curves_batch, evaluate_curves_batch_with_plan, evaluate_euler_group_to_quat,
    evaluate_quat_at, sample_clips, sample_events_interval, sample_warped_clip_events,
};
use dopesheet::model::{
    Clip, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack, TimelineDoc, TrackKind,
};
use dopesheet::time::{FrameRate, Tick, TickRange, TickReal};
use dopesheet::{DocId, PayloadId, ScalarCurveRef};
use dopesheet_bench::{
    SEC, build_batch_eval_scene, build_clip_scene, build_dense_curve_track, build_event_scene,
    build_rotation_scene,
};

fn bench_single_curve_eval(c: &mut Criterion) {
    let mut group = c.benchmark_group("eval/single_curve");

    for key_count in [100_usize, 10_000, 100_000] {
        let mut doc = TimelineDoc::new(DocId(1));
        let track = doc
            .add_track(
                None,
                TrackKind::Curve(build_dense_curve_track(key_count, 100, Extrapolation::Hold)),
            )
            .unwrap();

        group.bench_with_input(
            BenchmarkId::new("sequential_with_cursor", key_count),
            &key_count,
            |b, _| {
                let mut cursor = EvalCursor::new();
                let mut tick = 0_i64;
                let step = SEC / 60;
                b.iter(|| {
                    tick = (tick + step) % (100 * SEC);
                    black_box(
                        evaluate_curve_at(
                            &doc,
                            track,
                            TickReal::from_tick(Tick(tick)),
                            Some(&mut cursor),
                        )
                        .unwrap(),
                    )
                });
            },
        );

        group.bench_with_input(
            BenchmarkId::new("stateless_binary_search", key_count),
            &key_count,
            |b, _| {
                let mut tick = 0_i64;
                let step = SEC / 60;
                b.iter(|| {
                    tick = (tick + step) % (100 * SEC);
                    black_box(
                        evaluate_curve_at(&doc, track, TickReal::from_tick(Tick(tick)), None)
                            .unwrap(),
                    )
                });
            },
        );
    }

    let mut cyclic_doc = TimelineDoc::new(DocId(2));
    let cyclic_track = cyclic_doc
        .add_track(
            None,
            TrackKind::Curve(build_dense_curve_track(64, 4, Extrapolation::PingPong)),
        )
        .unwrap();
    group.bench_function("ping_pong_extrapolated_cursor", |b| {
        let mut cursor = EvalCursor::new();
        let mut tick = 100 * SEC;
        b.iter(|| {
            tick += SEC / 60;
            black_box(
                evaluate_curve_at(
                    &cyclic_doc,
                    cyclic_track,
                    TickReal::from_tick(Tick(tick)),
                    Some(&mut cursor),
                )
                .unwrap(),
            )
        });
    });

    group.finish();
}

fn bench_batch_eval_scaling(c: &mut Criterion) {
    let mut group = c.benchmark_group("eval/batch_curves");

    for slots in [1_024_usize, 4_096, 16_384] {
        // 1. Sorted single-writer Override(1.0) fast path
        let (doc_sorted, req_sorted, base) = build_batch_eval_scene(64, slots, 32, false, false);
        let mut out = vec![0.0_f64; slots];
        let mut cursors_sorted = vec![EvalCursor::new(); req_sorted.len()];
        group.throughput(Throughput::Elements(req_sorted.len() as u64));

        group.bench_with_input(
            BenchmarkId::new("sorted_single_writer", slots),
            &slots,
            |b, _| {
                let mut tick = 0_i64;
                b.iter(|| {
                    tick = (tick + SEC / 60) % (7 * SEC);
                    evaluate_curves_batch(
                        &doc_sorted,
                        &req_sorted,
                        TickReal::from_tick(Tick(tick)),
                        &base,
                        Some(&mut cursors_sorted),
                        &mut out,
                    )
                    .unwrap();
                    black_box(out[slots / 2])
                });
            },
        );

        let mut compiled_shared = CompiledCurveBatch::new();
        compiled_shared
            .compile_with_policy(&doc_sorted, &req_sorted, slots, EvalPolicy::playback())
            .unwrap();
        group.bench_with_input(
            BenchmarkId::new("compiled_shared_64_tracks", slots),
            &slots,
            |b, _| {
                let mut tick = 0_i64;
                b.iter(|| {
                    tick = (tick + SEC / 60) % (7 * SEC);
                    compiled_shared
                        .evaluate(
                            &doc_sorted,
                            TickReal::from_tick(Tick(tick)),
                            &base,
                            &mut out,
                        )
                        .unwrap();
                    black_box(out[slots / 2])
                });
            },
        );

        // 1b. Distinct 1:1 tracks (one unique curve per output channel — skeletal rig workload)
        let (doc_unique, req_unique, base_unique) =
            build_batch_eval_scene(slots, slots, 32, false, false);
        let mut compiled_unique = CompiledCurveBatch::new();
        compiled_unique
            .compile_with_policy(&doc_unique, &req_unique, slots, EvalPolicy::playback())
            .unwrap();
        group.bench_with_input(
            BenchmarkId::new("compiled_unique_1to1", slots),
            &slots,
            |b, _| {
                let mut tick = 0_i64;
                b.iter(|| {
                    tick = (tick + SEC / 60) % (7 * SEC);
                    compiled_unique
                        .evaluate(
                            &doc_unique,
                            TickReal::from_tick(Tick(tick)),
                            &base_unique,
                            &mut out,
                        )
                        .unwrap();
                    black_box(out[slots / 2])
                });
            },
        );

        // 2. Unsorted multi-writer (Override + Additive) WITHOUT vs WITH CurveBatchPlan
        let (doc_unsorted, req_unsorted, base_u) =
            build_batch_eval_scene(64, slots, 32, true, true);
        let mut cursors_raw = vec![EvalCursor::new(); req_unsorted.len()];
        let mut cursors_plan = vec![EvalCursor::new(); req_unsorted.len()];
        let mut plan = CurveBatchPlan::new();
        plan.build(&req_unsorted, slots).unwrap();
        group.throughput(Throughput::Elements(req_unsorted.len() as u64));

        group.bench_with_input(
            BenchmarkId::new("unsorted_multi_writer_unplanned", slots),
            &slots,
            |b, _| {
                let mut tick = 0_i64;
                b.iter(|| {
                    tick = (tick + SEC / 60) % (7 * SEC);
                    evaluate_curves_batch(
                        &doc_unsorted,
                        &req_unsorted,
                        TickReal::from_tick(Tick(tick)),
                        &base_u,
                        Some(&mut cursors_raw),
                        &mut out,
                    )
                    .unwrap();
                    black_box(out[slots / 2])
                });
            },
        );

        group.bench_with_input(
            BenchmarkId::new("unsorted_multi_writer_with_plan", slots),
            &slots,
            |b, _| {
                let mut tick = 0_i64;
                b.iter(|| {
                    tick = (tick + SEC / 60) % (7 * SEC);
                    evaluate_curves_batch_with_plan(
                        &doc_unsorted,
                        &req_unsorted,
                        &plan,
                        TickReal::from_tick(Tick(tick)),
                        &base_u,
                        Some(&mut cursors_plan),
                        &mut out,
                    )
                    .unwrap();
                    black_box(out[slots / 2])
                });
            },
        );

        group.bench_with_input(
            BenchmarkId::new("plan_build_warm_capacity", slots),
            &slots,
            |b, _| {
                let mut scratch_plan = CurveBatchPlan::new();
                scratch_plan.build(&req_unsorted, slots).unwrap();
                b.iter(|| {
                    scratch_plan.build(&req_unsorted, slots).unwrap();
                    black_box(&scratch_plan);
                });
            },
        );

        let mut compiled_multi = CompiledCurveBatch::new();
        compiled_multi
            .compile_with_policy(&doc_unsorted, &req_unsorted, slots, EvalPolicy::playback())
            .unwrap();
        group.bench_with_input(
            BenchmarkId::new("compiled_unsorted_multi_writer", slots),
            &slots,
            |b, _| {
                let mut tick = 0_i64;
                b.iter(|| {
                    tick = (tick + SEC / 60) % (7 * SEC);
                    compiled_multi
                        .evaluate(
                            &doc_unsorted,
                            TickReal::from_tick(Tick(tick)),
                            &base_u,
                            &mut out,
                        )
                        .unwrap();
                    black_box(out[slots / 2])
                });
            },
        );

        group.bench_with_input(
            BenchmarkId::new("compiled_warm_recompile", slots),
            &slots,
            |b, _| {
                let mut scratch_compiled = CompiledCurveBatch::new();
                scratch_compiled
                    .compile_with_policy(
                        &doc_unsorted,
                        &req_unsorted,
                        slots,
                        EvalPolicy::playback(),
                    )
                    .unwrap();
                b.iter(|| {
                    scratch_compiled
                        .compile_with_policy(
                            &doc_unsorted,
                            &req_unsorted,
                            slots,
                            EvalPolicy::playback(),
                        )
                        .unwrap();
                    black_box(&scratch_compiled);
                });
            },
        );
    }

    group.finish();
}

fn bench_clip_sampling(c: &mut Criterion) {
    let mut group = c.benchmark_group("eval/sample_clips");

    for clip_count in [100_usize, 1_000] {
        let (doc, track, _, _) = build_clip_scene(clip_count, true, true);
        let max_t = (clip_count as i64) * (2 * SEC - SEC / 4);
        let mut out = Vec::with_capacity(4);
        group.bench_with_input(
            BenchmarkId::new("crossfade_and_curve_warp", clip_count),
            &clip_count,
            |b, _| {
                let mut tick = SEC;
                b.iter(|| {
                    tick = (tick + SEC / 3) % max_t;
                    sample_clips(&doc, track, TickReal::from_tick(Tick(tick)), &mut out).unwrap();
                    black_box(out.len())
                });
            },
        );
    }

    group.finish();
}

fn bench_event_traversal(c: &mut Criterion) {
    let mut group = c.benchmark_group("eval/events");

    for marker_count in [100_usize, 1_000, 10_000] {
        let (doc, m_track, d_track, total_end) = build_event_scene(marker_count, false);
        let mut hits = Vec::with_capacity(marker_count + 16);
        let fwd = EvalInterval {
            start: TickReal::ZERO,
            delta: total_end.into(),
            include_start_closed: true,
            ..EvalInterval::default()
        };
        let rev = EvalInterval {
            start: total_end.into(),
            delta: Tick(-total_end.0).into(),
            include_start_closed: false,
            ..EvalInterval::default()
        };
        group.throughput(Throughput::Elements(marker_count as u64));

        group.bench_with_input(
            BenchmarkId::new("point_markers_full_advance_fwd", marker_count),
            &marker_count,
            |b, _| {
                b.iter(|| {
                    sample_events_interval(&doc, &[m_track], fwd, &mut hits).unwrap();
                    black_box(hits.len())
                });
            },
        );

        group.bench_with_input(
            BenchmarkId::new("point_markers_full_advance_rev", marker_count),
            &marker_count,
            |b, _| {
                b.iter(|| {
                    sample_events_interval(&doc, &[m_track], rev, &mut hits).unwrap();
                    black_box(hits.len())
                });
            },
        );

        if marker_count == 1_000 {
            let loop_win = TickRange::try_new(Tick::ZERO, total_end).unwrap();
            let multi_lap = EvalInterval {
                start: TickReal::ZERO,
                delta: Tick(total_end.0 * 5).into(),
                loop_window: Some(loop_win),
                include_start_closed: true,
                ..EvalInterval::default()
            };
            let mut lap_hits = Vec::with_capacity(6_000);
            group.throughput(Throughput::Elements(5_000));
            group.bench_function("discrete_and_markers_5_laps", |b| {
                b.iter(|| {
                    sample_events_interval(&doc, &[d_track, m_track], multi_lap, &mut lap_hits)
                        .unwrap();
                    black_box(lap_hits.len())
                });
            });
        }
    }

    // Non-linear cubic Time Warp with turning point
    let (mut doc, m_track, _, _) = build_event_scene(200, false);
    let mut warp_curve = CurveTrack::default();
    warp_curve
        .insert_key(CurveKey::new(
            Tick::ZERO,
            0.0,
            KeyTangent {
                out_dt: (4 * SEC) as f64,
                out_dv: (4 * SEC) as f64,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    warp_curve
        .insert_key(CurveKey::new(
            Tick(10 * SEC),
            0.0,
            KeyTangent {
                in_dt: -((4 * SEC) as f64),
                in_dv: (4 * SEC) as f64,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    let warp_id = doc.add_track(None, TrackKind::Curve(warp_curve)).unwrap();
    let clip_track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut warped = Clip::new(
        TickRange::try_new(Tick::ZERO, Tick(10 * SEC)).unwrap(),
        Tick::ZERO,
        FrameRate::FPS_24,
        PayloadId(1),
    )
    .unwrap();
    warped.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp_id));
    let clip_id = doc.add_clip(clip_track, warped).unwrap();
    let mut warp_hits = Vec::with_capacity(512);
    let warp_interval = EvalInterval {
        start: TickReal::ZERO,
        delta: Tick(10 * SEC).into(),
        include_start_closed: true,
        ..EvalInterval::default()
    };
    group.bench_function("warped_clip_turning_point_200_markers", |b| {
        b.iter(|| {
            sample_warped_clip_events(&doc, clip_id, warp_interval, &[m_track], &mut warp_hits)
                .unwrap();
            black_box(warp_hits.len())
        });
    });

    group.finish();
}

fn bench_rotation_eval(c: &mut Criterion) {
    let mut group = c.benchmark_group("eval/rotation");
    let (doc, q_track, euler_group) = build_rotation_scene(1_000);
    let max_t = 99 * SEC;

    let stamp = doc.stamp();
    group.bench_function("validate_document_stamp", |b| {
        b.iter(|| black_box(&doc).validate_stamp(black_box(stamp)).unwrap());
    });
    group.bench_function("quat_squad_1000_keys_cursor", |b| {
        let mut cursor = EvalCursor::new();
        let mut tick = 0_i64;
        b.iter(|| {
            tick = (tick + SEC / 60) % max_t;
            black_box(
                evaluate_quat_at(
                    &doc,
                    q_track,
                    TickReal::from_tick(Tick(tick)),
                    Some(&mut cursor),
                )
                .unwrap(),
            )
        });
    });

    group.bench_function("euler_group_to_quat_1000_keys_cursor", |b| {
        let mut cursors = [EvalCursor::new(); 3];
        let mut tick = 0_i64;
        b.iter(|| {
            tick = (tick + SEC / 60) % max_t;
            black_box(
                evaluate_euler_group_to_quat(
                    &doc,
                    euler_group,
                    TickReal::from_tick(Tick(tick)),
                    Some(&mut cursors),
                )
                .unwrap(),
            )
        });
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_single_curve_eval,
    bench_batch_eval_scaling,
    bench_clip_sampling,
    bench_event_traversal,
    bench_rotation_eval
);
criterion_main!(benches);
