#![allow(
    clippy::float_cmp,
    reason = "Some ratios and boundaries are exactly representable"
)]

use alloc::vec;
use proptest::prelude::*;

use super::*;

#[cfg(feature = "edit")]
mod ruler;

#[test]
fn ranges_are_half_open_and_overflow_checked() {
    assert!(TickRange::try_new(Tick::ZERO, Tick(-1)).is_err());
    assert!(TickRange::try_new(Tick::MAX, Tick(1)).is_err());
    let a = TickRange::try_new(Tick(-2), Tick(5)).unwrap();
    let b = TickRange::try_new(Tick(1), Tick(3)).unwrap();
    let touching = TickRange::try_new(Tick(3), Tick(2)).unwrap();
    let empty = TickRange::try_new(Tick(0), Tick(0)).unwrap();
    assert!(a.contains(a.start()));
    assert!(!a.contains(a.end()));
    assert!(a.overlaps(b));
    assert!(!a.overlaps(touching));
    assert!(!a.overlaps(empty));
    assert_eq!(
        a.intersection(b),
        Some(TickRange::try_new(Tick(1), Tick(2)).unwrap())
    );
    assert_eq!(a.intersection(touching), None);
    assert_eq!(
        a.union(touching),
        Some(TickRange::try_new(Tick(-2), Tick(7)).unwrap())
    );
    assert_eq!(a.union(empty), Some(a));
    assert_eq!(a.union(TickRange::try_new(Tick(4), Tick(1)).unwrap()), None);
    assert_eq!(
        a.checked_add(Tick(3)).unwrap().checked_sub(Tick(3)),
        Some(a)
    );
    let wide = TickRange::try_new(Tick::MIN, Tick::MAX).unwrap();
    assert_eq!(
        wide.union(TickRange::try_new(Tick(-1), Tick(2)).unwrap()),
        None
    );
    assert_eq!(wide.checked_sub(Tick(1)), None);
    assert_eq!(b.checked_add(Tick(i64::MAX - 2)), None);
}

#[test]
fn wide_span_has_exact_midpoint() {
    let midpoint = TickReal(-(1_i128 << 63));
    assert_eq!(midpoint.ratio_in_span(Tick::MIN, Tick::MAX), 0.5);
    assert_eq!(midpoint.ratio_in_span(Tick::MAX, Tick::MIN), 0.5);
    assert_eq!(
        TickReal::from(Tick::MAX).ratio_in_span(Tick::MIN, Tick::MAX),
        1.0
    );
    let near_edge = TickReal::from(Tick::MIN)
        .checked_add(TickReal(1_i128 << 62))
        .unwrap();
    assert_eq!(near_edge.ratio_in_span(Tick::MIN, Tick(i64::MIN + 1)), 0.25);
    assert_eq!(
        Tick::MIN.diff_signed_u128(Tick::MAX),
        (true, u128::from(u64::MAX))
    );
    let period = Tick::MAX.diff_i128(Tick::MIN);
    assert_eq!(Tick::MIN.div_rem_euclid(Tick::MAX, period), Some((-1, 0)));
    assert_eq!(
        Tick(i64::MIN + 1).div_rem_euclid(Tick::MAX, period),
        Some((-1, 1))
    );
    assert_eq!(
        TickReal(i128::MIN).diff_signed_u128(TickReal(i128::MAX)),
        (true, u128::MAX)
    );
    assert_eq!(
        TickReal(i128::MIN).div_rem_euclid(TickReal(i128::MAX), 1_u128 << 127),
        Some((-2, 1))
    );
}

#[test]
fn fixed_point_rounds_at_both_limits() {
    for (input, floor, ceil, nearest) in [
        (-1.5, -2, -1, -2),
        (-1.25, -2, -1, -1),
        (-0.5, -1, 0, -1),
        (0.5, 0, 1, 1),
        (0.75, 0, 1, 1),
        (2.0, 2, 2, 2),
    ] {
        let value = TickReal::try_from_f64(input).unwrap();
        assert_eq!(value.to_f64(), input);
        assert_eq!(value.floor_tick(), Tick(floor));
        assert_eq!(value.ceil_tick(), Some(Tick(ceil)));
        assert_eq!(value.round_tick(), Some(Tick(nearest)));
    }
    assert_eq!(TickReal(i128::MAX).ceil_tick(), None);
    assert_eq!(TickReal(i128::MAX).round_tick(), None);
    assert_eq!(TickReal(i128::MIN).round_tick(), Some(Tick::MIN));
    assert!(TickReal::try_from_f64(-(i64::MIN as f64)).is_err());
    assert!(TickReal::try_from_f64(f64::NAN).is_err());
    assert_eq!(TickReal(i128::MAX).checked_add(TickReal(1)), None);
    assert_eq!(TickReal(i128::MIN).checked_sub(TickReal(1)), None);
}

#[test]
fn multiplication_keeps_fraction_at_large_offsets() {
    let value = TickReal::from_tick(Tick(1 << 61));
    let factor = TickReal::try_from_f64(1.5).unwrap();
    let expected = TickReal::from_tick(Tick(3 << 60));
    assert_eq!(value.checked_mul_tick_real(factor), Some(expected));
    assert_eq!(value.checked_mul_f64(1.5), Some(expected));
    assert_eq!(
        TickReal(i128::MIN).checked_mul_f64(1.0),
        Some(TickReal(i128::MIN))
    );
    assert_eq!(TickReal(i128::MIN).checked_mul_f64(-1.0), None);
    assert_eq!(TickReal(i128::MAX).checked_mul_tick_real(factor), None);
    assert_eq!(
        TickReal(1).checked_mul_f64(2.0_f64.powi(100)),
        Some(TickReal(1_i128 << 100))
    );
    assert_eq!(
        TickReal(1_i128 << 126).checked_mul_f64(2.0_f64.powi(-100)),
        Some(TickReal(1_i128 << 26))
    );
    assert_eq!(
        TickReal(i128::MAX).checked_mul_f64(f64::from_bits(1)),
        Some(TickReal::ZERO)
    );
    assert_eq!(TickReal(1).checked_mul_f64(f64::INFINITY), None);
    assert_eq!(TickReal(-1).checked_mul_f64(0.5), Some(TickReal(-1)));
    let almost_two = TickReal((2_i128 << 64) - 1);
    assert_eq!(
        almost_two.checked_mul_tick_real(almost_two),
        Some(TickReal((4_i128 << 64) - 4))
    );
}

#[test]
fn frame_conversion_is_origin_anchored() {
    for (rate, frames, ticks) in [
        (
            FrameRate::try_new(165, 1).unwrap(),
            165_000_000,
            705_600_000_000_000,
        ),
        (
            FrameRate::try_new(384_000, 1).unwrap(),
            384_000_000_000,
            705_600_000_000_000,
        ),
        (
            FrameRate::try_new(48_000_000, 1001).unwrap(),
            48_000_000,
            706_305_600_000,
        ),
        (FrameRate::NTSC_23_976, 1, 29_429_400),
        (FrameRate::NTSC_29_97, 1, 23_543_520),
        (FrameRate::NTSC_59_94, 1, 11_771_760),
    ] {
        for sign in [-1, 1] {
            let tick = Tick(ticks * sign);
            let frames = frames * sign;
            assert_eq!(rate.frame_to_tick(frames, FLICKS_PER_SECOND), Ok(tick));
            assert_eq!(
                rate.tick_to_frame_nearest(tick, FLICKS_PER_SECOND),
                Ok(frames)
            );
            assert_eq!(
                rate.tick_to_frame_floor(tick, FLICKS_PER_SECOND),
                Ok(frames)
            );
            assert_eq!(rate.tick_to_frame_ceil(tick, FLICKS_PER_SECOND), Ok(frames));
        }
    }
    let fps = FrameRate::try_new(165, 1).unwrap();
    assert_eq!(fps.frame_to_tick(1, FLICKS_PER_SECOND), Ok(Tick(4_276_364)));
    assert_eq!(fps.tick_to_frame_floor(Tick(-1), FLICKS_PER_SECOND), Ok(-1));
    assert_eq!(fps.tick_to_frame_ceil(Tick(-1), FLICKS_PER_SECOND), Ok(0));
    let fps = FrameRate::try_new(2, 1).unwrap();
    assert_eq!(fps.frame_to_tick(-1, 1), Ok(Tick(-1)));
    assert!(fps.frame_to_tick(1, 0).is_err());
    assert!(fps.tick_to_frame_ceil(Tick::MAX, 1).is_err());
}

#[test]
fn ntsc_rolls_over_at_ten_minutes() {
    for (rate, frames_in_ten_minutes, nominal, dropped) in [
        (FrameRate::NTSC_29_97, 17_982, 30, 2),
        (FrameRate::NTSC_59_94, 35_964, 60, 4),
    ] {
        let code = rate.to_smpte(frames_in_ten_minutes - 1, true).unwrap();
        assert_eq!(
            (code.minutes, code.seconds, code.frames),
            (9, 59, nominal - 1)
        );
        let code = rate.to_smpte(frames_in_ten_minutes, true).unwrap();
        assert_eq!((code.minutes, code.seconds, code.frames), (10, 0, 0));
        assert_eq!(rate.from_smpte(code).unwrap(), frames_in_ten_minutes);
        let minute = rate.to_smpte(i64::from(nominal) * 60, true).unwrap();
        assert_eq!(
            (minute.minutes, minute.seconds, minute.frames),
            (1, 0, dropped)
        );
        for frames in 0..dropped {
            assert!(rate.from_smpte(SmpteTimecode { frames, ..minute }).is_err());
        }
        let hour = rate.to_smpte(6 * frames_in_ten_minutes, true).unwrap();
        assert_eq!(
            (hour.hours, hour.minutes, hour.seconds, hour.frames),
            (1, 0, 0, 0)
        );
        for frame in [i64::MIN, i64::MAX, -1, 0, 1] {
            assert_eq!(
                rate.from_smpte(rate.to_smpte(frame, true).unwrap()),
                Ok(frame)
            );
        }
    }
    assert_eq!(
        FrameRate::try_new(60_000, 2002).unwrap(),
        FrameRate::NTSC_29_97
    );
    assert!(FrameRate::FPS_30.to_smpte(0, true).is_err());
    assert!(FrameRate::try_new(0, 1).is_err());
}

fn ramp(bpm0: f64, bpm1: f64, span: f64) -> TempoMap {
    TempoMap::try_new(
        FLICKS_PER_SECOND,
        vec![
            TempoPoint {
                beat: 0.0,
                bpm: bpm0,
                curve: TempoCurve::LinearRamp,
            },
            TempoPoint {
                beat: span,
                bpm: bpm1,
                curve: TempoCurve::Constant,
            },
        ],
    )
    .unwrap()
}

#[test]
fn tempo_ramps_agree_with_analytic_integral_and_keep_bpm_positive() {
    for (bpm0, bpm1) in [(MIN_BPM, MAX_BPM), (MAX_BPM, MIN_BPM)] {
        let tempo = ramp(bpm0, bpm1, 16.0);
        let last = tempo.beat_to_tick_real(16.0).unwrap();
        let expected = 60.0 * 16.0 / (bpm1 - bpm0) * libm::log(bpm1 / bpm0);
        assert!((last.to_f64() / FLICKS_PER_SECOND as f64 - expected).abs() < 1e-13);
        assert_eq!(tempo.bpm_at_beat(-1.0), bpm0);
        assert_eq!(tempo.bpm_at_beat(17.0), bpm1);
        assert_eq!(tempo.bpm_at_tick(last), bpm1);
        assert_eq!(tempo.tick_real_to_beat(last).unwrap(), 16.0);
        let mut previous = tempo.beat_to_tick_real(-1.0).unwrap();
        for i in 0..=2048 {
            let beat = f64::from(i) / 128.0;
            let tick = tempo.beat_to_tick_real(beat).unwrap();
            assert!(tick > previous);
            assert!((tempo.tick_real_to_beat(tick).unwrap() - beat).abs() < 1e-9);
            assert!((tempo.bpm_at_tick(tick) / tempo.bpm_at_beat(beat) - 1.0).abs() < 1e-11);
            previous = tick;
        }
        for beat in [-2.0, 16.0_f64.next_down(), 18.0] {
            let tick = tempo.beat_to_tick_real(beat).unwrap();
            assert!((tempo.tick_real_to_beat(tick).unwrap() - beat).abs() < 1e-9);
        }
    }
}

#[test]
fn tempo_queries_keep_fractional_time_after_wide_prefix() {
    let tempo = TempoMap::try_new(
        64,
        vec![
            TempoPoint {
                beat: 0.0,
                bpm: 60.0,
                curve: TempoCurve::Constant,
            },
            TempoPoint {
                beat: 2.0_f64.powi(54),
                bpm: 30_720.0,
                curve: TempoCurve::Constant,
            },
            TempoPoint {
                beat: 2.0_f64.powi(54) + 16.0,
                bpm: 120.0,
                curve: TempoCurve::Constant,
            },
        ],
    )
    .unwrap();
    let middle = tempo.beat_to_tick_real(tempo.points()[1].beat).unwrap();
    let end = tempo.beat_to_tick_real(tempo.points()[2].beat).unwrap();
    assert_eq!(middle, TickReal::from(Tick(1_i64 << 60)));
    assert_eq!(
        end.checked_sub(middle),
        Some(TickReal::try_from_f64(2.0).unwrap())
    );
    let tick = middle
        .checked_add(TickReal::try_from_f64(0.5).unwrap())
        .unwrap();
    assert_eq!(
        tempo.tick_real_to_beat(tick).unwrap(),
        tempo.points()[1].beat + 4.0
    );
    assert_eq!(
        tempo.bpm_at_tick(end.checked_sub(TickReal(1)).unwrap()),
        30_720.0
    );
}

#[test]
fn musical_snap_compares_projected_tick_distances() {
    let rising = ramp(MIN_BPM, MAX_BPM, 1.0);
    let candidate = rising.beat_to_tick_real(0.1).unwrap();
    assert_eq!(
        rising.snap_musical_tick(candidate, 1.0),
        rising.beat_to_tick_real(1.0)
    );
    let falling = ramp(MAX_BPM, MIN_BPM, 1.0);
    let candidate = falling.beat_to_tick_real(0.9).unwrap();
    assert_eq!(
        falling.snap_musical_tick(candidate, 1.0),
        Ok(TickReal::ZERO)
    );
    assert!(falling.snap_musical_tick(candidate, 0.0).is_err());
}

#[test]
fn tempo_rejects_invalid_or_unrepresentable_segments() {
    let point = TempoPoint {
        beat: 0.0,
        bpm: 120.0,
        curve: TempoCurve::LinearRamp,
    };
    assert!(TempoMap::try_new(0, vec![point]).is_err());
    assert!(TempoMap::try_new(1, vec![]).is_err());
    assert!(TempoMap::try_new(1, vec![point, point]).is_err());
    assert!(
        TempoMap::try_new(
            1,
            vec![TempoPoint {
                bpm: f64::NAN,
                ..point
            }]
        )
        .is_err()
    );
    for beat in [f64::INFINITY, f64::MAX, f64::from_bits(1)] {
        assert!(TempoMap::try_new(1, vec![point, TempoPoint { beat, ..point }]).is_err());
    }
}

fn change(bar: i64, numerator: u16, denominator: u16, grouping: &[u8]) -> TimeSigChange {
    TimeSigChange {
        bar,
        numerator,
        denominator,
        beat_grouping: if grouping.is_empty() {
            None
        } else {
            Some(SmallGrouping::try_new(grouping).unwrap())
        },
    }
}

#[test]
fn meter_anchors_negative_bars_and_counts_quarter_notes() {
    let map = TimeSigMap::try_new(vec![
        change(-2, 7, 8, &[2, 2, 3]),
        change(-1, 6, 8, &[3, 3]),
        change(2, 3, 4, &[]),
    ])
    .unwrap();
    assert_eq!(map.bar_beat_to_beat(-2, 0.0), Ok(-6.5));
    assert_eq!(map.bar_beat_to_beat(0, 0.0), Ok(0.0));
    assert_eq!(map.beat_to_bar_beat(-6.75), Ok((-3, 3.25)));
    assert_eq!(map.beat_to_bar_beat(-6.5), Ok((-2, 0.0)));
    assert_eq!(map.beat_to_bar_beat(-0.25), Ok((-1, 2.75)));
    assert_eq!(map.beat_to_bar_beat(6.0), Ok((2, 0.0)));
    assert_eq!(
        map.changes()[0].beat_grouping.unwrap().as_slice(),
        &[2, 2, 3]
    );
    assert!(map.bar_beat_to_beat(-1, 3.0).is_err());
    assert!(map.beat_to_bar_beat(f64::MAX).is_err());
    assert!(TimeSigMap::try_new(vec![change(0, 4, 0, &[])]).is_err());
    assert!(TimeSigMap::try_new(vec![change(0, 4, 4, &[2, 3])]).is_err());
    assert!(TimeSigMap::try_new(vec![change(0, 4, 4, &[]), change(0, 3, 4, &[])]).is_err());
}

#[test]
fn meter_preserves_rational_boundaries() {
    let map = TimeSigMap::try_new(vec![
        change(-1, 1, 3, &[]),
        change(1, 1, 5, &[]),
        change(2, 3, 7, &[]),
    ])
    .unwrap();
    assert_eq!(map.bar_beat_to_beat(2, 0.0), Ok(32.0 / 15.0));
    for bar in -10..=10 {
        let beat = map.bar_beat_to_beat(bar, 0.0).unwrap();
        assert_eq!(
            map.beat_to_bar_beat(beat),
            Ok((bar, 0.0)),
            "bar {bar}: {beat}"
        );
    }
    let wide = TimeSigMap::default();
    assert_eq!(
        wide.beat_to_bar_beat(-2.0_f64.powi(65)),
        Ok((i64::MIN, 0.0))
    );
    assert!(wide.beat_to_bar_beat(2.0_f64.powi(65)).is_err());
}

#[cfg(feature = "serde")]
#[test]
fn serde_validates_definitions_and_rebuilds_prefixes() {
    let tempo = ramp(MIN_BPM, MAX_BPM, 16.0);
    let json = serde_json::to_string(&tempo).unwrap();
    assert!(!json.contains("segments"));
    assert_eq!(serde_json::from_str::<TempoMap>(&json).unwrap(), tempo);
    assert!(
        serde_json::from_str::<TempoMap>(
            r#"{"ticks_per_second":1,"points":[{"beat":0,"bpm":0,"curve":"Constant"}]}"#
        )
        .is_err()
    );
    let meter =
        TimeSigMap::try_new(vec![change(-2, 7, 8, &[2, 2, 3]), change(1, 6, 8, &[3, 3])]).unwrap();
    let json = serde_json::to_string(&meter).unwrap();
    assert!(!json.contains("start_beats"));
    assert_eq!(serde_json::from_str::<TimeSigMap>(&json).unwrap(), meter);
    let legacy = serde_json::from_str::<TimeSigMap>(
        r#"{"changes":[{"bar":0,"numerator":4,"denominator":4}]}"#,
    )
    .unwrap();
    assert_eq!(legacy, TimeSigMap::default());
    assert!(
        serde_json::from_str::<TimeSigMap>(
            r#"{"changes":[{"bar":0,"numerator":6,"denominator":8,"beat_grouping":[1,3]}]}"#
        )
        .is_err()
    );
    assert!(serde_json::from_str::<SmallGrouping>("[1,1,1,1,1,1,1,1,1]").is_err());
    assert!(serde_json::from_str::<TickRange>(r#"{"start":0,"duration":-1}"#).is_err());
    assert!(serde_json::from_str::<FrameRate>(r#"{"num":24,"den":0}"#).is_err());
    assert_eq!(
        serde_json::from_str::<FrameRate>(r#"{"num":60000,"den":2002}"#).unwrap(),
        FrameRate::NTSC_29_97
    );
}

proptest! {
    #[test]
    fn span_ratio_survives_large_translations(a: i64, b: i64) {
        let start = Tick(a.min(b));
        let end = Tick(a.max(b));
        prop_assume!(start < end);
        let midpoint = TickReal((i128::from(a) + i128::from(b)) << 63);
        prop_assert_eq!(midpoint.ratio_in_span(start, end), 0.5);
        prop_assert_eq!(midpoint.ratio_in_span(end, start), 0.5);
    }

    #[test]
    fn fixed_point_multiplication_matches_exact_fraction(raw: i128, eighths in -16_i128..=16) {
        // Divide into integer eighths first so the independent reference never widens a product.
        let whole = (raw / 8).checked_mul(eighths);
        let fractional = (raw % 8) * eighths;
        let offset = (fractional + fractional.signum() * 4) / 8;
        let expected = whole.and_then(|value| value.checked_add(offset)).map(TickReal);
        let multiplier = TickReal(eighths << 61);
        prop_assert_eq!(TickReal(raw).checked_mul_tick_real(multiplier), expected);
        prop_assert_eq!(TickReal(raw).checked_mul_f64(eighths as f64 / 8.0), expected);
    }

    #[test]
    fn frame_and_smpte_round_trip(frame in -1_000_000_000_000_i64..=1_000_000_000_000, fast: bool) {
        let rate = if fast { FrameRate::NTSC_59_94 } else { FrameRate::NTSC_29_97 };
        let code = rate.to_smpte(frame, true).unwrap();
        prop_assert_eq!(rate.from_smpte(code), Ok(frame));
        let fps = FrameRate::try_new(165, 1).unwrap();
        let tick = fps.frame_to_tick(frame, FLICKS_PER_SECOND).unwrap();
        prop_assert_eq!(fps.tick_to_frame_nearest(tick, FLICKS_PER_SECOND), Ok(frame));
    }

    #[test]
    fn tempo_round_trip_crosses_all_log_branches(
        relative in prop_oneof![
            -0.250_001..-0.249_999, -1.01e-6..-0.99e-6, 0.99e-6..1.01e-6, 0.249_999..0.250_001, -0.9..10.0,
        ],
        beat in 0.0..32.0,
    ) {
        let tempo = ramp(100.0, 100.0 * (1.0 + relative), 32.0);
        for beat in [beat, 32.0_f64.next_down()] {
            let tick = tempo.beat_to_tick_real(beat).unwrap();
            let recovered = tempo.tick_real_to_beat(tick).unwrap();
            prop_assert!((beat - recovered).abs() < 1e-9, "{beat} -> {recovered}, BPM delta {relative}");
        }
    }

    #[test]
    fn negative_and_positive_rational_meter_round_trip(bar in -10_000_i64..10_000, phase in 0.001..0.749) {
        let map = TimeSigMap::try_new(vec![change(-8, 7, 8, &[]), change(-3, 1, 5, &[]), change(2, 7, 12, &[])]).unwrap();
        let beat = map.bar_beat_to_beat(bar, phase).unwrap();
        let (found_bar, found_phase) = map.beat_to_bar_beat(beat).unwrap();
        prop_assert_eq!(found_bar, bar);
        prop_assert!((phase - found_phase).abs() < 1e-10);
    }
}
