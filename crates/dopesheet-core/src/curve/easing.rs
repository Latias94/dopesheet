use core::f64::consts::{FRAC_PI_2, FRAC_PI_4, LN_2, PI, TAU};

use super::{EasingDir, EasingKind, EasingSpec, SpanValueBounds};

const BACK_OVERSHOOT: f64 = 1.70158;
const BOUNCE_TURNS: [f64; 6] = [
    4.0 / 11.0,
    6.0 / 11.0,
    8.0 / 11.0,
    9.0 / 11.0,
    10.0 / 11.0,
    10.5 / 11.0,
];

/// Evaluates a Blender-compatible easing family at normalized time `s`.
///
/// Back uses overshoot 1.70158. Elastic uses the magnitude of the span's value
/// change as amplitude and periods of 0.3 spans (`In`/`Out`) and 0.45 spans (`InOut`).
/// All families return exactly 0 and 1 at their respective endpoints.
pub fn eval_easing(spec: EasingSpec, s: f64) -> f64 {
    if s <= 0.0 {
        return 0.0;
    }
    if s >= 1.0 {
        return 1.0;
    }
    match (spec.kind, spec.dir) {
        (EasingKind::Sine, EasingDir::Out) => libm::sin(s * FRAC_PI_2),
        (EasingKind::Sine, EasingDir::InOut) => {
            let sine = libm::sin(s * FRAC_PI_2);
            sine * sine
        }
        (EasingKind::Circ, EasingDir::Out) => libm::sqrt(s * (2.0 - s)),
        (EasingKind::Bounce, EasingDir::Out) => bounce_out(s),
        (_, EasingDir::In) => ease_in(spec, s),
        (_, EasingDir::Out) => 1.0 - ease_in(spec, 1.0 - s),
        (_, EasingDir::InOut) if s < 0.5 => 0.5 * ease_in(spec, 2.0 * s),
        (_, EasingDir::InOut) => 1.0 - 0.5 * ease_in(spec, 2.0 * (1.0 - s)),
    }
}

fn ease_in(spec: EasingSpec, s: f64) -> f64 {
    let square = s * s;
    match spec.kind {
        EasingKind::Quad => square,
        EasingKind::Cubic => square * s,
        EasingKind::Quart => square * square,
        EasingKind::Quint => square * square * s,
        EasingKind::Sine => {
            let sine = libm::sin(s * FRAC_PI_4);
            2.0 * sine * sine
        }
        EasingKind::Expo => libm::expm1(10.0 * LN_2 * s) / 1023.0,
        EasingKind::Circ => square / (1.0 + libm::sqrt((1.0 - s) * (1.0 + s))),
        EasingKind::Back => {
            let p = back_overshoot(spec.dir);
            square * ((p + 1.0) * s - p)
        }
        EasingKind::Bounce => 1.0 - bounce_out(1.0 - s),
        EasingKind::Elastic => {
            let offset = s - 1.0;
            libm::exp2(10.0 * offset) * libm::cos(elastic_frequency(spec.dir) * offset)
        }
    }
}

fn back_overshoot(dir: EasingDir) -> f64 {
    if dir == EasingDir::InOut {
        BACK_OVERSHOOT * 1.525
    } else {
        BACK_OVERSHOOT
    }
}

fn elastic_frequency(dir: EasingDir) -> f64 {
    TAU / if dir == EasingDir::InOut { 0.45 } else { 0.3 }
}

fn bounce_out(s: f64) -> f64 {
    let (origin, minimum) = if s < BOUNCE_TURNS[0] {
        (0.0, 0.0)
    } else if s < BOUNCE_TURNS[2] {
        (BOUNCE_TURNS[1], 0.75)
    } else if s < BOUNCE_TURNS[4] {
        (BOUNCE_TURNS[3], 0.9375)
    } else {
        (BOUNCE_TURNS[5], 0.984_375)
    };
    let delta = s - origin;
    7.5625 * delta * delta + minimum
}

pub(super) fn easing_bounds(spec: EasingSpec, lo: f64, hi: f64) -> SpanValueBounds {
    let mut bounds = SpanValueBounds::from_values(eval_easing(spec, lo), eval_easing(spec, hi));
    let mut include = |s, value| {
        if lo <= s && s <= hi {
            bounds.include(value);
        }
    };
    let mut include_in_extremum = |s| {
        let value = ease_in(spec, s);
        match spec.dir {
            EasingDir::In => include(s, value),
            EasingDir::Out => include(1.0 - s, 1.0 - value),
            EasingDir::InOut => {
                include(0.5 * s, 0.5 * value);
                include(1.0 - 0.5 * s, 1.0 - 0.5 * value);
            }
        }
    };
    match spec.kind {
        EasingKind::Back => {
            let p = back_overshoot(spec.dir);
            include_in_extremum(2.0 * p / (3.0 * (1.0 + p)));
        }
        EasingKind::Bounce => {
            for s in BOUNCE_TURNS {
                include_in_extremum(1.0 - s);
            }
        }
        EasingKind::Elastic if lo < hi => {
            // Include the one-sided limit of Elastic wherever the interval reaches its endpoint.
            include_in_extremum(0.0);
            let omega = elastic_frequency(spec.dir);
            let phase = libm::atan(10.0 * LN_2 / omega);
            for k in libm::ceil((-omega - phase) / PI) as i32..=0 {
                include_in_extremum(1.0 + (phase + f64::from(k) * PI) / omega);
            }
        }
        _ => {}
    }
    bounds
}
