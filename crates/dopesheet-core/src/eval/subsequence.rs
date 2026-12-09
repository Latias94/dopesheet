//! Composition across host-resolved child timeline documents.

use alloc::vec::Vec;
use core::ops::ControlFlow;

use crate::error::{CoreError, Result};
use crate::id::{ClipId, DocId, PayloadId, TrackId};
use crate::model::{TimelineDoc, TrackKind};
use crate::time::TickReal;

pub use crate::id::{SubSequenceBinding, SubSequenceConfig, SubSequenceRef, SubSequenceResolver};

use super::clip_eval::{ActiveClipSample, active_clips, saturating_lap};
use super::curve_eval::evaluate_curve_at;
use super::events::{
    ClipSourceMap, DEFAULT_MAX_EVENT_LAPS, DirectedRange, EvalInterval, EventHit, EventTracks,
    JumpEventPolicy, LapBudget, SourceTime, Traversal, TraversalMode, TraversalPart, shift_time,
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
}

struct Ancestors {
    docs: [DocId; MAX_DEPTH],
    depth: usize,
    limit: usize,
}

impl Ancestors {
    fn new(config: SubSequenceConfig) -> Self {
        Self {
            docs: [DocId(0); MAX_DEPTH],
            depth: 0,
            limit: usize::from(config.max_depth).min(MAX_DEPTH),
        }
    }

    fn descend<T>(
        &mut self,
        parent: DocId,
        child: DocId,
        visit: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        if child == parent || self.docs[..self.depth].contains(&child) {
            return Err(CoreError::CycleDetected);
        }
        if self.depth == self.limit {
            return Err(CoreError::CapacityExceeded {
                required: self.depth + 1,
                available: self.limit,
            });
        }
        self.docs[self.depth] = parent;
        self.depth += 1;
        let result = visit(self);
        self.depth -= 1;
        result
    }
}

#[derive(Clone, Copy)]
struct TimeScale {
    numerator: i128,
    denominator: i128,
}

impl TimeScale {
    fn between(parent: &TimelineDoc, child: &TimelineDoc) -> Self {
        Self {
            numerator: i128::from(child.timebase().ticks_per_second),
            denominator: i128::from(parent.timebase().ticks_per_second),
        }
    }

    const fn inverse(self) -> Self {
        Self {
            numerator: self.denominator,
            denominator: self.numerator,
        }
    }

    fn scale(self, time: TickReal) -> Result<(TickReal, i128)> {
        if self.numerator == self.denominator {
            return Ok((time, 0));
        }
        // Divide the wide coordinate first. The remainder times the new rate is
        // bounded by the product of two positive i64 rates.
        let raw = time.raw_q64_64();
        let fraction = (raw % self.denominator) * self.numerator;
        let whole = (raw / self.denominator)
            .checked_mul(self.numerator)
            .and_then(|value| value.checked_add(fraction / self.denominator))
            .ok_or(CoreError::ArithmeticOverflow)?;
        Ok((TickReal(whole), fraction % self.denominator))
    }

    fn bound(self, time: TickReal, round_up: bool, closed: bool) -> Result<(TickReal, bool)> {
        let (time, remainder) = self.scale(time)?;
        if remainder == 0 {
            return Ok((time, closed));
        }
        let adjustment = if round_up {
            i128::from(remainder > 0)
        } else {
            -i128::from(remainder < 0)
        };
        let time = time
            .checked_add(TickReal(adjustment))
            .ok_or(CoreError::ArithmeticOverflow)?;
        Ok((time, true))
    }

    fn project(self, range: DirectedRange) -> Result<Option<DirectedRange>> {
        if range.start == range.end {
            let (time, _) = self.scale(range.start)?;
            return Ok(Some(DirectedRange::point(time)));
        }
        let reverse = range.reverse();
        // Round inwards and include a rounded boundary. The exact fractional
        // endpoint lies outside that boundary, even if the endpoint was open.
        let (start, start_closed) = self.bound(range.start, !reverse, range.start_closed)?;
        let (end, end_closed) = self.bound(range.end, reverse, range.end_closed)?;
        let projected = DirectedRange {
            start,
            end,
            start_closed,
            end_closed,
        };
        Ok(
            (!projected.is_empty() && (start == end || projected.reverse() == reverse))
                .then_some(projected),
        )
    }
}

fn resolve<'a>(
    resolver: &'a impl SubSequenceResolver,
    parent: &TimelineDoc,
    payload: PayloadId,
) -> Option<&'a TimelineDoc> {
    resolver.resolve(SubSequenceRef {
        scope_doc_id: parent.doc_id(),
        target_key: payload,
    })
}

fn clip_tracks<'a>(
    doc: &'a TimelineDoc,
    selected: Option<&'a [TrackId]>,
) -> impl Iterator<Item = TrackId> + 'a {
    let discovered = selected.is_none().then(|| {
        doc.tracks()
            .filter_map(|(id, entry)| matches!(entry.kind(), TrackKind::Clip(_)).then_some(id))
    });
    selected
        .unwrap_or_default()
        .iter()
        .copied()
        .chain(discovered.into_iter().flatten())
}

/// Evaluates scalar bindings in resolved children against the incoming base values.
///
/// The root track slice selects clip tracks at the root. Children use their own clip
/// tracks in document order. A binding applies where its handle identifies a scalar
/// track in a child. Unresolved payloads contribute the incoming base. Overlapping
/// branches on one track share that track's incoming base and are blended together.
/// The depth limit counts child edges and is capped at 16.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_subsequence_curves(
    root: &TimelineDoc,
    resolver: &impl SubSequenceResolver,
    clip_tracks: &[TrackId],
    bindings: &[SubSequenceBinding],
    time: TickReal,
    config: SubSequenceConfig,
    base_values: &[f64],
    out_values: &mut [f64],
) -> Result<()> {
    if base_values.len() != out_values.len() {
        return Err(CoreError::InvariantViolation(
            "sub-sequence base and output lengths differ",
        ));
    }
    if bindings
        .iter()
        .any(|binding| binding.output_slot >= out_values.len())
    {
        return Err(CoreError::InvalidHandle("sub-sequence output slot"));
    }
    out_values.copy_from_slice(base_values);
    let evaluation = CurveComposition { resolver, bindings };
    let result = evaluation.mix(
        root,
        Some(clip_tracks),
        time,
        &mut Ancestors::new(config),
        out_values,
    );
    if result.is_err() {
        out_values.copy_from_slice(base_values);
    }
    result
}

struct CurveComposition<'a, R> {
    resolver: &'a R,
    bindings: &'a [SubSequenceBinding],
}

impl<R: SubSequenceResolver> CurveComposition<'_, R> {
    fn mix(
        &self,
        doc: &TimelineDoc,
        selected: Option<&[TrackId]>,
        time: TickReal,
        ancestors: &mut Ancestors,
        values: &mut [f64],
    ) -> Result<()> {
        let mut scratch = [Vec::new(), Vec::new()];
        for track in clip_tracks(doc, selected) {
            let mut weights = [0.0; 2];
            for ((sample, branch), weight) in active_clips(doc, track, time)?
                .into_iter()
                .zip(&mut scratch)
                .zip(&mut weights)
            {
                let Some(sample) = sample else { continue };
                let Some(child) = resolve(self.resolver, doc, sample.payload) else {
                    continue;
                };
                ancestors.descend(doc.doc_id(), child.doc_id(), |ancestors| {
                    let (child_time, _) =
                        TimeScale::between(doc, child).scale(sample.source_time)?;
                    branch.clear();
                    branch.extend_from_slice(values);
                    for binding in self.bindings {
                        if child
                            .track(binding.child_track)
                            .is_some_and(|entry| matches!(entry.kind(), TrackKind::Curve(_)))
                        {
                            branch[binding.output_slot] =
                                evaluate_curve_at(child, binding.child_track, child_time, None)?;
                        }
                    }
                    self.mix(child, None, child_time, ancestors, branch)
                })?;
                *weight = sample.blend_weight;
            }
            blend_branches(values, &scratch, weights);
        }
        Ok(())
    }
}

#[allow(clippy::float_cmp)] // Preserve exact single-branch overrides.
fn blend_branches(values: &mut [f64], branches: &[Vec<f64>; 2], weights: [f64; 2]) {
    let total = weights[0] + weights[1];
    if total == 0.0 {
        return;
    }
    for (index, &weight) in weights.iter().enumerate() {
        if weight == 1.0 && weights[1 - index] == 0.0 {
            values.copy_from_slice(&branches[index]);
            return;
        }
    }
    for (slot, value) in values.iter_mut().enumerate() {
        let mut mixed = if total == 1.0 {
            0.0
        } else {
            (1.0 - total) * *value
        };
        for (branch, weight) in branches.iter().zip(weights) {
            if weight != 0.0 {
                mixed += weight * branch[slot];
            }
        }
        *value = mixed;
    }
}

/// Replaces the output with resolved active child clips. Root tracks are visited in
/// caller order and child tracks in document order. Unresolved payloads are skipped.
pub fn sample_subsequence_clips(
    root: &TimelineDoc,
    resolver: &impl SubSequenceResolver,
    clip_tracks: &[TrackId],
    time: TickReal,
    config: SubSequenceConfig,
    out_samples: &mut Vec<SubSequenceClipSample>,
) -> Result<()> {
    out_samples.clear();
    let result = ClipComposition {
        resolver,
        out: out_samples,
    }
    .sample(
        root,
        Some(clip_tracks),
        time,
        1.0,
        &mut Ancestors::new(config),
    );
    if result.is_err() {
        out_samples.clear();
    }
    result
}

struct ClipComposition<'a, R> {
    resolver: &'a R,
    out: &'a mut Vec<SubSequenceClipSample>,
}

impl<R: SubSequenceResolver> ClipComposition<'_, R> {
    fn sample(
        &mut self,
        doc: &TimelineDoc,
        selected: Option<&[TrackId]>,
        time: TickReal,
        weight: f64,
        ancestors: &mut Ancestors,
    ) -> Result<()> {
        for track in clip_tracks(doc, selected) {
            for clip in active_clips(doc, track, time)?.into_iter().flatten() {
                let Some(child) = resolve(self.resolver, doc, clip.payload) else {
                    continue;
                };
                ancestors.descend(doc.doc_id(), child.doc_id(), |ancestors| {
                    let (child_time, _) = TimeScale::between(doc, child).scale(clip.source_time)?;
                    let blend_weight = weight * clip.blend_weight;
                    self.out.push(SubSequenceClipSample {
                        parent_doc_id: doc.doc_id(),
                        parent_track: track,
                        child_doc_id: child.doc_id(),
                        depth: ancestors.depth,
                        clip,
                        child_time,
                        blend_weight,
                    });
                    self.sample(child, None, child_time, blend_weight, ancestors)
                })?;
            }
        }
        Ok(())
    }
}

/// Replaces the output with events from all resolved children touched by the step.
///
/// Clip placement is half-open and the step retains its direction and edge ownership
/// through warps, loops, and timebase changes. Hits are sorted in root traversal order,
/// with discovery order retained at equal root times. The call shares a budget of
/// 4,096 playback and media lap entries over the entire traversal.
pub fn sample_subsequence_events(
    root: &TimelineDoc,
    resolver: &impl SubSequenceResolver,
    clip_tracks: &[TrackId],
    interval: EvalInterval,
    config: SubSequenceConfig,
    out_events: &mut Vec<SubSequenceEventHit>,
) -> Result<()> {
    out_events.clear();
    let traversal = Traversal::new(interval)?;
    for &track in clip_tracks {
        root.clip_track(track)?;
    }
    let mut composition = EventComposition {
        resolver,
        out: out_events,
        jump_policy: interval.jump_policy,
    };
    let mut ancestors = Ancestors::new(config);
    let mut budget = LapBudget::new(DEFAULT_MAX_EVENT_LAPS);
    let mut visit = |part: TraversalPart| {
        let mut root_time_at = |time| shift_time(time, traversal.lap_offset(part.lap));
        let mut step = EventStep {
            ancestors: &mut ancestors,
            budget: &mut budget,
            root_time_at: &mut root_time_at,
            mode: interval.mode,
        };
        if traversal.window.is_some() && interval.mode == TraversalMode::Advance {
            step.budget.enter_lap()?;
        }
        composition.visit(root, Some(clip_tracks), part, &mut step)
    };
    let result = if interval.mode == TraversalMode::Seek {
        visit(traversal.seek_part())
    } else {
        traversal.parts().try_for_each(visit)
    };
    if result.is_err() {
        out_events.clear();
    } else {
        out_events.sort_by(|left, right| {
            let order = left.event.timeline_time.cmp(&right.event.timeline_time);
            if traversal.reverse {
                order.reverse()
            } else {
                order
            }
        });
    }
    result
}

struct EventComposition<'a, R> {
    resolver: &'a R,
    out: &'a mut Vec<SubSequenceEventHit>,
    jump_policy: JumpEventPolicy,
}

struct EventStep<'a, 'time> {
    ancestors: &'a mut Ancestors,
    budget: &'a mut LapBudget,
    root_time_at: &'a mut SourceTime<'time>,
    mode: TraversalMode,
}

impl<R: SubSequenceResolver> EventComposition<'_, R> {
    fn visit(
        &mut self,
        doc: &TimelineDoc,
        selected: Option<&[TrackId]>,
        part: TraversalPart,
        step: &mut EventStep<'_, '_>,
    ) -> Result<()> {
        if part.range.is_empty() {
            return Ok(());
        }
        let bounds = part.range.ascending();
        for id in clip_tracks(doc, selected) {
            let track = doc.clip_track(id)?;
            for index in track.intersecting_indices(bounds.start, bounds.end) {
                let clip = doc
                    .clip(track.clips()[index])
                    .ok_or(CoreError::InvalidHandle("clip"))?;
                let placement = clip.range()?;
                let Some(range) = part.range.intersect_half_open(placement) else {
                    continue;
                };
                let Some(child) = resolve(self.resolver, doc, clip.payload) else {
                    continue;
                };
                let offset = -i128::from(clip.start.0);
                let local = TraversalPart {
                    lap: part.lap,
                    range: DirectedRange {
                        start: shift_time(range.start, offset)?,
                        end: shift_time(range.end, offset)?,
                        ..range
                    },
                    from_exclusive_end: range.start == placement.end().into()
                        || (part.from_exclusive_end && range.start == part.range.start),
                };
                let map = ClipSourceMap::new(doc, clip)?;
                let EventStep {
                    ancestors,
                    budget,
                    root_time_at,
                    mode,
                } = step;
                ancestors.descend(doc.doc_id(), child.doc_id(), |ancestors| {
                    let parent = ParentClip {
                        doc_id: doc.doc_id(),
                        clip_id: clip.id,
                        scale: TimeScale::between(doc, child),
                    };
                    self.visit_child(
                        child,
                        parent,
                        &map,
                        local,
                        &mut EventStep {
                            ancestors,
                            budget,
                            root_time_at,
                            mode: *mode,
                        },
                    )
                })?;
            }
        }
        Ok(())
    }

    fn visit_child(
        &mut self,
        child: &TimelineDoc,
        parent: ParentClip,
        map: &ClipSourceMap<'_>,
        local: TraversalPart,
        step: &mut EventStep<'_, '_>,
    ) -> Result<()> {
        let tracks: Vec<_> = child
            .tracks()
            .filter_map(|(id, entry)| {
                matches!(entry.kind(), TrackKind::Discrete(_) | TrackKind::Marker(_)).then_some(id)
            })
            .collect();
        let events = EventTracks::new(child, &tracks)?;
        map.visit(
            local,
            step.mode,
            self.jump_policy,
            step.budget,
            &mut |piece, parent_time_at, budget| {
                let Some(range) = parent.scale.project(piece.range)? else {
                    return Ok(ControlFlow::Continue(()));
                };
                let mut root_time_at = |target| {
                    let source = if piece.range.start == piece.range.end {
                        piece.range.start
                    } else {
                        let bounds = piece.range.ascending();
                        let (source, _) =
                            parent
                                .scale
                                .inverse()
                                .bound(target, !piece.range.reverse(), true)?;
                        source.clamp(bounds.start, bounds.end)
                    };
                    (step.root_time_at)(parent_time_at(source)?)
                };
                let lap = piece.lap.map_or(local.lap, saturating_lap);
                let mut emit = |event| {
                    self.out.push(SubSequenceEventHit {
                        doc_id: child.doc_id(),
                        parent_doc_id: parent.doc_id,
                        clip_id: parent.clip_id,
                        depth: step.ancestors.depth,
                        event,
                    });
                    ControlFlow::Continue(())
                };
                let _ = if piece.mode == TraversalMode::Seek {
                    events.seek(range.end, root_time_at(range.end)?, lap, &mut emit)
                } else {
                    events.advance(range, lap, |tick| root_time_at(tick.into()), &mut emit)?
                };
                let from_exclusive_end =
                    piece.from_exclusive_end && parent.scale.scale(piece.range.start)?.1 == 0;
                self.visit(
                    child,
                    None,
                    TraversalPart {
                        lap,
                        range,
                        from_exclusive_end,
                    },
                    &mut EventStep {
                        ancestors: step.ancestors,
                        budget,
                        root_time_at: &mut root_time_at,
                        mode: piece.mode,
                    },
                )?;
                Ok(ControlFlow::Continue(()))
            },
        )
        .map(|_| ())
    }
}

#[derive(Clone, Copy)]
struct ParentClip {
    doc_id: DocId,
    clip_id: ClipId,
    scale: TimeScale,
}
