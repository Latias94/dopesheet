//! Geometry shared by hit-testing, snapping, and session gestures.

use crate::id::{KeyId, TrackId};
use crate::model::preview::{PreviewCurveTrack, ReadView, ResolvedCurveTrack};
use crate::model::{CurveTrack, TimelineDoc, TrackEntry, TrackFlags, TrackKind};
use crate::time::{Tick, TickReal};
use crate::view::curve_normalization_bounds;
use crate::view::{RowAxis, SelectionRectPx, TrackVisibility, ViewMode, Viewport2D, YAxisMode};

pub(super) type Point = (f32, f32);
pub(super) type Pane = (f32, f32);

#[derive(Clone, Copy)]
pub(super) struct Geometry<'a> {
    pub doc: &'a TimelineDoc,
    pub viewport: &'a Viewport2D,
    pub view: ReadView,
    pub visibility: TrackVisibility<'a>,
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
            normalized: None,
        }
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

    pub fn sheet_rows(
        self,
        pane: Pane,
    ) -> impl Iterator<Item = (TrackId, &'a TrackEntry, (f64, f64))> + 'a {
        let cached = self.visibility.cache.map(core::cell::RefCell::borrow);
        let axis = RowAxis::for_pane(self.viewport, pane);
        let mut extent = 0.0;
        self.visibility
            .rows(self.doc)
            .enumerate()
            .map(move |(i, row)| {
                let bounds = if let Some(rows) = &cached {
                    rows.expanded.bind(axis).screen_bounds(i)
                } else {
                    let start = extent;
                    extent += row.height(&self.viewport.layout, self.visibility.raw.overrides);
                    axis.screen_interval((start, extent))
                };
                (row.id, row.entry, bounds)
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
