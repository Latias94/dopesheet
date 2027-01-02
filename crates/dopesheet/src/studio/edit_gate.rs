//! Per-frame edit submission gate preventing double-apply under [`crate::CommitPolicy::External`].

use crate::error::Result;
use crate::{DopesheetWorkspace, MultiViewHost};

/// Lightweight per-frame gate shared across native and web studio frontends so a single UI frame
/// never submits a second edit while a [`crate::PendingTransaction`] awaits external approval.
///
/// Typical usage:
/// - Construct at frame start via [`Self::from_host`] (or [`Self::from_workspace`]).
/// - Query [`Self::can_submit`] before rendering mutating widgets to disable or guard controls
///   while a pending transaction is active.
/// - Submit edits through [`Self::try_submit_with`] (or call [`Self::sync_host`] after each edit):
///   under [`crate::CommitPolicy::External`], the first edit populates `pending_transaction()` and
///   immediately closes the gate for all remaining widgets in that frame; under
///   [`crate::CommitPolicy::Immediate`], `pending_transaction()` remains `None` so multiple widgets
///   in the same frame continue normally.
/// - For strict one-submission-per-frame gating regardless of policy, call [`Self::try_consume`] or
///   [`Self::mark_submitted`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameEditGate {
    host_available: bool,
    started_blocked: bool,
    submitted: bool,
}

impl FrameEditGate {
    /// Creates a gate initialized with explicit availability (`submitted = false`).
    #[inline]
    pub const fn new(can_submit: bool) -> Self {
        Self {
            host_available: can_submit,
            started_blocked: !can_submit,
            submitted: false,
        }
    }

    /// Creates a gate from `host`, allowing submissions only when no pending transaction is active.
    #[inline]
    pub fn from_host(host: &MultiViewHost) -> Self {
        Self::new(host.pending_transaction().is_none())
    }

    /// Creates a gate from a single-view `workspace`, allowing submissions only when no pending
    /// transaction is active.
    #[inline]
    pub fn from_workspace(workspace: &DopesheetWorkspace) -> Self {
        Self::new(workspace.pending_transaction().is_none())
    }

    /// Returns `true` only when the host is available (no active pending transaction) and the gate
    /// has not been latched as submitted for this frame.
    #[inline]
    pub const fn can_submit(&self) -> bool {
        self.host_available && !self.submitted
    }

    /// Returns `true` if [`Self::try_consume`], [`Self::mark_submitted`], or a pending-creating
    /// submission has latched this gate for the current frame.
    #[inline]
    pub const fn is_submitted(&self) -> bool {
        self.submitted
    }

    /// Atomically consumes a one-shot submission slot for this frame.
    /// Returns `true` if submission was permitted (setting `submitted = true`), or `false` if
    /// already blocked.
    #[inline]
    pub fn try_consume(&mut self) -> bool {
        if self.can_submit() {
            self.submitted = true;
            true
        } else {
            false
        }
    }

    /// Explicitly latches this gate so no subsequent widget in the current frame may submit.
    #[inline]
    pub fn mark_submitted(&mut self) {
        self.submitted = true;
    }

    #[inline]
    fn sync_available(&mut self, available: bool) {
        self.host_available = available;
        if available {
            self.started_blocked = false;
        } else if !self.started_blocked {
            self.submitted = true;
        }
    }

    /// Re-checks `host.pending_transaction().is_none()` so subsequent widgets in the same frame
    /// immediately observe whether an edit created a pending transaction awaiting approval.
    ///
    /// When the gate started available and observes a newly staged pending transaction, it latches
    /// `submitted = true` for the remainder of the frame even if the host synchronously accepts or
    /// rejects that transaction before the frame ends.
    #[inline]
    pub fn sync_host(&mut self, host: &MultiViewHost) {
        self.sync_available(host.pending_transaction().is_none());
    }

    /// Re-checks `workspace.pending_transaction().is_none()` for single-view workspaces, latching
    /// `submitted = true` for the remainder of the frame when a newly staged pending transaction
    /// is observed after starting available.
    #[inline]
    pub fn sync_workspace(&mut self, workspace: &DopesheetWorkspace) {
        self.sync_available(workspace.pending_transaction().is_none());
    }

    /// Runs `submit(host)` only if the gate is open and `host` has no pending transaction.
    ///
    /// Returns `Ok(None)` without invoking `submit` when blocked. After `submit` runs, re-syncs
    /// against `host`: if a [`crate::PendingTransaction`] was staged (under
    /// [`crate::CommitPolicy::External`]), latches `submitted = true` so no subsequent widget in
    /// the frame can double-submit.
    pub fn try_submit_with<T>(
        &mut self,
        host: &mut MultiViewHost,
        submit: impl FnOnce(&mut MultiViewHost) -> Result<T>,
    ) -> Result<Option<T>> {
        self.sync_host(host);
        if !self.can_submit() {
            return Ok(None);
        }
        let result = submit(host);
        self.sync_host(host);
        result.map(Some)
    }

    /// Single-view [`DopesheetWorkspace`] counterpart to [`Self::try_submit_with`].
    pub fn try_submit_workspace_with<T>(
        &mut self,
        workspace: &mut DopesheetWorkspace,
        submit: impl FnOnce(&mut DopesheetWorkspace) -> Result<T>,
    ) -> Result<Option<T>> {
        self.sync_workspace(workspace);
        if !self.can_submit() {
            return Ok(None);
        }
        let result = submit(workspace);
        self.sync_workspace(workspace);
        result.map(Some)
    }
}
