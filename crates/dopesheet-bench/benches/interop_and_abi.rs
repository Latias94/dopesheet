//! Criterion benchmarks for interchange (glTF/OTIO), linked multi-view panes, and native WASM snapshot packing.

#![forbid(unsafe_code)]

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use dopesheet::curve::{Interpolation, KeyTangent};
use dopesheet::gltf::{
    GltfBinding, GltfMetadata, GltfTargetPath, GltfTrackBinding, export_gltf_json, import_gltf_json,
};
use dopesheet::model::{ChannelGroup, CurveKey, CurveTrack, QuatTrack, TimelineDoc, TrackKind};
use dopesheet::otio::{export_otio_bundle, import_otio_bundle};
use dopesheet::{DocId, Tick};
use dopesheet_bench::{SEC, build_filtered_studio_views, build_warm_wasm_studio};
use serde_json::{Value, json};

const JOINT_COUNT: usize = 64;
const JOINT_KEYS: usize = 120;
// Uniform key times on a binary-fraction grid survive glTF's f32 timestamps exactly.
const GLTF_KEY_STEP: i64 = SEC / 32;

fn build_skeleton_animation() -> (TimelineDoc, GltfMetadata) {
    let mut doc = TimelineDoc::new(DocId(60));
    let mut metadata = GltfMetadata::new(doc.doc_id());
    metadata.animation_names.push(Some("Walk".into()));
    for joint in 0..JOINT_COUNT {
        metadata.node_names.push(Some(format!("Joint_{joint:02}")));
        let parent = doc.add_track(None, TrackKind::Group).unwrap();
        let translation = std::array::from_fn(|axis| {
            let rest_offset = 0.015 * (joint + axis) as f64;
            let curve = cubic_scalar(rest_offset, 0.15, joint, axis);
            doc.add_track(Some(parent), TrackKind::Curve(curve))
                .unwrap()
        });
        let scale = std::array::from_fn(|axis| {
            let curve = cubic_scalar(1.0, 0.05, joint, axis);
            doc.add_track(Some(parent), TrackKind::Curve(curve))
                .unwrap()
        });
        let mut rotation = QuatTrack::default();
        for key in 0..JOINT_KEYS {
            let half_angle = 0.025 * key as f64 + joint as f64 * 0.08;
            let (sin, cos) = half_angle.sin_cos();
            let speed = 0.025 / GLTF_KEY_STEP as f64;
            let derivative = [0.0, cos * speed, 0.0, -sin * speed];
            rotation
                .insert_hermite_key(
                    Tick(key as i64 * GLTF_KEY_STEP),
                    [0.0, sin, 0.0, cos],
                    derivative,
                    derivative,
                )
                .unwrap();
        }
        let rotation = doc
            .add_track(Some(parent), TrackKind::Quat(rotation))
            .unwrap();
        for (path, target) in [
            (
                GltfTargetPath::Translation,
                GltfTrackBinding::Group(
                    doc.add_channel_group(ChannelGroup::Vec3(translation))
                        .unwrap(),
                ),
            ),
            (GltfTargetPath::Rotation, GltfTrackBinding::Track(rotation)),
            (
                GltfTargetPath::Scale,
                GltfTrackBinding::Group(doc.add_channel_group(ChannelGroup::Vec3(scale)).unwrap()),
            ),
        ] {
            metadata.bindings.push(GltfBinding {
                animation_index: 0,
                node_index: joint,
                path,
                morph_index: None,
                target,
            });
        }
    }
    (doc, metadata)
}

fn cubic_scalar(base: f64, amplitude: f64, joint: usize, axis: usize) -> CurveTrack {
    let mut curve = CurveTrack::default();
    let handle_ticks = GLTF_KEY_STEP as f64 / 3.0;
    for key in 0..JOINT_KEYS {
        let phase = 0.09 * key as f64 + joint as f64 * 0.13 + axis as f64 * 0.7;
        let (sin, cos) = phase.sin_cos();
        let handle_value = amplitude * cos * 0.09 / 3.0;
        curve
            .insert_key(CurveKey::new(
                Tick(key as i64 * GLTF_KEY_STEP),
                base + amplitude * sin,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    in_dt: -handle_ticks,
                    out_dt: handle_ticks,
                    in_dv: -handle_value,
                    out_dv: handle_value,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
    }
    curve
}

fn bench_gltf(c: &mut Criterion) {
    let (doc, metadata) = build_skeleton_animation();
    let (encoded, _) = export_gltf_json(&doc, &metadata).unwrap();
    let manifest: Value = serde_json::from_str(&encoded).unwrap();
    let samplers = manifest["animations"][0]["samplers"].as_array().unwrap();
    assert_eq!(samplers.len(), JOINT_COUNT * 3);
    for sampler in samplers {
        assert_eq!(sampler["interpolation"], "CUBICSPLINE");
        let input = sampler["input"].as_u64().unwrap() as usize;
        assert_eq!(manifest["accessors"][input]["count"], JOINT_KEYS);
    }

    let mut group = c.benchmark_group("interop_gltf");
    group.throughput(Throughput::Elements((JOINT_COUNT * 3 * JOINT_KEYS) as u64));
    group.bench_function("gltf_export_64_joints_cubicspline", |b| {
        b.iter(|| black_box(export_gltf_json(black_box(&doc), &metadata).unwrap()));
    });
    group.bench_function("gltf_import_64_joints_cubicspline", |b| {
        b.iter(|| black_box(import_gltf_json(black_box(&encoded), DocId(61)).unwrap()));
    });
    group.finish();
}

fn rational_time(frames: i64) -> Value {
    json!({"OTIO_SCHEMA": "RationalTime.1", "value": frames, "rate": 24})
}

fn source_range(start: i64, duration: i64) -> Value {
    json!({
        "OTIO_SCHEMA": "TimeRange.1",
        "start_time": rational_time(start),
        "duration": rational_time(duration),
    })
}

fn video_track(children: Vec<Value>) -> Value {
    json!({"OTIO_SCHEMA": "Track.1", "kind": "Video", "children": Value::Array(children)})
}

fn nested_otio_json() -> String {
    let shot = |name| {
        json!({
            "OTIO_SCHEMA": "Clip.2",
            "name": name,
            "source_range": source_range(24, 96),
            "media_reference": {
                "OTIO_SCHEMA": "ExternalReference.1",
                "target_url": format!("{name}.mov"),
                "available_range": source_range(0, 480),
            },
        })
    };
    let dissolve = || {
        json!({
            "OTIO_SCHEMA": "Transition.1",
            "transition_type": "SMPTE_Dissolve",
            "in_offset": rational_time(6),
            "out_offset": rational_time(6),
        })
    };
    let stack = |name, children, effects: Vec<Value>| {
        json!({
            "OTIO_SCHEMA": "Stack.1",
            "name": name,
            "source_range": source_range(12, 72),
            "children": [video_track(children)],
            "effects": Value::Array(effects),
        })
    };

    let leaf = stack(
        "Detail",
        vec![shot("Plate A"), dissolve(), shot("Plate B")],
        vec![json!({
            "OTIO_SCHEMA": "FreezeFrame.1",
            "name": "Hold",
        })],
    );
    let middle = stack("Assembly", vec![leaf, shot("Insert")], vec![]);
    let outer = stack(
        "Scene",
        vec![middle, shot("Wide")],
        vec![
            json!({"OTIO_SCHEMA": "LinearTimeWarp.1", "name": "Speed up", "time_scalar": 1.5}),
            json!({"OTIO_SCHEMA": "Effect.1", "name": "BenchColorGrade", "effect_name": "CustomLUT", "metadata": {"mix": 0.6}}),
        ],
    );
    json!({
        "OTIO_SCHEMA": "Timeline.1",
        "name": "Nested Edit",
        "tracks": {
            "OTIO_SCHEMA": "Stack.1",
            "children": [video_track(vec![outer, dissolve(), shot("Outro")])],
        },
    })
    .to_string()
}

fn bench_otio(c: &mut Criterion) {
    let source = nested_otio_json();
    let (bundle, _) = import_otio_bundle(&source).unwrap();
    assert_eq!(bundle.children.len(), 3);
    let track = bundle.root.root_tracks()[0];
    let clips = bundle.root.clip_track(track).unwrap().clips();
    assert!(bundle.root.crossfade(track, clips[0], clips[1]).is_some());
    let (encoded, _) = export_otio_bundle(&bundle).unwrap();
    for required in ["LinearTimeWarp.1", "FreezeFrame.1", "BenchColorGrade"] {
        assert!(encoded.contains(required), "missing OTIO effect {required}");
    }

    let mut group = c.benchmark_group("interop_otio");
    group.throughput(Throughput::Bytes(encoded.len() as u64));
    group.bench_function("otio_bundle_export_nested", |b| {
        b.iter(|| black_box(export_otio_bundle(black_box(&bundle)).unwrap()));
    });
    group.throughput(Throughput::Bytes(source.len() as u64));
    group.bench_function("otio_bundle_import_nested", |b| {
        b.iter(|| black_box(import_otio_bundle(black_box(&source)).unwrap()));
    });
    group.finish();
}

fn bench_multiview(c: &mut Criterion) {
    let (mut host, [dope_sheet, graph]) = build_filtered_studio_views();
    assert_eq!(
        host.rebuild_snapshot(dope_sheet)
            .unwrap()
            .visible_rows
            .len(),
        1
    );
    assert_eq!(host.rebuild_snapshot(graph).unwrap().m4_strips.len(), 1);
    let mut group = c.benchmark_group("multiview_and_filter");
    group.throughput(Throughput::Elements(2));
    group.bench_function("multiview_2pane_filtered_snapshot_100k", |b| {
        b.iter(|| {
            black_box(host.rebuild_snapshot(dope_sheet).unwrap());
            black_box(host.rebuild_snapshot(graph).unwrap());
        });
    });
    group.finish();
}

fn bench_wasm_bridge(c: &mut Criterion) {
    let mut studio = build_warm_wasm_studio();
    assert_ne!(studio.curve_ranges().len(), 0);
    assert_eq!(studio.dirty_ranges_stride(), 4);

    let mut group = c.benchmark_group("wasm_bridge");
    group.bench_function("wasm_studio_100k_rebuild_snapshot_native", |b| {
        // This entry point also packs the reusable buffers exposed to JavaScript.
        b.iter(|| black_box(studio.rebuild_snapshot().expect("native studio snapshot")));
    });
    group.finish();
}

criterion_group!(
    benches,
    bench_gltf,
    bench_otio,
    bench_multiview,
    bench_wasm_bridge
);
criterion_main!(benches);
