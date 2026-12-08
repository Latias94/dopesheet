//! Authoritative generational `SoA` document model, tracks, channel groups,
//! document-owned `PreviewWorkspace`, and lazy 4-ary M4 envelope pyramid (Wave 1C).

use crate::id::{DocId, HistoryHeadId};

/// Placeholder canonical document type (implemented in Wave 1C).
#[derive(Clone, Debug, Default)]
pub struct TimelineDoc {
    pub doc_id: DocId,
    pub history_head: HistoryHeadId,
}
