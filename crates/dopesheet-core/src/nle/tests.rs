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
        (-2, 1)
    );
    let trim = trim_feasibility(&doc, reverse, TrimEdge::Tail).unwrap();
    assert_eq!(trim.contiguous_delta_range, (-5, 1));
    assert_eq!(
        trim.max_blocker,
        Some(ConstraintBlocker::MediaHandleExhausted(reverse))
    );
    let moved = plan_slip(&doc, reverse, 1).unwrap().into_inner().unwrap();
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
            plan_ripple(&doc, &[t], Tick(10), 0, RippleOptions::default()),
        ] {
            assert!(outcome.unwrap().is_no_change());
        }
        assert_eq!(
            plan_ripple(&doc, &[t], Tick(5), 0, RippleOptions::default()).unwrap_err(),
            PlanError::Blocked(ConstraintBlocker::SpanningClipBlocked(a))
        );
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
    // Single-sided Slide: `a` has right neighbor `b` (no left neighbor) and slides cleanly.
    assert!(slide_feasibility(&doc, a).is_ok());
    assert!(plan_slide(&doc, a, 1).is_ok());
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

#[test]
fn linked_trim_and_slip_follow_or_ignore_links_atomically() {
    let mut doc = TimelineDoc::new(DocId(301));
    let video = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let audio = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);

    let mut vc = media(10, 30);
    vc.source_in = Tick(10);
    vc.available_range = Some(range(0, 50));
    let v = doc.add_clip(video, vc).unwrap();

    let mut ac = media(10, 30);
    ac.source_in = Tick(5);
    ac.available_range = Some(range(0, 35));
    let a = doc.add_clip(audio, ac).unwrap();
    doc.add_link_group(&[v, a]).unwrap();

    // FollowLinks trim feasibility intersects both clips' handle limits:
    // video tail slack = 50 - 30 = 20, audio tail slack = 35 - 25 = 10 -> max = 10.
    let linked_trim = trim_feasibility(&doc, v, TrimEdge::Tail).unwrap();
    assert_eq!(linked_trim.contiguous_delta_range, (-19, 10));
    assert_eq!(
        linked_trim.max_blocker,
        Some(ConstraintBlocker::MediaHandleExhausted(a))
    );

    // IgnoreLinks lets video trim up to its own +20 slack without modifying audio.
    let solo_opts = NleEditOptions::default().ignore_links();
    let solo_trim = trim_feasibility_with_options(&doc, v, TrimEdge::Tail, solo_opts).unwrap();
    assert_eq!(solo_trim.contiguous_delta_range, (-19, 20));

    // Apply FollowLinks tail trim by +8: both video and audio extend to [10, 38).
    let plan = plan_trim(&doc, v, TrimEdge::Tail, 8)
        .unwrap()
        .into_inner()
        .unwrap();
    apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(v).unwrap().range().unwrap(), range(10, 38));
    assert_eq!(doc.clip(a).unwrap().range().unwrap(), range(10, 38));

    // FollowLinks slip intersects head/tail media handles:
    // video: src [10, 38] inside [0, 50] -> [-10, 12]
    // audio: src [5, 33] inside [0, 35] -> [-5, 2]
    let slip_f = slip_feasibility(&doc, v).unwrap();
    assert_eq!(slip_f.contiguous_delta_range, (-5, 2));
    assert_eq!(
        slip_f.min_blocker,
        Some(ConstraintBlocker::MediaHandleExhausted(a))
    );
    assert_eq!(
        slip_f.max_blocker,
        Some(ConstraintBlocker::MediaHandleExhausted(a))
    );
    let slip_plan = plan_slip(&doc, v, 2).unwrap().into_inner().unwrap();
    apply_plan(&mut doc, &slip_plan)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(doc.clip(v).unwrap().source_in, Tick(12));
    assert_eq!(doc.clip(a).unwrap().source_in, Tick(7));
    assert_eq!(doc.clip(v).unwrap().range().unwrap(), range(10, 38));
    assert_eq!(doc.clip(a).unwrap().range().unwrap(), range(10, 38));
}

#[test]
fn linked_slip_scales_linear_peer_speed_and_rejects_curve_warped_peer() {
    let mut doc = TimelineDoc::new(DocId(302));
    let v_track = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let a_track = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);

    let mut v_clip = media(0, 10);
    v_clip.source_in = Tick(20);
    v_clip.available_range = Some(range(0, 100));
    let v = doc.add_clip(v_track, v_clip).unwrap();

    let mut a_clip = media(0, 10);
    a_clip.time_warp = ClipTimeWarp::Linear(2.0);
    a_clip.source_in = Tick(20);
    a_clip.available_range = Some(range(0, 100));
    let a = doc.add_clip(a_track, a_clip).unwrap();
    doc.add_link_group(&[v, a]).unwrap();

    let plan = plan_slip(&doc, v, 5).unwrap().into_inner().unwrap();
    apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(v).unwrap().source_in, Tick(25));
    // 2.0x peer advances by 5 * 2 = 10 source ticks.
    assert_eq!(doc.clip(a).unwrap().source_in, Tick(30));

    // Curve-warped linked peer is rejected with explicit WarpBoundsExceeded blocker.
    let warp = quadratic(&mut doc);
    let mut w_clip = media(50, 60);
    w_clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
    w_clip.available_range = Some(range(-100, 1000));
    let w = doc.add_clip(v_track, w_clip).unwrap();
    let other = add(&mut doc, a_track, 50, 60);
    doc.add_link_group(&[other, w]).unwrap();
    let blocked = slip_feasibility(&doc, other).unwrap();
    assert_eq!(blocked.contiguous_delta_range, (0, 0));
    assert_eq!(
        blocked.max_blocker,
        Some(ConstraintBlocker::WarpBoundsExceeded(w))
    );
}

#[test]
fn slide_supports_left_only_right_only_and_isolated_clips() {
    let mut doc = TimelineDoc::new(DocId(303));
    let t1 = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let left = add(&mut doc, t1, 0, 20);
    let right = add(&mut doc, t1, 20, 40);

    // Left-only neighbor: sliding `right` shifts `right` and trims `left` tail.
    let p1 = plan_slide(&doc, right, -5).unwrap().into_inner().unwrap();
    apply_plan(&mut doc, &p1).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(left).unwrap().range().unwrap(), range(0, 15));
    assert_eq!(doc.clip(right).unwrap().range().unwrap(), range(15, 35));

    // Right-only neighbor: sliding `left` shifts `left` and trims `right` head with phase preserved.
    let p2 = plan_slide(&doc, left, 4).unwrap().into_inner().unwrap();
    apply_plan(&mut doc, &p2).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(left).unwrap().range().unwrap(), range(4, 19));
    assert_eq!(doc.clip(right).unwrap().range().unwrap(), range(19, 35));
    assert_eq!(doc.clip(right).unwrap().warp_phase_offset, Tick(4));

    // Neither neighbor: isolated clip slides as bounded move.
    let t2 = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let solo = add(&mut doc, t2, 10, 20);
    let f = slide_feasibility(&doc, solo).unwrap();
    assert_eq!(f.contiguous_delta_range.0, -10);
    let p3 = plan_slide(&doc, solo, -6).unwrap().into_inner().unwrap();
    apply_plan(&mut doc, &p3).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(solo).unwrap().range().unwrap(), range(4, 14));
}

#[test]
fn split_clones_curve_warp_into_independent_hidden_track_with_undo_redo() {
    let mut doc = TimelineDoc::new(DocId(304));
    let warp = quadratic(&mut doc);
    let timeline = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let mut c = media(10, 30);
    c.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
    c.available_range = Some(range(-100, 1000));
    let id = doc.add_clip(timeline, c).unwrap();

    let tracks_before = doc.tracks().count();
    let sample_at_25_before = doc.clip_source_tick_at(id, Tick(15).into()).unwrap();

    let mut history = HistoryStack::default();
    let split = plan_split(&doc, id, Tick(20))
        .unwrap()
        .into_inner()
        .unwrap();
    let right_id = split.splits[0].right;
    history
        .record(
            apply_plan(&mut doc, &split).unwrap().into_inner().unwrap(),
            "Split warped",
        )
        .unwrap();

    let left_warp = match doc.clip(id).unwrap().time_warp {
        ClipTimeWarp::Curve(r) => r.track_id(),
        other @ ClipTimeWarp::Linear(_) => panic!("expected curve warp on left, got {other:?}"),
    };
    let right_warp = match doc.clip(right_id).unwrap().time_warp {
        ClipTimeWarp::Curve(r) => r.track_id(),
        other @ ClipTimeWarp::Linear(_) => panic!("expected curve warp on right, got {other:?}"),
    };
    assert_eq!(left_warp, warp);
    assert_ne!(right_warp, warp);
    assert!(
        doc.track(right_warp)
            .unwrap()
            .properties()
            .flags
            .contains(TrackFlags::HIDDEN)
    );
    assert_eq!(doc.tracks().count(), tracks_before + 1);
    assert_eq!(
        doc.clip_source_tick_at(right_id, Tick(5).into()).unwrap(),
        sample_at_25_before
    );

    // Mutating the left warp curve must NOT alter the right fragment's source mapping.
    let key_id = doc.curve_track(warp).unwrap().dense_to_key()[1];
    let mutate = crate::transaction::EditDelta::new(
        &doc,
        alloc::vec![crate::transaction::EditOp::UpdateCurveKey {
            track: warp,
            id: key_id,
            key: CurveKey::new(Tick(24), 100.0, KeyTangent::default()),
        }],
    );
    apply_delta(&mut doc, &mutate)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(
        doc.clip_source_tick_at(right_id, Tick(5).into()).unwrap(),
        sample_at_25_before
    );

    // Re-test clean Undo/Redo from fresh split.
    let mut doc2 = TimelineDoc::new(DocId(305));
    let warp2 = quadratic(&mut doc2);
    let t2 = track(&mut doc2, ClipPlacementPolicy::StrictNonOverlapping);
    let mut c2 = media(10, 30);
    c2.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp2));
    c2.available_range = Some(range(-100, 1000));
    let id2 = doc2.add_clip(t2, c2).unwrap();
    let count0 = doc2.tracks().count();
    let mut hist2 = HistoryStack::default();
    let split2 = plan_split(&doc2, id2, Tick(20))
        .unwrap()
        .into_inner()
        .unwrap();
    let right2 = split2.splits[0].right;
    hist2
        .record(
            apply_plan(&mut doc2, &split2)
                .unwrap()
                .into_inner()
                .unwrap(),
            "Split",
        )
        .unwrap();
    assert_eq!(doc2.tracks().count(), count0 + 1);
    hist2.undo(&mut doc2).unwrap().unwrap();
    assert_eq!(doc2.tracks().count(), count0);
    assert!(doc2.clip(right2).is_none());
    hist2.redo(&mut doc2).unwrap().unwrap();
    assert_eq!(doc2.tracks().count(), count0 + 1);
    assert!(doc2.clip(right2).is_some());
}

#[test]
fn ripple_delete_clips_closes_multiple_disjoint_gaps_and_markers_atomically() {
    let mut doc = TimelineDoc::new(DocId(306));
    let v = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let a = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let m = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();

    let v1 = add(&mut doc, v, 0, 10);
    let v2 = add(&mut doc, v, 10, 20); // delete (gap 10)
    let v3 = add(&mut doc, v, 20, 30); // shifts -10 -> [10, 20)
    let v4 = add(&mut doc, v, 40, 55); // delete (gap 15)
    let v5 = add(&mut doc, v, 60, 70); // shifts -25 -> [35, 45)

    let a_mid = add(&mut doc, a, 22, 32); // shifts -10 -> [12, 22)
    let a_end = add(&mut doc, a, 60, 70); // shifts -25 -> [35, 45)

    let m_inside = put_marker(&mut doc, m, 15); // removed
    let m_mid = put_marker(&mut doc, m, 25); // shifts -10 -> 15
    let m_end = put_marker(&mut doc, m, 65); // shifts -25 -> 40

    let opts = RippleOptions {
        spanning: SpanningClipPolicy::Block,
        markers: MarkerRipplePolicy::RippleWithTrack,
        preview: RipplePreviewMode::GhostOverlay,
    };
    let mut history = HistoryStack::default();
    let plan =
        plan_ripple_delete_clips(&doc, &[v2, v4], &[v, a, m], opts, NleEditOptions::default())
            .unwrap()
            .into_inner()
            .unwrap();
    history
        .record(
            apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap(),
            "Ripple delete clips",
        )
        .unwrap();

    assert!(doc.clip(v2).is_none());
    assert!(doc.clip(v4).is_none());
    assert_eq!(doc.clip(v1).unwrap().range().unwrap(), range(0, 10));
    assert_eq!(doc.clip(v3).unwrap().range().unwrap(), range(10, 20));
    assert_eq!(doc.clip(v5).unwrap().range().unwrap(), range(35, 45));
    assert_eq!(doc.clip(a_mid).unwrap().range().unwrap(), range(12, 22));
    assert_eq!(doc.clip(a_end).unwrap().range().unwrap(), range(35, 45));
    assert!(doc.marker(m_inside).is_none());
    assert_eq!(doc.marker(m_mid).unwrap().range.start(), Tick(15));
    assert_eq!(doc.marker(m_end).unwrap().range.start(), Tick(40));

    history.undo(&mut doc).unwrap().unwrap();
    assert!(doc.clip(v2).is_some());
    assert!(doc.clip(v4).is_some());
    assert_eq!(doc.clip(v5).unwrap().range().unwrap(), range(60, 70));
    assert_eq!(doc.marker(m_end).unwrap().range.start(), Tick(65));
}

#[test]
fn ripple_delete_range_and_insert_gap_handle_spanning_clips_and_markers() {
    let mut doc = TimelineDoc::new(DocId(307));
    let v = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let m = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let span_clip = add(&mut doc, v, 0, 50);
    let tail_clip = add(&mut doc, v, 50, 70);
    let marker = put_marker(&mut doc, m, 60);

    // Insert gap at 20 of duration 15 with AutoSplit: splits [0, 50) -> [0, 20) + [35, 65), shifts tail to [65, 85), marker to 75.
    let gap_opts = RippleOptions {
        spanning: SpanningClipPolicy::AutoSplit,
        markers: MarkerRipplePolicy::RippleWithTrack,
        preview: RipplePreviewMode::GhostOverlay,
    };
    let gap_plan = plan_insert_gap(
        &doc,
        &[v, m],
        Tick(20),
        Tick(15),
        gap_opts,
        NleEditOptions::default(),
    )
    .unwrap()
    .into_inner()
    .unwrap();
    let right_frag = gap_plan.splits[0].right;
    apply_plan(&mut doc, &gap_plan)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(doc.clip(span_clip).unwrap().range().unwrap(), range(0, 20));
    assert_eq!(
        doc.clip(right_frag).unwrap().range().unwrap(),
        range(35, 65)
    );
    assert_eq!(doc.clip(tail_clip).unwrap().range().unwrap(), range(65, 85));
    assert_eq!(doc.marker(marker).unwrap().range.start(), Tick(75));

    // Negative duration rejected.
    assert!(
        plan_insert_gap(
            &doc,
            &[v],
            Tick(20),
            Tick(-5),
            gap_opts,
            NleEditOptions::default()
        )
        .is_err()
    );

    // Ripple delete range [10, 45) with default `Block` rejects spanning clips.
    assert_eq!(
        check_ripple_delete_range(
            &doc,
            &[v, m],
            range(10, 45),
            RippleOptions {
                markers: MarkerRipplePolicy::RippleWithTrack,
                ..RippleOptions::default()
            },
            NleEditOptions::default(),
        )
        .unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::SpanningClipBlocked(span_clip))
    );

    // With AutoSplit: trims span_clip to [0, 10), trims right_frag to [10, 30), shifts tail_clip to [30, 50) and marker to 40.
    let del_plan = plan_ripple_delete_range(
        &doc,
        &[v, m],
        range(10, 45),
        RippleOptions {
            spanning: SpanningClipPolicy::AutoSplit,
            markers: MarkerRipplePolicy::RippleWithTrack,
            ..RippleOptions::default()
        },
        NleEditOptions::default(),
    )
    .unwrap()
    .into_inner()
    .unwrap();
    apply_plan(&mut doc, &del_plan)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(doc.clip(span_clip).unwrap().range().unwrap(), range(0, 10));
    assert_eq!(
        doc.clip(right_frag).unwrap().range().unwrap(),
        range(10, 30)
    );
    assert_eq!(doc.clip(tail_clip).unwrap().range().unwrap(), range(30, 50));
    assert_eq!(doc.marker(marker).unwrap().range.start(), Tick(40));
}

#[test]
fn ripple_delete_range_honors_spanning_policies() {
    let mut doc = TimelineDoc::new(DocId(308));
    let t_span = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let t_other = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let spanning = add(&mut doc, t_span, 0, 50);
    let inside = add(&mut doc, t_other, 15, 25);
    let downstream = add(&mut doc, t_other, 40, 50);
    let cut = range(10, 30);

    // Block: rejects when any clip extends outside `range` while overlapping `range`.
    let block_opts = RippleOptions {
        spanning: SpanningClipPolicy::Block,
        ..RippleOptions::default()
    };
    assert_eq!(
        check_ripple_delete_range(
            &doc,
            &[t_span, t_other],
            cut,
            block_opts,
            NleEditOptions::default()
        )
        .unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::SpanningClipBlocked(spanning))
    );
    assert_eq!(
        plan_ripple_delete_range(
            &doc,
            &[t_span, t_other],
            cut,
            block_opts,
            NleEditOptions::default()
        )
        .unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::SpanningClipBlocked(spanning))
    );
    // Block succeeds on `t_other` alone where `inside` is fully contained in `cut`.
    assert!(
        check_ripple_delete_range(&doc, &[t_other], cut, block_opts, NleEditOptions::default())
            .is_ok()
    );

    // ShiftDownstreamOnly: leaves `spanning` untouched, deletes `inside`, shifts `downstream` left by 20.
    let shift_opts = RippleOptions {
        spanning: SpanningClipPolicy::ShiftDownstreamOnly,
        ..RippleOptions::default()
    };
    assert!(
        check_ripple_delete_range(
            &doc,
            &[t_span, t_other],
            cut,
            shift_opts,
            NleEditOptions::default()
        )
        .is_ok()
    );
    let mut shift_doc = doc.clone();
    let shift_plan = plan_ripple_delete_range(
        &shift_doc,
        &[t_span, t_other],
        cut,
        shift_opts,
        NleEditOptions::default(),
    )
    .unwrap()
    .into_inner()
    .unwrap();
    apply_plan(&mut shift_doc, &shift_plan)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(
        shift_doc.clip(spanning).unwrap().range().unwrap(),
        range(0, 50)
    );
    assert!(shift_doc.clip(inside).is_none());
    assert_eq!(
        shift_doc.clip(downstream).unwrap().range().unwrap(),
        range(20, 30)
    );

    // ShiftDownstreamOnly blocks if a linked spanning clip has a downstream peer that moves.
    let mut linked_doc = doc.clone();
    linked_doc.add_link_group(&[spanning, downstream]).unwrap();
    assert_eq!(
        plan_ripple_delete_range(
            &linked_doc,
            &[t_span, t_other],
            cut,
            shift_opts,
            NleEditOptions::default(),
        )
        .unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::SpanningClipBlocked(spanning))
    );

    // AutoSplit: splits `spanning` into [0, 10) + [10, 30), deletes `inside`, shifts `downstream` to [20, 30).
    let auto_opts = RippleOptions {
        spanning: SpanningClipPolicy::AutoSplit,
        ..RippleOptions::default()
    };
    let auto_plan = plan_ripple_delete_range(
        &doc,
        &[t_span, t_other],
        cut,
        auto_opts,
        NleEditOptions::default(),
    )
    .unwrap()
    .into_inner()
    .unwrap();
    let right_id = auto_plan.splits[0].right;
    apply_plan(&mut doc, &auto_plan)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(doc.clip(spanning).unwrap().range().unwrap(), range(0, 10));
    assert_eq!(doc.clip(right_id).unwrap().range().unwrap(), range(10, 30));
    assert!(doc.clip(inside).is_none());
    assert_eq!(
        doc.clip(downstream).unwrap().range().unwrap(),
        range(20, 30)
    );
}

#[test]
fn ripple_delete_clips_preserves_straddling_link_group_sync() {
    // Case A: B [0, 50) linked to C [250, 350) while V [100, 200) is deleted.
    // Must not silently shift C by -100 while leaving B at 0 in the same link group.
    let mut doc = TimelineDoc::new(DocId(309));
    let v = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let a = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let v_del = add(&mut doc, v, 100, 200);
    let b = add(&mut doc, a, 0, 50);
    let c = add(&mut doc, a, 250, 350);
    doc.add_link_group(&[b, c]).unwrap();
    assert_eq!(
        plan_ripple_delete_clips(
            &doc,
            &[v_del],
            &[v, a],
            RippleOptions::default(),
            NleEditOptions::default(),
        )
        .unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::TimelineFloor)
    );

    // Case B: When upstream B has headroom (B [120, 150), V [200, 300), C [350, 450)),
    // the uncut link group moves rigidly together by -100, mirroring `ripple_delete`.
    let mut doc2 = TimelineDoc::new(DocId(310));
    let v2 = track(&mut doc2, ClipPlacementPolicy::StrictNonOverlapping);
    let a2 = track(&mut doc2, ClipPlacementPolicy::StrictNonOverlapping);
    let v_del2 = add(&mut doc2, v2, 200, 300);
    let b2 = add(&mut doc2, a2, 120, 150);
    let c2 = add(&mut doc2, a2, 350, 450);
    let group = doc2.add_link_group(&[b2, c2]).unwrap();
    let plan = plan_ripple_delete_clips(
        &doc2,
        &[v_del2],
        &[v2, a2],
        RippleOptions::default(),
        NleEditOptions::default(),
    )
    .unwrap()
    .into_inner()
    .unwrap();
    apply_plan(&mut doc2, &plan).unwrap().into_inner().unwrap();
    assert_eq!(doc2.clip(b2).unwrap().range().unwrap(), range(20, 50));
    assert_eq!(doc2.clip(c2).unwrap().range().unwrap(), range(250, 350));
    assert_eq!(doc2.clip(b2).unwrap().link_group, Some(group));
    assert_eq!(doc2.clip(c2).unwrap().link_group, Some(group));

    // Case C: ShiftDownstreamOnly with spanning clip S [50, 150) linked to C [250, 350) blocks
    // instead of shifting C independently out of sync.
    let mut doc3 = TimelineDoc::new(DocId(311));
    let v3 = track(&mut doc3, ClipPlacementPolicy::StrictNonOverlapping);
    let a3 = track(&mut doc3, ClipPlacementPolicy::StrictNonOverlapping);
    let v_del3 = add(&mut doc3, v3, 100, 200);
    let s3 = add(&mut doc3, a3, 50, 150);
    let c3 = add(&mut doc3, a3, 250, 350);
    doc3.add_link_group(&[s3, c3]).unwrap();
    assert_eq!(
        plan_ripple_delete_clips(
            &doc3,
            &[v_del3],
            &[v3, a3],
            RippleOptions {
                spanning: SpanningClipPolicy::ShiftDownstreamOnly,
                ..RippleOptions::default()
            },
            NleEditOptions::default(),
        )
        .unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::SpanningClipBlocked(s3))
    );
}

#[test]
fn ripple_delete_clips_multi_span_autosplit_groups_fragments_per_segment_and_records_cut_ticks() {
    let mut doc = TimelineDoc::new(DocId(312));
    let driver = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let t_x = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let t_y = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let t_z = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);

    let d1 = add(&mut doc, driver, 50, 100); // span 0 (dur 50)
    let d2 = add(&mut doc, driver, 150, 200); // span 1 (dur 50)
    let x = add(&mut doc, t_x, 0, 300);
    let y = add(&mut doc, t_y, 0, 300);
    let z = add(&mut doc, t_z, 120, 300); // staggered start in bucket 1
    let orig_group = doc.add_link_group(&[x, y, z]).unwrap();

    let before = clip_image(&doc);
    let opts = RippleOptions {
        spanning: SpanningClipPolicy::AutoSplit,
        ..RippleOptions::default()
    };
    let plan = plan_ripple_delete_clips(
        &doc,
        &[d1, d2],
        &[driver, t_x, t_y, t_z],
        opts,
        NleEditOptions::default(),
    )
    .unwrap()
    .into_inner()
    .unwrap();

    // X produces 2 splits (cut at 50 and 150), Y produces 2 splits (50 and 150), Z produces 1 split (150).
    assert_eq!(plan.splits.len(), 5);
    let x_splits: Vec<_> = plan.splits.iter().filter(|s| s.original == x).collect();
    let y_splits: Vec<_> = plan.splits.iter().filter(|s| s.original == y).collect();
    let z_splits: Vec<_> = plan.splits.iter().filter(|s| s.original == z).collect();
    assert_eq!(x_splits.len(), 2);
    assert_eq!(y_splits.len(), 2);
    assert_eq!(z_splits.len(), 1);

    assert_eq!(x_splits[0].cut_tick, Tick(50));
    assert_eq!(x_splits[0].original_local_offset, Tick(100));
    assert_eq!(x_splits[1].cut_tick, Tick(150));
    assert_eq!(x_splits[1].original_local_offset, Tick(200));

    assert_eq!(y_splits[0].cut_tick, Tick(50));
    assert_eq!(y_splits[1].cut_tick, Tick(150));

    assert_eq!(z_splits[0].cut_tick, Tick(150));
    assert_eq!(z_splits[0].original_local_offset, Tick(80));

    // Bucket-1 fragments share one new link group; bucket-2 fragments share a distinct new link group.
    let g1 = x_splits[0].right_link_group.unwrap();
    let g2 = x_splits[1].right_link_group.unwrap();
    assert_ne!(g1, orig_group);
    assert_ne!(g2, orig_group);
    assert_ne!(g1, g2);
    assert_eq!(y_splits[0].right_link_group, Some(g1));
    assert_eq!(y_splits[1].right_link_group, Some(g2));
    assert_eq!(z_splits[0].right_link_group, Some(g2));

    let mut history = HistoryStack::default();
    history
        .record(
            apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap(),
            "Multi-span AutoSplit",
        )
        .unwrap();

    // Verify positions and link-group membership across all three segments.
    assert_eq!(doc.clip(x).unwrap().range().unwrap(), range(0, 50));
    assert_eq!(doc.clip(y).unwrap().range().unwrap(), range(0, 50));
    assert_eq!(
        doc.clip(x_splits[0].right).unwrap().range().unwrap(),
        range(50, 100)
    );
    assert_eq!(
        doc.clip(y_splits[0].right).unwrap().range().unwrap(),
        range(50, 100)
    );
    assert_eq!(doc.clip(z).unwrap().range().unwrap(), range(70, 100));
    assert_eq!(
        doc.clip(x_splits[1].right).unwrap().range().unwrap(),
        range(100, 200)
    );
    assert_eq!(
        doc.clip(y_splits[1].right).unwrap().range().unwrap(),
        range(100, 200)
    );
    assert_eq!(
        doc.clip(z_splits[0].right).unwrap().range().unwrap(),
        range(100, 200)
    );

    let mut expected_g0 = alloc::vec![x, y];
    expected_g0.sort_unstable();
    let mut expected_g1 = alloc::vec![x_splits[0].right, y_splits[0].right, z];
    expected_g1.sort_unstable();
    let mut expected_g2 = alloc::vec![x_splits[1].right, y_splits[1].right, z_splits[0].right];
    expected_g2.sort_unstable();
    assert_eq!(doc.link_group(orig_group).unwrap().clips(), expected_g0);
    assert_eq!(doc.link_group(g1).unwrap().clips(), expected_g1);
    assert_eq!(doc.link_group(g2).unwrap().clips(), expected_g2);

    history.undo(&mut doc).unwrap().unwrap();
    assert_eq!(clip_image(&doc), before);
}

#[test]
fn slip_uses_timeline_ticks_across_speeds_and_frozen_linked_primary() {
    let mut doc = TimelineDoc::new(DocId(313));
    let t1 = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let t2 = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);

    // 2.0x clip: [0, 20), source_in=20, avail=[0, 100) -> source window [20, 60]
    // Timeline slack: [-10, +20] (source_in shifts by 2x timeline ticks).
    let mut fast = media(0, 20);
    fast.time_warp = ClipTimeWarp::Linear(2.0);
    fast.source_in = Tick(20);
    fast.available_range = Some(range(0, 100));
    let fast_id = doc.add_clip(t1, fast).unwrap();
    assert_eq!(
        slip_feasibility(&doc, fast_id)
            .unwrap()
            .contiguous_delta_range,
        (-10, 20)
    );

    // 0.5x clip: [30, 50), source_in=10, avail=[0, 30) -> source window [10, 20]
    // Timeline slack: [-20, +20] (source_in shifts by round(0.5 * delta)).
    let mut slow = media(30, 50);
    slow.time_warp = ClipTimeWarp::Linear(0.5);
    slow.source_in = Tick(10);
    slow.available_range = Some(range(0, 30));
    let slow_id = doc.add_clip(t1, slow).unwrap();
    assert_eq!(
        slip_feasibility(&doc, slow_id)
            .unwrap()
            .contiguous_delta_range,
        (-20, 20)
    );

    // Symmetric linked slip: grabbing the 2.0x clip OR the 1.0x clip moves both identically.
    let mut unit = media(0, 20);
    unit.source_in = Tick(20);
    unit.available_range = Some(range(0, 100));
    let unit_id = doc.add_clip(t2, unit).unwrap();
    doc.add_link_group(&[fast_id, unit_id]).unwrap();

    assert_eq!(
        slip_feasibility(&doc, fast_id)
            .unwrap()
            .contiguous_delta_range,
        slip_feasibility(&doc, unit_id)
            .unwrap()
            .contiguous_delta_range
    );
    let plan = plan_slip(&doc, fast_id, 5).unwrap().into_inner().unwrap();
    apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
    assert_eq!(doc.clip(fast_id).unwrap().source_in, Tick(30)); // 20 + 5 * 2
    assert_eq!(doc.clip(unit_id).unwrap().source_in, Tick(25)); // 20 + 5 * 1

    // Frozen primary (Linear(0.0)) linked with 1.0x peer must NOT fail with WarpBoundsExceeded.
    let mut frozen = media(60, 80);
    frozen.time_warp = ClipTimeWarp::Linear(0.0);
    frozen.source_in = Tick(15);
    frozen.available_range = Some(range(0, 50));
    let frozen_id = doc.add_clip(t1, frozen).unwrap();

    let mut peer = media(60, 80);
    peer.time_warp = ClipTimeWarp::Linear(1.0);
    peer.source_in = Tick(10);
    peer.available_range = Some(range(0, 40));
    let peer_id = doc.add_clip(t2, peer).unwrap();
    doc.add_link_group(&[frozen_id, peer_id]).unwrap();

    let f = slip_feasibility(&doc, frozen_id).unwrap();
    assert_eq!(f.contiguous_delta_range, (-10, 10));
    let frozen_plan = plan_slip(&doc, frozen_id, 4).unwrap().into_inner().unwrap();
    apply_plan(&mut doc, &frozen_plan)
        .unwrap()
        .into_inner()
        .unwrap();
    assert_eq!(doc.clip(frozen_id).unwrap().source_in, Tick(19));
    assert_eq!(doc.clip(peer_id).unwrap().source_in, Tick(14));
}

#[test]
fn ignore_links_enforced_across_all_ripple_insert_gap_and_delete_apis() {
    let mut doc = TimelineDoc::new(DocId(311));
    let v = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let a = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let vc = add(&mut doc, v, 20, 40);
    let ac = add(&mut doc, a, 20, 40);
    let group = doc.add_link_group(&[vc, ac]).unwrap();
    // Lock audio track so FollowLinks fails with LockedTrack(a) while IgnoreLinks succeeds!
    doc.set_track_properties(
        a,
        TrackProperties {
            flags: TrackFlags::LOCKED,
            ..Default::default()
        },
    )
    .unwrap();

    let ignore = NleEditOptions::default().ignore_links();
    let auto_opts = RippleOptions {
        spanning: SpanningClipPolicy::AutoSplit,
        ..RippleOptions::default()
    };

    // 1. ripple_feasibility_with_options / check_ripple_with_options / plan_ripple_with_options
    assert_eq!(
        ripple_feasibility(&doc, &[v], Tick(10), auto_opts)
            .unwrap()
            .max_blocker,
        Some(ConstraintBlocker::LockedTrack(a))
    );
    let feas_ignore =
        ripple_feasibility_with_options(&doc, &[v], Tick(10), auto_opts, ignore).unwrap();
    assert!(feas_ignore.contiguous_delta_range.1 > 0);
    assert_ne!(
        feas_ignore.max_blocker,
        Some(ConstraintBlocker::LockedTrack(a))
    );
    check_ripple_with_options(&doc, &[v], Tick(10), 15, auto_opts, ignore).unwrap();
    check_ripple_with_options(&doc, &[v], Tick(10), 0, auto_opts, ignore).unwrap();

    let mut d1 = doc.clone();
    let p1 = plan_ripple_with_options(&d1, &[v], Tick(10), 15, auto_opts, ignore)
        .unwrap()
        .into_inner()
        .unwrap();
    apply_plan(&mut d1, &p1).unwrap().into_inner().unwrap();
    assert_eq!(d1.clip(vc).unwrap().range().unwrap(), range(35, 55));
    assert_eq!(d1.clip(ac).unwrap().range().unwrap(), range(20, 40));

    // 2. check_insert_with_options / plan_insert_with_options
    let new_clip = media(10, 20);
    assert_eq!(
        check_insert(&doc, v, &new_clip).unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::LockedTrack(a))
    );
    check_insert_with_options(&doc, v, &new_clip, ignore).unwrap();
    let mut d2 = doc.clone();
    let p2 = plan_insert_with_options(&d2, v, &new_clip, ignore)
        .unwrap()
        .into_inner()
        .unwrap();
    apply_plan(&mut d2, &p2).unwrap().into_inner().unwrap();
    assert_eq!(d2.clip(vc).unwrap().range().unwrap(), range(30, 50));
    assert_eq!(d2.clip(ac).unwrap().range().unwrap(), range(20, 40));

    // 3. check_insert_gap / plan_insert_gap
    check_insert_gap(&doc, &[v], Tick(10), Tick(5), auto_opts, ignore).unwrap();
    let mut d3 = doc.clone();
    let p3 = plan_insert_gap(&d3, &[v], Tick(10), Tick(5), auto_opts, ignore)
        .unwrap()
        .into_inner()
        .unwrap();
    apply_plan(&mut d3, &p3).unwrap().into_inner().unwrap();
    assert_eq!(d3.clip(vc).unwrap().range().unwrap(), range(25, 45));
    assert_eq!(d3.clip(ac).unwrap().range().unwrap(), range(20, 40));

    // 4. ripple_delete under IgnoreLinks must NOT split link groups into new right link groups.
    let mut d4 = TimelineDoc::new(DocId(312));
    let v4 = track(&mut d4, ClipPlacementPolicy::StrictNonOverlapping);
    let a4 = track(&mut d4, ClipPlacementPolicy::StrictNonOverlapping);
    let vc4 = add(&mut d4, v4, 0, 100);
    let ac4 = add(&mut d4, a4, 60, 100);
    let g4 = d4.add_link_group(&[vc4, ac4]).unwrap();
    let p4 = plan_ripple_delete_with_options(
        &d4,
        &[v4, a4],
        range(20, 40),
        MarkerRipplePolicy::Fixed,
        ignore,
    )
    .unwrap()
    .into_inner()
    .unwrap();
    assert_eq!(p4.splits.len(), 1);
    assert_eq!(p4.splits[0].right_link_group, None);
    apply_plan(&mut d4, &p4).unwrap().into_inner().unwrap();
    // Original downstream peer `ac4` retains its original link group `g4` rather than being split off.
    assert_eq!(d4.clip(ac4).unwrap().link_group, Some(g4));
    assert_eq!(d4.clip(p4.splits[0].right).unwrap().link_group, None);
    let _ = group;
}

#[test]
fn ripple_delete_clips_deletes_wholly_contained_clips_under_block_and_shift_downstream() {
    let mut doc = TimelineDoc::new(DocId(313));
    let t1 = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let t2 = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let target = add(&mut doc, t1, 10, 40);
    let contained = add(&mut doc, t2, 15, 30);
    let downstream = add(&mut doc, t2, 50, 60);

    for policy in [
        SpanningClipPolicy::Block,
        SpanningClipPolicy::ShiftDownstreamOnly,
    ] {
        let mut copy = doc.clone();
        let opts = RippleOptions {
            spanning: policy,
            ..RippleOptions::default()
        };
        check_ripple_delete_clips(&copy, &[target], &[t1, t2], opts, NleEditOptions::default())
            .unwrap();
        let plan =
            plan_ripple_delete_clips(&copy, &[target], &[t1, t2], opts, NleEditOptions::default())
                .unwrap()
                .into_inner()
                .unwrap();
        apply_plan(&mut copy, &plan).unwrap().into_inner().unwrap();
        assert!(copy.clip(target).is_none());
        assert!(
            copy.clip(contained).is_none(),
            "wholly-contained clip must be deleted under {policy:?}"
        );
        assert_eq!(
            copy.clip(downstream).unwrap().range().unwrap(),
            range(20, 30)
        );
    }
}

#[test]
fn delta_zero_nle_fast_paths_validate_preconditions_before_noop() {
    // 1. plan_slip_with_options(delta = 0) rejects linked curve warp just like delta != 0.
    let mut doc = TimelineDoc::new(DocId(314));
    let t1 = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let t2 = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let warp = quadratic(&mut doc);
    let mut c1 = media(0, 20);
    c1.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
    let id1 = doc.add_clip(t1, c1).unwrap();
    let id2 = add(&mut doc, t2, 0, 20);
    doc.add_link_group(&[id1, id2]).unwrap();
    assert_eq!(
        plan_slip(&doc, id1, 0).unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::WarpBoundsExceeded(id1))
    );
    assert_eq!(
        check_slip(&doc, id1, 0).unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::WarpBoundsExceeded(id1))
    );
    // Standalone (IgnoreLinks) curve slip at delta = 0 succeeds as NoChange.
    assert!(
        plan_slip_with_options(&doc, id1, 0, NleEditOptions::default().ignore_links())
            .unwrap()
            .into_inner()
            .is_none()
    );

    // 2. plan_slide(delta = 0) rejects unordered outer clip boundaries.
    let mut doc2 = TimelineDoc::new(DocId(315));
    let overlap_track = track(&mut doc2, ClipPlacementPolicy::AllowCrossfadeOverlap);
    let wide = add(&mut doc2, overlap_track, 0, 50);
    let inner = add(&mut doc2, overlap_track, 10, 30);
    assert_eq!(
        plan_slide(&doc2, inner, 0).unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::SlideUnorderedBoundaries)
    );
    assert_eq!(
        check_slide(&doc2, inner, 0).unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::SlideUnorderedBoundaries)
    );
    let _ = wide;

    // 3. plan_ripple(delta = 0) & plan_insert_gap(duration = 0) enforce SpanningClipPolicy::Block.
    let mut doc3 = TimelineDoc::new(DocId(316));
    let t3 = track(&mut doc3, ClipPlacementPolicy::StrictNonOverlapping);
    let spanning = add(&mut doc3, t3, 0, 40);
    let block_opts = RippleOptions {
        spanning: SpanningClipPolicy::Block,
        ..RippleOptions::default()
    };
    assert_eq!(
        plan_ripple(&doc3, &[t3], Tick(20), 0, block_opts).unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::SpanningClipBlocked(spanning))
    );
    assert_eq!(
        plan_insert_gap(
            &doc3,
            &[t3],
            Tick(20),
            Tick::ZERO,
            block_opts,
            NleEditOptions::default()
        )
        .unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::SpanningClipBlocked(spanning))
    );
}

#[test]
fn split_cloned_warp_strips_solo_and_respects_parent_track_lock() {
    let mut doc = TimelineDoc::new(DocId(317));
    let group = doc.add_track(None, TrackKind::Group).unwrap();
    let mut curve = CurveTrack::default();
    curve
        .insert_key(CurveKey::new(Tick(0), 0.0, KeyTangent::default()))
        .unwrap();
    curve
        .insert_key(CurveKey::new(Tick(100), 100.0, KeyTangent::default()))
        .unwrap();
    let warp = doc.add_track(Some(group), TrackKind::Curve(curve)).unwrap();
    doc.set_track_properties(
        warp,
        TrackProperties {
            flags: TrackFlags::SOLO,
            ..Default::default()
        },
    )
    .unwrap();
    let clips = track(&mut doc, ClipPlacementPolicy::StrictNonOverlapping);
    let mut c = media(0, 100);
    c.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
    let cid = doc.add_clip(clips, c).unwrap();

    // Direct helper strips SOLO and sets HIDDEN.
    let (_, cloned_props) = clone_warp_curve_on_split(&doc, warp).unwrap();
    assert!(cloned_props.flags.contains(TrackFlags::HIDDEN));
    assert!(!cloned_props.flags.contains(TrackFlags::SOLO));

    // Split on unlocked parent succeeds and cloned warp has HIDDEN and NO SOLO.
    let mut unlocked = doc.clone();
    let plan = plan_split(&unlocked, cid, Tick(50))
        .unwrap()
        .into_inner()
        .unwrap();
    let right_id = plan.splits[0].right;
    apply_plan(&mut unlocked, &plan)
        .unwrap()
        .into_inner()
        .unwrap();
    let ClipTimeWarp::Curve(ScalarCurveRef(right_warp)) =
        unlocked.clip(right_id).unwrap().time_warp
    else {
        panic!("expected curve warp on right split fragment");
    };
    let right_flags = unlocked.track(right_warp).unwrap().properties().flags;
    assert!(right_flags.contains(TrackFlags::HIDDEN));
    assert!(!right_flags.contains(TrackFlags::SOLO));

    // Locking the warp curve's parent group rejects the split with LockedTrack(group).
    doc.set_track_properties(
        group,
        TrackProperties {
            flags: TrackFlags::LOCKED,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        plan_split(&doc, cid, Tick(50)).unwrap_err(),
        PlanError::Blocked(ConstraintBlocker::LockedTrack(group))
    );
}
