//! Criterion benchmarks for curve authoring, runtime evaluation,
//! timeline composition, storage, and sharded playback.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::hint::black_box;

use criterion::measurement::WallTime;
use criterion::{
    BatchSize, BenchmarkGroup, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main,
};
use dopesheet::binary::{decode_doc, encode_doc, encode_doc_into};
use dopesheet::curve::{
    BakeOptions, BakeStep, Extrapolation, Interpolation, KeyTangent, QuatInterp, SimplifyMode,
    SimplifyOptions, SmoothFilter, SmoothOptions, bake_curve, clean_redundant_keys, resample_curve,
    simplify_curve_bezier, smooth_curve,
};
use dopesheet::eval::{
    BlendMode, CompiledCurveBatch, CompiledGroupBatch, CompiledQuatBatch, CurveEvalRequest,
    EvalCursor, EvalInterval, EvalPolicy, SubSequenceBinding, SubSequenceConfig, SubSequenceRef,
    SubSequenceResolver, evaluate_curve_at, evaluate_quat_at, evaluate_subsequence_curves,
    sample_clips, sample_subsequence_clips, sample_subsequence_events, sample_warped_clip_events,
};
use dopesheet::interaction::{
    MirrorAxis, QuantizeGrid, SelectionSet, plan_breakdown_tween, plan_mirror_keys,
    plan_quantize_keys,
};
use dopesheet::model::preview::{KeyCollisionPolicy, ReadView};
use dopesheet::model::{
    Clip, ClipPlacementPolicy, ClipTrack, CurveKey, CurveTrack, DiscreteTrack, TimelineDoc,
    TrackKind, TransitionCurve,
};
use dopesheet::parallel::{ShardedCurveBatch, ShardedQuatBatch};
use dopesheet::time::{FrameRate, Tick, TickRange, TickReal};
use dopesheet::view::{TimelineViewSnapshot, ViewOverlayInput, build_view_snapshot};
use dopesheet::{DocId, PayloadId, TrackId};
use dopesheet_bench::{
    SEC, build_c2_curve_track, build_dense_curve_track, build_euler_batch_scene,
    build_layer_eval_scene, build_modified_curve_track, build_ping_pong_scene,
    build_preview_batch_scene, build_quat_batch_scene, build_soft_selection_drag,
    modified_curve_viewport,
};

fn bench_curve_process(c: &mut Criterion) {
    let mut group = c.benchmark_group("curve_process");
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

    let mut doc = TimelineDoc::new(DocId(12));
    let bake_track = doc.add_track(None, TrackKind::Curve(dense)).unwrap();
    let bake_options = BakeOptions::new(BakeStep::FrameRate(FrameRate::FPS_60));
    let samples = dopesheet::curve::estimate_bake_samples(
        &doc,
        bake_track,
        ReadView::Committed,
        bake_options,
    )
    .unwrap();
    group.throughput(Throughput::Elements(samples as u64));
    group.bench_function("bake_curve_100k_60fps", |b| {
        b.iter(|| {
            black_box(bake_curve(&doc, bake_track, ReadView::Committed, bake_options).unwrap())
        });
    });

    // Piecewise-linear ramps contain both redundant keys and corners to retain.
    let cleanup_input: Vec<_> = (0..100_000_i64)
        .map(|index| {
            let value = (index % 200).min(200 - index % 200);
            CurveKey::new(
                Tick(index * (SEC / 1000)),
                value as f64,
                KeyTangent {
                    interpolation: Interpolation::Linear,
                    ..KeyTangent::default()
                },
            )
        })
        .collect();
    group.throughput(Throughput::Elements(cleanup_input.len() as u64));
    group.bench_function("clean_redundant_keys_100k", |b| {
        b.iter(|| black_box(clean_redundant_keys(black_box(&cleanup_input), 1e-6).unwrap()));
    });

    let curve = build_c2_curve_track(10_000, 10);
    let resample_track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let resample_options = BakeOptions::new(BakeStep::FrameRate(FrameRate::FPS_24));
    let samples = dopesheet::curve::estimate_bake_samples(
        &doc,
        resample_track,
        ReadView::Committed,
        resample_options,
    )
    .unwrap();
    group.throughput(Throughput::Elements(samples as u64));
    group.bench_function("resample_curve_10k_to_24fps", |b| {
        b.iter(|| {
            black_box(
                resample_curve(&doc, resample_track, ReadView::Committed, resample_options)
                    .unwrap(),
            )
        });
    });

    let smooth_options = SmoothOptions {
        filter: SmoothFilter::Gaussian {
            sigma_ticks: (SEC / 500) as f64,
            radius_keys: 5,
        },
        pin_endpoints: true,
    };
    let curve = doc.curve_track(resample_track).unwrap();
    group.throughput(Throughput::Elements(curve.times().len() as u64));
    group.bench_function("smooth_curve_c2_chain_10k", |b| {
        b.iter(|| black_box(smooth_curve(black_box(curve), None, smooth_options).unwrap()));
    });

    let mut drag = build_soft_selection_drag();
    group.bench_function("soft_selection_live_drag_10k_keys", |b| {
        let mut offset = 3.0;
        b.iter(|| {
            offset = -offset;
            drag.update(black_box(offset));
        });
    });

    let mut bulk_doc = TimelineDoc::new(DocId(13));
    let mut tracks = Vec::with_capacity(100);
    let mut selection = SelectionSet::default();
    for _ in 0..100 {
        let curve = build_dense_curve_track(100, 10, Extrapolation::Hold);
        let track = bulk_doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        tracks.push(track);
        selection.keys.extend(
            bulk_doc
                .curve_track(track)
                .unwrap()
                .dense_to_key()
                .iter()
                .map(|&key| (track, key)),
        );
    }
    // All three authoring plans read the same original key layout.
    group.bench_function("bulk_ops_mirror_quantize_breakdown_10k", |b| {
        b.iter(|| {
            black_box(
                plan_mirror_keys(&bulk_doc, &selection, MirrorAxis::Time(Tick(5 * SEC))).unwrap(),
            );
            black_box(
                plan_quantize_keys(
                    &bulk_doc,
                    &selection,
                    QuantizeGrid::FrameRate(FrameRate::FPS_24),
                    KeyCollisionPolicy::Reject,
                )
                .unwrap(),
            );
            black_box(plan_breakdown_tween(&bulk_doc, &tracks, Tick(5 * SEC), 0.4, None).unwrap());
        });
    });

    group.finish();
}

fn bench_compiled_quat_batch(c: &mut Criterion) {
    let mut group = c.benchmark_group("eval_rotation");
    let count = 1_024_usize;
    group.throughput(Throughput::Elements(count as u64));

    for (label, interp) in [
        ("squad_1024", QuatInterp::Squad),
        ("cubic_hermite_1024", QuatInterp::CubicHermite),
    ] {
        let (doc, reqs) = build_quat_batch_scene(count, 32, 10, interp);

        let mut compiled = CompiledQuatBatch::new();
        compiled
            .compile_with_policy(&doc, &reqs, EvalPolicy::playback())
            .unwrap();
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
                for ((request, cursor), slot) in
                    reqs.iter().zip(cursors.iter_mut()).zip(out.iter_mut())
                {
                    *slot = evaluate_quat_at(&doc, request.track, time, Some(cursor)).unwrap();
                }
                black_box(out[0])
            });
        });
    }

    group.finish();
}

fn bench_compiled_group_batch(c: &mut Criterion) {
    let mut group = c.benchmark_group("eval_group");
    let group_count = 1_024_usize;
    group.throughput(Throughput::Elements(group_count as u64));

    for (label, shared_axes) in [
        ("compiled_1024_euler_independent_3072_axes", None),
        ("compiled_1024_euler_shared_64_axes", Some(64)),
    ] {
        let (doc, reqs) = build_euler_batch_scene(group_count, shared_axes);
        let mut batch = CompiledGroupBatch::new();
        batch
            .compile_with_policy(&doc, &reqs, EvalPolicy::playback())
            .unwrap();
        let mut out = vec![0.0; batch.output_len()];
        group.bench_function(label, |b| {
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

fn bench_modifiers_and_envelopes(c: &mut Criterion) {
    let mut group = c.benchmark_group("modifiers_and_envelopes");
    let mut doc = TimelineDoc::new(DocId(14));
    let track = doc
        .add_track(None, TrackKind::Curve(build_modified_curve_track(10_000)))
        .unwrap();
    group.throughput(Throughput::Elements(10_000));
    group.bench_function("eval_curve_with_modifier_stack_10k", |b| {
        let mut cursor = EvalCursor::new();
        b.iter(|| {
            for index in 0..10_000 {
                let time = Tick(index * (SEC / 1000)).into();
                black_box(evaluate_curve_at(&doc, track, time, Some(&mut cursor)).unwrap());
            }
        });
    });

    let dense = build_modified_curve_track(100_000);
    group.throughput(Throughput::Elements(100_000));
    group.bench_function("m4_envelope_cold_build_with_modifiers_100k", |b| {
        b.iter_batched_ref(
            || dense.clone(),
            |curve| {
                black_box(
                    curve
                        .query_range_bounds(Tick::ZERO, Tick(10 * SEC))
                        .unwrap(),
                )
            },
            BatchSize::PerIteration,
        );
    });

    let mut doc = TimelineDoc::new(DocId(15));
    doc.add_track(None, TrackKind::Curve(dense)).unwrap();
    let viewport = modified_curve_viewport();
    let overlay = ViewOverlayInput::default();
    let mut snapshot = TimelineViewSnapshot::default();
    let mut rebuild = || {
        build_view_snapshot(
            &mut doc,
            ReadView::Committed,
            &viewport,
            &overlay,
            &mut snapshot,
        )
        .unwrap();
        snapshot.polyline_points.len()
    };
    assert!(rebuild() > 0);
    group.bench_function("build_view_snapshot_with_modifiers_100k", |b| {
        b.iter(|| black_box(rebuild()));
    });
    group.finish();
}

fn bench_layers_loops_subseq(c: &mut Criterion) {
    let mut group = c.benchmark_group("layers_loops_subseq");
    let slot_count = 4096;
    let (doc, layers, base) = build_layer_eval_scene(slot_count);
    let mut compiled = CompiledCurveBatch::new();
    compiled
        .compile_layers_with_policy(&doc, &layers, EvalPolicy::playback())
        .unwrap();
    let mut out = vec![0.0; slot_count];
    group.throughput(Throughput::Elements(slot_count as u64));
    group.bench_function("compiled_layer_curve_batch_4096_animated_weights", |b| {
        let mut tick = 0;
        b.iter(|| {
            tick = (tick + SEC / 60) % (7 * SEC);
            compiled
                .evaluate(&doc, Tick(tick).into(), &base, &mut out)
                .unwrap();
            black_box(&out);
        });
    });

    let (doc, requests, base, lease) = build_preview_batch_scene(slot_count);
    compiled
        .compile_with_policy(&doc, &requests, slot_count, EvalPolicy::playback())
        .unwrap();
    group.bench_function(
        "compiled_curve_batch_evaluate_view_live_preview_4096",
        |b| {
            let mut tick = 0;
            b.iter(|| {
                tick = (tick + SEC / 60) % (7 * SEC);
                compiled
                    .evaluate_view(
                        &doc,
                        ReadView::Preview(lease),
                        Tick(tick).into(),
                        &base,
                        &mut out,
                    )
                    .unwrap();
                black_box(&out);
            });
        },
    );

    let loops = build_ping_pong_scene();
    let mut clips = Vec::with_capacity(2);
    group.throughput(Throughput::Elements(loops.sample_times.len() as u64));
    group.bench_function("sample_clips_pingpong_loop_1000", |b| {
        b.iter(|| {
            for &time in &loops.sample_times {
                sample_clips(&loops.doc, loops.clip_track, time, &mut clips).unwrap();
                black_box(&clips);
            }
        });
    });

    let mut events = Vec::new();
    let mut sample_events = || {
        sample_warped_clip_events(
            &loops.doc,
            loops.first_clip,
            loops.clip_interval,
            &loops.event_tracks,
            &mut events,
        )
        .unwrap();
        events.len()
    };
    assert!(sample_events() > 0);
    group.throughput(Throughput::Elements(50));
    group.bench_function("sample_events_unfolded_pingpong_loop_50_cycles", |b| {
        b.iter(|| black_box(sample_events()));
    });

    bench_nested_subsequences(&mut group);
    group.finish();
}

struct SequenceResolver<'a>(BTreeMap<SubSequenceRef, &'a TimelineDoc>);

impl SubSequenceResolver for SequenceResolver<'_> {
    fn resolve(&self, reference: SubSequenceRef) -> Option<&TimelineDoc> {
        self.0.get(&reference).copied()
    }
}

fn bench_nested_subsequences(group: &mut BenchmarkGroup<'_, WallTime>) {
    const DEPTH: usize = 4;
    let mut docs: [_; DEPTH + 1] =
        std::array::from_fn(|index| TimelineDoc::new(DocId(50 + index as u64)));
    let (parents, leaf) = docs.split_at_mut(DEPTH);
    let leaf = &mut leaf[0];
    let leaf_curve = leaf
        .add_track(
            None,
            TrackKind::Curve(build_dense_curve_track(128, 10, Extrapolation::Hold)),
        )
        .unwrap();
    let mut discrete = DiscreteTrack::default();
    for key in 1..=40 {
        discrete
            .insert_key(Tick(key * (SEC / 4)), PayloadId(key as u64))
            .unwrap();
    }
    leaf.add_track(None, TrackKind::Discrete(discrete)).unwrap();

    let clip = |start, duration, payload| {
        Clip::new(
            TickRange::try_new(Tick(start), Tick(duration)).unwrap(),
            Tick::ZERO,
            FrameRate::FPS_24,
            PayloadId(payload),
        )
        .unwrap()
    };
    for (depth, doc) in parents.iter_mut().enumerate() {
        let track = doc
            .add_track(
                None,
                TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
            )
            .unwrap();
        let left = doc.add_clip(track, clip(0, 6 * SEC, 1)).unwrap();
        if depth == 0 {
            let right = doc.add_clip(track, clip(4 * SEC, 6 * SEC, 2)).unwrap();
            let edge = doc.crossfade(track, left, right).unwrap().id;
            doc.set_transition_curve(edge, TransitionCurve::SmoothStep)
                .unwrap();
        }
    }
    let root = &docs[0];
    let root_tracks = root.root_tracks();
    let mut children: BTreeMap<_, _> = docs
        .windows(2)
        .map(|pair| {
            (
                SubSequenceRef {
                    scope_doc_id: pair[0].doc_id(),
                    target_key: PayloadId(1),
                },
                &pair[1],
            )
        })
        .collect();
    children.insert(
        SubSequenceRef {
            scope_doc_id: root.doc_id(),
            target_key: PayloadId(2),
        },
        &docs[1],
    );
    let resolver = SequenceResolver(children);
    let config = SubSequenceConfig {
        max_depth: DEPTH as u8,
    };
    let bindings = [SubSequenceBinding {
        child_track: leaf_curve,
        output_slot: 0,
    }];
    let crossfade_time = Tick(5 * SEC).into();
    let interval = EvalInterval {
        start: Tick(4 * SEC).into(),
        delta: Tick(2 * SEC).into(),
        ..EvalInterval::default()
    };
    let mut clips = Vec::new();
    let mut events = Vec::new();
    let mut out = [0.0];
    sample_subsequence_clips(
        root,
        &resolver,
        root_tracks,
        crossfade_time,
        config,
        &mut clips,
    )
    .unwrap();
    assert_eq!(
        clips.iter().filter(|sample| sample.depth == DEPTH).count(),
        2
    );
    sample_subsequence_events(root, &resolver, root_tracks, interval, config, &mut events).unwrap();
    assert!(events.iter().any(|hit| hit.depth == DEPTH));

    group.throughput(Throughput::Elements(1));
    group.bench_function(
        "subsequence_resolver_4_level_nested_crossfade_and_events",
        |b| {
            b.iter(|| {
                evaluate_subsequence_curves(
                    root,
                    &resolver,
                    root_tracks,
                    &bindings,
                    crossfade_time,
                    config,
                    &[0.0],
                    &mut out,
                )
                .unwrap();
                sample_subsequence_clips(
                    root,
                    &resolver,
                    root_tracks,
                    crossfade_time,
                    config,
                    &mut clips,
                )
                .unwrap();
                sample_subsequence_events(
                    root,
                    &resolver,
                    root_tracks,
                    interval,
                    config,
                    &mut events,
                )
                .unwrap();
                black_box((&out, &clips, &events));
            });
        },
    );
}

fn bench_dsbin_vs_json(c: &mut Criterion) {
    let mut group = c.benchmark_group("binary_dsbin");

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
                    black_box(restored.stamp())
                });
            },
        );
    }

    group.finish();
}

fn bench_sharded_parallel(c: &mut Criterion) {
    let mut group = c.benchmark_group("parallel_sharded");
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
    serial
        .compile_with_policy(&doc, &requests, track_count, EvalPolicy::playback())
        .unwrap();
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
        let mut sharded =
            ShardedCurveBatch::compile_with_policy(&doc, &requests, shards, EvalPolicy::playback())
                .unwrap();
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

    bench_sharded_quat(&mut group);
    group.finish();
}

fn bench_sharded_quat(group: &mut BenchmarkGroup<'_, WallTime>) {
    let track_count = 16_384;
    let (doc, requests) = build_quat_batch_scene(track_count, 8, 7, QuatInterp::Squad);
    let base = vec![[0.0, 0.0, 0.0, 1.0]; track_count];
    let mut out = base.clone();
    let mut serial = CompiledQuatBatch::new();
    serial
        .compile_with_policy(&doc, &requests, EvalPolicy::playback())
        .unwrap();

    group.throughput(Throughput::Elements(track_count as u64));
    group.bench_function("serial_compiled_quat_16384_distinct", |b| {
        let mut tick = 0;
        b.iter(|| {
            tick = (tick + SEC / 60) % (7 * SEC);
            serial.evaluate(&doc, Tick(tick).into(), &mut out).unwrap();
            black_box(&out);
        });
    });

    for shards in [4, 8, 16] {
        let mut sharded = ShardedQuatBatch::compile(&doc, &requests, shards).unwrap();
        // Warm Rayon global thread pool & span caches before timing.
        sharded
            .evaluate(&doc, Tick(SEC / 2).into(), &base, &mut out)
            .unwrap();
        group.bench_function(
            BenchmarkId::new("sharded_quat_16384_distinct", shards),
            |b| {
                let mut tick = 0;
                b.iter(|| {
                    tick = (tick + SEC / 60) % (7 * SEC);
                    sharded
                        .evaluate(&doc, Tick(tick).into(), &base, &mut out)
                        .unwrap();
                    black_box(&out);
                });
            },
        );
    }
}

criterion_group!(
    benches,
    bench_curve_process,
    bench_compiled_quat_batch,
    bench_compiled_group_batch,
    bench_modifiers_and_envelopes,
    bench_layers_loops_subseq,
    bench_dsbin_vs_json,
    bench_sharded_parallel,
);
criterion_main!(benches);
