use crate::curve::{BakeOptions, BakeStep, SpanValueBounds, plan_bake_modifiers};
use crate::eval::evaluate_curve_at_view;
use crate::id::SessionId;
use crate::model::preview::{KeyCollisionPolicy, ReadView};
use crate::transaction::{EditDelta, EditOp, EditOutcome, HistoryStack, apply_delta};
use crate::view::{
    TimelineViewSnapshot, ViewMode, ViewOverlayInput, Viewport2D, YAxisMode, build_view_snapshot,
};

use super::*;

#[test]
fn modifier_bounds_split_ranges_and_query_the_stepped_domain() {
    let mut curve = CurveTrack::default();
    curve.insert_key(key(0, 100.0)).unwrap();
    curve.insert_key(key(10, 0.0)).unwrap();
    curve.insert_key(key(20, 20.0)).unwrap();
    curve
        .set_modifiers(vec![
            CurveModifier::Stepped {
                step_ticks: Tick(10),
                offset_ticks: Tick::ZERO,
                range: Some(TickRange::try_new(Tick(6), Tick(3)).unwrap()),
            },
            CurveModifier::Wave {
                shape: WaveShape::Sine,
                blend: WaveBlend::Additive,
                period_ticks: 5.0,
                amplitude: 5.0,
                phase: 0.0,
                offset: 10.0,
                range: Some(TickRange::try_new(Tick(7), Tick(1)).unwrap()),
            },
        ])
        .unwrap();
    let bound = curve.query_range_bounds(Tick(6), Tick(9)).unwrap();
    close(bound.min_v, 10.0);
    close(bound.max_v, 115.0);
    assert_eq!(
        curve.query_range_bounds_cached(Tick(6).into(), Tick(9).into()),
        Some(bound)
    );
    let end = curve.query_range_bounds(Tick(8), Tick(9)).unwrap();
    close(end.min_v, 10.0);
    close(end.max_v, 100.0);

    // Exterior stepping must map through the original extrapolation mode first.
    curve.pre_extrapolation = Extrapolation::Linear;
    curve
        .set_modifiers(vec![CurveModifier::Stepped {
            step_ticks: Tick(10),
            offset_ticks: Tick::ZERO,
            range: None,
        }])
        .unwrap();
    assert_eq!(
        curve.query_range_bounds(Tick(-9), Tick(-1)),
        Some(SpanValueBounds {
            min_v: 200.0,
            max_v: 200.0
        })
    );
    curve.pre_extrapolation = Extrapolation::CycleWithOffset;
    let mut doc = TimelineDoc::new(DocId(104));
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let bounds = doc
        .query_curve_range_bounds(
            track,
            ReadView::Committed,
            Tick(-15).into(),
            Tick(-1).into(),
        )
        .unwrap()
        .unwrap();
    for t in -15..=-1 {
        let v = evaluate_curve_at(&doc, track, Tick(t).into(), None).unwrap();
        assert!(bounds.min_v <= v && v <= bounds.max_v);
    }
}

#[test]
fn modifier_interval_product_noise_and_limits_follow_stack_order() {
    let mut curve = CurveTrack::default();
    curve.insert_key(key(0, -2.0)).unwrap();
    curve.insert_key(key(10, 3.0)).unwrap();
    curve
        .set_modifiers(vec![
            CurveModifier::Wave {
                shape: WaveShape::Triangle,
                blend: WaveBlend::Multiplicative,
                period_ticks: 3.0,
                amplitude: 2.0,
                phase: 0.0,
                offset: -1.0,
                range: None,
            },
            CurveModifier::Noise {
                scale_ticks: 1.5,
                strength: -2.0,
                phase_ticks: 0.0,
                seed: 42,
                octaves: 6,
                range: None,
            },
            CurveModifier::Limits {
                min_v: Some(-8.0),
                max_v: Some(7.0),
                range: None,
            },
        ])
        .unwrap();
    assert_eq!(
        curve.query_range_bounds(Tick(0), Tick(10)),
        Some(SpanValueBounds {
            min_v: -8.0,
            max_v: 7.0
        })
    );
    curve.reorder_modifiers(&[2, 0, 1]).unwrap();
    assert_eq!(
        curve.query_range_bounds(Tick(0), Tick(10)),
        Some(SpanValueBounds {
            min_v: -11.0,
            max_v: 8.0
        })
    );
}

#[test]
fn modified_bounds_include_precise_values_at_wide_span_endpoints() {
    let mut curve = CurveTrack::default();
    curve.insert_key(key(i64::MIN, 1e18)).unwrap();
    curve.insert_key(key(i64::MAX, 0.0)).unwrap();
    curve
        .add_modifier(CurveModifier::Limits {
            min_v: None,
            max_v: None,
            range: None,
        })
        .unwrap();
    let mut doc = TimelineDoc::new(DocId(111));
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    for time in [
        TickReal(TickReal::from_tick(Tick::MAX).0 - 1),
        Tick(i64::MAX - 1).into(),
    ] {
        let value = evaluate_curve_at(&doc, track, time, None).unwrap();
        assert!(value > 0.0);
        let bounds = doc
            .query_curve_range_bounds(track, ReadView::Committed, time, time)
            .unwrap()
            .unwrap();
        assert!(bounds.min_v <= value && value <= bounds.max_v);
        assert_eq!(
            doc.query_curve_range_bounds_cached(track, ReadView::Committed, time, time)
                .unwrap(),
            Some(bounds)
        );
    }
}

#[test]
fn modified_projection_includes_subpixel_range_boundaries() {
    let mut doc = TimelineDoc::new(DocId(112));
    let mut curve = CurveTrack::default();
    curve
        .add_modifier(constant_wave(
            50.0,
            Some(TickRange::try_new(Tick(1), Tick(1)).unwrap()),
        ))
        .unwrap();
    doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let viewport = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: 1_000_000.0,
        canvas_px: (100.0, 200.0),
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::Normalized,
        },
        ..Viewport2D::default()
    };
    let mut snapshot = TimelineViewSnapshot::default();
    let overlay = ViewOverlayInput::default();
    build_view_snapshot(
        &mut doc,
        ReadView::Committed,
        &viewport,
        &overlay,
        &mut snapshot,
    )
    .unwrap();
    let bounds = snapshot.y_axis_info.normalization_ranges[0];
    assert_eq!((bounds.min, bounds.max), (0.0, 50.0));
    let (top, bottom) = viewport.pane_y_ranges().graph.unwrap();
    assert!(snapshot.polyline_points.iter().any(|point| point[1] == top));
    assert!(
        snapshot
            .polyline_points
            .iter()
            .any(|point| point[1] == bottom)
    );
    let alloc = allocation_counter::measure(|| {
        build_view_snapshot(
            &mut doc,
            ReadView::Committed,
            &viewport,
            &overlay,
            &mut snapshot,
        )
        .unwrap();
    });
    assert_eq!(alloc.bytes_total, 0);
}

#[test]
fn preview_bounds_and_snapshot_use_modified_result_and_runtime_identity() {
    let mut doc = TimelineDoc::new(DocId(105));
    let mut curve = CurveTrack::default();
    curve.insert_key(key(0, 0.0)).unwrap();
    curve.insert_key(key(10, 10.0)).unwrap();
    curve.add_modifier(constant_wave(20.0, None)).unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let mut other = doc.clone();
    let lease = doc
        .begin_lease(SessionId(1), &[track], KeyCollisionPolicy::Reject)
        .unwrap();
    doc.update_lease_curve(lease, track, |key| {
        Ok(CurveKey {
            value: key.begin.value + 5.0,
            ..key.begin
        })
    })
    .unwrap();
    let view = ReadView::Preview(lease);
    let bounds = SpanValueBounds {
        min_v: 25.0,
        max_v: 35.0,
    };
    assert_eq!(
        doc.query_curve_range_bounds(track, view, Tick(0).into(), Tick(10).into())
            .unwrap(),
        Some(bounds)
    );
    assert_eq!(
        doc.query_curve_range_bounds_cached(track, view, Tick(0).into(), Tick(10).into())
            .unwrap(),
        Some(bounds)
    );
    assert_eq!(
        evaluate_curve_at_view(&doc, track, view, Tick(5).into(), None).unwrap(),
        30.0
    );
    let viewport = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: 10.0,
        canvas_px: (100.0, 100.0),
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::Normalized,
        },
        ..Viewport2D::default()
    };
    let overlay = ViewOverlayInput::default();
    let mut snapshot = TimelineViewSnapshot::default();
    build_view_snapshot(&mut doc, view, &viewport, &overlay, &mut snapshot).unwrap();
    let normalization = snapshot.y_axis_info.normalization_ranges[0];
    assert_eq!((normalization.min, normalization.max), (25.0, 35.0));
    assert_ne!(snapshot.polyline_points, [] as [[f32; 2]; 0]);
    let alloc = allocation_counter::measure(|| {
        build_view_snapshot(&mut doc, view, &viewport, &overlay, &mut snapshot).unwrap();
    });
    assert_eq!(alloc.bytes_total, 0);
    // Equal archive and publication stamps still produce distinct snapshot identities.
    doc.cancel_lease(lease).unwrap();
    let mut twin = TimelineDoc::try_from(TimelineDocDto::from(&doc)).unwrap();
    doc.edit_curve_track(track, |curve| curve.set_default_value(1.0))
        .unwrap();
    twin.edit_curve_track(track, |curve| curve.set_default_value(2.0))
        .unwrap();
    build_view_snapshot(
        &mut doc,
        ReadView::Committed,
        &viewport,
        &overlay,
        &mut snapshot,
    )
    .unwrap();
    let first = snapshot.identity.unwrap();
    build_view_snapshot(
        &mut twin,
        ReadView::Committed,
        &viewport,
        &overlay,
        &mut snapshot,
    )
    .unwrap();
    let second = snapshot.identity.unwrap();
    assert_eq!(first.doc_id, second.doc_id);
    assert_eq!(first.history_head, second.history_head);
    assert_eq!(first.publish_rev, second.publish_rev);
    assert_ne!(first, second);
    assert_eq!(second.instance_id, twin.instance_id());
    // A clone owns a separate committed document and can build its own snapshot.
    build_view_snapshot(
        &mut other,
        ReadView::Committed,
        &viewport,
        &overlay,
        &mut snapshot,
    )
    .unwrap();
    assert_eq!(snapshot.identity.unwrap().instance_id, other.instance_id());
}

#[test]
fn modifier_and_hermite_ops_publish_atomically_in_both_staging_paths() {
    for structural in [false, true] {
        let mut doc = TimelineDoc::new(DocId(106));
        let mut curve = CurveTrack::default();
        curve.insert_key(key(0, 2.0)).unwrap();
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        let quat = doc
            .add_track(None, TrackKind::Quat(QuatTrack::default()))
            .unwrap();
        let lease = doc
            .begin_lease(SessionId(2), &[track], KeyCollisionPolicy::Reject)
            .unwrap();
        let invalid = EditDelta::new(
            &doc,
            vec![
                EditOp::AddCurveModifier {
                    track,
                    modifier: constant_wave(1.0, None),
                },
                EditOp::UpdateCurveModifier {
                    track,
                    index: 10,
                    modifier: constant_wave(2.0, None),
                },
            ],
        );
        let head = doc.history_head();
        assert!(apply_delta(&mut doc, &invalid).is_err());
        assert_eq!(doc.history_head(), head);
        assert_eq!(doc.preview().active_lease(), Some(lease));
        assert_eq!(doc.curve_track(track).unwrap().modifiers(), []);
        let two = constant_wave(2.0, None);
        let five = constant_wave(5.0, None);
        let mut operations = vec![
            EditOp::SetCurveModifiers {
                track,
                modifiers: vec![five],
            },
            EditOp::AddCurveModifier {
                track,
                modifier: two,
            },
            EditOp::UpdateCurveModifier {
                track,
                index: 0,
                modifier: constant_wave(3.0, None),
            },
            EditOp::ReorderCurveModifiers {
                track,
                order: vec![1, 0],
            },
            EditOp::RemoveCurveModifier { track, index: 1 },
            EditOp::InsertQuatHermiteKey {
                interp: crate::curve::QuatInterp::CubicHermite,
                track: quat,
                tick: Tick(0),
                quat: [0.0, 0.0, 0.0, 1.0],
                in_tangent: [0.0; 4],
                out_tangent: [0.0; 4],
            },
            EditOp::UpdateQuatHermiteKey {
                interp: crate::curve::QuatInterp::CubicHermite,
                track: quat,
                id: crate::KeyId::from_raw(0, 1),
                tick: Tick(1),
                quat: [0.0, 0.0, 0.0, 1.0],
                in_tangent: [0.0; 4],
                out_tangent: [1.0, 0.0, 0.0, 0.0],
            },
        ];
        if structural {
            operations.push(EditOp::AddTrack {
                parent: None,
                kind: TrackKind::Group,
            });
        }
        let rev = doc.publish_rev();
        let delta = EditDelta::new(&doc, operations);
        let mut history = HistoryStack::default();
        history
            .record(
                apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap(),
                "Edit modifiers and Hermite",
            )
            .unwrap();
        assert_eq!(doc.history_head().0, head.0 + 1);
        assert_eq!(doc.publish_rev(), rev + 1);
        assert_eq!(doc.track(track).unwrap().revision(), rev + 1);
        assert_eq!(doc.track(quat).unwrap().revision(), rev + 1);
        assert!(doc.preview().active_lease().is_none());
        assert_eq!(doc.curve_track(track).unwrap().modifiers(), &[two]);
        let TrackKind::Quat(q) = doc.track(quat).unwrap().kind() else {
            panic!("quat track")
        };
        assert_eq!(q.times(), &[Tick(1)]);
        assert_eq!(q.out_tangents(), &[[1.0, 0.0, 0.0, 0.0]]);
        history.undo(&mut doc).unwrap();
        assert_eq!(doc.curve_track(track).unwrap().modifiers(), []);
        let TrackKind::Quat(q) = doc.track(quat).unwrap().kind() else {
            panic!("quat track")
        };
        assert!(q.times().is_empty() && q.in_tangents().is_empty() && q.out_tangents().is_empty());
        history.redo(&mut doc).unwrap();
        assert_eq!(doc.curve_track(track).unwrap().modifiers(), &[two]);
    }
}

#[test]
fn baking_modifiers_replaces_samples_and_clears_stack_in_one_delta() {
    let mut doc = TimelineDoc::new(DocId(107));
    let mut curve = CurveTrack::default();
    curve.insert_key(key(0, 0.0)).unwrap();
    curve.insert_key(key(10, 10.0)).unwrap();
    curve.set_modifiers(vec![constant_wave(7.0, None)]).unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let options = BakeOptions::new(BakeStep::FixedTickStep(Tick(5)));
    let expected = [7.0, 12.0, 17.0];
    let delta = plan_bake_modifiers(&doc, track, ReadView::Committed, options)
        .unwrap()
        .into_delta()
        .unwrap();
    assert!(
        matches!(delta.forward_ops.as_slice(), [EditOp::ReplaceCurveRange { .. }, EditOp::SetCurveModifiers { modifiers, .. }] if modifiers.is_empty())
    );
    let mut history = HistoryStack::default();
    let head = doc.history_head();
    history
        .record(
            apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap(),
            "Bake modifiers",
        )
        .unwrap();
    assert_eq!(doc.history_head().0, head.0 + 1);
    let baked = doc.curve_track(track).unwrap();
    assert_eq!(baked.values(), &expected);
    assert_eq!(baked.modifiers(), []);
    assert!(matches!(
        plan_bake_modifiers(&doc, track, ReadView::Committed, options).unwrap(),
        EditOutcome::NoChange
    ));
    history.undo(&mut doc).unwrap();
    assert_eq!(
        doc.curve_track(track).unwrap().modifiers(),
        &[constant_wave(7.0, None)]
    );
    history.redo(&mut doc).unwrap();
    assert_eq!(doc.curve_track(track).unwrap().values(), &expected);

    let empty = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    doc.edit_curve_track(empty, |curve| curve.add_modifier(constant_wave(3.0, None)))
        .unwrap();
    let delta = plan_bake_modifiers(
        &doc,
        empty,
        ReadView::Committed,
        BakeOptions {
            range: Some((Tick(0), Tick(10))),
            ..options
        },
    )
    .unwrap()
    .into_delta()
    .unwrap();
    apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
    assert_eq!(doc.curve_track(empty).unwrap().values(), &[3.0; 3]);
}

#[test]
fn live_generation_high_water_survives_undo_and_archive_reload() {
    let mut doc = TimelineDoc::new(DocId(108));
    let mut curve = CurveTrack::default();
    let curve_key = curve.insert_key(key(0, 1.0)).unwrap();
    let curve_track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let mut quat = QuatTrack::default();
    let identity = [0.0, 0.0, 0.0, 1.0];
    let quat_key = quat
        .insert_key(Tick(0), identity, QuatInterp::Slerp)
        .unwrap();
    let quat_track = doc.add_track(None, TrackKind::Quat(quat)).unwrap();
    let mut discrete = DiscreteTrack::default();
    let discrete_key = discrete.insert_key(Tick(0), PayloadId(1)).unwrap();
    let discrete_track = doc.add_track(None, TrackKind::Discrete(discrete)).unwrap();
    let clip_track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let clip_id = doc.add_clip(clip_track, clip(0, 10)).unwrap();
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let deltas = vec![
        EditOp::RemoveCurveKey {
            track: curve_track,
            id: curve_key,
        },
        EditOp::InsertCurveKey {
            track: curve_track,
            key: key(2, 2.0),
        },
        EditOp::RemoveQuatKey {
            track: quat_track,
            id: quat_key,
        },
        EditOp::InsertQuatHermiteKey {
            interp: crate::curve::QuatInterp::CubicHermite,
            track: quat_track,
            tick: Tick(2),
            quat: identity,
            in_tangent: [0.0; 4],
            out_tangent: [0.0; 4],
        },
        EditOp::RemoveDiscreteKey {
            track: discrete_track,
            id: discrete_key,
        },
        EditOp::InsertDiscreteKey {
            track: discrete_track,
            tick: Tick(2),
            payload: PayloadId(2),
        },
        EditOp::RemoveClip {
            track: clip_track,
            id: clip_id,
        },
        EditOp::AddClip {
            track: clip_track,
            clip: clip(10, 20),
        },
        EditOp::RemoveTrack { track: group },
        EditOp::AddTrack {
            parent: None,
            kind: TrackKind::Group,
        },
    ];
    let mut history = HistoryStack::default();
    let delta = EditDelta::new(&doc, deltas);
    history
        .record(
            apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap(),
            "Reuse slots",
        )
        .unwrap();
    let branch = TimelineDocDto::from(&doc);
    let TrackKindDto::Curve(curve) = &branch.tracks.live[0].1.kind else {
        panic!("curve DTO")
    };
    let TrackKindDto::Quat(quat) = &branch.tracks.live[1].1.kind else {
        panic!("quat DTO")
    };
    let TrackKindDto::Discrete(discrete) = &branch.tracks.live[2].1.kind else {
        panic!("discrete DTO")
    };
    let abandoned_keys = [
        curve.dense_to_key[0],
        quat.dense_to_key[0],
        discrete.dense_to_key[0],
    ];
    let abandoned_clip = branch.clips.live[0].0;
    let abandoned_track = branch.tracks.live.last().unwrap().0;
    assert_eq!(abandoned_track.index(), group.index());
    assert_eq!(abandoned_clip.index(), clip_id.index());
    assert_eq!(abandoned_keys.map(crate::KeyId::generation), [2; 3]);
    history.undo(&mut doc).unwrap();

    let archive = TimelineDocDto::from(&doc);
    assert_eq!(
        archive.tracks.high_water,
        [(group.index(), abandoned_track.generation())]
    );
    assert_eq!(
        archive.clips.high_water,
        [(clip_id.index(), abandoned_clip.generation())]
    );
    let TrackKindDto::Curve(curve) = &archive.tracks.live[0].1.kind else {
        panic!("curve DTO")
    };
    let TrackKindDto::Quat(quat) = &archive.tracks.live[1].1.kind else {
        panic!("quat DTO")
    };
    let TrackKindDto::Discrete(discrete) = &archive.tracks.live[2].1.kind else {
        panic!("discrete DTO")
    };
    assert_eq!(curve.dense_to_key, [curve_key]);
    assert_eq!(quat.dense_to_key, [quat_key]);
    assert_eq!(discrete.dense_to_key, [discrete_key]);
    assert_eq!(
        curve.key_high_water,
        [(curve_key.index(), abandoned_keys[0].generation())]
    );
    assert_eq!(
        quat.key_high_water,
        [(quat_key.index(), abandoned_keys[1].generation())]
    );
    assert_eq!(
        discrete.key_high_water,
        [(discrete_key.index(), abandoned_keys[2].generation())]
    );

    let restored = TimelineDoc::try_from(archive).unwrap();
    #[cfg(feature = "serde")]
    let restored = {
        let json = serde_json::to_string(&restored).unwrap();
        let decoded: TimelineDoc = serde_json::from_str(&json).unwrap();
        assert_eq!(serde_json::to_string(&decoded).unwrap(), json);
        decoded
    };
    let mut restored = restored;
    let new_curve = restored
        .edit_curve_track(curve_track, |curve| {
            curve.remove_key(curve_key)?;
            curve.insert_key(key(4, 4.0))
        })
        .unwrap();
    let new_quat = restored
        .edit_quat_track(quat_track, |quat| {
            quat.remove_key(quat_key)?;
            quat.insert_key(Tick(4), identity, QuatInterp::Slerp)
        })
        .unwrap();
    let new_discrete = restored
        .edit_discrete_track(discrete_track, |discrete| {
            discrete.remove_key(discrete_key)?;
            discrete.insert_key(Tick(4), PayloadId(4))
        })
        .unwrap();
    for (fresh, old) in [new_curve, new_quat, new_discrete]
        .into_iter()
        .zip(abandoned_keys)
    {
        assert_eq!(fresh.index(), old.index());
        assert!(fresh.generation() > old.generation());
    }
    restored.remove_clip(clip_track, clip_id).unwrap();
    let new_clip = restored.add_clip(clip_track, clip(0, 10)).unwrap();
    assert_eq!(new_clip.index(), abandoned_clip.index());
    assert!(new_clip.generation() > abandoned_clip.generation());
    restored.remove_track(group).unwrap();
    let new_track = restored.add_track(None, TrackKind::Group).unwrap();
    assert_eq!(new_track.index(), abandoned_track.index());
    assert!(new_track.generation() > abandoned_track.generation());
}
