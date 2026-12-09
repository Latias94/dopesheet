use alloc::{collections::BTreeSet, format, string::String, vec::Vec};

use serde::{Deserialize, de::IgnoredAny};

use crate::{
    DocId, FLICKS_PER_SECOND, Tick, TickReal, TrackId,
    curve::{Interpolation, KeyTangent, QuatInterp, TangentMode},
    model::{ChannelGroup, CurveKey, CurveTrack, QuatTrack, TimelineDoc, TrackKind},
};

use super::{
    BufferResolver, GltfBinding, GltfDiagnostic, GltfDiagnosticKind, GltfError, GltfImportLimits,
    GltfImportReport, GltfMetadata, GltfTargetPath, GltfTrackBinding, Result, SamplerInterpolation,
    accessor::{self, Accessor, AccessorData, Buffer, BufferView, ElementType},
    adjacent_spans, core_error, invalid, within_limit,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Asset {
    version: String,
    min_version: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest<'a> {
    asset: Asset,
    #[serde(default, borrow)]
    buffers: Vec<Buffer<'a>>,
    #[serde(default)]
    buffer_views: Vec<BufferView>,
    #[serde(default)]
    accessors: Vec<Accessor>,
    #[serde(default)]
    animations: Vec<Animation>,
    #[serde(default)]
    nodes: Vec<Node>,
    #[serde(default)]
    meshes: Vec<Mesh>,
    #[serde(default)]
    extensions_required: Vec<IgnoredAny>,
    scenes: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct Animation {
    name: Option<String>,
    samplers: Vec<Sampler>,
    channels: Vec<Channel>,
}

#[derive(Deserialize)]
struct Sampler {
    input: usize,
    output: usize,
    #[serde(default)]
    interpolation: SamplerInterpolation,
}

#[derive(Deserialize)]
struct Channel {
    sampler: usize,
    target: Target,
}

#[derive(Clone, Copy, Deserialize)]
struct Target {
    node: usize,
    path: GltfTargetPath,
}

#[derive(Deserialize)]
struct Node {
    name: Option<String>,
    mesh: Option<usize>,
    weights: Option<Vec<IgnoredAny>>,
    matrix: Option<IgnoredAny>,
    children: Option<IgnoredAny>,
    translation: Option<IgnoredAny>,
    rotation: Option<IgnoredAny>,
    scale: Option<IgnoredAny>,
    skin: Option<IgnoredAny>,
    camera: Option<IgnoredAny>,
}

impl Node {
    fn has_scene_data(&self) -> bool {
        self.mesh.is_some()
            || self.weights.is_some()
            || self.matrix.is_some()
            || self.children.is_some()
            || self.translation.is_some()
            || self.rotation.is_some()
            || self.scale.is_some()
            || self.skin.is_some()
            || self.camera.is_some()
    }
}

#[derive(Deserialize)]
struct Mesh {
    primitives: Vec<Primitive>,
    weights: Option<Vec<IgnoredAny>>,
}

#[derive(Deserialize)]
struct Primitive {
    #[serde(default)]
    targets: Vec<IgnoredAny>,
}

pub(super) fn timeline(
    json: &str,
    doc_id: DocId,
    resolver: &dyn BufferResolver,
    limits: GltfImportLimits,
) -> Result<(TimelineDoc, GltfImportReport)> {
    // A base64 character can occupy six bytes in escaped JSON. Bound parsing scratch as well.
    let json_limit = limits
        .max_buffer_bytes
        .saturating_mul(8)
        .saturating_add(1024 * 1024);
    within_limit(Some(json.len()), json_limit, "JSON bytes")?;
    let manifest: Manifest<'_> = serde_json::from_str(json).map_err(GltfError::Json)?;
    if manifest.asset.version != "2.0"
        || manifest
            .asset
            .min_version
            .as_deref()
            .is_some_and(|version| version != "2.0")
    {
        return Err(invalid("$.asset", "expected glTF 2.0"));
    }
    if !manifest.extensions_required.is_empty() {
        return Err(invalid(
            "$.extensionsRequired",
            "required glTF extensions are unsupported",
        ));
    }
    let channel_count = manifest
        .animations
        .iter()
        .try_fold(0_usize, |count, animation| {
            within_limit(
                count.checked_add(animation.channels.len()),
                limits.max_channels,
                "animation channels",
            )
        })?;
    let bytes = accessor::load_buffers(&manifest.buffers, resolver, limits.max_buffer_bytes)?;
    let data = accessor::validate(
        &manifest.accessors,
        &manifest.buffer_views,
        &manifest.buffers,
        &bytes,
    )?;
    let sources = prepare_channels(&manifest, &data, channel_count, limits)?;

    let mut doc = TimelineDoc::new(doc_id);
    let mut report = GltfImportReport {
        metadata: GltfMetadata::new(doc_id),
        diagnostics: Vec::new(),
    };
    if !manifest.meshes.is_empty()
        || manifest.scenes.is_some()
        || manifest.nodes.iter().any(Node::has_scene_data)
    {
        report.diagnostics.push(GltfDiagnostic::new(
            GltfDiagnosticKind::SceneDataOmitted,
            "$",
            "scene geometry, hierarchy, and static node properties were omitted",
        ));
    }
    for source in sources {
        source.import(&mut doc, &mut report)?;
    }
    report.metadata.animation_names = manifest
        .animations
        .into_iter()
        .map(|animation| animation.name)
        .collect();
    report.metadata.node_names = manifest.nodes.into_iter().map(|node| node.name).collect();
    Ok((doc, report))
}

struct ChannelSource<'a, 'b> {
    animation_index: usize,
    channel_index: usize,
    target: Target,
    input: &'a AccessorData<'b>,
    output: &'a AccessorData<'b>,
    interpolation: SamplerInterpolation,
    track_count: usize,
}

fn prepare_channels<'a, 'b>(
    manifest: &Manifest<'_>,
    data: &'a [AccessorData<'b>],
    channel_count: usize,
    limits: GltfImportLimits,
) -> Result<Vec<ChannelSource<'a, 'b>>> {
    let mut sources = Vec::new();
    sources
        .try_reserve_exact(channel_count)
        .map_err(|_| GltfError::AllocationFailed)?;
    let mut keys = 0_usize;
    let mut bindings = 0_usize;
    for (animation_index, animation) in manifest.animations.iter().enumerate() {
        if animation.channels.is_empty() || animation.samplers.is_empty() {
            return Err(invalid(
                &format!("$.animations[{animation_index}]"),
                "animation requires channels and samplers",
            ));
        }
        let mut targets = BTreeSet::new();
        for (channel_index, channel) in animation.channels.iter().enumerate() {
            let path = channel_path(animation_index, channel_index);
            let target = channel.target;
            if !targets.insert((target.node, target.path)) {
                return Err(invalid(
                    &path,
                    "duplicate node and path target in animation",
                ));
            }
            let sampler = animation
                .samplers
                .get(channel.sampler)
                .ok_or_else(|| invalid(&path, "missing animation sampler"))?;
            let input = data
                .get(sampler.input)
                .ok_or_else(|| invalid(&path, "missing input accessor"))?;
            let output = data
                .get(sampler.output)
                .ok_or_else(|| invalid(&path, "missing output accessor"))?;
            if !input.has_format(ElementType::Scalar, false) {
                return Err(invalid(
                    &path,
                    "animation input must be a FLOAT SCALAR accessor",
                ));
            }
            let node = manifest
                .nodes
                .get(target.node)
                .ok_or_else(|| invalid(&path, "missing target node"))?;
            if node.matrix.is_some() {
                return Err(invalid(
                    &path,
                    "animated nodes cannot have a matrix transform",
                ));
            }
            let (element, track_count, elements_per_sample, normalized) = match target.path {
                GltfTargetPath::Translation | GltfTargetPath::Scale => {
                    (ElementType::Vec3, 3, 1, false)
                }
                GltfTargetPath::Rotation => (ElementType::Vec4, 1, 1, true),
                GltfTargetPath::Weights => {
                    let morphs = morph_count(manifest, node, &path)?;
                    (ElementType::Scalar, morphs, morphs, true)
                }
            };
            bindings = within_limit(
                bindings.checked_add(elements_per_sample),
                limits.max_channels,
                "animation bindings",
            )?;
            if !output.has_format(element, normalized) {
                return Err(invalid(
                    &path,
                    "output accessor format does not match target path",
                ));
            }
            let interpolation = sampler.interpolation;
            if interpolation == SamplerInterpolation::Cubicspline && input.count() < 2 {
                return Err(invalid(&path, "CUBICSPLINE needs at least two keyframes"));
            }
            keys = within_limit(
                input
                    .count()
                    .checked_mul(track_count)
                    .and_then(|count| keys.checked_add(count)),
                limits.max_keyframes,
                "canonical keyframes",
            )?;
            let expected = input
                .count()
                .checked_mul(interpolation.samples_per_key())
                .and_then(|samples| samples.checked_mul(elements_per_sample));
            if expected != Some(output.count()) {
                return Err(invalid(
                    &path,
                    "output accessor count does not match the input and target",
                ));
            }
            sources.push(ChannelSource {
                animation_index,
                channel_index,
                target,
                input,
                output,
                interpolation,
                track_count,
            });
        }
    }
    Ok(sources)
}

fn morph_count(manifest: &Manifest<'_>, node: &Node, path: &str) -> Result<usize> {
    let mesh = node
        .mesh
        .and_then(|mesh| manifest.meshes.get(mesh))
        .ok_or_else(|| invalid(path, "weights require a target node with a mesh"))?;
    let count = mesh
        .primitives
        .first()
        .map_or(0, |primitive| primitive.targets.len());
    if count == 0
        || mesh
            .primitives
            .iter()
            .any(|primitive| primitive.targets.len() != count)
    {
        return Err(invalid(
            path,
            "mesh primitives must have the same positive morph target count",
        ));
    }
    if node
        .weights
        .as_ref()
        .into_iter()
        .chain(mesh.weights.as_ref())
        .any(|weights| weights.len() != count)
    {
        return Err(invalid(
            path,
            "default weights do not match the mesh morph target count",
        ));
    }
    Ok(count)
}

fn channel_path(animation: usize, channel: usize) -> String {
    format!("$.animations[{animation}].channels[{channel}]")
}

impl ChannelSource<'_, '_> {
    fn import(&self, doc: &mut TimelineDoc, report: &mut GltfImportReport) -> Result<()> {
        let path = channel_path(self.animation_index, self.channel_index);
        let times = self.times(&path, &mut report.diagnostics)?;
        let mut bind = |target, morph_index| {
            report.metadata.bindings.push(GltfBinding {
                animation_index: self.animation_index,
                node_index: self.target.node,
                path: self.target.path,
                morph_index,
                target,
            });
        };
        match self.target.path {
            GltfTargetPath::Translation | GltfTargetPath::Scale => {
                let tracks = [
                    self.add_curve(doc, &times, 0, &path)?,
                    self.add_curve(doc, &times, 1, &path)?,
                    self.add_curve(doc, &times, 2, &path)?,
                ];
                let group = doc
                    .add_channel_group(ChannelGroup::Vec3(tracks))
                    .map_err(|error| core_error(&path, error))?;
                bind(GltfTrackBinding::Group(group), None);
            }
            GltfTargetPath::Rotation => {
                let track = self.add_rotation(doc, &times, &path, &mut report.diagnostics)?;
                bind(GltfTrackBinding::Track(track), None);
            }
            GltfTargetPath::Weights => {
                for morph_index in 0..self.track_count {
                    let track = self.add_curve(doc, &times, morph_index, &path)?;
                    bind(GltfTrackBinding::Track(track), Some(morph_index));
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::float_cmp)] // A changed timestamp is reported even if the difference is sub-tick.
    fn times(&self, path: &str, diagnostics: &mut Vec<GltfDiagnostic>) -> Result<Vec<Tick>> {
        let mut times = Vec::new();
        times
            .try_reserve_exact(self.input.count())
            .map_err(|_| GltfError::AllocationFailed)?;
        let mut previous = None;
        let mut rounded = false;
        for index in 0..self.input.count() {
            let [seconds] = self.input.sample(index);
            if seconds < 0.0 || previous.is_some_and(|previous| previous >= seconds) {
                return Err(invalid(
                    path,
                    "input timestamps must be non-negative and strictly increasing",
                ));
            }
            let raw_ticks = seconds * FLICKS_PER_SECOND as f64;
            let tick = TickReal::try_from_f64(raw_ticks)
                .ok()
                .and_then(TickReal::round_tick)
                .ok_or_else(|| invalid(path, "input timestamp exceeds the Flicks range"))?;
            if times.last().is_some_and(|&previous| previous >= tick) {
                return Err(invalid(
                    path,
                    "distinct input timestamps quantize to the same tick",
                ));
            }
            rounded |= tick.0 as f64 != raw_ticks;
            previous = Some(seconds);
            times.push(tick);
        }
        if rounded {
            diagnostics.push(GltfDiagnostic::new(
                GltfDiagnosticKind::RoundedTimestamps,
                path,
                "input seconds were rounded to the nearest Flick",
            ));
        }
        Ok(times)
    }

    fn add_curve(
        &self,
        doc: &mut TimelineDoc,
        times: &[Tick],
        axis: usize,
        path: &str,
    ) -> Result<TrackId> {
        let mut curve = CurveTrack::default();
        let sample = |index| {
            if self.target.path == GltfTargetPath::Weights {
                self.output.sample::<1>(index * self.track_count + axis)[0]
            } else {
                self.output.sample::<3>(index)[axis]
            }
        };
        for (key, &tick) in times.iter().enumerate() {
            let mut tangent = KeyTangent {
                tangent_mode: TangentMode::Free,
                ..KeyTangent::default()
            };
            let value = match self.interpolation {
                SamplerInterpolation::Step => {
                    tangent.interpolation = Interpolation::Constant;
                    sample(key)
                }
                SamplerInterpolation::Linear => {
                    tangent.interpolation = Interpolation::Linear;
                    sample(key)
                }
                SamplerInterpolation::Cubicspline => {
                    let [before, after] = adjacent_spans(times, key);
                    let row = key * 3;
                    tangent.in_dt = -before / 3.0;
                    tangent.out_dt = after / 3.0;
                    tangent.in_dv = -sample(row) * (before / FLICKS_PER_SECOND as f64) / 3.0;
                    tangent.out_dv = sample(row + 2) * (after / FLICKS_PER_SECOND as f64) / 3.0;
                    sample(row + 1)
                }
            };
            curve
                .insert_key(CurveKey::new(tick, value, tangent))
                .map_err(|error| core_error(path, error))?;
        }
        doc.add_track(None, TrackKind::Curve(curve))
            .map_err(|error| core_error(path, error))
    }

    fn add_rotation(
        &self,
        doc: &mut TimelineDoc,
        times: &[Tick],
        path: &str,
        diagnostics: &mut Vec<GltfDiagnostic>,
    ) -> Result<TrackId> {
        let mut track = QuatTrack::default();
        let mut normalized = false;
        let cubic = self.interpolation == SamplerInterpolation::Cubicspline;
        for (key, &tick) in times.iter().enumerate() {
            let row = key * self.interpolation.samples_per_key();
            let value = self.output.sample::<4>(row + usize::from(cubic));
            let norm_sq: f64 = value.iter().map(|&component| component * component).sum();
            normalized |= (norm_sq - 1.0).abs() > 1e-6;
            let inserted = match self.interpolation {
                SamplerInterpolation::Step => track.insert_key(tick, value, QuatInterp::Constant),
                SamplerInterpolation::Linear => track.insert_key(tick, value, QuatInterp::Slerp),
                SamplerInterpolation::Cubicspline => {
                    let derivative = |row| {
                        self.output
                            .sample::<4>(row)
                            .map(|component| component / FLICKS_PER_SECOND as f64)
                    };
                    track.insert_hermite_key(tick, value, derivative(row), derivative(row + 2))
                }
            };
            inserted.map_err(|error| core_error(path, error))?;
        }
        if normalized {
            diagnostics.push(GltfDiagnostic::new(
                GltfDiagnosticKind::NormalizedQuaternion,
                path,
                "rotation samples were normalized while preserving their signs",
            ));
        }
        doc.add_track(None, TrackKind::Quat(track))
            .map_err(|error| core_error(path, error))
    }
}
