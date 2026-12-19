use alloc::vec::Vec;
use core::ops::Range;

use super::PaneRows;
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
use crate::transaction::{ChangeScope, TrackChangeMask as Mask};
use crate::{DocumentRevisions, PublicationStamp, SessionId};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectionDamage {
    Rows,
    Track(TrackId),
    Styles,
    Handles(TrackId),
    Transform,
    Overlay,
    Playhead,
    FullRebuild,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewUpdate<'a> {
    pub identity: SnapshotIdentity,
    pub layers: UpdatedLayers,
    pub damage: &'a [ProjectionDamage],
    pub full_rebuild: bool,
}

impl UpdatedLayers {
    pub fn or_assign(&mut self, other: Self) {
        self.ruler |= other.ruler;
        self.rows |= other.rows;
        self.geometry |= other.geometry;
        self.curves |= other.curves;
        self.playhead |= other.playhead;
        self.overlay |= other.overlay;
    }

    pub const ALL: Self = Self {
        ruler: true,
        rows: true,
        geometry: true,
        curves: true,
        playhead: true,
        overlay: true,
    };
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
    pub envelope: crate::TransitionEnvelope,
    /// Whole ticks from the overlap start to the first visible position.
    pub visible_offset: Tick,
    pub transition_id: TransitionId,
    pub track_id: TrackId,
    pub x0: f32,
    pub x1: f32,
    pub row_y: f32,
    pub height: f32,
    pub curve: TransitionCurve,
}

impl VisibleCrossfade {
    /// Sample the right clip at a fraction of the visible span. Keep the
    /// overlap-local origin in fixed point, even for a deeply trimmed fade.
    pub fn right_weight(&self, viewport: &Viewport2D, right_clip: ClipId, fraction: f64) -> f64 {
        let offset = TickReal::from_tick(self.visible_offset);
        let sub_tick = if self.x0 == 0. {
            viewport.time_min.0 - TickReal::from_tick(viewport.time_min.floor_tick()).0
        } else {
            0
        };
        let ticks = f64::from(self.x1 - self.x0) * fraction / viewport.px_per_tick();
        let elapsed = TickReal::try_from_f64(ticks).unwrap_or(TickReal(i128::MAX));
        let local = TickReal((offset.0 + sub_tick).saturating_add(elapsed.0));
        let rising = self.envelope.evaluate_rising_weight(local);
        if self.envelope.rising_clip == right_clip {
            rising
        } else {
            1. - rising
        }
    }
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
    standalone_rows: PaneRows,
    // Each visible row owns consecutive keys, summaries, densities, clips, media, fades and markers.
    pub(super) row_sizes: Vec<[usize; 7]>,
    pub(super) segment_spans: Vec<Option<usize>>,
    pub(super) scratch_handles: Vec<VisibleTangentHandle>,
    pub(super) damage: Vec<ProjectionDamage>,
    pub(super) dirty_tracks: Vec<TrackId>,
    preview_tracks: Vec<TrackId>,
    reflow_tracks: Vec<TrackId>,
    last_structure: Vec<(crate::model::TopologyNode, UnitTag)>,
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
    pub fn damage(&self) -> &[ProjectionDamage] {
        &self.damage
    }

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
        self.row_sizes.clear();
        self.segment_spans.clear();
        self.scratch_handles.clear();
        self.damage.clear();
        self.dirty_tracks.clear();
        self.preview_tracks.clear();
        self.reflow_tracks.clear();
        self.last_structure.clear();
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

impl SnapshotIdentity {
    fn publication(self) -> PublicationStamp {
        PublicationStamp {
            document: crate::DocumentStamp {
                instance_id: self.instance_id,
                doc_id: self.doc_id,
                history_head: self.history_head,
            },
            publish_rev: self.publish_rev,
        }
    }

    fn preview_key(self) -> Option<(ReadView, u64)> {
        (self.read_view != ReadView::Committed).then_some((self.read_view, self.preview_seq))
    }
}

/// Replace one flat track slice with the freshly projected tail, retaining the allocation.
pub(super) fn replace_tail<T: Copy>(data: &mut Vec<T>, offset: usize, old: usize, before: usize) {
    let added = data.len() - before;
    if added == old {
        data.copy_within(before.., offset);
        data.truncate(before);
    } else {
        data[offset..].rotate_right(added);
        data.drain(offset + added..offset + added + old);
    }
}

pub fn update_view_snapshot(
    doc: &mut TimelineDoc,
    session: &TimelineSession,
    snapshot: &mut TimelineViewSnapshot,
) -> Result<UpdatedLayers> {
    Ok(update_view_snapshot_detailed(doc, session, snapshot)?.layers)
}

/// Returns borrowed renderer damage together with the current public identity.
pub fn update_view_snapshot_detailed<'a>(
    doc: &mut TimelineDoc,
    session: &TimelineSession,
    snapshot: &'a mut TimelineViewSnapshot,
) -> Result<ViewUpdate<'a>> {
    update_view_snapshot_with_changes(doc, session, snapshot, core::iter::empty())
}

/// A discontinuous publication chain invalidates the retained projection.
pub fn update_view_snapshot_with_changes<'a, 'c>(
    doc: &mut TimelineDoc,
    session: &TimelineSession,
    snapshot: &'a mut TimelineViewSnapshot,
    changes: impl IntoIterator<Item = ChangeScope<'c>>,
) -> Result<ViewUpdate<'a>> {
    let (identity, layers) = match update(doc, session, snapshot, changes) {
        Ok(result) => result,
        Err(err) => {
            snapshot.clear();
            return Err(err);
        }
    };
    Ok(ViewUpdate {
        identity,
        layers,
        damage: &snapshot.damage,
        full_rebuild: snapshot.damage == [ProjectionDamage::FullRebuild],
    })
}

#[derive(Default)]
struct Invalidation {
    clear_graph: bool,
    rows: bool,
    layout: bool,
    curves: bool,
    geometry: bool,
    styles: bool,
    graph_styles: bool,
    selection: bool,
    ruler: bool,
    transform: bool,
    playhead: bool,
    overlay: bool,
}

impl TimelineViewSnapshot {
    fn dirty(&mut self, doc: &TimelineDoc, track: TrackId) {
        self.dirty_tracks.push(track);
        self.dirty_tracks.extend(doc.ancestors_of(track));
        self.dirty_tracks.extend(
            doc.warp_dependents(track)
                .filter_map(|id| doc.clip_owner(id)),
        );
    }

    fn capture_reflow(&mut self, doc: &TimelineDoc, session: &TimelineSession) {
        self.reflow_tracks.clear();
        self.reflow_tracks
            .extend(session.live_reflow_clips().iter().map(|clip| clip.track_id));
        self.reflow_tracks.extend(
            session
                .live_reflow_markers()
                .iter()
                .filter_map(|&(id, _)| doc.marker_owner(id)),
        );
        self.reflow_tracks.sort_unstable();
        self.reflow_tracks.dedup();
    }

    fn capture_preview(&mut self, doc: &TimelineDoc, identity: SnapshotIdentity) {
        self.preview_tracks.clear();
        if identity.preview_key().is_some() {
            self.preview_tracks
                .extend(doc.tracks().filter_map(|(id, entry)| {
                    (matches!(entry.kind(), crate::model::TrackKind::Curve(_))
                        && matches!(
                            doc.resolve_curve_track(id, identity.read_view),
                            Ok(crate::model::preview::ResolvedCurveTrack::Preview(_))
                        ))
                    .then_some(id)
                }));
        }
    }

    fn capture_structure(&mut self, doc: &TimelineDoc, rows: &PaneRows) {
        self.last_structure.clear();
        self.last_structure
            .extend(rows.topology.nodes().iter().map(|&node| {
                (
                    node,
                    doc.track(node.track)
                        .expect("indexed track")
                        .properties()
                        .unit,
                )
            }));
    }
}

fn update<'c>(
    doc: &mut TimelineDoc,
    session: &TimelineSession,
    out: &mut TimelineViewSnapshot,
    changes: impl IntoIterator<Item = ChangeScope<'c>>,
) -> Result<(SnapshotIdentity, UpdatedLayers)> {
    session.check_document(doc)?;
    let vp = &session.viewport;
    let window = TimeWindow::new(vp)?;
    let identity = resolve_identity(doc, session.read_view())?;
    session.refresh_cage(doc);
    let stamp = ViewStamp {
        session_id: session.id(),
        document: doc.revisions(),
        view: session.revisions(),
    };
    let state = session.projection_dependencies();
    let token = session.runtime_token();
    out.damage.clear();
    out.dirty_tracks.clear();
    let previous = out
        .identity
        .zip(out.view_stamp)
        .zip(out.dependencies)
        .filter(|((id, _), (owner, _))| {
            *owner == token
                && id.instance_id == identity.instance_id
                && id.doc_id == identity.doc_id
        });
    let mut flags = Invalidation::default();
    let mut full = previous.is_none();
    let rows = session.indexed_rows(doc);
    if let Some(((id, stamp_before), (_, old))) = previous {
        let x = old.viewport.time_min != vp.time_min
            || old.viewport.time_spanned.to_bits() != vp.time_spanned.to_bits()
            || old.viewport.canvas_px.0.to_bits() != vp.canvas_px.0.to_bits();
        let y = old.viewport.layout != vp.layout
            || old.viewport.canvas_px.1.to_bits() != vp.canvas_px.1.to_bits()
            || old.viewport.mode != vp.mode;
        let scroll = old.viewport.scroll_y_px.to_bits() != vp.scroll_y_px.to_bits()
            && vp.pane_y_ranges().dopesheet.is_some();
        let axis = old.viewport.value_min.to_bits() != vp.value_min.to_bits()
            || old.viewport.value_max.to_bits() != vp.value_max.to_bits();
        flags.layout = y
            || stamp_before.view.visibility != stamp.view.visibility
            || old.visibility != state.visibility;
        flags.transform = x || y || axis;
        flags.clear_graph =
            old.viewport.pane_y_ranges().graph.is_some() && vp.pane_y_ranges().graph.is_none();
        flags.ruler = x
            || old.viewport.ruler_mode != vp.ruler_mode
            || stamp_before.document.timebase != stamp.document.timebase;
        flags.playhead = x || out.projected_playhead != session.playback.playhead;
        flags.selection = old.selection != state.selection;
        flags.graph_styles = flags.selection || old.overlay.hover_key != state.overlay.hover_key;
        flags.styles = flags.graph_styles || old.overlay.hover_clip != state.overlay.hover_clip;
        flags.overlay = flags.transform || scroll || old.overlay != state.overlay;
        if flags.layout
            && (!out.ripple_ghosts_px.is_empty()
                || !session.overlay_input().ripple_ghosts.is_empty())
        {
            flags.overlay = true;
        }
        flags.curves = x || axis || old.overlay.locks != state.overlay.locks;
        flags.geometry = x || scroll;
        if (old.overlay.reflow || state.overlay.reflow)
            && old.overlay.placements != state.overlay.placements
        {
            out.dirty_tracks.extend_from_slice(&out.reflow_tracks);
            out.capture_reflow(doc, session);
            out.dirty_tracks.extend_from_slice(&out.reflow_tracks);
        }
        flags.rows = scroll;
        let mut cursor = id.publication();
        let mut supplied = false;
        for change in changes {
            if cursor != change.before {
                full = true;
                break;
            }
            supplied = true;
            cursor = change.after;
            flags.layout |= !change.changes.rows.is_empty();
            flags.ruler |= change.changes.timebase_changed;
            for item in &change.changes.tracks {
                let mask = item.mask;
                flags.rows |= rows.expanded.row_of_track(item.track).is_some();
                flags.layout |= mask.intersects(Mask::HIERARCHY | Mask::FLAGS)
                    || (mask.contains(Mask::NAME) && !session.track_filter.name_query.is_empty())
                    || (session.track_filter.animated_only || session.track_filter.selected_only)
                        && mask != Mask::NAME;
                flags.curves |= mask.contains(Mask::UNIT);
                if mask.intersects(
                    Mask::KEY_TIME
                        | Mask::KEY_VALUE
                        | Mask::TANGENT
                        | Mask::INTERPOLATION
                        | Mask::MODIFIERS
                        | Mask::CLIP_PLACEMENT
                        | Mask::MEDIA_MAPPING
                        | Mask::TRANSITION
                        | Mask::MARKER
                        | Mask::LINK_MEMBERSHIP
                        | Mask::CHANNEL_GROUP
                        | Mask::BINDING,
                ) {
                    out.dirty(doc, item.track);
                }
            }
        }
        if supplied {
            full |= cursor != identity.publication();
        } else if !full && cursor != identity.publication() {
            let structure = stamp_before.document.structure != stamp.document.structure;
            let data = stamp_before.document.data != stamp.document.data;
            flags.rows |= structure || data;
            flags.layout |= session.track_filter.is_active()
                || structure
                    && !out
                        .last_structure
                        .iter()
                        .copied()
                        .eq(rows.topology.nodes().iter().map(|&node| {
                            (
                                node,
                                doc.track(node.track)
                                    .expect("indexed track")
                                    .properties()
                                    .unit,
                            )
                        }));
            if data {
                for (track, _) in doc.tracks() {
                    out.dirty_tracks.push(track);
                }
            }
        }
        if !full && id.preview_key() != identity.preview_key() {
            if id.read_view == identity.read_view
                && let Some(scope) = doc.preview().change_scope()
                && id.preview_seq.checked_add(1) == Some(identity.preview_seq)
            {
                for item in &scope.dirty_tracks {
                    out.dirty(doc, item.track);
                }
            } else {
                for i in 0..out.preview_tracks.len() {
                    out.dirty(doc, out.preview_tracks[i]);
                }
                out.capture_preview(doc, identity);
                for i in 0..out.preview_tracks.len() {
                    out.dirty(doc, out.preview_tracks[i]);
                }
            }
        }
    }
    if full {
        build_view_snapshot(doc, session.read_view(), vp, &session.overlay_input(), out)?;
        out.capture_reflow(doc, session);
        out.capture_preview(doc, identity);
        out.damage.push(ProjectionDamage::FullRebuild);
        out.capture_structure(doc, &rows);
        out.view_stamp = Some(stamp);
        out.dependencies = Some((token, state));
        out.projected_playhead = session.playback.playhead;
        return Ok((identity, UpdatedLayers::ALL));
    }
    let layers = {
        out.dirty_tracks.sort_unstable();
        out.dirty_tracks.dedup();
        let panes = vp.pane_y_ranges();
        let sheet = panes.dopesheet.is_some();
        let graph = panes.graph.is_some();
        let dirty_graph = graph
            && out
                .dirty_tracks
                .iter()
                .any(|&id| rows.expanded.is_visible_curve(id));
        let dirty_sheet = !out.dirty_tracks.is_empty()
            && sheet
            && out
                .visible_rows
                .iter()
                .any(|row| out.dirty_tracks.binary_search(&row.track_id).is_ok());
        UpdatedLayers {
            ruler: flags.ruler,
            rows: flags.layout || flags.rows,
            geometry: flags.styles
                || (sheet && (flags.layout || flags.geometry))
                || dirty_sheet
                || (graph && (flags.curves || flags.layout))
                || dirty_graph,
            curves: flags.clear_graph || (graph && (flags.curves || flags.layout)) || dirty_graph,
            playhead: flags.playhead,
            overlay: flags.overlay
                || (graph
                    && (flags.curves || flags.layout || dirty_graph)
                    && session.overlay_input().retime_cage.is_some())
                || (flags.layout && !session.overlay_input().ripple_ghosts.is_empty()),
        }
    };
    if out
        .view_stamp
        .is_none_or(|s| s.document.structure != stamp.document.structure)
    {
        out.capture_structure(doc, &rows);
    }
    if layers.ruler {
        RulerSolver.solve(
            doc.timebase(),
            vp.ruler_mode,
            window.min,
            window.max,
            vp.canvas_px.0,
            &mut out.ruler_ticks,
        )?;
    }
    if layers.playhead {
        out.playhead_x_px = finite_pixel(window.x(session.playback.playhead));
    }
    if layers.rows {
        out.damage.push(ProjectionDamage::Rows);
    }
    if flags.transform
        || flags.ruler
        || (flags.curves && out.dirty_tracks.is_empty() && layers.curves)
    {
        out.damage.push(ProjectionDamage::Transform);
    }
    for &track in &out.dirty_tracks {
        if rows.expanded.is_visible_curve(track) && vp.pane_y_ranges().graph.is_some()
            || out.visible_rows.iter().any(|row| row.track_id == track)
        {
            out.damage.push(ProjectionDamage::Track(track));
        }
    }
    if flags.styles {
        out.damage.push(ProjectionDamage::Styles);
    }
    if layers.rows || layers.geometry || layers.curves || layers.overlay {
        let overlay = session.overlay_input();
        let mut selected = core::mem::take(&mut out.scratch_selected_keys);
        let keys = if layers.geometry || layers.curves {
            sorted_keys(&overlay, &mut selected)
        } else {
            &[]
        };
        let input = ProjectionInput {
            window,
            overlay: &overlay,
            keys,
            read_view: identity.read_view,
            rows: &rows,
        };
        let result = render(doc, vp, input, out, layers, &flags, false);
        selected.clear();
        out.scratch_selected_keys = selected;
        result?;
    }
    if layers.overlay {
        out.damage.push(ProjectionDamage::Overlay);
    }
    if layers.playhead {
        out.damage.push(ProjectionDamage::Playhead);
    }
    out.identity = Some(identity);
    out.view_stamp = Some(stamp);
    out.dependencies = Some((token, state));
    out.projected_playhead = session.playback.playhead;
    Ok((identity, layers))
}

fn sorted_keys<'a>(
    overlay: &ViewOverlayInput<'a>,
    selected: &'a mut Vec<(TrackId, KeyId)>,
) -> &'a [(TrackId, KeyId)] {
    if overlay.selected_keys.is_sorted() {
        overlay.selected_keys
    } else {
        selected.extend_from_slice(overlay.selected_keys);
        selected.sort_unstable();
        selected
    }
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

    let mut rows = core::mem::take(&mut snapshot.standalone_rows);
    rows.rebuild(doc, overlay);
    let mut selected = core::mem::take(&mut snapshot.scratch_selected_keys);
    let keys = sorted_keys(overlay, &mut selected);
    let input = ProjectionInput {
        window,
        overlay,
        keys,
        read_view,
        rows: &rows,
    };
    snapshot.playhead_x_px = finite_pixel(window.x(overlay.playhead));
    let result = render(
        doc,
        viewport,
        input,
        snapshot,
        UpdatedLayers::ALL,
        &Invalidation::default(),
        true,
    );
    snapshot.standalone_rows = rows;
    selected.clear();
    snapshot.scratch_selected_keys = selected;
    result?;
    snapshot.identity = Some(identity);
    Ok(())
}

fn render(
    doc: &mut TimelineDoc,
    viewport: &Viewport2D,
    input: ProjectionInput<'_>,
    snapshot: &mut TimelineViewSnapshot,
    layers: UpdatedLayers,
    flags: &Invalidation,
    full: bool,
) -> Result<()> {
    let panes = viewport.pane_y_ranges();
    let sheet = panes.dopesheet.is_some_and(|(a, b)| a < b);
    if layers.rows {
        snapshot.visible_rows.clear();
        if sheet {
            super::summary::project_rows(
                doc,
                viewport,
                input.overlay,
                &mut snapshot.visible_rows,
                Some(input.rows),
            )?;
        }
    }
    let redraw_sheet = full || flags.geometry || flags.layout;
    if redraw_sheet {
        snapshot.row_sizes.clear();
        snapshot.dopesheet_keys.clear();
        snapshot.summary_keys.clear();
        snapshot.density_spans.clear();
        snapshot.clips.clear();
        snapshot.clip_media_segments.clear();
        snapshot.crossfades.clear();
        snapshot.markers.clear();
    }
    if sheet && (redraw_sheet || !snapshot.dirty_tracks.is_empty()) {
        super::summary::project(doc, input, snapshot, !redraw_sheet)?;
    }
    if sheet && flags.styles && !redraw_sheet {
        super::summary::restyle(doc, input, snapshot, flags.selection)?;
    }
    if sheet && flags.selection && !layers.rows {
        for row in &mut snapshot.visible_rows {
            row.selected = input.overlay.selected_tracks.contains(&row.track_id);
        }
    }
    let redraw_graph = full || flags.layout || flags.curves;
    if redraw_graph {
        snapshot.scratch_curve_ranges.clear();
        snapshot.curve_segments.clear();
        snapshot.segment_spans.clear();
        snapshot.m4_points.clear();
        snapshot.m4_strips.clear();
        snapshot.polyline_points.clear();
        snapshot.graph_keys.clear();
        snapshot.tangent_handles.clear();
        snapshot.y_axis_info.normalization_ranges.clear();
        snapshot.y_axis_info.effective_mode = YAxisMode::Raw;
        snapshot.y_axis_info.unit = None;
        snapshot.y_axis_info.min_label = 0.;
        snapshot.y_axis_info.max_label = 0.;
    }
    if layers.curves
        && let Some(pane) = panes.graph.filter(|(a, b)| a < b)
    {
        let mode = match viewport.mode {
            ViewMode::DopeSheet => YAxisMode::Raw,
            ViewMode::GraphEditor { y_mode } | ViewMode::Split { y_mode, .. } => y_mode,
        };
        super::graph::project(
            doc,
            input,
            mode,
            [viewport.value_min, viewport.value_max],
            pane,
            snapshot,
            !redraw_graph,
        )?;
    }
    let axis = super::graph::cached_axis(viewport, snapshot);
    if !redraw_graph
        && flags.graph_styles
        && let Some(axis) = axis
    {
        super::graph::restyle(doc, input, axis, snapshot, flags.selection)?;
    }
    if layers.overlay {
        snapshot.snap_guides_px.clear();
        snapshot.ripple_ghosts_px.clear();
        project_overlays(input, axis, snapshot);
    }
    Ok(())
}

fn project_overlays(
    input: ProjectionInput<'_>,
    axis: Option<YProjection>,
    snapshot: &mut TimelineViewSnapshot,
) {
    let window = input.window;
    let overlay = input.overlay;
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
    pub rows: &'a PaneRows,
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
