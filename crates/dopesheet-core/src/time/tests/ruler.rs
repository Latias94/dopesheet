use alloc::vec::Vec;

use super::super::ruler::{RulerLabel, RulerMode, RulerSolver, RulerTick, TickTier};
use super::{
    FLICKS_PER_SECOND, FrameRate, MAX_BPM, MIN_BPM, TempoCurve, TempoMap, TempoPoint, Tick,
    TickReal, TimeSigMap, Timebase,
};
use super::{change, ramp};

fn viewport_marks(
    timebase: &Timebase,
    mode: RulerMode,
    a: i64,
    b: i64,
    width: f32,
) -> Vec<RulerTick> {
    let mut marks = Vec::new();
    RulerSolver
        .solve(
            timebase,
            mode,
            Tick(a).into(),
            Tick(b).into(),
            width,
            &mut marks,
        )
        .unwrap();
    marks
}

#[test]
fn small_medium_and_big_strengths_transition_continuously() {
    let timebase = Timebase::default();
    let end = timebase
        .frame_rate
        .frame_to_tick(100, FLICKS_PER_SECOND)
        .unwrap()
        .0;
    let marks_before = viewport_marks(&timebase, RulerMode::Frames, 0, end, 799.99);
    let marks_after = viewport_marks(&timebase, RulerMode::Frames, 0, end, 800.01);
    for frame in [2, 4, 8] {
        let find = |marks: &[RulerTick]| {
            *marks
                .iter()
                .find(|mark| mark.label == RulerLabel::Frames(frame))
                .unwrap()
        };
        let left = find(&marks_before);
        let right = find(&marks_after);
        assert!((left.line_strength - right.line_strength).abs() < 1e-5);
        assert!((left.label_alpha - right.label_alpha).abs() < 1e-5);
    }
    let marks = viewport_marks(&timebase, RulerMode::Frames, 0, end, 1200.0);
    for tier in [TickTier::Small, TickTier::Medium, TickTier::Big] {
        assert!(marks.iter().any(|mark| mark.tier == tier));
    }

    // Seconds mode uses a smooth 5/2 decimal ladder so whole seconds are labeled on a 10s span.
    let sec_marks = viewport_marks(
        &timebase,
        RulerMode::Seconds,
        0,
        10 * FLICKS_PER_SECOND,
        900.0,
    );
    let labeled_secs = sec_marks.iter().filter(|m| m.label_alpha > 0.25).count();
    assert!(
        labeled_secs >= 8,
        "expected labeled seconds ticks, got {labeled_secs}"
    );
}

#[test]
fn musical_grid_matches_tempo_and_meter_changes() {
    let tempo_map = TempoMap::try_new(
        FLICKS_PER_SECOND,
        alloc::vec![
            TempoPoint {
                beat: 0.0,
                bpm: 120.0,
                curve: TempoCurve::Constant
            },
            TempoPoint {
                beat: 1.125,
                bpm: 210.0,
                curve: TempoCurve::LinearRamp
            },
            TempoPoint {
                beat: 4.5,
                bpm: 230.0,
                curve: TempoCurve::Constant
            },
        ],
    )
    .unwrap();
    let timebase = Timebase {
        tempo_map,
        time_sig_map: TimeSigMap::try_new(alloc::vec![
            change(0, 6, 8, &[3, 3]),
            change(2, 7, 8, &[2, 2, 3])
        ])
        .unwrap(),
        ..Timebase::default()
    };
    let end = timebase
        .tempo_map
        .beat_to_tick_real(10.0)
        .unwrap()
        .round_tick()
        .unwrap()
        .0;
    let marks = viewport_marks(&timebase, RulerMode::Musical, 0, end, 1000.0);
    assert!(marks.len() > 20);
    assert!(
        marks
            .iter()
            .any(|mark| mark.label == (RulerLabel::Musical { bar: 2, beat: 0.0 }))
    );
    assert!(marks.windows(2).all(|pair| pair[0].tick < pair[1].tick));
    for mark in marks {
        let RulerLabel::Musical { bar, beat } = mark.label else {
            panic!("expected a musical label")
        };
        let quarter_note = timebase.time_sig_map.bar_beat_to_beat(bar, beat).unwrap();
        assert_eq!(
            mark.tick,
            timebase
                .tempo_map
                .beat_to_tick_real(quarter_note)
                .unwrap()
                .round_tick()
                .unwrap()
        );
        assert_eq!(beat * 16.0, libm::round(beat * 16.0));
    }
}

#[test]
fn ruler_uses_local_pixels_and_integer_grid_indices_at_large_positions() {
    let default = Timebase::default();
    let marks = viewport_marks(
        &default,
        RulerMode::Seconds,
        i64::MAX - 1000,
        i64::MAX,
        800.0,
    );
    assert!(marks.len() > 5);
    assert!(marks.iter().all(|mark| (0.0..=800.0).contains(&mark.x_px)));
    let timebase = Timebase {
        ticks_per_second: 1,
        tempo_map: TempoMap::try_new(
            1,
            alloc::vec![TempoPoint {
                beat: 0.0,
                bpm: 60.0,
                curve: TempoCurve::Constant
            }],
        )
        .unwrap(),
        ..Timebase::default()
    };
    let start = 1_i64 << 53;
    let marks = viewport_marks(&timebase, RulerMode::Musical, start, start + 128, 1600.0);
    assert!(marks.len() > 10);
    assert!(
        marks
            .windows(2)
            .all(|pair| pair[0].tick < pair[1].tick && pair[0].x_px < pair[1].x_px)
    );
    let tiny = viewport_marks(
        &timebase,
        RulerMode::Musical,
        -start,
        start,
        f32::from_bits(1),
    );
    assert_eq!(tiny.len(), 1);
    assert_eq!(tiny[0].tick, Tick::ZERO);
}

#[test]
fn ruler_reuses_output_capacity_across_modes() {
    let timebase = Timebase {
        frame_rate: FrameRate::NTSC_59_94,
        tempo_map: ramp(MIN_BPM, MAX_BPM, 4.0),
        time_sig_map: TimeSigMap::try_new(alloc::vec![
            change(-2, 6, 8, &[3, 3]),
            change(1, 7, 8, &[2, 2, 3])
        ])
        .unwrap(),
        ..Timebase::default()
    };
    let start = TickReal::from(Tick(-FLICKS_PER_SECOND));
    let end = TickReal::from(Tick(10 * FLICKS_PER_SECOND));
    let width = 1280.0;
    let mut marks = Vec::new();
    RulerSolver
        .solve(&timebase, RulerMode::Frames, start, end, width, &mut marks)
        .unwrap();
    let measurement = allocation_counter::measure(|| {
        for _ in 0..4 {
            for mode in [
                RulerMode::Seconds,
                RulerMode::Frames,
                RulerMode::Smpte { drop_frame: true },
                RulerMode::Musical,
            ] {
                RulerSolver
                    .solve(&timebase, mode, start, end, width, &mut marks)
                    .unwrap();
                assert_ne!(marks, []);
                assert!(marks.len() <= 161);
                assert!(marks.iter().all(|mark| (0.0..=width).contains(&mark.x_px)));
            }
        }
    });
    assert_eq!(measurement.count_total, 0);
    assert_eq!(measurement.bytes_total, 0);
    assert!(
        RulerSolver
            .solve(
                &Timebase::default(),
                RulerMode::Smpte { drop_frame: true },
                start,
                end,
                width,
                &mut marks
            )
            .is_err()
    );
}
