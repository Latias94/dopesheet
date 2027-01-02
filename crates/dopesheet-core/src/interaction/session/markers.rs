use super::{
    Caps, CommitKind, CoreError, Gesture, LeaseId, MarkerId, Modifiers, Point, Result,
    SelectionIntent, SelectionSet, Tick, TickRange, TimelineDoc, TimelineSession, TrackId, Vec,
    editable, vec,
};
use crate::interaction::MarkerEdge;
use alloc::collections::BTreeMap;

#[derive(Debug)]
pub(super) struct MarkerDrag {
    pub lease: LeaseId,
    pub edge: Option<MarkerEdge>,
    pub origin: Point,
    pub origin_tick: crate::time::TickReal,
    pub begin_viewport: crate::view::Viewport2D,
    pub anchor: Tick,
    pub primary_duration: Tick,
    pub markers: Vec<MarkerId>,
    pub delta: i128,
    limits: (i128, i128),
}
impl MarkerDrag {
    pub fn feedback(&self) -> super::DragFeedbackKind {
        match self.edge {
            Some(MarkerEdge::Start) => super::DragFeedbackKind::TrimMarker {
                delta_ticks: self.delta,
                duration: Tick(
                    (i128::from(self.primary_duration.0) - self.delta)
                        .clamp(0, i128::from(i64::MAX)) as i64,
                ),
            },
            Some(MarkerEdge::End) => super::DragFeedbackKind::TrimMarker {
                delta_ticks: self.delta,
                duration: Tick(
                    (i128::from(self.primary_duration.0) + self.delta)
                        .clamp(0, i128::from(i64::MAX)) as i64,
                ),
            },
            None => super::DragFeedbackKind::MoveMarkers {
                delta_ticks: self.delta,
            },
        }
    }
    pub fn intent(&self) -> (CommitKind, &'static str) {
        if self.edge.is_some() {
            (CommitKind::Trimmed, "Trim marker")
        } else {
            (CommitKind::Moved, "Move markers")
        }
    }
    pub fn feasible(&self, delta: i128) -> bool {
        (self.limits.0..=self.limits.1).contains(&delta)
    }
    pub fn update(&mut self, doc: &mut TimelineDoc, delta: i128) -> Result<()> {
        let delta = delta.clamp(self.limits.0, self.limits.1);
        if delta == self.delta {
            return Ok(());
        }
        let shift = |tick: Tick| {
            i64::try_from(i128::from(tick.0) + delta)
                .map(Tick)
                .map_err(|_| CoreError::ArithmeticOverflow)
        };
        doc.update_marker_lease(self.lease, |_, _, range| {
            let start = if self.edge == Some(MarkerEdge::End) {
                range.start()
            } else {
                shift(range.start())?
            };
            let end = if self.edge == Some(MarkerEdge::Start) {
                range.end()
            } else {
                shift(range.end())?
            };
            TickRange::try_new(
                start,
                end.checked_sub(start)
                    .ok_or(CoreError::ArithmeticOverflow)?,
            )
        })?;
        self.delta = delta;
        Ok(())
    }
}
impl TimelineSession {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_marker(
        &mut self,
        doc: &mut TimelineDoc,
        track: TrackId,
        marker: MarkerId,
        edge: Option<MarkerEdge>,
        origin: Point,
        modifiers: Modifiers,
        saved_selection: (SelectionSet, u64),
    ) -> Result<()> {
        let intent = self.intent(modifiers);
        self.choose(
            SelectionSet {
                markers: vec![marker],
                ..Default::default()
            },
            intent,
        );
        if intent == SelectionIntent::Toggle
            || !self.capabilities.contains(Caps::MARKER_EDIT)
            || !editable(doc, track)
        {
            return Ok(());
        }
        // Alt+dragging a point marker (duration == 0) promotes it into a range marker.
        let edge = if edge.is_none()
            && modifiers.alt
            && !modifiers.shift
            && !modifiers.toggle()
            && doc.marker(marker).is_some_and(|m| m.range.is_empty())
        {
            Some(MarkerEdge::End)
        } else {
            edge
        };
        let origin_tick = self.viewport.x_to_tick_real(f64::from(origin.0))?;
        if self.profile.drag_threshold_px > 0.0 {
            self.gesture
                .set_active(Gesture::Pending(super::PendingDrag {
                    stamp: doc.publication_stamp(),
                    view: self.read_view(),
                    preview: super::peer_preview(doc),
                    selection: self.selection.version,
                    saved_selection: Some(saved_selection),
                    capabilities: self.capabilities,
                    origin,
                    origin_tick,
                    begin_viewport: self.viewport,
                    kind: super::PendingKind::Marker {
                        track,
                        marker,
                        edge,
                    },
                }));
            return Ok(());
        }
        self.activate_marker_drag(doc, track, marker, edge, origin, origin_tick, self.viewport)
            .map(|_| ())
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::interaction) fn activate_marker_drag(
        &mut self,
        doc: &mut TimelineDoc,
        track: TrackId,
        marker: MarkerId,
        edge: Option<MarkerEdge>,
        origin: Point,
        origin_tick: crate::time::TickReal,
        begin_viewport: crate::view::Viewport2D,
    ) -> Result<LeaseId> {
        if !self.capabilities.contains(Caps::MARKER_EDIT) || !editable(doc, track) {
            return Err(CoreError::EditRejected("marker not editable"));
        }
        let rows = self.indexed_rows(doc).ok();
        let is_visible_for_drag = |t: TrackId| -> bool {
            if !editable(doc, t) {
                return false;
            }
            if doc.track(t).is_some_and(|e| {
                e.properties()
                    .flags
                    .contains(crate::model::TrackFlags::RULER_PINNED)
            }) {
                return true;
            }
            rows.as_ref().map_or_else(
                || self.geometry(doc).rows().any(|(id, _)| id == t),
                |r| r.expanded.row_of_track(t).is_some(),
            )
        };
        if !is_visible_for_drag(track) {
            return Err(CoreError::EditRejected("marker track not visible"));
        }
        let range = doc
            .marker(marker)
            .ok_or(CoreError::InvalidHandle("marker"))?
            .range;
        let anchor = if edge == Some(MarkerEdge::End) {
            range.end()
        } else {
            range.start()
        };
        let mut groups = BTreeMap::<TrackId, Vec<MarkerId>>::new();
        let mut markers = Vec::new();
        let mut limits = (i128::MIN, i128::MAX);
        for &id in &self.selection.markers {
            if edge.is_some() && id != marker {
                continue;
            }
            let Some(owner) = doc.marker_owner(id).filter(|&t| is_visible_for_drag(t)) else {
                continue;
            };
            let r = doc.marker(id).expect("owned marker").range;
            let duration = i128::from(r.duration().0);
            let room = i128::from(i64::MAX) - duration;
            let lo = Tick::MIN.diff_i128(r.start());
            let hi = Tick::MAX.diff_i128(r.end());
            limits = match edge {
                Some(MarkerEdge::Start) => (lo.max(-room), duration),
                Some(MarkerEdge::End) => (-duration, hi.min(room)),
                None => (limits.0.max(lo), limits.1.min(hi)),
            };
            groups.entry(owner).or_default().push(id);
            markers.push(id);
        }
        if markers.is_empty() {
            return Err(CoreError::EditRejected("no visible markers to drag"));
        }
        drop(rows);
        let lease = doc.begin_marker_lease(self.id, &groups.into_iter().collect::<Vec<_>>())?;
        self.gesture.set_active(Gesture::Marker(MarkerDrag {
            lease,
            edge,
            origin,
            origin_tick,
            begin_viewport,
            anchor,
            primary_duration: range.duration(),
            markers,
            delta: 0,
            limits,
        }));
        Ok(lease)
    }
}
