//! Ergonomic facade over [`dopesheet_core`], providing optional serialization,
//! workspace helpers, interchange adapters, and parallel evaluation.

#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]

pub use dopesheet_core::*;

#[cfg(any(feature = "edit", feature = "gltf"))]
extern crate alloc;

#[cfg(feature = "gltf")]
pub mod gltf;

#[cfg(feature = "otio")]
pub mod otio;

#[cfg(feature = "parallel")]
pub mod parallel;

#[cfg(feature = "edit")]
pub mod format;

#[cfg(feature = "edit")]
pub mod workspace;

#[cfg(feature = "edit")]
pub use workspace::{DopesheetWorkspace, MultiViewHost, TimelinePaneView};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facade_reexports_flicks_and_tick() {
        assert_eq!(FLICKS_PER_SECOND, 705_600_000);
        assert_eq!(Tick::ZERO.as_i64(), 0);
    }
}
