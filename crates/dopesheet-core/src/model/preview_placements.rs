//! Indexed placement mirrors. Only ranges and preallocated clip frames change during Live.
use super::{
    CoreError, LeaseId, MarkerId, PreviewWorkspace, Result, SessionId, Tick, TickRange,
    TimelineDoc, TrackId, Vec,
};
use crate::model::{Clip, ClipTrack, CrossfadeEdge};
use crate::model::{ClipPlacementPolicy, TransitionEnvelope};
use crate::nle::{CrossfadeEditPolicy, project_transition_envelope_for_placement};
use crate::{ClipId, TransitionId};

#[derive(Debug)]
pub(super) struct PreviewClipTrack {
    pub(super) track: TrackId,
    current: ClipFrame,
    staged: ClipFrame,
}
#[derive(Debug)]
struct ClipFrame {
    projected: ClipTrack,
    values: Vec<Clip>,
    edges: Vec<CrossfadeEdge>,
}
impl PreviewClipTrack {
    pub(super) fn capture(doc: &TimelineDoc, track: TrackId, c: &ClipTrack) -> Result<Self> {
        let mut current = ClipFrame::new(c);
        current.values.extend(
            c.clips
                .iter()
                .map(|&id| doc.clip(id).expect("indexed clip").clone()),
        );
        current.rebuild(doc, track, CrossfadeEditPolicy::default(), &[])?;
        Ok(Self {
            track,
            current,
            staged: ClipFrame::new(c),
        })
    }
    pub(super) fn publish(&mut self) {
        core::mem::swap(&mut self.current, &mut self.staged);
    }
}
impl ClipFrame {
    fn new(track: &ClipTrack) -> Self {
        let n = track.clips.len() * 2;
        let mut projected = ClipTrack::new(track.policy);
        projected.clips.reserve(n);
        projected.starts.reserve(n);
        projected.ends.reserve(n);
        projected.max_end.reserve(n);
        Self {
            projected,
            values: Vec::with_capacity(n),
            edges: Vec::with_capacity(n),
        }
    }
    fn clip(&self, id: ClipId) -> Option<&Clip> {
        self.values
            .binary_search_by_key(&id, |c| c.id)
            .ok()
            .map(|i| &self.values[i])
    }

    fn rebuild(
        &mut self,
        doc: &TimelineDoc,
        track: TrackId,
        policy: CrossfadeEditPolicy,
        origins: &[(ClipId, ClipId)],
    ) -> Result<()> {
        self.values.sort_unstable_by_key(|c| (c.start, c.id));
        let p = &mut self.projected;
        p.clips.clear();
        p.starts.clear();
        p.ends.clear();
        p.max_end.clear();
        self.edges.clear();
        let mut longest: Option<&Clip> = None;
        let mut second_end = Tick::MIN;
        let mut max = Tick::MIN;
        for clip in &self.values {
            let range = clip.validate_placement()?;
            if second_end > clip.start {
                return Err(CoreError::EditRejected("triple clip overlap"));
            }
            if let Some(left) = longest
                && max > clip.start
            {
                if p.policy == ClipPlacementPolicy::StrictNonOverlapping {
                    return Err(CoreError::EditRejected("clip overlap"));
                }
                doc.validate_crossfade_pair(left, clip, None)?;
                let overlap = range
                    .intersection(left.range()?)
                    .expect("overlapping range");
                self.edges.push(project_edge(
                    doc, track, left, clip, overlap, policy, origins,
                )?);
                second_end = max.min(range.end());
            }
            if range.end() > max {
                max = range.end();
                longest = Some(clip);
            }
            p.clips.push(clip.id);
            p.starts.push(clip.start);
            p.ends.push(range.end());
            p.max_end.push(max);
        }
        self.values.sort_unstable_by_key(|c| c.id);
        self.edges
            .sort_unstable_by_key(|e| (e.left_clip, e.right_clip));
        Ok(())
    }
}
fn project_edge(
    doc: &TimelineDoc,
    track: TrackId,
    left: &Clip,
    right: &Clip,
    overlap: TickRange,
    policy: CrossfadeEditPolicy,
    origins: &[(ClipId, ClipId)],
) -> Result<CrossfadeEdge> {
    let origin = |id| {
        origins
            .iter()
            .find_map(|&(new, old)| (new == id).then_some(old))
            .unwrap_or(id)
    };
    let a = origin(left.id);
    let b = origin(right.id);
    let (id, envelope) = if let Some(edge) = doc
        .crossfade(track, a, b)
        .or_else(|| doc.crossfade(track, b, a))
    {
        let first = doc.clip(a).expect("transition clip").range()?;
        let second = doc.clip(b).expect("transition clip").range()?;
        let old = first.intersection(second).expect("transition overlap");
        // A split child retains the original end before translating. Its new
        // start includes the consumed phase and cannot measure the shift.
        let motion = |clip: &Clip, source: ClipId, original: TickRange| -> Result<_> {
            let end = clip.range()?.end().diff_i128(original.end());
            let start = if clip.id == source {
                clip.start.diff_i128(original.start())
            } else {
                end
            };
            Ok(((start != 0, end != 0), if start != 0 { start } else { end }))
        };
        let (l, dl) = motion(left, a, first)?;
        let (r, dr) = motion(right, b, second)?;
        let translation = if dl == dr {
            crate::nle::transition_translation(
                l,
                r,
                old,
                overlap,
                Tick(i64::try_from(dl).map_err(|_| CoreError::ArithmeticOverflow)?),
            )
        } else {
            Tick::ZERO
        };
        let rising = if edge.rising_clip() == a {
            left.id
        } else {
            right.id
        };
        (
            edge.id,
            project_transition_envelope_for_placement(
                edge.envelope,
                old,
                overlap,
                translation,
                rising,
                policy,
            )
            .map_err(|_| CoreError::EditRejected("invalid transition phase"))?,
        )
    } else {
        (
            TransitionId::from_raw(0, 0),
            TransitionEnvelope::from_legacy_curve(
                overlap.duration(),
                crate::model::TransitionCurve::default(),
                right.id,
            )?,
        )
    };
    Ok(CrossfadeEdge {
        id,
        track,
        left_clip: left.id,
        right_clip: right.id,
        envelope,
    })
}

impl PreviewWorkspace {
    fn clip_frame(&self, track: TrackId) -> Option<&ClipFrame> {
        Some(
            &self
                .multi()?
                .clips
                .iter()
                .find(|p| p.track == track)?
                .current,
        )
    }
    pub(crate) fn clip_track(&self, track: TrackId) -> Option<&ClipTrack> {
        Some(&self.clip_frame(track)?.projected)
    }
    pub(crate) fn clip(&self, id: ClipId) -> Option<&Clip> {
        self.multi()?.clips.iter().find_map(|p| p.current.clip(id))
    }
    pub(crate) fn edge(&self, t: TrackId, a: ClipId, b: ClipId) -> Option<&CrossfadeEdge> {
        let edges = &self.clip_frame(t)?.edges;
        edges
            .binary_search_by_key(&(a, b), |e| (e.left_clip, e.right_clip))
            .ok()
            .map(|i| &edges[i])
    }
}

impl TimelineDoc {
    /// Include every clip and marker track affected by the NLE plan.
    pub fn begin_clip_preview_lease(
        &mut self,
        owner: SessionId,
        tracks: &[TrackId],
    ) -> Result<LeaseId> {
        self.begin_placements(owner, tracks.iter().map(|&t| (t, &[][..])), true)
    }
    /// Replace placement overrides from Begin. Unspecified objects revert to committed placement.
    pub fn update_clip_preview_lease(
        &mut self,
        lease: LeaseId,
        clips: &[(TrackId, Clip)],
        markers: &[(MarkerId, TickRange)],
    ) -> Result<()> {
        self.validate_lease(lease)?;
        for (_, clip) in clips {
            self.validate_clip_source_bounds(clip)?;
        }
        self.update_reflow(
            lease,
            clips.iter().map(|(t, c)| (*t, c)),
            markers,
            CrossfadeEditPolicy::default(),
            &[],
        )
    }
    pub(crate) fn update_reflow<'a>(
        &mut self,
        lease: LeaseId,
        clips: impl Iterator<Item = (TrackId, &'a Clip)>,
        markers: &[(MarkerId, TickRange)],
        policy: CrossfadeEditPolicy,
        origins: &[(ClipId, ClipId)],
    ) -> Result<()> {
        self.validate_lease(lease)?;
        let seq = self.next_preview_seq()?;
        let mut m = self
            .preview
            .active
            .as_mut()
            .expect("validated lease")
            .multi
            .take()
            .ok_or(CoreError::EditRejected("expected clip lease"))?;
        let result = (|| {
            if !m.reflow {
                return Err(CoreError::EditRejected("expected clip lease"));
            }
            for p in &mut m.clips {
                p.staged.values.clear();
                p.staged.values.extend(
                    self.clip_track(p.track)?
                        .clips()
                        .iter()
                        .map(|&id| self.clip(id).expect("indexed clip").clone()),
                );
                p.staged.values.sort_unstable_by_key(|c| c.id);
            }
            for (track, c) in clips {
                let p = m
                    .clips
                    .iter_mut()
                    .find(|p| p.track == track)
                    .ok_or(CoreError::InvalidHandle("clip preview track"))?;
                // Only the original prefix participates in lookup. Split children append after it.
                let count = self.clip_track(track)?.clips.len();
                if let Ok(i) = p.staged.values[..count].binary_search_by_key(&c.id, |v| v.id) {
                    p.staged.values[i].clone_from(c);
                } else if origins
                    .iter()
                    .any(|&(new, old)| new == c.id && self.clip_owner(old) == Some(track))
                {
                    p.staged.values.push(c.clone());
                } else {
                    return Err(CoreError::InvalidHandle("clip on track"));
                }
            }
            for p in &mut m.clips {
                p.staged.rebuild(self, p.track, policy, origins)?;
            }
            for p in &mut m.markers {
                for (_, begin, next) in &mut p.selected {
                    *next = *begin;
                }
            }
            for &(id, range) in markers {
                let p = m
                    .markers
                    .iter_mut()
                    .find(|p| Some(p.track) == self.marker_owner(id))
                    .ok_or(CoreError::InvalidHandle("marker preview track"))?;
                let i = p
                    .values
                    .binary_search_by_key(&id, |p| p.0)
                    .map_err(|_| CoreError::InvalidHandle("marker"))?;
                p.selected[i].2 = range;
            }
            Ok(())
        })();
        self.preview.active.as_mut().expect("validated lease").multi = Some(m);
        result?;
        self.publish_placements(seq);
        Ok(())
    }
}
