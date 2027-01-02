//! A view's complete input state. The host can own publication and history.

use super::{
    ActiveDragFeedback, ArrowStepMode, DragFeedbackKind, EditCapabilities as Caps, EditToolMode,
    InteractionProfile, RetimePivotMode, SnapScope, TimelineCommand,
};
use crate::view::PaneRows;
use alloc::{vec, vec::Vec};
use core::cell::{Cell, RefCell};

use crate::curve::TangentMode;
use crate::error::{CoreError, Result};
use crate::id::{ClipId, DocumentStamp, KeyId, LeaseId, MarkerId, SessionId, TrackId};
use crate::model::preview::{CommitProposal, EPHEMERAL_KEY, KeyCollisionPolicy, ReadView};
use crate::model::{TimelineDoc, TrackKind};
use crate::nle::{EditFeasibility, EditPlan, PlanResult, RippleOptions};
use crate::time::{Tick, TickRange, TickReal};
use crate::transaction::{
    ApplyReceipt, EditDelta, EditOp, HistoryStack, delta_from_commit_proposal,
};
use crate::view::{
    RetimeCageBounds, RippleGhostClip, SelectionRectPx, SnapGuide, TrackVisibility, ValueSnapGuide,
    ViewOverlayInput, Viewport2D,
};

pub use crate::view::TrackFilter;

#[cfg(feature = "nle")]
use super::clip_gesture::{ClipAction, ClipDrag};
use super::curve_gesture::{
    CurveAction, CurveDrag, CurveStart, DuplicateKeysDrag, PreparedCurveDrag,
};
use super::geometry::{
    Geometry, Point, editable, in_pane, rounded_delta, selection_rect, shifted_time,
};
use super::hit::{CageHandle, HitRadii, HitTarget, HitTest};
use super::input::{
    CursorHint, InputOutcome, LeaseEvent, Modifiers, PointerButton, TimelineInput, TimelineKey,
};
use super::input::{
    EditPolicy, FrameKeyBehavior, GestureCancellation, GestureKind, ShiftClickBehavior,
};
use super::playback::{PlayState, PlaybackController};
use super::selection::{Marquee, SelectionIntent, SelectionScope, SelectionSet};
use super::snap::{SnapConfig, SnapContext, SnapEngine, SnapExclusions};
use super::soft_select::SoftSelectionConfig;
pub use state::Tracked;
use state::{BeforeInput, CageDependencies, Observed};

mod breakdown;
mod cage;
mod command;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoundsScope {
    /// All committed tracks, including hidden and collapsed tracks.
    Document,
    /// Expanded matching rows, including rows outside the viewport.
    Filtered,
    /// Selected objects and whole selected tracks, excluding hidden subtrees.
    Selection,
}
mod dispatch;
mod markers;
mod navigation;
use markers::MarkerDrag;
mod pointer;
mod policy;
mod press;
mod projection;
mod publication;
mod query;
pub(crate) mod state;

#[cfg(test)]
mod authoring_tests;

use super::input::{CaptureEffect, HistoryCommand, PendingAction};
use crate::transaction::{CommitKind, CommitSummary};
use breakdown::finish_breakdown;
pub use policy::SessionPreferences;
pub use query::PaneQuery;

/// Independent interaction state for one view. The host assigns a unique session ID and
/// passes the same document on each call. All positions are local to the timeline canvas.
#[derive(Debug)]
pub struct TimelineSession {
    id: SessionId,
    pub viewport: Viewport2D,
    playback: PlaybackController,
    work_range: Option<TickRange>,
    pub selection: Tracked<SelectionSet>,
    row_height_overrides: Tracked<Vec<(TrackId, f32)>>,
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
    pub tool_mode: EditToolMode,
    pub retime_pivot_mode: RetimePivotMode,
    pub follow_active_preview: bool,
    pub shift_click_behavior: ShiftClickBehavior,
    pub frame_key_behavior: FrameKeyBehavior,
    /// Input bindings and gesture policy, including the distance before preview activation.
    pub profile: InteractionProfile,
    pub key_map: super::KeyMap,
    snap_overrides: super::snap::SnapOverrides,
    capabilities: Caps,
    remembered_loop: Option<TickRange>,
    rows: RefCell<PaneRows>,
    selection_order: RefCell<Vec<usize>>,
    grouped: RefCell<super::hit::GroupedKeys>,
    runtime_token: u64,
    gesture_token: u64,
    observed: Observed,
    cage_dependencies: Cell<Option<CageDependencies>>,
    cage_logical: RefCell<LogicalCage>,
    cage_screen: Cell<Option<crate::view::Viewport2D>>,
    binding: Option<DocumentStamp>,
    gesture: Option<Gesture>,
    awaiting_commit: bool,
    pending_capture_release: Option<PointerButton>,
    snap: SnapEngine,
    guide: Option<SnapGuide>,
    value_guide: Option<ValueSnapGuide>,
    selection_rect: Option<SelectionRectPx>,
    cage: Cell<Option<RetimeCageBounds>>,
    hovered: Option<crate::HoverTarget>,
    cursor: CursorHint,
    hover_time: Option<Tick>,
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
pub(super) enum PendingKind {
    Curve {
        focus: TrackId,
        action: CurveAction,
        keys: Vec<(TrackId, KeyId)>,
    },
    DuplicateKeys {
        focus: TrackId,
        anchor: Tick,
        value: Option<f64>,
        keys: Vec<(TrackId, KeyId)>,
        column_tick: Tick,
    },
    Marker {
        track: TrackId,
        marker: MarkerId,
        edge: Option<super::MarkerEdge>,
    },
    #[cfg(feature = "nle")]
    Clip {
        track: TrackId,
        clip: ClipId,
        edge: Option<super::ClipEdge>,
        modifiers: Modifiers,
        tool_mode: EditToolMode,
        kind: GestureKind,
        cursor: CursorHint,
    },
    Marquee {
        row: Option<TrackId>,
        intent: SelectionIntent,
    },
}

#[derive(Debug)]
pub(super) struct PendingDrag {
    pub stamp: crate::PublicationStamp,
    pub view: ReadView,
    pub preview: Option<crate::PreviewStamp>,
    pub selection: u64,
    pub saved_selection: Option<(SelectionSet, u64)>,
    pub capabilities: Caps,
    pub origin: Point,
    pub kind: PendingKind,
}

#[derive(Debug)]
enum Gesture {
    Pending(PendingDrag),
    Scrub,
    Pan,
    Marquee(Marquee),
    Curve(CurveDrag),
    DuplicateKeys(DuplicateKeysDrag),
    Marker(MarkerDrag),
    Breakdown {
        lease: LeaseId,
        changed: bool,
        factor: f64,
    },
    #[cfg(feature = "nle")]
    Clip {
        drag: ClipDrag,
        origin: Point,
        cursor: CursorHint,
    },
}

impl TimelineSession {
    pub const fn playback(&self) -> &PlaybackController {
        &self.playback
    }
    pub fn playback_mut(&mut self) -> &mut PlaybackController {
        &mut self.playback
    }
    pub const fn playhead_seek_revision(&self) -> u64 {
        self.playback.revisions().seek
    }
    pub const fn transport_revisions(&self) -> super::TransportRevisions {
        self.playback.revisions()
    }
    pub const fn last_seek_cause(&self) -> Option<super::SeekCause> {
        self.playback.last_seek_cause()
    }
    /// Host-defined working extent, independent of looping and the current viewport.
    pub const fn work_range(&self) -> Option<TickRange> {
        self.work_range
    }
    pub fn set_work_range(&mut self, range: Option<TickRange>) {
        self.work_range = range;
    }

    pub fn new(id: SessionId, viewport: Viewport2D) -> Self {
        let session = Self {
            id,
            viewport,
            playback: PlaybackController::default(),
            work_range: None,
            selection: Tracked::default(),
            row_height_overrides: Tracked::default(),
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
            tool_mode: EditToolMode::default(),
            retime_pivot_mode: RetimePivotMode::default(),
            follow_active_preview: false,
            shift_click_behavior: ShiftClickBehavior::default(),
            frame_key_behavior: FrameKeyBehavior::default(),
            profile: InteractionProfile::default(),
            key_map: super::KeyMap::default(),
            snap_overrides: super::snap::SnapOverrides::default(),
            capabilities: Caps::full(),
            remembered_loop: None,
            rows: RefCell::default(),
            selection_order: RefCell::default(),
            grouped: RefCell::default(),
            runtime_token: state::token(),
            gesture_token: 0,
            observed: Observed::default(),
            cage_dependencies: Cell::new(None),
            cage_logical: RefCell::default(),
            cage_screen: Cell::new(None),
            binding: None,
            gesture: None,
            awaiting_commit: false,
            pending_capture_release: None,
            snap: SnapEngine::new(),
            guide: None,
            value_guide: None,
            selection_rect: None,
            cage: Cell::new(None),
            hovered: None,
            cursor: CursorHint::Default,
            hover_time: None,
            last_pointer: None,
            last_modifiers: Modifiers::default(),
        };
        session.revisions();
        session
    }

    pub const fn id(&self) -> SessionId {
        self.id
    }

    /// Canonical cursor hint for this session, matching `InteractionSnapshot::cursor`.
    pub const fn cursor_hint(&self) -> CursorHint {
        self.cursor
    }

    /// Clears transient hover target, hover timestamp, and resets the cursor hint to `Default`.
    pub fn clear_hover(&mut self) {
        self.hovered = None;
        self.hover_time = None;
        self.cursor = CursorHint::Default;
    }

    /// True when the session has frozen an active preview/overlay gesture awaiting host approval.
    pub const fn is_awaiting_commit(&self) -> bool {
        self.awaiting_commit
    }

    /// Freezes the current active gesture for external host approval, releasing pointer capture
    /// while preserving live preview / duplicate-ghost overlays until accept or reject.
    pub fn enter_awaiting_commit(&mut self) -> bool {
        if self.gesture.is_some() {
            self.awaiting_commit = true;
            self.cursor = CursorHint::Default;
            true
        } else {
            false
        }
    }

    /// True when the active gesture is still a `Pending` press and `pointer_px` does not cross
    /// the drag activation threshold (so releasing at `pointer_px` is a plain click, not a mutation).
    pub fn is_pending_below_threshold(&self, pointer_px: (f32, f32)) -> bool {
        let Some(Gesture::Pending(pending)) = &self.gesture else {
            return false;
        };
        let threshold = self.profile.drag_threshold_px;
        let dist = libm::hypotf(
            pointer_px.0 - pending.origin.0,
            pointer_px.1 - pending.origin.1,
        );
        dist < threshold
            || (threshold == 0.0
                && matches!(pending.kind, PendingKind::DuplicateKeys { .. })
                && dist == 0.0)
    }

    /// Plans the atomic duplicate-keys delta from an active `DuplicateKeys` gesture without
    /// consuming the frozen overlay state.
    pub fn plan_duplicate_commit(
        &self,
        doc: &TimelineDoc,
    ) -> Result<Option<crate::transaction::EditDelta>> {
        let Some(Gesture::DuplicateKeys(drag)) = &self.gesture else {
            return Ok(None);
        };
        drag.plan_delta(doc, self.key_collision_policy)
    }

    /// Zero-allocation query returning real-time drag HUD feedback during active edits.
    pub fn active_drag_feedback(&self) -> Option<ActiveDragFeedback> {
        let anchor = self.last_pointer.unwrap_or((0.0, 0.0));
        let kind = match self.gesture.as_ref()? {
            Gesture::Curve(drag) => drag.feedback(),
            Gesture::DuplicateKeys(drag) => drag.feedback(),
            Gesture::Marker(drag) => drag.feedback(),
            Gesture::Breakdown { factor, .. } => DragFeedbackKind::Breakdown { factor: *factor },
            #[cfg(feature = "nle")]
            Gesture::Clip { drag, .. } => drag.feedback(),
            Gesture::Pending(_) | Gesture::Scrub | Gesture::Pan | Gesture::Marquee(_) => {
                return None;
            }
        };
        Some(ActiveDragFeedback {
            anchor_px: [anchor.0, anchor.1],
            kind,
        })
    }
}

impl Gesture {
    fn lease(&self) -> Option<LeaseId> {
        match self {
            Self::Curve(drag) => Some(drag.lease),
            Self::Marker(drag) => Some(drag.lease),
            #[cfg(feature = "nle")]
            Self::Clip { drag, .. } => drag.lease,
            Self::Breakdown { lease, .. } => Some(*lease),
            _ => None,
        }
    }

    fn cursor(&self) -> CursorHint {
        match self {
            Self::Pending(pending) => match &pending.kind {
                PendingKind::Marquee { .. } => CursorHint::Crosshair,
                PendingKind::Marker { edge: Some(_), .. } => CursorHint::ResizeEw,
                #[cfg(feature = "nle")]
                PendingKind::Clip { cursor, .. } => *cursor,
                PendingKind::Curve {
                    action: CurveAction::Cage { handle, .. },
                    ..
                } => cage_cursor(*handle),
                PendingKind::Curve { .. }
                | PendingKind::DuplicateKeys { .. }
                | PendingKind::Marker { edge: None, .. } => CursorHint::Grabbing,
            },
            Self::Marquee(_) => CursorHint::Crosshair,
            Self::Curve(drag) => match drag.action {
                CurveAction::Cage { handle, .. } => cage_cursor(handle),
                _ => CursorHint::Grabbing,
            },
            Self::DuplicateKeys(_) => CursorHint::Grabbing,
            #[cfg(feature = "nle")]
            Self::Clip { cursor, .. } => *cursor,
            Self::Marker(drag) => {
                if drag.edge.is_some() {
                    CursorHint::ResizeEw
                } else {
                    CursorHint::Grabbing
                }
            }
            Self::Pan => CursorHint::AllScroll,
            Self::Scrub | Self::Breakdown { .. } => CursorHint::Grabbing,
        }
    }
}

fn hint(target: HitTarget) -> CursorHint {
    match target {
        HitTarget::Key { keys, .. } if keys.primary == EPHEMERAL_KEY => CursorHint::Default,
        HitTarget::ClipEdge { .. } | HitTarget::MarkerEdge { .. } => CursorHint::ResizeEw,
        HitTarget::RetimeCageHandle(handle) => cage_cursor(handle),
        HitTarget::Playhead
        | HitTarget::Key { .. }
        | HitTarget::SummaryKey { .. }
        | HitTarget::TangentHandle { .. }
        | HitTarget::Marker { .. }
        | HitTarget::ClipBody { .. } => CursorHint::Grab,
        HitTarget::CurveSegment { .. } | HitTarget::Empty | HitTarget::TrackRow { .. } => {
            CursorHint::Crosshair
        }
        HitTarget::Ruler => CursorHint::Default,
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

impl TimelineSession {
    pub const fn hovered(&self) -> Option<crate::HoverTarget> {
        self.hovered
    }
    pub fn hovered_key(&self) -> Option<(TrackId, KeyId)> {
        self.hovered.and_then(crate::HoverTarget::key)
    }
    pub fn hovered_clip(&self) -> Option<ClipId> {
        self.hovered.and_then(crate::HoverTarget::clip)
    }
}
