use alloc::vec::Vec;
use core::ops::Range;
use core::sync::atomic::AtomicU64;

use super::PaneRows;
use crate::curve::{Interpolation, TangentMode};
use crate::error::Result;
use crate::id::{
    ClipId, DocId, HistoryHeadId, InstanceId, KeyId, MarkerId, PayloadId, TrackId, TransitionId,
};
use crate::interaction::{CursorHint, SnapTargetId, TimelineSession, session::state::ViewState};
use crate::model::{
    ChannelRole, ClipLoopMode, TimelineDoc, TransitionCurve, UnitTag, preview::ReadView,
};
use crate::time::{
    Tick, TickRange, TickReal,
    ruler::{RulerSolver, RulerTick},
};
use crate::transaction::{ChangeScope, TrackChangeMask as Mask};
use crate::{DocumentRevisions, PublicationStamp, SessionId};

use super::ValueAxis;
use super::graph::CurveRange;
use super::summary::{DensityBucket, RowMetrics, SummaryTick};
use super::{
    SelectionRectPx, SnapTargetKind, ValueSnapKind, ViewMode, ViewOverlayInput, Viewport2D,
    YAxisMode,
};

fn next_snapshot_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    crate::id::next_identity(&NEXT).expect("snapshot identities exhausted")
}

/// Monotonic, anti-ABA per-layer revisions stored directly on [`TimelineViewSnapshot`].
///
/// Retained hosts can O(1)-compare [`Self::static_content`] (or [`Self::non_playhead`])
/// across frames to skip draw-list rebuilds when only the playhead moves. Revisions never
/// reset to zero on [`TimelineViewSnapshot::clear`] or document reloads, and every fresh
/// snapshot receives a process-unique [`Self::snapshot_id`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayerRevisions {
    /// Process-unique identity of the owning [`TimelineViewSnapshot`] instance.
    pub snapshot_id: u64,
    pub ruler: u64,
    pub rows: u64,
    pub geometry: u64,
    pub curves: u64,
    pub selection: u64,
    pub hover: u64,
    pub controls: u64,
    pub overlay: u64,
    pub playhead: u64,
    /// Monotonic counter bumped whenever `ruler`, `rows`, `geometry`, or `curves` changes.
    pub static_content: u64,
    /// Aggregate revision of selection, hover, and controls.
    pub interaction: u64,
    /// Changes when the ordered identities of dense keys or handles change.
    pub control_storage: u64,
    /// Monotonic counter bumped whenever any layer other than `playhead` changes.
    pub non_playhead: u64,
    /// Monotonic counter bumped whenever flat primitive array offsets/indices are rebased.
    pub storage: u64,
}

impl Default for LayerRevisions {
    fn default() -> Self {
        Self {
            snapshot_id: next_snapshot_id(),
            ruler: 0,
            rows: 0,
            geometry: 0,
            curves: 0,
            selection: 0,
            hover: 0,
            controls: 0,
            overlay: 0,
            playhead: 0,
            static_content: 0,
            interaction: 0,
            control_storage: 0,
            non_playhead: 0,
            storage: 0,
        }
    }
}

impl LayerRevisions {
    fn inc(counter: &mut u64) {
        *counter = counter.checked_add(1).expect("layer revision exhausted");
    }

    pub(crate) fn bump(
        &mut self,
        layers: UpdatedLayers,
        storage_rebased: bool,
        control_rebased: bool,
    ) {
        if layers.ruler {
            Self::inc(&mut self.ruler);
        }
        if layers.rows {
            Self::inc(&mut self.rows);
        }
        if layers.geometry {
            Self::inc(&mut self.geometry);
        }
        if layers.curves {
            Self::inc(&mut self.curves);
        }
        if layers.selection {
            Self::inc(&mut self.selection);
        }
        if layers.hover {
            Self::inc(&mut self.hover);
        }
        if layers.controls {
            Self::inc(&mut self.controls);
        }
        if layers.overlay {
            Self::inc(&mut self.overlay);
        }
        if layers.playhead {
            Self::inc(&mut self.playhead);
        }
        let static_changed = layers.ruler || layers.rows || layers.geometry || layers.curves;
        if static_changed {
            Self::inc(&mut self.static_content);
        }
        let interaction = layers.selection || layers.hover || layers.controls;
        if interaction {
            Self::inc(&mut self.interaction);
        }
        if control_rebased {
            Self::inc(&mut self.control_storage);
        }
        if static_changed || interaction || layers.overlay {
            Self::inc(&mut self.non_playhead);
        }
        if storage_rebased {
            Self::inc(&mut self.storage);
        }
    }

    pub(crate) fn bump_all(&mut self) {
        self.bump(UpdatedLayers::ALL, true, true);
    }
}

/// Contiguous slice ranges into [`TimelineViewSnapshot`]'s flat dopesheet buffers for one visible row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowPrimitiveRanges {
    pub dopesheet_keys: Range<usize>,
    pub summary_keys: Range<usize>,
    pub density_spans: Range<usize>,
    pub clips: Range<usize>,
    pub clip_media_segments: Range<usize>,
    pub crossfades: Range<usize>,
    pub markers: Range<usize>,
    pub hold_spans: Range<usize>,
    pub clip_warp_points: Range<usize>,
    pub color_ramp_strips: Range<usize>,
    pub color_ramp_stops: Range<usize>,
    pub discrete_spans: Range<usize>,
}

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
    pub selection: bool,
    pub hover: bool,
    pub controls: bool,
    pub playhead: bool,
    pub overlay: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectionDamage {
    Rows,
    Layout,
    Track(TrackId),
    Styles,
    Handles(TrackId),
    Transform,
    StorageRebased,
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
        self.selection |= other.selection;
        self.hover |= other.hover;
        self.controls |= other.controls;
        self.overlay |= other.overlay;
    }

    pub const ALL: Self = Self {
        ruler: true,
        rows: true,
        geometry: true,
        curves: true,
        selection: true,
        hover: true,
        controls: true,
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
    /// Zero-based row index in the current filtered/expanded track tree (scroll-independent).
    pub row_index: u32,
    pub depth: usize,
    /// Scroll-independent top offset of the row from content origin `0.0`.
    pub content_y_px: f32,
    /// Top edge of the row in canvas pixels, before clipping to the pane.
    pub row_y_px: f32,
    pub height_px: f32,
    pub kind: VisibleTrackKind,
    pub collapsed: bool,
    pub muted: bool,
    /// True when this track or any ancestor has `TrackFlags::MUTE`.
    pub inherited_muted: bool,
    pub solo: bool,
    /// True when another non-muted track is solo-eligible and this non-muted track is not.
    pub solo_dimmed: bool,
    pub locked: bool,
    pub effective_locked: bool,
    /// True when this is a curve track with one or more active [`crate::curve::CurveModifier`]s.
    pub has_modifiers: bool,
    /// True when this track is pinned in the pane-local Graph Editor curve pin list.
    pub curve_pinned: bool,
    /// True when this row is frozen in the pane-local sticky top region above the scroll body.
    pub row_pinned: bool,
    /// True when this marker track carries [`crate::model::TrackFlags::RULER_PINNED`].
    pub ruler_pinned: bool,
    /// UTF-8 byte range `(start, end)` of the active `TrackFilter::name_query` match in the name.
    pub name_match: Option<(u32, u32)>,
    /// Unambiguous semantic axis or color channel role derived from document [`crate::model::ChannelGroup`]s.
    pub channel_role: Option<ChannelRole>,
    pub unit: UnitTag,
    pub color_token: u32,
}

/// Bit-packed 1-byte flags on [`VisibleKeyMarker`] (`KeyframeType` in bits `0..=2`,
/// `DUAL_VALUE` in bit `3`) keeping `size_of::<VisibleKeyMarker>() == 40`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KeyMarkerFlags(u8);

impl KeyMarkerFlags {
    const DUAL_VALUE: u8 = 1 << 3;

    #[inline]
    pub const fn new(key_type: crate::model::KeyframeType, has_dual_value: bool) -> Self {
        Self((key_type.as_u8() & 0x07) | if has_dual_value { Self::DUAL_VALUE } else { 0 })
    }

    #[inline]
    pub const fn key_type(self) -> crate::model::KeyframeType {
        match crate::model::KeyframeType::from_u8(self.0 & 0x07) {
            Some(kt) => kt,
            None => crate::model::KeyframeType::Keyframe,
        }
    }

    #[inline]
    pub const fn has_dual_value(self) -> bool {
        (self.0 & Self::DUAL_VALUE) != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleKeyMarker {
    pub track_id: TrackId,
    pub key_id: KeyId,
    pub row_index: u32,
    pub tick: Tick,
    pub x_px: f32,
    /// Center of the row in canvas pixels.
    pub row_y_px: f32,
    /// Glyph style. Quaternion slerp/squad use the linear/Bezier styles.
    pub interpolation: Interpolation,
    pub flags: KeyMarkerFlags,
}

const _: () = assert!(core::mem::size_of::<VisibleKeyMarker>() == 40);

impl VisibleKeyMarker {
    #[inline]
    pub const fn has_dual_value(self) -> bool {
        self.flags.has_dual_value()
    }

    #[inline]
    pub const fn key_type(self) -> crate::model::KeyframeType {
        self.flags.key_type()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SummaryKeyMarker {
    pub group_track_id: TrackId,
    pub row_index: u32,
    pub tick: Tick,
    pub x_px: f32,
    pub row_y_px: f32,
    pub key_count: usize,
    /// True when the owning group row is collapsed in the current view.
    pub collapsed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DensitySpan {
    pub track_id: TrackId,
    pub row_index: u32,
    pub row_y_px: f32,
    pub min_x_px: f32,
    pub max_x_px: f32,
    pub key_count: usize,
    /// Count divided by the largest occupied pixel bucket on this row.
    pub normalized_density: f32,
}

/// Object currently under the pointer, stored separately in [`InteractionSnapshot`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoverTarget {
    Key {
        track_id: TrackId,
        key_id: KeyId,
    },
    TangentHandle {
        track_id: TrackId,
        key_id: KeyId,
        side: TangentSide,
    },
    ClipBody {
        track_id: TrackId,
        clip_id: ClipId,
    },
    ClipEdge {
        track_id: TrackId,
        clip_id: ClipId,
        is_end: bool,
    },
    ClipFadeHandle {
        track_id: TrackId,
        clip_id: ClipId,
        side: crate::nle::FadeSide,
    },
    LoopRangeEdge {
        is_end: bool,
    },
    LoopRangeBody,
    WorkRangeEdge {
        is_end: bool,
    },
    WorkRangeBody,
    Marker {
        track_id: TrackId,
        marker_id: MarkerId,
    },
    MarkerEdge {
        track_id: TrackId,
        marker_id: MarkerId,
        is_end: bool,
    },
    ClipWarpKey {
        track_id: TrackId,
        clip_id: ClipId,
        warp_track_id: TrackId,
        key_id: KeyId,
    },
    Row {
        track_id: TrackId,
    },
}
impl HoverTarget {
    pub const fn key(self) -> Option<(TrackId, KeyId)> {
        match self {
            Self::Key { track_id, key_id }
            | Self::TangentHandle {
                track_id, key_id, ..
            } => Some((track_id, key_id)),
            _ => None,
        }
    }
    pub const fn clip_warp_key(self) -> Option<(TrackId, ClipId, TrackId, KeyId)> {
        match self {
            Self::ClipWarpKey {
                track_id,
                clip_id,
                warp_track_id,
                key_id,
            } => Some((track_id, clip_id, warp_track_id, key_id)),
            _ => None,
        }
    }
    pub const fn clip(self) -> Option<ClipId> {
        match self {
            Self::ClipBody { clip_id, .. }
            | Self::ClipEdge { clip_id, .. }
            | Self::ClipFadeHandle { clip_id, .. }
            | Self::ClipWarpKey { clip_id, .. } => Some(clip_id),
            _ => None,
        }
    }
}
/// Selection coverage for one group summary diamond in [`TimelineViewSnapshot::summary_keys`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SummarySelection {
    pub summary_index: u32,
    pub all_selected: bool,
    pub any_selected: bool,
}

/// O(1) flat-buffer indices for [`InteractionSnapshot::hovered`] in the current snapshot.
///
/// Populated alongside [`InteractionSnapshot::hovered`] so Pass-2 retained GPU and canvas
/// renderers can look up hovered geometry directly without scanning static arrays. In split
/// views, hovering a key or tangent handle can populate both Dope Sheet and Graph indices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HoveredIndices {
    /// Index into [`TimelineViewSnapshot::visible_rows`] when hovering a row.
    pub row: Option<u32>,
    /// Index into [`TimelineViewSnapshot::dopesheet_keys`].
    pub dopesheet_key: Option<u32>,
    /// Index into [`TimelineViewSnapshot::graph_keys`].
    pub graph_key: Option<u32>,
    /// Index into [`InteractionSnapshot::dense_graph_keys`].
    pub dense_graph_key: Option<u32>,
    /// Index into [`TimelineViewSnapshot::clips`].
    pub clip: Option<u32>,
    /// Index into [`TimelineViewSnapshot::markers`].
    pub marker: Option<u32>,
    /// Index into [`InteractionSnapshot::tangent_handles`].
    pub tangent_handle: Option<u32>,
}

/// Canvas-local vertical hover time guide stored in [`InteractionSnapshot`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HoverTimeCursor {
    pub tick: Tick,
    pub x_px: f32,
}

/// Snapped Razor / Blade cut-line preview projected into [`InteractionSnapshot`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleRazorGuide {
    pub tick: Tick,
    pub x_px: f32,
    pub y_top: f32,
    pub y_bottom: f32,
    pub all_tracks: bool,
    pub track_id: Option<TrackId>,
    pub clip_id: Option<ClipId>,
    pub allowed: bool,
}

/// Dynamic state for the current projection. Selection indices are sorted and
/// refer to the corresponding flat static buffer. Only selected summaries are stored.
#[derive(Debug, Default, PartialEq)]
pub struct InteractionSnapshot {
    pub hovered: Option<HoverTarget>,
    /// O(1) buffer indices matching [`Self::hovered`].
    pub hovered_indices: HoveredIndices,
    /// Canonical cursor hint mirrored from the owning session.
    pub cursor: CursorHint,
    /// Hovered timeline timestamp and pixel X coordinate for full-height hover guide rendering.
    pub hover_time: Option<HoverTimeCursor>,
    /// Active Razor / Blade snapped cut preview line (present only when `EditToolMode::Razor`).
    pub razor_guide: Option<VisibleRazorGuide>,
    pub selected_rows: Vec<u32>,
    pub selected_dopesheet_keys: Vec<u32>,
    pub selected_clips: Vec<u32>,
    pub selected_markers: Vec<u32>,
    pub selected_curve_segments: Vec<u32>,
    pub selected_graph_keys: Vec<u32>,
    pub selected_dense_graph_keys: Vec<u32>,
    pub summary_selections: Vec<SummarySelection>,
    /// Visible selected or hovered keys on curves rendered at M4 density.
    pub dense_graph_keys: Vec<VisibleGraphKey>,
    pub tangent_handles: Vec<VisibleTangentHandle>,
}
impl InteractionSnapshot {
    /// Drop interaction state while retaining all allocated capacity.
    pub fn clear(&mut self) {
        self.hovered = None;
        self.hovered_indices = HoveredIndices::default();
        self.cursor = CursorHint::Default;
        self.hover_time = None;
        self.razor_guide = None;
        self.dense_graph_keys.clear();
        self.tangent_handles.clear();
        self.clear_selection();
    }
    fn clear_selection(&mut self) {
        self.summary_selections.clear();
        self.selected_rows.clear();
        self.selected_dopesheet_keys.clear();
        self.selected_clips.clear();
        self.selected_markers.clear();
        self.selected_curve_segments.clear();
        self.selected_graph_keys.clear();
        self.selected_dense_graph_keys.clear();
    }
    pub fn summary_selection(&self, index: usize) -> Option<SummarySelection> {
        let index = u32::try_from(index).ok()?;
        self.summary_selections
            .binary_search_by_key(&index, |s| s.summary_index)
            .ok()
            .map(|i| self.summary_selections[i])
    }
    pub fn is_row_selected(&self, index: usize) -> bool {
        u32::try_from(index).is_ok_and(|i| self.selected_rows.binary_search(&i).is_ok())
    }
    pub fn is_dopesheet_key_selected(&self, index: usize) -> bool {
        u32::try_from(index).is_ok_and(|i| self.selected_dopesheet_keys.binary_search(&i).is_ok())
    }
    pub fn is_clip_selected(&self, index: usize) -> bool {
        u32::try_from(index).is_ok_and(|i| self.selected_clips.binary_search(&i).is_ok())
    }
    pub fn is_marker_selected(&self, index: usize) -> bool {
        u32::try_from(index).is_ok_and(|i| self.selected_markers.binary_search(&i).is_ok())
    }
    pub fn is_curve_segment_selected(&self, index: usize) -> bool {
        u32::try_from(index).is_ok_and(|i| self.selected_curve_segments.binary_search(&i).is_ok())
    }
    pub fn is_dense_graph_key_selected(&self, index: usize) -> bool {
        u32::try_from(index).is_ok_and(|i| self.selected_dense_graph_keys.binary_search(&i).is_ok())
    }
    pub fn is_graph_key_selected(&self, index: usize) -> bool {
        u32::try_from(index).is_ok_and(|i| self.selected_graph_keys.binary_search(&i).is_ok())
    }
}
/// Bitflags describing the topology of one [`VisibleCurveSegment`] endpoint.
///
/// GPU SDF curve renderers can inspect [`Self::AUTHORED_KNOT`], [`Self::is_internal_split`],
/// and [`Self::is_clipped`] to draw round caps only on true authored endpoints without
/// double-alpha seams at internal inflection or monotonic splits.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SegmentEndpointFlags(pub u8);
impl core::ops::BitOr for SegmentEndpointFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}
impl core::ops::BitOrAssign for SegmentEndpointFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}
impl SegmentEndpointFlags {
    pub const AUTHORED_KNOT: Self = Self(1 << 0);
    pub const INFLECTION_SPLIT: Self = Self(1 << 1);
    pub const MONOTONIC_SPLIT: Self = Self(1 << 2);
    pub const CLIPPED_X: Self = Self(1 << 3);
    pub const CLIPPED_Y: Self = Self(1 << 4);
    pub const CYCLE_SEAM: Self = Self(1 << 5);
    pub const DISCONTINUITY: Self = Self(1 << 6);
    pub const CONTINUES: Self = Self(1 << 7);
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
}
/// Bitflags describing how a [`VisibleCurveSegment`] was synthesized during projection.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SegmentOriginFlags(pub u8);
impl core::ops::BitOr for SegmentOriginFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}
impl core::ops::BitOrAssign for SegmentOriginFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}
impl SegmentOriginFlags {
    pub const EXTRAPOLATED: Self = Self(1 << 0);
    pub const REVERSED: Self = Self(1 << 1);
    pub const SAMPLED: Self = Self(1 << 2);
    pub const JUMP_CONNECTOR: Self = Self(1 << 3);
    pub const GHOST_REFERENCE: Self = Self(1 << 4);
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
}
impl SegmentEndpointFlags {
    /// True when the curve was subdivided internally at an inflection or monotonic extremum.
    pub const fn is_internal_split(self) -> bool {
        self.intersects(Self(Self::INFLECTION_SPLIT.0 | Self::MONOTONIC_SPLIT.0))
    }
    /// True when the endpoint was trimmed against a viewport X or Y boundary.
    pub const fn is_clipped(self) -> bool {
        self.intersects(Self(Self::CLIPPED_X.0 | Self::CLIPPED_Y.0))
    }
    /// True when the stroke continues seamlessly past this endpoint.
    pub const fn continues(self) -> bool {
        self.contains(Self::CONTINUES)
    }
    /// True when a GPU SDF stroke renderer should draw a round cap at this authored endpoint
    /// rather than a seamless internal join or clipped cut.
    pub const fn is_authored_cap(self) -> bool {
        self.contains(Self::AUTHORED_KNOT) && !self.is_internal_split() && !self.is_clipped()
    }
}
/// Start and end topology flags packed into every [`VisibleCurveSegment`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SegmentEndpoints {
    pub start: SegmentEndpointFlags,
    pub end: SegmentEndpointFlags,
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
        endpoints: SegmentEndpoints,
        origin: SegmentOriginFlags,
    },
    Line {
        track_id: TrackId,
        color_token: u32,
        p0: [f32; 2],
        p1: [f32; 2],
        endpoints: SegmentEndpoints,
        origin: SegmentOriginFlags,
    },
    /// A horizontal hold and a vertical jump. Clipping may collapse one leg.
    Step {
        track_id: TrackId,
        color_token: u32,
        p0: [f32; 2],
        p1: [f32; 2],
        p2: [f32; 2],
        endpoints: SegmentEndpoints,
        origin: SegmentOriginFlags,
    },
    /// A range into [`TimelineViewSnapshot::polyline_points`].
    Polyline {
        track_id: TrackId,
        color_token: u32,
        point_start: usize,
        point_len: usize,
        endpoints: SegmentEndpoints,
        origin: SegmentOriginFlags,
    },
}

const _: () = assert!(core::mem::size_of::<VisibleCurveSegment>() == 48);

impl VisibleCurveSegment {
    pub const fn track_id(&self) -> TrackId {
        match *self {
            Self::CubicBezier { track_id, .. }
            | Self::Line { track_id, .. }
            | Self::Step { track_id, .. }
            | Self::Polyline { track_id, .. } => track_id,
        }
    }

    pub const fn color_token(&self) -> u32 {
        match *self {
            Self::CubicBezier { color_token, .. }
            | Self::Line { color_token, .. }
            | Self::Step { color_token, .. }
            | Self::Polyline { color_token, .. } => color_token,
        }
    }

    pub const fn endpoints(&self) -> SegmentEndpoints {
        match *self {
            Self::CubicBezier { endpoints, .. }
            | Self::Line { endpoints, .. }
            | Self::Step { endpoints, .. }
            | Self::Polyline { endpoints, .. } => endpoints,
        }
    }

    pub const fn origin(&self) -> SegmentOriginFlags {
        match *self {
            Self::CubicBezier { origin, .. }
            | Self::Line { origin, .. }
            | Self::Step { origin, .. }
            | Self::Polyline { origin, .. } => origin,
        }
    }
}

/// Clipped extrema for adjacent screen columns belonging to a single curve.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleM4Span {
    pub x0: f32,
    pub x1: f32,
    pub min_y: f32,
    pub max_y: f32,
}
const _: () = assert!(core::mem::size_of::<VisibleM4Span>() == 16);

/// A chronological M4 strip indexing [`TimelineViewSnapshot::m4_points`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisibleM4Strip {
    pub track_id: TrackId,
    pub color_token: u32,
    pub point_start: usize,
    pub point_len: usize,
}

/// Which Bézier handle of a graph key is referenced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TangentSide {
    Incoming,
    Outgoing,
}

/// Bit-packed 1-byte flags on [`VisibleTangentHandle`] keeping `size_of == 36`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TangentHandleFlags(u8);

impl TangentHandleFlags {
    pub const SELECTED: Self = Self(1 << 0);
    pub const HOVERED: Self = Self(1 << 1);
    pub const WEIGHTED: Self = Self(1 << 2);

    #[inline]
    pub const fn new(selected: bool, hovered: bool, weighted: bool) -> Self {
        Self(
            (if selected { Self::SELECTED.0 } else { 0 })
                | (if hovered { Self::HOVERED.0 } else { 0 })
                | (if weighted { Self::WEIGHTED.0 } else { 0 }),
        )
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn bits(self) -> u8 {
        self.0
    }
}

/// Projected Bézier tangent handle stored in [`InteractionSnapshot::tangent_handles`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleTangentHandle {
    pub track_id: TrackId,
    pub key_id: KeyId,
    pub side: TangentSide,
    pub tangent_mode: TangentMode,
    pub flags: TangentHandleFlags,
    pub knot_px: [f32; 2],
    pub handle_px: [f32; 2],
}

const _: () = assert!(core::mem::size_of::<VisibleTangentHandle>() == 36);

impl VisibleTangentHandle {
    #[inline]
    pub const fn selected(self) -> bool {
        self.flags.contains(TangentHandleFlags::SELECTED)
    }

    #[inline]
    pub const fn hovered(self) -> bool {
        self.flags.contains(TangentHandleFlags::HOVERED)
    }

    #[inline]
    pub const fn weighted(self) -> bool {
        self.flags.contains(TangentHandleFlags::WEIGHTED)
    }

    #[inline]
    pub fn set_hovered(&mut self, hovered: bool) {
        if hovered {
            self.flags = TangentHandleFlags(self.flags.0 | TangentHandleFlags::HOVERED.0);
        } else {
            self.flags = TangentHandleFlags(self.flags.0 & !TangentHandleFlags::HOVERED.0);
        }
    }
}

/// An authored key projected onto the graph axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleGraphKey {
    pub track_id: TrackId,
    pub key_id: KeyId,
    pub tick: Tick,
    pub value: f64,
    pub position_px: [f32; 2],
    pub interpolation: Interpolation,
    pub key_type: crate::model::KeyframeType,
}

const _: () = assert!(core::mem::size_of::<VisibleGraphKey>() == 48);

/// Embedded clip fade-in or fade-out envelope projection stored directly on [`VisibleClip`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleClipFade {
    pub envelope: crate::FadeEnvelope,
    /// Visible clipped horizontal range of the fade ramp in canvas pixels.
    pub x0: f32,
    pub x1: f32,
    /// Canvas-local X coordinate of the draggable fade handle.
    pub handle_x: f32,
    /// True when the fade handle lies inside the visible clip interval.
    pub handle_visible: bool,
}

/// Explicit `Interpolation::Constant` hold span projected onto a `DopeSheet` row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleHoldSpan {
    pub track_id: TrackId,
    pub row_index: u32,
    pub row_y_px: f32,
    pub start_tick: Tick,
    pub end_tick: Tick,
    pub x0: f32,
    pub x1: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleClip {
    pub clip_id: ClipId,
    pub track_id: TrackId,
    pub row_index: u32,
    pub range: TickRange,
    pub payload: PayloadId,
    pub loop_mode: ClipLoopMode,
    pub x0: f32,
    pub x1: f32,
    pub row_y: f32,
    pub height: f32,
    pub has_warp: bool,
    /// Normalized unfolded source positions at the visible left and right edges.
    pub source_uv: (f32, f32),
    pub fade_in: Option<VisibleClipFade>,
    pub fade_out: Option<VisibleClipFade>,
    pub media_segment_start: usize,
    pub media_segment_len: usize,
    /// `true` when the visible clip contained more than 64 media segments and extra spans were omitted.
    pub media_segments_truncated: bool,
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
    /// Exact overlap-local start of the visible crossfade span.
    pub visible_start_local: TickReal,
    /// Exact overlap-local end of the visible crossfade span.
    pub visible_end_local: TickReal,
    pub left_clip: ClipId,
    pub right_clip: ClipId,
    pub transition_id: TransitionId,
    pub track_id: TrackId,
    pub row_index: u32,
    pub x0: f32,
    pub x1: f32,
    pub row_y: f32,
    pub height: f32,
    pub curve: TransitionCurve,
}

impl VisibleCrossfade {
    /// Sample the normalized weight `[0.0, 1.0]` of `clip` at a fraction along the visible
    /// crossfade span using exact fixed-point overlap-local coordinates.
    pub fn weight_for_clip(&self, clip: ClipId, fraction: f64) -> f64 {
        let local = if !fraction.is_finite() || fraction <= 0.0 {
            self.visible_start_local
        } else if fraction >= 1.0 {
            self.visible_end_local
        } else {
            let delta = TickReal(
                self.visible_end_local
                    .0
                    .saturating_sub(self.visible_start_local.0),
            );
            delta
                .checked_mul_f64(fraction)
                .and_then(|offset| self.visible_start_local.checked_add(offset))
                .unwrap_or(self.visible_end_local)
        };
        let rising = self.envelope.evaluate_rising_weight(local);
        if self.envelope.rising_clip == clip {
            rising
        } else {
            1.0 - rising
        }
    }

    /// Sample the right clip at a fraction of the visible span. Keep the
    /// overlap-local origin in fixed point, even for a deeply trimmed fade.
    pub fn right_weight(&self, _viewport: &Viewport2D, right_clip: ClipId, fraction: f64) -> f64 {
        self.weight_for_clip(right_clip, fraction)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleMarker {
    pub marker_id: MarkerId,
    pub track_id: TrackId,
    pub row_index: u32,
    pub range: TickRange,
    pub x0: f32,
    pub x1: f32,
    pub row_y: f32,
    pub payload: PayloadId,
    pub color_token: u32,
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
    pub target: Option<SnapTargetId>,
}

/// Horizontal magnetic value-snap guide line projected into the Graph Editor pane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleValueSnapGuide {
    pub value: f64,
    pub y_px: f32,
    pub kind: ValueSnapKind,
}

/// Original Begin keyframe ghost projected into the Overlay layer during active drags.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleGhostKey {
    pub track_id: TrackId,
    pub key_id: KeyId,
    pub row_index: Option<u32>,
    pub x_px: f32,
    pub sheet_y_px: Option<f32>,
    pub graph_y_px: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleRetimeCage {
    pub x0: f32,
    pub x1: f32,
    pub pivot_x_px: f32,
    /// Top/bottom coordinates in the graph pane when the cage supplies values in displayed axis units.
    pub y_range_px: Option<(f32, f32)>,
    /// Top/bottom coordinates in the dopesheet pane matching the exact interactive cage hit span.
    pub sheet_y_range_px: Option<(f32, f32)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleRippleGhost {
    pub track_id: TrackId,
    pub clip_id: ClipId,
    pub row_index: u32,
    pub x0: f32,
    pub x1: f32,
    pub row_y: f32,
    pub height: f32,
}

/// Per-curve visual state flags aligned 1:1 with `curve_offsets` & `curve_key_lod_alpha`.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CurveVisualFlags(u8);

impl CurveVisualFlags {
    pub const PINNED: Self = Self(1 << 0);
    pub const ISOLATION_DIMMED: Self = Self(1 << 1);
    pub const MUTED: Self = Self(1 << 2);
    pub const SOLO_DIMMED: Self = Self(1 << 3);

    #[inline]
    pub const fn empty() -> Self {
        Self(0)
    }

    #[inline]
    pub const fn bits(self) -> u8 {
        self.0
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl core::ops::BitOr for CurveVisualFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl core::ops::BitOrAssign for CurveVisualFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Distinguishes scalar F-Curve series from quaternion component and angular-velocity series.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum GraphSeriesKind {
    #[default]
    ScalarCurve,
    /// Quaternion component curve (`0=X, 1=Y, 2=Z, 3=W`).
    QuatComponent(u8),
    /// Quaternion scalar angular velocity `||ω(t)||`.
    QuatAngularVelocity,
}

/// Continuous RGBA color gradient strip projected on a [`crate::model::ChannelGroup::ColorRgba`] row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleColorRampStrip {
    pub group_id: crate::id::ChannelGroupId,
    pub row_index: u32,
    pub row_y_px: f32,
    pub height_px: f32,
    pub x0: f32,
    pub x1: f32,
    pub stop_start: u32,
    pub stop_len: u32,
}

/// Single color stop inside [`TimelineViewSnapshot::color_ramp_stops`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleColorStop {
    pub u_frac: f32,
    pub rgba: [u8; 4],
    pub hdr: bool,
}

/// Latched state band projected on a [`crate::model::DiscreteTrack`] row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleDiscreteSpan {
    pub track_id: TrackId,
    pub key_id: KeyId,
    pub row_index: u32,
    pub row_y_px: f32,
    pub height_px: f32,
    pub start_tick: Tick,
    pub end_tick: Option<Tick>,
    pub x0: f32,
    pub x1: f32,
    pub payload: crate::id::PayloadId,
    pub color_token: u32,
    pub kind: crate::model::DiscreteKind,
    pub label_range: Option<(u32, u32)>,
}

/// Classification of a quaternion hemisphere double-cover sign flip (`dot(q[i-1], q[i]) < 0`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuatDiscontinuityKind {
    /// `Slerp` / `Squad` auto-aligns at eval time (informational badge).
    DoubleCoverAutoAligned,
    /// `CubicHermite` preserves raw signs, causing a real 360° flip (warning badge).
    DoubleCoverHermiteFlip,
}

/// Projected quaternion hemisphere sign-flip seam badge in the Graph Editor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleQuatDiscontinuity {
    pub track_id: TrackId,
    pub key_id: KeyId,
    pub x_px: f32,
    pub kind: QuatDiscontinuityKind,
}

/// Pinned range marker ribbon projected inside the ruler header band.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleRulerMarker {
    pub track_id: TrackId,
    pub marker_id: MarkerId,
    pub range: TickRange,
    pub x0: f32,
    pub x1: f32,
    pub lane: u8,
    pub color_token: u32,
    pub label_range: (u32, u32),
}

/// Direct on-clip `TimeWarp` key overlay knot (`session.show_clip_warp_overlay`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleClipWarpPoint {
    pub track_id: TrackId,
    pub clip_id: ClipId,
    pub warp_track_id: TrackId,
    pub key_id: KeyId,
    pub x_px: f32,
    pub y_norm: f32,
    pub speed_ratio: f32,
}

/// Contiguous slices belonging to one expanded graph curve, in projection order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CurvePrimitiveRanges {
    pub track_id: TrackId,
    pub series_kind: GraphSeriesKind,
    pub unit: UnitTag,
    pub curve_segments: Range<usize>,
    pub polyline_points: Range<usize>,
    pub m4_strips: Range<usize>,
    pub m4_points: Range<usize>,
    pub graph_keys: Range<usize>,
    pub m4_spans: Range<usize>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ChannelRoleSlot {
    #[default]
    None,
    Single(ChannelRole),
    Ambiguous,
}

#[derive(Debug, Default)]
pub(super) struct ChannelRoleCache {
    slots: Vec<(TrackId, ChannelRoleSlot)>,
    source: Option<(InstanceId, u64, u64)>,
}

impl ChannelRoleCache {
    pub(super) fn refresh(&mut self, doc: &TimelineDoc) {
        let rev = doc.revisions();
        let key = (doc.instance_id(), rev.structure, rev.data);
        if self.source == Some(key) {
            return;
        }
        let needed = doc.track_slot_count();
        self.slots.clear();
        self.slots
            .resize(needed, (TrackId::from_raw(0, 0), ChannelRoleSlot::None));
        for group in doc.channel_groups_iter() {
            for &track in group.tracks() {
                let Some(role) = group.role_of(track) else {
                    continue;
                };
                let slot_idx = track.index() as usize;
                if let Some(entry) = self.slots.get_mut(slot_idx) {
                    if entry.1 == ChannelRoleSlot::None || entry.0 != track {
                        *entry = (track, ChannelRoleSlot::Single(role));
                    } else if let ChannelRoleSlot::Single(prev) = entry.1
                        && prev != role
                    {
                        entry.1 = ChannelRoleSlot::Ambiguous;
                    }
                }
            }
        }
        self.source = Some(key);
    }

    pub(super) fn clear(&mut self) {
        self.slots.clear();
        self.source = None;
    }

    #[inline]
    pub(super) fn get(&self, track: TrackId) -> Option<ChannelRole> {
        let &(stored, slot) = self.slots.get(track.index() as usize)?;
        if stored != track {
            return None;
        }
        match slot {
            ChannelRoleSlot::Single(role) => Some(role),
            ChannelRoleSlot::None | ChannelRoleSlot::Ambiguous => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LayoutStructureEntry {
    track: TrackId,
    parent: Option<usize>,
    subtree_end: usize,
    depth: usize,
    effective_hidden: bool,
    effective_locked: bool,
    flags: crate::model::TrackFlags,
    inherited_muted: bool,
    solo_eligible: bool,
    unit: UnitTag,
}

impl LayoutStructureEntry {
    fn from_node(doc: &TimelineDoc, node: crate::model::TopologyNode) -> Self {
        let props = doc.track(node.track).expect("indexed track").properties();
        Self {
            track: node.track,
            parent: node.parent,
            subtree_end: node.subtree_end,
            depth: node.depth,
            effective_hidden: node.effective_hidden,
            effective_locked: node.effective_locked,
            flags: props.flags,
            inherited_muted: node.inherited_muted,
            solo_eligible: node.solo_eligible,
            unit: props.unit,
        }
    }
}

/// Reusable, owned projection of a document and view overlay. All primitives are stored flat.
/// Rebuilding reuses storage once it has been sized for the working set.
#[derive(Debug, Default)]
pub struct TimelineViewSnapshot {
    #[cfg(test)]
    pub(super) disable_culling: bool,
    pub identity: Option<SnapshotIdentity>,
    pub view_stamp: Option<ViewStamp>,
    /// Anti-ABA monotonic per-layer revisions for O(1) retained draw-list cache checks.
    pub layer_revisions: LayerRevisions,
    /// Total filtered row count, content height, and vertical scroll clamp for this projection.
    pub row_metrics: RowMetrics,
    dependencies: Option<(u64, ViewState)>,
    projected_playhead: TickReal,
    standalone_rows: PaneRows,
    channel_roles: ChannelRoleCache,
    pub(super) sticky_layout: super::StickyRowLayout,
    last_pinned_rows: Vec<TrackId>,
    last_pinned_rows_rev: u64,
    // Each visible row owns consecutive keys, summaries, densities, clips, media, crossfades,
    // markers, holds, clip warp points, color ramp strips, color ramp stops, and discrete spans.
    pub(super) row_sizes: Vec<[usize; 12]>,
    pub(super) row_offsets: Vec<[usize; 12]>,
    pub(super) segment_spans: Vec<Option<core::num::NonZeroUsize>>,
    pub(super) scratch_graph: super::graph::GraphBuffers,
    pub(super) selected_owners: crate::interaction::SelectionSet,
    pub(super) summary_counts: Vec<usize>,
    pub(super) active_keys: Vec<(usize, usize)>,
    filter_matches: Vec<TrackId>,
    pub(super) damage: Vec<ProjectionDamage>,
    pub(super) dirty_tracks: Vec<TrackId>,
    pub(super) metadata_tracks: Vec<TrackId>,
    preview_tracks: Vec<TrackId>,
    reflow_tracks: Vec<TrackId>,
    last_structure: Vec<LayoutStructureEntry>,
    /// Retained UTF-8 inline text pool storing discrete span & ruler-pinned marker labels.
    pub text_pool: super::SnapshotTextPool,
    pub ruler_ticks: Vec<RulerTick>,
    /// Optional secondary ruler ticks (`Viewport2D::secondary_ruler_mode`); empty when disabled.
    pub secondary_ruler_ticks: Vec<RulerTick>,
    /// Total height in logical pixels reserved at the top of the DopeSheet/Outliner for sticky
    /// `row_pinned` tracks (`0.0` when no rows are pinned).
    pub pinned_rows_height_px: f32,
    pub visible_rows: Vec<VisibleTrackRow>,
    pub dopesheet_keys: Vec<VisibleKeyMarker>,
    pub summary_keys: Vec<SummaryKeyMarker>,
    pub density_spans: Vec<DensitySpan>,
    pub(super) curve_offsets: Vec<CurvePrimitiveRanges>,
    pub(super) curve_by_slot: Vec<usize>,
    /// Deterministic `[0, 255]` unselected-keyfade alpha per curve aligned with `curve_offsets`.
    pub curve_key_lod_alpha: Vec<u8>,
    /// Per-curve visual flags (`PINNED | ISOLATION_DIMMED | MUTED | SOLO_DIMMED`) aligned with `curve_offsets`.
    pub curve_flags: Vec<CurveVisualFlags>,
    pub curve_segments: Vec<VisibleCurveSegment>,
    pub polyline_points: Vec<[f32; 2]>,
    pub m4_strips: Vec<VisibleM4Strip>,
    pub m4_points: Vec<[f32; 2]>,
    pub graph_keys: Vec<VisibleGraphKey>,
    pub m4_spans: Vec<VisibleM4Span>,
    pub quat_discontinuities: Vec<VisibleQuatDiscontinuity>,
    pub interaction: InteractionSnapshot,
    pub clips: Vec<VisibleClip>,
    pub clip_media_segments: Vec<VisibleClipMediaSegment>,
    pub clip_warp_points: Vec<VisibleClipWarpPoint>,
    pub crossfades: Vec<VisibleCrossfade>,
    pub markers: Vec<VisibleMarker>,
    pub ruler_markers: Vec<VisibleRulerMarker>,
    pub hold_spans: Vec<VisibleHoldSpan>,
    pub color_ramp_strips: Vec<VisibleColorRampStrip>,
    pub color_ramp_stops: Vec<VisibleColorStop>,
    pub discrete_spans: Vec<VisibleDiscreteSpan>,
    pub y_axis_info: YAxisInfo,
    pub playhead_x_px: f32,
    pub work_range_x_px: Option<(f32, f32)>,
    /// Dimmed outer parent subsequence active window (`Overlay` layer).
    pub context_range_x_px: Option<(f32, f32)>,
    /// Available media handle rails during active Slip / Trim / Roll (`Overlay` layer).
    pub clip_media_bounds_px: Option<(f32, f32)>,
    pub loop_range_x_px: Option<(f32, f32)>,
    pub loop_selection_x_px: Option<(f32, f32)>,
    pub loop_enabled: bool,
    pub snap_guides_px: Vec<VisibleSnapGuide>,
    pub value_snap_guide_px: Option<VisibleValueSnapGuide>,
    pub ghost_keys: Vec<VisibleGhostKey>,
    /// Ephemeral session ghost reference curves projected in the `Overlay` pass.
    pub ghost_curve_segments: Vec<VisibleCurveSegment>,
    pub ghost_polyline_points: Vec<[f32; 2]>,
    pub selection_rect: Option<SelectionRectPx>,
    pub retime_cage_px: Option<VisibleRetimeCage>,
    pub ripple_ghosts_px: Vec<VisibleRippleGhost>,
    pub(super) scratch_ticks: Vec<SummaryTick>,
    pub(super) scratch_buckets: Vec<DensityBucket>,
    pub(super) scratch_curve_ranges: Vec<CurveRange>,
    pub(super) scratch_color_times: Vec<TickReal>,
    pub(super) scratch_color_times_tmp: Vec<TickReal>,
    scratch_selected_keys: Vec<(TrackId, KeyId)>,
}

impl TimelineViewSnapshot {
    pub fn curve_count(&self) -> usize {
        self.curve_offsets.len()
    }
    /// Resolved sticky top-row layout SSOT corresponding to `visible_rows` and
    /// `pinned_rows_height_px`.
    pub fn sticky_layout(&self) -> &super::StickyRowLayout {
        &self.sticky_layout
    }
    /// Resolves `track_id` to its index in `self.visible_rows` across both the pinned prefix
    /// (arbitrary `row_index` order) and the compact scrollable suffix (strictly ascending
    /// `row_index`, possibly with gaps where pinned tracks were lifted out).
    pub(super) fn visible_row_index_of(
        &self,
        expanded: &super::ExpandedRowIndex,
        track_id: TrackId,
    ) -> Option<usize> {
        let expanded_row = expanded.row_of_track(track_id)?;
        let pinned_len = self
            .sticky_layout
            .visible_pinned_count()
            .min(self.visible_rows.len());
        let (pinned, scrollable) = self.visible_rows.split_at(pinned_len);
        for (i, row) in pinned.iter().enumerate() {
            if row.track_id == track_id {
                return Some(i);
            }
        }
        let target = u32::try_from(expanded_row).ok()?;
        if let Ok(offset) = scrollable.binary_search_by_key(&target, |r| r.row_index) {
            let idx = pinned_len + offset;
            if self.visible_rows[idx].track_id == track_id {
                return Some(idx);
            }
        }
        None
    }
    pub fn curve_ranges(&self, curve_index: usize) -> Option<&CurvePrimitiveRanges> {
        self.curve_offsets.get(curve_index)
    }
    /// Per-curve visual flags (`PINNED | ISOLATION_DIMMED | MUTED | SOLO_DIMMED`) aligned with `curve_offsets`.
    pub fn curve_flags(&self, curve_index: usize) -> CurveVisualFlags {
        self.curve_flags
            .get(curve_index)
            .copied()
            .unwrap_or_default()
    }
    /// Deterministic `[0, 255]` alpha for smoothly fading unselected graph keys before M4 density.
    pub fn curve_key_lod_alpha(&self, curve_index: usize) -> u8 {
        self.curve_key_lod_alpha
            .get(curve_index)
            .copied()
            .unwrap_or(255)
    }
    /// Deterministic `[0, 255]` unselected-key alpha for `track_id`, if projected in Graph view.
    pub fn curve_key_lod_alpha_for_track(&self, track_id: TrackId) -> Option<u8> {
        let index = *self.curve_by_slot.get(track_id.index() as usize)?;
        self.curve_ranges(index)
            .filter(|r| r.track_id == track_id)
            .map(|_| self.curve_key_lod_alpha(index))
    }
    /// Reports whether the playhead lies to the left (`Less`), inside (`Equal`), or right
    /// (`Greater`) of `[0.0, canvas_width_px]`.
    pub fn playhead_offscreen(&self, canvas_width_px: f32) -> core::cmp::Ordering {
        if !self.playhead_x_px.is_finite() || !canvas_width_px.is_finite() || canvas_width_px < 0.0
        {
            return core::cmp::Ordering::Equal;
        }
        if self.playhead_x_px < 0.0 {
            core::cmp::Ordering::Less
        } else if self.playhead_x_px > canvas_width_px {
            core::cmp::Ordering::Greater
        } else {
            core::cmp::Ordering::Equal
        }
    }
    pub fn curve_ranges_for_track(&self, track_id: TrackId) -> Option<&CurvePrimitiveRanges> {
        let index = *self.curve_by_slot.get(track_id.index() as usize)?;
        self.curve_ranges(index).filter(|r| r.track_id == track_id)
    }
    pub fn curve_segments_for(&self, curve_index: usize) -> &[VisibleCurveSegment] {
        self.curve_ranges(curve_index)
            .and_then(|r| self.curve_segments.get(r.curve_segments.clone()))
            .unwrap_or_default()
    }
    pub fn m4_strips_for(&self, curve_index: usize) -> &[VisibleM4Strip] {
        self.curve_ranges(curve_index)
            .and_then(|r| self.m4_strips.get(r.m4_strips.clone()))
            .unwrap_or_default()
    }
    pub fn graph_keys_for(&self, curve_index: usize) -> &[VisibleGraphKey] {
        self.curve_ranges(curve_index)
            .and_then(|r| self.graph_keys.get(r.graph_keys.clone()))
            .unwrap_or_default()
    }
    pub fn m4_spans_for(&self, curve_index: usize) -> &[VisibleM4Span] {
        self.curve_ranges(curve_index)
            .and_then(|r| self.m4_spans.get(r.m4_spans.clone()))
            .unwrap_or_default()
    }
    pub fn curve_segments_for_track(&self, track_id: TrackId) -> &[VisibleCurveSegment] {
        self.curve_ranges_for_track(track_id)
            .and_then(|r| self.curve_segments.get(r.curve_segments.clone()))
            .unwrap_or_default()
    }
    pub fn m4_strips_for_track(&self, track_id: TrackId) -> &[VisibleM4Strip] {
        self.curve_ranges_for_track(track_id)
            .and_then(|r| self.m4_strips.get(r.m4_strips.clone()))
            .unwrap_or_default()
    }
    pub fn graph_keys_for_track(&self, track_id: TrackId) -> &[VisibleGraphKey] {
        self.curve_ranges_for_track(track_id)
            .and_then(|r| self.graph_keys.get(r.graph_keys.clone()))
            .unwrap_or_default()
    }
    pub fn m4_spans_for_track(&self, track_id: TrackId) -> &[VisibleM4Span] {
        self.curve_ranges_for_track(track_id)
            .and_then(|r| self.m4_spans.get(r.m4_spans.clone()))
            .unwrap_or_default()
    }
    pub fn damage(&self) -> &[ProjectionDamage] {
        &self.damage
    }

    /// Compatibility hook for hosts maintaining additional header state.
    /// The snapshot already projects and tracks its own rows in every view mode.
    /// Pass the layers returned by the current projection to avoid double counting.
    pub fn mark_rows_updated(&mut self, layers: &mut UpdatedLayers) {
        if !self.damage.contains(&ProjectionDamage::Rows) {
            self.damage.push(ProjectionDamage::Rows);
        }
        if !layers.rows {
            LayerRevisions::inc(&mut self.layer_revisions.rows);
            if !(layers.geometry || layers.curves || layers.ruler) {
                LayerRevisions::inc(&mut self.layer_revisions.static_content);
                if !(layers.overlay || layers.selection || layers.hover || layers.controls) {
                    LayerRevisions::inc(&mut self.layer_revisions.non_playhead);
                }
            }
            layers.rows = true;
        }
    }

    /// O(1) index ranges into the flat dopesheet primitive buffers for `visible_rows[visible_row_index]`.
    pub fn row_ranges(&self, visible_row_index: usize) -> Option<RowPrimitiveRanges> {
        let offsets = *self.row_offsets.get(visible_row_index)?;
        let sizes = *self.row_sizes.get(visible_row_index)?;
        Some(RowPrimitiveRanges {
            dopesheet_keys: offsets[0]..offsets[0] + sizes[0],
            summary_keys: offsets[1]..offsets[1] + sizes[1],
            density_spans: offsets[2]..offsets[2] + sizes[2],
            clips: offsets[3]..offsets[3] + sizes[3],
            clip_media_segments: offsets[4]..offsets[4] + sizes[4],
            crossfades: offsets[5]..offsets[5] + sizes[5],
            markers: offsets[6]..offsets[6] + sizes[6],
            hold_spans: offsets[7]..offsets[7] + sizes[7],
            clip_warp_points: offsets[8]..offsets[8] + sizes[8],
            color_ramp_strips: offsets[9]..offsets[9] + sizes[9],
            color_ramp_stops: offsets[10]..offsets[10] + sizes[10],
            discrete_spans: offsets[11]..offsets[11] + sizes[11],
        })
    }

    pub fn row_clip_warp_points(&self, visible_row_index: usize) -> &[VisibleClipWarpPoint] {
        self.row_ranges(visible_row_index)
            .and_then(|r| self.clip_warp_points.get(r.clip_warp_points))
            .unwrap_or_default()
    }

    pub fn row_color_ramp_strips(&self, visible_row_index: usize) -> &[VisibleColorRampStrip] {
        self.row_ranges(visible_row_index)
            .and_then(|r| self.color_ramp_strips.get(r.color_ramp_strips))
            .unwrap_or_default()
    }

    pub fn row_discrete_spans(&self, visible_row_index: usize) -> &[VisibleDiscreteSpan] {
        self.row_ranges(visible_row_index)
            .and_then(|r| self.discrete_spans.get(r.discrete_spans))
            .unwrap_or_default()
    }

    pub fn row_dopesheet_keys(&self, visible_row_index: usize) -> &[VisibleKeyMarker] {
        self.row_ranges(visible_row_index)
            .and_then(|r| self.dopesheet_keys.get(r.dopesheet_keys))
            .unwrap_or_default()
    }

    pub fn row_summary_keys(&self, visible_row_index: usize) -> &[SummaryKeyMarker] {
        self.row_ranges(visible_row_index)
            .and_then(|r| self.summary_keys.get(r.summary_keys))
            .unwrap_or_default()
    }

    pub fn row_density_spans(&self, visible_row_index: usize) -> &[DensitySpan] {
        self.row_ranges(visible_row_index)
            .and_then(|r| self.density_spans.get(r.density_spans))
            .unwrap_or_default()
    }

    pub fn row_clips(&self, visible_row_index: usize) -> &[VisibleClip] {
        self.row_ranges(visible_row_index)
            .and_then(|r| self.clips.get(r.clips))
            .unwrap_or_default()
    }

    pub fn row_crossfades(&self, visible_row_index: usize) -> &[VisibleCrossfade] {
        self.row_ranges(visible_row_index)
            .and_then(|r| self.crossfades.get(r.crossfades))
            .unwrap_or_default()
    }

    pub fn row_markers(&self, visible_row_index: usize) -> &[VisibleMarker] {
        self.row_ranges(visible_row_index)
            .and_then(|r| self.markers.get(r.markers))
            .unwrap_or_default()
    }

    pub fn row_hold_spans(&self, visible_row_index: usize) -> &[VisibleHoldSpan] {
        self.row_ranges(visible_row_index)
            .and_then(|r| self.hold_spans.get(r.hold_spans))
            .unwrap_or_default()
    }

    /// Returns the media spans of a clip in this snapshot, ordered from left to right.
    /// Projection retains the first 64 spans when more fit inside the visible clip.
    pub fn clip_media_segments(&self, clip: &VisibleClip) -> &[VisibleClipMediaSegment] {
        let start = clip.media_segment_start;
        let end = start.saturating_add(clip.media_segment_len);
        self.clip_media_segments.get(start..end).unwrap_or_default()
    }

    /// Discards projected contents and retains every allocation for reuse.
    ///
    /// Monotonically bumps [`Self::layer_revisions`] (never resets to zero) so retained
    /// caches cannot ABA-collide across clears or document reloads.
    pub fn clear(&mut self) {
        self.identity = None;
        self.view_stamp = None;
        self.layer_revisions.bump_all();
        self.row_metrics = RowMetrics::default();
        self.dependencies = None;
        self.projected_playhead = TickReal::ZERO;
        self.row_sizes.clear();
        self.row_offsets.clear();
        self.segment_spans.clear();
        self.active_keys.clear();
        self.filter_matches.clear();
        self.damage.clear();
        self.dirty_tracks.clear();
        self.metadata_tracks.clear();
        self.preview_tracks.clear();
        self.reflow_tracks.clear();
        self.last_structure.clear();
        self.channel_roles.clear();
        self.sticky_layout.clear();
        self.last_pinned_rows.clear();
        self.last_pinned_rows_rev = 0;
        self.text_pool.clear();
        self.ruler_ticks.clear();
        self.secondary_ruler_ticks.clear();
        self.pinned_rows_height_px = 0.0;
        self.visible_rows.clear();
        self.dopesheet_keys.clear();
        self.summary_keys.clear();
        self.density_spans.clear();
        self.curve_offsets.clear();
        self.curve_by_slot.clear();
        self.curve_key_lod_alpha.clear();
        self.curve_flags.clear();
        self.curve_segments.clear();
        self.polyline_points.clear();
        self.m4_strips.clear();
        self.m4_points.clear();
        self.graph_keys.clear();
        self.interaction.clear();
        self.m4_spans.clear();
        self.quat_discontinuities.clear();
        self.clips.clear();
        self.clip_media_segments.clear();
        self.clip_warp_points.clear();
        self.crossfades.clear();
        self.markers.clear();
        self.ruler_markers.clear();
        self.hold_spans.clear();
        self.color_ramp_strips.clear();
        self.color_ramp_stops.clear();
        self.discrete_spans.clear();
        self.y_axis_info.effective_mode = YAxisMode::Raw;
        self.y_axis_info.unit = None;
        self.y_axis_info.min_label = 0.0;
        self.y_axis_info.max_label = 0.0;
        self.y_axis_info.normalization_ranges.clear();
        self.playhead_x_px = 0.0;
        self.work_range_x_px = None;
        self.context_range_x_px = None;
        self.clip_media_bounds_px = None;
        self.loop_range_x_px = None;
        self.loop_selection_x_px = None;
        self.loop_enabled = false;
        self.snap_guides_px.clear();
        self.value_snap_guide_px = None;
        self.ghost_keys.clear();
        self.ghost_curve_segments.clear();
        self.ghost_polyline_points.clear();
        self.selection_rect = None;
        self.retime_cage_px = None;
        self.ripple_ghosts_px.clear();
        self.scratch_ticks.clear();
        self.scratch_buckets.clear();
        self.scratch_curve_ranges.clear();
        self.scratch_color_times.clear();
        self.scratch_color_times_tmp.clear();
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
    hover_target: bool,
    hover_time: bool,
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
        for (_, group) in doc.channel_groups_for_track(track) {
            if let crate::model::ChannelGroup::ColorRgba(channels) = *group {
                let common_parent = doc
                    .track(channels[0])
                    .and_then(crate::model::TrackEntry::parent)
                    .filter(|&p| {
                        doc.track(p)
                            .is_some_and(|e| matches!(e.kind(), crate::model::TrackKind::Group))
                            && channels[1..].iter().all(|&ch| {
                                doc.track(ch).and_then(crate::model::TrackEntry::parent) == Some(p)
                            })
                    });
                if let Some(parent) = common_parent {
                    self.dirty_tracks.push(parent);
                } else {
                    self.dirty_tracks.extend(channels);
                }
            }
        }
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
            self.preview_tracks.extend(doc.preview().active_track_ids());
        }
    }

    fn capture_structure(&mut self, doc: &TimelineDoc, rows: &PaneRows) {
        self.last_structure.clear();
        self.last_structure.extend(
            rows.topology
                .nodes()
                .iter()
                .map(|&node| LayoutStructureEntry::from_node(doc, node)),
        );
    }

    fn capture_pinned_rows(&mut self, session: &TimelineSession) {
        self.last_pinned_rows.clear();
        self.last_pinned_rows
            .extend_from_slice(session.pinned_rows.as_slice());
        self.last_pinned_rows_rev = session.pinned_rows.revision();
    }
}

fn solve_rulers(
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    window: TimeWindow,
    snapshot: &mut TimelineViewSnapshot,
) -> Result<()> {
    RulerSolver.solve(
        doc.timebase(),
        viewport.ruler_mode,
        window.min,
        window.max,
        viewport.canvas_px.0,
        &mut snapshot.ruler_ticks,
    )?;
    if let Some(secondary_mode) = viewport.secondary_ruler_mode {
        RulerSolver.solve(
            doc.timebase(),
            secondary_mode,
            window.min,
            window.max,
            viewport.canvas_px.0,
            &mut snapshot.secondary_ruler_ticks,
        )?;
    } else {
        snapshot.secondary_ruler_ticks.clear();
    }
    Ok(())
}

fn matching_tracks(rows: &PaneRows) -> impl Iterator<Item = TrackId> + '_ {
    rows.topology
        .nodes()
        .iter()
        .enumerate()
        .filter_map(|(i, node)| rows.filter.self_match(i).then_some(node.track))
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
    out.metadata_tracks.clear();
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
    let rows = session.indexed_rows(doc)?;
    if let Some(((id, stamp_before), (_, old))) = previous {
        let x = old.viewport.time_min != vp.time_min
            || old.viewport.time_spanned.to_bits() != vp.time_spanned.to_bits()
            || old.viewport.canvas_px.0.to_bits() != vp.canvas_px.0.to_bits();
        let secondary_ruler_changed = old.viewport.secondary_ruler_mode != vp.secondary_ruler_mode;
        let secondary_height_changed =
            old.viewport.secondary_ruler_mode.is_some() != vp.secondary_ruler_mode.is_some();
        let layout_changed = old.viewport.layout != vp.layout || secondary_height_changed;
        let y = (layout_changed && vp.pane_y_ranges().dopesheet.is_some())
            || old.viewport.pane_y_ranges().dopesheet != vp.pane_y_ranges().dopesheet
            || old.viewport.pane_y_ranges().graph != vp.pane_y_ranges().graph
            || old.viewport.canvas_px.1.to_bits() != vp.canvas_px.1.to_bits()
            || old.viewport.mode != vp.mode;
        let scroll = old.viewport.scroll_y_px.to_bits() != vp.scroll_y_px.to_bits();
        let pinned_rows_changed = out.last_pinned_rows_rev != session.pinned_rows.revision()
            && out.last_pinned_rows.as_slice() != session.pinned_rows.as_slice();
        let row_transform =
            scroll || layout_changed || old.heights != state.heights || pinned_rows_changed;
        let sheet_scroll = row_transform && vp.pane_y_ranges().dopesheet.is_some();
        let axis = old.viewport.value_min.to_bits() != vp.value_min.to_bits()
            || old.viewport.value_max.to_bits() != vp.value_max.to_bits();
        let solo_membership_changed = (old.curve_isolation
            == super::CurveIsolationMode::SoloPinned)
            != (state.curve_isolation == super::CurveIsolationMode::SoloPinned)
            || (old.pinned_curves != state.pinned_curves
                && (state.curve_isolation == super::CurveIsolationMode::SoloPinned
                    || session.track_filter.selected_only));
        flags.layout = y
            || old.visibility.0 != state.visibility.0
            || old.visibility.1 != state.visibility.1
            || solo_membership_changed;
        if session.track_filter.selected_only
            && stamp_before.view.visibility != stamp.view.visibility
        {
            flags.layout |= !out
                .filter_matches
                .iter()
                .copied()
                .eq(matching_tracks(&rows));
        }
        flags.transform = x || y || axis;
        flags.clear_graph =
            old.viewport.pane_y_ranges().graph.is_some() && vp.pane_y_ranges().graph.is_none();
        flags.ruler = x
            || old.viewport.ruler_mode != vp.ruler_mode
            || secondary_ruler_changed
            || stamp_before.document.timebase != stamp.document.timebase;
        flags.playhead = x || out.projected_playhead != session.playback().playhead();
        flags.selection = old.selection != state.selection;
        flags.hover_target = old.hovered != state.hovered;
        flags.hover_time = (x
            && (state.hover_time.is_some()
                || out.interaction.hover_time.is_some()
                || state.razor_preview.is_some()
                || out.interaction.razor_guide.is_some()))
            || (sheet_scroll
                && (state.razor_preview.is_some() || out.interaction.razor_guide.is_some()))
            || old.hover_time != state.hover_time
            || old.razor_preview != state.razor_preview
            || old.cursor != state.cursor;
        let curve_style_changed = old.pinned_curves != state.pinned_curves
            || old.curve_isolation != state.curve_isolation;
        flags.styles = flags.selection || flags.hover_target || curve_style_changed;
        flags.overlay = flags.transform || sheet_scroll || old.overlay != state.overlay;
        if flags.layout
            && (!out.ripple_ghosts_px.is_empty()
                || !session.overlay_input().ripple_ghosts.is_empty()
                || !out.ghost_keys.is_empty()
                || !session.overlay_input().ghost_keys.is_empty()
                || !out.ghost_curve_segments.is_empty()
                || !session.overlay_input().ghost_curves.is_empty()
                || out.value_snap_guide_px.is_some()
                || session.overlay_input().value_snap_guide.is_some())
        {
            flags.overlay = true;
        }
        let curve_display_changed = old.viewport.extrapolation_visibility
            != vp.extrapolation_visibility
            || old.viewport.quat_graph_mode != vp.quat_graph_mode
            || solo_membership_changed
            || (stamp_before.document.timebase != stamp.document.timebase
                && matches!(
                    vp.quat_graph_mode,
                    super::QuatGraphMode::AngularVelocityDeg
                        | super::QuatGraphMode::AngularVelocityRad
                ));
        flags.curves = old.viewport.dense_curve_output != vp.dense_curve_output
            || curve_display_changed
            || x
            || axis
            || old.overlay.locks != state.overlay.locks;
        flags.geometry =
            x || sheet_scroll || old.show_clip_warp_overlay != state.show_clip_warp_overlay;
        if (old.overlay.reflow || state.overlay.reflow)
            && old.overlay.placements != state.overlay.placements
        {
            out.dirty_tracks.extend_from_slice(&out.reflow_tracks);
            out.capture_reflow(doc, session);
            out.dirty_tracks.extend_from_slice(&out.reflow_tracks);
        }
        if old.overlay.live_clip_fade != state.overlay.live_clip_fade {
            if let Some((track, _, _)) = old.overlay.live_clip_fade {
                out.dirty(doc, track);
            }
            if let Some((track, _, _)) = state.overlay.live_clip_fade {
                out.dirty(doc, track);
            }
        }
        flags.rows = row_transform || old.pinned_curves != state.pinned_curves;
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
            if change.changes.payload_meta_changed {
                flags.geometry = true;
            }
            for item in &change.changes.tracks {
                let mask = item.mask;
                flags.rows |= rows.expanded.row_of_track(item.track).is_some();
                flags.layout |= mask.intersects(Mask::HIERARCHY | Mask::FLAGS)
                    || (mask.contains(Mask::NAME) && !session.track_filter.name_query.is_empty())
                    || (session.track_filter.animated_only
                        || session.track_filter.selected_only
                        || session.track_filter.has_modifiers_only)
                        && mask != Mask::NAME
                        && mask != Mask::KEY_METADATA;
                flags.curves |= mask.contains(Mask::UNIT);
                let geom_mask = Mask::KEY_TIME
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
                    | Mask::BINDING;
                let is_discrete_whole_track = mask.contains(Mask::KEY_METADATA)
                    && matches!(
                        (item.before, item.after),
                        (
                            crate::transaction::TimeDamage::WholeTrack,
                            crate::transaction::TimeDamage::WholeTrack
                        )
                    )
                    && doc
                        .track(item.track)
                        .is_some_and(|e| matches!(e.kind(), crate::model::TrackKind::Discrete(_)));
                if mask.intersects(geom_mask) || is_discrete_whole_track {
                    out.dirty(doc, item.track);
                } else if mask.contains(Mask::KEY_METADATA) {
                    out.metadata_tracks.push(item.track);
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
                    && !out.last_structure.iter().copied().eq(rows
                        .topology
                        .nodes()
                        .iter()
                        .map(|&node| LayoutStructureEntry::from_node(doc, node)));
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
        build_with_rows(
            doc,
            session.read_view(),
            vp,
            &session.overlay_input(),
            Some(&rows),
            out,
        )?;
        out.capture_reflow(doc, session);
        out.capture_preview(doc, identity);
        out.capture_pinned_rows(session);
        out.damage.push(ProjectionDamage::FullRebuild);
        out.capture_structure(doc, &rows);
        if session.track_filter.selected_only {
            out.filter_matches.extend(matching_tracks(&rows));
        }
        out.view_stamp = Some(stamp);
        out.dependencies = Some((token, state));
        out.projected_playhead = session.playback().playhead();
        return Ok((identity, UpdatedLayers::ALL));
    }
    if flags.layout {
        out.filter_matches.clear();
        if session.track_filter.selected_only {
            out.filter_matches.extend(matching_tracks(&rows));
        }
    }
    let curve_style_changed = previous.is_some_and(|(_, (_, old))| {
        old.pinned_curves != state.pinned_curves || old.curve_isolation != state.curve_isolation
    });
    let mut layers =
        {
            out.dirty_tracks.sort_unstable();
            out.dirty_tracks.dedup();
            out.metadata_tracks.sort_unstable();
            out.metadata_tracks.dedup();
            let panes = vp.pane_y_ranges();
            let sheet = panes.dopesheet.is_some();
            let graph = panes.graph.is_some();
            let dirty_graph = graph
                && out.dirty_tracks.iter().any(|&id| {
                    rows.expanded.is_visible_curve(id) || rows.expanded.is_visible_quat(id)
                });
            let dirty_sheet = !out.dirty_tracks.is_empty()
                && sheet
                && out
                    .visible_rows
                    .iter()
                    .any(|row| out.dirty_tracks.binary_search(&row.track_id).is_ok());
            let dirty_ruler_markers = out.dirty_tracks.iter().any(|&id| {
                doc.track(id).is_some_and(|e| {
                    matches!(e.kind(), crate::model::TrackKind::Marker(_))
                        && e.properties()
                            .flags
                            .contains(crate::model::TrackFlags::RULER_PINNED)
                })
            });
            let meta_sheet = !out.metadata_tracks.is_empty()
                && sheet
                && out
                    .visible_rows
                    .iter()
                    .any(|row| out.metadata_tracks.binary_search(&row.track_id).is_ok());
            let meta_graph = !out.metadata_tracks.is_empty()
                && graph
                && out.metadata_tracks.iter().any(|&id| {
                    rows.expanded.is_visible_curve(id) || rows.expanded.is_visible_quat(id)
                });
            let meta_dense = !out.metadata_tracks.is_empty()
                && graph
                && out
                    .interaction
                    .dense_graph_keys
                    .iter()
                    .any(|k| out.metadata_tracks.binary_search(&k.track_id).is_ok());
            UpdatedLayers {
                ruler: flags.ruler,
                rows: flags.layout || flags.rows,
                geometry: (sheet && (flags.layout || flags.geometry))
                    || dirty_sheet
                    || dirty_ruler_markers
                    || meta_sheet
                    || meta_graph
                    || (graph && (flags.curves || flags.layout))
                    || dirty_graph,
                curves: flags.clear_graph
                    || (graph && (flags.curves || flags.layout || curve_style_changed))
                    || dirty_graph
                    || meta_graph,
                selection: flags.selection
                    || (!session.selection.is_empty()
                        && (flags.layout
                            || flags.rows
                            || flags.geometry
                            || flags.curves
                            || dirty_graph
                            || dirty_sheet)),
                hover: flags.hover_target || flags.hover_time,
                controls: flags.clear_graph
                    || meta_dense
                    || graph
                        && (flags.selection
                            || ((flags.layout || flags.curves || dirty_graph)
                                && (!session.selection.keys.is_empty()
                                    || state.hovered.and_then(HoverTarget::key).is_some()))
                            || flags.hover_target
                                && (out.interaction.hovered.and_then(HoverTarget::key).is_some()
                                    || state.hovered.and_then(HoverTarget::key).is_some())),
                playhead: flags.playhead,
                overlay: flags.overlay
                    || (sheet
                        && (flags.layout || flags.selection)
                        && (out.retime_cage_px.is_some()
                            || session.overlay_input().retime_cage.is_some()))
                    || (graph
                        && (flags.curves || flags.layout || dirty_graph)
                        && session.overlay_input().retime_cage.is_some())
                    || (graph
                        && (flags.curves
                            || flags.layout
                            || (dirty_graph && state.overlay.locks.is_none()))
                        && (!out.ghost_keys.is_empty()
                            || !session.overlay_input().ghost_keys.is_empty()
                            || !out.ghost_curve_segments.is_empty()
                            || !session.overlay_input().ghost_curves.is_empty()
                            || out.value_snap_guide_px.is_some()
                            || session.overlay_input().value_snap_guide.is_some()))
                    || (flags.layout
                        && (!session.overlay_input().ripple_ghosts.is_empty()
                            || !out.ghost_keys.is_empty()
                            || !session.overlay_input().ghost_keys.is_empty())),
            }
        };
    if out
        .view_stamp
        .is_none_or(|s| s.document.structure != stamp.document.structure)
    {
        out.capture_structure(doc, &rows);
    }
    if layers.ruler {
        solve_rulers(doc, vp, window, out)?;
    }
    if layers.playhead {
        out.playhead_x_px = finite_pixel(window.x(session.playback().playhead()));
    }
    if layers.rows {
        out.damage.push(ProjectionDamage::Rows);
    }
    if flags.layout {
        out.damage.push(ProjectionDamage::Layout);
    }
    if flags.transform
        || flags.ruler
        || (flags.curves && out.dirty_tracks.is_empty() && layers.curves)
    {
        out.damage.push(ProjectionDamage::Transform);
    }
    for &track in &out.dirty_tracks {
        if (rows.expanded.is_visible_curve(track) || rows.expanded.is_visible_quat(track))
            && vp.pane_y_ranges().graph.is_some()
            || (vp.pane_y_ranges().dopesheet.is_some()
                && out.visible_rows.iter().any(|row| row.track_id == track))
        {
            out.damage.push(ProjectionDamage::Track(track));
        }
    }
    for &track in &out.metadata_tracks {
        if out.dirty_tracks.binary_search(&track).is_err()
            && (((rows.expanded.is_visible_curve(track) || rows.expanded.is_visible_quat(track))
                && vp.pane_y_ranges().graph.is_some())
                || (vp.pane_y_ranges().dopesheet.is_some()
                    && out.visible_rows.iter().any(|row| row.track_id == track)))
        {
            out.damage.push(ProjectionDamage::Track(track));
        }
    }
    if flags.styles {
        out.damage.push(ProjectionDamage::Styles);
    }
    let mut storage_rebased = false;
    let mut control_rebased = false;
    if layers.selection
        || layers.hover
        || layers.controls
        || layers.rows
        || layers.geometry
        || layers.curves
        || layers.overlay
        || flags.styles
    {
        let overlay = session.overlay_input();
        let mut selected = core::mem::take(&mut out.scratch_selected_keys);
        let keys = if layers.selection
            || layers.geometry
            || layers.curves
            || (layers.overlay && overlay.retime_cage.is_some())
        {
            sorted_keys(&overlay, &mut selected)
        } else {
            &[]
        };
        let input = ProjectionInput {
            window,
            overlay: &overlay,
            keys,
            dense_output: vp.dense_curve_output,
            extrapolation_visibility: vp.extrapolation_visibility,
            quat_graph_mode: vp.quat_graph_mode,
            read_view: identity.read_view,
            rows: &rows,
        };
        let result = render(doc, vp, input, out, &mut layers, &flags, false);
        selected.clear();
        out.scratch_selected_keys = selected;
        let outcome = result?;
        storage_rebased = outcome.storage_rebased;
        control_rebased = outcome.control_rebased;
    }
    if storage_rebased {
        out.damage.push(ProjectionDamage::StorageRebased);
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
    out.projected_playhead = session.playback().playhead();
    if out.last_pinned_rows_rev != session.pinned_rows.revision() {
        out.capture_pinned_rows(session);
    }
    out.layer_revisions
        .bump(layers, storage_rebased, control_rebased);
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
    build_with_rows(doc, read_view, viewport, overlay, None, snapshot)
}

fn build_with_rows(
    doc: &mut TimelineDoc,
    read_view: ReadView,
    viewport: &Viewport2D,
    overlay: &ViewOverlayInput<'_>,
    borrowed_rows: Option<&PaneRows>,
    snapshot: &mut TimelineViewSnapshot,
) -> Result<()> {
    snapshot.clear();
    let result = build(doc, read_view, viewport, overlay, borrowed_rows, snapshot);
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
    borrowed_rows: Option<&PaneRows>,
    snapshot: &mut TimelineViewSnapshot,
) -> Result<()> {
    let identity = resolve_identity(doc, read_view)?;
    let read_view = identity.read_view;
    let window = TimeWindow::new(viewport)?;

    solve_rulers(doc, viewport, window, snapshot)?;

    let mut owned_rows = if borrowed_rows.is_none() {
        let mut rows = core::mem::take(&mut snapshot.standalone_rows);
        rows.rebuild(doc, overlay, &viewport.layout);
        Some(rows)
    } else {
        None
    };
    let rows_ref = borrowed_rows.unwrap_or_else(|| owned_rows.as_ref().expect("standalone rows"));
    let mut selected = core::mem::take(&mut snapshot.scratch_selected_keys);
    let keys = sorted_keys(overlay, &mut selected);
    let input = ProjectionInput {
        window,
        overlay,
        keys,
        dense_output: viewport.dense_curve_output,
        extrapolation_visibility: viewport.extrapolation_visibility,
        quat_graph_mode: viewport.quat_graph_mode,
        read_view,
        rows: rows_ref,
    };
    snapshot.playhead_x_px = finite_pixel(window.x(overlay.playhead));
    let mut layers = UpdatedLayers::ALL;
    let result = render(
        doc,
        viewport,
        input,
        snapshot,
        &mut layers,
        &Invalidation::default(),
        true,
    );
    if let Some(rows) = owned_rows.take() {
        snapshot.standalone_rows = rows;
    }
    selected.clear();
    snapshot.scratch_selected_keys = selected;
    result?;
    snapshot.identity = Some(identity);
    Ok(())
}

struct RenderOutcome {
    storage_rebased: bool,
    control_rebased: bool,
}

fn render(
    doc: &mut TimelineDoc,
    viewport: &Viewport2D,
    input: ProjectionInput<'_>,
    snapshot: &mut TimelineViewSnapshot,
    layers: &mut UpdatedLayers,
    flags: &Invalidation,
    full: bool,
) -> Result<RenderOutcome> {
    let panes = viewport.pane_y_ranges();
    let sheet = panes.dopesheet.is_some_and(|(a, b)| a < b);
    let mut storage_rebased = full;
    let mut control_rebased = false;
    if layers.rows {
        snapshot.visible_rows.clear();
        snapshot.channel_roles.refresh(doc);
        let (metrics, pinned_height) = super::summary::project_rows_with_sticky(
            doc,
            viewport,
            input.overlay,
            &mut snapshot.visible_rows,
            Some(input.rows),
            Some(&snapshot.channel_roles),
            &mut snapshot.sticky_layout,
        )?;
        snapshot.row_metrics = metrics;
        snapshot.pinned_rows_height_px = pinned_height;
    }
    let redraw_sheet = full || flags.geometry || flags.layout;
    if redraw_sheet {
        let had_sheet_storage = !snapshot.row_sizes.is_empty()
            || !snapshot.dopesheet_keys.is_empty()
            || !snapshot.summary_keys.is_empty()
            || !snapshot.density_spans.is_empty()
            || !snapshot.clips.is_empty()
            || !snapshot.clip_warp_points.is_empty()
            || !snapshot.markers.is_empty()
            || !snapshot.ruler_markers.is_empty()
            || !snapshot.hold_spans.is_empty()
            || !snapshot.color_ramp_strips.is_empty()
            || !snapshot.discrete_spans.is_empty();
        snapshot.row_sizes.clear();
        snapshot.row_offsets.clear();
        snapshot.dopesheet_keys.clear();
        snapshot.summary_keys.clear();
        snapshot.density_spans.clear();
        snapshot.clips.clear();
        snapshot.clip_media_segments.clear();
        snapshot.clip_warp_points.clear();
        snapshot.crossfades.clear();
        snapshot.markers.clear();
        snapshot.ruler_markers.clear();
        snapshot.hold_spans.clear();
        snapshot.color_ramp_strips.clear();
        snapshot.color_ramp_stops.clear();
        snapshot.discrete_spans.clear();
        if sheet || had_sheet_storage {
            storage_rebased = true;
        }
    }
    let mut discrete_changed = redraw_sheet;
    if sheet && (redraw_sheet || !snapshot.dirty_tracks.is_empty()) {
        let (rebased, disc) = super::summary::project(doc, input, snapshot, !redraw_sheet)?;
        storage_rebased |= rebased;
        discrete_changed |= disc;
    }
    let dirty_ruler_markers = !redraw_sheet
        && snapshot.dirty_tracks.iter().any(|&id| {
            doc.track(id).is_some_and(|e| {
                matches!(e.kind(), crate::model::TrackKind::Marker(_))
                    && e.properties()
                        .flags
                        .contains(crate::model::TrackFlags::RULER_PINNED)
            })
        });
    let ruler_markers_changed = redraw_sheet || dirty_ruler_markers;
    if ruler_markers_changed {
        super::summary::project_ruler_markers(doc, input, snapshot)?;
    }
    if redraw_sheet || discrete_changed || ruler_markers_changed {
        super::summary::rebuild_inline_labels(doc, input.read_view, snapshot);
    }
    let redraw_graph = full || flags.layout || flags.curves;
    if redraw_graph {
        snapshot.scratch_curve_ranges.clear();
        snapshot.curve_offsets.clear();
        snapshot.curve_by_slot.clear();
        snapshot.curve_key_lod_alpha.clear();
        snapshot.curve_flags.clear();
        snapshot.curve_segments.clear();
        snapshot.segment_spans.clear();
        snapshot.m4_points.clear();
        snapshot.m4_strips.clear();
        snapshot.polyline_points.clear();
        snapshot.graph_keys.clear();
        snapshot.m4_spans.clear();
        snapshot.quat_discontinuities.clear();
        snapshot.y_axis_info.normalization_ranges.clear();
        snapshot.y_axis_info.effective_mode = YAxisMode::Raw;
        snapshot.y_axis_info.unit = None;
        snapshot.y_axis_info.min_label = 0.;
        snapshot.y_axis_info.max_label = 0.;
        if panes.graph.is_some() || flags.clear_graph {
            storage_rebased = true;
        }
    }
    if layers.curves
        && (redraw_graph || !snapshot.dirty_tracks.is_empty())
        && let Some(pane) = panes.graph.filter(|(a, b)| a < b)
    {
        let mode = match viewport.mode {
            ViewMode::DopeSheet => YAxisMode::Raw,
            ViewMode::GraphEditor { y_mode } | ViewMode::Split { y_mode, .. } => y_mode,
        };
        storage_rebased |= super::graph::project(
            doc,
            input,
            mode,
            [viewport.value_min, viewport.value_max],
            pane,
            snapshot,
            !redraw_graph,
        )?
        .1;
    }
    if (layers.curves || flags.styles) && panes.graph.is_some_and(|(a, b)| a < b) {
        super::graph::refresh_curve_flags(input, snapshot);
    }
    if !snapshot.metadata_tracks.is_empty() {
        apply_key_metadata_in_place(doc, input, snapshot, sheet && !redraw_sheet, !redraw_graph);
    }
    let axis = snapshot.value_axis(viewport).ok();
    if layers.selection {
        snapshot.interaction.clear_selection();
        super::summary::select(doc, input, snapshot);
        super::graph::select(doc, input, snapshot)?;
    }
    if layers.hover {
        snapshot.interaction.hovered = input.overlay.hovered;
        snapshot.interaction.cursor = input.overlay.cursor;
        snapshot.interaction.hover_time = input.overlay.hover_time.and_then(|tick| {
            let time = TickReal::from_tick(tick);
            input.window.contains(time).then(|| HoverTimeCursor {
                tick,
                x_px: input.window.visible_x(time),
            })
        });
        snapshot.interaction.razor_guide = input.overlay.razor_preview.and_then(|razor| {
            let time = TickReal::from_tick(razor.tick);
            if !input.window.contains(time) {
                return None;
            }
            let (pane_top, pane_bottom) = panes.dopesheet.filter(|(a, b)| a < b)?;
            let (y_top, y_bottom) = if razor.all_tracks {
                (pane_top, pane_bottom)
            } else if let Some(track_id) = razor.track_id {
                let row_idx = visible_row_index(input, snapshot, track_id)?;
                let row = snapshot.visible_rows[row_idx];
                let (clip_top, clip_bottom) = if row.row_pinned {
                    (
                        pane_top,
                        (pane_top + snapshot.pinned_rows_height_px).min(pane_bottom),
                    )
                } else {
                    (
                        (pane_top + snapshot.pinned_rows_height_px).min(pane_bottom),
                        pane_bottom,
                    )
                };
                let top = row.row_y_px.max(clip_top);
                let bottom = (row.row_y_px + row.height_px).min(clip_bottom);
                if top >= bottom {
                    return None;
                }
                (top, bottom)
            } else {
                (pane_top, pane_bottom)
            };
            Some(VisibleRazorGuide {
                tick: razor.tick,
                x_px: input.window.visible_x(time),
                y_top,
                y_bottom,
                all_tracks: razor.all_tracks,
                track_id: razor.track_id,
                clip_id: razor.clip_id,
                allowed: razor.allowed,
            })
        });
    }
    if layers.controls {
        let hover_only = flags.hover_target && !layers.selection && !layers.curves && !redraw_graph;
        control_rebased = super::graph::controls(doc, input, axis, snapshot, hover_only)?;
    }
    if full
        || flags.hover_target
        || layers.rows
        || layers.geometry
        || layers.curves
        || layers.controls
    {
        let before = snapshot.interaction.hovered_indices;
        snapshot.interaction.hovered_indices = resolve_hovered_indices(doc, input, snapshot);
        if snapshot.interaction.hovered_indices != before {
            layers.hover = true;
        }
    }
    if layers.overlay {
        snapshot.snap_guides_px.clear();
        snapshot.value_snap_guide_px = None;
        snapshot.ghost_keys.clear();
        snapshot.ghost_curve_segments.clear();
        snapshot.ghost_polyline_points.clear();
        snapshot.context_range_x_px = None;
        snapshot.clip_media_bounds_px = None;
        snapshot.ripple_ghosts_px.clear();
        project_overlays(doc, viewport, input, axis, snapshot);
    }
    Ok(RenderOutcome {
        storage_rebased,
        control_rebased,
    })
}

fn apply_key_metadata_in_place(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    snapshot: &mut TimelineViewSnapshot,
    patch_sheet: bool,
    patch_graph: bool,
) {
    for i in 0..snapshot.metadata_tracks.len() {
        let track_id = snapshot.metadata_tracks[i];
        if snapshot.dirty_tracks.binary_search(&track_id).is_ok() {
            continue;
        }
        if patch_sheet
            && let Some(row_idx) = visible_row_index(input, snapshot, track_id)
            && let (Some(offsets), Some(sizes)) = (
                snapshot.row_offsets.get(row_idx),
                snapshot.row_sizes.get(row_idx),
            )
        {
            let start = offsets[0];
            let end = start + sizes[0];
            if let Some(keys) = snapshot.dopesheet_keys.get_mut(start..end) {
                for key in keys {
                    key.flags = KeyMarkerFlags::new(
                        doc.key_type(track_id, key.key_id),
                        key.has_dual_value(),
                    );
                }
            }
        }
        if patch_graph {
            if let Some(&first_idx) = snapshot.curve_by_slot.get(track_id.index() as usize) {
                let mut idx = first_idx;
                while let Some(range) = snapshot.curve_offsets.get(idx) {
                    if range.track_id != track_id {
                        break;
                    }
                    if let Some(keys) = snapshot.graph_keys.get_mut(range.graph_keys.clone()) {
                        for key in keys {
                            key.key_type = doc.key_type(track_id, key.key_id);
                        }
                    }
                    idx += 1;
                }
            }
            for key in &mut snapshot.interaction.dense_graph_keys {
                if key.track_id == track_id {
                    key.key_type = doc.key_type(track_id, key.key_id);
                }
            }
        }
    }
}

fn project_overlays(
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    input: ProjectionInput<'_>,
    axis: Option<ValueAxis>,
    snapshot: &mut TimelineViewSnapshot,
) {
    let window = input.window;
    let overlay = input.overlay;
    snapshot.work_range_x_px = overlay.work_range.and_then(|range| window.range_x(range));
    snapshot.context_range_x_px = overlay.context_range.map(|range| {
        (
            window.visible_x(range.start().into()),
            window.visible_x(range.end().into()),
        )
    });
    snapshot.clip_media_bounds_px = overlay.clip_media_bounds.and_then(|bounds| {
        let start = TickReal::from_tick(bounds.start);
        let end = TickReal::from_tick(bounds.end);
        if start > end {
            return None;
        }
        let min = start.max(window.min);
        let max = end.min(window.max);
        (min <= max && (min < max || window.contains(start)))
            .then(|| (window.visible_x(min), window.visible_x(max)))
    });
    snapshot.loop_enabled = overlay.loop_enabled || overlay.loop_range.is_some();
    snapshot.loop_range_x_px = overlay.loop_range.and_then(|range| window.range_x(range));
    snapshot.loop_selection_x_px = overlay
        .loop_selection
        .or(overlay.loop_range)
        .and_then(|range| window.range_x(range));
    snapshot
        .snap_guides_px
        .extend(overlay.snap_guides.iter().filter_map(|guide| {
            let time = guide.tick.into();
            window.contains(time).then(|| VisibleSnapGuide {
                tick: guide.tick,
                x_px: window.visible_x(time),
                kind: guide.kind,
                target: guide.target,
            })
        }));
    let curve_axis_for = |track_id: TrackId, base_axis: ValueAxis| -> Option<ValueAxis> {
        let curve_idx = *snapshot.curve_by_slot.get(track_id.index() as usize)?;
        snapshot
            .curve_offsets
            .get(curve_idx)
            .filter(|r| r.track_id == track_id)?;
        Some(
            snapshot
                .y_axis_info
                .normalization_ranges
                .get(curve_idx)
                .map_or(base_axis, |r| base_axis.with_range([r.min, r.max])),
        )
    };
    snapshot.value_snap_guide_px = overlay.value_snap_guide.zip(axis).and_then(|(guide, ax)| {
        if !guide.value.is_finite() {
            return None;
        }
        let target_axis = match guide.track_id {
            Some(track_id) => curve_axis_for(track_id, ax)?,
            None => ax,
        };
        let y = target_axis.value_to_y(guide.value);
        (y.is_finite() && y >= target_axis.top_px() && y <= target_axis.bottom_px()).then(|| {
            VisibleValueSnapGuide {
                value: guide.value,
                y_px: finite_pixel(y),
                kind: guide.kind,
            }
        })
    });
    if !overlay.ghost_keys.is_empty() {
        let panes = viewport.pane_y_ranges();
        let has_sheet = panes.dopesheet.is_some_and(|(a, b)| a < b);
        for &src in overlay.ghost_keys {
            let time = TickReal::from_tick(src.tick);
            if !window.contains(time) {
                continue;
            }
            let x_px = window.visible_x(time);
            let row_idx = has_sheet
                .then(|| visible_row_index(input, snapshot, src.track_id))
                .flatten();
            let (row_index, sheet_y_px) = row_idx.map_or((None, None), |idx| {
                let row = snapshot.visible_rows[idx];
                (
                    Some(row.row_index),
                    Some(super::RowAxis::center_px(row.row_y_px, row.height_px)),
                )
            });
            let graph_y_px = src.value.zip(axis).and_then(|(val, base_axis)| {
                if !val.is_finite() {
                    return None;
                }
                let curve_axis = curve_axis_for(src.track_id, base_axis)?;
                let y = curve_axis.value_to_y(val);
                (y.is_finite() && y >= curve_axis.top_px() && y <= curve_axis.bottom_px())
                    .then(|| finite_pixel(y))
            });
            if sheet_y_px.is_some() || graph_y_px.is_some() {
                snapshot.ghost_keys.push(VisibleGhostKey {
                    track_id: src.track_id,
                    key_id: src.key_id,
                    row_index,
                    x_px,
                    sheet_y_px,
                    graph_y_px,
                });
            }
        }
    }
    if !overlay.ghost_curves.is_empty()
        && let Some(base_axis) = axis
    {
        let doc_id = doc.doc_id();
        let instance_id = doc.instance_id();
        for ghost in overlay.ghost_curves {
            if ghost.source_doc_id != doc_id || ghost.source_instance != instance_id {
                continue;
            }
            let Some(curve_axis) = curve_axis_for(ghost.track_id, base_axis).or_else(|| {
                (snapshot.y_axis_info.effective_mode != YAxisMode::Normalized).then_some(base_axis)
            }) else {
                continue;
            };
            super::graph::project_ghost_curve(
                ghost,
                input,
                curve_axis,
                &mut snapshot.ghost_curve_segments,
                &mut snapshot.ghost_polyline_points,
            );
        }
    }
    snapshot.selection_rect = overlay.selection_rect;
    snapshot.retime_cage_px = overlay.retime_cage.map(|cage| {
        let sheet_y_range_px = viewport.pane_y_ranges().dopesheet.and_then(|pane| {
            let row_axis = input.rows.expanded.for_pane(viewport, pane);
            let sticky = &snapshot.sticky_layout;
            let mut pinned_span: Option<(f64, f64)> = None;
            let mut scroll_span: Option<(f64, f64)> = None;
            for (i, &track) in input.rows.expanded.rows().iter().enumerate() {
                if !input.selected_keys(track).is_empty()
                    && input
                        .rows
                        .topology
                        .get(track)
                        .is_some_and(|node| !node.effective_locked)
                {
                    if let Some(slot) = sticky.pinned_slot_for_index(i) {
                        let (top, bottom) = sticky.pinned_screen_bounds(slot);
                        pinned_span = Some(match pinned_span {
                            Some((lo, hi)) => (lo.min(top), hi.max(bottom)),
                            None => (top, bottom),
                        });
                    } else {
                        let (top, bottom) = sticky.scrollable_screen_bounds(row_axis, i);
                        scroll_span = Some(match scroll_span {
                            Some((lo, hi)) => (lo.min(top), hi.max(bottom)),
                            None => (top, bottom),
                        });
                    }
                }
            }
            let scroll_top = sticky.scrollable_pane_top_px();
            let clipped_pinned = pinned_span.and_then(|(top, bottom)| {
                let lo = top.max(sticky.pane_top_px());
                let hi = bottom.min(scroll_top);
                (lo < hi).then_some((lo, hi))
            });
            let clipped_scroll = scroll_span.and_then(|(top, bottom)| {
                let lo = top.max(scroll_top);
                let hi = bottom.min(sticky.pane_bottom_px());
                (lo < hi).then_some((lo, hi))
            });
            let (lo, hi) = match (clipped_pinned, clipped_scroll) {
                (Some((a0, a1)), Some((b0, b1))) => (a0.min(b0), a1.max(b1)),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => return None,
            };
            Some((finite_pixel(lo), finite_pixel(hi)))
        });
        VisibleRetimeCage {
            x0: finite_pixel(window.x(cage.min_tick.into())),
            x1: finite_pixel(window.x(cage.max_tick.into())),
            pivot_x_px: finite_pixel(window.x(cage.pivot_tick.into())),
            y_range_px: axis
                .zip(cage.min_val.zip(cage.max_val))
                .and_then(|(axis, (min, max))| {
                    (min.is_finite() && max.is_finite()).then(|| {
                        (
                            finite_pixel(axis.value_to_y(max)),
                            finite_pixel(axis.value_to_y(min)),
                        )
                    })
                }),
            sheet_y_range_px,
        }
    });
    if viewport.pane_y_ranges().dopesheet.is_none() {
        return;
    }
    for ghost in overlay.ripple_ghosts {
        let Some((x0, x1)) = window.range_x(ghost.range) else {
            continue;
        };
        let Some(row_idx) = visible_row_index(input, snapshot, ghost.track_id) else {
            continue;
        };
        let row = snapshot.visible_rows[row_idx];
        snapshot.ripple_ghosts_px.push(VisibleRippleGhost {
            track_id: ghost.track_id,
            clip_id: ghost.clip_id,
            row_index: row.row_index,
            x0,
            x1,
            row_y: row.row_y_px,
            height: row.height_px,
        });
    }
}

#[derive(Clone, Copy)]
pub(super) struct ProjectionInput<'a> {
    pub rows: &'a PaneRows,
    pub window: TimeWindow,
    pub overlay: &'a ViewOverlayInput<'a>,
    pub keys: &'a [(TrackId, KeyId)],
    pub dense_output: super::DenseCurveOutput,
    pub extrapolation_visibility: super::ExtrapolationVisibility,
    pub quat_graph_mode: super::QuatGraphMode,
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

pub(super) type TimeWindow = super::TimeAxis;

pub(super) fn finite_pixel(value: f64) -> f32 {
    let max = f64::from(f32::MAX);
    value.clamp(-max, max) as f32
}

fn visible_row_index(
    input: ProjectionInput<'_>,
    snapshot: &TimelineViewSnapshot,
    track_id: TrackId,
) -> Option<usize> {
    snapshot.visible_row_index_of(&input.rows.expanded, track_id)
}

fn key_tick_in_view(
    doc: &TimelineDoc,
    read_view: ReadView,
    track_id: TrackId,
    key_id: KeyId,
) -> Option<Tick> {
    let preview = matches!(read_view, ReadView::Preview(_));
    match doc.track(track_id)?.kind() {
        crate::model::TrackKind::Curve(c) => {
            if let Ok(crate::model::preview::ResolvedCurveTrack::Preview(p)) =
                doc.resolve_curve_track(track_id, read_view)
            {
                let dense = p.projected().dense_index(key_id)?;
                Some(p.projected().samples().times()[dense])
            } else {
                let dense = c.dense_index(key_id)?;
                Some(c.times()[dense])
            }
        }
        crate::model::TrackKind::Quat(q) => {
            let dense = q.dense_index(key_id)?;
            Some(
                doc.preview()
                    .quat(track_id)
                    .filter(|_| preview)
                    .map_or(q.times()[dense], |p| p.gesture_keys()[dense].current.tick),
            )
        }
        crate::model::TrackKind::Discrete(d) => {
            let dense = d.dense_index(key_id)?;
            Some(
                doc.preview()
                    .discrete(track_id)
                    .filter(|_| preview)
                    .map_or(d.times()[dense], |p| p.gesture_keys()[dense].current.0),
            )
        }
        _ => None,
    }
}

fn find_dopesheet_key(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    snapshot: &TimelineViewSnapshot,
    track_id: TrackId,
    key_id: KeyId,
    tick: Option<Tick>,
) -> Option<u32> {
    let row = visible_row_index(input, snapshot, track_id)?;
    let start = snapshot.row_offsets.get(row)?[0];
    let len = snapshot.row_sizes.get(row)?[0];
    let slice = snapshot.dopesheet_keys.get(start..start + len)?;
    if let Some(tick) = tick {
        let mut idx = slice.partition_point(|k| k.tick < tick);
        while idx < slice.len() && slice[idx].tick == tick {
            if slice[idx].key_id == key_id {
                return u32::try_from(start + idx).ok();
            }
            idx += 1;
        }
    }
    let _ = doc;
    slice
        .iter()
        .position(|k| k.key_id == key_id)
        .and_then(|i| u32::try_from(start + i).ok())
}

fn find_graph_key(
    snapshot: &TimelineViewSnapshot,
    track_id: TrackId,
    key_id: KeyId,
    tick: Option<Tick>,
) -> Option<u32> {
    let mut series_idx = *snapshot.curve_by_slot.get(track_id.index() as usize)?;
    while let Some(curve) = snapshot.curve_offsets.get(series_idx) {
        if curve.track_id != track_id {
            break;
        }
        let range = curve.graph_keys.clone();
        if let Some(slice) = snapshot.graph_keys.get(range.clone()) {
            if let Some(tick) = tick {
                let mut idx = slice.partition_point(|k| k.tick < tick);
                while idx < slice.len() && slice[idx].tick == tick {
                    if slice[idx].key_id == key_id {
                        return u32::try_from(range.start + idx).ok();
                    }
                    idx += 1;
                }
            }
            if let Some(i) = slice.iter().position(|k| k.key_id == key_id) {
                return u32::try_from(range.start + i).ok();
            }
        }
        series_idx += 1;
    }
    None
}

fn find_dense_graph_key(
    snapshot: &TimelineViewSnapshot,
    track_id: TrackId,
    key_id: KeyId,
) -> Option<u32> {
    snapshot
        .interaction
        .dense_graph_keys
        .iter()
        .rposition(|k| k.track_id == track_id && k.key_id == key_id)
        .and_then(|i| u32::try_from(i).ok())
}

fn resolve_hovered_indices(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    snapshot: &TimelineViewSnapshot,
) -> HoveredIndices {
    let Some(target) = snapshot.interaction.hovered else {
        return HoveredIndices::default();
    };
    let mut out = HoveredIndices::default();
    match target {
        HoverTarget::Row { track_id } => {
            out.row =
                visible_row_index(input, snapshot, track_id).and_then(|i| u32::try_from(i).ok());
        }
        HoverTarget::Key { track_id, key_id } => {
            let tick = key_tick_in_view(doc, input.read_view, track_id, key_id);
            out.dopesheet_key = find_dopesheet_key(doc, input, snapshot, track_id, key_id, tick);
            out.graph_key = find_graph_key(snapshot, track_id, key_id, tick);
            out.dense_graph_key = find_dense_graph_key(snapshot, track_id, key_id);
        }
        HoverTarget::TangentHandle {
            track_id,
            key_id,
            side,
        } => {
            let tick = key_tick_in_view(doc, input.read_view, track_id, key_id);
            out.dopesheet_key = find_dopesheet_key(doc, input, snapshot, track_id, key_id, tick);
            out.graph_key = find_graph_key(snapshot, track_id, key_id, tick);
            out.dense_graph_key = find_dense_graph_key(snapshot, track_id, key_id);
            out.tangent_handle = snapshot
                .interaction
                .tangent_handles
                .iter()
                .rposition(|h| h.track_id == track_id && h.key_id == key_id && h.side == side)
                .and_then(|i| u32::try_from(i).ok());
        }
        HoverTarget::ClipBody { track_id, clip_id }
        | HoverTarget::ClipEdge {
            track_id, clip_id, ..
        }
        | HoverTarget::ClipFadeHandle {
            track_id, clip_id, ..
        }
        | HoverTarget::ClipWarpKey {
            track_id, clip_id, ..
        } => {
            if let Some(row) = visible_row_index(input, snapshot, track_id)
                && let (Some(offsets), Some(sizes)) =
                    (snapshot.row_offsets.get(row), snapshot.row_sizes.get(row))
            {
                let start = offsets[3];
                let len = sizes[3];
                if let Some(slice) = snapshot.clips.get(start..start + len) {
                    let clip_start = {
                        #[cfg(feature = "nle")]
                        {
                            if matches!(input.read_view, ReadView::Preview(_)) {
                                doc.preview()
                                    .clip(clip_id)
                                    .map(|c| c.start)
                                    .or_else(|| doc.clip(clip_id).map(|c| c.start))
                            } else {
                                doc.clip(clip_id).map(|c| c.start)
                            }
                        }
                        #[cfg(not(feature = "nle"))]
                        {
                            doc.clip(clip_id).map(|c| c.start)
                        }
                    };
                    if let Some(t) = clip_start {
                        let mut idx = slice.partition_point(|c| c.range.start() < t);
                        while idx < slice.len() && slice[idx].range.start() == t {
                            if slice[idx].clip_id == clip_id {
                                out.clip = u32::try_from(start + idx).ok();
                                break;
                            }
                            idx += 1;
                        }
                    }
                    if out.clip.is_none() {
                        out.clip = slice
                            .iter()
                            .position(|c| c.clip_id == clip_id)
                            .and_then(|i| u32::try_from(start + i).ok());
                    }
                }
            }
        }
        HoverTarget::LoopRangeEdge { .. }
        | HoverTarget::LoopRangeBody
        | HoverTarget::WorkRangeEdge { .. }
        | HoverTarget::WorkRangeBody => {}
        HoverTarget::Marker {
            track_id,
            marker_id,
        }
        | HoverTarget::MarkerEdge {
            track_id,
            marker_id,
            ..
        } => {
            if let Some(row) = visible_row_index(input, snapshot, track_id)
                && let (Some(offsets), Some(sizes)) =
                    (snapshot.row_offsets.get(row), snapshot.row_sizes.get(row))
            {
                let start = offsets[6];
                let len = sizes[6];
                if let Some(slice) = snapshot.markers.get(start..start + len) {
                    let marker_start = if matches!(input.read_view, ReadView::Preview(_)) {
                        doc.preview()
                            .marker(marker_id)
                            .map(|m| m.range.start())
                            .or_else(|| doc.marker(marker_id).map(|m| m.range.start()))
                    } else {
                        doc.marker(marker_id).map(|m| m.range.start())
                    };
                    if let Some(t) = marker_start {
                        let mut idx = slice.partition_point(|m| m.range.start() < t);
                        while idx < slice.len() && slice[idx].range.start() == t {
                            if slice[idx].marker_id == marker_id {
                                out.marker = u32::try_from(start + idx).ok();
                                break;
                            }
                            idx += 1;
                        }
                    }
                    if out.marker.is_none() {
                        out.marker = slice
                            .iter()
                            .position(|m| m.marker_id == marker_id)
                            .and_then(|i| u32::try_from(start + i).ok());
                    }
                }
            }
        }
    }
    out
}
