//! Single-view and controlled multi-view authoring workspaces.

use alloc::{vec, vec::Vec};

use crate::curve::{
    BakeOptions, Interpolation, SimplifyOptions, SmoothOptions, TangentMode, plan_bake_curve,
    plan_clean_redundant_keys, plan_resample_curve, plan_simplify_curve, plan_smooth_curve,
};
use crate::error::Result;
use crate::eval::EvalInterval;
use crate::id::{DocId, HistoryHeadId, KeyId, SessionId, TrackId};
use crate::interaction::{
    HitTarget, InputOutcome, KeyClipboard, MirrorAxis, PasteOptions, PlayState, PlaybackController,
    QuantizeGrid, SelectionSet, TimelineInput, TimelineSession, plan_breakdown_tween,
    plan_copy_keys, plan_duplicate_keys, plan_mirror_keys, plan_paste_keys, plan_quantize_keys,
    plan_set_key_tangents,
};
use crate::model::TimelineDoc;
use crate::model::preview::{KeyCollisionPolicy, ReadView};
use crate::nle::PlanResult;
use crate::time::{Tick, TickReal};
use crate::transaction::{ApplyReceipt, EditDelta, EditOp, EditOutcome, HistoryStack, apply_delta};
use crate::view::{TimelineViewSnapshot, TrackFilter, Viewport2D, build_view_snapshot};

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

    pub fn set_track_filter(&mut self, filter: TrackFilter) {
        self.session.track_filter = filter;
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

    /// Records a sibling-anchored move, with `None` appending to the destination siblings.
    pub fn move_track(
        &mut self,
        track: TrackId,
        parent: Option<TrackId>,
        insert_before: Option<TrackId>,
    ) -> Result<()> {
        self.apply_edit(
            &track_move(&self.doc, track, parent, insert_before),
            "Move track",
        )
    }

    /// Copies the currently selected keys into a value-owned [`KeyClipboard`].
    pub fn copy_selection(&self) -> Result<KeyClipboard> {
        plan_copy_keys(&self.doc, &self.session.selection)
    }

    /// Pastes a [`KeyClipboard`] into the document in one atomic undoable edit.
    pub fn paste_keys(
        &mut self,
        clipboard: &KeyClipboard,
        options: PasteOptions<'_>,
    ) -> Result<bool> {
        let outcome = plan_paste_keys(&self.doc, clipboard, options)?;
        self.apply_outcome(outcome, "Paste keys")
    }

    /// Duplicates the current key selection at a signed tick `offset` in one undoable edit.
    pub fn duplicate_selection(
        &mut self,
        offset: Tick,
        collision_policy: KeyCollisionPolicy,
    ) -> Result<bool> {
        let outcome =
            plan_duplicate_keys(&self.doc, &self.session.selection, offset, collision_policy)?;
        self.apply_outcome(outcome, "Duplicate keys")
    }

    /// Mirrors the current key selection across time or value in one undoable edit.
    pub fn mirror_selection(&mut self, axis: MirrorAxis) -> Result<bool> {
        let outcome = plan_mirror_keys(&self.doc, &self.session.selection, axis)?;
        self.apply_outcome(outcome, "Mirror keys")
    }

    /// Quantizes the current key selection onto `grid` in one undoable edit.
    pub fn quantize_selection(
        &mut self,
        grid: QuantizeGrid,
        collision_policy: KeyCollisionPolicy,
    ) -> Result<bool> {
        let outcome =
            plan_quantize_keys(&self.doc, &self.session.selection, grid, collision_policy)?;
        self.apply_outcome(outcome, "Quantize keys")
    }

    /// Updates interpolation and/or tangent mode on selected curve keys in one undoable edit.
    pub fn set_selection_tangents(
        &mut self,
        interp: Option<Interpolation>,
        tangent_mode: Option<TangentMode>,
        recalc_neighbors: bool,
    ) -> Result<bool> {
        let outcome = plan_set_key_tangents(
            &self.doc,
            &self.session.selection,
            interp,
            tangent_mode,
            recalc_neighbors,
        )?;
        self.apply_outcome(outcome, "Set key tangents")
    }

    /// Inserts or updates breakdown/tween keys across `tracks` at `at_tick` in one undoable edit.
    pub fn breakdown_tween(
        &mut self,
        tracks: &[TrackId],
        at_tick: Tick,
        factor: f64,
        tangent_mode: Option<TangentMode>,
    ) -> Result<bool> {
        let outcome = plan_breakdown_tween(&self.doc, tracks, at_tick, factor, tangent_mode)?;
        self.apply_outcome(outcome, "Breakdown tween")
    }

    /// Bakes a scalar curve track over `options` in one undoable edit.
    pub fn bake_curve(
        &mut self,
        track: TrackId,
        view: ReadView,
        options: BakeOptions,
    ) -> Result<bool> {
        let outcome = plan_bake_curve(&self.doc, track, view, options)?;
        self.apply_outcome(outcome, "Bake curve")
    }

    /// Resamples a scalar curve track over `options` in one undoable edit.
    pub fn resample_curve(
        &mut self,
        track: TrackId,
        view: ReadView,
        options: BakeOptions,
    ) -> Result<bool> {
        let outcome = plan_resample_curve(&self.doc, track, view, options)?;
        self.apply_outcome(outcome, "Resample curve")
    }

    /// Simplifies a scalar curve track (or inclusive tick subrange) in one undoable edit.
    pub fn simplify_curve(
        &mut self,
        track: TrackId,
        bounds: Option<(Tick, Tick)>,
        pinned: &[KeyId],
        options: SimplifyOptions,
    ) -> Result<bool> {
        let outcome = plan_simplify_curve(&self.doc, track, bounds, pinned, options)?;
        self.apply_outcome(outcome, "Simplify curve")
    }

    /// Applies a denoising smooth filter to a scalar curve track in one undoable edit.
    pub fn smooth_curve(
        &mut self,
        track: TrackId,
        bounds: Option<(Tick, Tick)>,
        options: SmoothOptions,
    ) -> Result<bool> {
        let outcome = plan_smooth_curve(&self.doc, track, bounds, options)?;
        self.apply_outcome(outcome, "Smooth curve")
    }

    /// Removes provably redundant interior keys from a scalar curve track in one undoable edit.
    pub fn clean_redundant_keys(
        &mut self,
        track: TrackId,
        bounds: Option<(Tick, Tick)>,
        epsilon: f64,
    ) -> Result<bool> {
        let outcome = plan_clean_redundant_keys(&self.doc, track, bounds, epsilon)?;
        self.apply_outcome(outcome, "Clean redundant keys")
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

    /// Jumps to a retained history position and synchronizes the session after publication.
    pub fn jump_history(
        &mut self,
        expected_head: HistoryHeadId,
        target_position: usize,
    ) -> Result<Vec<ApplyReceipt>> {
        let receipts = self
            .history
            .jump_to(&mut self.doc, expected_head, target_position)?;
        self.sync_session()?;
        Ok(receipts)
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

fn track_move(
    doc: &TimelineDoc,
    track: TrackId,
    parent: Option<TrackId>,
    insert_before: Option<TrackId>,
) -> EditDelta {
    EditDelta::new(
        doc,
        vec![EditOp::MoveTrack {
            track,
            parent,
            insert_before,
        }],
    )
}

/// Canonical document, history, and transport shared by independent timeline panes.
#[derive(Debug)]
pub struct MultiViewHost {
    doc: TimelineDoc,
    history: HistoryStack,
    pub playback: PlaybackController,
}

impl MultiViewHost {
    pub fn new(doc_id: DocId) -> Self {
        Self::from_doc(TimelineDoc::new(doc_id))
    }

    pub fn from_doc(doc: TimelineDoc) -> Self {
        Self {
            doc,
            history: HistoryStack::default(),
            playback: PlaybackController::default(),
        }
    }

    pub const fn doc(&self) -> &TimelineDoc {
        &self.doc
    }

    /// Direct document edits start a new history chain when the next edit is recorded.
    pub fn doc_mut(&mut self) -> &mut TimelineDoc {
        &mut self.doc
    }

    pub const fn history(&self) -> &HistoryStack {
        &self.history
    }

    pub fn create_pane(&self, viewport: Viewport2D) -> TimelinePaneView {
        let mut pane = TimelinePaneView::new(viewport);
        pane.session.playback = self.playback;
        pane
    }

    /// Advances the shared transport. Call once per frame, then refresh the panes.
    pub fn step_playback(&mut self, dt_secs: f64) -> Result<EvalInterval> {
        let dt_ticks =
            TickReal::try_from_f64(dt_secs * self.doc.timebase().ticks_per_second as f64)?;
        Ok(self.playback.step(dt_ticks))
    }

    pub fn apply_edit(&mut self, delta: &EditDelta, label: &str) -> Result<ApplyReceipt> {
        let applied = apply_delta(&mut self.doc, delta)?;
        let receipt = applied.receipt.clone();
        self.history.record(applied, label);
        Ok(receipt)
    }

    pub fn apply_outcome(&mut self, outcome: EditOutcome, label: &str) -> Result<bool> {
        let Some(delta) = outcome.into_delta() else {
            return Ok(false);
        };
        self.apply_edit(&delta, label)?;
        Ok(true)
    }

    /// Accepts the proposal or NLE plan returned by a pane and synchronizes the originating pane.
    /// Other panes observe the new publication the next time they synchronize.
    pub fn apply_input_outcome(
        &mut self,
        pane: &mut TimelinePaneView,
        outcome: &mut InputOutcome,
    ) -> Result<Option<ApplyReceipt>> {
        let receipt =
            pane.session
                .apply_input_outcome(&mut self.doc, &mut self.history, outcome)?;
        pane.session.playback = self.playback;
        Ok(receipt)
    }

    pub fn undo(&mut self) -> Result<Option<ApplyReceipt>> {
        self.history.undo(&mut self.doc)
    }

    pub fn redo(&mut self) -> Result<Option<ApplyReceipt>> {
        self.history.redo(&mut self.doc)
    }

    pub fn jump_history(
        &mut self,
        expected_head: HistoryHeadId,
        target_position: usize,
    ) -> Result<Vec<ApplyReceipt>> {
        self.history
            .jump_to(&mut self.doc, expected_head, target_position)
    }

    pub fn move_track(
        &mut self,
        track: TrackId,
        parent: Option<TrackId>,
        insert_before: Option<TrackId>,
    ) -> Result<ApplyReceipt> {
        self.apply_edit(
            &track_move(&self.doc, track, parent, insert_before),
            "Move track",
        )
    }

    pub fn copy_selection(&self, selection: &SelectionSet) -> Result<KeyClipboard> {
        plan_copy_keys(&self.doc, selection)
    }

    pub fn paste_keys(
        &mut self,
        clipboard: &KeyClipboard,
        options: PasteOptions<'_>,
    ) -> Result<bool> {
        let outcome = plan_paste_keys(&self.doc, clipboard, options)?;
        self.apply_outcome(outcome, "Paste keys")
    }

    pub fn duplicate_selection(
        &mut self,
        selection: &SelectionSet,
        offset: Tick,
        collision_policy: KeyCollisionPolicy,
    ) -> Result<bool> {
        let outcome = plan_duplicate_keys(&self.doc, selection, offset, collision_policy)?;
        self.apply_outcome(outcome, "Duplicate keys")
    }

    pub fn mirror_selection(&mut self, selection: &SelectionSet, axis: MirrorAxis) -> Result<bool> {
        let outcome = plan_mirror_keys(&self.doc, selection, axis)?;
        self.apply_outcome(outcome, "Mirror keys")
    }

    pub fn quantize_selection(
        &mut self,
        selection: &SelectionSet,
        grid: QuantizeGrid,
        collision_policy: KeyCollisionPolicy,
    ) -> Result<bool> {
        let outcome = plan_quantize_keys(&self.doc, selection, grid, collision_policy)?;
        self.apply_outcome(outcome, "Quantize keys")
    }

    pub fn set_selection_tangents(
        &mut self,
        selection: &SelectionSet,
        interp: Option<Interpolation>,
        tangent_mode: Option<TangentMode>,
        recalc_neighbors: bool,
    ) -> Result<bool> {
        let outcome =
            plan_set_key_tangents(&self.doc, selection, interp, tangent_mode, recalc_neighbors)?;
        self.apply_outcome(outcome, "Set key tangents")
    }

    pub fn breakdown_tween(
        &mut self,
        tracks: &[TrackId],
        at_tick: Tick,
        factor: f64,
        tangent_mode: Option<TangentMode>,
    ) -> Result<bool> {
        let outcome = plan_breakdown_tween(&self.doc, tracks, at_tick, factor, tangent_mode)?;
        self.apply_outcome(outcome, "Breakdown tween")
    }

    pub fn bake_curve(
        &mut self,
        track: TrackId,
        view: ReadView,
        options: BakeOptions,
    ) -> Result<bool> {
        let outcome = plan_bake_curve(&self.doc, track, view, options)?;
        self.apply_outcome(outcome, "Bake curve")
    }

    pub fn resample_curve(
        &mut self,
        track: TrackId,
        view: ReadView,
        options: BakeOptions,
    ) -> Result<bool> {
        let outcome = plan_resample_curve(&self.doc, track, view, options)?;
        self.apply_outcome(outcome, "Resample curve")
    }

    pub fn simplify_curve(
        &mut self,
        track: TrackId,
        bounds: Option<(Tick, Tick)>,
        pinned: &[KeyId],
        options: SimplifyOptions,
    ) -> Result<bool> {
        let outcome = plan_simplify_curve(&self.doc, track, bounds, pinned, options)?;
        self.apply_outcome(outcome, "Simplify curve")
    }

    pub fn smooth_curve(
        &mut self,
        track: TrackId,
        bounds: Option<(Tick, Tick)>,
        options: SmoothOptions,
    ) -> Result<bool> {
        let outcome = plan_smooth_curve(&self.doc, track, bounds, options)?;
        self.apply_outcome(outcome, "Smooth curve")
    }

    pub fn clean_redundant_keys(
        &mut self,
        track: TrackId,
        bounds: Option<(Tick, Tick)>,
        epsilon: f64,
    ) -> Result<bool> {
        let outcome = plan_clean_redundant_keys(&self.doc, track, bounds, epsilon)?;
        self.apply_outcome(outcome, "Clean redundant keys")
    }
}

/// Independent session and reusable snapshot for one pane of a [`MultiViewHost`].
#[derive(Debug)]
pub struct TimelinePaneView {
    session: TimelineSession,
    snapshot: TimelineViewSnapshot,
}

impl TimelinePaneView {
    pub fn new(viewport: Viewport2D) -> Self {
        let mut session = TimelineSession::new(SessionId::next(), viewport);
        session.follow_active_preview = true;
        Self {
            session,
            snapshot: TimelineViewSnapshot::default(),
        }
    }

    pub const fn session(&self) -> &TimelineSession {
        &self.session
    }

    pub fn session_mut(&mut self) -> &mut TimelineSession {
        &mut self.session
    }

    pub const fn snapshot(&self) -> &TimelineViewSnapshot {
        &self.snapshot
    }

    pub fn set_track_filter(&mut self, filter: TrackFilter) {
        self.session.track_filter = filter;
    }

    pub fn sync_session(&mut self, host: &mut MultiViewHost) -> Result<()> {
        self.session.sync_document(&mut host.doc)?;
        self.session.playback = host.playback;
        Ok(())
    }

    /// Processes pane input and forwards transport changes such as seeks to the host.
    /// The host publishes any proposed edit with [`MultiViewHost::apply_input_outcome`].
    /// `TickDt` synchronizes the view without advancing its transport.
    pub fn handle_input(
        &mut self,
        host: &mut MultiViewHost,
        input: TimelineInput,
    ) -> PlanResult<InputOutcome> {
        self.session.playback = host.playback;
        if matches!(input, TimelineInput::TickDt(_)) {
            let lease_event = self.session.sync_document(&mut host.doc)?;
            let playing = host.playback.state == PlayState::Playing;
            return Ok(InputOutcome {
                needs_tick: playing,
                needs_redraw: playing || lease_event.is_some(),
                lease_event,
                ..InputOutcome::default()
            });
        }
        let outcome = self.session.handle_input(&mut host.doc, input)?;
        host.playback = self.session.playback;
        Ok(outcome)
    }

    /// Hit-tests against the current document and shared transport.
    pub fn hit_test_point(
        &mut self,
        host: &mut MultiViewHost,
        point_px: (f32, f32),
    ) -> Result<HitTarget> {
        self.sync_session(host)?;
        self.session.hit_test_point(&host.doc, point_px)
    }

    /// Synchronizes with the host and rebuilds the pane's reusable projection.
    pub fn rebuild_snapshot(&mut self, host: &mut MultiViewHost) -> Result<&TimelineViewSnapshot> {
        self.sync_session(host)?;
        build_view_snapshot(
            &mut host.doc,
            self.session.read_view(),
            &self.session.viewport,
            &self.session.overlay_input(),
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
    fn controlled_panes_share_one_playback_and_follow_live_curve_commits() {
        use crate::interaction::{PlayState, TimelineKey};

        let (ws, track) = make_workspace();
        let viewport = ws.session.viewport;
        let mut host = MultiViewHost::from_doc(ws.doc);
        let mut first = host.create_pane(viewport);
        let mut second = host.create_pane(viewport);
        assert_ne!(first.session().id(), second.session().id());
        for pane in [&mut first, &mut second] {
            pane.session_mut().snap_config.enabled_time = false;
            pane.session_mut().snap_config.enabled_value = false;
        }

        let modifiers = Modifiers::default();
        first
            .handle_input(
                &mut host,
                TimelineInput::KeyDown {
                    key: TimelineKey::Space,
                    modifiers,
                },
            )
            .unwrap();
        assert_eq!(host.playback.state, PlayState::Playing);
        let dt = TickReal::from_tick(Tick(FLICKS_PER_SECOND / 2));
        let interval = host.step_playback(0.5).unwrap();
        assert_eq!((interval.start, interval.delta), (TickReal::ZERO, dt));
        for pane in [&mut first, &mut second] {
            let outcome = pane
                .handle_input(&mut host, TimelineInput::TickDt(dt))
                .unwrap();
            assert!(outcome.playback_interval.is_none());
            assert_eq!(pane.session().playback.playhead, dt);
            let snapshot = pane.rebuild_snapshot(&mut host).unwrap();
            assert!((snapshot.playhead_x_px - 100.0).abs() < 0.001);
        }
        assert_eq!(host.playback.playhead, dt);

        let start = first.snapshot().dopesheet_keys[0];
        let pointer_px = (start.x_px + 100.0, start.row_y_px);
        first
            .handle_input(
                &mut host,
                TimelineInput::PointerDown {
                    button: PointerButton::Primary,
                    pointer_px: (start.x_px, start.row_y_px),
                    modifiers,
                },
            )
            .unwrap();
        first
            .handle_input(
                &mut host,
                TimelineInput::PointerMove {
                    pointer_px,
                    modifiers,
                },
            )
            .unwrap();
        let a = first.rebuild_snapshot(&mut host).unwrap();
        let b = second.rebuild_snapshot(&mut host).unwrap();
        assert_eq!(a.identity, b.identity);
        let preview_tick = a.dopesheet_keys[0].tick;
        assert_eq!(preview_tick, Tick(FLICKS_PER_SECOND * 3 / 2));
        assert_eq!(b.dopesheet_keys[0].tick, preview_tick);
        assert!(a.dopesheet_keys[0].selected);
        assert!(!b.dopesheet_keys[0].selected);
        assert_eq!(
            host.doc().curve_track(track).unwrap().times()[0],
            start.tick
        );

        let mut outcome = first
            .handle_input(
                &mut host,
                TimelineInput::PointerUp {
                    button: PointerButton::Primary,
                    pointer_px,
                    modifiers,
                },
            )
            .unwrap();
        assert!(outcome.commit_proposal.is_some());
        assert_eq!(host.history().current_position(), 0);
        let receipt = host
            .apply_input_outcome(&mut first, &mut outcome)
            .unwrap()
            .unwrap();
        assert_eq!(host.history().current_position(), 1);
        assert_eq!(
            host.doc().curve_track(track).unwrap().times()[0],
            preview_tick
        );
        let b = second.rebuild_snapshot(&mut host).unwrap();
        let identity = b.identity.unwrap();
        assert_eq!(identity.history_head, receipt.new_head);
        assert_eq!(identity.read_view, ReadView::Committed);
        assert_eq!(b.dopesheet_keys[0].tick, preview_tick);
        assert_eq!(host.playback.playhead, dt);
        host.jump_history(receipt.new_head, 0).unwrap();
        assert_eq!(
            second.rebuild_snapshot(&mut host).unwrap().dopesheet_keys[0].tick,
            start.tick
        );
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
        use crate::model::{Clip, ClipLoopMode, ClipTrack, Marker, MarkerTrack};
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
        let mut spanning_clip = Clip::new(
            TickRange::try_new(Tick(0), Tick(600)).unwrap(),
            Tick(1040),
            FrameRate::FPS_24,
            PayloadId(3),
        )
        .unwrap();
        spanning_clip.available_range = Some(TickRange::try_new(Tick(1000), Tick(200)).unwrap());
        spanning_clip.warp_phase_offset = Tick(10);
        spanning_clip.loop_mode = ClipLoopMode::PingPong;
        let spanning = doc.add_clip(track_span, spanning_clip).unwrap();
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
        let original = ws
            .snapshot()
            .clips
            .iter()
            .find(|c| c.clip_id == spanning)
            .unwrap();
        let source_before = ws.snapshot().clip_media_segments(original).to_vec();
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
        let right = *span_bars.iter().find(|c| c.clip_id != spanning).unwrap();
        let right_id = right.clip_id;
        assert!(ws.doc().clip(right_id).is_none());
        let point = (
            f32::midpoint(right.x0, right.x1),
            right.row_y + right.height * 0.5,
        );
        assert_eq!(
            ws.session().hit_test_point(ws.doc(), point).unwrap(),
            HitTarget::ClipBody {
                track: track_span,
                clip: right_id
            }
        );
        assert_eq!(
            (right.payload, right.loop_mode),
            (PayloadId(3), ClipLoopMode::PingPong)
        );
        let live_media = ws.snapshot().clip_media_segments(right).to_vec();
        let left = span_bars.iter().find(|c| c.clip_id == spanning).unwrap();
        let left_media = ws.snapshot().clip_media_segments(left);
        assert_eq!(left_media[0].source_end_tick, Tick(1150).into());
        let mut expected = source_before;
        expected[0].x0 = 100.0;
        expected[0].source_start_tick = Tick(1150).into();
        for segment in &mut expected {
            segment.x0 += 100.0;
            segment.x1 += 100.0;
        }
        assert_eq!(live_media, expected);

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

        ws.handle_input(TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px: (start_px.0 + 100.0, start_px.1),
            modifiers: alt,
        })
        .unwrap();
        assert_eq!(
            ws.doc().clip(right_id).unwrap().warp_phase_offset,
            Tick(110)
        );
        ws.rebuild_snapshot().unwrap();
        let right = ws
            .snapshot()
            .clips
            .iter()
            .find(|c| c.clip_id == right_id)
            .unwrap();
        assert_eq!(ws.snapshot().clip_media_segments(right), live_media);
    }

    #[test]
    fn workspace_authoring_helpers_round_trip_and_preserve_redo_on_no_change() {
        use crate::curve::{BakeOptions, BakeStep, SimplifyOptions};
        use crate::interaction::{MirrorAxis, PasteOptions, PasteTimeMode, QuantizeGrid};
        use crate::model::preview::{KeyCollisionPolicy, ReadView};

        let (mut ws, track) = make_workspace();
        // Bake at 1/2 second steps across [1s, 3s] -> 5 keys.
        let baked = ws
            .bake_curve(
                track,
                ReadView::Committed,
                BakeOptions::new(BakeStep::FixedTickStep(Tick(FLICKS_PER_SECOND / 2))),
            )
            .unwrap();
        assert!(baked);
        assert_eq!(ws.doc().curve_track(track).unwrap().times().len(), 5);

        // Simplify straight line back down to 2 keys.
        let simplified = ws
            .simplify_curve(
                track,
                None,
                &[],
                SimplifyOptions {
                    max_error: 1e-6,
                    ..SimplifyOptions::default()
                },
            )
            .unwrap();
        assert!(simplified);
        assert_eq!(ws.doc().curve_track(track).unwrap().times().len(), 2);

        // Breakdown insert at midpoint (2s) with 0.75 bias -> 3 keys.
        assert!(
            ws.breakdown_tween(&[track], Tick(2 * FLICKS_PER_SECOND), 0.75, None)
                .unwrap()
        );
        assert_eq!(ws.doc().curve_track(track).unwrap().times().len(), 3);

        // Undo breakdown, then run a no-op quantize (all keys already on 1s grid):
        // Redo MUST stay intact!
        ws.undo().unwrap();
        assert!(ws.can_redo());
        let head_before = ws.doc().history_head();
        let all_keys: alloc::vec::Vec<_> = ws
            .doc()
            .curve_track(track)
            .unwrap()
            .dense_to_key()
            .iter()
            .map(|&k| (track, k))
            .collect();
        ws.session_mut().selection.keys = all_keys;
        let changed = ws
            .quantize_selection(
                QuantizeGrid::TickStep(Tick(FLICKS_PER_SECOND)),
                KeyCollisionPolicy::OverwriteExisting,
            )
            .unwrap();
        assert!(!changed);
        assert_eq!(ws.doc().history_head(), head_before);
        assert!(ws.can_redo());

        // Redo restores the 3-key breakdown state cleanly.
        ws.redo().unwrap();
        assert_eq!(ws.doc().curve_track(track).unwrap().times().len(), 3);

        // Copy, paste shifted by +5s, then mirror in value across 0.0.
        let clip = ws.copy_selection().unwrap();
        assert!(
            ws.paste_keys(
                &clip,
                PasteOptions {
                    time_mode: PasteTimeMode::Offset(Tick(5 * FLICKS_PER_SECOND)),
                    ..PasteOptions::default()
                },
            )
            .unwrap()
        );
        assert_eq!(ws.doc().curve_track(track).unwrap().times().len(), 5);
        assert!(ws.mirror_selection(MirrorAxis::Value(0.0)).unwrap());
    }
}
