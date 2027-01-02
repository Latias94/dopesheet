use super::*;
use crate::interaction::{
    EditCapabilities, PlayheadFollowMode, RepaintHint, TimelineCommand, WheelGranularity,
};
use crate::model::{Marker, MarkerTrack};
use crate::view::{ViewMode, YAxisMode};

#[test]
fn viewport_animator_log_span_anchor_and_hard_settle() {
    let mut doc = setup(8301);
    add_curve(&mut doc, None, [key(50, 0.0), key(350, 1.0)]);
    let mut view = session(1);
    let anchor_x = 120.0_f32;
    let anchor_tick_before = view.viewport.x_to_tick_real(f64::from(anchor_x)).unwrap();

    // Discrete Line wheel zoom drives ViewportAnimator (not 0 ms instant).
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    let out = view
        .handle_input(
            &mut doc,
            TimelineInput::Wheel {
                delta_x: 0.0,
                delta_y: 40.0,
                pointer_px: (anchor_x, 40.0),
                modifiers: ctrl,
                granularity: WheelGranularity::Line,
            },
        )
        .unwrap();
    assert!(view.is_viewport_animating());
    assert_eq!(out.repaint_hint, RepaintHint::Continuous);
    assert!(out.needs_tick);

    // Consecutive Line wheel input mid-animation accumulates smoothly onto target.
    let step1 = view.advance_view(&mut doc, 0.016).unwrap();
    assert!(step1.changes.viewport_changed && step1.changes.zoom_changed);
    let span_after_1 = view.viewport.time_spanned;
    assert!(span_after_1 < 400.0);
    // Anchor pixel remains locked to the exact tick during zoom.
    let anchor_tick_mid = view.viewport.x_to_tick_real(f64::from(anchor_x)).unwrap();
    let drift_px = anchor_tick_mid.diff_f64(anchor_tick_before).abs() * view.viewport.px_per_tick();
    assert!(drift_px < 0.5, "anchor drifted by {drift_px} px");

    // Second discrete notch zooms further without jumping backward.
    view.handle_input(
        &mut doc,
        TimelineInput::Wheel {
            delta_x: 0.0,
            delta_y: 40.0,
            pointer_px: (anchor_x, 40.0),
            modifiers: ctrl,
            granularity: WheelGranularity::Line,
        },
    )
    .unwrap();
    let mut steps = 0;
    let mut prev_span = view.viewport.time_spanned;
    while view.is_viewport_animating() && steps < 200 {
        let out = view.advance_view(&mut doc, 0.016).unwrap();
        assert!(view.viewport.time_spanned <= prev_span + 1e-9);
        prev_span = view.viewport.time_spanned;
        steps += 1;
        if !view.is_viewport_animating() {
            assert_eq!(out.repaint_hint, RepaintHint::Idle);
            assert!(!out.needs_tick);
        }
    }
    assert!(!view.is_viewport_animating(), "animator must hard-settle");
    assert_eq!(view.repaint_hint(), RepaintHint::Idle);
    assert!(view.viewport.time_spanned < span_after_1);

    // Pixel wheel interrupts any active animation immediately in 0 ms.
    view.execute_command(&mut doc, TimelineCommand::FrameAll)
        .unwrap();
    assert!(view.is_viewport_animating());
    view.handle_input(
        &mut doc,
        TimelineInput::Wheel {
            delta_x: 0.0,
            delta_y: 10.0,
            pointer_px: (200.0, 40.0),
            modifiers: ctrl,
            granularity: WheelGranularity::Pixel,
        },
    )
    .unwrap();
    assert!(!view.is_viewport_animating());

    // Direct external write to session.viewport auto-interrupts stale animation.
    view.execute_command(&mut doc, TimelineCommand::FrameAll)
        .unwrap();
    assert!(view.is_viewport_animating());
    view.viewport.time_min = TickReal::from_tick(Tick(25));
    assert!(!view.is_viewport_animating());
    assert_eq!(view.repaint_hint(), RepaintHint::Idle);

    // Rejects non-finite and negative wall-clock dt.
    assert!(view.advance_view(&mut doc, -0.01).is_err());
    assert!(view.advance_view(&mut doc, f64::NAN).is_err());
    assert!(view.advance_view(&mut doc, f64::INFINITY).is_err());
}

#[test]
fn reduced_motion_does_not_stop_playback() {
    let mut doc = setup(8302);
    add_curve(&mut doc, None, [key(40, 0.0), key(240, 1.0)]);
    let mut view = session(1);
    view.profile.reduced_motion = true;
    view.follow_mode = PlayheadFollowMode::Page;

    // Discrete Line wheel snaps in 0 ms when reduced_motion is true.
    let ctrl = Modifiers {
        ctrl: true,
        ..Default::default()
    };
    let span_before = view.viewport.time_spanned;
    let out = view
        .handle_input(
            &mut doc,
            TimelineInput::Wheel {
                delta_x: 0.0,
                delta_y: 30.0,
                pointer_px: (200.0, 40.0),
                modifiers: ctrl,
                granularity: WheelGranularity::Line,
            },
        )
        .unwrap();
    assert!(!view.is_viewport_animating());
    assert_eq!(out.repaint_hint, RepaintHint::Idle);
    assert!(view.viewport.time_spanned < span_before);

    // Interactive FrameAll snaps in 0 ms too.
    let frame_out = view
        .execute_command(&mut doc, TimelineCommand::FrameAll)
        .unwrap();
    assert!(!view.is_viewport_animating());
    assert_eq!(frame_out.repaint_hint, RepaintHint::Idle);
    assert_eq!(view.viewport.time_spanned, 250.0);

    // Playback continues running normally with reduced_motion = true!
    view.playback_mut().seek(TickReal::from_tick(Tick(50)));
    view.playback_mut().play();
    let tick_out = view
        .handle_input(
            &mut doc,
            TimelineInput::TickDt(TickReal::from_tick(Tick(260))),
        )
        .unwrap();
    assert_eq!(tick_out.repaint_hint, RepaintHint::Continuous);
    assert!(tick_out.needs_tick);
    assert_eq!(view.playback().playhead(), TickReal::from_tick(Tick(310)));

    // Page follow snaps in 0 ms when playhead exits window, while playback stays Continuous.
    let adv = view.advance_view(&mut doc, 0.016).unwrap();
    assert!(!view.is_viewport_animating());
    assert_eq!(adv.repaint_hint, RepaintHint::Continuous);
    assert!(adv.needs_tick);
    assert!(view.viewport.time_min <= TickReal::from_tick(Tick(310)));
    assert!(view.viewport.time_max().unwrap() >= TickReal::from_tick(Tick(310)));

    // EdgeAutoPan STILL operates continuously under reduced_motion while paused!
    view.playback_mut().pause();
    view.viewport.time_min = TickReal::ZERO;
    view.viewport.time_spanned = 400.0;
    view.profile.drag_threshold_px = 0.0;
    let tmin_before = view.viewport.time_min;
    view.handle_input(&mut doc, down((40.0, 40.0), Modifiers::default()))
        .unwrap();
    let drag_out = view.handle_input(&mut doc, motion((395.0, 40.0))).unwrap();
    assert_eq!(drag_out.repaint_hint, RepaintHint::Continuous);
    assert!(drag_out.needs_tick);
    view.advance_view(&mut doc, 0.05).unwrap();
    assert!(view.viewport.time_min > tmin_before);
}

#[test]
fn playhead_follow_page_continuous_and_user_suspend() {
    let mut doc = setup(8303);
    add_curve(&mut doc, None, [key(0, 0.0), key(1000, 1.0)]);
    let mut view = session(1);
    view.viewport.time_min = TickReal::ZERO;
    view.viewport.time_spanned = 400.0;
    view.follow_mode = PlayheadFollowMode::Page;

    // Forward Page follow puts playhead at 15% from left edge when exiting right edge.
    view.playback_mut().seek(TickReal::from_tick(Tick(450)));
    view.playback_mut().play();
    view.advance_view(&mut doc, 0.016).unwrap();
    assert!(view.is_viewport_animating());
    for _ in 0..80 {
        if !view.is_viewport_animating() {
            break;
        }
        view.advance_view(&mut doc, 0.016).unwrap();
    }
    assert!(!view.is_viewport_animating());
    let x_forward = view.viewport.tick_to_x_f64(TickReal::from_tick(Tick(450)));
    assert!(
        (x_forward - 60.0).abs() < 1.0,
        "expected ~60px (15%), got {x_forward}"
    );

    // Reverse Page follow puts playhead at 85% from left edge when exiting left edge.
    view.playback_mut().set_speed(-1.0);
    view.playback_mut().seek(TickReal::from_tick(Tick(100)));
    for _ in 0..80 {
        view.advance_view(&mut doc, 0.016).unwrap();
        if !view.is_viewport_animating() {
            break;
        }
    }
    let x_reverse = view.viewport.tick_to_x_f64(TickReal::from_tick(Tick(100)));
    assert!(
        (x_reverse - 340.0).abs() < 1.0,
        "expected ~340px (85%), got {x_reverse}"
    );

    // Continuous follow centers playhead at 50% with 0 ms lag.
    view.follow_mode = PlayheadFollowMode::Continuous;
    view.playback_mut().set_speed(1.0);
    view.playback_mut().seek(TickReal::from_tick(Tick(700)));
    view.advance_view(&mut doc, 0.016).unwrap();
    assert!(!view.is_viewport_animating());
    let x_cont = view.viewport.tick_to_x_f64(TickReal::from_tick(Tick(700)));
    assert!(
        (x_cont - 200.0).abs() < 0.5,
        "expected ~200px, got {x_cont}"
    );

    // Manual pan suspends follow; playback continues without viewport jumping back.
    view.handle_input(
        &mut doc,
        TimelineInput::PointerDown {
            button: PointerButton::Middle,
            pointer_px: (200.0, 40.0),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    view.handle_input(&mut doc, motion((150.0, 40.0))).unwrap();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerUp {
            button: PointerButton::Middle,
            pointer_px: (150.0, 40.0),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    assert!(view.is_follow_suspended());
    let panned_min = view.viewport.time_min;
    view.playback_mut().seek(TickReal::from_tick(Tick(900)));
    view.advance_view(&mut doc, 0.016).unwrap();
    assert_eq!(view.viewport.time_min, panned_min);

    // Resuming follow immediately re-centers on next advance_view.
    view.resume_follow();
    assert!(!view.is_follow_suspended());
    view.advance_view(&mut doc, 0.016).unwrap();
    let x_resumed = view.viewport.tick_to_x_f64(TickReal::from_tick(Tick(900)));
    assert!((x_resumed - 200.0).abs() < 0.5);
}

#[test]
fn edge_pan_world_anchored_preserves_grab_offset_and_marquee_origin() {
    let mut doc = setup(8304);
    let (track, [k1, k2, k3]) =
        add_curve(&mut doc, None, [key(50, 0.0), key(100, 1.0), key(520, 2.0)]);
    let markers_track = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let marker = doc
        .add_marker(
            markers_track,
            Marker::new(range(120, 160), PayloadId(0), "m".into()),
        )
        .unwrap();

    let mut view = session(1);
    view.profile.drag_threshold_px = 0.0;
    // Strip TRANSPORT capability: EdgeAutoPan must still work!
    view.set_edit_capabilities(
        &mut doc,
        EditCapabilities::SELECTION | EditCapabilities::KEY_EDIT | EditCapabilities::MARKER_EDIT,
    )
    .unwrap();

    // 1. Curve key drag grabbed off-center (+2 px from tick 100) into right edge margin while paused.
    view.handle_input(&mut doc, down((102.0, 40.0), Modifiers::default()))
        .unwrap();
    let move_out = view.handle_input(&mut doc, motion((392.0, 40.0))).unwrap();
    assert_eq!(move_out.repaint_hint, RepaintHint::Continuous);
    let tick_before_pan = times(&doc, track, view.read_view())[1];
    assert_eq!(tick_before_pan, Tick(390)); // exact -2px grab offset preserved

    let tmin_before = view.viewport.time_min;
    view.advance_view(&mut doc, 0.1).unwrap();
    assert!(view.viewport.time_min > tmin_before);
    let pan_delta_ticks = view.viewport.time_min.diff_f64(tmin_before).round() as i64;
    let tick_after_pan = times(&doc, track, view.read_view())[1];
    // World-anchored drag moved key by exact pan delta while preserving the -2px grab offset!
    assert!((tick_after_pan.0 - (tick_before_pan.0 + pan_delta_ticks)).abs() <= 1);

    // Entering awaiting_commit freezes preview and stops EdgeAutoPan immediately.
    assert!(view.enter_awaiting_commit());
    assert_eq!(view.repaint_hint(), RepaintHint::Idle);
    let tmin_frozen = view.viewport.time_min;
    view.advance_view(&mut doc, 0.1).unwrap();
    assert_eq!(view.viewport.time_min, tmin_frozen);
    view.cancel_gesture(&mut doc).unwrap();

    // 2. Marker drag also advances world-anchored during EdgeAutoPan.
    view.viewport.time_min = TickReal::ZERO;
    view.handle_input(&mut doc, down((140.0, 64.0), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((395.0, 64.0))).unwrap();
    let marker_start_before = doc
        .resolve_marker(marker, view.read_view())
        .unwrap()
        .range
        .start();
    view.advance_view(&mut doc, 0.1).unwrap();
    let marker_start_after = doc
        .resolve_marker(marker, view.read_view())
        .unwrap()
        .range
        .start();
    assert!(marker_start_after > marker_start_before);
    view.cancel_gesture(&mut doc).unwrap();

    // 3. Marquee keeps keys from world-anchored origin_tick even after origin scrolls off-screen!
    view.viewport.time_min = TickReal::ZERO;
    view.handle_input(&mut doc, down((40.0, 30.0), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((396.0, 50.0))).unwrap();
    // Pan right until origin_tick (40) is off the left edge and key k3 (520) enters view.
    for _ in 0..8 {
        view.advance_view(&mut doc, 0.1).unwrap();
    }
    assert!(view.viewport.time_min > TickReal::from_tick(Tick(100)));
    assert!(view.selection.keys.contains(&(track, k1)));
    assert!(view.selection.keys.contains(&(track, k2)));
    assert!(view.selection.keys.contains(&(track, k3)));
    view.handle_input(&mut doc, up((396.0, 50.0))).unwrap();
}

#[test]
fn graph_dual_axis_frame_raw_12pct_margin() {
    let mut doc = setup(8305);
    let (curve_a, [k1, _]) = add_curve(&mut doc, None, [key(100, 10.0), key(300, 110.0)]);
    let (_curve_b, _) = add_curve(&mut doc, None, [key(150, 50.0), key(250, 50.0)]);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };

    // Synchronous frame_all fits both X and Y (span = 100 -> 12% pad = 12 -> [-2, 122]).
    assert!(view.frame_all(&doc).unwrap());
    assert!((view.viewport.value_min - (-2.0)).abs() < 1e-9);
    assert!((view.viewport.value_max - 122.0).abs() < 1e-9);

    // Flat selection (single key at value 10.0) pads to [9.0, 11.0].
    view.selection
        .select_key(curve_a, k1, crate::interaction::SelectionIntent::Replace);
    assert!(view.frame_selection(&doc).unwrap());
    assert!((view.viewport.value_min - 9.0).abs() < 1e-9);
    assert!((view.viewport.value_max - 11.0).abs() < 1e-9);

    // Animated FrameAll smoothly converges both X and Y back to [-2, 122].
    view.execute_command(&mut doc, TimelineCommand::FrameAll)
        .unwrap();
    assert!(view.is_viewport_animating());
    for _ in 0..80 {
        if !view.is_viewport_animating() {
            break;
        }
        view.advance_view(&mut doc, 0.016).unwrap();
    }
    assert!(!view.is_viewport_animating());
    assert!((view.viewport.value_min - (-2.0)).abs() < 1e-6);
    assert!((view.viewport.value_max - 122.0).abs() < 1e-6);

    // Normalized mode leaves raw value_min/value_max untouched.
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Normalized,
    };
    view.viewport.value_min = -5.0;
    view.viewport.value_max = 5.0;
    view.frame_selection(&doc).unwrap();
    assert_eq!(
        (view.viewport.value_min, view.viewport.value_max),
        (-5.0, 5.0)
    );
}

#[test]
fn tiny_value_span_large_offset_subtick_and_alternating_xy_settle_cleanly() {
    // 1. Sub-1e-9 Raw Graph value span settles cleanly (no infinite Continuous spin).
    let mut doc = setup(8306);
    add_curve(&mut doc, None, [key(100, 0.0), key(300, 1.0e-12)]);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.execute_command(&mut doc, TimelineCommand::FrameAll)
        .unwrap();
    assert!(view.is_viewport_animating());
    for _ in 0..300 {
        if !view.is_viewport_animating() {
            break;
        }
        view.advance_view(&mut doc, 0.016).unwrap();
    }
    assert!(!view.is_viewport_animating());
    assert_eq!(view.repaint_hint(), RepaintHint::Idle);
    assert!(view.viewport.value_max - view.viewport.value_min < 2.0e-12);

    // 2. Large-offset flat key (1e20) frames cleanly and settles with finite non-empty span.
    let mut doc2 = setup(8307);
    let (track2, [k_big]) = add_curve(&mut doc2, None, [key(100, 1.0e20)]);
    let mut view2 = session(2);
    view2.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view2
        .selection
        .select_key(track2, k_big, crate::interaction::SelectionIntent::Replace);
    view2
        .execute_command(&mut doc2, TimelineCommand::FrameSelection)
        .unwrap();
    for _ in 0..120 {
        if !view2.is_viewport_animating() {
            break;
        }
        view2.advance_view(&mut doc2, 0.016).unwrap();
    }
    assert!(!view2.is_viewport_animating());
    assert!(view2.viewport.value_min < 1.0e20 && view2.viewport.value_max > 1.0e20);

    // 3. Sub-tick time_spanned (0.5) + Alt+Line Y-zoom keeps time_spanned == 0.5 and settles!
    let mut view3 = session(3);
    view3.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view3.viewport.time_spanned = 0.5;
    view3
        .handle_input(
            &mut doc,
            TimelineInput::Wheel {
                delta_x: 0.0,
                delta_y: 30.0,
                pointer_px: (200.0, 120.0),
                modifiers: Modifiers {
                    alt: true,
                    ..Default::default()
                },
                granularity: WheelGranularity::Line,
            },
        )
        .unwrap();
    assert!(view3.is_viewport_y_animating() && !view3.is_viewport_x_animating());
    for _ in 0..120 {
        if !view3.is_viewport_animating() {
            break;
        }
        view3.advance_view(&mut doc, 0.016).unwrap();
    }
    assert!(!view3.is_viewport_animating());
    assert_eq!(view3.viewport.time_spanned, 0.5);

    // 4. Alternating Ctrl+Line (X) and Alt+Line (Y) preserves BOTH cursor anchors!
    let mut view4 = session(4);
    view4.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    let anchor_x = 200.0_f32;
    let anchor_tick = view4.viewport.x_to_tick_real(f64::from(anchor_x)).unwrap();
    view4
        .handle_input(
            &mut doc,
            TimelineInput::Wheel {
                delta_x: 0.0,
                delta_y: 40.0,
                pointer_px: (anchor_x, 140.0),
                modifiers: Modifiers {
                    ctrl: true,
                    ..Default::default()
                },
                granularity: WheelGranularity::Line,
            },
        )
        .unwrap();
    view4
        .handle_input(
            &mut doc,
            TimelineInput::Wheel {
                delta_x: 0.0,
                delta_y: 40.0,
                pointer_px: (anchor_x, 140.0),
                modifiers: Modifiers {
                    alt: true,
                    ..Default::default()
                },
                granularity: WheelGranularity::Line,
            },
        )
        .unwrap();
    assert!(view4.is_viewport_x_animating() && view4.is_viewport_y_animating());
    view4.advance_view(&mut doc, 0.016).unwrap();
    let tick_after = view4.viewport.x_to_tick_real(f64::from(anchor_x)).unwrap();
    let drift_px = tick_after.diff_f64(anchor_tick).abs() * view4.viewport.px_per_tick();
    assert!(
        drift_px < 0.5,
        "alternating X+Y zoom drifted X by {drift_px} px"
    );
}

#[test]
fn pending_press_freezes_world_coords_shift_lock_resists_auto_pan_and_wide_drag_keeps_low_bits() {
    // 1. PendingPress freezes origin_tick at PointerDown even if viewport pans before crossing 4px threshold.
    let mut doc = setup(8308);
    let (track, [_k]) = add_curve(&mut doc, None, [key(100, 1.0)]);
    let mut view = session(1);
    assert_eq!(view.profile.drag_threshold_px, 4.0);
    view.handle_input(&mut doc, down((100.0, 40.0), Modifiers::default()))
        .unwrap();
    // Simulate linked viewport pan by +50 ticks BEFORE crossing the 4px threshold.
    view.viewport.time_min = TickReal::from_tick(Tick(50));
    view.handle_input(&mut doc, motion((105.0, 40.0))).unwrap();
    // World delta = (50 + 105) - 100 = +55 ticks -> key at 155!
    assert_eq!(times(&doc, track, view.read_view()), [Tick(155)]);
    view.cancel_gesture(&mut doc).unwrap();

    // 2. Shift-locked vertical drag in Graph near right edge disables horizontal EdgeAutoPan.
    let mut doc2 = setup(8309);
    let (track2, _) = add_curve(&mut doc2, None, [key(395, 0.0)]);
    let mut view2 = session(2);
    view2.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view2.profile.drag_threshold_px = 0.0;
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    let y0 = 154.0_f32; // value 0.0 center of [28..280]
    view2
        .handle_input(&mut doc2, down((395.0, y0), Modifiers::default()))
        .unwrap();
    let out = view2
        .handle_input(
            &mut doc2,
            TimelineInput::PointerMove {
                pointer_px: (395.0, y0 - 25.0),
                modifiers: shift,
            },
        )
        .unwrap();
    assert_eq!(out.repaint_hint, RepaintHint::Idle);
    let tmin_before = view2.viewport.time_min;
    view2.advance_view(&mut doc2, 0.1).unwrap();
    assert_eq!(view2.viewport.time_min, tmin_before);
    assert_eq!(times(&doc2, track2, view2.read_view()), [Tick(395)]);
    view2.cancel_gesture(&mut doc2).unwrap();

    // 3. Wide-coordinate world drag across [-2^62, +2^62] preserves low-order ticks (+10).
    let mut doc3 = setup(8310);
    let base: i64 = -(1_i64 << 62);
    let (track3, _) = add_curve(&mut doc3, None, [key(base + 100, 0.0)]);
    let mut view3 = session(3);
    view3.viewport.time_min = TickReal::from_tick(Tick(base));
    view3.profile.drag_threshold_px = 0.0;
    view3
        .handle_input(&mut doc3, down((100.0, 40.0), Modifiers::default()))
        .unwrap();
    let far_base: i64 = 1_i64 << 62;
    view3.viewport.time_min = TickReal::from_tick(Tick(far_base));
    view3
        .handle_input(&mut doc3, motion((110.0, 40.0)))
        .unwrap();
    assert_eq!(
        times(&doc3, track3, view3.read_view()),
        [Tick(far_base + 110)]
    );
    view3.cancel_gesture(&mut doc3).unwrap();
}

#[test]
fn panned_marquee_exact_fractional_bounds_and_raw_frame_pre_value_modifiers_and_follow_max() {
    // 1. Panned marquee keeps exact fractional bounds (key at Tick(10) excluded for origin 10.6).
    let mut doc = setup(8311);
    let (track, [k10, k11, k420]) =
        add_curve(&mut doc, None, [key(10, 0.0), key(11, 0.0), key(420, 0.0)]);
    let mut view = session(1);
    view.profile.drag_threshold_px = 0.0;
    view.handle_input(&mut doc, down((10.6, 30.0), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((396.0, 50.0))).unwrap();
    for _ in 0..4 {
        view.advance_view(&mut doc, 0.1).unwrap();
    }
    assert!(view.viewport.time_min > TickReal::from_tick(Tick(20)));
    assert!(!view.selection.keys.contains(&(track, k10)));
    assert!(view.selection.keys.contains(&(track, k11)));
    assert!(view.selection.keys.contains(&(track, k420)));
    view.cancel_gesture(&mut doc).unwrap();

    // 2. Raw Graph FrameAll includes pre_value discontinuities AND curve modifiers!
    let mut doc2 = setup(8312);
    let mut k_jump = key(200, 0.0);
    k_jump.pre_value = Some(100.0);
    let (track2, _) = add_curve(&mut doc2, None, [key(100, 0.0), k_jump]);
    let mut view2 = session(2);
    view2.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    assert!(view2.frame_all(&doc2).unwrap());
    assert!(view2.viewport.value_max >= 100.0);
    // Add an additive Wave(offset = 500.0) modifier -> FrameAll must frame around 500..600!
    let mod_delta = crate::transaction::EditDelta::new(
        &doc2,
        vec![crate::transaction::EditOp::SetCurveModifiers {
            track: track2,
            modifiers: vec![crate::curve::CurveModifier::Wave {
                shape: crate::curve::WaveShape::Sine,
                blend: crate::curve::WaveBlend::Additive,
                period_ticks: 50.0,
                amplitude: 0.0,
                phase: 0.0,
                offset: 500.0,
                range: None,
            }],
        }],
    );
    doc2.apply_owned(mod_delta).unwrap();
    assert!(view2.frame_all(&doc2).unwrap());
    assert!(view2.viewport.value_min <= 500.0 && view2.viewport.value_max >= 600.0);

    // 3. PlayheadFollowMode near Tick::MAX clamps cleanly instead of getting stuck.
    let mut view3 = session(3);
    view3.viewport.time_min = TickReal::from_tick(Tick(i64::MAX - 5000));
    view3.viewport.time_spanned = 1000.0;
    view3.follow_mode = PlayheadFollowMode::Continuous;
    view3
        .playback_mut()
        .seek(TickReal::from_tick(Tick(i64::MAX - 100)));
    view3.playback_mut().play();
    view3.advance_view(&mut doc, 0.016).unwrap();
    assert!(view3.viewport.time_max().unwrap() >= TickReal::from_tick(Tick(i64::MAX - 100)));
    assert!(view3.viewport.time_min <= TickReal::from_tick(Tick(i64::MAX - 100)));

    // 4. dispatch_with_receipt fallback cancel path still reports Continuous while Playing.
    let mut doc4 = setup(8313);
    let (track4, _) = add_curve(&mut doc4, None, [key(100, 0.0)]);
    let mut view4 = session(4);
    let mut history = crate::transaction::HistoryStack::default();
    history.reset_to_document(&doc4);
    view4.profile.drag_threshold_px = 0.0;
    view4.playback_mut().play();
    view4
        .dispatch_with_receipt(
            &mut doc4,
            &mut history,
            down((100.0, 40.0), Modifiers::default()),
        )
        .unwrap();
    // External edit invalidates gesture before PointerUp.
    let mut props = doc4.track(track4).unwrap().properties().clone();
    props.name = "ext".into();
    let delta = crate::transaction::EditDelta::new(
        &doc4,
        vec![crate::transaction::EditOp::SetTrackProperties {
            track: track4,
            properties: props,
        }],
    );
    let _ = doc4.apply_owned(delta).unwrap();
    let (out, receipt) = view4
        .dispatch_with_receipt(&mut doc4, &mut history, up((100.0, 40.0)))
        .unwrap();
    assert!(receipt.is_none());
    assert_eq!(out.repaint_hint, RepaintHint::Continuous);
    assert!(out.needs_tick);
}
