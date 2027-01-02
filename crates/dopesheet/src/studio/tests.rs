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
    assert_eq!(comp_after.values, vec![1.0, 0.5, 0.25, 1.0]);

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

    // ScopedTextEdit discards stale drafts automatically when selection changes.
    let s1 = SelectionKey::from_selection(&sel);
    let s2 = SelectionKey::from_selection(&color_sel);
    assert_ne!(s1, s2);
    let mut scoped = ScopedTextEdit::new();
    scoped.begin(s1, 10, "3.25");
    scoped.draft_mut().push('9');
    assert_eq!(
        scoped.step(s2, 10, false, false, false),
        TextEditOutcome::Cancel
    );
    assert!(!scoped.is_active());
    scoped.begin(s2, 10, "1.0");
    scoped.draft_mut().push('5');
    assert_eq!(
        scoped.step(s2, 10, false, false, false),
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
            &doc,
            ToolbarAction::SetToolMode(EditToolMode::Razor)
        )
        .unwrap()
    );
    assert!(apply_toolbar_action(&mut session, &doc, ToolbarAction::ToggleSnap).unwrap());
    assert!(apply_toolbar_action(&mut session, &doc, ToolbarAction::CycleExtrapolation).unwrap());
    assert!(
        apply_toolbar_action(
            &mut session,
            &doc,
            ToolbarAction::SetQuatGraphMode(QuatGraphMode::AngularVelocityDeg)
        )
        .unwrap()
    );
    assert!(apply_toolbar_action(&mut session, &doc, ToolbarAction::CycleCurveIsolation).unwrap());
    assert!(apply_toolbar_action(&mut session, &doc, ToolbarAction::CaptureGhosts).unwrap());
    assert!(apply_toolbar_action(&mut session, &doc, ToolbarAction::ToggleGhosts).unwrap());
    assert!(
        apply_toolbar_action(&mut session, &doc, ToolbarAction::ToggleClipWarpOverlay).unwrap()
    );
    assert!(apply_toolbar_action(&mut session, &doc, ToolbarAction::CycleFollowMode).unwrap());
    assert!(apply_toolbar_action(&mut session, &doc, ToolbarAction::ToggleLoop).unwrap());
    assert!(apply_toolbar_action(&mut session, &doc, ToolbarAction::ToggleRetimeCage).unwrap());
    assert!(
        apply_toolbar_action(
            &mut session,
            &doc,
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
    assert!(apply_toolbar_action(&mut session, &doc, ToolbarAction::ClearGhosts).unwrap());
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
