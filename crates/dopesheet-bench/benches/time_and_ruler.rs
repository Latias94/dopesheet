//! Criterion benchmarks for canonical time math, SMPTE drop-frame, variable `TempoMap`,
//! `TimeSigMap`, and 3-tier adaptive `RulerSolver`.

#![forbid(unsafe_code)]

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use dopesheet::time::ruler::{RulerMode, RulerSolver};
use dopesheet::time::{FLICKS_PER_SECOND, FrameRate, Tick, TickReal};
use dopesheet_bench::{SEC, build_musical_timebase, build_tempo_map, build_time_sig_map};

fn bench_time_arithmetic(c: &mut Criterion) {
    let mut group = c.benchmark_group("time/arithmetic");

    group.bench_function("step_seconds_looping_60hz", |b| {
        let mut playback = dopesheet::interaction::PlaybackController::default();
        playback.set_loop_range(Some(
            dopesheet::TickRange::try_new(Tick::ZERO, Tick(5 * SEC)).unwrap(),
        ));
        playback.play();
        b.iter(|| {
            let interval = playback.step_seconds(black_box(1. / 60.), SEC).unwrap();
            black_box((interval, playback.playhead()))
        });
    });
    group.bench_function("tick_real_ratio_wide_span", |b| {
        let mut cursor = TickReal::from_tick(Tick(i64::MAX / 2));
        b.iter(|| {
            cursor = TickReal(cursor.raw_q64_64().wrapping_add(1 << 48));
            black_box(cursor.ratio_in_span(black_box(Tick::MIN), black_box(Tick::MAX)))
        });
    });

    group.bench_function("frame_smpte_2997df_roundtrip", |b| {
        let rate = FrameRate::NTSC_29_97;
        let mut frame = 1_078_920_i64; // ~10 hours NTSC 29.97 DF
        b.iter(|| {
            frame += 1;
            let tick = rate
                .frame_to_tick(black_box(frame), FLICKS_PER_SECOND)
                .unwrap();
            let decoded_frame = rate.tick_to_frame_nearest(tick, FLICKS_PER_SECOND).unwrap();
            let smpte = rate.to_smpte(decoded_frame, true).unwrap();
            black_box(rate.from_smpte(smpte).unwrap())
        });
    });

    group.finish();
}

fn bench_tempo_and_meter_maps(c: &mut Criterion) {
    let mut group = c.benchmark_group("time/tempo_map");

    for segments in [10_usize, 100, 1_000] {
        let constant_map = build_tempo_map(segments, false);
        let ramp_map = build_tempo_map(segments, true);
        let max_beat = (segments as f64) * 4.0;

        group.bench_with_input(
            BenchmarkId::new("constant_beat_tick_roundtrip", segments),
            &constant_map,
            |b, map| {
                let mut beat = 0.0_f64;
                b.iter(|| {
                    beat = (beat + 1.37) % max_beat;
                    let tick = map.beat_to_tick_real(black_box(beat)).unwrap();
                    black_box(map.tick_real_to_beat(tick).unwrap())
                });
            },
        );

        group.bench_with_input(
            BenchmarkId::new("linear_ramp_beat_tick_roundtrip", segments),
            &ramp_map,
            |b, map| {
                let mut beat = 0.0_f64;
                b.iter(|| {
                    beat = (beat + 1.37) % max_beat;
                    let tick = map.beat_to_tick_real(black_box(beat)).unwrap();
                    black_box(map.tick_real_to_beat(tick).unwrap())
                });
            },
        );

        group.bench_with_input(
            BenchmarkId::new("linear_ramp_snap_16th", segments),
            &ramp_map,
            |b, map| {
                let mut tick = TickReal::ZERO;
                let step = TickReal::from_tick(Tick(SEC / 17));
                b.iter(|| {
                    tick = tick.checked_add(step).unwrap_or(TickReal::ZERO);
                    black_box(map.snap_musical_tick(black_box(tick), 0.25).unwrap())
                });
            },
        );
    }
    group.finish();

    let mut meter_group = c.benchmark_group("time/time_sig_map");
    for changes in [8_usize, 64, 512] {
        let map = build_time_sig_map(changes);
        let max_beat = (changes as f64) * 14.0;
        meter_group.bench_with_input(
            BenchmarkId::new("beat_bar_roundtrip", changes),
            &map,
            |b, map| {
                let mut beat = 0.0_f64;
                b.iter(|| {
                    beat = (beat + 2.75) % max_beat;
                    let (bar, in_bar) = map.beat_to_bar_beat(black_box(beat)).unwrap();
                    black_box(map.bar_beat_to_beat(bar, in_bar).unwrap())
                });
            },
        );
    }
    meter_group.finish();
}

fn bench_ruler_solver(c: &mut Criterion) {
    let mut group = c.benchmark_group("time/ruler_solver_1440px");
    let timebase = build_musical_timebase(100, 32);
    let solver = RulerSolver;

    for (label, mode) in [
        ("seconds", RulerMode::Seconds),
        ("frames", RulerMode::Frames),
        ("smpte_2997df", RulerMode::Smpte { drop_frame: true }),
        ("musical_variable_ramp", RulerMode::Musical),
    ] {
        let mut out = Vec::with_capacity(512);
        // Pre-warm buffer capacity
        solver
            .solve(
                &timebase,
                mode,
                TickReal::ZERO,
                Tick(10 * SEC).into(),
                1440.0,
                &mut out,
            )
            .unwrap();
        group.throughput(Throughput::Elements(out.len() as u64));
        group.bench_function(label, |b| {
            let mut offset = 0_i64;
            b.iter(|| {
                offset = (offset + SEC / 60) % (30 * SEC);
                let start = TickReal::from_tick(Tick(offset));
                let end = TickReal::from_tick(Tick(offset + 10 * SEC));
                solver
                    .solve(&timebase, mode, start, end, 1440.0, &mut out)
                    .unwrap();
                black_box(out.len())
            });
        });
    }
    group.finish();
}

criterion_group!(
    benches,
    bench_time_arithmetic,
    bench_tempo_and_meter_maps,
    bench_ruler_solver
);
criterion_main!(benches);
