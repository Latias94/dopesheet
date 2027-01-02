use alloc::vec::Vec;

use crate::error::{CoreError, Result};
use crate::time::Tick;

use super::extrap::secant;
use super::{CurveSmoothMode, KeyTangent, TangentFlags, TangentMode, monotone_span_handles};

/// Reusable storage for local tangent recalculation and continuous acceleration.
#[derive(Debug, Default)]
pub struct TangentScratch {
    knots: Vec<Knot>,
    open_rows: Vec<OpenRow>,
    cyclic_rows: Vec<CyclicRow>,
}

impl TangentScratch {
    /// Preallocates storage for a track with `key_count` keys.
    pub fn with_capacity(key_count: usize) -> Self {
        Self {
            knots: Vec::with_capacity(key_count),
            open_rows: Vec::with_capacity(key_count),
            cyclic_rows: Vec::with_capacity(key_count),
        }
    }

    /// Ensures storage for at least `key_count` keys, across both smoothing modes.
    pub fn reserve(&mut self, key_count: usize) {
        self.knots
            .reserve(key_count.saturating_sub(self.knots.len()));
        self.open_rows
            .reserve(key_count.saturating_sub(self.open_rows.len()));
        self.cyclic_rows
            .reserve(key_count.saturating_sub(self.cyclic_rows.len()));
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Span {
    ticks: f64,
    secant: f64,
}

/// Compact 64-byte (single cache line) knot representation for the buffered/C² solver.
/// `smooth_lo <= smooth_hi` indicates a freely solved slope constrained to `[smooth_lo, smooth_hi]`;
/// `smooth_lo > smooth_hi` indicates a fixed knot.
#[derive(Clone, Copy, Debug)]
struct Knot {
    after: Span,
    in_dt: f64,
    in_dv: f64,
    out_dt: f64,
    out_dv: f64,
    smooth_lo: f64,
    smooth_hi: f64,
}

impl Knot {
    #[inline]
    fn is_smooth(&self) -> bool {
        self.smooth_lo <= self.smooth_hi
    }

    #[inline]
    fn set_fixed(&mut self) {
        self.smooth_lo = 1.0;
        self.smooth_hi = -1.0;
    }

    #[inline]
    fn set_slope(&mut self, slope: f64) {
        self.in_dv = self.in_dt * slope;
        self.out_dv = self.out_dt * slope;
    }
}

/// Reduced row for partial-pivoting open tridiagonal elimination (`diag * x_k + u1 * x_{k+1} + u2 * x_{k+2} = rhs`).
#[derive(Clone, Copy, Debug, Default)]
struct OpenRow {
    lower: f64,
    diag: f64,
    u1: f64,
    u2: f64,
    rhs: f64,
}

#[derive(Clone, Copy, Debug, Default)]
struct CyclicRow {
    lower: f64,
    diagonal: f64,
    upper: f64,
    rhs: f64,
    correction: f64,
}

/// Recalculates automatic and vector handles using ordered times and outgoing values.
/// `pre_value(i)` supplies the optional incoming value at index `i`. A discontinuous
/// knot bounds two independent smooth chains, each with its own one-sided slope.
///
/// Aligned and Free handles are user-authored and retained. Interpolation modes do
/// not enter the handle computation. In continuous-acceleration mode the cubic
/// pieces match second derivatives at each interior knot whose slope is freely
/// solved. Extrema and slopes constrained by `AutoClamped` bound the smooth chains.
///
/// With cyclic handles, the first and last keys represent the same phase, possibly
/// with a value offset. Continuous automatic endpoints share a seam derivative when
/// at least three keys are present. Open endpoints use one-sided chord slopes.
///
/// Reuses scratch storage without allocating once reserved for `times.len()`.
/// Returns an error without modifying `tangents` for invalid or unrepresentable input.
#[allow(clippy::float_cmp)] // Any difference between a knot's two values is a discontinuity.
pub fn recalc_tangents_with_scratch(
    times: &[Tick],
    values: &[f64],
    mut pre_value: impl FnMut(usize) -> Option<f64>,
    tangents: &mut [KeyTangent],
    smooth_mode: CurveSmoothMode,
    cyclic_handles: bool,
    scratch: &mut TangentScratch,
) -> Result<()> {
    if times.len() != values.len() || times.len() != tangents.len() {
        return Err(CoreError::InvariantViolation(
            "tangent input lengths differ",
        ));
    }
    if times.is_empty() {
        return Ok(());
    }
    if smooth_mode == CurveSmoothMode::LocalAuto
        && try_recalc_local_in_place(times, values, &mut pre_value, tangents, cyclic_handles)?
    {
        return Ok(());
    }
    scratch.reserve(times.len());
    let knots = &mut scratch.knots;
    knots.clear();
    let n = times.len();
    let last = n - 1;

    // Fused pass 1: validate finite inputs, strictly increasing times, and build span secants
    // in one forward sweep without storing `incoming_value` in `Knot`.
    let first_incoming = pre_value(0).unwrap_or(values[0]);
    if !values[0].is_finite() || !first_incoming.is_finite() {
        return Err(CoreError::NonFiniteOrOutOfDomain("tangent input value"));
    }
    let mut last_incoming = first_incoming;
    let mut prev_discontinuous = first_incoming != values[0];
    // Temporarily encode per-knot discontinuity in `smooth_lo` (`2.0` = discontinuous,
    // `1.0` = continuous; both keep `smooth_lo > smooth_hi` so `is_smooth() == false`).
    for i in 0..n {
        let next_incoming = if i + 1 < n {
            let next_val = values[i + 1];
            let inc = pre_value(i + 1).unwrap_or(next_val);
            if !next_val.is_finite() || !inc.is_finite() {
                return Err(CoreError::NonFiniteOrOutOfDomain("tangent input value"));
            }
            if i + 1 == last {
                last_incoming = inc;
            }
            inc
        } else {
            0.0
        };
        let after = if i < last {
            let ticks = times[i + 1].diff_i128(times[i]) as f64;
            if ticks <= 0.0 {
                return Err(CoreError::InvariantViolation("tangent times must increase"));
            }
            Span {
                ticks,
                secant: secant(values[i], next_incoming, ticks),
            }
        } else {
            Span::default()
        };
        let t = tangents[i];
        t.validate_flags()?;
        if matches!(t.tangent_mode, TangentMode::Aligned | TangentMode::Free) {
            t.validate()?;
        }
        knots.push(Knot {
            after,
            in_dt: t.in_dt,
            in_dv: t.in_dv,
            out_dt: t.out_dt,
            out_dv: t.out_dv,
            smooth_lo: if prev_discontinuous { 2.0 } else { 1.0 },
            smooth_hi: -1.0,
        });
        if i + 1 < n {
            prev_discontinuous = next_incoming != values[i + 1];
        }
    }

    let cyclic = cyclic_handles
        && last >= 2
        && is_auto(tangents[0].tangent_mode)
        && is_auto(tangents[last].tangent_mode)
        && first_incoming == values[0]
        && last_incoming == values[last];
    let count = if cyclic { last } else { n };
    let clamp_seam = cyclic && tangents[last].tangent_mode == TangentMode::AutoClamped;
    let mut before = if cyclic {
        knots[last - 1].after
    } else {
        Span::default()
    };
    let mut any_smooth = false;
    let mut all_smooth = true;
    for i in 0..count {
        let mode = tangents[i].tangent_mode;
        let after = knots[i].after;
        let discontinuous = knots[i].smooth_lo == 2.0;
        let clamped = mode == TangentMode::AutoClamped || (i == 0 && clamp_seam);
        let can_smooth = smooth_mode == CurveSmoothMode::ContinuousAccel
            && before.ticks > 0.0
            && after.ticks > 0.0;
        init_knot(
            &mut knots[i],
            &tangents[i],
            before,
            after,
            discontinuous,
            clamped,
            can_smooth,
        );
        let is_s = knots[i].is_smooth();
        any_smooth |= is_s;
        all_smooth &= is_s;
        before = after;
    }

    if smooth_mode == CurveSmoothMode::ContinuousAccel && any_smooth {
        smooth(
            &mut knots[..count],
            cyclic,
            all_smooth,
            &mut scratch.open_rows,
            &mut scratch.cyclic_rows,
        )?;
    }
    if cyclic {
        let seam = knots[0];
        let end = &mut knots[last];
        end.in_dt = seam.in_dt;
        end.in_dv = seam.in_dv;
        end.out_dt = seam.out_dt;
        end.out_dv = seam.out_dv;
    }
    for knot in knots.iter() {
        if !knot.in_dt.is_finite()
            || !knot.in_dv.is_finite()
            || !knot.out_dt.is_finite()
            || !knot.out_dv.is_finite()
            || knot.in_dt > 0.0
            || knot.out_dt < 0.0
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("KeyTangent"));
        }
    }
    for (handle, knot) in tangents.iter_mut().zip(knots.iter()) {
        handle.in_dt = knot.in_dt;
        handle.in_dv = knot.in_dv;
        handle.out_dt = knot.out_dt;
        handle.out_dv = knot.out_dv;
    }
    Ok(())
}

/// Safe magnitude ceiling below which `dt * slope` cannot overflow `f64` for any valid `i64` tick span
/// (`max_ticks <= 2^64 < 2e19`, `max_dv <= 6e100 * 2e19 / 3 < 4e119 << f64::MAX`).
const SAFE_IN_PLACE_VALUE_BOUND: f64 = 1e100;

/// Streaming in-place fast path for `CurveSmoothMode::LocalAuto`.
///
/// Validates all inputs upfront without mutating `tangents`, then updates handles in a single
/// sequential pass using only two `Span` registers (avoiding the 88 B/key `Knot` scratch buffer).
/// Returns `Ok(false)` when extreme value magnitudes could overflow computed handles, letting
/// the caller fall back to the buffered validation path.
#[allow(clippy::float_cmp)]
fn try_recalc_local_in_place(
    times: &[Tick],
    values: &[f64],
    pre_value: &mut impl FnMut(usize) -> Option<f64>,
    tangents: &mut [KeyTangent],
    cyclic_handles: bool,
) -> Result<bool> {
    let n = times.len();
    let mut has_pre = false;
    let mut safe_magnitudes = true;
    for i in 0..n {
        if i > 0 && times[i] <= times[i - 1] {
            return Err(CoreError::InvariantViolation("tangent times must increase"));
        }
        let value = values[i];
        let pre = pre_value(i);
        let incoming = match pre {
            Some(pv) => {
                has_pre = true;
                pv
            }
            None => value,
        };
        if !value.is_finite() || !incoming.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("tangent input value"));
        }
        if value.abs() > SAFE_IN_PLACE_VALUE_BOUND || incoming.abs() > SAFE_IN_PLACE_VALUE_BOUND {
            safe_magnitudes = false;
        }
        tangents[i].validate_flags()?;
        if matches!(
            tangents[i].tangent_mode,
            TangentMode::Aligned | TangentMode::Free
        ) {
            tangents[i].validate()?;
        }
    }
    if !safe_magnitudes {
        return Ok(false);
    }

    let last = n - 1;
    let incoming_at = |pre_fn: &mut dyn FnMut(usize) -> Option<f64>, idx: usize| -> f64 {
        if has_pre {
            pre_fn(idx).unwrap_or(values[idx])
        } else {
            values[idx]
        }
    };
    let incoming_first = incoming_at(pre_value, 0);
    let incoming_last = if last == 0 {
        incoming_first
    } else {
        incoming_at(pre_value, last)
    };
    let cyclic = cyclic_handles
        && last >= 2
        && is_auto(tangents[0].tangent_mode)
        && is_auto(tangents[last].tangent_mode)
        && incoming_first == values[0]
        && incoming_last == values[last];
    let count = if cyclic { last } else { n };
    let clamp_seam = cyclic && tangents[last].tangent_mode == TangentMode::AutoClamped;

    let mut before = if cyclic {
        let ticks = times[last].diff_i128(times[last - 1]) as f64;
        Span {
            ticks,
            secant: secant(values[last - 1], incoming_last, ticks),
        }
    } else {
        Span::default()
    };
    let mut cur_incoming = incoming_first;

    for i in 0..count {
        let next_incoming = if i + 1 < n {
            if i + 1 == last {
                incoming_last
            } else {
                incoming_at(pre_value, i + 1)
            }
        } else {
            0.0
        };
        let after = if i < last {
            let ticks = times[i + 1].diff_i128(times[i]) as f64;
            Span {
                ticks,
                secant: secant(values[i], next_incoming, ticks),
            }
        } else {
            Span::default()
        };
        let discontinuous = cur_incoming != values[i];
        let tangent = &mut tangents[i];
        let clamped = tangent.tangent_mode == TangentMode::AutoClamped || (i == 0 && clamp_seam);
        init_tangent_local(tangent, before, after, discontinuous, clamped);
        before = after;
        cur_incoming = next_incoming;
    }

    if cyclic {
        let seam = tangents[0];
        let end = &mut tangents[last];
        end.in_dt = seam.in_dt;
        end.in_dv = seam.in_dv;
        end.out_dt = seam.out_dt;
        end.out_dv = seam.out_dv;
    }
    Ok(true)
}

#[inline]
fn renorm_non_weighted_side(dt: &mut f64, dv: &mut f64, span_ticks: f64, sign: f64) {
    if span_ticks <= 0.0 || *dt == 0.0 {
        return;
    }
    let next_dt = sign * (span_ticks / 3.0);
    if !next_dt.is_finite() || next_dt.to_bits() == (*dt).to_bits() {
        return;
    }
    // Scale via `ratio = next_dt / *dt` first so subnormal/tiny `dt` (e.g. `1e-308`) with
    // finite target `next_dv` never overflows an intermediate `dv / dt` slope.
    let next_dv = {
        let ratio = next_dt / *dt;
        if ratio.is_finite() && ratio != 0.0 {
            let candidate = *dv * ratio;
            if candidate.is_finite() {
                candidate
            } else {
                (*dv / *dt) * next_dt
            }
        } else {
            let slope = *dv / *dt;
            if slope.is_finite() {
                slope * next_dt
            } else {
                let scale = if dt.abs() < 1.0 { 1e154 } else { 1e-154 };
                ((*dv * scale) / (*dt * scale)) * next_dt
            }
        }
    };
    if next_dv.is_finite() {
        *dt = next_dt;
        *dv = next_dv;
    }
}

#[inline]
fn init_tangent_local(
    tangent: &mut KeyTangent,
    before: Span,
    after: Span,
    discontinuous: bool,
    clamped: bool,
) {
    if matches!(
        tangent.tangent_mode,
        TangentMode::Aligned | TangentMode::Free
    ) {
        if !tangent.flags.contains(TangentFlags::WEIGHTED) {
            renorm_non_weighted_side(&mut tangent.in_dt, &mut tangent.in_dv, before.ticks, -1.0);
            renorm_non_weighted_side(&mut tangent.out_dt, &mut tangent.out_dv, after.ticks, 1.0);
        }
        return;
    }
    let left = if before.ticks == 0.0 { after } else { before };
    let right = if after.ticks == 0.0 { before } else { after };
    tangent.in_dt = -left.ticks / 3.0;
    tangent.out_dt = right.ticks / 3.0;
    if tangent.tangent_mode == TangentMode::Vector || discontinuous {
        let left_slope = if discontinuous {
            before.secant
        } else {
            left.secant
        };
        let right_slope = if discontinuous {
            after.secant
        } else {
            right.secant
        };
        tangent.in_dv = tangent.in_dt * left_slope;
        tangent.out_dv = tangent.out_dt * right_slope;
        return;
    }
    let slope = if clamped {
        let range = clamp_range(left.secant, right.secant);
        (0.5 * left.secant + 0.5 * right.secant).clamp(range[0], range[1])
    } else {
        0.5 * left.secant + 0.5 * right.secant
    };
    set_slope(tangent, slope);
}

fn is_auto(mode: TangentMode) -> bool {
    matches!(mode, TangentMode::Auto | TangentMode::AutoClamped)
}

fn init_knot(
    knot: &mut Knot,
    tangent: &KeyTangent,
    before: Span,
    after: Span,
    discontinuous: bool,
    clamped: bool,
    can_smooth: bool,
) {
    let mode = tangent.tangent_mode;
    let flags = tangent.flags;
    knot.set_fixed();
    if matches!(mode, TangentMode::Aligned | TangentMode::Free) {
        if !flags.contains(TangentFlags::WEIGHTED) {
            renorm_non_weighted_side(&mut knot.in_dt, &mut knot.in_dv, before.ticks, -1.0);
            renorm_non_weighted_side(&mut knot.out_dt, &mut knot.out_dv, after.ticks, 1.0);
        }
        return;
    }
    let left = if before.ticks == 0.0 { after } else { before };
    let right = if after.ticks == 0.0 { before } else { after };
    knot.in_dt = -left.ticks / 3.0;
    knot.out_dt = right.ticks / 3.0;
    if mode == TangentMode::Vector || discontinuous {
        let left_slope = if discontinuous {
            before.secant
        } else {
            left.secant
        };
        let right_slope = if discontinuous {
            after.secant
        } else {
            right.secant
        };
        knot.in_dv = knot.in_dt * left_slope;
        knot.out_dv = knot.out_dt * right_slope;
        return;
    }
    let range = if clamped {
        clamp_range(left.secant, right.secant)
    } else {
        [f64::NEG_INFINITY, f64::INFINITY]
    };
    let slope = (0.5 * left.secant + 0.5 * right.secant).clamp(range[0], range[1]);
    knot.set_slope(slope);
    if can_smooth && range[0] < range[1] {
        knot.smooth_lo = range[0];
        knot.smooth_hi = range[1];
    }
}

fn clamp_range(left: f64, right: f64) -> [f64; 2] {
    if left > 0.0 && right > 0.0 {
        [0.0, 3.0 * left.min(right)]
    } else if left < 0.0 && right < 0.0 {
        [3.0 * left.max(right), 0.0]
    } else {
        [0.0, 0.0]
    }
}

fn set_slope(tangent: &mut KeyTangent, slope: f64) {
    tangent.in_dv = tangent.in_dt * slope;
    tangent.out_dv = tangent.out_dt * slope;
}

fn smooth(
    knots: &mut [Knot],
    cyclic: bool,
    all_smooth: bool,
    open_rows: &mut Vec<OpenRow>,
    cyclic_rows: &mut Vec<CyclicRow>,
) -> Result<()> {
    let n = knots.len();
    if cyclic && all_smooth {
        // Closed ring with no fixed boundaries: solve the full periodic system once.
        // If any knot gets clamped, the ring splits into open chains handled below.
        cyclic_rows.clear();
        for i in 0..n {
            let (lower, diagonal, upper, rhs) = smoothing_coeffs(knots, i);
            cyclic_rows.push(CyclicRow {
                lower,
                diagonal,
                upper,
                rhs,
                correction: 0.0,
            });
        }
        solve_cyclic(cyclic_rows);
        let mut constrained = false;
        for (knot, row) in knots.iter_mut().zip(cyclic_rows.iter()) {
            if knot.is_smooth() {
                if row.rhs.is_nan() {
                    return Err(CoreError::NonFiniteOrOutOfDomain("continuous acceleration"));
                }
                let slope = row.rhs.clamp(knot.smooth_lo, knot.smooth_hi);
                knot.set_slope(slope);
                if !(knot.smooth_lo..=knot.smooth_hi).contains(&row.rhs) {
                    knot.set_fixed();
                    constrained = true;
                }
            }
        }
        if !constrained {
            return Ok(());
        }
    }

    // At least one knot is fixed, or the curve is open. Every maximal run of smooth knots
    // forms an independent open tridiagonal chain solved with fused forward elimination
    // and division-free 16-byte back-substitution.
    if !cyclic {
        let mut pos = 0;
        while pos < n {
            if !knots[pos].is_smooth() {
                pos += 1;
                continue;
            }
            let start = pos;
            while pos < n && knots[pos].is_smooth() {
                pos += 1;
            }
            let end = pos;
            open_rows.clear();
            for i in start..end {
                let (lower, diag, upper, rhs) = smoothing_coeffs(knots, i);
                open_rows.push(OpenRow {
                    lower: if i > start { lower } else { 0.0 },
                    diag,
                    u1: if i + 1 < end { upper } else { 0.0 },
                    u2: 0.0,
                    rhs,
                });
            }
            solve_open_pivoted(open_rows);
            let mut constrained = false;
            for (knot, row) in knots[start..end].iter_mut().zip(open_rows.iter()) {
                let solved = row.rhs;
                if solved.is_nan() {
                    return Err(CoreError::NonFiniteOrOutOfDomain("continuous acceleration"));
                }
                let slope = solved.clamp(knot.smooth_lo, knot.smooth_hi);
                knot.set_slope(slope);
                if !(knot.smooth_lo..=knot.smooth_hi).contains(&solved) {
                    knot.set_fixed();
                    constrained = true;
                }
            }
            if constrained {
                pos = start;
            }
        }
        return Ok(());
    }

    // Broken cyclic ring: start right after a fixed knot so wrap-around chains stay contiguous.
    let cut = knots
        .iter()
        .position(|k| !k.is_smooth())
        .expect("at least one fixed knot breaks the ring");
    let mut offset = 1;
    while offset < n {
        let idx = (cut + offset) % n;
        if !knots[idx].is_smooth() {
            offset += 1;
            continue;
        }
        let start_off = offset;
        open_rows.clear();
        while offset < n {
            let k = (cut + offset) % n;
            if !knots[k].is_smooth() {
                break;
            }
            let (lower, diag, upper, rhs) = smoothing_coeffs(knots, k);
            open_rows.push(OpenRow {
                lower: if offset > start_off { lower } else { 0.0 },
                diag,
                u1: upper,
                u2: 0.0,
                rhs,
            });
            offset += 1;
        }
        if let Some(last_row) = open_rows.last_mut() {
            last_row.u1 = 0.0;
        }
        solve_open_pivoted(open_rows);
        let mut constrained = false;
        for (row_idx, row) in open_rows.iter().enumerate() {
            let k = (cut + start_off + row_idx) % n;
            let knot = &mut knots[k];
            let solved = row.rhs;
            if solved.is_nan() {
                return Err(CoreError::NonFiniteOrOutOfDomain("continuous acceleration"));
            }
            let slope = solved.clamp(knot.smooth_lo, knot.smooth_hi);
            knot.set_slope(slope);
            if !(knot.smooth_lo..=knot.smooth_hi).contains(&solved) {
                knot.set_fixed();
                constrained = true;
            }
        }
        if constrained {
            offset = start_off;
        }
    }
    Ok(())
}

/// Partial-pivoting O(n) tridiagonal solver (`dgtsv`-style) reusing `rows` with zero allocations.
/// Stores the solved unknowns back into each row's `rhs` field.
fn solve_open_pivoted(rows: &mut [OpenRow]) {
    let m = rows.len();
    for k in 0..m {
        if k + 1 < m && rows[k + 1].lower.abs() > rows[k].diag.abs() {
            let d_k = rows[k].diag;
            let u1_k = rows[k].u1;
            let u2_k = rows[k].u2;
            let b_k = rows[k].rhs;

            rows[k].diag = rows[k + 1].lower;
            rows[k].u1 = rows[k + 1].diag;
            rows[k].u2 = rows[k + 1].u1;
            rows[k].rhs = rows[k + 1].rhs;

            rows[k + 1].lower = d_k;
            rows[k + 1].diag = u1_k;
            rows[k + 1].u1 = u2_k;
            rows[k + 1].u2 = 0.0;
            rows[k + 1].rhs = b_k;
        }
        let pivot = rows[k].diag;
        if k + 1 < m && pivot != 0.0 && pivot.is_finite() {
            let factor = rows[k + 1].lower / pivot;
            rows[k + 1].diag -= factor * rows[k].u1;
            rows[k + 1].u1 -= factor * rows[k].u2;
            rows[k + 1].rhs -= factor * rows[k].rhs;
        }
    }
    for k in (0..m).rev() {
        let mut sum = rows[k].rhs;
        if k + 1 < m {
            sum -= rows[k].u1 * rows[k + 1].rhs;
        }
        if k + 2 < m {
            sum -= rows[k].u2 * rows[k + 2].rhs;
        }
        let pivot = rows[k].diag;
        rows[k].rhs = if pivot.abs() > 1e-14 && pivot.is_finite() {
            sum / pivot
        } else {
            0.0
        };
    }
}

/// Computes `(lower, diagonal, upper, rhs)` for a smooth knot `i`.
#[inline]
fn smoothing_coeffs(knots: &[Knot], i: usize) -> (f64, f64, f64, f64) {
    let n = knots.len();
    let previous = &knots[if i == 0 { n - 1 } else { i - 1 }];
    let next = &knots[if i + 1 == n { 0 } else { i + 1 }];
    let before = previous.after;
    let after = knots[i].after;
    let total = before.ticks + after.ticks;
    let weight_l = after.ticks / total;
    let weight_r = before.ticks / total;

    // Equalize d²y/dt² on the two spans. At this knot the handle lengths are
    // h/3. A fixed neighbor can have a nonuniform time handle, so its effective
    // dt changes the diagonal and its dv contributes directly to the RHS.
    let mut lower = 0.0;
    let mut diagonal = 0.0;
    let mut upper = 0.0;
    let mut rhs = weight_l * before.secant + weight_r * after.secant;
    if previous.is_smooth() {
        lower = weight_l / 3.0;
        diagonal += 2.0 * lower;
    } else {
        let prev_t = KeyTangent {
            out_dt: previous.out_dt,
            out_dv: previous.out_dv,
            ..KeyTangent::default()
        };
        let cur_t = KeyTangent {
            in_dt: -before.ticks / 3.0,
            in_dv: 0.0,
            ..KeyTangent::default()
        };
        let ((dt, dv), _) = monotone_span_handles(before.ticks, &prev_t, &cur_t);
        diagonal += weight_l * ((before.ticks - dt) / before.ticks);
        rhs -= weight_l * (dv / before.ticks);
    }
    if next.is_smooth() {
        upper = weight_r / 3.0;
        diagonal += 2.0 * upper;
    } else {
        let cur_t = KeyTangent {
            out_dt: after.ticks / 3.0,
            out_dv: 0.0,
            ..KeyTangent::default()
        };
        let next_t = KeyTangent {
            in_dt: next.in_dt,
            in_dv: next.in_dv,
            ..KeyTangent::default()
        };
        let (_, (dt, dv)) = monotone_span_handles(after.ticks, &cur_t, &next_t);
        diagonal += weight_r * ((after.ticks + dt) / after.ticks);
        rhs += weight_r * (dv / after.ticks);
    }
    if lower == 0.0 && upper == 0.0 && diagonal == 0.0 {
        // Two full-span fixed handles make acceleration matching independent of this slope.
        return (0.0, 1.0, 0.0, knots[i].out_dv / knots[i].out_dt);
    }
    (lower, diagonal, upper, rhs)
}

fn solve_cyclic(rows: &mut [CyclicRow]) {
    let last = rows.len() - 1;
    if last == 1 {
        // Three keys have two distinct cyclic phases. Both neighbors of a phase
        // are the other phase, so the two off-diagonal contributions coincide.
        rows[0].upper += rows[0].lower;
        rows[1].lower += rows[1].upper;
        thomas_cyclic(rows);
        return;
    }
    let upper_corner = rows[0].lower;
    let lower_corner = rows[last].upper;
    if upper_corner == 0.0 && lower_corner == 0.0 {
        thomas_cyclic(rows);
        return;
    }

    // Sherman-Morrison with the two corner entries as a rank-one correction
    // to the tridiagonal system. Thomas advances both right-hand sides together.
    let gamma = -rows[0].diagonal;
    let tail_weight = upper_corner / gamma;
    rows[0].diagonal -= gamma;
    rows[last].diagonal -= tail_weight * lower_corner;
    rows[0].correction = gamma;
    rows[last].correction = lower_corner;
    thomas_cyclic(rows);
    let amount = (rows[0].rhs + tail_weight * rows[last].rhs)
        / (1.0 + rows[0].correction + tail_weight * rows[last].correction);
    for row in rows {
        row.rhs -= amount * row.correction;
    }
}

fn thomas_cyclic(rows: &mut [CyclicRow]) {
    for i in 1..rows.len() {
        let previous = rows[i - 1];
        let row = &mut rows[i];
        let weight = row.lower / previous.diagonal;
        row.diagonal -= weight * previous.upper;
        row.rhs -= weight * previous.rhs;
        row.correction -= weight * previous.correction;
    }
    let (mut rhs, mut correction) = (0.0, 0.0);
    for row in rows.iter_mut().rev() {
        row.rhs = (row.rhs - row.upper * rhs) / row.diagonal;
        row.correction = (row.correction - row.upper * correction) / row.diagonal;
        rhs = row.rhs;
        correction = row.correction;
    }
}
