use alloc::{boxed::Box, collections::BTreeMap, format, string::String, vec, vec::Vec};

use serde::{
    Serialize, Serializer,
    ser::{SerializeSeq, SerializeStruct},
};
use serde_json::{Map, Value, json};

use crate::{
    ClipId, DocId, FLICKS_PER_SECOND, FrameRate, SubSequenceRef, SubSequenceResolver, Tick,
    TickReal, TrackId,
    model::{Clip, ClipTimeWarp, ClipTrack, TimelineDoc, TrackKind, TransitionCurve},
};

use super::{
    COLORS, ClipProperties, DiagnosticKind, ExportReport, MAX_SUBSEQUENCE_DEPTH, MarkerScope,
    Offsets, OtioBundle, OtioMetadata, Result, core_error, diagnostic, invalid, sub,
    time::{self, RationalTimeJson, WarpAnchor},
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
    #[serde(skip_serializing_if = "Option::is_none")]
    envelope: Option<super::DissolveEnvelope>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum TransitionMetadataJson {
    Empty(EmptyObj),
    Extended { dopesheet: TransitionDopesheetMeta },
}

#[derive(Serialize)]
struct ClipDopesheetMeta {
    source_rate: FrameRate,
    payload: u64,
}

#[derive(Serialize)]
struct CanonicalClipMetadata {
    dopesheet: ClipDopesheetMeta,
}

#[derive(Serialize)]
#[serde(untagged)]
enum ClipMetadataJson {
    Empty(EmptyObj),
    Canonical(CanonicalClipMetadata),
    Extended {
        dopesheet: Box<ExtendedClipDopesheetMeta>,
    },
    Preserved(Map<String, Value>),
}

#[derive(Serialize)]
struct ExtendedClipDopesheetMeta {
    #[serde(flatten)]
    clip: ClipDopesheetMeta,
    #[serde(skip_serializing_if = "Option::is_none")]
    warp_anchor: Option<WarpAnchor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<RationalTimeJson>,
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

struct MissingReferenceJson {
    available_range: Option<TimeRangeJson>,
}

impl Serialize for MissingReferenceJson {
    fn serialize<S: Serializer>(&self, serializer: S) -> core::result::Result<S::Ok, S::Error> {
        let mut reference = serializer.serialize_struct("MissingReference", 4)?;
        reference.serialize_field("OTIO_SCHEMA", "MissingReference.1")?;
        reference.serialize_field("name", "")?;
        reference.serialize_field("metadata", &EmptyObj {})?;
        reference.serialize_field("available_range", &self.available_range)?;
        reference.end()
    }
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

struct EffectsJson<'a> {
    speed: f64,
    properties: Option<&'a ClipProperties>,
}

#[derive(Serialize)]
struct TimeWarpJson<'a> {
    #[serde(rename = "OTIO_SCHEMA")]
    schema: &'static str,
    name: &'a str,
    effect_name: &'a str,
    enabled: bool,
    time_scalar: f64,
    metadata: EffectMetadataJson<'a>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum EffectMetadataJson<'a> {
    Empty(EmptyObj),
    Preserved(&'a Value),
}

impl Serialize for EffectsJson<'_> {
    #[allow(clippy::float_cmp)]
    fn serialize<S: Serializer>(&self, serializer: S) -> core::result::Result<S::Ok, S::Error> {
        if self.speed == 1.0 && self.properties.is_none() {
            let empty: [(); 0] = [];
            return empty.serialize(serializer);
        }
        let (original, warp_index) = self.properties.map_or((&[][..], None), |properties| {
            (properties.effects.as_slice(), properties.warp_index)
        });
        let mut warp = (self.speed != 1.0).then(|| {
            let saved = warp_index.and_then(|index| original.get(index));
            let (schema, effect_name) = if self.speed == 0.0 {
                ("FreezeFrame.1", "FreezeFrame")
            } else {
                ("LinearTimeWarp.1", "LinearTimeWarp")
            };
            TimeWarpJson {
                schema,
                name: saved.map_or("", super::name),
                effect_name: saved
                    .and_then(|effect| effect["effect_name"].as_str())
                    .unwrap_or(effect_name),
                enabled: true,
                time_scalar: self.speed,
                metadata: saved.and_then(|effect| effect.get("metadata")).map_or(
                    EffectMetadataJson::Empty(EmptyObj {}),
                    EffectMetadataJson::Preserved,
                ),
            }
        });
        let len = original.len() - usize::from(warp_index.is_some()) + usize::from(warp.is_some());
        let mut sequence = serializer.serialize_seq(Some(len))?;
        for (index, effect) in original.iter().enumerate() {
            if warp_index == Some(index) {
                if let Some(warp) = warp.take() {
                    sequence.serialize_element(&warp)?;
                }
            } else {
                sequence.serialize_element(effect)?;
            }
        }
        if let Some(warp) = warp {
            sequence.serialize_element(&warp)?;
        }
        sequence.end()
    }
}

#[derive(Serialize)]
struct ClipJson<'a, Effects, Metadata> {
    #[serde(rename = "OTIO_SCHEMA")]
    schema: &'static str,
    name: &'a str,
    source_range: TimeRangeJson,
    effects: Effects,
    media_references: MediaReferencesJson,
    active_media_reference_key: &'a str,
    markers: Vec<MarkerJson<'a>>,
    metadata: Metadata,
}

#[derive(Serialize)]
#[serde(untagged)]
enum TrackItemJson<'a> {
    Gap(GapJson),
    Transition(TransitionJson),
    PlainClip(ClipJson<'a, [(); 0], CanonicalClipMetadata>),
    Clip(Box<ClipJson<'a, EffectsJson<'a>, ClipMetadataJson>>),
    Stack(Box<StackJson<'a>>),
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
    name: &'a str,
    children: Vec<TrackJson<'a>>,
    source_range: Option<TimeRangeJson>,
    effects: EffectsJson<'a>,
    markers: Vec<MarkerJson<'a>>,
    metadata: ClipMetadataJson,
}

struct StackContents<'a> {
    children: Vec<TrackJson<'a>>,
    markers: Vec<MarkerJson<'a>>,
    origin: Option<RationalTimeJson>,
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
    bundle: Option<&OtioBundle>,
) -> Result<(String, ExportReport)> {
    let mut report = ExportReport::default();
    let mut ancestors = if bundle.is_some() {
        vec![doc.doc_id()]
    } else {
        Vec::new()
    };
    let stack = Exporter::new(doc, metadata, bundle, &mut report).stack(&mut ancestors)?;
    let origin_metadata = stack
        .origin
        .map_or(OriginMetadataJson::Empty(EmptyObj {}), |origin| {
            OriginMetadataJson::WithOrigin {
                dopesheet: OriginDopesheetMeta { origin },
            }
        });
    let timeline = TimelineJson {
        schema: "Timeline.1",
        name: metadata.map_or("", |meta| meta.timeline_name.as_str()),
        global_start_time: metadata.and_then(|meta| meta.global_start_time.as_ref()),
        metadata: origin_metadata,
        tracks: StackJson {
            schema: "Stack.1",
            name: "tracks",
            children: stack.children,
            source_range: None,
            effects: EffectsJson {
                speed: 1.0,
                properties: None,
            },
            markers: stack.markers,
            metadata: ClipMetadataJson::Empty(EmptyObj {}),
        },
    };
    Ok((
        serde_json::to_string_pretty(&timeline).map_err(super::OtioError::Json)?,
        report,
    ))
}

struct Exporter<'a, 'report> {
    doc: &'a TimelineDoc,
    metadata: Option<&'a OtioMetadata>,
    bundle: Option<&'a OtioBundle>,
    report: &'report mut ExportReport,
    tick_rate: i64,
    display_rate: FrameRate,
}

impl<'a, 'report> Exporter<'a, 'report> {
    fn new(
        doc: &'a TimelineDoc,
        metadata: Option<&'a OtioMetadata>,
        bundle: Option<&'a OtioBundle>,
        report: &'report mut ExportReport,
    ) -> Self {
        Self {
            doc,
            metadata,
            bundle,
            report,
            tick_rate: doc.timebase().ticks_per_second,
            display_rate: doc.timebase().frame_rate,
        }
    }

    fn stack(&mut self, ancestors: &mut Vec<DocId>) -> Result<StackContents<'a>> {
        let mut plans = Vec::new();
        let mut marker_tracks = Vec::new();
        let tree = self.doc.track_tree();
        let mut stack: Vec<_> = tree.roots().iter().rev().copied().collect();
        while let Some(id) = stack.pop() {
            let entry = tree
                .get(id)
                .ok_or_else(|| invalid("$", "missing document track"))?;
            match entry.kind() {
                TrackKind::Clip(track) => plans.push(self.plan_track(id, track)?),
                TrackKind::Marker(_) => marker_tracks.push(id),
                TrackKind::Group => {
                    let path = format!("track {id:?}");
                    self.warn(
                        DiagnosticKind::UnsupportedProperty,
                        &path,
                        "flattened track group",
                    );
                    stack.extend(entry.children().iter().rev().copied());
                }
                TrackKind::Curve(_) | TrackKind::Quat(_) | TrackKind::Discrete(_) => {
                    let path = format!("track {id:?}");
                    self.warn(
                        DiagnosticKind::UnsupportedItem,
                        &path,
                        "omitted animated key track",
                    );
                }
            }
            if entry.properties().flags.bits() != 0 || entry.properties().binding.is_some() {
                let path = format!("track {id:?}");
                self.warn(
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
                self.metadata.map_or(Tick::ZERO, |metadata| metadata.origin),
                Tick::min,
            );
        let mut tracks = Vec::with_capacity(plans.len() + marker_tracks.len());
        let mut scopes = ScopeMarkers::new(marker_tracks, self.metadata);
        for plan in plans {
            tracks.push(self.track(plan, origin, &mut scopes, ancestors)?);
        }
        let mut markers = self.markers(scopes.take_stack(), i128::from(origin.0))?;
        let timeline_markers = self.markers(scopes.take_timeline(), i128::from(origin.0))?;
        if !timeline_markers.is_empty() {
            self.warn(
                DiagnosticKind::MarkerScopeChanged,
                "$.tracks",
                "moved timeline-level markers to the root stack",
            );
            markers.extend(timeline_markers);
        }
        for (id, was_scoped) in scopes.into_remaining() {
            if was_scoped {
                let path = format!("track {id:?}");
                self.warn(
                    DiagnosticKind::MarkerScopeChanged,
                    &path,
                    "marker owner was removed; exported a marker track",
                );
            }
            let entry = self
                .doc
                .track(id)
                .ok_or_else(|| invalid("$", "missing marker track"))?;
            tracks.push(TrackJson {
                schema: "Track.1",
                name: entry.properties().name.as_str(),
                kind: "Video",
                children: Vec::new(),
                source_range: None,
                effects: [],
                markers: self.markers([id], i128::from(origin.0))?,
                metadata: TrackMetadataJson::MarkerTrack {
                    dopesheet: MarkerTrackDopesheetMeta { marker_track: true },
                },
            });
        }
        let origin = (origin != Tick::ZERO).then(|| {
            self.time(origin, self.display_rate, || {
                String::from("$.metadata.dopesheet.origin")
            })
        });
        Ok(StackContents {
            children: tracks,
            markers,
            origin,
        })
    }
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
    envelope: Option<super::DissolveEnvelope>,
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

impl<'a> Exporter<'a, '_> {
    fn plan_track(&mut self, id: TrackId, track: &ClipTrack) -> Result<TrackPlan<'a>> {
        let mut clips = Vec::with_capacity(track.clips().len());
        for &clip_id in track.clips() {
            let clip = self
                .doc
                .clip(clip_id)
                .ok_or_else(|| invalid(&format!("track {id:?}"), "missing document clip"))?;
            clips.push(clip);
        }
        let mut plans = Vec::with_capacity(clips.len());
        let mut previous = None;
        for (index, &clip) in clips.iter().enumerate() {
            let next = clips
                .get(index + 1)
                .map(|right| self.overlap(id, clip, right))
                .transpose()?
                .flatten();
            let fade_in = self.fade(clip, previous.is_some(), true);
            let mut fade_out = self.fade(clip, next.is_some(), false);
            if fade_in.is_some()
                && fade_out.is_some()
                && i128::from(clip.fade_in_duration().0) + i128::from(clip.fade_out_duration().0)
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
            previous = next;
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
            .and_then(|meta| meta.crossfades.get(&left.id)?.get(&right.id).copied())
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
        let phase = edge.envelope.phase;
        let rising_left = edge.envelope.rising_clip == left.id;
        let extended = rising_left
            || phase.start != Tick::ZERO
            || phase.duration != duration
            || edge.envelope.legacy_curve().is_none();
        if extended {
            self.warn(DiagnosticKind::UnsupportedTransition, &format!("track {track:?}"),
                "OTIO dissolve approximates a reversed, non-linear or phase-shifted transition. Exact envelope stored in dopesheet metadata");
        }
        Ok(Some(Transition {
            envelope: extended.then_some(super::DissolveEnvelope { phase, rising_left }),
            offsets,
            curve: edge.curve(),
        }))
    }

    fn fade(&mut self, clip: &Clip, crossfade: bool, incoming: bool) -> Option<Transition> {
        let fade = if incoming {
            clip.fades.incoming
        } else {
            clip.fades.outgoing
        }?;
        let aligned = if incoming {
            fade.start == Tick::ZERO
        } else {
            fade.start.checked_add(fade.duration) == Some(clip.duration)
        };
        if !aligned || fade.duration > clip.duration || fade.curve != crate::FadeCurve::Linear {
            self.warn(DiagnosticKind::UnsupportedEffect, &format!("clip {:?}", clip.id),
                "OTIO linear dissolve approximates a non-linear or phase-shifted fade. Exact envelope stored in dopesheet metadata");
        }
        let duration = if incoming {
            clip.fade_in_duration()
        } else {
            clip.fade_out_duration()
        }
        .min(clip.duration);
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
            envelope: None,
            offsets,
            curve: TransitionCurve::Linear,
        })
    }

    fn track(
        &mut self,
        plan: TrackPlan<'a>,
        origin: Tick,
        scopes: &mut ScopeMarkers,
        ancestors: &mut Vec<DocId>,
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
            children.push(self.clip(&clip, scopes, ancestors)?);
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

    fn clip(
        &mut self,
        plan: &ClipPlan<'a>,
        scopes: &mut ScopeMarkers,
        ancestors: &mut Vec<DocId>,
    ) -> Result<TrackItemJson<'a>> {
        let clip = plan.clip;
        let clip_id = clip.id;
        let path = || format!("clip {clip_id:?}");
        if clip.link_group.is_some() {
            self.warn(
                DiagnosticKind::UnsupportedProperty,
                &path(),
                "omitted clip link group",
            );
        }
        let lead = plan.before.map_or(Tick::ZERO, |t| t.offsets.before);
        // OTIO time effects keep the edited duration and transition offsets in timeline
        // time. The effect maps that duration and its handles into the media source.
        let Some(duration) = plan.cut_end.checked_sub(plan.cut_start) else {
            return Err(core_error(&path(), crate::CoreError::ArithmeticOverflow));
        };
        let offset = self
            .metadata
            .and_then(|meta| meta.original_local_offsets.get(&clip_id))
            .copied();
        if self.metadata.is_none()
            && clip.fades == crate::ClipFades::none()
            && self.bundle.is_none()
            && matches!(clip.time_warp, ClipTimeWarp::Linear(1.0))
        {
            let source = unit_source(clip, lead, path)?;
            return Ok(TrackItemJson::PlainClip(ClipJson {
                schema: "Clip.2",
                name: "",
                source_range: self.range(source, duration, clip.source_rate, path),
                effects: [],
                media_references: self.missing_reference(clip, path),
                active_media_reference_key: "DEFAULT_MEDIA",
                markers: Vec::new(),
                metadata: CanonicalClipMetadata {
                    dopesheet: ClipDopesheetMeta {
                        source_rate: clip.source_rate,
                        payload: clip.payload.0,
                    },
                },
            }));
        }
        let (source, speed, anchor) = self.clip_source(clip, lead, path)?;
        let range = self.range(source, duration, clip.source_rate, path);
        let media = self.metadata.and_then(|meta| meta.media.get(&clip_id));
        let properties = self
            .metadata
            .and_then(|meta| meta.clip_properties.get(&clip_id));
        let name = media.map_or("", |media| media.name.as_str());
        let effects = EffectsJson { speed, properties };
        let mut markers = if let Some(ids) = scopes.take_clip(clip_id) {
            self.markers(ids, plan.cut_start.diff_i128(source))?
        } else {
            Vec::new()
        };
        if let Some(bundle) = self.bundle
            && let Some(content) = self.child_stack(bundle, clip, ancestors, path)?
        {
            markers.extend(content.markers);
            return Ok(TrackItemJson::Stack(Box::new(StackJson {
                schema: "Stack.1",
                name,
                children: content.children,
                source_range: Some(range),
                effects,
                markers,
                metadata: clip_metadata(clip, properties, offset, anchor, content.origin)?,
            })));
        }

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
                && reference
                    .get("available_range")
                    .and_then(|range| time::range(range, "", &mut Vec::new()).ok())
                    != Some(available)
            {
                let avail_val = self.range_value(
                    available.start(),
                    available.duration(),
                    clip.source_rate,
                    path,
                );
                reference.insert(String::from("available_range"), avail_val);
            }
            MediaReferencesJson::Custom(references)
        } else {
            self.missing_reference(clip, path)
        };

        Ok(TrackItemJson::Clip(Box::new(ClipJson {
            schema: "Clip.2",
            name,
            source_range: range,
            effects,
            media_references,
            active_media_reference_key: active,
            markers,
            metadata: clip_metadata(clip, properties, offset, anchor, None)?,
        })))
    }

    fn missing_reference(&mut self, clip: &Clip, path: impl Fn() -> String) -> MediaReferencesJson {
        let available_range = clip.available_range.map(|available| {
            self.range(
                available.start(),
                available.duration(),
                clip.source_rate,
                path,
            )
        });
        MediaReferencesJson::DefaultMissing {
            default_media: MissingReferenceJson { available_range },
        }
    }

    #[allow(clippy::float_cmp)]
    fn clip_source(
        &mut self,
        clip: &Clip,
        lead: Tick,
        path: impl Fn() -> String,
    ) -> Result<(Tick, f64, Option<WarpAnchor>)> {
        let overflow = || core_error(&path(), crate::CoreError::ArithmeticOverflow);
        if let ClipTimeWarp::Linear(1.0) = clip.time_warp {
            return Ok((unit_source(clip, lead, path)?, 1.0, None));
        }

        let (mapped_start, speed) = match clip.time_warp {
            ClipTimeWarp::Linear(speed) => (clip.source_tick_at(lead.into(), None), speed),
            ClipTimeWarp::Curve(_) => {
                self.warn(
                    DiagnosticKind::UnsupportedEffect,
                    &path(),
                    "exported a curve time warp at unit speed from the mapped cut",
                );
                (self.doc.clip_source_tick_at(clip.id, lead.into()), 1.0)
            }
        };
        let mapped_start = mapped_start.map_err(|error| core_error(&path(), error))?;
        let source = mapped_start.round_tick().ok_or_else(overflow)?;
        if mapped_start != TickReal::from_tick(source) {
            self.warn(
                DiagnosticKind::RoundedTime,
                &path(),
                "rounded the mapped source start to the nearest tick",
            );
        }
        let cut_phase = i128::from(clip.warp_phase_offset.0) + i128::from(lead.0);
        let anchor =
            (cut_phase != 0 && speed != 0.0 && speed != 1.0 && self.tick_rate == FLICKS_PER_SECOND)
                .then_some(WarpAnchor {
                    source_in: clip.source_in,
                    cut_phase,
                    time_scalar: speed,
                });
        Ok((source, speed, anchor))
    }

    fn child_stack(
        &mut self,
        bundle: &'a OtioBundle,
        clip: &Clip,
        ancestors: &mut Vec<DocId>,
        path: impl Fn() -> String,
    ) -> Result<Option<StackContents<'a>>> {
        let reference = SubSequenceRef {
            scope_doc_id: self.doc.doc_id(),
            target_key: clip.payload,
        };
        let Some(child) = bundle.resolve(reference) else {
            return Ok(None);
        };
        if ancestors.contains(&child.doc_id()) {
            return Err(core_error(&path(), crate::CoreError::CycleDetected));
        }
        if ancestors.len() > MAX_SUBSEQUENCE_DEPTH {
            return Err(invalid(
                &path(),
                "OTIO sub-sequence nesting exceeds 16 child edges",
            ));
        }
        ancestors.push(child.doc_id());
        let metadata = bundle.metadata.for_document(child.doc_id());
        let result = Exporter::new(child, metadata, Some(bundle), self.report).stack(ancestors);
        ancestors.pop();
        result.map(Some)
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
            TransitionCurve::Linear => match transition.envelope {
                None => TransitionMetadataJson::Empty(EmptyObj {}),
                Some(envelope) => TransitionMetadataJson::Extended {
                    dopesheet: TransitionDopesheetMeta {
                        curve: "linear",
                        envelope: Some(envelope),
                    },
                },
            },
            TransitionCurve::SmoothStep => {
                let p = path();
                self.warn(
                    DiagnosticKind::UnsupportedTransition,
                    &p,
                    "OTIO dissolve is linear; stored smooth-step in dopesheet metadata",
                );
                TransitionMetadataJson::Extended {
                    dopesheet: TransitionDopesheetMeta {
                        curve: "smooth_step",
                        envelope: transition.envelope,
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

fn unit_source(clip: &Clip, lead: Tick, path: impl Fn() -> String) -> Result<Tick> {
    // Unit speed can fold its phase into the source origin with integer arithmetic.
    let source =
        i128::from(clip.source_in.0) + i128::from(clip.warp_phase_offset.0) + i128::from(lead.0);
    i64::try_from(source)
        .map(Tick)
        .map_err(|_| core_error(&path(), crate::CoreError::ArithmeticOverflow))
}

fn clip_metadata(
    clip: &Clip,
    properties: Option<&ClipProperties>,
    offset: Option<Tick>,
    anchor: Option<WarpAnchor>,
    origin: Option<RationalTimeJson>,
) -> Result<ClipMetadataJson> {
    let saved = properties
        .and_then(|properties| properties.metadata.as_ref())
        .and_then(Value::as_object);
    let fades = (clip.fades != crate::ClipFades::none()).then_some(clip.fades);
    if saved.is_none_or(Map::is_empty) && fades.is_none() && offset.is_none() {
        let base = ClipDopesheetMeta {
            source_rate: clip.source_rate,
            payload: clip.payload.0,
        };
        return Ok(if anchor.is_some() || origin.is_some() {
            ClipMetadataJson::Extended {
                dopesheet: Box::new(ExtendedClipDopesheetMeta {
                    clip: base,
                    warp_anchor: anchor,
                    origin,
                }),
            }
        } else {
            ClipMetadataJson::Canonical(CanonicalClipMetadata { dopesheet: base })
        });
    }
    let mut metadata = saved.cloned().unwrap_or_default();
    let mut extension = match metadata.remove("dopesheet") {
        Some(Value::Object(extension)) => extension,
        _ => Map::new(),
    };
    let rate = serde_json::to_value(clip.source_rate).map_err(super::OtioError::Json)?;
    extension.insert("source_rate".into(), rate);
    extension.insert("payload".into(), Value::from(clip.payload.0));
    extension.remove("fades");
    if let Some(fades) = fades {
        extension.insert(
            "fades".into(),
            serde_json::to_value(fades).map_err(super::OtioError::Json)?,
        );
    }
    if let Some(offset) = offset {
        extension.insert("original_local_offset".into(), Value::from(offset.0));
    }
    extension.remove("warp_anchor");
    if let Some(anchor) = anchor {
        let value = serde_json::to_value(anchor).map_err(super::OtioError::Json)?;
        extension.insert("warp_anchor".into(), value);
    }
    if let Some(origin) = origin {
        let value = serde_json::to_value(origin).map_err(super::OtioError::Json)?;
        extension.insert("origin".into(), value);
    } else {
        extension.remove("origin");
    }
    metadata.insert("dopesheet".into(), Value::Object(extension));
    Ok(ClipMetadataJson::Preserved(metadata))
}
