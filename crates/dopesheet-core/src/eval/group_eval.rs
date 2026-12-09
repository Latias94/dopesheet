//! Compiled sampling of semantic groups of scalar channels.

use alloc::vec::Vec;

use crate::curve::{
    AngleUnit, CubicValue, EulerOrder, Extrapolation, Interpolation, euler_to_quat,
    eval_span_at_real, lerp, quat_slerp,
};
use crate::error::{CoreError, Result};
use crate::id::{ChannelGroupId, TrackId};
use crate::model::{ChannelGroup, CurveTrack, TimelineDoc};
use crate::time::{Tick, TickReal};

use super::cursor::{EvalCursor, find_span_cached};
use super::{BatchBinding, BatchTracks, evaluate_curve_at};

/// A group to sample into its own consecutive range of the flat output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GroupEvalRequest {
    pub group: ChannelGroupId,
    /// Finite blend factor, clamped to `[0, 1]`. Zero leaves the output unchanged.
    pub weight: f64,
}

impl GroupEvalRequest {
    /// Creates a full-weight write for `group`.
    pub const fn new(group: ChannelGroupId) -> Self {
        Self { group, weight: 1.0 }
    }
}

/// Location of one request's output in the packed buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GroupOutputLayout {
    /// Offset in `f64` elements from the beginning of the output.
    pub offset: usize,
    /// Number of components. Euler groups store four quaternion components.
    pub width: usize,
}

#[derive(Clone, Copy, Debug)]
enum SpanKind {
    Empty,
    Held,
    Before,
    After,
    Constant,
    Linear,
    StandardCubic,
    Modified,
}

/// A scalar span for raw-axis sampling. The hot path matches the committed
/// scalar evaluator's endpoint-anchored linear and one-third cubic formulas.
#[repr(C, align(64))]
#[derive(Clone, Copy, Debug)]
struct CachedSpan {
    t0: Tick,
    t1: Tick,
    span: f64,
    v0: f64,
    v1: f64,
    out_dv: f64,
    in_dv: f64,
    seg_idx: u32,
    kind: SpanKind,
}

const _: () = assert!(core::mem::size_of::<CachedSpan>() == 64);
const _: () = assert!(core::mem::align_of::<CachedSpan>() == 64);

impl CachedSpan {
    const EMPTY: Self = Self {
        t0: Tick::ZERO,
        t1: Tick::ZERO,
        span: 0.0,
        v0: 0.0,
        v1: 0.0,
        out_dv: 0.0,
        in_dv: 0.0,
        seg_idx: EvalCursor::NO_SPAN,
        kind: SpanKind::Empty,
    };

    fn new(curve: &CurveTrack) -> Self {
        if curve.modifiers().is_empty() {
            Self::EMPTY
        } else {
            Self {
                kind: SpanKind::Modified,
                ..Self::EMPTY
            }
        }
    }

    #[inline]
    fn sample(&mut self, doc: &TimelineDoc, track: TrackId, time: TickReal, floor: Tick) -> f64 {
        match self.kind {
            SpanKind::Held => self.v0,
            SpanKind::Before if floor < self.t0 => self.v0,
            SpanKind::After if floor >= self.t0 => self.v0,
            SpanKind::Constant | SpanKind::Linear | SpanKind::StandardCubic
                if self.t0 <= floor && floor < self.t1 =>
            {
                self.sample_inside(time)
            }
            SpanKind::Modified => sample_axis(doc, track, time),
            _ => self.refill(doc, track, time, floor),
        }
    }

    #[inline]
    fn sample_inside(&self, time: TickReal) -> f64 {
        let start = TickReal::from(self.t0);
        if matches!(self.kind, SpanKind::Constant) || time == start {
            return self.v0;
        }
        let from_start = time.diff_f64(start);
        let to_end = TickReal::from(self.t1).diff_f64(time);
        if matches!(self.kind, SpanKind::StandardCubic) {
            let uv = if from_start <= to_end {
                let u = from_start / self.span;
                [u, 1.0 - u]
            } else {
                let v = to_end / self.span;
                [1.0 - v, v]
            };
            CubicValue::new(self.v0, self.v1, self.out_dv, self.in_dv).at_parameter(uv)
        } else if from_start <= to_end {
            lerp(self.v0, self.v1, from_start / self.span)
        } else {
            lerp(self.v1, self.v0, to_end / self.span)
        }
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::float_cmp)] // The reference cubic evaluator uses exact equality here.
    fn refill(&mut self, doc: &TimelineDoc, track: TrackId, time: TickReal, floor: Tick) -> f64 {
        let curve = doc.curve_track(track).expect("validated group axis");
        let times = curve.times();
        let values = curve.values();
        let incoming = |index| curve.right_in_value(index).expect("curve knot index");
        let (kind, boundary, value) = match times {
            [] => (SpanKind::Held, Tick::ZERO, curve.default_value()),
            [_] => (SpanKind::Held, Tick::ZERO, values[0]),
            [first, ..] if floor < *first && curve.pre_extrapolation == Extrapolation::Hold => {
                (SpanKind::Before, *first, incoming(0))
            }
            [.., last] if floor >= *last && curve.post_extrapolation == Extrapolation::Hold => {
                (SpanKind::After, *last, values[times.len() - 1])
            }
            [first, .., last] if *first <= floor && floor < *last => {
                let left = find_span_cached(times, floor, &mut self.seg_idx);
                let right = left + 1;
                self.t0 = times[left];
                self.t1 = times[right];
                self.span = self.t1.diff_i128(self.t0) as f64;
                self.v0 = values[left];
                self.v1 = incoming(right);
                let tangents = curve.tangents();
                let left_tan = &tangents[left];
                let right_tan = &tangents[right];
                self.out_dv = left_tan.out_dv;
                self.in_dv = right_tan.in_dv;
                let third_tol = 3e-12 * self.span;
                self.kind = match left_tan.interpolation {
                    Interpolation::Constant => SpanKind::Constant,
                    Interpolation::Linear => SpanKind::Linear,
                    Interpolation::CubicBezier
                        if (left_tan.out_dt * 3.0 - self.span).abs() < third_tol
                            && (-right_tan.in_dt * 3.0 - self.span).abs() < third_tol =>
                    {
                        if self.v0 == self.v1 && self.out_dv == 0.0 && self.in_dv == 0.0 {
                            SpanKind::Constant
                        } else {
                            SpanKind::StandardCubic
                        }
                    }
                    _ => {
                        self.kind = SpanKind::Empty;
                        return eval_span_at_real(
                            self.t0, self.v0, left_tan, self.t1, self.v1, right_tan, time,
                        );
                    }
                };
                return self.sample_inside(time);
            }
            _ => return sample_axis(doc, track, time),
        };
        self.kind = kind;
        self.t0 = boundary;
        self.v0 = value;
        value
    }
}

#[cold]
fn sample_axis(doc: &TimelineDoc, track: TrackId, time: TickReal) -> f64 {
    evaluate_curve_at(doc, track, time, None).expect("validated group axis")
}

#[derive(Clone, Copy, Debug)]
struct GroupWrite {
    layout: GroupOutputLayout,
    axes: [usize; 4],
    euler: Option<(EulerOrder, AngleUnit)>,
    weight: f64,
}

impl GroupWrite {
    #[allow(clippy::float_cmp)] // Full-weight writes preserve exact sampled components.
    fn write(&self, values: &[f64], out: &mut [f64]) {
        if self.weight == 0.0 {
            return;
        }
        let dst = &mut out[self.layout.offset..][..self.layout.width];
        if let Some((order, unit)) = self.euler {
            let [x, y, z, _] = self.axes;
            let value = euler_to_quat([values[x], values[y], values[z]], order, unit);
            if self.weight == 1.0 {
                dst.copy_from_slice(&value);
            } else {
                let [x, y, z, w] = *dst else {
                    unreachable!("Euler output width")
                };
                dst.copy_from_slice(&quat_slerp([x, y, z, w], value, self.weight));
            }
        } else if self.weight == 1.0 {
            for (component, axis) in dst.iter_mut().zip(self.axes) {
                *component = values[axis];
            }
        } else {
            for (component, axis) in dst.iter_mut().zip(self.axes) {
                *component = lerp(*component, values[axis], self.weight);
            }
        }
    }
}

/// Samples committed scalar axes once per frame and packs the requested groups.
///
/// All groups read raw scalar channels, including modifiers and extrapolation.
/// Track and ancestor `MUTE`/`SOLO` flags have no effect on these reads. Euler
/// groups compose `[x, y, z, w]` with the same order and units as
/// [`super::evaluate_euler_group_to_quat`].
///
/// Evaluation allocates `0 B`. Recompilation reuses storage sized to the number of
/// distinct axes and requests. The caller supplies the output buffer.
#[derive(Clone, Debug, Default)]
pub struct CompiledGroupBatch {
    binding: Option<BatchBinding>,
    tracks: BatchTracks,
    spans: Vec<CachedSpan>,
    values: Vec<f64>,
    groups: Vec<GroupWrite>,
    output_len: usize,
}

impl CompiledGroupBatch {
    pub const fn new() -> Self {
        Self {
            binding: None,
            tracks: BatchTracks::new(),
            spans: Vec::new(),
            values: Vec::new(),
            groups: Vec::new(),
            output_len: 0,
        }
    }

    /// Checks the document instance and committed publication in constant time.
    pub fn is_valid_for(&self, doc: &TimelineDoc) -> bool {
        self.binding == Some(BatchBinding::new(doc))
    }

    /// Number of `f64` elements occupied by the packed output.
    pub const fn output_len(&self) -> usize {
        self.output_len
    }

    /// Returns the range of a request's output by its index in the request slice.
    pub fn output_layout(&self, request_index: usize) -> Option<GroupOutputLayout> {
        self.binding?;
        self.groups.get(request_index).map(|group| group.layout)
    }

    /// Number of distinct scalar axes evaluated per frame.
    pub fn unique_track_count(&self) -> usize {
        self.spans.len()
    }

    /// Compiles groups in request order. A failed compilation leaves the batch uncompiled.
    pub fn compile_into(&mut self, doc: &TimelineDoc, requests: &[GroupEvalRequest]) -> Result<()> {
        self.binding = None;
        self.output_len = 0;
        self.tracks.clear();
        self.spans.clear();
        self.groups.clear();

        let mut offset = 0_usize;
        for request in requests {
            let group = doc
                .channel_group(request.group)
                .ok_or(CoreError::InvalidHandle("channel group"))?;
            if !request.weight.is_finite() {
                return Err(CoreError::NonFiniteOrOutOfDomain("group blend weight"));
            }
            let weight = request.weight.clamp(0.0, 1.0);
            let euler = match *group {
                ChannelGroup::Euler { order, unit, .. } => Some((order, unit)),
                _ => None,
            };
            let width = if euler.is_some() {
                4
            } else {
                group.tracks().len()
            };
            let layout = GroupOutputLayout { offset, width };
            offset = offset
                .checked_add(width)
                .ok_or(CoreError::ArithmeticOverflow)?;
            let mut axes = [0; 4];
            if weight != 0.0 {
                for (axis, &track) in axes.iter_mut().zip(group.tracks()) {
                    *axis = self.tracks.intern(track);
                }
            }
            self.groups.push(GroupWrite {
                layout,
                axes,
                euler,
                weight,
            });
        }
        for &track in &self.tracks.tracks {
            self.spans.push(CachedSpan::new(doc.curve_track(track)?));
        }
        self.values.resize(self.spans.len(), 0.0);
        self.output_len = offset;
        self.binding = Some(BatchBinding::new(doc));
        Ok(())
    }

    /// Writes packed components in request order. Full weights assign the sample
    /// and intermediate weights blend from the current output. Vectors and colors
    /// blend component-wise. Euler outputs blend with shortest-arc slerp and
    /// require a unit quaternion in the destination when blending.
    pub fn evaluate_flat(
        &mut self,
        doc: &TimelineDoc,
        time: TickReal,
        out: &mut [f64],
    ) -> Result<()> {
        BatchBinding::validate(self.binding, doc)?;
        if out.len() < self.output_len {
            return Err(CoreError::CapacityExceeded {
                required: self.output_len,
                available: out.len(),
            });
        }
        let floor = time.floor_tick();
        for ((&track, span), value) in self
            .tracks
            .tracks
            .iter()
            .zip(&mut self.spans)
            .zip(&mut self.values)
        {
            *value = span.sample(doc, track, time, floor);
        }
        for group in &self.groups {
            group.write(&self.values, out);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DocId;
    use crate::curve::{CurveModifier, EasingSpec, KeyTangent, quat_dot};
    use crate::eval::evaluate_euler_group_to_quat;
    use crate::model::{CurveKey, TrackFlags, TrackKind, TrackProperties};
    use alloc::vec;
    use proptest::prelude::*;

    fn add_axis(doc: &mut TimelineDoc, curve: CurveTrack) -> TrackId {
        doc.add_track(None, TrackKind::Curve(curve)).unwrap()
    }

    fn constant(doc: &mut TimelineDoc, value: f64) -> TrackId {
        let mut curve = CurveTrack::default();
        curve.set_default_value(value).unwrap();
        add_axis(doc, curve)
    }

    fn linear_curve() -> CurveTrack {
        let mut curve = CurveTrack::default();
        let tangent = KeyTangent {
            interpolation: Interpolation::Linear,
            ..KeyTangent::default()
        };
        for tick in [0, 20, 60] {
            curve
                .insert_key(CurveKey::new(Tick(tick), tick as f64, tangent))
                .unwrap();
        }
        curve
    }

    fn modified_curve() -> CurveTrack {
        let mut curve = linear_curve();
        curve
            .set_modifiers(vec![
                CurveModifier::Stepped {
                    step_ticks: Tick(5),
                    offset_ticks: Tick::ZERO,
                    range: None,
                },
                CurveModifier::Limits {
                    min_v: Some(1.0),
                    max_v: Some(18.0),
                    range: None,
                },
            ])
            .unwrap();
        curve
    }

    #[test]
    fn packed_mixed_widths_keep_raw_euler_axes_under_mute_and_solo() {
        let mut doc = TimelineDoc::new(DocId(21));
        let x = add_axis(&mut doc, modified_curve());
        let y = constant(&mut doc, -21.0);
        let z = constant(&mut doc, 37.0);
        let w = constant(&mut doc, 0.75);
        let unrelated = constant(&mut doc, 5.0);
        for (track, flags) in [(y, TrackFlags::MUTE), (unrelated, TrackFlags::SOLO)] {
            doc.set_track_properties(
                track,
                TrackProperties {
                    flags,
                    ..TrackProperties::default()
                },
            )
            .unwrap();
        }
        let groups = [
            ChannelGroup::Vec2([x, y]),
            ChannelGroup::Euler {
                tracks: [x, y, z],
                order: EulerOrder::Zyx,
                unit: AngleUnit::Degrees,
            },
            ChannelGroup::Vec3([z, x, w]),
            ChannelGroup::Vec4([x, y, z, w]),
            ChannelGroup::ColorRgba([w, z, y, x]),
        ];
        let requests =
            groups.map(|group| GroupEvalRequest::new(doc.add_channel_group(group).unwrap()));
        let mut batch = CompiledGroupBatch::new();
        batch.compile_into(&doc, &requests).unwrap();
        assert_eq!(batch.unique_track_count(), 4);
        assert_eq!(batch.output_len(), 17);
        for (index, (offset, width)) in [(0, 2), (2, 4), (6, 3), (9, 4), (13, 4)]
            .into_iter()
            .enumerate()
        {
            assert_eq!(
                batch.output_layout(index),
                Some(GroupOutputLayout { offset, width })
            );
        }
        assert_eq!(batch.output_layout(5), None);
        let mut out = [-1.0_f64; 18];
        for (tick, expected_x) in [(12, 10.0), (3, 1.0), (43, 18.0)] {
            let time = Tick(tick).into();
            batch.evaluate_flat(&doc, time, &mut out).unwrap();
            let orientation =
                evaluate_euler_group_to_quat(&doc, requests[1].group, time, None).unwrap();
            assert!((quat_dot(orientation, orientation) - 1.0).abs() <= 1e-15);
            let expected = [
                expected_x,
                -21.0,
                orientation[0],
                orientation[1],
                orientation[2],
                orientation[3],
                37.0,
                expected_x,
                0.75,
                expected_x,
                -21.0,
                37.0,
                0.75,
                0.75,
                37.0,
                -21.0,
                expected_x,
                -1.0,
            ];
            assert_eq!(out.map(f64::to_bits), expected.map(f64::to_bits));
        }
    }

    proptest! {
        #[test]
        fn scalar_axes_match_reference_with_split_keys_and_extrapolation(
            values in prop::array::uniform3(-100.0_f64..100.0),
            sample in -70.0_f64..90.0,
            mode in 0_usize..5,
        ) {
            let mut doc = TimelineDoc::new(DocId(22));
            let start = Tick(-20);
            let middle = Tick(10);
            let end = Tick(40);
            let extrapolation = [Extrapolation::Hold, Extrapolation::Linear, Extrapolation::Cycle,
                Extrapolation::CycleWithOffset, Extrapolation::PingPong];
            let axes = [Interpolation::Constant, Interpolation::Linear, Interpolation::CubicBezier, Interpolation::Easing(EasingSpec::default())].map(|interpolation| {
                let mut curve = CurveTrack::default();
                curve.pre_extrapolation = extrapolation[mode];
                curve.post_extrapolation = extrapolation[(mode + 1) % extrapolation.len()];
                let tangent = KeyTangent { interpolation, in_dt: -10.0, out_dt: 10.0, in_dv: 3.0, out_dv: -2.0, ..KeyTangent::default() };
                let first = CurveKey { pre_value: Some(-0.0), ..CurveKey::new(start, values[0], tangent) };
                curve.insert_key(first).unwrap();
                let split = CurveKey { pre_value: Some(-values[1]), ..CurveKey::new(middle, values[1], tangent) };
                curve.insert_key(split).unwrap();
                // A non-standard incoming handle also exercises the general Bezier fallback.
                let last = CurveKey::new(end, values[2], KeyTangent { in_dt: -3.0, ..tangent });
                curve.insert_key(last).unwrap();
                add_axis(&mut doc, curve)
            });
            let group = doc.add_channel_group(ChannelGroup::Vec4(axes)).unwrap();
            let mut batch = CompiledGroupBatch::new();
            batch.compile_into(&doc, &[GroupEvalRequest::new(group)]).unwrap();
            let mut out = [0.0; 4];
            for time in [TickReal::try_from_f64(sample).unwrap(), start.into(), middle.into(),
                TickReal(TickReal::from(middle).0 - 1), TickReal::try_from_f64(-2.5).unwrap(),
                Tick(3).into(), Tick(18).into(), Tick(27).into(), end.into()] {
                batch.evaluate_flat(&doc, time, &mut out).unwrap();
                let expected = axes.map(|axis| evaluate_curve_at(&doc, axis, time, None).unwrap());
                prop_assert_eq!(out.map(f64::to_bits), expected.map(f64::to_bits));
            }
        }
    }

    #[test]
    fn batch_validates_publication_and_output_before_writing() {
        let mut doc = TimelineDoc::new(DocId(23));
        let axis = [constant(&mut doc, -0.0), constant(&mut doc, 2.0)];
        let group = doc.add_channel_group(ChannelGroup::Vec2(axis)).unwrap();
        let requests = [GroupEvalRequest::new(group)];
        let mut batch = CompiledGroupBatch::new();
        batch.compile_into(&doc, &requests).unwrap();
        let time = Tick::ZERO.into();
        let mut out = [-1.0_f64; 2];
        assert!(batch.is_valid_for(&doc));
        assert!(matches!(
            batch.evaluate_flat(&doc, time, &mut out[..1]),
            Err(CoreError::CapacityExceeded { .. })
        ));
        let foreign = TimelineDoc::new(DocId(24));
        assert!(matches!(
            batch.evaluate_flat(&foreign, time, &mut out),
            Err(CoreError::DocumentMismatch { .. })
        ));
        assert!(matches!(
            batch.evaluate_flat(&doc.clone(), time, &mut out),
            Err(CoreError::InstanceMismatch { .. })
        ));
        doc.remove_channel_group(group).unwrap();
        assert!(!batch.is_valid_for(&doc));
        assert!(matches!(
            batch.evaluate_flat(&doc, time, &mut out),
            Err(CoreError::HistoryHeadMismatch { .. })
        ));
        assert_eq!(out.map(f64::to_bits), [-1.0_f64; 2].map(f64::to_bits));
        assert!(matches!(
            batch.compile_into(&doc, &requests),
            Err(CoreError::InvalidHandle(_))
        ));
        assert!(batch.evaluate_flat(&doc, time, &mut out).is_err());
        let group = doc.add_channel_group(ChannelGroup::Vec2(axis)).unwrap();
        let invalid = GroupEvalRequest {
            group,
            weight: f64::NAN,
        };
        assert!(matches!(
            batch.compile_into(&doc, &[invalid]),
            Err(CoreError::NonFiniteOrOutOfDomain(_))
        ));
        batch
            .compile_into(&doc, &[GroupEvalRequest::new(group)])
            .unwrap();
        batch.evaluate_flat(&doc, time, &mut out).unwrap();
        assert_eq!(out.map(f64::to_bits), [-0.0_f64, 2.0].map(f64::to_bits));
    }

    #[test]
    fn shared_axes_and_layout_switches_allocate_zero_bytes() {
        let mut doc = TimelineDoc::new(DocId(25));
        let axes = [
            add_axis(&mut doc, linear_curve()),
            add_axis(&mut doc, modified_curve()),
            constant(&mut doc, 31.0),
        ];
        let direct: Vec<_> = (0..1000)
            .map(|_| {
                GroupEvalRequest::new(doc.add_channel_group(ChannelGroup::Vec3(axes)).unwrap())
            })
            .collect();
        let euler = doc
            .add_channel_group(ChannelGroup::Euler {
                tracks: axes,
                order: EulerOrder::Xzy,
                unit: AngleUnit::Radians,
            })
            .unwrap();
        let mut batch = CompiledGroupBatch::new();
        batch.compile_into(&doc, &direct).unwrap();
        assert_eq!(batch.unique_track_count(), 3);
        assert_eq!(batch.output_len(), 3000);
        let mut blended = direct.clone();
        blended[0].weight = 0.5;
        blended[1] = GroupEvalRequest {
            group: euler,
            weight: 0.25,
        };
        blended[2].weight = 0.0;
        let compile = allocation_counter::measure(|| {
            batch.compile_into(&doc, &blended).unwrap();
            assert_eq!(batch.unique_track_count(), 3);
            assert_eq!(batch.output_len(), 3001);
            batch.compile_into(&doc, &direct).unwrap();
            batch.compile_into(&doc, &blended).unwrap();
        });
        assert_eq!(compile.bytes_total, 0);
        assert_eq!(compile.count_total, 0);

        let mut out = vec![0.0; batch.output_len()];
        let time = Tick(12).into();
        out[6] = 1.0;
        batch.evaluate_flat(&doc, time, &mut out).unwrap();
        let identity = [0.0, 0.0, 0.0, 1.0];
        let orientation = evaluate_euler_group_to_quat(&doc, euler, time, None).unwrap();
        assert_eq!(
            out[..10]
                .iter()
                .copied()
                .map(f64::to_bits)
                .collect::<Vec<_>>(),
            [6.0, 5.0, 15.5]
                .into_iter()
                .chain(quat_slerp(identity, orientation, 0.25))
                .chain([0.0; 3])
                .map(f64::to_bits)
                .collect::<Vec<_>>()
        );
        for requests in [&direct, &blended] {
            batch.compile_into(&doc, requests).unwrap();
            let evaluate = allocation_counter::measure(|| {
                for tick in 8..65 {
                    out.fill(0.0);
                    out[6] = 1.0;
                    batch
                        .evaluate_flat(&doc, Tick(tick).into(), &mut out)
                        .unwrap();
                }
            });
            assert_eq!(evaluate.bytes_total, 0);
            assert_eq!(evaluate.count_total, 0);
        }
    }
}
