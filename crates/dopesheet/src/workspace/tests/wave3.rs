use super::*;
use crate::{
    BoundsScope, CaptureEffect, CoalesceKey, CommitKind, DenseCurveOutput, HistoryCommand,
    KeyFieldEdit, LinkGroupId, MarkerFieldEdit, PaneLinkPolicy, PendingPaneChanges, RangeBarConfig,
    SeekCause, TimeBounds, TimeRangeBar, interaction::ArrowStepMode,
};
use CommitDecision::{Accept, Reject};
use TimelineCommand as Cmd;

fn link(host: &mut MultiViewHost, ids: &[SessionId]) {
    for &id in ids {
        host.set_pane_link(
            id,
            Some(LinkGroupId::from_raw(1, 1)),
            PaneLinkPolicy::SELECTION | PaneLinkPolicy::TIME_WINDOW,
        )
        .unwrap();
    }
}

#[test]
fn gated_drag_rolls_back_every_observer_and_keeps_redo() {
    let (mut host, ids, track, [first, ..]) = host_fixture();
    let [a, b, _] = ids;
    link(&mut host, &ids);
    host.apply_key_field_edit(a, track, first, KeyFieldEdit::Value(3.), None)
        .unwrap();
    host.undo().unwrap();
    let base = host.doc().publication_stamp();
    host.set_commit_policy(CommitPolicy::External);
    for decision in [Reject, Accept] {
        host.dispatch_input(a, down(90.)).unwrap();
        host.dispatch_input(a, motion(95.)).unwrap();
        assert_eq!(
            host.update_snapshot(b).unwrap().1.dopesheet_keys[0].tick,
            Tick(95)
        );
        let (out, tx) = host
            .editor(a)
            .unwrap()
            .dispatch_input_with_gate(up(96.), |tx| {
                assert_eq!(tx.origin(), Some(a));
                assert_eq!(tx.base_stamp(), base);
                assert_eq!(tx.kind(), CommitKind::Moved);
                assert!(tx.delta().is_some() && tx.preview_stamp().is_some());
                decision
            })
            .unwrap();
        assert_eq!(out.capture, CaptureEffect::Release(PointerButton::Primary));
        assert!(host.pending_transaction().is_none());
        assert!(host.doc().active_preview_stamp().is_none());
        assert_eq!(tx.is_some(), decision == Accept);
        assert_eq!(out.changes.document_changed, decision == Accept);
        assert_eq!(host.can_redo(), decision == Reject);
        for id in ids {
            assert!(host.pane(id).unwrap().session().captured_button().is_none());
            let snap = host.update_snapshot_detailed(id).unwrap().snapshot;
            assert_eq!(snap.identity.unwrap().read_view, ReadView::Committed);
            assert_eq!(
                snap.dopesheet_keys[0].tick,
                if decision == Accept {
                    Tick(96)
                } else {
                    Tick(90)
                }
            );
        }
        if decision == Reject {
            assert_eq!(host.doc().publication_stamp(), base);
        }
    }
}

#[test]
fn deferred_drag_checks_preview_sequence_owner_and_liveness() {
    let (mut host, [a, b, c], _, _) = host_fixture();
    host.set_commit_policy(CommitPolicy::External);
    let initial = host.stamp();
    host.dispatch_input(a, down(90.)).unwrap();
    let release = host.dispatch_input(a, up(94.)).unwrap();
    assert_eq!(
        release.capture,
        CaptureEffect::Release(PointerButton::Primary)
    );
    assert!(host.pane(a).unwrap().session().is_awaiting_commit());
    let frozen_preview = host.doc().active_preview_stamp().unwrap();
    // Moving the pointer while awaiting external approval must keep the staged preview frozen.
    host.handle_input(a, motion(96.)).unwrap();
    assert_eq!(host.doc().active_preview_stamp(), Some(frozen_preview));
    // Pressing Escape (even with modifiers) rejects the pending transaction cleanly.
    let esc = host
        .dispatch_input(
            a,
            TimelineInput::KeyDown {
                key: TimelineKey::Escape,
                modifiers: Modifiers {
                    ctrl: true,
                    ..Default::default()
                },
            },
        )
        .unwrap();
    assert!(esc.consumed && host.pending_transaction().is_none());
    assert!(host.doc().active_preview_stamp().is_none());

    // Re-stage on pane a, then cancel directly: stale frozen pending clears cleanly without
    // interfering with a newer lease started on pane b.
    host.dispatch_input(a, down(90.)).unwrap();
    host.dispatch_input(a, up(94.)).unwrap();
    assert!(host.pending_transaction().is_some());
    host.cancel_gesture(a).unwrap();
    assert!(host.pending_transaction().is_none());
    host.dispatch_input(b, down(90.)).unwrap();
    let newer = host.doc().active_preview_stamp().unwrap();
    assert!(host.accept_pending().unwrap().is_none());
    assert!(host.reject_pending().unwrap().lease_event.is_none());
    assert_eq!(host.doc().active_preview_stamp(), Some(newer));
    host.dispatch_input(b, up(97.)).unwrap();
    assert!(host.pending_transaction().is_some());
    host.close_pane(b).unwrap();
    assert!(host.pending_transaction().is_none());
    assert!(host.doc().active_preview_stamp().is_none());
    assert!(host.accept_pending().unwrap().is_none());
    assert_eq!(host.stamp(), initial);
    host.dispatch_input(c, down(90.)).unwrap();
    host.dispatch_input(c, up(96.)).unwrap();
    assert_eq!(
        host.accept_pending().unwrap().unwrap().summary.kind,
        CommitKind::Moved
    );

    // Alt+Drag duplicate under CommitPolicy::External: overlay freezes on PointerMove,
    // Escape cancels cleanly without mutating sources, Accept publishes and switches selection.
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    host.pane_mut(a)
        .unwrap()
        .session_mut()
        .profile
        .drag_threshold_px = 4.0;
    host.dispatch_input(
        a,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (96., 40.),
            modifiers: alt,
        },
    )
    .unwrap();
    host.dispatch_input(
        a,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (140., 40.),
            modifiers: alt,
        },
    )
    .unwrap();
    assert!(host.pending_transaction().is_some());
    assert!(host.pane(a).unwrap().session().is_awaiting_commit());
    assert_ne!(
        host.pane(a).unwrap().session().overlay_input().ghost_keys,
        []
    );
    host.dispatch_input(
        a,
        TimelineInput::KeyDown {
            key: TimelineKey::Escape,
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    assert!(host.pending_transaction().is_none());
    assert!(!host.pane(a).unwrap().session().is_awaiting_commit());
    assert_eq!(
        host.pane(a).unwrap().session().overlay_input().ghost_keys,
        []
    );
}

#[test]
fn hundred_thousand_key_drag_keeps_sparse_prepare_and_publication() {
    let mut doc = TimelineDoc::new(DocId(300));
    let mut curve = CurveTrack::default();
    for i in 0..100_000 {
        curve
            .insert_key(CurveKey::new(Tick(90 + i * 20), 1., KeyTangent::default()))
            .unwrap();
    }
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.session_mut().snap_config.enabled_time = false;
    ws.set_commit_policy(CommitPolicy::External);
    ws.dispatch_input(down(90.)).unwrap();
    ws.dispatch_input(motion(94.)).unwrap();
    let prepare = allocation_counter::measure(|| {
        ws.dispatch_input(up(95.)).unwrap();
    });
    assert!(ws.pending_transaction().unwrap().preview_stamp().is_some());
    let publish = allocation_counter::measure(|| {
        ws.accept_pending().unwrap().unwrap();
    });
    assert_eq!(ws.doc().curve_track(track).unwrap().times()[0], Tick(95));
    assert!(
        prepare.bytes_total < 65536 && publish.bytes_total < 65536,
        "{prepare:?} {publish:?}"
    );
    assert!(ws.history().estimated_bytes() < 65536);
}

#[test]
fn commands_and_history_defer_and_recheck_capabilities() {
    for cmd in [
        Cmd::DeleteSelection,
        Cmd::NudgeRight,
        Cmd::DuplicateSelection,
    ] {
        let (mut host, [a, ..], _, _) = host_fixture();
        host.pane_mut(a)
            .unwrap()
            .session_mut()
            .profile
            .arrow_step_mode = ArrowStepMode::Tick(Tick(2));
        let base = host.stamp();
        host.set_commit_policy(CommitPolicy::External);
        for decision in [Reject, Accept] {
            let out = host.execute_command(a, cmd).unwrap();
            assert!(out.committed.is_none());
            assert_eq!(host.stamp(), base);
            let pending = host.pending_transaction().unwrap();
            assert_eq!(pending.origin(), Some(a));
            assert!(pending.delta().is_some());
            if decision == Reject {
                host.set_edit_capabilities(a, EditCapabilities::read_only())
                    .unwrap();
                assert!(host.accept_pending().is_err());
                host.reject_pending().unwrap();
                host.set_edit_capabilities(a, EditCapabilities::full())
                    .unwrap();
            } else {
                host.accept_pending().unwrap().unwrap();
            }
        }
        for (redo, command) in [(false, HistoryCommand::Undo), (true, HistoryCommand::Redo)] {
            let stamp = host.stamp();
            host.dispatch_input(a, history_input(redo)).unwrap();
            assert_eq!(host.stamp(), stamp);
            assert_eq!(
                host.pending_transaction().unwrap().history_command(),
                Some(command)
            );
            host.accept_pending().unwrap().unwrap();
            assert_ne!(host.stamp(), stamp);
        }
        let (_, published) = host
            .execute_command_with_gate(a, Cmd::Undo, |_| Accept)
            .unwrap();
        assert_eq!(published.unwrap().summary.kind, CommitKind::Undo);
    }
}

#[test]
fn frozen_paste_and_inspector_edits_respect_both_policies() {
    let (mut ws, track, key, _, marker) = wave8::mixed();
    ws.set_commit_policy(CommitPolicy::External);
    ws.set_history_policy(HistoryPolicy::External);
    ws.session_mut().selection.keys.push((track, key));
    ws.execute_command(Cmd::CopySelection).unwrap();
    ws.editor().seek(Tick(210).into());
    let base = ws.stamp();
    ws.execute_command(Cmd::PasteAtPlayhead).unwrap();
    assert!(ws.pending_transaction().unwrap().delta().is_some());
    ws.set_clipboard(None);
    ws.editor().seek(Tick(320).into());
    assert_eq!(ws.stamp(), base);
    let publication = ws.accept_pending().unwrap().unwrap();
    assert!(publication.undo.is_some());
    assert_eq!(
        ws.doc().curve_track(track).unwrap().times().last(),
        Some(&Tick(210))
    );
    ws.set_edit_capabilities(EditCapabilities::KEY_EDIT)
        .unwrap();
    assert!(
        ws.duplicate_selection(Tick(5), KeyCollisionPolicy::Reject)
            .is_err()
    );
    assert!(
        !ws.execute_command(Cmd::DuplicateSelection)
            .unwrap()
            .consumed
    );
    ws.set_edit_capabilities(EditCapabilities::review_markers_only())
        .unwrap();
    for decision in [Reject, Accept] {
        let before = ws.stamp();
        let coalesce = Some(CoalesceKey(7));
        assert!(
            ws.apply_marker_field_edit(marker, MarkerFieldEdit::Label("review".into()), coalesce)
                .unwrap()
                .is_none()
        );
        let tx = ws.pending_transaction().unwrap();
        assert_eq!(tx.coalesce(), coalesce);
        assert_eq!(tx.required_capabilities(), EditCapabilities::MARKER_EDIT);
        assert_eq!(ws.stamp(), before);
        if decision == Reject {
            ws.reject_pending().unwrap();
        } else {
            assert!(ws.accept_pending().unwrap().unwrap().undo.is_some());
        }
    }
    assert_eq!(ws.doc().marker(marker).unwrap().label, "review");
    assert!(ws.history().current_head().is_none());
}

#[test]
fn outliner_and_breakdown_share_approval() {
    let (mut ws, track, ..) = wave8::mixed();
    ws.set_commit_policy(CommitPolicy::External);
    let toggle = OutlinerCommand::ToggleFlag {
        track,
        flag: TrackFlags::MUTE,
    };
    let base = ws.stamp();
    ws.execute_outliner_command(toggle).unwrap();
    assert_eq!(
        ws.pending_transaction().unwrap().required_capabilities(),
        EditCapabilities::TRACK_PROPERTIES
    );
    ws.reject_pending().unwrap();
    assert_eq!(ws.stamp(), base);
    let (_, tx) = ws
        .execute_outliner_command_with_gate(toggle, |_| Accept)
        .unwrap();
    assert!(tx.is_some());
    ws.execute_outliner_command(OutlinerCommand::MoveSibling {
        track,
        forward: true,
    })
    .unwrap();
    assert_eq!(
        ws.pending_transaction().unwrap().kind(),
        CommitKind::Reordered
    );
    ws.accept_pending().unwrap().unwrap();
    for decision in [Reject, Accept] {
        ws.begin_breakdown_scrub(&[track], Tick(95), None).unwrap();
        ws.update_breakdown_scrub(0.4).unwrap();
        assert!(ws.commit_active_gesture().unwrap().is_none());
        assert_eq!(
            ws.pending_transaction().unwrap().kind(),
            CommitKind::Breakdown
        );
        if decision == Reject {
            ws.reject_pending().unwrap();
        } else {
            ws.accept_pending().unwrap().unwrap();
        }
        assert!(ws.doc().active_preview_stamp().is_none());
    }
    assert!(
        ws.doc()
            .curve_track(track)
            .unwrap()
            .times()
            .contains(&Tick(95))
    );
}

#[cfg(feature = "nle")]
#[test]
fn split_plan_survives_delayed_approval() {
    let (mut ws, _, _, clip, _) = wave8::mixed();
    ws.set_commit_policy(CommitPolicy::External);
    ws.session_mut().selection.clips.push(clip);
    ws.editor().seek(Tick(100).into());
    for decision in [Reject, Accept] {
        if decision == Reject {
            let plan = crate::nle::plan_split(ws.doc(), clip, Tick(100))
                .unwrap()
                .into_inner()
                .unwrap();
            ws.apply_edit_plan(plan, CommitKind::Edited, "Split clip")
                .unwrap();
        } else {
            ws.execute_command(Cmd::SplitAtPlayhead).unwrap();
        }
        let plan = ws.pending_transaction().unwrap().edit_plan().unwrap();
        assert_eq!(plan.splits.len(), 1);
        assert_eq!(plan.affected_tracks, [ws.doc().clip_owner(clip).unwrap()]);
        assert_eq!(ws.doc().clip(clip).unwrap().duration, Tick(300));
        if decision == Reject {
            ws.reject_pending().unwrap();
        } else {
            ws.accept_pending().unwrap().unwrap();
        }
    }
    assert_eq!(ws.doc().clip(clip).unwrap().duration, Tick(90));
}

fn incremental(host: &mut MultiViewHost, ids: &[SessionId]) {
    host.reconcile_external_doc_edit().unwrap();
    for &id in ids {
        assert!(
            matches!(host.pending_changes(id), PendingPaneChanges::Incremental(changes) if changes.len() == 1)
        );
        assert!(!host.update_snapshot_detailed(id).unwrap().full_rebuild);
    }
}

#[test]
fn sparse_external_history_keeps_publication_and_selection_contiguous() {
    let (mut host, ids, track, [source, target, ..]) = host_fixture();
    let a = ids[0];
    link(&mut host, &ids);
    host.set_history_policy(HistoryPolicy::External);
    for id in ids {
        host.update_snapshot(id).unwrap();
    }
    let delta = plan_quantize_keys(
        host.doc(),
        &host.pane(a).unwrap().session().selection,
        QuantizeGrid::TickStep(Tick(100)),
        KeyCollisionPolicy::KeepExisting,
    )
    .unwrap()
    .into_inner()
    .unwrap();
    let tx = host
        .apply_external_delta(Some(a), &delta, CommitKind::Edited, "Quantize")
        .unwrap()
        .unwrap();
    assert_all_panes(&host, track, target);
    incremental(&mut host, &ids);
    let undo = host.replay_undo(tx.undo.unwrap()).unwrap();
    assert_eq!(undo.summary.kind, CommitKind::Undo);
    incremental(&mut host, &ids);
    select_all_panes(&mut host, track, source);
    let redo = host.replay_undo(undo.undo.unwrap()).unwrap();
    assert_eq!(redo.summary.kind, CommitKind::Redo);
    assert_all_panes(&host, track, target);
    incremental(&mut host, &ids);
    host.apply_key_field_edit(a, track, target, KeyFieldEdit::Value(10.), None)
        .unwrap();
    let record = host.take_undo_record().unwrap();
    assert!(host.take_undo_record().is_none());
    let stamp = host.stamp();
    assert!(host.replay_undo(redo.undo.unwrap()).is_err());
    assert_eq!(host.stamp(), stamp);
    host.replay_undo(record).unwrap();
    host.set_history_policy(HistoryPolicy::default());
    assert!(host.history().is_current(host.doc()));
    assert!(!host.can_undo());
}

#[test]
fn clocks_are_independent_of_links_and_reuse_output() {
    let (mut host, [shared, peer, independent], _, _) = host_fixture();
    link(&mut host, &[shared, peer]);
    for id in [shared, peer] {
        assert_eq!(host.clock_binding(id).unwrap(), ClockBinding::Shared);
    }
    let [leader, follower, external] =
        core::array::from_fn(|_| host.create_pane(viewport()).unwrap());
    host.set_clock_binding(independent, ClockBinding::Independent)
        .unwrap();
    for id in [leader, follower] {
        host.set_clock_binding(id, ClockBinding::Group(ClockGroupId(4)))
            .unwrap();
    }
    host.set_clock_binding(external, ClockBinding::External)
        .unwrap();
    for (id, tick) in [(shared, 1), (independent, 2), (follower, 3), (external, 4)] {
        let mut editor = host.editor(id).unwrap();
        editor.seek(Tick(tick).into());
        editor.play();
    }
    let mut out = Vec::new();
    let dt = 10. / FLICKS_PER_SECOND as f64;
    host.step_playback_into(dt, &mut out).unwrap();
    assert_eq!(out.len(), 5);
    for (id, tick) in [
        (shared, 11),
        (peer, 11),
        (independent, 12),
        (leader, 13),
        (follower, 13),
        (external, 4),
    ] {
        assert_eq!(
            host.pane(id).unwrap().session().playback().playhead(),
            Tick(tick).into()
        );
    }
    assert!(host.pane(external).unwrap().playback_interval().is_none());
    let alloc = allocation_counter::measure(|| {
        for _ in 0..64 {
            host.step_playback_into(dt, &mut out).unwrap();
            assert_eq!(out.len(), 5);
        }
    });
    assert_eq!(alloc.bytes_total, 0);
    let before = host.transport_revisions(independent).unwrap();
    host.set_clock_binding(independent, ClockBinding::Shared)
        .unwrap();
    assert!(host.playhead_seek_revision(independent).unwrap() >= before.seek);
}

#[test]
fn inline_and_overflow_intervals_keep_order_and_storage() {
    let mut intervals = PlaybackIntervals::with_capacity(2);
    intervals.push(EvalInterval::default());
    intervals.reserve(9);
    let capacity = intervals.capacity();
    assert!(capacity >= 10);
    let alloc = allocation_counter::measure(|| {
        for _ in 0..20 {
            intervals.clear();
            assert!(intervals.is_empty());
            intervals.extend([EvalInterval::default(); 10]);
            assert_eq!(intervals.capacity(), capacity);
        }
    });
    assert_eq!(alloc.bytes_total, 0);
    for (i, interval) in (&mut intervals).into_iter().enumerate() {
        interval.start = Tick(i as i64).into();
    }
    let collected: PlaybackIntervals = intervals.into_iter().collect();
    assert_eq!(collected.len(), 10);
    assert_eq!(collected[9].start, Tick(9).into());
    assert_eq!(
        PlaybackIntervals::from_iter([EvalInterval::default(); 2])
            .into_iter()
            .count(),
        2
    );
}

#[test]
fn range_controls_snapshot_and_stop_precedence() {
    let (mut ws, ..) = wave8::mixed();
    let config = RangeBarConfig {
        track_px: 400.,
        min_thumb_px: 10.,
        handle_hit_px: 4.,
    };
    let domain = TimeBounds::new(Tick(0).into(), Tick(400).into());
    let window = TimeBounds::new(Tick(50).into(), Tick(150).into());
    ws.set_time_window(window).unwrap();
    assert_eq!(
        ws.time_range_bar(domain, config).unwrap(),
        TimeRangeBar::project(domain, window, config).unwrap()
    );
    let drag = ws
        .begin_time_range_drag(domain, config, 100.)
        .unwrap()
        .unwrap();
    ws.apply_time_range_drag(&drag, 120., Tick(1).into())
        .unwrap();
    assert_eq!(ws.session().viewport.time_min, Tick(70).into());
    assert!(
        ws.begin_time_range_drag(domain, config, 1.)
            .unwrap()
            .is_none()
    );
    assert!(ws.jump_time_range_bar(domain, config, 0.).unwrap());
    assert_eq!(ws.time_window().unwrap().min, Tick(0).into());
    let values = ws.value_window();
    let range = [values[0] - 10., values[1] + 10.];
    let bar = ws.value_range_bar(range, config).unwrap();
    let mid = f32::midpoint(bar.thumb_start_px, bar.thumb_end_px);
    let drag = ws
        .begin_value_range_drag(range, config, mid)
        .unwrap()
        .unwrap();
    assert!(ws.apply_value_range_drag(&drag, mid + 5., 0.1).unwrap());
    assert!(ws.jump_value_range_bar(range, config, 0.).unwrap());
    assert_eq!(ws.value_window()[0], range[0]);
    ws.set_dense_curve_output(DenseCurveOutput::Both).unwrap();
    let update = ws.update_snapshot_detailed().unwrap();
    assert!(update.full_rebuild);
    assert_eq!(update.snapshot.identity, Some(update.identity));
    assert_eq!(update.damage, update.snapshot.damage());
    assert!(!ws.editor().update_snapshot_detailed().unwrap().full_rebuild);
    ws.editor()
        .set_loop_range(Some(TickRange::try_new(Tick(40), Tick(100)).unwrap()));
    ws.set_work_range(Some(TickRange::try_new(Tick(30), Tick(40)).unwrap()));
    for tick in [30, 40, 10] {
        let rev = ws.playhead_seek_revision();
        ws.stop().unwrap();
        assert_eq!(ws.playback().playhead(), Tick(tick).into());
        assert_eq!(ws.last_seek_cause(), Some(SeekCause::Stop));
        assert!(ws.playhead_seek_revision() > rev);
        ws.set_work_range(None);
        if tick == 40 {
            ws.editor().set_loop_range(None);
        }
    }
    assert_eq!(
        ws.time_bounds(BoundsScope::Filtered).unwrap().unwrap().min,
        Tick(10).into()
    );
}

#[test]
fn external_history_returns_each_inverse_to_exactly_one_owner() {
    let (doc, track, _) = fixture();
    let mut workspace = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    workspace.set_history_policy(HistoryPolicy::External);
    workspace.session_mut().snap_config.enabled_time = false;
    for gate in [false, true] {
        let initial = workspace.stamp();
        workspace.dispatch_input(down(90.)).unwrap();
        let inverse = if gate {
            let (out, tx) = workspace
                .dispatch_input_with_gate(up(94.), |_| Accept)
                .unwrap();
            let tx = tx.unwrap();
            assert_eq!(out.committed.as_ref(), Some(&tx.summary));
            tx.undo.unwrap()
        } else {
            let mut out = workspace.handle_input(up(94.)).unwrap();
            assert_eq!(workspace.stamp(), initial);
            assert!(
                workspace
                    .editor()
                    .apply_input_outcome(&mut out)
                    .unwrap()
                    .is_some()
            );
            workspace.take_undo_record().unwrap()
        };
        assert_eq!(inverse.expected_stamp(), workspace.stamp());
        assert!(workspace.take_undo_record().is_none());
        assert_eq!(
            workspace.doc().curve_track(track).unwrap().times()[0],
            Tick(94)
        );
        workspace.replay_undo(inverse).unwrap();
        assert_eq!(
            workspace.doc().curve_track(track).unwrap().times()[0],
            Tick(90)
        );
    }
}

#[test]
fn authoring_proposal_cannot_replace_another_or_cross_a_publication() {
    let (mut host, [id, ..], track, [key, ..]) = host_fixture();
    host.set_commit_policy(CommitPolicy::External);
    let first =
        crate::plan_key_field_edit(host.doc(), track, key, KeyFieldEdit::Value(8.)).unwrap();
    let second = crate::plan_key_field_edit(host.doc(), track, key, KeyFieldEdit::Value(9.))
        .unwrap()
        .into_inner()
        .unwrap();
    let before = host.stamp();
    assert!(host.apply_outcome(first, "first").unwrap().is_none());
    assert!(host.apply_edit(&second, "second").is_err());
    assert_eq!(host.pending_transaction().unwrap().label(), "first");
    assert_eq!(host.stamp(), before);
    let published = host
        .apply_external_delta(Some(id), &second, CommitKind::Edited, "second")
        .unwrap()
        .unwrap();
    assert!(host.accept_pending().is_err());
    host.reject_pending().unwrap();
    assert_eq!(host.stamp(), published.receipt.stamp);
    assert_eq!(host.history().undo_len(), 1);
}
