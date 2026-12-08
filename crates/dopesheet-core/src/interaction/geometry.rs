//! Geometry shared by hit-testing, snapping, and session gestures.

use crate::eval::evaluate_curve_at_view;
use crate::id::{KeyId, TrackId};
use crate::model::preview::{PreviewCurveTrack, ReadView, ResolvedCurveTrack};
use crate::model::{CurveTrack, TimelineDoc, TrackEntry, TrackFlags, TrackKind};
use crate::time::{Tick, TickReal};
use crate::view::{SelectionRectPx, ViewMode, Viewport2D, YAxisMode};

pub(super) type Point = (f32, f32);
pub(super) type Pane = (f32, f32);

#[derive(Clone, Copy)]
pub(super) struct Geometry<'a> {
    pub doc: &'a TimelineDoc,
    pub viewport: &'a Viewport2D,
    pub view: ReadView,
    pub collapsed: &'a [TrackId],
}

impl<'a> Geometry<'a> {
    pub fn rows(self) -> impl Iterator<Item = (TrackId, &'a TrackEntry)> + 'a {
        core::iter::successors(self.doc.root_tracks().first().copied(), move |&id| {
            let entry = self.doc.track(id)?;
            if !self.collapsed.contains(&id)
                && !entry.properties().flags.contains(TrackFlags::HIDDEN)
                && let Some(&child) = entry.children().first()
            {
                return Some(child);
            }
            let mut sibling = id;
            loop {
                let parent = self.doc.track(sibling)?.parent();
                let siblings = parent.map_or_else(
                    || self.doc.root_tracks(),
                    |parent| self.doc.children_of(parent).unwrap_or_default(),
                );
                let index = siblings.iter().position(|&item| item == sibling)?;
                if let Some(&next) = siblings.get(index + 1) {
                    return Some(next);
                }
                sibling = parent?;
            }
        })
        .filter_map(move |id| {
            let entry = self.doc.track(id)?;
            (!entry.properties().flags.contains(TrackFlags::HIDDEN)).then_some((id, entry))
        })
    }

    pub fn keys(self, id: TrackId, entry: &'a TrackEntry) -> TrackKeys<'a> {
        match entry.kind() {
            TrackKind::Curve(_) => match self.doc.resolve_curve_track(id, self.view) {
                Ok(ResolvedCurveTrack::Committed(curve)) => TrackKeys::Curve(curve),
                Ok(ResolvedCurveTrack::Preview(curve)) => TrackKeys::Preview(curve),
                Err(_) => TrackKeys::Timed(&[], &[]),
            },
            TrackKind::Quat(track) => TrackKeys::Timed(track.times(), track.dense_to_key()),
            TrackKind::Discrete(track) => TrackKeys::Timed(track.times(), track.dense_to_key()),
            _ => TrackKeys::Timed(&[], &[]),
        }
    }

    pub fn x(self, tick: Tick) -> f64 {
        self.viewport.tick_to_x_f64(tick.into())
    }

    pub fn row(self, pane: Pane, index: usize) -> (f64, f64) {
        let height = f64::from(self.viewport.layout.row_height_px);
        let top = f64::from(pane.0) + index as f64 * height - f64::from(self.viewport.scroll_y_px);
        (top, top + height)
    }

    pub fn normalized(self) -> bool {
        let mode = match self.viewport.mode {
            ViewMode::DopeSheet => YAxisMode::Raw,
            ViewMode::GraphEditor { y_mode } | ViewMode::Split { y_mode, .. } => y_mode,
        };
        if mode != YAxisMode::GroupedByUnit {
            return mode == YAxisMode::Normalized;
        }
        let mut units = self.rows().filter_map(|(_, entry)| {
            matches!(entry.kind(), TrackKind::Curve(_)).then_some(entry.properties().unit)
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
            let curve = self.doc.resolve_curve_track(id, self.view).ok()?;
            let first = evaluate_curve_at_view(self.doc, id, self.view, min, None).ok()?;
            let last = evaluate_curve_at_view(self.doc, id, self.view, max, None).ok()?;
            let lo = first.min(last);
            let hi = first.max(last);
            let bounds = curve
                .samples()
                .held_range_bounds(min, max, curve.default_value());
            Some(bounds.map_or((lo, hi), |bounds| {
                (bounds.min_v.min(lo), bounds.max_v.max(hi))
            }))
        });
        bounds.map_or(ValueAxis::Raw, |(min, max)| ValueAxis::Normalized {
            min,
            max,
        })
    }

    pub fn y(self, value: f64, axis: ValueAxis, pane: Pane) -> f64 {
        project_y(value, axis.bounds(self.viewport), pane)
    }
}

pub(super) fn project_y(value: f64, (min, max): (f64, f64), (top, bottom): Pane) -> f64 {
    let (top, bottom) = (f64::from(top), f64::from(bottom));
    if min >= max {
        return f64::midpoint(top, bottom);
    }
    let difference = max - value;
    let span = max - min;
    let fraction = if difference.is_finite() && span.is_finite() {
        difference / span
    } else {
        (max * 0.5 - value * 0.5) / (max * 0.5 - min * 0.5)
    };
    top + fraction * (bottom - top)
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
            Self::Timed(times, _) => times.len(),
        }
    }

    pub fn iter(self) -> impl Iterator<Item = KeyPoint> {
        let len = self.len();
        self.points(0..len)
    }

    pub fn within(self, min: Tick, max: Tick) -> impl Iterator<Item = KeyPoint> {
        let times = match self {
            Self::Curve(curve) => curve.times(),
            Self::Timed(times, _) => times,
            Self::Preview(_) => &[],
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

pub(super) fn hidden(doc: &TimelineDoc, track: TrackId) -> bool {
    track_and_ancestors(doc, track).any(|id| {
        doc.track(id)
            .is_none_or(|entry| entry.properties().flags.contains(TrackFlags::HIDDEN))
    })
}

pub(super) fn locked(doc: &TimelineDoc, track: TrackId) -> Option<TrackId> {
    track_and_ancestors(doc, track).find(|&id| {
        doc.track(id)
            .is_some_and(|entry| entry.properties().flags.contains(TrackFlags::LOCKED))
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

/// Moves a fixed-point anchor by a pixel delta. An offset wider than Q64.64 can
/// still reach a representable timestamp when the starting point is on the other side of zero.
pub(super) fn shifted_time(viewport: &Viewport2D, anchor: TickReal, dx: f64) -> TickReal {
    let ticks = dx / viewport.px_per_tick();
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
