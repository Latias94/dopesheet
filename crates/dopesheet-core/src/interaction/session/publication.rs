use super::{
    ApplyReceipt, CaptureEffect, DocumentStamp, Gesture, GestureCancellation, LeaseEvent, Result,
    TimelineDoc, TimelineSession, TrackKind,
};

impl TimelineSession {
    /// Invalidates local gesture state after host edits, including undo and redo.
    pub fn sync_document(&mut self, doc: &mut TimelineDoc) -> Result<Option<LeaseEvent>> {
        self.check_document(doc)?;
        let stamp = doc.stamp();
        let changed = self.binding != Some(stamp);
        let lost_lease = self
            .gesture
            .as_ref()
            .and_then(Gesture::lease)
            .is_some_and(|lease| doc.validate_lease(lease).is_err());
        let stale_loop = match self.gesture.as_ref() {
            Some(Gesture::LoopRange(drag)) => {
                self.playback.revisions().loop_range != drag.begin_loop_rev
            }
            Some(Gesture::WorkRange(drag)) => self.work_range != Some(drag.begin_range),
            Some(Gesture::Pending(pending)) => match pending.kind {
                super::PendingKind::LoopRange { begin_loop_rev, .. } => {
                    self.playback.revisions().loop_range != begin_loop_rev
                }
                super::PendingKind::WorkRange { begin_range, .. } => {
                    self.work_range != Some(begin_range)
                }
                _ => false,
            },
            _ => false,
        };
        let cancelled = if changed || lost_lease || stale_loop {
            self.cancel_if_active(doc)?
        } else {
            None
        };
        if changed {
            self.clear_hover();
            self.binding = Some(stamp);
            self.selection.update(|set| set.prune_stale(doc));
            self.row_height_overrides.update(|entries| {
                let before = entries.len();
                entries.retain(|&(id, _)| doc.track(id).is_some());
                entries.len() != before
            });
            self.collapsed_tracks.update(|tracks| {
                let before = tracks.len();
                tracks.retain(|&track| doc.track(track).is_some());
                before != tracks.len()
            });
            self.pinned_curves.update(|tracks| {
                let before = tracks.len();
                tracks.retain(|&track| doc.track(track).is_some());
                before != tracks.len()
            });
        }
        if changed || self.checked_ripple_tracks != self.ripple_tracks.version {
            self.ripple_tracks.value.retain(|&id| {
                doc.track(id).is_some_and(|entry| {
                    matches!(entry.kind(), TrackKind::Clip(_) | TrackKind::Marker(_))
                })
            });
            self.checked_ripple_tracks = self.ripple_tracks.version;
        }
        if self.viewport.validate_for_projection().is_ok() {
            self.reconcile_viewport(doc)?;
        }
        self.refresh_cage(doc);
        Ok(cancelled)
    }

    pub(crate) fn check_document(&self, doc: &TimelineDoc) -> Result<()> {
        if let Some(stamp) = self.binding {
            DocumentStamp {
                history_head: doc.history_head(),
                ..stamp
            }
            .validate(doc.stamp())?;
        }
        Ok(())
    }

    /// Drain a capture release queued by synchronization or publication before the next input.
    pub fn take_pending_capture_release(&mut self) -> CaptureEffect {
        self.pending_capture_release
            .take()
            .map_or(CaptureEffect::NoChange, CaptureEffect::Release)
    }

    /// Cancels a local gesture. An invalidated lease cancellation is a document no-op.
    pub fn cancel_if_active(&mut self, doc: &mut TimelineDoc) -> Result<Option<LeaseEvent>> {
        Ok(self.cancel_local(doc, true)?.lease_event)
    }

    /// Returns the interrupted gesture even when it had no lease. Cancelling a
    /// marquee restores its still-live baseline, including primary selection.
    pub fn cancel_gesture(&mut self, doc: &mut TimelineDoc) -> Result<GestureCancellation> {
        let cancelled = self.cancel_local(doc, true)?;
        if matches!(cancelled.capture, CaptureEffect::Release(_)) {
            self.pending_capture_release = None;
        }
        Ok(cancelled)
    }

    /// Restore gesture baselines before any remap. A removed key may still
    /// identify a survivor in the first or a later publication.
    pub fn cancel_for_publication(&mut self, doc: &mut TimelineDoc) -> Result<GestureCancellation> {
        self.cancel_local(doc, false)
    }

    /// Reconcile a sequence of publications, pruning only after the last map.
    /// Multi-pane hosts can cancel all panes first via [`Self::cancel_for_publication`].
    pub fn reconcile_publication(
        &mut self,
        doc: &mut TimelineDoc,
        receipts: &[ApplyReceipt],
        initiating: bool,
    ) -> Result<()> {
        if receipts.is_empty() {
            return Ok(());
        }
        self.cancel_for_publication(doc)?;
        for receipt in receipts {
            self.selection
                .update(|set| set.apply_remap(&receipt.selection, initiating));
        }
        self.sync_document(doc)?;
        Ok(())
    }

    fn cancel_local(&mut self, doc: &mut TimelineDoc, prune: bool) -> Result<GestureCancellation> {
        self.check_document(doc)?;
        let button = self.captured_button();
        let gesture = self.active_gesture();
        if gesture.is_none() {
            return Ok(GestureCancellation::default());
        }
        let mut selection_changed = false;
        let event = if let Some(lease) = self.gesture.as_ref().and_then(Gesture::lease) {
            doc.cancel_lease(lease)?;
            Some(LeaseEvent::Cancelled(lease))
        } else {
            None
        };
        let ended = self.end_gesture(button);
        if let Some(Gesture::Marquee(mut marquee)) = ended {
            if prune {
                marquee.baseline.prune_stale(doc);
            }
            selection_changed = self.selection.update(|set| {
                if *set == marquee.baseline {
                    return false;
                }
                *set = marquee.baseline;
                true
            });
        }
        if prune {
            self.refresh_cage(doc);
        }
        let capture = CaptureEffect::from_transition(button, self.captured_button());
        Ok(GestureCancellation {
            capture,
            gesture,
            lease_event: event,
            selection_changed,
        })
    }
}
