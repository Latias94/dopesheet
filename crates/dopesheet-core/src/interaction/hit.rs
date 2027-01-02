//! Allocation-free hit-testing with a consistent priority across panes.

use crate::curve::{Interpolation, monotone_span_handles};
use crate::error::{CoreError, Result};
use crate::eval::EvalCursor;
use crate::id::{ClipId, KeyId, MarkerId, TrackId};
use crate::model::preview::{ReadView, ResolvedCurveTrack};
use crate::model::{ClipTimeWarp, TimelineDoc, TrackFlags, TrackKind};
use crate::time::{Tick, TickRange, TickReal};
use crate::view::{QuatGraphMode, RetimeCageBounds, ViewOverlayInput, Viewport2D};

use super::geometry::{
    Geometry, KeyPoint, Pane, Point, ValueAxis, in_pane, project_y, quat_graph_key_values,
    quat_graph_normalization_bounds, tick_bounds,
};
use super::spatial::{
    EDGE_MARGIN_PX, GraphSpatialIndex, SpatialCacheKey, SpatialKeyEntry, SpatialSegmentEntry,
};

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct HitRadii {
    pub key_px: f32,
    pub handle_px: f32,
    pub clip_edge_px: f32,
    pub playhead_px: f32,
    pub marker_px: f32,
    pub cage_handle_px: f32,
}

impl Default for HitRadii {
    fn default() -> Self {
        Self {
            key_px: 7.0,
            handle_px: 7.0,
            clip_edge_px: 5.0,
            playhead_px: 7.0,
            marker_px: 5.0,
            cage_handle_px: 6.0,
        }
    }
}

impl HitRadii {
    /// Scales all hit radii uniformly by a positive finite factor (e.g. `2.0` for 2x text/touch).
    pub fn scaled(self, factor: f32) -> Result<Self> {
        if !factor.is_finite() || factor <= 0.0 {
            return Err(CoreError::NonFiniteOrOutOfDomain("HitRadii::scaled"));
        }
        let next = Self {
            key_px: self.key_px * factor,
            handle_px: self.handle_px * factor,
            clip_edge_px: self.clip_edge_px * factor,
            playhead_px: self.playhead_px * factor,
            marker_px: self.marker_px * factor,
            cage_handle_px: self.cage_handle_px * factor,
        };
        if ![
            next.key_px,
            next.handle_px,
            next.clip_edge_px,
            next.playhead_px,
            next.marker_px,
            next.cage_handle_px,
        ]
        .into_iter()
        .all(|r| r.is_finite() && r >= 0.0)
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("HitRadii::scaled"));
        }
        Ok(next)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum HandleSide {
    In,
    Out,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipEdge {
    Start,
    End,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MarkerEdge {
    Start,
    End,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LoopEdge {
    Start,
    End,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CageHandle {
    Left,
    Right,
    Top,
    Bottom,
    Move,
}

/// Identifies the closest key and the other keys in its track at the same logical pixel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeyHit {
    pub primary: KeyId,
    pub tick: Tick,
    pub companion_count: usize,
    pixel: (i64, Option<i64>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HitTarget {
    Playhead,
    RetimeCageHandle(CageHandle),
    TangentHandle {
        track: TrackId,
        key: KeyId,
        side: HandleSide,
    },
    Key {
        track: TrackId,
        keys: KeyHit,
    },
    /// Authored, provably shape-preserving cubic Bézier curve span in the Graph Editor.
    CurveSegment {
        track: TrackId,
        left_key: KeyId,
        right_key: KeyId,
        tick: Tick,
        value: f64,
        stamp: crate::PublicationStamp,
    },
    SummaryKey {
        group_track: TrackId,
        tick: Tick,
    },
    ClipFadeHandle {
        track: TrackId,
        clip: ClipId,
        side: crate::nle::FadeSide,
    },
    /// Authored `TimeWarp` curve knot rendered on top of a clip when `show_clip_warp_overlay` is enabled.
    ClipWarpKey {
        track: TrackId,
        clip: ClipId,
        warp_track: TrackId,
        key: KeyId,
        tick: Tick,
    },
    ClipEdge {
        track: TrackId,
        clip: ClipId,
        edge: ClipEdge,
    },
    ClipBody {
        track: TrackId,
        clip: ClipId,
    },
    LoopRangeEdge {
        edge: LoopEdge,
    },
    LoopRangeBody,
    WorkRangeEdge {
        edge: LoopEdge,
    },
    WorkRangeBody,
    MarkerEdge {
        track: TrackId,
        marker: MarkerId,
        edge: MarkerEdge,
    },
    Marker {
        track: TrackId,
        marker: MarkerId,
    },
    TrackRow {
        track: TrackId,
    },
    Ruler,
    Empty,
}

/// The session keeps insertion order for primary selection and a separate track index for hits.
#[derive(Debug, Default)]
pub(super) struct GroupedKeys {
    pub version: u64,
    pub keys: alloc::vec::Vec<(TrackId, KeyId)>,
}
fn for_track(keys: &[(TrackId, KeyId)], track: TrackId) -> &[(TrackId, KeyId)] {
    let first = keys.partition_point(|p| p.0 < track);
    &keys[first..keys.partition_point(|p| p.0 <= track)]
}

/// Borrows the same viewport, overlays, and read view supplied to rendering.
/// Standalone unsorted selections are indexed once on construction. Session
/// queries share a reusable index. Repeated hits never allocate.
#[derive(Clone, Debug)]
pub struct HitTest<'a> {
    doc: &'a TimelineDoc,
    viewport: &'a Viewport2D,
    view: ReadView,
    overlay: ViewOverlayInput<'a>,
    pub radii: HitRadii,
    pub(super) rows: Option<&'a core::cell::RefCell<crate::view::PaneRows>>,
    pub(super) sticky: Option<&'a core::cell::RefCell<crate::view::StickyRowLayout>>,
    pub(super) ruler_markers:
        Option<&'a core::cell::RefCell<alloc::vec::Vec<crate::view::summary::RulerMarkerLayout>>>,
    grouped: Option<&'a core::cell::RefCell<GroupedKeys>>,
    sorted: Option<alloc::vec::Vec<(TrackId, KeyId)>>,
    pub(super) spatial: Option<&'a core::cell::RefCell<GraphSpatialIndex>>,
    pub(super) spatial_cache_key: Option<SpatialCacheKey>,
    pub playhead_hit_mode: super::PlayheadHitMode,
}

impl<'a> HitTest<'a> {
    pub fn new(
        doc: &'a TimelineDoc,
        viewport: &'a Viewport2D,
        view: ReadView,
        overlay: ViewOverlayInput<'a>,
    ) -> Self {
        Self::with_index(doc, viewport, view, &overlay, None)
    }
    pub(super) fn with_index(
        doc: &'a TimelineDoc,
        viewport: &'a Viewport2D,
        view: ReadView,
        overlay: &ViewOverlayInput<'a>,
        grouped: Option<&'a core::cell::RefCell<GroupedKeys>>,
    ) -> Self {
        let sorted = (grouped.is_none() && !overlay.selected_keys.is_sorted()).then(|| {
            let mut keys = overlay.selected_keys.to_vec();
            keys.sort_unstable();
            keys
        });
        Self {
            doc,
            viewport,
            view,
            overlay: *overlay,
            radii: HitRadii::default(),
            rows: None,
            sticky: None,
            ruler_markers: None,
            grouped,
            sorted,
            spatial: None,
            spatial_cache_key: None,
            playhead_hit_mode: super::PlayheadHitMode::default(),
        }
    }

    pub fn hit_test(&self, pointer_px: Point) -> HitTarget {
        self.hit_test_impl(pointer_px, true)
    }

    /// Reference brute-force hit-test bypassing [`GraphSpatialIndex`], for parity verification.
    pub fn hit_test_brute_force(&self, pointer_px: Point) -> HitTarget {
        self.hit_test_impl(pointer_px, false)
    }

    fn hit_test_impl(&self, pointer_px: Point, use_spatial: bool) -> HitTarget {
        let (x, y) = pointer_px;
        if self.viewport.validate().is_err()
            || !(0.0..self.viewport.canvas_px.0).contains(&x)
            || !(0.0..self.viewport.canvas_px.1).contains(&y)
        {
            return HitTarget::Empty;
        }
        let effective_ruler_h = self.viewport.effective_ruler_height_px();
        if y < self.viewport.layout.loop_bar_height_px()
            && let Some(ribbon_hit) = self.ruler_range_hit(pointer_px)
        {
            return ribbon_hit;
        }
        let playhead_x = self.viewport.tick_to_x_f64(self.overlay.playhead);
        if (self.playhead_hit_mode == super::PlayheadHitMode::GlobalPriority
            || y < effective_ruler_h)
            && within((f64::from(x) - playhead_x).abs(), self.radii.playhead_px)
        {
            return HitTarget::Playhead;
        }
        let panes = self.viewport.pane_y_ranges();
        let grouped = self.grouped.map(core::cell::RefCell::borrow);
        let keys = grouped
            .as_ref()
            .map(|cache| cache.keys.as_slice())
            .or(self.sorted.as_deref())
            .unwrap_or(self.overlay.selected_keys);
        if let Some(bounds) = self.overlay.retime_cage
            && let Some(handle) = self.cage_handle(pointer_px, bounds, keys)
        {
            return HitTarget::RetimeCageHandle(handle);
        }
        if let Some(pane) = panes.graph.filter(|&pane| in_pane(y, pane)) {
            return self
                .graph_tangent(pointer_px, pane, keys)
                .or_else(|| self.graph_key(pointer_px, pane, use_spatial))
                .or_else(|| self.graph_curve_segment(pointer_px, pane, use_spatial))
                .unwrap_or(HitTarget::Empty);
        }
        if let Some(pane) = panes.dopesheet.filter(|&pane| in_pane(y, pane)) {
            return self.row_hit(pointer_px, pane);
        }
        if y < effective_ruler_h {
            if let Some(ribbon_hit) = self
                .ruler_range_hit(pointer_px)
                .or_else(|| self.ruler_pinned_marker_hit(pointer_px))
            {
                return ribbon_hit;
            }
            HitTarget::Ruler
        } else {
            HitTarget::Empty
        }
    }

    /// Prioritizes edges over bodies across overlapping Loop & Work ranges:
    /// `LoopRangeEdge` -> `WorkRangeEdge` -> `LoopRangeBody` -> `WorkRangeBody`.
    fn ruler_range_hit(&self, pointer_px: Point) -> Option<HitTarget> {
        let loop_hit = self.ruler_loop_hit(pointer_px);
        if matches!(loop_hit, Some(HitTarget::LoopRangeEdge { .. })) {
            return loop_hit;
        }
        let work_hit = self.ruler_work_range_hit(pointer_px);
        if matches!(work_hit, Some(HitTarget::WorkRangeEdge { .. })) {
            return work_hit;
        }
        loop_hit.or(work_hit)
    }

    fn ruler_loop_hit(&self, (x, y): Point) -> Option<HitTarget> {
        let range = self
            .overlay
            .loop_selection
            .or(self.overlay.loop_range)
            .filter(|r| !r.is_empty())?;
        self.ruler_range_ribbon_hit((x, y), range, |edge| {
            edge.map_or(HitTarget::LoopRangeBody, |edge| HitTarget::LoopRangeEdge {
                edge,
            })
        })
    }

    fn ruler_work_range_hit(&self, (x, y): Point) -> Option<HitTarget> {
        let range = self.overlay.work_range.filter(|r| !r.is_empty())?;
        self.ruler_range_ribbon_hit((x, y), range, |edge| {
            edge.map_or(HitTarget::WorkRangeBody, |edge| HitTarget::WorkRangeEdge {
                edge,
            })
        })
    }

    fn ruler_range_ribbon_hit(
        &self,
        (x, y): Point,
        range: TickRange,
        build: impl FnOnce(Option<LoopEdge>) -> HitTarget,
    ) -> Option<HitTarget> {
        let loop_h = self.viewport.layout.loop_bar_height_px();
        // Loop and work range handles and bodies occupy the top ribbon of the ruler so the lower
        // band remains an unobstructed playhead scrub lane.
        if loop_h <= 0.0 || y >= loop_h {
            return None;
        }
        let x = f64::from(x);
        let left = self.viewport.tick_to_x_f64(range.start().into());
        let right = self.viewport.tick_to_x_f64(range.end().into());
        let width = (right - left).max(0.0);
        let effective_edge = f64::from(self.radii.clip_edge_px).min(width * 0.25);
        let start_dist = (left - x).abs();
        let end_dist = (right - x).abs();
        let hit_start = within(start_dist, effective_edge as f32);
        let hit_end = within(end_dist, effective_edge as f32);
        match (hit_start, hit_end) {
            (true, true) => Some(build(Some(if start_dist <= end_dist {
                LoopEdge::Start
            } else {
                LoopEdge::End
            }))),
            (true, false) => Some(build(Some(LoopEdge::Start))),
            (false, true) => Some(build(Some(LoopEdge::End))),
            (false, false) => (left..=right).contains(&x).then(|| build(None)),
        }
    }

    fn is_track_effectively_hidden(&self, track: TrackId) -> bool {
        if let Some(cache) = self.rows {
            return cache
                .borrow()
                .topology
                .get(track)
                .is_none_or(|node| node.effective_hidden);
        }
        core::iter::once(track)
            .chain(self.doc.ancestors_of(track))
            .any(|id| {
                self.doc
                    .track(id)
                    .is_none_or(|e| e.properties().flags.contains(TrackFlags::HIDDEN))
            })
    }

    /// Hit-tests `TrackFlags::RULER_PINNED` marker tracks inside the dedicated ruler section
    /// ribbon `[loop_h, loop_h + section_h)`, matching `view::summary::project_ruler_markers`
    /// lane assignment and vertical band layout bit-for-bit.
    fn ruler_pinned_marker_hit(&self, (x, y): Point) -> Option<HitTarget> {
        let loop_h = self.viewport.layout.loop_bar_height_px();
        let ruler_h = self.viewport.layout.ruler_height_px;
        if y < loop_h || y >= ruler_h {
            return None;
        }
        let window = self.viewport.time_axis().ok()?;
        let reflow = self.overlay.live_reflow_markers;
        let check_pinned = |track: TrackId| -> bool {
            !self.is_track_effectively_hidden(track)
                && self.doc.track(track).is_some_and(|e| {
                    matches!(e.kind(), TrackKind::Marker(_))
                        && e.properties().flags.contains(TrackFlags::RULER_PINNED)
                })
        };

        let mut local_scratch = alloc::vec::Vec::new();
        let mut borrowed_scratch = self.ruler_markers.and_then(|c| c.try_borrow_mut().ok());
        let items: &mut alloc::vec::Vec<crate::view::summary::RulerMarkerLayout> =
            if let Some(guard) = borrowed_scratch.as_deref_mut() {
                guard.clear();
                guard
            } else {
                &mut local_scratch
            };

        let mut has_pinned = false;
        let mut collect_track = |track: TrackId| {
            has_pinned = true;
            let Ok(markers) = self.doc.resolve_marker_track(track, self.view) else {
                return;
            };
            if reflow.is_empty() {
                let min_tick = window.min.floor_tick();
                let first = markers.max_end().partition_point(|&end| end < min_tick);
                for &id in &markers.markers()[first..] {
                    let Some(marker) = self.doc.resolve_marker(id, self.view) else {
                        continue;
                    };
                    if TickReal::from_tick(marker.range.start()) > window.max {
                        break;
                    }
                    let Some((x0, x1)) = window.range_x(marker.range) else {
                        continue;
                    };
                    items.push(crate::view::summary::RulerMarkerLayout {
                        track_id: track,
                        marker_id: marker.id,
                        range: marker.range,
                        x0,
                        x1,
                        lane: 0,
                    });
                }
            } else {
                for &id in markers.markers() {
                    let Some(marker) = self.doc.resolve_marker(id, self.view) else {
                        continue;
                    };
                    let range = reflow
                        .iter()
                        .find_map(|&(mid, r)| (mid == id).then_some(r))
                        .unwrap_or(marker.range);
                    let Some((x0, x1)) = window.range_x(range) else {
                        continue;
                    };
                    items.push(crate::view::summary::RulerMarkerLayout {
                        track_id: track,
                        marker_id: marker.id,
                        range,
                        x0,
                        x1,
                        lane: 0,
                    });
                }
            }
        };

        if let Some(cache) = self.rows {
            let rows = cache.borrow();
            for node in rows.topology.nodes() {
                if !node.effective_hidden
                    && self.doc.track(node.track).is_some_and(|e| {
                        matches!(e.kind(), TrackKind::Marker(_))
                            && e.properties().flags.contains(TrackFlags::RULER_PINNED)
                    })
                {
                    collect_track(node.track);
                }
            }
        } else {
            for row in crate::view::TrackVisibility::default().rows(self.doc) {
                if check_pinned(row.id) {
                    collect_track(row.id);
                }
            }
        }

        let section_h = self
            .viewport
            .layout
            .section_bar_height_px(has_pinned)
            .min((ruler_h - loop_h).max(0.0));
        if section_h <= 0.0 || y >= loop_h + section_h || items.is_empty() {
            return None;
        }
        let total_lanes = crate::view::summary::assign_ruler_marker_lanes(
            items,
            |m| (m.range.start(), m.range.end(), m.track_id, m.marker_id),
            |m| (m.x0, m.x1),
            |m, lane| m.lane = lane,
        );
        let ribbon_top = f64::from(loop_h);
        let ribbon_bottom = f64::from(loop_h + section_h);
        let xf = f64::from(x);
        let yf = f64::from(y);
        let geometry = self.geometry();
        let mut best_point: Option<(f64, HitTarget)> = None;
        let mut best_edge: Option<(f64, bool, f64, f64, HitTarget)> = None;
        let mut best_protected: Option<(f64, f64, HitTarget)> = None;
        let mut best_body: Option<(f64, HitTarget)> = None;

        for rm in items.iter() {
            let (y0, y1) = crate::view::summary::ruler_marker_lane_band(
                rm.lane,
                total_lanes,
                ribbon_top,
                ribbon_bottom,
            );
            if yf < y0 || yf >= y1 {
                continue;
            }
            self.consider_marker_hit(
                geometry,
                rm.track_id,
                rm.marker_id,
                rm.range,
                xf,
                0.0,
                &mut best_point,
                &mut best_edge,
                &mut best_protected,
                &mut best_body,
            );
        }

        if let Some((_, target)) = best_point {
            return Some(target);
        }
        if let Some((e_left, e_right, target)) = best_edge.map(|(_, _, l, r, t)| (l, r, t)) {
            if let Some((b_left, b_right, b_target)) = best_protected {
                let overlaps = e_left < b_right && b_left < e_right;
                if !overlaps {
                    return Some(b_target);
                }
            }
            return Some(target);
        }
        best_protected
            .map(|(_, _, t)| t)
            .or_else(|| best_body.map(|(_, t)| t))
    }

    /// Visits the primary key first, followed by every companion in the stack.
    pub fn visit_key_stack(&self, track: TrackId, hit: KeyHit, mut visit: impl FnMut(KeyId)) {
        visit(hit.primary);
        if hit.companion_count != 0 {
            self.companions(track, hit).for_each(&mut visit);
        }
    }

    /// Writes as much of the stack as fits and returns the number written.
    pub fn write_key_stack(&self, track: TrackId, hit: KeyHit, out: &mut [KeyId]) -> usize {
        let Some((first, rest)) = out.split_first_mut() else {
            return 0;
        };
        *first = hit.primary;
        1 + self
            .companions(track, hit)
            .zip(rest)
            .map(|(key, slot)| *slot = key)
            .count()
    }

    fn geometry(&self) -> Geometry<'a> {
        Geometry::new(
            self.doc,
            self.viewport,
            self.view,
            crate::view::TrackVisibility {
                raw: self.overlay.track_visibility(),
                cache: self.rows,
            },
        )
        .with_pinned_rows(self.overlay.pinned_rows, self.sticky)
    }

    fn companions(&self, track: TrackId, hit: KeyHit) -> impl Iterator<Item = KeyId> + 'a {
        let geometry = self.geometry().with_resolved_axis();
        let graph = hit.pixel.1.and(self.viewport.pane_y_ranges().graph);
        let is_quat = self
            .doc
            .track(track)
            .is_some_and(|e| matches!(e.kind(), TrackKind::Quat(_)));
        let curve_axis = graph.filter(|_| !is_quat).map(|_| {
            geometry.axis(
                track,
                self.overlay
                    .track_extremum_lock(track)
                    .or(self.overlay.extremum_lock),
            )
        });
        let quat_axes = graph
            .filter(|_| is_quat)
            .map(|_| self.quat_series_axes(geometry, track));
        let (min, max) = tick_bounds(
            self.viewport,
            hit.pixel.0 as f64 - 0.5,
            hit.pixel.0 as f64 + 0.5,
        );
        let doc = self.doc;
        let view = self.view;
        let quat_mode = self.viewport.quat_graph_mode;
        self.doc
            .track(track)
            .into_iter()
            .flat_map(move |entry| {
                let keys = if graph.is_some() {
                    geometry.graph_keys(track, entry)
                } else {
                    geometry.keys(track, entry)
                };
                keys.within(min, max)
            })
            .filter_map(move |key| {
                if key.id == hit.primary {
                    return None;
                }
                let x = pixel(geometry.x(key.tick));
                if x != hit.pixel.0 {
                    return None;
                }
                if let Some(pane) = graph {
                    if let Some(axes) = quat_axes {
                        let Ok(qt) = doc.resolve_quat_track(track, view) else {
                            return None;
                        };
                        let dense_idx = qt.dense_index(key.id)?;
                        let mut cursor = EvalCursor::new();
                        let Ok((vals, count)) = quat_graph_key_values(
                            doc,
                            qt,
                            track,
                            view,
                            quat_mode,
                            dense_idx,
                            &mut cursor,
                        ) else {
                            return None;
                        };
                        let matched = (0..count).any(|s| {
                            Some(pixel(geometry.y(vals[s], axes[s], pane))) == hit.pixel.1
                        });
                        return matched.then_some(key.id);
                    }
                    let y = curve_axis
                        .zip(key.value)
                        .map(|(axis, value)| pixel(geometry.y(value, axis, pane)));
                    (y == hit.pixel.1).then_some(key.id)
                } else {
                    hit.pixel.1.is_none().then_some(key.id)
                }
            })
    }

    fn quat_series_axes(&self, geometry: Geometry<'a>, track: TrackId) -> [ValueAxis; 4] {
        if !geometry.normalized() {
            return [ValueAxis::Raw; 4];
        }
        if let Some((min, max)) = self
            .overlay
            .track_extremum_lock(track)
            .or(self.overlay.extremum_lock)
        {
            return [ValueAxis::Normalized { min, max }; 4];
        }
        let min_t = self.viewport.time_min;
        let Ok(max_t) = self.viewport.time_max() else {
            return [ValueAxis::Raw; 4];
        };
        let mode = self.viewport.quat_graph_mode;
        let count = match mode {
            QuatGraphMode::ComponentsXyzw => 4,
            QuatGraphMode::AngularVelocityDeg | QuatGraphMode::AngularVelocityRad => 1,
        };
        let mut axes = [ValueAxis::Raw; 4];
        for (s, slot) in axes.iter_mut().enumerate().take(count) {
            if let Ok([min, max]) =
                quat_graph_normalization_bounds(self.doc, track, self.view, mode, min_t, max_t, s)
            {
                *slot = ValueAxis::Normalized { min, max };
            }
        }
        axes
    }

    fn key_target(&self, track: TrackId, key: KeyPoint, x: f64, y: Option<f64>) -> HitTarget {
        let mut hit = KeyHit {
            primary: key.id,
            tick: key.tick,
            companion_count: 0,
            pixel: (pixel(x), y.map(pixel)),
        };
        hit.companion_count = self.companions(track, hit).count();
        HitTarget::Key { track, keys: hit }
    }

    fn row_hit(&self, pointer: Point, pane: Pane) -> HitTarget {
        let y = f64::from(pointer.1);
        let geometry = self.geometry();
        let hit = if let Some(cache) = self.rows {
            let rows = cache.borrow();
            let axis = rows.expanded.for_pane(self.viewport, pane);
            if self.overlay.pinned_rows.is_empty() {
                axis.row_at_canvas_y(pointer.1, rows.expanded.rows().len())
                    .and_then(|i| {
                        let id = rows.expanded.rows()[i];
                        Some((id, self.doc.track(id)?, axis.screen_bounds(i)))
                    })
            } else {
                let total = rows.expanded.rows().len();
                let mut local_sticky = None;
                let sticky = if let Some(cell) = self.sticky
                    && let Ok(mut guard) = cell.try_borrow_mut()
                {
                    guard.prepare_indexed(&rows.expanded, axis, self.overlay.pinned_rows);
                    drop(guard);
                    Some(cell.borrow())
                } else {
                    let mut owned = crate::view::StickyRowLayout::default();
                    owned.prepare_indexed(&rows.expanded, axis, self.overlay.pinned_rows);
                    local_sticky = Some(owned);
                    None
                };
                let layout = sticky
                    .as_deref()
                    .or(local_sticky.as_ref())
                    .expect("initialized sticky layout");
                layout
                    .row_at_canvas_y(axis, total, pointer.1)
                    .and_then(|(i, _)| {
                        let id = rows.expanded.rows()[i];
                        Some((
                            id,
                            self.doc.track(id)?,
                            layout.screen_bounds_for_row(axis, i),
                        ))
                    })
            }
        } else {
            geometry
                .sheet_rows(pane)
                .find(|&(_, _, b)| y >= b.clip_top && y < b.clip_bottom)
                .map(|(id, entry, b)| (id, entry, (b.top, b.bottom)))
        };
        let Some((track, entry, (top, bottom))) = hit else {
            return HitTarget::Empty;
        };
        let x = f64::from(pointer.0);
        let center_dy = y - crate::view::RowAxis::screen_center((top, bottom));
        let radius = f64::from(self.radii.key_px);
        let (min, max) = tick_bounds(self.viewport, x - radius, x + radius);
        let distance = |tick| square_distance(geometry.x(tick) - x, center_dy);
        let key_hit = || {
            geometry
                .keys(track, entry)
                .within(min, max)
                .filter(|key| in_radius(distance(key.tick), self.radii.key_px))
                .min_by(|a, b| {
                    distance(a.tick)
                        .total_cmp(&distance(b.tick))
                        .then_with(|| a.id.cmp(&b.id))
                })
                .map(|key| self.key_target(track, key, geometry.x(key.tick), None))
        };
        let target = match entry.kind() {
            TrackKind::Group => self.summary_key(track, min, max, distance),
            TrackKind::Clip(_) => self
                .doc
                .resolve_clip_track(track, self.view)
                .ok()
                .and_then(|clips| self.clip_hit(track, clips, x, y, top, bottom)),
            TrackKind::Marker(_) => self
                .doc
                .resolve_marker_track(track, self.view)
                .ok()
                .and_then(|markers| self.marker_hit(track, markers, x, center_dy)),
            _ => key_hit(),
        };
        target.unwrap_or(HitTarget::TrackRow { track })
    }

    fn summary_key(
        &self,
        group_track: TrackId,
        min: Tick,
        max: Tick,
        distance: impl Fn(Tick) -> f64,
    ) -> Option<HitTarget> {
        let geometry = self.geometry();
        let tick = geometry
            .visibility
            .summary_rows(self.doc, group_track)
            .flat_map(|row| geometry.keys(row.id, row.entry).within(min, max))
            .map(|key| key.tick)
            .filter(|&tick| in_radius(distance(tick), self.radii.key_px))
            .min_by(|a, b| distance(*a).total_cmp(&distance(*b)).then_with(|| a.cmp(b)))?;
        Some(HitTarget::SummaryKey { group_track, tick })
    }

    fn clip_hit(
        &self,
        track: TrackId,
        clips: &crate::model::ClipTrack,
        x: f64,
        y: f64,
        top: f64,
        bottom: f64,
    ) -> Option<HitTarget> {
        let radius = f64::from(self.radii.clip_edge_px.max(self.radii.handle_px).max(0.0));
        let (min, max) = tick_bounds(self.viewport, x - radius, x + radius);
        let reflow = self.overlay.live_reflow_clips;
        let moved = reflow.iter().any(|placement| placement.track_id == track);
        let first = if moved {
            0
        } else {
            clips.max_end().partition_point(|&end| end < min)
        };
        let geometry = self.geometry();
        let row_h = (bottom - top).max(0.0);
        let fade_zone_max_y = top + (row_h * 0.35).min(10.0);
        let handle_y = top + (row_h * 0.18).min(5.0);
        let in_fade_zone = y >= top && y <= fade_zone_max_y;
        let mut best_fade: Option<(f64, bool, f64, f64, HitTarget)> = None;
        let mut best_warp: Option<(f64, HitTarget)> = None;
        let mut best_edge: Option<(f64, bool, f64, f64, HitTarget)> = None;
        let mut body = None;
        // Track the containing clip's span if the pointer lies in its protected central 50%.
        let mut protected_body: Option<(f64, f64, HitTarget)> = None;
        let vis_window = self.viewport.time_axis().ok();
        let mut consider = |clip,
                            range: TickRange,
                            fades: Option<crate::model::ClipFades>,
                            warp: Option<(TrackId, Tick, Tick, Tick)>| {
            let (left, right) = (geometry.x(range.start()), geometry.x(range.end()));
            let width = (right - left).max(0.0);
            let effective_edge = f64::from(self.radii.clip_edge_px).min(width * 0.25);
            let contains = (left..right).contains(&x);
            if self.overlay.show_clip_warp_overlay
                && let Some((warp_track, clip_start, clip_duration, warp_phase_offset)) = warp
                && let Some(window) = vis_window
                && let Ok(resolved) = self.doc.resolve_curve_track(warp_track, self.view)
            {
                let samples = resolved.samples();
                let times = samples.times();
                let values = samples.values();
                let phase = i128::from(warp_phase_offset.0);
                let clip_end_curve = phase + i128::from(clip_duration.0);
                let first_in_clip = times.partition_point(|&t| i128::from(t.0) < phase);
                let end_in_clip = times.partition_point(|&t| i128::from(t.0) <= clip_end_curve);
                if first_in_clip < end_in_clip {
                    let (mut val_min, mut val_max) = (f64::INFINITY, f64::NEG_INFINITY);
                    for &v in &values[first_in_clip..end_in_clip] {
                        val_min = val_min.min(v);
                        val_max = val_max.max(v);
                    }
                    let span_v = val_max - val_min;
                    let vis_min = window.min.max(TickReal::from_tick(range.start()));
                    let vis_max = window.max.min(TickReal::from_tick(range.end()));
                    let clip_times = &times[first_in_clip..end_in_clip];
                    let vis_first = first_in_clip
                        + clip_times.partition_point(|&t| {
                            let tl = i128::from(clip_start.0) + (i128::from(t.0) - phase);
                            match i64::try_from(tl) {
                                Ok(v) => TickReal::from_tick(Tick(v)) < vis_min,
                                Err(_) => tl < 0,
                            }
                        });
                    let vis_end = first_in_clip
                        + clip_times.partition_point(|&t| {
                            let tl = i128::from(clip_start.0) + (i128::from(t.0) - phase);
                            match i64::try_from(tl) {
                                Ok(v) => TickReal::from_tick(Tick(v)) <= vis_max,
                                Err(_) => tl < 0,
                            }
                        });
                    if vis_first < vis_end {
                        const MAX_CLIP_WARP_POINTS: usize = 512;
                        let visible_count = vis_end - vis_first;
                        let stride = visible_count.div_ceil(MAX_CLIP_WARP_POINTS).max(1);
                        let key_id_at = |i: usize| match resolved {
                            ResolvedCurveTrack::Committed(c) => c.dense_to_key()[i],
                            ResolvedCurveTrack::Preview(p) => p.projected().dense_to_key()[i],
                        };
                        let mut i = vis_first;
                        while i < vis_end {
                            let tl_i128 =
                                i128::from(clip_start.0) + (i128::from(times[i].0) - phase);
                            if let Ok(tl_tick) = i64::try_from(tl_i128) {
                                let tl_real = TickReal::from_tick(Tick(tl_tick));
                                if tl_real >= vis_min && tl_real <= vis_max {
                                    let kx = geometry.x(Tick(tl_tick));
                                    if (kx - x).abs() <= f64::from(self.radii.key_px) {
                                        let y_norm = if span_v > 0.0 && span_v.is_finite() {
                                            ((values[i] - val_min) / span_v).clamp(0.0, 1.0)
                                        } else {
                                            0.5
                                        };
                                        let ky = clip_warp_point_canvas_y(top, bottom, y_norm);
                                        let dist = libm::hypot(kx - x, ky - y);
                                        keep_nearest(
                                            &mut best_warp,
                                            dist,
                                            self.radii.key_px,
                                            HitTarget::ClipWarpKey {
                                                track,
                                                clip,
                                                warp_track,
                                                key: key_id_at(i),
                                                tick: times[i],
                                            },
                                        );
                                    }
                                }
                            }
                            i += stride;
                        }
                    }
                }
            }
            if in_fade_zone
                && width >= 24.0
                && let Some(fades) = fades
            {
                let interior = contains && x > left + effective_edge && x < right - effective_edge;
                let tab_inset = (effective_edge + 4.0).min(width * 0.25);
                for (side, env) in [
                    (crate::nle::FadeSide::Incoming, fades.incoming),
                    (crate::nle::FadeSide::Outgoing, fades.outgoing),
                ] {
                    let incoming = side == crate::nle::FadeSide::Incoming;
                    let active_handle = env.and_then(|fade| {
                        let (_, _, handle_abs) =
                            crate::view::summary::visible_clip_fade_bounds(range, fade, incoming)?;
                        let clip_start = i128::from(range.start().0);
                        let clip_end = i128::from(range.end().0);
                        (handle_abs >= clip_start && handle_abs <= clip_end)
                            .then(|| i64::try_from(handle_abs).ok().map(Tick))
                            .flatten()
                            .map(|t| geometry.x(t))
                    });
                    let (handle_x, is_active) = if let Some(hx) = active_handle {
                        (Some(hx), true)
                    } else if env
                        .and_then(|fade| {
                            crate::view::summary::visible_clip_fade_bounds(range, fade, incoming)
                        })
                        .is_none()
                    {
                        // Uncreated (or completely off-clip) fade corner tab sits strictly inside
                        // the trim-edge interior so ClipEdge::Start and ClipEdge::End stay symmetric.
                        (
                            interior.then_some(if incoming {
                                left + tab_inset
                            } else {
                                right - tab_inset
                            }),
                            false,
                        )
                    } else {
                        // Visible envelope whose handle lies outside the clip bounds: no draggable handle.
                        (None, false)
                    };
                    if let Some(hx) = handle_x {
                        let hit_r = if is_active {
                            self.radii.handle_px
                        } else {
                            self.radii.handle_px.min(5.0)
                        };
                        let dist = libm::hypot(hx - x, handle_y - y);
                        if within(dist, hit_r) {
                            let target = HitTarget::ClipFadeHandle { track, clip, side };
                            let replace = match best_fade {
                                None => true,
                                Some((best_dist, best_active, _, _, best_target)) => {
                                    match dist.total_cmp(&best_dist) {
                                        core::cmp::Ordering::Less => true,
                                        core::cmp::Ordering::Greater => false,
                                        core::cmp::Ordering::Equal => {
                                            if is_active != best_active {
                                                is_active
                                            } else if matches!(
                                                best_target,
                                                HitTarget::ClipFadeHandle {
                                                    clip: prev_clip,
                                                    side: crate::nle::FadeSide::Incoming,
                                                    ..
                                                } if prev_clip == clip && !incoming
                                            ) {
                                                // Deterministic split when incoming/outgoing handles coincide.
                                                x >= hx
                                            } else {
                                                false
                                            }
                                        }
                                    }
                                }
                            };
                            if replace {
                                best_fade = Some((dist, is_active, left, right, target));
                            }
                        }
                    }
                }
            }
            if contains {
                let candidate = HitTarget::ClipBody { track, clip };
                body = Some(candidate);
                if x >= left + effective_edge && x <= right - effective_edge {
                    protected_body = Some((left, right, candidate));
                }
            }
            for (edge, edge_x) in [(ClipEdge::Start, left), (ClipEdge::End, right)] {
                let dist = (edge_x - x).abs();
                if within(dist, effective_edge as f32) {
                    let target = HitTarget::ClipEdge { track, clip, edge };
                    let replace = match best_edge {
                        None => true,
                        Some((best_dist, best_contains, _, _, _)) => {
                            match dist.total_cmp(&best_dist) {
                                core::cmp::Ordering::Less => true,
                                core::cmp::Ordering::Equal => contains && !best_contains,
                                core::cmp::Ordering::Greater => false,
                            }
                        }
                    };
                    if replace {
                        best_edge = Some((dist, contains, left, right, target));
                    }
                }
            }
        };
        for &clip in &clips.clips()[first..] {
            let placement = reflow
                .iter()
                .find(|placement| placement.track_id == track && placement.clip_id == clip);
            let resolved = self.doc.resolve_clip(clip, self.view);
            let range = placement
                .map(|placement| placement.range)
                .or_else(|| resolved.and_then(|data| data.range().ok()));
            let Some(range) = range else { continue };
            if !moved && range.start() > max {
                break;
            }
            let fades = self
                .overlay
                .live_clip_fade
                .filter(|&(t, c, _)| t == track && c == clip)
                .map(|(_, _, f)| f)
                .or_else(|| resolved.map(|c| c.fades));
            let warp = resolved.and_then(|c| {
                let ClipTimeWarp::Curve(wt) = c.time_warp else {
                    return None;
                };
                Some((
                    wt.track_id(),
                    range.start(),
                    range.duration(),
                    c.warp_phase_offset,
                ))
            });
            consider(clip, range, fades, warp);
        }
        if moved {
            for placement in reflow.iter().filter(|placement| {
                placement.track_id == track
                    && self
                        .doc
                        .resolve_clip(placement.clip_id, self.view)
                        .is_none()
            }) {
                if let Some(clip) = self
                    .overlay
                    .live_reflow_clip_data
                    .iter()
                    .find(|clip| clip.id == placement.clip_id)
                {
                    let warp = match clip.time_warp {
                        ClipTimeWarp::Curve(wt) => Some((
                            wt.track_id(),
                            placement.range.start(),
                            placement.range.duration(),
                            clip.warp_phase_offset,
                        )),
                        ClipTimeWarp::Linear(_) => None,
                    };
                    consider(placement.clip_id, placement.range, Some(clip.fades), warp);
                }
            }
        }
        if let Some((w_dist, warp_target)) = best_warp {
            if let Some((f_dist, _, _, _, fade_target)) = best_fade
                && f_dist < w_dist
            {
                return Some(fade_target);
            }
            return Some(warp_target);
        }
        if let Some((_, _, f_left, f_right, fade_target)) = best_fade {
            if let Some((b_left, b_right, b_target)) = protected_body {
                let overlaps = f_left < b_right && b_left < f_right;
                if !overlaps {
                    return Some(b_target);
                }
            }
            return Some(fade_target);
        }
        // Protected central 50% only suppresses overhanging edges from non-overlapping neighbors,
        // never edges belonging to the clip itself or a crossfading overlapping clip.
        if let Some((e_left, e_right, target)) = best_edge.map(|(_, _, l, r, t)| (l, r, t)) {
            if let Some((b_left, b_right, b_target)) = protected_body {
                let overlaps = e_left < b_right && b_left < e_right;
                if !overlaps {
                    return Some(b_target);
                }
            }
            return Some(target);
        }
        protected_body.map(|(_, _, t)| t).or(body)
    }

    fn marker_hit(
        &self,
        track: TrackId,
        markers: &crate::model::MarkerTrack,
        x: f64,
        dy: f64,
    ) -> Option<HitTarget> {
        let mut nearest = None;
        let mut point_hit = None;
        let mut edge_hit: Option<(f64, bool, f64, f64, HitTarget)> = None;
        let mut protected_body: Option<(f64, f64, HitTarget)> = None;
        self.accumulate_marker_hits(
            track,
            markers,
            x,
            dy,
            &mut point_hit,
            &mut edge_hit,
            &mut protected_body,
            &mut nearest,
        );
        if let Some((_, target)) = point_hit {
            return Some(target);
        }
        if let Some((e_left, e_right, target)) = edge_hit.map(|(_, _, l, r, t)| (l, r, t)) {
            if let Some((b_left, b_right, b_target)) = protected_body {
                let overlaps = e_left < b_right && b_left < e_right;
                if !overlaps {
                    return Some(b_target);
                }
            }
            return Some(target);
        }
        protected_body
            .map(|(_, _, t)| t)
            .or_else(|| nearest.map(|(_, target)| target))
    }

    #[allow(clippy::too_many_arguments)]
    fn accumulate_marker_hits(
        &self,
        track: TrackId,
        markers: &crate::model::MarkerTrack,
        x: f64,
        dy: f64,
        point_hit: &mut Option<(f64, HitTarget)>,
        edge_hit: &mut Option<(f64, bool, f64, f64, HitTarget)>,
        protected_body: &mut Option<(f64, f64, HitTarget)>,
        nearest: &mut Option<(f64, HitTarget)>,
    ) {
        let geometry = self.geometry();
        let reflow = self.overlay.live_reflow_markers;
        let radius = f64::from(self.radii.marker_px.max(self.radii.clip_edge_px).max(0.0));
        let (min, _) = tick_bounds(self.viewport, x - radius, x + radius);
        let first = if reflow.is_empty() {
            markers.max_end().partition_point(|&end| end < min)
        } else {
            0
        };
        for &id in &markers.markers()[first..] {
            let Some(marker) = self.doc.resolve_marker(id, self.view) else {
                continue;
            };
            let range = reflow
                .iter()
                .find_map(|&(marker, range)| (marker == id).then_some(range))
                .unwrap_or(marker.range);
            let left = geometry.x(range.start());
            if left > x + radius {
                if reflow.is_empty() {
                    break;
                }
                continue;
            }
            self.consider_marker_hit(
                geometry,
                track,
                id,
                range,
                x,
                dy,
                point_hit,
                edge_hit,
                protected_body,
                nearest,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn consider_marker_hit(
        &self,
        geometry: Geometry<'a>,
        track: TrackId,
        id: MarkerId,
        range: TickRange,
        x: f64,
        dy: f64,
        point_hit: &mut Option<(f64, HitTarget)>,
        edge_hit: &mut Option<(f64, bool, f64, f64, HitTarget)>,
        protected_body: &mut Option<(f64, f64, HitTarget)>,
        nearest: &mut Option<(f64, HitTarget)>,
    ) {
        let left = geometry.x(range.start());
        let right = geometry.x(range.end());
        if !range.is_empty() && dy.abs() <= f64::from(self.radii.marker_px) {
            let width = (right - left).max(0.0);
            let effective_edge = f64::from(self.radii.clip_edge_px).min(width * 0.25);
            let contains = (left..right).contains(&x);
            if contains && x >= left + effective_edge && x <= right - effective_edge {
                *protected_body = Some((left, right, HitTarget::Marker { track, marker: id }));
            }
            for (edge, at) in [(MarkerEdge::Start, left), (MarkerEdge::End, right)] {
                let dist = (at - x).abs();
                if within(dist, effective_edge as f32) {
                    let target = HitTarget::MarkerEdge {
                        track,
                        marker: id,
                        edge,
                    };
                    let replace = match *edge_hit {
                        None => true,
                        Some((best_dist, best_contains, _, _, _)) => {
                            match dist.total_cmp(&best_dist) {
                                core::cmp::Ordering::Less => true,
                                core::cmp::Ordering::Equal => contains && !best_contains,
                                core::cmp::Ordering::Greater => false,
                            }
                        }
                    };
                    if replace {
                        *edge_hit = Some((dist, contains, left, right, target));
                    }
                }
            }
        }
        let distance = libm::hypot(x - x.clamp(left, right), dy);
        let target = HitTarget::Marker { track, marker: id };
        if range.is_empty() {
            keep_nearest(point_hit, distance, self.radii.marker_px, target);
        }
        keep_nearest(nearest, distance, self.radii.marker_px, target);
    }

    #[inline]
    fn is_curve_interactive(&self, track: TrackId) -> bool {
        self.overlay.curve_isolation != crate::view::CurveIsolationMode::DimUnpinned
            || self.overlay.pinned_curves.is_empty()
            || self.overlay.pinned_curves.contains(&track)
    }

    fn ensure_spatial_index(&self, pane: Pane) -> bool {
        let Some(cell) = self.spatial else {
            return false;
        };
        if !self.overlay.track_extremum_locks.is_empty()
            || f64::from(self.radii.key_px) > EDGE_MARGIN_PX
        {
            return false;
        }
        let Ok(mut idx) = cell.try_borrow_mut() else {
            return false;
        };
        if let Some(ref key) = self.spatial_cache_key
            && idx.is_current(key)
        {
            return true;
        }
        self.populate_spatial_index(&mut idx, pane);
        idx.set_cache_key(self.spatial_cache_key.as_ref());
        true
    }

    pub(crate) fn populate_spatial_index(&self, idx: &mut GraphSpatialIndex, pane: Pane) {
        idx.begin_build(self.viewport.canvas_px.0, pane.0, pane.1);
        let Ok(window) = self.viewport.time_axis() else {
            idx.finish_build();
            return;
        };
        let geometry = self.geometry().with_resolved_axis();
        let (min_key, max_key) = tick_bounds(
            self.viewport,
            -EDGE_MARGIN_PX,
            f64::from(self.viewport.canvas_px.0) + EDGE_MARGIN_PX,
        );
        let mut cursor = EvalCursor::new();
        let quat_mode = self.viewport.quat_graph_mode;
        for (track, entry) in geometry.rows() {
            if !self.is_curve_interactive(track) {
                continue;
            }
            match entry.kind() {
                TrackKind::Curve(committed) => {
                    let axis = geometry.axis(
                        track,
                        self.overlay
                            .track_extremum_lock(track)
                            .or(self.overlay.extremum_lock),
                    );
                    for key in geometry.graph_keys(track, entry).within(min_key, max_key) {
                        let Some(value) = key.value else { continue };
                        let px = geometry.x(key.tick);
                        let py = geometry.y(value, axis, pane);
                        if (f64::from(pane.0)..=f64::from(pane.1)).contains(&py) {
                            idx.push_key(SpatialKeyEntry {
                                track,
                                key: key.id,
                                tick: key.tick,
                                x_px: px,
                                y_px: py,
                                order: 0,
                            });
                        }
                    }
                    if committed.modifiers().is_empty()
                        && matches!(
                            self.doc.resolve_curve_track(track, self.view),
                            Ok(ResolvedCurveTrack::Committed(_))
                        )
                    {
                        let samples = committed.samples();
                        let times = samples.times();
                        if times.len() >= 2 {
                            let first_vis = times
                                .partition_point(|&t| TickReal::from_tick(t) < window.min)
                                .saturating_sub(1);
                            let end_vis = times
                                .partition_point(|&t| TickReal::from_tick(t) < window.max)
                                .min(times.len().saturating_sub(1));
                            let vis_spans = end_vis.saturating_sub(first_vis);
                            if vis_spans as f64 <= window.width_px * crate::view::DENSE_SPANS_PER_PX
                            {
                                let tangents = samples.tangents();
                                let x_lo_bound = -EDGE_MARGIN_PX;
                                let x_hi_bound =
                                    f64::from(self.viewport.canvas_px.0) + EDGE_MARGIN_PX;
                                let y_lo_bound = f64::from(pane.0) - EDGE_MARGIN_PX;
                                let y_hi_bound = f64::from(pane.1) + EDGE_MARGIN_PX;
                                for left_idx in first_vis..end_vis {
                                    if tangents[left_idx].interpolation
                                        != Interpolation::CubicBezier
                                    {
                                        continue;
                                    }
                                    let right_idx = left_idx + 1;
                                    let Some((min_y, max_y)) = curve_span_y_hull(
                                        geometry, samples, left_idx, right_idx, axis, pane,
                                    ) else {
                                        continue;
                                    };
                                    if max_y < y_lo_bound || min_y > y_hi_bound {
                                        continue;
                                    }
                                    let min_x = geometry.x(times[left_idx]);
                                    let max_x = geometry.x(times[right_idx]);
                                    if min_x.is_nan()
                                        || max_x.is_nan()
                                        || max_x < x_lo_bound
                                        || min_x > x_hi_bound
                                    {
                                        continue;
                                    }
                                    idx.push_segment(SpatialSegmentEntry {
                                        track,
                                        left_idx: left_idx as u32,
                                        right_idx: right_idx as u32,
                                        min_x_px: f64_to_f32_down(
                                            min_x.clamp(x_lo_bound, x_hi_bound),
                                        ),
                                        max_x_px: f64_to_f32_up(
                                            max_x.clamp(x_lo_bound, x_hi_bound),
                                        ),
                                        min_y_px: f64_to_f32_down(
                                            min_y.clamp(y_lo_bound, y_hi_bound),
                                        ),
                                        max_y_px: f64_to_f32_up(
                                            max_y.clamp(y_lo_bound, y_hi_bound),
                                        ),
                                        order: 0,
                                    });
                                }
                            }
                        }
                    }
                }
                TrackKind::Quat(_) => {
                    let Ok(qt) = self.doc.resolve_quat_track(track, self.view) else {
                        continue;
                    };
                    let times = qt.times();
                    let ids = qt.dense_to_key();
                    let start = times.partition_point(|&t| t < min_key);
                    let end = times.partition_point(|&t| t <= max_key);
                    if start >= end {
                        continue;
                    }
                    let axes = self.quat_series_axes(geometry, track);
                    for i in start..end {
                        let Ok((vals, count)) = quat_graph_key_values(
                            self.doc,
                            qt,
                            track,
                            self.view,
                            quat_mode,
                            i,
                            &mut cursor,
                        ) else {
                            continue;
                        };
                        let tick = times[i];
                        let px = geometry.x(tick);
                        for s in 0..count {
                            let py = geometry.y(vals[s], axes[s], pane);
                            if (f64::from(pane.0)..=f64::from(pane.1)).contains(&py) {
                                idx.push_key(SpatialKeyEntry {
                                    track,
                                    key: ids[i],
                                    tick,
                                    x_px: px,
                                    y_px: py,
                                    order: 0,
                                });
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        idx.finish_build();
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_curve_segment_hit(
        &self,
        geometry: Geometry<'a>,
        track: TrackId,
        committed: &crate::model::CurveTrack,
        left_idx: usize,
        right_idx: usize,
        tick: Tick,
        xf: f64,
        yf: f64,
        pane: Pane,
        px_per_tick: f64,
        pane_height: f64,
        disp_span: f64,
        stamp: crate::PublicationStamp,
    ) -> Option<(f64, HitTarget)> {
        let samples = committed.samples();
        let times = samples.times();
        if right_idx >= times.len() || tick <= times[left_idx] || tick >= times[right_idx] {
            return None;
        }
        let tangents = samples.tangents();
        if tangents[left_idx].interpolation != Interpolation::CubicBezier {
            return None;
        }
        let lx = geometry.x(times[left_idx]);
        let rx = geometry.x(times[right_idx]);
        if !(xf > lx && xf < rx) {
            return None;
        }
        let axis = geometry.axis(
            track,
            self.overlay
                .track_extremum_lock(track)
                .or(self.overlay.extremum_lock),
        );
        let (span_min_y, span_max_y) =
            curve_span_y_hull(geometry, samples, left_idx, right_idx, axis, pane)?;
        let radius = f64::from(self.radii.key_px);
        if yf < span_min_y - radius || yf > span_max_y + radius {
            return None;
        }
        let right_in = samples
            .right_in_value(right_idx)
            .unwrap_or(samples.values()[right_idx]);
        let split = crate::curve::insert_breakdown_span(
            times[left_idx],
            samples.values()[left_idx],
            &tangents[left_idx],
            times[right_idx],
            right_in,
            &tangents[right_idx],
            tick,
        )?;
        let curve_y = project_y(axis.display(split.value), geometry.display_bounds(), pane);
        if !curve_y.is_finite() || !(f64::from(pane.0)..=f64::from(pane.1)).contains(&curve_y) {
            return None;
        }
        let left_key = committed.dense_to_key()[left_idx];
        let right_key = committed.dense_to_key()[right_idx];
        let slope_px = if split.out_handle.0.abs() > 1e-9 && px_per_tick > 0.0 && disp_span > 0.0 {
            let dv_dt = split.out_handle.1 / split.out_handle.0;
            let dy_disp = axis.display(split.value + dv_dt) - axis.display(split.value);
            (dy_disp / disp_span) * pane_height / px_per_tick
        } else if split.in_handle.0.abs() > 1e-9 && px_per_tick > 0.0 && disp_span > 0.0 {
            let dv_dt = split.in_handle.1 / split.in_handle.0;
            let dy_disp = axis.display(split.value + dv_dt) - axis.display(split.value);
            (dy_disp / disp_span) * pane_height / px_per_tick
        } else {
            0.0
        };
        let norm = if slope_px.is_finite() {
            libm::hypot(1.0, slope_px)
        } else {
            1.0
        };
        let dist = (curve_y - yf).abs() / norm;
        within(dist, self.radii.key_px).then_some((
            dist,
            HitTarget::CurveSegment {
                track,
                left_key,
                right_key,
                tick,
                value: split.value,
                stamp,
            },
        ))
    }

    fn graph_curve_segment(
        &self,
        (x, y): Point,
        pane: Pane,
        use_spatial: bool,
    ) -> Option<HitTarget> {
        let time_real = self.viewport.x_to_tick_real(f64::from(x)).ok()?;
        let tick = super::geometry::round_tick(time_real);
        let geometry = self.geometry().with_resolved_axis();
        let (xf, yf) = (f64::from(x), f64::from(y));
        let radius = self.radii.key_px;
        let window = self.viewport.time_axis().ok()?;
        let stamp = self.doc.publication_stamp();
        let px_per_tick = self.viewport.px_per_tick();
        let pane_height = f64::from(pane.1 - pane.0);
        let (disp_min, disp_max) = geometry.display_bounds();
        let disp_span = disp_max - disp_min;
        if use_spatial && self.ensure_spatial_index(pane) {
            let mut closest: Option<(f64, u32, HitTarget)> = None;
            let mut idx = self.spatial.expect("spatial checked").borrow_mut();
            idx.query_segments_in_radius(x, y, radius, |entry| {
                let Ok(committed) = self.doc.curve_track(entry.track) else {
                    return;
                };
                if let Some((dist, target)) = self.eval_curve_segment_hit(
                    geometry,
                    entry.track,
                    committed,
                    entry.left_idx as usize,
                    entry.right_idx as usize,
                    tick,
                    xf,
                    yf,
                    pane,
                    px_per_tick,
                    pane_height,
                    disp_span,
                    stamp,
                ) && closest.as_ref().is_none_or(|&(best_d, best_o, _)| {
                    dist.total_cmp(&best_d)
                        .then_with(|| entry.order.cmp(&best_o))
                        .is_lt()
                }) {
                    closest = Some((dist, entry.order, target));
                }
            });
            return closest.map(|(_, _, target)| target);
        }
        let mut closest = None;
        for (track, entry) in geometry.rows().filter(|&(track, entry)| {
            matches!(entry.kind(), TrackKind::Curve(_)) && self.is_curve_interactive(track)
        }) {
            let TrackKind::Curve(committed) = entry.kind() else {
                continue;
            };
            if !committed.modifiers().is_empty() {
                continue;
            }
            // Only hit authored committed curves; never hit curves currently under a live preview lease.
            if !matches!(
                self.doc.resolve_curve_track(track, self.view),
                Ok(ResolvedCurveTrack::Committed(_))
            ) {
                continue;
            }
            let samples = committed.samples();
            let times = samples.times();
            if times.len() < 2 {
                continue;
            }
            // Match view/graph.rs::span_indices and DENSE_SPANS_PER_PX identically.
            let first_vis = times
                .partition_point(|&t| TickReal::from_tick(t) < window.min)
                .saturating_sub(1);
            let end_vis = times
                .partition_point(|&t| TickReal::from_tick(t) < window.max)
                .min(times.len().saturating_sub(1));
            let vis_spans = end_vis.saturating_sub(first_vis);
            if vis_spans as f64 > window.width_px * crate::view::DENSE_SPANS_PER_PX {
                continue;
            }
            let next = times.partition_point(|&t| t <= tick);
            if next == 0 || next >= times.len() {
                continue;
            }
            if let Some((dist, target)) = self.eval_curve_segment_hit(
                geometry,
                track,
                committed,
                next - 1,
                next,
                tick,
                xf,
                yf,
                pane,
                px_per_tick,
                pane_height,
                disp_span,
                stamp,
            ) {
                keep_nearest(&mut closest, dist, radius, target);
            }
        }
        closest.map(|(_, target)| target)
    }

    fn graph_key(&self, (x, y): Point, pane: Pane, use_spatial: bool) -> Option<HitTarget> {
        let (xf, yf) = (f64::from(x), f64::from(y));
        if use_spatial && self.ensure_spatial_index(pane) {
            let mut closest: Option<(f64, u32, SpatialKeyEntry)> = None;
            let idx = self.spatial.expect("spatial checked").borrow();
            idx.query_keys_in_radius(x, y, self.radii.key_px, |entry| {
                let dist = libm::hypot(entry.x_px - xf, entry.y_px - yf);
                if within(dist, self.radii.key_px)
                    && closest.as_ref().is_none_or(|&(best_d, best_o, _)| {
                        dist.total_cmp(&best_d)
                            .then_with(|| entry.order.cmp(&best_o))
                            .is_lt()
                    })
                {
                    closest = Some((dist, entry.order, *entry));
                }
            });
            return closest.map(|(_, _, e)| {
                self.key_target(
                    e.track,
                    KeyPoint {
                        id: e.key,
                        tick: e.tick,
                        value: None,
                    },
                    e.x_px,
                    Some(e.y_px),
                )
            });
        }
        let geometry = self.geometry().with_resolved_axis();
        let radius = f64::from(self.radii.key_px);
        let (min, max) = tick_bounds(self.viewport, xf - radius, xf + radius);
        let mut closest = None;
        let mut cursor = EvalCursor::new();
        let quat_mode = self.viewport.quat_graph_mode;
        for (track, entry) in geometry.rows().filter(|&(track, entry)| {
            matches!(entry.kind(), TrackKind::Curve(_) | TrackKind::Quat(_))
                && self.is_curve_interactive(track)
        }) {
            match entry.kind() {
                TrackKind::Curve(_) => {
                    let axis = geometry.axis(
                        track,
                        self.overlay
                            .track_extremum_lock(track)
                            .or(self.overlay.extremum_lock),
                    );
                    for key in geometry.graph_keys(track, entry).within(min, max) {
                        let Some(value) = key.value else { continue };
                        let point = (geometry.x(key.tick), geometry.y(value, axis, pane));
                        if !(f64::from(pane.0)..=f64::from(pane.1)).contains(&point.1) {
                            continue;
                        }
                        let distance = libm::hypot(point.0 - xf, point.1 - yf);
                        keep_nearest(
                            &mut closest,
                            distance,
                            self.radii.key_px,
                            (track, key, point),
                        );
                    }
                }
                TrackKind::Quat(_) => {
                    let Ok(qt) = self.doc.resolve_quat_track(track, self.view) else {
                        continue;
                    };
                    let times = qt.times();
                    let ids = qt.dense_to_key();
                    let start = times.partition_point(|&t| t < min);
                    let end = times.partition_point(|&t| t <= max);
                    if start >= end {
                        continue;
                    }
                    let axes = self.quat_series_axes(geometry, track);
                    for i in start..end {
                        let Ok((vals, count)) = quat_graph_key_values(
                            self.doc,
                            qt,
                            track,
                            self.view,
                            quat_mode,
                            i,
                            &mut cursor,
                        ) else {
                            continue;
                        };
                        let tick = times[i];
                        let px = geometry.x(tick);
                        let key = KeyPoint {
                            id: ids[i],
                            tick,
                            value: None,
                        };
                        for s in 0..count {
                            let py = geometry.y(vals[s], axes[s], pane);
                            if !(f64::from(pane.0)..=f64::from(pane.1)).contains(&py) {
                                continue;
                            }
                            let distance = libm::hypot(px - xf, py - yf);
                            keep_nearest(
                                &mut closest,
                                distance,
                                self.radii.key_px,
                                (track, key, (px, py)),
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        closest.map(|(_, (track, key, (x, y)))| self.key_target(track, key, x, Some(y)))
    }

    fn graph_tangent(
        &self,
        (x, y): Point,
        pane: Pane,
        keys: &[(TrackId, KeyId)],
    ) -> Option<HitTarget> {
        if keys.is_empty() && self.overlay.hovered_key().is_none() {
            return None;
        }
        let geometry = self.geometry().with_resolved_axis();
        let (x, y) = (f64::from(x), f64::from(y));
        let mut closest = None;
        let (min, max) = tick_bounds(self.viewport, 0.0, f64::from(self.viewport.canvas_px.0));
        for (track, _) in geometry.rows().filter(|&(track, entry)| {
            matches!(entry.kind(), TrackKind::Curve(_)) && self.is_curve_interactive(track)
        }) {
            let hovered = self
                .overlay
                .hovered_key()
                .filter(|&(id, _)| id == track)
                .map(|(_, key)| key);
            let selected = for_track(keys, track);
            if hovered.is_none() && selected.is_empty() {
                continue;
            }
            let Ok(curve) = self.doc.resolve_curve_track(track, self.view) else {
                continue;
            };
            let index_of = |key| match curve {
                ResolvedCurveTrack::Committed(curve) => curve.dense_index(key),
                ResolvedCurveTrack::Preview(curve) => curve.projected().dense_index(key),
            };
            let samples = curve.samples();
            let times = samples.times();
            let tangents = samples.tangents();
            let axis = geometry.axis(
                track,
                self.overlay
                    .track_extremum_lock(track)
                    .or(self.overlay.extremum_lock),
            );
            let ids = match curve {
                ResolvedCurveTrack::Committed(curve) => curve.dense_to_key(),
                ResolvedCurveTrack::Preview(curve) => curve.projected().dense_to_key(),
            };
            for index in selected
                .iter()
                .map(|p| p.1)
                .chain(hovered)
                .filter_map(index_of)
            {
                if !(min..=max).contains(&times[index]) {
                    continue;
                }
                let time = geometry.x(times[index]);
                if !(0.0..=f64::from(self.viewport.canvas_px.0)).contains(&time) {
                    continue;
                }
                for (side, span, value) in [
                    (
                        HandleSide::In,
                        index.checked_sub(1),
                        samples.right_in_value(index),
                    ),
                    (
                        HandleSide::Out,
                        (index + 1 < times.len()).then_some(index),
                        samples.exact_value(index),
                    ),
                ] {
                    let (Some(left), Some(value)) = (span, value) else {
                        continue;
                    };
                    let a = tangents[left];
                    let b = tangents[left + 1];
                    if a.interpolation != Interpolation::CubicBezier {
                        continue;
                    }
                    let span = times[left + 1].diff_i128(times[left]) as f64;
                    let (outgoing, incoming) = monotone_span_handles(span, &a, &b);
                    let (dt, dv) = match side {
                        HandleSide::In => incoming,
                        HandleSide::Out => outgoing,
                    };
                    let knot_y = geometry.y(value, axis, pane);
                    if !(f64::from(pane.0)..=f64::from(pane.1)).contains(&knot_y) {
                        continue;
                    }
                    let hx = libm::fma(dt, self.viewport.px_per_tick(), time);
                    let hy = geometry.y_offset(value, dv, axis, pane);
                    let distance = libm::hypot(hx - x, hy - y);
                    let target = (track, ids[index], side);
                    if within(distance, self.radii.handle_px)
                        && closest.is_none_or(|best| (distance, target) < best)
                    {
                        closest = Some((distance, target));
                    }
                }
            }
        }
        closest.map(|(_, (track, key, side))| HitTarget::TangentHandle { track, key, side })
    }

    fn cage_handle(
        &self,
        (x, y): Point,
        cage: RetimeCageBounds,
        keys: &[(TrackId, KeyId)],
    ) -> Option<CageHandle> {
        let geometry = self.geometry();
        let panes = self.viewport.pane_y_ranges();
        let (top, bottom, vertical) = if let Some(pane) =
            panes.graph.filter(|&pane| in_pane(y, pane))
        {
            let bounds = if geometry.normalized() {
                geometry.display_bounds()
            } else {
                self.overlay
                    .extremum_lock
                    .unwrap_or_else(|| geometry.display_bounds())
            };
            (
                project_y(cage.max_val?, bounds, pane),
                project_y(cage.min_val?, bounds, pane),
                true,
            )
        } else {
            let pane = panes.dopesheet.filter(|&pane| in_pane(y, pane))?;
            let pane_top = f64::from(pane.0);
            let pane_bottom = f64::from(pane.1).max(pane_top);
            let mut scroll_top = pane_top;
            let mut pinned_span: Option<(f64, f64)> = None;
            let mut scroll_span: Option<(f64, f64)> = None;
            for (track, _, b) in geometry.sheet_rows(pane) {
                if b.pinned {
                    scroll_top = scroll_top.max(b.clip_bottom);
                }
                if !super::geometry::editable(self.doc, track) || for_track(keys, track).is_empty()
                {
                    continue;
                }
                let target = if b.pinned {
                    &mut pinned_span
                } else {
                    &mut scroll_span
                };
                *target = Some(match *target {
                    Some((lo, hi)) => (lo.min(b.top), hi.max(b.bottom)),
                    None => (b.top, b.bottom),
                });
            }
            let (top, bottom) = crate::view::StickyRowLayout::combine_cage_spans(
                pinned_span,
                scroll_span,
                pane_top,
                scroll_top,
                pane_bottom,
            )?;
            (top, bottom, false)
        };
        let (x, y) = (f64::from(x), f64::from(y));
        let (left, right) = (geometry.x(cage.min_tick), geometry.x(cage.max_tick));
        let radius = f64::from(self.radii.cage_handle_px);
        if !(left - radius..=right + radius).contains(&x)
            || !(top - radius..=bottom + radius).contains(&y)
        {
            return None;
        }
        let mut nearest = None;
        for (distance, edge) in [
            ((x - left).abs(), CageHandle::Left),
            ((x - right).abs(), CageHandle::Right),
        ] {
            keep_nearest(&mut nearest, distance, self.radii.cage_handle_px, edge);
        }
        if vertical {
            for (distance, edge) in [
                ((y - top).abs(), CageHandle::Top),
                ((y - bottom).abs(), CageHandle::Bottom),
            ] {
                keep_nearest(&mut nearest, distance, self.radii.cage_handle_px, edge);
            }
        }
        nearest.map(|(_, handle)| handle).or_else(|| {
            ((left..=right).contains(&x) && (top..=bottom).contains(&y)).then_some(CageHandle::Move)
        })
    }
}

fn curve_span_y_hull(
    geometry: Geometry<'_>,
    samples: crate::model::CurveSamples<'_>,
    left_idx: usize,
    right_idx: usize,
    axis: ValueAxis,
    pane: Pane,
) -> Option<(f64, f64)> {
    let times = samples.times();
    let dt = times[right_idx].diff_i128(times[left_idx]) as f64;
    if dt <= 0.0 {
        return None;
    }
    let values = samples.values();
    let tangents = samples.tangents();
    let v0 = values[left_idx];
    let v1 = samples
        .right_in_value(right_idx)
        .unwrap_or(values[right_idx]);
    let ((_, out_dv), (_, in_dv)) =
        monotone_span_handles(dt, &tangents[left_idx], &tangents[right_idx]);
    let mut lo_v = v0.min(v1);
    let mut hi_v = v0.max(v1);
    for (base, dv) in [(v0, out_dv), (v1, in_dv)] {
        let sum = base + dv;
        let c = if sum.is_finite() {
            sum
        } else if sum.is_nan() {
            base
        } else if sum.is_sign_negative() {
            -f64::MAX
        } else {
            f64::MAX
        };
        lo_v = lo_v.min(c);
        hi_v = hi_v.max(c);
    }
    let y_a = geometry.y(lo_v, axis, pane);
    let y_b = geometry.y(hi_v, axis, pane);
    if y_a.is_nan() || y_b.is_nan() {
        return None;
    }
    Some((y_a.min(y_b), y_a.max(y_b)))
}

#[inline]
fn f64_to_f32_down(v: f64) -> f32 {
    let f = v as f32;
    if f64::from(f) > v { f.next_down() } else { f }
}

#[inline]
fn f64_to_f32_up(v: f64) -> f32 {
    let f = v as f32;
    if f64::from(f) < v { f.next_up() } else { f }
}

fn keep_nearest<T>(result: &mut Option<(f64, T)>, distance: f64, radius: f32, target: T) {
    if within(distance, radius) && result.as_ref().is_none_or(|(best, _)| distance < *best) {
        *result = Some((distance, target));
    }
}

fn square_distance(dx: f64, dy: f64) -> f64 {
    dx * dx + dy * dy
}
fn within(distance: f64, radius: f32) -> bool {
    distance <= f64::from(radius)
}
fn in_radius(distance_squared: f64, radius: f32) -> bool {
    radius >= 0.0 && distance_squared <= (f64::from(radius) * f64::from(radius))
}

fn pixel(value: f64) -> i64 {
    libm::round(value) as i64
}

/// Shared vertical mapping for `VisibleClipWarpPoint::y_norm` inside a clip's row bounds,
/// matching the UI renderers (`inner_top = top + 5.0`, `inner_bottom = bottom - 5.0`).
#[inline]
pub(crate) fn clip_warp_point_canvas_y(row_top: f64, row_bottom: f64, y_norm: f64) -> f64 {
    let inset = 5.0_f64.min((row_bottom - row_top).max(0.0) * 0.25);
    let inner_top = row_top + inset;
    let inner_bottom = row_bottom - inset;
    let inner_h = (inner_bottom - inner_top).max(1.0);
    inner_bottom - y_norm.clamp(0.0, 1.0) * inner_h
}
