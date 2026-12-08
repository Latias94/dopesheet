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
