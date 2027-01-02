//! Geometry shared by hit-testing, snapping, and session gestures.

use crate::id::{KeyId, TrackId};
use crate::model::preview::{PreviewCurveTrack, ReadView, ResolvedCurveTrack};
use crate::model::{CurveTrack, TimelineDoc, TrackEntry, TrackFlags, TrackKind};
use crate::time::{Tick, TickReal};
use crate::view::curve_normalization_bounds;
use crate::view::{
    RowAxis, SelectionRectPx, StickyRowLayout, TrackVisibility, ViewMode, Viewport2D, YAxisMode,
};
use core::cell::RefCell;

pub(super) type Point = (f32, f32);
pub(super) type Pane = (f32, f32);

/// Unclipped and region-clipped canvas-local vertical bounds for one `DopeSheet` row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SheetRowBounds {
    pub top: f64,
    pub bottom: f64,
    pub clip_top: f64,
    pub clip_bottom: f64,
    pub pinned: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Geometry<'a> {
    pub doc: &'a TimelineDoc,
    pub viewport: &'a Viewport2D,
    pub view: ReadView,
    pub visibility: TrackVisibility<'a>,
    pinned_rows: &'a [TrackId],
    sticky: Option<&'a RefCell<StickyRowLayout>>,
    normalized: Option<bool>,
}

impl<'a> Geometry<'a> {
    pub fn new(
        doc: &'a TimelineDoc,
        viewport: &'a Viewport2D,
        view: ReadView,
        visibility: TrackVisibility<'a>,
    ) -> Self {
        Self {
            doc,
            viewport,
            view,
            visibility,
            pinned_rows: &[],
            sticky: None,
            normalized: None,
        }
    }

    pub fn with_pinned_rows(
        mut self,
        pinned_rows: &'a [TrackId],
        sticky: Option<&'a RefCell<StickyRowLayout>>,
    ) -> Self {
        self.pinned_rows = pinned_rows;
        self.sticky = sticky;
        self
    }

    /// Pre-resolves `YAxisMode::GroupedByUnit` normalization once before iterating tracks,
    /// avoiding O(T^2) scans during graph hit-testing, marquee updates, and cage projection.
    pub fn with_resolved_axis(mut self) -> Self {
        self.normalized = Some(self.normalized());
        self
    }

    pub fn rows(self) -> impl Iterator<Item = (TrackId, &'a TrackEntry)> + 'a {
        self.visibility
            .rows(self.doc)
            .map(|row| (row.id, row.entry))
    }

    pub fn keys(self, id: TrackId, entry: &'a TrackEntry) -> TrackKeys<'a> {
        if matches!(entry.kind(), TrackKind::Quat(_) | TrackKind::Discrete(_))
            && let Some((times, ids)) = self.doc.timed_gesture(id, self.view)
        {
            return TrackKeys::Timed(times, ids);
        }
        match entry.kind() {
            TrackKind::Curve(_) => match self.doc.resolve_curve_track(id, self.view) {
                Ok(ResolvedCurveTrack::Committed(curve)) => TrackKeys::Curve(curve),
                Ok(ResolvedCurveTrack::Preview(curve)) => TrackKeys::Preview(curve),
                Err(_) => TrackKeys::Timed(&[], &[]),
            },
            TrackKind::Quat(_) => self
                .doc
                .resolve_quat_track(id, self.view)
                .map_or(TrackKeys::Timed(&[], &[]), |track| {
                    TrackKeys::Timed(track.times(), track.dense_to_key())
                }),
            TrackKind::Discrete(_) => self
                .doc
                .resolve_discrete_track(id, self.view)
                .map_or(TrackKeys::Timed(&[], &[]), |track| {
                    TrackKeys::Timed(track.times(), track.dense_to_key())
                }),
            _ => TrackKeys::Timed(&[], &[]),
        }
    }

    pub fn graph_keys(self, id: TrackId, entry: &'a TrackEntry) -> TrackKeys<'a> {
        match self.keys(id, entry) {
            TrackKeys::Preview(track) => TrackKeys::Survivors(track.projected()),
            other => other,
        }
    }

    pub fn x(self, tick: Tick) -> f64 {
        self.viewport.tick_to_x_f64(tick.into())
    }

    /// Returns the canvas-local Y boundary where the scrollable row body begins
    /// (`pane.0 + pinned_rows_height_px`, clamped to `pane.1`).
    pub fn sticky_band_bottom(self, pane: Pane) -> f64 {
        let pane_top = f64::from(pane.0);
        if self.pinned_rows.is_empty() {
            return pane_top;
        }
        let cached = self.visibility.cache.map(RefCell::borrow);
        let axis = RowAxis::for_pane(self.viewport, pane);
        if let (Some(rows), Some(cell)) = (&cached, self.sticky)
            && let Ok(mut guard) = cell.try_borrow_mut()
        {
            guard.prepare_indexed(&rows.expanded, rows.expanded.bind(axis), self.pinned_rows);
            return guard.scrollable_pane_top_px();
        }
        let mut layout = StickyRowLayout::default();
        if let Some(rows) = &cached {
            layout.prepare_indexed(&rows.expanded, rows.expanded.bind(axis), self.pinned_rows);
        } else {
            layout.prepare_streamed(
                axis,
                self.pinned_rows,
                self.visibility.rows(self.doc).enumerate().map(|(i, row)| {
                    (
                        i,
                        row.id,
                        row.depth,
                        row.height(&self.viewport.layout, self.visibility.raw.overrides),
                    )
                }),
            );
        }
        layout.scrollable_pane_top_px()
    }

    pub fn sheet_rows(
        self,
        pane: Pane,
    ) -> impl Iterator<Item = (TrackId, &'a TrackEntry, SheetRowBounds)> + 'a {
        let cached = self.visibility.cache.map(RefCell::borrow);
        let axis = RowAxis::for_pane(self.viewport, pane);
        let pane_top = f64::from(pane.0);
        let pane_bottom = f64::from(pane.1).max(pane_top);
        let has_pins = !self.pinned_rows.is_empty();
        // Prepare StickyRowLayout when pinned rows are active: reuse session's RefCell at 0 B
        // when cached and unborrowed, otherwise fall back to a local StickyRowLayout.
        let mut owned_sticky = None::<StickyRowLayout>;
        let borrowed_sticky = if has_pins {
            if let (Some(rows), Some(cell)) = (&cached, self.sticky)
                && let Ok(mut guard) = cell.try_borrow_mut()
            {
                guard.prepare_indexed(&rows.expanded, rows.expanded.bind(axis), self.pinned_rows);
                drop(guard);
                Some(cell.borrow())
            } else {
                let mut layout = StickyRowLayout::default();
                if let Some(rows) = &cached {
                    layout.prepare_indexed(
                        &rows.expanded,
                        rows.expanded.bind(axis),
                        self.pinned_rows,
                    );
                } else {
                    layout.prepare_streamed(
                        axis,
                        self.pinned_rows,
                        self.visibility.rows(self.doc).enumerate().map(|(i, row)| {
                            (
                                i,
                                row.id,
                                row.depth,
                                row.height(&self.viewport.layout, self.visibility.raw.overrides),
                            )
                        }),
                    );
                }
                owned_sticky = Some(layout);
                None
            }
        } else {
            None
        };
        let mut extent = 0.0_f64;
        self.visibility
            .rows(self.doc)
            .enumerate()
            .filter_map(move |(i, row)| {
                let row_h = if cached.is_some() {
                    0.0
                } else {
                    row.height(&self.viewport.layout, self.visibility.raw.overrides)
                };
                let orig_start = extent;
                extent += row_h;
                let sticky_ref = borrowed_sticky.as_deref().or(owned_sticky.as_ref());
                if let Some(sticky) = sticky_ref
                    && !sticky.is_empty()
                {
                    let scroll_top = sticky.scrollable_pane_top_px();
                    if sticky.is_pinned_index(i) {
                        let slot = sticky.visible_pinned_slot_for_index(i)?;
                        let (top, bottom) = sticky.pinned_screen_bounds(slot);
                        return Some((
                            row.id,
                            row.entry,
                            SheetRowBounds {
                                top,
                                bottom,
                                clip_top: top.max(pane_top),
                                clip_bottom: bottom.min(scroll_top),
                                pinned: true,
                            },
                        ));
                    }
                    let (top, bottom) = if let Some(rows) = &cached {
                        sticky.scrollable_screen_bounds(rows.expanded.bind(axis), i)
                    } else {
                        let removed = sticky.removed_height_before(i);
                        let c_top = (orig_start - removed).max(0.0);
                        let c_bottom = (extent - removed).max(c_top);
                        let origin = scroll_top;
                        let scroll_y = axis.scroll_y_px();
                        (origin + c_top - scroll_y, origin + c_bottom - scroll_y)
                    };
                    return Some((
                        row.id,
                        row.entry,
                        SheetRowBounds {
                            top,
                            bottom,
                            clip_top: top.max(scroll_top),
                            clip_bottom: bottom.min(pane_bottom),
                            pinned: false,
                        },
                    ));
                }
                let (top, bottom) = if let Some(rows) = &cached {
                    rows.expanded.bind(axis).screen_bounds(i)
                } else {
                    axis.screen_interval((orig_start, extent))
                };
                Some((
                    row.id,
                    row.entry,
                    SheetRowBounds {
                        top,
                        bottom,
                        clip_top: top.max(pane_top),
                        clip_bottom: bottom.min(pane_bottom),
                        pinned: false,
                    },
                ))
            })
    }
    pub fn normalized(self) -> bool {
        if let Some(cached) = self.normalized {
            return cached;
        }
        let mode = match self.viewport.mode {
            ViewMode::DopeSheet => YAxisMode::Raw,
            ViewMode::GraphEditor { y_mode } | ViewMode::Split { y_mode, .. } => y_mode,
        };
        if mode != YAxisMode::GroupedByUnit {
            return mode == YAxisMode::Normalized;
        }
        let quat_unit = match self.viewport.quat_graph_mode {
            crate::view::QuatGraphMode::ComponentsXyzw => crate::model::UnitTag::Unitless,
            crate::view::QuatGraphMode::AngularVelocityDeg => crate::model::UnitTag::Degrees,
            crate::view::QuatGraphMode::AngularVelocityRad => crate::model::UnitTag::Radians,
        };
        let mut units = self.rows().filter_map(|(_, entry)| match entry.kind() {
            TrackKind::Curve(_) => Some(entry.properties().unit),
            TrackKind::Quat(_) => Some(quat_unit),
            _ => None,
        });
        units
            .next()
            .is_some_and(|first| units.any(|unit| unit != first))
    }

    pub fn display_bounds(self) -> (f64, f64) {
        if self.normalized() {
            (-1.0, 1.0)
        } else {
            (self.viewport.value_min, self.viewport.value_max)
        }
    }

    pub fn axis(self, id: TrackId, lock: Option<(f64, f64)>) -> ValueAxis {
        if !self.normalized() {
            return ValueAxis::Raw;
        }
        let bounds = lock.or_else(|| {
            let min = self.viewport.time_min;
            let max = self.viewport.time_max().ok()?;
            let authored = self
                .doc
                .query_curve_range_bounds_cached(id, self.view, min, max)
                .ok()?;
            let [lo, hi] =
                curve_normalization_bounds(self.doc, id, self.view, min, max, authored).ok()?;
            Some((lo, hi))
        });
        bounds.map_or(ValueAxis::Raw, |(min, max)| ValueAxis::Normalized {
            min,
            max,
        })
    }

    pub fn y(self, value: f64, axis: ValueAxis, pane: Pane) -> f64 {
        project_y(value, axis.bounds(self.viewport), pane)
    }

    pub fn y_offset(self, value: f64, delta: f64, axis: ValueAxis, pane: Pane) -> f64 {
        project_y_offset(value, delta, axis.bounds(self.viewport), pane)
    }
}

pub(super) fn project_y(value: f64, (min, max): (f64, f64), (top, bottom): Pane) -> f64 {
    project_y_offset(value, 0.0, (min, max), (top, bottom))
}
pub(super) fn project_y_offset(
    value: f64,
    delta: f64,
    (min, max): (f64, f64),
    (top, bottom): Pane,
) -> f64 {
    crate::view::ValueAxis::new(top, bottom, min, max).map_or_else(
        |_| f64::from(top).midpoint(f64::from(bottom)),
        |axis| axis.value_to_y_offset(value, delta),
    )
}

#[derive(Clone, Copy, Debug)]
pub(super) enum ValueAxis {
    Raw,
    Normalized { min: f64, max: f64 },
}

impl ValueAxis {
    pub fn bounds(self, viewport: &Viewport2D) -> (f64, f64) {
        match self {
            Self::Raw => (viewport.value_min, viewport.value_max),
            Self::Normalized { min, max } => (min, max),
        }
    }

    pub fn display(self, value: f64) -> f64 {
        match self {
            Self::Raw => value,
            Self::Normalized { min, max } if min >= max => 0.0,
            Self::Normalized { min, max } if (max - min).is_finite() => {
                ((value - min) / (max - min)) * 2.0 - 1.0
            }
            Self::Normalized { min, max } => {
                ((value * 0.5 - min * 0.5) / (max * 0.5 - min * 0.5)) * 2.0 - 1.0
            }
        }
    }

    pub fn raw(self, value: f64) -> f64 {
        match self {
            Self::Raw => value,
            Self::Normalized { min, max } => {
                let fraction = f64::midpoint(value, 1.0);
                (1.0 - fraction) * min + fraction * max
            }
        }
    }

    pub fn raw_delta(self, delta: f64) -> f64 {
        match self {
            Self::Raw => delta,
            Self::Normalized { min, max } if (max - min).is_finite() => delta * ((max - min) * 0.5),
            Self::Normalized { min, max } => delta * (max * 0.5 - min * 0.5),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum TrackKeys<'a> {
    Curve(&'a CurveTrack),
    Preview(&'a PreviewCurveTrack),
    Survivors(&'a crate::model::preview::ProjectedCurveTrack),
    Timed(&'a [Tick], &'a [KeyId]),
}

#[derive(Clone, Copy)]
pub(super) struct KeyPoint {
    pub id: KeyId,
    pub tick: Tick,
    pub value: Option<f64>,
}

impl TrackKeys<'_> {
    pub fn len(self) -> usize {
        match self {
            Self::Curve(curve) => curve.times().len(),
            Self::Preview(curve) => curve.gesture_keys().len(),
            Self::Survivors(curve) => curve.dense_to_key().len(),
            Self::Timed(times, _) => times.len(),
        }
    }

    pub fn iter(self) -> impl Iterator<Item = KeyPoint> {
        let len = self.len();
        self.points(0..len)
    }

    /// Search sorted projections without scanning every key on each transport step.
    pub fn adjacent(self, now: TickReal, forward: bool) -> Option<Tick> {
        let times = match self {
            Self::Curve(curve) => curve.times(),
            Self::Timed(times, _) => times,
            Self::Survivors(curve) => curve.samples().times(),
            Self::Preview(_) => {
                return self
                    .iter()
                    .map(|key| key.tick)
                    .filter(|&t| {
                        if forward {
                            TickReal::from_tick(t) > now
                        } else {
                            TickReal::from_tick(t) < now
                        }
                    })
                    .min_by_key(|&t| TickReal::from_tick(t).diff_signed_u128(now).1);
            }
        };
        let index = if forward {
            times.partition_point(|&t| TickReal::from_tick(t) <= now)
        } else {
            times
                .partition_point(|&t| TickReal::from_tick(t) < now)
                .checked_sub(1)?
        };
        times.get(index).copied()
    }

    /// Search sorted projections for the nearest key satisfying `predicate` without scanning
    /// from `Tick::MIN` on backward jumps.
    pub fn adjacent_matching(
        self,
        now: TickReal,
        forward: bool,
        mut predicate: impl FnMut(KeyId) -> bool,
    ) -> Option<Tick> {
        let (times, ids) = match self {
            Self::Curve(curve) => (curve.times(), curve.dense_to_key()),
            Self::Timed(times, ids) => (times, ids),
            Self::Survivors(curve) => (curve.samples().times(), curve.dense_to_key()),
            Self::Preview(_) => {
                return self
                    .iter()
                    .filter(|key| {
                        let ok_side = if forward {
                            TickReal::from_tick(key.tick) > now
                        } else {
                            TickReal::from_tick(key.tick) < now
                        };
                        ok_side && predicate(key.id)
                    })
                    .map(|key| key.tick)
                    .min_by_key(|&t| TickReal::from_tick(t).diff_signed_u128(now).1);
            }
        };
        if forward {
            let start = times.partition_point(|&t| TickReal::from_tick(t) <= now);
            for i in start..times.len() {
                if predicate(ids[i]) {
                    return Some(times[i]);
                }
            }
        } else {
            let end = times.partition_point(|&t| TickReal::from_tick(t) < now);
            for i in (0..end).rev() {
                if predicate(ids[i]) {
                    return Some(times[i]);
                }
            }
        }
        None
    }

    pub fn within(self, min: Tick, max: Tick) -> impl Iterator<Item = KeyPoint> {
        let times = match self {
            Self::Curve(curve) => curve.times(),
            Self::Timed(times, _) => times,
            Self::Preview(_) => &[],
            Self::Survivors(curve) => curve.samples().times(),
        };
        let indices = if matches!(self, Self::Preview(_)) {
            0..self.len()
        } else {
            times.partition_point(|&tick| tick < min)..times.partition_point(|&tick| tick <= max)
        };
        self.points(indices)
            .filter(move |key| (min..=max).contains(&key.tick))
    }

    fn points(self, indices: core::ops::Range<usize>) -> impl Iterator<Item = KeyPoint> {
        indices.map(move |index| match self {
            Self::Curve(curve) => KeyPoint {
                id: curve.dense_to_key()[index],
                tick: curve.times()[index],
                value: Some(curve.values()[index]),
            },
            Self::Survivors(curve) => KeyPoint {
                id: curve.dense_to_key()[index],
                tick: curve.samples().times()[index],
                value: Some(curve.samples().values()[index]),
            },
            Self::Preview(curve) => {
                let key = curve.gesture_keys()[index];
                KeyPoint {
                    id: key.id,
                    tick: key.current.tick,
                    value: Some(key.current.value),
                }
            }
            Self::Timed(times, ids) => KeyPoint {
                id: ids[index],
                tick: times[index],
                value: None,
            },
        })
    }
}

pub(super) fn editable(doc: &TimelineDoc, track: TrackId) -> bool {
    track_and_ancestors(doc, track).all(|id| {
        doc.track(id).is_some_and(|entry| {
            let flags = entry.properties().flags;
            !flags.contains(TrackFlags::LOCKED) && !flags.contains(TrackFlags::HIDDEN)
        })
    })
}

fn track_and_ancestors(doc: &TimelineDoc, track: TrackId) -> impl Iterator<Item = TrackId> + '_ {
    core::iter::once(track).chain(doc.ancestors_of(track))
}

pub(super) fn in_pane(y: f32, pane: Pane) -> bool {
    y >= pane.0 && y < pane.1
}

pub(super) fn selection_rect(a: Point, b: Point) -> SelectionRectPx {
    SelectionRectPx {
        min_x: a.0.min(b.0),
        min_y: a.1.min(b.1),
        max_x: a.0.max(b.0),
        max_y: a.1.max(b.1),
    }
}

pub(super) fn tick_bounds(viewport: &Viewport2D, lo: f64, hi: f64) -> (Tick, Tick) {
    let lower = viewport
        .x_to_tick_real(lo)
        .map_or(Tick::MIN, TickReal::floor_tick);
    let upper = viewport
        .x_to_tick_real(hi)
        .map_or(Tick::MAX, |time| time.ceil_tick().unwrap_or(Tick::MAX));
    (lower, upper)
}

pub(super) fn rounded_delta(to: TickReal, from: TickReal) -> i128 {
    let (negative, magnitude) = to.diff_signed_u128(from);
    let ticks = (magnitude >> 64) + u128::from(magnitude as u64 >= (1 << 63));
    if negative {
        -(ticks as i128)
    } else {
        ticks as i128
    }
}

pub(super) fn round_tick(position: TickReal) -> Tick {
    position.round_tick().unwrap_or(Tick::MAX)
}

/// Moves a fixed-point anchor by a tick delta (in `f64`), saturating cleanly at Q64.64 limits.
pub(super) fn shifted_time_ticks(anchor: TickReal, ticks: f64) -> TickReal {
    if !ticks.is_finite() || ticks == 0.0 {
        return anchor;
    }
    if let Ok(offset) = TickReal::try_from_f64(ticks) {
        TickReal(anchor.0.saturating_add(offset.0))
    } else if let Ok(half) = TickReal::try_from_f64(ticks * 0.5) {
        TickReal(anchor.0.saturating_add(half.0).saturating_add(half.0))
    } else if ticks.is_sign_negative() {
        TickReal(i128::MIN)
    } else {
        TickReal(i128::MAX)
    }
}

/// Wide-precision horizontal world drag displacement preserving exact `Q64.64` low bits
/// when unscaled (`scale == 1.0`) even across extreme multi-decade tick spans.
#[derive(Clone, Copy, Debug)]
pub(super) struct WorldDragX {
    exact_q64: Option<(bool, u128)>,
    pub approx_ticks: f64,
}

impl WorldDragX {
    pub const ZERO: Self = Self {
        exact_q64: Some((false, 0)),
        approx_ticks: 0.0,
    };

    #[inline]
    pub fn is_zero(self) -> bool {
        match self.exact_q64 {
            Some((_, 0)) => true,
            Some(_) => false,
            None => self.approx_ticks == 0.0,
        }
    }

    #[inline]
    pub fn shift(self, anchor: TickReal) -> TickReal {
        if let Some((neg, mag)) = self.exact_q64 {
            let max_i128 = i128::MAX as u128;
            if neg {
                let first = i128::try_from(mag.min(max_i128)).unwrap_or(i128::MAX);
                let step = anchor.0.saturating_sub(first);
                if mag > max_i128 {
                    let rem = i128::try_from(mag - max_i128).unwrap_or(i128::MAX);
                    TickReal(step.saturating_sub(rem))
                } else {
                    TickReal(step)
                }
            } else {
                let first = i128::try_from(mag.min(max_i128)).unwrap_or(i128::MAX);
                let step = anchor.0.saturating_add(first);
                if mag > max_i128 {
                    let rem = i128::try_from(mag - max_i128).unwrap_or(i128::MAX);
                    TickReal(step.saturating_add(rem))
                } else {
                    TickReal(step)
                }
            }
        } else {
            shifted_time_ticks(anchor, self.approx_ticks)
        }
    }
}

/// Computes world-anchored horizontal drag displacement.
/// Exact zero-drift when viewport has not panned; full `Q64.64` precision across wide spans.
pub(super) fn world_drag_x(
    begin_viewport: &Viewport2D,
    current_viewport: &Viewport2D,
    origin_x: f32,
    origin_tick: TickReal,
    pointer_x: f32,
    scale: f64,
) -> crate::error::Result<WorldDragX> {
    let axis = current_viewport.time_axis()?;
    if current_viewport.time_min == begin_viewport.time_min
        && current_viewport.time_spanned.to_bits() == begin_viewport.time_spanned.to_bits()
        && current_viewport.canvas_px.0.to_bits() == begin_viewport.canvas_px.0.to_bits()
    {
        let dx_px = (f64::from(pointer_x) - f64::from(origin_x)) * scale;
        if dx_px == 0.0 {
            return Ok(WorldDragX::ZERO);
        }
        return Ok(WorldDragX {
            exact_q64: None,
            approx_ticks: axis.delta_ticks_f64(dx_px),
        });
    }
    if scale.to_bits() == 1.0_f64.to_bits()
        && let Ok(current_tick) = axis.x_to_tick_real(f64::from(pointer_x))
    {
        let (neg, mag) = current_tick.diff_signed_u128(origin_tick);
        let approx = (mag as f64) / ((1u128 << TickReal::FRAC_BITS) as f64);
        return Ok(WorldDragX {
            exact_q64: Some((neg, mag)),
            approx_ticks: if neg { -approx } else { approx },
        });
    }
    let raw_ticks = axis.delta_ticks_f64(f64::from(pointer_x)) - origin_tick.diff_f64(axis.min);
    Ok(WorldDragX {
        exact_q64: None,
        approx_ticks: raw_ticks * scale,
    })
}

pub(super) fn key_tick(
    doc: &TimelineDoc,
    track: TrackId,
    id: KeyId,
    view: ReadView,
) -> Option<Tick> {
    match doc.track(track)?.kind() {
        TrackKind::Curve(c) => Some(c.times()[c.dense_index(id)?]),
        TrackKind::Quat(q) => {
            let i = q.dense_index(id)?;
            Some(
                if view != ReadView::Committed
                    && let Some(p) = doc.preview().quat(track)
                {
                    p.gesture_keys()[i].current.tick
                } else {
                    q.times()[i]
                },
            )
        }
        TrackKind::Discrete(d) => {
            let i = d.dense_index(id)?;
            Some(
                if view != ReadView::Committed
                    && let Some(p) = doc.preview().discrete(track)
                {
                    p.gesture_keys()[i].current.0
                } else {
                    d.times()[i]
                },
            )
        }
        _ => None,
    }
}

/// Shortest geodesic angle in radians between two unit quaternions (double-cover safe).
#[inline]
pub(crate) fn quat_angle_between(a: [f64; 4], b: [f64; 4]) -> f64 {
    let rel = crate::curve::quat_mul(crate::curve::quat_conj(a), b);
    let v_norm = libm::hypot(libm::hypot(rel[0], rel[1]), rel[2]);
    2.0 * libm::atan2(v_norm, rel[3].abs())
}

fn quat_hermite_angular_speed_rad_s(
    track: &crate::model::QuatTrack,
    index: usize,
    u: f64,
    dt_ticks: f64,
    ticks_per_sec: f64,
) -> f64 {
    if dt_ticks <= 0.0 || ticks_per_sec <= 0.0 {
        return 0.0;
    }
    let u = u.clamp(0.0, 1.0);
    let v = 1.0 - u;
    let q0 = track.quats()[index];
    let q1 = track.quats()[index + 1];
    let out_t0 = track.out_tangents()[index];
    let in_t1 = track.in_tangents()[index + 1];
    let h00 = (1.0 + 2.0 * u) * v * v;
    let h01 = (1.0 + 2.0 * v) * u * u;
    let h10 = u * v * v;
    let h11 = -u * u * v;
    let dh00 = -6.0 * u * v;
    let dh01 = 6.0 * u * v;
    let dh10 = v * (1.0 - 3.0 * u);
    let dh11 = u * (3.0 * u - 2.0);
    let p: [f64; 4] = core::array::from_fn(|i| {
        h00 * q0[i] + h01 * q1[i] + dt_ticks * (h10 * out_t0[i] + h11 * in_t1[i])
    });
    let dp: [f64; 4] = core::array::from_fn(|i| {
        dh00 * q0[i] + dh01 * q1[i] + dt_ticks * (dh10 * out_t0[i] + dh11 * in_t1[i])
    });
    let norm_sq = crate::curve::quat_dot(p, p);
    let dt_sec = dt_ticks / ticks_per_sec;
    if norm_sq >= 1e-24 && norm_sq.is_finite() {
        let dot_p_dp = crate::curve::quat_dot(p, dp);
        let proj = dot_p_dp / norm_sq;
        let inv_norm = 1.0 / libm::sqrt(norm_sq);
        let dq: [f64; 4] = core::array::from_fn(|i| (dp[i] - proj * p[i]) * inv_norm);
        let dq_norm = libm::sqrt(crate::curve::quat_dot(dq, dq).max(0.0));
        let speed = 2.0 * dq_norm / dt_sec;
        if speed.is_finite() {
            return speed;
        }
    }
    quat_angle_between(q0, q1) / dt_sec
}

/// Shared pure angular speed evaluation for `QuatTrack` in deg/s or rad/s, used identically by
/// `view::graph`, `interaction::hit`, `interaction::selection`, and `FrameSelection`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn quat_angular_speed_at(
    doc: &TimelineDoc,
    track: &crate::model::QuatTrack,
    track_id: TrackId,
    read_view: ReadView,
    time: TickReal,
    ticks_per_sec: f64,
    degrees: bool,
    segment_idx: Option<usize>,
    cursor: &mut crate::eval::EvalCursor,
) -> crate::error::Result<f64> {
    let times = track.times();
    if times.len() < 2 || ticks_per_sec <= 0.0 {
        return Ok(0.0);
    }
    let first = TickReal::from_tick(times[0]);
    let last = TickReal::from_tick(times[times.len() - 1]);
    if time < first || time > last {
        return Ok(0.0);
    }
    let idx = if let Some(explicit) = segment_idx {
        explicit.min(times.len() - 2)
    } else if time == last {
        times.len() - 2
    } else {
        times
            .partition_point(|&t| TickReal::from_tick(t) <= time)
            .saturating_sub(1)
            .min(times.len() - 2)
    };
    let t0 = times[idx];
    let t1 = times[idx + 1];
    let dt_ticks = t1.diff_i128(t0) as f64;
    if dt_ticks <= 0.0 {
        return Ok(0.0);
    }
    let rad_s = match track.interps()[idx] {
        crate::curve::QuatInterp::Constant => 0.0,
        crate::curve::QuatInterp::Slerp => {
            let dt_sec = dt_ticks / ticks_per_sec;
            quat_angle_between(track.quats()[idx], track.quats()[idx + 1]) / dt_sec
        }
        crate::curve::QuatInterp::CubicHermite => {
            let u = time.ratio_in_span(t0, t1);
            quat_hermite_angular_speed_rad_s(track, idx, u, dt_ticks, ticks_per_sec)
        }
        crate::curve::QuatInterp::Squad => {
            let hi = (dt_ticks * 0.25).max(1e-6);
            let lo = 1.0_f64.min(hi);
            let eps_ticks = (dt_ticks * 1e-4).clamp(lo, hi);
            let eps = TickReal::try_from_f64(eps_ticks).unwrap_or(TickReal::from_tick(Tick(1)));
            let r0 = TickReal::from_tick(t0);
            let r1 = TickReal::from_tick(t1);
            let (ta, tb) = if let Some(next) = time.checked_add(eps)
                && next <= r1
            {
                (time, next)
            } else if let Some(prev) = time.checked_sub(eps)
                && prev >= r0
            {
                (prev, time)
            } else {
                (r0, r1)
            };
            let actual_dt = tb.diff_f64(ta);
            if actual_dt <= 0.0 {
                0.0
            } else {
                let qa =
                    crate::eval::evaluate_quat_at_view(doc, track_id, ta, read_view, Some(cursor))?;
                let qb =
                    crate::eval::evaluate_quat_at_view(doc, track_id, tb, read_view, Some(cursor))?;
                quat_angle_between(qa, qb) / (actual_dt / ticks_per_sec)
            }
        }
    };
    let value = if degrees {
        rad_s * (180.0 / core::f64::consts::PI)
    } else {
        rad_s
    };
    Ok(if value.is_finite() { value } else { 0.0 })
}

/// Shared pure Graph Editor Y-value evaluation for a `QuatTrack` key at `dense_idx`.
/// Returns `(values, series_count)` matching `project_quat_component` (4 series: X/Y/Z/W)
/// and `project_quat_angular_velocity` (1 series: deg/s or rad/s) bit-for-bit.
pub(crate) fn quat_graph_key_values(
    doc: &TimelineDoc,
    track: &crate::model::QuatTrack,
    track_id: TrackId,
    read_view: ReadView,
    mode: crate::view::QuatGraphMode,
    dense_idx: usize,
    cursor: &mut crate::eval::EvalCursor,
) -> crate::error::Result<([f64; 4], usize)> {
    match mode {
        crate::view::QuatGraphMode::ComponentsXyzw => Ok((track.quats()[dense_idx], 4)),
        crate::view::QuatGraphMode::AngularVelocityDeg
        | crate::view::QuatGraphMode::AngularVelocityRad => {
            let tick = track.times()[dense_idx];
            let ticks_per_sec = doc.timebase().ticks_per_second as f64;
            let degrees = mode == crate::view::QuatGraphMode::AngularVelocityDeg;
            let value = quat_angular_speed_at(
                doc,
                track,
                track_id,
                read_view,
                tick.into(),
                ticks_per_sec,
                degrees,
                None,
                cursor,
            )?;
            Ok(([value, 0.0, 0.0, 0.0], 1))
        }
    }
}

pub(crate) fn quat_component_normalization_bounds(
    doc: &TimelineDoc,
    track_id: TrackId,
    read_view: ReadView,
    min: TickReal,
    max: TickReal,
    comp: u8,
) -> crate::error::Result<[f64; 2]> {
    let c = usize::from(comp.min(3));
    let mut cursor = crate::eval::EvalCursor::new();
    let first =
        crate::eval::evaluate_quat_at_view(doc, track_id, min, read_view, Some(&mut cursor))?[c];
    let last =
        crate::eval::evaluate_quat_at_view(doc, track_id, max, read_view, Some(&mut cursor))?[c];
    let mut lo = first.min(last);
    let mut hi = first.max(last);
    let track = doc.resolve_quat_track(track_id, read_view)?;
    let times = track.times();
    let start = times.partition_point(|&t| TickReal::from_tick(t) < min);
    let end = times.partition_point(|&t| TickReal::from_tick(t) <= max);
    for i in start..end {
        let v = track.quats()[i][c];
        lo = lo.min(v);
        hi = hi.max(v);
    }
    if times.len() >= 2 && min < max {
        let span_start = start.saturating_sub(1);
        let span_end = end.min(times.len() - 1);
        let span_count = span_end.saturating_sub(span_start);
        let stride = span_count.div_ceil(256).max(1);
        let mut i = span_start;
        while i < span_end {
            if track.interps()[i] != crate::curve::QuatInterp::Constant {
                let t_a = TickReal::from_tick(times[i]).max(min);
                let t_b = TickReal::from_tick(times[i + 1]).min(max);
                if t_a < t_b {
                    let mid = TickReal(t_a.0.midpoint(t_b.0));
                    let q1 = TickReal(t_a.0.midpoint(mid.0));
                    let q3 = TickReal(mid.0.midpoint(t_b.0));
                    for sample_t in [q1, mid, q3] {
                        let v = crate::eval::evaluate_quat_at_view(
                            doc,
                            track_id,
                            sample_t,
                            read_view,
                            Some(&mut cursor),
                        )?[c];
                        lo = lo.min(v);
                        hi = hi.max(v);
                    }
                }
            }
            i += stride;
        }
    }
    Ok([lo, hi])
}

pub(crate) fn quat_velocity_normalization_bounds(
    doc: &TimelineDoc,
    track_id: TrackId,
    read_view: ReadView,
    min: TickReal,
    max: TickReal,
    degrees: bool,
) -> crate::error::Result<[f64; 2]> {
    let track = doc.resolve_quat_track(track_id, read_view)?;
    let times = track.times();
    if times.len() < 2 {
        return Ok([0.0, 0.0]);
    }
    let ticks_per_sec = doc.timebase().ticks_per_second as f64;
    let mut cursor = crate::eval::EvalCursor::new();
    let mut lo = 0.0_f64;
    let mut hi = 0.0_f64;
    for t in [min, max] {
        let v = quat_angular_speed_at(
            doc,
            track,
            track_id,
            read_view,
            t,
            ticks_per_sec,
            degrees,
            None,
            &mut cursor,
        )?;
        lo = lo.min(v);
        hi = hi.max(v);
    }
    let start = times.partition_point(|&t| TickReal::from_tick(t) < min);
    let end = times.partition_point(|&t| TickReal::from_tick(t) <= max);
    let span_start = start.saturating_sub(1);
    let span_end = end.min(times.len() - 1);
    let span_count = span_end.saturating_sub(span_start);
    let smooth_stride = span_count.div_ceil(256).max(1);
    for i in span_start..span_end {
        let t_a = TickReal::from_tick(times[i]).max(min);
        let t_b = TickReal::from_tick(times[i + 1]).min(max);
        if t_a > t_b {
            continue;
        }
        match track.interps()[i] {
            crate::curve::QuatInterp::Constant => {}
            crate::curve::QuatInterp::Slerp => {
                // Slerp angular velocity is constant over the span; O(1) per span catches even
                // ultra-short high-speed bursts inside long viewports.
                let mid = TickReal(t_a.0.midpoint(t_b.0));
                let v = quat_angular_speed_at(
                    doc,
                    track,
                    track_id,
                    read_view,
                    mid,
                    ticks_per_sec,
                    degrees,
                    Some(i),
                    &mut cursor,
                )?;
                lo = lo.min(v);
                hi = hi.max(v);
            }
            crate::curve::QuatInterp::CubicHermite | crate::curve::QuatInterp::Squad => {
                let mid = TickReal(t_a.0.midpoint(t_b.0));
                let sample_all = (i - span_start).is_multiple_of(smooth_stride);
                if sample_all && t_a < t_b {
                    let q1 = TickReal(t_a.0.midpoint(mid.0));
                    let q3 = TickReal(mid.0.midpoint(t_b.0));
                    for sample_t in [t_a, q1, mid, q3, t_b] {
                        let v = quat_angular_speed_at(
                            doc,
                            track,
                            track_id,
                            read_view,
                            sample_t,
                            ticks_per_sec,
                            degrees,
                            Some(i),
                            &mut cursor,
                        )?;
                        lo = lo.min(v);
                        hi = hi.max(v);
                    }
                } else {
                    let v = quat_angular_speed_at(
                        doc,
                        track,
                        track_id,
                        read_view,
                        mid,
                        ticks_per_sec,
                        degrees,
                        Some(i),
                        &mut cursor,
                    )?;
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
            }
        }
    }
    Ok([lo, hi])
}

/// Shared per-series normalization bounds for a `QuatTrack` in Graph Editor modes,
/// matching `view::graph::project` bit-for-bit.
pub(crate) fn quat_graph_normalization_bounds(
    doc: &TimelineDoc,
    track_id: TrackId,
    read_view: ReadView,
    mode: crate::view::QuatGraphMode,
    min: TickReal,
    max: TickReal,
    series_idx: usize,
) -> crate::error::Result<[f64; 2]> {
    match mode {
        crate::view::QuatGraphMode::ComponentsXyzw => quat_component_normalization_bounds(
            doc,
            track_id,
            read_view,
            min,
            max,
            series_idx.min(3) as u8,
        ),
        crate::view::QuatGraphMode::AngularVelocityDeg => {
            quat_velocity_normalization_bounds(doc, track_id, read_view, min, max, true)
        }
        crate::view::QuatGraphMode::AngularVelocityRad => {
            quat_velocity_normalization_bounds(doc, track_id, read_view, min, max, false)
        }
    }
}

/// Shared aggregate Graph Editor Y-value bounds for framing a `QuatTrack` over `[min, max]`.
pub(crate) fn quat_graph_range_bounds(
    doc: &TimelineDoc,
    track_id: TrackId,
    read_view: ReadView,
    mode: crate::view::QuatGraphMode,
    min: TickReal,
    max: TickReal,
) -> crate::error::Result<[f64; 2]> {
    let track = doc.resolve_quat_track(track_id, read_view)?;
    match mode {
        crate::view::QuatGraphMode::ComponentsXyzw => {
            let mut lo = f64::INFINITY;
            let mut hi = f64::NEG_INFINITY;
            for comp in 0..4u8 {
                let [c_lo, c_hi] =
                    quat_component_normalization_bounds(doc, track_id, read_view, min, max, comp)?;
                lo = lo.min(c_lo);
                hi = hi.max(c_hi);
            }
            Ok([lo, hi])
        }
        crate::view::QuatGraphMode::AngularVelocityDeg
        | crate::view::QuatGraphMode::AngularVelocityRad => {
            let degrees = mode == crate::view::QuatGraphMode::AngularVelocityDeg;
            let [mut lo, mut hi] =
                quat_velocity_normalization_bounds(doc, track_id, read_view, min, max, degrees)?;
            let mut cursor = crate::eval::EvalCursor::new();
            let times = track.times();
            let start = times.partition_point(|&t| TickReal::from_tick(t) < min);
            let end = times.partition_point(|&t| TickReal::from_tick(t) <= max);
            for i in start..end {
                let ([v, ..], _) =
                    quat_graph_key_values(doc, track, track_id, read_view, mode, i, &mut cursor)?;
                lo = lo.min(v);
                hi = hi.max(v);
            }
            Ok([lo, hi])
        }
    }
}
