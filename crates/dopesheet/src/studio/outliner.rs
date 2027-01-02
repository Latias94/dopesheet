//! Headless Outliner controller: Shift range selection, atomic release-commit M/S/L Drag-Paint,
//! and 3-zone reparent drop-target planning reusing `plan_move_track`.

use alloc::vec::Vec;

use crate::error::Result;
use crate::id::TrackId;
use crate::interaction::{Modifiers, SelectionSet, plan_move_track};
use crate::model::{TimelineDoc, TrackFlags, TrackKind};
use crate::transaction::{EditDelta, EditOp, EditOutcome};
use crate::view::{VisibleTrackKind, VisibleTrackRow};

/// Which Outliner header toggle button is being drag-painted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutlinerFlag {
    Muted,
    Solo,
    Locked,
}

impl OutlinerFlag {
    #[inline]
    pub const fn to_track_flags(self) -> TrackFlags {
        match self {
            Self::Muted => TrackFlags::MUTE,
            Self::Solo => TrackFlags::SOLO,
            Self::Locked => TrackFlags::LOCKED,
        }
    }
}

/// 3-zone vertical drop target inside an Outliner row during track reparenting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DropZone {
    Above,
    InsideGroup,
    Below,
}

#[derive(Clone, Debug)]
struct FlagPaintSession {
    flag: OutlinerFlag,
    target_value: bool,
    touched: Vec<TrackId>,
}

/// Stateful, UI-independent controller for Outliner track selection, M/S/L Drag-Paint,
/// and 3-zone drag-and-drop reparenting.
#[derive(Clone, Debug, Default)]
pub struct OutlinerController {
    range_anchor: Option<TrackId>,
    paint: Option<FlagPaintSession>,
    dragging_track: Option<TrackId>,
}

impl OutlinerController {
    pub const fn new() -> Self {
        Self {
            range_anchor: None,
            paint: None,
            dragging_track: None,
        }
    }

    pub const fn range_anchor(&self) -> Option<TrackId> {
        self.range_anchor
    }

    pub const fn dragging_track(&self) -> Option<TrackId> {
        self.dragging_track
    }

    pub const fn is_painting_flags(&self) -> bool {
        self.paint.is_some()
    }

    /// Computes the next track selection for a row click, supporting `Shift` range selection
    /// from the persisted anchor and `Ctrl/Cmd` toggle.
    pub fn click_track(
        &mut self,
        visible_rows: &[VisibleTrackRow],
        current: &SelectionSet,
        track: TrackId,
        modifiers: Modifiers,
    ) -> SelectionSet {
        let mut next = SelectionSet::default();
        if modifiers.shift
            && let Some(anchor) = self.range_anchor
            && let (Some(a), Some(b)) = (
                visible_rows.iter().position(|r| r.track_id == anchor),
                visible_rows.iter().position(|r| r.track_id == track),
            )
        {
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            next.tracks
                .extend(visible_rows[lo..=hi].iter().map(|r| r.track_id));
            return next;
        }
        self.range_anchor = Some(track);
        if modifiers.ctrl || modifiers.command {
            next.tracks.clone_from(&current.tracks);
            if let Some(pos) = next.tracks.iter().position(|&id| id == track) {
                next.tracks.remove(pos);
            } else {
                next.tracks.push(track);
            }
        } else {
            next.tracks.push(track);
        }
        next
    }

    /// Begins an M/S/L Drag-Paint session on `track` targeting `target_value`.
    pub fn begin_flag_paint(&mut self, track: TrackId, flag: OutlinerFlag, target_value: bool) {
        let mut touched = Vec::with_capacity(8);
        touched.push(track);
        self.paint = Some(FlagPaintSession {
            flag,
            target_value,
            touched,
        });
    }

    /// Records a hovered row during an active M/S/L Drag-Paint session.
    /// Returns `true` if `track` was newly added to the painted batch.
    pub fn paint_visit_track(&mut self, track: TrackId) -> bool {
        let Some(session) = &mut self.paint else {
            return false;
        };
        if session.touched.contains(&track) {
            return false;
        }
        session.touched.push(track);
        true
    }

    /// Returns the live preview value for `(track, flag)` while a Drag-Paint gesture is active.
    pub fn painted_flag_override(&self, track: TrackId, flag: OutlinerFlag) -> Option<bool> {
        let session = self.paint.as_ref()?;
        (session.flag == flag && session.touched.contains(&track)).then_some(session.target_value)
    }

    /// Cancels an active M/S/L Drag-Paint gesture without mutating the document.
    pub fn cancel_flag_paint(&mut self) -> bool {
        self.paint.take().is_some()
    }

    /// Commits all rows touched during the Drag-Paint gesture as one single atomic `EditDelta`.
    pub fn finish_flag_paint(&mut self, doc: &TimelineDoc) -> Result<EditOutcome> {
        let Some(session) = self.paint.take() else {
            return Ok(EditOutcome::NoChange);
        };
        let bit = session.flag.to_track_flags();
        let mut ops = Vec::new();
        let mut dirty = Vec::new();
        for track in session.touched {
            let Some(entry) = doc.track(track) else {
                continue;
            };
            let mut props = entry.properties().clone();
            let already = props.flags.contains(bit);
            if already == session.target_value {
                continue;
            }
            props.flags.set(bit, session.target_value);
            ops.push(EditOp::SetTrackProperties {
                track,
                properties: props,
            });
            dirty.push(track);
        }
        if ops.is_empty() {
            return Ok(EditOutcome::NoChange);
        }
        let mut delta = EditDelta::new(doc, ops);
        delta.dirty_tracks = dirty;
        Ok(EditOutcome::Changed(delta))
    }

    pub fn begin_reparent_drag(&mut self, track: TrackId) {
        self.dragging_track = Some(track);
    }

    pub fn cancel_reparent_drag(&mut self) -> bool {
        self.dragging_track.take().is_some()
    }

    /// Classifies a pointer Y coordinate inside a target row into a 3-zone drop target:
    /// top 25% = `Above`, bottom 25% = `Below`, middle 50% = `InsideGroup` (for group rows)
    /// or top/bottom 50% (`Above` / `Below`) for leaf rows.
    #[inline]
    pub fn compute_drop_zone(
        row_y_px: f32,
        row_height_px: f32,
        pointer_y_px: f32,
        kind: VisibleTrackKind,
    ) -> DropZone {
        let t = if row_height_px > 0.0 {
            ((pointer_y_px - row_y_px) / row_height_px).clamp(0.0, 1.0)
        } else {
            0.5
        };
        if kind == VisibleTrackKind::Group {
            if t < 0.25 {
                DropZone::Above
            } else if t > 0.75 {
                DropZone::Below
            } else {
                DropZone::InsideGroup
            }
        } else if t < 0.5 {
            DropZone::Above
        } else {
            DropZone::Below
        }
    }

    /// Plans a validated reparent/reorder `EditDelta` using `plan_move_track` and ends the drag.
    pub fn finish_reparent_drop(
        &mut self,
        doc: &TimelineDoc,
        target: TrackId,
        zone: DropZone,
    ) -> Result<EditOutcome> {
        let Some(dragged) = self.dragging_track.take() else {
            return Ok(EditOutcome::NoChange);
        };
        if dragged == target {
            return Ok(EditOutcome::NoChange);
        }
        let Some(target_entry) = doc.track(target) else {
            return Ok(EditOutcome::NoChange);
        };
        let (new_parent, insert_index) = match zone {
            DropZone::InsideGroup if matches!(target_entry.kind(), TrackKind::Group) => {
                let len = doc.children_of(target).map_or(0, <[TrackId]>::len);
                (Some(target), len)
            }
            DropZone::Above | DropZone::Below | DropZone::InsideGroup => {
                let parent = target_entry.parent();
                let siblings = match parent {
                    Some(p) => doc.children_of(p).unwrap_or(&[]),
                    None => doc.root_tracks(),
                };
                let Some(pos) = siblings.iter().position(|&id| id == target) else {
                    return Ok(EditOutcome::NoChange);
                };
                let mut index = if zone == DropZone::Above {
                    pos
                } else {
                    pos + 1
                };
                // Account for removing `dragged` from the same sibling list prior to insertion.
                if doc
                    .track(dragged)
                    .and_then(crate::model::TrackEntry::parent)
                    == parent
                    && let Some(old_pos) = siblings.iter().position(|&id| id == dragged)
                    && old_pos < index
                {
                    index = index.saturating_sub(1);
                }
                (parent, index)
            }
        };
        plan_move_track(doc, dragged, new_parent, insert_index)
    }
}
