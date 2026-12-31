use super::*;
use crate::draw::Canvas;
use crate::theme::alpha;
use crate::{TimelineTheme, render_snapshot_to_draw_list};
use dopesheet::view::{
    DenseCurveOutput, HoverTarget, TangentSide, TimelineViewSnapshot, ViewMode, ViewOverlayInput,
    YAxisMode, build_view_snapshot,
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
            color == bits(theme.playhead) && (vx - x).abs() < 1.0 && (vy - (y - 3.5)).abs() < 1.0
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
            assert!(near_key(theme.text));
            assert_eq!(near_key(theme.playhead), selected);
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
        let selected = |over| if over { theme.text } else { theme.playhead };
        let key = snapshot.dopesheet_keys[0];
        assert!(near(
            selected(matches!(hovered, Some(HoverTarget::Key { .. }))),
            key.x_px,
            key.row_y_px - 4.4
        ));
        let row = snapshot.visible_rows[1];
        assert!(near(theme.selected_row, 0.0, row.row_y_px));
        assert_eq!(
            near(alpha(theme.text, 0.08), 0.0, row.row_y_px),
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
                c == bits(theme.snap) && (vx - x).abs() < 6.0 && (vy - y).abs() < 6.0
            });
            assert_eq!(highlighted, side == handle.side);
        }
    }
}
