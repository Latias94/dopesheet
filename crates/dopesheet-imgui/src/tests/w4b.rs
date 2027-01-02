use super::*;

use crate::draw::Canvas;
use crate::{TimelineTheme, TimelineWidgetOutput, render_snapshot_to_draw_list};
use dear_imgui_rs::{ImColor32, StyleColor};
use dopesheet::interaction::{
    ActiveDragFeedback, AutoKeyMode, DragFeedbackKind, EditCapabilities, RetimePivotMode,
    TimeExtend, TimeExtendSide,
};
use dopesheet::model::ChannelGroup;
use dopesheet::studio::{FrameEditGate, InspectorModel, StudioRegion};
use dopesheet::time::ruler::RulerMode;
use dopesheet::view::{HoverTarget, TimelineViewSnapshot, ViewOverlayInput, build_view_snapshot};
use dopesheet::{CommitPolicy, SequenceWorkspace};

fn color_bits(color: Color) -> u32 {
    ImColor32::from(color).to_bits()
}

fn render_window_vertices(imgui: &mut Headless, draw: impl FnOnce(&Ui)) -> Vec<(u32, [f32; 2])> {
    let ui = imgui.context.frame();
    ui.window("Headless Studio")
        .position([0.0, 0.0], Condition::Always)
        .size(imgui.size, Condition::Always)
        .flags(WindowFlags::NO_DECORATION | WindowFlags::NO_SCROLLBAR)
        .build(|| draw(ui));
    let frame = imgui.context.render_legacy();
    frame
        .draw_data()
        .draw_lists()
        .flat_map(|list| list.vtx_buffer().iter().map(|v| (v.col, v.pos)))
        .collect()
}

/// S5 P1-1: Pass-2 `##inline-rename` `InputText` must render strictly AFTER opaque `track_headers`
/// fills on the window draw list so it is never occluded, and must commit edits on Enter.
#[test]
fn inline_rename_input_renders_after_opaque_track_headers_and_commits() {
    let (mut ws, _group, track, ..) = authored_keys();
    ws.doc_mut()
        .set_track_properties(
            track,
            TrackProperties {
                name: "Motion".into(),
                ..Default::default()
            },
        )
        .unwrap();

    let mut imgui = Headless::new();
    let config = TimelineWidgetConfig::default();
    let mut widget = TimelineWidget::new();

    // Warm up layout so header_rows are projected.
    imgui.frame(|ui| {
        widget.show(ui, "rename-zorder", &mut ws, &config).unwrap();
    });

    assert!(widget.begin_inline_rename(ws.doc(), track));
    let mut header_origin = [0.0; 2];
    let mut row_y = 0.0;
    let mut row_h = 0.0;
    let mut frame_bg_bits = 0_u32;

    let verts = render_window_vertices(&mut imgui, |ui| {
        let style_bg = ui.style().color(StyleColor::FrameBg);
        frame_bg_bits = ImColor32::from(Color::new(
            style_bg[0],
            style_bg[1],
            style_bg[2],
            style_bg[3],
        ))
        .to_bits();
        widget.show(ui, "rename-zorder", &mut ws, &config).unwrap();
        let vp = &ws.session().viewport;
        header_origin = outliner_origin(ui, vp);
        let row = ws
            .header_rows()
            .iter()
            .find(|r| r.track_id == track)
            .expect("target row projected");
        row_y = header_origin[1] + row.row_y_px;
        row_h = row.height_px;
    });

    assert!(widget.inline_rename().is_active());
    let header_x0 = header_origin[0];
    let header_x1 = header_origin[0] + ws.session().viewport.layout.header_width_px;
    let canvas_bits = color_bits(config.theme.canvas);

    // Find the last opaque header background vertex drawn inside the header rect.
    let last_header_bg_idx = verts
        .iter()
        .rposition(|&(col, [x, y])| {
            col == canvas_bits
                && x >= header_x0 - 1.0
                && x <= header_x1 + 1.0
                && y >= header_origin[1]
        })
        .expect("track_headers opaque background vertices present");

    // Find the InputText frame background vertices drawn inside the renamed row.
    let first_input_bg_idx = verts
        .iter()
        .position(|&(col, [x, y])| {
            col == frame_bg_bits
                && x >= header_x0 + 8.0
                && x <= header_x1
                && y >= row_y - 2.0
                && y <= row_y + row_h + 2.0
        })
        .expect("inline rename InputText FrameBg vertices present in target row");

    assert!(
        first_input_bg_idx > last_header_bg_idx,
        "##inline-rename InputText ({first_input_bg_idx}) must be drawn strictly AFTER opaque track_headers ({last_header_bg_idx})"
    );

    // Frame 3: ImGui resolves SetKeyboardFocusHere and activates InputText.
    imgui.frame(|ui| {
        widget.show(ui, "rename-zorder", &mut ws, &config).unwrap();
    });
    // Frame 4: InputText is now active and receives typed characters.
    imgui.context.io_mut().add_input_character('X');
    imgui.frame(|ui| {
        widget.show(ui, "rename-zorder", &mut ws, &config).unwrap();
    });
    // Frame 5: Enter commits the rename through Pass 2.
    imgui.context.io_mut().add_key_event(Key::Enter, true);
    let mut committed = None;
    imgui.frame(|ui| {
        let out = widget.show(ui, "rename-zorder", &mut ws, &config).unwrap();
        committed = out.committed;
    });
    imgui.context.io_mut().add_key_event(Key::Enter, false);
    assert!(
        !widget.inline_rename().is_active(),
        "still active! buffer={:?} track_name={:?} committed={:?}",
        widget.inline_rename().buffer(),
        ws.doc().track(track).unwrap().properties().name,
        committed
    );
    assert!(committed.is_some());
    assert_eq!(ws.doc().track(track).unwrap().properties().name, "X");
}

/// S5 P1-2: `FrameEditGate` prevents double-apply within a single frame under
/// `CommitPolicy::External` across both compound and non-compound Inspector controls.
#[test]
fn inspector_frame_edit_gate_prevents_double_apply_under_external_policy() {
    let mut doc = TimelineDoc::new(DocId(961));
    let mut tracks = Vec::new();
    for v in [0.25_f64, 0.5, 0.75, 1.0] {
        let mut c = CurveTrack::default();
        c.insert_key(CurveKey::new(Tick(100), v, KeyTangent::default()))
            .unwrap();
        tracks.push(doc.add_track(None, TrackKind::Curve(c)).unwrap());
    }
    doc.add_channel_group(ChannelGroup::ColorRgba([
        tracks[0], tracks[1], tracks[2], tracks[3],
    ]))
    .unwrap();
    let key0 = doc.curve_track(tracks[0]).unwrap().dense_to_key()[0];

    let mut host = MultiViewHost::from_doc(doc).unwrap();
    host.set_commit_policy(CommitPolicy::External);
    let pane = host.create_pane(Viewport2D::default()).unwrap();
    host.editor(pane)
        .unwrap()
        .session_mut()
        .selection
        .keys
        .push((tracks[0], key0));

    let snap = InspectorModel::inspect_compound(
        host.doc(),
        &host.pane(pane).unwrap().session().selection,
        Tick(100),
    )
    .expect("compound snapshot");

    // Create ONE FrameEditGate for the frame via FrameEditGate::from_host.
    let mut gate = FrameEditGate::from_host(&host);
    assert!(gate.can_submit());

    // First submission (compound edit) stages pending_transaction under CommitPolicy::External.
    let published_first = {
        let mut editor = host.editor(pane).unwrap();
        TimelineInspector::commit_compound_edit_with_gate(
            &mut editor,
            &mut gate,
            &snap,
            &[0.8, 0.5, 0.75, 1.0],
            0b0001,
            "Edit color channels",
        )
        .unwrap()
    };
    assert!(
        !published_first,
        "External policy stages pending instead of immediate publish"
    );
    assert!(host.pending_transaction().is_some());
    assert!(
        !gate.can_submit(),
        "gate must close immediately once pending_transaction is staged"
    );
    let first_pending_preview = host.pending_transaction().unwrap().preview_stamp();

    // Second submission in the SAME frame via the same gate must cleanly no-op (never error or
    // double-apply).
    let published_second = {
        let mut editor = host.editor(pane).unwrap();
        TimelineInspector::commit_compound_edit_with_gate(
            &mut editor,
            &mut gate,
            &snap,
            &[0.1, 0.5, 0.75, 1.0],
            0b0001,
            "Second compound edit",
        )
        .unwrap()
    };
    assert!(!published_second);
    assert_eq!(
        host.pending_transaction().unwrap().preview_stamp(),
        first_pending_preview
    );

    // Non-compound Inspector UI rendered while pending is active must stay disabled and submit nothing.
    let mut imgui = Headless::new();
    let mut inspector = TimelineInspector::new();
    imgui.frame(|ui| {
        assert!(
            !inspector
                .show_pane_with_gate(ui, "ext-gate", &mut host, pane, &mut gate)
                .unwrap()
        );
    });
    assert_eq!(
        host.pending_transaction().unwrap().preview_stamp(),
        first_pending_preview
    );

    // Accepting the single pending transaction commits the exact first edit.
    host.accept_pending().unwrap().unwrap();
    assert!(
        (host.doc().curve_track(tracks[0]).unwrap().values()[0] - 0.8).abs() < 1e-9,
        "only the first gated edit must land"
    );
}

/// S5 P1-3: Moving selection to a different tick within the same `ChannelGroup` cleanly cancels
/// the active compound session instead of mutating the old tick's key.
#[test]
fn compound_section_cancels_active_session_when_selection_moves_to_different_tick() {
    let mut doc = TimelineDoc::new(DocId(962));
    let mut tracks = Vec::new();
    for v0 in [0.2_f64, 0.4, 0.6, 1.0] {
        let mut c = CurveTrack::default();
        c.insert_key(CurveKey::new(Tick(100), v0, KeyTangent::default()))
            .unwrap();
        c.insert_key(CurveKey::new(Tick(300), v0 + 0.1, KeyTangent::default()))
            .unwrap();
        tracks.push(doc.add_track(None, TrackKind::Curve(c)).unwrap());
    }
    doc.add_channel_group(ChannelGroup::ColorRgba([
        tracks[0], tracks[1], tracks[2], tracks[3],
    ]))
    .unwrap();
    let key_100 = doc.curve_track(tracks[0]).unwrap().dense_to_key()[0];
    let key_300 = doc.curve_track(tracks[0]).unwrap().dense_to_key()[1];

    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let pane = host.create_pane(Viewport2D::default()).unwrap();
    host.editor(pane).unwrap().session_mut().selection.keys = vec![(tracks[0], key_100)];

    // Begin an active compound edit locked at Tick(100).
    let snap_100 = InspectorModel::inspect_compound(
        host.doc(),
        &host.pane(pane).unwrap().session().selection,
        Tick(100),
    )
    .unwrap();
    assert_eq!(snap_100.tick, Tick(100));
    {
        let mut ed = host.editor(pane).unwrap();
        ed.begin_compound_edit(&snap_100).unwrap();
        ed.update_compound_edit(&[0.9, 0.4, 0.6, 1.0], 0b0001)
            .unwrap();
    }
    assert_eq!(host.active_compound_edit().unwrap().1.tick(), Tick(100));

    // Move selection to Tick(300) within the SAME ChannelGroup.
    host.editor(pane).unwrap().session_mut().selection.keys = vec![(tracks[0], key_300)];

    let mut imgui = Headless::new();
    let mut inspector = TimelineInspector::new();
    imgui.frame(|ui| {
        assert!(
            !inspector
                .show_pane(ui, "comp-tick", &mut host, pane)
                .unwrap()
        );
    });

    assert!(
        host.active_compound_edit().is_none(),
        "old Tick(100) compound session must be cancelled when selection moves to Tick(300)"
    );
    assert!(host.doc().active_preview_stamp().is_none());
    assert_eq!(host.history().undo_len(), 0);
    // Original Tick(100) key remains completely untouched.
    assert!((host.doc().curve_track(tracks[0]).unwrap().values()[0] - 0.2).abs() < 1e-12);
}

/// S5 P1-4: Double-clicking a bound `SubSequence` clip drills in under
/// `show_sequence_with_painter_into`, and switching sub-sequences clears transient widget state.
#[test]
fn double_click_bound_subsequence_clip_drills_in_and_clears_transient_state() {
    let sub_payload = PayloadId(777);
    let mut root_doc = TimelineDoc::new(DocId(10));
    let clip_track = root_doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let _clip = root_doc
        .add_clip(
            clip_track,
            Clip::new(
                TickRange::try_new(Tick(50), Tick(250)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                sub_payload,
            )
            .unwrap(),
        )
        .unwrap();
    let mut child_doc = TimelineDoc::new(DocId(20));
    let child_curve = child_doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    child_doc
        .set_track_properties(
            child_curve,
            TrackProperties {
                name: "ChildAnim".into(),
                ..Default::default()
            },
        )
        .unwrap();

    let vp = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: 500.0,
        canvas_px: (800.0, 320.0),
        ..Default::default()
    };
    let mut seq = SequenceWorkspace::with_name(root_doc, "Root", vp).unwrap();
    let mut child_host = MultiViewHost::from_doc(child_doc).unwrap();
    child_host.create_pane(vp).unwrap();
    seq.register_doc(child_host, "Child").unwrap();
    seq.register_subsequence_binding(sub_payload, DocId(20));

    let mut imgui = Headless::new();
    let config = TimelineWidgetConfig::default();
    let mut widget = TimelineWidget::new();
    let mut out = TimelineWidgetOutput::default();
    let mut clip_screen_pt = [0.0; 2];

    imgui.frame(|ui| {
        widget
            .show_sequence_with_painter_into(ui, "seq-dbl", &mut seq, &config, None, &mut out)
            .unwrap();
        let pane = seq.active_primary_pane().unwrap();
        let pane_view = seq.active_host().pane(pane).unwrap();
        let vp_now = &pane_view.session().viewport;
        let [ox, oy] = outliner_origin(ui, vp_now);
        let vis_clip = pane_view.snapshot().clips[0];
        clip_screen_pt = [
            ox + vp_now.layout.header_width_px + vis_clip.x0.midpoint(vis_clip.x1),
            oy + vis_clip.row_y + vis_clip.height * 0.5,
        ];
    });

    // Activate transient inline rename on root before double-clicking the bound SubSequence clip.
    assert!(widget.begin_inline_rename(seq.active_host().doc(), clip_track));
    assert!(widget.inline_rename().is_active());

    // Simulate a double-click on the clip body: press -> release -> press (within dblclick window).
    imgui.mouse(clip_screen_pt);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        widget
            .show_sequence_with_painter_into(ui, "seq-dbl", &mut seq, &config, None, &mut out)
            .unwrap();
    });
    imgui.button(MouseButton::Left, false);
    imgui.frame(|ui| {
        widget
            .show_sequence_with_painter_into(ui, "seq-dbl", &mut seq, &config, None, &mut out)
            .unwrap();
    });
    // Re-arm inline rename right before second click to prove drill-in clears it.
    assert!(widget.begin_inline_rename(seq.active_host().doc(), clip_track));
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        widget
            .show_sequence_with_painter_into(ui, "seq-dbl", &mut seq, &config, None, &mut out)
            .unwrap();
    });
    imgui.button(MouseButton::Left, false);

    assert_eq!(
        seq.depth(),
        1,
        "double-clicking bound clip must drill into child"
    );
    assert_eq!(seq.active_doc_id(), DocId(20));
    assert!(
        !widget.inline_rename().is_active(),
        "transient inline rename must be cleared on drill-in switch"
    );

    // Arm inline rename on child, then pop back to root and verify transient state clears on pop.
    imgui.frame(|ui| {
        widget
            .show_sequence_with_painter_into(ui, "seq-dbl", &mut seq, &config, None, &mut out)
            .unwrap();
    });
    assert!(widget.begin_inline_rename(seq.active_host().doc(), child_curve));
    assert!(widget.inline_rename().is_active());
    seq.pop_subsequence().unwrap();
    imgui.frame(|ui| {
        widget
            .show_sequence_with_painter_into(ui, "seq-dbl", &mut seq, &config, None, &mut out)
            .unwrap();
    });
    assert_eq!(seq.active_doc_id(), DocId(10));
    assert!(
        !widget.inline_rename().is_active(),
        "transient inline rename must be cleared on sub-sequence pop-out"
    );
}

/// S5 P2-13a: `TimelineHistoryPanel` gates interactions with `pending_transaction().is_none()`
/// AND `EditCapabilities::HISTORY`.
#[test]
fn history_panel_gates_pending_transaction_and_history_capability() {
    let (ws_base, _, track, key_a, _) = authored_keys();
    let mut host = MultiViewHost::from_doc(ws_base.doc().clone()).unwrap();
    let pane = host.create_pane(Viewport2D::default()).unwrap();
    host.editor(pane)
        .unwrap()
        .apply_key_field_edit(track, key_a, KeyFieldEdit::Value(3.0), None)
        .unwrap()
        .unwrap();
    host.editor(pane)
        .unwrap()
        .apply_key_field_edit(track, key_a, KeyFieldEdit::Value(5.0), None)
        .unwrap()
        .unwrap();
    assert_eq!(host.history().undo_len(), 2);

    let mut imgui = Headless::new();
    let mut row0_pos = [0.0; 2];
    imgui.frame(|ui| {
        let [x0, y0] = ui.cursor_screen_pos();
        let line_h = ui.text_line_height_with_spacing();
        let sep_h = 1.0 + ui.style().item_spacing()[1];
        // "History" heading + separator + first row ("Start of history")
        row0_pos = [x0 + 40.0, y0 + line_h + sep_h + line_h * 0.5];
        assert!(
            !TimelineHistoryPanel
                .show_host(ui, "hist", &mut host)
                .unwrap()
        );
    });

    // 1. Strip EditCapabilities::HISTORY from pane -> click must NOT jump.
    host.set_edit_capabilities(pane, EditCapabilities::read_only())
        .unwrap();
    imgui.mouse(row0_pos);
    for down in [true, false] {
        imgui.button(MouseButton::Left, down);
        imgui.frame(|ui| {
            assert!(
                !TimelineHistoryPanel
                    .show_host(ui, "hist", &mut host)
                    .unwrap()
            );
            assert!(
                !TimelineHistoryPanel
                    .show_pane(ui, "hist-pane", &mut host, pane)
                    .unwrap()
            );
        });
    }
    assert_eq!(host.history().undo_len(), 2);

    // 2. Restore HISTORY capability, stage a pending transaction under External -> click must NOT jump.
    host.set_edit_capabilities(pane, EditCapabilities::full())
        .unwrap();
    host.set_commit_policy(CommitPolicy::External);
    assert!(
        host.editor(pane)
            .unwrap()
            .apply_key_field_edit(track, key_a, KeyFieldEdit::Value(9.0), None)
            .unwrap()
            .is_none()
    );
    assert!(host.pending_transaction().is_some());
    imgui.mouse(row0_pos);
    for down in [true, false] {
        imgui.button(MouseButton::Left, down);
        imgui.frame(|ui| {
            assert!(
                !TimelineHistoryPanel
                    .show_host(ui, "hist", &mut host)
                    .unwrap()
            );
        });
    }
    assert_eq!(host.history().undo_len(), 2);

    // 3. Reject pending -> now clicking row 0 jumps cleanly back to start of history!
    host.reject_pending().unwrap();
    host.set_commit_policy(CommitPolicy::Immediate);
    imgui.mouse(row0_pos);
    let mut jumped = false;
    for down in [true, false] {
        imgui.button(MouseButton::Left, down);
        imgui.frame(|ui| {
            jumped |= TimelineHistoryPanel
                .show_host(ui, "hist", &mut host)
                .unwrap();
        });
    }
    assert!(jumped, "unlocked host with HISTORY cap must jump on click");
    assert_eq!(host.history().undo_len(), 0);
}

/// S5 P2-13b: Outliner flag-paint drag validates `DocumentStamp` and cancels cleanly on stale head.
#[test]
fn outliner_flag_paint_cancels_when_document_stamp_changes_mid_drag() {
    let (mut ws, _group, track, key_a, _) = authored_keys();
    let mut imgui = Headless::new();
    let config = TimelineWidgetConfig::default();
    let mut widget = TimelineWidget::new();
    let mut mute_btn = [0.0; 2];

    imgui.frame(|ui| {
        widget.show(ui, "flag-stamp", &mut ws, &config).unwrap();
        let vp = &ws.session().viewport;
        let [ox, oy] = outliner_origin(ui, vp);
        let row = ws
            .header_rows()
            .iter()
            .find(|r| r.track_id == track)
            .unwrap();
        // Mute button sits at `header_width - 76.0 .. +22.0`.
        mute_btn = [
            ox + vp.layout.header_width_px - 76.0 + 10.0,
            oy + row.row_y_px + row.height_px * 0.5,
        ];
    });

    // Begin Mute flag-paint drag by pressing left mouse button on the Mute badge.
    imgui.mouse(mute_btn);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        widget.show(ui, "flag-stamp", &mut ws, &config).unwrap();
    });
    assert!(
        !ws.doc()
            .track(track)
            .unwrap()
            .properties()
            .flags
            .contains(TrackFlags::MUTE)
    );

    // Mutate document externally while mouse is still held down (advances DocumentStamp).
    apply_key_field_edit(&mut ws, track, key_a, KeyFieldEdit::Value(42.0)).unwrap();

    // Release mouse button -> stale flag-paint drag must cancel without toggling Mute!
    imgui.button(MouseButton::Left, false);
    imgui.frame(|ui| {
        widget.show(ui, "flag-stamp", &mut ws, &config).unwrap();
    });
    assert!(
        !ws.doc()
            .track(track)
            .unwrap()
            .properties()
            .flags
            .contains(TrackFlags::MUTE),
        "stale flag-paint drag must not commit after DocumentStamp changed"
    );
    assert_eq!(ws.history().undo_len(), 1);
}

/// S5 P2-13c: `Ctrl+Tab` and `Alt+Tab` must NOT misfire `StudioFocusRing` or leak `Tab` shortcuts.
#[test]
fn ctrl_tab_and_alt_tab_do_not_misfire_focus_ring() {
    let (mut ws, ..) = authored_keys();
    let mut imgui = Headless::new();
    let config = TimelineWidgetConfig::default();
    let mut widget = TimelineWidget::new();
    let mut canvas_pt = [0.0; 2];

    imgui.frame(|ui| {
        widget.show(ui, "tab-guard", &mut ws, &config).unwrap();
        let vp = &ws.session().viewport;
        let [ox, oy] = outliner_origin(ui, vp);
        canvas_pt = [
            ox + vp.layout.header_width_px + 80.0,
            oy + vp.effective_ruler_height_px() + 40.0,
        ];
    });

    // Click inside canvas to focus TimelineCanvas.
    imgui.mouse(canvas_pt);
    for down in [true, false] {
        imgui.button(MouseButton::Left, down);
        imgui.frame(|ui| {
            widget.show(ui, "tab-guard", &mut ws, &config).unwrap();
        });
    }
    assert_eq!(widget.focus_ring().active, StudioRegion::TimelineCanvas);

    // Press Ctrl+Tab -> focus ring must remain on TimelineCanvas.
    imgui.context.io_mut().add_key_event(Key::ModCtrl, true);
    imgui.context.io_mut().add_key_event(Key::Tab, true);
    imgui.frame(|ui| {
        let out = widget.show(ui, "tab-guard", &mut ws, &config).unwrap();
        assert_eq!(out.focused_region, StudioRegion::TimelineCanvas);
    });
    imgui.context.io_mut().add_key_event(Key::Tab, false);
    imgui.context.io_mut().add_key_event(Key::ModCtrl, false);
    imgui.frame(|ui| {
        widget.show(ui, "tab-guard", &mut ws, &config).unwrap();
    });

    // Press Alt+Tab -> focus ring must remain on TimelineCanvas.
    imgui.context.io_mut().add_key_event(Key::ModAlt, true);
    imgui.context.io_mut().add_key_event(Key::Tab, true);
    imgui.frame(|ui| {
        let out = widget.show(ui, "tab-guard", &mut ws, &config).unwrap();
        assert_eq!(out.focused_region, StudioRegion::TimelineCanvas);
    });
    imgui.context.io_mut().add_key_event(Key::Tab, false);
    imgui.context.io_mut().add_key_event(Key::ModAlt, false);
    imgui.frame(|ui| {
        widget.show(ui, "tab-guard", &mut ws, &config).unwrap();
    });

    // Plain Tab DOES advance StudioFocusRing.
    imgui.context.io_mut().add_key_event(Key::Tab, true);
    imgui.frame(|ui| {
        let out = widget.show(ui, "tab-guard", &mut ws, &config).unwrap();
        assert_ne!(out.focused_region, StudioRegion::TimelineCanvas);
    });
}

/// v0.8.0 Rendering & UI smoke test: sticky pinned top rows + clip divider, dual ruler strip,
/// `WorkRange` handles & hover highlight, Auto-Key / Retime Pivot modes, `WorkRange` & `TimeExtend`
/// drag feedback HUDs (all at 0 B heap alloc on render/HUD hot paths), plus `TogglePinRow` and
/// `TimeExtend` context menu actions.
#[test]
fn v08_sticky_rows_dual_ruler_work_range_hud_and_context_actions() {
    let mut doc = TimelineDoc::new(DocId(963));
    let mut tracks = Vec::new();
    for idx in 0..8_u32 {
        let mut c = CurveTrack::default();
        c.insert_key(CurveKey::new(
            Tick(100),
            f64::from(idx),
            KeyTangent::default(),
        ))
        .unwrap();
        c.insert_key(CurveKey::new(
            Tick(300),
            f64::from(idx) + 1.0,
            KeyTangent::default(),
        ))
        .unwrap();
        let tid = doc.add_track(None, TrackKind::Curve(c)).unwrap();
        doc.set_track_properties(
            tid,
            TrackProperties {
                name: format!("Track {idx}"),
                ..Default::default()
            },
        )
        .unwrap();
        tracks.push(tid);
    }
    let vp = Viewport2D {
        time_min: TickReal::ZERO,
        time_spanned: 500.0,
        canvas_px: (800.0, 220.0),
        ruler_mode: RulerMode::Seconds,
        secondary_ruler_mode: Some(RulerMode::Frames),
        ..Default::default()
    };
    let mut ws = DopesheetWorkspace::from_doc(doc, vp).unwrap();
    ws.set_work_range(Some(TickRange::try_new(Tick(50), Tick(350)).unwrap()));
    ws.set_auto_key_mode(AutoKeyMode::InsertOrReplace);
    ws.set_retime_pivot_mode(RetimePivotMode::Playhead);
    assert!(ws.toggle_pin_row(tracks[0]));
    ws.scroll_tracks(48.0).unwrap();

    let mut imgui = Headless::new();
    let config = TimelineWidgetConfig::default();
    let mut widget = TimelineWidget::new();
    let mut out = TimelineWidgetOutput::default();

    // Full widget smoke render with sticky pinned row, dual ruler, work range, Auto-Key & Retime Pivot.
    imgui.frame(|ui| {
        widget
            .show_into(ui, "v08-smoke", &mut ws, &config, &mut out)
            .unwrap();
    });

    assert!(ws.snapshot().pinned_rows_height_px > 0.0);
    assert_ne!(ws.snapshot().secondary_ruler_ticks.len(), 0);
    assert!(ws.snapshot().work_range_x_px.is_some());
    assert_eq!(ws.auto_key_mode(), AutoKeyMode::InsertOrReplace);
    assert_eq!(ws.retime_pivot_mode(), RetimePivotMode::Playhead);
    assert!(ws.is_row_pinned(tracks[0]));

    // Verify WorkRangeBody & WorkRangeEdge hover highlights render hover_accent vertices,
    // and verify 0 B heap allocation for render_snapshot_to_draw_list + WorkRange/TimeExtend HUD.
    let theme = TimelineTheme::default();
    let vp_now = ws.session().viewport;
    let primary_ruler = vp_now.layout.ruler_height_px;
    let effective_ruler = vp_now.effective_ruler_height_px();
    assert!(effective_ruler > primary_ruler);

    let mut snapshot = TimelineViewSnapshot::default();
    for hover in [
        Some(HoverTarget::WorkRangeBody),
        Some(HoverTarget::WorkRangeEdge { is_end: true }),
    ] {
        let overlay = ViewOverlayInput {
            work_range: ws.work_range(),
            pinned_rows: &[tracks[0]],
            hovered: hover,
            ..Default::default()
        };
        build_view_snapshot(
            ws.doc_mut(),
            dopesheet::ReadView::Committed,
            &vp_now,
            &overlay,
            &mut snapshot,
        )
        .unwrap();

        let verts = {
            {
                let ui = imgui.context.frame();
                let draw = ui.get_background_draw_list();
                // Warm ImGui draw list buffers, then measure 0 B on the render & HUD hot paths.
                render_snapshot_to_draw_list(
                    ui,
                    &draw,
                    [0.0; 2],
                    &vp_now,
                    ws.doc(),
                    &snapshot,
                    &theme,
                );
                let canvas = Canvas {
                    draw: &draw,
                    origin: [0.0; 2],
                    theme: &theme,
                };
                let wr_fb = ActiveDragFeedback {
                    anchor_px: [200.0, 40.0],
                    kind: DragFeedbackKind::WorkRange {
                        start: Tick(50),
                        end: Tick(350),
                    },
                };
                let te_fb = ActiveDragFeedback {
                    anchor_px: [240.0, 90.0],
                    kind: DragFeedbackKind::TimeExtend {
                        pivot: Tick(100),
                        side: TimeExtendSide::Right,
                        delta: Tick(20),
                    },
                };
                let alloc = allocation_counter::measure(|| {
                    canvas.drag_feedback_hud(ui, &vp_now, ws.doc(), wr_fb);
                    canvas.drag_feedback_hud(ui, &vp_now, ws.doc(), te_fb);
                });
                assert_eq!(
                    alloc.bytes_total, 0,
                    "WorkRange and TimeExtend drag HUDs must allocate 0 B"
                );
            }
            let frame = imgui.context.render_legacy();
            frame
                .draw_data()
                .draw_lists()
                .flat_map(|list| list.vtx_buffer().iter().map(|v| (v.col, v.pos)))
                .collect::<Vec<_>>()
        };

        let hover_bits = color_bits(theme.hover_accent);
        assert!(
            verts
                .iter()
                .any(|&(col, [_x, y])| col == hover_bits && y <= primary_ruler + 1.0),
            "expected WorkRange hover highlight vertices in ruler ribbon for {hover:?}"
        );
        // Secondary ruler strip vertices must appear between primary_ruler and effective_ruler.
        assert!(
            verts
                .iter()
                .any(|&(_, [_x, y])| y > primary_ruler + 1.0 && y < effective_ruler - 0.5),
            "expected secondary ruler tick/label vertices in secondary strip"
        );
        // Sticky divider line at effective_ruler + pinned_rows_height_px.
        let divider_y = effective_ruler + snapshot.pinned_rows_height_px;
        let border_bits = color_bits(theme.border);
        assert!(
            verts
                .iter()
                .any(|&(col, [_x, y])| col == border_bits && (y - divider_y).abs() <= 1.5),
            "expected sticky pinned-row divider at y={divider_y}"
        );
    }

    // ContextMenuAction::TogglePinRow & ContextMenuAction::TimeExtend dispatch cleanly.
    let mut menu = ContextMenuState::default();
    ws.rebuild_snapshot().unwrap();
    let row1 = ws
        .snapshot()
        .visible_rows
        .iter()
        .find(|r| r.track_id == tracks[1])
        .copied()
        .unwrap();
    assert!(
        menu.open(
            ws.doc(),
            ws.session(),
            (40.0, row1.row_y_px + row1.height_px * 0.5)
        )
        .unwrap()
    );
    assert!(!ws.is_row_pinned(tracks[1]));
    assert!(
        menu.dispatch(&mut ws, ContextMenuAction::TogglePinRow)
            .unwrap()
    );
    assert!(ws.is_row_pinned(tracks[1]));

    assert!(
        menu.dispatch(
            &mut ws,
            ContextMenuAction::TimeExtend(TimeExtend::new(
                Tick(150),
                TimeExtendSide::Right,
                Tick(40),
            ))
        )
        .unwrap()
    );
    assert_eq!(
        ws.doc().curve_track(tracks[0]).unwrap().times(),
        &[Tick(100), Tick(340)]
    );
}
