use super::*;
use crate::model::preview::{
    LocalEditIntent, PreviewCurveTrack, PreviewLimits, ReadView, ResolvedCurveTrack, TangentRecalc,
};

fn fixture(ticks: impl Iterator<Item = i64>) -> (TimelineDoc, TrackId) {
    let mut doc = TimelineDoc::new(DocId(180));
    let mut curve = CurveTrack::default();
    for t in ticks {
        curve.insert_key(key(t, (t % 13) as f64)).unwrap();
    }
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    (doc, track)
}

fn active(doc: &TimelineDoc, track: TrackId) -> &PreviewCurveTrack {
    let ResolvedCurveTrack::Preview(view) = doc
        .resolve_curve_track(track, ReadView::ActivePreview)
        .unwrap()
    else {
        panic!("expected preview")
    };
    view
}

fn assert_projection(a: &PreviewCurveTrack, b: &PreviewCurveTrack) {
    let (a, b) = (a.projected(), b.projected());
    assert_eq!(a.dense_to_key(), b.dense_to_key());
    assert_eq!(a.survivor_map(), b.survivor_map());
    let read = |view: &crate::model::preview::ProjectedCurveTrack, i: usize| {
        let s = view.samples();
        CurveKey {
            tick: s.times()[i],
            value: s.values()[i],
            pre_value: s.pre_values().by_key(view.dense_to_key()[i]),
            tangent: s.tangents()[i],
        }
    };
    for i in 0..a.dense_to_key().len() {
        let (x, y) = (read(a, i), read(b, i));
        assert!(same_key(x, y), "sample {i}: {x:?} versus {y:?}");
    }
}

#[test]
fn randomized_local_drags_match_full_projection_and_collision_policies() {
    let (mut local, track) = fixture((0..40).map(|i| i * 10));
    let (mut full, other) = fixture((0..40).map(|i| i * 10));
    let ids = local.curve_track(track).unwrap().dense_to_key().to_vec();
    let mut seed = 713_u32;
    for policy in [
        KeyCollisionPolicy::OverwriteExisting,
        KeyCollisionPolicy::KeepExisting,
        KeyCollisionPolicy::DualValuedKnot,
        KeyCollisionPolicy::Reject,
    ] {
        for count in [1, 2, 5] {
            for _ in 0..8 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let start = 1 + seed as usize % 32;
                let selected = &ids[start..start + count];
                let local_id = local
                    .begin_local_lease(
                        SessionId(3),
                        &[(track, selected.iter().copied().rev().collect())],
                        LocalEditIntent {
                            collision_policy: policy,
                            ..LocalEditIntent::default()
                        },
                    )
                    .unwrap();
                let full_id = full.begin_lease(SessionId(4), &[other], policy).unwrap();
                for shift in [3, -4, 10, 17, 1] {
                    let change = |mut k: CurveKey| {
                        k.tick.0 += shift;
                        k.value += f64::from(seed % 17);
                        k
                    };
                    let a = local.update_local_lease(local_id, |_, k| Ok(change(k.begin)));
                    let b = full.update_lease_curve(full_id, other, |k| {
                        Ok(if selected.contains(&k.id) {
                            change(k.begin)
                        } else {
                            k.begin
                        })
                    });
                    assert_eq!(a, b);
                    assert_projection(active(&local, track), active(&full, other));
                    if shift == 17 {
                        assert!(active(&local, track).is_full_projection());
                    }
                }
                local.cancel_lease(local_id).unwrap();
                full.cancel_lease(full_id).unwrap();
            }
        }
    }
}

#[test]
fn adjacent_keys_publish_simultaneously_and_reject_stale_prepare() {
    let (mut doc, track) = fixture([10, 20, 40].into_iter());
    let targets = [(
        track,
        doc.curve_track(track).unwrap().dense_to_key()[..2].to_vec(),
    )];
    let lease = doc
        .begin_local_lease(SessionId(3), &targets, LocalEditIntent::default())
        .unwrap();
    let update = |doc: &mut TimelineDoc, offset| {
        doc.update_local_lease(lease, |_, k| {
            Ok(CurveKey {
                tick: Tick(k.begin.tick.0 + offset),
                ..k.begin
            })
        })
        .unwrap();
    };
    update(&mut doc, 2);
    let stale = doc.prepare_lease(lease).unwrap().into_inner().unwrap();
    update(&mut doc, 10);
    let before = doc.publication_stamp();
    assert!(doc.publish_prepared(stale).is_err());
    assert_eq!(doc.publication_stamp(), before);
    assert!(!active(&doc, track).is_full_projection());
    let scope = doc.preview().change_scope().unwrap();
    assert_eq!(scope.dirty_tracks[0].track_preview_rev, doc.preview_seq());
    assert_eq!(
        scope.dirty_tracks[0].after,
        TimeDamage::Range(TickRange::try_new(Tick(20), Tick(11)).unwrap())
    );
    let edit = doc.prepare_lease(lease).unwrap().into_inner().unwrap();
    let applied = doc.publish_prepared(edit).unwrap().into_inner().unwrap();
    assert!(
        matches!(applied.delta().forward_ops.as_slice(),[EditOp::UpdateCurveKeys{changes,..}] if changes.len()==2)
    );
    let change = applied.receipt.changes.tracks[0];
    assert_eq!(change.mask, TrackChangeMask::KEY_TIME);
    assert_eq!(
        doc.curve_track(track).unwrap().times(),
        &[Tick(20), Tick(30), Tick(40)]
    );
    let mut history = HistoryStack::default();
    history.record(applied, "drag").unwrap();
    let undo = history.undo(&mut doc).unwrap().unwrap();
    assert_eq!(
        undo.changes.tracks,
        vec![TrackChange {
            before: change.after,
            after: change.before,
            ..change
        }]
    );
    assert_eq!(
        history.redo(&mut doc).unwrap().unwrap().changes.tracks,
        vec![change]
    );
}

#[test]
fn failed_live_is_atomic_and_cancellation_restores_the_warm_mirror() {
    let (mut doc, track) = fixture([0, 10, 20].into_iter());
    let other = curve(&mut doc);
    let id = doc
        .edit_curve_track(other, |c| c.insert_key(key(1, 2.)))
        .unwrap();
    let targets = [
        (
            track,
            vec![doc.curve_track(track).unwrap().dense_to_key()[2]],
        ),
        (other, vec![id]),
    ];
    let begin = |doc: &mut TimelineDoc| {
        doc.begin_local_lease(SessionId(2), &targets, LocalEditIntent::default())
    };
    let limits = doc.preview_limits();
    doc.set_preview_limits(PreviewLimits {
        max_mirror_bytes: 1,
        ..limits
    })
    .unwrap();
    let stamp = doc.preview_seq();
    assert!(matches!(
        begin(&mut doc),
        Err(CoreError::CapacityExceeded { .. })
    ));
    assert_eq!(doc.preview_seq(), stamp);
    doc.set_preview_limits(limits).unwrap();
    let lease = begin(&mut doc).unwrap();
    doc.update_local_lease(lease, |_, k| {
        Ok(CurveKey {
            value: 77.,
            ..k.begin
        })
    })
    .unwrap();
    let stamp = doc.active_preview_stamp();
    assert!(
        doc.update_lease_curve(lease, track, |_| Err(CoreError::ArithmeticOverflow))
            .is_err()
    );
    assert!(
        doc.update_local_lease(lease, |t, k| Ok(CurveKey {
            value: if t == other { f64::NAN } else { 23. },
            ..k.begin
        }))
        .is_err()
    );
    assert_eq!(doc.active_preview_stamp(), stamp);
    assert_eq!(active(&doc, track).projected().exact_value(2), Some(77.));
    let alloc = allocation_counter::measure(|| assert!(doc.cancel_lease(lease).unwrap()));
    assert_eq!(alloc.bytes_total, 0);
    let lease = begin(&mut doc).unwrap();
    assert_eq!(active(&doc, track).projected().exact_value(2), Some(7.));
    assert!(doc.prepare_lease(lease).unwrap().is_no_change());
    doc.update_local_lease(lease, |_, k| {
        Ok(CurveKey {
            pre_value: Some(-0.),
            ..k.begin
        })
    })
    .unwrap();
    assert!(active(&doc, track).is_full_projection());
    doc.cancel_lease(lease).unwrap();
    let lease = begin(&mut doc).unwrap();
    doc.scale_local_lease(lease, Tick::ZERO, -1.).unwrap();
    assert!(active(&doc, track).is_full_projection());
    doc.cancel_lease(lease).unwrap();
}

#[test]
fn local_and_promoted_auto_handles_match_whole_curve_solver() {
    for (mode, cyclic, limit, promotes) in [
        (CurveSmoothMode::LocalAuto, false, 12, false),
        (CurveSmoothMode::ContinuousAccel, false, 128, false),
        (CurveSmoothMode::ContinuousAccel, false, 8, true),
        (CurveSmoothMode::ContinuousAccel, true, 128, true),
    ] {
        let (mut doc, track) = fixture((0..35).map(|i| i * 10));
        doc.edit_curve_track(track, |curve| {
            curve.smooth_mode = mode;
            curve.cyclic_handles = cyclic;
            Ok(())
        })
        .unwrap();
        doc.set_preview_limits(PreviewLimits {
            auto_tangent_local_limit: limit,
            ..doc.preview_limits()
        })
        .unwrap();
        let curve = doc.curve_track(track).unwrap();
        let ids = curve.dense_to_key();
        let mut expected: Vec<_> = ids.iter().map(|&id| curve.key(id).unwrap()).collect();
        let edited = [4, 22];
        let targets = [(track, edited.map(|i| ids[i]).to_vec())];
        for i in edited {
            expected[i].value += 2.5;
        }
        TangentRecalc::default()
            .run(&mut expected, edited, mode, cyclic)
            .unwrap();
        let lease = doc
            .begin_local_lease(
                SessionId(7),
                &targets,
                LocalEditIntent {
                    recalculate_tangents: true,
                    ..LocalEditIntent::default()
                },
            )
            .unwrap();
        let alloc = allocation_counter::measure(|| {
            doc.update_local_lease(lease, |_, k| {
                Ok(CurveKey {
                    value: k.begin.value + 2.5,
                    ..k.begin
                })
            })
            .unwrap();
        });
        assert_eq!(alloc.bytes_total, 0);
        let view = active(&doc, track);
        assert_eq!(view.is_full_projection(), promotes);
        for (k, expected) in view.gesture_keys().iter().zip(expected) {
            assert!(same_key(k.current, expected), "{k:?} vs {expected:?}");
        }
    }
}

#[test]
fn warp_prepare_failure_preserves_lease_and_last_valid_read_view() {
    let (mut doc, track) = fixture([0, 10, 20].into_iter());
    let lane = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut media = clip(0, 20);
    media.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(track));
    media.available_range = Some(media.range().unwrap());
    doc.add_clip(lane, media).unwrap();
    let id = doc.curve_track(track).unwrap().dense_to_key()[1];
    let lease = doc
        .begin_local_lease(
            SessionId(1),
            &[(track, vec![id])],
            LocalEditIntent::default(),
        )
        .unwrap();
    doc.update_local_lease(lease, |_, k| {
        Ok(CurveKey {
            value: 21.,
            ..k.begin
        })
    })
    .unwrap();
    assert!(active(&doc, track).is_full_projection());
    let stamp = doc.active_preview_stamp();
    assert!(doc.prepare_lease(lease).is_err());
    assert_eq!(stamp, doc.active_preview_stamp());
    assert_eq!(active(&doc, track).projected().exact_value(1), Some(21.));
    doc.update_local_lease(lease, |_, k| Ok(k.begin)).unwrap();
    assert!(doc.prepare_lease(lease).unwrap().is_no_change());
}

#[test]
fn mirrors_follow_track_identity_across_reordering_and_external_edits() {
    let (mut doc, first) = fixture([10, 20, 30].into_iter());
    let first_id = doc.curve_track(first).unwrap().dense_to_key()[1];
    let other = curve(&mut doc);
    let other_id = doc
        .edit_curve_track(other, |data| data.insert_key(key(4, 2.)))
        .unwrap();
    let first_target = (first, vec![first_id]);
    let other_target = (other, vec![other_id]);
    let lease = doc
        .begin_local_lease(
            SessionId(1),
            core::slice::from_ref(&first_target),
            LocalEditIntent::default(),
        )
        .unwrap();
    let mirror = active(&doc, first).gesture_keys().as_ptr();
    doc.cancel_lease(lease).unwrap();
    let lease = doc
        .begin_local_lease(
            SessionId(1),
            &[other_target.clone(), first_target.clone()],
            LocalEditIntent::default(),
        )
        .unwrap();
    doc.update_local_lease(lease, |track, sample| {
        Ok(if track == other {
            key(4, 9.)
        } else {
            sample.begin
        })
    })
    .unwrap();
    let prepared = doc.prepare_lease(lease).unwrap().into_inner().unwrap();
    doc.publish_prepared(prepared).unwrap();
    doc.edit_curve_track(other, |data| data.update_key(other_id, key(4, 17.)))
        .unwrap();
    let lease = doc
        .begin_local_lease(
            SessionId(1),
            &[first_target, other_target],
            LocalEditIntent::default(),
        )
        .unwrap();
    assert_eq!(mirror, active(&doc, first).gesture_keys().as_ptr());
    assert_eq!(active(&doc, other).projected().exact_value(0), Some(17.));
    doc.cancel_lease(lease).unwrap();
}

#[test]
fn single_key_proposal_validates_order_handles_and_signed_zero() {
    let (mut doc, track) = fixture([0, 10, 20].into_iter());
    let lease = doc
        .begin_lease(SessionId(2), &[track], KeyCollisionPolicy::Reject)
        .unwrap();
    let mut proposal = doc.commit_lease(lease).unwrap();
    proposal.curves[0].keys[0].1.value = -0.;
    let delta = delta_from_commit_proposal(&doc, &proposal).unwrap();
    assert!(matches!(
        delta.forward_ops.as_slice(),
        [EditOp::UpdateCurveKey { .. }]
    ));
    proposal.curves[0].keys[1].1.value = f64::NAN;
    assert!(delta_from_commit_proposal(&doc, &proposal).is_err());
    proposal.curves[0].keys[1].1 = key(0, 1.);
    assert!(delta_from_commit_proposal(&doc, &proposal).is_err());
    proposal.curves[0].keys[1].1 = key(10, 1.);
    proposal.curves[0].survivor_map[1] = proposal.curves[0].survivor_map[0];
    assert!(delta_from_commit_proposal(&doc, &proposal).is_err());
}

#[test]
fn hundred_thousand_keys_live_publish_record_and_reuse() {
    let (mut doc, track) = fixture((0..100_000).map(|i| i * 10));
    let targets = [(
        track,
        vec![doc.curve_track(track).unwrap().dense_to_key()[50_000]],
    )];
    let begin = |doc: &mut TimelineDoc| {
        doc.begin_local_lease(SessionId(5), &targets, LocalEditIntent::default())
            .unwrap()
    };
    let lease = begin(&mut doc);
    let pointer = active(&doc, track).projected().samples().times().as_ptr();
    let live = allocation_counter::measure(|| {
        for offset in 1..=8 {
            doc.update_local_lease(lease, |_, k| {
                Ok(CurveKey {
                    tick: Tick(k.begin.tick.0 + offset),
                    ..k.begin
                })
            })
            .unwrap();
        }
    });
    assert_eq!(live.bytes_total, 0);
    let mut history = HistoryStack::default();
    let commit = allocation_counter::measure(|| {
        let prepared = doc.prepare_lease(lease).unwrap().into_inner().unwrap();
        let applied = doc
            .publish_prepared(prepared)
            .unwrap()
            .into_inner()
            .unwrap();
        history.record(applied, "drag").unwrap();
    });
    assert!(commit.bytes_total < 64 * 1024, "{commit:?}");
    let warm = allocation_counter::measure(|| {
        let lease = begin(&mut doc);
        let view = active(&doc, track);
        assert_eq!(pointer, view.projected().samples().times().as_ptr());
        assert_eq!(view.gesture_keys()[50_000].begin.tick, Tick(500_008));
        doc.cancel_lease(lease).unwrap();
    });
    assert!(warm.bytes_total < 64 * 1024, "{warm:?}");
    let sibling = doc.add_track(None, TrackKind::Group).unwrap();
    history.reset_to_document(&doc);
    let moves = allocation_counter::measure(|| {
        let delta = EditDelta::new(
            &doc,
            vec![EditOp::MoveTrack {
                track: sibling,
                parent: None,
                insert_before: Some(track),
            }],
        );
        history
            .record(
                doc.apply_owned(delta).unwrap().into_inner().unwrap(),
                "move",
            )
            .unwrap();
        history.undo(&mut doc).unwrap();
        history.redo(&mut doc).unwrap();
    });
    assert!(moves.bytes_total < 64 * 1024, "{moves:?}");
    assert_eq!(doc.root_tracks(), &[sibling, track]);
}

#[test]
fn reordered_vector_keys_repair_the_old_gap_without_allocating() {
    let mut doc = TimelineDoc::new(DocId(181));
    let mut curve = CurveTrack::default();
    let ids = [0, 10, 20, 30, 40].map(|t| {
        let mut point = key(t, t as f64);
        point.tangent.tangent_mode = crate::curve::TangentMode::Vector;
        curve.insert_key(point).unwrap()
    });
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let lease = doc
        .begin_local_lease(
            SessionId(1),
            &[(track, vec![ids[1]])],
            LocalEditIntent {
                recalculate_tangents: true,
                ..Default::default()
            },
        )
        .unwrap();
    for tick in [35, 30] {
        let alloc = allocation_counter::measure(|| {
            doc.update_local_lease(lease, |_, k| {
                Ok(CurveKey {
                    tick: Tick(tick),
                    ..k.begin
                })
            })
            .unwrap();
        });
        assert_eq!(alloc.bytes_total, 0);
        let keys = active(&doc, track).gesture_keys();
        assert!((keys[0].current.tangent.out_dt - 20.0 / 3.0).abs() < 1e-12);
        assert!((keys[2].current.tangent.in_dt + 20.0 / 3.0).abs() < 1e-12);
    }
}

#[test]
fn preview_revision_follows_every_capture_and_breakdown_publication() {
    let (mut doc, track) = fixture([0, 10, 20].into_iter());
    let id = doc.curve_track(track).unwrap().dense_to_key()[1];
    let check =
        |doc: &TimelineDoc| assert_eq!(active(doc, track).track_preview_rev(), doc.preview_seq());
    for _ in 0..2 {
        let lease = doc
            .begin_local_lease(
                SessionId(1),
                &[(track, vec![id])],
                LocalEditIntent::default(),
            )
            .unwrap();
        check(&doc);
        doc.cancel_lease(lease).unwrap();
    }
    let lease = doc
        .begin_lease(SessionId(1), &[track], KeyCollisionPolicy::Reject)
        .unwrap();
    check(&doc);
    doc.cancel_lease(lease).unwrap();
    let lease = doc
        .begin_breakdown_lease(SessionId(1), &[track], Tick(10), None)
        .unwrap();
    check(&doc);
    for factor in [0.25, 0.75] {
        doc.update_lease_breakdown(lease, factor).unwrap();
        check(&doc);
    }
}
