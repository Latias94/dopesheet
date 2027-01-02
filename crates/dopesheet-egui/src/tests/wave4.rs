use super::*;
use crate::{PlaybackDrive, render_snapshot_to_painter};
use dopesheet::model::preview::ReadView;
use dopesheet::view::{
    DenseCurveOutput, HoverTarget, TimelineViewSnapshot, ViewOverlayInput, build_view_snapshot,
};
use dopesheet::{CommitPolicy, HistoryPolicy};

#[test]
fn host_clock_and_show_into_keep_seek_bursts_across_layout_retries() {
    let mut ws = DopesheetWorkspace::new(DocId(401), viewport());
    let mut widget = TimelineWidget::new();
    widget.config.playback_drive = PlaybackDrive::Host;
    let mut harness = Headless::new(vec2(1024., 480.));
    let mut out = TimelineWidgetOutput::default();
    out.playback_intervals.reserve(32);
    let capacity = out.playback_intervals.capacity();
    ws.editor().play();
    ws.step_playback(0.125).unwrap();
    let clock = ws.playback();
    harness.panel(vec![], Modifiers::NONE, |ui| {
        widget.show_into(ui, &mut ws, &mut out).unwrap();
        assert_eq!(ws.playback(), clock);
        assert!(out.needs_tick && out.playback_intervals.is_empty());
    });
    let canvas = out.canvas_rect.unwrap();
    let point = |x| canvas.min + vec2(x, 6.);
    let mut events = press(point(30.), PointerButton::Primary, true, Modifiers::NONE);
    events.extend((1..=6).map(|i| Event::PointerMoved(point(30. + i as f32 * 30.))));
    events.extend(press(
        point(240.),
        PointerButton::Primary,
        false,
        Modifiers::NONE,
    ));
    let mut intervals = Vec::new();
    let frame = harness.panel(events, Modifiers::NONE, |ui| {
        widget.show_into(ui, &mut ws, &mut out).unwrap();
        assert_eq!(capacity, out.playback_intervals.capacity());
        assert!(out.playback_intervals.len() > 2);
        if intervals.is_empty() {
            intervals.extend_from_slice(&out.playback_intervals);
            ui.ctx().request_discard("Replay the same seek burst");
        } else {
            assert_eq!(out.playback_intervals.as_slice(), intervals);
        }
    });
    assert_eq!(frame.platform_output.num_completed_passes, 2);
    let alloc = allocation_counter::measure(|| {
        for _ in 0..32 {
            out.clear();
            assert!(out.changes.is_empty() && out.canvas_rect.is_none());
            assert!(out.playback_interval.is_none() && out.playback_intervals.is_empty());
            out.playback_intervals.extend(intervals.iter().copied());
        }
    });
    assert_eq!(alloc.bytes_total, 0);
    harness.panel(vec![], Modifiers::NONE, |ui| {
        widget.show_into(ui, &mut ws, &mut out).unwrap();
        assert!(out.playback_intervals.is_empty());
        assert_eq!(capacity, out.playback_intervals.capacity());
    });
}

#[test]
fn failed_first_pass_does_not_replay_previous_frame_commit_or_playback() {
    let (mut ws, track, key, ..) = mixed_rows();
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(1024., 480.));
    let canvas = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE)
        .1
        .canvas_rect
        .unwrap();
    let from = key_point(&ws, canvas, track, key);
    let to = from + vec2(80., 0.);
    ws.session_mut().snap_config.enabled_time = false;
    for events in [
        press(from, PointerButton::Primary, true, Modifiers::NONE),
        vec![Event::PointerMoved(to)],
    ] {
        widget_frame(&mut harness, &mut widget, &mut ws, events, Modifiers::NONE);
    }
    ws.editor().play();
    let published = widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        press(to, PointerButton::Primary, false, Modifiers::NONE),
        Modifiers::NONE,
    )
    .1;
    assert!(published.committed.is_some() && published.playback_interval.is_some());
    widget.config.playback_drive = PlaybackDrive::Host;
    let span = ws.session().viewport.time_spanned;
    let mut first = true;
    let frame = harness.panel(vec![], Modifiers::NONE, |ui| {
        if first {
            first = false;
            ws.session_mut().viewport.time_spanned = f64::NAN;
            assert!(widget.show(ui, &mut ws).is_err());
            ws.session_mut().viewport.time_spanned = span;
            ui.ctx()
                .request_discard("Retry after restoring the viewport");
        } else {
            let out = widget.show(ui, &mut ws).unwrap();
            assert!(out.committed.is_none() && !out.changes.document_changed);
            assert!(out.playback_interval.is_none() && out.playback_intervals.is_empty());
        }
    });
    assert_eq!(frame.platform_output.num_completed_passes, 2);
}

#[test]
fn external_approval_preserves_live_release_until_host_decision() {
    let (mut ws, track, key, ..) = mixed_rows();
    ws.set_commit_policy(CommitPolicy::External);
    ws.set_history_policy(HistoryPolicy::External);
    ws.session_mut().snap_config.enabled_time = false;
    let mut harness = Headless::new(vec2(1024., 480.));
    let mut widget = TimelineWidget::new();
    let mut frame = |widget: &mut TimelineWidget, ws: &mut DopesheetWorkspace, events| {
        widget_frame(&mut harness, widget, ws, events, Modifiers::NONE).1
    };
    let canvas = frame(&mut widget, &mut ws, vec![]).canvas_rect.unwrap();
    let from = key_point(&ws, canvas, track, key);
    let to = from + vec2(80., 0.);
    let stamp = ws.stamp();
    frame(
        &mut widget,
        &mut ws,
        press(from, PointerButton::Primary, true, Modifiers::NONE),
    );
    frame(&mut widget, &mut ws, vec![Event::PointerMoved(to)]);
    let mut release = press(to, PointerButton::Primary, false, Modifiers::NONE);
    release.push(key_event(Key::Delete, Modifiers::NONE));
    for events in [release, vec![key_event(Key::Delete, Modifiers::NONE)]] {
        let out = frame(&mut widget, &mut ws, events);
        assert!(out.pending_transaction && out.committed.is_none());
        assert!(!out.changes.document_changed);
        assert_eq!(ws.stamp(), stamp);
        assert!(ws.pending_transaction().unwrap().preview_stamp().is_some());
    }
    widget.cancel_input(&mut ws).unwrap();
    let published = ws.accept_pending().unwrap().unwrap();
    assert_ne!(ws.stamp(), stamp);
    assert!(published.undo.is_some() && !ws.can_undo());
    assert!(!frame(&mut widget, &mut ws, vec![]).pending_transaction);
    let mut history = TimelineHistoryPanel::new();
    let output = harness.panel(vec![], Modifiers::NONE, |ui| {
        assert!(!history.show(ui, &mut ws).unwrap());
    });
    text_rect(&output, "History is managed by the host");
}

fn paint(ws: &DopesheetWorkspace, snapshot: &TimelineViewSnapshot) -> FullOutput {
    let mut harness = Headless::new(vec2(1200., 600.));
    let view = &ws.session().viewport;
    let (w, h) = view.canvas_px;
    harness.frame(vec![], Modifiers::NONE, |ui| {
        render_snapshot_to_painter(
            ui.painter(),
            Rect::from_min_size(Pos2::ZERO, vec2(w, h)),
            ws.doc(),
            view,
            snapshot,
            &TimelineTheme::default(),
        );
    })
}

fn meshes(output: &FullOutput) -> impl Iterator<Item = &egui::Mesh> {
    output.shapes.iter().filter_map(|shape| match &shape.shape {
        Shape::Mesh(mesh) => Some(mesh.as_ref()),
        _ => None,
    })
}

#[test]
fn one_diamond_mesh_uses_flat_selection_and_hover_indices() {
    let mut doc = TimelineDoc::new(DocId(402));
    let samples: Vec<_> = (1..100).map(|i| (i * 10, 0.5)).collect();
    let (track_id, keys) = test_curve(&mut doc, None, "Keys", &samples);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    let mut snapshot = TimelineViewSnapshot::default();
    let overlay = ViewOverlayInput {
        selected_keys: &[(track_id, keys[1])],
        hovered: Some(HoverTarget::Key {
            track_id,
            key_id: keys[2],
        }),
        ..Default::default()
    };
    build_view_snapshot(
        ws.doc_mut(),
        ReadView::Committed,
        &viewport(),
        &overlay,
        &mut snapshot,
    )
    .unwrap();
    let output = paint(&ws, &snapshot);
    let mut batches = meshes(&output);
    let mesh = batches.next().unwrap();
    assert!(mesh.is_valid() && batches.next().is_none());
    assert_eq!(snapshot.dopesheet_keys.len(), keys.len());
    let theme = TimelineTheme::default();
    for (i, key) in snapshot.dopesheet_keys.iter().enumerate() {
        let color = match i {
            1 => theme.selection,
            2 => theme.hover_accent,
            _ => theme.curve(track_id.index()),
        };
        assert!(mesh.vertices.iter().any(|v| v.color == color
            && (v.pos.x - key.x_px).abs() < 0.1
            && v.pos.y < key.row_y_px));
    }
}

#[test]
fn crossing_line_and_cubic_follow_snapshot_order_in_both_directions() {
    use dopesheet::view::{SegmentEndpoints, SegmentOriginFlags, VisibleCurveSegment};
    let (_, track_id, ..) = mixed_rows();
    let mut harness = Headless::new(vec2(300., 300.));
    let mut snapshot = TimelineViewSnapshot::default();
    snapshot.curve_segments.push(VisibleCurveSegment::Line {
        track_id,
        color_token: 0,
        p0: [40., 60.],
        p1: [240., 260.],
        endpoints: SegmentEndpoints::default(),
        origin: SegmentOriginFlags::default(),
    });
    snapshot
        .curve_segments
        .push(VisibleCurveSegment::CubicBezier {
            track_id,
            color_token: 1,
            p0: [40., 260.],
            p1: [140., 260.],
            p2: [140., 60.],
            p3: [240., 60.],
            endpoints: SegmentEndpoints::default(),
            origin: SegmentOriginFlags::default(),
        });
    let theme = TimelineTheme::default();
    for expected in [[0, 1], [1, 0]] {
        let output = harness.frame(vec![], Modifiers::NONE, |ui| {
            crate::draw::Canvas {
                painter: ui.painter(),
                origin: Pos2::ZERO,
                theme: &theme,
            }
            .curves(&snapshot);
        });
        let order: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                Shape::Mesh(mesh) if mesh.vertices.iter().any(|v| v.color == theme.curve(0)) => {
                    Some(0)
                }
                Shape::CubicBezier(curve) => {
                    assert_eq!(
                        curve.stroke.color,
                        egui::epaint::ColorMode::Solid(theme.curve(1))
                    );
                    Some(1)
                }
                _ => None,
            })
            .collect();
        assert_eq!(order, expected);
        snapshot.curve_segments.reverse();
    }
}

#[test]
fn envelopes_batch_flat_and_varying_spans_with_optional_strips() {
    let mut doc = TimelineDoc::new(DocId(403));
    let samples: Vec<_> = (0..=1000)
        .map(|i| (i, if i == 500 { 0.9 } else { 0.1 }))
        .collect();
    let (track, keys) = test_curve(&mut doc, None, "Dense", &samples);
    let mut ws = DopesheetWorkspace::from_doc(
        doc,
        Viewport2D {
            canvas_px: (64., 240.),
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            value_min: 0.,
            value_max: 1.,
            ..viewport()
        },
    )
    .unwrap();
    ws.session_mut().selection.keys.push((track, keys[500]));
    for mode in [DenseCurveOutput::Envelope, DenseCurveOutput::Both] {
        ws.session_mut().viewport.dense_curve_output = mode;
        ws.rebuild_snapshot().unwrap();
        let snapshot = ws.snapshot();
        assert_eq!(snapshot.interaction.dense_graph_keys.len(), 1);
        let spans = snapshot.m4_spans_for(0);
        assert!(spans.len() > 1);
        let output = paint(&ws, snapshot);
        let mut batches = meshes(&output);
        let mesh = batches.next().unwrap();
        assert!(mesh.is_valid());
        assert_eq!(
            mesh.indices.len() > spans.len() * 6,
            mode == DenseCurveOutput::Both
        );
        assert!(mesh.vertices.len() >= spans.len() * 4);
        assert!(mesh.indices.len() >= spans.len() * 6);
        for (span, vertices) in spans.iter().zip(mesh.vertices.as_chunks::<4>().0) {
            let rect = Rect::from_points(&vertices.map(|v| v.pos));
            assert_eq!((rect.left(), rect.right()), (span.x0, span.x1));
            assert!(rect.height() >= 1. && rect.top() <= span.min_y && rect.bottom() >= span.max_y);
        }
        let controls = batches.next().unwrap();
        assert!(
            controls
                .vertices
                .iter()
                .any(|v| v.color == TimelineTheme::default().selection)
        );
    }
    let theme = TimelineTheme::default();
    let vp = ws.session().viewport;
    let mut snapshot = TimelineViewSnapshot::default();
    for selected in [false, true] {
        let key = (track, keys[500]);
        let overlay = ViewOverlayInput {
            selected_keys: if selected {
                std::slice::from_ref(&key)
            } else {
                &[]
            },
            hovered: Some(HoverTarget::Key {
                track_id: track,
                key_id: key.1,
            }),
            ..Default::default()
        };
        build_view_snapshot(
            ws.doc_mut(),
            ReadView::Committed,
            &vp,
            &overlay,
            &mut snapshot,
        )
        .unwrap();
        let output = paint(&ws, &snapshot);
        let controls = meshes(&output).last().unwrap();
        assert!(
            controls
                .vertices
                .iter()
                .any(|v| v.color == theme.hover_accent)
        );
        assert_eq!(
            controls.vertices.iter().any(|v| v.color == theme.selection),
            selected
        );
    }
}

#[test]
fn row_marker_and_clip_feedback_follow_the_exact_hover_target() {
    let (mut ws, track, _, clip_id, marker_id) = mixed_rows();
    let theme = TimelineTheme::default();
    let view = ws.session().viewport;
    let mut snapshot = TimelineViewSnapshot::default();
    let overlay = ViewOverlayInput {
        selected_tracks: &[track],
        selected_clips: &[clip_id],
        selected_markers: &[marker_id],
        ..Default::default()
    };
    build_view_snapshot(
        ws.doc_mut(),
        ReadView::Committed,
        &view,
        &overlay,
        &mut snapshot,
    )
    .unwrap();
    let clip = snapshot.clips[0];
    let marker = snapshot.markers[0];
    let row = snapshot.visible_rows[1];
    let row_fill = |output: &FullOutput| {
        output
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                Shape::Rect(r)
                    if r.rect.top() == row.row_y_px && r.rect.width() == view.canvas_px.0 =>
                {
                    Some(r.fill)
                }
                _ => None,
            })
            .unwrap()
    };
    let has_outline = |output: &FullOutput, color| {
        output.shapes.iter().any(|s| matches!(&s.shape,
        Shape::Rect(r) if r.rect.left() == clip.x0 && r.rect.right() == clip.x1 && r.stroke.color == color))
    };
    let flag_color = |output: &FullOutput, color| {
        meshes(output).any(|mesh| {
            mesh.vertices
                .iter()
                .any(|v| v.color == color && v.pos.y > marker.row_y)
        })
    };
    let output = paint(&ws, &snapshot);
    assert_eq!(row_fill(&output), theme.selected_row);
    assert!(has_outline(&output, theme.selection));
    assert!(flag_color(&output, theme.selection));
    snapshot.interaction.hovered = Some(HoverTarget::Row { track_id: track });
    assert_ne!(row_fill(&paint(&ws, &snapshot)), theme.selected_row);
    snapshot.interaction.hovered = Some(HoverTarget::Marker {
        track_id: marker.track_id,
        marker_id,
    });
    assert!(flag_color(&paint(&ws, &snapshot), theme.hover_accent));
    snapshot.interaction.hovered = Some(HoverTarget::ClipBody {
        track_id: clip.track_id,
        clip_id,
    });
    assert!(has_outline(&paint(&ws, &snapshot), theme.hover_accent));
    for is_end in [false, true] {
        snapshot.interaction.hovered = Some(HoverTarget::ClipEdge {
            track_id: clip.track_id,
            clip_id,
            is_end,
        });
        let output = paint(&ws, &snapshot);
        let edges: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                Shape::LineSegment { points, stroke }
                    if stroke.width == 4. && stroke.color == theme.hover_accent =>
                {
                    Some(points[0].x)
                }
                _ => None,
            })
            .collect();
        assert_eq!(edges, [if is_end { clip.x1 } else { clip.x0 }]);
    }
}

#[test]
fn tangent_highlight_is_side_specific() {
    use dopesheet::view::TangentSide;
    let mut curve = CurveTrack::default();
    for tick in [100, 500, 900] {
        curve
            .insert_key(CurveKey::new(
                Tick(tick),
                0.5,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    tangent_mode: TangentMode::Free,
                    in_dt: -100.,
                    out_dt: 100.,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
    }
    let key_id = curve.dense_to_key()[1];
    let mut doc = TimelineDoc::new(DocId(404));
    let track_id = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let view = Viewport2D {
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        },
        value_min: 0.,
        value_max: 1.,
        ..viewport()
    };
    let mut ws = DopesheetWorkspace::from_doc(doc, view).unwrap();
    let mut snapshot = TimelineViewSnapshot::default();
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
            ws.doc_mut(),
            ReadView::Committed,
            &view,
            &overlay,
            &mut snapshot,
        )
        .unwrap();
        let output = paint(&ws, &snapshot);
        let theme = TimelineTheme::default();
        assert_eq!(snapshot.interaction.tangent_handles.len(), 2);
        for handle in &snapshot.interaction.tangent_handles {
            let color = if side == handle.side {
                theme.hover_accent
            } else {
                theme.tangent_color(handle.tangent_mode)
            };
            assert!(output.shapes.iter().any(|s| matches!(&s.shape, Shape::Circle(c) if [c.center.x, c.center.y] == handle.handle_px && c.stroke.color == color)));
        }
    }
}

#[test]
fn inspector_reports_only_publication_and_keeps_pending_edit_for_review() {
    let (mut ws, track, key, ..) = mixed_rows();
    ws.set_commit_policy(CommitPolicy::External);
    ws.session_mut().selection.keys.push((track, key));
    let mut inspector = TimelineInspector::new();
    let mut ui = Headless::new(vec2(400., 350.));
    inspector_frame(&mut ui, &mut inspector, &mut ws, vec![], Modifiers::NONE);
    let frame = inspector_frame(&mut ui, &mut inspector, &mut ws, vec![], Modifiers::NONE);
    edit_text(
        &mut ui,
        &mut inspector,
        &mut ws,
        text_rect(&frame, "300").center(),
        &["450"],
    );
    let stamp = ws.stamp();
    for events in [vec![key_event(Key::Enter, Modifiers::NONE)], vec![]] {
        ui.panel(events, Modifiers::NONE, |ui| {
            assert!(!inspector.show(ui, &mut ws).unwrap());
        });
        assert!(ws.pending_transaction().is_some());
        assert_eq!(ws.stamp(), stamp);
    }
    ws.reject_pending().unwrap();
    assert_eq!(
        ws.doc().curve_track(track).unwrap().key(key).unwrap().tick,
        Tick(300)
    );
}
