use alloc::string::String;

use crate::id::{ClipId, KeyId, MarkerId, TrackId};
use crate::interaction::SelectionSet;
use crate::model::{TimelineDoc, TrackEntry, TrackFlags, TrackKind, TrackTree};

use super::Viewport2D;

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
        let Some(filter) = self.filter else {
            return true;
        };
        let query = filter.name_query.as_bytes();
        if !query.is_empty()
            && !row
                .entry
                .properties()
                .name
                .as_bytes()
                .windows(query.len())
                .any(|part| part.eq_ignore_ascii_case(query))
        {
            return false;
        }
        let kind = row.entry.kind();
        (!filter.animated_only || has_items(kind))
            && (!filter.selected_only || self.has_selection(row.id, kind))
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
            _ => self.selected_keys.iter().any(|&(track, key)| {
                track == id
                    && match kind {
                        TrackKind::Curve(track) => track.dense_index(key).is_some(),
                        TrackKind::Quat(track) => track.dense_index(key).is_some(),
                        TrackKind::Discrete(track) => track.dense_index(key).is_some(),
                        _ => false,
                    }
            }),
        }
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

#[derive(Clone, Copy)]
pub(crate) struct TrackRow<'a> {
    pub id: TrackId,
    pub entry: &'a TrackEntry,
    pub depth: usize,
}

/// Uses remaining siblings as a cursor and the explicit parent links to ascend without a stack.
fn walk<'a>(
    tree: TrackTree<'a>,
    roots: &'a [TrackId],
    collapsed: &'a [TrackId],
) -> impl Iterator<Item = TrackRow<'a>> + Clone + 'a {
    let mut cursor = (roots, 0);
    core::iter::from_fn(move || {
        while let Some((&id, rest)) = cursor.0.split_first() {
            let (entry, depth) = (tree.get(id)?, cursor.1);
            let hidden = entry.properties().flags.contains(TrackFlags::HIDDEN);
            cursor = if !hidden && !entry.children().is_empty() && !collapsed.contains(&id) {
                (entry.children(), depth + 1)
            } else {
                let (mut parent, mut siblings, mut level) = (entry.parent(), rest, depth);
                while siblings.is_empty() && level > 0 {
                    let id = parent?;
                    parent = tree.get(id)?.parent();
                    level -= 1;
                    let peers = if level == 0 {
                        roots
                    } else {
                        tree.children_of(parent?)?
                    };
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
    let height = f64::from(viewport.layout.row_height_px);
    let top = f64::from(pane_top) + index as f64 * height - f64::from(viewport.scroll_y_px);
    (top, top + height)
}
