use super::*;
use crate::{TimelinePalette, render_drag_feedback, render_snapshot_to_painter};
use dopesheet::interaction::{ActiveDragFeedback, DragFeedbackKind, RepaintHint};
use dopesheet::model::{ChannelGroup, ChannelRole, FadeCurve, FadeEnvelope};
use dopesheet::nle::FadeSide;
use dopesheet::view::{
    HoverTarget, HoverTimeCursor, TangentSide, TimelineViewSnapshot, ValueSnapKind,
    VisibleGhostKey, VisibleValueSnapGuide,
};

#[test]
fn palette_presets_roundtrip_into_theme_with_distinct_playhead_selection_and_tangents() {
    for palette in [
        TimelinePalette::dark_studio(),
        TimelinePalette::light_studio(),
        TimelinePalette::high_contrast(),
    ] {
        let theme = TimelineTheme::from(palette);
        assert_ne!(theme.playhead, theme.selection);
        assert_ne!(theme.loop_active, theme.loop_inactive);
        assert_ne!(theme.axis_x, theme.axis_y);
        assert_ne!(theme.axis_y, theme.axis_z);
        assert_ne!(theme.axis_z, theme.axis_w);
        assert_eq!(theme.curve_colors.len(), 8);

        let modes = [
            TangentMode::AutoClamped,
            TangentMode::Auto,
            TangentMode::Vector,
            TangentMode::Aligned,
            TangentMode::Free,
        ];
        let mut distinct = HashSet::new();
        for mode in modes {
            distinct.insert(theme.tangent_color(mode));
        }
        assert_eq!(
            distinct.len(),
            5,
            "all 5 TangentModes must have distinct colors"
        );
        assert_eq!(
            theme.channel_role_color(ChannelRole::AxisX),
            Some(theme.axis_x)
        );
        assert_eq!(
            theme.channel_role_color(ChannelRole::ColorG),
            Some(theme.axis_y)
        );
        assert_eq!(
            theme.channel_role_color(ChannelRole::AxisZ),
            Some(theme.axis_z)
        );
        assert_eq!(
            theme.channel_role_color(ChannelRole::ColorA),
            Some(theme.axis_w)
        );
    }
}

#[test]
fn snapshot_renders_work_range_loop_ribbon_holds_fades_ghosts_value_snap_and_hud() {
    let mut doc = TimelineDoc::new(DocId(501));
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let (tx, keys_x) = test_curve(&mut doc, Some(group), "Pos X", &[(100, 0.0), (500, 1.0)]);
    let (ty, _) = test_curve(&mut doc, Some(group), "Pos Y", &[(100, 0.2), (500, 0.8)]);
    let (tz, _) = test_curve(&mut doc, Some(group), "Pos Z", &[(100, 0.4), (500, 0.6)]);
    doc.add_channel_group(ChannelGroup::Vec3([tx, ty, tz]))
        .unwrap();

    // Constant hold track
    let mut hold_curve = CurveTrack::default();
    for (t, v) in [(100, 0.0), (700, 1.0)] {
        hold_curve
            .insert_key(CurveKey::new(
                Tick(t),
                v,
                KeyTangent {
                    interpolation: Interpolation::Constant,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
    }
    doc.add_track(None, TrackKind::Curve(hold_curve)).unwrap();

    // Clip with explicit fades
    let clip_track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut clip = Clip::new(
        TickRange::try_new(Tick(100), Tick(600)).unwrap(),
        Tick::ZERO,
        FrameRate::FPS_24,
        PayloadId(77),
    )
    .unwrap();
    clip.fades.incoming = Some(FadeEnvelope {
        start: Tick::ZERO,
        duration: Tick(120),
        curve: FadeCurve::SmoothStep,
    });
    clip.fades.outgoing = Some(FadeEnvelope {
        start: Tick(480),
        duration: Tick(120),
        curve: FadeCurve::Linear,
    });
    let clip_id = doc.add_clip(clip_track, clip).unwrap();

    let view = Viewport2D {
        time_spanned: 1000.0,
        canvas_px: (800.0, 500.0),
        mode: ViewMode::Split {
            split_ratio: 0.52,
            y_mode: YAxisMode::Raw,
        },
        value_min: -0.5,
        value_max: 1.5,
        ..Viewport2D::default()
    };
    let mut ws = DopesheetWorkspace::from_doc(doc, view).unwrap();
    ws.editor()
        .set_work_range(Some(TickRange::try_new(Tick(50), Tick(850)).unwrap()));
    ws.editor()
        .set_loop_range(Some(TickRange::try_new(Tick(150), Tick(650)).unwrap()));
    ws.session_mut().selection.keys.push((tx, keys_x[0]));
    ws.rebuild_snapshot().unwrap();

    let mut snapshot = TimelineViewSnapshot::default();
    let overlay = dopesheet::view::ViewOverlayInput {
        selected_keys: &[(tx, keys_x[0])],
        hovered: Some(HoverTarget::ClipFadeHandle {
            track_id: clip_track,
            clip_id,
            side: FadeSide::Incoming,
        }),
        loop_range: Some(TickRange::try_new(Tick(150), Tick(650)).unwrap()),
        loop_enabled: true,
        work_range: Some(TickRange::try_new(Tick(50), Tick(850)).unwrap()),
        ..Default::default()
    };
    dopesheet::view::build_view_snapshot(
        ws.doc_mut(),
        dopesheet::model::preview::ReadView::Committed,
        &view,
        &overlay,
        &mut snapshot,
    )
    .unwrap();
    assert_ne!(snapshot.hold_spans.as_slice(), []);
    assert!(snapshot.work_range_x_px.is_some());
    assert!(snapshot.loop_selection_x_px.is_some());
    assert!(snapshot.clips[0].fade_in.is_some());
    assert!(snapshot.clips[0].fade_out.is_some());
    assert_eq!(
        snapshot.visible_rows[1].channel_role,
        Some(ChannelRole::AxisX)
    );

    // Inject overlay primitives to verify rendering paths cleanly
    snapshot.ghost_keys.push(VisibleGhostKey {
        track_id: tx,
        key_id: keys_x[0],
        row_index: Some(1),
        x_px: 120.0,
        sheet_y_px: Some(80.0),
        graph_y_px: Some(340.0),
    });
    snapshot.value_snap_guide_px = Some(VisibleValueSnapGuide {
        value: 0.5,
        y_px: 350.0,
        kind: ValueSnapKind::Grid,
    });
    snapshot.interaction.hover_time = Some(HoverTimeCursor {
        tick: Tick(250),
        x_px: 200.0,
    });

    let theme = TimelineTheme::dark_studio();
    let mut harness = Headless::new(vec2(1100.0, 600.0));
    let output = harness.frame(vec![], Modifiers::NONE, |ui| {
        let canvas = Rect::from_min_size(pos2(220.0, 0.0), vec2(800.0, 500.0));
        render_snapshot_to_painter(ui.painter(), canvas, ws.doc(), &view, &snapshot, &theme);
        render_drag_feedback(
            ui.painter(),
            canvas,
            ws.doc(),
            &view,
            ActiveDragFeedback {
                anchor_px: [240.0, 120.0],
                kind: DragFeedbackKind::MoveKeys {
                    delta_ticks: 120,
                    delta_value: Some(0.25),
                },
            },
            &theme,
        );
        render_drag_feedback(
            ui.painter(),
            canvas,
            ws.doc(),
            &view,
            ActiveDragFeedback {
                anchor_px: [320.0, 180.0],
                kind: DragFeedbackKind::ClipFade {
                    side: FadeSide::Incoming,
                    duration: Tick(120),
                    curve: FadeCurve::SmoothStep,
                },
            },
            &theme,
        );
        render_drag_feedback(
            ui.painter(),
            canvas,
            ws.doc(),
            &view,
            ActiveDragFeedback {
                anchor_px: [420.0, 20.0],
                kind: DragFeedbackKind::LoopRange {
                    start: Tick(150),
                    end: Tick(650),
                },
            },
            &theme,
        );
    });

    // Verify AxisX color bar, value snap guide line, hovered fade handle, and HUD pill text exist
    assert!(output.shapes.iter().any(|s| matches!(
        &s.shape,
        Shape::Rect(r) if r.fill == theme.axis_x
    )));
    assert!(output.shapes.iter().any(|s| matches!(
        &s.shape,
        Shape::LineSegment { stroke, .. } if stroke.color == theme.value_snap
    )));
    assert!(output.shapes.iter().any(|s| matches!(
        &s.shape,
        Shape::Circle(c) if c.stroke.color == theme.hover_accent
    )));
    assert!(output.shapes.iter().any(|s| matches!(
        &s.shape,
        Shape::Text(t) if t.galley.text().contains("Δv +0.250")
    )));
    assert!(output.shapes.iter().any(|s| matches!(
        &s.shape,
        Shape::Text(t) if t.galley.text().contains("Fade In")
    )));
    assert!(output.shapes.iter().any(|s| matches!(
        &s.shape,
        Shape::Text(t) if t.galley.text().contains("Loop")
    )));
    // Suppress unused import warning on TangentSide when checking all 5 modes above
    let _ = TangentSide::Incoming;
}

#[test]
fn outliner_shift_range_select_atomic_flag_paint_and_group_reparent() {
    let mut doc = TimelineDoc::new(DocId(502));
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    doc.set_track_properties(
        group,
        TrackProperties {
            name: "Group A".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let (a, _) = test_curve(&mut doc, None, "Track 1", &[]);
    let (b, _) = test_curve(&mut doc, None, "Track 2", &[]);
    let (c, _) = test_curve(&mut doc, None, "Track 3", &[]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(1024.0, 500.0));
    let (frame, out) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let canvas = out.canvas_rect.unwrap();

    // 1. Shift range selection from Track 1 to Track 3 selects [a, b, c]
    let p1 = text_rect(&frame, "Track 1").center();
    let p3 = text_rect(&frame, "Track 3").center();
    for down in [true, false] {
        widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            press(p1, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    for down in [true, false] {
        widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            press(p3, PointerButton::Primary, down, Modifiers::SHIFT),
            Modifiers::SHIFT,
        );
    }
    assert_eq!(ws.session().selection.tracks, [a, b, c]);

    // 2. Atomic M/S/L Drag-Paint across Track 1 -> Track 2 -> Track 3 commits in ONE undo step
    let header = crate::draw::header_rect(canvas, &ws.session().viewport);
    let m_row1 = crate::draw::header_row_layout(header, ws.snapshot().visible_rows[1])
        .flags
        .unwrap()[0]
        .center();
    let m_row2 = crate::draw::header_row_layout(header, ws.snapshot().visible_rows[2])
        .flags
        .unwrap()[0]
        .center();
    let m_row3 = crate::draw::header_row_layout(header, ws.snapshot().visible_rows[3])
        .flags
        .unwrap()[0]
        .center();
    let undo_before = ws.history().undo_len();
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        press(m_row1, PointerButton::Primary, true, Modifiers::NONE),
        Modifiers::NONE,
    );
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![Event::PointerMoved(m_row2)],
        Modifiers::NONE,
    );
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![Event::PointerMoved(m_row3)],
        Modifiers::NONE,
    );
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        press(m_row3, PointerButton::Primary, false, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert_eq!(ws.history().undo_len(), undo_before + 1);
    for id in [a, b, c] {
        assert!(
            ws.doc()
                .track(id)
                .unwrap()
                .properties()
                .flags
                .contains(TrackFlags::MUTE)
        );
    }
    ws.undo().unwrap().unwrap();
    for id in [a, b, c] {
        assert!(
            !ws.doc()
                .track(id)
                .unwrap()
                .properties()
                .flags
                .contains(TrackFlags::MUTE)
        );
    }

    // 3. 3-zone reparent drag of Track 3 into middle of Group A reparents it under Group A
    let (frame, _) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let drag_from = text_rect(&frame, "Track 3").center();
    let group_center = text_rect(&frame, "Group A").center();
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        press(drag_from, PointerButton::Primary, true, Modifiers::NONE),
        Modifiers::NONE,
    );
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![Event::PointerMoved(group_center)],
        Modifiers::NONE,
    );
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        press(group_center, PointerButton::Primary, false, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert_eq!(ws.doc().track(c).unwrap().parent(), Some(group));
}

#[test]
fn inspector_multi_select_shows_mixed_and_commits_atomic_batch() {
    let mut doc = TimelineDoc::new(DocId(503));
    let (track, keys) = test_curve(&mut doc, None, "Multi", &[(100, 1.0), (400, 5.0)]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.session_mut()
        .selection
        .keys
        .extend([(track, keys[0]), (track, keys[1])]);
    let mut inspector = TimelineInspector::new();
    let mut harness = Headless::new(vec2(380.0, 360.0));
    inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    let frame = inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    text_rect(&frame, "2 keys selected");
    text_rect(&frame, "—");

    // Edit the mixed value field to "3.5" -> commits both keys atomically in 1 Undo entry
    let undo_before = ws.history().undo_len();
    edit_text(
        &mut harness,
        &mut inspector,
        &mut ws,
        text_rect(&frame, "—").center(),
        &["3.5"],
    );
    inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![key_event(Key::Enter, Modifiers::NONE)],
        Modifiers::NONE,
    );
    assert_eq!(ws.history().undo_len(), undo_before + 1);
    assert_eq!(
        ws.doc()
            .curve_track(track)
            .unwrap()
            .key(keys[0])
            .unwrap()
            .value,
        3.5
    );
    assert_eq!(
        ws.doc()
            .curve_track(track)
            .unwrap()
            .key(keys[1])
            .unwrap()
            .value,
        3.5
    );
}

#[test]
fn wheel_granularity_drives_repaint_hint_and_idle_never_spins() {
    let mut doc = TimelineDoc::new(DocId(504));
    test_curve(&mut doc, None, "Track", &[(100, 0.0), (500, 1.0)]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(960.0, 440.0));
    let (_, out) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    assert_eq!(out.repaint_hint, RepaintHint::Idle);
    assert!(!out.needs_tick);

    let canvas = out.canvas_rect.unwrap();
    let center = canvas.center();
    // Ctrl + notched Line wheel starts smooth viewport zoom -> RepaintHint::Continuous
    let (_, out_line) = widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![
            Event::PointerMoved(center),
            Event::MouseWheel {
                unit: MouseWheelUnit::Line,
                delta: vec2(0.0, 1.0),
                phase: TouchPhase::Move,
                source: MouseWheelSource::Wheel,
                modifiers: Modifiers::CTRL,
            },
        ],
        Modifiers::CTRL,
    );
    assert_eq!(out_line.repaint_hint, RepaintHint::Continuous);
    assert!(out_line.needs_tick);
}

#[test]
fn time_and_value_range_bars_pan_viewport() {
    let mut doc = TimelineDoc::new(DocId(505));
    test_curve(&mut doc, None, "Curve", &[(0, -1.0), (2000, 2.0)]);
    let mut ws = DopesheetWorkspace::from_doc(
        doc,
        Viewport2D {
            time_spanned: 800.0,
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            value_min: -1.0,
            value_max: 2.0,
            ..viewport()
        },
    )
    .unwrap();
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(960.0, 480.0));
    let (_, out) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let canvas = out.canvas_rect.unwrap();
    let before_time = ws.session().viewport.time_min;

    // Click right end of horizontal TimeRangeBar trough to jump forward
    let time_bar_right = pos2(canvas.right() - 8.0, canvas.bottom() + 6.0);
    for down in [true, false] {
        widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            press(
                time_bar_right,
                PointerButton::Primary,
                down,
                Modifiers::NONE,
            ),
            Modifiers::NONE,
        );
    }
    assert!(ws.session().viewport.time_min > before_time);

    // Click top end of vertical ValueRangeBar trough to jump value window upward
    let before_val = ws.session().viewport.value_min;
    let val_bar_top = pos2(canvas.right() + 6.0, canvas.top() + 45.0);
    for down in [true, false] {
        widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            press(val_bar_top, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    assert!(ws.session().viewport.value_min > before_val);
}

#[test]
fn narrow_clip_fade_handles_do_not_panic_and_host_drive_advances_view_and_external_escape_cancels()
{
    use dopesheet::interaction::{TimelineInput, TimelineKey};

    let mut doc = TimelineDoc::new(DocId(506));
    let clip_track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut clip = Clip::new(
        TickRange::try_new(Tick(100), Tick(106)).unwrap(),
        Tick::ZERO,
        FrameRate::FPS_24,
        PayloadId(88),
    )
    .unwrap();
    clip.fades.incoming = Some(FadeEnvelope {
        start: Tick::ZERO,
        duration: Tick(3),
        curve: FadeCurve::Exponential { exponent: 2.0 },
    });
    clip.fades.outgoing = Some(FadeEnvelope {
        start: Tick(3),
        duration: Tick(3),
        curve: FadeCurve::Exponential { exponent: 2.0 },
    });
    doc.add_clip(clip_track, clip).unwrap();
    let (curve_track, keys) = test_curve(&mut doc, None, "Anim", &[(100, 0.0), (500, 1.0)]);

    let view = Viewport2D {
        time_spanned: 2000.0,
        canvas_px: (600.0, 320.0),
        mode: ViewMode::DopeSheet,
        ..Viewport2D::default()
    };
    let mut ws = DopesheetWorkspace::from_doc(doc, view).unwrap();
    let mut snap = TimelineViewSnapshot::default();
    dopesheet::view::build_view_snapshot(
        ws.doc_mut(),
        dopesheet::model::preview::ReadView::Committed,
        &view,
        &dopesheet::view::ViewOverlayInput::default(),
        &mut snap,
    )
    .unwrap();
    // Force a very narrow 3px clip with visible fade handles to verify no clamp panic.
    if let Some(c) = snap.clips.get_mut(0) {
        c.x0 = 100.0;
        c.x1 = 103.0;
        if let Some(ref mut f) = c.fade_in {
            f.x0 = 100.0;
            f.x1 = 101.5;
            f.handle_x = 101.5;
            f.handle_visible = true;
        }
        if let Some(ref mut f) = c.fade_out {
            f.x0 = 101.5;
            f.x1 = 103.0;
            f.handle_x = 101.5;
            f.handle_visible = true;
        }
    }
    let theme = TimelineTheme::dark_studio();
    let mut harness = Headless::new(vec2(800.0, 400.0));
    let _ = harness.frame(vec![], Modifiers::NONE, |ui| {
        let canvas = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 320.0));
        render_snapshot_to_painter(ui.painter(), canvas, ws.doc(), &view, &snap, &theme);
    });

    // PlaybackDrive::Host still advances smooth ViewportAnimator (e.g. notched Ctrl+wheel zoom).
    let mut widget = TimelineWidget::new();
    widget.config.playback_drive = crate::PlaybackDrive::Host;
    let (_, out0) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let center = out0.canvas_rect.unwrap().center();
    let before_span = ws.session().viewport.time_spanned;
    let (_, out_zoom) = widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![
            Event::PointerMoved(center),
            Event::MouseWheel {
                unit: MouseWheelUnit::Line,
                delta: vec2(0.0, 2.0),
                phase: TouchPhase::Move,
                source: MouseWheelSource::Wheel,
                modifiers: Modifiers::CTRL,
            },
        ],
        Modifiers::CTRL,
    );
    assert_eq!(out_zoom.repaint_hint, RepaintHint::Continuous);
    // Subsequent frames advance the animator even under PlaybackDrive::Host.
    for _ in 0..8 {
        let _ = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    }
    assert!(
        ws.session().viewport.time_spanned < before_span,
        "Host playback drive must still advance ViewportAnimator"
    );

    // Under CommitPolicy::External, Escape cancels the initiating pane's pending transaction.
    ws.set_commit_policy(dopesheet::CommitPolicy::External);
    ws.session_mut().selection.keys = vec![(curve_track, keys[0])];
    let _ = ws
        .dispatch_input(TimelineInput::KeyDown {
            key: TimelineKey::Delete,
            modifiers: dopesheet::interaction::Modifiers::default(),
        })
        .unwrap();
    assert!(ws.pending_transaction().is_some());
    let _ = widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![key_event(Key::Escape, Modifiers::NONE)],
        Modifiers::NONE,
    );
    assert!(
        ws.pending_transaction().is_none(),
        "Escape must cancel External pending transaction"
    );
}
