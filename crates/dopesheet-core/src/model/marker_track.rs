//! Point and range markers stored in the document's generational arena.

use alloc::{string::String, vec::Vec};

use crate::id::{MarkerId, PayloadId};
use crate::time::{Tick, TickRange};

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Marker {
    pub id: MarkerId,
    pub range: TickRange,
    pub payload: PayloadId,
    pub color_token: u32,
    pub label: String,
}

impl Marker {
    /// Creates a marker for insertion into a document, which assigns the marker ID.
    pub fn new(range: TickRange, payload: PayloadId, label: String) -> Self {
        Self {
            id: MarkerId::from_raw(0, 0),
            range,
            payload,
            color_token: 0,
            label,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct MarkerTrack {
    pub(super) markers: Vec<MarkerId>,
    pub(super) max_end: Vec<Tick>,
    pub(super) has_ranges: bool,
}

impl MarkerTrack {
    /// Marker handles in `(range.start(), id)` order.
    pub fn markers(&self) -> &[MarkerId] {
        &self.markers
    }

    /// Prefix maximum of each marker's `range.end()`, aligned with [`Self::markers`].
    pub fn max_end(&self) -> &[Tick] {
        &self.max_end
    }

    /// Returns `true` when at least one marker on this track has non-zero duration.
    pub const fn has_ranges(&self) -> bool {
        self.has_ranges
    }
}
