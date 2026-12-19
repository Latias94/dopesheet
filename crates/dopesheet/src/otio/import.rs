use alloc::{collections::BTreeMap, format, string::String, vec::Vec};
use core::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

use crate::{
    DocId, FrameRate, PayloadId, SubSequenceRef, Tick, TickRange, TrackId,
    model::{
        Clip, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, Marker, MarkerTrack, TimelineDoc,
        TrackKind, TrackProperties, TransitionCurve,
    },
};

use super::{
    ClipProperties, DiagnosticKind, ImportReport, MAX_SUBSEQUENCE_DEPTH, MarkerScope, Offsets,
    OtioBundle, OtioClipMetadata, OtioMetadata, OtioReport, Result, add, core_error, diagnostic,
    extension, invalid, name, schema, sub, time,
};

pub(super) fn timeline(value: &Value, doc_id: DocId) -> Result<(TimelineDoc, ImportReport)> {
    import_timeline(value, doc_id, None)
}

pub(super) fn bundle(value: &Value) -> Result<(OtioBundle, OtioReport)> {
    let mut bundle = BundleImport {
        children: BTreeMap::new(),
        metadata: BTreeMap::new(),
    };
    let (root, mut report) = import_timeline(value, next_doc_id("$")?, Some(&mut bundle))?;
    report.metadata.child_documents = bundle.metadata;
    Ok((
        OtioBundle {
            root,
            children: bundle.children,
            metadata: report.metadata,
        },
        OtioReport {
            diagnostics: report.diagnostics,
        },
    ))
}

fn import_timeline(
    value: &Value,
    doc_id: DocId,
    bundle: Option<&mut BundleImport>,
) -> Result<(TimelineDoc, ImportReport)> {
    if schema(value) != "Timeline" {
        return Err(invalid("$", "expected an OTIO Timeline"));
    }
    let stack = &value["tracks"];
    if schema(stack) != "Stack" {
        return Err(invalid("$.tracks", "expected an OTIO Stack"));
    }
    let mut importer = Importer::new(stack, doc_id, bundle, 0);
    importer.report.metadata.timeline_name = name(value).into();
    let global_start = &value["global_start_time"];
    if !global_start.is_null() {
        time::read(
            global_start,
            "$.global_start_time",
            &mut importer.report.diagnostics,
        )?;
        importer.report.metadata.global_start_time = Some(global_start.clone());
    }
    importer.read_origin(value, "$")?;
    let origin = i128::from(importer.origin().0);
    importer.inspect(value, "$");
    importer.inspect(stack, "$.tracks");
    importer.trim_diagnostic(stack, "$.tracks");
    importer.tracks(stack, "$.tracks")?;
    importer.markers(
        value,
        "$",
        origin,
        MarkerScope::Timeline,
        "Timeline markers",
    )?;
    importer.markers(
        stack,
        "$.tracks",
        origin,
        MarkerScope::Stack,
        "Stack markers",
    )?;
    Ok((importer.doc, importer.report))
}

struct BundleImport {
    children: BTreeMap<SubSequenceRef, TimelineDoc>,
    metadata: BTreeMap<DocId, OtioMetadata>,
}

struct Importer<'a> {
    doc: TimelineDoc,
    report: ImportReport,
    bundle: Option<&'a mut BundleImport>,
    depth: usize,
    next_payload: u64,
    // Explicit keys are reserved before allocating implicit ones within this document.
    // A key is claimed if it belongs to regular media or is already used by a stack.
    reserved_payloads: BTreeMap<PayloadId, bool>,
}

#[derive(Clone, Copy)]
enum Item<'a> {
    Clip(ClipItem<'a>),
    Gap(Tick),
    Transition(Offsets, TransitionCurve, Option<super::DissolveEnvelope>),
}

#[derive(Clone, Copy)]
struct ClipItem<'a> {
    value: &'a Value,
    source_start: Tick,
    duration: Tick,
    nested_payload: Option<PayloadId>,
    speed: f64,
    warp_index: Option<usize>,
}

struct TrackItem<'a> {
    path: String,
    item: Item<'a>,
}

impl Item<'_> {
    fn transition(self) -> Option<(Offsets, TransitionCurve)> {
        if let Self::Transition(offsets, curve, _) = self {
            Some((offsets, curve))
        } else {
            None
        }
    }
}

impl<'a> Importer<'a> {
    fn new(
        stack: &Value,
        doc_id: DocId,
        bundle: Option<&'a mut BundleImport>,
        depth: usize,
    ) -> Self {
        let mut report = ImportReport::default();
        report.metadata.doc_id = Some(doc_id);
        let mut reserved_payloads = BTreeMap::new();
        if bundle.is_some() {
            for layer in stack["children"].as_array().into_iter().flatten() {
                let items = if schema(layer) == "Track" {
                    layer["children"].as_array().map_or(&[][..], Vec::as_slice)
                } else if depth > 0 {
                    core::slice::from_ref(layer)
                } else {
                    &[]
                };
                for item in items {
                    match (schema(item), explicit_payload(item)) {
                        ("Clip", Some(key)) => {
                            reserved_payloads.insert(key, true);
                        }
                        ("Stack", Some(key)) => {
                            reserved_payloads.entry(key).or_insert(false);
                        }
                        _ => (),
                    }
                }
            }
        }
        Self {
            doc: TimelineDoc::new(doc_id),
            report,
            bundle,
            depth,
            next_payload: 1,
            reserved_payloads,
        }
    }

    fn origin(&self) -> Tick {
        self.report.metadata.origin
    }

    fn read_origin(&mut self, value: &Value, path: &str) -> Result<()> {
        if let Some(origin) = non_null(&extension(value)["origin"]) {
            self.report.metadata.origin = time::read(
                origin,
                &format!("{path}.metadata.dopesheet.origin"),
                &mut self.report.diagnostics,
            )?;
        }
        Ok(())
    }

    fn tracks(&mut self, stack: &Value, path: &str) -> Result<()> {
        for (i, track) in children(stack, path)?.iter().enumerate() {
            let path = format!("{path}.children[{i}]");
            match schema(track) {
                "Track" => self.track(track, &path)?,
                kind @ ("Clip" | "Stack" | "Gap") if self.depth > 0 => {
                    // Each direct layer in a stack has its own clock, like a single-item track.
                    let id = self.clip_track("", &path)?;
                    let item = if kind == "Gap" {
                        self.inspect(track, &path);
                        self.omitted_markers(track, &path);
                        Item::Gap(
                            time::range(
                                &track["source_range"],
                                &path,
                                &mut self.report.diagnostics,
                            )?
                            .duration(),
                        )
                    } else {
                        self.clip_item(track, &path, kind == "Stack")?
                    };
                    self.place_items(id, &[TrackItem { path, item }])?;
                }
                other => {
                    self.unsupported(&path, format!("omitted {other} in the timeline stack"));
                    self.inspect(track, &path);
                }
            }
        }
        Ok(())
    }

    fn track(&mut self, value: &Value, path: &str) -> Result<()> {
        self.inspect(value, path);
        self.trim_diagnostic(value, path);
        if extension(value)["marker_track"].as_bool() == Some(true)
            && children(value, path)?.is_empty()
        {
            let id =
                self.named_track(TrackKind::Marker(MarkerTrack::default()), name(value), path)?;
            return self.add_markers(value, path, i128::from(self.origin().0), id);
        }
        let id = self.clip_track(name(value), path)?;
        if let Some(kind) = value["kind"].as_str() {
            self.report.metadata.track_kinds.insert(id, kind.into());
        }
        self.markers(
            value,
            path,
            i128::from(self.origin().0),
            MarkerScope::Track(id),
            name(value),
        )?;
        let items = self.track_items(value, path)?;
        self.place_items(id, &items)
    }

    fn place_items(&mut self, id: TrackId, items: &[TrackItem<'_>]) -> Result<()> {
        let mut cursor = self.origin();
        let mut previous_clip = None;
        let mut media_end = Tick::MIN;
        for (index, element) in items.iter().enumerate() {
            let path = &element.path;
            match element.item {
                Item::Clip(item) => {
                    let clip = item.value;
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
                    let placement = placed_range(cursor, item.duration, lead, tail, path)?;
                    if placement.start() < media_end && !incoming_clip {
                        return Err(invalid(path, "transitions on either side of a gap overlap"));
                    }
                    media_end = media_end.max(placement.end());
                    let handles = Offsets {
                        before: overlap_duration(incoming.filter(|_| incoming_clip), path)?,
                        after: overlap_duration(outgoing.filter(|_| outgoing_clip), path)?,
                    };
                    let mut clip_item = self.clip(item, path, placement, lead, handles)?;
                    clip_item
                        .set_legacy_fades(
                            overlap_duration(incoming.filter(|_| !incoming_clip), path)?,
                            overlap_duration(outgoing.filter(|_| !outgoing_clip), path)?,
                        )
                        .map_err(|error| core_error(path, error))?;
                    let extra = extension(clip);
                    if let Some(fades) = extra.get("fades") {
                        clip_item.fades = serde_json::from_value(fades.clone())
                            .map_err(|_| invalid(path, "invalid fade envelopes"))?;
                        clip_item
                            .fades
                            .validate()
                            .map_err(|error| core_error(path, error))?;
                    }
                    let clip_id = self
                        .doc
                        .add_clip(id, clip_item)
                        .map_err(|error| core_error(path, error))?;
                    if let Some(offset) = extra.get("original_local_offset") {
                        let ticks = offset
                            .as_i64()
                            .filter(|v| *v >= 0)
                            .ok_or_else(|| invalid(path, "invalid split offset"))?;
                        self.report
                            .metadata
                            .original_local_offsets
                            .insert(clip_id, Tick(ticks));
                    }
                    if let Some((offsets, curve)) = incoming {
                        if let Some(left) = previous_clip {
                            let edge = self.doc.crossfade(id, left, clip_id).ok_or_else(|| {
                                invalid(path, "transition does not form a clip overlap")
                            })?;
                            self.report
                                .metadata
                                .crossfades
                                .entry(left)
                                .or_default()
                                .insert(clip_id, offsets);
                            if let Some(Item::Transition(_, _, Some(saved))) =
                                previous.map(|item| item.item)
                            {
                                let envelope = crate::TransitionEnvelope {
                                    phase: saved.phase,
                                    rising_clip: if saved.rising_left { left } else { clip_id },
                                };
                                self.doc.set_transition_envelope(edge.id, envelope)
                            } else {
                                self.doc.set_transition_curve(edge.id, curve)
                            }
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
                    let metadata = non_null(&clip["metadata"]).cloned();
                    let effects = clip["effects"].as_array().cloned().unwrap_or_default();
                    if metadata.is_some() || !effects.is_empty() {
                        self.report.metadata.clip_properties.insert(
                            clip_id,
                            ClipProperties {
                                metadata,
                                effects,
                                warp_index: item.warp_index,
                            },
                        );
                    }
                    if item.nested_payload.is_none() {
                        self.markers(
                            clip,
                            path,
                            cursor.diff_i128(item.source_start),
                            MarkerScope::Clip(clip_id),
                            name(clip),
                        )?;
                    }
                    previous_clip = Some(clip_id);
                    cursor = add(cursor, item.duration, path)?;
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

    fn track_items<'json>(
        &mut self,
        track: &'json Value,
        path: &str,
    ) -> Result<Vec<TrackItem<'json>>> {
        let children = children(track, path)?;
        let mut items: Vec<TrackItem<'_>> = Vec::with_capacity(children.len());
        for (i, value) in children.iter().enumerate() {
            let path = format!("{path}.children[{i}]");
            let kind = schema(value);
            let nested = kind == "Stack" && self.bundle.is_some();
            if kind == "Clip" || nested {
                let item = self.clip_item(value, &path, nested)?;
                items.push(TrackItem { path, item });
                continue;
            }
            self.inspect(value, &path);
            let item = match kind {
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
                    let envelope = extension(value)
                        .get("envelope")
                        .map(|raw| {
                            serde_json::from_value(raw.clone())
                                .map_err(|_| invalid(&path, "invalid transition envelope"))
                        })
                        .transpose()?;
                    Item::Transition(offsets, curve, envelope)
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

    fn clip_item<'json>(
        &mut self,
        value: &'json Value,
        path: &str,
        nested: bool,
    ) -> Result<Item<'json>> {
        self.inspect_enabled(value, path);
        let (speed, warp_index) = self.clip_effects(value, path)?;
        let range_path = format!("{path}.source_range");
        let range = source_range(value)
            .map(|range| time::range_parts(range, &range_path, &mut self.report.diagnostics))
            .transpose()?;
        let ((source_start, duration), nested_payload) = if nested {
            self.nested_stack(value, path, range)?
        } else {
            (
                range.ok_or_else(|| invalid(&range_path, "expected TimeRange"))?,
                None,
            )
        };
        if duration == Tick::ZERO {
            self.unsupported(
                path,
                "zero-duration clip treated as a transparent transition separator",
            );
            self.omitted_markers(value, path);
            return Ok(Item::Gap(Tick::ZERO));
        }
        Ok(Item::Clip(ClipItem {
            value,
            source_start,
            duration,
            nested_payload,
            speed,
            warp_index,
        }))
    }

    fn nested_stack(
        &mut self,
        value: &Value,
        path: &str,
        range: Option<(Tick, Tick)>,
    ) -> Result<((Tick, Tick), Option<PayloadId>)> {
        if self.depth == MAX_SUBSEQUENCE_DEPTH {
            return Err(invalid(
                path,
                "OTIO sub-sequence nesting exceeds 16 child edges",
            ));
        }
        if let Some(range @ (_, Tick::ZERO)) = range {
            // Empty placements become gaps. Skip the subtree so no unreachable documents
            // are added to the bundle.
            return Ok((range, None));
        }
        let key = if let Some(key) = explicit_payload(value) {
            if let Some(claimed @ false) = self.reserved_payloads.get_mut(&key) {
                *claimed = true;
                key
            } else {
                diagnostic(
                    &mut self.report.diagnostics,
                    DiagnosticKind::UnsupportedProperty,
                    path,
                    "assigned a distinct payload to a nested stack with a shared payload key",
                );
                self.allocate_payload(path)?
            }
        } else {
            self.allocate_payload(path)?
        };
        let bundle = self
            .bundle
            .as_deref_mut()
            .ok_or_else(|| invalid(path, "nested stack requires a bundle"))?;
        let child_id = next_doc_id(path)?;
        let mut child = Importer::new(value, child_id, Some(bundle), self.depth + 1);
        child.read_origin(value, path)?;
        child.tracks(value, path)?;
        let origin = child.origin();
        child.markers(
            value,
            path,
            i128::from(origin.0),
            MarkerScope::Stack,
            "Stack markers",
        )?;
        let Importer { doc, report, .. } = child;
        let range = if let Some(range) = range {
            range
        } else {
            let end = report
                .metadata
                .track_ends
                .values()
                .copied()
                .max()
                .unwrap_or(origin);
            (origin, sub(end, origin, path)?)
        };
        if range.1 > Tick::ZERO {
            let reference = SubSequenceRef {
                scope_doc_id: self.doc.doc_id(),
                target_key: key,
            };
            bundle.children.insert(reference, doc);
            bundle.metadata.insert(child_id, report.metadata);
        }
        self.report.diagnostics.extend(report.diagnostics);
        Ok((range, Some(key)))
    }

    #[allow(clippy::float_cmp)]
    fn clip(
        &mut self,
        item: ClipItem<'_>,
        path: &str,
        placement: TickRange,
        lead: Tick,
        handles: Offsets,
    ) -> Result<Clip> {
        let value = item.value;
        let available = non_null(&media_reference(value)["available_range"]);
        let frame_rate = if let Some(rate) = non_null(&extension(value)["source_rate"]) {
            serde_json::from_value::<FrameRate>(rate.clone())
                .map_err(|_| invalid(path, "invalid dopesheet source_rate metadata"))?
        } else if let Some(source) = available.or_else(|| source_range(value)) {
            time::source_rate(&source["start_time"], path)?
        } else {
            self.doc.timebase().frame_rate
        };
        let payload = if let Some(key) = item.nested_payload {
            key
        } else {
            self.payload(value, path)?
        };
        let source_in = if item.speed == 1.0 {
            sub(item.source_start, lead, path)?
        } else {
            item.source_start
        };
        let mut clip = Clip::new(placement, source_in, frame_rate, payload)
            .map_err(|error| core_error(path, error))?;
        clip.time_warp = ClipTimeWarp::Linear(item.speed);
        if item.speed != 0.0 && item.speed != 1.0 {
            // Place the declared source start at the cut. Mapping the incoming handle with
            // this negative phase also works for reverse and sub-tick source offsets.
            clip.warp_phase_offset = Tick(-lead.0);
            restore_warp_anchor(&mut clip, item, lead);
        }
        if let Some(available) = available {
            clip.available_range = Some(time::range(
                available,
                &format!("{path}.available_range"),
                &mut self.report.diagnostics,
            )?);
            let min = Tick(-handles.before.0);
            let max = add(clip.duration, handles.after, path)?;
            if clip.validate_source_window(min, max, None).is_err() {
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

    fn clip_track(&mut self, name: &str, path: &str) -> Result<TrackId> {
        self.named_track(
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
            name,
            path,
        )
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
        explicit_payload(value).map_or_else(|| self.allocate_payload(path), Ok)
    }

    fn allocate_payload(&mut self, path: &str) -> Result<PayloadId> {
        loop {
            let id = self.next_payload;
            self.next_payload = id
                .checked_add(1)
                .ok_or_else(|| invalid(path, "ran out of payload IDs"))?;
            if !self.reserved_payloads.contains_key(&PayloadId(id)) {
                return Ok(PayloadId(id));
            }
        }
    }

    fn clip_effects(&mut self, value: &Value, path: &str) -> Result<(f64, Option<usize>)> {
        let mut warp = (1.0, None);
        if let Some(effects) = value["effects"].as_array() {
            for (index, effect) in effects.iter().enumerate() {
                let path = format!("{path}.effects[{index}]");
                let speed = if effect["enabled"].as_bool() == Some(false) {
                    None
                } else {
                    match effect["OTIO_SCHEMA"].as_str() {
                        Some("FreezeFrame.1") => Some(0.0),
                        Some("LinearTimeWarp.1") => Some(
                            effect["time_scalar"]
                                .as_f64()
                                .filter(|scalar| scalar.is_finite())
                                .ok_or_else(|| invalid(&path, "expected a finite time_scalar"))?,
                        ),
                        _ => None,
                    }
                };
                if let Some(speed) = speed {
                    if warp.1.is_some() {
                        return Err(invalid(&path, "multiple time warp effects on one item"));
                    }
                    warp = (speed, Some(index));
                } else {
                    diagnostic(
                        &mut self.report.diagnostics,
                        DiagnosticKind::UnsupportedEffect,
                        &path,
                        format!(
                            "preserved effect {} without evaluating it",
                            effect_name(effect)
                        ),
                    );
                }
            }
        }
        Ok(warp)
    }

    fn inspect(&mut self, value: &Value, path: &str) {
        if let Some(effects) = value["effects"].as_array() {
            for (index, effect) in effects.iter().enumerate() {
                diagnostic(
                    &mut self.report.diagnostics,
                    DiagnosticKind::UnsupportedEffect,
                    &format!("{path}.effects[{index}]"),
                    format!("omitted effect {}", effect_name(effect)),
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
        self.inspect_enabled(value, path);
    }

    fn inspect_enabled(&mut self, value: &Value, path: &str) {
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

fn next_doc_id(path: &str) -> Result<DocId> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let mut id = NEXT.load(Ordering::Relaxed);
    loop {
        let next = id
            .checked_add(1)
            .ok_or_else(|| invalid(path, "ran out of document IDs"))?;
        match NEXT.compare_exchange_weak(id, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return Ok(DocId(id)),
            Err(current) => id = current,
        }
    }
}

fn effect_name(effect: &Value) -> &str {
    effect["effect_name"]
        .as_str()
        .unwrap_or_else(|| schema(effect))
}

fn explicit_payload(value: &Value) -> Option<PayloadId> {
    extension(value)["payload"].as_u64().map(PayloadId)
}

fn media_reference(value: &Value) -> &Value {
    let active = value["active_media_reference_key"]
        .as_str()
        .unwrap_or("DEFAULT_MEDIA");
    non_null(&value["media_references"][active]).unwrap_or(&value["media_reference"])
}

fn source_range(value: &Value) -> Option<&Value> {
    non_null(&value["source_range"])
        .or_else(|| non_null(&media_reference(value)["available_range"]))
}

fn restore_warp_anchor(clip: &mut Clip, item: ClipItem<'_>, lead: Tick) {
    let Some(value) = non_null(&extension(item.value)["warp_anchor"]) else {
        return;
    };
    if let Ok(anchor) = serde_json::from_value::<time::WarpAnchor>(value.clone())
        && anchor.time_scalar.to_bits() == item.speed.to_bits()
        && let Some(phase) = anchor.cut_phase.checked_sub(i128::from(lead.0))
        && let Ok(phase) = i64::try_from(phase)
    {
        let candidate = Clip {
            source_in: anchor.source_in,
            warp_phase_offset: Tick(phase),
            ..clip.clone()
        };
        // An external editor can move the cut or change the effect without updating metadata.
        if candidate
            .source_tick_at(lead.into(), None)
            .ok()
            .and_then(crate::TickReal::round_tick)
            == Some(item.source_start)
        {
            *clip = candidate;
        }
    }
}

fn overlap_duration(transition: Option<(Offsets, TransitionCurve)>, path: &str) -> Result<Tick> {
    transition.map_or(Ok(Tick::ZERO), |(offsets, _)| offsets.duration(path))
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
