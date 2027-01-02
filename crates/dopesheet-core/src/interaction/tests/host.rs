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
        granularity: crate::WheelGranularity::Pixel,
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
    for (x, tool, m, kind) in [
        (
            160.,
            crate::interaction::EditToolMode::Roll,
            Modifiers::default(),
            GestureKind::Roll,
        ),
        (
            90.,
            crate::interaction::EditToolMode::Select,
            Modifiers::default(),
            GestureKind::Trim,
        ),
        (
            120.,
            crate::interaction::EditToolMode::Select,
            Modifiers::default(),
            GestureKind::MoveClips,
        ),
        (
            120.,
            crate::interaction::EditToolMode::Ripple,
            Modifiers::default(),
            GestureKind::Ripple,
        ),
    ] {
        view.tool_mode = tool;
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
    view.profile.drag_threshold_px = 0.0;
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
        flags: crate::curve::TangentFlags::WEIGHTED,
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
    view.handle_input(&mut doc, motion((100., 154.))).unwrap();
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
    view.handle_input(&mut doc, motion((100., 154.))).unwrap();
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
        for _ in 0..120 {
            if !view.is_viewport_animating() {
                break;
            }
            view.advance_view(&mut doc, 0.05).unwrap();
        }
        assert!(!view.is_viewport_animating());
        assert_eq!(view.viewport.time_spanned, expected);
    }
    view.selection.clear();
    view.frame_visible(&doc).unwrap();
    view.handle_input(&mut doc, press(TimelineKey::KeyF, false))
        .unwrap();
    for _ in 0..120 {
        if !view.is_viewport_animating() {
            break;
        }
        view.advance_view(&mut doc, 0.05).unwrap();
    }
    assert!(!view.is_viewport_animating());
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
        ..SelectionRemap::default()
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
    let third = 40.0 / 3.0;
    let tangent = KeyTangent {
        in_dt: -third,
        in_dv: 0.0,
        out_dt: third,
        out_dv: 0.0,
        tangent_mode: TangentMode::Free,
        interpolation: Interpolation::CubicBezier,
        flags: crate::curve::TangentFlags::empty(),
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
    let handle_x = (100.0 + third) as f32;
    let handle_y = 148.0_f32;
    begin(&mut view, &mut doc, (handle_x, handle_y));
    let head = doc.history_head();
    let update = view
        .handle_input(&mut doc, motion((handle_x + 12.0, handle_y)))
        .unwrap();
    assert!(!update.changes.preview_changed);
    let mut out = view
        .handle_input(&mut doc, up((handle_x + 12.0, handle_y)))
        .unwrap();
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
    {
        view.tool_mode = crate::interaction::EditToolMode::Roll;
        assert!(matches!(
            view.handle_input(&mut doc, down((80., 64.), Modifiers::default())),
            Err(PlanError::Blocked(
                crate::ConstraintBlocker::RollNotAdjacent
            ))
        ));
    }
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

#[test]
fn wave2_ruler_only_default_allows_key_on_playhead() {
    use crate::interaction::{HitTarget, PlayheadHitMode};
    let mut doc = setup(650);
    let (track, [a]) = add_curve(&mut doc, None, [key(80, 0.5)]);
    let mut view = session(1);
    assert_eq!(view.profile.playhead_hit_mode, PlayheadHitMode::RulerOnly);
    view.playback_mut().seek(real(80));
    assert!(matches!(
        view.hit_test(&doc, (80., 40.)),
        HitTarget::Key { track: t, keys } if t == track && keys.primary == a
    ));
    assert_eq!(view.hit_test(&doc, (80., 10.)), HitTarget::Playhead);
}

#[test]
fn wave2_narrow_clip_and_marker_protected_body() {
    use crate::interaction::HitTarget;
    let mut doc = setup(651);
    #[cfg(feature = "nle")]
    {
        let clips = clip_track(&mut doc);
        let narrow = clip(&mut doc, clips, 100, 108);
        let view = session(1);
        // Width 8px -> effective_edge = min(5.0, 8.0 * 0.25) = 2.0px -> central [102, 106] is protected body.
        assert_eq!(
            view.hit_test(&doc, (104., 40.)),
            HitTarget::ClipBody {
                track: clips,
                clip: narrow
            }
        );
        assert!(matches!(
            view.hit_test(&doc, (100.5, 40.)),
            HitTarget::ClipEdge {
                track,
                clip,
                edge: crate::interaction::ClipEdge::Start
            } if track == clips && clip == narrow
        ));
    }
    let mt = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let m = doc
        .add_marker(mt, Marker::new(range(200, 208), PayloadId(1), "n".into()))
        .unwrap();
    let view = session(1);
    let y = if cfg!(feature = "nle") { 64. } else { 40. };
    assert_eq!(
        view.hit_test(&doc, (204., y)),
        HitTarget::Marker {
            track: mt,
            marker: m
        }
    );
}

#[test]
fn wave2_pending_alt_click_column_select_vs_alt_drag_duplicate_and_source_protection() {
    use crate::view::{TimelineViewSnapshot, update_view_snapshot};
    let mut doc = setup(652);
    let (t1, [k1, k1b]) = add_curve(&mut doc, None, [key(80, 1.0), key(140, 2.0)]);
    let (t2, [k2]) = add_curve(&mut doc, None, [key(80, -1.0)]);
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    let mut view = session(1);
    let mut history = HistoryStack::default();

    // 1. Alt+Click (release within < 4px) selects the entire key column at Tick(80) without mutating.
    view.handle_input(&mut doc, down((80., 40.), alt)).unwrap();
    assert_eq!(view.active_gesture(), Some(GestureKind::DuplicateKeys));
    assert!(doc.preview().active_lease().is_none());
    let click_up = view
        .handle_input_uncontrolled(
            &mut doc,
            &mut history,
            TimelineInput::PointerUp {
                button: PointerButton::Primary,
                pointer_px: (81., 40.),
                modifiers: alt,
            },
        )
        .unwrap();
    assert!(click_up.committed.is_none());
    assert!(view.selection.keys.contains(&(t1, k1)));
    assert!(view.selection.keys.contains(&(t2, k2)));
    assert!(!view.selection.keys.contains(&(t1, k1b)));
    assert_eq!(doc.curve_track(t1).unwrap().times().len(), 2);

    // 2. Alt+Drag (>= 4px) enters overlay DuplicateKeys without mutating the document, projects ghosts,
    //    and Esc leaves all source keys completely untouched.
    view.handle_input(&mut doc, down((80., 40.), alt)).unwrap();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (110., 40.),
            modifiers: alt,
        },
    )
    .unwrap();
    assert!(doc.preview().active_lease().is_none());
    assert_eq!(doc.curve_track(t1).unwrap().times().len(), 2);
    let mut snap = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut snap).unwrap();
    assert_eq!(snap.ghost_keys.len(), 2);
    assert!(
        snap.ghost_keys
            .iter()
            .all(|g| (g.x_px - 110.0).abs() < 1e-3)
    );
    // Zero-alloc steady-state duplicate drag updates.
    let alloc = allocation_counter::measure(|| {
        for x in [115., 120., 125.] {
            view.handle_input(
                &mut doc,
                TimelineInput::PointerMove {
                    pointer_px: (x, 40.),
                    modifiers: alt,
                },
            )
            .unwrap();
        }
    });
    assert_eq!(alloc.bytes_total, 0);
    // Cancel leaves sources intact.
    view.handle_input(&mut doc, escape()).unwrap();
    assert_eq!(doc.curve_track(t1).unwrap().times(), [Tick(80), Tick(140)]);
    assert_eq!(doc.curve_track(t2).unwrap().times(), [Tick(80)]);

    // 3. Alt+Drag release commits one atomic EditDelta, preserving original sources.
    view.selection.keys = vec![(t1, k1), (t1, k1b)];
    view.handle_input(&mut doc, down((80., 40.), alt)).unwrap();
    // Move by +60 ticks so copy of k1 (80+60=140) collides with source k1b (140):
    // source k1b must be protected, while copy of k1b lands at 200.
    let res = view
        .handle_input_uncontrolled(
            &mut doc,
            &mut history,
            TimelineInput::PointerUp {
                button: PointerButton::Primary,
                pointer_px: (140., 40.),
                modifiers: alt,
            },
        )
        .unwrap();
    assert!(res.committed.is_some());
    assert_eq!(
        doc.curve_track(t1).unwrap().times(),
        [Tick(80), Tick(140), Tick(200)]
    );
    // Source k1b at Tick(140) kept its original value 2.0 (was NOT overwritten by k1's 1.0!).
    assert_eq!(doc.curve_track(t1).unwrap().key(k1b).unwrap().value, 2.0);
    history.undo(&mut doc).unwrap();
    assert_eq!(doc.curve_track(t1).unwrap().times(), [Tick(80), Tick(140)]);
}

#[test]
fn wave2_modified_escape_cancels_unconditionally() {
    let mut doc = setup(653);
    let (_t, _) = add_curve(&mut doc, None, [key(80, 0.0), key(160, 1.0)]);
    let mut view = session(1);
    for mods in [
        Modifiers {
            shift: true,
            ..Default::default()
        },
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
        Modifiers {
            alt: true,
            ..Default::default()
        },
        Modifiers {
            shift: true,
            ctrl: true,
            alt: true,
            ..Default::default()
        },
    ] {
        view.handle_input(&mut doc, down((80., 40.), Modifiers::default()))
            .unwrap();
        view.handle_input(&mut doc, motion((100., 40.))).unwrap();
        assert!(view.has_active_mutation());
        let out = view
            .handle_input(
                &mut doc,
                TimelineInput::KeyDown {
                    key: TimelineKey::Escape,
                    modifiers: mods,
                },
            )
            .unwrap();
        assert!(out.consumed);
        assert_eq!(view.active_gesture(), None);
        assert!(doc.preview().active_lease().is_none());
    }
}

#[test]
fn wave2_double_click_bezier_segment_preserves_shape_and_skips_linear_or_modified() {
    use crate::eval::evaluate_curve_at;
    let mut doc = setup(654);
    let mut left = key(60, 0.0);
    left.tangent = KeyTangent {
        interpolation: Interpolation::CubicBezier,
        tangent_mode: TangentMode::Free,
        out_dt: 30.0,
        out_dv: 1.5,
        ..Default::default()
    };
    let mut right = key(180, 2.0);
    right.tangent = KeyTangent {
        interpolation: Interpolation::CubicBezier,
        tangent_mode: TangentMode::Free,
        in_dt: -30.0,
        in_dv: -0.5,
        ..Default::default()
    };
    let (track, _) = add_curve(&mut doc, None, [left, right]);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    let before: Vec<f64> = (60..=180)
        .step_by(5)
        .map(|t| evaluate_curve_at(&doc, track, real(t), None).unwrap())
        .collect();
    let mid_val = evaluate_curve_at(&doc, track, real(120), None).unwrap();
    let pane = view.viewport.pane_y_ranges().graph.unwrap();
    let norm =
        (mid_val - view.viewport.value_min) / (view.viewport.value_max - view.viewport.value_min);
    let mid_y = f64::from(pane.1) - norm * f64::from(pane.1 - pane.0);
    let mut history = HistoryStack::default();
    let out = view
        .handle_input_uncontrolled(
            &mut doc,
            &mut history,
            TimelineInput::PointerDoubleClick {
                button: PointerButton::Primary,
                pointer_px: (120.0, mid_y as f32),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    assert!(out.consumed && out.committed.is_some());
    assert_eq!(
        doc.curve_track(track).unwrap().times(),
        [Tick(60), Tick(120), Tick(180)]
    );
    for (i, t) in (60..=180).step_by(5).enumerate() {
        let after = evaluate_curve_at(&doc, track, real(t), None).unwrap();
        assert!(
            (after - before[i]).abs() < 1e-6,
            "shape drift at tick {t}: before={} after={after}",
            before[i]
        );
    }

    // Linear span must NOT trigger CurveSegment double-click insert.
    let (lin, _) = add_curve(&mut doc, None, [key(220, 0.0), key(320, 0.0)]);
    let zero_norm =
        (0.0 - view.viewport.value_min) / (view.viewport.value_max - view.viewport.value_min);
    let zero_y = (f64::from(pane.1) - zero_norm * f64::from(pane.1 - pane.0)) as f32;
    let lin_out = view
        .handle_input_uncontrolled(
            &mut doc,
            &mut history,
            TimelineInput::PointerDoubleClick {
                button: PointerButton::Primary,
                pointer_px: (270.0, zero_y),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    assert!(lin_out.committed.is_none());
    assert_eq!(doc.curve_track(lin).unwrap().times().len(), 2);
}

#[test]
fn wave2_retime_pivot_center_and_playhead() {
    use crate::interaction::RetimePivotMode;
    let mut doc = setup(655);
    let (track, [a, b]) = add_curve(&mut doc, None, [key(100, 0.0), key(200, 1.0)]);
    let mut view = session(1);
    view.retime_cage_enabled = true;
    view.selection.keys = vec![(track, a), (track, b)];

    // SelectionCenter: center = 150. Dragging Right edge (200 -> 250) doubles half-span -> [50, 250].
    view.retime_pivot_mode = RetimePivotMode::SelectionCenter;
    view.handle_input(&mut doc, down((200., 40.), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((250., 40.))).unwrap();
    let times_center = times(&doc, track, ReadView::ActivePreview);
    assert_eq!(times_center, [Tick(50), Tick(250)]);
    view.cancel_gesture(&mut doc).unwrap();

    // Playhead: playhead = 100. Dragging Right edge (200 -> 250) scales around 100 -> [100, 250].
    view.retime_pivot_mode = RetimePivotMode::Playhead;
    view.playback_mut().seek(real(100));
    view.handle_input(&mut doc, down((200., 40.), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((250., 40.))).unwrap();
    let times_ph = times(&doc, track, ReadView::ActivePreview);
    assert_eq!(times_ph, [Tick(100), Tick(250)]);
    view.cancel_gesture(&mut doc).unwrap();
}

#[test]
fn wave2_alt_drag_tangent_breaks_to_free() {
    let mut doc = setup(656);
    let mut mid = key(100, 2.0);
    mid.tangent = KeyTangent {
        interpolation: Interpolation::CubicBezier,
        tangent_mode: TangentMode::Aligned,
        in_dt: -10.0,
        in_dv: -0.5,
        out_dt: 10.0,
        out_dv: 0.5,
        flags: crate::curve::TangentFlags::WEIGHTED,
    };
    let (track, [_, b, _]) = add_curve(&mut doc, None, [key(60, 0.0), mid, key(140, 4.0)]);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Normalized,
    };
    view.selection.keys.push((track, b));
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    let handle = (110., 122.5);
    let mut history = HistoryStack::default();
    view.handle_input(&mut doc, down(handle, alt)).unwrap();
    view.handle_input_uncontrolled(
        &mut doc,
        &mut history,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (118., 110.0),
            modifiers: alt,
        },
    )
    .unwrap();
    let updated = doc.curve_track(track).unwrap().key(b).unwrap();
    assert_eq!(updated.tangent.tangent_mode, TangentMode::Free);
    assert_eq!(updated.tangent.in_dt, -10.0);
    assert_eq!(updated.tangent.in_dv, -0.5);
    assert_ne!(updated.tangent.out_dt, 10.0);
}

#[cfg(feature = "nle")]
#[test]
fn wave2_razor_tool_splits_clip() {
    use crate::interaction::EditToolMode;
    let mut doc = setup(657);
    let row = clip_track(&mut doc);
    clip(&mut doc, row, 60, 180);
    let mut view = session(1);
    view.tool_mode = EditToolMode::Razor;
    let mut history = HistoryStack::default();
    let out = view
        .handle_input_uncontrolled(
            &mut doc,
            &mut history,
            down((120., 40.), Modifiers::default()),
        )
        .unwrap();
    assert!(out.committed.is_some());
    assert_eq!(doc.clip_track(row).unwrap().clips().len(), 2);
}

#[test]
fn wave2_new_keymap_commands_and_pan_all_scroll_cursor() {
    use crate::interaction::CursorHint;
    let mut doc = setup(658);
    let (curve, _) = add_curve(&mut doc, None, [key(40, 0.0), key(160, 4.0)]);
    let mt = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let mut view = session(1);
    let mut history = HistoryStack::default();
    view.set_loop_range(Some(range(40, 160)));
    assert!(view.loop_enabled());

    // L toggles loop.
    view.handle_input(&mut doc, press(TimelineKey::KeyL, false))
        .unwrap();
    assert!(!view.loop_enabled());
    view.handle_input(&mut doc, press(TimelineKey::KeyL, false))
        .unwrap();
    assert!(view.loop_enabled());

    // O toggles soft selection.
    assert!(!view.soft_selection.enabled);
    view.handle_input(&mut doc, press(TimelineKey::KeyO, false))
        .unwrap();
    assert!(view.soft_selection.enabled);

    // I inserts a curve key at playhead; M inserts a marker at playhead.
    view.playback_mut().seek(real(100));
    view.selection.tracks = vec![curve];
    let ins = view
        .handle_input_uncontrolled(&mut doc, &mut history, press(TimelineKey::KeyI, false))
        .unwrap();
    assert!(ins.committed.is_some());
    assert_eq!(
        doc.curve_track(curve).unwrap().times(),
        [Tick(40), Tick(100), Tick(160)]
    );
    view.selection.tracks = vec![mt];
    let mk = view
        .handle_input_uncontrolled(&mut doc, &mut history, press(TimelineKey::KeyM, false))
        .unwrap();
    assert!(mk.committed.is_some());
    let TrackKind::Marker(mt_track) = doc.track(mt).unwrap().kind() else {
        panic!("expected marker track");
    };
    assert_eq!(mt_track.markers().len(), 1);

    // Shift+Right steps by 10x step.
    view.profile.arrow_step_mode = crate::interaction::ArrowStepMode::Tick(Tick(5));
    view.handle_input(&mut doc, press(TimelineKey::Right, true))
        .unwrap();
    assert_eq!(view.playback().playhead(), real(150));

    // Middle-button pan uses CursorHint::AllScroll.
    let pan_out = view.handle_input(&mut doc, pan()).unwrap();
    assert_eq!(pan_out.cursor, CursorHint::AllScroll);
}

#[test]
fn wave2_audit_crossfade_adjacent_narrow_clips_and_point_in_range_marker() {
    use crate::interaction::HitTarget;
    let mut doc = setup(659);
    #[cfg(feature = "nle")]
    {
        use crate::interaction::ClipEdge;
        let cross = doc
            .add_track(
                None,
                TrackKind::Clip(ClipTrack::new(
                    crate::model::ClipPlacementPolicy::AllowCrossfadeOverlap,
                )),
            )
            .unwrap();
        let a = clip(&mut doc, cross, 0, 120);
        let b = clip(&mut doc, cross, 100, 220);
        let adj = clip_track(&mut doc);
        let n1 = clip(&mut doc, adj, 92, 100);
        let n2 = clip(&mut doc, adj, 100, 108);
        let view = session(1);
        // Crossfade interior edges must remain trimmable!
        assert_eq!(
            view.hit_test(&doc, (100., 40.)),
            HitTarget::ClipEdge {
                track: cross,
                clip: b,
                edge: ClipEdge::Start
            }
        );
        assert_eq!(
            view.hit_test(&doc, (120., 40.)),
            HitTarget::ClipEdge {
                track: cross,
                clip: a,
                edge: ClipEdge::End
            }
        );
        // Adjacent narrow clips: seam tie-break prefers containing side, central 50% stays body.
        assert_eq!(
            view.hit_test(&doc, (100.5, 64.)),
            HitTarget::ClipEdge {
                track: adj,
                clip: n2,
                edge: ClipEdge::Start
            }
        );
        assert_eq!(
            view.hit_test(&doc, (99.5, 64.)),
            HitTarget::ClipEdge {
                track: adj,
                clip: n1,
                edge: ClipEdge::End
            }
        );
        assert_eq!(
            view.hit_test(&doc, (104., 64.)),
            HitTarget::ClipBody {
                track: adj,
                clip: n2
            }
        );
    }
    let mt = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let _span = doc
        .add_marker(mt, Marker::new(range(50, 200), PayloadId(1), "span".into()))
        .unwrap();
    let pt = doc
        .add_marker(mt, Marker::new(range(120, 120), PayloadId(2), "pt".into()))
        .unwrap();
    let view = session(1);
    let y = if cfg!(feature = "nle") { 88. } else { 40. };
    // Point marker inside range marker's central 50% must remain clickable.
    assert_eq!(
        view.hit_test(&doc, (120., y)),
        HitTarget::Marker {
            track: mt,
            marker: pt
        }
    );
}

#[test]
fn wave2_audit_deferred_pending_failure_rolls_back_selection_and_releases_capture() {
    use crate::interaction::CaptureEffect;
    let mut doc = setup(660);
    let (track, [a, _b]) = add_curve(&mut doc, None, [key(80, 0.0), key(140, 1.0)]);
    let mut view = session(1);
    view.sync_document(&mut doc).unwrap();
    view.selection.keys.push((track, a));
    let old_rev = view.revisions().selection;
    let peer = doc
        .begin_lease(SessionId(2), &[track], KeyCollisionPolicy::Reject)
        .unwrap();
    // Default 4px threshold: press on b enters Pending, moving >= 4px fails with LeaseAlreadyActive.
    let press = view
        .handle_input(&mut doc, down((140., 40.), Modifiers::default()))
        .unwrap();
    assert_eq!(
        press.capture,
        CaptureEffect::Acquire(PointerButton::Primary)
    );
    assert!(view.handle_input(&mut doc, motion((150., 40.))).is_err());
    assert_eq!(
        view.take_pending_capture_release(),
        CaptureEffect::Release(PointerButton::Primary)
    );
    assert_eq!(view.selection.keys, [(track, a)]);
    assert!(view.revisions().selection > old_rev);
    assert_eq!(view.active_gesture(), None);
    doc.cancel_lease(peer).unwrap();
}

#[test]
fn wave2_audit_duplicate_unselected_normalized_multitrack_and_100k_sparse_budget() {
    let mut doc = setup(661);
    let (t1, [a1, _]) = add_curve(&mut doc, None, [key(80, 0.0), key(200, 100.0)]);
    let (t2, [a2, _]) = add_curve(&mut doc, None, [key(80, 0.0), key(200, 1.0)]);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Normalized,
    };
    let mut history = HistoryStack::default();
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    // 1. Multi-track Normalized Alt+Drag scales each track by its own ValueAxis.
    view.selection.keys = vec![(t1, a1), (t2, a2)];
    let pane = view.viewport.pane_y_ranges().graph.unwrap();
    let half_h = (pane.1 - pane.0) * 0.5;
    let start_y = pane.1 - 1.0;
    view.handle_input(&mut doc, down((80., start_y), alt))
        .unwrap();
    let up_out = view
        .handle_input_uncontrolled(
            &mut doc,
            &mut history,
            TimelineInput::PointerUp {
                button: PointerButton::Primary,
                pointer_px: (120., start_y - half_h),
                modifiers: alt,
            },
        )
        .unwrap();
    assert!(up_out.committed.is_some());
    // Both tracks moved up by ~50% of their respective ranges (+50 on t1, +0.5 on t2).
    let c1 = doc.curve_track(t1).unwrap();
    let c2 = doc.curve_track(t2).unwrap();
    let v1 = c1.values()[c1.times().binary_search(&Tick(120)).unwrap()];
    let v2 = c2.values()[c2.times().binary_search(&Tick(120)).unwrap()];
    assert!((v1 - 50.0).abs() < 2.0, "expected ~50 on t1, got {v1}");
    assert!((v2 - 0.5).abs() < 0.05, "expected ~0.5 on t2, got {v2}");
    // Initiating view selection must atomically switch to ONLY the new copies (not sources!).
    assert_eq!(view.selection.keys.len(), 2);
    assert!(!view.selection.keys.contains(&(t1, a1)));
    assert!(!view.selection.keys.contains(&(t2, a2)));

    // 2. Unselected Alt+Drag selects the newly created duplicate on commit.
    view.viewport.mode = ViewMode::DopeSheet;
    view.selection.keys.clear();
    view.handle_input(&mut doc, down((80., 40.), alt)).unwrap();
    let unsel = view
        .handle_input_uncontrolled(
            &mut doc,
            &mut history,
            TimelineInput::PointerUp {
                button: PointerButton::Primary,
                pointer_px: (150., 40.),
                modifiers: alt,
            },
        )
        .unwrap();
    assert!(unsel.committed.is_some());
    assert_eq!(view.selection.keys.len(), 1);
    assert_eq!(view.selection.keys[0].0, t1);
    assert_ne!(view.selection.keys[0].1, a1);

    // 3. 100k-key sparse duplicate release stays well under 64 KiB (no full-track clone!).
    let mut big_doc = setup(662);
    let mut big_curve = CurveTrack::default();
    for i in 0..100_000 {
        big_curve.insert_key(key(80 + i * 20, 1.0)).unwrap();
    }
    let big_track = big_doc
        .add_track(None, TrackKind::Curve(big_curve))
        .unwrap();
    let mut big_view = session(2);
    big_view
        .handle_input(&mut big_doc, down((80., 40.), alt))
        .unwrap();
    big_view
        .handle_input(
            &mut big_doc,
            TimelineInput::PointerMove {
                pointer_px: (90., 40.),
                modifiers: alt,
            },
        )
        .unwrap();
    let prepare_alloc = allocation_counter::measure(|| {
        let out = big_view
            .handle_input(
                &mut big_doc,
                TimelineInput::PointerUp {
                    button: PointerButton::Primary,
                    pointer_px: (90., 40.),
                    modifiers: alt,
                },
            )
            .unwrap();
        assert!(out.pending_action.is_some());
    });
    assert!(
        prepare_alloc.bytes_total < 65536,
        "100k single-key duplicate prepare exceeded 64 KiB: {prepare_alloc:?}"
    );
    let _ = big_track;
}

#[test]
fn wave2_audit_bezier_linear_extrap_tangent_caps_and_command_capabilities() {
    use crate::EditCapabilities as Caps;
    use crate::curve::{CurveModifier, Extrapolation, WaveBlend, WaveShape};
    use crate::eval::evaluate_curve_at;
    let mut doc = setup(663);
    let mut left = key(60, 0.0);
    left.tangent = KeyTangent {
        interpolation: Interpolation::CubicBezier,
        tangent_mode: TangentMode::Vector,
        out_dt: 30.0,
        out_dv: 1.5,
        ..Default::default()
    };
    let mut right = key(180, 2.0);
    right.tangent = KeyTangent {
        interpolation: Interpolation::CubicBezier,
        tangent_mode: TangentMode::Vector,
        in_dt: -30.0,
        in_dv: -0.5,
        ..Default::default()
    };
    let mut c = CurveTrack::default();
    c.pre_extrapolation = Extrapolation::Linear;
    c.post_extrapolation = Extrapolation::Linear;
    let lk = c.insert_key(left).unwrap();
    let rk = c.insert_key(right).unwrap();
    let track = doc.add_track(None, TrackKind::Curve(c)).unwrap();
    let before_pre = evaluate_curve_at(&doc, track, real(0), None).unwrap();
    let before_post = evaluate_curve_at(&doc, track, real(240), None).unwrap();

    // Without Caps::TANGENT_EDIT, double-click must NOT emit an unpublishable action.
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.set_edit_capabilities(&mut doc, Caps::SELECTION | Caps::KEY_EDIT)
        .unwrap();
    let mid_val = evaluate_curve_at(&doc, track, real(120), None).unwrap();
    let pane = view.viewport.pane_y_ranges().graph.unwrap();
    let norm =
        (mid_val - view.viewport.value_min) / (view.viewport.value_max - view.viewport.value_min);
    let mid_y = (f64::from(pane.1) - norm * f64::from(pane.1 - pane.0)) as f32;
    let blocked = view
        .handle_input(
            &mut doc,
            TimelineInput::PointerDoubleClick {
                button: PointerButton::Primary,
                pointer_px: (120.0, mid_y),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    assert!(blocked.pending_action.is_none());

    // With KEY_EDIT | TANGENT_EDIT, split succeeds, preserves Vector->Free and outer Linear extrap!
    view.set_edit_capabilities(
        &mut doc,
        Caps::SELECTION | Caps::KEY_EDIT | Caps::TANGENT_EDIT,
    )
    .unwrap();
    let mut history = HistoryStack::default();
    let ok = view
        .handle_input_uncontrolled(
            &mut doc,
            &mut history,
            TimelineInput::PointerDoubleClick {
                button: PointerButton::Primary,
                pointer_px: (120.0, mid_y),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    assert!(ok.committed.is_some());
    assert!((evaluate_curve_at(&doc, track, real(0), None).unwrap() - before_pre).abs() < 1e-6);
    assert!((evaluate_curve_at(&doc, track, real(240), None).unwrap() - before_post).abs() < 1e-6);
    assert_eq!(
        doc.curve_track(track)
            .unwrap()
            .key(lk)
            .unwrap()
            .tangent
            .tangent_mode,
        TangentMode::Free
    );
    assert_eq!(
        doc.curve_track(track)
            .unwrap()
            .key(rk)
            .unwrap()
            .tangent
            .tangent_mode,
        TangentMode::Free
    );

    // ToggleSoftSelection (with positive default radius) + InsertKeyAtPlayhead (authored base on
    // modified curve) work WITHOUT Caps::TRANSPORT!
    let mut mod_curve = CurveTrack::default();
    mod_curve.insert_key(key(40, 1.0)).unwrap();
    mod_curve.insert_key(key(200, 1.0)).unwrap();
    mod_curve
        .add_modifier(CurveModifier::Wave {
            shape: WaveShape::Sine,
            blend: WaveBlend::Additive,
            period_ticks: 100.0,
            amplitude: 2.0,
            phase: 0.25,
            offset: 2.0,
            range: None,
        })
        .unwrap();
    let mtrack = doc.add_track(None, TrackKind::Curve(mod_curve)).unwrap();
    let mut mod_history = HistoryStack::default();
    view.set_edit_capabilities(&mut doc, Caps::SELECTION | Caps::KEY_EDIT)
        .unwrap();
    view.selection.tracks = vec![mtrack];
    view.playback_mut().seek(real(100));
    let before_mod = evaluate_curve_at(&doc, mtrack, real(100), None).unwrap();
    view.handle_input(&mut doc, press(TimelineKey::KeyO, false))
        .unwrap();
    assert!(view.soft_selection.enabled && view.soft_selection.radius_ticks > 0);
    let ins = view
        .handle_input_uncontrolled(&mut doc, &mut mod_history, press(TimelineKey::KeyI, false))
        .unwrap();
    assert!(ins.committed.is_some());
    // Authored key value must be 1.0 (NOT double-applied modified value!), so evaluation stays identical.
    let after_mod = evaluate_curve_at(&doc, mtrack, real(100), None).unwrap();
    assert!((after_mod - before_mod).abs() < 1e-6);
}
