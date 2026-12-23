use alloc::{borrow::Cow, string::ToString, vec, vec::Vec};
use core::{cell::Cell, f64::consts::FRAC_1_SQRT_2};

use serde_json::{Value, json};

use crate::{
    FLICKS_PER_SECOND, TickReal,
    curve::{CurveModifier, EasingSpec, Interpolation, QuatInterp},
    eval::{evaluate_curve_at, evaluate_quat_at},
    model::{ChannelGroup, QuatTrack, TrackKind},
};

use super::*;
use GltfTargetPath::{Rotation, Scale, Translation, Weights};

const DOC: DocId = DocId(71);
const SOURCE_NODE: usize = 1;

struct Fixture {
    root: Value,
    bytes: Vec<u8>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            root: json!({
                "asset": { "version": "2.0" },
                "nodes": [{ "name": "Unanimated" }, { "name": "Target" }],
                "animations": [], "accessors": [], "bufferViews": []
            }),
            bytes: Vec::new(),
        }
    }

    fn view(&mut self, data: &[u8], stride: Option<usize>) -> usize {
        let offset = self.bytes.len().next_multiple_of(4);
        self.bytes.resize(offset, 0);
        self.bytes.extend_from_slice(data);
        let views = self.root["bufferViews"].as_array_mut().unwrap();
        let index = views.len();
        let mut view = json!({ "buffer": 0, "byteOffset": offset, "byteLength": data.len() });
        if let Some(stride) = stride {
            view["byteStride"] = json!(stride);
        }
        views.push(view);
        index
    }

    fn accessor(&mut self, accessor: Value) -> usize {
        let accessors = self.root["accessors"].as_array_mut().unwrap();
        let index = accessors.len();
        accessors.push(accessor);
        index
    }

    fn floats(&mut self, components: usize, values: &[f32]) -> usize {
        let bytes: Vec<_> = values.iter().copied().flat_map(f32::to_le_bytes).collect();
        let view = self.view(&bytes, None);
        let element = ["", "SCALAR", "VEC2", "VEC3", "VEC4"][components];
        let mut accessor = json!({ "bufferView": view, "componentType": 5126,
            "count": values.len() / components, "type": element });
        if components == 1 && values.iter().all(|value| value.is_finite()) {
            let min = values.iter().copied().fold(f32::INFINITY, f32::min);
            let max = values.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            accessor["min"] = json!([min]);
            accessor["max"] = json!([max]);
        }
        self.accessor(accessor)
    }

    fn animation(&mut self, name: &str, mode: &str, channels: &[(GltfTargetPath, usize, usize)]) {
        let targets: Vec<_> = channels.iter().enumerate().map(|(index, &(path, _, _))| {
            json!({ "sampler": index, "target": { "node": SOURCE_NODE, "path": path } })
        }).collect();
        let samplers: Vec<_> = channels.iter().map(|&(_, input, output)| {
            json!({ "input": input, "output": output, "interpolation": mode })
        }).collect();
        self.root["animations"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "name": name, "channels": targets, "samplers": samplers }));
    }

    fn morphs(&mut self, count: usize) {
        self.root["nodes"][SOURCE_NODE]["mesh"] = json!(0);
        let position = self.floats(3, &[0.0; 3]);
        self.root["accessors"][position]["min"] = json!([0, 0, 0]);
        self.root["accessors"][position]["max"] = json!([0, 0, 0]);
        self.root["meshes"] = json!([{ "primitives": [{ "attributes": { "POSITION": position },
            "mode": 0, "targets": vec![json!({ "POSITION": position }); count] }] }]);
    }

    fn embedded(&self) -> Value {
        self.with_uri(&base64::encode(&self.bytes).unwrap())
    }

    fn with_uri(&self, uri: &str) -> Value {
        let mut value = self.root.clone();
        value["buffers"] = json!([{ "uri": uri, "byteLength": self.bytes.len() }]);
        value
    }

    fn import(&self) -> (TimelineDoc, GltfImportReport) {
        import_gltf_json(&self.embedded().to_string(), DOC).unwrap()
    }
}

fn bind_group(doc: &TimelineDoc, binding: &GltfBinding) -> [TrackId; 3] {
    let GltfTrackBinding::Group(group) = binding.target else {
        panic!("expected a group")
    };
    let Some(ChannelGroup::Vec3(tracks)) = doc.channel_group(group) else {
        panic!("expected Vec3")
    };
    *tracks
}

fn bind_track(binding: &GltfBinding) -> TrackId {
    let GltfTrackBinding::Track(track) = binding.target else {
        panic!("expected a track")
    };
    track
}

fn rotation_track(doc: &TimelineDoc, track: TrackId) -> &QuatTrack {
    let TrackKind::Quat(curve) = doc.track(track).unwrap().kind() else {
        panic!("expected a quaternion track")
    };
    curve
}

fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-8,
        "expected {expected}, got {actual}"
    );
}

fn sample_bytes(asset: &Value, accessor: &Value) -> Vec<f32> {
    let view = &asset["bufferViews"][accessor["bufferView"].as_u64().unwrap() as usize];
    let buffer = &asset["buffers"][view["buffer"].as_u64().unwrap() as usize];
    let len = buffer["byteLength"].as_u64().unwrap() as usize;
    let bytes = base64::decode(buffer["uri"].as_str().unwrap(), "$", len, len).unwrap();
    let offset = view["byteOffset"].as_u64().unwrap() as usize;
    let size = view["byteLength"].as_u64().unwrap() as usize;
    bytes[offset..offset + size]
        .as_chunks::<4>()
        .0
        .iter()
        .copied()
        .map(f32::from_le_bytes)
        .collect()
}

fn cubic_samples<const N: usize>(rows: [[f32; N]; 3], cubic: bool) -> Vec<f32> {
    let mut out = Vec::new();
    for (key, row) in rows.into_iter().enumerate() {
        if cubic {
            out.extend((0..N).map(|axis| (key + axis + 1) as f32));
        }
        out.extend(row);
        if cubic {
            out.extend((0..N).map(|axis| -2.0 * (key + axis + 1) as f32));
        }
    }
    out
}

#[test]
fn all_interpolations_and_targets_round_trip() {
    let mut fixture = Fixture::new();
    fixture.morphs(3);
    let input = fixture.floats(1, &[0.0, 0.5, 2.0]);
    let translation = [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]];
    let scale = [[1.0, 1.5, 2.0], [2.0, 2.5, 3.0], [3.0, 3.5, 4.0]];
    let rotation = [
        [0.0, -0.0, 0.0, 1.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, -1.0],
    ];
    let weights = [[0.125, 0.5, 0.875], [0.25, 0.625, 1.0], [0.375, 0.75, 0.0]];
    let modes = ["STEP", "LINEAR", "CUBICSPLINE"];
    let paths = [Rotation, Weights, Scale, Translation];
    let mut expected = Vec::new();
    for mode in modes {
        let cubic = mode == "CUBICSPLINE";
        let output = [
            cubic_samples(rotation, cubic),
            cubic_samples(weights, cubic),
            cubic_samples(scale, cubic),
            cubic_samples(translation, cubic),
        ];
        let widths = [4, 1, 3, 3];
        let channels: Vec<_> = paths
            .into_iter()
            .zip(widths)
            .zip(&output)
            .map(|((path, width), values)| (path, input, fixture.floats(width, values)))
            .collect();
        fixture.animation(mode, mode, &channels);
        expected.push(output);
    }
    let (doc, report) = fixture.import();
    assert_eq!(report.metadata.bindings.len(), 18);
    for (animation, bindings) in report
        .metadata
        .bindings
        .as_chunks::<6>()
        .0
        .iter()
        .enumerate()
    {
        assert!(bindings.iter().all(
            |binding| binding.animation_index == animation && binding.node_index == SOURCE_NODE
        ));
        assert_eq!(
            report.metadata.animation_names[animation].as_deref(),
            Some(modes[animation])
        );
        let value = rotation_track(&doc, bind_track(&bindings[0]));
        assert_eq!(
            value.interps(),
            &[[
                QuatInterp::Constant,
                QuatInterp::Slerp,
                QuatInterp::CubicHermite
            ][animation]; 3]
        );
        assert!(value.quats()[0][1].is_sign_negative());
        assert!(value.quats()[2][3].is_sign_negative());
        for (axis, binding) in bindings[1..4].iter().enumerate() {
            assert_eq!((binding.path, binding.morph_index), (Weights, Some(axis)));
            let curve = doc.curve_track(bind_track(binding)).unwrap();
            for (value, row) in curve.values().iter().zip(weights) {
                close(*value, f64::from(row[axis]));
            }
        }
        for (binding, values) in bindings[4..].iter().zip([scale, translation]) {
            let tracks = bind_group(&doc, binding);
            for (axis, track) in tracks.into_iter().enumerate() {
                let curve = doc.curve_track(track).unwrap();
                let interpolation = [
                    Interpolation::Constant,
                    Interpolation::Linear,
                    Interpolation::CubicBezier,
                ][animation];
                assert!(
                    curve
                        .tangents()
                        .iter()
                        .all(|tangent| tangent.interpolation == interpolation)
                );
                for (value, row) in curve.values().iter().zip(values) {
                    close(*value, f64::from(row[axis]));
                }
            }
        }
    }
    let (encoded, export) = export_gltf_json(&doc, &report.metadata).unwrap();
    assert!(
        export
            .diagnostics
            .iter()
            .any(|d| d.kind == GltfDiagnosticKind::NonUniformSpans)
    );
    assert!(
        export
            .diagnostics
            .iter()
            .any(|d| d.kind == GltfDiagnosticKind::PlaceholderMorphMesh)
    );
    assert!(
        !export
            .diagnostics
            .iter()
            .any(|d| d.kind == GltfDiagnosticKind::NonThirdBezierHandles)
    );
    let asset: Value = serde_json::from_str(&encoded).unwrap();
    for (animation, output) in expected.iter().enumerate() {
        let samplers = asset["animations"][animation]["samplers"]
            .as_array()
            .unwrap();
        for (sampler, expected) in samplers.iter().zip(output) {
            assert_eq!(sampler["interpolation"], modes[animation]);
            let output = &asset["accessors"][sampler["output"].as_u64().unwrap() as usize];
            let decoded = sample_bytes(&asset, output);
            assert_eq!(
                decoded
                    .iter()
                    .map(|value| value.to_bits())
                    .collect::<Vec<_>>(),
                expected
                    .iter()
                    .map(|value| value.to_bits())
                    .collect::<Vec<_>>()
            );
        }
    }
    let (_, reimported) = import_gltf_json(&encoded, DOC).unwrap();
    assert_eq!(reimported.metadata, report.metadata);
}

#[test]
fn scalar_hermite_uses_each_spans_duration() {
    let mut fixture = Fixture::new();
    let input = fixture.floats(1, &[0.0, 0.5, 2.0]);
    let output = fixture.floats(3, &cubic_samples([[1.0; 3], [2.0; 3], [5.0; 3]], true));
    fixture.animation(
        "Scalar spans",
        "CUBICSPLINE",
        &[(Translation, input, output)],
    );
    let (doc, report) = fixture.import();
    let x = bind_group(&doc, &report.metadata.bindings[0])[0];
    let curve = doc.curve_track(x).unwrap();
    let middle = curve.tangents()[1];
    close(middle.in_dt, -(FLICKS_PER_SECOND as f64) / 6.0);
    close(middle.out_dt, FLICKS_PER_SECOND as f64 / 2.0);
    close(middle.in_dv, -1.0 / 3.0);
    close(middle.out_dv, -2.0);
    // A Hermite midpoint is the mean of its endpoint values plus dt * (out - in) / 8.
    for (tick, expected) in [
        (FLICKS_PER_SECOND / 4, 1.5 + 0.5 * (-2.0 - 2.0) / 8.0),
        (5 * FLICKS_PER_SECOND / 4, 3.5 + 1.5 * (-4.0 - 3.0) / 8.0),
    ] {
        close(
            evaluate_curve_at(&doc, x, Tick(tick).into(), None).unwrap(),
            expected,
        );
    }
}

#[test]
fn hermite_rotation_reaches_ninety_degrees_and_round_trips() {
    let mut fixture = Fixture::new();
    let input = fixture.floats(1, &[0.0, 1.0]);
    let output_values = [
        [0.0; 4],
        [0.0, 0.0, 0.0, 1.0],
        [4.0, 0.0, 0.0, 0.0],
        [-4.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [0.0; 4],
    ]
    .concat();
    let output = fixture.floats(4, &output_values);
    fixture.animation("Quarter turn", "CUBICSPLINE", &[(Rotation, input, output)]);
    let (doc, imported) = fixture.import();
    let track = bind_track(&imported.metadata.bindings[0]);
    let quat = rotation_track(&doc, track);
    assert_eq!(quat.interps(), &[QuatInterp::CubicHermite; 2]);
    close(quat.out_tangents()[0][0] * FLICKS_PER_SECOND as f64, 4.0);
    close(quat.in_tangents()[1][0] * FLICKS_PER_SECOND as f64, -4.0);
    let time = TickReal::from_tick(Tick(FLICKS_PER_SECOND / 2));
    for (actual, expected) in evaluate_quat_at(&doc, track, time, None)
        .unwrap()
        .into_iter()
        .zip([FRAC_1_SQRT_2, 0.0, 0.0, FRAC_1_SQRT_2])
    {
        close(actual, expected);
    }
    let (exported, report) = export_gltf_json(&doc, &imported.metadata).unwrap();
    assert_eq!(report.diagnostics, []);
    let asset: Value = serde_json::from_str(&exported).unwrap();
    let sampler = &asset["animations"][0]["samplers"][0];
    assert_eq!(sampler["interpolation"], "CUBICSPLINE");
    let accession = &asset["accessors"][sampler["output"].as_u64().unwrap() as usize];
    assert_eq!(sample_bytes(&asset, accession), output_values);
    let (reimported, report) = import_gltf_json(&exported, DOC).unwrap();
    close(
        evaluate_quat_at(
            &reimported,
            bind_track(&report.metadata.bindings[0]),
            time,
            None,
        )
        .unwrap()[0],
        FRAC_1_SQRT_2,
    );
}

#[test]
fn strided_normalized_weights_apply_sparse_overrides() {
    let mut fixture = Fixture::new();
    fixture.morphs(2);
    let input = fixture.floats(1, &[0.0, 0.5, 1.0]);
    let rows = [0_u16, 65535, 32768, 5000, 65535, 0];
    let bytes: Vec<_> = rows
        .into_iter()
        .flat_map(|value| {
            let [lo, hi] = value.to_le_bytes();
            [lo, hi, 255, 255]
        })
        .collect();
    let view = fixture.view(&bytes, Some(4));
    let indices = fixture.view(&[255, 255, 255, 255, 2, 0, 0, 0, 5, 0, 0, 0], None);
    let values = fixture.view(&[255, 255, 255, 255, 0, 64], None);
    let output = fixture.accessor(
        json!({ "bufferView": view, "componentType": 5123, "normalized": true,
        "type": "SCALAR", "count": 6, "sparse": { "count": 2,
            "indices": { "bufferView": indices, "byteOffset": 4, "componentType": 5125 },
            "values": { "bufferView": values, "byteOffset": 2 } } }),
    );
    fixture.animation("Morph order", "LINEAR", &[(Weights, input, output)]);
    let (doc, report) = fixture.import();
    for ((morph_index, expected), binding) in
        [[0.0, 1.0, 1.0], [1.0, 5000.0 / 65535.0, 16384.0 / 65535.0]]
            .into_iter()
            .enumerate()
            .zip(&report.metadata.bindings)
    {
        assert_eq!(binding.morph_index, Some(morph_index));
        let curve = doc.curve_track(bind_track(binding)).unwrap();
        for (&actual, expected) in curve.values().iter().zip(expected) {
            close(actual, expected);
        }
    }
}

#[test]
fn sparse_only_normalized_rotations_support_all_integer_widths() {
    for (component, value) in [
        (5120, &[128, 127, 0, 0][..]),
        (5121, &[255, 255, 0, 0][..]),
        (5122, &[0, 128, 255, 127, 0, 0, 0, 0][..]),
        (5123, &[255, 255, 255, 255, 0, 0, 0, 0][..]),
    ] {
        let mut fixture = Fixture::new();
        let input = fixture.floats(1, &[0.0]);
        let indices = fixture.view(&[0, 0], None);
        let values = fixture.view(value, None);
        let output = fixture.accessor(json!({ "componentType": component, "normalized": true,
            "type": "VEC4", "count": 1, "sparse": { "count": 1,
                "indices": { "bufferView": indices, "componentType": 5123 },
                "values": { "bufferView": values } } }));
        fixture.animation("Sparse rotation", "LINEAR", &[(Rotation, input, output)]);
        let (doc, report) = fixture.import();
        let track = rotation_track(&doc, bind_track(&report.metadata.bindings[0]));
        let expected_x = if matches!(component, 5120 | 5122) {
            -FRAC_1_SQRT_2
        } else {
            FRAC_1_SQRT_2
        };
        close(track.quats()[0][0], expected_x);
        close(track.quats()[0][1], FRAC_1_SQRT_2);
        assert!(
            report
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.kind == GltfDiagnosticKind::NormalizedQuaternion)
        );
    }
}

fn translation_fixture(times: [f32; 2], end: f32) -> Fixture {
    let mut fixture = Fixture::new();
    let input = fixture.floats(1, &times);
    let output = fixture.floats(3, &[0.0, 0.0, 0.0, end, 2.0, 3.0]);
    fixture.animation("Movement", "LINEAR", &[(Translation, input, output)]);
    fixture
}

fn rejected(value: &Value, message: &str) {
    let error = import_gltf_json(&value.to_string(), DOC).unwrap_err();
    assert!(
        error.to_string().contains(message),
        "expected {message:?}, got {error}"
    );
}

#[test]
fn rejects_invalid_buffer_views_and_accessors() {
    let fixture = translation_fixture([0.0, 1.0], 1.0);
    let mut asset = fixture.embedded();
    asset["bufferViews"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "buffer": 0, "byteOffset": usize::MAX, "byteLength": 2 }));
    rejected(&asset, "bufferView exceeds");
    let mut asset = fixture.embedded();
    asset["bufferViews"][0]["byteLength"] = json!(7);
    rejected(&asset, "accessor exceeds its bufferView");
    for (stride, reason) in [
        (8, "byteStride does not fit"),
        (13, "byteStride must be a multiple of four"),
    ] {
        let mut asset = fixture.embedded();
        asset["bufferViews"][1]["byteStride"] = json!(stride);
        rejected(&asset, reason);
    }
    let mut asset = fixture.embedded();
    asset["accessors"][0]["byteOffset"] = json!(1);
    rejected(&asset, "unaligned accessor offset");
    let mut asset = fixture.embedded();
    asset["accessors"][0]["count"] = json!(usize::MAX);
    rejected(&asset, "accessor byte range overflows");
    let mut asset = fixture.embedded();
    asset["accessors"][1]["count"] = json!(1);
    rejected(&asset, "output accessor count");
    let mut asset = fixture.embedded();
    asset["animations"][0]["samplers"][0]["interpolation"] = json!("CUBICSPLINE");
    rejected(&asset, "output accessor count");
}

#[test]
fn rejects_bad_times_and_nonfinite_output() {
    for times in [[1.0, 0.0], [0.0, 0.0], [-0.5, 0.0]] {
        rejected(
            &translation_fixture(times, 1.0).embedded(),
            "timestamps must be non-negative and strictly increasing",
        );
    }
    rejected(
        &translation_fixture([0.0, f32::from_bits(1)], 1.0).embedded(),
        "same tick",
    );
    rejected(
        &translation_fixture([0.0, f32::MAX], 1.0).embedded(),
        "Flicks range",
    );
    for value in [f32::NAN, f32::INFINITY] {
        rejected(
            &translation_fixture([0.0, 1.0], value).embedded(),
            "non-finite float",
        );
    }
}

#[test]
fn rejects_morph_output_counts_that_disagree_with_the_mesh() {
    let mut fixture = Fixture::new();
    fixture.morphs(3);
    let input = fixture.floats(1, &[0.0, 1.0]);
    let output = fixture.floats(1, &[0.0, 1.0, 0.0, 1.0]);
    fixture.animation("Morph", "STEP", &[(Weights, input, output)]);
    rejected(&fixture.embedded(), "output accessor count");
}

#[test]
fn rejects_sparse_indices_and_values_outside_their_ranges() {
    for bytes in [[0, 2], [1, 1], [1, 0]] {
        let mut fixture = translation_fixture([0.0, 1.0], 1.0);
        let indices = fixture.view(&bytes, None);
        let values = fixture.view(&[0; 24], None);
        fixture.root["accessors"][1]["sparse"] = json!({ "count": 2,
            "indices": { "bufferView": indices, "componentType": 5121 }, "values": { "bufferView": values } });
        rejected(
            &fixture.embedded(),
            "sparse indices must be in range and strictly increasing",
        );
        fixture.root["bufferViews"][indices]["byteLength"] = json!(1);
        rejected(&fixture.embedded(), "accessor exceeds its bufferView");
        fixture.root["bufferViews"][indices]["byteLength"] = json!(2);
        fixture.root["bufferViews"][values]["byteLength"] = json!(23);
        rejected(&fixture.embedded(), "accessor exceeds its bufferView");
        fixture.root["accessors"][1]["sparse"]["count"] = json!(3);
        rejected(
            &fixture.embedded(),
            "sparse count must be positive and fit the accessor",
        );
    }
}

#[test]
fn base64_supports_both_media_types_and_rejects_truncation() {
    let fixture = translation_fixture([0.0, 1.0], 1.0);
    let mut uri = base64::encode(&fixture.bytes)
        .unwrap()
        .replace("application/octet-stream", "application/gltf-buffer");
    assert!(import_gltf_json(&fixture.with_uri(&uri).to_string(), DOC).is_ok());
    uri.pop();
    rejected(&fixture.with_uri(&uri), "truncated base64");
    for (input, encoded) in [
        (b"f".as_slice(), "Zg=="),
        (b"fo", "Zm8="),
        (b"foo", "Zm9v"),
        (&[251, 255, 255], "+///"),
    ] {
        let uri = base64::encode(input).unwrap();
        assert_eq!(uri.split_once(',').unwrap().1, encoded);
        assert_eq!(
            base64::decode(&uri, "$", input.len(), input.len()).unwrap(),
            input
        );
    }
    assert!(base64::decode("data:application/gltf-buffer;base64,Zh==", "$", 1, 1).is_err());
    assert!(base64::decode("data:application/gltf-buffer;base64,=g==", "$", 1, 1).is_err());
}

#[test]
fn resolves_external_buffers_and_bounds_declared_and_actual_lengths() {
    struct MemoryResolver<'a> {
        bytes: &'a [u8],
        reads: Cell<usize>,
    }

    impl BufferResolver for MemoryResolver<'_> {
        fn resolve(&self, uri: &str) -> Result<Cow<'_, [u8]>> {
            assert_eq!(uri, "motion.bin");
            self.reads.set(self.reads.get() + 1);
            Ok(Cow::Borrowed(self.bytes))
        }
    }

    let fixture = translation_fixture([0.0, 1.0], 1.0);
    let mut external = fixture.with_uri("motion.bin");
    let resolver = MemoryResolver {
        bytes: &fixture.bytes,
        reads: Cell::new(0),
    };
    assert!(matches!(
        import_gltf_json(&external.to_string(), DOC),
        Err(GltfError::ExternalBufferUnsupported)
    ));
    let mut limits = GltfImportLimits {
        max_buffer_bytes: fixture.bytes.len(),
        max_keyframes: 6,
        max_channels: 1,
    };
    import_gltf_json_with_resolver(&external.to_string(), DOC, &resolver, limits).unwrap();
    limits.max_buffer_bytes -= 1;
    assert!(matches!(
        import_gltf_json_with_resolver(&external.to_string(), DOC, &resolver, limits),
        Err(GltfError::LimitExceeded {
            resource: "buffer bytes",
            ..
        })
    ));
    assert_eq!(resolver.reads.get(), 1);
    external["buffers"][0]["byteLength"] = json!(limits.max_buffer_bytes);
    assert!(matches!(
        import_gltf_json_with_resolver(&external.to_string(), DOC, &resolver, limits),
        Err(GltfError::LimitExceeded {
            resource: "buffer bytes",
            ..
        })
    ));
    assert_eq!(resolver.reads.get(), 2);
    let mut embedded = fixture.embedded();
    embedded["buffers"][0]["byteLength"] = json!(limits.max_buffer_bytes);
    assert!(matches!(
        import_gltf_json_with_resolver(&embedded.to_string(), DOC, &NoExternalBuffers, limits),
        Err(GltfError::LimitExceeded {
            resource: "buffer bytes",
            ..
        })
    ));
}

#[test]
fn import_limits_bound_shared_and_implicit_animation_data() {
    let fixture = translation_fixture([0.0, 1.0], 1.0);
    let mut asset = fixture.embedded();
    let duplicate = asset["animations"][0].clone();
    asset["animations"].as_array_mut().unwrap().push(duplicate);
    let mut limits = GltfImportLimits {
        max_keyframes: 10,
        max_channels: 1,
        ..GltfImportLimits::default()
    };
    assert!(matches!(
        import_gltf_json_with_resolver(&asset.to_string(), DOC, &NoExternalBuffers, limits),
        Err(GltfError::LimitExceeded {
            resource: "animation channels",
            ..
        })
    ));
    limits.max_channels = 2;
    assert!(matches!(
        import_gltf_json_with_resolver(&asset.to_string(), DOC, &NoExternalBuffers, limits),
        Err(GltfError::LimitExceeded {
            resource: "canonical keyframes",
            ..
        })
    ));
    asset["accessors"] = json!([
        { "componentType": 5126, "count": usize::MAX, "type": "SCALAR" },
        { "componentType": 5126, "count": usize::MAX, "type": "VEC3" }
    ]);
    assert!(matches!(
        import_gltf_json_with_resolver(&asset.to_string(), DOC, &NoExternalBuffers, limits),
        Err(GltfError::LimitExceeded {
            resource: "canonical keyframes",
            ..
        })
    ));
}

#[test]
fn morph_bindings_count_toward_the_channel_budget() {
    let mut fixture = Fixture::new();
    fixture.morphs(2);
    let input = fixture.floats(1, &[0.0]);
    let output = fixture.floats(1, &[0.0, 1.0]);
    fixture.animation("Morph", "STEP", &[(Weights, input, output)]);
    let limits = GltfImportLimits {
        max_channels: 1,
        ..GltfImportLimits::default()
    };
    assert!(matches!(
        import_gltf_json_with_resolver(
            &fixture.embedded().to_string(),
            DOC,
            &NoExternalBuffers,
            limits
        ),
        Err(GltfError::LimitExceeded {
            resource: "animation bindings",
            ..
        })
    ));
}

#[test]
fn rejects_f32_timestamp_collisions_on_export() {
    let (mut doc, report) = translation_fixture([1.0, 2.0], 1.0).import();
    let first_tick = Tick(FLICKS_PER_SECOND);
    let second_tick = Tick(FLICKS_PER_SECOND + 1);
    for track in bind_group(&doc, &report.metadata.bindings[0]) {
        doc.edit_curve_track(track, |curve| {
            let key = curve.dense_to_key()[1];
            let mut value = curve.key(key).unwrap();
            value.tick = second_tick;
            curve.update_key(key, value)
        })
        .unwrap();
    }
    assert!(matches!(export_gltf_json(&doc, &report.metadata),
        Err(GltfError::TimestampQuantizationCollision { first, second, .. }) if first == first_tick && second == second_tick));
}

#[test]
fn export_diagnoses_nonrepresentable_curve_features() {
    let mut fixture = Fixture::new();
    let input = fixture.floats(1, &[0.0, 0.5, 2.0]);
    let scalar = fixture.floats(3, &cubic_samples([[1.0; 3], [2.0; 3], [5.0; 3]], true));
    let rotation = fixture.floats(4, &cubic_samples([[0.0, 0.0, 0.0, 1.0]; 3], true));
    fixture.animation(
        "Edit",
        "CUBICSPLINE",
        &[
            (Translation, input, scalar),
            (Scale, input, scalar),
            (Rotation, input, rotation),
        ],
    );
    let (mut doc, imported) = fixture.import();
    let [translation, scale, rotation] = imported.metadata.bindings.as_slice() else {
        panic!("expected three bindings")
    };
    let translation = bind_group(&doc, translation)[0];
    let scale = bind_group(&doc, scale)[0];
    doc.edit_curve_track(translation, |curve| {
        let key = curve.dense_to_key()[0];
        let mut value = curve.key(key).unwrap();
        value.tangent.out_dt *= 0.5;
        curve.update_key(key, value)
    })
    .unwrap();
    doc.edit_curve_track(scale, |curve| {
        let key = curve.dense_to_key()[0];
        let mut value = curve.key(key).unwrap();
        value.tangent.interpolation = Interpolation::Easing(EasingSpec::default());
        curve.update_key(key, value)?;
        curve.add_modifier(CurveModifier::Limits {
            min_v: Some(0.0),
            max_v: Some(1.0),
            range: None,
        })?;
        Ok(())
    })
    .unwrap();
    doc.edit_quat_track(bind_track(rotation), |track| {
        track.update_key(
            track.dense_to_key()[0],
            Tick::ZERO,
            track.quats()[0],
            QuatInterp::Squad,
        )
    })
    .unwrap();
    let (encoded, exported) = export_gltf_json(&doc, &imported.metadata).unwrap();
    for kind in [
        GltfDiagnosticKind::NonUniformSpans,
        GltfDiagnosticKind::NonThirdBezierHandles,
        GltfDiagnosticKind::Easing,
        GltfDiagnosticKind::CurveModifiers,
        GltfDiagnosticKind::MixedInterpolation,
        GltfDiagnosticKind::SquadRotation,
    ] {
        assert!(
            exported
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.kind == kind),
            "missing {kind:?}"
        );
    }
    let asset: Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(
        asset["animations"][0]["samplers"][0]["interpolation"],
        "CUBICSPLINE"
    );
    assert_eq!(
        asset["animations"][0]["samplers"][1]["interpolation"],
        "LINEAR"
    );
    assert_eq!(
        asset["animations"][0]["samplers"][2]["interpolation"],
        "LINEAR"
    );
}

#[test]
fn gltf_import_limits_tighten_is_monotonic_semilattice() {
    let a = GltfImportLimits {
        max_buffer_bytes: 4096,
        max_keyframes: 1000,
        max_channels: 16,
    };
    let b = GltfImportLimits {
        max_buffer_bytes: 8192,
        max_keyframes: 500,
        max_channels: 32,
    };
    let m = a.tighten(b);
    assert_eq!(m, a.intersect(b));
    assert_eq!(m, b.tighten(a));
    assert_eq!(m, m.tighten(m));
    assert_eq!(
        m,
        GltfImportLimits {
            max_buffer_bytes: 4096,
            max_keyframes: 500,
            max_channels: 16,
        }
    );
}
