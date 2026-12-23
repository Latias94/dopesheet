//! Composition across host-resolved child timeline documents.

use alloc::{vec, vec::Vec};
use core::{cmp::Ordering, ops::ControlFlow};

use super::curve_eval::blend_override;
use super::{EvalPolicy, PlanId, SoloActivation, SoloScope, ZeroWeightEventPolicy};
use crate::error::{CoreError, Result};
use crate::id::{ClipId, DocId, TrackId};
use crate::model::{
    Clip, ClipLoopMode, ClipTimeWarp, LayerOrderPolicy, LayerStackDirection, TimelineDoc,
    TopologyIndex, TrackKind,
};
use crate::time::Tick;
use crate::time::TickReal;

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
                let e = self.policy.eligibility(doc, id);
                if e.solo_eligible
                    && (self.policy.solo_activation == SoloActivation::Flagged || !e.blocked)
                {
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

fn child_time(parent: &TimelineDoc, child: &TimelineDoc, time: TickReal) -> Result<TickReal> {
    let n = i128::from(child.timebase().ticks_per_second);
    let d = i128::from(parent.timebase().ticks_per_second);
    let raw = time.raw_q64_64();
    (raw / d)
        .checked_mul(n)
        .and_then(|v| v.checked_add((raw % d) * n / d))
        .map(TickReal)
        .ok_or(CoreError::ArithmeticOverflow)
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
