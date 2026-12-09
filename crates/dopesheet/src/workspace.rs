//! Ergonomic single-view workspace facade combining [`TimelineDoc`], [`TimelineSession`],
//! [`HistoryStack`], and a reusable [`TimelineViewSnapshot`].

use crate::error::Result;
use crate::id::{DocId, SessionId};
use crate::interaction::{InputOutcome, TimelineInput, TimelineSession};
use crate::model::TimelineDoc;
use crate::nle::PlanResult;
use crate::transaction::{ApplyReceipt, EditDelta, EditOutcome, HistoryStack, apply_delta};
use crate::view::{TimelineViewSnapshot, Viewport2D, build_view_snapshot};

/// Uncontrolled single-view authoring workspace bundling canonical document state,
/// interaction session state, undo/redo history, and a reusable view snapshot.
#[derive(Debug)]
pub struct DopesheetWorkspace {
    doc: TimelineDoc,
    session: TimelineSession,
    history: HistoryStack,
    snapshot: TimelineViewSnapshot,
}

impl DopesheetWorkspace {
    /// Creates an empty workspace with the given document ID and initial viewport.
    #[must_use]
    pub fn new(doc_id: DocId, viewport: Viewport2D) -> Self {
        Self::from_doc(TimelineDoc::new(doc_id), viewport)
    }

    /// Wraps an existing [`TimelineDoc`] in a single-view workspace.
    #[must_use]
    pub fn from_doc(doc: TimelineDoc, viewport: Viewport2D) -> Self {
        let mut session = TimelineSession::new(SessionId(1), viewport);
        session.follow_active_preview = true;
        Self {
            doc,
            session,
            history: HistoryStack::default(),
            snapshot: TimelineViewSnapshot::default(),
        }
    }

    /// Returns a shared reference to the canonical document.
    #[must_use]
    pub const fn doc(&self) -> &TimelineDoc {
        &self.doc
    }

    /// Returns a mutable reference to the canonical document.
    ///
    /// Call [`Self::sync_session`] (or [`Self::handle_input`] / [`Self::rebuild_snapshot`])
    /// after direct structural edits so session selection and previews stay consistent.
    pub fn doc_mut(&mut self) -> &mut TimelineDoc {
        &mut self.doc
    }

    /// Returns a shared reference to the view interaction session.
    #[must_use]
    pub const fn session(&self) -> &TimelineSession {
        &self.session
    }

    /// Returns a mutable reference to the view interaction session.
    pub fn session_mut(&mut self) -> &mut TimelineSession {
        &mut self.session
    }

    /// Returns a shared reference to the undo/redo history stack.
    #[must_use]
    pub const fn history(&self) -> &HistoryStack {
        &self.history
    }

    /// Returns the most recently built reusable view snapshot.
    #[must_use]
    pub const fn snapshot(&self) -> &TimelineViewSnapshot {
        &self.snapshot
    }

    /// Synchronizes the session with any external mutations applied to the document.
    pub fn sync_session(&mut self) -> Result<()> {
        let _ = self.session.sync_document(&mut self.doc)?;
        Ok(())
    }

    /// Processes a UI input event in uncontrolled mode, recording committed gestures into history.
    pub fn handle_input(&mut self, input: TimelineInput) -> PlanResult<InputOutcome> {
        self.session
            .handle_input_uncontrolled(&mut self.doc, &mut self.history, input)
    }

    /// Publishes a host edit into the same history as interactive gestures.
    pub fn apply_edit(&mut self, delta: &EditDelta, label: &str) -> Result<()> {
        let applied = apply_delta(&mut self.doc, delta)?;
        if !applied.receipt.track_survivor_map.is_empty() {
            self.session
                .selection
                .apply_track_survivor_map(&applied.receipt.track_survivor_map);
        }
        self.history.record(applied, label);
        self.sync_session()
    }

    /// Applies an [`EditOutcome`] only when it produced a real document change.
    ///
    /// Returns `Ok(false)` on [`EditOutcome::NoChange`] without publishing a new head, clearing
    /// the Redo stack, or invalidating active leases.
    pub fn apply_outcome(&mut self, outcome: EditOutcome, label: &str) -> Result<bool> {
        let Some(delta) = outcome.into_delta() else {
            return Ok(false);
        };
        self.apply_edit(&delta, label)?;
        Ok(true)
    }

    /// Commits any active interactive gesture into canonical document history.
    pub fn commit_active_gesture(&mut self) -> PlanResult<Option<ApplyReceipt>> {
        self.session
            .commit_and_apply_uncontrolled(&mut self.doc, &mut self.history)
    }

    /// Returns `true` when an undo step is available.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.history.undo_label().is_some()
    }

    /// Returns `true` when a redo step is available.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.history.redo_label().is_some()
    }

    /// Returns the label of the next undo entry, if any.
    #[must_use]
    pub fn undo_label(&self) -> Option<&str> {
        self.history.undo_label()
    }

    /// Returns the label of the next redo entry, if any.
    #[must_use]
    pub fn redo_label(&self) -> Option<&str> {
        self.history.redo_label()
    }

    /// Undoes the latest recorded transaction and synchronizes the view session.
    pub fn undo(&mut self) -> Result<Option<ApplyReceipt>> {
        let receipt = self.history.undo(&mut self.doc)?;
        let _ = self.session.sync_document(&mut self.doc)?;
        Ok(receipt)
    }

    /// Redoes the next undone transaction and synchronizes the view session.
    pub fn redo(&mut self) -> Result<Option<ApplyReceipt>> {
        let receipt = self.history.redo(&mut self.doc)?;
        let _ = self.session.sync_document(&mut self.doc)?;
        Ok(receipt)
    }

    /// Synchronizes session state and rebuilds the reusable [`TimelineViewSnapshot`] in place.
    ///
    /// Once warmed for the active working set, steady-state panning and live key drags
    /// allocate `0 B` on the Rust heap.
    pub fn rebuild_snapshot(&mut self) -> Result<&TimelineViewSnapshot> {
        let _ = self.session.sync_document(&mut self.doc)?;
        let read_view = self.session.read_view();
        let overlay = self.session.overlay_input();
        build_view_snapshot(
            &mut self.doc,
            read_view,
            &self.session.viewport,
            &overlay,
            &mut self.snapshot,
        )?;
        Ok(&self.snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curve::{Interpolation, KeyTangent};
    use crate::interaction::{Modifiers, PointerButton};
    use crate::model::{CurveKey, CurveTrack, TrackKind};
    use crate::time::{FLICKS_PER_SECOND, Tick, TickReal};
    use crate::view::{ViewMode, YAxisMode};

    fn make_workspace() -> (DopesheetWorkspace, crate::TrackId) {
        let mut doc = TimelineDoc::new(DocId(100));
        let mut curve = CurveTrack::default();
        let linear = KeyTangent {
            interpolation: Interpolation::Linear,
            ..KeyTangent::default()
        };
        curve
            .insert_key(CurveKey::new(Tick(FLICKS_PER_SECOND), 0.0, linear))
            .unwrap();
        curve
            .insert_key(CurveKey::new(Tick(3 * FLICKS_PER_SECOND), 1.0, linear))
            .unwrap();
        let track = doc.add_track(None, TrackKind::Curve(curve)).unwrap();

        let viewport = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: (FLICKS_PER_SECOND * 5) as f64,
            value_min: -1.5,
            value_max: 1.5,
            canvas_px: (1000.0, 400.0),
            mode: ViewMode::Split {
                split_ratio: 0.5,
                y_mode: YAxisMode::Raw,
            },
            ..Viewport2D::default()
        };
        let mut ws = DopesheetWorkspace::from_doc(doc, viewport);
        ws.session_mut().snap_config.enabled_time = false;
        ws.session_mut().snap_config.enabled_value = false;
        (ws, track)
    }

    #[test]
    fn end_to_end_drag_preview_commit_undo_redo_and_zero_alloc_steady_state() {
        let (mut ws, track) = make_workspace();
        ws.rebuild_snapshot().unwrap();
        assert_eq!(ws.snapshot().dopesheet_keys.len(), 2);
        let key0 = ws.snapshot().dopesheet_keys[0];
        let start_px = (key0.x_px, key0.row_y_px);

        // Begin drag on key 0 in DopeSheet pane.
        let down = ws
            .handle_input(TimelineInput::PointerDown {
                button: PointerButton::Primary,
                pointer_px: start_px,
                modifiers: Modifiers::default(),
            })
            .unwrap();
        assert!(down.consumed);
        assert!(down.lease_event.is_some());

        // Warm live preview + snapshot buffers.
        for step in 1..=3 {
            ws.handle_input(TimelineInput::PointerMove {
                pointer_px: (start_px.0 + step as f32 * 10.0, start_px.1),
                modifiers: Modifiers::default(),
            })
            .unwrap();
            ws.rebuild_snapshot().unwrap();
        }

        // Steady-state live drag + snapshot rebuild must allocate 0 bytes!
        let allocs = allocation_counter::measure(|| {
            for step in 4..=10 {
                ws.handle_input(TimelineInput::PointerMove {
                    pointer_px: (start_px.0 + step as f32 * 10.0, start_px.1),
                    modifiers: Modifiers::default(),
                })
                .unwrap();
                ws.rebuild_snapshot().unwrap();
            }
        });
        assert_eq!(allocs.count_total, 0);
        assert_eq!(allocs.bytes_total, 0);

        // Live snapshot moved by +100px => +0.5s, while committed doc is still untouched.
        let moved_x = ws.snapshot().dopesheet_keys[0].x_px;
        assert!((moved_x - (start_px.0 + 100.0)).abs() < 1.0);
        assert_eq!(
            ws.doc().curve_track(track).unwrap().times()[0],
            Tick(FLICKS_PER_SECOND)
        );

        // Release pointer -> commits into HistoryStack.
        ws.handle_input(TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (start_px.0 + 100.0, start_px.1),
            modifiers: Modifiers::default(),
        })
        .unwrap();
        assert!(ws.can_undo());
        let committed_tick = ws.doc().curve_track(track).unwrap().times()[0];
        assert!(committed_tick > Tick(FLICKS_PER_SECOND));

        // Undo restores original tick; redo re-applies committed tick.
        ws.undo().unwrap();
        assert_eq!(
            ws.doc().curve_track(track).unwrap().times()[0],
            Tick(FLICKS_PER_SECOND)
        );
        assert!(ws.can_redo());

        ws.redo().unwrap();
        assert_eq!(
            ws.doc().curve_track(track).unwrap().times()[0],
            committed_tick
        );
    }

    #[test]
    fn live_reflow_snapshot_projects_reflowed_clips_autosplit_fragments_and_markers_zero_alloc() {
        use crate::PayloadId;
        use crate::model::{Clip, ClipTrack, Marker, MarkerTrack};
        use crate::nle::{MarkerRipplePolicy, RipplePreviewMode, SpanningClipPolicy};
        use crate::time::{FrameRate, TickRange};

        let mut doc = TimelineDoc::new(DocId(101));
        let track_main = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let track_span = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let track_markers = doc
            .add_track(None, TrackKind::Marker(MarkerTrack::default()))
            .unwrap();

        let lead = doc
            .add_clip(
                track_main,
                Clip::new(
                    TickRange::try_new(Tick(100), Tick(200)).unwrap(),
                    Tick::ZERO,
                    FrameRate::FPS_24,
                    PayloadId(1),
                )
                .unwrap(),
            )
            .unwrap();
        let downstream = doc
            .add_clip(
                track_main,
                Clip::new(
                    TickRange::try_new(Tick(400), Tick(200)).unwrap(),
                    Tick::ZERO,
                    FrameRate::FPS_24,
                    PayloadId(2),
                )
                .unwrap(),
            )
            .unwrap();
        let spanning = doc
            .add_clip(
                track_span,
                Clip::new(
                    TickRange::try_new(Tick(0), Tick(600)).unwrap(),
                    Tick::ZERO,
                    FrameRate::FPS_24,
                    PayloadId(3),
                )
                .unwrap(),
            )
            .unwrap();
        let marker = doc
            .add_marker(
                track_markers,
                Marker::new(
                    TickRange::try_new(Tick(450), Tick::ZERO).unwrap(),
                    PayloadId(9),
                    "cue".into(),
                ),
            )
            .unwrap();

        let viewport = Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: 1000.0,
            canvas_px: (1000.0, 300.0),
            mode: ViewMode::DopeSheet,
            ..Viewport2D::default()
        };
        let mut ws = DopesheetWorkspace::from_doc(doc, viewport);
        ws.session_mut().snap_config.enabled_time = false;
        ws.session_mut().ripple_options.preview = RipplePreviewMode::LiveReflow;
        ws.session_mut().ripple_options.spanning = SpanningClipPolicy::AutoSplit;
        ws.session_mut().ripple_options.markers = MarkerRipplePolicy::RippleAll;
        ws.session_mut().ripple_tracks = alloc::vec![track_main, track_span];

        ws.rebuild_snapshot().unwrap();
        let lead_bar = ws
            .snapshot()
            .clips
            .iter()
            .find(|c| c.clip_id == lead)
            .copied()
            .expect("lead clip visible");
        let start_px = (
            f32::midpoint(lead_bar.x0, lead_bar.x1),
            lead_bar.row_y + lead_bar.height * 0.5,
        );
        let alt = Modifiers {
            alt: true,
            ..Modifiers::default()
        };

        ws.handle_input(TimelineInput::PointerDown {
            button: PointerButton::Primary,
            pointer_px: start_px,
            modifiers: alt,
        })
        .unwrap();
        // Drag right by +100px => +100 ticks in LiveReflow mode before commit.
        for dx in [20.0_f32, 60.0, 100.0] {
            ws.handle_input(TimelineInput::PointerMove {
                pointer_px: (start_px.0 + dx, start_px.1),
                modifiers: alt,
            })
            .unwrap();
            ws.rebuild_snapshot().unwrap();
        }

        // Committed doc is untouched, yet live snapshot reflects reflowed clips, AutoSplit fragment, and marker.
        assert_eq!(ws.doc().clip(downstream).unwrap().start, Tick(400));
        assert_eq!(ws.doc().marker(marker).unwrap().range.start(), Tick(450));
        assert_eq!(ws.snapshot().ripple_ghosts_px.len(), 0);

        let live_downstream = ws
            .snapshot()
            .clips
            .iter()
            .find(|c| c.clip_id == downstream)
            .expect("downstream clip visible");
        assert!(
            (live_downstream.x0 - 500.0).abs() < 1.5,
            "got {}",
            live_downstream.x0
        );

        let span_bars: alloc::vec::Vec<_> = ws
            .snapshot()
            .clips
            .iter()
            .filter(|c| c.track_id == track_span)
            .collect();
        assert_eq!(
            span_bars.len(),
            2,
            "AutoSplit in LiveReflow must show both left fragment and newly planned right fragment"
        );
        assert!(span_bars.iter().any(|c| c.clip_id == spanning));
        assert!(span_bars.iter().any(|c| c.clip_id != spanning));

        let live_marker = ws
            .snapshot()
            .markers
            .iter()
            .find(|m| m.marker_id == marker)
            .expect("marker visible");
        assert!(
            (live_marker.x0 - 550.0).abs() < 1.5,
            "got {}",
            live_marker.x0
        );

        // Warmed LiveReflow updates + snapshot rebuilds allocate 0 bytes.
        let allocs = allocation_counter::measure(|| {
            for dx in [110.0_f32, 120.0, 90.0, 80.0] {
                ws.handle_input(TimelineInput::PointerMove {
                    pointer_px: (start_px.0 + dx, start_px.1),
                    modifiers: alt,
                })
                .unwrap();
                ws.rebuild_snapshot().unwrap();
            }
        });
        assert_eq!(allocs.count_total, 0);
        assert_eq!(allocs.bytes_total, 0);
    }
}
