use crate::time::{Tick, TickReal};

use super::easing::{easing_bounds, eval_easing};
use super::{Interpolation, KeyTangent, SpanValueBounds};

const PARAMETER_TOLERANCE: f64 = 1e-12;
const MIN_NEWTON_DERIVATIVE: f64 = 1e-14;

/// Clamps each Bezier handle independently, scaling both coordinates to preserve the slope.
///
/// Vertical handles (`dt == 0`) are valid. A handle pointing outside its side of the
/// span collapses to its knot.
#[inline]
pub fn correct_bezpart_span(
    dt_span: f64,
    out_handle: (f64, f64),
    in_handle: (f64, f64),
) -> ((f64, f64), (f64, f64)) {
    let dt_span = dt_span.max(0.0);
    (
        clamp_handle(dt_span, out_handle, 1.0),
        clamp_handle(dt_span, in_handle, -1.0),
    )
}

#[inline]
fn clamp_handle(span: f64, (dt, dv): (f64, f64), direction: f64) -> (f64, f64) {
    let length = dt * direction;
    if length < 0.0 {
        (0.0, 0.0)
    } else if length > span {
        (direction * span, dv * (span / length))
    } else {
        (dt, dv)
    }
}

/// Resolves span handles while preserving any already-monotone cubic time curve
/// (such as De Casteljau breakdown sub-segments of crossed-time cubics, where one
/// normalized handle can legally reach up to `4/3`). Non-monotone handles fall back
/// to independent [`correct_bezpart_span`] clamping.
#[inline]
pub(crate) fn monotone_span_handles(
    span: f64,
    left: &KeyTangent,
    right: &KeyTangent,
) -> ((f64, f64), (f64, f64)) {
    let out = (left.out_dt, left.out_dv);
    let incoming = (right.in_dt, right.in_dv);
    if span > 0.0 && out.0 >= 0.0 && incoming.0 <= 0.0 {
        // When both handles stay inside the span (a, b in [0, 1]), (1 - a)(1 - b) >= 0 and
        // sqrt(ab) >= ab guarantee a + b <= 1 + sqrt(ab) without division or sqrt.
        if out.0 <= span && -incoming.0 <= span {
            return (out, incoming);
        }
        let a = out.0 / span;
        let b = -incoming.0 / span;
        // Exact Bernstein monotonicity criterion for a >= 0, b >= 0:
        // B_x'(u) >= 0 on [0, 1] iff a + b <= 1 + sqrt(a * b).
        let bound = a + b - libm::sqrt(a * b);
        if bound <= 1.0 {
            return (out, incoming);
        }
        // Tiny floating-point rounding drift right on the monotonicity ellipse boundary:
        // scale both handles back onto the exact boundary while preserving both slopes.
        if bound <= 1.0 + 1e-10 {
            let scale = 1.0 / bound;
            return (
                (out.0 * scale, out.1 * scale),
                (incoming.0 * scale, incoming.1 * scale),
            );
        }
    }
    correct_bezpart_span(span, out, incoming)
}

#[inline]
fn span_handles(span: f64, left: &KeyTangent, right: &KeyTangent) -> ((f64, f64), (f64, f64)) {
    monotone_span_handles(span, left, right)
}

/// Evaluates a span with explicit outgoing and incoming endpoint values.
///
/// At a discontinuous knot the track evaluator selects the outgoing span for a
/// right-continuous result. The incoming span ends at the knot's left limit.
#[allow(clippy::float_cmp)] // Only exactly flat spans qualify for the shortcut.
#[inline]
pub fn eval_span_at_real(
    t0: Tick,
    left_out_val: f64,
    left_tangent: &KeyTangent,
    t1: Tick,
    right_in_val: f64,
    right_tangent: &KeyTangent,
    eval_t: TickReal,
) -> f64 {
    let start = TickReal::from_tick(t0);
    if eval_t <= start {
        return left_out_val;
    }
    let end = TickReal::from_tick(t1);
    if eval_t >= end {
        return right_in_val;
    }
    if left_tangent.interpolation == Interpolation::Constant {
        return left_out_val;
    }
    let span =
        t1.0.checked_sub(t0.0)
            .map_or_else(|| t1.diff_i128(t0) as f64, |d| d as f64);
    let from_start = eval_t.diff_f64(start);
    let to_end = end.diff_f64(eval_t);
    match left_tangent.interpolation {
        Interpolation::Constant => left_out_val,
        Interpolation::Linear => {
            if from_start <= to_end {
                lerp(left_out_val, right_in_val, from_start / span)
            } else {
                lerp(right_in_val, left_out_val, to_end / span)
            }
        }
        Interpolation::Easing(spec) => lerp(
            left_out_val,
            right_in_val,
            eval_easing(spec, from_start / span),
        ),
        Interpolation::CubicBezier => {
            // Fast path for standard one-third time handles (Auto / AutoClamped / Vector):
            // verify |out_dt / span - 1/3| < 1e-12 and |-in_dt / span - 1/3| < 1e-12
            // without any division, then evaluate with a single endpoint-anchored division.
            let third_tol = 3e-12 * span;
            if (left_tangent.out_dt * 3.0 - span).abs() < third_tol
                && (-right_tangent.in_dt * 3.0 - span).abs() < third_tol
            {
                if left_out_val == right_in_val
                    && left_tangent.out_dv == 0.0
                    && right_tangent.in_dv == 0.0
                {
                    return left_out_val;
                }
                let uv = if from_start <= to_end {
                    let u = from_start / span;
                    [u, 1.0 - u]
                } else {
                    let v = to_end / span;
                    [1.0 - v, v]
                };
                return CubicValue::new(
                    left_out_val,
                    right_in_val,
                    left_tangent.out_dv,
                    right_tangent.in_dv,
                )
                .at_parameter(uv);
            }
            eval_general_cubic_bezier(
                start,
                end,
                span,
                left_out_val,
                left_tangent,
                right_in_val,
                right_tangent,
                eval_t,
                from_start,
                to_end,
            )
        }
    }
}

#[allow(clippy::float_cmp, clippy::too_many_arguments)]
#[inline(never)]
fn eval_general_cubic_bezier(
    start: TickReal,
    end: TickReal,
    span: f64,
    left_out_val: f64,
    left_tangent: &KeyTangent,
    right_in_val: f64,
    right_tangent: &KeyTangent,
    eval_t: TickReal,
    from_start: f64,
    to_end: f64,
) -> f64 {
    let (out, incoming) = span_handles(span, left_tangent, right_tangent);
    if left_out_val == right_in_val && out.1 == 0.0 && incoming.1 == 0.0 {
        return left_out_val;
    }
    let inv_span = 1.0 / span;
    let u = parameter_with_ratios(
        0.0 + out.0 * inv_span,
        0.0 - incoming.0 * inv_span,
        start,
        end,
        inv_span,
        eval_t,
        from_start * inv_span,
        to_end * inv_span,
    );
    CubicValue::new(left_out_val, right_in_val, out.1, incoming.1).at_parameter(u)
}

/// Inverts Bezier time to obtain the parameter for clipping or subdividing a span.
/// The returned parameter is clamped to the span's closed domain `[0, 1]`.
pub fn bezier_parameter_at_real(
    t0: Tick,
    left: &KeyTangent,
    t1: Tick,
    right: &KeyTangent,
    time: TickReal,
) -> f64 {
    let start = TickReal::from_tick(t0);
    let end = TickReal::from_tick(t1);
    if time <= start {
        return 0.0;
    }
    if time >= end {
        return 1.0;
    }
    let span =
        t1.0.checked_sub(t0.0)
            .map_or_else(|| t1.diff_i128(t0) as f64, |d| d as f64);
    let (out, incoming) = span_handles(span, left, right);
    parameter(
        0.0 + out.0 / span,
        0.0 - incoming.0 / span,
        start,
        end,
        time,
        time.diff_f64(start) / span,
    )[0]
}

fn parameter(a: f64, b: f64, start: TickReal, end: TickReal, time: TickReal, s: f64) -> [f64; 2] {
    let inv_span = 1.0 / end.diff_f64(start);
    let to_right = end.diff_f64(time) * inv_span;
    parameter_with_ratios(a, b, start, end, inv_span, time, s, to_right)
}

#[allow(clippy::float_cmp, clippy::too_many_arguments)]
fn parameter_with_ratios(
    a: f64,
    b: f64,
    start: TickReal,
    end: TickReal,
    inv_span: f64,
    time: TickReal,
    s: f64,
    to_right: f64,
) -> [f64; 2] {
    if (a - 1.0 / 3.0).abs() < 1e-12 && (b - 1.0 / 3.0).abs() < 1e-12 {
        return [s, to_right];
    }

    // Keep the tiny distance from the midpoint or right endpoint even if s rounds to 0.5 or 1.
    let midpoint = TickReal(start.0 / 2 + end.0 / 2);
    let from_mid = time.diff_f64(midpoint) * inv_span;
    solve_parameter(a, b, s, from_mid, to_right)
}

/// Invert normalized time for a unit cubic with control points in the unit square.
pub(crate) fn unit_bezier(x1: f64, y1: f64, x2: f64, y2: f64, progress: f64) -> f64 {
    let uv = solve_parameter(x1, 1.0 - x2, progress, progress - 0.5, 1.0 - progress);
    CubicValue::new(0.0, 1.0, y1, y2 - 1.0)
        .at_parameter(uv)
        .clamp(0.0, 1.0)
}

fn solve_parameter(a: f64, b: f64, s: f64, from_mid: f64, to_right: f64) -> [f64; 2] {
    let r_mid = 0.375 * (a - b) - from_mid;
    if r_mid == 0.0 {
        return [0.5, 0.5];
    }
    if r_mid < 0.0 {
        let reverse = SpanRatio {
            from_left: to_right,
            from_mid: -from_mid,
            to_right: s,
        };
        let v = invert_time_bounded(b, a, reverse, 0.5).0;
        [1.0 - v, v]
    } else {
        let target = SpanRatio {
            from_left: s,
            from_mid,
            to_right,
        };
        let u = invert_time_bounded(a, b, target, 0.5).0;
        [u, 1.0 - u]
    }
}

#[derive(Clone, Copy)]
struct SpanRatio {
    from_left: f64,
    from_mid: f64,
    to_right: f64,
}

fn time_derivative(a: f64, b: f64, u: f64) -> f64 {
    let v = 1.0 - u;
    let middle = 2.0 * u - 1.0;
    // The derivatives at the four corners of the handle domain are all nonnegative.
    3.0 * ((1.0 - a) * (1.0 - b) * 2.0 * u * v
        + a * (1.0 - b) * v * v
        + (1.0 - a) * b * u * u
        + a * b * middle * middle)
}

#[cfg(test)]
fn invert_time(a: f64, b: f64, target: SpanRatio) -> (f64, usize) {
    invert_time_bounded(a, b, target, 1.0)
}

#[allow(clippy::float_cmp)]
fn invert_time_bounded(a: f64, b: f64, target: SpanRatio, mut hi: f64) -> (f64, usize) {
    let mut lo: f64 = 0.0;
    if b <= 1.0 && target.from_left < 1.0 / 64.0 {
        // When b <= 1 every Bernstein term is nonnegative, so x(u) >= u³ and the root lies
        // below 1/4, further bounded by s/(1.5a) and sqrt(s/(2(1-b))).
        // Guard both divisors explicitly so a == -0.0 or b == 1.0 can never produce -inf/NaN.
        let s = target.from_left;
        let mut bound = libm::cbrt(s);
        if a > 0.0 {
            bound = bound.min(s / (1.5 * a));
        }
        if b < 1.0 {
            bound = bound.min(libm::sqrt(s / (2.0 * (1.0 - b))));
        }
        hi = hi.min(bound * (1.0 + 4.0 * f64::EPSILON));
    }

    // Hoist loop-invariant Bernstein derivative and centered-cubic coefficients.
    let om_a = 1.0 - a;
    let om_b = 1.0 - b;
    let d_mid = 6.0 * om_a * om_b;
    let d_left = 3.0 * a * om_b;
    let d_right = 3.0 * om_a * b;
    let d_triple = 3.0 * a * b;
    let deficit = om_a + om_b;
    let skew = a - b;
    let c3_mid = 4.0 - 3.0 * deficit;
    let c2_mid = -1.5 * skew;
    let c1_mid = 0.75 * deficit;
    let c0_mid = 0.375 * skew - target.from_mid;
    let half_domain = hi <= 0.5;

    let eval_residual = |u: f64| -> f64 {
        let v = 1.0 - u;
        if u < 0.25 {
            u * (u * u + 3.0 * v * (a * v + om_b * u)) - target.from_left
        } else if !half_domain && u > 0.75 {
            target.to_right - v * (v * v + 3.0 * u * (b * u + om_a * v))
        } else {
            let z = u - 0.5;
            c0_mid + z * (c1_mid + z * (c2_mid + c3_mid * z))
        }
    };

    let tolerance = PARAMETER_TOLERANCE * hi;
    let mut u = if hi == 0.5 {
        let x_half = 0.5 + 0.375 * skew;
        if x_half > 0.0 {
            (0.5 * target.from_left / x_half).clamp(0.01, 0.49)
        } else {
            0.25
        }
    } else {
        hi * 0.5
    };
    let mut previous_step = hi;
    let mut newton_budget = 14;
    let mut iterations = 0;

    // Forty midpoint steps suffice for 1e-12. Fourteen additional Newton steps
    // bound the work even when a sequence of Newton steps barely moves one bracket end.
    while hi - lo > tolerance {
        iterations += 1;
        let residual = eval_residual(u);
        let v = 1.0 - u;
        let middle = 2.0 * u - 1.0;
        let derivative =
            d_mid * u * v + d_left * v * v + d_right * u * u + d_triple * middle * middle;
        let step = if derivative >= MIN_NEWTON_DERIVATIVE {
            residual / derivative
        } else {
            f64::INFINITY
        };
        let step_abs = step.abs();
        if step_abs <= tolerance || step * step * 6.0 <= tolerance * derivative {
            // Verify a narrow bracket around the converged Newton estimate. By IVT on
            // the monotone cubic, opposite-signed endpoints certify the root within
            // `0.98 * tolerance` even when probing one Newton iteration early.
            let probe = if step_abs <= tolerance {
                u
            } else {
                (u - step).clamp(lo, hi)
            };
            let half = tolerance * 0.49;
            let near_lo = lo.max(probe - half);
            let near_hi = hi.min(probe + half);
            if eval_residual(near_lo) <= 0.0 && eval_residual(near_hi) >= 0.0 {
                return (near_lo.midpoint(near_hi), iterations);
            }
        }

        if residual < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        let candidate = u - step;
        if newton_budget > 0 && candidate > lo && candidate < hi && step_abs <= 0.5 * previous_step
        {
            newton_budget -= 1;
            previous_step = step_abs;
            u = candidate;
        } else {
            previous_step = (hi - lo) * 0.5;
            u = lo + previous_step;
        }
    }
    (lo.midpoint(hi), iterations)
}

#[allow(clippy::float_cmp)] // Preserve the exact values at both endpoints.
#[inline]
pub(crate) fn lerp(left: f64, right: f64, u: f64) -> f64 {
    if u == 0.0 || left == right {
        return left;
    }
    if u == 1.0 {
        return right;
    }
    let delta = right - left;
    if delta.is_finite() {
        // Anchor the interpolation at the nearer endpoint to retain small offsets.
        if u <= 0.5 {
            left + u * delta
        } else {
            right - (1.0 - u) * delta
        }
    } else {
        (1.0 - u) * left + u * right
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CubicValue {
    left: f64,
    right: f64,
    out_dv: f64,
    in_dv: f64,
}

impl CubicValue {
    #[inline]
    pub(crate) fn new(left: f64, right: f64, out_dv: f64, in_dv: f64) -> Self {
        Self {
            left,
            right,
            out_dv,
            in_dv,
        }
    }

    #[inline]
    pub(crate) fn at(self, u: f64) -> f64 {
        self.at_parameter([u, 1.0 - u])
    }

    #[inline]
    pub(crate) fn at_parameter(self, [u, v]: [f64; 2]) -> f64 {
        let chord = if u <= 0.5 {
            lerp(self.left, self.right, u * u * (1.0 + 2.0 * v))
        } else {
            lerp(self.right, self.left, v * v * (1.0 + 2.0 * u))
        };
        let handle = if u <= 0.5 {
            lerp(self.out_dv, self.in_dv, u)
        } else {
            lerp(self.in_dv, self.out_dv, v)
        };
        chord + 3.0 * u * v * handle
    }

    fn extrema(self) -> [Option<f64>; 2] {
        let (a, b, c) = (self.out_dv, self.right - self.left, -self.in_dv);
        let scale = a.abs().max(b.abs()).max(c.abs());
        if scale == 0.0 {
            return [None; 2];
        }
        let (a, b, c) = if scale.is_finite() {
            (a / scale, b / scale, c / scale)
        } else {
            let scale = f64::MAX;
            (a / scale, self.right / scale - self.left / scale, c / scale)
        };
        let middle = b - a - c;
        quadratic_roots(a - 2.0 * middle + c, 2.0 * (middle - a), a)
    }

    pub(crate) fn derivative_third(self, [u, v]: [f64; 2]) -> f64 {
        let middle_weight = 2.0 * u * v;
        let delta = self.right - self.left;
        let chord = if delta.is_finite() {
            middle_weight * delta
        } else {
            middle_weight * self.right - middle_weight * self.left
        };
        chord + v * (v - 2.0 * u) * self.out_dv - u * (u - 2.0 * v) * self.in_dv
    }
}

fn quadratic_roots(a: f64, b: f64, c: f64) -> [Option<f64>; 2] {
    if a == 0.0 {
        return [if b == 0.0 { None } else { Some(-c / b) }, None];
    }
    let discriminant = libm::fma(-4.0 * a, c, b * b);
    if discriminant < 0.0 {
        return [None; 2];
    }
    if discriminant == 0.0 {
        return [Some(-0.5 * b / a), None];
    }
    // Pick the sign that adds magnitudes, then use the product of the roots.
    let q = -0.5 * (b + libm::sqrt(discriminant).copysign(b));
    [Some(q / a), Some(c / q)]
}

impl SpanValueBounds {
    pub(super) fn from_values(a: f64, b: f64) -> Self {
        Self {
            min_v: a.min(b),
            max_v: a.max(b),
        }
    }

    pub(super) fn include(&mut self, value: f64) {
        self.min_v = self.min_v.min(value);
        self.max_v = self.max_v.max(value);
    }
}

/// Computes the exact vertical bounds of a span, including any interior extrema.
#[inline]
pub fn span_value_bounds(
    t0: Tick,
    left_out_val: f64,
    left_tangent: &KeyTangent,
    t1: Tick,
    right_in_val: f64,
    right_tangent: &KeyTangent,
) -> SpanValueBounds {
    match left_tangent.interpolation {
        Interpolation::Constant | Interpolation::Linear => {
            SpanValueBounds::from_values(left_out_val, right_in_val)
        }
        Interpolation::CubicBezier => {
            let min_v = left_out_val.min(right_in_val);
            let max_v = left_out_val.max(right_in_val);
            let p1 = left_out_val + left_tangent.out_dv;
            let p2 = right_in_val + right_tangent.in_dv;
            // Bernstein convex-hull + handle-contraction fast path: monotone handle
            // clamping only contracts control points toward their knots, so raw control
            // points within [min_v, max_v] guarantee exact bounds with zero root solving.
            if p1 >= min_v && p1 <= max_v && p2 >= min_v && p2 <= max_v {
                return SpanValueBounds { min_v, max_v };
            }
            let span =
                t1.0.checked_sub(t0.0)
                    .map_or_else(|| t1.diff_i128(t0) as f64, |d| d as f64);
            let (out, incoming) = span_handles(span, left_tangent, right_tangent);
            let c1 = left_out_val + out.1;
            let c2 = right_in_val + incoming.1;
            if c1 >= min_v && c1 <= max_v && c2 >= min_v && c2 <= max_v {
                return SpanValueBounds { min_v, max_v };
            }
            let curve = CubicValue::new(left_out_val, right_in_val, out.1, incoming.1);
            let mut bounds = SpanValueBounds { min_v, max_v };
            for u in curve.extrema().into_iter().flatten() {
                if 0.0 < u && u < 1.0 {
                    bounds.include(curve.at(u));
                }
            }
            bounds
        }
        Interpolation::Easing(spec) => {
            let range = easing_bounds(spec, 0.0, 1.0);
            SpanValueBounds::from_values(
                lerp(left_out_val, right_in_val, range.min_v),
                lerp(left_out_val, right_in_val, range.max_v),
            )
        }
    }
}

/// Computes vertical bounds on a closed parameter interval within a span.
///
/// For Bezier spans pass cubic parameters from [`bezier_parameter_at_real`]. For other
/// interpolation modes pass normalized time. Bounds include the supplied value at each
/// included knot, even for a constant span with a different value at its right knot.
#[allow(clippy::too_many_arguments)]
pub fn span_value_bounds_subinterval(
    t0: Tick,
    left_out_val: f64,
    left_tangent: &KeyTangent,
    t1: Tick,
    right_in_val: f64,
    right_tangent: &KeyTangent,
    u_lo: f64,
    u_hi: f64,
) -> SpanValueBounds {
    let lo = u_lo.min(u_hi).clamp(0.0, 1.0);
    let hi = u_lo.max(u_hi).clamp(0.0, 1.0);
    match left_tangent.interpolation {
        Interpolation::Constant => {
            let at = |u| if u < 1.0 { left_out_val } else { right_in_val };
            SpanValueBounds::from_values(at(lo), at(hi))
        }
        Interpolation::Linear => SpanValueBounds::from_values(
            lerp(left_out_val, right_in_val, lo),
            lerp(left_out_val, right_in_val, hi),
        ),
        Interpolation::Easing(spec) => {
            let range = easing_bounds(spec, lo, hi);
            SpanValueBounds::from_values(
                lerp(left_out_val, right_in_val, range.min_v),
                lerp(left_out_val, right_in_val, range.max_v),
            )
        }
        Interpolation::CubicBezier => {
            let (out, incoming) =
                span_handles(t1.diff_i128(t0) as f64, left_tangent, right_tangent);
            let curve = CubicValue::new(left_out_val, right_in_val, out.1, incoming.1);
            let mut bounds = SpanValueBounds::from_values(curve.at(lo), curve.at(hi));
            for u in curve.extrema().into_iter().flatten() {
                if lo < u && u < hi {
                    bounds.include(curve.at(u));
                }
            }
            bounds
        }
    }
}

/// Returns the distinct interior roots of the cubic's signed curvature numerator, in order.
/// Points are `[time, value]` in local coordinates. A straight cubic has no isolated roots.
pub fn cubic_inflections(points: [[f64; 2]; 4]) -> [Option<f64>; 2] {
    let [mut d0, mut d1, mut d2] = core::array::from_fn(|i| {
        core::array::from_fn::<_, 2, _>(|axis| points[i + 1][axis] - points[i][axis])
    });
    // Independent axis scaling preserves the roots and keeps the cross products finite.
    for axis in 0..2 {
        let scale = d0[axis].abs().max(d1[axis].abs()).max(d2[axis].abs());
        if scale != 0.0 {
            d0[axis] /= scale;
            d1[axis] /= scale;
            d2[axis] /= scale;
        }
    }
    let cross = |a: [f64; 2], b: [f64; 2]| a[0] * b[1] - a[1] * b[0];
    let c0 = cross(d0, d1);
    let c1 = cross(d0, d2);
    let c2 = cross(d1, d2);
    let roots = quadratic_roots(c0 - c1 + c2, c1 - 2.0 * c0, c0);
    let mut roots = roots.into_iter().flatten().filter(|&u| u > 0.0 && u < 1.0);
    match (roots.next(), roots.next()) {
        (Some(a), Some(b)) if a > b => [Some(b), Some(a)],
        (a, b) => [a, b],
    }
}

/// Splits a planar cubic at `u` in `[0, 1]` with De Casteljau interpolation.
pub fn de_casteljau_split_at_u(points: [[f64; 2]; 4], u: f64) -> ([[f64; 2]; 4], [[f64; 2]; 4]) {
    let mix = |a: [f64; 2], b: [f64; 2]| core::array::from_fn(|i| lerp(a[i], b[i], u));
    let [p0, p1, p2, p3] = points;
    let (p01, p12, p23) = (mix(p0, p1), mix(p1, p2), mix(p2, p3));
    let (p012, p123) = (mix(p01, p12), mix(p12, p23));
    let knot = mix(p012, p123);
    ([p0, p01, p012, knot], [knot, p123, p23, p3])
}

/// The inserted key and replacement handles, as key-relative `(dt, dv)` pairs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BreakdownSpan {
    pub left_out_handle: (f64, f64),
    pub value: f64,
    pub in_handle: (f64, f64),
    pub out_handle: (f64, f64),
    pub right_in_handle: (f64, f64),
}

/// Computes the De Casteljau subdivision of a cubic span at an interior tick.
///
/// Child handles preserve the geometry of the parent after its span clamp. For
/// crossed time controls a child handle can reach past the child's opposite knot.
/// Applying an independent span clamp to such a child changes the subdivision.
pub fn insert_breakdown_span(
    t0: Tick,
    left_out_val: f64,
    left: &KeyTangent,
    t1: Tick,
    right_in_val: f64,
    right: &KeyTangent,
    at: Tick,
) -> Option<BreakdownSpan> {
    if at <= t0 || at >= t1 || left.interpolation != Interpolation::CubicBezier {
        return None;
    }
    let span = t1.diff_i128(t0) as f64;
    let (out, incoming) = span_handles(span, left, right);
    let start = TickReal::from_tick(t0);
    let end = TickReal::from_tick(t1);
    let time = TickReal::from_tick(at);
    let a = 0.0 + out.0 / span;
    let b = 0.0 - incoming.0 / span;
    let [u, v] = parameter(a, b, start, end, time, time.diff_f64(start) / span);
    let curve = CubicValue::new(left_out_val, right_in_val, out.1, incoming.1);
    // In the final De Casteljau step F = (1-u)D + uE, so the new offsets
    // are -u(E-D) and (1-u)(E-D). Compute E-D directly to avoid subtraction
    // between nearly equal absolute coordinates at a large tick or value origin.
    let dx = if u <= 0.5 {
        time_derivative(a, b, u)
    } else {
        time_derivative(b, a, v)
    } / 3.0
        * span;
    let dy = curve.derivative_third([u, v]);
    Some(BreakdownSpan {
        left_out_handle: (u * out.0, u * out.1),
        value: curve.at_parameter([u, v]),
        in_handle: (-u * dx, -u * dy),
        out_handle: (v * dx, v * dy),
        right_in_handle: (v * incoming.0, v * incoming.1),
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn ratio(s: f64) -> SpanRatio {
        SpanRatio {
            from_left: s,
            from_mid: s - 0.5,
            to_right: 1.0 - s,
        }
    }

    #[test]
    fn triple_root_inversion_stays_within_fifty_four_iterations() {
        for power in 1..=62 {
            let step = libm::exp2(-f64::from(power));
            for sign in [-1.0, 1.0] {
                let offset = sign * step;
                let target = SpanRatio {
                    from_mid: offset,
                    ..ratio(0.5 + offset)
                };
                let (u, iterations) = invert_time(1.0, 1.0, target);
                assert!((u - (0.5 + libm::cbrt(0.25 * offset))).abs() <= 1e-12);
                assert!(iterations <= 54);
            }
        }
    }

    #[test]
    fn zero_incoming_handle_near_right_endpoint_avoids_negative_zero_infinity() {
        let left = KeyTangent {
            in_dt: 0.0,
            in_dv: 0.0,
            out_dt: 32.0,
            out_dv: -1.342_600_472_169_202_2,
            interpolation: Interpolation::CubicBezier,
            tangent_mode: super::super::TangentMode::Free,
            flags: super::super::TangentFlags::WEIGHTED,
        };
        let right = KeyTangent {
            in_dt: 0.0,
            in_dv: 0.0,
            out_dt: 0.0,
            out_dv: 0.0,
            interpolation: Interpolation::Linear,
            tangent_mode: super::super::TangentMode::AutoClamped,
            flags: super::super::TangentFlags::empty(),
        };
        let eval_t = TickReal::from_tick(Tick(90));
        let value = eval_span_at_real(Tick(0), 6.0507, &left, Tick(91), 12.75, &right, eval_t);
        assert!(value.is_finite(), "evaluated non-finite value {value}");
        assert!(
            (6.0..=13.0).contains(&value),
            "unexpected cubic value {value} near right endpoint"
        );
        let u = bezier_parameter_at_real(Tick(0), &left, Tick(91), &right, eval_t);
        assert!(u.is_finite() && (0.0..=1.0).contains(&u), "invalid u={u}");
        let (inv_u, iterations) = invert_time(-0.0, 32.0 / 91.0, ratio(1.0 / 91.0));
        assert!(
            inv_u.is_finite() && (0.0..=1.0).contains(&inv_u) && iterations <= 54,
            "negative zero handle poisoned inversion: u={inv_u}, iters={iterations}"
        );
        let split =
            insert_breakdown_span(Tick(0), 6.0507, &left, Tick(91), 12.75, &right, Tick(90))
                .expect("insert_breakdown_span near right endpoint");
        assert!(split.value.is_finite());
    }

    proptest! {
        #[test]
        fn inversion_has_a_bounded_iteration_count(a in 0.0..=1.0, b in 0.0..=1.0, s in 0.0..=1.0) {
            let (_, iterations) = invert_time(a, b, ratio(s));
            prop_assert!(iterations <= 54);
        }
    }
}
