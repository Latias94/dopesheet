use super::*;
use crate::interaction::{EditPolicy, TimelineCommand};
use crate::transaction::HistoryStack;
use crate::view::{ViewMode, YAxisMode};
use crate::{CaptureEffect, CommitCounts, CommitKind, CommitPrimary, HistoryCommand};

#[test]
fn capture_reports_only_transitions_including_external_cancellation() {
    use CaptureEffect::{Acquire, NoChange, Release};
    use PointerButton::{Middle, Primary};
    assert_eq!(
        CaptureEffect::from_transition(Some(Primary), Some(Middle)),
        Acquire(Middle)
    );
    let mut doc = setup(710);
    add_curve(&mut doc, None, [key(80, 1.)]);
    let mut view = session(1);
    for stop in [up((80., 40.)), escape(), TimelineInput::WindowBlur] {
        let started = view
            .handle_input(&mut doc, down((80., 40.), Modifiers::default()))
            .unwrap();
        assert_eq!(started.capture, Acquire(Primary));
        let live = view.handle_input(&mut doc, motion((81., 40.))).unwrap();
        assert_eq!(live.capture, NoChange);
        assert_eq!(live.captured_button, Some(Primary));
        let ended = view.handle_input(&mut doc, stop).unwrap();
        assert_eq!(ended.capture, Release(Primary));
        assert_eq!(ended.captured_button, None);
        assert_eq!(view.cancel_gesture(&mut doc).unwrap().capture, NoChange);
    }
    let pan = TimelineInput::PointerDown {
        button: Middle,
        pointer_px: (90., 40.),
        modifiers: Modifiers::default(),
    };
    assert_eq!(
        view.handle_input(&mut doc, pan).unwrap().capture,
        Acquire(Middle)
    );
    assert_eq!(
        view.cancel_gesture(&mut doc).unwrap().capture,
        Release(Middle)
    );
    assert_eq!(view.take_pending_capture_release(), NoChange);
    view.profile.drag_threshold_px = 0.;
    begin(&mut view, &mut doc, (80., 40.));
    let cancelled = view
        .set_edit_policy(&mut doc, EditPolicy::ReadOnly)
        .unwrap();
    assert_eq!(cancelled.capture, Release(Primary));
    assert_eq!(view.take_pending_capture_release(), NoChange);
    assert!(matches!(
        cancelled.lease_event,
        Some(LeaseEvent::Cancelled(_))
    ));
}

#[test]
fn zoom_scroll_and_pan_are_distinct_even_with_fractional_value_spans() {
    let mut doc = setup(711);
    add_curve(&mut doc, None, [key(50, 0.), key(150, 1.)]);
    for _ in 0..15 {
        clip_track(&mut doc);
    }
    let mut view = session(1);
    let wheel = |x, y, ctrl, alt| TimelineInput::Wheel {
        delta_x: x,
        delta_y: y,
        pointer_px: (117., 93.),
        modifiers: Modifiers {
            ctrl,
            alt,
            ..Default::default()
        },
        granularity: crate::WheelGranularity::Pixel,
    };
    let scroll = view
        .handle_input(&mut doc, wheel(0., 20., false, false))
        .unwrap()
        .changes;
    assert!(scroll.scroll_changed && scroll.viewport_changed && !scroll.zoom_changed);
    let pan_x = view
        .handle_input(&mut doc, wheel(12., 0., false, false))
        .unwrap()
        .changes;
    assert!(pan_x.viewport_changed && !pan_x.zoom_changed && !pan_x.scroll_changed);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    for event in [wheel(0., 23., true, false), wheel(0., 13., false, true)] {
        let changes = view.handle_input(&mut doc, event).unwrap().changes;
        assert!(changes.viewport_changed && changes.zoom_changed && !changes.scroll_changed);
    }
    for dy in [2.7, 11.37, -15.03] {
        let pan = view
            .handle_input(&mut doc, wheel(0., dy, false, false))
            .unwrap()
            .changes;
        assert!(pan.viewport_changed && !pan.zoom_changed && !pan.scroll_changed);
    }
    let frame_out = view
        .execute_command(&mut doc, TimelineCommand::FrameAll)
        .unwrap();
    assert!(frame_out.needs_tick);
    let mut combined = view.advance_view(&mut doc, 0.5).unwrap().changes;
    assert!(combined.zoom_changed);
    combined.or_assign(scroll);
    assert!(combined.scroll_changed && combined.zoom_changed);
}

#[test]
fn live_drag_is_allocation_free_and_both_publication_paths_agree() {
    for controlled in [false, true] {
        let mut doc = setup(712);
        let (track, [id]) = add_curve(&mut doc, None, [key(80, 1.)]);
        let mut view = session(1);
        view.profile.drag_threshold_px = 0.;
        let mut history = HistoryStack::default();
        begin(&mut view, &mut doc, (80., 40.));
        let alloc = allocation_counter::measure(|| {
            for x in 81..111 {
                let out = view
                    .handle_input_uncontrolled(&mut doc, &mut history, motion((x as f32, 40.)))
                    .unwrap();
                assert!(out.committed.is_none() && !out.has_pending_action());
                assert_eq!(out.capture, CaptureEffect::NoChange);
            }
        });
        assert_eq!(alloc.bytes_total, 0);
        let end = up((110., 40.));
        let (out, receipt) = if controlled {
            let mut out = view.handle_input(&mut doc, end).unwrap();
            assert_eq!(out.pending_kind(), Some(CommitKind::Moved));
            assert_eq!(out.pending_label(), Some("Move keys"));
            assert!(out.committed.is_none() && out.commit_proposal().is_some());
            let receipt = view
                .apply_input_outcome(&mut doc, &mut history, &mut out)
                .unwrap();
            (out, receipt)
        } else {
            view.dispatch_with_receipt(&mut doc, &mut history, end)
                .unwrap()
        };
        assert_eq!(out.capture, CaptureEffect::Release(PointerButton::Primary));
        assert!(!out.has_pending_action());
        let summary = out.committed.unwrap();
        assert_eq!(summary.stamp, receipt.unwrap().after_stamp);
        assert_eq!(summary.kind, CommitKind::Moved);
        assert_eq!(summary.label, "Move keys");
        assert_eq!(summary.primary, Some(CommitPrimary::Key { track, key: id }));
        assert_eq!(
            summary.counts,
            CommitCounts {
                keys: 1,
                ..Default::default()
            }
        );
        assert_eq!(history.undo_label(), Some("Move keys"));
    }
}

#[test]
fn delete_undo_redo_preserve_the_correct_label_and_borrow_history_in_order() {
    let mut doc = setup(713);
    let (track, [a, b]) = add_curve(&mut doc, None, [key(80, 1.), key(140, 2.)]);
    let mut view = session(1);
    let mut history = HistoryStack::default();
    view.handle_input(&mut doc, down((80., 40.), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((90., 40.))).unwrap();
    view.commit_and_apply_uncontrolled(&mut doc, &mut history)
        .unwrap()
        .unwrap();
    view.selection.keys = vec![(track, a), (track, b)];
    let mut out = view
        .execute_command(&mut doc, TimelineCommand::DeleteSelection)
        .unwrap();
    assert_eq!(out.pending_kind(), Some(CommitKind::Deleted));
    assert_eq!(out.pending_label(), Some("Delete selection"));
    view.apply_input_outcome(&mut doc, &mut history, &mut out)
        .unwrap()
        .unwrap();
    let summary = out.committed.unwrap();
    assert_eq!(summary.kind, CommitKind::Deleted);
    assert_eq!(summary.counts.total(), 2);
    assert_eq!(summary.primary, Some(CommitPrimary::Key { track, key: a }));
    for (command, expected, kind, label) in [
        (
            TimelineCommand::Undo,
            HistoryCommand::Undo,
            CommitKind::Undo,
            "Delete selection",
        ),
        (
            TimelineCommand::Undo,
            HistoryCommand::Undo,
            CommitKind::Undo,
            "Move keys",
        ),
        (
            TimelineCommand::Redo,
            HistoryCommand::Redo,
            CommitKind::Redo,
            "Move keys",
        ),
        (
            TimelineCommand::Redo,
            HistoryCommand::Redo,
            CommitKind::Redo,
            "Delete selection",
        ),
    ] {
        let mut out = view.execute_command(&mut doc, command).unwrap();
        assert_eq!(out.history_command(), Some((expected, doc.stamp())));
        assert_eq!(out.pending_kind(), Some(kind));
        assert!(out.pending_label().is_none());
        view.apply_input_outcome(&mut doc, &mut history, &mut out)
            .unwrap()
            .unwrap();
        assert!(!out.has_pending_action());
        let summary = out.committed.unwrap();
        assert_eq!(summary.kind, kind);
        assert_eq!(summary.label, label);
        assert_eq!(summary.stamp, doc.publication_stamp());
        assert_eq!(summary.counts.keys, 1);
        assert_eq!(summary.primary, Some(CommitPrimary::Track(track)));
        let entries = history.entries();
        let alloc = allocation_counter::measure(|| {
            assert_eq!(history.entry_at(0), None);
            assert_eq!(history.entry_at(usize::MAX), None);
            let mut iter = history.entries_iter();
            assert_eq!(iter.len(), 2);
            assert_eq!(iter.next_back().unwrap().label, "Delete selection");
            assert_eq!(iter.len(), 1);
            assert_eq!(iter.next().unwrap().label, "Move keys");
            for (index, entry) in entries.iter().enumerate() {
                assert_eq!(history.entry_at(index + 1), Some(*entry));
                assert_eq!(entry.applied, index < history.undo_len());
            }
        });
        assert_eq!(alloc.bytes_total, 0);
    }
}

#[cfg(feature = "nle")]
#[test]
fn clip_gestures_publish_intent_and_exact_clip_counts() {
    use crate::interaction::EditToolMode;
    for (start, end, tool, alt, kind, label, count) in [
        (
            120.,
            110.,
            EditToolMode::Select,
            false,
            CommitKind::Moved,
            "Move clips",
            1,
        ),
        (
            90.,
            105.,
            EditToolMode::Select,
            false,
            CommitKind::Trimmed,
            "Trim clip",
            1,
        ),
        (
            160.,
            180.,
            EditToolMode::Roll,
            false,
            CommitKind::Rolled,
            "Roll edit",
            2,
        ),
        (
            120.,
            130.,
            EditToolMode::Ripple,
            false,
            CommitKind::Rippled,
            "Ripple edit",
            2,
        ),
    ] {
        let mut doc = setup(714);
        let track = clip_track(&mut doc);
        let first = clip(&mut doc, track, 90, 160);
        clip(&mut doc, track, 160, 230);
        let mut view = session(1);
        view.tool_mode = tool;
        let mut history = HistoryStack::default();
        view.handle_input(
            &mut doc,
            down(
                (start, 40.),
                Modifiers {
                    alt,
                    ..Default::default()
                },
            ),
        )
        .unwrap();
        let out = view
            .handle_input_uncontrolled(&mut doc, &mut history, up((end, 40.)))
            .unwrap();
        assert_eq!(out.capture, CaptureEffect::Release(PointerButton::Primary));
        let summary = out.committed.unwrap();
        assert_eq!(summary.kind, kind);
        assert_eq!(summary.label, label);
        assert_eq!(summary.counts.clips, count);
        assert_eq!(
            summary.primary,
            Some(CommitPrimary::Clip { track, clip: first })
        );
        assert_eq!(history.undo_label(), Some(label));
    }
}

#[test]
fn cage_tangent_and_breakdown_record_distinct_intents() {
    let mut doc = setup(715);
    let mut mid = key(100, 2.);
    mid.tangent = KeyTangent {
        in_dt: -10.,
        in_dv: -0.5,
        out_dt: 10.,
        out_dv: 0.5,
        tangent_mode: TangentMode::Free,
        interpolation: Interpolation::CubicBezier,
        flags: crate::curve::TangentFlags::WEIGHTED,
    };
    let (track, [a, b, _]) = add_curve(&mut doc, None, [key(60, 0.), mid, key(140, 4.)]);
    let mut history = HistoryStack::default();
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Normalized,
    };
    view.profile.drag_threshold_px = 0.;
    view.selection.keys.push((track, b));
    begin(&mut view, &mut doc, (110., 122.5));
    let out = view
        .handle_input_uncontrolled(&mut doc, &mut history, up((120., 100.)))
        .unwrap();
    let summary = out.committed.unwrap();
    assert_eq!(summary.kind, CommitKind::TangentEdited);
    assert_eq!(summary.label, "Edit tangent");
    assert_eq!(summary.primary, Some(CommitPrimary::Key { track, key: b }));
    view.viewport.mode = ViewMode::DopeSheet;
    view.retime_cage_enabled = true;
    view.selection.keys.push((track, a));
    begin(&mut view, &mut doc, (80., 40.));
    let out = view
        .handle_input_uncontrolled(&mut doc, &mut history, up((90., 40.)))
        .unwrap();
    let summary = out.committed.unwrap();
    assert_eq!(summary.kind, CommitKind::Retimed);
    assert_eq!(summary.label, "Retime keys");
    assert_eq!(summary.counts.keys, 2);
    view.begin_breakdown_scrub(&mut doc, &[track], Tick(90), None)
        .unwrap();
    view.update_breakdown_scrub(&mut doc, 0.5).unwrap();
    view.commit_and_apply_uncontrolled(&mut doc, &mut history)
        .unwrap()
        .unwrap();
    assert_eq!(history.undo_label(), Some("Breakdown tween"));
}

#[test]
fn deleting_mixed_targets_reports_marker_identity_and_restore_categories() {
    use crate::model::{Marker, MarkerTrack};
    let mut doc = setup(726);
    let track = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let marker = doc
        .add_marker(
            track,
            Marker::new(range(40, 40), PayloadId(1), "cue".into()),
        )
        .unwrap();
    let clips = clip_track(&mut doc);
    let mut view = session(1);
    view.selection.markers.push(marker);
    view.selection.clips.push(clip(&mut doc, clips, 100, 150));
    let mut history = HistoryStack::default();
    let mut out = view
        .execute_command(&mut doc, TimelineCommand::DeleteSelection)
        .unwrap();
    view.apply_input_outcome(&mut doc, &mut history, &mut out)
        .unwrap()
        .unwrap();
    let summary = out.committed.unwrap();
    assert_eq!(
        summary.primary,
        Some(CommitPrimary::Marker { track, marker })
    );
    assert_eq!(
        summary.counts,
        CommitCounts {
            clips: 1,
            markers: 1,
            ..Default::default()
        }
    );
    let undo = TimelineInput::KeyDown {
        key: TimelineKey::KeyZ,
        modifiers: Modifiers {
            ctrl: true,
            ..Default::default()
        },
    };
    let restored = view
        .handle_input_uncontrolled(&mut doc, &mut history, undo)
        .unwrap()
        .committed
        .unwrap();
    assert_eq!(restored.counts, summary.counts);
    assert_eq!(restored.label, summary.label);
    assert_eq!(restored.kind, CommitKind::Undo);
    let empty = view
        .handle_input_uncontrolled(&mut doc, &mut history, undo)
        .unwrap();
    assert!(!empty.has_pending_action() && empty.committed.is_none());
}

#[test]
fn pixel_deltas_round_identically_for_picking_panning_and_dragging() {
    use crate::interaction::geometry::{rounded_delta, shifted_time_ticks};
    let mut doc = setup(718);
    let (track, _) = add_curve(&mut doc, None, [key(930, 0.)]);
    let lane = clip_track(&mut doc);
    clip(&mut doc, lane, 1860, 2790);
    let mut view = session(1);
    view.viewport.time_spanned = 4650.;
    let mut vp = view.viewport;
    let expected = TickReal::try_from_f64(46.5).unwrap();
    assert_eq!(vp.x_to_tick_real(4.).unwrap(), expected);
    assert_eq!(
        shifted_time_ticks(TickReal::ZERO, vp.time_axis().unwrap().delta_ticks_f64(4.)),
        expected
    );
    vp.pan_x(4.).unwrap();
    assert_eq!(vp.time_min, expected);
    assert_eq!(rounded_delta(expected, TickReal::ZERO), 47);
    view.profile.drag_threshold_px = 0.;
    begin(&mut view, &mut doc, (80., 40.));
    view.handle_input(&mut doc, motion((84., 40.))).unwrap();
    assert_eq!(times(&doc, track, view.read_view()), [Tick(977)]);
    view.handle_input(&mut doc, escape()).unwrap();
    view.handle_input(&mut doc, down((200., 64.), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((204., 64.))).unwrap();
    #[cfg(feature = "nle")]
    assert_eq!(
        view.overlay_input().ripple_ghosts[0].range,
        range(1907, 2837)
    );
}

#[test]
fn time_axis_preserves_exact_endpoints_near_the_fixed_point_limit() {
    let mut vp = viewport();
    vp.time_spanned = 7.;
    vp.time_min = TickReal(i128::MAX - (7_i128 << 64));
    let axis = vp.time_axis().unwrap();
    assert_eq!(axis.x_to_tick_real(0.), Ok(vp.time_min));
    assert_eq!(axis.x_to_tick_real(400.), Ok(TickReal(i128::MAX)));
    assert!(axis.contains(axis.x_to_tick_real(400_f64.next_down()).unwrap()));
    assert!(axis.x_to_tick_real(-1.).unwrap() < axis.min);
    assert!(axis.x_to_tick_real(401.).is_err());
}

#[test]
fn large_offset_graph_pan_does_not_signal_zoom() {
    let mut doc = setup(719);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.viewport.value_min = 1_073_741_823.5;
    view.viewport.value_max = 1_073_741_824.5;
    for alt in [false, true] {
        let wheel = TimelineInput::Wheel {
            delta_x: 0.,
            delta_y: 10.,
            pointer_px: (80., 90.),
            modifiers: Modifiers {
                alt,
                ..Default::default()
            },
            granularity: crate::WheelGranularity::Pixel,
        };
        let changes = view.handle_input(&mut doc, wheel).unwrap().changes;
        assert!(changes.viewport_changed);
        assert_eq!(changes.zoom_changed, alt);
    }
}
