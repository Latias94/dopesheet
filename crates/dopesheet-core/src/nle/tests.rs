use alloc::vec::Vec;

use proptest::prelude::*;

use crate::curve::{Interpolation, KeyTangent};
use crate::eval::sample_clips;
use crate::id::{DocId, PayloadId, ScalarCurveRef};
use crate::model::{
    Clip, ClipLoopMode, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack, Marker,
    MarkerTrack, TrackFlags, TrackKind, TrackProperties,
};
use crate::time::{FLICKS_PER_SECOND, FrameRate, TickRange, TickReal};
use crate::transaction::HistoryStack;

use super::*;

mod envelopes;

fn range(start: i64, end: i64) -> TickRange {
    TickRange::try_new(Tick(start), Tick(end - start)).unwrap()
}

fn media(start: i64, end: i64) -> Clip {
    Clip::new(
        range(start, end),
        Tick::ZERO,
        FrameRate::default(),
        PayloadId(42),
    )
    .unwrap()
}

fn track(doc: &mut TimelineDoc, policy: ClipPlacementPolicy) -> TrackId {
    doc.add_track(None, TrackKind::Clip(ClipTrack::new(policy)))
        .unwrap()
}

fn add(doc: &mut TimelineDoc, track: TrackId, start: i64, end: i64) -> ClipId {
    doc.add_clip(track, media(start, end)).unwrap()
}

fn put_marker(doc: &mut TimelineDoc, track: TrackId, start: i64) -> crate::MarkerId {
    doc.add_marker(
        track,
        Marker::new(range(start, start), PayloadId(0), "cue".into()),
    )
    .unwrap()
}

#[test]
fn ripple_uses_the_connected_range_before_a_three_clip_barrier() {
    let mut doc = TimelineDoc::new(DocId(0));
    let target = track(&mut doc, ClipPlacementPolicy::AllowCrossfadeOverlap);
    let driver = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let moving = add(&mut doc, target, 0, 4);
    add(&mut doc, target, 8, 16);
    add(&mut doc, target, 12, 20);
    let peer = add(&mut doc, driver, 25, 29);
    doc.add_link_group(&[moving, peer]).unwrap();
    let options = RippleOptions::default();
    let feasibility = ripple_feasibility(&doc, &[driver], Tick(25), options).unwrap();
    assert_eq!(feasibility.contiguous_delta_range, (0, 8));
    assert_eq!(
        feasibility.max_blocker,
        Some(ConstraintBlocker::OverlapExceeded(target))
    );
    assert!(
        matches!(plan_ripple(&doc, &[driver], Tick(25), 10, options), Err(PlanError::Blocked(ConstraintBlocker::OverlapExceeded(id))) if id == target)
    );
    let jump = plan_ripple(&doc, &[driver], Tick(25), 16, options)
        .unwrap()
        .into_inner()
        .unwrap();
    apply_plan(&mut doc, &jump).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(moving).unwrap().range().unwrap(), range(16, 20));
    assert_eq!(doc.clip(peer).unwrap().range().unwrap(), range(41, 45));
}

#[test]
fn linked_audio_gap_clamps_video_ripple_and_locks_apply_to_the_whole_move() {
    let mut doc = TimelineDoc::new(DocId(1));
    let video = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let audio = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let s = FLICKS_PER_SECOND;
    add(&mut doc, video, 0, s);
    add(&mut doc, audio, 0, 3 * s);
    let v = add(&mut doc, video, 4 * s, 6 * s);
    let a = add(&mut doc, audio, 4 * s, 6 * s);
    doc.add_link_group(&[a, v]).unwrap();
    let options = RippleOptions::default();
    let pivot = Tick(4 * s);
    let feasible = ripple_feasibility(&doc, &[video], pivot, options).unwrap();
    assert_eq!(feasible.contiguous_delta_range.0, -s);
    assert_eq!(
        feasible.min_blocker,
        Some(ConstraintBlocker::OverlapExceeded(audio))
    );
    let requested = feasible.clamp_delta(-3 * s);
    let move_both = plan_ripple(&doc, &[video, audio, video], pivot, requested, options)
        .unwrap()
        .into_inner()
        .unwrap();
    apply_plan(&mut doc, &move_both)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(doc.clip(v).unwrap().start, Tick(3 * s));
    assert_eq!(doc.clip(a).unwrap().start, Tick(3 * s));
    doc.set_track_properties(
        audio,
        TrackProperties {
            flags: TrackFlags::LOCKED,
            ..TrackProperties::default()
        },
    )
    .unwrap();
    let blocked = ripple_feasibility(&doc, &[video], Tick(3 * s), options).unwrap();
    assert_eq!(blocked.contiguous_delta_range, (0, 0));
    assert_eq!(
        blocked.max_blocker,
        Some(ConstraintBlocker::LockedTrack(audio))
    );
}

fn quadratic(doc: &mut TimelineDoc) -> TrackId {
    let mut curve = CurveTrack::default();
    curve
        .insert_key(CurveKey::new(
            Tick::ZERO,
            0.0,
            KeyTangent {
                interpolation: Interpolation::CubicBezier,
                out_dt: 8.0,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    curve
        .insert_key(CurveKey::new(
            Tick(24),
            576.0,
            KeyTangent {
                in_dt: -8.0,
                in_dv: -384.0,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
    doc.add_track(None, TrackKind::Curve(curve)).unwrap()
}

#[test]
fn split_and_head_trim_preserve_fractional_source_samples_for_curve_and_linear_warps() {
    let mut doc = TimelineDoc::new(DocId(2));
    let warp = quadratic(&mut doc);
    let timeline = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let mut history = HistoryStack::default();
    for time_warp in [
        ClipTimeWarp::Curve(ScalarCurveRef(warp)),
        ClipTimeWarp::Linear(2.0),
        ClipTimeWarp::Linear(-2.0),
    ] {
        let mut original = media(30, 50);
        original.available_range = Some(range(-70, 580));
        original.warp_phase_offset = Tick(3);
        original.time_warp = time_warp;
        let id = doc.add_clip(timeline, original).unwrap();
        let points: Vec<_> = (0..=96)
            .map(|i| TickReal::try_from_f64(f64::from(i) / 8.0).unwrap())
            .collect();
        let samples: Vec<_> = points
            .iter()
            .map(|&u| {
                doc.clip_source_tick_at(id, TickReal::from(Tick(8)).checked_add(u).unwrap())
                    .unwrap()
            })
            .collect();
        history.reset_to_document(&doc);
        let trim = plan_trim(&doc, id, TrimEdge::Head, 8)
            .unwrap()
            .into_inner()
            .unwrap();
        history
            .record(
                apply_plan(&mut doc, &trim).unwrap().into_inner().unwrap(),
                "Trim",
            )
            .unwrap();
        for (&u, &original_sample) in points.iter().zip(&samples) {
            assert_eq!(doc.clip_source_tick_at(id, u).unwrap(), original_sample);
        }
        history.undo(&mut doc).unwrap().unwrap();
        let split = plan_split(&doc, id, Tick(38))
            .unwrap()
            .into_inner()
            .unwrap();
        let right = split.splits[0].right;
        history
            .record(
                apply_plan(&mut doc, &split).unwrap().into_inner().unwrap(),
                "Split",
            )
            .unwrap();
        assert_eq!(doc.clip(right).unwrap().warp_phase_offset, Tick(11));
        for (&u, &original_sample) in points.iter().zip(&samples) {
            assert_eq!(doc.clip_source_tick_at(right, u).unwrap(), original_sample);
        }
        history.undo(&mut doc).unwrap().unwrap();
        doc.remove_clip(timeline, id).unwrap();
    }
}

#[test]
fn slip_and_trim_use_interior_warp_extrema_and_reverse_media_handles() {
    let mut doc = TimelineDoc::new(DocId(3));
    let mut wave = CurveTrack::default();
    wave.insert_key(CurveKey::new(
        Tick::ZERO,
        0.0,
        KeyTangent {
            out_dt: 4.0,
            out_dv: 16.0,
            ..KeyTangent::default()
        },
    ))
    .unwrap();
    wave.insert_key(CurveKey::new(
        Tick(12),
        0.0,
        KeyTangent {
            in_dt: -4.0,
            in_dv: 16.0,
            ..KeyTangent::default()
        },
    ))
    .unwrap();
    let warp = doc.add_track(None, TrackKind::Curve(wave)).unwrap();
    let timeline = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let mut original = media(5, 17);
    original.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
    original.available_range = Some(range(-4, 15));
    let id = doc.add_clip(timeline, original).unwrap();
    let slip = slip_feasibility(&doc, id).unwrap();
    assert_eq!(slip.contiguous_delta_range, (-4, 3));
    assert_eq!(
        slip.max_blocker,
        Some(ConstraintBlocker::MediaHandleExhausted(id))
    );
    assert!(plan_slip(&doc, id, 4).is_err());
    let mut negative = media(22, 28);
    negative.time_warp = ClipTimeWarp::Linear(-2.0);
    negative.source_in = Tick(16);
    negative.available_range = Some(range(2, 20));
    let reverse = doc.add_clip(timeline, negative).unwrap();
    assert_eq!(
        slip_feasibility(&doc, reverse)
            .unwrap()
            .contiguous_delta_range,
        (-2, 4)
    );
    let trim = trim_feasibility(&doc, reverse, TrimEdge::Tail).unwrap();
    assert_eq!(trim.contiguous_delta_range, (-5, 1));
    assert_eq!(
        trim.max_blocker,
        Some(ConstraintBlocker::MediaHandleExhausted(reverse))
    );
    let moved = plan_slip(&doc, reverse, -2).unwrap().into_inner().unwrap();
    apply_plan(&mut doc, &moved).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(reverse).unwrap().range().unwrap(), range(22, 28));
    assert_eq!(doc.clip(reverse).unwrap().source_in, Tick(14));
}

#[test]
fn repeating_warps_trim_past_three_laps_and_keep_phase_through_split() {
    for loop_mode in [ClipLoopMode::Loop, ClipLoopMode::PingPong] {
        let mut doc = TimelineDoc::new(DocId(3));
        let timeline = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
        let mut curve = CurveTrack::default();
        let linear = KeyTangent {
            interpolation: Interpolation::Linear,
            ..KeyTangent::default()
        };
        curve
            .insert_key(CurveKey::new(Tick(0), 0.0, linear))
            .unwrap();
        curve
            .insert_key(CurveKey::new(Tick(64), 64.0, linear))
            .unwrap();
        let warp = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        let mut clip = media(100, 106);
        clip.source_in = Tick(5);
        clip.available_range = Some(range(5, 15));
        clip.warp_phase_offset = Tick(2);
        clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
        clip.loop_mode = loop_mode;
        let id = doc.add_clip(timeline, clip).unwrap();
        let plan = plan_trim(&doc, id, TrimEdge::Tail, 34)
            .unwrap()
            .into_inner()
            .unwrap();
        apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
        assert_eq!(doc.clip(id).unwrap().range().unwrap(), range(100, 140));

        let mut samples = Vec::with_capacity(2);
        let times = [137.5, 138.0, 138.5].map(|time| TickReal::try_from_f64(time).unwrap());
        let before = times.map(|time| {
            sample_clips(&doc, timeline, time, &mut samples).unwrap();
            samples[0]
        });
        let ping = loop_mode == ClipLoopMode::PingPong;
        assert_eq!(before[0].cycle_index, 3);
        assert_eq!(before[0].reversed_cycle, ping);
        assert_eq!(
            before[0].source_time,
            TickReal::try_from_f64(if ping { 5.5 } else { 14.5 }).unwrap()
        );
        assert_eq!(before[1].cycle_index, 4);
        assert_eq!(before[1].source_time, Tick(5).into());
        assert!(!before[1].reversed_cycle);

        let plan = plan_split(&doc, id, Tick(138))
            .unwrap()
            .into_inner()
            .unwrap();
        let right_id = plan.splits[0].right;
        apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
        let right = doc.clip(right_id).unwrap();
        assert_eq!(right.source_in, Tick(5));
        assert_eq!(right.warp_phase_offset, Tick(40));
        assert_eq!(right.loop_mode, loop_mode);
        for (time, expected) in times.into_iter().zip(before) {
            sample_clips(&doc, timeline, time, &mut samples).unwrap();
            let sample = samples[0];
            assert_eq!(sample.source_time, expected.source_time);
            assert_eq!(sample.cycle_index, expected.cycle_index);
            assert_eq!(sample.reversed_cycle, expected.reversed_cycle);
        }
    }
}

#[test]
fn loop_left_never_waives_clamp_right_transition_handles() {
    let mut doc = TimelineDoc::new(DocId(4));
    let timeline = track(&mut doc, ClipPlacementPolicy::AllowCrossfadeOverlap);
    let mut a = media(0, 12);
    a.loop_mode = ClipLoopMode::Loop;
    a.available_range = Some(range(0, 3));
    let left = doc.add_clip(timeline, a).unwrap();
    let mut b = media(10, 24);
    b.source_in = Tick(2);
    b.available_range = Some(range(1, 24));
    assert!(matches!(
        doc.add_clip(timeline, b.clone()),
        Err(crate::CoreError::EditRejected(_))
    ));
    b.available_range = Some(range(0, 24));
    let right = doc.add_clip(timeline, b).unwrap();
    assert!(doc.crossfade(timeline, left, right).is_some());

    let blocker = ConstraintBlocker::MediaHandleExhausted(right);
    assert_eq!(
        roll_feasibility(&doc, left, right).unwrap().min_blocker,
        Some(blocker)
    );
    assert!(
        matches!(plan_roll(&doc, left, right, -1), Err(PlanError::Blocked(reason)) if reason == blocker)
    );
    assert!(
        matches!(plan_trim(&doc, left, TrimEdge::Tail, 1), Err(PlanError::Blocked(reason)) if reason == blocker)
    );
    let plan = plan_roll(&doc, left, right, 8)
        .unwrap()
        .into_inner()
        .unwrap();
    apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(left).unwrap().duration, Tick(20));
}

#[test]
fn roll_checks_both_media_handle_windows_and_the_neighbor_transition() {
    let mut doc = TimelineDoc::new(DocId(4));
    let timeline = track(&mut doc, ClipPlacementPolicy::AllowCrossfadeOverlap);
    let mut a = media(0, 10);
    a.available_range = Some(range(0, 15));
    let left = doc.add_clip(timeline, a).unwrap();
    let mut b = media(8, 20);
    b.source_in = Tick(10);
    b.available_range = Some(range(5, 30));
    let right = doc.add_clip(timeline, b).unwrap();
    let feasible = roll_feasibility(&doc, left, right).unwrap();
    assert_eq!(feasible.contiguous_delta_range, (-3, 3));
    assert_eq!(
        feasible.min_blocker,
        Some(ConstraintBlocker::MediaHandleExhausted(right))
    );
    assert_eq!(
        feasible.max_blocker,
        Some(ConstraintBlocker::MediaHandleExhausted(left))
    );
    let neighbor = add(&mut doc, timeline, 12, 15);
    let feasible = roll_feasibility(&doc, left, right).unwrap();
    assert_eq!(feasible.contiguous_delta_range, (-3, 2));
    assert_eq!(
        feasible.max_blocker,
        Some(ConstraintBlocker::OverlapExceeded(timeline))
    );
    let plan = plan_roll(&doc, left, right, 2)
        .unwrap()
        .into_inner()
        .unwrap();
    apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(left).unwrap().range().unwrap(), range(0, 12));
    assert_eq!(doc.clip(right).unwrap().range().unwrap(), range(10, 20));
    assert_eq!(doc.clip(right).unwrap().warp_phase_offset, Tick(2));
    assert!(doc.crossfade(timeline, right, neighbor).is_some());
}

#[test]
fn slide_checks_both_neighbors_and_keeps_outer_endpoints() {
    let mut doc = TimelineDoc::new(DocId(5));
    let timeline = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let mut a = media(0, 10);
    a.available_range = Some(range(0, 12));
    let left = doc.add_clip(timeline, a).unwrap();
    let mid = add(&mut doc, timeline, 10, 20);
    let mut c = media(20, 35);
    c.source_in = Tick(10);
    c.available_range = Some(range(7, 25));
    let right = doc.add_clip(timeline, c).unwrap();
    assert_eq!(
        slide_feasibility(&doc, mid).unwrap().contiguous_delta_range,
        (-3, 2)
    );
    let plan = plan_slide(&doc, mid, -3).unwrap().into_inner().unwrap();
    apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(left).unwrap().range().unwrap(), range(0, 7));
    assert_eq!(doc.clip(mid).unwrap().range().unwrap(), range(7, 17));
    assert_eq!(doc.clip(right).unwrap().range().unwrap(), range(17, 35));
    assert_eq!(doc.clip(right).unwrap().warp_phase_offset, Tick(-3));
}

#[test]
fn auto_split_divides_linked_sides_and_undo_redo_reuses_exact_handles() {
    let mut doc = TimelineDoc::new(DocId(6));
    let video = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let audio = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let aux = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let v = add(&mut doc, video, 2, 18);
    let a = add(&mut doc, audio, 3, 16);
    let earlier = add(&mut doc, aux, 0, 6);
    let later = add(&mut doc, aux, 9, 13);
    let unused = add(&mut doc, aux, 14, 16);
    doc.remove_clip(aux, unused).unwrap();
    let old = doc.add_link_group(&[v, a, earlier, later]).unwrap();
    let ghost = RippleOptions {
        spanning: SpanningClipPolicy::AutoSplit,
        ..RippleOptions::default()
    };
    let live = RippleOptions {
        preview: RipplePreviewMode::LiveReflow,
        ..ghost
    };
    let before = clip_image(&doc);
    let plan = plan_ripple(&doc, &[video], Tick(8), 4, ghost)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(
        plan.splits,
        plan_ripple(&doc, &[video], Tick(8), 4, live)
            .unwrap()
            .into_inner()
            .unwrap()
            .splits
    );
    assert_eq!(plan.splits.len(), 2);
    let rights: Vec<_> = plan.splits.iter().map(|split| split.right).collect();
    assert_eq!(rights[0].index(), unused.index());
    let group = plan.splits[0].right_link_group.unwrap();
    assert_ne!(group, old);
    let mut stack = HistoryStack::new(3);
    stack
        .record(
            apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap(),
            "AutoSplit",
        )
        .unwrap();
    assert_eq!(doc.link_group(old).unwrap().clips(), &[v, a, earlier]);
    let mut right_members = rights.clone();
    right_members.push(later);
    right_members.sort_unstable();
    assert_eq!(doc.link_group(group).unwrap().clips(), right_members);
    assert_eq!(doc.clip(later).unwrap().start, Tick(13));
    for right in rights {
        assert_eq!(doc.clip(right).unwrap().start, Tick(12));
    }
    let after = clip_image(&doc);
    stack.undo(&mut doc).unwrap().unwrap();
    assert_eq!(clip_image(&doc), before);
    stack.redo(&mut doc).unwrap().unwrap();
    assert_eq!(clip_image(&doc), after);
    assert!(matches!(
        apply_plan(&mut doc, &plan),
        Err(CoreError::HistoryHeadMismatch { .. })
    ));
}

#[test]
fn spanning_marker_policies_and_fixed_interval_edits() {
    let mut doc = TimelineDoc::new(DocId(7));
    let timeline = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let spanning = add(&mut doc, timeline, 0, 14);
    let selected = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let unselected = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let selected_marker = put_marker(&mut doc, selected, 10);
    let unselected_marker = put_marker(&mut doc, unselected, 12);
    let pivot = Tick(6);
    assert_eq!(
        ripple_feasibility(&doc, &[timeline], pivot, RippleOptions::default())
            .unwrap()
            .max_blocker,
        Some(ConstraintBlocker::SpanningClipBlocked(spanning))
    );
    let options = RippleOptions {
        spanning: SpanningClipPolicy::ShiftDownstreamOnly,
        markers: MarkerRipplePolicy::RippleWithTrack,
        ..RippleOptions::default()
    };
    let plan = plan_ripple(&doc, &[timeline, selected], pivot, 2, options)
        .unwrap()
        .into_inner()
        .unwrap();
    apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(spanning).unwrap().range().unwrap(), range(0, 14));
    assert_eq!(doc.marker(selected_marker).unwrap().range.start(), Tick(12));
    assert_eq!(
        doc.marker(unselected_marker).unwrap().range.start(),
        Tick(12)
    );
    let overwrite = plan_overwrite(&doc, timeline, &media(4, 8))
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(overwrite.splits.len(), 1);
    let right = overwrite.splits[0].right;
    apply_plan(&mut doc, &overwrite)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(doc.clip(right).unwrap().warp_phase_offset, Tick(8));
    let insert = plan_insert(&doc, timeline, &media(10, 13))
        .unwrap()
        .into_inner()
        .unwrap();
    let new_right = insert.splits[0].right;
    apply_plan(&mut doc, &insert).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(new_right).unwrap().range().unwrap(), range(13, 17));
    assert_eq!(doc.clip(new_right).unwrap().warp_phase_offset, Tick(10));
    let removed_marker = put_marker(&mut doc, selected, 11);
    let delete = plan_ripple_delete(
        &doc,
        &[timeline],
        range(10, 12),
        MarkerRipplePolicy::RippleAll,
    )
    .unwrap()
    .into_inner()
    .unwrap();
    apply_plan(&mut doc, &delete).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(new_right).unwrap().range().unwrap(), range(11, 15));
    assert!(doc.marker(removed_marker).is_none());
    assert_eq!(doc.marker(selected_marker).unwrap().range.start(), Tick(10));
    assert_eq!(
        doc.marker(unselected_marker).unwrap().range.start(),
        Tick(10)
    );
}

#[test]
fn split_preserves_crossfade_direction_and_weights_through_undo_redo() {
    use crate::model::TransitionCurve;

    for (curve, expected) in [
        (TransitionCurve::Linear, 0.25),
        (TransitionCurve::SmoothStep, 0.15625),
    ] {
        let mut doc = TimelineDoc::new(DocId(88));
        let track = doc
            .add_track(
                None,
                TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
            )
            .unwrap();
        let a = doc.add_clip(track, media(0, 100)).unwrap();
        let b = doc.add_clip(track, media(80, 180)).unwrap();
        let edge = doc.crossfade(track, a, b).unwrap().id;
        doc.set_transition_curve(edge, curve).unwrap();

        let check = |doc: &TimelineDoc| {
            let mut hits = Vec::with_capacity(2);
            crate::eval::sample_clips(doc, track, Tick(85).into(), &mut hits).unwrap();
            assert_eq!(hits.len(), 2);
            assert!((hits[1].blend_weight - expected).abs() < 1e-12);
        };
        check(&doc);
        assert!(plan_split(&doc, a, Tick(80)).is_ok());
        check(&doc);
        let mut history = HistoryStack::new(16);
        let plan = plan_split(&doc, a, Tick(40)).unwrap().into_inner().unwrap();
        assert_eq!(plan.splits.len(), 1);
        let right_half = plan.splits[0].right;
        let applied = apply_delta(&mut doc, &plan.delta)
            .unwrap()
            .into_inner()
            .unwrap();
        history.record(applied, "split").unwrap();

        let migrated = doc.crossfade(track, right_half, b).unwrap();
        assert_eq!(migrated.curve(), curve);
        check(&doc);
        history.undo(&mut doc).unwrap();
        assert_eq!(doc.crossfade(track, a, b).unwrap().curve(), curve);
        check(&doc);
        history.redo(&mut doc).unwrap();
        assert_eq!(doc.crossfade(track, right_half, b).unwrap().curve(), curve);
        check(&doc);
    }
}

#[test]
fn strict_split_blocks_interior_crossfades_including_linked_peers() {
    let strict = NleEditOptions::strict_reject();
    let mut doc = TimelineDoc::new(DocId(89));
    let track = track(&mut doc, ClipPlacementPolicy::AllowCrossfadeOverlap);
    let a = add(&mut doc, track, 0, 100);
    let b = add(&mut doc, track, 80, 180);
    for id in [a, b] {
        assert!(
            matches!(plan_split_with_options(&doc, id, Tick(90), strict), Err(PlanError::Blocked(ConstraintBlocker::SplitInsideTransition(blocked))) if blocked == id)
        );
        assert!(
            matches!(check_split_with_options(&doc, id, Tick(90), strict), Err(PlanError::Blocked(ConstraintBlocker::SplitInsideTransition(blocked))) if blocked == id)
        );
    }
    assert!(plan_split_with_options(&doc, a, Tick(80), strict).is_ok());
    assert!(plan_split(&doc, b, Tick(100)).is_ok());
    let audio = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let linked = add(&mut doc, audio, 0, 180);
    doc.add_link_group(&[linked, a]).unwrap();
    let head = doc.history_head();
    assert!(
        matches!(plan_split_with_options(&doc, linked, Tick(90), strict), Err(PlanError::Blocked(ConstraintBlocker::SplitInsideTransition(blocked))) if blocked == a)
    );
    assert_eq!(doc.history_head(), head);
}

#[cfg(feature = "serde")]
fn clip_image(doc: &TimelineDoc) -> Vec<u8> {
    use crate::model::dto::TrackKindDto;

    let mut dto = crate::model::dto::TimelineDocDto::from(doc);
    // Publication identities and slot high-water marks intentionally move forward
    // monotonically through Undo/Redo to prevent cross-branch ABA handle reuse.
    dto.history_head = crate::HistoryHeadId(0);
    dto.publish_rev = 0;
    dto.preview_seq = 0;
    dto.tracks.vacant.clear();
    dto.tracks.high_water.clear();
    dto.clips.vacant.clear();
    dto.clips.high_water.clear();
    dto.transitions.vacant.clear();
    dto.transitions.high_water.clear();
    dto.markers.vacant.clear();
    dto.markers.high_water.clear();
    dto.link_groups.vacant.clear();
    dto.link_groups.high_water.clear();
    dto.channel_groups.vacant.clear();
    dto.channel_groups.high_water.clear();
    for (_, entry) in &mut dto.tracks.live {
        entry.revision = 0;
        match &mut entry.kind {
            TrackKindDto::Curve(track) => {
                track.vacant_keys.clear();
                track.key_high_water.clear();
            }
            TrackKindDto::Quat(track) => {
                track.vacant_keys.clear();
                track.key_high_water.clear();
            }
            TrackKindDto::Discrete(track) => {
                track.vacant_keys.clear();
                track.key_high_water.clear();
            }
            _ => {}
        }
    }
    serde_json::to_vec(&dto).unwrap()
}

#[cfg(not(feature = "serde"))]
fn clip_image(doc: &TimelineDoc) -> Vec<(ClipId, TickRange, Tick, Option<LinkGroupId>)> {
    doc.tracks()
        .filter_map(|(_, entry)| {
            if let TrackKind::Clip(track) = entry.kind() {
                Some(track)
            } else {
                None
            }
        })
        .flat_map(|track| {
            track.clips().iter().map(|&id| {
                let clip = doc.clip(id).unwrap();
                (
                    id,
                    clip.range().unwrap(),
                    clip.warp_phase_offset,
                    clip.link_group,
                )
            })
        })
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 96, ..ProptestConfig::default() })]

    #[test]
    fn drag_feasibility_matches_exhaustive_half_open_overlap_search(
        origin in 0_i64..12, duration in 1_i64..6,
        fixed in prop::collection::vec((0_i64..20, 1_i64..9), 1..5),
    ) {
        let mut doc = TimelineDoc::new(DocId(8));
        let target = track(&mut doc, ClipPlacementPolicy::AllowCrossfadeOverlap);
        let driver = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
        let moving = add(&mut doc, target, origin, origin + duration);
        for &(start, len) in &fixed {
            prop_assume!(doc.add_clip(target, media(start, start + len)).is_ok());
        }
        let peer = add(&mut doc, driver, 100, 106);
        doc.add_link_group(&[moving, peer]).unwrap();
        let options = RippleOptions::default();
        let pivot = Tick(100);
        let actual = ripple_feasibility(&doc, &[driver], pivot, options).unwrap().contiguous_delta_range;
        let legal = |d: i64| {
            let start = origin + d;
            start >= 0 && (start..start + duration).all(|tick| {
                fixed.iter().filter(|&&(s, len)| (s..s + len).contains(&tick)).count() < 2
            })
        };
        let expected_min = (0..=16).map(|d| -d).take_while(|&d| legal(d)).last().unwrap();
        let expected_max = (0..=28).take_while(|&d| legal(d)).last().unwrap();
        prop_assert_eq!((actual.0.max(-16), actual.1.min(28)), (expected_min, expected_max));
        for d in -16..=28 {
            prop_assert_eq!(plan_ripple(&doc, &[driver], pivot, d, options).is_ok(), legal(d), "delta {}", d);
        }
    }
}

#[cfg(feature = "serde")]
mod archive_properties;

#[test]
fn zero_edits_and_empty_scopes_leave_the_redo_branch_and_peer_lease_intact() {
    use crate::model::preview::KeyCollisionPolicy;
    let mut doc = TimelineDoc::new(DocId(200));
    let curve = quadratic(&mut doc);
    let t = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let a = add(&mut doc, t, 0, 10);
    let b = add(&mut doc, t, 10, 20);
    let c = add(&mut doc, t, 30, 40);
    let split = plan_slice(&doc, b, Tick(15)).unwrap().into_inner().unwrap();
    let mut peer = doc.clone();
    assert!(matches!(
        apply_plan(&mut peer, &split),
        Err(CoreError::InstanceMismatch { .. })
    ));
    let mut history = HistoryStack::default();
    history
        .record(
            apply_plan(&mut doc, &split).unwrap().into_inner().unwrap(),
            "split",
        )
        .unwrap();
    history.undo(&mut doc).unwrap().unwrap();
    let lease = doc
        .begin_lease(crate::SessionId(8), &[curve], KeyCollisionPolicy::Reject)
        .unwrap();
    let stamp = (doc.stamp(), doc.publish_rev(), doc.preview_seq());
    let warm = allocation_counter::measure(|| {
        for outcome in [
            plan_trim(&doc, a, TrimEdge::Tail, 0),
            plan_trim(&doc, a, TrimEdge::Head, 0),
            plan_slip(&doc, a, 0),
            plan_slide(&doc, a, 0),
            plan_roll(&doc, a, b, 0),
            plan_ripple(&doc, &[t], Tick(5), 0, RippleOptions::default()),
        ] {
            assert!(outcome.unwrap().is_no_change());
        }
    });
    assert_eq!(warm.bytes_total, 0);
    for outcome in [
        plan_move(&doc, &[a, b], 0),
        plan_move(&doc, &[], 2),
        plan_ripple(&doc, &[t], Tick(50), 3, RippleOptions::default()),
        plan_ripple_delete(&doc, &[t], range(44, 48), MarkerRipplePolicy::Fixed),
    ] {
        assert!(outcome.unwrap().is_no_change());
    }
    assert_eq!(
        plan_slide(&doc, a, 1).unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::SlideMissingNeighbors)
    );
    assert!(slide_feasibility(&doc, a).is_err());
    assert_eq!(
        plan_roll(&doc, a, c, 0).unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::RollNotAdjacent)
    );
    assert_eq!(
        plan_roll(&doc, b, c, 0).unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::RollNoSharedEditPoint)
    );
    let stale = split.splits[0].right;
    for result in [
        plan_trim(&doc, stale, TrimEdge::Tail, 0),
        plan_slip(&doc, stale, 0),
        plan_slide(&doc, stale, 0),
        plan_roll(&doc, b, stale, 0),
        plan_move(&doc, &[a, stale], 0),
    ] {
        assert!(matches!(
            result,
            Err(PlanError::Core(CoreError::InvalidHandle(_)))
        ));
    }
    assert!(plan_ripple(&doc, &[curve], Tick(5), 0, RippleOptions::default()).is_err());
    assert_eq!(stamp, (doc.stamp(), doc.publish_rev(), doc.preview_seq()));
    doc.validate_lease(lease).unwrap();
    assert_eq!(history.redo_label(), Some("split"));
    history.redo(&mut doc).unwrap().unwrap();
    assert_eq!(doc.clip_owner(stale), Some(t));
}

#[test]
fn zero_edits_check_ancestors_and_linked_move_locks() {
    let mut doc = TimelineDoc::new(DocId(201));
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let t = doc
        .add_track(Some(group), TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let a = add(&mut doc, t, 0, 10);
    let b = add(&mut doc, t, 10, 20);
    let u = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let peer = add(&mut doc, u, 0, 10);
    doc.add_link_group(&[a, peer]).unwrap();
    doc.set_track_properties(
        group,
        TrackProperties {
            flags: TrackFlags::LOCKED,
            ..Default::default()
        },
    )
    .unwrap();
    let blocked = ConstraintBlocker::LockedTrack(group);
    for result in [
        plan_trim(&doc, a, TrimEdge::Tail, 0),
        plan_slip(&doc, a, 0),
        plan_slide(&doc, a, 0),
        plan_roll(&doc, a, b, 0),
        plan_move(&doc, &[peer], 0),
        plan_move(&doc, &[peer], 1),
        plan_ripple(&doc, &[t], Tick(99), 0, RippleOptions::default()),
        plan_ripple(&doc, &[u], Tick(0), 0, RippleOptions::default()),
        plan_ripple(&doc, &[u], Tick(0), 1, RippleOptions::default()),
        plan_ripple_delete(&doc, &[t], range(40, 50), MarkerRipplePolicy::Fixed),
    ] {
        assert_eq!(result.unwrap_err(), PlanError::Blocked(blocked));
    }
    assert_eq!(
        move_feasibility(&doc, &[peer]).unwrap().max_blocker,
        Some(blocked)
    );
}

#[test]
fn large_rigid_selection_bounds_event_storage() {
    use crate::transaction::{EditDelta, EditOp, apply_delta};
    let mut doc = TimelineDoc::new(DocId(202));
    let t = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let ops = (0..8192)
        .map(|i| EditOp::AddClip {
            track: t,
            clip: media(4 * i, 4 * i + 2),
        })
        .collect();
    let seed = EditDelta::new(&doc, ops);
    apply_delta(&mut doc, &seed).unwrap().into_inner().unwrap();
    let moving: Vec<_> = doc
        .clip_track(t)
        .unwrap()
        .clips()
        .iter()
        .step_by(2)
        .copied()
        .collect();
    let cost = allocation_counter::measure(|| {
        let bounds = move_feasibility(&doc, &moving).unwrap();
        assert_eq!(bounds.contiguous_delta_range, (0, 2));
    });
    // A full edge product here would occupy 512 MiB before sorting.
    assert!(cost.bytes_max < 64 * 1024 * 1024);
    let plan = plan_move(&doc, &moving, 2).unwrap().into_inner().unwrap();
    assert_eq!(plan.delta.forward_ops.len(), moving.len());
    assert!(plan_move(&doc, &moving, 3).is_err());
}

#[test]
fn zero_ripple_checks_only_participating_implicit_marker_tracks() {
    let mut doc = TimelineDoc::new(DocId(212));
    let t = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let markers = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    put_marker(&mut doc, markers, 20);
    doc.set_track_properties(
        markers,
        TrackProperties {
            flags: TrackFlags::LOCKED,
            ..Default::default()
        },
    )
    .unwrap();
    let opts = RippleOptions {
        markers: MarkerRipplePolicy::RippleAll,
        ..Default::default()
    };
    for delta in [0, 1] {
        assert_eq!(
            plan_ripple(&doc, &[t], Tick(20), delta, opts).unwrap_err(),
            PlanError::Blocked(ConstraintBlocker::LockedTrack(markers))
        );
        assert!(
            plan_ripple(&doc, &[t], Tick(21), delta, opts)
                .unwrap()
                .is_no_change()
        );
    }
    assert_eq!(
        ripple_feasibility(&doc, &[t], Tick(20), opts)
            .unwrap()
            .min_blocker,
        Some(ConstraintBlocker::LockedTrack(markers))
    );
}

fn rigid_motion(doc: &TimelineDoc, t: TrackId, moving: &[ClipId]) -> geometry::TrackMotion {
    use geometry::{Motion, MotionKind, TrackMotion};
    let changed: alloc::collections::BTreeSet<_> = moving.iter().copied().collect();
    let clips = doc
        .clip_track(t)
        .unwrap()
        .clips()
        .iter()
        .map(|&id| {
            (
                id,
                Motion {
                    origin: id,
                    options: NleEditOptions::default(),
                    clip: doc.clip(id).unwrap().clone(),
                    kind: if changed.contains(&id) {
                        MotionKind::Shift
                    } else {
                        MotionKind::Fixed
                    },
                },
            )
        })
        .collect();
    TrackMotion {
        policy: ClipPlacementPolicy::AllowCrossfadeOverlap,
        clips,
        changed,
    }
}

#[test]
fn one_sensitive_handle_bounds_event_work_in_large_interleaved_moves() {
    use crate::transaction::{EditDelta, EditOp};
    let mut doc = TimelineDoc::new(DocId(219));
    let t = track(&mut doc, ClipPlacementPolicy::AllowCrossfadeOverlap);
    let mut distant = media(100_000, 100_002);
    distant.available_range = Some(range(0, 2));
    let ops = (0..8192)
        .map(|i| media(4 * i, 4 * i + 2))
        .chain([distant])
        .map(|clip| EditOp::AddClip { track: t, clip })
        .collect();
    let seed = EditDelta::new(&doc, ops);
    apply_delta(&mut doc, &seed).unwrap().into_inner().unwrap();
    let ids = doc.clip_track(t).unwrap().clips();
    for parity in [0, 1] {
        let moving: Vec<_> = ids.iter().skip(parity).step_by(2).copied().collect();
        let motion = rigid_motion(&doc, t, &moving);
        let prepared = geometry::PreparedTrack::new(&doc, t, &motion);
        let mut events = Vec::new();
        prepared.collect_events(&mut events);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].probe_width(), 2);
        let bounds = move_feasibility(&doc, &moving).unwrap();
        if parity == 1 {
            assert_eq!(bounds.contiguous_delta_range.1, 100_000 - 8191 * 4 - 2);
            assert_eq!(
                bounds.max_blocker,
                Some(ConstraintBlocker::MediaHandleExhausted(
                    *ids.last().unwrap()
                ))
            );
        } else {
            assert_eq!(bounds.contiguous_delta_range.0, 0);
        }
    }
}

proptest! {
    #[test]
    fn rigid_handle_intervals_match_exhaustive_geometry(layout in prop::collection::vec((1i64..6,0i64..4,any::<bool>(),any::<bool>()),2..9)) {
        let mut doc=TimelineDoc::new(DocId(220));
        let t=track(&mut doc,ClipPlacementPolicy::AllowCrossfadeOverlap);
        let mut moving=Vec::new();
        let mut start=3;
        for (len,gap,shift,sensitive) in layout {
            let mut c=media(start,start+len);
            if sensitive {c.available_range=Some(range(0,len));}
            let id=doc.add_clip(t,c).unwrap();
            if shift || moving.is_empty() {moving.push(id);}
            start+=len+gap;
        }
        let motion=rigid_motion(&doc,t,&moving);
        let bounds=move_feasibility(&doc,&moving).unwrap();
        for (dir,limit,blocker) in [(-1,bounds.contiguous_delta_range.0,bounds.min_blocker),(1,bounds.contiguous_delta_range.1,bounds.max_blocker)] {
            let first_bad=(1..=start+1).find_map(|i|motion.validate_span(&doc,t,i*dir,i*dir, |_,_,_| {}).err().map(|reason|(i*dir-dir,Some(reason))));
            let last_end=moving.iter().map(|&id|doc.clip(id).unwrap().range().unwrap().end().0).max().unwrap();
            let expected=first_bad.unwrap_or((i64::MAX-last_end,Some(ConstraintBlocker::TimelineFloor)));
            prop_assert_eq!((limit,blocker),expected);
        }
    }
}
