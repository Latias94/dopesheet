use super::*;
use crate::model::TrackFlags;

fn publish(doc: &mut TimelineDoc, history: &mut HistoryStack, op: EditOp) -> ChangeSet {
    let applied = doc
        .apply_owned(EditDelta::new(doc, vec![op]))
        .unwrap()
        .into_inner()
        .unwrap();
    let changes = applied.receipt.changes.clone();
    history.record(applied, "edit").unwrap();
    changes
}

fn jump(doc: &mut TimelineDoc, history: &mut HistoryStack, position: usize) -> Vec<ApplyReceipt> {
    let stamp = doc.stamp();
    history.jump_to(doc, stamp, position).unwrap()
}

#[test]
fn sparse_scalar_properties_and_hierarchy_round_trip_exactly() {
    let mut doc = TimelineDoc::new(DocId(190));
    let track = curve(&mut doc);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let mut sample = key(10, 0.);
    sample.pre_value = Some(0.);
    let id = doc
        .edit_curve_track(track, |c| c.insert_key(sample))
        .unwrap();
    let mut next = sample;
    next.tangent.in_dt = -0.;
    next.pre_value = Some(-0.);
    next.value = -0.;
    let mut history = HistoryStack::default();
    let ops = [
        EditOp::UpdateCurveKey {
            track,
            id,
            key: next,
        },
        EditOp::SetCurveDefaultValue { track, value: -0. },
        EditOp::SetCurveSettings {
            track,
            smooth_mode: CurveSmoothMode::ContinuousAccel,
            pre_extrapolation: Extrapolation::Hold,
            post_extrapolation: Extrapolation::Linear,
            cyclic_handles: false,
        },
        EditOp::AddCurveModifier {
            track,
            modifier: CurveModifier::Stepped {
                step_ticks: Tick(5),
                offset_ticks: Tick(0),
                range: None,
            },
        },
        EditOp::SetTrackProperties {
            track,
            properties: TrackProperties {
                name: "position".into(),
                ..TrackProperties::default()
            },
        },
        EditOp::SetTrackProperties {
            track,
            properties: TrackProperties {
                name: "position".into(),
                flags: TrackFlags::SOLO,
                ..TrackProperties::default()
            },
        },
        EditOp::MoveTrack {
            track,
            parent: None,
            insert_before: None,
        },
        EditOp::ReparentTrack {
            track,
            parent: Some(group),
        },
    ];
    let changes = ops.map(|op| publish(&mut doc, &mut history, op));
    assert_eq!(
        changes[0].tracks[0].mask,
        TrackChangeMask::KEY_VALUE | TrackChangeMask::TANGENT
    );
    assert_eq!(changes[0].tracks[0].before, TimeDamage::Point(Tick(10)));
    assert_eq!(changes[4].tracks[0].mask, TrackChangeMask::NAME);
    assert_eq!(changes[5].tracks[0].mask, TrackChangeMask::FLAGS);
    assert_eq!(changes[6].rows[0].new_index, Some(1));
    assert_eq!(changes[7].rows[0].new_parent, Some(group));
    assert!(doc.has_solo_track());
    let inverse = jump(&mut doc, &mut history, 0);
    for (receipt, change) in inverse.iter().zip(changes.iter().rev()) {
        assert_eq!(receipt.changes, change.reversed());
    }
    let c = doc.curve_track(track).unwrap();
    assert!(same_key(c.key(id).unwrap(), sample));
    assert_eq!(c.default_value().to_bits(), 0);
    assert_eq!(c.modifiers(), []);
    assert!(!doc.has_solo_track());
    assert_eq!(doc.root_tracks(), &[track, group]);
    jump(&mut doc, &mut history, changes.len());
    let c = doc.curve_track(track).unwrap();
    assert!(same_key(c.key(id).unwrap(), next));
    assert!(c.default_value().is_sign_negative());
    assert_eq!(c.modifiers().len(), 1);
    assert_eq!(c.smooth_mode, CurveSmoothMode::ContinuousAccel);
    assert!(doc.has_solo_track());
    assert_eq!(doc.track(track).unwrap().parent(), Some(group));
}

#[test]
fn signed_zero_identity_and_net_zero_batches_preserve_redo_and_peer_lease() {
    let mut doc = TimelineDoc::new(DocId(191));
    let (track, lane) = groups(&mut doc);
    let clip_id = doc.add_clip(lane, clip(0, 5)).unwrap();
    let mut sample = key(1, -0.);
    sample.tangent.in_dv = -0.;
    sample.pre_value = Some(-0.);
    let id = doc
        .edit_curve_track(track, |c| c.insert_key(sample))
        .unwrap();
    let mut history = HistoryStack::default();
    let update = |key| EditOp::UpdateCurveKey { track, id, key };
    publish(&mut doc, &mut history, update(key(2, 3.)));
    history.undo(&mut doc).unwrap();
    let lease = doc
        .begin_lease(SessionId(9), &[track], KeyCollisionPolicy::Reject)
        .unwrap();
    let before = doc.publication_stamp();
    let mut other = sample;
    other.tangent.in_dv = 0.;
    for ops in [
        vec![update(sample)],
        vec![update(other), update(sample)],
        vec![
            update(sample),
            EditOp::SetClipFades {
                clip: clip_id,
                fades: ClipFades::default(),
            },
        ],
        vec![EditOp::SetCurveDefaultValue { track, value: 0. }],
        vec![EditOp::SetTimebase {
            timebase: doc.timebase().clone(),
        }],
    ] {
        assert!(
            doc.apply_owned(EditDelta::new(&doc, ops))
                .unwrap()
                .is_no_change()
        );
        assert_eq!(before, doc.publication_stamp());
        doc.validate_lease(lease).unwrap();
        assert_eq!(history.redo_len(), 1);
    }
    let change = publish(&mut doc, &mut history, update(other));
    assert_eq!(change.tracks[0].mask, TrackChangeMask::TANGENT);
    assert_eq!(history.redo_len(), 0);
    assert!(doc.validate_lease(lease).is_err());
}

#[test]
fn quaternion_derivatives_and_discrete_reordering_survive_replay() {
    let mut doc = TimelineDoc::new(DocId(192));
    let mut q = QuatTrack::default();
    let id = q
        .insert_hermite_key(Tick(1), [1., 2., 3., 4.], [1.; 4], [-0.; 4])
        .unwrap();
    q.insert_key(Tick(5), [0., 0., 0., 1.], QuatInterp::Slerp)
        .unwrap();
    let original = q.quats()[0].map(f64::to_bits);
    let track = doc.add_track(None, TrackKind::Quat(q)).unwrap();
    let mut d = DiscreteTrack::default();
    let event = d.insert_key(Tick(1), PayloadId(9)).unwrap();
    d.insert_key(Tick(5), PayloadId(10)).unwrap();
    let lane = doc.add_track(None, TrackKind::Discrete(d)).unwrap();
    let mut history = HistoryStack::default();
    publish(
        &mut doc,
        &mut history,
        EditOp::UpdateQuatHermiteKey {
            track,
            id,
            tick: Tick(8),
            quat: [3., 4., 5., 6.],
            interp: QuatInterp::Slerp,
            in_tangent: [-0.; 4],
            out_tangent: [2.; 4],
        },
    );
    publish(
        &mut doc,
        &mut history,
        EditOp::UpdateDiscreteKey {
            track: lane,
            id: event,
            tick: Tick(9),
            payload: PayloadId(42),
        },
    );
    let read = |doc: &TimelineDoc| {
        let TrackKind::Quat(q) = doc.track(track).unwrap().kind() else {
            unreachable!()
        };
        let TrackKind::Discrete(d) = doc.track(lane).unwrap().kind() else {
            unreachable!()
        };
        let i = q.dense_index(id).unwrap();
        let j = d.dense_index(event).unwrap();
        (
            q.quats()[i].map(f64::to_bits),
            q.in_tangents()[i].map(f64::to_bits),
            q.out_tangents()[i].map(f64::to_bits),
            q.times()[i],
            d.times()[j],
            d.payloads()[j],
        )
    };
    let edited = read(&doc);
    assert_eq!(edited.1, [(-0_f64).to_bits(); 4]);
    assert_eq!(edited.5, PayloadId(42));
    for _ in 0..3 {
        jump(&mut doc, &mut history, 0);
        assert_eq!(
            read(&doc),
            (
                original,
                [1_f64.to_bits(); 4],
                [(-0_f64).to_bits(); 4],
                Tick(1),
                Tick(1),
                PayloadId(9)
            )
        );
        jump(&mut doc, &mut history, 2);
        assert_eq!(read(&doc), edited);
    }
}

#[test]
fn sparse_markers_media_groups_and_timebase_replay_indices() {
    let mut doc = TimelineDoc::new(DocId(193));
    let tracks = [curve(&mut doc), curve(&mut doc)];
    let lane = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let marker = |t, d, label: &str| {
        Marker::new(
            TickRange::try_new(Tick(t), Tick(d)).unwrap(),
            PayloadId(8),
            label.into(),
        )
    };
    let id = doc.add_marker(lane, marker(0, 0, "original")).unwrap();
    let fixed = doc.add_marker(lane, marker(5, 0, "fixed")).unwrap();
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let left = doc.add_clip(track, clip(0, 20)).unwrap();
    let right = doc.add_clip(track, clip(10, 30)).unwrap();
    let edge = doc.crossfade(track, left, right).unwrap().id;
    let fades = ClipFades::from_legacy_durations(Tick(20), Tick(2), Tick(3)).unwrap();
    let mut source = doc.clip(left).unwrap().clone();
    source.fades = fades;
    source.source_in = Tick(4);
    let base = doc.timebase().clone();
    let timebase = Timebase {
        frame_rate: FrameRate::FPS_24,
        ..base.clone()
    };
    let mut history = HistoryStack::default();
    let changes = [
        EditOp::ReplaceMarker {
            track: lane,
            id,
            marker: marker(0, 0, "renamed"),
        },
        EditOp::ReplaceMarker {
            track: lane,
            id,
            marker: marker(7, 4, "moved"),
        },
        EditOp::SetClipFades { clip: left, fades },
        EditOp::ReplaceClip {
            track,
            id: left,
            clip: source,
        },
        EditOp::SetTransitionCurve {
            id: edge,
            curve: TransitionCurve::SmoothStep,
        },
        EditOp::AddLinkGroup {
            clips: vec![right, left],
        },
        EditOp::AddChannelGroup {
            group: ChannelGroup::Vec2(tracks),
        },
        EditOp::SetTimebase {
            timebase: timebase.clone(),
        },
    ]
    .map(|op| publish(&mut doc, &mut history, op));
    assert_eq!(changes[1].tracks[0].before, TimeDamage::Point(Tick(0)));
    assert_eq!(
        changes[1].tracks[0].after,
        TimeDamage::Range(TickRange::try_new(Tick(7), Tick(4)).unwrap())
    );
    assert_eq!(changes[4].tracks[0].mask, TrackChangeMask::TRANSITION);
    assert!(changes[7].timebase_changed);
    let link = doc.clip(left).unwrap().link_group.unwrap();
    let channel = ChannelGroupId::from_raw(0, 1);
    assert!(doc.channel_group(channel).is_some());
    publish(
        &mut doc,
        &mut history,
        EditOp::ReplaceLinkGroup {
            id: link,
            clips: vec![right],
        },
    );
    publish(&mut doc, &mut history, EditOp::RemoveLinkGroup { id: link });
    publish(
        &mut doc,
        &mut history,
        EditOp::RemoveChannelGroup { id: channel },
    );
    for _ in 0..2 {
        jump(&mut doc, &mut history, 0);
        assert_eq!(doc.marker(id).unwrap().label, "original");
        assert_eq!(doc.clip(left).unwrap().source_in, Tick(0));
        assert_eq!(doc.clip(left).unwrap().fades, ClipFades::default());
        assert_eq!(
            doc.transition(edge).unwrap().curve(),
            TransitionCurve::Linear
        );
        assert!(doc.link_group(link).is_none());
        assert!(doc.channel_group(channel).is_none());
        assert_eq!(doc.timebase(), &base);
        jump(&mut doc, &mut history, 8);
        let TrackKind::Marker(index) = doc.track(lane).unwrap().kind() else {
            unreachable!()
        };
        assert_eq!(index.markers(), &[fixed, id]);
        assert_eq!(index.max_end(), &[Tick(5), Tick(11)]);
        assert!(index.has_ranges());
        assert_eq!(doc.timebase(), &timebase);
        assert_eq!(doc.clip(left).unwrap().fades, fades);
        assert_eq!(doc.clip(left).unwrap().source_in, Tick(4));
        assert_eq!(
            doc.transition(edge).unwrap().curve(),
            TransitionCurve::SmoothStep
        );
        assert_eq!(doc.link_group(link).unwrap().clips(), &[left, right]);
        assert_eq!(
            doc.channel_group(channel),
            Some(&ChannelGroup::Vec2(tracks))
        );
        jump(&mut doc, &mut history, 11);
        assert!(doc.clip(right).unwrap().link_group.is_none());
        assert!(doc.channel_group(channel).is_none());
    }
}

#[test]
fn shared_byte_budget_evicts_at_chain_ends_and_releases_storage() {
    let mut doc = TimelineDoc::new(DocId(194));
    let track = curve(&mut doc);
    let mut history = HistoryStack::default();
    assert_eq!(history.limits(), HistoryLimits::default());
    for n in 1..=4 {
        publish(
            &mut doc,
            &mut history,
            EditOp::SetCurveDefaultValue {
                track,
                value: f64::from(n),
            },
        );
    }
    let bytes = history.undo_bytes() / 4;
    history.undo(&mut doc).unwrap();
    assert_eq!(history.redo_bytes(), bytes);
    history.set_limits(HistoryLimits {
        max_bytes: bytes * 2,
        ..history.limits()
    });
    assert_eq!(history.estimated_bytes(), bytes * 2);
    assert_eq!((history.undo_len(), history.redo_len()), (1, 1));
    assert!(!history.over_budget());
    jump(&mut doc, &mut history, 0);
    assert_eq!(
        doc.curve_track(track).unwrap().default_value().to_bits(),
        2_f64.to_bits()
    );
    jump(&mut doc, &mut history, 2);
    assert_eq!(history.redo_bytes(), 0);
    history.clear_and_release();
    assert_eq!(history.current_head(), None);
    assert_eq!(history.estimated_bytes(), 0);
    assert_eq!(history.entries(), []);
}

#[test]
fn oversized_entries_obey_policy_after_the_entire_jump() {
    for policy in [
        OversizedEntryPolicy::KeepNewest,
        OversizedEntryPolicy::DropAndReset,
    ] {
        let mut doc = TimelineDoc::new(DocId(195));
        let track = curve(&mut doc);
        let mut history = HistoryStack::with_limits(HistoryLimits {
            max_bytes: 16 * 1024,
            oversized_entry: policy,
            ..HistoryLimits::default()
        });
        for n in 1..=3 {
            publish(
                &mut doc,
                &mut history,
                EditOp::SetCurveDefaultValue {
                    track,
                    value: f64::from(n),
                },
            );
        }
        publish(
            &mut doc,
            &mut history,
            EditOp::SetTrackProperties {
                track,
                properties: TrackProperties {
                    name: "x".repeat(64 * 1024),
                    ..TrackProperties::default()
                },
            },
        );
        assert_eq!(history.undo_len(), 4);
        assert_eq!(jump(&mut doc, &mut history, 0).len(), 4);
        assert_eq!(doc.curve_track(track).unwrap().default_value().to_bits(), 0);
        assert!(!history.over_budget());
        assert_eq!(history.redo_len(), 3);
        assert!(history.is_current(&doc));
        history.set_limits(HistoryLimits {
            max_bytes: 1,
            ..history.limits()
        });
        let keep = policy == OversizedEntryPolicy::KeepNewest;
        assert_eq!(history.redo_len(), usize::from(keep));
        assert_eq!(history.over_budget(), keep);
        publish(
            &mut doc,
            &mut history,
            EditOp::SetCurveDefaultValue { track, value: 7. },
        );
        assert_eq!(history.undo_len(), usize::from(keep));
        assert_eq!(history.redo_bytes(), 0);
        assert_eq!(history.over_budget(), keep);
        assert!(history.is_current(&doc));
    }
}

#[test]
fn stamped_jump_rejects_reindexed_positions_even_when_the_head_matches() {
    let mut doc = TimelineDoc::new(DocId(191));
    let mut history = HistoryStack::new(3);
    for _ in 0..3 {
        publish(
            &mut doc,
            &mut history,
            EditOp::AddTrack {
                parent: None,
                kind: TrackKind::Group,
            },
        );
    }
    let stamp = history.jump_stamp().unwrap();
    history.set_limits(HistoryLimits {
        max_entries: 2,
        ..history.limits()
    });
    assert!(history.jump_to_stamped(&mut doc, stamp, 1).is_err());
    assert_eq!(doc.stamp(), stamp.doc);
    let fresh = history.jump_stamp().unwrap();
    assert_eq!(
        history.jump_to_stamped(&mut doc, fresh, 1).unwrap().len(),
        1
    );
    let old = history.jump_stamp().unwrap();
    history.clear_and_release();
    history.reset_to_document(&doc);
    assert!(history.jump_to_stamped(&mut doc, old, 0).is_err());
}

#[test]
fn removed_track_history_counts_the_warmed_envelope() {
    let estimate = |warm| {
        let mut doc = TimelineDoc::new(DocId(195));
        let mut c = CurveTrack::default();
        for t in 0..1024 {
            c.insert_key(key(t, t as f64)).unwrap();
        }
        if warm {
            c.query_range_bounds(Tick(0), Tick(1023)).unwrap();
        }
        let track = doc.add_track(None, TrackKind::Curve(c)).unwrap();
        let mut history = HistoryStack::default();
        publish(&mut doc, &mut history, EditOp::RemoveTrack { track });
        let bytes = history.estimated_bytes();
        history.undo(&mut doc).unwrap();
        assert_eq!(doc.curve_track(track).unwrap().times().len(), 1024);
        bytes
    };
    assert!(estimate(true) > estimate(false));
}

#[test]
fn quaternion_updates_preserve_normalized_bits_and_negative_zero_in_both_paths() {
    for count in [1, 2] {
        let mut doc = TimelineDoc::new(DocId(196));
        let mut q = QuatTrack::default();
        let tick = Tick(0);
        let interp = QuatInterp::Slerp;
        let id = q.insert_key(tick, [0.1, 0.01, 0.99, 1.0], interp).unwrap();
        let quat = q.quats()[0];
        let track = doc.add_track(None, TrackKind::Quat(q)).unwrap();
        let same = EditOp::UpdateQuatKey {
            track,
            id,
            tick,
            quat,
            interp,
        };
        assert!(
            doc.apply_owned(EditDelta::new(&doc, vec![same; count]))
                .unwrap()
                .is_no_change()
        );
        let signed = EditOp::UpdateQuatHermiteKey {
            track,
            id,
            tick,
            quat,
            interp,
            in_tangent: [-0.; 4],
            out_tangent: [0.; 4],
        };
        let ops = vec![signed; count];
        assert!(
            !doc.apply_owned(EditDelta::new(&doc, ops.clone()))
                .unwrap()
                .is_no_change()
        );
        let TrackKind::Quat(q) = doc.track(track).unwrap().kind() else {
            unreachable!()
        };
        assert_eq!(
            q.in_tangents()[0].map(f64::to_bits),
            [(-0.0_f64).to_bits(); 4]
        );
        assert_eq!(q.quats()[0].map(f64::to_bits), quat.map(f64::to_bits));
        assert!(
            doc.apply_owned(EditDelta::new(&doc, ops))
                .unwrap()
                .is_no_change()
        );
    }
}

#[test]
fn host_record_replays_sparse_collision_with_fresh_heads_and_redo_selection() {
    let mut doc = TimelineDoc::new(DocId(301));
    let track = curve(&mut doc);
    let (a, b) = doc
        .edit_curve_track(track, |c| {
            Ok((c.insert_key(key(0, 1.))?, c.insert_key(key(8, 8.))?))
        })
        .unwrap();
    let lease = doc
        .begin_lease(SessionId(1), &[track], KeyCollisionPolicy::DualValuedKnot)
        .unwrap();
    doc.scale_lease_curve(lease, track, Tick(0), 0.).unwrap();
    let prepared = doc.prepare_lease(lease).unwrap().into_inner().unwrap();
    assert_eq!(prepared.publication_stamp(), doc.publication_stamp());
    assert_eq!(
        prepared.preview_stamp(),
        Some(crate::PreviewStamp {
            lease,
            preview_seq: doc.preview_seq()
        })
    );
    assert_eq!(prepared.delta().selection.replaced_keys, [(track, a, b)]);
    let applied = doc
        .publish_prepared(prepared)
        .unwrap()
        .into_inner()
        .unwrap();
    let (receipt, undo) = applied.into_undo_record(CommitKind::Retimed, "collapse");
    assert_eq!(undo.expected_stamp(), doc.stamp());
    assert_eq!(undo.label(), "collapse");
    assert_eq!(undo.kind(), CommitKind::Retimed);
    assert!(!undo.is_redo());
    assert!(undo.estimated_bytes() > size_of::<TimelineUndoRecord>());
    doc.begin_lease(SessionId(2), &[track], KeyCollisionPolicy::Reject)
        .unwrap();
    let (undone, redo) = undo.replay(&mut doc).unwrap();
    assert_eq!(undone.before_stamp, receipt.after_stamp);
    assert_eq!(undone.after_stamp, doc.publication_stamp());
    assert_eq!(undone.selection.replaced_keys, []);
    assert!(doc.preview().active_lease().is_none());
    assert_eq!(doc.curve_track(track).unwrap().dense_to_key(), &[a, b]);
    assert!(redo.is_redo());
    assert_eq!(redo.expected_stamp(), doc.stamp());
    let (redone, undo) = redo.replay(&mut doc).unwrap();
    assert!(!undo.is_redo());
    assert_eq!(redone.before_stamp, undone.after_stamp);
    assert_eq!(redone.new_head.0, receipt.new_head.0 + 2);
    assert_eq!(redone.publish_rev, receipt.publish_rev + 2);
    assert_eq!(redone.selection.replaced_keys, [(track, a, b)]);
    assert_eq!(redone.changes.selection, redone.selection);
    assert_eq!(doc.curve_track(track).unwrap().dense_to_key(), &[b]);
    doc.add_track(None, TrackKind::Group).unwrap();
    let stamp = doc.publication_stamp();
    assert!(matches!(
        undo.replay(&mut doc),
        Err(CoreError::HistoryHeadMismatch { .. })
    ));
    assert_eq!(doc.publication_stamp(), stamp);
}

#[test]
fn only_contiguous_host_records_coalesce_and_jump_buffers_clear_on_rejection() {
    let mut doc = TimelineDoc::new(DocId(302));
    let track = curve(&mut doc);
    let set = |doc: &mut TimelineDoc, value| {
        doc.apply_owned(EditDelta::new(
            doc,
            vec![EditOp::SetCurveDefaultValue { track, value }],
        ))
        .unwrap()
        .into_inner()
        .unwrap()
    };
    let (_, mut first) = set(&mut doc, 1.).into_undo_record(CommitKind::Edited, "one");
    let (_, second) = set(&mut doc, 2.).into_undo_record(CommitKind::Edited, "two");
    let (_, third) = set(&mut doc, 3.).into_undo_record(CommitKind::Edited, "three");
    assert!(!first.can_coalesce_with(&third));
    assert!(first.can_coalesce_with(&second));
    first.coalesce(second).unwrap();
    first.coalesce(third).unwrap();
    assert_eq!(first.label(), "three");
    let (_, redo) = first.replay(&mut doc).unwrap();
    assert_eq!(doc.curve_track(track).unwrap().default_value().to_bits(), 0);
    let (_, mut replayed) = redo.replay(&mut doc).unwrap();
    assert_eq!(
        doc.curve_track(track).unwrap().default_value().to_bits(),
        3f64.to_bits()
    );
    let mut stack = HistoryStack::default();
    let fourth = set(&mut doc, 4.);
    let (_, newer) = fourth.clone().into_undo_record(CommitKind::Edited, "four");
    assert!(!replayed.can_coalesce_with(&newer));
    assert!(replayed.coalesce(newer).is_err());
    stack.record(fourth, "four").unwrap();
    stack.record(set(&mut doc, 5.), "five").unwrap();
    let stamp = stack.jump_stamp().unwrap();
    let mut out = Vec::with_capacity(2);
    let ptr = out.as_ptr();
    stack
        .jump_to_stamped_into(&mut doc, stamp, 0, &mut out)
        .unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].after_stamp, out[1].before_stamp);
    let head = doc.stamp();
    stack.jump_to_into(&mut doc, head, 2, &mut out).unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(out.as_ptr(), ptr);
    stack.clear();
    assert!(
        stack
            .jump_to_stamped_into(&mut doc, stamp, 1, &mut out)
            .is_err()
    );
    assert_eq!(out, []);
}

#[test]
fn key_metadata_tangent_flags_discrete_kind_and_payload_meta_commit_and_undo() {
    use crate::curve::{KeyTangent, TangentFlags, TangentMode};
    use crate::interaction::EditCapabilities;
    use crate::model::{
        DiscreteKind, DiscreteTrack, KeyframeType, PayloadMeta, PayloadMetaKey, TrackKind,
    };
    use crate::transaction::TrackChangeMask;

    let mut doc = TimelineDoc::new(DocId(310));
    let tc = curve(&mut doc);
    let kc = doc
        .edit_curve_track(tc, |c| {
            c.insert_key(CurveKey::new(
                Tick(10),
                2.0,
                KeyTangent {
                    tangent_mode: TangentMode::Aligned,
                    in_dt: -10.0,
                    out_dt: 10.0,
                    flags: TangentFlags::empty(),
                    ..KeyTangent::default()
                },
            ))
        })
        .unwrap();
    let mut disc = DiscreteTrack::default();
    let kd = disc.insert_key(Tick(20), PayloadId(1)).unwrap();
    let td = doc.add_track(None, TrackKind::Discrete(disc)).unwrap();
    let mut history = HistoryStack::default();

    // 1. Flag-only tangent change must NOT collapse to NoChange and must require TANGENT_EDIT.
    let mut weighted_key = doc.curve_track(tc).unwrap().key(kc).unwrap();
    weighted_key.tangent.flags = TangentFlags::WEIGHTED;
    let delta_flag = EditDelta::new(
        &doc,
        vec![EditOp::UpdateCurveKey {
            track: tc,
            id: kc,
            key: weighted_key,
        }],
    );
    assert!(EditCapabilities::TANGENT_EDIT.allows_delta(&doc, &delta_flag));
    assert!(!EditCapabilities::KEY_EDIT.allows_delta(&doc, &delta_flag));
    let applied = doc.apply_owned(delta_flag).unwrap().into_inner().unwrap();
    assert!(
        applied.receipt.changes.tracks[0]
            .mask
            .contains(TrackChangeMask::TANGENT)
    );
    history.record(applied, "Weight tangent").unwrap();
    assert!(
        doc.curve_track(tc)
            .unwrap()
            .key(kc)
            .unwrap()
            .tangent
            .is_weighted()
    );

    // 2. SetKeyTypes commits sparsely with KEY_METADATA and round-trips Undo/Redo.
    let delta_kt = EditDelta::new(
        &doc,
        vec![
            EditOp::SetKeyTypes {
                track: tc,
                entries: vec![(kc, KeyframeType::Extreme)],
            },
            EditOp::SetKeyTypes {
                track: td,
                entries: vec![(kd, KeyframeType::Breakdown)],
            },
        ],
    );
    assert!(EditCapabilities::KEY_EDIT.allows_delta(&doc, &delta_kt));
    let applied_kt = doc.apply_owned(delta_kt).unwrap().into_inner().unwrap();
    assert!(
        applied_kt
            .receipt
            .changes
            .tracks
            .iter()
            .all(|t| t.mask == TrackChangeMask::KEY_METADATA)
    );
    history.record(applied_kt, "Set key types").unwrap();
    assert_eq!(
        doc.curve_track(tc).unwrap().key_type(kc),
        KeyframeType::Extreme
    );

    // 3. SetDiscreteKind + UpsertPayloadMeta + RemovePayloadMeta set payload_meta_changed and undo cleanly.
    let delta_disc = EditDelta::new(
        &doc,
        vec![EditOp::SetDiscreteKind {
            track: td,
            kind: DiscreteKind::Bool,
        }],
    );
    let applied_disc = doc.apply_owned(delta_disc).unwrap().into_inner().unwrap();
    history.record(applied_disc, "Set discrete kind").unwrap();

    let meta_key = PayloadMetaKey::Track(td, PayloadId(1));
    let delta_meta = EditDelta::new(
        &doc,
        vec![EditOp::UpsertPayloadMeta {
            key: meta_key,
            meta: PayloadMeta {
                label: "Active".into(),
                color_token: 2,
            },
        }],
    );
    let applied_meta = doc.apply_owned(delta_meta).unwrap().into_inner().unwrap();
    assert!(applied_meta.receipt.changes.payload_meta_changed);
    history.record(applied_meta, "Set payload meta").unwrap();
    assert_eq!(
        doc.resolve_payload_meta(td, PayloadId(1)).unwrap().label,
        "Active"
    );

    // Undo all 4 steps and Redo all 4 steps.
    for _ in 0..4 {
        history.undo(&mut doc).unwrap().unwrap();
    }
    assert!(doc.resolve_payload_meta(td, PayloadId(1)).is_none());
    assert_eq!(
        doc.curve_track(tc).unwrap().key_type(kc),
        KeyframeType::Keyframe
    );
    assert!(
        !doc.curve_track(tc)
            .unwrap()
            .key(kc)
            .unwrap()
            .tangent
            .is_weighted()
    );

    for _ in 0..4 {
        history.redo(&mut doc).unwrap().unwrap();
    }
    assert_eq!(
        doc.resolve_payload_meta(td, PayloadId(1)).unwrap().label,
        "Active"
    );
    assert_eq!(
        doc.curve_track(tc).unwrap().key_type(kc),
        KeyframeType::Extreme
    );
    assert!(
        doc.curve_track(tc)
            .unwrap()
            .key(kc)
            .unwrap()
            .tangent
            .is_weighted()
    );
}

#[test]
fn wave1_audit_regressions_multi_payload_meta_set_curve_keys_and_dup_key_types() {
    use crate::{KeyframeType, PayloadMeta, PayloadMetaKey};
    let mut doc = TimelineDoc::new(DocId(88));
    let mut curve = CurveTrack::default();
    let k0 = curve
        .insert_key(CurveKey::new(Tick(0), 0.0, KeyTangent::default()))
        .unwrap();
    let k1 = curve
        .insert_key(CurveKey::new(Tick(100), 1.0, KeyTangent::default()))
        .unwrap();
    curve.set_key_type(k1, KeyframeType::Extreme).unwrap();
    let tc = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let td = doc
        .add_track(None, TrackKind::Discrete(DiscreteTrack::default()))
        .unwrap();

    // P0-1: Multi-op UpsertPayloadMeta in a single EditDelta must commit (not NoChange).
    let delta_multi_meta = EditDelta::new(
        &doc,
        vec![
            EditOp::UpsertPayloadMeta {
                key: PayloadMetaKey::Track(td, PayloadId(1)),
                meta: PayloadMeta {
                    label: "Off".into(),
                    color_token: 1,
                },
            },
            EditOp::UpsertPayloadMeta {
                key: PayloadMetaKey::Track(td, PayloadId(2)),
                meta: PayloadMeta {
                    label: "On".into(),
                    color_token: 2,
                },
            },
        ],
    );
    let mut history = HistoryStack::default();
    let applied = doc
        .apply_owned(delta_multi_meta)
        .unwrap()
        .into_inner()
        .expect("multi-op payload_meta must commit");
    assert!(applied.receipt.changes.payload_meta_changed);
    history.record(applied, "Multi payload meta").unwrap();
    assert_eq!(doc.payload_meta().len(), 2);

    // P2-H: Track-scoped payload_meta rejects non-Discrete track.
    assert!(
        doc.upsert_payload_meta(
            PayloadMetaKey::Track(tc, PayloadId(1)),
            PayloadMeta {
                label: "Bad".into(),
                color_token: 0,
            },
        )
        .is_err()
    );

    // P2-F: RemoveTrack prunes track-scoped payload_meta and sets payload_meta_changed.
    let del_td = EditDelta::new(&doc, vec![EditOp::RemoveTrack { track: td }]);
    let removed = doc.apply_owned(del_td).unwrap().into_inner().unwrap();
    assert!(removed.receipt.changes.payload_meta_changed);
    assert!(doc.payload_meta().is_empty());
    history.record(removed, "Remove discrete track").unwrap();
    history.undo(&mut doc).unwrap().unwrap();
    assert_eq!(doc.payload_meta().len(), 2);

    // P0-2: SetCurveTrackKeys removing k1 must prune k1 from curve.key_types.
    let k0_data = doc.curve_track(tc).unwrap().key(k0).unwrap();
    let prune_delta = EditDelta::new(
        &doc,
        vec![EditOp::SetCurveTrackKeys {
            track: tc,
            keys: vec![(k0, k0_data)],
        }],
    );
    let pruned = doc.apply_owned(prune_delta).unwrap().into_inner().unwrap();
    history.record(pruned, "Prune k1").unwrap();
    assert_eq!(doc.curve_track(tc).unwrap().key_types(), []);
    #[cfg(feature = "binary")]
    {
        let bytes = crate::binary::encode_doc(&doc).unwrap();
        let decoded = crate::binary::decode_doc(&bytes).unwrap();
        assert_eq!(decoded.curve_track(tc).unwrap().key_types().len(), 0);
    }

    // P1-3: Duplicate KeyId in SetKeyTypes rejected in both sparse and multi-op full paths.
    let dup_sparse = EditDelta::new(
        &doc,
        vec![EditOp::SetKeyTypes {
            track: tc,
            entries: vec![(k0, KeyframeType::Extreme), (k0, KeyframeType::Breakdown)],
        }],
    );
    assert!(doc.apply_owned(dup_sparse).is_err());
    let dup_full = EditDelta::new(
        &doc,
        vec![
            EditOp::UpdateCurveKey {
                track: tc,
                id: k0,
                key: CurveKey::new(Tick(0), 2.0, KeyTangent::default()),
            },
            EditOp::SetKeyTypes {
                track: tc,
                entries: vec![(k0, KeyframeType::Extreme), (k0, KeyframeType::Breakdown)],
            },
        ],
    );
    assert!(doc.apply_owned(dup_full).is_err());

    // P2-I: Combined single-key UpdateCurveKey + SetKeyTypes stays sparse (no full-track clone).
    let combined = EditDelta::new(
        &doc,
        vec![
            EditOp::UpdateCurveKey {
                track: tc,
                id: k0,
                key: CurveKey::new(Tick(0), 3.0, KeyTangent::default()),
            },
            EditOp::SetKeyTypes {
                track: tc,
                entries: vec![(k0, KeyframeType::Jitter)],
            },
        ],
    );
    let combined_applied = doc.apply_owned(combined).unwrap().into_inner().unwrap();
    assert_eq!(
        doc.curve_track(tc).unwrap().key_type(k0),
        KeyframeType::Jitter
    );
    assert_eq!(doc.curve_track(tc).unwrap().key(k0).unwrap().value, 3.0);
    history.record(combined_applied, "Combined edit").unwrap();
    history.undo(&mut doc).unwrap().unwrap();
    assert_eq!(
        doc.curve_track(tc).unwrap().key_type(k0),
        KeyframeType::Keyframe
    );
    assert_eq!(doc.curve_track(tc).unwrap().key(k0).unwrap().value, 0.0);
}

#[test]
fn add_clip_with_warp_curve_does_not_snapshot_or_rollback_warp_revision() {
    let mut doc = TimelineDoc::new(DocId(93));
    let mut warp = CurveTrack::default();
    for i in 0..2_000_i64 {
        warp.insert_key(CurveKey::new(
            Tick(i * 10),
            (i * 10) as f64,
            KeyTangent::default(),
        ))
        .unwrap();
    }
    let warp_track = doc.add_track(None, TrackKind::Curve(warp)).unwrap();
    let clip_track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let warp_rev_before = doc.track(warp_track).unwrap().revision();

    let mut history = HistoryStack::default();
    history.reset_to_document(&doc);

    let mut clip = crate::model::Clip::new(
        TickRange::try_new(Tick(0), Tick(1000)).unwrap(),
        Tick::ZERO,
        crate::FrameRate::FPS_24,
        crate::id::PayloadId(1),
    )
    .unwrap();
    clip.time_warp = crate::model::ClipTimeWarp::Curve(crate::id::ScalarCurveRef(warp_track));
    let applied = doc
        .apply_owned(EditDelta::new(
            &doc,
            vec![EditOp::AddClip {
                track: clip_track,
                clip,
            }],
        ))
        .unwrap()
        .into_inner()
        .unwrap();
    // Adding a clip that only reads the warp curve must not touch the warp track revision
    // or embed the 2k-key warp curve inside the undo record.
    assert_eq!(doc.track(warp_track).unwrap().revision(), warp_rev_before);
    history.record(applied, "Add warped clip").unwrap();
    assert!(
        history.estimated_bytes() < 32 * 1024,
        "undo record unexpectedly cloned read-only warp curve ({} B)",
        history.estimated_bytes()
    );

    // Even when undoing the clip add, the untouched warp track revision must never decrease.
    history.undo(&mut doc).unwrap().unwrap();
    assert!(
        doc.track(warp_track).unwrap().revision() >= warp_rev_before,
        "warp track revision moved backwards on undo"
    );
}
