use alloc::{string::String, vec::Vec};
use core::ops::Range;

use crate::id::{ClipId, KeyId, MarkerId, TrackId};
use crate::interaction::SelectionSet;
use crate::model::{TimelineDoc, TopologyIndex, TrackEntry, TrackFlags, TrackKind, TrackTree};

use super::{RowLayoutConfig, RowMetrics, ViewOverlayInput, Viewport2D, VisibleTrackKind};
use crate::error::{CoreError, Result};

/// Bitmask of leaf track kinds accepted by [`TrackFilter`]. An empty mask (`0`) matches all kinds.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize), serde(transparent))]
pub struct TrackKindFilter(u8);

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for TrackKindFilter {
    fn deserialize<D>(deserializer: D) -> core::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let bits = u8::deserialize(deserializer)?;
        if (bits & !0x1F) != 0 {
            return Err(serde::de::Error::custom("unknown TrackKindFilter bits"));
        }
        Ok(Self(bits))
    }
}

impl TrackKindFilter {
    pub const ALL: Self = Self(0);
    pub const CURVE: Self = Self(1 << 0);
    pub const QUAT: Self = Self(1 << 1);
    pub const DISCRETE: Self = Self(1 << 2);
    pub const CLIP: Self = Self(1 << 3);
    pub const MARKER: Self = Self(1 << 4);

    #[inline]
    pub const fn bits(self) -> u8 {
        self.0
    }

    #[inline]
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits & 0x1F)
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub fn matches_kind(self, kind: &TrackKind) -> bool {
        if self.0 == 0 {
            return true;
        }
        let bit = match kind {
            TrackKind::Group => return false,
            TrackKind::Curve(_) => Self::CURVE,
            TrackKind::Quat(_) => Self::QUAT,
            TrackKind::Discrete(_) => Self::DISCRETE,
            TrackKind::Clip(_) => Self::CLIP,
            TrackKind::Marker(_) => Self::MARKER,
        };
        self.contains(bit)
    }
}

impl core::ops::BitOr for TrackKindFilter {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl core::ops::BitOrAssign for TrackKindFilter {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Pane-local criteria. Active criteria are combined, and groups can expose matching children.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TrackFilter {
    /// ASCII case-insensitive substring of the track name.
    pub name_query: String,
    /// Shows tracks that own at least one key, clip, or marker.
    pub animated_only: bool,
    /// Shows selected tracks and tracks that own selected keys, clips, or markers.
    pub selected_only: bool,
    /// Shows curve tracks carrying one or more active [`crate::curve::CurveModifier`]s.
    #[cfg_attr(feature = "serde", serde(default))]
    pub has_modifiers_only: bool,
    /// Optional lock-state filter (`Some(true)` = locked only, `Some(false)` = unlocked only).
    #[cfg_attr(feature = "serde", serde(default))]
    pub locked_filter: Option<bool>,
    /// Optional track-kind bitmask (`TrackKindFilter::ALL` = match all kinds).
    #[cfg_attr(feature = "serde", serde(default))]
    pub kind_mask: TrackKindFilter,
}

impl TrackFilter {
    pub fn is_active(&self) -> bool {
        !self.name_query.is_empty()
            || self.animated_only
            || self.selected_only
            || self.has_modifiers_only
            || self.locked_filter.is_some()
            || !self.kind_mask.is_empty()
    }

    /// Zero-allocation ASCII case-insensitive UTF-8 byte match range for search highlighting.
    pub fn name_match_range(&self, track_name: &str) -> Option<(u32, u32)> {
        let query = self.name_query.as_bytes();
        if query.is_empty() || query.len() > track_name.len() {
            return None;
        }
        let hay = track_name.as_bytes();
        for start in 0..=(hay.len() - query.len()) {
            let end = start + query.len();
            if track_name.is_char_boundary(start)
                && track_name.is_char_boundary(end)
                && hay[start..end].eq_ignore_ascii_case(query)
            {
                let s = u32::try_from(start).ok()?;
                let e = u32::try_from(end).ok()?;
                return Some((s, e));
            }
        }
        None
    }

    fn matches(&self, entry: &TrackEntry, selected: impl FnOnce() -> bool) -> bool {
        let has_mods = matches!(entry.kind(), TrackKind::Curve(c) if !c.modifiers().is_empty());
        let locked = entry.properties().flags.contains(TrackFlags::LOCKED);
        (!self.animated_only || has_items(entry.kind()))
            && (!self.has_modifiers_only || has_mods)
            && self.locked_filter.is_none_or(|want| locked == want)
            && self.kind_mask.matches_kind(entry.kind())
            && (!self.selected_only || selected())
            && (self.name_query.is_empty()
                || self.name_match_range(&entry.properties().name).is_some())
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TrackVisibility<'a> {
    pub overrides: &'a [(TrackId, f32)],
    pub collapsed: &'a [TrackId],
    pub filter: Option<&'a TrackFilter>,
    pub pinned_curves: &'a [TrackId],
    pub curve_isolation: super::CurveIsolationMode,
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
        let is_pinned = self.pinned_curves.contains(&row.id);
        if self.curve_isolation == super::CurveIsolationMode::SoloPinned
            && matches!(row.entry.kind(), TrackKind::Curve(_) | TrackKind::Quat(_))
            && !is_pinned
        {
            return false;
        }
        self.filter.is_none_or(|filter| {
            filter.matches(row.entry, || {
                is_pinned || self.has_selection(row.id, row.entry.kind())
            })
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
    visible_quats: Vec<TrackId>,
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
            let is_pinned = input.pinned_curves.contains(&node.track);
            let solo_ok = input.curve_isolation != super::CurveIsolationMode::SoloPinned
                || !matches!(entry.kind(), TrackKind::Curve(_) | TrackKind::Quat(_))
                || is_pinned;
            if solo_ok
                && input.filter.is_none_or(|filter| {
                    filter.matches(entry, || is_pinned || self.selected_owner.get(i))
                })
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
        self.visible_quats.clear();
        self.visible_quats.reserve(nodes.len());
        rows.row_tops.clear();
        rows.uniform_height = None;
        rows.min_height = 0.0;
        rows.rows.clear();
        rows.rows.reserve(nodes.len());
        let mut i = 0;
        while i < nodes.len() {
            let node = &nodes[i];
            if !self.expanded_match.get(i) {
                i = node.subtree_end;
                continue;
            }
            let kind = doc.track(node.track).expect("current topology").kind();
            let curve = matches!(kind, TrackKind::Curve(_));
            let quat = matches!(kind, TrackKind::Quat(_));
            rows.by_slot[node.track.index() as usize] = RowSlot::Visible {
                row: rows.rows.len(),
                curve,
                quat,
                matched: self.self_match.get(i),
            };
            rows.rows.push(node.track);
            if curve {
                self.visible_curves.push(node.track);
            } else if quat {
                self.visible_quats.push(node.track);
            }
            i = if self.is_collapsed(i) {
                node.subtree_end
            } else {
                i + 1
            };
        }
    }

    /// Filter and resolve row geometry using the overlay's per-track overrides.
    pub fn rebuild_with_layout(
        &mut self,
        doc: &TimelineDoc,
        topology: &TopologyIndex,
        overlay: &ViewOverlayInput<'_>,
        temp_filter_expanded: &[TrackId],
        layout: &RowLayoutConfig,
        rows: &mut ExpandedRowIndex,
    ) {
        self.rebuild(doc, topology, overlay, temp_filter_expanded, rows);
        rows.row_tops.reserve(topology.nodes().len() + 1);
        rows.rebuild_heights(doc, layout, overlay.row_height_overrides);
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

    pub fn visible_quats(&self) -> &[TrackId] {
        &self.visible_quats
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
        quat: bool,
        matched: bool,
    },
}

/// Dense expanded rows with a generation-checked inverse mapping.
#[derive(Clone, Debug, Default)]
pub struct ExpandedRowIndex {
    rows: Vec<TrackId>,
    by_slot: Vec<RowSlot>,
    row_tops: Vec<f64>,
    uniform_height: Option<f64>,
    min_height: f64,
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

    pub(crate) fn is_visible_quat(&self, track: TrackId) -> bool {
        matches!(self.by_slot.get(track.index() as usize), Some(RowSlot::Visible { row, quat: true, .. }) if self.rows[*row] == track)
    }

    pub(crate) fn matches_summary(&self, track: TrackId) -> bool {
        match self.by_slot.get(track.index() as usize) {
            Some(RowSlot::Summary(id)) => *id == track,
            Some(RowSlot::Visible { row, matched, .. }) => *matched && self.rows[*row] == track,
            _ => false,
        }
    }

    /// Build a prefix table in two linear passes. Scatter overrides through the
    /// generation-checked inverse map before summing, so input order is immaterial.
    pub fn rebuild_heights(
        &mut self,
        doc: &TimelineDoc,
        layout: &RowLayoutConfig,
        overrides: &[(TrackId, f32)],
    ) {
        self.row_tops.clear();
        self.row_tops.push(0.0);
        self.row_tops.extend(self.rows.iter().map(|&id| {
            let h = doc.track(id).map_or(layout.row_height_px, |e| {
                layout.height_for_kind(e.kind().into())
            });
            f64::from(h)
        }));
        for &(track, h) in overrides {
            if h.is_finite()
                && h >= 1.0
                && let Some(i) = self.row_of_track(track)
            {
                self.row_tops[i + 1] = f64::from(h);
            }
        }
        let mut uniform = self.row_tops.get(1).copied();
        let mut sum = 0.0_f64;
        self.min_height = f64::INFINITY;
        for h in &mut self.row_tops[1..] {
            self.min_height = self.min_height.min(*h);
            if uniform != Some(*h) {
                uniform = None;
            }
            // Preserve a strict prefix even after an exceptionally tall row.
            sum = (sum + *h).max(sum.next_up());
            *h = sum;
        }
        self.uniform_height = uniform;
    }

    // A fractional scroll can expose one extra row at the far edge. Size the
    // output for the densest window even if the first row fills the pane.
    pub(super) fn window_capacity(&self, pane_height: f64) -> usize {
        let count = libm::ceil(pane_height / self.min_height) as usize;
        count.saturating_add(1).min(self.rows.len())
    }

    /// Returns the resolved interval after rebuilding with a layout.
    pub fn row_content_bounds(&self, row_index: usize) -> Option<(f64, f64)> {
        let top = *self.row_tops.get(row_index)?;
        Some((top, *self.row_tops.get(row_index + 1)?))
    }
    pub fn visible_window_for_axis(&self, axis: RowAxis<'_>) -> Range<usize> {
        self.bind(axis).visible_range(self.rows.len())
    }
    pub fn row_axis(
        &self,
        pane_top_px: f32,
        pane_bottom_px: f32,
        scroll_y_px: f32,
        fallback_row_height_px: f32,
    ) -> Result<RowAxis<'_>> {
        Ok(self.bind(RowAxis::new(
            pane_top_px,
            pane_bottom_px,
            scroll_y_px,
            fallback_row_height_px,
        )?))
    }
    pub(crate) fn for_pane(&self, viewport: &Viewport2D, pane: (f32, f32)) -> RowAxis<'_> {
        self.bind(RowAxis::for_pane(viewport, pane))
    }
    pub(crate) fn bind(&self, axis: RowAxis<'_>) -> RowAxis<'_> {
        RowAxis {
            pane_top: axis.pane_top,
            pane_bottom: axis.pane_bottom,
            scroll_y: axis.scroll_y,
            row_height: self.uniform_height.unwrap_or(axis.row_height),
            tops: (self.uniform_height.is_none() && self.row_tops.len() > 1)
                .then_some(&self.row_tops),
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
            || row_height_px < 1.0
        {
            return 0..0;
        }
        self.bind(RowAxis {
            tops: None,
            pane_top: 0.0,
            pane_bottom: f64::from(pane_height_px),
            scroll_y: f64::from(scroll_y_px),
            row_height: f64::from(row_height_px),
        })
        .visible_range(self.rows.len())
    }

    /// Hit test in pane-local coordinates, with a shared edge owned by the lower row.
    pub fn row_at_y(&self, y_px: f32, scroll_y_px: f32, row_height_px: f32) -> Option<usize> {
        if !y_px.is_finite()
            || y_px < 0.0
            || !scroll_y_px.is_finite()
            || scroll_y_px < 0.0
            || !row_height_px.is_finite()
            || row_height_px < 1.0
        {
            return None;
        }
        self.bind(RowAxis {
            tops: None,
            pane_top: 0.0,
            pane_bottom: f64::INFINITY,
            scroll_y: f64::from(scroll_y_px),
            row_height: f64::from(row_height_px),
        })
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
pub struct RowAxis<'a> {
    tops: Option<&'a [f64]>,
    pane_top: f64,
    pane_bottom: f64,
    scroll_y: f64,
    row_height: f64,
}

impl RowAxis<'static> {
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
            || row_height_px < 1.0
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("RowAxis"));
        }
        let pane_top = f64::from(pane_top_px);
        let pane_bottom = f64::from(pane_bottom_px).max(pane_top);
        Ok(Self {
            tops: None,
            pane_top,
            pane_bottom,
            scroll_y: f64::from(scroll_y_px),
            row_height: f64::from(row_height_px),
        })
    }

    /// Constructs the uniform fallback axis below the ruler. Use the expanded
    /// index or pane query for per-track heights.
    pub fn from_viewport(viewport: &Viewport2D) -> Result<Self> {
        viewport.validate_for_projection()?;
        let top = viewport.effective_ruler_height_px();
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
            tops: None,
            pane_top,
            pane_bottom: f64::from(pane.1).max(pane_top),
            scroll_y: f64::from(viewport.scroll_y_px),
            row_height: f64::from(viewport.layout.row_height_px),
        }
    }
}
impl RowAxis<'_> {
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

    /// Uniform or fallback height. Use [`Self::row_height`] for a specific row.
    #[inline]
    pub const fn row_height_px(self) -> f64 {
        self.row_height
    }

    /// Scroll-independent top offset of `row_index` from the start of row 0.
    #[inline]
    pub fn content_y(self, row_index: usize) -> f64 {
        self.tops
            .map_or(row_index as f64 * self.row_height, |tops| {
                tops[row_index.min(tops.len() - 1)]
            })
    }

    pub fn row_height(self, row_index: usize) -> f64 {
        if self.tops.is_some() {
            self.content_y(row_index.saturating_add(1)) - self.content_y(row_index)
        } else {
            self.row_height
        }
    }

    /// Scroll-independent vertical interval `(top, bottom)` of `row_index`.
    #[inline]
    pub fn content_bounds(self, row_index: usize) -> (f64, f64) {
        let top = self.content_y(row_index);
        (top, self.content_y(row_index.saturating_add(1)))
    }

    /// Canvas-local vertical interval `(top, bottom)` before clipping to the pane.
    #[inline]
    pub fn screen_bounds(self, row_index: usize) -> (f64, f64) {
        self.screen_interval(self.content_bounds(row_index))
    }
    /// Round top and height independently, exactly as in `VisibleTrackRow`.
    pub(crate) fn center_px(top: f32, height: f32) -> f32 {
        super::snapshot::finite_pixel(f64::from(top) + f64::from(height) * 0.5)
    }
    pub(crate) fn screen_center((top, bottom): (f64, f64)) -> f64 {
        f64::from(Self::center_px(
            top as f32,
            super::snapshot::finite_pixel(bottom - top),
        ))
    }
    pub(crate) fn screen_interval(self, (top, bottom): (f64, f64)) -> (f64, f64) {
        (
            self.pane_top + top - self.scroll_y,
            self.pane_top + bottom - self.scroll_y,
        )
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
        if let Some(tops) = self.tops {
            let n = total_rows.min(tops.len() - 1);
            let row = tops[1..=n].partition_point(|&end| self.pane_top + end - self.scroll_y <= y);
            return (row < n && self.screen_bounds(row).0 <= y).then_some(row);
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
        if let Some(tops) = self.tops {
            let n = total_rows.min(tops.len() - 1);
            let start = tops[1..=n]
                .partition_point(|&end| self.pane_top + end - self.scroll_y <= self.pane_top);
            let end = tops[..n]
                .partition_point(|&top| self.pane_top + top - self.scroll_y < self.pane_bottom);
            return start..end.max(start);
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
        self.metrics_for_height(total_rows, self.content_y(total_rows))
    }
    pub(super) fn metrics_for_height(self, total_rows: usize, content: f64) -> RowMetrics {
        let content = content.min(f64::from(f32::MAX));
        let max_scroll = (content - self.pane_height_px())
            .max(0.0)
            .min(f64::from(f32::MAX));
        RowMetrics {
            total_rows,
            content_height_px: content as f32,
            max_scroll_y_px: max_scroll as f32,
        }
    }

    /// Keep the same fractional row under the anchor, before document scroll clamping.
    pub fn anchored_scroll_y(&self, new_axis: RowAxis<'_>, anchor_y_px: f32) -> f32 {
        new_axis.scroll_for_anchor(self.anchor(anchor_y_px), anchor_y_px)
    }
    pub(crate) fn anchor(self, y: f32) -> (usize, f64) {
        let content = self.scroll_y + (f64::from(y) - self.pane_top).max(0.0);
        let i = self.tops.map_or_else(
            || libm::floor(content / self.row_height) as usize,
            |tops| tops[1..].partition_point(|&end| end <= content),
        );
        let h = self.row_height(i);
        (
            i,
            if h > 0.0 {
                (content - self.content_y(i)) / h
            } else {
                0.0
            },
        )
    }
    pub(crate) fn scroll_for_anchor(self, (i, t): (usize, f64), y: f32) -> f32 {
        let offset = (f64::from(y) - self.pane_top).max(0.0);
        (self.content_y(i) + t * self.row_height(i) - offset).clamp(0.0, f64::from(f32::MAX)) as f32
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
        let target = target.clamp(0.0, max_scroll);
        let rounded = target as f32;
        match alignment {
            ScrollAlignment::Top if f64::from(rounded) < target => {
                rounded.next_up().min(metrics.max_scroll_y_px)
            }
            ScrollAlignment::Bottom if f64::from(rounded) > target => rounded.next_down().max(0.0),
            _ => rounded,
        }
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

impl From<&TrackKind> for VisibleTrackKind {
    fn from(kind: &TrackKind) -> Self {
        match kind {
            TrackKind::Group => Self::Group,
            TrackKind::Curve(_) => Self::Curve,
            TrackKind::Quat(_) => Self::Quat,
            TrackKind::Clip(_) => Self::Clip,
            TrackKind::Discrete(_) => Self::Discrete,
            TrackKind::Marker(_) => Self::Marker,
        }
    }
}

/// Streaming counterpart of the prefix table for callers without a workspace.
impl TrackRow<'_> {
    pub(crate) fn height(self, layout: &RowLayoutConfig, overrides: &[(TrackId, f32)]) -> f64 {
        f64::from(
            overrides
                .iter()
                .rev()
                .find_map(|&(id, h)| (id == self.id && h.is_finite() && h >= 1.0).then_some(h))
                .unwrap_or_else(|| layout.height_for_kind(self.entry.kind().into())),
        )
    }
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
                            ..TrackFilter::default()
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
