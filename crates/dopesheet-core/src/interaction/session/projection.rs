use super::{
    Caps, EditFeasibility, Geometry, Gesture, HitTarget, HitTest, MarkerId, PaneRows, Point,
    ReadView, Result, RippleGhostClip, TickRange, TimelineDoc, TimelineSession, TrackVisibility,
    ViewOverlayInput,
};
#[cfg(feature = "nle")]
use crate::RipplePreviewMode;

impl TimelineSession {
    pub fn overlay_input(&self) -> ViewOverlayInput<'_> {
        let (
            ripple_ghosts,
            live_reflow_clips,
            live_reflow_clip_data,
            live_reflow_markers,
            extremum_lock,
            track_extremum_locks,
            ghost_keys,
        ) = match self.gesture.as_ref() {
            Some(Gesture::Curve(drag)) => (
                &[][..],
                &[][..],
                &[][..],
                &[][..],
                drag.extremum_lock,
                drag.track_extremum_locks.as_slice(),
                drag.ghost_sources(),
            ),
            Some(Gesture::DuplicateKeys(drag)) => (
                &[][..],
                &[][..],
                &[][..],
                &[][..],
                None,
                &[][..],
                drag.current_ghosts(),
            ),
            #[cfg(feature = "nle")]
            Some(Gesture::Clip { drag, .. }) if drag.mode == RipplePreviewMode::GhostOverlay => (
                drag.placements.as_slice(),
                &[][..],
                &[][..],
                &[][..],
                None,
                &[][..],
                &[][..],
            ),
            #[cfg(feature = "nle")]
            Some(Gesture::Clip { drag, .. }) if drag.mode == RipplePreviewMode::LiveReflow => (
                &[][..],
                drag.placements.as_slice(),
                drag.clip_data.as_slice(),
                drag.marker_placements.as_slice(),
                None,
                &[][..],
                &[][..],
            ),
            _ => (&[][..], &[][..], &[][..], &[][..], None, &[][..], &[][..]),
        };
        ViewOverlayInput {
            row_height_overrides: &self.row_height_overrides,
            collapsed_tracks: &self.collapsed_tracks,
            track_filter: Some(&self.track_filter),
            track_filter_selection: match self.gesture.as_ref() {
                Some(Gesture::Marquee(marquee)) if self.track_filter.selected_only => {
                    Some(&marquee.baseline)
                }
                _ => None,
            },
            selected_tracks: &self.selection.tracks,
            selected_keys: &self.selection.keys,
            selected_clips: &self.selection.clips,
            selected_markers: &self.selection.markers,
            hovered: self.hovered,
            cursor: self.cursor,
            hover_time: self.hover_time,
            playhead: self.playback.playhead(),
            work_range: self.effective_work_range(),
            loop_range: self.effective_loop_range(),
            loop_selection: self.effective_loop_selection(),
            loop_enabled: self.loop_enabled(),
            snap_guides: self.guide.as_slice(),
            value_snap_guide: self.value_guide,
            ghost_keys,
            selection_rect: self.selection_rect,
            retime_cage: self.cage.get(),
            ripple_ghosts,
            live_reflow_clips,
            live_reflow_clip_data,
            live_reflow_markers,
            live_clip_fade: match self.gesture.as_ref() {
                Some(Gesture::ClipFade(drag)) if drag.lease.is_none() => {
                    Some((drag.track, drag.clip, drag.current_fades))
                }
                _ => None,
            },
            extremum_lock,
            track_extremum_locks,
            pinned_curves: &self.pinned_curves,
            pinned_rows: &self.pinned_rows,
            curve_isolation: self.curve_isolation,
            ghost_curves: if self.ghost_curves_visible {
                &self.ghost_curves
            } else {
                &[]
            },
            context_range: self.context_range,
            razor_preview: self.razor_preview,
            clip_media_bounds: self.clip_media_bounds,
            show_clip_warp_overlay: self.show_clip_warp_overlay,
        }
    }

    /// In live reflow, the renderer substitutes these ranges for committed placements and
    /// draws new split fragments by ID. An empty slice means the Begin layout is in effect.
    pub fn live_reflow_clips(&self) -> &[RippleGhostClip] {
        #[cfg(feature = "nle")]
        if let Some(Gesture::Clip { drag, .. }) = self.gesture.as_ref()
            && drag.mode == RipplePreviewMode::LiveReflow
        {
            return &drag.placements;
        }
        &[]
    }

    pub fn live_reflow_markers(&self) -> &[(MarkerId, TickRange)] {
        #[cfg(feature = "nle")]
        if let Some(Gesture::Clip { drag, .. }) = self.gesture.as_ref()
            && drag.mode == RipplePreviewMode::LiveReflow
        {
            return &drag.marker_placements;
        }
        &[]
    }

    pub fn clip_feasibility(&self) -> Option<EditFeasibility> {
        #[cfg(feature = "nle")]
        if let Some(Gesture::Clip { drag, .. }) = self.gesture.as_ref() {
            return Some(drag.feasibility);
        }
        None
    }

    pub fn hit_test(&self, doc: &TimelineDoc, pointer_px: Point) -> HitTarget {
        self.refresh_cage(doc);
        self.oracle(doc, true).hit_test(pointer_px)
    }

    /// Reference brute-force hit-test bypassing [`super::super::GraphSpatialIndex`].
    pub fn hit_test_brute_force(&self, doc: &TimelineDoc, pointer_px: Point) -> HitTarget {
        self.refresh_cage(doc);
        self.oracle(doc, true).hit_test_brute_force(pointer_px)
    }

    /// Resolves a canvas-local point using this pane's current projection and hit radii.
    /// Synchronize the session with the document after external edits before calling this method.
    pub fn hit_test_point(&self, doc: &TimelineDoc, point_px: (f32, f32)) -> Result<HitTarget> {
        self.check_document(doc)?;
        self.viewport.validate_for_projection()?;
        if let ReadView::Preview(lease) = self.read_view() {
            doc.validate_lease(lease)?;
        }
        self.try_refresh_rows(doc)?;
        Ok(self.hit_test(doc, point_px))
    }

    pub(in crate::interaction) fn oracle<'a>(
        &'a self,
        doc: &'a TimelineDoc,
        cage: bool,
    ) -> HitTest<'a> {
        let mut overlay = self.overlay_input();
        // A noninteractive cage must not intercept keys or empty-space marquee starts.
        if !cage || !self.capabilities.contains(Caps::KEY_EDIT) {
            overlay.retime_cage = None;
        }
        if self.grouped.borrow().version != self.selection.version {
            let mut grouped = self.grouped.borrow_mut();
            grouped.keys.clone_from(&self.selection.keys);
            grouped.keys.sort_unstable();
            grouped.version = self.selection.version;
        }
        let view = self.read_view();
        let mut oracle =
            HitTest::with_index(doc, &self.viewport, view, &overlay, Some(&self.grouped));
        oracle.rows = self.try_refresh_rows(doc).ok().map(|()| &self.rows);
        oracle.sticky = Some(&self.sticky_rows);
        oracle.ruler_markers = Some(&self.ruler_marker_scratch);
        oracle.spatial = Some(&self.spatial);
        oracle.spatial_cache_key = Some(super::super::spatial::SpatialCacheKey {
            stamp: doc.stamp(),
            preview_seq: (view != ReadView::Committed).then(|| doc.preview_seq()),
            read_view: view,
            viewport: self.viewport,
            row_versions: self.row_versions(),
            pinned_curves: self.pinned_curves.version,
            curve_isolation: self.curve_isolation,
            extremum_lock: overlay
                .extremum_lock
                .map(|(a, b)| (a.to_bits(), b.to_bits())),
        });
        oracle.playhead_hit_mode = self.profile.playhead_hit_mode;
        oracle.radii = self.hit_radii;
        oracle
    }

    pub(super) fn try_refresh_rows(&self, doc: &TimelineDoc) -> Result<()> {
        let data = if self.track_filter.animated_only
            || self.track_filter.selected_only
            || self.track_filter.has_modifiers_only
        {
            doc.revisions().data
        } else {
            0
        };
        let source = (data, self.row_versions());
        let current = self.rows.borrow();
        let heights = (self.viewport.layout, self.row_height_overrides.version);
        let filter_changed = !current.topology.is_current(doc) || current.source != Some(source);
        if filter_changed || current.heights != Some(heights) {
            drop(current);
            let mut rows = self.rows.try_borrow_mut().map_err(|_| {
                crate::CoreError::EditRejected("pane rows in use by another document")
            })?;
            if filter_changed {
                rows.rebuild(doc, &self.overlay_input(), &self.viewport.layout);
            } else {
                rows.expanded.rebuild_heights(
                    doc,
                    &self.viewport.layout,
                    &self.row_height_overrides,
                );
            }
            rows.heights = Some(heights);
            rows.source = Some(source);
            self.rows_gen.set(self.rows_gen.get().wrapping_add(1));
        }
        Ok(())
    }

    pub(crate) fn indexed_rows(&self, doc: &TimelineDoc) -> Result<core::cell::Ref<'_, PaneRows>> {
        self.try_refresh_rows(doc)?;
        Ok(self.rows.borrow())
    }

    pub(super) fn geometry<'a>(&'a self, doc: &'a TimelineDoc) -> Geometry<'a> {
        Geometry::new(
            doc,
            &self.viewport,
            self.read_view(),
            TrackVisibility {
                raw: self.overlay_input().track_visibility(),
                cache: self.try_refresh_rows(doc).ok().map(|()| &self.rows),
            },
        )
        .with_pinned_rows(&self.pinned_rows, Some(&self.sticky_rows))
    }
}
