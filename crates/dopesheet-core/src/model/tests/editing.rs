use super::*;
use crate::error::CoreError;
use crate::id::SessionId;
use crate::model::preview::{KeyCollisionPolicy, ReadView, ResolvedCurveTrack};

#[test]
fn envelope_keeps_span_63_and_clips_extrema_with_no_keys_inside() {
    let mut curve = CurveTrack::default();
    for index in 0..140 {
        let mut tangent = KeyTangent::default();
        if index == 63 {
            tangent.out_dt = 10.0 / 3.0;
            tangent.out_dv = 12.0;
        } else if index == 64 {
            tangent.in_dt = -10.0 / 3.0;
            tangent.in_dv = 12.0;
        }
        curve
            .insert_key(CurveKey::new(Tick(index * 10), 0.0, tangent))
            .unwrap();
    }
    let peak = curve.query_range_bounds(Tick(634), Tick(636)).unwrap();
    close(peak.max_v, 9.0);
    close(peak.min_v, 8.64);
    let left_flank = curve.query_range_bounds(Tick(631), Tick(632)).unwrap();
    close(left_flank.min_v, 3.24);
    close(left_flank.max_v, 5.76);
    close(
        curve.query_range_bounds(Tick(0), Tick(1390)).unwrap().max_v,
        9.0,
    );
    close(
        curve.query_range_bounds(Tick(0), Tick(640)).unwrap().max_v,
        9.0,
    );
    let right = curve.dense_to_key()[64];
    let mut changed = curve.key(right).unwrap();
    changed.pre_value = Some(60.0);
    curve.update_key(right, changed).unwrap();
    let updated = curve.query_range_bounds(Tick(0), Tick(1390)).unwrap();
    assert!(updated.max_v > 60.0);
    curve.remove_key(right).unwrap();
    assert!(curve.query_range_bounds(Tick(0), Tick(1390)).unwrap().max_v < 12.0);
}

#[test]
fn coincident_gesture_keeps_ids_projects_two_sides_and_allocates_zero_bytes() {
    let mut doc = TimelineDoc::new(DocId(6));
    let mut curve = CurveTrack::default();
    let a = curve
        .insert_key(CurveKey {
            pre_value: Some(-4.0),
            ..key(1, 1.0)
        })
        .unwrap();
    let b = curve.insert_key(key(3, 3.0)).unwrap();
    let c = curve.insert_key(key(4, 4.0)).unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let head = doc.history_head();
    doc.prewarm_preview(&[track]).unwrap();
    let lease = doc
        .begin_lease(SessionId(1), &[track], KeyCollisionPolicy::DualValuedKnot)
        .unwrap();
    let allocations = allocation_counter::measure(|| {
        doc.update_lease_curve(lease, track, |key| {
            Ok(CurveKey {
                tick: if key.id == c { Tick(4) } else { Tick(2) },
                ..key.begin
            })
        })
        .unwrap();
        let bounds = doc
            .query_curve_range_bounds(
                track,
                ReadView::Preview(lease),
                Tick(2).into(),
                Tick(4).into(),
            )
            .unwrap()
            .unwrap();
        assert_eq!(bounds.max_v, 4.0);
    });
    assert_eq!(allocations.bytes_total, 0);
    assert_eq!(allocations.count_total, 0);
    let ResolvedCurveTrack::Preview(preview) = doc
        .resolve_curve_track(track, ReadView::ActivePreview)
        .unwrap()
    else {
        panic!("preview")
    };
    assert_eq!(
        preview
            .gesture_keys()
            .iter()
            .map(|key| key.id)
            .collect::<Vec<_>>(),
        [a, b, c]
    );
    assert_eq!(preview.gesture_keys()[0].begin.tick, Tick(1));
    assert_eq!(preview.gesture_keys()[0].current.tick, Tick(2));
    assert_eq!(preview.gesture_keys()[1].current.tick, Tick(2));
    let projected = preview.projected();
    assert_eq!(projected.samples().times(), &[Tick(2), Tick(4)]);
    assert_eq!(projected.left_in_value(0), Some(-4.0));
    assert_eq!(projected.right_out_value(0), Some(3.0));
    assert_eq!(projected.exact_value(0), Some(3.0));
    assert_eq!(projected.survivor_map(), &[(a, b), (b, b), (c, c)]);
    assert_eq!(
        doc.resolve_curve_track(track, ReadView::Committed)
            .unwrap()
            .samples()
            .times(),
        &[Tick(1), Tick(3), Tick(4)]
    );
    let proposal = doc.commit_lease(lease).unwrap();
    assert_eq!(proposal.stamp.history_head, head);
    assert_eq!(proposal.curves[0].keys.len(), 2);
    assert_eq!(doc.history_head(), head);
    assert!(matches!(
        doc.resolve_curve_track(track, ReadView::ActivePreview)
            .unwrap(),
        ResolvedCurveTrack::Committed(_)
    ));
}

#[test]
fn external_commit_invalidates_the_lease_and_stale_cancel_is_a_noop() {
    let mut doc = TimelineDoc::new(DocId(7));
    let mut curve = CurveTrack::default();
    let first = curve.insert_key(key(2, 1.0)).unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let lease = doc
        .begin_lease(SessionId(1), &[track], KeyCollisionPolicy::default())
        .unwrap();
    assert!(
        doc.begin_lease(SessionId(2), &[track], KeyCollisionPolicy::default())
            .is_err()
    );
    assert!(
        doc.validate_lease(crate::id::LeaseId {
            owner: SessionId(2),
            ..lease
        })
        .is_err()
    );
    assert!(
        doc.validate_lease(crate::id::LeaseId {
            doc_id: DocId(80),
            ..lease
        })
        .is_err()
    );
    doc.update_lease_curve(lease, track, |key| {
        Ok(CurveKey {
            value: 99.0,
            ..key.begin
        })
    })
    .unwrap();
    let old_seq = doc.preview_seq();
    doc.edit_curve_track(track, |keys| keys.update_key(first, key(4, 42.0)))
        .unwrap();
    let head = doc.history_head();
    let seq = doc.preview_seq();
    assert!(head > lease.base_head);
    assert!(seq > old_seq);
    assert!(matches!(
        doc.resolve_curve_track(track, ReadView::Preview(lease)),
        Err(CoreError::InvalidLease { .. })
    ));
    let new_lease = doc
        .begin_lease(SessionId(2), &[track], KeyCollisionPolicy::default())
        .unwrap();
    assert!(!doc.cancel_lease(lease).unwrap());
    assert_eq!(doc.preview().active_lease(), Some(new_lease));
    assert_eq!(doc.curve_track(track).unwrap().values(), &[42.0]);
    assert_eq!(doc.history_head(), head);
}

#[test]
fn reflection_recovers_begin_keys_and_interval_ownership_after_zero_scale() {
    let mut doc = TimelineDoc::new(DocId(8));
    let mut curve = CurveTrack::default();
    let a = curve
        .insert_key(CurveKey {
            pre_value: Some(-2.0),
            ..key(i64::MIN, 2.0)
        })
        .unwrap();
    let b = curve
        .insert_key(CurveKey::new(
            Tick(i64::MAX - 1),
            7.0,
            KeyTangent {
                in_dt: -4.0,
                in_dv: 3.0,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let lease = doc
        .begin_lease(SessionId(1), &[track], KeyCollisionPolicy::DualValuedKnot)
        .unwrap();
    doc.scale_lease_curve(lease, track, Tick(-1), 0.0).unwrap();
    assert_eq!(
        doc.resolve_curve_track(track, ReadView::Preview(lease))
            .unwrap()
            .samples()
            .times(),
        &[Tick(-1)]
    );
    doc.scale_lease_curve(lease, track, Tick(-1), -1.0).unwrap();
    let ResolvedCurveTrack::Preview(view) = doc
        .resolve_curve_track(track, ReadView::Preview(lease))
        .unwrap()
    else {
        panic!("preview")
    };
    assert_eq!(view.projected().dense_to_key(), &[b, a]);
    assert_eq!(
        view.projected().samples().times(),
        &[Tick::MIN, Tick(i64::MAX - 1)]
    );
    assert_eq!(
        view.projected().samples().tangents()[0].interpolation,
        Interpolation::Linear
    );
    assert_eq!(view.projected().samples().tangents()[0].out_dt, 4.0);
    assert_eq!(view.projected().samples().tangents()[0].out_dv, 3.0);
    assert_eq!(view.projected().left_in_value(1), Some(2.0));
    assert_eq!(view.projected().exact_value(1), Some(-2.0));
    doc.scale_lease_curve(lease, track, Tick::MAX, 1.0).unwrap();
    let samples = doc
        .resolve_curve_track(track, ReadView::Preview(lease))
        .unwrap()
        .samples();
    assert_eq!(samples.times(), &[Tick::MIN, Tick(i64::MAX - 1)]);
    assert_eq!(samples.values(), &[2.0, 7.0]);
}

#[test]
fn collision_policy_keeps_or_overwrites_the_destination_and_rejects_atomically() {
    for (policy, expected) in [
        (KeyCollisionPolicy::KeepExisting, Some(3.0)),
        (KeyCollisionPolicy::OverwriteExisting, Some(1.0)),
        (KeyCollisionPolicy::Reject, None),
    ] {
        let mut doc = TimelineDoc::new(DocId(9));
        let mut curve = CurveTrack::default();
        curve.insert_key(key(1, 1.0)).unwrap();
        curve.insert_key(key(3, 3.0)).unwrap();
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        let lease = doc.begin_lease(SessionId(1), &[track], policy).unwrap();
        let seq = doc.preview_seq();
        let result = doc.scale_lease_curve(lease, track, Tick(3), 0.0);
        let samples = doc
            .resolve_curve_track(track, ReadView::Preview(lease))
            .unwrap()
            .samples();
        if let Some(value) = expected {
            result.unwrap();
            assert_eq!(samples.values(), &[value]);
            assert!(doc.preview_seq() > seq);
        } else {
            assert!(result.is_err());
            assert_eq!(samples.times(), &[Tick(1), Tick(3)]);
            assert_eq!(doc.preview_seq(), seq);
        }
    }
}
