//! View-local selection of stable, generational handles.

use alloc::vec::Vec;

use crate::id::{ClipId, KeyId, MarkerId, TrackId};
use crate::model::preview::CommitProposal;
use crate::model::{TimelineDoc, TrackKind};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectionIntent {
    #[default]
    Replace,
    Extend,
    Toggle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionScope {
    /// All live selected keys, including hidden and locked tracks. For inspection only.
    AllSelected,
    /// Matching, unfolded, editable tracks.
    VisibleEditable,
    /// Also expose matching descendants of this group through collapsed rows.
    GroupSummary(TrackId),
}

/// Items retain insertion order within each kind. The last item is the primary selection.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct SelectionSet {
    pub tracks: Vec<TrackId>,
    pub keys: Vec<(TrackId, KeyId)>,
    pub clips: Vec<ClipId>,
    pub markers: Vec<MarkerId>,
}

impl Clone for SelectionSet {
    fn clone(&self) -> Self {
        Self {
            tracks: self.tracks.clone(),
            keys: self.keys.clone(),
            clips: self.clips.clone(),
            markers: self.markers.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.tracks.clone_from(&source.tracks);
        self.keys.clone_from(&source.keys);
        self.clips.clone_from(&source.clips);
        self.markers.clone_from(&source.markers);
    }
}

impl SelectionSet {
    pub fn len(&self) -> usize {
        self.tracks.len() + self.keys.len() + self.clips.len() + self.markers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn primary_track(&self) -> Option<TrackId> {
        self.tracks.last().copied()
    }

    pub fn select_track(&mut self, track: TrackId, intent: SelectionIntent) -> bool {
        let item = track;
        if intent == SelectionIntent::Replace {
            if self.len() == 1 && self.primary_track() == Some(item) {
                return false;
            }
            self.clear();
        }
        merge(&mut self.tracks, &[item], intent == SelectionIntent::Toggle)
    }

    pub fn primary_clip(&self) -> Option<ClipId> {
        self.clips.last().copied()
    }

    pub fn select_clip(&mut self, clip: ClipId, intent: SelectionIntent) -> bool {
        let item = clip;
        if intent == SelectionIntent::Replace {
            if self.len() == 1 && self.primary_clip() == Some(item) {
                return false;
            }
            self.clear();
        }
        merge(&mut self.clips, &[item], intent == SelectionIntent::Toggle)
    }

    pub fn primary_marker(&self) -> Option<MarkerId> {
        self.markers.last().copied()
    }

    pub fn select_marker(&mut self, marker: MarkerId, intent: SelectionIntent) -> bool {
        let item = marker;
        if intent == SelectionIntent::Replace {
            if self.len() == 1 && self.primary_marker() == Some(item) {
                return false;
            }
            self.clear();
        }
        merge(
            &mut self.markers,
            &[item],
            intent == SelectionIntent::Toggle,
        )
    }

    pub fn primary_key(&self) -> Option<(TrackId, KeyId)> {
        self.keys.last().copied()
    }

    pub fn select_key(&mut self, track: TrackId, key: KeyId, intent: SelectionIntent) -> bool {
        let item = (track, key);
        if intent == SelectionIntent::Replace {
            if self.len() == 1 && self.primary_key() == Some(item) {
                return false;
            }
            self.clear();
        }
        merge(&mut self.keys, &[item], intent == SelectionIntent::Toggle)
    }

    pub fn clear(&mut self) -> bool {
        let changed = !self.is_empty();
        self.tracks.clear();
        self.keys.clear();
        self.clips.clear();
        self.markers.clear();
        changed
    }

    pub fn prune_stale(&mut self, doc: &TimelineDoc) -> bool {
        let before = self.len();
        self.tracks.retain(|&id| doc.track(id).is_some());
        self.keys.retain(|&(track, key)| {
            doc.track(track).is_some_and(|entry| match entry.kind() {
                TrackKind::Curve(curve) => curve.dense_index(key).is_some(),
                TrackKind::Quat(quat) => quat.dense_index(key).is_some(),
                TrackKind::Discrete(discrete) => discrete.dense_index(key).is_some(),
                _ => false,
            })
        });
        self.clips.retain(|&id| doc.clip(id).is_some());
        self.markers.retain(|&id| doc.marker(id).is_some());
        before != self.len()
    }

    /// Applies an unscoped map. Use this for selections whose keys belong to the scope of the
    /// map, or use [`Self::apply_track_survivor_map`] / [`Self::apply_commit`] when multiple
    /// tracks are involved.
    pub fn apply_survivor_map(&mut self, survivors: &[(KeyId, KeyId)]) -> bool {
        self.remap(|_, key| survivor(survivors, key))
    }

    /// Applies a track-qualified survivor map `(track, source_key, survivor_key)` so collisions
    /// on one track never alias identical raw key IDs on another track.
    pub fn apply_track_survivor_map(&mut self, survivors: &[(TrackId, KeyId, KeyId)]) -> bool {
        self.remap(|track, key| {
            survivors
                .iter()
                .find_map(|&(t, old, new)| (t == track && old == key).then_some(new))
                .unwrap_or(key)
        })
    }

    /// Applies a host-accepted proposal in track scope. Key IDs are local to their tracks.
    pub fn apply_commit(&mut self, proposal: &CommitProposal) -> bool {
        let changed = proposal
            .additional
            .as_ref()
            .is_some_and(|extra| self.apply_remap(&extra.selection, true));
        changed
            | self.remap(|track, key| {
                proposal
                    .curves
                    .iter()
                    .find(|edit| edit.track == track)
                    .map_or(key, |edit| survivor(&edit.survivor_map, key))
            })
    }

    /// Peer views consume only document-wide replacements.
    pub fn apply_remap(
        &mut self,
        remap: &crate::transaction::SelectionRemap,
        initiating: bool,
    ) -> bool {
        if initiating && !remap.replace_initiating_keys.is_empty() {
            let mut next = remap.replace_initiating_keys.clone();
            let mut seen = alloc::collections::BTreeSet::new();
            next.retain(|pair| seen.insert(*pair));
            let changed = self.keys != next
                || !self.tracks.is_empty()
                || !self.clips.is_empty()
                || !self.markers.is_empty();
            if changed {
                self.tracks.clear();
                self.clips.clear();
                self.markers.clear();
                self.keys = next;
            }
            return changed;
        }
        let changed = self.apply_track_survivor_map(&remap.replaced_keys);
        (initiating && self.apply_track_survivor_map(&remap.initiating_view)) || changed
    }

    fn remap(&mut self, map: impl Fn(TrackId, KeyId) -> KeyId) -> bool {
        let mut changed = false;
        for (track, key) in &mut self.keys {
            let next = map(*track, *key);
            changed |= next != *key;
            *key = next;
        }
        if changed {
            // Keep the most recently selected occurrence, even on a many-to-one merge.
            let mut seen = alloc::collections::BTreeSet::new();
            self.keys.reverse();
            self.keys.retain(|pair| seen.insert(*pair));
            self.keys.reverse();
        }
        changed
    }
}

fn survivor(survivors: &[(KeyId, KeyId)], key: KeyId) -> KeyId {
    survivors
        .iter()
        .find_map(|&(old, new)| (old == key).then_some(new))
        .unwrap_or(key)
}

use crate::view::SelectionRectPx;

use super::MarqueeTargetMask as Targets;
use super::geometry::{Geometry, Point, editable, selection_rect, tick_bounds};
use crate::model::preview::EPHEMERAL_KEY;

impl SelectionSet {
    pub(super) fn choose(&mut self, mut picked: Self, intent: SelectionIntent) -> bool {
        if intent == SelectionIntent::Replace {
            let already_selected = picked.tracks.iter().all(|id| self.tracks.contains(id))
                && picked.keys.iter().all(|id| self.keys.contains(id))
                && picked.clips.iter().all(|id| self.clips.contains(id))
                && picked.markers.iter().all(|id| self.markers.contains(id));
            if !already_selected {
                core::mem::swap(self, &mut picked);
            }
            return !already_selected;
        }
        let toggle = intent == SelectionIntent::Toggle;
        merge(&mut self.tracks, &picked.tracks, toggle)
            | merge(&mut self.keys, &picked.keys, toggle)
            | merge(&mut self.clips, &picked.clips, toggle)
            | merge(&mut self.markers, &picked.markers, toggle)
    }
}

fn merge<T: Copy + Eq>(selected: &mut Vec<T>, hits: &[T], toggle: bool) -> bool {
    let mut changed = false;
    for &hit in hits {
        if let Some(index) = selected.iter().position(|id| *id == hit) {
            if toggle {
                selected.remove(index);
                changed = true;
            }
        } else {
            selected.push(hit);
            changed = true;
        }
    }
    changed
}

/// Open-addressed baseline indices. Each visible item is collected once, so hits
/// can be appended in traversal order and toggled baseline items compacted once.
#[derive(Debug)]
struct MarqueeMerge {
    slots: Vec<usize>,
    removed: Vec<bool>,
}
impl MarqueeMerge {
    fn new(selection: &SelectionSet) -> Self {
        let n = selection
            .keys
            .len()
            .max(selection.clips.len())
            .max(selection.markers.len());
        Self {
            slots: alloc::vec![usize::MAX;(n*2).next_power_of_two()],
            removed: alloc::vec![false;n],
        }
    }
    fn apply<T: Copy + Eq + MarqueeId>(&mut self, selected: &mut Vec<T>, hits: &[T], toggle: bool) {
        if hits.is_empty() {
            return;
        }
        let n = selected.len();
        let mask = self.slots.len() - 1;
        self.slots.fill(usize::MAX);
        self.removed[..n].fill(false);
        for (i, &id) in selected.iter().enumerate() {
            let mut slot = id.bucket() & mask;
            while self.slots[slot] != usize::MAX {
                slot = (slot + 1) & mask;
            }
            self.slots[slot] = i;
        }
        for &hit in hits {
            let mut slot = hit.bucket() & mask;
            loop {
                let i = self.slots[slot];
                if i == usize::MAX {
                    selected.push(hit);
                    break;
                }
                if selected[i] == hit {
                    self.removed[i] = toggle;
                    break;
                }
                slot = (slot + 1) & mask;
            }
        }
        if toggle {
            let mut i = 0;
            selected.retain(|_| {
                let keep = i >= n || !self.removed[i];
                i += 1;
                keep
            });
        }
    }
}
trait MarqueeId {
    fn bucket(self) -> usize;
}
impl MarqueeId for ClipId {
    fn bucket(self) -> usize {
        self.index() as usize
    }
}
impl MarqueeId for MarkerId {
    fn bucket(self) -> usize {
        self.index() as usize
    }
}
impl MarqueeId for (TrackId, KeyId) {
    fn bucket(self) -> usize {
        let mut x = (u64::from(self.0.index()) << 32) | u64::from(self.1.index());
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (x ^ (x >> 31)) as usize
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MarqueePane {
    DopeSheet { started_in_sticky: bool },
    Graph,
    None,
}

#[derive(Debug)]
pub(super) struct Marquee {
    pub baseline: SelectionSet,
    pub origin: Point,
    origin_tick: crate::time::TickReal,
    origin_scroll_y_px: f32,
    origin_pane: MarqueePane,
    pub row: Option<TrackId>,
    pub moved: bool,
    pub intent: SelectionIntent,
    candidate: SelectionSet,
    merge: MarqueeMerge,
    include_locked: bool,
    hits: SelectionSet,
    targets: super::MarqueeTargetMask,
}

impl Marquee {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        geometry: Geometry<'_>,
        selection: &SelectionSet,
        origin: Point,
        origin_tick: crate::time::TickReal,
        origin_scroll_y_px: f32,
        row: Option<TrackId>,
        intent: SelectionIntent,
        include_locked: bool,
        targets: super::MarqueeTargetMask,
    ) -> Self {
        let (mut keys, mut clips, mut markers) = (0, 0, 0);
        for (track, entry) in geometry
            .rows()
            .filter(|&(track, _)| include_locked || editable(geometry.doc, track))
        {
            keys += geometry.keys(track, entry).len();
            if let TrackKind::Clip(index) = entry.kind() {
                clips += index.clips().len();
            } else if let TrackKind::Marker(index) = entry.kind() {
                markers += index.markers().len();
            }
        }
        let panes = geometry.viewport.pane_y_ranges();
        let origin_pane = if let Some(pane) = panes
            .dopesheet
            .filter(|&pane| super::geometry::in_pane(origin.1, pane))
        {
            let sticky_bottom = geometry.sticky_band_bottom(pane);
            MarqueePane::DopeSheet {
                started_in_sticky: f64::from(origin.1) < sticky_bottom,
            }
        } else if panes
            .graph
            .is_some_and(|pane| super::geometry::in_pane(origin.1, pane))
        {
            MarqueePane::Graph
        } else {
            MarqueePane::None
        };
        Self {
            targets,
            baseline: selection.clone(),
            origin,
            origin_tick,
            origin_scroll_y_px,
            origin_pane,
            row,
            moved: false,
            intent,
            include_locked,
            merge: MarqueeMerge::new(selection),
            candidate: {
                let mut candidate = selection.clone();
                candidate.keys.reserve(keys);
                candidate.clips.reserve(clips);
                candidate.markers.reserve(markers);
                candidate
            },
            hits: SelectionSet {
                keys: Vec::with_capacity(keys),
                clips: Vec::with_capacity(clips),
                markers: Vec::with_capacity(markers),
                ..SelectionSet::default()
            },
        }
    }

    pub fn reserve_selection(&self, selection: &mut SelectionSet) {
        selection.keys.reserve(self.hits.keys.capacity());
        selection.clips.reserve(self.hits.clips.capacity());
        selection.markers.reserve(self.hits.markers.capacity());
    }

    pub fn update(
        &mut self,
        geometry: Geometry<'_>,
        selection: &mut SelectionSet,
        pointer: Point,
        threshold_px: f32,
    ) -> (SelectionRectPx, bool) {
        let origin_y = match self.origin_pane {
            MarqueePane::DopeSheet {
                started_in_sticky: false,
            } => self.origin.1 - (geometry.viewport.scroll_y_px - self.origin_scroll_y_px),
            MarqueePane::DopeSheet {
                started_in_sticky: true,
            }
            | MarqueePane::Graph
            | MarqueePane::None => self.origin.1,
        };
        let live_origin = (
            geometry.viewport.tick_to_x_f64(self.origin_tick) as f32,
            origin_y,
        );
        let rect = selection_rect(live_origin, pointer);
        let threshold = threshold_px.max(0.0);
        self.moved |=
            libm::hypotf(pointer.0 - live_origin.0, pointer.1 - live_origin.1) >= threshold;
        if !self.moved {
            return (rect, false);
        }

        self.hits.clear();
        self.collect_hits(geometry, live_origin, pointer, rect);
        let candidate = &mut self.candidate;
        if self.intent == SelectionIntent::Replace {
            candidate.clone_from(&self.hits);
        } else {
            candidate.clone_from(&self.baseline);
            let toggle = self.intent == SelectionIntent::Toggle;
            self.merge
                .apply(&mut candidate.keys, &self.hits.keys, toggle);
            self.merge
                .apply(&mut candidate.clips, &self.hits.clips, toggle);
            self.merge
                .apply(&mut candidate.markers, &self.hits.markers, toggle);
        }
        let changed = selection != candidate;
        if changed {
            selection.clone_from(candidate);
        }
        (rect, changed)
    }

    fn collect_hits(
        &mut self,
        geometry: Geometry<'_>,
        live_origin: Point,
        pointer: Point,
        rect: SelectionRectPx,
    ) {
        let width_px = geometry.viewport.canvas_px.0;
        let panned = live_origin.0 < 0.0 || live_origin.0 > width_px;
        let (eff_min_x, eff_max_x) = if panned {
            let clamped_ptr = pointer.0.clamp(0.0, width_px);
            (
                live_origin.0.min(clamped_ptr),
                live_origin.0.max(clamped_ptr),
            )
        } else {
            (rect.min_x.max(0.0), rect.max_x.min(width_px))
        };
        if eff_min_x > eff_max_x {
            return;
        }
        let Ok(time_axis) = geometry.viewport.time_axis() else {
            return;
        };
        let (min, max, exact_real) = if panned {
            let ptr_tick = geometry
                .viewport
                .x_to_tick_real(f64::from(pointer.0.clamp(0.0, width_px)))
                .unwrap_or(self.origin_tick);
            let lo_real = self.origin_tick.min(ptr_tick);
            let hi_real = self.origin_tick.max(ptr_tick);
            let lo = lo_real.floor_tick();
            let hi = hi_real.ceil_tick().unwrap_or(crate::time::Tick::MAX);
            (lo, hi, Some((lo_real, hi_real)))
        } else {
            let (lo, hi) = tick_bounds(
                geometry.viewport,
                f64::from(eff_min_x),
                f64::from(eff_max_x),
            );
            (lo, hi, None)
        };
        let intersects = |range: crate::time::TickRange| {
            if let Some((lo_real, hi_real)) = exact_real {
                let start = crate::time::TickReal::from_tick(range.start());
                if range.is_empty() {
                    (lo_real..=hi_real).contains(&start)
                } else {
                    let end = crate::time::TickReal::from_tick(range.end());
                    start < hi_real && end > lo_real
                }
            } else {
                time_axis
                    .range_x(range)
                    .is_some_and(|(x0, x1)| x0 <= eff_max_x && x1 >= eff_min_x)
            }
        };
        let geometry = geometry.with_resolved_axis();
        let panes = geometry.viewport.pane_y_ranges();
        let in_x_tick = |tick: crate::time::Tick| -> bool {
            if let Some((lo_real, hi_real)) = exact_real {
                (lo_real..=hi_real).contains(&crate::time::TickReal::from_tick(tick))
            } else {
                let x = time_axis.tick_to_x(tick.into());
                time_axis.contains(tick.into())
                    && (f64::from(eff_min_x)..=f64::from(eff_max_x)).contains(&x)
            }
        };
        match self.origin_pane {
            MarqueePane::None => {}
            MarqueePane::DopeSheet { started_in_sticky } => {
                let Some(sheet_pane) = panes.dopesheet else {
                    return;
                };
                let pane_top = f64::from(sheet_pane.0);
                let pane_bottom = f64::from(sheet_pane.1).max(pane_top);
                let scroll_top = geometry.sticky_band_bottom(sheet_pane);
                let clamped_ptr_y = f64::from(pointer.1).clamp(pane_top, pane_bottom);
                let live_y = f64::from(live_origin.1);
                let (pinned_eff, scroll_eff, scroll_vis_top, scroll_vis_bottom) =
                    if started_in_sticky {
                        let screen_min_y = f64::from(rect.min_y).max(pane_top);
                        let screen_max_y = f64::from(rect.max_y).min(pane_bottom);
                        let p_eff = (scroll_top > pane_top && screen_min_y <= scroll_top)
                            .then(|| (screen_min_y, screen_max_y.min(scroll_top)))
                            .filter(|&(lo, hi)| lo <= hi);
                        let s_eff = (screen_max_y > scroll_top && scroll_top < pane_bottom)
                            .then(|| (screen_min_y.max(scroll_top), screen_max_y))
                            .filter(|&(lo, hi)| lo <= hi);
                        (p_eff, s_eff, scroll_top, pane_bottom)
                    } else {
                        // A scrollable-origin marquee only enters the sticky band if the live
                        // pointer itself drags into [pane_top, scroll_top), NEVER because
                        // scroll_y shifted live_origin.1 above scroll_top.
                        let p_eff = (scroll_top > pane_top && clamped_ptr_y < scroll_top)
                            .then_some((clamped_ptr_y, scroll_top));
                        let scrolled_y = live_y < scroll_top || live_y > pane_bottom;
                        let s_eff = if scrolled_y {
                            let ptr_in_scroll = clamped_ptr_y.max(scroll_top);
                            Some((live_y.min(ptr_in_scroll), live_y.max(ptr_in_scroll)))
                        } else {
                            let lo = f64::from(rect.min_y).max(scroll_top);
                            let hi = f64::from(rect.max_y).min(pane_bottom);
                            (lo <= hi).then_some((lo, hi))
                        };
                        let vis_top = if live_y < scroll_top {
                            live_y
                        } else {
                            scroll_top
                        };
                        let vis_bottom = if live_y > pane_bottom {
                            live_y
                        } else {
                            pane_bottom
                        };
                        (p_eff, s_eff, vis_top, vis_bottom)
                    };
                if pinned_eff.is_none() && scroll_eff.is_none() {
                    return;
                }
                for (track, entry, b) in geometry.sheet_rows(sheet_pane) {
                    if !self.include_locked && !editable(geometry.doc, track) {
                        continue;
                    }
                    let (eff_min_y, eff_max_y, row_clip_top, row_clip_bottom) = if b.pinned {
                        let Some((lo, hi)) = pinned_eff else {
                            continue;
                        };
                        (lo, hi, b.clip_top, b.clip_bottom)
                    } else {
                        let Some((lo, hi)) = scroll_eff else {
                            continue;
                        };
                        (
                            lo,
                            hi,
                            b.top.max(scroll_vis_top),
                            b.bottom.min(scroll_vis_bottom),
                        )
                    };
                    if row_clip_top >= row_clip_bottom {
                        continue;
                    }
                    let center = crate::view::RowAxis::screen_center((b.top, b.bottom));
                    let row_key = (row_clip_top..=row_clip_bottom).contains(&center)
                        && (eff_min_y..=eff_max_y).contains(&center);
                    if self.targets.contains(Targets::KEYS) && row_key {
                        for key in geometry.keys(track, entry).within(min, max) {
                            if key.id != EPHEMERAL_KEY && in_x_tick(key.tick) {
                                self.hits.keys.push((track, key.id));
                            }
                        }
                    }
                    if self.targets.contains(Targets::MARKERS)
                        && row_key
                        && matches!(entry.kind(), TrackKind::Marker(_))
                        && let Ok(index) = geometry.doc.resolve_marker_track(track, geometry.view)
                    {
                        let first = index.max_end().partition_point(|&end| end < min);
                        for &id in &index.markers()[first..] {
                            let Some(marker) = geometry.doc.resolve_marker(id, geometry.view)
                            else {
                                continue;
                            };
                            if marker.range.start() > max {
                                break;
                            }
                            if intersects(marker.range) {
                                self.hits.markers.push(id);
                            }
                        }
                    }
                    if self.targets.contains(Targets::CLIPS)
                        && matches!(entry.kind(), TrackKind::Clip(_))
                        && row_clip_top <= eff_max_y
                        && row_clip_bottom > eff_min_y
                        && let Ok(index) = geometry.doc.resolve_clip_track(track, geometry.view)
                    {
                        let first = index.max_end().partition_point(|&end| end < min);
                        for &id in &index.clips()[first..] {
                            let Some(range) = geometry
                                .doc
                                .resolve_clip(id, geometry.view)
                                .and_then(|clip| clip.range().ok())
                            else {
                                continue;
                            };
                            if range.start() > max {
                                break;
                            }
                            if intersects(range) && geometry.doc.clip(id).is_some() {
                                self.hits.clips.push(id);
                            }
                        }
                    }
                }
            }
            MarqueePane::Graph => {
                if !self.targets.contains(Targets::KEYS) {
                    return;
                }
                let Some(graph_pane) = panes.graph else {
                    return;
                };
                let eff_min_y = f64::from(rect.min_y.max(graph_pane.0));
                let eff_max_y = f64::from(rect.max_y.min(graph_pane.1));
                if eff_min_y > eff_max_y {
                    return;
                }
                let y_inside = |y: f64| {
                    (f64::from(graph_pane.0)..=f64::from(graph_pane.1)).contains(&y)
                        && (eff_min_y..=eff_max_y).contains(&y)
                };
                let quat_mode = geometry.viewport.quat_graph_mode;
                let normalized = geometry.normalized();
                let mut cursor = crate::eval::EvalCursor::new();
                for (track, entry) in geometry.rows() {
                    if !self.include_locked && !editable(geometry.doc, track) {
                        continue;
                    }
                    let dim_unpinned_graph = geometry.visibility.raw.curve_isolation
                        == crate::view::CurveIsolationMode::DimUnpinned
                        && !geometry.visibility.raw.pinned_curves.is_empty()
                        && !geometry.visibility.raw.pinned_curves.contains(&track);
                    if dim_unpinned_graph {
                        continue;
                    }
                    match entry.kind() {
                        TrackKind::Curve(_) => {
                            let axis = geometry.axis(track, None);
                            for key in geometry.graph_keys(track, entry).within(min, max) {
                                let Some(value) = key.value else { continue };
                                let y = geometry.y(value, axis, graph_pane);
                                if key.id != EPHEMERAL_KEY && y_inside(y) && in_x_tick(key.tick) {
                                    self.hits.keys.push((track, key.id));
                                }
                            }
                        }
                        TrackKind::Quat(_) => {
                            let Ok(qt) = geometry.doc.resolve_quat_track(track, geometry.view)
                            else {
                                continue;
                            };
                            let times = qt.times();
                            let ids = qt.dense_to_key();
                            let start = times.partition_point(|&t| t < min);
                            let end = times.partition_point(|&t| t <= max);
                            if start >= end {
                                continue;
                            }
                            let series_count = match quat_mode {
                                crate::view::QuatGraphMode::ComponentsXyzw => 4,
                                crate::view::QuatGraphMode::AngularVelocityDeg
                                | crate::view::QuatGraphMode::AngularVelocityRad => 1,
                            };
                            let mut axes = [super::geometry::ValueAxis::Raw; 4];
                            if normalized {
                                for (s, slot) in axes.iter_mut().enumerate().take(series_count) {
                                    if let Ok([lo, hi]) =
                                        super::geometry::quat_graph_normalization_bounds(
                                            geometry.doc,
                                            track,
                                            geometry.view,
                                            quat_mode,
                                            time_axis.min,
                                            time_axis.max,
                                            s,
                                        )
                                    {
                                        *slot = super::geometry::ValueAxis::Normalized {
                                            min: lo,
                                            max: hi,
                                        };
                                    }
                                }
                            }
                            for i in start..end {
                                let tick = times[i];
                                let key_id = ids[i];
                                if key_id == EPHEMERAL_KEY || !in_x_tick(tick) {
                                    continue;
                                }
                                let Ok((vals, count)) = super::geometry::quat_graph_key_values(
                                    geometry.doc,
                                    qt,
                                    track,
                                    geometry.view,
                                    quat_mode,
                                    i,
                                    &mut cursor,
                                ) else {
                                    continue;
                                };
                                if (0..count)
                                    .any(|s| y_inside(geometry.y(vals[s], axes[s], graph_pane)))
                                {
                                    self.hits.keys.push((track, key_id));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

#[test]
fn marquee_merge_preserves_primary_order_and_reuses_storage() {
    let key = |i: u32| (TrackId::from_raw(i % 4, 1), KeyId::from_raw(i / 4, 1));
    let baseline = SelectionSet {
        keys: (0..4096).map(key).collect(),
        ..Default::default()
    };
    let hits: Vec<_> = (2048..6144).rev().map(key).collect();
    let mut scratch = MarqueeMerge::new(&baseline);
    let mut selected = Vec::with_capacity(8192);
    for toggle in [false, true] {
        selected.clone_from(&baseline.keys);
        let alloc = allocation_counter::measure(|| scratch.apply(&mut selected, &hits, toggle));
        assert_eq!(alloc.bytes_total, 0);
        let retained = if toggle { 2048 } else { 4096 };
        assert!(
            selected
                .iter()
                .copied()
                .eq((0..retained).chain((4096..6144).rev()).map(key))
        );
    }
}
