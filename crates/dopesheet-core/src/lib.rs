//! Pure-Rust (`no_std + alloc`, `#![forbid(unsafe_code)]`) headless nonlinear sequencer,
//! dope sheet, and F-Curve evaluation & authoring kernel.
//!
//! # Feature Profiles
//! - `--no-default-features --features eval`: Slim shipping game runtime (`time`, `id`, `model`,
//!   `curve`, `eval`).
//! - `edit` (default): Full authoring suite adding `time::ruler`, `model::envelope`, `nle`,
//!   `transaction`, `interaction`, and `view`.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

#[cfg(feature = "binary")]
pub mod binary;
pub mod curve;
pub mod error;
pub mod eval;
pub mod id;
pub mod model;
pub mod time;

#[cfg(feature = "edit")]
pub mod interaction;
#[cfg(feature = "edit")]
pub mod nle;
#[cfg(feature = "edit")]
pub mod transaction;
#[cfg(feature = "edit")]
pub mod view;

pub use error::{CoreError, Result};
pub use id::{
    BindingSlotId, ChannelGroupId, ChannelPathId, ClipId, DocId, HistoryHeadId, InstanceId, KeyId,
    LeaseId, LinkGroupId, MarkerId, PayloadId, ScalarCurveRef, SessionId, SlotArena,
    SubSequenceBinding, SubSequenceConfig, SubSequenceRef, SubSequenceResolver, TrackId,
    TransitionId,
};
pub use time::{
    FLICKS_PER_SECOND, FrameRate, TempoCurve, TempoMap, TempoPoint, Tick, TickRange, TickReal,
    TimeSigChange, TimeSigMap, Timebase,
};
