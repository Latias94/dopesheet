use super::*;
use crate::curve::QuatInterp;
use crate::eval::{
    EvalCursor, EvalInterval, EventHitKind, evaluate_quat_at_view, sample_clips_view,
    sample_events_interval_view,
};
use crate::interaction::{
    CursorHint, EditCapabilities as Caps, GestureKind, HitTarget, MarkerEdge,
};
use crate::model::{
    DiscreteTrack, Marker, MarkerTrack, QuatTrack, TrackFlags, TrackProperties,
    preview::{KeyCollisionPolicy as Policy, LocalEditIntent, PreviewLimits},
};
#[cfg(feature = "nle")]
use crate::nle::RipplePreviewMode;
use crate::transaction::{CommitKind, HistoryStack};
use crate::view::{TimelineViewSnapshot, update_view_snapshot};
use crate::{CoreError, MarkerId};

const LIVE: ReadView = ReadView::ActivePreview;
const BASE: ReadView = ReadView::Committed;
const Q0: [f64; 4] = [0., 0., 0., 1.];
const Q1: [f64; 4] = [0., 1., 0., 0.];

struct Mixed {
    group: TrackId,
    tracks: [TrackId; 3],
    ids: [[KeyId; 2]; 3],
}
fn mixed(doc: &mut TimelineDoc) -> Mixed {
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let (c, ck) = add_curve(doc, Some(group), [key(100, 1.), key(150, 2.)]);
    let mut q = QuatTrack::default();
    let qa = q
        .insert_hermite_key(Tick(100), Q0, [1.; 4], [2.; 4])
        .unwrap();
    let qb = q
        .insert_hermite_key(Tick(180), Q1, [3.; 4], [4.; 4])
        .unwrap();
    q.update_key(qb, Tick(180), Q1, QuatInterp::Slerp).unwrap();
    let q = doc.add_track(Some(group), TrackKind::Quat(q)).unwrap();
    let mut d = DiscreteTrack::default();
    let dk = [100, 200].map(|t| d.insert_key(Tick(t), PayloadId(1)).unwrap());
    let d = doc.add_track(Some(group), TrackKind::Discrete(d)).unwrap();
    Mixed {
        group,
        tracks: [c, q, d],
        ids: [ck, [qa, qb], dk],
    }
}
fn interval(start: i64, delta: i64) -> EvalInterval {
    EvalInterval {
        start: real(start),
        delta: real(delta),
        ..EvalInterval::default()
    }
}
fn lock(doc: &mut TimelineDoc, track: TrackId) {
    doc.set_track_properties(
        track,
        TrackProperties {
            flags: TrackFlags::LOCKED,
            ..TrackProperties::default()
        },
    )
    .unwrap();
}

#[test]
fn summary_drag_projects_into_peer_runtime_and_commits_once() {
    let mut doc = setup(701);
    let Mixed {
        group,
        tracks: [c, q, d],
        ids,
    } = mixed(&mut doc);
    let mut view = session(1);
    view.collapsed_tracks.push(group);
    let mut peer = session(2);
    peer.follow_active_preview = true;
    let mut snap = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &peer, &mut snap).unwrap();
    assert!(matches!(
        view.hit_test(&doc, (100., 40.)),
        HitTarget::SummaryKey { .. }
    ));
    let mut cursor = EvalCursor::new();
    let before = evaluate_quat_at_view(&doc, q, real(120), BASE, Some(&mut cursor)).unwrap();
    view.handle_input(&mut doc, down((100., 40.), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((120., 40.))).unwrap();
    let lease = doc.preview().active_lease().unwrap();
    assert_eq!(doc.preview().active_track_ids().count(), 3);
    assert_eq!(doc.preview().change_scope().unwrap().dirty_tracks.len(), 3);
    assert_eq!(times(&doc, c, LIVE), [Tick(120), Tick(150)]);
    assert_eq!(
        evaluate_quat_at_view(&doc, q, real(120), LIVE, Some(&mut cursor)).unwrap(),
        Q0
    );
    assert_ne!(before, Q0);
    assert_eq!(
        evaluate_quat_at_view(&doc, q, real(120), BASE, Some(&mut cursor)).unwrap(),
        before
    );
    let mut out = Vec::new();
    sample_events_interval_view(
        &doc,
        d,
        interval(110, 10),
        ReadView::Preview(lease),
        Some(&mut cursor),
        &mut out,
    )
    .unwrap();
    assert!(
        matches!(out[0].kind,EventHitKind::Discrete{key_id,tick:Tick(120),..} if key_id==ids[2][0])
    );
    update_view_snapshot(&mut doc, &peer, &mut snap).unwrap();
    assert_eq!(
        snap.dopesheet_keys
            .iter()
            .filter(|k| k.tick == Tick(120))
            .count(),
        3
    );
    assert!(
        snap.summary_keys
            .iter()
            .any(|k| k.tick == Tick(120) && k.key_count == 3)
    );
    let allocation = allocation_counter::measure(|| {
        for x in [121., 122., 120.] {
            view.handle_input(&mut doc, motion((x, 40.))).unwrap();
        }
    });
    assert_eq!(allocation.bytes_total, 0);
    let mut outcome = view.handle_input(&mut doc, up((120., 40.))).unwrap();
    assert!(outcome.commit_proposal().is_some());
    assert!(doc.resolve_quat_track(q, ReadView::Preview(lease)).is_err());
    let mut history = HistoryStack::default();
    view.apply_input_outcome(&mut doc, &mut history, &mut outcome)
        .unwrap()
        .unwrap();
    assert_eq!(history.undo_len(), 1);
    assert_eq!(
        doc.resolve_quat_track(q, BASE).unwrap().times()[0],
        Tick(120)
    );
    assert_eq!(
        doc.resolve_discrete_track(d, BASE).unwrap().times()[0],
        Tick(120)
    );
    history.undo(&mut doc).unwrap().unwrap();
    assert_eq!(
        doc.resolve_quat_track(q, BASE).unwrap().times()[0],
        Tick(100)
    );
    assert_eq!(
        doc.resolve_discrete_track(d, BASE).unwrap().times()[0],
        Tick(100)
    );
    assert_eq!(times(&doc, c, BASE)[0], Tick(100));
}

#[test]
fn sheet_cage_scales_all_types_and_reflects_interval_ownership() {
    let mut doc = setup(702);
    let Mixed { tracks, ids, .. } = mixed(&mut doc);
    let [c, q, d] = tracks;
    let mut view = session(1);
    view.retime_cage_enabled = true;
    for (track, keys) in tracks.into_iter().zip(ids) {
        view.selection.keys.extend(keys.map(|id| (track, id)));
    }
    let mut snap = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut snap).unwrap();
    let cage = snap.retime_cage_px.unwrap();
    assert_eq!((cage.x0, cage.x1), (100., 200.));
    let (top, bottom) = cage.sheet_y_range_px.unwrap();
    assert_eq!(top, snap.visible_rows[1].row_y_px);
    assert_eq!(
        bottom,
        snap.visible_rows[3].row_y_px + snap.visible_rows[3].height_px
    );
    let y = top + 5.;
    view.handle_input(&mut doc, down((200., y), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((250., y))).unwrap();
    assert_eq!(view.active_gesture(), Some(GestureKind::RetimeCage));
    assert_eq!(times(&doc, c, LIVE)[1], Tick(175));
    assert_eq!(
        doc.resolve_quat_track(q, LIVE).unwrap().times()[1],
        Tick(220)
    );
    assert_eq!(
        doc.resolve_discrete_track(d, LIVE).unwrap().times()[1],
        Tick(250)
    );
    view.handle_input(&mut doc, motion((0., y))).unwrap();
    let alloc = allocation_counter::measure(|| {
        for x in [50., 10., 0.] {
            view.handle_input(&mut doc, motion((x, y))).unwrap();
        }
    });
    assert_eq!(alloc.bytes_total, 0);
    let check = |doc: &TimelineDoc| {
        assert_eq!(times(doc, c, LIVE), [Tick(50), Tick(100)]);
        let rot = doc.resolve_quat_track(q, LIVE).unwrap();
        assert_eq!(rot.times(), [Tick(20), Tick(100)]);
        assert_eq!(rot.interps(), [QuatInterp::CubicHermite, QuatInterp::Slerp]);
        assert_eq!(rot.in_tangents(), [[-4.; 4], [-2.; 4]]);
        assert_eq!(rot.out_tangents(), [[-3.; 4], [-1.; 4]]);
        assert_eq!(rot.dense_to_key(), [ids[1][1], ids[1][0]]);
        assert_eq!(
            doc.resolve_discrete_track(d, LIVE).unwrap().times(),
            [Tick(0), Tick(100)]
        );
    };
    check(&doc);
    let mut history = HistoryStack::default();
    view.handle_input_uncontrolled(&mut doc, &mut history, up((0., y)))
        .unwrap();
    check(&doc);
    assert_eq!(history.undo_label(), Some("Retime keys"));
    history.undo(&mut doc).unwrap().unwrap();
    assert_eq!(
        doc.resolve_quat_track(q, BASE).unwrap().out_tangents(),
        [[2.; 4], [4.; 4]]
    );
    assert_eq!(
        doc.resolve_discrete_track(d, BASE).unwrap().times(),
        [Tick(100), Tick(200)]
    );
}

#[test]
fn dragging_each_leaf_uses_shared_selection_and_cancel_restores_it() {
    let mut doc = setup(703);
    let Mixed { tracks, ids, .. } = mixed(&mut doc);
    let mut view = session(1);
    view.selection
        .keys
        .extend(tracks.into_iter().zip(ids.map(|k| k[0])));
    let mut snap = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut snap).unwrap();
    for t in tracks {
        let y = snap
            .dopesheet_keys
            .iter()
            .find(|k| k.track_id == t)
            .unwrap()
            .row_y_px;
        view.handle_input(&mut doc, down((100., y), Modifiers::default()))
            .unwrap();
        view.handle_input(&mut doc, motion((130., y + 12.)))
            .unwrap();
        assert_eq!(doc.preview().active_track_ids().count(), 3);
        assert_eq!(times(&doc, tracks[0], LIVE)[0], Tick(130));
        assert_eq!(
            doc.resolve_quat_track(tracks[1], LIVE).unwrap().times()[0],
            Tick(130)
        );
        assert_eq!(
            doc.resolve_discrete_track(tracks[2], LIVE).unwrap().times()[0],
            Tick(130)
        );
        view.cancel_gesture(&mut doc).unwrap();
        assert_eq!(doc.preview().active_lease(), None);
        assert_eq!(
            doc.resolve_quat_track(tracks[1], LIVE).unwrap().times()[0],
            Tick(100)
        );
    }
}

#[test]
fn rejected_frames_and_collisions_preserve_identity_and_prepare_stamp() {
    for policy in [
        Policy::Reject,
        Policy::KeepExisting,
        Policy::OverwriteExisting,
    ] {
        let mut doc = setup(704);
        let Mixed {
            tracks: [c, q, d],
            ids,
            ..
        } = mixed(&mut doc);
        let lease = doc
            .begin_multi_key_lease(
                SessionId(1),
                &[(c, vec![ids[0][0]])],
                &[(q, vec![ids[1][0]])],
                &[(d, vec![ids[2][0]])],
                policy,
                LocalEditIntent::default(),
            )
            .unwrap();
        let move_to = |doc: &mut TimelineDoc, x| {
            doc.update_multi_key_lease(
                lease,
                |_, k| {
                    Ok(CurveKey {
                        tick: Tick(x),
                        ..k.begin
                    })
                },
                |t, _, _| {
                    Ok(Tick(if t == q && x == 200 && policy != Policy::Reject {
                        180
                    } else {
                        x
                    }))
                },
            )
        };
        move_to(&mut doc, 110).unwrap();
        let prepared = doc.prepare_lease(lease).unwrap().into_inner().unwrap();
        let stamp = doc.preview_seq();
        let result = move_to(&mut doc, 200);
        if policy == Policy::Reject {
            assert_eq!(result, Err(CoreError::CoincidentPreviewKeys));
            assert_eq!(stamp, doc.preview_seq());
            assert_eq!(times(&doc, c, LIVE)[0], Tick(110));
            assert_eq!(
                doc.resolve_quat_track(q, LIVE).unwrap().times()[0],
                Tick(110)
            );
            move_to(&mut doc, 111).unwrap();
        } else {
            result.unwrap();
            let winner = usize::from(policy == Policy::KeepExisting);
            let rot = doc.resolve_quat_track(q, LIVE).unwrap();
            assert_eq!(rot.dense_to_key(), [ids[1][winner]]);
            assert_eq!(rot.dense_index(ids[1][1 - winner]), None);
            assert_eq!(doc.preview().quat(q).unwrap().gesture_keys().len(), 2);
            assert_eq!(
                doc.resolve_discrete_track(d, LIVE).unwrap().dense_to_key(),
                [ids[2][winner]]
            );
            move_to(&mut doc, 130).unwrap();
            assert_eq!(
                doc.resolve_quat_track(q, LIVE).unwrap().dense_to_key(),
                ids[1]
            );
            let alloc = allocation_counter::measure(|| {
                move_to(&mut doc, 200).unwrap();
                move_to(&mut doc, 130).unwrap();
                move_to(&mut doc, 200).unwrap();
            });
            assert_eq!(alloc.bytes_total, 0);
        }
        assert!(doc.publish_prepared(prepared).is_err());
        let delta = doc.commit_lease_delta(lease).unwrap();
        assert_eq!(
            delta.selection.replaced_keys.len(),
            if policy == Policy::Reject { 0 } else { 2 }
        );
        assert!(Caps::KEY_EDIT.allows_delta(&doc, &delta));
        doc.apply_owned(delta).unwrap().into_inner().unwrap();
    }
}

fn markers(doc: &mut TimelineDoc, parent: Option<TrackId>) -> (TrackId, [MarkerId; 3]) {
    let t = doc
        .add_track(parent, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let ids = [(60, 120), (180, 180), (240, 240)].map(|(a, b)| {
        doc.add_marker(t, Marker::new(range(a, b), PayloadId(2), "cue".into()))
            .unwrap()
    });
    (t, ids)
}
#[test]
fn marker_group_reorders_prefix_index_snaps_and_undoes_once() {
    let mut doc = setup(705);
    let (t, [a, b, c]) = markers(&mut doc, None);
    let mut view = session(1);
    view.set_edit_capabilities(&mut doc, Caps::review_markers_only())
        .unwrap();
    view.selection.markers.extend([a, b]);
    view.snap_config.enabled_time = true;
    view.snap_config.snap_markers = true;
    view.snap_config.snap_frame_grid = false;
    let lease = begin(&mut view, &mut doc, (90., 40.));
    assert_eq!(view.active_gesture(), Some(GestureKind::MoveMarkers));
    view.handle_input(&mut doc, motion((268., 40.))).unwrap();
    let alloc = allocation_counter::measure(|| {
        for x in [230., 268.] {
            view.handle_input(&mut doc, motion((x, 40.))).unwrap();
        }
    });
    assert_eq!(alloc.bytes_total, 0);
    assert_eq!(doc.resolve_marker(a, LIVE).unwrap().range, range(240, 300));
    assert_eq!(doc.resolve_marker(b, LIVE).unwrap().range, range(360, 360));
    assert_eq!(
        doc.resolve_marker_track(t, LIVE).unwrap().markers(),
        [a, c, b]
    );
    assert_eq!(
        doc.resolve_marker_track(t, LIVE).unwrap().max_end(),
        [Tick(300), Tick(300), Tick(360)]
    );
    let mut hits = Vec::new();
    sample_events_interval_view(
        &doc,
        t,
        interval(290, 20),
        ReadView::Preview(lease),
        None,
        &mut hits,
    )
    .unwrap();
    assert!(
        matches!(hits[0].kind,EventHitKind::MarkerEnd{marker_id,tick:Tick(300),..} if marker_id==a)
    );
    let mut peer = session(2);
    peer.follow_active_preview = true;
    let mut snap = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &peer, &mut snap).unwrap();
    assert_eq!(snap.markers[0].range, range(240, 300));
    let mut out = view.handle_input(&mut doc, up((268., 40.))).unwrap();
    assert_eq!(out.pending_kind(), Some(CommitKind::Moved));
    assert!(out.commit_proposal().is_some());
    let mut history = HistoryStack::default();
    view.apply_input_outcome(&mut doc, &mut history, &mut out)
        .unwrap()
        .unwrap();
    assert_eq!(history.undo_len(), 1);
    assert_eq!(history.undo_label(), Some("Move markers"));
    assert_eq!(doc.marker(a).unwrap().range, range(240, 300));
    history.undo(&mut doc).unwrap().unwrap();
    assert_eq!(doc.marker(a).unwrap().range, range(60, 120));
    assert_eq!(doc.marker(b).unwrap().range, range(180, 180));
}

#[test]
fn both_range_edges_clamp_cancel_snap_and_commit_without_moving_other_markers() {
    for (edge, x, cross, clamped, target, expected) in [
        (
            MarkerEdge::Start,
            60.,
            150.,
            range(120, 120),
            75.,
            range(75, 120),
        ),
        (
            MarkerEdge::End,
            120.,
            30.,
            range(60, 60),
            179.,
            range(60, 180),
        ),
    ] {
        let mut doc = setup(706);
        let (t, [a, b, _]) = markers(&mut doc, None);
        let mut view = session(1);
        view.selection.markers.extend([a, b]);
        view.snap_config.enabled_time = true;
        view.snap_config.snap_markers = true;
        view.snap_config.snap_frame_grid = false;
        assert_eq!(
            view.hit_test(&doc, (x, 40.)),
            HitTarget::MarkerEdge {
                track: t,
                marker: a,
                edge
            }
        );
        assert_eq!(
            view.handle_input(&mut doc, motion((x, 40.)))
                .unwrap()
                .cursor,
            CursorHint::ResizeEw
        );
        begin(&mut view, &mut doc, (x, 40.));
        assert_eq!(view.active_gesture(), Some(GestureKind::TrimMarker));
        view.handle_input(&mut doc, motion((cross, 40.))).unwrap();
        assert_eq!(doc.resolve_marker(a, LIVE).unwrap().range, clamped);
        assert!(!doc.resolve_marker_track(t, LIVE).unwrap().has_ranges());
        view.cancel_gesture(&mut doc).unwrap();
        assert_eq!(doc.resolve_marker(a, LIVE).unwrap().range, range(60, 120));
        begin(&mut view, &mut doc, (x, 40.));
        let mut history = HistoryStack::default();
        let out = view
            .handle_input_uncontrolled(&mut doc, &mut history, up((target, 40.)))
            .unwrap();
        assert_eq!(out.committed.unwrap().kind, CommitKind::Trimmed);
        assert_eq!(history.undo_label(), Some("Trim marker"));
        assert_eq!(doc.marker(a).unwrap().range, expected);
        assert_eq!(doc.marker(b).unwrap().range, range(180, 180));
        history.undo(&mut doc).unwrap().unwrap();
        assert_eq!(doc.marker(a).unwrap().range, range(60, 120));
    }
}

#[test]
fn marker_body_cancel_and_selection_only_modes_respect_ancestor_locks() {
    let mut doc = setup(707);
    let (track, [a, b, _]) = markers(&mut doc, None);
    let mut view = session(1);
    for cap in [Caps::read_only(), Caps::SELECTION | Caps::KEY_EDIT] {
        view.set_edit_capabilities(&mut doc, cap).unwrap();
        for x in [60., 90., 120.] {
            view.handle_input(&mut doc, down((x, 40.), Modifiers::default()))
                .unwrap();
            assert_eq!(view.selection.markers, [a]);
            assert!(view.active_gesture().is_none());
            assert!(doc.preview().active_lease().is_none());
        }
    }
    view.set_edit_capabilities(&mut doc, Caps::review_markers_only())
        .unwrap();
    begin(&mut view, &mut doc, (90., 40.));
    view.handle_input(&mut doc, motion((135., 40.))).unwrap();
    assert_eq!(doc.resolve_marker(a, LIVE).unwrap().range, range(105, 165));
    assert_eq!(doc.resolve_marker(b, LIVE).unwrap().range, range(180, 180));
    view.set_edit_capabilities(&mut doc, Caps::read_only())
        .unwrap();
    assert!(doc.preview().active_lease().is_none());
    assert_eq!(doc.resolve_marker(a, LIVE).unwrap().range, range(60, 120));
    let parent = doc.add_track(None, TrackKind::Group).unwrap();
    doc.reparent_track(track, Some(parent)).unwrap();
    lock(&mut doc, parent);
    assert!(
        doc.begin_marker_lease(SessionId(1), &[(track, vec![a])])
            .is_err()
    );
    view.set_edit_capabilities(&mut doc, Caps::full()).unwrap();
    let mut snap = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut snap).unwrap();
    let y = snap.visible_rows[1].row_y_px + snap.visible_rows[1].height_px * 0.5;
    for x in [60., 90.] {
        view.handle_input(&mut doc, down((x, y), Modifiers::default()))
            .unwrap();
        assert!(view.active_gesture().is_none());
    }
}

#[test]
fn invalid_targets_budgets_and_failed_callbacks_do_not_publish() {
    let mut doc = setup(708);
    let Mixed {
        group,
        tracks: [scalar, rotation, discrete],
        ids,
    } = mixed(&mut doc);
    let (t, [a, b, _]) = markers(&mut doc, None);
    #[cfg(feature = "nle")]
    let clips = clip_track(&mut doc);
    let seq = doc.preview_seq();
    doc.set_preview_limits(PreviewLimits {
        max_mirror_bytes: 1,
        ..PreviewLimits::default()
    })
    .unwrap();
    let keys = |doc: &mut TimelineDoc| {
        doc.begin_multi_key_lease(
            SessionId(1),
            &[(scalar, vec![ids[0][0]])],
            &[(rotation, vec![ids[1][0]])],
            &[(discrete, vec![ids[2][0]])],
            Policy::Reject,
            LocalEditIntent::default(),
        )
    };
    assert!(matches!(
        keys(&mut doc),
        Err(CoreError::CapacityExceeded { .. })
    ));
    assert!(matches!(
        doc.begin_marker_lease(SessionId(1), &[(t, vec![a])]),
        Err(CoreError::CapacityExceeded { .. })
    ));
    #[cfg(feature = "nle")]
    assert!(matches!(
        doc.begin_clip_preview_lease(SessionId(1), &[clips]),
        Err(CoreError::CapacityExceeded { .. })
    ));
    assert_eq!(doc.preview_seq(), seq);
    doc.set_preview_limits(PreviewLimits::default()).unwrap();
    lock(&mut doc, group);
    assert!(keys(&mut doc).is_err());
    let lease = doc
        .begin_marker_lease(SessionId(1), &[(t, vec![a, b])])
        .unwrap();
    let seq = doc.preview_seq();
    assert!(
        doc.update_marker_lease(lease, |_, id, _| if id == b {
            Err(CoreError::ArithmeticOverflow)
        } else {
            Ok(range(0, 1))
        })
        .is_err()
    );
    assert_eq!(seq, doc.preview_seq());
    assert_eq!(doc.resolve_marker(a, LIVE).unwrap().range, range(60, 120));
    doc.cancel_lease(lease).unwrap();
    assert!(doc.update_marker_lease(lease, |_, _, r| Ok(r)).is_err());
}

#[cfg(feature = "nle")]
#[test]
fn live_reflow_is_shared_and_blur_cancel_commit_or_external_publication_end_it() {
    let mut doc = setup(709);
    let t = clip_track(&mut doc);
    let id = clip(&mut doc, t, 100, 150);
    let mut view = session(1);
    view.ripple_options.preview = RipplePreviewMode::LiveReflow;
    let mut samples = Vec::with_capacity(2);
    let mut peer = session(2);
    peer.follow_active_preview = true;
    let mut snap = TimelineViewSnapshot::default();
    let mut history = HistoryStack::default();
    for end in 0..4 {
        let lease = begin(&mut view, &mut doc, (125., 40.));
        view.handle_input(&mut doc, motion((175., 40.))).unwrap();
        let alloc = allocation_counter::measure(|| {
            for x in [180., 175.] {
                view.handle_input(&mut doc, motion((x, 40.))).unwrap();
                sample_clips_view(&doc, t, real(175), LIVE, &mut samples).unwrap();
            }
        });
        assert_eq!(alloc.bytes_total, 0);
        assert_eq!(samples[0].clip_id, id);
        assert_eq!(samples[0].source_time, real(1025));
        sample_clips_view(&doc, t, real(175), BASE, &mut samples).unwrap();
        assert_eq!(samples.len(), 0);
        update_view_snapshot(&mut doc, &peer, &mut snap).unwrap();
        assert_eq!(snap.clips[0].range, range(150, 200));
        match end {
            0 => {
                view.cancel_gesture(&mut doc).unwrap();
            }
            1 => {
                view.handle_input(&mut doc, TimelineInput::WindowBlur)
                    .unwrap();
            }
            2 => {
                doc.add_track(None, TrackKind::Group).unwrap();
                view.sync_document(&mut doc).unwrap();
            }
            _ => {
                view.handle_input_uncontrolled(&mut doc, &mut history, up((175., 40.)))
                    .unwrap();
            }
        }
        assert!(doc.preview().active_lease().is_none());
        assert!(
            sample_clips_view(&doc, t, real(175), ReadView::Preview(lease), &mut samples).is_err()
        );
        assert_eq!(
            doc.clip(id).unwrap().start,
            Tick(if end == 3 { 150 } else { 100 })
        );
    }
    history.undo(&mut doc).unwrap().unwrap();
    assert_eq!(doc.clip(id).unwrap().start, Tick(100));
}

#[cfg(feature = "nle")]
#[test]
fn reflow_ripple_shares_split_clip_and_marker_events_with_other_readers() {
    use crate::nle::{MarkerRipplePolicy, SpanningClipPolicy};
    let mut doc = setup(710);
    let t = clip_track(&mut doc);
    let other = clip_track(&mut doc);
    clip(&mut doc, t, 100, 150);
    clip(&mut doc, other, 80, 120);
    let (m, [_, b, _]) = markers(&mut doc, None);
    let mut view = session(1);
    view.ripple_tracks.push(other);
    view.ripple_options.preview = RipplePreviewMode::LiveReflow;
    view.ripple_options.markers = MarkerRipplePolicy::RippleAll;
    view.ripple_options.spanning = SpanningClipPolicy::AutoSplit;
    view.handle_input(
        &mut doc,
        down(
            (125., 40.),
            Modifiers {
                alt: true,
                ..Modifiers::default()
            },
        ),
    )
    .unwrap();
    view.handle_input(&mut doc, motion((145., 40.))).unwrap();
    let mut samples = Vec::new();
    sample_clips_view(&doc, other, real(110), LIVE, &mut samples).unwrap();
    assert_eq!(samples.len(), 0);
    sample_clips_view(&doc, other, real(125), LIVE, &mut samples).unwrap();
    assert_eq!(samples[0].source_time, real(1025));
    let mut hits = Vec::new();
    sample_events_interval_view(&doc, m, interval(190, 15), LIVE, None, &mut hits).unwrap();
    assert!(
        matches!(hits[0].kind,EventHitKind::MarkerStart{marker_id,tick:Tick(200),..} if marker_id==b)
    );
    view.cancel_gesture(&mut doc).unwrap();
    assert_eq!(doc.resolve_marker(b, LIVE).unwrap().range, range(180, 180));
}

#[cfg(feature = "nle")]
#[test]
fn reflow_crossfade_and_trim_source_match_the_committed_plan() {
    use crate::model::ClipPlacementPolicy;
    for edit in [
        crate::NleEditOptions::preserve_phase(),
        crate::NleEditOptions::refit_legacy(),
    ] {
        let mut doc = setup(711);
        let track = doc
            .add_track(
                None,
                TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
            )
            .unwrap();
        clip(&mut doc, track, 40, 150);
        let right = clip(&mut doc, track, 120, 240);
        let mut view = session(1);
        view.ripple_options.preview = RipplePreviewMode::LiveReflow;
        view.profile.nle_options = edit;
        begin(&mut view, &mut doc, (120., 40.));
        view.handle_input(&mut doc, motion((130., 40.))).unwrap();
        let mut live = Vec::new();
        sample_clips_view(&doc, track, real(135), LIVE, &mut live).unwrap();
        assert_eq!(live.len(), 2);
        assert_eq!(live[1].clip_id, right);
        assert_eq!(live[1].source_time, real(1015));
        let mut history = HistoryStack::default();
        view.handle_input_uncontrolled(&mut doc, &mut history, up((130., 40.)))
            .unwrap();
        let mut committed = Vec::new();
        sample_clips_view(&doc, track, real(135), BASE, &mut committed).unwrap();
        assert_eq!(committed, live);
    }
}

#[test]
fn timed_only_summary_and_cage_respect_key_capability_and_locks() {
    let mut doc = setup(712);
    let Mixed {
        group,
        tracks: [scalar, rotation, events],
        ids,
    } = mixed(&mut doc);
    lock(&mut doc, scalar);
    let mut view = session(1);
    view.collapsed_tracks.push(group);
    view.set_edit_capabilities(&mut doc, Caps::review_markers_only())
        .unwrap();
    view.handle_input(&mut doc, down((100., 40.), Modifiers::default()))
        .unwrap();
    assert_eq!(view.selection.keys.len(), 2);
    assert!(view.active_gesture().is_none());
    view.set_edit_capabilities(&mut doc, Caps::SELECTION | Caps::KEY_EDIT)
        .unwrap();
    view.handle_input(&mut doc, down((100., 40.), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((125., 40.))).unwrap();
    assert_eq!(doc.preview().active_track_ids().count(), 2);
    assert_eq!(times(&doc, scalar, LIVE)[0], Tick(100));
    assert_eq!(
        doc.resolve_quat_track(rotation, LIVE).unwrap().times()[0],
        Tick(125)
    );
    assert_eq!(
        doc.resolve_discrete_track(events, LIVE).unwrap().times()[0],
        Tick(125)
    );
    view.cancel_gesture(&mut doc).unwrap();
    view.collapsed_tracks.clear();
    view.retime_cage_enabled = true;
    view.selection.keys.push((events, ids[2][1]));
    view.sync_document(&mut doc).unwrap();
    let bounds = view.overlay_input().retime_cage.unwrap();
    assert_eq!((bounds.min_tick, bounds.max_tick), (Tick(100), Tick(200)));
    assert_eq!(bounds.min_val, None);
}

#[cfg(feature = "nle")]
#[test]
fn ripple_split_inside_overlap_preserves_the_shifted_phase() {
    let mut doc = setup(1010);
    let driver = clip_track(&mut doc);
    clip(&mut doc, driver, 100, 150);
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(
                crate::model::ClipPlacementPolicy::AllowCrossfadeOverlap,
            )),
        )
        .unwrap();
    clip(&mut doc, track, 30, 140);
    clip(&mut doc, track, 80, 180);
    let mut view = session(1);
    view.ripple_tracks.push(track);
    view.ripple_options.preview = RipplePreviewMode::LiveReflow;
    view.ripple_options.spanning = crate::nle::SpanningClipPolicy::AutoSplit;
    view.handle_input(
        &mut doc,
        down(
            (125., 40.),
            Modifiers {
                alt: true,
                ..Default::default()
            },
        ),
    )
    .unwrap();
    view.handle_input(&mut doc, motion((145., 40.))).unwrap();
    let mut live = Vec::new();
    sample_clips_view(&doc, track, real(130), LIVE, &mut live).unwrap();
    assert_eq!(live.len(), 2);
    assert!(live.iter().all(|sample| doc.clip(sample.clip_id).is_none()));
    // A peer can see the two split children but cannot select them before publication.
    let mut peer = session(2);
    peer.follow_active_preview = true;
    peer.handle_input(&mut doc, down((110., 56.), Modifiers::default()))
        .unwrap();
    peer.handle_input(&mut doc, motion((135., 70.))).unwrap();
    assert_eq!(peer.active_gesture(), Some(GestureKind::Marquee));
    assert_eq!(peer.selection.clips, [] as [ClipId; 0]);
    peer.cancel_gesture(&mut doc).unwrap();
    let mut history = HistoryStack::default();
    view.handle_input_uncontrolled(&mut doc, &mut history, up((145., 40.)))
        .unwrap();
    let mut published = Vec::new();
    sample_clips_view(&doc, track, real(130), BASE, &mut published).unwrap();
    assert_eq!(live, published);
    assert_eq!(history.undo_len(), 1);
}

#[test]
fn clip_samples_use_the_same_warp_view_as_projection() {
    let mut doc = setup(1011);
    let (warp, [_, mid, _]) = add_curve(&mut doc, None, [key(0, 0.), key(40, 40.), key(80, 80.)]);
    let track = clip_track(&mut doc);
    let mut media = Clip::new(range(0, 80), Tick(1000), FrameRate::FPS_24, PayloadId(1)).unwrap();
    media.time_warp = crate::model::ClipTimeWarp::Curve(crate::ScalarCurveRef(warp));
    doc.add_clip(track, media).unwrap();
    let lease = doc
        .begin_local_lease(
            SessionId(1),
            &[(warp, vec![mid])],
            LocalEditIntent::default(),
        )
        .unwrap();
    doc.update_local_lease(lease, |_, k| {
        Ok(CurveKey {
            value: 60.,
            ..k.begin
        })
    })
    .unwrap();
    let mut out = Vec::with_capacity(2);
    for (view, expected) in [(LIVE, 1060), (ReadView::Preview(lease), 1060), (BASE, 1040)] {
        sample_clips_view(&doc, track, real(40), view, &mut out).unwrap();
        assert_eq!(out[0].source_time, real(expected));
    }
}

#[cfg(feature = "nle")]
#[test]
fn insufficient_crossfade_handles_keep_previous_frame() {
    let mut doc = setup(1012);
    let t = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(
                crate::model::ClipPlacementPolicy::AllowCrossfadeOverlap,
            )),
        )
        .unwrap();
    let mut left = Clip::new(range(20, 80), Tick(1000), FrameRate::FPS_24, PayloadId(1)).unwrap();
    left.available_range = Some(range(1000, 1065));
    doc.add_clip(t, left).unwrap();
    let id = clip(&mut doc, t, 90, 150);
    let mut right = doc.clip(id).unwrap().clone();
    let lease = doc.begin_clip_preview_lease(SessionId(1), &[t]).unwrap();
    right.start = Tick(78);
    doc.update_clip_preview_lease(lease, &[(t, right.clone())], &[])
        .unwrap();
    let stamp = doc.active_preview_stamp();
    right.start = Tick(70);
    assert!(
        doc.update_clip_preview_lease(lease, &[(t, right)], &[])
            .is_err()
    );
    assert_eq!(doc.active_preview_stamp(), stamp);
    assert_eq!(doc.resolve_clip(id, LIVE).unwrap().start, Tick(78));
}

#[test]
fn timed_collision_keeps_both_gesture_handles_and_one_runtime_sample() {
    let mut doc = setup(1013);
    let Mixed {
        tracks: [_, q, d],
        ids,
        ..
    } = mixed(&mut doc);
    let lease = doc
        .begin_multi_key_lease(
            SessionId(1),
            &[],
            &[(q, vec![ids[1][0]])],
            &[(d, vec![ids[2][0]])],
            Policy::KeepExisting,
            LocalEditIntent::default(),
        )
        .unwrap();
    doc.update_multi_key_lease(
        lease,
        |_, k| Ok(k.begin),
        |t, _, _| Ok(Tick(if t == q { 180 } else { 200 })),
    )
    .unwrap();
    let mut peer = session(2);
    peer.follow_active_preview = true;
    let mut snap = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &peer, &mut snap).unwrap();
    for (track, pair, tick) in [(q, ids[1], Tick(180)), (d, ids[2], Tick(200))] {
        let keys: Vec<_> = snap
            .dopesheet_keys
            .iter()
            .filter(|k| k.track_id == track)
            .collect();
        assert_eq!(keys.iter().map(|k| k.key_id).collect::<Vec<_>>(), pair);
        assert!(keys.iter().all(|k| k.tick == tick));
        assert!(
            matches!(peer.hit_test(&doc,(keys[0].x_px,keys[0].row_y_px)), HitTarget::Key{keys,..} if keys.companion_count==1)
        );
        assert!(
            snap.summary_keys
                .iter()
                .any(|k| k.tick == tick && k.key_count >= 2)
        );
    }
    assert_eq!(
        doc.resolve_quat_track(q, LIVE).unwrap().dense_to_key(),
        [ids[1][1]]
    );
    assert_eq!(
        doc.resolve_discrete_track(d, LIVE).unwrap().dense_to_key(),
        [ids[2][1]]
    );
}

#[test]
fn sparse_timed_prepare_at_100k_keys_stays_below_budget() {
    let mut doc = setup(1014);
    let mut q = QuatTrack::default();
    let mut d = DiscreteTrack::default();
    for i in 0..100_000 {
        q.insert_key(Tick(i * 2), Q0, QuatInterp::Slerp).unwrap();
        d.insert_key(Tick(i * 2), PayloadId(1)).unwrap();
    }
    let qid = q.dense_to_key()[50_000];
    let did = d.dense_to_key()[50_000];
    let qt = doc.add_track(None, TrackKind::Quat(q)).unwrap();
    let dt = doc.add_track(None, TrackKind::Discrete(d)).unwrap();
    for rotation in [true, false] {
        let quats = [(qt, vec![qid])];
        let discrete = [(dt, vec![did])];
        let lease = doc
            .begin_multi_key_lease(
                SessionId(1),
                &[],
                &quats[..usize::from(rotation)],
                &discrete[..usize::from(!rotation)],
                Policy::Reject,
                LocalEditIntent::default(),
            )
            .unwrap();
        doc.update_multi_key_lease(lease, |_, k| Ok(k.begin), |_, _, _| Ok(Tick(100_001)))
            .unwrap();
        let measured = allocation_counter::measure(|| {
            let prepared = doc.prepare_lease(lease).unwrap().into_inner().unwrap();
            assert!(matches!(
                prepared.delta().forward_ops.as_slice(),
                [crate::transaction::EditOp::UpdateQuatHermiteKey { .. }
                    | crate::transaction::EditOp::UpdateDiscreteKey { .. }]
            ));
        });
        assert!(measured.bytes_total < 64 * 1024, "{measured:?}");
        doc.cancel_lease(lease).unwrap();
    }
}

#[test]
fn hermite_retime_preserves_normalized_rotation_in_live_and_publish() {
    for factor in [2., -2.] {
        let mut doc = setup(1015);
        let Mixed {
            tracks: [_, q, _],
            ids,
            ..
        } = mixed(&mut doc);
        let original = evaluate_quat_at_view(&doc, q, real(120), BASE, None).unwrap();
        let lease = doc
            .begin_multi_key_lease(
                SessionId(1),
                &[],
                &[(q, ids[1].to_vec())],
                &[],
                Policy::Reject,
                LocalEditIntent::default(),
            )
            .unwrap();
        doc.scale_multi_key_lease(lease, Tick(100), factor).unwrap();
        let at = real(if factor > 0. { 140 } else { 60 });
        let live = evaluate_quat_at_view(&doc, q, at, LIVE, None).unwrap();
        for (a, b) in original.into_iter().zip(live) {
            assert!((a - b).abs() < 1e-12);
        }
        let stamp = doc.active_preview_stamp();
        assert!(matches!(
            doc.scale_multi_key_lease(lease, Tick(100), f64::from_bits(1)),
            Err(CoreError::NonFiniteOrOutOfDomain(_))
        ));
        assert_eq!(
            doc.scale_multi_key_lease(lease, Tick(100), 0.),
            Err(CoreError::CoincidentPreviewKeys)
        );
        assert_eq!(doc.active_preview_stamp(), stamp);
        assert_eq!(
            evaluate_quat_at_view(&doc, q, at, LIVE, None).unwrap(),
            live
        );
        let prepared = doc.prepare_lease(lease).unwrap().into_inner().unwrap();
        doc.publish_prepared(prepared).unwrap();
        assert_eq!(
            evaluate_quat_at_view(&doc, q, at, BASE, None).unwrap(),
            live
        );
    }
}

#[test]
fn split_graph_cage_retimes_the_discrete_endpoint_it_displays() {
    let mut doc = setup(1016);
    let Mixed {
        tracks: [c, _, d],
        ids,
        ..
    } = mixed(&mut doc);
    let mut view = session(1);
    view.viewport.mode = crate::view::ViewMode::Split {
        split_ratio: 0.5,
        y_mode: crate::view::YAxisMode::Raw,
    };
    view.retime_cage_enabled = true;
    view.selection
        .keys
        .extend([(c, ids[0][0]), (c, ids[0][1]), (d, ids[2][1])]);
    let mut snap = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut snap).unwrap();
    let cage = snap.retime_cage_px.unwrap();
    let (top, bottom) = cage.y_range_px.unwrap();
    let y = top.midpoint(bottom);
    view.handle_input(&mut doc, down((cage.x1, y), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((250., y))).unwrap();
    assert_eq!(view.active_gesture(), Some(GestureKind::RetimeCage));
    assert_eq!(
        doc.resolve_discrete_track(d, LIVE).unwrap().times()[1],
        Tick(250)
    );
    assert_eq!(times(&doc, c, LIVE)[1], Tick(175));
}
