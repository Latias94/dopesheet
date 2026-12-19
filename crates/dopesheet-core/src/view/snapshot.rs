use alloc::vec::Vec;
use core::ops::Range;

use crate::curve::Interpolation;
use crate::error::Result;
use crate::id::{
    ClipId, DocId, HistoryHeadId, InstanceId, KeyId, MarkerId, PayloadId, TrackId, TransitionId,
};
use crate::interaction::{TimelineSession, session::state::ViewState};
use crate::model::{ClipLoopMode, TimelineDoc, TransitionCurve, UnitTag, preview::ReadView};
use crate::time::{
    Tick, TickRange, TickReal,
    ruler::{RulerSolver, RulerTick},
};
use crate::{DocumentRevisions, SessionId};

use super::graph::{CurveRange, YProjection};
use super::summary::{DensityBucket, SummaryTick};
use super::{SelectionRectPx, SnapTargetKind, ViewMode, ViewOverlayInput, Viewport2D, YAxisMode};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewRevisions {
    pub viewport: u64,
    pub visibility: u64,
    pub selection: u64,
    pub playhead: u64,
    pub overlay: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewStamp {
    pub session_id: SessionId,
    pub document: DocumentRevisions,
    pub view: ViewRevisions,
}

/// Layers written by an incremental projection. A full rebuild marks every layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UpdatedLayers {
    pub ruler: bool,
    pub rows: bool,
    pub geometry: bool,
    pub curves: bool,
    pub playhead: bool,
    pub overlay: bool,
}

/// The document publication and effective read view represented by a snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotIdentity {
    pub instance_id: InstanceId,
    pub doc_id: DocId,
    pub history_head: HistoryHeadId,
    pub publish_rev: u64,
    pub preview_seq: u64,
    pub read_view: ReadView,
}

/// Lightweight row kind independent of the document's track storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisibleTrackKind {
    Group,
    Curve,
    Quat,
    Discrete,
    Clip,
    Marker,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleTrackRow {
    pub track_id: TrackId,
    pub track_rev: u64,
    pub depth: usize,
    /// Top edge of the row in canvas pixels, before clipping to the pane.
    pub row_y_px: f32,
    pub height_px: f32,
    pub kind: VisibleTrackKind,
    pub collapsed: bool,
    pub muted: bool,
    pub solo: bool,
    pub locked: bool,
    pub effective_locked: bool,
    pub selected: bool,
    pub unit: UnitTag,
    pub color_token: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleKeyMarker {
    pub track_id: TrackId,
    pub key_id: KeyId,
    pub tick: Tick,
    pub x_px: f32,
    /// Center of the row in canvas pixels.
    pub row_y_px: f32,
    pub selected: bool,
    pub hovered: bool,
    /// Glyph style. Quaternion slerp/squad use the linear/Bezier styles.
    pub interpolation: Interpolation,
    pub has_dual_value: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SummaryKeyMarker {
    pub group_track_id: TrackId,
    pub tick: Tick,
    pub x_px: f32,
    pub row_y_px: f32,
    pub key_count: usize,
    pub all_selected: bool,
    pub any_selected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DensitySpan {
    pub track_id: TrackId,
    pub row_y_px: f32,
    pub min_x_px: f32,
    pub max_x_px: f32,
    pub key_count: usize,
    /// Count divided by the largest occupied pixel bucket on this row.
    pub normalized_density: f32,
}

/// A clipped curve primitive in canvas pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VisibleCurveSegment {
    CubicBezier {
        track_id: TrackId,
        color_token: u32,
        p0: [f32; 2],
        p1: [f32; 2],
        p2: [f32; 2],
        p3: [f32; 2],
        selected: bool,
    },
    Line {
        track_id: TrackId,
        color_token: u32,
        p0: [f32; 2],
        p1: [f32; 2],
        selected: bool,
    },
    /// A horizontal hold and a vertical jump. Clipping may collapse one leg.
    Step {
        track_id: TrackId,
        color_token: u32,
        p0: [f32; 2],
        p1: [f32; 2],
        p2: [f32; 2],
        selected: bool,
    },
    /// A range into [`TimelineViewSnapshot::polyline_points`].
    Polyline {
        track_id: TrackId,
        color_token: u32,
        point_start: usize,
        point_len: usize,
        selected: bool,
    },
}

/// A chronological M4 strip indexing [`TimelineViewSnapshot::m4_points`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisibleM4Strip {
    pub track_id: TrackId,
    pub color_token: u32,
    pub point_start: usize,
    pub point_len: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TangentSide {
    Incoming,
    Outgoing,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleTangentHandle {
    pub track_id: TrackId,
    pub key_id: KeyId,
    pub side: TangentSide,
    pub knot_px: [f32; 2],
    pub handle_px: [f32; 2],
    pub selected: bool,
    pub hovered: bool,
}

/// An authored key projected onto the graph axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleGraphKey {
    pub track_id: TrackId,
    pub key_id: KeyId,
    pub position_px: [f32; 2],
    pub interpolation: Interpolation,
    pub selected: bool,
    pub hovered: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleClip {
    pub clip_id: ClipId,
    pub track_id: TrackId,
    pub payload: PayloadId,
    pub loop_mode: ClipLoopMode,
    pub x0: f32,
    pub x1: f32,
    pub row_y: f32,
    pub height: f32,
    pub selected: bool,
    pub hovered: bool,
    pub has_warp: bool,
    /// Normalized unfolded source positions at the visible left and right edges.
    pub source_uv: (f32, f32),
    pub media_segment_start: usize,
    pub media_segment_len: usize,
}

/// One continuous span of the visible media map. Each seam contributes its own one-sided endpoints.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleClipMediaSegment {
    pub x0: f32,
    pub x1: f32,
    pub source_start_tick: TickReal,
    pub source_end_tick: TickReal,
    /// Signed media lap, saturated to `i64`. Clamp clips report zero.
    pub lap: i64,
    /// The source runs backward as the timeline moves from `x0` to `x1`.
    pub reversed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleCrossfade {
    pub transition_id: TransitionId,
    pub track_id: TrackId,
    pub x0: f32,
    pub x1: f32,
    pub row_y: f32,
    pub height: f32,
    pub curve: TransitionCurve,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleMarker {
    pub marker_id: MarkerId,
    pub track_id: TrackId,
    pub x0: f32,
    pub x1: f32,
    pub row_y: f32,
    pub payload: PayloadId,
    pub color_token: u32,
    pub selected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackNormalizationRange {
    pub track_id: TrackId,
    pub min: f64,
    pub max: f64,
}

/// Numeric axis labels and the raw ranges used to normalize each curve.
#[derive(Debug, Default, PartialEq)]
pub struct YAxisInfo {
    pub effective_mode: YAxisMode,
    pub unit: Option<UnitTag>,
    pub min_label: f64,
    pub max_label: f64,
    pub normalization_ranges: Vec<TrackNormalizationRange>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleSnapGuide {
    pub tick: Tick,
    pub x_px: f32,
    pub kind: SnapTargetKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleRetimeCage {
    pub x0: f32,
    pub x1: f32,
    pub pivot_x_px: f32,
    /// Top/bottom coordinates when the cage supplies values in the displayed axis units.
    pub y_range_px: Option<(f32, f32)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleRippleGhost {
    pub track_id: TrackId,
    pub clip_id: ClipId,
    pub x0: f32,
    pub x1: f32,
    pub row_y: f32,
    pub height: f32,
}

/// Reusable, owned projection of a document and view overlay. All primitives are stored flat.
/// Rebuilding reuses storage once it has been sized for the working set.
#[derive(Debug, Default)]
pub struct TimelineViewSnapshot {
    pub identity: Option<SnapshotIdentity>,
    pub view_stamp: Option<ViewStamp>,
    dependencies: Option<(u64, ViewState)>,
    projected_playhead: TickReal,
    pub ruler_ticks: Vec<RulerTick>,
    pub visible_rows: Vec<VisibleTrackRow>,
    pub dopesheet_keys: Vec<VisibleKeyMarker>,
    pub summary_keys: Vec<SummaryKeyMarker>,
    pub density_spans: Vec<DensitySpan>,
    pub curve_segments: Vec<VisibleCurveSegment>,
    pub polyline_points: Vec<[f32; 2]>,
    pub m4_strips: Vec<VisibleM4Strip>,
    pub m4_points: Vec<[f32; 2]>,
    pub graph_keys: Vec<VisibleGraphKey>,
    pub tangent_handles: Vec<VisibleTangentHandle>,
    pub clips: Vec<VisibleClip>,
    pub clip_media_segments: Vec<VisibleClipMediaSegment>,
    pub crossfades: Vec<VisibleCrossfade>,
    pub markers: Vec<VisibleMarker>,
    pub y_axis_info: YAxisInfo,
    pub playhead_x_px: f32,
    pub loop_range_x_px: Option<(f32, f32)>,
    pub snap_guides_px: Vec<VisibleSnapGuide>,
    pub selection_rect: Option<SelectionRectPx>,
    pub retime_cage_px: Option<VisibleRetimeCage>,
    pub ripple_ghosts_px: Vec<VisibleRippleGhost>,
    pub(super) scratch_ticks: Vec<SummaryTick>,
    pub(super) scratch_buckets: Vec<DensityBucket>,
    pub(super) scratch_key_order: Vec<usize>,
    pub(super) scratch_curve_ranges: Vec<CurveRange>,
    scratch_selected_keys: Vec<(TrackId, KeyId)>,
}

impl TimelineViewSnapshot {
    /// Returns the media spans of a clip in this snapshot, ordered from left to right.
    /// Projection retains the first 64 spans when more fit inside the visible clip.
    pub fn clip_media_segments(&self, clip: &VisibleClip) -> &[VisibleClipMediaSegment] {
        let start = clip.media_segment_start;
        let end = start.saturating_add(clip.media_segment_len);
        self.clip_media_segments.get(start..end).unwrap_or_default()
    }

    /// Discards projected contents and retains every allocation for reuse.
    pub fn clear(&mut self) {
        self.identity = None;
        self.view_stamp = None;
        self.dependencies = None;
        self.projected_playhead = TickReal::ZERO;
        self.ruler_ticks.clear();
        self.visible_rows.clear();
        self.dopesheet_keys.clear();
        self.summary_keys.clear();
        self.density_spans.clear();
        self.curve_segments.clear();
        self.polyline_points.clear();
        self.m4_strips.clear();
        self.m4_points.clear();
        self.graph_keys.clear();
        self.tangent_handles.clear();
        self.clips.clear();
        self.clip_media_segments.clear();
        self.crossfades.clear();
        self.markers.clear();
        self.y_axis_info.effective_mode = YAxisMode::Raw;
        self.y_axis_info.unit = None;
        self.y_axis_info.min_label = 0.0;
        self.y_axis_info.max_label = 0.0;
        self.y_axis_info.normalization_ranges.clear();
        self.playhead_x_px = 0.0;
        self.loop_range_x_px = None;
        self.snap_guides_px.clear();
        self.selection_rect = None;
        self.retime_cage_px = None;
        self.ripple_ghosts_px.clear();
        self.scratch_ticks.clear();
        self.scratch_buckets.clear();
        self.scratch_key_order.clear();
        self.scratch_curve_ranges.clear();
        self.scratch_selected_keys.clear();
    }
}

fn resolve_identity(doc: &TimelineDoc, read_view: ReadView) -> Result<SnapshotIdentity> {
    let read_view = match read_view {
        ReadView::Committed => ReadView::Committed,
        ReadView::Preview(lease) => {
            doc.validate_lease(lease)?;
            read_view
        }
        ReadView::ActivePreview => doc
            .preview()
            .active_lease()
            .map_or(ReadView::Committed, ReadView::Preview),
    };
    Ok(SnapshotIdentity {
        instance_id: doc.instance_id(),
        doc_id: doc.doc_id(),
        history_head: doc.history_head(),
        publish_rev: doc.publish_rev(),
        preview_seq: doc.preview_seq(),
        read_view,
    })
}

/// Updates a session projection. Unchanged panes and pure playhead movement take constant
/// time. All other transitions use the reference projection and reuse its storage.
pub fn update_view_snapshot(
    doc: &mut TimelineDoc,
    session: &TimelineSession,
    snapshot: &mut TimelineViewSnapshot,
) -> Result<UpdatedLayers> {
    let validated = session
        .check_document(doc)
        .and_then(|()| TimeWindow::new(&session.viewport))
        .and_then(|window| Ok((window, resolve_identity(doc, session.read_view())?)));
    let (window, identity) = match validated {
        Ok(pair) => pair,
        Err(error) => {
            snapshot.clear();
            return Err(error);
        }
    };
    session.refresh_cage(doc);
    let stamp = ViewStamp {
        session_id: session.id(),
        document: doc.revisions(),
        view: session.revisions(),
    };
    let dependencies = (session.runtime_token(), session.projection_dependencies());
    if snapshot.identity == Some(identity)
        && snapshot.dependencies == Some(dependencies)
        && let Some(mut old) = snapshot.view_stamp
    {
        let playhead = old.view.playhead != stamp.view.playhead
            || snapshot.projected_playhead != session.playback.playhead;
        old.view.playhead = stamp.view.playhead;
        if old == stamp {
            if playhead {
                snapshot.playhead_x_px = finite_pixel(window.x(session.playback.playhead));
                snapshot.projected_playhead = session.playback.playhead;
            }
            snapshot.view_stamp = Some(stamp);
            return Ok(UpdatedLayers {
                playhead,
                ..UpdatedLayers::default()
            });
        }
    }
    build_view_snapshot(
        doc,
        identity.read_view,
        &session.viewport,
        &session.overlay_input(),
        snapshot,
    )?;
    snapshot.view_stamp = Some(stamp);
    snapshot.dependencies = Some(dependencies);
    snapshot.projected_playhead = session.playback.playhead;
    Ok(UpdatedLayers {
        ruler: true,
        rows: true,
        geometry: true,
        curves: true,
        playhead: true,
        overlay: true,
    })
}

/// Rebuilds the view from the requested publication and preview lease.
///
/// The mutable document borrow is used to refresh lazy curve envelope caches. It is
/// released before the caller renders the snapshot. On error the snapshot is empty.
pub fn build_view_snapshot(
    doc: &mut TimelineDoc,
    read_view: ReadView,
    viewport: &Viewport2D,
    overlay: &ViewOverlayInput<'_>,
    snapshot: &mut TimelineViewSnapshot,
) -> Result<()> {
    snapshot.clear();
    let result = build(doc, read_view, viewport, overlay, snapshot);
    if result.is_err() {
        snapshot.clear();
    }
    result
}

fn build(
    doc: &mut TimelineDoc,
    read_view: ReadView,
    viewport: &Viewport2D,
    overlay: &ViewOverlayInput<'_>,
    snapshot: &mut TimelineViewSnapshot,
) -> Result<()> {
    let identity = resolve_identity(doc, read_view)?;
    let read_view = identity.read_view;
    let window = TimeWindow::new(viewport)?;

    RulerSolver.solve(
        doc.timebase(),
        viewport.ruler_mode,
        window.min,
        window.max,
        viewport.canvas_px.0,
        &mut snapshot.ruler_ticks,
    )?;

    let mut selected = core::mem::take(&mut snapshot.scratch_selected_keys);
    let keys = if overlay.selected_keys.is_sorted() {
        overlay.selected_keys
    } else {
        selected.extend_from_slice(overlay.selected_keys);
        selected.sort_unstable();
        &selected
    };
    let input = ProjectionInput {
        window,
        overlay,
        keys,
        read_view,
    };
    let result = project_panes(doc, viewport, input, snapshot);
    selected.clear();
    snapshot.scratch_selected_keys = selected;
    result?;
    snapshot.identity = Some(identity);
    Ok(())
}

fn project_panes(
    doc: &mut TimelineDoc,
    viewport: &Viewport2D,
    input: ProjectionInput<'_>,
    snapshot: &mut TimelineViewSnapshot,
) -> Result<()> {
    let panes = viewport.pane_y_ranges();
    if panes.dopesheet.is_some_and(|(top, bottom)| top < bottom) {
        super::summary::project(doc, input, viewport, snapshot)?;
    }
    let y_mode = match viewport.mode {
        ViewMode::DopeSheet => YAxisMode::Raw,
        ViewMode::GraphEditor { y_mode } | ViewMode::Split { y_mode, .. } => y_mode,
    };
    let axis = if let Some((top, bottom)) = panes.graph.filter(|(top, bottom)| top < bottom) {
        Some(super::graph::project(
            doc,
            input,
            y_mode,
            [viewport.value_min, viewport.value_max],
            (top, bottom),
            snapshot,
        )?)
    } else {
        None
    };
    project_overlays(input, axis, snapshot);
    Ok(())
}

fn project_overlays(
    input: ProjectionInput<'_>,
    axis: Option<YProjection>,
    snapshot: &mut TimelineViewSnapshot,
) {
    let window = input.window;
    let overlay = input.overlay;
    snapshot.playhead_x_px = finite_pixel(window.x(overlay.playhead));
    snapshot.loop_range_x_px = overlay.loop_range.and_then(|range| window.range_x(range));
    snapshot
        .snap_guides_px
        .extend(overlay.snap_guides.iter().filter_map(|guide| {
            let time = guide.tick.into();
            window.contains(time).then(|| VisibleSnapGuide {
                tick: guide.tick,
                x_px: window.visible_x(time),
                kind: guide.kind,
            })
        }));
    snapshot.selection_rect = overlay.selection_rect;
    snapshot.retime_cage_px = overlay.retime_cage.map(|cage| VisibleRetimeCage {
        x0: finite_pixel(window.x(cage.min_tick.into())),
        x1: finite_pixel(window.x(cage.max_tick.into())),
        pivot_x_px: finite_pixel(window.x(cage.pivot_tick.into())),
        y_range_px: axis
            .zip(cage.min_val.zip(cage.max_val))
            .and_then(|(axis, (min, max))| {
                (min.is_finite() && max.is_finite())
                    .then(|| (finite_pixel(axis.y(max)), finite_pixel(axis.y(min))))
            }),
    });
    snapshot
        .ripple_ghosts_px
        .extend(overlay.ripple_ghosts.iter().filter_map(|ghost| {
            let (x0, x1) = window.range_x(ghost.range)?;
            let row = snapshot
                .visible_rows
                .iter()
                .find(|row| row.track_id == ghost.track_id)?;
            Some(VisibleRippleGhost {
                track_id: ghost.track_id,
                clip_id: ghost.clip_id,
                x0,
                x1,
                row_y: row.row_y_px,
                height: row.height_px,
            })
        }));
}

#[derive(Clone, Copy)]
pub(super) struct ProjectionInput<'a> {
    pub window: TimeWindow,
    pub overlay: &'a ViewOverlayInput<'a>,
    keys: &'a [(TrackId, KeyId)],
    pub read_view: ReadView,
}

impl<'a> ProjectionInput<'a> {
    pub fn selected_keys(self, track: TrackId) -> &'a [(TrackId, KeyId)] {
        let start = self.keys.partition_point(|key| key.0 < track);
        let end = self.keys.partition_point(|key| key.0 <= track);
        &self.keys[start..end]
    }

    pub fn key_selected(self, track: TrackId, key: KeyId) -> bool {
        self.keys.binary_search(&(track, key)).is_ok()
    }
}

#[derive(Clone, Copy)]
pub(super) struct TimeWindow {
    pub min: TickReal,
    pub max: TickReal,
    pub width: f64,
    pub px_per_tick: f64,
}

impl TimeWindow {
    pub fn new(viewport: &Viewport2D) -> Result<Self> {
        let min = viewport.time_min;
        let max = viewport.time_max()?;
        let width = f64::from(viewport.canvas_px.0);
        Ok(Self {
            min,
            max,
            width,
            px_per_tick: width / max.diff_f64(min),
        })
    }

    pub fn contains(self, time: TickReal) -> bool {
        self.min <= time && time <= self.max
    }

    pub fn x(self, time: TickReal) -> f64 {
        time.diff_f64(self.min) * self.px_per_tick
    }

    pub fn visible_x(self, time: TickReal) -> f32 {
        self.x(time).clamp(0.0, self.width) as f32
    }

    pub fn key_indices(self, times: &[Tick]) -> Range<usize> {
        let first = times.partition_point(|&tick| TickReal::from_tick(tick) < self.min);
        let end = times.partition_point(|&tick| TickReal::from_tick(tick) <= self.max);
        first..end
    }

    pub fn intersect(self, range: TickRange) -> Option<(TickReal, TickReal)> {
        let start = TickReal::from_tick(range.start());
        if range.is_empty() {
            return self.contains(start).then_some((start, start));
        }
        let min = start.max(self.min);
        let max = TickReal::from_tick(range.end()).min(self.max);
        (min < max).then_some((min, max))
    }

    pub fn range_x(self, range: TickRange) -> Option<(f32, f32)> {
        let (min, max) = self.intersect(range)?;
        Some((self.visible_x(min), self.visible_x(max)))
    }
}

pub(super) fn finite_pixel(value: f64) -> f32 {
    let max = f64::from(f32::MAX);
    value.clamp(-max, max) as f32
}
