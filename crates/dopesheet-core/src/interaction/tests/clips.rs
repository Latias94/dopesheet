use proptest::prelude::*;

use crate::model::{ClipPlacementPolicy, Marker, MarkerTrack};
use crate::nle::{
    ConstraintBlocker, MarkerRipplePolicy, RipplePreviewMode, SpanningClipPolicy, apply_plan,
};

use super::super::clip_gesture::{ClipAction, ClipDrag};
use super::*;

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
    let plan = view
        .handle_input(&mut doc, up((190.0, 40.0)))
        .unwrap()
        .nle_plan
        .unwrap();
    assert_eq!(doc.history_head(), committed);
    apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(moving).unwrap().range().unwrap(), range(70, 100));
    assert_eq!(doc.clip(peer).unwrap().range().unwrap(), range(270, 300));
    assert!(apply_plan(&mut doc, &plan).is_err());
}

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
    let plan = view
        .handle_input(&mut doc, up((105.0, 40.0)))
        .unwrap()
        .nle_plan
        .unwrap();
    apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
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
    let plan = view
        .handle_input(&mut doc, up((180.0, 40.0)))
        .unwrap()
        .nle_plan
        .unwrap();
    apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(left).unwrap().range().unwrap(), range(105, 180));
    assert_eq!(doc.clip(right).unwrap().range().unwrap(), range(180, 230));
    assert_eq!(doc.clip(right).unwrap().warp_phase_offset, Tick(20));
}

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
        assert_eq!(doc.clip(driver).unwrap().range().unwrap(), range(100, 150));
        assert_eq!(doc.clip(spanning).unwrap().range().unwrap(), range(80, 120));
        let plan = view
            .handle_input(&mut doc, up((145.0, 40.0)))
            .unwrap()
            .nle_plan
            .unwrap();
        assert_eq!(plan.splits.len(), 1);
        assert_eq!(plan.splits[0].original, spanning);
        apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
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
    assert!(outcome.nle_plan.is_none());
    assert_eq!(view.overlay_input().ripple_ghosts.len(), 0);
    assert_eq!(view.selection.clips.len(), 0);
}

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
        let drag = ClipDrag::new(&doc, action, Tick(start), RipplePreviewMode::GhostOverlay).unwrap();
        prop_assert_eq!(drag.feasibility.contiguous_delta_range, (-gap, last_gap));
        prop_assert_eq!(drag.feasibility.max_blocker, Some(ConstraintBlocker::OverlapExceeded(track)));
    }
}
