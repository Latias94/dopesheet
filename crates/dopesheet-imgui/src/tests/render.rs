use super::*;
use crate::draw::Canvas;
use crate::input::cursor_for_hint;
use crate::theme::alpha;
use crate::{TimelineTheme, render_snapshot_to_draw_list};
use dopesheet::curve::CurveModifier;
use dopesheet::interaction::{
    ActiveDragFeedback, CursorHint, DragFeedbackKind, Modifiers, RepaintHint,
};
use dopesheet::model::{ChannelGroup, ChannelRole, FadeCurve, FadeEnvelope};
use dopesheet::nle::{EditFeasibility, FadeSide};
use dopesheet::studio::{DEFAULT_SPLIT_RATIO, TimelinePalette};
use dopesheet::view::{
    DenseCurveOutput, HoverTarget, SummaryKeyMarker, TangentSide, TimelineViewSnapshot,
    ValueSnapGuide, ValueSnapKind, ViewMode, ViewOverlayInput, VisibleGhostKey,
    VisibleTangentHandle, YAxisMode, build_view_snapshot,
};

fn vertices(
    imgui: &mut Headless,
    draw: impl FnOnce(&Ui, &DrawListMut<'_>),
) -> Vec<(u32, [f32; 2])> {
    let ui = imgui.context.frame();
    draw(ui, &ui.get_background_draw_list());
    let frame = imgui.context.render_legacy();
    frame
        .draw_data()
        .draw_lists()
        .flat_map(|list| list.vtx_buffer().iter().map(|v| (v.col, v.pos)))
        .collect()
}

fn bits(color: Color) -> u32 {
    dear_imgui_rs::ImColor32::from(color).to_bits()
}

#[test]
fn dense_curves_draw_filled_extrema_and_chronological_paths_without_allocating() {
    let mut doc = TimelineDoc::new(DocId(106));
    let mut curve = CurveTrack::default();
    for i in 0..=512 {
        let value = if i == 256 { 1.0 } else { 0.0 };
        curve
            .insert_key(CurveKey::new(
                Tick(i),
                value,
                KeyTangent {
                    interpolation: Interpolation::Linear,
                    ..Default::default()
                },
            ))
            .unwrap();
    }
    let key = curve.dense_to_key()[256];
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let mut imgui = Headless::new();
    let theme = TimelineTheme::default();
    let mut snapshot = TimelineViewSnapshot::default();
    let overlay = ViewOverlayInput {
        selected_keys: &[(track, key)],
        ..Default::default()
    };
    for mode in [
        DenseCurveOutput::Polyline,
        DenseCurveOutput::Envelope,
        DenseCurveOutput::Both,
    ] {
        let vp = Viewport2D {
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            time_spanned: 512.0,
            value_min: -0.5,
            value_max: 1.5,
            canvas_px: (64.0, 200.0),
            dense_curve_output: mode,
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
        let verts = vertices(&mut imgui, |_, draw| {
            let canvas = Canvas {
                draw,
                origin: [0.0; 2],
                theme: &theme,
            };
            let alloc = allocation_counter::measure(|| canvas.curves(&snapshot));
            assert_eq!(alloc.bytes_total, 0);
        });
        let spans = snapshot.m4_spans_for(0);
        assert_eq!(spans.is_empty(), mode == DenseCurveOutput::Polyline);
        let rect_vertices = 4 * spans.len();
        assert_eq!(
            verts.len() > rect_vertices,
            mode != DenseCurveOutput::Envelope,
            "{mode:?}"
        );
        for (span, quad) in spans.iter().zip(verts[..rect_vertices].as_chunks::<4>().0) {
            assert!(quad[0].1[1] < quad[2].1[1]);
            assert!(quad[0].1[1] <= span.min_y && quad[2].1[1] >= span.max_y);
            assert_eq!(quad[0].1[0].to_bits(), span.x0.to_bits());
            assert_eq!(quad[2].1[0].to_bits(), span.x1.to_bits());
        }
        assert_eq!(snapshot.graph_keys, []);
        let dense = &snapshot.interaction.dense_graph_keys;
        assert_eq!(dense.len(), 1);
        let controls = vertices(&mut imgui, |ui, draw| {
            render_snapshot_to_draw_list(ui, draw, [0.0; 2], &vp, &doc, &snapshot, &theme);
        });
        let [x, y] = dense[0].position_px;
        // Anti-aliasing insets the opaque vertices of the diamond.
        assert!(controls.iter().any(|&(color, [vx, vy])| {
            color == bits(theme.selection) && (vx - x).abs() < 1.0 && (vy - (y - 3.5)).abs() < 1.0
        }));
        snapshot.interaction.hovered = Some(HoverTarget::Key {
            track_id: track,
            key_id: key,
        });
        for selected in [true, false] {
            if !selected {
                snapshot.interaction.selected_dense_graph_keys.clear();
            }
            let controls = vertices(&mut imgui, |ui, draw| {
                render_snapshot_to_draw_list(ui, draw, [0.0; 2], &vp, &doc, &snapshot, &theme);
            });
            let near_key = |color| {
                controls.iter().any(|&(c, [vx, vy])| {
                    c == bits(color) && (vx - x).abs() < 1. && (vy - y).abs() < 6.
                })
            };
            assert!(near_key(theme.hover_accent));
            assert_eq!(near_key(theme.selection), selected);
        }
    }
}

#[test]
fn selection_and_hover_recolor_the_projected_key_clip_marker_and_row() {
    let (mut ws, track_id, key_id, clip_id, marker_id) = mixed_rows();
    let vp = ws.session().viewport;
    let mut snapshot = TimelineViewSnapshot::default();
    let mut imgui = Headless::new();
    let theme = TimelineTheme::default();
    let clips = ws.doc().clip_owner(clip_id).unwrap();
    let markers = ws.doc().marker_owner(marker_id).unwrap();
    for hovered in [
        None,
        Some(HoverTarget::Key { track_id, key_id }),
        Some(HoverTarget::Row { track_id }),
        Some(HoverTarget::ClipBody {
            track_id: clips,
            clip_id,
        }),
        Some(HoverTarget::ClipEdge {
            track_id: clips,
            clip_id,
            is_end: false,
        }),
        Some(HoverTarget::ClipEdge {
            track_id: clips,
            clip_id,
            is_end: true,
        }),
        Some(HoverTarget::Marker {
            track_id: markers,
            marker_id,
        }),
    ] {
        let overlay = ViewOverlayInput {
            selected_keys: &[(track_id, key_id)],
            selected_tracks: &[track_id],
            selected_clips: &[clip_id],
            selected_markers: &[marker_id],
            hovered,
            ..Default::default()
        };
        build_view_snapshot(
            ws.doc_mut(),
            dopesheet::ReadView::Committed,
            &vp,
            &overlay,
            &mut snapshot,
        )
        .unwrap();
        let verts = vertices(&mut imgui, |ui, draw| {
            render_snapshot_to_draw_list(ui, draw, [0.0; 2], &vp, ws.doc(), &snapshot, &theme);
        });
        let near = |color, x: f32, y: f32| {
            verts.iter().any(|&(c, [vx, vy])| {
                c == bits(color) && (vx - x).abs() < 2.0 && (vy - y).abs() < 2.0
            })
        };
        let selected = |over| {
            if over {
                theme.hover_accent
            } else {
                theme.selection
            }
        };
        let key = snapshot.dopesheet_keys[0];
        assert!(near(
            selected(matches!(hovered, Some(HoverTarget::Key { .. }))),
            key.x_px,
            key.row_y_px - 4.4
        ));
        let row = snapshot.visible_rows[1];
        assert!(near(theme.selected_row, 0.0, row.row_y_px));
        assert_eq!(
            near(alpha(theme.hover_accent, 0.10), 0.0, row.row_y_px),
            matches!(hovered, Some(HoverTarget::Row { .. }))
        );
        let clip = snapshot.clips[0];
        let top = clip.row_y + 3.0;
        assert!(near(
            selected(matches!(hovered, Some(HoverTarget::ClipBody { .. }))),
            clip.x0 + 4.0,
            top
        ));
        for (is_end, x) in [(false, clip.x0), (true, clip.x1)] {
            assert_eq!(
                near(theme.snap, x - 2.0, top) && near(theme.snap, x + 2.0, top),
                matches!(hovered, Some(HoverTarget::ClipEdge { is_end: end, .. }) if end == is_end),
                "{hovered:?}"
            );
        }
        let marker = snapshot.markers[0];
        assert!(near(
            selected(matches!(hovered, Some(HoverTarget::Marker { .. }))),
            marker.x0,
            snapshot.visible_rows[2].row_y_px + 1.0
        ));
    }
}

#[test]
fn tangent_hover_highlights_only_the_target_side() {
    let mut doc = TimelineDoc::new(DocId(107));
    let mut curve = CurveTrack::default();
    for t in [100, 200, 300] {
        curve
            .insert_key(CurveKey::new(
                Tick(t),
                0.0,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    tangent_mode: TangentMode::Free,
                    in_dt: -25.0,
                    out_dt: 25.0,
                    ..Default::default()
                },
            ))
            .unwrap();
    }
    let key_id = curve.dense_to_key()[1];
    let track_id = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let vp = Viewport2D {
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        },
        time_spanned: 400.0,
        value_min: -1.0,
        value_max: 1.0,
        canvas_px: (800.0, 400.0),
        ..Default::default()
    };
    let mut snapshot = TimelineViewSnapshot::default();
    let theme = TimelineTheme::default();
    let mut imgui = Headless::new();
    for side in [TangentSide::Incoming, TangentSide::Outgoing] {
        let overlay = ViewOverlayInput {
            selected_keys: &[(track_id, key_id)],
            hovered: Some(HoverTarget::TangentHandle {
                track_id,
                key_id,
                side,
            }),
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
        let verts = vertices(&mut imgui, |ui, draw| {
            render_snapshot_to_draw_list(ui, draw, [0.0; 2], &vp, &doc, &snapshot, &theme);
        });
        assert_eq!(snapshot.interaction.tangent_handles.len(), 2);
        for handle in &snapshot.interaction.tangent_handles {
            let [x, y] = handle.handle_px;
            let highlighted = verts.iter().any(|&(c, [vx, vy])| {
                c == bits(theme.hover_accent) && (vx - x).abs() < 6.0 && (vy - y).abs() < 6.0
            });
            assert_eq!(highlighted, side == handle.side);
        }
    }
}

#[test]
fn theme_presets_mirror_studio_palette_ssot_and_resolve_semantic_colors() {
    for (palette, theme) in [
        (TimelinePalette::dark_studio(), TimelineTheme::dark_studio()),
        (
            TimelinePalette::light_studio(),
            TimelineTheme::light_studio(),
        ),
        (
            TimelinePalette::high_contrast(),
            TimelineTheme::high_contrast(),
        ),
    ] {
        assert_eq!(TimelineTheme::from(palette), theme);
        assert_ne!(theme.playhead, theme.selection);
        assert_ne!(theme.loop_active, theme.loop_inactive);
        assert_eq!(theme.curve_colors.len(), 8);
        assert_ne!(theme.axis_x, theme.axis_y);
        assert_ne!(theme.axis_y, theme.axis_z);
        assert_ne!(theme.axis_z, theme.axis_w);
        let modes = [
            TangentMode::AutoClamped,
            TangentMode::Auto,
            TangentMode::Vector,
            TangentMode::Aligned,
            TangentMode::Free,
        ];
        for (i, &a) in modes.iter().enumerate() {
            for &b in &modes[i + 1..] {
                assert_ne!(theme.tangent_color(a), theme.tangent_color(b));
            }
        }
    }
}

#[test]
fn renders_work_range_loop_ribbon_holds_fades_ghosts_value_snap_hover_time_and_hud() {
    let mut doc = TimelineDoc::new(DocId(188));
    let mut curve = CurveTrack::default();
    let k0 = curve
        .insert_key(CurveKey::new(
            Tick(100),
            0.2,
            KeyTangent {
                interpolation: Interpolation::Constant,
                ..Default::default()
            },
        ))
        .unwrap();
    let _k1 = curve
        .insert_key(CurveKey::new(
            Tick(300),
            0.8,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Vector,
                in_dt: -30.0,
                out_dt: 30.0,
                ..Default::default()
            },
        ))
        .unwrap();
    curve
        .add_modifier(CurveModifier::Stepped {
            step_ticks: Tick(10),
            offset_ticks: Tick::ZERO,
            range: None,
        })
        .unwrap();
    let curve_track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let y_track = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    doc.add_channel_group(ChannelGroup::Vec2([curve_track, y_track]))
        .unwrap();

    let clip_track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut c = clip(100, 400, 0, 1);
    c.fades.incoming = Some(FadeEnvelope {
        start: Tick::ZERO,
        duration: Tick(80),
        curve: FadeCurve::SmoothStep,
    });
    c.fades.outgoing = Some(FadeEnvelope {
        start: Tick(320),
        duration: Tick(80),
        curve: FadeCurve::Linear,
    });
    let clip_id = doc.add_clip(clip_track, c).unwrap();

    let vp = Viewport2D {
        mode: ViewMode::Split {
            split_ratio: DEFAULT_SPLIT_RATIO,
            y_mode: YAxisMode::Raw,
        },
        time_min: TickReal::ZERO,
        time_spanned: 600.0,
        value_min: -1.0,
        value_max: 2.0,
        canvas_px: (600.0, 420.0),
        ..Default::default()
    };
    let mut snapshot = TimelineViewSnapshot::default();
    let work = TickRange::try_new(Tick(50), Tick(500)).unwrap();
    let loop_sel = TickRange::try_new(Tick(120), Tick(240)).unwrap();
    let overlay = ViewOverlayInput {
        work_range: Some(work),
        loop_range: Some(loop_sel),
        loop_selection: Some(loop_sel),
        loop_enabled: true,
        hovered: Some(HoverTarget::ClipFadeHandle {
            track_id: clip_track,
            clip_id,
            side: FadeSide::Incoming,
        }),
        hover_time: Some(Tick(250)),
        value_snap_guide: Some(ValueSnapGuide {
            track_id: Some(curve_track),
            value: 0.5,
            kind: ValueSnapKind::Grid,
        }),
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
    // Inject synthetic ghost key, collapsed summary, and all 5 tangent modes to verify rendering.
    snapshot.ghost_keys.push(VisibleGhostKey {
        track_id: curve_track,
        key_id: k0,
        row_index: Some(0),
        x_px: 150.0,
        sheet_y_px: Some(40.0),
        graph_y_px: Some(300.0),
    });
    snapshot.summary_keys.push(SummaryKeyMarker {
        group_track_id: curve_track,
        row_index: 0,
        tick: Tick(100),
        x_px: 100.0,
        row_y_px: 40.0,
        key_count: 2,
        collapsed: true,
    });
    for (idx, mode) in [
        TangentMode::AutoClamped,
        TangentMode::Auto,
        TangentMode::Vector,
        TangentMode::Aligned,
        TangentMode::Free,
    ]
    .into_iter()
    .enumerate()
    {
        let x = 120.0 + idx as f32 * 40.0;
        snapshot
            .interaction
            .tangent_handles
            .push(VisibleTangentHandle {
                track_id: curve_track,
                key_id: k0,
                side: TangentSide::Outgoing,
                tangent_mode: mode,
                flags: dopesheet::TangentHandleFlags::default(),
                knot_px: [x, 320.0],
                handle_px: [x + 15.0, 300.0],
            });
    }
    assert!(snapshot.work_range_x_px.is_some());
    assert!(snapshot.loop_selection_x_px.is_some());
    assert_ne!(snapshot.hold_spans.len(), 0);
    assert!(snapshot.clips[0].fade_in.is_some_and(|f| f.handle_visible));
    assert!(snapshot.clips[0].fade_out.is_some_and(|f| f.handle_visible));
    assert!(snapshot.visible_rows[0].has_modifiers);
    assert_eq!(
        snapshot.visible_rows[0].channel_role,
        Some(ChannelRole::AxisX)
    );

    let theme = TimelineTheme::dark_studio();
    let mut imgui = Headless::new();
    let feedback = ActiveDragFeedback {
        anchor_px: [220.0, 120.0],
        kind: DragFeedbackKind::Clip {
            action: dopesheet::ClipEditKind::Move,
            delta_ticks: 50,
            duration: Tick(400),
            secondary_duration: None,
            source_in: None,
            feasibility: EditFeasibility {
                contiguous_delta_range: (-100, 100),
                min_blocker: None,
                max_blocker: None,
            },
            clamped_min: false,
            clamped_max: true,
        },
    };
    let verts = vertices(&mut imgui, |ui, draw| {
        let canvas = Canvas {
            draw,
            origin: [0.0; 2],
            theme: &theme,
        };
        canvas.render(ui, &vp, &doc, &snapshot, None, None);
        let alloc = allocation_counter::measure(|| {
            canvas.drag_feedback_hud(ui, &vp, &doc, feedback);
        });
        assert_eq!(alloc.bytes_total, 0, "drag HUD must allocate 0 B");
    });

    let has_color = |color: Color| verts.iter().any(|&(c, _)| c == bits(color));
    assert!(has_color(theme.work_range), "work range rendered");
    assert!(has_color(theme.loop_active), "active loop handles rendered");
    assert!(
        has_color(alpha(theme.hold_span, 0.85)),
        "hold span bar rendered"
    );
    assert!(has_color(theme.hover_accent), "fade handle hover rendered");
    assert!(has_color(theme.value_snap), "value snap guide rendered");
    assert!(has_color(theme.ghost_key), "ghost keys rendered");
    assert!(has_color(theme.axis_x), "ChannelRole AxisX color rendered");
    assert!(
        has_color(theme.constraint_wall),
        "clamped clip HUD border rendered"
    );
    for mode in [
        TangentMode::AutoClamped,
        TangentMode::Auto,
        TangentMode::Vector,
        TangentMode::Aligned,
        TangentMode::Free,
    ] {
        assert!(
            has_color(theme.tangent_color(mode)),
            "missing tangent handle color for {mode:?}"
        );
    }

    // Disabled loop switches to loop_inactive color.
    snapshot.loop_enabled = false;
    let inactive_verts = vertices(&mut imgui, |ui, draw| {
        render_snapshot_to_draw_list(ui, draw, [0.0; 2], &vp, &doc, &snapshot, &theme);
    });
    assert!(
        inactive_verts
            .iter()
            .any(|&(c, _)| c == bits(theme.loop_inactive)),
        "inactive loop bar should use loop_inactive"
    );

    // Zero curve_key_lod_alpha skips unselected, unhovered graph keys.
    snapshot.curve_key_lod_alpha.fill(0);
    snapshot.interaction.hovered = None;
    snapshot.interaction.selected_graph_keys.clear();
    let faded_verts = vertices(&mut imgui, |ui, draw| {
        render_snapshot_to_draw_list(ui, draw, [0.0; 2], &vp, &doc, &snapshot, &theme);
    });
    let [gx, gy] = snapshot.graph_keys[0].position_px;
    assert!(
        !faded_verts.iter().any(|&(c, [vx, vy])| {
            c == bits(theme.axis_x) && (vx - gx).abs() < 1.5 && (vy - (gy - 3.5)).abs() < 1.5
        }),
        "unselected graph key should fade out when curve_key_lod_alpha == 0"
    );
}

#[test]
fn cursor_hint_maps_all_variants_cleanly() {
    use dear_imgui_rs::MouseCursor;
    assert_eq!(cursor_for_hint(CursorHint::Default), MouseCursor::Arrow);
    assert_eq!(cursor_for_hint(CursorHint::Crosshair), MouseCursor::Arrow);
    assert_eq!(cursor_for_hint(CursorHint::Grab), MouseCursor::Hand);
    assert_eq!(cursor_for_hint(CursorHint::Grabbing), MouseCursor::Hand);
    assert_eq!(cursor_for_hint(CursorHint::ResizeEw), MouseCursor::ResizeEW);
    assert_eq!(cursor_for_hint(CursorHint::ResizeNs), MouseCursor::ResizeNS);
    assert_eq!(
        cursor_for_hint(CursorHint::ResizeNwse),
        MouseCursor::ResizeNWSE
    );
    assert_eq!(
        cursor_for_hint(CursorHint::ResizeNesw),
        MouseCursor::ResizeNESW
    );
    assert_eq!(cursor_for_hint(CursorHint::Move), MouseCursor::ResizeAll);
    assert_eq!(
        cursor_for_hint(CursorHint::AllScroll),
        MouseCursor::ResizeAll
    );
    assert_eq!(
        cursor_for_hint(CursorHint::NotAllowed),
        MouseCursor::NotAllowed
    );
}

#[test]
fn outliner_drag_paint_and_shift_range_select_commit_atomically() {
    let mut doc = TimelineDoc::new(DocId(189));
    let t1 = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let t2 = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let t3 = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let mut ws = DopesheetWorkspace::from_doc(doc, Viewport2D::default()).unwrap();
    let mut imgui = Headless::new();
    let mut widget = TimelineWidget::new();
    let config = TimelineWidgetConfig::default();
    let mut origin = [0.0; 2];
    imgui.frame(|ui| {
        let out = widget.show(ui, "timeline", &mut ws, &config).unwrap();
        assert_eq!(out.repaint_hint, RepaintHint::Idle);
        assert!(!out.needs_tick);
        origin = outliner_origin(ui, &ws.session().viewport);
    });
    let row_y = |ws: &DopesheetWorkspace, idx: usize| {
        let r = ws.header_rows()[idx];
        origin[1] + r.row_y_px + r.height_px * 0.5
    };

    // Shift-range select from t1 to t3 selects all three rows.
    imgui.mouse([origin[0] + 60.0, row_y(&ws, 0)]);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    for down in [true, false] {
        imgui.button(MouseButton::Left, down);
        imgui.frame(|ui| {
            widget.show(ui, "timeline", &mut ws, &config).unwrap();
        });
    }
    assert_eq!(ws.session().selection.tracks, [t1]);
    imgui.context.io_mut().add_key_event(Key::ModShift, true);
    imgui.mouse([origin[0] + 60.0, row_y(&ws, 2)]);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    for down in [true, false] {
        imgui.button(MouseButton::Left, down);
        imgui.frame(|ui| {
            widget.show(ui, "timeline", &mut ws, &config).unwrap();
        });
    }
    imgui.context.io_mut().add_key_event(Key::ModShift, false);
    assert_eq!(ws.session().selection.tracks, [t1, t2, t3]);

    // M/S/L Drag-Paint across rows 0 -> 1 -> 2 commits all 3 mutes in ONE atomic undo step!
    let mute_x = origin[0] + config.track_header_width - 65.0;
    imgui.mouse([mute_x, row_y(&ws, 0)]);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    imgui.mouse([mute_x, row_y(&ws, 1)]);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    imgui.mouse([mute_x, row_y(&ws, 2)]);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    assert_eq!(ws.history().undo_len(), 0, "must not commit mid-drag");
    imgui.button(MouseButton::Left, false);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    assert_eq!(ws.history().undo_len(), 1, "one atomic undo for 3 rows");
    for tid in [t1, t2, t3] {
        assert!(
            ws.doc()
                .track(tid)
                .unwrap()
                .properties()
                .flags
                .contains(TrackFlags::MUTE)
        );
    }
    ws.undo().unwrap().unwrap();
    for tid in [t1, t2, t3] {
        assert!(
            !ws.doc()
                .track(tid)
                .unwrap()
                .properties()
                .flags
                .contains(TrackFlags::MUTE)
        );
    }
}

#[test]
fn multi_select_inspector_and_context_menu_clip_fades_work_via_studio_models() {
    let (mut ws, _, track, a, b) = authored_keys();
    ws.session_mut().selection.keys = vec![(track, a), (track, b)];
    let mut imgui = Headless::new();
    let mut inspector = TimelineInspector::new();
    // Multi-select keys render Uniform/Mixed fields without panicking.
    imgui.frame(|ui| {
        assert!(!inspector.show(ui, "multi", &mut ws).unwrap());
    });

    // Context menu resets clip fades via ContextMenuModel.
    let clip_track = ws
        .doc_mut()
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut c = clip(50, 200, 0, 1);
    c.set_fade_duration(true, Tick(40)).unwrap();
    let cid = ws.doc_mut().add_clip(clip_track, c).unwrap();
    ws.rebuild_snapshot().unwrap();
    let hit = ws
        .snapshot()
        .clips
        .iter()
        .find(|clip| clip.clip_id == cid)
        .unwrap();
    let mut menu = ContextMenuState::default();
    assert!(
        menu.open(
            ws.doc(),
            ws.session(),
            (hit.x0.midpoint(hit.x1), hit.row_y + hit.height * 0.5),
        )
        .unwrap()
    );
    assert!(
        menu.dispatch(&mut ws, ContextMenuAction::ResetClipFades)
            .unwrap()
    );
    assert_eq!(ws.doc().clip(cid).unwrap().fade_in_duration(), Tick::ZERO);
    let _ = Modifiers::default();
}

#[test]
fn low_row_height_clip_fade_handles_and_locked_flag_paint_and_external_escape_are_safe() {
    use dopesheet::interaction::{TimelineInput, TimelineKey};

    let mut doc = TimelineDoc::new(DocId(112));
    let clip_track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut c = clip(50, 250, 0, 1);
    c.fades.incoming = Some(FadeEnvelope {
        start: Tick::ZERO,
        duration: Tick(50),
        curve: FadeCurve::Exponential { exponent: 2.0 },
    });
    c.fades.outgoing = Some(FadeEnvelope {
        start: Tick(150),
        duration: Tick(50),
        curve: FadeCurve::Exponential { exponent: 2.0 },
    });
    doc.add_clip(clip_track, c).unwrap();
    let t_open = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    let t_locked = doc
        .add_track(None, TrackKind::Curve(CurveTrack::default()))
        .unwrap();
    doc.set_track_properties(
        t_locked,
        TrackProperties {
            name: "Locked".into(),
            flags: TrackFlags::LOCKED,
            ..Default::default()
        },
    )
    .unwrap();
    let mut ws = DopesheetWorkspace::from_doc(
        doc,
        Viewport2D {
            canvas_px: (800.0, 400.0),
            time_spanned: 1000.0,
            ..Viewport2D::default()
        },
    )
    .unwrap();
    let vp = ws.session().viewport;
    let mut snap = TimelineViewSnapshot::default();
    build_view_snapshot(
        ws.doc_mut(),
        dopesheet::ReadView::Committed,
        &vp,
        &ViewOverlayInput::default(),
        &mut snap,
    )
    .unwrap();
    if let Some(vc) = snap.clips.get_mut(0) {
        vc.height = 8.0;
        if let Some(ref mut f) = vc.fade_in {
            f.handle_visible = true;
        }
        if let Some(ref mut f) = vc.fade_out {
            f.handle_visible = true;
        }
    }
    let mut imgui = Headless::new();
    let theme = TimelineTheme::dark_studio();
    let _ = vertices(&mut imgui, |ui, draw| {
        render_snapshot_to_draw_list(ui, draw, [0.0; 2], &vp, ws.doc(), &snap, &theme);
    });

    // Drag-painting Mute from t_open across t_locked must skip t_locked and report out.committed.
    let mut widget = TimelineWidget::new();
    let config = TimelineWidgetConfig {
        track_header_width: 220.0,
        ..TimelineWidgetConfig::default()
    };
    let mut origin = [0.0; 2];
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
        origin = outliner_origin(ui, &ws.session().viewport);
    });
    let row_y = |ws: &DopesheetWorkspace, tid: TrackId| {
        let r = ws.header_rows().iter().find(|r| r.track_id == tid).unwrap();
        origin[1] + r.row_y_px + r.height_px * 0.5
    };
    let mute_x = origin[0] + config.track_header_width - 65.0;
    imgui.mouse([mute_x, row_y(&ws, t_open)]);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    imgui.mouse([mute_x, row_y(&ws, t_locked)]);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    imgui.button(MouseButton::Left, false);
    let mut out = crate::TimelineWidgetOutput::default();
    imgui.frame(|ui| {
        out = widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    assert!(
        out.committed.is_some(),
        "Outliner flag paint must set out.committed"
    );
    assert!(
        ws.doc()
            .track(t_open)
            .unwrap()
            .properties()
            .flags
            .contains(TrackFlags::MUTE)
    );
    assert!(
        !ws.doc()
            .track(t_locked)
            .unwrap()
            .properties()
            .flags
            .contains(TrackFlags::MUTE),
        "Mute drag-paint must not mutate locked tracks"
    );

    // Under CommitPolicy::External, Escape on the initiating pane rejects the pending transaction.
    let mut curve = CurveTrack::default();
    let k = curve
        .insert_key(CurveKey::new(Tick(100), 1.0, KeyTangent::default()))
        .unwrap();
    let t_key = ws
        .doc_mut()
        .add_track(None, TrackKind::Curve(curve))
        .unwrap();
    ws.set_commit_policy(dopesheet::CommitPolicy::External);
    ws.session_mut().selection.keys = vec![(t_key, k)];
    let _ = ws
        .dispatch_input(TimelineInput::KeyDown {
            key: TimelineKey::Delete,
            modifiers: Modifiers::default(),
        })
        .unwrap();
    assert!(ws.pending_transaction().is_some());
    imgui.context.io_mut().add_key_event(Key::Escape, true);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    imgui.context.io_mut().add_key_event(Key::Escape, false);
    assert!(
        ws.pending_transaction().is_none(),
        "Escape must reject External pending transaction"
    );
}

#[test]
fn v08_draw_primitives_zero_alloc_and_visual_colors() {
    use dopesheet::curve::{Extrapolation, QuatInterp, TangentFlags};
    use dopesheet::model::{
        DiscreteKind, DiscreteTrack, KeyframeType, Marker, MarkerTrack, PayloadMeta,
        PayloadMetaKey, QuatTrack,
    };
    use dopesheet::view::{
        CurveVisualFlags, ExtrapolationVisibility, QuatGraphMode, VisibleRazorGuide,
    };

    let mut doc = TimelineDoc::new(DocId(801));

    // 1. Curve with all 5 KeyframeTypes, Cycle extrapolation, and Weighted/Non-Weighted tangents.
    let mut curve = CurveTrack::default();
    curve.pre_extrapolation = Extrapolation::Cycle;
    curve.post_extrapolation = Extrapolation::Cycle;
    let mut kids = Vec::new();
    for (idx, (t, v, kt, flags)) in [
        (100, 0.0, KeyframeType::Keyframe, TangentFlags::WEIGHTED),
        (180, 0.8, KeyframeType::Breakdown, TangentFlags::empty()),
        (260, -0.5, KeyframeType::Extreme, TangentFlags::WEIGHTED),
        (340, 0.6, KeyframeType::Jitter, TangentFlags::empty()),
        (420, 0.2, KeyframeType::MovingHold, TangentFlags::WEIGHTED),
    ]
    .into_iter()
    .enumerate()
    {
        let kid = curve
            .insert_key(CurveKey::new(
                Tick(t),
                v,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    tangent_mode: if idx % 2 == 0 {
                        TangentMode::Aligned
                    } else {
                        TangentMode::Free
                    },
                    in_dt: -20.0,
                    out_dt: 20.0,
                    flags,
                    ..Default::default()
                },
            ))
            .unwrap();
        curve.set_key_type(kid, kt).unwrap();
        kids.push(kid);
    }
    let curve_track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

    // 2. HDR ColorRgba ChannelGroup projecting a color ramp strip with HDR stop.
    let color_grp = doc.add_track(None, TrackKind::Group).unwrap();
    let mut rgba_tracks = Vec::new();
    for vals in [
        [(50, 0.1), (300, 1.8), (550, 0.2)],
        [(50, 0.3), (300, 0.6), (550, 0.9)],
        [(50, 0.9), (300, 0.2), (550, 0.4)],
        [(50, 1.0), (300, 1.0), (550, 1.0)],
    ] {
        let mut ch = CurveTrack::default();
        for (t, v) in vals {
            ch.insert_key(CurveKey::new(Tick(t), v, KeyTangent::default()))
                .unwrap();
        }
        rgba_tracks.push(
            doc.add_track(Some(color_grp), TrackKind::Curve(ch))
                .unwrap(),
        );
    }
    doc.add_channel_group(ChannelGroup::ColorRgba([
        rgba_tracks[0],
        rgba_tracks[1],
        rgba_tracks[2],
        rgba_tracks[3],
    ]))
    .unwrap();

    // 3. Discrete Enum track with PayloadMeta labels & colors.
    let mut disc = DiscreteTrack::default();
    disc.set_kind(DiscreteKind::Enum);
    disc.insert_key(Tick(50), PayloadId(1)).unwrap();
    disc.insert_key(Tick(250), PayloadId(2)).unwrap();
    let disc_track = doc.add_track(None, TrackKind::Discrete(disc)).unwrap();
    doc.upsert_payload_meta(
        PayloadMetaKey::Track(disc_track, PayloadId(1)),
        PayloadMeta {
            label: "Idle".into(),
            color_token: 0,
        },
    )
    .unwrap();
    doc.upsert_payload_meta(
        PayloadMetaKey::Track(disc_track, PayloadId(2)),
        PayloadMeta {
            label: "Run".into(),
            color_token: 2,
        },
    )
    .unwrap();

    // 4. Quat track with both Slerp auto-aligned and CubicHermite warning ±q flips.
    let mut quat = QuatTrack::default();
    quat.insert_key(Tick(80), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
        .unwrap();
    quat.insert_key(Tick(220), [0.0, 0.0, 0.0, -1.0], QuatInterp::CubicHermite)
        .unwrap();
    quat.insert_key(Tick(380), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
        .unwrap();
    let quat_track = doc.add_track(None, TrackKind::Quat(quat)).unwrap();

    // 5. Ruler-pinned range MarkerTrack.
    let marker_track = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    doc.set_track_properties(
        marker_track,
        TrackProperties {
            name: "Sections".into(),
            flags: TrackFlags::RULER_PINNED,
            ..Default::default()
        },
    )
    .unwrap();
    let mut m = Marker::new(
        TickRange::try_new(Tick(60), Tick(240)).unwrap(),
        PayloadId(50),
        "Act I".into(),
    );
    m.color_token = 3;
    let marker_id = doc.add_marker(marker_track, m).unwrap();

    // 6. Warped Clip with TimeWarp overlay curve.
    let mut warp_curve = CurveTrack::default();
    warp_curve
        .insert_key(CurveKey::new(Tick(0), 0.0, KeyTangent::default()))
        .unwrap();
    warp_curve
        .insert_key(CurveKey::new(Tick(150), 220.0, KeyTangent::default()))
        .unwrap();
    warp_curve
        .insert_key(CurveKey::new(Tick(300), 300.0, KeyTangent::default()))
        .unwrap();
    let warp_track = doc.add_track(None, TrackKind::Curve(warp_curve)).unwrap();
    let clip_track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut warped_clip = clip(100, 300, 0, 99);
    warped_clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp_track));
    let clip_id = doc.add_clip(clip_track, warped_clip).unwrap();

    let vp = Viewport2D {
        mode: ViewMode::Split {
            split_ratio: 0.50,
            y_mode: YAxisMode::Raw,
        },
        time_min: TickReal::ZERO,
        time_spanned: 600.0,
        value_min: -1.5,
        value_max: 2.0,
        canvas_px: (700.0, 560.0),
        extrapolation_visibility: ExtrapolationVisibility::Always,
        quat_graph_mode: QuatGraphMode::ComponentsXyzw,
        ..Default::default()
    };
    let mut ws = DopesheetWorkspace::from_doc(doc, vp).unwrap();
    ws.session_mut().collapsed_tracks.push(color_grp);
    ws.session_mut().show_clip_warp_overlay = true;
    ws.session_mut().selection.keys = vec![(curve_track, kids[0]), (curve_track, kids[1])];
    ws.session_mut()
        .set_context_range(Some(TickRange::try_new(Tick(100), Tick(400)).unwrap()));
    ws.capture_ghost_curves(&[curve_track]).unwrap();
    ws.session_mut().ghost_curves_visible = true;
    ws.toggle_pin_curve(curve_track);
    ws.set_curve_isolation(dopesheet::CurveIsolationMode::DimUnpinned);
    ws.rebuild_snapshot().unwrap();

    let mut snap = TimelineViewSnapshot::default();
    let collapsed_slice = [color_grp];
    let selected_keys_slice = [(curve_track, kids[0])];
    let pinned_slice = [curve_track];
    let overlay = ViewOverlayInput {
        collapsed_tracks: &collapsed_slice,
        selected_keys: &selected_keys_slice,
        show_clip_warp_overlay: true,
        context_range: Some(TickRange::try_new(Tick(100), Tick(400)).unwrap()),
        pinned_curves: &pinned_slice,
        curve_isolation: dopesheet::CurveIsolationMode::DimUnpinned,
        hovered: Some(HoverTarget::MarkerEdge {
            track_id: marker_track,
            marker_id,
            is_end: true,
        }),
        ..Default::default()
    };
    build_view_snapshot(
        ws.doc_mut(),
        dopesheet::ReadView::Committed,
        &vp,
        &overlay,
        &mut snap,
    )
    .unwrap();
    // Mirror ghost curves + synthetic razor guide + media bounds onto the snapshot.
    snap.ghost_curve_segments = ws.snapshot().ghost_curve_segments.clone();
    snap.ghost_polyline_points = ws.snapshot().ghost_polyline_points.clone();
    snap.clip_media_bounds_px = Some((80.0, 520.0));
    snap.interaction.razor_guide = Some(VisibleRazorGuide {
        tick: Tick(200),
        x_px: 233.0,
        y_top: 28.0,
        y_bottom: 280.0,
        all_tracks: false,
        track_id: Some(clip_track),
        clip_id: Some(clip_id),
        allowed: true,
    });

    assert!(
        !snap.color_ramp_strips.is_empty(),
        "color ramp strip projected"
    );
    assert!(
        !snap.discrete_spans.is_empty(),
        "discrete state bands projected"
    );
    assert!(
        !snap.quat_discontinuities.is_empty(),
        "quat ±q seams projected"
    );
    assert!(
        !snap.ruler_markers.is_empty(),
        "ruler-pinned markers projected"
    );
    assert!(
        !snap.clip_warp_points.is_empty(),
        "clip warp overlay projected"
    );
    assert!(
        snap.context_range_x_px.is_some(),
        "context curtains projected"
    );
    assert!(
        !snap.ghost_curve_segments.is_empty(),
        "ghost curves projected"
    );
    assert!(
        snap.curve_flags
            .iter()
            .any(|f| f.contains(CurveVisualFlags::PINNED)),
        "pinned curve flag set"
    );
    assert!(
        snap.curve_flags
            .iter()
            .any(|f| f.contains(CurveVisualFlags::ISOLATION_DIMMED)),
        "isolation dimmed curve flag set"
    );

    let theme = TimelineTheme::dark_studio();
    let mut imgui = Headless::new();
    let verts = vertices(&mut imgui, |ui, draw| {
        let canvas = Canvas {
            draw,
            origin: [0.0; 2],
            theme: &theme,
        };
        // Strict 0 B invariant on curves() including ghost curves, extrapolated dashed curves, and quat series!
        let alloc = allocation_counter::measure(|| canvas.curves(&snap));
        assert_eq!(alloc.bytes_total, 0, "v0.8 curves() must allocate 0 B");
        canvas.render(ui, &vp, ws.doc(), &snap, None, None);
    });

    let has_color = |c: Color| verts.iter().any(|&(col, _)| col == bits(c));
    assert!(has_color(theme.key_breakdown), "Breakdown keyframe color");
    assert!(has_color(theme.key_extreme), "Extreme keyframe color");
    assert!(has_color(theme.key_jitter), "Jitter keyframe color");
    assert!(
        has_color(theme.key_moving_hold),
        "MovingHold keyframe color"
    );
    assert!(has_color(theme.ghost_curve), "Ghost reference curve color");
    assert!(has_color(theme.razor_line), "Allowed razor guide line");
    assert!(
        has_color(theme.quat_seam_warn),
        "Quat CubicHermite ±q warning"
    );
    assert!(has_color(theme.quat_seam_info), "Quat Slerp ±q info");
    assert!(
        has_color(theme.subseq_curtain),
        "SubSequence context curtains"
    );
    assert!(has_color(theme.clip_media_wall), "Clip media handle rails");
    assert!(has_color(theme.retime), "Clip TimeWarp overlay polyline");
    assert!(
        has_color(theme.marker_color(3)),
        "Ruler/Range marker palette color_token"
    );

    // Blocked razor guide switches to razor_blocked color.
    snap.interaction.razor_guide.as_mut().unwrap().allowed = false;
    let blocked_verts = vertices(&mut imgui, |ui, draw| {
        render_snapshot_to_draw_list(ui, draw, [0.0; 2], &vp, ws.doc(), &snap, &theme);
    });
    assert!(
        blocked_verts
            .iter()
            .any(|&(col, _)| col == bits(theme.razor_blocked)),
        "Blocked razor guide must use razor_blocked color"
    );
    let _ = quat_track;
}

#[test]
fn viewport_range_bars_drag_double_click_escape_and_normalized_guard() {
    let (mut ws, _, _, _, _) = authored_keys();
    ws.set_view_mode(ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    })
    .unwrap();
    ws.mutate_viewport(|v| {
        v.time_min = Tick(10).into();
        v.time_spanned = 120.0;
        v.value_min = 0.2;
        v.value_max = 0.8;
    })
    .unwrap();
    let mut bars = crate::ViewportRangeBars::new();
    let theme = TimelineTheme::dark_studio();
    let mut imgui = Headless::new();
    let mut time_origin = [0.0; 2];
    let mut val_origin = [0.0; 2];
    imgui.frame(|ui| {
        time_origin = ui.cursor_screen_pos();
        bars.show_time_bar_workspace(ui, "tbar", &mut ws, 400.0, &theme)
            .unwrap();
        val_origin = ui.cursor_screen_pos();
        bars.show_value_bar_workspace(ui, "vbar", &mut ws, 200.0, &theme)
            .unwrap();
    });

    // Drag time bar thumb then press Escape to cancel and restore original time window.
    let orig_min = ws.session().viewport.time_min;
    let orig_span = ws.session().viewport.time_spanned;
    let geom = bars
        .controller()
        .time_bar_geometry(
            ws.session(),
            ws.doc(),
            dopesheet::RangeBarConfig {
                track_px: 400.0,
                min_thumb_px: 18.0,
                handle_hit_px: 6.0,
            },
        )
        .unwrap();
    let mid_x = time_origin[0] + geom.thumb_start_px.midpoint(geom.thumb_end_px);
    let mid_y = time_origin[1] + 7.0;
    imgui.mouse([mid_x, mid_y]);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        bars.show_time_bar_workspace(ui, "tbar", &mut ws, 400.0, &theme)
            .unwrap();
    });
    assert!(bars.is_dragging());
    imgui.mouse([mid_x + 60.0, mid_y]);
    imgui.frame(|ui| {
        assert!(
            bars.show_time_bar_workspace(ui, "tbar", &mut ws, 400.0, &theme)
                .unwrap()
        );
    });
    assert_ne!(ws.session().viewport.time_min, orig_min);
    imgui.context.io_mut().add_key_event(Key::Escape, true);
    imgui.frame(|ui| {
        assert!(
            bars.show_time_bar_workspace(ui, "tbar", &mut ws, 400.0, &theme)
                .unwrap()
        );
    });
    imgui.context.io_mut().add_key_event(Key::Escape, false);
    imgui.button(MouseButton::Left, false);
    assert!(!bars.is_dragging());
    assert_eq!(ws.session().viewport.time_min, orig_min);
    assert!((ws.session().viewport.time_spanned - orig_span).abs() < 1e-6);

    // Value bar becomes non-interactive in YAxisMode::Normalized.
    assert!(
        bars.controller()
            .value_bar_interactive(ws.session(), ws.doc())
    );
    ws.set_view_mode(ViewMode::GraphEditor {
        y_mode: YAxisMode::Normalized,
    })
    .unwrap();
    assert!(
        !bars
            .controller()
            .value_bar_interactive(ws.session(), ws.doc())
    );
    let vmin = ws.session().viewport.value_min;
    imgui.mouse([val_origin[0] + 7.0, val_origin[1] + 40.0]);
    imgui.button(MouseButton::Left, true);
    imgui.frame(|ui| {
        bars.show_time_bar_workspace(ui, "tbar", &mut ws, 400.0, &theme)
            .unwrap();
        assert!(
            !bars
                .show_value_bar_workspace(ui, "vbar", &mut ws, 200.0, &theme)
                .unwrap()
        );
    });
    imgui.button(MouseButton::Left, false);
    assert_eq!(ws.session().viewport.value_min, vmin);
}

#[test]
fn outliner_inline_rename_filter_chips_focus_ring_and_curve_pin() {
    use dopesheet::studio::{FocusOwner, StudioRegion};

    let (mut ws, _group, track, _, _) = authored_keys();
    ws.doc_mut()
        .set_track_properties(
            track,
            TrackProperties {
                name: "Arm.RotX".into(),
                ..Default::default()
            },
        )
        .unwrap();
    ws.session_mut().selection.tracks = vec![track];

    let mut widget = TimelineWidget::new();
    let config = TimelineWidgetConfig::default();
    let mut imgui = Headless::new();
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });

    // Tab advances StudioFocusRing across panels cleanly.
    assert_eq!(widget.focus_ring().active, StudioRegion::TimelineCanvas);
    imgui.context.io_mut().add_key_event(Key::Tab, true);
    imgui.frame(|ui| {
        let out = widget.show(ui, "timeline", &mut ws, &config).unwrap();
        assert_eq!(out.focused_region, StudioRegion::Inspector);
    });
    imgui.context.io_mut().add_key_event(Key::Tab, false);

    // F2 begins inline rename, claiming FocusOwner::InlineRename; Enter commits plan_rename_track.
    assert!(widget.begin_inline_rename(ws.doc(), track));
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
        assert_eq!(widget.focus_owner(), FocusOwner::InlineRename);
    });
    // Type suffix and press Enter (one event per frame to respect ImGui's input queue).
    for ch in ['_', '2'] {
        imgui.context.io_mut().add_input_character(ch);
        imgui.frame(|ui| {
            widget.show(ui, "timeline", &mut ws, &config).unwrap();
        });
    }
    imgui.context.io_mut().add_key_event(Key::Enter, true);
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    imgui.context.io_mut().add_key_event(Key::Enter, false);
    assert!(!widget.inline_rename().is_active());
    assert_ne!(ws.doc().track(track).unwrap().properties().name, "Arm.RotX");
    assert_eq!(ws.history().undo_len(), 1);
    ws.undo().unwrap().unwrap();
    assert_eq!(ws.doc().track(track).unwrap().properties().name, "Arm.RotX");

    // Structured FilterChipState with name_query produces name_match highlight without panicking.
    let mut chips = dopesheet::studio::FilterChipState {
        name_query: "Rot".into(),
        ..Default::default()
    };
    chips.toggle_kind(dopesheet::view::TrackKindFilter::CURVE);
    ws.set_track_filter(chips.to_filter()).unwrap();
    imgui.frame(|ui| {
        widget.show(ui, "timeline", &mut ws, &config).unwrap();
    });
    let row = ws
        .snapshot()
        .visible_rows
        .iter()
        .find(|r| r.track_id == track)
        .unwrap();
    assert!(row.name_match.is_some());
}

#[test]
fn v08_inspector_compound_single_undo_quat_discrete_and_breadcrumb_sequence() {
    use dopesheet::curve::QuatInterp;
    use dopesheet::model::{DiscreteKind, DiscreteTrack, PayloadMeta, PayloadMetaKey, QuatTrack};
    use dopesheet::{CommitPolicy, SequenceWorkspace};

    let mut doc = TimelineDoc::new(DocId(810));
    let mut ch_tracks = Vec::new();
    for v in [0.2, 0.4, 0.6, 1.0] {
        let mut c = CurveTrack::default();
        c.insert_key(CurveKey::new(Tick(100), v, KeyTangent::default()))
            .unwrap();
        ch_tracks.push(doc.add_track(None, TrackKind::Curve(c)).unwrap());
    }
    doc.add_channel_group(ChannelGroup::ColorRgba([
        ch_tracks[0],
        ch_tracks[1],
        ch_tracks[2],
        ch_tracks[3],
    ]))
    .unwrap();

    let mut quat = QuatTrack::default();
    quat.insert_key(Tick(0), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
        .unwrap();
    quat.insert_key(Tick(100), [0.0, 0.0, 0.0, -1.0], QuatInterp::Slerp)
        .unwrap();
    let quat_track = doc.add_track(None, TrackKind::Quat(quat)).unwrap();

    let mut disc = DiscreteTrack::default();
    disc.set_kind(DiscreteKind::Bool);
    disc.insert_key(Tick(0), PayloadId(1)).unwrap();
    let disc_track = doc.add_track(None, TrackKind::Discrete(disc)).unwrap();
    doc.upsert_payload_meta(
        PayloadMetaKey::Track(disc_track, PayloadId(1)),
        PayloadMeta {
            label: "ON".into(),
            color_token: 1,
        },
    )
    .unwrap();

    let mut ws = DopesheetWorkspace::from_doc(doc, Viewport2D::default()).unwrap();
    ws.session_mut().selection.tracks = vec![ch_tracks[0]];

    // Compound commit via CompoundEditSession produces exactly 1 Undo entry for all 4 channels.
    let snap = dopesheet::studio::InspectorModel::inspect_compound(
        ws.doc(),
        &ws.session().selection,
        Tick(100),
    )
    .unwrap();
    assert!(snap.is_color_rgba);
    assert!(
        TimelineInspector::commit_compound_edit(
            &mut ws.editor(),
            &snap,
            &[1.5, 0.8, 0.1, 0.9],
            0b1111,
            "Edit color",
        )
        .unwrap()
    );
    assert_eq!(ws.history().undo_len(), 1);
    assert!((ws.doc().curve_track(ch_tracks[0]).unwrap().values()[0] - 1.5).abs() < 1e-9);
    ws.undo().unwrap().unwrap();
    assert!((ws.doc().curve_track(ch_tracks[0]).unwrap().values()[0] - 0.2).abs() < 1e-9);

    // Works cleanly under CommitPolicy::External too (stages 1 PendingTransaction, no stale lease).
    ws.set_commit_policy(CommitPolicy::External);
    let snap2 = dopesheet::studio::InspectorModel::inspect_compound(
        ws.doc(),
        &ws.session().selection,
        Tick(100),
    )
    .unwrap();
    assert!(
        !TimelineInspector::commit_compound_edit(
            &mut ws.editor(),
            &snap2,
            &[0.9, 0.3, 0.2, 1.0],
            0b0111,
            "Edit color external",
        )
        .unwrap()
    );
    assert!(ws.pending_transaction().is_some());
    assert!(ws.doc().active_preview_stamp().is_some());
    assert_eq!(
        ws.pending_transaction()
            .unwrap()
            .preview_stamp()
            .map(|stamp| (stamp.lease, stamp.preview_seq)),
        ws.doc().active_preview_stamp()
    );
    ws.accept_pending().unwrap().unwrap();
    assert!(ws.doc().active_preview_stamp().is_none());
    assert!((ws.doc().curve_track(ch_tracks[0]).unwrap().values()[0] - 0.9).abs() < 1e-9);
    ws.set_commit_policy(CommitPolicy::Immediate);

    // Inspector renders Compound, Quat, and Discrete sections cleanly in headless ImGui.
    let mut inspector = TimelineInspector::new();
    let mut imgui = Headless::new();
    for tid in [ch_tracks[0], quat_track, disc_track] {
        ws.session_mut().selection.tracks = vec![tid];
        imgui.frame(|ui| {
            let _ = inspector.show(ui, "v08-insp", &mut ws).unwrap();
        });
    }

    // SequenceWorkspace + BreadcrumbBar drill-in and pop-out integration.
    let mut root_doc = TimelineDoc::new(DocId(900));
    let clip_track = root_doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let sub_clip = root_doc.add_clip(clip_track, clip(0, 500, 0, 777)).unwrap();
    let mut seq = SequenceWorkspace::with_name(root_doc, "Root", Viewport2D::default()).unwrap();
    let child_doc = TimelineDoc::new(DocId(901));
    let child_id = seq
        .add_document_named(child_doc, "Nested Shot", Viewport2D::default())
        .unwrap();
    seq.register_subsequence_binding(PayloadId(777), child_id);
    let root_pane = seq.active_primary_pane().unwrap();
    seq.drill_into_clip(root_pane, clip_track, sub_clip)
        .unwrap();
    assert_eq!(seq.depth(), 1);
    assert_eq!(seq.active_doc_id(), child_id);

    let mut widget = TimelineWidget::new();
    let mut out = crate::TimelineWidgetOutput::default();
    imgui.frame(|ui| {
        widget
            .show_sequence_with_painter_into(
                ui,
                "seq",
                &mut seq,
                &TimelineWidgetConfig::default(),
                None,
                &mut out,
            )
            .unwrap();
    });
    assert!(widget.focus_ring().has_breadcrumb);
    assert_eq!(seq.pop_to_depth(0).unwrap(), 1);
    assert_eq!(seq.active_doc_id(), DocId(900));
}
