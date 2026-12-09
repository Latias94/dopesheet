//! View-local selection of stable, generational handles.

use alloc::vec::Vec;

use crate::id::{ClipId, KeyId, MarkerId, TrackId};
use crate::model::preview::CommitProposal;
use crate::model::{TimelineDoc, TrackKind};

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
    pub fn clear(&mut self) {
        self.tracks.clear();
        self.keys.clear();
        self.clips.clear();
        self.markers.clear();
    }

    pub fn prune_stale(&mut self, doc: &TimelineDoc) {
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
    }

    /// Applies an unscoped map. Use this for selections whose keys belong to the scope of the
    /// map, or use [`Self::apply_track_survivor_map`] / [`Self::apply_commit`] when multiple
    /// tracks are involved.
    pub fn apply_survivor_map(&mut self, survivors: &[(KeyId, KeyId)]) {
        self.remap(|_, key| survivor(survivors, key));
    }

    /// Applies a track-qualified survivor map `(track, source_key, survivor_key)` so collisions
    /// on one track never alias identical raw key IDs on another track.
    pub fn apply_track_survivor_map(&mut self, survivors: &[(TrackId, KeyId, KeyId)]) {
        self.remap(|track, key| {
            survivors
                .iter()
                .find_map(|&(t, old, new)| (t == track && old == key).then_some(new))
                .unwrap_or(key)
        });
    }

    /// Applies a host-accepted proposal in track scope. Key IDs are local to their tracks.
    pub fn apply_commit(&mut self, proposal: &CommitProposal) {
        self.remap(|track, key| {
            proposal
                .curves
                .iter()
                .find(|edit| edit.track == track)
                .map_or(key, |edit| survivor(&edit.survivor_map, key))
        });
    }

    fn remap(&mut self, map: impl Fn(TrackId, KeyId) -> KeyId) {
        for (track, key) in &mut self.keys {
            *key = map(*track, *key);
        }
        self.keys.sort_unstable();
        self.keys.dedup();
    }
}

fn survivor(survivors: &[(KeyId, KeyId)], key: KeyId) -> KeyId {
    survivors
        .iter()
        .find_map(|&(old, new)| (old == key).then_some(new))
        .unwrap_or(key)
}

use crate::view::SelectionRectPx;

use super::geometry::{Geometry, Point, editable, selection_rect, tick_bounds};
use super::input::Modifiers;

impl SelectionSet {
    pub(super) fn choose(&mut self, mut picked: Self, modifiers: Modifiers) {
        if !modifiers.shift && !modifiers.toggle() {
            let already_selected = picked.tracks.iter().all(|id| self.tracks.contains(id))
                && picked.keys.iter().all(|id| self.keys.contains(id))
                && picked.clips.iter().all(|id| self.clips.contains(id))
                && picked.markers.iter().all(|id| self.markers.contains(id));
            if !already_selected {
                core::mem::swap(self, &mut picked);
            }
            return;
        }
        let toggle = modifiers.toggle();
        merge(&mut self.tracks, &picked.tracks, toggle);
        merge(&mut self.keys, &picked.keys, toggle);
        merge(&mut self.clips, &picked.clips, toggle);
        merge(&mut self.markers, &picked.markers, toggle);
    }
}

fn merge<T: Copy + Eq>(selected: &mut Vec<T>, hits: &[T], toggle: bool) {
    for &hit in hits {
        if let Some(index) = selected.iter().position(|id| *id == hit) {
            if toggle {
                selected.remove(index);
            }
        } else {
            selected.push(hit);
        }
    }
}

#[derive(Debug)]
pub(super) struct Marquee {
    pub baseline: SelectionSet,
    pub origin: Point,
    pub row: Option<TrackId>,
    pub moved: bool,
    pub modifiers: Modifiers,
    hits: SelectionSet,
}

impl Marquee {
    pub fn new(
        geometry: Geometry<'_>,
        selection: &SelectionSet,
        origin: Point,
        row: Option<TrackId>,
        modifiers: Modifiers,
    ) -> Self {
        let (mut keys, mut clips) = (0, 0);
        for (track, entry) in geometry
            .rows()
            .filter(|&(track, _)| editable(geometry.doc, track))
        {
            keys += geometry.keys(track, entry).len();
            if let TrackKind::Clip(index) = entry.kind() {
                clips += index.clips().len();
            }
        }
        Self {
            baseline: selection.clone(),
            origin,
            row,
            moved: false,
            modifiers,
            hits: SelectionSet {
                keys: Vec::with_capacity(keys),
                clips: Vec::with_capacity(clips),
                ..SelectionSet::default()
            },
        }
    }

    pub fn reserve_selection(&self, selection: &mut SelectionSet) {
        selection.keys.reserve(self.hits.keys.capacity());
        selection.clips.reserve(self.hits.clips.capacity());
    }

    pub fn update(
        &mut self,
        geometry: Geometry<'_>,
        selection: &mut SelectionSet,
        pointer: Point,
    ) -> SelectionRectPx {
        let rect = selection_rect(self.origin, pointer);
        self.moved |= (pointer.0 - self.origin.0)
            .abs()
            .max((pointer.1 - self.origin.1).abs())
            >= 2.0;
        if !self.moved {
            return rect;
        }
        let geometry = Geometry {
            visibility: geometry.visibility.with_selection(&self.baseline),
            ..geometry
        };
        self.hits.clear();
        let panes = geometry.viewport.pane_y_ranges();
        let (min, max) = tick_bounds(
            geometry.viewport,
            f64::from(rect.min_x),
            f64::from(rect.max_x),
        );
        let y_inside = |y: f64| (f64::from(rect.min_y)..=f64::from(rect.max_y)).contains(&y);
        for (row, (track, entry)) in geometry.rows().enumerate() {
            if !editable(geometry.doc, track) {
                continue;
            }
            let row_y = panes.dopesheet.map(|pane| {
                let (top, bottom) = geometry.row(pane, row);
                (pane, top, bottom)
            });
            let row_key = row_y.is_some_and(|(pane, top, bottom)| {
                let center = f64::midpoint(top, bottom);
                (f64::from(pane.0)..f64::from(pane.1)).contains(&center) && y_inside(center)
            });
            let axis = panes.graph.map(|_| geometry.axis(track, None));
            for key in geometry.keys(track, entry).within(min, max) {
                let x = geometry.x(key.tick);
                let graph_key =
                    panes
                        .graph
                        .zip(axis)
                        .zip(key.value)
                        .is_some_and(|((pane, axis), value)| {
                            let y = geometry.y(value, axis, pane);
                            (f64::from(pane.0)..f64::from(pane.1)).contains(&y) && y_inside(y)
                        });
                if (row_key || graph_key)
                    && (f64::from(rect.min_x)..=f64::from(rect.max_x)).contains(&x)
                {
                    self.hits.keys.push((track, key.id));
                }
            }
            if let TrackKind::Clip(index) = entry.kind()
                && row_y.is_some_and(|(pane, top, bottom)| {
                    top.max(f64::from(pane.0)) <= f64::from(rect.max_y)
                        && bottom.min(f64::from(pane.1)) >= f64::from(rect.min_y)
                })
            {
                let first = index.max_end().partition_point(|&end| end < min);
                for &id in &index.clips()[first..] {
                    let Some(range) = geometry.doc.clip(id).and_then(|clip| clip.range().ok())
                    else {
                        continue;
                    };
                    if geometry.x(range.start()) > f64::from(rect.max_x) {
                        break;
                    }
                    if geometry.x(range.end()) >= f64::from(rect.min_x) {
                        self.hits.clips.push(id);
                    }
                }
            }
        }
        if self.modifiers.shift || self.modifiers.toggle() {
            selection.clone_from(&self.baseline);
            merge(
                &mut selection.keys,
                &self.hits.keys,
                self.modifiers.toggle(),
            );
            merge(
                &mut selection.clips,
                &self.hits.clips,
                self.modifiers.toggle(),
            );
        } else {
            selection.clear();
            selection.keys.extend_from_slice(&self.hits.keys);
            selection.clips.extend_from_slice(&self.hits.clips);
        }
        rect
    }
}
