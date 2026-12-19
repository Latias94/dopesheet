//! A view's complete input state. The host can own publication and history.

use super::{
    ArrowStepMode, EditCapabilities as Caps, InteractionProfile, SnapScope, TimelineCommand,
};
use crate::view::PaneRows;
use alloc::{vec, vec::Vec};
use core::cell::{Cell, RefCell};

use crate::curve::TangentMode;
use crate::error::{CoreError, Result};
use crate::id::{ClipId, DocumentStamp, KeyId, LeaseId, MarkerId, SessionId, TrackId};
use crate::model::preview::{CommitProposal, EPHEMERAL_KEY, KeyCollisionPolicy, ReadView};
use crate::model::{TimelineDoc, TrackKind};
use crate::nle::{
    EditFeasibility, EditPlan, PlanResult, RippleOptions, RipplePreviewMode, TrimEdge,
};
use crate::time::{Tick, TickRange, TickReal};
use crate::transaction::{
    ApplyReceipt, EditDelta, EditOp, HistoryStack, apply_delta, delta_from_commit_proposal,
};
use crate::view::{
    RetimeCageBounds, RippleGhostClip, SelectionRectPx, SnapGuide, TrackVisibility,
    ViewOverlayInput, Viewport2D,
};

pub use crate::view::TrackFilter;

use super::clip_gesture::{ClipAction, ClipDrag};
use super::curve_gesture::{CurveAction, CurveDrag, CurveStart, PreparedCurveDrag};
use super::geometry::{
    Geometry, Point, editable, in_pane, round_tick, rounded_delta, selection_rect, shifted_time,
};
use super::hit::{CageHandle, ClipEdge, HitRadii, HitTarget, HitTest};
use super::input::{
    CursorHint, InputOutcome, LeaseEvent, Modifiers, PointerButton, TimelineInput, TimelineKey,
};
use super::input::{
    EditPolicy, FrameKeyBehavior, GestureCancellation, GestureKind, ShiftClickBehavior,
};
use super::playback::{PlayState, PlaybackController};
use super::selection::{Marquee, SelectionIntent, SelectionScope, SelectionSet};
pub(crate) mod state;
use super::snap::{SnapConfig, SnapContext, SnapEngine, SnapExclusions};
use super::soft_select::SoftSelectionConfig;
pub use state::Tracked;
use state::{BeforeInput, CageDependencies, Observed};

/// Independent interaction state for one view. The host assigns a unique session ID and
/// passes the same document on each call. All positions are local to the timeline canvas.
#[derive(Debug)]
pub struct TimelineSession {
    id: SessionId,
    pub viewport: Viewport2D,
    pub playback: PlaybackController,
    pub selection: Tracked<SelectionSet>,
    pub collapsed_tracks: Tracked<Vec<TrackId>>,
    pub track_filter: Tracked<TrackFilter>,
    pub snap_config: SnapConfig,
    pub hit_radii: HitRadii,
    pub ripple_options: RippleOptions,
    /// Additional clip or marker tracks that participate in a ripple drag.
    pub ripple_tracks: Tracked<Vec<TrackId>>,
    checked_ripple_tracks: u64,
    pub key_collision_policy: KeyCollisionPolicy,
    pub soft_selection: SoftSelectionConfig,
    pub retime_cage_enabled: bool,
    pub follow_active_preview: bool,
    pub shift_click_behavior: ShiftClickBehavior,
    pub frame_key_behavior: FrameKeyBehavior,
    /// Input bindings and gesture policy, including the distance before preview activation.
    pub profile: InteractionProfile,
    capabilities: Caps,
    remembered_loop: Option<TickRange>,
    rows: RefCell<PaneRows>,
    runtime_token: u64,
    gesture_token: u64,
    observed: Observed,
    cage_dependencies: Cell<Option<CageDependencies>>,
    cage_logical: RefCell<LogicalCage>,
    cage_screen: Cell<Option<crate::view::Viewport2D>>,
    binding: Option<DocumentStamp>,
    gesture: Option<Gesture>,
    snap: SnapEngine,
    guide: Option<SnapGuide>,
    selection_rect: Option<SelectionRectPx>,
    cage: Cell<Option<RetimeCageBounds>>,
    hovered_key: Option<(TrackId, KeyId)>,
    hovered_clip: Option<ClipId>,
    last_pointer: Option<Point>,
    last_modifiers: Modifiers,
}

#[derive(Debug, Default)]
struct LogicalCage {
    keys: Vec<(TrackId, KeyId)>,
    values: Vec<(TrackId, f64, f64)>,
    times: Option<(Tick, Tick)>,
}

#[derive(Debug)]
struct PendingDrag {
    stamp: crate::PublicationStamp,
    view: ReadView,
    preview: Option<crate::PreviewStamp>,
    selection: u64,
    capabilities: Caps,
    origin: Point,
    focus: TrackId,
    action: CurveAction,
    keys: Vec<(TrackId, KeyId)>,
}

#[derive(Debug)]
enum Gesture {
    Pending(PendingDrag),
    Scrub,
    Pan,
    Marquee(Marquee),
    Curve(CurveDrag),
    Breakdown {
        lease: LeaseId,
        changed: bool,
    },
    Clip {
        drag: ClipDrag,
        origin: Point,
        cursor: CursorHint,
    },
}

impl TimelineSession {
    pub fn new(id: SessionId, viewport: Viewport2D) -> Self {
        let session = Self {
            id,
            viewport,
            playback: PlaybackController::default(),
            selection: Tracked::default(),
            collapsed_tracks: Tracked::default(),
            track_filter: Tracked::default(),
            snap_config: SnapConfig::default(),
            hit_radii: HitRadii::default(),
            ripple_options: RippleOptions::default(),
            ripple_tracks: Tracked::default(),
            checked_ripple_tracks: 0,
            key_collision_policy: KeyCollisionPolicy::default(),
            soft_selection: SoftSelectionConfig::default(),
            retime_cage_enabled: false,
            follow_active_preview: false,
            shift_click_behavior: ShiftClickBehavior::default(),
            frame_key_behavior: FrameKeyBehavior::default(),
            profile: InteractionProfile::default(),
            capabilities: Caps::full(),
            remembered_loop: None,
            rows: RefCell::default(),
            runtime_token: state::token(),
            gesture_token: 0,
            observed: Observed::default(),
            cage_dependencies: Cell::new(None),
            cage_logical: RefCell::default(),
            cage_screen: Cell::new(None),
            binding: None,
            gesture: None,
            snap: SnapEngine::new(),
            guide: None,
            selection_rect: None,
            cage: Cell::new(None),
            hovered_key: None,
            hovered_clip: None,
            last_pointer: None,
            last_modifiers: Modifiers::default(),
        };
        session.revisions();
        session
    }

    pub const fn id(&self) -> SessionId {
        self.id
    }

    pub fn edit_policy(&self) -> EditPolicy {
        if self.capabilities.intersects(
            Caps::KEY_EDIT
                | Caps::TANGENT_EDIT
                | Caps::CLIP_EDIT
                | Caps::MARKER_EDIT
                | Caps::HIERARCHY
                | Caps::TRACK_PROPERTIES
                | Caps::HISTORY
                | Caps::CLIPBOARD,
        ) {
            EditPolicy::Editable
        } else {
            EditPolicy::ReadOnly
        }
    }

    pub fn edit_capabilities(&self) -> Caps {
        self.capabilities
    }

    pub fn set_edit_capabilities(
        &mut self,
        doc: &mut TimelineDoc,
        capabilities: Caps,
    ) -> Result<GestureCancellation> {
        self.check_document(doc)?;
        let mut result = GestureCancellation::default();
        if self.capabilities != capabilities
            && (self.has_active_mutation()
                || (matches!(self.gesture, Some(Gesture::Marquee(_)))
                    && !capabilities.contains(Caps::SELECTION))
                || (matches!(self.gesture, Some(Gesture::Scrub))
                    && !capabilities.contains(Caps::TRANSPORT)))
        {
            result = self.cancel_gesture(doc)?;
        }
        self.capabilities = capabilities;
        Ok(result)
    }

    pub fn loop_selection(&self) -> Option<TickRange> {
        self.loop_range().or(self.remembered_loop)
    }
    pub fn loop_enabled(&self) -> bool {
        self.loop_range().is_some()
    }
    pub fn loop_range(&self) -> Option<TickRange> {
        self.playback.loop_mode.range()
    }
    pub fn set_loop_range(&mut self, range: Option<TickRange>) {
        self.remembered_loop = range.or_else(|| self.loop_selection());
        self.playback.set_loop_range(range);
    }
    /// Edit the remembered range independently of playback looping.
    pub fn set_loop_selection(&mut self, range: Option<TickRange>) {
        self.remembered_loop = range;
        if self.loop_enabled() {
            self.playback.set_loop_range(range);
        }
    }
    pub fn set_loop_enabled(&mut self, enabled: bool) {
        self.remembered_loop = self.loop_selection();
        self.playback
            .set_loop_range(self.remembered_loop.filter(|_| enabled));
    }

    /// Switching to read-only preserves navigation and selection gestures. Only a
    /// local mutation gesture is cancelled, even when a peer owns the preview.
    pub fn set_edit_policy(
        &mut self,
        doc: &mut TimelineDoc,
        policy: EditPolicy,
    ) -> Result<GestureCancellation> {
        self.set_edit_capabilities(doc, policy.into())
    }

    pub fn active_gesture(&self) -> Option<GestureKind> {
        Some(match self.gesture.as_ref()? {
            Gesture::Scrub => GestureKind::Scrub,
            Gesture::Pan => GestureKind::Pan,
            Gesture::Marquee(_) => GestureKind::Marquee,
            Gesture::Breakdown { .. } => GestureKind::Breakdown,
            Gesture::Pending(pending) => match pending.action {
                CurveAction::Move { .. } => GestureKind::MoveKeys,
                CurveAction::Tangent { .. } => GestureKind::Tangent,
                CurveAction::Cage { .. } => GestureKind::RetimeCage,
            },
            Gesture::Curve(drag) => match drag.action {
                CurveAction::Move { .. } => GestureKind::MoveKeys,
                CurveAction::Tangent { .. } => GestureKind::Tangent,
                CurveAction::Cage { .. } => GestureKind::RetimeCage,
            },
            Gesture::Clip { drag, .. } => match drag.action {
                ClipAction::Move(_) => GestureKind::MoveClips,
                ClipAction::Trim(..) => GestureKind::Trim,
                ClipAction::Roll { .. } => GestureKind::Roll,
                ClipAction::Ripple { .. } => GestureKind::Ripple,
            },
        })
    }

    pub fn has_active_mutation(&self) -> bool {
        matches!(
            self.gesture,
            Some(
                Gesture::Pending(_)
                    | Gesture::Curve(_)
                    | Gesture::Clip { .. }
                    | Gesture::Breakdown { .. }
            )
        )
    }

    pub fn captured_button(&self) -> Option<PointerButton> {
        match self.gesture {
            Some(Gesture::Pan) => Some(PointerButton::Middle),
            None | Some(Gesture::Breakdown { .. }) => None,
            _ => Some(PointerButton::Primary),
        }
    }

    fn intent(&self, modifiers: Modifiers) -> SelectionIntent {
        if modifiers.toggle()
            || (modifiers.shift && self.shift_click_behavior == ShiftClickBehavior::Toggle)
        {
            SelectionIntent::Toggle
        } else if modifiers.shift {
            SelectionIntent::Extend
        } else {
            SelectionIntent::Replace
        }
    }

    fn choose(&mut self, picked: SelectionSet, intent: SelectionIntent) {
        self.selection.update(|set| set.choose(picked, intent));
    }

    fn require_editable(&self) -> Result<()> {
        if !self.capabilities.contains(Caps::KEY_EDIT) {
            return Err(CoreError::EditRejected("read-only session"));
        }
        Ok(())
    }

    /// Call [`Self::sync_document`] after an external document edit before building a snapshot.
    pub fn read_view(&self) -> ReadView {
        if let Some(lease) = self.gesture.as_ref().and_then(Gesture::lease) {
            ReadView::Preview(lease)
        } else if self.follow_active_preview {
            ReadView::ActivePreview
        } else {
            ReadView::Committed
        }
    }

    /// Begins an explicit slider gesture, capturing the surrounding keys at `at_tick`.
    /// Call [`Self::update_breakdown_scrub`] to produce the first preview.
    pub fn begin_breakdown_scrub(
        &mut self,
        doc: &mut TimelineDoc,
        tracks: &[TrackId],
        at_tick: Tick,
        tangent_mode: Option<TangentMode>,
    ) -> Result<LeaseId> {
        self.require_editable()?;
        self.sync_document(doc)?;
        if self.gesture.is_some() {
            return Err(CoreError::EditRejected(
                "session already has an active gesture",
            ));
        }
        for &track in tracks {
            doc.ensure_track_editable(track)?;
        }
        let lease = doc.begin_breakdown_lease(self.id, tracks, at_tick, tangent_mode)?;
        self.gesture = Some(Gesture::Breakdown {
            lease,
            changed: false,
        });
        Ok(lease)
    }

    /// Updates the scrub from its Begin values. Returns whether the preview differs from
    /// the committed curves. Values outside the slider's endpoints overshoot the blend.
    pub fn update_breakdown_scrub(&mut self, doc: &mut TimelineDoc, factor: f64) -> Result<bool> {
        self.check_document(doc)?;
        let Some(Gesture::Breakdown { lease, changed }) = &mut self.gesture else {
            return Err(CoreError::EditRejected("no active breakdown scrub"));
        };
        match doc.update_lease_breakdown(*lease, factor) {
            Ok(next) => {
                *changed = next;
                self.refresh_cage(doc);
                Ok(next)
            }
            Err(error) => self.breakdown_error(doc, error),
        }
    }

    /// Ends the scrub and returns a proposal for the host to publish in one transaction.
    /// An unchanged scrub returns `None`. [`Self::commit_and_apply_uncontrolled`] also
    /// supports scrubs when the session should publish directly into a history stack.
    pub fn commit_breakdown_scrub(
        &mut self,
        doc: &mut TimelineDoc,
    ) -> Result<Option<CommitProposal>> {
        self.check_document(doc)?;
        let Some(Gesture::Breakdown { lease, changed }) = self.gesture else {
            return Ok(None);
        };
        let proposal = match finish_breakdown(doc, lease, changed) {
            Ok(proposal) => proposal,
            Err(error) => return self.breakdown_error(doc, error),
        };
        self.gesture = None;
        self.clear_drag_overlays();
        self.refresh_cage(doc);
        Ok(proposal)
    }

    /// Cancels an explicit scrub and releases its preview keys. Returns whether the lease
    /// was still active when cancelled.
    pub fn cancel_breakdown_scrub(&mut self, doc: &mut TimelineDoc) -> Result<bool> {
        self.check_document(doc)?;
        let Some(Gesture::Breakdown { lease, .. }) = self.gesture else {
            return Ok(false);
        };
        let cancelled = doc.cancel_lease(lease)?;
        self.gesture = None;
        self.clear_drag_overlays();
        self.refresh_cage(doc);
        Ok(cancelled)
    }

    fn breakdown_error<T>(&mut self, doc: &mut TimelineDoc, error: CoreError) -> Result<T> {
        if matches!(error, CoreError::InvalidLease { .. }) {
            self.sync_document(doc)?;
        }
        Err(error)
    }

    pub fn overlay_input(&self) -> ViewOverlayInput<'_> {
        let (
            ripple_ghosts,
            live_reflow_clips,
            live_reflow_clip_data,
            live_reflow_markers,
            extremum_lock,
            track_extremum_locks,
        ) = match &self.gesture {
            Some(Gesture::Curve(drag)) => (
                &[][..],
                &[][..],
                &[][..],
                &[][..],
                drag.extremum_lock,
                drag.track_extremum_locks.as_slice(),
            ),
            Some(Gesture::Clip { drag, .. }) if drag.mode == RipplePreviewMode::GhostOverlay => (
                drag.placements.as_slice(),
                &[][..],
                &[][..],
                &[][..],
                None,
                &[][..],
            ),
            Some(Gesture::Clip { drag, .. }) if drag.mode == RipplePreviewMode::LiveReflow => (
                &[][..],
                drag.placements.as_slice(),
                drag.clip_data.as_slice(),
                drag.marker_placements.as_slice(),
                None,
                &[][..],
            ),
            _ => (&[][..], &[][..], &[][..], &[][..], None, &[][..]),
        };
        ViewOverlayInput {
            collapsed_tracks: &self.collapsed_tracks,
            track_filter: Some(&self.track_filter),
            track_filter_selection: match &self.gesture {
                Some(Gesture::Marquee(marquee)) if self.track_filter.selected_only => {
                    Some(&marquee.baseline)
                }
                _ => None,
            },
            selected_tracks: &self.selection.tracks,
            selected_keys: &self.selection.keys,
            selected_clips: &self.selection.clips,
            selected_markers: &self.selection.markers,
            hovered_key: self.hovered_key,
            hovered_clip: self.hovered_clip,
            playhead: self.playback.playhead,
            loop_range: self.playback.loop_mode.range(),
            snap_guides: self.guide.as_slice(),
            selection_rect: self.selection_rect,
            retime_cage: self.cage.get(),
            ripple_ghosts,
            live_reflow_clips,
            live_reflow_clip_data,
            live_reflow_markers,
            extremum_lock,
            track_extremum_locks,
        }
    }

    /// In live reflow, the renderer substitutes these ranges for committed placements and
    /// draws new split fragments by ID. An empty slice means the Begin layout is in effect.
    pub fn live_reflow_clips(&self) -> &[RippleGhostClip] {
        if let Some(Gesture::Clip { drag, .. }) = &self.gesture
            && drag.mode == RipplePreviewMode::LiveReflow
        {
            &drag.placements
        } else {
            &[]
        }
    }

    pub fn live_reflow_markers(&self) -> &[(MarkerId, TickRange)] {
        if let Some(Gesture::Clip { drag, .. }) = &self.gesture
            && drag.mode == RipplePreviewMode::LiveReflow
        {
            &drag.marker_placements
        } else {
            &[]
        }
    }

    pub fn clip_feasibility(&self) -> Option<EditFeasibility> {
        if let Some(Gesture::Clip { drag, .. }) = &self.gesture {
            Some(drag.feasibility)
        } else {
            None
        }
    }

    pub fn hit_test(&self, doc: &TimelineDoc, pointer_px: Point) -> HitTarget {
        self.refresh_cage(doc);
        self.oracle(doc, true).hit_test(pointer_px)
    }

    /// Resolves a canvas-local point using this pane's current projection and hit radii.
    /// Synchronize the session with the document after external edits before calling this method.
    pub fn hit_test_point(&self, doc: &TimelineDoc, point_px: (f32, f32)) -> Result<HitTarget> {
        self.check_document(doc)?;
        self.viewport.validate_for_projection()?;
        if let ReadView::Preview(lease) = self.read_view() {
            doc.validate_lease(lease)?;
        }
        Ok(self.hit_test(doc, point_px))
    }

    fn oracle<'a>(&'a self, doc: &'a TimelineDoc, cage: bool) -> HitTest<'a> {
        let mut overlay = self.overlay_input();
        // A noninteractive cage must not intercept keys or empty-space marquee starts.
        if !cage || !self.capabilities.contains(Caps::KEY_EDIT) {
            overlay.retime_cage = None;
        }
        let mut oracle = HitTest::new(doc, &self.viewport, self.read_view(), overlay);
        self.refresh_rows(doc);
        oracle.rows = Some(&self.rows);
        oracle.playhead_hit_mode = self.profile.playhead_hit_mode;
        oracle.radii = self.hit_radii;
        oracle
    }

    fn refresh_rows(&self, doc: &TimelineDoc) {
        let data = if self.track_filter.animated_only || self.track_filter.selected_only {
            doc.revisions().data
        } else {
            0
        };
        let source = (data, self.row_versions());
        let current = self.rows.borrow();
        if !current.topology.is_current(doc) || current.source != Some(source) {
            drop(current);
            let mut rows = self.rows.borrow_mut();
            rows.rebuild(doc, &self.overlay_input());
            rows.source = Some(source);
        }
    }
    pub(crate) fn indexed_rows(&self, doc: &TimelineDoc) -> core::cell::Ref<'_, PaneRows> {
        self.refresh_rows(doc);
        self.rows.borrow()
    }

    fn geometry<'a>(&'a self, doc: &'a TimelineDoc) -> Geometry<'a> {
        self.refresh_rows(doc);
        Geometry {
            doc,
            viewport: &self.viewport,
            view: self.read_view(),
            visibility: TrackVisibility {
                raw: self.overlay_input().track_visibility(),
                cache: Some(&self.rows),
            },
        }
    }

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
        let cancelled = if changed || lost_lease {
            self.cancel_if_active(doc)?
        } else {
            None
        };
        if changed {
            self.hovered_key = None;
            self.hovered_clip = None;
            self.binding = Some(stamp);
            self.selection.update(|set| set.prune_stale(doc));
            self.collapsed_tracks.update(|tracks| {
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

    /// Cancels a local gesture. An invalidated lease cancellation is a document no-op.
    pub fn cancel_if_active(&mut self, doc: &mut TimelineDoc) -> Result<Option<LeaseEvent>> {
        Ok(self.cancel_gesture(doc)?.lease_event)
    }

    /// Returns the interrupted gesture even when it had no lease. Cancelling a
    /// marquee restores its still-live baseline, including primary selection.
    pub fn cancel_gesture(&mut self, doc: &mut TimelineDoc) -> Result<GestureCancellation> {
        self.cancel_local(doc, true)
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
        if let Some(Gesture::Marquee(mut marquee)) = self.gesture.take() {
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
        self.clear_drag_overlays();
        if prune {
            self.refresh_cage(doc);
        }
        Ok(GestureCancellation {
            gesture,
            lease_event: event,
            selection_changed,
        })
    }

    /// Handles input in controlled mode. The host publishes proposals and plans through
    /// the transaction layer. Alt starts a ripple or cage skew; Shift on a clip edge rolls.
    pub fn handle_input(
        &mut self,
        doc: &mut TimelineDoc,
        input: TimelineInput,
    ) -> PlanResult<InputOutcome> {
        let before = BeforeInput::capture(self, doc);
        let was_active = self.gesture.is_some();
        let lease_event = self.sync_document(doc)?;
        let cancelled = was_active && self.gesture.is_none();
        let mut outcome = InputOutcome {
            lease_event,
            needs_redraw: cancelled,
            ..InputOutcome::default()
        };
        match input {
            TimelineInput::WindowBlur
            | TimelineInput::KeyDown {
                key: TimelineKey::Escape,
                ..
            } => {
                if outcome.lease_event.is_none() {
                    outcome.lease_event = self.cancel_if_active(doc)?;
                }
                outcome.consumed = was_active;
                outcome.needs_redraw |=
                    was_active || self.hovered_key.is_some() || self.hovered_clip.is_some();
                self.hovered_key = None;
                self.hovered_clip = None;
            }
            TimelineInput::TickDt(dt)
                if self.capabilities.contains(Caps::TRANSPORT)
                    && self.playback.state == PlayState::Playing =>
            {
                outcome.playback_interval = Some(self.playback.step(dt));
                outcome.needs_redraw = true;
            }
            TimelineInput::PointerDown {
                button,
                pointer_px,
                modifiers,
            } if self.gesture.is_none() && !cancelled => {
                self.pointer_down(doc, button, pointer_px, modifiers, &mut outcome)?;
            }
            TimelineInput::PointerMove {
                pointer_px,
                modifiers,
            } if finite_point(pointer_px) => {
                self.pointer_move(doc, pointer_px, modifiers, &mut outcome)?;
            }
            TimelineInput::PointerUp {
                button,
                pointer_px,
                modifiers,
            } if self.captured_button() == Some(button) => {
                if finite_point(pointer_px)
                    && (Some(pointer_px) != self.last_pointer || modifiers != self.last_modifiers)
                    && let Err(err) = self.pointer_move(doc, pointer_px, modifiers, &mut outcome)
                {
                    self.cancel_if_active(doc)?;
                    return Err(err.into());
                }
                self.finish(doc, &mut outcome)?;
            }
            TimelineInput::Wheel {
                delta_x,
                delta_y,
                pointer_px,
                modifiers,
            } if self.gesture.is_none() && self.contains(pointer_px) => {
                self.wheel(doc, (delta_x, delta_y), pointer_px, modifiers)?;
                outcome.consumed = true;
                outcome.needs_redraw = true;
            }
            TimelineInput::KeyDown { key, modifiers } if self.gesture.is_none() => {
                self.key_down(doc, key, modifiers, &mut outcome)?;
            }
            _ => {}
        }
        self.refresh_cage(doc);
        before.finish(self, doc, &mut outcome);
        outcome.needs_tick = self.playback.state == PlayState::Playing;
        Ok(outcome)
    }

    /// Handles input and publishes any resulting transaction once through the supplied history.
    pub fn handle_input_uncontrolled(
        &mut self,
        doc: &mut TimelineDoc,
        history: &mut HistoryStack,
        input: TimelineInput,
    ) -> PlanResult<InputOutcome> {
        self.dispatch_with_receipt(doc, history, input)
            .map(|(outcome, _)| outcome)
    }

    /// Publish pointer releases directly from the lease while the last Live stamp is valid.
    pub fn dispatch_with_receipt(
        &mut self,
        doc: &mut TimelineDoc,
        history: &mut HistoryStack,
        input: TimelineInput,
    ) -> PlanResult<(InputOutcome, Option<ApplyReceipt>)> {
        if let TimelineInput::PointerUp {
            button: PointerButton::Primary,
            pointer_px,
            modifiers,
        } = input
            && matches!(self.gesture, Some(Gesture::Curve(_) | Gesture::Pending(_)))
        {
            let before = BeforeInput::capture(self, doc);
            let mut out = InputOutcome {
                lease_event: self.sync_document(doc)?,
                ..Default::default()
            };
            if self.gesture.is_some() {
                if finite_point(pointer_px)
                    && (Some(pointer_px) != self.last_pointer || modifiers != self.last_modifiers)
                    && let Err(err) = self.pointer_move(doc, pointer_px, modifiers, &mut out)
                {
                    self.cancel_if_active(doc)?;
                    return Err(err.into());
                }
                let lease = self.gesture.as_ref().and_then(Gesture::lease);
                let receipt = self.commit_and_apply_uncontrolled(doc, history)?;
                out.consumed = true;
                out.needs_redraw = true;
                out.needs_tick = self.playback.state == PlayState::Playing;
                out.lease_event = lease.map(|id| {
                    if receipt.is_some() {
                        LeaseEvent::ProposedCommit(id)
                    } else {
                        LeaseEvent::Cancelled(id)
                    }
                });
                before.finish(self, doc, &mut out);
                return Ok((out, receipt));
            }
            before.finish(self, doc, &mut out);
            return Ok((out, None));
        }
        let mut outcome = self.handle_input(doc, input)?;
        let receipt = self.apply_input_outcome(doc, history, &mut outcome)?;
        Ok((outcome, receipt))
    }

    /// Commits an in-progress gesture at its last live position and records one history entry.
    pub fn commit_and_apply_uncontrolled(
        &mut self,
        doc: &mut TimelineDoc,
        history: &mut HistoryStack,
    ) -> PlanResult<Option<ApplyReceipt>> {
        self.sync_document(doc)?;
        if let Some(Gesture::Curve(drag)) = &self.gesture {
            let lease = drag.lease;
            let publish = (|| -> Result<_> {
                history.validate(doc)?;
                let Some(edit) = doc.prepare_lease(lease)?.into_inner() else {
                    return Ok(None);
                };
                if !self.capabilities.allows_delta(doc, edit.delta()) {
                    return Err(CoreError::EditRejected("read-only session"));
                }
                Ok(doc.publish_prepared(edit)?.into_inner())
            })();
            if !matches!(publish, Ok(Some(_))) {
                self.cancel_gesture(doc)?;
            }
            let Some(applied) = publish? else {
                return Ok(None);
            };
            let receipt = applied.receipt.clone();
            self.gesture = None;
            self.clear_drag_overlays();
            history.record(applied, "Edit keys")?;
            self.reconcile_publication(doc, core::slice::from_ref(&receipt), true)?;
            return Ok(Some(receipt));
        }
        let mut outcome = InputOutcome::default();
        self.finish(doc, &mut outcome)?;
        self.apply_input_outcome(doc, history, &mut outcome)
            .map_err(Into::into)
    }

    /// Updates selection after the host successfully applies a controlled proposal. Call
    /// this before processing the next input so colliding key IDs can be remapped before pruning.
    pub fn accept_commit(
        &mut self,
        doc: &TimelineDoc,
        proposal: &CommitProposal,
        receipt: &ApplyReceipt,
    ) -> Result<()> {
        self.check_document(doc)?;
        doc.validate_stamp(receipt.stamp)?;
        doc.validate_stamp(DocumentStamp {
            history_head: receipt.new_head,
            ..proposal.stamp
        })?;
        if proposal.stamp.history_head != receipt.old_head {
            return Err(CoreError::HistoryHeadMismatch {
                expected: proposal.stamp.history_head,
                actual: receipt.old_head,
            });
        }
        self.selection
            .update(|set| set.apply_commit(proposal) | set.prune_stale(doc));
        self.refresh_cage(doc);
        Ok(())
    }

    /// Publishes a controlled input outcome, records it, and remaps this session's selection.
    /// A rejected proposal or plan remains in the outcome for the caller to inspect.
    pub fn apply_input_outcome(
        &mut self,
        doc: &mut TimelineDoc,
        history: &mut HistoryStack,
        outcome: &mut InputOutcome,
    ) -> Result<Option<ApplyReceipt>> {
        self.check_document(doc)?;
        if let Some(command) = outcome.history_command {
            doc.validate_stamp(
                outcome
                    .history_command_stamp
                    .ok_or(CoreError::EditRejected("missing history command stamp"))?,
            )?;
            if !self.capabilities.contains(Caps::HISTORY) {
                return Err(CoreError::EditRejected("history disabled"));
            }
            let before = BeforeInput::capture(self, doc);
            let receipt = match command {
                TimelineCommand::Undo => history.undo(doc)?,
                TimelineCommand::Redo => history.redo(doc)?,
                _ => return Err(CoreError::EditRejected("invalid history command")),
            };
            outcome.history_command = None;
            outcome.history_command_stamp = None;
            if receipt.is_some() {
                self.reconcile_publication(doc, receipt.as_slice(), false)?;
            }
            before.finish(self, doc, outcome);
            return Ok(receipt);
        }
        if outcome.commit_proposal.is_none() && outcome.nle_plan.is_none() {
            return Ok(None);
        }
        if outcome.commit_proposal.is_some()
            && !self
                .capabilities
                .intersects(Caps::KEY_EDIT | Caps::TANGENT_EDIT)
            || outcome
                .nle_plan
                .as_ref()
                .is_some_and(|plan| !self.capabilities.allows_delta(doc, &plan.delta))
        {
            return Err(CoreError::EditRejected("read-only session"));
        }
        history.validate(doc)?;
        let before = BeforeInput::capture(self, doc);
        let (applied, label) = if let Some(proposal) = &outcome.commit_proposal {
            let delta = delta_from_commit_proposal(doc, proposal)?;
            if !self.capabilities.allows_delta(doc, &delta) {
                return Err(CoreError::EditRejected("read-only session"));
            }
            let Some(applied) = apply_delta(doc, &delta)?.into_inner() else {
                outcome.commit_proposal = None;
                return Ok(None);
            };
            outcome.commit_proposal = None;
            (applied, "Edit keys")
        } else if let Some(plan) = &outcome.nle_plan {
            let Some(applied) = crate::nle::apply_plan(doc, plan)?.into_inner() else {
                outcome.nle_plan = None;
                return Ok(None);
            };
            outcome.nle_plan = None;
            (applied, "Edit timeline")
        } else {
            return Ok(None);
        };
        let receipt = applied.receipt.clone();
        history.record(applied, label)?;
        self.reconcile_publication(doc, core::slice::from_ref(&receipt), true)?;
        before.finish(self, doc, outcome);
        Ok(Some(receipt))
    }

    fn pointer_down(
        &mut self,
        doc: &mut TimelineDoc,
        button: PointerButton,
        pointer: Point,
        modifiers: Modifiers,
        outcome: &mut InputOutcome,
    ) -> PlanResult<()> {
        if !self.contains(pointer) || button == PointerButton::Secondary {
            return Ok(());
        }
        self.viewport.validate()?;
        self.snap.reset();
        self.last_pointer = Some(pointer);
        self.last_modifiers = modifiers;
        outcome.consumed = true;
        outcome.needs_redraw = true;
        if button == PointerButton::Middle {
            self.gesture = Some(Gesture::Pan);
            outcome.cursor = CursorHint::Grabbing;
            return Ok(());
        }
        self.refresh_cage(doc);
        let hit = self
            .oracle(doc, self.intent(modifiers) != SelectionIntent::Toggle)
            .hit_test(pointer);
        if matches!(hit, HitTarget::Ruler | HitTarget::Playhead) {
            if !self.capabilities.contains(Caps::TRANSPORT) {
                outcome.consumed = false;
                return Ok(());
            }
        } else if !self.capabilities.contains(Caps::SELECTION) {
            outcome.consumed = false;
            return Ok(());
        }
        outcome.cursor = hint(hit);
        match hit {
            HitTarget::Ruler | HitTarget::Playhead => {
                outcome.playback_interval = Some(self.scrub(
                    doc,
                    pointer,
                    self.profile,
                    self.profile.drag_config(self.snap_config, modifiers),
                )?);
                self.gesture = Some(Gesture::Scrub);
            }
            HitTarget::TrackRow { track } => {
                self.start_marquee(doc, pointer, Some(track), modifiers);
            }
            HitTarget::Empty => self.start_marquee(doc, pointer, None, modifiers),
            HitTarget::Marker { marker, .. } => self.choose(
                SelectionSet {
                    markers: vec![marker],
                    ..SelectionSet::default()
                },
                self.intent(modifiers),
            ),
            _ => {
                // Gestures derive their drag set from the proposed selection. Roll back
                // that choice (including its revision) if preparation rejects the drag.
                let saved = (self.selection.value.clone(), self.selection.version);
                let result = match hit {
                    HitTarget::ClipEdge { track, clip, edge } => self.start_clip(
                        doc,
                        ClipStart {
                            track,
                            clip,
                            edge: Some(edge),
                            pointer,
                            modifiers,
                        },
                    ),
                    HitTarget::ClipBody { track, clip } => self.start_clip(
                        doc,
                        ClipStart {
                            track,
                            clip,
                            edge: None,
                            pointer,
                            modifiers,
                        },
                    ),
                    _ => self
                        .start_key(doc, hit, pointer, modifiers)
                        .map(|lease| outcome.lease_event = lease)
                        .map_err(Into::into),
                };
                if let Err(err) = result {
                    (self.selection.value, self.selection.version) = saved;
                    return Err(err);
                }
            }
        }
        if let Some(gesture) = &self.gesture {
            outcome.cursor = gesture.cursor();
        }
        Ok(())
    }

    fn start_key(
        &mut self,
        doc: &mut TimelineDoc,
        hit: HitTarget,
        pointer: Point,
        modifiers: Modifiers,
    ) -> Result<Option<LeaseEvent>> {
        let intent = self.intent(modifiers);
        // Proportional editing of an existing selection opts into eager falloff capture.
        let proportional = self.soft_selection.active()
            && matches!(hit,HitTarget::Key {track,keys}
            if self.selection.keys.contains(&(track,keys.primary)));
        let permission = if matches!(hit, HitTarget::TangentHandle { .. }) {
            Caps::TANGENT_EDIT
        } else {
            Caps::KEY_EDIT
        };
        let select_only =
            intent == SelectionIntent::Toggle || !self.capabilities.contains(permission);
        let (action, focus, keys) = match hit {
            HitTarget::Key { track, keys } if keys.primary != EPHEMERAL_KEY => {
                let mut picked = Vec::with_capacity(keys.companion_count + 1);
                self.oracle(doc, true).visit_key_stack(track, keys, |id| {
                    if id != EPHEMERAL_KEY {
                        picked.push((track, id));
                    }
                });
                self.choose(
                    SelectionSet {
                        keys: picked,
                        ..SelectionSet::default()
                    },
                    intent,
                );
                if select_only || !editable(doc, track) {
                    return Ok(None);
                }
                let value = doc
                    .curve_track(track)
                    .ok()
                    .and_then(|curve| curve.key(keys.primary))
                    .map(|key| key.value);
                if value.is_none() {
                    return Ok(None);
                }
                (
                    CurveAction::Move {
                        anchor: keys.tick,
                        value,
                    },
                    track,
                    self.curve_selection(doc, SelectionScope::VisibleEditable),
                )
            }
            HitTarget::SummaryKey { group_track, tick } => {
                let geometry = self.geometry(doc);
                let picked: Vec<_> = geometry
                    .visibility
                    .summary_rows(doc, group_track)
                    .map(|row| (row.id, row.entry))
                    .filter(|&(track, _)| {
                        self.edit_policy() == EditPolicy::ReadOnly || editable(doc, track)
                    })
                    .flat_map(|(track, entry)| {
                        geometry
                            .keys(track, entry)
                            .within(tick, tick)
                            .filter(|key| key.id != EPHEMERAL_KEY)
                            .map(move |key| (track, key.id))
                    })
                    .collect();
                let focus = picked
                    .iter()
                    .find(|&&(track, _)| doc.curve_track(track).is_ok())
                    .map(|&(track, _)| track);
                self.choose(
                    SelectionSet {
                        keys: picked,
                        ..SelectionSet::default()
                    },
                    intent,
                );
                let Some(focus) = focus.filter(|_| !select_only) else {
                    return Ok(None);
                };
                let keys = self.curve_selection(doc, SelectionScope::GroupSummary(group_track));
                (
                    CurveAction::Move {
                        anchor: tick,
                        value: None,
                    },
                    focus,
                    keys,
                )
            }
            HitTarget::TangentHandle { track, key, side }
                if key != EPHEMERAL_KEY
                    && doc
                        .curve_track(track)
                        .is_ok_and(|curve| curve.dense_index(key).is_some()) =>
            {
                self.choose(
                    SelectionSet {
                        keys: vec![(track, key)],
                        ..SelectionSet::default()
                    },
                    intent,
                );
                if select_only || !editable(doc, track) {
                    return Ok(None);
                }
                (CurveAction::Tangent { side }, track, vec![(track, key)])
            }
            HitTarget::RetimeCageHandle(handle) if !select_only => {
                let Some(bounds) = self.cage.get() else {
                    return Ok(None);
                };
                let keys = self.curve_selection(doc, SelectionScope::VisibleEditable);
                let Some(&(focus, _)) = keys.first() else {
                    return Ok(None);
                };
                (
                    CurveAction::Cage {
                        handle,
                        bounds,
                        skew: modifiers.alt,
                    },
                    focus,
                    keys,
                )
            }
            _ => return Ok(None),
        };
        if keys.is_empty() {
            return Ok(None);
        }
        let pending = PendingDrag {
            stamp: doc.publication_stamp(),
            view: self.read_view(),
            preview: peer_preview(doc),
            selection: self.selection.version,
            capabilities: self.capabilities,
            origin: pointer,
            focus,
            action,
            keys,
        };
        if self.profile.drag_threshold_px > 0.0 && !proportional {
            self.gesture = Some(Gesture::Pending(pending));
            return Ok(None);
        }
        self.activate_drag(doc, pending)
            .map(|lease| Some(LeaseEvent::Begun(lease)))
    }

    fn activate_drag(&mut self, doc: &mut TimelineDoc, pending: PendingDrag) -> Result<LeaseId> {
        let PendingDrag {
            origin: pointer,
            focus,
            action,
            keys,
            ..
        } = pending;
        let prepared = PreparedCurveDrag::new(
            CurveStart {
                origin: pointer,
                geometry: self.geometry(doc),
                focus,
            },
            action,
            keys,
            self.soft_selection,
            &self.selection.tracks,
        )?;
        let drag = CurveDrag::begin(doc, self.id, self.key_collision_policy, prepared)?;
        let lease = drag.lease;
        self.gesture = Some(Gesture::Curve(drag));
        Ok(lease)
    }

    /// Collects live scalar keys in the requested scope. Gesture preparation uses
    /// visible editable tracks, with a group exception for collapsed summaries.
    pub fn curve_selection(
        &self,
        doc: &TimelineDoc,
        scope: SelectionScope,
    ) -> Vec<(TrackId, KeyId)> {
        if scope == SelectionScope::AllSelected {
            return self
                .selection
                .keys
                .iter()
                .copied()
                .filter(|&(track, key)| {
                    doc.curve_track(track)
                        .is_ok_and(|curve| curve.dense_index(key).is_some())
                })
                .collect();
        }
        let rows = self.indexed_rows(doc);
        let summary = match scope {
            SelectionScope::GroupSummary(group) => rows
                .topology
                .index_of(group)
                .map(|i| i + 1..rows.topology.nodes()[i].subtree_end),
            _ => None,
        };
        let mut keys: Vec<_> = self
            .selection
            .keys
            .iter()
            .copied()
            .filter(|&(track, id)| {
                let Some(index) = rows.topology.index_of(track) else {
                    return false;
                };
                let visible = rows.expanded.is_visible_curve(track)
                    || (summary.as_ref().is_some_and(|range| range.contains(&index))
                        && rows.filter.self_match(index));
                visible
                    && !rows.topology.nodes()[index].effective_locked
                    && doc
                        .curve_track(track)
                        .is_ok_and(|curve| curve.dense_index(id).is_some())
            })
            .collect();
        keys.sort_by_key(|&(track, _)| rows.topology.index_of(track));
        keys
    }

    fn start_marquee(
        &mut self,
        doc: &TimelineDoc,
        pointer: Point,
        row: Option<TrackId>,
        modifiers: Modifiers,
    ) {
        self.selection_rect = Some(selection_rect(pointer, pointer));
        self.gesture_token = state::token();
        let marquee = Marquee::new(
            self.geometry(doc),
            &self.selection,
            pointer,
            row,
            self.intent(modifiers),
            self.edit_policy() == EditPolicy::ReadOnly,
            self.profile.marquee_targets,
        );
        marquee.reserve_selection(&mut self.selection.value);
        self.gesture = Some(Gesture::Marquee(marquee));
    }

    fn start_clip(&mut self, doc: &TimelineDoc, start: ClipStart) -> PlanResult<()> {
        let ClipStart {
            track,
            clip,
            edge,
            pointer,
            modifiers,
        } = start;
        let intent = if edge.is_some() && modifiers.shift && !modifiers.toggle() {
            SelectionIntent::Extend
        } else {
            self.intent(modifiers)
        };
        self.choose(
            SelectionSet {
                clips: vec![clip],
                ..SelectionSet::default()
            },
            intent,
        );
        if !self.capabilities.contains(Caps::CLIP_EDIT)
            || intent == SelectionIntent::Toggle
            || !editable(doc, track)
        {
            return Ok(());
        }
        let range = doc
            .clip(clip)
            .ok_or(CoreError::InvalidHandle("clip"))?
            .range()?;
        let cursor = if edge.is_some() && !modifiers.alt {
            CursorHint::ResizeEw
        } else {
            CursorHint::Grabbing
        };
        let mut second_anchor = None;
        let (action, anchor) = if modifiers.alt {
            let mut tracks = self.ripple_tracks.clone();
            tracks.push(track);
            tracks.sort_unstable();
            tracks.dedup();
            (
                ClipAction::Ripple {
                    tracks,
                    pivot: range.start(),
                    options: self.ripple_options,
                },
                range.start(),
            )
        } else if let Some(edge) = edge {
            let (edge_kind, anchor) = match edge {
                ClipEdge::Start => (TrimEdge::Head, range.start()),
                ClipEdge::End => (TrimEdge::Tail, range.end()),
            };
            let action = if modifiers.shift {
                ClipAction::roll(doc, track, clip, edge)?
            } else {
                ClipAction::Trim(clip, edge_kind)
            };
            (action, anchor)
        } else {
            let geometry = self.geometry(doc);
            let visible: alloc::collections::BTreeSet<_> = geometry
                .rows()
                .filter(|&(track, entry)| {
                    matches!(entry.kind(), TrackKind::Clip(_)) && editable(doc, track)
                })
                .map(|(track, _)| track)
                .collect();
            let clips = self.selection.clips.iter().copied().filter(|&id| {
                doc.clip_owner(id)
                    .is_some_and(|owner| visible.contains(&owner))
            });
            let clips: Vec<_> = clips.collect();
            let mut selection = (range.start(), range.end());
            if self.profile.snap_policy.clip_anchor == super::ClipSnapAnchor::SelectionBounds {
                let mut start = range.start();
                let mut end = range.end();
                for &id in &clips {
                    if let Some(clip) = doc.clip(id) {
                        let bounds = clip.range()?;
                        start = start.min(bounds.start());
                        end = end.max(bounds.end());
                    }
                }
                selection = (start, end);
            }
            let mut anchors = self.profile.snap_policy.clip_anchor.anchors_for_bounds(
                range,
                selection,
                self.viewport.x_to_tick_real(pointer.0.into())?,
            );
            let first = anchors.next().expect("clip anchor");
            second_anchor = anchors.next();
            (ClipAction::Move(clips), first)
        };
        let mut drag = ClipDrag::new(
            doc,
            action,
            anchor,
            self.ripple_options.preview,
            self.profile.nle_options,
        )?;
        if !self.capabilities.contains(Caps::MARKER_EDIT) && !drag.exclusions().markers.is_empty() {
            return Err(CoreError::EditRejected("marker edits disabled").into());
        }
        drag.second_anchor = second_anchor;
        self.gesture_token = state::token();
        self.gesture = Some(Gesture::Clip {
            drag,
            origin: pointer,
            cursor,
        });
        Ok(())
    }

    fn pointer_move(
        &mut self,
        doc: &mut TimelineDoc,
        pointer: Point,
        modifiers: Modifiers,
        outcome: &mut InputOutcome,
    ) -> Result<()> {
        let prior = self.last_pointer.replace(pointer);
        self.last_modifiers = modifiers;
        if let Some(Gesture::Pending(pending)) = &self.gesture {
            if pending.stamp != doc.publication_stamp()
                || pending.view != self.read_view()
                || pending.preview != peer_preview(doc)
                || pending.selection != self.selection.version
                || pending.capabilities != self.capabilities
                || !pending.keys.iter().all(|&(track, key)| {
                    doc.curve_track(track)
                        .is_ok_and(|curve| curve.dense_index(key).is_some())
                })
            {
                self.cancel_if_active(doc)?;
                return Ok(());
            }
            let threshold = self.profile.drag_threshold_px;
            if libm::hypotf(pointer.0 - pending.origin.0, pointer.1 - pending.origin.1) < threshold
            {
                outcome.consumed = true;
                outcome.cursor = CursorHint::Grab;
                return Ok(());
            }
            let Some(Gesture::Pending(pending)) = self.gesture.take() else {
                unreachable!()
            };
            match self.activate_drag(doc, pending) {
                Ok(lease) => outcome.lease_event = Some(LeaseEvent::Begun(lease)),
                Err(error) => {
                    self.clear_drag_overlays();
                    return Err(error);
                }
            }
        }
        self.refresh_rows(doc);
        let mut profile = self.profile;
        if let Some(previous) = prior {
            profile.snap_policy.drag_direction = pointer.0.total_cmp(&previous.0);
        }
        let config = profile.drag_config(self.snap_config, modifiers);
        let view = self.read_view();
        match &mut self.gesture {
            Some(Gesture::Breakdown { .. } | Gesture::Pending(_)) => return Ok(()),
            Some(Gesture::Scrub) => {
                outcome.playback_interval = Some(self.scrub(doc, pointer, profile, config)?);
            }
            Some(Gesture::Pan) => {
                if let Some(prior) = prior {
                    self.viewport.pan_x(prior.0 - pointer.0)?;
                    self.pan_vertical(doc, pointer.1, prior.1 - pointer.1)?;
                }
            }
            Some(Gesture::Marquee(marquee)) => {
                let geometry = Geometry {
                    doc,
                    viewport: &self.viewport,
                    view,
                    visibility: TrackVisibility {
                        cache: Some(&self.rows),
                        ..TrackVisibility::default()
                    },
                };
                self.selection.update(|set| {
                    let (rect, changed) = marquee.update(geometry, set, pointer);
                    self.selection_rect = Some(rect);
                    changed
                });
            }
            Some(Gesture::Curve(drag)) => {
                self.guide = None;
                self.guide = drag.update(
                    doc,
                    pointer,
                    &mut self.snap,
                    &config,
                    self.playback.playhead,
                    profile,
                    modifiers,
                    &self.rows.borrow().query(
                        &self.viewport,
                        self.viewport
                            .pane_y_ranges()
                            .graph
                            .is_some_and(|pane| in_pane(drag.origin.1, pane)),
                    ),
                )?;
                outcome
                    .lease_event
                    .get_or_insert(LeaseEvent::Updated(drag.lease));
            }
            Some(Gesture::Clip { drag, origin, .. }) => {
                let pointer = profile.drag_point(*origin, pointer, modifiers);
                let dx = f64::from(pointer.0) - f64::from(origin.0);
                let rows = self.rows.borrow();
                let visibility = rows.query(&self.viewport, false);
                let policy = profile.policy(&config);
                let anchors = core::iter::once(drag.anchor)
                    .chain(drag.second_anchor)
                    .filter(|_| dx != 0.0)
                    .map(|anchor| (anchor, shifted_time(&self.viewport, anchor.into(), dx)));
                let best = self
                    .snap
                    .snap_sources(
                        &config,
                        anchors,
                        SnapContext {
                            doc,
                            viewport: &self.viewport,
                            read_view: ReadView::Committed,
                            playhead: self.playback.playhead,
                            exclusions: drag.exclusions(),
                        },
                        &policy,
                        SnapScope {
                            tracks: profile.snap_scope.into(),
                            ..Default::default()
                        },
                        Some(&visibility),
                        Some(drag.feasibility.contiguous_delta_range),
                        |anchor, target| drag.feasible(target.tick.diff_i128(anchor)),
                    )
                    .map(|(anchor, target)| {
                        let tick = round_tick(target.time);
                        (
                            SnapGuide {
                                tick,
                                kind: target.kind,
                            },
                            tick.diff_i128(anchor),
                        )
                    });
                let anchor = TickReal::from_tick(drag.anchor);
                let guide = best.map(|(guide, _)| guide);
                let used = drag.update(
                    rounded_delta(shifted_time(&self.viewport, anchor, dx), anchor),
                    best.map(|(_, delta)| delta),
                )?;
                self.guide = if used {
                    guide
                } else {
                    self.snap.release_time();
                    None
                };
            }
            None => {
                let hit = self.hit_test(doc, pointer);
                let key = match hit {
                    HitTarget::Key { track, keys } if keys.primary != EPHEMERAL_KEY => {
                        Some((track, keys.primary))
                    }
                    HitTarget::TangentHandle { track, key, .. } if key != EPHEMERAL_KEY => {
                        Some((track, key))
                    }
                    _ => None,
                };
                let clip = match hit {
                    HitTarget::ClipEdge { clip, .. } | HitTarget::ClipBody { clip, .. } => {
                        Some(clip)
                    }
                    _ => None,
                };
                outcome.cursor = hint(hit);
                outcome.needs_redraw |= self.hovered_key != key || self.hovered_clip != clip;
                self.hovered_key = key;
                self.hovered_clip = clip;
                return Ok(());
            }
        }
        outcome.consumed = true;
        outcome.needs_redraw = true;
        outcome.cursor = self
            .gesture
            .as_ref()
            .map_or(CursorHint::Default, Gesture::cursor);
        Ok(())
    }

    fn finish(&mut self, doc: &mut TimelineDoc, outcome: &mut InputOutcome) -> PlanResult<()> {
        let Some(gesture) = self.gesture.take() else {
            return Ok(());
        };
        self.clear_drag_overlays();
        match gesture {
            Gesture::Curve(drag) if drag.changed() => {
                outcome.commit_proposal = Some(doc.commit_lease(drag.lease)?);
                outcome.lease_event = Some(LeaseEvent::ProposedCommit(drag.lease));
            }
            Gesture::Curve(drag) => {
                doc.cancel_lease(drag.lease)?;
                outcome.lease_event = Some(LeaseEvent::Cancelled(drag.lease));
            }
            Gesture::Breakdown { lease, changed } => {
                outcome.commit_proposal = finish_breakdown(doc, lease, changed)?;
                outcome.lease_event = Some(if changed {
                    LeaseEvent::ProposedCommit(lease)
                } else {
                    LeaseEvent::Cancelled(lease)
                });
            }
            Gesture::Clip { drag, .. } => outcome.nle_plan = drag.finish(doc)?,
            Gesture::Marquee(marquee) if !marquee.moved => {
                if let Some(track) = marquee.row {
                    self.choose(
                        SelectionSet {
                            tracks: vec![track],
                            ..SelectionSet::default()
                        },
                        marquee.intent,
                    );
                } else if marquee.intent == SelectionIntent::Replace {
                    self.selection.update(SelectionSet::clear);
                }
            }
            _ => {}
        }
        outcome.consumed = true;
        outcome.needs_redraw = true;
        outcome.cursor = CursorHint::Default;
        Ok(())
    }

    fn scrub(
        &mut self,
        doc: &TimelineDoc,
        pointer: Point,
        profile: InteractionProfile,
        config: SnapConfig,
    ) -> Result<crate::eval::EvalInterval> {
        let candidate = self.viewport.x_to_tick_real(f64::from(pointer.0))?;
        self.refresh_rows(doc);
        let rows = self.rows.borrow();
        let result = self.snap.snap_time_with_policy_and_filter(
            &config,
            candidate,
            SnapContext {
                doc,
                viewport: &self.viewport,
                read_view: self.read_view(),
                playhead: self.playback.playhead,
                exclusions: SnapExclusions {
                    playhead: true,
                    ..SnapExclusions::default()
                },
            },
            &profile.policy(&config),
            SnapScope {
                tracks: profile.snap_scope.into(),
                ..Default::default()
            },
            Some(&rows.query(
                &self.viewport,
                self.viewport.pane_y_ranges().dopesheet.is_none(),
            )),
            |_| true,
        );
        self.guide = result.guide;
        Ok(self.playback.seek(result.time))
    }

    fn clear_drag_overlays(&mut self) {
        self.guide = None;
        self.selection_rect = None;
        self.last_pointer = None;
        self.snap.reset();
    }

    fn contains(&self, pointer: Point) -> bool {
        (0.0..self.viewport.canvas_px.0).contains(&pointer.0)
            && (0.0..self.viewport.canvas_px.1).contains(&pointer.1)
    }

    /// Shared by input and projection, including direct public selection or filter edits.
    pub(crate) fn refresh_cage(&self, doc: &TimelineDoc) {
        let deps = self.cage_dependencies(doc);
        if self.cage_dependencies.get() != Some(deps) {
            let mut logical = self.cage_logical.borrow_mut();
            logical.times = None;
            logical.values.clear();
            if self.retime_cage_enabled && self.selection.keys.len() >= 2 {
                let rows = self.indexed_rows(doc);
                logical.keys.clear();
                logical.keys.extend_from_slice(&self.selection.keys);
                logical.keys.sort_unstable();
                logical.keys.dedup();
                let mut count = 0;
                let mut min = Tick::MAX;
                let mut max = Tick::MIN;
                for i in 0..logical.keys.len() {
                    let (track, key) = logical.keys[i];
                    if !rows.expanded.is_visible_curve(track)
                        || rows
                            .topology
                            .get(track)
                            .is_none_or(|node| node.effective_locked)
                    {
                        continue;
                    }
                    let Ok(curve) = doc.curve_track(track) else {
                        continue;
                    };
                    let Some(index) = curve.dense_index(key) else {
                        continue;
                    };
                    let point = match doc.resolve_curve_track(track, self.read_view()) {
                        Ok(crate::model::preview::ResolvedCurveTrack::Preview(preview)) => preview
                            .gesture_keys()
                            .get(index)
                            .filter(|point| point.id == key)
                            .or_else(|| preview.gesture_keys().iter().find(|point| point.id == key))
                            .map(|point| point.current),
                        _ => curve.key(key),
                    };
                    let Some(point) = point else { continue };
                    count += 1;
                    min = min.min(point.tick);
                    max = max.max(point.tick);
                    if let Some((id, lo, hi)) = logical.values.last_mut()
                        && *id == track
                    {
                        *lo = lo.min(point.value);
                        *hi = hi.max(point.value);
                    } else {
                        logical.values.push((track, point.value, point.value));
                    }
                }
                logical.times = (count >= 2).then_some((min, max));
            }
            self.cage_dependencies.set(Some(deps));
            self.cage_screen.set(None);
        }
        if self.cage_screen.get() != Some(self.viewport) {
            let logical = self.cage_logical.borrow();
            self.cage.set(logical.times.map(|(min_tick, max_tick)| {
                let geometry = self.geometry(doc);
                let overlay = self.overlay_input();
                let mut min = f64::INFINITY;
                let mut max = f64::NEG_INFINITY;
                for &(track, lo, hi) in &logical.values {
                    let axis = geometry.axis(
                        track,
                        overlay.track_extremum_lock(track).or(overlay.extremum_lock),
                    );
                    min = min.min(axis.display(lo));
                    max = max.max(axis.display(hi));
                }
                RetimeCageBounds {
                    min_tick,
                    max_tick,
                    min_val: min.is_finite().then_some(min),
                    max_val: max.is_finite().then_some(max),
                    pivot_tick: Tick(i64::midpoint(min_tick.0, max_tick.0)),
                }
            }));
            self.cage_screen.set(Some(self.viewport));
        }
    }

    pub fn toggle_collapsed(&mut self, doc: &TimelineDoc, track: TrackId) -> Result<bool> {
        self.check_document(doc)?;
        self.viewport.validate_for_projection()?;
        let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
        if !matches!(entry.kind(), TrackKind::Group) {
            return Ok(false);
        }
        if self.collapsed_tracks.contains(&track) {
            self.collapsed_tracks.retain(|&id| id != track);
        } else {
            self.collapsed_tracks.push(track);
        }
        self.clamp_track_scroll(doc)?;
        self.refresh_cage(doc);
        Ok(true)
    }

    pub fn set_track_filter(&mut self, doc: &TimelineDoc, filter: TrackFilter) -> Result<bool> {
        self.check_document(doc)?;
        self.viewport.validate_for_projection()?;
        let changed = self.track_filter != filter;
        if changed {
            *self.track_filter = filter;
        }
        let scrolled = self.clamp_track_scroll(doc)?;
        self.refresh_cage(doc);
        Ok(changed || scrolled)
    }

    pub fn clamp_track_scroll(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.scroll_tracks(doc, 0.0)
    }

    pub fn scroll_tracks(&mut self, doc: &TimelineDoc, delta_px: f32) -> Result<bool> {
        self.check_document(doc)?;
        self.viewport.validate_for_projection()?;
        if !delta_px.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("track scroll"));
        }
        let metrics =
            crate::view::row_metrics(&self.viewport, self.indexed_rows(doc).expanded.rows().len());
        let next = (self.viewport.scroll_y_px + delta_px).clamp(0.0, metrics.max_scroll_y_px);
        let previous = self.viewport;
        self.viewport.scroll_y_px = next;
        Ok(self.viewport != previous)
    }

    fn pan_vertical(&mut self, doc: &TimelineDoc, y: f32, delta: f32) -> Result<()> {
        self.viewport.validate_for_projection()?;
        let panes = self.viewport.pane_y_ranges();
        if let Some((top, bottom)) = panes.graph.filter(|&pane| in_pane(y, pane)) {
            self.viewport.pan_y(delta, bottom - top)?;
        } else if panes.dopesheet.is_some() {
            self.scroll_tracks(doc, delta)?;
        }
        Ok(())
    }

    fn wheel(
        &mut self,
        doc: &TimelineDoc,
        delta: Point,
        pointer: Point,
        modifiers: Modifiers,
    ) -> Result<()> {
        if !finite_point(delta) {
            return Err(CoreError::NonFiniteOrOutOfDomain("wheel delta"));
        }
        let zoom = || {
            libm::exp(
                (f64::from(delta.1) * f64::from(self.profile.wheel_zoom_sensitivity))
                    .clamp(-4.0, 4.0),
            )
        };
        if modifiers.toggle() {
            self.viewport
                .zoom_x_at(pointer.0, zoom(), 1.0, i64::MAX as f64)?;
        } else if modifiers.alt
            && let Some((top, bottom)) = self
                .viewport
                .pane_y_ranges()
                .graph
                .filter(|&pane| in_pane(pointer.1, pane))
        {
            self.viewport
                .zoom_y_at(pointer.1, zoom(), top, bottom - top, 1.0e-9, 1.0e100)?;
        } else {
            let scale = self.profile.wheel_pan_px_per_line;
            let delta = (delta.0 * scale, delta.1 * scale);
            let horizontal = if modifiers.shift {
                delta.0 + delta.1
            } else {
                delta.0
            };
            if horizontal != 0.0 {
                self.viewport.pan_x(horizontal)?;
            }
            if !modifiers.shift {
                self.pan_vertical(doc, pointer.1, delta.1)?;
            }
        }
        Ok(())
    }

    /// Convert logical scroll pixels (positive right/down) to the core wheel convention.
    pub fn wheel_input(
        &self,
        pointer_px: Point,
        delta: Point,
        modifiers: Modifiers,
    ) -> TimelineInput {
        let zoom = modifiers.toggle()
            || (modifiers.alt
                && self
                    .viewport
                    .pane_y_ranges()
                    .graph
                    .is_some_and(|pane| in_pane(pointer_px.1, pane)));
        TimelineInput::Wheel {
            pointer_px,
            delta_x: delta.0,
            delta_y: if zoom { -delta.1 } else { delta.1 },
            modifiers,
        }
    }

    fn key_down(
        &mut self,
        doc: &TimelineDoc,
        key: TimelineKey,
        modifiers: Modifiers,
        outcome: &mut InputOutcome,
    ) -> Result<()> {
        use TimelineCommand as Cmd;
        let cmd = match key {
            TimelineKey::KeyZ | TimelineKey::KeyY if modifiers.toggle() && !modifiers.alt => {
                if key == TimelineKey::KeyY || modifiers.shift {
                    Cmd::Redo
                } else {
                    Cmd::Undo
                }
            }
            TimelineKey::KeyZ | TimelineKey::KeyY => return Ok(()),
            TimelineKey::Space => Cmd::TogglePlayback,
            TimelineKey::Left => Cmd::StepBackward,
            TimelineKey::Right => Cmd::StepForward,
            TimelineKey::Home => Cmd::SeekStart,
            TimelineKey::End => Cmd::SeekEnd,
            TimelineKey::KeyF => match (self.frame_key_behavior, modifiers.shift) {
                (FrameKeyBehavior::AllThenShiftSelection, true) => Cmd::FrameSelection,
                (FrameKeyBehavior::SelectionOrAllThenShiftAll, false) => Cmd::FrameSelectionOrAll,
                _ => Cmd::FrameAll,
            },
            TimelineKey::Delete => Cmd::DeleteSelection,
            TimelineKey::Escape => Cmd::Cancel,
        };
        self.command(doc, cmd, outcome)
    }

    pub fn execute_command(
        &mut self,
        doc: &mut TimelineDoc,
        cmd: TimelineCommand,
    ) -> PlanResult<InputOutcome> {
        if cmd == TimelineCommand::Cancel {
            return self.handle_input(
                doc,
                TimelineInput::KeyDown {
                    key: TimelineKey::Escape,
                    modifiers: Modifiers::default(),
                },
            );
        }
        let before = BeforeInput::capture(self, doc);
        let mut out = InputOutcome {
            lease_event: self.sync_document(doc)?,
            ..Default::default()
        };
        if self.gesture.is_none() {
            self.command(doc, cmd, &mut out)?;
        }
        self.refresh_cage(doc);
        before.finish(self, doc, &mut out);
        out.needs_tick = self.playback.state == PlayState::Playing;
        Ok(out)
    }

    fn command(
        &mut self,
        doc: &TimelineDoc,
        cmd: TimelineCommand,
        outcome: &mut InputOutcome,
    ) -> Result<()> {
        use TimelineCommand::{
            Cancel, DeleteSelection, FrameAll, FrameSelection, FrameSelectionOrAll, FrameVisible,
            SeekEnd, SeekStart, StepBackward, StepForward, ToggleLoop, TogglePlayback,
        };
        match cmd {
            Cancel => return Ok(()),
            TimelineCommand::Undo | TimelineCommand::Redo => {
                if !self.capabilities.contains(Caps::HISTORY) {
                    return Ok(());
                }
                outcome.history_command = Some(cmd);
                outcome.history_command_stamp = Some(doc.stamp());
            }
            FrameAll => {
                self.frame_all(doc)?;
            }
            FrameSelection => {
                self.frame_selection(doc)?;
            }
            FrameVisible => {
                self.frame_visible(doc)?;
            }
            FrameSelectionOrAll => {
                let bounds = self
                    .content_bounds(doc, FrameScope::Selection)
                    .or_else(|| self.content_bounds(doc, FrameScope::All));
                self.frame_bounds(doc, bounds)?;
            }
            DeleteSelection => {
                if !self
                    .capabilities
                    .intersects(Caps::KEY_EDIT | Caps::CLIP_EDIT | Caps::MARKER_EDIT)
                {
                    return Ok(());
                }
                outcome.nle_plan = self.delete_plan(doc);
            }
            _ if !self.capabilities.contains(Caps::TRANSPORT) => return Ok(()),
            TogglePlayback => self.playback.toggle(),
            ToggleLoop => self.set_loop_enabled(!self.loop_enabled()),
            StepBackward | StepForward => {
                outcome.playback_interval = Some(self.step_arrow(doc, cmd == StepForward)?);
            }
            SeekStart | SeekEnd => {
                let (min, max) = self
                    .content_bounds(doc, FrameScope::Visible)
                    .unwrap_or_default();
                outcome.playback_interval = Some(self.playback.seek(if cmd == SeekStart {
                    min.into()
                } else {
                    max.into()
                }));
            }
        }
        outcome.consumed = true;
        outcome.needs_redraw = true;
        Ok(())
    }

    fn step_arrow(
        &mut self,
        doc: &TimelineDoc,
        forward: bool,
    ) -> Result<crate::eval::EvalInterval> {
        let direction = if forward { 1 } else { -1 };
        let now = self.playback.playhead;
        let target = match self.profile.arrow_step_mode {
            ArrowStepMode::Frame => return self.playback.step_frame(doc.timebase(), direction),
            ArrowStepMode::Tick(step) => {
                let offset = TickReal::from_tick(step);
                if forward {
                    now.checked_add(offset)
                } else {
                    now.checked_sub(offset)
                }
                .ok_or(CoreError::ArithmeticOverflow)?
            }
            ArrowStepMode::Beat => {
                let tempo = &doc.timebase().tempo_map;
                tempo.beat_to_tick_real(tempo.tick_real_to_beat(now)? + direction as f64)?
            }
            ArrowStepMode::NextKey => {
                let geometry = self.geometry(doc);
                geometry
                    .rows()
                    .flat_map(|(id, entry)| geometry.graph_keys(id, entry).iter())
                    .map(|key| TickReal::from_tick(key.tick))
                    .filter(|&time| if forward { time > now } else { time < now })
                    .min_by_key(|&time| time.diff_signed_u128(now).1)
                    .unwrap_or(now)
            }
        };
        Ok(self.playback.seek(target))
    }

    /// Frames non-hidden content, including collapsed and filtered-out rows.
    pub fn frame_all(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.frame_bounds(doc, self.content_bounds(doc, FrameScope::All))
    }

    /// Frames selected content independently of collapse and temporary filters.
    pub fn frame_selection(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.frame_bounds(doc, self.content_bounds(doc, FrameScope::Selection))
    }

    /// Frames matching rows in the current tree, including rows scrolled off screen.
    pub fn frame_visible(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.frame_bounds(doc, self.content_bounds(doc, FrameScope::Visible))
    }

    fn frame_bounds(&mut self, doc: &TimelineDoc, bounds: Option<(Tick, Tick)>) -> Result<bool> {
        self.check_document(doc)?;
        if self.has_active_mutation() {
            return Err(CoreError::EditRejected(
                "cannot frame during a mutation gesture",
            ));
        }
        let Some((min, max)) = bounds else {
            return Ok(false);
        };
        let mut framed = self.viewport;
        framed.frame_ticks(min, max, true)?;
        let changed = core::mem::replace(&mut self.viewport, framed) != framed;
        self.refresh_cage(doc);
        Ok(changed)
    }

    fn content_bounds(&self, doc: &TimelineDoc, scope: FrameScope) -> Option<(Tick, Tick)> {
        let mut bounds: Option<(Tick, Tick)> = None;
        let mut include = |a: Tick, b: Tick| {
            bounds = Some(bounds.map_or((a, b), |(min, max)| (min.min(a), max.max(b))));
        };
        let geometry = self.geometry(doc);
        let rows = self.indexed_rows(doc);
        let scope_tracks = if scope == FrameScope::Visible {
            super::TrackVisibilityScope::FilteredTree
        } else {
            super::TrackVisibilityScope::AllTracks
        };
        for track in rows
            .query(&self.viewport, false)
            .tracks(scope_tracks, false)
        {
            let entry = doc.track(track)?;
            let all = scope != FrameScope::Selection || self.selection.tracks.contains(&track);
            match entry.kind() {
                TrackKind::Clip(clips) => {
                    for &id in clips
                        .clips()
                        .iter()
                        .filter(|id| all || self.selection.clips.contains(id))
                    {
                        if let Some(range) = doc.clip(id).and_then(|clip| clip.range().ok()) {
                            include(range.start(), range.end());
                        }
                    }
                }
                TrackKind::Marker(markers) => {
                    for &id in markers
                        .markers()
                        .iter()
                        .filter(|id| all || self.selection.markers.contains(id))
                    {
                        if let Some(marker) = doc.marker(id) {
                            include(marker.range.start(), marker.range.end());
                        }
                    }
                }
                _ => {
                    for key in geometry
                        .keys(track, entry)
                        .iter()
                        .filter(|key| all || self.selection.keys.contains(&(track, key.id)))
                    {
                        include(key.tick, key.tick);
                    }
                }
            }
        }
        bounds
    }

    fn delete_plan(&self, doc: &TimelineDoc) -> Option<EditPlan> {
        let mut ops = Vec::new();
        let mut affected = Vec::new();
        for (track, entry) in self
            .geometry(doc)
            .rows()
            .filter(|&(track, _)| editable(doc, track))
        {
            let permission = match entry.kind() {
                TrackKind::Marker(_) => Caps::MARKER_EDIT,
                TrackKind::Clip(_) => Caps::CLIP_EDIT,
                _ => Caps::KEY_EDIT,
            };
            if !self.capabilities.contains(permission) {
                continue;
            }
            let before = ops.len();
            match entry.kind() {
                TrackKind::Clip(clips) => ops.extend(
                    clips
                        .clips()
                        .iter()
                        .filter(|id| self.selection.clips.contains(id))
                        .map(|&id| EditOp::RemoveClip { track, id }),
                ),
                TrackKind::Marker(markers) => ops.extend(
                    markers
                        .markers()
                        .iter()
                        .filter(|id| self.selection.markers.contains(id))
                        .map(|&id| EditOp::RemoveMarker { track, id }),
                ),
                kind => {
                    let mut keys: Vec<_> = self
                        .selection
                        .keys
                        .iter()
                        .filter_map(|&(owner, id)| (owner == track).then_some(id))
                        .collect();
                    keys.sort_unstable();
                    keys.dedup();
                    ops.extend(keys.into_iter().filter_map(|id| match kind {
                        TrackKind::Curve(curve) if curve.dense_index(id).is_some() => {
                            Some(EditOp::RemoveCurveKey { track, id })
                        }
                        TrackKind::Quat(quat) if quat.dense_index(id).is_some() => {
                            Some(EditOp::RemoveQuatKey { track, id })
                        }
                        TrackKind::Discrete(discrete) if discrete.dense_index(id).is_some() => {
                            Some(EditOp::RemoveDiscreteKey { track, id })
                        }
                        _ => None,
                    }));
                }
            }
            if ops.len() != before {
                affected.push(track);
            }
        }
        if ops.is_empty() {
            return None;
        }
        let mut delta = EditDelta::new(doc, ops);
        affected.sort_unstable();
        delta.dirty_tracks.clone_from(&affected);
        Some(EditPlan {
            stamp: delta.stamp,
            delta,
            splits: Vec::new(),
            affected_tracks: affected,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameScope {
    All,
    Selection,
    Visible,
}

#[derive(Clone, Copy)]
struct ClipStart {
    track: TrackId,
    clip: ClipId,
    edge: Option<ClipEdge>,
    pointer: Point,
    modifiers: Modifiers,
}

impl Gesture {
    fn lease(&self) -> Option<LeaseId> {
        match self {
            Self::Curve(drag) => Some(drag.lease),
            Self::Breakdown { lease, .. } => Some(*lease),
            _ => None,
        }
    }

    fn cursor(&self) -> CursorHint {
        match self {
            Self::Pending(_) => CursorHint::Grab,
            Self::Marquee(_) => CursorHint::Crosshair,
            Self::Curve(drag) => match drag.action {
                CurveAction::Cage { handle, .. } => cage_cursor(handle),
                _ => CursorHint::Grabbing,
            },
            Self::Clip { cursor, .. } => *cursor,
            Self::Pan | Self::Scrub | Self::Breakdown { .. } => CursorHint::Grabbing,
        }
    }
}

fn finish_breakdown(
    doc: &mut TimelineDoc,
    lease: LeaseId,
    changed: bool,
) -> Result<Option<CommitProposal>> {
    if changed {
        doc.commit_lease(lease).map(Some)
    } else {
        doc.cancel_lease(lease)?;
        Ok(None)
    }
}

fn hint(target: HitTarget) -> CursorHint {
    match target {
        HitTarget::Key { keys, .. } if keys.primary == EPHEMERAL_KEY => CursorHint::Default,
        HitTarget::ClipEdge { .. } => CursorHint::ResizeEw,
        HitTarget::RetimeCageHandle(handle) => cage_cursor(handle),
        HitTarget::Playhead
        | HitTarget::Key { .. }
        | HitTarget::SummaryKey { .. }
        | HitTarget::TangentHandle { .. }
        | HitTarget::ClipBody { .. } => CursorHint::Grab,
        HitTarget::Empty | HitTarget::TrackRow { .. } => CursorHint::Crosshair,
        _ => CursorHint::Default,
    }
}

fn cage_cursor(handle: CageHandle) -> CursorHint {
    match handle {
        CageHandle::Left | CageHandle::Right => CursorHint::ResizeEw,
        CageHandle::Top | CageHandle::Bottom => CursorHint::ResizeNs,
        CageHandle::Move => CursorHint::Move,
    }
}

fn peer_preview(doc: &TimelineDoc) -> Option<crate::PreviewStamp> {
    doc.active_preview_stamp()
        .map(|(lease, preview_seq)| crate::PreviewStamp { lease, preview_seq })
}

fn finite_point(pointer: Point) -> bool {
    pointer.0.is_finite() && pointer.1.is_finite()
}

#[cfg(test)]
mod authoring_tests {
    use super::*;
    use crate::curve::{CurveSmoothMode, Interpolation, KeyTangent};
    use crate::eval::evaluate_curve_at_view;
    use crate::interaction::{FalloffCurve, SoftSelectionScope, plan_breakdown_tween};
    use crate::model::{CurveKey, CurveTrack};

    fn session() -> TimelineSession {
        let mut view = TimelineSession::new(
            SessionId(1),
            Viewport2D {
                time_spanned: 400.0,
                canvas_px: (400.0, 280.0),
                ..Viewport2D::default()
            },
        );
        view.profile.drag_threshold_px = 0.;
        view.snap_config.enabled_time = false;
        view.playback.playhead = Tick(-100).into();
        view
    }

    fn curve<const N: usize>(
        doc: &mut TimelineDoc,
        values: [(i64, f64); N],
        mode: TangentMode,
    ) -> (TrackId, [KeyId; N]) {
        let mut curve = CurveTrack::default();
        curve.smooth_mode = CurveSmoothMode::ContinuousAccel;
        let keys = values.map(|(tick, value)| {
            curve
                .insert_key(CurveKey::new(
                    Tick(tick),
                    value,
                    KeyTangent {
                        interpolation: Interpolation::Linear,
                        tangent_mode: mode,
                        ..KeyTangent::default()
                    },
                ))
                .unwrap()
        });
        (doc.add_track(None, TrackKind::Curve(curve)).unwrap(), keys)
    }

    fn down(view: &mut TimelineSession, doc: &mut TimelineDoc, x: f32) -> LeaseId {
        let outcome = view
            .handle_input(
                doc,
                TimelineInput::PointerDown {
                    pointer_px: (x, 40.0),
                    modifiers: Modifiers::default(),
                    button: PointerButton::Primary,
                },
            )
            .unwrap();
        let Some(LeaseEvent::Begun(lease)) = outcome.lease_event else {
            panic!("expected curve drag")
        };
        lease
    }

    fn drag(view: &mut TimelineSession, doc: &mut TimelineDoc, x: f32) -> InputOutcome {
        view.handle_input(
            doc,
            TimelineInput::PointerMove {
                pointer_px: (x, 40.0),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap()
    }

    fn active_times(doc: &TimelineDoc, track: TrackId) -> &[Tick] {
        doc.resolve_curve_track(track, ReadView::ActivePreview)
            .unwrap()
            .samples()
            .times()
    }

    #[test]
    fn soft_drag_leaves_the_anchor_gap_stationary_and_excludes_weighted_keys_from_snap() {
        let mut doc = TimelineDoc::new(crate::DocId(101));
        let (track, [a, _, _, b]) = curve(
            &mut doc,
            [(100, 0.0), (120, 0.0), (200, 0.0), (300, 0.0)],
            TangentMode::Free,
        );
        let mut view = session();
        view.selection.keys = vec![(track, a), (track, b)];
        let hard = view.selection.clone();
        view.snap_config = SnapConfig {
            enabled_time: true,
            snap_frame_grid: false,
            snap_playhead: false,
            time_radius_px: 3.0,
            ..SnapConfig::default()
        };
        view.soft_selection = SoftSelectionConfig {
            enabled: true,
            radius_ticks: 40,
            falloff: FalloffCurve::Linear,
            ..SoftSelectionConfig::default()
        };
        let lease = down(&mut view, &mut doc, 100.0);
        let allocations = allocation_counter::measure(|| {
            for _ in 0..16 {
                for x in [122.0, 121.0] {
                    assert_eq!(
                        drag(&mut view, &mut doc, x).lease_event,
                        Some(LeaseEvent::Updated(lease))
                    );
                    assert_eq!(view.overlay_input().snap_guides, []);
                    assert_eq!(view.selection, hard);
                }
            }
        });
        assert_eq!(allocations.bytes_total, 0);
        assert_eq!(allocations.count_total, 0);
        assert_eq!(
            active_times(&doc, track),
            &[Tick(121), Tick(131), Tick(200), Tick(321)]
        );
        assert_eq!(
            doc.curve_track(track).unwrap().times(),
            &[Tick(100), Tick(120), Tick(200), Tick(300)]
        );
    }

    #[test]
    fn cross_track_soft_drag_rolls_back_the_full_projection_on_collision() {
        let mut doc = TimelineDoc::new(crate::DocId(102));
        let (a, [hard, _]) = curve(&mut doc, [(100, 0.0), (110, 0.0)], TangentMode::Free);
        let (b, _) = curve(&mut doc, [(110, 0.0), (130, 0.0)], TangentMode::Free);
        let mut view = session();
        view.selection.keys.push((a, hard));
        view.selection.tracks.push(b);
        view.key_collision_policy = KeyCollisionPolicy::Reject;
        view.soft_selection = SoftSelectionConfig {
            enabled: true,
            radius_ticks: 20,
            falloff: FalloffCurve::Constant,
            scope: SoftSelectionScope::AcrossSelectedTracks,
        };
        let selection = view.selection.clone();
        down(&mut view, &mut doc, 100.0);
        drag(&mut view, &mut doc, 110.0);
        assert_eq!(active_times(&doc, a), &[Tick(110), Tick(120)]);
        assert_eq!(active_times(&doc, b), &[Tick(120), Tick(130)]);
        let version = doc.preview_seq();
        drag(&mut view, &mut doc, 120.0);
        assert_eq!(doc.preview_seq(), version);
        assert_eq!(active_times(&doc, a), &[Tick(110), Tick(120)]);
        assert_eq!(active_times(&doc, b), &[Tick(120), Tick(130)]);
        assert_eq!(view.selection, selection);
        assert_eq!(doc.curve_track(a).unwrap().times(), &[Tick(100), Tick(110)]);
        assert_eq!(doc.curve_track(b).unwrap().times(), &[Tick(110), Tick(130)]);
        drag(&mut view, &mut doc, 115.0);
        assert_eq!(active_times(&doc, b), &[Tick(125), Tick(130)]);
    }

    #[test]
    fn budgeted_blank_tick_scrub_commits_one_history_step_and_cancels_cleanly() {
        let mut doc = TimelineDoc::new(crate::DocId(103));
        let (a, ids) = curve(&mut doc, [(20, 0.0), (80, 12.0)], TangentMode::Auto);
        let (b, _) = curve(&mut doc, [(10, -8.0), (90, 0.0)], TangentMode::AutoClamped);
        let tracks = [a, b];
        let mut view = session();
        let mut history = HistoryStack::default();
        let base = (doc.history_head(), doc.publish_rev());
        let lease = view
            .begin_breakdown_scrub(&mut doc, &tracks, Tick(50), None)
            .unwrap();
        assert_eq!(view.read_view(), ReadView::Preview(lease));
        assert_eq!(active_times(&doc, a), &[Tick(20), Tick(80)]);
        let allocations = allocation_counter::measure(|| {
            for _ in 0..16 {
                for factor in [-0.5, 0.25, 1.5] {
                    assert!(view.update_breakdown_scrub(&mut doc, factor).unwrap());
                }
            }
        });
        assert_eq!(allocations.bytes_total, 0);
        assert_eq!(allocations.count_total, 0);
        assert_eq!(active_times(&doc, a), &[Tick(20), Tick(50), Tick(80)]);
        let sample = |doc: &TimelineDoc, track, read_view| {
            evaluate_curve_at_view(doc, track, read_view, Tick(50).into(), None)
                .unwrap()
                .to_bits()
        };
        assert_eq!(sample(&doc, a, ReadView::ActivePreview), 18.0_f64.to_bits());
        assert_eq!(sample(&doc, b, ReadView::ActivePreview), 4.0_f64.to_bits());
        assert_eq!(sample(&doc, a, ReadView::Committed), 6.0_f64.to_bits());
        assert_eq!((doc.history_head(), doc.publish_rev()), base);

        let planned = plan_breakdown_tween(&doc, &tracks, Tick(50), 1.5, None)
            .unwrap()
            .into_delta()
            .unwrap();
        let proposal = view.commit_breakdown_scrub(&mut doc).unwrap().unwrap();
        for edit in &proposal.curves {
            assert_eq!(edit.inserted_keys.len(), 1);
            assert_eq!(edit.inserted_keys[0].tick, Tick(50));
            assert_eq!(edit.keys.len(), 2);
            assert!(
                edit.survivor_map
                    .iter()
                    .all(|&(src, dst)| src == dst && src.generation() != 0)
            );
            let planned_track = planned
                .forward_ops
                .iter()
                .find_map(|op| match op {
                    EditOp::ReplaceCurveRange { track, keys, .. } if *track == edit.track => {
                        Some(keys)
                    }
                    _ => None,
                })
                .unwrap();
            for &(id, key) in planned_track {
                if let Some(id) = id {
                    assert!(edit.keys.contains(&(id, key)));
                } else {
                    assert_eq!(edit.inserted_keys, [key]);
                }
            }
        }
        assert_eq!(doc.preview().active_lease(), None);
        let delta = delta_from_commit_proposal(&doc, &proposal).unwrap();
        let applied = apply_delta(&mut doc, &delta).unwrap().into_inner().unwrap();
        view.accept_commit(&doc, &proposal, &applied.receipt)
            .unwrap();
        history.record(applied, "Breakdown").unwrap();
        assert_eq!(doc.history_head().0, base.0.0 + 1);
        let committed = doc.curve_track(a).unwrap();
        let inserted = committed.dense_to_key()[1];
        assert_ne!(inserted.generation(), 0);
        assert_eq!(committed.dense_to_key(), &[ids[0], inserted, ids[1]]);
        assert_eq!(history.undo_label(), Some("Breakdown"));
        history.undo(&mut doc).unwrap().unwrap();
        assert_eq!(history.undo_label(), None);
        assert_eq!(doc.curve_track(a).unwrap().dense_to_key(), &ids);
        assert_eq!(doc.curve_track(b).unwrap().times(), &[Tick(10), Tick(90)]);

        let undone = (doc.history_head(), doc.publish_rev());
        view.begin_breakdown_scrub(&mut doc, &tracks, Tick(50), None)
            .unwrap();
        view.update_breakdown_scrub(&mut doc, -0.5).unwrap();
        assert!(view.cancel_breakdown_scrub(&mut doc).unwrap());
        assert_eq!((doc.history_head(), doc.publish_rev()), undone);
        assert_eq!(active_times(&doc, a), &[Tick(20), Tick(80)]);
        assert_eq!(sample(&doc, a, ReadView::ActivePreview), 6.0_f64.to_bits());
        assert_eq!(history.redo_label(), Some("Breakdown"));
        history.redo(&mut doc).unwrap().unwrap();
        assert_eq!(
            doc.curve_track(a).unwrap().dense_to_key(),
            &[ids[0], inserted, ids[1]]
        );
        assert_eq!(sample(&doc, b, ReadView::Committed), 4.0_f64.to_bits());
    }

    #[test]
    fn breakdown_rejection_preserves_the_previous_preview_on_all_tracks() {
        let mut doc = TimelineDoc::new(crate::DocId(104));
        let (a, _) = curve(
            &mut doc,
            [(20, 0.0), (50, 9.0), (80, 8.0)],
            TangentMode::Free,
        );
        let (b, _) = curve(
            &mut doc,
            [(20, 0.0), (80, f64::MAX / 4.0)],
            TangentMode::Free,
        );
        let mut view = session();
        view.begin_breakdown_scrub(&mut doc, &[a, b], Tick(50), Some(TangentMode::Free))
            .unwrap();
        view.update_breakdown_scrub(&mut doc, 0.5).unwrap();
        let version = doc.preview_seq();
        assert!(matches!(
            view.update_breakdown_scrub(&mut doc, 8.0),
            Err(CoreError::NonFiniteOrOutOfDomain(_))
        ));
        assert_eq!(doc.preview_seq(), version);
        let proposal = view.commit_breakdown_scrub(&mut doc).unwrap().unwrap();
        assert_eq!(proposal.curves[0].inserted_keys.as_slice(), []);
        assert_eq!(
            proposal.curves[0].keys[1].1.value.to_bits(),
            4.0_f64.to_bits()
        );
        assert_eq!(
            proposal.curves[1].inserted_keys[0].value.to_bits(),
            (f64::MAX / 8.0).to_bits()
        );
    }

    #[test]
    fn preview_only_knots_remain_unselected_in_following_views() {
        let mut doc = TimelineDoc::new(crate::DocId(105));
        let (track, _) = curve(&mut doc, [(20, 0.0), (80, 8.0)], TangentMode::Free);
        let mut owner = session();
        owner
            .begin_breakdown_scrub(&mut doc, &[track], Tick(50), None)
            .unwrap();
        owner.update_breakdown_scrub(&mut doc, 0.75).unwrap();

        let mut peer = session();
        peer.id = SessionId(2);
        peer.follow_active_preview = true;
        drag(&mut peer, &mut doc, 50.0);
        assert!(matches!(
            peer.hit_test(&doc, (50.0, 40.0)),
            HitTarget::Key { .. }
        ));
        assert_eq!(peer.overlay_input().hovered_key, None);
        let click = |x, y| TimelineInput::PointerDown {
            pointer_px: (x, y),
            button: PointerButton::Primary,
            modifiers: Modifiers::default(),
        };
        peer.handle_input(&mut doc, click(50.0, 40.0)).unwrap();
        assert_eq!(peer.selection.keys, []);

        peer.handle_input(&mut doc, click(35.0, 35.0)).unwrap();
        peer.handle_input(
            &mut doc,
            TimelineInput::PointerMove {
                pointer_px: (65.0, 45.0),
                modifiers: Modifiers::default(),
            },
        )
        .unwrap();
        assert!(peer.overlay_input().selection_rect.is_some());
        assert_eq!(peer.selection.keys, []);
        assert!(owner.cancel_breakdown_scrub(&mut doc).unwrap());
        assert_eq!(peer.selection.keys, []);
    }

    #[test]
    fn invalidated_breakdown_update_and_commit_release_only_the_local_gesture() {
        let mut doc = TimelineDoc::new(crate::DocId(106));
        let (track, _) = curve(&mut doc, [(20, 0.0), (80, 8.0)], TangentMode::Free);
        let mut view = session();
        for commit in [false, true] {
            let old = view
                .begin_breakdown_scrub(&mut doc, &[track], Tick(50), None)
                .unwrap();
            view.update_breakdown_scrub(&mut doc, 0.5).unwrap();
            assert!(doc.cancel_lease(old).unwrap());
            let peer = doc
                .begin_lease(SessionId(2), &[track], KeyCollisionPolicy::Reject)
                .unwrap();
            let result = if commit {
                view.commit_breakdown_scrub(&mut doc).map(|_| ())
            } else {
                view.update_breakdown_scrub(&mut doc, 0.25).map(|_| ())
            };
            assert_eq!(result, Err(CoreError::InvalidLease { lease: old }));
            assert_eq!(view.read_view(), ReadView::Committed);
            assert_eq!(doc.preview().active_lease(), Some(peer));
            assert!(doc.cancel_lease(peer).unwrap());
        }
    }
}
