use alloc::{format, string::String, vec::Vec};

use serde_json::{Value, json};

use crate::{
    FrameRate, Tick, TrackId,
    model::{Clip, ClipTimeWarp, ClipTrack, TimelineDoc, TrackKind, TransitionCurve},
};

use super::{
    COLORS, DiagnosticKind, ExportReport, MarkerScope, Offsets, OtioMetadata, Result, add,
    core_error, diagnostic, invalid, sub, time,
};

pub(super) fn timeline(
    doc: &TimelineDoc,
    metadata: Option<&OtioMetadata>,
) -> Result<(String, ExportReport)> {
    let mut exporter = Exporter {
        doc,
        metadata,
        report: ExportReport::default(),
        tick_rate: doc.timebase().ticks_per_second,
        display_rate: doc.timebase().frame_rate,
    };
    let mut plans = Vec::new();
    let mut marker_tracks = Vec::new();
    let tree = doc.track_tree();
    let mut stack: Vec<_> = tree.roots().iter().rev().copied().collect();
    while let Some(id) = stack.pop() {
        let entry = tree
            .get(id)
            .ok_or_else(|| invalid("$", "missing document track"))?;
        let path = format!("track {id:?}");
        match entry.kind() {
            TrackKind::Clip(track) => plans.push(exporter.plan_track(id, track, &path)?),
            TrackKind::Marker(_) => marker_tracks.push(id),
            TrackKind::Group => {
                exporter.warn(
                    DiagnosticKind::UnsupportedProperty,
                    &path,
                    "flattened track group",
                );
                stack.extend(entry.children().iter().rev().copied());
            }
            TrackKind::Curve(_) | TrackKind::Quat(_) | TrackKind::Discrete(_) => {
                exporter.warn(
                    DiagnosticKind::UnsupportedItem,
                    &path,
                    "omitted animated key track",
                );
            }
        }
        if entry.properties().flags.bits() != 0 || entry.properties().binding.is_some() {
            exporter.warn(
                DiagnosticKind::UnsupportedProperty,
                &path,
                "omitted document track flags or binding",
            );
        }
    }

    let origin = plans
        .iter()
        .filter_map(|plan| plan.clips.first().map(|clip| clip.cut_start))
        .fold(
            metadata.map_or(Tick::ZERO, |metadata| metadata.origin),
            Tick::min,
        );
    let mut tracks = Vec::new();
    let mut scopes = ScopeMarkers {
        tracks: marker_tracks,
        metadata,
    };
    for plan in plans {
        tracks.push(exporter.track(plan, origin, &mut scopes)?);
    }
    let mut stack_markers =
        exporter.markers(scopes.take(MarkerScope::Stack), i128::from(origin.0))?;
    let timeline_markers =
        exporter.markers(scopes.take(MarkerScope::Timeline), i128::from(origin.0))?;
    if !timeline_markers.is_empty() {
        exporter.warn(
            DiagnosticKind::MarkerScopeChanged,
            "$.tracks",
            "moved timeline-level markers to the root stack",
        );
        stack_markers.extend(timeline_markers);
    }
    for id in scopes.tracks {
        if metadata.is_some_and(|meta| meta.marker_scopes.contains_key(&id)) {
            exporter.warn(
                DiagnosticKind::MarkerScopeChanged,
                &format!("track {id:?}"),
                "marker owner was removed; exported a marker track",
            );
        }
        let entry = doc
            .track(id)
            .ok_or_else(|| invalid("$", "missing marker track"))?;
        tracks.push(json!({
            "OTIO_SCHEMA": "Track.1", "name": entry.properties().name, "kind": "Video",
            "children": [], "source_range": null, "effects": [],
            "markers": exporter.markers([id], i128::from(origin.0))?, "metadata": {"dopesheet": {"marker_track": true}},
        }));
    }
    let origin_metadata = if origin == Tick::ZERO {
        json!({})
    } else {
        json!({"dopesheet": {"origin": exporter.time(origin, exporter.display_rate, "$.metadata.dopesheet.origin")}})
    };
    let value = json!({
        "OTIO_SCHEMA": "Timeline.1", "name": metadata.map_or("", |meta| meta.timeline_name.as_str()),
        "global_start_time": metadata.and_then(|meta| meta.global_start_time.as_ref()),
        "metadata": origin_metadata,
        "tracks": {"OTIO_SCHEMA": "Stack.1", "name": "tracks", "children": tracks,
            "source_range": null, "effects": [], "markers": stack_markers, "metadata": {}},
    });
    Ok((
        serde_json::to_string_pretty(&value).map_err(super::OtioError::Json)?,
        exporter.report,
    ))
}

struct Exporter<'a> {
    doc: &'a TimelineDoc,
    metadata: Option<&'a OtioMetadata>,
    report: ExportReport,
    tick_rate: i64,
    display_rate: FrameRate,
}

struct TrackPlan<'a> {
    id: TrackId,
    clips: Vec<ClipPlan<'a>>,
}

struct ClipPlan<'a> {
    clip: &'a Clip,
    cut_start: Tick,
    cut_end: Tick,
    before: Option<Transition>,
    crossfade: bool,
    fade_out: Option<Transition>,
}

#[derive(Clone, Copy)]
struct Transition {
    offsets: Offsets,
    curve: TransitionCurve,
}

struct ScopeMarkers<'a> {
    tracks: Vec<TrackId>,
    metadata: Option<&'a OtioMetadata>,
}

impl ScopeMarkers<'_> {
    fn take(&mut self, scope: MarkerScope) -> impl Iterator<Item = TrackId> + '_ {
        let metadata = self.metadata;
        self.tracks.extract_if(.., move |id| {
            metadata.and_then(|meta| meta.marker_scopes.get(id)) == Some(&scope)
        })
    }
}

impl<'a> Exporter<'a> {
    fn plan_track(&mut self, id: TrackId, track: &ClipTrack, path: &str) -> Result<TrackPlan<'a>> {
        let clips = track
            .clips()
            .iter()
            .map(|&id| {
                self.doc
                    .clip(id)
                    .ok_or_else(|| invalid(path, "missing document clip"))
            })
            .collect::<Result<Vec<_>>>()?;
        let mut overlaps = Vec::with_capacity(clips.len());
        overlaps.push(None);
        for pair in clips.windows(2) {
            overlaps.push(self.overlap(id, pair[0], pair[1], path)?);
        }
        let mut plans = Vec::with_capacity(clips.len());
        for (index, &clip) in clips.iter().enumerate() {
            let item_path = format!("clip {:?}", clip.id);
            let previous = overlaps[index];
            let next = overlaps.get(index + 1).copied().flatten();
            let fade_in = self.fade(clip, previous.is_some(), true, &item_path);
            let mut fade_out = self.fade(clip, next.is_some(), false, &item_path);
            if fade_in.is_some()
                && fade_out.is_some()
                && i128::from(clip.fade_in.0) + i128::from(clip.fade_out.0)
                    > i128::from(clip.duration.0)
            {
                self.warn(
                    DiagnosticKind::UnsupportedEffect,
                    &item_path,
                    "omitted fade-out overlapping the fade-in",
                );
                fade_out = None;
            }
            let before = previous.or(fade_in);
            let after = next.or(fade_out);
            let end = clip
                .range()
                .map_err(|error| core_error(&item_path, error))?
                .end();
            let cut_start = add(
                clip.start,
                before.map_or(Tick::ZERO, |t| t.offsets.before),
                &item_path,
            )?;
            let cut_end = sub(
                end,
                after.map_or(Tick::ZERO, |t| t.offsets.after),
                &item_path,
            )?;
            if cut_end <= cut_start {
                return Err(invalid(
                    &item_path,
                    "transition cuts leave no positive-duration clip body",
                ));
            }
            plans.push(ClipPlan {
                clip,
                cut_start,
                cut_end,
                before,
                crossfade: previous.is_some(),
                fade_out,
            });
        }
        Ok(TrackPlan { id, clips: plans })
    }

    fn overlap(
        &mut self,
        track: TrackId,
        left: &Clip,
        right: &Clip,
        path: &str,
    ) -> Result<Option<Transition>> {
        let left_end = left.range().map_err(|error| core_error(path, error))?.end();
        if right.start >= left_end {
            return Ok(None);
        }
        let right_end = right
            .range()
            .map_err(|error| core_error(path, error))?
            .end();
        if right_end < left_end || right.start == left.start {
            return Err(invalid(
                path,
                "nested or simultaneous clip starts cannot be serialized as a sequential OTIO cut",
            ));
        }
        let edge = self
            .doc
            .crossfade(track, left.id, right.id)
            .ok_or_else(|| invalid(path, "overlap is missing its crossfade"))?;
        let duration = sub(left_end, right.start, path)?;
        let offsets = self
            .metadata
            .and_then(|meta| meta.crossfades.get(&edge.id).copied())
            .filter(|offsets| offsets.duration(path).is_ok_and(|saved| saved == duration));
        let offsets = if let Some(offsets) = offsets {
            offsets
        } else {
            self.warn(
                DiagnosticKind::TransitionCutReconstructed,
                path,
                format!("placed the cut at the midpoint of crossfade {:?}", edge.id),
            );
            let before = Tick(duration.0 / 2);
            Offsets {
                before,
                after: sub(duration, before, path)?,
            }
        };
        Ok(Some(Transition {
            offsets,
            curve: edge.curve,
        }))
    }

    fn fade(
        &mut self,
        clip: &Clip,
        crossfade: bool,
        incoming: bool,
        path: &str,
    ) -> Option<Transition> {
        let duration = if incoming {
            clip.fade_in
        } else {
            clip.fade_out
        };
        if duration == Tick::ZERO {
            return None;
        }
        if crossfade {
            self.warn(
                DiagnosticKind::UnsupportedEffect,
                path,
                "omitted clip fade on a crossfade edge",
            );
            return None;
        }
        let saved = self.metadata.and_then(|meta| {
            if incoming {
                meta.fade_ins.get(&clip.id)
            } else {
                meta.fade_outs.get(&clip.id)
            }
        });
        let offsets = saved
            .copied()
            .filter(|offsets| offsets.duration(path).is_ok_and(|old| old == duration))
            .unwrap_or({
                if incoming {
                    Offsets {
                        before: Tick::ZERO,
                        after: duration,
                    }
                } else {
                    Offsets {
                        before: duration,
                        after: Tick::ZERO,
                    }
                }
            });
        Some(Transition {
            offsets,
            curve: TransitionCurve::Linear,
        })
    }

    fn track(
        &mut self,
        plan: TrackPlan<'_>,
        origin: Tick,
        scopes: &mut ScopeMarkers<'_>,
    ) -> Result<Value> {
        let id = plan.id;
        let path = format!("track {id:?}");
        let entry = self
            .doc
            .track(id)
            .ok_or_else(|| invalid(&path, "missing document track"))?;
        let mut cursor = origin;
        let mut children = Vec::new();
        for clip in plan.clips {
            let gap = sub(clip.cut_start, cursor, &path)?;
            if gap < Tick::ZERO {
                return Err(invalid(&path, "transition cut order reverses the track"));
            }
            if gap > Tick::ZERO
                || children
                    .last()
                    .is_some_and(|item| super::schema(item) == "Transition")
                || (!clip.crossfade && clip.before.is_some())
            {
                children.push(self.gap(gap, &path));
            }
            if let Some(transition) = clip.before {
                children.push(self.transition(transition, &path));
            }
            children.push(self.clip(&clip, scopes)?);
            cursor = clip.cut_end;
            if let Some(transition) = clip.fade_out {
                children.push(self.transition(transition, &path));
            }
        }
        let track_end = self
            .metadata
            .and_then(|meta| meta.track_ends.get(&id))
            .copied()
            .unwrap_or(cursor);
        if track_end > cursor {
            children.push(self.gap(sub(track_end, cursor, &path)?, &path));
        } else if children
            .last()
            .is_some_and(|item| super::schema(item) == "Transition")
        {
            children.push(self.gap(Tick::ZERO, &path));
        }
        let kind = self
            .metadata
            .and_then(|meta| meta.track_kinds.get(&id))
            .map_or("Video", String::as_str);
        Ok(json!({
            "OTIO_SCHEMA": "Track.1", "name": entry.properties().name, "kind": kind,
            "children": children, "source_range": null, "effects": [], "metadata": {},
            "markers": self.markers(scopes.take(MarkerScope::Track(id)), i128::from(origin.0))?,
        }))
    }

    #[allow(clippy::float_cmp)]
    fn clip(&mut self, plan: &ClipPlan<'_>, scopes: &mut ScopeMarkers<'_>) -> Result<Value> {
        let clip = plan.clip;
        let path = format!("clip {:?}", clip.id);
        let is_unit_linear = matches!(clip.time_warp, ClipTimeWarp::Linear(1.0));
        if !is_unit_linear {
            self.warn(
                DiagnosticKind::UnsupportedEffect,
                &path,
                "omitted clip time warp or phase offset",
            );
        }
        if clip.link_group.is_some() {
            self.warn(
                DiagnosticKind::UnsupportedProperty,
                &path,
                "omitted clip link group",
            );
        }
        let phase = if is_unit_linear {
            clip.warp_phase_offset
        } else {
            Tick::ZERO
        };
        let source_i128 = i128::from(clip.source_in.0)
            + i128::from(phase.0)
            + plan.cut_start.diff_i128(clip.start);
        let source = super::narrow(source_i128, &path)?;
        let duration = sub(plan.cut_end, plan.cut_start, &path)?;
        let range = self.range(source, duration, clip.source_rate, &path);
        let media = self.metadata.and_then(|meta| meta.media.get(&clip.id));
        let active = media
            .and_then(|media| media.active_media_reference_key.as_deref())
            .unwrap_or("DEFAULT_MEDIA");
        let mut references = media
            .and_then(|media| media.media_references.as_ref())
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let reference = references.entry(String::from(active)).or_insert_with(|| {
            media.and_then(|media| media.media_reference.clone()).filter(Value::is_object)
                .unwrap_or_else(|| json!({"OTIO_SCHEMA": "MissingReference.1", "name": "", "metadata": {}, "available_range": null}))
        });
        if let Some(available) = clip.available_range
            && let Some(reference) = reference.as_object_mut()
        {
            reference.insert(
                String::from("available_range"),
                self.range(
                    available.start(),
                    available.duration(),
                    clip.source_rate,
                    &path,
                ),
            );
        }
        let marker_base = plan.cut_start.diff_i128(source);
        Ok(json!({
            "OTIO_SCHEMA": "Clip.2", "name": media.map_or("", |media| media.name.as_str()),
            "source_range": range, "effects": [],
            "media_references": references, "active_media_reference_key": active,
            "markers": self.markers(scopes.take(MarkerScope::Clip(clip.id)), marker_base)?,
            "metadata": {"dopesheet": {"source_rate": clip.source_rate, "payload": clip.payload.0}},
        }))
    }

    fn gap(&mut self, duration: Tick, path: &str) -> Value {
        json!({"OTIO_SCHEMA": "Gap.1", "name": "", "source_range": self.range(Tick::ZERO, duration, self.display_rate, path),
            "effects": [], "markers": [], "metadata": {}})
    }

    fn transition(&mut self, transition: Transition, path: &str) -> Value {
        let metadata = match transition.curve {
            TransitionCurve::Linear => json!({}),
            TransitionCurve::SmoothStep => {
                self.warn(
                    DiagnosticKind::UnsupportedTransition,
                    path,
                    "OTIO dissolve is linear; stored smooth-step in dopesheet metadata",
                );
                json!({"dopesheet": {"curve": "smooth_step"}})
            }
        };
        json!({"OTIO_SCHEMA": "Transition.1", "name": "Dissolve", "transition_type": "SMPTE_Dissolve",
            "in_offset": self.time(transition.offsets.before, self.display_rate, path),
            "out_offset": self.time(transition.offsets.after, self.display_rate, path), "metadata": metadata})
    }

    fn markers(
        &mut self,
        ids: impl IntoIterator<Item = TrackId>,
        base: i128,
    ) -> Result<Vec<Value>> {
        let mut values = Vec::new();
        for id in ids {
            let entry = self
                .doc
                .track(id)
                .ok_or_else(|| invalid("$", "missing marker track"))?;
            let TrackKind::Marker(track) = entry.kind() else {
                continue;
            };
            for &id in track.markers() {
                let path = format!("marker {id:?}");
                let marker = self
                    .doc
                    .marker(id)
                    .ok_or_else(|| invalid(&path, "missing document marker"))?;
                let start = super::narrow(i128::from(marker.range.start().0) - base, &path)?;
                let color = COLORS.get(marker.color_token as usize).unwrap_or(&"RED");
                values.push(json!({
                    "OTIO_SCHEMA": "Marker.2", "name": marker.label, "color": color,
                    "marked_range": self.range(start, marker.range.duration(), self.display_rate, &path),
                    "metadata": {"dopesheet": {"payload": marker.payload.0, "color_token": marker.color_token}},
                }));
            }
        }
        Ok(values)
    }

    fn range(&mut self, start: Tick, duration: Tick, rate: FrameRate, path: &str) -> Value {
        json!({"OTIO_SCHEMA": "TimeRange.1", "start_time": self.time(start, rate, path), "duration": self.time(duration, rate, path)})
    }

    fn time(&mut self, tick: Tick, rate: FrameRate, path: &str) -> Value {
        let value = time::write(tick, self.tick_rate, rate);
        if value["value"]
            .as_i64()
            .is_some_and(|integer| integer as f64 as i128 != i128::from(integer))
        {
            self.warn(
                DiagnosticKind::RoundedTime,
                path,
                "OTIO readers using binary64 can round this integer time",
            );
        }
        value
    }

    fn warn(&mut self, kind: DiagnosticKind, path: &str, message: impl Into<String>) {
        diagnostic(&mut self.report.diagnostics, kind, path, message);
    }
}
