//! Clockless viewport motion physics and edge auto-panning (`no_std + alloc`, zero heap allocs).

use crate::error::{CoreError, Result};
use crate::time::TickReal;
use crate::view::Viewport2D;

use super::input::EdgeAutoPanConfig;

/// Settle threshold in logical pixels for time/value translation and zoom convergence.
const SETTLE_PX: f64 = 0.35;
/// Upper bound on a single wall-clock frame delta to prevent giant leaps after stalls.
const MAX_STEP_DT_SECS: f64 = 0.25;

/// Default time constant (seconds) for discrete wheel / keyboard zoom transitions.
pub(super) const ZOOM_TAU_SECS: f64 = 0.055;
/// Default time constant (seconds) for interactive `Frame*` and `Page` follow transitions.
pub(super) const FRAME_TAU_SECS: f64 = 0.08;

/// Computes the exact quantized Q64.64 raw span delta matching `Viewport2D::time_max`.
#[inline]
pub(super) fn span_delta_raw(span: f64) -> Result<i128> {
    if !span.is_finite() || span <= 0.0 {
        return Err(CoreError::NonFiniteOrOutOfDomain("view time span"));
    }
    let delta = if span.to_bits() == (i64::MAX as f64).to_bits() {
        TickReal(i128::MAX)
    } else {
        TickReal::try_from_f64(span)?
    };
    if delta <= TickReal::ZERO {
        return Err(CoreError::NonFiniteOrOutOfDomain("view time span"));
    }
    Ok(delta.0)
}

/// Clamps `time_min` into `[i128::MIN, i128::MAX - span_delta]` so `time_min + span` never overflows.
#[inline]
pub(super) fn clamp_time_min_for_span(min: TickReal, span: f64) -> Result<TickReal> {
    let delta = span_delta_raw(span)?;
    let max_min = i128::MAX - delta;
    Ok(TickReal(min.0.min(max_min)))
}

/// Remaining horizontal pan capacity in logical pixels before reaching the Q64.64 time boundary.
#[inline]
pub(super) fn remaining_pan_room_px(viewport: &Viewport2D, positive: bool) -> f64 {
    let Ok(axis) = viewport.time_axis() else {
        return 0.0;
    };
    let Ok(delta) = span_delta_raw(viewport.time_spanned) else {
        return 0.0;
    };
    let room_raw: u128 = if positive {
        let max_min = i128::MAX - delta;
        if viewport.time_min.0 >= max_min {
            0
        } else {
            max_min.abs_diff(viewport.time_min.0)
        }
    } else if viewport.time_min.0 == i128::MIN {
        0
    } else {
        viewport.time_min.0.abs_diff(i128::MIN)
    };
    if room_raw == 0 {
        return 0.0;
    }
    let ticks = (room_raw as f64) / ((1u128 << TickReal::FRAC_BITS) as f64);
    ticks * axis.px_per_tick
}

#[derive(Clone, Copy, Debug)]
struct AxisXAnim {
    tau_secs: f64,
    target_min: TickReal,
    target_span: f64,
    anchor: Option<(f32, TickReal)>,
    last: (TickReal, u64, u32),
}

#[derive(Clone, Copy, Debug)]
struct AxisYAnim {
    tau_secs: f64,
    target_min: f64,
    target_max: f64,
    anchor: Option<(f32, f64, (f32, f32))>,
    last: (u64, u64, u32),
}

#[inline]
fn x_sig(vp: Viewport2D) -> (TickReal, u64, u32) {
    (
        vp.time_min,
        vp.time_spanned.to_bits(),
        vp.canvas_px.0.to_bits(),
    )
}

#[inline]
fn y_sig(vp: Viewport2D) -> (u64, u64, u32) {
    (
        vp.value_min.to_bits(),
        vp.value_max.to_bits(),
        vp.canvas_px.1.to_bits(),
    )
}

/// First-order exponential viewport animator operating independently per axis (X time and Y value)
/// in log-span space with hard pixel-error settle, float-stall snapping, and orthogonal edit immunity.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ViewportAnimator {
    x: Option<AxisXAnim>,
    y: Option<AxisYAnim>,
}

impl ViewportAnimator {
    #[inline]
    pub fn interrupt(&mut self) {
        self.x = None;
        self.y = None;
    }

    #[inline]
    pub fn interrupt_x(&mut self) {
        self.x = None;
    }

    #[inline]
    pub fn interrupt_y(&mut self) {
        self.y = None;
    }

    #[inline]
    pub fn x_active(&self, current: Viewport2D) -> bool {
        self.x.is_some_and(|anim| anim.last == x_sig(current))
    }

    #[inline]
    pub fn y_active(&self, current: Viewport2D) -> bool {
        self.y.is_some_and(|anim| anim.last == y_sig(current))
    }

    #[inline]
    pub fn is_active_for(&self, current: Viewport2D) -> bool {
        self.x_active(current) || self.y_active(current)
    }

    /// Returns the effective destination viewport combining any active X and/or Y targets.
    pub fn target_viewport(&self, current: Viewport2D) -> Viewport2D {
        let mut target = current;
        if let Some(anim) = self.x.filter(|a| a.last == x_sig(current)) {
            target.time_min = anim.target_min;
            target.time_spanned = anim.target_span;
        }
        if let Some(anim) = self.y.filter(|a| a.last == y_sig(current)) {
            target.value_min = anim.target_min;
            target.value_max = anim.target_max;
        }
        target
    }

    /// Sets or updates the horizontal (time) animation target without disturbing any active Y animation.
    pub fn set_target_x(
        &mut self,
        viewport: &mut Viewport2D,
        target_min: TickReal,
        target_span: f64,
        anchor: Option<(f32, TickReal)>,
        tau_secs: f64,
        reduced_motion: bool,
    ) -> Result<bool> {
        let clamped_min = clamp_time_min_for_span(target_min, target_span)?;
        let mut candidate = *viewport;
        candidate.time_min = clamped_min;
        candidate.time_spanned = target_span;
        candidate.validate()?;
        if reduced_motion {
            let changed = viewport.time_min != candidate.time_min
                || viewport.time_spanned.to_bits() != candidate.time_spanned.to_bits();
            viewport.time_min = candidate.time_min;
            viewport.time_spanned = candidate.time_spanned;
            self.x = None;
            return Ok(changed);
        }
        if viewport.time_min == candidate.time_min
            && viewport.time_spanned.to_bits() == candidate.time_spanned.to_bits()
        {
            self.x = None;
            return Ok(false);
        }
        self.x = Some(AxisXAnim {
            tau_secs: tau_secs.max(1.0e-3),
            target_min: clamped_min,
            target_span,
            anchor,
            last: x_sig(*viewport),
        });
        Ok(true)
    }

    /// Sets or updates the vertical (value) animation target without disturbing any active X animation.
    pub fn set_target_y(
        &mut self,
        viewport: &mut Viewport2D,
        target_min: f64,
        target_max: f64,
        anchor: Option<(f32, f64, (f32, f32))>,
        tau_secs: f64,
        reduced_motion: bool,
    ) -> Result<bool> {
        let mut candidate = *viewport;
        candidate.value_min = target_min;
        candidate.value_max = target_max;
        candidate.validate()?;
        if reduced_motion {
            let changed = viewport.value_min.to_bits() != candidate.value_min.to_bits()
                || viewport.value_max.to_bits() != candidate.value_max.to_bits();
            viewport.value_min = candidate.value_min;
            viewport.value_max = candidate.value_max;
            self.y = None;
            return Ok(changed);
        }
        if viewport.value_min.to_bits() == candidate.value_min.to_bits()
            && viewport.value_max.to_bits() == candidate.value_max.to_bits()
        {
            self.y = None;
            return Ok(false);
        }
        self.y = Some(AxisYAnim {
            tau_secs: tau_secs.max(1.0e-3),
            target_min,
            target_max,
            anchor,
            last: y_sig(*viewport),
        });
        Ok(true)
    }

    /// Advances active X and/or Y exponential animations independently by `dt_secs` wall-clock seconds.
    pub fn step(
        &mut self,
        viewport: &mut Viewport2D,
        dt_secs: f64,
        reduced_motion: bool,
    ) -> Result<bool> {
        if !dt_secs.is_finite() || dt_secs < 0.0 {
            return Err(CoreError::NonFiniteOrOutOfDomain("advance_view dt_secs"));
        }
        let mut changed = self.step_x(viewport, dt_secs, reduced_motion)?;
        changed |= self.step_y(viewport, dt_secs, reduced_motion)?;
        Ok(changed)
    }

    fn step_x(
        &mut self,
        viewport: &mut Viewport2D,
        dt_secs: f64,
        reduced_motion: bool,
    ) -> Result<bool> {
        let Some(anim) = self.x else {
            return Ok(false);
        };
        if anim.last != x_sig(*viewport) {
            self.x = None;
            return Ok(false);
        }
        if reduced_motion {
            let changed = snap_x(viewport, anim.target_min, anim.target_span)?;
            self.x = None;
            return Ok(changed);
        }
        if dt_secs == 0.0 {
            return Ok(false);
        }
        let dt = dt_secs.min(MAX_STEP_DT_SECS);
        let alpha = 1.0 - libm::exp(-dt / anim.tau_secs.max(1.0e-3));
        let cur_span = viewport.time_spanned;
        let next_span = if cur_span.to_bits() == anim.target_span.to_bits() {
            anim.target_span
        } else {
            let lo = cur_span.min(anim.target_span);
            let hi = cur_span.max(anim.target_span);
            libm::exp(
                libm::log(cur_span) + alpha * (libm::log(anim.target_span) - libm::log(cur_span)),
            )
            .clamp(lo, hi)
        };

        let raw_next_min = if let Some((ax, atick)) = anim.anchor {
            let width = f64::from(viewport.canvas_px.0);
            let frac = (f64::from(ax) / width).clamp(0.0, 1.0);
            offset_tick_real(atick, -(frac * next_span))
        } else {
            let diff = anim.target_min.diff_f64(viewport.time_min);
            offset_tick_real(viewport.time_min, diff * alpha)
        };
        let next_min = clamp_time_min_for_span(raw_next_min, next_span)?;

        let mut next = *viewport;
        next.time_min = next_min;
        next.time_spanned = next_span;

        // Check pixel error at BOTH left and right canvas edges against exact target window.
        let px_per_tick = f64::from(viewport.canvas_px.0) / anim.target_span;
        let left_err_px = anim.target_min.diff_f64(next.time_min).abs() * px_per_tick;
        let right_err_px = match (
            span_delta_raw(anim.target_span),
            span_delta_raw(next.time_spanned),
        ) {
            (Ok(t_delta), Ok(n_delta)) => {
                let t_max = TickReal(anim.target_min.0.saturating_add(t_delta));
                let n_max = TickReal(next.time_min.0.saturating_add(n_delta));
                t_max.diff_f64(n_max).abs() * px_per_tick
            }
            _ => f64::INFINITY,
        };
        let stalled = next.time_min == viewport.time_min
            && next.time_spanned.to_bits() == viewport.time_spanned.to_bits();

        if (left_err_px < SETTLE_PX && right_err_px < SETTLE_PX)
            || stalled
            || next.validate().is_err()
        {
            let changed = snap_x(viewport, anim.target_min, anim.target_span)?;
            self.x = None;
            return Ok(changed);
        }

        let changed = viewport.time_min != next.time_min
            || viewport.time_spanned.to_bits() != next.time_spanned.to_bits();
        viewport.time_min = next.time_min;
        viewport.time_spanned = next.time_spanned;
        self.x = Some(AxisXAnim {
            last: x_sig(*viewport),
            ..anim
        });
        Ok(changed)
    }

    fn step_y(
        &mut self,
        viewport: &mut Viewport2D,
        dt_secs: f64,
        reduced_motion: bool,
    ) -> Result<bool> {
        let Some(anim) = self.y else {
            return Ok(false);
        };
        if anim.last != y_sig(*viewport) {
            self.y = None;
            return Ok(false);
        }
        if reduced_motion {
            let changed = snap_y(viewport, anim.target_min, anim.target_max)?;
            self.y = None;
            return Ok(changed);
        }
        if dt_secs == 0.0 {
            return Ok(false);
        }
        let dt = dt_secs.min(MAX_STEP_DT_SECS);
        let alpha = 1.0 - libm::exp(-dt / anim.tau_secs.max(1.0e-3));
        let cur_vspan = viewport.value_max - viewport.value_min;
        let tgt_vspan = anim.target_max - anim.target_min;

        let (nv_min, nv_max) = if let Some((ay, aval, (top, bottom))) = anim.anchor {
            let h = f64::from(bottom - top);
            if h > 0.0 && cur_vspan > 0.0 && tgt_vspan > 0.0 {
                let frac_from_bottom = (f64::from(bottom - ay) / h).clamp(0.0, 1.0);
                let next_vspan = if cur_vspan.to_bits() == tgt_vspan.to_bits() {
                    tgt_vspan
                } else {
                    let lo = cur_vspan.min(tgt_vspan);
                    let hi = cur_vspan.max(tgt_vspan);
                    libm::exp(
                        libm::log(cur_vspan)
                            + alpha * (libm::log(tgt_vspan) - libm::log(cur_vspan)),
                    )
                    .clamp(lo, hi)
                };
                let nmin = aval - frac_from_bottom * next_vspan;
                (nmin, nmin + next_vspan)
            } else {
                (anim.target_min, anim.target_max)
            }
        } else if cur_vspan > 0.0 && tgt_vspan > 0.0 {
            let next_vspan = if cur_vspan.to_bits() == tgt_vspan.to_bits() {
                tgt_vspan
            } else {
                let lo = cur_vspan.min(tgt_vspan);
                let hi = cur_vspan.max(tgt_vspan);
                libm::exp(
                    libm::log(cur_vspan) + alpha * (libm::log(tgt_vspan) - libm::log(cur_vspan)),
                )
                .clamp(lo, hi)
            };
            let cur_mid = f64::midpoint(viewport.value_min, viewport.value_max);
            let tgt_mid = f64::midpoint(anim.target_min, anim.target_max);
            let next_mid = cur_mid + alpha * (tgt_mid - cur_mid);
            let half = next_vspan * 0.5;
            (next_mid - half, next_mid + half)
        } else {
            let nmin = viewport.value_min + alpha * (anim.target_min - viewport.value_min);
            let nmax = viewport.value_max + alpha * (anim.target_max - viewport.value_max);
            (nmin, nmax)
        };

        let mut next = *viewport;
        next.value_min = nv_min;
        next.value_max = nv_max;

        let graph_h = viewport
            .pane_y_ranges()
            .graph
            .map_or(f64::from(viewport.canvas_px.1), |(a, b)| f64::from(b - a));
        let min_err_px = (anim.target_min - nv_min).abs() / tgt_vspan * graph_h;
        let max_err_px = (anim.target_max - nv_max).abs() / tgt_vspan * graph_h;
        let stalled = nv_min.to_bits() == viewport.value_min.to_bits()
            && nv_max.to_bits() == viewport.value_max.to_bits();

        if (min_err_px < SETTLE_PX && max_err_px < SETTLE_PX) || stalled || next.validate().is_err()
        {
            let changed = snap_y(viewport, anim.target_min, anim.target_max)?;
            self.y = None;
            return Ok(changed);
        }

        let changed = viewport.value_min.to_bits() != next.value_min.to_bits()
            || viewport.value_max.to_bits() != next.value_max.to_bits();
        viewport.value_min = next.value_min;
        viewport.value_max = next.value_max;
        self.y = Some(AxisYAnim {
            last: y_sig(*viewport),
            ..anim
        });
        Ok(changed)
    }
}

fn snap_x(viewport: &mut Viewport2D, target_min: TickReal, target_span: f64) -> Result<bool> {
    let mut target = *viewport;
    target.time_min = target_min;
    target.time_spanned = target_span;
    target.validate()?;
    let changed = viewport.time_min != target.time_min
        || viewport.time_spanned.to_bits() != target.time_spanned.to_bits();
    viewport.time_min = target.time_min;
    viewport.time_spanned = target.time_spanned;
    Ok(changed)
}

fn snap_y(viewport: &mut Viewport2D, target_min: f64, target_max: f64) -> Result<bool> {
    let mut target = *viewport;
    target.value_min = target_min;
    target.value_max = target_max;
    target.validate()?;
    let changed = viewport.value_min.to_bits() != target.value_min.to_bits()
        || viewport.value_max.to_bits() != target.value_max.to_bits();
    viewport.value_min = target.value_min;
    viewport.value_max = target.value_max;
    Ok(changed)
}

/// Computes the signed horizontal pan delta (in logical pixels, positive = pan right/later)
/// for edge auto-panning during an active drag, clamped to representable Q64.64 headroom.
#[inline]
pub(super) fn edge_auto_pan_dx(
    config: EdgeAutoPanConfig,
    viewport: &Viewport2D,
    pointer: (f32, f32),
    dt_secs: f64,
) -> f32 {
    let vx = edge_auto_pan_velocity_x(config, viewport, pointer);
    if vx == 0.0 || dt_secs <= 0.0 {
        return 0.0;
    }
    let raw_dx = f64::from(vx) * dt_secs.min(MAX_STEP_DT_SECS);
    let room = remaining_pan_room_px(viewport, raw_dx > 0.0);
    if room <= 0.0 {
        return 0.0;
    }
    let clamped = raw_dx.abs().min(room).copysign(raw_dx);
    clamped as f32
}

/// Returns the signed horizontal edge-auto-pan speed in logical px/s (0.0 when outside edge zone).
#[inline]
pub(super) fn edge_auto_pan_velocity_x(
    config: EdgeAutoPanConfig,
    viewport: &Viewport2D,
    pointer: (f32, f32),
) -> f32 {
    if !config.enabled
        || !config.margin_px.is_finite()
        || !config.max_speed_px_per_sec.is_finite()
        || config.margin_px <= 0.0
        || config.max_speed_px_per_sec <= 0.0
        || !viewport.canvas_px.0.is_finite()
        || viewport.canvas_px.0 <= 0.0
        || !pointer.0.is_finite()
    {
        return 0.0;
    }
    let width = viewport.canvas_px.0;
    let margin = config.margin_px.min(width * 0.25);
    if margin <= 0.0 {
        return 0.0;
    }
    if pointer.0 < margin {
        let ratio = ((margin - pointer.0) / margin).clamp(0.0, 1.0);
        -config.max_speed_px_per_sec * ratio * ratio
    } else if pointer.0 > width - margin {
        let ratio = ((pointer.0 - (width - margin)) / margin).clamp(0.0, 1.0);
        config.max_speed_px_per_sec * ratio * ratio
    } else {
        0.0
    }
}

/// Limb-safe signed addition of an `f64` tick offset to a `TickReal` (`Q64.64`).
#[inline]
pub(super) fn offset_tick_real(base: TickReal, delta_ticks: f64) -> TickReal {
    if !delta_ticks.is_finite() || delta_ticks == 0.0 {
        return base;
    }
    let scaled = delta_ticks * ((1u128 << TickReal::FRAC_BITS) as f64);
    let raw_delta = if scaled >= i128::MAX as f64 {
        i128::MAX
    } else if scaled <= i128::MIN as f64 {
        i128::MIN
    } else {
        libm::round(scaled) as i128
    };
    TickReal(base.0.saturating_add(raw_delta))
}
