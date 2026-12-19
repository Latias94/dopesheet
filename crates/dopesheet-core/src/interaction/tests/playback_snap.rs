use proptest::prelude::*;

use crate::eval::{TraversalMode, sample_events_interval};
use crate::model::{Marker, MarkerTrack};
use crate::time::{TempoCurve, TempoMap, TempoPoint, Timebase};
use crate::view::SnapTargetKind;

use super::super::{
    LoopMode, PlayState, PlaybackController, SnapConfig, SnapContext, SnapEngine, SnapExclusions,
};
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
    let mut play = PlaybackController {
        loop_mode: LoopMode::Range(range(0, 10)),
        ..PlaybackController::default()
    };
    assert!(!play.step(real(50)).include_start_closed);
    assert_eq!(play.playhead, TickReal::ZERO);
    play.state = PlayState::Playing;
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
    assert_eq!(play.playhead, TickReal::ZERO);
    sample_events_interval(&doc, &[track], lap, &mut hits).unwrap();
    assert_eq!(
        hits.iter().map(marker_id).collect::<Vec<_>>(),
        [middle, zero, middle, zero]
    );
    play.speed = -1.0;
    let reverse = play.step(real(20));
    assert_eq!(reverse.delta, real(-20));
    assert_eq!(play.playhead, TickReal::ZERO);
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
    assert_eq!(play.playhead, frame_to_tick(-123_456_788).into());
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
        assert_eq!(play.playhead, real(expected));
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
        let mut play = PlaybackController {
            state: PlayState::Playing,
            speed,
            loop_mode: LoopMode::Range(window),
            ..PlaybackController::new(real(start))
        };
        let interval = play.step(real(20));
        assert_eq!(interval.delta, real(if speed < 0.0 { -20 } else { 20 }));
        assert!(interval.start.checked_add(interval.delta).is_some());
        assert_eq!(play.playhead, real(expected));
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
        let mut play = PlaybackController { state: PlayState::Playing, speed, loop_mode: LoopMode::Range(window), ..PlaybackController::new(start) };
        let interval = play.step(real(dt));
        let delta = real(dt).checked_mul_f64(speed).unwrap();
        prop_assert_eq!(interval.start, start);
        prop_assert_eq!(interval.delta, delta);
        prop_assert!(interval.include_start_closed);
        prop_assert_eq!(play.playhead, TickReal(origin.0 + (start.0 - origin.0 + delta.0).rem_euclid(period_real.0)));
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
    assert_eq!(view.playback.playhead, exact);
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
    assert_eq!(view.playback.playhead, real(103));
    view.handle_input(&mut doc, up((103., 10.))).unwrap();
    assert_eq!(view.playback.playhead, exact);

    add_curve(&mut doc, None, [key(150, 0.), key(160, 0.)]);
    view.profile.snap_policy.tie_break = SnapTieBreak::DragDirection;
    view.snap_config.snap_musical_grid = false;
    view.handle_input(&mut doc, down((130., 10.), Modifiers::default()))
        .unwrap();
    view.handle_input(&mut doc, motion((155., 10.))).unwrap();
    assert_eq!(view.playback.playhead, real(160));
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
