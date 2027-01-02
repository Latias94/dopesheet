use super::{
    CoreError, Modifiers, Point, Result, TimelineDoc, TimelineInput, TimelineSession, TrackFilter,
    TrackId, TrackKind, Viewport2D, WheelGranularity, finite_point, in_pane,
};
use crate::view::{RowLayoutConfig, ScrollAlignment};

impl TimelineSession {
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
        self.reconcile_viewport(doc)?;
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
        let scrolled = self.reconcile_viewport(doc)?;
        self.refresh_cage(doc);
        Ok(changed || scrolled)
    }

    /// Resolve document-dependent display settings against the current expanded rows.
    pub fn reconcile_viewport(&mut self, doc: &TimelineDoc) -> Result<bool> {
        let before = self.viewport;
        self.clamp_track_scroll(doc)?;
        self.viewport.ruler_mode = before.ruler_mode.resolve_for_timebase(doc.timebase());
        Ok(self.viewport != before)
    }

    pub fn scroll_to_track(
        &mut self,
        doc: &TimelineDoc,
        track: TrackId,
        alignment: ScrollAlignment,
    ) -> Result<bool> {
        let next = {
            let query = self.pane_query(doc)?;
            let Some(row) = query.row_of_track(track) else {
                return Ok(false);
            };
            query
                .row_axis()
                .scroll_y_for_row(row, query.row_count(), alignment)
        };
        let changed = self.viewport.scroll_y_px.to_bits() != next.to_bits();
        self.viewport.scroll_y_px = next;
        Ok(changed)
    }

    pub fn set_row_height_anchored(
        &mut self,
        doc: &TimelineDoc,
        new_row_height_px: f32,
        anchor_y_px: f32,
    ) -> Result<bool> {
        self.set_layout_anchored(
            doc,
            RowLayoutConfig {
                row_height_px: new_row_height_px,
                ..self.viewport.layout
            },
            anchor_y_px,
        )
    }

    pub fn set_layout_anchored(
        &mut self,
        doc: &TimelineDoc,
        new_layout: RowLayoutConfig,
        anchor_y_px: f32,
    ) -> Result<bool> {
        let before = self.viewport;
        Viewport2D {
            layout: new_layout,
            ..before
        }
        .validate()?;
        let anchor = self.row_anchor(doc, anchor_y_px)?;
        self.viewport.layout = new_layout;
        self.restore_row_anchor(doc, anchor, anchor_y_px)?;
        self.reconcile_viewport(doc)?;
        self.refresh_cage(doc);
        Ok(self.viewport != before)
    }

    fn row_anchor(&self, doc: &TimelineDoc, y: f32) -> Result<(usize, f64)> {
        if !y.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("row anchor"));
        }
        Ok(self.pane_query(doc)?.row_axis().anchor(y))
    }
    fn restore_row_anchor(
        &mut self,
        doc: &TimelineDoc,
        anchor: (usize, f64),
        y: f32,
    ) -> Result<()> {
        let next = self
            .pane_query(doc)?
            .row_axis()
            .scroll_for_anchor(anchor, y);
        self.viewport.scroll_y_px = next;
        Ok(())
    }
    pub fn row_height_override(&self, track: TrackId) -> Option<f32> {
        let i = self
            .row_height_overrides
            .binary_search_by_key(&track, |e| e.0)
            .ok()?;
        Some(self.row_height_overrides[i].1)
    }
    pub fn clear_row_height_overrides(&mut self) {
        if !self.row_height_overrides.is_empty() {
            self.row_height_overrides.clear();
        }
    }
    pub fn set_track_row_height_anchored(
        &mut self,
        doc: &TimelineDoc,
        track: TrackId,
        height: Option<f32>,
        anchor_y_px: f32,
    ) -> Result<bool> {
        self.set_track_row_height(doc, track, height, Some(anchor_y_px))
    }
    /// Set an absolute pixel height, or remove the override to inherit the layout.
    pub fn set_track_row_height(
        &mut self,
        doc: &TimelineDoc,
        track: TrackId,
        height: Option<f32>,
        anchor_y_px: Option<f32>,
    ) -> Result<bool> {
        self.check_document(doc)?;
        self.viewport.validate()?;
        doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
        if height.is_some_and(|h| !h.is_finite() || h < 1.0) {
            return Err(CoreError::NonFiniteOrOutOfDomain("row height"));
        }
        let anchor = anchor_y_px.map(|y| self.row_anchor(doc, y)).transpose()?;
        if self.row_height_override(track) == height {
            return Ok(false);
        }
        match (
            self.row_height_overrides
                .binary_search_by_key(&track, |e| e.0),
            height,
        ) {
            (Ok(i), Some(h)) => self.row_height_overrides[i].1 = h,
            (Err(i), Some(h)) => self.row_height_overrides.insert(i, (track, h)),
            (Ok(i), None) => {
                self.row_height_overrides.remove(i);
            }
            (Err(_), None) => return Ok(false),
        }
        if let Some((a, y)) = anchor.zip(anchor_y_px) {
            self.restore_row_anchor(doc, a, y)?;
        }
        self.reconcile_viewport(doc)?;
        self.refresh_cage(doc);
        Ok(true)
    }
    pub fn clamp_track_scroll(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.scroll_tracks(doc, 0.0)
    }

    pub fn scroll_tracks(&mut self, doc: &TimelineDoc, delta_px: f32) -> Result<bool> {
        if !delta_px.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("track scroll"));
        }
        let metrics = self.pane_query(doc)?.row_metrics();
        let next = (self.viewport.scroll_y_px + delta_px).clamp(0.0, metrics.max_scroll_y_px);
        let previous = self.viewport;
        self.viewport.scroll_y_px = next;
        Ok(self.viewport != previous)
    }

    pub(super) fn pan_vertical(&mut self, doc: &TimelineDoc, y: f32, delta: f32) -> Result<()> {
        self.viewport.validate_for_projection()?;
        let panes = self.viewport.pane_y_ranges();
        if let Some((top, bottom)) = panes.graph.filter(|&pane| in_pane(y, pane)) {
            self.viewport.pan_y(delta, bottom - top)?;
        } else if panes.dopesheet.is_some() {
            self.scroll_tracks(doc, delta)?;
        }
        Ok(())
    }

    pub(super) fn wheel(
        &mut self,
        doc: &TimelineDoc,
        delta: Point,
        pointer: Point,
        modifiers: Modifiers,
        granularity: WheelGranularity,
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
            let factor = zoom();
            self.suspend_follow_if_playing();
            if granularity == WheelGranularity::Pixel || self.profile.reduced_motion {
                self.viewport_animator.interrupt_x();
                self.viewport
                    .zoom_x_at(pointer.0, factor, 1.0, i64::MAX as f64)?;
            } else {
                let dest = self.viewport_animator.target_viewport(self.viewport);
                let new_span = (dest.time_spanned / factor).clamp(1.0, i64::MAX as f64);
                if new_span.to_bits() != dest.time_spanned.to_bits() {
                    let anchor_tick = self.viewport.x_to_tick_real(f64::from(pointer.0))?;
                    let width = f64::from(self.viewport.canvas_px.0);
                    let frac = (f64::from(pointer.0) / width).clamp(0.0, 1.0);
                    let raw_min =
                        super::super::motion::offset_tick_real(anchor_tick, -(frac * new_span));
                    self.viewport_animator.set_target_x(
                        &mut self.viewport,
                        raw_min,
                        new_span,
                        Some((pointer.0, anchor_tick)),
                        super::super::motion::ZOOM_TAU_SECS,
                        self.profile.reduced_motion,
                    )?;
                }
            }
        } else if modifiers.alt
            && let Some((top, bottom)) = self
                .viewport
                .pane_y_ranges()
                .graph
                .filter(|&pane| in_pane(pointer.1, pane))
        {
            let factor = zoom();
            if granularity == WheelGranularity::Pixel || self.profile.reduced_motion {
                self.viewport_animator.interrupt_y();
                self.viewport
                    .zoom_y_at(pointer.1, factor, top, bottom - top, 1.0e-9, 1.0e100)?;
            } else {
                let dest = self.viewport_animator.target_viewport(self.viewport);
                let h = f64::from(bottom - top);
                let anchor_val =
                    self.viewport
                        .y_to_value_f64(f64::from(pointer.1), f64::from(top), h);
                let new_vspan = ((dest.value_max - dest.value_min) / factor).clamp(1.0e-9, 1.0e100);
                let frac_from_bottom = (f64::from(bottom - pointer.1) / h).clamp(0.0, 1.0);
                let target_vmin = anchor_val - frac_from_bottom * new_vspan;
                let target_vmax = target_vmin + new_vspan;
                self.viewport_animator.set_target_y(
                    &mut self.viewport,
                    target_vmin,
                    target_vmax,
                    Some((pointer.1, anchor_val, (top, bottom))),
                    super::super::motion::ZOOM_TAU_SECS,
                    self.profile.reduced_motion,
                )?;
            }
        } else {
            let scale = self.profile.wheel_pan_px_per_line;
            let delta = (delta.0 * scale, delta.1 * scale);
            let horizontal = if modifiers.shift {
                delta.0 + delta.1
            } else {
                delta.0
            };
            if horizontal != 0.0 {
                self.viewport_animator.interrupt_x();
                self.suspend_follow_if_playing();
                self.viewport.pan_x(horizontal)?;
            }
            if !modifiers.shift {
                if delta.1 != 0.0
                    && self
                        .viewport
                        .pane_y_ranges()
                        .graph
                        .is_some_and(|pane| in_pane(pointer.1, pane))
                {
                    self.viewport_animator.interrupt_y();
                }
                self.pan_vertical(doc, pointer.1, delta.1)?;
            }
        }
        Ok(())
    }

    /// Convert logical scroll pixels (positive right/down) to the core wheel convention
    /// using [`WheelGranularity::Pixel`] (0 ms response, suited for trackpads).
    pub fn wheel_input(
        &self,
        pointer_px: Point,
        delta: Point,
        modifiers: Modifiers,
    ) -> TimelineInput {
        self.wheel_input_with_granularity(pointer_px, delta, modifiers, WheelGranularity::Pixel)
    }

    /// Convert logical scroll deltas to the core wheel convention with an explicit granularity.
    pub fn wheel_input_with_granularity(
        &self,
        pointer_px: Point,
        delta: Point,
        modifiers: Modifiers,
        granularity: WheelGranularity,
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
            granularity,
        }
    }
}
