//! Affine placement bounds and connected drag feasibility.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};

use crate::error::CoreError;
use crate::id::{ClipId, TrackId};
use crate::model::doc::edit::clip_overlaps;
use crate::model::{Clip, ClipPlacementPolicy, ClipTimeWarp, TimelineDoc};
use crate::time::{Tick, TickRange};

use super::ConstraintBlocker;

pub(super) type GeometryResult<T> = core::result::Result<T, ConstraintBlocker>;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum MotionKind {
    #[default]
    Fixed,
    Shift,
    Head,
    Tail,
    Slip,
}

#[derive(Debug)]
pub(super) struct Motion {
    pub clip: Clip,
    pub kind: MotionKind,
}

impl Motion {
    fn moves_start(&self) -> bool {
        matches!(self.kind, MotionKind::Head | MotionKind::Shift)
    }

    fn moves_end(&self) -> bool {
        matches!(self.kind, MotionKind::Tail | MotionKind::Shift)
    }

    fn end_at_zero(&self) -> i128 {
        i128::from(self.clip.start.0) + i128::from(self.clip.duration.0)
    }

    pub(super) fn range_at(&self, delta: i64) -> GeometryResult<TickRange> {
        let floor = self.clip.start.0.min(0);
        let start =
            i128::from(self.clip.start.0) + i128::from(delta) * i128::from(self.moves_start());
        let end = self.end_at_zero() + i128::from(delta) * i128::from(self.moves_end());
        if start < i128::from(floor) || end > i128::from(i64::MAX) {
            return Err(ConstraintBlocker::TimelineFloor);
        }
        let duration = end - start;
        if !(1..=i128::from(i64::MAX)).contains(&duration) {
            return Err(ConstraintBlocker::MinClipDuration);
        }
        TickRange::try_new(Tick(start as i64), Tick(duration as i64))
            .map_err(|_| ConstraintBlocker::TimelineFloor)
    }

    pub fn clip_at(&self, delta: i64) -> GeometryResult<Clip> {
        let range = self.range_at(delta)?;
        let mut clip = self.clip.clone();
        clip.start = range.start();
        clip.duration = range.duration();
        if self.kind == MotionKind::Head {
            clip.warp_phase_offset = clip
                .warp_phase_offset
                .checked_add(Tick(delta))
                .ok_or(ConstraintBlocker::WarpBoundsExceeded(clip.id))?;
        }
        if self.kind == MotionKind::Slip {
            clip.source_in = clip
                .source_in
                .checked_add(Tick(delta))
                .ok_or(ConstraintBlocker::WarpBoundsExceeded(clip.id))?;
        }
        if matches!(self.kind, MotionKind::Head | MotionKind::Tail) {
            clip.fade_in = clip.fade_in.min(clip.duration);
            clip.fade_out = clip.fade_out.min(clip.duration);
        }
        if clip.fade_in < Tick::ZERO
            || clip.fade_in > clip.duration
            || clip.fade_out < Tick::ZERO
            || clip.fade_out > clip.duration
        {
            return Err(ConstraintBlocker::MinClipDuration);
        }
        Ok(clip)
    }
}

#[derive(Debug)]
pub(super) struct TrackMotion {
    pub policy: ClipPlacementPolicy,
    pub clips: BTreeMap<ClipId, Motion>,
    pub changed: BTreeSet<ClipId>,
}

impl TrackMotion {
    pub fn validate_span(
        &self,
        doc: &TimelineDoc,
        track: TrackId,
        first: i64,
        last: i64,
    ) -> GeometryResult<()> {
        let mut intervals = Vec::with_capacity(self.clips.len());
        for (&id, clip) in &self.clips {
            intervals.push((id, clip.range_at(first)?));
            clip.range_at(last)?;
        }
        let overlaps = clip_overlaps(self.policy, intervals)
            .map_err(|_| ConstraintBlocker::OverlapExceeded(track))?;
        for clip in self.clips.values() {
            validate_source_span(doc, clip, (first, last), (0, 0), (0, 0))?;
        }
        for (left, right) in overlaps {
            let a = &self.clips[&left];
            let b = &self.clips[&right];
            let margin = |delta| -> GeometryResult<i64> {
                let a = a.range_at(delta)?;
                let b = b.range_at(delta)?;
                Ok(a.end().min(b.end()).diff_i128(a.start().max(b.start())) as i64)
            };
            let (m0, m1) = (margin(first)?, margin(last)?);
            validate_source_span(doc, a, (first, last), (0, 0), (m0, m1))?;
            validate_source_span(doc, b, (first, last), (m0, m1), (0, 0))?;
        }
        Ok(())
    }

    pub fn events(&self) -> BoundaryEvents {
        let mut fixed = Vec::new();
        let mut moving = Vec::new();
        for motion in self.clips.values() {
            for (value, moves) in [
                (i128::from(motion.clip.start.0), motion.moves_start()),
                (motion.end_at_zero(), motion.moves_end()),
            ] {
                if moves {
                    moving.push(value);
                } else {
                    fixed.push(value);
                }
            }
        }
        fixed.sort_unstable();
        fixed.dedup();
        moving.sort_unstable();
        moving.dedup();
        BoundaryEvents { fixed, moving }
    }
}

/// Extending the outgoing tail and incoming head by the overlap reserves the transition handles.
fn validate_source_span(
    doc: &TimelineDoc,
    motion: &Motion,
    (first, last): (i64, i64),
    (head0, head1): (i64, i64),
    (tail0, tail1): (i64, i64),
) -> GeometryResult<()> {
    let a = motion.clip_at(first)?;
    let b = motion.clip_at(last)?;
    let id = a.id;
    let outside_warp = ConstraintBlocker::WarpBoundsExceeded(id);
    let ae = a.duration.checked_add(Tick(tail0)).ok_or(outside_warp)?;
    let be = b.duration.checked_add(Tick(tail1)).ok_or(outside_warp)?;
    let (al, bl) = (Tick(-head0), Tick(-head1));
    let warp = match a.time_warp {
        ClipTimeWarp::Linear(_) => None,
        ClipTimeWarp::Curve(reference) => Some(
            doc.curve_track(reference.track_id())
                .map_err(|_| outside_warp)?,
        ),
    };
    let classify = |error| match error {
        CoreError::EditRejected(_) => ConstraintBlocker::MediaHandleExhausted(id),
        _ => outside_warp,
    };
    if warp.is_some() && motion.kind != MotionKind::Slip && first != last {
        // Body windows at consecutive integer deltas share at least an endpoint. Adding
        // transition handles keeps their union continuous. Within a boundary cell each
        // endpoint is affine, so its extreme occurs at the first or last delta.
        let phase =
            |clip: &Clip, tick| clip.warp_phase_offset.checked_add(tick).ok_or(outside_warp);
        let lo = phase(&a, al)?.min(phase(&b, bl)?);
        let hi = phase(&a, ae)?.max(phase(&b, be)?);
        let mut swept = a;
        swept.warp_phase_offset = Tick::ZERO;
        swept.validate_source_window(lo, hi, warp).map_err(classify)
    } else {
        a.validate_source_window(al, ae, warp).map_err(classify)?;
        if first != last {
            b.validate_source_window(bl, be, warp).map_err(classify)?;
        }
        Ok(())
    }
}

/// Boundary order is constant between crossings. Isolate equality so End precedes Start
/// and coincident starts retain the model's handle tie break.
#[derive(Debug)]
pub(super) struct BoundaryEvents {
    fixed: Vec<i128>,
    moving: Vec<i128>,
}

impl BoundaryEvents {
    pub fn cell_end(&self, delta: i64, direction: i64, limit: i64) -> i64 {
        let mut end = i128::from(limit);
        for &moving in &self.moving {
            match self.fixed.binary_search(&(moving + i128::from(delta))) {
                Ok(_) => return delta,
                Err(index) if direction > 0 => {
                    if let Some(&fixed) = self.fixed.get(index) {
                        end = end.min(fixed - moving - 1);
                    }
                }
                Err(index) => {
                    if let Some(&fixed) = index.checked_sub(1).and_then(|i| self.fixed.get(i)) {
                        end = end.max(fixed - moving + 1);
                    }
                }
            }
        }
        end as i64
    }
}

pub(super) fn connected_side(
    events: &[BoundaryEvents],
    direction: i64,
    validate: impl Fn(i64, i64) -> GeometryResult<()>,
) -> (i64, Option<ConstraintBlocker>) {
    let limit = if direction > 0 { i64::MAX } else { i64::MIN };
    let mut legal = 0;
    while legal != limit {
        let first = legal + direction;
        let end = events
            .iter()
            .fold(limit, |end, events| events.cell_end(first, direction, end));
        if let Err(mut blocker) = validate(first, end) {
            let mut illegal = end;
            // The swept source windows test every integer delta from `first` to `mid`.
            // Once a prefix is invalid, extending it cannot make it legal again.
            while legal.abs_diff(illegal) > 1 {
                let mid = i64::midpoint(legal, illegal);
                match validate(first, mid) {
                    Ok(()) => legal = mid,
                    Err(reason) => {
                        illegal = mid;
                        blocker = reason;
                    }
                }
            }
            return (legal, Some(blocker));
        }
        legal = end;
    }
    (legal, None)
}
