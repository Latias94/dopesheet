use super::*;

use dopesheet::{ClipFieldEdit, FadeCurve, FadeEnvelope};

fn release_key(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers,
    }
}

const LARGE_TICK: i64 = 9_007_199_254_740_993;

fn fade_workspace() -> (DopesheetWorkspace, ClipId) {
    let (mut ws, _, _, clip, _) = mixed_rows();
    for (incoming, start, curve) in [
        (
            true,
            Tick(LARGE_TICK),
            FadeCurve::Exponential { exponent: 2.625 },
        ),
        (
            false,
            Tick(87),
            FadeCurve::CubicBezier {
                x1: 0.35,
                y1: 0.0,
                x2: 0.75,
                y2: 1.0,
            },
        ),
    ] {
        ws.apply_clip_field_edit(
            clip,
            ClipFieldEdit::FadeEnvelope {
                incoming,
                envelope: Some(FadeEnvelope {
                    start,
                    duration: Tick(31),
                    curve,
                }),
            },
            None,
        )
        .unwrap()
        .unwrap();
    }
    ws.session_mut().selection.clips.push(clip);
    (ws, clip)
}

#[test]
fn fade_text_commits_exact_ticks_once_across_layout_passes_and_escape_discards() {
    let (mut ws, clip) = fade_workspace();
    let mut inspector = TimelineInspector::new();
    let mut harness = Headless::new(vec2(540.0, 620.0));
    let draw =
        |harness: &mut Headless, inspector: &mut TimelineInspector, ws: &mut DopesheetWorkspace| {
            inspector_frame(harness, inspector, ws, vec![], Modifiers::NONE)
        };
    draw(&mut harness, &mut inspector, &mut ws);
    let frame = draw(&mut harness, &mut inspector, &mut ws);
    let head = ws.doc().stamp();
    let count = ws.history().undo_len();
    edit_text(
        &mut harness,
        &mut inspector,
        &mut ws,
        text_rect(&frame, &LARGE_TICK.to_string()).center(),
        &["900719925", "4740995"],
    );
    assert_eq!(ws.doc().stamp(), head);
    let mut changed = Vec::new();
    harness.panel(
        vec![key_event(Key::Enter, Modifiers::NONE)],
        Modifiers::NONE,
        |ui| {
            changed.push(inspector.show(ui, &mut ws).unwrap());
            if changed.len() == 1 {
                ui.ctx().request_discard("exercise a second layout pass");
            }
        },
    );
    assert_eq!(changed, [true, true]);
    assert_eq!(
        ws.doc().clip(clip).unwrap().fades.incoming.unwrap().start,
        Tick(LARGE_TICK + 2)
    );
    assert_eq!(ws.history().undo_len(), count + 1);

    let frame = draw(&mut harness, &mut inspector, &mut ws);
    edit_text(
        &mut harness,
        &mut inspector,
        &mut ws,
        text_rect(&frame, "2.625").center(),
        &["4", ".5"],
    );
    assert_eq!(ws.history().undo_len(), count + 1);
    inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![key_event(Key::Escape, Modifiers::NONE)],
        Modifiers::NONE,
    );
    assert_eq!(
        ws.doc().clip(clip).unwrap().fades.incoming.unwrap().curve,
        FadeCurve::Exponential { exponent: 2.625 }
    );

    let frame = draw(&mut harness, &mut inspector, &mut ws);
    edit_text(
        &mut harness,
        &mut inspector,
        &mut ws,
        text_rect(&frame, "0.35").center(),
        &["0.", "45"],
    );
    assert_eq!(ws.history().undo_len(), count + 1);
    for down in [true, false] {
        inspector_frame(
            &mut harness,
            &mut inspector,
            &mut ws,
            press(
                pos2(475.0, 450.0),
                PointerButton::Primary,
                down,
                Modifiers::NONE,
            ),
            Modifiers::NONE,
        );
    }
    assert_eq!(
        ws.doc().clip(clip).unwrap().fades.outgoing.unwrap().curve,
        FadeCurve::CubicBezier {
            x1: 0.45,
            y1: 0.0,
            x2: 0.75,
            y2: 1.0
        }
    );
    assert_eq!(ws.history().undo_len(), count + 2);
}

#[test]
fn external_fade_drag_submits_only_the_release_for_accept_or_reject() {
    for accept in [false, true] {
        let (mut ws, clip) = fade_workspace();
        ws.set_commit_policy(dopesheet::CommitPolicy::External);
        let mut inspector = TimelineInspector::new();
        let mut harness = Headless::new(vec2(540., 620.));
        let mut draw = |ws: &mut DopesheetWorkspace, events| {
            inspector_frame(&mut harness, &mut inspector, ws, events, Modifiers::NONE)
        };
        draw(&mut ws, vec![]);
        let start = text_rect(&draw(&mut ws, vec![]), "Start tick").center();
        let stamp = ws.stamp();
        let count = ws.history().undo_len();
        draw(
            &mut ws,
            press(start, PointerButton::Primary, true, Modifiers::NONE),
        );
        for dx in [17., 32., 24.] {
            let frame = draw(&mut ws, vec![Event::PointerMoved(start + vec2(dx, 0.))]);
            text_rect(&frame, &(LARGE_TICK + dx as i64).to_string());
            assert!(ws.pending_transaction().is_none());
            assert_eq!(ws.stamp(), stamp);
        }
        draw(
            &mut ws,
            press(
                start + vec2(24., 0.),
                PointerButton::Primary,
                false,
                Modifiers::NONE,
            ),
        );
        draw(&mut ws, vec![]);
        assert!(ws.pending_transaction().is_some());
        assert_eq!(ws.stamp(), stamp);
        if accept {
            ws.accept_pending().unwrap().unwrap();
        } else {
            ws.reject_pending().unwrap();
            assert_eq!(ws.stamp(), stamp);
        }
        assert!(ws.pending_transaction().is_none());
        assert_eq!(ws.history().undo_len(), count + usize::from(accept));
        assert_eq!(
            ws.doc().clip(clip).unwrap().fades.incoming.unwrap().start,
            Tick(LARGE_TICK + if accept { 24 } else { 0 })
        );
    }
}

#[test]
fn disappearing_fade_cancels_scrub_and_preserves_the_other_side() {
    let (mut ws, clip) = fade_workspace();
    let mut inspector = TimelineInspector::new();
    let mut harness = Headless::new(vec2(540.0, 620.0));
    let mut draw = |ws: &mut DopesheetWorkspace, events| {
        inspector_frame(&mut harness, &mut inspector, ws, events, Modifiers::NONE)
    };
    draw(&mut ws, vec![]);
    let frame = draw(&mut ws, vec![]);
    let start = text_rect(&frame, "Start tick").center();
    let count = ws.history().undo_len();
    draw(
        &mut ws,
        press(start, PointerButton::Primary, true, Modifiers::NONE),
    );
    for dx in [17.0, 24.0] {
        draw(&mut ws, vec![Event::PointerMoved(start + vec2(dx, 0.0))]);
    }
    let before = ws.doc().clip(clip).unwrap().fades;
    assert_eq!(before.incoming.unwrap().start, Tick(LARGE_TICK + 24));
    assert_eq!(ws.history().undo_len(), count + 1);
    ws.apply_clip_field_edit(
        clip,
        ClipFieldEdit::FadeEnvelope {
            incoming: true,
            envelope: None,
        },
        None,
    )
    .unwrap()
    .unwrap();
    draw(&mut ws, vec![Event::PointerMoved(start + vec2(35.0, 0.0))]);
    let frame = draw(
        &mut ws,
        press(
            start + vec2(35.0, 0.0),
            PointerButton::Primary,
            false,
            Modifiers::NONE,
        ),
    );
    assert_eq!(ws.doc().clip(clip).unwrap().fades.outgoing, before.outgoing);
    assert_eq!(ws.history().undo_len(), count + 2);
    let outgoing = text_rect(&frame, "Start tick").center();
    draw(
        &mut ws,
        press(outgoing, PointerButton::Primary, true, Modifiers::NONE),
    );
    let end = outgoing + vec2(20.0, 0.0);
    draw(&mut ws, vec![Event::PointerMoved(end)]);
    draw(
        &mut ws,
        press(end, PointerButton::Primary, false, Modifiers::NONE),
    );
    assert_eq!(
        ws.doc().clip(clip).unwrap().fades.outgoing.unwrap().start,
        Tick(107)
    );
    assert_eq!(ws.history().undo_len(), count + 3);
    ws.undo().unwrap().unwrap();
    assert_eq!(ws.doc().clip(clip).unwrap().fades.outgoing, before.outgoing);
}

fn click(
    harness: &mut Headless,
    widget: &mut TimelineWidget,
    ws: &mut DopesheetWorkspace,
    pos: Pos2,
    button: PointerButton,
) -> FullOutput {
    widget_frame(
        harness,
        widget,
        ws,
        press(pos, button, true, Modifiers::NONE),
        Modifiers::NONE,
    );
    widget_frame(
        harness,
        widget,
        ws,
        press(pos, button, false, Modifiers::NONE),
        Modifiers::NONE,
    )
    .0
}

#[test]
fn native_clipboard_events_share_menu_clipboard_and_dedup_raw_shortcuts() {
    let mut doc = TimelineDoc::new(DocId(961));
    let (source, keys) = test_curve(&mut doc, None, "Source", &[(200, 2.0), (400, 4.0)]);
    let (dest, _) = test_curve(&mut doc, None, "Destination", &[]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    let mut harness = Headless::new(vec2(1100.0, 600.0));
    let mut widget = TimelineWidget::new();
    let (_, out) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let canvas = out.canvas_rect.unwrap();
    let ruler = |x| pos2(canvas.left() + x, canvas.top() + 5.0);
    click(
        &mut harness,
        &mut widget,
        &mut ws,
        ruler(75.0),
        PointerButton::Primary,
    );
    ws.session_mut().selection.keys.push((source, keys[0]));
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![Event::Copy],
        Modifiers::NONE,
    );
    assert!(ws.editor().clipboard().is_some());
    let row = ws
        .snapshot()
        .visible_rows
        .iter()
        .find(|row| row.track_id == dest)
        .unwrap();
    let hit = pos2(
        canvas.left() + 320.0,
        canvas.top() + row.row_y_px + row.height_px * 0.5,
    );
    click(
        &mut harness,
        &mut widget,
        &mut ws,
        hit,
        PointerButton::Secondary,
    );
    let (menu, _) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    click(
        &mut harness,
        &mut widget,
        &mut ws,
        text_rect(&menu, "Paste Keys Here").center(),
        PointerButton::Primary,
    );
    assert_eq!(ws.doc().curve_track(dest).unwrap().values(), &[2.0]);

    let key = key_point(&ws, canvas, source, keys[1]);
    click(
        &mut harness,
        &mut widget,
        &mut ws,
        key,
        PointerButton::Secondary,
    );
    let (menu, _) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    click(
        &mut harness,
        &mut widget,
        &mut ws,
        text_rect(&menu, "Copy Keys").center(),
        PointerButton::Primary,
    );
    let command = Modifiers {
        ctrl: true,
        command: true,
        ..Modifiers::NONE
    };
    for (x, duplicated) in [(500.0, true), (550.0, false)] {
        click(
            &mut harness,
            &mut widget,
            &mut ws,
            ruler(x),
            PointerButton::Primary,
        );
        let before = ws.history().undo_len();
        let mut events = vec![key_event(Key::V, command)];
        if duplicated {
            events.push(Event::Paste("unrelated OS text".into()));
        }
        events.push(release_key(Key::V, command));
        widget_frame(&mut harness, &mut widget, &mut ws, events, command);
        assert_eq!(ws.history().undo_len(), before + 1);
        let at = ws.playback().playhead().floor_tick();
        let track = ws.doc().curve_track(source).unwrap();
        let i = track.times().binary_search(&at).unwrap();
        assert_eq!(track.values()[i], 4.0);
    }
}

#[test]
fn captured_escape_cancels_and_focused_arrows_keep_routing_to_canvas() {
    let (mut ws, track, key, ..) = mixed_rows();
    let mut harness = Headless::new(vec2(1100.0, 600.0));
    let mut widget = TimelineWidget::new();
    let (_, out) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let canvas = out.canvas_rect.unwrap();
    let point = key_point(&ws, canvas, track, key);
    let mut same_frame = press(point, PointerButton::Primary, true, Modifiers::NONE);
    same_frame.extend([
        key_event(Key::Escape, Modifiers::NONE),
        release_key(Key::Escape, Modifiers::NONE),
    ]);
    let (_, out) = widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        same_frame,
        Modifiers::NONE,
    );
    assert!(out.captured_button.is_none());
    assert_eq!(out.capture, dopesheet::CaptureEffect::NoChange);
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        press(point, PointerButton::Primary, false, Modifiers::NONE),
        Modifiers::NONE,
    );
    let (_, out) = widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        press(point, PointerButton::Primary, true, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert!(out.captured_button.is_some());
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![Event::PointerMoved(point + vec2(26.0, 0.0))],
        Modifiers::NONE,
    );
    assert!(ws.doc().active_preview_stamp().is_some());
    let (_, out) = widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![key_event(Key::Escape, Modifiers::NONE)],
        Modifiers::NONE,
    );
    assert!(matches!(out.capture, dopesheet::CaptureEffect::Release(_)));
    assert!(ws.doc().active_preview_stamp().is_none());
    assert_eq!(ws.history().undo_len(), 0);
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        press(point, PointerButton::Primary, false, Modifiers::NONE),
        Modifiers::NONE,
    );
    let before = ws.playback().playhead();
    for _ in 0..2 {
        let (_, out) = widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            vec![key_event(Key::ArrowRight, Modifiers::NONE)],
            Modifiers::NONE,
        );
        assert!(out.changes.playhead_changed);
    }
    assert!(ws.playback().playhead() > before);
}

#[test]
fn split_sash_secondary_click_does_not_reuse_canvas_menu_hit() {
    let (mut ws, track, key, ..) = mixed_rows();
    ws.set_view_mode(ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Raw,
    })
    .unwrap();
    let mut harness = Headless::new(vec2(1100.0, 600.0));
    let mut widget = TimelineWidget::new();
    let (_, out) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let canvas = out.canvas_rect.unwrap();
    let key = key_point(&ws, canvas, track, key);
    click(
        &mut harness,
        &mut widget,
        &mut ws,
        key,
        PointerButton::Secondary,
    );
    assert!(matches!(
        widget.context_menu().hit(),
        Some(HitTarget::Key { .. })
    ));
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![key_event(Key::Escape, Modifiers::NONE)],
        Modifiers::NONE,
    );
    let split = canvas.top() + ws.session().viewport.pane_y_ranges().graph.unwrap().0;
    let sash = pos2(canvas.right() - 45.0, split);
    let frame = click(
        &mut harness,
        &mut widget,
        &mut ws,
        sash,
        PointerButton::Secondary,
    );
    assert!(widget.context_menu().hit().is_none());
    assert!(!frame.shapes.iter().any(
        |shape| matches!(&shape.shape, Shape::Text(text) if text.galley.text() == "Copy Keys")
    ));
}

#[test]
fn short_rows_use_menu_flags_and_keep_inline_hits_inside_their_rows() {
    let mut doc = TimelineDoc::new(DocId(962));
    let (first, _) = test_curve(&mut doc, None, "Short", &[]);
    let (next, _) = test_curve(&mut doc, None, "Compact", &[]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.set_track_row_height(first, Some(12.0), None).unwrap();
    ws.set_track_row_height(next, Some(16.0), None).unwrap();
    let mut harness = Headless::new(vec2(1100.0, 600.0));
    let mut widget = TimelineWidget::new();
    let (frame, out) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let canvas = out.canvas_rect.unwrap();
    let boundary = canvas.top() + ws.snapshot().visible_rows[1].row_y_px;
    let pos = pos2(canvas.left() - 65.0, boundary - 1.0);
    click(
        &mut harness,
        &mut widget,
        &mut ws,
        pos,
        PointerButton::Primary,
    );
    assert!(
        !ws.doc()
            .track(next)
            .unwrap()
            .properties()
            .flags
            .contains(TrackFlags::MUTE)
    );
    click(
        &mut harness,
        &mut widget,
        &mut ws,
        pos + vec2(0.0, 2.0),
        PointerButton::Primary,
    );
    assert!(
        ws.doc()
            .track(next)
            .unwrap()
            .properties()
            .flags
            .contains(TrackFlags::MUTE)
    );
    click(
        &mut harness,
        &mut widget,
        &mut ws,
        text_rect(&frame, "Short").center(),
        PointerButton::Secondary,
    );
    let (menu, _) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    for label in ["Mute track", "Solo track", "Lock track"] {
        text_rect(&menu, label);
    }
    click(
        &mut harness,
        &mut widget,
        &mut ws,
        text_rect(&menu, "Mute track").center(),
        PointerButton::Primary,
    );
    assert!(
        ws.doc()
            .track(first)
            .unwrap()
            .properties()
            .flags
            .contains(TrackFlags::MUTE)
    );
    assert!(ws.snapshot().visible_rows[0].muted && ws.snapshot().visible_rows[1].muted);
}

#[test]
fn stationary_hover_rechecks_document_and_replays_cursor_on_second_pass() {
    let (mut ws, track, key, ..) = mixed_rows();
    let mut harness = Headless::new(vec2(1100.0, 600.0));
    let mut widget = TimelineWidget::new();
    let (_, out) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let point = key_point(&ws, out.canvas_rect.unwrap(), track, key);
    let mut passes = 0;
    let frame = harness.panel(vec![Event::PointerMoved(point)], Modifiers::NONE, |ui| {
        widget.show(ui, &mut ws).unwrap();
        passes += 1;
        if passes == 1 {
            ui.ctx().request_discard("test cursor on the final pass");
        }
    });
    assert_eq!(passes, 2);
    assert_eq!(frame.platform_output.cursor_icon, egui::CursorIcon::Grab);
    ws.apply_key_field_edit(track, key, crate::KeyFieldEdit::Tick(Tick(800)), None)
        .unwrap()
        .unwrap();
    let (frame, _) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    assert_ne!(frame.platform_output.cursor_icon, egui::CursorIcon::Grab);
}

#[test]
fn middle_pan_owns_divider_and_narrow_window_keeps_the_header_preference() {
    let (mut ws, ..) = mixed_rows();
    ws.set_view_mode(ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Raw,
    })
    .unwrap();
    let mut harness = Headless::new(vec2(1100.0, 600.0));
    let mut widget = TimelineWidget::new();
    let (_, out) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let canvas = out.canvas_rect.unwrap();
    let width = widget.config.track_header_width;
    let split = canvas.top() + ws.session().viewport.pane_y_ranges().graph.unwrap().0;
    let start = pos2(canvas.left() + 100.0, split + 40.0);
    let sash = pos2(canvas.left(), start.y);
    let (_, out) = widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        press(start, PointerButton::Middle, true, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert_eq!(
        out.captured_button,
        Some(dopesheet::interaction::PointerButton::Middle)
    );
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        press(sash, PointerButton::Primary, true, Modifiers::NONE),
        Modifiers::NONE,
    );
    let moved = sash + vec2(45.0, 0.0);
    let (_, out) = widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![Event::PointerMoved(moved)],
        Modifiers::NONE,
    );
    assert_eq!(
        out.captured_button,
        Some(dopesheet::interaction::PointerButton::Middle)
    );
    assert_eq!(widget.config.track_header_width, width);
    for button in [PointerButton::Primary, PointerButton::Middle] {
        widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            press(moved, button, false, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    harness.size.x = 145.0;
    let (_, narrow) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    assert!(narrow.canvas_rect.unwrap().width() >= 64.0);
    assert_eq!(widget.config.track_header_width, width);
    harness.size.x = 1100.0;
    widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    assert_eq!(ws.session().viewport.layout.header_width_px, width);
}

#[test]
fn short_and_narrow_graphs_keep_readable_ticks_without_badge_overlap() {
    use crate::render_snapshot_to_painter;
    let (mut ws, ..) = mixed_rows();
    ws.mutate_viewport(|v| {
        v.canvas_px = (160.0, v.layout.ruler_height_px + 100.0);
        v.mode = ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        };
        v.value_min = 0.0;
        v.value_max = 1.0;
    })
    .unwrap();
    ws.rebuild_snapshot().unwrap();
    let mut harness = Headless::new(vec2(420.0, 700.0));
    let mut draw = |ws: &DopesheetWorkspace| {
        harness.panel(vec![], Modifiers::NONE, |ui| {
            let viewport = &ws.session().viewport;
            let rect = Rect::from_min_size(
                ui.cursor().min,
                vec2(viewport.canvas_px.0, viewport.canvas_px.1),
            );
            render_snapshot_to_painter(
                ui.painter(),
                rect,
                ws.doc(),
                viewport,
                ws.snapshot(),
                &TimelineTheme::light_studio(),
            );
        })
    };
    let frame = draw(&ws);
    let midpoint = text_rect(&frame, "0.5");
    assert!(!midpoint.intersects(text_rect(&frame, "VALUE AXIS").expand2(vec2(6.0, 3.0))));

    ws.mutate_viewport(|v| {
        v.canvas_px = (160.0, 600.0);
        v.mode = ViewMode::Split {
            split_ratio: 0.4,
            y_mode: YAxisMode::Raw,
        };
        v.value_min = 1.0;
        v.value_max = 1.0004;
    })
    .unwrap();
    ws.rebuild_snapshot().unwrap();
    let frame = draw(&ws);
    let badge = text_rect(&frame, "VALUE AXIS").expand2(vec2(6.0, 3.0));
    for label in ["1.0001", "1.0002", "1.0003"] {
        assert!(
            !text_rect(&frame, label)
                .expand2(vec2(4.0, 1.0))
                .intersects(badge)
        );
    }
    assert!(!frame.shapes.iter().any(
        |shape| matches!(&shape.shape, Shape::Text(text) if text.galley.text() == "GRAPH EDITOR")
    ));
}
