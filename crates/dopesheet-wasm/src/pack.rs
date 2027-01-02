use super::SnapshotBuffers;
use dopesheet::curve::Interpolation;
use dopesheet::format::{StackLabel, format_grid_label};
use dopesheet::id::RawSlotId;
use dopesheet::model::{ClipLoopMode, TimelineDoc, TrackKind, TransitionCurve};
use dopesheet::time::{Timebase, ruler::TickTier};
use dopesheet::view::{
    RowPrimitiveRanges, SnapTargetKind, TangentSide, TimelineViewSnapshot, VisibleCurveSegment,
    VisibleGraphKey, VisibleTrackKind, VisibleTrackRow,
};
use dopesheet::{
    CurvePrimitiveRanges, HoverTarget, ProjectionDamage, Tick, TickReal, UpdatedLayers,
};
use std::fmt::Write as _;
use std::ops::Range;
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
            let flags = (u32::from(row.collapsed) << 1)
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

    // The core guarantees stable per-track offsets until storage is rebased.
    // Keep the replacement mask separate from the public updated-layer mask.
    pub(super) fn begin_projection(
        &mut self,
        snapshot: &TimelineViewSnapshot,
        mut layers: UpdatedLayers,
    ) -> UpdatedLayers {
        let damage = snapshot.damage();
        if damage == [ProjectionDamage::Playhead] {
            self.playhead_x[0] = snapshot.playhead_x_px;
            self.dirty_ranges.clear();
            return UpdatedLayers::default();
        }
        let local = damage
            .iter()
            .any(|d| matches!(d, ProjectionDamage::Track(_)))
            && !damage.iter().any(|d| {
                matches!(
                    d,
                    ProjectionDamage::FullRebuild
                        | ProjectionDamage::Layout
                        | ProjectionDamage::Transform
                        | ProjectionDamage::StorageRebased
                )
            });
        let patch_curves = local && layers.curves;
        let patch_keys = local
            && layers.geometry
            && damage.iter().all(|d| match d {
                ProjectionDamage::Track(id) => !snapshot.visible_rows.iter().any(|r| {
                    r.track_id == *id
                        && matches!(r.kind, VisibleTrackKind::Clip | VisibleTrackKind::Marker)
                }),
                _ => true,
            });
        layers.curves &= !patch_curves;
        layers.geometry &= !patch_keys;
        self.begin_update(layers);
        if local {
            for &item in damage {
                let ProjectionDamage::Track(track) = item else {
                    continue;
                };
                if patch_curves && let Some(ranges) = snapshot.curve_ranges_for_track(track) {
                    self.pack_graph(snapshot, Some(ranges));
                }
                if patch_keys
                    && let Some(index) = snapshot
                        .visible_rows
                        .iter()
                        .position(|row| row.track_id == track)
                    && let Some(ranges) = snapshot.row_ranges(index)
                {
                    self.pack_keys(snapshot, Some(&ranges));
                }
            }
        }
        layers
    }

    pub(super) fn pack(
        &mut self,
        doc: &TimelineDoc,
        snapshot: &TimelineViewSnapshot,
        layers: UpdatedLayers,
    ) {
        if layers.geometry {
            self.pack_keys(snapshot, None);
            self.pack_media(doc, snapshot);
        }
        if layers.curves {
            self.pack_graph(snapshot, None);
            for r in (0..snapshot.curve_count()).filter_map(|i| snapshot.curve_ranges(i)) {
                self.curve_ranges.extend(id_words(r.track_id.raw()));
                for range in [
                    &r.curve_segments,
                    &r.polyline_points,
                    &r.m4_strips,
                    &r.m4_points,
                    &r.graph_keys,
                    &r.m4_spans,
                ] {
                    self.curve_ranges
                        .extend([range.start as u32, range.len() as u32]);
                }
            }
        }
        let interaction = &snapshot.interaction;
        if layers.selection {
            self.selected_rows
                .extend_from_slice(&interaction.selected_rows);
            self.selected_dopesheet_keys
                .extend_from_slice(&interaction.selected_dopesheet_keys);
            self.selected_clips
                .extend_from_slice(&interaction.selected_clips);
            self.selected_markers
                .extend_from_slice(&interaction.selected_markers);
            self.selected_curve_segments
                .extend_from_slice(&interaction.selected_curve_segments);
            self.selected_graph_keys
                .extend_from_slice(&interaction.selected_graph_keys);
            for s in &interaction.summary_selections {
                self.summary_selections.extend([
                    s.summary_index,
                    u32::from(s.all_selected) | (u32::from(s.any_selected) << 1),
                ]);
            }
        }
        if layers.hover
            && let Some(target) = interaction.hovered
        {
            self.hover_target
                .extend(hover_words(target, interaction.hovered_indices));
        }
        if layers.controls {
            self.pack_controls(snapshot);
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

    fn pack_keys(&mut self, s: &TimelineViewSnapshot, ranges: Option<&RowPrimitiveRanges>) {
        let mut writer = RecordWriter(&mut self.dirty_ranges);
        let keys = ranges.map(|r| &r.dopesheet_keys);
        writer.write(3, &mut self.keys_xy, &s.dopesheet_keys, keys, |k| {
            [k.x_px, k.row_y_px]
        });
        writer.write(4, &mut self.key_ids, &s.dopesheet_keys, keys, |k| {
            let [ti, tg] = id_words(k.track_id.raw());
            let [ki, kg] = id_words(k.key_id.raw());
            let [lo, hi] = tick_words(k.tick);
            [
                ti,
                tg,
                ki,
                kg,
                lo,
                hi,
                interpolation_code(k.interpolation),
                u32::from(k.has_dual_value) << 2,
            ]
        });
        let summaries = ranges.map(|r| &r.summary_keys);
        writer.write(5, &mut self.summary_keys, &s.summary_keys, summaries, |k| {
            [k.x_px, k.row_y_px]
        });
        writer.write(6, &mut self.summary_data, &s.summary_keys, summaries, |k| {
            let [ti, tg] = id_words(k.group_track_id.raw());
            let [lo, hi] = tick_words(k.tick);
            [ti, tg, lo, hi, k.key_count as u32, 0]
        });
        let density = ranges.map(|r| &r.density_spans);
        writer.write(7, &mut self.density_spans, &s.density_spans, density, |d| {
            [d.min_x_px, d.max_x_px, d.row_y_px, d.normalized_density]
        });
        writer.write(8, &mut self.density_data, &s.density_spans, density, |d| {
            let [ti, tg] = id_words(d.track_id.raw());
            [ti, tg, d.key_count as u32]
        });
    }

    fn pack_graph(&mut self, s: &TimelineViewSnapshot, ranges: Option<&CurvePrimitiveRanges>) {
        let mut writer = RecordWriter(&mut self.dirty_ranges);
        let segments = ranges.map(|r| &r.curve_segments);
        writer.write(
            9,
            &mut self.curve_lines,
            &s.curve_segments,
            segments,
            |&segment| {
                let points = match segment {
                    VisibleCurveSegment::Line { p0, p1, .. } => [p0, p1, [0.; 2], [0.; 2]],
                    VisibleCurveSegment::Step { p0, p1, p2, .. } => [p0, p1, p2, [0.; 2]],
                    VisibleCurveSegment::CubicBezier { p0, p1, p2, p3, .. } => [p0, p1, p2, p3],
                    VisibleCurveSegment::Polyline { .. } => [[0.; 2]; 4],
                };
                let [[x0, y0], [x1, y1], [x2, y2], [x3, y3]] = points;
                [x0, y0, x1, y1, x2, y2, x3, y3]
            },
        );
        writer.write(
            10,
            &mut self.curve_data,
            &s.curve_segments,
            segments,
            |&segment| {
                let (track, endpoints, origin, kind, start, len) = match segment {
                    VisibleCurveSegment::Line {
                        track_id,
                        endpoints,
                        origin,
                        ..
                    } => (track_id, endpoints, origin, 0, 0, 0),
                    VisibleCurveSegment::Step {
                        track_id,
                        endpoints,
                        origin,
                        ..
                    } => (track_id, endpoints, origin, 1, 0, 0),
                    VisibleCurveSegment::CubicBezier {
                        track_id,
                        endpoints,
                        origin,
                        ..
                    } => (track_id, endpoints, origin, 2, 0, 0),
                    VisibleCurveSegment::Polyline {
                        track_id,
                        endpoints,
                        origin,
                        point_start,
                        point_len,
                        ..
                    } => (track_id, endpoints, origin, 3, point_start, point_len),
                };
                let [ti, tg] = id_words(track.raw());
                let flags = u32::from_le_bytes([endpoints.start.0, endpoints.end.0, origin.0, 0]);
                [ti, tg, kind, flags, start as u32, len as u32]
            },
        );
        writer.write(
            11,
            &mut self.polyline_points,
            &s.polyline_points,
            ranges.map(|r| &r.polyline_points),
            |&p| p,
        );
        writer.write(
            12,
            &mut self.m4_strips,
            &s.m4_strips,
            ranges.map(|r| &r.m4_strips),
            |strip| {
                let [ti, tg] = id_words(strip.track_id.raw());
                [ti, tg, strip.point_start as u32, strip.point_len as u32]
            },
        );
        writer.write(
            13,
            &mut self.m4_points,
            &s.m4_points,
            ranges.map(|r| &r.m4_points),
            |&p| p,
        );
        let keys = ranges.map(|r| &r.graph_keys);
        writer.write(14, &mut self.graph_keys, &s.graph_keys, keys, |k| {
            k.position_px
        });
        writer.write(
            15,
            &mut self.graph_key_ids,
            &s.graph_keys,
            keys,
            graph_key_words,
        );
        writer.write(
            40,
            &mut self.m4_spans,
            &s.m4_spans,
            ranges.map(|r| &r.m4_spans),
            |span| [span.x0, span.x1, span.min_y, span.max_y],
        );
    }

    fn pack_controls(&mut self, snapshot: &TimelineViewSnapshot) {
        let interaction = &snapshot.interaction;
        self.selected_dense_graph_keys
            .extend_from_slice(&interaction.selected_dense_graph_keys);
        let hover = interaction.hovered.and_then(HoverTarget::key);
        for (index, key) in interaction.dense_graph_keys.iter().enumerate() {
            self.dense_graph_keys.extend(key.position_px);
            let mut words = graph_key_words(key);
            let hovered = hover == Some((key.track_id, key.key_id));
            words[5] = selection_flags(interaction.is_dense_graph_key_selected(index), hovered);
            self.dense_graph_key_ids.extend(words);
        }
        for handle in &snapshot.interaction.tangent_handles {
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
            let flags = u32::from(clip.has_warp) << 2;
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
                0,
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

/// The full and incremental paths share the same record encoders. A local
/// update writes directly into the retained allocation, including at offset 0.
struct RecordWriter<'a>(&'a mut Vec<u32>);
impl RecordWriter<'_> {
    fn write<S, T: Copy, const N: usize>(
        &mut self,
        id: u32,
        dst: &mut Vec<T>,
        src: &[S],
        range: Option<&Range<usize>>,
        encode: impl Fn(&S) -> [T; N],
    ) {
        if let Some(range) = range {
            if range.is_empty() {
                return;
            }
            let start = range.start * N;
            let end = range.end * N;
            for (record, item) in dst[start..end]
                .as_chunks_mut::<N>()
                .0
                .iter_mut()
                .zip(&src[range.clone()])
            {
                *record = encode(item);
            }
            self.0
                .extend([id, start as u32, (end - start) as u32, dst.len() as u32]);
        } else {
            dst.reserve(src.len() * N);
            for item in src {
                dst.extend(encode(item));
            }
        }
    }
}

fn graph_key_words(key: &VisibleGraphKey) -> [u32; 6] {
    let [ti, tg] = id_words(key.track_id.raw());
    let [ki, kg] = id_words(key.key_id.raw());
    [ti, tg, ki, kg, interpolation_code(key.interpolation), 0]
}

fn hover_words(target: HoverTarget, indices: dopesheet::HoveredIndices) -> [u32; 13] {
    let (kind, track, [i, g], detail) = match target {
        HoverTarget::Key { track_id, key_id } => (1, track_id, id_words(key_id.raw()), 0),
        HoverTarget::TangentHandle {
            track_id,
            key_id,
            side,
        } => (
            2,
            track_id,
            id_words(key_id.raw()),
            u32::from(side == TangentSide::Outgoing),
        ),
        HoverTarget::ClipBody { track_id, clip_id } => (3, track_id, id_words(clip_id.raw()), 0),
        HoverTarget::ClipEdge {
            track_id,
            clip_id,
            is_end,
        } => (4, track_id, id_words(clip_id.raw()), u32::from(is_end)),
        HoverTarget::ClipFadeHandle {
            track_id,
            clip_id,
            side,
        } => (
            7,
            track_id,
            id_words(clip_id.raw()),
            u32::from(side == dopesheet::FadeSide::Outgoing),
        ),
        HoverTarget::LoopRangeEdge { is_end } => (
            8,
            dopesheet::TrackId::from_raw(0, 0),
            [0, 0],
            u32::from(is_end),
        ),
        HoverTarget::LoopRangeBody => (9, dopesheet::TrackId::from_raw(0, 0), [0, 0], 0),
        HoverTarget::Marker {
            track_id,
            marker_id,
        } => (5, track_id, id_words(marker_id.raw()), 0),
        HoverTarget::Row { track_id } => (6, track_id, [0, 0], 0),
    };
    let [ti, tg] = id_words(track.raw());
    let slot = |index: Option<u32>| index.unwrap_or(u32::MAX);
    [
        kind,
        ti,
        tg,
        i,
        g,
        detail,
        slot(indices.row),
        slot(indices.dopesheet_key),
        slot(indices.graph_key),
        slot(indices.dense_graph_key),
        slot(indices.clip),
        slot(indices.marker),
        slot(indices.tangent_handle),
    ]
}
