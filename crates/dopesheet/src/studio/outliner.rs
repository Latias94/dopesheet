//! Headless Outliner controller: Shift range selection, atomic release-commit M/S/L Drag-Paint,
//! 3-zone reparent drop-target planning reusing `plan_move_track`, inline track rename state,
//! structured filter chips, and ruler/curve pinning helpers.

use alloc::{string::String, vec::Vec};

use crate::MultiViewHost;
use crate::error::{CoreError, Result};
use crate::id::{DocumentStamp, SessionId, TrackId};
use crate::interaction::{
    Modifiers, SelectionSet, TimelineSession, plan_move_track, plan_rename_track,
    plan_set_track_ruler_pinned,
};
use crate::model::{TimelineDoc, TrackFlags, TrackKind};
use crate::transaction::{EditDelta, EditOp, EditOutcome};
use crate::view::{TrackFilter, TrackKindFilter, VisibleTrackKind, VisibleTrackRow};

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

/// Declarative session-level Outliner actions shared across frontends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutlinerAction {
    /// Toggles pane-local sticky top-row pinning for the target track.
    TogglePinRow(TrackId),
    /// Clears all pane-local sticky top-row pins in the active pane.
    ClearPinnedRows,
}

/// Headless inline track-rename draft bound to a track and document stamp.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InlineRenameState {
    pub active_track: Option<TrackId>,
    pub buffer: String,
    stamp: Option<DocumentStamp>,
}

impl InlineRenameState {
    pub const fn new() -> Self {
        Self {
            active_track: None,
            buffer: String::new(),
            stamp: None,
        }
    }

    pub const fn is_active(&self) -> bool {
        self.active_track.is_some()
    }

    pub const fn active_track(&self) -> Option<TrackId> {
        self.active_track
    }

    pub fn buffer(&self) -> &str {
        &self.buffer
    }

    /// Starts an inline rename session for `track`, rejecting missing or locked tracks.
    pub fn begin(&mut self, doc: &TimelineDoc, track: TrackId) -> bool {
        let Some(entry) = doc.track(track) else {
            return false;
        };
        if doc.ensure_track_editable(track).is_err() {
            return false;
        }
        self.active_track = Some(track);
        self.buffer.clear();
        self.buffer.push_str(&entry.properties().name);
        self.stamp = Some(doc.stamp());
        true
    }

    pub fn set_buffer(&mut self, next: impl Into<String>) {
        self.buffer = next.into();
    }

    pub fn cancel(&mut self) -> bool {
        let was_active = self.active_track.take().is_some();
        self.buffer.clear();
        self.stamp = None;
        was_active
    }

    /// Validates the document stamp and plans a rename delta via [`plan_rename_track`].
    /// Returns `Ok(None)` when inactive or when the name is unchanged; clears state on success.
    pub fn commit(&mut self, doc: &TimelineDoc) -> Result<Option<EditDelta>> {
        let Some(track) = self.active_track else {
            return Ok(None);
        };
        if let Some(stamp) = self.stamp {
            doc.validate_stamp(stamp)?;
        }
        let delta = plan_rename_track(doc, track, self.buffer.clone())?;
        self.active_track = None;
        self.buffer.clear();
        self.stamp = None;
        if delta.forward_ops.is_empty() {
            Ok(None)
        } else {
            Ok(Some(delta))
        }
    }
}

/// Structured Outliner filter-chip model round-tripping cleanly with [`TrackFilter`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FilterChipState {
    pub name_query: String,
    pub animated_only: bool,
    pub selected_only: bool,
    pub has_modifiers_only: bool,
    pub locked_filter: Option<bool>,
    pub kind_mask: TrackKindFilter,
}

impl FilterChipState {
    pub fn from_filter(filter: &TrackFilter) -> Self {
        Self {
            name_query: filter.name_query.clone(),
            animated_only: filter.animated_only,
            selected_only: filter.selected_only,
            has_modifiers_only: filter.has_modifiers_only,
            locked_filter: filter.locked_filter,
            kind_mask: filter.kind_mask,
        }
    }

    pub fn to_filter(&self) -> TrackFilter {
        TrackFilter {
            name_query: self.name_query.clone(),
            animated_only: self.animated_only,
            selected_only: self.selected_only,
            has_modifiers_only: self.has_modifiers_only,
            locked_filter: self.locked_filter,
            kind_mask: self.kind_mask,
        }
    }

    /// Toggles a track-kind bit in `kind_mask` (`TrackKindFilter::ALL` clears the mask).
    pub fn toggle_kind(&mut self, kind: TrackKindFilter) {
        if kind.is_empty() {
            self.kind_mask = TrackKindFilter::ALL;
        } else {
            self.kind_mask = TrackKindFilter::from_bits(self.kind_mask.bits() ^ kind.bits());
        }
    }

    pub fn toggle_modifiers_only(&mut self) {
        self.has_modifiers_only = !self.has_modifiers_only;
    }

    pub fn toggle_animated_only(&mut self) {
        self.animated_only = !self.animated_only;
    }

    pub fn toggle_selected_only(&mut self) {
        self.selected_only = !self.selected_only;
    }

    /// Cycles lock filter: `None` (All) -> `Some(true)` (Locked) -> `Some(false)` (Unlocked) -> `None`.
    pub fn cycle_locked_filter(&mut self) {
        self.locked_filter = match self.locked_filter {
            None => Some(true),
            Some(true) => Some(false),
            Some(false) => None,
        };
    }

    pub fn clear_all(&mut self) {
        self.name_query.clear();
        self.animated_only = false;
        self.selected_only = false;
        self.has_modifiers_only = false;
        self.locked_filter = None;
        self.kind_mask = TrackKindFilter::ALL;
    }

    /// Number of active structured filter chips (excluding free-text `name_query`).
    pub const fn active_chip_count(&self) -> usize {
        (self.animated_only as usize)
            + (self.selected_only as usize)
            + (self.has_modifiers_only as usize)
            + (self.locked_filter.is_some() as usize)
            + (self.kind_mask.bits().count_ones() as usize)
    }
}

#[derive(Clone, Debug)]
struct FlagPaintSession {
    stamp: DocumentStamp,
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

    pub fn painting_flag(&self) -> Option<OutlinerFlag> {
        self.paint.as_ref().map(|p| p.flag)
    }

    /// Returns whether `track` may legally be modified by `flag` (matches `plan_set_track_flags`
    /// semantics: `Muted`/`Solo` require the track itself to be editable; `Locked` only requires
    /// its ancestor chain to be editable so self-locked tracks can be batch-unlocked).
    pub fn flag_editable(doc: &TimelineDoc, track: TrackId, flag: OutlinerFlag) -> bool {
        let Some(entry) = doc.track(track) else {
            return false;
        };
        match flag {
            OutlinerFlag::Muted | OutlinerFlag::Solo => doc.ensure_track_editable(track).is_ok(),
            OutlinerFlag::Locked => entry
                .parent()
                .is_none_or(|parent| doc.ensure_track_editable(parent).is_ok()),
        }
    }

    /// Plans toggling `TrackFlags::RULER_PINNED` on a `TrackKind::Marker` track.
    pub fn plan_toggle_ruler_pinned(
        doc: &TimelineDoc,
        track: TrackId,
    ) -> Result<Option<EditDelta>> {
        let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
        if !matches!(entry.kind(), TrackKind::Marker(_)) {
            return Err(CoreError::TrackKindMismatch { track });
        }
        let currently_pinned = entry.properties().flags.contains(TrackFlags::RULER_PINNED);
        let delta = plan_set_track_ruler_pinned(doc, track, !currently_pinned)?;
        if delta.forward_ops.is_empty() {
            Ok(None)
        } else {
            Ok(Some(delta))
        }
    }

    /// Toggles pane-local Graph Editor curve pinning for `track`, returning the new pinned state.
    pub fn toggle_curve_pin(session: &mut TimelineSession, track: TrackId) -> bool {
        session.toggle_pin_curve(track)
    }

    /// Toggles pane-local sticky top-row pinning for `track`, returning the new pinned state.
    pub fn toggle_row_pin(session: &mut TimelineSession, track: TrackId) -> bool {
        session.toggle_pin_row(track)
    }

    /// Clears all pane-local sticky top-row pins, returning `true` if any row was unpinned.
    pub fn clear_pinned_rows(session: &mut TimelineSession) -> bool {
        let had = !session.pinned_rows.is_empty();
        session.clear_pinned_rows();
        had
    }

    /// Applies a declarative [`OutlinerAction`] directly to `session`.
    /// Returns `true` if any visible session state changed.
    pub fn apply_session_action(session: &mut TimelineSession, action: OutlinerAction) -> bool {
        match action {
            OutlinerAction::TogglePinRow(track) => {
                session.toggle_pin_row(track);
                true
            }
            OutlinerAction::ClearPinnedRows => Self::clear_pinned_rows(session),
        }
    }

    /// Applies a declarative [`OutlinerAction`] to `pane` on `host`, reconciling viewport scroll
    /// bounds after sticky top-row height changes. Returns `Ok(true)` if visible pane state changed.
    pub fn apply_action(
        host: &mut MultiViewHost,
        pane: SessionId,
        action: OutlinerAction,
    ) -> Result<bool> {
        let changed = {
            let session = host
                .pane_mut(pane)
                .ok_or(CoreError::InvalidHandle("timeline pane"))?
                .session_mut();
            Self::apply_session_action(session, action)
        };
        if changed {
            host.reconcile_viewport(pane)?;
        }
        Ok(changed)
    }

    /// Computes the next track selection for a row click, supporting `Shift` range selection
    /// from the persisted anchor and `Ctrl/Cmd` toggle (preserving non-track selection on toggle).
    pub fn click_track(
        &mut self,
        visible_rows: &[VisibleTrackRow],
        current: &SelectionSet,
        track: TrackId,
        modifiers: Modifiers,
    ) -> SelectionSet {
        if modifiers.shift
            && let Some(anchor) = self.range_anchor
            && let (Some(a), Some(b)) = (
                visible_rows.iter().position(|r| r.track_id == anchor),
                visible_rows.iter().position(|r| r.track_id == track),
            )
        {
            let mut next = SelectionSet::default();
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            next.tracks
                .extend(visible_rows[lo..=hi].iter().map(|r| r.track_id));
            return next;
        }
        self.range_anchor = Some(track);
        if modifiers.ctrl || modifiers.command {
            let mut next = current.clone();
            if let Some(pos) = next.tracks.iter().position(|&id| id == track) {
                next.tracks.remove(pos);
            } else {
                next.tracks.push(track);
            }
            next
        } else {
            let mut next = SelectionSet::default();
            next.tracks.push(track);
            next
        }
    }

    /// Begins an M/S/L Drag-Paint session on `track` targeting `target_value`, bound to `doc.stamp()`.
    pub fn begin_flag_paint(
        &mut self,
        doc: &TimelineDoc,
        track: TrackId,
        flag: OutlinerFlag,
        target_value: bool,
    ) {
        if !Self::flag_editable(doc, track, flag) {
            self.paint = None;
            return;
        }
        let mut touched = Vec::with_capacity(8);
        touched.push(track);
        self.paint = Some(FlagPaintSession {
            stamp: doc.stamp(),
            flag,
            target_value,
            touched,
        });
    }

    /// Records a hovered row during an active M/S/L Drag-Paint session if editable for the active flag.
    /// Returns `true` if `track` was newly added to the painted batch.
    pub fn paint_visit_track(&mut self, doc: &TimelineDoc, track: TrackId) -> bool {
        let Some(session) = &mut self.paint else {
            return false;
        };
        if doc.stamp() != session.stamp {
            self.paint = None;
            return false;
        }
        if !Self::flag_editable(doc, track, session.flag) || session.touched.contains(&track) {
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

    /// Commits all eligible rows touched during the Drag-Paint gesture as one single atomic `EditDelta`.
    /// Returns `NoChange` if the document stamp changed since the press began.
    pub fn finish_flag_paint(&mut self, doc: &TimelineDoc) -> Result<EditOutcome> {
        let Some(session) = self.paint.take() else {
            return Ok(EditOutcome::NoChange);
        };
        if doc.validate_stamp(session.stamp).is_err() {
            return Ok(EditOutcome::NoChange);
        }
        let bit = session.flag.to_track_flags();
        let mut ops = Vec::new();
        let mut dirty = Vec::new();
        for track in session.touched {
            if !Self::flag_editable(doc, track, session.flag) {
                continue;
            }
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
                let index = if doc
                    .track(dragged)
                    .and_then(crate::model::TrackEntry::parent)
                    == Some(target)
                {
                    len.saturating_sub(1)
                } else {
                    len
                };
                (Some(target), index)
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
