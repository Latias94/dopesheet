use super::*;
use crate::curve::{CurveModifier, Extrapolation, WaveBlend, WaveShape};
use crate::view::{
    DenseCurveOutput as Output, SegmentEndpointFlags as End, SegmentOriginFlags as Origin,
    VisibleM4Span,
    bezier_clip::{CurveStyle, PixelRect, emit_cubic, emit_line, emit_step},
};
use alloc::vec::Vec;

fn viewport(width: f32, start: i64, span: f64) -> Viewport2D {
    Viewport2D {
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        },
        canvas_px: (width, 180.),
        time_min: Tick(start).into(),
        time_spanned: span,
        value_min: -2.,
        value_max: 2.,
        ..Viewport2D::default()
    }
}
fn build(doc: &mut TimelineDoc, vp: &Viewport2D) -> TimelineViewSnapshot {
    let mut out = TimelineViewSnapshot::default();
    build_view_snapshot(
        doc,
        ReadView::Committed,
        vp,
        &ViewOverlayInput::default(),
        &mut out,
    )
    .unwrap();
    out
}

#[test]
fn segment_layout_and_split_provenance() {
    assert_eq!(size_of::<VisibleCurveSegment>(), 48);
    assert_eq!(size_of::<VisibleM4Span>(), 16);
    let rect = PixelRect {
        width: 10.,
        top: 0.,
        bottom: 10.,
    };
    let style = CurveStyle::authored(TrackId::default());
    let mut out = Vec::new();
    emit_cubic(
        [[0., 1.], [3., 9.], [7., 1.], [10., 9.]],
        rect,
        style,
        &mut out,
    );
    let [
        VisibleCurveSegment::CubicBezier {
            endpoints: left, ..
        },
        VisibleCurveSegment::CubicBezier {
            endpoints: right, ..
        },
    ] = out.as_slice()
    else {
        panic!("{out:?}")
    };
    assert_eq!(left.start, End::AUTHORED_KNOT);
    assert_eq!(right.end, End::AUTHORED_KNOT);
    assert_eq!(left.end, right.start);
    assert!(left.end.contains(End::INFLECTION_SPLIT | End::CONTINUES));
    assert!(left.end.is_internal_split());
    out.clear();
    emit_cubic(
        [[0., -4.], [3., 9.], [7., 9.], [10., -4.]],
        rect,
        style,
        &mut out,
    );
    let [
        VisibleCurveSegment::CubicBezier {
            endpoints: left, ..
        },
        VisibleCurveSegment::CubicBezier {
            endpoints: right, ..
        },
    ] = out.as_slice()
    else {
        panic!("{out:?}")
    };
    assert!(left.start.contains(End::CLIPPED_Y | End::CONTINUES));
    assert_eq!(left.start, right.end);
    assert!(left.end.contains(End::MONOTONIC_SPLIT));
    assert_eq!(left.end, right.start);
    out.clear();
    emit_cubic(
        [[-2., 1.], [2., 2.], [7., 3.], [11., 4.]],
        rect,
        style,
        &mut out,
    );
    assert!(out.iter().any(|s|matches!(s,VisibleCurveSegment::CubicBezier{endpoints,..} if endpoints.start.contains(End::CLIPPED_X))));
    emit_line([[0., 15.], [8., 5.]], rect, style, &mut out);
    assert!(
        matches!(out.last(),Some(VisibleCurveSegment::Line{endpoints,..}) if endpoints.start.contains(End::CLIPPED_Y)&&endpoints.end==End::AUTHORED_KNOT)
    );
    emit_step([-2., 3.], [5., 12.], rect, style, &mut out);
    assert!(
        matches!(out.last(),Some(VisibleCurveSegment::Step{endpoints,..}) if endpoints.start.contains(End::CLIPPED_X)&&endpoints.end.contains(End::CLIPPED_Y))
    );
}

#[test]
fn reversed_dual_jump_and_exterior_pretrim_keep_orientation() {
    let mut doc = TimelineDoc::new(DocId(91));
    let mut track = CurveTrack::default();
    track.post_extrapolation = Extrapolation::PingPong;
    for t in [0, 10, 20] {
        let mut key = CurveKey::new(Tick(t), 0., cubic_tangent(-3., 0., 3., 0.));
        if t == 10 {
            key.pre_value = Some(1.);
        }
        track.insert_key(key).unwrap();
    }
    doc.add_track(None, TrackKind::Curve(track)).unwrap();
    let out = build(&mut doc, &viewport(200., 20, 16.));
    let mut jump = false;
    let mut trim = false;
    let mut seam = false;
    for segment in out.curve_segments {
        match segment {
            VisibleCurveSegment::Line {
                origin,
                endpoints,
                p0,
                p1,
                ..
            } if origin.contains(Origin::JUMP_CONNECTOR) => {
                jump = true;
                assert!(origin.contains(Origin::REVERSED | Origin::EXTRAPOLATED));
                assert_eq!(p0[0], 125.);
                assert_eq!(p1[0], 125.);
                assert!(p0[1] > p1[1]);
                assert!(
                    endpoints
                        .start
                        .contains(End::DISCONTINUITY | End::AUTHORED_KNOT)
                );
                assert_eq!(endpoints.start, endpoints.end);
            }
            VisibleCurveSegment::CubicBezier {
                origin, endpoints, ..
            } => {
                assert!(origin.contains(Origin::REVERSED | Origin::EXTRAPOLATED));
                seam |= endpoints.start.contains(End::CYCLE_SEAM);
                trim |= endpoints.end.contains(End::CLIPPED_X | End::CONTINUES)
                    && !endpoints.end.contains(End::AUTHORED_KNOT);
            }
            _ => {}
        }
    }
    assert!(jump && trim && seam);
}

#[test]
fn column_envelopes_match_closed_analytic_queries_and_reuse_storage() {
    for n in [128, 4096] {
        let mut doc = TimelineDoc::new(DocId(92));
        let mut track = CurveTrack::default();
        let offset = i64::MAX - 8192;
        for i in 0..=n {
            let mut key = CurveKey::new(
                Tick(offset + i),
                if i == n / 2 { 5. } else { 0. },
                linear_tangent(),
            );
            if i == n / 2 {
                key.pre_value = Some(-4.);
            }
            track.insert_key(key).unwrap();
        }
        let id = doc.add_track(None, TrackKind::Curve(track)).unwrap();
        let mut vp = viewport(16.5, offset, n as f64);
        let poly = build(&mut doc, &vp);
        assert_eq!(poly.m4_spans, []);
        assert_ne!(poly.m4_points.len(), 0);
        vp.dense_curve_output = Output::Envelope;
        let mut env = build(&mut doc, &vp);
        assert_eq!(env.m4_points.len(), 0);
        assert_eq!(env.m4_strips, []);
        assert!(env.m4_spans.len() < 10);
        assert_eq!(env.m4_spans_for(0), env.m4_spans);
        let axis = env.value_axis(&vp).unwrap();
        for c in 0..17 {
            let x = f64::from(c);
            let end = (x + 1.).min(16.5);
            let b = doc
                .query_curve_range_bounds(
                    id,
                    ReadView::Committed,
                    vp.x_to_tick_real(x).unwrap(),
                    vp.x_to_tick_real(end).unwrap(),
                )
                .unwrap()
                .unwrap();
            let span = env
                .m4_spans
                .iter()
                .find(|s| f64::from(s.x0) <= x && f64::from(s.x1) >= end)
                .unwrap();
            assert_eq!(
                span.min_y,
                axis.value_to_y(b.max_v).max(axis.top_px()) as f32
            );
            assert_eq!(
                span.max_y,
                axis.value_to_y(b.min_v).min(axis.bottom_px()) as f32
            );
        }
        let alloc = allocation_counter::measure(|| {
            build_view_snapshot(
                &mut doc,
                ReadView::Committed,
                &vp,
                &ViewOverlayInput::default(),
                &mut env,
            )
            .unwrap();
        });
        assert_eq!(alloc.bytes_total, 0);
        vp.dense_curve_output = Output::Both;
        let both = build(&mut doc, &vp);
        assert_eq!(both.m4_spans, env.m4_spans);
        assert_eq!(both.m4_points, poly.m4_points);
        assert_eq!(both.m4_strips, poly.m4_strips);
    }
}

fn limits() -> CurveModifier {
    CurveModifier::Limits {
        min_v: None,
        max_v: Some(1.),
        range: None,
    }
}
fn wave() -> CurveModifier {
    CurveModifier::Wave {
        shape: WaveShape::Sine,
        blend: WaveBlend::Additive,
        period_ticks: 10.,
        amplitude: 0.5,
        phase: 0.,
        offset: 30.,
        range: None,
    }
}
#[test]
fn modifier_edits_preserve_only_the_authored_cache() {
    let mut track = CurveTrack::default();
    let mut last = None;
    for i in 0..=300 {
        last = Some(
            track
                .insert_key(CurveKey::new(Tick(i), 5., linear_tangent()))
                .unwrap(),
        );
    }
    assert_eq!(track.envelope().cached_full_bounds(300), None);
    let expected = track.query_range_bounds(Tick(0), Tick(300));
    assert!(expected.is_some());
    assert_eq!(track.envelope().cached_full_bounds(299), None);
    track.add_modifier(limits()).unwrap();
    assert_eq!(track.envelope().cached_full_bounds(300), expected);
    track.update_modifier(0, wave()).unwrap();
    track.add_modifier(limits()).unwrap();
    track.reorder_modifiers(&[1, 0]).unwrap();
    track.remove_modifier(1).unwrap();
    track.set_modifiers(vec![]).unwrap();
    assert_eq!(track.envelope().cached_full_bounds(300), expected);
    track.remove_key(last.unwrap()).unwrap();
    assert_eq!(track.envelope().cached_full_bounds(300), None);
}

#[test]
fn culling_matches_unpruned_projection_and_graph_hits() {
    use crate::interaction::HitTest;
    for mode in [
        Extrapolation::Hold,
        Extrapolation::Linear,
        Extrapolation::Cycle,
        Extrapolation::PingPong,
        Extrapolation::CycleWithOffset,
    ] {
        let mut doc = TimelineDoc::new(DocId(93));
        for n in 0..5 {
            let mut track = CurveTrack::default();
            track.pre_extrapolation = mode;
            track.post_extrapolation = mode;
            for i in 0..=320 {
                let value = match n {
                    0 if i >= 300 => 0.,
                    2 => 0.,
                    3 => 10. + f64::from(i) / 32.,
                    _ => 10.,
                };
                let mut k = CurveKey::new(
                    Tick(i.into()),
                    value,
                    match i % 3 {
                        0 => linear_tangent(),
                        1 => step_tangent(),
                        _ => cubic_tangent(-0.3, 0.1, 0.3, -0.1),
                    },
                );
                if i == 302 && n == 0 {
                    k.pre_value = Some(1.);
                }
                track.insert_key(k).unwrap();
            }
            track.query_range_bounds(Tick(0), Tick(320));
            if n == 1 {
                track.add_modifier(limits()).unwrap();
            }
            if n == 2 {
                track.add_modifier(wave()).unwrap();
            }
            doc.add_track(None, TrackKind::Curve(track)).unwrap();
        }
        for (y_mode, lock) in [
            (YAxisMode::Raw, None),
            (YAxisMode::GroupedByUnit, None),
            (YAxisMode::Normalized, None),
            (YAxisMode::Normalized, Some((-2., 2.))),
            (YAxisMode::Raw, Some((-1., 1.))),
        ] {
            let mut vp = viewport(510., -50, 420.);
            vp.mode = ViewMode::GraphEditor { y_mode };
            let input = ViewOverlayInput {
                extremum_lock: lock,
                ..Default::default()
            };
            let mut on = TimelineViewSnapshot::default();
            let mut off = TimelineViewSnapshot::default();
            off.disable_culling = true;
            for snapshot in [&mut on, &mut off] {
                build_view_snapshot(&mut doc, ReadView::Committed, &vp, &input, snapshot).unwrap();
            }
            assert_eq!(on.curve_offsets, off.curve_offsets);
            assert_eq!(on.curve_segments, off.curve_segments);
            assert_eq!(on.polyline_points, off.polyline_points);
            assert_eq!(on.graph_keys, off.graph_keys);
            if y_mode == YAxisMode::Raw && lock.is_none() {
                assert_ne!(on.curve_segments_for(1).len(), 0);
                assert_eq!(on.graph_keys_for(1), []);
                assert_eq!(on.curve_segments_for(2), []);
                assert_ne!(on.graph_keys_for(2).len(), 0);
                // The last authored outgoing tangent sends the linear tail back into view.
                assert_eq!(
                    on.curve_segments_for(4).is_empty(),
                    mode != Extrapolation::Linear
                );
            }
            let hit = |k: &crate::view::VisibleGraphKey| {
                HitTest::new(&doc, &vp, ReadView::Committed, input).hit_test(k.position_px.into())
            };
            for (a, b) in on.graph_keys.iter().zip(&off.graph_keys).step_by(31) {
                assert_eq!(hit(a), hit(b));
            }
        }
    }
}

#[test]
fn sampled_edges_and_cycles_distinguish_clips_from_seams() {
    use crate::view::bezier_clip::PolylineWriter;
    let rect = PixelRect {
        width: 10.,
        top: 0.,
        bottom: 10.,
    };
    let style = CurveStyle::authored(TrackId::default());
    let mut points = Vec::new();
    let mut writer = PolylineWriter::new(&mut points, rect, style.endpoints);
    assert_eq!(writer.line([0., 5.], [4., 12.]), None);
    let (_, first) = writer.line([4., 12.], [9., 5.]).unwrap();
    let (_, last) = writer.finish().unwrap();
    assert_eq!(first.start, End::AUTHORED_KNOT);
    assert!(first.end.contains(End::CLIPPED_Y));
    assert_eq!(last.start, first.end);
    assert_eq!(last.end, End::AUTHORED_KNOT);
    let mut track = CurveTrack::default();
    track.post_extrapolation = Extrapolation::Cycle;
    for i in 0..2 {
        track
            .insert_key(CurveKey::new(Tick(i * 10), i as f64, linear_tangent()))
            .unwrap();
    }
    let mut doc = TimelineDoc::new(DocId(94));
    doc.add_track(None, TrackKind::Curve(track)).unwrap();
    let out = build(&mut doc, &viewport(160., 5, 10.));
    assert!(out.curve_segments.iter().any(|s|matches!(s,VisibleCurveSegment::Line{origin,endpoints,..} if origin.contains(Origin::EXTRAPOLATED|Origin::JUMP_CONNECTOR)&&endpoints.start.contains(End::CYCLE_SEAM|End::DISCONTINUITY))));
    assert!(out.curve_segments.iter().any(|s|matches!(s,VisibleCurveSegment::Line{origin,endpoints,..} if !origin.contains(Origin::EXTRAPOLATED)&&endpoints.start.is_clipped())));
}

#[test]
fn wide_window_keeps_subpixel_envelope_on_column_boundary() {
    let mut doc = TimelineDoc::new(DocId(901));
    let mut track = CurveTrack::default();
    for i in -16..=16 {
        let value = if i % 2 == 0 { -1. } else { 1. };
        track
            .insert_key(CurveKey::new(
                Tick((1_i64 << 61) + i),
                value,
                linear_tangent(),
            ))
            .unwrap();
    }
    doc.add_track(None, TrackKind::Curve(track)).unwrap();
    let mut vp = viewport(8., 0, (1_i64 << 62) as f64);
    vp.dense_curve_output = Output::Envelope;
    let out = build(&mut doc, &vp);
    let axis = out.value_axis(&vp).unwrap();
    assert!(
        out.m4_spans
            .iter()
            .any(|s| s.min_y <= axis.value_to_y_f32(1.) && s.max_y >= axis.value_to_y_f32(-1.))
    );
    assert_eq!(out.m4_spans.first().unwrap().x0, 3.);
    assert_eq!(out.m4_spans.last().unwrap().x1, 5.);
}

#[test]
fn wide_linear_tail_bounds_match_scan_and_pyramid() {
    let mut track = CurveTrack::default();
    let span = 1_i64 << 60;
    for i in -256..=0 {
        track
            .insert_key(CurveKey::new(Tick(i - span), span as f64, linear_tangent()))
            .unwrap();
    }
    track
        .insert_key(CurveKey::new(Tick(0), 0., linear_tangent()))
        .unwrap();
    let (lo, hi) = (TickReal::from_tick(Tick(-8)), TickReal::from_tick(Tick(-4)));
    let scan = track.samples().span_range_bounds(lo, hi).unwrap();
    track.query_range_bounds(Tick(-span - 256), Tick(0));
    assert!(track.envelope().cached_full_bounds(257).is_some());
    let pyramid = track.query_range_bounds(lo, hi).unwrap();
    assert_eq!((scan.min_v, scan.max_v), (4., 8.));
    assert_eq!(scan, pyramid);
}

#[test]
fn warm_culling_preserves_first_dual_value_jump() {
    let mut doc = TimelineDoc::new(DocId(902));
    let mut track = CurveTrack::default();
    track.pre_extrapolation = Extrapolation::Linear;
    for i in 0..=256 {
        let mut key = CurveKey::new(Tick(i), 10., linear_tangent());
        if i == 0 {
            key.pre_value = Some(-10.);
            // Even the last representable time before zero samples above the
            // viewport. Only the incoming limit exposes the vertical jump.
            key.tangent.in_dt = -1e-21;
            key.tangent.in_dv = 1.;
        }
        track.insert_key(key).unwrap();
    }
    let id = doc.add_track(None, TrackKind::Curve(track)).unwrap();
    let vp = viewport(960., -5, 16.);
    let cold = build(&mut doc, &vp);
    assert!(crate::eval::evaluate_curve_at(&doc, id, TickReal(-1), None).unwrap() > vp.value_max);
    assert!(cold.curve_segments.iter().any(|segment| matches!(
        segment, VisibleCurveSegment::Line {origin,..} if origin.contains(Origin::JUMP_CONNECTOR)
    )));
    doc.query_curve_range_bounds(id, ReadView::Committed, Tick(0).into(), Tick(256).into())
        .unwrap();
    assert!(
        doc.curve_track(id)
            .unwrap()
            .envelope()
            .cached_full_bounds(256)
            .is_some()
    );
    assert_eq!(cold.curve_segments, build(&mut doc, &vp).curve_segments);
}

#[test]
fn right_viewport_endpoint_remains_authored() {
    let mut doc = TimelineDoc::new(DocId(903));
    let mut track = CurveTrack::default();
    for tick in [0, 29] {
        track
            .insert_key(CurveKey::new(Tick(tick), 0., linear_tangent()))
            .unwrap();
    }
    doc.add_track(None, TrackKind::Curve(track)).unwrap();
    let out = build(&mut doc, &viewport(960., 0, 29.));
    let VisibleCurveSegment::Line { endpoints, p1, .. } = out.curve_segments[0] else {
        panic!()
    };
    assert_eq!(endpoints.end, End::AUTHORED_KNOT);
    assert_eq!(p1[0], 960.);
}

#[test]
fn boundary_vertex_marks_polyline_exit_and_entry() {
    use crate::view::bezier_clip::PolylineWriter;
    let rect = PixelRect {
        width: 10.,
        top: 0.,
        bottom: 10.,
    };
    let mut points = Vec::new();
    let mut writer = PolylineWriter::new(
        &mut points,
        rect,
        CurveStyle::authored(TrackId::default()).endpoints,
    );
    assert!(writer.line([0., 5.], [4., 10.]).is_none());
    let (_, first) = writer.line([4., 10.], [8., 15.]).unwrap();
    assert_eq!(first.start, End::AUTHORED_KNOT);
    assert_eq!(first.end, End::CONTINUES | End::CLIPPED_Y);
    assert!(writer.line([8., 15.], [9., 10.]).is_none());
    assert!(writer.line([9., 10.], [10., 5.]).is_none());
    let (_, last) = writer.finish().unwrap();
    assert_eq!(last.start, End::CONTINUES | End::CLIPPED_Y);
    assert_eq!(last.end, End::AUTHORED_KNOT);
}

#[test]
fn modified_segments_split_at_authored_domain() {
    let mut doc = TimelineDoc::new(DocId(904));
    let mut track = CurveTrack::default();
    for tick in [3, 7] {
        track
            .insert_key(CurveKey::new(Tick(tick), 0., linear_tangent()))
            .unwrap();
    }
    track.add_modifier(limits()).unwrap();
    doc.add_track(None, TrackKind::Curve(track)).unwrap();
    let out = build(&mut doc, &viewport(100., 0, 10.));
    assert_eq!(out.curve_segments.len(), 3);
    for (j, s) in out.curve_segments.iter().enumerate() {
        let VisibleCurveSegment::Polyline {
            origin,
            point_start,
            point_len,
            ..
        } = *s
        else {
            panic!()
        };
        assert_eq!(origin.contains(Origin::EXTRAPOLATED), j != 1);
        assert_eq!(out.polyline_points[point_start][0], [0., 30., 70.][j]);
        assert_eq!(
            out.polyline_points[point_start + point_len - 1][0],
            [30., 70., 100.][j]
        );
    }
}
