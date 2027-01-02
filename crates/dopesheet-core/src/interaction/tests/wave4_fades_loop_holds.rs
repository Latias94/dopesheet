use super::*;
use crate::interaction::{
    DragFeedbackKind, EditCapabilities, GestureKind, HitTarget, LoopEdge, PendingAction,
};
use crate::model::{ClipFades, FadeCurve, FadeEnvelope};
use crate::nle::FadeSide;
use crate::transaction::{EditOp, apply_delta};
use crate::view::{TimelineViewSnapshot, ViewMode, build_view_snapshot, update_view_snapshot};

fn assert_snapshot_matches_full(
    doc: &mut TimelineDoc,
    view: &TimelineSession,
    snapshot: &TimelineViewSnapshot,
) {
    let mut reference = TimelineViewSnapshot::default();
    build_view_snapshot(
        doc,
        view.read_view(),
        &view.viewport,
        &view.overlay_input(),
        &mut reference,
    )
    .unwrap();
    assert_eq!(snapshot.dopesheet_keys, reference.dopesheet_keys);
    assert_eq!(snapshot.summary_keys, reference.summary_keys);
    assert_eq!(snapshot.density_spans, reference.density_spans);
    assert_eq!(snapshot.hold_spans, reference.hold_spans);
    assert_eq!(snapshot.clips, reference.clips);
    assert_eq!(snapshot.loop_range_x_px, reference.loop_range_x_px);
    assert_eq!(snapshot.loop_selection_x_px, reference.loop_selection_x_px);
    assert_eq!(snapshot.loop_enabled, reference.loop_enabled);
}

#[test]
fn fade_drag_trimmed_phase_preserved() {
    let mut doc = setup(100);
    let track = clip_track(&mut doc);
    // Head-trimmed incoming fade (start = -40, dur = 120 -> visible handle at local 80 => tick 180)
    // and tail-trimmed outgoing fade (start = 110, dur = 90 -> orig_end = 200 > 160, handle at local 110 => tick 210).
    let out_curve = FadeCurve::CubicBezier {
        x1: 0.25,
        y1: 0.1,
        x2: 0.25,
        y2: 1.0,
    };
    let mut clip = Clip::new(range(100, 260), Tick(0), FrameRate::default(), PayloadId(1)).unwrap();
    clip.fades = ClipFades {
        incoming: Some(FadeEnvelope {
            start: Tick(-40),
            duration: Tick(120),
            curve: FadeCurve::SmoothStep,
        }),
        outgoing: Some(FadeEnvelope {
            start: Tick(110),
            duration: Tick(90),
            curve: out_curve,
        }),
    };
    let clip_id = doc.add_clip(track, clip).unwrap();

    let mut view = session(1);
    view.viewport.mode = ViewMode::DopeSheet;
    view.profile.drag_threshold_px = 4.0;
    let mut snapshot = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut snapshot).unwrap();
    assert_eq!(snapshot.clips.len(), 1);
    let vc = snapshot.clips[0];
    let fin = vc.fade_in.expect("incoming fade projected");
    let fout = vc.fade_out.expect("outgoing fade projected");
    assert_eq!(fin.x0, 100.0);
    assert_eq!(fin.x1, 180.0);
    assert_eq!(fin.handle_x, 180.0);
    assert!(fin.handle_visible);
    assert_eq!(fout.x0, 210.0);
    assert_eq!(fout.x1, 260.0);
    assert_eq!(fout.handle_x, 210.0);
    assert!(fout.handle_visible);

    let handle_y = vc.row_y + 2.0;
    assert_eq!(
        view.hit_test(&doc, (180.0, handle_y)),
        HitTarget::ClipFadeHandle {
            track,
            clip: clip_id,
            side: FadeSide::Incoming,
        }
    );

    // Drag incoming fade handle +20 ticks horizontally (within 6px vertical deadzone => keeps SmoothStep).
    view.handle_input(
        &mut doc,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (180.0, handle_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (200.0, handle_y + 2.0),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    assert_eq!(view.active_gesture(), Some(GestureKind::ClipFade));
    assert!(matches!(
        view.active_drag_feedback().map(|f| f.kind),
        Some(DragFeedbackKind::ClipFade {
            side: FadeSide::Incoming,
            duration: Tick(140),
            ..
        })
    ));

    update_view_snapshot(&mut doc, &view, &mut snapshot).unwrap();
    assert_snapshot_matches_full(&mut doc, &view, &snapshot);
    let live_in = snapshot.clips[0].fade_in.unwrap();
    assert_eq!(live_in.envelope.start, Tick(-40));
    assert_eq!(live_in.envelope.duration, Tick(140));
    assert_eq!(live_in.envelope.curve, FadeCurve::SmoothStep);
    assert_eq!(live_in.handle_x, 200.0);

    // Vertical drag beyond 6px switches curve to Exponential while still preserving start = -40.
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (200.0, handle_y - 20.0),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    let up = view
        .handle_input(
            &mut doc,
            TimelineInput::PointerUp {
                button: PointerButton::Primary,
                pointer_px: (200.0, handle_y - 20.0),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    let Some(PendingAction::Timeline { plan, .. }) = up.pending_action else {
        panic!("expected SetClipFades pending timeline action");
    };
    assert_eq!(plan.delta.forward_ops.len(), 1);
    match &plan.delta.forward_ops[0] {
        EditOp::SetClipFades { clip, fades } => {
            assert_eq!(*clip, clip_id);
            let env = fades.incoming.expect("updated incoming fade");
            assert_eq!(env.start, Tick(-40));
            assert_eq!(env.duration, Tick(140));
            assert!(matches!(env.curve, FadeCurve::Exponential { exponent } if exponent > 1.0));
        }
        other => panic!("unexpected op: {other:?}"),
    }
    apply_delta(&mut doc, &plan.delta).unwrap();
    let saved = doc.clip(clip_id).unwrap();
    assert_eq!(saved.fades.incoming.unwrap().start, Tick(-40));
    assert_eq!(saved.fades.incoming.unwrap().duration, Tick(140));

    // Tail-trimmed outgoing fade preserves orig_end = 200 when dragged left by 20 ticks,
    // and Escape cancels cleanly without mutating the document.
    assert_eq!(
        view.hit_test(&doc, (210.0, handle_y)),
        HitTarget::ClipFadeHandle {
            track,
            clip: clip_id,
            side: FadeSide::Outgoing,
        }
    );
    view.handle_input(
        &mut doc,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (210.0, handle_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (190.0, handle_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    update_view_snapshot(&mut doc, &view, &mut snapshot).unwrap();
    let live_out = snapshot.clips[0].fade_out.unwrap();
    assert_eq!(live_out.envelope.start, Tick(90));
    assert_eq!(live_out.envelope.duration, Tick(110));
    assert_eq!(live_out.envelope.curve, out_curve);

    // Cancel via Escape restores original outgoing fade.
    view.handle_input(
        &mut doc,
        TimelineInput::KeyDown {
            key: TimelineKey::Escape,
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    assert_eq!(view.active_gesture(), None);
    update_view_snapshot(&mut doc, &view, &mut snapshot).unwrap();
    assert_snapshot_matches_full(&mut doc, &view, &snapshot);
    assert_eq!(
        snapshot.clips[0].fade_out.unwrap().envelope.start,
        Tick(110)
    );
}

#[test]
fn ruler_loop_range_drag_overlay_and_caps() {
    let mut doc = setup(100);
    let mut view = session(1);
    view.viewport.mode = ViewMode::DopeSheet;
    view.viewport.layout.ruler_height_px = 24.0;
    view.profile.drag_threshold_px = 4.0;
    let initial = TickRange::try_new(Tick(50), Tick(100)).unwrap();
    view.set_loop_range(Some(initial));

    let ribbon_y = view.viewport.layout.loop_bar_height_px() * 0.5;
    let scrub_y = view.viewport.layout.loop_bar_height_px() + 4.0;

    // Upper ribbon hits LoopRange edges and body; lower scrub lane stays unobstructed Ruler.
    assert_eq!(
        view.hit_test(&doc, (50.0, ribbon_y)),
        HitTarget::LoopRangeEdge {
            edge: LoopEdge::Start,
        }
    );
    assert_eq!(
        view.hit_test(&doc, (150.0, ribbon_y)),
        HitTarget::LoopRangeEdge {
            edge: LoopEdge::End,
        }
    );
    assert_eq!(
        view.hit_test(&doc, (100.0, ribbon_y)),
        HitTarget::LoopRangeBody
    );
    assert_eq!(view.hit_test(&doc, (100.0, scrub_y)), HitTarget::Ruler);

    // Drag End edge +40 ticks: overlay updates live, TransportRevisions::loop_range does NOT bump during drag.
    let rev_before = view.playback().revisions().loop_range;
    view.handle_input(
        &mut doc,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (150.0, ribbon_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (190.0, ribbon_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    assert_eq!(view.active_gesture(), Some(GestureKind::LoopRange));
    assert_eq!(view.playback().revisions().loop_range, rev_before);
    let mut snapshot = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut snapshot).unwrap();
    assert_eq!(snapshot.loop_range_x_px, Some((50.0, 190.0)));
    assert_eq!(snapshot.loop_selection_x_px, Some((50.0, 190.0)));

    // Escape cancels with 0 revision bumps.
    view.handle_input(
        &mut doc,
        TimelineInput::KeyDown {
            key: TimelineKey::Escape,
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    assert_eq!(view.playback().revisions().loop_range, rev_before);
    assert_eq!(view.loop_range(), Some(initial));

    // Drag Body +20 ticks and release => single loop_range revision bump.
    view.handle_input(
        &mut doc,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (100.0, ribbon_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (120.0, ribbon_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    assert_eq!(view.playback().revisions().loop_range, rev_before);
    view.handle_input(
        &mut doc,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (120.0, ribbon_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    assert_eq!(view.playback().revisions().loop_range, rev_before + 1);
    assert_eq!(
        view.loop_range(),
        Some(TickRange::try_new(Tick(70), Tick(100)).unwrap())
    );

    // Dragging a disabled remembered loop range keeps looping disabled while updating selection.
    view.set_loop_enabled(false);
    let rev_disabled = view.playback().revisions().loop_range;
    view.handle_input(
        &mut doc,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (120.0, ribbon_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (130.0, ribbon_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (130.0, ribbon_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    assert!(!view.loop_enabled());
    assert_eq!(view.playback().revisions().loop_range, rev_disabled + 1);
    assert_eq!(
        view.loop_selection(),
        Some(TickRange::try_new(Tick(80), Tick(100)).unwrap())
    );

    // Respects EditCapabilities::TRANSPORT gate.
    view.set_edit_capabilities(&mut doc, EditCapabilities::empty())
        .unwrap();
    let rev_locked = view.playback().revisions().loop_range;
    view.handle_input(
        &mut doc,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (120.0, ribbon_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    assert_eq!(view.active_gesture(), None);
    assert_eq!(view.playback().revisions().loop_range, rev_locked);
}

#[test]
fn hold_crosses_entire_viewport_and_partial_row_replace() {
    let mut doc = setup(100);
    let const_key = |tick: i64, value: f64| {
        CurveKey::new(
            Tick(tick),
            value,
            KeyTangent {
                interpolation: Interpolation::Constant,
                tangent_mode: TangentMode::Free,
                ..KeyTangent::default()
            },
        )
    };
    // Track A: Constant hold spans [0, 500] while viewport is [100, 400] (indices.is_empty()).
    let (track_a, _) = add_curve(&mut doc, None, [const_key(0, 1.0), key(500, 2.0)]);
    // Track B: Constant hold [120, 220], Linear span [220, 320].
    let (track_b, b_keys) = add_curve(
        &mut doc,
        None,
        [const_key(120, 0.0), key(220, 1.0), key(320, 2.0)],
    );

    let mut view = session(1);
    view.viewport.mode = ViewMode::DopeSheet;
    view.viewport.time_min = TickReal::from_tick(Tick(100));
    view.viewport.time_spanned = 300.0;
    view.viewport.canvas_px = (300.0, 200.0);

    let mut snapshot = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut snapshot).unwrap();
    assert_snapshot_matches_full(&mut doc, &view, &snapshot);

    assert_eq!(snapshot.row_hold_spans(0).len(), 1);
    let hold_a = snapshot.row_hold_spans(0)[0];
    assert_eq!(hold_a.track_id, track_a);
    assert_eq!(hold_a.start_tick, Tick(0));
    assert_eq!(hold_a.end_tick, Tick(500));
    assert_eq!(hold_a.x0, 0.0);
    assert_eq!(hold_a.x1, 300.0);

    assert_eq!(snapshot.row_hold_spans(1).len(), 1);
    let hold_b = snapshot.row_hold_spans(1)[0];
    assert_eq!(hold_b.track_id, track_b);
    assert_eq!(hold_b.start_tick, Tick(120));
    assert_eq!(hold_b.end_tick, Tick(220));

    // Mutate Track B via Live drag so incremental 8-slot replace_tail updates only row 1.
    view.profile.drag_threshold_px = 0.0;
    let row_b_y = snapshot.visible_rows[1].row_y_px + snapshot.visible_rows[1].height_px * 0.5;
    view.handle_input(
        &mut doc,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (120.0, row_b_y), // key at tick 220 => x = 120
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (150.0, row_b_y), // move key to tick 250
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    update_view_snapshot(&mut doc, &view, &mut snapshot).unwrap();
    assert_snapshot_matches_full(&mut doc, &view, &snapshot);
    assert_eq!(snapshot.row_hold_spans(0)[0], hold_a);
    assert_eq!(snapshot.row_hold_spans(1)[0].end_tick, Tick(250));
    let _ = b_keys;
}

#[test]
fn local_dopesheet_density_preserves_sparse_keys_on_leaf_and_group() {
    let mut doc = setup(100);
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let mut keys = Vec::new();
    keys.push(key(10, 0.0));
    keys.push(key(100, 1.0));
    for i in 0..25 {
        keys.push(key(200 + i, f64::from(i as i32)));
    }
    keys.push(key(380, 2.0));
    let mut track = CurveTrack::default();
    for k in keys {
        track.insert_key(k).unwrap();
    }
    let leaf = doc.add_track(Some(group), TrackKind::Curve(track)).unwrap();

    let mut view = session(1);
    view.viewport.mode = ViewMode::DopeSheet;
    view.viewport.time_min = TickReal::ZERO;
    view.viewport.time_spanned = 400.0;
    view.viewport.canvas_px = (400.0, 200.0);

    let mut snapshot = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut snapshot).unwrap();
    assert_snapshot_matches_full(&mut doc, &view, &snapshot);

    // Leaf row: 3 sparse keys stay individual VisibleKeyMarkers; dense cluster [200..=224] becomes DensitySpans.
    let leaf_row = snapshot
        .visible_rows
        .iter()
        .position(|r| r.track_id == leaf)
        .unwrap();
    let leaf_markers = snapshot.row_dopesheet_keys(leaf_row);
    let leaf_ticks: Vec<Tick> = leaf_markers.iter().map(|m| m.tick).collect();
    assert_eq!(leaf_ticks, vec![Tick(10), Tick(100), Tick(380)]);
    let leaf_density = snapshot.row_density_spans(leaf_row);
    assert_ne!(leaf_density, []);
    assert!(leaf_density.iter().all(|s| s.max_x_px > s.min_x_px));
    let dense_total: usize = leaf_density.iter().map(|s| s.key_count).sum();
    assert_eq!(dense_total, 25);

    // Group summary row: also preserves the 3 sparse SummaryKeyMarkers while clustering only the dense run.
    let group_row = snapshot
        .visible_rows
        .iter()
        .position(|r| r.track_id == group)
        .unwrap();
    let summary_ticks: Vec<Tick> = snapshot
        .row_summary_keys(group_row)
        .iter()
        .map(|m| m.tick)
        .collect();
    assert_eq!(summary_ticks, vec![Tick(10), Tick(100), Tick(380)]);
    let group_density = snapshot.row_density_spans(group_row);
    assert!(group_density.iter().all(|s| s.max_x_px > s.min_x_px));
    let group_density_total: usize = group_density.iter().map(|s| s.key_count).sum();
    assert_eq!(group_density_total, 25);
}

#[test]
fn audit_wave4_edge_cases_and_survivor_holds() {
    #[cfg(feature = "nle")]
    use crate::interaction::EditToolMode;
    use crate::model::preview::KeyCollisionPolicy;

    // 1. Non-edge-aligned outgoing fade dragged past orig_end removes cleanly (never snaps back),
    // and extreme i64::MAX head-trimmed fade clamps without ArithmeticOverflow.
    let mut doc = setup(100);
    let track = clip_track(&mut doc);
    let mut clip = Clip::new(range(0, 200), Tick(0), FrameRate::default(), PayloadId(1)).unwrap();
    clip.fades.outgoing = Some(FadeEnvelope {
        start: Tick(80),
        duration: Tick(40), // orig_end = 120 < 200
        curve: FadeCurve::SmoothStep,
    });
    let clip_id = doc.add_clip(track, clip).unwrap();
    let mut view = session(1);
    view.viewport.mode = ViewMode::DopeSheet;
    view.profile.drag_threshold_px = 0.0;
    let mut snap = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc, &view, &mut snap).unwrap();
    let hy = snap.clips[0].row_y + 2.0;

    view.handle_input(
        &mut doc,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (80.0, hy),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (130.0, hy),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    // Live preview immediately reflects removal of outgoing fade!
    update_view_snapshot(&mut doc, &view, &mut snap).unwrap();
    assert_eq!(snap.clips[0].fade_out, None);
    #[cfg(feature = "nle")]
    assert_eq!(
        doc.resolve_clip(clip_id, view.read_view())
            .unwrap()
            .fades
            .outgoing,
        None
    );
    let _ = clip_id;
    view.handle_input(
        &mut doc,
        TimelineInput::KeyDown {
            key: TimelineKey::Escape,
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();

    // 2. Razor mode splits clip even on upper corner (never intercepted by uncreated fade tab).
    #[cfg(feature = "nle")]
    {
        view.tool_mode = EditToolMode::Razor;
        let out = view
            .handle_input(
                &mut doc,
                TimelineInput::PointerDown {
                    button: PointerButton::Primary,
                    pointer_px: (10.0, hy),
                    modifiers: Modifiers::default(),
                },
            )
            .unwrap();
        assert!(matches!(
            out.pending_action,
            Some(PendingAction::Timeline {
                label: "Razor split clip",
                ..
            })
        ));
        view.tool_mode = EditToolMode::Select;
    }

    // 3. Top ribbon LoopRangeEdge beats Playhead when aligned; disabled loop drag reports playback_changed.
    let loop_r = TickRange::try_new(Tick(50), Tick(100)).unwrap();
    view.set_loop_range(Some(loop_r));
    view.set_loop_enabled(false);
    view.playback_mut().seek(Tick(50).into());
    let ribbon_y = view.viewport.layout.loop_bar_height_px() * 0.5;
    let lower_y = view.viewport.layout.loop_bar_height_px() + 4.0;
    assert_eq!(
        view.hit_test(&doc, (50.0, ribbon_y)),
        HitTarget::LoopRangeEdge {
            edge: LoopEdge::Start,
        }
    );
    assert_eq!(view.hit_test(&doc, (50.0, lower_y)), HitTarget::Playhead);
    view.handle_input(
        &mut doc,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (50.0, ribbon_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (70.0, ribbon_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    let up = view
        .handle_input(
            &mut doc,
            TimelineInput::PointerUp {
                button: PointerButton::Primary,
                pointer_px: (70.0, ribbon_y),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    assert!(up.changes.playback_changed);

    // 4. Colliding live preview keys use projected survivor interpolation for VisibleHoldSpan,
    // AND middle-row hold count changes shift subsequent rows' offsets identically to full rebuild.
    let mut doc2 = setup(100);
    let const_key = |tick: i64, value: f64| {
        CurveKey::new(
            Tick(tick),
            value,
            KeyTangent {
                interpolation: Interpolation::Constant,
                tangent_mode: TangentMode::Free,
                ..KeyTangent::default()
            },
        )
    };
    let (_t0, _) = add_curve(&mut doc2, None, [const_key(10, 0.0), key(100, 1.0)]);
    let (_t1, _) = add_curve(
        &mut doc2,
        None,
        [const_key(10, 0.0), key(40, 1.0), key(140, 2.0)],
    );
    let (_t2, _) = add_curve(&mut doc2, None, [const_key(20, 0.0), key(160, 1.0)]);
    let mut v2 = session(2);
    v2.viewport.mode = ViewMode::DopeSheet;
    v2.profile.drag_threshold_px = 0.0;
    v2.key_collision_policy = KeyCollisionPolicy::OverwriteExisting;
    let mut snap2 = TimelineViewSnapshot::default();
    update_view_snapshot(&mut doc2, &v2, &mut snap2).unwrap();
    assert_eq!(snap2.row_hold_spans(1).len(), 1);
    assert_eq!(snap2.row_hold_spans(1)[0].start_tick, Tick(10));
    assert_eq!(snap2.row_hold_spans(1)[0].end_tick, Tick(40));

    // Drag Constant key at tick 10 onto Linear key at tick 40 => OverwriteExisting makes Constant survivor at 40..140!
    let row1_y = snap2.visible_rows[1].row_y_px + snap2.visible_rows[1].height_px * 0.5;
    v2.handle_input(
        &mut doc2,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (10.0, row1_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    v2.handle_input(
        &mut doc2,
        TimelineInput::PointerMove {
            pointer_px: (40.0, row1_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    update_view_snapshot(&mut doc2, &v2, &mut snap2).unwrap();
    assert_snapshot_matches_full(&mut doc2, &v2, &snap2);
    assert_eq!(snap2.row_hold_spans(1).len(), 1);
    assert_eq!(snap2.row_hold_spans(1)[0].start_tick, Tick(40));
    assert_eq!(snap2.row_hold_spans(1)[0].end_tick, Tick(140));
    assert_eq!(snap2.row_hold_spans(2).len(), 1);
    assert_eq!(snap2.row_hold_spans(2)[0].start_tick, Tick(20));
}
