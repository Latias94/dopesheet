//! Headless horizontal time range-bar and vertical value range-bar controller (`no_std + alloc`).

use crate::error::{CoreError, Result};
use crate::interaction::{BoundsScope, TimelineSession};
use crate::model::{TimeBounds, TimelineDoc, TrackKind};
use crate::time::{FLICKS_PER_SECOND, Tick, TickReal};
use crate::view::{
    RangeBarConfig, RangeBarGeometry, TimeRangeBar, TimeRangeDrag, ValueRangeBar, ValueRangeDrag,
};

/// Stateful controller managing horizontal time range-bar and vertical Graph Editor value
/// range-bar drags directly against a [`TimelineSession`] and [`TimelineDoc`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ViewportBarsController {
    time_drag: Option<TimeRangeDrag>,
    value_drag: Option<ValueRangeDrag>,
}

impl ViewportBarsController {
    #[inline]
    pub const fn new() -> Self {
        Self {
            time_drag: None,
            value_drag: None,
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
            hi = TickReal(lo.0.saturating_add(TickReal::from(Tick(FLICKS_PER_SECOND)).0));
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
        let span = (hi - lo).abs().max(1.0);
        let pad = span * 0.12;
        [(lo - pad).min(window[0]), (hi + pad).max(window[1])]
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
            self.time_drag = Some(drag);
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
        let min_span = TickReal::from(Tick((FLICKS_PER_SECOND / 1000).max(1)));
        let domain_span = drag.domain().max.0.abs_diff(drag.domain().min.0);
        let clamped_min = TickReal(min_span.0.min((domain_span / 2).max(1) as i128));
        let next = TimeRangeBar::drag_to(&drag, pointer_px, clamped_min)?;
        write_time_window(session, next, clamped_min, drag.domain().max)
    }

    /// Ends an active horizontal time range-bar drag. Returns `true` if a drag was active.
    pub fn pointer_up_time_bar(&mut self) -> bool {
        self.time_drag.take().is_some()
    }

    /// Cancels an active horizontal time range-bar drag, restoring its starting time window.
    pub fn cancel_time_bar(&mut self, session: &mut TimelineSession) -> Result<bool> {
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
        let domain = self.value_bar_domain(session, doc);
        let window = value_window(session);
        if let Some(drag) = ValueRangeBar::begin_drag(domain, window, config, pointer_px)? {
            self.value_drag = Some(drag);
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
        let Some(drag) = self.value_drag else {
            return Ok(false);
        };
        let window = value_window(session);
        let domain_span = (drag.domain()[1] - drag.domain()[0]).abs();
        let win_span = (window[1] - window[0]).abs().max(1e-9);
        let min_span = (domain_span * 1e-4).min(win_span).max(1e-9);
        let next = ValueRangeBar::drag_to(&drag, pointer_px, min_span)?;
        write_value_window(session, next)
    }

    /// Ends an active vertical value range-bar drag. Returns `true` if a drag was active.
    pub fn pointer_up_value_bar(&mut self) -> bool {
        self.value_drag.take().is_some()
    }

    /// Cancels an active vertical value range-bar drag, restoring its starting value window.
    pub fn cancel_value_bar(&mut self, session: &mut TimelineSession) -> Result<bool> {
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
            let span = (hi - lo).abs();
            let pad = if span > 1e-6 { span * 0.12 } else { 0.5 };
            [lo - pad, hi + pad]
        } else {
            [-1.5, 1.5]
        };
        write_value_window(session, target)
    }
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
