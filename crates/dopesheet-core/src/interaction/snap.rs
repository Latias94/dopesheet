//! Magnetic snap resolution in canvas pixel space.

use crate::id::{ClipId, KeyId, MarkerId, TrackId};
use crate::model::preview::ReadView;
use crate::model::{TimelineDoc, TrackEntry, TrackKind, UnitTag};
use crate::time::{Tick, TickRange, TickReal, Timebase};
use crate::view::{SnapGuide, SnapTargetKind, Viewport2D};
use core::cmp::Ordering;

use super::geometry::{Geometry, round_tick};
use super::visibility::{TrackVisibilityScope, VisibilityQuery};

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SnapConfig {
    pub enabled_time: bool,
    pub enabled_value: bool,
    pub time_radius_px: f32,
    pub value_radius_px: f32,
    pub hysteresis_px: f32,
    pub snap_playhead: bool,
    pub snap_frame_grid: bool,
    pub snap_musical_grid: bool,
    pub musical_subdivision_beats: f64,
    pub snap_markers: bool,
    pub snap_clip_edges: bool,
    pub snap_keys: bool,
    pub value_step: f64,
}

impl Default for SnapConfig {
    fn default() -> Self {
        Self {
            enabled_time: true,
            enabled_value: false,
            time_radius_px: 8.0,
            value_radius_px: 8.0,
            hysteresis_px: 4.0,
            snap_playhead: true,
            snap_frame_grid: true,
            snap_musical_grid: false,
            musical_subdivision_beats: 1.0,
            snap_markers: true,
            snap_clip_edges: true,
            snap_keys: true,
            value_step: 1.0,
        }
    }
}

/// Items whose own placement is being edited. Key IDs are scoped by track.
#[derive(Clone, Copy, Debug, Default)]
pub struct SnapExclusions<'a> {
    pub playhead: bool,
    pub keys: &'a [(TrackId, KeyId)],
    pub clips: &'a [ClipId],
    pub markers: &'a [MarkerId],
}

#[derive(Clone, Copy, Debug)]
pub struct SnapContext<'a> {
    pub doc: &'a TimelineDoc,
    pub viewport: &'a Viewport2D,
    pub read_view: ReadView,
    pub playhead: TickReal,
    pub exclusions: SnapExclusions<'a>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SnapRanking {
    #[default]
    DistanceThenPriority,
    PriorityThenDistance,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SnapTieBreak {
    #[default]
    Earlier,
    Later,
    /// Prefer later times when moving forward, earlier otherwise.
    DragDirection,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct HysteresisPolicy {
    pub acquire_px: f32,
    /// Equal radii disable retention of the previous target.
    pub release_px: f32,
}

impl HysteresisPolicy {
    fn from_radius(radius: f32, extra: f32) -> Self {
        let extra = if extra.is_finite() {
            extra.max(0.0)
        } else {
            0.0
        };
        Self {
            acquire_px: radius,
            release_px: (radius + extra).min(f32::MAX),
        }
    }

    pub(super) fn valid(self) -> bool {
        self.acquire_px.is_finite()
            && self.acquire_px >= 0.0
            && self.release_px.is_finite()
            && self.release_px >= self.acquire_px
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ClipSnapAnchor {
    #[default]
    NearestEdge,
    Start,
    End,
    BothEdges,
    SelectionBounds,
}

impl ClipSnapAnchor {
    /// Source anchors for a drag. The gesture supplies the original grab time
    /// so the chosen edge stays stable as the pointer moves.
    pub fn anchors(
        self,
        clip: TickRange,
        selection: TickRange,
        grab: TickReal,
    ) -> impl Iterator<Item = Tick> {
        self.anchors_for_bounds(clip, (selection.start(), selection.end()), grab)
    }

    pub(super) fn anchors_for_bounds(
        self,
        clip: TickRange,
        selection: (Tick, Tick),
        grab: TickReal,
    ) -> impl Iterator<Item = Tick> {
        let (start, end) = if self == Self::SelectionBounds {
            selection
        } else {
            (clip.start(), clip.end())
        };
        let first = match self {
            Self::End => end,
            Self::NearestEdge
                if grab.diff_signed_u128(end.into()).1 < grab.diff_signed_u128(start.into()).1 =>
            {
                end
            }
            _ => start,
        };
        let both = matches!(self, Self::BothEdges | Self::SelectionBounds) && start != end;
        core::iter::once(first).chain(both.then_some(end))
    }
}

/// Borrowed overrides use the first matching entry. Lower ranks win.
pub type SnapPolicy<'a> = SnapPolicyData<&'a [(SnapTargetKind, u8)], &'a [(UnitTag, f64)]>;
/// A preference snapshot owns its lists independently of the host and JSON input.
pub type OwnedSnapPolicy =
    SnapPolicyData<alloc::vec::Vec<(SnapTargetKind, u8)>, alloc::vec::Vec<(UnitTag, f64)>>;

#[derive(Debug, Default)]
pub(super) struct SnapOverrides {
    priorities: alloc::vec::Vec<(SnapTargetKind, u8)>,
    steps: alloc::vec::Vec<(UnitTag, f64)>,
}
impl SnapOverrides {
    pub fn resolve<'a>(&'a self, mut policy: SnapPolicy<'a>) -> SnapPolicy<'a> {
        if policy.priorities.is_empty() {
            policy.priorities = &self.priorities;
        }
        if policy.value_snap_per_unit.is_empty() {
            policy.value_snap_per_unit = &self.steps;
        }
        policy
    }
    pub fn install(&mut self, policy: OwnedSnapPolicy) -> SnapPolicy<'static> {
        self.priorities = policy.priorities;
        self.steps = policy.value_snap_per_unit;
        SnapPolicyData {
            priorities: &[],
            value_snap_per_unit: &[],
            ranking: policy.ranking,
            tie_break: policy.tie_break,
            drag_direction: policy.drag_direction,
            hysteresis: policy.hysteresis,
            clip_anchor: policy.clip_anchor,
        }
    }
}

#[cfg(feature = "serde")]
mod direction {
    use core::cmp::Ordering;
    use serde::{Deserialize, Deserializer, Serializer};
    #[allow(clippy::trivially_copy_pass_by_ref)] // serde(with) passes fields by reference.
    pub fn serialize<S: Serializer>(dir: &Ordering, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_i8(*dir as i8)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Ordering, D::Error> {
        match i8::deserialize(d)? {
            n @ -1..=1 => Ok(n.cmp(&0)),
            _ => Err(serde::de::Error::custom("invalid drag direction")),
        }
    }
}

#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapPolicyData<P, V> {
    pub priorities: P,
    pub ranking: SnapRanking,
    pub tie_break: SnapTieBreak,
    /// Ordering of the current pointer time relative to the preceding sample.
    #[cfg_attr(feature = "serde", serde(with = "direction"))]
    pub drag_direction: Ordering,
    pub hysteresis: HysteresisPolicy,
    pub clip_anchor: ClipSnapAnchor,
    pub value_snap_per_unit: V,
}

impl Default for SnapPolicy<'_> {
    fn default() -> Self {
        Self::from_config(&SnapConfig::default())
    }
}

impl SnapPolicy<'_> {
    pub fn from_config(config: &SnapConfig) -> Self {
        Self {
            priorities: &[],
            ranking: SnapRanking::default(),
            tie_break: SnapTieBreak::default(),
            drag_direction: Ordering::Equal,
            hysteresis: HysteresisPolicy::from_radius(config.time_radius_px, config.hysteresis_px),
            clip_anchor: ClipSnapAnchor::default(),
            value_snap_per_unit: &[],
        }
    }

    pub(super) fn into_owned(self) -> OwnedSnapPolicy {
        SnapPolicyData {
            priorities: self.priorities.to_vec(),
            value_snap_per_unit: self.value_snap_per_unit.to_vec(),
            ranking: self.ranking,
            tie_break: self.tie_break,
            drag_direction: self.drag_direction,
            hysteresis: self.hysteresis,
            clip_anchor: self.clip_anchor,
        }
    }
}

impl<P: AsRef<[(SnapTargetKind, u8)]>, V: AsRef<[(UnitTag, f64)]>> SnapPolicyData<P, V> {
    pub fn priority_rank(&self, kind: SnapTargetKind) -> u8 {
        self.priorities
            .as_ref()
            .iter()
            .find_map(|&(source, rank)| (source == kind).then_some(rank))
            .unwrap_or_else(|| priority(kind))
    }

    pub fn value_snap_step(&self, unit: UnitTag) -> Option<f64> {
        self.value_snap_per_unit
            .as_ref()
            .iter()
            .find_map(|&(tag, step)| (tag == unit).then_some(step))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SnapScope<'a> {
    pub tracks: TrackVisibilityScope<'a>,
    pub include_locked: bool,
    pub include_summary_descendants: bool,
    /// Half-open target interval, checked before rounding.
    pub time_bounds: Option<TickRange>,
}

impl Default for SnapScope<'_> {
    fn default() -> Self {
        Self {
            tracks: TrackVisibilityScope::FilteredTree,
            include_locked: true,
            include_summary_descendants: false,
            time_bounds: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapObjectId {
    Playhead,
    Grid,
    Key(KeyId),
    Clip(ClipId),
    Marker(MarkerId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapEdgeKind {
    Point,
    Start,
    End,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SnapTargetId {
    pub kind: SnapTargetKind,
    pub time: TickReal,
    pub track: Option<TrackId>,
    pub target_object: SnapObjectId,
    pub edge: SnapEdgeKind,
    pub grid_index: Option<i128>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapCandidate {
    pub target: SnapTargetId,
    pub tick: Tick,
    /// Exact absolute distance in raw Q64.64 units.
    pub distance: u128,
    pub distance_px: f64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SnapResult {
    /// Full-precision scrub position, including when no target was acquired.
    pub time: TickReal,
    pub tick: Tick,
    pub guide: Option<SnapGuide>,
    pub target: Option<SnapTargetId>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SnapEngine {
    time: Option<(Tick, SnapTargetId)>,
    value: Option<(f64, f64, UnitTag)>,
}

impl SnapEngine {
    pub const fn new() -> Self {
        Self {
            time: None,
            value: None,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Compatibility entry point covering every non-hidden track.
    pub fn snap_time(
        &mut self,
        config: &SnapConfig,
        candidate: TickReal,
        context: SnapContext<'_>,
    ) -> SnapResult {
        self.snap_time_with_policy_and_filter(
            config,
            candidate,
            context,
            &SnapPolicy::from_config(config),
            SnapScope {
                tracks: TrackVisibilityScope::AllTracks,
                ..SnapScope::default()
            },
            None,
            |_| true,
        )
    }

    /// Pane scopes require a current visibility query. Without one, only
    /// all-track and custom scopes search document items. Global targets
    /// remain available. The filter also revalidates retained candidates.
    #[allow(clippy::too_many_arguments)]
    pub fn snap_time_with_policy_and_filter(
        &mut self,
        config: &SnapConfig,
        candidate: TickReal,
        context: SnapContext<'_>,
        policy: &SnapPolicy<'_>,
        scope: SnapScope<'_>,
        visibility: Option<&VisibilityQuery<'_>>,
        mut filter: impl FnMut(&SnapCandidate) -> bool,
    ) -> SnapResult {
        self.snap_filtered(
            config,
            candidate,
            context,
            policy,
            scope,
            visibility,
            &mut filter,
        )
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn snap_filtered(
        &mut self,
        config: &SnapConfig,
        candidate: TickReal,
        context: SnapContext<'_>,
        policy: &SnapPolicy<'_>,
        scope: SnapScope<'_>,
        visibility: Option<&VisibilityQuery<'_>>,
        filter: &mut dyn FnMut(&SnapCandidate) -> bool,
    ) -> SnapResult {
        let target = self
            .snap_sources(
                config,
                &[(Tick(0), candidate)],
                context,
                policy,
                scope,
                visibility,
                None,
                &mut |_, target| filter(target),
            )
            .map(|(_, target)| target);
        let time = target.map_or(candidate, |target| target.time);
        let tick = round_tick(time);
        SnapResult {
            time,
            tick,
            target,
            guide: target.map(|target| SnapGuide {
                tick,
                kind: target.kind,
                target: Some(target),
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) fn snap_sources(
        &mut self,
        config: &SnapConfig,
        sources: &[(Tick, TickReal)],
        context: SnapContext<'_>,
        policy: &SnapPolicy<'_>,
        scope: SnapScope<'_>,
        visibility: Option<&VisibilityQuery<'_>>,
        feasible: Option<(i64, i64)>,
        filter: &mut dyn FnMut(Tick, &SnapCandidate) -> bool,
    ) -> Option<(Tick, SnapTargetId)> {
        let px_per_tick = context.viewport.px_per_tick();
        let radii = policy.hysteresis;
        let previous = self
            .time
            .take()
            .filter(|_| radii.release_px > radii.acquire_px);
        if config.enabled_time && valid_metric(px_per_tick) && radii.valid() {
            let mut search = Search {
                anchor: Tick(0),
                candidate: Tick(0).into(),
                px_per_tick,
                policy,
                bounds: scope.time_bounds,
                previous,
                filter,
                sticky: None,
                best: None,
            };
            for &(anchor, candidate) in sources {
                search.anchor = anchor;
                search.candidate = candidate;
                if config.snap_playhead && !context.exclusions.playhead {
                    search.consider(SnapTargetId {
                        time: context.playhead,
                        kind: SnapTargetKind::Playhead,
                        track: None,
                        target_object: SnapObjectId::Playhead,
                        edge: SnapEdgeKind::Point,
                        grid_index: None,
                    });
                }
                let timebase = context.doc.timebase();
                // Project the neighboring grid lines at the feasible boundary.
                // Measure acquisition and retention from the actual pointer.
                let grid_origin = feasible.map_or(candidate, |(min, max)| {
                    candidate.clamp(
                        Tick(anchor.0.saturating_add(min)).into(),
                        Tick(anchor.0.saturating_add(max)).into(),
                    )
                });
                if config.snap_frame_grid {
                    search.frames(timebase, grid_origin);
                }
                if config.snap_musical_grid {
                    search.musical(timebase, grid_origin, config.musical_subdivision_beats);
                }
                if config.snap_keys || config.snap_clip_edges || config.snap_markers {
                    search.items(config, context, scope, visibility);
                }
            }
            self.time = search
                .sticky
                .or_else(|| search.best.map(|(anchor, best)| (anchor, best.target)));
        }
        self.time
    }

    pub fn snap_value(&mut self, config: &SnapConfig, candidate: f64, px_per_value: f64) -> f64 {
        self.snap_value_for_unit(
            config,
            &SnapPolicy::from_config(config),
            UnitTag::Unitless,
            candidate,
            px_per_value,
        )
    }

    /// Looks up a unit-specific step with the configured value grid as fallback.
    pub fn snap_value_for_unit(
        &mut self,
        config: &SnapConfig,
        policy: &SnapPolicy<'_>,
        unit: UnitTag,
        candidate: f64,
        px_per_value: f64,
    ) -> f64 {
        let step = policy.value_snap_step(unit).unwrap_or(config.value_step);
        let radii = HysteresisPolicy::from_radius(config.value_radius_px, config.hysteresis_px);
        let distance = |grid: f64| (candidate - grid).abs() * px_per_value;
        self.value = if config.enabled_value
            && valid_metric(px_per_value)
            && radii.valid()
            && valid_metric(step)
            && candidate.is_finite()
        {
            self.value
                .filter(|&(previous, previous_step, previous_unit)| {
                    radii.release_px > radii.acquire_px
                        && previous_unit == unit
                        && step.to_bits() == previous_step.to_bits()
                        && distance(previous) <= f64::from(radii.release_px)
                })
                .or_else(|| {
                    let grid = libm::round(candidate / step) * step;
                    (distance(grid) <= f64::from(radii.acquire_px)).then_some((grid, step, unit))
                })
        } else {
            None
        };
        self.value.map_or(candidate, |(value, _, _)| value)
    }

    pub(super) fn release_value(&mut self) {
        self.value = None;
    }

    pub(super) fn active_value_snap(&self) -> Option<f64> {
        self.value.map(|(value, _, _)| value)
    }

    pub(super) fn release_time(&mut self) {
        self.time = None;
    }
}

struct Search<'a, 'f> {
    anchor: Tick,
    candidate: TickReal,
    px_per_tick: f64,
    policy: &'a SnapPolicy<'a>,
    bounds: Option<TickRange>,
    previous: Option<(Tick, SnapTargetId)>,
    filter: &'f mut dyn FnMut(Tick, &SnapCandidate) -> bool,
    sticky: Option<(Tick, SnapTargetId)>,
    best: Option<(Tick, SnapCandidate)>,
}

impl Search<'_, '_> {
    fn consider(&mut self, target: SnapTargetId) {
        if self
            .bounds
            .is_some_and(|range| !range.contains_real(target.time))
        {
            return;
        }
        let distance = self.candidate.diff_signed_u128(target.time).1;
        let distance_px =
            distance as f64 / (1_u128 << TickReal::FRAC_BITS) as f64 * self.px_per_tick;
        let retained = self.previous == Some((self.anchor, target));
        let radii = self.policy.hysteresis;
        let radius = if retained {
            radii.release_px
        } else {
            radii.acquire_px
        };
        if distance_px > f64::from(radius) {
            return;
        }
        let next = SnapCandidate {
            target,
            tick: round_tick(target.time),
            distance,
            distance_px,
        };
        if !(self.filter)(self.anchor, &next) {
            return;
        }
        if retained {
            self.sticky = Some((self.anchor, target));
        } else if self
            .best
            .as_ref()
            .is_none_or(|(_, best)| self.prefer(&next, best))
        {
            self.best = Some((self.anchor, next));
        }
    }

    fn prefer(&self, next: &SnapCandidate, best: &SnapCandidate) -> bool {
        let distance = next.distance.cmp(&best.distance);
        let next = next.target;
        let best = best.target;
        let priority = self
            .policy
            .priority_rank(next.kind)
            .cmp(&self.policy.priority_rank(best.kind));
        let ordering = match self.policy.ranking {
            SnapRanking::DistanceThenPriority => distance.then(priority),
            SnapRanking::PriorityThenDistance => priority.then(distance),
        };
        ordering
            .then_with(|| {
                let earlier = next.time.cmp(&best.time);
                match self.policy.tie_break {
                    SnapTieBreak::Later => earlier.reverse(),
                    SnapTieBreak::DragDirection if self.policy.drag_direction.is_gt() => {
                        earlier.reverse()
                    }
                    _ => earlier,
                }
            })
            .is_lt()
    }

    fn frames(&mut self, timebase: &Timebase, origin: TickReal) {
        let num = i128::from(timebase.frame_rate.num());
        let den = i128::from(timebase.ticks_per_second) * i128::from(timebase.frame_rate.den());
        if den <= 0 {
            return;
        }
        // Split the Q64.64 product into limbs before multiplying. The integer
        // part fits in 96 bits even for frame indices wider than i64.
        let whole = i128::from(origin.floor_tick().0) * num;
        let fraction = i128::from(origin.0 as u64) * num;
        let scaled = whole + (fraction >> TickReal::FRAC_BITS);
        let floor = scaled.div_euclid(den);
        let exact = scaled.rem_euclid(den) == 0 && fraction as u64 == 0;
        let ceil = floor + i128::from(!exact);
        self.grid(SnapTargetKind::FrameGrid, floor, ceil, |frame| {
            // Match FrameRate::frame_to_tick's ties away from zero, narrowing
            // only the projected tick, independently for each side.
            let product = frame.checked_mul(den)?;
            let round = (product % num).abs() * 2 >= num;
            let tick = product / num + i128::from(round) * product.signum();
            Some(Tick(i64::try_from(tick).ok()?).into())
        });
    }

    fn musical(&mut self, timebase: &Timebase, origin: TickReal, step: f64) {
        let map = &timebase.tempo_map;
        if !valid_metric(step) {
            return;
        }
        let Ok(beat) = map.tick_real_to_beat(origin) else {
            return;
        };
        let position = beat / step;
        if !(i128::MIN as f64..i128::MAX as f64).contains(&position) {
            return;
        }
        self.grid(
            SnapTargetKind::MusicalGrid,
            libm::floor(position) as i128,
            libm::ceil(position) as i128,
            |index| map.beat_to_tick_real(index as f64 * step).ok(),
        );
    }

    fn grid(
        &mut self,
        kind: SnapTargetKind,
        floor: i128,
        ceil: i128,
        project: impl Fn(i128) -> Option<TickReal>,
    ) {
        let target = |index| {
            Some(SnapTargetId {
                time: project(index)?,
                kind,
                track: None,
                target_object: SnapObjectId::Grid,
                edge: SnapEdgeKind::Point,
                grid_index: Some(index),
            })
        };
        if let Some((anchor, previous)) = self.previous
            && anchor == self.anchor
            && previous.kind == kind
            && let Some(index) = previous.grid_index
            && index != floor
            && index != ceil
            && target(index) == Some(previous)
        {
            self.consider(previous);
        }
        if let Some(earlier) = target(floor) {
            self.consider(earlier);
        }
        if ceil != floor
            && let Some(later) = target(ceil)
        {
            self.consider(later);
        }
    }

    fn items(
        &mut self,
        config: &SnapConfig,
        context: SnapContext<'_>,
        scope: SnapScope<'_>,
        visibility: Option<&VisibilityQuery<'_>>,
    ) {
        let doc = context.doc;
        let geometry = Geometry::new(
            doc,
            context.viewport,
            context.read_view,
            crate::view::TrackVisibility::default(),
        );
        let spread = libm::ceil(f64::from(self.policy.hysteresis.release_px) / self.px_per_tick);
        let (min, max) = TickReal::try_from_f64(spread).map_or((Tick::MIN, Tick::MAX), |span| {
            (
                self.candidate
                    .checked_sub(span)
                    .map_or(Tick::MIN, TickReal::floor_tick),
                self.candidate
                    .checked_add(span)
                    .and_then(TickReal::ceil_tick)
                    .unwrap_or(Tick::MAX),
            )
        });
        let exclusions = context.exclusions;
        let mut visit = |track: TrackId, entry: &TrackEntry| {
            let mut item = |kind, time, target_object, edge| {
                self.consider(SnapTargetId {
                    kind,
                    time: TickReal::from_tick(time),
                    track: Some(track),
                    target_object,
                    edge,
                    grid_index: None,
                });
            };
            match entry.kind() {
                TrackKind::Clip(_) if config.snap_clip_edges => {
                    let Ok(index) = doc.resolve_clip_track(track, context.read_view) else {
                        return;
                    };
                    let first = index.max_end().partition_point(|&end| end < min);
                    for &id in &index.clips()[first..] {
                        let Some(clip) = doc.resolve_clip(id, context.read_view) else {
                            continue;
                        };
                        if clip.start > max {
                            break;
                        }
                        if !exclusions.clips.contains(&id) {
                            let object = SnapObjectId::Clip(id);
                            item(
                                SnapTargetKind::ClipEdge,
                                clip.start,
                                object,
                                SnapEdgeKind::Start,
                            );
                            if let Ok(range) = clip.range() {
                                item(
                                    SnapTargetKind::ClipEdge,
                                    range.end(),
                                    object,
                                    SnapEdgeKind::End,
                                );
                            }
                        }
                    }
                }
                TrackKind::Marker(_) if config.snap_markers => {
                    let Ok(index) = doc.resolve_marker_track(track, context.read_view) else {
                        return;
                    };
                    // A long earlier marker can still end inside the search interval.
                    let first = index.max_end().partition_point(|&end| end < min);
                    for &id in &index.markers()[first..] {
                        let Some(marker) = doc.resolve_marker(id, context.read_view) else {
                            continue;
                        };
                        if marker.range.start() > max {
                            break;
                        }
                        if !exclusions.markers.contains(&id) {
                            let object = SnapObjectId::Marker(id);
                            if marker.range.is_empty() {
                                item(
                                    SnapTargetKind::Marker,
                                    marker.range.start(),
                                    object,
                                    SnapEdgeKind::Point,
                                );
                            } else {
                                item(
                                    SnapTargetKind::Marker,
                                    marker.range.start(),
                                    object,
                                    SnapEdgeKind::Start,
                                );
                                item(
                                    SnapTargetKind::Marker,
                                    marker.range.end(),
                                    object,
                                    SnapEdgeKind::End,
                                );
                            }
                        }
                    }
                }
                _ if config.snap_keys => {
                    for key in geometry.keys(track, entry).within(min, max) {
                        if !exclusions.keys.contains(&(track, key.id)) {
                            item(
                                SnapTargetKind::Key,
                                key.tick,
                                SnapObjectId::Key(key.id),
                                SnapEdgeKind::Point,
                            );
                        }
                    }
                }
                _ => {}
            }
        };
        if let Some(query) = visibility {
            if !query.topology().is_current(doc) {
                return;
            }
            for track in query.tracks(scope.tracks, scope.include_summary_descendants) {
                if (scope.include_locked
                    || query
                        .topology()
                        .get(track)
                        .is_some_and(|node| !node.effective_locked))
                    && let Some(entry) = doc.track(track)
                {
                    visit(track, entry);
                }
            }
        } else if matches!(
            scope.tracks,
            TrackVisibilityScope::AllTracks | TrackVisibilityScope::Custom(_)
        ) {
            for (track, entry) in geometry.rows() {
                if let TrackVisibilityScope::Custom(accept) = scope.tracks
                    && !accept(track)
                {
                    continue;
                }
                if scope.include_locked || matches!(doc.locking_track(track), Ok(None)) {
                    visit(track, entry);
                }
            }
        }
    }
}

fn valid_metric(scale: f64) -> bool {
    scale.is_finite() && scale > 0.0
}

const fn priority(kind: SnapTargetKind) -> u8 {
    match kind {
        SnapTargetKind::Playhead => 0,
        SnapTargetKind::Marker => 1,
        SnapTargetKind::ClipEdge => 2,
        SnapTargetKind::Key => 3,
        SnapTargetKind::FrameGrid => 4,
        SnapTargetKind::MusicalGrid => 5,
    }
}
