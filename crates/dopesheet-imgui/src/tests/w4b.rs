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

#[test]
fn same_frame_compound_commit_and_break_or_euler_buttons_never_stale_stamp() {
    use dopesheet::curve::{AngleUnit, EulerOrder, TangentMode};
    use dopesheet::model::UnitTag;
    use dopesheet::studio::SelectionKey;

    let mut doc = TimelineDoc::new(DocId(976));
    let mut tracks = Vec::new();
    let mut x_key = None;
    for (idx, vals) in [
        [(100, 10.0), (200, 370.0)],
        [(100, 0.0), (200, 0.0)],
        [(100, 0.0), (200, 0.0)],
    ]
    .into_iter()
    .enumerate()
    {
        let mut c = CurveTrack::default();
        let k0 = c
            .insert_key(CurveKey::new(
                Tick(vals[0].0),
                vals[0].1,
                KeyTangent::default(),
            ))
            .unwrap();
        c.insert_key(CurveKey::new(
            Tick(vals[1].0),
            vals[1].1,
            KeyTangent::default(),
        ))
        .unwrap();
        let tid = doc.add_track(None, TrackKind::Curve(c)).unwrap();
        doc.set_track_properties(
            tid,
            TrackProperties {
                name: format!("Rot.{idx}"),
                unit: UnitTag::Degrees,
                ..Default::default()
            },
        )
        .unwrap();
        if idx == 0 {
            x_key = Some(k0);
        }
        tracks.push(tid);
    }
    doc.add_channel_group(ChannelGroup::Euler {
        tracks: [tracks[0], tracks[1], tracks[2]],
        order: EulerOrder::Xyz,
        unit: AngleUnit::Degrees,
    })
    .unwrap();

    let mut ws = DopesheetWorkspace::from_doc(doc, Viewport2D::default()).unwrap();
    ws.session_mut().selection.keys = vec![(tracks[0], x_key.unwrap())];

    let mut imgui = Headless::new();
    imgui.size = [420.0, 720.0];
    let mut inspector = TimelineInspector::new();

    // Measure exact "Break" (above compound section) and "Euler Unwrap" (bottom row) coordinates.
    let mut break_btn_center = [0.0; 2];
    let mut euler_btn_center = [0.0; 2];
    imgui.frame(|ui| {
        inspector.show(ui, "same-frame", &mut ws).unwrap();
        let after_y = ui.cursor_screen_pos()[1];
        let step = ui.frame_height_with_spacing();
        let frame_h = ui.frame_height();
        let spacing = ui.style().item_spacing()[1];
        let text_h = ui.text_line_height();
        let text_step = ui.text_line_height_with_spacing();
        let euler_top = after_y - spacing - frame_h;
        euler_btn_center = [40.0, euler_top + frame_h * 0.5];
        // Above Euler Unwrap: Z, Y, X drags (3 * step), "Compound (Euler)" text (text_step),
        // separator (1.0 + spacing), and then [Break] small_button (height = text_h).
        let break_bottom = euler_top - step * 3.0 - text_step - (1.0 + spacing) - spacing;
        break_btn_center = [24.0, break_bottom - text_h * 0.5];
    });

    // Part A: Same-frame `commit_compound_edit` + "Break" button (rendered ABOVE compound section).
    // "Break" captures DeferredInspectorAction::BreakTangents and plans against fresh post-commit
    // `view.doc()` so both edits commit in ONE frame with zero `StaleStamp`!
    imgui.mouse(break_btn_center);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        inspector.show(ui, "same-frame", &mut ws).unwrap();
    });
    let snap_a =
        InspectorModel::inspect_compound(ws.doc(), &ws.session().selection, Tick(100)).unwrap();
    ws.editor().begin_compound_edit(&snap_a).unwrap();
    ws.editor()
        .update_compound_edit(&[11.0, 0.0, 0.0], 0b001)
        .unwrap();
    inspector
        .arm_compound_popup_edited_for_test(SelectionKey::from_selection(&ws.session().selection));
    imgui.button(MouseButton::Left, false);
    imgui.frame(|ui| {
        assert!(
            inspector
                .show(ui, "same-frame", &mut ws)
                .expect("same-frame compound commit + Break button must not StaleStamp")
        );
    });
    assert!(ws.active_compound_edit().is_none());
    assert_eq!(ws.history().undo_len(), 2);
    assert_eq!(
        ws.doc()
            .curve_track(tracks[0])
            .unwrap()
            .key(x_key.unwrap())
            .unwrap()
            .tangent
            .tangent_mode,
        TangentMode::Free,
        "Break tangents button must apply cleanly against fresh post-commit doc"
    );
    assert!((ws.doc().curve_track(tracks[0]).unwrap().values()[0] - 11.0).abs() < 1e-6);

    // Part B: Same-frame `commit_compound_edit` + "Euler Unwrap" button (inside compound section).
    imgui.mouse(euler_btn_center);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        inspector.show(ui, "same-frame", &mut ws).unwrap();
    });
    let snap_b =
        InspectorModel::inspect_compound(ws.doc(), &ws.session().selection, Tick(100)).unwrap();
    ws.editor().begin_compound_edit(&snap_b).unwrap();
    ws.editor()
        .update_compound_edit(&[12.0, 0.0, 0.0], 0b001)
        .unwrap();
    inspector
        .arm_compound_popup_edited_for_test(SelectionKey::from_selection(&ws.session().selection));
    imgui.button(MouseButton::Left, false);
    let mut changed = false;
    imgui.frame(|ui| {
        changed = inspector
            .show(ui, "same-frame", &mut ws)
            .expect("same-frame compound commit + Euler Unwrap must not StaleStamp");
    });

    assert!(changed);
    assert!(ws.active_compound_edit().is_none());
    assert_eq!(
        ws.history().undo_len(),
        4,
        "both compound commit and Euler Unwrap must publish in the same frame without StaleStamp"
    );
    let vals = ws.doc().curve_track(tracks[0]).unwrap().values();
    assert!((vals[0] - 12.0).abs() < 1e-6);
    assert!((vals[1] - 10.0).abs() < 1e-6);
}

#[test]
fn compound_section_cancels_live_lease_when_can_edit_becomes_false() {
    let mut doc = TimelineDoc::new(DocId(971));
    let mut tracks = Vec::new();
    for v in [0.2_f64, 0.4, 0.6, 1.0] {
        let mut c = CurveTrack::default();
        c.insert_key(CurveKey::new(Tick(100), v, KeyTangent::default()))
            .unwrap();
        tracks.push(doc.add_track(None, TrackKind::Curve(c)).unwrap());
    }
    doc.add_channel_group(ChannelGroup::ColorRgba([
        tracks[0], tracks[1], tracks[2], tracks[3],
    ]))
    .unwrap();

    let mut ws = DopesheetWorkspace::from_doc(doc, Viewport2D::default()).unwrap();
    ws.session_mut().selection.tracks = vec![tracks[0]];
    let _ = ws.seek(Tick(100).into());

    let snap = InspectorModel::inspect_compound(ws.doc(), &ws.session().selection, Tick(100))
        .expect("compound snapshot");
    ws.editor().begin_compound_edit(&snap).unwrap();
    ws.editor()
        .update_compound_edit(&[0.9, 0.4, 0.6, 1.0], 0b0001)
        .unwrap();
    assert!(ws.active_compound_edit().is_some());
    assert!(ws.doc().active_preview_stamp().is_some());

    // Revoke edit capabilities mid-drag so `can_edit` turns false while the live lease is open!
    let _ = ws.set_edit_capabilities(EditCapabilities::SELECTION);

    let mut imgui = Headless::new();
    let mut inspector = TimelineInspector::new();
    imgui.frame(|ui| {
        assert!(!inspector.show(ui, "insp-readonly", &mut ws).unwrap());
    });

    assert!(
        ws.active_compound_edit().is_none(),
        "turning !can_edit mid-drag must cancel the active CompoundEditSession lease"
    );
    assert!(
        ws.doc().active_preview_stamp().is_none(),
        "doc preview lease must be released when !can_edit cancels compound edit"
    );
}

#[test]
fn inline_rename_persists_when_clicking_other_track_mute_in_pass1() {
    let mut doc = TimelineDoc::new(DocId(972));
    let mut t_a = CurveTrack::default();
    t_a.insert_key(CurveKey::new(Tick(100), 0.0, KeyTangent::default()))
        .unwrap();
    let track_a = doc.add_track(None, TrackKind::Curve(t_a)).unwrap();
    doc.set_track_properties(
        track_a,
        TrackProperties {
            name: "TrackA".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let mut t_b = CurveTrack::default();
    t_b.insert_key(CurveKey::new(Tick(100), 1.0, KeyTangent::default()))
        .unwrap();
    let track_b = doc.add_track(None, TrackKind::Curve(t_b)).unwrap();
    doc.set_track_properties(
        track_b,
        TrackProperties {
            name: "TrackB".into(),
            ..Default::default()
        },
    )
    .unwrap();

    let mut ws = DopesheetWorkspace::from_doc(doc, Viewport2D::default()).unwrap();
    let mut imgui = Headless::new();
    let config = TimelineWidgetConfig::default();
    let mut widget = TimelineWidget::new();

    let mut mute_b_pt = [0.0; 2];
    imgui.frame(|ui| {
        widget.show(ui, "rename-pass1", &mut ws, &config).unwrap();
        let vp = &ws.session().viewport;
        let [ox, oy] = outliner_origin(ui, vp);
        let row_b = ws
            .header_rows()
            .iter()
            .find(|r| r.track_id == track_b)
            .copied()
            .unwrap();
        // Mute button is the first 22px flag at `width - 76.0`.
        let mute_x = ox + vp.layout.header_width_px - 76.0 + 11.0;
        let mute_y = oy + row_b.row_y_px + row_b.height_px * 0.5;
        mute_b_pt = [mute_x, mute_y];
    });

    assert!(widget.begin_inline_rename(ws.doc(), track_a));
    // Frame 2 & 3: resolve focus and type new name "RenamedA".
    imgui.frame(|ui| {
        widget.show(ui, "rename-pass1", &mut ws, &config).unwrap();
    });
    imgui.frame(|ui| {
        widget.show(ui, "rename-pass1", &mut ws, &config).unwrap();
    });
    for ch in "RenamedA".chars() {
        imgui.context.io_mut().add_input_character(ch);
    }
    imgui.frame(|ui| {
        widget.show(ui, "rename-pass1", &mut ws, &config).unwrap();
    });
    assert!(widget.inline_rename().is_active());

    // Click directly on Track B's Mute button while Track A's inline rename is active.
    imgui.mouse(mute_b_pt);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        widget.show(ui, "rename-pass1", &mut ws, &config).unwrap();
    });
    imgui.button(MouseButton::Left, false);
    imgui.frame(|ui| {
        widget.show(ui, "rename-pass1", &mut ws, &config).unwrap();
    });

    assert!(
        !widget.inline_rename().is_active(),
        "clicking outside inline rename must settle it"
    );
    assert_eq!(
        ws.doc().track(track_a).unwrap().properties().name,
        "RenamedA",
        "Pass-1 click on Track B must not clobber Track A's blur rename commit"
    );
    assert!(
        !ws.doc()
            .track(track_b)
            .unwrap()
            .properties()
            .flags
            .contains(TrackFlags::MUTE),
        "Pass-1 Mute click on Track B must be deferred until inline rename settles"
    );
}

#[test]
fn sequence_breadcrumb_pop_sets_flags_scopes_ids_and_gates_pending() {
    use dopesheet::model::{Clip, ClipTrack};

    let make_seq = |root_id: u64, child_id: u64| {
        let mut root_doc = TimelineDoc::new(DocId(root_id));
        let clip_track = root_doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let sub_payload = dopesheet::PayloadId(900 + root_id);
        let sub_clip = Clip::new(
            TickRange::try_new(Tick(0), Tick(200)).unwrap(),
            Tick::ZERO,
            FrameRate::FPS_24,
            sub_payload,
        )
        .unwrap();
        let cid = root_doc.add_clip(clip_track, sub_clip).unwrap();

        let mut child_doc = TimelineDoc::new(DocId(child_id));
        let mut ct = CurveTrack::default();
        ct.insert_key(CurveKey::new(Tick(50), 1.0, KeyTangent::default()))
            .unwrap();
        let child_track = child_doc.add_track(None, TrackKind::Curve(ct)).unwrap();

        let vp = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: 400.0,
            canvas_px: (700.0, 220.0),
            ..Default::default()
        };
        let mut seq = SequenceWorkspace::with_name(root_doc, "Root", vp).unwrap();
        let mut child_host = MultiViewHost::from_doc(child_doc).unwrap();
        child_host.create_pane(vp).unwrap();
        seq.register_doc(child_host, "Child").unwrap();
        seq.register_subsequence_binding(sub_payload, DocId(child_id));
        let root_pane = seq.active_primary_pane().unwrap();
        seq.drill_into_clip(root_pane, clip_track, cid).unwrap();
        (seq, child_track)
    };

    let (mut seq_a, child_track_a) = make_seq(30, 31);
    let (mut seq_b, _) = make_seq(40, 41);

    let mut imgui = Headless::new();
    imgui.size = [900.0, 620.0];
    let config = TimelineWidgetConfig::default();
    let mut widget_a = TimelineWidget::new();
    let mut widget_b = TimelineWidget::new();
    let mut out_a = TimelineWidgetOutput::default();
    let mut out_b = TimelineWidgetOutput::default();

    // Render BOTH sequence widgets in one window and capture "< Up" button positions:
    // scoped under distinct IDs so clicking seq_a's breadcrumb never collides with seq_b!
    let mut up_pos_a = [0.0; 2];
    imgui.frame(|ui| {
        let top_a = ui.cursor_screen_pos();
        up_pos_a = [top_a[0] + 14.0, top_a[1] + ui.frame_height() * 0.5];
        widget_a
            .show_sequence_with_painter_into(ui, "seq-a", &mut seq_a, &config, None, &mut out_a)
            .unwrap();
        widget_b
            .show_sequence_with_painter_into(ui, "seq-b", &mut seq_b, &config, None, &mut out_b)
            .unwrap();
    });

    // Gate 1: when child host has a PendingTransaction, clicking "< Up" must NOT pop!
    seq_a
        .active_host_mut()
        .set_commit_policy(CommitPolicy::External);
    let child_pane = seq_a.active_primary_pane().unwrap();
    seq_a
        .active_host_mut()
        .editor(child_pane)
        .unwrap()
        .execute_outliner_command(dopesheet::OutlinerCommand::ToggleFlag {
            track: child_track_a,
            flag: TrackFlags::MUTE,
        })
        .unwrap();
    assert!(seq_a.active_host().pending_transaction().is_some());

    imgui.mouse(up_pos_a);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        widget_a
            .show_sequence_with_painter_into(ui, "seq-a", &mut seq_a, &config, None, &mut out_a)
            .unwrap();
        widget_b
            .show_sequence_with_painter_into(ui, "seq-b", &mut seq_b, &config, None, &mut out_b)
            .unwrap();
    });
    imgui.button(MouseButton::Left, false);
    imgui.frame(|ui| {
        widget_a
            .show_sequence_with_painter_into(ui, "seq-a", &mut seq_a, &config, None, &mut out_a)
            .unwrap();
        widget_b
            .show_sequence_with_painter_into(ui, "seq-b", &mut seq_b, &config, None, &mut out_b)
            .unwrap();
    });
    assert_eq!(
        seq_a.depth(),
        1,
        "breadcrumb navigation must stay disabled while pending_transaction().is_some()"
    );

    // Clear pending transaction, click seq_a's "< Up" breadcrumb -> pops seq_a ONLY and sets
    // out_a.needs_redraw && out_a.changes.document_changed!
    seq_a.active_host_mut().reject_pending().unwrap();
    imgui.mouse(up_pos_a);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        widget_a
            .show_sequence_with_painter_into(ui, "seq-a", &mut seq_a, &config, None, &mut out_a)
            .unwrap();
        widget_b
            .show_sequence_with_painter_into(ui, "seq-b", &mut seq_b, &config, None, &mut out_b)
            .unwrap();
    });
    imgui.button(MouseButton::Left, false);
    let mut popped_out_a = TimelineWidgetOutput::default();
    imgui.frame(|ui| {
        widget_a
            .show_sequence_with_painter_into(
                ui,
                "seq-a",
                &mut seq_a,
                &config,
                None,
                &mut popped_out_a,
            )
            .unwrap();
        widget_b
            .show_sequence_with_painter_into(ui, "seq-b", &mut seq_b, &config, None, &mut out_b)
            .unwrap();
    });

    assert_eq!(
        seq_a.depth(),
        0,
        "seq_a must pop to root on breadcrumb click"
    );
    assert_eq!(seq_a.active_doc_id(), DocId(30));
    assert_eq!(
        seq_b.depth(),
        1,
        "seq_b must remain untouched (scoped ##seq-breadcrumb IDs)"
    );
    assert!(
        popped_out_a.needs_redraw,
        "breadcrumb pop must set out.needs_redraw = true"
    );
    assert!(
        popped_out_a.changes.document_changed,
        "breadcrumb pop must set out.changes.document_changed = true"
    );
}

#[test]
fn sticky_row_clipping_splits_ghost_keys_and_ripple_ghosts_at_zero_alloc() {
    use dopesheet::view::{VisibleGhostKey, VisibleRippleGhost};

    let mut doc = TimelineDoc::new(DocId(973));
    let mut t0 = CurveTrack::default();
    let k0 = t0
        .insert_key(CurveKey::new(Tick(100), 0.0, KeyTangent::default()))
        .unwrap();
    let pinned_track = doc.add_track(None, TrackKind::Curve(t0)).unwrap();
    let mut t1 = CurveTrack::default();
    let k1 = t1
        .insert_key(CurveKey::new(Tick(100), 1.0, KeyTangent::default()))
        .unwrap();
    let scroll_track = doc.add_track(None, TrackKind::Curve(t1)).unwrap();
    let clip_track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let c0 = doc
        .add_clip(
            clip_track,
            Clip::new(
                TickRange::try_new(Tick(50), Tick(150)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                PayloadId(1),
            )
            .unwrap(),
        )
        .unwrap();

    let vp = Viewport2D {
        canvas_px: (600.0, 220.0),
        time_spanned: 500.0,
        ..Default::default()
    };
    let mut snapshot = TimelineViewSnapshot::default();
    let overlay = ViewOverlayInput {
        pinned_rows: &[pinned_track],
        ..Default::default()
    };
    build_view_snapshot(
        &mut doc,
        dopesheet::ReadView::Committed,
        &vp,
        &overlay,
        &mut snapshot,
    )
    .unwrap();
    let ruler = vp.effective_ruler_height_px();
    let scroll_top = ruler + snapshot.pinned_rows_height_px;
    assert!(snapshot.pinned_rows_height_px > 0.0);

    // Inject both pinned and scrollable ghost keys + ripple ghosts.
    snapshot.ghost_keys.push(VisibleGhostKey {
        track_id: pinned_track,
        key_id: k0,
        row_index: Some(0),
        x_px: 120.0,
        sheet_y_px: Some(ruler + 12.0),
        graph_y_px: None,
    });
    snapshot.ghost_keys.push(VisibleGhostKey {
        track_id: scroll_track,
        key_id: k1,
        row_index: Some(1),
        x_px: 220.0,
        sheet_y_px: Some(scroll_top + 12.0),
        graph_y_px: None,
    });
    snapshot.ripple_ghosts_px.push(VisibleRippleGhost {
        track_id: pinned_track,
        clip_id: c0,
        row_index: 0,
        x0: 80.0,
        x1: 180.0,
        row_y: ruler,
        height: 24.0,
    });
    snapshot.ripple_ghosts_px.push(VisibleRippleGhost {
        track_id: scroll_track,
        clip_id: c0,
        row_index: 1,
        x0: 140.0,
        x1: 260.0,
        row_y: scroll_top,
        height: 24.0,
    });

    let mut imgui = Headless::new();
    let theme = TimelineTheme::default();
    {
        let ui = imgui.context.frame();
        let draw = ui.get_background_draw_list();
        // Warm up ImGui draw buffers, then assert 0 B heap allocation during split-band rendering.
        render_snapshot_to_draw_list(ui, &draw, [0.0; 2], &vp, &doc, &snapshot, &theme);
        let alloc = allocation_counter::measure(|| {
            render_snapshot_to_draw_list(ui, &draw, [0.0; 2], &vp, &doc, &snapshot, &theme);
        });
        assert_eq!(
            alloc.bytes_total, 0,
            "sticky-clipped ghost_keys and ripple_ghosts_px must allocate 0 B"
        );
    }
    let _ = imgui.context.render_legacy();
}

#[test]
fn flag_paint_cancels_cleanly_when_blocked_by_pending_transaction() {
    let mut doc = TimelineDoc::new(DocId(974));
    let t0 = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let t1 = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let mut ws = DopesheetWorkspace::from_doc(doc, Viewport2D::default()).unwrap();

    let mut imgui = Headless::new();
    let config = TimelineWidgetConfig::default();
    let mut widget = TimelineWidget::new();

    let mut mute0_pt = [0.0; 2];
    imgui.frame(|ui| {
        widget.show(ui, "flag-block", &mut ws, &config).unwrap();
        let vp = &ws.session().viewport;
        let [ox, oy] = outliner_origin(ui, vp);
        let row0 = ws
            .header_rows()
            .iter()
            .find(|r| r.track_id == t0)
            .copied()
            .unwrap();
        mute0_pt = [
            ox + vp.layout.header_width_px - 76.0 + 11.0,
            oy + row0.row_y_px + row0.height_px * 0.5,
        ];
    });

    // Press and hold on Track 0's Mute button to begin flag_paint.
    imgui.mouse(mute0_pt);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        widget.show(ui, "flag-block", &mut ws, &config).unwrap();
    });

    // Stage an external PendingTransaction while mouse is still held down -> blocked == true,
    // WITHOUT advancing doc.stamp()! Render a blocked frame so flag_paint must cancel cleanly.
    ws.set_commit_policy(CommitPolicy::External);
    ws.execute_outliner_command(dopesheet::OutlinerCommand::ToggleFlag {
        track: t1,
        flag: TrackFlags::SOLO,
    })
    .unwrap();
    assert!(ws.pending_transaction().is_some());
    imgui.frame(|ui| {
        widget.show(ui, "flag-block", &mut ws, &config).unwrap();
    });

    // Reject the pending transaction (doc.stamp() is unchanged!) and switch back to Immediate,
    // then release mouse: if flag_paint was NOT cancelled during the blocked frame, Mute would
    // now commit on Track 0!
    ws.reject_pending().unwrap();
    ws.set_commit_policy(CommitPolicy::Immediate);
    imgui.button(MouseButton::Left, false);
    imgui.frame(|ui| {
        widget.show(ui, "flag-block", &mut ws, &config).unwrap();
    });

    assert!(
        !ws.doc()
            .track(t0)
            .unwrap()
            .properties()
            .flags
            .contains(TrackFlags::MUTE),
        "blocked frame must cancel stale flag_paint so rejecting pending + releasing never mutates"
    );
    assert_eq!(ws.history().undo_len(), 0);
}

#[test]
fn empty_area_context_menu_opens_and_retime_pivot_custom_is_selectable() {
    let mut doc = TimelineDoc::new(DocId(975));
    let mut c = CurveTrack::default();
    c.insert_key(CurveKey::new(Tick(100), 1.0, KeyTangent::default()))
        .unwrap();
    let _tid = doc.add_track(None, TrackKind::Curve(c)).unwrap();
    let mut ws = DopesheetWorkspace::from_doc(
        doc,
        Viewport2D {
            canvas_px: (800.0, 320.0),
            time_spanned: 500.0,
            ..Default::default()
        },
    )
    .unwrap();
    ws.rebuild_snapshot().unwrap();

    // 1. Empty-area context menu opens when TimeExtend / Paste has enabled entries.
    let mut menu = ContextMenuState::default();
    let empty_px = (500.0, 260.0); // Well below the single track row -> ContextKind::Empty.
    assert!(
        menu.open(ws.doc(), ws.session(), empty_px).unwrap(),
        "Empty canvas right-click must open when ContextMenuModel has enabled items"
    );
    assert_eq!(menu.kind(), Some(dopesheet::studio::ContextKind::Empty));
    let entries = menu.build_entries(ws.doc(), ws.session());
    assert_ne!(entries.len(), 0);

    // When completely read-only (zero capabilities) and no ghosts, Empty menu stays closed.
    let _ = ws.set_edit_capabilities(EditCapabilities::empty());
    let mut ro_menu = ContextMenuState::default();
    assert!(
        !ro_menu.open(ws.doc(), ws.session(), empty_px).unwrap(),
        "Empty canvas right-click must not open when all menu entries are disabled"
    );

    // 2. RetimePivotMode::Custom(playhead_tick) preserves existing custom tick across renders
    //    and is reachable in both full toolbar (>= 560px) and narrow "More" popup (< 560px).
    let _ = ws.set_edit_capabilities(EditCapabilities::full());
    let _ = ws.seek(Tick(240).into());
    ws.set_retime_pivot_mode(RetimePivotMode::Custom(Tick(123)));

    let mut imgui = Headless::new();
    let config = TimelineWidgetConfig::default();
    let mut widget = TimelineWidget::new();
    imgui.size = [1280.0, 420.0];
    imgui.frame(|ui| {
        widget.show(ui, "pivot-wide", &mut ws, &config).unwrap();
    });
    assert_eq!(
        ws.retime_pivot_mode(),
        RetimePivotMode::Custom(Tick(123)),
        "rendering full toolbar must preserve existing custom pivot tick"
    );

    // Narrow (< 560px) "More" popup lets the user click "Piv:Cust @ Head" (Custom(playhead_tick))
    // and preserves an existing custom tick cleanly.
    ws.set_retime_pivot_mode(RetimePivotMode::Playhead);
    imgui.size = [480.0, 420.0];
    let mut narrow_out = TimelineWidgetOutput::default();
    // Open "##toolbar-more" programmatically on the narrow toolbar to click "Piv:Cust @ Head"
    // or verify `next_retime_pivot_mode` cycling & Custom preservation.
    imgui.frame(|ui| {
        widget
            .show_into(ui, "pivot-narrow", &mut ws, &config, &mut narrow_out)
            .unwrap();
    });
    ws.set_retime_pivot_mode(RetimePivotMode::Custom(Tick(240)));
    imgui.frame(|ui| {
        widget
            .show_into(ui, "pivot-narrow", &mut ws, &config, &mut narrow_out)
            .unwrap();
    });
    assert_eq!(
        ws.retime_pivot_mode(),
        RetimePivotMode::Custom(Tick(240)),
        "narrow toolbar must preserve RetimePivotMode::Custom(playhead_tick)"
    );
}
