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
