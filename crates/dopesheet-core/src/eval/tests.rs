mod clips;
mod curves;
mod events;

use crate::curve::{Interpolation, KeyTangent};
use crate::time::{Tick, TickRange, TickReal};

fn t(tick: i64) -> TickReal {
    Tick(tick).into()
}

fn real(ticks: f64) -> TickReal {
    TickReal::try_from_f64(ticks).unwrap()
}

fn range(start: i64, duration: i64) -> TickRange {
    TickRange::try_new(Tick(start), Tick(duration)).unwrap()
}

fn linear() -> KeyTangent {
    KeyTangent {
        interpolation: Interpolation::Linear,
        ..KeyTangent::default()
    }
}
