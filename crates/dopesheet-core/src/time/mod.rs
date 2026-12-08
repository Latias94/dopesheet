//! Integer Flicks (`Tick`), limb-safe `TickReal` (`Q64.64`), rational frame rates,
//! segmented tempo and meter maps, and an adaptive ruler (ADR-0001).

mod frame;
mod meter;
mod tempo;
mod tick;

#[cfg(feature = "edit")]
pub mod ruler;

pub use frame::{FrameRate, SmpteTimecode};
pub use meter::{SmallGrouping, TimeSigChange, TimeSigMap};
pub use tempo::{MAX_BPM, MIN_BPM, TempoCurve, TempoMap, TempoPoint};
pub use tick::{Tick, TickRange, TickReal};

/// Default canonical ticks per second: Facebook/Oculus Flicks (`2^9 * 3^2 * 5^5 * 7^2`).
///
/// Exactly divides `24/25/30/48/50/60/90/100/120/144/240 Hz`, audio `44.1k/48k/96k/192k Hz`,
/// and NTSC fractional rates (`24000/1001`, `30000/1001`, `60000/1001`).
pub const FLICKS_PER_SECOND: i64 = 705_600_000;

/// Document-level canonical timebase combining ticks/sec, display frame rate, and musical maps.
#[derive(Clone, PartialEq, Debug)]
pub struct Timebase {
    pub ticks_per_second: i64,
    pub frame_rate: FrameRate,
    pub tempo_map: TempoMap,
    pub time_sig_map: TimeSigMap,
}

impl Default for Timebase {
    fn default() -> Self {
        Self {
            ticks_per_second: FLICKS_PER_SECOND,
            frame_rate: FrameRate::FPS_60,
            tempo_map: TempoMap::default(),
            time_sig_map: TimeSigMap::default(),
        }
    }
}

const fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

#[cfg(test)]
mod tests;
