//! Renderer-independent input and the effects a timeline host can consume.

use crate::eval::EvalInterval;
use crate::id::{ClipId, DocumentStamp, LeaseId, PayloadId, TrackId};
use crate::model::KeyframeType;
use crate::model::preview::CommitProposal;
use crate::nle::EditPlan;
use crate::time::TickReal;
use crate::transaction::{CommitKind, CommitSummary};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub command: bool,
}

impl Modifiers {
    pub(super) const fn toggle(self) -> bool {
        self.ctrl || self.command
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PointerButton {
    Primary,
    Secondary,
    Middle,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TimelineKey {
    Escape,
    Delete,
    Space,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    KeyF,
    KeyZ,
    KeyY,
    KeyA,
    KeyC,
    KeyV,
    KeyD,
    KeyR,
    KeyK,
    KeyS,
    KeyI,
    KeyM,
    KeyL,
    KeyO,
    BracketLeft,
    BracketRight,
    Comma,
    Period,
    Plus,
    Minus,
    Zero,
    Backspace,
    F2,
    Tab,
}

/// Granularity of a pointer scroll/wheel event.
/// `Pixel` (trackpad / continuous gesture) applies in 0 ms; `Line` and `Page` (notched mouse
/// wheel) drive smooth zoom via the viewport animator unless `reduced_motion` is enabled.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum WheelGranularity {
    #[default]
    Pixel,
    Line,
    Page,
}

/// Playhead follow behavior during playback.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PlayheadFollowMode {
    #[default]
    Off,
    /// Pages the viewport when the playhead exits the visible window.
    Page,
    /// Keeps the playhead centered continuously while playing.
    Continuous,
}

/// Edge auto-panning parameters for drags near the left/right canvas margins.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EdgeAutoPanConfig {
    pub enabled: bool,
    pub margin_px: f32,
    pub max_speed_px_per_sec: f32,
}

impl Default for EdgeAutoPanConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            margin_px: 32.0,
            max_speed_px_per_sec: 480.0,
        }
    }
}

/// Single scheduling source telling host event loops whether another frame is required.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RepaintHint {
    #[default]
    Idle,
    Continuous,
    AfterMs(u32),
}

impl RepaintHint {
    #[inline]
    pub const fn needs_tick(self) -> bool {
        !matches!(self, Self::Idle)
    }

    #[inline]
    #[must_use]
    pub const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Continuous, _) | (_, Self::Continuous) => Self::Continuous,
            (Self::AfterMs(a), Self::AfterMs(b)) => {
                if a <= b {
                    Self::AfterMs(a)
                } else {
                    Self::AfterMs(b)
                }
            }
            (Self::AfterMs(a), Self::Idle) | (Self::Idle, Self::AfterMs(a)) => Self::AfterMs(a),
            (Self::Idle, Self::Idle) => Self::Idle,
        }
    }
}

/// Positions and wheel deltas use logical pixels in the viewport's canvas coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TimelineInput {
    PointerDown {
        button: PointerButton,
        pointer_px: (f32, f32),
        modifiers: Modifiers,
    },
    PointerDoubleClick {
        button: PointerButton,
        pointer_px: (f32, f32),
        modifiers: Modifiers,
    },
    PointerMove {
        pointer_px: (f32, f32),
        modifiers: Modifiers,
    },
    PointerUp {
        button: PointerButton,
        pointer_px: (f32, f32),
        modifiers: Modifiers,
    },
    Wheel {
        delta_x: f32,
        delta_y: f32,
        pointer_px: (f32, f32),
        modifiers: Modifiers,
        granularity: WheelGranularity,
    },
    KeyDown {
        key: TimelineKey,
        modifiers: Modifiers,
    },
    WindowBlur,
    TickDt(TickReal),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CursorHint {
    #[default]
    Default,
    Grab,
    Grabbing,
    ResizeEw,
    ResizeNs,
    ResizeNwse,
    ResizeNesw,
    Crosshair,
    Move,
    AllScroll,
    NotAllowed,
}

/// Real-time direct-manipulation feedback queried from an active [`super::TimelineSession`]
/// without allocating or mutating snapshot static layers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActiveDragFeedback {
    /// Canvas-local pointer anchor in logical pixels for positioning a live HUD capsule.
    pub anchor_px: [f32; 2],
    pub kind: DragFeedbackKind,
}

/// Interactive multi-key curve sculpting mode driven through local preview leases.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CurveSculptMode {
    /// Blends each contiguous selected run toward `lerp(left_neighbor, right_neighbor, factor)`.
    BreakdownSelection,
    /// `factor < 0` blends toward left neighbor; `factor > 0` blends toward right neighbor.
    BlendToNeighbor,
    /// Scales deviation from the linear chord between bounding neighbors (`1.0` = identity).
    PushPull,
    /// Blends each selected key toward `CurveTrack::default_value()`.
    BlendToDefault,
}

/// Specific clip manipulation mode carried by [`DragFeedbackKind::Clip`].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ClipEditKind {
    #[default]
    Move,
    TrimStart,
    TrimEnd,
    Roll,
    Slip,
    Slide,
    Ripple,
}

/// Strongly typed direct-manipulation payload for [`ActiveDragFeedback`].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DragFeedbackKind {
    MoveKeys {
        delta_ticks: i128,
        delta_value: Option<f64>,
    },
    Tangent {
        side: crate::view::TangentSide,
        dt: f64,
        dv: f64,
    },
    ScaleTime {
        pivot: Tick,
        factor: f64,
    },
    ScaleValue {
        pivot: f64,
        factor: f64,
    },
    SkewTime {
        delta_ticks: i128,
    },
    SkewValue {
        delta_value: f64,
    },
    Breakdown {
        factor: f64,
    },
    CurveSculpt {
        mode: CurveSculptMode,
        factor: f64,
    },
    MoveMarkers {
        delta_ticks: i128,
    },
    TrimMarker {
        delta_ticks: i128,
        duration: Tick,
    },
    Clip {
        action: ClipEditKind,
        delta_ticks: i128,
        duration: Tick,
        secondary_duration: Option<Tick>,
        source_in: Option<Tick>,
        feasibility: crate::nle::EditFeasibility,
        clamped_min: bool,
        clamped_max: bool,
    },
    ClipFade {
        side: crate::nle::FadeSide,
        duration: Tick,
        curve: crate::model::FadeCurve,
    },
    LoopRange {
        start: Tick,
        end: Tick,
    },
    WorkRange {
        start: Tick,
        end: Tick,
    },
    TimeExtend {
        pivot: Tick,
        side: TimeExtendSide,
        delta: Tick,
    },
}

/// Transition requested of the host's pointer capture for this event.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CaptureEffect {
    #[default]
    NoChange,
    Acquire(PointerButton),
    Release(PointerButton),
}

impl CaptureEffect {
    pub const fn from_transition(
        before: Option<PointerButton>,
        after: Option<PointerButton>,
    ) -> Self {
        match (before, after) {
            (Some(a), Some(b)) if a as u8 == b as u8 => Self::NoChange,
            (_, Some(b)) => Self::Acquire(b),
            (Some(b), None) => Self::Release(b),
            (None, None) => Self::NoChange,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryCommand {
    Undo,
    Redo,
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipboardCommand {
    Copy,
    PasteAtPlayhead,
}

/// A controlled event requests at most one publication.
#[non_exhaustive]
#[derive(Debug)]
pub enum PendingAction {
    Clipboard {
        command: ClipboardCommand,
        stamp: DocumentStamp,
        session: crate::id::SessionId,
        at_tick: crate::time::Tick,
        collision_policy: crate::model::preview::KeyCollisionPolicy,
    },
    Curve {
        proposal: CommitProposal,
        kind: CommitKind,
        label: &'static str,
    },
    Timeline {
        plan: EditPlan,
        required_capabilities: EditCapabilities,
        kind: CommitKind,
        label: &'static str,
    },
    History {
        command: HistoryCommand,
        stamp: DocumentStamp,
    },
}

#[derive(Debug, Default)]
pub struct InputOutcome {
    pub changes: InputChanges,
    pub capture: CaptureEffect,
    /// Capture at the end of this event, including any cancellation during synchronization.
    pub captured_button: Option<PointerButton>,
    pub consumed: bool,
    pub needs_redraw: bool,
    pub needs_tick: bool,
    pub repaint_hint: RepaintHint,
    pub cursor: CursorHint,
    pub lease_event: Option<LeaseEvent>,
    /// Host-issued identity of a frozen clipboard request. Zero means none.
    pub proposal_id: u64,
    pub pending_action: Option<PendingAction>,
    /// Present only after a successful publication.
    pub committed: Option<CommitSummary>,
    pub playback_interval: Option<EvalInterval>,
    /// Emitted when a primary double-click activates a clip body (e.g. `SubSequence` drill-in).
    pub activated_clip: Option<(TrackId, ClipId, PayloadId)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeaseEvent {
    Begun(LeaseId),
    Updated(LeaseId),
    Cancelled(LeaseId),
    ProposedCommit(LeaseId),
}

impl InputOutcome {
    pub fn clipboard_command(&self) -> Option<ClipboardCommand> {
        match self.pending_action {
            Some(PendingAction::Clipboard { command, .. }) => Some(command),
            _ => None,
        }
    }

    pub fn commit_proposal(&self) -> Option<&CommitProposal> {
        match &self.pending_action {
            Some(PendingAction::Curve { proposal, .. }) => Some(proposal),
            _ => None,
        }
    }

    pub fn nle_plan(&self) -> Option<&EditPlan> {
        match &self.pending_action {
            Some(PendingAction::Timeline { plan, .. }) => Some(plan),
            _ => None,
        }
    }

    pub fn history_command(&self) -> Option<(HistoryCommand, DocumentStamp)> {
        match self.pending_action {
            Some(PendingAction::History { command, stamp }) => Some((command, stamp)),
            _ => None,
        }
    }

    pub const fn has_pending_action(&self) -> bool {
        self.pending_action.is_some()
    }

    pub const fn pending_kind(&self) -> Option<CommitKind> {
        match self.pending_action {
            Some(PendingAction::Curve { kind, .. } | PendingAction::Timeline { kind, .. }) => {
                Some(kind)
            }
            Some(PendingAction::History { command, .. }) => Some(match command {
                HistoryCommand::Undo => CommitKind::Undo,
                HistoryCommand::Redo => CommitKind::Redo,
            }),
            Some(PendingAction::Clipboard { .. }) | None => None,
        }
    }

    /// History labels become available from the history stack at publication time.
    pub const fn pending_label(&self) -> Option<&'static str> {
        match self.pending_action {
            Some(PendingAction::Curve { label, .. } | PendingAction::Timeline { label, .. }) => {
                Some(label)
            }
            _ => None,
        }
    }

    pub const fn capture_active(&self) -> bool {
        self.captured_button.is_some()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputChanges {
    pub document_changed: bool,
    pub selection_changed: bool,
    pub playhead_changed: bool,
    pub playback_changed: bool,
    pub viewport_changed: bool,
    pub zoom_changed: bool,
    pub scroll_changed: bool,
    pub visibility_changed: bool,
    pub preview_changed: bool,
    pub overlay_changed: bool,
}

impl InputChanges {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub fn or_assign(&mut self, other: Self) {
        self.document_changed |= other.document_changed;
        self.selection_changed |= other.selection_changed;
        self.playhead_changed |= other.playhead_changed;
        self.playback_changed |= other.playback_changed;
        self.viewport_changed |= other.viewport_changed;
        self.zoom_changed |= other.zoom_changed;
        self.scroll_changed |= other.scroll_changed;
        self.visibility_changed |= other.visibility_changed;
        self.preview_changed |= other.preview_changed;
        self.overlay_changed |= other.overlay_changed;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GestureCancellation {
    pub capture: CaptureEffect,
    pub gesture: Option<GestureKind>,
    pub lease_event: Option<LeaseEvent>,
    pub selection_changed: bool,
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EditPolicy {
    #[default]
    Editable,
    ReadOnly,
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ShiftClickBehavior {
    #[default]
    Extend,
    Toggle,
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FrameKeyBehavior {
    #[default]
    AllThenShiftSelection,
    SelectionOrAllThenShiftAll,
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GestureKind {
    Scrub,
    Pan,
    Marquee,
    MoveKeys,
    DuplicateKeys,
    Tangent,
    RetimeCage,
    Breakdown,
    CurveSculpt,
    MoveMarkers,
    TrimMarker,
    MoveClips,
    Trim,
    Roll,
    Slip,
    Slide,
    Ripple,
    ClipFade,
    LoopRange,
    WorkRange,
    TimeExtend,
}

/// Active direct-manipulation tool mode for timeline editing.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EditToolMode {
    #[default]
    Select,
    Trim,
    Roll,
    Ripple,
    Razor,
    Slip,
    Slide,
}

/// Horizontal scaling pivot used by Retime Cage left/right handles.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RetimePivotMode {
    #[default]
    OppositeEdge,
    SelectionCenter,
    Playhead,
    Custom(Tick),
}

/// Recording policy used by [`crate::interaction::plan_auto_key`] and session Auto-Key toggles.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AutoKeyMode {
    /// Auto-Key disabled; host property changes do not generate key deltas.
    #[default]
    Off,
    /// Only update tracks that already have a key at the target tick.
    ReplaceOnly,
    /// Update existing keys at the target tick or insert new keys when values differ.
    InsertOrReplace,
}

/// Chooses which side of a pivot participates in a [`TimeExtend`] translation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TimeExtendSide {
    /// Shift keys strictly before `pivot` (`key.tick < pivot`).
    Left,
    /// Shift keys strictly after `pivot` (`key.tick > pivot`).
    Right,
}

/// Signed keyframe time-extend specification relative to a stationary `pivot` tick.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TimeExtend {
    pub pivot: Tick,
    pub side: TimeExtendSide,
    pub delta: Tick,
}

impl TimeExtend {
    #[inline]
    pub const fn new(pivot: Tick, side: TimeExtendSide, delta: Tick) -> Self {
        Self { pivot, side, delta }
    }
}

use super::snap::{SnapConfig, SnapPolicy};
use crate::nle::NleEditOptions;
use crate::time::Tick;
use crate::transaction::{EditDelta, EditOp};

macro_rules! mask {
    ($name:ident, $($flag:ident = $bit:expr),+) => {
        #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
        #[cfg_attr(feature = "serde", derive(serde::Serialize))]
        pub struct $name(u16);
        #[cfg(feature = "serde")]
        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self,D::Error> {
                let bits = u16::deserialize(deserializer)?;
                if bits & !(0 $(| Self::$flag.0)+) != 0 {
                    return Err(serde::de::Error::custom("unknown mask bits"));
                }
                Ok(Self(bits))
            }
        }
        impl $name {
            $(pub const $flag: Self = Self(1 << $bit);)+
            pub const fn empty() -> Self { Self(0) }
            pub const fn contains(self, other: Self) -> bool { self.0 & other.0 == other.0 }
            pub const fn intersects(self, other: Self) -> bool { self.0 & other.0 != 0 }
        }
        impl core::ops::BitOr for $name {
            type Output = Self;
            fn bitor(self, rhs: Self) -> Self { Self(self.0 | rhs.0) }
        }
        impl core::ops::BitOrAssign for $name {
            fn bitor_assign(&mut self, rhs: Self) { self.0 |= rhs.0; }
        }
        impl core::ops::BitAnd for $name {
            type Output = Self;
            fn bitand(self, rhs: Self) -> Self { Self(self.0 & rhs.0) }
        }
    }
}

mask!(
    EditCapabilities,
    SELECTION = 0,
    TRANSPORT = 1,
    KEY_EDIT = 2,
    TANGENT_EDIT = 3,
    CLIP_EDIT = 4,
    MARKER_EDIT = 5,
    HIERARCHY = 6,
    TRACK_PROPERTIES = 7,
    HISTORY = 8,
    CLIPBOARD = 9
);
mask!(MarqueeTargetMask, KEYS = 0, CLIPS = 1, MARKERS = 2);

impl EditCapabilities {
    pub const fn bits(self) -> u16 {
        self.0
    }

    pub const fn from_bits(bits: u16) -> Option<Self> {
        if bits & !Self::full().0 == 0 {
            Some(Self(bits))
        } else {
            None
        }
    }

    pub const fn full() -> Self {
        Self((1 << 10) - 1)
    }
    pub const fn playback_only() -> Self {
        Self::TRANSPORT
    }
    pub const fn read_only() -> Self {
        Self(Self::SELECTION.0 | Self::TRANSPORT.0)
    }
    pub const fn review_markers_only() -> Self {
        Self(Self::read_only().0 | Self::MARKER_EDIT.0)
    }

    pub fn allows_delta(self, doc: &crate::model::TimelineDoc, delta: &EditDelta) -> bool {
        Self::required_for_delta(doc, delta).is_some_and(|caps| self.contains(caps))
    }

    pub(super) fn required_for_delta(
        doc: &crate::model::TimelineDoc,
        delta: &EditDelta,
    ) -> Option<Self> {
        use EditOp::{
            AddChannelGroup, AddClip, AddLinkGroup, AddMarker, AddTrack, MoveTrack,
            RemoveChannelGroup, RemoveClip, RemoveLinkGroup, RemoveMarker, RemovePayloadMeta,
            RemoveTrack, ReparentTrack, ReplaceClip, ReplaceLinkGroup, ReplaceMarker, Restore,
            SetClipFades, SetClipPolicy, SetCrossfadeCurve, SetDiscreteKind, SetTimebase,
            SetTrackProperties, SetTransitionCurve, SetTransitionEnvelope, UpdateCurveKey,
            UpdateCurveKeys, UpsertPayloadMeta,
        };
        let curve_edit = |track, id, key: &crate::model::CurveKey| {
            let Some(old) = doc.curve_track(track).ok().and_then(|curve| curve.key(id)) else {
                return Self::KEY_EDIT;
            };
            let mut caps = Self::empty();
            if old.tick != key.tick
                || old.value.to_bits() != key.value.to_bits()
                || old.pre_value.map(f64::to_bits) != key.pre_value.map(f64::to_bits)
            {
                caps |= Self::KEY_EDIT;
            }
            if !crate::transaction::same_tangent(old, *key) {
                caps |= Self::TANGENT_EDIT;
            }
            caps
        };
        let mut required = Self::empty();
        for op in &delta.forward_ops {
            required |= match op {
                AddMarker { .. } | ReplaceMarker { .. } | RemoveMarker { .. } => Self::MARKER_EDIT,
                AddClip { .. }
                | ReplaceClip { .. }
                | RemoveClip { .. }
                | SetClipFades { .. }
                | SetTransitionEnvelope { .. }
                | SetClipPolicy { .. }
                | SetTransitionCurve { .. }
                | SetCrossfadeCurve { .. }
                | AddLinkGroup { .. }
                | ReplaceLinkGroup { .. }
                | RemoveLinkGroup { .. } => Self::CLIP_EDIT,
                AddTrack { .. }
                | RemoveTrack { .. }
                | ReparentTrack { .. }
                | MoveTrack { .. }
                | AddChannelGroup { .. }
                | RemoveChannelGroup { .. } => Self::HIERARCHY,
                SetTrackProperties { .. }
                | SetTimebase { .. }
                | SetDiscreteKind { .. }
                | UpsertPayloadMeta { .. }
                | RemovePayloadMeta { .. } => Self::TRACK_PROPERTIES,
                Restore(_) => Self::HISTORY,
                UpdateCurveKey { track, id, key } => curve_edit(*track, *id, key),
                EditOp::SetCurveTrackKeys { track, keys } => {
                    let mut caps = Self::empty();
                    if !doc
                        .curve_track(*track)
                        .is_ok_and(|curve| curve.times().len() == keys.len())
                    {
                        caps |= Self::KEY_EDIT;
                    }
                    keys.iter()
                        .fold(caps, |caps, (id, key)| caps | curve_edit(*track, *id, key))
                }
                EditOp::ReplaceCurveRange {
                    track,
                    min_tick,
                    max_tick,
                    keys,
                } => {
                    let curve = doc.curve_track(*track).ok()?;
                    let times = curve.times();
                    let start = times.partition_point(|t| t < min_tick);
                    let end = times.partition_point(|t| t <= max_tick);
                    let mut caps = Self::empty();
                    if end.checked_sub(start) != Some(keys.len()) {
                        caps |= Self::KEY_EDIT;
                    }
                    for &(id, key) in keys {
                        caps |= id.map_or(Self::KEY_EDIT, |id| curve_edit(*track, id, &key));
                    }
                    caps
                }
                UpdateCurveKeys { track, changes } => {
                    changes.iter().fold(Self::empty(), |caps, (id, key)| {
                        caps | curve_edit(*track, *id, key)
                    })
                }
                _ => Self::KEY_EDIT,
            };
        }
        Some(required)
    }
}

impl EditPolicy {
    pub fn from_capabilities(capabilities: EditCapabilities) -> Self {
        if capabilities.intersects(
            EditCapabilities::KEY_EDIT
                | EditCapabilities::TANGENT_EDIT
                | EditCapabilities::CLIP_EDIT
                | EditCapabilities::MARKER_EDIT
                | EditCapabilities::HIERARCHY
                | EditCapabilities::TRACK_PROPERTIES,
        ) {
            EditPolicy::Editable
        } else {
            EditPolicy::ReadOnly
        }
    }
}

impl From<EditPolicy> for EditCapabilities {
    fn from(policy: EditPolicy) -> Self {
        match policy {
            EditPolicy::Editable => Self::full(),
            EditPolicy::ReadOnly => Self::read_only(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PlayheadHitMode {
    GlobalPriority,
    #[default]
    RulerOnly,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ArrowStepMode {
    #[default]
    Frame,
    Tick(Tick),
    Beat,
    NextKey,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SnapTrackScope {
    #[default]
    FilteredTree,
    AllTracks,
    VisibleViewportTracks,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DragModifier {
    #[default]
    None,
    Alt,
    Ctrl,
    Shift,
}

impl DragModifier {
    pub(super) fn active(self, modifiers: Modifiers) -> bool {
        match self {
            Self::None => false,
            Self::Alt => modifiers.alt,
            Self::Ctrl => modifiers.toggle(),
            Self::Shift => modifiers.shift,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InteractionProfile<P = SnapPolicy<'static>> {
    pub drag_threshold_px: f32,
    pub playhead_hit_mode: PlayheadHitMode,
    pub arrow_step_mode: ArrowStepMode,
    pub wheel_zoom_sensitivity: f32,
    pub wheel_pan_px_per_line: f32,
    pub marquee_targets: MarqueeTargetMask,
    pub snap_scope: SnapTrackScope,
    pub snap_policy: P,
    pub nle_options: NleEditOptions,
    pub shift_axis_lock: bool,
    pub disable_snap: DragModifier,
    pub invert_snap: DragModifier,
    pub fine_drag: DragModifier,
    pub fine_drag_scale: f32,
    #[cfg_attr(feature = "serde", serde(default))]
    pub reduced_motion: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub edge_auto_pan: EdgeAutoPanConfig,
    /// When `true` (default), dragging right in Slip mode reveals earlier source media
    /// (`source_in` decreases, matching Premiere / Resolve / Olive content-follow ergonomics).
    #[cfg_attr(feature = "serde", serde(default = "default_true"))]
    pub slip_invert_direction: bool,
}

#[cfg(feature = "serde")]
const fn default_true() -> bool {
    true
}

impl Default for InteractionProfile {
    fn default() -> Self {
        Self {
            drag_threshold_px: 4.0,
            playhead_hit_mode: PlayheadHitMode::default(),
            arrow_step_mode: ArrowStepMode::Frame,
            wheel_zoom_sensitivity: 0.01,
            wheel_pan_px_per_line: 1.0,
            marquee_targets: MarqueeTargetMask::KEYS | MarqueeTargetMask::CLIPS,
            snap_scope: SnapTrackScope::FilteredTree,
            snap_policy: SnapPolicy::default(),
            nle_options: NleEditOptions::default(),
            shift_axis_lock: true,
            disable_snap: DragModifier::None,
            invert_snap: DragModifier::Ctrl,
            fine_drag: DragModifier::None,
            fine_drag_scale: 0.1,
            reduced_motion: false,
            edge_auto_pan: EdgeAutoPanConfig::default(),
            slip_invert_direction: true,
        }
    }
}

impl InteractionProfile {
    pub(super) fn drag_config(self, mut config: SnapConfig, modifiers: Modifiers) -> SnapConfig {
        if self.disable_snap.active(modifiers) {
            config.enabled_time = false;
            config.enabled_value = false;
        } else if self.invert_snap.active(modifiers) {
            config.enabled_time = !config.enabled_time;
            config.enabled_value = !config.enabled_value;
        }
        config
    }

    pub(super) fn policy<'a>(
        self,
        config: &SnapConfig,
        overrides: &'a super::snap::SnapOverrides,
    ) -> SnapPolicy<'a> {
        let mut policy = overrides.resolve(self.snap_policy);
        if policy.hysteresis == SnapPolicy::default().hysteresis {
            policy.hysteresis = SnapPolicy::from_config(config).hysteresis;
        }
        policy
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TimelineCommand {
    Cancel,
    DeleteSelection,
    TogglePlayback,
    StepBackward,
    StepForward,
    StepLargeBackward,
    StepLargeForward,
    SeekStart,
    SeekEnd,
    FrameAll,
    FrameSelection,
    FrameVisible,
    FrameSelectionOrAll,
    ToggleLoop,
    ToggleSoftSelection,
    InsertKeyAtPlayhead,
    AddMarkerAtPlayhead,
    Undo,
    Redo,
    SelectAll,
    ClearSelection,
    CopySelection,
    PasteAtPlayhead,
    DuplicateSelection,
    ToggleRetimeCage,
    SplitAtPlayhead,
    RippleDeleteSelection,
    RippleDeleteLoopRange,
    InsertGapAtPlayhead,
    PopSubSequence,
    JumpPrevKey,
    JumpNextKey,
    JumpPrevKeyOfType(KeyframeType),
    JumpNextKeyOfType(KeyframeType),
    JumpPrevMarker,
    JumpNextMarker,
    ZoomIn,
    ZoomOut,
    NudgeLeft,
    NudgeRight,
    TimeExtend(TimeExtend),
}

impl From<SnapTrackScope> for super::TrackVisibilityScope<'_> {
    fn from(value: SnapTrackScope) -> Self {
        match value {
            SnapTrackScope::AllTracks => Self::AllTracks,
            SnapTrackScope::FilteredTree => Self::FilteredTree,
            SnapTrackScope::VisibleViewportTracks => Self::VisibleViewportTracks,
        }
    }
}
impl InteractionProfile {
    #[inline]
    pub(super) fn drag_scale(self, modifiers: Modifiers) -> f64 {
        if self.fine_drag.active(modifiers) && self.fine_drag_scale.is_finite() {
            f64::from(self.fine_drag_scale)
        } else {
            1.0
        }
    }
}

impl<P> InteractionProfile<P> {
    pub(super) fn map_policy<Q>(self, map: impl FnOnce(P) -> Q) -> InteractionProfile<Q> {
        InteractionProfile {
            snap_policy: map(self.snap_policy),
            drag_threshold_px: self.drag_threshold_px,
            playhead_hit_mode: self.playhead_hit_mode,
            arrow_step_mode: self.arrow_step_mode,
            wheel_zoom_sensitivity: self.wheel_zoom_sensitivity,
            wheel_pan_px_per_line: self.wheel_pan_px_per_line,
            marquee_targets: self.marquee_targets,
            snap_scope: self.snap_scope,
            nle_options: self.nle_options,
            shift_axis_lock: self.shift_axis_lock,
            disable_snap: self.disable_snap,
            invert_snap: self.invert_snap,
            fine_drag: self.fine_drag,
            fine_drag_scale: self.fine_drag_scale,
            reduced_motion: self.reduced_motion,
            edge_auto_pan: self.edge_auto_pan,
            slip_invert_direction: self.slip_invert_direction,
        }
    }
}
