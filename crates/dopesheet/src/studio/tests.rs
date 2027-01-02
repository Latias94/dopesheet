use alloc::vec;

use super::*;
use crate::curve::{Interpolation, KeyTangent, TangentMode};
use crate::id::{DocId, PayloadId, SessionId};
use crate::interaction::{Modifiers, SelectionSet, TimelineKey, TimelineSession};
use crate::model::{
    ChannelRole, Clip, ClipTrack, CurveKey, CurveTrack, TimelineDoc, TrackFlags, TrackKind,
};
use crate::time::ruler::RulerMode;
use crate::time::{FLICKS_PER_SECOND, FrameRate, Tick, TickRange, Timebase};
use crate::transaction::apply_delta;
use crate::view::{Viewport2D, VisibleTrackKind, VisibleTrackRow};

fn sample_key(tick: i64, value: f64, interp: Interpolation, mode: TangentMode) -> CurveKey {
    CurveKey::new(
        Tick(tick),
        value,
        KeyTangent {
            interpolation: interp,
            tangent_mode: mode,
            ..KeyTangent::default()
        },
    )
}

#[test]
fn palette_splits_playhead_selection_and_resolves_channel_roles() {
    for p in [
        TimelinePalette::dark_studio(),
        TimelinePalette::light_studio(),
        TimelinePalette::high_contrast(),
    ] {
        assert_ne!(p.playhead, p.selection);
        assert_ne!(p.axis_x, p.axis_y);
        assert_ne!(p.axis_y, p.axis_z);
        for mode in [
            TangentMode::AutoClamped,
            TangentMode::Auto,
            TangentMode::Vector,
            TangentMode::Aligned,
            TangentMode::Free,
        ] {
            assert_eq!(p.tangent_color(mode).a, 255);
        }
        let mut row = VisibleTrackRow {
            track_id: crate::TrackId::from_raw(0, 1),
            track_rev: 0,
            row_index: 0,
            depth: 0,
            kind: VisibleTrackKind::Curve,
            color_token: 0,
            collapsed: false,
            muted: false,
            inherited_muted: false,
            solo: false,
            solo_dimmed: false,
            locked: false,
            effective_locked: false,
            has_modifiers: false,
            curve_pinned: false,
            ruler_pinned: false,
            name_match: None,
            channel_role: Some(ChannelRole::AxisX),
            row_y_px: 28.0,
            content_y_px: 0.0,
            height_px: 24.0,
            unit: crate::model::UnitTag::default(),
        };
        assert_eq!(p.track_accent(&row), p.axis_x);
        row.channel_role = None;
        assert_eq!(p.track_accent(&row), p.curve_colors[0]);
    }
}

#[test]
fn split_layout_biases_sash_inside_header_and_focus_arbitration_precedence() {
    let layout = SplitLayout::default();
    assert_eq!(layout.vertical_split_ratio, 0.52);
    let r = layout.resolve(1000.0);
    assert_eq!(r.header_x, (0.0, 220.0));
    assert_eq!(r.sash_x, (216.0, 220.0));
    assert_eq!(r.canvas_x, (220.0, 1000.0));

    // ActiveGesture > ActiveTextInput > OpenPopup > Canvas.
    let d1 = FocusArbitration::decide(FocusState {
        active_gesture: true,
        active_text_input: true,
        open_popup: true,
        canvas_hovered: true,
        canvas_focused: true,
    });
    assert_eq!(d1.owner, FocusOwner::ActiveGesture);
    assert!(d1.route_keyboard_to_canvas);

    let d2 = FocusArbitration::decide(FocusState {
        active_gesture: false,
        active_text_input: true,
        open_popup: true,
        canvas_hovered: true,
        canvas_focused: true,
    });
    assert_eq!(d2.owner, FocusOwner::ActiveTextInput);
    assert!(!d2.route_keyboard_to_canvas);
    assert!(!d2.allow_shortcuts);

    let d3 = FocusArbitration::decide(FocusState {
        active_gesture: false,
        active_text_input: false,
        open_popup: true,
        canvas_hovered: true,
        canvas_focused: true,
    });
    assert_eq!(d3.owner, FocusOwner::OpenPopup);
    assert!(!d3.allow_wheel_zoom);

    assert!(key_allows_repeat(TimelineKey::Left));
    assert!(!key_allows_repeat(TimelineKey::Space));
    assert!(!key_allows_repeat(TimelineKey::KeyZ));
    assert!(!key_allows_repeat(TimelineKey::Escape));
}

#[test]
fn inspector_uniform_mixed_batch_and_ruler_mode_parsing() {
    let mut doc = TimelineDoc::new(DocId(1));
    let mut c = CurveTrack::default();
    let k1 = c
        .insert_key(sample_key(
            100,
            1.5,
            Interpolation::Linear,
            TangentMode::Auto,
        ))
        .unwrap();
    let k2 = c
        .insert_key(sample_key(
            200,
            1.5,
            Interpolation::CubicBezier,
            TangentMode::Auto,
        ))
        .unwrap();
    let t = doc.add_track(None, TrackKind::Curve(c)).unwrap();
    let sel = SelectionSet {
        keys: vec![(t, k1), (t, k2)],
        ..SelectionSet::default()
    };
    let SelectionInspection::Keys(snap) = InspectorModel::inspect(&doc, &sel) else {
        panic!("expected keys inspection");
    };
    assert_eq!(snap.count, 2);
    assert_eq!(snap.tick, FieldValue::Mixed);
    assert_eq!(snap.value, FieldValue::Uniform(1.5));
    assert_eq!(snap.interpolation, FieldValue::Mixed);
    assert_eq!(snap.tangent_mode, FieldValue::Uniform(TangentMode::Auto));

    // Atomic batch value write updates both selected keys in one delta.
    let delta = InspectorModel::plan_set_curve_key_value(&doc, &sel.keys, 3.25)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(delta.forward_ops.len(), 2);
    apply_delta(&mut doc, &delta).unwrap();
    assert_eq!(doc.curve_track(t).unwrap().key(k1).unwrap().value, 3.25);
    assert_eq!(doc.curve_track(t).unwrap().key(k2).unwrap().value, 3.25);

    // RulerMode parsing across Frames, Seconds, and SMPTE.
    let tb = Timebase {
        ticks_per_second: FLICKS_PER_SECOND,
        frame_rate: FrameRate::FPS_24,
        ..Timebase::default()
    };
    assert_eq!(
        InspectorModel::parse_tick(&tb, RulerMode::Frames, "24").unwrap(),
        Tick(FLICKS_PER_SECOND)
    );
    assert_eq!(
        InspectorModel::parse_tick(&tb, RulerMode::Seconds, "1.5s").unwrap(),
        Tick(FLICKS_PER_SECOND + FLICKS_PER_SECOND / 2)
    );
    assert_eq!(
        InspectorModel::parse_tick(&tb, RulerMode::Smpte { drop_frame: false }, "00:00:02:00")
            .unwrap(),
        Tick(FLICKS_PER_SECOND * 2)
    );

    // Musical round-trip (format_tick -> parse_tick) including bar:beat and bar:beat.sub.
    let mut lbl = crate::format::StackLabel::<32>::new();
    let beat2 = tb
        .tempo_map
        .beat_to_tick_real(1.5)
        .unwrap()
        .round_tick()
        .unwrap();
    InspectorModel::format_tick(&tb, RulerMode::Musical, beat2, &mut lbl);
    assert_eq!(
        InspectorModel::parse_tick(&tb, RulerMode::Musical, lbl.as_str()).unwrap(),
        beat2
    );
    assert!(InspectorModel::parse_tick(&tb, RulerMode::Seconds, "1:-30").is_err());
    assert!(
        InspectorModel::parse_tick(&tb, RulerMode::Smpte { drop_frame: true }, "00;01:00:02")
            .is_err()
    );

    // TextEditState blur-commit vs Escape-cancel.
    let mut text = TextEditState::new();
    text.begin(1, "1.5");
    text.draft_mut().push('0');
    assert_eq!(text.step(1, false, false, false), TextEditOutcome::Commit);
    text.begin(2, "9.0");
    text.draft_mut().push('9');
    assert_eq!(text.step(2, true, false, true), TextEditOutcome::Cancel);
    assert!(!text.is_active());
}

#[test]
fn outliner_shift_range_atomic_flag_paint_and_three_zone_reparent() {
    let mut doc = TimelineDoc::new(DocId(2));
    let g = doc.add_track(None, TrackKind::Group).unwrap();
    let t1 = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let t2 = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let t3 = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();

    let mut outliner = OutlinerController::new();
    // Atomic M/S/L Drag-Paint across t1, t2, t3 => one EditDelta with 3 ops.
    outliner.begin_flag_paint(&doc, t1, OutlinerFlag::Muted, true);
    assert!(outliner.paint_visit_track(&doc, t2));
    assert!(!outliner.paint_visit_track(&doc, t2));
    assert!(outliner.paint_visit_track(&doc, t3));
    assert_eq!(
        outliner.painted_flag_override(t2, OutlinerFlag::Muted),
        Some(true)
    );
    let delta = outliner
        .finish_flag_paint(&doc)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(delta.forward_ops.len(), 3);
    apply_delta(&mut doc, &delta).unwrap();
    for tid in [t1, t2, t3] {
        assert!(
            doc.track(tid)
                .unwrap()
                .properties()
                .flags
                .contains(TrackFlags::MUTE)
        );
    }

    // 3-zone reparent drop into Group, plus dropping existing child onto its own parent group.
    assert_eq!(
        OutlinerController::compute_drop_zone(100.0, 24.0, 112.0, VisibleTrackKind::Group),
        DropZone::InsideGroup
    );
    outliner.begin_reparent_drag(t3);
    let move_delta = outliner
        .finish_reparent_drop(&doc, g, DropZone::InsideGroup)
        .unwrap()
        .into_inner()
        .unwrap();
    apply_delta(&mut doc, &move_delta).unwrap();
    assert_eq!(doc.track(t3).unwrap().parent(), Some(g));
    outliner.begin_reparent_drag(t3);
    assert!(
        outliner
            .finish_reparent_drop(&doc, g, DropZone::InsideGroup)
            .is_ok()
    );

    // Shift range selection across visible rows.
    let rows = vec![g, t1, t2]
        .into_iter()
        .enumerate()
        .map(|(i, track_id)| VisibleTrackRow {
            track_id,
            track_rev: 0,
            row_index: i as u32,
            depth: 0,
            kind: VisibleTrackKind::Curve,
            color_token: 0,
            collapsed: false,
            muted: false,
            inherited_muted: false,
            solo: false,
            solo_dimmed: false,
            locked: false,
            effective_locked: false,
            has_modifiers: false,
            curve_pinned: false,
            ruler_pinned: false,
            name_match: None,
            channel_role: None,
            row_y_px: 28.0 + (i as f32) * 24.0,
            content_y_px: (i as f32) * 24.0,
            height_px: 24.0,
            unit: crate::model::UnitTag::default(),
        })
        .collect::<alloc::vec::Vec<_>>();
    let s1 = outliner.click_track(&rows, &SelectionSet::default(), g, Modifiers::default());
    assert_eq!(s1.tracks, vec![g]);
    let s2 = outliner.click_track(
        &rows,
        &s1,
        t2,
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    assert_eq!(s2.tracks, vec![g, t1, t2]);
}

#[test]
fn context_menu_preserves_multiselection_and_resets_clip_fades() {
    let mut doc = TimelineDoc::new(DocId(3));
    let ct = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut clip = Clip::new(
        TickRange::try_new(Tick(50), Tick(100)).unwrap(),
        Tick(0),
        FrameRate::default(),
        PayloadId(1),
    )
    .unwrap();
    clip.set_fade_duration(true, Tick(20)).unwrap();
    let cid = doc.add_clip(ct, clip).unwrap();

    let mut session = TimelineSession::new(
        SessionId(1),
        Viewport2D {
            time_spanned: 400.0,
            canvas_px: (400.0, 200.0),
            ..Viewport2D::default()
        },
    );
    session.selection.clips.push(cid);

    let mut menu = ContextMenuModel::new();
    let locked = menu.lock_target(&doc, &session, (100.0, 40.0)).unwrap();
    assert_eq!(locked.kind, ContextKind::Clip);
    assert_eq!(locked.target_clips, vec![cid]);

    let ContextActionPlan::Edit { delta, .. } = menu
        .plan_action(&doc, None, StudioContextAction::ResetClipFades)
        .unwrap()
    else {
        panic!("expected ResetClipFades edit");
    };
    apply_delta(&mut doc, &delta).unwrap();
    assert_eq!(doc.clip(cid).unwrap().fade_in_duration(), Tick::ZERO);
}
