use alloc::{
    string::{String, ToString},
    vec,
    vec::Vec,
};

use serde_json::{Value, json};

use crate::curve::{Interpolation, KeyTangent};
use crate::eval::{evaluate_subsequence_curves, sample_subsequence_clips};
use crate::model::{
    Clip, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack, Marker, MarkerTrack,
    TimelineDoc, TrackKind,
};
use crate::nle::{TrimEdge, apply_plan, plan_split, plan_trim};
use crate::transaction::HistoryStack;
use crate::{
    CoreError, DocId, FLICKS_PER_SECOND, FrameRate, PayloadId, SubSequenceBinding,
    SubSequenceConfig, SubSequenceRef, SubSequenceResolver, Tick, TickRange, TickReal, TrackId,
};

use super::{
    DiagnosticKind, OtioError, export_otio_bundle, export_otio_json,
    export_otio_json_with_metadata, import_otio_bundle, import_otio_json,
};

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

    let split_plan = crate::nle::plan_split(&doc, clip_id, Tick(40 * frame))
        .unwrap()
        .into_inner()
        .expect("nonempty NLE edit");
    assert!(apply_plan(&mut doc, &split_plan).unwrap().is_changed());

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

fn seconds(value: i64) -> Tick {
    Tick(value * FLICKS_PER_SECOND)
}

fn rational_time(seconds: i64) -> Value {
    json!({"OTIO_SCHEMA": "RationalTime.1", "value": 24 * seconds, "rate": 24})
}

fn time_range(start: i64, duration: i64) -> Value {
    json!({
        "OTIO_SCHEMA": "TimeRange.1",
        "start_time": rational_time(start),
        "duration": rational_time(duration),
    })
}

fn track(items: Vec<Value>) -> Value {
    json!({"OTIO_SCHEMA": "Track.1", "kind": "Video", "children": Value::Array(items)})
}

fn timeline(items: Vec<Value>) -> Value {
    json!({"OTIO_SCHEMA": "Timeline.1", "tracks": {
        "OTIO_SCHEMA": "Stack.1", "children": [track(items)],
    }})
}

fn clip(start: i64, duration: i64, effects: Vec<Value>) -> Value {
    json!({"OTIO_SCHEMA": "Clip.2", "source_range": time_range(start, duration), "effects": Value::Array(effects)})
}

fn clip_track(doc: &TimelineDoc) -> (TrackId, &ClipTrack) {
    doc.tracks()
        .find_map(|(id, entry)| match entry.kind() {
            TrackKind::Clip(track) => Some((id, track)),
            _ => None,
        })
        .unwrap()
}

#[allow(clippy::float_cmp)]
fn warp_effect(speed: f64) -> Value {
    let schema = if speed == 0.0 {
        "FreezeFrame.1"
    } else {
        "LinearTimeWarp.1"
    };
    json!({
        "OTIO_SCHEMA": schema,
        "name": "Editorial speed",
        "metadata": {"editor": {"locked": true}},
        "time_scalar": speed,
    })
}

#[test]
fn otio_linear_warps_and_freeze_follow_source_time_through_trim_and_split() {
    for (speed, after_two, after_four, at_end) in [
        (2.0, 44, 48, 60),
        (0.5, 41, 42, 45),
        (-2.0, 36, 32, 20),
        (0.0, 40, 40, 40),
    ] {
        let effect = warp_effect(speed);
        let raw = timeline(vec![clip(40, 10, vec![effect.clone()])]);
        let (mut doc, report) = import_otio_json(&raw.to_string(), DocId(60)).unwrap();
        assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
        let (track, clips) = clip_track(&doc);
        let original = clips.clips()[0];
        assert_eq!(
            doc.clip(original).unwrap().time_warp,
            ClipTimeWarp::Linear(speed)
        );
        assert_eq!(doc.clip(original).unwrap().duration, seconds(10));
        assert_eq!(
            doc.clip_source_tick_at(original, seconds(10).into())
                .unwrap(),
            seconds(at_end).into()
        );

        let trim = plan_trim(&doc, original, TrimEdge::Head, seconds(2).0)
            .unwrap()
            .into_inner()
            .expect("nonempty NLE edit");
        assert!(apply_plan(&mut doc, &trim).unwrap().is_changed());
        let split = plan_split(&doc, original, seconds(4))
            .unwrap()
            .into_inner()
            .expect("nonempty NLE edit");
        assert!(apply_plan(&mut doc, &split).unwrap().is_changed());
        let mut metadata = report.metadata;
        metadata.propagate_split(&split.splits[0]);

        let (exported, report) = export_otio_json_with_metadata(&doc, &metadata).unwrap();
        assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
        let (restored, _) = import_otio_json(&exported, DocId(61)).unwrap();
        let (_, restored_clips) = clip_track(&restored);
        assert_eq!(restored_clips.clips().len(), 2);
        for (id, source, duration) in [
            (restored_clips.clips()[0], after_two, 2),
            (restored_clips.clips()[1], after_four, 6),
        ] {
            let restored_clip = restored.clip(id).unwrap();
            assert_eq!(restored_clip.duration, seconds(duration));
            assert_eq!(restored_clip.time_warp, ClipTimeWarp::Linear(speed));
            assert_eq!(
                restored.clip_source_tick_at(id, Tick::ZERO.into()).unwrap(),
                seconds(source).into()
            );
        }
        let serialized: Value = serde_json::from_str(&exported).unwrap();
        let items = serialized["tracks"]["children"][0]["children"]
            .as_array()
            .unwrap();
        let starts = [after_two, after_four];
        for (index, item) in items
            .iter()
            .filter(|v| v["OTIO_SCHEMA"] == "Clip.2")
            .enumerate()
        {
            assert_eq!(
                item["source_range"]["start_time"]["value"].as_i64(),
                Some(starts[index] * 24)
            );
            assert_eq!(item["effects"][0]["OTIO_SCHEMA"], effect["OTIO_SCHEMA"]);
            assert_eq!(item["effects"][0]["name"], effect["name"]);
            assert_eq!(item["effects"][0]["metadata"], effect["metadata"]);
        }
        assert_eq!(doc.clip_track(track).unwrap().clips().len(), 2);
    }
}

fn dissolve(before: i64, after: i64) -> Value {
    json!({
        "OTIO_SCHEMA": "Transition.1",
        "transition_type": "SMPTE_Dissolve",
        "in_offset": rational_time(before),
        "out_offset": rational_time(after),
    })
}

fn read_time(value: &Value) -> Tick {
    super::time::read(value, "", &mut Vec::new()).unwrap()
}

fn root_items(value: &Value) -> &[Value] {
    value["tracks"]["children"][0]["children"]
        .as_array()
        .unwrap()
}

#[test]
fn otio_warped_crossfade_handles_and_asymmetric_cut_survive_a_split() {
    for (effects, head_half_seconds, right_end) in [
        (vec![], 58, 38),
        (vec![warp_effect(0.0)], 60, 30),
        (vec![warp_effect(-0.5)], 61, 26),
    ] {
        let raw = timeline(vec![
            clip(40, 10, vec![warp_effect(2.0)]),
            dissolve(1, 2),
            clip(30, 8, effects),
        ]);
        let (mut doc, report) = import_otio_json(&raw.to_string(), DocId(70)).unwrap();
        let (track, clips) = clip_track(&doc);
        let left = clips.clips()[0];
        let split = plan_split(&doc, left, seconds(2))
            .unwrap()
            .into_inner()
            .expect("nonempty NLE edit");
        assert!(apply_plan(&mut doc, &split).unwrap().is_changed());
        let mut metadata = report.metadata;
        metadata.propagate_splits(&split.splits);
        let (exported, report) = export_otio_json_with_metadata(&doc, &metadata).unwrap();
        assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
        let serialized: Value = serde_json::from_str(&exported).unwrap();
        let items = root_items(&serialized);
        assert_eq!(items.len(), 4);
        assert_eq!(items[2]["OTIO_SCHEMA"], "Transition.1");
        assert_eq!(read_time(&items[2]["in_offset"]), seconds(1));
        assert_eq!(read_time(&items[2]["out_offset"]), seconds(2));
        assert_eq!(
            read_time(&items[1]["source_range"]["start_time"]),
            seconds(44)
        );
        assert_eq!(read_time(&items[1]["source_range"]["duration"]), seconds(8));
        assert_eq!(
            read_time(&items[3]["source_range"]["start_time"]),
            seconds(30)
        );

        let (restored, _) = import_otio_json(&exported, DocId(71)).unwrap();
        let (restored_track, clips) = clip_track(&restored);
        let left_tail = restored.clip(clips.clips()[1]).unwrap();
        let right = restored.clip(clips.clips()[2]).unwrap();
        assert!(
            restored
                .crossfade(restored_track, left_tail.id, right.id)
                .is_some()
        );
        assert_eq!(left_tail.duration, seconds(10));
        assert_eq!(
            left_tail
                .source_tick_at(left_tail.duration.into(), None)
                .unwrap(),
            seconds(64).into()
        );
        assert_eq!(right.start, seconds(9));
        assert_eq!(right.duration, seconds(9));
        let source_at_head = Tick(head_half_seconds * (FLICKS_PER_SECOND / 2));
        assert_eq!(
            right.source_tick_at(TickReal::ZERO, None).unwrap(),
            source_at_head.into()
        );
        assert_eq!(
            right.source_tick_at(right.duration.into(), None).unwrap(),
            seconds(right_end).into()
        );
        for (&old, &new) in doc
            .clip_track(track)
            .unwrap()
            .clips()
            .iter()
            .zip(clips.clips())
        {
            assert_eq!(
                doc.clip_source_tick_at(old, TickReal::ZERO).unwrap(),
                restored.clip_source_tick_at(new, TickReal::ZERO).unwrap()
            );
        }
    }
}

#[test]
fn otio_fractional_source_ticks_round_trip_through_a_split() {
    let raw = timeline(vec![clip(30, 5, vec![warp_effect(0.5)])]);
    let (mut doc, mut report) = import_otio_json(&raw.to_string(), DocId(72)).unwrap();
    let split = plan_split(&doc, clip_track(&doc).1.clips()[0], Tick(1))
        .unwrap()
        .into_inner()
        .expect("nonempty NLE edit");
    assert!(apply_plan(&mut doc, &split).unwrap().is_changed());
    report.metadata.propagate_splits(&split.splits);
    let (exported, export_report) = export_otio_json_with_metadata(&doc, &report.metadata).unwrap();
    assert!(
        export_report
            .diagnostics
            .iter()
            .any(|d| d.kind == DiagnosticKind::RoundedTime)
    );
    let (restored, _) = import_otio_json(&exported, DocId(73)).unwrap();
    let right = clip_track(&restored).1.clips()[1];
    let half_tick = TickReal(1_i128 << (TickReal::FRAC_BITS - 1));
    let expected = TickReal::from_tick(seconds(30))
        .checked_add(half_tick)
        .unwrap();
    assert_eq!(
        restored.clip_source_tick_at(right, TickReal::ZERO).unwrap(),
        expected
    );

    let mut edited: Value = serde_json::from_str(&exported).unwrap();
    edited["tracks"]["children"][0]["children"][1]["source_range"]["start_time"] =
        rational_time(31);
    let (restored, _) = import_otio_json(&edited.to_string(), DocId(73)).unwrap();
    let right = clip_track(&restored).1.clips()[1];
    assert_eq!(
        restored.clip_source_tick_at(right, TickReal::ZERO).unwrap(),
        seconds(31).into()
    );
}

#[test]
fn otio_rejects_conflicting_and_nonfinite_time_warps() {
    let raw = timeline(vec![clip(0, 10, vec![warp_effect(2.0), warp_effect(0.0)])]);
    let error = import_otio_json(&raw.to_string(), DocId(74)).unwrap_err();
    assert!(
        matches!(error, OtioError::Invalid { path, reason } if path.ends_with(".effects[1]") && reason.contains("multiple time warp"))
    );
    let mut effect = warp_effect(2.0);
    effect["time_scalar"] = serde_json::from_str("1e999").unwrap();
    let raw = timeline(vec![clip(0, 10, vec![effect])]);
    let error = import_otio_json(&raw.to_string(), DocId(74)).unwrap_err();
    assert!(
        matches!(error, OtioError::Invalid { reason, .. } if reason.contains("finite time_scalar"))
    );
}

#[test]
fn otio_curve_warp_emits_an_explicit_export_diagnostic() {
    let mut doc = TimelineDoc::new(DocId(75));
    let mut curve = CurveTrack::default();
    curve.set_default_value(2.0).unwrap();
    let warp = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
    let track = doc
        .add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap();
    let mut clip = Clip::new(
        TickRange::try_new(Tick::ZERO, seconds(5)).unwrap(),
        seconds(1),
        FrameRate::FPS_24,
        PayloadId(1),
    )
    .unwrap();
    clip.time_warp = ClipTimeWarp::Curve(crate::ScalarCurveRef(warp));
    doc.add_clip(track, clip).unwrap();
    let (exported, report) = export_otio_json(&doc).unwrap();
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.kind == DiagnosticKind::UnsupportedEffect
                && d.message.contains("curve time warp"))
    );
    let serialized: Value = serde_json::from_str(&exported).unwrap();
    assert_eq!(
        read_time(&root_items(&serialized)[0]["source_range"]["start_time"]),
        Tick(seconds(1).0 + 2)
    );
}

#[test]
fn otio_split_metadata_and_unknown_effects_survive_undo_and_redo() {
    let color = json!({"OTIO_SCHEMA": "ColorGrade.1", "effect_name": "LUT", "settings": {"mix": 0.8, "channels": [1, 2, null]}});
    let audio =
        json!({"OTIO_SCHEMA": "AudioGain.1", "metadata": {"vendor": "Gain"}, "gain_db": -3.2});
    let mut item = clip(5, 10, vec![color.clone(), warp_effect(2.0), audio.clone()]);
    item["name"] = json!("Aerial");
    item["metadata"] =
        json!({"vendor": {"scene": "forest", "take": 3}, "dopesheet": {"custom_field": "retain"}});
    let media = json!({
        "OTIO_SCHEMA": "ExternalReference.1",
        "target_url": "asset://aerial",
        "available_range": time_range(0, 40),
        "metadata": {"kind": "video"},
    });
    item["media_reference"] = media.clone();
    let raw = timeline(vec![item.clone()]);
    let (mut doc, report) = import_otio_json(&raw.to_string(), DocId(76)).unwrap();
    let original = clip_track(&doc).1.clips()[0];
    let plan = plan_split(&doc, original, seconds(2))
        .unwrap()
        .into_inner()
        .expect("nonempty NLE edit");
    let right = plan.splits[0].right;
    let mut history = HistoryStack::default();
    let applied = apply_plan(&mut doc, &plan).unwrap().into_inner().unwrap();
    history.record(applied, "Split Aerial").unwrap();
    let mut metadata = report.metadata;
    metadata.propagate_split(&plan.splits[0]);
    for id in [original, right] {
        assert_eq!(metadata.media[&id].media_reference.as_ref(), Some(&media));
        assert_eq!(metadata.clip_metadata(id), Some(&item["metadata"]));
        assert_eq!(
            metadata.clip_effects(id),
            item["effects"].as_array().unwrap()
        );
    }
    let verify_export = |doc: &TimelineDoc, count| {
        let (exported, report) = export_otio_json_with_metadata(doc, &metadata).unwrap();
        assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
        let parsed: Value = serde_json::from_str(&exported).unwrap();
        assert_eq!(root_items(&parsed).len(), count);
        for clip in root_items(&parsed) {
            assert_eq!(clip["media_references"]["DEFAULT_MEDIA"], media);
            assert_eq!(clip["name"], "Aerial");
            assert_eq!(clip["metadata"]["vendor"], item["metadata"]["vendor"]);
            assert_eq!(clip["metadata"]["dopesheet"]["custom_field"], "retain");
            assert_eq!(clip["effects"].as_array().unwrap().len(), 3);
            assert_eq!(clip["effects"][0], color);
            assert_eq!(clip["effects"][1]["OTIO_SCHEMA"], "LinearTimeWarp.1");
            assert_eq!(clip["effects"][2], audio);
        }
    };
    verify_export(&doc, 2);
    history.undo(&mut doc).unwrap().unwrap();
    assert!(doc.clip(right).is_none());
    verify_export(&doc, 1);
    history.redo(&mut doc).unwrap().unwrap();
    assert!(doc.clip(right).is_some());
    verify_export(&doc, 2);
}

fn stack(items: Vec<Value>) -> Value {
    json!({"OTIO_SCHEMA": "Stack.1", "children": [track(items)]})
}

fn nested_ref(doc: &TimelineDoc) -> SubSequenceRef {
    let id = clip_track(doc).1.clips()[0];
    SubSequenceRef {
        scope_doc_id: doc.doc_id(),
        target_key: doc.clip(id).unwrap().payload,
    }
}

#[test]
fn otio_nested_stack_round_trip_and_subsequence_evaluation() {
    let mut frozen = json!({"OTIO_SCHEMA": "Stack.1", "children": [clip(0, 6, vec![])]});
    frozen["source_range"] = time_range(2, 8);
    frozen["effects"] = json!([warp_effect(0.0)]);
    let mut inner_track = track(vec![frozen, dissolve(1, 2), clip(5, 4, vec![])]);
    inner_track["kind"] = json!("Audio");
    let mut outer = json!({
        "OTIO_SCHEMA": "Stack.1",
        "name": "Scene",
        "children": [inner_track],
        "source_range": time_range(1, 5),
        "effects": [warp_effect(2.0), {"OTIO_SCHEMA": "ColorGrade.1", "name": "Tint"}],
        "metadata": {"editor": {"shot": 12}},
        "markers": [{"OTIO_SCHEMA": "Marker.2", "name": "Action", "color": "GREEN", "marked_range": time_range(3, 0)}],
    });
    outer["children"][0]["children"][2]["name"] = json!("Sound");
    let raw = timeline(vec![outer.clone()]);
    let (mut bundle, _) = import_otio_bundle(&raw.to_string()).unwrap();
    assert_eq!(bundle.children.len(), 2);
    let outer_ref = nested_ref(&bundle.root);
    let child = bundle.resolve(outer_ref).unwrap();
    let inner_ref = nested_ref(child);
    let grandchild = bundle.resolve(inner_ref).unwrap();
    assert_ne!(child.doc_id(), bundle.root.doc_id());
    assert_ne!(child.doc_id(), grandchild.doc_id());
    assert_ne!(bundle.root.doc_id(), grandchild.doc_id());
    let time = seconds(2).into();
    let root_track = clip_track(&bundle.root).0;
    let mut samples = Vec::new();
    sample_subsequence_clips(
        &bundle.root,
        &bundle,
        &[root_track],
        time,
        SubSequenceConfig::default(),
        &mut samples,
    )
    .unwrap();
    assert_eq!(samples.len(), 2);
    assert_eq!(samples[0].child_time, seconds(5).into());
    assert_eq!(samples[1].depth, 2);
    assert_eq!(samples[1].child_doc_id, grandchild.doc_id());
    assert_eq!(samples[1].child_time, seconds(2).into());

    // OTIO has no scalar animation tracks. Attach a host curve to the imported leaf document.
    let mut curve = CurveTrack::default();
    let tangent = KeyTangent {
        interpolation: Interpolation::Linear,
        ..KeyTangent::default()
    };
    for (time, value) in [(0, 0.0), (4, 12.0)] {
        curve
            .insert_key(CurveKey::new(seconds(time), value, tangent))
            .unwrap();
    }
    let curve = bundle
        .children
        .get_mut(&inner_ref)
        .unwrap()
        .add_track(None, TrackKind::Curve(curve))
        .unwrap();
    let mut output = [0.0];
    evaluate_subsequence_curves(
        &bundle.root,
        &bundle,
        &[root_track],
        &[SubSequenceBinding {
            child_track: curve,
            output_slot: 0,
        }],
        time,
        SubSequenceConfig::default(),
        &[0.0],
        &mut output,
    )
    .unwrap();
    assert_eq!(output.map(f64::to_bits), [6.0_f64.to_bits()]);

    let (exported, report) = export_otio_bundle(&bundle).unwrap();
    assert_eq!(report.diagnostics.len(), 1);
    assert_eq!(report.diagnostics[0].kind, DiagnosticKind::UnsupportedItem);
    let serialized: Value = serde_json::from_str(&exported).unwrap();
    let item = &root_items(&serialized)[0];
    assert_eq!(item["OTIO_SCHEMA"], "Stack.1");
    assert_eq!(item["name"], "Scene");
    assert_eq!(item["metadata"]["editor"], outer["metadata"]["editor"]);
    assert_eq!(item["effects"][1], outer["effects"][1]);
    assert_eq!(read_time(&item["source_range"]["start_time"]), seconds(1));
    assert_eq!(read_time(&item["source_range"]["duration"]), seconds(5));
    assert_eq!(item["markers"][0]["name"], "Action");
    assert_eq!(
        read_time(&item["markers"][0]["marked_range"]["start_time"]),
        seconds(3)
    );
    assert_eq!(item["children"][0]["kind"], "Audio");
    let children = item["children"][0]["children"].as_array().unwrap();
    assert_eq!(children[0]["OTIO_SCHEMA"], "Stack.1");
    assert_eq!(children[0]["effects"][0]["OTIO_SCHEMA"], "FreezeFrame.1");
    assert_eq!(
        children[0]["children"][0]["children"][0]["OTIO_SCHEMA"],
        "Clip.2"
    );
    assert_eq!(children[1]["OTIO_SCHEMA"], "Transition.1");
    assert_eq!(read_time(&children[1]["in_offset"]), seconds(1));
    assert_eq!(read_time(&children[1]["out_offset"]), seconds(2));
    assert_eq!(children[2]["name"], "Sound");
    let (restored, _) = import_otio_bundle(&exported).unwrap();
    assert_ne!(restored.root.doc_id(), bundle.root.doc_id());
    let mut restored_samples = Vec::new();
    sample_subsequence_clips(
        &restored.root,
        &restored,
        &[clip_track(&restored.root).0],
        time,
        SubSequenceConfig::default(),
        &mut restored_samples,
    )
    .unwrap();
    let restored_child = restored.resolve(nested_ref(&restored.root)).unwrap();
    let restored_leaf = restored.resolve(nested_ref(restored_child)).unwrap();
    assert_eq!(restored_samples.len(), samples.len());
    for ((original, reimported), (parent, child)) in samples.iter().zip(&restored_samples).zip([
        (restored.root.doc_id(), restored_child.doc_id()),
        (restored_child.doc_id(), restored_leaf.doc_id()),
    ]) {
        assert_eq!(
            *reimported,
            crate::eval::SubSequenceClipSample {
                parent_doc_id: parent,
                child_doc_id: child,
                ..*original
            }
        );
    }
}

#[test]
fn otio_bundle_reserves_media_payloads_and_omits_empty_stacks() {
    let mut media = clip(0, 2, vec![]);
    media["metadata"] = json!({"dopesheet": {"payload": 1}});
    let mut nested = stack(vec![clip(0, 3, vec![])]);
    nested["metadata"] = media["metadata"].clone();
    let mut empty = stack(vec![nested.clone()]);
    empty["source_range"] = time_range(0, 0);
    let raw = timeline(vec![nested.clone(), empty, media, nested]);
    let (bundle, _) = import_otio_bundle(&raw.to_string()).unwrap();
    assert_eq!(bundle.children.len(), 2);
    let (_, track) = clip_track(&bundle.root);
    let [first, media, last] = track.clips() else {
        panic!("expected three clips");
    };
    assert_eq!(bundle.root.clip(*media).unwrap().payload, PayloadId(1));
    let children = [first, last].map(|id| {
        let clip = bundle.root.clip(*id).unwrap();
        assert_eq!(clip.duration, seconds(3));
        bundle
            .resolve(SubSequenceRef {
                scope_doc_id: bundle.root.doc_id(),
                target_key: clip.payload,
            })
            .unwrap()
            .doc_id()
    });
    assert_ne!(children[0], children[1]);
}

#[test]
fn otio_bundle_rejects_cycles_and_bounds_nesting() {
    let mut item = clip(0, 1, vec![]);
    for _ in 0..16 {
        item = stack(vec![item]);
    }
    let raw = timeline(vec![item.clone()]);
    let (mut bundle, _) = import_otio_bundle(&raw.to_string()).unwrap();
    assert_eq!(bundle.children.len(), 16);
    let root_clip = bundle
        .root
        .clip(clip_track(&bundle.root).1.clips()[0])
        .unwrap();
    assert_eq!(root_clip.duration, seconds(1));
    let (exported, _) = export_otio_bundle(&bundle).unwrap();
    assert_eq!(import_otio_bundle(&exported).unwrap().0.children.len(), 16);

    let too_deep = timeline(vec![stack(vec![item])]);
    let error = import_otio_bundle(&too_deep.to_string()).unwrap_err();
    assert!(
        matches!(error, OtioError::Invalid { reason, .. } if reason.contains("nesting exceeds 16"))
    );
    let mut reference = nested_ref(&bundle.root);
    for _ in 1..16 {
        reference = nested_ref(bundle.resolve(reference).unwrap());
    }
    let leaf_ref = nested_ref(bundle.resolve(reference).unwrap());
    bundle
        .children
        .insert(leaf_ref, TimelineDoc::new(DocId(999)));
    let error = export_otio_bundle(&bundle).unwrap_err();
    assert!(
        matches!(error, OtioError::Invalid { reason, .. } if reason.contains("nesting exceeds 16"))
    );
    bundle.children.insert(leaf_ref, bundle.root.clone());
    let error = export_otio_bundle(&bundle).unwrap_err();
    assert!(matches!(
        error,
        OtioError::Core {
            error: CoreError::CycleDetected,
            ..
        }
    ));
}

#[test]
fn split_fade_phase_and_cumulative_lineage_survive_interchange() {
    let raw = timeline(vec![clip(0, 10, vec![])]);
    let (mut doc, report) = import_otio_json(&raw.to_string(), DocId(90)).unwrap();
    let mut meta = report.metadata;
    let (track, clips) = clip_track(&doc);
    let mut id = clips.clips()[0];
    let mut original = doc.clip(id).unwrap().clone();
    original.fades.incoming = Some(crate::FadeEnvelope {
        start: Tick::ZERO,
        duration: seconds(6),
        curve: crate::FadeCurve::SmoothStep,
    });
    doc.replace_clip(track, id, original).unwrap();
    for cut in [2, 3] {
        let plan = plan_split(&doc, id, seconds(cut))
            .unwrap()
            .into_inner()
            .unwrap();
        apply_plan(&mut doc, &plan).unwrap();
        meta.propagate_splits(&plan.splits);
        id = plan.splits[0].right;
    }
    assert_eq!(meta.original_local_offsets[&id], seconds(3));
    let (json, report) = export_otio_json_with_metadata(&doc, &meta).unwrap();
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.kind == DiagnosticKind::UnsupportedEffect && d.message.contains("phase"))
    );
    let (restored, report) = import_otio_json(&json, DocId(91)).unwrap();
    let ids = clip_track(&restored).1.clips();
    assert_eq!(ids.len(), 3);
    for (&before, &after) in doc.clip_track(track).unwrap().clips().iter().zip(ids) {
        assert_eq!(
            restored.clip(after).unwrap().fades,
            doc.clip(before).unwrap().fades
        );
        assert_eq!(
            report.metadata.original_local_offsets[&after],
            meta.original_local_offsets[&before]
        );
    }
}

#[test]
fn reversed_transition_restores_the_rising_side_by_position() {
    let raw = timeline(vec![clip(2, 8, vec![]), dissolve(1, 2), clip(4, 8, vec![])]);
    let (mut doc, report) = import_otio_json(&raw.to_string(), DocId(92)).unwrap();
    let (track, clips) = clip_track(&doc);
    let left = clips.clips()[0];
    let edge = doc.crossfade(track, left, clips.clips()[1]).unwrap();
    let mut envelope = edge.envelope;
    envelope.rising_clip = left;
    envelope.phase.start = seconds(-1);
    doc.set_transition_envelope(edge.id, envelope).unwrap();
    let (json, report) = export_otio_json_with_metadata(&doc, &report.metadata).unwrap();
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.kind == DiagnosticKind::UnsupportedTransition)
    );
    let (restored, _) = import_otio_json(&json, DocId(93)).unwrap();
    let (track, clips) = clip_track(&restored);
    let ids = clips.clips();
    let saved = restored.crossfade(track, ids[0], ids[1]).unwrap().envelope;
    assert_eq!(saved.rising_clip, ids[0]);
    assert_eq!(saved.phase, envelope.phase);
}
