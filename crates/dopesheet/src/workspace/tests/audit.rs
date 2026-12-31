use super::*;
use crate::{
    CaptureEffect, CommitKind, KeyFieldEdit, LinkGroupId, PaneLinkPolicy, RangeBarConfig,
    TimeBounds, curve::TangentMode, interaction::SnapTieBreak,
};

#[test]
fn rejected_paste_cannot_publish_replacement() {
    let (mut host, [a, ..], track, [_, second, ..]) = host_fixture();
    let shortcut = |key| TimelineInput::KeyDown {
        key,
        modifiers: Modifiers {
            ctrl: true,
            ..Default::default()
        },
    };
    host.editor(a).unwrap().seek(Tick(250).into());
    host.dispatch_input(a, shortcut(TimelineKey::KeyC)).unwrap();
    let mut old = host.handle_input(a, shortcut(TimelineKey::KeyV)).unwrap();
    host.reject_pending().unwrap();
    select_all_panes(&mut host, track, second);
    host.dispatch_input(a, shortcut(TimelineKey::KeyC)).unwrap();
    let mut new = host.handle_input(a, shortcut(TimelineKey::KeyV)).unwrap();
    let stamp = host.stamp();
    assert!(new.proposal_id > old.proposal_id);
    assert!(host.apply_input_outcome(a, &mut old).is_err());
    assert_eq!(host.stamp(), stamp);
    host.apply_input_outcome(a, &mut new).unwrap().unwrap();
    assert_eq!(
        host.doc().curve_track(track).unwrap().values().last(),
        Some(&1.)
    );
}

#[test]
fn unchanged_release_keeps_rightward_snap() {
    let (mut doc, track, _) = fixture();
    let mut targets = CurveTrack::default();
    for tick in [150, 160] {
        targets
            .insert_key(CurveKey::new(Tick(tick), 0., KeyTangent::default()))
            .unwrap();
    }
    doc.add_track(None, TrackKind::Curve(targets)).unwrap();
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let mut profile = InteractionProfile {
        drag_threshold_px: 0.,
        ..Default::default()
    };
    profile.snap_policy.tie_break = SnapTieBreak::DragDirection;
    let a = host.create_pane_with_profile(viewport(), profile).unwrap();
    host.pane_mut(a)
        .unwrap()
        .session_mut()
        .snap_config
        .snap_frame_grid = false;
    host.dispatch_input(a, down(120.)).unwrap();
    host.dispatch_input(a, motion(155.)).unwrap();
    assert_eq!(
        host.doc()
            .resolve_curve_track(track, ReadView::ActivePreview)
            .unwrap()
            .samples()
            .times()
            .last(),
        Some(&Tick(160))
    );
    host.dispatch_input(a, up(155.)).unwrap();
    assert_eq!(
        host.doc().curve_track(track).unwrap().times().last(),
        Some(&Tick(160))
    );
}

#[test]
fn clock_members_count_commands_only() {
    let (mut host, [shared, peer, leader], ..) = host_fixture();
    let follower = host.create_pane(viewport()).unwrap();
    for id in [leader, follower] {
        host.set_clock_binding(id, ClockBinding::Group(ClockGroupId(1)))
            .unwrap();
    }
    let ids = [shared, peer, leader, follower];
    let base = ids.map(|id| host.playhead_seek_revision(id).unwrap());
    for n in 1..=2 {
        for id in [shared, leader] {
            host.editor(id).unwrap().seek(Tick(5).into());
        }
        assert_eq!(
            ids.map(|id| host.playhead_seek_revision(id).unwrap()),
            base.map(|x| x + n)
        );
    }
    for speed in [1., -1.] {
        for id in [shared, leader] {
            let mut editor = host.editor(id).unwrap();
            editor.set_loop_range(Some(TickRange::try_new(Tick(0), Tick(10)).unwrap()));
            editor.play();
            let mut p = editor.playback();
            p.set_speed(speed);
            editor.set_playback(p);
        }
        for ticks in [0., 2., 17.] {
            host.step_playback_into(ticks / FLICKS_PER_SECOND as f64, &mut Vec::new())
                .unwrap();
            assert_eq!(
                ids.map(|id| host.playhead_seek_revision(id).unwrap()),
                base.map(|x| x + 2)
            );
            for [x, y] in [[shared, peer], [leader, follower]] {
                assert_eq!(host.transport_revisions(x), host.transport_revisions(y));
            }
        }
    }
    for _ in 0..2 {
        let mut snapshot = host.playback();
        snapshot.seek(Tick(5).into());
        host.set_playback(snapshot);
        let mut editor = host.editor(leader).unwrap();
        let mut snapshot = editor.playback();
        snapshot.seek(Tick(5).into());
        editor.set_playback(snapshot);
    }
    assert_eq!(
        ids.map(|id| host.playhead_seek_revision(id).unwrap()),
        base.map(|x| x + 4)
    );
    host.playback.reset_for_reload();
    host.pane_mut(leader)
        .unwrap()
        .session_mut()
        .playback_mut()
        .reset_for_reload();
    host.sync_links(leader).unwrap();
    host.step_playback(0.).unwrap();
    for id in ids {
        let rev = host.transport_revisions(id).unwrap();
        assert_eq!(rev.reset, 1);
        assert_eq!(rev.seek, 4);
    }
}

#[test]
fn linked_seek_reaches_authoritative_clocks() {
    let (mut host, [source, shared, group], ..) = host_fixture();
    host.set_clock_binding(source, ClockBinding::Independent)
        .unwrap();
    let [peer, follower] = core::array::from_fn(|_| host.create_pane(viewport()).unwrap());
    for id in [group, follower] {
        host.set_clock_binding(id, ClockBinding::Group(ClockGroupId(1)))
            .unwrap();
    }
    for id in [source, shared, group] {
        host.set_pane_link(
            id,
            Some(LinkGroupId::from_raw(1, 1)),
            PaneLinkPolicy::PLAYHEAD,
        )
        .unwrap();
    }
    host.editor(source).unwrap().seek(Tick(100).into());
    host.update_snapshot(shared).unwrap();
    host.step_playback(1.).unwrap();
    for id in [source, shared, group, peer, follower] {
        assert_eq!(
            host.pane(id).unwrap().session().playback().playhead(),
            Tick(100).into()
        );
        assert_eq!(host.playhead_seek_revision(id).unwrap(), 1);
    }
}

#[test]
fn invalid_pending_delta_remains_inspectable() {
    let (mut host, _, track, _) = host_fixture();
    host.set_commit_policy(CommitPolicy::External);
    let delta = EditDelta::new(
        host.doc(),
        vec![EditOp::SetCurveDefaultValue {
            track,
            value: f64::NAN,
        }],
    );
    host.apply_edit(&delta, "Invalid").unwrap();
    assert!(host.accept_pending().is_err());
    assert_eq!(host.pending_transaction().unwrap().label(), "Invalid");
    host.reject_pending().unwrap();
}

#[test]
fn failed_tangent_permission_releases_capture_once() {
    let mut doc = TimelineDoc::new(DocId(404));
    let mut curve = CurveTrack::default();
    for tick in [90, 120] {
        curve
            .insert_key(CurveKey::new(
                Tick(tick),
                0.,
                KeyTangent {
                    out_dt: 4.,
                    ..Default::default()
                },
            ))
            .unwrap();
    }
    doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let a = host.create_pane(viewport()).unwrap();
    host.execute_command(a, TimelineCommand::SelectAll).unwrap();
    host.execute_command(a, TimelineCommand::ToggleRetimeCage)
        .unwrap();
    host.set_edit_capabilities(a, EditCapabilities::KEY_EDIT | EditCapabilities::SELECTION)
        .unwrap();
    host.dispatch_input(a, down(120.)).unwrap();
    host.dispatch_input(a, motion(150.)).unwrap();
    assert!(host.handle_input(a, up(150.)).is_err());
    assert_eq!(
        host.take_pending_capture_release(a),
        CaptureEffect::Release(PointerButton::Primary)
    );
    assert_eq!(
        host.take_pending_capture_release(a),
        CaptureEffect::NoChange
    );
    assert!(host.doc().active_preview_stamp().is_none());
}

#[test]
fn conflicting_release_drops_only_unproposed_lease() {
    let (mut host, [a, ..], track, [key, ..]) = host_fixture();
    host.set_commit_policy(CommitPolicy::External);
    host.apply_key_field_edit(a, track, key, crate::KeyFieldEdit::Value(4.), None)
        .unwrap();
    host.dispatch_input(a, down(90.)).unwrap();
    assert!(host.handle_input(a, up(95.)).is_err());
    assert!(host.doc().active_preview_stamp().is_none());
    assert!(host.pending_transaction().is_some());
    host.accept_pending().unwrap().unwrap();
    host.dispatch_input(a, down(90.)).unwrap();
    host.dispatch_input(a, up(95.)).unwrap();
    let stamp = host.doc().active_preview_stamp().unwrap();
    assert!(host.handle_input(a, up(96.)).is_err());
    assert_eq!(host.doc().active_preview_stamp(), Some(stamp));
}

#[test]
fn breakdown_requires_tangent_permission_and_cleans_failed_commit() {
    let (mut host, [a, ..], track, _) = host_fixture();
    host.set_edit_capabilities(a, EditCapabilities::KEY_EDIT)
        .unwrap();
    assert!(
        host.begin_breakdown_scrub(a, &[track], Tick(100), Some(TangentMode::Free))
            .is_err()
    );
    assert!(host.doc().active_preview_stamp().is_none());
    host.begin_breakdown_scrub(a, &[track], Tick(100), None)
        .unwrap();
    host.update_breakdown_scrub(a, 0.25).unwrap();
    assert!(host.commit_active_gesture(a).is_err());
    assert!(host.doc().active_preview_stamp().is_none());
}

#[test]
fn out_of_order_undo_can_retry_after_newer_inverse() {
    let (doc, track, _) = fixture();
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.set_history_policy(HistoryPolicy::External);
    let [old, new] = [2., 3.].map(|value| {
        let delta = EditDelta::new(
            ws.doc(),
            vec![EditOp::SetCurveDefaultValue { track, value }],
        );
        ws.apply_external_delta(&delta, CommitKind::Edited, "Default")
            .unwrap()
            .unwrap()
            .undo
            .unwrap()
    });
    assert!(ws.check_replay_undo(&old).is_err());
    let stamp = ws.stamp();
    let (_, old) = old.try_replay(ws.doc_mut()).unwrap_err();
    let (_, old) = ws.try_replay_undo(old).unwrap_err();
    assert_eq!(ws.stamp(), stamp);
    ws.try_replay_undo(new).unwrap();
    ws.check_replay_undo(&old).unwrap();
    ws.try_replay_undo(old).unwrap();
}

#[test]
fn fractional_time_drag_stays_inside_domain() {
    let (mut host, [a, ..], ..) = host_fixture();
    let domain = TimeBounds::new(Tick(0).into(), Tick(100).into());
    let config = RangeBarConfig {
        track_px: 300.,
        min_thumb_px: 10.,
        handle_hit_px: 3.,
    };
    host.set_time_window(a, domain).unwrap();
    let drag = host
        .begin_time_range_drag(a, domain, config, 0.)
        .unwrap()
        .unwrap();
    host.apply_time_range_drag(a, &drag, 1., Tick(1).into())
        .unwrap();
    host.time_range_bar(a, domain, config).unwrap();
}

#[test]
fn external_undo_queue_preserves_multiple_immediate_commits_in_fifo_order() {
    let (mut host, [a, ..], track, [key, ..]) = host_fixture();
    host.set_history_policy(HistoryPolicy::External);
    let orig_val = host.doc().curve_track(track).unwrap().values()[0];

    host.apply_key_field_edit(a, track, key, KeyFieldEdit::Value(10.0), None)
        .unwrap();
    host.apply_key_field_edit(a, track, key, KeyFieldEdit::Value(25.0), None)
        .unwrap();
    host.apply_key_field_edit(a, track, key, KeyFieldEdit::Value(40.0), None)
        .unwrap();

    assert_eq!(host.pending_undo_count(), 3);
    let records: Vec<_> = host.drain_undo_records().collect();
    assert_eq!(records.len(), 3);
    assert_eq!(host.pending_undo_count(), 0);

    // Replay in LIFO order to unwind all 3 commits without losing history.
    let mut redos = Vec::new();
    for rec in records.into_iter().rev() {
        let replayed = host.try_replay_undo(rec).unwrap();
        redos.push(replayed.undo.unwrap());
    }
    assert_eq!(host.doc().curve_track(track).unwrap().values()[0], orig_val);

    // Replay redos in reverse (original chronological order) to reach 40.0 again.
    for rec in redos.into_iter().rev() {
        host.replay_undo(rec).unwrap();
    }
    assert_eq!(host.doc().curve_track(track).unwrap().values()[0], 40.0);
}

#[test]
fn host_transport_methods_route_by_clock_binding_and_playhead_links() {
    let (mut host, [a, b, c], ..) = host_fixture();
    let group = crate::ClockGroupId(9);
    host.set_clock_binding(a, crate::ClockBinding::Group(group))
        .unwrap();
    host.set_clock_binding(b, crate::ClockBinding::Group(group))
        .unwrap();
    host.set_clock_binding(c, crate::ClockBinding::Independent)
        .unwrap();
    let link = LinkGroupId::from_raw(1, 0);
    host.set_pane_link(a, Some(link), crate::PaneLinkPolicy::PLAYHEAD)
        .unwrap();
    host.set_pane_link(c, Some(link), crate::PaneLinkPolicy::PLAYHEAD)
        .unwrap();

    host.seek(a, Tick(500).into()).unwrap();
    assert_eq!(host.pane_playback(a).unwrap().playhead(), Tick(500).into());
    assert_eq!(host.pane_playback(b).unwrap().playhead(), Tick(500).into());
    assert_eq!(host.pane_playback(c).unwrap().playhead(), Tick(500).into());

    host.set_speed(a, 2.0).unwrap();
    host.play(a).unwrap();
    assert_eq!(host.pane_playback(b).unwrap().speed(), 2.0);
    assert_eq!(
        host.pane_playback(b).unwrap().state(),
        crate::interaction::PlayState::Playing
    );
    assert_eq!(
        host.pane_playback(c).unwrap().state(),
        crate::interaction::PlayState::Paused
    );

    host.step_frame(a, 1).unwrap();
    assert!(host.pane_playback(a).unwrap().playhead() > Tick(500).into());
    assert_eq!(
        host.pane_playback(a).unwrap().playhead(),
        host.pane_playback(b).unwrap().playhead()
    );
    assert_eq!(
        host.pane_playback(a).unwrap().playhead(),
        host.pane_playback(c).unwrap().playhead()
    );

    host.toggle_playback(b).unwrap();
    assert_eq!(
        host.pane_playback(a).unwrap().state(),
        crate::interaction::PlayState::Paused
    );
}
