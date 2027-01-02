#![allow(clippy::float_cmp)]

use core::f64::consts::{FRAC_PI_2, TAU};

use proptest::prelude::*;

use crate::time::{Tick, TickReal};

use super::*;

fn near(actual: f64, expected: f64, epsilon: f64) {
    assert!(
        (actual - expected).abs() <= epsilon,
        "{actual} vs {expected} (tolerance {epsilon})"
    );
}

#[test]
fn equal_valued_keys_can_enclose_an_arc() {
    let left = KeyTangent {
        out_dt: 8.0,
        out_dv: 1.0,
        ..KeyTangent::default()
    };
    let right = KeyTangent {
        in_dt: -8.0,
        in_dv: 1.0,
        ..KeyTangent::default()
    };
    let bounds = span_value_bounds(Tick(0), 0.0, &left, Tick(8), 0.0, &right);
    assert!((bounds.max_v - 0.75).abs() < 1e-12);
    let value = eval_span_at_real(Tick(0), 0.0, &left, Tick(8), 0.0, &right, Tick(4).into());
    assert!((value - 0.75).abs() < 1e-12);
}

#[test]
fn dual_valued_right_knot_uses_its_incoming_value() {
    let left = KeyTangent {
        out_dt: 4.0,
        ..KeyTangent::default()
    };
    let right = KeyTangent {
        in_dt: -4.0,
        ..KeyTangent::default()
    };
    // Outgoing values are [0, 0], and the second knot has an incoming value of 1.
    let value = eval_span_at_real(Tick(0), 0.0, &left, Tick(12), 1.0, &right, Tick(3).into());
    assert!((value - 0.15625).abs() < 1e-12);
}

#[test]
fn cubic_handles_clamp_independently_without_changing_slope() {
    let (out, incoming) = correct_bezpart_span(5.0, (20.0, -8.0), (-10.0, 6.0));
    assert_eq!(out, (5.0, -2.0));
    assert_eq!(incoming, (-5.0, 3.0));
    assert_eq!(
        correct_bezpart_span(5.0, (0.0, 4.0), (-2.0, 3.0)),
        ((0.0, 4.0), (-2.0, 3.0))
    );
}

#[test]
fn exact_span_endpoints_and_wide_linear_ratio() {
    let mut left = KeyTangent {
        interpolation: Interpolation::Linear,
        ..KeyTangent::default()
    };
    let right = KeyTangent::default();
    near(
        eval_span_at_real(
            Tick::MIN,
            -1.0,
            &left,
            Tick::MAX,
            1.0,
            &right,
            TickReal::ZERO,
        ),
        0.0,
        1e-15,
    );
    near(
        eval_span_at_real(
            Tick::MIN,
            2.0_f64.powi(64),
            &left,
            Tick::MAX,
            0.0,
            &right,
            Tick(i64::MAX - 1).into(),
        ),
        1.0,
        1e-12,
    );
    for interpolation in [
        Interpolation::Constant,
        Interpolation::Linear,
        Interpolation::CubicBezier,
        Interpolation::Easing(EasingSpec {
            kind: EasingKind::Elastic,
            dir: EasingDir::Out,
        }),
    ] {
        left.interpolation = interpolation;
        let evaluate =
            |time| eval_span_at_real(Tick(-10), 21.0, &left, Tick(4), 87.0, &right, time);
        assert_eq!(evaluate(Tick(-11).into()), 21.0);
        assert_eq!(evaluate(Tick(-10).into()), 21.0);
        assert_eq!(evaluate(Tick(4).into()), 87.0);
        assert_eq!(evaluate(Tick(5).into()), 87.0);
        if interpolation == Interpolation::Constant {
            assert_eq!(evaluate(TickReal((4i128 << 64) - 1)), 21.0);
        }
    }
}

#[test]
fn triple_root_uses_subtick_distance_even_when_normalized_time_rounds_to_half() {
    let key = KeyTangent {
        in_dt: -2.0,
        out_dt: 2.0,
        in_dv: -1.0 / 3.0,
        out_dv: 1.0 / 3.0,
        ..KeyTangent::default()
    };
    let middle = TickReal::from_tick(Tick(1));
    for raw_offset in [-127i128, -1, 0, 1, 127, 1 << 28] {
        let time = TickReal(middle.0 + raw_offset);
        let expected = 0.5 + libm::cbrt((raw_offset as f64) / ((1u128 << 67) as f64));
        near(
            bezier_parameter_at_real(Tick(0), &key, Tick(2), &key, time),
            expected,
            1e-12,
        );
        near(
            eval_span_at_real(Tick(0), 0.0, &key, Tick(2), 1.0, &key, time),
            expected,
            1e-12,
        );
    }
}

#[test]
fn partial_cubic_bounds_include_only_extrema_in_the_bucket() {
    let key = KeyTangent {
        in_dt: -4.0,
        out_dt: 4.0,
        in_dv: 1.0,
        out_dv: 1.0,
        ..KeyTangent::default()
    };
    let range =
        |lo, hi| span_value_bounds_subinterval(Tick(0), 0.0, &key, Tick(12), 0.0, &key, lo, hi);
    assert_eq!(
        range(0.125, 0.25),
        SpanValueBounds {
            min_v: 0.328_125,
            max_v: 0.5625
        }
    );
    assert_eq!(
        range(0.25, 0.75),
        SpanValueBounds {
            min_v: 0.5625,
            max_v: 0.75
        }
    );
    assert_eq!(
        range(0.5, 0.5),
        SpanValueBounds {
            min_v: 0.75,
            max_v: 0.75
        }
    );
}

#[test]
fn inflections_and_subdivision_keep_both_pieces_of_a_crossed_cubic() {
    let points = [[0.0, 0.0], [5.0, 0.0], [2.0, 3.0], [7.0, -7.0]];
    let [first, second] = cubic_inflections(points);
    near(first.unwrap(), 0.25, 1e-14);
    near(second.unwrap(), 0.75, 1e-14);
    let (left, right) = de_casteljau_split_at_u(points, 0.5);
    assert_eq!(left, [[0.0, 0.0], [2.5, 0.0], [3.0, 0.75], [3.5, 0.25]]);
    assert_eq!(right, [[3.5, 0.25], [4.0, -0.25], [4.5, -2.0], [7.0, -7.0]]);
    assert_eq!(
        cubic_inflections([[0.0, 0.0], [1.0, 1.0], [2.0, 2.0], [3.0, 3.0]]),
        [None, None]
    );
}

fn keys_with_split(left: KeyTangent, right: KeyTangent, split: BreakdownSpan) -> [KeyTangent; 3] {
    [
        KeyTangent {
            out_dt: split.left_out_handle.0,
            out_dv: split.left_out_handle.1,
            ..left
        },
        KeyTangent {
            in_dt: split.in_handle.0,
            in_dv: split.in_handle.1,
            out_dt: split.out_handle.0,
            out_dv: split.out_handle.1,
            ..KeyTangent::default()
        },
        KeyTangent {
            in_dt: split.right_in_handle.0,
            in_dv: split.right_in_handle.1,
            ..right
        },
    ]
}

#[test]
fn breakdown_keeps_fractional_tick_handles_on_both_sides() {
    let start = Tick(i64::MAX - 3);
    let middle = Tick(i64::MAX - 2);
    let end = Tick::MAX;
    let left = KeyTangent {
        out_dt: 1.0,
        out_dv: 4.0,
        ..KeyTangent::default()
    };
    let right = KeyTangent {
        in_dt: -1.0,
        in_dv: -2.0,
        ..KeyTangent::default()
    };
    let split = insert_breakdown_span(start, -0.5, &left, end, 2.0, &right, middle).unwrap();
    near(split.left_out_handle.0, 1.0 / 3.0, 1e-15);
    near(split.in_handle.0, -1.0 / 3.0, 1e-15);
    near(split.out_handle.0, 2.0 / 3.0, 1e-15);
    near(split.right_in_handle.0, -2.0 / 3.0, 1e-15);
    let [a, b, c] = keys_with_split(left, right, split);
    for i in 0..=48 {
        let sample = TickReal(TickReal::from_tick(start).0 + (i << 60));
        let original = eval_span_at_real(start, -0.5, &left, end, 2.0, &right, sample);
        let child = if sample < middle.into() {
            eval_span_at_real(start, -0.5, &a, middle, split.value, &b, sample)
        } else {
            eval_span_at_real(middle, split.value, &b, end, 2.0, &c, sample)
        };
        near(child, original, 1e-10);
    }
}

#[test]
fn breakdown_returns_unaltered_de_casteljau_handles_for_crossed_time_controls() {
    let key = KeyTangent {
        in_dt: -16.0,
        out_dt: 16.0,
        in_dv: -1.0 / 3.0,
        out_dv: 1.0 / 3.0,
        ..KeyTangent::default()
    };
    let parent = [[0.0, 0.0], [16.0, 1.0 / 3.0], [0.0, 2.0 / 3.0], [16.0, 1.0]];
    let split = insert_breakdown_span(Tick(0), 0.0, &key, Tick(16), 1.0, &key, Tick(7)).unwrap();
    near(split.value, 0.25, 1e-12);
    near(split.right_in_handle.0, -12.0, 1e-11);
    let children = [
        [
            [0.0, 0.0],
            [split.left_out_handle.0, split.left_out_handle.1],
            [7.0 + split.in_handle.0, split.value + split.in_handle.1],
            [7.0, split.value],
        ],
        [
            [7.0, split.value],
            [7.0 + split.out_handle.0, split.value + split.out_handle.1],
            [
                16.0 + split.right_in_handle.0,
                1.0 + split.right_in_handle.1,
            ],
            [16.0, 1.0],
        ],
    ];
    for (i, child) in children.into_iter().enumerate() {
        for j in 0..=32 {
            let u_child = f64::from(j) / 32.0;
            let u_parent = if i == 0 {
                0.25 * u_child
            } else {
                0.25 + 0.75 * u_child
            };
            let child_point = de_casteljau_split_at_u(child, u_child).0[3];
            let parent_point = de_casteljau_split_at_u(parent, u_parent).0[3];
            near(child_point[0], parent_point[0], 1e-10);
            near(child_point[1], parent_point[1], 1e-10);
        }
    }

    // Write both child segments back into evaluation spans and verify zero-shift replay.
    // Note: t = 8 is a vertical-slope triple root (x'(u) = x''(u) = 0) of the right child,
    // where f64 root conditioning is inherently O(eps^(1/3)) ~ 1e-6 (vs ~0.035 when clamped).
    let [a, b, c] = keys_with_split(key, key, split);
    for step in 0..=64 {
        let sample = TickReal(TickReal::from_tick(Tick(0)).0 + (i128::from(step) << 62));
        let expected = eval_span_at_real(Tick(0), 0.0, &key, Tick(16), 1.0, &key, sample);
        let actual = if sample < Tick(7).into() {
            eval_span_at_real(Tick(0), 0.0, &a, Tick(7), split.value, &b, sample)
        } else {
            eval_span_at_real(Tick(7), split.value, &b, Tick(16), 1.0, &c, sample)
        };
        let tol = if step == 32 { 5e-6 } else { 1e-9 };
        near(actual, expected, tol);
    }
}

const EASING_KINDS: [EasingKind; 10] = [
    EasingKind::Quad,
    EasingKind::Cubic,
    EasingKind::Quart,
    EasingKind::Quint,
    EasingKind::Sine,
    EasingKind::Expo,
    EasingKind::Circ,
    EasingKind::Back,
    EasingKind::Bounce,
    EasingKind::Elastic,
];
const EASING_DIRS: [EasingDir; 3] = [EasingDir::In, EasingDir::Out, EasingDir::InOut];

#[test]
fn easing_families_have_exact_endpoints_and_blender_parameters() {
    for kind in EASING_KINDS {
        for dir in EASING_DIRS {
            let spec = EasingSpec { kind, dir };
            assert_eq!(eval_easing(spec, 0.0), 0.0);
            assert_eq!(eval_easing(spec, 1.0), 1.0);
            for i in 1..=19 {
                let t = f64::from(i) / 20.0;
                let value = eval_easing(spec, t);
                assert!(value.is_finite());
                if dir == EasingDir::InOut {
                    near(value + eval_easing(spec, 1.0 - t), 1.0, 1e-14);
                }
            }
        }
    }
    let easing = |kind, dir, t| eval_easing(EasingSpec { kind, dir }, t);
    near(
        easing(EasingKind::Expo, EasingDir::In, 0.5),
        31.0 / 1023.0,
        1e-15,
    );
    near(
        easing(EasingKind::Back, EasingDir::InOut, 0.25),
        -0.099_681_843_75,
        1e-14,
    );
    near(
        easing(EasingKind::Bounce, EasingDir::Out, 6.0 / 11.0),
        0.75,
        1e-14,
    );
    near(
        easing(EasingKind::Elastic, EasingDir::Out, 0.15),
        1.0 + libm::exp2(-1.5),
        1e-14,
    );
    near(
        easing(EasingKind::Elastic, EasingDir::InOut, 0.6125),
        1.0 + 0.5 * libm::exp2(-2.25),
        1e-14,
    );
}

#[test]
fn extrapolation_selects_each_side_and_uses_endpoint_slopes() {
    let slope = extrapolation_endpoint_slope(Some((-2.0, -3.0)), (Tick(10), 4.0), (Tick(20), 9.0));
    assert_eq!(slope, 1.5);
    assert_eq!(
        extrapolation_endpoint_slope(Some((0.0, 1.0)), (Tick(10), 4.0), (Tick(20), 9.0)),
        0.5
    );
    let map = |time| {
        map_extrapolation(
            time,
            Tick(10),
            Tick(20),
            Extrapolation::Linear,
            Extrapolation::CycleWithOffset,
            5.0,
            [slope, 0.5],
        )
    };
    assert_eq!(
        map(Tick(6).into()),
        ExtrapolationMap {
            mapped_time: Tick(10).into(),
            value_offset: 0.0,
            linear_slope: Some(1.5),
            reversed: false
        }
    );
    assert_eq!(map(Tick(20).into()).mapped_time, Tick(20).into());
    let offset = map(Tick(39).into());
    assert_eq!(offset.mapped_time, Tick(19).into());
    assert_eq!(offset.value_offset, 10.0);
    let pre_cycle = map_extrapolation(
        Tick(-1).into(),
        Tick(10),
        Tick(20),
        Extrapolation::CycleWithOffset,
        Extrapolation::Hold,
        5.0,
        [0.0; 2],
    );
    assert_eq!(pre_cycle.mapped_time, Tick(19).into());
    assert_eq!(pre_cycle.value_offset, -10.0);
    let single = map_extrapolation(
        Tick(0).into(),
        Tick(1),
        Tick(1),
        Extrapolation::PingPong,
        Extrapolation::Cycle,
        10.0,
        [0.0; 2],
    );
    assert_eq!(single.mapped_time, Tick(1).into());
    assert!(!single.reversed);
}

#[test]
fn ping_pong_reflects_fractional_limbs_at_both_tick_extremes() {
    let first = Tick(i64::MIN + 8);
    let last = Tick(i64::MAX - 8);
    let map = |time| {
        map_extrapolation(
            time,
            first,
            last,
            Extrapolation::PingPong,
            Extrapolation::PingPong,
            0.0,
            [0.0; 2],
        )
    };
    let pre = map(TickReal(i128::MIN + (1 << 63)));
    assert_eq!(
        pre.mapped_time,
        TickReal(i128::MIN + (15 << 64) + (1 << 63))
    );
    assert!(pre.reversed);
    let post = map(TickReal(i128::MAX));
    assert_eq!(
        post.mapped_time,
        TickReal(TickReal::from_tick(Tick(i64::MAX - 17)).0 + 1)
    );
    assert!(post.reversed);
    // A three-tick cycle uses the low quotient bit even when the quotient exceeds f64 precision.
    let distant = map_extrapolation(
        TickReal(i128::MAX),
        Tick::MIN,
        Tick(i64::MIN + 3),
        Extrapolation::Hold,
        Extrapolation::PingPong,
        0.0,
        [0.0; 2],
    );
    assert!(distant.reversed);
    assert_eq!(distant.mapped_time, TickReal(i128::MIN + (2 << 64) + 1));
}

fn recalc<const N: usize>(
    times: [i64; N],
    values: [f64; N],
    pre: [Option<f64>; N],
    keys: &mut [KeyTangent; N],
    smoothing: CurveSmoothMode,
    cyclic: bool,
) {
    recalc_tangents_with_scratch(
        &times.map(Tick),
        &values,
        |i| pre[i],
        keys,
        smoothing,
        cyclic,
        &mut TangentScratch::default(),
    )
    .unwrap();
}

#[test]
fn auto_clamped_flattens_plateaus_and_realigns_asymmetric_handles() {
    for smoothing in [CurveSmoothMode::LocalAuto, CurveSmoothMode::ContinuousAccel] {
        let mut keys = [KeyTangent::default(); 3];
        recalc(
            [0, 10, 11],
            [0.0, 1.0, 1.0],
            [None; 3],
            &mut keys,
            smoothing,
            false,
        );
        assert_eq!((keys[1].in_dv, keys[1].out_dv), (0.0, 0.0));
        let first = span_value_bounds(Tick(0), 0.0, &keys[0], Tick(10), 1.0, &keys[1]);
        assert_eq!(
            first,
            SpanValueBounds {
                min_v: 0.0,
                max_v: 1.0
            }
        );
        let plateau = span_value_bounds(Tick(10), 1.0, &keys[1], Tick(11), 1.0, &keys[2]);
        assert_eq!(
            plateau,
            SpanValueBounds {
                min_v: 1.0,
                max_v: 1.0
            }
        );
        recalc(
            [0, 10, 11],
            [0.0, 1.0, 101.0],
            [None; 3],
            &mut keys,
            smoothing,
            false,
        );
        near(keys[1].in_dv, -1.0, 1e-15);
        near(
            keys[1].in_dv / keys[1].in_dt,
            keys[1].out_dv / keys[1].out_dt,
            1e-15,
        );
    }
}

#[test]
fn continuous_acceleration_leaves_flat_steps_flat_near_colliding_keys() {
    let times = [0, 900_000_000, 900_000_001, 900_000_002, 1_800_000_002];
    for mode in [TangentMode::AutoClamped, TangentMode::Auto] {
        let mut keys = [KeyTangent {
            tangent_mode: mode,
            ..KeyTangent::default()
        }; 5];
        let values = [0.0, 0.0, 1.0, 1.0, 1.0];
        recalc(
            times,
            values,
            [None, None, Some(0.0), None, None],
            &mut keys,
            CurveSmoothMode::ContinuousAccel,
            false,
        );
        for i in 0..4 {
            let incoming = if i == 1 { 0.0 } else { values[i + 1] };
            assert_eq!(
                span_value_bounds(
                    Tick(times[i]),
                    values[i],
                    &keys[i],
                    Tick(times[i + 1]),
                    incoming,
                    &keys[i + 1]
                ),
                SpanValueBounds {
                    min_v: values[i],
                    max_v: values[i]
                }
            );
        }
    }
    let values = [0.0, 0.0, 1.0, 1.0, 1.0];
    let mut keys = [KeyTangent::default(); 5];
    recalc(
        times,
        values,
        [None; 5],
        &mut keys,
        CurveSmoothMode::ContinuousAccel,
        false,
    );
    for i in 0..4 {
        assert_eq!(
            span_value_bounds(
                Tick(times[i]),
                values[i],
                &keys[i],
                Tick(times[i + 1]),
                values[i + 1],
                &keys[i + 1]
            ),
            SpanValueBounds {
                min_v: values[i],
                max_v: values[i + 1]
            }
        );
    }
}

#[test]
fn tangent_modes_do_not_depend_on_interpolation() {
    let mut keys = [
        KeyTangent {
            tangent_mode: TangentMode::Vector,
            interpolation: Interpolation::Constant,
            ..KeyTangent::default()
        },
        KeyTangent {
            tangent_mode: TangentMode::Auto,
            interpolation: Interpolation::Linear,
            ..KeyTangent::default()
        },
        KeyTangent {
            tangent_mode: TangentMode::Aligned,
            in_dt: -2.0,
            in_dv: -0.5,
            out_dt: 8.0,
            out_dv: 2.0,
            flags: TangentFlags::WEIGHTED,
            ..KeyTangent::default()
        },
        KeyTangent {
            tangent_mode: TangentMode::Free,
            in_dt: -1.0,
            in_dv: 2.0,
            out_dt: 6.0,
            out_dv: 3.0,
            flags: TangentFlags::WEIGHTED,
            ..KeyTangent::default()
        },
    ];
    let before = keys;
    recalc(
        [0, 3, 9, 21],
        [0.0, 3.0, 6.0, 12.0],
        [None; 4],
        &mut keys,
        CurveSmoothMode::ContinuousAccel,
        false,
    );
    assert_eq!((keys[0].out_dt, keys[0].out_dv), (1.0, 1.0));
    assert_eq!(keys[0].interpolation, Interpolation::Constant);
    assert_eq!(keys[1].interpolation, Interpolation::Linear);
    assert_eq!(keys[2..], before[2..]);
    let prior = keys;
    keys[1].interpolation = Interpolation::CubicBezier;
    recalc(
        [0, 3, 9, 21],
        [0.0, 3.0, 6.0, 12.0],
        [None; 4],
        &mut keys,
        CurveSmoothMode::ContinuousAccel,
        false,
    );
    assert_eq!(
        keys[1],
        KeyTangent {
            interpolation: Interpolation::CubicBezier,
            ..prior[1]
        }
    );
}

fn accelerations(
    times: [i64; 2],
    values: [f64; 2],
    left: KeyTangent,
    right: KeyTangent,
) -> [f64; 2] {
    let h = (times[1] - times[0]) as f64;
    let (out, incoming) =
        correct_bezpart_span(h, (left.out_dt, left.out_dv), (right.in_dt, right.in_dv));
    let points = [
        [0.0, values[0]],
        [out.0, values[0] + out.1],
        [h + incoming.0, values[1] + incoming.1],
        [h, values[1]],
    ];
    let eval = |p: [[f64; 2]; 4]| {
        let [dx, dy] = core::array::from_fn(|axis| 3.0 * (p[1][axis] - p[0][axis]));
        let [ddx, ddy] =
            core::array::from_fn(|axis| 6.0 * (p[2][axis] - 2.0 * p[1][axis] + p[0][axis]));
        (ddy * dx - ddx * dy) / (dx * dx * dx)
    };
    [
        eval(points),
        eval([points[3], points[2], points[1], points[0]]),
    ]
}

#[test]
fn continuous_acceleration_is_c2_at_free_knots_between_manual_and_discontinuous_boundaries() {
    let times = [0, 2, 6, 9, 17, 20, 28, 33, 42];
    let values = [0.0, 1.0, 2.0, 7.0, 9.0, 10.0, -4.0, 1.0, 3.0];
    let mut pre = [None; 9];
    pre[6] = Some(16.0);
    let mut keys = [KeyTangent {
        tangent_mode: TangentMode::Auto,
        ..KeyTangent::default()
    }; 9];
    keys[3] = KeyTangent {
        tangent_mode: TangentMode::Free,
        in_dt: -2.25,
        in_dv: 0.15,
        out_dt: 1.1,
        out_dv: -0.9,
        flags: TangentFlags::WEIGHTED,
        ..KeyTangent::default()
    };
    let manual = keys[3];
    recalc(
        times,
        values,
        pre,
        &mut keys,
        CurveSmoothMode::ContinuousAccel,
        false,
    );
    for i in [1, 2, 4, 5, 7] {
        let left = accelerations(
            [times[i - 1], times[i]],
            [values[i - 1], values[i]],
            keys[i - 1],
            keys[i],
        );
        let right = accelerations(
            [times[i], times[i + 1]],
            [values[i], pre[i + 1].unwrap_or(values[i + 1])],
            keys[i],
            keys[i + 1],
        );
        near(left[1], right[0], 1e-13);
        near(
            keys[i].in_dv / keys[i].in_dt,
            keys[i].out_dv / keys[i].out_dt,
            1e-13,
        );
    }
    assert_eq!(keys[3], manual);
    let original = keys;
    let mut modified = values;
    modified[6..].copy_from_slice(&[-9.0, 8.0, 19.0]);
    recalc(
        times,
        modified,
        pre,
        &mut keys,
        CurveSmoothMode::ContinuousAccel,
        false,
    );
    assert_eq!(keys[..6], original[..6]);
    assert_eq!(keys[6].in_dv, original[6].in_dv);
    assert_ne!(keys[6].out_dv, original[6].out_dv);
}

#[test]
fn non_weighted_aligned_and_free_handles_renormalize_and_continuous_accel_matches_monotone_handles()
{
    // Non-weighted Aligned/Free keys re-normalize dt to ±span/3 preserving slope,
    // while vertical handles (dt == 0) and WEIGHTED keys remain untouched.
    let mut keys = [
        KeyTangent {
            tangent_mode: TangentMode::Aligned,
            out_dt: 1.0,
            out_dv: 2.0, // slope = 2.0
            flags: TangentFlags::empty(),
            ..KeyTangent::default()
        },
        KeyTangent {
            tangent_mode: TangentMode::Free,
            in_dt: -1.0,
            in_dv: -0.5, // slope = 0.5
            out_dt: 0.0, // vertical handle -> untouched
            out_dv: 4.0,
            flags: TangentFlags::empty(),
            ..KeyTangent::default()
        },
        KeyTangent {
            tangent_mode: TangentMode::Free,
            in_dt: -5.0,
            in_dv: -1.0,
            flags: TangentFlags::WEIGHTED,
            ..KeyTangent::default()
        },
    ];
    recalc(
        [0, 9, 21],
        [0.0, 3.0, 6.0],
        [None; 3],
        &mut keys,
        CurveSmoothMode::LocalAuto,
        false,
    );
    near(keys[0].out_dt, 3.0, 1e-12);
    near(keys[0].out_dv, 6.0, 1e-12);
    near(keys[1].in_dt, -3.0, 1e-12);
    near(keys[1].in_dv, -1.5, 1e-12);
    assert_eq!((keys[1].out_dt, keys[1].out_dv), (0.0, 4.0));
    assert_eq!((keys[2].in_dt, keys[2].in_dv), (-5.0, -1.0));

    // ContinuousAccel shares monotone_span_handles with Bezier evaluation even when a
    // weighted neighbor reaches past 1.0*span (up to 4/3*span monotone limit).
    let mut c2_keys = [
        KeyTangent {
            tangent_mode: TangentMode::Free,
            out_dt: 11.0, // 1.1 * span(10), legal with in_dt = -10/3!
            out_dv: 1.0,
            flags: TangentFlags::WEIGHTED,
            ..KeyTangent::default()
        },
        KeyTangent {
            tangent_mode: TangentMode::Auto,
            ..KeyTangent::default()
        },
        KeyTangent {
            tangent_mode: TangentMode::Auto,
            ..KeyTangent::default()
        },
    ];
    recalc(
        [0, 10, 20],
        [0.0, 2.0, 6.0],
        [None; 3],
        &mut c2_keys,
        CurveSmoothMode::ContinuousAccel,
        false,
    );
    // Verify acceleration matches using exact monotone_span_handles (same as eval).
    let eval_acc = |h: f64, y0: f64, y1: f64, l: KeyTangent, r: KeyTangent| {
        let (out, inc) = super::monotone_span_handles(h, &l, &r);
        let p = [
            [0.0, y0],
            [out.0, y0 + out.1],
            [h + inc.0, y1 + inc.1],
            [h, y1],
        ];
        let acc = |q: [[f64; 2]; 4]| {
            let [dx, dy] = core::array::from_fn(|a| 3.0 * (q[1][a] - q[0][a]));
            let [ddx, ddy] = core::array::from_fn(|a| 6.0 * (q[2][a] - 2.0 * q[1][a] + q[0][a]));
            (ddy * dx - ddx * dy) / (dx * dx * dx)
        };
        [acc(p), acc([p[3], p[2], p[1], p[0]])]
    };
    let left_acc = eval_acc(10.0, 0.0, 2.0, c2_keys[0], c2_keys[1]);
    let right_acc = eval_acc(10.0, 2.0, 6.0, c2_keys[1], c2_keys[2]);
    near(left_acc[1], right_acc[0], 1e-12);

    // Exact zero-diagonal counterexamples from dual-model audit (pivoted tridiagonal solver).
    let auto = KeyTangent {
        tangent_mode: TangentMode::Auto,
        ..KeyTangent::default()
    };
    let mut gemini_ce = [
        KeyTangent {
            tangent_mode: TangentMode::Free,
            out_dt: 29.0,
            out_dv: 0.0,
            flags: TangentFlags::WEIGHTED,
            ..KeyTangent::default()
        },
        auto,
        auto,
        auto,
    ];
    recalc(
        [0, 24, 96, 120],
        [0.0, 1.0, 2.0, 3.0],
        [None; 4],
        &mut gemini_ce,
        CurveSmoothMode::ContinuousAccel,
        false,
    );
    for t in &gemini_ce {
        assert!(t.validate().is_ok());
    }

    let mut codex_ce = [
        KeyTangent {
            tangent_mode: TangentMode::Free,
            out_dt: 50.0 / 21.0,
            out_dv: 0.0,
            flags: TangentFlags::WEIGHTED,
            ..KeyTangent::default()
        },
        auto,
        auto,
        auto,
    ];
    recalc(
        [0, 2, 9, 16],
        [0.0, 0.0, 0.0, 7.0],
        [None; 4],
        &mut codex_ce,
        CurveSmoothMode::ContinuousAccel,
        false,
    );
    let a0 = eval_acc(2.0, 0.0, 0.0, codex_ce[0], codex_ce[1]);
    let a1 = eval_acc(7.0, 0.0, 0.0, codex_ce[1], codex_ce[2]);
    let a2 = eval_acc(7.0, 0.0, 7.0, codex_ce[2], codex_ce[3]);
    near(a0[1], a1[0], 1e-10);
    near(a1[1], a2[0], 1e-10);

    // Non-weighted subnormal scaling (dt = 1e-308, dv = 2.0) & zero-drift when dt == span/3.
    let mut extreme = [
        KeyTangent {
            tangent_mode: TangentMode::Free,
            out_dt: 1e-308,
            out_dv: 2.0,
            flags: TangentFlags::empty(),
            ..KeyTangent::default()
        },
        KeyTangent {
            tangent_mode: TangentMode::Free,
            in_dt: -1.0 / 3.0,
            in_dv: -1.7,
            flags: TangentFlags::empty(),
            ..KeyTangent::default()
        },
    ];
    recalc(
        [0, 1],
        [0.0, 1.0],
        [None; 2],
        &mut extreme,
        CurveSmoothMode::LocalAuto,
        false,
    );
    near(extreme[0].out_dt, 1.0 / 3.0, 1e-15);
    assert!(extreme[0].out_dv.is_finite() && extreme[0].out_dv > 6e307);
    assert_eq!(extreme[1].in_dv.to_bits(), (-1.7_f64).to_bits());
}

fn check_periodic<const N: usize>(times: [i64; N], values: [f64; N], fixed: Option<usize>) {
    let mut keys = [KeyTangent {
        tangent_mode: TangentMode::Auto,
        ..KeyTangent::default()
    }; N];
    if let Some(i) = fixed {
        keys[i] = KeyTangent {
            tangent_mode: TangentMode::Aligned,
            in_dt: -1.5,
            in_dv: -0.5,
            out_dt: 4.5,
            out_dv: 1.5,
            flags: TangentFlags::WEIGHTED,
            ..KeyTangent::default()
        };
    }
    recalc(
        times,
        values,
        [None; N],
        &mut keys,
        CurveSmoothMode::ContinuousAccel,
        true,
    );
    let span = |i| {
        accelerations(
            [times[i], times[i + 1]],
            [values[i], values[i + 1]],
            keys[i],
            keys[i + 1],
        )
    };
    let last = N - 1;
    assert_eq!(keys[0], keys[last]);
    near(span(0)[0], span(last - 1)[1], 1e-12);
    for i in 1..last {
        if Some(i) != fixed {
            near(span(i - 1)[1], span(i)[0], 1e-12);
        }
    }
}

#[test]
fn periodic_acceleration_matches_at_the_seam_and_handles_short_tracks() {
    check_periodic([0, 4, 13, 22, 36], [1.0, 3.0, -2.0, 5.0, 6.0], None);
    check_periodic([0, 4, 13, 22, 36], [1.0, 3.0, -2.0, 5.0, 6.0], Some(2));
    check_periodic([0, 3, 15], [0.0, 1.0, 4.0], None);
    let mut keys = [KeyTangent::default(); 2];
    recalc(
        [0, 6],
        [1.0, 4.0],
        [None; 2],
        &mut keys,
        CurveSmoothMode::ContinuousAccel,
        true,
    );
    assert_eq!(keys[0].out_dv, 1.0);
    assert_eq!(keys[1].in_dv, -1.0);
    let mut single = [KeyTangent::default()];
    recalc(
        [0],
        [5.0],
        [None],
        &mut single,
        CurveSmoothMode::ContinuousAccel,
        true,
    );
    assert_eq!(single, [KeyTangent::default()]);
}

#[test]
fn warmed_tangent_scratch_allocates_zero_bytes() {
    let times = [Tick(0), Tick(30), Tick(31), Tick(90), Tick(100), Tick(105)];
    let values = [0.0, 1.0, 2.0, 2.0, 3.0, 12.0];
    let mut keys = [KeyTangent::default(); 6];
    let mut scratch = TangentScratch::with_capacity(times.len());
    let measured = allocation_counter::measure(|| {
        for cyclic in [false, true] {
            for mode in [CurveSmoothMode::LocalAuto, CurveSmoothMode::ContinuousAccel] {
                recalc_tangents_with_scratch(
                    &times,
                    &values,
                    |_| None,
                    &mut keys,
                    mode,
                    cyclic,
                    &mut scratch,
                )
                .unwrap();
            }
        }
    });
    assert_eq!(measured.bytes_total, 0);
}

fn z_rotation(degrees: f64) -> [f64; 4] {
    euler_to_quat([0.0, 0.0, degrees], EulerOrder::Xyz, AngleUnit::Degrees)
}

fn same_rotation(a: [f64; 4], b: [f64; 4]) {
    near(quat_dot(a, b).abs(), 1.0, 2e-14);
}

#[test]
fn quaternion_normalization_and_tangent_space_round_trip() {
    let a = normalize_quat([f64::MAX, f64::MAX, 0.0, 0.0]).unwrap();
    near(quat_dot(a, a), 1.0, 4e-16);
    let b = normalize_quat([0.0, 0.0, f64::from_bits(1), 0.0]).unwrap();
    assert_eq!(b, [0.0, 0.0, 1.0, 0.0]);
    assert!(normalize_quat([0.0; 4]).is_err());
    assert!(normalize_quat([f64::INFINITY, 0.0, 0.0, 1.0]).is_err());
    for q in [a, b, z_rotation(313.0), [0.0, 0.0, 0.0, -1.0]] {
        let round_trip = quat_exp(quat_log(q));
        near(quat_dot(q, round_trip), 1.0, 1e-14);
        assert!(
            quat_mul(q, quat_conj(q))[..3]
                .iter()
                .all(|&c| c.abs() < 1e-14)
        );
    }
}

#[test]
fn quaternion_cycle_uses_shortest_arcs_on_all_three_edges() {
    let keys = [
        (Tick(0), z_rotation(0.0)),
        (Tick(12), z_rotation(120.0)),
        (Tick(24), z_rotation(240.0)),
        (Tick(36), z_rotation(0.0)),
    ];
    for mode in [QuatInterp::Slerp, QuatInterp::Squad] {
        for i in 0..3 {
            let previous = (Tick(keys[i].0.0 - 12), keys[(i + 2) % 3].1);
            let next = (Tick(keys[i + 1].0.0 + 12), keys[(i + 2) % 3].1);
            for j in 0..=12 {
                let q = eval_quat_edge(
                    Some(previous),
                    keys[i],
                    keys[i + 1],
                    Some(next),
                    Tick(keys[i].0.0 + j).into(),
                    mode,
                );
                same_rotation(q, z_rotation((keys[i].0.0 + j) as f64 * 10.0));
            }
        }
    }
    let q = eval_quat_edge(
        None,
        keys[2],
        keys[3],
        None,
        Tick(30).into(),
        QuatInterp::Constant,
    );
    assert_eq!(q, keys[2].1);
    let closing = quat_slerp(keys[2].1, keys[3].1, 1.0);
    assert!(quat_dot(closing, keys[3].1) < 0.0);
}

#[test]
fn orthogonal_slerp_is_invariant_to_input_signs_and_traversal_direction() {
    let a = [0.0, 0.0, 0.0, 1.0];
    let b = [0.0, -1.0, 0.0, 0.0];
    let forward = quat_slerp(a, b, 0.25);
    same_rotation(forward, quat_slerp(a.map(|c| -c), b, 0.25));
    same_rotation(forward, quat_slerp(a, b.map(|c| -c), 0.25));
    same_rotation(forward, quat_slerp(b, a, 0.75));
    let tiny = z_rotation(0.0001);
    same_rotation(quat_slerp(a, tiny, 0.5), z_rotation(0.00005));
}

#[test]
#[allow(clippy::many_single_char_names)] // Five neighboring orientations in time order.
fn squad_has_matching_angular_velocity_across_nonuniform_edges() {
    let q = |angles| euler_to_quat(angles, EulerOrder::Zxy, AngleUnit::Degrees);
    let a = (Tick(-59), q([12.0, -5.0, 56.0]));
    let b = (Tick(-31), q([82.0, 20.0, -6.0]));
    let c = (Tick(0), q([19.0, 30.0, 64.0]).map(|c| -c));
    let d = (Tick(2), q([-23.0, -20.0, 110.0]));
    let e = (Tick(39), q([6.0, 9.0, 45.0]));
    let epsilon = 1e-6;
    let left = eval_quat_edge(
        Some(a),
        b,
        c,
        Some(d),
        TickReal::try_from_f64(-epsilon).unwrap(),
        QuatInterp::Squad,
    );
    let right = eval_quat_edge(
        Some(b),
        c,
        d,
        Some(e),
        TickReal::try_from_f64(epsilon).unwrap(),
        QuatInterp::Squad,
    );
    let relative = |sample: [f64; 4]| {
        let sample = if quat_dot(sample, c.1) < 0.0 {
            sample.map(|x| -x)
        } else {
            sample
        };
        quat_log(quat_mul(quat_conj(c.1), sample))
    };
    for (l, r) in relative(left).into_iter().zip(relative(right)) {
        near(-l / epsilon, r / epsilon, 5e-7);
    }
}

const EULER_ORDERS: [EulerOrder; 6] = [
    EulerOrder::Xyz,
    EulerOrder::Xzy,
    EulerOrder::Yxz,
    EulerOrder::Yzx,
    EulerOrder::Zxy,
    EulerOrder::Zyx,
];

#[test]
fn euler_order_convention_and_gimbal_lock() {
    same_rotation(
        euler_to_quat([90.0, 90.0, 0.0], EulerOrder::Xyz, AngleUnit::Degrees),
        [0.5, 0.5, -0.5, 0.5],
    );
    same_rotation(
        euler_to_quat([90.0, 90.0, 0.0], EulerOrder::Yxz, AngleUnit::Degrees),
        [0.5, 0.5, 0.5, 0.5],
    );
    for (order, middle) in EULER_ORDERS.into_iter().zip([1, 2, 0, 2, 0, 1]) {
        for sign in [-1.0, 1.0] {
            let mut angles = [0.8, -1.2, 0.35];
            angles[middle] = sign * FRAC_PI_2;
            let q = euler_to_quat(angles, order, AngleUnit::Radians);
            same_rotation(
                q,
                euler_to_quat(
                    quat_to_euler(q, order, AngleUnit::Radians),
                    order,
                    AngleUnit::Radians,
                ),
            );
        }
    }
}

#[test]
fn euler_unroll_handles_multiple_turns_and_half_turn_ties() {
    let mut angles = [350.0, 10.0, 40.0, -160.0, 20.0, 740.0];
    euler_unroll_filter(&mut angles, AngleUnit::Degrees);
    assert_eq!(angles, [350.0, 370.0, 400.0, 560.0, 740.0, 740.0]);
    let mut angles = [3.0, -3.0, -2.9, 3.0];
    euler_unroll_filter(&mut angles, AngleUnit::Radians);
    for (a, b) in angles.into_iter().zip([3.0, TAU - 3.0, TAU - 2.9, 3.0]) {
        near(a, b, 1e-14);
    }
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn clamped_bezier_time_is_monotone_for_random_handles(out in 0.0..4.0_f64, incoming in 0.0..4.0_f64) {
        let k = KeyTangent { out_dt: out * 64.0, in_dt: -incoming * 64.0, ..KeyTangent::default() };
        let (eff_out, eff_in) = super::monotone_span_handles(64.0, &k, &k);
        let a = eff_out.0 / 64.0;
        let b = -eff_in.0 / 64.0;
        let mut last = 0.0;
        for t in 0..=64 {
            let u = bezier_parameter_at_real(Tick(0), &k, Tick(64), &k, Tick(t).into());
            let v = 1.0 - u;
            let x = 3.0 * v * v * u * a + 3.0 * v * u * u * (1.0 - b) + u * u * u;
            prop_assert!(u >= last && (0.0..=1.0).contains(&u));
            prop_assert!((x - (t as f64) / 64.0).abs() < 3e-12);
            last = u;
        }
    }

    #[test]
    fn breakdown_preserves_cubic_values_at_all_sampled_times(
        out in 0.0..0.5_f64, incoming in 0.0..0.5_f64, dv0 in -4.0..4.0_f64, dv1 in -4.0..4.0_f64,
        y0 in -3.0..3.0_f64, y1 in -3.0..3.0_f64, middle in 1i64..64,
    ) {
        let t0 = Tick(0);
        let t1 = Tick(64);
        let mid = Tick(middle);
        let a = KeyTangent { out_dt: 64.0 * out, out_dv: dv0, ..KeyTangent::default() };
        let b = KeyTangent { in_dt: -64.0 * incoming, in_dv: dv1, ..KeyTangent::default() };
        let split = insert_breakdown_span(t0, y0, &a, t1, y1, &b, mid).unwrap();
        let [left, center, right] = keys_with_split(a, b, split);
        for i in 0..=128 {
            let t = TickReal(i << 63);
            let original = eval_span_at_real(t0, y0, &a, t1, y1, &b, t);
            let actual = if t < mid.into() {
                eval_span_at_real(t0, y0, &left, mid, split.value, &center, t)
            } else {
                eval_span_at_real(mid, split.value, &center, t1, y1, &right, t)
            };
            prop_assert!((actual - original).abs() < 1e-10);
        }
    }

    #[test]
    fn clipped_easing_bounds_enclose_interior_samples(a in 0.0..1.0_f64, b in 0.0..1.0_f64) {
        let lo = a.min(b);
        let hi = a.max(b);
        for kind in EASING_KINDS {
            for dir in EASING_DIRS {
                let spec = EasingSpec { kind, dir };
                let key = KeyTangent { interpolation: Interpolation::Easing(spec), ..KeyTangent::default() };
                let bounds = span_value_bounds_subinterval(Tick(0), 1.0, &key, Tick(1), -2.0, &key, lo, hi);
                for i in 0..=16 {
                    // Preserve the exact upper endpoint even near the steep end of Circ easing.
                    let s = super::bezier::lerp(lo, hi, f64::from(i) / 16.0);
                    let value = 1.0 - 3.0 * eval_easing(spec, s);
                    prop_assert!(value >= bounds.min_v - 1e-13 && value <= bounds.max_v + 1e-13);
                }
            }
        }
    }

    #[test]
    fn auto_clamped_keeps_each_span_inside_its_endpoint_values(
        h in prop::array::uniform4(1i64..1000), values in prop::array::uniform5(-60.0..60.0_f64), cyclic in any::<bool>(),
    ) {
        let times = [0, h[0], h[0] + h[1], h[0] + h[1] + h[2], h.iter().sum()];
        let mut keys = [KeyTangent::default(); 5];
        recalc(times, values, [None; 5], &mut keys, CurveSmoothMode::ContinuousAccel, cyclic);
        for i in 0..4 {
            let span = span_value_bounds(Tick(times[i]), values[i], &keys[i], Tick(times[i + 1]), values[i + 1], &keys[i + 1]);
            prop_assert!((span.min_v - values[i].min(values[i + 1])).abs() < 1e-12);
            prop_assert!((span.max_v - values[i].max(values[i + 1])).abs() < 1e-12);
        }
        for key in &keys[1..4] {
            prop_assert!((key.in_dv / key.in_dt - key.out_dv / key.out_dt).abs() < 1e-12);
        }
    }

    #[test]
    fn ping_pong_matches_exact_integer_triangular_phase(
        origin in -1000i64..1000, duration in 1i64..1000, raw in any::<i128>(),
    ) {
        let time = TickReal(raw);
        let start = Tick(origin);
        let end = Tick(origin + duration);
        let map = map_extrapolation(time, start, end, Extrapolation::PingPong, Extrapolation::PingPong, 0.0, [0.0; 2]);
        let origin = TickReal::from_tick(start).0;
        let half_period = i128::from(duration) << 64;
        let full_period = 2 * half_period;
        // Reduce each operand first to form an overflow-free reference difference.
        let phase = (raw.rem_euclid(full_period) - origin.rem_euclid(full_period)).rem_euclid(full_period);
        let expected = origin + phase.min(full_period - phase);
        prop_assert_eq!(map.mapped_time.0, expected);
    }

    #[test]
    fn all_euler_orders_round_trip_orientations(angles in prop::array::uniform3(-50.0..50.0_f64)) {
        for order in EULER_ORDERS {
            for unit in [AngleUnit::Radians, AngleUnit::Degrees] {
                let input = if unit == AngleUnit::Degrees { angles.map(f64::to_degrees) } else { angles };
                let q = euler_to_quat(input, order, unit);
                let reconstructed = euler_to_quat(quat_to_euler(q, order, unit), order, unit);
                prop_assert!((1.0 - quat_dot(q, reconstructed).abs()).abs() < 2e-14);
            }
        }
    }
}
