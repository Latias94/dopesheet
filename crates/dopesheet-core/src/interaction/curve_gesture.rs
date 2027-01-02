//! Curve gestures are recomputed from the document's immutable Begin keys.

use alloc::vec::Vec;

use crate::curve::TangentMode;
use crate::error::{CoreError, Result};
use crate::id::{KeyId, LeaseId, SessionId, TrackId};
use crate::model::preview::{KeyCollisionPolicy, PreviewKey, ReadView, scale_curve_key};
use crate::model::{CurveKey, TimelineDoc};
use crate::time::{Tick, TickReal};
use crate::view::{GhostKeySource, RetimeCageBounds, SnapGuide, TangentSide, Viewport2D};

use super::geometry::{
    Geometry, Pane, Point, ValueAxis, WorldDragX, editable, in_pane, rounded_delta, world_drag_x,
};
use super::hit::{CageHandle, HandleSide};
use super::snap::{SnapConfig, SnapContext, SnapEngine, SnapExclusions};
use super::soft_select::{SoftSelectionConfig, SoftSelectionScope};
use super::{
    DragFeedbackKind, InteractionProfile, Modifiers, RetimePivotMode, SnapScope, VisibilityQuery,
};

const MAX_GHOST_KEYS: usize = 4096;

#[derive(Clone, Copy, Debug)]
pub(super) enum CurveAction {
    Move {
        anchor: Tick,
        value: Option<f64>,
    },
    Tangent {
        side: HandleSide,
    },
    Cage {
        handle: CageHandle,
        bounds: RetimeCageBounds,
        skew: bool,
        pivot_mode: RetimePivotMode,
    },
}

#[derive(Clone, Copy)]
pub(super) struct CurveStart<'a> {
    pub origin: Point,
    pub origin_tick: TickReal,
    pub begin_viewport: Viewport2D,
    pub geometry: Geometry<'a>,
    pub focus: TrackId,
}

#[derive(Debug)]
pub(super) struct CurveDrag {
    pub lease: LeaseId,
    pub extremum_lock: Option<(f64, f64)>,
    pub track_extremum_locks: Vec<(TrackId, f64, f64)>,
    pub action: CurveAction,
    pub(super) origin: Point,
    origin_tick: TickReal,
    origin_raw_val: Option<f64>,
    viewport: Viewport2D,
    graph: Option<Pane>,
    display_span: f64,
    focus_axis: ValueAxis,
    pub(super) focus: TrackId,
    moving_keys: Vec<(TrackId, KeyId)>,
    ghost_sources: Vec<GhostKeySource>,
    tracks: Vec<CurveMotion>,
    full_skew: bool,
    last: Transform,
}

#[derive(Debug)]
struct CurveMotion {
    id: TrackId,
    keys: Vec<Member>,
    axis: ValueAxis,
    row_fraction: f64,
    tangent: Option<TangentSpans>,
}

#[derive(Debug)]
struct Member {
    id: KeyId,
    previous: Option<CurveKey>,
    weight: f64,
}

#[derive(Clone, Copy, Debug, Default)]
struct TangentSpans {
    // Each pair is the signed offset from this key to the adjacent knot.
    before: Option<(f64, f64)>,
    after: Option<(f64, f64)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Transform {
    #[default]
    Identity,
    Translate {
        ticks: i128,
        value: f64,
    },
    Tangent {
        side: HandleSide,
        dt: f64,
        dv: f64,
        break_tangent: bool,
    },
    ScaleTime {
        pivot: Tick,
        factor: f64,
    },
    ScaleValue {
        pivot: f64,
        factor: f64,
    },
    SkewTime {
        ticks: i128,
        values: Option<(f64, f64)>,
    },
    SkewValue {
        min: Tick,
        max: Tick,
        value: f64,
    },
}

impl CurveDrag {
    pub fn changed(&self) -> bool {
        self.last != Transform::Identity
    }

    pub fn ghost_sources(&self) -> &[GhostKeySource] {
        if self.changed() {
            &self.ghost_sources
        } else {
            &[]
        }
    }

    pub fn feedback(&self) -> DragFeedbackKind {
        match self.last {
            Transform::Identity => match self.action {
                CurveAction::Move { value, .. } => DragFeedbackKind::MoveKeys {
                    delta_ticks: 0,
                    delta_value: self.graph.and(value).map(|_| 0.0),
                },
                CurveAction::Tangent { side } => DragFeedbackKind::Tangent {
                    side: match side {
                        HandleSide::In => TangentSide::Incoming,
                        HandleSide::Out => TangentSide::Outgoing,
                    },
                    dt: 0.0,
                    dv: 0.0,
                },
                CurveAction::Cage {
                    handle,
                    bounds,
                    skew,
                    pivot_mode,
                } => match handle {
                    CageHandle::Move => DragFeedbackKind::MoveKeys {
                        delta_ticks: 0,
                        delta_value: self.graph.map(|_| 0.0),
                    },
                    CageHandle::Left | CageHandle::Right if skew => {
                        DragFeedbackKind::SkewTime { delta_ticks: 0 }
                    }
                    CageHandle::Left => DragFeedbackKind::ScaleTime {
                        pivot: match pivot_mode {
                            RetimePivotMode::OppositeEdge => bounds.max_tick,
                            RetimePivotMode::SelectionCenter | RetimePivotMode::Playhead => {
                                bounds.pivot_tick
                            }
                            RetimePivotMode::Custom(tick) => tick,
                        },
                        factor: 1.0,
                    },
                    CageHandle::Right => DragFeedbackKind::ScaleTime {
                        pivot: match pivot_mode {
                            RetimePivotMode::OppositeEdge => bounds.min_tick,
                            RetimePivotMode::SelectionCenter | RetimePivotMode::Playhead => {
                                bounds.pivot_tick
                            }
                            RetimePivotMode::Custom(tick) => tick,
                        },
                        factor: 1.0,
                    },
                    CageHandle::Top | CageHandle::Bottom if skew => {
                        DragFeedbackKind::SkewValue { delta_value: 0.0 }
                    }
                    CageHandle::Top => DragFeedbackKind::ScaleValue {
                        pivot: self.focus_axis.raw(bounds.min_val.unwrap_or(0.0)),
                        factor: 1.0,
                    },
                    CageHandle::Bottom => DragFeedbackKind::ScaleValue {
                        pivot: self.focus_axis.raw(bounds.max_val.unwrap_or(0.0)),
                        factor: 1.0,
                    },
                },
            },
            Transform::Translate { ticks, value } => DragFeedbackKind::MoveKeys {
                delta_ticks: ticks,
                delta_value: self.graph.map(|_| self.focus_axis.raw_delta(value)),
            },
            Transform::Tangent { side, dt, dv, .. } => DragFeedbackKind::Tangent {
                side: match side {
                    HandleSide::In => TangentSide::Incoming,
                    HandleSide::Out => TangentSide::Outgoing,
                },
                dt,
                dv: self.focus_axis.raw_delta(dv),
            },
            Transform::ScaleTime { pivot, factor } => DragFeedbackKind::ScaleTime { pivot, factor },
            Transform::ScaleValue { pivot, factor } => DragFeedbackKind::ScaleValue {
                pivot: self.focus_axis.raw(pivot),
                factor,
            },
            Transform::SkewTime { ticks, .. } => DragFeedbackKind::SkewTime { delta_ticks: ticks },
            Transform::SkewValue { value, .. } => DragFeedbackKind::SkewValue {
                delta_value: self.focus_axis.raw_delta(value),
            },
        }
    }

    pub fn begin(
        doc: &mut TimelineDoc,
        owner: SessionId,
        policy: KeyCollisionPolicy,
        prepared: PreparedCurveDrag,
    ) -> Result<Self> {
        let mut curves = Vec::new();
        let mut quats = Vec::new();
        let mut discretes = Vec::new();
        for motion in &prepared.tracks {
            let targets = match doc.track(motion.id).map(crate::model::TrackEntry::kind) {
                Some(crate::model::TrackKind::Curve(_)) => &mut curves,
                Some(crate::model::TrackKind::Quat(_)) => &mut quats,
                Some(crate::model::TrackKind::Discrete(_)) => &mut discretes,
                _ => return Err(CoreError::TrackKindMismatch { track: motion.id }),
            };
            targets.push((motion.id, motion.keys.iter().map(|m| m.id).collect()));
        }
        let full_skew = quats.is_empty()
            && discretes.is_empty()
            && matches!(prepared.action, CurveAction::Cage { skew: true, .. });
        let lease = if full_skew {
            doc.begin_lease(
                owner,
                &curves.iter().map(|p| p.0).collect::<Vec<_>>(),
                policy,
            )?
        } else {
            doc.begin_multi_key_lease(
                owner,
                &curves,
                &quats,
                &discretes,
                policy,
                crate::model::preview::LocalEditIntent::default(),
            )?
        };
        Ok(Self {
            lease,
            action: prepared.action,
            origin: prepared.origin,
            origin_tick: prepared.origin_tick,
            origin_raw_val: prepared.origin_raw_val,
            viewport: prepared.viewport,
            graph: prepared.graph,
            display_span: prepared.display_span,
            focus_axis: prepared.focus_axis,
            focus: prepared.focus,
            extremum_lock: prepared.extremum_lock,
            track_extremum_locks: prepared.track_extremum_locks,
            moving_keys: prepared.moving_keys,
            ghost_sources: prepared.ghost_sources,
            tracks: prepared.tracks,
            full_skew,
            last: Transform::Identity,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        doc: &mut TimelineDoc,
        current_viewport: &Viewport2D,
        pointer: Point,
        snap: &mut SnapEngine,
        config: &SnapConfig,
        playhead: TickReal,
        profile: InteractionProfile,
        overrides: &super::snap::SnapOverrides,
        modifiers: Modifiers,
        visibility: &VisibilityQuery<'_>,
    ) -> Result<Option<SnapGuide>> {
        let policy = profile.policy(config, overrides);
        let scale = profile.drag_scale(modifiers);
        let mut drag_x = world_drag_x(
            &self.viewport,
            current_viewport,
            self.origin.0,
            self.origin_tick,
            pointer.0,
            scale,
        )?;
        let mut dy = self.graph.map_or(0.0, |(top, bottom)| {
            if let Some(origin_val) = self.origin_raw_val
                && (current_viewport.value_min.to_bits() != self.viewport.value_min.to_bits()
                    || current_viewport.value_max.to_bits() != self.viewport.value_max.to_bits())
            {
                let (cur_top, cur_bottom) = current_viewport
                    .pane_y_ranges()
                    .graph
                    .unwrap_or((top, bottom));
                let cur_val = current_viewport.y_to_value_f64(
                    f64::from(pointer.1),
                    f64::from(cur_top),
                    f64::from(cur_bottom - cur_top),
                );
                (cur_val - origin_val) * scale
            } else {
                let dy_px = (f64::from(self.origin.1) - f64::from(pointer.1)) * scale;
                (dy_px / (f64::from(bottom) - f64::from(top))) * self.display_span
            }
        });
        if self.graph.is_some()
            && profile.shift_axis_lock
            && modifiers.shift
            && matches!(self.action, CurveAction::Move { .. })
        {
            // Decide axis lock strictly from real screen displacement so EdgeAutoPan cannot flip a
            // vertical drag into a horizontal drag.
            if (pointer.0 - self.origin.0).abs() >= (pointer.1 - self.origin.1).abs() {
                dy = 0.0;
            } else {
                drag_x = WorldDragX::ZERO;
            }
        }
        let mut guide = None;
        let translate_time =
            |anchor: Tick, snap: &mut SnapEngine, guide: &mut Option<SnapGuide>| {
                if drag_x.is_zero() {
                    snap.release_time();
                    return 0;
                }
                let candidate = drag_x.shift(anchor.into());
                let result = snap.snap_time_with_policy_and_filter(
                    config,
                    candidate,
                    SnapContext {
                        doc,
                        viewport: current_viewport,
                        read_view: ReadView::Committed,
                        playhead,
                        exclusions: SnapExclusions {
                            keys: &self.moving_keys,
                            ..SnapExclusions::default()
                        },
                    },
                    &policy,
                    SnapScope {
                        tracks: profile.snap_scope.into(),
                        ..Default::default()
                    },
                    Some(visibility),
                    |_| true,
                );
                *guide = result.guide;
                if result.guide.is_some() {
                    result.tick.diff_i128(anchor)
                } else {
                    rounded_delta(candidate, anchor.into())
                }
            };
        if !config.enabled_value {
            snap.release_value();
        }
        let transform = match self.action {
            _ if drag_x.is_zero() && dy == 0.0 => {
                snap.reset();
                Transform::Identity
            }
            CurveAction::Move { anchor, value } => {
                let display_delta = if let Some(raw) = value.filter(|_| dy != 0.0) {
                    let desired = self.focus_axis.display(raw) + dy;
                    let desired_raw = self.focus_axis.raw(desired);
                    let pixels = self
                        .graph
                        .map_or(0.0, |(top, bottom)| f64::from(bottom) - f64::from(top));
                    let raw_span = self.focus_axis.raw_delta(self.display_span);
                    if config.enabled_value {
                        self.focus_axis.display(
                            snap.snap_value_for_unit(
                                config,
                                &policy,
                                doc.track(self.focus)
                                    .expect("leased track")
                                    .properties()
                                    .unit,
                                desired_raw,
                                pixels / raw_span,
                            ),
                        ) - self.focus_axis.display(raw)
                    } else {
                        dy
                    }
                } else {
                    snap.release_value();
                    0.0
                };
                Transform::Translate {
                    ticks: translate_time(anchor, snap, &mut guide),
                    value: display_delta,
                }
            }
            CurveAction::Tangent { side } => {
                snap.release_value();
                Transform::Tangent {
                    side,
                    dt: drag_x.approx_ticks,
                    dv: dy,
                    break_tangent: modifiers.alt,
                }
            }
            CurveAction::Cage {
                handle,
                bounds,
                skew,
                pivot_mode,
            } => {
                snap.release_value();
                match handle {
                    CageHandle::Move => Transform::Translate {
                        ticks: translate_time(
                            Tick(i64::midpoint(bounds.min_tick.0, bounds.max_tick.0)),
                            snap,
                            &mut guide,
                        ),
                        value: dy,
                    },
                    CageHandle::Left | CageHandle::Right => {
                        let (anchor, pivot) = match (handle, pivot_mode) {
                            (CageHandle::Left, RetimePivotMode::OppositeEdge) => {
                                (bounds.min_tick, bounds.max_tick)
                            }
                            (CageHandle::Right, RetimePivotMode::OppositeEdge) => {
                                (bounds.max_tick, bounds.min_tick)
                            }
                            (CageHandle::Left, RetimePivotMode::Custom(tick)) => {
                                (bounds.min_tick, tick)
                            }
                            (CageHandle::Right, RetimePivotMode::Custom(tick)) => {
                                (bounds.max_tick, tick)
                            }
                            (CageHandle::Left, _) => (bounds.min_tick, bounds.pivot_tick),
                            (CageHandle::Right, _) => (bounds.max_tick, bounds.pivot_tick),
                            _ => unreachable!(),
                        };
                        let ticks = translate_time(anchor, snap, &mut guide);
                        let span = anchor.diff_i128(pivot);
                        if skew {
                            Transform::SkewTime {
                                ticks,
                                values: self.graph.and(bounds.min_val.zip(bounds.max_val)),
                            }
                        } else if span == 0 {
                            Transform::Identity
                        } else {
                            Transform::ScaleTime {
                                pivot,
                                factor: (span + ticks) as f64 / span as f64,
                            }
                        }
                    }
                    CageHandle::Top | CageHandle::Bottom if skew => Transform::SkewValue {
                        min: bounds.min_tick,
                        max: bounds.max_tick,
                        value: dy,
                    },
                    CageHandle::Top | CageHandle::Bottom => {
                        let (Some(min), Some(max)) = (bounds.min_val, bounds.max_val) else {
                            return Ok(None);
                        };
                        let (anchor, pivot) = if handle == CageHandle::Top {
                            (max, min)
                        } else {
                            (min, max)
                        };
                        let span = anchor - pivot;
                        if span == 0.0 {
                            Transform::Translate {
                                ticks: 0,
                                value: dy,
                            }
                        } else {
                            Transform::ScaleValue {
                                pivot,
                                factor: (span + dy) / span,
                            }
                        }
                    }
                }
            }
        };
        let transform = transform.without_identity();
        if transform != self.last {
            if matches!(self.action, CurveAction::Tangent { .. }) {
                let (track, id) = self.moving_keys[0];
                let index = doc
                    .curve_track(track)?
                    .dense_index(id)
                    .ok_or(CoreError::InvalidHandle("key"))?;
                if let crate::model::preview::ResolvedCurveTrack::Preview(curve) =
                    doc.resolve_curve_track(track, ReadView::Preview(self.lease))?
                {
                    let key = curve.gesture_keys()[index];
                    if self.tracks[0].apply(key, transform)? == key.current {
                        self.last = transform;
                        return Ok(guide);
                    }
                }
            }
            let result = if self.full_skew {
                doc.update_lease_curves(self.lease, |id, key, _| {
                    let index = self
                        .tracks
                        .binary_search_by_key(&id, |track| track.id)
                        .expect("leased track");
                    self.tracks[index].apply(key, transform)
                })
            } else if let Transform::ScaleTime { pivot, factor } = transform {
                doc.scale_multi_key_lease(self.lease, pivot, factor)
            } else {
                doc.update_multi_key_lease(
                    self.lease,
                    |id, key| {
                        let index = self
                            .tracks
                            .binary_search_by_key(&id, |track| track.id)
                            .expect("leased motion track");
                        self.tracks[index].apply(key, transform)
                    },
                    |track, _, tick| {
                        let delta = match transform {
                            Transform::Translate { ticks, .. } => ticks,
                            Transform::SkewTime { ticks, .. } => {
                                let i = self
                                    .tracks
                                    .binary_search_by_key(&track, |m| m.id)
                                    .expect("leased track");
                                scale_ticks(ticks, self.tracks[i].row_fraction)?
                            }
                            _ => 0,
                        };
                        offset_tick(tick, delta)
                    },
                )
            };
            if let Err(error) = result {
                snap.reset();
                if error == CoreError::CoincidentPreviewKeys {
                    return Ok(None);
                }
                return Err(error);
            }
            if !self.validate_preview_warp_dependents(doc)? {
                // Roll back the preview to the last valid transform when an interior Bézier
                // overshoot violates dependent clip source bounds or crossfade handle margins.
                let rollback = self.last;
                let _ = if self.full_skew {
                    doc.update_lease_curves(self.lease, |id, key, _| {
                        let index = self
                            .tracks
                            .binary_search_by_key(&id, |track| track.id)
                            .expect("leased track");
                        self.tracks[index].apply(key, rollback)
                    })
                } else if let Transform::ScaleTime { pivot, factor } = rollback {
                    doc.scale_multi_key_lease(self.lease, pivot, factor)
                } else {
                    doc.update_multi_key_lease(
                        self.lease,
                        |id, key| {
                            let index = self
                                .tracks
                                .binary_search_by_key(&id, |track| track.id)
                                .expect("leased motion track");
                            self.tracks[index].apply(key, rollback)
                        },
                        |track, _, tick| {
                            let delta = match rollback {
                                Transform::Translate { ticks, .. } => ticks,
                                Transform::SkewTime { ticks, .. } => {
                                    let i = self
                                        .tracks
                                        .binary_search_by_key(&track, |m| m.id)
                                        .expect("leased track");
                                    scale_ticks(ticks, self.tracks[i].row_fraction)?
                                }
                                _ => 0,
                            };
                            offset_tick(tick, delta)
                        },
                    )
                };
                snap.reset();
                return Ok(None);
            }
            self.last = transform;
        }
        Ok(guide)
    }

    fn validate_preview_warp_dependents(&self, doc: &TimelineDoc) -> Result<bool> {
        for motion in &self.tracks {
            if !validate_preview_warp_track(doc, self.lease, motion.id)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

pub(super) fn validate_preview_warp_track(
    doc: &TimelineDoc,
    lease: LeaseId,
    track: TrackId,
) -> Result<bool> {
    let mut dependents = doc.warp_dependents(track);
    let Some(first_clip) = dependents.next() else {
        return Ok(true);
    };
    let crate::model::preview::ResolvedCurveTrack::Preview(preview) =
        doc.resolve_curve_track(track, ReadView::Preview(lease))?
    else {
        return Ok(true);
    };
    let samples = preview.projected().samples();
    let default_value = doc.curve_track(track)?.default_value();
    for clip_id in core::iter::once(first_clip).chain(dependents) {
        let Some(clip) = doc.clip(clip_id) else {
            continue;
        };
        let Ok(clip_range) = clip.range() else {
            return Ok(false);
        };
        let mut min_local = Tick::ZERO;
        let mut max_local = clip.duration;
        if let Some(owner) = doc.clip_owner(clip_id)
            && let Ok(clip_track) = doc.clip_track(owner)
        {
            for &other_id in clip_track.clips() {
                if other_id == clip_id {
                    continue;
                }
                if doc.crossfade(owner, clip_id, other_id).is_some()
                    && let Some(other) = doc.clip(other_id)
                {
                    let Ok(other_range) = other.range() else {
                        return Ok(false);
                    };
                    if let Some(overlap) = clip_range.intersection(other_range) {
                        let Some(tail) = clip.duration.checked_add(overlap.duration()) else {
                            return Ok(false);
                        };
                        max_local = max_local.max(tail);
                    }
                }
                if doc.crossfade(owner, other_id, clip_id).is_some()
                    && let Some(other) = doc.clip(other_id)
                {
                    let Ok(other_range) = other.range() else {
                        return Ok(false);
                    };
                    if let Some(overlap) = other_range.intersection(clip_range) {
                        let Some(neg_overlap) = overlap.duration().0.checked_neg() else {
                            return Ok(false);
                        };
                        min_local = min_local.min(Tick(neg_overlap));
                    }
                }
            }
        }
        let Some(start) = clip.warp_phase_offset.checked_add(min_local) else {
            return Ok(false);
        };
        let Some(end) = clip.warp_phase_offset.checked_add(max_local) else {
            return Ok(false);
        };
        let Some(bounds) = samples.held_range_bounds(start.into(), end.into(), default_value)
        else {
            return Ok(false);
        };
        if clip.validate_precomputed_curve_bounds(bounds).is_err() {
            return Ok(false);
        }
    }
    Ok(true)
}

impl Transform {
    fn without_identity(self) -> Self {
        match self {
            Self::Translate {
                ticks: 0,
                value: 0.0,
            }
            | Self::Tangent {
                dt: 0.0, dv: 0.0, ..
            }
            | Self::ScaleTime { factor: 1.0, .. }
            | Self::ScaleValue { factor: 1.0, .. }
            | Self::SkewTime { ticks: 0, .. }
            | Self::SkewValue { value: 0.0, .. } => Self::Identity,
            _ => self,
        }
    }
}

#[derive(Debug)]
pub(super) struct PreparedCurveDrag {
    pub(super) action: CurveAction,
    pub(super) origin: Point,
    origin_tick: TickReal,
    origin_raw_val: Option<f64>,
    viewport: Viewport2D,
    graph: Option<Pane>,
    display_span: f64,
    focus_axis: ValueAxis,
    focus: TrackId,
    extremum_lock: Option<(f64, f64)>,
    track_extremum_locks: Vec<(TrackId, f64, f64)>,
    moving_keys: Vec<(TrackId, KeyId)>,
    ghost_sources: Vec<GhostKeySource>,
    tracks: Vec<CurveMotion>,
}

impl PreparedCurveDrag {
    pub fn new(
        start: &CurveStart<'_>,
        action: CurveAction,
        mut keys: Vec<(TrackId, KeyId)>,
        soft_selection: SoftSelectionConfig,
        selected_tracks: &[TrackId],
    ) -> Result<Self> {
        let CurveStart {
            origin,
            origin_tick,
            begin_viewport,
            geometry,
            focus,
        } = *start;
        keys.sort_unstable();
        keys.dedup();
        let viewport = begin_viewport;
        let graph = viewport
            .pane_y_ranges()
            .graph
            .filter(|&pane| in_pane(origin.1, pane));
        let origin_raw_val = graph.and_then(|(top, bottom)| {
            (!geometry.normalized()).then(|| {
                viewport.y_to_value_f64(
                    f64::from(origin.1),
                    f64::from(top),
                    f64::from(bottom - top),
                )
            })
        });
        let axis = |id| graph.map_or(ValueAxis::Raw, |_| geometry.axis(id, None));
        let focus_axis = axis(focus);
        let (min, max) = geometry.display_bounds();
        let display_span = max - min;
        let mut tracks = Vec::new();
        // Every cage handle operates on exactly the hard keys defining its bounds.
        let use_soft_selection =
            soft_selection.active() && matches!(action, CurveAction::Move { .. });
        let across =
            use_soft_selection && soft_selection.scope == SoftSelectionScope::AcrossSelectedTracks;
        let mut track_ids = keys.iter().map(|&(track, _)| track).collect::<Vec<_>>();
        let mut shared_anchors = Vec::new();
        if across {
            track_ids.extend(geometry.rows().filter_map(|(track, entry)| {
                (selected_tracks.contains(&track)
                    && editable(geometry.doc, track)
                    && matches!(entry.kind(), crate::model::TrackKind::Curve(_)))
                .then_some(track)
            }));
            for &(track, key) in &keys {
                shared_anchors.push(
                    super::geometry::key_tick(geometry.doc, track, key, ReadView::Committed)
                        .ok_or(CoreError::InvalidHandle("key"))?,
                );
            }
            shared_anchors.sort_unstable();
            shared_anchors.dedup();
        }
        track_ids.sort_unstable();
        track_ids.dedup();
        let mut moving_keys = Vec::with_capacity(keys.len());
        let collect_ghosts = !matches!(action, CurveAction::Tangent { .. });
        let mut ghost_sources = if collect_ghosts {
            Vec::with_capacity(keys.len().min(MAX_GHOST_KEYS))
        } else {
            Vec::new()
        };
        let mut soft_ghosts = Vec::new();
        let rows: Vec<_> =
            if graph.is_none() && matches!(action, CurveAction::Cage { skew: true, .. }) {
                geometry
                    .rows()
                    .enumerate()
                    .filter_map(|(index, (id, _))| {
                        keys.binary_search_by_key(&id, |&(track, _)| track)
                            .is_ok()
                            .then_some((id, index))
                    })
                    .collect()
            } else {
                Vec::new()
            };
        for id in track_ids {
            let start = keys.partition_point(|&(track, _)| track < id);
            let end = keys.partition_point(|&(track, _)| track <= id);
            let selected = &keys[start..end];
            let row_fraction = rows
                .iter()
                .find(|&&(track, _)| track == id)
                .zip(rows.first().zip(rows.last()))
                .map_or(1.0, |(&(_, row), (&(_, first), &(_, last)))| {
                    if first == last {
                        1.0
                    } else {
                        (row - first) as f64 / (last - first) as f64
                    }
                });
            if geometry.doc.curve_track(id).is_err() {
                moving_keys.extend_from_slice(selected);
                if collect_ghosts {
                    for &(_, key_id) in selected {
                        if ghost_sources.len() >= MAX_GHOST_KEYS {
                            break;
                        }
                        if let Some(tick) =
                            super::geometry::key_tick(geometry.doc, id, key_id, ReadView::Committed)
                        {
                            ghost_sources.push(GhostKeySource {
                                track_id: id,
                                key_id,
                                tick,
                                value: None,
                            });
                        }
                    }
                }
                tracks.push(CurveMotion {
                    id,
                    keys: selected
                        .iter()
                        .map(|&(_, id)| Member {
                            id,
                            previous: None,
                            weight: 1.0,
                        })
                        .collect(),
                    axis: ValueAxis::Raw,
                    row_fraction,
                    tangent: None,
                });
                continue;
            }
            let curve = geometry.doc.curve_track(id)?;
            let mut ordered: Vec<_> = selected
                .iter()
                .map(|&(_, key)| {
                    curve
                        .dense_index(key)
                        .map(|index| (index, key))
                        .ok_or(CoreError::InvalidHandle("curve key"))
                })
                .collect::<Result<_>>()?;
            ordered.sort_unstable();
            let mut previous = None;
            let mut members = ordered
                .iter()
                .map(|&(_, key)| {
                    let member = Member {
                        id: key,
                        previous,
                        weight: 1.0,
                    };
                    previous = curve.key(key);
                    member
                })
                .collect::<Vec<_>>();
            if use_soft_selection {
                let local_anchors = if across {
                    Vec::new()
                } else {
                    ordered
                        .iter()
                        .map(|&(index, _)| curve.times()[index])
                        .collect()
                };
                let anchors = if across {
                    &shared_anchors
                } else {
                    &local_anchors
                };
                members.reserve(curve.times().len() - members.len());
                let mut hard = ordered.iter().map(|&(index, _)| index).peekable();
                for (index, (&tick, &key)) in
                    curve.times().iter().zip(curve.dense_to_key()).enumerate()
                {
                    if hard.next_if_eq(&index).is_some() {
                        continue;
                    }
                    let weight = soft_selection.weight(tick, anchors);
                    if weight > 0.0 {
                        members.push(Member {
                            id: key,
                            previous: None,
                            weight,
                        });
                    }
                }
            }
            if members.is_empty() {
                continue;
            }
            let tangent = if matches!(action, CurveAction::Tangent { .. }) {
                let index = ordered[0].0;
                let key = curve
                    .key(ordered[0].1)
                    .ok_or(CoreError::InvalidHandle("tangent key"))?;
                let incoming = key.pre_value.unwrap_or(key.value);
                let at = |i| curve.dense_to_key().get(i).and_then(|&id| curve.key(id));
                Some(TangentSpans {
                    before: index
                        .checked_sub(1)
                        .and_then(at)
                        .map(|prev| (prev.tick.diff_i128(key.tick) as f64, prev.value - incoming)),
                    after: at(index + 1).map(|next| {
                        (
                            next.tick.diff_i128(key.tick) as f64,
                            next.pre_value.unwrap_or(next.value) - key.value,
                        )
                    }),
                })
            } else {
                None
            };
            members.sort_unstable_by_key(|member| member.id);
            moving_keys.extend(members.iter().map(|member| (id, member.id)));
            if collect_ghosts {
                for member in &members {
                    let Some(key) = curve.key(member.id) else {
                        continue;
                    };
                    let src = GhostKeySource {
                        track_id: id,
                        key_id: member.id,
                        tick: key.tick,
                        value: Some(key.value),
                    };
                    if member.weight >= 1.0 {
                        if ghost_sources.len() < MAX_GHOST_KEYS {
                            ghost_sources.push(src);
                        }
                    } else if soft_ghosts.len() < MAX_GHOST_KEYS {
                        soft_ghosts.push(src);
                    }
                }
            }
            tracks.push(CurveMotion {
                id,
                keys: members,
                axis: axis(id),
                row_fraction,
                tangent,
            });
        }
        let remaining = MAX_GHOST_KEYS.saturating_sub(ghost_sources.len());
        if remaining > 0 && !soft_ghosts.is_empty() {
            ghost_sources.extend(soft_ghosts.into_iter().take(remaining));
        }
        let mut track_extremum_locks = Vec::new();
        if graph.is_some() && geometry.normalized() {
            for (track_id, entry) in geometry.rows() {
                if matches!(entry.kind(), crate::model::TrackKind::Curve(_)) {
                    let (lo, hi) = axis(track_id).bounds(&viewport);
                    track_extremum_locks.push((track_id, lo, hi));
                }
            }
            track_extremum_locks.sort_unstable_by_key(|&(id, _, _)| id);
        }
        Ok(Self {
            action,
            origin,
            origin_tick,
            origin_raw_val,
            viewport,
            graph,
            display_span,
            focus_axis,
            focus,
            extremum_lock: graph.map(|_| focus_axis.bounds(&viewport)),
            track_extremum_locks,
            moving_keys,
            ghost_sources,
            tracks,
        })
    }
}

impl CurveMotion {
    fn apply(&self, key: PreviewKey, transform: Transform) -> Result<CurveKey> {
        let Ok(index) = self.keys.binary_search_by_key(&key.id, |member| member.id) else {
            return Ok(key.begin);
        };
        self.transform(key.begin, &self.keys[index], transform)
    }

    fn transform(
        &self,
        mut key: CurveKey,
        member: &Member,
        transform: Transform,
    ) -> Result<CurveKey> {
        match transform {
            Transform::Identity => {}
            Transform::Translate { ticks, value } => {
                let ticks = if member.weight < 1.0 {
                    scale_ticks(ticks, member.weight)?
                } else {
                    ticks
                };
                key.tick = offset_tick(key.tick, ticks)?;
                offset_value(&mut key, self.axis.raw_delta(value * member.weight));
            }
            Transform::Tangent {
                side,
                dt,
                dv,
                break_tangent,
            } => {
                edit_tangent(
                    &mut key,
                    side,
                    dt,
                    self.axis.raw_delta(dv),
                    self.tangent.unwrap_or_default(),
                    break_tangent,
                );
            }
            Transform::ScaleTime { pivot, factor } => {
                key = scale_curve_key(key, member.previous, pivot, factor)?;
            }
            Transform::ScaleValue { pivot, factor } => {
                let pivot = self.axis.raw(pivot);
                key.value = libm::fma(key.value - pivot, factor, pivot);
                key.pre_value = key
                    .pre_value
                    .map(|value| libm::fma(value - pivot, factor, pivot));
                key.tangent.in_dv *= factor;
                key.tangent.out_dv *= factor;
            }
            Transform::SkewTime { ticks, values } => {
                let (min, max) = values.unwrap_or((0.0, 0.0));
                let weight = if min < max && (max - min).is_finite() {
                    let w = (self.axis.display(key.value) - min) / (max - min);
                    if w.is_finite() { w } else { self.row_fraction }
                } else {
                    self.row_fraction
                };
                key.tick = offset_tick(key.tick, scale_ticks(ticks, weight)?)?;
                if min < max {
                    let span = self.axis.raw_delta(max - min);
                    if span.is_finite() && span.abs() > 0.0 {
                        let next_in =
                            libm::fma(ticks as f64, key.tangent.in_dv / span, key.tangent.in_dt);
                        if next_in.is_finite() {
                            key.tangent.in_dt = next_in.min(0.0);
                        }
                        let next_out =
                            libm::fma(ticks as f64, key.tangent.out_dv / span, key.tangent.out_dt);
                        if next_out.is_finite() {
                            key.tangent.out_dt = next_out.max(0.0);
                        }
                    }
                }
            }
            Transform::SkewValue { min, max, value } => {
                let span = max.diff_i128(min) as f64;
                let value = self.axis.raw_delta(value);
                if span > 0.0 {
                    let fraction = key.tick.diff_i128(min) as f64 / span;
                    offset_value(&mut key, value * fraction);
                    key.tangent.in_dv =
                        libm::fma(value, key.tangent.in_dt / span, key.tangent.in_dv);
                    key.tangent.out_dv =
                        libm::fma(value, key.tangent.out_dt / span, key.tangent.out_dv);
                }
            }
        }
        Ok(key)
    }
}

fn offset_tick(tick: Tick, delta: i128) -> Result<Tick> {
    i128::from(tick.0)
        .checked_add(delta)
        .and_then(|sum| i64::try_from(sum).ok())
        .map(Tick)
        .ok_or(CoreError::ArithmeticOverflow)
}

fn offset_value(key: &mut CurveKey, delta: f64) {
    if delta != 0.0 {
        key.value += delta;
        key.pre_value = key.pre_value.map(|value| value + delta);
    }
}

// A gesture tick offset fits in 65 bits, so its product with a binary64 significand
// fits in u128. Round the exact local product once, with ties away from zero.
fn scale_ticks(offset: i128, factor: f64) -> Result<i128> {
    if !factor.is_finite() {
        return Err(CoreError::NonFiniteOrOutOfDomain("gesture scale"));
    }
    let bits = factor.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1 << 52) - 1);
    let significand = if exp == 0 {
        fraction
    } else {
        fraction | (1 << 52)
    };
    let product = offset
        .unsigned_abs()
        .checked_mul(u128::from(significand))
        .ok_or(CoreError::ArithmeticOverflow)?;
    if product == 0 {
        return Ok(0);
    }
    let shift = exp.max(1) - 1075;
    let magnitude = if shift >= 0 {
        let shift = shift as u32;
        if shift > product.leading_zeros() {
            return Err(CoreError::ArithmeticOverflow);
        }
        product << shift
    } else {
        let right = shift.unsigned_abs();
        if right > 128 {
            0
        } else {
            product.checked_shr(right).unwrap_or(0) + ((product >> (right - 1)) & 1)
        }
    };
    let value = i128::try_from(magnitude).map_err(|_| CoreError::ArithmeticOverflow)?;
    Ok(if offset.is_negative() ^ factor.is_sign_negative() {
        -value
    } else {
        value
    })
}

fn edit_tangent(
    key: &mut CurveKey,
    side: HandleSide,
    dt: f64,
    dv: f64,
    spans: TangentSpans,
    break_tangent: bool,
) {
    let tangent = &mut key.tangent;
    let moved = dt != 0.0 || dv != 0.0;
    if break_tangent {
        tangent.tangent_mode = TangentMode::Free;
        tangent
            .flags
            .set(crate::curve::TangentFlags::MIRRORED_WEIGHT, false);
    } else if moved
        && matches!(
            tangent.tangent_mode,
            TangentMode::Auto | TangentMode::AutoClamped | TangentMode::Vector
        )
    {
        tangent.tangent_mode = TangentMode::Aligned;
        tangent
            .flags
            .set(crate::curve::TangentFlags::MIRRORED_WEIGHT, false);
    }
    let weighted = tangent.is_weighted();
    let mirrored = !break_tangent
        && tangent.tangent_mode == TangentMode::Aligned
        && tangent
            .flags
            .contains(crate::curve::TangentFlags::MIRRORED_WEIGHT);
    let (selected_t, selected_v, opposite_t, opposite_v, selected_span, opposite_span) = match side
    {
        HandleSide::In => (
            &mut tangent.in_dt,
            &mut tangent.in_dv,
            &mut tangent.out_dt,
            &mut tangent.out_dv,
            spans.before.map(|(t, _)| t.abs()),
            spans.after.map(|(t, _)| t.abs()),
        ),
        HandleSide::Out => (
            &mut tangent.out_dt,
            &mut tangent.out_dv,
            &mut tangent.in_dt,
            &mut tangent.in_dv,
            spans.after.map(|(t, _)| t.abs()),
            spans.before.map(|(t, _)| t.abs()),
        ),
    };
    let sign = if side == HandleSide::In { -1.0 } else { 1.0 };
    let ptr_t = sign * (sign * (*selected_t + dt)).max(0.0);
    let ptr_v = *selected_v + dv;
    if !weighted
        && matches!(
            tangent.tangent_mode,
            TangentMode::Aligned | TangentMode::Free
        )
    {
        let locked_t = selected_span.map_or(*selected_t, |span| sign * (span / 3.0));
        *selected_t = locked_t;
        if ptr_t != 0.0 && locked_t != 0.0 {
            let slope = ptr_v / ptr_t;
            let next_v = locked_t * slope;
            if next_v.is_finite() {
                *selected_v = next_v;
            }
        } else {
            *selected_v = ptr_v;
        }
    } else {
        *selected_t = ptr_t;
        *selected_v = ptr_v;
    }
    match tangent.tangent_mode {
        TangentMode::Aligned => {
            if mirrored {
                *opposite_t = if *selected_t == 0.0 {
                    0.0
                } else {
                    -*selected_t
                };
                *opposite_v = if *selected_v == 0.0 {
                    0.0
                } else {
                    -*selected_v
                };
            } else {
                if !weighted && let Some(opp_span) = opposite_span {
                    *opposite_t = -sign * (opp_span / 3.0);
                }
                if *selected_t != 0.0 {
                    if *selected_v == 0.0 {
                        *opposite_v = 0.0;
                    } else {
                        let primary = (*opposite_t / *selected_t) * *selected_v;
                        if primary.is_finite() {
                            *opposite_v = primary;
                        } else {
                            let reassociated = (*selected_v / *selected_t) * *opposite_t;
                            if reassociated.is_finite() {
                                *opposite_v = reassociated;
                            } else {
                                // Near-vertical tangent overflow: align vertically without NaN/Inf.
                                *opposite_t = 0.0;
                                *opposite_v = opposite_v.abs().copysign(-*selected_v);
                            }
                        }
                    }
                } else if *selected_v != 0.0 {
                    *opposite_t = 0.0;
                    *opposite_v = opposite_v.abs().copysign(-*selected_v);
                }
            }
        }
        TangentMode::Free | TangentMode::Auto | TangentMode::AutoClamped | TangentMode::Vector => {}
    }
}

/// Overlay-only `Alt+Drag` key duplication gesture. Leaves `TimelineDoc` and `PreviewWorkspace`
/// completely untouched until release, then emits one atomic `EditDelta` protecting all source keys.
#[derive(Debug)]
pub(super) struct DuplicateKeysDrag {
    pub origin: Point,
    origin_tick: TickReal,
    origin_raw_val: Option<f64>,
    viewport: Viewport2D,
    graph: Option<Pane>,
    display_span: f64,
    focus_axis: ValueAxis,
    track_axes: Vec<(TrackId, ValueAxis)>,
    pub focus: TrackId,
    anchor: Tick,
    value: Option<f64>,
    keys: Vec<(TrackId, KeyId)>,
    begin_sources: Vec<GhostKeySource>,
    current_ghosts: Vec<GhostKeySource>,
    pub delta_ticks: i128,
    pub delta_value: f64,
}

impl DuplicateKeysDrag {
    pub fn begin(
        start: &CurveStart<'_>,
        anchor: Tick,
        value: Option<f64>,
        keys: Vec<(TrackId, KeyId)>,
    ) -> Self {
        let CurveStart {
            origin,
            origin_tick,
            begin_viewport,
            geometry,
            focus,
        } = *start;
        let viewport = begin_viewport;
        let geometry = geometry.with_resolved_axis();
        let graph = viewport
            .pane_y_ranges()
            .graph
            .filter(|&pane| in_pane(origin.1, pane));
        let origin_raw_val = graph.and_then(|(top, bottom)| {
            (!geometry.normalized()).then(|| {
                viewport.y_to_value_f64(
                    f64::from(origin.1),
                    f64::from(top),
                    f64::from(bottom - top),
                )
            })
        });
        let focus_axis = graph.map_or(ValueAxis::Raw, |_| geometry.axis(focus, None));
        let (min, max) = geometry.display_bounds();
        let display_span = max - min;
        let mut track_axes = Vec::new();
        let mut begin_sources = Vec::with_capacity(keys.len().min(MAX_GHOST_KEYS));
        for &(track_id, key_id) in &keys {
            if graph.is_some()
                && geometry.doc.curve_track(track_id).is_ok()
                && let Err(pos) = track_axes.binary_search_by_key(&track_id, |&(t, _)| t)
            {
                track_axes.insert(pos, (track_id, geometry.axis(track_id, None)));
            }
            if begin_sources.len() >= MAX_GHOST_KEYS {
                continue;
            }
            if let Ok(curve) = geometry.doc.curve_track(track_id) {
                if let Some(k) = curve.key(key_id) {
                    begin_sources.push(GhostKeySource {
                        track_id,
                        key_id,
                        tick: k.tick,
                        value: Some(k.value),
                    });
                }
            } else if let Some(tick) =
                super::geometry::key_tick(geometry.doc, track_id, key_id, ReadView::Committed)
            {
                begin_sources.push(GhostKeySource {
                    track_id,
                    key_id,
                    tick,
                    value: None,
                });
            }
        }
        let current_ghosts = begin_sources.clone();
        Self {
            origin,
            origin_tick,
            origin_raw_val,
            viewport,
            graph,
            display_span,
            focus_axis,
            track_axes,
            focus,
            anchor,
            value,
            keys,
            begin_sources,
            current_ghosts,
            delta_ticks: 0,
            delta_value: 0.0,
        }
    }

    fn axis_for(&self, track: TrackId) -> ValueAxis {
        self.track_axes
            .binary_search_by_key(&track, |&(t, _)| t)
            .ok()
            .map_or(self.focus_axis, |i| self.track_axes[i].1)
    }

    pub fn current_ghosts(&self) -> &[GhostKeySource] {
        // Vertical-only (delta_ticks == 0) is a protected no-op, so hide duplicate ghosts.
        if self.delta_ticks != 0 {
            &self.current_ghosts
        } else {
            &[]
        }
    }

    pub fn feedback(&self) -> DragFeedbackKind {
        DragFeedbackKind::MoveKeys {
            delta_ticks: self.delta_ticks,
            delta_value: self
                .graph
                .and(self.value)
                .map(|_| self.focus_axis.raw_delta(self.delta_value)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        doc: &TimelineDoc,
        current_viewport: &Viewport2D,
        pointer: Point,
        snap: &mut SnapEngine,
        config: &SnapConfig,
        playhead: TickReal,
        profile: InteractionProfile,
        overrides: &super::snap::SnapOverrides,
        modifiers: Modifiers,
        visibility: &VisibilityQuery<'_>,
    ) -> Result<Option<SnapGuide>> {
        let policy = profile.policy(config, overrides);
        let scale = profile.drag_scale(modifiers);
        let mut drag_x = world_drag_x(
            &self.viewport,
            current_viewport,
            self.origin.0,
            self.origin_tick,
            pointer.0,
            scale,
        )?;
        let mut dy = self.graph.map_or(0.0, |(top, bottom)| {
            if let Some(origin_val) = self.origin_raw_val
                && (current_viewport.value_min.to_bits() != self.viewport.value_min.to_bits()
                    || current_viewport.value_max.to_bits() != self.viewport.value_max.to_bits())
            {
                let (cur_top, cur_bottom) = current_viewport
                    .pane_y_ranges()
                    .graph
                    .unwrap_or((top, bottom));
                let cur_val = current_viewport.y_to_value_f64(
                    f64::from(pointer.1),
                    f64::from(cur_top),
                    f64::from(cur_bottom - cur_top),
                );
                (cur_val - origin_val) * scale
            } else {
                let dy_px = (f64::from(self.origin.1) - f64::from(pointer.1)) * scale;
                (dy_px / (f64::from(bottom) - f64::from(top))) * self.display_span
            }
        });
        if self.graph.is_some() && profile.shift_axis_lock && modifiers.shift {
            if (pointer.0 - self.origin.0).abs() >= (pointer.1 - self.origin.1).abs() {
                dy = 0.0;
            } else {
                drag_x = WorldDragX::ZERO;
            }
        }
        let mut guide = None;
        let ticks = if drag_x.is_zero() {
            snap.release_time();
            0
        } else {
            let candidate = drag_x.shift(self.anchor.into());
            let result = snap.snap_time_with_policy_and_filter(
                config,
                candidate,
                SnapContext {
                    doc,
                    viewport: current_viewport,
                    read_view: ReadView::Committed,
                    playhead,
                    exclusions: SnapExclusions {
                        keys: &self.keys,
                        ..Default::default()
                    },
                },
                &policy,
                SnapScope {
                    tracks: profile.snap_scope.into(),
                    ..Default::default()
                },
                Some(visibility),
                |_| true,
            );
            guide = result.guide;
            if result.guide.is_some() {
                result.tick.diff_i128(self.anchor)
            } else {
                rounded_delta(candidate, self.anchor.into())
            }
        };
        let display_delta = if let Some(raw) = self.value.filter(|_| dy != 0.0) {
            let desired = self.focus_axis.display(raw) + dy;
            let desired_raw = self.focus_axis.raw(desired);
            let pixels = self
                .graph
                .map_or(0.0, |(top, bottom)| f64::from(bottom) - f64::from(top));
            let raw_span = self.focus_axis.raw_delta(self.display_span);
            if config.enabled_value {
                self.focus_axis.display(
                    snap.snap_value_for_unit(
                        config,
                        &policy,
                        doc.track(self.focus)
                            .ok_or(CoreError::InvalidHandle("track"))?
                            .properties()
                            .unit,
                        desired_raw,
                        pixels / raw_span,
                    ),
                ) - self.focus_axis.display(raw)
            } else {
                snap.release_value();
                dy
            }
        } else {
            snap.release_value();
            0.0
        };
        self.delta_ticks = ticks;
        self.delta_value = display_delta;
        let track_axes = &self.track_axes;
        let focus_axis = self.focus_axis;
        for (dst, src) in self.current_ghosts.iter_mut().zip(&self.begin_sources) {
            dst.tick = offset_tick(src.tick, ticks).unwrap_or(src.tick);
            let axis = track_axes
                .binary_search_by_key(&src.track_id, |&(t, _)| t)
                .ok()
                .map_or(focus_axis, |i| track_axes[i].1);
            let raw_dv = axis.raw_delta(display_delta);
            dst.value = src.value.map(|v| v + raw_dv);
        }
        Ok(guide)
    }

    pub fn plan_delta(
        &self,
        doc: &TimelineDoc,
        collision_policy: KeyCollisionPolicy,
    ) -> Result<Option<crate::transaction::EditDelta>> {
        if self.delta_ticks == 0 {
            return Ok(None);
        }
        let selection = super::SelectionSet {
            keys: self.keys.clone(),
            ..Default::default()
        };
        Ok(super::ops::plan_duplicate_keys_with_track_offsets(
            doc,
            &selection,
            self.delta_ticks,
            |track| self.axis_for(track).raw_delta(self.delta_value),
            collision_policy,
        )?
        .into_inner())
    }

    pub fn finish(
        self,
        doc: &TimelineDoc,
        collision_policy: KeyCollisionPolicy,
    ) -> Result<Option<crate::transaction::EditDelta>> {
        self.plan_delta(doc, collision_policy)
    }
}
