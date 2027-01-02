use alloc::vec;

use crate::curve::{Interpolation, KeyTangent, QuatInterp, TangentFlags, TangentMode};
use crate::error::CoreError;
use crate::id::{PayloadId, ScalarCurveRef};
use crate::interaction::hit::clip_warp_point_canvas_y;
use crate::interaction::spatial::GraphSpatialIndex;
use crate::interaction::{
    CageHandle, CaptureEffect, CurveSculptMode, DragFeedbackKind, GestureKind, HitTarget,
    HoverTarget, LoopEdge, MarkerEdge, RetimePivotMode, TimeExtend, TimeExtendSide,
    TimelineCommand,
};
#[cfg(feature = "nle")]
use crate::interaction::{EditToolMode, PendingAction};
use crate::model::{
    Clip, ClipTimeWarp, CurveKey, CurveTrack, DiscreteTrack, Marker, MarkerTrack, QuatTrack,
    TrackFlags, TrackKind, TrackProperties,
};
use crate::time::{FrameRate, Tick};
use crate::transaction::HistoryStack;
use crate::view::{
    CurveIsolationMode, QuatGraphMode, TimelineViewSnapshot, TrackFilter, ViewMode, Viewport2D,
    YAxisMode, build_view_snapshot,
};

use super::*;

#[test]
fn s3_p1_1_gesture_lifecycle_breakdown_and_sculpt_never_wedge_awaiting_commit() {
    let mut doc = setup(1001);
    let (track, ids) = add_curve(&mut doc, None, [key(0, 0.0), key(50, 8.0), key(100, 10.0)]);
    let mut view = session(1);

    // 1. Breakdown commit after enter_awaiting_commit clears frozen state.
    view.begin_breakdown_scrub(&mut doc, &[track], Tick(25), None)
        .unwrap();
    assert!(view.update_breakdown_scrub(&mut doc, 0.75).unwrap());
    assert!(view.enter_awaiting_commit());
    assert!(view.is_awaiting_commit());
    assert!(matches!(
        view.update_breakdown_scrub(&mut doc, 0.25),
        Err(CoreError::EditRejected(_))
    ));
    let proposal = view.commit_breakdown_scrub(&mut doc).unwrap();
    assert!(proposal.is_some());
    assert!(!view.is_awaiting_commit());
    assert_eq!(view.active_gesture(), None);

    // 2. Breakdown cancel after enter_awaiting_commit clears frozen state.
    view.begin_breakdown_scrub(&mut doc, &[track], Tick(25), None)
        .unwrap();
    view.update_breakdown_scrub(&mut doc, 0.2).unwrap();
    assert!(view.enter_awaiting_commit());
    assert!(view.is_awaiting_commit());
    assert!(view.cancel_breakdown_scrub(&mut doc).unwrap());
    assert!(!view.is_awaiting_commit());
    assert_eq!(view.active_gesture(), None);

    // 3. CurveSculpt commit after enter_awaiting_commit clears frozen state.
    view.begin_curve_sculpt(&mut doc, &[(track, ids[1])], CurveSculptMode::PushPull)
        .unwrap();
    view.update_curve_sculpt(&mut doc, 1.5).unwrap();
    assert!(view.enter_awaiting_commit());
    assert!(view.is_awaiting_commit());
    assert!(matches!(
        view.update_curve_sculpt(&mut doc, 1.8),
        Err(CoreError::EditRejected(_))
    ));
    assert!(view.prepare_curve_sculpt_commit(&doc).unwrap().is_some());
    let sculpt_prop = view.commit_curve_sculpt(&mut doc).unwrap();
    assert!(sculpt_prop.is_some());
    assert!(!view.is_awaiting_commit());
    assert_eq!(view.active_gesture(), None);

    // 4. CurveSculpt cancel after enter_awaiting_commit clears frozen state.
    view.begin_curve_sculpt(&mut doc, &[(track, ids[1])], CurveSculptMode::PushPull)
        .unwrap();
    view.update_curve_sculpt(&mut doc, 1.5).unwrap();
    assert!(view.enter_awaiting_commit());
    assert!(view.is_awaiting_commit());
    assert!(view.cancel_curve_sculpt(&mut doc).unwrap());
    assert!(!view.is_awaiting_commit());
    assert_eq!(view.active_gesture(), None);
}

#[test]
fn s3_p1_2_finish_error_releases_pointer_capture_for_curve_and_marker() {
    let mut doc = setup(1002);
    let (curve_track, _) = add_curve(&mut doc, None, [key(50, 0.0), key(150, 2.0)]);
    let marker_track = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let m_id = doc
        .add_marker(
            marker_track,
            Marker::new(
                range(80, 140),
                PayloadId(1),
                alloc::string::String::from("M1"),
            ),
        )
        .unwrap();

    let mut view = session(1);
    view.profile.drag_threshold_px = 0.0;
    let row0_y = view.viewport.layout.ruler_height_px + view.viewport.layout.row_height_px * 0.5;
    let row1_y = view.viewport.layout.ruler_height_px + view.viewport.layout.row_height_px * 1.5;

    // 1. Curve drag: corrupt lease externally, then call finish() directly -> Err AND queues capture release.
    let lease = begin(&mut view, &mut doc, (50.0, row0_y));
    view.handle_input(&mut doc, motion((70.0, row0_y))).unwrap();
    assert_eq!(view.captured_button(), Some(PointerButton::Primary));
    doc.cancel_lease(lease).unwrap();
    let mut out = InputOutcome::default();
    assert!(view.finish(&mut doc, &mut out).is_err());
    assert_eq!(view.captured_button(), None);
    assert_eq!(
        view.take_pending_capture_release(),
        CaptureEffect::Release(PointerButton::Primary)
    );

    // 2. Marker drag: corrupt lease externally, then call finish() directly -> Err AND queues capture release.
    let _ = (curve_track, m_id);
    let lease = begin(&mut view, &mut doc, (110.0, row1_y));
    view.handle_input(&mut doc, motion((130.0, row1_y)))
        .unwrap();
    assert_eq!(view.captured_button(), Some(PointerButton::Primary));
    doc.cancel_lease(lease).unwrap();
    let mut out = InputOutcome::default();
    assert!(view.finish(&mut doc, &mut out).is_err());
    assert_eq!(view.captured_button(), None);
    assert_eq!(
        view.take_pending_capture_release(),
        CaptureEffect::Release(PointerButton::Primary)
    );
}

#[cfg(feature = "nle")]
#[test]
fn s3_p1_3_razor_tool_first_dispatch_never_falls_through() {
    let mut doc = setup(1003);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let (_curve_track, _) = add_curve(&mut doc, Some(group), [key(60, 0.0), key(160, 2.0)]);
    let marker_track = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    doc.add_marker(
        marker_track,
        Marker::new(
            range(40, 120),
            PayloadId(1),
            alloc::string::String::from("Sec"),
        ),
    )
    .unwrap();
    let ct1 = clip_track(&mut doc);
    let ct2 = clip_track(&mut doc);
    let _c1 = clip(&mut doc, ct1, 20, 200);
    let _c2 = clip(&mut doc, ct2, 20, 200);

    let mut view = session(1);
    view.profile.drag_threshold_px = 0.0;
    view.tool_mode = EditToolMode::Razor;
    let r = view.viewport.layout.ruler_height_px;
    let h = view.viewport.layout.row_height_px;
    let row_y = |i: usize| r + (i as f32 + 0.5) * h;

    // Row 0 = Group (summary key at x=60), Row 1 = Curve (key at x=60), Row 2 = Marker (40..120),
    // Row 3 = ClipTrack 1, Row 4 = ClipTrack 2.
    for &(x, y) in &[
        (60.0, row_y(0)),  // SummaryKey
        (60.0, row_y(1)),  // Curve Key
        (80.0, row_y(2)),  // Marker body
        (120.0, row_y(2)), // MarkerEdge::End
        (300.0, row_y(1)), // Empty space in curve row (no shift)
    ] {
        let out = view
            .handle_input(&mut doc, down((x, y), Modifiers::default()))
            .unwrap();
        assert_eq!(
            view.active_gesture(),
            None,
            "Razor must never start a drag/marquee at ({x}, {y})"
        );
        assert!(out.pending_action.is_none());
        assert_eq!(out.cursor, crate::interaction::CursorHint::NotAllowed);
        assert!(view.selection.is_empty());
    }

    // Plain click on valid clip splits just that clip.
    let split_one = view
        .handle_input(&mut doc, down((100.0, row_y(3)), Modifiers::default()))
        .unwrap();
    assert_eq!(view.active_gesture(), None);
    assert!(matches!(
        split_one.pending_action,
        Some(PendingAction::Timeline {
            label: "Razor split clip",
            ..
        })
    ));

    // Shift+Click cuts all eligible clip tracks even when clicking on a curve key or empty row!
    let split_all = view
        .handle_input(
            &mut doc,
            down(
                (100.0, row_y(1)),
                Modifiers {
                    shift: true,
                    ..Default::default()
                },
            ),
        )
        .unwrap();
    assert_eq!(view.active_gesture(), None);
    assert!(matches!(
        split_all.pending_action,
        Some(PendingAction::Timeline {
            label: "Razor split all tracks",
            ..
        })
    ));
}

#[test]
fn s3_p1_4_and_p2_11_quat_graph_hit_marquee_and_frame_selection() {
    let mut doc = setup(1004);
    let mut qt = QuatTrack::default();
    let q0 = [0.0, 0.0, 0.0, 1.0];
    let q1 = [0.0, 0.707_106_781_186_547_5, 0.0, 0.707_106_781_186_547_5];
    let k0 = qt.insert_key(Tick(50), q0, QuatInterp::Slerp).unwrap();
    let k1 = qt
        .insert_key(
            Tick(50 + crate::time::FLICKS_PER_SECOND),
            q1,
            QuatInterp::Slerp,
        )
        .unwrap();
    let qtrack = doc.add_track(None, TrackKind::Quat(qt)).unwrap();

    let mut view = session(1);
    view.viewport = Viewport2D {
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        },
        time_min: Tick(0).into(),
        time_spanned: (crate::time::FLICKS_PER_SECOND * 2) as f64,
        canvas_px: (400.0, 300.0),
        value_min: -1.5,
        value_max: 1.5,
        quat_graph_mode: QuatGraphMode::ComponentsXyzw,
        ..Viewport2D::default()
    };

    // 1. ComponentsXyzw: every projected VisibleGraphKey is hittable (spatial & brute-force).
    let mut snap = TimelineViewSnapshot::default();
    build_view_snapshot(
        &mut doc,
        view.read_view(),
        &view.viewport,
        &view.overlay_input(),
        &mut snap,
    )
    .unwrap();
    assert_ne!(snap.graph_keys.len(), 0);
    for vk in &snap.graph_keys {
        let pt = (vk.position_px[0], vk.position_px[1]);
        let hit = view.hit_test(&doc, pt);
        let bf = view.hit_test_brute_force(&doc, pt);
        assert_eq!(hit, bf);
        assert!(
            matches!(hit, HitTarget::Key { track, keys } if track == qtrack && keys.primary == vk.key_id),
            "expected quat key hit at {pt:?}, got {hit:?}"
        );
    }

    // 2. Marquee in Graph Editor selects QuatTrack keys!
    let vk1 = snap
        .graph_keys
        .iter()
        .find(|k| k.key_id == k1)
        .expect("k1 projected");
    view.profile.drag_threshold_px = 0.0;
    let p_a = (vk1.position_px[0] - 10.0, vk1.position_px[1] - 10.0);
    let p_b = (vk1.position_px[0] + 10.0, vk1.position_px[1] + 10.0);
    view.handle_input(&mut doc, down(p_a, Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion(p_b)).unwrap();
    view.handle_input(&mut doc, up(p_b)).unwrap();
    assert!(view.selection.keys.contains(&(qtrack, k1)));

    // 3. AngularVelocityDeg mode: projected key is hittable AND FrameSelection fits deg/s!
    view.viewport.quat_graph_mode = QuatGraphMode::AngularVelocityDeg;
    view.viewport.value_min = -10.0;
    view.viewport.value_max = 120.0;
    build_view_snapshot(
        &mut doc,
        view.read_view(),
        &view.viewport,
        &view.overlay_input(),
        &mut snap,
    )
    .unwrap();
    assert_eq!(snap.graph_keys.len(), 2);
    for vk in &snap.graph_keys {
        let pt = (vk.position_px[0], vk.position_px[1]);
        assert!(matches!(
            view.hit_test(&doc, pt),
            HitTarget::Key { track, keys } if track == qtrack && keys.primary == vk.key_id
        ));
    }

    // FrameSelection on QuatTrack keys frames the ~90 deg/s angular velocity value cleanly.
    view.selection.keys = vec![(qtrack, k0), (qtrack, k1)];
    view.viewport.value_min = -500.0;
    view.viewport.value_max = -400.0;
    assert!(view.frame_selection(&doc).unwrap());
    assert!(
        view.viewport.value_min < 90.0 && view.viewport.value_max > 90.0,
        "expected value bounds to frame ~90 deg/s, got [{}, {}]",
        view.viewport.value_min,
        view.viewport.value_max
    );
}

#[test]
fn s3_p1_5_ruler_pinned_markers_clip_warp_keys_and_dual_ruler_height() {
    let mut doc = setup(1005);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let pinned_track = doc
        .add_track(Some(group), TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let rm_id = doc
        .add_marker(
            pinned_track,
            Marker::new(
                range(80, 180),
                PayloadId(7),
                alloc::string::String::from("Act I"),
            ),
        )
        .unwrap();
    doc.set_track_properties(
        pinned_track,
        TrackProperties {
            flags: TrackFlags::RULER_PINNED,
            ..TrackProperties::default()
        },
    )
    .unwrap();

    // Clip with TimeWarp::Curve overlay
    let (warp_track, warp_ids) = add_curve(
        &mut doc,
        None,
        [key(0, 0.0), key(50, 100.0), key(100, 100.0)],
    );
    let ct = clip_track(&mut doc);
    let mut c = Clip::new(range(50, 150), Tick(0), FrameRate::default(), PayloadId(1)).unwrap();
    c.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp_track));
    let clip_id = doc.add_clip(ct, c).unwrap();

    let mut view = session(1);
    view.profile.drag_threshold_px = 0.0;
    // Collapse parent group: ruler-pinned marker MUST still be hittable & draggable in ruler ribbon!
    view.toggle_collapsed(&doc, group).unwrap();

    let loop_h = view.viewport.layout.loop_bar_height_px();
    let section_h = view.viewport.layout.section_bar_height_px(true);
    let sec_y = loop_h + section_h * 0.5;
    assert_eq!(
        view.hit_test(&doc, (130.0, sec_y)),
        HitTarget::Marker {
            track: pinned_track,
            marker: rm_id,
        }
    );
    assert_eq!(
        view.hit_test(&doc, (180.0, sec_y)),
        HitTarget::MarkerEdge {
            track: pinned_track,
            marker: rm_id,
            edge: MarkerEdge::End,
        }
    );
    // Hovering updates HoverTarget::Marker
    view.handle_input(&mut doc, motion((130.0, sec_y))).unwrap();
    assert_eq!(
        view.hovered(),
        Some(HoverTarget::Marker {
            track_id: pinned_track,
            marker_id: rm_id,
        })
    );
    // Dragging the collapsed RULER_PINNED marker succeeds!
    view.handle_input(&mut doc, down((130.0, sec_y), Modifiers::default()))
        .unwrap();
    assert_eq!(view.active_gesture(), Some(GestureKind::MoveMarkers));
    view.cancel_gesture(&mut doc).unwrap();

    // ClipWarpKey hit-test matches projected VisibleClipWarpPoint when show_clip_warp_overlay == true
    view.show_clip_warp_overlay = true;
    let mut snap = TimelineViewSnapshot::default();
    build_view_snapshot(
        &mut doc,
        view.read_view(),
        &view.viewport,
        &view.overlay_input(),
        &mut snap,
    )
    .unwrap();
    let wp = snap
        .clip_warp_points
        .iter()
        .find(|p| p.key_id == warp_ids[1])
        .expect("middle warp knot projected");
    let vc = snap
        .clips
        .iter()
        .find(|c| c.clip_id == clip_id)
        .expect("clip projected");
    let wy = clip_warp_point_canvas_y(
        f64::from(vc.row_y),
        f64::from(vc.row_y + vc.height),
        f64::from(wp.y_norm),
    ) as f32;
    assert_eq!(
        view.hit_test(&doc, (wp.x_px, wy)),
        HitTarget::ClipWarpKey {
            track: ct,
            clip: clip_id,
            warp_track,
            key: warp_ids[1],
            tick: Tick(50),
        }
    );
    view.handle_input(&mut doc, motion((wp.x_px, wy))).unwrap();
    assert_eq!(
        view.hovered(),
        Some(HoverTarget::ClipWarpKey {
            track_id: ct,
            clip_id,
            warp_track_id: warp_track,
            key_id: warp_ids[1],
        })
    );

    // Turning off overlay restores ClipBody hit
    view.show_clip_warp_overlay = false;
    assert_eq!(
        view.hit_test(&doc, (wp.x_px, wy)),
        HitTarget::ClipBody {
            track: ct,
            clip: clip_id,
        }
    );

    // Secondary ruler strip inside [ruler_height_px, effective_ruler_height_px) hits Ruler / Playhead.
    view.viewport.secondary_ruler_mode = Some(crate::time::ruler::RulerMode::Seconds);
    view.playback_mut().seek(Tick(220).into());
    let sec_ruler_y = view.viewport.layout.ruler_height_px + 6.0;
    assert!(sec_ruler_y < view.viewport.effective_ruler_height_px());
    assert_eq!(
        view.hit_test(&doc, (220.0, sec_ruler_y)),
        HitTarget::Playhead
    );
    assert_eq!(view.hit_test(&doc, (300.0, sec_ruler_y)), HitTarget::Ruler);
}

#[test]
fn s3_p1_6_and_p2_9_skew_time_flat_normalized_and_tangent_overflow_guards() {
    let mut doc = setup(1006);
    let bezier = |tick: i64, value: f64, in_dt: f64, in_dv: f64, out_dt: f64, out_dv: f64| {
        CurveKey::new(
            Tick(tick),
            value,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Aligned,
                flags: TangentFlags::WEIGHTED,
                in_dt,
                in_dv,
                out_dt,
                out_dv,
            },
        )
    };
    let (track_a, ids_a) = add_curve(
        &mut doc,
        None,
        [
            bezier(50, 0.0, -10.0, 0.0, 10.0, 2.0),
            bezier(150, 10.0, -10.0, -2.0, 10.0, 0.0),
        ],
    );
    // Flat track B with non-zero vertical tangents: in Normalized mode raw_delta(max - min) == 0.0!
    let (track_b, ids_b) = add_curve(
        &mut doc,
        None,
        [
            bezier(50, 5.0, -10.0, 1.5, 10.0, -1.5),
            bezier(150, 5.0, -10.0, 1.5, 10.0, -1.5),
        ],
    );

    let mut view = session(1);
    view.profile.drag_threshold_px = 0.0;
    view.retime_cage_enabled = true;
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Normalized,
    };
    view.selection.keys = vec![
        (track_a, ids_a[0]),
        (track_a, ids_a[1]),
        (track_b, ids_b[0]),
        (track_b, ids_b[1]),
    ];

    let pane = view.viewport.pane_y_ranges().graph.unwrap();
    let mid_y = f32::midpoint(pane.0, pane.1);
    assert_eq!(
        view.hit_test(&doc, (150.0, mid_y)),
        HitTarget::RetimeCageHandle(CageHandle::Right)
    );
    // Alt+Drag Right cage handle triggers SkewTime across both tracks.
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    view.handle_input(&mut doc, down((150.0, mid_y), alt))
        .unwrap();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (200.0, mid_y),
            modifiers: alt,
        },
    )
    .unwrap();
    for (_, k) in preview_keys(&doc, track_b, view.read_view()) {
        assert!(k.value.is_finite());
        assert!(k.tangent.in_dt.is_finite());
        assert!(k.tangent.out_dt.is_finite());
        assert!(k.tangent.in_dv.is_finite());
        assert!(k.tangent.out_dv.is_finite());
    }
    view.cancel_gesture(&mut doc).unwrap();

    // P2-9: Tangent drag with tiny selected_t and huge opposite_t must never produce NaN/Inf.
    let (track_c, ids_c) = add_curve(
        &mut doc,
        None,
        [
            bezier(50, 0.0, -10.0, 0.0, 10.0, 0.0),
            bezier(150, 0.0, -1e300, 1.0, 1e-305, 1.0),
            bezier(250, 0.0, -10.0, 0.0, 10.0, 0.0),
        ],
    );
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.retime_cage_enabled = false;
    view.selection.keys = vec![(track_c, ids_c[1])];
    // Outgoing handle sits near (150, mid_y - something); drag vertically to trigger aligned solve.
    let hy = crate::view::ValueAxis::new(pane.0, pane.1, -3.0, 3.0)
        .unwrap()
        .value_to_y(1.0) as f32;
    assert_eq!(
        view.hit_test(&doc, (150.0, hy)),
        HitTarget::TangentHandle {
            track: track_c,
            key: ids_c[1],
            side: crate::interaction::HandleSide::Out,
        }
    );
    view.handle_input(&mut doc, down((150.0, hy), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((150.0, hy - 20.0)))
        .unwrap();
    let (_, k_mid) = preview_keys(&doc, track_c, view.read_view())
        .into_iter()
        .find(|&(id, _)| id == ids_c[1])
        .unwrap();
    assert!(k_mid.tangent.in_dt.is_finite());
    assert!(k_mid.tangent.in_dv.is_finite());
    assert!(k_mid.tangent.out_dt.is_finite());
    assert!(k_mid.tangent.out_dv.is_finite());
}

#[test]
fn s3_p1_7_cage_invalidates_on_pinned_curves_and_isolation_toggle() {
    let mut doc = setup(1007);
    let (track_a, ids_a) = add_curve(&mut doc, None, [key(40, 0.0), key(100, 2.0)]);
    let (track_b, ids_b) = add_curve(&mut doc, None, [key(200, 0.0), key(300, 2.0)]);

    let mut view = session(1);
    view.retime_cage_enabled = true;
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.selection.keys = vec![
        (track_a, ids_a[0]),
        (track_a, ids_a[1]),
        (track_b, ids_b[0]),
        (track_b, ids_b[1]),
    ];

    view.refresh_cage(&doc);
    let full_cage = view.overlay_input().retime_cage.expect("full cage");
    assert_eq!(
        (full_cage.min_tick, full_cage.max_tick),
        (Tick(40), Tick(300))
    );

    // Pin track_a and switch to SoloPinned without mutating selection or doc.
    view.toggle_pin_curve(track_a);
    view.set_curve_isolation(CurveIsolationMode::SoloPinned);
    view.refresh_cage(&doc);
    let solo_cage = view.overlay_input().retime_cage.expect("solo cage");
    assert_eq!(
        (solo_cage.min_tick, solo_cage.max_tick),
        (Tick(40), Tick(100))
    );

    // Restore CurveIsolationMode::Off -> cage immediately expands back to 40..300.
    view.set_curve_isolation(CurveIsolationMode::Off);
    view.refresh_cage(&doc);
    let restored = view.overlay_input().retime_cage.expect("restored cage");
    assert_eq!(
        (restored.min_tick, restored.max_tick),
        (Tick(40), Tick(300))
    );
}

#[test]
fn s3_p2_8_marquee_scrolled_off_rows_and_split_pane_isolation() {
    // Part A: Split pane isolation
    let mut doc = setup(1008);
    let (t0, ids0) = add_curve(&mut doc, None, [key(100, 0.0)]);
    let (t1, ids1) = add_curve(&mut doc, None, [key(100, 2.5)]);
    let ct = clip_track(&mut doc);
    let cid = clip(&mut doc, ct, 80, 140);

    let mut view = session(1);
    view.profile.drag_threshold_px = 0.0;
    view.viewport.mode = ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Raw,
    };
    let panes = view.viewport.pane_y_ranges();
    let sheet = panes.dopesheet.unwrap();
    let graph = panes.graph.unwrap();
    let r = sheet.0;
    let h = view.viewport.layout.row_height_px;

    // Start marquee in DopeSheet (covering row 0 only at top) and drag past divider into Graph pane!
    // Must NOT leak t1's key from the Graph pane if row 1 is outside or clip from DopeSheet when starting in Graph.
    // Specifically: start in Graph pane near t1 (value 2.5 is near top of graph pane) and drag UP into DopeSheet!
    let graph_y_t1 = crate::view::ValueAxis::new(graph.0, graph.1, -3.0, 3.0)
        .unwrap()
        .value_to_y(2.5) as f32;
    view.handle_input(
        &mut doc,
        down((70.0, graph_y_t1 + 6.0), Modifiers::default()),
    )
    .unwrap();
    view.handle_input(&mut doc, motion((150.0, r + 2.0)))
        .unwrap();
    view.handle_input(&mut doc, up((150.0, r + 2.0))).unwrap();
    assert!(view.selection.keys.contains(&(t1, ids1[0])));
    assert!(
        !view.selection.keys.contains(&(t0, ids0[0])),
        "Graph marquee dragged up into DopeSheet must not select DopeSheet row 0 key"
    );
    assert!(
        !view.selection.clips.contains(&cid),
        "Graph marquee dragged up into DopeSheet must not select DopeSheet clip"
    );

    // Conversely, start marquee in DopeSheet on row 0 and drag DOWN into Graph pane:
    // Row 0 covers t0; row 1 covers t1 in DopeSheet too, so shift t1 down to row 4 out of sheet pane!
    // Even simpler: scroll sheet so row 0 is visible and t1 is below sheet.1 (scrolled off bottom of sheet),
    // while t1 IS visible in Graph pane!
    let mut doc2 = setup(1009);
    let mut tracks = alloc::vec::Vec::new();
    for i in 0..10 {
        tracks.push(add_curve(
            &mut doc2,
            None,
            [key(100, if i == 9 { 0.0 } else { 2.8 })],
        ));
    }
    let mut view2 = session(2);
    view2.profile.drag_threshold_px = 0.0;
    view2.viewport.mode = ViewMode::Split {
        split_ratio: 0.4,
        y_mode: YAxisMode::Raw,
    };
    let panes2 = view2.viewport.pane_y_ranges();
    let sheet2 = panes2.dopesheet.unwrap();
    let graph2 = panes2.graph.unwrap();
    // Row 9 is completely below sheet2.1, yet its value (0.0) sits dead-center in graph2!
    let graph2_mid = f32::midpoint(graph2.0, graph2.1);
    view2
        .handle_input(
            &mut doc2,
            down((70.0, sheet2.0 + 2.0), Modifiers::default()),
        )
        .unwrap();
    view2
        .handle_input(&mut doc2, motion((130.0, graph2_mid + 20.0)))
        .unwrap();
    view2
        .handle_input(&mut doc2, up((130.0, graph2_mid + 20.0)))
        .unwrap();
    assert!(
        !view2
            .selection
            .keys
            .contains(&(tracks[9].0, tracks[9].1[0])),
        "DopeSheet marquee dragged into Graph pane must NOT leak scrolled-off row 9's Graph key"
    );

    // Part B: Scrolled-off rows inside a vertically-scrolled DopeSheet marquee stay selected!
    let mut view3 = session(3);
    view3.profile.drag_threshold_px = 0.0;
    view3.viewport.mode = ViewMode::DopeSheet;
    view3.viewport.canvas_px = (400.0, 140.0); // fits ~4 rows below ruler
    let top3 = view3.viewport.layout.ruler_height_px;
    // Begin marquee at row 0 (top3 + 4.0)
    view3
        .handle_input(&mut doc2, down((70.0, top3 + 4.0), Modifiers::default()))
        .unwrap();
    // Scroll down by 4 rows so row 0 scrolls completely off the top of the viewport!
    view3.scroll_tracks(&doc2, h * 4.0).unwrap();
    // Move pointer to bottom of visible pane (covering up through row 7)
    view3
        .handle_input(&mut doc2, motion((130.0, 130.0)))
        .unwrap();
    view3.handle_input(&mut doc2, up((130.0, 130.0))).unwrap();
    assert!(
        view3
            .selection
            .keys
            .contains(&(tracks[0].0, tracks[0].1[0])),
        "Row 0 scrolled above viewport inside active marquee must remain selected"
    );
    assert!(
        view3
            .selection
            .keys
            .contains(&(tracks[5].0, tracks[5].1[0]))
    );
}

#[test]
fn s3_p2_10_collapsed_and_filtered_markers_cannot_be_dragged() {
    let mut doc = setup(1010);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let track_collapsed = doc
        .add_track(Some(group), TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let m_collapsed = doc
        .add_marker(
            track_collapsed,
            Marker::new(
                range(50, 100),
                PayloadId(1),
                alloc::string::String::from("Hidden"),
            ),
        )
        .unwrap();

    let track_vis = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let m_vis = doc
        .add_marker(
            track_vis,
            Marker::new(
                range(50, 100),
                PayloadId(2),
                alloc::string::String::from("Visible"),
            ),
        )
        .unwrap();
    doc.set_track_properties(
        track_vis,
        TrackProperties {
            name: alloc::string::String::from("KeepMe"),
            ..TrackProperties::default()
        },
    )
    .unwrap();

    let mut view = session(1);
    view.profile.drag_threshold_px = 0.0;
    view.selection.markers = vec![m_collapsed, m_vis];
    view.toggle_collapsed(&doc, group).unwrap();

    // Direct activation on collapsed non-ruler-pinned marker is rejected.
    let res = view.activate_marker_drag(
        &mut doc,
        track_collapsed,
        m_collapsed,
        None,
        (75.0, 50.0),
        Tick(75).into(),
        view.viewport,
    );
    assert!(matches!(res, Err(CoreError::EditRejected(_))));

    // Dragging the visible marker in a multi-selection MUST NOT move the collapsed marker!
    let r = view.viewport.layout.ruler_height_px;
    let h = view.viewport.layout.row_height_px;
    let vis_y = r + h * 1.5; // row 0 = collapsed group, row 1 = track_vis
    let mut history = HistoryStack::default();
    view.handle_input_uncontrolled(
        &mut doc,
        &mut history,
        down(
            (75.0, vis_y),
            Modifiers {
                shift: true,
                ..Default::default()
            },
        ),
    )
    .unwrap();
    view.handle_input_uncontrolled(&mut doc, &mut history, motion((105.0, vis_y)))
        .unwrap();
    view.handle_input_uncontrolled(&mut doc, &mut history, up((105.0, vis_y)))
        .unwrap();
    assert_eq!(doc.marker(m_vis).unwrap().range, range(80, 130));
    assert_eq!(
        doc.marker(m_collapsed).unwrap().range,
        range(50, 100),
        "Collapsed marker must remain untouched"
    );

    // Filtered-out marker track is also rejected.
    view.toggle_collapsed(&doc, group).unwrap();
    view.set_track_filter(
        &doc,
        TrackFilter {
            name_query: alloc::string::String::from("KeepMe"),
            ..TrackFilter::default()
        },
    )
    .unwrap();
    let res2 = view.activate_marker_drag(
        &mut doc,
        track_collapsed,
        m_collapsed,
        None,
        (75.0, 50.0),
        Tick(75).into(),
        view.viewport,
    );
    assert!(matches!(res2, Err(CoreError::EditRejected(_))));
}

#[test]
fn v08_work_range_hit_test_drag_and_feedback() {
    let mut doc = setup(1011);
    let mut view = session(1);
    view.profile.drag_threshold_px = 0.0;
    view.set_work_range(Some(range(50, 150)));

    let ribbon_y = view.viewport.layout.loop_bar_height_px() * 0.5;
    assert_eq!(
        view.hit_test(&doc, (50.0, ribbon_y)),
        HitTarget::WorkRangeEdge {
            edge: LoopEdge::Start,
        }
    );
    assert_eq!(
        view.hit_test(&doc, (150.0, ribbon_y)),
        HitTarget::WorkRangeEdge {
            edge: LoopEdge::End,
        }
    );
    assert_eq!(
        view.hit_test(&doc, (100.0, ribbon_y)),
        HitTarget::WorkRangeBody
    );

    // Hover feedback
    view.handle_input(&mut doc, motion((150.0, ribbon_y)))
        .unwrap();
    assert_eq!(
        view.hovered(),
        Some(HoverTarget::WorkRangeEdge { is_end: true })
    );
    view.handle_input(&mut doc, motion((100.0, ribbon_y)))
        .unwrap();
    assert_eq!(view.hovered(), Some(HoverTarget::WorkRangeBody));

    // Drag End edge +40 ticks
    view.handle_input(&mut doc, down((150.0, ribbon_y), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((190.0, ribbon_y)))
        .unwrap();
    assert_eq!(view.active_gesture(), Some(GestureKind::WorkRange));
    assert_eq!(
        view.active_drag_feedback().map(|f| f.kind),
        Some(DragFeedbackKind::WorkRange {
            start: Tick(50),
            end: Tick(190),
        })
    );
    assert_eq!(view.overlay_input().work_range, Some(range(50, 190)));
    view.handle_input(&mut doc, up((190.0, ribbon_y))).unwrap();
    assert_eq!(view.work_range(), Some(range(50, 190)));

    // Slide WorkRange body -20 ticks
    view.handle_input(&mut doc, down((120.0, ribbon_y), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((100.0, ribbon_y)))
        .unwrap();
    view.handle_input(&mut doc, up((100.0, ribbon_y))).unwrap();
    assert_eq!(view.work_range(), Some(range(30, 170)));
}

#[test]
fn v08_time_extend_live_zero_alloc_external_freeze_and_command() {
    let mut doc = setup(1012);
    let (curve_t, _) = add_curve(
        &mut doc,
        None,
        [key(20, 1.0), key(100, 2.0), key(150, 3.0), key(200, 4.0)],
    );
    let mut qt = QuatTrack::default();
    for t in [20, 100, 150, 200] {
        qt.insert_key(Tick(t), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
            .unwrap();
    }
    let quat_t = doc.add_track(None, TrackKind::Quat(qt)).unwrap();
    let mut dt = DiscreteTrack::default();
    for (i, t) in [20, 100, 150, 200].into_iter().enumerate() {
        dt.insert_key(Tick(t), PayloadId(i as u64 + 1)).unwrap();
    }
    let disc_t = doc.add_track(None, TrackKind::Discrete(dt)).unwrap();

    let mut view = session(1);
    assert!(
        view.begin_time_extend(&mut doc, TimeExtendSide::Right, Tick(100))
            .unwrap()
    );
    assert_eq!(view.active_gesture(), Some(GestureKind::TimeExtend));

    // Warm one update, then verify 0 B allocation on live updates!
    assert!(view.update_time_extend(&mut doc, 30).unwrap());
    let alloc = allocation_counter::measure(|| {
        assert!(view.update_time_extend(&mut doc, 50).unwrap());
    });
    assert_eq!(alloc.bytes_total, 0, "live TimeExtend update must be 0 B");
    assert_eq!(
        view.active_drag_feedback().map(|f| f.kind),
        Some(DragFeedbackKind::TimeExtend {
            pivot: Tick(100),
            side: TimeExtendSide::Right,
            delta: Tick(50),
        })
    );
    assert_eq!(
        times(&doc, curve_t, view.read_view()),
        &[Tick(20), Tick(100), Tick(200), Tick(250)]
    );
    assert_eq!(
        doc.resolve_quat_track(quat_t, view.read_view())
            .unwrap()
            .times(),
        &[Tick(20), Tick(100), Tick(200), Tick(250)]
    );
    assert_eq!(
        doc.resolve_discrete_track(disc_t, view.read_view())
            .unwrap()
            .times(),
        &[Tick(20), Tick(100), Tick(200), Tick(250)]
    );

    // Freeze for CommitPolicy::External: update rejects, prepare_time_extend is non-consuming.
    assert!(view.enter_awaiting_commit());
    assert!(view.is_awaiting_commit());
    assert!(matches!(
        view.update_time_extend(&mut doc, 60),
        Err(CoreError::EditRejected(_))
    ));
    let prepared = view
        .prepare_time_extend(&doc)
        .unwrap()
        .expect("prepared time extend");
    assert!(view.is_awaiting_commit()); // Still frozen until host publishes!
    doc.publish_prepared(prepared).unwrap();
    view.sync_document(&mut doc).unwrap();
    assert!(!view.is_awaiting_commit());
    assert_eq!(view.active_gesture(), None);
    assert_eq!(
        doc.curve_track(curve_t).unwrap().times(),
        &[Tick(20), Tick(100), Tick(200), Tick(250)]
    );

    // Cancel path on Left side
    assert!(
        view.begin_time_extend(&mut doc, TimeExtendSide::Left, Tick(100))
            .unwrap()
    );
    view.update_time_extend(&mut doc, -10).unwrap();
    assert!(view.enter_awaiting_commit());
    assert!(view.cancel_time_extend(&mut doc).unwrap());
    assert!(!view.is_awaiting_commit());
    assert_eq!(doc.curve_track(curve_t).unwrap().times()[0], Tick(20));

    // Command path: TimelineCommand::TimeExtend(spec)
    let mut history = HistoryStack::default();
    let mut out = view
        .execute_command(
            &mut doc,
            TimelineCommand::TimeExtend(TimeExtend::new(
                Tick(100),
                TimeExtendSide::Left,
                Tick(-15),
            )),
        )
        .unwrap();
    view.apply_input_outcome(&mut doc, &mut history, &mut out)
        .unwrap();
    assert_eq!(
        doc.curve_track(curve_t).unwrap().times(),
        &[Tick(5), Tick(100), Tick(200), Tick(250)]
    );
    assert_eq!(
        doc.resolve_quat_track(quat_t, ReadView::Committed)
            .unwrap()
            .times(),
        &[Tick(5), Tick(100), Tick(200), Tick(250)]
    );
    assert_eq!(
        doc.resolve_discrete_track(disc_t, ReadView::Committed)
            .unwrap()
            .times(),
        &[Tick(5), Tick(100), Tick(200), Tick(250)]
    );
}

#[test]
fn v08_retime_pivot_mode_custom() {
    let mut doc = setup(1013);
    let (track, ids) = add_curve(&mut doc, None, [key(100, 1.0), key(200, 2.0)]);
    let mut view = session(1);
    view.profile.drag_threshold_px = 0.0;
    view.retime_cage_enabled = true;
    view.retime_pivot_mode = RetimePivotMode::Custom(Tick(50));
    view.selection.keys = vec![(track, ids[0]), (track, ids[1])];

    view.refresh_cage(&doc);
    let cage = view.overlay_input().retime_cage.expect("cage");
    assert_eq!(cage.pivot_tick, Tick(50));

    let row_y = view.viewport.layout.ruler_height_px + view.viewport.layout.row_height_px * 0.5;
    assert_eq!(
        view.hit_test(&doc, (200.0, row_y)),
        HitTarget::RetimeCageHandle(CageHandle::Right)
    );
    view.handle_input(&mut doc, down((200.0, row_y), Modifiers::default()))
        .unwrap();
    // Right edge moves 200 -> 350 relative to Custom pivot 50 => span 150 -> 300 => factor 2.0
    view.handle_input(&mut doc, motion((350.0, row_y))).unwrap();
    assert_eq!(
        view.active_drag_feedback().map(|f| f.kind),
        Some(DragFeedbackKind::ScaleTime {
            pivot: Tick(50),
            factor: 2.0,
        })
    );
    assert_eq!(
        times(&doc, track, view.read_view()),
        &[Tick(150), Tick(350)]
    );
    view.cancel_gesture(&mut doc).unwrap();

    // Changing Custom(Tick) invalidates CageDependencies automatically.
    view.retime_pivot_mode = RetimePivotMode::Custom(Tick(75));
    view.refresh_cage(&doc);
    assert_eq!(
        view.overlay_input().retime_cage.unwrap().pivot_tick,
        Tick(75)
    );
}

#[test]
fn v08_multi_track_insert_key_at_playhead() {
    let mut doc = setup(1014);
    let (c_track, _) = add_curve(&mut doc, None, [key(0, 0.0), key(100, 10.0)]);
    let (locked_track, _) = add_curve(&mut doc, None, [key(0, 0.0), key(100, 10.0)]);
    doc.set_track_properties(
        locked_track,
        TrackProperties {
            flags: TrackFlags::LOCKED,
            ..TrackProperties::default()
        },
    )
    .unwrap();
    let mut qt = QuatTrack::default();
    qt.insert_key(Tick(0), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
        .unwrap();
    qt.insert_key(
        Tick(100),
        [0.0, 0.707_106_781_186_547_5, 0.0, 0.707_106_781_186_547_5],
        QuatInterp::Slerp,
    )
    .unwrap();
    let q_track = doc.add_track(None, TrackKind::Quat(qt)).unwrap();

    let mut dt = DiscreteTrack::default();
    dt.insert_key(Tick(0), PayloadId(42)).unwrap();
    dt.insert_key(Tick(100), PayloadId(99)).unwrap();
    let d_track = doc.add_track(None, TrackKind::Discrete(dt)).unwrap();

    let mut view = session(1);
    view.selection.tracks = vec![c_track, locked_track, q_track, d_track];
    view.playback_mut().seek(Tick(50).into());
    let mut history = HistoryStack::default();
    let mut out = view
        .execute_command(&mut doc, TimelineCommand::InsertKeyAtPlayhead)
        .unwrap();
    view.apply_input_outcome(&mut doc, &mut history, &mut out)
        .unwrap();

    let c = doc.curve_track(c_track).unwrap();
    assert_eq!(c.times(), &[Tick(0), Tick(50), Tick(100)]);
    assert!((c.values()[1] - 5.0).abs() < 1e-9);
    assert_eq!(
        doc.curve_track(locked_track).unwrap().times(),
        &[Tick(0), Tick(100)]
    );

    let q = doc
        .resolve_quat_track(q_track, ReadView::Committed)
        .unwrap();
    assert_eq!(q.times(), &[Tick(0), Tick(50), Tick(100)]);
    assert!(q.quats()[1][1] > 0.3 && q.quats()[1][1] < 0.45);

    let d = doc
        .resolve_discrete_track(d_track, ReadView::Committed)
        .unwrap();
    assert_eq!(d.times(), &[Tick(0), Tick(50), Tick(100)]);
    assert_eq!(d.payloads()[1], PayloadId(42));
}

#[test]
fn v08_graph_spatial_index_brute_force_parity_and_zero_alloc_reuse() {
    let mut doc = setup(1015);
    let bez = |t: i64, v: f64, odt: f64, odv: f64, idt: f64, idv: f64| {
        CurveKey::new(
            Tick(t),
            v,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Free,
                flags: TangentFlags::WEIGHTED,
                in_dt: idt,
                in_dv: idv,
                out_dt: odt,
                out_dv: odv,
            },
        )
    };
    for i in 0..6 {
        let base = -2.0 + f64::from(i) * 0.7;
        add_curve(
            &mut doc,
            None,
            [
                bez(-20, base, 30.0, 1.4, -10.0, 0.0),
                bez(80, base + 0.5, 40.0, -1.6, -30.0, 1.2),
                bez(220, base - 0.3, 30.0, 0.8, -40.0, -1.0),
                bez(360, base + 0.4, 20.0, 0.0, -30.0, 0.4),
            ],
        );
    }
    // Add a QuatTrack too!
    let mut qt = QuatTrack::default();
    qt.insert_key(Tick(40), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
        .unwrap();
    qt.insert_key(Tick(160), [0.5, 0.5, 0.5, 0.5], QuatInterp::Slerp)
        .unwrap();
    qt.insert_key(Tick(300), [0.0, 1.0, 0.0, 0.0], QuatInterp::Slerp)
        .unwrap();
    doc.add_track(None, TrackKind::Quat(qt)).unwrap();

    let mut view = session(1);
    view.viewport = Viewport2D {
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        },
        time_min: Tick(0).into(),
        time_spanned: 400.0,
        canvas_px: (400.0, 280.0),
        value_min: -3.0,
        value_max: 3.0,
        quat_graph_mode: QuatGraphMode::ComponentsXyzw,
        ..Viewport2D::default()
    };

    // Sweep 21×21 = 441 points across the entire Graph pane: spatial MUST match brute-force 100%!
    let pane = view.viewport.pane_y_ranges().graph.unwrap();
    let mut key_hits = 0usize;
    let mut seg_hits = 0usize;
    for ix in 0..=20 {
        let x = 2.0 + ix as f32 * 19.5;
        for iy in 0..=20 {
            let y = pane.0 + 2.0 + iy as f32 * ((pane.1 - pane.0 - 4.0) / 20.0);
            let sp = view.hit_test(&doc, (x, y));
            let bf = view.hit_test_brute_force(&doc, (x, y));
            assert_eq!(sp, bf, "spatial vs brute-force mismatch at ({x}, {y})");
            match sp {
                HitTarget::Key { .. } => key_hits += 1,
                HitTarget::CurveSegment { .. } => seg_hits += 1,
                _ => {}
            }
        }
    }
    assert!(key_hits > 0 && seg_hits > 0);

    // Steady-state cached hit_test allocates 0 B!
    let alloc_hit = allocation_counter::measure(|| {
        for i in 0..32 {
            let _ = view.hit_test(&doc, (50.0 + i as f32 * 8.0, f32::midpoint(pane.0, pane.1)));
        }
    });
    assert_eq!(
        alloc_hit.bytes_total, 0,
        "cached spatial hit_test must be 0 B"
    );

    // Standalone GraphSpatialIndex steady-state rebuild & query allocates 0 B!
    let mut idx = GraphSpatialIndex::new();
    idx.reserve(64, 64);
    let oracle = view.oracle(&doc, true);
    oracle.populate_spatial_index(&mut idx, pane);
    let alloc_rebuild = allocation_counter::measure(|| {
        oracle.populate_spatial_index(&mut idx, pane);
        let mut count = 0usize;
        idx.query_keys_in_radius(80.0, f32::midpoint(pane.0, pane.1), 7.0, |_| count += 1);
        idx.query_segments_in_radius(150.0, f32::midpoint(pane.0, pane.1), 7.0, |_| count += 1);
        let _ = count;
    });
    assert_eq!(
        alloc_rebuild.bytes_total, 0,
        "warm GraphSpatialIndex rebuild + query must be 0 B"
    );
}

#[test]
fn v08_graph_envelope_y_culling_visible_window_zero_alloc_and_parity() {
    let mut doc = setup(1016);
    // Curve A has a spike to v=5 at t=0..10 (inside viewport Y [0..10]), then sits at v=500 in t=500..600!
    let mut ca = CurveTrack::default();
    ca.insert_key(key(0, 5.0)).unwrap();
    ca.insert_key(key(10, 500.0)).unwrap();
    for i in 0..80 {
        ca.insert_key(key(500 + i * 2, 500.0 + (i % 5) as f64))
            .unwrap();
    }
    let track_a = doc.add_track(None, TrackKind::Curve(ca)).unwrap();

    // Curve B sits inside viewport Y [0..10] over t=500..600.
    let (track_b, _) = add_curve(&mut doc, None, [key(500, 2.0), key(600, 8.0)]);
    let _ = track_b;

    let mut view = session(1);
    view.viewport = Viewport2D {
        mode: ViewMode::GraphEditor {
            y_mode: YAxisMode::Raw,
        },
        time_min: Tick(500).into(),
        time_spanned: 100.0,
        canvas_px: (400.0, 280.0),
        value_min: 0.0,
        value_max: 10.0,
        ..Viewport2D::default()
    };

    let mut culled = TimelineViewSnapshot::default();
    build_view_snapshot(
        &mut doc,
        view.read_view(),
        &view.viewport,
        &view.overlay_input(),
        &mut culled,
    )
    .unwrap();
    assert!(
        !culled.graph_keys.iter().any(|k| k.track_id == track_a),
        "Curve A keys at v=500..504 must be Y-culled in [0..10]"
    );
    assert!(
        !culled
            .curve_segments
            .iter()
            .any(|s| s.track_id() == track_a),
        "Curve A segments at v=500..504 must be Y-culled in [0..10]"
    );
    assert!(
        culled.graph_keys.iter().any(|k| k.track_id == track_b),
        "Curve B keys inside [0..10] must remain projected"
    );
    assert!(
        culled
            .curve_segments
            .iter()
            .any(|s| s.track_id() == track_b),
        "Curve B segments inside [0..10] must remain projected"
    );

    // Warmed rebuild allocates 0 B!
    let alloc = allocation_counter::measure(|| {
        build_view_snapshot(
            &mut doc,
            view.read_view(),
            &view.viewport,
            &view.overlay_input(),
            &mut culled,
        )
        .unwrap();
    });
    assert_eq!(
        alloc.bytes_total, 0,
        "warmed Y-culled graph snapshot must be 0 B"
    );
}

#[test]
fn sticky_pinned_row_hit_test_matches_projected_top_coords_under_scroll() {
    let mut doc = TimelineDoc::new(DocId(991));
    let mut tracks = Vec::new();
    for i in 0..8_i64 {
        let mut curve = CurveTrack::default();
        curve
            .insert_key(CurveKey::new(Tick(100), i as f64, KeyTangent::default()))
            .unwrap();
        tracks.push(doc.add_track(None, TrackKind::Curve(curve)).unwrap());
    }
    let pinned_track = tracks[6];
    let pinned_key = doc.curve_track(pinned_track).unwrap().dense_to_key()[0];

    let vp = Viewport2D {
        canvas_px: (600.0, 200.0),
        time_min: TickReal::ZERO,
        time_spanned: 200.0,
        mode: ViewMode::DopeSheet,
        scroll_y_px: 72.0, // Scrolled down 3 rows!
        ..Viewport2D::default()
    };

    let mut session = TimelineSession::new(SessionId(1), vp);
    session.toggle_pin_row(pinned_track);

    let mut snap = TimelineViewSnapshot::default();
    build_view_snapshot(
        &mut doc,
        session.read_view(),
        &session.viewport,
        &session.overlay_input(),
        &mut snap,
    )
    .unwrap();

    // The pinned row must be projected at the very top of the DopeSheet pane.
    let pinned_row = snap
        .visible_rows
        .iter()
        .find(|r| r.track_id == pinned_track)
        .expect("pinned row visible");
    assert!(pinned_row.row_pinned);
    let key_x = session
        .viewport
        .tick_to_x_f64(TickReal::from_tick(Tick(100))) as f32;
    let pinned_center_y = pinned_row.row_y_px + pinned_row.height_px * 0.5;

    // Hit-test at the exact projected sticky key pixel must hit `pinned_track`/`pinned_key`
    // (NOT whichever scrolled row would have been under that Y without pinning).
    let hit = session
        .hit_test_point(&doc, (key_x, pinned_center_y))
        .unwrap();
    assert!(
        matches!(hit, HitTarget::Key { track, keys } if track == pinned_track && keys.primary == pinned_key),
        "expected sticky pinned key hit, got {hit:?}"
    );
}

#[test]
fn w5a_ruler_pinned_multi_lane_hit_ssot_and_zero_alloc() {
    let mut doc = setup(1051);
    let mt = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    doc.set_track_properties(
        mt,
        TrackProperties {
            name: alloc::string::String::from("Sections"),
            flags: TrackFlags::RULER_PINNED,
            ..TrackProperties::default()
        },
    )
    .unwrap();
    // Two overlapping markers: m0 gets lane 0, m1 gets lane 1.
    let m0 = doc
        .add_marker(
            mt,
            Marker::new(
                range(20, 180),
                PayloadId(1),
                alloc::string::String::from("Act 1"),
            ),
        )
        .unwrap();
    let m1 = doc
        .add_marker(
            mt,
            Marker::new(
                range(60, 160),
                PayloadId(2),
                alloc::string::String::from("Scene 1B"),
            ),
        )
        .unwrap();

    let mut view = session(1);
    let mut snap = TimelineViewSnapshot::default();
    build_view_snapshot(
        &mut doc,
        ReadView::Committed,
        &view.viewport,
        &view.overlay_input(),
        &mut snap,
    )
    .unwrap();
    assert_eq!(snap.ruler_markers.len(), 2);
    let lane_m0 = snap
        .ruler_markers
        .iter()
        .find(|m| m.marker_id == m0)
        .unwrap()
        .lane;
    let lane_m1 = snap
        .ruler_markers
        .iter()
        .find(|m| m.marker_id == m1)
        .unwrap()
        .lane;
    assert_eq!((lane_m0, lane_m1), (0, 1));

    let loop_h = f64::from(view.viewport.layout.loop_bar_height_px());
    let ruler_h = f64::from(view.viewport.layout.ruler_height_px);
    let section_h = f64::from(view.viewport.layout.section_bar_height_px(true))
        .min((ruler_h - loop_h).max(0.0));
    let (y0_a, y1_a) =
        crate::view::summary::ruler_marker_lane_band(0, 2, loop_h, loop_h + section_h);
    let (y0_b, y1_b) =
        crate::view::summary::ruler_marker_lane_band(1, 2, loop_h, loop_h + section_h);
    let mid_lane0 = f64::midpoint(y0_a, y1_a) as f32;
    let mid_lane1 = f64::midpoint(y0_b, y1_b) as f32;

    // Warm up session scratch buffer, then verify lane-specific hits at 0 B heap allocation!
    assert_eq!(
        view.hit_test(&doc, (110.0, mid_lane0)),
        HitTarget::Marker {
            track: mt,
            marker: m0,
        }
    );
    assert_eq!(
        view.hit_test(&doc, (110.0, mid_lane1)),
        HitTarget::Marker {
            track: mt,
            marker: m1,
        }
    );
    let allocs = allocation_counter::measure(|| {
        assert_eq!(
            view.hit_test(&doc, (110.0, mid_lane0)),
            HitTarget::Marker {
                track: mt,
                marker: m0,
            }
        );
        assert_eq!(
            view.hit_test(&doc, (110.0, mid_lane1)),
            HitTarget::Marker {
                track: mt,
                marker: m1,
            }
        );
        assert_eq!(
            view.hit_test(&doc, (60.0, mid_lane1)),
            HitTarget::MarkerEdge {
                track: mt,
                marker: m1,
                edge: MarkerEdge::Start,
            }
        );
        // At x = 60 in lane 0, m0's body is hit (NOT m1's Start edge in lane 1!).
        assert_eq!(
            view.hit_test(&doc, (60.0, mid_lane0)),
            HitTarget::Marker {
                track: mt,
                marker: m0,
            }
        );
    });
    assert_eq!((allocs.count_total, allocs.bytes_total), (0, 0));
    let _ = &mut view;
}

#[test]
fn w5a_work_range_edge_priority_over_overlapping_loop_range_body() {
    let doc = setup(1052);
    let mut view = session(1);
    view.set_loop_range(Some(range(20, 200)));
    view.set_work_range(Some(range(60, 140)));

    let ribbon_y = view.viewport.layout.loop_bar_height_px() * 0.5;
    assert_eq!(
        view.hit_test(&doc, (20.0, ribbon_y)),
        HitTarget::LoopRangeEdge {
            edge: LoopEdge::Start,
        }
    );
    assert_eq!(
        view.hit_test(&doc, (60.0, ribbon_y)),
        HitTarget::WorkRangeEdge {
            edge: LoopEdge::Start,
        }
    );
    assert_eq!(
        view.hit_test(&doc, (140.0, ribbon_y)),
        HitTarget::WorkRangeEdge {
            edge: LoopEdge::End,
        }
    );
    assert_eq!(
        view.hit_test(&doc, (100.0, ribbon_y)),
        HitTarget::LoopRangeBody
    );
}

#[test]
fn w5a_graph_spatial_index_parity_on_steep_bezier_and_huge_coordinates() {
    // 1. Steep Bézier span: pointer far away vertically must NOT produce a phantom tangent-line hit
    //    in either hit_test or hit_test_brute_force.
    let mut doc = setup(1053);
    let mut steep = CurveTrack::default();
    steep
        .insert_key(CurveKey::new(
            Tick(100),
            0.0,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                out_dt: 1.0,
                out_dv: 0.4,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    steep
        .insert_key(CurveKey::new(
            Tick(104),
            0.4,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                in_dt: -1.0,
                in_dv: -0.4,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    doc.add_track(None, TrackKind::Curve(steep)).unwrap();

    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.viewport.value_min = -10.0;
    view.viewport.value_max = 10.0;
    view.viewport.canvas_px = (200.0, 400.0);

    let pane = view.viewport.pane_y_ranges().graph.unwrap();
    // Curve sits near y = midpoint (~214); probe far below at y = 380!
    let far_y = pane.1 - 15.0;
    let spatial = view.hit_test(&doc, (102.0, far_y));
    let brute = view.hit_test_brute_force(&doc, (102.0, far_y));
    assert_eq!(spatial, HitTarget::Empty);
    assert_eq!(brute, HitTarget::Empty);

    // 2. Huge off-screen coordinate curve & overflowing control point (v0 + out_dv -> +inf)
    //    crossing the viewport must NOT be dropped by f32 AABB overflow!
    let mut big_doc = setup(1054);
    let mut big_curve = CurveTrack::default();
    big_curve
        .insert_key(CurveKey::new(
            Tick(-1_000_000_000),
            0.0,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                out_dt: 500_000_000.0,
                out_dv: 1e308,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    big_curve
        .insert_key(CurveKey::new(
            Tick(1_000_000_000),
            0.0,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                in_dt: -500_000_000.0,
                in_dv: -1e308,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    let big_track = big_doc
        .add_track(None, TrackKind::Curve(big_curve))
        .unwrap();

    let mut big_view = session(2);
    big_view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    big_view.viewport.time_min = TickReal::from_tick(Tick(-100));
    big_view.viewport.time_spanned = 200.0;
    big_view.viewport.value_min = -1.0;
    big_view.viewport.value_max = 1.0;
    big_view.viewport.canvas_px = (200.0, 200.0);

    // At tick 0 (x = 100), antisymmetric cubic evaluates to 0.0 -> pane center!
    let bp = big_view.viewport.pane_y_ranges().graph.unwrap();
    let mid_y = f32::midpoint(bp.0, bp.1);
    let h_spatial = big_view.hit_test(&big_doc, (100.0, mid_y));
    let h_brute = big_view.hit_test_brute_force(&big_doc, (100.0, mid_y));
    assert!(
        matches!(h_spatial, HitTarget::CurveSegment { track, .. } if track == big_track),
        "expected CurveSegment hit on huge-coord span, got {h_spatial:?}"
    );
    assert_eq!(h_spatial, h_brute);
}

#[test]
fn w5a_quat_graph_bounds_capture_slerp_interior_peak_and_short_velocity_burst() {
    use crate::curve::QuatInterp;
    use crate::interaction::geometry::{quat_graph_normalization_bounds, quat_graph_range_bounds};
    use crate::model::QuatTrack;
    use crate::view::QuatGraphMode;

    let mut doc = setup(1055);
    let sec = doc.timebase().ticks_per_second;

    // 1. Slerp from +60° Z to -60° Z (dot = +0.5 > 0) passes through identity [0, 0, 0, 1.0]
    //    at midpoint! Both endpoints have w = cos(30°) ≈ 0.8660, while interior peak has w = 1.0.
    let s = core::f64::consts::FRAC_1_SQRT_2;
    let w30 = libm::sqrt(3.0) * 0.5;
    let mut qt = QuatTrack::default();
    qt.insert_key(Tick(0), [0.0, 0.0, 0.5, w30], QuatInterp::Slerp)
        .unwrap();
    qt.insert_key(Tick(sec), [0.0, 0.0, -0.5, w30], QuatInterp::Slerp)
        .unwrap();
    let q_track = doc.add_track(None, TrackKind::Quat(qt)).unwrap();

    let [w_lo, w_hi] = quat_graph_normalization_bounds(
        &doc,
        q_track,
        ReadView::Committed,
        QuatGraphMode::ComponentsXyzw,
        TickReal::ZERO,
        TickReal::from_tick(Tick(sec)),
        3, // W component
    )
    .unwrap();
    assert!(
        w_hi > 0.999,
        "expected Slerp interior W peak ~1.0, got [{w_lo}, {w_hi}]"
    );
    let [_, all_hi] = quat_graph_range_bounds(
        &doc,
        q_track,
        ReadView::Committed,
        QuatGraphMode::ComponentsXyzw,
        TickReal::ZERO,
        TickReal::from_tick(Tick(sec)),
    )
    .unwrap();
    assert!(all_hi > 0.999);

    // 2. Long 10s timeline with a tiny 0.02s 90° Slerp burst (~4500 deg/s) between 3.00s and 3.02s.
    //    Coarse 33-step uniform sampling (dt = 0.3125s) previously missed the entire burst!
    let mut burst_qt = QuatTrack::default();
    let id_q = [0.0, 0.0, 0.0, 1.0];
    let rot90 = [0.0, 0.0, s, s];
    burst_qt
        .insert_key(Tick(0), id_q, QuatInterp::Slerp)
        .unwrap();
    burst_qt
        .insert_key(Tick(3 * sec), id_q, QuatInterp::Slerp)
        .unwrap();
    burst_qt
        .insert_key(Tick(3 * sec + sec / 50), rot90, QuatInterp::Slerp)
        .unwrap();
    burst_qt
        .insert_key(Tick(10 * sec), rot90, QuatInterp::Slerp)
        .unwrap();
    let burst_track = doc.add_track(None, TrackKind::Quat(burst_qt)).unwrap();

    let [vel_lo, vel_hi] = quat_graph_normalization_bounds(
        &doc,
        burst_track,
        ReadView::Committed,
        QuatGraphMode::AngularVelocityDeg,
        TickReal::ZERO,
        TickReal::from_tick(Tick(10 * sec)),
        0,
    )
    .unwrap();
    assert!(
        vel_hi > 4400.0,
        "expected 4500 deg/s burst in velocity normalization bounds, got [{vel_lo}, {vel_hi}]"
    );
    let [_, range_hi] = quat_graph_range_bounds(
        &doc,
        burst_track,
        ReadView::Committed,
        QuatGraphMode::AngularVelocityDeg,
        TickReal::ZERO,
        TickReal::from_tick(Tick(10 * sec)),
    )
    .unwrap();
    assert!(range_hi > 4400.0);
}
