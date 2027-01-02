//! Monotonic 2D cubic Bezier F-Curve math, automatic tangents and continuous acceleration,
//! easing functions, `i128` extrapolation, De Casteljau breakdown, and quaternion/Euler manifolds (ADR-0002).

use crate::error::{CoreError, Result};
mod bezier;
mod easing;
mod extrap;
pub mod modifier;
#[cfg(feature = "edit")]
pub mod process;
mod rotation;
mod tangent;

pub use bezier::{
    BreakdownSpan, bezier_parameter_at_real, correct_bezpart_span, cubic_inflections,
    de_casteljau_split_at_u, eval_span_at_real, insert_breakdown_span, span_value_bounds,
    span_value_bounds_subinterval,
};
pub(crate) use bezier::{CubicValue, lerp, monotone_span_handles, unit_bezier};
pub use easing::eval_easing;
pub use extrap::{ExtrapolationMap, extrapolation_endpoint_slope, map_extrapolation};
pub use modifier::{
    CurveModifier, WaveBlend, WaveShape, eval_modifier_time, eval_modifier_value,
    range_bounds_with_modifiers,
};
#[cfg(feature = "edit")]
pub use process::{
    BakeOptions, BakeStep, CurveProcessingWorkspace, ModifierBakePolicy, SimplifyMode,
    SimplifyOptions, SmoothFilter, SmoothOptions, bake_curve, bake_curve_into,
    clean_redundant_keys, clean_redundant_keys_into, estimate_bake_samples, plan_bake_curve,
    plan_bake_modifiers, plan_clean_redundant_keys, plan_resample_curve, plan_simplify_curve,
    plan_simplify_curve_bezier, plan_smooth_curve, resample_curve, resample_curve_into,
    simplify_curve_bezier, simplify_curve_bezier_into, smooth_curve, smooth_curve_into,
};
pub(crate) use rotation::eval_quat_hermite_span;
pub use rotation::{
    euler_to_quat, euler_unroll_filter, eval_quat_edge, eval_quat_hermite, normalize_quat,
    quat_conj, quat_dot, quat_exp, quat_log, quat_mul, quat_slerp, quat_squad_inner_tangent,
    quat_to_euler,
};
pub use tangent::{TangentScratch, recalc_tangents_with_scratch};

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

/// Bitflags controlling per-key Bezier handle length constraints (`0 B` growth inside
/// [`KeyTangent`]'s existing 4-byte tail padding).
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(transparent)
)]
pub struct TangentFlags(u8);

impl TangentFlags {
    /// Allows independent horizontal handle lengths (`in_dt` / `out_dt`).
    /// When clear (default), handles are non-weighted (`dt = ±span / 3`) and re-normalize
    /// horizontally while preserving slope when neighbors move.
    pub const WEIGHTED: Self = Self(1 << 0);
    /// When combined with [`TangentMode::Aligned`] and [`Self::WEIGHTED`], dragging one handle
    /// mirrors its length onto the opposite handle.
    pub const MIRRORED_WEIGHT: Self = Self(1 << 1);
    /// Mask of all defined bits.
    pub const ALL: Self = Self(Self::WEIGHTED.0 | Self::MIRRORED_WEIGHT.0);

    #[inline]
    pub const fn empty() -> Self {
        Self(0)
    }

    #[inline]
    pub const fn from_bits(bits: u8) -> Option<Self> {
        if bits & !Self::ALL.0 == 0 {
            Some(Self(bits))
        } else {
            None
        }
    }

    #[inline]
    pub const fn bits(self) -> u8 {
        self.0
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub fn set(&mut self, other: Self, enabled: bool) {
        if enabled {
            self.0 |= other.0;
        } else {
            self.0 &= !other.0;
        }
    }
}

impl core::ops::BitOr for TangentFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl core::ops::BitOrAssign for TangentFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl core::ops::BitAnd for TangentFlags {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

/// Key-relative Bezier handles (`f64` ticks for lossless De Casteljau splits, ADR-0002)
/// paired with orthogonal [`Interpolation`], [`TangentMode`], and [`TangentFlags`].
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
    #[cfg_attr(feature = "serde", serde(default))]
    pub flags: TangentFlags,
}

const _: () = assert!(core::mem::size_of::<KeyTangent>() == 40);

impl Default for KeyTangent {
    fn default() -> Self {
        Self {
            in_dt: 0.0,
            in_dv: 0.0,
            out_dt: 0.0,
            out_dv: 0.0,
            interpolation: Interpolation::CubicBezier,
            tangent_mode: TangentMode::AutoClamped,
            flags: TangentFlags::empty(),
        }
    }
}

impl KeyTangent {
    #[inline]
    pub const fn is_weighted(self) -> bool {
        self.flags.contains(TangentFlags::WEIGHTED)
    }

    #[inline]
    pub const fn is_mirrored_weight(self) -> bool {
        self.flags.contains(TangentFlags::MIRRORED_WEIGHT)
    }

    #[inline]
    #[must_use]
    pub const fn with_flags(mut self, flags: TangentFlags) -> Self {
        self.flags = flags;
        self
    }

    #[inline]
    #[must_use]
    pub fn with_weighted(mut self, weighted: bool) -> Self {
        self.flags.set(TangentFlags::WEIGHTED, weighted);
        if !weighted {
            self.flags.set(TangentFlags::MIRRORED_WEIGHT, false);
        }
        self
    }

    /// Validates only flag invariants (`flags` known bits, `MIRRORED_WEIGHT` requires `WEIGHTED`).
    #[inline]
    pub fn validate_flags(&self) -> Result<()> {
        if (self.flags.bits() & !TangentFlags::ALL.bits()) != 0
            || (self.flags.contains(TangentFlags::MIRRORED_WEIGHT)
                && !self.flags.contains(TangentFlags::WEIGHTED))
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("KeyTangent"));
        }
        Ok(())
    }

    /// Validates handle invariants (`in_dt <= 0`, `out_dt >= 0`, all finite, known flags).
    #[inline]
    pub fn validate(&self) -> Result<()> {
        self.validate_flags()?;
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
    /// Component-wise cubic Hermite interpolation followed by quaternion normalization.
    CubicHermite,
}

/// Order of fixed-axis rotations for `ChannelGroup::Euler`. Axes are applied in the listed order.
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

#[cfg(test)]
mod tests;
