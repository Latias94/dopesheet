use core::f64::consts::{LN_2, PI, TAU};

use crate::curve::{EasingDir, EasingKind, EasingSpec, Interpolation, eval_easing};

use super::WarpSpan;

// Bounce InOut has six turns in each half, the most of any supported interpolation.
pub(super) struct Turns {
    values: [f64; 12],
    len: usize,
}

impl Turns {
    pub(super) const fn len(&self) -> usize {
        self.len
    }

    pub(super) const fn get(&self, i: usize) -> f64 {
        self.values[i]
    }

    fn add(&mut self, u: f64) {
        if 0.0 < u && u < 1.0 {
            self.values[self.len] = u;
            self.len += 1;
        }
    }
}

pub(super) fn parameters(span: WarpSpan<'_>) -> Turns {
    let mut turns = Turns {
        values: [0.0; 12],
        len: 0,
    };
    match span.left_tangent.interpolation {
        Interpolation::CubicBezier => {
            let (out, incoming) = span.handles();
            let [a, b, c] = derivative(out.1, incoming.1, span.left, span.right);
            if a == 0.0 {
                if b != 0.0 {
                    turns.add(-c / b);
                }
            } else {
                let det = libm::fma(-4.0 * a, c, b * b);
                // A double root does not change direction.
                if det > 0.0 {
                    let q = -0.5 * (b + libm::sqrt(det).copysign(b));
                    turns.add(q / a);
                    turns.add(c / q);
                }
            }
        }
        Interpolation::Easing(spec) => easing_turns(spec, &mut turns),
        Interpolation::Constant | Interpolation::Linear => {}
    }
    turns.values[..turns.len].sort_unstable_by(f64::total_cmp);
    turns
}

fn derivative(out: f64, incoming: f64, left: f64, right: f64) -> [f64; 3] {
    let delta = right - left;
    let scale = out.abs().max(incoming.abs()).max(delta.abs());
    if scale == 0.0 {
        return [0.0; 3];
    }
    let (scale, chord) = if scale.is_finite() {
        (scale, delta / scale)
    } else {
        (f64::MAX, right / f64::MAX - left / f64::MAX)
    };
    let a = out / scale;
    let c = -incoming / scale;
    let b = chord - a - c;
    [a - 2.0 * b + c, 2.0 * (b - a), a]
}

// These analytic turning parameters match the easing families in curve/easing.rs.
fn easing_turns(spec: EasingSpec, turns: &mut Turns) {
    let mut add_in = |u| match spec.dir {
        EasingDir::In => turns.add(u),
        EasingDir::Out => turns.add(1.0 - u),
        EasingDir::InOut => {
            turns.add(0.5 * u);
            turns.add(1.0 - 0.5 * u);
        }
    };
    match spec.kind {
        EasingKind::Back => {
            let p = 1.70158
                * if spec.dir == EasingDir::InOut {
                    1.525
                } else {
                    1.0
                };
            add_in(2.0 * p / (3.0 * (1.0 + p)));
        }
        EasingKind::Bounce => {
            for turn in [4.0, 6.0, 8.0, 9.0, 10.0, 10.5] {
                add_in(1.0 - turn / 11.0);
            }
        }
        EasingKind::Elastic => {
            let omega = TAU
                / if spec.dir == EasingDir::InOut {
                    0.45
                } else {
                    0.3
                };
            let phase = libm::atan(10.0 * LN_2 / omega);
            for k in libm::ceil((-omega - phase) / PI) as i32..0 {
                add_in(1.0 + (phase + f64::from(k) * PI) / omega);
            }
        }
        _ => {}
    }
}

pub(super) fn easing_limit(spec: EasingSpec, right: bool) -> f64 {
    if spec.kind != EasingKind::Elastic {
        return f64::from(right);
    }
    match (spec.dir, right) {
        (EasingDir::In, true) => 1.0,
        (EasingDir::Out, false) => 0.0,
        (EasingDir::In | EasingDir::InOut, false) => eval_easing(spec, f64::MIN_POSITIVE),
        (EasingDir::InOut, true) => 1.0 - eval_easing(spec, f64::MIN_POSITIVE),
        (EasingDir::Out, true) => {
            1.0 - eval_easing(
                EasingSpec {
                    dir: EasingDir::In,
                    ..spec
                },
                f64::MIN_POSITIVE,
            )
        }
    }
}
