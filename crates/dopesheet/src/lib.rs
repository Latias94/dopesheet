//! Ergonomic facade over [`dopesheet_core`], bundling authoring workspaces, formatting
//! utilities, interchange codecs, and Rayon-backed parallel batch evaluation.
//!
//! # Features
//!
//! - `eval`: Re-exports the slim `no_std + alloc` runtime kernel from [`dopesheet_core`].
//! - `edit` *(default)*: Enables [`DopesheetWorkspace`], [`MultiViewHost`], [`TimelinePaneView`],
//!   and stack-allocated label formatting in [`mod@format`].
//! - `binary`: Enables the zero-dependency `.dsbin` v1 binary codec (`binary`).
//! - `std` *(default)*: Standard-library support.
//! - `serde`: Validated JSON / serde persistence DTOs.
//! - `gltf`: Zero-new-dependency glTF 2.0 `CUBICSPLINE` animation import/export (`gltf`).
//! - `otio`: `OpenTimelineIO` JSON interchange including nested `Stack.1` bundles (`otio`).
//! - `parallel`: Multi-threaded Rayon sharded batch evaluators (`parallel`).
//!
//! # Quick Start
//!
//! ```
//! # #[cfg(feature = "edit")]
//! # {
//! use dopesheet::view::Viewport2D;
//! use dopesheet::{DocId, DopesheetWorkspace};
//!
//! let mut workspace = DopesheetWorkspace::new(DocId(1), Viewport2D::default());
//! let snapshot = workspace.rebuild_snapshot().unwrap();
//! assert!(snapshot.visible_rows.is_empty());
//! # }
//! ```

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
pub use workspace::{
    DopesheetWorkspace, MultiViewHost, PlaybackIntervals, TimelineEditor, TimelinePaneView,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facade_reexports_flicks_and_tick() {
        assert_eq!(FLICKS_PER_SECOND, 705_600_000);
        assert_eq!(Tick::ZERO.as_i64(), 0);
    }
}
