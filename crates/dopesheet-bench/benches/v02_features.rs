//! Criterion benchmarks for Dopesheet v0.2 capabilities:
//! - Bezier curve simplification (`simplify_curve_bezier` on 100k keys)
//! - `CompiledQuatBatch` (`Squad` & `CubicHermite`) vs uncompiled `evaluate_quat_at`
//! - `CompiledGroupBatch` (independent vs shared-axis Euler -> Quat groups)
//! - Compact `.dsbin` v1 binary encode/decode vs `serde_json`
//! - `ShardedCurveBatch` multi-threaded Rayon scaling across 65,536 distinct tracks

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use dopesheet::binary::{decode_doc, encode_doc, encode_doc_into};
use dopesheet::curve::{
    AngleUnit, EulerOrder, Extrapolation, Interpolation, KeyTangent, QuatInterp, SimplifyMode,
    SimplifyOptions, normalize_quat, simplify_curve_bezier,
};
use dopesheet::eval::{
    BlendMode, CompiledCurveBatch, CompiledGroupBatch, CompiledQuatBatch, CurveEvalRequest,
    EvalCursor, GroupEvalRequest, QuatBlendMode, QuatEvalRequest, evaluate_quat_at,
};
use dopesheet::model::{ChannelGroup, CurveKey, CurveTrack, QuatTrack, TimelineDoc, TrackKind};
use dopesheet::parallel::ShardedCurveBatch;
use dopesheet::time::{Tick, TickReal};
use dopesheet::{DocId, TrackId};
use dopesheet_bench::{SEC, build_dense_curve_track};

fn build_quat_track(key_count: usize, duration_secs: i64, interp: QuatInterp) -> QuatTrack {
    let mut track = QuatTrack::default();
    let total_ticks = i128::from(duration_secs.max(1)) * i128::from(SEC);
    let denom = key_count.saturating_sub(1).max(1) as i128;
    for i in 0..key_count {
        let tick = Tick(((total_ticks * i as i128) / denom) as i64);
        let a = (i as f64) * 0.17;
        let q = normalize_quat([
            (a * 0.7).sin() * 0.4,
            (a * 1.1).cos() * 0.35,
            (a * 0.5).sin() * 0.25,
            0.85,
        ])
        .unwrap();
        if interp == QuatInterp::CubicHermite {
            let tangent = [
                (a * 0.7).cos() * 0.05,
                -(a * 1.1).sin() * 0.05,
                (a * 0.5).cos() * 0.03,
                -0.02,
            ];
            track.insert_hermite_key(tick, q, tangent, tangent).unwrap();
        } else {
            track.insert_key(tick, q, interp).unwrap();
        }
    }
    track
}

fn bench_curve_simplification(c: &mut Criterion) {
    let mut group = c.benchmark_group("v02/curve_process");
    let dense = build_dense_curve_track(100_000, 100, Extrapolation::Hold);
    let keys: Vec<CurveKey> = dense
        .times()
        .iter()
        .zip(dense.values())
        .zip(dense.tangents())
        .map(|((&tick, &value), &tangent)| CurveKey::new(tick, value, tangent))
        .collect();
    group.throughput(Throughput::Elements(keys.len() as u64));

    group.bench_function("simplify_bezier_standard_third_100k", |b| {
        let opts = SimplifyOptions {
            max_error: 0.01,
            mode: SimplifyMode::StandardThird,
            preserve_discontinuities: true,
            max_split_budget: None,
        };
        b.iter(|| black_box(simplify_curve_bezier(black_box(&keys), &[], opts).unwrap()));
    });

    group.bench_function("simplify_bezier_free_weighted_100k", |b| {
        let opts = SimplifyOptions {
            max_error: 0.01,
            mode: SimplifyMode::FreeWeighted,
            preserve_discontinuities: true,
            max_split_budget: None,
        };
        b.iter(|| black_box(simplify_curve_bezier(black_box(&keys), &[], opts).unwrap()));
    });

    group.finish();
}

fn bench_compiled_quat_batch(c: &mut Criterion) {
    let mut group = c.benchmark_group("v02/eval_rotation");
    let count = 1_024_usize;
    group.throughput(Throughput::Elements(count as u64));

    for (label, interp) in [
        ("squad_1024", QuatInterp::Squad),
        ("cubic_hermite_1024", QuatInterp::CubicHermite),
    ] {
        let mut doc = TimelineDoc::new(DocId(10));
        let mut tracks = Vec::with_capacity(count);
        let mut reqs = Vec::with_capacity(count);
        for i in 0..count {
            let t = doc
                .add_track(None, TrackKind::Quat(build_quat_track(32, 10, interp)))
                .unwrap();
            tracks.push(t);
            reqs.push(QuatEvalRequest {
                track: t,
                slot: i,
                weight: 1.0,
                blend: QuatBlendMode::Override,
            });
        }

        let mut compiled = CompiledQuatBatch::new();
        compiled.compile_into(&doc, &reqs).unwrap();
        let mut out = vec![[0.0, 0.0, 0.0, 1.0]; count];

        group.bench_function(BenchmarkId::new("compiled_quat_batch", label), |b| {
            let mut tick = 0_i64;
            let step = SEC / 60;
            b.iter(|| {
                tick = (tick + step) % (10 * SEC);
                compiled
                    .evaluate(&doc, TickReal::from_tick(Tick(tick)), &mut out)
                    .unwrap();
                black_box(out[0])
            });
        });

        group.bench_function(BenchmarkId::new("uncompiled_quat_cursors", label), |b| {
            let mut cursors: Vec<EvalCursor> = (0..count).map(|_| EvalCursor::new()).collect();
            let mut tick = 0_i64;
            let step = SEC / 60;
            b.iter(|| {
                tick = (tick + step) % (10 * SEC);
                let time = TickReal::from_tick(Tick(tick));
                for ((&track, cursor), slot) in
                    tracks.iter().zip(cursors.iter_mut()).zip(out.iter_mut())
                {
                    *slot = evaluate_quat_at(&doc, track, time, Some(cursor)).unwrap();
                }
                black_box(out[0])
            });
        });
    }

    group.finish();
}

fn bench_compiled_group_batch(c: &mut Criterion) {
    let mut group = c.benchmark_group("v02/eval_group");
    let group_count = 1_024_usize;
    group.throughput(Throughput::Elements(group_count as u64));

    // Independent axes: 3,072 unique scalar curves -> 1,024 Euler->Quat groups.
    {
        let mut doc = TimelineDoc::new(DocId(20));
        let mut reqs = Vec::with_capacity(group_count);
        for _ in 0..group_count {
            let axis_x = doc
                .add_track(
                    None,
                    TrackKind::Curve(build_dense_curve_track(32, 10, Extrapolation::Hold)),
                )
                .unwrap();
            let axis_y = doc
                .add_track(
                    None,
                    TrackKind::Curve(build_dense_curve_track(32, 10, Extrapolation::Hold)),
                )
                .unwrap();
            let axis_z = doc
                .add_track(
                    None,
                    TrackKind::Curve(build_dense_curve_track(32, 10, Extrapolation::Hold)),
                )
                .unwrap();
            let euler_group = doc
                .add_channel_group(ChannelGroup::Euler {
                    tracks: [axis_x, axis_y, axis_z],
                    order: EulerOrder::Zyx,
                    unit: AngleUnit::Degrees,
                })
                .unwrap();
            reqs.push(GroupEvalRequest::new(euler_group));
        }

        let mut batch = CompiledGroupBatch::new();
        batch.compile_into(&doc, &reqs).unwrap();
        let mut out = vec![0.0; batch.output_len()];
        group.bench_function("compiled_1024_euler_independent_3072_axes", |b| {
            let mut tick = 0_i64;
            let step = SEC / 60;
            b.iter(|| {
                tick = (tick + step) % (10 * SEC);
                batch
                    .evaluate_flat(&doc, TickReal::from_tick(Tick(tick)), &mut out)
                    .unwrap();
                black_box(out[0])
            });
        });
    }

    // Shared axes: 64 unique scalar curves deduplicated across 1,024 Euler->Quat groups.
    {
        let mut doc = TimelineDoc::new(DocId(21));
        let mut axes = Vec::with_capacity(64);
        for _ in 0..64 {
            axes.push(
                doc.add_track(
                    None,
                    TrackKind::Curve(build_dense_curve_track(32, 10, Extrapolation::Hold)),
                )
                .unwrap(),
            );
        }
        let mut reqs = Vec::with_capacity(group_count);
        for i in 0..group_count {
            let g = doc
                .add_channel_group(ChannelGroup::Euler {
                    tracks: [
                        axes[(i * 3) % 64],
                        axes[(i * 3 + 1) % 64],
                        axes[(i * 3 + 2) % 64],
                    ],
                    order: EulerOrder::Zyx,
                    unit: AngleUnit::Degrees,
                })
                .unwrap();
            reqs.push(GroupEvalRequest::new(g));
        }

        let mut batch = CompiledGroupBatch::new();
        batch.compile_into(&doc, &reqs).unwrap();
        let mut out = vec![0.0; batch.output_len()];
        group.bench_function("compiled_1024_euler_shared_64_axes", |b| {
            let mut tick = 0_i64;
            let step = SEC / 60;
            b.iter(|| {
                tick = (tick + step) % (10 * SEC);
                batch
                    .evaluate_flat(&doc, TickReal::from_tick(Tick(tick)), &mut out)
                    .unwrap();
                black_box(out[0])
            });
        });
    }

    group.finish();
}

fn bench_dsbin_vs_json(c: &mut Criterion) {
    let mut group = c.benchmark_group("v02/binary_dsbin");

    for key_count in [10_000_usize, 100_000] {
        let mut doc = TimelineDoc::new(DocId(30));
        doc.add_track(
            None,
            TrackKind::Curve(build_dense_curve_track(key_count, 100, Extrapolation::Hold)),
        )
        .unwrap();

        let dsbin_bytes = encode_doc(&doc).unwrap();
        let json_bytes = serde_json::to_vec(&doc).unwrap();
        eprintln!(
            "[size] {key_count} keys: dsbin = {} B, serde_json = {} B ({:.2}x smaller)",
            dsbin_bytes.len(),
            json_bytes.len(),
            json_bytes.len() as f64 / dsbin_bytes.len() as f64
        );

        group.throughput(Throughput::Bytes(dsbin_bytes.len() as u64));
        group.bench_with_input(
            BenchmarkId::new("dsbin_encode_reuse", key_count),
            &key_count,
            |b, _| {
                let mut buf = Vec::with_capacity(dsbin_bytes.len());
                b.iter(|| {
                    encode_doc_into(&doc, &mut buf).unwrap();
                    black_box(buf.len())
                });
            },
        );
        group.bench_with_input(
            BenchmarkId::new("dsbin_decode_validated", key_count),
            &key_count,
            |b, _| {
                b.iter(|| black_box(decode_doc(black_box(&dsbin_bytes)).unwrap()));
            },
        );

        group.throughput(Throughput::Bytes(json_bytes.len() as u64));
        group.bench_with_input(
            BenchmarkId::new("serde_json_encode", key_count),
            &key_count,
            |b, _| {
                b.iter(|| black_box(serde_json::to_vec(black_box(&doc)).unwrap()));
            },
        );
        group.bench_with_input(
            BenchmarkId::new("serde_json_decode_validated", key_count),
            &key_count,
            |b, _| {
                b.iter(|| {
                    let restored: TimelineDoc =
                        serde_json::from_slice(black_box(&json_bytes)).unwrap();
                    black_box(restored.history_head())
                });
            },
        );
    }

    group.finish();
}

fn bench_sharded_parallel(c: &mut Criterion) {
    let mut group = c.benchmark_group("v02/parallel_sharded");
    let track_count = 65_536_usize;
    group.throughput(Throughput::Elements(track_count as u64));

    let mut doc = TimelineDoc::new(DocId(40));
    let mut requests = Vec::with_capacity(track_count);
    let linear = KeyTangent {
        interpolation: Interpolation::CubicBezier,
        ..KeyTangent::default()
    };
    for i in 0..track_count {
        let mut curve = CurveTrack::default();
        for k in 0..8_i64 {
            let v = ((i as f64) * 0.013 + (k as f64) * 0.7).sin();
            curve
                .insert_key(CurveKey::new(Tick(k * SEC), v, linear))
                .unwrap();
        }
        let track: TrackId = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        requests.push(CurveEvalRequest {
            track,
            slot: i,
            weight: 1.0,
            blend: BlendMode::Override,
        });
    }

    let base = vec![0.0_f64; track_count];
    let mut out = vec![0.0_f64; track_count];

    // Single-threaded CompiledCurveBatch baseline on 65,536 distinct tracks.
    let mut serial = CompiledCurveBatch::new();
    serial.compile(&doc, &requests, track_count).unwrap();
    group.bench_function("serial_compiled_65536_distinct", |b| {
        let mut tick = 0_i64;
        let step = SEC / 60;
        b.iter(|| {
            tick = (tick + step) % (7 * SEC);
            serial
                .evaluate(&doc, TickReal::from_tick(Tick(tick)), &base, &mut out)
                .unwrap();
            black_box(out[0])
        });
    });

    for shards in [4_usize, 8, 16] {
        let mut sharded = ShardedCurveBatch::compile(&doc, &requests, shards).unwrap();
        // Warm Rayon global thread pool & span caches before timing.
        sharded
            .evaluate(&doc, TickReal::from_tick(Tick(SEC / 2)), &base, &mut out)
            .unwrap();
        group.bench_with_input(
            BenchmarkId::new("sharded_65536_distinct", shards),
            &shards,
            |b, _| {
                let mut tick = 0_i64;
                let step = SEC / 60;
                b.iter(|| {
                    tick = (tick + step) % (7 * SEC);
                    sharded
                        .evaluate(&doc, TickReal::from_tick(Tick(tick)), &base, &mut out)
                        .unwrap();
                    black_box(out[0])
                });
            },
        );
    }

    group.finish();
}

criterion_group!(
    benches,
    bench_curve_simplification,
    bench_compiled_quat_batch,
    bench_compiled_group_batch,
    bench_dsbin_vs_json,
    bench_sharded_parallel,
);
criterion_main!(benches);
