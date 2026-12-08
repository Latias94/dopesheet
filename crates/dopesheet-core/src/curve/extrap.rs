use crate::time::{Tick, TickReal};

use super::Extrapolation;

/// Time and value transformation for an in-range or extrapolated sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExtrapolationMap {
    pub mapped_time: TickReal,
    pub value_offset: f64,
    /// For linear extrapolation use the endpoint value plus this slope times
    /// `eval_t.diff_f64(mapped_time)`.
    pub linear_slope: Option<f64>,
    /// Whether time traverses this ping-pong cycle in reverse.
    pub reversed: bool,
}

/// Maps an evaluation time using independent pre and post extrapolation modes.
///
/// `value_delta` is the value gained per cycle (`last_value - first_value`).
/// `endpoint_slopes` contains the pre and post slopes in value units per tick.
/// In-range samples, including both endpoint ticks, retain their exact time.
/// A zero-length domain holds its endpoint in any repeating mode.
pub fn map_extrapolation(
    eval_t: TickReal,
    first: Tick,
    last: Tick,
    pre: Extrapolation,
    post: Extrapolation,
    value_delta: f64,
    endpoint_slopes: [f64; 2],
) -> ExtrapolationMap {
    let start = TickReal::from_tick(first);
    let end = TickReal::from_tick(last);
    let mut map = ExtrapolationMap {
        mapped_time: eval_t,
        value_offset: 0.0,
        linear_slope: None,
        reversed: false,
    };
    let (mode, endpoint, slope) = if eval_t < start {
        (pre, start, endpoint_slopes[0])
    } else if eval_t > end {
        (post, end, endpoint_slopes[1])
    } else {
        return map;
    };
    map.mapped_time = endpoint;
    match mode {
        Extrapolation::Hold => {}
        Extrapolation::Linear => map.linear_slope = Some(slope),
        Extrapolation::Cycle | Extrapolation::CycleWithOffset | Extrapolation::PingPong => {
            let span = last.diff_i128(first);
            if span <= 0 {
                return map;
            }
            // The floor limb carries the quotient. Its nonnegative fraction cannot
            // cross a boundary because the cycle period is an integer number of ticks.
            let elapsed = eval_t.floor_tick().diff_i128(first);
            let phase = elapsed.rem_euclid(span);
            let cycle = elapsed.div_euclid(span);
            let frac_mask = (1i128 << TickReal::FRAC_BITS) - 1;
            let fraction = eval_t.raw_q64_64() & frac_mask;
            map.reversed = mode == Extrapolation::PingPong && (cycle & 1) != 0;
            map.mapped_time = if map.reversed {
                TickReal(((i128::from(last.0) - phase) << TickReal::FRAC_BITS) - fraction)
            } else {
                TickReal(((i128::from(first.0) + phase) << TickReal::FRAC_BITS) + fraction)
            };
            if mode == Extrapolation::CycleWithOffset {
                map.value_offset = cycle as f64 * value_delta;
            }
        }
    }
    map
}

/// Uses the endpoint's `(dt, dv)` tangent if it determines a finite slope, or
/// falls back to the chord between the ordered endpoint and neighbor samples.
/// A chord of zero tick length has slope zero.
pub fn extrapolation_endpoint_slope(
    endpoint_handle: Option<(f64, f64)>,
    left: (Tick, f64),
    right: (Tick, f64),
) -> f64 {
    if let Some((dt, dv)) = endpoint_handle
        && dt != 0.0
        && dt.is_finite()
    {
        let slope = dv / dt;
        if slope.is_finite() {
            return slope;
        }
    }
    let span = right.0.diff_i128(left.0) as f64;
    if span == 0.0 {
        0.0
    } else {
        secant(left.1, right.1, span)
    }
}

pub(super) fn secant(left: f64, right: f64, span: f64) -> f64 {
    let change = right - left;
    if change.is_finite() {
        change / span
    } else {
        right / span - left / span
    }
}
