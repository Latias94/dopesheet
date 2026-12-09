use alloc::{collections::BTreeMap, format, string::String, vec::Vec};

use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    Tick, TickReal, TrackId,
    curve::{Extrapolation, Interpolation, QuatInterp},
    model::{ChannelGroup, CurveTrack, TimelineDoc, TrackKind},
};

use super::{
    GltfBinding, GltfDiagnostic, GltfDiagnosticKind, GltfError, GltfExportReport, GltfMetadata,
    GltfTargetPath, GltfTrackBinding, Result, SamplerInterpolation, accessor::ElementType,
    adjacent_spans, base64, core_error, invalid,
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Manifest<'a> {
    asset: Value,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    nodes: Vec<Node<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    meshes: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    animations: Vec<Animation<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    buffers: Vec<Buffer>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    buffer_views: Vec<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    accessors: Vec<Value>,
}

#[derive(Serialize)]
struct Buffer {
    #[serde(rename = "byteLength")]
    byte_length: usize,
    uri: String,
}

#[derive(Serialize)]
struct Node<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mesh: Option<usize>,
}

#[derive(Serialize)]
struct Animation<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    samplers: Vec<Sampler>,
    channels: Vec<Value>,
}

#[derive(Serialize)]
struct Sampler {
    input: usize,
    output: usize,
    interpolation: SamplerInterpolation,
}

#[derive(Default)]
struct AnimationBindings<'a> {
    targets: BTreeMap<(usize, GltfTargetPath), usize>,
    channels: Vec<Vec<&'a GltfBinding>>,
}

pub(super) fn timeline(
    doc: &TimelineDoc,
    metadata: &GltfMetadata,
) -> Result<(String, GltfExportReport)> {
    if metadata.doc_id != doc.doc_id() {
        return Err(invalid("$", "glTF bindings belong to a different document"));
    }
    let mut grouped: Vec<_> = (0..metadata.animation_names.len())
        .map(|_| AnimationBindings::default())
        .collect();
    for binding in &metadata.bindings {
        let animation = grouped
            .get_mut(binding.animation_index)
            .ok_or_else(|| invalid("$.animations", "binding references an absent animation"))?;
        if binding.node_index >= metadata.node_names.len() {
            return Err(invalid("$.nodes", "binding references an absent node"));
        }
        let next = animation.channels.len();
        let index = *animation
            .targets
            .entry((binding.node_index, binding.path))
            .or_insert(next);
        if index == next {
            animation.channels.push(Vec::new());
        }
        animation.channels[index].push(binding);
    }

    let mut exporter = Exporter {
        doc,
        binary: Binary::default(),
        diagnostics: Vec::new(),
        nodes: metadata
            .node_names
            .iter()
            .map(|name| Node {
                name: name.as_deref(),
                mesh: None,
            })
            .collect(),
        meshes: Vec::new(),
        meshes_by_count: BTreeMap::new(),
        placeholder_vertex: None,
    };
    let mut animations = Vec::new();
    for (animation_index, (name, grouped)) in
        metadata.animation_names.iter().zip(grouped).enumerate()
    {
        if grouped.channels.is_empty() {
            return Err(invalid(
                &format!("$.animations[{animation_index}]"),
                "animation has no bound channels",
            ));
        }
        let mut animation = Animation {
            name: name.as_deref(),
            samplers: Vec::new(),
            channels: Vec::new(),
        };
        for (channel_index, bindings) in grouped.channels.into_iter().enumerate() {
            let path = format!("$.animations[{animation_index}].channels[{channel_index}]");
            let binding = bindings[0];
            let sampler = exporter.channel(bindings, &path)?;
            animation.samplers.push(sampler);
            animation.channels.push(json!({ "sampler": channel_index, "target": { "node": binding.node_index, "path": binding.path } }));
        }
        animations.push(animation);
    }
    let Binary {
        bytes,
        views,
        accessors,
    } = exporter.binary;
    let mut buffers = Vec::new();
    if !bytes.is_empty() {
        buffers.push(Buffer {
            byte_length: bytes.len(),
            uri: base64::encode(&bytes)?,
        });
    }
    drop(bytes);
    let asset = Manifest {
        asset: json!({ "version": "2.0" }),
        nodes: exporter.nodes,
        meshes: exporter.meshes,
        animations,
        buffers,
        buffer_views: views,
        accessors,
    };
    let json = serde_json::to_string(&asset).map_err(GltfError::Json)?;
    Ok((
        json,
        GltfExportReport {
            diagnostics: exporter.diagnostics,
        },
    ))
}

struct Exporter<'a> {
    doc: &'a TimelineDoc,
    binary: Binary,
    diagnostics: Vec<GltfDiagnostic>,
    nodes: Vec<Node<'a>>,
    meshes: Vec<Value>,
    meshes_by_count: BTreeMap<usize, usize>,
    placeholder_vertex: Option<usize>,
}

impl Exporter<'_> {
    fn channel(&mut self, mut bindings: Vec<&GltfBinding>, path: &str) -> Result<Sampler> {
        let first = bindings[0];
        if first.path == GltfTargetPath::Weights {
            bindings.sort_unstable_by_key(|binding| binding.morph_index);
            let tracks = bindings
                .iter()
                .enumerate()
                .map(
                    |(index, binding)| match (binding.morph_index, binding.target) {
                        (Some(morph_index), GltfTrackBinding::Track(track))
                            if morph_index == index =>
                        {
                            Ok(track)
                        }
                        _ => Err(invalid(
                            path,
                            "morph bindings must be tracks with contiguous, unique indices",
                        )),
                    },
                )
                .collect::<Result<Vec<_>>>()?;
            self.bind_morph_mesh(first.node_index, tracks.len(), path)?;
            return self.scalar_sampler(&tracks, ElementType::Scalar, path);
        }
        if bindings.len() != 1 || first.morph_index.is_some() {
            return Err(invalid(
                path,
                "duplicate channel binding or unexpected morph index",
            ));
        }
        match (first.path, first.target) {
            (
                GltfTargetPath::Translation | GltfTargetPath::Scale,
                GltfTrackBinding::Group(group),
            ) => {
                let Some(ChannelGroup::Vec3(tracks)) = self.doc.channel_group(group) else {
                    return Err(invalid(
                        path,
                        "transform binding requires an existing Vec3 group",
                    ));
                };
                self.scalar_sampler(tracks, ElementType::Vec3, path)
            }
            (GltfTargetPath::Rotation, GltfTrackBinding::Track(track)) => {
                self.rotation_sampler(track, path)
            }
            _ => Err(invalid(path, "binding type does not match the target path")),
        }
    }

    fn bind_morph_mesh(&mut self, node_index: usize, morph_count: usize, path: &str) -> Result<()> {
        let node = &mut self.nodes[node_index];
        let existing_mesh = self.meshes_by_count.get(&morph_count).copied();
        if let Some(mesh) = node.mesh {
            if existing_mesh != Some(mesh) {
                return Err(invalid(
                    path,
                    "a node must have the same morph target count in all animations",
                ));
            }
            return Ok(());
        }
        let mesh = existing_mesh.unwrap_or_else(|| {
            let vertex = *self.placeholder_vertex.get_or_insert_with(|| {
                let offset = self.binary.bytes.len();
                self.binary.bytes.extend_from_slice(&[0; 12]);
                let accessor = self.binary.finish_accessor(offset, ElementType::Vec3, 1);
                self.binary.accessors[accessor]["min"] = json!([0, 0, 0]);
                self.binary.accessors[accessor]["max"] = json!([0, 0, 0]);
                accessor
            });
            let mesh = self.meshes.len();
            self.meshes.push(json!({
                "primitives": [{ "attributes": { "POSITION": vertex }, "mode": 0,
                    "targets": alloc::vec![json!({ "POSITION": vertex }); morph_count] }]
            }));
            self.meshes_by_count.insert(morph_count, mesh);
            mesh
        });
        node.mesh = Some(mesh);
        diagnostic(
            &mut self.diagnostics,
            GltfDiagnosticKind::PlaceholderMorphMesh,
            path,
            "exported a point mesh to carry the node's morph targets",
        );
        Ok(())
    }

    fn scalar_sampler(
        &mut self,
        tracks: &[TrackId],
        element: ElementType,
        path: &str,
    ) -> Result<Sampler> {
        let curves = tracks
            .iter()
            .map(|&track| {
                self.doc
                    .curve_track(track)
                    .map_err(|error| core_error(path, error))
            })
            .collect::<Result<Vec<_>>>()?;
        let times = curves[0].times();
        if times.is_empty() || curves.iter().any(|curve| curve.times() != times) {
            return Err(invalid(
                path,
                "scalar channels need matching, non-empty key times",
            ));
        }
        let ticks_per_second = self.doc.timebase().ticks_per_second as f64;
        let input = self
            .binary
            .timestamps(times, ticks_per_second, path, &mut self.diagnostics)?;
        let interpolation = scalar_interpolation(&curves, path, &mut self.diagnostics);
        let offset = self.binary.bytes.len();
        for key in 0..times.len() {
            if interpolation == SamplerInterpolation::Cubicspline {
                let [before, after] = adjacent_spans(times, key);
                let in_scale = 3.0 / (before / ticks_per_second);
                let out_scale = 3.0 / (after / ticks_per_second);
                for curve in &curves {
                    self.binary
                        .push(-curve.tangents()[key].in_dv * in_scale, path)?;
                }
                for curve in &curves {
                    self.binary.push(curve.values()[key], path)?;
                }
                for curve in &curves {
                    self.binary
                        .push(curve.tangents()[key].out_dv * out_scale, path)?;
                }
            } else {
                for curve in &curves {
                    self.binary.push(curve.values()[key], path)?;
                }
            }
        }
        let components = if element == ElementType::Vec3 { 3 } else { 1 };
        let count = (self.binary.bytes.len() - offset) / (components * 4);
        let output = self.binary.finish_accessor(offset, element, count);
        Ok(Sampler {
            input,
            output,
            interpolation,
        })
    }

    fn rotation_sampler(&mut self, track: TrackId, path: &str) -> Result<Sampler> {
        let Some(TrackKind::Quat(track)) =
            self.doc.track(track).map(crate::model::TrackEntry::kind)
        else {
            return Err(invalid(
                path,
                "rotation binding requires an existing quaternion track",
            ));
        };
        let times = track.times();
        let ticks_per_second = self.doc.timebase().ticks_per_second as f64;
        let input = self
            .binary
            .timestamps(times, ticks_per_second, path, &mut self.diagnostics)?;
        let modes = &track.interps()[..(times.len() - 1).max(1)];
        let mixed = modes.iter().any(|&mode| mode != modes[0]);
        if modes.contains(&QuatInterp::Squad) {
            diagnostic(
                &mut self.diagnostics,
                GltfDiagnosticKind::SquadRotation,
                path,
                "used LINEAR rotation interpolation for Squad spans",
            );
        }
        if mixed {
            diagnostic(
                &mut self.diagnostics,
                GltfDiagnosticKind::MixedInterpolation,
                path,
                "used LINEAR interpolation for mixed quaternion spans",
            );
        }
        let interpolation = match (mixed, modes[0]) {
            (false, QuatInterp::Constant) => SamplerInterpolation::Step,
            (false, QuatInterp::CubicHermite) if times.len() > 1 => {
                SamplerInterpolation::Cubicspline
            }
            _ => SamplerInterpolation::Linear,
        };
        let offset = self.binary.bytes.len();
        for (key, quat) in track.quats().iter().enumerate() {
            if interpolation == SamplerInterpolation::Cubicspline {
                for tangent in track.in_tangents()[key] {
                    self.binary.push(tangent * ticks_per_second, path)?;
                }
            }
            for &component in quat {
                self.binary.push(component, path)?;
            }
            if interpolation == SamplerInterpolation::Cubicspline {
                for tangent in track.out_tangents()[key] {
                    self.binary.push(tangent * ticks_per_second, path)?;
                }
            }
        }
        let output = self.binary.finish_accessor(
            offset,
            ElementType::Vec4,
            times.len() * interpolation.samples_per_key(),
        );
        Ok(Sampler {
            input,
            output,
            interpolation,
        })
    }
}

fn scalar_interpolation(
    curves: &[&CurveTrack],
    path: &str,
    diagnostics: &mut Vec<GltfDiagnostic>,
) -> SamplerInterpolation {
    if curves.iter().any(|curve| !curve.modifiers().is_empty()) {
        diagnostic(
            diagnostics,
            GltfDiagnosticKind::CurveModifiers,
            path,
            "omitted the curve modifier stack",
        );
    }
    if curves.iter().any(|curve| {
        curve.pre_extrapolation != Extrapolation::Hold
            || curve.post_extrapolation != Extrapolation::Hold
    }) {
        diagnostic(
            diagnostics,
            GltfDiagnosticKind::Extrapolation,
            path,
            "glTF holds the first and last values outside the key range",
        );
    }
    if curves
        .iter()
        .any(|curve| !curve.pre_values().entries().is_empty())
    {
        diagnostic(
            diagnostics,
            GltfDiagnosticKind::DiscontinuousKeys,
            path,
            "omitted separate incoming key values",
        );
    }
    let times = curves[0].times();
    let span_count = (times.len() - 1).max(1);
    let modes = || {
        curves.iter().flat_map(|curve| {
            curve.tangents()[..span_count]
                .iter()
                .map(|tangent| tangent.interpolation)
        })
    };
    let first = curves[0].tangents()[0].interpolation;
    if modes().any(|mode| matches!(mode, Interpolation::Easing(_))) {
        diagnostic(
            diagnostics,
            GltfDiagnosticKind::Easing,
            path,
            "used LINEAR interpolation for analytical easing",
        );
    }
    if modes().any(|mode| mode != first) {
        diagnostic(
            diagnostics,
            GltfDiagnosticKind::MixedInterpolation,
            path,
            "used LINEAR interpolation for mixed scalar spans or components",
        );
        return SamplerInterpolation::Linear;
    }
    match first {
        Interpolation::Constant => SamplerInterpolation::Step,
        Interpolation::CubicBezier if times.len() > 1 => {
            report_cubic_handles(curves, times, path, diagnostics);
            SamplerInterpolation::Cubicspline
        }
        _ => SamplerInterpolation::Linear,
    }
}

fn report_cubic_handles(
    curves: &[&CurveTrack],
    times: &[Tick],
    path: &str,
    diagnostics: &mut Vec<GltfDiagnostic>,
) {
    let first_span = times[1].diff_i128(times[0]);
    if times
        .windows(2)
        .any(|span| span[1].diff_i128(span[0]) != first_span)
    {
        diagnostic(
            diagnostics,
            GltfDiagnosticKind::NonUniformSpans,
            path,
            "recovered Hermite derivatives using each span's own duration",
        );
    }
    if curves.iter().any(|curve| {
        times
            .windows(2)
            .zip(curve.tangents().windows(2))
            .any(|(span, handles)| {
                let third = span[1].diff_i128(span[0]) as f64 / 3.0;
                handles[0].out_dt.to_bits() != third.to_bits()
                    || handles[1].in_dt.to_bits() != (-third).to_bits()
            })
    }) {
        diagnostic(
            diagnostics,
            GltfDiagnosticKind::NonThirdBezierHandles,
            path,
            "moved Bezier handles to one-third of their span, which may change curve timing",
        );
    }
}

#[derive(Default)]
struct Binary {
    bytes: Vec<u8>,
    views: Vec<Value>,
    accessors: Vec<Value>,
}

impl Binary {
    fn push(&mut self, value: f64, path: &str) -> Result<()> {
        let value = value as f32;
        if !value.is_finite() {
            return Err(invalid(
                path,
                "value or derivative exceeds the finite f32 range",
            ));
        }
        self.bytes.extend_from_slice(&value.to_le_bytes());
        Ok(())
    }

    fn finish_accessor(&mut self, offset: usize, element: ElementType, count: usize) -> usize {
        let view = self.views.len();
        self.views.push(
            json!({ "buffer": 0, "byteOffset": offset, "byteLength": self.bytes.len() - offset }),
        );
        let accessor = self.accessors.len();
        self.accessors.push(
            json!({ "bufferView": view, "componentType": 5126, "count": count, "type": element }),
        );
        accessor
    }

    fn timestamps(
        &mut self,
        times: &[Tick],
        ticks_per_second: f64,
        path: &str,
        diagnostics: &mut Vec<GltfDiagnostic>,
    ) -> Result<usize> {
        let offset = self.bytes.len();
        let mut previous = None;
        let mut first_seconds = 0.0;
        let mut rounded = false;
        for &tick in times {
            if tick < Tick::ZERO {
                return Err(invalid(path, "glTF timestamps must be non-negative"));
            }
            let seconds = (tick.0 as f64 / ticks_per_second) as f32;
            if let Some((first, previous_seconds)) = previous {
                if previous_seconds >= seconds {
                    return Err(GltfError::TimestampQuantizationCollision {
                        path: path.into(),
                        first,
                        second: tick,
                    });
                }
            } else {
                first_seconds = seconds;
            }
            let round_trip = TickReal::try_from_f64(f64::from(seconds) * ticks_per_second)
                .ok()
                .and_then(TickReal::round_tick);
            rounded |= round_trip != Some(tick);
            previous = Some((tick, seconds));
            self.bytes.extend_from_slice(&seconds.to_le_bytes());
        }
        let (_, last_seconds) =
            previous.ok_or_else(|| invalid(path, "cannot export an empty track"))?;
        if rounded {
            diagnostic(
                diagnostics,
                GltfDiagnosticKind::RoundedTimestamps,
                path,
                "f32 seconds changed at least one canonical key time",
            );
        }
        let accessor = self.finish_accessor(offset, ElementType::Scalar, times.len());
        self.accessors[accessor]["min"] = json!([first_seconds]);
        self.accessors[accessor]["max"] = json!([last_seconds]);
        Ok(accessor)
    }
}

fn diagnostic(
    diagnostics: &mut Vec<GltfDiagnostic>,
    kind: GltfDiagnosticKind,
    path: &str,
    message: &'static str,
) {
    diagnostics.push(GltfDiagnostic::new(kind, path, message));
}
