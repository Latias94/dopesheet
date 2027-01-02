//! Composition across host-resolved child timeline documents.

use alloc::{vec, vec::Vec};
use core::{cmp::Ordering, ops::ControlFlow};

use super::curve_eval::blend_override;
use super::{EvalPolicy, PlanId, SoloActivation, SoloScope, ZeroWeightEventPolicy};
use crate::error::{CoreError, Result};
use crate::id::{ClipId, DocId, TrackId};
use crate::model::{
    Clip, ClipLoopMode, ClipTimeWarp, CurveTrack, LayerOrderPolicy, LayerStackDirection,
    TimelineDoc, TopologyIndex, TrackKind, fold_media_tick,
};
use crate::time::{Tick, TickRange, TickReal};

pub use crate::id::{
    ChannelSelector, InstancePathId, InstanceSelector, LogicalSubSequenceBinding,
    SubSequenceBinding, SubSequenceConfig, SubSequenceRef, SubSequenceResolver,
};

use super::clip_eval::{ActiveClipSample, active_clips, saturating_lap};
use super::curve_eval::evaluate_curve_at;
use super::events::{
    ClipSourceMap, DEFAULT_MAX_EVENT_LAPS, DirectedRange, EvalInterval, EventHit, EventTracks,
    JumpEventPolicy, LapBudget, SourceTime, Traversal, TraversalMode, TraversalPart,
};

const MAX_DEPTH: usize = 16;

impl CoreError {
    /// The resolver returned a document already on the active ancestor chain.
    #[allow(non_upper_case_globals)]
    pub const CycleDetected: Self = Self::InvariantViolation("sub-sequence cycle detected");
}

/// One active clip that resolves to a child sequence, in depth-first order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubSequenceClipSample {
    pub parent_doc_id: DocId,
    pub parent_track: TrackId,
    pub child_doc_id: DocId,
    /// Nesting depth with direct children at depth one.
    pub depth: usize,
    /// The clip sample in its parent document's timebase.
    pub clip: ActiveClipSample,
    pub child_time: TickReal,
    /// Product of the clip weights from the root to this sample.
    pub blend_weight: f64,
}

/// An event in a resolved child sequence. The hit timestamp is in unfolded root time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SubSequenceEventHit {
    pub doc_id: DocId,
    pub parent_doc_id: DocId,
    pub clip_id: ClipId,
    pub depth: usize,
    pub event: EventHit,
    pub instance_path: InstancePathId,
}

pub type NestedEventHit = SubSequenceEventHit;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubSequenceBudgets {
    pub max_depth: usize,
    pub max_slots: usize,
    pub max_nodes: usize,
    pub max_hits: usize,
    pub max_laps: usize,
    pub max_instances: usize,
    pub max_instructions: usize,
}

impl Default for SubSequenceBudgets {
    fn default() -> Self {
        Self {
            max_depth: MAX_DEPTH,
            max_slots: 256,
            max_nodes: 100_000,
            max_hits: 4096,
            max_laps: DEFAULT_MAX_EVENT_LAPS,
            max_instances: 16_384,
            max_instructions: 100_000,
        }
    }
}

impl SubSequenceBudgets {
    /// Monotonically combines two sub-sequence evaluation budgets.
    #[must_use]
    pub const fn intersect(self, other: Self) -> Self {
        const fn min_usize(a: usize, b: usize) -> usize {
            if a < b { a } else { b }
        }
        let Self {
            max_depth: a_depth,
            max_slots: a_slots,
            max_nodes: a_nodes,
            max_hits: a_hits,
            max_laps: a_laps,
            max_instances: a_inst,
            max_instructions: a_insn,
        } = self;
        let Self {
            max_depth: b_depth,
            max_slots: b_slots,
            max_nodes: b_nodes,
            max_hits: b_hits,
            max_laps: b_laps,
            max_instances: b_inst,
            max_instructions: b_insn,
        } = other;
        Self {
            max_depth: min_usize(a_depth, b_depth),
            max_slots: min_usize(a_slots, b_slots),
            max_nodes: min_usize(a_nodes, b_nodes),
            max_hits: min_usize(a_hits, b_hits),
            max_laps: min_usize(a_laps, b_laps),
            max_instances: min_usize(a_inst, b_inst),
            max_instructions: min_usize(a_insn, b_insn),
        }
    }

    /// Monotonically tightens this budget against `other`. Alias of [`Self::intersect`].
    #[must_use]
    pub const fn tighten(self, other: Self) -> Self {
        self.intersect(other)
    }

    fn compatibility(config: SubSequenceConfig, slots: usize) -> Self {
        Self {
            max_depth: usize::from(config.max_depth).min(MAX_DEPTH),
            max_slots: slots,
            ..Self::default()
        }
    }
}

fn capacity(required: usize, available: usize) -> Result<()> {
    if required > available {
        return Err(CoreError::CapacityExceeded {
            required,
            available,
        });
    }
    Ok(())
}

fn consume(used: &mut usize, count: usize, limit: usize) -> Result<()> {
    *used = used
        .checked_add(count)
        .ok_or(CoreError::ArithmeticOverflow)?;
    capacity(*used, limit)
}

#[derive(Debug)]
struct Instance<'a> {
    doc: &'a TimelineDoc,
    path: InstancePathId,
    ordinal: usize,
    layers: Vec<Layer<'a>>,
}

#[derive(Debug)]
enum Layer<'a> {
    Scalar(TrackId, usize),
    Events(TrackId),
    Clips(TrackId, Vec<Option<Instance<'a>>>),
}

/// Documents are borrowed for the plan lifetime. Each player supplies its own scratch.
#[derive(Debug)]
pub struct CompiledSubSequencePlan<'a> {
    id: PlanId,
    root: Instance<'a>,
    policy: EvalPolicy,
    budgets: SubSequenceBudgets,
    slots: usize,
    depth: usize,
}

struct Compiler<'a, 'b, R> {
    resolver: &'a R,
    bindings: &'b [LogicalSubSequenceBinding],
    policy: EvalPolicy,
    limits: SubSequenceBudgets,
    ancestors: [DocId; MAX_DEPTH],
    instances: usize,
    instructions: usize,
    work: usize,
    max_work: usize,
    depth: usize,
}

fn ordered_tracks(doc: &TimelineDoc) -> Vec<TrackId> {
    let mut tracks = match doc.layer_order_policy() {
        LayerOrderPolicy::TrackTreePreorder => TopologyIndex::build(doc)
            .nodes()
            .iter()
            .map(|n| n.track)
            .collect(),
        LayerOrderPolicy::LegacySlotOrder => doc.tracks().map(|(id, _)| id).collect(),
        LayerOrderPolicy::Explicit => doc.explicit_layer_order().to_vec(),
    };
    if doc.layer_stack_direction() == LayerStackDirection::BottomUp {
        tracks.reverse();
    }
    tracks
}

impl<'a, R: SubSequenceResolver> Compiler<'a, '_, R> {
    fn build(
        &mut self,
        doc: &'a TimelineDoc,
        path: InstancePathId,
        asset: Option<SubSequenceRef>,
        selected: Option<&[TrackId]>,
    ) -> Result<Instance<'a>> {
        let depth = path.clips().len();
        if self.ancestors[..depth].contains(&doc.doc_id()) {
            return Err(CoreError::CycleDetected);
        }
        self.depth = self.depth.max(depth);
        let ordinal = self.instances;
        consume(&mut self.instances, 1, self.limits.max_instances)?;
        consume(&mut self.work, doc.track_slot_count(), self.max_work)?;
        let tracks = if let Some(ids) = selected {
            consume(&mut self.work, ids.len(), self.max_work)?;
            let mut selected_slots = vec![false; doc.track_slot_count()];
            let mut tracks = Vec::with_capacity(ids.len().min(doc.track_slot_count()));
            for &id in ids {
                doc.clip_track(id)?;
                let seen = &mut selected_slots[id.index() as usize];
                if !*seen {
                    tracks.push(id);
                    *seen = true;
                }
            }
            tracks
        } else {
            ordered_tracks(doc)
        };
        let mut layers = Vec::new();
        let mut solo = false;
        if self.policy.solo_scope == SoloScope::Document {
            for (id, _) in doc.tracks() {
                consume(&mut self.work, doc.ancestors_of(id).count(), self.max_work)?;
                let active = if self.policy.solo_activation == SoloActivation::Flagged {
                    self.policy.eligibility(doc, id).solo_eligible
                } else {
                    self.policy.is_effective_solo_writer(doc, id)
                };
                if active {
                    solo = true;
                    break;
                }
            }
        }
        let mut writers = Vec::new();
        for id in tracks {
            let entry = doc
                .track(id)
                .ok_or(CoreError::InvalidHandle("sequence track"))?;
            consume(&mut self.work, doc.ancestors_of(id).count(), self.max_work)?;
            let eligibility = self.policy.eligibility(doc, id);
            let before = writers.len();
            match entry.kind() {
                TrackKind::Curve(_) if depth > 0 => {
                    consume(&mut self.work, self.bindings.len(), self.max_work)?;
                    for b in self.bindings {
                        let matches_instance = match &b.instance {
                            InstanceSelector::AnyInstance => true,
                            InstanceSelector::Asset(key) => asset == Some(*key),
                            InstanceSelector::InstancePath(ids) => path.clips() == ids,
                        };
                        let matches_channel = match b.channel {
                            ChannelSelector::LegacyTrack(track) => track == id,
                            ChannelSelector::ScopedTrack { doc: scope, track } => {
                                scope == doc.doc_id() && track == id
                            }
                            ChannelSelector::TargetBinding(target) => {
                                entry.properties().binding == Some(target)
                            }
                        };
                        if matches_instance && matches_channel {
                            consume(&mut self.instructions, 1, self.limits.max_instructions)?;
                            writers.push((id, Some(b.output_slot), eligibility));
                        }
                    }
                }
                TrackKind::Clip(_) | TrackKind::Discrete(_) | TrackKind::Marker(_) => {
                    consume(&mut self.instructions, 1, self.limits.max_instructions)?;
                    writers.push((id, None, eligibility));
                }
                _ => {}
            }
            if writers.len() != before {
                solo |= eligibility.solo_eligible
                    && (self.policy.solo_activation == SoloActivation::Flagged
                        || !eligibility.blocked);
            }
        }
        for (id, slot, eligibility) in writers {
            if !eligibility.contributes(solo) {
                continue;
            }
            if let Some(slot) = slot {
                layers.push(Layer::Scalar(id, slot));
                continue;
            }
            let Ok(track) = doc.clip_track(id) else {
                layers.push(Layer::Events(id));
                continue;
            };
            consume(
                &mut self.instructions,
                track.clips().len(),
                self.limits.max_instructions,
            )?;
            consume(&mut self.work, track.clips().len(), self.max_work)?;
            let mut children = Vec::with_capacity(track.clips().len());
            for &clip in track.clips() {
                let reference = SubSequenceRef {
                    scope_doc_id: doc.doc_id(),
                    target_key: doc
                        .clip(clip)
                        .ok_or(CoreError::InvalidHandle("clip"))?
                        .payload,
                };
                let child = if let Some(child) = self.resolver.resolve(reference) {
                    capacity(depth + 1, self.limits.max_depth.min(MAX_DEPTH))?;
                    self.ancestors[depth] = doc.doc_id();
                    Some(self.build(child, path.child(clip), Some(reference), None)?)
                } else {
                    None
                };
                children.push(child);
            }
            layers.push(Layer::Clips(id, children));
        }
        Ok(Instance {
            doc,
            path,
            ordinal,
            layers,
        })
    }
}

impl<'a> CompiledSubSequencePlan<'a> {
    pub const fn id(&self) -> PlanId {
        self.id
    }

    /// Resolve all reachable instances in layer order. The root slice
    /// selects clip tracks and child documents supply their own layers.
    pub fn compile(
        root: &'a TimelineDoc,
        resolver: &'a impl SubSequenceResolver,
        tracks: &[TrackId],
        bindings: &[LogicalSubSequenceBinding],
        policy: EvalPolicy,
        budgets: SubSequenceBudgets,
    ) -> Result<Self> {
        Self::compile_with_work_limit(
            root, resolver, tracks, bindings, policy, budgets, 16_000_000,
        )
    }
    pub fn compile_with_work_limit(
        root: &'a TimelineDoc,
        resolver: &'a impl SubSequenceResolver,
        tracks: &[TrackId],
        bindings: &[LogicalSubSequenceBinding],
        policy: EvalPolicy,
        budgets: SubSequenceBudgets,
        max_compile_work: usize,
    ) -> Result<Self> {
        capacity(bindings.len(), max_compile_work)?;
        let mut slots = 0;
        for b in bindings {
            if b.output_slot >= budgets.max_slots {
                return Err(CoreError::InvalidHandle("sub-sequence output slot"));
            }
            slots = slots.max(b.output_slot + 1);
        }
        let mut compiler = Compiler {
            resolver,
            bindings,
            policy,
            limits: budgets,
            ancestors: [DocId(0); MAX_DEPTH],
            instances: 0,
            instructions: 0,
            depth: 0,
            work: bindings.len(),
            max_work: max_compile_work,
        };
        let root = compiler.build(root, InstancePathId::new(root.doc_id()), None, Some(tracks))?;
        Ok(Self {
            id: PlanId::next()?,
            root,
            policy,
            budgets,
            slots,
            depth: compiler.depth,
        })
    }
    /// Preallocate frames only for the bound outputs and reachable depths.
    pub fn workspace(&self) -> Result<SubSequenceWorkspace> {
        SubSequenceWorkspace::new(SubSequenceBudgets {
            max_depth: self.depth,
            max_slots: self.slots,
            ..self.budgets
        })
    }
}

#[derive(Debug, Default)]
struct Frame {
    parent: usize,
    values: Vec<f64>,
    written_bits: Vec<u64>,
    touched_slots: Vec<u32>,
}

impl Frame {
    fn reset(&mut self, parent: usize) {
        self.parent = parent;
        for i in self.touched_slots.drain(..) {
            self.written_bits[i as usize / 64] = 0;
        }
    }
    fn get(&self, i: usize) -> Option<f64> {
        (self.written_bits[i / 64] & (1 << (i % 64)) != 0).then(|| self.values[i])
    }
    fn set(&mut self, i: usize, value: f64) {
        if self.get(i).is_none() {
            self.touched_slots.push(i as u32);
            self.written_bits[i / 64] |= 1 << (i % 64);
        }
        self.values[i] = value;
    }
}

/// Sparse branch frames and ordered crossing storage. No growth during playback.
#[derive(Debug)]
pub struct SubSequenceWorkspace {
    limits: SubSequenceBudgets,
    frames: Vec<Frame>,
    hits: Vec<Crossing>,
    events: Vec<NestedEventHit>,
    nodes: usize,
}

fn reserved<T>(count: usize) -> Result<Vec<T>> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(count)
        .map_err(|_| CoreError::CapacityExceeded {
            required: count,
            available: 0,
        })?;
    Ok(values)
}

impl SubSequenceWorkspace {
    pub fn new(limits: SubSequenceBudgets) -> Result<Self> {
        Self::with_scratch_limit(limits, 256 * 1024 * 1024)
    }
    pub fn with_scratch_limit(
        limits: SubSequenceBudgets,
        max_scratch_bytes: usize,
    ) -> Result<Self> {
        let slots = limits.max_slots;
        capacity(slots, u32::MAX as usize)?;
        let count = 1 + 2 * limits.max_depth.min(MAX_DEPTH);
        let frame_bytes = slots
            .saturating_mul(12)
            .saturating_add(slots.div_ceil(64) * 8)
            .saturating_add(size_of::<Frame>());
        let event_bytes = limits
            .max_hits
            .saturating_mul(size_of::<Crossing>() + size_of::<NestedEventHit>());
        capacity(
            frame_bytes
                .saturating_mul(count)
                .saturating_add(event_bytes),
            max_scratch_bytes,
        )?;
        let mut frames = reserved(count)?;
        for _ in 0..count {
            let mut values = reserved(slots)?;
            values.resize(slots, 0.0);
            let mut written_bits = reserved(slots.div_ceil(64))?;
            written_bits.resize(slots.div_ceil(64), 0);
            frames.push(Frame {
                parent: 0,
                values,
                written_bits,
                touched_slots: reserved(slots)?,
            });
        }
        Ok(Self {
            limits,
            frames,
            hits: reserved(limits.max_hits)?,
            events: reserved(limits.max_hits)?,
            nodes: 0,
        })
    }

    fn inherited(&self, mut frame: usize, slot: usize, base: &[f64]) -> f64 {
        loop {
            if let Some(value) = self.frames[frame].get(slot) {
                return value;
            }
            if frame == 0 {
                return base[slot];
            }
            frame = self.frames[frame].parent;
        }
    }

    fn blend(&mut self, parent: usize, first: usize, weights: [f64; 2], base: &[f64]) {
        for branch in 0..2 {
            if weights[branch] == 0.0 {
                continue;
            }
            for index in 0..self.frames[first + branch].touched_slots.len() {
                let slot = self.frames[first + branch].touched_slots[index] as usize;
                let a = self.frames[first].get(slot);
                if branch == 1 && weights[0] != 0.0 && a.is_some() {
                    continue;
                }
                let b = self.frames[first + 1].get(slot);
                let current = self.inherited(parent, slot, base);
                let value = match (a, b) {
                    (Some(x), Some(y)) if weights[0] != 0.0 && weights[1] != 0.0 => {
                        blend_override(x, y, weights[1])
                    }
                    (Some(x), _) if weights[0] != 0.0 => blend_override(current, x, weights[0]),
                    (_, Some(y)) => blend_override(current, y, weights[1]),
                    _ => continue,
                };
                self.frames[parent].set(slot, value);
            }
        }
    }
}

/// Exact Euclidean-floor Q64.64 timebase scaling shared by playback and navigation.
fn scale_timebase_q64_64(from_tps: i64, to_tps: i64, time: TickReal) -> Result<TickReal> {
    if from_tps == to_tps {
        return Ok(time);
    }
    let divisor = gcd(
        u128::from(to_tps.unsigned_abs()),
        u128::from(from_tps.unsigned_abs()),
    ) as u128;
    let num = (to_tps as u128) / divisor;
    let den = (from_tps as u128) / divisor;
    let den_signed = den as i128;
    let raw = time.raw_q64_64();
    let quot = raw.div_euclid(den_signed);
    let rem = raw.rem_euclid(den_signed) as u128;
    // rem < den < 2^63 and num < 2^63, so rem * num < 2^126 cannot overflow u128.
    let frac_part = (rem * num) / den;
    if quot >= 0 {
        let whole = (quot as u128)
            .checked_mul(num)
            .and_then(|v| v.checked_add(frac_part))
            .ok_or(CoreError::ArithmeticOverflow)?;
        i128::try_from(whole)
            .map(TickReal)
            .map_err(|_| CoreError::ArithmeticOverflow)
    } else {
        let prod = quot
            .unsigned_abs()
            .checked_mul(num)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let neg_mag = prod - frac_part;
        match neg_mag.cmp(&(1_u128 << 127)) {
            Ordering::Equal => Ok(TickReal(i128::MIN)),
            Ordering::Less => Ok(TickReal(-(neg_mag as i128))),
            Ordering::Greater => Err(CoreError::ArithmeticOverflow),
        }
    }
}

fn child_time(parent: &TimelineDoc, child: &TimelineDoc, time: TickReal) -> Result<TickReal> {
    scale_timebase_q64_64(
        parent.timebase().ticks_per_second,
        child.timebase().ticks_per_second,
        time,
    )
}

struct Mixer<'a> {
    workspace: &'a mut SubSequenceWorkspace,
    base: &'a [f64],
    samples: Option<&'a mut Vec<SubSequenceClipSample>>,
    max_nodes: usize,
}

impl Mixer<'_> {
    fn visit(
        &mut self,
        node: &Instance<'_>,
        time: TickReal,
        frame: usize,
        weight: f64,
    ) -> Result<()> {
        let depth = node.path.clips().len();
        for layer in &node.layers {
            consume(&mut self.workspace.nodes, 1, self.max_nodes)?;
            match layer {
                Layer::Scalar(track, slot) => {
                    if self.samples.is_some() {
                        continue;
                    }
                    let value = evaluate_curve_at(node.doc, *track, time, None)?;
                    self.workspace.frames[frame].set(*slot, value);
                }
                Layer::Events(_) => {}
                Layer::Clips(id, children) => {
                    let first = 1 + 2 * depth;
                    let mut weights = [0.0; 2];
                    let track = node.doc.clip_track(*id)?;
                    let samples = active_clips(node.doc, *id, time)?;
                    for (branch, index) in track.query_active_indices(time).enumerate() {
                        let Some(child) = &children[index] else {
                            continue;
                        };
                        let clip = samples[branch].expect("active clip index");
                        let child_time = child_time(node.doc, child.doc, clip.source_time)?;
                        let blend_weight = weight * clip.blend_weight;
                        if let Some(out) = &mut self.samples {
                            out.push(SubSequenceClipSample {
                                parent_doc_id: node.doc.doc_id(),
                                parent_track: *id,
                                child_doc_id: child.doc.doc_id(),
                                depth: depth + 1,
                                clip,
                                child_time,
                                blend_weight,
                            });
                        }
                        weights[branch] = clip.blend_weight;
                        self.workspace.frames[first + branch].reset(frame);
                        self.visit(child, child_time, first + branch, blend_weight)?;
                    }
                    if weights.iter().any(|&w| w != 0.0) {
                        self.workspace.blend(frame, first, weights, self.base);
                    }
                }
            }
        }
        Ok(())
    }
}

impl CompiledSubSequencePlan<'_> {
    /// Copies the input once, then publishes only slots written by active layers.
    /// Errors leave every output slot untouched.
    pub fn evaluate_curves(
        &self,
        time: TickReal,
        base: &[f64],
        out: &mut [f64],
        workspace: &mut SubSequenceWorkspace,
    ) -> Result<()> {
        if base.len() != out.len() {
            return Err(CoreError::InvariantViolation(
                "sub-sequence base and output lengths differ",
            ));
        }
        capacity(self.slots, base.len().min(workspace.limits.max_slots))?;
        capacity(self.depth, workspace.limits.max_depth)?;
        workspace.nodes = 0;
        workspace.frames[0].reset(0);
        let max_nodes = self.budgets.max_nodes.min(workspace.limits.max_nodes);
        Mixer {
            workspace,
            base,
            samples: None,
            max_nodes,
        }
        .visit(&self.root, time, 0, 1.0)?;
        out.copy_from_slice(base);
        let root = &workspace.frames[0];
        for &slot in &root.touched_slots {
            out[slot as usize] = root.values[slot as usize];
        }
        Ok(())
    }

    pub fn sample_clips(
        &self,
        time: TickReal,
        out: &mut Vec<SubSequenceClipSample>,
        workspace: &mut SubSequenceWorkspace,
    ) -> Result<()> {
        out.clear();
        capacity(self.depth, workspace.limits.max_depth)?;
        capacity(self.slots, workspace.limits.max_slots)?;
        workspace.nodes = 0;
        workspace.frames[0].reset(0);
        let max_nodes = self.budgets.max_nodes.min(workspace.limits.max_nodes);
        let result = Mixer {
            workspace,
            base: &[],
            samples: Some(out),
            max_nodes,
        }
        .visit(&self.root, time, 0, 1.0);
        if result.is_err() {
            out.clear();
        }
        result
    }
}

#[allow(clippy::too_many_arguments)]
pub fn evaluate_subsequence_curves(
    root: &TimelineDoc,
    resolver: &impl SubSequenceResolver,
    tracks: &[TrackId],
    bindings: &[SubSequenceBinding],
    time: TickReal,
    config: SubSequenceConfig,
    base: &[f64],
    out: &mut [f64],
) -> Result<()> {
    let logical: Vec<_> = bindings.iter().copied().map(Into::into).collect();
    evaluate_logical_subsequence_curves(root, resolver, tracks, &logical, time, config, base, out)
}

#[allow(clippy::too_many_arguments)]
pub fn evaluate_logical_subsequence_curves(
    root: &TimelineDoc,
    resolver: &impl SubSequenceResolver,
    tracks: &[TrackId],
    bindings: &[LogicalSubSequenceBinding],
    time: TickReal,
    config: SubSequenceConfig,
    base: &[f64],
    out: &mut [f64],
) -> Result<()> {
    if base.len() == out.len() {
        out.copy_from_slice(base);
    }
    let mut budgets = SubSequenceBudgets::compatibility(config, base.len());
    budgets.max_hits = 0;
    let plan = CompiledSubSequencePlan::compile(
        root,
        resolver,
        tracks,
        bindings,
        EvalPolicy::playback(),
        budgets,
    )?;
    plan.evaluate_curves(time, base, out, &mut plan.workspace()?)
}

pub fn sample_subsequence_clips(
    root: &TimelineDoc,
    resolver: &impl SubSequenceResolver,
    tracks: &[TrackId],
    time: TickReal,
    config: SubSequenceConfig,
    out: &mut Vec<SubSequenceClipSample>,
) -> Result<()> {
    out.clear();
    let mut budgets = SubSequenceBudgets::compatibility(config, 0);
    budgets.max_hits = 0;
    let plan = CompiledSubSequencePlan::compile(
        root,
        resolver,
        tracks,
        &[],
        EvalPolicy::playback(),
        budgets,
    )?;
    plan.sample_clips(time, out, &mut plan.workspace()?)
}

// Reduced fractions in ticks. Compare via continued fractions so sorting
// never needs an overflowing cross product or a fallible comparator.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Exact {
    n: i128,
    d: i128,
}

fn gcd(mut a: u128, mut b: u128) -> i128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a as i128
}

impl Ord for Exact {
    #[allow(clippy::many_single_char_names)]
    fn cmp(&self, other: &Self) -> Ordering {
        let (mut a, mut b, mut c, mut d) = (self.n, self.d, other.n, other.d);
        loop {
            let order = a.div_euclid(b).cmp(&c.div_euclid(d));
            if order != Ordering::Equal {
                return order;
            }
            let (x, y) = (a.rem_euclid(b), c.rem_euclid(d));
            if x == 0 || y == 0 {
                return x.cmp(&y);
            }
            (a, b, c, d) = (d, y, b, x);
        }
    }
}
impl PartialOrd for Exact {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Exact {
    fn new(n: i128, d: i128) -> Self {
        let factor = gcd(n.unsigned_abs(), d as u128);
        Self {
            n: n / factor,
            d: d / factor,
        }
    }
    fn ticks(t: Tick) -> Self {
        Self {
            n: i128::from(t.0),
            d: 1,
        }
    }
    fn real(t: TickReal) -> Self {
        Self::new(t.raw_q64_64(), 1_i128 << 64)
    }
    fn speed(speed: f64) -> Result<Self> {
        if speed == 0.0 {
            return Ok(Self { n: 0, d: 1 });
        }
        if !speed.is_finite() || speed.is_subnormal() {
            return Err(CoreError::NonFiniteOrOutOfDomain("sub-sequence speed"));
        }
        let bits = speed.to_bits();
        let mut mantissa = (bits & ((1_u64 << 52) - 1)) | (1_u64 << 52);
        let zeros = mantissa.trailing_zeros();
        mantissa >>= zeros;
        let power = ((bits >> 52) & 2047) as i32 - 1075 + zeros as i32;
        let unit = 1_i128
            .checked_shl(power.unsigned_abs())
            .filter(|&x| x > 0)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let n = i128::from(mantissa) * if speed < 0.0 { -1 } else { 1 };
        if power < 0 {
            Ok(Self { n, d: unit })
        } else {
            Ok(Self {
                n: n.checked_mul(unit).ok_or(CoreError::ArithmeticOverflow)?,
                d: 1,
            })
        }
    }
    fn inverse(self) -> Result<Self> {
        if self.n == 0 {
            return Err(CoreError::ArithmeticOverflow);
        }
        Ok(Self {
            n: self.d * self.n.signum(),
            d: self.n.checked_abs().ok_or(CoreError::ArithmeticOverflow)?,
        })
    }
    fn mul(self, by: Self) -> Result<Self> {
        let a = gcd(self.n.unsigned_abs(), by.d as u128);
        let b = gcd(by.n.unsigned_abs(), self.d as u128);
        let n = (self.n / a)
            .checked_mul(by.n / b)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let d = (self.d / b)
            .checked_mul(by.d / a)
            .ok_or(CoreError::ArithmeticOverflow)?;
        Ok(Self { n, d })
    }
    fn shift(self, ticks: i128) -> Result<Self> {
        let n = ticks
            .checked_mul(self.d)
            .and_then(|v| self.n.checked_add(v))
            .ok_or(CoreError::ArithmeticOverflow)?;
        Ok(Self { n, ..self })
    }
    fn reflect(self, around: i128) -> Result<Self> {
        let n = around
            .checked_mul(self.d)
            .and_then(|v| v.checked_sub(self.n))
            .ok_or(CoreError::ArithmeticOverflow)?;
        Ok(Self { n, ..self })
    }
    fn floor(self) -> i128 {
        self.n.div_euclid(self.d)
    }
    // Floor in Q64.64. Long division is only needed for wide denominators.
    fn quantize(self) -> Result<TickReal> {
        let whole = i64::try_from(self.floor()).map_err(|_| CoreError::ArithmeticOverflow)?;
        let mut r = self.n.rem_euclid(self.d) as u128;
        let d = self.d as u128;
        let fraction = if r <= u128::from(u64::MAX) {
            (r << 64) / d
        } else {
            let mut bits = 0;
            for _ in 0..64 {
                r *= 2;
                bits = (bits << 1) | u128::from(r >= d);
                if r >= d {
                    r -= d;
                }
            }
            bits
        };
        Ok(TickReal((i128::from(whole) << 64) | fraction as i128))
    }
}

#[derive(Clone, Copy)]
struct Span {
    start: Exact,
    end: Exact,
    start_closed: bool,
    end_closed: bool,
}

impl Span {
    fn from_range(range: DirectedRange) -> Self {
        Self {
            start: Exact::real(range.start),
            end: Exact::real(range.end),
            start_closed: range.start_closed,
            end_closed: range.end_closed,
        }
    }
    fn map(self, f: impl Fn(Exact) -> Result<Exact>) -> Result<Self> {
        Ok(Self {
            start: f(self.start)?,
            end: f(self.end)?,
            ..self
        })
    }
    fn flip(self) -> Self {
        Self {
            start: self.end,
            end: self.start,
            start_closed: self.end_closed,
            end_closed: self.start_closed,
        }
    }
    fn intersect(self, lo: Exact, hi: Exact) -> Option<Self> {
        let reverse = self.start > self.end;
        let mut span = if reverse { self.flip() } else { self };
        if span.start < lo {
            span.start = lo;
            span.start_closed = true;
        }
        if span.end >= hi {
            span.end = hi;
            span.end_closed = false;
        }
        if span.start > span.end
            || (span.start == span.end && !(span.start_closed && span.end_closed))
        {
            return None;
        }
        Some(if reverse { span.flip() } else { span })
    }
    // Only integral event keys are queried here. An inexact lower endpoint
    // excludes its floor, an inexact upper endpoint includes its floor.
    fn keys(self) -> Result<DirectedRange> {
        let start = self.start.quantize()?;
        let end = self.end.quantize()?;
        let reverse = self.start > self.end;
        Ok(DirectedRange {
            start,
            end,
            start_closed: if Exact::real(start) == self.start {
                self.start_closed
            } else {
                reverse
            },
            end_closed: if Exact::real(end) == self.end {
                self.end_closed
            } else {
                !reverse
            },
        })
    }
}

#[derive(Clone, Copy)]
struct Step {
    span: Span,
    mode: TraversalMode,
    lap: i64,
    from_exclusive_end: bool,
}

#[derive(Debug)]
struct Crossing {
    time: Exact,
    instance: usize,
    track: usize,
    key: usize,
    hit: NestedEventHit,
}

type RootTime<'a> = dyn FnMut(Exact) -> Result<Option<Exact>> + 'a;

struct EventWalker<'a> {
    hits: &'a mut Vec<Crossing>,
    nodes: usize,
    max_nodes: usize,
    max_hits: usize,
    jump: JumpEventPolicy,
    skip_zero: bool,
}

impl EventWalker<'_> {
    fn visit(
        &mut self,
        node: &Instance<'_>,
        parent: DocId,
        step: Step,
        root_time: &mut RootTime<'_>,
        laps: &mut LapBudget,
    ) -> Result<()> {
        let span = step.span;
        let lo = span.start.min(span.end).quantize()?;
        let hi = span.start.max(span.end).quantize()?;
        for (ordinal, layer) in node.layers.iter().enumerate() {
            consume(&mut self.nodes, 1, self.max_nodes)?;
            match layer {
                Layer::Scalar(..) => {}
                Layer::Events(track) => {
                    self.events(node, parent, (*track, ordinal), step, root_time)?;
                }
                Layer::Clips(track, children) => {
                    let clips = node.doc.clip_track(*track)?;
                    for index in clips.intersecting_indices(lo, hi) {
                        consume(&mut self.nodes, 1, self.max_nodes)?;
                        let Some(child) = &children[index] else {
                            continue;
                        };
                        let clip = node
                            .doc
                            .clip(clips.clips()[index])
                            .ok_or(CoreError::InvalidHandle("clip"))?;
                        let end = Exact::ticks(clip.range()?.end());
                        let clipped = if node.path.clips().is_empty() {
                            span.keys()?
                                .intersect_half_open(clip.range()?)
                                .map(Span::from_range)
                        } else {
                            span.intersect(Exact::ticks(clip.start), end)
                        };
                        let Some(range) = clipped else {
                            continue;
                        };
                        let local = Step {
                            span: range,
                            from_exclusive_end: range.start == end
                                || (step.from_exclusive_end && range.start == span.start),
                            ..step
                        };
                        let scale = Exact::new(
                            i128::from(child.doc.timebase().ticks_per_second),
                            i128::from(node.doc.timebase().ticks_per_second),
                        );
                        let edge = Edge {
                            parent: node.doc,
                            child,
                            clip,
                            scale,
                        };
                        let skip = self.skip_zero;
                        let mut project = |t: Exact| {
                            if skip
                                && !active_clips(node.doc, *track, t.quantize()?)?
                                    .into_iter()
                                    .flatten()
                                    .any(|s| s.clip_id == clip.id && s.blend_weight != 0.0)
                            {
                                return Ok(None);
                            }
                            root_time(t)
                        };
                        match clip.time_warp {
                            ClipTimeWarp::Linear(speed) => {
                                self.linear(
                                    &edge,
                                    local,
                                    Exact::speed(speed)?,
                                    &mut project,
                                    laps,
                                )?;
                            }
                            ClipTimeWarp::Curve(_) => {
                                self.warp(&edge, local, &mut project, laps)?;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn events(
        &mut self,
        node: &Instance<'_>,
        parent: DocId,
        (id, ordinal): (TrackId, usize),
        step: Step,
        root_time: &mut RootTime<'_>,
    ) -> Result<()> {
        let ids = [id];
        let events = EventTracks::new(node.doc, &ids)?;
        let mut error = None;

        let mut record = |event: EventHit| -> Result<()> {
            let target = if step.mode == TraversalMode::Seek {
                step.span.end
            } else {
                Exact::real(event.timeline_time)
            };
            let Some(time) = root_time(target)? else {
                return Ok(());
            };
            capacity(self.hits.len() + 1, self.max_hits)?;
            self.hits.push(Crossing {
                time,
                instance: node.ordinal,
                track: ordinal,
                // EventTracks emits simultaneous keys in canonical order.
                // A global ordinal also disambiguates jumps across pieces.
                key: self.hits.len(),
                hit: NestedEventHit {
                    doc_id: node.doc.doc_id(),
                    parent_doc_id: parent,
                    clip_id: *node.path.clips().last().expect("child event"),
                    depth: node.path.clips().len(),
                    instance_path: node.path,
                    event,
                },
            });

            Ok(())
        };
        let mut emit = |event| {
            if let Err(err) = record(event) {
                error = Some(err);
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        };
        let _ = if step.mode == TraversalMode::Seek {
            events.seek(
                step.span.end.quantize()?,
                TickReal::ZERO,
                step.lap,
                &mut emit,
            )
        } else {
            events.advance(
                step.span.keys()?,
                step.lap,
                |tick| Ok(tick.into()),
                &mut emit,
            )?
        };
        error.map_or(Ok(()), Err)
    }

    fn linear(
        &mut self,
        edge: &Edge<'_, '_>,
        step: Step,
        speed: Exact,
        root_time: &mut RootTime<'_>,
        laps: &mut LapBudget,
    ) -> Result<()> {
        let clip = edge.clip;
        let offset = i128::from(clip.warp_phase_offset.0) - i128::from(clip.start.0);
        let origin = i128::from(clip.source_in.0);
        let mut source = step
            .span
            .map(|t| t.shift(offset)?.mul(speed)?.shift(origin))?;
        if speed.n == 0 {
            if !source.start_closed && step.mode == TraversalMode::Advance {
                return Ok(());
            }
            source.end_closed = true;
        }
        let mut inverse = |t: Exact| {
            let parent = if speed.n == 0 {
                step.span.start
            } else {
                t.shift(-origin)?.mul(speed.inverse()?)?.shift(-offset)?
            };
            root_time(parent)
        };
        let Some(media) = clip.loop_range()? else {
            return self.descend(
                edge,
                Step {
                    span: source,
                    ..step
                },
                &mut inverse,
                laps,
            );
        };
        let width = i128::from(media.duration().0);
        let start = i128::from(media.start().0);
        let lap_at = |t: Exact| {
            t.floor()
                .checked_sub(start)
                .map(|v| v.div_euclid(width))
                .ok_or(CoreError::ArithmeticOverflow)
        };
        let mut lap = lap_at(source.start)?;
        let last = lap_at(source.end)?;
        let reverse = source.start > source.end;
        loop {
            let shift = lap
                .checked_mul(width)
                .ok_or(CoreError::ArithmeticOverflow)?;
            let lo = Exact::ticks(media.start()).shift(shift)?;
            let hi = Exact::ticks(media.end()).shift(shift)?;
            if let Some(part) = source.intersect(lo, hi) {
                if step.mode == TraversalMode::Advance {
                    laps.enter_lap()?;
                }
                let mirror = clip.loop_mode == ClipLoopMode::PingPong && lap & 1 != 0;
                let fold = |t: Exact| {
                    if mirror {
                        t.reflect(start + i128::from(media.end().0))
                    } else {
                        Ok(t)
                    }
                };
                let span = part.map(|t| {
                    fold(t.shift(shift.checked_neg().ok_or(CoreError::ArithmeticOverflow)?)?)
                })?;
                let child = Step {
                    span,
                    lap: saturating_lap(lap),
                    from_exclusive_end: (part.start == hi && !mirror)
                        || (step.from_exclusive_end && part.start == source.start),
                    ..step
                };
                self.descend(edge, child, &mut |t| inverse(fold(t)?.shift(shift)?), laps)?;
            }
            if lap == last {
                break;
            }
            lap += if reverse { -1 } else { 1 };
        }
        Ok(())
    }

    fn descend(
        &mut self,
        edge: &Edge<'_, '_>,
        step: Step,
        inverse: &mut RootTime<'_>,
        laps: &mut LapBudget,
    ) -> Result<()> {
        let span = step.span.map(|t| t.mul(edge.scale))?;
        let inv = edge.scale.inverse()?;
        self.visit(
            edge.child,
            edge.parent.doc_id(),
            Step { span, ..step },
            &mut |t| inverse(t.mul(inv)?),
            laps,
        )
    }

    fn warp(
        &mut self,
        edge: &Edge<'_, '_>,
        step: Step,
        root_time: &mut RootTime<'_>,
        laps: &mut LapBudget,
    ) -> Result<()> {
        // A continuous linear key span is an affine source map. Invert it
        // as such even when the target coincides with the caller's endpoint.
        if let Some((clip, speed)) = edge.affine_warp()? {
            let linear = Edge {
                clip: &clip,
                ..*edge
            };
            return self.linear(&linear, step, speed, root_time, laps);
        }
        let local = step.span.map(|t| t.shift(-i128::from(edge.clip.start.0)))?;
        let part = TraversalPart {
            range: local.keys()?,
            lap: step.lap,
            from_exclusive_end: step.from_exclusive_end,
        };
        let map = ClipSourceMap::new(edge.parent, edge.clip)?;
        let _ = map.visit(
            part,
            step.mode,
            self.jump,
            laps,
            &mut |piece, at: &mut SourceTime<'_>, laps| {
                let span = Span::from_range(piece.range);
                let step = Step {
                    span,
                    lap: piece.lap.map_or(step.lap, saturating_lap),
                    mode: piece.mode,
                    from_exclusive_end: piece.from_exclusive_end,
                };
                let mut project = |target: Exact| {
                    let mut q = target.quantize()?;
                    if !piece.range.reverse() && Exact::real(q) != target {
                        q = q
                            .checked_add(TickReal(1))
                            .ok_or(CoreError::ArithmeticOverflow)?;
                    }
                    let estimate = at(q)?;
                    let time = if piece.mode == TraversalMode::Seek
                        || piece.range.start == piece.range.end
                    {
                        estimate
                    } else {
                        edge.canonical_crossing(q, piece.lap, estimate, part.range.reverse())?
                    };
                    root_time(Exact::real(time))
                };
                self.descend(edge, step, &mut project, laps)?;
                Ok(ControlFlow::Continue(()))
            },
        )?;
        Ok(())
    }
}

struct Edge<'a, 'doc> {
    parent: &'doc TimelineDoc,
    child: &'a Instance<'doc>,
    clip: &'doc Clip,
    scale: Exact,
}

impl Edge<'_, '_> {
    // The curve solver uses a shrinking parameter interval. Its low bits
    // otherwise depend on the playback step and earlier events. Re-invert
    // the crossing against the same knot pair every time. The first solve
    // identifies the branch when a span has several monotone pieces.
    fn canonical_crossing(
        &self,
        source: TickReal,
        lap: Option<i128>,
        estimate: TickReal,
        reverse: bool,
    ) -> Result<TickReal> {
        let ClipTimeWarp::Curve(reference) = self.clip.time_warp else {
            return Ok(estimate);
        };
        let curve = self.parent.curve_track(reference.track_id())?;
        let phase = i128::from(self.clip.warp_phase_offset.0);
        let key_time = super::events::shift_time(estimate, phase - i128::from(self.clip.start.0))?;
        let times = curve.times();
        let upper = times.partition_point(|&t| TickReal::from_tick(t) < key_time);
        if upper == 0 || upper == times.len() || TickReal::from_tick(times[upper]) == key_time {
            return Ok(estimate);
        }
        let local = |tick: Tick| {
            TickReal::from_tick(Tick(
                (i128::from(tick.0) - phase).clamp(0, i128::from(self.clip.duration.0)) as i64,
            ))
        };
        let mut range = DirectedRange {
            start: local(times[upper - 1]),
            end: local(times[upper]),
            start_closed: false,
            end_closed: true,
        };
        if reverse {
            core::mem::swap(&mut range.start, &mut range.end);
        }
        let mut target = Exact::real(source);
        if let (Some(lap), Some(media)) = (lap, self.clip.loop_range()?) {
            if self.clip.loop_mode == ClipLoopMode::PingPong && lap & 1 != 0 {
                target = target.reflect(i128::from(media.start().0) + i128::from(media.end().0))?;
            }
            target = target.shift(
                lap.checked_mul(i128::from(media.duration().0))
                    .ok_or(CoreError::ArithmeticOverflow)?,
            )?;
        }
        let target = target.quantize()?;
        let clip = Clip {
            loop_mode: ClipLoopMode::Clamp,
            ..self.clip.clone()
        };
        let mut best = None;
        let mut distance = u128::MAX;
        let _ = ClipSourceMap::new(self.parent, &clip)?.visit(
            TraversalPart {
                range,
                lap: 0,
                from_exclusive_end: false,
            },
            TraversalMode::Advance,
            JumpEventPolicy::Cross,
            &mut LapBudget::new(0),
            &mut |piece, at, _| {
                let bounds = piece.range.ascending();
                if (bounds.start..=bounds.end).contains(&target) {
                    let candidate = at(target)?;
                    let delta = candidate.0.abs_diff(estimate.0);
                    if delta < distance {
                        best = Some(candidate);
                        distance = delta;
                    }
                }
                Ok(ControlFlow::Continue(()))
            },
        )?;
        Ok(best.unwrap_or(estimate))
    }

    fn affine_warp(&self) -> Result<Option<(Clip, Exact)>> {
        let ClipTimeWarp::Curve(reference) = self.clip.time_warp else {
            return Ok(None);
        };
        let curve = self.parent.curve_track(reference.track_id())?;
        let start = self.clip.warp_phase_offset;
        let Some(end) = start.checked_add(self.clip.duration) else {
            return Ok(None);
        };
        let right = curve.times().partition_point(|&tick| tick <= start);
        if right == 0
            || right >= curve.times().len()
            || end > curve.times()[right]
            || curve.tangents()[right - 1].interpolation != crate::curve::Interpolation::Linear
            || curve
                .pre_value_by_key(curve.dense_to_key()[right])
                .is_some()
        {
            return Ok(None);
        }
        let left = right - 1;
        let values = [curve.values()[left], curve.values()[right]];
        if values
            .iter()
            .any(|&v| v.abs() > 9_007_199_254_740_992.0 || libm::trunc(v).to_bits() != v.to_bits())
        {
            return Ok(None);
        }
        let mut clip = self.clip.clone();
        let Some(origin) = clip.source_in.checked_add(Tick(values[0] as i64)) else {
            return Ok(None);
        };
        let Some(offset) = start.checked_sub(curve.times()[left]) else {
            return Ok(None);
        };
        clip.source_in = origin;
        clip.warp_phase_offset = offset;
        let speed = Exact::new(
            values[1] as i128 - values[0] as i128,
            curve.times()[right].diff_i128(curve.times()[left]),
        );
        Ok(Some((clip, speed)))
    }
}

impl CompiledSubSequencePlan<'_> {
    /// Returns crossings in unfolded root travel order, borrowing the
    /// workspace until the caller has consumed the result.
    pub fn sample_events<'w>(
        &self,
        interval: EvalInterval,
        workspace: &'w mut SubSequenceWorkspace,
    ) -> Result<&'w [NestedEventHit]> {
        workspace.hits.clear();
        workspace.events.clear();
        capacity(self.depth, workspace.limits.max_depth)?;
        let traversal = Traversal::new(interval)?;
        let mut laps = LapBudget::new(self.budgets.max_laps.min(workspace.limits.max_laps));
        let mut walker = EventWalker {
            hits: &mut workspace.hits,
            nodes: 0,
            max_nodes: self.budgets.max_nodes.min(workspace.limits.max_nodes),
            max_hits: self.budgets.max_hits.min(workspace.limits.max_hits),
            jump: interval.jump_policy,
            skip_zero: self.policy.zero_weight_events == ZeroWeightEventPolicy::SkipZeroGain,
        };
        let mut visit = |part: TraversalPart| {
            if traversal.window.is_some() && interval.mode == TraversalMode::Advance {
                laps.enter_lap()?;
            }
            if part.range.is_empty() {
                return Ok(());
            }
            let step = Step {
                span: Span::from_range(part.range),
                lap: part.lap,
                mode: interval.mode,
                from_exclusive_end: part.from_exclusive_end,
            };
            walker.visit(
                &self.root,
                self.root.doc.doc_id(),
                step,
                &mut |t| t.shift(traversal.lap_offset(part.lap)).map(Some),
                &mut laps,
            )
        };
        if interval.mode == TraversalMode::Seek {
            visit(traversal.seek_part())?;
        } else {
            traversal.parts().try_for_each(visit)?;
        }
        workspace.hits.sort_unstable_by(|a, b| {
            let cmp = a.time.cmp(&b.time);
            let order = if traversal.reverse {
                cmp.reverse()
            } else {
                cmp
            };
            order.then_with(|| (a.instance, a.track, a.key).cmp(&(b.instance, b.track, b.key)))
        });
        for crossing in &workspace.hits {
            let mut hit = crossing.hit;
            hit.event.timeline_time = crossing.time.quantize()?;
            workspace.events.push(hit);
        }
        Ok(&workspace.events)
    }
}

pub fn sample_subsequence_events(
    root: &TimelineDoc,
    resolver: &impl SubSequenceResolver,
    tracks: &[TrackId],
    interval: EvalInterval,
    config: SubSequenceConfig,
    out: &mut Vec<SubSequenceEventHit>,
) -> Result<()> {
    out.clear();
    let budgets = SubSequenceBudgets::compatibility(config, 0);
    let plan = CompiledSubSequencePlan::compile(
        root,
        resolver,
        tracks,
        &[],
        EvalPolicy::playback(),
        budgets,
    )?;
    out.extend_from_slice(plan.sample_events(interval, &mut plan.workspace()?)?);
    Ok(())
}

/// Forward parent-to-child time mapping result, retaining loop lap and ping-pong direction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MappedChildTime {
    pub child_time: TickReal,
    pub lap: i128,
    pub reversed_cycle: bool,
}

/// Inverse child-to-parent time mapping outcome for sub-sequence navigation and playhead sync.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParentTimeMap {
    /// Unique parent timestamp inside the clip's timeline range.
    Unique(TickReal),
    /// Multiple branches matched (e.g. non-monotonic warp or looped clip); chose nearest anchor.
    NearestBranch(TickReal),
    /// Clip is frozen (`Linear(0.0)` or constant curve); kept the anchor timestamp.
    Frozen { anchor: TickReal },
    /// Inverse exists only outside the clip's active `[start, end]` range.
    OutOfBounds(TickReal),
}

impl ParentTimeMap {
    pub const fn time(self) -> TickReal {
        match self {
            Self::Unique(t)
            | Self::NearestBranch(t)
            | Self::Frozen { anchor: t }
            | Self::OutOfBounds(t) => t,
        }
    }
}

fn scale_timebase(from: &TimelineDoc, to: &TimelineDoc, time: TickReal) -> Option<TickReal> {
    scale_timebase_q64_64(
        from.timebase().ticks_per_second,
        to.timebase().ticks_per_second,
        time,
    )
    .ok()
}

/// Maps a parent timeline timestamp into child source time for linear-warp clips without
/// requiring a document reference. Returns `None` for `ClipTimeWarp::Curve` clips (use
/// [`map_parent_to_child_with_doc`]) or arithmetic overflow.
pub fn map_parent_to_child(clip: &Clip, parent_time: TickReal) -> Option<TickReal> {
    if matches!(clip.time_warp, ClipTimeWarp::Curve(_)) {
        return None;
    }
    map_parent_to_child_core(clip, None, parent_time).map(|m| m.child_time)
}

/// Maps a parent timeline timestamp into child time, resolving `ClipTimeWarp::Curve` tracks
/// from `parent_doc` and scaling timebases when `child_doc` is supplied.
pub fn map_parent_to_child_with_doc(
    parent_doc: &TimelineDoc,
    child_doc: Option<&TimelineDoc>,
    clip: &Clip,
    parent_time: TickReal,
) -> Option<TickReal> {
    map_parent_to_child_detailed(parent_doc, child_doc, clip, parent_time).map(|m| m.child_time)
}

/// Detailed parent-to-child time mapping returning child time, signed loop lap, and
/// ping-pong reversal state.
pub fn map_parent_to_child_detailed(
    parent_doc: &TimelineDoc,
    child_doc: Option<&TimelineDoc>,
    clip: &Clip,
    parent_time: TickReal,
) -> Option<MappedChildTime> {
    let warp = match clip.time_warp {
        ClipTimeWarp::Linear(_) => None,
        ClipTimeWarp::Curve(reference) => Some(parent_doc.curve_track(reference.track_id()).ok()?),
    };
    let mut mapped = map_parent_to_child_core(clip, warp, parent_time)?;
    if let Some(child) = child_doc {
        mapped.child_time = scale_timebase(parent_doc, child, mapped.child_time)?;
    }
    Some(mapped)
}

fn map_parent_to_child_core(
    clip: &Clip,
    warp: Option<&CurveTrack>,
    parent_time: TickReal,
) -> Option<MappedChildTime> {
    let local_time = parent_time.checked_sub(TickReal::from_tick(clip.start))?;
    let unfolded = clip.source_tick_at(local_time, warp).ok()?;
    if let Some(media) = clip.loop_range().ok()? {
        let sample = fold_media_tick(unfolded, media.start(), media.end(), clip.loop_mode).ok()?;
        Some(MappedChildTime {
            child_time: sample.folded,
            lap: sample.lap,
            reversed_cycle: sample.reversed,
        })
    } else {
        Some(MappedChildTime {
            child_time: unfolded,
            lap: 0,
            reversed_cycle: false,
        })
    }
}

fn in_media_domain(source: Exact, media: TickRange, mode: ClipLoopMode) -> bool {
    let lo = Exact::ticks(media.start());
    let hi = Exact::ticks(media.end());
    match mode {
        ClipLoopMode::Loop => source >= lo && source < hi,
        ClipLoopMode::PingPong | ClipLoopMode::Clamp => source >= lo && source <= hi,
    }
}

fn unfold_for_lap(
    source: Exact,
    media: TickRange,
    mode: ClipLoopMode,
    lap: i128,
    reversed: bool,
) -> Option<Exact> {
    let width = i128::from(media.duration().0);
    let shift = lap.checked_mul(width)?;
    let base = if mode == ClipLoopMode::PingPong && reversed {
        source
            .reflect(i128::from(media.start().0) + i128::from(media.end().0))
            .ok()?
    } else {
        source
    };
    base.shift(shift).ok()
}

fn invert_linear_exact(clip: &Clip, speed: Exact, unfolded: Exact) -> Option<TickReal> {
    let offset = i128::from(clip.warp_phase_offset.0) - i128::from(clip.start.0);
    let origin = i128::from(clip.source_in.0);
    let inv = speed.inverse().ok()?;
    unfolded
        .shift(-origin)
        .ok()?
        .mul(inv)
        .ok()?
        .shift(-offset)
        .ok()?
        .quantize()
        .ok()
}

/// Maps a child-local timestamp back into parent timeline time for linear-warp clips.
/// Returns `None` for `ClipTimeWarp::Curve` clips (use [`map_child_to_parent_with_doc`])
/// or non-invertible frozen clips whose constant source tick differs from `child_time`.
pub fn map_child_to_parent(clip: &Clip, child_time: TickReal) -> Option<TickReal> {
    let ClipTimeWarp::Linear(speed) = clip.time_warp else {
        return None;
    };
    if speed == 0.0 {
        let constant = clip.source_tick_at(TickReal::ZERO, None).ok()?;
        return (child_time == constant).then_some(TickReal::from_tick(clip.start));
    }
    let mapped = map_child_to_parent_linear(clip, speed, Exact::real(child_time), None, None)?;
    Some(mapped.time())
}

/// Maps a child timestamp back into parent timeline time, supporting both linear and
/// curve-warped clips, loop/ping-pong laps, and differing parent/child timebases.
pub fn map_child_to_parent_with_doc(
    parent_doc: &TimelineDoc,
    child_doc: Option<&TimelineDoc>,
    clip: &Clip,
    child_time: TickReal,
    anchor_parent: Option<TickReal>,
) -> Option<TickReal> {
    map_child_to_parent_detailed(parent_doc, child_doc, clip, child_time, None, anchor_parent)
        .map(ParentTimeMap::time)
}

/// Detailed child-to-parent time mapping supporting pinned loop laps, curve-warp inversion
/// across monotone segments, and mixed parent/child timebases.
pub fn map_child_to_parent_detailed(
    parent_doc: &TimelineDoc,
    child_doc: Option<&TimelineDoc>,
    clip: &Clip,
    child_time: TickReal,
    pinned_lap: Option<(i128, bool)>,
    anchor_parent: Option<TickReal>,
) -> Option<ParentTimeMap> {
    let source_exact = if let Some(child) = child_doc {
        if parent_doc.timebase().ticks_per_second == child.timebase().ticks_per_second {
            Exact::real(child_time)
        } else {
            let ratio = Exact::new(
                i128::from(parent_doc.timebase().ticks_per_second),
                i128::from(child.timebase().ticks_per_second),
            );
            Exact::real(child_time).mul(ratio).ok()?
        }
    } else {
        Exact::real(child_time)
    };
    let anchor = anchor_parent.unwrap_or_else(|| TickReal::from_tick(clip.start));
    match clip.time_warp {
        ClipTimeWarp::Linear(speed) => {
            if speed == 0.0 {
                return Some(ParentTimeMap::Frozen { anchor });
            }
            map_child_to_parent_linear(clip, speed, source_exact, pinned_lap, Some(anchor))
        }
        ClipTimeWarp::Curve(reference) => {
            let curve = parent_doc.curve_track(reference.track_id()).ok()?;
            map_child_to_parent_curve(clip, curve, source_exact, pinned_lap, anchor)
        }
    }
}

fn map_child_to_parent_linear(
    clip: &Clip,
    speed: f64,
    source_exact: Exact,
    pinned_lap: Option<(i128, bool)>,
    anchor: Option<TickReal>,
) -> Option<ParentTimeMap> {
    let clip_range = clip.range().ok()?;
    let clip_start = TickReal::from_tick(clip_range.start());
    let clip_end = TickReal::from_tick(clip_range.end());
    let speed_exact = Exact::speed(speed).ok()?;
    let media = clip.loop_range().ok()?;
    let Some(media) = media else {
        let parent = invert_linear_exact(clip, speed_exact, source_exact)?;
        return Some(if parent >= clip_start && parent <= clip_end {
            ParentTimeMap::Unique(parent)
        } else {
            ParentTimeMap::OutOfBounds(parent)
        });
    };
    if !in_media_domain(source_exact, media, clip.loop_mode) {
        return None;
    }

    if let Some((lap, reversed)) = pinned_lap {
        let unfolded = unfold_for_lap(source_exact, media, clip.loop_mode, lap, reversed)?;
        let parent = invert_linear_exact(clip, speed_exact, unfolded)?;
        return Some(if parent >= clip_start && parent <= clip_end {
            ParentTimeMap::Unique(parent)
        } else {
            ParentTimeMap::OutOfBounds(parent)
        });
    }

    // Enumerate laps intersecting the clip's unfolded source span.
    let s0 = clip.source_tick_at(TickReal::ZERO, None).ok()?;
    let s1 = clip
        .source_tick_at(TickReal::from_tick(clip.duration), None)
        .ok()?;
    let (u_lo, u_hi) = (s0.min(s1), s0.max(s1));
    let width = i128::from(media.duration().0);
    let media_start = i128::from(media.start().0);
    let lap_lo = u_lo.floor_tick().diff_i128(media.start()).div_euclid(width);
    let lap_hi = u_hi.floor_tick().diff_i128(media.start()).div_euclid(width);
    let ref_anchor = anchor.unwrap_or_else(|| TickReal(clip_start.0.midpoint(clip_end.0)));
    // Clamp candidate lap inspection around the anchor's lap so astronomically long loops stay O(1).
    let anchor_local = ref_anchor
        .clamp(clip_start, clip_end)
        .checked_sub(clip_start)
        .unwrap_or(TickReal::ZERO);
    let anchor_unfolded = clip.source_tick_at(anchor_local, None).ok()?;
    let anchor_lap = (i128::from(anchor_unfolded.floor_tick().0) - media_start).div_euclid(width);
    let search_lo = lap_lo.max(anchor_lap.saturating_sub(4));
    let search_hi = lap_hi.min(anchor_lap.saturating_add(4));

    let mut unique_in_bounds: Option<TickReal> = None;
    let mut multiple_in_bounds = false;
    let mut best_in_bounds: Option<(u128, TickReal)> = None;
    let mut best_any: Option<(u128, TickReal)> = None;
    let mut skipped_candidate = false;

    for lap in search_lo..=search_hi {
        let reversed = clip.loop_mode == ClipLoopMode::PingPong && (lap & 1) != 0;
        let Some(unfolded) = unfold_for_lap(source_exact, media, clip.loop_mode, lap, reversed)
        else {
            skipped_candidate = true;
            continue;
        };
        let Some(parent) = invert_linear_exact(clip, speed_exact, unfolded) else {
            skipped_candidate = true;
            continue;
        };
        let dist = parent.0.abs_diff(ref_anchor.0);
        if parent >= clip_start && parent <= clip_end {
            match unique_in_bounds {
                None => unique_in_bounds = Some(parent),
                Some(prev) if prev != parent => multiple_in_bounds = true,
                Some(_) => {}
            }
            if best_in_bounds.is_none_or(|(best_d, _)| dist < best_d) {
                best_in_bounds = Some((dist, parent));
            }
        }
        if best_any.is_none_or(|(best_d, _)| dist < best_d) {
            best_any = Some((dist, parent));
        }
    }

    if let Some((_, best)) = best_in_bounds {
        let searched_all_laps = search_lo == lap_lo && search_hi == lap_hi && !skipped_candidate;
        Some(if !multiple_in_bounds && searched_all_laps {
            ParentTimeMap::Unique(best)
        } else {
            ParentTimeMap::NearestBranch(best)
        })
    } else if let Some((_, fallback)) = best_any {
        Some(ParentTimeMap::OutOfBounds(fallback))
    } else {
        let unfolded = unfold_for_lap(source_exact, media, clip.loop_mode, 0, false)?;
        let parent = invert_linear_exact(clip, speed_exact, unfolded)?;
        Some(ParentTimeMap::OutOfBounds(parent))
    }
}

fn collect_monotone_breakpoints(clip: &Clip, curve: &CurveTrack) -> Vec<TickReal> {
    let dur = TickReal::from_tick(clip.duration);
    let mut pts = Vec::new();
    pts.push(TickReal::ZERO);
    pts.push(dur);

    let phase = i128::from(clip.warp_phase_offset.0);
    let phase_end = phase + i128::from(clip.duration.0);
    let samples = curve.samples();
    let times = samples.times();

    for i in 0..times.len() {
        let t_i = i128::from(times[i].0);
        if t_i > phase && t_i < phase_end {
            pts.push(TickReal::from_tick(Tick((t_i - phase) as i64)));
        }
        if i + 1 >= times.len() {
            break;
        }
        let t_next = i128::from(times[i + 1].0);
        if t_next <= phase || t_i >= phase_end {
            continue;
        }
        let (turns, count) = super::events::span_turning_times(samples, i);
        for &t in &turns[..count] {
            if let Ok(local_tr) = super::events::shift_time(t, -phase)
                && local_tr > TickReal::ZERO
                && local_tr < dur
            {
                pts.push(local_tr);
            }
        }
    }
    pts.sort_unstable();
    pts.dedup();
    pts
}

fn left_limit_source_tick_at(clip: &Clip, curve: &CurveTrack, u: TickReal) -> Option<TickReal> {
    let phase = TickReal::from_tick(clip.warp_phase_offset);
    let pos = phase.checked_add(u)?;
    if (pos.raw_q64_64() as u64) == 0 {
        let tick = pos.floor_tick();
        if let Ok(idx) = curve.times().binary_search(&tick) {
            let offset = if idx == 0 {
                if curve.times().len() <= 1 {
                    curve.values()[0]
                } else {
                    curve
                        .pre_value_by_key(curve.dense_to_key()[0])
                        .unwrap_or(curve.values()[0])
                }
            } else if curve.tangents()[idx - 1].interpolation
                == crate::curve::Interpolation::Constant
            {
                curve.values()[idx - 1]
            } else {
                curve
                    .pre_value_by_key(curve.dense_to_key()[idx])
                    .unwrap_or(curve.values()[idx])
            };
            let origin = TickReal::from_tick(clip.source_in);
            let off_tr = TickReal::try_from_f64(offset).ok()?;
            return origin.checked_add(off_tr);
        }
    }
    clip.source_tick_at(u, Some(curve)).ok()
}

fn map_child_to_parent_curve(
    clip: &Clip,
    curve: &CurveTrack,
    source_exact: Exact,
    pinned_lap: Option<(i128, bool)>,
    anchor: TickReal,
) -> Option<ParentTimeMap> {
    const MAX_INVERSE_RESIDUAL_Q64_64: u128 = 1u128 << TickReal::FRAC_BITS;

    let clip_range = clip.range().ok()?;
    let clip_start = TickReal::from_tick(clip_range.start());
    let clip_end = TickReal::from_tick(clip_range.end());
    let dur = TickReal::from_tick(clip.duration);
    let breakpoints = collect_monotone_breakpoints(clip, curve);

    // Build target unfolded source values to solve against.
    let mut targets = Vec::new();
    let mut window_truncated = false;
    if let Some(media) = clip.loop_range().ok()? {
        if !in_media_domain(source_exact, media, clip.loop_mode) {
            return None;
        }
        if let Some((lap, reversed)) = pinned_lap {
            let unfolded = unfold_for_lap(source_exact, media, clip.loop_mode, lap, reversed)?;
            targets.push(unfolded.quantize().ok()?);
        } else {
            let start = clip.warp_phase_offset;
            let end = start.checked_add(clip.duration)?;
            let bounds = curve.samples().held_range_bounds(
                start.into(),
                end.into(),
                curve.default_value(),
            )?;
            let origin = i128::from(clip.source_in.0);
            let min_s = origin.saturating_add(libm::floor(bounds.min_v) as i128);
            let max_s = origin.saturating_add(libm::ceil(bounds.max_v) as i128);
            let width = i128::from(media.duration().0);
            let m0 = i128::from(media.start().0);
            let lap_lo = (min_s - m0).div_euclid(width);
            let lap_hi = (max_s - m0).div_euclid(width);

            // Center the 33-lap search window around the anchor's unfolded lap.
            let anchor_local = anchor
                .clamp(clip_start, clip_end)
                .checked_sub(clip_start)
                .unwrap_or(TickReal::ZERO);
            let anchor_unfolded = clip.source_tick_at(anchor_local, Some(curve)).ok()?;
            let anchor_lap = (i128::from(anchor_unfolded.floor_tick().0) - m0).div_euclid(width);
            let (search_lo, search_hi) = if lap_hi.saturating_sub(lap_lo) <= 32 {
                (lap_lo, lap_hi)
            } else {
                window_truncated = true;
                let center = anchor_lap.clamp(lap_lo, lap_hi);
                let mut lo = center.saturating_sub(16);
                let mut hi = lo.saturating_add(32);
                if lo < lap_lo {
                    lo = lap_lo;
                    hi = lap_lo.saturating_add(32).min(lap_hi);
                } else if hi > lap_hi {
                    hi = lap_hi;
                    lo = lap_hi.saturating_sub(32).max(lap_lo);
                }
                (lo, hi)
            };
            for lap in search_lo..=search_hi {
                let reversed = clip.loop_mode == ClipLoopMode::PingPong && (lap & 1) != 0;
                if let Some(unfolded) =
                    unfold_for_lap(source_exact, media, clip.loop_mode, lap, reversed)
                    && let Ok(q) = unfolded.quantize()
                {
                    targets.push(q);
                } else {
                    window_truncated = true;
                }
            }
        }
    } else {
        targets.push(source_exact.quantize().ok()?);
    }

    let mut matches: Vec<TickReal> = Vec::new();
    let mut all_constant = true;
    let mut closest_endpoint: Option<(u128, TickReal)> = None;

    for target in &targets {
        for pair in breakpoints.windows(2) {
            let (u_a, u_b) = (pair[0], pair[1]);
            let va = clip.source_tick_at(u_a, Some(curve)).ok()?;
            let vb_left = left_limit_source_tick_at(clip, curve, u_b)?;
            let vb_right = clip.source_tick_at(u_b, Some(curve)).ok()?;
            let has_right_jump = vb_right != vb_left;
            if has_right_jump {
                all_constant = false;
            }
            let u_b_in = if has_right_jump {
                TickReal(u_b.0 - 1)
            } else {
                u_b
            };
            for (u_end, v_end) in [(u_a, va), (u_b_in, vb_left)] {
                let err = v_end.0.abs_diff(target.0);
                let parent_end = clip_start.checked_add(u_end)?;
                if closest_endpoint.is_none_or(|(e, _)| err < e) {
                    closest_endpoint = Some((err, parent_end));
                }
            }
            if u_b == dur && has_right_jump {
                let err = vb_right.0.abs_diff(target.0);
                let parent_end = clip_start.checked_add(dur)?;
                if closest_endpoint.is_none_or(|(e, _)| err < e) {
                    closest_endpoint = Some((err, parent_end));
                }
                if *target == vb_right {
                    matches.push(parent_end);
                }
            }
            if va == vb_left {
                if *target == va {
                    let parent_a = clip_start.checked_add(u_a)?;
                    let parent_b = clip_start.checked_add(u_b_in)?;
                    matches.push(anchor.clamp(parent_a, parent_b));
                }
                continue;
            }
            all_constant = false;
            let (v_lo, v_hi) = if va <= vb_left {
                (va, vb_left)
            } else {
                (vb_left, va)
            };
            if *target < v_lo || *target > v_hi {
                continue;
            }
            let ascending = va < vb_left;
            let mut lo = u_a.0;
            let mut hi = u_b_in.0;
            for _ in 0..96 {
                if hi - lo <= 1 {
                    break;
                }
                let mid = lo.midpoint(hi);
                let vm = clip.source_tick_at(TickReal(mid), Some(curve)).ok()?;
                if vm == *target {
                    lo = mid;
                    hi = mid;
                    break;
                }
                let go_right = if ascending {
                    vm < *target
                } else {
                    vm > *target
                };
                if go_right {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            let v_lo_f = clip.source_tick_at(TickReal(lo), Some(curve)).ok()?;
            let v_hi_f = clip.source_tick_at(TickReal(hi), Some(curve)).ok()?;
            let err_lo = v_lo_f.0.abs_diff(target.0);
            let err_hi = v_hi_f.0.abs_diff(target.0);
            let (best_u, best_err) = if err_lo <= err_hi {
                (TickReal(lo), err_lo)
            } else {
                (TickReal(hi), err_hi)
            };
            if best_err <= MAX_INVERSE_RESIDUAL_Q64_64 {
                matches.push(clip_start.checked_add(best_u)?);
            }
        }
    }

    if all_constant {
        return Some(ParentTimeMap::Frozen { anchor });
    }
    matches.sort_unstable();
    matches.dedup();
    if matches.is_empty() {
        let (_, closest) = closest_endpoint?;
        return Some(ParentTimeMap::OutOfBounds(closest));
    }
    if matches.len() == 1 && !window_truncated {
        return Some(ParentTimeMap::Unique(matches[0]));
    }
    let best = matches
        .into_iter()
        .min_by_key(|candidate| candidate.0.abs_diff(anchor.0))?;
    Some(ParentTimeMap::NearestBranch(best))
}

/// Computes the active child-local `[start, end)` window corresponding to `clip.range()`
/// (used for `TimelineSession::context_range` dimmed outer curtains when drilled into a
/// sub-sequence).
pub fn compute_child_active_range(doc: &TimelineDoc, clip: &Clip) -> Option<TickRange> {
    compute_child_active_range_for_child(doc, None, clip)
}

/// Computes the active child-local `[start, end)` window corresponding to `clip.range()`,
/// scaling into `child_doc`'s timebase when provided.
pub fn compute_child_active_range_for_child(
    parent_doc: &TimelineDoc,
    child_doc: Option<&TimelineDoc>,
    clip: &Clip,
) -> Option<TickRange> {
    clip.range().ok()?;
    let warp = match clip.time_warp {
        ClipTimeWarp::Linear(_) => None,
        ClipTimeWarp::Curve(reference) => Some(parent_doc.curve_track(reference.track_id()).ok()?),
    };
    let (u_lo, u_hi) = match clip.time_warp {
        ClipTimeWarp::Linear(_) => {
            let a = clip.source_tick_at(TickReal::ZERO, None).ok()?;
            let b = clip
                .source_tick_at(TickReal::from_tick(clip.duration), None)
                .ok()?;
            (a.min(b), a.max(b))
        }
        ClipTimeWarp::Curve(_) => {
            let curve = warp?;
            let start = clip.warp_phase_offset;
            let end = start.checked_add(clip.duration)?;
            let bounds = curve.samples().held_range_bounds(
                start.into(),
                end.into(),
                curve.default_value(),
            )?;
            let origin = TickReal::from_tick(clip.source_in);
            let min_off = TickReal::try_from_f64(bounds.min_v).ok()?;
            let max_off = TickReal::try_from_f64(bounds.max_v).ok()?;
            let lo = origin.checked_add(min_off)?;
            let hi = origin.checked_add(max_off)?;
            (lo.min(hi), lo.max(hi))
        }
    };

    let (src_lo, src_hi) = if let Some(media) = clip.loop_range().ok()? {
        let span_width = u_hi.raw_q64_64().abs_diff(u_lo.raw_q64_64());
        let media_width = (media.duration().0 as u128) << TickReal::FRAC_BITS;
        if clip.loop_mode == ClipLoopMode::PingPong {
            if span_width >= media_width.saturating_mul(2) {
                (
                    TickReal::from_tick(media.start()),
                    TickReal::from_tick(media.end()),
                )
            } else {
                let f_lo =
                    fold_media_tick(u_lo, media.start(), media.end(), ClipLoopMode::PingPong)
                        .ok()?;
                let f_hi =
                    fold_media_tick(u_hi, media.start(), media.end(), ClipLoopMode::PingPong)
                        .ok()?;
                let lap_diff = f_hi.lap.abs_diff(f_lo.lap);
                if lap_diff == 0 {
                    (f_lo.folded.min(f_hi.folded), f_lo.folded.max(f_hi.folded))
                } else if lap_diff == 1 {
                    // Crossing a single PingPong reflection boundary (even when span_width >= media_width
                    // and < 2 * media_width) only touches that single turn extremum, never the opposite end.
                    if (f_lo.lap & 1) == 0 {
                        (
                            f_lo.folded.min(f_hi.folded),
                            TickReal::from_tick(media.end()),
                        )
                    } else {
                        (
                            TickReal::from_tick(media.start()),
                            f_lo.folded.max(f_hi.folded),
                        )
                    }
                } else {
                    (
                        TickReal::from_tick(media.start()),
                        TickReal::from_tick(media.end()),
                    )
                }
            }
        } else if span_width >= media_width {
            (
                TickReal::from_tick(media.start()),
                TickReal::from_tick(media.end()),
            )
        } else {
            let f_lo = fold_media_tick(u_lo, media.start(), media.end(), clip.loop_mode).ok()?;
            let f_hi = fold_media_tick(u_hi, media.start(), media.end(), clip.loop_mode).ok()?;
            if f_lo.lap == f_hi.lap {
                (f_lo.folded.min(f_hi.folded), f_lo.folded.max(f_hi.folded))
            } else {
                (
                    TickReal::from_tick(media.start()),
                    TickReal::from_tick(media.end()),
                )
            }
        }
    } else {
        (u_lo, u_hi)
    };

    let (final_lo, final_hi) = if let Some(child) = child_doc {
        (
            scale_timebase(parent_doc, child, src_lo)?,
            scale_timebase(parent_doc, child, src_hi)?,
        )
    } else {
        (src_lo, src_hi)
    };

    let start_tick = final_lo.floor_tick();
    let end_tick = if (final_hi.raw_q64_64() as u64) == 0 {
        final_hi.floor_tick()
    } else {
        final_hi.floor_tick().checked_add(Tick(1))?
    };
    let duration = end_tick.checked_sub(start_tick)?;
    TickRange::try_new(start_tick, duration).ok()
}

#[test]
fn exact_speed_rejects_non_finite_and_subnormal_inputs() {
    for speed in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::from_bits(1),
        -f64::from_bits(1),
    ] {
        assert!(matches!(
            Exact::speed(speed),
            Err(CoreError::NonFiniteOrOutOfDomain(_))
        ));
    }
    assert_eq!(Exact::speed(-0.0).unwrap().n, 0);
}

#[cfg(test)]
mod mapping_tests {
    use super::*;
    use crate::curve::{Interpolation, KeyTangent};
    use crate::id::{PayloadId, ScalarCurveRef};
    use crate::model::{ClipTrack, CurveKey, CurveTrack};
    use crate::time::{FrameRate, Timebase};

    fn tr(start: i64, end: i64) -> TickRange {
        TickRange::try_new(Tick(start), Tick(end - start)).unwrap()
    }

    #[test]
    fn bidirectional_linear_and_loop_mapping_roundtrips_with_mixed_timebases() {
        let mut parent = TimelineDoc::new(DocId(1));
        let mut child = TimelineDoc::new(DocId(2));
        let tempo_map = crate::time::TempoMap::try_new(
            48_000,
            crate::time::TempoMap::default().points().to_vec(),
        )
        .unwrap();
        child
            .set_timebase(Timebase {
                ticks_per_second: 48_000,
                frame_rate: FrameRate::FPS_24,
                tempo_map,
                ..Timebase::default()
            })
            .unwrap();

        let mut c = Clip::new(
            tr(1_000, 3_000),
            Tick(500),
            FrameRate::default(),
            PayloadId(1),
        )
        .unwrap();
        c.time_warp = ClipTimeWarp::Linear(2.0);

        // Same-timebase helpers without doc
        let p_mid = TickReal::from_tick(Tick(1_500));
        let mapped = map_parent_to_child(&c, p_mid).unwrap();
        assert_eq!(mapped, TickReal::from_tick(Tick(1_500))); // 500 + (1500 - 1000) * 2
        assert_eq!(map_child_to_parent(&c, mapped), Some(p_mid));

        // Reverse linear
        let mut rev = c.clone();
        rev.time_warp = ClipTimeWarp::Linear(-0.5);
        rev.source_in = Tick(2_000);
        let mapped_rev = map_parent_to_child(&rev, TickReal::from_tick(Tick(1_400))).unwrap();
        assert_eq!(mapped_rev, TickReal::from_tick(Tick(1_800)));
        assert_eq!(
            map_child_to_parent(&rev, mapped_rev),
            Some(TickReal::from_tick(Tick(1_400)))
        );

        // Mixed timebase (705.6 MHz -> 48 kHz) + PingPong loop
        let track = parent
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let sec = parent.timebase().ticks_per_second;
        let mut pp =
            Clip::new(tr(0, 3 * sec), Tick(0), FrameRate::default(), PayloadId(2)).unwrap();
        pp.available_range = Some(tr(0, sec));
        pp.loop_mode = ClipLoopMode::PingPong;
        let clip_id = parent.add_clip(track, pp).unwrap();
        let clip_ref = parent.clip(clip_id).unwrap();

        // At 1.25s in parent -> lap 1 (reversed!) -> 0.75s in child = 36_000 ticks at 48 kHz.
        let p_time = TickReal::from_tick(Tick(sec + sec / 4));
        let detailed =
            map_parent_to_child_detailed(&parent, Some(&child), clip_ref, p_time).unwrap();
        assert_eq!(detailed.lap, 1);
        assert!(detailed.reversed_cycle);
        assert_eq!(detailed.child_time, TickReal::from_tick(Tick(36_000)));

        let inv = map_child_to_parent_detailed(
            &parent,
            Some(&child),
            clip_ref,
            detailed.child_time,
            Some((detailed.lap, detailed.reversed_cycle)),
            Some(p_time),
        )
        .unwrap();
        assert_eq!(inv, ParentTimeMap::Unique(p_time));

        // Active child range scaled into 48 kHz is [0, 48_000).
        let active = compute_child_active_range_for_child(&parent, Some(&child), clip_ref).unwrap();
        assert_eq!(active, tr(0, 48_000));
    }

    #[test]
    fn curve_warp_inverse_binary_search_and_active_range_capture_bezier_extrema() {
        let mut doc = TimelineDoc::new(DocId(10));
        let mut curve = CurveTrack::default();
        // Quadratic hump: f(0) = 0, peak at t = 50 -> > 50, f(100) = 100 (monotone) & non-monotone test.
        curve
            .insert_key(CurveKey::new(
                Tick(0),
                0.0,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    out_dt: 30.0,
                    out_dv: 120.0,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
        curve
            .insert_key(CurveKey::new(
                Tick(100),
                50.0,
                KeyTangent {
                    in_dt: -30.0,
                    in_dv: 50.0,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
        let warp = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
        let track = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let mut c = Clip::new(tr(200, 300), Tick(10), FrameRate::default(), PayloadId(7)).unwrap();
        c.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
        let id = doc.add_clip(track, c).unwrap();
        let clip_ref = doc.clip(id).unwrap();

        // Active range must exceed endpoints (10..60) because the Bezier humps above 50!
        let active = compute_child_active_range(&doc, clip_ref).unwrap();
        assert_eq!(active.start(), Tick(10));
        assert!(active.end() > Tick(65));

        // Forward then inverse on an ascending point near t = 220 with anchor = 220 picks the left branch!
        let p_left = TickReal::from_tick(Tick(220));
        let child_t = map_parent_to_child_with_doc(&doc, None, clip_ref, p_left).unwrap();
        let inv = map_child_to_parent_detailed(&doc, None, clip_ref, child_t, None, Some(p_left))
            .unwrap();
        assert!(inv.time().0.abs_diff(p_left.0) <= (1_u128 << 50));
    }

    #[test]
    fn curve_warp_inverse_handles_media_domain_high_laps_jumps_relative_bezier_and_pingpong_range()
    {
        // 1. Out-of-media child_time on looped curve clip returns None (never falsely parent = 15).
        let mut doc = TimelineDoc::new(DocId(11));
        let mut lin = CurveTrack::default();
        lin.insert_key(CurveKey::new(
            Tick(0),
            0.0,
            KeyTangent {
                interpolation: Interpolation::Linear,
                ..KeyTangent::default()
            },
        ))
        .unwrap();
        lin.insert_key(CurveKey::new(Tick(1_000), 1_000.0, KeyTangent::default()))
            .unwrap();
        let warp = doc.add_track(None, TrackKind::Curve(lin)).unwrap();
        let track = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let mut looped =
            Clip::new(tr(0, 1_000), Tick(0), FrameRate::default(), PayloadId(1)).unwrap();
        looped.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
        looped.available_range = Some(tr(0, 10));
        looped.loop_mode = ClipLoopMode::Loop;
        let looped_id = doc.add_clip(track, looped).unwrap();
        let looped_ref = doc.clip(looped_id).unwrap();

        assert_eq!(
            map_child_to_parent_detailed(
                &doc,
                None,
                looped_ref,
                TickReal::from_tick(Tick(15)),
                None,
                Some(TickReal::from_tick(Tick(15))),
            ),
            None
        );

        // 2. >32-lap looped clip (100 laps) inverts around anchor's lap (lap 60 -> parent ~604).
        let anchor_lap60 = TickReal::from_tick(Tick(604));
        let inv60 = map_child_to_parent_detailed(
            &doc,
            None,
            looped_ref,
            TickReal::from_tick(Tick(4)),
            None,
            Some(anchor_lap60),
        )
        .unwrap();
        assert!(matches!(inv60, ParentTimeMap::NearestBranch(_)));
        assert!(inv60.time().0.abs_diff(anchor_lap60.0) <= (1_u128 << 40));

        // 3. Constant span & pre_value jump: unreachable jump value returns OutOfBounds, not Unique!
        let mut jump_curve = CurveTrack::default();
        jump_curve
            .insert_key(CurveKey::new(
                Tick(0),
                0.0,
                KeyTangent {
                    interpolation: Interpolation::Constant,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
        let mut k1 = CurveKey::new(
            Tick(100),
            80.0,
            KeyTangent {
                interpolation: Interpolation::Linear,
                ..KeyTangent::default()
            },
        );
        k1.pre_value = Some(20.0);
        jump_curve.insert_key(k1).unwrap();
        jump_curve
            .insert_key(CurveKey::new(Tick(200), 100.0, KeyTangent::default()))
            .unwrap();
        let jump_warp = doc.add_track(None, TrackKind::Curve(jump_curve)).unwrap();
        let mut jc = Clip::new(tr(0, 200), Tick(0), FrameRate::default(), PayloadId(2)).unwrap();
        jc.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(jump_warp));
        let jc_track = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let jc_id = doc.add_clip(jc_track, jc).unwrap();
        let jc_ref = doc.clip(jc_id).unwrap();

        let unreachable = map_child_to_parent_detailed(
            &doc,
            None,
            jc_ref,
            TickReal::from_tick(Tick(50)),
            None,
            Some(TickReal::from_tick(Tick(100))),
        )
        .unwrap();
        assert!(matches!(unreachable, ParentTimeMap::OutOfBounds(_)));

        // Linear span into dual-valued pre_value (0 -> -20, jump to +80): -10 is Unique(50), 50 is OutOfBounds.
        let mut dual_curve = CurveTrack::default();
        dual_curve
            .insert_key(CurveKey::new(
                Tick(0),
                0.0,
                KeyTangent {
                    interpolation: Interpolation::Linear,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
        let mut dk1 = CurveKey::new(
            Tick(100),
            80.0,
            KeyTangent {
                interpolation: Interpolation::Linear,
                ..KeyTangent::default()
            },
        );
        dk1.pre_value = Some(-20.0);
        dual_curve.insert_key(dk1).unwrap();
        dual_curve
            .insert_key(CurveKey::new(Tick(200), 100.0, KeyTangent::default()))
            .unwrap();
        let dual_warp = doc.add_track(None, TrackKind::Curve(dual_curve)).unwrap();
        let mut dc = Clip::new(tr(0, 200), Tick(0), FrameRate::default(), PayloadId(6)).unwrap();
        dc.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(dual_warp));
        let dc_track = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let dc_id = doc.add_clip(dc_track, dc).unwrap();
        let dc_ref = doc.clip(dc_id).unwrap();
        let hit_pre = map_child_to_parent_detailed(
            &doc,
            None,
            dc_ref,
            TickReal::from_tick(Tick(-10)),
            None,
            Some(TickReal::from_tick(Tick(50))),
        )
        .unwrap();
        assert!(matches!(hit_pre, ParentTimeMap::Unique(_)));
        assert!(hit_pre.time().0.abs_diff(TickReal::from_tick(Tick(50)).0) <= (1_u128 << 40));
        let miss_gap = map_child_to_parent_detailed(
            &doc,
            None,
            dc_ref,
            TickReal::from_tick(Tick(50)),
            None,
            Some(TickReal::from_tick(Tick(100))),
        )
        .unwrap();
        assert!(matches!(miss_gap, ParentTimeMap::OutOfBounds(_)));

        // 4. Relative Bezier breakpoints near 2^60 preserve interior extrema precision,
        // and over-long weighted handles use monotone_span_handles clamping.
        let base = 1i64 << 60;
        let mut high_curve = CurveTrack::default();
        high_curve
            .insert_key(CurveKey::new(
                Tick(base),
                0.0,
                KeyTangent {
                    interpolation: Interpolation::CubicBezier,
                    out_dt: 300.0,
                    out_dv: 1200.0,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
        high_curve
            .insert_key(CurveKey::new(
                Tick(base + 100),
                50.0,
                KeyTangent {
                    in_dt: -300.0,
                    in_dv: 500.0,
                    ..KeyTangent::default()
                },
            ))
            .unwrap();
        let high_warp = doc.add_track(None, TrackKind::Curve(high_curve)).unwrap();
        let mut hc = Clip::new(tr(0, 100), Tick(0), FrameRate::default(), PayloadId(3)).unwrap();
        hc.warp_phase_offset = Tick(base);
        hc.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(high_warp));
        let hc_track = doc
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let hc_id = doc.add_clip(hc_track, hc).unwrap();
        let hc_ref = doc.clip(hc_id).unwrap();
        let bps = collect_monotone_breakpoints(hc_ref, doc.curve_track(high_warp).unwrap());
        assert!(
            bps.len() >= 3,
            "expected interior Bezier extremum breakpoint near 2^60, got {bps:?}"
        );
        // Verify inversion on the descending half after the extremum near 2^60 succeeds!
        let p_desc = TickReal::from_tick(Tick(80));
        let c_desc = map_parent_to_child_with_doc(&doc, None, hc_ref, p_desc).unwrap();
        let inv_desc =
            map_child_to_parent_detailed(&doc, None, hc_ref, c_desc, None, Some(p_desc)).unwrap();
        assert!(inv_desc.time().0.abs_diff(p_desc.0) <= (1_u128 << 50));

        // 5. PingPong active range across a single turn boundary ([90, 110] on [0, 100)) -> [90, 100].
        let mut pp = Clip::new(tr(0, 20), Tick(90), FrameRate::default(), PayloadId(4)).unwrap();
        pp.available_range = Some(tr(0, 100));
        pp.loop_mode = ClipLoopMode::PingPong;
        let pp_active = compute_child_active_range(&doc, &pp).unwrap();
        assert_eq!(pp_active, tr(90, 100));

        // Turn at media.start() ([190, 210] on [0, 100)) -> [0, 10].
        let mut pp2 = Clip::new(tr(0, 20), Tick(190), FrameRate::default(), PayloadId(5)).unwrap();
        pp2.available_range = Some(tr(0, 100));
        pp2.loop_mode = ClipLoopMode::PingPong;
        let pp2_active = compute_child_active_range(&doc, &pp2).unwrap();
        assert_eq!(pp2_active, tr(0, 10));
    }

    #[test]
    fn easing_warp_breakpoints_invert_back_bounce_and_elastic_curves() {
        use crate::curve::{EasingDir, EasingKind, EasingSpec};

        let mut doc = TimelineDoc::new(DocId(11));

        for (idx, spec) in [
            EasingSpec {
                kind: EasingKind::Back,
                dir: EasingDir::In,
            },
            EasingSpec {
                kind: EasingKind::Bounce,
                dir: EasingDir::Out,
            },
            EasingSpec {
                kind: EasingKind::Elastic,
                dir: EasingDir::InOut,
            },
        ]
        .into_iter()
        .enumerate()
        {
            let track = doc
                .add_track(None, TrackKind::Clip(ClipTrack::default()))
                .unwrap();
            let mut curve = CurveTrack::default();
            curve
                .insert_key(CurveKey::new(
                    Tick(0),
                    0.0,
                    KeyTangent {
                        interpolation: Interpolation::Easing(spec),
                        ..KeyTangent::default()
                    },
                ))
                .unwrap();
            curve
                .insert_key(CurveKey::new(Tick(1000), 1000.0, KeyTangent::default()))
                .unwrap();
            let warp = doc.add_track(None, TrackKind::Curve(curve)).unwrap();
            let mut clip = Clip::new(
                tr(0, 1000),
                Tick(0),
                FrameRate::default(),
                PayloadId(10 + idx as u64),
            )
            .unwrap();
            clip.time_warp = ClipTimeWarp::Curve(ScalarCurveRef(warp));
            let cid = doc.add_clip(track, clip).unwrap();
            let clip_ref = doc.clip(cid).unwrap();
            let bps = collect_monotone_breakpoints(clip_ref, doc.curve_track(warp).unwrap());
            assert!(
                bps.len() >= 3,
                "expected analytic turning breakpoints for {spec:?}, got {bps:?}"
            );

            // Sample an interior point on a non-monotonic branch and verify round-trip inversion.
            let sample_t = match spec.kind {
                EasingKind::Back => TickReal::from_tick(Tick(200)), // negative overshoot branch
                EasingKind::Bounce => TickReal::from_tick(Tick(500)), // first bounce trough
                EasingKind::Elastic => TickReal::from_tick(Tick(650)), // post-midpoint oscillation
                _ => unreachable!(),
            };
            let child_t = map_parent_to_child_with_doc(&doc, None, clip_ref, sample_t).unwrap();
            let inv =
                map_child_to_parent_detailed(&doc, None, clip_ref, child_t, None, Some(sample_t))
                    .unwrap();
            assert!(
                inv.time().0.abs_diff(sample_t.0) <= (1_u128 << 54),
                "easing {spec:?} inversion missed branch: sample={sample_t:?} child={child_t:?} inv={inv:?}"
            );
        }
    }

    #[test]
    fn wide_span_looped_active_range_does_not_overflow_signed_diff() {
        let doc = TimelineDoc::new(DocId(12));
        // u_lo = -5e18, u_hi = +5e18 -> signed i128 diff in Q64.64 exceeds i128::MAX!
        let mut clip = Clip::new(
            TickRange::try_new(Tick(0), Tick(5_000_000_000_000_000_000)).unwrap(),
            Tick(-5_000_000_000_000_000_000),
            FrameRate::default(),
            PayloadId(1),
        )
        .unwrap();
        clip.time_warp = ClipTimeWarp::Linear(2.0);
        clip.available_range = Some(tr(0, 1_000));
        clip.loop_mode = ClipLoopMode::Loop;
        let active = compute_child_active_range(&doc, &clip).unwrap();
        assert_eq!(active, tr(0, 1_000));
    }

    #[test]
    fn euclidean_timebase_scaler_matches_exact_floor_on_negative_subticks() {
        for (from_tps, to_tps) in [
            (3, 1),
            (3, 2),
            (3, 4),
            (705_600_000, 48_000),
            (48_000, 705_600_000),
        ] {
            let ratio = Exact::new(i128::from(to_tps), i128::from(from_tps));
            for raw in [
                -1_i128,
                -2,
                -5,
                -(1_i128 << 64) - 1,
                0,
                1,
                5,
                (1_i128 << 64) + 1,
            ] {
                let t = TickReal(raw);
                let scaled = scale_timebase_q64_64(from_tps, to_tps, t).unwrap();
                let expected = Exact::real(t).mul(ratio).unwrap().quantize().unwrap();
                assert_eq!(
                    scaled, expected,
                    "mismatch for {from_tps}->{to_tps} at raw={raw}"
                );
            }
        }
    }

    #[test]
    fn linear_loop_inverse_classifies_unique_single_period_hits_as_unique() {
        let doc = TimelineDoc::new(DocId(13));
        // 1 exact period: clip [0, 100), media [0, 100), speed 1.0.
        let mut looped =
            Clip::new(tr(0, 100), Tick(0), FrameRate::default(), PayloadId(1)).unwrap();
        looped.available_range = Some(tr(0, 100));
        looped.loop_mode = ClipLoopMode::Loop;
        let hit = map_child_to_parent_detailed(
            &doc,
            None,
            &looped,
            TickReal::from_tick(Tick(50)),
            None,
            Some(TickReal::from_tick(Tick(10))),
        )
        .unwrap();
        assert_eq!(hit, ParentTimeMap::Unique(TickReal::from_tick(Tick(50))));

        // PingPong turn seam at media.end() = 100 has one distinct parent point (100).
        let mut pp = Clip::new(tr(0, 100), Tick(0), FrameRate::default(), PayloadId(2)).unwrap();
        pp.available_range = Some(tr(0, 100));
        pp.loop_mode = ClipLoopMode::PingPong;
        let seam = map_child_to_parent_detailed(
            &doc,
            None,
            &pp,
            TickReal::from_tick(Tick(100)),
            None,
            Some(TickReal::from_tick(Tick(50))),
        )
        .unwrap();
        assert_eq!(seam, ParentTimeMap::Unique(TickReal::from_tick(Tick(100))));

        // Multi-period loop [0, 250) hits child 25 at both parent 25 and 125 -> NearestBranch.
        let mut multi = Clip::new(tr(0, 250), Tick(0), FrameRate::default(), PayloadId(3)).unwrap();
        multi.available_range = Some(tr(0, 100));
        multi.loop_mode = ClipLoopMode::Loop;
        let branch = map_child_to_parent_detailed(
            &doc,
            None,
            &multi,
            TickReal::from_tick(Tick(25)),
            None,
            Some(TickReal::from_tick(Tick(120))),
        )
        .unwrap();
        assert_eq!(
            branch,
            ParentTimeMap::NearestBranch(TickReal::from_tick(Tick(125)))
        );
    }

    #[test]
    fn w5a_pingpong_single_fold_active_range_and_linear_loop_overflow_non_unique() {
        let doc = TimelineDoc::new(DocId(14));

        // 1. PingPong spanning >= 1 media period (span 120 > media 100) across a SINGLE turn
        //    boundary ([40, 160] on [0, 100)) reflects 40 -> 100 -> 40, so active range is [40, 100],
        //    NOT full [0, 100)!
        let mut pp_peak =
            Clip::new(tr(0, 120), Tick(40), FrameRate::default(), PayloadId(1)).unwrap();
        pp_peak.available_range = Some(tr(0, 100));
        pp_peak.loop_mode = ClipLoopMode::PingPong;
        assert_eq!(
            compute_child_active_range(&doc, &pp_peak).unwrap(),
            tr(40, 100)
        );

        // Single valley turn ([140, 260] on [0, 100)): 60 -> 0 -> 60 -> active range is [0, 60].
        let mut pp_valley =
            Clip::new(tr(0, 120), Tick(140), FrameRate::default(), PayloadId(2)).unwrap();
        pp_valley.available_range = Some(tr(0, 100));
        pp_valley.loop_mode = ClipLoopMode::PingPong;
        assert_eq!(
            compute_child_active_range(&doc, &pp_valley).unwrap(),
            tr(0, 60)
        );

        // Crossing BOTH boundaries ([90, 210] on [0, 100)): 90 -> 100 -> 0 -> 10 -> full [0, 100].
        let mut pp_both =
            Clip::new(tr(0, 120), Tick(90), FrameRate::default(), PayloadId(3)).unwrap();
        pp_both.available_range = Some(tr(0, 100));
        pp_both.loop_mode = ClipLoopMode::PingPong;
        assert_eq!(
            compute_child_active_range(&doc, &pp_both).unwrap(),
            tr(0, 100)
        );

        // 2. Linear loop inverse where a candidate lap overflows Exact::shift must NEVER
        //    return ParentTimeMap::Unique!
        //    With media = [0, w) where w = 2^61 + 100, clip spans laps 2..=3 (s1 = 3w + 50 < i64::MAX).
        //    Fractional child_time = (w - 10) + 2^-64 hits lap 2 in-bounds (parent = 490 + 2^-64),
        //    while lap 3 overflows Exact::shift ((4w - 10) * 2^64 + 1 > i128::MAX)!
        let w = (1_i64 << 61) + 100;
        let mut ovf_clip = Clip::new(
            TickRange::try_new(Tick(0), Tick(550)).unwrap(),
            Tick(3 * w - 500),
            FrameRate::default(),
            PayloadId(4),
        )
        .unwrap();
        ovf_clip.available_range = Some(TickRange::try_new(Tick(0), Tick(w)).unwrap());
        ovf_clip.loop_mode = ClipLoopMode::Loop;
        let frac_child = TickReal((i128::from(w - 10) << TickReal::FRAC_BITS) | 1);
        let mapped = map_child_to_parent_detailed(
            &doc,
            None,
            &ovf_clip,
            frac_child,
            None,
            Some(TickReal::from_tick(Tick(490))),
        )
        .unwrap();
        assert_eq!(
            mapped,
            ParentTimeMap::NearestBranch(TickReal((490_i128 << TickReal::FRAC_BITS) | 1)),
            "overflowed lap 3 candidate must downgrade Unique to NearestBranch"
        );
    }
}
