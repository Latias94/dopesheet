use alloc::{string::String, vec::Vec};
use core::ops::Range;

use crate::id::{ClipId, KeyId, MarkerId, TrackId};
use crate::interaction::SelectionSet;
use crate::model::{TimelineDoc, TopologyIndex, TrackEntry, TrackFlags, TrackKind, TrackTree};

use super::{RowMetrics, ViewOverlayInput, Viewport2D};
use crate::error::{CoreError, Result};

/// Pane-local criteria. Active criteria are combined, and groups can expose matching children.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TrackFilter {
    /// ASCII case-insensitive substring of the track name.
    pub name_query: String,
    /// Shows tracks that own at least one key, clip, or marker.
    pub animated_only: bool,
    /// Shows selected tracks and tracks that own selected keys, clips, or markers.
    pub selected_only: bool,
}

impl TrackFilter {
    pub fn is_active(&self) -> bool {
        !self.name_query.is_empty() || self.animated_only || self.selected_only
    }

    fn matches(&self, entry: &TrackEntry, selected: impl FnOnce() -> bool) -> bool {
        let query = self.name_query.as_bytes();
        (!self.animated_only || has_items(entry.kind()))
            && (!self.selected_only || selected())
            && (query.is_empty()
                || entry
                    .properties()
                    .name
                    .as_bytes()
                    .windows(query.len())
                    .any(|part| part.eq_ignore_ascii_case(query)))
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TrackVisibility<'a> {
    pub collapsed: &'a [TrackId],
    pub filter: Option<&'a TrackFilter>,
    pub selected_tracks: &'a [TrackId],
    pub selected_keys: &'a [(TrackId, KeyId)],
    pub selected_clips: &'a [ClipId],
    pub selected_markers: &'a [MarkerId],
}

impl<'a> TrackVisibility<'a> {
    pub fn with_selection(self, selection: &'a SelectionSet) -> Self {
        Self {
            selected_tracks: &selection.tracks,
            selected_keys: &selection.keys,
            selected_clips: &selection.clips,
            selected_markers: &selection.markers,
            ..self
        }
    }

    pub fn rows(self, doc: &'a TimelineDoc) -> impl Iterator<Item = TrackRow<'a>> + 'a {
        let tree = doc.track_tree();
        let mut rows = walk(tree, tree.roots(), self.collapsed).peekable();
        core::iter::from_fn(move || {
            while let Some(row) = rows.next() {
                if self.matches(row) {
                    return Some(row);
                }
                if matches!(row.entry.kind(), TrackKind::Group) && !self.collapsed.contains(&row.id)
                {
                    let mut descendants = rows.clone();
                    while let Some(child) = descendants.next_if(|child| child.depth > row.depth) {
                        if self.matches(child) {
                            return Some(row);
                        }
                    }
                    rows = descendants;
                }
            }
            None
        })
    }

    /// Group summaries include matching keys inside collapsed groups.
    pub fn summary_rows(
        self,
        doc: &'a TimelineDoc,
        group: TrackId,
    ) -> impl Iterator<Item = TrackRow<'a>> + 'a {
        let tree = doc.track_tree();
        walk(tree, tree.children_of(group).unwrap_or_default(), &[])
            .filter(move |&row| self.matches(row))
    }

    fn matches(self, row: TrackRow<'_>) -> bool {
        self.filter.is_none_or(|filter| {
            filter.matches(row.entry, || self.has_selection(row.id, row.entry.kind()))
        })
    }

    fn has_selection(self, id: TrackId, kind: &TrackKind) -> bool {
        if self.selected_tracks.contains(&id) {
            return true;
        }
        match kind {
            TrackKind::Clip(track) => self
                .selected_clips
                .iter()
                .any(|clip| track.clips().contains(clip)),
            TrackKind::Marker(track) => self
                .selected_markers
                .iter()
                .any(|marker| track.markers().contains(marker)),
            _ => self
                .selected_keys
                .iter()
                .any(|&(track, key)| track == id && owns_key(kind, key)),
        }
    }
}

fn owns_key(kind: &TrackKind, key: KeyId) -> bool {
    match kind {
        TrackKind::Curve(track) => track.dense_index(key).is_some(),
        TrackKind::Quat(track) => track.dense_index(key).is_some(),
        TrackKind::Discrete(track) => track.dense_index(key).is_some(),
        _ => false,
    }
}

fn has_items(kind: &TrackKind) -> bool {
    match kind {
        TrackKind::Group => false,
        TrackKind::Curve(track) => !track.times().is_empty(),
        TrackKind::Quat(track) => !track.times().is_empty(),
        TrackKind::Discrete(track) => !track.times().is_empty(),
        TrackKind::Clip(track) => !track.clips().is_empty(),
        TrackKind::Marker(track) => !track.markers().is_empty(),
    }
}

#[derive(Clone, Debug, Default)]
struct Bits(Vec<u64>);

impl Bits {
    fn reset(&mut self, len: usize) {
        self.0.clear();
        self.0.resize(len.div_ceil(64), 0);
    }

    fn insert(&mut self, index: usize) {
        self.0[index / 64] |= 1 << (index % 64);
    }

    fn get(&self, index: usize) -> bool {
        self.0
            .get(index / 64)
            .is_some_and(|word| word & (1 << (index % 64)) != 0)
    }

    fn mark_tracks(&mut self, topology: &TopologyIndex, tracks: impl Iterator<Item = TrackId>) {
        for index in tracks.filter_map(|track| topology.index_of(track)) {
            self.insert(index);
        }
    }
}

/// Pane-local filter masks indexed by the shared topology's preorder.
#[derive(Clone, Debug, Default)]
pub struct FilterWorkspace {
    self_match: Bits,
    subtree_match: Bits,
    expanded_match: Bits,
    selected_owner: Bits,
    collapsed: Bits,
    temp_filter_expanded: Bits,
    visible_curves: Vec<TrackId>,
}

impl FilterWorkspace {
    /// Rebuild after a filter, selection, content, collapse or topology change.
    /// Temporary expansions apply only while a filter is active. All buffers
    /// are sized for the entire topology, even when the first result is empty.
    pub fn rebuild(
        &mut self,
        doc: &TimelineDoc,
        topology: &TopologyIndex,
        overlay: &ViewOverlayInput<'_>,
        temp_filter_expanded: &[TrackId],
        rows: &mut ExpandedRowIndex,
    ) {
        assert!(
            topology.is_current(doc),
            "refresh the track topology before filtering"
        );
        let input = overlay.track_visibility();
        let nodes = topology.nodes();
        for mask in [
            &mut self.self_match,
            &mut self.subtree_match,
            &mut self.expanded_match,
            &mut self.selected_owner,
            &mut self.collapsed,
            &mut self.temp_filter_expanded,
        ] {
            mask.reset(nodes.len());
        }
        self.collapsed
            .mark_tracks(topology, input.collapsed.iter().copied());
        if input.filter.is_some() {
            self.temp_filter_expanded
                .mark_tracks(topology, temp_filter_expanded.iter().copied());
        }
        if input.filter.is_some_and(|filter| filter.selected_only) {
            self.mark_selection(doc, topology, input);
        }

        rows.by_slot.clear();
        rows.by_slot
            .resize(doc.track_slot_count(), RowSlot::Missing);
        // Children have already contributed their matches when we visit a
        // parent. Collapse blocks only the expanded contribution.
        for (i, node) in nodes.iter().enumerate().rev() {
            if node.effective_hidden {
                continue;
            }
            let entry = doc.track(node.track).expect("current topology");
            if input
                .filter
                .is_none_or(|filter| filter.matches(entry, || self.selected_owner.get(i)))
            {
                self.self_match.insert(i);
                self.subtree_match.insert(i);
                self.expanded_match.insert(i);
                rows.by_slot[node.track.index() as usize] = RowSlot::Summary(node.track);
            }
            if let Some(parent) = node.parent {
                if self.subtree_match.get(i) {
                    self.subtree_match.insert(parent);
                }
                if self.expanded_match.get(i) && !self.is_collapsed(parent) {
                    self.expanded_match.insert(parent);
                }
            }
        }

        self.visible_curves.clear();
        self.visible_curves.reserve(nodes.len());
        rows.rows.clear();
        rows.rows.reserve(nodes.len());
        let mut i = 0;
        while i < nodes.len() {
            let node = &nodes[i];
            if !self.expanded_match.get(i) {
                i = node.subtree_end;
                continue;
            }
            let curve = matches!(
                doc.track(node.track).expect("current topology").kind(),
                TrackKind::Curve(_)
            );
            rows.by_slot[node.track.index() as usize] = RowSlot::Visible {
                row: rows.rows.len(),
                curve,
                matched: self.self_match.get(i),
            };
            rows.rows.push(node.track);
            if curve {
                self.visible_curves.push(node.track);
            }
            i = if self.is_collapsed(i) {
                node.subtree_end
            } else {
                i + 1
            };
        }
    }

    fn mark_selection(
        &mut self,
        doc: &TimelineDoc,
        topology: &TopologyIndex,
        input: TrackVisibility<'_>,
    ) {
        let keys = input
            .selected_keys
            .iter()
            .filter_map(|&(track, key)| owns_key(doc.track(track)?.kind(), key).then_some(track));
        let clips = input
            .selected_clips
            .iter()
            .filter_map(|&id| doc.clip_owner(id));
        let markers = input
            .selected_markers
            .iter()
            .filter_map(|&id| doc.marker_owner(id));
        self.selected_owner.mark_tracks(
            topology,
            input
                .selected_tracks
                .iter()
                .copied()
                .chain(keys)
                .chain(clips)
                .chain(markers),
        );
    }

    pub fn visible_curves(&self) -> &[TrackId] {
        &self.visible_curves
    }

    pub fn is_collapsed(&self, preorder: usize) -> bool {
        self.collapsed.get(preorder) && !self.temp_filter_expanded.get(preorder)
    }

    pub fn self_match(&self, preorder: usize) -> bool {
        self.self_match.get(preorder)
    }

    /// Includes matching descendants below collapsed groups.
    pub fn subtree_match(&self, preorder: usize) -> bool {
        self.subtree_match.get(preorder)
    }

    /// Local subtree result. Use the row index to also account for ancestors.
    pub fn expanded_match(&self, preorder: usize) -> bool {
        self.expanded_match.get(preorder)
    }
}

#[derive(Clone, Copy, Debug)]
enum RowSlot {
    Missing,
    Summary(TrackId),
    Visible {
        row: usize,
        curve: bool,
        matched: bool,
    },
}

/// Dense expanded rows with a generation-checked inverse mapping.
#[derive(Clone, Debug, Default)]
pub struct ExpandedRowIndex {
    rows: Vec<TrackId>,
    by_slot: Vec<RowSlot>,
}

impl ExpandedRowIndex {
    pub fn rows(&self) -> &[TrackId] {
        &self.rows
    }

    pub fn row_of_track(&self, track: TrackId) -> Option<usize> {
        let &RowSlot::Visible { row, .. } = self.by_slot.get(track.index() as usize)? else {
            return None;
        };
        (self.rows[row] == track).then_some(row)
    }

    pub(crate) fn is_visible_curve(&self, track: TrackId) -> bool {
        matches!(self.by_slot.get(track.index() as usize), Some(RowSlot::Visible { row, curve: true, .. }) if self.rows[*row] == track)
    }

    pub(crate) fn matches_summary(&self, track: TrackId) -> bool {
        match self.by_slot.get(track.index() as usize) {
            Some(RowSlot::Summary(id)) => *id == track,
            Some(RowSlot::Visible { row, matched, .. }) => *matched && self.rows[*row] == track,
            _ => false,
        }
    }

    /// Rows intersecting the half-open pane in content coordinates.
    pub fn visible_window(
        &self,
        scroll_y_px: f32,
        pane_height_px: f32,
        row_height_px: f32,
    ) -> Range<usize> {
        if !scroll_y_px.is_finite()
            || scroll_y_px < 0.0
            || !pane_height_px.is_finite()
            || pane_height_px <= 0.0
            || !row_height_px.is_finite()
            || row_height_px <= 0.0
        {
            return 0..0;
        }
        RowAxis {
            pane_top: 0.0,
            pane_bottom: f64::from(pane_height_px),
            scroll_y: f64::from(scroll_y_px),
            row_height: f64::from(row_height_px),
        }
        .visible_range(self.rows.len())
    }

    /// Hit test in pane-local coordinates, with a shared edge owned by the lower row.
    pub fn row_at_y(&self, y_px: f32, scroll_y_px: f32, row_height_px: f32) -> Option<usize> {
        if !y_px.is_finite()
            || y_px < 0.0
            || !scroll_y_px.is_finite()
            || scroll_y_px < 0.0
            || !row_height_px.is_finite()
            || row_height_px <= 0.0
        {
            return None;
        }
        RowAxis {
            pane_top: 0.0,
            pane_bottom: f64::INFINITY,
            scroll_y: f64::from(scroll_y_px),
            row_height: f64::from(row_height_px),
        }
        .row_at_canvas_y(y_px, self.rows.len())
    }
}

/// Alignment policy used when scrolling a target track row into view.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ScrollAlignment {
    /// Scroll the minimum distance needed to reveal the full row; no-op if already fully visible.
    #[default]
    Nearest,
    /// Align the row's top edge with the top of the dopesheet/outliner pane.
    Top,
    /// Center the row vertically inside the dopesheet/outliner pane.
    Center,
    /// Align the row's bottom edge with the bottom of the dopesheet/outliner pane.
    Bottom,
}

/// Canonical `f64` vertical row-axis coordinate transform shared by projection, hit-testing,
/// marquee clipping, scroll clamping, and outliner layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowAxis {
    pane_top: f64,
    pane_bottom: f64,
    scroll_y: f64,
    row_height: f64,
}

impl RowAxis {
    pub fn new(
        pane_top_px: f32,
        pane_bottom_px: f32,
        scroll_y_px: f32,
        row_height_px: f32,
    ) -> Result<Self> {
        if !pane_top_px.is_finite()
            || !pane_bottom_px.is_finite()
            || !scroll_y_px.is_finite()
            || scroll_y_px < 0.0
            || !row_height_px.is_finite()
            || row_height_px <= 0.0
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("RowAxis"));
        }
        let pane_top = f64::from(pane_top_px);
        let pane_bottom = f64::from(pane_bottom_px).max(pane_top);
        Ok(Self {
            pane_top,
            pane_bottom,
            scroll_y: f64::from(scroll_y_px),
            row_height: f64::from(row_height_px),
        })
    }

    /// Constructs the row axis for `viewport`'s dopesheet pane (or full below-ruler body in
    /// graph-only mode so independent outliners use the exact same coordinates).
    pub fn from_viewport(viewport: &Viewport2D) -> Result<Self> {
        viewport.validate_for_projection()?;
        let top = viewport.layout.ruler_height_px;
        let pane = viewport
            .pane_y_ranges()
            .dopesheet
            .unwrap_or((top, viewport.canvas_px.1.max(top)));
        Self::new(
            pane.0,
            pane.1,
            viewport.scroll_y_px,
            viewport.layout.row_height_px,
        )
    }

    #[inline]
    pub(crate) fn for_pane(viewport: &Viewport2D, pane: (f32, f32)) -> Self {
        let pane_top = f64::from(pane.0);
        Self {
            pane_top,
            pane_bottom: f64::from(pane.1).max(pane_top),
            scroll_y: f64::from(viewport.scroll_y_px),
            row_height: f64::from(viewport.layout.row_height_px),
        }
    }

    #[inline]
    pub const fn pane_top_px(self) -> f64 {
        self.pane_top
    }

    #[inline]
    pub const fn pane_bottom_px(self) -> f64 {
        self.pane_bottom
    }

    #[inline]
    pub fn pane_height_px(self) -> f64 {
        (self.pane_bottom - self.pane_top).max(0.0)
    }

    #[inline]
    pub const fn scroll_y_px(self) -> f64 {
        self.scroll_y
    }

    #[inline]
    pub const fn row_height_px(self) -> f64 {
        self.row_height
    }

    /// Scroll-independent top offset of `row_index` from the start of row 0.
    #[inline]
    pub fn content_y(self, row_index: usize) -> f64 {
        row_index as f64 * self.row_height
    }

    /// Scroll-independent vertical interval `(top, bottom)` of `row_index`.
    #[inline]
    pub fn content_bounds(self, row_index: usize) -> (f64, f64) {
        let top = self.content_y(row_index);
        (top, top + self.row_height)
    }

    /// Canvas-local vertical interval `(top, bottom)` before clipping to the pane.
    #[inline]
    pub fn screen_bounds(self, row_index: usize) -> (f64, f64) {
        let top = self.pane_top + self.content_y(row_index) - self.scroll_y;
        (top, top + self.row_height)
    }

    /// Canvas-local vertical interval clipped to `[pane_top, pane_bottom)`, or `None` if off-pane.
    #[inline]
    pub fn clipped_screen_bounds(self, row_index: usize) -> Option<(f64, f64)> {
        let (top, bottom) = self.screen_bounds(row_index);
        let lo = top.max(self.pane_top);
        let hi = bottom.min(self.pane_bottom);
        (lo < hi).then_some((lo, hi))
    }

    /// Exact row index whose half-open canvas interval `[top, bottom)` contains `canvas_y_px`
    /// inside `[pane_top, pane_bottom)`. Refined directly against `screen_bounds` so cached
    /// and uncached hit-testing have 0-ULP parity across all IEEE-754 inputs.
    pub fn row_at_canvas_y(self, canvas_y_px: f32, total_rows: usize) -> Option<usize> {
        if total_rows == 0 || !canvas_y_px.is_finite() {
            return None;
        }
        let y = f64::from(canvas_y_px);
        if y < self.pane_top || y >= self.pane_bottom {
            return None;
        }
        let content_y = (y - self.pane_top) + self.scroll_y;
        if !content_y.is_finite() || content_y < 0.0 {
            return None;
        }
        let approx = libm::floor(content_y / self.row_height);
        let mut row = if approx >= total_rows as f64 {
            total_rows - 1
        } else {
            approx as usize
        };
        while row > 0 && y < self.screen_bounds(row).0 {
            row -= 1;
        }
        while row < total_rows && y >= self.screen_bounds(row).1 {
            row += 1;
        }
        (row < total_rows && y >= self.screen_bounds(row).0 && y < self.screen_bounds(row).1)
            .then_some(row)
    }

    /// Exact contiguous range of rows intersecting `[pane_top, pane_bottom)`, matching
    /// `clipped_screen_bounds(i).is_some()` bit-for-bit.
    pub fn visible_range(self, total_rows: usize) -> Range<usize> {
        if total_rows == 0 || self.pane_top >= self.pane_bottom {
            return 0..0;
        }
        let height = self.row_height;
        let approx_start = libm::floor(self.scroll_y / height);
        let approx_end = libm::ceil((self.scroll_y + (self.pane_bottom - self.pane_top)) / height);
        let mut start = if approx_start <= 0.0 {
            0
        } else if approx_start >= total_rows as f64 {
            total_rows
        } else {
            approx_start as usize
        };
        while start > 0 && self.screen_bounds(start - 1).1 > self.pane_top {
            start -= 1;
        }
        while start < total_rows && self.screen_bounds(start).1 <= self.pane_top {
            start += 1;
        }
        let mut end = if approx_end <= start as f64 {
            start
        } else if approx_end >= total_rows as f64 {
            total_rows
        } else {
            approx_end as usize
        };
        while end < total_rows && self.screen_bounds(end).0 < self.pane_bottom {
            end += 1;
        }
        while end > start && self.screen_bounds(end - 1).0 >= self.pane_bottom {
            end -= 1;
        }
        start..end
    }

    /// Measures total content extent and nonnegative scroll clamp for `total_rows`.
    pub fn metrics(self, total_rows: usize) -> RowMetrics {
        let content = (total_rows as f64 * self.row_height).min(f64::from(f32::MAX));
        let max_scroll = (content - self.pane_height_px())
            .max(0.0)
            .min(f64::from(f32::MAX));
        RowMetrics {
            total_rows,
            content_height_px: content as f32,
            max_scroll_y_px: max_scroll as f32,
        }
    }

    /// Computes a clamped `scroll_y_px` that brings `row_index` into view per `alignment`.
    pub fn scroll_y_for_row(
        self,
        row_index: usize,
        total_rows: usize,
        alignment: ScrollAlignment,
    ) -> f32 {
        let metrics = self.metrics(total_rows);
        let max_scroll = f64::from(metrics.max_scroll_y_px);
        let pane_h = self.pane_height_px();
        let (row_top, row_bottom) = self.content_bounds(row_index);
        let target = match alignment {
            ScrollAlignment::Top => row_top,
            ScrollAlignment::Bottom => row_bottom - pane_h,
            ScrollAlignment::Center => f64::midpoint(row_top, row_bottom) - pane_h * 0.5,
            ScrollAlignment::Nearest => {
                // Between the two edge alignments, either the whole row is
                // visible or an oversized row already covers the entire pane.
                let bottom_aligned = row_bottom - pane_h;
                self.scroll_y
                    .clamp(row_top.min(bottom_aligned), row_top.max(bottom_aligned))
            }
        };
        target.clamp(0.0, max_scroll) as f32
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TrackRow<'a> {
    pub id: TrackId,
    pub entry: &'a TrackEntry,
    pub depth: usize,
}

/// Cache sibling tails for shallow groups. Parent links cover deeper descents.
fn walk<'a>(
    tree: TrackTree<'a>,
    roots: &'a [TrackId],
    collapsed: &'a [TrackId],
) -> impl Iterator<Item = TrackRow<'a>> + Clone + 'a {
    let mut resume: [&[TrackId]; 8] = [&[]; 8];
    let mut cursor = (roots, 0);
    core::iter::from_fn(move || {
        while let Some((&id, rest)) = cursor.0.split_first() {
            let (entry, depth) = (tree.get(id)?, cursor.1);
            let hidden = entry.properties().flags.contains(TrackFlags::HIDDEN);
            cursor = if !hidden && !entry.children().is_empty() && !collapsed.contains(&id) {
                if let Some(tail) = resume.get_mut(depth) {
                    *tail = rest;
                }
                (entry.children(), depth + 1)
            } else {
                let (mut parent, mut siblings, mut level) = (entry.parent(), rest, depth);
                while siblings.is_empty() && level > 0 {
                    let id = parent?;
                    parent = tree.get(id)?.parent();
                    level -= 1;
                    if let Some(&tail) = resume.get(level) {
                        siblings = tail;
                        continue;
                    }
                    let peers = tree.children_of(parent?)?;
                    siblings = &peers[peers.iter().position(|&peer| peer == id)? + 1..];
                }
                (siblings, level)
            };
            if !hidden {
                return Some(TrackRow { id, entry, depth });
            }
        }
        None
    })
}

pub(crate) fn row_bounds(viewport: &Viewport2D, pane_top: f32, index: usize) -> (f64, f64) {
    RowAxis::for_pane(viewport, (pane_top, pane_top)).screen_bounds(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        Clip, ClipTrack, CurveKey, CurveTrack, Marker, MarkerTrack, TrackProperties,
    };
    use crate::view::project_track_rows;
    use crate::{DocId, FrameRate, PayloadId, Tick, TickRange};

    #[test]
    fn sibling_cursors_resume_after_deep_groups_and_collapsed_subtrees() {
        let mut doc = TimelineDoc::new(DocId(1));
        let mut expected = Vec::new();
        let mut parents = Vec::new();
        let mut parent = None;
        for depth in 0..18 {
            let group = doc.add_track(parent, TrackKind::Group).unwrap();
            expected.push((group, depth));
            parents.push(parent);
            parent = Some(group);
        }
        for depth in (0..18).rev() {
            let sibling = doc.add_track(parents[depth], TrackKind::Group).unwrap();
            expected.push((sibling, depth));
        }
        let viewport = Viewport2D {
            canvas_px: (960., 2400.),
            ..Default::default()
        };
        let mut rows = Vec::new();
        for at in [None, Some(12), Some(8), Some(7), Some(0)] {
            let collapsed = at.map(|index: usize| expected[index].0);
            let overlay = ViewOverlayInput {
                collapsed_tracks: collapsed.as_slice(),
                ..Default::default()
            };
            let filtered: Vec<_> = expected
                .iter()
                .copied()
                .filter(|&(_, depth)| at.is_none_or(|n| depth <= n))
                .collect();
            let metrics = project_track_rows(&doc, &viewport, &overlay, &mut rows).unwrap();
            assert_eq!(metrics.total_rows, filtered.len());
            assert_eq!(
                rows.iter()
                    .map(|r| (r.track_id, r.depth))
                    .collect::<Vec<_>>(),
                filtered
            );
        }
    }

    fn named_curve(doc: &mut TimelineDoc, parent: Option<TrackId>) -> (TrackId, KeyId) {
        let mut curve = CurveTrack::default();
        let key = curve
            .insert_key(CurveKey::new(
                Tick(0),
                1.0,
                crate::curve::KeyTangent::default(),
            ))
            .unwrap();
        let track = doc.add_track(parent, TrackKind::Curve(curve)).unwrap();
        doc.set_track_properties(
            track,
            TrackProperties {
                name: "Left Arm".into(),
                ..Default::default()
            },
        )
        .unwrap();
        (track, key)
    }

    #[test]
    fn indexed_rows_match_the_direct_walk_at_every_depth_without_allocations() {
        for depth in [1, 8, 18, 64] {
            let mut doc = TimelineDoc::new(DocId(2));
            let mut groups = Vec::new();
            for _ in 0..depth {
                groups.push(
                    doc.add_track(groups.last().copied(), TrackKind::Group)
                        .unwrap(),
                );
            }
            let parent = groups.last().copied();
            let (leaf, key) = named_curve(&mut doc, parent);
            named_curve(&mut doc, parent);
            let hidden = doc.add_track(parent, TrackKind::Group).unwrap();
            let hidden_key = named_curve(&mut doc, Some(hidden));
            doc.set_track_properties(
                hidden,
                TrackProperties {
                    flags: TrackFlags::HIDDEN,
                    ..Default::default()
                },
            )
            .unwrap();
            let empty = doc
                .add_track(None, TrackKind::Curve(CurveTrack::default()))
                .unwrap();
            let (sibling, sibling_key) = named_curve(&mut doc, None);
            let clip_track = doc
                .add_track(None, TrackKind::Clip(ClipTrack::default()))
                .unwrap();
            let marker_track = doc
                .add_track(None, TrackKind::Marker(MarkerTrack::default()))
                .unwrap();
            let span = TickRange::try_new(Tick(0), Tick(10)).unwrap();
            let clip = doc
                .add_clip(
                    clip_track,
                    Clip::new(span, Tick(0), FrameRate::default(), PayloadId(1)).unwrap(),
                )
                .unwrap();
            let marker = doc
                .add_marker(marker_track, Marker::new(span, PayloadId(2), String::new()))
                .unwrap();
            let topology = TopologyIndex::build(&doc);
            let mut filter = FilterWorkspace::default();
            let mut rows = ExpandedRowIndex::default();
            let keys = [
                (leaf, key),
                hidden_key,
                (
                    sibling,
                    KeyId::from_raw(sibling_key.index(), sibling_key.generation() + 1),
                ),
            ];
            let selected = SelectionSet {
                tracks: alloc::vec![empty],
                keys: keys.to_vec(),
                clips: alloc::vec![clip],
                markers: alloc::vec![marker],
            };
            filter.rebuild(
                &doc,
                &topology,
                &ViewOverlayInput::default(),
                &[],
                &mut rows,
            );
            for name in ["", "aRm", "absent"] {
                for animated_only in [false, true] {
                    for selected_only in [false, true] {
                        let criteria = TrackFilter {
                            name_query: name.into(),
                            animated_only,
                            selected_only,
                        };
                        for collapsed in [&[][..], &groups[..1], &groups[depth - 1..], &groups[..]]
                        {
                            let overlay = ViewOverlayInput {
                                collapsed_tracks: collapsed,
                                track_filter: Some(&criteria),
                                track_filter_selection: Some(&selected),
                                ..Default::default()
                            };
                            let direct = overlay.track_visibility();
                            let expected: Vec<_> = direct.rows(&doc).map(|row| row.id).collect();
                            let curves: Vec<_> = direct
                                .rows(&doc)
                                .filter(|row| matches!(row.entry.kind(), TrackKind::Curve(_)))
                                .map(|row| row.id)
                                .collect();
                            let summary = direct.summary_rows(&doc, groups[0]).next().is_some();
                            let allocs = allocation_counter::measure(|| {
                                filter.rebuild(&doc, &topology, &overlay, &[], &mut rows);
                                assert_eq!(rows.rows(), expected);
                                assert_eq!(filter.visible_curves(), curves);
                                assert_eq!(
                                    filter.subtree_match(0),
                                    filter.self_match(0) || summary
                                );
                                for (index, &id) in expected.iter().enumerate() {
                                    assert_eq!(rows.row_of_track(id), Some(index));
                                }
                                assert_eq!(rows.row_of_track(hidden_key.0), None);
                                assert!(!filter.subtree_match(topology.index_of(hidden).unwrap()));
                            });
                            assert_eq!((allocs.count_total, allocs.bytes_total), (0, 0));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn temporary_search_expansion_restores_collapse_and_rejects_recycled_slots() {
        let mut doc = TimelineDoc::new(DocId(3));
        let root = doc.add_track(None, TrackKind::Group).unwrap();
        let (leaf, _) = named_curve(&mut doc, Some(root));
        let mut topology = TopologyIndex::build(&doc);
        let mut filter = FilterWorkspace::default();
        let mut rows = ExpandedRowIndex::default();
        let criteria = TrackFilter {
            name_query: "left".into(),
            ..Default::default()
        };
        let mut overlay = ViewOverlayInput {
            collapsed_tracks: &[root],
            track_filter: Some(&criteria),
            ..Default::default()
        };
        filter.rebuild(&doc, &topology, &overlay, &[], &mut rows);
        assert!(filter.subtree_match(0) && !filter.expanded_match(0));
        assert_eq!(rows.rows(), []);
        filter.rebuild(&doc, &topology, &overlay, &[root], &mut rows);
        assert_eq!(rows.rows(), [root, leaf]);
        overlay.track_filter = None;
        filter.rebuild(&doc, &topology, &overlay, &[root], &mut rows);
        assert_eq!(rows.rows(), [root]);
        doc.remove_track(leaf).unwrap();
        let replacement = doc.add_track(None, TrackKind::Group).unwrap();
        assert_eq!(replacement.index(), leaf.index());
        assert!(!topology.is_current(&doc));
        topology.rebuild(&doc);
        filter.rebuild(&doc, &topology, &overlay, &[], &mut rows);
        assert_eq!(rows.row_of_track(leaf), None);
        assert_eq!(rows.row_of_track(replacement), Some(1));
    }

    #[test]
    fn wide_sibling_projection_and_window_queries_allocate_nothing_after_warmup() {
        let mut doc = TimelineDoc::new(DocId(4));
        for _ in 0..8192 {
            let group = doc.add_track(None, TrackKind::Group).unwrap();
            doc.add_track(Some(group), TrackKind::Group).unwrap();
        }
        let mut topology = TopologyIndex::build(&doc);
        let mut filter = FilterWorkspace::default();
        let mut rows = ExpandedRowIndex::default();
        let overlay = ViewOverlayInput::default();
        let view = Viewport2D {
            scroll_y_px: 1000.0,
            ..Viewport2D::default()
        };
        let mut projected = Vec::new();
        project_track_rows(&doc, &view, &overlay, &mut projected).unwrap();
        filter.rebuild(&doc, &topology, &overlay, &[], &mut rows);
        let allocs = allocation_counter::measure(|| {
            topology.rebuild(&doc);
            filter.rebuild(&doc, &topology, &overlay, &[], &mut rows);
            let metrics = project_track_rows(&doc, &view, &overlay, &mut projected).unwrap();
            assert_eq!(metrics.total_rows, 16_384);
            assert_eq!(rows.rows().len(), metrics.total_rows);
            for row in &projected {
                assert!(rows.row_of_track(row.track_id).is_some());
            }
            assert_eq!(rows.visible_window(20.0, 40.0, 20.0), 1..3);
            assert_eq!(rows.visible_window(19.5, 41.0, 20.0), 0..4);
            assert_eq!(rows.visible_window(-20.0, 20.0, 20.0), 0..0);
            assert_eq!(rows.visible_window(327_670.0, 20.0, 20.0), 16_383..16_384);
            assert!(rows.visible_window(2.0, 0.0, 20.0).is_empty());
            assert_eq!(rows.row_at_y(0.5, 19.5, 20.0), Some(1));
            assert_eq!(rows.row_at_y(0.0, 327_680.0, 20.0), None);
            assert_eq!(rows.row_at_y(-1.0, 20.0, 20.0), None);
            assert_eq!(rows.row_at_y(0.0, 0.0, 0.0), None);
        });
        assert_eq!((allocs.count_total, allocs.bytes_total), (0, 0));
    }
}
