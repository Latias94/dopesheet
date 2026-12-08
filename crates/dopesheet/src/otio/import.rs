use alloc::{format, string::String, vec::Vec};

use serde_json::Value;

use crate::{
    DocId, FrameRate, PayloadId, Tick, TickRange, TrackId,
    model::{
        Clip, ClipPlacementPolicy, ClipTrack, Marker, MarkerTrack, TimelineDoc, TrackKind,
        TrackProperties, TransitionCurve,
    },
};

use super::{
    Diagnostic, DiagnosticKind, ImportReport, MarkerScope, Offsets, OtioClipMetadata, Result, add,
    core_error, diagnostic, extension, invalid, name, schema, sub, time,
};

pub(super) fn timeline(value: &Value, doc_id: DocId) -> Result<(TimelineDoc, ImportReport)> {
    if schema(value) != "Timeline" {
        return Err(invalid("$", "expected an OTIO Timeline"));
    }
    let stack = &value["tracks"];
    if schema(stack) != "Stack" {
        return Err(invalid("$.tracks", "expected an OTIO Stack"));
    }
    let mut report = ImportReport::default();
    report.metadata.doc_id = Some(doc_id);
    report.metadata.timeline_name = name(value).into();
    let global_start = &value["global_start_time"];
    if !global_start.is_null() {
        time::read(global_start, "$.global_start_time", &mut report.diagnostics)?;
        report.metadata.global_start_time = Some(global_start.clone());
    }
    let origin = if extension(value)["origin"].is_null() {
        Tick::ZERO
    } else {
        time::read(
            &extension(value)["origin"],
            "$.metadata.dopesheet.origin",
            &mut report.diagnostics,
        )?
    };
    report.metadata.origin = origin;
    let mut importer = Importer {
        doc: TimelineDoc::new(doc_id),
        report,
        origin,
        next_payload: 1,
    };
    importer.inspect(value, "$");
    importer.inspect(stack, "$.tracks");
    importer.trim_diagnostic(stack, "$.tracks");
    for (i, track) in children(stack, "$.tracks")?.iter().enumerate() {
        let path = format!("$.tracks.children[{i}]");
        if schema(track) == "Track" {
            importer.track(track, &path)?;
        } else {
            importer.unsupported(
                &path,
                format!("omitted {} in the timeline stack", schema(track)),
            );
            importer.inspect(track, &path);
        }
    }
    importer.markers(
        value,
        "$",
        i128::from(origin.0),
        MarkerScope::Timeline,
        "Timeline markers",
    )?;
    importer.markers(
        stack,
        "$.tracks",
        i128::from(origin.0),
        MarkerScope::Stack,
        "Stack markers",
    )?;
    Ok((importer.doc, importer.report))
}

struct Importer {
    doc: TimelineDoc,
    report: ImportReport,
    origin: Tick,
    next_payload: u64,
}

#[derive(Clone, Copy)]
enum Item<'a> {
    Clip(&'a Value, TickRange),
    Gap(Tick),
    Transition(Offsets, TransitionCurve),
}

struct TrackItem<'a> {
    path: String,
    item: Item<'a>,
}

impl Item<'_> {
    fn transition(self) -> Option<(Offsets, TransitionCurve)> {
        if let Self::Transition(offsets, curve) = self {
            Some((offsets, curve))
        } else {
            None
        }
    }
}

impl Importer {
    fn track(&mut self, value: &Value, path: &str) -> Result<()> {
        self.inspect(value, path);
        self.trim_diagnostic(value, path);
        if extension(value)["marker_track"].as_bool() == Some(true)
            && children(value, path)?.is_empty()
        {
            let id =
                self.named_track(TrackKind::Marker(MarkerTrack::default()), name(value), path)?;
            return self.add_markers(value, path, i128::from(self.origin.0), id);
        }
        let id = self.named_track(
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
            name(value),
            path,
        )?;
        if let Some(kind) = value["kind"].as_str() {
            self.report.metadata.track_kinds.insert(id, kind.into());
        }
        self.markers(
            value,
            path,
            i128::from(self.origin.0),
            MarkerScope::Track(id),
            name(value),
        )?;
        let items = self.track_items(value, path)?;
        let mut cursor = self.origin;
        let mut previous_clip = None;
        let mut media_end = Tick::MIN;
        for (index, element) in items.iter().enumerate() {
            let path = &element.path;
            match element.item {
                Item::Clip(clip, range) => {
                    let previous = index.checked_sub(1_usize).and_then(|i| items.get(i));
                    let next = items.get(index + 1);
                    let incoming = previous.and_then(|v| v.item.transition());
                    let outgoing = next.and_then(|v| v.item.transition());
                    let incoming_clip = index
                        .checked_sub(2)
                        .and_then(|i| items.get(i))
                        .is_some_and(|v| matches!(v.item, Item::Clip(..)));
                    let outgoing_clip = items
                        .get(index + 2)
                        .is_some_and(|v| matches!(v.item, Item::Clip(..)));
                    let lead = incoming.map_or(Tick::ZERO, |(offsets, _)| offsets.before);
                    let tail = outgoing.map_or(Tick::ZERO, |(offsets, _)| offsets.after);
                    let placement = placed_range(cursor, range.duration(), lead, tail, path)?;
                    if placement.start() < media_end && !incoming_clip {
                        return Err(invalid(path, "transitions on either side of a gap overlap"));
                    }
                    media_end = media_end.max(placement.end());
                    let source_in = sub(range.start(), lead, path)?;
                    let mut clip_item = self.clip(clip, path, placement, source_in)?;
                    if let Some((offsets, _)) = incoming.filter(|_| !incoming_clip) {
                        clip_item.fade_in = offsets.duration(path)?;
                    }
                    if let Some((offsets, _)) = outgoing.filter(|_| !outgoing_clip) {
                        clip_item.fade_out = offsets.duration(path)?;
                    }
                    let clip_id = self
                        .doc
                        .add_clip(id, clip_item)
                        .map_err(|error| core_error(path, error))?;
                    if let Some((offsets, curve)) = incoming {
                        if let Some(left) = previous_clip {
                            let edge = self.doc.crossfade(id, left, clip_id).ok_or_else(|| {
                                invalid(path, "transition does not form a clip overlap")
                            })?;
                            self.report.metadata.crossfades.insert(edge.id, offsets);
                            self.doc
                                .set_transition_curve(edge.id, curve)
                                .map_err(|error| core_error(path, error))?;
                        } else {
                            self.report.metadata.fade_ins.insert(clip_id, offsets);
                            self.fade_curve_diagnostic(curve, path);
                        }
                    }
                    if let Some((offsets, curve)) = outgoing.filter(|_| !outgoing_clip) {
                        self.report.metadata.fade_outs.insert(clip_id, offsets);
                        self.fade_curve_diagnostic(curve, path);
                    }
                    let media = OtioClipMetadata {
                        name: name(clip).into(),
                        media_reference: non_null(&clip["media_reference"]).cloned(),
                        media_references: non_null(&clip["media_references"]).cloned(),
                        active_media_reference_key: clip["active_media_reference_key"]
                            .as_str()
                            .map(String::from),
                    };
                    self.report.metadata.media.insert(clip_id, media);
                    self.markers(
                        clip,
                        path,
                        cursor.diff_i128(range.start()),
                        MarkerScope::Clip(clip_id),
                        name(clip),
                    )?;
                    previous_clip = Some(clip_id);
                    cursor = add(cursor, range.duration(), path)?;
                }
                Item::Gap(duration) => {
                    cursor = add(cursor, duration, path)?;
                    previous_clip = None;
                }
                Item::Transition(..) => {
                    if !index
                        .checked_sub(1_usize)
                        .and_then(|i| items.get(i))
                        .is_some_and(|v| matches!(v.item, Item::Clip(..)))
                        && !items
                            .get(index + 1)
                            .is_some_and(|v| matches!(v.item, Item::Clip(..)))
                    {
                        diagnostic(
                            &mut self.report.diagnostics,
                            DiagnosticKind::UnsupportedTransition,
                            path,
                            "transition between gaps has no clip to blend",
                        );
                    }
                }
            }
        }
        self.report.metadata.track_ends.insert(id, cursor);
        Ok(())
    }

    fn track_items<'a>(&mut self, track: &'a Value, path: &str) -> Result<Vec<TrackItem<'a>>> {
        let children = children(track, path)?;
        let mut items: Vec<TrackItem<'_>> = Vec::with_capacity(children.len());
        for (i, value) in children.iter().enumerate() {
            let path = format!("{path}.children[{i}]");
            self.inspect(value, &path);
            let item = match schema(value) {
                "Clip" => {
                    let range = source_range(value, &path, &mut self.report.diagnostics)?;
                    if range.is_empty() {
                        self.unsupported(
                            &path,
                            "zero-duration clip treated as a transparent transition separator",
                        );
                        Item::Gap(Tick::ZERO)
                    } else {
                        Item::Clip(value, range)
                    }
                }
                "Gap" => {
                    self.omitted_markers(value, &path);
                    Item::Gap(
                        time::range(&value["source_range"], &path, &mut self.report.diagnostics)?
                            .duration(),
                    )
                }
                "Transition" => {
                    let before = time::read(
                        &value["in_offset"],
                        &format!("{path}.in_offset"),
                        &mut self.report.diagnostics,
                    )?;
                    let after = time::read(
                        &value["out_offset"],
                        &format!("{path}.out_offset"),
                        &mut self.report.diagnostics,
                    )?;
                    if before < Tick::ZERO || after < Tick::ZERO {
                        return Err(invalid(&path, "negative transition offset"));
                    }
                    let offsets = Offsets { before, after };
                    if offsets.duration(&path)? == Tick::ZERO {
                        diagnostic(
                            &mut self.report.diagnostics,
                            DiagnosticKind::UnsupportedTransition,
                            &path,
                            "omitted zero-duration transition",
                        );
                        continue;
                    }
                    if items.last().is_some_and(|v| v.item.transition().is_some()) {
                        diagnostic(
                            &mut self.report.diagnostics,
                            DiagnosticKind::UnsupportedTransition,
                            &path,
                            "inserted a transparent zero-duration separator between consecutive transitions",
                        );
                        items.push(TrackItem {
                            path: path.clone(),
                            item: Item::Gap(Tick::ZERO),
                        });
                    }
                    let curve = if extension(value)["curve"].as_str() == Some("smooth_step") {
                        TransitionCurve::SmoothStep
                    } else {
                        TransitionCurve::Linear
                    };
                    if value["transition_type"].as_str() != Some("SMPTE_Dissolve") {
                        diagnostic(
                            &mut self.report.diagnostics,
                            DiagnosticKind::UnsupportedTransition,
                            &path,
                            "approximated transition as a dissolve",
                        );
                    }
                    Item::Transition(offsets, curve)
                }
                other => {
                    self.unsupported(
                        &path,
                        format!("replaced {other} with a gap of the same duration"),
                    );
                    self.omitted_markers(value, &path);
                    Item::Gap(
                        time::range(&value["source_range"], &path, &mut self.report.diagnostics)?
                            .duration(),
                    )
                }
            };
            items.push(TrackItem { path, item });
        }
        Ok(items)
    }

    fn clip(
        &mut self,
        value: &Value,
        path: &str,
        placement: TickRange,
        source_in: Tick,
    ) -> Result<Clip> {
        let source =
            non_null(&media_reference(value)["available_range"]).unwrap_or(&value["source_range"]);
        let frame_rate = if let Some(rate) = non_null(&extension(value)["source_rate"]) {
            serde_json::from_value::<FrameRate>(rate.clone())
                .map_err(|_| invalid(path, "invalid dopesheet source_rate metadata"))?
        } else {
            time::source_rate(&source["start_time"], path)?
        };
        let payload = self.payload(value, path)?;
        let mut clip = Clip::new(placement, source_in, frame_rate, payload)
            .map_err(|error| core_error(path, error))?;
        if let Some(available) = non_null(&media_reference(value)["available_range"]) {
            clip.available_range = Some(time::range(
                available,
                &format!("{path}.available_range"),
                &mut self.report.diagnostics,
            )?);
            if self.doc.validate_clip_source_bounds(&clip).is_err() {
                clip.available_range = None;
                diagnostic(
                    &mut self.report.diagnostics,
                    DiagnosticKind::MediaHandlesUnavailable,
                    path,
                    "source span exceeds available media; disabled the core media bound",
                );
            }
        }
        Ok(clip)
    }

    fn named_track(&mut self, kind: TrackKind, name: &str, path: &str) -> Result<TrackId> {
        let track = self
            .doc
            .add_track(None, kind)
            .map_err(|error| core_error(path, error))?;
        self.doc
            .set_track_properties(
                track,
                TrackProperties {
                    name: name.into(),
                    ..TrackProperties::default()
                },
            )
            .map_err(|error| core_error(path, error))?;
        Ok(track)
    }

    fn markers(
        &mut self,
        value: &Value,
        path: &str,
        base: i128,
        scope: MarkerScope,
        name: &str,
    ) -> Result<()> {
        if value["markers"].as_array().is_none_or(Vec::is_empty) {
            return Ok(());
        }
        let track = self.named_track(TrackKind::Marker(MarkerTrack::default()), name, path)?;
        self.report.metadata.marker_scopes.insert(track, scope);
        self.add_markers(value, path, base, track)
    }

    fn add_markers(&mut self, value: &Value, path: &str, base: i128, track: TrackId) -> Result<()> {
        let Some(markers) = value["markers"].as_array() else {
            return Ok(());
        };
        for (i, value) in markers.iter().enumerate() {
            let path = format!("{path}.markers[{i}]");
            if schema(value) != "Marker" {
                self.unsupported(&path, format!("omitted {} in a marker list", schema(value)));
                continue;
            }
            self.inspect(value, &path);
            let range = time::range(&value["marked_range"], &path, &mut self.report.diagnostics)?;
            let start = super::narrow(i128::from(range.start().0) + base, &path)?;
            let range = TickRange::try_new(start, range.duration())
                .map_err(|error| core_error(&path, error))?;
            let mut marker = Marker::new(range, self.payload(value, &path)?, name(value).into());
            marker.color_token = if let Some(color) = extension(value)["color_token"].as_u64() {
                u32::try_from(color).map_err(|_| invalid(&path, "invalid color token"))?
            } else if let Some(color) = value["color"].as_str() {
                super::COLORS
                    .iter()
                    .position(|&item| item == color)
                    .map_or_else(
                        || {
                            diagnostic(
                                &mut self.report.diagnostics,
                                DiagnosticKind::UnsupportedProperty,
                                &path,
                                format!("unknown marker color {color}"),
                            );
                            0
                        },
                        |index| index as u32,
                    )
            } else {
                0
            };
            self.doc
                .add_marker(track, marker)
                .map_err(|error| core_error(&path, error))?;
        }
        Ok(())
    }

    fn payload(&mut self, value: &Value, path: &str) -> Result<PayloadId> {
        if let Some(id) = extension(value)["payload"].as_u64() {
            return Ok(PayloadId(id));
        }
        let id = self.next_payload;
        self.next_payload = id
            .checked_add(1)
            .ok_or_else(|| invalid(path, "ran out of payload IDs"))?;
        Ok(PayloadId(id))
    }

    fn inspect(&mut self, value: &Value, path: &str) {
        if let Some(effects) = value["effects"].as_array() {
            for (index, effect) in effects.iter().enumerate() {
                let effect_name = effect["effect_name"]
                    .as_str()
                    .unwrap_or_else(|| schema(effect));
                diagnostic(
                    &mut self.report.diagnostics,
                    DiagnosticKind::UnsupportedEffect,
                    &format!("{path}.effects[{index}]"),
                    format!("omitted effect {effect_name}"),
                );
            }
        }
        if value["metadata"]
            .as_object()
            .is_some_and(|items| items.keys().any(|k| k != "dopesheet"))
        {
            diagnostic(
                &mut self.report.diagnostics,
                DiagnosticKind::UnsupportedProperty,
                path,
                "omitted custom OTIO metadata",
            );
        }
        if value["enabled"].as_bool() == Some(false) {
            diagnostic(
                &mut self.report.diagnostics,
                DiagnosticKind::UnsupportedProperty,
                path,
                "disabled OTIO item imported as enabled",
            );
        }
    }

    fn trim_diagnostic(&mut self, value: &Value, path: &str) {
        if !value["source_range"].is_null() {
            diagnostic(
                &mut self.report.diagnostics,
                DiagnosticKind::UnsupportedProperty,
                path,
                "omitted composition-level trimming",
            );
        }
    }

    fn omitted_markers(&mut self, value: &Value, path: &str) {
        if value["markers"]
            .as_array()
            .is_some_and(|list| !list.is_empty())
        {
            diagnostic(
                &mut self.report.diagnostics,
                DiagnosticKind::UnsupportedProperty,
                path,
                "omitted markers on unsupported or empty media",
            );
        }
    }

    fn unsupported(&mut self, path: &str, message: impl Into<String>) {
        diagnostic(
            &mut self.report.diagnostics,
            DiagnosticKind::UnsupportedItem,
            path,
            message,
        );
    }

    fn fade_curve_diagnostic(&mut self, curve: TransitionCurve, path: &str) {
        if curve != TransitionCurve::Linear {
            diagnostic(
                &mut self.report.diagnostics,
                DiagnosticKind::UnsupportedTransition,
                path,
                "approximated fade to or from a gap using a linear ramp",
            );
        }
    }
}

fn non_null(value: &Value) -> Option<&Value> {
    (!value.is_null()).then_some(value)
}

fn media_reference(value: &Value) -> &Value {
    let active = value["active_media_reference_key"]
        .as_str()
        .unwrap_or("DEFAULT_MEDIA");
    non_null(&value["media_references"][active]).unwrap_or(&value["media_reference"])
}

fn source_range(value: &Value, path: &str, diagnostics: &mut Vec<Diagnostic>) -> Result<TickRange> {
    let range =
        non_null(&value["source_range"]).unwrap_or(&media_reference(value)["available_range"]);
    time::range(range, &format!("{path}.source_range"), diagnostics)
}

fn placed_range(
    cut: Tick,
    duration: Tick,
    lead: Tick,
    tail: Tick,
    path: &str,
) -> Result<TickRange> {
    TickRange::try_new(
        sub(cut, lead, path)?,
        add(add(duration, lead, path)?, tail, path)?,
    )
    .map_err(|error| core_error(path, error))
}

fn children<'a>(value: &'a Value, path: &str) -> Result<&'a [Value]> {
    value["children"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid(path, "expected a children array"))
}
