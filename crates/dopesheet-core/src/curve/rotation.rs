use core::f64::consts::{PI, TAU};

use crate::error::{CoreError, Result};
use crate::eval::rotation_eval::PreparedQuatEdge;
use crate::time::{Tick, TickReal};

use super::bezier::lerp;
use super::{AngleUnit, EulerOrder, QuatInterp};

const SLERP_LINEAR_DOT: f64 = 1.0 - 1e-8;

/// Validates and unit-normalizes a finite non-zero quaternion `[x, y, z, w]`.
#[inline]
pub fn normalize_quat(q: [f64; 4]) -> Result<[f64; 4]> {
    let len_sq = quat_dot(q, q);
    if len_sq > 1e-200 && len_sq < 1e200 {
        let inv = 1.0 / libm::sqrt(len_sq);
        return Ok([q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv]);
    }
    if !q.iter().all(|c| c.is_finite()) {
        return Err(CoreError::InvalidQuaternion);
    }
    let scale = q.into_iter().map(f64::abs).fold(0.0, f64::max);
    if scale == 0.0 {
        return Err(CoreError::InvalidQuaternion);
    }
    let scaled = q.map(|c| c / scale);
    let inv = 1.0 / libm::sqrt(quat_dot(scaled, scaled));
    Ok([
        scaled[0] * inv,
        scaled[1] * inv,
        scaled[2] * inv,
        scaled[3] * inv,
    ])
}

/// Dot product of two quaternions.
#[inline]
pub fn quat_dot(a: [f64; 4], b: [f64; 4]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

/// Hamilton product of two quaternions in `[x, y, z, w]` order.
#[inline]
pub fn quat_mul([lx, ly, lz, lw]: [f64; 4], [rx, ry, rz, rw]: [f64; 4]) -> [f64; 4] {
    [
        lw * rx + lx * rw + ly * rz - lz * ry,
        lw * ry - lx * rz + ly * rw + lz * rx,
        lw * rz + lx * ry - ly * rx + lz * rw,
        lw * rw - lx * rx - ly * ry - lz * rz,
    ]
}

/// Quaternion conjugate, which is also the inverse of a unit quaternion.
#[inline]
pub fn quat_conj([x, y, z, w]: [f64; 4]) -> [f64; 4] {
    [-x, -y, -z, w]
}

#[inline]
fn length([x, y, z]: [f64; 3]) -> f64 {
    let len_sq = x * x + y * y + z * z;
    if len_sq > 1e-200 && len_sq < 1e200 {
        libm::sqrt(len_sq)
    } else if len_sq == 0.0 {
        0.0
    } else {
        libm::hypot(libm::hypot(x, y), z)
    }
}

/// Logarithm of a unit quaternion, returning a 3-vector of half-angle coordinates.
/// At the antipode of the identity the positive X axis resolves the ambiguity.
#[inline]
pub fn quat_log([x, y, z, w]: [f64; 4]) -> [f64; 3] {
    let norm = length([x, y, z]);
    if norm == 0.0 {
        return [if w < 0.0 { PI } else { 0.0 }, 0.0, 0.0];
    }
    let scale = libm::atan2(norm, w) / norm;
    [x * scale, y * scale, z * scale]
}

/// Exponential of a pure-imaginary quaternion in half-angle coordinates.
#[inline]
pub fn quat_exp([x, y, z]: [f64; 3]) -> [f64; 4] {
    let angle = length([x, y, z]);
    if angle == 0.0 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let (sin, cos) = libm::sincos(angle);
    let scale = sin / angle;
    [x * scale, y * scale, z * scale, cos]
}

fn canonical_negative(q: [f64; 4]) -> bool {
    q.into_iter()
        .find(|&component| component != 0.0)
        .is_some_and(|component| component < 0.0)
}

fn align_hemisphere_with_dot(from: [f64; 4], to: [f64; 4]) -> ([f64; 4], f64) {
    let dot = quat_dot(from, to);
    // With orthogonal endpoints, use the same representatives in either traversal
    // direction. Negating either input changes at most the overall output sign.
    if dot < 0.0 || (dot == 0.0 && canonical_negative(from) != canonical_negative(to)) {
        ([-to[0], -to[1], -to[2], -to[3]], -dot)
    } else {
        (to, dot)
    }
}

fn align_hemisphere(from: [f64; 4], to: [f64; 4]) -> [f64; 4] {
    align_hemisphere_with_dot(from, to).0
}

/// Interpolates unit quaternions over the shortest arc, selecting signs per edge.
/// The result at `u = 1` is the sign-aligned representative of `to`.
#[inline]
pub fn quat_slerp(from: [f64; 4], to: [f64; 4], u: f64) -> [f64; 4] {
    let (aligned, dot) = align_hemisphere_with_dot(from, to);
    slerp_lifted_with_dot(from, aligned, dot, u)
}

// Interpolate between already chosen representatives on S³.
#[inline]
fn slerp_lifted(from: [f64; 4], to: [f64; 4], u: f64) -> [f64; 4] {
    slerp_lifted_with_dot(from, to, quat_dot(from, to), u)
}

#[inline]
fn slerp_lifted_with_dot(from: [f64; 4], to: [f64; 4], raw_dot: f64, u: f64) -> [f64; 4] {
    if u <= 0.0 {
        return from;
    }
    if u >= 1.0 {
        return to;
    }
    let dot = raw_dot.clamp(-1.0, 1.0);
    let q = if dot > SLERP_LINEAR_DOT {
        [
            lerp(from[0], to[0], u),
            lerp(from[1], to[1], u),
            lerp(from[2], to[2], u),
            lerp(from[3], to[3], u),
        ]
    } else {
        let angle = libm::acos(dot);
        let a = libm::sin((1.0 - u) * angle);
        let b = libm::sin(u * angle);
        // The common sin(angle) denominator cancels on normalization.
        [
            a * from[0] + b * to[0],
            a * from[1] + b * to[1],
            a * from[2] + b * to[2],
            a * from[3] + b * to[3],
        ]
    };
    normalize_quat(q).unwrap_or(from)
}

/// Computes the inner Squad control at `center` for positive adjacent tick spans.
/// An endpoint without a positive span on each side uses its key orientation.
#[inline]
pub fn quat_squad_inner_tangent(
    previous: [f64; 4],
    center: [f64; 4],
    next: [f64; 4],
    dt_prev: f64,
    dt_next: f64,
) -> [f64; 4] {
    if dt_prev <= 0.0 || dt_next <= 0.0 {
        return center;
    }
    let inverse = quat_conj(center);
    let left = quat_log(quat_mul(inverse, align_hemisphere(center, previous)));
    let right = quat_log(quat_mul(inverse, align_hemisphere(center, next)));
    squad_tangent_from_logs(center, left, right, dt_prev, dt_next)
}

#[inline]
fn squad_tangent_from_logs(
    center: [f64; 4],
    left: [f64; 3],
    right: [f64; 3],
    dt_prev: f64,
    dt_next: f64,
) -> [f64; 4] {
    // Equate the two time derivatives at the knot. Each logarithm is weighted
    // by the opposite edge's duration because its velocity is divided by its own.
    let inv_total = -0.5 / (dt_prev + dt_next);
    let lw = dt_next * inv_total;
    let rw = dt_prev * inv_total;
    let offset = [
        lw * left[0] + rw * right[0],
        lw * left[1] + rw * right[1],
        lw * left[2] + rw * right[2],
    ];
    quat_mul(center, quat_exp(offset))
}

#[inline]
fn tick_diff_f64(later: Tick, earlier: Tick) -> f64 {
    later
        .0
        .checked_sub(earlier.0)
        .map_or_else(|| later.diff_i128(earlier) as f64, |d| d as f64)
}

/// Evaluates the glTF-style four-component cubic between unit quaternions with
/// derivatives in units per tick.
/// Quaternion signs are preserved throughout the polynomial, including the endpoints.
/// A near-zero polynomial falls back to shortest-path spherical interpolation.
pub fn eval_quat_hermite(
    q0: [f64; 4],
    out_t0: [f64; 4],
    q1: [f64; 4],
    in_t1: [f64; 4],
    dt_ticks: f64,
    u: f64,
) -> [f64; 4] {
    eval_quat_hermite_parameter(q0, out_t0, q1, in_t1, dt_ticks, [u, 1.0 - u])
}

pub(crate) fn eval_quat_hermite_span(
    start: (Tick, [f64; 4]),
    out_t0: [f64; 4],
    end: (Tick, [f64; 4]),
    in_t1: [f64; 4],
    time: TickReal,
) -> [f64; 4] {
    PreparedQuatEdge::prepare(
        None,
        start,
        end,
        None,
        QuatInterp::CubicHermite,
        [out_t0, in_t1],
    )
    .sample(time)
}

fn eval_quat_hermite_parameter(
    q0: [f64; 4],
    out_t0: [f64; 4],
    q1: [f64; 4],
    in_t1: [f64; 4],
    dt_ticks: f64,
    [u, v]: [f64; 2],
) -> [f64; 4] {
    if u <= 0.0 {
        return q0;
    }
    if v <= 0.0 {
        return q1;
    }
    let h00 = (1.0 + 2.0 * u) * v * v;
    let h01 = (1.0 + 2.0 * v) * u * u;
    let h10 = u * v * v;
    let h11 = -u * u * v;
    let base: [f64; 4] = core::array::from_fn(|i| h00 * q0[i] + h01 * q1[i]);
    // Sum the derivative terms before applying the duration. Each coefficient
    // has magnitude below one, so even extreme finite tangents can cancel.
    let derivatives: [f64; 4] = core::array::from_fn(|i| h10 * out_t0[i] + h11 * in_t1[i]);
    let q = core::array::from_fn(|i| base[i] + dt_ticks * derivatives[i]);
    if quat_dot(q, q) >= 1e-24
        && let Ok(unit) = normalize_quat(q)
    {
        return unit;
    }
    if q.iter().any(|component| !component.is_finite()) {
        // Factor the duration out of an overflowing polynomial. Normalization
        // preserves its direction without multiplying the derivatives again.
        let time_scale = dt_ticks.abs().max(1.0);
        let signed_scale = dt_ticks / time_scale;
        let scaled = core::array::from_fn(|i| base[i] / time_scale + signed_scale * derivatives[i]);
        if let Ok(unit) = normalize_quat(scaled) {
            return unit;
        }
    }
    quat_slerp(q0, q1, u)
}

/// Evaluates an edge of a quaternion track with unit inputs and ordered ticks.
/// `previous` and `next` supply adjacent samples for Squad. Omit a neighbor at an
/// open endpoint, or pass its time in the neighboring cycle for a cyclic edge.
/// Hermite edges use zero derivatives here. Track evaluation uses the authored derivatives.
pub fn eval_quat_edge(
    previous: Option<(Tick, [f64; 4])>,
    start: (Tick, [f64; 4]),
    end: (Tick, [f64; 4]),
    next: Option<(Tick, [f64; 4])>,
    time: TickReal,
    interpolation: QuatInterp,
) -> [f64; 4] {
    if interpolation == QuatInterp::CubicHermite {
        return eval_quat_hermite_span(start, [0.0; 4], end, [0.0; 4], time);
    }
    PreparedQuatEdge::prepare(previous, start, end, next, interpolation, [[0.0; 4]; 2]).sample(time)
}

impl PreparedQuatEdge {
    pub(crate) fn prepare(
        previous: Option<(Tick, [f64; 4])>,
        start: (Tick, [f64; 4]),
        end: (Tick, [f64; 4]),
        next: Option<(Tick, [f64; 4])>,
        interpolation: QuatInterp,
        [out_t0, in_t1]: [[f64; 4]; 2],
    ) -> Self {
        let dt_ticks = tick_diff_f64(end.0, start.0);
        // Multiplication by a power of two preserves the division's rounding.
        // Other reciprocals round before the multiply, which can change the sample.
        let inv_span =
            if dt_ticks > 0.0 && dt_ticks.to_bits().trailing_zeros() >= f64::MANTISSA_DIGITS - 1 {
                1.0 / dt_ticks
            } else {
                0.0
            };
        let mut edge = Self {
            t0: start.0,
            t1: end.0,
            inv_span,
            dt_ticks,
            q0: start.1,
            q1: end.1,
            c0: out_t0,
            c1: in_t1,
            edge_dot: 0.0,
            control_dot: 0.0,
            interpolation,
        };
        if interpolation != QuatInterp::CubicHermite {
            (edge.q1, edge.edge_dot) = align_hemisphere_with_dot(edge.q0, edge.q1);
        }
        if interpolation == QuatInterp::Squad {
            (edge.c0, edge.c1) = squad_controls(previous, start, (end.0, edge.q1), next, dt_ticks);
            edge.control_dot = quat_dot(edge.c0, edge.c1);
        }
        edge
    }

    #[inline]
    pub(crate) fn sample(&self, time: TickReal) -> [f64; 4] {
        let from_time = TickReal::from_tick(self.t0);
        if time <= from_time {
            return self.q0;
        }
        let to_time = TickReal::from_tick(self.t1);
        if time >= to_time {
            return self.q1;
        }
        if self.interpolation == QuatInterp::Constant {
            return self.q0;
        }
        let from_start = time.diff_f64(from_time);
        if self.interpolation == QuatInterp::CubicHermite {
            let to_end = to_time.diff_f64(time);
            let uv = if from_start <= to_end {
                let u = self.ratio(from_start);
                [u, 1.0 - u]
            } else {
                let v = self.ratio(to_end);
                [1.0 - v, v]
            };
            return eval_quat_hermite_parameter(
                self.q0,
                self.c0,
                self.q1,
                self.c1,
                self.dt_ticks,
                uv,
            );
        }
        let u = self.ratio(from_start);
        let edge = slerp_lifted_with_dot(self.q0, self.q1, self.edge_dot, u);
        if self.interpolation != QuatInterp::Squad {
            return edge;
        }
        // Keep the controls in the lift selected by the key edge. Flipping a
        // control independently can change the derivative at a knot.
        let control = if self.control_dot < -SLERP_LINEAR_DOT {
            let midpoint = slerp_lifted_with_dot(self.q0, self.q1, self.edge_dot, 0.5);
            if u < 0.5 {
                slerp_lifted(self.c0, midpoint, 2.0 * u)
            } else {
                slerp_lifted(midpoint, self.c1, 2.0 * u - 1.0)
            }
        } else {
            slerp_lifted_with_dot(self.c0, self.c1, self.control_dot, u)
        };
        slerp_lifted(edge, control, 2.0 * u * (1.0 - u))
    }

    #[inline]
    fn ratio(&self, distance: f64) -> f64 {
        if self.inv_span > 0.0 {
            distance * self.inv_span
        } else {
            distance / self.dt_ticks
        }
    }
}

fn squad_controls(
    previous: Option<(Tick, [f64; 4])>,
    start: (Tick, [f64; 4]),
    (end_time, to): (Tick, [f64; 4]),
    next: Option<(Tick, [f64; 4])>,
    dt: f64,
) -> ([f64; 4], [f64; 4]) {
    // Share the interior edge logarithm between both endpoint Squad tangents:
    // since `to` is hemisphere-aligned to `start`, `log(to^-1 * start) == -log(start^-1 * to)`.
    let previous = previous
        .map(|(tick, quat)| (tick_diff_f64(start.0, tick), quat))
        .filter(|&(duration, _)| duration > 0.0);
    let next = next
        .map(|(tick, quat)| (tick_diff_f64(tick, end_time), quat))
        .filter(|&(duration, _)| duration > 0.0);
    if dt <= 0.0 {
        return (start.1, to);
    }
    let edge_log = if previous.is_some() || next.is_some() {
        quat_log(quat_mul(quat_conj(start.1), to))
    } else {
        [0.0; 3]
    };
    let from_control = previous.map_or(start.1, |(dt_prev, quat)| {
        let left_log = quat_log(quat_mul(
            quat_conj(start.1),
            align_hemisphere(start.1, quat),
        ));
        squad_tangent_from_logs(start.1, left_log, edge_log, dt_prev, dt)
    });
    let to_control = next.map_or(to, |(dt_next, quat)| {
        let left_log = [-edge_log[0], -edge_log[1], -edge_log[2]];
        let right_log = quat_log(quat_mul(quat_conj(to), align_hemisphere(to, quat)));
        squad_tangent_from_logs(to, left_log, right_log, dt, dt_next)
    });
    (from_control, to_control)
}

impl EulerOrder {
    fn axes(self) -> ([usize; 3], bool) {
        match self {
            Self::Xyz => ([0, 1, 2], false),
            Self::Xzy => ([0, 2, 1], true),
            Self::Yxz => ([1, 0, 2], true),
            Self::Yzx => ([1, 2, 0], false),
            Self::Zxy => ([2, 0, 1], false),
            Self::Zyx => ([2, 1, 0], true),
        }
    }
}

/// Converts angles stored as `[x, y, z]` to a quaternion using the given axis order.
#[inline]
pub fn euler_to_quat(euler: [f64; 3], order: EulerOrder, unit: AngleUnit) -> [f64; 4] {
    let scale = match unit {
        AngleUnit::Degrees => 0.5 * (PI / 180.0),
        AngleUnit::Radians => 0.5,
    };
    let (sx, cx) = libm::sincos(euler[0] * scale);
    let (sy, cy) = libm::sincos(euler[1] * scale);
    let (sz, cz) = libm::sincos(euler[2] * scale);
    // Fixed-axis (extrinsic) composition `q_k * q_j * q_i` for `order.axes() = [i, j, k]`.
    match order {
        EulerOrder::Xyz => [
            sx * cy * cz - cx * sy * sz,
            cx * sy * cz + sx * cy * sz,
            cx * cy * sz - sx * sy * cz,
            cx * cy * cz + sx * sy * sz,
        ],
        EulerOrder::Xzy => [
            sx * cy * cz + cx * sy * sz,
            cx * sy * cz + sx * cy * sz,
            cx * cy * sz - sx * sy * cz,
            cx * cy * cz - sx * sy * sz,
        ],
        EulerOrder::Yxz => [
            sx * cy * cz - cx * sy * sz,
            cx * sy * cz + sx * cy * sz,
            cx * cy * sz + sx * sy * cz,
            cx * cy * cz - sx * sy * sz,
        ],
        EulerOrder::Yzx => [
            sx * cy * cz - cx * sy * sz,
            cx * sy * cz - sx * cy * sz,
            cx * cy * sz + sx * sy * cz,
            cx * cy * cz + sx * sy * sz,
        ],
        EulerOrder::Zxy => [
            sx * cy * cz + cx * sy * sz,
            cx * sy * cz - sx * cy * sz,
            cx * cy * sz - sx * sy * cz,
            cx * cy * cz + sx * sy * sz,
        ],
        EulerOrder::Zyx => [
            sx * cy * cz + cx * sy * sz,
            cx * sy * cz - sx * cy * sz,
            cx * cy * sz + sx * sy * cz,
            cx * cy * cz - sx * sy * sz,
        ],
    }
}

/// Converts a unit quaternion to principal Euler angles stored as `[x, y, z]`.
/// At gimbal lock the last axis in `order` is set to zero.
#[inline]
pub fn quat_to_euler(quat: [f64; 4], order: EulerOrder, unit: AngleUnit) -> [f64; 3] {
    let [x, y, z, w] = quat;
    let matrix = [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - z * w),
            2.0 * (x * z + y * w),
        ],
        [
            2.0 * (x * y + z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - x * w),
        ],
        [
            2.0 * (x * z - y * w),
            2.0 * (y * z + x * w),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ];
    let ([first, middle, last], odd) = order.axes();
    let m_ff = matrix[first][first];
    let m_mf = matrix[middle][first];
    let cos_middle = libm::sqrt(m_ff * m_ff + m_mf * m_mf);
    let mut euler = [0.0; 3];
    if cos_middle > 1e-8 {
        euler[first] = libm::atan2(matrix[last][middle], matrix[last][last]);
        euler[last] = libm::atan2(m_mf, m_ff);
    } else {
        euler[first] = libm::atan2(-matrix[middle][last], matrix[middle][middle]);
    }
    euler[middle] = libm::atan2(-matrix[last][first], cos_middle);
    if odd {
        euler = [-euler[0], -euler[1], -euler[2]];
    }
    match unit {
        AngleUnit::Degrees => {
            const RAD_TO_DEG: f64 = 180.0 / PI;
            [
                euler[0] * RAD_TO_DEG,
                euler[1] * RAD_TO_DEG,
                euler[2] * RAD_TO_DEG,
            ]
        }
        AngleUnit::Radians => euler,
    }
}

/// Unwraps a sequence of angles in place so adjacent samples differ by at most
/// half a turn. Exact half turns retain their direction. Non-finite samples
/// delimit sequences and are left in place.
pub fn euler_unroll_filter(angles: &mut [f64], unit: AngleUnit) {
    let turn = match unit {
        AngleUnit::Degrees => 360.0,
        AngleUnit::Radians => TAU,
    };
    let mut previous: Option<(f64, f64)> = None;
    for angle in angles {
        let original = *angle;
        if !original.is_finite() {
            previous = None;
            continue;
        }
        if let Some((raw, unrolled)) = previous {
            let difference = original - raw;
            let mut delta = if difference.is_finite() {
                libm::fmod(difference, turn)
            } else {
                libm::fmod(libm::fmod(original, turn) - libm::fmod(raw, turn), turn)
            };
            if delta.abs() > 0.5 * turn {
                delta -= turn.copysign(delta);
            }
            *angle = unrolled + delta;
        }
        previous = Some((original, *angle));
    }
}
