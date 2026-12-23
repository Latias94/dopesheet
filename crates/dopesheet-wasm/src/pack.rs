use super::SnapshotBuffers;
use dopesheet::curve::Interpolation;
use dopesheet::format::{StackLabel, format_grid_label};
use dopesheet::id::RawSlotId;
use dopesheet::model::{ClipLoopMode, TimelineDoc, TrackKind, TransitionCurve};
use dopesheet::time::{Timebase, ruler::TickTier};
use dopesheet::view::{
    SnapTargetKind, TangentSide, TimelineViewSnapshot, VisibleCurveSegment, VisibleTrackKind,
    VisibleTrackRow,
};
use dopesheet::{Tick, TickReal, UpdatedLayers};
use std::fmt::Write as _;
impl SnapshotBuffers {
    pub(super) fn pack_rows(&mut self, doc: &TimelineDoc, rows: &[VisibleTrackRow]) {
        for row in rows {
            let Some(track) = doc.track(row.track_id) else {
                continue;
            };
            let [offset, len] = push_label(&mut self.track_names, &track.properties().name);
            let [index, generation] = id_words(row.track_id.raw());
            let count = match track.kind() {
                TrackKind::Group => 0,
                TrackKind::Curve(curve) => curve.times().len(),
                TrackKind::Quat(quat) => quat.times().len(),
                TrackKind::Discrete(discrete) => discrete.times().len(),
                TrackKind::Clip(clip) => clip.clips().len(),
                TrackKind::Marker(marker) => marker.markers().len(),
            };
            let kind = match row.kind {
                VisibleTrackKind::Group => 0,
                VisibleTrackKind::Curve => 1,
                VisibleTrackKind::Quat => 2,
                VisibleTrackKind::Discrete => 3,
                VisibleTrackKind::Clip => 4,
                VisibleTrackKind::Marker => 5,
            };
            let flags = u32::from(row.selected)
                | (u32::from(row.collapsed) << 1)
                | (u32::from(row.muted) << 2)
                | (u32::from(row.solo) << 3)
                | (u32::from(row.locked) << 4)
                | (u32::from(row.effective_locked) << 5);
            self.row_indices.push(row.row_index);
            self.row_content_y.push(row.content_y_px);
            self.rows.extend([row.row_y_px, row.height_px]);
            self.row_data.extend([
                index,
                generation,
                row.depth as u32,
                kind,
                flags,
                count as u32,
                offset,
                len,
            ]);
        }
    }

    pub(super) fn pack(
        &mut self,
        doc: &TimelineDoc,
        snapshot: &TimelineViewSnapshot,
        layers: UpdatedLayers,
    ) {
        if layers.geometry {
            self.pack_keys(snapshot);
            self.pack_media(doc, snapshot);
            self.pack_graph_styles(snapshot);
        }
        if layers.curves || layers.geometry {
            self.pack_graph(snapshot, layers);
        }
        if layers.ruler {
            self.pack_ruler(doc.timebase(), snapshot);
        }
        if layers.playhead {
            self.playhead_x.push(snapshot.playhead_x_px);
        }
        if layers.overlay {
            self.pack_overlay(snapshot);
        }
    }

    fn pack_keys(&mut self, snapshot: &TimelineViewSnapshot) {
        for key in &snapshot.dopesheet_keys {
            self.keys_xy.extend([key.x_px, key.row_y_px]);
            let [ti, tg] = id_words(key.track_id.raw());
            let [ki, kg] = id_words(key.key_id.raw());
            let [lo, hi] = tick_words(key.tick);
            let flags =
                selection_flags(key.selected, key.hovered) | (u32::from(key.has_dual_value) << 2);
            self.key_ids.extend([
                ti,
                tg,
                ki,
                kg,
                lo,
                hi,
                interpolation_code(key.interpolation),
                flags,
            ]);
        }
        for key in &snapshot.summary_keys {
            self.summary_keys.extend([key.x_px, key.row_y_px]);
            let [ti, tg] = id_words(key.group_track_id.raw());
            let [lo, hi] = tick_words(key.tick);
            let flags = u32::from(key.all_selected) | (u32::from(key.any_selected) << 1);
            self.summary_data
                .extend([ti, tg, lo, hi, key.key_count as u32, flags]);
        }
        for span in &snapshot.density_spans {
            self.density_spans.extend([
                span.min_x_px,
                span.max_x_px,
                span.row_y_px,
                span.normalized_density,
            ]);
            let [ti, tg] = id_words(span.track_id.raw());
            self.density_data.extend([ti, tg, span.key_count as u32]);
        }
    }

    fn pack_graph(&mut self, snapshot: &TimelineViewSnapshot, layers: UpdatedLayers) {
        for &segment in &snapshot.curve_segments {
            let (track, selected, kind, points, start, len) = match segment {
                VisibleCurveSegment::Line {
                    track_id,
                    selected,
                    p0,
                    p1,
                    ..
                } => (track_id, selected, 0, [p0, p1, [0.0; 2], [0.0; 2]], 0, 0),
                VisibleCurveSegment::Step {
                    track_id,
                    selected,
                    p0,
                    p1,
                    p2,
                    ..
                } => (track_id, selected, 1, [p0, p1, p2, [0.0; 2]], 0, 0),
                VisibleCurveSegment::CubicBezier {
                    track_id,
                    selected,
                    p0,
                    p1,
                    p2,
                    p3,
                    ..
                } => (track_id, selected, 2, [p0, p1, p2, p3], 0, 0),
                VisibleCurveSegment::Polyline {
                    track_id,
                    selected,
                    point_start,
                    point_len,
                    ..
                } => (track_id, selected, 3, [[0.0; 2]; 4], point_start, point_len),
            };
            let [ti, tg] = id_words(track.raw());
            if layers.curves {
                self.curve_lines.extend(points.into_iter().flatten());
            }
            if layers.geometry {
                self.curve_data.extend([
                    ti,
                    tg,
                    kind,
                    u32::from(selected),
                    start as u32,
                    len as u32,
                ]);
            }
        }
        if !layers.curves {
            return;
        }
        self.polyline_points
            .extend(snapshot.polyline_points.iter().flatten().copied());
        for strip in &snapshot.m4_strips {
            let [ti, tg] = id_words(strip.track_id.raw());
            self.m4_strips
                .extend([ti, tg, strip.point_start as u32, strip.point_len as u32]);
        }
        self.m4_points
            .extend(snapshot.m4_points.iter().flatten().copied());
    }

    fn pack_graph_styles(&mut self, snapshot: &TimelineViewSnapshot) {
        for key in &snapshot.graph_keys {
            let [ti, tg] = id_words(key.track_id.raw());
            let [ki, kg] = id_words(key.key_id.raw());
            self.graph_keys.extend(key.position_px);
            self.graph_key_ids.extend([
                ti,
                tg,
                ki,
                kg,
                interpolation_code(key.interpolation),
                selection_flags(key.selected, key.hovered),
            ]);
        }
        for handle in &snapshot.tangent_handles {
            self.tangent_handles.extend(handle.knot_px);
            self.tangent_handles.extend(handle.handle_px);
            let [ti, tg] = id_words(handle.track_id.raw());
            let [ki, kg] = id_words(handle.key_id.raw());
            let side = u32::from(handle.side == TangentSide::Outgoing);
            self.tangent_data.extend([
                ti,
                tg,
                ki,
                kg,
                side,
                selection_flags(handle.selected, handle.hovered),
            ]);
        }
    }

    pub(super) fn pack_media(&mut self, doc: &TimelineDoc, snapshot: &TimelineViewSnapshot) {
        for clip in &snapshot.clips {
            self.clips
                .extend([clip.x0, clip.x1, clip.row_y, clip.height]);
            let [ti, tg] = id_words(clip.track_id.raw());
            let [ci, cg] = id_words(clip.clip_id.raw());
            let loop_mode = match clip.loop_mode {
                ClipLoopMode::Clamp => 0,
                ClipLoopMode::Loop => 1,
                ClipLoopMode::PingPong => 2,
            };
            let mut fallback = StackLabel::<32>::new();
            let label = match clip.payload.0 {
                101 => "Establishing",
                102 => "Hero Action",
                103 => "Audio Bed",
                _ => {
                    let _ = write!(fallback, "Clip {}", clip.payload.0);
                    fallback.as_str()
                }
            };
            let [offset, len] = push_label(&mut self.clip_labels, label);
            let [lo, hi] = u64_words(clip.payload.0);
            let flags =
                selection_flags(clip.selected, clip.hovered) | (u32::from(clip.has_warp) << 2);
            self.clip_data.extend([
                ti,
                tg,
                ci,
                cg,
                loop_mode,
                flags,
                clip.media_segment_start as u32,
                clip.media_segment_len as u32,
                offset,
                len,
                lo,
                hi,
            ]);
        }
        for segment in &snapshot.clip_media_segments {
            self.media_segments.extend([segment.x0, segment.x1]);
            self.media_segment_data
                .extend(real_words(segment.source_start_tick));
            self.media_segment_data
                .extend(real_words(segment.source_end_tick));
            self.media_segment_data
                .extend(u64_words(segment.lap as u64));
            self.media_segment_data.push(u32::from(segment.reversed));
        }
        for fade in &snapshot.crossfades {
            self.crossfades
                .extend([fade.x0, fade.x1, fade.row_y, fade.height]);
            let [ti, tg] = id_words(fade.track_id.raw());
            let [fi, fg] = id_words(fade.transition_id.raw());
            self.crossfade_data.extend([
                ti,
                tg,
                fi,
                fg,
                u32::from(fade.curve == TransitionCurve::SmoothStep),
            ]);
            let phase = fade.envelope.phase;
            let (kind, params) = match phase.curve {
                dopesheet::FadeCurve::Linear => (0, [0.; 4]),
                dopesheet::FadeCurve::SmoothStep => (1, [0.; 4]),
                dopesheet::FadeCurve::CubicBezier { x1, y1, x2, y2 } => (2, [x1, y1, x2, y2]),
                dopesheet::FadeCurve::Exponential { exponent } => (3, [exponent, 0., 0., 0.]),
            };
            let words = &mut self.crossfade_envelopes;
            words.extend(id_words(fade.envelope.rising_clip.raw()));
            words.extend(tick_words(phase.start));
            words.extend(tick_words(phase.duration));
            words.extend(tick_words(fade.visible_offset));
            words.push(kind);
            for value in params {
                words.extend(u64_words(value.to_bits()));
            }
        }
        for marker in &snapshot.markers {
            let authored = doc.marker(marker.marker_id);
            let label = authored.map_or("Marker", |marker| marker.label.as_str());
            let range = authored.is_some_and(|marker| !marker.range.is_empty());
            let [offset, len] = push_label(&mut self.marker_labels, label);
            let [ti, tg] = id_words(marker.track_id.raw());
            let [mi, mg] = id_words(marker.marker_id.raw());
            let [lo, hi] = u64_words(marker.payload.0);
            self.markers.extend([marker.x0, marker.x1, marker.row_y]);
            self.marker_data.extend([
                ti,
                tg,
                mi,
                mg,
                marker.color_token,
                u32::from(marker.selected),
                u32::from(range),
                offset,
                len,
                lo,
                hi,
            ]);
        }
    }

    fn pack_ruler(&mut self, timebase: &Timebase, snapshot: &TimelineViewSnapshot) {
        let mut label = StackLabel::<64>::new();
        for tick in &snapshot.ruler_ticks {
            self.ruler_ticks
                .extend([tick.x_px, tick.line_strength, tick.label_alpha]);
            let [lo, hi] = tick_words(tick.tick);
            let tier = match tick.tier {
                TickTier::Small => 0,
                TickTier::Medium => 1,
                TickTier::Big => 2,
            };
            format_grid_label(timebase, tick.label, &mut label);
            let [offset, len] = push_label(&mut self.ruler_labels, label.as_str());
            self.ruler_data.extend([lo, hi, tier, offset, len]);
        }
    }

    fn pack_overlay(&mut self, snapshot: &TimelineViewSnapshot) {
        if let Some(cage) = snapshot.retime_cage_px {
            self.retime_cage.extend([cage.x0, cage.x1, cage.pivot_x_px]);
            for range in [cage.y_range_px, cage.sheet_y_range_px] {
                let (top, bottom) = range.unwrap_or_default();
                self.retime_cage
                    .extend([f32::from(range.is_some()), top, bottom]);
            }
        }
        if let Some((x0, x1)) = snapshot.loop_range_x_px {
            self.loop_range.extend([x0, x1]);
        }
        for guide in &snapshot.snap_guides_px {
            let [lo, hi] = tick_words(guide.tick);
            let kind = match guide.kind {
                SnapTargetKind::Playhead => 0,
                SnapTargetKind::FrameGrid => 1,
                SnapTargetKind::MusicalGrid => 2,
                SnapTargetKind::Marker => 3,
                SnapTargetKind::ClipEdge => 4,
                SnapTargetKind::Key => 5,
                _ => u32::MAX,
            };
            self.snap_guides.push(guide.x_px);
            self.snap_guide_data.extend([lo, hi, kind]);
        }
        if let Some(rect) = snapshot.selection_rect {
            self.marquee_rect
                .extend([rect.min_x, rect.min_y, rect.max_x, rect.max_y]);
        }
    }
}

pub(super) fn id_words(id: RawSlotId) -> [u32; 2] {
    [id.index, id.generation]
}

pub(super) fn u64_words(bits: u64) -> [u32; 2] {
    [bits as u32, (bits >> 32) as u32]
}

pub(super) fn tick_words(tick: Tick) -> [u32; 2] {
    u64_words(tick.as_i64() as u64)
}

fn real_words(tick: TickReal) -> [u32; 4] {
    let [frac_lo, frac_hi] = u64_words(tick.raw_q64_64() as u64);
    let [lo, hi] = tick_words(tick.floor_tick());
    [frac_lo, frac_hi, lo, hi]
}

fn push_label(bytes: &mut Vec<u8>, label: &str) -> [u32; 2] {
    let offset = bytes.len();
    bytes.extend_from_slice(label.as_bytes());
    [offset as u32, label.len() as u32]
}

fn selection_flags(selected: bool, hovered: bool) -> u32 {
    u32::from(selected) | (u32::from(hovered) << 1)
}

fn interpolation_code(interpolation: Interpolation) -> u32 {
    match interpolation {
        Interpolation::Constant => 0,
        Interpolation::Linear => 1,
        Interpolation::CubicBezier => 2,
        Interpolation::Easing(_) => 3,
    }
}
