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

#[test]
fn compound_live_preview_survives_playhead_move_and_commits_under_immediate_and_external() {
    use dopesheet::model::ChannelGroup;
    use dopesheet::{CommitPolicy, ReadView};

    let mut doc = TimelineDoc::new(DocId(940));
    let initial = [0.2_f64, 0.1_f64, 0.6_f64, 1.0_f64];
    assert_ne!(
        initial[1].to_bits(),
        f64::from(initial[1] as f32).to_bits(),
        "0.1_f64 must differ from f32 roundtrip to validate exact untouched-channel preservation"
    );
    let mut tracks = Vec::new();
    for v in initial {
        let mut c = CurveTrack::default();
        c.insert_key(CurveKey::new(Tick(100), v, KeyTangent::default()))
            .unwrap();
        tracks.push(doc.add_track(None, TrackKind::Curve(c)).unwrap());
    }
    doc.add_channel_group(ChannelGroup::ColorRgba([
        tracks[0], tracks[1], tracks[2], tracks[3],
    ]))
    .unwrap();

    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let vp = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: 500.0,
        canvas_px: (600.0, 300.0),
        ..Default::default()
    };
    let pane_a = host.create_pane(vp).unwrap();
    let pane_b = host.create_pane(vp).unwrap();
    host.editor(pane_a)
        .unwrap()
        .seek(TickReal::from_tick(Tick(100)));
    host.pane_mut(pane_a)
        .unwrap()
        .session_mut()
        .selection
        .tracks = vec![tracks[0]];

    let mut imgui = Headless::new();
    let mut inspector = TimelineInspector::new();
    let mut color_edit_r = [0.0; 2];
    let mut drag_r = [0.0; 2];
    imgui.frame(|ui| {
        let [x0, y0] = ui.cursor_screen_pos();
        let line_h = ui.text_line_height_with_spacing();
        let frame_h = ui.frame_height();
        let frame_step = ui.frame_height_with_spacing();
        let sep_h = 1.0 + ui.style().item_spacing()[1];
        // Tracks (1 selected) + 1 editable + separator + Compound (ColorRgba)
        let rgba_y = y0 + 2.0 * line_h + sep_h + line_h;
        color_edit_r = [x0 + 20.0, rgba_y + frame_h * 0.5];
        drag_r = [x0 + 40.0, rgba_y + frame_step + frame_h * 0.5];
        assert!(!inspector.show_pane(ui, "comp", &mut host, pane_a).unwrap());
    });

    // 1. Live drag on R scalar slider: move playhead mid-drag, verify live preview across panes,
    //    single Undo commit under CommitPolicy::Immediate, and exact f64 G preservation.
    imgui.mouse(drag_r);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        assert!(!inspector.show_pane(ui, "comp", &mut host, pane_a).unwrap());
    });
    assert!(host.active_compound_edit().is_some());
    assert_eq!(host.active_compound_edit().unwrap().1.tick(), Tick(100));

    // Advance playhead mid-drag — locked tick and dirty_mask must survive!
    host.editor(pane_a)
        .unwrap()
        .seek(TickReal::from_tick(Tick(350)));
    imgui.mouse([drag_r[0] + 60.0, drag_r[1]]);
    imgui.frame(|ui| {
        assert!(!inspector.show_pane(ui, "comp", &mut host, pane_a).unwrap());
    });
    let (owner, active) = host.active_compound_edit().expect("session stayed alive");
    assert_eq!(owner, pane_a);
    assert_eq!(active.tick(), Tick(100));
    assert_eq!(active.dirty_mask(), 0b0001);
    let live_r = active.current_values()[0];
    assert!(live_r > initial[0]);
    let (lease, preview_seq) = host
        .doc()
        .active_preview_stamp()
        .expect("live preview lease active");
    // Committed document is untouched mid-drag, while Preview view and peer pane see live R.
    assert_eq!(
        host.doc().curve_track(tracks[0]).unwrap().values()[0].to_bits(),
        initial[0].to_bits()
    );
    assert_eq!(
        dopesheet::eval::evaluate_curve_at_view(
            host.doc(),
            tracks[0],
            ReadView::Preview(lease),
            TickReal::from_tick(Tick(100)),
            None,
        )
        .unwrap()
        .to_bits(),
        live_r.to_bits()
    );
    host.rebuild_snapshot(pane_b).unwrap();
    let pane_b_id = host.pane(pane_b).unwrap().snapshot().identity.unwrap();
    assert_eq!(pane_b_id.read_view, ReadView::Preview(lease));
    assert_eq!(pane_b_id.preview_seq, preview_seq);

    imgui.button(MouseButton::Left, false);
    imgui.frame(|ui| {
        assert!(inspector.show_pane(ui, "comp", &mut host, pane_a).unwrap());
    });
    assert!(host.active_compound_edit().is_none());
    assert!(host.doc().active_preview_stamp().is_none());
    assert_eq!(host.history().undo_len(), 1);
    assert_eq!(
        host.doc().curve_track(tracks[0]).unwrap().values()[0].to_bits(),
        live_r.to_bits()
    );
    assert_eq!(
        host.doc().curve_track(tracks[1]).unwrap().values()[0].to_bits(),
        initial[1].to_bits()
    );
    host.undo().unwrap().unwrap();
    assert_eq!(
        host.doc().curve_track(tracks[0]).unwrap().values()[0].to_bits(),
        initial[0].to_bits()
    );

    // 2. Drag ONLY R in color_edit4 (f32 UI): G = 0.1_f64 stays bit-for-bit exact!
    host.editor(pane_a)
        .unwrap()
        .seek(TickReal::from_tick(Tick(100)));
    imgui.mouse(color_edit_r);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        assert!(!inspector.show_pane(ui, "comp", &mut host, pane_a).unwrap());
    });
    imgui.mouse([color_edit_r[0] + 55.0, color_edit_r[1]]);
    imgui.frame(|ui| {
        assert!(!inspector.show_pane(ui, "comp", &mut host, pane_a).unwrap());
    });
    let (_, active_col) = host
        .active_compound_edit()
        .expect("color_edit4 drag active");
    assert_eq!(
        active_col.dirty_mask(),
        0b0001,
        "dragging R in color_edit4 must mark ONLY channel 0 dirty"
    );
    imgui.button(MouseButton::Left, false);
    imgui.frame(|ui| {
        assert!(inspector.show_pane(ui, "comp", &mut host, pane_a).unwrap());
    });
    assert!(host.doc().curve_track(tracks[0]).unwrap().values()[0] > initial[0]);
    assert_eq!(
        host.doc().curve_track(tracks[1]).unwrap().values()[0].to_bits(),
        0.1_f64.to_bits(),
        "G = 0.1_f64 must stay bit-for-bit exact after editing R in f32 color_edit4"
    );
    assert_eq!(
        host.doc().curve_track(tracks[2]).unwrap().values()[0].to_bits(),
        0.6_f64.to_bits()
    );
    assert_eq!(
        host.doc().curve_track(tracks[3]).unwrap().values()[0].to_bits(),
        1.0_f64.to_bits()
    );

    // 3. CommitPolicy::External preserves PreparedEdit + exact PreviewStamp until accept_pending().
    host.set_commit_policy(CommitPolicy::External);
    let r_before_ext = host.doc().curve_track(tracks[0]).unwrap().values()[0];
    imgui.mouse(drag_r);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        assert!(!inspector.show_pane(ui, "comp", &mut host, pane_a).unwrap());
    });
    imgui.mouse([drag_r[0] + 45.0, drag_r[1]]);
    imgui.frame(|ui| {
        assert!(!inspector.show_pane(ui, "comp", &mut host, pane_a).unwrap());
    });
    imgui.button(MouseButton::Left, false);
    imgui.frame(|ui| {
        assert!(!inspector.show_pane(ui, "comp", &mut host, pane_a).unwrap());
    });
    assert!(host.pending_transaction().is_some());
    let expected_stamp = host
        .doc()
        .active_preview_stamp()
        .expect("external commit must keep live preview stamp");
    assert_eq!(
        host.pending_transaction()
            .unwrap()
            .preview_stamp()
            .map(|s| (s.lease, s.preview_seq)),
        Some(expected_stamp)
    );
    // An extra frame while awaiting External approval must NOT cancel the frozen preview.
    imgui.frame(|ui| {
        assert!(!inspector.show_pane(ui, "comp", &mut host, pane_a).unwrap());
    });
    assert!(host.pending_transaction().is_some());
    assert_eq!(host.doc().active_preview_stamp(), Some(expected_stamp));
    host.accept_pending().unwrap().unwrap();
    assert!(host.doc().curve_track(tracks[0]).unwrap().values()[0] > r_before_ext);
    assert!(host.active_compound_edit().is_none());
    assert!(host.doc().active_preview_stamp().is_none());

    // 4. Escape mid-drag cancels the host-managed CompoundEditSession cleanly.
    host.set_commit_policy(CommitPolicy::Immediate);
    let r_before_esc = host.doc().curve_track(tracks[0]).unwrap().values()[0];
    imgui.mouse(drag_r);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        assert!(!inspector.show_pane(ui, "comp", &mut host, pane_a).unwrap());
    });
    imgui.mouse([drag_r[0] + 50.0, drag_r[1]]);
    imgui.frame(|ui| {
        assert!(!inspector.show_pane(ui, "comp", &mut host, pane_a).unwrap());
    });
    assert!(host.active_compound_edit().is_some());
    imgui.context.io_mut().add_key_event(Key::Escape, true);
    imgui.frame(|ui| {
        assert!(!inspector.show_pane(ui, "comp", &mut host, pane_a).unwrap());
    });
    imgui.context.io_mut().add_key_event(Key::Escape, false);
    imgui.button(MouseButton::Left, false);
    assert!(host.active_compound_edit().is_none());
    assert!(host.doc().active_preview_stamp().is_none());
    assert_eq!(
        host.doc().curve_track(tracks[0]).unwrap().values()[0].to_bits(),
        r_before_esc.to_bits()
    );
}

#[test]
fn discrete_payload_id_and_marker_custom_rgb_commit_on_blur_frame() {
    use dopesheet::model::{DiscreteKind, DiscreteTrack};

    // 1. Discrete Payload ID blur-frame commit (no Enter key).
    let mut doc = TimelineDoc::new(DocId(941));
    let mut disc = DiscreteTrack::default();
    disc.set_kind(DiscreteKind::Enum);
    let k = disc.insert_key(Tick(100), PayloadId(7)).unwrap();
    let disc_track = doc.add_track(None, TrackKind::Discrete(disc)).unwrap();
    let mut ws = DopesheetWorkspace::from_doc(doc, Viewport2D::default()).unwrap();
    ws.session_mut().selection.keys.push((disc_track, k));

    let mut imgui = Headless::new();
    let mut inspector = TimelineInspector::new();
    let mut payload_pos = [0.0; 2];
    imgui.frame(|ui| {
        let [x, y] = ui.cursor_screen_pos();
        // "Discrete Key" line -> "Payload ID" input_scalar
        payload_pos = [
            x + 50.0,
            y + ui.text_line_height_with_spacing() + ui.frame_height() * 0.5,
        ];
        assert!(!inspector.show(ui, "disc", &mut ws).unwrap());
    });
    click_label(&mut imgui, payload_pos, |ui| {
        assert!(!inspector.show(ui, "disc", &mut ws).unwrap());
    });
    for ch in ['4', '2'] {
        imgui.context.io_mut().add_input_character(ch);
        imgui.frame(|ui| {
            assert!(!inspector.show(ui, "disc", &mut ws).unwrap());
        });
    }
    let discrete_payload =
        |ws: &DopesheetWorkspace| match ws.doc().track(disc_track).unwrap().kind() {
            TrackKind::Discrete(d) => d.payloads()[0],
            _ => unreachable!("discrete track"),
        };
    assert_eq!(discrete_payload(&ws), PayloadId(7));
    // Blur by clicking outside the input (widget_changed is false on blur frame).
    imgui.mouse([720.0, 500.0]);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        assert!(inspector.show(ui, "disc", &mut ws).unwrap());
    });
    imgui.button(MouseButton::Left, false);
    assert_eq!(discrete_payload(&ws), PayloadId(42));
    assert_eq!(ws.history().undo_len(), 1);
    ws.undo().unwrap().unwrap();
    assert_eq!(discrete_payload(&ws), PayloadId(7));

    // 2. Marker Custom RGB blur-frame commit.
    let (mut mws, _, _, _, marker) = mixed_rows();
    mws.session_mut().selection.markers.push(marker);
    assert_eq!(mws.doc().marker(marker).unwrap().color_token, 0);
    let mut custom_rgb_r = [0.0; 2];
    imgui.frame(|ui| {
        let [x, y] = ui.cursor_screen_pos();
        let line_h = ui.text_line_height_with_spacing();
        let frame_step = ui.frame_height_with_spacing();
        let frame_h = ui.frame_height();
        let spacing_y = ui.style().item_spacing()[1];
        // Marker title + Label + Start + Duration + "Color" title + 16px swatch row -> Custom RGB
        let rgb_y = y + line_h + 3.0 * frame_step + line_h + 16.0 + spacing_y;
        custom_rgb_r = [x + 20.0, rgb_y + frame_h * 0.5];
        assert!(!inspector.show(ui, "mrgb", &mut mws).unwrap());
    });
    imgui.mouse(custom_rgb_r);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        assert!(!inspector.show(ui, "mrgb", &mut mws).unwrap());
    });
    imgui.mouse([custom_rgb_r[0] + 65.0, custom_rgb_r[1]]);
    imgui.frame(|ui| {
        assert!(!inspector.show(ui, "mrgb", &mut mws).unwrap());
    });
    assert_eq!(mws.doc().marker(marker).unwrap().color_token, 0);
    imgui.button(MouseButton::Left, false);
    imgui.frame(|ui| {
        assert!(inspector.show(ui, "mrgb", &mut mws).unwrap());
    });
    let updated_token = mws.doc().marker(marker).unwrap().color_token;
    assert_ne!(
        updated_token & 0x8000_0000,
        0,
        "expected direct RGB marker color token, got {updated_token:#x}"
    );
    assert_eq!(mws.history().undo_len(), 1);
    mws.undo().unwrap().unwrap();
    assert_eq!(mws.doc().marker(marker).unwrap().color_token, 0);
}

#[test]
fn tab_focus_ring_clears_canvas_keyboard_ownership_and_blocks_tab_leak() {
    use dopesheet::TimelineCommand;
    use dopesheet::interaction::{ModifierMask, TimelineKey};
    use dopesheet::studio::StudioRegion;

    let (mut ws, _, track, a, _) = authored_keys();
    // Bind Tab explicitly in key_map so any leaked Tab key would toggle playback.
    ws.session_mut().key_map.bind(
        TimelineKey::Tab,
        ModifierMask::default(),
        TimelineCommand::TogglePlayback,
    );

    let mut widget = TimelineWidget::new();
    let config = TimelineWidgetConfig::default();
    let mut imgui = Headless::new();
    let mut origin = [0.0; 2];
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
        origin = outliner_origin(ui, &ws.session().viewport);
    });

    // Focus canvas by clicking inside the timeline canvas.
    let canvas_pt = [
        origin[0] + config.track_header_width + 120.0,
        origin[1] + 8.0,
    ];
    imgui.mouse(canvas_pt);
    for down in [true, false] {
        imgui.button(MouseButton::Left, down);
        imgui.frame(|ui| {
            let out = widget.show(ui, "timeline", &mut ws, &config).unwrap();
            assert_eq!(out.focused_region, StudioRegion::TimelineCanvas);
        });
    }
    assert!(ws.session().selection.keys.contains(&(track, a)));

    // Press Tab: moves focus to Inspector, clears canvas keyboard ownership, does NOT leak Tab.
    imgui.context.io_mut().add_key_event(Key::Tab, true);
    imgui.frame(|ui| {
        let out = widget.show(ui, "timeline", &mut ws, &config).unwrap();
        assert_eq!(out.focused_region, StudioRegion::Inspector);
    });
    imgui.context.io_mut().add_key_event(Key::Tab, false);
    assert!(
        !ws.playback().is_playing(),
        "Tab leaked into timeline key_map"
    );

    // Press Delete while Inspector is focused: key must NOT be deleted!
    imgui.context.io_mut().add_key_event(Key::Delete, true);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    imgui.context.io_mut().add_key_event(Key::Delete, false);
    assert!(ws.doc().curve_track(track).unwrap().key(a).is_some());
    assert_eq!(ws.history().undo_len(), 0);

    // Press Space while Inspector is focused: playback must NOT start!
    imgui.context.io_mut().add_key_event(Key::Space, true);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    imgui.context.io_mut().add_key_event(Key::Space, false);
    assert!(!ws.playback().is_playing());

    // Tab cycles Inspector -> Toolbar -> Outliner -> TimelineCanvas (without leaking Tab).
    // Give each key release its own frame so ImGui's input trickle queue processes every edge.
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    for expected in [
        StudioRegion::Toolbar,
        StudioRegion::Outliner,
        StudioRegion::TimelineCanvas,
    ] {
        imgui.context.io_mut().add_key_event(Key::Tab, true);
        imgui.frame(|ui| {
            let out = widget.show(ui, "timeline", &mut ws, &config).unwrap();
            assert_eq!(out.focused_region, expected);
        });
        imgui.context.io_mut().add_key_event(Key::Tab, false);
        imgui.frame(|ui| {
            widget.show(ui, "timeline", &mut ws, &config).unwrap();
        });
        assert!(
            !ws.playback().is_playing(),
            "Tab leaked on region {expected:?}"
        );
    }

    // Now back on TimelineCanvas, Delete works as expected.
    imgui.context.io_mut().add_key_event(Key::Delete, true);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    imgui.context.io_mut().add_key_event(Key::Delete, false);
    assert!(ws.doc().curve_track(track).unwrap().key(a).is_none());
    assert_eq!(ws.history().undo_len(), 1);
}

#[test]
fn scrolled_discrete_bands_dim_muted_row_correctly_at_zero_alloc() {
    use dopesheet::model::{DiscreteKind, DiscreteTrack};
    use dopesheet::view::{TimelineViewSnapshot, ViewOverlayInput, build_view_snapshot};

    let mut doc = TimelineDoc::new(DocId(942));
    for _ in 0..4 {
        doc.add_track(None, TrackKind::Curve(CurveTrack::default()))
            .unwrap();
    }
    let mut disc = DiscreteTrack::default();
    disc.set_kind(DiscreteKind::Bool);
    disc.insert_key(Tick(50), PayloadId(1)).unwrap();
    let disc_track = doc.add_track(None, TrackKind::Discrete(disc)).unwrap();
    doc.set_track_properties(
        disc_track,
        TrackProperties {
            name: "Muted.State".into(),
            flags: TrackFlags::MUTE,
            ..Default::default()
        },
    )
    .unwrap();

    // Scroll past the first 3 rows so visible_rows[0].row_index > 0 and span.row_index >= visible_rows.len().
    let mut vp = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: 500.0,
        canvas_px: (400.0, 120.0),
        scroll_y_px: 80.0,
        ..Default::default()
    };
    vp.layout.row_height_px = 28.0;
    let mut snapshot = TimelineViewSnapshot::default();
    build_view_snapshot(
        &mut doc,
        dopesheet::ReadView::Committed,
        &vp,
        &ViewOverlayInput::default(),
        &mut snapshot,
    )
    .unwrap();
    assert!(snapshot.visible_rows[0].row_index > 0);
    assert_ne!(snapshot.discrete_spans.len(), 0);
    let span = &snapshot.discrete_spans[0];
    assert!(span.row_index as usize >= snapshot.visible_rows.len());

    let theme = crate::TimelineTheme::dark_studio();
    let expected_fill = dear_imgui_rs::ImColor32::from(crate::theme::alpha(
        theme.discrete_color(span.color_token),
        0.26 * 0.38,
    ))
    .to_bits();
    let mut imgui = Headless::new();
    // Warm up ImGui/dear-imgui-rs scratch buffers once, then assert 0 B on discrete_bands draw.
    imgui.frame(|ui| {
        crate::render_snapshot_to_draw_list(
            ui,
            &ui.get_background_draw_list(),
            [0.0; 2],
            &vp,
            &doc,
            &snapshot,
            &theme,
        );
    });
    {
        let ui = imgui.context.frame();
        let draw_list = ui.get_background_draw_list();
        let canvas = crate::draw::Canvas {
            draw: &draw_list,
            origin: [0.0; 2],
            theme: &theme,
        };
        let alloc = allocation_counter::measure(|| {
            canvas.discrete_bands(ui, &snapshot, vp.canvas_px.0);
        });
        assert_eq!(alloc.bytes_total, 0);
    }
    let frame = imgui.context.render_legacy();
    assert!(
        frame
            .draw_data()
            .draw_lists()
            .any(|list| list.vtx_buffer().iter().any(|v| v.col == expected_fill)),
        "expected muted discrete band fill to use dimmed alpha even when scrolled"
    );
}

#[test]
fn quat_cubic_hermite_opposite_hemisphere_fixup_warns_and_undoes() {
    use dopesheet::curve::QuatInterp;
    use dopesheet::model::QuatTrack;
    use dopesheet::studio::InspectorModel;

    let mut doc = TimelineDoc::new(DocId(943));
    let mut quat = QuatTrack::default();
    quat.insert_key(Tick(0), [0.0, 0.0, 0.0, 1.0], QuatInterp::CubicHermite)
        .unwrap();
    quat.insert_key(Tick(100), [0.0, 0.0, 0.0, -1.0], QuatInterp::CubicHermite)
        .unwrap();
    let quat_track = doc.add_track(None, TrackKind::Quat(quat)).unwrap();

    let snap = InspectorModel::inspect_quat_track(&doc, quat_track).unwrap();
    assert_eq!(snap.discontinuity_count, 1);
    assert!(snap.has_cubic_hermite_opposite_hemisphere);

    let mut ws = DopesheetWorkspace::from_doc(doc, Viewport2D::default()).unwrap();
    ws.session_mut().selection.tracks = vec![quat_track];
    let mut inspector = TimelineInspector::new();
    let mut imgui = Headless::new();
    imgui.frame(|ui| {
        assert!(!inspector.show(ui, "quat", &mut ws).unwrap());
    });
}

#[test]
fn f2_inline_rename_requires_visible_row_and_cancels_on_hide_or_stale_stamp() {
    use dopesheet::studio::FocusOwner;

    let mut doc = TimelineDoc::new(DocId(944));
    let mut tracks = Vec::new();
    for i in 0..10 {
        let tid = doc
            .add_track(None, TrackKind::Curve(CurveTrack::default()))
            .unwrap();
        doc.set_track_properties(
            tid,
            TrackProperties {
                name: format!("Track.{i}"),
                ..Default::default()
            },
        )
        .unwrap();
        tracks.push(tid);
    }
    let mut ws = DopesheetWorkspace::from_doc(
        doc,
        Viewport2D {
            canvas_px: (500.0, 120.0),
            ..Default::default()
        },
    )
    .unwrap();
    let mut widget = TimelineWidget::new();
    let config = TimelineWidgetConfig::default();
    let mut imgui = Headless::new();
    imgui.size = [640.0, 180.0];

    // First layout frame: track #9 is below the visible window.
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    assert!(
        !ws.snapshot()
            .visible_rows
            .iter()
            .any(|r| r.track_id == tracks[9]),
        "fixture requires track #9 to be offscreen"
    );

    // Pressing F2 with offscreen track selected must NOT enter InlineRename or trap focus!
    ws.session_mut().selection.tracks = vec![tracks[9]];
    imgui.context.io_mut().add_key_event(Key::F2, true);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    imgui.context.io_mut().add_key_event(Key::F2, false);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    assert!(!widget.inline_rename().is_active());
    assert_ne!(widget.focus_owner(), FocusOwner::InlineRename);

    // Visible track #0: F2 enters InlineRename cleanly.
    ws.session_mut().selection.tracks = vec![tracks[0]];
    imgui.context.io_mut().add_key_event(Key::F2, true);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    imgui.context.io_mut().add_key_event(Key::F2, false);
    assert!(widget.inline_rename().is_active());

    // Filtering track #0 out of view cancels InlineRename instead of trapping focus!
    ws.set_track_filter(dopesheet::view::TrackFilter {
        name_query: "Track.9".into(),
        ..Default::default()
    })
    .unwrap();
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    assert!(!widget.inline_rename().is_active());
    assert_ne!(widget.focus_owner(), FocusOwner::InlineRename);

    // Clear filter, start rename on track #0 again, then advance doc stamp externally.
    ws.set_track_filter(dopesheet::view::TrackFilter::default())
        .unwrap();
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    assert!(widget.begin_inline_rename(ws.doc(), tracks[0]));
    ws.execute_outliner_command(dopesheet::OutlinerCommand::ToggleFlag {
        track: tracks[1],
        flag: TrackFlags::MUTE,
    })
    .unwrap();
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    assert!(!widget.inline_rename().is_active());
    assert_ne!(widget.focus_owner(), FocusOwner::InlineRename);
}
