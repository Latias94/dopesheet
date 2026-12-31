//! Criterion benchmarks for monotonic Bezier math, RTSAFE inversion, `AutoClamped` vs
//! `AutoSmoothC2` (`ContinuousAccel`) tangent solvers, breakdown subdivision, and Quat/Euler manifolds.

#![forbid(unsafe_code)]

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use dopesheet::curve::{
    AngleUnit, CurveSmoothMode, EasingDir, EasingKind, EasingSpec, EulerOrder, Interpolation,
    KeyTangent, QuatInterp, TangentMode, TangentScratch, cubic_inflections,
    de_casteljau_split_at_u, euler_to_quat, euler_unroll_filter, eval_quat_edge, eval_span_at_real,
    insert_breakdown_span, quat_slerp, quat_to_euler, recalc_tangents_with_scratch,
    span_value_bounds,
};
use dopesheet::time::{Tick, TickReal};
use dopesheet_bench::{SEC, build_curve_arrays};

fn bench_span_evaluation(c: &mut Criterion) {
    let mut group = c.benchmark_group("curve/eval_span_at_real");

    let linear = KeyTangent {
        interpolation: Interpolation::Linear,
        ..KeyTangent::default()
    };
    let standard_cubic = KeyTangent {
        interpolation: Interpolation::CubicBezier,
        out_dt: (SEC as f64) / 3.0,
        out_dv: 0.5,
        in_dt: -(SEC as f64) / 3.0,
        in_dv: -0.5,
        ..KeyTangent::default()
    };
    let asym_cubic = KeyTangent {
        interpolation: Interpolation::CubicBezier,
        out_dt: (SEC as f64) * 0.85,
        out_dv: 1.4,
        in_dt: -(SEC as f64) * 0.12,
        in_dv: -0.2,
        ..KeyTangent::default()
    };
    let triple_root = KeyTangent {
        interpolation: Interpolation::CubicBezier,
        out_dt: SEC as f64,
        out_dv: 1.0 / 3.0,
        in_dt: -(SEC as f64),
        in_dv: -1.0 / 3.0,
        ..KeyTangent::default()
    };
    let elastic = KeyTangent {
        interpolation: Interpolation::Easing(EasingSpec {
            kind: EasingKind::Elastic,
            dir: EasingDir::InOut,
        }),
        ..KeyTangent::default()
    };
    let bounce = KeyTangent {
        interpolation: Interpolation::Easing(EasingSpec {
            kind: EasingKind::Bounce,
            dir: EasingDir::Out,
        }),
        ..KeyTangent::default()
    };

    let cases = [
        ("linear", linear, linear),
        ("cubic_standard_third", standard_cubic, standard_cubic),
        ("cubic_asymmetric_rtsafe", asym_cubic, asym_cubic),
        ("cubic_triple_root_crossed", triple_root, triple_root),
        ("easing_elastic_inout", elastic, linear),
        ("easing_bounce_out", bounce, linear),
    ];

    for (name, left, right) in cases {
        group.bench_function(name, |b| {
            let mut step = 1_i64;
            b.iter(|| {
                step = (step + 7_919_123) % (SEC - 2) + 1;
                black_box(eval_span_at_real(
                    Tick::ZERO,
                    0.0,
                    &left,
                    Tick(SEC),
                    1.0,
                    &right,
                    TickReal::from_tick(Tick(step)),
                ))
            });
        });
    }

    group.bench_function("linear_extreme_i64_span", |b| {
        let mut off = 1_i64;
        b.iter(|| {
            off = (off + 1) & 1023;
            black_box(eval_span_at_real(
                Tick::MIN,
                2.0_f64.powi(64),
                &linear,
                Tick::MAX,
                0.0,
                &linear,
                TickReal::from_tick(Tick(i64::MAX - 1 - off)),
            ))
        });
    });

    group.finish();
}

fn bench_tangent_solvers(c: &mut Criterion) {
    let mut group = c.benchmark_group("curve/recalc_tangents");

    for key_count in [100_usize, 1_000, 10_000, 100_000] {
        let (times, values, base_tangents) =
            build_curve_arrays(key_count, 60, TangentMode::AutoClamped);
        let mut scratch = TangentScratch::with_capacity(key_count);
        group.throughput(Throughput::Elements(key_count as u64));

        group.bench_with_input(
            BenchmarkId::new("auto_clamped_local", key_count),
            &key_count,
            |b, _| {
                let mut tangents = base_tangents.clone();
                b.iter(|| {
                    recalc_tangents_with_scratch(
                        &times,
                        &values,
                        |_| None,
                        &mut tangents,
                        CurveSmoothMode::LocalAuto,
                        false,
                        &mut scratch,
                    )
                    .unwrap();
                    black_box(tangents[key_count / 2].out_dv)
                });
            },
        );

        let (_, _, smooth_base) = build_curve_arrays(key_count, 60, TangentMode::Auto);
        group.bench_with_input(
            BenchmarkId::new("auto_smooth_c2_open", key_count),
            &key_count,
            |b, _| {
                let mut tangents = smooth_base.clone();
                b.iter(|| {
                    recalc_tangents_with_scratch(
                        &times,
                        &values,
                        |_| None,
                        &mut tangents,
                        CurveSmoothMode::ContinuousAccel,
                        false,
                        &mut scratch,
                    )
                    .unwrap();
                    black_box(tangents[key_count / 2].out_dv)
                });
            },
        );

        if key_count <= 10_000 {
            group.bench_with_input(
                BenchmarkId::new("auto_smooth_c2_cyclic", key_count),
                &key_count,
                |b, _| {
                    let mut tangents = smooth_base.clone();
                    b.iter(|| {
                        recalc_tangents_with_scratch(
                            &times,
                            &values,
                            |_| None,
                            &mut tangents,
                            CurveSmoothMode::ContinuousAccel,
                            true,
                            &mut scratch,
                        )
                        .unwrap();
                        black_box(tangents[0].out_dv)
                    });
                },
            );
        }
    }
    group.finish();
}

fn bench_breakdown_and_bounds(c: &mut Criterion) {
    let mut group = c.benchmark_group("curve/subdivision_and_bounds");

    let crossed = KeyTangent {
        interpolation: Interpolation::CubicBezier,
        out_dt: 16.0,
        out_dv: 1.0 / 3.0,
        in_dt: -16.0,
        in_dv: -1.0 / 3.0,
        ..KeyTangent::default()
    };
    let points = [[0.0, 0.0], [16.0, 1.0 / 3.0], [0.0, 2.0 / 3.0], [16.0, 1.0]];

    group.bench_function("insert_breakdown_crossed_cubic", |b| {
        b.iter(|| {
            black_box(
                insert_breakdown_span(
                    Tick(0),
                    0.0,
                    &crossed,
                    Tick(16),
                    1.0,
                    &crossed,
                    black_box(Tick(7)),
                )
                .unwrap(),
            )
        });
    });

    group.bench_function("span_value_bounds_cubic", |b| {
        b.iter(|| {
            black_box(span_value_bounds(
                Tick(0),
                0.0,
                &crossed,
                Tick(16),
                1.0,
                &crossed,
            ))
        });
    });

    group.bench_function("cubic_inflections_and_split", |b| {
        b.iter(|| {
            let roots = cubic_inflections(black_box(points));
            let u = roots[0].unwrap_or(0.5);
            black_box(de_casteljau_split_at_u(points, u))
        });
    });

    group.finish();
}

fn bench_rotation_manifolds(c: &mut Criterion) {
    let mut group = c.benchmark_group("curve/rotation_manifolds");

    let q0 = euler_to_quat([10.0, 25.0, -15.0], EulerOrder::Zyx, AngleUnit::Degrees);
    let q1 = euler_to_quat([45.0, -30.0, 60.0], EulerOrder::Zyx, AngleUnit::Degrees);
    let q2 = euler_to_quat([110.0, 15.0, -85.0], EulerOrder::Zyx, AngleUnit::Degrees);
    let q3 = euler_to_quat([170.0, -40.0, 20.0], EulerOrder::Zyx, AngleUnit::Degrees);

    group.bench_function("quat_cubic_hermite_with_authored_derivatives", |b| {
        let mut u = 0.;
        let velocity = 1. / SEC as f64;
        b.iter(|| {
            u = (u + 0.013) % 1.;
            black_box(dopesheet::curve::eval_quat_hermite(
                black_box(q1),
                [velocity, 0., 0., 0.],
                black_box(q2),
                [0., -velocity, 0., 0.],
                SEC as f64,
                u,
            ))
        });
    });
    group.bench_function("quat_slerp", |b| {
        let mut u = 0.0_f64;
        b.iter(|| {
            u = (u + 0.013) % 1.0;
            black_box(quat_slerp(black_box(q1), black_box(q2), u))
        });
    });

    group.bench_function("quat_squad_edge", |b| {
        let mut tick = SEC + 1;
        b.iter(|| {
            tick = SEC + ((tick - SEC + 11_317_000) % (SEC - 2)) + 1;
            black_box(eval_quat_edge(
                Some((Tick(0), q0)),
                (Tick(SEC), q1),
                (Tick(2 * SEC), q2),
                Some((Tick(3 * SEC), q3)),
                TickReal::from_tick(Tick(tick)),
                QuatInterp::Squad,
            ))
        });
    });

    group.bench_function("euler_quat_roundtrip_zyx", |b| {
        let mut yaw = 0.0_f64;
        b.iter(|| {
            yaw = (yaw + 0.75) % 360.0;
            let q = euler_to_quat([yaw, 22.5, -14.0], EulerOrder::Zyx, AngleUnit::Degrees);
            black_box(quat_to_euler(q, EulerOrder::Zyx, AngleUnit::Degrees))
        });
    });

    let base_angles: Vec<f64> = (0..1_000)
        .map(|i| ((f64::from(i) * 0.41) % std::f64::consts::TAU) - std::f64::consts::PI)
        .collect();
    group.throughput(Throughput::Elements(base_angles.len() as u64));
    group.bench_function("euler_unroll_1000_keys", |b| {
        let mut angles = base_angles.clone();
        b.iter(|| {
            angles.copy_from_slice(&base_angles);
            euler_unroll_filter(&mut angles, AngleUnit::Radians);
            black_box(angles[999])
        });
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_span_evaluation,
    bench_tangent_solvers,
    bench_breakdown_and_bounds,
    bench_rotation_manifolds
);
criterion_main!(benches);
