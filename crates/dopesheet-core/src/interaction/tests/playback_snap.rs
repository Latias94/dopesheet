use proptest::prelude::*;

use crate::eval::{TraversalMode, sample_events_interval};
use crate::model::{Marker, MarkerTrack};
use crate::time::{TempoCurve, TempoMap, TempoPoint, Timebase};
use crate::view::SnapTargetKind;

use super::super::{PlaybackController, SnapConfig, SnapContext, SnapEngine, SnapExclusions};
use super::*;

#[test]
fn cold_start_and_exact_loop_edges_in_both_directions() {
    let mut doc = setup(1);
    let track = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    let zero = doc
        .add_marker(track, Marker::new(range(0, 0), PayloadId(1), "zero".into()))
        .unwrap();
    let middle = doc
        .add_marker(
            track,
            Marker::new(range(5, 5), PayloadId(2), "middle".into()),
        )
        .unwrap();
    doc.add_marker(
        track,
        Marker::new(range(10, 10), PayloadId(3), "exclusive".into()),
    )
    .unwrap();
    let mut play = PlaybackController::default();
    play.set_loop_range(Some(range(0, 10)));
    assert!(!play.step(real(50)).include_start_closed);
    assert_eq!(play.playhead(), TickReal::ZERO);
    play.play();
    let cold = play.step(TickReal::ZERO);
    assert!(cold.include_start_closed);
    let mut hits = Vec::new();
    sample_events_interval(&doc, &[track], cold, &mut hits).unwrap();
    let marker_id = |hit: &crate::eval::EventHit| match hit.kind {
        crate::eval::EventHitKind::MarkerStart { marker_id, .. } => marker_id,
        _ => panic!("expected a point marker"),
    };
    assert_eq!(hits.iter().map(marker_id).collect::<Vec<_>>(), [zero]);
    let lap = play.step(real(20));
    assert!(!lap.include_start_closed);
    assert_eq!(lap.start, TickReal::ZERO);
    assert_eq!(lap.delta, real(20));
    assert_eq!(play.playhead(), TickReal::ZERO);
    sample_events_interval(&doc, &[track], lap, &mut hits).unwrap();
    assert_eq!(
        hits.iter().map(marker_id).collect::<Vec<_>>(),
        [middle, zero, middle, zero]
    );
    play.set_speed(-1.0);
    let reverse = play.step(real(20));
    assert_eq!(reverse.delta, real(-20));
    assert_eq!(play.playhead(), TickReal::ZERO);
    sample_events_interval(&doc, &[track], reverse, &mut hits).unwrap();
    assert_eq!(
        hits.iter().map(marker_id).collect::<Vec<_>>(),
        [middle, zero, middle, zero]
    );
    let seek = play.seek(real(100));
    assert_eq!(seek.mode, TraversalMode::Seek);
    sample_events_interval(&doc, &[track], seek, &mut hits).unwrap();
    assert_eq!(hits.len(), 0);
}

#[test]
fn frame_step_is_exact_and_failure_leaves_playhead_unchanged() {
    let timebase = Timebase {
        frame_rate: FrameRate::NTSC_29_97,
        ..Timebase::default()
    };
    let rate = timebase.frame_rate;
    let frame_to_tick = |frame| {
        rate.frame_to_tick(frame, timebase.ticks_per_second)
            .unwrap()
    };
    let mut play = PlaybackController::new(frame_to_tick(-123_456_789).into());
    let seek = play.step_frame(&timebase, 1).unwrap();
    assert_eq!(seek.mode, TraversalMode::Seek);
    assert_eq!(play.playhead(), frame_to_tick(-123_456_788).into());
    let before = play;
    assert!(play.step_frame(&timebase, i64::MIN).is_err());
    assert_eq!(play, before);

    let subframe = Timebase {
        ticks_per_second: 3,
        frame_rate: FrameRate::try_new(2, 1).unwrap(),
        ..Timebase::default()
    };
    for (at, expected) in [(0.75, 2), (-0.75, -2), (0.5, 0), (-0.5, 0)] {
        play.seek(TickReal::try_from_f64(at).unwrap());
        play.step_frame(&subframe, 0).unwrap();
        assert_eq!(play.playhead(), real(expected));
    }
}

#[test]
fn loop_wrapping_survives_fixed_point_endpoint_overflow() {
    for (window, start, speed, expected) in [
        (
            range(i64::MAX - 10, i64::MAX),
            i64::MAX - 3,
            1.0,
            i64::MAX - 3,
        ),
        (
            range(i64::MIN, i64::MIN + 10),
            i64::MIN + 2,
            -1.0,
            i64::MIN + 2,
        ),
    ] {
        let mut play = PlaybackController::new(real(start));
        play.play();
        play.set_speed(speed);
        play.set_loop_range(Some(window));
        let interval = play.step(real(20));
        assert_eq!(interval.delta, real(if speed < 0.0 { -20 } else { 20 }));
        assert!(interval.start.checked_add(interval.delta).is_some());
        assert_eq!(play.playhead(), real(expected));
        sample_events_interval(&setup(4), &[], interval, &mut Vec::new()).unwrap();
    }
}

#[test]
fn time_snap_uses_projected_distance_on_a_steep_tempo_ramp() {
    let mut doc = setup(5);
    let rate = 1000;
    let map = TempoMap::try_new(
        rate,
        vec![
            TempoPoint::try_new(0.0, 10.0, TempoCurve::LinearRamp).unwrap(),
            TempoPoint::try_new(1.0, 10_000.0, TempoCurve::Constant).unwrap(),
        ],
    )
    .unwrap();
    let time = map.beat_to_tick_real(0.1).unwrap();
    let end = map.beat_to_tick_real(1.0).unwrap();
    assert!(time.to_f64() > end.to_f64() / 2.0);
    doc.set_timebase(Timebase {
        ticks_per_second: rate,
        tempo_map: map,
        ..Timebase::default()
    })
    .unwrap();
    let view = viewport();
    let context = SnapContext {
        doc: &doc,
        viewport: &view,
        read_view: ReadView::Committed,
        playhead: TickReal::ZERO,
        exclusions: SnapExclusions::default(),
    };
    let config = SnapConfig {
        snap_musical_grid: true,
        snap_frame_grid: false,
        snap_playhead: false,
        time_radius_px: 50.0,
        ..SnapConfig::default()
    };
    let mut snap = SnapEngine::new();
    let result = snap.snap_time(&config, time, context);
    assert_eq!(result.tick, end.round_tick().unwrap());
    assert_eq!(result.guide.unwrap().kind, SnapTargetKind::MusicalGrid);
    let allocations = allocation_counter::measure(|| {
        for _ in 0..20 {
            assert_eq!(snap.snap_time(&config, time, context), result);
        }
    });
    assert_eq!(allocations.bytes_total, 0);
}

#[test]
fn snap_hysteresis_releases_excluded_targets_and_compares_other_sources() {
    let mut doc = setup(6);
    let (track, [a, b]) = add_curve(&mut doc, None, [key(80, 1.0), key(90, 0.0)]);
    let view = viewport();
    let config = SnapConfig {
        time_radius_px: 6.0,
        hysteresis_px: 4.0,
        snap_frame_grid: false,
        ..SnapConfig::default()
    };
    let mut context = SnapContext {
        doc: &doc,
        viewport: &view,
        read_view: ReadView::Committed,
        playhead: real(100),
        exclusions: SnapExclusions::default(),
    };
    let mut snap = SnapEngine::default();
    assert_eq!(snap.snap_time(&config, real(82), context).tick, Tick(80));
    assert_eq!(snap.snap_time(&config, real(89), context).tick, Tick(80));
    let first_excluded = [(track, a)];
    context.exclusions.keys = &first_excluded;
    assert_eq!(snap.snap_time(&config, real(89), context).tick, Tick(90));
    assert_eq!(snap.snap_time(&config, real(99), context).tick, Tick(90));
    let both_excluded = [(track, a), (track, b)];
    context.exclusions.keys = &both_excluded;
    assert_eq!(
        snap.snap_time(&config, real(99), context)
            .guide
            .unwrap()
            .kind,
        SnapTargetKind::Playhead
    );
    context.exclusions.playhead = true;
    assert!(snap.snap_time(&config, real(99), context).guide.is_none());

    let config = SnapConfig {
        enabled_value: true,
        value_radius_px: 6.0,
        hysteresis_px: 4.0,
        ..config
    };
    assert_eq!(
        snap.snap_value(&config, 0.9, 12.0).to_bits(),
        1.0_f64.to_bits()
    );
    assert_eq!(
        snap.snap_value(&config, 1.8, 12.0).to_bits(),
        1.0_f64.to_bits()
    );
    assert_eq!(
        snap.snap_value(&config, 1.9, 12.0).to_bits(),
        2.0_f64.to_bits()
    );
}

proptest! {
    #[test]
    fn loop_steps_fold_only_the_displayed_playhead(
        origin in -1_000_000_i64..1_000_000, period in 1_i64..10_000,
        from in 0_i64..10_000, dt in -200_000_i64..200_000,
        speed in prop_oneof![Just(0.5_f64), Just(1.0), Just(-1.0), Just(-2.0)]
    ) {
        let origin = real(origin);
        let period_real = real(period);
        let start = TickReal(origin.0 + real(from % period).0 + (1 << 63));
        let window = TickRange::try_new(origin.floor_tick(), Tick(period)).unwrap();
        let mut play = PlaybackController::new(start);
        play.play();
        play.set_speed(speed);
        play.set_loop_range(Some(window));
        let interval = play.step(real(dt));
        let delta = real(dt).checked_mul_f64(speed).unwrap();
        prop_assert_eq!(interval.start, start);
        prop_assert_eq!(interval.delta, delta);
        prop_assert!(interval.include_start_closed);
        prop_assert_eq!(interval.wrap_count(), (start.0 - origin.0 + delta.0).div_euclid(period_real.0) as i64);
        prop_assert_eq!(interval.normalized_destination(), play.playhead());
        prop_assert_eq!(play.playhead(), TickReal(origin.0 + (start.0 - origin.0 + delta.0).rem_euclid(period_real.0)));
    }
}

#[test]
fn scrub_keeps_fractional_grid_time_and_obeys_live_snap_policy() {
    use crate::interaction::{DragModifier, SnapTieBreak};
    let mut doc = setup(633);
    let tempo_map = TempoMap::try_new(
        201,
        vec![TempoPoint::try_new(0., 120., TempoCurve::Constant).unwrap()],
    )
    .unwrap();
    let exact = tempo_map.beat_to_tick_real(1.).unwrap();
    doc.set_timebase(Timebase {
        ticks_per_second: 201,
        tempo_map,
        ..Default::default()
    })
    .unwrap();
    let mut view = session(1);
    view.snap_config.enabled_time = true;
    view.snap_config.snap_frame_grid = false;
    view.snap_config.snap_musical_grid = true;
    view.profile.disable_snap = DragModifier::Alt;
    view.handle_input(&mut doc, down((101., 10.), Modifiers::default()))
        .unwrap();
    assert_eq!(view.playback().playhead(), exact);
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: (103., 10.),
            modifiers: Modifiers {
                alt: true,
                ..Default::default()
            },
        },
    )
    .unwrap();
    assert_eq!(view.playback().playhead(), real(103));
    assert_eq!(view.last_seek_cause(), Some(crate::SeekCause::Scrub));
    view.handle_input(&mut doc, up((103., 10.))).unwrap();
    assert_eq!(view.playback().playhead(), exact);

    add_curve(&mut doc, None, [key(150, 0.), key(160, 0.)]);
    view.profile.snap_policy.tie_break = SnapTieBreak::DragDirection;
    view.snap_config.snap_musical_grid = false;
    view.handle_input(&mut doc, down((130., 10.), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((155., 10.))).unwrap();
    assert_eq!(view.playback().playhead(), real(160));
}

#[test]
fn temporarily_unsnapping_a_value_releases_the_old_grid_lock() {
    use crate::view::{ViewMode, YAxisMode};
    let mut doc = setup(634);
    let (track, _) = add_curve(&mut doc, None, [key(80, 0.)]);
    let mut view = session(1);
    view.viewport.mode = ViewMode::GraphEditor {
        y_mode: YAxisMode::Raw,
    };
    view.profile.disable_snap = crate::interaction::DragModifier::Alt;
    view.snap_config.enabled_value = true;
    super::projection::begin_immediate(&mut view, &mut doc, (80., 154.));
    view.handle_input(&mut doc, motion((80., 114.))).unwrap();
    let value = |doc: &TimelineDoc| preview_keys(doc, track, ReadView::ActivePreview)[0].1.value;
    assert!((value(&doc) - 1.).abs() < 1e-10);
    let point = (80., 102.);
    view.handle_input(
        &mut doc,
        TimelineInput::PointerMove {
            pointer_px: point,
            modifiers: Modifiers {
                alt: true,
                ..Default::default()
            },
        },
    )
    .unwrap();
    let free = value(&doc);
    assert!(free > 1.2);
    view.handle_input(&mut doc, motion(point)).unwrap();
    assert_eq!(value(&doc).to_bits(), free.to_bits());
}

#[test]
fn explicit_transport_commands_are_distinct_from_unfolded_advances() {
    use crate::{SeekCause, TransportRevisions};
    use core::cmp::Ordering;
    let mut p = PlaybackController::new(real(9));
    assert_eq!(p.revisions(), TransportRevisions::default());
    assert_eq!(p.last_seek_cause(), None);
    for n in 1..=2 {
        let seek = p.seek(real(9));
        assert!(seek.is_seek());
        assert_eq!(seek.direction(), Ordering::Equal);
        assert_eq!(p.revisions().seek, n);
        assert_eq!(p.last_seek_cause(), Some(SeekCause::Programmatic));
    }
    p.set_loop_range(Some(range(0, 10)));
    p.play();
    for (delta, laps, destination) in [(0, 0, 9), (1, 1, 0), (35, 3, 5), (-36, -4, 9)] {
        let interval = p.step(real(delta));
        assert_eq!(interval.direction(), delta.cmp(&0));
        assert_eq!(interval.wrap_count(), laps);
        assert_eq!(interval.normalized_destination(), real(destination));
        assert!(!interval.is_seek());
    }
    p.set_speed(-1.);
    let reverse = p.step_seconds(1., 20).unwrap();
    assert_eq!(reverse.wrap_count(), -2);
    assert_eq!(
        p.revisions(),
        TransportRevisions {
            seek: 2,
            state: 2,
            loop_range: 1,
            reset: 0
        }
    );
    p.stop_at(p.playhead());
    assert_eq!(p.revisions().seek, 3);
    assert_eq!(p.revisions().state, 3);
    assert_eq!(p.last_seek_cause(), Some(SeekCause::Stop));
    assert!(!p.is_playing() && p.cursor_unstarted());
    p.step_frame(&Timebase::default(), 0).unwrap();
    assert_eq!(p.revisions().seek, 4);
    assert_eq!(p.last_seek_cause(), Some(SeekCause::FrameStep));
    p.toggle();
    p.pause();
    p.reset_for_reload();
    assert_eq!(
        p.revisions(),
        TransportRevisions {
            seek: 4,
            state: 5,
            loop_range: 1,
            reset: 1
        }
    );
    let mut other = PlaybackController::new(real(-3));
    other.play();
    other.set_loop_range(Some(range(-10, 5)));
    for _ in 0..2 {
        p.adopt_state_preserving_revisions(&other);
        assert_eq!(
            p.revisions(),
            TransportRevisions {
                seek: 5,
                state: 6,
                loop_range: 2,
                reset: 1
            }
        );
        assert!(p.is_playing());
        assert_eq!(p.playhead(), real(-3));
        assert_eq!(p.loop_mode(), other.loop_mode());
    }
}

#[test]
fn marker_commands_skip_ties_ends_hidden_and_filtered_tracks() {
    use crate::SeekCause;
    use crate::interaction::TimelineCommand::{JumpNextMarker, JumpPrevMarker, SeekEnd, SeekStart};
    use crate::model::{TrackFlags, TrackProperties};
    let mut doc = setup(640);
    for (name, hidden, starts) in [
        ("keep A", false, [5, 30]),
        ("keep B", false, [5, 20]),
        ("skip", false, [7, 19]),
        ("keep hidden", true, [10, 11]),
    ] {
        let track = doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();
        doc.set_track_properties(
            track,
            TrackProperties {
                name: name.into(),
                flags: if hidden {
                    TrackFlags::HIDDEN
                } else {
                    TrackFlags::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        for t in starts {
            doc.add_marker(
                track,
                Marker::new(range(t, t + 1), PayloadId(1), name.into()),
            )
            .unwrap();
        }
    }
    let mut view = session(2);
    view.track_filter.name_query = "keep".into();
    for (cmd, target, cause) in [
        (JumpNextMarker, 5, SeekCause::MarkerJump),
        (JumpNextMarker, 20, SeekCause::MarkerJump),
        (JumpNextMarker, 30, SeekCause::MarkerJump),
        (JumpPrevMarker, 20, SeekCause::MarkerJump),
        (JumpPrevMarker, 5, SeekCause::MarkerJump),
        (SeekStart, 5, SeekCause::RangeStart),
        (SeekEnd, 31, SeekCause::RangeEnd),
    ] {
        let rev = view.playhead_seek_revision();
        let interval = view
            .execute_command(&mut doc, cmd)
            .unwrap()
            .playback_interval
            .unwrap();
        assert!(interval.is_seek());
        assert_eq!(view.transport_revisions().seek, rev + 1);
        assert_eq!(view.playback().playhead(), real(target));
        assert_eq!(view.last_seek_cause(), Some(cause));
    }
}

#[test]
fn content_bounds_use_track_extrema_and_selection_independently_of_work_range() {
    use crate::curve::QuatInterp;
    use crate::model::{DiscreteTrack, QuatTrack, TrackProperties};
    use crate::{BoundsScope, TimeBounds};
    let mut doc = setup(641);
    let mut view = session(1);
    let bounds = |a, b| Some(TimeBounds::new(real(a), real(b)));
    assert_eq!(doc.content_bounds(), None);
    let (curve, [id]) = add_curve(&mut doc, None, [key(1, 1.)]);
    assert_eq!(doc.content_bounds(), bounds(1, 1));
    let lane = clip_track(&mut doc);
    let clip_id = clip(&mut doc, lane, -10, 0);
    let markers = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    doc.set_track_properties(
        markers,
        TrackProperties {
            name: "cues".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let mark = doc
        .add_marker(
            markers,
            Marker::new(range(10, 90), PayloadId(0), "long".into()),
        )
        .unwrap();
    doc.add_marker(
        markers,
        Marker::new(range(50, 50), PayloadId(1), "point".into()),
    )
    .unwrap();
    assert_eq!(doc.content_bounds(), bounds(-10, 90));
    let mut q = QuatTrack::default();
    q.insert_key(Tick(i64::MIN), [0., 0., 0., 1.], QuatInterp::Slerp)
        .unwrap();
    doc.add_track(None, TrackKind::Quat(q)).unwrap();
    let mut d = DiscreteTrack::default();
    d.insert_key(Tick(i64::MAX), PayloadId(2)).unwrap();
    doc.add_track(None, TrackKind::Discrete(d)).unwrap();
    view.track_filter.name_query = "cues".into();
    view.set_work_range(Some(range(20, 40)));
    assert_eq!(view.work_range(), Some(range(20, 40)));
    assert!(!view.loop_enabled());
    assert_eq!(
        view.time_bounds(&doc, BoundsScope::Document).unwrap(),
        bounds(i64::MIN, i64::MAX)
    );
    assert_eq!(
        view.time_bounds(&doc, BoundsScope::Filtered).unwrap(),
        bounds(10, 90)
    );
    assert_eq!(
        view.time_bounds(&doc, BoundsScope::Selection).unwrap(),
        None
    );
    view.selection.keys.push((curve, id));
    assert_eq!(
        view.time_bounds(&doc, BoundsScope::Selection).unwrap(),
        bounds(1, 1)
    );
    view.selection.clips.push(clip_id);
    view.selection.markers.push(mark);
    assert_eq!(
        view.time_bounds(&doc, BoundsScope::Selection).unwrap(),
        bounds(-10, 90)
    );
}
