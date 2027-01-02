use super::*;
use crate::curve::{CurveSmoothMode, Interpolation, KeyTangent};
use crate::eval::evaluate_curve_at_view;
use crate::interaction::{FalloffCurve, SoftSelectionScope, plan_breakdown_tween};
use crate::model::{CurveKey, CurveTrack};
use crate::transaction::apply_delta;

fn session() -> TimelineSession {
    let mut view = TimelineSession::new(
        SessionId(1),
        Viewport2D {
            time_spanned: 400.0,
            canvas_px: (400.0, 280.0),
            ..Viewport2D::default()
        },
    );
    view.profile.drag_threshold_px = 0.;
    view.snap_config.enabled_time = false;
    view.playback_mut().seek(Tick(-100).into());
    view
}

fn curve<const N: usize>(
    doc: &mut TimelineDoc,
    values: [(i64, f64); N],
    mode: TangentMode,
) -> (TrackId, [KeyId; N]) {
    let mut curve = CurveTrack::default();
    curve.smooth_mode = CurveSmoothMode::ContinuousAccel;
    let keys = values.map(|(tick, value)| {
        curve
            .insert_key(CurveKey::new(
                Tick(tick),
                value,
                KeyTangent {
                    interpolation: Interpolation::Linear,
                    tangent_mode: mode,
                    ..KeyTangent::default()
                },
            ))
            .unwrap()
    });
    (doc.add_track(None, TrackKind::Curve(curve)).unwrap(), keys)
}

fn down(view: &mut TimelineSession, doc: &mut TimelineDoc, x: f32) -> LeaseId {
    let outcome = view
        .handle_input(
            doc,
            TimelineInput::PointerDown {
                pointer_px: (x, 40.0),
                modifiers: Modifiers::default(),
                button: PointerButton::Primary,
            },
        )
        .unwrap();
    let Some(LeaseEvent::Begun(lease)) = outcome.lease_event else {
        panic!("expected curve drag")
    };
    lease
}

fn drag(view: &mut TimelineSession, doc: &mut TimelineDoc, x: f32) -> InputOutcome {
    view.handle_input(
        doc,
        TimelineInput::PointerMove {
            pointer_px: (x, 40.0),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap()
}

fn active_times(doc: &TimelineDoc, track: TrackId) -> &[Tick] {
    doc.resolve_curve_track(track, ReadView::ActivePreview)
        .unwrap()
        .samples()
        .times()
}

#[test]
fn soft_drag_leaves_the_anchor_gap_stationary_and_excludes_weighted_keys_from_snap() {
    let mut doc = TimelineDoc::new(crate::DocId(101));
    let (track, [a, _, _, b]) = curve(
        &mut doc,
        [(100, 0.0), (120, 0.0), (200, 0.0), (300, 0.0)],
        TangentMode::Free,
    );
    let mut view = session();
    view.selection.keys = vec![(track, a), (track, b)];
    let hard = view.selection.clone();
    view.snap_config = SnapConfig {
        enabled_time: true,
        snap_frame_grid: false,
        snap_playhead: false,
        time_radius_px: 3.0,
        ..SnapConfig::default()
    };
    view.soft_selection = SoftSelectionConfig {
        enabled: true,
        radius_ticks: 40,
        falloff: FalloffCurve::Linear,
        ..SoftSelectionConfig::default()
    };
    let lease = down(&mut view, &mut doc, 100.0);
    let allocations = allocation_counter::measure(|| {
        for _ in 0..16 {
            for x in [122.0, 121.0] {
                assert_eq!(
                    drag(&mut view, &mut doc, x).lease_event,
                    Some(LeaseEvent::Updated(lease))
                );
                assert_eq!(view.overlay_input().snap_guides, []);
                assert_eq!(view.selection, hard);
            }
        }
    });
    assert_eq!(allocations.bytes_total, 0);
    assert_eq!(allocations.count_total, 0);
    assert_eq!(
        active_times(&doc, track),
        &[Tick(121), Tick(131), Tick(200), Tick(321)]
    );
    assert_eq!(
        doc.curve_track(track).unwrap().times(),
        &[Tick(100), Tick(120), Tick(200), Tick(300)]
    );
}

#[test]
fn cross_track_soft_drag_rolls_back_the_full_projection_on_collision() {
    let mut doc = TimelineDoc::new(crate::DocId(102));
    let (a, [hard, _]) = curve(&mut doc, [(100, 0.0), (110, 0.0)], TangentMode::Free);
    let (b, _) = curve(&mut doc, [(110, 0.0), (130, 0.0)], TangentMode::Free);
    let mut view = session();
    view.selection.keys.push((a, hard));
    view.selection.tracks.push(b);
    view.key_collision_policy = KeyCollisionPolicy::Reject;
    view.soft_selection = SoftSelectionConfig {
        enabled: true,
        radius_ticks: 20,
        falloff: FalloffCurve::Constant,
        scope: SoftSelectionScope::AcrossSelectedTracks,
    };
    let selection = view.selection.clone();
    down(&mut view, &mut doc, 100.0);
    drag(&mut view, &mut doc, 110.0);
    assert_eq!(active_times(&doc, a), &[Tick(110), Tick(120)]);
    assert_eq!(active_times(&doc, b), &[Tick(120), Tick(130)]);
    let version = doc.preview_seq();
    drag(&mut view, &mut doc, 120.0);
    assert_eq!(doc.preview_seq(), version);
    assert_eq!(active_times(&doc, a), &[Tick(110), Tick(120)]);
    assert_eq!(active_times(&doc, b), &[Tick(120), Tick(130)]);
    assert_eq!(view.selection, selection);
    assert_eq!(doc.curve_track(a).unwrap().times(), &[Tick(100), Tick(110)]);
    assert_eq!(doc.curve_track(b).unwrap().times(), &[Tick(110), Tick(130)]);
    drag(&mut view, &mut doc, 115.0);
    assert_eq!(active_times(&doc, b), &[Tick(125), Tick(130)]);
}

#[test]
fn budgeted_blank_tick_scrub_commits_one_history_step_and_cancels_cleanly() {
    let mut doc = TimelineDoc::new(crate::DocId(103));
    let (a, ids) = curve(&mut doc, [(20, 0.0), (80, 12.0)], TangentMode::Auto);
    let (b, _) = curve(&mut doc, [(10, -8.0), (90, 0.0)], TangentMode::AutoClamped);
    let tracks = [a, b];
    let mut view = session();
    let mut history = HistoryStack::default();
    let base = (doc.history_head(), doc.publish_rev());
    let lease = view
        .begin_breakdown_scrub(&mut doc, &tracks, Tick(50), None)
        .unwrap();
    assert_eq!(view.read_view(), ReadView::Preview(lease));
    assert_eq!(active_times(&doc, a), &[Tick(20), Tick(80)]);
    let allocations = allocation_counter::measure(|| {
        for _ in 0..16 {
            for factor in [-0.5, 0.25, 1.5] {
                assert!(view.update_breakdown_scrub(&mut doc, factor).unwrap());
            }
        }
    });
    assert_eq!(allocations.bytes_total, 0);
    assert_eq!(allocations.count_total, 0);
    assert_eq!(active_times(&doc, a), &[Tick(20), Tick(50), Tick(80)]);
    let sample = |doc: &TimelineDoc, track, read_view| {
        evaluate_curve_at_view(doc, track, read_view, Tick(50).into(), None)
            .unwrap()
            .to_bits()
    };
    assert_eq!(sample(&doc, a, ReadView::ActivePreview), 18.0_f64.to_bits());
    assert_eq!(sample(&doc, b, ReadView::ActivePreview), 4.0_f64.to_bits());
    assert_eq!(sample(&doc, a, ReadView::Committed), 6.0_f64.to_bits());
    assert_eq!((doc.history_head(), doc.publish_rev()), base);

    let planned = plan_breakdown_tween(&doc, &tracks, Tick(50), 1.5, None)
        .unwrap()
        .into_delta()
        .unwrap();
    let proposal = view.commit_breakdown_scrub(&mut doc).unwrap().unwrap();
    for edit in &proposal.curves {
        assert_eq!(edit.inserted_keys.len(), 1);
        assert_eq!(edit.inserted_keys[0].tick, Tick(50));
        assert_eq!(edit.keys.len(), 2);
        assert!(
            edit.survivor_map
                .iter()
                .all(|&(src, dst)| src == dst && src.generation() != 0)
        );
        let planned_track = planned
            .forward_ops
            .iter()
            .find_map(|op| match op {
                EditOp::ReplaceCurveRange { track, keys, .. } if *track == edit.track => Some(keys),
                _ => None,
            })
            .unwrap();
        for &(id, key) in planned_track {
            if let Some(id) = id {
                assert!(edit.keys.contains(&(id, key)));
            } else {
                assert_eq!(edit.inserted_keys, [key]);
            }
        }
    }
    assert_eq!(doc.preview().active_lease(), None);
    let delta = delta_from_commit_proposal(&doc, &proposal).unwrap();
    let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
    view.accept_commit(&doc, &proposal, &applied.receipt)
        .unwrap();
    history.record(applied, "Breakdown").unwrap();
    assert_eq!(doc.history_head().0, base.0.0 + 1);
    let committed = doc.curve_track(a).unwrap();
    let inserted = committed.dense_to_key()[1];
    assert_ne!(inserted.generation(), 0);
    assert_eq!(committed.dense_to_key(), &[ids[0], inserted, ids[1]]);
    assert_eq!(history.undo_label(), Some("Breakdown"));
    history.undo(&mut doc).unwrap().unwrap();
    assert_eq!(history.undo_label(), None);
    assert_eq!(doc.curve_track(a).unwrap().dense_to_key(), &ids);
    assert_eq!(doc.curve_track(b).unwrap().times(), &[Tick(10), Tick(90)]);

    let undone = (doc.history_head(), doc.publish_rev());
    view.begin_breakdown_scrub(&mut doc, &tracks, Tick(50), None)
        .unwrap();
    view.update_breakdown_scrub(&mut doc, -0.5).unwrap();
    assert!(view.cancel_breakdown_scrub(&mut doc).unwrap());
    assert_eq!((doc.history_head(), doc.publish_rev()), undone);
    assert_eq!(active_times(&doc, a), &[Tick(20), Tick(80)]);
    assert_eq!(sample(&doc, a, ReadView::ActivePreview), 6.0_f64.to_bits());
    assert_eq!(history.redo_label(), Some("Breakdown"));
    history.redo(&mut doc).unwrap().unwrap();
    assert_eq!(
        doc.curve_track(a).unwrap().dense_to_key(),
        &[ids[0], inserted, ids[1]]
    );
    assert_eq!(sample(&doc, b, ReadView::Committed), 4.0_f64.to_bits());
}

#[test]
fn breakdown_rejection_preserves_the_previous_preview_on_all_tracks() {
    let mut doc = TimelineDoc::new(crate::DocId(104));
    let (a, _) = curve(
        &mut doc,
        [(20, 0.0), (50, 9.0), (80, 8.0)],
        TangentMode::Free,
    );
    let (b, _) = curve(
        &mut doc,
        [(20, 0.0), (80, f64::MAX / 4.0)],
        TangentMode::Free,
    );
    let mut view = session();
    view.begin_breakdown_scrub(&mut doc, &[a, b], Tick(50), Some(TangentMode::Free))
        .unwrap();
    view.update_breakdown_scrub(&mut doc, 0.5).unwrap();
    let version = doc.preview_seq();
    assert!(matches!(
        view.update_breakdown_scrub(&mut doc, 8.0),
        Err(CoreError::NonFiniteOrOutOfDomain(_))
    ));
    assert_eq!(doc.preview_seq(), version);
    let proposal = view.commit_breakdown_scrub(&mut doc).unwrap().unwrap();
    assert_eq!(proposal.curves[0].inserted_keys.as_slice(), []);
    assert_eq!(
        proposal.curves[0].keys[1].1.value.to_bits(),
        4.0_f64.to_bits()
    );
    assert_eq!(
        proposal.curves[1].inserted_keys[0].value.to_bits(),
        (f64::MAX / 8.0).to_bits()
    );
}

#[test]
fn preview_only_knots_remain_unselected_in_following_views() {
    let mut doc = TimelineDoc::new(crate::DocId(105));
    let (track, _) = curve(&mut doc, [(20, 0.0), (80, 8.0)], TangentMode::Free);
    let mut owner = session();
    owner
        .begin_breakdown_scrub(&mut doc, &[track], Tick(50), None)
        .unwrap();
    owner.update_breakdown_scrub(&mut doc, 0.75).unwrap();

    let mut peer = session();
    peer.id = SessionId(2);
    peer.follow_active_preview = true;
    drag(&mut peer, &mut doc, 50.0);
    assert!(matches!(
        peer.hit_test(&doc, (50.0, 40.0)),
        HitTarget::Key { .. }
    ));
    assert_eq!(peer.overlay_input().hovered_key(), None);
    let click = |x, y| TimelineInput::PointerDown {
        pointer_px: (x, y),
        button: PointerButton::Primary,
        modifiers: Modifiers::default(),
    };
    peer.handle_input(&mut doc, click(50.0, 40.0)).unwrap();
    assert_eq!(peer.selection.keys, []);

    peer.handle_input(&mut doc, click(35.0, 35.0)).unwrap();
    peer.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (65.0, 45.0),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    assert!(peer.overlay_input().selection_rect.is_some());
    assert_eq!(peer.selection.keys, []);
    assert!(owner.cancel_breakdown_scrub(&mut doc).unwrap());
    assert_eq!(peer.selection.keys, []);
}

#[test]
fn invalidated_breakdown_update_and_commit_release_only_the_local_gesture() {
    let mut doc = TimelineDoc::new(crate::DocId(106));
    let (track, _) = curve(&mut doc, [(20, 0.0), (80, 8.0)], TangentMode::Free);
    let mut view = session();
    for commit in [false, true] {
        let old = view
            .begin_breakdown_scrub(&mut doc, &[track], Tick(50), None)
            .unwrap();
        view.update_breakdown_scrub(&mut doc, 0.5).unwrap();
        assert!(doc.cancel_lease(old).unwrap());
        let peer = doc
            .begin_lease(SessionId(2), &[track], KeyCollisionPolicy::Reject)
            .unwrap();
        let result = if commit {
            view.commit_breakdown_scrub(&mut doc).map(|_| ())
        } else {
            view.update_breakdown_scrub(&mut doc, 0.25).map(|_| ())
        };
        assert_eq!(result, Err(CoreError::InvalidLease { lease: old }));
        assert_eq!(view.read_view(), ReadView::Committed);
        assert_eq!(doc.preview().active_lease(), Some(peer));
        assert!(doc.cancel_lease(peer).unwrap());
    }
}

#[test]
fn breakdown_publishes_one_insert_with_the_scrub_label() {
    let mut doc = TimelineDoc::new(crate::DocId(725));
    let (track, _) = curve(&mut doc, [(0, 0.), (100, 100.)], TangentMode::Free);
    let mut view = session();
    let mut history = HistoryStack::default();
    view.begin_breakdown_scrub(&mut doc, &[track], Tick(50), None)
        .unwrap();
    view.update_breakdown_scrub(&mut doc, 0.75).unwrap();
    let mut out = InputOutcome::default();
    view.finish(&mut doc, &mut out).unwrap();
    assert_eq!(out.pending_kind(), Some(CommitKind::Breakdown));
    view.apply_input_outcome(&mut doc, &mut history, &mut out)
        .unwrap()
        .unwrap();
    let summary = out.committed.unwrap();
    assert_eq!(summary.kind, CommitKind::Breakdown);
    assert_eq!(summary.label, "Breakdown tween");
    assert_eq!(summary.counts.keys, 1);
    assert_eq!(summary.primary, Some(crate::CommitPrimary::Track(track)));
}

#[test]
fn p0_2_p1_8_curve_sculpt_local_lease_zero_alloc_sorted_keys_caps_tangents_prepare_and_warp() {
    let mut doc = TimelineDoc::new(crate::DocId(730));
    let mut ct = CurveTrack::default();
    // Insert keys out of chronological order so KeyId order != dense time order!
    let k_late = ct
        .insert_key(CurveKey::new(Tick(300), 10.0, KeyTangent::default()))
        .unwrap();
    let k_early = ct
        .insert_key(CurveKey::new(Tick(0), 0.0, KeyTangent::default()))
        .unwrap();
    let k_mid2 = ct
        .insert_key(CurveKey::new(Tick(200), 8.0, KeyTangent::default()))
        .unwrap();
    let k_mid1 = ct
        .insert_key(CurveKey::new(Tick(100), 4.0, KeyTangent::default()))
        .unwrap();
    let track = doc.add_track(None, TrackKind::Curve(ct)).unwrap();

    let mut view = session();
    // Requires Caps::KEY_EDIT.
    view.set_edit_capabilities(&mut doc, Caps::SELECTION)
        .unwrap();
    assert!(
        view.begin_curve_sculpt(
            &mut doc,
            &[(track, k_mid1), (track, k_mid2)],
            crate::CurveSculptMode::PushPull
        )
        .is_err()
    );
    view.set_edit_capabilities(&mut doc, Caps::full()).unwrap();

    let lease = view
        .begin_curve_sculpt(
            &mut doc,
            &[(track, k_mid1), (track, k_mid2)],
            crate::CurveSculptMode::PushPull,
        )
        .unwrap();
    // Warm once, then verify 0 B allocation on repeated updates.
    assert!(view.update_curve_sculpt(&mut doc, 1.5).unwrap());
    let allocs = allocation_counter::measure(|| {
        assert!(view.update_curve_sculpt(&mut doc, 1.25).unwrap());
        assert!(view.update_curve_sculpt(&mut doc, 1.75).unwrap());
    });
    assert_eq!((allocs.count_total, allocs.bytes_total), (0, 0));

    // Verify BOTH out-of-order KeyIds were actually sculpted (none silently dropped by binary search!).
    let preview = doc
        .resolve_curve_track(track, ReadView::Preview(lease))
        .unwrap();
    let samples = preview.samples();
    assert_ne!(samples.values()[1], 4.0);
    assert_ne!(samples.values()[2], 8.0);
    // Automatic tangents recalculated by local lease.
    assert_ne!(samples.tangents()[1].out_dv, 0.0);

    // Non-consuming prepare_curve_sculpt_commit works and publishes cleanly.
    let prepared = view
        .prepare_curve_sculpt_commit(&doc)
        .unwrap()
        .expect("prepared sculpt edit");
    assert_eq!(doc.preview().active_lease(), Some(lease));
    let _ = (k_early, k_late);
    doc.publish_prepared(prepared).unwrap();
    view.sync_document(&mut doc).unwrap();
    assert_eq!(view.active_gesture(), None);

    // Warp dependent validation rolls back to previous valid factor on out-of-bounds overshoot.
    let mut wdoc = TimelineDoc::new(crate::DocId(731));
    let mut warp = CurveTrack::default();
    let wk0 = warp
        .insert_key(CurveKey::new(Tick(0), 0.0, KeyTangent::default()))
        .unwrap();
    let wk1 = warp
        .insert_key(CurveKey::new(Tick(50), 60.0, KeyTangent::default()))
        .unwrap();
    let wk2 = warp
        .insert_key(CurveKey::new(Tick(100), 100.0, KeyTangent::default()))
        .unwrap();
    let wtrack = wdoc.add_track(None, TrackKind::Curve(warp)).unwrap();
    let clip_track = wdoc
        .add_track(None, TrackKind::Clip(crate::model::ClipTrack::default()))
        .unwrap();
    let mut clip = crate::model::Clip::new(
        TickRange::try_new(Tick(0), Tick(100)).unwrap(),
        Tick::ZERO,
        crate::time::FrameRate::FPS_24,
        crate::id::PayloadId(1),
    )
    .unwrap();
    clip.available_range = Some(TickRange::try_new(Tick(0), Tick(120)).unwrap());
    clip.time_warp = crate::model::ClipTimeWarp::Curve(crate::ScalarCurveRef(wtrack));
    wdoc.add_clip(clip_track, clip).unwrap();

    let mut wview = session();
    let wlease = wview
        .begin_curve_sculpt(
            &mut wdoc,
            &[(wtrack, wk1)],
            crate::CurveSculptMode::PushPull,
        )
        .unwrap();
    let _ = (wk0, wk2);
    // Valid update inside [0, 120]: chord=50, 50 + (60 - 50) * 2.0 = 70.0.
    assert!(wview.update_curve_sculpt(&mut wdoc, 2.0).unwrap());
    let valid_val = wdoc
        .resolve_curve_track(wtrack, ReadView::Preview(wlease))
        .unwrap()
        .samples()
        .values()[1];
    assert!((valid_val - 70.0).abs() < 1e-6);
    // Extreme overshoot (50 + 10*10 = 150 > 120) -> rolled back to previous valid value!
    let _ = wview.update_curve_sculpt(&mut wdoc, 10.0).unwrap();
    let after_rollback = wdoc
        .resolve_curve_track(wtrack, ReadView::Preview(wlease))
        .unwrap()
        .samples()
        .values()[1];
    assert_eq!(after_rollback, valid_val);
}

#[cfg(feature = "nle")]
#[test]
fn p0_3_p1_9_single_draft_shift_razor_pane_guard_and_hover_validation() {
    use crate::model::{Clip, ClipPlacementPolicy, ClipTrack};
    use crate::nle::{CrossfadeEditPolicy, NleEditOptions, apply_plan};
    use crate::time::FrameRate;

    let mut doc = TimelineDoc::new(crate::DocId(732));
    let t1 = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let t2 = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let c1 = doc
        .add_clip(
            t1,
            Clip::new(
                TickRange::try_new(Tick(0), Tick(200)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                crate::id::PayloadId(1),
            )
            .unwrap(),
        )
        .unwrap();
    let c2 = doc
        .add_clip(
            t2,
            Clip::new(
                TickRange::try_new(Tick(0), Tick(200)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                crate::id::PayloadId(2),
            )
            .unwrap(),
        )
        .unwrap();
    doc.add_link_group(&[c1, c2]).unwrap();

    let mut view = session();
    view.viewport.mode = crate::view::ViewMode::Split {
        split_ratio: 0.5,
        y_mode: crate::view::YAxisMode::Raw,
    };
    view.tool_mode = EditToolMode::Razor;
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };

    // Shift-Razor in Graph pane (lower half) must NOT trigger a razor split.
    let graph_y = view.viewport.pane_y_ranges().graph.unwrap().0 + 20.0;
    let out_graph = view
        .handle_input(
            &mut doc,
            TimelineInput::PointerDown {
                button: PointerButton::Primary,
                pointer_px: (100.0, graph_y),
                modifiers: shift,
            },
        )
        .unwrap();
    assert!(out_graph.pending_action.is_none());
    view.cancel_gesture(&mut doc).unwrap();

    // Shift-Razor in DopeSheet pane splits linked clips across both tracks in ONE Draft!
    let sheet_y = view.viewport.pane_y_ranges().dopesheet.unwrap().0 + 10.0;
    let out_sheet = view
        .handle_input(
            &mut doc,
            TimelineInput::PointerDown {
                button: PointerButton::Primary,
                pointer_px: (100.0, sheet_y),
                modifiers: shift,
            },
        )
        .unwrap();
    let plan = out_sheet.nle_plan().expect("single-draft shift-razor plan");
    apply_plan(&mut doc, plan).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip_track(t1).unwrap().clips().len(), 2);
    assert_eq!(doc.clip_track(t2).unwrap().clips().len(), 2);

    // Hover validation inside crossfade under CrossfadeEditPolicy::RejectInsideTransition => allowed=false, NotAllowed.
    let mut xdoc = TimelineDoc::new(crate::DocId(733));
    let xt = xdoc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let _xl = xdoc
        .add_clip(
            xt,
            Clip::new(
                TickRange::try_new(Tick(0), Tick(120)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                crate::id::PayloadId(1),
            )
            .unwrap(),
        )
        .unwrap();
    let _xr = xdoc
        .add_clip(
            xt,
            Clip::new(
                TickRange::try_new(Tick(80), Tick(120)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                crate::id::PayloadId(2),
            )
            .unwrap(),
        )
        .unwrap();

    let mut xview = session();
    xview.tool_mode = EditToolMode::Razor;
    xview.profile.nle_options = NleEditOptions {
        crossfade_edit: CrossfadeEditPolicy::RejectInsideTransition,
        ..NleEditOptions::default()
    };
    let hover_blocked = xview
        .handle_input(
            &mut xdoc,
            TimelineInput::PointerMove {
                pointer_px: (100.0, 40.0),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    assert_eq!(hover_blocked.cursor, CursorHint::NotAllowed);
    assert_eq!(xview.razor_preview().map(|r| r.allowed), Some(false));

    let hover_ok = xview
        .handle_input(
            &mut xdoc,
            TimelineInput::PointerMove {
                pointer_px: (40.0, 40.0),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    assert_eq!(hover_ok.cursor, CursorHint::Crosshair);
    assert_eq!(xview.razor_preview().map(|r| r.allowed), Some(true));
}

#[test]
fn p1_c_geometry_grouped_by_unit_quat_parity() {
    use crate::model::{QuatTrack, TrackProperties, UnitTag};
    use crate::view::{QuatGraphMode, ViewMode, YAxisMode};

    let mut doc = TimelineDoc::new(crate::DocId(734));
    let mut ct = CurveTrack::default();
    ct.insert_key(CurveKey::new(Tick(0), 0.0, KeyTangent::default()))
        .unwrap();
    let curve_id = doc.add_track(None, TrackKind::Curve(ct)).unwrap();
    doc.set_track_properties(
        curve_id,
        TrackProperties {
            unit: UnitTag::Degrees,
            ..TrackProperties::default()
        },
    )
    .unwrap();
    let mut qt = QuatTrack::default();
    qt.insert_key(
        Tick(0),
        [0.0, 0.0, 0.0, 1.0],
        crate::curve::QuatInterp::Slerp,
    )
    .unwrap();
    doc.add_track(None, TrackKind::Quat(qt)).unwrap();

    let mut view = session();
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::GroupedByUnit,
    };
    // Degrees + ComponentsXyzw (Unitless) -> heterogeneous -> normalized!
    view.viewport.quat_graph_mode = QuatGraphMode::ComponentsXyzw;
    assert!(view.geometry(&doc).normalized());
    // Degrees + AngularVelocityDeg (Degrees) -> homogeneous -> NOT normalized!
    view.viewport.quat_graph_mode = QuatGraphMode::AngularVelocityDeg;
    assert!(!view.geometry(&doc).normalized());
    // Degrees + AngularVelocityRad (Radians) -> heterogeneous -> normalized!
    view.viewport.quat_graph_mode = QuatGraphMode::AngularVelocityRad;
    assert!(view.geometry(&doc).normalized());
}

#[test]
fn p1_d_tangent_drag_non_weighted_mirrored_auto_promote_and_alt_break() {
    use crate::curve::TangentFlags;
    use crate::view::{ViewMode, YAxisMode};

    // 1. Non-weighted Aligned keeps dt locked at ±span/3 while updating dv from pointer slope.
    let mut doc = TimelineDoc::new(crate::DocId(735));
    let third = 40.0 / 3.0;
    let mut ct = CurveTrack::default();
    ct.insert_key(CurveKey::new(Tick(60), 0.0, KeyTangent::default()))
        .unwrap();
    let mid = ct
        .insert_key(CurveKey::new(
            Tick(100),
            2.0,
            KeyTangent {
                in_dt: -third,
                in_dv: 0.0,
                out_dt: third,
                out_dv: 0.0,
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Aligned,
                flags: TangentFlags::empty(),
            },
        ))
        .unwrap();
    ct.insert_key(CurveKey::new(Tick(140), 4.0, KeyTangent::default()))
        .unwrap();
    let track = doc.add_track(None, TrackKind::Curve(ct)).unwrap();

    let mut view = session();
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.viewport.value_min = 0.0;
    view.viewport.value_max = 4.0;
    view.selection.keys.push((track, mid));
    let pane = view.viewport.pane_y_ranges().graph.unwrap();
    let mid_y = view
        .viewport
        .value_to_y_f64(2.0, f64::from(pane.0), f64::from(pane.1 - pane.0)) as f32;
    let hx = (100.0 + third) as f32;
    view.handle_input(
        &mut doc,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (hx, mid_y),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (hx + 20.0, mid_y - 30.0),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    let edited = doc
        .resolve_curve_track(track, view.read_view())
        .unwrap()
        .samples()
        .tangents()[1];
    assert!((edited.out_dt - third).abs() < 1e-6);
    assert!((edited.in_dt + third).abs() < 1e-6);
    assert!(edited.out_dv > 0.0);
    assert!((edited.in_dv + edited.out_dv).abs() < 1e-6);
    view.cancel_gesture(&mut doc).unwrap();

    // 2. MIRRORED_WEIGHT + Aligned mirrors dt length & colinear dv, and Alt clears MIRRORED_WEIGHT.
    let mut doc2 = TimelineDoc::new(crate::DocId(736));
    let mut ct2 = CurveTrack::default();
    ct2.insert_key(CurveKey::new(Tick(60), 0.0, KeyTangent::default()))
        .unwrap();
    let mid2 = ct2
        .insert_key(CurveKey::new(
            Tick(100),
            2.0,
            KeyTangent {
                in_dt: -10.0,
                in_dv: 0.0,
                out_dt: 10.0,
                out_dv: 0.0,
                interpolation: Interpolation::CubicBezier,
                tangent_mode: TangentMode::Aligned,
                flags: TangentFlags::WEIGHTED | TangentFlags::MIRRORED_WEIGHT,
            },
        ))
        .unwrap();
    ct2.insert_key(CurveKey::new(Tick(140), 4.0, KeyTangent::default()))
        .unwrap();
    let t2 = doc2.add_track(None, TrackKind::Curve(ct2)).unwrap();
    let mut view2 = session();
    view2.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view2.viewport.value_min = 0.0;
    view2.viewport.value_max = 4.0;
    view2.selection.keys.push((t2, mid2));
    view2
        .handle_input(
            &mut doc2,
            TimelineInput::PointerDown {
                button: PointerButton::Primary,
                pointer_px: (110.0, mid_y),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    view2
        .handle_input(
            &mut doc2,
            TimelineInput::PointerMove {
                pointer_px: (125.0, mid_y - 20.0),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    let mirrored = doc2
        .resolve_curve_track(t2, view2.read_view())
        .unwrap()
        .samples()
        .tangents()[1];
    assert_eq!(mirrored.out_dt, 25.0);
    assert_eq!(mirrored.in_dt, -25.0);
    assert!((mirrored.in_dv + mirrored.out_dv).abs() < 1e-6);
    assert!(mirrored.flags.contains(TangentFlags::MIRRORED_WEIGHT));

    // Holding Alt breaks to Free and clears MIRRORED_WEIGHT.
    view2
        .handle_input(
            &mut doc2,
            TimelineInput::PointerMove {
                pointer_px: (122.0, mid_y - 15.0),
                modifiers: Modifiers {
                    alt: true,
                    ..Default::default()
                },
            },
        )
        .unwrap();
    let broken = doc2
        .resolve_curve_track(t2, view2.read_view())
        .unwrap()
        .samples()
        .tangents()[1];
    assert_eq!(broken.tangent_mode, TangentMode::Free);
    assert!(!broken.flags.contains(TangentFlags::MIRRORED_WEIGHT));
    view2.cancel_gesture(&mut doc2).unwrap();
}

#[test]
fn p1_10_p2_session_commands_marquee_dim_unpinned_and_ghost_limits() {
    use crate::model::KeyframeType;
    use crate::view::{ViewMode, YAxisMode};

    // 1. PopSubSequence returns consumed=false.
    let mut doc = TimelineDoc::new(crate::DocId(737));
    let (track, [k0, k1, k2]) = curve(
        &mut doc,
        [(10, 0.0), (50, 1.0), (90, 2.0)],
        TangentMode::Free,
    );
    let delta = EditDelta::new(
        &doc,
        vec![EditOp::SetKeyTypes {
            track,
            entries: vec![(k0, KeyframeType::Extreme), (k2, KeyframeType::Extreme)],
        }],
    );
    apply_delta(&mut doc, &delta).unwrap();
    let _ = k1;
    let mut view = session();
    let pop_out = view
        .execute_command(&mut doc, TimelineCommand::PopSubSequence)
        .unwrap();
    assert!(!pop_out.consumed);

    // 2. adjacent_key_of_type backward jump finds exact nearest prior Extreme key.
    view.playback_mut().seek(Tick(100).into());
    view.execute_command(
        &mut doc,
        TimelineCommand::JumpPrevKeyOfType(KeyframeType::Extreme),
    )
    .unwrap();
    assert_eq!(view.playback().playhead(), TickReal::from_tick(Tick(90)));
    view.execute_command(
        &mut doc,
        TimelineCommand::JumpPrevKeyOfType(KeyframeType::Extreme),
    )
    .unwrap();
    assert_eq!(view.playback().playhead(), TickReal::from_tick(Tick(10)));

    // 3. DimUnpinned marquee in Graph pane skips unpinned curves.
    let (pinned_track, [pk0, _]) = curve(&mut doc, [(20, 1.0), (80, 1.0)], TangentMode::Free);
    view.sync_document(&mut doc).unwrap();
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.viewport.value_min = -1.0;
    view.viewport.value_max = 3.0;
    view.toggle_pin_curve(pinned_track);
    view.set_curve_isolation(CurveIsolationMode::DimUnpinned);
    view.handle_input(
        &mut doc,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (5.0, 35.0),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (150.0, 260.0),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (150.0, 260.0),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    assert!(view.selection.keys.contains(&(pinned_track, pk0)));
    assert!(view.selection.keys.iter().all(|&(t, _)| t == pinned_track));

    // 4. capture_ghost_curves enforces MAX_TRACKS pre-clone.
    let mut gdoc = TimelineDoc::new(crate::DocId(738));
    let mut many_tracks = Vec::new();
    for _ in 0..=GhostCurveSnapshot::MAX_TRACKS {
        many_tracks.push(
            gdoc.add_track(None, TrackKind::Curve(CurveTrack::default()))
                .unwrap(),
        );
    }
    let mut gview = session();
    assert!(matches!(
        gview.capture_ghost_curves(&gdoc, &many_tracks),
        Err(CoreError::CapacityExceeded { .. })
    ));
}

#[cfg(feature = "nle")]
#[test]
fn p1_10_p1_11_alt_ignore_links_roll_clip_body_ripple_tracks_and_plan_clip_commit() {
    use crate::model::{Clip, ClipTrack, Marker, MarkerTrack};
    use crate::time::FrameRate;

    // 1. Alt+Drag clip ignores links (moves only dragged clip).
    let mut doc = TimelineDoc::new(crate::DocId(739));
    let t1 = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let t2 = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let c1 = doc
        .add_clip(
            t1,
            Clip::new(
                TickRange::try_new(Tick(50), Tick(80)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                crate::id::PayloadId(1),
            )
            .unwrap(),
        )
        .unwrap();
    let c2 = doc
        .add_clip(
            t2,
            Clip::new(
                TickRange::try_new(Tick(50), Tick(80)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                crate::id::PayloadId(2),
            )
            .unwrap(),
        )
        .unwrap();
    doc.add_link_group(&[c1, c2]).unwrap();

    let mut view = session();
    let mut history = HistoryStack::default();
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    view.handle_input(
        &mut doc,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (90.0, 40.0),
            modifiers: alt,
        },
    )
    .unwrap();
    view.handle_input_uncontrolled(
        &mut doc,
        &mut history,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (110.0, 40.0),
            modifiers: alt,
        },
    )
    .unwrap();
    assert_eq!(doc.clip(c1).unwrap().start, Tick(70));
    assert_eq!(doc.clip(c2).unwrap().start, Tick(50));

    // 2. EditToolMode::Roll on ClipBody picks nearest feasible seam and never falls through to MoveClips.
    let mut rdoc = TimelineDoc::new(crate::DocId(740));
    let rt = rdoc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let _alone = rdoc
        .add_clip(
            rt,
            Clip::new(
                TickRange::try_new(Tick(50), Tick(100)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                crate::id::PayloadId(1),
            )
            .unwrap(),
        )
        .unwrap();
    let mut rview = session();
    rview.tool_mode = EditToolMode::Roll;
    rview
        .handle_input(
            &mut rdoc,
            TimelineInput::PointerDown {
                button: PointerButton::Primary,
                pointer_px: (100.0, 40.0),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    // Isolated clip has no feasible roll seam -> clean no-op, NOT MoveClips!
    assert_eq!(rview.active_gesture(), None);

    // Adjacent clip makes End seam feasible when clicking ClipBody!
    let _right = rdoc
        .add_clip(
            rt,
            Clip::new(
                TickRange::try_new(Tick(150), Tick(100)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                crate::id::PayloadId(2),
            )
            .unwrap(),
        )
        .unwrap();
    rview.sync_document(&mut rdoc).unwrap();
    rview
        .handle_input(
            &mut rdoc,
            TimelineInput::PointerDown {
                button: PointerButton::Primary,
                pointer_px: (100.0, 40.0),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    assert_eq!(rview.active_gesture(), Some(GestureKind::Roll));
    rview.cancel_gesture(&mut rdoc).unwrap();

    // 3. RippleDeleteLoopRange & InsertGapAtPlayhead respect non-empty ripple_tracks.
    let mut rpdoc = TimelineDoc::new(crate::DocId(741));
    let rp1 = rpdoc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let rp2 = rpdoc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let rpc1 = rpdoc
        .add_clip(
            rp1,
            Clip::new(
                TickRange::try_new(Tick(100), Tick(50)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                crate::id::PayloadId(1),
            )
            .unwrap(),
        )
        .unwrap();
    let rpc2 = rpdoc
        .add_clip(
            rp2,
            Clip::new(
                TickRange::try_new(Tick(100), Tick(50)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                crate::id::PayloadId(2),
            )
            .unwrap(),
        )
        .unwrap();
    let mut rpview = session();
    rpview.ripple_tracks.push(rp1);
    rpview.set_loop_range(Some(TickRange::try_new(Tick(20), Tick(30)).unwrap()));
    let mut rphist = HistoryStack::default();
    let mut out = rpview
        .execute_command(&mut rpdoc, TimelineCommand::RippleDeleteLoopRange)
        .unwrap();
    rpview
        .apply_input_outcome(&mut rpdoc, &mut rphist, &mut out)
        .unwrap();
    assert_eq!(rpdoc.clip(rpc1).unwrap().start, Tick(70));
    assert_eq!(rpdoc.clip(rpc2).unwrap().start, Tick(100));

    // 4. plan_clip_commit validates begin_stamp and Caps::MARKER_EDIT.
    let mut mdoc = TimelineDoc::new(crate::DocId(742));
    let mt_clip = mdoc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mt_mark = mdoc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    mdoc.add_clip(
        mt_clip,
        Clip::new(
            TickRange::try_new(Tick(40), Tick(60)).unwrap(),
            Tick::ZERO,
            FrameRate::FPS_24,
            crate::id::PayloadId(1),
        )
        .unwrap(),
    )
    .unwrap();
    mdoc.add_marker(
        mt_mark,
        Marker::new(
            TickRange::try_new(Tick(120), Tick::ZERO).unwrap(),
            crate::id::PayloadId(2),
            "M".into(),
        ),
    )
    .unwrap();
    let mut mview = session();
    mview.tool_mode = EditToolMode::Ripple;
    mview.ripple_tracks.push(mt_mark);
    mview
        .handle_input(
            &mut mdoc,
            TimelineInput::PointerDown {
                button: PointerButton::Primary,
                pointer_px: (70.0, 40.0),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    mview
        .handle_input(
            &mut mdoc,
            TimelineInput::PointerMove {
                pointer_px: (90.0, 40.0),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    // Stale publication stamp must fail plan_clip_commit!
    mdoc.add_track(None, TrackKind::Group).unwrap();
    assert!(mview.plan_clip_commit(&mdoc).is_err());
}

#[test]
fn w5a_live_time_extend_order_clamping_stale_lease_and_zero_alloc() {
    use crate::curve::QuatInterp;
    use crate::id::PayloadId;
    use crate::interaction::TimeExtendSide;
    use crate::model::{DiscreteTrack, QuatTrack};

    let mut doc = TimelineDoc::new(crate::DocId(760));
    let mut curve = CurveTrack::default();
    curve
        .insert_key(CurveKey::new(Tick(0), 0.0, KeyTangent::default()))
        .unwrap();
    curve
        .insert_key(CurveKey::new(Tick(100), 10.0, KeyTangent::default()))
        .unwrap();
    let ct = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

    let mut quat = QuatTrack::default();
    quat.insert_key(Tick(40), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
        .unwrap();
    quat.insert_key(Tick(60), [0.0, 0.0, 0.0, 1.0], QuatInterp::Slerp)
        .unwrap();
    let qt = doc.add_track(None, TrackKind::Quat(quat)).unwrap();

    let mut disc = DiscreteTrack::default();
    disc.insert_key(Tick(45), PayloadId(1)).unwrap();
    disc.insert_key(Tick(55), PayloadId(2)).unwrap();
    let dt = doc.add_track(None, TrackKind::Discrete(disc)).unwrap();

    let mut view = session();
    assert!(
        view.begin_time_extend(&mut doc, TimeExtendSide::Right, Tick(50))
            .unwrap()
    );
    // Strict order-preserving lower bound across all 3 tracks is controlled by `disc`:
    // last_fixed(45) + 1 - first_moving(55) = -9!
    assert!(view.update_time_extend(&mut doc, -9).unwrap());
    // -10 collides on `disc` (55 - 10 == 45) -> must reject BEFORE mutating preview lease, at 0 B!
    let allocs = allocation_counter::measure(|| {
        let err = view.update_time_extend(&mut doc, -10).unwrap_err();
        assert!(matches!(err, CoreError::EditRejected(_)));
        let ovf = view.update_time_extend(&mut doc, i64::MAX).unwrap_err();
        assert_eq!(ovf, CoreError::ArithmeticOverflow);
        // Valid update back to -5 also allocates 0 B!
        assert!(view.update_time_extend(&mut doc, -5).unwrap());
    });
    assert_eq!((allocs.count_total, allocs.bytes_total), (0, 0));

    // Preview must reflect -5 (never corrupted by the rejected -10 call).
    let lease = doc.active_preview_stamp().unwrap().0;
    assert_eq!(
        doc.resolve_discrete_track(dt, crate::model::preview::ReadView::Preview(lease))
            .unwrap()
            .times(),
        &[Tick(45), Tick(50)]
    );
    let _ = (ct, qt);

    // Externally cancelling the lease must NOT be masked by the delta == prev_delta fast path!
    doc.cancel_lease(lease).unwrap();
    let stale_err = view.update_time_extend(&mut doc, -5).unwrap_err();
    assert!(matches!(stale_err, CoreError::InvalidLease { .. }));
    assert_eq!(view.active_gesture(), None);
}

#[test]
fn w5a_plan_insert_keys_at_tick_uses_authored_value_excluding_wave_modifier() {
    use crate::curve::{CurveModifier, Interpolation, WaveBlend, WaveShape};
    use crate::transaction::apply_delta;

    let mut doc = TimelineDoc::new(crate::DocId(761));
    let mut curve = CurveTrack::default();
    let lin = KeyTangent {
        interpolation: Interpolation::Linear,
        ..KeyTangent::default()
    };
    curve.insert_key(CurveKey::new(Tick(0), 10.0, lin)).unwrap();
    curve
        .insert_key(CurveKey::new(Tick(100), 10.0, lin))
        .unwrap();
    curve
        .add_modifier(CurveModifier::Wave {
            shape: WaveShape::Sine,
            blend: WaveBlend::Additive,
            amplitude: 50.0,
            period_ticks: 200.0,
            phase: 0.0,
            offset: 0.0,
            range: None,
        })
        .unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

    // At tick 50, authored value is 10.0, whereas evaluated value with Wave is 10 + 50 = 60.0!
    let eval_with_wave =
        crate::eval::evaluate_curve_at(&doc, track, Tick(50).into(), None).unwrap();
    assert!((eval_with_wave - 60.0).abs() < 1e-6);

    let delta =
        crate::interaction::ops::plan_insert_keys_at_tick(&doc, &[track], Tick(50)).unwrap();
    apply_delta(&mut doc, &delta).unwrap();
    let inserted = doc.curve_track(track).unwrap();
    let idx = inserted.times().binary_search(&Tick(50)).unwrap();
    assert!(
        (inserted.values()[idx] - 10.0).abs() < 1e-9,
        "plan_insert_keys_at_tick must sample authored value (10.0), not modifier-baked value ({})",
        inserted.values()[idx]
    );
}

#[cfg(feature = "nle")]
#[test]
fn w5a_clip_warp_key_snaps_in_timeline_coordinates() {
    use crate::curve::Interpolation;
    use crate::id::{PayloadId, ScalarCurveRef};
    use crate::model::{Clip, ClipTimeWarp, ClipTrack};
    use crate::time::FrameRate;

    let mut doc = TimelineDoc::new(crate::DocId(762));
    let mut warp_curve = CurveTrack::default();
    let lin = KeyTangent {
        interpolation: Interpolation::Linear,
        ..KeyTangent::default()
    };
    warp_curve
        .insert_key(CurveKey::new(Tick(20), 0.0, lin))
        .unwrap();
    let mid_key = warp_curve
        .insert_key(CurveKey::new(Tick(40), 20.0, lin))
        .unwrap();
    warp_curve
        .insert_key(CurveKey::new(Tick(120), 100.0, lin))
        .unwrap();
    let warp_track = doc.add_track(None, TrackKind::Curve(warp_curve)).unwrap();
    let mut props = doc.track(warp_track).unwrap().properties().clone();
    props.flags.set(crate::model::TrackFlags::HIDDEN, true);
    doc.set_track_properties(warp_track, props).unwrap();

    let clip_track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    // Clip starts at timeline 100, duration 100, warp_phase_offset = 20:
    // local warp key at 40 renders at timeline tick 100 + (40 - 20) = 120!
    let mut clip = Clip::new(
        TickRange::try_new(Tick(100), Tick(100)).unwrap(),
        Tick::ZERO,
        FrameRate::FPS_24,
        PayloadId(1),
    )
    .unwrap();
    clip.warp_phase_offset = Tick(20);
    clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp_track));
    doc.add_clip(clip_track, clip).unwrap();

    let mut view = session();
    view.profile.drag_threshold_px = 0.0;
    view.show_clip_warp_overlay = true;
    view.snap_config.enabled_time = true;
    view.snap_config.snap_frame_grid = false;
    view.snap_config.snap_musical_grid = false;
    view.snap_config.snap_playhead = true;
    view.snap_config.time_radius_px = 10.0;
    view.playback_mut().seek(Tick(150).into());

    // Locate the exact rendered ClipWarpKey pixel at timeline tick 120.
    let top = f64::from(view.viewport.effective_ruler_height_px());
    let bottom = top + f64::from(view.viewport.layout.row_height_px);
    let y_norm = 20.0 / 100.0;
    let ky = crate::interaction::hit::clip_warp_point_canvas_y(top, bottom, y_norm) as f32;
    let hit = view.hit_test(&doc, (120.0, ky));
    assert!(matches!(
        hit,
        crate::interaction::HitTarget::ClipWarpKey { key, .. } if key == mid_key
    ));

    // Drag to x = 146 (within 10px of playhead at 150) -> must snap to timeline 150!
    let mut history = HistoryStack::default();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: (120.0, ky),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (146.0, ky),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    assert_eq!(view.overlay_input().snap_guides[0].tick, Tick(150));
    view.handle_input_uncontrolled(
        &mut doc,
        &mut history,
        TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (146.0, ky),
            modifiers: Modifiers::default(),
        },
    )
    .unwrap();
    // Delta = 150 - 120 = +30 -> local warp key moves 40 -> 70 (timeline 100 + 70 - 20 = 150)!
    assert_eq!(
        doc.curve_track(warp_track)
            .unwrap()
            .key(mid_key)
            .unwrap()
            .tick,
        Tick(70)
    );
}

#[test]
fn w5a_razor_double_click_noop_window_blur_clears_razor_preview_and_cancel_unfreezes() {
    use crate::curve::Interpolation;
    use crate::view::{ViewMode, YAxisMode};

    // 1. Double-clicking a Graph Bézier segment in Razor mode must be a clean no-op!
    let mut doc = TimelineDoc::new(crate::DocId(763));
    let mut curve = CurveTrack::default();
    let bez = KeyTangent {
        interpolation: Interpolation::CubicBezier,
        out_dt: 30.0,
        out_dv: 0.0,
        in_dt: -30.0,
        in_dv: 0.0,
        ..KeyTangent::default()
    };
    curve.insert_key(CurveKey::new(Tick(20), 0.5, bez)).unwrap();
    curve
        .insert_key(CurveKey::new(Tick(180), 0.5, bez))
        .unwrap();
    let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

    let mut view = session();
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.viewport.value_min = 0.0;
    view.viewport.value_max = 1.0;
    let pane = view.viewport.pane_y_ranges().graph.unwrap();
    let mid_y = f32::midpoint(pane.0, pane.1);
    assert!(matches!(
        view.hit_test(&doc, (100.0, mid_y)),
        crate::interaction::HitTarget::CurveSegment { track: t, .. } if t == track
    ));

    view.tool_mode = EditToolMode::Razor;
    let razor_dbl = view
        .handle_input(
            &mut doc,
            TimelineInput::PointerDoubleClick {
                button: PointerButton::Primary,
                pointer_px: (100.0, mid_y),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
    assert!(!razor_dbl.consumed);
    assert!(razor_dbl.pending_action.is_none());

    // 2. WindowBlur clears idle razor_preview while preserving Frozen gestures;
    //    explicit TimelineCommand::Cancel cancels Frozen gestures on standalone sessions!
    #[cfg(feature = "nle")]
    {
        use crate::id::PayloadId;
        use crate::model::{Clip, ClipTrack};
        use crate::time::FrameRate;

        let mut cdoc = TimelineDoc::new(crate::DocId(764));
        let ct = cdoc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        cdoc.add_clip(
            ct,
            Clip::new(
                TickRange::try_new(Tick(40), Tick(100)).unwrap(),
                Tick::ZERO,
                FrameRate::FPS_24,
                PayloadId(1),
            )
            .unwrap(),
        )
        .unwrap();
        let mut rview = session();
        rview.tool_mode = EditToolMode::Razor;
        rview
            .handle_input(
                &mut cdoc,
                TimelineInput::PointerMove {
                    pointer_px: (90.0, 40.0),
                    modifiers: Modifiers::default(),
                },
            )
            .unwrap();
        assert!(rview.razor_preview().is_some());
        let blur = rview
            .handle_input(&mut cdoc, TimelineInput::WindowBlur)
            .unwrap();
        assert!(blur.needs_redraw);
        assert!(rview.razor_preview().is_none());
    }

    // Frozen gesture survives WindowBlur, but explicit TimelineCommand::Cancel cancels it!
    view.tool_mode = EditToolMode::Select;
    view.begin_breakdown_scrub(&mut doc, &[track], Tick(100), None)
        .unwrap();
    assert!(view.gesture.freeze());
    assert!(view.is_awaiting_commit());

    let blur = view
        .handle_input(&mut doc, TimelineInput::WindowBlur)
        .unwrap();
    assert!(!blur.consumed);
    assert!(view.is_awaiting_commit());
    assert!(doc.active_preview_stamp().is_some());

    let cancel = view
        .execute_command(&mut doc, TimelineCommand::Cancel)
        .unwrap();
    assert!(cancel.consumed);
    assert!(!view.is_awaiting_commit());
    assert_eq!(view.active_gesture(), None);
    assert!(doc.active_preview_stamp().is_none());
}
