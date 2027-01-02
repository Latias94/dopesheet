#[cfg(feature = "nle")]
use proptest::prelude::*;

#[cfg(feature = "nle")]
use crate::model::ClipPlacementPolicy;
use crate::model::{Marker, MarkerTrack};
#[cfg(feature = "nle")]
use crate::nle::{
    ConstraintBlocker, MarkerRipplePolicy, RipplePreviewMode, SpanningClipPolicy, apply_plan,
};

#[cfg(feature = "nle")]
use super::super::clip_gesture::{ClipAction, ClipDrag};
use super::*;

#[cfg(feature = "nle")]
#[test]
fn body_drag_stops_at_the_connected_overlap_boundary_and_moves_linked_peers() {
    let mut doc = setup(21);
    let video = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let audio = clip_track(&mut doc);
    let moving = clip(&mut doc, video, 0, 30);
    clip(&mut doc, video, 70, 140);
    clip(&mut doc, video, 100, 160);
    let peer = clip(&mut doc, audio, 200, 230);
    doc.add_link_group(&[moving, peer]).unwrap();
    let committed = doc.history_head();
    let mut view = session(1);
    view.handle_input(&mut doc, down((15.0, 40.0), Modifiers::default()))
        .unwrap();
    let feasible = view.clip_feasibility().unwrap();
    assert_eq!(feasible.contiguous_delta_range, (0, 70));
    assert_eq!(
        feasible.max_blocker,
        Some(ConstraintBlocker::OverlapExceeded(video))
    );
    view.handle_input(&mut doc, motion((190.0, 40.0))).unwrap();
    let ghosts = view.overlay_input().ripple_ghosts;
    assert_eq!(ghosts.len(), 2);
    assert_eq!(
        ghosts
            .iter()
            .find(|ghost| ghost.clip_id == moving)
            .unwrap()
            .range,
        range(70, 100)
    );
    assert_eq!(
        ghosts
            .iter()
            .find(|ghost| ghost.clip_id == peer)
            .unwrap()
            .range,
        range(270, 300)
    );
    assert_eq!(doc.clip(moving).unwrap().range().unwrap(), range(0, 30));
    let outcome = view.handle_input(&mut doc, up((190.0, 40.0))).unwrap();
    let plan = outcome.nle_plan().unwrap();
    assert_eq!(doc.history_head(), committed);
    apply_plan(&mut doc, plan).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(moving).unwrap().range().unwrap(), range(70, 100));
    assert_eq!(doc.clip(peer).unwrap().range().unwrap(), range(270, 300));
    assert!(apply_plan(&mut doc, plan).is_err());
}

#[cfg(feature = "nle")]
#[test]
fn head_trim_and_roll_emit_the_same_geometry_as_the_transaction() {
    let mut doc = setup(22);
    let row = clip_track(&mut doc);
    let left = clip(&mut doc, row, 90, 160);
    let right = clip(&mut doc, row, 160, 230);
    let mut view = session(1);
    view.handle_input(&mut doc, down((90.0, 40.0), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((105.0, 40.0))).unwrap();
    assert_eq!(view.overlay_input().ripple_ghosts[0].range, range(105, 160));
    let outcome = view.handle_input(&mut doc, up((105.0, 40.0))).unwrap();
    let plan = outcome.nle_plan().unwrap();
    apply_plan(&mut doc, plan).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(left).unwrap().warp_phase_offset, Tick(15));
    view.handle_input(
        &mut doc,
        down(
            (160.0, 40.0),
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        ),
    )
    .unwrap();
    let outcome = view.handle_input(&mut doc, up((180.0, 40.0))).unwrap();
    let plan = outcome.nle_plan().unwrap();
    apply_plan(&mut doc, plan).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(left).unwrap().range().unwrap(), range(105, 180));
    assert_eq!(doc.clip(right).unwrap().range().unwrap(), range(180, 230));
    assert_eq!(doc.clip(right).unwrap().warp_phase_offset, Tick(20));
}

#[cfg(feature = "nle")]
#[test]
fn ripple_modes_share_one_plan_including_split_fragments_and_markers() {
    for mode in [
        RipplePreviewMode::GhostOverlay,
        RipplePreviewMode::LiveReflow,
    ] {
        let mut doc = setup(23);
        let row = clip_track(&mut doc);
        let sync = clip_track(&mut doc);
        let driver = clip(&mut doc, row, 100, 150);
        let downstream = clip(&mut doc, row, 170, 200);
        let spanning = clip(&mut doc, sync, 80, 120);
        let mut authored = doc.clip(spanning).unwrap().clone();
        authored.set_legacy_fades(Tick(32), Tick(28)).unwrap();
        doc.replace_clip(sync, spanning, authored).unwrap();
        let marker_row = doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();
        let marker = doc
            .add_marker(
                marker_row,
                Marker::new(range(110, 110), PayloadId(0), "cue".into()),
            )
            .unwrap();
        let mut view = session(1);
        view.ripple_tracks.push(sync);
        view.ripple_options.preview = mode;
        view.ripple_options.markers = MarkerRipplePolicy::RippleAll;
        view.ripple_options.spanning = SpanningClipPolicy::AutoSplit;
        view.handle_input(
            &mut doc,
            down(
                (125.0, 40.0),
                Modifiers {
                    alt: true,
                    ..Modifiers::default()
                },
            ),
        )
        .unwrap();
        view.handle_input(&mut doc, motion((145.0, 40.0))).unwrap();
        let ghosts = view.overlay_input().ripple_ghosts;
        let reflow = view.live_reflow_clips();
        let placements = match mode {
            RipplePreviewMode::GhostOverlay => {
                assert_eq!(reflow.len(), 0);
                ghosts
            }
            RipplePreviewMode::LiveReflow => {
                assert_eq!(ghosts.len(), 0);
                assert_eq!(view.live_reflow_markers(), &[(marker, range(130, 130))]);
                reflow
            }
        }
        .to_vec();
        assert_eq!(placements.len(), 4);
        let live_clips = view.overlay_input().live_reflow_clip_data.to_vec();
        assert_eq!(doc.clip(driver).unwrap().range().unwrap(), range(100, 150));
        assert_eq!(doc.clip(spanning).unwrap().range().unwrap(), range(80, 120));
        let outcome = view.handle_input(&mut doc, up((145.0, 40.0))).unwrap();
        let plan = outcome.nle_plan().unwrap();
        assert_eq!(plan.splits.len(), 1);
        assert_eq!(plan.splits[0].original, spanning);
        apply_plan(&mut doc, plan).unwrap().into_inner().unwrap();
        for clip in live_clips {
            assert_eq!(doc.clip(clip.id), Some(&clip));
        }
        for placement in placements {
            assert_eq!(
                doc.clip(placement.clip_id).unwrap().range().unwrap(),
                placement.range
            );
        }
        assert_eq!(
            doc.clip(downstream).unwrap().range().unwrap(),
            range(190, 220)
        );
        assert_eq!(doc.marker(marker).unwrap().range, range(130, 130));
    }
}

#[cfg(feature = "nle")]
#[test]
fn external_edit_discards_structural_preview_and_delayed_release() {
    let mut doc = setup(24);
    let row = clip_track(&mut doc);
    let id = clip(&mut doc, row, 100, 150);
    let mut view = session(1);
    view.handle_input(&mut doc, down((125.0, 40.0), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((180.0, 40.0))).unwrap();
    assert_ne!(view.overlay_input().ripple_ghosts.len(), 0);
    doc.remove_clip(row, id).unwrap();
    let outcome = view.handle_input(&mut doc, up((180.0, 40.0))).unwrap();
    assert!(outcome.needs_redraw);
    assert!(outcome.nle_plan().is_none());
    assert_eq!(view.overlay_input().ripple_ghosts.len(), 0);
    assert_eq!(view.selection.clips.len(), 0);
}

#[cfg(feature = "nle")]
proptest! {
    #[test]
    fn move_feasibility_matches_first_blocking_integer_placement(
        first in 20_i64..60, length in 1_i64..20, gap in 1_i64..18,
        moving_len in 1_i64..20, last_gap in 1_i64..25
    ) {
        let mut doc = setup(25);
        let track = clip_track(&mut doc);
        let start = first + length + gap;
        let end = start + moving_len;
        clip(&mut doc, track, first, first + length);
        let moving = clip(&mut doc, track, start, end);
        clip(&mut doc, track, end + last_gap, end + last_gap + 10);
        let action = ClipAction::Move(alloc::vec![moving]);
        let drag = ClipDrag::new(
            &doc,
            action,
            Tick(start),
            moving,
            range(start, end),
            RipplePreviewMode::GhostOverlay,
            crate::nle::NleEditOptions::default(),
        )
        .unwrap();
        prop_assert_eq!(drag.feasibility.contiguous_delta_range, (-gap, last_gap));
        prop_assert_eq!(drag.feasibility.max_blocker, Some(ConstraintBlocker::OverlapExceeded(track)));
    }
}

#[cfg(feature = "nle")]
#[test]
fn live_head_trim_keeps_the_exact_envelope_phase_of_the_commit() {
    for edit in [
        crate::nle::NleEditOptions::default(),
        crate::nle::NleEditOptions::refit_legacy(),
    ] {
        let mut doc = setup(510);
        let row = clip_track(&mut doc);
        let id = clip(&mut doc, row, 60, 180);
        let mut source = doc.clip(id).unwrap().clone();
        source.set_legacy_fades(Tick(70), Tick(40)).unwrap();
        doc.replace_clip(row, id, source).unwrap();
        let mut view = session(1);
        view.profile.nle_options = edit;
        view.ripple_options.preview = RipplePreviewMode::LiveReflow;
        view.handle_input(&mut doc, down((60., 40.), Modifiers::default()))
            .unwrap();
        let alloc = allocation_counter::measure(|| {
            for x in [82., 100., 95.] {
                view.handle_input(&mut doc, motion((x, 40.))).unwrap();
            }
        });
        assert_eq!(alloc.bytes_total, 0);
        let live = view.overlay_input().live_reflow_clip_data[0].clone();
        let outcome = view.handle_input(&mut doc, up((95., 40.))).unwrap();
        let plan = outcome.nle_plan().unwrap();
        apply_plan(&mut doc, plan).unwrap();
        assert_eq!(doc.clip(id), Some(&live));
    }
}

#[cfg(feature = "nle")]
#[test]
fn infeasible_nearest_marker_does_not_mask_a_legal_snap() {
    let mut doc = setup(511);
    let row = clip_track(&mut doc);
    clip(&mut doc, row, 60, 100);
    clip(&mut doc, row, 150, 190);
    let cues = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    for tick in [109, 113] {
        doc.add_marker(
            cues,
            Marker::new(range(tick, tick), PayloadId(0), "cue".into()),
        )
        .unwrap();
    }
    let mut view = session(1);
    view.snap_config.enabled_time = true;
    view.snap_config.snap_clip_edges = false;
    view.snap_config.snap_frame_grid = false;
    view.handle_input(&mut doc, down((70., 40.), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((123., 40.))).unwrap();
    assert_eq!(view.overlay_input().snap_guides[0].tick, Tick(109));
    assert_eq!(view.overlay_input().ripple_ghosts[0].range, range(109, 149));
}

#[test]
fn marker_only_marquee_selects_points_and_overlapping_regions() {
    let mut doc = setup(512);
    let row = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let ids = [(20, 80), (100, 100), (160, 170)].map(|(a, b)| {
        doc.add_marker(row, Marker::new(range(a, b), PayloadId(0), "marker".into()))
            .unwrap()
    });
    add_curve(&mut doc, None, [key(90, 0.)]);
    let mut view = session(1);
    view.profile.marquee_targets = crate::interaction::MarqueeTargetMask::MARKERS;
    view.handle_input(&mut doc, down((125., 31.), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((60., 75.))).unwrap();
    assert_eq!(view.selection.markers, ids[..2]);
    assert_eq!(view.selection.keys.len(), 0);
}

#[cfg(feature = "nle")]
#[test]
fn both_clip_anchors_share_priority_ties_and_one_identity_lock() {
    use crate::interaction::{ClipSnapAnchor, SnapRanking, SnapTieBreak};
    let mut doc = setup(630);
    let lane = clip_track(&mut doc);
    clip(&mut doc, lane, 60, 100);
    let cues = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    doc.add_marker(cues, Marker::new(range(99, 99), PayloadId(1), "cue".into()))
        .unwrap();
    for anchor in [ClipSnapAnchor::BothEdges, ClipSnapAnchor::SelectionBounds] {
        let start = |doc: &mut TimelineDoc, ranking, playhead| {
            let mut view = session(1);
            view.snap_config.enabled_time = true;
            view.snap_config.snap_frame_grid = false;
            view.profile.snap_policy.clip_anchor = anchor;
            view.profile.snap_policy.ranking = ranking;
            view.profile.snap_policy.tie_break = SnapTieBreak::Later;
            view.profile.snap_policy.priorities = &[(crate::view::SnapTargetKind::Playhead, 1)];
            view.playback_mut().seek(real(playhead));
            view.handle_input(doc, down((75., 40.), Modifiers::default()))
                .unwrap();
            view
        };
        let mut ranked = start(&mut doc, SnapRanking::PriorityThenDistance, 145);
        ranked.profile.snap_policy.priorities = &[];
        ranked.handle_input(&mut doc, motion((115., 40.))).unwrap();
        assert_eq!(ranked.overlay_input().snap_guides[0].tick, Tick(145));
        let mut tie = start(&mut doc, SnapRanking::DistanceThenPriority, 141);
        tie.handle_input(&mut doc, motion((115., 40.))).unwrap();
        assert_eq!(tie.overlay_input().snap_guides[0].tick, Tick(141));
        let mut sticky = start(&mut doc, SnapRanking::DistanceThenPriority, 145);
        for x in [115., 120.] {
            sticky.handle_input(&mut doc, motion((x, 40.))).unwrap();
            assert_eq!(sticky.overlay_input().snap_guides[0].tick, Tick(99));
        }
        // The end is now ten pixels from the previous start target, outside acquisition.
        sticky.handle_input(&mut doc, motion((84., 40.))).unwrap();
        assert_eq!(sticky.overlay_input().snap_guides, []);
    }
}

#[cfg(feature = "nle")]
#[test]
fn frame_grid_checks_the_feasible_side_of_an_exact_but_blocked_line() {
    use crate::time::{TempoMap, Timebase};
    let mut doc = setup(631);
    doc.set_timebase(Timebase {
        ticks_per_second: 96,
        frame_rate: FrameRate::FPS_24,
        tempo_map: TempoMap::try_new(96, TempoMap::default().points().to_vec()).unwrap(),
        ..Default::default()
    })
    .unwrap();
    let lane = clip_track(&mut doc);
    clip(&mut doc, lane, 60, 100);
    clip(&mut doc, lane, 150, 190);
    let mut view = session(1);
    view.snap_config.enabled_time = true;
    view.snap_config.snap_clip_edges = false;
    view.handle_input(&mut doc, down((70., 40.), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((122., 40.))).unwrap();
    assert_eq!(view.overlay_input().snap_guides[0].tick, Tick(108));
    assert_eq!(view.overlay_input().ripple_ghosts[0].range, range(108, 148));
}

#[cfg(feature = "nle")]
#[test]
fn selection_bounds_retain_the_far_edge_across_more_than_i64_ticks() {
    use crate::interaction::ClipSnapAnchor;
    let mut doc = setup(632);
    let lane = clip_track(&mut doc);
    let far = clip(&mut doc, lane, i64::MIN + 10, i64::MIN + 50);
    let near = clip(&mut doc, lane, 60, 100);
    let mut view = session(1);
    view.selection.clips = vec![far, near];
    view.profile.snap_policy.clip_anchor = ClipSnapAnchor::SelectionBounds;
    view.snap_config.enabled_time = true;
    view.snap_config.snap_frame_grid = false;
    view.playback_mut().seek(real(i64::MIN + 35));
    view.handle_input(&mut doc, down((75., 40.), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((98., 40.))).unwrap();
    assert_eq!(
        view.overlay_input().snap_guides[0].tick,
        Tick(i64::MIN + 35)
    );
}

#[test]
fn marquee_keeps_the_raw_overlay_but_clips_hits_to_both_canvas_edges() {
    let mut doc = setup(631);
    let (curve, [_, left, right, _]) = add_curve(
        &mut doc,
        None,
        [key(20, 0.), key(110, 0.), key(490, 0.), key(580, 0.)],
    );
    let lane = clip_track(&mut doc);
    let markers = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let [_, first, last, _] = [(10, 30), (90, 120), (480, 510), (550, 590)].map(|(a, b)| {
        let id = clip(&mut doc, lane, a, b);
        let cue = doc
            .add_marker(
                markers,
                Marker::new(range(a, b), PayloadId(0), "cue".into()),
            )
            .unwrap();
        (id, cue)
    });
    let mut view = session(1);
    view.viewport.time_min = real(100);
    view.profile.marquee_targets |= crate::interaction::MarqueeTargetMask::MARKERS;
    for (x, key, (clip, marker)) in [(-120., left, first), (520., right, last)] {
        view.handle_input(&mut doc, down((200., 31.), Modifiers::default()))
            .unwrap();
        view.handle_input(&mut doc, motion((x, 102.))).unwrap();
        let rect = view.overlay_input().selection_rect.unwrap();
        assert_eq!((rect.min_x, rect.max_x), (x.min(200.), x.max(200.)));
        assert_eq!(view.selection.keys, [(curve, key)]);
        assert_eq!(view.selection.clips, [clip]);
        assert_eq!(view.selection.markers, [marker]);
        view.handle_input(&mut doc, up((x, 102.))).unwrap();
    }
}

#[test]
fn marquee_excludes_the_row_above_a_shared_or_split_boundary() {
    use crate::view::{ViewMode, YAxisMode};
    let mut doc = setup(632);
    let [a, b] = [(); 2].map(|()| clip_track(&mut doc));
    clip(&mut doc, a, 80, 130);
    let lower = clip(&mut doc, b, 80, 130);
    for end_y in [52., 70.] {
        let mut view = session(1);
        view.handle_input(&mut doc, down((50., 52.), Modifiers::default()))
            .unwrap();
        view.handle_input(&mut doc, motion((150., end_y))).unwrap();
        assert_eq!(view.selection.clips, [lower]);
    }
    let mut view = session(2);
    view.viewport.mode = ViewMode::Split {
        split_ratio: 0.5,
        y_mode: YAxisMode::Raw,
    };
    view.viewport.canvas_px.1 = 100.;
    let split = view.viewport.pane_y_ranges().graph.unwrap().0;
    view.handle_input(&mut doc, down((50., split), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((150., split + 10.)))
        .unwrap();
    assert!(view.overlay_input().selection_rect.is_some());
    assert_eq!(view.selection.clips, [] as [ClipId; 0]);
}
