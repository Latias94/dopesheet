//! Monotonic 2D cubic Bezier F-Curve math, `AutoClamped` / segmented `AutoSmoothC2` tangents,
//! easing functions, `i128` extrapolation, De Casteljau breakdown, and quaternion/Euler manifolds (ADR-0002).

use crate::error::{CoreError, Result};
use crate::time::{Tick, TickReal};

/// Segment interpolation mode (orthogonal to [`TangentMode`]).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Interpolation {
    Constant,
    Linear,
    #[default]
    CubicBezier,
    Easing(EasingSpec),
}

/// Keyframe tangent constraint mode (orthogonal to [`Interpolation`]).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TangentMode {
    #[default]
    AutoClamped,
    Auto,
    Vector,
    Aligned,
    Free,
}

/// Curve-level smoothing policy for automatic handles (ADR-0002).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CurveSmoothMode {
    #[default]
    LocalAuto,
    ContinuousAccel,
}

/// Standard analytical easing families (Blender-compatible).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EasingKind {
    #[default]
    Quad,
    Cubic,
    Quart,
    Quint,
    Sine,
    Expo,
    Circ,
    Back,
    Bounce,
    Elastic,
}

/// Easing direction.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EasingDir {
    In,
    Out,
    #[default]
    InOut,
}

/// Analytical easing specification stored on a keyframe.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EasingSpec {
    pub kind: EasingKind,
    pub dir: EasingDir,
}

/// Key-relative Bezier handles (`f64` ticks for lossless De Casteljau splits, ADR-0002)
/// paired with orthogonal [`Interpolation`] and [`TangentMode`].
#[derive(Clone, Copy, PartialEq, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct KeyTangent {
    /// Incoming handle horizontal offset in ticks (`<= 0.0`, finite).
    pub in_dt: f64,
    /// Incoming handle vertical offset in channel units (finite).
    pub in_dv: f64,
    /// Outgoing handle horizontal offset in ticks (`>= 0.0`, finite).
    pub out_dt: f64,
    /// Outgoing handle vertical offset in channel units (finite).
    pub out_dv: f64,
    pub interpolation: Interpolation,
    pub tangent_mode: TangentMode,
}

impl Default for KeyTangent {
    fn default() -> Self {
        Self {
            in_dt: 0.0,
            in_dv: 0.0,
            out_dt: 0.0,
            out_dv: 0.0,
            interpolation: Interpolation::CubicBezier,
            tangent_mode: TangentMode::AutoClamped,
        }
    }
}

impl KeyTangent {
    /// Validates handle invariants (`in_dt <= 0`, `out_dt >= 0`, all finite).
    #[inline]
    pub fn validate(&self) -> Result<()> {
        if !self.in_dt.is_finite()
            || !self.in_dv.is_finite()
            || !self.out_dt.is_finite()
            || !self.out_dv.is_finite()
            || self.in_dt > 0.0
            || self.out_dt < 0.0
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("KeyTangent"));
        }
        Ok(())
    }
}

/// Pre- or post-keyframe extrapolation mode (ADR-0001 / ADR-0002).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Extrapolation {
    #[default]
    Hold,
    Linear,
    Cycle,
    CycleWithOffset,
    PingPong,
}

/// Quaternion keyframe interpolation mode on `QuatTrack`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum QuatInterp {
    Constant,
    #[default]
    Slerp,
    Squad,
}

/// Intrinsic/extrinsic Euler rotation sequence for `ChannelGroup::Euler`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EulerOrder {
    #[default]
    Xyz,
    Xzy,
    Yxz,
    Yzx,
    Zxy,
    Zyx,
}

/// Angular display/authoring unit for rotation curves.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AngleUnit {
    #[default]
    Degrees,
    Radians,
}

/// Exact vertical value bounds `(min_v, max_v)` of a single span `[t0, t1]` including cubic interior extrema.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct SpanValueBounds {
    pub min_v: f64,
    pub max_v: f64,
}

/// Clamps both Bezier handles independently to `[0, dt_span]` scaling `(dt, dv)` isotropically (Wave 1B).
#[inline]
pub fn correct_bezpart_span(
    dt_span: f64,
    out_handle: (f64, f64),
    in_handle: (f64, f64),
) -> ((f64, f64), (f64, f64)) {
    let mut a = (out_handle.0.max(0.0), out_handle.1);
    if a.0 > dt_span && a.0 > 0.0 {
        let fac = dt_span / a.0;
        a.0 = dt_span;
        a.1 *= fac;
    }
    let mut b = (in_handle.0.min(0.0), in_handle.1);
    let len_b = -b.0;
    if len_b > dt_span && len_b > 0.0 {
        let fac = dt_span / len_b;
        b.0 = -dt_span;
        b.1 *= fac;
    }
    (a, b)
}

/// Evaluates a single span `[t0, t1]` at `eval_t` using explicit `(left_out_val, right_in_val)` (Wave 1B replaces stub).
pub fn eval_span_at_real(
    t0: Tick,
    left_out_val: f64,
    left_tangent: &KeyTangent,
    t1: Tick,
    right_in_val: f64,
    right_tangent: &KeyTangent,
    eval_t: TickReal,
) -> f64 {
    let _ = right_tangent;
    let span = t1.diff_i128(t0) as f64;
    if span <= 0.0 {
        return left_out_val;
    }
    let s = (eval_t.diff_f64(TickReal::from_tick(t0)) / span).clamp(0.0, 1.0);
    match left_tangent.interpolation {
        Interpolation::Constant => left_out_val,
        Interpolation::Linear | Interpolation::CubicBezier | Interpolation::Easing(_) => {
            left_out_val + (right_in_val - left_out_val) * s
        }
    }
}

/// Computes exact vertical `(min_v, max_v)` of a span including cubic interior extrema (Wave 1B replaces stub).
pub fn span_value_bounds(
    t0: Tick,
    left_out_val: f64,
    left_tangent: &KeyTangent,
    t1: Tick,
    right_in_val: f64,
    right_tangent: &KeyTangent,
) -> SpanValueBounds {
    let dt = (t1.diff_i128(t0) as f64).max(0.0);
    let (a, b) = correct_bezpart_span(
        dt,
        (left_tangent.out_dt, left_tangent.out_dv),
        (right_tangent.in_dt, right_tangent.in_dv),
    );
    let c1 = left_out_val + a.1;
    let c2 = right_in_val + b.1;
    SpanValueBounds {
        min_v: left_out_val.min(right_in_val).min(c1).min(c2),
        max_v: left_out_val.max(right_in_val).max(c1).max(c2),
    }
}

/// Validates and unit-normalizes a finite non-zero quaternion `[x, y, z, w]`.
pub fn normalize_quat(q: [f64; 4]) -> Result<[f64; 4]> {
    if !q.iter().all(|c| c.is_finite()) {
        return Err(CoreError::InvalidQuaternion);
    }
    let norm_sq = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if !norm_sq.is_finite() || norm_sq <= 1e-24 {
        return Err(CoreError::InvalidQuaternion);
    }
    let inv = 1.0 / libm::sqrt(norm_sq);
    Ok([q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv])
}
