use crate::model::{TransitionCurve, dto::TimelineDocDto};

use super::*;

fn verify(doc: &TimelineDoc, timeline: TrackId) {
    // The archive reader checks every stored transition against the rebuilt set of overlaps,
    // plus strict ordering, stable slots, hierarchy, and both sides of each link group.
    let dto = TimelineDocDto::from(doc);
    assert!(TimelineDoc::try_from(dto).is_ok());
    let index = doc.clip_track(timeline).unwrap();
    let clips: Vec<_> = index
        .clips()
        .iter()
        .map(|&id| doc.clip(id).unwrap())
        .collect();
    for (i, clip) in clips.iter().enumerate() {
        assert!(clip.duration > Tick::ZERO);
        doc.validate_clip_source_bounds(clip).unwrap();
        let simultaneous = clips
            .iter()
            .filter(|other| other.range().unwrap().contains(clip.start))
            .count();
        assert!(
            simultaneous
                <= if index.policy() == ClipPlacementPolicy::StrictNonOverlapping {
                    1
                } else {
                    2
                }
        );
        for other in &clips[i + 1..] {
            if let Some(overlap) = clip.range().unwrap().intersection(other.range().unwrap()) {
                let margin = overlap.duration();
                let resolve = |clip: &Clip| match clip.time_warp {
                    ClipTimeWarp::Linear(_) => None,
                    ClipTimeWarp::Curve(curve) => Some(doc.curve_track(curve.track_id()).unwrap()),
                };
                clip.validate_source_window(
                    Tick::ZERO,
                    clip.duration.checked_add(margin).unwrap(),
                    resolve(clip),
                )
                .unwrap();
                other
                    .validate_source_window(Tick(-margin.0), other.duration, resolve(other))
                    .unwrap();
            }
        }
    }
}

#[test]
fn overwrite_and_undo_restore_the_transition_curve_and_slot_order() {
    let mut doc = TimelineDoc::new(DocId(13));
    let timeline = track(&mut doc, ClipPlacementPolicy::AllowCrossfadeOverlap);
    let a = add(&mut doc, timeline, 0, 16);
    let b = add(&mut doc, timeline, 10, 20);
    let edge = doc.crossfade(timeline, a, b).unwrap().id;
    doc.set_transition_curve(edge, TransitionCurve::SmoothStep)
        .unwrap();
    let before = clip_image(&doc);
    let edit = plan_overwrite(&doc, timeline, &media(4, 12))
        .unwrap()
        .into_inner()
        .unwrap();
    let mut stack = HistoryStack::default();
    stack
        .record(
            apply_plan(&mut doc, &edit).unwrap().into_inner().unwrap(),
            "Overwrite",
        )
        .unwrap();
    let after = clip_image(&doc);
    verify(&doc, timeline);
    assert!(doc.transition(edge).is_none());
    stack.undo(&mut doc).unwrap().unwrap();
    assert_eq!(clip_image(&doc), before);
    assert_eq!(
        doc.transition(edge).unwrap().curve(),
        TransitionCurve::SmoothStep
    );
    stack.redo(&mut doc).unwrap().unwrap();
    assert_eq!(clip_image(&doc), after);
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 80, ..ProptestConfig::default() })]

    #[test]
    fn mixed_structural_edits_roundtrip_the_canonical_archive(
        allow_fades in any::<bool>(),
        steps in prop::collection::vec((0_u8..11, any::<u8>(), -10_i64..=10), 4..45),
    ) {
        let mut doc = TimelineDoc::new(DocId(14));
        let curve = quadratic(&mut doc);
        let policy = if allow_fades { ClipPlacementPolicy::AllowCrossfadeOverlap } else { ClipPlacementPolicy::StrictNonOverlapping };
        let timeline = track(&mut doc, policy);
        let mut warped = media(3, 12);
        warped.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(curve));
        warped.available_range = Some(range(-4, 144));
        doc.add_clip(timeline, warped).unwrap();
        add(&mut doc, timeline, if allow_fades { 10 } else { 12 }, 20);
        let mut reverse = media(24, 34);
        reverse.time_warp = ClipTimeWarp::Linear(-2.0);
        reverse.available_range = Some(range(-28, 18));
        doc.add_clip(timeline, reverse).unwrap();
        add(&mut doc, timeline, 35, 43);
        let mut history = HistoryStack::new(12);
        verify(&doc, timeline);

        for (op, choice, d) in steps {
            if op >= 9 {
                let before = doc.history_head();
                let replay = if op == 9 { history.undo(&mut doc) } else { history.redo(&mut doc) };
                if let Some(receipt) = replay.unwrap() { prop_assert_eq!(receipt.new_head.0, before.0 + 1); }
                verify(&doc, timeline);
                continue;
            }
            let ids = doc.clip_track(timeline).unwrap().clips();
            let position = usize::from(choice).checked_rem(ids.len());
            let id = position.map(|pos| ids[pos]);
            let pivot = i64::from(choice % 43);
            let incoming = media(pivot, pivot + 1 + d.abs());
            let before = clip_image(&doc);
            let head = doc.history_head();
            let plan = match (op, id) {
                (0, Some(id)) => plan_trim(&doc, id, if choice % 2 == 0 { TrimEdge::Head } else { TrimEdge::Tail }, d),
                (1, _) => plan_ripple(&doc, &[timeline], Tick(pivot), d, RippleOptions { spanning: SpanningClipPolicy::AutoSplit, ..RippleOptions::default() }),
                (2, Some(id)) => {
                    let Some(&next) = ids.get(position.unwrap() + 1) else { continue };
                    plan_roll(&doc, id, next, d)
                }
                (3, Some(id)) => plan_slip(&doc, id, d),
                (4, Some(id)) => plan_slide(&doc, id, d),
                (5, Some(id)) => {
                    let clip = doc.clip(id).unwrap();
                    plan_split(&doc, id, Tick(clip.start.0 + clip.duration.0 / 2))
                }
                (7, _) => plan_insert(&doc, timeline, &incoming),
                (8, _) => plan_ripple_delete(&doc, &[timeline], incoming.range().unwrap(), MarkerRipplePolicy::Fixed),
                _ => plan_overwrite(&doc, timeline, &incoming),
            };
            prop_assert_eq!(doc.history_head(), head);
            let Ok(plan) = plan else { continue };
            let Some(plan) = plan.into_inner() else {
                prop_assert_eq!(clip_image(&doc), before);
                continue;
            };
            let applied = apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
            prop_assert_eq!(applied.receipt.new_head.0, head.0 + 1);
            history.record(applied, "Generated edit").unwrap();
            verify(&doc, timeline);
            let after = clip_image(&doc);
            history.undo(&mut doc).unwrap().unwrap();
            prop_assert_eq!(clip_image(&doc), before);
            history.redo(&mut doc).unwrap().unwrap();
            prop_assert_eq!(clip_image(&doc), after);
        }
    }
}
