use core::f64::consts::{PI, TAU};

use crate::error::{CoreError, Result};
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

fn length([x, y, z]: [f64; 3]) -> f64 {
    libm::hypot(libm::hypot(x, y), z)
}

/// Logarithm of a unit quaternion, returning a 3-vector of half-angle coordinates.
/// At the antipode of the identity the positive X axis resolves the ambiguity.
pub fn quat_log([x, y, z, w]: [f64; 4]) -> [f64; 3] {
    let vector = [x, y, z];
    let norm = length(vector);
    if norm == 0.0 {
        return [if w < 0.0 { PI } else { 0.0 }, 0.0, 0.0];
    }
    let angle = libm::atan2(norm, w);
    vector.map(|c| (c / norm) * angle)
}

/// Exponential of a pure-imaginary quaternion in half-angle coordinates.
pub fn quat_exp(v: [f64; 3]) -> [f64; 4] {
    let angle = length(v);
    if angle == 0.0 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let (sin, cos) = libm::sincos(angle);
    let [x, y, z] = v.map(|c| (c / angle) * sin);
    [x, y, z, cos]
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
    // Equate the two time derivatives at the knot. Each logarithm is weighted
    // by the opposite edge's duration because its velocity is divided by its own.
    let left_weight = dt_next / (dt_prev + dt_next);
    let right_weight = dt_prev / (dt_prev + dt_next);
    let offset = core::array::from_fn(|i| -0.5 * (left_weight * left[i] + right_weight * right[i]));
    quat_mul(center, quat_exp(offset))
}

/// Evaluates an edge of a quaternion track with unit inputs and ordered ticks.
/// `previous` and `next` supply adjacent samples for Squad. Omit a neighbor at an
/// open endpoint, or pass its time in the neighboring cycle for a cyclic edge.
pub fn eval_quat_edge(
    previous: Option<(Tick, [f64; 4])>,
    start: (Tick, [f64; 4]),
    end: (Tick, [f64; 4]),
    next: Option<(Tick, [f64; 4])>,
    time: TickReal,
    interpolation: QuatInterp,
) -> [f64; 4] {
    let from_time = TickReal::from_tick(start.0);
    let to_time = TickReal::from_tick(end.0);
    if time <= from_time {
        return start.1;
    }
    let to = align_hemisphere(start.1, end.1);
    if time >= to_time {
        return to;
    }
    if interpolation == QuatInterp::Constant {
        return start.1;
    }
    let dt = end.0.diff_i128(start.0) as f64;
    let u = time.diff_f64(from_time) / dt;
    let edge = slerp_lifted(start.1, to, u);
    if interpolation != QuatInterp::Squad {
        return edge;
    }
    let from_control = previous.map_or(start.1, |(t, q)| {
        quat_squad_inner_tangent(q, start.1, to, start.0.diff_i128(t) as f64, dt)
    });
    let to_control = next.map_or(to, |(t, q)| {
        quat_squad_inner_tangent(start.1, to, q, dt, t.diff_i128(end.0) as f64)
    });
    // Keep the controls in the lift selected by the key edge. Independently flipping
    // a control can introduce a sign jump in the blend and change a knot derivative.
    let control = if quat_dot(from_control, to_control) < -SLERP_LINEAR_DOT {
        // At nearly antipodal controls, route the control arc via the key midpoint.
        let midpoint = slerp_lifted(start.1, to, 0.5);
        if u < 0.5 {
            slerp_lifted(from_control, midpoint, 2.0 * u)
        } else {
            slerp_lifted(midpoint, to_control, 2.0 * u - 1.0)
        }
    } else {
        slerp_lifted(from_control, to_control, u)
    };
    slerp_lifted(edge, control, 2.0 * u * (1.0 - u))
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
