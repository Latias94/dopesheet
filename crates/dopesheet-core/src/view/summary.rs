use alloc::vec::Vec;
use core::ops::{ControlFlow, Range};

use crate::curve::{Interpolation, QuatInterp, monotone_span_handles};
use crate::error::{CoreError, Result};
use crate::eval::EvalCursor;
use crate::eval::curve_eval::resolved_sampler;
use crate::eval::events::visit_clip_media_spans;
use crate::id::{ClipId, KeyId, TrackId};
use crate::model::{
    ChannelGroup, Clip, ClipTimeWarp, ClipTrack, CurveSamples, CurveTrack, DiscreteKind,
    DiscreteTrack, QuatTrack, TimelineDoc, TrackFlags, TrackKind,
    preview::{PreviewKey, ReadView, ResolvedCurveTrack},
};
use crate::time::{Tick, TickRange, TickReal};

use super::snapshot::{ProjectionInput, TimeWindow, finite_pixel};
use super::{
    DensitySpan, RowAxis, SummaryKeyMarker, TimelineViewSnapshot, Viewport2D, VisibleClip,
    VisibleClipFade, VisibleClipMediaSegment, VisibleClipWarpPoint, VisibleColorRampStrip,
    VisibleColorStop, VisibleCrossfade, VisibleDiscreteSpan, VisibleHoldSpan, VisibleKeyMarker,
    VisibleMarker, VisibleRulerMarker, VisibleTrackKind, VisibleTrackRow,
};

const MIN_KEY_GAP_PX: f64 = 3.0;
const CLUSTER_MERGE_PX: f64 = 4.0;
const MAX_ISOLATED_SAME_TICK_KEYS: usize = 4;
const MIN_FADE_HANDLE_CLIP_WIDTH_PX: f64 = 24.0;
const MAX_CLIP_MEDIA_SEGMENTS: usize = 64;
const MAX_COLOR_RAMP_STOPS: usize = 64;
const MAX_CLIP_WARP_POINTS: usize = 512;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RowMetrics {
    pub total_rows: usize,
    pub content_height_px: f32,
    pub max_scroll_y_px: f32,
}

fn pane(viewport: &Viewport2D) -> (f32, f32) {
    // A graph-only view can still display a full-height independent outliner.
    let top = viewport.effective_ruler_height_px();
    viewport
        .pane_y_ranges()
        .dopesheet
        .unwrap_or((top, viewport.canvas_px.1.max(top)))
}

/// Projects just the on-screen rows and measures the entire filtered tree.
pub fn project_track_rows(
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    overlay: &super::ViewOverlayInput<'_>,
    out: &mut Vec<VisibleTrackRow>,
) -> Result<RowMetrics> {
    out.clear();
    viewport.validate_for_projection()?;
    project_rows(doc, viewport, overlay, out, None, None)
}

impl crate::interaction::TimelineSession {
    pub fn project_track_rows(
        &self,
        doc: &TimelineDoc,
        out: &mut Vec<VisibleTrackRow>,
    ) -> Result<RowMetrics> {
        out.clear();
        self.check_document(doc)?;
        self.viewport.validate_for_projection()?;
        let rows = self.indexed_rows(doc)?;
        project_rows(
            doc,
            &self.viewport,
            &self.overlay_input(),
            out,
            Some(&rows),
            None,
        )
    }
}

pub(super) fn project_rows(
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    overlay: &super::ViewOverlayInput<'_>,
    out: &mut Vec<VisibleTrackRow>,
    cached: Option<&super::PaneRows>,
    roles: Option<&super::snapshot::ChannelRoleCache>,
) -> Result<RowMetrics> {
    let mut sticky = super::StickyRowLayout::default();
    let (metrics, _) =
        project_rows_with_sticky(doc, viewport, overlay, out, cached, roles, &mut sticky)?;
    Ok(metrics)
}

pub(super) fn project_rows_with_sticky(
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    overlay: &super::ViewOverlayInput<'_>,
    out: &mut Vec<VisibleTrackRow>,
    cached: Option<&super::PaneRows>,
    roles: Option<&super::snapshot::ChannelRoleCache>,
    sticky: &mut super::StickyRowLayout,
) -> Result<(RowMetrics, f32)> {
    let axis = RowAxis::for_pane(viewport, pane(viewport));
    let row_axis = cached.map_or(axis, |rows| rows.expanded.bind(axis));
    let top = row_axis.pane_top_px();
    let bottom = row_axis.pane_bottom_px();
    let scroll_y = row_axis.scroll_y_px();
    let has_effective_solo = cached.map_or_else(
        || doc.has_effective_solo(),
        |rows| rows.topology.has_effective_solo(),
    );
    let push_row = |out: &mut Vec<VisibleTrackRow>,
                    index: usize,
                    track: super::rows::TrackRow<'_>,
                    content_top: f64,
                    screen_y: f64,
                    height: f64,
                    row_pinned: bool|
     -> Result<()> {
        let track_id = track.id;
        let entry = track.entry;
        let properties = entry.properties();
        let flags = properties.flags;
        let kind = VisibleTrackKind::from(entry.kind());
        let collapsed = kind == VisibleTrackKind::Group
            && cached.map_or_else(
                || overlay.collapsed_tracks.contains(&track_id),
                |rows| {
                    rows.filter
                        .is_collapsed(rows.topology.index_of(track_id).expect("indexed row"))
                },
            );
        let row_index = u32::try_from(index).unwrap_or(u32::MAX);
        let (effective_locked, inherited_muted, solo_eligible) = if let Some(rows) = cached {
            let node = rows.topology.get(track_id).expect("indexed row");
            (
                node.effective_locked,
                node.inherited_muted,
                node.solo_eligible,
            )
        } else {
            let (muted, solo) = doc.effective_mix_flags(track_id);
            (doc.locking_track(track_id)?.is_some(), muted, solo)
        };
        let solo_dimmed = !inherited_muted && has_effective_solo && !solo_eligible;
        let has_modifiers = matches!(
            entry.kind(),
            TrackKind::Curve(curve) if !curve.modifiers().is_empty()
        );
        let channel_role = if kind == VisibleTrackKind::Curve {
            roles.map_or_else(|| doc.channel_role(track_id), |cache| cache.get(track_id))
        } else {
            None
        };
        let curve_pinned = overlay.pinned_curves.contains(&track_id);
        let ruler_pinned = flags.contains(TrackFlags::RULER_PINNED);
        let name_match = overlay
            .track_filter
            .and_then(|f| f.name_match_range(&properties.name));
        out.push(VisibleTrackRow {
            track_id,
            track_rev: entry.revision(),
            row_index,
            depth: track.depth,
            content_y_px: finite_pixel(content_top),
            row_y_px: screen_y as f32,
            height_px: finite_pixel(height),
            kind,
            collapsed,
            muted: flags.contains(TrackFlags::MUTE),
            inherited_muted,
            solo: flags.contains(TrackFlags::SOLO),
            solo_dimmed,
            effective_locked,
            locked: flags.contains(TrackFlags::LOCKED),
            has_modifiers,
            curve_pinned,
            row_pinned,
            ruler_pinned,
            name_match,
            channel_role,
            unit: properties.unit,
            color_token: track_id.index(),
        });
        Ok(())
    };
    if let Some(rows) = cached {
        let total_rows = rows.expanded.rows().len();
        let extent = row_axis.content_y(total_rows);
        sticky.prepare_indexed(&rows.expanded, row_axis, overlay.pinned_rows);
        out.reserve(
            sticky.visible_pinned_count().saturating_add(
                rows.expanded
                    .window_capacity(sticky.scrollable_pane_height_px()),
            ),
        );
        for &slot in sticky.visible_pinned() {
            let id = slot.track_id;
            let (y, _) = sticky.pinned_screen_bounds(slot);
            push_row(
                out,
                slot.expanded_index,
                super::rows::TrackRow {
                    id,
                    entry: doc.track(id).ok_or(CoreError::InvalidHandle("track"))?,
                    depth: rows.topology.get(id).expect("indexed row").depth,
                },
                slot.top_offset_px,
                y,
                slot.height_px,
                true,
            )?;
        }
        let scroll_top = sticky.scrollable_pane_top_px();
        let mut pin_cursor = 0_usize;
        for index in sticky.scrollable_visible_index_range(row_axis, total_rows) {
            let (is_pinned, removed_before) = sticky.advance_pinned_cursor(&mut pin_cursor, index);
            if is_pinned {
                continue;
            }
            let (orig_top, orig_bottom) = row_axis.content_bounds(index);
            let content_top = (orig_top - removed_before).max(0.0);
            let content_bottom = (orig_bottom - removed_before).max(content_top);
            let height = (orig_bottom - orig_top).max(0.0);
            let y = scroll_top + content_top - scroll_y;
            let end_y = scroll_top + content_bottom - scroll_y;
            if scroll_top >= bottom || y >= bottom || end_y <= scroll_top {
                continue;
            }
            let id = rows.expanded.rows()[index];
            push_row(
                out,
                index,
                super::rows::TrackRow {
                    id,
                    entry: doc.track(id).ok_or(CoreError::InvalidHandle("track"))?,
                    depth: rows.topology.get(id).expect("indexed row").depth,
                },
                content_top,
                y,
                height,
                false,
            )?;
        }
        Ok((
            sticky.metrics(total_rows, extent),
            sticky.pinned_rows_height_px(),
        ))
    } else if overlay.pinned_rows.is_empty() {
        sticky.prepare_indexed(&super::ExpandedRowIndex::default(), row_axis, &[]);
        let mut extent = 0.0_f64;
        let mut total_rows = 0_usize;
        for (index, track) in overlay.track_visibility().rows(doc).enumerate() {
            total_rows += 1;
            let start = extent;
            let height = track.height(&viewport.layout, overlay.row_height_overrides);
            extent += height;
            let (y, end_y) = row_axis.screen_interval((start, extent));
            if top < bottom && y < bottom && end_y > top {
                push_row(out, index, track, start, y, height, false)?;
            }
        }
        Ok((row_axis.metrics_for_height(total_rows, extent), 0.0))
    } else {
        let (total_rows, extent) = sticky.prepare_streamed(
            row_axis,
            overlay.pinned_rows,
            overlay
                .track_visibility()
                .rows(doc)
                .enumerate()
                .map(|(index, track)| {
                    (
                        index,
                        track.id,
                        track.depth,
                        track.height(&viewport.layout, overlay.row_height_overrides),
                    )
                }),
        );
        for &slot in sticky.visible_pinned() {
            let entry = doc
                .track(slot.track_id)
                .ok_or(CoreError::InvalidHandle("track"))?;
            let (y, _) = sticky.pinned_screen_bounds(slot);
            push_row(
                out,
                slot.expanded_index,
                super::rows::TrackRow {
                    id: slot.track_id,
                    entry,
                    depth: slot.depth,
                },
                slot.top_offset_px,
                y,
                slot.height_px,
                true,
            )?;
        }
        let scroll_top = sticky.scrollable_pane_top_px();
        if scroll_top < bottom {
            let mut scroll_extent = 0.0_f64;
            let mut pin_cursor = 0_usize;
            for (index, track) in overlay.track_visibility().rows(doc).enumerate() {
                let (is_pinned, _) = sticky.advance_pinned_cursor(&mut pin_cursor, index);
                if is_pinned {
                    continue;
                }
                let start = scroll_extent;
                let height = track.height(&viewport.layout, overlay.row_height_overrides);
                scroll_extent += height;
                let y = scroll_top + start - scroll_y;
                let end_y = scroll_top + scroll_extent - scroll_y;
                if y >= bottom {
                    break;
                }
                if end_y > scroll_top {
                    push_row(out, index, track, start, y, height, false)?;
                }
            }
        }
        Ok((
            sticky.metrics(total_rows, extent),
            sticky.pinned_rows_height_px(),
        ))
    }
}

pub(super) fn project(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    snapshot: &mut TimelineViewSnapshot,
    partial: bool,
) -> Result<(bool, bool)> {
    let tree = doc.track_tree();
    let mut offsets = [0; 12];
    let mut media_changed = false;
    let mut color_stops_changed = false;
    let mut discrete_changed = !partial;
    let mut storage_rebased = !partial;
    if partial {
        snapshot.row_offsets.clear();
    }
    for index in 0..snapshot.visible_rows.len() {
        let row = snapshot.visible_rows[index];
        let old = if partial {
            snapshot.row_sizes[index]
        } else {
            [0; 12]
        };
        snapshot.row_offsets.push(offsets);
        let dirty = !partial || snapshot.dirty_tracks.binary_search(&row.track_id).is_ok();
        if !dirty {
            for (offset, size) in offsets.iter_mut().zip(old) {
                *offset += size;
            }
            continue;
        }
        let sizes = |s: &TimelineViewSnapshot| {
            [
                s.dopesheet_keys.len(),
                s.summary_keys.len(),
                s.density_spans.len(),
                s.clips.len(),
                s.clip_media_segments.len(),
                s.crossfades.len(),
                s.markers.len(),
                s.hold_spans.len(),
                s.clip_warp_points.len(),
                s.color_ramp_strips.len(),
                s.color_ramp_stops.len(),
                s.discrete_spans.len(),
            ]
        };
        let before = sizes(snapshot);
        let entry = tree
            .get(row.track_id)
            .ok_or(CoreError::InvalidHandle("track"))?;
        match entry.kind() {
            TrackKind::Group => {
                project_group(doc, input, row, snapshot)?;
                project_row_color_ramps(doc, input, row, snapshot)?;
            }
            TrackKind::Clip(_) => project_clips(
                doc,
                input,
                row,
                doc.resolve_clip_track(row.track_id, input.read_view)?,
                snapshot,
            )?,
            TrackKind::Marker(_) => {
                let track = doc.resolve_marker_track(row.track_id, input.read_view)?;
                let reflow = input.overlay.live_reflow_markers;
                if reflow.is_empty() {
                    let min_tick = input.window.min.floor_tick();
                    let first = track.max_end().partition_point(|&end| end < min_tick);
                    snapshot.markers.extend(
                        track.markers()[first..]
                            .iter()
                            .map_while(|&id| {
                                let marker = doc.resolve_marker(id, input.read_view)?;
                                (TickReal::from_tick(marker.range.start()) <= input.window.max)
                                    .then_some(marker)
                            })
                            .filter_map(|marker| {
                                let (x0, x1) = input.window.range_x(marker.range)?;
                                Some(VisibleMarker {
                                    marker_id: marker.id,
                                    track_id: row.track_id,
                                    row_index: row.row_index,
                                    range: marker.range,
                                    x0,
                                    x1,
                                    row_y: row.row_y_px,
                                    payload: marker.payload,
                                    color_token: marker.color_token,
                                })
                            }),
                    );
                } else {
                    snapshot
                        .markers
                        .extend(track.markers().iter().filter_map(|&id| {
                            let marker = doc.resolve_marker(id, input.read_view)?;
                            let range = reflow
                                .iter()
                                .find_map(|&(mid, r)| (mid == id).then_some(r))
                                .unwrap_or(marker.range);
                            let (x0, x1) = input.window.range_x(range)?;
                            Some(VisibleMarker {
                                marker_id: marker.id,
                                track_id: row.track_id,
                                row_index: row.row_index,
                                range,
                                x0,
                                x1,
                                row_y: row.row_y_px,
                                payload: marker.payload,
                                color_token: marker.color_token,
                            })
                        }));
                }
            }
            kind => {
                if let Some(keys) = key_series(doc, input, row.track_id, kind)? {
                    project_leaf(
                        doc,
                        input,
                        row,
                        keys,
                        &mut snapshot.dopesheet_keys,
                        &mut snapshot.density_spans,
                        &mut snapshot.scratch_buckets,
                    );
                }
                project_holds(
                    doc,
                    input,
                    row,
                    kind,
                    &mut snapshot.hold_spans,
                    &mut snapshot.scratch_buckets,
                )?;
                match kind {
                    TrackKind::Curve(_) => project_row_color_ramps(doc, input, row, snapshot)?,
                    TrackKind::Discrete(_) => project_discrete_spans(doc, input, row, snapshot)?,
                    _ => {}
                }
            }
        }
        let after = sizes(snapshot);
        let added = core::array::from_fn(|i| after[i] - before[i]);
        if partial {
            use super::snapshot::replace_tail;
            if added != old {
                storage_rebased = true;
            }
            replace_tail(&mut snapshot.dopesheet_keys, offsets[0], old[0], before[0]);
            replace_tail(&mut snapshot.summary_keys, offsets[1], old[1], before[1]);
            replace_tail(&mut snapshot.density_spans, offsets[2], old[2], before[2]);
            replace_tail(&mut snapshot.clips, offsets[3], old[3], before[3]);
            replace_tail(
                &mut snapshot.clip_media_segments,
                offsets[4],
                old[4],
                before[4],
            );
            replace_tail(&mut snapshot.crossfades, offsets[5], old[5], before[5]);
            replace_tail(&mut snapshot.markers, offsets[6], old[6], before[6]);
            replace_tail(&mut snapshot.hold_spans, offsets[7], old[7], before[7]);
            replace_tail(
                &mut snapshot.clip_warp_points,
                offsets[8],
                old[8],
                before[8],
            );
            replace_tail(
                &mut snapshot.color_ramp_strips,
                offsets[9],
                old[9],
                before[9],
            );
            replace_tail(
                &mut snapshot.color_ramp_stops,
                offsets[10],
                old[10],
                before[10],
            );
            replace_tail(
                &mut snapshot.discrete_spans,
                offsets[11],
                old[11],
                before[11],
            );
            media_changed |= added[3] != 0 || old[3] != 0;
            color_stops_changed |= added[9] != 0 || old[9] != 0 || added[10] != 0 || old[10] != 0;
            discrete_changed |= added[11] != 0 || old[11] != 0;
            snapshot.row_sizes[index] = added;
        } else {
            snapshot.row_sizes.push(added);
        }
        for (offset, size) in offsets.iter_mut().zip(added) {
            *offset += size;
        }
    }
    if media_changed {
        let mut start = 0;
        for clip in &mut snapshot.clips {
            clip.media_segment_start = start;
            start += clip.media_segment_len;
        }
    }
    if color_stops_changed {
        let mut start = 0u32;
        for strip in &mut snapshot.color_ramp_strips {
            strip.stop_start = start;
            start = start.saturating_add(strip.stop_len);
        }
    }
    Ok((storage_rebased, discrete_changed))
}

pub(super) fn select(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    out: &mut TimelineViewSnapshot,
) {
    fn select_indices<T: Copy + Ord>(
        scratch: &mut Vec<T>,
        selection: &[T],
        items: impl Iterator<Item = T>,
        out: &mut Vec<u32>,
    ) {
        if selection.is_empty() {
            return;
        }
        let sorted = if selection.is_sorted() {
            selection
        } else {
            scratch.clear();
            scratch.extend_from_slice(selection);
            scratch.sort_unstable();
            scratch.as_slice()
        };
        out.extend(
            items
                .enumerate()
                .filter_map(|(i, id)| sorted.binary_search(&id).is_ok().then_some(i as u32)),
        );
    }
    let state = &mut out.interaction;
    let scratch = &mut out.selected_owners;
    select_indices(
        &mut scratch.tracks,
        input.overlay.selected_tracks,
        out.visible_rows.iter().map(|r| r.track_id),
        &mut state.selected_rows,
    );
    select_indices(
        &mut scratch.clips,
        input.overlay.selected_clips,
        out.clips.iter().map(|c| c.clip_id),
        &mut state.selected_clips,
    );
    select_indices(
        &mut scratch.markers,
        input.overlay.selected_markers,
        out.markers.iter().map(|m| m.marker_id),
        &mut state.selected_markers,
    );
    if !input.keys.is_empty() {
        for (i, key) in out.dopesheet_keys.iter().enumerate() {
            if input.key_selected(key.track_id, key.key_id) {
                state.selected_dopesheet_keys.push(i as u32);
            }
        }
        select_summaries(doc, input, out);
    }
}

// The filter index already accounts for selected-only queries and collapsed
// descendants. Walk only selected owners and their visible summary ancestors.
fn select_summaries(doc: &TimelineDoc, input: ProjectionInput<'_>, out: &mut TimelineViewSnapshot) {
    if out.visible_rows.is_empty() || out.summary_keys.is_empty() {
        return;
    }
    let mut hits = core::mem::take(&mut out.summary_counts);
    hits.clear();
    let rows = input.rows;
    for group in input.keys.chunk_by(|a, b| a.0 == b.0) {
        let track = group[0].0;
        if !rows.expanded.matches_summary(track) {
            continue;
        }
        let Some(entry) = doc.track(track) else {
            continue;
        };
        let preview = input.read_view != crate::model::preview::ReadView::Committed;
        let curve_preview = if preview && matches!(entry.kind(), TrackKind::Curve(_)) {
            match doc.resolve_curve_track(track, input.read_view) {
                Ok(ResolvedCurveTrack::Preview(p)) => Some(p),
                _ => None,
            }
        } else {
            None
        };
        let tick_of = |key| -> Option<Tick> {
            Some(match entry.kind() {
                TrackKind::Curve(curve) => {
                    let i = curve.dense_index(key)?;
                    curve_preview.map_or(curve.times()[i], |p| p.gesture_keys()[i].current.tick)
                }
                TrackKind::Quat(q) => {
                    let i = q.dense_index(key)?;
                    doc.preview()
                        .quat(track)
                        .filter(|_| preview)
                        .map_or(q.times()[i], |p| p.gesture_keys()[i].current.tick)
                }
                TrackKind::Discrete(d) => {
                    let i = d.dense_index(key)?;
                    doc.preview()
                        .discrete(track)
                        .filter(|_| preview)
                        .map_or(d.times()[i], |p| p.gesture_keys()[i].current.0)
                }
                _ => return None,
            })
        };
        for selected in group.chunk_by(|a, b| a == b) {
            let Some(tick) = tick_of(selected[0].1) else {
                continue;
            };
            for parent in doc.ancestors_of(track) {
                let Some(row) = out.visible_row_index_of(&rows.expanded, parent) else {
                    continue;
                };
                if let Some(offsets) = out.row_offsets.get(row) {
                    let start = offsets[1];
                    let end = start + out.row_sizes[row][1];
                    if let Ok(j) =
                        out.summary_keys[start..end].binary_search_by_key(&tick, |m| m.tick)
                    {
                        hits.push(start + j);
                    }
                }
            }
        }
    }
    hits.sort_unstable();
    for group in hits.chunk_by(|a, b| a == b) {
        let index = group[0];
        out.interaction
            .summary_selections
            .push(super::SummarySelection {
                summary_index: index as u32,
                all_selected: group.len() == out.summary_keys[index].key_count,
                any_selected: true,
            });
    }
    out.summary_counts = hits;
}

#[derive(Clone, Copy)]
enum KeySeries<'a> {
    Curve(&'a CurveTrack),
    Gesture(&'a [PreviewKey], &'a [usize]),
    Timed(
        &'a [Tick],
        &'a [KeyId],
        Option<(&'a QuatTrack, &'a crate::model::preview::PreviewQuatTrack)>,
    ),
    Quat(&'a QuatTrack),
    Discrete(&'a DiscreteTrack),
}

#[derive(Clone, Copy)]
struct KeyDetails {
    id: KeyId,
    interpolation: Interpolation,
    has_dual_value: bool,
}

impl KeySeries<'_> {
    fn gesture_at(keys: &[PreviewKey], order: &[usize], index: usize) -> PreviewKey {
        keys[order.get(index).copied().unwrap_or(index)]
    }

    fn tick(self, index: usize) -> Tick {
        match self {
            Self::Curve(track) => track.times()[index],
            Self::Gesture(keys, order) => Self::gesture_at(keys, order, index).current.tick,
            Self::Timed(times, ..) => times[index],
            Self::Quat(track) => track.times()[index],
            Self::Discrete(track) => track.times()[index],
        }
    }

    fn id(self, index: usize) -> KeyId {
        match self {
            Self::Curve(track) => track.dense_to_key()[index],
            Self::Gesture(keys, order) => Self::gesture_at(keys, order, index).id,
            Self::Timed(_, ids, _) => ids[index],
            Self::Quat(track) => track.dense_to_key()[index],
            Self::Discrete(track) => track.dense_to_key()[index],
        }
    }

    fn details(self, index: usize) -> KeyDetails {
        let id = self.id(index);
        let (interpolation, has_dual_value) = match self {
            Self::Curve(track) => (
                track.tangents()[index].interpolation,
                track.pre_value_by_key(id).is_some(),
            ),
            Self::Gesture(keys, order) => {
                let key = Self::gesture_at(keys, order, index).current;
                (key.tangent.interpolation, key.pre_value.is_some())
            }
            Self::Timed(_, _, Some((track, preview))) => (
                quat_interpolation(
                    preview.gesture_keys()[track.dense_index(id).expect("captured key")]
                        .current
                        .interp,
                ),
                false,
            ),
            Self::Quat(track) => (quat_interpolation(track.interps()[index]), false),
            Self::Timed(_, _, None) | Self::Discrete(_) => (Interpolation::Constant, false),
        };
        KeyDetails {
            id,
            interpolation,
            has_dual_value,
        }
    }

    fn in_window(self, window: TimeWindow) -> Range<usize> {
        match self {
            Self::Curve(track) => window.key_indices(track.times()),
            Self::Timed(times, ..) => window.key_indices(times),
            Self::Quat(track) => window.key_indices(track.times()),
            Self::Discrete(track) => window.key_indices(track.times()),
            Self::Gesture(keys, _) => {
                let first = partition(0..keys.len(), |i| {
                    TickReal::from_tick(self.tick(i)) < window.min
                });
                first..partition(first..keys.len(), |i| {
                    TickReal::from_tick(self.tick(i)) <= window.max
                })
            }
        }
    }
}

fn quat_interpolation(interp: QuatInterp) -> Interpolation {
    match interp {
        QuatInterp::Constant => Interpolation::Constant,
        QuatInterp::Slerp => Interpolation::Linear,
        QuatInterp::Squad | QuatInterp::CubicHermite => Interpolation::CubicBezier,
    }
}
fn key_series<'a>(
    doc: &'a TimelineDoc,
    input: ProjectionInput<'_>,
    id: TrackId,
    kind: &'a TrackKind,
) -> Result<Option<KeySeries<'a>>> {
    if let Some((times, ids)) = doc.timed_gesture(id, input.read_view) {
        let rotation = match kind {
            TrackKind::Quat(q) => doc.preview().quat(id).map(|p| (q, p)),
            _ => None,
        };
        return Ok(Some(KeySeries::Timed(times, ids, rotation)));
    }
    Ok(Some(match kind {
        TrackKind::Curve(_) => match doc.resolve_curve_track(id, input.read_view)? {
            ResolvedCurveTrack::Committed(track) => KeySeries::Curve(track),
            ResolvedCurveTrack::Preview(track) => {
                KeySeries::Gesture(track.gesture_keys(), track.gesture_order())
            }
        },
        TrackKind::Quat(_) => KeySeries::Quat(doc.resolve_quat_track(id, input.read_view)?),
        TrackKind::Discrete(_) => {
            KeySeries::Discrete(doc.resolve_discrete_track(id, input.read_view)?)
        }
        _ => return Ok(None),
    }))
}

#[derive(Clone, Copy)]
enum SurvivorSeries<'a> {
    Curve {
        times: &'a [Tick],
        tangents: &'a [crate::curve::KeyTangent],
    },
    Quat(&'a QuatTrack),
    Discrete(&'a DiscreteTrack),
}

impl<'a> SurvivorSeries<'a> {
    fn times(self) -> &'a [Tick] {
        match self {
            Self::Curve { times, .. } => times,
            Self::Quat(track) => track.times(),
            Self::Discrete(track) => track.times(),
        }
    }

    fn is_constant_hold(self, index: usize) -> bool {
        match self {
            Self::Curve { tangents, .. } => {
                tangents[index].interpolation == Interpolation::Constant
            }
            Self::Quat(track) => track.interps()[index] == QuatInterp::Constant,
            Self::Discrete(_) => true,
        }
    }
}

/// Strictly O(W log N) extraction of explicit `Interpolation::Constant` hold spans from the
/// projected survivor series (including viewport-spanning holds and colliding live previews).
fn project_holds(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    row: VisibleTrackRow,
    kind: &TrackKind,
    holds: &mut Vec<VisibleHoldSpan>,
    scratch: &mut Vec<DensityBucket>,
) -> Result<()> {
    let series = match kind {
        TrackKind::Curve(_) => {
            let resolved = doc.resolve_curve_track(row.track_id, input.read_view)?;
            let samples = resolved.samples();
            SurvivorSeries::Curve {
                times: samples.times(),
                tangents: samples.tangents(),
            }
        }
        TrackKind::Quat(_) => {
            SurvivorSeries::Quat(doc.resolve_quat_track(row.track_id, input.read_view)?)
        }
        TrackKind::Discrete(_) => {
            SurvivorSeries::Discrete(doc.resolve_discrete_track(row.track_id, input.read_view)?)
        }
        _ => return Ok(()),
    };
    let times = series.times();
    let total_keys = times.len();
    if total_keys < 2 {
        return Ok(());
    }
    let window = input.window;
    let indices = window.key_indices(times);
    let row_y_px = center(row);
    let mut maybe_push_hold = |left_idx: usize, right_idx: usize| {
        if !series.is_constant_hold(left_idx) {
            return;
        }
        let t0 = times[left_idx];
        let t1 = times[right_idx];
        if t0 >= t1 {
            return;
        }
        let r0 = TickReal::from_tick(t0);
        let r1 = TickReal::from_tick(t1);
        let vis_start = r0.max(window.min);
        let vis_end = r1.min(window.max);
        if vis_start >= vis_end {
            return;
        }
        let x0 = window.visible_x(vis_start);
        let x1 = window.visible_x(vis_end);
        let spans_viewport = r0 <= window.min && r1 >= window.max;
        if x1 > x0 && (x1 - x0 >= 1.5 || spans_viewport) {
            holds.push(VisibleHoldSpan {
                track_id: row.track_id,
                row_index: row.row_index,
                row_y_px,
                start_tick: t0,
                end_tick: t1,
                x0,
                x1,
            });
        }
    };
    if indices.is_empty() {
        if indices.start > 0 && indices.start < total_keys {
            maybe_push_hold(indices.start - 1, indices.start);
        }
        return Ok(());
    }
    scratch.clear();
    collect_time_buckets(window, times, indices.clone(), scratch);
    if indices.start > 0 {
        maybe_push_hold(indices.start - 1, indices.start);
    }
    for pair in scratch.windows(2) {
        maybe_push_hold(pair[0].end_index - 1, pair[1].first_index);
    }
    if indices.end < total_keys {
        maybe_push_hold(indices.end - 1, indices.end);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DensityBucket {
    pixel: f64,
    first: Tick,
    last: Tick,
    first_index: usize,
    end_index: usize,
    count: usize,
}

pub(super) type SummaryTick = DensityBucket;

fn within_cluster_merge_px(window: TimeWindow, first: Tick, last: Tick) -> bool {
    (last.diff_i128(first) as f64) * window.px_per_tick <= CLUSTER_MERGE_PX
}

fn density_bounds_px(window: TimeWindow, first: Tick, last: Tick, pixel: f64) -> (f32, f32) {
    let raw_x0 = window.visible_x(first.into());
    let raw_x1 = window.visible_x(last.into());
    let width = window.width_px as f32;
    if raw_x1 - raw_x0 >= 1.0 || width <= 0.0 {
        return (raw_x0, raw_x1);
    }
    let cell_x0 = (pixel as f32).clamp(0.0, width);
    let cell_x1 = ((pixel + 1.0).min(window.width_px) as f32).clamp(0.0, width);
    let x0 = raw_x0.min(cell_x0);
    let mut x1 = raw_x1.max(cell_x1);
    if x1 <= x0 {
        x1 = (x0 + 1.0).min(width);
    }
    (x0, x1)
}

/// O(W log N) leaf row projection: emits local density clusters only where adjacent keys fall
/// below `MIN_KEY_GAP_PX` (or a same-tick preview stack exceeds `MAX_ISOLATED_SAME_TICK_KEYS`),
/// while preserving sparse individual keys on the same track.
#[allow(clippy::too_many_arguments)]
fn project_leaf(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    row: VisibleTrackRow,
    keys: KeySeries<'_>,
    markers: &mut Vec<VisibleKeyMarker>,
    density: &mut Vec<DensitySpan>,
    scratch: &mut Vec<DensityBucket>,
) {
    let window = input.window;
    let indices = keys.in_window(window);
    if indices.is_empty() {
        return;
    }
    let row_y_px = center(row);
    scratch.clear();
    collect_buckets(input, keys, indices, scratch);

    // O(W) single-pass local cluster merging over `<= width_px + 1` pixel buckets.
    // Pass A: uniform peak per-bucket count across locally dense runs (prevents 4px brightness cliffs).
    let mut max_bucket_count = 0_usize;
    let mut run_start = 0;
    while run_start < scratch.len() {
        let mut run_end = run_start + 1;
        while run_end < scratch.len()
            && separated_by_less_than_key_gap(
                window,
                scratch[run_end - 1].last,
                scratch[run_end].first,
            )
        {
            run_end += 1;
        }
        let is_isolated = run_end - run_start == 1
            && scratch[run_start].first == scratch[run_start].last
            && scratch[run_start].count <= MAX_ISOLATED_SAME_TICK_KEYS;
        if !is_isolated {
            for b in &scratch[run_start..run_end] {
                max_bucket_count = max_bucket_count.max(b.count);
            }
        }
        run_start = run_end;
    }
    let max_count_f = max_bucket_count.max(1) as f32;

    // Pass B: emit individual VisibleKeyMarkers for isolated keys and strictly positive-width DensitySpans for dense clusters.
    let mut run_start = 0;
    while run_start < scratch.len() {
        let mut run_end = run_start + 1;
        while run_end < scratch.len()
            && separated_by_less_than_key_gap(
                window,
                scratch[run_end - 1].last,
                scratch[run_end].first,
            )
        {
            run_end += 1;
        }
        let is_isolated = run_end - run_start == 1
            && scratch[run_start].first == scratch[run_start].last
            && scratch[run_start].count <= MAX_ISOLATED_SAME_TICK_KEYS;
        if is_isolated {
            let b = scratch[run_start];
            markers.extend((b.first_index..b.end_index).map(|index| {
                let key = keys.details(index);
                let tick = keys.tick(index);
                VisibleKeyMarker {
                    track_id: row.track_id,
                    key_id: key.id,
                    row_index: row.row_index,
                    tick,
                    x_px: window.visible_x(tick.into()),
                    row_y_px,
                    interpolation: key.interpolation,
                    flags: super::KeyMarkerFlags::new(
                        doc.key_type(row.track_id, key.id),
                        key.has_dual_value,
                    ),
                }
            }));
        } else {
            let first = scratch[run_start].first;
            let last = scratch[run_end - 1].last;
            if within_cluster_merge_px(window, first, last) {
                let sum: usize = scratch[run_start..run_end].iter().map(|b| b.count).sum();
                let (min_x_px, max_x_px) =
                    density_bounds_px(window, first, last, scratch[run_start].pixel);
                let span_px = ((last.diff_i128(first) as f64) * window.px_per_tick).max(1.0) as f32;
                density.push(DensitySpan {
                    track_id: row.track_id,
                    row_index: row.row_index,
                    row_y_px,
                    min_x_px,
                    max_x_px,
                    key_count: sum,
                    normalized_density: ((sum as f32 / span_px) / max_count_f).clamp(0.0, 1.0),
                });
            } else {
                for b in &scratch[run_start..run_end] {
                    let (min_x_px, max_x_px) = density_bounds_px(window, b.first, b.last, b.pixel);
                    density.push(DensitySpan {
                        track_id: row.track_id,
                        row_index: row.row_index,
                        row_y_px,
                        min_x_px,
                        max_x_px,
                        key_count: b.count,
                        normalized_density: (b.count as f32 / max_count_f).clamp(0.0, 1.0),
                    });
                }
            }
        }
        run_start = run_end;
    }
}

fn project_group(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    row: VisibleTrackRow,
    snapshot: &mut TimelineViewSnapshot,
) -> Result<()> {
    snapshot.scratch_ticks.clear();
    for track in input.rows.summary(row.track_id) {
        let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
        if let Some(keys) = key_series(doc, input, track, entry.kind())? {
            collect_buckets(
                input,
                keys,
                keys.in_window(input.window),
                &mut snapshot.scratch_ticks,
            );
        }
    }
    snapshot
        .scratch_ticks
        .sort_unstable_by_key(|bucket| bucket.first);
    snapshot.scratch_buckets.clear();
    for &bucket in &snapshot.scratch_ticks {
        if let Some(previous) = snapshot
            .scratch_buckets
            .last_mut()
            .filter(|p| p.pixel >= bucket.pixel)
        {
            previous.last = previous.last.max(bucket.last);
            previous.count += bucket.count;
        } else {
            snapshot.scratch_buckets.push(bucket);
        }
    }
    let buckets = &snapshot.scratch_buckets;
    if buckets.is_empty() {
        return Ok(());
    }
    let window = input.window;
    let y = center(row);
    // O(W) local cluster merging on group summary rows (matching leaf rows).
    let mut max_bucket_count = 0_usize;
    let mut run_start = 0;
    while run_start < buckets.len() {
        let mut run_end = run_start + 1;
        while run_end < buckets.len()
            && separated_by_less_than_key_gap(
                window,
                buckets[run_end - 1].last,
                buckets[run_end].first,
            )
        {
            run_end += 1;
        }
        let is_isolated =
            run_end - run_start == 1 && buckets[run_start].first == buckets[run_start].last;
        if !is_isolated {
            for b in &buckets[run_start..run_end] {
                max_bucket_count = max_bucket_count.max(b.count);
            }
        }
        run_start = run_end;
    }
    let max_count_f = max_bucket_count.max(1) as f32;
    let mut run_start = 0;
    while run_start < buckets.len() {
        let mut run_end = run_start + 1;
        while run_end < buckets.len()
            && separated_by_less_than_key_gap(
                window,
                buckets[run_end - 1].last,
                buckets[run_end].first,
            )
        {
            run_end += 1;
        }
        let is_isolated =
            run_end - run_start == 1 && buckets[run_start].first == buckets[run_start].last;
        if is_isolated {
            let b = buckets[run_start];
            snapshot.summary_keys.push(SummaryKeyMarker {
                group_track_id: row.track_id,
                row_index: row.row_index,
                tick: b.first,
                x_px: window.visible_x(b.first.into()),
                row_y_px: y,
                key_count: b.count,
                collapsed: row.collapsed,
            });
        } else {
            let first = buckets[run_start].first;
            let last = buckets[run_end - 1].last;
            if within_cluster_merge_px(window, first, last) {
                let sum: usize = buckets[run_start..run_end].iter().map(|b| b.count).sum();
                let (min_x_px, max_x_px) =
                    density_bounds_px(window, first, last, buckets[run_start].pixel);
                let span_px = ((last.diff_i128(first) as f64) * window.px_per_tick).max(1.0) as f32;
                snapshot.density_spans.push(DensitySpan {
                    track_id: row.track_id,
                    row_index: row.row_index,
                    row_y_px: y,
                    min_x_px,
                    max_x_px,
                    key_count: sum,
                    normalized_density: ((sum as f32 / span_px) / max_count_f).clamp(0.0, 1.0),
                });
            } else {
                for b in &buckets[run_start..run_end] {
                    let (min_x_px, max_x_px) = density_bounds_px(window, b.first, b.last, b.pixel);
                    snapshot.density_spans.push(DensitySpan {
                        track_id: row.track_id,
                        row_index: row.row_index,
                        row_y_px: y,
                        min_x_px,
                        max_x_px,
                        key_count: b.count,
                        normalized_density: (b.count as f32 / max_count_f).clamp(0.0, 1.0),
                    });
                }
            }
        }
        run_start = run_end;
    }
    Ok(())
}

fn collect_time_buckets(
    window: TimeWindow,
    times: &[Tick],
    indices: Range<usize>,
    out: &mut Vec<DensityBucket>,
) {
    let max_px = libm::floor(window.width_px);
    let pixel = |tick: Tick| libm::floor(window.x(tick.into()).clamp(0.0, window.width_px));
    let mut index = indices.start;
    while index < indices.end {
        let first = times[index];
        let px = pixel(first);
        let next = index + 1;
        let end = if px >= max_px {
            indices.end
        } else {
            let next_px = px + 1.0;
            if next == indices.end || window.x(times[next].into()) >= next_px {
                next
            } else {
                gallop_partition(next..indices.end, |i| window.x(times[i].into()) < next_px)
            }
        };
        out.push(DensityBucket {
            pixel: px,
            first,
            last: times[end - 1],
            first_index: index,
            end_index: end,
            count: end - index,
        });
        index = end;
    }
}

fn center(row: VisibleTrackRow) -> f32 {
    RowAxis::center_px(row.row_y_px, row.height_px)
}

fn separated_by_less_than_key_gap(window: TimeWindow, first: Tick, last: Tick) -> bool {
    first != last && last.diff_i128(first) as f64 * window.px_per_tick < MIN_KEY_GAP_PX
}

/// Groups visible keys by pixel, skipping dense runs by exponential galloping search.
fn collect_buckets(
    input: ProjectionInput<'_>,
    keys: KeySeries<'_>,
    indices: Range<usize>,
    out: &mut Vec<DensityBucket>,
) {
    let window = input.window;
    let max_px = libm::floor(window.width_px);
    let pixel = |tick: Tick| libm::floor(window.x(tick.into()).clamp(0.0, window.width_px));
    let mut index = indices.start;
    while index < indices.end {
        let first = keys.tick(index);
        let px = pixel(first);
        let next = index + 1;
        let end = if px >= max_px {
            indices.end
        } else {
            let next_px = px + 1.0;
            if next == indices.end || window.x(keys.tick(next).into()) >= next_px {
                next
            } else {
                gallop_partition(next..indices.end, |i| {
                    window.x(keys.tick(i).into()) < next_px
                })
            }
        };
        out.push(DensityBucket {
            pixel: px,
            first,
            last: keys.tick(end - 1),
            first_index: index,
            end_index: end,
            count: end - index,
        });
        index = end;
    }
}

fn gallop_partition(range: Range<usize>, mut before: impl FnMut(usize) -> bool) -> usize {
    let mut lo = range.start;
    let mut step = 1_usize;
    while lo + step < range.end && before(lo + step) {
        lo += step;
        step <<= 1;
    }
    let hi = (lo + step).min(range.end);
    partition(lo..hi, before)
}

fn partition(range: Range<usize>, mut before: impl FnMut(usize) -> bool) -> usize {
    let (mut lo, mut hi) = (range.start, range.end);
    while lo < hi {
        let mid = lo.midpoint(hi);
        if before(mid) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

fn project_clips(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    row: VisibleTrackRow,
    track: &ClipTrack,
    snapshot: &mut TimelineViewSnapshot,
) -> Result<()> {
    let window = input.window;
    let reflow = input.overlay.live_reflow_clips;
    let reflow_data = |id| {
        input
            .overlay
            .live_reflow_clip_data
            .iter()
            .find(|clip| clip.id == id)
    };
    let has_track_reflow = reflow.iter().any(|ghost| ghost.track_id == row.track_id);
    let first = if has_track_reflow {
        0
    } else {
        track
            .max_end()
            .partition_point(|&end| TickReal::from_tick(end) <= window.min)
    };
    let mut previous: Option<(ClipId, TickRange)> = None;
    for &id in &track.clips()[first..] {
        let clip = doc
            .resolve_clip(id, input.read_view)
            .ok_or(CoreError::InvalidHandle("clip"))?;
        let override_range = if has_track_reflow {
            reflow.iter().find_map(|ghost| {
                (ghost.track_id == row.track_id && ghost.clip_id == id).then_some(ghost.range)
            })
        } else {
            None
        };
        if !has_track_reflow && TickReal::from_tick(clip.start) >= window.max {
            break;
        }
        let preview = override_range.map(|range| {
            let clip = reflow_data(id).unwrap_or(clip);
            Clip {
                start: range.start(),
                duration: range.duration(),
                ..clip.clone()
            }
        });
        let clip = preview.as_ref().unwrap_or(clip);
        let range = clip.range()?;
        if !project_clip(doc, input, row, clip, range, snapshot)? {
            continue;
        }
        if let Some((left, left_range)) = previous
            && let Some(overlap) = range.intersection(left_range)
            && let Some((vis_start, vis_end)) = window.intersect(overlap)
            && let Some(edge) = doc.resolve_crossfade(row.track_id, left, id, input.read_view)
        {
            let origin = TickReal::from_tick(overlap.start());
            snapshot.crossfades.push(VisibleCrossfade {
                envelope: edge.envelope,
                visible_offset: window
                    .min
                    .floor_tick()
                    .max(overlap.start())
                    .checked_sub(overlap.start())
                    .expect("offset within the overlap"),
                visible_start_local: TickReal(vis_start.0 - origin.0),
                visible_end_local: TickReal(vis_end.0 - origin.0),
                left_clip: left,
                right_clip: id,
                transition_id: edge.id,
                track_id: row.track_id,
                row_index: row.row_index,
                x0: window.visible_x(vis_start),
                x1: window.visible_x(vis_end),
                row_y: row.row_y_px,
                height: row.height_px,
                curve: edge.curve(),
            });
        }
        if previous.is_none_or(|(_, left_range)| range.end() >= left_range.end()) {
            previous = Some((id, range));
        }
    }
    if has_track_reflow {
        for ghost in reflow {
            if ghost.track_id == row.track_id
                && doc.resolve_clip(ghost.clip_id, input.read_view).is_none()
                && let Some(clip) = reflow_data(ghost.clip_id)
            {
                let clip = Clip {
                    start: ghost.range.start(),
                    duration: ghost.range.duration(),
                    ..clip.clone()
                };
                project_clip(doc, input, row, &clip, ghost.range, snapshot)?;
            }
        }
    }
    Ok(())
}

#[allow(clippy::float_cmp)]
fn project_clip(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    row: VisibleTrackRow,
    clip: &Clip,
    range: TickRange,
    snapshot: &mut TimelineViewSnapshot,
) -> Result<bool> {
    let window = input.window;
    let Some((min, max)) = window.intersect(range) else {
        return Ok(false);
    };
    let warp = match clip.time_warp {
        ClipTimeWarp::Linear(_) => None,
        ClipTimeWarp::Curve(reference) => {
            let track = doc.resolve_curve_track(reference.track_id(), input.read_view)?;
            Some((track.samples(), track.default_value()))
        }
    };
    let (origin, duration) = clip
        .available_range
        .map_or((clip.source_in, clip.duration), |r| {
            (r.start(), r.duration())
        });
    let local = |at: TickReal| {
        at.checked_sub(clip.start.into())
            .ok_or(CoreError::ArithmeticOverflow)
    };
    let local_window = [local(min)?, local(max)?];
    let source_u = |at| -> Result<f32> {
        let offset = clip
            .source_tick_at_samples(at, warp)?
            .diff_f64(origin.into());
        Ok((offset / duration.0 as f64).clamp(0.0, 1.0) as f32)
    };
    let source_uv = (source_u(local_window[0])?, source_u(local_window[1])?);

    let segments = &mut snapshot.clip_media_segments;
    let media_segment_start = segments.len();
    let mut media_segments_truncated = false;
    visit_clip_media_spans(
        clip,
        warp,
        local_window,
        |[start, end], [source_start_tick, source_end_tick], lap| {
            if segments.len() - media_segment_start == MAX_CLIP_MEDIA_SEGMENTS {
                media_segments_truncated = true;
                return ControlFlow::Break(());
            }
            segments.push(VisibleClipMediaSegment {
                x0: window.visible_x(start),
                x1: window.visible_x(end),
                source_start_tick,
                source_end_tick,
                lap,
                reversed: source_end_tick < source_start_tick,
            });
            ControlFlow::Continue(())
        },
    )?;
    let clip_width_px = (range.duration().0 as f64) * window.px_per_tick;
    let fades = input
        .overlay
        .live_clip_fade
        .filter(|&(t, c, _)| t == row.track_id && c == clip.id)
        .map_or(clip.fades, |(_, _, f)| f);
    let fade_in = project_clip_fade(window, range, clip_width_px, fades.incoming, true);
    let fade_out = project_clip_fade(window, range, clip_width_px, fades.outgoing, false);
    snapshot.clips.push(VisibleClip {
        clip_id: clip.id,
        track_id: row.track_id,
        row_index: row.row_index,
        range,
        payload: clip.payload,
        loop_mode: clip.loop_mode,
        x0: window.visible_x(min),
        x1: window.visible_x(max),
        row_y: row.row_y_px,
        height: row.height_px,
        has_warp: !matches!(clip.time_warp, ClipTimeWarp::Linear(rate) if rate == 1.0),
        source_uv,
        fade_in,
        fade_out,
        media_segment_start,
        media_segment_len: segments.len() - media_segment_start,
        media_segments_truncated,
    });
    if input.overlay.show_clip_warp_overlay
        && let ClipTimeWarp::Curve(reference) = clip.time_warp
    {
        project_clip_warp_points(
            doc,
            input,
            row,
            clip,
            reference.track_id(),
            min,
            max,
            &mut snapshot.clip_warp_points,
        )?;
    }
    Ok(true)
}

/// Shared SSOT for checking whether a clip fade envelope intersects the visible clip interval
/// `[clip_start, clip_end)`, returning `(clamped_start, clamped_end, handle_abs_tick)`.
pub(crate) fn visible_clip_fade_bounds(
    clip_range: TickRange,
    env: crate::FadeEnvelope,
    incoming: bool,
) -> Option<(Tick, Tick, i128)> {
    let clip_start = i128::from(clip_range.start().0);
    let clip_end = i128::from(clip_range.end().0);
    let fade_start = clip_start + i128::from(env.start.0);
    let fade_end = fade_start + i128::from(env.duration.0);
    let clamped_start = fade_start.max(clip_start);
    let clamped_end = fade_end.min(clip_end);
    if clamped_start >= clamped_end {
        return None;
    }
    let start_tick = Tick(i64::try_from(clamped_start).ok()?);
    let end_tick = Tick(i64::try_from(clamped_end).ok()?);
    let handle_abs = if incoming { fade_end } else { fade_start };
    Some((start_tick, end_tick, handle_abs))
}

fn project_clip_fade(
    window: TimeWindow,
    clip_range: TickRange,
    clip_width_px: f64,
    envelope: Option<crate::FadeEnvelope>,
    incoming: bool,
) -> Option<VisibleClipFade> {
    let env = envelope?;
    let (start_tick, end_tick, handle_abs) = visible_clip_fade_bounds(clip_range, env, incoming)?;
    let vis_start = TickReal::from_tick(start_tick).max(window.min);
    let vis_end = TickReal::from_tick(end_tick).min(window.max);
    if vis_start >= vis_end {
        return None;
    }
    let clip_start = i128::from(clip_range.start().0);
    let clip_end = i128::from(clip_range.end().0);
    let handle_in_clip = handle_abs >= clip_start && handle_abs <= clip_end;
    let handle_real = TickReal::from_tick(Tick(
        handle_abs.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
    ));
    Some(VisibleClipFade {
        envelope: env,
        x0: window.visible_x(vis_start),
        x1: window.visible_x(vis_end),
        handle_x: finite_pixel(window.x(handle_real)),
        handle_visible: clip_width_px >= MIN_FADE_HANDLE_CLIP_WIDTH_PX
            && handle_in_clip
            && window.contains(handle_real),
    })
}

fn color_group_common_parent(doc: &TimelineDoc, channels: [TrackId; 4]) -> Option<TrackId> {
    let parent = doc.track(channels[0])?.parent()?;
    if !matches!(doc.track(parent)?.kind(), TrackKind::Group) {
        return None;
    }
    channels[1..]
        .iter()
        .all(|&ch| doc.track(ch).and_then(crate::model::TrackEntry::parent) == Some(parent))
        .then_some(parent)
}

fn color_group_owner(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    channels: [TrackId; 4],
) -> Option<TrackId> {
    if let Some(parent) = color_group_common_parent(doc, channels)
        && input.rows.expanded.row_of_track(parent).is_some()
    {
        return Some(parent);
    }
    channels
        .into_iter()
        .find(|&ch| input.rows.expanded.row_of_track(ch).is_some())
}

fn project_row_color_ramps(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    row: VisibleTrackRow,
    snapshot: &mut TimelineViewSnapshot,
) -> Result<()> {
    let window = input.window;
    for (group_id, group) in doc.channel_groups() {
        let ChannelGroup::ColorRgba(channels) = *group else {
            continue;
        };
        if color_group_owner(doc, input, channels) != Some(row.track_id) {
            continue;
        }
        if !channels.iter().all(|&ch| {
            doc.track(ch)
                .is_some_and(|e| matches!(e.kind(), TrackKind::Curve(_)))
        }) {
            continue;
        }
        snapshot.scratch_color_times.clear();
        snapshot.scratch_color_times.push(window.min);
        snapshot.scratch_color_times.push(window.max);
        for &ch in &channels {
            let resolved = doc.resolve_curve_track(ch, input.read_view)?;
            let samples = resolved.samples();
            let times = samples.times();
            let values = samples.values();
            let tangents = samples.tangents();
            let visible = window.key_indices(times);
            if visible.len() > MAX_COLOR_RAMP_STOPS {
                let n = visible.len();
                for step in 0..MAX_COLOR_RAMP_STOPS {
                    let offset = if step + 1 == MAX_COLOR_RAMP_STOPS {
                        n - 1
                    } else {
                        step * (n - 1) / (MAX_COLOR_RAMP_STOPS - 1)
                    };
                    let idx = visible.start + offset;
                    snapshot
                        .scratch_color_times
                        .push(TickReal::from_tick(times[idx]));
                }
            } else {
                for idx in visible {
                    let t_real = TickReal::from_tick(times[idx]);
                    snapshot.scratch_color_times.push(t_real);
                    let has_step = (idx > 0
                        && tangents[idx - 1].interpolation == Interpolation::Constant)
                        || samples
                            .right_in_value(idx)
                            .is_some_and(|pv| pv.to_bits() != values[idx].to_bits());
                    if has_step && t_real > window.min {
                        snapshot.scratch_color_times.push(TickReal(t_real.0 - 1));
                    }
                }
            }
        }
        snapshot.scratch_color_times.sort_unstable();
        snapshot.scratch_color_times.dedup();
        let mut use_tmp_times = false;
        if snapshot.scratch_color_times.len() > MAX_COLOR_RAMP_STOPS {
            let len = snapshot.scratch_color_times.len();
            for i in 0..MAX_COLOR_RAMP_STOPS {
                let src = if i + 1 == MAX_COLOR_RAMP_STOPS {
                    len - 1
                } else {
                    i * (len - 1) / (MAX_COLOR_RAMP_STOPS - 1)
                };
                snapshot.scratch_color_times[i] = snapshot.scratch_color_times[src];
            }
            snapshot.scratch_color_times.truncate(MAX_COLOR_RAMP_STOPS);
        } else if snapshot.scratch_color_times.len() < 32 && window.max > window.min {
            let tmp = &mut snapshot.scratch_color_times_tmp;
            tmp.clear();
            let target_step = (window.max.0.abs_diff(window.min.0) / 31).max(1);
            let stops = &snapshot.scratch_color_times;
            for (idx, pair) in stops.windows(2).enumerate() {
                let a = pair[0];
                let b = pair[1];
                tmp.push(a);
                let gap = b.0.abs_diff(a.0);
                let remaining_after = stops.len() - 1 - idx;
                let max_extra = MAX_COLOR_RAMP_STOPS.saturating_sub(tmp.len() + remaining_after);
                if gap > 1 && max_extra > 0 {
                    let divs = gap.div_ceil(target_step).min(max_extra as u128 + 1);
                    if divs > 1 {
                        let whole = gap / divs;
                        let rem = gap % divs;
                        for k in 1..divs {
                            let off = whole * k + rem * k / divs;
                            tmp.push(TickReal(a.0.wrapping_add(off as i128)));
                        }
                    }
                }
            }
            if let Some(&last) = stops.last() {
                tmp.push(last);
            }
            tmp.sort_unstable();
            tmp.dedup();
            if tmp.len() > MAX_COLOR_RAMP_STOPS {
                tmp.truncate(MAX_COLOR_RAMP_STOPS);
                if let Some(last) = tmp.last_mut() {
                    *last = window.max;
                }
            }
            use_tmp_times = true;
        }

        let samplers = [
            resolved_sampler(doc, channels[0], input.read_view)?,
            resolved_sampler(doc, channels[1], input.read_view)?,
            resolved_sampler(doc, channels[2], input.read_view)?,
            resolved_sampler(doc, channels[3], input.read_view)?,
        ];
        let mut cursors = [
            EvalCursor::new(),
            EvalCursor::new(),
            EvalCursor::new(),
            EvalCursor::new(),
        ];
        let stop_start = u32::try_from(snapshot.color_ramp_stops.len()).unwrap_or(u32::MAX);
        let sampled_times = if use_tmp_times {
            &snapshot.scratch_color_times_tmp
        } else {
            &snapshot.scratch_color_times
        };
        let stop_count = sampled_times.len();
        for (idx, &t) in sampled_times.iter().enumerate() {
            let u_frac = if idx == 0 {
                0.0
            } else if idx + 1 == stop_count {
                1.0
            } else {
                (window.x(t) / window.width_px).clamp(0.0, 1.0) as f32
            };
            let vals = [
                samplers[0].sample(t, Some(&mut cursors[0])),
                samplers[1].sample(t, Some(&mut cursors[1])),
                samplers[2].sample(t, Some(&mut cursors[2])),
                samplers[3].sample(t, Some(&mut cursors[3])),
            ];
            let hdr = vals
                .iter()
                .any(|&v| !v.is_finite() || !(0.0..=1.0).contains(&v));
            let rgba = vals.map(|v| {
                if v.is_finite() {
                    libm::round(v.clamp(0.0, 1.0) * 255.0) as u8
                } else {
                    0
                }
            });
            snapshot
                .color_ramp_stops
                .push(VisibleColorStop { u_frac, rgba, hdr });
        }
        let stop_len = u32::try_from(snapshot.color_ramp_stops.len())
            .unwrap_or(u32::MAX)
            .saturating_sub(stop_start);
        snapshot.color_ramp_strips.push(VisibleColorRampStrip {
            group_id,
            row_index: row.row_index,
            row_y_px: row.row_y_px,
            height_px: row.height_px,
            x0: 0.0,
            x1: window.width_px as f32,
            stop_start,
            stop_len,
        });
    }
    Ok(())
}

fn project_discrete_spans(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    row: VisibleTrackRow,
    snapshot: &mut TimelineViewSnapshot,
) -> Result<()> {
    let track = doc.resolve_discrete_track(row.track_id, input.read_view)?;
    let times = track.times();
    if times.is_empty() {
        return Ok(());
    }
    let payloads = track.payloads();
    let ids = track.dense_to_key();
    let kind = track.kind();
    let window = input.window;
    let visible = window.key_indices(times);

    let mut emit_span = |idx: usize, start_tick: Tick, end_tick: Option<Tick>| {
        let vis_start = TickReal::from_tick(start_tick).max(window.min);
        let vis_end = end_tick.map_or(window.max, |t| TickReal::from_tick(t).min(window.max));
        if vis_start >= vis_end {
            return;
        }
        let payload = payloads[idx];
        let color_token = doc.resolve_payload_meta(row.track_id, payload).map_or_else(
            || u32::from(kind == DiscreteKind::Bool && payload.0 != 0),
            |m| m.color_token,
        );
        snapshot.discrete_spans.push(VisibleDiscreteSpan {
            track_id: row.track_id,
            key_id: ids[idx],
            row_index: row.row_index,
            row_y_px: row.row_y_px,
            height_px: row.height_px,
            start_tick,
            end_tick,
            x0: window.visible_x(vis_start),
            x1: window.visible_x(vis_end),
            payload,
            color_token,
            kind,
            label_range: None,
        });
    };

    if visible.len() as f64 <= window.width_px * 2.0 {
        let start_idx = if visible.start > 0 {
            visible.start - 1
        } else {
            visible.start
        };
        for idx in start_idx..visible.end {
            emit_span(idx, times[idx], times.get(idx + 1).copied());
        }
    } else {
        if visible.start > 0 {
            emit_span(
                visible.start - 1,
                times[visible.start - 1],
                Some(times[visible.start]),
            );
        }
        snapshot.scratch_buckets.clear();
        collect_time_buckets(
            window,
            times,
            visible.clone(),
            &mut snapshot.scratch_buckets,
        );
        let bucket_count = snapshot.scratch_buckets.len();
        for bi in 0..bucket_count {
            let b = snapshot.scratch_buckets[bi];
            let idx = b.end_index - 1;
            let end_tick = snapshot
                .scratch_buckets
                .get(bi + 1)
                .map(|nb| nb.first)
                .or_else(|| times.get(visible.end).copied());
            emit_span(idx, b.first, end_tick);
        }
    }
    Ok(())
}

fn local_curve_speed(samples: CurveSamples<'_>, index: usize) -> f32 {
    let times = samples.times();
    let values = samples.values();
    let tangents = samples.tangents();
    let slope = if index + 1 < times.len() {
        let dt = times[index + 1].diff_i128(times[index]) as f64;
        if dt <= 0.0 {
            0.0
        } else {
            match tangents[index].interpolation {
                Interpolation::Constant => 0.0,
                Interpolation::CubicBezier => {
                    let ((out_t, out_v), _) =
                        monotone_span_handles(dt, &tangents[index], &tangents[index + 1]);
                    if out_t.abs() > 1e-12 {
                        out_v / out_t
                    } else {
                        let v_next = samples
                            .right_in_value(index + 1)
                            .unwrap_or(values[index + 1]);
                        (v_next - values[index]) / dt
                    }
                }
                Interpolation::Linear | Interpolation::Easing(_) => {
                    let v_next = samples
                        .right_in_value(index + 1)
                        .unwrap_or(values[index + 1]);
                    (v_next - values[index]) / dt
                }
            }
        }
    } else if index > 0 {
        let prev = index - 1;
        let dt = times[index].diff_i128(times[prev]) as f64;
        if dt <= 0.0 {
            0.0
        } else {
            match tangents[prev].interpolation {
                Interpolation::Constant => 0.0,
                Interpolation::CubicBezier => {
                    let (_, (in_t, in_v)) =
                        monotone_span_handles(dt, &tangents[prev], &tangents[index]);
                    if in_t.abs() > 1e-12 {
                        in_v / in_t
                    } else {
                        let v_in = samples.right_in_value(index).unwrap_or(values[index]);
                        (v_in - values[prev]) / dt
                    }
                }
                Interpolation::Linear | Interpolation::Easing(_) => {
                    let v_in = samples.right_in_value(index).unwrap_or(values[index]);
                    (v_in - values[prev]) / dt
                }
            }
        }
    } else {
        0.0
    };
    if slope.is_finite() { slope as f32 } else { 0.0 }
}

#[allow(clippy::too_many_arguments)]
fn project_clip_warp_points(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    row: VisibleTrackRow,
    clip: &Clip,
    warp_track_id: TrackId,
    vis_min: TickReal,
    vis_max: TickReal,
    out: &mut Vec<VisibleClipWarpPoint>,
) -> Result<()> {
    let resolved = doc.resolve_curve_track(warp_track_id, input.read_view)?;
    let samples = resolved.samples();
    let times = samples.times();
    let values = samples.values();
    if times.is_empty() {
        return Ok(());
    }
    let phase = i128::from(clip.warp_phase_offset.0);
    let clip_end_curve = phase + i128::from(clip.duration.0);
    let first_in_clip = times.partition_point(|&t| i128::from(t.0) < phase);
    let end_in_clip = times.partition_point(|&t| i128::from(t.0) <= clip_end_curve);
    if first_in_clip >= end_in_clip {
        return Ok(());
    }
    let (mut val_min, mut val_max) = (f64::INFINITY, f64::NEG_INFINITY);
    for &v in &values[first_in_clip..end_in_clip] {
        val_min = val_min.min(v);
        val_max = val_max.max(v);
    }
    let span_v = val_max - val_min;
    let key_id_at = |i: usize| match resolved {
        ResolvedCurveTrack::Committed(c) => c.dense_to_key()[i],
        ResolvedCurveTrack::Preview(p) => p.projected().dense_to_key()[i],
    };
    let clip_times = &times[first_in_clip..end_in_clip];
    let vis_first = first_in_clip
        + clip_times.partition_point(|&t| {
            let tl = i128::from(clip.start.0) + (i128::from(t.0) - phase);
            match i64::try_from(tl) {
                Ok(v) => TickReal::from_tick(Tick(v)) < vis_min,
                Err(_) => tl < 0,
            }
        });
    let vis_end = first_in_clip
        + clip_times.partition_point(|&t| {
            let tl = i128::from(clip.start.0) + (i128::from(t.0) - phase);
            match i64::try_from(tl) {
                Ok(v) => TickReal::from_tick(Tick(v)) <= vis_max,
                Err(_) => tl < 0,
            }
        });
    if vis_first >= vis_end {
        return Ok(());
    }
    let visible_count = vis_end - vis_first;
    let stride = visible_count.div_ceil(MAX_CLIP_WARP_POINTS).max(1);
    let mut i = vis_first;
    while i < vis_end {
        let u_ticks = i128::from(times[i].0) - phase;
        let tl_i128 = i128::from(clip.start.0) + u_ticks;
        if let Ok(tl_tick) = i64::try_from(tl_i128) {
            let tl_real = TickReal::from_tick(Tick(tl_tick));
            if tl_real >= vis_min && tl_real <= vis_max {
                let y_norm = if span_v > 0.0 && span_v.is_finite() {
                    ((values[i] - val_min) / span_v).clamp(0.0, 1.0) as f32
                } else {
                    0.5
                };
                out.push(VisibleClipWarpPoint {
                    track_id: row.track_id,
                    clip_id: clip.id,
                    warp_track_id,
                    key_id: key_id_at(i),
                    x_px: input.window.visible_x(tl_real),
                    y_norm,
                    speed_ratio: local_curve_speed(samples, i),
                });
            }
        }
        i += stride;
    }
    Ok(())
}

pub(crate) const MAX_RULER_MARKER_LANES: usize = 4;

/// Compact ruler-pinned marker layout item shared by `project_ruler_markers` and
/// `interaction::hit::HitTest::ruler_pinned_marker_hit`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RulerMarkerLayout {
    pub track_id: TrackId,
    pub marker_id: crate::id::MarkerId,
    pub range: TickRange,
    pub x0: f32,
    pub x1: f32,
    pub lane: u8,
}

/// Shared greedy 4-lane assignment for `RULER_PINNED` markers, guaranteeing identical ordering
/// and lane indices across projection and hit-testing. Returns active lane count (`0..=4`).
pub(crate) fn assign_ruler_marker_lanes<T>(
    items: &mut [T],
    key: impl Fn(&T) -> (Tick, Tick, TrackId, crate::id::MarkerId),
    x_span: impl Fn(&T) -> (f32, f32),
    mut set_lane: impl FnMut(&mut T, u8),
) -> usize {
    if items.is_empty() {
        return 0;
    }
    items.sort_unstable_by_key(&key);
    let mut lane_ends = [f32::NEG_INFINITY; MAX_RULER_MARKER_LANES];
    let mut max_lane = 0usize;
    for item in items.iter_mut() {
        let (x0, x1) = x_span(item);
        let mut chosen = None;
        for (l, &end_x) in lane_ends.iter().enumerate() {
            if end_x <= x0 {
                chosen = Some(l);
                break;
            }
        }
        let lane = chosen.unwrap_or_else(|| {
            let mut best = 0;
            for l in 1..MAX_RULER_MARKER_LANES {
                if lane_ends[l] < lane_ends[best] {
                    best = l;
                }
            }
            best
        });
        set_lane(item, lane as u8);
        max_lane = max_lane.max(lane);
        lane_ends[lane] = x1.max(x0 + 1.0);
    }
    max_lane + 1
}

/// Shared vertical band `(y0, y1)` for a ruler-pinned marker lane inside `[ribbon_top, ribbon_bottom)`.
#[inline]
pub(crate) fn ruler_marker_lane_band(
    lane: u8,
    total_lanes: usize,
    ribbon_top: f64,
    ribbon_bottom: f64,
) -> (f64, f64) {
    let ribbon_h = (ribbon_bottom - ribbon_top).max(0.0);
    let lanes = total_lanes.max(1) as f64;
    let lane_h = (ribbon_h / lanes).max(2.0);
    let y0 = ribbon_top + f64::from(lane) * lane_h;
    let y1 = (y0 + lane_h).min(ribbon_bottom);
    (y0, y1)
}

pub(super) fn project_ruler_markers(
    doc: &TimelineDoc,
    input: ProjectionInput<'_>,
    snapshot: &mut TimelineViewSnapshot,
) -> Result<()> {
    snapshot.ruler_markers.clear();
    let window = input.window;
    let reflow = input.overlay.live_reflow_markers;
    for node in input.rows.topology.nodes() {
        if node.effective_hidden {
            continue;
        }
        let Some(entry) = doc.track(node.track) else {
            continue;
        };
        if !matches!(entry.kind(), TrackKind::Marker(_))
            || !entry.properties().flags.contains(TrackFlags::RULER_PINNED)
        {
            continue;
        }
        let track = doc.resolve_marker_track(node.track, input.read_view)?;
        if reflow.is_empty() {
            let min_tick = window.min.floor_tick();
            let first = track.max_end().partition_point(|&end| end < min_tick);
            for &id in &track.markers()[first..] {
                let Some(marker) = doc.resolve_marker(id, input.read_view) else {
                    continue;
                };
                if TickReal::from_tick(marker.range.start()) > window.max {
                    break;
                }
                let Some((x0, x1)) = window.range_x(marker.range) else {
                    continue;
                };
                snapshot.ruler_markers.push(VisibleRulerMarker {
                    track_id: node.track,
                    marker_id: marker.id,
                    range: marker.range,
                    x0,
                    x1,
                    lane: 0,
                    color_token: marker.color_token,
                    label_range: (0, 0),
                });
            }
        } else {
            for &id in track.markers() {
                let Some(marker) = doc.resolve_marker(id, input.read_view) else {
                    continue;
                };
                let range = reflow
                    .iter()
                    .find_map(|&(mid, r)| (mid == id).then_some(r))
                    .unwrap_or(marker.range);
                let Some((x0, x1)) = window.range_x(range) else {
                    continue;
                };
                snapshot.ruler_markers.push(VisibleRulerMarker {
                    track_id: node.track,
                    marker_id: marker.id,
                    range,
                    x0,
                    x1,
                    lane: 0,
                    color_token: marker.color_token,
                    label_range: (0, 0),
                });
            }
        }
    }
    assign_ruler_marker_lanes(
        &mut snapshot.ruler_markers,
        |m| (m.range.start(), m.range.end(), m.track_id, m.marker_id),
        |m| (m.x0, m.x1),
        |m, lane| m.lane = lane,
    );
    Ok(())
}

pub(super) fn rebuild_inline_labels(
    doc: &TimelineDoc,
    read_view: ReadView,
    snapshot: &mut TimelineViewSnapshot,
) {
    snapshot.text_pool.clear();
    for span in &mut snapshot.discrete_spans {
        let meta_label = doc
            .resolve_payload_meta(span.track_id, span.payload)
            .map(|m| m.label.as_str())
            .filter(|s| !s.is_empty());
        let range = if let Some(label) = meta_label {
            snapshot.text_pool.push_str(label)
        } else if span.kind == DiscreteKind::Bool {
            snapshot
                .text_pool
                .push_str(if span.payload.0 == 0 { "False" } else { "True" })
        } else {
            snapshot.text_pool.push_u64(span.payload.0)
        };
        span.label_range = Some(range);
    }
    for rm in &mut snapshot.ruler_markers {
        let label = doc
            .resolve_marker(rm.marker_id, read_view)
            .map_or("", |m| m.label.as_str());
        rm.label_range = snapshot.text_pool.push_str(label);
    }
}
