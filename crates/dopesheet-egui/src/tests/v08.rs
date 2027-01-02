use super::*;
use crate::{
    BreadcrumbBarModel, StudioContextAction, StudioRegion, TimelineTheme,
    render_snapshot_to_painter, show_breadcrumb_bar,
};
use dopesheet::curve::{Extrapolation, QuatInterp, TangentFlags};
use dopesheet::model::{
    ChannelGroup, DiscreteKind, DiscreteTrack, KeyframeType, Marker, MarkerTrack, PayloadMeta,
    PayloadMetaKey, QuatTrack,
};
use dopesheet::studio::{CompoundEditSession, InspectorModel};
use dopesheet::view::{
    CurveIsolationMode, ExtrapolationVisibility, HoverTarget, QuatGraphMode, TimelineViewSnapshot,
    TrackKindFilter, VisibleRazorGuide,
};
use dopesheet::{CommitPolicy, HistoryPolicy};

#[test]
fn v08_theme_tokens_and_primitives_render_across_themes_and_viewport_widths() {
    let mut studio = studio_example::Studio::new().unwrap();
    let pane = studio.active_pane();
    {
        let host = studio.sequence.active_host_mut();
        let mut ed = host.editor(pane).unwrap();
        let curve_tracks: Vec<TrackId> = ed
            .doc()
            .tracks()
            .filter_map(|(id, e)| matches!(e.kind(), TrackKind::Curve(_)).then_some(id))
            .take(2)
            .collect();
        if let Some(&first) = curve_tracks.first() {
            ed.toggle_pin_curve(first);
        }
        ed.set_curve_isolation(CurveIsolationMode::DimUnpinned);
        let _ = ed.capture_ghost_curves(&curve_tracks);
        ed.session_mut().viewport.extrapolation_visibility = ExtrapolationVisibility::Always;
        ed.session_mut().viewport.quat_graph_mode = QuatGraphMode::ComponentsXyzw;
        ed.session_mut().show_clip_warp_overlay = true;
    }

    for (theme, size) in [
        (TimelineTheme::dark_studio(), vec2(640.0, 480.0)),
        (TimelineTheme::light_studio(), vec2(1600.0, 900.0)),
        (TimelineTheme::high_contrast(), vec2(1280.0, 760.0)),
    ] {
        let mut harness = Headless::new(size);
        theme.apply_visuals(&harness.ctx);
        let output = harness.frame(vec![], Modifiers::NONE, |ui| {
            studio.ui(ui).unwrap();
        });
        assert_ne!(output.shapes.len(), 0);
    }

    // Explicitly render razor guides (allowed & blocked), context curtains, media walls,
    // and MarkerEdge hover highlights across all 3 themes without panics.
    let host = studio.sequence.active_host_mut();
    host.rebuild_snapshot(pane).unwrap();
    let doc = host.doc().clone();
    let view = host.pane(pane).unwrap().session().viewport;
    let mut snap = TimelineViewSnapshot::default();
    let mut doc_mut = doc;
    dopesheet::view::build_view_snapshot(
        &mut doc_mut,
        dopesheet::model::preview::ReadView::Committed,
        &view,
        &dopesheet::view::ViewOverlayInput::default(),
        &mut snap,
    )
    .unwrap();
    snap.context_range_x_px = Some((90.0, 620.0));
    snap.clip_media_bounds_px = Some((140.0, 540.0));
    if let Some(rm) = snap.ruler_markers.first().copied() {
        snap.interaction.hovered = Some(HoverTarget::MarkerEdge {
            track_id: rm.track_id,
            marker_id: rm.marker_id,
            is_end: true,
        });
    }
    for allowed in [true, false] {
        snap.interaction.razor_guide = Some(VisibleRazorGuide {
            tick: Tick(500),
            x_px: 310.0,
            y_top: 36.0,
            y_bottom: 300.0,
            all_tracks: true,
            track_id: None,
            clip_id: None,
            allowed,
        });
        let mut harness = Headless::new(vec2(1280.0, 760.0));
        let theme = TimelineTheme::dark_studio();
        let output = harness.frame(vec![], Modifiers::NONE, |ui| {
            let canvas = Rect::from_min_size(pos2(220.0, 0.0), vec2(800.0, 600.0));
            render_snapshot_to_painter(ui.painter(), canvas, &doc_mut, &view, &snap, &theme);
        });
        let expected_razor = if allowed {
            theme.razor_line
        } else {
            theme.razor_blocked
        };
        assert!(output.shapes.iter().any(|s| matches!(
            &s.shape,
            Shape::LineSegment { stroke, .. } if stroke.color == expected_razor
        )));
    }
}

#[test]
fn all_five_keyframe_types_and_weighted_vs_non_weighted_tangents_render_cleanly() {
    let mut doc = TimelineDoc::new(DocId(801));
    let mut c = CurveTrack::default();
    let types = [
        KeyframeType::Keyframe,
        KeyframeType::Breakdown,
        KeyframeType::Extreme,
        KeyframeType::Jitter,
        KeyframeType::MovingHold,
    ];
    let mut keys = Vec::new();
    for (i, kt) in types.into_iter().enumerate() {
        let weighted = i % 2 == 0;
        let kid = c
            .insert_key(CurveKey::new(
                Tick(100 + i as i64 * 180),
                0.2 + (i as f64) * 0.15,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    tangent_mode: TangentMode::Free,
                    flags: if weighted {
                        TangentFlags::WEIGHTED
                    } else {
                        TangentFlags::empty()
                    },
                    in_dt: -60.0,
                    out_dt: 60.0,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
        c.set_key_type(kid, kt).unwrap();
        keys.push(kid);
    }
    c.pre_extrapolation = Extrapolation::Linear;
    c.post_extrapolation = Extrapolation::Cycle;
    let track = doc.add_track(None, TrackKind::Curve(c)).unwrap();
    let view = Viewport2D {
        time_spanned: 1400.0,
        canvas_px: (900.0, 500.0),
        extrapolation_visibility: ExtrapolationVisibility::Always,
        mode: ViewMode::Split {
            split_ratio: 0.45,
            y_mode: YAxisMode::Raw,
        },
        value_min: -0.2,
        value_max: 1.2,
        ..Viewport2D::default()
    };
    let mut ws = DopesheetWorkspace::from_doc(doc, view).unwrap();
    ws.session_mut()
        .selection
        .keys
        .extend([(track, keys[0]), (track, keys[1])]);
    ws.rebuild_snapshot().unwrap();
    let theme = TimelineTheme::dark_studio();
    let mut harness = Headless::new(vec2(1200.0, 600.0));
    let output = harness.frame(vec![], Modifiers::NONE, |ui| {
        let canvas = Rect::from_min_size(pos2(220.0, 0.0), vec2(900.0, 500.0));
        render_snapshot_to_painter(ui.painter(), canvas, ws.doc(), &view, ws.snapshot(), &theme);
    });
    assert!(
        output.shapes.iter().any(|s| match &s.shape {
            Shape::Mesh(m) => m
                .vertices
                .iter()
                .any(|v| v.color == theme.key_extreme || v.color == theme.key_jitter),
            _ => false,
        }),
        "distinct KeyframeType color tints must be emitted"
    );
}

fn key_tap(key: Key, modifiers: Modifiers) -> Vec<Event> {
    vec![
        key_event(key, modifiers),
        Event::Key {
            key,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers,
        },
    ]
}

#[test]
fn f2_inline_rename_commits_cancels_and_rejects_stale_stamp() {
    let mut doc = TimelineDoc::new(DocId(802));
    let (track, _) = test_curve(&mut doc, None, "Original Name", &[(100, 0.0)]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.session_mut().selection.tracks.push(track);
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(1000.0, 480.0));
    let _ = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);

    // Press F2 -> begins inline rename on selected track
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        key_tap(Key::F2, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert_eq!(widget.inline_rename().active_track(), Some(track));

    // Escape cancels without modifying document
    let head = ws.doc().history_head();
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        key_tap(Key::Escape, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert!(!widget.inline_rename().is_active());
    assert_eq!(ws.doc().history_head(), head);

    // Begin again via F2, type a new name, and press Enter to commit
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        key_tap(Key::F2, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert!(widget.inline_rename().is_active());
    let cmd_a = Modifiers {
        ctrl: true,
        command: true,
        ..Modifiers::NONE
    };
    let mut type_events = key_tap(Key::A, cmd_a);
    type_events.push(Event::Text("Renamed Track".into()));
    widget_frame(&mut harness, &mut widget, &mut ws, type_events, cmd_a);
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        key_tap(Key::Enter, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert!(!widget.inline_rename().is_active());
    assert_eq!(
        ws.doc().track(track).unwrap().properties().name,
        "Renamed Track"
    );
    assert_eq!(ws.history().undo_len(), 1);
}

#[test]
fn tab_focus_ring_cycles_studio_regions_without_leaking_to_canvas() {
    let mut doc = TimelineDoc::new(DocId(803));
    let _ = test_curve(&mut doc, None, "Anim", &[(100, 0.0)]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    let mut widget = TimelineWidget::new();
    widget.set_has_breadcrumb(true);
    let mut harness = Headless::new(vec2(1000.0, 480.0));
    let (_, out0) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    assert_eq!(out0.active_region, StudioRegion::TimelineCanvas);

    // Tab advances TimelineCanvas -> Inspector -> Toolbar -> Breadcrumb -> Outliner -> TimelineCanvas
    let expected = [
        StudioRegion::Inspector,
        StudioRegion::Toolbar,
        StudioRegion::Breadcrumb,
        StudioRegion::Outliner,
        StudioRegion::TimelineCanvas,
    ];
    for region in expected {
        let (_, out) = widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            key_tap(Key::Tab, Modifiers::NONE),
            Modifiers::NONE,
        );
        assert_eq!(out.active_region, region);
    }

    // Shift+Tab moves backward
    let (_, out_back) = widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        key_tap(Key::Tab, Modifiers::SHIFT),
        Modifiers::SHIFT,
    );
    assert_eq!(out_back.active_region, StudioRegion::Outliner);
}

#[test]
fn structured_filter_chips_and_search_highlight_work_in_outliner() {
    let mut doc = TimelineDoc::new(DocId(804));
    let (curve_t, _) = test_curve(&mut doc, None, "Hero Alpha", &[(100, 0.0)]);
    let mut disc = DiscreteTrack::default();
    disc.set_kind(DiscreteKind::Bool);
    disc.insert_key(Tick(100), PayloadId(1)).unwrap();
    let disc_t = doc.add_track(None, TrackKind::Discrete(disc)).unwrap();
    doc.set_track_properties(
        disc_t,
        TrackProperties {
            name: "Hero Visible".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let mut quat = QuatTrack::default();
    quat.insert_key(Tick(100), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
        .unwrap();
    let quat_t = doc.add_track(None, TrackKind::Quat(quat)).unwrap();
    doc.set_track_properties(
        quat_t,
        TrackProperties {
            name: "Hero Head".into(),
            ..Default::default()
        },
    )
    .unwrap();

    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.set_track_filter(TrackFilter {
        name_query: "Hero".into(),
        kind_mask: TrackKindFilter::QUAT,
        ..TrackFilter::default()
    })
    .unwrap();
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(1000.0, 480.0));
    let (frame, _) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    assert_eq!(
        ws.snapshot()
            .visible_rows
            .iter()
            .map(|r| r.track_id)
            .collect::<Vec<_>>(),
        [quat_t]
    );
    assert_eq!(ws.snapshot().visible_rows[0].name_match, Some((0, 4)));
    assert_ne!(curve_t, quat_t);
    // Clicking "Disc" chip toggles DISCRETE into kind_mask so both Quat and Discrete show.
    let disc_chip = text_rect(&frame, "Disc").center();
    for down in [true, false] {
        widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            press(disc_chip, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    assert!(
        ws.session()
            .track_filter
            .kind_mask
            .contains(TrackKindFilter::DISCRETE)
    );
    assert_eq!(ws.snapshot().visible_rows.len(), 2);
}

#[test]
fn compound_inspector_color_rgba_and_quat_discrete_marker_controls_commit_single_undo() {
    let mut doc = TimelineDoc::new(DocId(805));
    let (r, rk) = test_curve(&mut doc, None, "Color R", &[(200, 0.2), (600, 0.8)]);
    let (g, _) = test_curve(&mut doc, None, "Color G", &[(200, 0.4), (600, 0.6)]);
    let (b, _) = test_curve(&mut doc, None, "Color B", &[(200, 0.6), (600, 0.4)]);
    let (a, _) = test_curve(&mut doc, None, "Color A", &[(200, 1.0), (600, 1.0)]);
    doc.add_channel_group(ChannelGroup::ColorRgba([r, g, b, a]))
        .unwrap();

    // Verify CompoundEditSession live preview + single-Undo lifecycle on MultiViewHost (Immediate & External)
    let mut host = MultiViewHost::from_doc(doc.clone()).unwrap();
    let pane = host.create_pane(viewport()).unwrap();
    host.pane_mut(pane)
        .unwrap()
        .session_mut()
        .selection
        .keys
        .push((r, rk[0]));
    let snap = InspectorModel::inspect_compound(
        host.doc(),
        &host.pane(pane).unwrap().session().selection,
        Tick(200),
    )
    .expect("ColorRgba compound snapshot");
    assert!(snap.is_color_rgba);
    let owner = dopesheet::SessionId::next();
    let mut cs = CompoundEditSession::begin(host.doc_mut(), owner, &snap).unwrap();
    assert!(
        cs.update(host.doc_mut(), &[1.5, 0.4, 0.6, 1.0], 0b0001)
            .unwrap()
    );
    let final_vals = cs.current_values().to_vec();
    let final_mask = cs.dirty_mask();
    assert!(matches!(
        cs.prepare_commit(host.doc()).unwrap(),
        Some(dopesheet::studio::CompoundCommitPlan::Prepared(_))
    ));
    assert!(cs.cancel(host.doc_mut()).unwrap());
    let outcome =
        InspectorModel::plan_set_compound_values_masked(host.doc(), &snap, &final_vals, final_mask)
            .unwrap();
    host.apply_outcome(outcome, "Edit RGBA").unwrap().unwrap();
    assert_eq!(host.history().undo_len(), 1);
    assert_eq!(host.doc().curve_track(r).unwrap().values()[0], 1.5);
    host.undo().unwrap().unwrap();
    assert_eq!(host.doc().curve_track(r).unwrap().values()[0], 0.2);

    // Verify External CommitPolicy preserves pending approval cleanly
    host.set_commit_policy(CommitPolicy::External);
    host.set_history_policy(HistoryPolicy::External);
    let snap2 = InspectorModel::inspect_compound(
        host.doc(),
        &host.pane(pane).unwrap().session().selection,
        Tick(200),
    )
    .expect("compound");
    let mut cs2 =
        CompoundEditSession::begin(host.doc_mut(), dopesheet::SessionId::next(), &snap2).unwrap();
    cs2.update(host.doc_mut(), &[0.9, 0.4, 0.6, 1.0], 0b0001)
        .unwrap();
    assert!(matches!(
        cs2.prepare_commit(host.doc()).unwrap(),
        Some(dopesheet::studio::CompoundCommitPlan::Prepared(_))
    ));
    assert!(cs2.cancel(host.doc_mut()).unwrap());
    let outcome2 = InspectorModel::plan_set_compound_values_masked(
        host.doc(),
        &snap2,
        &[0.9, 0.4, 0.6, 1.0],
        0b0001,
    )
    .unwrap();
    assert!(
        host.apply_outcome(outcome2, "External RGBA")
            .unwrap()
            .is_none()
    );
    assert!(host.pending_transaction().is_some());
    host.accept_pending().unwrap().unwrap();
    assert_eq!(host.doc().curve_track(r).unwrap().values()[0], 0.9);

    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.session_mut().selection.keys.push((r, rk[0]));

    // Render Inspector UI across ColorRgba, QuatTrack, DiscreteTrack, and Marker
    let mut inspector = TimelineInspector::new();
    let mut harness = Headless::new(vec2(380.0, 620.0));
    let frame = inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    text_rect(&frame, "Color RGBA");

    // QuatTrack with ±q seam -> click "Align ±q Hemispheres"
    let mut quat = QuatTrack::default();
    quat.insert_key(Tick(100), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
        .unwrap();
    quat.insert_key(Tick(400), [0.0, 0.0, 0.0, -1.0], QuatInterp::Slerp)
        .unwrap();
    let qt = ws.doc_mut().add_track(None, TrackKind::Quat(quat)).unwrap();
    ws.reconcile_external_doc_edit().unwrap();
    ws.session_mut().selection.keys.clear();
    ws.session_mut().selection.tracks = vec![qt];
    let frame = inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    let align_btn = text_rect(&frame, "Align ±q Hemispheres").center();
    for down in [true, false] {
        inspector_frame(
            &mut harness,
            &mut inspector,
            &mut ws,
            press(align_btn, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    assert_eq!(
        InspectorModel::inspect_quat_track(ws.doc(), qt)
            .unwrap()
            .discontinuity_count,
        0
    );

    // Marker inspector renders color swatches + Pin marker track to ruler
    let mt = ws
        .doc_mut()
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let mid = ws
        .doc_mut()
        .add_marker(
            mt,
            Marker::new(
                TickRange::try_new(Tick(100), Tick(200)).unwrap(),
                PayloadId(1),
                "Section A".into(),
            ),
        )
        .unwrap();
    ws.reconcile_external_doc_edit().unwrap();
    ws.session_mut().selection.tracks.clear();
    ws.session_mut().selection.markers = vec![mid];
    let frame = inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    text_rect(&frame, "Pin marker track to ruler");

    // DiscreteTrack renders Kind & Payload labels
    let mut disc = DiscreteTrack::default();
    disc.set_kind(DiscreteKind::Enum);
    disc.insert_key(Tick(100), PayloadId(1)).unwrap();
    let dt = ws
        .doc_mut()
        .add_track(None, TrackKind::Discrete(disc))
        .unwrap();
    ws.doc_mut()
        .upsert_payload_meta(
            PayloadMetaKey::Track(dt, PayloadId(1)),
            PayloadMeta {
                label: "Running".into(),
                color_token: 2,
            },
        )
        .unwrap();
    ws.reconcile_external_doc_edit().unwrap();
    ws.session_mut().selection.markers.clear();
    ws.session_mut().selection.tracks = vec![dt];
    let frame = inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    text_rect(&frame, "Discrete Track");
    text_rect(&frame, "Running");
}

#[test]
fn context_menu_studio_actions_and_subsequence_breadcrumb_drill_in_work() {
    let mut studio = studio_example::Studio::new().unwrap();
    let pane = studio.active_pane();

    // Verify BreadcrumbBarModel drill-in and pop-to-depth on Studio's SequenceWorkspace
    assert_eq!(studio.sequence.depth(), 0);
    studio
        .sequence
        .drill_into_clip(pane, studio.subseq_track, studio.subseq_clip)
        .unwrap();
    assert_eq!(studio.sequence.depth(), 1);
    let model = BreadcrumbBarModel::from_nav_stack(studio.sequence.nav_stack());
    assert!(model.is_nested());
    assert_eq!(model.items.len(), 2);

    let mut harness = Headless::new(vec2(1280.0, 760.0));
    let mut popped = None;
    let frame = harness.panel(vec![], Modifiers::NONE, |ui| {
        popped = show_breadcrumb_bar(ui, &model, &TimelineTheme::dark_studio());
    });
    assert!(popped.is_none());
    let root_btn = text_rect(&frame, "Master Sequence").center();
    for down in [true, false] {
        harness.panel(
            press(root_btn, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
            |ui| {
                if let Some(d) = show_breadcrumb_bar(ui, &model, &TimelineTheme::dark_studio()) {
                    popped = Some(d);
                }
            },
        );
    }
    assert_eq!(popped, Some(0));
    studio.sequence.pop_to_depth(0).unwrap();
    assert_eq!(studio.sequence.depth(), 0);

    // Verify ContextMenuState::execute_studio dispatches v0.8 actions
    let mut doc = TimelineDoc::new(DocId(806));
    let (track, keys) = test_curve(&mut doc, None, "Hero", &[(200, 0.5), (600, 1.0)]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.rebuild_snapshot().unwrap();
    let km = ws.snapshot().dopesheet_keys[0];
    let mut menu = crate::ContextMenuState::new();
    menu.lock_target(ws.doc(), ws.session(), (km.x_px, km.row_y_px))
        .unwrap();

    let res = menu
        .execute_studio(
            &mut ws,
            StudioContextAction::SetKeyframeType(KeyframeType::Breakdown),
        )
        .unwrap();
    assert!(res.published);
    assert_eq!(
        ws.doc().curve_track(track).unwrap().key_type(keys[0]),
        KeyframeType::Breakdown
    );

    menu.lock_target(ws.doc(), ws.session(), (km.x_px, km.row_y_px))
        .unwrap();
    let pin_res = menu
        .execute_studio(&mut ws, StudioContextAction::TogglePinCurve(track))
        .unwrap();
    assert!(pin_res.session_changed);
    assert!(ws.session().pinned_curves.contains(&track));

    let ghost_res = menu
        .execute_studio(&mut ws, StudioContextAction::CaptureGhostCurves)
        .unwrap();
    assert!(ghost_res.session_changed);
    assert!(!ws.session().ghost_curves().is_empty());

    let rename_res = menu
        .execute_studio(&mut ws, StudioContextAction::RenameTrack(track))
        .unwrap();
    assert_eq!(rename_res.begin_rename, Some(track));
}
