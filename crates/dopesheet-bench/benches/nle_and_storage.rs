//! Criterion benchmarks for two-phase NLE solvers (`Trim`, `Roll`, `Split`, `Ripple` + `AutoSplit`),
//! atomic transactions & Undo/Redo history, validated JSON persistence, and OTIO round-trips.

#![forbid(unsafe_code)]

use std::hint::black_box;

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use dopesheet::DocId;
use dopesheet::curve::Extrapolation;
use dopesheet::model::{TimelineDoc, TrackKind};
use dopesheet::nle::{
    MarkerRipplePolicy, RippleOptions, SpanningClipPolicy, TrimEdge, plan_ripple, plan_roll,
    plan_split, plan_trim, ripple_feasibility, roll_feasibility, trim_feasibility,
};
use dopesheet::otio::{export_otio_json, import_otio_json};
use dopesheet::time::Tick;
use dopesheet::transaction::{EditDelta, EditOp, HistoryStack, apply_delta};
use dopesheet_bench::{
    SEC, build_clip_scene, build_dense_curve_track, build_nle_ripple_scene, build_studio_scene,
};

fn bench_nle_solvers(c: &mut Criterion) {
    let mut group = c.benchmark_group("nle/solvers");

    // 1. Trim & Roll with crossfades and curve warp
    let (doc_clips, _, clip_ids, _) = build_clip_scene(200, true, true);
    let mid_clip = clip_ids[100];
    let next_clip = clip_ids[101];
    let warped_clip = clip_ids[100]; // curve-warped clip (i % 4 == 0)

    group.bench_function("trim_feasibility_and_plan_curve_warp", |b| {
        b.iter(|| {
            let feas = trim_feasibility(&doc_clips, warped_clip, TrimEdge::Tail).unwrap();
            let delta = feas.clamp_delta(SEC / 10);
            let plan = plan_trim(&doc_clips, warped_clip, TrimEdge::Tail, delta).unwrap();
            black_box(plan.into_inner().map_or(0, |p| p.delta.forward_ops.len()))
        });
    });

    group.bench_function("roll_feasibility_and_plan_crossfade", |b| {
        b.iter(|| {
            let feas = roll_feasibility(&doc_clips, mid_clip, next_clip).unwrap();
            let delta = feas.clamp_delta(SEC / 12);
            let plan = plan_roll(&doc_clips, mid_clip, next_clip, delta).unwrap();
            black_box(plan.into_inner().map_or(0, |p| p.delta.forward_ops.len()))
        });
    });

    group.bench_function("plan_split_preserving_smoothstep", |b| {
        let cut = Tick(doc_clips.clip(mid_clip).unwrap().start.0 + SEC / 2);
        b.iter(|| {
            let plan = plan_split(&doc_clips, mid_clip, cut).unwrap();
            black_box(plan.into_inner().unwrap().splits.len())
        });
    });

    // 2. Multi-track Ripple feasibility & plan scaling (AutoSplit + LinkGroups + Markers)
    let options = RippleOptions {
        spanning: SpanningClipPolicy::AutoSplit,
        markers: MarkerRipplePolicy::RippleAll,
        ..RippleOptions::default()
    };
    for clips_per_track in [20_usize, 100, 500] {
        let (doc, video, bgm, _, pivot) = build_nle_ripple_scene(clips_per_track);
        let tracks = [video, bgm];
        group.throughput(Throughput::Elements((clips_per_track * 2) as u64));

        group.bench_with_input(
            BenchmarkId::new("ripple_feasibility_autosplit", clips_per_track),
            &clips_per_track,
            |b, _| {
                b.iter(|| black_box(ripple_feasibility(&doc, &tracks, pivot, options).unwrap()));
            },
        );

        group.bench_with_input(
            BenchmarkId::new("ripple_plan_autosplit", clips_per_track),
            &clips_per_track,
            |b, _| {
                b.iter(|| {
                    let plan = plan_ripple(&doc, &tracks, pivot, SEC / 4, options).unwrap();
                    black_box(plan.into_inner().map_or(0, |p| p.delta.forward_ops.len()))
                });
            },
        );
    }

    group.finish();
}

fn bench_transactions_and_history(c: &mut Criterion) {
    let mut group = c.benchmark_group("transaction/apply_undo_redo");

    let mut doc = TimelineDoc::new(DocId(70));
    let track = doc
        .add_track(
            None,
            TrackKind::Curve(build_dense_curve_track(1_000, 10, Extrapolation::Hold)),
        )
        .unwrap();
    let target_key = doc.curve_track(track).unwrap().dense_to_key()[500];
    let mut history = HistoryStack::new(64);
    let mut toggle = false;

    group.bench_function("single_key_apply_undo_redo_on_1k_curve", |b| {
        b.iter(|| {
            toggle = !toggle;
            let mut updated = doc.curve_track(track).unwrap().key(target_key).unwrap();
            updated.value = if toggle { 1.25 } else { -1.25 };
            let delta = EditDelta::new(
                &doc,
                vec![EditOp::UpdateCurveKey {
                    track,
                    id: target_key,
                    key: updated,
                }],
            );
            let applied = apply_delta(&mut doc, &delta)
                .unwrap()
                .into_inner()
                .expect("fixture publishes an edit");
            history.record(applied, "nudge").unwrap();
            history.undo(&mut doc).unwrap();
            history.redo(&mut doc).unwrap();
            black_box(doc.history_head())
        });
    });

    // Realistic heavy Studio document (100k-key mocap track + F-Curves + crossfaded clips + markers):
    // editing a single key on the hero curve must stay O(dirty) without cloning the 100k mocap track.
    let mut studio = build_studio_scene(100_000);
    let mut studio_history = HistoryStack::new(64);
    let mut studio_toggle = false;
    group.bench_function("single_key_apply_undo_redo_on_100k_studio_doc", |b| {
        b.iter(|| {
            studio_toggle = !studio_toggle;
            let mut updated = studio
                .doc
                .curve_track(studio.hero_curve)
                .unwrap()
                .key(studio.hero_key)
                .unwrap();
            updated.value = if studio_toggle { 0.75 } else { -0.75 };
            let delta = EditDelta::new(
                &studio.doc,
                vec![EditOp::UpdateCurveKey {
                    track: studio.hero_curve,
                    id: studio.hero_key,
                    key: updated,
                }],
            );
            let applied = apply_delta(&mut studio.doc, &delta)
                .unwrap()
                .into_inner()
                .expect("fixture publishes an edit");
            studio_history.record(applied, "hero nudge").unwrap();
            studio_history.undo(&mut studio.doc).unwrap();
            studio_history.redo(&mut studio.doc).unwrap();
            black_box(studio.doc.history_head())
        });
    });

    let options = RippleOptions {
        spanning: SpanningClipPolicy::AutoSplit,
        markers: MarkerRipplePolicy::RippleAll,
        ..RippleOptions::default()
    };
    group.bench_function("nle_ripple_commit_undo_redo_200_clips", |b| {
        b.iter_batched(
            || {
                let (d, video, bgm, _, pivot) = build_nle_ripple_scene(100);
                let plan = plan_ripple(&d, &[video, bgm], pivot, SEC / 4, options).unwrap();
                (d, plan, HistoryStack::new(8))
            },
            |(mut d, plan, mut h)| {
                let applied = dopesheet::nle::apply_plan(&mut d, &plan.into_inner().unwrap())
                    .unwrap()
                    .into_inner()
                    .expect("fixture publishes an edit");
                h.record(applied, "ripple").unwrap();
                h.undo(&mut d).unwrap();
                h.redo(&mut d).unwrap();
                black_box(d.history_head())
            },
            BatchSize::SmallInput,
        );
    });

    group.finish();
}

fn bench_persistence_and_otio(c: &mut Criterion) {
    let mut group = c.benchmark_group("storage/serde_and_otio");

    for key_count in [1_000_usize, 10_000] {
        let mut doc = TimelineDoc::new(DocId(80));
        doc.add_track(
            None,
            TrackKind::Curve(build_dense_curve_track(key_count, 60, Extrapolation::Hold)),
        )
        .unwrap();
        let encoded = serde_json::to_string(&doc).unwrap();
        group.throughput(Throughput::Bytes(encoded.len() as u64));

        group.bench_with_input(
            BenchmarkId::new("serde_json_serialize", key_count),
            &doc,
            |b, doc| {
                b.iter(|| black_box(serde_json::to_string(doc).unwrap().len()));
            },
        );

        group.bench_with_input(
            BenchmarkId::new("serde_json_validated_deserialize", key_count),
            &encoded,
            |b, json| {
                b.iter(|| {
                    let restored: TimelineDoc = serde_json::from_str(json).unwrap();
                    black_box(restored.history_head())
                });
            },
        );
    }

    for clip_count in [50_usize, 250] {
        let (doc, _, _, _) = build_clip_scene(clip_count, true, false);
        let (otio_json, _) = export_otio_json(&doc).unwrap();
        group.throughput(Throughput::Elements(clip_count as u64));

        group.bench_with_input(
            BenchmarkId::new("otio_export_json", clip_count),
            &doc,
            |b, doc| {
                b.iter(|| black_box(export_otio_json(doc).unwrap().0.len()));
            },
        );

        group.bench_with_input(
            BenchmarkId::new("otio_import_json", clip_count),
            &otio_json,
            |b, json| {
                b.iter(|| black_box(import_otio_json(json, DocId(81)).unwrap().0.history_head()));
            },
        );
    }

    group.finish();
}

criterion_group!(
    benches,
    bench_nle_solvers,
    bench_transactions_and_history,
    bench_persistence_and_otio
);
criterion_main!(benches);
