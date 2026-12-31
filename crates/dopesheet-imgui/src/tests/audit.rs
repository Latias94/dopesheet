use super::*;

use dopesheet::{MarkerFieldEdit, MarkerId};

fn marker_input_position(ui: &Ui) -> [f32; 2] {
    let [x, y] = ui.cursor_screen_pos();
    [
        x + 80.0,
        y + ui.text_line_height_with_spacing() + ui.frame_height() * 0.5,
    ]
}

fn click_label(imgui: &mut Headless, point: [f32; 2], mut show: impl FnMut(&Ui)) {
    imgui.mouse(point);
    for down in [true, false] {
        imgui.button(MouseButton::Left, down);
        imgui.frame(&mut show);
    }
}

fn set_label(ws: &mut DopesheetWorkspace, marker: MarkerId, label: &str) {
    ws.apply_marker_field_edit(marker, MarkerFieldEdit::Label(label.into()), None)
        .unwrap()
        .unwrap();
}

#[test]
fn marker_label_escape_external_commit_nul_and_reload_preserve_canonical_text() {
    let (mut ws, _, _, _, marker) = mixed_rows();
    ws.session_mut().selection.markers.push(marker);
    let mut imgui = Headless::new();
    let mut inspector = TimelineInspector::new();
    let mut point = [0.0; 2];
    imgui.frame(|ui| {
        point = marker_input_position(ui);
        inspector.show(ui, "marker", &mut ws).unwrap();
    });
    click_label(&mut imgui, point, |ui| {
        assert!(!inspector.show(ui, "marker", &mut ws).unwrap());
    });
    imgui.context.io_mut().add_input_character('X');
    imgui.frame(|ui| {
        assert!(!inspector.show(ui, "marker", &mut ws).unwrap());
    });
    let head = ws.doc().stamp();
    imgui.context.io_mut().add_key_event(Key::Escape, true);
    imgui.frame(|ui| {
        assert!(!inspector.show(ui, "marker", &mut ws).unwrap());
    });
    assert_eq!(ws.doc().stamp(), head);
    assert_eq!(ws.history().undo_len(), 0);
    assert_eq!(ws.doc().marker(marker).unwrap().label, "Cue");
    imgui.context.io_mut().add_key_event(Key::Escape, false);
    imgui.frame(|ui| {
        inspector.show(ui, "marker", &mut ws).unwrap();
    });

    click_label(&mut imgui, point, |ui| {
        inspector.show(ui, "marker", &mut ws).unwrap();
    });
    imgui.context.io_mut().add_input_character('Y');
    imgui.frame(|ui| {
        assert!(!inspector.show(ui, "marker", &mut ws).unwrap());
    });
    set_label(&mut ws, marker, "Peer");
    imgui.context.io_mut().add_input_character('Z');
    imgui.context.io_mut().add_key_event(Key::Enter, true);
    imgui.frame(|ui| {
        assert!(!inspector.show(ui, "marker", &mut ws).unwrap());
    });
    assert_eq!(ws.doc().marker(marker).unwrap().label, "Peer");
    assert_eq!(ws.history().undo_len(), 1);
    imgui.context.io_mut().add_key_event(Key::Enter, false);

    set_label(&mut ws, marker, "Cue\0suffix");
    imgui.frame(|ui| {
        inspector.show(ui, "marker", &mut ws).unwrap();
    });
    click_label(&mut imgui, point, |ui| {
        inspector.show(ui, "marker", &mut ws).unwrap();
    });
    imgui.context.io_mut().add_input_character('W');
    imgui.frame(|ui| {
        assert!(!inspector.show(ui, "marker", &mut ws).unwrap());
    });
    assert_eq!(ws.doc().marker(marker).unwrap().label, "Cue\0suffix");
    assert_eq!(ws.history().undo_len(), 2);

    set_label(&mut ws, marker, "Original instance");
    imgui.frame(|ui| {
        inspector.show(ui, "marker", &mut ws).unwrap();
    });
    click_label(&mut imgui, point, |ui| {
        inspector.show(ui, "marker", &mut ws).unwrap();
    });
    imgui.context.io_mut().add_input_character('Q');
    imgui.frame(|ui| {
        assert!(!inspector.show(ui, "marker", &mut ws).unwrap());
    });
    let (mut reopened, _, _, _, reused) = mixed_rows();
    assert_eq!(marker, reused);
    reopened.session_mut().selection.markers.push(reused);
    imgui.context.io_mut().add_key_event(Key::Enter, true);
    imgui.frame(|ui| {
        assert!(!inspector.show(ui, "marker", &mut reopened).unwrap());
    });
    assert_eq!(reopened.doc().marker(reused).unwrap().label, "Cue");
    assert_eq!(reopened.history().undo_len(), 0);
}

#[test]
fn marker_draft_cannot_publish_on_another_pane() {
    let (ws, _, _, _, marker) = mixed_rows();
    let mut host = MultiViewHost::from_doc(ws.doc().clone()).unwrap();
    let viewport = ws.session().viewport;
    let first = host.create_pane(viewport).unwrap();
    let second = host.create_pane(viewport).unwrap();
    for pane in [first, second] {
        host.editor(pane)
            .unwrap()
            .session_mut()
            .selection
            .markers
            .push(marker);
    }
    let mut imgui = Headless::new();
    let mut inspector = TimelineInspector::new();
    let mut point = [0.0; 2];
    imgui.frame(|ui| {
        point = marker_input_position(ui);
        inspector.show_pane(ui, "label", &mut host, first).unwrap();
    });
    click_label(&mut imgui, point, |ui| {
        inspector.show_pane(ui, "label", &mut host, first).unwrap();
    });
    imgui.context.io_mut().add_input_character('!');
    imgui.frame(|ui| {
        assert!(!inspector.show_pane(ui, "label", &mut host, first).unwrap());
    });
    host.editor(second)
        .unwrap()
        .apply_marker_field_edit(marker, MarkerFieldEdit::Label("Peer pane".into()), None)
        .unwrap()
        .unwrap();
    imgui.context.io_mut().add_key_event(Key::Enter, true);
    imgui.frame(|ui| {
        assert!(!inspector.show_pane(ui, "label", &mut host, second).unwrap());
    });
    assert_eq!(host.doc().marker(marker).unwrap().label, "Peer pane");
    assert_eq!(host.history().undo_len(), 1);
}

#[test]
fn external_history_panels_leave_publication_to_the_host() {
    let (mut ws, _, track, key, _) = authored_keys();
    ws.set_history_policy(dopesheet::HistoryPolicy::External);
    ws.set_commit_policy(dopesheet::CommitPolicy::External);
    let mut host = MultiViewHost::new(DocId(47));
    host.set_history_policy(dopesheet::HistoryPolicy::External);
    let mut imgui = Headless::new();
    imgui.frame(|ui| {
        assert!(!TimelineHistoryPanel.show(ui, "workspace", &mut ws).unwrap());
        assert!(
            !TimelineHistoryPanel
                .show_host(ui, "host", &mut host)
                .unwrap()
        );
    });
    let head = ws.doc().stamp();
    assert!(!apply_key_field_edit(&mut ws, track, key, KeyFieldEdit::Value(7.0)).unwrap());
    assert_eq!(ws.doc().stamp(), head);
    assert!(ws.pending_transaction().is_some());
    assert!(ws.accept_pending().unwrap().unwrap().undo.is_some());
    assert_eq!(ws.history().undo_len(), 0);
}

#[test]
fn external_release_blocks_same_frame_delete_and_next_edit_until_hidden_preview_is_accepted() {
    check_release(dopesheet::CommitPolicy::External);
}

#[test]
fn external_history_preserves_immediate_drag_inverse_against_same_frame_delete() {
    check_release(dopesheet::CommitPolicy::Immediate);
}

fn check_release(policy: dopesheet::CommitPolicy) {
    let (mut ws, track, a, ..) = mixed_rows();
    let original = key(&ws, track, a).tick;
    ws.session_mut().snap_config.enabled_time = false;
    ws.set_commit_policy(policy);
    ws.set_history_policy(dopesheet::HistoryPolicy::External);
    let stamp = ws.stamp();
    let mut imgui = Headless::new();
    imgui
        .context
        .io_mut()
        .set_config_input_trickle_event_queue(false);
    let config = TimelineWidgetConfig::default();
    let mut widget = TimelineWidget::new();
    let mut point = [0.; 2];
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
        let viewport = &ws.session().viewport;
        let [x, y] = outliner_origin(ui, viewport);
        let (px, py) = local_key(&ws, a);
        point = [x + viewport.layout.header_width_px + px, y + py];
    });
    let mut show = |ui: &Ui, ws: &mut DopesheetWorkspace| {
        let out = widget.show(ui, "timeline", ws, &config).unwrap();
        if policy == dopesheet::CommitPolicy::External {
            assert!(out.committed.is_none() && !out.changes.document_changed);
            assert_eq!(out.pending_transaction, ws.pending_transaction().is_some());
            assert_eq!(ws.stamp(), stamp);
        } else {
            assert!(!out.pending_transaction);
        }
    };
    imgui.mouse(point);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| show(ui, &mut ws));
    imgui.mouse([point[0] + 80., point[1]]);
    imgui.frame(|ui| show(ui, &mut ws));
    assert!(ws.doc().active_preview_stamp().is_some());
    imgui.button(MouseButton::Left, false);
    imgui.context.io_mut().add_key_event(Key::Delete, true);
    imgui.frame(|ui| {
        assert!(ui.is_mouse_released(MouseButton::Left) && ui.is_key_pressed(Key::Delete));
        show(ui, &mut ws);
    });
    if policy == dopesheet::CommitPolicy::External {
        let preview = ws.pending_transaction().unwrap().preview_stamp().unwrap();
        imgui.context.io_mut().add_key_event(Key::Backspace, true);
        imgui.frame(|ui| show(ui, &mut ws));
        widget.cancel_input(&mut ws).unwrap();
        assert_eq!(
            ws.pending_transaction().unwrap().preview_stamp(),
            Some(preview)
        );
        let inverse = ws.accept_pending().unwrap().unwrap().undo.unwrap();
        assert!(key(&ws, track, a).tick > original);
        ws.replay_undo(inverse).unwrap();
        assert_eq!(key(&ws, track, a).tick, original);
    } else {
        // Under CommitPolicy::Immediate + HistoryPolicy::External, both the drag release
        // and the same-frame Delete key enqueue FIFO undo records without silent drops.
        let records: Vec<_> = ws.drain_undo_records().collect();
        assert_eq!(records.len(), 2);
        let mut iter = records.into_iter().rev();
        ws.replay_undo(iter.next().unwrap()).unwrap();
        assert!(key(&ws, track, a).tick > original);
        ws.replay_undo(iter.next().unwrap()).unwrap();
        assert_eq!(key(&ws, track, a).tick, original);
    }
}

#[test]
fn destructive_keys_go_to_one_canvas_in_a_shared_imgui_window() {
    let (mut first, _, track_a, key_a, _) = authored_keys();
    let (mut second, _, track_b, key_b, _) = authored_keys();
    let mut a = TimelineWidget::new();
    let mut b = TimelineWidget::new();
    let mut imgui = Headless::new();
    let config = TimelineWidgetConfig {
        track_header_width: 0.0,
        ..Default::default()
    };
    let mut draw = |ui: &Ui| {
        for (id, widget, ws) in [("A", &mut a, &mut first), ("B", &mut b, &mut second)] {
            let _id = ui.push_id(id);
            widget
                .show_canvas(
                    ui,
                    &mut ws.editor(),
                    [520.0, 160.0],
                    &config,
                    None,
                    &mut crate::TimelineWidgetOutput::default(),
                )
                .unwrap();
        }
    };
    imgui.frame(&mut draw);
    imgui.mouse([220.0, 16.0]);
    for down in [true, false] {
        imgui.button(MouseButton::Left, down);
        imgui.frame(&mut draw);
    }
    imgui.mouse([220.0, 195.0]);
    imgui.context.io_mut().add_key_event(Key::Delete, true);
    imgui.frame(&mut draw);
    assert!(
        first
            .doc()
            .curve_track(track_a)
            .unwrap()
            .key(key_a)
            .is_none()
    );
    assert!(
        second
            .doc()
            .curve_track(track_b)
            .unwrap()
            .key(key_b)
            .is_some()
    );
    assert_eq!(
        (first.history().undo_len(), second.history().undo_len()),
        (1, 0)
    );
}

#[test]
fn canvas_shortcuts_and_context_menu_share_clipboard_at_hit_and_playhead() {
    let (mut ws, group, track, a, b) = authored_keys();
    let dest = ws
        .doc_mut()
        .add_track(Some(group), TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let mut widget = TimelineWidget::new();
    let mut imgui = Headless::new();
    let config = TimelineWidgetConfig::default();
    let mut origin = [0.0; 2];
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
        origin = outliner_origin(ui, &ws.session().viewport);
    });
    let blank = [
        origin[0] + config.track_header_width + 100.0,
        origin[1] + 5.0,
    ];
    imgui.mouse(blank);
    for down in [true, false] {
        imgui.button(MouseButton::Middle, down);
        imgui.frame(|ui| {
            widget.show(ui, "timeline", &mut ws, &config).unwrap();
        });
    }
    imgui.context.io_mut().add_key_event(Key::ModCtrl, true);
    imgui.context.io_mut().add_key_event(Key::C, true);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    assert!(ws.editor().clipboard().is_some());
    imgui.context.io_mut().add_key_event(Key::C, false);
    let mut menu = ContextMenuState::default();
    let row = ws
        .snapshot()
        .visible_rows
        .iter()
        .find(|row| row.track_id == dest)
        .unwrap();
    let at = (410.0, row.row_y_px + row.height_px * 0.5);
    assert!(menu.open(ws.doc(), ws.session(), at).unwrap());
    assert!(
        menu.dispatch(&mut ws, ContextMenuAction::PasteAtHit)
            .unwrap()
    );
    let pasted = ws.doc().curve_track(dest).unwrap();
    assert_eq!(pasted.values(), &[key(&ws, track, a).value]);
    assert_eq!(
        pasted.times()[0],
        ws.session()
            .viewport
            .x_to_tick_real(f64::from(at.0))
            .unwrap()
            .round_tick()
            .unwrap()
    );

    let at = local_key(&ws, b);
    assert!(menu.open(ws.doc(), ws.session(), at).unwrap());
    menu.dispatch(&mut ws, ContextMenuAction::Copy).unwrap();
    ws.editor().seek(TickReal::from_tick(Tick(302)));
    imgui.context.io_mut().add_key_event(Key::V, true);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    let authored = ws.doc().curve_track(track).unwrap();
    assert_eq!(
        authored.values()[authored.times().binary_search(&Tick(302)).unwrap()],
        key(&ws, track, b).value
    );
}

#[test]
fn short_rows_expose_flags_in_menu_and_clip_the_adjacent_inline_button() {
    let (mut ws, group, next, ..) = authored_keys();
    ws.set_track_row_height(group, Some(12.0), None).unwrap();
    ws.set_track_row_height(next, Some(16.0), None).unwrap();
    let mut widget = TimelineWidget::new();
    let mut imgui = Headless::new();
    let config = TimelineWidgetConfig::default();
    let mut origin = [0.0; 2];
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
        origin = outliner_origin(ui, &ws.session().viewport);
    });
    let boundary = origin[1] + ws.snapshot().visible_rows[1].row_y_px;
    let x = origin[0] + config.track_header_width - 65.0;
    for (y, muted) in [(boundary - 1.0, false), (boundary + 1.0, true)] {
        imgui.mouse([x, y]);
        for down in [true, false] {
            imgui.button(MouseButton::Left, down);
            imgui.frame(|ui| {
                widget.show(ui, "timeline", &mut ws, &config).unwrap();
            });
        }
        assert_eq!(ws.snapshot().visible_rows[1].muted, muted);
    }
    let menu = [origin[0] + 60.0, boundary - 5.0];
    imgui.mouse(menu);
    for down in [true, false] {
        imgui.button(MouseButton::Right, down);
        imgui.frame(|ui| {
            widget.show(ui, "timeline", &mut ws, &config).unwrap();
        });
    }
    let mut mute = menu;
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
        mute[0] += 30.0;
        mute[1] += 8.0 + ui.text_line_height_with_spacing() * 2.5;
    });
    click_label(&mut imgui, mute, |ui| {
        let out = widget.show(ui, "timeline", &mut ws, &config).unwrap();
        assert_eq!(out.row_metrics, ws.editor().header_row_metrics());
        assert_eq!(out.header_rows_revision, ws.editor().header_rows_revision());
    });
    assert!(
        ws.doc()
            .track(group)
            .unwrap()
            .properties()
            .flags
            .contains(TrackFlags::MUTE)
    );
    assert!(ws.snapshot().visible_rows[0].muted);
}

#[test]
fn hovered_canvas_refreshes_cursor_on_stationary_document_change() {
    let (mut ws, _, track, _, key) = authored_keys();
    let mut imgui = Headless::new();
    let mut widget = TimelineWidget::new();
    let config = TimelineWidgetConfig::default();
    let mut origin = [0.0; 2];
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
        origin = outliner_origin(ui, &ws.session().viewport);
    });
    let (x, y) = local_key(&ws, key);
    imgui.mouse([origin[0] + config.track_header_width + x, origin[1] + y]);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
        assert_eq!(ui.mouse_cursor(), Some(dear_imgui_rs::MouseCursor::Hand));
        assert_eq!(
            ws.snapshot().interaction.hovered,
            Some(dopesheet::view::HoverTarget::Key {
                track_id: track,
                key_id: key,
            })
        );
    });
    ws.apply_key_field_edit(track, key, KeyFieldEdit::Tick(Tick(360)), None)
        .unwrap()
        .unwrap();
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
        assert!(
            !matches!(
                ws.session().hit_test_point(ws.doc(), (x, y)).unwrap(),
                HitTarget::Key { .. }
            ),
            "fixture must move the key away from the cursor"
        );
        assert_ne!(ui.mouse_cursor(), Some(dear_imgui_rs::MouseCursor::Hand));
    });
}
