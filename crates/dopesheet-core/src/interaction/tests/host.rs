use super::projection::begin_immediate as begin;
use super::*;
use crate::interaction::{
    EditPolicy, FrameKeyBehavior, GestureKind, InputChanges, PlayState, PlaybackController,
    SelectionIntent, SelectionScope, SelectionSet, ShiftClickBehavior,
};
use crate::model::{Marker, MarkerTrack, TrackFlags, TrackProperties, preview::KeyCollisionPolicy};
use crate::transaction::{HistoryStack, SelectionRemap};
use crate::view::{TrackFilter, ViewMode, YAxisMode};

fn press(key: TimelineKey, shift: bool) -> TimelineInput {
    TimelineInput::KeyDown {
        key,
        modifiers: Modifiers {
            shift,
            ..Default::default()
        },
    }
}
fn shift() -> Modifiers {
    Modifiers {
        shift: true,
        ..Default::default()
    }
}
fn pan() -> TimelineInput {
    TimelineInput::PointerDown {
        button: PointerButton::Middle,
        pointer_px: (20., 40.),
        modifiers: Modifiers::default(),
    }
}
fn wheel(modifiers: Modifiers) -> TimelineInput {
    TimelineInput::Wheel {
        delta_x: 0.,
        delta_y: 10.,
        pointer_px: (100., 40.),
        modifiers,
    }
}

#[test]
fn read_only_preserves_navigation_and_locked_selection_and_never_cancels_a_peer() {
    let mut doc = setup(101);
    let (track, [first, second]) = add_curve(&mut doc, None, [key(100, 1.), key(150, 2.)]);
    let clips = clip_track(&mut doc);
    let left = clip(&mut doc, clips, 80, 130);
    clip(&mut doc, clips, 130, 200);
    let mut view = session(1);
    let lease = begin(&mut view, &mut doc, (100., 40.));
    let cancelled = view
        .set_edit_policy(&mut doc, EditPolicy::ReadOnly)
        .unwrap();
    assert_eq!(cancelled.gesture, Some(GestureKind::MoveKeys));
    assert_eq!(cancelled.lease_event, Some(LeaseEvent::Cancelled(lease)));
    assert!(!view.has_active_mutation());
    assert_eq!(
        view.cancel_gesture(&mut doc).unwrap(),
        crate::interaction::GestureCancellation::default()
    );
    assert!(
        view.begin_breakdown_scrub(&mut doc, &[track], Tick(125), None)
            .is_err()
    );
    let mut peer = session(2);
    let lease = begin(&mut peer, &mut doc, (100., 40.));
    view.follow_active_preview = true;
    peer.handle_input(&mut doc, motion((110., 40.))).unwrap();
    let head = doc.history_head();
    let seq = doc.preview_seq();
    for (p, m) in [
        ((110., 40.), Modifiers::default()),
        ((100., 64.), Modifiers::default()),
        ((80., 64.), Modifiers::default()),
        ((130., 64.), shift()),
        (
            (100., 64.),
            Modifiers {
                alt: true,
                ..Default::default()
            },
        ),
    ] {
        let out = view.handle_input(&mut doc, down(p, m)).unwrap();
        assert!(!out.capture_active());
        assert!(out.lease_event.is_none());
        assert!(!view.has_active_mutation());
        assert!(
            view.handle_input(&mut doc, up(p))
                .unwrap()
                .nle_plan()
                .is_none()
        );
    }
    assert!(view.selection.clips.contains(&left));
    assert!(
        view.handle_input(&mut doc, press(TimelineKey::Delete, false))
            .unwrap()
            .nle_plan()
            .is_none()
    );
    assert!(
        !view
            .handle_input(&mut doc, pan())
            .unwrap()
            .changes
            .viewport_changed
    );
    assert_eq!(view.captured_button(), Some(PointerButton::Middle));
    assert_eq!(
        view.set_edit_policy(&mut doc, EditPolicy::ReadOnly)
            .unwrap()
            .gesture,
        None
    );
    assert!(
        view.handle_input(&mut doc, motion((10., 40.)))
            .unwrap()
            .changes
            .viewport_changed
    );
    let cancelled = view.cancel_gesture(&mut doc).unwrap();
    assert_eq!(cancelled.gesture, Some(GestureKind::Pan));
    assert_eq!(cancelled.lease_event, None);
    for modifiers in [
        shift(),
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
    ] {
        assert!(
            view.handle_input(&mut doc, wheel(modifiers))
                .unwrap()
                .changes
                .viewport_changed
        );
    }
    assert!(
        view.handle_input(&mut doc, down((50., 10.), Modifiers::default()))
            .unwrap()
            .changes
            .playhead_changed
    );
    assert_eq!(view.active_gesture(), Some(GestureKind::Scrub));
    view.handle_input(&mut doc, up((50., 10.))).unwrap();
    assert!(
        view.handle_input(&mut doc, press(TimelineKey::Space, false))
            .unwrap()
            .changes
            .playback_changed
    );
    assert!(
        view.handle_input(&mut doc, TimelineInput::TickDt(real(3)))
            .unwrap()
            .changes
            .playhead_changed
    );
    assert!(view.frame_all(&doc).unwrap());
    assert_eq!((doc.history_head(), doc.preview_seq()), (head, seq));
    doc.validate_lease(lease).unwrap();
    peer.cancel_gesture(&mut doc).unwrap();
    for id in [track, clips] {
        doc.set_track_properties(
            id,
            TrackProperties {
                flags: TrackFlags::LOCKED,
                ..Default::default()
            },
        )
        .unwrap();
    }
    view.viewport = viewport();
    view.playback_mut().stop_at(real(-100));
    view.handle_input(&mut doc, down((70., 30.), Modifiers::default()))
        .unwrap();
    let live = view.handle_input(&mut doc, motion((180., 74.))).unwrap();
    assert!(live.changes.selection_changed && live.changes.overlay_changed);
    assert_eq!(view.selection.keys, [(track, first), (track, second)]);
    assert!(view.selection.clips.contains(&left));
    let cancelled = view.cancel_gesture(&mut doc).unwrap();
    assert_eq!(cancelled.gesture, Some(GestureKind::Marquee));
    assert!(cancelled.selection_changed);
    assert_eq!(view.selection.keys, []);
}

#[test]
fn read_only_summary_cage_and_nonleased_clip_cancellation() {
    let mut doc = setup(102);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let (track, [a, b]) = add_curve(&mut doc, Some(group), [key(80, 0.), key(140, 0.)]);
    let row = clip_track(&mut doc);
    clip(&mut doc, row, 90, 160);
    clip(&mut doc, row, 160, 210);
    let mut view = session(1);
    view.shift_click_behavior = ShiftClickBehavior::Toggle;
    #[cfg(feature = "nle")]
    for (x, m, kind) in [
        (160., shift(), GestureKind::Roll),
        (90., Modifiers::default(), GestureKind::Trim),
        (120., Modifiers::default(), GestureKind::MoveClips),
        (
            120.,
            Modifiers {
                alt: true,
                ..Default::default()
            },
            GestureKind::Ripple,
        ),
    ] {
        view.set_edit_policy(&mut doc, EditPolicy::Editable)
            .unwrap();
        view.handle_input(&mut doc, down((x, 88.), m)).unwrap();
        assert_eq!(view.active_gesture(), Some(kind));
        let mut peer = session(2);
        let lease = begin(&mut peer, &mut doc, (80., 64.));
        let cancelled = view
            .set_edit_policy(&mut doc, EditPolicy::ReadOnly)
            .unwrap();
        assert_eq!(cancelled.gesture, Some(kind));
        assert_eq!(cancelled.lease_event, None);
        doc.validate_lease(lease).unwrap();
        peer.cancel_gesture(&mut doc).unwrap();
    }
    #[cfg(not(feature = "nle"))]
    view.set_edit_policy(&mut doc, EditPolicy::ReadOnly)
        .unwrap();
    view.toggle_collapsed(&doc, group).unwrap();
    view.handle_input(&mut doc, down((80., 40.), Modifiers::default()))
        .unwrap();
    assert_eq!(view.selection.primary_key(), Some((track, a)));
    assert!(!view.has_active_mutation());
    view.toggle_collapsed(&doc, group).unwrap();
    view.selection.keys.push((track, b));
    view.retime_cage_enabled = true;
    view.handle_input(&mut doc, down((140., 64.), Modifiers::default()))
        .unwrap();
    assert_eq!(view.active_gesture(), None);
    assert!(doc.preview().active_lease().is_none());
}

#[test]
fn exact_changes_on_repeated_rejected_controlled_and_external_edits() {
    let mut doc = setup(103);
    let (track, [a, b]) = add_curve(&mut doc, None, [key(80, 0.), key(140, 1.)]);
    let mut view = session(1);
    view.profile.drag_threshold_px = 0.;
    view.key_collision_policy = KeyCollisionPolicy::Reject;
    let start = view
        .handle_input(&mut doc, down((80., 40.), Modifiers::default()))
        .unwrap();
    assert_eq!(start.captured_button, Some(PointerButton::Primary));
    assert_eq!(
        start.changes,
        InputChanges {
            selection_changed: true,
            preview_changed: true,
            overlay_changed: true,
            ..Default::default()
        }
    );
    let alloc = allocation_counter::measure(|| {
        let live = view.handle_input(&mut doc, motion((100., 40.))).unwrap();
        assert_eq!(
            live.changes,
            InputChanges {
                preview_changed: true,
                overlay_changed: true,
                ..Default::default()
            }
        );
        for x in [100., 140., 100.] {
            let out = view.handle_input(&mut doc, motion((x, 40.))).unwrap();
            assert!(matches!(out.lease_event, Some(LeaseEvent::Updated(_))));
            assert!(out.changes.is_empty());
            assert!(out.capture_active());
        }
    });
    assert_eq!(alloc.bytes_total, 0);
    assert!(view.frame_selection(&doc).is_err());
    let end = view.handle_input(&mut doc, escape()).unwrap();
    assert!(!end.capture_active());
    assert!(end.changes.preview_changed);
    view.key_collision_policy = KeyCollisionPolicy::KeepExisting;
    begin(&mut view, &mut doc, (80., 40.));
    let mut out = view.handle_input(&mut doc, up((140., 40.))).unwrap();
    assert_eq!(
        out.changes,
        InputChanges {
            preview_changed: true,
            overlay_changed: true,
            ..Default::default()
        }
    );
    assert!(out.commit_proposal().is_some());
    assert_eq!(view.selection.primary_key(), Some((track, a)));
    let mut history = HistoryStack::default();
    view.apply_input_outcome(&mut doc, &mut history, &mut out)
        .unwrap()
        .unwrap();
    assert!(out.changes.document_changed && out.changes.selection_changed);
    assert_eq!(view.selection.primary_key(), Some((track, b)));
    begin(&mut view, &mut doc, (140., 40.));
    doc.remove_track(track).unwrap();
    let sync = view
        .handle_input(&mut doc, TimelineInput::TickDt(real(0)))
        .unwrap();
    assert!(!sync.capture_active());
    assert_eq!(
        sync.changes,
        InputChanges {
            selection_changed: true,
            overlay_changed: true,
            ..Default::default()
        }
    );
    assert!(matches!(sync.lease_event, Some(LeaseEvent::Cancelled(_))));
}

#[test]
fn marquee_reports_real_changes_and_reuses_all_live_storage() {
    let mut doc = setup(104);
    let (track, [a, b]) = add_curve(&mut doc, None, [key(80, 0.), key(140, 1.)]);
    let mut view = session(1);
    view.selection.keys.push((track, a));
    view.handle_input(&mut doc, down((60., 32.), shift()))
        .unwrap();
    assert_eq!(view.active_gesture(), Some(GestureKind::Marquee));
    let alloc = allocation_counter::measure(|| {
        for (x, selection, overlay) in [
            (100., false, true),
            (150., true, true),
            (150., false, false),
            (151., false, true),
            (120., true, true),
        ] {
            let out = view.handle_input(&mut doc, motion((x, 47.))).unwrap();
            assert_eq!(
                out.changes,
                InputChanges {
                    selection_changed: selection,
                    overlay_changed: overlay,
                    ..Default::default()
                }
            );
        }
    });
    assert_eq!(alloc.bytes_total, 0);
    assert!(!view.selection.keys.contains(&(track, b)));
    let end = view
        .handle_input(&mut doc, TimelineInput::WindowBlur)
        .unwrap();
    assert!(!end.changes.selection_changed && !end.capture_active());
}

#[test]
fn filtered_drag_and_cage_transform_only_the_visible_hard_selection() {
    let mut doc = setup(105);
    let (track, [a, b]) = add_curve(&mut doc, None, [key(80, 0.), key(140, 1.)]);
    let (other, [c]) = add_curve(&mut doc, None, [key(300, 0.)]);
    doc.set_track_properties(
        track,
        TrackProperties {
            name: "keep".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let mut view = session(1);
    view.selection
        .keys
        .extend([(track, a), (track, b), (other, c)]);
    view.set_track_filter(
        &doc,
        TrackFilter {
            name_query: "keep".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        view.curve_selection(&doc, SelectionScope::AllSelected)
            .len(),
        3
    );
    assert_eq!(
        view.curve_selection(&doc, SelectionScope::VisibleEditable),
        [(track, a), (track, b)]
    );
    let mut out = Vec::with_capacity(3);
    let allocations = allocation_counter::measure(|| {
        view.curve_selection_into(&doc, SelectionScope::AllSelected, &mut out);
        assert_eq!(out.len(), 3);
        view.curve_selection_into(&doc, SelectionScope::VisibleEditable, &mut out);
        assert_eq!(out, [(track, a), (track, b)]);
    });
    assert_eq!(allocations.bytes_total, 0);
    for cage in [false, true] {
        view.retime_cage_enabled = cage;
        view.sync_document(&mut doc).unwrap();
        if cage {
            let bounds = view.overlay_input().retime_cage.unwrap();
            assert_eq!((bounds.min_tick, bounds.max_tick), (Tick(80), Tick(140)));
        }
        begin(&mut view, &mut doc, (140., 40.));
        assert_eq!(
            view.active_gesture(),
            Some(if cage {
                GestureKind::RetimeCage
            } else {
                GestureKind::MoveKeys
            })
        );
        let out = view.handle_input(&mut doc, up((160., 40.))).unwrap();
        let proposal = out.commit_proposal().unwrap();
        assert_eq!(proposal.curves.len(), 1);
        assert_eq!(proposal.curves[0].track, track);
        assert_eq!(proposal.curves[0].keys[1].1.tick, Tick(160));
    }
}

#[test]
fn hover_only_tangent_selects_parent_and_obeys_shift_and_read_only() {
    let mut doc = setup(106);
    let tangent = KeyTangent {
        in_dt: -10.,
        in_dv: -0.5,
        out_dt: 10.,
        out_dv: 0.5,
        tangent_mode: TangentMode::Free,
        interpolation: Interpolation::CubicBezier,
    };
    let (track, [a, b, _]) = add_curve(
        &mut doc,
        None,
        [
            key(60, 0.),
            CurveKey::new(Tick(100), 2., tangent),
            key(140, 4.),
        ],
    );
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Normalized,
    };
    let handle = (110., 122.5);
    let hover = view.handle_input(&mut doc, motion((100., 154.))).unwrap();
    assert!(hover.changes.overlay_changed);
    assert!(
        view.handle_input(&mut doc, motion((100., 154.)))
            .unwrap()
            .changes
            .is_empty()
    );
    begin(&mut view, &mut doc, handle);
    assert_eq!(view.selection.primary_key(), Some((track, b)));
    assert_eq!(view.active_gesture(), Some(GestureKind::Tangent));
    view.cancel_gesture(&mut doc).unwrap();
    view.selection
        .select_key(track, a, SelectionIntent::Replace);
    view.handle_input(&mut doc, down(handle, shift())).unwrap();
    assert_eq!(view.selection.len(), 2);
    assert!(view.has_active_mutation());
    view.cancel_gesture(&mut doc).unwrap();
    begin(&mut view, &mut doc, handle);
    assert_eq!(view.selection.len(), 2);
    view.cancel_gesture(&mut doc).unwrap();
    view.shift_click_behavior = ShiftClickBehavior::Toggle;
    view.handle_input(&mut doc, down(handle, shift())).unwrap();
    assert_eq!(view.selection.keys, [(track, a)]);
    assert!(!view.has_active_mutation());
    view.set_edit_policy(&mut doc, EditPolicy::ReadOnly)
        .unwrap();
    view.handle_input(&mut doc, down(handle, Modifiers::default()))
        .unwrap();
    assert_eq!(view.selection.keys, [(track, b)]);
    assert!(doc.preview().active_lease().is_none());
}

#[test]
fn framing_is_atomic_and_disambiguates_unchanged_selection_from_no_selection() {
    let mut doc = setup(107);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let (child, [a]) = add_curve(&mut doc, Some(group), [key(300, 1.)]);
    let (shown, _) = add_curve(&mut doc, None, [key(100, 0.), key(140, 0.)]);
    doc.set_track_properties(
        shown,
        TrackProperties {
            name: "shown".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let (hidden, _) = add_curve(&mut doc, None, [key(900, 0.)]);
    doc.set_track_properties(
        hidden,
        TrackProperties {
            flags: TrackFlags::HIDDEN,
            ..Default::default()
        },
    )
    .unwrap();
    let mut view = session(1);
    view.toggle_collapsed(&doc, group).unwrap();
    view.track_filter.name_query = "shown".into();
    assert!(!view.frame_selection(&doc).unwrap());
    view.selection.keys.push((child, a));
    let alloc = allocation_counter::measure(|| {
        assert!(view.frame_visible(&doc).unwrap());
        assert_eq!(view.viewport.time_spanned, 50.);
        assert!(view.frame_all(&doc).unwrap());
        assert_eq!(view.viewport.time_spanned, 250.);
        assert!(view.frame_selection(&doc).unwrap());
        assert_eq!(view.viewport.time_spanned, 1.25);
        assert!(!view.frame_selection(&doc).unwrap());
    });
    assert_eq!(alloc.bytes_total, 0);
    for (policy, modifier, expected) in [
        (FrameKeyBehavior::AllThenShiftSelection, false, 250.),
        (FrameKeyBehavior::AllThenShiftSelection, true, 1.25),
        (FrameKeyBehavior::SelectionOrAllThenShiftAll, false, 1.25),
        (FrameKeyBehavior::SelectionOrAllThenShiftAll, true, 250.),
    ] {
        view.frame_key_behavior = policy;
        view.handle_input(&mut doc, press(TimelineKey::KeyF, modifier))
            .unwrap();
        assert_eq!(view.viewport.time_spanned, expected);
    }
    view.selection.clear();
    view.frame_visible(&doc).unwrap();
    view.handle_input(&mut doc, press(TimelineKey::KeyF, false))
        .unwrap();
    assert_eq!(view.viewport.time_spanned, 250.);
    add_curve(&mut doc, None, [key(i64::MAX, 0.)]);
    assert!(view.frame_all(&doc).unwrap());
    let old = view.viewport;
    add_curve(&mut doc, None, [key(i64::MIN, 0.)]);
    assert!(view.frame_all(&doc).is_err());
    assert_eq!(view.viewport, old);
}

#[test]
fn selection_primaries_survive_merges_and_pruning_and_ripple_tracks_follow_edits() {
    use SelectionIntent::{Extend, Replace, Toggle};
    let mut doc = setup(108);
    let (track, [a, b, c]) = add_curve(&mut doc, None, [key(80, 0.), key(140, 1.), key(180, 0.)]);
    let row = clip_track(&mut doc);
    let item = clip(&mut doc, row, 10, 40);
    let markers = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let mark = doc
        .add_marker(
            markers,
            Marker::new(range(40, 40), PayloadId(0), "m".into()),
        )
        .unwrap();
    let mut set = SelectionSet::default();
    assert!(set.is_empty());
    assert!(set.select_track(track, Replace));
    assert!(!set.select_track(track, Replace));
    assert!(set.select_clip(item, Extend));
    assert!(set.select_marker(mark, Extend));
    assert_eq!(set.primary_track(), Some(track));
    assert_eq!(set.primary_clip(), Some(item));
    assert!(set.select_clip(item, Toggle));
    assert!(set.select_clip(item, Toggle));
    for id in [a, c, b] {
        assert!(set.select_key(track, id, Extend));
    }
    let remap = SelectionRemap {
        replaced_keys: vec![(track, b, a)],
        initiating_view: vec![(track, a, b)],
    };
    assert!(set.apply_remap(&remap, false));
    assert_eq!(set.primary_key(), Some((track, a)));
    assert!(!set.apply_remap(&remap, false));
    assert!(set.apply_remap(&remap, true));
    assert_eq!(set.primary_key(), Some((track, b)));
    assert!(!set.prune_stale(&doc));
    let mut view = session(1);
    view.sync_document(&mut doc).unwrap();
    view.ripple_tracks.extend([track, row, markers]);
    view.sync_document(&mut doc).unwrap();
    assert_eq!(view.ripple_tracks, [row, markers]);
    doc.remove_clip(row, item).unwrap();
    doc.remove_track(row).unwrap();
    assert!(set.prune_stale(&doc));
    assert_eq!(set.primary_key(), Some((track, b)));
    view.sync_document(&mut doc).unwrap();
    assert_eq!(view.ripple_tracks, [markers]);
    assert!(set.clear());
    assert!(!set.clear());
}

#[test]
fn transport_preserves_initial_dispatch_and_distinguishes_full_laps() {
    let mut transport = PlaybackController::default();
    transport.stop_at(real(20));
    transport.set_loop_range(Some(range(20, 60)));
    transport.play();
    for dt in [-1., f64::NAN, f64::INFINITY] {
        assert!(transport.step_seconds(dt, 40).is_err());
    }
    assert!(transport.step_seconds(1., 0).is_err());
    assert!(transport.step_seconds(0., 40).unwrap().include_start_closed);
    assert_eq!(transport.step_seconds(0.5, 40).unwrap().delta, real(20));
    transport.pause();
    assert_eq!(transport.state(), PlayState::Paused);
    transport.toggle();
    let mut doc = setup(109);
    let mut view = session(1);
    view.playback_mut()
        .adopt_state_preserving_revisions(&transport);
    let out = view
        .handle_input(&mut doc, TimelineInput::TickDt(real(40)))
        .unwrap();
    assert!(out.changes.is_empty());
    assert_eq!(out.playback_interval.unwrap().delta, real(40));
    let mut changes = view
        .handle_input(&mut doc, TimelineInput::TickDt(real(1)))
        .unwrap()
        .changes;
    changes.or_assign(
        view.handle_input(&mut doc, press(TimelineKey::Space, false))
            .unwrap()
            .changes,
    );
    assert_eq!(
        changes,
        InputChanges {
            playhead_changed: true,
            playback_changed: true,
            ..Default::default()
        }
    );
}

#[test]
fn cage_move_excludes_soft_neighbors_outside_the_box() {
    let mut doc = setup(114);
    let (track, [a, b, _]) = add_curve(&mut doc, None, [key(80, 0.), key(140, 1.), key(150, 1.)]);
    let mut view = session(1);
    view.retime_cage_enabled = true;
    view.selection.keys.extend([(track, a), (track, b)]);
    view.soft_selection.enabled = true;
    view.soft_selection.radius_ticks = 40;
    begin(&mut view, &mut doc, (110., 40.));
    assert_eq!(view.active_gesture(), Some(GestureKind::RetimeCage));
    view.handle_input(&mut doc, motion((100., 40.))).unwrap();
    assert_eq!(
        times(&doc, track, view.read_view()),
        [Tick(70), Tick(130), Tick(150)]
    );
    let bounds = view.overlay_input().retime_cage.unwrap();
    assert_eq!((bounds.min_tick, bounds.max_tick), (Tick(70), Tick(130)));
}

#[test]
fn clamped_tangent_proposal_neither_publishes_nor_reports_a_preview_update() {
    let mut doc = setup(115);
    let tangent = KeyTangent {
        out_dt: 10.,
        out_dv: 0.5,
        tangent_mode: TangentMode::Vector,
        interpolation: Interpolation::CubicBezier,
        ..KeyTangent::default()
    };
    let (track, [_, b, _]) = add_curve(
        &mut doc,
        None,
        [
            key(60, 0.),
            CurveKey::new(Tick(100), 2., tangent),
            key(140, 4.),
        ],
    );
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Normalized,
    };
    view.selection.keys.push((track, b));
    begin(&mut view, &mut doc, (110., 122.5));
    let head = doc.history_head();
    let update = view.handle_input(&mut doc, motion((110., 96.))).unwrap();
    assert!(!update.changes.preview_changed);
    let mut out = view.handle_input(&mut doc, up((110., 96.))).unwrap();
    assert!(out.commit_proposal().is_some());
    let mut history = HistoryStack::default();
    assert!(
        view.apply_input_outcome(&mut doc, &mut history, &mut out)
            .unwrap()
            .is_none()
    );
    assert!(!out.changes.document_changed && !out.changes.selection_changed);
    assert_eq!(history.undo_len(), 0);
    assert_eq!(doc.history_head(), head);
}

#[test]
fn policy_interrupts_breakdown_and_blocks_a_pending_controlled_publication() {
    let mut doc = setup(116);
    let (track, _) = add_curve(&mut doc, None, [key(80, 0.), key(140, 1.)]);
    let mut view = session(1);
    let lease = view
        .begin_breakdown_scrub(&mut doc, &[track], Tick(100), None)
        .unwrap();
    assert_eq!(view.active_gesture(), Some(GestureKind::Breakdown));
    assert_eq!(view.captured_button(), None);
    assert!(view.has_active_mutation());
    let cancelled = view
        .set_edit_policy(&mut doc, EditPolicy::ReadOnly)
        .unwrap();
    assert_eq!(cancelled.lease_event, Some(LeaseEvent::Cancelled(lease)));
    view.set_edit_policy(&mut doc, EditPolicy::Editable)
        .unwrap();
    begin(&mut view, &mut doc, (80., 40.));
    let mut out = view.handle_input(&mut doc, up((90., 40.))).unwrap();
    view.set_edit_policy(&mut doc, EditPolicy::ReadOnly)
        .unwrap();
    let mut history = HistoryStack::default();
    assert!(
        view.apply_input_outcome(&mut doc, &mut history, &mut out)
            .is_err()
    );
    assert!(out.commit_proposal().is_some());
    assert!(!out.changes.document_changed);
}

#[test]
fn rejected_begins_preserve_selection_and_its_revision() {
    use crate::nle::PlanError;
    let mut doc = setup(131);
    let (track, [a, _]) = add_curve(&mut doc, None, [key(80, 1.), key(140, 2.)]);
    let row = clip_track(&mut doc);
    clip(&mut doc, row, 80, 160);
    let mut view = session(1);
    view.sync_document(&mut doc).unwrap();
    view.selection.keys.push((track, a));
    let lease = doc
        .begin_lease(SessionId(2), &[track], KeyCollisionPolicy::Reject)
        .unwrap();
    view.profile.drag_threshold_px = 0.;
    let old = view.revisions();
    assert!(matches!(
        view.handle_input(&mut doc, down((140., 40.), Modifiers::default())),
        Err(PlanError::Core(crate::CoreError::LeaseAlreadyActive))
    ));
    #[cfg(feature = "nle")]
    assert!(matches!(
        view.handle_input(&mut doc, down((80., 64.), shift())),
        Err(PlanError::Blocked(
            crate::ConstraintBlocker::RollNotAdjacent
        ))
    ));
    assert_eq!(view.revisions().selection, old.selection);
    assert_eq!(view.selection.keys, [(track, a)]);
    assert_eq!(view.selection.clips.len(), 0);
    assert_eq!(view.active_gesture(), None);
    doc.validate_lease(lease).unwrap();
}

#[test]
fn deferred_merge_restores_unpruned_marquee_before_remapping() {
    let mut doc = setup(132);
    let (track, [a, b]) = add_curve(&mut doc, None, [key(80, 1.), key(140, 2.)]);
    let mut view = session(1);
    view.key_collision_policy = KeyCollisionPolicy::KeepExisting;
    begin(&mut view, &mut doc, (80., 40.));
    let mut out = view.handle_input(&mut doc, up((140., 40.))).unwrap();
    assert_eq!(view.selection.keys, [(track, a)]);
    view.handle_input(&mut doc, down((200., 32.), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((240., 47.))).unwrap();
    assert_eq!(view.active_gesture(), Some(GestureKind::Marquee));
    assert!(view.selection.is_empty());
    out.changes = InputChanges::default();
    view.apply_input_outcome(&mut doc, &mut HistoryStack::default(), &mut out)
        .unwrap()
        .unwrap();
    assert_eq!(view.selection.keys, [(track, b)]);
    assert_eq!(view.active_gesture(), None);
    assert!(out.changes.selection_changed && out.changes.document_changed);
    assert!(!out.changes.preview_changed);
}

#[test]
fn toggle_click_passes_through_cage_to_selected_key() {
    let mut doc = setup(133);
    let (track, [a, b, c]) = add_curve(&mut doc, None, [key(80, 0.), key(110, 1.), key(140, 2.)]);
    for mods in [
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
        shift(),
    ] {
        let mut view = session(1);
        view.retime_cage_enabled = true;
        view.shift_click_behavior = ShiftClickBehavior::Toggle;
        view.selection
            .keys
            .extend([(track, a), (track, b), (track, c)]);
        assert!(matches!(
            view.hit_test(&doc, (110., 40.)),
            crate::interaction::HitTarget::RetimeCageHandle { .. }
        ));
        let out = view
            .handle_input(&mut doc, down((110., 40.), mods))
            .unwrap();
        assert!(out.changes.selection_changed && !out.capture_active());
        assert_eq!(view.selection.keys, [(track, a), (track, c)]);
        assert!(doc.active_preview_stamp().is_none());
    }
}

#[test]
fn framing_shifts_padding_inside_both_tick_extremes() {
    for (lo, hi) in [
        (i64::MIN, i64::MIN + 99),
        (i64::MAX - 100, i64::MAX - 1),
        (i64::MAX, i64::MAX),
        (0, i64::MAX),
        (i64::MIN, -1),
    ] {
        let mut doc = setup(134);
        add_curve(&mut doc, None, [key(lo, 0.)]);
        add_curve(&mut doc, None, [key(hi, 1.)]);
        let mut view = session(1);
        assert!(view.frame_all(&doc).unwrap());
        assert!(view.viewport.time_min <= real(lo));
        assert!(view.viewport.time_max().unwrap() >= real(hi));
        assert_eq!(
            view.viewport.x_to_tick_real(400.).unwrap(),
            view.viewport.time_max().unwrap()
        );
        assert!(!view.frame_all(&doc).unwrap());
    }
}

#[test]
fn visibility_survives_aggregation_and_pruning_without_scroll() {
    let mut doc = setup(135);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let mut view = session(1);
    view.sync_document(&mut doc).unwrap();
    view.toggle_collapsed(&doc, group).unwrap();
    doc.remove_track(group).unwrap();
    let out = view
        .handle_input(&mut doc, TimelineInput::TickDt(real(0)))
        .unwrap();
    assert!(out.changes.visibility_changed && !out.changes.viewport_changed);
    let mut changes = InputChanges::default();
    changes.or_assign(out.changes);
    assert!(!changes.is_empty() && changes.visibility_changed);
}

#[test]
fn deferred_publication_reports_the_loss_of_a_peer_preview() {
    let mut doc = setup(136);
    let (track, _) = add_curve(&mut doc, None, [key(80, 1.)]);
    let mut view = session(1);
    begin(&mut view, &mut doc, (80., 40.));
    let mut out = view.handle_input(&mut doc, up((90., 40.))).unwrap();
    out.changes = InputChanges::default();
    let peer = doc
        .begin_lease(SessionId(2), &[track], KeyCollisionPolicy::Reject)
        .unwrap();
    view.apply_input_outcome(&mut doc, &mut HistoryStack::default(), &mut out)
        .unwrap()
        .unwrap();
    assert!(out.changes.document_changed && out.changes.preview_changed);
    assert!(doc.validate_lease(peer).is_err());
}

#[test]
fn history_and_clipboard_alone_do_not_enable_editing() {
    use crate::EditCapabilities as Caps;
    let mut doc = setup(642);
    let mut view = session(1);
    let caps = Caps::read_only() | Caps::HISTORY | Caps::CLIPBOARD;
    view.set_edit_capabilities(&mut doc, caps).unwrap();
    assert_eq!(view.edit_policy(), EditPolicy::ReadOnly);
    for edit in [
        Caps::KEY_EDIT,
        Caps::TANGENT_EDIT,
        Caps::MARKER_EDIT,
        Caps::CLIP_EDIT,
        Caps::HIERARCHY,
        Caps::TRACK_PROPERTIES,
    ] {
        assert_eq!(
            EditPolicy::from_capabilities(caps | edit),
            EditPolicy::Editable
        );
    }
}

#[test]
fn large_warmed_curve_selection_retains_track_and_intra_track_order() {
    let mut doc = setup(643);
    let mut view = session(1);
    let mut curve = CurveTrack::default();
    let keys: Vec<_> = (0..512)
        .map(|i| curve.insert_key(key(i, 1.)).unwrap())
        .collect();
    let a = doc
        .add_track(None, TrackKind::Curve(curve.clone()))
        .unwrap();
    let b = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    for &id in keys.iter().rev() {
        view.selection.keys.extend([(b, id), (a, id)]);
    }
    let mut out = Vec::new();
    let mut collect = || view.curve_selection_into(&doc, SelectionScope::VisibleEditable, &mut out);
    collect();
    assert_eq!(allocation_counter::measure(collect).bytes_total, 0);
    assert_eq!(out.len(), 1024);
    for (track, chunk) in [a, b].into_iter().zip(out.as_chunks::<512>().0) {
        assert!(
            chunk
                .iter()
                .copied()
                .eq(keys.iter().rev().map(|&id| (track, id)))
        );
    }
}
