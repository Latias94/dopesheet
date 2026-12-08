use alloc::vec;

use crate::curve::{EasingDir, EasingKind, EasingSpec, Interpolation, KeyTangent};
use crate::error::CoreError;
use crate::id::{DocId, PayloadId, SessionId, TrackId};
use crate::model::preview::{KeyCollisionPolicy, ReadView};
use crate::model::{
    Clip, ClipPlacementPolicy, ClipTrack, CurveKey, CurveTrack, Marker, MarkerTrack, TimelineDoc,
    TrackKind, TrackProperties, TransitionCurve, UnitTag,
};
use crate::time::{FLICKS_PER_SECOND, FrameRate, Tick, TickRange, TickReal};

use super::m4::DENSE_SPANS_PER_PX;
use super::{
    RetimeCageBounds, RippleGhostClip, SelectionRectPx, SnapGuide, SnapTargetKind,
    TimelineViewSnapshot, ViewMode, ViewOverlayInput, Viewport2D, VisibleCurveSegment,
    VisibleTrackKind, YAxisMode, build_view_snapshot,
};

fn sec(seconds: i64) -> Tick {
    Tick(seconds * FLICKS_PER_SECOND)
}

fn cubic_tangent(in_dt: f64, in_dv: f64, out_dt: f64, out_dv: f64) -> KeyTangent {
    KeyTangent {
        interpolation: Interpolation::CubicBezier,
        in_dt,
        in_dv,
        out_dt,
        out_dv,
        ..KeyTangent::default()
    }
}

fn linear_tangent() -> KeyTangent {
    KeyTangent {
        interpolation: Interpolation::Linear,
        ..KeyTangent::default()
    }
}

fn step_tangent() -> KeyTangent {
    KeyTangent {
        interpolation: Interpolation::Constant,
        ..KeyTangent::default()
    }
}

fn make_rich_scene() -> (TimelineDoc, TrackId, TrackId, TrackId, TrackId, TrackId) {
    let mut doc = TimelineDoc::new(DocId(42));
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    doc.set_track_properties(
        group,
        TrackProperties {
            name: "Rig".into(),
            ..TrackProperties::default()
        },
    )
    .unwrap();

    let mut curve_a = CurveTrack::default();
    let s = FLICKS_PER_SECOND as f64;
    curve_a
        .insert_key(CurveKey::new(
            sec(0),
            0.0,
            cubic_tangent(-0.3 * s, 0.0, 0.4 * s, 0.8),
        ))
        .unwrap();
    curve_a
        .insert_key(CurveKey::new(
            sec(2),
            1.0,
            cubic_tangent(-0.4 * s, -0.6, 0.3 * s, 0.2),
        ))
        .unwrap();
    curve_a
        .insert_key(CurveKey::new(sec(4), -0.5, linear_tangent()))
        .unwrap();
    let track_a = doc
        .add_track(Some(group), TrackKind::Curve(curve_a))
        .unwrap();
    doc.set_track_properties(
        track_a,
        TrackProperties {
            name: "Pos.X".into(),
            unit: UnitTag::Meters,
            ..TrackProperties::default()
        },
    )
    .unwrap();

    let mut curve_b = CurveTrack::default();
    curve_b
        .insert_key(CurveKey::new(
            sec(0),
            -20.0,
            KeyTangent {
                interpolation: Interpolation::Easing(EasingSpec {
                    kind: EasingKind::Back,
                    dir: EasingDir::Out,
                }),
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    curve_b
        .insert_key(CurveKey::new(sec(2), 90.0, step_tangent()))
        .unwrap();
    curve_b
        .insert_key(CurveKey::new(sec(4), 45.0, linear_tangent()))
        .unwrap();
    let track_b = doc
        .add_track(Some(group), TrackKind::Curve(curve_b))
        .unwrap();
    doc.set_track_properties(
        track_b,
        TrackProperties {
            name: "Rot.Z".into(),
            unit: UnitTag::Degrees,
            ..TrackProperties::default()
        },
    )
    .unwrap();

    let clip_track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let clip_a = Clip::new(
        TickRange::try_new(sec(0), sec(3)).unwrap(),
        Tick::ZERO,
        FrameRate::FPS_24,
        PayloadId(10),
    )
    .unwrap();
    let clip_b = Clip::new(
        TickRange::try_new(sec(2), sec(3)).unwrap(),
        Tick::ZERO,
        FrameRate::FPS_24,
        PayloadId(20),
    )
    .unwrap();
    let id_a = doc.add_clip(clip_track, clip_a).unwrap();
    let id_b = doc.add_clip(clip_track, clip_b).unwrap();
    let transition_id = doc.crossfade(clip_track, id_a, id_b).unwrap().id;
    doc.set_transition_curve(transition_id, TransitionCurve::SmoothStep)
        .unwrap();

    let marker_track = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    doc.add_marker(
        marker_track,
        Marker::new(
            TickRange::try_new(sec(1), Tick::ZERO).unwrap(),
            PayloadId(99),
            "Beat 1".into(),
        ),
    )
    .unwrap();

    (doc, group, track_a, track_b, clip_track, marker_track)
}

#[test]
fn split_view_projects_rows_summary_clips_crossfades_markers_and_overlays() {
    let (mut doc, group, track_a, track_b, clip_track, _marker_track) = make_rich_scene();
    let first_key_a = doc.curve_track(track_a).unwrap().dense_to_key()[0];
    let first_key_b = doc.curve_track(track_b).unwrap().dense_to_key()[0];
    let first_clip = doc.clip_track(clip_track).unwrap().clips()[0];

    let viewport = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: (FLICKS_PER_SECOND * 5) as f64,
        value_min: -2.0,
        value_max: 2.0,
        canvas_px: (1000.0, 500.0),
        mode: ViewMode::Split {
            split_ratio: 0.5,
            y_mode: YAxisMode::GroupedByUnit,
        },
        ..Viewport2D::default()
    };
    let selected_keys = [(track_a, first_key_a), (track_b, first_key_b)];
    let snap_guides = [SnapGuide {
        tick: sec(2),
        kind: SnapTargetKind::Key,
    }];
    let ghosts = [RippleGhostClip {
        track_id: clip_track,
        clip_id: first_clip,
        range: TickRange::try_new(sec(1), sec(3)).unwrap(),
    }];
    let overlay = ViewOverlayInput {
        selected_keys: &selected_keys,
        selected_clips: &[first_clip],
        playhead: TickReal::from_tick(sec(1)),
        loop_range: Some(TickRange::try_new(sec(1), sec(3)).unwrap()),
        snap_guides: &snap_guides,
        selection_rect: Some(SelectionRectPx {
            min_x: 10.0,
            min_y: 40.0,
            max_x: 200.0,
            max_y: 120.0,
        }),
        retime_cage: Some(RetimeCageBounds {
            min_tick: sec(0),
            max_tick: sec(4),
            pivot_tick: sec(2),
            min_val: Some(-0.5),
            max_val: Some(1.0),
        }),
        ripple_ghosts: &ghosts,
        ..ViewOverlayInput::default()
    };

    let mut snapshot = TimelineViewSnapshot::default();
    build_view_snapshot(
        &mut doc,
        ReadView::Committed,
        &viewport,
        &overlay,
        &mut snapshot,
    )
    .unwrap();

    let id = snapshot.identity.expect("snapshot identity stamped");
    assert_eq!(id.doc_id, DocId(42));
    assert_eq!(id.read_view, ReadView::Committed);
    assert_ne!(snapshot.ruler_ticks.len(), 0);
    assert_eq!(snapshot.visible_rows.len(), 5);
    assert_eq!(snapshot.visible_rows[0].kind, VisibleTrackKind::Group);
    assert_eq!(snapshot.visible_rows[0].track_id, group);

    // Group summary diamond at t=0 aggregates both child curves and marks all_selected=true.
    let summary_t0 = snapshot
        .summary_keys
        .iter()
        .find(|m| m.group_track_id == group && m.tick == sec(0))
        .expect("summary marker at t=0");
    assert_eq!(summary_t0.key_count, 2);
    assert!(summary_t0.all_selected);
    assert!(summary_t0.any_selected);

    assert_eq!(snapshot.clips.len(), 2);
    assert_eq!(snapshot.crossfades.len(), 1);
    assert_eq!(snapshot.crossfades[0].curve, TransitionCurve::SmoothStep);
    assert_eq!(snapshot.markers.len(), 1);
    assert!((snapshot.playhead_x_px - 200.0).abs() < 1e-3);
    assert!(snapshot.loop_range_x_px.is_some());
    assert_eq!(snapshot.snap_guides_px.len(), 1);
    assert!(snapshot.selection_rect.is_some());
    assert!(snapshot.retime_cage_px.is_some());
    assert_eq!(snapshot.ripple_ghosts_px.len(), 1);

    // Graph pane emits cubic, easing polyline, step, and linear segments + tangent handles.
    assert!(
        snapshot
            .curve_segments
            .iter()
            .any(|seg| matches!(seg, VisibleCurveSegment::CubicBezier { .. }))
    );
    assert!(
        snapshot
            .curve_segments
            .iter()
            .any(|seg| matches!(seg, VisibleCurveSegment::Polyline { .. }))
    );
    assert!(
        snapshot
            .curve_segments
            .iter()
            .any(|seg| matches!(seg, VisibleCurveSegment::Step { .. }))
    );
    assert_ne!(snapshot.polyline_points.len(), 0);
    assert_ne!(snapshot.tangent_handles.len(), 0);
}

#[test]
fn bezier_clipping_keeps_finite_pixel_coordinates_at_extreme_zoom_and_overshoot() {
    let mut doc = TimelineDoc::new(DocId(1));
    let mut curve = CurveTrack::default();
    let s = FLICKS_PER_SECOND as f64;
    // Huge overshoot in value and wide span zoomed to a tiny slice in the middle.
    curve
        .insert_key(CurveKey::new(
            sec(0),
            -1.0e5,
            cubic_tangent(-0.5 * s, 0.0, 4.0 * s, 2.0e6),
        ))
        .unwrap();
    curve
        .insert_key(CurveKey::new(
            sec(10),
            1.0e5,
            cubic_tangent(-4.0 * s, -2.0e6, 0.5 * s, 0.0),
        ))
        .unwrap();
    doc.add_track(None, TrackKind::Curve(curve)).unwrap();

    // Zoom into 1 millisecond near t=5s and a tight Y window.
    let viewport = Viewport2D {
        time_min: TickReal::from_tick(Tick(5 * FLICKS_PER_SECOND)),
        time_spanned: (FLICKS_PER_SECOND / 1000) as f64,
        value_min: -50.0,
        value_max: 50.0,
        canvas_px: (800.0, 400.0),
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        },
        ..Viewport2D::default()
    };
    let mut snapshot = TimelineViewSnapshot::default();
    build_view_snapshot(
        &mut doc,
        ReadView::Committed,
        &viewport,
        &ViewOverlayInput::default(),
        &mut snapshot,
    )
    .unwrap();

    assert_ne!(snapshot.curve_segments.len(), 0);
    for seg in &snapshot.curve_segments {
        match *seg {
            VisibleCurveSegment::CubicBezier { p0, p1, p2, p3, .. } => {
                for [x, y] in [p0, p1, p2, p3] {
                    assert!(x.is_finite() && y.is_finite(), "non-finite bezier point");
                    assert!(
                        (-1.0e4..=1.0e4).contains(&x) && (-1.0e4..=1.0e4).contains(&y),
                        "unclipped pixel coordinate ({x}, {y})"
                    );
                }
            }
            VisibleCurveSegment::Line { p0, p1, .. } => {
                for [x, y] in [p0, p1] {
                    assert!(x.is_finite() && y.is_finite());
                }
            }
            VisibleCurveSegment::Step { p0, p1, p2, .. } => {
                for [x, y] in [p0, p1, p2] {
                    assert!(x.is_finite() && y.is_finite());
                }
            }
            VisibleCurveSegment::Polyline {
                point_start,
                point_len,
                ..
            } => {
                for &[x, y] in &snapshot.polyline_points[point_start..point_start + point_len] {
                    assert!(x.is_finite() && y.is_finite());
                }
            }
        }
    }
}

#[test]
fn m4_octave_envelopes_preserve_extrema_and_are_stable_under_fractional_pan() {
    let mut doc = TimelineDoc::new(DocId(2));
    let mut dense = CurveTrack::default();
    // 10,000 keys across 10 seconds => 1,000 keys/s; at 1000 px width = 10 spans/px > DENSE_SPANS_PER_PX.
    let step = FLICKS_PER_SECOND / 1000;
    let spike_index = 4_321_usize;
    for i in 0..10_000_usize {
        let mut val = libm::sin(i as f64 * 0.05);
        if i == spike_index {
            val = 9.5;
        } else if i == spike_index + 1 {
            val = -8.5;
        }
        dense
            .insert_key(CurveKey::new(Tick(i as i64 * step), val, linear_tangent()))
            .unwrap();
    }
    const { assert!(10_000.0 / 1000.0 > DENSE_SPANS_PER_PX) };
    doc.add_track(None, TrackKind::Curve(dense)).unwrap();

    let mut viewport = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: (FLICKS_PER_SECOND * 10) as f64,
        value_min: -10.0,
        value_max: 10.0,
        canvas_px: (1000.0, 400.0),
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        },
        ..Viewport2D::default()
    };
    let mut snap_a = TimelineViewSnapshot::default();
    build_view_snapshot(
        &mut doc,
        ReadView::Committed,
        &viewport,
        &ViewOverlayInput::default(),
        &mut snap_a,
    )
    .unwrap();

    assert!(
        snap_a.curve_segments.len() <= 2,
        "dense interior should use M4 (only exterior tails in curve_segments)"
    );
    assert_ne!(snap_a.m4_strips.len(), 0);
    let strip = snap_a.m4_strips[0];
    let pts = &snap_a.m4_points[strip.point_start..strip.point_start + strip.point_len];
    assert!(pts.len() >= 100);
    // Monotonic x across the entire M4 strip.
    for pair in pts.windows(2) {
        assert!(
            pair[0][0] <= pair[1][0] + 1e-4,
            "M4 x must be chronological"
        );
    }
    // Both extreme spikes (+9.5 near top, -8.5 near bottom) must survive downsampling!
    let top_y = viewport.pane_y_ranges().graph.unwrap().0;
    let bot_y = viewport.pane_y_ranges().graph.unwrap().1;
    let expected_high_y = viewport.value_to_y_f64(9.5, f64::from(top_y), f64::from(bot_y - top_y));
    let expected_low_y = viewport.value_to_y_f64(-8.5, f64::from(top_y), f64::from(bot_y - top_y));
    let min_y = pts
        .iter()
        .map(|p| f64::from(p[1]))
        .fold(f64::INFINITY, f64::min);
    let max_y = pts
        .iter()
        .map(|p| f64::from(p[1]))
        .fold(f64::NEG_INFINITY, f64::max);
    assert!((min_y - expected_high_y).abs() < 1.0);
    assert!((max_y - expected_low_y).abs() < 1.0);

    // Pan by half a pixel: octave-locked bin edges preserve the exact same extrema Y values.
    viewport.pan_x(0.5).unwrap();
    let mut snap_b = TimelineViewSnapshot::default();
    build_view_snapshot(
        &mut doc,
        ReadView::Committed,
        &viewport,
        &ViewOverlayInput::default(),
        &mut snap_b,
    )
    .unwrap();
    let strip_b = snap_b.m4_strips[0];
    let pts_b = &snap_b.m4_points[strip_b.point_start..strip_b.point_start + strip_b.point_len];
    let min_y_b = pts_b
        .iter()
        .map(|p| f64::from(p[1]))
        .fold(f64::INFINITY, f64::min);
    let max_y_b = pts_b
        .iter()
        .map(|p| f64::from(p[1]))
        .fold(f64::NEG_INFINITY, f64::max);
    assert!((min_y_b - min_y).abs() < 1e-3);
    assert!((max_y_b - max_y).abs() < 1e-3);
}

#[test]
fn y_axis_modes_respect_raw_normalized_and_grouped_by_unit_heterogeneity() {
    let (mut doc, _group, _track_a, _track_b, _clips, _markers) = make_rich_scene();
    let mut viewport = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: (FLICKS_PER_SECOND * 5) as f64,
        value_min: -50.0,
        value_max: 100.0,
        canvas_px: (800.0, 400.0),
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::GroupedByUnit,
        },
        ..Viewport2D::default()
    };
    let mut snapshot = TimelineViewSnapshot::default();
    build_view_snapshot(
        &mut doc,
        ReadView::Committed,
        &viewport,
        &ViewOverlayInput::default(),
        &mut snapshot,
    )
    .unwrap();
    // Scene mixes Meters + Degrees => GroupedByUnit auto-normalizes into [-1, 1].
    assert_eq!(snapshot.y_axis_info.effective_mode, YAxisMode::Normalized);
    assert_eq!(snapshot.y_axis_info.unit, None);
    assert_eq!(snapshot.y_axis_info.normalization_ranges.len(), 2);

    // Explicit Raw keeps requested bounds.
    viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    build_view_snapshot(
        &mut doc,
        ReadView::Committed,
        &viewport,
        &ViewOverlayInput::default(),
        &mut snapshot,
    )
    .unwrap();
    assert_eq!(snapshot.y_axis_info.effective_mode, YAxisMode::Raw);
    assert!((snapshot.y_axis_info.min_label - (-50.0)).abs() < 1e-9);
    assert!((snapshot.y_axis_info.max_label - 100.0).abs() < 1e-9);
}

#[test]
fn stale_preview_lease_returns_error_and_leaves_snapshot_empty() {
    let (mut doc, _group, track_a, _track_b, _clips, _markers) = make_rich_scene();
    let lease = doc
        .begin_lease(
            SessionId(1),
            &[track_a],
            KeyCollisionPolicy::OverwriteExisting,
        )
        .unwrap();
    doc.cancel_lease(lease).unwrap();

    let mut snapshot = TimelineViewSnapshot::default();
    let viewport = Viewport2D::default();
    let err = build_view_snapshot(
        &mut doc,
        ReadView::Preview(lease),
        &viewport,
        &ViewOverlayInput::default(),
        &mut snapshot,
    )
    .unwrap_err();
    assert!(matches!(err, CoreError::InvalidLease { .. }));
    assert!(snapshot.identity.is_none());
    assert_eq!(snapshot.visible_rows.len(), 0);
    assert_eq!(snapshot.curve_segments.len(), 0);
}

#[test]
fn warmed_build_view_snapshot_allocates_zero_bytes_on_dense_split_view() {
    let (mut doc, _group, track_a, _track_b, _clips, _markers) = make_rich_scene();
    // Also add a dense 6,000-key mocap curve so M4 + cubic + easing + clips + markers + summary all run.
    let mut dense = CurveTrack::default();
    let step = FLICKS_PER_SECOND / 1000;
    for i in 0..6_000_usize {
        dense
            .insert_key(CurveKey::new(
                Tick(i as i64 * step),
                libm::sin(i as f64 * 0.08),
                linear_tangent(),
            ))
            .unwrap();
    }
    doc.add_track(None, TrackKind::Curve(dense)).unwrap();

    let key0 = doc.curve_track(track_a).unwrap().dense_to_key()[0];
    let lease = doc
        .begin_lease(
            SessionId(9),
            &[track_a],
            KeyCollisionPolicy::OverwriteExisting,
        )
        .unwrap();

    let mut viewport = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: (FLICKS_PER_SECOND * 5) as f64,
        value_min: -2.0,
        value_max: 2.0,
        canvas_px: (1000.0, 600.0),
        mode: ViewMode::Split {
            split_ratio: 0.45,
            y_mode: YAxisMode::Raw,
        },
        ..Viewport2D::default()
    };
    let selected = vec![(track_a, key0)];
    let overlay = ViewOverlayInput {
        selected_keys: &selected,
        playhead: TickReal::from_tick(sec(1)),
        ..ViewOverlayInput::default()
    };
    let mut snapshot = TimelineViewSnapshot::default();

    // Warm up lazy M4 envelope cache + snapshot buffers across the pan trajectory.
    for step_idx in 0..4_i64 {
        doc.update_lease_curve(lease, track_a, |k| {
            let mut next = k.begin;
            if k.id == key0 {
                next.tick = Tick(k.begin.tick.0 + step_idx * 10_000);
                next.value = k.begin.value + 0.05 * step_idx as f64;
            }
            Ok(next)
        })
        .unwrap();
        build_view_snapshot(
            &mut doc,
            ReadView::Preview(lease),
            &viewport,
            &overlay,
            &mut snapshot,
        )
        .unwrap();
        viewport.pan_x(12.0).unwrap();
    }
    // Reset to warmed window and measure steady-state pan + live preview rebuilds.
    viewport.time_min = TickReal::ZERO;
    let allocs = allocation_counter::measure(|| {
        for step_idx in 0..8_i64 {
            doc.update_lease_curve(lease, track_a, |k| {
                let mut next = k.begin;
                if k.id == key0 {
                    next.tick = Tick(k.begin.tick.0 + step_idx * 5_000);
                    next.value = k.begin.value + 0.02 * step_idx as f64;
                }
                Ok(next)
            })
            .unwrap();
            build_view_snapshot(
                &mut doc,
                ReadView::Preview(lease),
                &viewport,
                &overlay,
                &mut snapshot,
            )
            .unwrap();
            viewport.pan_x(4.0).unwrap();
        }
    });
    assert_eq!(allocs.count_total, 0, "steady-state snapshot allocated");
    assert_eq!(
        allocs.bytes_total, 0,
        "steady-state snapshot allocated bytes"
    );
}

#[test]
fn graph_projects_cyclic_cycle_with_offset_and_ping_pong_extrapolation_zero_alloc() {
    use crate::curve::Extrapolation;

    for (mode, window_min, window_span) in [
        (Extrapolation::Cycle, 12_i64, 6.0_f64),
        (Extrapolation::CycleWithOffset, 12_i64, 16.0_f64),
        (Extrapolation::PingPong, 12_i64, 16.0_f64),
        (Extrapolation::PingPong, -18_i64, 16.0_f64),
    ] {
        let mut doc = TimelineDoc::new(DocId(500));
        let mut curve = CurveTrack::default();
        curve.pre_extrapolation = mode;
        curve.post_extrapolation = mode;
        curve
            .insert_key(CurveKey::new(
                Tick(0),
                0.0,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    out_dt: 3.0,
                    out_dv: 0.4,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
        curve
            .insert_key(CurveKey::new(
                Tick(10),
                1.0,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    in_dt: -3.0,
                    in_dv: -0.4,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
        let _track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

        let viewport = Viewport2D {
            time_min: Tick(window_min).into(),
            time_spanned: window_span,
            value_min: -3.0,
            value_max: 4.0,
            canvas_px: (600.0, 300.0),
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Normalized,
            },
            ..Viewport2D::default()
        };
        let overlay = ViewOverlayInput::default();
        let mut snapshot = TimelineViewSnapshot::default();
        build_view_snapshot(
            &mut doc,
            ReadView::Committed,
            &viewport,
            &overlay,
            &mut snapshot,
        )
        .unwrap();
        assert!(
            !snapshot.curve_segments.is_empty(),
            "mode {mode:?} in window [{window_min}, {}] must emit visible curve segments",
            window_min as f64 + window_span
        );

        let allocs = allocation_counter::measure(|| {
            for _ in 0..4 {
                build_view_snapshot(
                    &mut doc,
                    ReadView::Committed,
                    &viewport,
                    &overlay,
                    &mut snapshot,
                )
                .unwrap();
            }
        });
        assert_eq!(allocs.count_total, 0);
        assert_eq!(allocs.bytes_total, 0);
    }
}
