use alloc::vec::Vec;

use serde_json::{Value, json};

use crate::model::{
    Clip, ClipPlacementPolicy, ClipTrack, Marker, MarkerTrack, TimelineDoc, TrackKind,
};
use crate::{DocId, FLICKS_PER_SECOND, FrameRate, PayloadId, Tick, TickRange};

use super::{DiagnosticKind, export_otio_json, export_otio_json_with_metadata, import_otio_json};

fn sample_otio_json() -> String {
    json!({
        "OTIO_SCHEMA": "Timeline.1",
        "name": "CutsceneA",
        "tracks": {
            "OTIO_SCHEMA": "Stack.1",
            "name": "tracks",
            "children": [
                {
                    "OTIO_SCHEMA": "Track.1",
                    "name": "V1",
                    "kind": "Video",
                    "children": [
                        {
                            "OTIO_SCHEMA": "Gap.1",
                            "name": "lead_gap",
                            "source_range": {
                                "OTIO_SCHEMA": "TimeRange.1",
                                "start_time": { "OTIO_SCHEMA": "RationalTime.1", "value": 0.0, "rate": 24.0 },
                                "duration": { "OTIO_SCHEMA": "RationalTime.1", "value": 24.0, "rate": 24.0 }
                            }
                        },
                        {
                            "OTIO_SCHEMA": "Clip.2",
                            "name": "Shot010",
                            "media_reference": {
                                "OTIO_SCHEMA": "ExternalReference.1",
                                "target_url": "file:///media/shot010.mov",
                                "available_range": {
                                    "OTIO_SCHEMA": "TimeRange.1",
                                    "start_time": { "OTIO_SCHEMA": "RationalTime.1", "value": 0.0, "rate": 24.0 },
                                    "duration": { "OTIO_SCHEMA": "RationalTime.1", "value": 120.0, "rate": 24.0 }
                                }
                            },
                            "source_range": {
                                "OTIO_SCHEMA": "TimeRange.1",
                                "start_time": { "OTIO_SCHEMA": "RationalTime.1", "value": 12.0, "rate": 24.0 },
                                "duration": { "OTIO_SCHEMA": "RationalTime.1", "value": 48.0, "rate": 24.0 }
                            },
                            "effects": [
                                {
                                    "OTIO_SCHEMA": "Effect.1",
                                    "name": "ColorGrade",
                                    "effect_name": "LUT"
                                }
                            ]
                        },
                        {
                            "OTIO_SCHEMA": "Transition.1",
                            "name": "Dissolve",
                            "transition_type": "SMPTE_Dissolve",
                            "in_offset": { "OTIO_SCHEMA": "RationalTime.1", "value": 6.0, "rate": 24.0 },
                            "out_offset": { "OTIO_SCHEMA": "RationalTime.1", "value": 6.0, "rate": 24.0 }
                        },
                        {
                            "OTIO_SCHEMA": "Clip.2",
                            "name": "Shot020",
                            "media_reference": {
                                "OTIO_SCHEMA": "ExternalReference.1",
                                "target_url": "file:///media/shot020.mov",
                                "available_range": {
                                    "OTIO_SCHEMA": "TimeRange.1",
                                    "start_time": { "OTIO_SCHEMA": "RationalTime.1", "value": 0.0, "rate": 24.0 },
                                    "duration": { "OTIO_SCHEMA": "RationalTime.1", "value": 120.0, "rate": 24.0 }
                                }
                            },
                            "source_range": {
                                "OTIO_SCHEMA": "TimeRange.1",
                                "start_time": { "OTIO_SCHEMA": "RationalTime.1", "value": 24.0, "rate": 24.0 },
                                "duration": { "OTIO_SCHEMA": "RationalTime.1", "value": 48.0, "rate": 24.0 }
                            }
                        }
                    ],
                    "markers": [
                        {
                            "OTIO_SCHEMA": "Marker.2",
                            "name": "CueBeat",
                            "color": "RED",
                            "marked_range": {
                                "OTIO_SCHEMA": "TimeRange.1",
                                "start_time": { "OTIO_SCHEMA": "RationalTime.1", "value": 36.0, "rate": 24.0 },
                                "duration": { "OTIO_SCHEMA": "RationalTime.1", "value": 0.0, "rate": 24.0 }
                            }
                        }
                    ]
                }
            ]
        }
    })
    .to_string()
}

#[test]
fn otio_import_and_export_round_trip_preserves_clips_gaps_transitions_and_diagnostics() {
    let raw = sample_otio_json();
    let (doc, report) = import_otio_json(&raw, DocId(42)).unwrap();
    assert_eq!(report.metadata.timeline_name, "CutsceneA");
    assert!(
        report
            .diagnostics
            .iter()
            .any(|diag| diag.kind == DiagnosticKind::UnsupportedEffect),
        "unsupported OTIO effect must be explicitly diagnosed"
    );

    let clip_tracks: Vec<_> = doc
        .tracks()
        .filter_map(|(id, entry)| match entry.kind() {
            TrackKind::Clip(track) => Some((id, track)),
            _ => None,
        })
        .collect();
    assert_eq!(clip_tracks.len(), 1);
    let (_, clip_track) = clip_tracks[0];
    assert_eq!(clip_track.clips().len(), 2);

    let left = doc.clip(clip_track.clips()[0]).unwrap();
    let right = doc.clip(clip_track.clips()[1]).unwrap();
    assert!(
        left.range().unwrap().end() > right.start,
        "dissolve transition should produce overlapping crossfade clips"
    );

    let (exported, export_report) = export_otio_json_with_metadata(&doc, &report.metadata).unwrap();
    assert_eq!(export_report.diagnostics.len(), 0);
    let parsed: Value = serde_json::from_str(&exported).unwrap();
    assert_eq!(parsed["OTIO_SCHEMA"], "Timeline.1");

    let (reimported, _) = import_otio_json(&exported, DocId(43)).unwrap();
    let reimported_clips: Vec<_> = reimported
        .tracks()
        .filter_map(|(_, entry)| match entry.kind() {
            TrackKind::Clip(track) => Some(track.clips().len()),
            _ => None,
        })
        .collect();
    assert_eq!(reimported_clips, [2]);
}

#[test]
fn otio_export_standalone_handles_implicit_gaps_and_markers() {
    let mut doc = TimelineDoc::new(DocId(7));
    let clips = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let sec = FLICKS_PER_SECOND;
    let first = Clip::new(
        TickRange::try_new(Tick(sec), Tick(2 * sec)).unwrap(),
        Tick::ZERO,
        FrameRate::FPS_24,
        PayloadId(1),
    )
    .unwrap();
    let second = Clip::new(
        TickRange::try_new(Tick(4 * sec), Tick(sec)).unwrap(),
        Tick::ZERO,
        FrameRate::FPS_24,
        PayloadId(2),
    )
    .unwrap();
    doc.add_clip(clips, first).unwrap();
    doc.add_clip(clips, second).unwrap();

    let markers = doc
        .add_track(None, TrackKind::Marker(MarkerTrack::default()))
        .unwrap();
    doc.add_marker(
        markers,
        Marker::new(
            TickRange::try_new(Tick(2 * sec), Tick::ZERO).unwrap(),
            PayloadId(99),
            "impact".into(),
        ),
    )
    .unwrap();

    let (json_out, _) = export_otio_json(&doc).unwrap();
    let (roundtrip, _) = import_otio_json(&json_out, DocId(8)).unwrap();
    let clip_count: usize = roundtrip
        .tracks()
        .filter_map(|(_, entry)| match entry.kind() {
            TrackKind::Clip(track) => Some(track.clips().len()),
            _ => None,
        })
        .sum();
    assert_eq!(clip_count, 2);
}

#[test]
fn otio_export_rejects_mismatched_metadata_doc_id() {
    let raw = sample_otio_json();
    let (_, report) = import_otio_json(&raw, DocId(100)).unwrap();
    let other_doc = TimelineDoc::new(DocId(200));
    assert!(export_otio_json_with_metadata(&other_doc, &report.metadata).is_err());
}

#[test]
fn otio_round_trip_preserves_unit_speed_split_and_head_trim_source_start() {
    let mut doc = TimelineDoc::new(DocId(55));
    let track = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let frame = FLICKS_PER_SECOND / 24;
    let source_in = Tick(100 * frame);
    let clip = Clip::new(
        TickRange::try_new(Tick::ZERO, Tick(100 * frame)).unwrap(),
        source_in,
        FrameRate::FPS_24,
        PayloadId(1),
    )
    .unwrap();
    let clip_id = doc.add_clip(track, clip).unwrap();

    let split_plan = crate::nle::plan_split(&doc, clip_id, Tick(40 * frame)).unwrap();
    crate::transaction::apply_delta(&mut doc, &split_plan.delta).unwrap();

    let (exported, export_report) = export_otio_json(&doc).unwrap();
    assert!(
        export_report.diagnostics.is_empty(),
        "1x split clips should export cleanly without unsupported effect diagnostics: {:?}",
        export_report.diagnostics
    );
    let (reimported, _) = import_otio_json(&exported, DocId(56)).unwrap();
    let clip_track = reimported
        .tracks()
        .find_map(|(_, entry)| match entry.kind() {
            TrackKind::Clip(t) => Some(t),
            _ => None,
        })
        .unwrap();
    assert_eq!(clip_track.clips().len(), 2);
    let right_id = clip_track.clips()[1];
    let right = reimported.clip(right_id).unwrap();
    assert_eq!(right.start, Tick(40 * frame));
    assert_eq!(
        reimported
            .clip_source_tick_at(right_id, crate::TickReal::ZERO)
            .unwrap(),
        crate::TickReal::from_tick(Tick(140 * frame))
    );
}
