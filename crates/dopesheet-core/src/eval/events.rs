use alloc::vec::Vec;
use core::{ops::ControlFlow, ops::Range};

use crate::error::{CoreError, Result};
use crate::id::{KeyId, MarkerId, PayloadId, TrackId};
use crate::model::{DiscreteTrack, MarkerTrack, ReadView, TimelineDoc, TrackKind};
use crate::time::{Tick, TickRange, TickReal};

mod warp;
#[cfg(feature = "edit")]
pub(crate) use warp::visit_clip_media_spans;
pub(super) use warp::{ClipSourceMap, SourceTime, span_turning_times};
pub use warp::{sample_warped_clip_events, visit_warped_clip_events};

/// An advance traverses edges. A seek samples the discrete state at the destination.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TraversalMode {
    #[default]
    Advance,
    Seek,
}

/// How an advance handles a source-time discontinuity in a clip warp.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum JumpEventPolicy {
    /// Sample the latched discrete state at the landing time.
    #[default]
    Seek,
    /// Traverse the skipped source edges in the direction of the jump.
    Cross,
}

/// An unfolded playback step. Loop positions are measured relative to the loop start.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EvalInterval {
    pub start: TickReal,
    pub delta: TickReal,
    pub loop_window: Option<TickRange>,
    pub mode: TraversalMode,
    pub jump_policy: JumpEventPolicy,
    /// Include the starting edge on a cold advance, even for a zero-length step.
    pub include_start_closed: bool,
}

impl EvalInterval {
    pub const fn is_seek(&self) -> bool {
        matches!(self.mode, TraversalMode::Seek)
    }
    pub fn direction(&self) -> core::cmp::Ordering {
        self.delta.cmp(&TickReal::ZERO)
    }

    /// Signed crossings of the half-open loop boundary, including complete laps.
    pub fn wrap_count(&self) -> i64 {
        self.folded().0
    }

    pub fn normalized_destination(&self) -> TickReal {
        self.folded().1
    }

    fn folded(&self) -> (i64, TickReal) {
        let Some(window) = self.loop_window.filter(|w| !w.is_empty()) else {
            return (0, TickReal(self.start.0.saturating_add(self.delta.0)));
        };
        // Keep the fractional carry separate so even an unfolded end beyond Q64.64 fits.
        let period = i128::from(window.duration().0);
        let offset = self
            .start
            .floor_tick()
            .diff_i128(window.start())
            .rem_euclid(period);
        let (fraction, carry) = (self.start.0 as u64).overflowing_add(self.delta.0 as u64);
        let end = offset + i128::from(self.delta.floor_tick().0) + i128::from(carry);
        let laps = end.div_euclid(period);
        let tick = i128::from(window.start().0) + end.rem_euclid(period);
        (
            laps.min(i128::from(i64::MAX)) as i64,
            TickReal((tick << TickReal::FRAC_BITS) | i128::from(fraction)),
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventHitKind {
    Discrete {
        key_id: KeyId,
        payload: PayloadId,
        tick: Tick,
    },
    MarkerStart {
        marker_id: MarkerId,
        payload: PayloadId,
        tick: Tick,
    },
    MarkerEnd {
        marker_id: MarkerId,
        payload: PayloadId,
        tick: Tick,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EventHit {
    pub track_id: TrackId,
    pub kind: EventHitKind,
    /// Unfolded timeline coordinate of the crossing or seek destination.
    pub timeline_time: TickReal,
    /// Signed lap relative to the loop start. A repeating clip reports its media lap.
    /// Zero when looping is disabled.
    pub lap: i64,
}

/// Replaces the output with the events visited by [`visit_events_interval`].
pub fn sample_events_interval(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    interval: EvalInterval,
    out: &mut Vec<EventHit>,
) -> Result<()> {
    out.clear();
    visit_events_interval(doc, tracks, interval, |hit| {
        out.push(hit);
        ControlFlow::Continue(())
    })
    .map(|_| ())
}

/// Last unfolded event destination, with the same publication binding as a sample cursor.
pub type EventCursor = super::EvalCursor;

/// Traverse one preview or committed event track using the normal loop and seek rules.
pub fn sample_events_interval_view(
    doc: &TimelineDoc,
    track: TrackId,
    interval: EvalInterval,
    view: ReadView,
    cursor: Option<&mut EventCursor>,
    out: &mut Vec<EventHit>,
) -> Result<()> {
    out.clear();
    doc.validate_view(view)?;
    let tracks = [track];
    let mut events = EventTracks::new(doc, &tracks)?;
    events.view = view;
    let traversal = Traversal::new(interval)?;
    let end = traversal.unfolded_end;
    let _ = visit_interval(&events, interval, traversal, |hit| {
        out.push(hit);
        ControlFlow::Continue(())
    })?;
    if let Some(cursor) = cursor {
        let mut binding = super::cursor::CursorBinding::new(
            doc,
            track,
            doc.track(track).expect("validated event track"),
        );
        if view != ReadView::Committed {
            binding.preview_seq = doc.preview_seq();
        }
        cursor.record_sample(binding, end);
    }
    Ok(())
}

/// Visits event edges in travel order without allocating. Return `Break(())` to stop.
///
/// Advance closes the destination and opens the departure unless the step is cold.
/// The loop's exclusive end never produces an edge. Simultaneous edges follow the
/// caller's track order and marker index order. A point marker has a single start
/// edge. Seek emits the latest discrete key at or before the folded destination.
pub fn visit_events_interval(
    doc: &TimelineDoc,
    tracks: &[TrackId],
    interval: EvalInterval,
    visit: impl FnMut(EventHit) -> ControlFlow<()>,
) -> Result<ControlFlow<()>> {
    let traversal = Traversal::new(interval)?;
    visit_interval(&EventTracks::new(doc, tracks)?, interval, traversal, visit)
}
fn visit_interval(
    events: &EventTracks<'_>,
    interval: EvalInterval,
    traversal: Traversal,
    mut visit: impl FnMut(EventHit) -> ControlFlow<()>,
) -> VisitResult {
    if interval.mode == TraversalMode::Seek {
        return Ok(events.seek(
            traversal.end.time,
            traversal.unfolded_end,
            traversal.end.lap,
            &mut visit,
        ));
    }
    if let Some(window) = traversal.window
        && events.next_tick(DirectedRange::half_open(window)).is_none()
    {
        return Ok(ControlFlow::Continue(()));
    }
    for part in traversal.parts() {
        let time_at = |tick| shift_time(TickReal::from_tick(tick), traversal.lap_offset(part.lap));
        if events
            .advance(part.range, part.lap, time_at, &mut visit)?
            .is_break()
        {
            return Ok(ControlFlow::Break(()));
        }
    }
    Ok(ControlFlow::Continue(()))
}

pub(super) type VisitResult = Result<ControlFlow<()>>;

pub(super) const DEFAULT_MAX_EVENT_LAPS: usize = 4_096;

pub(super) struct LapBudget {
    limit: usize,
    remaining: usize,
}

impl LapBudget {
    pub(super) const fn new(limit: usize) -> Self {
        Self {
            limit,
            remaining: limit,
        }
    }

    pub(super) fn enter_lap(&mut self) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or(CoreError::CapacityExceeded {
                required: self.limit.saturating_add(1),
                available: self.limit,
            })?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) struct DirectedRange {
    pub start: TickReal,
    pub end: TickReal,
    pub start_closed: bool,
    pub end_closed: bool,
}

impl DirectedRange {
    pub(super) const fn point(time: TickReal) -> Self {
        Self {
            start: time,
            end: time,
            start_closed: true,
            end_closed: true,
        }
    }

    fn half_open(range: TickRange) -> Self {
        Self {
            start: range.start().into(),
            end: range.end().into(),
            start_closed: true,
            end_closed: false,
        }
    }

    pub(super) fn reverse(self) -> bool {
        self.end < self.start
    }

    pub(super) fn is_empty(self) -> bool {
        self.start == self.end && !(self.start_closed && self.end_closed)
    }

    pub(super) fn ascending(self) -> Self {
        if self.reverse() { self.flipped() } else { self }
    }

    fn flipped(self) -> Self {
        Self {
            start: self.end,
            end: self.start,
            start_closed: self.end_closed,
            end_closed: self.start_closed,
        }
    }

    pub(super) fn intersect_half_open(self, range: TickRange) -> Option<Self> {
        let bounds = self.ascending();
        let start = bounds.start.max(range.start().into());
        let end = bounds.end.min(range.end().into());
        let clipped = Self {
            start,
            end,
            start_closed: start > bounds.start || bounds.start_closed,
            end_closed: end < range.end().into() && (end < bounds.end || bounds.end_closed),
        };
        (start <= end && !clipped.is_empty()).then(|| {
            if self.reverse() {
                clipped.flipped()
            } else {
                clipped
            }
        })
    }

    fn contains(self, time: TickReal) -> bool {
        let bounds = self.ascending();
        (time > bounds.start || (bounds.start_closed && time == bounds.start))
            && (time < bounds.end || (bounds.end_closed && time == bounds.end))
    }

    fn indices(self, times: &[Tick]) -> Range<usize> {
        let bounds = self.ascending();
        let lo = times.partition_point(|&tick| {
            let time = TickReal::from_tick(tick);
            time < bounds.start || (!bounds.start_closed && time == bounds.start)
        });
        let hi = times.partition_point(|&tick| {
            let time = TickReal::from_tick(tick);
            time < bounds.end || (bounds.end_closed && time == bounds.end)
        });
        lo..hi
    }
}

#[derive(Clone, Copy)]
pub(super) struct Position {
    pub time: TickReal,
    pub lap: i64,
}

#[derive(Clone, Copy)]
pub(super) struct Traversal {
    pub start: Position,
    pub end: Position,
    pub unfolded_end: TickReal,
    pub window: Option<TickRange>,
    pub reverse: bool,
    start_closed: bool,
}

impl Traversal {
    pub(super) fn new(interval: EvalInterval) -> Result<Self> {
        let unfolded_end = interval
            .start
            .checked_add(interval.delta)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let position = |time: TickReal| {
            let Some(window) = interval.loop_window else {
                return Ok(Position { time, lap: 0 });
            };
            if window.is_empty() {
                return Err(CoreError::InvalidTickRange {
                    start: window.start().0,
                    duration: 0,
                });
            }
            let origin = TickReal::from_tick(window.start());
            let period = TickReal::from_tick(window.duration()).0 as u128;
            let (lap, offset) = time
                .div_rem_euclid(origin, period)
                .ok_or(CoreError::ArithmeticOverflow)?;
            Ok(Position {
                time: TickReal(origin.0 + offset as i128),
                lap: i64::try_from(lap).map_err(|_| CoreError::ArithmeticOverflow)?,
            })
        };
        Ok(Self {
            start: position(interval.start)?,
            end: position(unfolded_end)?,
            unfolded_end,
            window: interval.loop_window,
            reverse: interval.delta < TickReal::ZERO,
            start_closed: interval.include_start_closed,
        })
    }

    pub(super) fn lap_offset(self, lap: i64) -> i128 {
        self.window.map_or(0, |window| {
            i128::from(lap) * i128::from(window.duration().0)
        })
    }

    pub(super) const fn seek_part(self) -> TraversalPart {
        TraversalPart {
            lap: self.end.lap,
            range: DirectedRange::point(self.end.time),
            from_exclusive_end: false,
        }
    }

    pub(super) fn parts(self) -> impl Iterator<Item = TraversalPart> {
        let mut next_lap = Some(self.start.lap);
        core::iter::from_fn(move || {
            let lap = next_lap?;
            let first = lap == self.start.lap;
            let last = lap == self.end.lap;
            next_lap = (!last).then(|| if self.reverse { lap - 1 } else { lap + 1 });
            let (departure, arrival) =
                self.window
                    .map_or((self.start.time, self.end.time), |window| {
                        if self.reverse {
                            (window.end().into(), window.start().into())
                        } else {
                            (window.start().into(), window.end().into())
                        }
                    });
            Some(TraversalPart {
                lap,
                range: DirectedRange {
                    start: if first { self.start.time } else { departure },
                    end: if last { self.end.time } else { arrival },
                    start_closed: if first {
                        self.start_closed
                    } else {
                        !self.reverse
                    },
                    end_closed: last || self.reverse,
                },
                from_exclusive_end: !first && self.reverse,
            })
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct TraversalPart {
    pub lap: i64,
    pub range: DirectedRange,
    pub from_exclusive_end: bool,
}

/// Shifts an unfolded position without narrowing the intermediate tick difference.
pub(super) fn shift_time(time: TickReal, ticks: i128) -> Result<TickReal> {
    let whole = i64::try_from(i128::from(time.floor_tick().0) + ticks)
        .map_err(|_| CoreError::ArithmeticOverflow)?;
    Ok(TickReal(
        TickReal::from_tick(Tick(whole)).0 | i128::from(time.0 as u64),
    ))
}

enum EventTrack<'a> {
    Discrete(&'a DiscreteTrack),
    Marker(&'a MarkerTrack),
}
pub(super) struct EventTracks<'a> {
    view: ReadView,
    doc: &'a TimelineDoc,
    tracks: &'a [TrackId],
}

impl<'a> EventTracks<'a> {
    pub(super) fn new(doc: &'a TimelineDoc, tracks: &'a [TrackId]) -> Result<Self> {
        for &track in tracks {
            let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
            if !matches!(entry.kind(), TrackKind::Discrete(_) | TrackKind::Marker(_)) {
                return Err(CoreError::TrackKindMismatch { track });
            }
        }
        Ok(Self {
            doc,
            tracks,
            view: ReadView::Committed,
        })
    }

    fn marker(&self, id: MarkerId) -> Option<&crate::model::Marker> {
        self.doc.resolve_marker(id, self.view)
    }
    fn kind(&self, track: TrackId) -> EventTrack<'_> {
        match self.doc.track(track).expect("validated event track").kind() {
            TrackKind::Discrete(_) => EventTrack::Discrete(
                self.doc
                    .resolve_discrete_track(track, self.view)
                    .expect("validated discrete track"),
            ),
            TrackKind::Marker(_) => EventTrack::Marker(
                self.doc
                    .resolve_marker_track(track, self.view)
                    .expect("validated marker track"),
            ),
            _ => unreachable!("validated event track"),
        }
    }
    fn is_empty(&self) -> bool {
        self.tracks.iter().all(|&track| match self.kind(track) {
            EventTrack::Discrete(track) => track.times().is_empty(),
            EventTrack::Marker(track) => track.markers().is_empty(),
        })
    }

    pub(super) fn seek(
        &self,
        target: TickReal,
        timeline_time: TickReal,
        lap: i64,
        visit: &mut impl FnMut(EventHit) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        for &track_id in self.tracks {
            if let EventTrack::Discrete(track) = self.kind(track_id) {
                let upper = track
                    .times()
                    .partition_point(|&tick| TickReal::from_tick(tick) <= target);
                if let Some(index) = upper.checked_sub(1) {
                    visit(EventHit {
                        track_id,
                        kind: discrete_hit(track, index),
                        timeline_time,
                        lap,
                    })?;
                }
            }
        }
        ControlFlow::Continue(())
    }

    fn next_tick(&self, range: DirectedRange) -> Option<Tick> {
        let mut next = None;
        let reverse = range.reverse();
        let update = |best_slot: &mut Option<Tick>, tick: Tick| {
            if range.contains(tick.into())
                && best_slot.is_none_or(|best| if reverse { tick > best } else { tick < best })
            {
                *best_slot = Some(tick);
            }
        };
        for &track in self.tracks {
            match self.kind(track) {
                EventTrack::Discrete(track) => {
                    let times = track.times();
                    let mut indices = range.indices(times);
                    let index = if reverse {
                        indices.next_back()
                    } else {
                        indices.next()
                    };
                    if let Some(index) = index {
                        update(&mut next, times[index]);
                    }
                }
                EventTrack::Marker(track) => {
                    let markers = track.markers();
                    let max_end = track.max_end();
                    let bounds = range.ascending();
                    let lo = max_end.partition_point(|&end| {
                        let time = TickReal::from_tick(end);
                        time < bounds.start || (!bounds.start_closed && time == bounds.start)
                    });
                    let hi = markers.partition_point(|&id| {
                        let start = TickReal::from_tick(
                            self.marker(id)
                                .expect("validated marker index")
                                .range
                                .start(),
                        );
                        start < bounds.end || (bounds.end_closed && start == bounds.end)
                    });
                    if reverse {
                        for index in (lo..hi).rev() {
                            if next.is_some_and(|best| max_end[index] <= best) {
                                break;
                            }
                            let marker =
                                self.marker(markers[index]).expect("validated marker index");
                            update(&mut next, marker.range.start());
                            if !marker.range.is_empty() {
                                update(&mut next, marker.range.end());
                            }
                        }
                    } else {
                        for &id in &markers[lo..hi] {
                            let marker = self.marker(id).expect("validated marker index");
                            let start = marker.range.start();
                            if next.is_some_and(|best| start >= best) {
                                break;
                            }
                            update(&mut next, start);
                            if !marker.range.is_empty() {
                                update(&mut next, marker.range.end());
                            }
                        }
                    }
                }
            }
        }
        next
    }

    pub(super) fn advance(
        &self,
        mut range: DirectedRange,
        lap: i64,
        mut time_at: impl FnMut(Tick) -> Result<TickReal>,
        visit: &mut impl FnMut(EventHit) -> ControlFlow<()>,
    ) -> VisitResult {
        if range.is_empty() {
            return Ok(ControlFlow::Continue(()));
        }
        if let &[track_id] = self.tracks {
            match self.kind(track_id) {
                EventTrack::Discrete(track) => {
                    let mut indices = range.indices(track.times());
                    let mut next = || {
                        if range.reverse() {
                            indices.next_back()
                        } else {
                            indices.next()
                        }
                    };
                    while let Some(index) = next() {
                        let timeline_time = time_at(track.times()[index])?;
                        if visit(EventHit {
                            track_id,
                            kind: discrete_hit(track, index),
                            timeline_time,
                            lap,
                        })
                        .is_break()
                        {
                            return Ok(ControlFlow::Break(()));
                        }
                    }
                    return Ok(ControlFlow::Continue(()));
                }
                EventTrack::Marker(track) if !track.has_ranges() => {
                    let markers = track.markers();
                    let bounds = range.ascending();
                    let lo = markers.partition_point(|&id| {
                        let start = TickReal::from_tick(
                            self.marker(id)
                                .expect("validated marker index")
                                .range
                                .start(),
                        );
                        start < bounds.start || (!bounds.start_closed && start == bounds.start)
                    });
                    let hi = markers.partition_point(|&id| {
                        let start = TickReal::from_tick(
                            self.marker(id)
                                .expect("validated marker index")
                                .range
                                .start(),
                        );
                        start < bounds.end || (bounds.end_closed && start == bounds.end)
                    });
                    if range.reverse() {
                        let mut end = hi;
                        while end > lo {
                            let tick = self
                                .marker(markers[end - 1])
                                .expect("validated marker index")
                                .range
                                .start();
                            let mut start = end - 1;
                            while start > lo
                                && self
                                    .marker(markers[start - 1])
                                    .expect("validated marker index")
                                    .range
                                    .start()
                                    == tick
                            {
                                start -= 1;
                            }
                            let timeline_time = time_at(tick)?;
                            for &marker_id in &markers[start..end] {
                                let payload = self
                                    .marker(marker_id)
                                    .expect("validated marker index")
                                    .payload;
                                if visit(EventHit {
                                    track_id,
                                    kind: EventHitKind::MarkerStart {
                                        marker_id,
                                        payload,
                                        tick,
                                    },
                                    timeline_time,
                                    lap,
                                })
                                .is_break()
                                {
                                    return Ok(ControlFlow::Break(()));
                                }
                            }
                            end = start;
                        }
                    } else {
                        let mut index = lo;
                        while index < hi {
                            let tick = self
                                .marker(markers[index])
                                .expect("validated marker index")
                                .range
                                .start();
                            let timeline_time = time_at(tick)?;
                            while index < hi {
                                let marker_id = markers[index];
                                let marker =
                                    self.marker(marker_id).expect("validated marker index");
                                if marker.range.start() != tick {
                                    break;
                                }
                                if visit(EventHit {
                                    track_id,
                                    kind: EventHitKind::MarkerStart {
                                        marker_id,
                                        payload: marker.payload,
                                        tick,
                                    },
                                    timeline_time,
                                    lap,
                                })
                                .is_break()
                                {
                                    return Ok(ControlFlow::Break(()));
                                }
                                index += 1;
                            }
                        }
                    }
                    return Ok(ControlFlow::Continue(()));
                }
                EventTrack::Marker(_) => {}
            }
        }
        while let Some(tick) = self.next_tick(range) {
            let timeline_time = time_at(tick)?;
            if self.at_tick(tick, timeline_time, lap, visit).is_break() {
                return Ok(ControlFlow::Break(()));
            }
            range.start = tick.into();
            range.start_closed = false;
        }
        Ok(ControlFlow::Continue(()))
    }

    fn at_tick(
        &self,
        tick: Tick,
        timeline_time: TickReal,
        lap: i64,
        visit: &mut impl FnMut(EventHit) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        for &track_id in self.tracks {
            let mut emit = |kind| {
                visit(EventHit {
                    track_id,
                    kind,
                    timeline_time,
                    lap,
                })
            };
            match self.kind(track_id) {
                EventTrack::Discrete(track) => {
                    if let Ok(index) = track.times().binary_search(&tick) {
                        emit(discrete_hit(track, index))?;
                    }
                }
                EventTrack::Marker(track) => {
                    let markers = track.markers();
                    let lo = track.max_end().partition_point(|&end| end < tick);
                    for &marker_id in &markers[lo..] {
                        let marker = self.marker(marker_id).expect("validated marker index");
                        let payload = marker.payload;
                        if marker.range.start() > tick {
                            break;
                        }
                        if marker.range.start() == tick {
                            emit(EventHitKind::MarkerStart {
                                marker_id,
                                payload,
                                tick,
                            })?;
                        } else if marker.range.end() == tick {
                            emit(EventHitKind::MarkerEnd {
                                marker_id,
                                payload,
                                tick,
                            })?;
                        }
                    }
                }
            }
        }
        ControlFlow::Continue(())
    }
}

fn discrete_hit(track: &DiscreteTrack, index: usize) -> EventHitKind {
    EventHitKind::Discrete {
        key_id: track.dense_to_key()[index],
        payload: track.payloads()[index],
        tick: track.times()[index],
    }
}
