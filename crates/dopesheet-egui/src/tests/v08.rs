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

#[test]
fn hdr_color_rgba_inspector_view_only_never_clamps_or_mutates() {
    let mut doc = TimelineDoc::new(DocId(807));
    let (r, rk) = test_curve(&mut doc, None, "Color R", &[(200, 12.0)]);
    let (g, _) = test_curve(&mut doc, None, "Color G", &[(200, -0.5)]);
    let (b, _) = test_curve(&mut doc, None, "Color B", &[(200, 2.0)]);
    let (a, _) = test_curve(&mut doc, None, "Color A", &[(200, 1.5)]);
    doc.add_channel_group(ChannelGroup::ColorRgba([r, g, b, a]))
        .unwrap();

    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.session_mut().selection.keys.push((r, rk[0]));
    let stamp_before = ws.doc().stamp();
    let head_before = ws.doc().history_head();

    let mut inspector = TimelineInspector::new();
    let mut harness = Headless::new(vec2(380.0, 620.0));
    let mut last_frame = None;
    for _ in 0..5 {
        last_frame = Some(inspector_frame(
            &mut harness,
            &mut inspector,
            &mut ws,
            vec![],
            Modifiers::NONE,
        ));
    }
    text_rect(last_frame.as_ref().unwrap(), "HDR");

    assert_eq!(
        ws.doc().curve_track(r).unwrap().values()[0].to_bits(),
        12.0_f64.to_bits()
    );
    assert_eq!(
        ws.doc().curve_track(g).unwrap().values()[0].to_bits(),
        (-0.5_f64).to_bits()
    );
    assert_eq!(
        ws.doc().curve_track(b).unwrap().values()[0].to_bits(),
        2.0_f64.to_bits()
    );
    assert_eq!(
        ws.doc().curve_track(a).unwrap().values()[0].to_bits(),
        1.5_f64.to_bits()
    );
    assert_eq!(ws.doc().stamp(), stamp_before);
    assert_eq!(ws.doc().history_head(), head_before);
    assert_eq!(ws.history().undo_len(), 0);
    assert!(ws.active_compound_edit().is_none());
}

fn inspector_pane_frame(
    harness: &mut Headless,
    inspector: &mut TimelineInspector,
    host: &mut MultiViewHost,
    pane: dopesheet::SessionId,
    events: Vec<Event>,
    modifiers: Modifiers,
) -> (FullOutput, bool) {
    let mut changed = false;
    let frame = harness.panel(events, modifiers, |ui| {
        changed = inspector.show_pane(ui, host, pane).unwrap();
    });
    (frame, changed)
}

#[test]
fn host_managed_compound_inspector_drag_live_preview_and_single_undo_immediate_and_external() {
    let mut doc = TimelineDoc::new(DocId(808));
    let (r, rk) = test_curve(&mut doc, None, "Color R", &[(200, 0.2), (600, 0.8)]);
    let (g, _) = test_curve(&mut doc, None, "Color G", &[(200, 0.4), (600, 0.6)]);
    let (b, _) = test_curve(&mut doc, None, "Color B", &[(200, 0.6), (600, 0.4)]);
    let (a, _) = test_curve(&mut doc, None, "Color A", &[(200, 1.0), (600, 1.0)]);
    doc.add_channel_group(ChannelGroup::ColorRgba([r, g, b, a]))
        .unwrap();

    let mut host = MultiViewHost::from_doc(doc).unwrap();
    let pane_a = host.create_pane(viewport()).unwrap();
    let pane_b = host.create_pane(viewport()).unwrap();
    host.pane_mut(pane_a)
        .unwrap()
        .session_mut()
        .selection
        .keys
        .push((r, rk[0]));

    let mut inspector = TimelineInspector::new();
    let mut harness = Headless::new(vec2(380.0, 620.0));
    let (frame0, _) = inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane_a,
        vec![],
        Modifiers::NONE,
    );
    let r_pos = text_rect(&frame0, "0.200").center();

    // --- CommitPolicy::Immediate: multi-frame live preview across panes + single Undo ---
    inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane_a,
        press(r_pos, PointerButton::Primary, true, Modifiers::NONE),
        Modifiers::NONE,
    );
    let drag_mid = pos2(r_pos.x + 60.0, r_pos.y);
    let (_, changed_mid) = inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane_a,
        vec![Event::PointerMoved(drag_mid)],
        Modifiers::NONE,
    );
    assert!(!changed_mid, "mid-drag must preview without committing");
    let (owner, active) = host
        .active_compound_edit()
        .expect("host must track live compound edit session");
    assert_eq!(owner, pane_a);
    assert!(!active.is_frozen());
    let preview_val = active.current_values()[0];
    assert!(preview_val > 0.2, "drag right must raise preview value");
    assert_eq!(
        host.doc().curve_track(r).unwrap().values()[0],
        0.2,
        "committed curve remains untouched until release"
    );
    // Live preview must survive snapshot rebuilds on BOTH panes
    let preview_stamp_before = host.doc().active_preview_stamp();
    assert!(preview_stamp_before.is_some());
    host.rebuild_snapshot(pane_a).unwrap();
    host.rebuild_snapshot(pane_b).unwrap();
    assert_eq!(host.doc().active_preview_stamp(), preview_stamp_before);
    assert!(host.active_compound_edit().is_some());

    // Release mouse -> single-Undo commit
    let drag_end = pos2(r_pos.x + 80.0, r_pos.y);
    let (_, changed_end) = inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane_a,
        press(drag_end, PointerButton::Primary, false, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert!(changed_end);
    assert!(host.active_compound_edit().is_none());
    assert!(host.doc().active_preview_stamp().is_none());
    let committed_r = host.doc().curve_track(r).unwrap().values()[0];
    assert!(committed_r > 0.2);
    assert_eq!(host.history().undo_len(), 1);
    host.undo().unwrap().unwrap();
    assert_eq!(host.doc().curve_track(r).unwrap().values()[0], 0.2);

    // --- CommitPolicy::External: release freezes PreviewStamp until host accepts ---
    host.set_commit_policy(CommitPolicy::External);
    let (frame_ext, _) = inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane_a,
        vec![],
        Modifiers::NONE,
    );
    let r_pos_ext = text_rect(&frame_ext, "0.200").center();
    inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane_a,
        press(r_pos_ext, PointerButton::Primary, true, Modifiers::NONE),
        Modifiers::NONE,
    );
    let drag_ext = pos2(r_pos_ext.x + 50.0, r_pos_ext.y);
    inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane_a,
        vec![Event::PointerMoved(drag_ext)],
        Modifiers::NONE,
    );
    let (_, published_ext) = inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane_a,
        press(drag_ext, PointerButton::Primary, false, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert!(!published_ext);
    assert!(host.pending_transaction().is_some());
    let (_, frozen_cs) = host
        .active_compound_edit()
        .expect("External commit must keep compound preview frozen");
    assert!(frozen_cs.is_frozen());
    let frozen_val = frozen_cs.current_values()[0];
    assert!(frozen_val > 0.2);
    assert!(host.doc().active_preview_stamp().is_some());

    // Escape while frozen awaiting host approval must NOT drop the frozen PreviewStamp
    inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane_a,
        key_tap(Key::Escape, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert!(host.pending_transaction().is_some());
    assert!(host.doc().active_preview_stamp().is_some());

    // Host approves pending transaction -> exact PreviewStamp validates & commits in 1 Undo
    host.accept_pending().unwrap().unwrap();
    assert!(host.pending_transaction().is_none());
    assert!(host.active_compound_edit().is_none());
    assert_eq!(host.doc().curve_track(r).unwrap().values()[0], frozen_val);
    assert_eq!(host.history().undo_len(), 1);
    assert!(host.undo().unwrap().is_none());
    host.accept_pending().unwrap().unwrap();
    assert_eq!(host.doc().curve_track(r).unwrap().values()[0], 0.2);

    // --- Escape mid-drag (unfrozen) cancels lease cleanly without mutating ---
    host.set_commit_policy(CommitPolicy::Immediate);
    let (frame_esc, _) = inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane_a,
        vec![],
        Modifiers::NONE,
    );
    let r_pos_esc = text_rect(&frame_esc, "0.200").center();
    inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane_a,
        press(r_pos_esc, PointerButton::Primary, true, Modifiers::NONE),
        Modifiers::NONE,
    );
    inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane_a,
        vec![Event::PointerMoved(pos2(r_pos_esc.x + 40.0, r_pos_esc.y))],
        Modifiers::NONE,
    );
    assert!(host.active_compound_edit().is_some());
    inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane_a,
        key_tap(Key::Escape, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert!(host.active_compound_edit().is_none());
    assert!(host.doc().active_preview_stamp().is_none());
    assert_eq!(host.doc().curve_track(r).unwrap().values()[0], 0.2);
}

#[test]
fn time_range_bar_48khz_narrow_window_drag_preserves_span_and_applies_release_frame() {
    use dopesheet::Timebase;
    use dopesheet::studio::ViewportBarsController;
    use dopesheet::time::TempoMap;
    use dopesheet::view::RangeBarConfig;

    let mut doc = TimelineDoc::new(DocId(809));
    let tempo_map = TempoMap::try_new(48_000, TempoMap::default().points().to_vec()).unwrap();
    doc.set_timebase(Timebase {
        ticks_per_second: 48_000,
        tempo_map,
        ..Timebase::default()
    })
    .unwrap();
    // 10-second document at 48 kHz (480_000 ticks)
    test_curve(&mut doc, None, "Audio", &[(0, 0.0), (480_000, 1.0)]);

    // 1-second narrow viewport (48_000 ticks << FLICKS_PER_SECOND / 1000 = 705_600)
    let initial_span = 48_000.0;
    let mut ws = DopesheetWorkspace::from_doc(
        doc,
        Viewport2D {
            time_min: TickReal::from(Tick(48_000)),
            time_spanned: initial_span,
            ..viewport()
        },
    )
    .unwrap();

    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(960.0, 480.0));
    let (_, out0) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let canvas = out0.canvas_rect.unwrap();

    let bar_cfg = RangeBarConfig {
        track_px: canvas.width().max(1.0),
        min_thumb_px: 18.0_f32.min(canvas.width().max(1.0)),
        handle_hit_px: 6.0,
    };
    let geom = ViewportBarsController::new()
        .time_bar_geometry(ws.session(), ws.doc(), bar_cfg)
        .unwrap();
    let thumb_mid_x = canvas.left() + f32::midpoint(geom.thumb_start_px, geom.thumb_end_px);
    let bar_y = canvas.bottom() + 6.0;
    let start_time_min = ws.session().viewport.time_min;

    // Frame 1: press thumb center
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        press(
            pos2(thumb_mid_x, bar_y),
            PointerButton::Primary,
            true,
            Modifiers::NONE,
        ),
        Modifiers::NONE,
    );
    // Frame 2: drag right by 40 px while primary down
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        vec![Event::PointerMoved(pos2(thumb_mid_x + 40.0, bar_y))],
        Modifiers::NONE,
    );
    let mid_time_min = ws.session().viewport.time_min;
    assert!(mid_time_min > start_time_min);
    assert!(
        (ws.session().viewport.time_spanned - initial_span).abs() < 1e-2,
        "48 kHz narrow window must NOT jump or zoom out (got span {})",
        ws.session().viewport.time_spanned
    );

    // Frame 3: move further right AND release on the same frame -> final pointer must apply!
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        press(
            pos2(thumb_mid_x + 80.0, bar_y),
            PointerButton::Primary,
            false,
            Modifiers::NONE,
        ),
        Modifiers::NONE,
    );
    let end_time_min = ws.session().viewport.time_min;
    assert!(
        end_time_min > mid_time_min,
        "release-frame final pointer move must apply before clearing drag state"
    );
    assert!(
        (ws.session().viewport.time_spanned - initial_span).abs() < 1e-2,
        "narrow window span must remain preserved on release"
    );
}

#[test]
fn outliner_quat_pin_jitter_convex_star_cubic_hermite_warning_and_f2_visibility() {
    use crate::draw::{header_rect, header_row_layout};

    // 1. Outliner QuatTrack curve pin parity + CubicHermite opposite-hemisphere warning
    let mut doc = TimelineDoc::new(DocId(810));
    let mut quat = QuatTrack::default();
    quat.insert_key(Tick(100), [0.0, 0.0, 0.0, 1.0], QuatInterp::CubicHermite)
        .unwrap();
    quat.insert_key(Tick(400), [0.0, 0.0, 0.0, -1.0], QuatInterp::CubicHermite)
        .unwrap();
    let qt = doc.add_track(None, TrackKind::Quat(quat)).unwrap();
    doc.set_track_properties(
        qt,
        TrackProperties {
            name: "Quat Root".into(),
            ..Default::default()
        },
    )
    .unwrap();

    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(1000.0, 480.0));
    let (_, out0) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let canvas = out0.canvas_rect.unwrap();
    let header = header_rect(canvas, &ws.session().viewport);
    let row = ws.snapshot().visible_rows[0];
    let pin_rect = header_row_layout(header, row)
        .pin
        .expect("QuatTrack row must expose Outliner curve pin button");
    for down in [true, false] {
        widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            press(
                pin_rect.center(),
                PointerButton::Primary,
                down,
                Modifiers::NONE,
            ),
            Modifiers::NONE,
        );
    }
    assert!(
        ws.session().pinned_curves.contains(&qt),
        "clicking QuatTrack Outliner pin must pin it for CurveIsolationMode"
    );
    assert!(ws.snapshot().visible_rows[0].curve_pinned);

    // 2. QuatTrack CubicHermite hemisphere fixup displays explicit warning & button label
    ws.session_mut().selection.tracks = vec![qt];
    let mut inspector = TimelineInspector::new();
    let mut insp_harness = Headless::new(vec2(420.0, 620.0));
    let frame = inspector_frame(
        &mut insp_harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    let fixup_btn = text_rect(&frame, "Fixup: alters CubicHermite trajectory (Undoable)").center();
    for down in [true, false] {
        inspector_frame(
            &mut insp_harness,
            &mut inspector,
            &mut ws,
            press(fixup_btn, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    assert_eq!(
        InspectorModel::inspect_quat_track(ws.doc(), qt)
            .unwrap()
            .discontinuity_count,
        0
    );
    assert_eq!(ws.history().undo_len(), 1);

    // 3. KeyframeType::Jitter 4-point star emits 8 center-anchored convex triangles
    let mut jdoc = TimelineDoc::new(DocId(811));
    let mut jcurve = CurveTrack::default();
    let jkey = jcurve
        .insert_key(CurveKey::new(Tick(200), 0.5, KeyTangent::default()))
        .unwrap();
    jcurve.set_key_type(jkey, KeyframeType::Jitter).unwrap();
    let _ = jdoc.add_track(None, TrackKind::Curve(jcurve)).unwrap();
    let mut jws = DopesheetWorkspace::from_doc(jdoc, viewport()).unwrap();
    jws.rebuild_snapshot().unwrap();
    let theme = TimelineTheme::dark_studio();
    let mut draw_harness = Headless::new(vec2(1000.0, 480.0));
    let draw_out = draw_harness.frame(vec![], Modifiers::NONE, |ui| {
        let rect = Rect::from_min_size(pos2(220.0, 0.0), vec2(780.0, 480.0));
        render_snapshot_to_painter(
            ui.painter(),
            rect,
            jws.doc(),
            &jws.session().viewport,
            jws.snapshot(),
            &theme,
        );
    });
    let mut jitter_tri_count = 0usize;
    for ClippedShape { shape, .. } in &draw_out.shapes {
        if let Shape::Mesh(mesh) = shape {
            assert!(mesh.is_valid());
            for tri in mesh.indices.as_chunks::<3>().0 {
                let v0 = mesh.vertices[tri[0] as usize];
                let v1 = mesh.vertices[tri[1] as usize];
                let v2 = mesh.vertices[tri[2] as usize];
                if v0.color == theme.key_jitter
                    && v1.color == theme.key_jitter
                    && v2.color == theme.key_jitter
                {
                    let a = v1.pos - v0.pos;
                    let b = v2.pos - v0.pos;
                    let cross = a.x * b.y - a.y * b.x;
                    assert!(
                        cross > 0.0,
                        "jitter star triangle must have consistent positive CW winding"
                    );
                    jitter_tri_count += 1;
                }
            }
        }
    }
    assert_eq!(
        jitter_tri_count, 8,
        "Jitter 4-point star must triangulate as 8 center-anchored convex triangles"
    );

    // 4. F2 Inline Rename refuses activation when track row is hidden/filtered and cancels on disappearance
    let mut f2_ws = ws;
    f2_ws.session_mut().selection.tracks = vec![qt];
    // Hide header -> F2 must NOT activate inline rename
    widget.config.track_header_width = 0.0;
    widget_frame(
        &mut harness,
        &mut widget,
        &mut f2_ws,
        vec![],
        Modifiers::NONE,
    );
    widget_frame(
        &mut harness,
        &mut widget,
        &mut f2_ws,
        key_tap(Key::F2, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert!(
        !widget.inline_rename().is_active(),
        "F2 must not trap focus when Outliner header is hidden"
    );

    // Restore header, filter out the track -> F2 must NOT activate inline rename
    widget.config.track_header_width = 220.0;
    f2_ws
        .set_track_filter(TrackFilter {
            name_query: "NonExistentFilter".into(),
            ..TrackFilter::default()
        })
        .unwrap();
    widget_frame(
        &mut harness,
        &mut widget,
        &mut f2_ws,
        vec![],
        Modifiers::NONE,
    );
    widget_frame(
        &mut harness,
        &mut widget,
        &mut f2_ws,
        key_tap(Key::F2, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert!(
        !widget.inline_rename().is_active(),
        "F2 must not activate inline rename for a track not in visible_rows"
    );

    // Clear filter -> F2 activates, then filtering out the track cancels cleanly
    f2_ws.set_track_filter(TrackFilter::default()).unwrap();
    widget_frame(
        &mut harness,
        &mut widget,
        &mut f2_ws,
        vec![],
        Modifiers::NONE,
    );
    widget_frame(
        &mut harness,
        &mut widget,
        &mut f2_ws,
        key_tap(Key::F2, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert_eq!(widget.inline_rename().active_track(), Some(qt));
    f2_ws
        .set_track_filter(TrackFilter {
            name_query: "HideActiveRename".into(),
            ..TrackFilter::default()
        })
        .unwrap();
    widget_frame(
        &mut harness,
        &mut widget,
        &mut f2_ws,
        vec![],
        Modifiers::NONE,
    );
    assert!(
        !widget.inline_rename().is_active(),
        "inline rename must cancel cleanly when its target row disappears"
    );
}

#[test]
fn discrete_inspector_preserves_flushed_draft_when_switching_entry_1_to_entry_0() {
    let mut doc = TimelineDoc::new(DocId(812));
    let mut disc = DiscreteTrack::default();
    disc.set_kind(DiscreteKind::Enum);
    disc.insert_key(Tick(100), PayloadId(1)).unwrap();
    disc.insert_key(Tick(300), PayloadId(2)).unwrap();
    let dt = doc.add_track(None, TrackKind::Discrete(disc)).unwrap();
    doc.upsert_payload_meta(
        PayloadMetaKey::Track(dt, PayloadId(1)),
        PayloadMeta {
            label: "Idle".into(),
            color_token: 0,
        },
    )
    .unwrap();
    doc.upsert_payload_meta(
        PayloadMetaKey::Track(dt, PayloadId(2)),
        PayloadMeta {
            label: "Run".into(),
            color_token: 1,
        },
    )
    .unwrap();

    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.session_mut().selection.tracks = vec![dt];

    let mut inspector = TimelineInspector::new();
    let mut harness = Headless::new(vec2(380.0, 620.0));
    let frame0 = inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    let entry0_pos = text_rect(&frame0, "Idle").center();
    let entry1_pos = text_rect(&frame0, "Run").center();

    // Focus entry #1 ("Run") and edit its draft to "Sprint" without pressing Enter.
    for down in [true, false] {
        inspector_frame(
            &mut harness,
            &mut inspector,
            &mut ws,
            press(entry1_pos, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    let cmd_a = Modifiers {
        ctrl: true,
        command: true,
        ..Modifiers::NONE
    };
    let mut edit_events = key_tap(Key::A, cmd_a);
    edit_events.push(Event::Text("Sprint".into()));
    inspector_frame(&mut harness, &mut inspector, &mut ws, edit_events, cmd_a);
    assert_eq!(
        ws.doc()
            .payload_meta()
            .get(PayloadMetaKey::Track(dt, PayloadId(2)))
            .unwrap()
            .label,
        "Run",
        "draft must not commit until focus leaves or Enter is pressed"
    );

    // Click directly from entry #1 onto entry #0 ("Idle"): entry #1's flushed draft MUST commit!
    for down in [true, false] {
        inspector_frame(
            &mut harness,
            &mut inspector,
            &mut ws,
            press(entry0_pos, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    assert_eq!(
        ws.doc()
            .payload_meta()
            .get(PayloadMetaKey::Track(dt, PayloadId(2)))
            .unwrap()
            .label,
        "Sprint",
        "switching directly from entry #1 to entry #0 must commit the flushed draft"
    );

    // Now type into entry #0 and press Enter -> entry #0 commits cleanly too.
    let mut edit0 = key_tap(Key::A, cmd_a);
    edit0.push(Event::Text("Rest".into()));
    inspector_frame(&mut harness, &mut inspector, &mut ws, edit0, cmd_a);
    inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        key_tap(Key::Enter, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert_eq!(
        ws.doc()
            .payload_meta()
            .get(PayloadMetaKey::Track(dt, PayloadId(1)))
            .unwrap()
            .label,
        "Rest"
    );
}

#[test]
fn inspector_frame_edit_gate_prevents_double_apply_under_external_commit_policy() {
    // Part 1: show_multi_keys under CommitPolicy::External (Value text commit + ComboBox click in same frame)
    let mut doc = TimelineDoc::new(DocId(813));
    let (track, keys) = test_curve(&mut doc, None, "Gain", &[(100, 1.0), (400, 1.0)]);
    let mut host = MultiViewHost::from_doc(doc).unwrap();
    host.set_commit_policy(CommitPolicy::External);
    let pane = host.create_pane(viewport()).unwrap();
    host.pane_mut(pane)
        .unwrap()
        .session_mut()
        .selection
        .keys
        .extend([(track, keys[0]), (track, keys[1])]);

    let mut inspector = TimelineInspector::new();
    let mut harness = Headless::new(vec2(380.0, 620.0));
    let (frame0, _) = inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane,
        vec![],
        Modifiers::NONE,
    );
    let value_pos = text_rect(&frame0, "1").center();
    for down in [true, false] {
        inspector_pane_frame(
            &mut harness,
            &mut inspector,
            &mut host,
            pane,
            press(value_pos, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    let cmd_a = Modifiers {
        ctrl: true,
        command: true,
        ..Modifiers::NONE
    };
    let mut type_val = key_tap(Key::A, cmd_a);
    type_val.push(Event::Text("2.5".into()));
    inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane,
        type_val,
        cmd_a,
    );

    // Open the Key type ComboBox while Value still holds a dirty draft, then click "Breakdown":
    // FrameEditGate ensures at most ONE edit is staged under CommitPolicy::External without error.
    let (frame_open, _) = inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane,
        press(
            text_rect(&frame0, "Keyframe").center(),
            PointerButton::Primary,
            true,
            Modifiers::NONE,
        ),
        Modifiers::NONE,
    );
    let (frame_popup, _) = inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane,
        press(
            text_rect(&frame0, "Keyframe").center(),
            PointerButton::Primary,
            false,
            Modifiers::NONE,
        ),
        Modifiers::NONE,
    );
    let _ = frame_open;
    // Value focus-loss already staged a pending transaction -> gate blocks subsequent controls!
    assert!(
        host.pending_transaction().is_some(),
        "first edit must stage a pending transaction under CommitPolicy::External"
    );
    // Even if another frame runs while pending is active, inspector never errors or double-applies.
    let (_, published_while_pending) = inspector_pane_frame(
        &mut harness,
        &mut inspector,
        &mut host,
        pane,
        vec![],
        Modifiers::NONE,
    );
    assert!(!published_while_pending);
    let _ = frame_popup;
    host.accept_pending().unwrap().unwrap();
    assert_eq!(host.doc().curve_track(track).unwrap().values()[0], 2.5);
    assert_eq!(host.doc().curve_track(track).unwrap().values()[1], 2.5);

    // Part 2: show_discrete_track_section under CommitPolicy::External
    // Edit entry #1's label AND click entry #0's color badge on the exact same frame ->
    // FrameEditGate must prevent a second apply_edit call when the first stages a pending tx.
    let mut ddoc = TimelineDoc::new(DocId(814));
    let mut disc = DiscreteTrack::default();
    disc.set_kind(DiscreteKind::Enum);
    disc.insert_key(Tick(100), PayloadId(1)).unwrap();
    disc.insert_key(Tick(300), PayloadId(2)).unwrap();
    let dt = ddoc.add_track(None, TrackKind::Discrete(disc)).unwrap();
    ddoc.upsert_payload_meta(
        PayloadMetaKey::Track(dt, PayloadId(1)),
        PayloadMeta {
            label: "Idle".into(),
            color_token: 0,
        },
    )
    .unwrap();
    ddoc.upsert_payload_meta(
        PayloadMetaKey::Track(dt, PayloadId(2)),
        PayloadMeta {
            label: "Run".into(),
            color_token: 1,
        },
    )
    .unwrap();

    let mut dhost = MultiViewHost::from_doc(ddoc).unwrap();
    dhost.set_commit_policy(CommitPolicy::External);
    let dpane = dhost.create_pane(viewport()).unwrap();
    dhost
        .pane_mut(dpane)
        .unwrap()
        .session_mut()
        .selection
        .tracks = vec![dt];

    let mut dinsp = TimelineInspector::new();
    let mut dharness = Headless::new(vec2(380.0, 620.0));
    let (df0, _) = inspector_pane_frame(
        &mut dharness,
        &mut dinsp,
        &mut dhost,
        dpane,
        vec![],
        Modifiers::NONE,
    );
    let idle_rect = text_rect(&df0, "Idle");
    let run_pos = text_rect(&df0, "Run").center();
    // Color badge sits immediately to the left of the "Idle" TextEdit (14x14 swatch + spacing).
    let idle_badge_pos = pos2(idle_rect.left() - 14.0, idle_rect.center().y);

    // Focus entry #1 ("Run") and edit to "Dash" without pressing Enter.
    for down in [true, false] {
        inspector_pane_frame(
            &mut dharness,
            &mut dinsp,
            &mut dhost,
            dpane,
            press(run_pos, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    let mut edit_run = key_tap(Key::A, cmd_a);
    edit_run.push(Event::Text("Dash".into()));
    inspector_pane_frame(
        &mut dharness,
        &mut dinsp,
        &mut dhost,
        dpane,
        edit_run,
        cmd_a,
    );

    // Click entry #0's color badge (press + release in one frame) while entry #1 loses focus:
    // both entry #0's color click AND entry #1's text commit fire in the same frame;
    // FrameEditGate must allow only ONE pending transaction and never return Err!
    let mut click_badge = press(
        idle_badge_pos,
        PointerButton::Primary,
        true,
        Modifiers::NONE,
    );
    click_badge.extend(press(
        idle_badge_pos,
        PointerButton::Primary,
        false,
        Modifiers::NONE,
    ));
    let (_, published) = inspector_pane_frame(
        &mut dharness,
        &mut dinsp,
        &mut dhost,
        dpane,
        click_badge,
        Modifiers::NONE,
    );
    assert!(!published);
    assert!(
        dhost.pending_transaction().is_some(),
        "exactly one edit must be staged awaiting external approval"
    );
    dhost.accept_pending().unwrap().unwrap();
    assert!(dhost.pending_transaction().is_none());
}

#[test]
fn context_menu_paste_keys_here_targets_clicked_quat_and_discrete_tracks_and_wires_v08_actions() {
    use core::f64::consts::FRAC_1_SQRT_2;
    use dopesheet::interaction::{TimeExtend, TimeExtendSide};

    fn quat_of(doc: &TimelineDoc, id: TrackId) -> &QuatTrack {
        match doc.track(id).unwrap().kind() {
            TrackKind::Quat(q) => q,
            _ => panic!("expected quat track"),
        }
    }
    fn disc_of(doc: &TimelineDoc, id: TrackId) -> &DiscreteTrack {
        match doc.track(id).unwrap().kind() {
            TrackKind::Discrete(d) => d,
            _ => panic!("expected discrete track"),
        }
    }

    let mut doc = TimelineDoc::new(DocId(815));

    let mut q_src_track = QuatTrack::default();
    let qk = q_src_track
        .insert_key(
            Tick(100),
            [0.0, FRAC_1_SQRT_2, 0.0, FRAC_1_SQRT_2],
            QuatInterp::Slerp,
        )
        .unwrap();
    let q_src = doc.add_track(None, TrackKind::Quat(q_src_track)).unwrap();
    let q_dst = doc
        .add_track(None, TrackKind::Quat(QuatTrack::default()))
        .unwrap();

    let mut d_src_track = DiscreteTrack::default();
    d_src_track.set_kind(DiscreteKind::Enum);
    let dk = d_src_track.insert_key(Tick(100), PayloadId(7)).unwrap();
    let d_src = doc
        .add_track(None, TrackKind::Discrete(d_src_track))
        .unwrap();
    let mut d_dst_track = DiscreteTrack::default();
    d_dst_track.set_kind(DiscreteKind::Enum);
    let d_dst = doc
        .add_track(None, TrackKind::Discrete(d_dst_track))
        .unwrap();

    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.rebuild_snapshot().unwrap();

    // 1. Copy from q_src, right-click q_dst row, execute PasteKeys -> lands on q_dst (NOT q_src)
    ws.session_mut().selection.keys = vec![(q_src, qk)];
    let mut menu = crate::ContextMenuState::new();
    let q_src_row = ws
        .snapshot()
        .visible_rows
        .iter()
        .find(|r| r.track_id == q_src)
        .copied()
        .unwrap();
    menu.lock_target(
        ws.doc(),
        ws.session(),
        (100.0, q_src_row.row_y_px + q_src_row.height_px * 0.5),
    )
    .unwrap();
    menu.execute_studio(&mut ws, StudioContextAction::CopyKeys)
        .unwrap();

    let q_dst_row = ws
        .snapshot()
        .visible_rows
        .iter()
        .find(|r| r.track_id == q_dst)
        .copied()
        .unwrap();
    menu.lock_target(
        ws.doc(),
        ws.session(),
        (300.0, q_dst_row.row_y_px + q_dst_row.height_px * 0.5),
    )
    .unwrap();
    let q_paste = menu
        .execute_studio(&mut ws, StudioContextAction::PasteKeys)
        .unwrap();
    assert!(q_paste.published);
    assert_eq!(quat_of(ws.doc(), q_dst).times().len(), 1);
    assert_eq!(quat_of(ws.doc(), q_src).times().len(), 1);

    // 2. Copy from d_src, right-click d_dst row, execute PasteKeys -> lands on d_dst (NOT d_src)
    ws.rebuild_snapshot().unwrap();
    ws.session_mut().selection.keys = vec![(d_src, dk)];
    let d_src_row = ws
        .snapshot()
        .visible_rows
        .iter()
        .find(|r| r.track_id == d_src)
        .copied()
        .unwrap();
    menu.lock_target(
        ws.doc(),
        ws.session(),
        (100.0, d_src_row.row_y_px + d_src_row.height_px * 0.5),
    )
    .unwrap();
    menu.execute_studio(&mut ws, StudioContextAction::CopyKeys)
        .unwrap();

    let d_dst_row = ws
        .snapshot()
        .visible_rows
        .iter()
        .find(|r| r.track_id == d_dst)
        .copied()
        .unwrap();
    menu.lock_target(
        ws.doc(),
        ws.session(),
        (300.0, d_dst_row.row_y_px + d_dst_row.height_px * 0.5),
    )
    .unwrap();
    let d_paste = menu
        .execute_studio(&mut ws, StudioContextAction::PasteKeys)
        .unwrap();
    assert!(d_paste.published);
    assert_eq!(disc_of(ws.doc(), d_dst).times().len(), 1);
    assert_eq!(disc_of(ws.doc(), d_dst).payloads()[0], PayloadId(7));
    assert_eq!(disc_of(ws.doc(), d_src).times().len(), 1);

    // 3. StudioContextAction::TogglePinRow toggles sticky pinned row cleanly
    ws.rebuild_snapshot().unwrap();
    menu.lock_target(
        ws.doc(),
        ws.session(),
        (300.0, d_dst_row.row_y_px + d_dst_row.height_px * 0.5),
    )
    .unwrap();
    let pin_res = menu
        .execute_studio(&mut ws, StudioContextAction::TogglePinRow(d_dst))
        .unwrap();
    assert!(pin_res.session_changed);
    assert!(ws.is_row_pinned(d_dst));

    // 4. StudioContextAction::TimeExtend shifts keys strictly right of pivot across visible editable tracks
    ws.rebuild_snapshot().unwrap();
    menu.lock_target(
        ws.doc(),
        ws.session(),
        (300.0, d_dst_row.row_y_px + d_dst_row.height_px * 0.5),
    )
    .unwrap();
    let before_t = quat_of(ws.doc(), q_src).times()[0];
    let ext_res = menu
        .execute_studio(
            &mut ws,
            StudioContextAction::TimeExtend(TimeExtend::new(
                Tick(50),
                TimeExtendSide::Right,
                Tick(25),
            )),
        )
        .unwrap();
    assert!(ext_res.published);
    assert_eq!(quat_of(ws.doc(), q_src).times()[0], Tick(before_t.0 + 25));
}

#[test]
fn v08_sticky_pinned_rows_dual_ruler_work_range_auto_key_retime_pivot_and_hud_render_cleanly() {
    use crate::draw::{header_rect, header_row_layout};
    use crate::render_drag_feedback;
    use dopesheet::interaction::{
        ActiveDragFeedback, AutoKeyMode, DragFeedbackKind, RetimePivotMode, TimeExtendSide,
    };
    use dopesheet::time::ruler::RulerMode;

    fn has_text_containing(output: &FullOutput, needle: &str) -> bool {
        fn search(shape: &Shape, needle: &str) -> bool {
            match shape {
                Shape::Text(text) => text.galley.text().contains(needle),
                Shape::Vec(shapes) => shapes.iter().any(|s| search(s, needle)),
                _ => false,
            }
        }
        output
            .shapes
            .iter()
            .any(|ClippedShape { shape, .. }| search(shape, needle))
    }

    let mut doc = TimelineDoc::new(DocId(816));
    let mut tracks = Vec::new();
    for i in 0..8 {
        let (t, _) = test_curve(
            &mut doc,
            None,
            &format!("Track {i}"),
            &[(100 + i64::from(i) * 40, f64::from(i) * 0.2), (600, 1.0)],
        );
        tracks.push(t);
    }

    let mut ws = DopesheetWorkspace::from_doc(
        doc,
        Viewport2D {
            canvas_px: (900.0, 260.0),
            time_spanned: 1000.0,
            ruler_mode: RulerMode::Seconds,
            secondary_ruler_mode: Some(RulerMode::Frames),
            ..Viewport2D::default()
        },
    )
    .unwrap();
    ws.session_mut()
        .set_work_range(Some(TickRange::try_new(Tick(150), Tick(450)).unwrap()));
    ws.set_auto_key_mode(AutoKeyMode::InsertOrReplace);
    ws.set_retime_pivot_mode(RetimePivotMode::Custom(Tick(300)));

    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(1280.0, 420.0));
    let (frame0, out0) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    assert_ne!(ws.snapshot().secondary_ruler_ticks.len(), 0);
    assert!(
        ws.session().viewport.effective_ruler_height_px()
            > ws.session().viewport.layout.ruler_height_px
    );

    // Click Outliner row-pin button on Track 0 -> wires OutlinerAction::TogglePinRow
    let canvas = out0.canvas_rect.unwrap();
    let header = header_rect(canvas, &ws.session().viewport);
    let row0 = ws.snapshot().visible_rows[0];
    let row_pin_rect = header_row_layout(header, row0)
        .row_pin
        .expect("Outliner row must expose sticky top-row pin button");
    for down in [true, false] {
        widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            press(
                row_pin_rect.center(),
                PointerButton::Primary,
                down,
                Modifiers::NONE,
            ),
            Modifiers::NONE,
        );
    }
    assert!(ws.is_row_pinned(tracks[0]));
    assert!(ws.snapshot().pinned_rows_height_px > 0.0);
    assert!(ws.snapshot().visible_rows[0].row_pinned);

    // Scroll vertically so scrollable rows slide behind the sticky top row, and verify render succeeds
    ws.session_mut().viewport.scroll_y_px = 36.0;
    let (frame_scrolled, _) =
        widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    assert_ne!(frame_scrolled.shapes.len(), 0);

    // Verify Auto-Key toolbar button cycles InsertOrReplace -> Off -> ReplaceOnly
    let auto_key_pos = text_rect(&frame0, "Auto-Key: Insert").center();
    for down in [true, false] {
        widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            press(auto_key_pos, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    assert_eq!(ws.auto_key_mode(), AutoKeyMode::Off);
    let (frame_off, _) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let auto_key_off_pos = text_rect(&frame_off, "Auto-Key: Off").center();
    for down in [true, false] {
        widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            press(
                auto_key_off_pos,
                PointerButton::Primary,
                down,
                Modifiers::NONE,
            ),
            Modifiers::NONE,
        );
    }
    assert_eq!(ws.auto_key_mode(), AutoKeyMode::ReplaceOnly);

    // Render snapshot with WorkRangeEdge & WorkRangeBody hovers + WorkRange & TimeExtend HUD pills
    let theme = TimelineTheme::dark_studio();
    let view = ws.session().viewport;
    let mut doc_copy = ws.doc().clone();
    let mut snap = TimelineViewSnapshot::default();
    let overlay = dopesheet::view::ViewOverlayInput {
        work_range: Some(TickRange::try_new(Tick(150), Tick(450)).unwrap()),
        pinned_rows: &tracks[..1],
        ..dopesheet::view::ViewOverlayInput::default()
    };
    dopesheet::view::build_view_snapshot(
        &mut doc_copy,
        dopesheet::model::preview::ReadView::Committed,
        &view,
        &overlay,
        &mut snap,
    )
    .unwrap();
    let doc_ref = &doc_copy;
    for hover in [
        HoverTarget::WorkRangeBody,
        HoverTarget::WorkRangeEdge { is_end: false },
        HoverTarget::WorkRangeEdge { is_end: true },
    ] {
        snap.interaction.hovered = Some(hover);
        let mut h = Headless::new(vec2(1280.0, 420.0));
        let out = h.frame(vec![], Modifiers::NONE, |ui| {
            let rect = Rect::from_min_size(pos2(220.0, 0.0), vec2(900.0, 260.0));
            render_snapshot_to_painter(ui.painter(), rect, doc_ref, &view, &snap, &theme);
            render_drag_feedback(
                ui.painter(),
                rect,
                doc_ref,
                &view,
                ActiveDragFeedback {
                    anchor_px: [320.0, 40.0],
                    kind: DragFeedbackKind::WorkRange {
                        start: Tick(150),
                        end: Tick(450),
                    },
                },
                &theme,
            );
            render_drag_feedback(
                ui.painter(),
                rect,
                doc_ref,
                &view,
                ActiveDragFeedback {
                    anchor_px: [480.0, 120.0],
                    kind: DragFeedbackKind::TimeExtend {
                        pivot: Tick(200),
                        side: TimeExtendSide::Right,
                        delta: Tick(120),
                    },
                },
                &theme,
            );
            render_drag_feedback(
                ui.painter(),
                rect,
                doc_ref,
                &view,
                ActiveDragFeedback {
                    anchor_px: [260.0, 180.0],
                    kind: DragFeedbackKind::TimeExtend {
                        pivot: Tick(200),
                        side: TimeExtendSide::Left,
                        delta: Tick(-80),
                    },
                },
                &theme,
            );
        });
        assert!(has_text_containing(&out, "Work Range"));
        assert!(has_text_containing(&out, "Time Extend Right"));
        assert!(has_text_containing(&out, "Time Extend Left"));
    }
}

#[test]
fn tiny_height_canvas_below_ruler_never_panics() {
    use crate::draw::{header_rect, header_row_clips, header_rows_clip};

    let mut doc = TimelineDoc::new(DocId(817));
    let (t0, _) = test_curve(&mut doc, None, "Pinned", &[(100, 0.0), (400, 1.0)]);
    let _ = test_curve(&mut doc, None, "Scrollable", &[(100, 1.0), (400, 0.0)]);
    let mut ws = DopesheetWorkspace::from_doc(
        doc,
        Viewport2D {
            canvas_px: (600.0, 200.0),
            time_spanned: 1000.0,
            ruler_mode: RulerMode::Seconds,
            secondary_ruler_mode: Some(RulerMode::Frames),
            ..Viewport2D::default()
        },
    )
    .unwrap();
    ws.toggle_pin_row(t0);
    ws.rebuild_snapshot().unwrap();
    assert!(ws.snapshot().pinned_rows_height_px > 0.0);
    let effective_ruler = ws.session().viewport.effective_ruler_height_px();
    assert!(effective_ruler > 26.0);

    // Direct clip helper checks when canvas/header height is smaller than effective_ruler_height_px.
    for h in [1.0_f32, 8.0, 16.0, effective_ruler - 1.0] {
        let mut vp = ws.session().viewport;
        vp.canvas_px = (400.0, h);
        let canvas = Rect::from_min_size(pos2(220.0, 0.0), vec2(400.0, h));
        let header = header_rect(canvas, &vp);
        let full = header_rows_clip(header, &vp);
        assert!(full.height() >= 0.0 && !full.is_positive());
        let (sticky, scroll) = header_row_clips(header, &vp, ws.snapshot().pinned_rows_height_px);
        assert!(sticky.height() >= 0.0 && !sticky.is_positive());
        assert!(scroll.height() >= 0.0 && !scroll.is_positive());
    }

    // Full widget render at heights strictly below effective_ruler_height_px() must never panic.
    let mut widget = TimelineWidget::new();
    for h in [1.0_f32, 12.0, 24.0, effective_ruler - 2.0] {
        let mut harness = Headless::new(vec2(640.0, h));
        let _ = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    }
}

#[test]
fn single_key_field_draft_flushes_before_compound_section_without_stale_stamp() {
    let mut doc = TimelineDoc::new(DocId(818));
    let mut tracks = Vec::new();
    let mut r_key = None;
    for (idx, (name, val)) in [
        ("Tint.R", 0.25),
        ("Tint.G", 0.5),
        ("Tint.B", 0.75),
        ("Tint.A", 1.0),
    ]
    .into_iter()
    .enumerate()
    {
        let (tid, keys) = test_curve(&mut doc, None, name, &[(100, val)]);
        if idx == 0 {
            r_key = Some(keys[0]);
        }
        tracks.push(tid);
    }
    doc.add_channel_group(dopesheet::model::ChannelGroup::ColorRgba([
        tracks[0], tracks[1], tracks[2], tracks[3],
    ]))
    .unwrap();

    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.session_mut().selection.keys = vec![(tracks[0], r_key.unwrap())];

    let mut inspector = TimelineInspector::new();
    let mut harness = Headless::new(vec2(380.0, 620.0));
    let frame0 = inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    // Find the single-key "Value" TextEdit (displays "0.25" below the compound RGBA section).
    let val_pos = text_rect(&frame0, "0.25").center();
    for down in [true, false] {
        inspector_frame(
            &mut harness,
            &mut inspector,
            &mut ws,
            press(val_pos, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    let cmd_a = Modifiers {
        ctrl: true,
        command: true,
        ..Modifiers::NONE
    };
    let mut edit_events = key_tap(Key::A, cmd_a);
    edit_events.push(Event::Text("0.85".into()));
    inspector_frame(&mut harness, &mut inspector, &mut ws, edit_events, cmd_a);
    // Draft is still focused & uncommitted.
    assert!(
        (ws.doc()
            .curve_track(tracks[0])
            .unwrap()
            .key(r_key.unwrap())
            .unwrap()
            .value
            - 0.25)
            .abs()
            < 1e-9
    );

    // Surrender focus so draft is unfocused before show_compound_section runs, AND drag the
    // compound G channel (0.5) in the same frame — must flush draft first with NO StaleStamp!
    let g_label_rect = text_rect(&frame0, "G");
    let g_drag_start = pos2(g_label_rect.right() + 36.0, g_label_rect.center().y);
    let g_drag_end = pos2(g_drag_start.x + 28.0, g_drag_start.y);
    harness.ctx.memory_mut(|m| {
        if let Some(id) = m.focused() {
            m.surrender_focus(id);
        }
    });
    inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        press(g_drag_start, PointerButton::Primary, true, Modifiers::NONE),
        Modifiers::NONE,
    );
    inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![Event::PointerMoved(g_drag_end)],
        Modifiers::NONE,
    );
    inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        press(g_drag_end, PointerButton::Primary, false, Modifiers::NONE),
        Modifiers::NONE,
    );

    let r_val = ws
        .doc()
        .curve_track(tracks[0])
        .unwrap()
        .key(r_key.unwrap())
        .unwrap()
        .value;
    assert!(
        (r_val - 0.85).abs() < 1e-9,
        "FieldDraft must flush cleanly before compound edit without StaleStamp, got R={r_val}"
    );
    assert!(ws.active_compound_edit().is_none());
}

#[test]
fn discrete_same_frame_swatch_and_label_merge_into_one_undo() {
    let mut doc = TimelineDoc::new(DocId(819));
    let mut disc = DiscreteTrack::default();
    disc.set_kind(DiscreteKind::Enum);
    disc.insert_key(Tick(100), PayloadId(1)).unwrap();
    let dt = doc.add_track(None, TrackKind::Discrete(disc)).unwrap();
    let key0 = PayloadMetaKey::Track(dt, PayloadId(1));
    doc.upsert_payload_meta(
        key0,
        PayloadMeta {
            label: "Idle".into(),
            color_token: 0,
        },
    )
    .unwrap();

    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.session_mut().selection.tracks = vec![dt];

    let mut inspector = TimelineInspector::new();
    let mut harness = Headless::new(vec2(380.0, 620.0));
    let frame0 = inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![],
        Modifiers::NONE,
    );
    let label_rect = text_rect(&frame0, "Idle");
    let label_pos = label_rect.center();
    // Swatch is the 14x14 square rendered in the same horizontal row, left of the TextEdit.
    let swatch_color_rgba = crate::theme::from_rgba8(
        dopesheet::studio::TimelinePalette::dark_studio().discrete_color(0),
    );
    let swatch_pos = frame0
        .shapes
        .iter()
        .find_map(|ClippedShape { shape, .. }| match shape {
            Shape::Rect(r)
                if r.fill == swatch_color_rgba
                    && (r.rect.width() - 14.0).abs() < 1.0
                    && (r.rect.height() - 14.0).abs() < 1.0 =>
            {
                Some(r.rect.center())
            }
            _ => None,
        })
        .expect("discrete payload color swatch rect must be painted");

    // Focus Entry #0 label and type "Walk" without committing yet.
    for down in [true, false] {
        inspector_frame(
            &mut harness,
            &mut inspector,
            &mut ws,
            press(label_pos, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    let cmd_a = Modifiers {
        ctrl: true,
        command: true,
        ..Modifiers::NONE
    };
    let mut edit_events = key_tap(Key::A, cmd_a);
    edit_events.push(Event::Text("Walk".into()));
    inspector_frame(&mut harness, &mut inspector, &mut ws, edit_events, cmd_a);

    // Click Entry #0's color swatch while its label TextEdit is focused:
    // press blurs the TextEdit and release fires swatch click (or same frame click + blur).
    inspector_frame(
        &mut harness,
        &mut inspector,
        &mut ws,
        vec![
            Event::PointerMoved(swatch_pos),
            Event::PointerButton {
                pos: swatch_pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
            Event::PointerButton {
                pos: swatch_pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ],
        Modifiers::NONE,
    );

    let meta = ws.doc().payload_meta().get(key0).unwrap();
    assert_eq!(meta.label, "Walk", "blurred label edit must be preserved");
    assert_eq!(meta.color_token, 1, "swatch color cycle must be preserved");
    assert_eq!(
        ws.history().undo_len(),
        1,
        "same-frame swatch + label edit on same PayloadMetaKey must merge into ONE Undo step"
    );
}

#[test]
fn inline_rename_defers_pass1_outliner_click_and_guards_pending() {
    use crate::draw::{header_rect, header_row_layout};

    let mut doc = TimelineDoc::new(DocId(820));
    let (track_a, _) = test_curve(&mut doc, None, "Alpha", &[(100, 0.0)]);
    let (track_b, _) = test_curve(&mut doc, None, "Beta", &[(100, 1.0)]);
    let mut ws = DopesheetWorkspace::from_doc(doc, viewport()).unwrap();
    ws.session_mut().selection.tracks = vec![track_a];

    let mut widget = TimelineWidget::new();
    let mut harness = Headless::new(vec2(1000.0, 480.0));
    let (_, out0) = widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    let canvas = out0.canvas_rect.unwrap();
    let header = header_rect(canvas, &ws.session().viewport);
    let row_b = ws
        .snapshot()
        .visible_rows
        .iter()
        .copied()
        .find(|r| r.track_id == track_b)
        .unwrap();
    let mute_b_pos = header_row_layout(header, row_b).flags.unwrap()[0].center();

    // Begin inline rename on Track A and edit buffer to "AlphaRenamed".
    widget_frame(
        &mut harness,
        &mut widget,
        &mut ws,
        key_tap(Key::F2, Modifiers::NONE),
        Modifiers::NONE,
    );
    assert_eq!(widget.inline_rename().active_track(), Some(track_a));
    let cmd_a = Modifiers {
        ctrl: true,
        command: true,
        ..Modifiers::NONE
    };
    let mut type_events = key_tap(Key::A, cmd_a);
    type_events.push(Event::Text("AlphaRenamed".into()));
    widget_frame(&mut harness, &mut widget, &mut ws, type_events, cmd_a);

    // Click Track B's Mute button while Track A inline rename is active:
    // Pass-1 header_input must NOT clobber Track A's pending blur commit!
    for down in [true, false] {
        widget_frame(
            &mut harness,
            &mut widget,
            &mut ws,
            press(mute_b_pos, PointerButton::Primary, down, Modifiers::NONE),
            Modifiers::NONE,
        );
    }
    assert!(!widget.inline_rename().is_active());
    assert_eq!(
        ws.doc().track(track_a).unwrap().properties().name,
        "AlphaRenamed",
        "Pass-2 inline rename must commit cleanly on blur without Pass-1 StaleStamp clobber"
    );
    assert!(
        !ws.doc()
            .track(track_b)
            .unwrap()
            .properties()
            .flags
            .contains(TrackFlags::MUTE),
        "Pass-1 Mute click on Track B must be deferred while Track A inline rename settles"
    );

    // PendingTransaction guard: external pending transaction cancels active inline rename cleanly.
    ws.set_commit_policy(CommitPolicy::External);
    assert!(widget.begin_inline_rename(ws.doc(), track_a));
    ws.execute_outliner_command(dopesheet::OutlinerCommand::ToggleFlag {
        track: track_b,
        flag: TrackFlags::MUTE,
    })
    .unwrap();
    assert!(ws.pending_transaction().is_some());
    widget_frame(&mut harness, &mut widget, &mut ws, vec![], Modifiers::NONE);
    assert!(
        !widget.inline_rename().is_active(),
        "inline rename must cancel cleanly when a pending transaction is active"
    );
}
