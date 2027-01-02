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
    ClipMediaBounds, CurveIsolationMode, GhostCurveSnapshot, RazorPreview, RetimeCageBounds,
    RippleGhostClip, SelectionRectPx, SnapGuide, TrackVisibility, ValueSnapGuide, ViewOverlayInput,
    Viewport2D,
};

pub use crate::view::TrackFilter;

#[cfg(feature = "nle")]
use super::clip_gesture::{ClipAction, ClipDrag};
use super::curve_gesture::{
    CurveAction, CurveDrag, CurveStart, DuplicateKeysDrag, PreparedCurveDrag,
};
use super::geometry::{
    Geometry, Point, editable, in_pane, rounded_delta, selection_rect, world_drag_x,
};
use super::hit::{CageHandle, HitRadii, HitTarget, HitTest, LoopEdge};
use super::input::{
    AutoKeyMode, EditPolicy, FrameKeyBehavior, GestureCancellation, GestureKind,
    ShiftClickBehavior, TimeExtendSide,
};
use super::input::{
    CursorHint, InputOutcome, LeaseEvent, Modifiers, PlayheadFollowMode, PointerButton,
    RepaintHint, TimelineInput, TimelineKey, WheelGranularity,
};
use super::motion::ViewportAnimator;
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
    /// Pane-local pinned curve tracks that remain visible in the Graph Editor regardless of selection.
    pub pinned_curves: Tracked<Vec<TrackId>>,
    /// Pane-local sticky top rows frozen at the top of the `DopeSheet` and Outliner.
    pub pinned_rows: Tracked<Vec<TrackId>>,
    /// Graph Editor curve focus/isolation mode for this pane.
    pub curve_isolation: CurveIsolationMode,
    /// Pane-local Auto-Key recording policy consulted by host property-change hooks.
    pub auto_key_mode: AutoKeyMode,
    ghost_curves: Tracked<Vec<GhostCurveSnapshot>>,
    /// Toggle visibility of captured session ghost reference curves without clearing them.
    pub ghost_curves_visible: bool,
    /// Optional parent subsequence active range in child-local ticks for dimmed outer curtains.
    context_range: Option<TickRange>,
    /// Toggle direct on-clip `TimeWarp` key overlays for curves with `ClipTimeWarp::Curve`.
    pub show_clip_warp_overlay: bool,
    razor_preview: Option<RazorPreview>,
    clip_media_bounds: Option<ClipMediaBounds>,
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
    pub follow_mode: PlayheadFollowMode,
    follow_suspended_at_state_rev: Option<u64>,
    viewport_animator: ViewportAnimator,
    last_drag_direction: core::cmp::Ordering,
    last_drag_viewport: Option<Viewport2D>,
    pub follow_active_preview: bool,
    pub shift_click_behavior: ShiftClickBehavior,
    pub frame_key_behavior: FrameKeyBehavior,
    /// Input bindings and gesture policy, including the distance before preview activation.
    pub profile: InteractionProfile,
    pub key_map: super::KeyMap,
    snap_overrides: super::snap::SnapOverrides,
    capabilities: Caps,
    rows: RefCell<PaneRows>,
    rows_gen: Cell<u64>,
    sticky_rows: RefCell<crate::view::StickyRowLayout>,
    ruler_marker_scratch: RefCell<Vec<crate::view::summary::RulerMarkerLayout>>,
    selection_order: RefCell<Vec<usize>>,
    grouped: RefCell<super::hit::GroupedKeys>,
    spatial: RefCell<super::spatial::GraphSpatialIndex>,
    runtime_token: u64,
    gesture_token: u64,
    observed: Observed,
    cage_dependencies: Cell<Option<CageDependencies>>,
    cage_logical: RefCell<LogicalCage>,
    cage_screen: Cell<Option<crate::view::Viewport2D>>,
    binding: Option<DocumentStamp>,
    gesture: GestureLifecycle,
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
    ClipFade {
        track: TrackId,
        clip: ClipId,
        side: crate::nle::FadeSide,
    },
    LoopRange {
        edge: Option<LoopEdge>,
        begin_range: TickRange,
        begin_loop_rev: u64,
    },
    WorkRange {
        edge: Option<LoopEdge>,
        begin_range: TickRange,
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
    pub origin_tick: TickReal,
    pub begin_viewport: Viewport2D,
    pub kind: PendingKind,
}

#[derive(Debug)]
pub(super) struct ClipFadeDrag {
    pub lease: Option<LeaseId>,
    pub begin_stamp: crate::PublicationStamp,
    pub track: TrackId,
    pub clip: ClipId,
    pub side: crate::nle::FadeSide,
    pub origin: Point,
    pub origin_tick: TickReal,
    pub begin_viewport: Viewport2D,
    pub begin_clip: crate::model::Clip,
    pub current_fades: crate::model::ClipFades,
    pub changed: bool,
}

impl ClipFadeDrag {
    pub fn feedback(&self) -> DragFeedbackKind {
        let env = match self.side {
            crate::nle::FadeSide::Incoming => self.current_fades.incoming,
            crate::nle::FadeSide::Outgoing => self.current_fades.outgoing,
        };
        DragFeedbackKind::ClipFade {
            side: self.side,
            duration: env.map_or(Tick::ZERO, |f| f.duration),
            curve: env.map_or(crate::FadeCurve::Linear, |f| f.curve),
        }
    }
}

#[derive(Debug)]
pub(super) struct LoopRangeDrag {
    pub edge: Option<LoopEdge>,
    pub origin: Point,
    pub origin_tick: TickReal,
    pub begin_viewport: Viewport2D,
    pub begin_range: TickRange,
    pub begin_loop_rev: u64,
    pub current_range: TickRange,
    pub changed: bool,
}

impl LoopRangeDrag {
    pub fn feedback(&self) -> DragFeedbackKind {
        DragFeedbackKind::LoopRange {
            start: self.current_range.start(),
            end: self.current_range.end(),
        }
    }
}

#[derive(Debug)]
pub(super) struct WorkRangeDrag {
    pub edge: Option<LoopEdge>,
    pub origin: Point,
    pub origin_tick: TickReal,
    pub begin_viewport: Viewport2D,
    pub begin_range: TickRange,
    pub current_range: TickRange,
    pub changed: bool,
}

impl WorkRangeDrag {
    pub fn feedback(&self) -> DragFeedbackKind {
        DragFeedbackKind::WorkRange {
            start: self.current_range.start(),
            end: self.current_range.end(),
        }
    }
}

#[derive(Debug)]
pub(super) struct TimeExtendGesture {
    pub lease: LeaseId,
    pub side: TimeExtendSide,
    pub pivot: Tick,
    pub min_overflow_delta: i64,
    pub max_overflow_delta: i64,
    pub min_order_delta: i64,
    pub max_order_delta: i64,
    pub delta_ticks: i64,
    pub changed: bool,
    pub curve_tracks: Vec<TrackId>,
}

impl TimeExtendGesture {
    pub fn feedback(&self) -> DragFeedbackKind {
        DragFeedbackKind::TimeExtend {
            pivot: self.pivot,
            side: self.side,
            delta: Tick(self.delta_ticks),
        }
    }
}

/// Compile-time state machine making `gesture == None && awaiting_commit == true` unrepresentable.
#[derive(Debug, Default)]
enum GestureLifecycle {
    #[default]
    Idle,
    Active(Gesture),
    Frozen(Gesture),
}

impl GestureLifecycle {
    #[inline]
    pub const fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    #[inline]
    pub const fn is_present(&self) -> bool {
        !self.is_idle()
    }

    #[inline]
    pub const fn is_frozen(&self) -> bool {
        matches!(self, Self::Frozen(_))
    }

    #[inline]
    pub const fn as_ref(&self) -> Option<&Gesture> {
        match self {
            Self::Idle => None,
            Self::Active(g) | Self::Frozen(g) => Some(g),
        }
    }

    #[inline]
    pub fn as_mut_active(&mut self) -> Option<&mut Gesture> {
        match self {
            Self::Active(g) => Some(g),
            Self::Idle | Self::Frozen(_) => None,
        }
    }

    #[inline]
    pub fn set_active(&mut self, gesture: Gesture) {
        *self = Self::Active(gesture);
    }

    #[inline]
    pub fn take(&mut self) -> Option<Gesture> {
        match core::mem::replace(self, Self::Idle) {
            Self::Idle => None,
            Self::Active(g) | Self::Frozen(g) => Some(g),
        }
    }

    #[inline]
    pub fn freeze(&mut self) -> bool {
        match core::mem::replace(self, Self::Idle) {
            Self::Idle => false,
            Self::Active(g) | Self::Frozen(g) => {
                *self = Self::Frozen(g);
                true
            }
        }
    }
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
    ClipFade(ClipFadeDrag),
    LoopRange(LoopRangeDrag),
    WorkRange(WorkRangeDrag),
    TimeExtend(TimeExtendGesture),
    Breakdown {
        lease: LeaseId,
        changed: bool,
        factor: f64,
    },
    CurveSculpt {
        lease: LeaseId,
        mode: super::CurveSculptMode,
        factor: f64,
        last_applied_factor: Option<f64>,
        keys: Vec<(TrackId, KeyId)>,
        tracks: Vec<TrackId>,
        updates: Vec<(TrackId, KeyId, crate::model::CurveKey)>,
        track_updates: Vec<(KeyId, crate::model::CurveKey)>,
        track_key_ids: Vec<KeyId>,
        changed: bool,
    },
    #[cfg(feature = "nle")]
    Clip {
        drag: ClipDrag,
        begin_stamp: crate::PublicationStamp,
        origin: Point,
        origin_tick: TickReal,
        begin_viewport: Viewport2D,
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

    /// Captured ephemeral ghost reference curves for this pane.
    pub fn ghost_curves(&self) -> &[GhostCurveSnapshot] {
        &self.ghost_curves
    }

    /// Validates and atomically replaces captured ephemeral ghost reference curves for this pane.
    /// Enforces `GhostCurveSnapshot::MAX_TRACKS` (64) and `MAX_TOTAL_KEYS` (200,000).
    pub fn set_ghost_curves(&mut self, snapshots: Vec<GhostCurveSnapshot>) -> Result<()> {
        if snapshots.len() > GhostCurveSnapshot::MAX_TRACKS {
            return Err(CoreError::CapacityExceeded {
                required: snapshots.len(),
                available: GhostCurveSnapshot::MAX_TRACKS,
            });
        }
        let mut total_keys = 0usize;
        for snap in &snapshots {
            snap.validate()?;
            total_keys = total_keys
                .checked_add(snap.times.len())
                .ok_or(CoreError::ArithmeticOverflow)?;
            if total_keys > GhostCurveSnapshot::MAX_TOTAL_KEYS {
                return Err(CoreError::CapacityExceeded {
                    required: total_keys,
                    available: GhostCurveSnapshot::MAX_TOTAL_KEYS,
                });
            }
        }
        *self.ghost_curves = snapshots;
        Ok(())
    }

    /// Drop all captured ghost reference curves in this pane.
    pub fn clear_ghost_curves(&mut self) {
        self.ghost_curves.update(|list| {
            let had = !list.is_empty();
            list.clear();
            had
        });
    }

    /// Captures immutable Ghost reference snapshots of the requested scalar curve tracks
    /// (deduplicated; ignores non-curve tracks), enforcing `MAX_TRACKS` (64) and `MAX_TOTAL_KEYS` (200k).
    pub fn capture_ghost_curves(&mut self, doc: &TimelineDoc, tracks: &[TrackId]) -> Result<usize> {
        self.check_document(doc)?;
        let mut valid_tracks = Vec::new();
        let mut seen = alloc::collections::BTreeSet::new();
        let mut total_keys = 0usize;
        for &track in tracks {
            if !seen.insert(track) {
                continue;
            }
            let Ok(curve) = doc.curve_track(track) else {
                continue;
            };
            if valid_tracks.len() >= GhostCurveSnapshot::MAX_TRACKS {
                return Err(CoreError::CapacityExceeded {
                    required: valid_tracks.len() + 1,
                    available: GhostCurveSnapshot::MAX_TRACKS,
                });
            }
            total_keys = total_keys
                .checked_add(curve.times().len())
                .ok_or(CoreError::ArithmeticOverflow)?;
            if total_keys > GhostCurveSnapshot::MAX_TOTAL_KEYS {
                return Err(CoreError::CapacityExceeded {
                    required: total_keys,
                    available: GhostCurveSnapshot::MAX_TOTAL_KEYS,
                });
            }
            valid_tracks.push(track);
        }
        let mut captured = Vec::with_capacity(valid_tracks.len());
        for track in valid_tracks {
            let curve = doc.curve_track(track)?;
            let mut pre_values = Vec::new();
            for (dense, &key_id) in curve.dense_to_key().iter().enumerate() {
                if let Some(pv) = curve.pre_value_by_key(key_id) {
                    pre_values.push((dense, pv));
                }
            }
            captured.push(GhostCurveSnapshot {
                track_id: track,
                source_doc_id: doc.doc_id(),
                source_instance: doc.instance_id(),
                key_ids: curve.dense_to_key().to_vec(),
                times: curve.times().to_vec(),
                values: curve.values().to_vec(),
                tangents: curve.tangents().to_vec(),
                pre_values,
                default_value: curve.default_value(),
                pre_extrapolation: curve.pre_extrapolation,
                post_extrapolation: curve.post_extrapolation,
                modifiers: curve.modifiers().to_vec(),
            });
        }
        let count = captured.len();
        self.set_ghost_curves(captured)?;
        self.ghost_curves_visible = true;
        Ok(count)
    }

    /// Toggles visibility of captured ghost reference curves without clearing them.
    pub fn toggle_ghost_curves(&mut self) -> bool {
        self.ghost_curves_visible = !self.ghost_curves_visible;
        self.ghost_curves_visible
    }

    /// Plans a one-way atomic `EditDelta` restoring `track` from its captured ghost snapshot, if present.
    pub fn restore_ghost_curve_plan(
        &self,
        doc: &TimelineDoc,
        track: TrackId,
    ) -> Result<Option<EditDelta>> {
        self.check_document(doc)?;
        let Some(ghost) = self.ghost_curves.iter().find(|g| g.track_id == track) else {
            return Ok(None);
        };
        super::ops::plan_restore_ghost_curve(doc, ghost).map(Some)
    }

    /// Toggles whether `track` is pinned in this pane's Graph Editor pin list.
    /// Returns `true` if the track is now pinned.
    pub fn toggle_pin_curve(&mut self, track: TrackId) -> bool {
        let mut now_pinned = false;
        self.pinned_curves.update(|list| {
            if let Some(pos) = list.iter().position(|&id| id == track) {
                list.remove(pos);
                now_pinned = false;
            } else {
                list.push(track);
                now_pinned = true;
            }
            true
        });
        now_pinned
    }

    /// Clears all pane-local pinned curves.
    pub fn clear_pinned_curves(&mut self) {
        self.pinned_curves.update(|list| {
            let had = !list.is_empty();
            list.clear();
            had
        });
    }

    /// Toggles pane-local sticky top-row pinning for `track` in DopeSheet/Outliner views.
    pub fn toggle_pin_row(&mut self, track: TrackId) -> bool {
        let mut now_pinned = false;
        self.pinned_rows.update(|list| {
            if let Some(pos) = list.iter().position(|&id| id == track) {
                list.remove(pos);
                now_pinned = false;
            } else {
                list.push(track);
                now_pinned = true;
            }
            true
        });
        now_pinned
    }

    /// Returns `true` when `track` is pinned in this pane's sticky top-row band.
    #[inline]
    pub fn is_row_pinned(&self, track: TrackId) -> bool {
        self.pinned_rows.contains(&track)
    }

    /// Replaces this pane's sticky top-row pin list (deduplicating in order).
    pub fn set_pinned_rows(&mut self, tracks: &[TrackId]) {
        self.pinned_rows.update(|list| {
            let mut next = Vec::with_capacity(tracks.len());
            for &id in tracks {
                if !next.contains(&id) {
                    next.push(id);
                }
            }
            if *list == next {
                return false;
            }
            *list = next;
            true
        });
    }

    /// Clears all pane-local sticky top-row pins.
    pub fn clear_pinned_rows(&mut self) {
        self.pinned_rows.update(|list| {
            let had = !list.is_empty();
            list.clear();
            had
        });
    }

    /// Updates this pane's Graph Editor curve isolation mode.
    pub fn set_curve_isolation(&mut self, mode: CurveIsolationMode) {
        self.curve_isolation = mode;
    }

    /// Active parent subsequence window in child-local ticks, when drilled into a subsequence.
    pub const fn context_range(&self) -> Option<TickRange> {
        self.context_range
    }

    /// Set or clear the parent subsequence active window in child-local ticks.
    pub fn set_context_range(&mut self, range: Option<TickRange>) {
        self.context_range = range;
    }

    /// Snapped Razor / Blade hover preview line when `EditToolMode::Razor` is active.
    pub const fn razor_preview(&self) -> Option<RazorPreview> {
        self.razor_preview
    }

    /// Available media handle bounds during an active Slip / Trim / Roll gesture.
    pub const fn clip_media_bounds(&self) -> Option<ClipMediaBounds> {
        self.clip_media_bounds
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
            pinned_curves: Tracked::default(),
            pinned_rows: Tracked::default(),
            curve_isolation: CurveIsolationMode::default(),
            auto_key_mode: AutoKeyMode::default(),
            ghost_curves: Tracked::default(),
            ghost_curves_visible: true,
            context_range: None,
            show_clip_warp_overlay: false,
            razor_preview: None,
            clip_media_bounds: None,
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
            follow_mode: PlayheadFollowMode::default(),
            follow_suspended_at_state_rev: None,
            viewport_animator: ViewportAnimator::default(),
            last_drag_direction: core::cmp::Ordering::Equal,
            last_drag_viewport: None,
            follow_active_preview: false,
            shift_click_behavior: ShiftClickBehavior::default(),
            frame_key_behavior: FrameKeyBehavior::default(),
            profile: InteractionProfile::default(),
            key_map: super::KeyMap::default(),
            snap_overrides: super::snap::SnapOverrides::default(),
            capabilities: Caps::full(),
            rows: RefCell::default(),
            rows_gen: Cell::new(0),
            sticky_rows: RefCell::default(),
            ruler_marker_scratch: RefCell::default(),
            selection_order: RefCell::default(),
            grouped: RefCell::default(),
            spatial: RefCell::default(),
            runtime_token: state::token(),
            gesture_token: 0,
            observed: Observed::default(),
            cage_dependencies: Cell::new(None),
            cage_logical: RefCell::default(),
            cage_screen: Cell::new(None),
            binding: None,
            gesture: GestureLifecycle::Idle,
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

    /// Clears transient hover target, hover timestamp, razor guide, and resets cursor hint.
    pub fn clear_hover(&mut self) {
        self.hovered = None;
        self.hover_time = None;
        self.razor_preview = None;
        self.cursor = CursorHint::Default;
    }

    /// True when the session has frozen an active preview/overlay gesture awaiting host approval.
    pub const fn is_awaiting_commit(&self) -> bool {
        self.gesture.is_frozen()
    }

    /// Unified exit transition for every gesture path, clearing overlays/hover, resetting the
    /// lifecycle to `Idle`, and optionally queueing a pointer capture release.
    fn end_gesture(&mut self, release_capture: Option<PointerButton>) -> Option<Gesture> {
        let ended = self.gesture.take();
        if let Some(button) = release_capture {
            self.pending_capture_release = Some(button);
        }
        self.hovered = None;
        self.clear_drag_overlays();
        ended
    }

    /// Immediately stops any in-flight smooth viewport transition (wheel zoom, frame, page follow).
    pub fn interrupt_viewport_animation(&mut self) {
        self.viewport_animator.interrupt();
    }

    /// Stops only an in-flight horizontal (time) viewport animation, preserving Y animations.
    pub fn interrupt_viewport_x(&mut self) {
        self.viewport_animator.interrupt_x();
    }

    /// Stops only an in-flight vertical (value) viewport animation, preserving X animations.
    pub fn interrupt_viewport_y(&mut self) {
        self.viewport_animator.interrupt_y();
    }

    /// True while a smooth horizontal (time) viewport transition is actively stepping.
    pub fn is_viewport_x_animating(&self) -> bool {
        self.viewport_animator.x_active(self.viewport)
    }

    /// True while a smooth vertical (value) viewport transition is actively stepping.
    pub fn is_viewport_y_animating(&self) -> bool {
        self.viewport_animator.y_active(self.viewport)
    }

    /// True while any smooth viewport transition is actively stepping toward a target.
    pub fn is_viewport_animating(&self) -> bool {
        self.viewport_animator.is_active_for(self.viewport)
    }

    /// True when `PlayheadFollowMode` was temporarily yielded by manual pan/zoom/frame during the
    /// current playback run. Automatically resets whenever playback transitions (pause/play) even
    /// across `Shared`/`Group` peer clocks and idle periods.
    pub const fn is_follow_suspended(&self) -> bool {
        matches!(self.playback.state(), PlayState::Playing)
            && matches!(self.follow_suspended_at_state_rev, Some(rev) if rev == self.playback.revisions().state)
    }

    /// Temporarily yields `PlayheadFollowMode` for the current playback run if currently playing.
    pub fn suspend_follow_if_playing(&mut self) {
        if self.playback.state() == PlayState::Playing {
            self.follow_suspended_at_state_rev = Some(self.playback.revisions().state);
        }
    }

    /// Re-enables `PlayheadFollowMode` after a manual pan/zoom/frame suspension.
    pub fn resume_follow(&mut self) {
        self.follow_suspended_at_state_rev = None;
    }

    pub(super) fn is_edge_auto_pan_active(&self) -> bool {
        if self.gesture.is_frozen() {
            return false;
        }
        let Some(pointer) = self.last_pointer else {
            return false;
        };
        let eligible = match self.gesture.as_ref() {
            Some(Gesture::Curve(drag)) => match drag.action {
                CurveAction::Cage {
                    handle: CageHandle::Top | CageHandle::Bottom,
                    ..
                } => false,
                CurveAction::Move { .. }
                    if self.profile.shift_axis_lock
                        && self.last_modifiers.shift
                        && self
                            .viewport
                            .pane_y_ranges()
                            .graph
                            .is_some_and(|pane| in_pane(drag.origin.1, pane))
                        && (pointer.1 - drag.origin.1).abs()
                            > (pointer.0 - drag.origin.0).abs() =>
                {
                    false
                }
                _ => true,
            },
            Some(Gesture::DuplicateKeys(drag)) => {
                !(self.profile.shift_axis_lock
                    && self.last_modifiers.shift
                    && self
                        .viewport
                        .pane_y_ranges()
                        .graph
                        .is_some_and(|pane| in_pane(drag.origin.1, pane))
                    && (pointer.1 - drag.origin.1).abs() > (pointer.0 - drag.origin.0).abs())
            }
            Some(
                Gesture::Marker(_)
                | Gesture::Marquee(_)
                | Gesture::Scrub
                | Gesture::ClipFade(_)
                | Gesture::LoopRange(_)
                | Gesture::WorkRange(_),
            ) => true,
            #[cfg(feature = "nle")]
            Some(Gesture::Clip { .. }) => true,
            _ => false,
        };
        if !eligible {
            return false;
        }
        let vx = super::motion::edge_auto_pan_velocity_x(
            self.profile.edge_auto_pan,
            &self.viewport,
            pointer,
        );
        vx != 0.0 && super::motion::remaining_pan_room_px(&self.viewport, vx > 0.0) > 0.0
    }

    /// View-only repaint hint (viewport animations and edge auto-pan, excluding playback clocks).
    pub fn view_repaint_hint(&self) -> RepaintHint {
        if self.is_viewport_animating() || self.is_edge_auto_pan_active() {
            RepaintHint::Continuous
        } else {
            RepaintHint::Idle
        }
    }

    /// Single scheduling source telling host event loops whether another frame is needed.
    pub fn repaint_hint(&self) -> RepaintHint {
        if (self.playback.state() == PlayState::Playing && self.playback.speed() != 0.0)
            || self.is_viewport_animating()
            || self.is_edge_auto_pan_active()
        {
            RepaintHint::Continuous
        } else {
            RepaintHint::Idle
        }
    }

    /// Advances clockless wall-clock UI view motion (`EdgeAutoPan` -> `ViewportAnimator` ->
    /// `PlayheadFollowMode`) by `dt_secs` seconds without advancing playback clocks.
    /// Operates independently of `playback.speed()`, reverse playback, pause state, and
    /// `EditCapabilities::TRANSPORT`.
    pub fn advance_view(
        &mut self,
        doc: &mut TimelineDoc,
        dt_secs: f64,
    ) -> PlanResult<InputOutcome> {
        self.advance_view_internal(doc, dt_secs, true, false)
    }

    /// Host-internal variant allowing multi-pane hosts to suppress redundant peer `PlayheadFollow`
    /// after a linked `TIME_WINDOW` push and preserve queued cross-pane `CaptureEffect::Release`.
    #[doc(hidden)]
    pub fn advance_view_for_host(
        &mut self,
        doc: &mut TimelineDoc,
        dt_secs: f64,
        allow_follow: bool,
    ) -> PlanResult<InputOutcome> {
        self.advance_view_internal(doc, dt_secs, allow_follow, true)
    }

    fn advance_view_internal(
        &mut self,
        doc: &mut TimelineDoc,
        dt_secs: f64,
        allow_follow: bool,
        preserve_capture_release: bool,
    ) -> PlanResult<InputOutcome> {
        if !dt_secs.is_finite() || dt_secs < 0.0 {
            return Err(CoreError::NonFiniteOrOutOfDomain("advance_view dt_secs").into());
        }
        let before = BeforeInput::capture(self, doc);
        let before_vp = self.viewport;
        let pre_existing_release = self.pending_capture_release.take();
        let mut outcome = InputOutcome {
            lease_event: self.sync_document(doc)?,
            ..InputOutcome::default()
        };
        let queued_release = if preserve_capture_release {
            self.pending_capture_release.take().or(pre_existing_release)
        } else {
            if self.pending_capture_release.is_none() {
                self.pending_capture_release = pre_existing_release;
            }
            None
        };

        // 1. Edge auto-panning (or linked-viewport resampling) during active drags.
        let mut resampled_drag = false;
        if dt_secs > 0.0
            && self.is_edge_auto_pan_active()
            && let Some(pointer) = self.last_pointer
        {
            let dx = super::motion::edge_auto_pan_dx(
                self.profile.edge_auto_pan,
                &self.viewport,
                pointer,
                dt_secs,
            );
            if dx != 0.0 {
                let prev_viewport = self.viewport;
                self.viewport_animator.interrupt_x();
                if self.viewport.pan_x(dx).is_ok() {
                    let drag_dir = if self.last_drag_direction != core::cmp::Ordering::Equal {
                        self.last_drag_direction
                    } else if dx > 0.0 {
                        core::cmp::Ordering::Greater
                    } else {
                        core::cmp::Ordering::Less
                    };
                    self.try_refresh_rows(doc)?;
                    if let Err(err) = self.apply_drag_sample(
                        doc,
                        pointer,
                        self.last_modifiers,
                        drag_dir,
                        &mut outcome,
                    ) {
                        self.viewport = prev_viewport;
                        if preserve_capture_release {
                            self.pending_capture_release = queued_release;
                        }
                        return Err(err);
                    }
                    resampled_drag = true;
                }
            }
        }
        if !resampled_drag
            && !self.gesture.is_frozen()
            && self
                .last_drag_viewport
                .is_some_and(|vp| vp != self.viewport)
            && let Some(pointer) = self.last_pointer
            && self.gesture.is_present()
        {
            self.try_refresh_rows(doc)?;
            if let Err(err) = self.apply_drag_sample(
                doc,
                pointer,
                self.last_modifiers,
                self.last_drag_direction,
                &mut outcome,
            ) {
                if preserve_capture_release {
                    self.pending_capture_release = queued_release;
                }
                return Err(err);
            }
        }

        // 2. Independent per-axis exponential viewport animator step.
        self.viewport_animator
            .step(&mut self.viewport, dt_secs, self.profile.reduced_motion)?;

        // 3. Playhead follow (only affects horizontal X axis; never interrupts independent Y anims).
        if allow_follow
            && self.follow_mode != PlayheadFollowMode::Off
            && !self.is_follow_suspended()
            && self.playback.state() == PlayState::Playing
            && self.gesture.is_idle()
            && self.viewport.validate().is_ok()
        {
            let playhead = self.playback.playhead();
            match self.follow_mode {
                PlayheadFollowMode::Off => {}
                PlayheadFollowMode::Continuous => {
                    self.viewport_animator.interrupt_x();
                    let raw_min = super::motion::offset_tick_real(
                        playhead,
                        -self.viewport.time_spanned * 0.5,
                    );
                    if let Ok(target_min) =
                        super::motion::clamp_time_min_for_span(raw_min, self.viewport.time_spanned)
                    {
                        let candidate = Viewport2D {
                            time_min: target_min,
                            ..self.viewport
                        };
                        if candidate.validate().is_ok() {
                            self.viewport = candidate;
                        }
                    }
                }
                PlayheadFollowMode::Page => {
                    let target_vp = self.viewport_animator.target_viewport(self.viewport);
                    if let Ok(target_max) = target_vp.time_max()
                        && (playhead < target_vp.time_min || playhead > target_max)
                    {
                        let leading_frac = if self.playback.speed() < 0.0 {
                            0.85
                        } else {
                            0.15
                        };
                        let raw_min = super::motion::offset_tick_real(
                            playhead,
                            -target_vp.time_spanned * leading_frac,
                        );
                        if self
                            .viewport_animator
                            .set_target_x(
                                &mut self.viewport,
                                raw_min,
                                target_vp.time_spanned,
                                None,
                                super::motion::FRAME_TAU_SECS,
                                self.profile.reduced_motion,
                            )
                            .is_ok()
                            && !self.profile.reduced_motion
                            && dt_secs > 0.0
                        {
                            let _ = self
                                .viewport_animator
                                .step(&mut self.viewport, dt_secs, false);
                        }
                    }
                }
            }
        }

        if self.gesture.is_present() {
            outcome.cursor = self.cursor;
        } else if self.viewport != before_vp {
            if let Some(pointer) = self.last_pointer {
                self.update_hover(doc, pointer, &mut outcome);
            } else {
                self.clear_hover();
            }
        }

        self.refresh_cage(doc);
        before.finish(self, doc, &mut outcome);
        if preserve_capture_release {
            self.pending_capture_release = queued_release;
            outcome.capture = CaptureEffect::NoChange;
        }
        outcome.repaint_hint = self.repaint_hint();
        outcome.needs_tick = outcome.repaint_hint.needs_tick();
        Ok(outcome)
    }

    /// Freezes the current active gesture for external host approval, releasing pointer capture
    /// while preserving live preview / duplicate-ghost overlays until accept or reject.
    pub fn enter_awaiting_commit(&mut self) -> bool {
        if self.gesture.freeze() {
            self.cursor = CursorHint::Default;
            true
        } else {
            false
        }
    }

    /// True when the active gesture is still a `Pending` press and `pointer_px` does not cross
    /// the drag activation threshold (so releasing at `pointer_px` is a plain click, not a mutation).
    pub fn is_pending_below_threshold(&self, pointer_px: (f32, f32)) -> bool {
        let Some(Gesture::Pending(pending)) = self.gesture.as_ref() else {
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
        let Some(Gesture::DuplicateKeys(drag)) = self.gesture.as_ref() else {
            return Ok(None);
        };
        drag.plan_delta(doc, self.key_collision_policy)
    }

    /// Opaque identity of the currently active gesture, or `0` when no gesture is active.
    pub const fn active_gesture_token(&self) -> u64 {
        if self.gesture.is_present() {
            self.gesture_token
        } else {
            0
        }
    }

    /// Plans the atomic `SetClipFades` delta from an active `ClipFade` gesture after verifying
    /// exact document publication stamp, track ownership, lock state, and `CLIP_EDIT` capability.
    pub fn plan_clip_fade_commit(
        &self,
        doc: &TimelineDoc,
    ) -> Result<Option<crate::transaction::EditDelta>> {
        let Some(Gesture::ClipFade(drag)) = self.gesture.as_ref() else {
            return Ok(None);
        };
        drag.begin_stamp.validate(doc.publication_stamp())?;
        if !self.capabilities.contains(Caps::CLIP_EDIT) || !editable(doc, drag.track) {
            return Err(CoreError::EditRejected("clip fade not editable"));
        }
        if doc.clip_owner(drag.clip) != Some(drag.track) {
            return Err(CoreError::InvalidHandle("clip"));
        }
        if !drag.changed {
            return Ok(None);
        }
        let mut delta = crate::transaction::EditDelta::new(
            doc,
            alloc::vec![crate::transaction::EditOp::SetClipFades {
                clip: drag.clip,
                fades: drag.current_fades,
            }],
        );
        delta.dirty_tracks.push(drag.track);
        Ok(Some(delta))
    }

    /// Plans the atomic clip `EditPlan` from an active `Clip` gesture without consuming the
    /// frozen reflow/overlay state (for `CommitPolicy::External` host approval).
    #[cfg(feature = "nle")]
    pub fn plan_clip_commit(&self, doc: &TimelineDoc) -> PlanResult<Option<EditPlan>> {
        let Some(Gesture::Clip {
            drag, begin_stamp, ..
        }) = self.gesture.as_ref()
        else {
            return Ok(None);
        };
        begin_stamp.validate(doc.publication_stamp())?;
        if !self.capabilities.contains(Caps::CLIP_EDIT) {
            return Err(CoreError::EditRejected("clip edits disabled").into());
        }
        if !self.capabilities.contains(Caps::MARKER_EDIT) && !drag.exclusions().markers.is_empty() {
            return Err(CoreError::EditRejected("marker edits disabled").into());
        }
        drag.finish(doc)
    }

    /// Zero-allocation query returning real-time drag HUD feedback during active edits.
    pub fn active_drag_feedback(&self) -> Option<ActiveDragFeedback> {
        let anchor = self.last_pointer.unwrap_or((0.0, 0.0));
        let kind = match self.gesture.as_ref()? {
            Gesture::Curve(drag) => drag.feedback(),
            Gesture::DuplicateKeys(drag) => drag.feedback(),
            Gesture::Marker(drag) => drag.feedback(),
            Gesture::ClipFade(drag) => drag.feedback(),
            Gesture::LoopRange(drag) => drag.feedback(),
            Gesture::WorkRange(drag) => drag.feedback(),
            Gesture::TimeExtend(drag) => drag.feedback(),
            Gesture::Breakdown { factor, .. } => DragFeedbackKind::Breakdown { factor: *factor },
            Gesture::CurveSculpt { mode, factor, .. } => DragFeedbackKind::CurveSculpt {
                mode: *mode,
                factor: *factor,
            },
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
            Self::ClipFade(drag) => drag.lease,
            Self::TimeExtend(drag) => Some(drag.lease),
            #[cfg(feature = "nle")]
            Self::Clip { drag, .. } => drag.lease,
            Self::Breakdown { lease, .. } | Self::CurveSculpt { lease, .. } => Some(*lease),
            _ => None,
        }
    }

    fn cursor(&self) -> CursorHint {
        match self {
            Self::Pending(pending) => match &pending.kind {
                PendingKind::Marquee { .. } => CursorHint::Crosshair,
                PendingKind::Marker { edge: Some(_), .. }
                | PendingKind::ClipFade { .. }
                | PendingKind::LoopRange { edge: Some(_), .. }
                | PendingKind::WorkRange { edge: Some(_), .. } => CursorHint::ResizeEw,
                #[cfg(feature = "nle")]
                PendingKind::Clip { cursor, .. } => *cursor,
                PendingKind::Curve {
                    action: CurveAction::Cage { handle, .. },
                    ..
                } => cage_cursor(*handle),
                PendingKind::Curve { .. }
                | PendingKind::DuplicateKeys { .. }
                | PendingKind::Marker { edge: None, .. }
                | PendingKind::LoopRange { edge: None, .. }
                | PendingKind::WorkRange { edge: None, .. } => CursorHint::Grabbing,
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
            Self::ClipFade(_) | Self::TimeExtend(_) => CursorHint::ResizeEw,
            Self::LoopRange(drag) => {
                if drag.edge.is_some() {
                    CursorHint::ResizeEw
                } else {
                    CursorHint::Grabbing
                }
            }
            Self::WorkRange(drag) => {
                if drag.edge.is_some() {
                    CursorHint::ResizeEw
                } else {
                    CursorHint::Grabbing
                }
            }
            Self::Pan => CursorHint::AllScroll,
            Self::Scrub | Self::Breakdown { .. } | Self::CurveSculpt { .. } => CursorHint::Grabbing,
        }
    }
}

fn hint(target: HitTarget) -> CursorHint {
    match target {
        HitTarget::Key { keys, .. } if keys.primary == EPHEMERAL_KEY => CursorHint::Default,
        HitTarget::ClipEdge { .. }
        | HitTarget::ClipFadeHandle { .. }
        | HitTarget::MarkerEdge { .. }
        | HitTarget::LoopRangeEdge { .. }
        | HitTarget::WorkRangeEdge { .. } => CursorHint::ResizeEw,
        HitTarget::RetimeCageHandle(handle) => cage_cursor(handle),
        HitTarget::Playhead
        | HitTarget::LoopRangeBody
        | HitTarget::WorkRangeBody
        | HitTarget::Key { .. }
        | HitTarget::SummaryKey { .. }
        | HitTarget::TangentHandle { .. }
        | HitTarget::Marker { .. }
        | HitTarget::ClipBody { .. }
        | HitTarget::ClipWarpKey { .. } => CursorHint::Grab,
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
