use alloc::vec::Vec;

use crate::error::{CoreError, Result};
use crate::time::Tick;

use super::extrap::secant;
use super::{CurveSmoothMode, KeyTangent, TangentMode, correct_bezpart_span};

/// Reusable storage for local tangent recalculation and continuous acceleration.
#[derive(Debug, Default)]
pub struct TangentScratch {
    knots: Vec<Knot>,
    rows: Vec<Row>,
}

impl TangentScratch {
    /// Preallocates storage for a track with `key_count` keys.
    pub fn with_capacity(key_count: usize) -> Self {
        Self {
            knots: Vec::with_capacity(key_count),
            rows: Vec::with_capacity(key_count),
        }
    }

    /// Ensures storage for at least `key_count` keys, across both smoothing modes.
    pub fn reserve(&mut self, key_count: usize) {
        self.knots
            .reserve(key_count.saturating_sub(self.knots.len()));
        self.rows.reserve(key_count.saturating_sub(self.rows.len()));
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Span {
    ticks: f64,
    secant: f64,
}

#[derive(Clone, Copy, Debug)]
struct Knot {
    incoming_value: f64,
    after: Span,
    tangent: KeyTangent,
    // None fixes both handles, including at a discontinuity with two distinct slopes.
    smooth_range: Option<[f64; 2]>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Row {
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
    scratch.reserve(times.len());
    let knots = &mut scratch.knots;
    knots.clear();
    for (i, (&value, &tangent)) in values.iter().zip(tangents.iter()).enumerate() {
        let incoming_value = pre_value(i).unwrap_or(value);
        if !value.is_finite() || !incoming_value.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("tangent input value"));
        }
        knots.push(Knot {
            incoming_value,
            after: Span::default(),
            tangent,
            smooth_range: None,
        });
    }
    for (i, times) in times.windows(2).enumerate() {
        let ticks = times[1].diff_i128(times[0]) as f64;
        if ticks <= 0.0 {
            return Err(CoreError::InvariantViolation("tangent times must increase"));
        }
        knots[i].after = Span {
            ticks,
            secant: secant(values[i], knots[i + 1].incoming_value, ticks),
        };
    }
    let last = times.len() - 1;
    let cyclic = cyclic_handles
        && last >= 2
        && [0, last].into_iter().all(|i| {
            is_auto(knots[i].tangent.tangent_mode) && knots[i].incoming_value == values[i]
        });
    let count = if cyclic { last } else { times.len() };
    let clamp_seam = cyclic && knots[last].tangent.tangent_mode == TangentMode::AutoClamped;
    for i in 0..count {
        let mode = knots[i].tangent.tangent_mode;
        let before = if i == 0 && cyclic {
            knots[last - 1].after
        } else {
            i.checked_sub(1).map_or(Span::default(), |p| knots[p].after)
        };
        let after = knots[i].after;
        let discontinuous = knots[i].incoming_value != values[i];
        let clamped = mode == TangentMode::AutoClamped || (i == 0 && clamp_seam);
        let can_smooth = smooth_mode == CurveSmoothMode::ContinuousAccel
            && before.ticks > 0.0
            && after.ticks > 0.0;
        init_knot(
            &mut knots[i],
            before,
            after,
            discontinuous,
            clamped,
            can_smooth,
        );
    }

    if smooth_mode == CurveSmoothMode::ContinuousAccel {
        smooth(&mut knots[..count], cyclic, &mut scratch.rows)?;
    }
    if cyclic {
        let seam = knots[0].tangent;
        let end = &mut knots[last].tangent;
        end.in_dt = seam.in_dt;
        end.in_dv = seam.in_dv;
        end.out_dt = seam.out_dt;
        end.out_dv = seam.out_dv;
    }
    for knot in knots.iter() {
        knot.tangent.validate()?;
    }
    for (handle, knot) in tangents.iter_mut().zip(knots) {
        *handle = knot.tangent;
    }
    Ok(())
}

fn is_auto(mode: TangentMode) -> bool {
    matches!(mode, TangentMode::Auto | TangentMode::AutoClamped)
}

fn init_knot(
    knot: &mut Knot,
    before: Span,
    after: Span,
    discontinuous: bool,
    clamped: bool,
    can_smooth: bool,
) {
    if matches!(
        knot.tangent.tangent_mode,
        TangentMode::Aligned | TangentMode::Free
    ) {
        return;
    }
    let left = if before.ticks == 0.0 { after } else { before };
    let right = if after.ticks == 0.0 { before } else { after };
    knot.tangent.in_dt = -left.ticks / 3.0;
    knot.tangent.out_dt = right.ticks / 3.0;
    if knot.tangent.tangent_mode == TangentMode::Vector || discontinuous {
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
        knot.tangent.in_dv = knot.tangent.in_dt * left_slope;
        knot.tangent.out_dv = knot.tangent.out_dt * right_slope;
        return;
    }
    let range = if clamped {
        clamp_range(left.secant, right.secant)
    } else {
        [f64::NEG_INFINITY, f64::INFINITY]
    };
    let slope = (0.5 * left.secant + 0.5 * right.secant).clamp(range[0], range[1]);
    set_slope(&mut knot.tangent, slope);
    if can_smooth && range[0] < range[1] {
        knot.smooth_range = Some(range);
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

fn smooth(knots: &mut [Knot], cyclic: bool, rows: &mut Vec<Row>) -> Result<()> {
    if !knots.iter().any(|k| k.smooth_range.is_some()) {
        return Ok(());
    }
    loop {
        rows.clear();
        rows.extend((0..knots.len()).map(|i| smoothing_row(knots, i)));
        solve(rows, cyclic);

        // Fix newly constrained slopes, then solve with those slopes as additional
        // boundary conditions. Clamping the final output alone would break C² at
        // neighboring unconstrained knots. Each retry fixes at least one new knot.
        let mut constrained = false;
        for (knot, row) in knots.iter_mut().zip(rows.iter()) {
            if let Some([lo, hi]) = knot.smooth_range {
                if row.rhs.is_nan() {
                    return Err(CoreError::NonFiniteOrOutOfDomain("continuous acceleration"));
                }
                let slope = row.rhs.clamp(lo, hi);
                set_slope(&mut knot.tangent, slope);
                if !(lo..=hi).contains(&row.rhs) {
                    knot.smooth_range = None;
                    constrained = true;
                }
            }
        }
        if !constrained {
            return Ok(());
        }
    }
}

fn smoothing_row(knots: &[Knot], i: usize) -> Row {
    if knots[i].smooth_range.is_none() {
        return Row {
            diagonal: 1.0,
            ..Row::default()
        };
    }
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
    let mut row = Row {
        rhs: weight_l * before.secant + weight_r * after.secant,
        ..Row::default()
    };
    if previous.smooth_range.is_some() {
        row.lower = weight_l / 3.0;
        row.diagonal += 2.0 * row.lower;
    } else {
        let tangent = previous.tangent;
        let ((dt, dv), _) =
            correct_bezpart_span(before.ticks, (tangent.out_dt, tangent.out_dv), (0.0, 0.0));
        row.diagonal += weight_l * ((before.ticks - dt) / before.ticks);
        row.rhs -= weight_l * (dv / before.ticks);
    }
    if next.smooth_range.is_some() {
        row.upper = weight_r / 3.0;
        row.diagonal += 2.0 * row.upper;
    } else {
        let tangent = next.tangent;
        let (_, (dt, dv)) =
            correct_bezpart_span(after.ticks, (0.0, 0.0), (tangent.in_dt, tangent.in_dv));
        row.diagonal += weight_r * ((after.ticks + dt) / after.ticks);
        row.rhs += weight_r * (dv / after.ticks);
    }
    if row.diagonal == 0.0 {
        // Two full-span fixed handles make acceleration matching independent of this slope.
        let tangent = knots[i].tangent;
        return Row {
            diagonal: 1.0,
            rhs: tangent.out_dv / tangent.out_dt,
            ..Row::default()
        };
    }
    row
}

fn solve(rows: &mut [Row], cyclic: bool) {
    if !cyclic {
        thomas(rows);
        return;
    }
    let last = rows.len() - 1;
    if last == 1 {
        // Three keys have two distinct cyclic phases. Both neighbors of a phase
        // are the other phase, so the two off-diagonal contributions coincide.
        rows[0].upper += rows[0].lower;
        rows[1].lower += rows[1].upper;
        thomas(rows);
        return;
    }
    let upper_corner = rows[0].lower;
    let lower_corner = rows[last].upper;
    if upper_corner == 0.0 && lower_corner == 0.0 {
        thomas(rows);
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
    thomas(rows);
    let amount = (rows[0].rhs + tail_weight * rows[last].rhs)
        / (1.0 + rows[0].correction + tail_weight * rows[last].correction);
    for row in rows {
        row.rhs -= amount * row.correction;
    }
}

fn thomas(rows: &mut [Row]) {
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
