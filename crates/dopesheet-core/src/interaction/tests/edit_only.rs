//! Authoring and projection without the optional nonlinear editing solver.
use super::*;
use crate::TimelineCommand;

#[test]
fn clip_selection_does_not_capture_drag_or_split_at_playhead() {
    let mut doc = setup(901);
    let lane = clip_track(&mut doc);
    let id = clip(&mut doc, lane, 80, 160);
    let stamp = doc.publication_stamp();
    let seq = doc.preview_seq();
    let mut view = session(1);
    view.ripple_options.preview = crate::RipplePreviewMode::LiveReflow;
    for x in [110., 80., 160.] {
        let out = view
            .handle_input(&mut doc, down((x, 40.), Modifiers::default()))
            .unwrap();
        assert_eq!(view.selection.clips, [id]);
        assert!(out.lease_event.is_none() && view.captured_button().is_none());
        assert!(view.active_gesture().is_none() && view.clip_feasibility().is_none());
        view.handle_input(&mut doc, motion((x + 20., 40.))).unwrap();
        assert!(view.live_reflow_clips().is_empty() && view.live_reflow_markers().is_empty());
        assert_eq!(view.overlay_input().ripple_ghosts, []);
        assert!(
            !view
                .handle_input(&mut doc, up((x + 20., 40.)))
                .unwrap()
                .has_pending_action()
        );
    }
    view.playback_mut().seek(real(120));
    let out = view
        .execute_command(&mut doc, TimelineCommand::SplitAtPlayhead)
        .unwrap();
    assert!(!out.has_pending_action() && !out.consumed);
    assert_eq!(doc.clip_track(lane).unwrap().clips(), &[id]);
    assert_eq!(doc.publication_stamp(), stamp);
    assert_eq!(doc.preview_seq(), seq);
}

#[cfg(feature = "binary")]
#[test]
fn curve_drag_and_undo_preserve_clip_data_in_v2() {
    use crate::binary::{decode_doc, encode_doc, inspect_header};
    let mut doc = setup(902);
    let (track, _) = add_curve(&mut doc, None, [key(80, 1.)]);
    let lane = clip_track(&mut doc);
    let id = clip(&mut doc, lane, 60, 150);
    let mut view = session(1);
    let mut history = crate::HistoryStack::default();
    view.profile.drag_threshold_px = 0.;
    begin(&mut view, &mut doc, (80., 40.));
    view.handle_input(&mut doc, motion((120., 40.))).unwrap();
    assert_eq!(times(&doc, track, view.read_view()), [Tick(120)]);
    assert_eq!(
        doc.resolve_clip(id, view.read_view())
            .unwrap()
            .range()
            .unwrap(),
        range(60, 150)
    );
    view.handle_input_uncontrolled(&mut doc, &mut history, up((120., 40.)))
        .unwrap();
    let bytes = encode_doc(&doc).unwrap();
    assert_eq!(inspect_header(&bytes).unwrap().version, 2);
    let restored = decode_doc(&bytes).unwrap();
    assert_eq!(times(&restored, track, ReadView::Committed), [Tick(120)]);
    assert_eq!(restored.clip(id).unwrap().range().unwrap(), range(60, 150));
    history.undo(&mut doc).unwrap().unwrap();
    assert_eq!(times(&doc, track, ReadView::Committed), [Tick(80)]);
    history.redo(&mut doc).unwrap().unwrap();
    assert_eq!(times(&doc, track, ReadView::Committed), [Tick(120)]);
}

#[cfg(feature = "binary")]
#[test]
fn v2_round_trip_preserves_sampled_and_projected_transition_phase() {
    use crate::binary::{decode_doc, encode_doc};
    use crate::eval::sample_clips;
    use crate::model::ClipPlacementPolicy;
    use crate::transaction::{EditDelta, EditOp, apply_delta};
    use crate::view::{TimelineViewSnapshot, update_view_snapshot};
    use crate::{ClipFades, FadeCurve, FadeEnvelope, TransitionEnvelope};
    let mut doc = setup(903);
    let lane = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let a = clip(&mut doc, lane, 0, 100);
    let b = clip(&mut doc, lane, 50, 150);
    let transition = doc.crossfade(lane, a, b).unwrap().id;
    let phase = FadeEnvelope {
        start: Tick(-7),
        duration: Tick(70),
        curve: FadeCurve::SmoothStep,
    };
    let fades = ClipFades {
        incoming: Some(phase),
        outgoing: None,
    };
    let envelope = TransitionEnvelope {
        rising_clip: a,
        phase,
    };
    let delta = EditDelta::new(
        &doc,
        vec![
            EditOp::SetClipFades { clip: b, fades },
            EditOp::SetTransitionEnvelope {
                transition,
                envelope,
            },
        ],
    );
    assert!(apply_delta(&mut doc, &delta).unwrap().is_changed());
    let mut samples = Vec::with_capacity(2);
    sample_clips(&doc, lane, real(75), &mut samples).unwrap();
    assert_eq!(samples.len(), 2);
    let bytes = encode_doc(&doc).unwrap();
    let mut restored = decode_doc(&bytes).unwrap();
    assert_eq!(encode_doc(&restored).unwrap(), bytes);
    assert_eq!(restored.clip(b).unwrap().fades, fades);
    let mut after = Vec::with_capacity(2);
    sample_clips(&restored, lane, real(75), &mut after).unwrap();
    assert_eq!(samples, after);
    let mut snapshot = TimelineViewSnapshot::default();
    update_view_snapshot(&mut restored, &session(1), &mut snapshot).unwrap();
    assert_eq!(snapshot.clips.len(), 2);
    assert_eq!(
        (snapshot.clips[0].clip_id, snapshot.clips[1].clip_id),
        (a, b)
    );
    assert_eq!(snapshot.crossfades.len(), 1);
    assert_eq!(snapshot.crossfades[0].transition_id, transition);
    assert_eq!(snapshot.crossfades[0].envelope, envelope);
}
