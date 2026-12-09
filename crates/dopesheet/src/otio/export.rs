use alloc::{collections::BTreeMap, format, string::String, vec::Vec};

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::{
    ClipId, FrameRate, Tick, TrackId,
    model::{Clip, ClipTimeWarp, ClipTrack, TimelineDoc, TrackKind, TransitionCurve},
};

use super::{
    COLORS, DiagnosticKind, ExportReport, MarkerScope, Offsets, OtioMetadata, Result, core_error,
    diagnostic, invalid, sub,
    time::{self, RationalTimeJson},
};

#[derive(Serialize)]
struct EmptyObj {}

#[derive(Serialize)]
struct TimeRangeJson {
    #[serde(rename = "OTIO_SCHEMA")]
    schema: &'static str,
    start_time: RationalTimeJson,
    duration: RationalTimeJson,
}

#[derive(Serialize)]
struct OriginDopesheetMeta {
    origin: RationalTimeJson,
}

#[derive(Serialize)]
#[serde(untagged)]
enum OriginMetadataJson {
    Empty(EmptyObj),
    WithOrigin { dopesheet: OriginDopesheetMeta },
}

#[derive(Serialize)]
struct MarkerTrackDopesheetMeta {
    marker_track: bool,
}

#[derive(Serialize)]
#[serde(untagged)]
enum TrackMetadataJson {
    Empty(EmptyObj),
    MarkerTrack { dopesheet: MarkerTrackDopesheetMeta },
}

#[derive(Serialize)]
struct TransitionDopesheetMeta {
    curve: &'static str,
}

#[derive(Serialize)]
#[serde(untagged)]
enum TransitionMetadataJson {
    Empty(EmptyObj),
    SmoothStep { dopesheet: TransitionDopesheetMeta },
}

#[derive(Serialize)]
struct ClipDopesheetMeta {
    source_rate: FrameRate,
    payload: u64,
}

#[derive(Serialize)]
struct ClipMetadataJson {
    dopesheet: ClipDopesheetMeta,
}

#[derive(Serialize)]
struct MarkerDopesheetMeta {
    payload: u64,
    color_token: u32,
}

#[derive(Serialize)]
struct MarkerMetadataJson {
    dopesheet: MarkerDopesheetMeta,
}

#[derive(Serialize)]
struct MarkerJson<'a> {
    #[serde(rename = "OTIO_SCHEMA")]
    schema: &'static str,
    name: &'a str,
    color: &'static str,
    marked_range: TimeRangeJson,
    metadata: MarkerMetadataJson,
}

#[derive(Serialize)]
struct MissingReferenceJson {
    #[serde(rename = "OTIO_SCHEMA")]
    schema: &'static str,
    name: &'static str,
    metadata: EmptyObj,
    available_range: Option<TimeRangeJson>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum MediaReferencesJson {
    DefaultMissing {
        #[serde(rename = "DEFAULT_MEDIA")]
        default_media: MissingReferenceJson,
    },
    Custom(Map<String, Value>),
}

#[derive(Serialize)]
struct GapJson {
    #[serde(rename = "OTIO_SCHEMA")]
    schema: &'static str,
    name: &'static str,
    source_range: TimeRangeJson,
    effects: [(); 0],
    markers: [(); 0],
    metadata: EmptyObj,
}

#[derive(Serialize)]
struct TransitionJson {
    #[serde(rename = "OTIO_SCHEMA")]
    schema: &'static str,
    name: &'static str,
    transition_type: &'static str,
    in_offset: RationalTimeJson,
    out_offset: RationalTimeJson,
    metadata: TransitionMetadataJson,
}

#[derive(Serialize)]
struct ClipJson<'a> {
    #[serde(rename = "OTIO_SCHEMA")]
    schema: &'static str,
    name: &'a str,
    source_range: TimeRangeJson,
    effects: [(); 0],
    media_references: MediaReferencesJson,
    active_media_reference_key: &'a str,
    markers: Vec<MarkerJson<'a>>,
    metadata: ClipMetadataJson,
}

#[derive(Serialize)]
#[serde(untagged)]
enum TrackItemJson<'a> {
    Gap(GapJson),
    Transition(TransitionJson),
    Clip(ClipJson<'a>),
}

#[derive(Serialize)]
struct TrackJson<'a> {
    #[serde(rename = "OTIO_SCHEMA")]
    schema: &'static str,
    name: &'a str,
    kind: &'a str,
    children: Vec<TrackItemJson<'a>>,
    source_range: Option<()>,
    effects: [(); 0],
    markers: Vec<MarkerJson<'a>>,
    metadata: TrackMetadataJson,
}

#[derive(Serialize)]
struct StackJson<'a> {
    #[serde(rename = "OTIO_SCHEMA")]
    schema: &'static str,
    name: &'static str,
    children: Vec<TrackJson<'a>>,
    source_range: Option<()>,
    effects: [(); 0],
    markers: Vec<MarkerJson<'a>>,
    metadata: EmptyObj,
}

#[derive(Serialize)]
struct TimelineJson<'a> {
    #[serde(rename = "OTIO_SCHEMA")]
    schema: &'static str,
    name: &'a str,
    global_start_time: Option<&'a Value>,
    metadata: OriginMetadataJson,
    tracks: StackJson<'a>,
}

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
        match entry.kind() {
            TrackKind::Clip(track) => plans.push(exporter.plan_track(id, track)?),
            TrackKind::Marker(_) => marker_tracks.push(id),
            TrackKind::Group => {
                let path = format!("track {id:?}");
                exporter.warn(
                    DiagnosticKind::UnsupportedProperty,
                    &path,
                    "flattened track group",
                );
                stack.extend(entry.children().iter().rev().copied());
            }
            TrackKind::Curve(_) | TrackKind::Quat(_) | TrackKind::Discrete(_) => {
                let path = format!("track {id:?}");
                exporter.warn(
                    DiagnosticKind::UnsupportedItem,
                    &path,
                    "omitted animated key track",
                );
            }
        }
        if entry.properties().flags.bits() != 0 || entry.properties().binding.is_some() {
            let path = format!("track {id:?}");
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
    let mut tracks = Vec::with_capacity(plans.len() + marker_tracks.len());
    let mut scopes = ScopeMarkers::new(marker_tracks, metadata);
    for plan in plans {
        tracks.push(exporter.track(plan, origin, &mut scopes)?);
    }
    let mut stack_markers = exporter.markers(scopes.take_stack(), i128::from(origin.0))?;
    let timeline_markers = exporter.markers(scopes.take_timeline(), i128::from(origin.0))?;
    if !timeline_markers.is_empty() {
        exporter.warn(
            DiagnosticKind::MarkerScopeChanged,
            "$.tracks",
            "moved timeline-level markers to the root stack",
        );
        stack_markers.extend(timeline_markers);
    }
    for (id, was_scoped) in scopes.into_remaining() {
        if was_scoped {
            let path = format!("track {id:?}");
            exporter.warn(
                DiagnosticKind::MarkerScopeChanged,
                &path,
                "marker owner was removed; exported a marker track",
            );
        }
        let entry = doc
            .track(id)
            .ok_or_else(|| invalid("$", "missing marker track"))?;
        tracks.push(TrackJson {
            schema: "Track.1",
            name: entry.properties().name.as_str(),
            kind: "Video",
            children: Vec::new(),
            source_range: None,
            effects: [],
            markers: exporter.markers([id], i128::from(origin.0))?,
            metadata: TrackMetadataJson::MarkerTrack {
                dopesheet: MarkerTrackDopesheetMeta { marker_track: true },
            },
        });
    }
    let origin_metadata = if origin == Tick::ZERO {
        OriginMetadataJson::Empty(EmptyObj {})
    } else {
        OriginMetadataJson::WithOrigin {
            dopesheet: OriginDopesheetMeta {
                origin: exporter.time(origin, exporter.display_rate, || {
                    String::from("$.metadata.dopesheet.origin")
                }),
            },
        }
    };
    let timeline = TimelineJson {
        schema: "Timeline.1",
        name: metadata.map_or("", |meta| meta.timeline_name.as_str()),
        global_start_time: metadata.and_then(|meta| meta.global_start_time.as_ref()),
        metadata: origin_metadata,
        tracks: StackJson {
            schema: "Stack.1",
            name: "tracks",
            children: tracks,
            source_range: None,
            effects: [],
            markers: stack_markers,
            metadata: EmptyObj {},
        },
    };
    Ok((
        serde_json::to_string_pretty(&timeline).map_err(super::OtioError::Json)?,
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

/// Pre-indexed marker track scopes avoiding `O(clips * marker_tracks)` scans during export.
struct ScopeMarkers {
    timeline: Vec<TrackId>,
    stack: Vec<TrackId>,
    by_track: BTreeMap<TrackId, Vec<(usize, TrackId)>>,
    by_clip: BTreeMap<ClipId, Vec<(usize, TrackId)>>,
    unscoped: Vec<(usize, TrackId)>,
}

impl ScopeMarkers {
    fn new(tracks: Vec<TrackId>, metadata: Option<&OtioMetadata>) -> Self {
        let mut indexed = Self {
            timeline: Vec::new(),
            stack: Vec::new(),
            by_track: BTreeMap::new(),
            by_clip: BTreeMap::new(),
            unscoped: Vec::new(),
        };
        for (order, id) in tracks.into_iter().enumerate() {
            match metadata.and_then(|meta| meta.marker_scopes.get(&id).copied()) {
                Some(MarkerScope::Timeline) => indexed.timeline.push(id),
                Some(MarkerScope::Stack) => indexed.stack.push(id),
                Some(MarkerScope::Track(owner)) => {
                    indexed.by_track.entry(owner).or_default().push((order, id));
                }
                Some(MarkerScope::Clip(owner)) => {
                    indexed.by_clip.entry(owner).or_default().push((order, id));
                }
                None => indexed.unscoped.push((order, id)),
            }
        }
        indexed
    }

    fn take_stack(&mut self) -> Vec<TrackId> {
        core::mem::take(&mut self.stack)
    }

    fn take_timeline(&mut self) -> Vec<TrackId> {
        core::mem::take(&mut self.timeline)
    }

    fn take_track(&mut self, id: TrackId) -> Vec<TrackId> {
        self.by_track
            .remove(&id)
            .map_or_else(Vec::new, |v| v.into_iter().map(|(_, tid)| tid).collect())
    }

    fn take_clip(&mut self, id: ClipId) -> Option<Vec<TrackId>> {
        if self.by_clip.is_empty() {
            return None;
        }
        self.by_clip
            .remove(&id)
            .map(|v| v.into_iter().map(|(_, tid)| tid).collect())
    }

    fn into_remaining(self) -> Vec<(TrackId, bool)> {
        let mut rest: Vec<(usize, TrackId, bool)> = self
            .unscoped
            .into_iter()
            .map(|(ord, id)| (ord, id, false))
            .chain(
                self.by_track
                    .into_values()
                    .flatten()
                    .map(|(ord, id)| (ord, id, true)),
            )
            .chain(
                self.by_clip
                    .into_values()
                    .flatten()
                    .map(|(ord, id)| (ord, id, true)),
            )
            .collect();
        rest.sort_unstable_by_key(|&(ord, _, _)| ord);
        rest.into_iter()
            .map(|(_, id, scoped)| (id, scoped))
            .collect()
    }
}

impl<'a> Exporter<'a> {
    fn plan_track(&mut self, id: TrackId, track: &ClipTrack) -> Result<TrackPlan<'a>> {
        let mut clips = Vec::with_capacity(track.clips().len());
        for &clip_id in track.clips() {
            let clip = self
                .doc
                .clip(clip_id)
                .ok_or_else(|| invalid(&format!("track {id:?}"), "missing document clip"))?;
            clips.push(clip);
        }
        let mut overlaps = Vec::with_capacity(clips.len());
        overlaps.push(None);
        for pair in clips.windows(2) {
            overlaps.push(self.overlap(id, pair[0], pair[1])?);
        }
        let mut plans = Vec::with_capacity(clips.len());
        for (index, &clip) in clips.iter().enumerate() {
            let previous = overlaps[index];
            let next = overlaps.get(index + 1).copied().flatten();
            let fade_in = self.fade(clip, previous.is_some(), true);
            let mut fade_out = self.fade(clip, next.is_some(), false);
            if fade_in.is_some()
                && fade_out.is_some()
                && i128::from(clip.fade_in.0) + i128::from(clip.fade_out.0)
                    > i128::from(clip.duration.0)
            {
                let item_path = format!("clip {:?}", clip.id);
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
                .map_err(|error| core_error(&format!("clip {:?}", clip.id), error))?
                .end();
            let Some(cut_start) = clip
                .start
                .checked_add(before.map_or(Tick::ZERO, |t| t.offsets.before))
            else {
                return Err(core_error(
                    &format!("clip {:?}", clip.id),
                    crate::CoreError::ArithmeticOverflow,
                ));
            };
            let Some(cut_end) = end.checked_sub(after.map_or(Tick::ZERO, |t| t.offsets.after))
            else {
                return Err(core_error(
                    &format!("clip {:?}", clip.id),
                    crate::CoreError::ArithmeticOverflow,
                ));
            };
            if cut_end <= cut_start {
                return Err(invalid(
                    &format!("clip {:?}", clip.id),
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

    fn overlap(&mut self, track: TrackId, left: &Clip, right: &Clip) -> Result<Option<Transition>> {
        let left_end = left
            .range()
            .map_err(|error| core_error(&format!("track {track:?}"), error))?
            .end();
        if right.start >= left_end {
            return Ok(None);
        }
        let right_end = right
            .range()
            .map_err(|error| core_error(&format!("track {track:?}"), error))?
            .end();
        if right_end < left_end || right.start == left.start {
            return Err(invalid(
                &format!("track {track:?}"),
                "nested or simultaneous clip starts cannot be serialized as a sequential OTIO cut",
            ));
        }
        let edge = self
            .doc
            .crossfade(track, left.id, right.id)
            .ok_or_else(|| {
                invalid(
                    &format!("track {track:?}"),
                    "overlap is missing its crossfade",
                )
            })?;
        let duration = sub(left_end, right.start, &format!("track {track:?}"))?;
        let offsets = self
            .metadata
            .and_then(|meta| meta.crossfades.get(&edge.id).copied())
            .filter(|offsets| {
                offsets
                    .before
                    .checked_add(offsets.after)
                    .is_some_and(|saved| saved == duration)
            });
        let offsets = if let Some(offsets) = offsets {
            offsets
        } else {
            let path = format!("track {track:?}");
            self.warn(
                DiagnosticKind::TransitionCutReconstructed,
                &path,
                format!("placed the cut at the midpoint of crossfade {:?}", edge.id),
            );
            let before = Tick(duration.0 / 2);
            Offsets {
                before,
                after: sub(duration, before, &path)?,
            }
        };
        Ok(Some(Transition {
            offsets,
            curve: edge.curve,
        }))
    }

    fn fade(&mut self, clip: &Clip, crossfade: bool, incoming: bool) -> Option<Transition> {
        let duration = if incoming {
            clip.fade_in
        } else {
            clip.fade_out
        };
        if duration == Tick::ZERO {
            return None;
        }
        if crossfade {
            let path = format!("clip {:?}", clip.id);
            self.warn(
                DiagnosticKind::UnsupportedEffect,
                &path,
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
            .filter(|offsets| {
                offsets
                    .before
                    .checked_add(offsets.after)
                    .is_some_and(|old| old == duration)
            })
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
        plan: TrackPlan<'a>,
        origin: Tick,
        scopes: &mut ScopeMarkers,
    ) -> Result<TrackJson<'a>> {
        let id = plan.id;
        let entry = self
            .doc
            .track(id)
            .ok_or_else(|| invalid(&format!("track {id:?}"), "missing document track"))?;
        let mut cursor = origin;
        let mut children = Vec::with_capacity(plan.clips.len() * 2);
        for clip in plan.clips {
            let Some(gap) = clip.cut_start.checked_sub(cursor) else {
                return Err(core_error(
                    &format!("track {id:?}"),
                    crate::CoreError::ArithmeticOverflow,
                ));
            };
            if gap < Tick::ZERO {
                return Err(invalid(
                    &format!("track {id:?}"),
                    "transition cut order reverses the track",
                ));
            }
            if gap > Tick::ZERO
                || matches!(children.last(), Some(TrackItemJson::Transition(_)))
                || (!clip.crossfade && clip.before.is_some())
            {
                children.push(TrackItemJson::Gap(
                    self.gap(gap, || format!("track {id:?}")),
                ));
            }
            if let Some(transition) = clip.before {
                children.push(TrackItemJson::Transition(
                    self.transition(transition, || format!("track {id:?}")),
                ));
            }
            children.push(TrackItemJson::Clip(self.clip(&clip, scopes)?));
            cursor = clip.cut_end;
            if let Some(transition) = clip.fade_out {
                children.push(TrackItemJson::Transition(
                    self.transition(transition, || format!("track {id:?}")),
                ));
            }
        }
        let track_end = self
            .metadata
            .and_then(|meta| meta.track_ends.get(&id))
            .copied()
            .unwrap_or(cursor);
        if track_end > cursor {
            let tail = sub(track_end, cursor, &format!("track {id:?}"))?;
            children.push(TrackItemJson::Gap(
                self.gap(tail, || format!("track {id:?}")),
            ));
        } else if matches!(children.last(), Some(TrackItemJson::Transition(_))) {
            children.push(TrackItemJson::Gap(
                self.gap(Tick::ZERO, || format!("track {id:?}")),
            ));
        }
        let kind = self
            .metadata
            .and_then(|meta| meta.track_kinds.get(&id))
            .map_or("Video", String::as_str);
        Ok(TrackJson {
            schema: "Track.1",
            name: entry.properties().name.as_str(),
            kind,
            children,
            source_range: None,
            effects: [],
            markers: self.markers(scopes.take_track(id), i128::from(origin.0))?,
            metadata: TrackMetadataJson::Empty(EmptyObj {}),
        })
    }

    #[allow(clippy::float_cmp)]
    fn clip(&mut self, plan: &ClipPlan<'a>, scopes: &mut ScopeMarkers) -> Result<ClipJson<'a>> {
        let clip = plan.clip;
        let clip_id = clip.id;
        let is_unit_linear = matches!(clip.time_warp, ClipTimeWarp::Linear(1.0));
        if !is_unit_linear {
            let path = format!("clip {clip_id:?}");
            self.warn(
                DiagnosticKind::UnsupportedEffect,
                &path,
                "omitted clip time warp or phase offset",
            );
        }
        if clip.link_group.is_some() {
            let path = format!("clip {clip_id:?}");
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
        let source = i64::try_from(source_i128).map(Tick).map_err(|_| {
            core_error(
                &format!("clip {clip_id:?}"),
                crate::CoreError::ArithmeticOverflow,
            )
        })?;
        let Some(duration) = plan.cut_end.checked_sub(plan.cut_start) else {
            return Err(core_error(
                &format!("clip {clip_id:?}"),
                crate::CoreError::ArithmeticOverflow,
            ));
        };
        let range = self.range(source, duration, clip.source_rate, || {
            format!("clip {clip_id:?}")
        });
        let media = self.metadata.and_then(|meta| meta.media.get(&clip_id));
        let active = media
            .and_then(|media| media.active_media_reference_key.as_deref())
            .unwrap_or("DEFAULT_MEDIA");

        let media_references = if let Some(media) = media {
            let mut references = media
                .media_references
                .as_ref()
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let reference = references.entry(String::from(active)).or_insert_with(|| {
                media
                    .media_reference
                    .clone()
                    .filter(Value::is_object)
                    .unwrap_or_else(|| {
                        json!({
                            "OTIO_SCHEMA": "MissingReference.1",
                            "name": "",
                            "metadata": {},
                            "available_range": null
                        })
                    })
            });
            if let Some(available) = clip.available_range
                && let Some(reference) = reference.as_object_mut()
            {
                let avail_val = self.range_value(
                    available.start(),
                    available.duration(),
                    clip.source_rate,
                    || format!("clip {clip_id:?}"),
                );
                reference.insert(String::from("available_range"), avail_val);
            }
            MediaReferencesJson::Custom(references)
        } else {
            let available_range = clip.available_range.map(|available| {
                self.range(
                    available.start(),
                    available.duration(),
                    clip.source_rate,
                    || format!("clip {clip_id:?}"),
                )
            });
            MediaReferencesJson::DefaultMissing {
                default_media: MissingReferenceJson {
                    schema: "MissingReference.1",
                    name: "",
                    metadata: EmptyObj {},
                    available_range,
                },
            }
        };

        let markers = if let Some(ids) = scopes.take_clip(clip_id) {
            let marker_base = plan.cut_start.diff_i128(source);
            self.markers(ids, marker_base)?
        } else {
            Vec::new()
        };
        Ok(ClipJson {
            schema: "Clip.2",
            name: media.map_or("", |media| media.name.as_str()),
            source_range: range,
            effects: [],
            media_references,
            active_media_reference_key: active,
            markers,
            metadata: ClipMetadataJson {
                dopesheet: ClipDopesheetMeta {
                    source_rate: clip.source_rate,
                    payload: clip.payload.0,
                },
            },
        })
    }

    fn gap(&mut self, duration: Tick, path: impl Fn() -> String) -> GapJson {
        GapJson {
            schema: "Gap.1",
            name: "",
            source_range: self.range(Tick::ZERO, duration, self.display_rate, path),
            effects: [],
            markers: [],
            metadata: EmptyObj {},
        }
    }

    fn transition(&mut self, transition: Transition, path: impl Fn() -> String) -> TransitionJson {
        let metadata = match transition.curve {
            TransitionCurve::Linear => TransitionMetadataJson::Empty(EmptyObj {}),
            TransitionCurve::SmoothStep => {
                let p = path();
                self.warn(
                    DiagnosticKind::UnsupportedTransition,
                    &p,
                    "OTIO dissolve is linear; stored smooth-step in dopesheet metadata",
                );
                TransitionMetadataJson::SmoothStep {
                    dopesheet: TransitionDopesheetMeta {
                        curve: "smooth_step",
                    },
                }
            }
        };
        TransitionJson {
            schema: "Transition.1",
            name: "Dissolve",
            transition_type: "SMPTE_Dissolve",
            in_offset: self.time(transition.offsets.before, self.display_rate, &path),
            out_offset: self.time(transition.offsets.after, self.display_rate, &path),
            metadata,
        }
    }

    fn markers(
        &mut self,
        ids: impl IntoIterator<Item = TrackId>,
        base: i128,
    ) -> Result<Vec<MarkerJson<'a>>> {
        let mut values = Vec::new();
        for id in ids {
            let entry = self
                .doc
                .track(id)
                .ok_or_else(|| invalid("$", "missing marker track"))?;
            let TrackKind::Marker(track) = entry.kind() else {
                continue;
            };
            values.reserve(track.markers().len());
            for &marker_id in track.markers() {
                let marker = self.doc.marker(marker_id).ok_or_else(|| {
                    invalid(&format!("marker {marker_id:?}"), "missing document marker")
                })?;
                let start = i64::try_from(i128::from(marker.range.start().0) - base)
                    .map(Tick)
                    .map_err(|_| {
                        core_error(
                            &format!("marker {marker_id:?}"),
                            crate::CoreError::ArithmeticOverflow,
                        )
                    })?;
                let color = COLORS.get(marker.color_token as usize).unwrap_or(&"RED");
                values.push(MarkerJson {
                    schema: "Marker.2",
                    name: marker.label.as_str(),
                    color,
                    marked_range: self.range(
                        start,
                        marker.range.duration(),
                        self.display_rate,
                        || format!("marker {marker_id:?}"),
                    ),
                    metadata: MarkerMetadataJson {
                        dopesheet: MarkerDopesheetMeta {
                            payload: marker.payload.0,
                            color_token: marker.color_token,
                        },
                    },
                });
            }
        }
        Ok(values)
    }

    fn range(
        &mut self,
        start: Tick,
        duration: Tick,
        rate: FrameRate,
        path: impl Fn() -> String,
    ) -> TimeRangeJson {
        TimeRangeJson {
            schema: "TimeRange.1",
            start_time: self.time(start, rate, &path),
            duration: self.time(duration, rate, &path),
        }
    }

    fn range_value(
        &mut self,
        start: Tick,
        duration: Tick,
        rate: FrameRate,
        path: impl Fn() -> String,
    ) -> Value {
        let (start_val, start_rounded) = time::write_value(start, self.tick_rate, rate);
        if start_rounded {
            let p = path();
            self.warn(
                DiagnosticKind::RoundedTime,
                &p,
                "OTIO readers using binary64 can round this integer time",
            );
        }
        let (dur_val, dur_rounded) = time::write_value(duration, self.tick_rate, rate);
        if dur_rounded {
            let p = path();
            self.warn(
                DiagnosticKind::RoundedTime,
                &p,
                "OTIO readers using binary64 can round this integer time",
            );
        }
        json!({
            "OTIO_SCHEMA": "TimeRange.1",
            "start_time": start_val,
            "duration": dur_val,
        })
    }

    fn time(&mut self, tick: Tick, rate: FrameRate, path: impl Fn() -> String) -> RationalTimeJson {
        let (value, rounded) = time::write_typed(tick, self.tick_rate, rate);
        if rounded {
            let p = path();
            self.warn(
                DiagnosticKind::RoundedTime,
                &p,
                "OTIO readers using binary64 can round this integer time",
            );
        }
        value
    }

    fn warn(&mut self, kind: DiagnosticKind, path: &str, message: impl Into<String>) {
        diagnostic(&mut self.report.diagnostics, kind, path, message);
    }
}
