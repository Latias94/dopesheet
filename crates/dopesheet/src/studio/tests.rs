use alloc::{string::String, vec};

use super::*;
use crate::curve::{
    AngleUnit, EulerOrder, Interpolation, KeyTangent, QuatInterp, TangentFlags, TangentMode,
};
use crate::id::{DocId, PayloadId, SessionId};
use crate::interaction::{
    ActiveDragFeedback, BreadcrumbItem, ClipEditKind, CurveSculptMode, DragFeedbackKind,
    EditToolMode, Modifiers, PlayheadFollowMode, SelectionSet, TimelineKey, TimelineSession,
};
use crate::model::{
    ChannelGroup, ChannelRole, Clip, ClipTrack, CurveKey, CurveTrack, DiscreteKind, DiscreteTrack,
    FadeCurve, KeyframeType, Marker, MarkerTrack, PayloadMeta, PayloadMetaKey, QuatTrack,
    TimelineDoc, TrackFlags, TrackKind, UnitTag,
};
use crate::nle::{EditFeasibility, FadeSide};
use crate::time::ruler::RulerMode;
use crate::time::{FLICKS_PER_SECOND, FrameRate, Tick, TickRange, Timebase};
use crate::transaction::{HistoryStack, apply_delta};
use crate::view::{
    CurveIsolationMode, ExtrapolationVisibility, QuatGraphMode, RangeBarConfig, TangentSide,
    TrackFilter, TrackKindFilter, ViewMode, Viewport2D, VisibleTrackKind, VisibleTrackRow,
    YAxisMode,
};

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
fn palette_splits_playhead_selection_resolves_v08_tokens_and_serializes_json() {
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
        assert_eq!(p.keyframe_type_color(KeyframeType::Keyframe), None);
        assert_eq!(
            p.keyframe_type_color(KeyframeType::Breakdown),
            Some(p.key_breakdown)
        );
        assert_eq!(
            p.keyframe_type_color(KeyframeType::Extreme),
            Some(p.key_extreme)
        );
        assert_eq!(
            p.keyframe_type_color(KeyframeType::Jitter),
            Some(p.key_jitter)
        );
        assert_eq!(
            p.keyframe_type_color(KeyframeType::MovingHold),
            Some(p.key_moving_hold)
        );

        // Discrete & marker palette helpers + direct RGB24 tokens
        assert_eq!(p.discrete_color(0), p.discrete_palette[0]);
        assert_eq!(p.discrete_color(9), p.discrete_palette[1]);
        assert_eq!(
            p.discrete_color(0x8000_0000 | 0x12_3456),
            Rgba8::rgb(0x12_3456)
        );
        assert_eq!(p.marker_palette_color(0), p.marker);
        assert_eq!(p.marker_palette_color(1), p.marker_palette[0]);
        assert_eq!(p.marker_palette_color(8), p.marker_palette[7]);
        assert_eq!(
            p.marker_palette_color(0x8000_0000 | 0xAB_CDEF),
            Rgba8::rgb(0xAB_CDEF)
        );
        assert_eq!(p.quat_component_color(0), p.quat_x);
        assert_eq!(p.quat_component_color(1), p.quat_y);
        assert_eq!(p.quat_component_color(2), p.quat_z);
        assert_eq!(p.quat_component_color(3), p.quat_w);
        assert_eq!(p.quat_component_color(4), p.quat_velocity);

        let json = p.to_json_string();
        assert!(json.starts_with('{') && json.ends_with('}'));
        for key in [
            "\"playhead\":",
            "\"selection\":",
            "\"tangent_colors\":[",
            "\"axis_colors\":[",
            "\"curve_colors\":[",
            "\"key_breakdown\":",
            "\"ghost_curve\":",
            "\"razor_line\":",
            "\"quat_colors\":[",
            "\"discrete_palette\":[",
            "\"marker_palette\":[",
            "\"subseq_curtain\":",
            "\"search_highlight\":",
        ] {
            assert!(json.contains(key), "missing key {key} in palette json");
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
            row_pinned: false,
            ruler_pinned: false,
            name_match: None,
            channel_role: Some(ChannelRole::AxisX),
            row_y_px: 28.0,
            content_y_px: 0.0,
            height_px: 24.0,
            unit: UnitTag::default(),
        };
        assert_eq!(p.track_accent(&row), p.axis_x);
        row.channel_role = None;
        assert_eq!(p.track_accent(&row), p.curve_colors[0]);
    }
}

#[test]
fn split_layout_focus_ring_and_focus_arbitration_precedence() {
    let layout = SplitLayout::default();
    assert_eq!(layout.vertical_split_ratio, 0.52);
    let r = layout.resolve(1000.0);
    assert_eq!(r.header_x, (0.0, 220.0));
    assert_eq!(r.sash_x, (216.0, 220.0));
    assert_eq!(r.canvas_x, (220.0, 1000.0));

    // StudioFocusRing Tab / Shift+Tab without and with Breadcrumb.
    let mut ring = StudioFocusRing::new(false);
    ring.set(StudioRegion::Toolbar);
    assert_eq!(ring.next(), StudioRegion::Outliner);
    assert_eq!(ring.next(), StudioRegion::TimelineCanvas);
    assert_eq!(ring.next(), StudioRegion::Inspector);
    assert_eq!(ring.next(), StudioRegion::Toolbar);
    assert_eq!(ring.prev(), StudioRegion::Inspector);
    assert_eq!(ring.prev(), StudioRegion::TimelineCanvas);
    assert_eq!(ring.prev(), StudioRegion::Outliner);
    assert_eq!(ring.prev(), StudioRegion::Toolbar);

    ring.set_has_breadcrumb(true);
    assert_eq!(ring.next(), StudioRegion::Breadcrumb);
    assert_eq!(ring.next(), StudioRegion::Outliner);
    assert_eq!(ring.prev(), StudioRegion::Breadcrumb);
    ring.set_has_breadcrumb(false);
    assert_eq!(ring.active, StudioRegion::Outliner);

    // ActiveGesture > InlineRename > ActiveTextInput > OpenPopup > Canvas.
    let full = FocusState {
        active_gesture: true,
        active_text_input: true,
        open_popup: true,
        canvas_hovered: true,
        canvas_focused: true,
    };
    let d1 = FocusArbitration::decide_with_inline_rename(full, true);
    assert_eq!(d1.owner, FocusOwner::ActiveGesture);
    assert!(d1.route_keyboard_to_canvas);

    let d_rename = FocusArbitration::decide_with_inline_rename(
        FocusState {
            active_gesture: false,
            ..full
        },
        true,
    );
    assert_eq!(d_rename.owner, FocusOwner::InlineRename);
    assert!(!d_rename.route_keyboard_to_canvas);
    assert!(!d_rename.allow_shortcuts);
    assert_eq!(
        FocusArbitration::handle_tab(
            &mut ring,
            FocusState {
                active_gesture: false,
                active_text_input: false,
                open_popup: false,
                canvas_hovered: true,
                canvas_focused: true,
            },
            true,
            false
        ),
        None
    );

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

    assert_eq!(
        FocusArbitration::handle_tab(
            &mut ring,
            FocusState {
                canvas_focused: true,
                ..FocusState::default()
            },
            false,
            false
        ),
        Some(StudioRegion::TimelineCanvas)
    );

    assert!(key_allows_repeat(TimelineKey::Left));
    assert!(!key_allows_repeat(TimelineKey::Space));
    assert!(!key_allows_repeat(TimelineKey::KeyZ));
    assert!(!key_allows_repeat(TimelineKey::Escape));
}

#[test]
fn inspector_v08_fields_compound_discrete_quat_and_scoped_text_edit() {
    let mut doc = TimelineDoc::new(DocId(1));
    let mut c = CurveTrack::default();
    let mut k1_data = sample_key(100, 1.5, Interpolation::Linear, TangentMode::Auto);
    k1_data.tangent.flags = TangentFlags::WEIGHTED;
    let k1 = c.insert_key(k1_data).unwrap();
    c.set_key_type(k1, KeyframeType::Breakdown).unwrap();
    let mut k2_data = sample_key(200, 1.5, Interpolation::CubicBezier, TangentMode::Auto);
    k2_data.tangent.flags = TangentFlags::WEIGHTED | TangentFlags::MIRRORED_WEIGHT;
    let k2 = c.insert_key(k2_data).unwrap();
    c.set_key_type(k2, KeyframeType::Breakdown).unwrap();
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
    assert_eq!(snap.key_type, FieldValue::Uniform(KeyframeType::Breakdown));
    assert_eq!(snap.weighted, FieldValue::Uniform(true));
    assert_eq!(snap.mirrored_weight, FieldValue::Mixed);
    assert!(!snap.is_quat);
    assert!(!snap.is_discrete);

    // Atomic batch value write updates both selected keys in one delta.
    let delta = InspectorModel::plan_set_curve_key_value(&doc, &sel.keys, 3.25)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(delta.forward_ops.len(), 2);
    apply_delta(&mut doc, &delta).unwrap();
    assert_eq!(doc.curve_track(t).unwrap().key(k1).unwrap().value, 3.25);
    assert_eq!(doc.curve_track(t).unwrap().key(k2).unwrap().value, 3.25);

    // Compound ColorRgba inspection + atomic value edit.
    let ch_r = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let ch_g = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let ch_b = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let ch_a = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let _gid = doc
        .add_channel_group(ChannelGroup::ColorRgba([ch_r, ch_g, ch_b, ch_a]))
        .unwrap();
    let color_sel = SelectionSet {
        tracks: vec![ch_r, ch_g],
        ..SelectionSet::default()
    };
    let comp = InspectorModel::inspect_compound(&doc, &color_sel, Tick(50)).unwrap();
    assert!(comp.is_color_rgba);
    assert!(!comp.is_euler);
    assert_eq!(comp.track_ids, vec![ch_r, ch_g, ch_b, ch_a]);
    let comp_delta = InspectorModel::plan_set_compound_values(&doc, &comp, &[1.0, 0.5, 0.25, 1.0])
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(comp_delta.forward_ops.len(), 4);
    apply_delta(&mut doc, &comp_delta).unwrap();
    let comp_after = InspectorModel::inspect_compound(&doc, &color_sel, Tick(50)).unwrap();
    assert_eq!(comp_after.authored_values, vec![1.0, 0.5, 0.25, 1.0]);
    assert_eq!(comp_after.evaluated_values, vec![1.0, 0.5, 0.25, 1.0]);

    // Discrete track + key inspection.
    let mut dt = DiscreteTrack::default();
    dt.set_kind(DiscreteKind::Enum);
    let dk = dt.insert_key(Tick(10), PayloadId(7)).unwrap();
    let d_tid = doc.add_track(None, TrackKind::Discrete(dt)).unwrap();
    let meta_delta = crate::interaction::plan_upsert_payload_meta(
        &doc,
        PayloadMetaKey::Track(d_tid, PayloadId(7)),
        PayloadMeta {
            label: String::from("Walk"),
            color_token: 2,
        },
    )
    .unwrap();
    apply_delta(&mut doc, &meta_delta).unwrap();
    let d_snap = InspectorModel::inspect_discrete_track(&doc, d_tid).unwrap();
    assert_eq!(d_snap.kind, DiscreteKind::Enum);
    assert_eq!(d_snap.meta_entries.len(), 1);
    let d_key_snap = InspectorModel::inspect_keys(&doc, &[(d_tid, dk)]);
    assert!(d_key_snap.is_discrete);
    assert_eq!(
        d_key_snap.discrete_payload,
        FieldValue::Uniform(PayloadId(7))
    );

    // Quat track discontinuity detection + key inspection.
    let mut qt = QuatTrack::default();
    let qk1 = qt
        .insert_key(Tick(0), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
        .unwrap();
    let _qk2 = qt
        .insert_key(Tick(100), [0.0, 0.0, 0.0, -1.0], QuatInterp::Slerp)
        .unwrap();
    let q_tid = doc.add_track(None, TrackKind::Quat(qt)).unwrap();
    let q_snap = InspectorModel::inspect_quat_track(&doc, q_tid).unwrap();
    assert_eq!(q_snap.discontinuity_count, 1);
    let q_key_snap = InspectorModel::inspect_keys(&doc, &[(q_tid, qk1)]);
    assert!(q_key_snap.is_quat);
    assert_eq!(
        q_key_snap.quat_interp,
        FieldValue::Uniform(QuatInterp::Slerp)
    );

    // Range marker & clip v0.8 snapshots.
    let mt = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let mut marker = Marker::new(
        TickRange::try_new(Tick(10), Tick(90)).unwrap(),
        PayloadId(1),
        String::from("Intro"),
    );
    marker.color_token = 3;
    let mid = doc.add_marker(mt, marker).unwrap();
    let m_snap = InspectorModel::inspect_markers(&doc, &[mid]);
    assert!(m_snap.is_range);
    assert_eq!(m_snap.color_token, FieldValue::Uniform(3));

    let ct = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut clip = Clip::new(
        TickRange::try_new(Tick(0), Tick(100)).unwrap(),
        Tick(25),
        FrameRate::default(),
        PayloadId(9),
    )
    .unwrap();
    clip.available_range = Some(TickRange::try_new(Tick(0), Tick(500)).unwrap());
    let cid = doc.add_clip(ct, clip).unwrap();
    let c_snap = InspectorModel::inspect_clips(&doc, &[cid]);
    assert_eq!(c_snap.source_in, FieldValue::Uniform(Tick(25)));
    assert!(c_snap.has_media_bounds);
    assert!(!c_snap.has_curve_warp);

    // RulerMode parsing across Frames, Seconds, SMPTE, Musical.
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

    // ScopedTextEdit discards stale drafts automatically when selection or document changes.
    let s1 = SelectionKey::from_selection(&sel);
    let s2 = SelectionKey::from_selection(&color_sel);
    assert_ne!(s1, s2);
    let mut scoped = ScopedTextEdit::new();
    scoped.begin(&doc, s1, 10, "3.25");
    scoped.draft_mut().push('9');
    assert_eq!(
        scoped.step(&doc, s2, 10, false, false, false),
        TextEditOutcome::Cancel
    );
    assert!(!scoped.is_active());
    scoped.begin(&doc, s2, 10, "1.0");
    scoped.draft_mut().push('5');
    assert_eq!(
        scoped.step(&doc, s2, 10, false, false, false),
        TextEditOutcome::Commit
    );
}

#[test]
fn outliner_rename_filter_chips_pinning_flag_paint_and_reparent() {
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
    let mt = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();

    // InlineRenameState rejects locked/missing, validates empty, commits valid rename.
    let mut rename = InlineRenameState::new();
    assert!(!rename.begin(&doc, crate::TrackId::from_raw(999, 1)));
    assert!(rename.begin(&doc, t1));
    rename.set_buffer("   ");
    assert!(rename.commit(&doc).is_err());
    rename.set_buffer("Arm.L");
    let rename_delta = rename.commit(&doc).unwrap().unwrap();
    apply_delta(&mut doc, &rename_delta).unwrap();
    assert_eq!(doc.track(t1).unwrap().properties().name, "Arm.L");
    assert!(!rename.is_active());

    // Ruler pin toggle on Marker track vs non-marker rejection.
    assert!(OutlinerController::plan_toggle_ruler_pinned(&doc, t1).is_err());
    let pin_delta = OutlinerController::plan_toggle_ruler_pinned(&doc, mt)
        .unwrap()
        .unwrap();
    apply_delta(&mut doc, &pin_delta).unwrap();
    assert!(
        doc.track(mt)
            .unwrap()
            .properties()
            .flags
            .contains(TrackFlags::RULER_PINNED)
    );

    // Pane-local curve pin toggle.
    let mut session = TimelineSession::new(SessionId(1), Viewport2D::default());
    assert!(OutlinerController::toggle_curve_pin(&mut session, t1));
    assert!(session.pinned_curves.contains(&t1));
    assert!(!OutlinerController::toggle_curve_pin(&mut session, t1));

    // FilterChipState round-trip & chip counting.
    let mut chips = FilterChipState::from_filter(&TrackFilter::default());
    assert_eq!(chips.active_chip_count(), 0);
    chips.toggle_kind(TrackKindFilter::CURVE);
    chips.toggle_kind(TrackKindFilter::QUAT);
    chips.toggle_modifiers_only();
    chips.cycle_locked_filter();
    assert_eq!(chips.locked_filter, Some(true));
    assert_eq!(chips.active_chip_count(), 4);
    chips.cycle_locked_filter();
    assert_eq!(chips.locked_filter, Some(false));
    let tf = chips.to_filter();
    assert_eq!(FilterChipState::from_filter(&tf), chips);
    chips.clear_all();
    assert_eq!(chips.active_chip_count(), 0);

    // Atomic M/S/L Drag-Paint across t1, t2, t3 => one EditDelta with 3 ops.
    let mut outliner = OutlinerController::new();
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

    // 3-zone reparent drop into Group.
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
            row_pinned: false,
            ruler_pinned: false,
            name_match: None,
            channel_role: None,
            row_y_px: 28.0 + (i as f32) * 24.0,
            content_y_px: (i as f32) * 24.0,
            height_px: 24.0,
            unit: UnitTag::default(),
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
fn context_menu_builds_entries_and_executes_v08_actions() {
    let mut doc = TimelineDoc::new(DocId(3));
    let mut c = CurveTrack::default();
    let k1 = c
        .insert_key(sample_key(
            50,
            1.0,
            Interpolation::CubicBezier,
            TangentMode::Auto,
        ))
        .unwrap();
    let _k2 = c
        .insert_key(sample_key(
            150,
            2.0,
            Interpolation::CubicBezier,
            TangentMode::Auto,
        ))
        .unwrap();
    let ct_curve = doc.add_track(None, TrackKind::Curve(c)).unwrap();

    let ct_clip = doc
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
    let cid = doc.add_clip(ct_clip, clip).unwrap();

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
    // Row 0 is curve track (y=28..52), Row 1 is clip track (y=52..76).
    let locked = menu.lock_target(&doc, &session, (100.0, 64.0)).unwrap();
    assert_eq!(locked.kind, ContextKind::Clip);
    assert_eq!(locked.target_clips, vec![cid]);

    let clip_entries = menu.build_menu_entries(&doc, &session, ContextKind::Clip);
    assert_ne!(clip_entries.len(), 0);

    // Execute EnableClipTimeWarpCurve + DrillIntoSubSequence + ResetClipFades.
    let ContextExecutionPlan::DrillIntoClip(drilled) = menu
        .execute_action(
            &doc,
            &mut session,
            None,
            StudioContextAction::DrillIntoSubSequence(cid),
        )
        .unwrap()
    else {
        panic!("expected DrillIntoClip");
    };
    assert_eq!(drilled, cid);

    let ContextActionPlan::Edit { delta, .. } = menu
        .plan_action(&doc, None, StudioContextAction::ResetClipFades)
        .unwrap()
    else {
        panic!("expected ResetClipFades edit");
    };
    apply_delta(&mut doc, &delta).unwrap();
    assert_eq!(doc.clip(cid).unwrap().fade_in_duration(), Tick::ZERO);

    // Lock curve key target (x=50, y=40).
    let locked_key = menu.lock_target(&doc, &session, (50.0, 40.0)).unwrap();
    assert_eq!(locked_key.kind, ContextKind::Key);
    assert_eq!(locked_key.primary_key, Some(k1));
    let key_entries = menu.build_menu_entries(&doc, &session, ContextKind::Key);
    assert_ne!(key_entries.len(), 0);

    // KeyframeType edit via execute_action.
    let ContextExecutionPlan::Edit {
        delta: kt_delta, ..
    } = menu
        .execute_action(
            &doc,
            &mut session,
            None,
            StudioContextAction::SetKeyframeType(KeyframeType::Extreme),
        )
        .unwrap()
    else {
        panic!("expected SetKeyframeType edit");
    };
    apply_delta(&mut doc, &kt_delta).unwrap();
    assert_eq!(
        doc.curve_track(ct_curve).unwrap().key_type(k1),
        KeyframeType::Extreme
    );

    // Session-only Ghost capture, toggle, pin, isolation, and BeginRename.
    let _ = menu.lock_target(&doc, &session, (50.0, 40.0)).unwrap();
    assert!(matches!(
        menu.execute_action(
            &doc,
            &mut session,
            None,
            StudioContextAction::CaptureGhostCurves
        )
        .unwrap(),
        ContextExecutionPlan::SessionOnly
    ));
    assert_eq!(session.ghost_curves().len(), 1);
    assert!(matches!(
        menu.execute_action(
            &doc,
            &mut session,
            None,
            StudioContextAction::TogglePinCurve(ct_curve)
        )
        .unwrap(),
        ContextExecutionPlan::SessionOnly
    ));
    assert!(session.pinned_curves.contains(&ct_curve));
    assert!(matches!(
        menu.execute_action(
            &doc,
            &mut session,
            None,
            StudioContextAction::SetCurveIsolation(CurveIsolationMode::DimUnpinned)
        )
        .unwrap(),
        ContextExecutionPlan::SessionOnly
    ));
    assert_eq!(session.curve_isolation, CurveIsolationMode::DimUnpinned);
    assert!(matches!(
        menu.execute_action(
            &doc,
            &mut session,
            None,
            StudioContextAction::RenameTrack(ct_curve)
        )
        .unwrap(),
        ContextExecutionPlan::BeginRename(id) if id == ct_curve
    ));

    // Euler filter on an Euler group.
    let tx = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let ty = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let tz = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    doc.add_channel_group(ChannelGroup::Euler {
        tracks: [tx, ty, tz],
        order: EulerOrder::Xyz,
        unit: AngleUnit::Degrees,
    })
    .unwrap();
    assert_ne!(
        menu.build_menu_entries(&doc, &session, ContextKind::TrackRow)
            .len(),
        0
    );
}

#[test]
fn toolbar_breadcrumb_curve_field_and_history_models() {
    let mut doc = TimelineDoc::new(DocId(4));
    let mut c = CurveTrack::default();
    c.insert_key(sample_key(0, 1.0, Interpolation::Linear, TangentMode::Auto))
        .unwrap();
    let _t = doc.add_track(None, TrackKind::Curve(c)).unwrap();
    let mut session = TimelineSession::new(SessionId(1), Viewport2D::default());

    assert!(
        apply_toolbar_action(
            &mut session,
            &mut doc,
            ToolbarAction::SetToolMode(EditToolMode::Razor)
        )
        .unwrap()
    );
    assert!(apply_toolbar_action(&mut session, &mut doc, ToolbarAction::ToggleSnap).unwrap());
    assert!(
        apply_toolbar_action(&mut session, &mut doc, ToolbarAction::CycleExtrapolation).unwrap()
    );
    assert!(
        apply_toolbar_action(
            &mut session,
            &mut doc,
            ToolbarAction::SetQuatGraphMode(QuatGraphMode::AngularVelocityDeg)
        )
        .unwrap()
    );
    assert!(
        apply_toolbar_action(&mut session, &mut doc, ToolbarAction::CycleCurveIsolation).unwrap()
    );
    assert!(apply_toolbar_action(&mut session, &mut doc, ToolbarAction::CaptureGhosts).unwrap());
    assert!(apply_toolbar_action(&mut session, &mut doc, ToolbarAction::ToggleGhosts).unwrap());
    assert!(
        apply_toolbar_action(&mut session, &mut doc, ToolbarAction::ToggleClipWarpOverlay).unwrap()
    );
    assert!(apply_toolbar_action(&mut session, &mut doc, ToolbarAction::CycleFollowMode).unwrap());
    assert!(apply_toolbar_action(&mut session, &mut doc, ToolbarAction::ToggleLoop).unwrap());
    assert!(apply_toolbar_action(&mut session, &mut doc, ToolbarAction::ToggleRetimeCage).unwrap());
    assert!(
        apply_toolbar_action(
            &mut session,
            &mut doc,
            ToolbarAction::SetViewMode(ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            })
        )
        .unwrap()
    );

    let state = ToolbarState::from_session(&session);
    assert_eq!(state.tool_mode, EditToolMode::Razor);
    assert_eq!(
        state.extrapolation_visibility,
        ExtrapolationVisibility::NonHoldOnly
    );
    assert_eq!(state.quat_graph_mode, QuatGraphMode::AngularVelocityDeg);
    assert_eq!(state.curve_isolation, CurveIsolationMode::SoloPinned);
    assert!(state.has_ghost_curves);
    assert!(!state.ghost_curves_visible);
    assert!(state.show_clip_warp_overlay);
    assert_eq!(state.follow_mode, PlayheadFollowMode::Page);
    assert!(state.loop_enabled);
    assert!(state.retime_cage_enabled);
    assert!(apply_toolbar_action(&mut session, &mut doc, ToolbarAction::ClearGhosts).unwrap());
    assert!(!ToolbarState::from_session(&session).has_ghost_curves);

    // BreadcrumbBarModel.
    let root_only = BreadcrumbBarModel::from_items(vec![BreadcrumbItem {
        depth: 0,
        doc_id: DocId(1),
        label: String::from("Master"),
        clip_id: None,
        active_range: None,
    }]);
    assert!(!root_only.is_nested());
    assert!(!root_only.can_pop());
    assert_eq!(root_only.target_depth_for_click(0), None);

    let nested = BreadcrumbBarModel::from_items(vec![
        BreadcrumbItem {
            depth: 0,
            doc_id: DocId(1),
            label: String::from("Master"),
            clip_id: None,
            active_range: None,
        },
        BreadcrumbItem {
            depth: 1,
            doc_id: DocId(2),
            label: String::from("Shot_01"),
            clip_id: None,
            active_range: None,
        },
        BreadcrumbItem {
            depth: 2,
            doc_id: DocId(3),
            label: String::from("Hero_Walk"),
            clip_id: None,
            active_range: None,
        },
    ]);
    assert!(nested.is_nested());
    assert!(nested.can_pop());
    assert_eq!(nested.target_depth_for_click(0), Some(0));
    assert_eq!(nested.target_depth_for_click(1), Some(1));
    assert_eq!(nested.target_depth_for_click(2), None);
    assert_eq!(nested.target_depth_for_click(9), None);

    // CurveFieldSpec, formatting (0 B alloc), and parsing.
    assert_eq!(unit_suffix(UnitTag::Degrees), "deg");
    assert_eq!(drag_speed_for_unit(UnitTag::Degrees), 0.5);
    let spec = CurveFieldSpec::for_unit(UnitTag::Normalized01);
    assert_eq!(spec.min, Some(0.0));
    assert_eq!(spec.max, Some(1.0));
    let mut buf = crate::format::StackLabel::<48>::new();
    let alloc = allocation_counter::measure(|| {
        format_curve_value(45.5, UnitTag::Degrees, &mut buf);
    });
    assert_eq!(alloc.bytes_total, 0);
    assert_eq!(buf.as_str(), "45.5 deg");
    assert_eq!(
        parse_curve_value("45.5 deg", UnitTag::Degrees).unwrap(),
        45.5
    );
    assert_eq!(parse_curve_value("90°", UnitTag::Degrees).unwrap(), 90.0);
    assert_eq!(
        parse_curve_value("50%", UnitTag::Normalized01).unwrap(),
        0.5
    );
    assert!(parse_curve_value("NaN", UnitTag::Unitless).is_err());

    // HistoryPanelModel windowing + undo/redo labels.
    let mut history = HistoryStack::default();
    let hist_track = doc.add_track(None, TrackKind::Group).unwrap();
    history.reset_to_document(&doc);
    for i in 1..=5 {
        let d =
            crate::interaction::plan_rename_track(&doc, hist_track, alloc::format!("Group {i}"))
                .unwrap();
        let applied = apply_delta(&mut doc, &d).unwrap().into_inner().unwrap();
        history
            .record(applied, alloc::format!("Rename {i}"))
            .unwrap();
    }
    history.undo(&mut doc).unwrap();
    let model = HistoryPanelModel::from_history(&history, 3);
    assert!(model.can_undo());
    assert!(model.can_redo());
    assert_eq!(model.undo_label(), Some("Rename 4"));
    assert_eq!(model.redo_label(), Some("Rename 5"));
    assert_eq!(model.entries.len(), 3);
    assert!(model.entries.iter().any(|e| e.is_current && e.index == 4));
    assert!(model.entries.iter().any(|e| e.is_redo && e.index == 5));
}

#[test]
fn drag_feedback_capsule_formats_all_variants_with_zero_allocations() {
    let doc = TimelineDoc::new(DocId(5));
    let vp = Viewport2D {
        ruler_mode: RulerMode::Frames,
        ..Viewport2D::default()
    };
    let variants = [
        DragFeedbackKind::MoveKeys {
            delta_ticks: i128::from(FLICKS_PER_SECOND),
            delta_value: Some(2.5),
        },
        DragFeedbackKind::Tangent {
            side: TangentSide::Outgoing,
            dt: FLICKS_PER_SECOND as f64 * 0.25,
            dv: -1.0,
        },
        DragFeedbackKind::ScaleTime {
            pivot: Tick(0),
            factor: 1.5,
        },
        DragFeedbackKind::ScaleValue {
            pivot: 0.0,
            factor: 2.0,
        },
        DragFeedbackKind::SkewTime {
            delta_ticks: i128::from(FLICKS_PER_SECOND / 2),
        },
        DragFeedbackKind::SkewValue { delta_value: 0.75 },
        DragFeedbackKind::Breakdown { factor: 0.65 },
        DragFeedbackKind::CurveSculpt {
            mode: CurveSculptMode::PushPull,
            factor: 1.4,
        },
        DragFeedbackKind::MoveMarkers {
            delta_ticks: i128::from(FLICKS_PER_SECOND),
        },
        DragFeedbackKind::TrimMarker {
            delta_ticks: i128::from(FLICKS_PER_SECOND),
            duration: Tick(FLICKS_PER_SECOND * 2),
        },
        DragFeedbackKind::Clip {
            action: ClipEditKind::Slip,
            delta_ticks: i128::from(FLICKS_PER_SECOND),
            duration: Tick(FLICKS_PER_SECOND * 3),
            secondary_duration: Some(Tick(FLICKS_PER_SECOND * 2)),
            source_in: Some(Tick(FLICKS_PER_SECOND / 2)),
            feasibility: EditFeasibility {
                contiguous_delta_range: (-100, 100),
                min_blocker: None,
                max_blocker: None,
            },
            clamped_min: true,
            clamped_max: false,
        },
        DragFeedbackKind::ClipFade {
            side: FadeSide::Incoming,
            duration: Tick(FLICKS_PER_SECOND / 2),
            curve: FadeCurve::SmoothStep,
        },
        DragFeedbackKind::LoopRange {
            start: Tick(0),
            end: Tick(FLICKS_PER_SECOND * 4),
        },
        DragFeedbackKind::WorkRange {
            start: Tick(FLICKS_PER_SECOND),
            end: Tick(FLICKS_PER_SECOND * 3),
        },
        DragFeedbackKind::TimeExtend {
            pivot: Tick(FLICKS_PER_SECOND * 2),
            side: crate::interaction::TimeExtendSide::Right,
            delta: Tick(FLICKS_PER_SECOND / 2),
        },
    ];

    let alloc = allocation_counter::measure(|| {
        for kind in variants {
            let cap = format_drag_feedback(
                &doc,
                &vp,
                ActiveDragFeedback {
                    anchor_px: [120.0, 80.0],
                    kind,
                },
            );
            assert_ne!(cap.title.as_str(), "");
            assert_ne!(cap.detail.as_str(), "");
            if matches!(
                kind,
                DragFeedbackKind::Clip {
                    clamped_min: true,
                    ..
                }
            ) {
                assert_eq!(cap.tone, FeedbackTone::ConstraintWall);
                assert!(cap.detail.as_str().contains("limit"));
            }
        }
    });
    assert_eq!(alloc.bytes_total, 0);
}

#[test]
fn viewport_bars_controller_handles_time_and_value_drags_and_double_clicks() {
    let mut doc = TimelineDoc::new(DocId(6));
    let mut c = CurveTrack::default();
    c.insert_key(sample_key(
        0,
        -10.0,
        Interpolation::Linear,
        TangentMode::Auto,
    ))
    .unwrap();
    c.insert_key(sample_key(
        FLICKS_PER_SECOND * 10,
        20.0,
        Interpolation::Linear,
        TangentMode::Auto,
    ))
    .unwrap();
    let _t = doc.add_track(None, TrackKind::Curve(c)).unwrap();

    let mut session = TimelineSession::new(
        SessionId(1),
        Viewport2D {
            time_min: Tick(FLICKS_PER_SECOND * 2).into(),
            time_spanned: (FLICKS_PER_SECOND * 4) as f64,
            value_min: -2.0,
            value_max: 2.0,
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            ..Viewport2D::default()
        },
    );
    let cfg = RangeBarConfig {
        track_px: 400.0,
        min_thumb_px: 20.0,
        handle_hit_px: 6.0,
    };

    let mut bars = ViewportBarsController::new();
    let t_geom = bars.time_bar_geometry(&session, &doc, cfg).unwrap();
    let mid_x = f32::midpoint(t_geom.thumb_start_px, t_geom.thumb_end_px);
    let before_t = session.viewport.time_min;
    assert!(
        bars.pointer_down_time_bar(&mut session, &doc, cfg, mid_x)
            .unwrap()
    );
    assert!(bars.is_dragging());
    assert!(
        bars.pointer_move_time_bar(&mut session, mid_x + 40.0)
            .unwrap()
    );
    assert!(session.viewport.time_min > before_t);
    assert!(bars.pointer_up_time_bar());
    assert!(!bars.is_dragging());
    assert!(bars.double_click_time_bar(&mut session, &doc).unwrap());

    let v_geom = bars.value_bar_geometry(&session, &doc, cfg).unwrap();
    let mid_y = f32::midpoint(v_geom.thumb_start_px, v_geom.thumb_end_px);
    let before_vmin = session.viewport.value_min;
    assert!(
        bars.pointer_down_value_bar(&mut session, &doc, cfg, mid_y)
            .unwrap()
    );
    assert!(
        bars.pointer_move_value_bar(&mut session, mid_y + 30.0)
            .unwrap()
    );
    assert!(session.viewport.value_min > before_vmin);
    assert!(bars.pointer_up_value_bar());
    assert!(bars.double_click_value_bar(&mut session, &doc).unwrap());
    assert!(session.viewport.value_min < -10.0 && session.viewport.value_max > 20.0);
}

#[test]
fn symmetry_mirrors_naming_conventions_bidirectionally_and_resolves_targets() {
    let pairs = [
        ("Arm.L", "Arm.R"),
        ("arm.l", "arm.r"),
        ("Foot_L", "Foot_R"),
        ("foot_l", "foot_r"),
        ("L_Hand", "R_Hand"),
        ("LeftShoulder", "RightShoulder"),
        ("left_leg", "right_leg"),
        ("LEFT_WING", "RIGHT_WING"),
        ("Arm.L/RotX", "Arm.R/RotX"),
        ("mixamorig:LeftArm", "mixamorig:RightArm"),
    ];
    for (left, right) in pairs {
        assert_eq!(mirror_track_name(left).as_deref(), Some(right));
        assert_eq!(mirror_track_name(right).as_deref(), Some(left));
    }
    // Never false-positive on ordinary words containing L or R.
    for non_symmetric in ["Light", "Rotation", "Root", "Loop", "Camera"] {
        assert_eq!(mirror_track_name(non_symmetric), None);
    }

    // Resolve targets across both flat names and nested L/R groups with identical leaf names.
    let mut doc = TimelineDoc::new(DocId(7));
    let g_l = doc.add_track(None, TrackKind::Group).unwrap();
    let g_r = doc.add_track(None, TrackKind::Group).unwrap();
    let rx_l = doc
        .add_track(Some(g_l), TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let rx_r = doc
        .add_track(Some(g_r), TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let spine = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();

    for (tid, name) in [
        (g_l, "Arm.L"),
        (g_r, "Arm.R"),
        (rx_l, "RotX"),
        (rx_r, "RotX"),
        (spine, "Spine"),
    ] {
        let d = crate::interaction::plan_rename_track(&doc, tid, String::from(name)).unwrap();
        apply_delta(&mut doc, &d).unwrap();
    }

    let resolved = resolve_mirror_target_tracks(&doc, &[rx_l, spine]);
    assert_eq!(resolved, vec![rx_r, spine]);
}

#[test]
fn viewport_bars_wave3_timebase_zero_jump_small_scale_extreme_and_normalized() {
    let cfg = RangeBarConfig {
        track_px: 400.0,
        min_thumb_px: 20.0,
        handle_hit_px: 6.0,
    };

    // 1. Deeply zoomed Flicks document: zero-displacement drag MUST NOT jump/zoom out.
    let mut flicks_doc = TimelineDoc::new(DocId(101));
    let mut c = CurveTrack::default();
    c.insert_key(sample_key(0, 0.0, Interpolation::Linear, TangentMode::Auto))
        .unwrap();
    c.insert_key(sample_key(
        FLICKS_PER_SECOND * 10,
        1.0,
        Interpolation::Linear,
        TangentMode::Auto,
    ))
    .unwrap();
    flicks_doc.add_track(None, TrackKind::Curve(c)).unwrap();
    let mut flicks_session = TimelineSession::new(
        SessionId(1),
        Viewport2D {
            time_min: Tick(FLICKS_PER_SECOND).into(),
            time_spanned: 100.0, // Much smaller than FLICKS_PER_SECOND / 1000 (705_600)
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            ..Viewport2D::default()
        },
    );
    let mut bars = ViewportBarsController::new();
    let geom = bars
        .time_bar_geometry(&flicks_session, &flicks_doc, cfg)
        .unwrap();
    let mid_x = f32::midpoint(geom.thumb_start_px, geom.thumb_end_px);
    let before = flicks_session.viewport;
    assert!(
        bars.pointer_down_time_bar(&mut flicks_session, &flicks_doc, cfg, mid_x)
            .unwrap()
    );
    assert!(
        !bars
            .pointer_move_time_bar(&mut flicks_session, mid_x)
            .unwrap()
    );
    assert_eq!(flicks_session.viewport, before);
    assert!(bars.pointer_up_time_bar());

    // 2. 48 kHz timebase document: zero-displacement drag preserves exact narrow window.
    let mut audio_doc = TimelineDoc::new(DocId(102));
    let audio_tb = Timebase {
        ticks_per_second: 48_000,
        frame_rate: FrameRate::FPS_24,
        tempo_map: crate::time::TempoMap::try_new(
            48_000,
            vec![
                crate::time::TempoPoint::try_new(0.0, 120.0, crate::time::TempoCurve::Constant)
                    .unwrap(),
            ],
        )
        .unwrap(),
        ..Timebase::default()
    };
    audio_doc.set_timebase(audio_tb).unwrap();
    let mut ac = CurveTrack::default();
    ac.insert_key(sample_key(0, 0.0, Interpolation::Linear, TangentMode::Auto))
        .unwrap();
    ac.insert_key(sample_key(
        48_000 * 5,
        1.0,
        Interpolation::Linear,
        TangentMode::Auto,
    ))
    .unwrap();
    audio_doc.add_track(None, TrackKind::Curve(ac)).unwrap();
    let mut audio_session = TimelineSession::new(
        SessionId(2),
        Viewport2D {
            time_min: Tick(1000).into(),
            time_spanned: 20.0, // Smaller than 48_000 / 1000 = 48
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            ..Viewport2D::default()
        },
    );
    let a_geom = bars
        .time_bar_geometry(&audio_session, &audio_doc, cfg)
        .unwrap();
    let a_mid = f32::midpoint(a_geom.thumb_start_px, a_geom.thumb_end_px);
    let a_before = audio_session.viewport;
    assert!(
        bars.pointer_down_time_bar(&mut audio_session, &audio_doc, cfg, a_mid)
            .unwrap()
    );
    assert!(
        !bars
            .pointer_move_time_bar(&mut audio_session, a_mid)
            .unwrap()
    );
    assert_eq!(audio_session.viewport, a_before);
    assert!(bars.pointer_up_time_bar());

    // 3. Sub-1e-9 curve value range bar: zero-jump drag & tight double-click fit.
    let mut tiny_doc = TimelineDoc::new(DocId(103));
    let mut tc = CurveTrack::default();
    tc.insert_key(sample_key(
        0,
        1e-12,
        Interpolation::Linear,
        TangentMode::Auto,
    ))
    .unwrap();
    tc.insert_key(sample_key(
        100,
        2e-12,
        Interpolation::Linear,
        TangentMode::Auto,
    ))
    .unwrap();
    tiny_doc.add_track(None, TrackKind::Curve(tc)).unwrap();
    let mut tiny_session = TimelineSession::new(
        SessionId(3),
        Viewport2D {
            value_min: 1.1e-12,
            value_max: 1.5e-12,
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            ..Viewport2D::default()
        },
    );
    let t_vgeom = bars
        .value_bar_geometry(&tiny_session, &tiny_doc, cfg)
        .unwrap();
    let t_vmid = f32::midpoint(t_vgeom.thumb_start_px, t_vgeom.thumb_end_px);
    let t_before = tiny_session.viewport;
    assert!(
        bars.pointer_down_value_bar(&mut tiny_session, &tiny_doc, cfg, t_vmid)
            .unwrap()
    );
    assert!(
        !bars
            .pointer_move_value_bar(&mut tiny_session, t_vmid)
            .unwrap()
    );
    assert_eq!(tiny_session.viewport, t_before);
    assert!(
        bars.pointer_move_value_bar(&mut tiny_session, t_vmid + 20.0)
            .unwrap()
    );
    assert!(tiny_session.viewport.value_min > t_before.value_min);
    assert!(bars.pointer_up_value_bar());
    assert!(
        bars.double_click_value_bar(&mut tiny_session, &tiny_doc)
            .unwrap()
    );
    assert!(tiny_session.viewport.value_min < 1e-12 && tiny_session.viewport.value_min > 0.0);
    assert!(tiny_session.viewport.value_max > 2e-12 && tiny_session.viewport.value_max < 3e-12);

    // 4. Extreme values (±1e308) stay strictly finite without ±inf overflow.
    let mut huge_doc = TimelineDoc::new(DocId(104));
    let mut hc = CurveTrack::default();
    hc.insert_key(sample_key(
        0,
        -1e308,
        Interpolation::Linear,
        TangentMode::Auto,
    ))
    .unwrap();
    hc.insert_key(sample_key(
        100,
        1e308,
        Interpolation::Linear,
        TangentMode::Auto,
    ))
    .unwrap();
    huge_doc.add_track(None, TrackKind::Curve(hc)).unwrap();
    let mut huge_session = TimelineSession::new(
        SessionId(4),
        Viewport2D {
            value_min: -1.0,
            value_max: 1.0,
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            ..Viewport2D::default()
        },
    );
    let h_dom = bars.value_bar_domain(&huge_session, &huge_doc);
    assert!(
        h_dom[0].is_finite()
            && h_dom[1].is_finite()
            && (h_dom[1] - h_dom[0]).is_finite()
            && h_dom[0] < h_dom[1]
    );
    assert!(
        bars.double_click_value_bar(&mut huge_session, &huge_doc)
            .unwrap()
    );
    assert!(
        huge_session.viewport.value_min.is_finite()
            && huge_session.viewport.value_max.is_finite()
            && (huge_session.viewport.value_max - huge_session.viewport.value_min).is_finite()
            && huge_session.viewport.value_min < huge_session.viewport.value_max
    );

    // 5. Normalized YAxisMode and mixed-unit GroupedByUnit disable value bar mutations.
    let mut unit_doc = TimelineDoc::new(DocId(105));
    let u1 = unit_doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let u2 = unit_doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let mut p1 = unit_doc.track(u1).unwrap().properties().clone();
    p1.unit = UnitTag::Meters;
    unit_doc.set_track_properties(u1, p1).unwrap();
    let mut p2 = unit_doc.track(u2).unwrap().properties().clone();
    p2.unit = UnitTag::Degrees;
    unit_doc.set_track_properties(u2, p2).unwrap();

    let mut norm_session = TimelineSession::new(
        SessionId(5),
        Viewport2D {
            value_min: -3.0,
            value_max: 3.0,
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Normalized,
            },
            ..Viewport2D::default()
        },
    );
    assert!(!bars.value_bar_interactive(&norm_session, &unit_doc));
    assert!(
        !bars
            .pointer_down_value_bar(&mut norm_session, &unit_doc, cfg, 200.0)
            .unwrap()
    );
    assert!(
        !bars
            .pointer_move_value_bar(&mut norm_session, 240.0)
            .unwrap()
    );
    assert!(
        !bars
            .double_click_value_bar(&mut norm_session, &unit_doc)
            .unwrap()
    );
    assert_eq!(
        (
            norm_session.viewport.value_min,
            norm_session.viewport.value_max
        ),
        (-3.0, 3.0)
    );

    // Mixed units under GroupedByUnit also resolve to Normalized.
    norm_session.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::GroupedByUnit,
    };
    assert!(!bars.value_bar_interactive(&norm_session, &unit_doc));
    assert!(
        !bars
            .double_click_value_bar(&mut norm_session, &unit_doc)
            .unwrap()
    );

    // Homogeneous units under GroupedByUnit stay interactive.
    let mut p2_same = unit_doc.track(u2).unwrap().properties().clone();
    p2_same.unit = UnitTag::Meters;
    unit_doc.set_track_properties(u2, p2_same).unwrap();
    assert!(bars.value_bar_interactive(&norm_session, &unit_doc));
}

#[test]
fn inspector_wave3_scoped_text_doc_identity_primary_selection_modifiers_and_compound_session() {
    use crate::curve::CurveModifier;
    use crate::eval::evaluate_curve_at_view;
    use crate::model::preview::ReadView;

    // 1. ScopedTextEdit rejects stale drafts across distinct TimelineDoc instances with same DocId.
    let doc_a = TimelineDoc::new(DocId(201));
    let doc_b = TimelineDoc::new(DocId(201));
    let sk = SelectionKey::from_selection(&SelectionSet::default());
    let mut scoped = ScopedTextEdit::new();
    scoped.begin(&doc_a, sk, 7, "12.5");
    scoped.draft_mut().push('9');
    assert_eq!(
        scoped.step(&doc_b, sk, 7, false, false, false),
        TextEditOutcome::Cancel
    );
    assert!(!scoped.is_active());

    // 2. Primary key / track deterministic selection + authored vs evaluated separation.
    let mut doc = TimelineDoc::new(DocId(202));
    let mut r_curve = CurveTrack::default();
    r_curve
        .insert_key(sample_key(
            0,
            0.0,
            Interpolation::CubicBezier,
            TangentMode::Auto,
        ))
        .unwrap();
    let mut r_mid = sample_key(50, 1.0, Interpolation::CubicBezier, TangentMode::Auto);
    r_mid.pre_value = Some(0.4); // step delta = -0.6
    let kr = r_curve.insert_key(r_mid).unwrap();
    r_curve
        .insert_key(sample_key(
            100,
            2.0,
            Interpolation::CubicBezier,
            TangentMode::Auto,
        ))
        .unwrap();
    let tr = doc.add_track(None, TrackKind::Curve(r_curve)).unwrap();

    // Channel G has a Clamp modifier clamping evaluated value to [0.0, 1.0], while authored key is 2.5.
    let mut g_curve = CurveTrack::default();
    let kg = g_curve
        .insert_key(sample_key(
            50,
            2.5,
            Interpolation::Linear,
            TangentMode::Auto,
        ))
        .unwrap();
    g_curve
        .add_modifier(CurveModifier::Limits {
            min_v: Some(0.0),
            max_v: Some(1.0),
            range: None,
        })
        .unwrap();
    let tg = doc.add_track(None, TrackKind::Curve(g_curve)).unwrap();

    // Channel B has NO key at Tick(50) (interpolated base value = 0.5).
    let mut b_curve = CurveTrack::default();
    b_curve
        .insert_key(sample_key(0, 0.0, Interpolation::Linear, TangentMode::Auto))
        .unwrap();
    b_curve
        .insert_key(sample_key(
            100,
            1.0,
            Interpolation::Linear,
            TangentMode::Auto,
        ))
        .unwrap();
    let tb = doc.add_track(None, TrackKind::Curve(b_curve)).unwrap();

    // Second group on a separate track to verify primary_key() (last selected) wins over first().
    let other_x = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let mut other_y_c = CurveTrack::default();
    let k_other = other_y_c
        .insert_key(sample_key(
            10,
            9.0,
            Interpolation::Linear,
            TangentMode::Auto,
        ))
        .unwrap();
    let other_y = doc.add_track(None, TrackKind::Curve(other_y_c)).unwrap();
    let g_other = doc
        .add_channel_group(ChannelGroup::Vec2([other_x, other_y]))
        .unwrap();
    let g_rgb = doc
        .add_channel_group(ChannelGroup::Vec3([tr, tg, tb]))
        .unwrap();

    let mixed_sel = SelectionSet {
        keys: vec![(other_y, k_other), (tr, kr)],
        ..SelectionSet::default()
    };
    let snap = InspectorModel::inspect_compound(&doc, &mixed_sel, Tick(999)).unwrap();
    assert_eq!(snap.group_id, g_rgb);
    assert_eq!(snap.stamp, doc.stamp());
    assert_eq!(snap.tick, Tick(50));
    assert_eq!(snap.authored_values, vec![1.0, 2.5, 0.5]);
    assert_eq!(snap.evaluated_values, vec![1.0, 1.0, 0.5]);

    // Reverse selection order -> primary_key() is now (other_y, k_other) -> selects g_other @ Tick(10).
    let rev_sel = SelectionSet {
        keys: vec![(tr, kr), (other_y, k_other)],
        ..SelectionSet::default()
    };
    let snap_other = InspectorModel::inspect_compound(&doc, &rev_sel, Tick(999)).unwrap();
    assert_eq!(snap_other.group_id, g_other);
    assert_eq!(snap_other.tick, Tick(10));

    // 3. plan_set_compound_values_masked preserves untouched modified channel's raw authored value
    // and preserves pre_value on updated channel.
    let mut doc_copy = doc.clone();
    let snap_copy = InspectorModel::inspect_compound(&doc_copy, &mixed_sel, Tick(999)).unwrap();
    let masked_delta = InspectorModel::plan_set_compound_values_masked(
        &doc_copy,
        &snap_copy,
        &[3.0, 1.0, 0.5], // channel 1 passes clamped 1.0, but mask only sets bit 0!
        0b001,
    )
    .unwrap()
    .into_inner()
    .unwrap();
    apply_delta(&mut doc_copy, &masked_delta).unwrap();
    let updated_r = doc_copy.curve_track(tr).unwrap().key(kr).unwrap();
    assert_eq!(updated_r.value, 3.0);
    assert_eq!(updated_r.pre_value, Some(2.4)); // 0.4 + (3.0 - 1.0)
    // Untouched channel G keeps raw authored 2.5 (NOT overwritten by clamped 1.0)!
    assert_eq!(
        doc_copy.curve_track(tg).unwrap().key(kg).unwrap().value,
        2.5
    );
    // Untouched channel B (which had no key at Tick(50)) was NOT spuriously keyed!
    assert_eq!(
        doc_copy.curve_track(tb).unwrap().times(),
        &[Tick(0), Tick(100)]
    );

    // 4. CompoundEditSession: Begin -> Live Preview -> Non-Consuming Freeze -> Reject -> Cancel.
    let mut edit = CompoundEditSession::begin(&mut doc, SessionId(11), &snap).unwrap();
    assert!(edit.lease().is_some());
    assert!(edit.update(&mut doc, &[4.0, 1.0, 0.5], 0b001).unwrap());
    // Live preview immediately visible to all panes reading ActivePreview!
    let preview_val =
        evaluate_curve_at_view(&doc, tr, ReadView::ActivePreview, Tick(50).into(), None).unwrap();
    assert_eq!(preview_val, 4.0);
    // Untouched channel G stays at raw authored 2.5 in preview (clamped to 1.0 when evaluated).
    let plan = edit.prepare_commit(&doc).unwrap().unwrap();
    assert!(matches!(plan, CompoundCommitPlan::Prepared(_)));
    assert!(edit.is_frozen());
    // Updates rejected while frozen awaiting commit decision.
    assert!(edit.update(&mut doc, &[5.0, 1.0, 0.5], 0b001).is_err());
    // Rejecting and cancelling restores exact Begin state.
    assert!(edit.cancel(&mut doc).unwrap());
    assert_eq!(doc.curve_track(tr).unwrap().key(kr).unwrap().value, 1.0);

    // 5. CompoundEditSession: Begin -> Live -> Accept Prepared -> Single Undo.
    let mut history = HistoryStack::default();
    history.reset_to_document(&doc);
    let mut edit2 = CompoundEditSession::begin(&mut doc, SessionId(11), &snap).unwrap();
    assert!(edit2.update(&mut doc, &[4.0, 1.0, 0.5], 0b001).unwrap());
    let CompoundCommitPlan::Prepared(prepared) = edit2.prepare_commit(&doc).unwrap().unwrap()
    else {
        panic!("expected Prepared plan for existing-key-only edit");
    };
    let applied = doc
        .publish_prepared(prepared)
        .unwrap()
        .into_inner()
        .unwrap();
    history.record(applied, "Edit compound R").unwrap();
    assert_eq!(doc.curve_track(tr).unwrap().key(kr).unwrap().value, 4.0);
    assert_eq!(
        doc.curve_track(tr).unwrap().key(kr).unwrap().pre_value,
        Some(3.4)
    );
    assert_eq!(doc.curve_track(tg).unwrap().key(kg).unwrap().value, 2.5);
    // Untouched missing channel B was NOT spuriously inserted!
    assert_eq!(doc.curve_track(tb).unwrap().times(), &[Tick(0), Tick(100)]);
    // Stale snapshot is now rejected.
    assert!(InspectorModel::plan_set_compound_values(&doc, &snap, &[1.0, 2.5, 0.5]).is_err());
    assert!(CompoundEditSession::begin(&mut doc, SessionId(11), &snap).is_err());
    // Single undo restores Begin state.
    history.undo(&mut doc).unwrap().unwrap();
    assert_eq!(doc.curve_track(tr).unwrap().key(kr).unwrap().value, 1.0);

    // 6. Mixed existing + missing channel insertion -> Delta commit + single Undo.
    let snap2 = InspectorModel::inspect_compound(&doc, &mixed_sel, Tick(999)).unwrap();
    let mut edit3 = CompoundEditSession::begin(&mut doc, SessionId(11), &snap2).unwrap();
    assert!(edit3.update(&mut doc, &[2.0, 1.0, 0.75], 0b101).unwrap());
    let CompoundCommitPlan::Delta(delta) = edit3.prepare_commit(&doc).unwrap().unwrap() else {
        panic!("expected Delta plan when inserting into missing channel");
    };
    let applied3 = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
    history.record(applied3, "Edit compound R+B").unwrap();
    assert_eq!(doc.curve_track(tr).unwrap().key(kr).unwrap().value, 2.0);
    assert_eq!(doc.curve_track(tg).unwrap().key(kg).unwrap().value, 2.5);
    assert_eq!(
        doc.curve_track(tb).unwrap().times(),
        &[Tick(0), Tick(50), Tick(100)]
    );
    history.undo(&mut doc).unwrap().unwrap();
    assert_eq!(doc.curve_track(tr).unwrap().key(kr).unwrap().value, 1.0);
    assert_eq!(doc.curve_track(tb).unwrap().times(), &[Tick(0), Tick(100)]);

    // 7. Locked member track rejects both plan and CompoundEditSession atomically.
    let snap3 = InspectorModel::inspect_compound(&doc, &mixed_sel, Tick(999)).unwrap();
    let mut locked_props = doc.track(tg).unwrap().properties().clone();
    locked_props.flags.set(TrackFlags::LOCKED, true);
    doc.set_track_properties(tg, locked_props).unwrap();
    let snap_locked = InspectorModel::inspect_compound(&doc, &mixed_sel, Tick(999)).unwrap();
    assert!(
        InspectorModel::plan_set_compound_values(&doc, &snap_locked, &[9.0, 2.5, 0.5]).is_err()
    );
    assert!(CompoundEditSession::begin(&mut doc, SessionId(11), &snap_locked).is_err());
    assert!(CompoundEditSession::begin(&mut doc, SessionId(11), &snap3).is_err());
}

#[test]
fn context_menu_wave3_stamp_capabilities_visible_gap_summary_nonscalar_and_hermite() {
    use crate::interaction::EditCapabilities as Caps;

    fn find_entry(
        entries: &[MenuEntry],
        target: StudioContextAction,
    ) -> Option<(&'static str, bool)> {
        for e in entries {
            match e {
                MenuEntry::Action {
                    action,
                    label,
                    enabled,
                    ..
                } if *action == target => return Some((*label, *enabled)),
                MenuEntry::Submenu { entries, .. } => {
                    if let Some(found) = find_entry(entries, target) {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        None
    }

    let mut doc = TimelineDoc::new(DocId(301));
    let grp = doc.add_track(None, TrackKind::Group).unwrap();
    let mut curve = CurveTrack::default();
    let k_child = curve
        .insert_key(sample_key(
            50,
            1.0,
            Interpolation::Linear,
            TangentMode::Auto,
        ))
        .unwrap();
    let t_child = doc.add_track(Some(grp), TrackKind::Curve(curve)).unwrap();

    // Quat track with a CubicHermite opposite-hemisphere seam.
    let mut qt_hermite = QuatTrack::default();
    let qk0 = qt_hermite
        .insert_key(Tick(50), [0.0, 0.0, 0.0, 1.0], QuatInterp::CubicHermite)
        .unwrap();
    qt_hermite
        .insert_key(Tick(150), [0.0, 0.0, 0.0, -1.0], QuatInterp::Slerp)
        .unwrap();
    let t_quat_h = doc.add_track(None, TrackKind::Quat(qt_hermite)).unwrap();

    // Quat track with a Slerp opposite-hemisphere seam (no CubicHermite).
    let mut qt_slerp = QuatTrack::default();
    qt_slerp
        .insert_key(Tick(50), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
        .unwrap();
    qt_slerp
        .insert_key(Tick(150), [0.0, 0.0, 0.0, -1.0], QuatInterp::Slerp)
        .unwrap();
    let t_quat_s = doc.add_track(None, TrackKind::Quat(qt_slerp)).unwrap();

    let mut session = TimelineSession::new(
        SessionId(1),
        Viewport2D {
            time_spanned: 400.0,
            canvas_px: (400.0, 300.0),
            ..Viewport2D::default()
        },
    );

    // 1. SummaryKey resolves descendant keys when group is collapsed; empty menu disables Copy/Delete.
    let empty_menu = ContextMenuModel::new();
    let empty_summary = empty_menu.build_menu_entries(&doc, &session, ContextKind::SummaryKey);
    assert_eq!(
        find_entry(&empty_summary, StudioContextAction::CopyKeys).map(|x| x.1),
        Some(false)
    );
    assert_eq!(
        find_entry(&empty_summary, StudioContextAction::DeleteTarget).map(|x| x.1),
        Some(false)
    );

    session.toggle_collapsed(&doc, grp).unwrap();
    let mut menu = ContextMenuModel::new();
    // Row 0 is collapsed group `grp` (y=28..52), summary key at x=50, y=40.
    let locked_sum = menu.lock_target(&doc, &session, (50.0, 40.0)).unwrap();
    assert_eq!(locked_sum.kind, ContextKind::SummaryKey);
    assert_eq!(locked_sum.target_keys, vec![(t_child, k_child)]);
    let sum_entries = menu.build_menu_entries(&doc, &session, ContextKind::SummaryKey);
    assert_eq!(
        find_entry(&sum_entries, StudioContextAction::CopyKeys).map(|x| x.1),
        Some(true)
    );
    assert_eq!(
        find_entry(&sum_entries, StudioContextAction::DeleteTarget).map(|x| x.1),
        Some(true)
    );
    assert!(matches!(
        menu.execute_action(&doc, &mut session, None, StudioContextAction::CopyKeys)
            .unwrap(),
        ContextExecutionPlan::Copied(_)
    ));

    // 2. Non-scalar key (Quat) disables Mirror Across Value 0 & Breakdown Tween.
    // With `grp` collapsed: Row 0 = grp, Row 1 = t_quat_h (y=52..76), key qk0 at x=50, y=64.
    let locked_q = menu.lock_target(&doc, &session, (50.0, 64.0)).unwrap();
    assert_eq!(locked_q.kind, ContextKind::Key);
    assert_eq!(locked_q.primary_key, Some(qk0));
    let q_entries = menu.build_menu_entries(&doc, &session, ContextKind::Key);
    assert_eq!(
        find_entry(
            &q_entries,
            StudioContextAction::MirrorKeys(crate::interaction::MirrorAxis::Value(0.0))
        )
        .map(|x| x.1),
        Some(false)
    );
    assert_eq!(
        find_entry(&q_entries, StudioContextAction::Breakdown { factor: 0.5 }).map(|x| x.1),
        Some(false)
    );

    // 3. CubicHermite Quat track warning label vs Slerp normal label.
    // Row 1 empty space (x=250, y=64) -> TrackRow for t_quat_h.
    let locked_row_h = menu.lock_target(&doc, &session, (250.0, 64.0)).unwrap();
    assert_eq!(locked_row_h.kind, ContextKind::TrackRow);
    assert_eq!(locked_row_h.track, Some(t_quat_h));
    let h_entries = menu.build_menu_entries(&doc, &session, ContextKind::TrackRow);
    assert_eq!(
        find_entry(
            &h_entries,
            StudioContextAction::AlignQuatHemispheres(t_quat_h)
        ),
        Some((
            "Align Quaternion Hemispheres (Fixup: may alter CubicHermite path)",
            true
        ))
    );
    let ContextActionPlan::Edit { label: h_label, .. } = menu
        .plan_action(
            &doc,
            None,
            StudioContextAction::AlignQuatHemispheres(t_quat_h),
        )
        .unwrap()
    else {
        panic!("expected AlignQuatHemispheres edit");
    };
    assert_eq!(h_label, "Align quaternion hemispheres (CubicHermite fixup)");

    // Row 2 empty space (x=250, y=88) -> TrackRow for t_quat_s.
    let locked_row_s = menu.lock_target(&doc, &session, (250.0, 88.0)).unwrap();
    assert_eq!(locked_row_s.track, Some(t_quat_s));
    let s_entries = menu.build_menu_entries(&doc, &session, ContextKind::TrackRow);
    assert_eq!(
        find_entry(
            &s_entries,
            StudioContextAction::AlignQuatHemispheres(t_quat_s)
        ),
        Some(("Align Quaternion Hemispheres", true))
    );

    // 4. Capability checks at execution time in execute_action.
    session
        .set_edit_capabilities(&mut doc, Caps::empty())
        .unwrap();
    let _ = menu.lock_target(&doc, &session, (50.0, 40.0)).unwrap();
    assert!(
        menu.execute_action(&doc, &mut session, None, StudioContextAction::CopyKeys)
            .is_err()
    );
    assert!(
        menu.execute_action(
            &doc,
            &mut session,
            None,
            StudioContextAction::RenameTrack(t_child)
        )
        .is_err()
    );
    assert!(
        menu.execute_action(&doc, &mut session, None, StudioContextAction::DeleteTarget)
            .is_err()
    );
    session
        .set_edit_capabilities(&mut doc, Caps::full())
        .unwrap();

    // 5. Unconditional DocumentStamp validation rejects stale menus even for session-only actions.
    let _ = menu.lock_target(&doc, &session, (50.0, 40.0)).unwrap();
    let mut dummy_doc_delta =
        crate::interaction::plan_rename_track(&doc, t_child, String::from("Renamed")).unwrap();
    dummy_doc_delta.dirty_tracks.push(t_child);
    apply_delta(&mut doc, &dummy_doc_delta).unwrap();
    assert!(
        menu.execute_action(
            &doc,
            &mut session,
            None,
            StudioContextAction::CaptureGhostCurves
        )
        .is_err()
    );
    assert!(
        menu.execute_action(
            &doc,
            &mut session,
            None,
            StudioContextAction::TogglePinCurve(t_child)
        )
        .is_err()
    );
    assert!(
        menu.execute_action(
            &doc,
            &mut session,
            None,
            StudioContextAction::SetCurveIsolation(CurveIsolationMode::SoloPinned)
        )
        .is_err()
    );

    // 6. InsertGapAtPlayhead respects visible rows only AND MARKER_EDIT capability.
    #[cfg(feature = "nle")]
    {
        let mut gap_doc = TimelineDoc::new(DocId(302));
        let hidden_grp = gap_doc.add_track(None, TrackKind::Group).unwrap();
        let hidden_clip_t = gap_doc
            .add_track(Some(hidden_grp), TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let hidden_clip = gap_doc
            .add_clip(
                hidden_clip_t,
                Clip::new(
                    TickRange::try_new(Tick(FLICKS_PER_SECOND), Tick(FLICKS_PER_SECOND)).unwrap(),
                    Tick(0),
                    FrameRate::default(),
                    PayloadId(1),
                )
                .unwrap(),
            )
            .unwrap();
        let vis_clip_t = gap_doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let vis_clip = gap_doc
            .add_clip(
                vis_clip_t,
                Clip::new(
                    TickRange::try_new(Tick(FLICKS_PER_SECOND), Tick(FLICKS_PER_SECOND)).unwrap(),
                    Tick(0),
                    FrameRate::default(),
                    PayloadId(2),
                )
                .unwrap(),
            )
            .unwrap();
        let vis_marker_t = gap_doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();
        let vis_marker = gap_doc
            .add_marker(
                vis_marker_t,
                Marker::new(
                    TickRange::try_new(Tick(FLICKS_PER_SECOND), Tick(0)).unwrap(),
                    PayloadId(3),
                    String::from("M"),
                ),
            )
            .unwrap();

        let mut gap_session = TimelineSession::new(
            SessionId(2),
            Viewport2D {
                time_spanned: (FLICKS_PER_SECOND * 4) as f64,
                canvas_px: (400.0, 200.0),
                ..Viewport2D::default()
            },
        );
        gap_session.toggle_collapsed(&gap_doc, hidden_grp).unwrap();
        // Grant CLIP_EDIT without MARKER_EDIT: visible clip shifts, hidden clip & marker do NOT.
        gap_session
            .set_edit_capabilities(&mut gap_doc, Caps::CLIP_EDIT)
            .unwrap();
        let mut gap_menu = ContextMenuModel::new();
        let _ = gap_menu
            .lock_target(&gap_doc, &gap_session, (350.0, 180.0))
            .unwrap();
        let ContextExecutionPlan::Edit { delta, .. } = gap_menu
            .execute_action(
                &gap_doc,
                &mut gap_session,
                None,
                StudioContextAction::InsertGapAtPlayhead,
            )
            .unwrap()
        else {
            panic!("expected InsertGapAtPlayhead edit");
        };
        apply_delta(&mut gap_doc, &delta).unwrap();
        assert_eq!(
            gap_doc.clip(vis_clip).unwrap().start,
            Tick(FLICKS_PER_SECOND * 2)
        );
        assert_eq!(
            gap_doc.clip(hidden_clip).unwrap().start,
            Tick(FLICKS_PER_SECOND)
        );
        assert_eq!(
            gap_doc.marker(vis_marker).unwrap().range.start(),
            Tick(FLICKS_PER_SECOND)
        );
    }
}

#[test]
fn toolbar_wave3_capabilities_rollback_retime_cage_and_razor_clear() {
    use crate::interaction::{EditCapabilities as Caps, PointerButton, TimelineInput};

    let mut doc = TimelineDoc::new(DocId(401));
    let mut c = CurveTrack::default();
    let k0 = c
        .insert_key(sample_key(
            50,
            0.0,
            Interpolation::Linear,
            TangentMode::Auto,
        ))
        .unwrap();
    let k1 = c
        .insert_key(sample_key(
            200,
            1.0,
            Interpolation::Linear,
            TangentMode::Auto,
        ))
        .unwrap();
    let t = doc.add_track(None, TrackKind::Curve(c)).unwrap();
    let mut session = TimelineSession::new(
        SessionId(1),
        Viewport2D {
            time_spanned: 400.0,
            canvas_px: (400.0, 200.0),
            ..Viewport2D::default()
        },
    );

    // 1. ToggleLoop requires Caps::TRANSPORT.
    session
        .set_edit_capabilities(&mut doc, Caps::SELECTION | Caps::KEY_EDIT)
        .unwrap();
    assert!(!apply_toolbar_action(&mut session, &mut doc, ToolbarAction::ToggleLoop).unwrap());
    assert!(!session.loop_enabled());
    session
        .set_edit_capabilities(&mut doc, Caps::full())
        .unwrap();

    // 2. ToggleRetimeCage refreshes cage immediately AND cancels active RetimeCage gesture cleanly.
    session.selection.keys = vec![(t, k0), (t, k1)];
    assert!(apply_toolbar_action(&mut session, &mut doc, ToolbarAction::ToggleRetimeCage).unwrap());
    assert!(session.retime_cage_enabled);
    assert!(session.overlay_input().retime_cage.is_some());
    // Start a real RetimeCage gesture by pressing on the right edge (x=200, y=40) and dragging.
    session
        .handle_input(
            &mut doc,
            TimelineInput::PointerDown {
                pointer_px: (200.0, 40.0),
                button: PointerButton::Primary,
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    session
        .handle_input(
            &mut doc,
            TimelineInput::PointerMove {
                pointer_px: (240.0, 40.0),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    assert_eq!(
        session.active_gesture(),
        Some(crate::interaction::GestureKind::RetimeCage)
    );
    assert!(apply_toolbar_action(&mut session, &mut doc, ToolbarAction::ToggleRetimeCage).unwrap());
    assert!(!session.retime_cage_enabled);
    assert_eq!(session.active_gesture(), None);
    assert!(session.overlay_input().retime_cage.is_none());

    // 3. SetToolMode leaving Razor clears stale razor_preview.
    #[cfg(feature = "nle")]
    {
        let ct = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        doc.add_clip(
            ct,
            Clip::new(
                TickRange::try_new(Tick(20), Tick(200)).unwrap(),
                Tick(0),
                FrameRate::default(),
                PayloadId(1),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(
            apply_toolbar_action(
                &mut session,
                &mut doc,
                ToolbarAction::SetToolMode(EditToolMode::Razor)
            )
            .unwrap()
        );
        // Hover over clip track (row 1: y=52..76) at x=100 to populate razor_preview.
        session
            .handle_input(
                &mut doc,
                TimelineInput::PointerMove {
                    pointer_px: (100.0, 64.0),
                    modifiers: Modifiers::default(),
                },
            )
            .unwrap();
        assert!(session.razor_preview().is_some());
        assert!(
            apply_toolbar_action(
                &mut session,
                &mut doc,
                ToolbarAction::SetToolMode(EditToolMode::Select)
            )
            .unwrap()
        );
        assert!(session.razor_preview().is_none());
    }

    // 4. SetViewMode rolls back viewport.mode if reconcile_viewport fails (wrong bound document).
    let mut wrong_doc = TimelineDoc::new(DocId(999));
    let before_mode = session.viewport.mode;
    assert!(
        apply_toolbar_action(
            &mut session,
            &mut wrong_doc,
            ToolbarAction::SetViewMode(ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            })
        )
        .is_err()
    );
    assert_eq!(session.viewport.mode, before_mode);
}

#[test]
fn feedback_and_symmetry_wave3_i128_musical_zero_alloc_and_digit_lr() {
    use crate::time::{TempoCurve, TempoMap, TempoPoint};

    let doc = TimelineDoc::new(DocId(501));
    let mut var_doc = TimelineDoc::new(DocId(502));
    let var_tb = Timebase {
        tempo_map: TempoMap::try_new(
            FLICKS_PER_SECOND,
            vec![
                TempoPoint::try_new(0.0, 120.0, TempoCurve::Constant).unwrap(),
                TempoPoint::try_new(4.0, 140.0, TempoCurve::Constant).unwrap(),
            ],
        )
        .unwrap(),
        ..Timebase::default()
    };
    var_doc.set_timebase(var_tb).unwrap();

    let sec_vp = Viewport2D {
        ruler_mode: RulerMode::Seconds,
        ..Viewport2D::default()
    };
    let mus_vp = Viewport2D {
        ruler_mode: RulerMode::Musical,
        ..Viewport2D::default()
    };

    let alloc = allocation_counter::measure(|| {
        // 1. i128 delta exceeding i64::MAX does NOT truncate to i64::MAX.
        let cap_max = format_drag_feedback(
            &doc,
            &sec_vp,
            ActiveDragFeedback {
                anchor_px: [0.0, 0.0],
                kind: DragFeedbackKind::MoveKeys {
                    delta_ticks: i128::from(i64::MAX),
                    delta_value: None,
                },
            },
        );
        let cap_over = format_drag_feedback(
            &doc,
            &sec_vp,
            ActiveDragFeedback {
                anchor_px: [0.0, 0.0],
                kind: DragFeedbackKind::MoveKeys {
                    delta_ticks: i128::from(i64::MAX) + i128::from(FLICKS_PER_SECOND),
                    delta_value: None,
                },
            },
        );
        assert_ne!(cap_max.detail.as_str(), cap_over.detail.as_str());

        // 2. Musical zero delta & duration format as 0-based "0b", NEVER 1-based "1:1".
        let cap_zero = format_drag_feedback(
            &doc,
            &mus_vp,
            ActiveDragFeedback {
                anchor_px: [0.0, 0.0],
                kind: DragFeedbackKind::MoveKeys {
                    delta_ticks: 0,
                    delta_value: None,
                },
            },
        );
        assert_eq!(cap_zero.detail.as_str(), "Δt 0b");
        assert!(!cap_zero.detail.as_str().contains("1:1"));

        // 120 BPM => 1 beat = 0.5s => +2.5 beats = 1.25s.
        let cap_beats = format_drag_feedback(
            &doc,
            &mus_vp,
            ActiveDragFeedback {
                anchor_px: [0.0, 0.0],
                kind: DragFeedbackKind::MoveKeys {
                    delta_ticks: i128::from(FLICKS_PER_SECOND) * 5 / 4,
                    delta_value: None,
                },
            },
        );
        assert_eq!(cap_beats.detail.as_str(), "Δt +2.50b");

        let cap_fade = format_drag_feedback(
            &doc,
            &mus_vp,
            ActiveDragFeedback {
                anchor_px: [0.0, 0.0],
                kind: DragFeedbackKind::ClipFade {
                    side: FadeSide::Incoming,
                    duration: Tick::ZERO,
                    curve: FadeCurve::Linear,
                },
            },
        );
        assert_eq!(cap_fade.detail.as_str(), "0b · Linear");

        // Variable tempo falls back to exact signed seconds (never 1-based Bar 1:1).
        let cap_var = format_drag_feedback(
            &var_doc,
            &mus_vp,
            ActiveDragFeedback {
                anchor_px: [0.0, 0.0],
                kind: DragFeedbackKind::MoveKeys {
                    delta_ticks: i128::from(FLICKS_PER_SECOND) / 2,
                    delta_value: None,
                },
            },
        );
        assert_eq!(cap_var.detail.as_str(), "Δt +0.5s");
    });
    assert_eq!(alloc.bytes_total, 0);

    // 3. Symmetry supports digit-preceded Left/Right tokens while avoiding false positives.
    for (left, right) in [
        ("Bone01Left", "Bone01Right"),
        ("bone01left", "bone01right"),
        ("BONE01LEFT", "BONE01RIGHT"),
        ("Bone01LeftHand", "Bone01RightHand"),
        ("01Left", "01Right"),
    ] {
        assert_eq!(mirror_track_name(left).as_deref(), Some(right));
        assert_eq!(mirror_track_name(right).as_deref(), Some(left));
    }
    for non_symmetric in ["Cleft", "Bright", "Fright", "Leftover", "Righteous"] {
        assert_eq!(mirror_track_name(non_symmetric), None);
    }
}

#[test]
fn s4_p1_6_compound_masked_commit_never_keys_untouched_channels() {
    let mut doc = TimelineDoc::new(DocId(601));

    // Three channels in a Vec3 group: R has keys at 0 and 100 (none at 50);
    // G has keys at 0 and 100 (none at 50); B has keys at 0 and 100 (none at 50).
    let make_curve = || {
        let mut c = CurveTrack::default();
        c.insert_key(sample_key(0, 0.0, Interpolation::Linear, TangentMode::Auto))
            .unwrap();
        c.insert_key(sample_key(
            100,
            10.0,
            Interpolation::Linear,
            TangentMode::Auto,
        ))
        .unwrap();
        c
    };
    let tr = doc.add_track(None, TrackKind::Curve(make_curve())).unwrap();
    let tg = doc.add_track(None, TrackKind::Curve(make_curve())).unwrap();
    let tb = doc.add_track(None, TrackKind::Curve(make_curve())).unwrap();
    let _group = doc
        .add_channel_group(ChannelGroup::Vec3([tr, tg, tb]))
        .unwrap();

    let sel = SelectionSet {
        tracks: vec![tr],
        ..SelectionSet::default()
    };

    // 1. CompoundEditSession updating ONLY channel 0 (dirty_mask = 0b001) inserts a key ONLY on R;
    // untouched channels G and B must NOT get spurious keyframes at Tick(50).
    let snap = InspectorModel::inspect_compound(&doc, &sel, Tick(50)).unwrap();
    assert_eq!(snap.authored_values, vec![5.0, 5.0, 5.0]);
    let mut edit = CompoundEditSession::begin(&mut doc, SessionId(77), &snap).unwrap();
    assert!(edit.update(&mut doc, &[8.0, 5.0, 5.0], 0b001).unwrap());
    let CompoundCommitPlan::Delta(delta) = edit.prepare_commit(&doc).unwrap().unwrap() else {
        panic!("expected Delta plan when inserting a new key on channel R");
    };
    apply_delta(&mut doc, &delta).unwrap();
    assert_eq!(
        doc.curve_track(tr).unwrap().times(),
        &[Tick(0), Tick(50), Tick(100)]
    );
    assert_eq!(doc.curve_track(tr).unwrap().values()[1], 8.0);
    assert_eq!(doc.curve_track(tg).unwrap().times(), &[Tick(0), Tick(100)]);
    assert_eq!(doc.curve_track(tb).unwrap().times(), &[Tick(0), Tick(100)]);

    // 2. Mixed case: R already has a key at Tick(50), G is untouched (no key at 50), B gets a new key.
    // Dirty mask 0b101 updates R and inserts B, leaving G key-free at Tick(50).
    let snap2 = InspectorModel::inspect_compound(&doc, &sel, Tick(50)).unwrap();
    let mut edit2 = CompoundEditSession::begin(&mut doc, SessionId(77), &snap2).unwrap();
    assert!(edit2.update(&mut doc, &[9.0, 5.0, 2.0], 0b101).unwrap());
    let CompoundCommitPlan::Delta(delta2) = edit2.prepare_commit(&doc).unwrap().unwrap() else {
        panic!("expected Delta plan when inserting a new key on channel B");
    };
    apply_delta(&mut doc, &delta2).unwrap();
    assert_eq!(doc.curve_track(tr).unwrap().values()[1], 9.0);
    assert_eq!(doc.curve_track(tg).unwrap().times(), &[Tick(0), Tick(100)]);
    assert_eq!(
        doc.curve_track(tb).unwrap().times(),
        &[Tick(0), Tick(50), Tick(100)]
    );
    assert_eq!(doc.curve_track(tb).unwrap().values()[1], 2.0);

    // 3. InspectorModel::plan_set_compound_values_masked with bit 0 only NEVER keys untouched G.
    let snap3 = InspectorModel::inspect_compound(&doc, &sel, Tick(50)).unwrap();
    let delta3 =
        InspectorModel::plan_set_compound_values_masked(&doc, &snap3, &[7.5, 99.0, 99.0], 0b001)
            .unwrap()
            .into_inner()
            .unwrap();
    apply_delta(&mut doc, &delta3).unwrap();
    assert_eq!(doc.curve_track(tr).unwrap().values()[1], 7.5);
    assert_eq!(doc.curve_track(tg).unwrap().times(), &[Tick(0), Tick(100)]);
    assert_eq!(doc.curve_track(tb).unwrap().values()[1], 2.0);
}

#[test]
fn frame_edit_gate_blocks_double_submit_under_external_and_allows_immediate() {
    use crate::transaction::EditOp;
    use crate::{CommitPolicy, DopesheetWorkspace, EditDelta, MultiViewHost};

    // 1. Standalone manual latch semantics.
    let mut manual = FrameEditGate::new(true);
    assert!(manual.can_submit());
    assert!(!manual.is_submitted());
    assert!(manual.try_consume());
    assert!(!manual.can_submit());
    assert!(manual.is_submitted());
    assert!(!manual.try_consume());

    let mut closed = FrameEditGate::new(false);
    assert!(!closed.can_submit());
    assert!(!closed.try_consume());

    // 2. Under CommitPolicy::External, first edit stages pending_transaction and closes the gate
    // for all remaining widgets in the same frame without triggering EditRejected.
    let mut host = MultiViewHost::new(DocId(602));
    host.set_commit_policy(CommitPolicy::External);
    let mut gate = FrameEditGate::from_host(&host);
    assert!(gate.can_submit());

    let d1 = EditDelta::new(
        host.doc(),
        vec![EditOp::AddTrack {
            parent: None,
            kind: TrackKind::Group,
        }],
    );
    let first = gate
        .try_submit_with(&mut host, |h| h.apply_edit(&d1, "Add group 1"))
        .unwrap();
    assert!(matches!(first, Some(None)));
    assert!(host.pending_transaction().is_some());
    assert!(!gate.can_submit());
    assert!(gate.is_submitted());

    let mut second_ran = false;
    let second = gate
        .try_submit_with(&mut host, |h| {
            second_ran = true;
            h.apply_edit(&d1, "Add group 2")
        })
        .unwrap();
    assert!(second.is_none());
    assert!(!second_ran);

    // Next frame while pending transaction is STILL active starts closed.
    let next_frame_gate = FrameEditGate::from_host(&host);
    assert!(!next_frame_gate.can_submit());

    // Once host accepts pending, a new frame gate opens cleanly.
    host.accept_pending().unwrap().unwrap();
    let mut after_accept = FrameEditGate::from_host(&host);
    assert!(after_accept.can_submit());

    // Manual sync_host also closes immediately when a direct apply_edit populates pending.
    let d2 = EditDelta::new(
        host.doc(),
        vec![EditOp::AddTrack {
            parent: None,
            kind: TrackKind::Group,
        }],
    );
    host.apply_edit(&d2, "Direct external edit").unwrap();
    after_accept.sync_host(&host);
    assert!(!after_accept.can_submit());
    host.reject_pending().unwrap();

    // 3. Under CommitPolicy::Immediate, multiple edits in one frame succeed through try_submit_with.
    host.set_commit_policy(CommitPolicy::Immediate);
    let mut imm_gate = FrameEditGate::from_host(&host);
    let d3 = EditDelta::new(
        host.doc(),
        vec![EditOp::AddTrack {
            parent: None,
            kind: TrackKind::Group,
        }],
    );
    let r1 = imm_gate
        .try_submit_with(&mut host, |h| h.apply_edit(&d3, "Immediate 1"))
        .unwrap();
    assert!(matches!(r1, Some(Some(_))));
    assert!(imm_gate.can_submit());
    let d4 = EditDelta::new(
        host.doc(),
        vec![EditOp::AddTrack {
            parent: None,
            kind: TrackKind::Group,
        }],
    );
    let r2 = imm_gate
        .try_submit_with(&mut host, |h| h.apply_edit(&d4, "Immediate 2"))
        .unwrap();
    assert!(matches!(r2, Some(Some(_))));
    assert!(imm_gate.can_submit());

    // Explicit mark_submitted latches even under Immediate.
    imm_gate.mark_submitted();
    assert!(!imm_gate.can_submit());
    imm_gate.sync_host(&host);
    assert!(!imm_gate.can_submit());

    // 4. DopesheetWorkspace counterpart behaves identically.
    let mut ws = DopesheetWorkspace::new(DocId(603), Viewport2D::default());
    ws.set_commit_policy(CommitPolicy::External);
    let mut ws_gate = FrameEditGate::from_workspace(&ws);
    let wd = EditDelta::new(
        ws.doc(),
        vec![EditOp::AddTrack {
            parent: None,
            kind: TrackKind::Group,
        }],
    );
    assert!(
        ws_gate
            .try_submit_workspace_with(&mut ws, |w| w.apply_edit(&wd, "WS 1"))
            .unwrap()
            .is_some()
    );
    assert!(!ws_gate.can_submit());
    assert!(
        ws_gate
            .try_submit_workspace_with(&mut ws, |w| w.apply_edit(&wd, "WS 2"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn s4_p2_1_toolbar_set_view_mode_cancels_active_drag_and_v08_toolbar_controls() {
    use crate::MultiViewHost;
    use crate::interaction::{AutoKeyMode, PointerButton, RetimePivotMode, TimelineInput};

    let mut doc = TimelineDoc::new(DocId(604));
    let mut c = CurveTrack::default();
    let k0 = c
        .insert_key(sample_key(
            50,
            0.0,
            Interpolation::Linear,
            TangentMode::Auto,
        ))
        .unwrap();
    let k1 = c
        .insert_key(sample_key(
            200,
            1.0,
            Interpolation::Linear,
            TangentMode::Auto,
        ))
        .unwrap();
    let t = doc.add_track(None, TrackKind::Curve(c)).unwrap();

    let mut session = TimelineSession::new(
        SessionId(1),
        Viewport2D {
            time_spanned: 400.0,
            canvas_px: (400.0, 200.0),
            ..Viewport2D::default()
        },
    );

    // Start an active RetimeCage drag in DopeSheet mode.
    session.selection.keys = vec![(t, k0), (t, k1)];
    assert!(apply_toolbar_action(&mut session, &mut doc, ToolbarAction::ToggleRetimeCage).unwrap());
    session
        .handle_input(
            &mut doc,
            TimelineInput::PointerDown {
                pointer_px: (200.0, 40.0),
                button: PointerButton::Primary,
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    session
        .handle_input(
            &mut doc,
            TimelineInput::PointerMove {
                pointer_px: (240.0, 40.0),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    assert_eq!(
        session.active_gesture(),
        Some(crate::interaction::GestureKind::RetimeCage)
    );
    assert!(doc.preview().active_lease().is_some());

    // Switching ViewMode via apply_toolbar_action MUST cancel active drag and release preview lease.
    assert!(
        apply_toolbar_action(
            &mut session,
            &mut doc,
            ToolbarAction::SetViewMode(ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            })
        )
        .unwrap()
    );
    assert_eq!(
        session.viewport.mode,
        ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw
        }
    );
    assert_eq!(session.active_gesture(), None);
    assert!(doc.preview().active_lease().is_none());

    // v0.8.0 ToolbarState & ToolbarAction controls on session directly.
    let initial = ToolbarState::from_session(&session);
    assert_eq!(initial.auto_key_mode, AutoKeyMode::Off);
    assert_eq!(initial.retime_pivot_mode, RetimePivotMode::OppositeEdge);
    assert_eq!(initial.secondary_ruler_mode, None);

    assert!(
        apply_toolbar_action(
            &mut session,
            &mut doc,
            ToolbarAction::SetAutoKeyMode(AutoKeyMode::InsertOrReplace)
        )
        .unwrap()
    );
    assert!(
        !apply_toolbar_action(
            &mut session,
            &mut doc,
            ToolbarAction::SetAutoKeyMode(AutoKeyMode::InsertOrReplace)
        )
        .unwrap()
    );
    assert!(
        apply_toolbar_action(
            &mut session,
            &mut doc,
            ToolbarAction::SetRetimePivotMode(RetimePivotMode::Playhead)
        )
        .unwrap()
    );
    assert!(
        apply_toolbar_action(
            &mut session,
            &mut doc,
            ToolbarAction::SetSecondaryRulerMode(Some(RulerMode::Frames))
        )
        .unwrap()
    );
    let updated = ToolbarState::from_session(&session);
    assert_eq!(updated.auto_key_mode, AutoKeyMode::InsertOrReplace);
    assert_eq!(updated.retime_pivot_mode, RetimePivotMode::Playhead);
    assert_eq!(updated.secondary_ruler_mode, Some(RulerMode::Frames));

    // ToolbarState::apply against MultiViewHost.
    let mut host = MultiViewHost::new(DocId(605));
    let pane = host
        .create_pane(Viewport2D {
            time_spanned: 400.0,
            canvas_px: (400.0, 200.0),
            ..Viewport2D::default()
        })
        .unwrap();
    assert!(
        ToolbarState::apply(
            &mut host,
            pane,
            ToolbarAction::SetAutoKeyMode(AutoKeyMode::ReplaceOnly)
        )
        .unwrap()
    );
    assert!(
        ToolbarState::apply(
            &mut host,
            pane,
            ToolbarAction::SetRetimePivotMode(RetimePivotMode::SelectionCenter)
        )
        .unwrap()
    );
    assert!(
        ToolbarState::apply(
            &mut host,
            pane,
            ToolbarAction::SetSecondaryRulerMode(Some(RulerMode::Musical))
        )
        .unwrap()
    );
    let host_state = ToolbarState::from_session(host.pane(pane).unwrap().session());
    assert_eq!(host_state.auto_key_mode, AutoKeyMode::ReplaceOnly);
    assert_eq!(
        host_state.retime_pivot_mode,
        RetimePivotMode::SelectionCenter
    );
    assert_eq!(host_state.secondary_ruler_mode, Some(RulerMode::Musical));

    // Clearing secondary ruler mode returns Ok(true), then Ok(false) on repeat.
    assert!(
        ToolbarState::apply(&mut host, pane, ToolbarAction::SetSecondaryRulerMode(None)).unwrap()
    );
    assert!(
        !ToolbarState::apply(&mut host, pane, ToolbarAction::SetSecondaryRulerMode(None)).unwrap()
    );
}

#[test]
fn s4_p2_2_multitrack_breakdown_skips_locked_tracks_and_v08_pin_and_time_extend() {
    use crate::MultiViewHost;
    use crate::interaction::{TimeExtend, TimeExtendSide};

    fn find_entry(
        entries: &[MenuEntry],
        target: StudioContextAction,
    ) -> Option<(&'static str, bool, bool)> {
        for e in entries {
            match e {
                MenuEntry::Action {
                    action,
                    label,
                    enabled,
                    checked,
                    ..
                } if *action == target => return Some((*label, *enabled, *checked)),
                MenuEntry::Submenu { entries, .. } => {
                    if let Some(found) = find_entry(entries, target) {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        None
    }

    let mut doc = TimelineDoc::new(DocId(606));
    let make_curve = |v0: f64, v1: f64, v2: f64| {
        let mut c = CurveTrack::default();
        c.insert_key(sample_key(0, v0, Interpolation::Linear, TangentMode::Auto))
            .unwrap();
        let mid = c
            .insert_key(sample_key(50, v1, Interpolation::Linear, TangentMode::Auto))
            .unwrap();
        c.insert_key(sample_key(
            100,
            v2,
            Interpolation::Linear,
            TangentMode::Auto,
        ))
        .unwrap();
        (c, mid)
    };
    let (c1, k1) = make_curve(0.0, 99.0, 100.0);
    let (c2, k2) = make_curve(10.0, 99.0, 50.0);
    let (c3, k3) = make_curve(20.0, 77.0, 60.0);
    let t1 = doc.add_track(None, TrackKind::Curve(c1)).unwrap();
    let t2 = doc.add_track(None, TrackKind::Curve(c2)).unwrap();
    let t3 = doc.add_track(None, TrackKind::Curve(c3)).unwrap();

    // Lock track t3!
    let mut t3_props = doc.track(t3).unwrap().properties().clone();
    t3_props.flags.set(TrackFlags::LOCKED, true);
    doc.set_track_properties(t3, t3_props).unwrap();

    let mut session = TimelineSession::new(
        SessionId(1),
        Viewport2D {
            time_spanned: 400.0,
            canvas_px: (400.0, 300.0),
            ..Viewport2D::default()
        },
    );
    // Select keys across ALL three tracks (t1 editable, t2 editable, t3 locked).
    session.selection.keys = vec![(t1, k1), (t2, k2), (t3, k3)];

    // Right-click the key on locked track t3 (row 2: y=76..100, center y=88, x=50).
    let mut menu = ContextMenuModel::new();
    let locked = menu.lock_target(&doc, &session, (50.0, 88.0)).unwrap();
    assert_eq!(locked.kind, ContextKind::Key);
    assert_eq!(locked.track, Some(t3));
    assert_eq!(locked.target_keys.len(), 3);

    // Breakdown menu entry must be enabled because t1 and t2 are editable!
    let key_entries = menu.build_menu_entries(&doc, &session, ContextKind::Key);
    assert_eq!(
        find_entry(&key_entries, StudioContextAction::Breakdown { factor: 0.5 }).map(|x| x.1),
        Some(true)
    );

    // Execute Breakdown (factor = 0.25): modifies BOTH t1 (0->100 => 25.0) and t2 (10->50 => 20.0),
    // skips locked t3 without erroring!
    let ContextExecutionPlan::Edit { delta, .. } = menu
        .execute_action(
            &doc,
            &mut session,
            None,
            StudioContextAction::Breakdown { factor: 0.25 },
        )
        .unwrap()
    else {
        panic!("expected multi-track Breakdown edit");
    };
    apply_delta(&mut doc, &delta).unwrap();
    assert_eq!(doc.curve_track(t1).unwrap().key(k1).unwrap().value, 25.0);
    assert_eq!(doc.curve_track(t2).unwrap().key(k2).unwrap().value, 20.0);
    assert_eq!(doc.curve_track(t3).unwrap().key(k3).unwrap().value, 77.0);

    // Selecting ONLY locked track t3 returns NoChange (no LockedTrack error) and disables entry.
    session.selection.keys = vec![(t3, k3)];
    let _ = menu.lock_target(&doc, &session, (50.0, 88.0)).unwrap();
    let locked_only_entries = menu.build_menu_entries(&doc, &session, ContextKind::Key);
    assert_eq!(
        find_entry(
            &locked_only_entries,
            StudioContextAction::Breakdown { factor: 0.5 }
        )
        .map(|x| x.1),
        Some(false)
    );
    assert!(matches!(
        menu.execute_action(
            &doc,
            &mut session,
            None,
            StudioContextAction::Breakdown { factor: 0.5 },
        )
        .unwrap(),
        ContextExecutionPlan::NoChange
    ));

    // ContextMenu TrackRow Pin / Unpin Track Row toggles session.is_row_pinned(t1).
    let locked_row = menu.lock_target(&doc, &session, (250.0, 40.0)).unwrap();
    assert_eq!(locked_row.kind, ContextKind::TrackRow);
    assert_eq!(locked_row.track, Some(t1));
    let row_entries_before = menu.build_menu_entries(&doc, &session, ContextKind::TrackRow);
    assert_eq!(
        find_entry(&row_entries_before, StudioContextAction::TogglePinRow(t1)),
        Some(("Pin Track Row", true, false))
    );
    assert!(matches!(
        menu.execute_action(
            &doc,
            &mut session,
            None,
            StudioContextAction::TogglePinRow(t1),
        )
        .unwrap(),
        ContextExecutionPlan::SessionOnly
    ));
    assert!(session.is_row_pinned(t1));
    let row_entries_after = menu.build_menu_entries(&doc, &session, ContextKind::TrackRow);
    assert_eq!(
        find_entry(&row_entries_after, StudioContextAction::TogglePinRow(t1)),
        Some(("Unpin Track Row", true, true))
    );
    assert!(matches!(
        menu.execute_action(
            &doc,
            &mut session,
            None,
            StudioContextAction::TogglePinRow(t1),
        )
        .unwrap(),
        ContextExecutionPlan::SessionOnly
    ));
    assert!(!session.is_row_pinned(t1));

    // ContextMenu TimeExtend shifts keys strictly right of pivot across visible editable tracks
    // while leaving locked track t3 untouched.
    let _ = menu.lock_target(&doc, &session, (350.0, 250.0)).unwrap();
    let ContextExecutionPlan::Edit {
        delta: extend_delta,
        ..
    } = menu
        .execute_action(
            &doc,
            &mut session,
            None,
            StudioContextAction::TimeExtend(TimeExtend::new(
                Tick(50),
                TimeExtendSide::Right,
                Tick(25),
            )),
        )
        .unwrap()
    else {
        panic!("expected TimeExtend edit");
    };
    apply_delta(&mut doc, &extend_delta).unwrap();
    assert_eq!(
        doc.curve_track(t1).unwrap().times(),
        &[Tick(0), Tick(50), Tick(125)]
    );
    assert_eq!(
        doc.curve_track(t2).unwrap().times(),
        &[Tick(0), Tick(50), Tick(125)]
    );
    assert_eq!(
        doc.curve_track(t3).unwrap().times(),
        &[Tick(0), Tick(50), Tick(100)]
    );

    // OutlinerAction::TogglePinRow & ClearPinnedRows via OutlinerController::apply_action on host.
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let pane = host.create_pane(Viewport2D::default()).unwrap();
    assert!(!host.pane(pane).unwrap().session().is_row_pinned(t1));
    assert!(
        OutlinerController::apply_action(&mut host, pane, OutlinerAction::TogglePinRow(t1))
            .unwrap()
    );
    assert!(host.pane(pane).unwrap().session().is_row_pinned(t1));
    assert!(
        OutlinerController::apply_action(&mut host, pane, OutlinerAction::TogglePinRow(t2))
            .unwrap()
    );
    assert!(host.pane(pane).unwrap().session().is_row_pinned(t2));
    assert!(
        OutlinerController::apply_action(&mut host, pane, OutlinerAction::ClearPinnedRows).unwrap()
    );
    assert!(!host.pane(pane).unwrap().session().is_row_pinned(t1));
    assert!(!host.pane(pane).unwrap().session().is_row_pinned(t2));
    assert!(
        !OutlinerController::apply_action(&mut host, pane, OutlinerAction::ClearPinnedRows)
            .unwrap()
    );
}

#[test]
fn w5b_drag_feedback_work_range_and_time_extend_frames_and_musical_zero_alloc() {
    use crate::interaction::TimeExtendSide;

    let doc = TimelineDoc::new(DocId(607));
    let frames_vp = Viewport2D {
        ruler_mode: RulerMode::Frames,
        ..Viewport2D::default()
    };
    let musical_vp = Viewport2D {
        ruler_mode: RulerMode::Musical,
        ..Viewport2D::default()
    };

    let alloc = allocation_counter::measure(|| {
        // 1. WorkRange in Frames mode (default 60 fps): 1s..3s => 60 – 180.
        let wr_frames = format_drag_feedback(
            &doc,
            &frames_vp,
            ActiveDragFeedback {
                anchor_px: [50.0, 20.0],
                kind: DragFeedbackKind::WorkRange {
                    start: Tick(FLICKS_PER_SECOND),
                    end: Tick(FLICKS_PER_SECOND * 3),
                },
            },
        );
        assert_eq!(wr_frames.title.as_str(), "Work Range");
        assert_eq!(wr_frames.detail.as_str(), "60 – 180");
        assert_eq!(wr_frames.tone, FeedbackTone::Accent);

        // 2. WorkRange in Musical mode uses absolute ruler formatting for start & end.
        let wr_mus = format_drag_feedback(
            &doc,
            &musical_vp,
            ActiveDragFeedback {
                anchor_px: [50.0, 20.0],
                kind: DragFeedbackKind::WorkRange {
                    start: Tick::ZERO,
                    end: Tick(FLICKS_PER_SECOND * 2),
                },
            },
        );
        assert_eq!(wr_mus.title.as_str(), "Work Range");
        assert!(wr_mus.detail.as_str().contains(" – "));
        assert_eq!(wr_mus.tone, FeedbackTone::Accent);

        // 3. TimeExtend in Frames mode (default 60 fps: Right +30f, Left -30f).
        let te_right = format_drag_feedback(
            &doc,
            &frames_vp,
            ActiveDragFeedback {
                anchor_px: [100.0, 40.0],
                kind: DragFeedbackKind::TimeExtend {
                    pivot: Tick(FLICKS_PER_SECOND),
                    side: TimeExtendSide::Right,
                    delta: Tick(FLICKS_PER_SECOND / 2),
                },
            },
        );
        assert_eq!(te_right.title.as_str(), "Time Extend Right");
        assert_eq!(te_right.detail.as_str(), "Δt +30  @ 60");
        assert_eq!(te_right.tone, FeedbackTone::Accent);

        let te_left = format_drag_feedback(
            &doc,
            &frames_vp,
            ActiveDragFeedback {
                anchor_px: [100.0, 40.0],
                kind: DragFeedbackKind::TimeExtend {
                    pivot: Tick(FLICKS_PER_SECOND * 2),
                    side: TimeExtendSide::Left,
                    delta: Tick(-FLICKS_PER_SECOND / 2),
                },
            },
        );
        assert_eq!(te_left.title.as_str(), "Time Extend Left");
        assert_eq!(te_left.detail.as_str(), "Δt -30  @ 120");
        assert_eq!(te_left.tone, FeedbackTone::Accent);

        // 4. TimeExtend in Musical mode (120 BPM): Tick(0) delta formats as "0b" (never "+1.2.00"
        //    or 1-based bar:beat), +1s formats as "+2b", -0.5s formats as "-1b", while pivot uses
        //    absolute musical ruler formatting.
        let te_mus_zero = format_drag_feedback(
            &doc,
            &musical_vp,
            ActiveDragFeedback {
                anchor_px: [100.0, 40.0],
                kind: DragFeedbackKind::TimeExtend {
                    pivot: Tick::ZERO,
                    side: TimeExtendSide::Right,
                    delta: Tick::ZERO,
                },
            },
        );
        assert_eq!(te_mus_zero.title.as_str(), "Time Extend Right");
        assert!(te_mus_zero.detail.as_str().starts_with("Δt 0b  @ "));
        assert!(!te_mus_zero.detail.as_str().starts_with("Δt +1."));

        let te_mus_pos = format_drag_feedback(
            &doc,
            &musical_vp,
            ActiveDragFeedback {
                anchor_px: [100.0, 40.0],
                kind: DragFeedbackKind::TimeExtend {
                    pivot: Tick(FLICKS_PER_SECOND),
                    side: TimeExtendSide::Right,
                    delta: Tick(FLICKS_PER_SECOND),
                },
            },
        );
        assert!(te_mus_pos.detail.as_str().starts_with("Δt +2b  @ "));

        let te_mus_neg = format_drag_feedback(
            &doc,
            &musical_vp,
            ActiveDragFeedback {
                anchor_px: [100.0, 40.0],
                kind: DragFeedbackKind::TimeExtend {
                    pivot: Tick(FLICKS_PER_SECOND),
                    side: TimeExtendSide::Left,
                    delta: Tick(-FLICKS_PER_SECOND / 2),
                },
            },
        );
        assert!(te_mus_neg.detail.as_str().starts_with("Δt -1b  @ "));
    });
    assert_eq!(alloc.bytes_total, 0);
}

#[test]
fn w5b_frame_edit_gate_sync_host_and_workspace_latch_new_pending_vs_started_blocked() {
    use crate::transaction::EditOp;
    use crate::{CommitPolicy, DopesheetWorkspace, EditDelta, MultiViewHost};

    let mut host = MultiViewHost::new(DocId(608));
    host.set_commit_policy(CommitPolicy::External);

    let add_group = |doc: &TimelineDoc| {
        EditDelta::new(
            doc,
            vec![EditOp::AddTrack {
                parent: None,
                kind: TrackKind::Group,
            }],
        )
    };

    // 1. Started available -> direct edit stages pending -> sync_host latches submitted = true.
    //    Even if host synchronously accepts or rejects within the same UI frame, gate stays closed!
    let mut gate = FrameEditGate::from_host(&host);
    assert!(gate.can_submit());
    assert!(!gate.is_submitted());

    let d1 = add_group(host.doc());
    host.apply_edit(&d1, "External edit 1").unwrap();
    gate.sync_host(&host);
    assert!(!gate.can_submit());
    assert!(gate.is_submitted());

    // Host synchronously accepts within the same frame -> sync_host must STILL keep gate latched!
    host.accept_pending().unwrap().unwrap();
    assert!(host.pending_transaction().is_none());
    gate.sync_host(&host);
    assert!(!gate.can_submit());
    assert!(gate.is_submitted());

    // 2. Started blocked (pending already present at frame start): sync_host while still pending
    //    does NOT falsely latch submitted = true. Once resolved in this frame, gate opens for one
    //    new submission, and THAT new submission latches on sync_host!
    let d2 = add_group(host.doc());
    host.apply_edit(&d2, "Carry-over pending").unwrap();
    let mut blocked_gate = FrameEditGate::from_host(&host);
    assert!(!blocked_gate.can_submit());
    assert!(!blocked_gate.is_submitted());
    blocked_gate.sync_host(&host);
    assert!(!blocked_gate.can_submit());
    assert!(!blocked_gate.is_submitted());

    // Resolving carry-over pending opens the gate (not latched yet).
    host.reject_pending().unwrap();
    blocked_gate.sync_host(&host);
    assert!(blocked_gate.can_submit());
    assert!(!blocked_gate.is_submitted());

    // Now staging a NEW pending transaction latches submitted = true even after sync reject!
    let d3 = add_group(host.doc());
    host.apply_edit(&d3, "New pending in frame").unwrap();
    blocked_gate.sync_host(&host);
    assert!(!blocked_gate.can_submit());
    assert!(blocked_gate.is_submitted());
    host.reject_pending().unwrap();
    blocked_gate.sync_host(&host);
    assert!(!blocked_gate.can_submit());
    assert!(blocked_gate.is_submitted());

    // 3. CommitPolicy::Immediate still permits multiple direct edits + sync_host in one frame.
    host.set_commit_policy(CommitPolicy::Immediate);
    let mut imm_gate = FrameEditGate::from_host(&host);
    let d4 = add_group(host.doc());
    host.apply_edit(&d4, "Immediate 1").unwrap();
    imm_gate.sync_host(&host);
    assert!(imm_gate.can_submit());
    assert!(!imm_gate.is_submitted());
    let d5 = add_group(host.doc());
    host.apply_edit(&d5, "Immediate 2").unwrap();
    imm_gate.sync_host(&host);
    assert!(imm_gate.can_submit());
    assert!(!imm_gate.is_submitted());

    // 4. DopesheetWorkspace sync_workspace behaves identically.
    let mut ws = DopesheetWorkspace::new(DocId(609), Viewport2D::default());
    ws.set_commit_policy(CommitPolicy::External);
    let mut ws_gate = FrameEditGate::from_workspace(&ws);
    let wd = add_group(ws.doc());
    ws.apply_edit(&wd, "WS direct external").unwrap();
    ws_gate.sync_workspace(&ws);
    assert!(!ws_gate.can_submit());
    assert!(ws_gate.is_submitted());
    ws.accept_pending().unwrap().unwrap();
    ws_gate.sync_workspace(&ws);
    assert!(!ws_gate.can_submit());
    assert!(ws_gate.is_submitted());
}
