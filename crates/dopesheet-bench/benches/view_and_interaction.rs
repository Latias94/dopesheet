//! Criterion benchmarks for lazy 4-ary M4 `CurveEnvelopeTree`, zero-allocation
//! `build_view_snapshot` across 100k-key mocap & cyclic extrapolation, live `PreviewWorkspace`
//! dragging, `DopesheetWorkspace` `LiveReflow`, and `HitTest`.

#![forbid(unsafe_code)]

use std::hint::black_box;

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use dopesheet::curve::Extrapolation;
use dopesheet::interaction::{HitTest, Modifiers, PointerButton, TimelineInput};
use dopesheet::model::preview::{KeyCollisionPolicy, ReadView};
use dopesheet::model::{TimelineDoc, TrackKind};
use dopesheet::nle::{MarkerRipplePolicy, RipplePreviewMode, SpanningClipPolicy};
use dopesheet::time::{Tick, TickReal};
use dopesheet::view::{
    DenseCurveOutput, TimelineViewSnapshot, ViewMode, ViewOverlayInput, Viewport2D, YAxisMode,
    build_view_snapshot,
};
use dopesheet::{DocId, DopesheetWorkspace, SessionId};
use dopesheet_bench::incremental::RawGraph;
use dopesheet_bench::{SEC, build_dense_curve_track, build_nle_ripple_scene, build_studio_scene};

fn bench_m4_envelope_pyramid(c: &mut Criterion) {
    let mut group = c.benchmark_group("view/m4_envelope_pyramid");

    for key_count in [10_000_usize, 100_000] {
        let curve = build_dense_curve_track(key_count, 10, Extrapolation::Hold);
        group.throughput(Throughput::Elements(key_count as u64));

        group.bench_with_input(
            BenchmarkId::new("cold_build_full_range", key_count),
            &key_count,
            |b, _| {
                b.iter_batched(
                    || {
                        let mut d = TimelineDoc::new(DocId(110));
                        let track = d.add_track(None, TrackKind::Curve(curve.clone())).unwrap();
                        (d, track)
                    },
                    |(mut d, track)| {
                        black_box(
                            d.query_curve_range_bounds(
                                track,
                                ReadView::Committed,
                                TickReal::ZERO,
                                Tick(10 * SEC).into(),
                            )
                            .unwrap(),
                        )
                    },
                    BatchSize::LargeInput,
                );
            },
        );

        let mut warm_doc = TimelineDoc::new(DocId(111));
        let warm_track = warm_doc
            .add_track(None, TrackKind::Curve(curve.clone()))
            .unwrap();
        warm_doc
            .query_curve_range_bounds(
                warm_track,
                ReadView::Committed,
                TickReal::ZERO,
                Tick(10 * SEC).into(),
            )
            .unwrap();
        group.bench_with_input(
            BenchmarkId::new("warm_cached_10pct_window", key_count),
            &key_count,
            |b, _| {
                let mut offset = 0_i64;
                b.iter(|| {
                    offset = (offset + SEC / 13) % (9 * SEC);
                    black_box(
                        warm_doc
                            .query_curve_range_bounds(
                                warm_track,
                                ReadView::Committed,
                                Tick(offset).into(),
                                Tick(offset + SEC).into(),
                            )
                            .unwrap(),
                    )
                });
            },
        );
    }

    group.finish();
}

fn bench_raw_graph(c: &mut Criterion) {
    let mut group = c.benchmark_group("view/graph_many_tracks_raw_y_cull");
    for percent in [0, 95] {
        let mut graph = RawGraph::many_tracks(percent);
        group.bench_function(format!("2000_tracks_{percent}pct_offscreen"), |b| {
            b.iter(|| {
                black_box(graph.rebuild());
            });
        });
    }
    group.finish();

    let mut group = c.benchmark_group("view/m4_envelope_100k");
    for output in [DenseCurveOutput::Envelope, DenseCurveOutput::Polyline] {
        let mut graph = RawGraph::mocap(output);
        group.bench_function(format!("{output:?}"), |b| {
            b.iter(|| {
                black_box(graph.rebuild());
            });
        });
    }
    group.finish();
}

fn bench_view_snapshot_projection(c: &mut Criterion) {
    let mut group = c.benchmark_group("view/build_view_snapshot");

    // 1. Flagship Studio Split scene with 100,000-key mocap across 3 zoom levels
    let mut studio = build_studio_scene(100_000);
    let overlay = ViewOverlayInput {
        playhead: TickReal::from_tick(Tick(3 * SEC)),
        ..ViewOverlayInput::default()
    };
    let mut snapshot = TimelineViewSnapshot::default();
    // Pre-warm envelope pyramid and snapshot vector capacities
    build_view_snapshot(
        &mut studio.doc,
        ReadView::Committed,
        &studio.viewport,
        &overlay,
        &mut snapshot,
    )
    .unwrap();

    for (label, span_ticks) in [
        ("studio_100k_split_10s_m4_pan", 10 * SEC),
        ("studio_100k_split_1s_m4_zoom", SEC),
        ("studio_100k_split_100ms_bezier_zoom", SEC / 10),
    ] {
        let mut vp = studio.viewport;
        vp.time_spanned = span_ticks as f64;
        // Warm for this zoom level
        build_view_snapshot(
            &mut studio.doc,
            ReadView::Committed,
            &vp,
            &overlay,
            &mut snapshot,
        )
        .unwrap();

        group.bench_function(label, |b| {
            let mut offset = 0_i64;
            let max_offset = (10 * SEC - span_ticks).max(SEC / 10);
            b.iter(|| {
                offset = (offset + SEC / 120) % max_offset;
                vp.time_min = TickReal::from_tick(Tick(offset));
                build_view_snapshot(
                    &mut studio.doc,
                    ReadView::Committed,
                    &vp,
                    &overlay,
                    &mut snapshot,
                )
                .unwrap();
                black_box(snapshot.curve_segments.len() + snapshot.m4_strips.len())
            });
        });
    }

    let mut session =
        dopesheet::interaction::TimelineSession::new(SessionId::next(), studio.viewport);
    session.sync_document(&mut studio.doc).unwrap();
    dopesheet::view::update_view_snapshot(&mut studio.doc, &session, &mut snapshot).unwrap();
    group.bench_function("update_view_snapshot_pure_playback_100k", |b| {
        let mut frame = 0;
        b.iter(|| {
            frame = (frame + 1) % 1200;
            session.playback_mut().seek(Tick(frame * SEC / 120).into());
            black_box(
                dopesheet::view::update_view_snapshot(&mut studio.doc, &session, &mut snapshot)
                    .unwrap(),
            );
            black_box(snapshot.playhead_x_px)
        });
    });
    // 2. GraphEditor modes: Raw vs Normalized vs Cyclic Extrapolation
    let mut cyclic_doc = TimelineDoc::new(DocId(115));
    let curve = build_dense_curve_track(32, 2, Extrapolation::PingPong);
    cyclic_doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let cyclic_vp = Viewport2D {
        time_min: Tick(10 * SEC).into(),
        time_spanned: (6 * SEC) as f64,
        canvas_px: (1200.0, 480.0),
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::Normalized,
        },
        ..Viewport2D::default()
    };
    let mut cyclic_snap = TimelineViewSnapshot::default();
    build_view_snapshot(
        &mut cyclic_doc,
        ReadView::Committed,
        &cyclic_vp,
        &overlay,
        &mut cyclic_snap,
    )
    .unwrap();
    group.bench_function("graph_ping_pong_extrapolated_3_cycles", |b| {
        b.iter(|| {
            build_view_snapshot(
                &mut cyclic_doc,
                ReadView::Committed,
                &cyclic_vp,
                &overlay,
                &mut cyclic_snap,
            )
            .unwrap();
            black_box(cyclic_snap.curve_segments.len())
        });
    });

    group.finish();
}

fn bench_live_preview_and_interaction(c: &mut Criterion) {
    let mut group = c.benchmark_group("interaction/live_and_hit_test");

    // 1. Live PreviewWorkspace curve drag + Split snapshot rebuild on 10k-key scene
    let mut studio = build_studio_scene(10_000);
    let lease = studio
        .doc
        .begin_lease(
            SessionId(1),
            &[studio.hero_curve],
            KeyCollisionPolicy::OverwriteExisting,
        )
        .unwrap();
    let overlay = ViewOverlayInput::default();
    let mut snapshot = TimelineViewSnapshot::default();
    build_view_snapshot(
        &mut studio.doc,
        ReadView::Preview(lease),
        &studio.viewport,
        &overlay,
        &mut snapshot,
    )
    .unwrap();

    group.bench_function("live_curve_drag_plus_10k_split_snapshot", |b| {
        let mut step = 0_i64;
        b.iter(|| {
            step = (step + 1) & 1023;
            studio
                .doc
                .update_lease_curve(lease, studio.hero_curve, |k| {
                    let mut next = k.begin;
                    if k.id == studio.hero_key {
                        next.tick = Tick(k.begin.tick.0 + step * 10_000);
                        next.value = k.begin.value + (step as f64) * 1e-3;
                    }
                    Ok(next)
                })
                .unwrap();
            build_view_snapshot(
                &mut studio.doc,
                ReadView::Preview(lease),
                &studio.viewport,
                &overlay,
                &mut snapshot,
            )
            .unwrap();
            black_box(snapshot.graph_keys.len())
        });
    });

    // 2. HitTest oracle on Split view (DopeSheet + Normalized GraphEditor)
    group.bench_function("hit_test_split_view_10k_mocap", |b| {
        let mut px = 120.0_f32;
        b.iter(|| {
            px = 120.0 + ((px - 120.0 + 37.0) % 900.0);
            let tester = HitTest::new(&studio.doc, &studio.viewport, ReadView::Committed, overlay);
            let dope = tester.hit_test((px, 120.0));
            let graph = tester.hit_test((px, 520.0));
            black_box((dope, graph))
        });
    });

    // 3. DopesheetWorkspace LiveReflow ripple drag + rebuild_snapshot on 100-clip timeline
    let (ripple_doc, video, bgm, _, _) = build_nle_ripple_scene(50);
    let vp = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: (40 * SEC) as f64,
        canvas_px: (1200.0, 480.0),
        mode: ViewMode::DopeSheet,
        ..Viewport2D::default()
    };
    let mut ws = DopesheetWorkspace::from_doc(ripple_doc, vp).unwrap();
    ws.session_mut().snap_config.enabled_time = false;
    ws.session_mut().ripple_options.preview = RipplePreviewMode::LiveReflow;
    ws.session_mut().ripple_options.spanning = SpanningClipPolicy::AutoSplit;
    ws.session_mut().ripple_options.markers = MarkerRipplePolicy::RippleAll;
    *ws.session_mut().ripple_tracks = vec![video, bgm];
    ws.rebuild_snapshot().unwrap();
    let target_bar = ws
        .snapshot()
        .clips
        .iter()
        .find(|c| c.track_id == video)
        .copied()
        .unwrap();
    let start_px = (
        f32::midpoint(target_bar.x0, target_bar.x1),
        target_bar.row_y + target_bar.height * 0.5,
    );
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    ws.dispatch_input(TimelineInput::PointerDown {
        button: PointerButton::Primary,
        pointer_px: start_px,
        modifiers: alt,
    })
    .unwrap();
    ws.dispatch_input(TimelineInput::PointerMove {
        pointer_px: (start_px.0 + 20.0, start_px.1),
        modifiers: alt,
    })
    .unwrap();
    ws.rebuild_snapshot().unwrap();

    group.bench_function("workspace_live_reflow_100_clips_move_plus_snapshot", |b| {
        let mut dx = 20.0_f32;
        b.iter(|| {
            dx = 15.0 + ((dx - 15.0 + 3.0) % 40.0);
            ws.dispatch_input(TimelineInput::PointerMove {
                pointer_px: (start_px.0 + dx, start_px.1),
                modifiers: alt,
            })
            .unwrap();
            let snap = ws.rebuild_snapshot().unwrap();
            black_box(snap.clips.len() + snap.markers.len())
        });
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_m4_envelope_pyramid,
    bench_raw_graph,
    bench_view_snapshot_projection,
    bench_live_preview_and_interaction
);
criterion_main!(benches);
