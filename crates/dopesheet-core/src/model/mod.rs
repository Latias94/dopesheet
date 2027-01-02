//! Canonical timeline state, stable handles, and document-owned edit previews.

use crate::error::{CoreError, Result};
use crate::time::Tick;

mod arena;
pub mod clip_track;
pub mod curve_track;
pub mod discrete_track;
pub mod doc;
pub mod fade;
pub mod marker_track;
pub mod quat_track;
mod samples;
mod scale;
pub mod topology;
pub mod track;

pub mod dto;
#[cfg(feature = "edit")]
pub mod envelope;
#[cfg(feature = "edit")]
pub mod preview;
#[cfg(not(feature = "edit"))]
pub mod preview {
    pub use super::ReadView;
}
mod read_view;
pub use read_view::ReadView;

pub use clip_track::{
    Clip, ClipLoopMode, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CrossfadeEdge,
    FoldedMediaSample, LinkGroup, TransitionCurve, fold_media_tick,
};
pub use curve_track::{CurveKey, CurveTrack};
pub use discrete_track::DiscreteTrack;
pub use doc::{DocumentRevisions, LayerOrderPolicy, LayerStackDirection, TimeBounds, TimelineDoc};
pub use fade::{ClipFades, FadeCurve, FadeEnvelope, TransitionEnvelope};
pub use marker_track::{Marker, MarkerTrack};
pub use quat_track::QuatTrack;
pub use samples::{CurveSamples, PreValues};
pub use topology::{TopologyIndex, TopologyNode};
pub use track::{
    ChannelGroup, ChannelRole, TargetBinding, TrackEntry, TrackFlags, TrackKind, TrackProperties,
    TrackTree, UnitTag,
};

fn insertion_index(times: &[Tick], tick: Tick) -> Result<usize> {
    match times.binary_search(&tick) {
        Ok(_) => Err(CoreError::EditRejected("a key already occupies this tick")),
        Err(index) => Ok(index),
    }
}

fn update_index(times: &[Tick], old: usize, tick: Tick) -> Result<usize> {
    if times[old] == tick {
        return Ok(old);
    }
    let index = insertion_index(times, tick)?;
    Ok(index - usize::from(index > old))
}

#[cfg(test)]
mod tests;
