//! Headless Studio toolbar state snapshot and action dispatcher (`no_std + alloc`).

use alloc::vec::Vec;

use crate::error::{CoreError, Result};
use crate::interaction::{
    EditCapabilities as Caps, EditToolMode, PlayheadFollowMode, TimelineCommand, TimelineSession,
};
use crate::model::{TimelineDoc, TrackKind};
use crate::time::{Tick, TickRange};
use crate::view::{CurveIsolationMode, ExtrapolationVisibility, QuatGraphMode, ViewMode};

/// Read-only snapshot of toolbar toggles and active modes projected from a [`TimelineSession`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToolbarState {
    pub tool_mode: EditToolMode,
    pub snap_enabled: bool,
    pub extrapolation_visibility: ExtrapolationVisibility,
    pub quat_graph_mode: QuatGraphMode,
    pub curve_isolation: CurveIsolationMode,
    pub has_ghost_curves: bool,
    pub ghost_curves_visible: bool,
    pub show_clip_warp_overlay: bool,
    pub follow_mode: PlayheadFollowMode,
    pub loop_enabled: bool,
    pub retime_cage_enabled: bool,
    pub view_mode: ViewMode,
    pub pinned_curve_count: usize,
}

impl ToolbarState {
    #[inline]
    pub fn from_session(session: &TimelineSession) -> Self {
        Self {
            tool_mode: session.tool_mode,
            snap_enabled: session.snap_config.enabled_time || session.snap_config.enabled_value,
            extrapolation_visibility: session.viewport.extrapolation_visibility,
            quat_graph_mode: session.viewport.quat_graph_mode,
            curve_isolation: session.curve_isolation,
            has_ghost_curves: !session.ghost_curves().is_empty(),
            ghost_curves_visible: session.ghost_curves_visible,
            show_clip_warp_overlay: session.show_clip_warp_overlay,
            follow_mode: session.follow_mode,
            loop_enabled: session.loop_enabled(),
            retime_cage_enabled: session.retime_cage_enabled,
            view_mode: session.viewport.mode,
            pinned_curve_count: session.pinned_curves.len(),
        }
    }
}

/// Declarative toolbar button / switcher actions shared across all frontends.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ToolbarAction {
    SetToolMode(EditToolMode),
    ToggleSnap,
    CycleExtrapolation,
    SetQuatGraphMode(QuatGraphMode),
    CycleCurveIsolation,
    CaptureGhosts,
    ToggleGhosts,
    ClearGhosts,
    ToggleClipWarpOverlay,
    CycleFollowMode,
    ToggleLoop,
    ToggleRetimeCage,
    SetViewMode(ViewMode),
}

/// Applies `action` to `session` (validating viewport/document invariants where required).
/// Returns `Ok(true)` if any visible session state changed.
pub fn apply_toolbar_action(
    session: &mut TimelineSession,
    doc: &mut TimelineDoc,
    action: ToolbarAction,
) -> Result<bool> {
    match action {
        ToolbarAction::SetToolMode(mode) => {
            if session.tool_mode == mode {
                return Ok(false);
            }
            let leaving_razor =
                session.tool_mode == EditToolMode::Razor && mode != EditToolMode::Razor;
            session.tool_mode = mode;
            if leaving_razor {
                session.clear_razor_preview();
            }
            Ok(true)
        }
        ToolbarAction::ToggleSnap => {
            let next = !(session.snap_config.enabled_time || session.snap_config.enabled_value);
            session.snap_config.enabled_time = next;
            session.snap_config.enabled_value = next;
            Ok(true)
        }
        ToolbarAction::CycleExtrapolation => {
            session.viewport.extrapolation_visibility =
                match session.viewport.extrapolation_visibility {
                    ExtrapolationVisibility::Always => ExtrapolationVisibility::NonHoldOnly,
                    ExtrapolationVisibility::NonHoldOnly => ExtrapolationVisibility::Hidden,
                    ExtrapolationVisibility::Hidden | _ => ExtrapolationVisibility::Always,
                };
            Ok(true)
        }
        ToolbarAction::SetQuatGraphMode(mode) => {
            if session.viewport.quat_graph_mode == mode {
                return Ok(false);
            }
            session.viewport.quat_graph_mode = mode;
            Ok(true)
        }
        ToolbarAction::CycleCurveIsolation => {
            let next = match session.curve_isolation {
                CurveIsolationMode::Off => CurveIsolationMode::SoloPinned,
                CurveIsolationMode::SoloPinned => CurveIsolationMode::DimUnpinned,
                CurveIsolationMode::DimUnpinned | _ => CurveIsolationMode::Off,
            };
            session.set_curve_isolation(next);
            Ok(true)
        }
        ToolbarAction::CaptureGhosts => {
            let mut tracks = Vec::new();
            let push_curve = |tracks: &mut Vec<_>, t| {
                if doc.curve_track(t).is_ok() && !tracks.contains(&t) {
                    tracks.push(t);
                }
            };
            for &t in &session.selection.tracks {
                push_curve(&mut tracks, t);
            }
            for &(t, _) in &session.selection.keys {
                push_curve(&mut tracks, t);
            }
            if tracks.is_empty() {
                for &t in session.pinned_curves.iter() {
                    push_curve(&mut tracks, t);
                }
            }
            if tracks.is_empty() {
                for (t, entry) in doc.tracks() {
                    if matches!(entry.kind(), TrackKind::Curve(_)) {
                        tracks.push(t);
                    }
                }
            }
            if tracks.is_empty() {
                return Ok(false);
            }
            let count = session.capture_ghost_curves(doc, &tracks)?;
            Ok(count > 0)
        }
        ToolbarAction::ToggleGhosts => {
            if session.ghost_curves().is_empty() {
                return Ok(false);
            }
            session.toggle_ghost_curves();
            Ok(true)
        }
        ToolbarAction::ClearGhosts => {
            if session.ghost_curves().is_empty() {
                return Ok(false);
            }
            session.clear_ghost_curves();
            Ok(true)
        }
        ToolbarAction::ToggleClipWarpOverlay => {
            session.show_clip_warp_overlay = !session.show_clip_warp_overlay;
            Ok(true)
        }
        ToolbarAction::CycleFollowMode => {
            session.follow_mode = match session.follow_mode {
                PlayheadFollowMode::Off => PlayheadFollowMode::Page,
                PlayheadFollowMode::Page => PlayheadFollowMode::Continuous,
                PlayheadFollowMode::Continuous | _ => PlayheadFollowMode::Off,
            };
            Ok(true)
        }
        ToolbarAction::ToggleLoop => {
            if !session.edit_capabilities().contains(Caps::TRANSPORT) {
                return Ok(false);
            }
            if session.loop_enabled() {
                session.set_loop_enabled(false);
                return Ok(true);
            }
            if session.loop_selection().is_none() {
                let fallback = session.work_range().or_else(|| {
                    let start = session.viewport.time_min.floor_tick();
                    let end = session.viewport.time_max().ok().map_or(
                        Tick(
                            start
                                .0
                                .saturating_add(doc.timebase().ticks_per_second.max(1)),
                        ),
                        crate::time::TickReal::floor_tick,
                    );
                    let dur = end.0.saturating_sub(start.0);
                    (dur > 0)
                        .then(|| TickRange::try_new(start, Tick(dur)).ok())
                        .flatten()
                });
                if let Some(range) = fallback {
                    session.set_loop_range(Some(range));
                    return Ok(session.loop_enabled());
                }
                return Ok(false);
            }
            session.set_loop_enabled(true);
            Ok(session.loop_enabled())
        }
        ToolbarAction::ToggleRetimeCage => {
            let before = session.retime_cage_enabled;
            let before_gesture = session.active_gesture();
            session
                .execute_command(doc, TimelineCommand::ToggleRetimeCage)
                .map_err(|err| match err {
                    crate::nle::PlanError::Core(e) => e,
                    crate::nle::PlanError::Blocked(_) => {
                        CoreError::EditRejected("retime cage toggle blocked")
                    }
                })?;
            Ok(session.retime_cage_enabled != before || session.active_gesture() != before_gesture)
        }
        ToolbarAction::SetViewMode(mode) => {
            let mut candidate = session.viewport;
            candidate.mode = mode;
            candidate.validate()?;
            if session.viewport.mode == mode {
                return Ok(false);
            }
            let prev_mode = session.viewport.mode;
            session.viewport.mode = mode;
            if let Err(err) = session.reconcile_viewport(doc) {
                session.viewport.mode = prev_mode;
                return Err(err);
            }
            Ok(true)
        }
    }
}
