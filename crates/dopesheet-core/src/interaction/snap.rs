//! Magnetic snap resolution in canvas pixel space.

use crate::id::{ClipId, KeyId, MarkerId, TrackId};
use crate::model::preview::ReadView;
use crate::model::{TimelineDoc, TrackKind};
use crate::time::{Tick, TickReal};
use crate::view::{SnapGuide, SnapTargetKind, Viewport2D};

use super::geometry::{Geometry, round_tick};
use super::playback::nearest_frame;

#[derive(Clone, Copy, Debug, PartialEq)]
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SnapResult {
    pub tick: Tick,
    pub guide: Option<SnapGuide>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SnapEngine {
    time: Option<Target>,
    value: Option<(f64, f64)>,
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

    /// Resolves all enabled time sources without allocating. Equal distances prefer the
    /// playhead, marker, clip edge, key, frame grid, then musical grid. Earlier times break
    /// ties within a source kind.
    pub fn snap_time(
        &mut self,
        config: &SnapConfig,
        candidate: TickReal,
        context: SnapContext<'_>,
    ) -> SnapResult {
        let fallback = SnapResult {
            tick: round_tick(candidate),
            guide: None,
        };
        let px_per_tick = context.viewport.px_per_tick();
        let radius = f64::from(config.time_radius_px);
        if !config.enabled_time || !valid_metric(px_per_tick, radius) {
            self.time = None;
            return fallback;
        }
        let mut search = Search {
            candidate,
            px_per_tick,
            radius,
            sticky_radius: radius + extra_radius(config),
            previous: self.time,
            sticky: None,
            nearest: None,
        };
        if config.snap_playhead && !context.exclusions.playhead {
            search.consider(context.playhead, SnapTargetKind::Playhead);
        }
        if config.snap_frame_grid {
            let timebase = context.doc.timebase();
            let frame_tick = |position| {
                nearest_frame(timebase, position)
                    .ok()
                    .and_then(|frame| {
                        timebase
                            .frame_rate
                            .frame_to_tick(frame, timebase.ticks_per_second)
                            .ok()
                    })
                    .map(TickReal::from_tick)
            };
            search.grid(SnapTargetKind::FrameGrid, frame_tick);
        }
        if config.snap_musical_grid {
            let map = &context.doc.timebase().tempo_map;
            search.grid(SnapTargetKind::MusicalGrid, |time| {
                map.snap_musical_tick(time, config.musical_subdivision_beats)
                    .ok()
            });
        }
        search.items(config, context);
        self.time = search
            .sticky
            .or_else(|| search.nearest.map(|(target, _)| target));
        self.time.map_or(fallback, |target| {
            let tick = round_tick(target.time);
            SnapResult {
                tick,
                guide: Some(SnapGuide {
                    tick,
                    kind: target.kind,
                }),
            }
        })
    }

    /// Resolves a channel value against the value grid using that channel's pixels per unit.
    pub fn snap_value(&mut self, config: &SnapConfig, candidate: f64, px_per_value: f64) -> f64 {
        let step = config.value_step;
        let radius = f64::from(config.value_radius_px);
        let distance = |grid: f64| (candidate - grid).abs() * px_per_value;
        self.value = if config.enabled_value
            && valid_metric(px_per_value, radius)
            && step.is_finite()
            && step > 0.0
            && candidate.is_finite()
        {
            self.value
                .filter(|&(previous, previous_step)| {
                    step.to_bits() == previous_step.to_bits()
                        && distance(previous) <= radius + extra_radius(config)
                })
                .or_else(|| {
                    let grid = libm::round(candidate / step) * step;
                    (distance(grid) <= radius).then_some((grid, step))
                })
        } else {
            None
        };
        self.value.map_or(candidate, |(value, _)| value)
    }

    pub(super) fn release_time(&mut self) {
        self.time = None;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Target {
    time: TickReal,
    kind: SnapTargetKind,
}

struct Search {
    candidate: TickReal,
    px_per_tick: f64,
    radius: f64,
    sticky_radius: f64,
    previous: Option<Target>,
    sticky: Option<Target>,
    nearest: Option<(Target, f64)>,
}

impl Search {
    fn consider(&mut self, time: TickReal, kind: SnapTargetKind) {
        let target = Target { time, kind };
        let distance = time.diff_f64(self.candidate).abs() * self.px_per_tick;
        if Some(target) == self.previous && distance <= self.sticky_radius {
            self.sticky = Some(target);
        }
        if distance <= self.radius
            && self.nearest.is_none_or(|(best, pixels)| {
                distance
                    .total_cmp(&pixels)
                    .then_with(|| priority(kind).cmp(&priority(best.kind)))
                    .then_with(|| time.cmp(&best.time))
                    .is_lt()
            })
        {
            self.nearest = Some((target, distance));
        }
    }

    fn grid(&mut self, kind: SnapTargetKind, grid_point: impl Fn(TickReal) -> Option<TickReal>) {
        if let Some(previous) = self.previous.filter(|target| target.kind == kind)
            && grid_point(previous.time) == Some(previous.time)
        {
            self.consider(previous.time, kind);
        }
        if let Some(time) = grid_point(self.candidate) {
            self.consider(time, kind);
        }
    }

    fn items(&mut self, config: &SnapConfig, context: SnapContext<'_>) {
        let doc = context.doc;
        let geometry = Geometry {
            doc,
            viewport: context.viewport,
            view: context.read_view,
            visibility: crate::view::TrackVisibility::default(),
        };
        let exclusions = context.exclusions;
        let spread = libm::ceil(self.sticky_radius / self.px_per_tick);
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
        for (track, entry) in geometry.rows() {
            match entry.kind() {
                TrackKind::Clip(index) if config.snap_clip_edges => {
                    let first = index.max_end().partition_point(|&end| end < min);
                    for &id in &index.clips()[first..] {
                        let Some(clip) = doc.clip(id) else { continue };
                        if clip.start > max {
                            break;
                        }
                        if !exclusions.clips.contains(&id) {
                            self.consider(clip.start.into(), SnapTargetKind::ClipEdge);
                            if let Ok(range) = clip.range() {
                                self.consider(range.end().into(), SnapTargetKind::ClipEdge);
                            }
                        }
                    }
                }
                TrackKind::Marker(index) if config.snap_markers => {
                    for &id in index.markers() {
                        let Some(marker) = doc.marker(id) else {
                            continue;
                        };
                        if marker.range.start() > max {
                            break;
                        }
                        if !exclusions.markers.contains(&id) {
                            self.consider(marker.range.start().into(), SnapTargetKind::Marker);
                            self.consider(marker.range.end().into(), SnapTargetKind::Marker);
                        }
                    }
                }
                _ if config.snap_keys => {
                    for key in geometry.keys(track, entry).within(min, max) {
                        if !exclusions.keys.contains(&(track, key.id)) {
                            self.consider(key.tick.into(), SnapTargetKind::Key);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn valid_metric(scale: f64, radius: f64) -> bool {
    scale.is_finite() && scale > 0.0 && radius.is_finite() && radius >= 0.0
}

fn extra_radius(config: &SnapConfig) -> f64 {
    if config.hysteresis_px.is_finite() {
        f64::from(config.hysteresis_px.max(0.0))
    } else {
        0.0
    }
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
