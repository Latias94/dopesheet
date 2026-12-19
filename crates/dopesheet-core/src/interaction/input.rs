//! Renderer-independent input and the effects a timeline host can consume.

use crate::eval::EvalInterval;
use crate::id::LeaseId;
use crate::model::preview::CommitProposal;
use crate::nle::EditPlan;
use crate::time::TickReal;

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
pub enum TimelineKey {
    Escape,
    Delete,
    Space,
    Left,
    Right,
    Home,
    End,
    KeyF,
}

/// Positions and wheel deltas use logical pixels in the viewport's canvas coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TimelineInput {
    PointerDown {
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
    Crosshair,
    Move,
}

#[derive(Debug, Default)]
pub struct InputOutcome {
    pub changes: InputChanges,
    /// Capture at the end of this event, including any cancellation during synchronization.
    pub captured_button: Option<PointerButton>,
    pub consumed: bool,
    pub needs_redraw: bool,
    pub needs_tick: bool,
    pub cursor: CursorHint,
    pub lease_event: Option<LeaseEvent>,
    pub commit_proposal: Option<CommitProposal>,
    pub nle_plan: Option<EditPlan>,
    pub playback_interval: Option<EvalInterval>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeaseEvent {
    Begun(LeaseId),
    Updated(LeaseId),
    Cancelled(LeaseId),
    ProposedCommit(LeaseId),
}

impl InputOutcome {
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
        self.visibility_changed |= other.visibility_changed;
        self.preview_changed |= other.preview_changed;
        self.overlay_changed |= other.overlay_changed;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GestureCancellation {
    pub gesture: Option<GestureKind>,
    pub lease_event: Option<LeaseEvent>,
    pub selection_changed: bool,
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum EditPolicy {
    #[default]
    Editable,
    ReadOnly,
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ShiftClickBehavior {
    #[default]
    Extend,
    Toggle,
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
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
    Tangent,
    RetimeCage,
    Breakdown,
    MoveClips,
    Trim,
    Roll,
    Ripple,
}
