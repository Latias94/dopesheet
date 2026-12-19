use alloc::vec;

use crate::curve::{Interpolation, KeyTangent};
use crate::id::{DocId, ScalarCurveRef, SessionId};
use crate::model::preview::KeyCollisionPolicy;
use crate::model::{ClipTimeWarp, ClipTrack, CurveTrack, DiscreteTrack, MarkerTrack, QuatTrack};
use crate::time::{FrameRate, TickRange};

use super::*;

#[path = "local_preview_tests.rs"]
mod local_preview;
#[path = "sparse_history_tests.rs"]
mod sparse_history;

fn key(tick: i64, value: f64) -> CurveKey {
    CurveKey::new(
        Tick(tick),
        value,
        KeyTangent {
            interpolation: Interpolation::Linear,
            ..KeyTangent::default()
        },
    )
}

fn curve(doc: &mut TimelineDoc) -> TrackId {
    doc.add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap()
}

fn clip(start: i64, end: i64) -> Clip {
    Clip::new(
        TickRange::try_new(Tick(start), Tick(end - start)).unwrap(),
        Tick::ZERO,
        FrameRate::default(),
        PayloadId(1),
    )
    .unwrap()
}

fn groups(doc: &mut TimelineDoc) -> (TrackId, TrackId) {
    let curve = curve(doc);
    let clips = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    (curve, clips)
}

#[test]
fn track_moves_preserve_sibling_anchors_through_undo_and_redo() {
    let mut doc = TimelineDoc::new(DocId(100));
    let left = doc.add_track(None, TrackKind::Group).unwrap();
    let right = doc.add_track(None, TrackKind::Group).unwrap();
    let [first_left, second_left, moved] =
        [(); 3].map(|()| doc.add_track(Some(left), TrackKind::Group).unwrap());
    let [first_right, anchor_right] =
        [(); 2].map(|()| doc.add_track(Some(right), TrackKind::Group).unwrap());

    let initial_head = doc.stamp();
    doc.move_track(second_left, Some(left), Some(moved))
        .unwrap();
    doc.move_track(moved, Some(left), None).unwrap();
    assert_eq!(doc.stamp(), initial_head);

    for (track, parent, anchor) in [
        (left, Some(first_left), None),
        (first_left, Some(left), Some(first_left)),
        (first_left, Some(right), Some(second_left)),
        (first_left, Some(first_left), None),
    ] {
        let delta = EditDelta::new(
            &doc,
            vec![EditOp::MoveTrack {
                track,
                parent,
                insert_before: anchor,
            }],
        );
        assert!(matches!(
            apply_delta(&mut doc, &delta),
            Err(CoreError::EditRejected(_))
        ));
        assert_eq!(doc.stamp(), initial_head);
    }

    let mut history = HistoryStack::default();
    for (track, parent, insert_before) in [
        (moved, Some(left), Some(first_left)),
        (moved, Some(right), Some(anchor_right)),
        (first_right, Some(right), None),
        (right, None, Some(left)),
    ] {
        let delta = EditDelta::new(
            &doc,
            vec![EditOp::MoveTrack {
                track,
                parent,
                insert_before,
            }],
        );
        history
            .record(
                apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap(),
                "Move track",
            )
            .unwrap();
    }
    assert_eq!(doc.root_tracks(), &[right, left]);
    assert_eq!(doc.children_of(left).unwrap(), &[first_left, second_left]);
    assert_eq!(
        doc.children_of(right).unwrap(),
        &[moved, anchor_right, first_right]
    );
    assert_eq!(doc.track(moved).unwrap().parent(), Some(right));

    history.jump_to(&mut doc, initial_head, 0).unwrap_err();
    let head = doc.stamp();
    assert_eq!(history.jump_to(&mut doc, head, 1).unwrap().len(), 3);
    assert_eq!(doc.root_tracks(), &[left, right]);
    assert_eq!(
        doc.children_of(left).unwrap(),
        &[moved, first_left, second_left]
    );
    assert_eq!(
        doc.children_of(right).unwrap(),
        &[first_right, anchor_right]
    );
    assert_eq!(doc.track(moved).unwrap().parent(), Some(left));
    history.undo(&mut doc).unwrap().unwrap();
    assert_eq!(
        doc.children_of(left).unwrap(),
        &[first_left, second_left, moved]
    );
    let head = doc.stamp();
    assert_eq!(history.jump_to(&mut doc, head, 4).unwrap().len(), 4);
    assert_eq!(doc.root_tracks(), &[right, left]);
    assert_eq!(doc.children_of(left).unwrap(), &[first_left, second_left]);
    assert_eq!(
        doc.children_of(right).unwrap(),
        &[moved, anchor_right, first_right]
    );
    assert_eq!(doc.track(moved).unwrap().parent(), Some(right));
}

#[test]
fn history_entries_and_jumps_use_the_current_publication_head() {
    let mut doc = TimelineDoc::new(DocId(101));
    let mut history = HistoryStack::new(3);
    assert_eq!(history.current_head(), None);
    assert_eq!(history.entries(), []);
    for label in ["evicted", "first", "second", "third"] {
        let delta = EditDelta::new(
            &doc,
            vec![EditOp::AddTrack {
                parent: None,
                kind: TrackKind::Group,
            }],
        );
        history
            .record(
                apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap(),
                label,
            )
            .unwrap();
    }
    let head = doc.stamp();
    let receipts = history.jump_to(&mut doc, head, 1).unwrap();
    assert_eq!(receipts.len(), 2);
    assert_eq!(receipts[0].old_head, head.history_head);
    assert_eq!(receipts[0].new_head, receipts[1].old_head);
    let head = doc.stamp();
    assert_eq!(history.current_head(), Some(doc.stamp()));
    assert_eq!(
        (
            history.current_position(),
            history.undo_len(),
            history.redo_len()
        ),
        (1, 1, 2)
    );
    assert_eq!(
        history.entries(),
        [
            HistoryEntrySummary {
                position: 1,
                label: "first",
                applied: true
            },
            HistoryEntrySummary {
                position: 2,
                label: "second",
                applied: false
            },
            HistoryEntrySummary {
                position: 3,
                label: "third",
                applied: false
            },
        ]
    );
    assert_eq!(history.jump_to(&mut doc, head, 1).unwrap(), []);
    assert!(matches!(
        history.jump_to(&mut doc, head, 4),
        Err(CoreError::EditRejected(_))
    ));
    assert_eq!(history.jump_to(&mut doc, head, 3).unwrap().len(), 2);
    assert_eq!(doc.root_tracks().len(), 4);
    let clicked_head = doc.stamp();
    doc.add_track(None, TrackKind::Group).unwrap();
    let actual = doc.stamp();
    assert!(
        matches!(history.jump_to(&mut doc, clicked_head, 3), Err(CoreError::HistoryHeadMismatch { expected, actual: found }) if expected == actual.history_head && found == clicked_head.history_head)
    );
    assert!(matches!(
        history.jump_to(&mut doc, actual, 0),
        Err(CoreError::HistoryHeadMismatch { .. })
    ));
    assert_eq!(history.current_position(), 3);
    assert_eq!(doc.root_tracks().len(), 5);
}

#[test]
fn fresh_heads_reject_foreign_and_branched_edits() {
    let mut doc = TimelineDoc::new(DocId(7));
    let track = curve(&mut doc);
    let mut other = TimelineDoc::new(DocId(8));
    curve(&mut other);
    let saved_x = EditDelta::new(
        &doc,
        vec![EditOp::InsertCurveKey {
            track,
            key: key(0, 1.0),
        }],
    );
    assert!(matches!(
        apply_delta(&mut other, &saved_x),
        Err(CoreError::DocumentMismatch { .. })
    ));
    assert_eq!(doc.history_head(), other.history_head());
    let mut stack = HistoryStack::new(2);
    let x = apply_delta(&mut doc, &saved_x)
        .unwrap()
        .into_inner()
        .unwrap();
    let x_head = x.receipt.new_head;
    stack.record(x, "X").unwrap();
    let r = stack.undo(&mut doc).unwrap().unwrap();
    assert_eq!(r.new_head.0, x_head.0 + 1);
    assert_eq!(doc.curve_track(track).unwrap().times(), []);
    let r2 = stack.redo(&mut doc).unwrap().unwrap();
    assert_eq!(r2.new_head.0, r.new_head.0 + 1);
    assert_eq!(doc.curve_track(track).unwrap().times(), [Tick(0)]);
    stack.undo(&mut doc).unwrap();
    let y = EditDelta::new(
        &doc,
        vec![EditOp::InsertCurveKey {
            track,
            key: key(1, 2.0),
        }],
    );
    stack
        .record(
            apply_delta(&mut doc, &y).unwrap().into_inner().unwrap(),
            "Y",
        )
        .unwrap();
    assert!(matches!(
        apply_delta(&mut doc, &saved_x),
        Err(CoreError::HistoryHeadMismatch { .. })
    ));
    assert!(stack.redo(&mut doc).unwrap().is_none());
    assert_eq!(stack.undo_label(), Some("Y"));
    assert_eq!(doc.curve_track(track).unwrap().times(), [Tick(1)]);
}

#[test]
fn late_failure_keeps_committed_state_and_live_preview_intact() {
    let mut doc = TimelineDoc::new(DocId(1));
    let track = curve(&mut doc);
    let k = doc
        .edit_curve_track(track, |c| c.insert_key(key(0, 1.0)))
        .unwrap();
    let lease = doc
        .begin_lease(SessionId(1), &[track], KeyCollisionPolicy::Reject)
        .unwrap();
    doc.update_lease_curve(lease, track, |key| {
        Ok(CurveKey {
            tick: Tick(4),
            ..key.current
        })
    })
    .unwrap();
    let order = (doc.history_head(), doc.publish_rev(), doc.preview_seq());
    let delta = EditDelta::new(
        &doc,
        vec![
            EditOp::UpdateCurveKey {
                track,
                id: k,
                key: key(9, 5.0),
            },
            EditOp::RemoveCurveKey {
                track,
                id: KeyId::from_raw(99, 1),
            },
        ],
    );
    assert!(matches!(
        apply_delta(&mut doc, &delta),
        Err(CoreError::InvalidHandle("key"))
    ));
    assert_eq!(
        (doc.history_head(), doc.publish_rev(), doc.preview_seq()),
        order
    );
    assert_eq!(doc.curve_track(track).unwrap().key(k), Some(key(0, 1.0)));
    assert_eq!(doc.preview().active_lease(), Some(lease));
    let delta = EditDelta::new(
        &doc,
        vec![EditOp::UpdateCurveKey {
            track,
            id: k,
            key: key(9, 5.0),
        }],
    );
    let receipt = apply_delta(&mut doc, &delta)
        .unwrap()
        .into_inner()
        .unwrap()
        .receipt;
    assert_eq!(receipt.new_head.0, order.0.0 + 1);
    assert_eq!(receipt.publish_rev, order.1 + 1);
    assert_eq!(doc.preview_seq(), order.2 + 1);
    assert!(!doc.cancel_lease(lease).unwrap());
    assert_eq!(doc.curve_track(track).unwrap().key(k), Some(key(9, 5.0)));
}

#[test]
fn controlled_proposal_preserves_the_dual_knot_and_has_one_publication() {
    let mut doc = TimelineDoc::new(DocId(2));
    let track = curve(&mut doc);
    let (a, b) = doc
        .edit_curve_track(track, |c| {
            Ok((c.insert_key(key(0, 1.0))?, c.insert_key(key(8, 8.0))?))
        })
        .unwrap();
    let lease = doc
        .begin_lease(SessionId(1), &[track], KeyCollisionPolicy::DualValuedKnot)
        .unwrap();
    doc.scale_lease_curve(lease, track, Tick(0), 0.0).unwrap();
    let head = doc.history_head();
    let proposal = doc.commit_lease(lease).unwrap();
    let delta = delta_from_commit_proposal(&doc, &proposal).unwrap();
    assert_eq!(doc.history_head(), head);
    assert_eq!(doc.curve_track(track).unwrap().dense_to_key(), &[a, b]);
    let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
    assert_eq!(applied.receipt.new_head.0, head.0 + 1);
    assert_eq!(applied.receipt.selection.replaced_keys, [(track, a, b)]);
    assert_eq!(
        doc.curve_track(track).unwrap().key(b).unwrap().pre_value,
        Some(1.0)
    );
    assert!(doc.curve_track(track).unwrap().key(a).is_none());
    assert!(matches!(
        delta_from_commit_proposal(&doc, &proposal),
        Err(CoreError::HistoryHeadMismatch { .. })
    ));
    let mut stack = HistoryStack::default();
    stack.record(applied, "Collapse keys").unwrap();
    stack.undo(&mut doc).unwrap().unwrap();
    assert_eq!(doc.curve_track(track).unwrap().dense_to_key(), &[a, b]);
    assert_eq!(doc.curve_track(track).unwrap().key(b), Some(key(8, 8.0)));
    assert!(stack.undo(&mut doc).unwrap().is_none());
}

#[test]
fn transaction_validates_final_clip_layout_and_curve_dependencies_together() {
    let mut doc = TimelineDoc::new(DocId(3));
    let (warp, clips) = groups(&mut doc);
    let key = doc
        .edit_curve_track(warp, |c| c.insert_key(key(0, 0.0)))
        .unwrap();
    let mut a = clip(0, 8);
    a.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
    a.available_range = Some(TickRange::try_new(Tick(0), Tick(2)).unwrap());
    let aid = doc.add_clip(clips, a.clone()).unwrap();
    let bid = doc.add_clip(clips, clip(8, 16)).unwrap();
    let head = doc.history_head();
    let op = EditOp::UpdateCurveKey {
        track: warp,
        id: key,
        key: self::key(0, 5.0),
    };
    let invalid = EditDelta::new(&doc, vec![op.clone()]);
    assert!(apply_delta(&mut doc, &invalid).is_err());
    assert_eq!(doc.history_head(), head);
    a.start = Tick(8);
    a.available_range = Some(TickRange::try_new(Tick(4), Tick(2)).unwrap());
    let delta = EditDelta::new(
        &doc,
        vec![
            op,
            EditOp::ReplaceClip {
                track: clips,
                id: aid,
                clip: a,
            },
            EditOp::ReplaceClip {
                track: clips,
                id: bid,
                clip: clip(0, 8),
            },
        ],
    );
    let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
    assert_eq!(applied.receipt.dirty_tracks, [warp, clips]);
    assert_eq!(applied.receipt.new_head.0, head.0 + 1);
    assert_eq!(doc.clip_track(clips).unwrap().clips(), &[bid, aid]);
    assert_eq!(
        doc.clip_source_tick_at(aid, Tick(0).into()).unwrap(),
        Tick(5).into()
    );
}

#[test]
fn undo_restores_hierarchy_marker_quaternion_discrete_and_link_handles() {
    let mut doc = TimelineDoc::new(DocId(4));
    let parent = doc.add_track(None, TrackKind::Group).unwrap();
    let empty = doc.add_track(Some(parent), TrackKind::Group).unwrap();
    let markers = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let marker = doc
        .add_marker(
            markers,
            Marker::new(TickRange::default(), PayloadId(9), "tag".into()),
        )
        .unwrap();
    let quat = doc
        .add_track(Some(parent), TrackKind::Quat(QuatTrack::default()))
        .unwrap();
    let q = doc
        .edit_quat_track(quat, |track| {
            track.insert_key(Tick(5), [0.2, 0.3, -0.4, 0.7], QuatInterp::Slerp)
        })
        .unwrap();
    let TrackKind::Quat(before) = doc.track(quat).unwrap().kind() else {
        panic!("quat track")
    };
    let bits = before.quats()[0].map(f64::to_bits);
    let discrete = doc
        .add_track(Some(parent), TrackKind::Discrete(DiscreteTrack::default()))
        .unwrap();
    let d = doc
        .edit_discrete_track(discrete, |track| track.insert_key(Tick(3), PayloadId(6)))
        .unwrap();
    let (_, clips) = groups(&mut doc);
    let a = doc.add_clip(clips, clip(0, 8)).unwrap();
    let b = doc.add_clip(clips, clip(8, 16)).unwrap();
    let group = doc.add_link_group(&[a, b]).unwrap();
    let delta = EditDelta::new(
        &doc,
        vec![
            EditOp::RemoveTrack { track: empty },
            EditOp::ReparentTrack {
                track: quat,
                parent: None,
            },
            EditOp::RemoveMarker {
                track: markers,
                id: marker,
            },
            EditOp::RemoveQuatKey { track: quat, id: q },
            EditOp::RemoveDiscreteKey {
                track: discrete,
                id: d,
            },
            EditOp::ReplaceLinkGroup {
                id: group,
                clips: vec![b],
            },
            EditOp::RemoveLinkGroup { id: group },
            EditOp::RemoveClip {
                track: clips,
                id: a,
            },
        ],
    );
    let mut stack = HistoryStack::default();
    stack
        .record(
            apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap(),
            "Remove assorted content",
        )
        .unwrap();
    assert!(doc.clip(a).is_none());
    assert!(doc.track(empty).is_none());
    stack.undo(&mut doc).unwrap();
    assert_eq!(doc.children_of(parent).unwrap(), &[empty, quat, discrete]);
    assert_eq!(doc.marker(marker).unwrap().label, "tag");
    assert_eq!(doc.link_group(group).unwrap().clips(), &[a, b]);
    assert_eq!(doc.clip(a).unwrap().link_group, Some(group));
    let TrackKind::Quat(restored) = doc.track(quat).unwrap().kind() else {
        panic!("quat track")
    };
    assert_eq!(restored.dense_to_key(), &[q]);
    assert_eq!(restored.quats()[0].map(f64::to_bits), bits);
    let TrackKind::Discrete(restored) = doc.track(discrete).unwrap().kind() else {
        panic!("discrete track")
    };
    assert_eq!(restored.dense_to_key(), &[d]);
    assert_eq!(restored.payloads(), &[PayloadId(6)]);
    stack.redo(&mut doc).unwrap();
    assert!(doc.clip(a).is_none());
    assert!(doc.link_group(group).is_none());
}

#[test]
fn history_depth_and_external_edits_are_checked_before_restore() {
    let mut doc = TimelineDoc::new(DocId(5));
    let track = curve(&mut doc);
    let mut history = HistoryStack::new(1);
    for i in 0..2 {
        let delta = EditDelta::new(
            &doc,
            vec![EditOp::InsertCurveKey {
                track,
                key: key(i, 1.0),
            }],
        );
        history
            .record(
                apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap(),
                "Insert key",
            )
            .unwrap();
    }
    history.undo(&mut doc).unwrap().unwrap();
    assert!(history.undo(&mut doc).unwrap().is_none());
    assert_eq!(doc.curve_track(track).unwrap().times(), &[Tick(0)]);
    doc.edit_curve_track(track, |c| c.insert_key(key(2, 2.0)))
        .unwrap();
    assert!(matches!(
        history.redo(&mut doc),
        Err(CoreError::HistoryHeadMismatch { .. })
    ));
    assert_eq!(history.redo_label(), Some("Insert key"));
}

#[test]
fn controlled_hosts_can_undo_two_edits_using_fresh_publication_heads() {
    let mut doc = TimelineDoc::new(DocId(6));
    let track = curve(&mut doc);
    let first = EditDelta::new(
        &doc,
        vec![EditOp::InsertCurveKey {
            track,
            key: key(0, 1.0),
        }],
    );
    let applied_first = apply_delta(&mut doc, &first).unwrap().into_inner().unwrap();
    let second = EditDelta::new(
        &doc,
        vec![EditOp::InsertCurveKey {
            track,
            key: key(1, 2.0),
        }],
    );
    let applied_second = apply_delta(&mut doc, &second)
        .unwrap()
        .into_inner()
        .unwrap();
    let skipped = EditDelta::new(&doc, applied_first.delta().inverse_ops.clone());
    assert!(matches!(
        apply_delta(&mut doc, &skipped),
        Err(CoreError::HistoryHeadMismatch { .. })
    ));
    let undo_second = EditDelta::new(&doc, applied_second.into_delta().inverse_ops);
    let first_again = apply_delta(&mut doc, &undo_second)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(doc.curve_track(track).unwrap().times(), [Tick(0)]);
    let undo_first = EditDelta::new(&doc, applied_first.into_delta().inverse_ops);
    let initial_again = apply_delta(&mut doc, &undo_first)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(
        initial_again.receipt.new_head.0,
        first_again.receipt.new_head.0 + 1
    );
    assert_eq!(doc.curve_track(track).unwrap().times(), []);
    let redo_first = EditDelta::new(&doc, initial_again.into_delta().inverse_ops);
    apply_delta(&mut doc, &redo_first)
        .unwrap()
        .into_inner()
        .unwrap();
    let redo_second = EditDelta::new(&doc, first_again.into_delta().inverse_ops);
    apply_delta(&mut doc, &redo_second)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(doc.curve_track(track).unwrap().times(), [Tick(0), Tick(1)]);
}

#[cfg(feature = "serde")]
#[test]
fn a_multi_op_transaction_spends_only_one_revision_and_overflow_is_atomic() {
    let mut initial = TimelineDoc::new(DocId(10));
    let track = curve(&mut initial);
    let mut doc = crate::model::dto::TimelineDocDto::from(&initial);
    doc.history_head = HistoryHeadId(u64::MAX - 1);
    doc.publish_rev = u64::MAX - 1;
    doc.preview_seq = u64::MAX - 1;
    let mut doc = TimelineDoc::try_from(doc).unwrap();
    let delta = EditDelta::new(
        &doc,
        vec![
            EditOp::InsertCurveKey {
                track,
                key: key(0, 1.0),
            },
            EditOp::InsertCurveKey {
                track,
                key: key(1, 1.0),
            },
        ],
    );
    let receipt = apply_delta(&mut doc, &delta)
        .unwrap()
        .into_inner()
        .unwrap()
        .receipt;
    assert_eq!(receipt.new_head, HistoryHeadId(u64::MAX));
    assert_eq!(receipt.publish_rev, u64::MAX);
    assert_eq!(doc.preview_seq(), u64::MAX);
    let expected = serde_json::to_vec(&doc).unwrap();
    let overflow = EditDelta::new(
        &doc,
        vec![EditOp::InsertCurveKey {
            track,
            key: key(2, 1.0),
        }],
    );
    assert!(matches!(
        apply_delta(&mut doc, &overflow),
        Err(CoreError::ArithmeticOverflow)
    ));
    assert_eq!(serde_json::to_vec(&doc).unwrap(), expected);
}

#[test]
fn reordering_an_overlapping_pair_retains_its_transition_identity() {
    let mut doc = TimelineDoc::new(DocId(11));
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let a = doc.add_clip(track, clip(0, 10)).unwrap();
    let b = doc.add_clip(track, clip(4, 14)).unwrap();
    let id = doc.crossfade(track, a, b).unwrap().id;
    doc.set_transition_curve(id, TransitionCurve::SmoothStep)
        .unwrap();
    let delta = EditDelta::new(
        &doc,
        vec![EditOp::ReplaceClip {
            track,
            id: a,
            clip: clip(6, 16),
        }],
    );
    let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
    let edge = doc.crossfade(track, b, a).unwrap();
    assert_eq!(edge.id, id);
    assert_eq!(edge.curve(), TransitionCurve::SmoothStep);
    let inverse = EditDelta::new(&doc, applied.into_delta().inverse_ops);
    apply_delta(&mut doc, &inverse)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(doc.crossfade(track, a, b).unwrap().id, id);
}

#[test]
fn undo_branch_never_reissues_key_track_or_clip_handles() {
    let mut doc = TimelineDoc::new(DocId(99));
    let curve = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let clips = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let mut history = HistoryStack::default();

    // 1. KeyId branch ABA check (including restore -> remove -> new insert).
    let d1 = EditDelta::new(
        &doc,
        vec![EditOp::InsertCurveKey {
            track: curve,
            key: CurveKey::new(Tick(10), 1.0, KeyTangent::default()),
        }],
    );
    history
        .record(
            apply_delta(&mut doc, &d1).unwrap().into_inner().unwrap(),
            "Insert A",
        )
        .unwrap();
    let key_a = doc.curve_track(curve).unwrap().dense_to_key()[0];
    history.undo(&mut doc).unwrap();
    assert!(doc.curve_track(curve).unwrap().dense_index(key_a).is_none());

    let d2 = EditDelta::new(
        &doc,
        vec![EditOp::InsertCurveKey {
            track: curve,
            key: CurveKey::new(Tick(20), 2.0, KeyTangent::default()),
        }],
    );
    history
        .record(
            apply_delta(&mut doc, &d2).unwrap().into_inner().unwrap(),
            "Insert B",
        )
        .unwrap();
    let key_b = doc.curve_track(curve).unwrap().dense_to_key()[0];
    assert_ne!(key_a, key_b);
    assert!(doc.curve_track(curve).unwrap().dense_index(key_a).is_none());
    assert_eq!(doc.curve_track(curve).unwrap().dense_index(key_b), Some(0));

    // 2. TrackId branch ABA check.
    let t_delta = EditDelta::new(
        &doc,
        vec![EditOp::AddTrack {
            parent: None,
            kind: TrackKind::Group,
        }],
    );
    history
        .record(
            apply_delta(&mut doc, &t_delta)
                .unwrap()
                .into_inner()
                .unwrap(),
            "Add Track A",
        )
        .unwrap();
    let track_a = *doc.track_tree().roots().last().unwrap();
    history.undo(&mut doc).unwrap();
    assert!(doc.track(track_a).is_none());
    let t_delta_b = EditDelta::new(
        &doc,
        vec![EditOp::AddTrack {
            parent: None,
            kind: TrackKind::Group,
        }],
    );
    history
        .record(
            apply_delta(&mut doc, &t_delta_b)
                .unwrap()
                .into_inner()
                .unwrap(),
            "Add Track B",
        )
        .unwrap();
    let track_b = *doc.track_tree().roots().last().unwrap();
    assert_ne!(track_a, track_b);
    assert!(doc.track(track_a).is_none());

    // 3. ClipId branch ABA check.
    let c_delta = EditDelta::new(
        &doc,
        vec![EditOp::AddClip {
            track: clips,
            clip: clip(0, 10),
        }],
    );
    history
        .record(
            apply_delta(&mut doc, &c_delta)
                .unwrap()
                .into_inner()
                .unwrap(),
            "Add Clip A",
        )
        .unwrap();
    let clip_a = doc.clip_track(clips).unwrap().clips()[0];
    history.undo(&mut doc).unwrap();
    assert!(doc.clip(clip_a).is_none());
    let c_delta_b = EditDelta::new(
        &doc,
        vec![EditOp::AddClip {
            track: clips,
            clip: clip(20, 30),
        }],
    );
    history
        .record(
            apply_delta(&mut doc, &c_delta_b)
                .unwrap()
                .into_inner()
                .unwrap(),
            "Add Clip B",
        )
        .unwrap();
    let clip_b = doc.clip_track(clips).unwrap().clips()[0];
    assert_ne!(clip_a, clip_b);
    assert!(doc.clip(clip_a).is_none());
}

#[test]
fn identical_publications_on_distinct_instances_reject_crossed_runtime_tokens() {
    use crate::interaction::TimelineSession;
    let mut doc = TimelineDoc::new(DocId(91));
    let track = curve(&mut doc);
    let mut peer = doc.clone();
    let mut session = TimelineSession::new(SessionId(4), crate::view::Viewport2D::default());
    session.sync_document(&mut doc).unwrap();
    let lease = doc
        .begin_lease(SessionId(4), &[track], KeyCollisionPolicy::Reject)
        .unwrap();
    let other = peer
        .begin_lease(SessionId(4), &[track], KeyCollisionPolicy::Reject)
        .unwrap();
    assert_ne!(lease, other);
    assert_eq!(lease.lease_seq, other.lease_seq);
    assert!(matches!(
        session.sync_document(&mut peer),
        Err(CoreError::InstanceMismatch { .. })
    ));
    assert!(peer.validate_lease(lease).is_err());
    assert!(peer.commit_lease(lease).is_err());
    assert!(!peer.cancel_lease(lease).unwrap());
    let proposal = doc.commit_lease(lease).unwrap();
    assert!(matches!(
        delta_from_commit_proposal(&peer, &proposal),
        Err(CoreError::InstanceMismatch { .. })
    ));
    assert!(
        crate::interaction::plan_commit_proposal(&doc, &proposal)
            .unwrap()
            .is_no_change()
    );
    let mut history = HistoryStack::default();
    history.reset_to_document(&doc);
    assert!(history.is_current(&doc));
    assert!(!history.is_current(&peer));
    let mut delta = EditDelta::new(
        &doc,
        vec![EditOp::InsertCurveKey {
            track,
            key: key(2, 3.0),
        }],
    );
    assert!(matches!(
        apply_delta(&mut peer, &delta),
        Err(CoreError::InstanceMismatch { .. })
    ));
    assert!(matches!(
        apply_delta(&mut peer, &EditDelta::new(&doc, vec![])),
        Err(CoreError::InstanceMismatch { .. })
    ));
    peer.validate_lease(other).unwrap();
    let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
    let inverse = applied.delta().inverse_ops.clone();
    delta.rebind_to_doc(&peer);
    let foreign = apply_delta(&mut peer, &delta)
        .unwrap()
        .into_inner()
        .unwrap();
    assert!(matches!(
        history.record(foreign, "peer"),
        Err(CoreError::InstanceMismatch { .. })
    ));
    history.record(applied, "local").unwrap();
    let patch = EditDelta::new(&peer, inverse);
    assert!(matches!(
        apply_delta(&mut peer, &patch),
        Err(CoreError::InstanceMismatch { .. })
    ));
    let head = peer.stamp();
    assert_eq!(head.history_head, doc.history_head());
    assert!(matches!(
        history.jump_to(&mut doc, head, 0),
        Err(CoreError::InstanceMismatch { .. })
    ));
    assert!(matches!(
        history.undo(&mut peer),
        Err(CoreError::InstanceMismatch { .. })
    ));
    assert!(matches!(
        history.redo(&mut peer),
        Err(CoreError::InstanceMismatch { .. })
    ));
    assert!(matches!(
        history.jump_to(&mut peer, head, 0),
        Err(CoreError::InstanceMismatch { .. })
    ));
    assert_eq!(history.undo_label(), Some("local"));
    history.undo(&mut doc).unwrap().unwrap();
    history.clear();
    assert_eq!(history.current_head(), None);
    assert_eq!(history.redo_len(), 0);
    history.reset_to_document(&peer);
    assert!(history.is_current(&peer));
}

#[test]
fn no_publication_preserves_redo_and_peer_preview_after_stamp_validation() {
    let mut doc = TimelineDoc::new(DocId(95));
    let (a, b) = groups(&mut doc);
    let stale = EditDelta::new(&doc, vec![]);
    let delta = EditDelta::new(
        &doc,
        vec![EditOp::InsertCurveKey {
            track: a,
            key: key(0, 2.0),
        }],
    );
    let mut history = HistoryStack::default();
    history
        .record(
            apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap(),
            "insert",
        )
        .unwrap();
    history.undo(&mut doc).unwrap().unwrap();
    let lease = doc
        .begin_lease(SessionId(8), &[a], KeyCollisionPolicy::Reject)
        .unwrap();
    let before = (doc.stamp(), doc.publish_rev(), doc.preview_seq());
    assert!(matches!(
        apply_delta(&mut doc, &stale),
        Err(CoreError::HistoryHeadMismatch { .. })
    ));
    for ops in [
        vec![],
        vec![EditOp::SetCurveTrackKeys {
            track: a,
            keys: vec![],
        }],
        vec![EditOp::ReplaceCurveRange {
            track: a,
            min_tick: Tick(-1),
            max_tick: Tick(1),
            keys: vec![],
        }],
        vec![
            EditOp::SetCurveTrackKeys {
                track: a,
                keys: vec![],
            },
            EditOp::MoveTrack {
                track: a,
                parent: None,
                insert_before: Some(b),
            },
        ],
        vec![EditOp::MoveTrack {
            track: a,
            parent: None,
            insert_before: Some(b),
        }],
        vec![EditOp::MoveTrack {
            track: b,
            parent: None,
            insert_before: None,
        }],
    ] {
        let delta = EditDelta::new(&doc, ops);
        let result = apply_delta(&mut doc, &delta).unwrap();
        assert!(result.as_ref().is_no_change());
        assert_eq!(result.map(|v| v.receipt.new_head).into_inner(), None);
        assert_eq!(before, (doc.stamp(), doc.publish_rev(), doc.preview_seq()));
        doc.validate_lease(lease).unwrap();
    }
    let invalid = EditDelta::new(
        &doc,
        vec![EditOp::ReplaceCurveRange {
            track: a,
            min_tick: Tick(5),
            max_tick: Tick(1),
            keys: vec![],
        }],
    );
    assert!(apply_delta(&mut doc, &invalid).is_err());
    doc.validate_lease(lease).unwrap();
    assert_eq!(history.redo_label(), Some("insert"));
    history.redo(&mut doc).unwrap().unwrap();
    let id = doc.curve_track(a).unwrap().dense_to_key()[0];
    let identical = EditDelta::new(
        &doc,
        vec![EditOp::SetCurveTrackKeys {
            track: a,
            keys: vec![(id, key(0, 2.))],
        }],
    );
    assert!(apply_delta(&mut doc, &identical).unwrap().is_no_change());
    let value = EditOutcome::Changed(4_u32);
    assert_eq!(value.as_ref().into_inner(), Some(&4));
    assert_eq!(value.map(|n| n * 2).into_inner(), Some(8));
}

#[test]
fn owner_indices_follow_arenas_and_generations_through_history() {
    let mut doc = TimelineDoc::new(DocId(92));
    let (_, c) = groups(&mut doc);
    let m = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let cid = doc.add_clip(c, clip(5, 10)).unwrap();
    let marker = Marker::new(
        clip(1, 2).range().unwrap(),
        PayloadId(7),
        alloc::string::String::new(),
    );
    let mid = doc.add_marker(m, marker.clone()).unwrap();
    let delta = EditDelta::new(
        &doc,
        vec![
            EditOp::RemoveClip { track: c, id: cid },
            EditOp::RemoveMarker { track: m, id: mid },
        ],
    );
    let mut history = HistoryStack::default();
    history
        .record(
            apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap(),
            "remove",
        )
        .unwrap();
    assert_eq!((doc.clip_owner(cid), doc.marker_owner(mid)), (None, None));
    history.undo(&mut doc).unwrap().unwrap();
    assert_eq!(
        (doc.clip_owner(cid), doc.marker_owner(mid)),
        (Some(c), Some(m))
    );
    #[cfg(feature = "binary")]
    {
        let restored =
            crate::binary::decode_doc(&crate::binary::encode_doc(&doc).unwrap()).unwrap();
        assert_eq!(
            (restored.clip_owner(cid), restored.marker_owner(mid)),
            (Some(c), Some(m))
        );
        assert!(matches!(
            restored.validate_stamp(doc.stamp()),
            Err(CoreError::InstanceMismatch { .. })
        ));
    }
    history.redo(&mut doc).unwrap().unwrap();
    let new_c = doc.add_clip(c, clip(1, 5)).unwrap();
    let new_m = doc.add_marker(m, marker).unwrap();
    assert_eq!((doc.clip_owner(cid), doc.marker_owner(mid)), (None, None));
    assert_eq!(
        (doc.clip_owner(new_c), doc.marker_owner(new_m)),
        (Some(c), Some(m))
    );
}

#[test]
fn same_link_replacement_dirties_only_owner_and_relink_dirties_both_groups() {
    let mut doc = TimelineDoc::new(DocId(923));
    let [a, b, c, d] = core::array::from_fn(|_| {
        doc.add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap()
    });
    let [edited, peer, target, other] = [a, b, c, d].map(|t| doc.add_clip(t, clip(0, 10)).unwrap());
    let from = doc.add_link_group(&[edited, peer]).unwrap();
    let to = doc.add_link_group(&[target, other]).unwrap();
    let mut updated = doc.clip(edited).unwrap().clone();
    updated.start = Tick(20);
    let edit = EditDelta::new(
        &doc,
        vec![EditOp::ReplaceClip {
            track: a,
            id: edited,
            clip: updated.clone(),
        }],
    );
    let applied = apply_delta(&mut doc, &edit).unwrap().into_inner().unwrap();
    assert_eq!(applied.receipt.dirty_tracks, [a]);
    assert_eq!(doc.link_group(from).unwrap().clips(), [edited, peer]);
    updated.link_group = Some(to);
    let edit = EditDelta::new(
        &doc,
        vec![EditOp::ReplaceClip {
            track: a,
            id: edited,
            clip: updated,
        }],
    );
    let applied = apply_delta(&mut doc, &edit).unwrap().into_inner().unwrap();
    assert_eq!(applied.receipt.dirty_tracks, [a, b, c, d]);
    assert_eq!(doc.link_group(from).unwrap().clips(), [peer]);
    assert_eq!(doc.link_group(to).unwrap().clips(), [edited, target, other]);
    let mut history = HistoryStack::default();
    history.record(applied, "relink").unwrap();
    history.undo(&mut doc).unwrap();
    assert_eq!(doc.link_group(from).unwrap().clips(), [edited, peer]);
    history.redo(&mut doc).unwrap();
    assert_eq!(doc.link_group(to).unwrap().clips(), [edited, target, other]);
}

#[test]
fn batch_key_updates_validate_the_final_layout_and_publish_one_scope() {
    let mut doc = TimelineDoc::new(DocId(121));
    let mut keys = CurveTrack::default();
    let [a, b, c] = [10, 20, 40].map(|tick| keys.insert_key(key(tick, 1.0)).unwrap());
    let track = doc.add_track(None, TrackKind::Curve(keys)).unwrap();
    let before = doc.publication_stamp();
    for changes in [
        vec![(a, key(20, 2.0))],
        vec![(a, key(30, 2.0)), (b, key(30, 3.0))],
        vec![(a, key(30, 2.0)), (a, key(35, 3.0))],
        vec![(a, key(30, 2.0)), (b, key(35, f64::NAN))],
        vec![(KeyId::from_raw(99, 0), key(5, 1.0))],
    ] {
        let delta = EditDelta::new(&doc, vec![EditOp::UpdateCurveKeys { track, changes }]);
        assert!(apply_delta(&mut doc, &delta).is_err());
        assert_eq!(doc.publication_stamp(), before);
        assert_eq!(
            doc.curve_track(track).unwrap().times(),
            &[Tick(10), Tick(20), Tick(40)]
        );
    }
    let mut delta = EditDelta::new(
        &doc,
        vec![EditOp::UpdateCurveKeys {
            track,
            changes: vec![(a, key(20, 2.0)), (b, key(30, 3.0))],
        }],
    );
    delta.selection.initiating_view.push((track, a, b));
    let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
    let scope = applied.receipt.change_scope();
    assert_eq!(scope.before, before);
    assert_eq!(scope.after, doc.publication_stamp());
    assert_eq!(scope.changes.selection, delta.selection);
    assert!(
        scope.changes.tracks[0]
            .mask
            .contains(TrackChangeMask::KEY_TIME | TrackChangeMask::KEY_VALUE)
    );
    let keys = doc.curve_track(track).unwrap();
    assert_eq!(keys.times(), &[Tick(20), Tick(30), Tick(40)]);
    assert_eq!(keys.dense_to_key(), &[a, b, c]);
    let inverse = EditDelta::new(&doc, applied.into_delta().inverse_ops);
    apply_delta(&mut doc, &inverse).unwrap();
    assert_eq!(doc.curve_track(track).unwrap().key(a), Some(key(10, 1.0)));
}

#[test]
fn directed_transition_and_clip_fades_validate_atomically_and_restore() {
    use crate::{FadeCurve, FadeEnvelope, eval::sample_clips};
    let mut doc = TimelineDoc::new(DocId(122));
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let a = doc.add_clip(track, clip(0, 20)).unwrap();
    let b = doc.add_clip(track, clip(10, 30)).unwrap();
    let edge = *doc.crossfade(track, a, b).unwrap();
    let phase = FadeEnvelope {
        start: Tick(-5),
        duration: Tick(20),
        curve: FadeCurve::Exponential { exponent: 2.0 },
    };
    let fades = ClipFades {
        incoming: Some(phase),
        outgoing: None,
    };
    let envelope = TransitionEnvelope {
        phase,
        rising_clip: a,
    };
    let set_fades = EditOp::SetClipFades { clip: a, fades };
    let set_edge = |envelope| EditOp::SetTransitionEnvelope {
        transition: edge.id,
        envelope,
    };
    let before = doc.publication_stamp();
    let invalid = FadeEnvelope {
        duration: Tick::ZERO,
        ..phase
    };
    for op in [
        set_edge(TransitionEnvelope {
            rising_clip: ClipId::from_raw(999, 0),
            ..envelope
        }),
        set_edge(TransitionEnvelope {
            phase: invalid,
            ..envelope
        }),
        EditOp::SetClipFades {
            clip: b,
            fades: ClipFades {
                incoming: Some(invalid),
                outgoing: None,
            },
        },
    ] {
        let delta = EditDelta::new(&doc, vec![set_fades.clone(), op]);
        assert!(apply_delta(&mut doc, &delta).is_err());
        assert_eq!(doc.publication_stamp(), before);
        assert_eq!(doc.clip(a).unwrap().fades, ClipFades::none());
    }
    let delta = EditDelta::new(&doc, vec![set_fades, set_edge(envelope)]);
    let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(a).unwrap().fades, fades);
    assert_eq!(doc.transition(edge.id).unwrap().envelope, envelope);
    let mut samples = Vec::new();
    sample_clips(&doc, track, Tick(5).into(), &mut samples).unwrap();
    assert_eq!(samples[0].blend_weight, 0.25);
    sample_clips(&doc, track, Tick(15).into(), &mut samples).unwrap();
    assert_eq!(
        (samples[0].blend_weight, samples[1].blend_weight),
        (0.25, 0.75)
    );
    #[cfg(feature = "binary")]
    {
        let bytes = crate::binary::encode_doc(&doc).unwrap();
        let decoded = crate::binary::decode_doc(&bytes).unwrap();
        assert_eq!(decoded.clip(a).unwrap().fades, fades);
        assert_eq!(decoded.transition(edge.id).unwrap().envelope, envelope);
        assert!(crate::binary::encode_doc_v1_compatible(&doc).is_err());
    }
    #[cfg(feature = "serde")]
    {
        let json = serde_json::to_string(&doc).unwrap();
        let decoded: TimelineDoc = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.clip(a).unwrap().fades, fades);
        assert_eq!(decoded.transition(edge.id).unwrap().envelope, envelope);
    }
    let inverse = EditDelta::new(&doc, applied.into_delta().inverse_ops);
    apply_delta(&mut doc, &inverse).unwrap();
    assert_eq!(doc.clip(a).unwrap().fades, ClipFades::none());
    assert_eq!(doc.transition(edge.id).unwrap().envelope, edge.envelope);
}

#[test]
fn structural_receipts_report_sibling_positions_and_restore_explicit_order() {
    let mut doc = TimelineDoc::new(DocId(123));
    let a = curve(&mut doc);
    let b = curve(&mut doc);
    doc.set_explicit_layer_order(vec![b, a]).unwrap();
    let delta = EditDelta::new(&doc, vec![EditOp::RemoveTrack { track: a }]);
    let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
    assert_eq!(doc.explicit_layer_order(), &[b]);
    let row = applied.receipt.changes.rows[0];
    assert_eq!(
        (row.track, row.old_index, row.new_index),
        (a, Some(0), None)
    );
    assert_eq!(applied.receipt.changes.tracks[0].after, TimeDamage::None);
    let inverse = EditDelta::new(&doc, applied.into_delta().inverse_ops);
    let restored = apply_delta(&mut doc, &inverse)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(doc.explicit_layer_order(), &[b, a]);
    assert_eq!(restored.receipt.changes.rows[0].new_index, Some(0));
}

#[test]
fn batch_updates_in_mixed_staging_reorder_handles_and_preserve_untouched_keys() {
    let mut doc = TimelineDoc::new(DocId(124));
    let mut curve = CurveTrack::default();
    let [a, b, c] = [10, 20, 30].map(|t| curve.insert_key(key(t, 1.0)).unwrap());
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let clips = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let id = doc.add_clip(clips, clip(0, 20)).unwrap();
    let fades = ClipFades::from_legacy_durations(Tick(20), Tick(3), Tick(5)).unwrap();
    let delta = EditDelta::new(
        &doc,
        vec![
            EditOp::SetClipFades { clip: id, fades },
            EditOp::UpdateCurveKeys {
                track,
                changes: vec![(a, key(30, 4.0)), (c, key(10, 5.0))],
            },
        ],
    );
    let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
    let updated = doc.curve_track(track).unwrap();
    assert_eq!(updated.dense_to_key(), &[c, b, a]);
    assert_eq!(updated.key(b), Some(key(20, 1.0)));
    assert_eq!(updated.key(a), Some(key(30, 4.0)));
    assert_eq!(doc.clip(id).unwrap().fades, fades);
    assert_eq!(applied.receipt.changes.tracks.len(), 2);
}

#[test]
fn direct_clip_reversal_preserves_the_directed_envelope() {
    let mut doc = TimelineDoc::new(DocId(111));
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let a = doc.add_clip(track, clip(0, 20)).unwrap();
    let b = doc.add_clip(track, clip(10, 30)).unwrap();
    let id = doc.crossfade(track, a, b).unwrap().id;
    let envelope = TransitionEnvelope {
        phase: crate::FadeEnvelope {
            start: Tick(-5),
            duration: Tick(24),
            curve: crate::FadeCurve::Linear,
        },
        rising_clip: b,
    };
    doc.set_transition_envelope(id, envelope).unwrap();
    doc.replace_clip(track, a, clip(15, 35)).unwrap();
    let edge = doc.crossfade(track, b, a).unwrap();
    assert_eq!((edge.id, edge.envelope), (id, envelope));
    assert_eq!((edge.left_clip, edge.right_clip), (b, a));
    assert!(doc.crossfade(track, a, b).is_none());
}
