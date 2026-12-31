//! Rayon-backed evaluation of curves and committed rotations with the `parallel` feature.
//!
//! Each shard owns a contiguous range of output slots and applies all writes to a
//! slot in request order. For allocation-free playback, call `evaluate` from a
//! warmed Rayon pool, for example by entering it once with [`rayon::ThreadPool::install`].
//! Rayon can allocate when starting a pool or injecting jobs from outside it.

use rayon::prelude::*;

use crate::eval::{
    CompiledCurveBatch, CompiledQuatBatch, CurveEvalRequest, EvalPolicy, LayerCurveRequest,
    PlaybackParams, QuatEvalRequest,
};
use crate::model::TimelineDoc;
#[cfg(test)]
use crate::model::TrackKind;
use crate::{CoreError, PublicationStamp, Result, TickReal};

// Match the scalar plan output limit before reserving shard storage.
const MAX_CURVE_SLOTS: usize = 1 << 30;

#[derive(Clone, Copy, Debug)]
struct SlotLayout {
    output_len: usize,
    shard_count: usize,
    width: usize,
    wider_shards: usize,
}

impl SlotLayout {
    fn new(output_len: usize, shard_count: usize) -> Self {
        let shard_count = shard_count.min(output_len);
        let divisor = shard_count.max(1);
        Self {
            output_len,
            shard_count,
            width: (output_len / divisor).max(1),
            wider_shards: output_len % divisor,
        }
    }

    fn shard_width(self, shard: usize) -> usize {
        self.width + usize::from(shard < self.wider_shards)
    }

    fn wider_slots(self) -> usize {
        self.wider_shards * self.shard_width(0)
    }

    fn locate(self, slot: usize) -> (usize, usize) {
        let wider_slots = self.wider_slots();
        if slot < wider_slots {
            let width = self.shard_width(0);
            (slot / width, slot % width)
        } else {
            let offset = slot - wider_slots;
            (self.wider_shards + offset / self.width, offset % self.width)
        }
    }

    fn prepare_shards<S: Default>(self, shards: &mut Vec<S>) -> Result<&mut [S]> {
        // Keep inactive shards for recompiling layouts that grow again.
        if shards.len() < self.shard_count {
            shards
                .try_reserve(self.shard_count - shards.len())
                .map_err(|_| CoreError::CapacityExceeded {
                    required: self.shard_count,
                    available: shards.capacity(),
                })?;
            shards.resize_with(self.shard_count, S::default);
        }
        Ok(&mut shards[..self.shard_count])
    }

    fn evaluate<S: Send, T: Send + Sync>(
        self,
        shards: &mut [S],
        base: &[T],
        out: &mut [T],
        evaluate: impl Fn(&mut S, &[T], &mut [T]) -> Result<()> + Send + Sync,
    ) -> Result<()> {
        if shards.is_empty() {
            return Ok(());
        }
        // The leading shards have one extra slot each when the division has a remainder.
        let (wider, narrower) = shards.split_at_mut(self.wider_shards);
        let (wider_base, narrower_base) = base.split_at(self.wider_slots());
        let (wider_out, narrower_out) = out.split_at_mut(self.wider_slots());
        let wider = wider
            .into_par_iter()
            .zip(wider_base.par_chunks(self.shard_width(0)))
            .zip(wider_out.par_chunks_mut(self.shard_width(0)));
        let narrower = narrower
            .into_par_iter()
            .zip(narrower_base.par_chunks(self.width))
            .zip(narrower_out.par_chunks_mut(self.width));
        wider
            .chain(narrower)
            .try_for_each(|((shard, base), out)| evaluate(shard, base, out))
    }
}

#[derive(Clone, Copy, Debug)]
struct BatchLayout {
    stamp: PublicationStamp,
    slots: SlotLayout,
}

impl BatchLayout {
    fn new(
        doc: &TimelineDoc,
        slots: impl Iterator<Item = usize>,
        shard_count: usize,
        max_slots: usize,
    ) -> Result<Self> {
        if shard_count == 0 {
            return Err(CoreError::InvariantViolation(
                "shard count must be positive",
            ));
        }
        let output_len = slots.max().map_or(Ok(0), |slot| {
            slot.checked_add(1).ok_or(CoreError::ArithmeticOverflow)
        })?;
        if output_len > max_slots {
            return Err(CoreError::CapacityExceeded {
                required: output_len,
                available: max_slots,
            });
        }
        Ok(Self {
            stamp: doc.publication_stamp(),
            slots: SlotLayout::new(output_len, shard_count),
        })
    }

    fn validate(
        batch: Option<Self>,
        doc: &TimelineDoc,
        base_len: usize,
        out_len: usize,
    ) -> Result<SlotLayout> {
        let batch = batch.ok_or(CoreError::InvariantViolation("sharded batch is uncompiled"))?;
        batch.stamp.validate(doc.publication_stamp())?;
        if base_len != batch.slots.output_len || out_len != batch.slots.output_len {
            return Err(CoreError::InvariantViolation(
                "base and output lengths must equal the sharded batch output length",
            ));
        }
        Ok(batch.slots)
    }
}

/// One shared sampler and a stable partition of the output slots.
/// Source sampling and solo resolution complete before Rayon writes any slot.
#[derive(Debug, Default)]
pub struct ShardedCurveBatch {
    layout: Option<BatchLayout>,
    batch: CompiledCurveBatch,
    starts: Vec<usize>,
}

impl ShardedCurveBatch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn compile(
        doc: &TimelineDoc,
        requests: &[CurveEvalRequest],
        shard_count: usize,
    ) -> Result<Self> {
        Self::compile_with_policy(doc, requests, shard_count, EvalPolicy::playback())
    }

    pub fn compile_with_policy(
        doc: &TimelineDoc,
        requests: &[CurveEvalRequest],
        shard_count: usize,
        policy: EvalPolicy,
    ) -> Result<Self> {
        let mut batch = Self::new();
        batch.compile_into_with_policy(doc, requests, shard_count, policy)?;
        Ok(batch)
    }

    pub fn compile_layers(
        doc: &TimelineDoc,
        requests: &[LayerCurveRequest],
        shard_count: usize,
    ) -> Result<Self> {
        Self::compile_layers_with_policy(doc, requests, shard_count, EvalPolicy::playback())
    }

    pub fn compile_layers_with_policy(
        doc: &TimelineDoc,
        requests: &[LayerCurveRequest],
        shard_count: usize,
        policy: EvalPolicy,
    ) -> Result<Self> {
        let mut batch = Self::new();
        batch.compile_layers_into_with_policy(doc, requests, shard_count, policy)?;
        Ok(batch)
    }

    pub fn output_len(&self) -> usize {
        self.layout.map_or(0, |layout| layout.slots.output_len)
    }

    pub fn compile_into(
        &mut self,
        doc: &TimelineDoc,
        requests: &[CurveEvalRequest],
        shard_count: usize,
    ) -> Result<()> {
        self.compile_into_with_policy(doc, requests, shard_count, EvalPolicy::playback())
    }

    pub fn compile_into_with_policy(
        &mut self,
        doc: &TimelineDoc,
        requests: &[CurveEvalRequest],
        shard_count: usize,
        policy: EvalPolicy,
    ) -> Result<()> {
        self.layout = None;
        let layout = BatchLayout::new(
            doc,
            requests.iter().map(|r| r.slot),
            shard_count,
            MAX_CURVE_SLOTS,
        )?;
        self.batch
            .compile_with_policy(doc, requests, layout.slots.output_len, policy)?;
        self.partition(layout)
    }

    pub fn compile_layers_into(
        &mut self,
        doc: &TimelineDoc,
        requests: &[LayerCurveRequest],
        shard_count: usize,
    ) -> Result<()> {
        self.compile_layers_into_with_policy(doc, requests, shard_count, EvalPolicy::playback())
    }

    pub fn compile_layers_into_with_policy(
        &mut self,
        doc: &TimelineDoc,
        requests: &[LayerCurveRequest],
        shard_count: usize,
        policy: EvalPolicy,
    ) -> Result<()> {
        self.layout = None;
        let layout = BatchLayout::new(
            doc,
            requests.iter().map(|r| r.slot),
            shard_count,
            MAX_CURVE_SLOTS,
        )?;
        self.batch
            .compile_layers_with_policy(doc, requests, policy)?;
        self.partition(layout)
    }

    fn partition(&mut self, layout: BatchLayout) -> Result<()> {
        let mut start = 0;
        for (index, slot) in layout
            .slots
            .prepare_shards(&mut self.starts)?
            .iter_mut()
            .enumerate()
        {
            *slot = start;
            start += layout.slots.shard_width(index);
        }
        self.layout = Some(layout);
        Ok(())
    }

    pub fn evaluate(
        &mut self,
        doc: &TimelineDoc,
        time: TickReal,
        base: &[f64],
        out: &mut [f64],
    ) -> Result<()> {
        self.evaluate_with_params(doc, PlaybackParams::new(time), base, out)
    }

    /// Invalid animated controls restore the base as in the serial layer evaluator.
    pub fn evaluate_with_params(
        &mut self,
        doc: &TimelineDoc,
        params: PlaybackParams<'_>,
        base: &[f64],
        out: &mut [f64],
    ) -> Result<()> {
        let slots = BatchLayout::validate(self.layout, doc, base.len(), out.len())?;
        let frame = self.batch.sample_for_output(doc, params, base, out)?;
        slots.evaluate(
            &mut self.starts[..slots.shard_count],
            base,
            out,
            |start, base, out| frame.write_range(*start, base, out),
        )
    }
}

#[derive(Debug, Default)]
struct QuatShard {
    batch: CompiledQuatBatch,
    requests: Vec<QuatEvalRequest>,
}

/// A reusable, parallel batch of committed quaternion tracks.
///
/// Shards use the serial quaternion mixer's request-wide `SOLO` and ancestor
/// rules. Blend weights must be finite and are clamped to `[0, 1]` by the mixer.
/// A positive shard count is capped at the output length.
#[derive(Debug, Default)]
pub struct ShardedQuatBatch {
    global: CompiledQuatBatch,
    layout: Option<BatchLayout>,
    shards: Vec<QuatShard>,
}

impl ShardedQuatBatch {
    /// Creates an uncompiled quaternion batch.
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates and compiles quaternion requests, inferring the output length from their slots.
    pub fn compile(
        doc: &TimelineDoc,
        requests: &[QuatEvalRequest],
        shard_count: usize,
    ) -> Result<Self> {
        Self::compile_with_policy(doc, requests, shard_count, EvalPolicy::playback())
    }
    pub fn compile_with_policy(
        doc: &TimelineDoc,
        requests: &[QuatEvalRequest],
        shard_count: usize,
        policy: EvalPolicy,
    ) -> Result<Self> {
        let mut batch = Self::new();
        batch.compile_into_with_policy(doc, requests, shard_count, policy)?;
        Ok(batch)
    }

    /// The exact length required for both evaluation buffers, or zero before compilation.
    pub fn output_len(&self) -> usize {
        self.layout.map_or(0, |layout| layout.slots.output_len)
    }

    /// Recompiles in place using existing shard storage. Failure leaves the batch uncompiled.
    pub fn compile_into(
        &mut self,
        doc: &TimelineDoc,
        requests: &[QuatEvalRequest],
        shard_count: usize,
    ) -> Result<()> {
        self.compile_into_with_policy(doc, requests, shard_count, EvalPolicy::playback())
    }
    pub fn compile_into_with_policy(
        &mut self,
        doc: &TimelineDoc,
        requests: &[QuatEvalRequest],
        shard_count: usize,
        policy: EvalPolicy,
    ) -> Result<()> {
        self.layout = None;
        let layout = BatchLayout::new(
            doc,
            requests.iter().map(|r| r.slot),
            shard_count,
            usize::MAX,
        )?;
        self.global.compile_with_policy(doc, requests, policy)?;
        let plan = self.global.plan().expect("compiled quaternion plan");
        let shards = layout.slots.prepare_shards(&mut self.shards)?;
        for shard in &mut *shards {
            shard.requests.clear();
        }
        for request in plan.active_request_indices().map(|i| requests[i]) {
            let (index, slot) = layout.slots.locate(request.slot);
            shards[index]
                .requests
                .push(QuatEvalRequest { slot, ..request });
        }
        for shard in shards {
            // All eligibility, including document-wide solo, was resolved globally.
            shard
                .batch
                .compile_with_policy(doc, &shard.requests, EvalPolicy::raw())?;
        }
        self.layout = Some(layout);
        Ok(())
    }

    /// Evaluates from `base_values` at `time`. Slots read by slerp require unit quaternions.
    ///
    /// Both slices must have exactly [`Self::output_len`] elements. A document or
    /// length mismatch leaves `out_values` untouched.
    pub fn evaluate(
        &mut self,
        doc: &TimelineDoc,
        time: TickReal,
        base_values: &[[f64; 4]],
        out_values: &mut [[f64; 4]],
    ) -> Result<()> {
        let slots = BatchLayout::validate(self.layout, doc, base_values.len(), out_values.len())?;
        let shards = &mut self.shards[..slots.shard_count];
        slots.evaluate(shards, base_values, out_values, |shard, base, out| {
            out.copy_from_slice(base);
            shard.batch.evaluate(doc, time, out)
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::{DocId, TrackId, model::TrackFlags};
    use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Barrier, Mutex};

    use super::*;
    use crate::Tick;
    use crate::curve::{CurveModifier, Extrapolation, Interpolation, KeyTangent, QuatInterp};
    use crate::eval::{BlendMode, QuatBlendMode, evaluate_layers_batch};
    use crate::model::{CurveKey, CurveTrack, QuatTrack, TrackProperties};

    const SHARD_COUNTS: [usize; 4] = [1, 2, 4, 8];
    const SLOT_COUNT: usize = 13;
    const SCALAR_BASE: [f64; SLOT_COUNT] = [
        -0.0, 1.0e16, 9.5, -0.0, 2.0, -6.0, 1.0, -0.0, 3.5, 6.0, 5.0, -8.0, 7.0,
    ];
    const IDENTITY: [f64; 4] = [0.0, 0.0, 0.0, 1.0];
    const X: [f64; 4] = [1.0, 0.0, 0.0, 0.0];
    const Y: [f64; 4] = [0.0, 1.0, 0.0, 0.0];
    const NEGATIVE_X: [f64; 4] = [-1.0, -0.0, -0.0, -0.0];
    const QUAT_BASE: [[f64; 4]; SLOT_COUNT] = [IDENTITY; SLOT_COUNT];

    fn sample_times() -> impl Iterator<Item = TickReal> {
        [
            -3.0, -0.5, 0.0, 0.75, 2.25, 4.5, 8.0, 8.5, 12.125, 16.0, 20.0, 2.0,
        ]
        .into_iter()
        .map(|tick| TickReal::try_from_f64(tick).unwrap())
    }

    fn set_flags(doc: &mut TimelineDoc, track: TrackId, flags: TrackFlags) {
        doc.set_track_properties(
            track,
            TrackProperties {
                flags,
                ..TrackProperties::default()
            },
        )
        .unwrap();
    }

    fn linear_curve(keys: &[(i64, f64)]) -> CurveTrack {
        let mut curve = CurveTrack::default();
        let tangent = KeyTangent {
            interpolation: Interpolation::Linear,
            ..KeyTangent::default()
        };
        for &(tick, value) in keys {
            curve
                .insert_key(CurveKey::new(Tick(tick), value, tangent))
                .unwrap();
        }
        curve
    }

    fn scalar_fixture() -> (TimelineDoc, [CurveEvalRequest; 9], [LayerCurveRequest; 9]) {
        use BlendMode::{Additive, Override};

        let mut doc = TimelineDoc::new(DocId(1));
        let step = CurveModifier::Stepped {
            step_ticks: Tick(2),
            offset_ticks: Tick::ZERO,
            range: None,
        };
        let mut modified = linear_curve(&[(0, 2.0), (8, 5.0), (16, -1.0)]);
        modified.add_modifier(step).unwrap();
        modified
            .add_modifier(CurveModifier::Limits {
                min_v: Some(-0.5),
                max_v: Some(4.5),
                range: None,
            })
            .unwrap();
        let solo = doc.add_track(None, TrackKind::Curve(modified)).unwrap();
        let mut weight = linear_curve(&[(0, -0.0), (8, 1.0), (16, 0.0)]);
        weight.add_modifier(step).unwrap();
        let control = doc.add_track(None, TrackKind::Curve(weight)).unwrap();
        let plain = doc
            .add_track(None, TrackKind::Curve(linear_curve(&[(0, 2.25)])))
            .unwrap();
        let muted = doc
            .add_track(None, TrackKind::Curve(linear_curve(&[(0, 99.0)])))
            .unwrap();
        let group = doc.add_track(None, TrackKind::Group).unwrap();
        let blocked = doc
            .add_track(Some(group), TrackKind::Curve(linear_curve(&[(0, 8.0)])))
            .unwrap();

        set_flags(&mut doc, solo, TrackFlags::SOLO);
        set_flags(&mut doc, control, TrackFlags::MUTE | TrackFlags::SOLO);
        set_flags(&mut doc, plain, TrackFlags::LOCKED);
        set_flags(&mut doc, muted, TrackFlags::MUTE | TrackFlags::SOLO);
        set_flags(&mut doc, group, TrackFlags::LOCKED);
        set_flags(&mut doc, blocked, TrackFlags::SOLO);

        let request = |track, slot, weight, blend| CurveEvalRequest {
            track,
            slot,
            weight,
            blend,
        };
        let curves = [
            request(solo, 1, 1.0, Override),
            request(plain, 12, 1.0, Override),
            request(muted, 10, 1.0, Override),
            request(solo, 1, -0.75, Additive),
            request(blocked, 6, 0.25, Override),
            request(plain, 8, 0.5, Additive),
            request(plain, 1, 1.0, Override),
            request(solo, 1, 0.4, Override),
            request(plain, 12, 0.25, Additive),
        ];
        let layers = curves.map(|request| LayerCurveRequest {
            track: request.track,
            slot: request.slot,
            weight: request.weight,
            weight_track: if request.track == solo || request.track == blocked {
                Some(control)
            } else if request.slot == 8 {
                Some(solo)
            } else {
                None
            },
            blend: request.blend,
        });
        (doc, curves, layers)
    }

    #[test]
    fn full_override_layouts_match_scalar_bits_across_shards() {
        use crate::eval::evaluate_curves_batch;

        let mut doc = TimelineDoc::new(DocId(206));
        let tracks = [10.0, -0.0, 30.0].map(|value| {
            let mut curve = CurveTrack::default();
            curve.set_default_value(value).unwrap();
            doc.add_track(None, TrackKind::Curve(curve)).unwrap()
        });
        let mut sharded = ShardedCurveBatch::new();
        let mut cases = 0;
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(3)
            .build()
            .unwrap();
        pool.install(|| {
            for width in 1_usize..=3 {
                let base = &[7.0, 8.0, 9.0][..width];
                for slots in 0..width.pow(3) {
                    for sources in 0..27_usize {
                        let writes = [0, 1, 2].map(|i| CurveEvalRequest {
                            track: tracks[sources / 3_usize.pow(i) % 3],
                            slot: slots / width.pow(i) % width,
                            weight: 1.0,
                            blend: BlendMode::Override,
                        });
                        // Shards infer their extent. Keep trailing holes in the layout.
                        let extent = CurveEvalRequest { slot: width - 1, weight: 0.0, ..writes[0] };
                        let requests = [writes[0], writes[1], writes[2], extent];
                        let mut expected = [0.0; 3];
                        evaluate_curves_batch(&doc, &writes, TickReal::ZERO, base, None, &mut expected[..width]).unwrap();
                        for count in 1..=3 {
                            sharded.compile_into(&doc, &requests, count).unwrap();
                            for sentinel in [-777.0, 999.0] {
                                let mut out = [sentinel; 3];
                                sharded.evaluate(&doc, TickReal::ZERO, base, &mut out[..width]).unwrap();
                                for slot in 0..width {
                                    assert_eq!(out[slot].to_bits(), expected[slot].to_bits(),
                                        "{count} shards, width={width}, slot={slot}, requests={writes:?}");
                                }
                            }
                        }
                        cases += 1;
                    }
                }
            }
        });
        assert_eq!(cases, 972);
    }

    #[test]
    fn shared_controls_and_solo_are_resolved_once_across_slot_partitions() {
        use crate::eval::{CompiledCurvePlan, PlaybackScratch, SoloActivation, SoloScope};

        let mut doc = TimelineDoc::new(DocId(35));
        let control = doc
            .add_track(None, TrackKind::Curve(linear_curve(&[(0, -1.0), (2, 1.0)])))
            .unwrap();
        let solo = doc
            .add_track(None, TrackKind::Curve(linear_curve(&[(0, 4.0)])))
            .unwrap();
        let plain = doc
            .add_track(None, TrackKind::Curve(linear_curve(&[(0, -0.0)])))
            .unwrap();
        set_flags(&mut doc, solo, TrackFlags::SOLO);
        let controlled = LayerCurveRequest {
            track: solo,
            slot: 0,
            weight: 1.0,
            weight_track: Some(control),
            blend: BlendMode::Override,
        };
        let layers = [
            controlled,
            LayerCurveRequest {
                slot: 6,
                ..controlled
            },
            LayerCurveRequest {
                track: plain,
                slot: 3,
                weight_track: None,
                ..controlled
            },
            LayerCurveRequest {
                track: control,
                slot: 4,
                weight_track: None,
                ..controlled
            },
        ];
        let base = [7.0; 7];
        for solo_scope in [SoloScope::Request, SoloScope::Document] {
            for solo_activation in [SoloActivation::Effective, SoloActivation::Flagged] {
                let policy = EvalPolicy {
                    solo_scope,
                    solo_activation,
                    ..EvalPolicy::playback()
                };
                let plan =
                    CompiledCurvePlan::compile_layers_with_policy(&doc, &layers, policy).unwrap();
                let req = plan.requirements();
                assert_eq!((req.sources, req.controls, req.writes), (3, 1, 4));
                let mut scratch = PlaybackScratch::new();
                scratch.prepare(&req).unwrap();
                for count in [1, 2, 3, 7] {
                    let mut sharded =
                        ShardedCurveBatch::compile_layers_with_policy(&doc, &layers, count, policy)
                            .unwrap();
                    for (tick, gain) in [(0, 1.0), (1, 1.0), (2, 1.0), (2, 0.0), (1, 1.0)] {
                        let weights = [gain, gain, 1.0, 1.0];
                        let params = PlaybackParams::new(Tick(tick).into()).with_weights(&weights);
                        let mut expected = base;
                        let active = tick != 1 && gain != 0.0;
                        if active {
                            expected[0] = if tick == 0 { 10.0 } else { 4.0 };
                            expected[6] = expected[0];
                        } else if solo_activation == SoloActivation::Effective {
                            expected[3] = -0.0;
                            expected[4] = if tick == 1 { 0.0 } else { 1.0 };
                        }
                        for sentinel in [-777.0, 999.0] {
                            let mut out = [sentinel; 7];
                            plan.evaluate(&doc, params, &mut scratch, &base, &mut out)
                                .unwrap();
                            assert_eq!(out.map(f64::to_bits), expected.map(f64::to_bits));
                            out.fill(sentinel);
                            sharded
                                .evaluate_with_params(&doc, params, &base, &mut out)
                                .unwrap();
                            assert_eq!(
                                out.map(f64::to_bits),
                                expected.map(f64::to_bits),
                                "{count} shards at tick {tick}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn independent_players_share_one_publication_at_different_times() {
        use crate::PublishedPlayback;
        use crate::eval::{
            CompiledCurvePlan, CompiledGroupPlan, CompiledQuatPlan, GroupEvalRequest,
            evaluate_curve_at, evaluate_quat_at,
        };
        use crate::model::ChannelGroup;
        use std::sync::Arc;

        let mut doc = TimelineDoc::new(DocId(36));
        let x = doc
            .add_track(
                None,
                TrackKind::Curve(linear_curve(&[(0, 0.0), (5, 10.0), (12, -4.0)])),
            )
            .unwrap();
        let y = doc
            .add_track(
                None,
                TrackKind::Curve(linear_curve(&[(0, -0.0), (16, 8.0)])),
            )
            .unwrap();
        let group = doc.add_channel_group(ChannelGroup::Vec2([x, y])).unwrap();
        let q = add_quat(&mut doc, None, QuatInterp::Squad);
        let doc = Arc::new(doc);
        let request = CurveEvalRequest {
            track: x,
            slot: 0,
            weight: 1.0,
            blend: BlendMode::Override,
        };
        let plan = Arc::new(CompiledCurvePlan::compile(&doc, &[request], 1).unwrap());
        let quat = CompiledQuatPlan::compile(
            &doc,
            &[QuatEvalRequest {
                track: q,
                slot: 0,
                weight: 1.0,
                blend: QuatBlendMode::Override,
            }],
        )
        .unwrap();
        let packed = CompiledGroupPlan::compile(&doc, &[GroupEvalRequest::new(group)]).unwrap();
        assert!(PublishedPlayback::new(Arc::new((*doc).clone()), Arc::clone(&plan)).is_err());
        let publication = PublishedPlayback::new(Arc::clone(&doc), plan).unwrap();
        let times = [Tick(2), Tick(11)];
        let reference = times.map(|tick| {
            let time = tick.into();
            let axes = [x, y].map(|track| {
                evaluate_curve_at(&doc, track, time, None)
                    .unwrap()
                    .to_bits()
            });
            let rotation = evaluate_quat_at(&doc, q, time, None)
                .unwrap()
                .map(f64::to_bits);
            (axes, rotation)
        });
        let start = Barrier::new(2);
        let reader = |index: usize| {
            let mut scalar = publication.prepare_player().unwrap();
            let mut rotation = crate::eval::PlaybackScratch::new();
            rotation.prepare(&quat.requirements()).unwrap();
            let mut group = crate::eval::PlaybackScratch::new();
            group.prepare(&packed.requirements()).unwrap();
            let params = PlaybackParams::new(times[index].into());
            let (axes, expected_quat) = reference[index];
            start.wait();
            for sentinel in [-777.0, 999.0] {
                for _ in 0..64 {
                    let mut out = [sentinel; 2];
                    publication
                        .evaluate(params, &mut scalar, &[7.0], &mut out[..1])
                        .unwrap();
                    assert_eq!(out[0].to_bits(), axes[0]);
                    out.fill(sentinel);
                    packed.evaluate(&doc, params, &mut group, &mut out).unwrap();
                    assert_eq!(out.map(f64::to_bits), axes);
                    let mut result = [IDENTITY];
                    quat.evaluate(&doc, params, &mut rotation, &mut result)
                        .unwrap();
                    assert_eq!(result[0].map(f64::to_bits), expected_quat);
                }
            }
        };
        std::thread::scope(|scope| {
            scope.spawn(|| reader(0));
            scope.spawn(|| reader(1));
        });
    }

    #[test]
    fn static_curves_match_serial_bits_with_global_solo_and_ordered_writes() {
        let (mut doc, requests, _) = scalar_fixture();
        let mut serial = CompiledCurveBatch::new();
        let mut sharded = ShardedCurveBatch::compile(&doc, &requests, 1).unwrap();
        let mut expected = [f64::NAN; SLOT_COUNT];
        let mut actual = expected;
        for flags in [TrackFlags::SOLO, TrackFlags::default()] {
            set_flags(&mut doc, requests[0].track, flags);
            set_flags(&mut doc, requests[4].track, flags);
            serial.compile(&doc, &requests, SLOT_COUNT).unwrap();
            for count in SHARD_COUNTS {
                sharded.compile_into(&doc, &requests, count).unwrap();
                assert_eq!(sharded.output_len(), SLOT_COUNT);
                assert_eq!(sharded.layout.unwrap().slots.shard_count, count);
                for time in sample_times() {
                    serial
                        .evaluate(&doc, time, &SCALAR_BASE, &mut expected)
                        .unwrap();
                    sharded
                        .evaluate(&doc, time, &SCALAR_BASE, &mut actual)
                        .unwrap();
                    assert_eq!(
                        actual.map(f64::to_bits),
                        expected.map(f64::to_bits),
                        "{count} shards at {time:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn layers_match_serial_bits_as_animated_solo_switches() {
        let (doc, _, layers) = scalar_fixture();
        let static_layers = layers.map(|layer| LayerCurveRequest {
            weight_track: None,
            ..layer
        });
        let mut sharded = ShardedCurveBatch::compile_layers(&doc, &layers, 8).unwrap();
        let mut serial = CompiledCurveBatch::new();
        let mut expected = [f64::NAN; SLOT_COUNT];
        let mut compiled = expected;
        let mut actual = expected;
        for requests in [&layers, &static_layers] {
            serial.compile_layers_into(&doc, requests).unwrap();
            let policy = EvalPolicy {
                lock: crate::eval::LockEvalBehavior::AncestorsOnly,
                solo_inheritance: crate::eval::SoloInheritance::SelfOnly,
                ..EvalPolicy::playback()
            };
            let mut filtered = ShardedCurveBatch::new();
            let mut filtered_serial = CompiledCurveBatch::new();
            filtered_serial
                .compile_layers_with_policy(&doc, requests, policy)
                .unwrap();
            for count in SHARD_COUNTS {
                sharded.compile_layers_into(&doc, requests, count).unwrap();
                filtered
                    .compile_layers_into_with_policy(&doc, requests, count, policy)
                    .unwrap();
                for time in sample_times() {
                    evaluate_layers_batch(&doc, requests, time, &SCALAR_BASE, &mut expected)
                        .unwrap();
                    serial
                        .evaluate(&doc, time, &SCALAR_BASE, &mut compiled)
                        .unwrap();
                    assert_eq!(compiled.map(f64::to_bits), expected.map(f64::to_bits));
                    filtered_serial
                        .evaluate(&doc, time, &SCALAR_BASE, &mut expected)
                        .unwrap();
                    filtered
                        .evaluate(&doc, time, &SCALAR_BASE, &mut actual)
                        .unwrap();
                    assert_eq!(
                        actual.map(f64::to_bits),
                        expected.map(f64::to_bits),
                        "{count} shards at {time:?}"
                    );
                    sharded
                        .evaluate(&doc, time, &SCALAR_BASE, &mut actual)
                        .unwrap();
                    assert_eq!(
                        actual.map(f64::to_bits),
                        compiled.map(f64::to_bits),
                        "{count} shards at {time:?}"
                    );
                }
            }
        }
        sharded.compile_layers_into(&doc, &layers, 8).unwrap();
        for (tick, value) in [(0, 2.8125_f64), (8, SCALAR_BASE[12]), (16, 2.8125_f64)] {
            sharded
                .evaluate(&doc, Tick(tick).into(), &SCALAR_BASE, &mut actual)
                .unwrap();
            assert_eq!(actual[12].to_bits(), value.to_bits());
        }
    }

    fn add_quat(doc: &mut TimelineDoc, parent: Option<TrackId>, interp: QuatInterp) -> TrackId {
        let mut track = QuatTrack::default();
        for (tick, quat) in [(-2, NEGATIVE_X), (0, IDENTITY), (8, X), (16, Y)] {
            if interp == QuatInterp::CubicHermite {
                track
                    .insert_hermite_key(
                        Tick(tick),
                        quat,
                        [0.0, 0.1, 0.0, 0.0],
                        [0.03, 0.0, -0.1, 0.0],
                    )
                    .unwrap();
            } else {
                track.insert_key(Tick(tick), quat, interp).unwrap();
            }
        }
        doc.add_track(parent, TrackKind::Quat(track)).unwrap()
    }

    fn quat_fixture() -> (TimelineDoc, TrackId, [QuatEvalRequest; 10]) {
        use QuatBlendMode::{Override, Slerp};

        let mut doc = TimelineDoc::new(DocId(2));
        let group = doc.add_track(None, TrackKind::Group).unwrap();
        let muted_group = doc.add_track(Some(group), TrackKind::Group).unwrap();
        let constant = add_quat(&mut doc, Some(group), QuatInterp::Constant);
        let slerp = add_quat(&mut doc, Some(group), QuatInterp::Slerp);
        let squad = add_quat(&mut doc, Some(group), QuatInterp::Squad);
        let hermite = add_quat(&mut doc, Some(group), QuatInterp::CubicHermite);
        let plain = add_quat(&mut doc, None, QuatInterp::Squad);
        let muted = add_quat(&mut doc, Some(muted_group), QuatInterp::Slerp);
        set_flags(&mut doc, group, TrackFlags::SOLO);
        set_flags(&mut doc, muted_group, TrackFlags::MUTE);
        let request = |track, slot, weight, blend| QuatEvalRequest {
            track,
            slot,
            weight,
            blend,
        };
        let requests = [
            request(hermite, 12, 1.0, Override),
            request(constant, 1, 1.0, Override),
            request(slerp, 3, 1.0, Override),
            request(squad, 7, 1.0, Slerp),
            request(slerp, 1, 0.25, Override),
            request(plain, 10, 2.0, Override),
            request(muted, 9, 1.0, Override),
            request(squad, 1, 0.5, Slerp),
            request(slerp, 8, -1.0, Override),
            request(hermite, 1, 0.75, Slerp),
        ];
        (doc, group, requests)
    }

    #[test]
    fn explicit_shard_policies_match_global_serial_mix() {
        let (doc, requests, _) = scalar_fixture();
        let raw = EvalPolicy::raw();
        let mut curves = ShardedCurveBatch::compile_with_policy(&doc, &requests, 4, raw).unwrap();
        let mut serial = CompiledCurveBatch::new();
        let (rotations, _, quats) = quat_fixture();
        let mut parallel =
            ShardedQuatBatch::compile_with_policy(&rotations, &quats, 4, raw).unwrap();
        let mut reference = CompiledQuatBatch::new();
        for policy in [
            raw,
            EvalPolicy::playback(),
            EvalPolicy {
                solo_scope: crate::eval::SoloScope::Document,
                ..EvalPolicy::playback()
            },
            EvalPolicy {
                solo_activation: crate::eval::SoloActivation::Flagged,
                ..EvalPolicy::playback()
            },
        ] {
            curves
                .compile_into_with_policy(&doc, &requests, 4, policy)
                .unwrap();
            serial
                .compile_with_policy(&doc, &requests, SLOT_COUNT, policy)
                .unwrap();
            parallel
                .compile_into_with_policy(&rotations, &quats, 4, policy)
                .unwrap();
            reference
                .compile_with_policy(&rotations, &quats, policy)
                .unwrap();
            for time in sample_times() {
                let mut expected = SCALAR_BASE;
                let mut actual = SCALAR_BASE;
                serial
                    .evaluate(&doc, time, &SCALAR_BASE, &mut expected)
                    .unwrap();
                curves
                    .evaluate(&doc, time, &SCALAR_BASE, &mut actual)
                    .unwrap();
                assert_eq!(actual.map(f64::to_bits), expected.map(f64::to_bits));
                let mut expected = QUAT_BASE;
                let mut actual = QUAT_BASE;
                reference.evaluate(&rotations, time, &mut expected).unwrap();
                parallel
                    .evaluate(&rotations, time, &QUAT_BASE, &mut actual)
                    .unwrap();
                assert_eq!(actual.map(quat_bits), expected.map(quat_bits));
            }
        }
    }

    fn quat_bits(value: [f64; 4]) -> [u64; 4] {
        value.map(f64::to_bits)
    }

    #[test]
    fn quaternions_match_serial_bits_for_all_interpolations_and_blends() {
        let (mut doc, group, requests) = quat_fixture();
        let mut sharded = ShardedQuatBatch::compile(&doc, &requests, 8).unwrap();
        let mut serial = CompiledQuatBatch::new();
        let mut base = QUAT_BASE;
        base[7] = X;
        let mut actual = [X; SLOT_COUNT];
        for flags in [TrackFlags::SOLO, TrackFlags::default()] {
            set_flags(&mut doc, group, flags);
            serial.compile_into(&doc, &requests).unwrap();
            for count in SHARD_COUNTS {
                sharded.compile_into(&doc, &requests, count).unwrap();
                assert_eq!(sharded.output_len(), SLOT_COUNT);
                for time in sample_times() {
                    let mut expected = base;
                    serial.evaluate(&doc, time, &mut expected).unwrap();
                    sharded.evaluate(&doc, time, &base, &mut actual).unwrap();
                    assert_eq!(
                        actual.map(quat_bits),
                        expected.map(quat_bits),
                        "{count} shards at {time:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn invalid_document_or_buffer_lengths_leave_both_outputs_untouched() {
        let (mut doc, curves, layers) = scalar_fixture();
        let track = add_quat(&mut doc, None, QuatInterp::Slerp);
        let quats = [0, 12].map(|slot| QuatEvalRequest {
            track,
            slot,
            weight: 1.0,
            blend: QuatBlendMode::Override,
        });
        let time = Tick(4).into();
        let scalar_base = [0.5; SLOT_COUNT + 1];
        let quat_base = [IDENTITY; SLOT_COUNT + 1];
        let scalar_sentinel = [-0.0_f64; SLOT_COUNT + 1];
        let quat_sentinel = [NEGATIVE_X; SLOT_COUNT + 1];
        let mut scalar_out = scalar_sentinel;
        let mut quat_out = quat_sentinel;
        let mut curve = ShardedCurveBatch::compile_layers(&doc, &layers, 8).unwrap();
        let mut quat = ShardedQuatBatch::compile(&doc, &quats, 8).unwrap();

        for (base_len, out_len) in [(12, 13), (13, 12), (12, 12), (14, 13), (13, 14), (14, 14)] {
            assert!(matches!(
                curve.evaluate(
                    &doc,
                    time,
                    &scalar_base[..base_len],
                    &mut scalar_out[..out_len]
                ),
                Err(CoreError::InvariantViolation(_))
            ));
            assert!(matches!(
                quat.evaluate(&doc, time, &quat_base[..base_len], &mut quat_out[..out_len]),
                Err(CoreError::InvariantViolation(_))
            ));
            assert_eq!(
                scalar_out.map(f64::to_bits),
                scalar_sentinel.map(f64::to_bits)
            );
            assert_eq!(quat_out.map(quat_bits), quat_sentinel.map(quat_bits));
        }
        let cloned = doc.clone();
        let foreign = TimelineDoc::new(DocId(3));
        let instance_error = CoreError::InstanceMismatch {
            expected: doc.instance_id(),
            actual: cloned.instance_id(),
        };
        let doc_error = CoreError::DocumentMismatch {
            expected: doc.doc_id(),
            actual: foreign.doc_id(),
        };
        let head = doc.history_head();
        set_flags(&mut doc, curves[0].track, TrackFlags::HIDDEN);
        let stale_error = CoreError::HistoryHeadMismatch {
            expected: head,
            actual: doc.history_head(),
        };
        for (invalid, error) in [
            (&cloned, instance_error),
            (&foreign, doc_error),
            (&doc, stale_error),
        ] {
            assert_eq!(
                curve.evaluate(invalid, time, &SCALAR_BASE, &mut scalar_out[..SLOT_COUNT]),
                Err(error.clone())
            );
            assert_eq!(
                quat.evaluate(invalid, time, &QUAT_BASE, &mut quat_out[..SLOT_COUNT]),
                Err(error)
            );
            assert_eq!(
                scalar_out.map(f64::to_bits),
                scalar_sentinel.map(f64::to_bits)
            );
            assert_eq!(quat_out.map(quat_bits), quat_sentinel.map(quat_bits));
        }
    }

    #[test]
    fn compilation_validates_even_inactive_requests_and_checks_slot_extent() {
        let (mut doc, curves, layers) = scalar_fixture();
        let rotation = add_quat(&mut doc, None, QuatInterp::Slerp);
        let request = curves[2];
        let quat_request = QuatEvalRequest {
            track: rotation,
            slot: 12,
            weight: 1.0,
            blend: QuatBlendMode::Override,
        };
        let mut sharded_curves = ShardedCurveBatch::compile(&doc, &curves, 4).unwrap();
        let mut sharded_quats = ShardedQuatBatch::compile(&doc, &[quat_request], 4).unwrap();
        assert!(matches!(
            sharded_curves.compile_into(
                &doc,
                &[
                    curves[0],
                    CurveEvalRequest {
                        weight: f64::NAN,
                        ..request
                    }
                ],
                4
            ),
            Err(CoreError::NonFiniteOrOutOfDomain(_))
        ));
        assert_eq!(
            sharded_curves.compile_into(
                &doc,
                &[CurveEvalRequest {
                    slot: usize::MAX,
                    ..request
                }],
                4
            ),
            Err(CoreError::ArithmeticOverflow)
        );
        assert!(matches!(
            sharded_curves.compile_into(
                &doc,
                &[CurveEvalRequest {
                    slot: MAX_CURVE_SLOTS,
                    ..request
                }],
                4
            ),
            Err(CoreError::CapacityExceeded { .. })
        ));
        assert_eq!(
            sharded_curves.compile_layers_into(
                &doc,
                &[
                    layers[0],
                    LayerCurveRequest {
                        weight: 0.0,
                        weight_track: Some(rotation),
                        ..layers[2]
                    }
                ],
                4
            ),
            Err(CoreError::TrackKindMismatch { track: rotation })
        );
        assert_eq!(
            sharded_quats.compile_into(
                &doc,
                &[
                    quat_request,
                    QuatEvalRequest {
                        track: request.track,
                        slot: 0,
                        weight: 0.0,
                        ..quat_request
                    }
                ],
                4
            ),
            Err(CoreError::TrackKindMismatch {
                track: request.track
            })
        );
        assert!(matches!(
            sharded_quats.compile_into(
                &doc,
                &[QuatEvalRequest {
                    weight: f64::INFINITY,
                    ..quat_request
                }],
                4
            ),
            Err(CoreError::NonFiniteOrOutOfDomain(_))
        ));
        assert_eq!(
            sharded_quats.compile_into(
                &doc,
                &[QuatEvalRequest {
                    slot: usize::MAX,
                    ..quat_request
                }],
                4
            ),
            Err(CoreError::ArithmeticOverflow)
        );
        assert!(matches!(
            sharded_quats.compile_into(
                &doc,
                &[QuatEvalRequest {
                    slot: usize::MAX - 1,
                    ..quat_request
                }],
                usize::MAX,
            ),
            Err(CoreError::CapacityExceeded {
                required: usize::MAX,
                ..
            })
        ));

        let time = Tick(4).into();
        let mut out = SCALAR_BASE;
        assert!(
            sharded_curves
                .evaluate(&doc, time, &SCALAR_BASE, &mut out)
                .is_err()
        );
        let mut out = QUAT_BASE;
        assert!(
            sharded_quats
                .evaluate(&doc, time, &QUAT_BASE, &mut out)
                .is_err()
        );
        assert!(ShardedCurveBatch::compile(&doc, &[], 0).is_err());
        assert!(ShardedQuatBatch::compile(&doc, &[], 0).is_err());
        ShardedCurveBatch::compile(&doc, &[], 8)
            .unwrap()
            .evaluate(&doc, time, &[], &mut [])
            .unwrap();
        ShardedQuatBatch::compile(&doc, &[], 8)
            .unwrap()
            .evaluate(&doc, time, &[], &mut [])
            .unwrap();
    }

    #[test]
    fn invalid_animated_weights_match_the_first_serial_error_and_restore_base() {
        let (mut doc, _, layers) = scalar_fixture();
        let two = doc
            .add_track(None, TrackKind::Curve(linear_curve(&[(0, 2.0)])))
            .unwrap();
        let mut overflow = linear_curve(&[(0, -f64::MAX), (2, f64::MAX)]);
        overflow.post_extrapolation = Extrapolation::CycleWithOffset;
        let overflow = doc.add_track(None, TrackKind::Curve(overflow)).unwrap();
        let requests = [
            LayerCurveRequest {
                weight_track: None,
                ..layers[0]
            },
            LayerCurveRequest {
                slot: 12,
                weight: f64::MAX,
                weight_track: Some(two),
                ..layers[2]
            },
            LayerCurveRequest {
                slot: 0,
                weight: 0.0,
                weight_track: Some(overflow),
                ..layers[2]
            },
        ];
        let time = Tick(4).into();
        for requests in [requests, [requests[0], requests[2], requests[1]]] {
            let mut expected = [f64::NAN; SLOT_COUNT];
            let error = evaluate_layers_batch(&doc, &requests, time, &SCALAR_BASE, &mut expected)
                .unwrap_err();
            for count in SHARD_COUNTS {
                let mut batch = ShardedCurveBatch::compile_layers(&doc, &requests, count).unwrap();
                let mut actual = [f64::NAN; SLOT_COUNT];
                assert_eq!(
                    batch.evaluate(&doc, time, &SCALAR_BASE, &mut actual),
                    Err(error.clone())
                );
                assert_eq!(actual.map(f64::to_bits), expected.map(f64::to_bits));
            }
        }
    }

    fn assert_pool_allocates_nothing(mut evaluate: impl FnMut() + Send) {
        const WORKERS: usize = 4;
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(WORKERS)
            .build()
            .unwrap();
        let ready = Barrier::new(WORKERS);
        let done = AtomicBool::new(false);
        let evaluate = Mutex::new(&mut evaluate);

        // All workers enter their own allocation measurement before evaluation starts.
        // Worker zero calls evaluate while the rest keep stealing work until it returns.
        let measure_worker = |worker: rayon::BroadcastContext<'_>| {
            if worker.index() == 0 {
                let mut evaluate = evaluate.lock().unwrap();
                let measured = catch_unwind(AssertUnwindSafe(|| {
                    allocation_counter::measure(|| {
                        ready.wait();
                        evaluate();
                    })
                }));
                done.store(true, Ordering::Release);
                match measured {
                    Ok(counts) => counts,
                    Err(panic) => resume_unwind(panic),
                }
            } else {
                allocation_counter::measure(|| {
                    ready.wait();
                    while !done.load(Ordering::Acquire) {
                        if rayon::yield_now() == Some(rayon::Yield::Idle) {
                            std::thread::yield_now();
                        }
                    }
                })
            }
        };
        let run = || {
            done.store(false, Ordering::Relaxed);
            pool.install(|| pool.broadcast(measure_worker))
        };
        // Warm pool entry and every worker with the same workload as the measured run.
        drop(run());
        let mut counts = Vec::new();
        let main = allocation_counter::measure(|| counts = run());
        assert_eq!(counts.len(), WORKERS);
        assert_eq!(
            main.bytes_total + counts.iter().map(|count| count.bytes_total).sum::<u64>(),
            0,
            "main thread: {main:?}, workers: {counts:?}"
        );
        assert_eq!(main.count_total, 0);
        assert!(
            counts.iter().all(|count| count.count_total == 0),
            "{counts:?}"
        );
    }

    #[test]
    fn warmed_evaluation_allocates_zero_bytes_on_the_caller_and_workers() {
        let (scalar_doc, curves, layers) = scalar_fixture();
        let (quat_doc, _, quats) = quat_fixture();
        let mut curves = ShardedCurveBatch::compile(&scalar_doc, &curves, 8).unwrap();
        let mut layers = ShardedCurveBatch::compile_layers(&scalar_doc, &layers, 8).unwrap();
        let mut quats = ShardedQuatBatch::compile(&quat_doc, &quats, 8).unwrap();
        let mut out = [f64::NAN; SLOT_COUNT];
        let mut quat_out = [X; SLOT_COUNT];
        assert_pool_allocates_nothing(|| {
            for tick in (-4..24).chain((0..16).rev()) {
                let time = Tick(tick).into();
                curves
                    .evaluate(&scalar_doc, time, &SCALAR_BASE, &mut out)
                    .unwrap();
                layers
                    .evaluate(&scalar_doc, time, &SCALAR_BASE, &mut out)
                    .unwrap();
                quats
                    .evaluate(&quat_doc, time, &QUAT_BASE, &mut quat_out)
                    .unwrap();
            }
        });
    }

    #[test]
    fn warm_recompilation_reuses_storage_across_layouts() {
        let (scalar_doc, curves, layers) = scalar_fixture();
        let (quat_doc, _, quats) = quat_fixture();
        let mut scalar_batch = ShardedCurveBatch::new();
        let mut quat_batch = ShardedQuatBatch::new();
        let mut recompile = || {
            for count in [8, 4, 8] {
                scalar_batch
                    .compile_into(&scalar_doc, &curves, count)
                    .unwrap();
                scalar_batch
                    .compile_layers_into(&scalar_doc, &layers, count)
                    .unwrap();
                quat_batch.compile_into(&quat_doc, &quats, count).unwrap();
            }
        };
        recompile();
        assert_eq!(allocation_counter::measure(recompile).bytes_total, 0);
    }
}
