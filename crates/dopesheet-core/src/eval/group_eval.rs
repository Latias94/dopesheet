//! Compiled sampling of semantic groups of scalar channels.

use alloc::vec::Vec;

use super::curve_eval::{CurveSources, WriteLayout};
use super::playback::{PlanMeta, check_capacity, plan_accessors};
use super::{BatchTracks, EvalPolicy, PlaybackParams, PlaybackRequirements, PlaybackScratch};
use crate::curve::{AngleUnit, EulerOrder, euler_to_quat, lerp, quat_slerp};
use crate::error::{CoreError, Result};
use crate::id::ChannelGroupId;
use crate::model::{ChannelGroup, TimelineDoc};
use crate::time::TickReal;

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
struct GroupWrite {
    layout: GroupOutputLayout,
    axes: [usize; 4],
    euler: Option<(EulerOrder, AngleUnit)>,
    weight: f64,
    enabled: u8,
    solo: u8,
}

impl GroupWrite {
    #[allow(clippy::float_cmp)]
    fn write(self, values: &[f64], weight: f64, solo: bool, out: &mut [f64]) {
        let mask = if solo { self.solo } else { self.enabled };
        if weight == 0.0 || mask == 0 {
            return;
        }
        let dst = &mut out[self.layout.offset..][..self.layout.width];
        if let Some((order, unit)) = self.euler {
            let [x, y, z, _] = self.axes;
            let value = euler_to_quat([values[x], values[y], values[z]], order, unit);
            if weight == 1.0 {
                dst.copy_from_slice(&value);
            } else {
                let [x, y, z, w] = *dst else {
                    unreachable!("Euler output width")
                };
                dst.copy_from_slice(&quat_slerp([x, y, z, w], value, weight));
            }
        } else {
            for (index, component) in dst.iter_mut().enumerate() {
                if mask & (1 << index) != 0 {
                    let value = values[self.axes[index]];
                    *component = if weight == 1.0 {
                        value
                    } else {
                        lerp(*component, value, weight)
                    };
                }
            }
        }
    }
}

/// Packed vector and color components follow their individual axis flags.
/// Euler rotations are atomic. A blocked axis disables the rotation, and
/// solo on any enabled axis selects the whole rotation.
#[derive(Clone, Debug)]
pub struct CompiledGroupPlan {
    meta: Option<PlanMeta>,
    sources: CurveSources,
    layout: WriteLayout,
    groups: Vec<GroupWrite>,
    output_len: usize,
    active_sources: usize,
}

impl CompiledGroupPlan {
    plan_accessors!();

    const fn empty() -> Self {
        Self {
            meta: None,
            sources: CurveSources::new(),
            layout: WriteLayout::Blend,
            groups: Vec::new(),
            output_len: 0,
            active_sources: 0,
        }
    }

    pub fn compile(doc: &TimelineDoc, requests: &[GroupEvalRequest]) -> Result<Self> {
        Self::compile_with_policy(doc, requests, EvalPolicy::playback())
    }

    pub fn compile_with_policy(
        doc: &TimelineDoc,
        requests: &[GroupEvalRequest],
        policy: EvalPolicy,
    ) -> Result<Self> {
        let mut plan = Self::empty();
        plan.build(doc, requests, policy, &mut BatchTracks::new())?;
        Ok(plan)
    }

    pub fn output_layout(&self, index: usize) -> Option<GroupOutputLayout> {
        self.meta?;
        self.groups.get(index).map(|group| group.layout)
    }

    #[allow(clippy::float_cmp)] // Only full-weight vectors support bitwise gather.
    fn build(
        &mut self,
        doc: &TimelineDoc,
        requests: &[GroupEvalRequest],
        policy: EvalPolicy,
        tracks: &mut BatchTracks,
    ) -> Result<()> {
        self.meta = None;
        self.output_len = 0;
        self.groups.clear();
        self.active_sources = 0;
        for request in requests {
            let group = doc
                .channel_group(request.group)
                .ok_or(CoreError::InvalidHandle("channel group"))?;
            if !request.weight.is_finite() {
                return Err(CoreError::NonFiniteOrOutOfDomain("group blend weight"));
            }
            for &track in group.tracks() {
                doc.curve_track(track)?;
            }
        }
        let groups = requests
            .iter()
            .map(|r| doc.channel_group(r.group).expect("validated group"));
        let static_solo = policy.static_solo(
            doc,
            groups
                .clone()
                .flat_map(|group| group.tracks().iter().copied()),
            tracks,
        );
        let mut default_solo = static_solo;
        tracks.clear();
        let mut offset = 0_usize;
        for (request, group) in requests.iter().zip(groups) {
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
            let mut enabled = 0;
            let mut solo = 0;
            for (index, &track) in group.tracks().iter().enumerate() {
                let eligibility = policy.eligibility(doc, track);
                if !eligibility.blocked {
                    axes[index] = tracks.intern(track);
                    enabled |= 1 << index;
                    if eligibility.solo_eligible {
                        solo |= 1 << index;
                    }
                }
            }
            if euler.is_some() && enabled != 0b111 {
                enabled = 0;
                solo = 0;
            }
            let weight = request.weight.clamp(0.0, 1.0);
            default_solo |= solo != 0 && weight != 0.0;
            self.groups.push(GroupWrite {
                layout,
                axes,
                euler,
                weight,
                enabled,
                solo,
            });
        }
        self.sources.compile(doc, &tracks.tracks);
        tracks.clear();
        for group in &self.groups {
            if group.weight == 0.0 {
                continue;
            }
            let mask = if default_solo && (group.euler.is_none() || group.solo == 0) {
                group.solo
            } else {
                group.enabled
            };
            for (index, axis) in group.axes.iter().enumerate() {
                if mask & (1 << index) != 0 {
                    tracks.intern(self.sources.tracks[*axis]);
                }
            }
        }
        self.active_sources = tracks.tracks.len();
        self.layout = if !default_solo
            && self.groups.iter().all(|group| {
                group.euler.is_none()
                    && group.weight == 1.0
                    && group.enabled.count_ones() as usize == group.layout.width
            }) {
            WriteLayout::Gather
        } else {
            WriteLayout::Blend
        };
        self.output_len = offset;
        let req =
            PlaybackRequirements::scalar(self.sources.tracks.len(), requests.len(), 0, offset);
        self.meta = Some(PlanMeta::new(doc, policy, req, static_solo)?);
        Ok(())
    }

    /// Writes packed components in place, preserving disabled components bit for bit.
    pub fn evaluate(
        &self,
        doc: &TimelineDoc,
        params: PlaybackParams<'_>,
        scratch: &mut PlaybackScratch,
        out: &mut [f64],
    ) -> Result<()> {
        let meta = self.metadata()?;
        meta.validate(doc)?;
        check_capacity(self.output_len, out.len())?;
        meta.bind(doc, params, scratch)?;
        self.sources
            .sample(doc, params, &mut scratch.spans, &mut scratch.values);
        if self.layout == WriteLayout::Gather && params.weights.is_none() && !scratch.solo {
            for group in &self.groups {
                let dst = &mut out[group.layout.offset..][..group.layout.width];
                for (component, axis) in dst.iter_mut().zip(group.axes) {
                    *component = scratch.values[axis];
                }
            }
            return Ok(());
        }
        for (index, group) in self.groups.iter().enumerate() {
            let weight = params.weight(index, group.weight).clamp(0.0, 1.0);
            scratch.weights[index] = weight;
            scratch.solo |= group.solo != 0 && weight != 0.0;
        }
        for (group, &weight) in self.groups.iter().zip(&scratch.weights) {
            group.write(&scratch.values, weight, scratch.solo, out);
        }
        Ok(())
    }
}

/// Single-owner group player using the playback policy by default.
#[derive(Clone, Debug)]
pub struct CompiledGroupBatch {
    plan: CompiledGroupPlan,
    builder: BatchTracks,
    scratch: PlaybackScratch,
}

impl Default for CompiledGroupBatch {
    fn default() -> Self {
        Self::new()
    }
}

impl CompiledGroupBatch {
    pub const fn new() -> Self {
        Self {
            plan: CompiledGroupPlan::empty(),
            builder: BatchTracks::new(),
            scratch: PlaybackScratch::new(),
        }
    }

    /// Borrows the current immutable plan after a successful compilation.
    pub fn plan(&self) -> Option<&CompiledGroupPlan> {
        self.plan.meta.map(|_| &self.plan)
    }

    pub fn is_valid_for(&self, doc: &TimelineDoc) -> bool {
        self.plan.is_valid_for(doc)
    }

    pub const fn output_len(&self) -> usize {
        self.plan.output_len
    }

    pub fn output_layout(&self, index: usize) -> Option<GroupOutputLayout> {
        self.plan.output_layout(index)
    }

    pub fn unique_track_count(&self) -> usize {
        self.plan.active_sources
    }

    /// Compiles scalar axes in request order, including their modifiers.
    /// A failed compilation leaves the player uncompiled.
    pub fn compile_into(&mut self, doc: &TimelineDoc, requests: &[GroupEvalRequest]) -> Result<()> {
        self.compile_with_policy(doc, requests, EvalPolicy::playback())
    }

    pub fn compile_with_policy(
        &mut self,
        doc: &TimelineDoc,
        requests: &[GroupEvalRequest],
        policy: EvalPolicy,
    ) -> Result<()> {
        self.plan.build(doc, requests, policy, &mut self.builder)?;
        self.scratch
            .prepare(&self.plan.requirements())
            .inspect_err(|_| self.plan.meta = None)
    }

    /// Writes packed components in request order. Intermediate weights blend
    /// from the current output. Euler outputs use shortest-arc slerp and require
    /// a unit quaternion in the destination when blending.
    pub fn evaluate_flat(
        &mut self,
        doc: &TimelineDoc,
        time: TickReal,
        out: &mut [f64],
    ) -> Result<()> {
        self.plan
            .evaluate(doc, PlaybackParams::new(time), &mut self.scratch, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curve::{CurveModifier, EasingSpec, KeyTangent, quat_dot};
    use crate::curve::{Extrapolation, Interpolation};
    use crate::eval::evaluate_curve_at;
    use crate::eval::evaluate_euler_group_to_quat;
    use crate::model::CurveTrack;
    use crate::model::{CurveKey, TrackFlags, TrackKind, TrackProperties};
    use crate::{DocId, Tick, TrackId};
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
        batch
            .compile_with_policy(&doc, &requests, crate::eval::EvalPolicy::raw())
            .unwrap();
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
