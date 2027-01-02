//! Constant-size observations of public pane state, including in-place collection edits.
use super::{
    ClipMediaBounds, CursorHint, CurveIsolationMode, DocumentStamp, Gesture, InputOutcome, LeaseId,
    PlayState, RazorPreview, ReadView, RetimeCageBounds, SelectionRectPx, SnapGuide, Tick,
    TickRange, TickReal, TimelineDoc, TimelineSession, ValueSnapGuide, Viewport2D,
};
#[cfg(feature = "nle")]
use crate::RipplePreviewMode;
use crate::view::ViewRevisions;
use core::{
    cell::Cell,
    ops::{Deref, DerefMut},
    sync::atomic::AtomicU64,
};

pub(super) fn token() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    crate::id::next_identity(&NEXT).expect("view identities exhausted")
}

/// A public collection that invalidates cached projections on mutable access. Dereferences
/// to its contents. Assign through the dereference to replace the entire collection.
#[derive(Debug)]
pub struct Tracked<T> {
    pub(super) value: T,
    pub(super) version: u64,
}

impl<T> From<T> for Tracked<T> {
    fn from(value: T) -> Self {
        Self {
            value,
            version: token(),
        }
    }
}

impl<T: Default> Default for Tracked<T> {
    fn default() -> Self {
        Self::from(T::default())
    }
}

impl<T> Deref for Tracked<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> DerefMut for Tracked<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.version = token();
        &mut self.value
    }
}

impl<T: PartialEq<U>, U> PartialEq<U> for Tracked<T> {
    fn eq(&self, other: &U) -> bool {
        self.value == *other
    }
}

impl<T> Tracked<T> {
    /// Opaque change token for consumers tracking individual linked fields.
    pub const fn revision(&self) -> u64 {
        self.version
    }

    pub(super) fn update(&mut self, edit: impl FnOnce(&mut T) -> bool) -> bool {
        let changed = edit(&mut self.value);
        if changed {
            self.version = token();
        }
        changed
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OverlayState {
    pub(crate) guide: Option<SnapGuide>,
    pub(crate) value_guide: Option<ValueSnapGuide>,
    pub(crate) rect: Option<SelectionRectPx>,
    pub(crate) cage: Option<RetimeCageBounds>,
    work_range: Option<TickRange>,
    loop_selection: Option<TickRange>,
    loop_enabled: bool,
    pub(crate) ghost_active: Option<LeaseId>,
    pub(crate) duplicate_ghost: Option<(u64, i128, u64)>,
    pub(crate) live_clip_fade: Option<(crate::TrackId, crate::ClipId, crate::model::ClipFades)>,
    pub(crate) locks: Option<LeaseId>,
    pub(crate) placements: Option<(u64, i64)>,
    pub(crate) reflow: bool,
    pub(crate) ghost_curves: u64,
    pub(crate) ghost_curves_visible: bool,
    pub(crate) context_range: Option<TickRange>,
    pub(crate) clip_media_bounds: Option<ClipMediaBounds>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ViewState {
    pub(crate) viewport: Viewport2D,
    pub(crate) heights: u64,
    pub(crate) visibility: (u64, u64, Option<u64>),
    pub(crate) pinned_curves: u64,
    pub(crate) pinned_rows: u64,
    pub(crate) curve_isolation: CurveIsolationMode,
    pub(crate) show_clip_warp_overlay: bool,
    pub(crate) selection: u64,
    playhead: TickReal,
    pub(crate) hovered: Option<crate::HoverTarget>,
    pub(crate) cursor: CursorHint,
    pub(crate) hover_time: Option<Tick>,
    pub(crate) razor_preview: Option<RazorPreview>,
    pub(crate) overlay: OverlayState,
    read_view: ReadView,
}

#[derive(Debug, Default)]
pub(super) struct Observed(Cell<Option<(ViewState, ViewRevisions)>>);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CageDependencies {
    stamp: DocumentStamp,
    preview: Option<u64>,
    view: ReadView,
    selection: u64,
    visibility: (u64, u64, Option<u64>),
    pinned_curves: u64,
    curve_isolation: CurveIsolationMode,
    enabled: bool,
    sheet: bool,
    pivot_mode: super::RetimePivotMode,
    pivot_playhead: Option<Tick>,
}

impl TimelineSession {
    pub(super) fn row_versions(&self) -> (u64, u64, Option<u64>, Option<u64>, bool) {
        let (collapse, filter, baseline) = self.visibility_versions();
        let solo_pinned = self.curve_isolation == CurveIsolationMode::SoloPinned;
        let pin_version =
            (solo_pinned || self.track_filter.selected_only).then_some(self.pinned_curves.version);
        (
            collapse,
            filter,
            baseline.or_else(|| {
                self.track_filter
                    .selected_only
                    .then_some(self.selection.version)
            }),
            pin_version,
            solo_pinned,
        )
    }
    fn visibility_versions(&self) -> (u64, u64, Option<u64>) {
        let baseline = (self.track_filter.selected_only
            && matches!(self.gesture.as_ref(), Some(Gesture::Marquee(_))))
        .then_some(self.gesture_token);
        (
            self.collapsed_tracks.version,
            self.track_filter.version,
            baseline,
        )
    }
    pub(super) fn cage_dependencies(&self, doc: &TimelineDoc) -> CageDependencies {
        let view = self.read_view();
        CageDependencies {
            stamp: doc.stamp(),
            preview: (view != ReadView::Committed).then(|| doc.preview_seq()),
            view,
            selection: self.selection.version,
            visibility: self.visibility_versions(),
            pinned_curves: self.pinned_curves.version,
            curve_isolation: self.curve_isolation,
            enabled: self.retime_cage_enabled,
            sheet: self.viewport.pane_y_ranges().dopesheet.is_some(),
            pivot_mode: self.retime_pivot_mode,
            pivot_playhead: (self.retime_pivot_mode == super::RetimePivotMode::Playhead)
                .then(|| self.playback.playhead().floor_tick()),
        }
    }

    fn view_state(&self) -> ViewState {
        let locks = match self.gesture.as_ref() {
            Some(Gesture::Curve(drag))
                if drag.extremum_lock.is_some() || !drag.track_extremum_locks.is_empty() =>
            {
                Some(drag.lease)
            }
            _ => None,
        };
        let (placements, reflow) = match self.gesture.as_ref() {
            #[cfg(feature = "nle")]
            Some(Gesture::Clip { drag, .. })
                if !drag.placements.is_empty()
                    || (drag.mode == RipplePreviewMode::LiveReflow
                        && !drag.marker_placements.is_empty()) =>
            {
                (
                    Some((self.gesture_token, drag.delta)),
                    drag.mode == RipplePreviewMode::LiveReflow,
                )
            }
            _ => (None, false),
        };
        let ghost_active = match self.gesture.as_ref() {
            Some(Gesture::Curve(drag)) if !drag.ghost_sources().is_empty() => Some(drag.lease),
            _ => None,
        };
        let duplicate_ghost = match self.gesture.as_ref() {
            Some(Gesture::DuplicateKeys(drag)) => Some((
                self.gesture_token,
                drag.delta_ticks,
                drag.delta_value.to_bits(),
            )),
            _ => None,
        };
        let live_clip_fade = match self.gesture.as_ref() {
            Some(Gesture::ClipFade(drag)) if drag.lease.is_none() => {
                Some((drag.track, drag.clip, drag.current_fades))
            }
            _ => None,
        };
        ViewState {
            viewport: self.viewport,
            heights: self.row_height_overrides.version,
            visibility: self.visibility_versions(),
            pinned_curves: self.pinned_curves.version,
            pinned_rows: self.pinned_rows.version,
            curve_isolation: self.curve_isolation,
            show_clip_warp_overlay: self.show_clip_warp_overlay,
            selection: self.selection.version,
            playhead: self.playback.playhead(),
            read_view: self.read_view(),
            hovered: self.hovered,
            cursor: self.cursor,
            hover_time: self.hover_time,
            razor_preview: self.razor_preview,
            overlay: OverlayState {
                guide: self.guide,
                value_guide: self.value_guide,
                rect: self.selection_rect,
                cage: self.cage.get(),
                work_range: self.effective_work_range(),
                loop_selection: self.effective_loop_selection(),
                loop_enabled: self.loop_enabled(),
                ghost_active,
                duplicate_ghost,
                live_clip_fade,
                locks,
                placements,
                reflow,
                ghost_curves: self.ghost_curves.version,
                ghost_curves_visible: self.ghost_curves_visible,
                context_range: self.context_range,
                clip_media_bounds: self.clip_media_bounds,
            },
        }
    }

    /// Monotonic per-layer invalidations since construction. Direct public field edits are
    /// observed here as well, without scanning selection contents or the track tree.
    pub fn revisions(&self) -> ViewRevisions {
        let next = self.view_state();
        let (old, mut rev) = self
            .observed
            .0
            .get()
            .unwrap_or((next, ViewRevisions::default()));
        let bump = |v: &mut u64, changed: bool| {
            if changed {
                *v = v.checked_add(1).expect("view revision exhausted");
            }
        };
        bump(
            &mut rev.viewport,
            old.viewport != next.viewport || old.heights != next.heights,
        );
        bump(
            &mut rev.visibility,
            old.visibility != next.visibility
                || old.pinned_curves != next.pinned_curves
                || old.pinned_rows != next.pinned_rows
                || old.curve_isolation != next.curve_isolation
                || old.show_clip_warp_overlay != next.show_clip_warp_overlay
                || (self.track_filter.selected_only
                    && next.visibility.2.is_none()
                    && old.selection != next.selection),
        );
        bump(&mut rev.selection, old.selection != next.selection);
        bump(&mut rev.playhead, old.playhead != next.playhead);
        bump(
            &mut rev.overlay,
            old.hovered != next.hovered
                || old.hover_time != next.hover_time
                || old.razor_preview != next.razor_preview
                || old.cursor != next.cursor
                || old.overlay != next.overlay
                || old.read_view != next.read_view,
        );
        self.observed.0.set(Some((next, rev)));
        rev
    }
    pub(crate) fn projection_dependencies(&self) -> ViewState {
        ViewState {
            playhead: TickReal::ZERO,
            ..self.view_state()
        }
    }
    pub(crate) fn runtime_token(&self) -> u64 {
        self.runtime_token
    }

    /// Clears any active Razor hover guide (for example when leaving `EditToolMode::Razor`).
    pub fn clear_razor_preview(&mut self) {
        if self.razor_preview.take().is_some()
            && matches!(self.cursor, CursorHint::Crosshair | CursorHint::NotAllowed)
        {
            self.cursor = CursorHint::Default;
        }
    }
}

pub(super) struct BeforeInput {
    button: Option<super::PointerButton>,
    view: ViewState,
    head: crate::HistoryHeadId,
    preview: Option<(crate::id::LeaseId, u64)>,
    state: PlayState,
    loop_mode: crate::interaction::LoopMode,
    loop_selection: Option<TickRange>,
}

impl BeforeInput {
    pub(super) fn capture(session: &TimelineSession, doc: &TimelineDoc) -> Self {
        session.revisions();
        Self {
            button: session.captured_button(),
            view: session.view_state(),
            head: doc.history_head(),
            preview: doc.active_preview_stamp(),
            state: session.playback.state(),
            loop_mode: session.playback.loop_mode(),
            loop_selection: session.playback.loop_selection(),
        }
    }
    pub(super) fn finish(
        self,
        session: &mut TimelineSession,
        doc: &TimelineDoc,
        out: &mut InputOutcome,
    ) {
        let after = session.view_state();
        session.revisions();
        out.captured_button = session.captured_button();
        // Applying a controlled outcome may finish the same input twice.
        let pending = session.take_pending_capture_release();
        let effect = if pending == super::CaptureEffect::NoChange {
            super::CaptureEffect::from_transition(self.button, out.captured_button)
        } else {
            out.captured_button
                .map_or(pending, super::CaptureEffect::Acquire)
        };
        if effect != super::CaptureEffect::NoChange {
            out.capture = effect;
            out.needs_redraw = true;
        }
        let old = self.view.viewport;
        let new = after.viewport;
        out.changes.or_assign(crate::interaction::InputChanges {
            document_changed: self.head != doc.history_head(),
            selection_changed: self.view.selection != after.selection,
            playhead_changed: self.view.playhead != after.playhead,
            playback_changed: self.state != session.playback.state()
                || self.loop_mode != session.playback.loop_mode()
                || self.loop_selection != session.playback.loop_selection(),
            viewport_changed: old != new || self.view.heights != after.heights,
            zoom_changed: new.zoom_changed_from(&old),
            scroll_changed: old.scroll_y_px.to_bits() != new.scroll_y_px.to_bits(),
            visibility_changed: self.view.visibility != after.visibility
                || self.view.pinned_curves != after.pinned_curves
                || self.view.pinned_rows != after.pinned_rows
                || self.view.curve_isolation != after.curve_isolation
                || self.view.show_clip_warp_overlay != after.show_clip_warp_overlay
                || (session.track_filter.selected_only && self.view.selection != after.selection),
            preview_changed: self.preview != doc.active_preview_stamp(),
            overlay_changed: self.view.hovered != after.hovered
                || self.view.hover_time != after.hover_time
                || self.view.razor_preview != after.razor_preview
                || self.view.cursor != after.cursor
                || self.view.overlay != after.overlay,
        });
        out.needs_redraw |= !out.changes.is_empty();
    }
}
