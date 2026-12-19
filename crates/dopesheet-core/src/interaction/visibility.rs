//! Shared track membership and traversal for pane-local interaction.

use core::{fmt, ops::Range};

use crate::TrackId;
use crate::model::TopologyIndex;
use crate::view::{ExpandedRowIndex, FilterWorkspace};

/// Hidden subtrees are excluded in every scope, including custom predicates.
#[derive(Clone, Copy, Default)]
pub enum TrackVisibilityScope<'a> {
    AllTracks,
    #[default]
    FilteredTree,
    VisibleViewportTracks,
    Custom(&'a dyn Fn(TrackId) -> bool),
}

impl fmt::Debug for TrackVisibilityScope<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::AllTracks => "AllTracks",
            Self::FilteredTree => "FilteredTree",
            Self::VisibleViewportTracks => "VisibleViewportTracks",
            Self::Custom(_) => "Custom(..)",
        })
    }
}

/// Borrows the topology and the rows built from it. Changing the scroll
/// window requires only a new query, without rebuilding either index.
#[derive(Clone, Debug)]
pub struct VisibilityQuery<'a> {
    topology: &'a TopologyIndex,
    rows: &'a ExpandedRowIndex,
    window: Range<usize>,
    graph: Option<&'a [TrackId]>,
}

impl<'a> VisibilityQuery<'a> {
    /// An omitted window covers the entire expanded tree.
    pub fn new(
        topology: &'a TopologyIndex,
        rows: &'a ExpandedRowIndex,
        window: Option<Range<usize>>,
    ) -> Self {
        let len = rows.rows().len();
        let range = window.unwrap_or(0..len);
        let end = range.end.min(len);
        Self {
            topology,
            rows,
            window: range.start.min(end)..end,
            graph: None,
        }
    }

    /// The graph viewport contains the filtered scalar curves, independent of vertical scroll.
    pub fn for_graph(
        topology: &'a TopologyIndex,
        rows: &'a ExpandedRowIndex,
        filter: &'a FilterWorkspace,
    ) -> Self {
        Self {
            graph: Some(filter.visible_curves()),
            ..Self::new(topology, rows, None)
        }
    }

    pub fn topology(&self) -> &TopologyIndex {
        self.topology
    }

    pub fn is_visible(&self, track: TrackId, scope: TrackVisibilityScope<'_>) -> bool {
        if self
            .topology
            .get(track)
            .is_none_or(|node| node.effective_hidden)
        {
            return false;
        }
        match scope {
            TrackVisibilityScope::AllTracks => true,
            TrackVisibilityScope::FilteredTree => self.rows.row_of_track(track).is_some(),
            TrackVisibilityScope::VisibleViewportTracks if self.graph.is_some() => {
                self.rows.is_visible_curve(track)
            }
            TrackVisibilityScope::VisibleViewportTracks => self
                .rows
                .row_of_track(track)
                .is_some_and(|row| self.window.contains(&row)),
            TrackVisibilityScope::Custom(accept) => accept(track),
        }
    }

    /// Visits each track once in preorder. Optional group summaries extend the
    /// scope to matching descendants, including those below collapsed groups.
    pub fn tracks<'q>(
        &'q self,
        scope: TrackVisibilityScope<'q>,
        include_summary_descendants: bool,
    ) -> impl Iterator<Item = TrackId> + 'q {
        let nodes = self.topology.nodes();
        let rows = self.rows.rows();
        let selected = match scope {
            TrackVisibilityScope::FilteredTree => Some(rows),
            TrackVisibilityScope::VisibleViewportTracks => {
                Some(self.graph.unwrap_or(&rows[self.window.clone()]))
            }
            _ => None,
        };
        let mut indices = 0..selected.map_or(nodes.len(), <[TrackId]>::len);
        let mut subtree = 0..0;
        core::iter::from_fn(move || {
            loop {
                if let Some(row_ids) = selected {
                    if let Some(i) = subtree.next() {
                        let track = nodes[i].track;
                        if self.rows.matches_summary(track) || self.is_visible(track, scope) {
                            return Some(track);
                        }
                        continue;
                    }
                    let track = row_ids[indices.next()?];
                    if include_summary_descendants {
                        let i = self.topology.index_of(track)?;
                        // Rows inside this interval will be emitted by the subtree walk.
                        if i < subtree.end {
                            continue;
                        }
                        subtree = i + 1..nodes[i].subtree_end;
                    }
                    return Some(track);
                }
                let track = nodes[indices.next()?].track;
                if self.is_visible(track, scope) {
                    return Some(track);
                }
            }
        })
    }
}
