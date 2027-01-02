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

#[test]
fn track_filter_preserves_ancestors_of_visible_matches_and_direct_group_matches() {
    use crate::view::TrackFilter;

    let mut doc = TimelineDoc::new(DocId(74));
    let root = doc.add_track(None, TrackKind::Group).unwrap();
    let folder = doc.add_track(Some(root), TrackKind::Group).unwrap();
    let direct = doc.add_track(None, TrackKind::Group).unwrap();
    let clip_track = doc
        .add_track(Some(folder), TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let marker_track = doc
        .add_track(Some(folder), TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let empty = doc
        .add_track(Some(folder), TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    for track in [direct, clip_track, marker_track, empty] {
        doc.set_track_properties(
            track,
            TrackProperties {
                name: "BÉAT".into(),
                ..TrackProperties::default()
            },
        )
        .unwrap();
    }
    let range = TickRange::try_new(Tick(10), Tick(5)).unwrap();
    let clip = doc
        .add_clip(
            clip_track,
            Clip::new(range, Tick::ZERO, FrameRate::FPS_24, PayloadId(1)).unwrap(),
        )
        .unwrap();
    let marker = doc
        .add_marker(marker_track, Marker::new(range, PayloadId(2), "cue".into()))
        .unwrap();
    let mut filter = TrackFilter {
        name_query: "bÉat".into(),
        animated_only: true,
        selected_only: true,
        ..TrackFilter::default()
    };
    let viewport = Viewport2D::default();
    let mut snapshot = TimelineViewSnapshot::default();
    let mut rebuild = |filter: &TrackFilter, collapsed_tracks: &[TrackId]| {
        let overlay = ViewOverlayInput {
            track_filter: Some(filter),
            collapsed_tracks,
            selected_tracks: &[empty],
            selected_clips: &[clip],
            selected_markers: &[marker],
            ..ViewOverlayInput::default()
        };
        build_view_snapshot(
            &mut doc,
            ReadView::Committed,
            &viewport,
            &overlay,
            &mut snapshot,
        )
        .unwrap();
        snapshot
            .visible_rows
            .iter()
            .map(|row| (row.track_id, row.depth))
            .collect::<alloc::vec::Vec<_>>()
    };
    let collapsed = [folder];
    assert_eq!(
        rebuild(&filter, &[]),
        [(root, 0), (folder, 1), (clip_track, 2), (marker_track, 2)]
    );
    assert_eq!(rebuild(&filter, &collapsed), []);
    let name_only = TrackFilter {
        animated_only: false,
        selected_only: false,
        ..filter.clone()
    };
    assert_eq!(rebuild(&name_only, &collapsed), [(direct, 0)]);
    filter.name_query = "béat".into();
    assert_eq!(rebuild(&filter, &[]), []);
}

#[test]
fn visible_media_segments_own_the_correct_side_of_loop_seams() {
    use crate::model::ClipLoopMode;
    use crate::view::VisibleClipMediaSegment;

    let mut doc = TimelineDoc::new(DocId(75));
    let track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut clip = Clip::new(
        TickRange::try_new(Tick(20), Tick(500)).unwrap(),
        Tick(1000),
        FrameRate::FPS_24,
        PayloadId(5),
    )
    .unwrap();
    clip.available_range = Some(TickRange::try_new(Tick(1000), Tick(100)).unwrap());
    let viewport = Viewport2D {
        time_min: TickReal::try_from_f64(69.5).unwrap(),
        time_spanned: 451.0,
        canvas_px: (451.0, 200.0),
        ..Viewport2D::default()
    };
    let mut snapshot = TimelineViewSnapshot::default();
    let segment = |(x0, x1), (start, end), lap, reversed| VisibleClipMediaSegment {
        x0,
        x1,
        source_start_tick: TickReal::try_from_f64(start).unwrap(),
        source_end_tick: TickReal::try_from_f64(end).unwrap(),
        lap,
        reversed,
    };
    for (mode, duration, expected) in [
        (
            ClipLoopMode::Loop,
            250,
            vec![
                segment((0.0, 50.5), (1049.5, 1100.0), 0, false),
                segment((50.5, 150.5), (1000.0, 1100.0), 1, false),
                segment((150.5, 200.5), (1000.0, 1050.0), 2, false),
            ],
        ),
        (
            ClipLoopMode::PingPong,
            500,
            vec![
                segment((0.0, 50.5), (1049.5, 1100.0), 0, false),
                segment((50.5, 150.5), (1100.0, 1000.0), 1, true),
                segment((150.5, 250.5), (1000.0, 1100.0), 2, false),
                segment((250.5, 350.5), (1100.0, 1000.0), 3, true),
                segment((350.5, 450.5), (1000.0, 1100.0), 4, false),
            ],
        ),
    ] {
        clip.loop_mode = mode;
        clip.duration = Tick(duration);
        let id = doc.add_clip(track, clip.clone()).unwrap();
        build_view_snapshot(
            &mut doc,
            ReadView::Committed,
            &viewport,
            &ViewOverlayInput::default(),
            &mut snapshot,
        )
        .unwrap();
        let bar = snapshot.clips[0];
        assert_eq!(
            (bar.clip_id, bar.payload, bar.loop_mode),
            (id, PayloadId(5), mode)
        );
        assert_eq!(snapshot.clip_media_segments(&bar), expected);
        doc.remove_clip(track, id).unwrap();
    }

    clip.loop_mode = ClipLoopMode::Loop;
    clip.available_range = Some(TickRange::try_new(Tick(1000), Tick(1)).unwrap());
    doc.add_clip(track, clip).unwrap();
    let overlay = ViewOverlayInput::default();
    build_view_snapshot(
        &mut doc,
        ReadView::Committed,
        &viewport,
        &overlay,
        &mut snapshot,
    )
    .unwrap();
    let allocations = allocation_counter::measure(|| {
        build_view_snapshot(
            &mut doc,
            ReadView::Committed,
            &viewport,
            &overlay,
            &mut snapshot,
        )
        .unwrap();
    });
    assert_eq!((allocations.count_total, allocations.bytes_total), (0, 0));
    let segments = snapshot.clip_media_segments(&snapshot.clips[0]);
    assert_eq!(segments.len(), 64);
    assert_eq!(
        segments[0],
        segment((0.0, 0.5), (1000.5, 1001.0), 49, false)
    );
    assert_eq!(
        segments[63],
        segment((62.5, 63.5), (1000.0, 1001.0), 112, false)
    );
}

#[test]
fn visible_media_map_handles_held_warp_and_reverse_seams() {
    use crate::ScalarCurveRef;
    use crate::model::{ClipLoopMode, ClipTimeWarp};

    let mut doc = TimelineDoc::new(DocId(76));
    let mut warp = CurveTrack::default();
    for (time, value, tangent) in [
        (10, 0.0, step_tangent()),
        (30, 200.0, linear_tangent()),
        (70, 0.0, linear_tangent()),
    ] {
        warp.insert_key(CurveKey::new(Tick(time), value, tangent))
            .unwrap();
    }
    let warp = doc.add_track(None, TrackKind::Curve(warp)).unwrap();
    let track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut clip = Clip::new(
        TickRange::try_new(Tick::ZERO, Tick(80)).unwrap(),
        Tick(1000),
        FrameRate::FPS_24,
        PayloadId(7),
    )
    .unwrap();
    clip.available_range = Some(TickRange::try_new(Tick(1000), Tick(100)).unwrap());
    clip.loop_mode = ClipLoopMode::Loop;
    clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
    doc.add_clip(track, clip).unwrap();
    let viewport = Viewport2D {
        time_spanned: 80.0,
        canvas_px: (80.0, 200.0),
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
    let media = snapshot.clip_media_segments(&snapshot.clips[0]);
    let spans: alloc::vec::Vec<_> = media
        .iter()
        .map(|segment| {
            (
                segment.x0,
                segment.x1,
                segment.source_start_tick.floor_tick().0,
                segment.source_end_tick.floor_tick().0,
                segment.lap,
                segment.reversed,
            )
        })
        .collect();
    assert_eq!(
        spans,
        [
            (0.0, 10.0, 1000, 1000, 0, false),
            (10.0, 30.0, 1000, 1000, 0, false),
            (30.0, 50.0, 1100, 1000, 1, true),
            (50.0, 70.0, 1100, 1000, 0, true),
            (70.0, 80.0, 1000, 1000, 0, false),
        ]
    );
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
    let snap_guides = [SnapGuide::new(sec(2), SnapTargetKind::Key)];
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
    let summary_t0 = snapshot
        .interaction
        .summary_selection(
            snapshot
                .summary_keys
                .iter()
                .position(|s| s == summary_t0)
                .unwrap(),
        )
        .unwrap();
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
    assert_ne!(snapshot.interaction.tangent_handles.len(), 0);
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

#[test]
fn projection_validation_is_shared_and_viewport_changes_are_atomic() {
    let mut doc = TimelineDoc::new(DocId(101));
    let mut snapshot = TimelineViewSnapshot::default();
    let mut session = crate::interaction::TimelineSession::new(SessionId(3), Viewport2D::default());
    let invalid: [fn(&mut Viewport2D); 17] = [
        |v| v.time_spanned = 0.0,
        |v| v.time_spanned = f64::MIN_POSITIVE,
        |v| v.time_min = Tick::MAX.into(),
        |v| v.time_spanned = f64::NAN,
        |v| {
            v.value_min = -f64::MAX;
            v.value_max = f64::MAX;
        },
        |v| v.value_max = v.value_min,
        |v| v.canvas_px.0 = f32::INFINITY,
        |v| v.canvas_px.1 = 0.0,
        |v| v.scroll_y_px = -1.0,
        |v| v.layout.row_height_px = 0.0,
        |v| v.layout.ruler_height_px = -0.1,
        |v| v.layout.header_width_px = f32::NAN,
        |v| {
            v.mode = ViewMode::Split {
                split_ratio: 0.0,
                y_mode: YAxisMode::Normalized,
            }
        },
        |v| {
            v.mode = ViewMode::Split {
                split_ratio: 0.09,
                y_mode: YAxisMode::Normalized,
            }
        },
        |v| {
            v.mode = ViewMode::Split {
                split_ratio: 0.91,
                y_mode: YAxisMode::Normalized,
            }
        },
        |v| {
            v.mode = ViewMode::Split {
                split_ratio: 1.0,
                y_mode: YAxisMode::Normalized,
            }
        },
        |v| {
            v.mode = ViewMode::Split {
                split_ratio: f32::NAN,
                y_mode: YAxisMode::Normalized,
            }
        },
    ];
    for set in invalid {
        let mut v = Viewport2D::default();
        set(&mut v);
        session.viewport = v;
        assert!(v.validate().is_err());
        assert_eq!(v.validate(), v.validate_for_projection());
        assert!(session.hit_test_point(&doc, (1.0, 1.0)).is_err());
        assert!(
            build_view_snapshot(
                &mut doc,
                ReadView::Committed,
                &v,
                &ViewOverlayInput::default(),
                &mut snapshot
            )
            .is_err()
        );
    }
    assert_eq!(
        Viewport2D::clamp_split_ratio(0.01),
        Viewport2D::MIN_SPLIT_RATIO
    );
    assert_eq!(
        Viewport2D::clamp_split_ratio(0.99),
        Viewport2D::MAX_SPLIT_RATIO
    );
    assert_eq!(Viewport2D::clamp_split_ratio(f32::NAN), 0.5);
    let mut v = Viewport2D {
        time_min: Tick(i64::MAX - 2).into(),
        time_spanned: 2.0,
        ..Viewport2D::default()
    };
    let old = v;
    assert!(v.pan_x(v.canvas_px.0).is_err());
    assert_eq!(old, v);
    assert!(v.zoom_y_at(1.0, 1.0, 0.0, 10.0, f64::NAN, 10.0).is_err());
    assert_eq!(old, v);
}

#[test]
fn row_axis_boundary_parity_and_anchored_layout_scaling() {
    use crate::view::RowLayoutConfig;
    use alloc::vec::Vec;
    let mut doc = TimelineDoc::new(DocId(102));
    let tracks: Vec<_> = (0..12)
        .map(|_| {
            doc.add_track(None, TrackKind::Curve(CurveTrack::default()))
                .unwrap()
        })
        .collect();
    let mut viewport = Viewport2D {
        canvas_px: (960.0, 480.0),
        scroll_y_px: 0.0,
        layout: RowLayoutConfig {
            row_height_px: 24.0,
            ruler_height_px: 28.0_f32.next_up(),
            header_width_px: 220.0,
            ..RowLayoutConfig::default()
        },
        ..Viewport2D::default()
    };
    let axis = viewport.row_axis().unwrap();
    let cached_session = crate::interaction::TimelineSession::new(SessionId(9), viewport);
    let hit_cached = cached_session.hit_test_point(&doc, (50.0, 100.0)).unwrap();
    let hit_standalone = crate::interaction::HitTest::new(
        &doc,
        &viewport,
        ReadView::Committed,
        ViewOverlayInput::default(),
    )
    .hit_test((50.0, 100.0));
    assert_eq!(hit_cached, hit_standalone);
    assert_eq!(axis.row_at_canvas_y(100.0, tracks.len()), Some(2));
    assert_eq!(
        hit_cached,
        crate::interaction::HitTarget::TrackRow { track: tracks[2] }
    );

    // Non-dyadic DPI scaling and anchored row height transitions preserve the anchor row.
    viewport.scroll_y_px = 72.0;
    let anchor_y = 200.0_f32;
    let before_row = (f64::from(viewport.scroll_y_px)
        + f64::from(anchor_y - viewport.layout.ruler_height_px))
        / f64::from(viewport.layout.row_height_px);
    viewport.set_row_height_anchored(48.0, anchor_y).unwrap();
    let after_row = (f64::from(viewport.scroll_y_px)
        + f64::from(anchor_y - viewport.layout.ruler_height_px))
        / f64::from(viewport.layout.row_height_px);
    assert!((before_row - after_row).abs() < 1e-5);

    let scaled = RowLayoutConfig::default().scaled(2.0).unwrap();
    assert_eq!(scaled.row_height_px, 48.0);
    assert_eq!(scaled.ruler_height_px, 56.0);
    assert!(RowLayoutConfig::default().scaled(0.0).is_err());
    assert!(crate::interaction::HitRadii::default().scaled(2.0).is_ok());
    assert!(
        crate::interaction::HitRadii::default()
            .scaled(f32::NAN)
            .is_err()
    );
}

#[test]
fn marquee_across_split_boundary_never_selects_offpane_clips() {
    use crate::interaction::{Modifiers, PointerButton, TimelineInput, TimelineSession};
    use crate::model::{Clip, ClipTrack};
    use crate::{FrameRate, PayloadId, TickRange};
    use alloc::vec::Vec;

    let mut doc = TimelineDoc::new(DocId(103));
    let mut clips = Vec::new();
    for i in 0..4 {
        let track = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let clip = doc
            .add_clip(
                track,
                Clip::new(
                    TickRange::try_new(Tick(FLICKS_PER_SECOND / 2), Tick(FLICKS_PER_SECOND / 2))
                        .unwrap(),
                    Tick::ZERO,
                    FrameRate::default(),
                    PayloadId(i + 1),
                )
                .unwrap(),
            )
            .unwrap();
        clips.push(clip);
    }
    // Ruler = 28px, canvas height = 488px -> body = 460px; split_ratio = 0.1 -> dopesheet = [28, 74).
    // Row 0: [28, 52), Row 1: [52, 76) (partially visible), Row 2: [76, 100) (completely below split!).
    let viewport = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: (FLICKS_PER_SECOND * 2) as f64,
        canvas_px: (960.0, 488.0),
        mode: ViewMode::Split {
            split_ratio: 0.1,
            y_mode: YAxisMode::Raw,
        },
        ..Viewport2D::default()
    };
    let mut session = TimelineSession::new(SessionId(10), viewport);
    session
        .handle_input(
            &mut doc,
            TimelineInput::PointerDown {
                button: PointerButton::Primary,
                pointer_px: (5.0, 40.0),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    session
        .handle_input(
            &mut doc,
            TimelineInput::PointerMove {
                pointer_px: (600.0, 95.0),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    assert!(session.selection.clips.contains(&clips[0]));
    assert!(session.selection.clips.contains(&clips[1]));
    assert!(
        !session.selection.clips.contains(&clips[2]),
        "row 2 clip outside dopesheet pane must never be marquee-selected"
    );
    assert!(!session.selection.clips.contains(&clips[3]));
}

#[test]
fn time_axis_matches_quantized_span_and_ruler_resolves_for_timebase() {
    let tiny = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: 1.5 * f64::from_bits(0x3BF0_0000_0000_0000), // 1.5 * 2^-64
        canvas_px: (960.0, 480.0),
        ..Viewport2D::default()
    };
    let axis = tiny.time_axis().unwrap();
    assert_eq!(tiny.px_per_tick(), axis.px_per_tick);

    let tb_24 = crate::Timebase {
        frame_rate: crate::FrameRate::FPS_24,
        ..crate::Timebase::default()
    };
    assert_eq!(
        crate::time::ruler::RulerMode::Smpte { drop_frame: true }.resolve_for_timebase(&tb_24),
        crate::time::ruler::RulerMode::Smpte { drop_frame: false }
    );
    let tb_ntsc = crate::Timebase {
        frame_rate: crate::FrameRate::NTSC_29_97,
        ..crate::Timebase::default()
    };
    assert_eq!(
        crate::time::ruler::RulerMode::Smpte { drop_frame: true }.resolve_for_timebase(&tb_ntsc),
        crate::time::ruler::RulerMode::Smpte { drop_frame: true }
    );
}

#[test]
fn all_core_budget_types_form_monotonic_meet_semilattices() {
    use crate::eval::SubSequenceBudgets;
    use crate::model::preview::PreviewLimits;
    use crate::transaction::{HistoryLimits, OversizedEntryPolicy};

    let h_a = HistoryLimits {
        max_entries: 50,
        max_bytes: 1024,
        oversized_entry: OversizedEntryPolicy::KeepNewest,
    };
    let h_b = HistoryLimits {
        max_entries: 100,
        max_bytes: 512,
        oversized_entry: OversizedEntryPolicy::DropAndReset,
    };
    let h_m = h_a.tighten(h_b);
    assert_eq!(h_m, h_b.tighten(h_a));
    assert_eq!(h_m, h_m.tighten(h_m));
    assert_eq!(
        h_m,
        HistoryLimits {
            max_entries: 50,
            max_bytes: 512,
            oversized_entry: OversizedEntryPolicy::DropAndReset,
        }
    );

    let p_a = PreviewLimits {
        max_mirror_bytes: 4096,
        auto_tangent_local_limit: 512,
    };
    let p_b = PreviewLimits {
        max_mirror_bytes: 8192,
        auto_tangent_local_limit: 128,
    };
    assert_eq!(p_a.tighten(p_b), p_b.tighten(p_a));
    assert_eq!(
        p_a.tighten(p_b),
        PreviewLimits {
            max_mirror_bytes: 4096,
            auto_tangent_local_limit: 128,
        }
    );

    let s_a = SubSequenceBudgets {
        max_depth: 4,
        max_slots: 100,
        max_nodes: 500,
        max_hits: 64,
        max_laps: 10,
        max_instances: 20,
        max_instructions: 1000,
    };
    let s_b = SubSequenceBudgets {
        max_depth: 8,
        max_slots: 50,
        max_nodes: 1000,
        max_hits: 32,
        max_laps: 20,
        max_instances: 10,
        max_instructions: 2000,
    };
    assert_eq!(s_a.tighten(s_b), s_b.tighten(s_a));
    assert_eq!(s_a.tighten(s_b).tighten(s_a), s_a.tighten(s_b));
    assert_eq!(
        s_a.tighten(s_b),
        SubSequenceBudgets {
            max_depth: 4,
            max_slots: 50,
            max_nodes: 500,
            max_hits: 32,
            max_laps: 10,
            max_instances: 10,
            max_instructions: 1000,
        }
    );

    #[cfg(feature = "binary")]
    {
        let d_a = crate::binary::DecodeLimits {
            max_input_bytes: 1000,
            max_tracks: 20,
            ..Default::default()
        };
        let d_b = crate::binary::DecodeLimits {
            max_input_bytes: 2000,
            max_tracks: 10,
            max_string_bytes: 64,
            ..Default::default()
        };
        assert_eq!(d_a.tighten(d_b), d_a.intersect(d_b));
        assert_eq!(d_a.tighten(d_b), d_b.tighten(d_a));
        assert_eq!(d_a.tighten(d_b).max_tracks, 10);
        assert_eq!(d_a.tighten(d_b).max_string_bytes, 64);
    }
}

mod wave2a;

mod wave2c {
    use super::*;
    use crate::ScalarCurveRef;
    use crate::curve::{CurveModifier, Extrapolation, QuatInterp, WaveBlend, WaveShape};
    use crate::interaction::TimelineSession;
    use crate::model::{
        ChannelGroup, ClipTimeWarp, DiscreteKind, DiscreteTrack, KeyframeType, PayloadMeta,
        PayloadMetaKey, QuatTrack, TrackFlags,
    };
    use crate::transaction::{EditDelta, EditOp, EditOutcome, apply_delta};
    use crate::view::{
        ClipMediaBounds, CurveIsolationMode, CurveVisualFlags, ExtrapolationVisibility,
        GhostCurveSnapshot, GraphSeriesKind, ProjectionDamage, QuatDiscontinuityKind,
        QuatGraphMode, RazorPreview, SegmentOriginFlags, TrackFilter,
        update_view_snapshot_detailed, update_view_snapshot_with_changes,
    };
    use core::f64::consts::PI;

    #[test]
    fn extrapolation_visibility_controls_standard_single_key_and_modified_curves() {
        let mut doc = TimelineDoc::new(DocId(801));

        // 1) Standard 2-key curve: pre = Hold, post = Cycle.
        let mut curve = CurveTrack::default();
        curve
            .insert_key(CurveKey::new(sec(1), 0.0, linear_tangent()))
            .unwrap();
        curve
            .insert_key(CurveKey::new(sec(2), 1.0, linear_tangent()))
            .unwrap();
        curve.pre_extrapolation = Extrapolation::Hold;
        curve.post_extrapolation = Extrapolation::Cycle;
        let t_std = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

        // 2) Single-key curve: pre = Hold, post = Hold.
        let mut single = CurveTrack::default();
        single
            .insert_key(CurveKey::new(sec(2), 0.5, linear_tangent()))
            .unwrap();
        let t_single = doc.add_track(None, TrackKind::Curve(single)).unwrap();

        // 3) Modified curve with pre = Hold, post = Hold.
        let mut modified = CurveTrack::default();
        modified
            .insert_key(CurveKey::new(sec(1), 0.0, linear_tangent()))
            .unwrap();
        modified
            .insert_key(CurveKey::new(sec(2), 1.0, linear_tangent()))
            .unwrap();
        modified
            .add_modifier(CurveModifier::Wave {
                shape: WaveShape::Sine,
                blend: WaveBlend::Additive,
                period_ticks: FLICKS_PER_SECOND as f64,
                amplitude: 0.25,
                phase: 0.0,
                offset: 0.0,
                range: None,
            })
            .unwrap();
        let t_mod = doc.add_track(None, TrackKind::Curve(modified)).unwrap();

        let mut vp = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: (FLICKS_PER_SECOND * 4) as f64,
            value_min: -2.0,
            value_max: 2.0,
            canvas_px: (800.0, 400.0),
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            ..Viewport2D::default()
        };
        let mut snap = TimelineViewSnapshot::default();
        let overlay = ViewOverlayInput::default();

        // Always: every exterior segment carries EXTRAPOLATED; single-key & modified emit exterior tails.
        vp.extrapolation_visibility = ExtrapolationVisibility::Always;
        build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snap).unwrap();
        let std_ext_always = snap
            .curve_segments_for_track(t_std)
            .iter()
            .filter(|s| s.origin().contains(SegmentOriginFlags::EXTRAPOLATED))
            .count();
        assert!(
            std_ext_always >= 2,
            "Always should project pre and post tails"
        );
        assert_ne!(snap.curve_segments_for_track(t_single), []);
        assert!(
            snap.curve_segments_for_track(t_single)
                .iter()
                .all(|s| s.origin().contains(SegmentOriginFlags::EXTRAPOLATED))
        );
        assert!(
            snap.curve_segments_for_track(t_mod)
                .iter()
                .any(|s| s.origin().contains(SegmentOriginFlags::EXTRAPOLATED))
        );

        // NonHoldOnly: drops Hold pre-tail on t_std, keeps Cycle post-tail; drops Hold single-key & Hold modified tails.
        vp.extrapolation_visibility = ExtrapolationVisibility::NonHoldOnly;
        build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snap).unwrap();
        let std_segs_non_hold = snap.curve_segments_for_track(t_std);
        let non_hold_ext: alloc::vec::Vec<_> = std_segs_non_hold
            .iter()
            .filter(|s| s.origin().contains(SegmentOriginFlags::EXTRAPOLATED))
            .collect();
        assert!(
            !non_hold_ext.is_empty(),
            "Cycle post-tail must remain visible"
        );
        assert!(
            non_hold_ext.len() < std_ext_always,
            "Hold pre-tail must be omitted"
        );
        assert_eq!(snap.curve_segments_for_track(t_single), []);
        assert!(
            snap.curve_segments_for_track(t_mod)
                .iter()
                .all(|s| !s.origin().contains(SegmentOriginFlags::EXTRAPOLATED))
        );

        // Hidden: zero extrapolated segments across all three curves.
        vp.extrapolation_visibility = ExtrapolationVisibility::Hidden;
        build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snap).unwrap();
        assert!(
            snap.curve_segments
                .iter()
                .all(|s| !s.origin().contains(SegmentOriginFlags::EXTRAPOLATED))
        );
        assert_eq!(snap.curve_segments_for_track(t_single), []);
        assert_ne!(snap.graph_keys_for_track(t_single), []);
        assert_ne!(snap.curve_segments_for_track(t_mod), []);
    }

    #[test]
    fn curve_flags_and_dim_unpinned_styles_toggle_zero_alloc_without_storage_rebase() {
        let mut doc = TimelineDoc::new(DocId(802));
        let mut make_curve = |v: f64| {
            let mut c = CurveTrack::default();
            c.insert_key(CurveKey::new(Tick::ZERO, v, linear_tangent()))
                .unwrap();
            c.insert_key(CurveKey::new(sec(2), v + 1.0, linear_tangent()))
                .unwrap();
            doc.add_track(None, TrackKind::Curve(c)).unwrap()
        };
        let t_pinned = make_curve(0.0);
        let _t_other = make_curve(1.0);
        let t_muted = make_curve(2.0);
        doc.set_track_properties(
            t_muted,
            TrackProperties {
                flags: TrackFlags::MUTE,
                ..Default::default()
            },
        )
        .unwrap();

        let mut session = TimelineSession::new(SessionId(802), Viewport2D::default());
        session.viewport.mode = ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        };
        session.viewport.value_min = -1.0;
        session.viewport.value_max = 4.0;
        session.pinned_curves.push(t_pinned);

        let mut snap = TimelineViewSnapshot::default();
        update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
        assert_eq!(snap.curve_flags.len(), 3);
        assert!(snap.curve_flags(0).contains(CurveVisualFlags::PINNED));
        assert!(
            !snap
                .curve_flags(1)
                .contains(CurveVisualFlags::ISOLATION_DIMMED)
        );
        assert!(snap.curve_flags(2).contains(CurveVisualFlags::MUTED));

        // Warm once with DimUnpinned -> Off, then measure Off <-> DimUnpinned at 0 B!
        session.curve_isolation = CurveIsolationMode::DimUnpinned;
        update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
        assert!(
            snap.curve_flags(1)
                .contains(CurveVisualFlags::ISOLATION_DIMMED)
        );
        assert!(
            !snap
                .curve_flags(0)
                .contains(CurveVisualFlags::ISOLATION_DIMMED)
        );

        let storage_before = snap.layer_revisions.storage;
        let curves_before = snap.layer_revisions.curves;
        session.curve_isolation = CurveIsolationMode::Off;
        let allocs_off = allocation_counter::measure(|| {
            let update = update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
            assert!(!update.full_rebuild);
            assert!(update.damage.contains(&ProjectionDamage::Styles));
            assert!(!update.damage.contains(&ProjectionDamage::StorageRebased));
        });
        assert_eq!((allocs_off.count_total, allocs_off.bytes_total), (0, 0));
        assert_eq!(snap.layer_revisions.storage, storage_before);
        assert!(snap.layer_revisions.curves > curves_before);
        assert!(
            !snap
                .curve_flags(1)
                .contains(CurveVisualFlags::ISOLATION_DIMMED)
        );

        let storage_before_2 = snap.layer_revisions.storage;
        session.curve_isolation = CurveIsolationMode::DimUnpinned;
        let allocs_on = allocation_counter::measure(|| {
            let update = update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
            assert!(!update.full_rebuild);
            assert!(update.damage.contains(&ProjectionDamage::Styles));
            assert!(!update.damage.contains(&ProjectionDamage::StorageRebased));
        });
        assert_eq!((allocs_on.count_total, allocs_on.bytes_total), (0, 0));
        assert_eq!(snap.layer_revisions.storage, storage_before_2);
        assert!(
            snap.curve_flags(1)
                .contains(CurveVisualFlags::ISOLATION_DIMMED)
        );

        // SoloPinned hides unpinned curve tracks completely.
        session.curve_isolation = CurveIsolationMode::SoloPinned;
        update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
        assert_eq!(snap.curve_count(), 1);
        assert_eq!(snap.curve_ranges(0).unwrap().track_id, t_pinned);
    }

    #[test]
    fn ghost_curve_overlay_normalized_mode_identity_guard_and_zero_alloc() {
        let mut doc = TimelineDoc::new(DocId(803));
        let mut c = CurveTrack::default();
        let k0 = c
            .insert_key(CurveKey::new(Tick::ZERO, 0.0, linear_tangent()))
            .unwrap();
        let k1 = c
            .insert_key(CurveKey::new(sec(2), 10.0, linear_tangent()))
            .unwrap();
        let track = doc.add_track(None, TrackKind::Curve(c)).unwrap();

        let ghost = GhostCurveSnapshot {
            track_id: track,
            source_doc_id: doc.doc_id(),
            source_instance: doc.instance_id(),
            key_ids: vec![k0, k1],
            times: vec![Tick::ZERO, sec(2)],
            values: vec![0.0, 10.0],
            tangents: vec![linear_tangent(), linear_tangent()],
            pre_values: vec![],
            default_value: 0.0,
            pre_extrapolation: Extrapolation::Hold,
            post_extrapolation: Extrapolation::Hold,
            modifiers: vec![],
        };
        let foreign_ghost = GhostCurveSnapshot {
            source_doc_id: DocId(9999),
            ..ghost.clone()
        };

        // Edit live track to [0, 20] so ghost's 10.0 sits at vertical midpoint in Normalized mode.
        let delta = EditDelta::new(
            &doc,
            vec![EditOp::UpdateCurveKey {
                track,
                id: k1,
                key: CurveKey::new(sec(2), 20.0, linear_tangent()),
            }],
        );
        apply_delta(&mut doc, &delta).unwrap();

        let mut session = TimelineSession::new(SessionId(803), Viewport2D::default());
        session.viewport.mode = ViewMode::GraphEditor {
            y_mode: YAxisMode::Normalized,
        };
        session.viewport.time_min = TickReal::ZERO;
        session.viewport.time_spanned = (FLICKS_PER_SECOND * 2) as f64;
        session.viewport.canvas_px = (400.0, 228.0);
        session.viewport.layout.ruler_height_px = 28.0;
        session
            .set_ghost_curves(vec![ghost, foreign_ghost])
            .unwrap();
        session.ghost_curves_visible = true;

        let mut snap = TimelineViewSnapshot::default();
        update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();

        // Only matching doc+instance ghost is projected; every segment has GHOST_REFERENCE.
        assert_eq!(snap.ghost_curve_segments.len(), 1);
        let VisibleCurveSegment::Line { p0, p1, origin, .. } = snap.ghost_curve_segments[0] else {
            panic!("expected ghost line segment");
        };
        assert!(origin.contains(SegmentOriginFlags::GHOST_REFERENCE));
        // Graph pane is [28.0, 228.0] (height 200): value 0 -> y=228, value 10 (of [0, 20]) -> y=128.
        assert!((p0[1] - 228.0).abs() < 0.5, "got p0={p0:?}");
        assert!((p1[1] - 128.0).abs() < 0.5, "got p1={p1:?}");

        // Toggle ghost_curves_visible off and back on: 0 B allocation, static_content & storage untouched!
        let static_before = snap.layer_revisions.static_content;
        let storage_before = snap.layer_revisions.storage;
        let overlay_before = snap.layer_revisions.overlay;
        session.ghost_curves_visible = false;
        let allocs_hide = allocation_counter::measure(|| {
            update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
        });
        assert_eq!((allocs_hide.count_total, allocs_hide.bytes_total), (0, 0));
        assert_eq!(snap.ghost_curve_segments.len(), 0);
        assert_eq!(snap.layer_revisions.static_content, static_before);
        assert_eq!(snap.layer_revisions.storage, storage_before);
        assert!(snap.layer_revisions.overlay > overlay_before);

        session.ghost_curves_visible = true;
        let allocs_show = allocation_counter::measure(|| {
            update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
        });
        assert_eq!((allocs_show.count_total, allocs_show.bytes_total), (0, 0));
        assert_eq!(snap.ghost_curve_segments.len(), 1);
        assert_eq!(snap.layer_revisions.static_content, static_before);
        assert_eq!(snap.layer_revisions.storage, storage_before);
    }

    #[test]
    fn color_rgba_gradient_strip_group_and_root_attachment_hdr_and_zero_alloc() {
        let mut doc = TimelineDoc::new(DocId(804));
        let group = doc.add_track(None, TrackKind::Group).unwrap();
        let make_ch =
            |doc: &mut TimelineDoc, parent: Option<TrackId>, v0: f64, v1: f64, step: bool| {
                let mut c = CurveTrack::default();
                let t = if step {
                    step_tangent()
                } else {
                    linear_tangent()
                };
                let k0 = c.insert_key(CurveKey::new(Tick::ZERO, v0, t)).unwrap();
                let k1 = c
                    .insert_key(CurveKey::new(sec(2), v1, linear_tangent()))
                    .unwrap();
                let id = doc.add_track(parent, TrackKind::Curve(c)).unwrap();
                (id, k0, k1)
            };
        let (r, _, _) = make_ch(&mut doc, Some(group), 0.0, 1.8, false);
        let (g, _, _) = make_ch(&mut doc, Some(group), -0.2, 0.5, true);
        let (b, _, _) = make_ch(&mut doc, Some(group), 0.25, 0.75, false);
        let (a, _, _) = make_ch(&mut doc, Some(group), 1.0, 1.0, false);
        let cg = doc
            .add_channel_group(ChannelGroup::ColorRgba([r, g, b, a]))
            .unwrap();

        // Also create an unparented root ColorRgba group to verify fallback attachment to r.
        let (rr, _, _) = make_ch(&mut doc, None, 0.0, 1.0, false);
        let (rg, _, rg_k1) = make_ch(&mut doc, None, 0.0, 0.0, false);
        let (rb, _, _) = make_ch(&mut doc, None, 0.0, 0.0, false);
        let (ra, _, _) = make_ch(&mut doc, None, 1.0, 1.0, false);
        let cg_root = doc
            .add_channel_group(ChannelGroup::ColorRgba([rr, rg, rb, ra]))
            .unwrap();

        let mut session = TimelineSession::new(SessionId(804), Viewport2D::default());
        session.viewport.time_min = TickReal::ZERO;
        session.viewport.time_spanned = (FLICKS_PER_SECOND * 4) as f64;
        session.viewport.canvas_px = (600.0, 400.0);

        let mut snap = TimelineViewSnapshot::default();
        update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();

        // Strip 0 attaches to `group` row (row 0); children have no strips.
        let grp_strips = snap.row_color_ramp_strips(0);
        assert_eq!(grp_strips.len(), 1);
        assert_eq!(grp_strips[0].group_id, cg);
        assert!(grp_strips[0].stop_len >= 2 && grp_strips[0].stop_len <= 64);
        assert_eq!(snap.row_color_ramp_strips(1), []);

        let stops_start = grp_strips[0].stop_start as usize;
        let stops_end = stops_start + grp_strips[0].stop_len as usize;
        let stops = &snap.color_ramp_stops[stops_start..stops_end];
        // First stop has g = -0.2 (HDR, clamped to 0); last stop has r = 1.8 (HDR, clamped to 255).
        assert!(stops.first().unwrap().hdr);
        assert_eq!(stops.first().unwrap().rgba[1], 0);
        assert!(stops.last().unwrap().hdr);
        assert_eq!(stops.last().unwrap().rgba[0], 255);

        // Root ColorRgba attaches to `rr` row (row 5).
        let rr_row = snap
            .visible_rows
            .iter()
            .position(|row| row.track_id == rr)
            .unwrap();
        let root_strips = snap.row_color_ramp_strips(rr_row);
        assert_eq!(root_strips.len(), 1);
        assert_eq!(root_strips[0].group_id, cg_root);

        // Editing `rg` (sibling channel of unparented ColorRgba) incrementally refreshes `rr`'s strip!
        let delta = EditDelta::new(
            &doc,
            vec![EditOp::UpdateCurveKey {
                track: rg,
                id: rg_k1,
                key: CurveKey::new(sec(2), 1.0, linear_tangent()),
            }],
        );
        let EditOutcome::Changed(applied) = apply_delta(&mut doc, &delta).unwrap() else {
            panic!("expected applied delta");
        };
        update_view_snapshot_with_changes(
            &mut doc,
            &session,
            &mut snap,
            [applied.receipt.change_scope()],
        )
        .unwrap();
        let root_strip = snap.row_color_ramp_strips(rr_row)[0];
        let s0 = root_strip.stop_start as usize;
        let s1 = s0 + root_strip.stop_len as usize;
        assert_eq!(snap.color_ramp_stops[s1 - 1].rgba[1], 255);

        // Warmed rebuild allocates 0 B.
        let overlay = session.overlay_input();
        build_view_snapshot(
            &mut doc,
            ReadView::Committed,
            &session.viewport,
            &overlay,
            &mut snap,
        )
        .unwrap();
        let allocs = allocation_counter::measure(|| {
            build_view_snapshot(
                &mut doc,
                ReadView::Committed,
                &session.viewport,
                &overlay,
                &mut snap,
            )
            .unwrap();
        });
        assert_eq!((allocs.count_total, allocs.bytes_total), (0, 0));
    }

    #[test]
    fn discrete_track_state_bands_payload_meta_text_pool_and_zero_alloc() {
        let mut doc = TimelineDoc::new(DocId(805));

        let mut bool_track = DiscreteTrack::default();
        bool_track.set_kind(DiscreteKind::Bool);
        bool_track.insert_key(sec(-1), PayloadId(0)).unwrap(); // left-entering before window.min
        bool_track.insert_key(sec(1), PayloadId(1)).unwrap();
        let t_bool = doc
            .add_track(None, TrackKind::Discrete(bool_track))
            .unwrap();

        let mut enum_track = DiscreteTrack::default();
        enum_track.set_kind(DiscreteKind::Enum);
        enum_track.insert_key(sec(0), PayloadId(10)).unwrap();
        enum_track.insert_key(sec(2), PayloadId(20)).unwrap();
        let t_enum = doc
            .add_track(None, TrackKind::Discrete(enum_track))
            .unwrap();

        doc.upsert_payload_meta(
            PayloadMetaKey::Global(PayloadId(10)),
            PayloadMeta {
                label: "GlobalIdle".into(),
                color_token: 3,
            },
        )
        .unwrap();
        doc.upsert_payload_meta(
            PayloadMetaKey::Track(t_enum, PayloadId(10)),
            PayloadMeta {
                label: "Walk".into(),
                color_token: 7,
            },
        )
        .unwrap();

        let vp = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: (FLICKS_PER_SECOND * 4) as f64,
            canvas_px: (800.0, 200.0),
            ..Viewport2D::default()
        };
        let overlay = ViewOverlayInput::default();
        let mut snap = TimelineViewSnapshot::default();
        build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snap).unwrap();

        let bool_spans = snap.row_discrete_spans(0);
        assert_eq!(bool_spans.len(), 2);
        assert_eq!(bool_spans[0].track_id, t_bool);
        assert_eq!(bool_spans[0].x0, 0.0);
        assert_eq!(bool_spans[0].end_tick, Some(sec(1)));
        assert_eq!(
            snap.text_pool.slice(bool_spans[0].label_range.unwrap()),
            Some("False")
        );
        assert_eq!(bool_spans[1].end_tick, None);
        assert_eq!(
            snap.text_pool.slice(bool_spans[1].label_range.unwrap()),
            Some("True")
        );

        let enum_spans = snap.row_discrete_spans(1);
        assert_eq!(enum_spans.len(), 2);
        assert_eq!(enum_spans[0].color_token, 7);
        assert_eq!(
            snap.text_pool.slice(enum_spans[0].label_range.unwrap()),
            Some("Walk")
        );
        // PayloadId(20) has no metadata -> decimal fallback "20" without heap alloc.
        assert_eq!(
            snap.text_pool.slice(enum_spans[1].label_range.unwrap()),
            Some("20")
        );

        // Warmed rebuild allocates 0 B.
        let allocs = allocation_counter::measure(|| {
            build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snap).unwrap();
        });
        assert_eq!((allocs.count_total, allocs.bytes_total), (0, 0));
    }

    #[test]
    fn quat_graph_modes_discontinuity_badges_selection_and_zero_alloc() {
        let mut doc = TimelineDoc::new(DocId(806));
        let mut q = QuatTrack::default();
        let half_45 = (PI / 4.0) * 0.5;
        let q0 = [0.0, 0.0, 0.0, 1.0];
        // 90° around Z in opposite hemisphere (-q) so dot(q0, q1) < 0!
        let q1_neg = [0.0, 0.0, -libm::sin(PI / 4.0), -libm::cos(PI / 4.0)];
        // Back to positive hemisphere on CubicHermite segment so dot(q1_neg, q2) < 0!
        let q2_pos = [0.0, 0.0, libm::sin(half_45), libm::cos(half_45)];
        let k0 = q.insert_key(Tick::ZERO, q0, QuatInterp::Slerp).unwrap();
        let k1 = q
            .insert_hermite_key(sec(1), q1_neg, [0.0; 4], [0.0; 4])
            .unwrap();
        let k2 = q.insert_key(sec(2), q2_pos, QuatInterp::Slerp).unwrap();
        let qt = doc.add_track(None, TrackKind::Quat(q)).unwrap();

        let mut vp = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: (FLICKS_PER_SECOND * 2) as f64,
            value_min: -1.5,
            value_max: 1.5,
            canvas_px: (600.0, 300.0),
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            quat_graph_mode: QuatGraphMode::ComponentsXyzw,
            ..Viewport2D::default()
        };
        let selected_keys = [(qt, k0)];
        let overlay = ViewOverlayInput {
            selected_keys: &selected_keys,
            hovered: Some(crate::view::HoverTarget::Key {
                track_id: qt,
                key_id: k1,
            }),
            ..ViewOverlayInput::default()
        };
        let mut snap = TimelineViewSnapshot::default();
        build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snap).unwrap();

        // 4 component series + 2 discontinuity badges (auto-aligned on Slerp, hermite flip on CubicHermite).
        assert_eq!(snap.curve_count(), 4);
        for c in 0..4u8 {
            let r = snap.curve_ranges(c as usize).unwrap();
            assert_eq!(r.track_id, qt);
            assert_eq!(r.series_kind, GraphSeriesKind::QuatComponent(c));
            assert_eq!(r.unit, UnitTag::Unitless);
            assert_ne!(snap.curve_segments_for(c as usize), []);
        }
        assert_eq!(snap.curve_flags.len(), 4);
        assert_eq!(snap.quat_discontinuities.len(), 2);
        assert_eq!(snap.quat_discontinuities[0].key_id, k1);
        assert_eq!(
            snap.quat_discontinuities[0].kind,
            QuatDiscontinuityKind::DoubleCoverAutoAligned
        );
        assert_eq!(snap.quat_discontinuities[1].key_id, k2);
        assert_eq!(
            snap.quat_discontinuities[1].kind,
            QuatDiscontinuityKind::DoubleCoverHermiteFlip
        );
        assert_eq!(snap.interaction.selected_graph_keys.len(), 4);

        // Warmed ComponentsXyzw rebuild allocates 0 B.
        let allocs = allocation_counter::measure(|| {
            build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snap).unwrap();
        });
        assert_eq!((allocs.count_total, allocs.bytes_total), (0, 0));

        // AngularVelocityDeg: 90° over 1s Slerp = 90.0 deg/s!
        vp.quat_graph_mode = QuatGraphMode::AngularVelocityDeg;
        vp.value_min = 0.0;
        vp.value_max = 180.0;
        build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snap).unwrap();
        assert_eq!(snap.curve_count(), 1);
        assert_eq!(
            snap.curve_ranges(0).unwrap().series_kind,
            GraphSeriesKind::QuatAngularVelocity
        );
        assert_eq!(snap.curve_ranges(0).unwrap().unit, UnitTag::Degrees);
        assert!((snap.graph_keys[0].value - 90.0).abs() < 1e-6);

        // AngularVelocityRad: pi/2 rad/s!
        vp.quat_graph_mode = QuatGraphMode::AngularVelocityRad;
        vp.value_max = 4.0;
        build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snap).unwrap();
        assert_eq!(snap.curve_ranges(0).unwrap().unit, UnitTag::Radians);
        assert!((snap.graph_keys[0].value - PI / 2.0).abs() < 1e-6);
    }

    #[test]
    fn ruler_markers_clip_warp_points_name_match_overlays_and_razor_zero_alloc() {
        let mut doc = TimelineDoc::new(DocId(807));

        // Ruler-pinned marker track with 3 overlapping markers.
        let m_track = doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();
        doc.set_track_properties(
            m_track,
            TrackProperties {
                name: "Camera Sections".into(),
                flags: TrackFlags::RULER_PINNED,
                ..Default::default()
            },
        )
        .unwrap();
        doc.add_marker(
            m_track,
            Marker::new(
                TickRange::try_new(sec(0), sec(2)).unwrap(),
                PayloadId(1),
                "Intro".into(),
            ),
        )
        .unwrap();
        doc.add_marker(
            m_track,
            Marker::new(
                TickRange::try_new(sec(1), sec(2)).unwrap(),
                PayloadId(2),
                "Beat".into(),
            ),
        )
        .unwrap();
        doc.add_marker(
            m_track,
            Marker::new(
                TickRange::try_new(sec(1), sec(1)).unwrap(),
                PayloadId(3),
                "Accent".into(),
            ),
        )
        .unwrap();

        // Hidden ruler-pinned track must be excluded.
        let m_hidden = doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();
        doc.set_track_properties(
            m_hidden,
            TrackProperties {
                flags: TrackFlags::RULER_PINNED | TrackFlags::HIDDEN,
                ..Default::default()
            },
        )
        .unwrap();
        doc.add_marker(
            m_hidden,
            Marker::new(
                TickRange::try_new(sec(0), sec(1)).unwrap(),
                PayloadId(9),
                "Hidden".into(),
            ),
        )
        .unwrap();

        // Clip track with Curve TimeWarp.
        let mut warp = CurveTrack::default();
        warp.insert_key(CurveKey::new(Tick::ZERO, 0.0, linear_tangent()))
            .unwrap();
        warp.insert_key(CurveKey::new(
            sec(1),
            (FLICKS_PER_SECOND * 2) as f64,
            linear_tangent(),
        ))
        .unwrap();
        warp.insert_key(CurveKey::new(
            sec(2),
            (FLICKS_PER_SECOND * 2) as f64,
            step_tangent(),
        ))
        .unwrap();
        let warp_track = doc.add_track(None, TrackKind::Curve(warp)).unwrap();
        let clip_track = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let mut clip = Clip::new(
            TickRange::try_new(sec(1), sec(2)).unwrap(),
            Tick::ZERO,
            FrameRate::FPS_24,
            PayloadId(10),
        )
        .unwrap();
        clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp_track));
        let clip_id = doc.add_clip(clip_track, clip).unwrap();

        let vp = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: (FLICKS_PER_SECOND * 4) as f64,
            canvas_px: (800.0, 300.0),
            ..Viewport2D::default()
        };
        let filter = TrackFilter {
            name_query: "sec".into(),
            ..Default::default()
        };
        let mut snap = TimelineViewSnapshot::default();
        let filtered_overlay = ViewOverlayInput {
            track_filter: Some(&filter),
            ..ViewOverlayInput::default()
        };
        build_view_snapshot(
            &mut doc,
            ReadView::Committed,
            &vp,
            &filtered_overlay,
            &mut snap,
        )
        .unwrap();

        // name_match highlights "Sec" in "Camera Sections" (bytes 7..10).
        assert_eq!(snap.visible_rows.len(), 1);
        assert_eq!(snap.visible_rows[0].name_match, Some((7, 10)));

        // Ruler markers packed into 3 non-overlapping lanes (0, 1, 2) with labels in text_pool.
        assert_eq!(snap.ruler_markers.len(), 3);
        let lanes: alloc::vec::Vec<u8> = snap.ruler_markers.iter().map(|m| m.lane).collect();
        assert_eq!(lanes, vec![0, 1, 2]);
        assert_eq!(
            snap.text_pool.slice(snap.ruler_markers[0].label_range),
            Some("Intro")
        );

        // Full overlay with clip warp points, context range, zero-slack media bounds, and single-track razor guide.
        let mut overlay = ViewOverlayInput {
            show_clip_warp_overlay: true,
            context_range: Some(TickRange::try_new(sec(1), sec(2)).unwrap()),
            clip_media_bounds: Some(ClipMediaBounds {
                track_id: clip_track,
                clip_id,
                start: sec(1),
                end: sec(1),
            }),
            razor_preview: Some(RazorPreview {
                tick: sec(2),
                all_tracks: false,
                track_id: Some(clip_track),
                clip_id: Some(clip_id),
                allowed: true,
            }),
            ..ViewOverlayInput::default()
        };
        build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snap).unwrap();
        assert_eq!(snap.clip_warp_points.len(), 3);
        assert!((snap.clip_warp_points[0].x_px - 200.0).abs() < 0.5);
        assert!((snap.clip_warp_points[0].y_norm - 0.0).abs() < 1e-4);
        assert!((snap.clip_warp_points[0].speed_ratio - 2.0).abs() < 1e-4);
        assert!((snap.clip_warp_points[1].y_norm - 1.0).abs() < 1e-4);
        assert_eq!(snap.context_range_x_px, Some((200.0, 600.0)));
        assert_eq!(snap.clip_media_bounds_px, Some((200.0, 200.0)));

        let guide = snap
            .interaction
            .razor_guide
            .expect("single-track razor guide");
        assert!((guide.x_px - 400.0).abs() < 0.5);
        assert!(guide.allowed && !guide.all_tracks);
        let clip_row = snap
            .visible_rows
            .iter()
            .find(|r| r.track_id == clip_track)
            .unwrap();
        assert!((guide.y_top - clip_row.row_y_px).abs() < 0.5);
        assert!((guide.y_bottom - (clip_row.row_y_px + clip_row.height_px)).abs() < 0.5);

        // Moving razor_preview to all_tracks across warmed snapshot allocates 0 B!
        overlay.razor_preview = Some(RazorPreview {
            tick: sec(3),
            all_tracks: true,
            track_id: None,
            clip_id: None,
            allowed: false,
        });
        let allocs = allocation_counter::measure(|| {
            build_view_snapshot(&mut doc, ReadView::Committed, &vp, &overlay, &mut snap).unwrap();
        });
        assert_eq!((allocs.count_total, allocs.bytes_total), (0, 0));
        let guide2 = snap.interaction.razor_guide.unwrap();
        assert!(guide2.all_tracks && !guide2.allowed);
        assert!((guide2.x_px - 600.0).abs() < 0.5);
        assert!((guide2.y_top - vp.layout.ruler_height_px).abs() < 0.5);
        assert!((guide2.y_bottom - vp.canvas_px.1).abs() < 0.5);

        // Context range update through TimelineSession updates only overlay at 0 B!
        let mut session = TimelineSession::new(SessionId(807), vp);
        session.set_context_range(Some(TickRange::try_new(sec(1), sec(2)).unwrap()));
        update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
        let static_before = snap.layer_revisions.static_content;
        let storage_before = snap.layer_revisions.storage;
        session.set_context_range(Some(TickRange::try_new(sec(2), sec(1)).unwrap()));
        let allocs_ctx = allocation_counter::measure(|| {
            let update = update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
            assert!(update.layers.overlay);
            assert!(!update.layers.geometry);
        });
        assert_eq!((allocs_ctx.count_total, allocs_ctx.bytes_total), (0, 0));
        assert_eq!(snap.layer_revisions.static_content, static_before);
        assert_eq!(snap.layer_revisions.storage, storage_before);
        assert_eq!(snap.context_range_x_px, Some((400.0, 600.0)));
    }

    #[test]
    fn key_metadata_only_change_scope_patches_in_place_without_retessellation_or_alloc() {
        let mut doc = TimelineDoc::new(DocId(808));
        let mut c = CurveTrack::default();
        let k0 = c
            .insert_key(CurveKey::new(
                Tick::ZERO,
                0.0,
                cubic_tangent(0.0, 0.0, 1e8, 0.5),
            ))
            .unwrap();
        let _k1 = c
            .insert_key(CurveKey::new(
                sec(2),
                1.0,
                cubic_tangent(-1e8, -0.5, 0.0, 0.0),
            ))
            .unwrap();
        let track = doc.add_track(None, TrackKind::Curve(c)).unwrap();

        let mut session = TimelineSession::new(SessionId(808), Viewport2D::default());
        session.viewport.mode = ViewMode::Split {
            split_ratio: 0.5,
            y_mode: YAxisMode::Raw,
        };
        session.viewport.time_min = TickReal::ZERO;
        session.viewport.time_spanned = (FLICKS_PER_SECOND * 2) as f64;

        let mut snap = TimelineViewSnapshot::default();
        update_view_snapshot_detailed(&mut doc, &session, &mut snap).unwrap();
        assert_eq!(snap.dopesheet_keys[0].key_type(), KeyframeType::Keyframe);
        assert_eq!(snap.graph_keys[0].key_type, KeyframeType::Keyframe);

        // Warm ChangeScope path once with Breakdown, then measure Extreme at 0 B!
        let apply_meta = |doc: &mut TimelineDoc, kind: KeyframeType| {
            let delta = EditDelta::new(
                doc,
                vec![EditOp::SetKeyTypes {
                    track,
                    entries: vec![(k0, kind)],
                }],
            );
            let EditOutcome::Changed(applied) = apply_delta(doc, &delta).unwrap() else {
                panic!("expected applied metadata delta");
            };
            applied
        };
        let a1 = apply_meta(&mut doc, KeyframeType::Breakdown);
        update_view_snapshot_with_changes(
            &mut doc,
            &session,
            &mut snap,
            [a1.receipt.change_scope()],
        )
        .unwrap();
        assert_eq!(snap.dopesheet_keys[0].key_type(), KeyframeType::Breakdown);
        assert_eq!(snap.graph_keys[0].key_type, KeyframeType::Breakdown);

        let a2 = apply_meta(&mut doc, KeyframeType::Extreme);
        let storage_before = snap.layer_revisions.storage;
        let segs_before = snap.curve_segments.len();
        let allocs = allocation_counter::measure(|| {
            let update = update_view_snapshot_with_changes(
                &mut doc,
                &session,
                &mut snap,
                [a2.receipt.change_scope()],
            )
            .unwrap();
            assert!(!update.full_rebuild);
            assert!(!update.damage.contains(&ProjectionDamage::StorageRebased));
        });
        assert_eq!((allocs.count_total, allocs.bytes_total), (0, 0));
        assert_eq!(snap.layer_revisions.storage, storage_before);
        assert_eq!(snap.curve_segments.len(), segs_before);
        assert_eq!(snap.dopesheet_keys[0].key_type(), KeyframeType::Extreme);
        assert_eq!(snap.graph_keys[0].key_type, KeyframeType::Extreme);
    }
}

mod w2fix_audit {
    use super::*;
    use crate::curve::{Extrapolation, QuatInterp};
    use crate::interaction::TimelineSession;
    use crate::model::{DiscreteKind, DiscreteTrack, QuatTrack, TrackFlags};
    use crate::time::Timebase;
    use crate::transaction::{EditDelta, EditOp, EditOutcome, apply_delta};
    use crate::view::{
        CurveIsolationMode, CurveVisualFlags, QuatGraphMode, TrackFilter, update_view_snapshot,
        update_view_snapshot_with_changes,
    };

    #[test]
    fn p0_1_squad_angular_velocity_short_spans_never_panic_and_right_endpoint_uses_left_limit() {
        // 1-, 2-, and 3-tick Squad spans must never panic in `f64::clamp`.
        for dt in [1_i64, 2, 3] {
            let mut doc = TimelineDoc::new(DocId(9100 + dt as u64));
            let mut qt = QuatTrack::default();
            qt.insert_key(Tick(0), [0.0, 0.0, 0.0, 1.0], QuatInterp::Squad)
                .unwrap();
            qt.insert_key(
                Tick(dt),
                [0.0, 0.0, libm::sin(0.2), libm::cos(0.2)],
                QuatInterp::Squad,
            )
            .unwrap();
            doc.add_track(None, TrackKind::Quat(qt)).unwrap();
            for mode in [
                QuatGraphMode::AngularVelocityDeg,
                QuatGraphMode::AngularVelocityRad,
            ] {
                let vp = Viewport2D {
                    time_min: TickReal::ZERO,
                    time_spanned: 10.0,
                    value_min: 0.0,
                    value_max: 1e10,
                    mode: ViewMode::GraphEditor {
                        y_mode: YAxisMode::Normalized,
                    },
                    quat_graph_mode: mode,
                    ..Viewport2D::default()
                };
                let mut snap = TimelineViewSnapshot::default();
                build_view_snapshot(
                    &mut doc,
                    ReadView::Committed,
                    &vp,
                    &ViewOverlayInput::default(),
                    &mut snap,
                )
                .unwrap();
                assert_ne!(snap.curve_segments.len(), 0);
                assert!(
                    snap.polyline_points
                        .iter()
                        .all(|p| p[0].is_finite() && p[1].is_finite())
                );
            }
        }

        // Right-endpoint sampling of Squad angular velocity must stay on segment 0's
        // left-limit rather than jumping to segment 1's velocity.
        let mut doc = TimelineDoc::new(DocId(9109));
        let mut qt = QuatTrack::default();
        let q0 = [0.0, 0.0, 0.0, 1.0];
        let q1 = [0.0, 0.0, libm::sin(0.5), libm::cos(0.5)];
        // Segment 0: Squad (fast spin, > 0 rad/s); Segment 1: Constant (0 rad/s).
        qt.insert_key(Tick(0), q0, QuatInterp::Squad).unwrap();
        qt.insert_key(Tick(FLICKS_PER_SECOND), q1, QuatInterp::Constant)
            .unwrap();
        qt.insert_key(Tick(FLICKS_PER_SECOND * 2), q1, QuatInterp::Constant)
            .unwrap();
        doc.add_track(None, TrackKind::Quat(qt)).unwrap();

        let vp = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: (FLICKS_PER_SECOND * 2) as f64,
            value_min: 0.0,
            value_max: 4.0,
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            quat_graph_mode: QuatGraphMode::AngularVelocityRad,
            ..Viewport2D::default()
        };
        let mut snap = TimelineViewSnapshot::default();
        build_view_snapshot(
            &mut doc,
            ReadView::Committed,
            &vp,
            &ViewOverlayInput::default(),
            &mut snap,
        )
        .unwrap();
        let poly = snap
            .curve_segments
            .iter()
            .find_map(|seg| match *seg {
                VisibleCurveSegment::Polyline {
                    point_start,
                    point_len,
                    ..
                } => Some(&snap.polyline_points[point_start..point_start + point_len]),
                _ => None,
            })
            .expect("hermite angular velocity polyline");
        assert!(poly.len() >= 2);
        let y_zero = vp.value_axis().unwrap().value_to_y(0.0) as f32;
        let last_y = poly.last().unwrap()[1];
        // Left-limit of segment 0 at t = 1s must not collapse down to segment 1's 0.0 rad/s!
        assert!(
            (last_y - y_zero).abs() > 1.0,
            "expected non-zero left-limit at right endpoint of Hermite segment, got last_y={last_y} vs y_zero={y_zero}"
        );
    }

    #[test]
    fn p2_5_single_key_dual_valued_curve_and_ghost_project_pre_jump_and_post() {
        let mut doc = TimelineDoc::new(DocId(9110));
        let mut curve = CurveTrack::default();
        curve.pre_extrapolation = Extrapolation::Hold;
        curve.post_extrapolation = Extrapolation::Hold;
        let mut k = CurveKey::new(Tick(100), 1.0, linear_tangent());
        k.pre_value = Some(-1.0);
        curve.insert_key(k).unwrap();
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

        let mut session = TimelineSession::new(
            SessionId(91),
            Viewport2D {
                time_min: TickReal::ZERO,
                time_spanned: 200.0,
                value_min: -2.0,
                value_max: 2.0,
                mode: ViewMode::GraphEditor {
                    y_mode: YAxisMode::Raw,
                },
                ..Viewport2D::default()
            },
        );
        session.capture_ghost_curves(&doc, &[track]).unwrap();

        let mut snap = TimelineViewSnapshot::default();
        update_view_snapshot(&mut doc, &session, &mut snap).unwrap();

        let check_segments = |segs: &[VisibleCurveSegment]| {
            // Expect 3 segments: pre-line at -1.0, vertical jump at x(100), post-line at +1.0.
            assert_eq!(
                segs.len(),
                3,
                "expected pre + jump + post segments: {segs:?}"
            );
            let lines: alloc::vec::Vec<([f32; 2], [f32; 2])> = segs
                .iter()
                .map(|s| match *s {
                    VisibleCurveSegment::Line { p0, p1, .. } => (p0, p1),
                    other => panic!("expected Line, got {other:?}"),
                })
                .collect();
            // Pre segment horizontal, jump vertical, post segment horizontal at different Y.
            assert!((lines[0].0[1] - lines[0].1[1]).abs() < 1e-3);
            assert!((lines[1].0[0] - lines[1].1[0]).abs() < 1e-3);
            assert!((lines[1].0[1] - lines[1].1[1]).abs() > 10.0);
            assert!((lines[2].0[1] - lines[2].1[1]).abs() < 1e-3);
            assert!((lines[0].0[1] - lines[2].0[1]).abs() > 10.0);
        };
        check_segments(&snap.curve_segments);
        check_segments(&snap.ghost_curve_segments);
    }

    #[test]
    fn p1_6_p1_b_layout_flags_discrete_kind_timebase_row_versions_and_quat_hover() {
        // 1. set_track_properties flags refresh ruler_markers & curve_flags without ChangeScope.
        let mut doc = TimelineDoc::new(DocId(9111));
        let mut ct = CurveTrack::default();
        ct.insert_key(CurveKey::new(Tick(0), 0.0, linear_tangent()))
            .unwrap();
        ct.insert_key(CurveKey::new(Tick(100), 1.0, linear_tangent()))
            .unwrap();
        let curve_id = doc.add_track(None, TrackKind::Curve(ct)).unwrap();
        let marker_id = doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();
        doc.add_marker(
            marker_id,
            Marker::new(
                TickRange::try_new(Tick(10), Tick(40)).unwrap(),
                PayloadId(1),
                "Intro".into(),
            ),
        )
        .unwrap();

        let mut session = TimelineSession::new(
            SessionId(92),
            Viewport2D {
                time_min: TickReal::ZERO,
                time_spanned: 200.0,
                mode: ViewMode::Split {
                    split_ratio: 0.5,
                    y_mode: YAxisMode::Raw,
                },
                ..Viewport2D::default()
            },
        );
        let mut snap = TimelineViewSnapshot::default();
        update_view_snapshot(&mut doc, &session, &mut snap).unwrap();
        assert_eq!(snap.ruler_markers.len(), 0);
        assert!(!snap.curve_flags(0).contains(CurveVisualFlags::MUTED));

        doc.set_track_properties(
            marker_id,
            TrackProperties {
                flags: TrackFlags::RULER_PINNED,
                ..TrackProperties::default()
            },
        )
        .unwrap();
        doc.set_track_properties(
            curve_id,
            TrackProperties {
                flags: TrackFlags::MUTE,
                ..TrackProperties::default()
            },
        )
        .unwrap();
        session.sync_document(&mut doc).unwrap();
        update_view_snapshot(&mut doc, &session, &mut snap).unwrap();
        assert_eq!(snap.ruler_markers.len(), 1);
        assert!(snap.curve_flags(0).contains(CurveVisualFlags::MUTED));

        // 2. SetDiscreteKind via ChangeScope refreshes DiscreteSpan kind/color/label.
        let mut dt = DiscreteTrack::default();
        dt.set_kind(DiscreteKind::Enum);
        dt.insert_key(Tick(20), PayloadId(1)).unwrap();
        let disc_id = doc.add_track(None, TrackKind::Discrete(dt)).unwrap();
        session.sync_document(&mut doc).unwrap();
        update_view_snapshot(&mut doc, &session, &mut snap).unwrap();
        let before_span = snap
            .discrete_spans
            .iter()
            .find(|s| s.track_id == disc_id)
            .copied()
            .unwrap();
        assert_eq!(before_span.kind, DiscreteKind::Enum);
        assert_eq!(
            snap.text_pool.slice(before_span.label_range.unwrap()),
            Some("1")
        );

        let delta = EditDelta::new(
            &doc,
            vec![EditOp::SetDiscreteKind {
                track: disc_id,
                kind: DiscreteKind::Bool,
            }],
        );
        let EditOutcome::Changed(applied) = apply_delta(&mut doc, &delta).unwrap() else {
            panic!("expected discrete kind change");
        };
        session.sync_document(&mut doc).unwrap();
        update_view_snapshot_with_changes(
            &mut doc,
            &session,
            &mut snap,
            [applied.receipt.change_scope()],
        )
        .unwrap();
        let after_span = snap
            .discrete_spans
            .iter()
            .find(|s| s.track_id == disc_id)
            .copied()
            .unwrap();
        assert_eq!(after_span.kind, DiscreteKind::Bool);
        assert_eq!(after_span.color_token, 1);
        assert_eq!(
            snap.text_pool.slice(after_span.label_range.unwrap()),
            Some("True")
        );

        // 3. Timebase change invalidates curves in AngularVelocityDeg mode.
        let mut qt = QuatTrack::default();
        let qk = qt
            .insert_key(Tick(0), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
            .unwrap();
        qt.insert_key(
            Tick(100),
            [0.0, 0.0, libm::sin(0.5), libm::cos(0.5)],
            QuatInterp::Slerp,
        )
        .unwrap();
        let quat_id = doc.add_track(None, TrackKind::Quat(qt)).unwrap();
        session.viewport.quat_graph_mode = QuatGraphMode::AngularVelocityDeg;
        session.sync_document(&mut doc).unwrap();
        update_view_snapshot(&mut doc, &session, &mut snap).unwrap();

        let new_tps = FLICKS_PER_SECOND / 2;
        let mut tb = doc.timebase().clone();
        tb.ticks_per_second = new_tps;
        tb.tempo_map = crate::time::TempoMap::try_new(
            new_tps,
            vec![
                crate::time::TempoPoint::try_new(0.0, 120.0, crate::time::TempoCurve::default())
                    .unwrap(),
            ],
        )
        .unwrap();
        doc.set_timebase(tb).unwrap();
        session.sync_document(&mut doc).unwrap();
        let layers = update_view_snapshot(&mut doc, &session, &mut snap).unwrap();
        assert!(layers.curves);

        // 4. RowVersions invalidates PaneRows when toggling Off <-> SoloPinned with selected_only.
        let mut c2 = CurveTrack::default();
        c2.insert_key(CurveKey::new(Tick(0), 0.0, linear_tangent()))
            .unwrap();
        let curve2_id = doc.add_track(None, TrackKind::Curve(c2)).unwrap();
        session.sync_document(&mut doc).unwrap();
        *session.track_filter = TrackFilter {
            selected_only: true,
            ..TrackFilter::default()
        };
        session.selection.tracks.clear();
        session.selection.tracks.push(curve_id);
        session.selection.tracks.push(curve2_id);
        session.toggle_pin_curve(curve_id);
        session.set_curve_isolation(CurveIsolationMode::Off);
        update_view_snapshot(&mut doc, &session, &mut snap).unwrap();
        assert!(snap.visible_rows.iter().any(|r| r.track_id == curve2_id));

        session.set_curve_isolation(CurveIsolationMode::SoloPinned);
        update_view_snapshot(&mut doc, &session, &mut snap).unwrap();
        assert!(snap.visible_rows.iter().any(|r| r.track_id == curve_id));
        assert!(!snap.visible_rows.iter().any(|r| r.track_id == curve2_id));

        // 5. find_graph_key resolves multi-series QuatTrack keys even if component X is clipped.
        let mut qdoc = TimelineDoc::new(DocId(9112));
        let mut q2 = QuatTrack::default();
        let key_id = q2
            .insert_key(
                Tick(50),
                [0.0, 0.5, 0.0, libm::sqrt(0.75)],
                QuatInterp::Slerp,
            )
            .unwrap();
        let qtrack = qdoc.add_track(None, TrackKind::Quat(q2)).unwrap();
        let _ = (quat_id, qk, Timebase::default());
        let vp = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: 100.0,
            // Clip X=0.0 out of range while keeping Y=0.5 inside [0.25, 0.75].
            value_min: 0.25,
            value_max: 0.75,
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            quat_graph_mode: QuatGraphMode::ComponentsXyzw,
            ..Viewport2D::default()
        };
        let overlay = ViewOverlayInput {
            hovered: Some(crate::view::HoverTarget::Key {
                track_id: qtrack,
                key_id,
            }),
            ..ViewOverlayInput::default()
        };
        let mut qsnap = TimelineViewSnapshot::default();
        build_view_snapshot(&mut qdoc, ReadView::Committed, &vp, &overlay, &mut qsnap).unwrap();
        assert!(qsnap.interaction.hovered_indices.graph_key.is_some());
    }

    #[test]
    fn summary_warp_point_sampling_and_dense_discrete_spans_have_no_gaps_or_overflow() {
        // 1. Warp point overlay: filter visible first, then downsample with div_ceil(512).
        let mut doc = TimelineDoc::new(DocId(9113));
        let mut warp = CurveTrack::default();
        for i in 0..1023_i64 {
            warp.insert_key(CurveKey::new(
                Tick(i * 10),
                (i * 10) as f64,
                linear_tangent(),
            ))
            .unwrap();
        }
        let warp_id = doc.add_track(None, TrackKind::Curve(warp)).unwrap();
        let clip_track = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let mut c = Clip::new(
            TickRange::try_new(Tick(0), Tick(10_230)).unwrap(),
            Tick::ZERO,
            FrameRate::FPS_24,
            PayloadId(1),
        )
        .unwrap();
        c.time_warp = crate::model::ClipTimeWarp::Curve(crate::ScalarCurveRef(warp_id));
        doc.add_clip(clip_track, c).unwrap();

        // Full window (1023 visible keys) must emit <= 512 points!
        let vp_full = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: 10_240.0,
            mode: ViewMode::DopeSheet,
            ..Viewport2D::default()
        };
        let overlay = ViewOverlayInput {
            show_clip_warp_overlay: true,
            ..ViewOverlayInput::default()
        };
        let mut snap = TimelineViewSnapshot::default();
        build_view_snapshot(&mut doc, ReadView::Committed, &vp_full, &overlay, &mut snap).unwrap();
        assert!(snap.clip_warp_points.len() <= 512);
        assert_ne!(snap.clip_warp_points.len(), 0);

        // Narrow window containing a single interior key (t=5000) must NEVER skip it!
        let vp_single = Viewport2D {
            time_min: TickReal::from_tick(Tick(4995)),
            time_spanned: 10.0,
            mode: ViewMode::DopeSheet,
            ..Viewport2D::default()
        };
        build_view_snapshot(
            &mut doc,
            ReadView::Committed,
            &vp_single,
            &overlay,
            &mut snap,
        )
        .unwrap();
        assert_eq!(snap.clip_warp_points.len(), 1);

        // 2. Dense discrete spans cover adjacent buckets continuously without gaps.
        let mut ddoc = TimelineDoc::new(DocId(9114));
        let mut dt = DiscreteTrack::default();
        dt.set_kind(DiscreteKind::Enum);
        for i in 0..4000_i64 {
            dt.insert_key(Tick(i), PayloadId((i % 7) as u64)).unwrap();
        }
        ddoc.add_track(None, TrackKind::Discrete(dt)).unwrap();
        let vp_dense = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: 4000.0,
            canvas_px: (200.0, 200.0),
            mode: ViewMode::DopeSheet,
            ..Viewport2D::default()
        };
        build_view_snapshot(
            &mut ddoc,
            ReadView::Committed,
            &vp_dense,
            &ViewOverlayInput::default(),
            &mut snap,
        )
        .unwrap();
        assert!(snap.discrete_spans.len() >= 10);
        for pair in snap.discrete_spans.windows(2) {
            assert_eq!(
                pair[0].end_tick,
                Some(pair[1].start_tick),
                "gap between dense discrete spans: {:?} vs {:?}",
                pair[0],
                pair[1]
            );
        }
    }
}
