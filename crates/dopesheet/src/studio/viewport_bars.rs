//! Headless horizontal time range-bar and vertical value range-bar controller (`no_std + alloc`).

use crate::error::{CoreError, Result};
use crate::interaction::{BoundsScope, TimelineSession};
use crate::model::{TimeBounds, TimelineDoc, TrackKind, UnitTag};
use crate::time::{Tick, TickReal};
use crate::view::{
    QuatGraphMode, RangeBarConfig, RangeBarGeometry, TimeRangeBar, TimeRangeDrag, ValueRangeBar,
    ValueRangeDrag, ViewMode, YAxisMode,
};

/// Stateful controller managing horizontal time range-bar and vertical Graph Editor value
/// range-bar drags directly against a [`TimelineSession`] and [`TimelineDoc`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ViewportBarsController {
    time_drag: Option<TimeRangeDrag>,
    time_min_span: TickReal,
    value_drag: Option<ValueRangeDrag>,
    value_min_span: f64,
}

impl ViewportBarsController {
    #[inline]
    pub const fn new() -> Self {
        Self {
            time_drag: None,
            time_min_span: TickReal::ZERO,
            value_drag: None,
            value_min_span: 0.0,
        }
    }

    #[inline]
    pub const fn is_dragging(&self) -> bool {
        self.time_drag.is_some() || self.value_drag.is_some()
    }

    #[inline]
    pub const fn time_drag(&self) -> Option<TimeRangeDrag> {
        self.time_drag
    }

    #[inline]
    pub const fn value_drag(&self) -> Option<ValueRangeDrag> {
        self.value_drag
    }

    /// Returns `false` when the effective Graph Editor Y axis is [`YAxisMode::Normalized`]
    /// (either explicitly or via mixed units under [`YAxisMode::GroupedByUnit`]), where
    /// raw `value_min`/`value_max` range-bar edits have no visual effect.
    pub fn value_bar_interactive(&self, session: &TimelineSession, doc: &TimelineDoc) -> bool {
        !effective_y_axis_is_normalized(session, doc)
    }

    /// Computes the horizontal time range-bar domain (anchored to the active drag domain while
    /// dragging, otherwise padded union of viewport window, document content, and `work_range`).
    pub fn time_bar_domain(
        &self,
        session: &TimelineSession,
        doc: &TimelineDoc,
    ) -> Result<TimeBounds> {
        if let Some(drag) = self.time_drag {
            return Ok(drag.domain());
        }
        let window = time_window(session)?;
        let mut lo = window.min;
        let mut hi = window.max;
        if let Ok(Some(content)) = session.time_bounds(doc, BoundsScope::Document) {
            if content.min < lo {
                lo = content.min;
            }
            if content.max > hi {
                hi = content.max;
            }
        }
        if let Some(work) = session.work_range() {
            let w_lo = TickReal::from(work.start());
            let w_hi = TickReal::from(work.end());
            if w_lo < lo {
                lo = w_lo;
            }
            if w_hi > hi {
                hi = w_hi;
            }
        }
        if hi <= lo {
            let fallback_span = TickReal::from(Tick(doc.timebase().ticks_per_second.max(1))).0;
            hi = TickReal(lo.0.saturating_add(fallback_span));
        }
        let span = hi.0.abs_diff(lo.0);
        let pad = (span / 12) as i128;
        let padded_lo = TickReal(lo.0.saturating_sub(pad));
        let padded_hi = TickReal(hi.0.saturating_add(pad));
        Ok(TimeBounds::new(
            padded_lo.min(window.min),
            padded_hi.max(window.max),
        ))
    }

    /// Computes the vertical value range-bar domain (anchored to the active drag domain while
    /// dragging, otherwise padded union of viewport value window and all curve key values).
    pub fn value_bar_domain(&self, session: &TimelineSession, doc: &TimelineDoc) -> [f64; 2] {
        if let Some(drag) = self.value_drag {
            return drag.domain();
        }
        let window = value_window(session);
        let mut lo = window[0];
        let mut hi = window[1];
        for (_, entry) in doc.tracks() {
            if let TrackKind::Curve(curve) = entry.kind() {
                for &v in curve.values() {
                    if v.is_finite() {
                        lo = lo.min(v);
                        hi = hi.max(v);
                    }
                }
            }
        }
        let [padded_lo, padded_hi] = pad_value_bounds(lo, hi);
        let mut dom_lo = padded_lo.min(window[0]);
        let mut dom_hi = padded_hi.max(window[1]);
        if !(dom_hi - dom_lo).is_finite() {
            // Keep `window` contained inside `[dom_lo, dom_hi]` while guaranteeing a finite span.
            let max_hi = (dom_lo + f64::MAX).min(f64::MAX);
            if max_hi >= window[1] && (max_hi - dom_lo).is_finite() {
                dom_hi = max_hi;
            } else {
                let min_lo = (dom_hi - f64::MAX).max(-f64::MAX);
                if min_lo <= window[0] && (dom_hi - min_lo).is_finite() {
                    dom_lo = min_lo;
                } else {
                    let half = f64::MAX * 0.499_999_999_999;
                    let mid = window[0].midpoint(window[1]);
                    dom_lo = (mid - half).clamp(-f64::MAX, window[0]);
                    dom_hi = (mid + half).clamp(window[1], f64::MAX);
                }
            }
        }
        [dom_lo, dom_hi]
    }

    /// Projects the current horizontal time range-bar thumb and handle geometry.
    pub fn time_bar_geometry(
        &self,
        session: &TimelineSession,
        doc: &TimelineDoc,
        config: RangeBarConfig,
    ) -> Result<RangeBarGeometry> {
        let domain = self.time_bar_domain(session, doc)?;
        TimeRangeBar::project(domain, time_window(session)?, config)
    }

    /// Projects the current vertical value range-bar thumb and handle geometry.
    pub fn value_bar_geometry(
        &self,
        session: &TimelineSession,
        doc: &TimelineDoc,
        config: RangeBarConfig,
    ) -> Result<RangeBarGeometry> {
        let domain = self.value_bar_domain(session, doc);
        ValueRangeBar::project(domain, value_window(session), config)
    }

    /// Handles a primary pointer press on the horizontal time range bar.
    /// Starts a thumb/handle drag or jumps immediately when clicking the empty trough.
    pub fn pointer_down_time_bar(
        &mut self,
        session: &mut TimelineSession,
        doc: &TimelineDoc,
        config: RangeBarConfig,
        pointer_px: f32,
    ) -> Result<bool> {
        let domain = self.time_bar_domain(session, doc)?;
        let window = time_window(session)?;
        if let Some(drag) = TimeRangeBar::begin_drag(domain, window, config, pointer_px)? {
            let tps = doc.timebase().ticks_per_second.max(1);
            let base_min = TickReal::from(Tick((tps / 1000).max(1))).0 as u128;
            let start_window = TimeRangeBar::cancel_drag(&drag);
            let start_span = start_window.max.0.abs_diff(start_window.min.0);
            let domain_span = drag.domain().max.0.abs_diff(drag.domain().min.0);
            let clamped = base_min
                .min(start_span)
                .min(domain_span / 2)
                .max(1)
                .min(domain_span)
                .min(i128::MAX as u128);
            self.time_drag = Some(drag);
            self.time_min_span = TickReal(clamped as i128);
            Ok(true)
        } else {
            let jumped = TimeRangeBar::jump_to(domain, window, config, pointer_px)?;
            write_time_window(session, jumped, TickReal(1), domain.max)
        }
    }

    /// Updates an active horizontal time range-bar drag.
    pub fn pointer_move_time_bar(
        &mut self,
        session: &mut TimelineSession,
        pointer_px: f32,
    ) -> Result<bool> {
        let Some(drag) = self.time_drag else {
            return Ok(false);
        };
        let domain_span = drag.domain().max.0.abs_diff(drag.domain().min.0);
        let clamped_min = TickReal(
            (self.time_min_span.0.max(1) as u128)
                .min(domain_span.max(1))
                .min(i128::MAX as u128) as i128,
        );
        let next = TimeRangeBar::drag_to(&drag, pointer_px, clamped_min)?;
        write_time_window(session, next, clamped_min, drag.domain().max)
    }

    /// Ends an active horizontal time range-bar drag. Returns `true` if a drag was active.
    pub fn pointer_up_time_bar(&mut self) -> bool {
        self.time_min_span = TickReal::ZERO;
        self.time_drag.take().is_some()
    }

    /// Cancels an active horizontal time range-bar drag, restoring its starting time window.
    pub fn cancel_time_bar(&mut self, session: &mut TimelineSession) -> Result<bool> {
        self.time_min_span = TickReal::ZERO;
        let Some(drag) = self.time_drag.take() else {
            return Ok(false);
        };
        let orig = TimeRangeBar::cancel_drag(&drag);
        write_time_window(session, orig, TickReal(1), drag.domain().max)
    }

    /// Handles a double-click on the horizontal time range bar by framing all timeline content
    /// (falling back to `work_range` when the document has no authored items).
    pub fn double_click_time_bar(
        &mut self,
        session: &mut TimelineSession,
        doc: &TimelineDoc,
    ) -> Result<bool> {
        self.time_drag = None;
        self.time_min_span = TickReal::ZERO;
        if session.frame_all(doc)? {
            return Ok(true);
        }
        if let Some(work) = session.work_range() {
            let before = session.viewport;
            session
                .viewport
                .frame_ticks(work.start(), work.end(), true)?;
            return Ok(session.viewport != before);
        }
        Ok(false)
    }

    /// Handles a primary pointer press on the vertical value range bar (`pointer_px` measured
    /// bottom-up from the bottom of the bar track).
    pub fn pointer_down_value_bar(
        &mut self,
        session: &mut TimelineSession,
        doc: &TimelineDoc,
        config: RangeBarConfig,
        pointer_px: f32,
    ) -> Result<bool> {
        if !self.value_bar_interactive(session, doc) {
            self.value_drag = None;
            self.value_min_span = 0.0;
            return Ok(false);
        }
        let domain = self.value_bar_domain(session, doc);
        let window = value_window(session);
        if let Some(drag) = ValueRangeBar::begin_drag(domain, window, config, pointer_px)? {
            let start_window = ValueRangeBar::cancel_drag(&drag);
            let start_span = (start_window[1] - start_window[0]).abs();
            let domain_span = (drag.domain()[1] - drag.domain()[0]).abs();
            let scale = start_span
                .max(start_window[0].abs())
                .max(start_window[1].abs());
            let floor = (f64::EPSILON * scale.max(1e-18)).max(f64::MIN_POSITIVE);
            let min_span = (domain_span * 1e-4)
                .min(start_span)
                .min(domain_span * 0.5)
                .max(floor)
                .min(start_span)
                .min(domain_span);
            self.value_drag = Some(drag);
            self.value_min_span = min_span;
            Ok(true)
        } else {
            let jumped = ValueRangeBar::jump_to(domain, window, config, pointer_px)?;
            write_value_window(session, jumped)
        }
    }

    /// Updates an active vertical value range-bar drag (`pointer_px` bottom-up).
    pub fn pointer_move_value_bar(
        &mut self,
        session: &mut TimelineSession,
        pointer_px: f32,
    ) -> Result<bool> {
        if matches!(
            session.viewport.mode,
            ViewMode::GraphEditor {
                y_mode: YAxisMode::Normalized
            } | ViewMode::Split {
                y_mode: YAxisMode::Normalized,
                ..
            }
        ) {
            self.value_drag = None;
            self.value_min_span = 0.0;
            return Ok(false);
        }
        let Some(drag) = self.value_drag else {
            return Ok(false);
        };
        let next = ValueRangeBar::drag_to(&drag, pointer_px, self.value_min_span)?;
        write_value_window(session, next)
    }

    /// Ends an active vertical value range-bar drag. Returns `true` if a drag was active.
    pub fn pointer_up_value_bar(&mut self) -> bool {
        self.value_min_span = 0.0;
        self.value_drag.take().is_some()
    }

    /// Cancels an active vertical value range-bar drag, restoring its starting value window.
    pub fn cancel_value_bar(&mut self, session: &mut TimelineSession) -> Result<bool> {
        self.value_min_span = 0.0;
        let Some(drag) = self.value_drag.take() else {
            return Ok(false);
        };
        let orig = ValueRangeBar::cancel_drag(&drag);
        write_value_window(session, orig)
    }

    /// Cancels any active time or value range-bar drag, restoring original viewport bounds.
    pub fn cancel_all(&mut self, session: &mut TimelineSession) -> Result<bool> {
        let a = self.cancel_time_bar(session)?;
        let b = self.cancel_value_bar(session)?;
        Ok(a || b)
    }

    /// Handles a double-click on the vertical value range bar by fitting the Graph Editor Y axis
    /// cleanly to all document curve values with 12% padding (preserving the horizontal time window).
    pub fn double_click_value_bar(
        &mut self,
        session: &mut TimelineSession,
        doc: &TimelineDoc,
    ) -> Result<bool> {
        self.value_drag = None;
        self.value_min_span = 0.0;
        if !self.value_bar_interactive(session, doc) {
            return Ok(false);
        }
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for (_, entry) in doc.tracks() {
            if let TrackKind::Curve(curve) = entry.kind() {
                for &v in curve.values() {
                    if v.is_finite() {
                        lo = lo.min(v);
                        hi = hi.max(v);
                    }
                }
            }
        }
        let target = if lo.is_finite() && hi.is_finite() {
            pad_value_bounds(lo, hi)
        } else {
            [-1.5, 1.5]
        };
        write_value_window(session, target)
    }
}

fn effective_y_axis_is_normalized(session: &TimelineSession, doc: &TimelineDoc) -> bool {
    let mode = match session.viewport.mode {
        ViewMode::GraphEditor { y_mode } | ViewMode::Split { y_mode, .. } => y_mode,
        ViewMode::DopeSheet | _ => YAxisMode::Raw,
    };
    if mode != YAxisMode::GroupedByUnit {
        return mode == YAxisMode::Normalized;
    }
    let quat_unit = match session.viewport.quat_graph_mode {
        QuatGraphMode::AngularVelocityDeg => UnitTag::Degrees,
        QuatGraphMode::AngularVelocityRad => UnitTag::Radians,
        QuatGraphMode::ComponentsXyzw | _ => UnitTag::Unitless,
    };
    let mut first_unit: Option<UnitTag> = None;
    let mut inspect_entry = |entry: &crate::model::TrackEntry| -> bool {
        let unit = match entry.kind() {
            TrackKind::Curve(_) => entry.properties().unit,
            TrackKind::Quat(_) => quat_unit,
            _ => return false,
        };
        if let Some(first) = first_unit {
            first != unit
        } else {
            first_unit = Some(unit);
            false
        }
    };
    if let Ok(query) = session.pane_query(doc) {
        for row in 0..query.row_count() {
            if let Some(tid) = query.track_at_row(row)
                && let Some(entry) = doc.track(tid)
                && inspect_entry(entry)
            {
                return true;
            }
        }
        return false;
    }
    for (_, entry) in doc.tracks() {
        if inspect_entry(entry) {
            return true;
        }
    }
    false
}

/// Computes finite 12%-padded `[min, max]` bounds around `[lo, hi]` with a strictly finite span
/// `(max - min).is_finite()` (never overflowing to `±inf` on extreme values like `±1e308`) and
/// preserving sub-`1e-9` scales cleanly.
fn pad_value_bounds(lo: f64, hi: f64) -> [f64; 2] {
    let half_max = f64::MAX * 0.499_999_999_999;
    let half_span = (hi * 0.5 - lo * 0.5).abs();
    let pad = if half_span > 0.0 {
        (half_span * 0.24).min(half_max * 0.24)
    } else {
        (lo.abs() * 0.12).max(0.5)
    };
    let mut padded_lo = (lo - pad).clamp(-f64::MAX, f64::MAX);
    let mut padded_hi = (hi + pad).clamp(-f64::MAX, f64::MAX);
    if !(padded_hi - padded_lo).is_finite() {
        let mid = lo.midpoint(hi);
        padded_lo = (mid - half_max).clamp(-f64::MAX, f64::MAX);
        padded_hi = (mid + half_max).clamp(-f64::MAX, f64::MAX);
        if !(padded_hi - padded_lo).is_finite() {
            padded_lo = -half_max;
            padded_hi = half_max;
        }
    }
    if padded_lo >= padded_hi {
        if padded_hi < f64::MAX {
            padded_hi = padded_hi.next_up();
        } else {
            padded_lo = padded_lo.next_down();
        }
    }
    [padded_lo, padded_hi]
}

fn time_window(session: &TimelineSession) -> Result<TimeBounds> {
    let vp = &session.viewport;
    Ok(TimeBounds::new(vp.time_min, vp.time_max()?))
}

const fn value_window(session: &TimelineSession) -> [f64; 2] {
    [session.viewport.value_min, session.viewport.value_max]
}

fn write_time_window(
    session: &mut TimelineSession,
    bounds: TimeBounds,
    min_span: TickReal,
    limit: TickReal,
) -> Result<bool> {
    let before = session.viewport;
    if bounds.min == before.time_min && before.time_max().ok() == Some(bounds.max) {
        return Ok(false);
    }
    let mut candidate = before;
    candidate.time_min = bounds.min;
    candidate.time_spanned = bounds.max.diff_f64(bounds.min);
    if !candidate.time_max().is_ok_and(|end| end <= limit) {
        candidate.time_spanned = candidate.time_spanned.next_down();
    }
    if candidate.time_max()?.0.abs_diff(bounds.min.0) < min_span.0 as u128 {
        candidate.time_spanned = candidate.time_spanned.next_up();
    }
    let end = candidate.time_max()?;
    if end > limit || end <= bounds.min || end.0.abs_diff(bounds.min.0) < min_span.0 as u128 {
        return Err(CoreError::NonFiniteOrOutOfDomain("time window"));
    }
    candidate.validate()?;
    session.viewport = candidate;
    Ok(session.viewport != before)
}

fn write_value_window(session: &mut TimelineSession, window: [f64; 2]) -> Result<bool> {
    let before = session.viewport;
    let mut candidate = before;
    candidate.value_min = window[0];
    candidate.value_max = window[1];
    candidate.validate()?;
    session.viewport = candidate;
    Ok(session.viewport != before)
}
