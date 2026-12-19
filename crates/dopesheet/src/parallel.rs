//! Rayon-backed evaluation of committed curves and rotations with the `parallel` feature.
//!
//! Each shard owns a contiguous range of output slots and applies all writes to a
//! slot in request order. For allocation-free playback, call `evaluate` from a
//! warmed Rayon pool, for example by entering it once with [`rayon::ThreadPool::install`].
//! Rayon can allocate when starting a pool or injecting jobs from outside it.

use rayon::prelude::*;

use crate::eval::{
    CompiledCurveBatch, CompiledQuatBatch, CurveEvalRequest, LayerCurveRequest, QuatEvalRequest,
    evaluate_curve_at,
};
use crate::model::{TimelineDoc, TrackFlags, TrackKind};
use crate::{CoreError, DocumentStamp, Result, TickReal, TrackId};

// CompiledCurveBatch reserves the high two bits of a u32 slot for the blend operation.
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
    stamp: DocumentStamp,
    publish_rev: u64,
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
            stamp: doc.stamp(),
            publish_rev: doc.publish_rev(),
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
        if batch.stamp.doc_id != doc.doc_id() {
            return Err(CoreError::DocumentMismatch {
                expected: batch.stamp.doc_id,
                actual: doc.doc_id(),
            });
        }
        if batch.stamp.instance_id != doc.instance_id() {
            return Err(CoreError::InstanceMismatch {
                expected: batch.stamp.instance_id,
                actual: doc.instance_id(),
            });
        }
        if batch.stamp.history_head != doc.history_head() || batch.publish_rev != doc.publish_rev()
        {
            return Err(CoreError::HistoryHeadMismatch {
                expected: batch.stamp.history_head,
                actual: doc.history_head(),
            });
        }
        if base_len != batch.slots.output_len || out_len != batch.slots.output_len {
            return Err(CoreError::InvariantViolation(
                "base and output lengths must equal the sharded batch output length",
            ));
        }
        Ok(batch.slots)
    }
}

#[derive(Debug)]
struct AnimatedWeight {
    request_index: usize,
    track: TrackId,
    weight: f64,
    solo: bool,
}

impl AnimatedWeight {
    fn sample(&self, doc: &TimelineDoc, time: TickReal) -> Result<f64> {
        let control = evaluate_curve_at(doc, self.track, time, None)?;
        validate_weight(control, "animated layer weight")?;
        let weight = self.weight * control;
        validate_weight(weight, "effective layer weight")?;
        Ok(weight)
    }
}

#[derive(Debug, Default)]
struct CurveShard {
    batch: CompiledCurveBatch,
    curves: Vec<CurveEvalRequest>,
    layers: Vec<LayerCurveRequest>,
    controls: Vec<AnimatedWeight>,
    static_solo: bool,
    solo: bool,
}

impl CurveShard {
    fn resolve_solo(&mut self, doc: &TimelineDoc, time: TickReal) -> Option<(usize, CoreError)> {
        self.solo = self.static_solo;
        for control in &self.controls {
            match control.sample(doc, time) {
                Ok(weight) => self.solo |= control.solo && weight != 0.0,
                Err(error) => return Some((control.request_index, error)),
            }
        }
        None
    }
}

/// A reusable, parallel batch of committed scalar curves or layers.
///
/// The output length includes every requested slot, including inactive requests.
/// A positive shard count is capped at that length. Recompiling with the `*_into`
/// methods reuses shard storage and binds it to the current document publication.
#[derive(Debug, Default)]
pub struct ShardedCurveBatch {
    layout: Option<BatchLayout>,
    shards: Vec<CurveShard>,
}

impl ShardedCurveBatch {
    /// Creates an uncompiled scalar batch.
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates and compiles scalar requests, inferring the output length from their slots.
    pub fn compile(
        doc: &TimelineDoc,
        requests: &[CurveEvalRequest],
        shard_count: usize,
    ) -> Result<Self> {
        let mut batch = Self::new();
        batch.compile_into(doc, requests, shard_count)?;
        Ok(batch)
    }

    /// Validates and compiles scalar layers, including independently sampled weight tracks.
    pub fn compile_layers(
        doc: &TimelineDoc,
        requests: &[LayerCurveRequest],
        shard_count: usize,
    ) -> Result<Self> {
        let mut batch = Self::new();
        batch.compile_layers_into(doc, requests, shard_count)?;
        Ok(batch)
    }

    /// The exact length required for both evaluation buffers, or zero before compilation.
    pub fn output_len(&self) -> usize {
        self.layout.map_or(0, |layout| layout.slots.output_len)
    }

    /// Recompiles scalar requests in place. A failed compile leaves the batch uncompiled.
    pub fn compile_into(
        &mut self,
        doc: &TimelineDoc,
        requests: &[CurveEvalRequest],
        shard_count: usize,
    ) -> Result<()> {
        self.layout = None;
        let layout = BatchLayout::new(
            doc,
            requests.iter().map(|r| r.slot),
            shard_count,
            MAX_CURVE_SLOTS,
        )?;
        for request in requests {
            validate_weight(request.weight, "curve blend weight")?;
            doc.curve_track(request.track)?;
        }

        let shards = self.prepare_shards(layout.slots)?;
        for &request in requests {
            let (index, slot) = layout.slots.locate(request.slot);
            let shard = &mut shards[index];
            shard.static_solo |= request.weight != 0.0 && solo_curve(doc, request.track);
            shard.curves.push(CurveEvalRequest { slot, ..request });
        }
        for (index, shard) in shards.iter_mut().enumerate() {
            shard
                .batch
                .compile(doc, &shard.curves, layout.slots.shard_width(index))?;
            shard.solo = shard.static_solo;
        }
        self.layout = Some(layout);
        Ok(())
    }

    /// Recompiles layers in place. A failed compile leaves the batch uncompiled.
    pub fn compile_layers_into(
        &mut self,
        doc: &TimelineDoc,
        requests: &[LayerCurveRequest],
        shard_count: usize,
    ) -> Result<()> {
        self.layout = None;
        let layout = BatchLayout::new(
            doc,
            requests.iter().map(|r| r.slot),
            shard_count,
            MAX_CURVE_SLOTS,
        )?;
        for request in requests {
            validate_weight(request.weight, "curve blend weight")?;
            doc.curve_track(request.track)?;
            if let Some(track) = request.weight_track {
                doc.curve_track(track)?;
            }
        }

        let shards = self.prepare_shards(layout.slots)?;
        for (request_index, &request) in requests.iter().enumerate() {
            let (index, slot) = layout.slots.locate(request.slot);
            let shard = &mut shards[index];
            let solo = request.weight != 0.0
                && solo_curve(doc, request.track)
                && !doc.ancestors_of(request.track).any(|ancestor| {
                    doc.track(ancestor).is_some_and(|entry| {
                        let flags = entry.properties().flags;
                        flags.contains(TrackFlags::MUTE) || flags.contains(TrackFlags::LOCKED)
                    })
                });
            if let Some(track) = request.weight_track {
                shard.controls.push(AnimatedWeight {
                    request_index,
                    track,
                    weight: request.weight,
                    solo,
                });
            } else {
                shard.static_solo |= solo;
            }
            shard.layers.push(LayerCurveRequest { slot, ..request });
        }
        for shard in shards {
            shard.batch.compile_layers_into(doc, &shard.layers)?;
            shard.solo = shard.static_solo;
        }
        self.layout = Some(layout);
        Ok(())
    }

    fn prepare_shards(&mut self, slots: SlotLayout) -> Result<&mut [CurveShard]> {
        let shards = slots.prepare_shards(&mut self.shards)?;
        for shard in &mut *shards {
            shard.curves.clear();
            shard.layers.clear();
            shard.controls.clear();
            shard.static_solo = false;
        }
        Ok(shards)
    }

    /// Evaluates every slot from `base_values` at `time`.
    ///
    /// Both slices must have exactly [`Self::output_len`] elements. A document or
    /// length mismatch leaves `out_values` untouched. An invalid animated weight
    /// returns the corresponding serial error and resets the output to the base.
    pub fn evaluate(
        &mut self,
        doc: &TimelineDoc,
        time: TickReal,
        base_values: &[f64],
        out_values: &mut [f64],
    ) -> Result<()> {
        let slots = BatchLayout::validate(self.layout, doc, base_values.len(), out_values.len())?;
        let shards = &mut self.shards[..slots.shard_count];
        if shards.iter().any(|shard| !shard.controls.is_empty()) {
            // Resolve animated SOLO across the batch before any shard writes.
            // Preserve serial weight validation even for muted or suppressed layers.
            let error = shards
                .par_iter_mut()
                .filter_map(|shard| shard.resolve_solo(doc, time))
                .min_by_key(|(request_index, _)| *request_index);
            if let Some((_, error)) = error {
                out_values.copy_from_slice(base_values);
                return Err(error);
            }
        }
        let solo = shards.iter().any(|shard| shard.solo);
        slots.evaluate(shards, base_values, out_values, |shard, base, out| {
            // With global SOLO engaged, a shard without an effective solo write
            // contributes only base values. Each remaining batch filters its own writes.
            if solo && !shard.solo {
                out.copy_from_slice(base);
                Ok(())
            } else {
                shard.batch.evaluate(doc, time, base, out)
            }
        })
    }
}

fn solo_curve(doc: &TimelineDoc, track: TrackId) -> bool {
    let flags = doc
        .track(track)
        .expect("validated scalar track")
        .properties()
        .flags;
    flags.contains(TrackFlags::SOLO) && !flags.contains(TrackFlags::MUTE)
}

fn validate_weight(weight: f64, label: &'static str) -> Result<()> {
    if !weight.is_finite() {
        return Err(CoreError::NonFiniteOrOutOfDomain(label));
    }
    Ok(())
}

#[derive(Debug, Default)]
struct QuatShard {
    batch: CompiledQuatBatch,
    requests: Vec<QuatEvalRequest>,
}

/// A reusable, parallel batch of committed quaternion tracks.
///
/// Shards use the serial quaternion mixer's document-wide `SOLO` and ancestor
/// rules. Blend weights must be finite and are clamped to `[0, 1]` by the mixer.
/// A positive shard count is capped at the output length.
#[derive(Debug, Default)]
pub struct ShardedQuatBatch {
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
        let mut batch = Self::new();
        batch.compile_into(doc, requests, shard_count)?;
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
        self.layout = None;
        let layout = BatchLayout::new(
            doc,
            requests.iter().map(|r| r.slot),
            shard_count,
            usize::MAX,
        )?;
        for request in requests {
            validate_weight(request.weight, "quaternion blend weight")?;
            let entry = doc
                .track(request.track)
                .ok_or(CoreError::InvalidHandle("track"))?;
            if !matches!(entry.kind(), TrackKind::Quat(_)) {
                return Err(CoreError::TrackKindMismatch {
                    track: request.track,
                });
            }
        }

        let shards = layout.slots.prepare_shards(&mut self.shards)?;
        for shard in &mut *shards {
            shard.requests.clear();
        }
        for &request in requests {
            let (index, slot) = layout.slots.locate(request.slot);
            shards[index]
                .requests
                .push(QuatEvalRequest { slot, ..request });
        }
        for shard in shards {
            shard.batch.compile_into(doc, &shard.requests)?;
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
    use crate::DocId;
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
            for count in SHARD_COUNTS {
                sharded.compile_layers_into(&doc, requests, count).unwrap();
                for time in sample_times() {
                    evaluate_layers_batch(&doc, requests, time, &SCALAR_BASE, &mut expected)
                        .unwrap();
                    serial
                        .evaluate(&doc, time, &SCALAR_BASE, &mut compiled)
                        .unwrap();
                    sharded
                        .evaluate(&doc, time, &SCALAR_BASE, &mut actual)
                        .unwrap();
                    assert_eq!(
                        actual.map(f64::to_bits),
                        expected.map(f64::to_bits),
                        "{count} shards at {time:?}"
                    );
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
