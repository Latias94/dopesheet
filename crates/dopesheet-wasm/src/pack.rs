use super::SnapshotBuffers;
use dopesheet::curve::{Interpolation, TangentMode};
use dopesheet::format::{StackLabel, format_grid_label};
use dopesheet::id::RawSlotId;
use dopesheet::interaction::{ActiveDragFeedback, DragFeedbackKind};
use dopesheet::model::{
    ChannelRole, ClipLoopMode, FadeCurve, TimelineDoc, TrackKind, TransitionCurve,
};
use dopesheet::time::{Timebase, ruler::TickTier};
use dopesheet::view::{
    RowPrimitiveRanges, SnapTargetKind, TangentSide, TimelineViewSnapshot, ValueSnapKind,
    VisibleClip, VisibleClipFade, VisibleCrossfade, VisibleCurveSegment, VisibleGraphKey,
    VisibleTrackKind, VisibleTrackRow,
};
use dopesheet::{
    CurvePrimitiveRanges, FadeSide, HoverTarget, ProjectionDamage, Tick, TickReal, UpdatedLayers,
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
                | (u32::from(row.effective_locked) << 5)
                | (u32::from(row.inherited_muted) << 6)
                | (u32::from(row.solo_dimmed) << 7)
                | (u32::from(row.has_modifiers) << 8)
                | (channel_role_code(row.channel_role) << 12);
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
        doc: &TimelineDoc,
        snapshot: &TimelineViewSnapshot,
        mut layers: UpdatedLayers,
    ) -> UpdatedLayers {
        let damage = snapshot.damage();
        if damage == [ProjectionDamage::Playhead]
            && layers
                == (UpdatedLayers {
                    playhead: true,
                    ..UpdatedLayers::default()
                })
        {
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
        let patch_curves = local && layers.curves && self.can_patch_curves(snapshot);
        let patch_geometry =
            local && layers.geometry && self.can_patch_geometry(doc, snapshot, damage);
        layers.curves &= !patch_curves;
        layers.geometry &= !patch_geometry;
        self.begin_update(layers);
        if local {
            for &item in damage {
                let ProjectionDamage::Track(track) = item else {
                    continue;
                };
                if patch_curves
                    && let Some(curve_index) = (0..snapshot.curve_count()).find(|&idx| {
                        snapshot
                            .curve_ranges(idx)
                            .is_some_and(|r| r.track_id == track)
                    })
                    && let Some(ranges) = snapshot.curve_ranges(curve_index)
                {
                    self.pack_graph(snapshot, Some((curve_index, ranges)));
                }
                if patch_geometry
                    && let Some(index) = snapshot
                        .visible_rows
                        .iter()
                        .position(|row| row.track_id == track)
                    && let Some(ranges) = snapshot.row_ranges(index)
                {
                    self.pack_keys(snapshot, Some(&ranges));
                    self.pack_media_partial(doc, snapshot, &ranges);
                }
            }
        }
        layers
    }

    fn can_patch_curves(&self, snapshot: &TimelineViewSnapshot) -> bool {
        self.curve_lines.len() == snapshot.curve_segments.len() * 8
            && self.curve_data.len() == snapshot.curve_segments.len() * 6
            && self.polyline_points.len() == snapshot.polyline_points.len() * 2
            && self.m4_strips.len() == snapshot.m4_strips.len() * 4
            && self.m4_points.len() == snapshot.m4_points.len() * 2
            && self.graph_keys.len() == snapshot.graph_keys.len() * 2
            && self.graph_key_ids.len() == snapshot.graph_keys.len() * 6
            && self.m4_spans.len() == snapshot.m4_spans.len() * 4
            && self.curve_key_lod_alpha.len() == snapshot.curve_key_lod_alpha.len()
    }

    fn can_patch_geometry(
        &self,
        doc: &TimelineDoc,
        snapshot: &TimelineViewSnapshot,
        damage: &[ProjectionDamage],
    ) -> bool {
        if self.keys_xy.len() != snapshot.dopesheet_keys.len() * 2
            || self.summary_keys.len() != snapshot.summary_keys.len() * 2
            || self.density_spans.len() != snapshot.density_spans.len() * 4
            || self.hold_spans.len() != snapshot.hold_spans.len() * 3
            || self.clips.len() != snapshot.clips.len() * 4
            || self.clip_fades.len() != snapshot.clips.len() * 8
            || self.clip_fade_data.len() != snapshot.clips.len() * 2
            || self.media_segments.len() != snapshot.clip_media_segments.len() * 2
            || self.crossfades.len() != snapshot.crossfades.len() * 4
            || self.markers.len() != snapshot.markers.len() * 3
        {
            return false;
        }
        for &item in damage {
            let ProjectionDamage::Track(track) = item else {
                continue;
            };
            let Some(index) = snapshot
                .visible_rows
                .iter()
                .position(|r| r.track_id == track)
            else {
                continue;
            };
            let Some(ranges) = snapshot.row_ranges(index) else {
                return false;
            };
            for clip_idx in ranges.clips {
                let m = clip_idx * 12;
                let Some(existing) = self.clip_data.get(m..m + 12) else {
                    return false;
                };
                let [lo, hi] = u64_words(snapshot.clips[clip_idx].payload.0);
                if existing[10] != lo || existing[11] != hi {
                    return false;
                }
            }
            for marker_idx in ranges.markers {
                let m = marker_idx * 11;
                let Some(existing) = self.marker_data.get(m..m + 11) else {
                    return false;
                };
                let offset = existing[7] as usize;
                let len = existing[8] as usize;
                let authored = doc.marker(snapshot.markers[marker_idx].marker_id);
                let label = authored.map_or("Marker", |marker| marker.label.as_str());
                if self.marker_labels.get(offset..offset + len) != Some(label.as_bytes()) {
                    return false;
                }
            }
        }
        true
    }

    pub(super) fn pack(
        &mut self,
        doc: &TimelineDoc,
        snapshot: &TimelineViewSnapshot,
        layers: UpdatedLayers,
        drag_feedback: Option<ActiveDragFeedback>,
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
        if layers.hover {
            if let Some(target) = interaction.hovered {
                self.hover_target
                    .extend(hover_words(target, interaction.hovered_indices));
            }
            if let Some(ht) = interaction.hover_time {
                self.hover_time.push(ht.x_px);
                self.hover_time_data.extend(tick_words(ht.tick));
            }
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
            self.pack_overlay(snapshot, drag_feedback);
        }
    }

    /// Synchronize active drag feedback even when a drag gesture updates geometry without
    /// setting `UpdatedLayers::overlay`. Zero allocations when unchanged.
    pub(super) fn sync_drag_feedback(&mut self, feedback: Option<ActiveDragFeedback>) -> bool {
        let encoded = feedback.map(encode_drag_feedback);
        let unchanged = match encoded {
            None => self.drag_feedback.is_empty() && self.drag_feedback_data.is_empty(),
            Some((floats, words)) => {
                self.drag_feedback.len() == floats.len()
                    && self
                        .drag_feedback
                        .iter()
                        .zip(&floats)
                        .all(|(a, b)| a.to_bits() == b.to_bits())
                    && self.drag_feedback_data.as_slice() == words.as_slice()
            }
        };
        if unchanged {
            return false;
        }
        self.drag_feedback.clear();
        self.drag_feedback_data.clear();
        if let Some((floats, words)) = encoded {
            self.drag_feedback.extend(floats);
            self.drag_feedback_data.extend(words);
        }
        let flen = self.drag_feedback.len() as u32;
        let dlen = self.drag_feedback_data.len() as u32;
        self.dirty_ranges.extend([66, 0, flen, flen]);
        self.dirty_ranges.extend([67, 0, dlen, dlen]);
        true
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
                u32::from(k.has_dual_value()) << 2,
            ]
        });
        let summaries = ranges.map(|r| &r.summary_keys);
        writer.write(5, &mut self.summary_keys, &s.summary_keys, summaries, |k| {
            [k.x_px, k.row_y_px]
        });
        writer.write(6, &mut self.summary_data, &s.summary_keys, summaries, |k| {
            let [ti, tg] = id_words(k.group_track_id.raw());
            let [lo, hi] = tick_words(k.tick);
            [ti, tg, lo, hi, k.key_count as u32, u32::from(k.collapsed)]
        });
        let density = ranges.map(|r| &r.density_spans);
        writer.write(7, &mut self.density_spans, &s.density_spans, density, |d| {
            [d.min_x_px, d.max_x_px, d.row_y_px, d.normalized_density]
        });
        writer.write(8, &mut self.density_data, &s.density_spans, density, |d| {
            let [ti, tg] = id_words(d.track_id.raw());
            [ti, tg, d.key_count as u32]
        });
        let holds = ranges.map(|r| &r.hold_spans);
        writer.write(54, &mut self.hold_spans, &s.hold_spans, holds, |h| {
            [h.x0, h.x1, h.row_y_px]
        });
        writer.write(55, &mut self.hold_span_data, &s.hold_spans, holds, |h| {
            let [ti, tg] = id_words(h.track_id.raw());
            let [s_lo, s_hi] = tick_words(h.start_tick);
            let [e_lo, e_hi] = tick_words(h.end_tick);
            [ti, tg, h.row_index, s_lo, s_hi, e_lo, e_hi]
        });
    }

    fn pack_graph(
        &mut self,
        s: &TimelineViewSnapshot,
        partial: Option<(usize, &CurvePrimitiveRanges)>,
    ) {
        let mut writer = RecordWriter(&mut self.dirty_ranges);
        let ranges = partial.map(|(_, r)| r);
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
        let lod_range = partial.map(|(curve_index, _)| curve_index..curve_index + 1);
        writer.write(
            58,
            &mut self.curve_key_lod_alpha,
            &s.curve_key_lod_alpha,
            lod_range.as_ref(),
            |&alpha| [alpha],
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
            let flags = selection_flags(handle.selected(), handle.hovered())
                | (tangent_mode_code(handle.tangent_mode) << 4);
            self.tangent_data.extend([ti, tg, ki, kg, side, flags]);
        }
    }

    pub(super) fn pack_media(&mut self, doc: &TimelineDoc, snapshot: &TimelineViewSnapshot) {
        for clip in &snapshot.clips {
            self.clips
                .extend([clip.x0, clip.x1, clip.row_y, clip.height]);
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
            self.clip_data.extend(clip_data_words(clip, offset, len));
            let (fade_floats, fade_words) = encode_clip_fades(clip);
            self.clip_fades.extend(fade_floats);
            self.clip_fade_data.extend(fade_words);
        }
        for segment in &snapshot.clip_media_segments {
            self.media_segments.extend([segment.x0, segment.x1]);
            self.media_segment_data.extend(media_segment_words(segment));
        }
        for fade in &snapshot.crossfades {
            self.crossfades
                .extend([fade.x0, fade.x1, fade.row_y, fade.height]);
            self.crossfade_data.extend(crossfade_data_words(fade));
            self.crossfade_envelopes
                .extend(crossfade_envelope_words(fade));
        }
        for marker in &snapshot.markers {
            let authored = doc.marker(marker.marker_id);
            let label = authored.map_or("Marker", |marker| marker.label.as_str());
            let range = authored.is_some_and(|marker| !marker.range.is_empty());
            let [offset, len] = push_label(&mut self.marker_labels, label);
            self.markers.extend([marker.x0, marker.x1, marker.row_y]);
            self.marker_data
                .extend(marker_data_words(marker, range, offset, len));
        }
    }

    fn pack_media_partial(
        &mut self,
        doc: &TimelineDoc,
        s: &TimelineViewSnapshot,
        ranges: &RowPrimitiveRanges,
    ) {
        let mut writer = RecordWriter(&mut self.dirty_ranges);
        if !ranges.clips.is_empty() {
            let r = Some(&ranges.clips);
            writer.write(18, &mut self.clips, &s.clips, r, |c| {
                [c.x0, c.x1, c.row_y, c.height]
            });
            // Preserve existing clip_labels [offset, len] (verified unchanged in can_patch_geometry).
            let start = ranges.clips.start * 12;
            let end = ranges.clips.end * 12;
            for (record, clip) in self.clip_data[start..end]
                .as_chunks_mut::<12>()
                .0
                .iter_mut()
                .zip(&s.clips[ranges.clips.clone()])
            {
                let offset = record[8];
                let len = record[9];
                *record = clip_data_words(clip, offset, len);
            }
            writer.0.extend([
                19,
                start as u32,
                (end - start) as u32,
                self.clip_data.len() as u32,
            ]);
            writer.write(56, &mut self.clip_fades, &s.clips, r, |c| {
                encode_clip_fades(c).0
            });
            writer.write(57, &mut self.clip_fade_data, &s.clips, r, |c| {
                encode_clip_fades(c).1
            });
        }
        if !ranges.clip_media_segments.is_empty() {
            let r = Some(&ranges.clip_media_segments);
            writer.write(
                21,
                &mut self.media_segments,
                &s.clip_media_segments,
                r,
                |seg| [seg.x0, seg.x1],
            );
            writer.write(
                22,
                &mut self.media_segment_data,
                &s.clip_media_segments,
                r,
                media_segment_words,
            );
        }
        if !ranges.crossfades.is_empty() {
            let r = Some(&ranges.crossfades);
            writer.write(23, &mut self.crossfades, &s.crossfades, r, |f| {
                [f.x0, f.x1, f.row_y, f.height]
            });
            writer.write(
                24,
                &mut self.crossfade_data,
                &s.crossfades,
                r,
                crossfade_data_words,
            );
            writer.write(
                36,
                &mut self.crossfade_envelopes,
                &s.crossfades,
                r,
                crossfade_envelope_words,
            );
        }
        if !ranges.markers.is_empty() {
            let r = Some(&ranges.markers);
            writer.write(25, &mut self.markers, &s.markers, r, |m| {
                [m.x0, m.x1, m.row_y]
            });
            let start = ranges.markers.start * 11;
            let end = ranges.markers.end * 11;
            for (record, marker) in self.marker_data[start..end]
                .as_chunks_mut::<11>()
                .0
                .iter_mut()
                .zip(&s.markers[ranges.markers.clone()])
            {
                let authored = doc.marker(marker.marker_id);
                let range = authored.is_some_and(|m| !m.range.is_empty());
                let offset = record[7];
                let len = record[8];
                *record = marker_data_words(marker, range, offset, len);
            }
            writer.0.extend([
                26,
                start as u32,
                (end - start) as u32,
                self.marker_data.len() as u32,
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

    fn pack_overlay(
        &mut self,
        snapshot: &TimelineViewSnapshot,
        drag_feedback: Option<ActiveDragFeedback>,
    ) {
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
        if let Some((x0, x1)) = snapshot.loop_selection_x_px {
            self.loop_selection
                .extend([x0, x1, f32::from(snapshot.loop_enabled)]);
        }
        if let Some((x0, x1)) = snapshot.work_range_x_px {
            self.work_range.extend([x0, x1]);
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
        if let Some(guide) = snapshot.value_snap_guide_px {
            let kind = match guide.kind {
                ValueSnapKind::Grid => 0,
                _ => u32::MAX,
            };
            self.value_snap_guide
                .extend([guide.y_px, guide.value as f32, kind as f32]);
        }
        for ghost in &snapshot.ghost_keys {
            self.ghost_keys.extend([
                ghost.x_px,
                ghost.sheet_y_px.unwrap_or(0.0),
                ghost.graph_y_px.unwrap_or(0.0),
            ]);
            let [ti, tg] = id_words(ghost.track_id.raw());
            let [ki, kg] = id_words(ghost.key_id.raw());
            let flags = u32::from(ghost.sheet_y_px.is_some())
                | (u32::from(ghost.graph_y_px.is_some()) << 1)
                | (u32::from(ghost.row_index.is_some()) << 2);
            self.ghost_key_data.extend([
                ti,
                tg,
                ki,
                kg,
                ghost.row_index.unwrap_or(u32::MAX),
                flags,
            ]);
        }
        if let Some(rect) = snapshot.selection_rect {
            self.marquee_rect
                .extend([rect.min_x, rect.min_y, rect.max_x, rect.max_y]);
        }
        if let Some(feedback) = drag_feedback {
            let (floats, words) = encode_drag_feedback(feedback);
            self.drag_feedback.extend(floats);
            self.drag_feedback_data.extend(words);
        }
    }
}

fn clip_data_words(clip: &VisibleClip, offset: u32, len: u32) -> [u32; 12] {
    let [ti, tg] = id_words(clip.track_id.raw());
    let [ci, cg] = id_words(clip.clip_id.raw());
    let loop_mode = match clip.loop_mode {
        ClipLoopMode::Clamp => 0,
        ClipLoopMode::Loop => 1,
        ClipLoopMode::PingPong => 2,
    };
    let [lo, hi] = u64_words(clip.payload.0);
    let flags = u32::from(clip.has_warp) << 2;
    [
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
    ]
}

fn encode_single_fade(fade: Option<VisibleClipFade>) -> ([f32; 4], u32) {
    let Some(fade) = fade else {
        return ([0.0; 4], 0);
    };
    let (curve_code, exponent) = fade_curve_code_and_exp(fade.envelope.curve);
    let flags = 1u32 | (u32::from(fade.handle_visible) << 1) | (curve_code << 4);
    ([fade.x0, fade.x1, fade.handle_x, exponent], flags)
}

fn encode_clip_fades(clip: &VisibleClip) -> ([f32; 8], [u32; 2]) {
    let ([ix0, ix1, ihx, iexp], iflags) = encode_single_fade(clip.fade_in);
    let ([ox0, ox1, ohx, oexp], oflags) = encode_single_fade(clip.fade_out);
    ([ix0, ix1, ihx, iexp, ox0, ox1, ohx, oexp], [iflags, oflags])
}

fn fade_curve_code_and_exp(curve: FadeCurve) -> (u32, f32) {
    match curve {
        FadeCurve::Linear => (0, 0.0),
        FadeCurve::SmoothStep => (1, 0.0),
        FadeCurve::CubicBezier { .. } => (2, 0.0),
        FadeCurve::Exponential { exponent } => (3, exponent as f32),
    }
}

fn media_segment_words(segment: &dopesheet::view::VisibleClipMediaSegment) -> [u32; 11] {
    let s = real_words(segment.source_start_tick);
    let e = real_words(segment.source_end_tick);
    let l = u64_words(segment.lap as u64);
    [
        s[0],
        s[1],
        s[2],
        s[3],
        e[0],
        e[1],
        e[2],
        e[3],
        l[0],
        l[1],
        u32::from(segment.reversed),
    ]
}

fn crossfade_data_words(fade: &VisibleCrossfade) -> [u32; 5] {
    let [ti, tg] = id_words(fade.track_id.raw());
    let [fi, fg] = id_words(fade.transition_id.raw());
    [
        ti,
        tg,
        fi,
        fg,
        u32::from(fade.curve == TransitionCurve::SmoothStep),
    ]
}

fn crossfade_envelope_words(fade: &VisibleCrossfade) -> [u32; 17] {
    let phase = fade.envelope.phase;
    let (kind, params) = match phase.curve {
        FadeCurve::Linear => (0, [0.; 4]),
        FadeCurve::SmoothStep => (1, [0.; 4]),
        FadeCurve::CubicBezier { x1, y1, x2, y2 } => (2, [x1, y1, x2, y2]),
        FadeCurve::Exponential { exponent } => (3, [exponent, 0., 0., 0.]),
    };
    let [ri, rg] = id_words(fade.envelope.rising_clip.raw());
    let [ps0, ps1] = tick_words(phase.start);
    let [pd0, pd1] = tick_words(phase.duration);
    let [vo0, vo1] = tick_words(fade.visible_offset);
    let [p00, p01] = u64_words(params[0].to_bits());
    let [p10, p11] = u64_words(params[1].to_bits());
    let [p20, p21] = u64_words(params[2].to_bits());
    let [p30, p31] = u64_words(params[3].to_bits());
    [
        ri, rg, ps0, ps1, pd0, pd1, vo0, vo1, kind, p00, p01, p10, p11, p20, p21, p30, p31,
    ]
}

fn marker_data_words(
    marker: &dopesheet::view::VisibleMarker,
    range: bool,
    offset: u32,
    len: u32,
) -> [u32; 11] {
    let [ti, tg] = id_words(marker.track_id.raw());
    let [mi, mg] = id_words(marker.marker_id.raw());
    let [lo, hi] = u64_words(marker.payload.0);
    [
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
    ]
}

fn clamp_i128_tick(delta: i128) -> Tick {
    Tick(delta.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64)
}

fn encode_drag_feedback(feedback: ActiveDragFeedback) -> ([f32; 6], [u32; 6]) {
    let [ax, ay] = feedback.anchor_px;
    let mut floats = [ax, ay, 0.0, 0.0, 0.0, 0.0];
    let mut kind_code = 0u32;
    let mut flags = 0u32;
    let mut tick0 = Tick::ZERO;
    let mut tick1 = Tick::ZERO;
    match feedback.kind {
        DragFeedbackKind::MoveKeys {
            delta_ticks,
            delta_value,
        } => {
            kind_code = 1;
            flags = u32::from(delta_value.is_some());
            tick0 = clamp_i128_tick(delta_ticks);
            floats[2] = delta_value.unwrap_or(0.0) as f32;
        }
        DragFeedbackKind::Tangent { side, dt, dv } => {
            kind_code = 2;
            flags = u32::from(side == TangentSide::Outgoing);
            floats[2] = dt as f32;
            floats[3] = dv as f32;
        }
        DragFeedbackKind::ScaleTime { pivot, factor } => {
            kind_code = 3;
            tick0 = pivot;
            floats[2] = factor as f32;
        }
        DragFeedbackKind::ScaleValue { pivot, factor } => {
            kind_code = 4;
            floats[2] = pivot as f32;
            floats[3] = factor as f32;
        }
        DragFeedbackKind::SkewTime { delta_ticks } => {
            kind_code = 5;
            tick0 = clamp_i128_tick(delta_ticks);
        }
        DragFeedbackKind::SkewValue { delta_value } => {
            kind_code = 6;
            floats[2] = delta_value as f32;
        }
        DragFeedbackKind::Breakdown { factor } => {
            kind_code = 7;
            floats[2] = factor as f32;
        }
        DragFeedbackKind::MoveMarkers { delta_ticks } => {
            kind_code = 8;
            tick0 = clamp_i128_tick(delta_ticks);
        }
        DragFeedbackKind::TrimMarker {
            delta_ticks,
            duration,
        } => {
            kind_code = 9;
            tick0 = clamp_i128_tick(delta_ticks);
            tick1 = duration;
        }
        DragFeedbackKind::Clip {
            delta_ticks,
            duration,
            feasibility,
            clamped_min,
            clamped_max,
            ..
        } => {
            kind_code = 10;
            flags = u32::from(clamped_min)
                | (u32::from(clamped_max) << 1)
                | (u32::from(feasibility.min_blocker.is_some()) << 2)
                | (u32::from(feasibility.max_blocker.is_some()) << 3);
            tick0 = clamp_i128_tick(delta_ticks);
            tick1 = duration;
        }
        DragFeedbackKind::ClipFade {
            side,
            duration,
            curve,
        } => {
            kind_code = 11;
            let (curve_code, exp) = fade_curve_code_and_exp(curve);
            flags = u32::from(side == FadeSide::Outgoing) | (curve_code << 4);
            tick0 = duration;
            floats[2] = exp;
        }
        DragFeedbackKind::LoopRange { start, end } => {
            kind_code = 12;
            tick0 = start;
            tick1 = end;
        }
        _ => {}
    }
    let [t0_lo, t0_hi] = tick_words(tick0);
    let [t1_lo, t1_hi] = tick_words(tick1);
    (floats, [kind_code, flags, t0_lo, t0_hi, t1_lo, t1_hi])
}

fn channel_role_code(role: Option<ChannelRole>) -> u32 {
    match role {
        None => 0,
        Some(ChannelRole::AxisX) => 1,
        Some(ChannelRole::AxisY) => 2,
        Some(ChannelRole::AxisZ) => 3,
        Some(ChannelRole::AxisW) => 4,
        Some(ChannelRole::ColorR) => 5,
        Some(ChannelRole::ColorG) => 6,
        Some(ChannelRole::ColorB) => 7,
        Some(ChannelRole::ColorA) => 8,
    }
}

fn tangent_mode_code(mode: TangentMode) -> u32 {
    match mode {
        TangentMode::AutoClamped => 0,
        TangentMode::Auto => 1,
        TangentMode::Vector => 2,
        TangentMode::Aligned => 3,
        TangentMode::Free => 4,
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
            u32::from(side == FadeSide::Outgoing),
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
        HoverTarget::MarkerEdge {
            track_id,
            marker_id,
            is_end,
        } => (10, track_id, id_words(marker_id.raw()), u32::from(is_end)),
        HoverTarget::ClipWarpKey {
            track_id, clip_id, ..
        } => (11, track_id, id_words(clip_id.raw()), 0),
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
