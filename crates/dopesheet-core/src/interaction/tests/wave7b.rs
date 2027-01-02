use super::*;
use crate::curve::QuatInterp;
use crate::interaction::{
    ArrowStepMode, ClipboardCommand, EditCapabilities as Caps, FrameKeyBehavior, GestureKind,
    KeyMap, MarqueeTargetMask, ModifierMask as Mask, TimelineCommand as Cmd, TrackFilter,
};
use crate::model::{
    ClipTimeWarp, DiscreteTrack, Marker, MarkerTrack, QuatTrack, TrackFlags, TrackProperties,
};
use crate::transaction::{
    CoalesceKey, EditDelta, EditOp, EditOutcome, HistoryLimits, HistoryStack, OversizedEntryPolicy,
};
use crate::{
    ClipFieldEdit as ClipEdit, KeyFieldEdit as KeyEdit, MarkerFieldEdit as MarkerEdit, MarkerId,
    ScalarCurveRef, plan_clip_field_edit, plan_key_field_edit, plan_marker_field_edit,
};

fn cue(doc: &mut TimelineDoc) -> (TrackId, MarkerId) {
    let track = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    (
        track,
        doc.add_marker(
            track,
            Marker::new(range(60, 90), PayloadId(3), "intro".into()),
        )
        .unwrap(),
    )
}

fn lock(doc: &mut TimelineDoc, track: TrackId) {
    doc.set_track_properties(
        track,
        TrackProperties {
            flags: TrackFlags::LOCKED,
            ..Default::default()
        },
    )
    .unwrap();
}

fn apply(doc: &mut TimelineDoc, plan: EditOutcome) -> crate::transaction::AppliedDelta {
    doc.apply_owned(plan.into_inner().unwrap())
        .unwrap()
        .into_inner()
        .unwrap()
}

#[test]
fn fields_validate_before_publication_and_respect_locks() {
    let mut doc = setup(740);
    let (track, [id, _]) = add_curve(&mut doc, None, [key(0, 1.), key(20, 4.)]);
    let ct = clip_track(&mut doc);
    let c = clip(&mut doc, ct, 0, 150);
    let (mt, m) = cue(&mut doc);
    for field in [
        KeyEdit::Value(1.),
        KeyEdit::PreValue(None),
        KeyEdit::Tick(Tick(0)),
        KeyEdit::Interpolation(Interpolation::Linear),
        KeyEdit::TangentMode(TangentMode::Free),
    ] {
        assert!(
            plan_key_field_edit(&doc, track, id, field)
                .unwrap()
                .is_no_change()
        );
    }
    for field in [
        KeyEdit::InDt(1.),
        KeyEdit::OutDt(-1.),
        KeyEdit::InDv(f64::NAN),
        KeyEdit::Tick(Tick(20)),
        KeyEdit::PreValue(Some(f64::INFINITY)),
    ] {
        assert!(plan_key_field_edit(&doc, track, id, field).is_err());
    }
    assert!(plan_key_field_edit(&doc, track, KeyId::from_raw(100, 1), KeyEdit::Value(2.)).is_err());
    assert!(
        plan_clip_field_edit(&doc, c, ClipEdit::ConvertToLinear)
            .unwrap()
            .is_no_change()
    );
    assert!(plan_clip_field_edit(&doc, c, ClipEdit::Duration(Tick(0))).is_err());
    assert!(plan_clip_field_edit(&doc, c, ClipEdit::LinearSpeed(f64::NAN)).is_err());
    assert!(
        plan_marker_field_edit(&doc, m, MarkerEdit::Start(Tick(60)))
            .unwrap()
            .is_no_change()
    );
    assert!(plan_marker_field_edit(&doc, m, MarkerEdit::Duration(Tick(-1))).is_err());
    assert!(plan_marker_field_edit(&doc, m, MarkerEdit::Start(Tick::MAX)).is_err());
    assert_eq!(
        KeyEdit::PreValue(None).required_capability(),
        Caps::KEY_EDIT
    );
    assert_eq!(KeyEdit::OutDv(0.).required_capability(), Caps::TANGENT_EDIT);
    assert_eq!(
        ClipEdit::FadeOut(Tick(1)).required_capability(),
        Caps::CLIP_EDIT
    );
    assert_eq!(
        MarkerEdit::ColorToken(0).required_capability(),
        Caps::MARKER_EDIT
    );
    for t in [track, ct, mt] {
        lock(&mut doc, t);
    }
    assert!(plan_key_field_edit(&doc, track, id, KeyEdit::Value(1.)).is_err());
    assert!(plan_clip_field_edit(&doc, c, ClipEdit::FadeIn(Tick(3))).is_err());
    assert!(plan_marker_field_edit(&doc, m, MarkerEdit::Payload(PayloadId(2))).is_err());
}

#[test]
fn tangent_solver_and_explicit_warp_conversion() {
    let mut doc = setup(741);
    let (track, [_, id, _]) = add_curve(&mut doc, None, [key(0, 0.), key(12, 3.), key(24, 6.)]);
    for edit in [
        KeyEdit::Interpolation(Interpolation::CubicBezier),
        KeyEdit::TangentMode(TangentMode::Auto),
    ] {
        let plan = plan_key_field_edit(&doc, track, id, edit).unwrap();
        assert!(Caps::TANGENT_EDIT.allows_delta(&doc, plan.as_ref().into_inner().unwrap()));
        apply(&mut doc, plan);
    }
    let tangent = doc.curve_track(track).unwrap().key(id).unwrap().tangent;
    assert!(tangent.in_dv < 0. && tangent.out_dv > 0.);
    let ct = clip_track(&mut doc);
    let c = clip(&mut doc, ct, 0, 24);
    let mut warped = doc.clip(c).unwrap().clone();
    warped.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(track));
    doc.replace_clip(ct, c, warped).unwrap();
    assert!(plan_clip_field_edit(&doc, c, ClipEdit::LinearSpeed(1.)).is_err());
    for edit in [
        ClipEdit::ConvertToLinear,
        ClipEdit::LinearSpeed(-2.),
        ClipEdit::FadeIn(Tick(4)),
        ClipEdit::FadeEnvelope {
            incoming: true,
            envelope: None,
        },
    ] {
        let plan = plan_clip_field_edit(&doc, c, edit).unwrap();
        apply(&mut doc, plan);
    }
    assert_eq!(doc.clip(c).unwrap().time_warp, ClipTimeWarp::Linear(-2.));
    assert!(doc.clip(c).unwrap().fades.incoming.is_none());
    assert_eq!(doc.warp_dependents(track).count(), 0);
}

const DRAG: Option<CoalesceKey> = Some(CoalesceKey::from_parts(1, 42));
fn record(doc: &mut TimelineDoc, history: &mut HistoryStack, plan: EditOutcome) {
    let applied = apply(doc, plan);
    history.record_coalesced(applied, "drag", DRAG).unwrap();
}

#[test]
fn sliders_keep_one_inverse_with_exact_endpoints() {
    let mut doc = setup(742);
    let (track, [id]) = add_curve(&mut doc, None, [key(10, -0.)]);
    let ct = clip_track(&mut doc);
    let c = clip(&mut doc, ct, 0, 150);
    let (_, m) = cue(&mut doc);
    let state = |doc: &TimelineDoc| {
        let marker = doc.marker(m).unwrap();
        let key = doc.curve_track(track).unwrap().key(id).unwrap();
        (
            key.value.to_bits(),
            key,
            doc.clip(c).unwrap().clone(),
            marker.range,
            marker.label.clone(),
            marker.color_token,
            marker.payload,
        )
    };
    for kind in 0..6 {
        let mut history = HistoryStack::default();
        let before = state(&doc);
        let mut bytes = 0;
        for i in 1..=1000 {
            let plan = match kind {
                0 => plan_key_field_edit(&doc, track, id, KeyEdit::Value(f64::from(i) / 7.)),
                1 => plan_clip_field_edit(&doc, c, ClipEdit::LinearSpeed(f64::from(i) / 17.)),
                2 => plan_marker_field_edit(&doc, m, MarkerEdit::ColorToken(i)),
                3 => plan_marker_field_edit(&doc, m, MarkerEdit::Start(Tick(i64::from(i) + 100))),
                4 => plan_clip_field_edit(&doc, c, ClipEdit::Start(Tick(i64::from(i)))),
                _ => plan_marker_field_edit(&doc, m, MarkerEdit::Label(alloc::format!("cue {i}"))),
            }
            .unwrap();
            record(&mut doc, &mut history, plan);
            if i == 1 {
                bytes = history.total_bytes();
            }
            assert_eq!(history.total_bytes(), bytes);
            assert_eq!(history.undo_len(), 1);
        }
        let after = state(&doc);
        assert_ne!(before, after);
        history.undo(&mut doc).unwrap().unwrap();
        assert_eq!(state(&doc), before);
        history.redo(&mut doc).unwrap().unwrap();
        assert_eq!(state(&doc), after);
    }
}

#[test]
fn history_boundaries_labels_branching_and_limits() {
    let mut doc = setup(743);
    let (track, [id]) = add_curve(&mut doc, None, [key(0, 0.)]);
    let mut h = HistoryStack::default();
    let change = |doc: &mut TimelineDoc, h: &mut HistoryStack, v: f64, label: &str| {
        let plan = plan_key_field_edit(doc, track, id, KeyEdit::Value(v)).unwrap();
        h.record_coalesced(apply(doc, plan), label, DRAG).unwrap();
    };
    change(&mut doc, &mut h, 1., "first");
    change(&mut doc, &mut h, 2., "last");
    change(&mut doc, &mut h, 3., "");
    assert_eq!(h.undo_label(), Some("last"));
    h.break_coalescing();
    change(&mut doc, &mut h, 4., "second");
    assert_eq!(h.undo_len(), 2);
    h.undo(&mut doc).unwrap().unwrap();
    change(&mut doc, &mut h, 5., "branch");
    assert_eq!((h.undo_len(), h.redo_len()), (2, 0));
    h.set_limits(HistoryLimits {
        max_entries: 1,
        ..HistoryLimits::default()
    });
    assert_eq!(h.undo_len(), 1);
    h.set_limits(HistoryLimits {
        max_bytes: h.total_bytes(),
        oversized_entry: OversizedEntryPolicy::DropAndReset,
        ..HistoryLimits::default()
    });
    change(&mut doc, &mut h, 6., "oversized label");
    assert_eq!((h.undo_len(), h.total_bytes()), (0, 0));
    assert!(h.is_current(&doc));
    h.set_limits(HistoryLimits {
        max_bytes: 1,
        ..HistoryLimits::default()
    });
    change(&mut doc, &mut h, 7., "big");
    change(&mut doc, &mut h, 8., "big");
    assert!(h.over_budget());
    h.undo(&mut doc).unwrap().unwrap();
    assert_eq!(doc.curve_track(track).unwrap().key(id), Some(key(0, 6.)));
}

#[test]
fn coalescing_keeps_partial_overlap_and_structural_replay_order() {
    let mut doc = setup(744);
    let (track, [a, b, c]) = add_curve(&mut doc, None, [key(10, 1.), key(20, 2.), key(30, 3.)]);
    let mut h = HistoryStack::default();
    for changes in [
        vec![(a, key(10, 4.)), (b, key(20, 5.))],
        vec![(b, key(20, 6.)), (c, key(30, 7.))],
    ] {
        let delta = EditDelta::new(&doc, vec![EditOp::UpdateCurveKeys { track, changes }]);
        record(&mut doc, &mut h, EditOutcome::Changed(delta));
    }
    let delta = EditDelta::new(
        &doc,
        vec![EditOp::InsertCurveKey {
            track,
            key: key(5, 8.),
        }],
    );
    record(&mut doc, &mut h, EditOutcome::Changed(delta));
    let plan = plan_key_field_edit(&doc, track, a, KeyEdit::Value(9.)).unwrap();
    record(&mut doc, &mut h, plan);
    for _ in 0..2 {
        h.undo(&mut doc).unwrap().unwrap();
        assert_eq!(doc.curve_track(track).unwrap().dense_to_key(), [a, b, c]);
        assert_eq!(doc.curve_track(track).unwrap().values(), [1., 2., 3.]);
        h.redo(&mut doc).unwrap().unwrap();
        assert_eq!(doc.curve_track(track).unwrap().values(), [8., 9., 6., 7.]);
    }
}

#[test]
fn keymap_exact_chords_presets_and_frame_behavior() {
    use TimelineKey as K;
    let plain = Modifiers::default();
    let primary = Modifiers {
        command: true,
        ..plain
    };
    let shift = Modifiers {
        shift: true,
        ..plain
    };
    let alt = Modifiers { alt: true, ..plain };
    let mut map = KeyMap::default();
    for (key, mods, command) in [
        (K::Plus, shift, Cmd::ZoomIn),
        (K::Space, plain, Cmd::TogglePlayback),
        (K::Left, plain, Cmd::StepBackward),
        (K::Right, plain, Cmd::StepForward),
        (K::Home, plain, Cmd::SeekStart),
        (K::End, plain, Cmd::SeekEnd),
        (K::Backspace, plain, Cmd::DeleteSelection),
        (K::Delete, plain, Cmd::DeleteSelection),
        (K::Escape, plain, Cmd::Cancel),
        (K::KeyZ, primary, Cmd::Undo),
        (
            K::KeyZ,
            Modifiers {
                ctrl: true,
                ..shift
            },
            Cmd::Redo,
        ),
        (K::KeyY, primary, Cmd::Redo),
        (K::KeyA, primary, Cmd::SelectAll),
        (K::KeyC, primary, Cmd::CopySelection),
        (K::KeyV, primary, Cmd::PasteAtPlayhead),
        (K::KeyD, primary, Cmd::DuplicateSelection),
        (K::BracketLeft, plain, Cmd::JumpPrevKey),
        (K::BracketRight, plain, Cmd::JumpNextKey),
        (K::Plus, plain, Cmd::ZoomIn),
        (K::Minus, plain, Cmd::ZoomOut),
        (K::Left, alt, Cmd::NudgeLeft),
        (K::Right, alt, Cmd::NudgeRight),
        (K::KeyK, plain, Cmd::SplitAtPlayhead),
    ] {
        assert_eq!(map.resolve(key, mods), Some(command));
    }
    assert_eq!(
        map.resolve(
            K::KeyC,
            Modifiers {
                alt: true,
                ..primary
            }
        ),
        None
    );
    assert_eq!(
        KeyMap::blender().resolve(K::KeyD, shift),
        Some(Cmd::DuplicateSelection)
    );
    assert_eq!(
        KeyMap::maya().resolve(K::Period, plain),
        Some(Cmd::JumpNextKey)
    );
    assert_eq!(
        KeyMap::daw().resolve(K::KeyS, plain),
        Some(Cmd::SplitAtPlayhead)
    );
    map.bind(K::Left, Mask::ALT, Cmd::ZoomOut);
    assert_eq!(map.resolve(K::Left, alt), Some(Cmd::ZoomOut));
    assert!(map.unbind(K::Left, Mask::ALT));
    assert!(!map.unbind(K::Left, Mask::ALT));
    map.unbind_command(Cmd::Redo);
    assert_eq!(map.resolve(K::KeyY, primary), None);
    assert_eq!(KeyMap::new(map.bindings().iter().copied()), map);
    map.clear();
    assert_eq!(map, KeyMap::empty());
    let mut doc = setup(745);
    let (t, [a, _]) = add_curve(&mut doc, None, [key(10, 1.), key(390, 2.)]);
    let mut view = session(1);
    view.selection.keys.push((t, a));
    view.frame_key_behavior = FrameKeyBehavior::SelectionOrAllThenShiftAll;
    let f = |modifiers| TimelineInput::KeyDown {
        key: K::KeyF,
        modifiers,
    };
    view.handle_input(&mut doc, f(plain)).unwrap();
    for _ in 0..120 {
        if !view.is_viewport_animating() {
            break;
        }
        view.advance_view(&mut doc, 0.05).unwrap();
    }
    assert!(!view.is_viewport_animating());
    let small = view.viewport.time_spanned;
    view.handle_input(&mut doc, f(shift)).unwrap();
    for _ in 0..120 {
        if !view.is_viewport_animating() {
            break;
        }
        view.advance_view(&mut doc, 0.05).unwrap();
    }
    assert!(!view.is_viewport_animating());
    assert!(view.viewport.time_spanned > small);
    view.key_map.bind(K::KeyF, Mask::NONE, Cmd::ClearSelection);
    view.handle_input(&mut doc, f(plain)).unwrap();
    assert!(view.selection.is_empty());
    view.key_map.clear();
    assert!(!view.handle_input(&mut doc, f(plain)).unwrap().consumed);
}

fn commit(view: &mut TimelineSession, doc: &mut TimelineDoc, h: &mut HistoryStack, cmd: Cmd) {
    let stamp = doc.stamp();
    let mut out = view.execute_command(doc, cmd).unwrap();
    assert_eq!(doc.stamp(), stamp);
    assert!(out.nle_plan().is_some());
    view.apply_input_outcome(doc, h, &mut out).unwrap().unwrap();
    assert!(out.committed.is_some());
}

#[test]
fn selection_clipboard_filter_and_capabilities() {
    let mut doc = setup(746);
    let (track, [id]) = add_curve(&mut doc, None, [key(10, 1.)]);
    doc.set_track_properties(
        track,
        TrackProperties {
            name: "Angle".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let ct = clip_track(&mut doc);
    let c = clip(&mut doc, ct, 0, 100);
    let (_, m) = cue(&mut doc);
    let mut v = session(1);
    let mut h = HistoryStack::default();
    assert!(
        !v.execute_command(&mut doc, Cmd::CopySelection)
            .unwrap()
            .has_pending_action()
    );
    v.execute_command(&mut doc, Cmd::SelectAll).unwrap();
    assert_eq!(v.selection.keys, [(track, id)]);
    assert_eq!(v.selection.clips, [c]);
    assert_eq!(v.selection.markers, [] as [MarkerId; 0]);
    v.profile.marquee_targets |= MarqueeTargetMask::MARKERS;
    v.execute_command(&mut doc, Cmd::SelectAll).unwrap();
    assert_eq!(v.selection.markers, [m]);
    v.set_track_filter(
        &doc,
        TrackFilter {
            name_query: "ang".into(),
            ..Default::default()
        },
    )
    .unwrap();
    v.execute_command(&mut doc, Cmd::SelectAll).unwrap();
    assert_eq!(v.selection.len(), 1);
    for (cmd, request) in [
        (Cmd::CopySelection, ClipboardCommand::Copy),
        (Cmd::PasteAtPlayhead, ClipboardCommand::PasteAtPlayhead),
    ] {
        let mut out = v.execute_command(&mut doc, cmd).unwrap();
        assert!(
            v.apply_input_outcome(&mut doc, &mut h, &mut out)
                .unwrap()
                .is_none()
        );
        assert_eq!(out.clipboard_command(), Some(request));
    }
    v.profile.arrow_step_mode = ArrowStepMode::Tick(Tick(3));
    commit(&mut v, &mut doc, &mut h, Cmd::DuplicateSelection);
    assert_eq!(
        doc.curve_track(track).unwrap().times(),
        [Tick(10), Tick(13)]
    );
    v.set_edit_capabilities(&mut doc, Caps::empty()).unwrap();
    for cmd in [
        Cmd::SelectAll,
        Cmd::ClearSelection,
        Cmd::CopySelection,
        Cmd::PasteAtPlayhead,
        Cmd::DuplicateSelection,
        Cmd::SplitAtPlayhead,
        Cmd::JumpNextKey,
        Cmd::NudgeLeft,
    ] {
        let out = v.execute_command(&mut doc, cmd).unwrap();
        assert!(!out.consumed && !out.has_pending_action() && out.playback_interval.is_none());
    }
    assert!(!v.selection.is_empty());
    v.set_edit_capabilities(&mut doc, Caps::SELECTION).unwrap();
    v.execute_command(&mut doc, Cmd::ClearSelection).unwrap();
    assert!(v.selection.is_empty());
}

#[test]
fn jumps_zoom_and_mixed_nudges_are_atomic() {
    let mut doc = setup(747);
    let (track, [first]) = add_curve(&mut doc, None, [key(10, 1.)]);
    let mut rotations = QuatTrack::default();
    let second = rotations
        .insert_key(Tick(20), [0., 0., 0., 1.], QuatInterp::Slerp)
        .unwrap();
    let qt = doc.add_track(None, TrackKind::Quat(rotations)).unwrap();
    let mut events = DiscreteTrack::default();
    let third = events.insert_key(Tick(30), PayloadId(7)).unwrap();
    let dt = doc.add_track(None, TrackKind::Discrete(events)).unwrap();
    let (_, marker) = cue(&mut doc);
    let (locked, [_]) = add_curve(&mut doc, None, [key(110, 0.)]);
    lock(&mut doc, locked);
    let mut view = session(1);
    let mut history = HistoryStack::default();
    view.profile.arrow_step_mode = ArrowStepMode::Tick(Tick(2));
    view.profile.marquee_targets |= MarqueeTargetMask::MARKERS;
    view.execute_command(&mut doc, Cmd::SelectAll).unwrap();
    assert_eq!(
        &view.selection.keys[..3],
        [(track, first), (qt, second), (dt, third)]
    );
    view.playback_mut().seek(real(10));
    for (cmd, tick) in [
        (Cmd::JumpNextKey, 20),
        (Cmd::JumpNextKey, 30),
        (Cmd::JumpPrevKey, 20),
        (Cmd::JumpPrevKey, 10),
    ] {
        assert!(
            view.execute_command(&mut doc, cmd)
                .unwrap()
                .playback_interval
                .is_some()
        );
        assert_eq!(view.playback().playhead(), real(tick));
        assert_eq!(view.last_seek_cause(), Some(crate::SeekCause::KeyJump));
    }
    view.execute_command(&mut doc, Cmd::ZoomIn).unwrap();
    assert_eq!(view.viewport.time_spanned.to_bits(), 320_f64.to_bits());
    assert!((view.viewport.tick_to_x_f64(real(10)) - 10.).abs() < 1e-6);
    view.playback_mut().seek(real(1000));
    let center = view.viewport.x_to_tick_real(200.).unwrap();
    view.execute_command(&mut doc, Cmd::ZoomOut).unwrap();
    assert_eq!(view.viewport.x_to_tick_real(200.).unwrap(), center);
    for (cmd, offset) in [(Cmd::NudgeRight, 2), (Cmd::NudgeLeft, 0)] {
        commit(&mut view, &mut doc, &mut history, cmd);
        assert_eq!(doc.curve_track(track).unwrap().times(), [Tick(10 + offset)]);
        assert_eq!(
            doc.resolve_quat_track(qt, ReadView::Committed)
                .unwrap()
                .times(),
            [Tick(20 + offset)]
        );
        assert_eq!(
            doc.resolve_discrete_track(dt, ReadView::Committed)
                .unwrap()
                .times(),
            [Tick(30 + offset)]
        );
        assert_eq!(
            doc.marker(marker).unwrap().range,
            range(60 + offset, 90 + offset)
        );
        assert_eq!(doc.curve_track(locked).unwrap().times(), [Tick(110)]);
    }
    assert_eq!(history.undo_len(), 2);
    view.set_edit_capabilities(&mut doc, Caps::MARKER_EDIT)
        .unwrap();
    commit(&mut view, &mut doc, &mut history, Cmd::NudgeLeft);
    assert_eq!(doc.marker(marker).unwrap().range, range(58, 88));
    assert_eq!(doc.curve_track(track).unwrap().times(), [Tick(10)]);
}

#[cfg(feature = "nle")]
#[test]
fn split_multiple_linked_and_independent_clips_once() {
    let mut doc = setup(748);
    let [first, second, third, events] = core::array::from_fn(|_| clip_track(&mut doc));
    let ids = [first, second, third, events].map(|track| clip(&mut doc, track, 0, 100));
    doc.add_link_group(&ids[..2]).unwrap();
    lock(&mut doc, events);
    let mut view = session(1);
    view.selection.clips.extend(ids);
    view.playback_mut().seek(real(40));
    let mut history = HistoryStack::default();
    commit(&mut view, &mut doc, &mut history, Cmd::SplitAtPlayhead);
    for track in [first, second, third] {
        assert_eq!(doc.clip_track(track).unwrap().clips().len(), 2);
    }
    assert_eq!(doc.clip_track(events).unwrap().clips().len(), 1);
    let right = |track| doc.clip(doc.clip_track(track).unwrap().clips()[1]).unwrap();
    assert_eq!(right(first).start, Tick(40));
    assert!(right(first).link_group.is_some());
    assert_eq!(right(first).link_group, right(second).link_group);
    assert_eq!(right(third).link_group, None);
    history.undo(&mut doc).unwrap().unwrap();
    for track in [first, second, third, events] {
        assert_eq!(doc.clip_track(track).unwrap().clips().len(), 1);
    }
}

#[test]
fn disabling_active_cage_releases_preview_and_capture() {
    let mut doc = setup(749);
    add_curve(&mut doc, None, [key(100, 1.), key(200, 2.)]);
    let mut v = session(1);
    v.execute_command(&mut doc, Cmd::SelectAll).unwrap();
    v.execute_command(&mut doc, Cmd::ToggleRetimeCage).unwrap();
    assert!(v.overlay_input().retime_cage.is_some());
    v.handle_input(&mut doc, down((200., 33.), Modifiers::default()))
        .unwrap();
    v.handle_input(&mut doc, motion((250., 33.))).unwrap();
    assert_eq!(v.active_gesture(), Some(GestureKind::RetimeCage));
    let out = v.execute_command(&mut doc, Cmd::ToggleRetimeCage).unwrap();
    assert!(matches!(out.lease_event, Some(LeaseEvent::Cancelled(_))));
    assert_eq!(
        out.capture,
        crate::CaptureEffect::Release(PointerButton::Primary)
    );
    assert!(v.active_gesture().is_none() && !v.retime_cage_enabled);
    assert!(doc.preview().active_lease().is_none());
}

#[cfg(feature = "serde")]
#[test]
fn persistence_roundtrips_owned_snap_overrides_and_rejects_invalid_geometry() {
    use crate::interaction::SessionPreferences;
    use crate::model::UnitTag;
    use crate::view::{RowHeightPolicy, SnapTargetKind, TrackKindHeights, ViewMode, YAxisMode};
    fn roundtrip<
        T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + core::fmt::Debug,
    >(
        value: &T,
    ) -> T {
        let json = serde_json::to_string(value).unwrap();
        let restored = serde_json::from_str(&json).unwrap();
        assert_eq!(value, &restored);
        restored
    }
    let mut doc = setup(750);
    let (track, [_]) = add_curve(&mut doc, None, [key(10, 1.)]);
    let mut v = session(1);
    v.viewport.mode = ViewMode::Split {
        split_ratio: 0.35,
        y_mode: YAxisMode::GroupedByUnit,
    };
    v.viewport.time_min = TickReal(real(-100).0 + 17);
    v.viewport.layout.height_policy = RowHeightPolicy::ByKind(TrackKindHeights {
        curve: 40.,
        ..TrackKindHeights::uniform(25.)
    });
    roundtrip(&v.viewport).validate_deserialized().unwrap();
    let json = serde_json::to_string(&v.viewport).unwrap();
    for bad in [
        json.replace("0.35", "-0.5"),
        json.replace("40.0", "0.0"),
        json.replace("25.0", "-1.0"),
    ] {
        assert!(
            serde_json::from_str::<Viewport2D>(&bad)
                .unwrap()
                .validate_deserialized()
                .is_err()
        );
    }
    assert!(serde_json::from_str::<Viewport2D>(&json.replace("0.35", "NaN")).is_err());
    v.key_map = roundtrip(&KeyMap::maya());
    *v.track_filter = roundtrip(&TrackFilter {
        name_query: "angle".into(),
        animated_only: true,
        selected_only: false,
        ..TrackFilter::default()
    });
    v.profile.snap_policy.priorities = &[(SnapTargetKind::Key, 1), (SnapTargetKind::Marker, 3)];
    v.profile.snap_policy.value_snap_per_unit = &[(UnitTag::Custom(19), 0.25)];
    v.profile.snap_policy.drag_direction = core::cmp::Ordering::Greater;
    let mut prefs = v.preferences();
    prefs.row_height_overrides.push((track, 18.));
    let loaded: SessionPreferences = roundtrip(&prefs);
    let mut fresh = session(2);
    fresh.apply_preferences(&mut doc, loaded).unwrap();
    assert_eq!(fresh.preferences(), prefs);
    assert_eq!(fresh.snap_policy(), v.profile.snap_policy);
    fresh.set_interaction_profile(crate::InteractionProfile::default());
    assert_eq!(fresh.snap_policy(), crate::SnapPolicy::default());
    prefs.row_height_overrides[0].1 = 0.;
    assert!(roundtrip(&prefs).validated_for_doc(&doc).is_err());
    assert!(serde_json::from_str::<Caps>("65535").is_err());
}

#[test]
fn sparse_timed_permutations_and_track_wide_hermite_storage() {
    let mut doc = setup(751);
    let mut rotations = QuatTrack::default();
    let identity = [0., 0., 0., 1.];
    let qa = rotations
        .insert_key(Tick(1), identity, QuatInterp::CubicHermite)
        .unwrap();
    let qb = rotations
        .insert_key(Tick(2), identity, QuatInterp::Slerp)
        .unwrap();
    let qt = doc.add_track(None, TrackKind::Quat(rotations)).unwrap();
    let mut events = DiscreteTrack::default();
    let da = events.insert_key(Tick(1), PayloadId(1)).unwrap();
    let db = events.insert_key(Tick(2), PayloadId(2)).unwrap();
    let dt = doc.add_track(None, TrackKind::Discrete(events)).unwrap();
    let mut history = HistoryStack::default();
    let mut retained = 0;
    for i in 0..=200 {
        let (qid, did, tick) = match i {
            0 => (qa, da, Tick(3)),
            1 => (qb, db, Tick(1)),
            _ => (qa, da, Tick(i)),
        };
        let op = if i == 0 {
            EditOp::UpdateQuatKey {
                track: qt,
                id: qid,
                tick,
                quat: identity,
                interp: QuatInterp::Slerp,
            }
        } else {
            EditOp::UpdateQuatHermiteKey {
                track: qt,
                id: qid,
                tick,
                quat: identity,
                interp: QuatInterp::CubicHermite,
                in_tangent: [i as f64; 4],
                out_tangent: [-1.; 4],
            }
        };
        let delta = EditDelta::new(
            &doc,
            vec![
                op,
                EditOp::UpdateDiscreteKey {
                    track: dt,
                    id: did,
                    tick,
                    payload: PayloadId(9),
                },
            ],
        );
        record(&mut doc, &mut history, EditOutcome::Changed(delta));
        if i == 1 {
            retained = history.total_bytes();
        }
        if i > 1 {
            assert_eq!(history.total_bytes(), retained);
        }
    }
    for _ in 0..2 {
        history.undo(&mut doc).unwrap().unwrap();
        let TrackKind::Quat(q) = doc.track(qt).unwrap().kind() else {
            unreachable!()
        };
        assert_eq!(q.dense_to_key(), [qa, qb]);
        assert_eq!(q.in_tangents(), [[0.; 4]; 2]);
        let TrackKind::Discrete(d) = doc.track(dt).unwrap().kind() else {
            unreachable!()
        };
        assert_eq!(d.dense_to_key(), [da, db]);
        assert_eq!(d.payloads(), [PayloadId(1), PayloadId(2)]);
        history.redo(&mut doc).unwrap().unwrap();
        let TrackKind::Quat(q) = doc.track(qt).unwrap().kind() else {
            unreachable!()
        };
        assert_eq!(q.dense_to_key(), [qb, qa]);
        assert_eq!(q.in_tangents(), [[1.; 4], [200.; 4]]);
        let TrackKind::Discrete(d) = doc.track(dt).unwrap().kind() else {
            unreachable!()
        };
        assert_eq!(d.dense_to_key(), [db, da]);
        assert_eq!(d.times(), [Tick(1), Tick(200)]);
    }
}

#[test]
fn properties_flags_and_timebase_share_bounded_damage() {
    let mut doc = setup(752);
    let (track, [_]) = add_curve(&mut doc, None, [key(0, 1.)]);
    let mut history = HistoryStack::default();
    let mut retained = 0;
    let initial = doc.timebase().frame_rate;
    for i in 1..=200 {
        let previous = doc.track(track).unwrap().properties();
        let mut properties = previous.clone();
        if i % 2 == 0 {
            properties.name = alloc::format!("curve {i}");
        } else {
            properties
                .flags
                .set(TrackFlags::SOLO, !previous.flags.contains(TrackFlags::SOLO));
        }
        let delta = EditDelta::new(&doc, vec![EditOp::SetTrackProperties { track, properties }]);
        record(&mut doc, &mut history, EditOutcome::Changed(delta));
        let mut timebase = doc.timebase().clone();
        timebase.frame_rate = FrameRate::try_new(if i % 2 == 0 { 25 } else { 24 }, 1).unwrap();
        let delta = EditDelta::new(&doc, vec![EditOp::SetTimebase { timebase }]);
        record(&mut doc, &mut history, EditOutcome::Changed(delta));
        if i == 2 {
            retained = history.total_bytes();
        }
        if i > 2 {
            assert_eq!(history.total_bytes(), retained);
        }
    }
    let undo = history.undo(&mut doc).unwrap().unwrap();
    assert!(undo.changes.timebase_changed);
    assert_eq!(doc.timebase().frame_rate, initial);
    let original = doc.track(track).unwrap().properties();
    assert_eq!(original.name, "");
    assert_eq!(original.flags, TrackFlags::default());
    history.redo(&mut doc).unwrap().unwrap();
    assert_eq!(doc.track(track).unwrap().properties().name, "curve 200");
    assert_eq!(doc.timebase().frame_rate.num(), 25);
}

#[test]
fn duplicate_rechecks_clipboard_and_nudges_ignore_filtered_markers() {
    let mut doc = setup(1001);
    let (track, [id]) = add_curve(&mut doc, None, [key(20, 1.)]);
    let (_, marker) = cue(&mut doc);
    let mut v = session(1);
    v.profile.arrow_step_mode = ArrowStepMode::Tick(Tick(1));
    v.selection.keys.push((track, id));
    let mut out = v
        .execute_command(&mut doc, Cmd::DuplicateSelection)
        .unwrap();
    let mut history = HistoryStack::default();
    v.set_edit_capabilities(&mut doc, Caps::KEY_EDIT).unwrap();
    assert!(
        v.apply_input_outcome(&mut doc, &mut history, &mut out)
            .is_err()
    );
    assert!(out.has_pending_action());
    assert_eq!(doc.curve_track(track).unwrap().times(), [Tick(20)]);
    v.set_edit_capabilities(&mut doc, Caps::full()).unwrap();
    v.selection.markers.push(marker);
    v.set_track_filter(
        &doc,
        TrackFilter {
            name_query: "absent".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        !v.execute_command(&mut doc, Cmd::NudgeRight)
            .unwrap()
            .has_pending_action()
    );
    assert_eq!(doc.marker(marker).unwrap().range, range(60, 90));
}

#[test]
fn peer_select_all_skips_breakdown_identity() {
    let mut doc = setup(1002);
    let (t, ids) = add_curve(&mut doc, None, [key(30, 1.), key(80, 2.)]);
    let mut owner = session(1);
    owner
        .begin_breakdown_scrub(&mut doc, &[t], Tick(50), None)
        .unwrap();
    owner.update_breakdown_scrub(&mut doc, 0.5).unwrap();
    let mut peer = session(2);
    peer.follow_active_preview = true;
    peer.execute_command(&mut doc, Cmd::SelectAll).unwrap();
    assert_eq!(peer.selection.keys, ids.map(|id| (t, id)));
}

#[test]
fn invalid_owned_snap_and_arrow_preferences_are_atomic() {
    let mut doc = setup(1003);
    let mut v = session(1);
    let initial = v.preferences();
    for case in 0..6 {
        let mut p = initial.clone();
        let snap = &mut p.profile.snap_policy;
        match case {
            0 => snap.hysteresis.release_px = snap.hysteresis.acquire_px - 1.,
            1 => snap.hysteresis.acquire_px = f32::NAN,
            2 | 3 => snap.value_snap_per_unit.push((
                crate::model::UnitTag::Custom(1),
                if case == 2 { 0. } else { f64::INFINITY },
            )),
            _ => p.profile.arrow_step_mode = ArrowStepMode::Tick(Tick(4 - case)),
        }
        assert!(v.apply_preferences(&mut doc, p).is_err());
        assert_eq!(v.preferences(), initial);
    }
}

#[cfg(feature = "serde")]
#[test]
fn duplicate_wire_chords_keep_the_last_command() {
    let mut map = KeyMap::empty();
    map.bind(TimelineKey::Plus, Mask::SHIFT, Cmd::ZoomOut);
    let mut wire = serde_json::to_value(&map).unwrap();
    map.bind(TimelineKey::Plus, Mask::SHIFT, Cmd::ZoomIn);
    wire["bindings"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::to_value(map.bindings()[0]).unwrap());
    assert_eq!(serde_json::from_value::<KeyMap>(wire).unwrap(), map);
}

#[test]
fn distinct_coalesced_sibling_moves_replay_exact_row_indices() {
    let mut doc = setup(1030);
    let [a, b, c] = core::array::from_fn(|_| doc.add_track(None, TrackKind::Group).unwrap());
    let mut history = HistoryStack::default();
    for track in [a, b] {
        let delta = EditDelta::new(
            &doc,
            vec![EditOp::MoveTrack {
                track,
                parent: None,
                insert_before: None,
            }],
        );
        record(&mut doc, &mut history, EditOutcome::Changed(delta));
    }
    assert_eq!(history.undo_len(), 2);
    for (track, from, to) in [(b, 2, 0), (a, 2, 0), (a, 0, 2), (b, 0, 2)] {
        let receipt = if from == 2 {
            history.undo(&mut doc)
        } else {
            history.redo(&mut doc)
        }
        .unwrap()
        .unwrap();
        let rows = &receipt.changes.rows;
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0].track, rows[0].old_index, rows[0].new_index),
            (track, Some(from), Some(to))
        );
    }
    assert_eq!(doc.root_tracks(), [c, a, b]);
}

#[test]
fn coalesced_transition_and_modifier_replacements_retain_one_inverse() {
    use crate::curve::CurveModifier;
    use crate::model::ClipPlacementPolicy;
    let mut doc = setup(1031);
    let t = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let a = clip(&mut doc, t, 20, 80);
    let b = clip(&mut doc, t, 60, 120);
    let edge = *doc.crossfade(t, a, b).unwrap();
    let (track, _) = add_curve(&mut doc, None, [key(0, 1.)]);
    let modifier = |step| CurveModifier::Stepped {
        step_ticks: Tick(step),
        offset_ticks: Tick::ZERO,
        range: None,
    };
    doc.edit_curve_track(track, |c| c.add_modifier(modifier(1)))
        .unwrap();
    let mut h = HistoryStack::default();
    let mut bytes = 0;
    for i in 1..=101 {
        let mut envelope = edge.envelope;
        envelope.rising_clip = if i % 2 == 1 { a } else { b };
        let delta = EditDelta::new(
            &doc,
            vec![
                EditOp::SetTransitionEnvelope {
                    transition: edge.id,
                    envelope,
                },
                EditOp::UpdateCurveModifier {
                    track,
                    index: 0,
                    modifier: modifier(i + 1),
                },
            ],
        );
        record(&mut doc, &mut h, EditOutcome::Changed(delta));
        if i == 1 {
            bytes = h.undo_bytes();
        }
        assert_eq!(h.undo_bytes(), bytes);
    }
    assert_eq!(h.undo_len(), 1);
    h.undo(&mut doc).unwrap().unwrap();
    assert_eq!(doc.transition(edge.id).unwrap().envelope, edge.envelope);
    assert_eq!(doc.curve_track(track).unwrap().modifiers(), [modifier(1)]);
    h.redo(&mut doc).unwrap().unwrap();
    assert_eq!(doc.transition(edge.id).unwrap().rising_clip(), a);
    assert_eq!(doc.curve_track(track).unwrap().modifiers(), [modifier(102)]);
}
