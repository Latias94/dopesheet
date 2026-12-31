//! Marker mirrors and shared placement lease bookkeeping.
#[cfg(feature = "nle")]
use super::placements::PreviewClipTrack;
use super::{
    CoreError, EditDelta, EditOp, LeaseId, LocalEditIntent, Marker, MarkerId, MarkerTrack,
    MultiPreview, PreviewWorkspace, ReadView, Result, SessionId, Tick, TickRange, TimelineDoc,
    TrackId, TrackKind, Vec,
};
#[cfg(feature = "nle")]
use crate::model::{Clip, CrossfadeEdge};

#[derive(Debug)]
pub(super) struct PreviewMarkerTrack {
    pub(super) track: TrackId,
    projected: MarkerTrack,
    // Sorted by handle so rebuilding the time index never moves label storage.
    pub(super) values: Vec<(MarkerId, Marker)>,
    pub(super) selected: Vec<(usize, TickRange, TickRange)>,
}
impl PreviewMarkerTrack {
    fn capture(doc: &TimelineDoc, track: TrackId, ids: &[MarkerId]) -> Result<Self> {
        let projected = doc
            .resolve_marker_track(track, ReadView::Committed)?
            .clone();
        let mut values = projected
            .markers
            .iter()
            .map(|&id| (id, doc.marker(id).expect("indexed marker").clone()))
            .collect::<Vec<_>>();
        values.sort_unstable_by_key(|p| p.0);
        let mut selected = Vec::with_capacity(ids.len());
        for &id in ids {
            let i = values
                .binary_search_by_key(&id, |p| p.0)
                .map_err(|_| CoreError::InvalidHandle("marker on track"))?;
            let range = values[i].1.range;
            selected.push((i, range, range));
        }
        selected.sort_unstable_by_key(|p| p.0);
        if selected.windows(2).any(|w| w[0].0 == w[1].0) {
            return Err(CoreError::EditRejected("duplicate marker"));
        }
        Ok(Self {
            track,
            projected,
            values,
            selected,
        })
    }
    fn publish(&mut self) {
        for &(i, _, next) in &self.selected {
            self.values[i].1.range = next;
        }
        let range = |id| {
            self.values[self
                .values
                .binary_search_by_key(&id, |p| p.0)
                .expect("indexed marker")]
            .1
            .range
        };
        let p = &mut self.projected;
        p.markers
            .sort_unstable_by_key(|&id| (range(id).start(), id));
        p.has_ranges = false;
        let mut max = Tick::MIN;
        for (&id, end) in p.markers.iter().zip(&mut p.max_end) {
            let r = range(id);
            p.has_ranges |= !r.is_empty();
            max = max.max(r.end());
            *end = max;
        }
    }
    pub(super) fn append_delta(&self, doc: &TimelineDoc, delta: &mut EditDelta) -> Result<()> {
        let track = self.track;
        doc.ensure_track_editable(track)?;
        let before = delta.forward_ops.len();
        for &(i, begin, _) in &self.selected {
            let (id, marker) = &self.values[i];
            if marker.range != begin {
                delta.forward_ops.push(EditOp::ReplaceMarker {
                    track,
                    id: *id,
                    marker: marker.clone(),
                });
            }
        }
        if before != delta.forward_ops.len() {
            delta.dirty_tracks.push(track);
        }
        Ok(())
    }
}

impl PreviewWorkspace {
    pub(crate) fn marker_track(&self, track: TrackId) -> Option<&MarkerTrack> {
        Some(
            &self
                .multi()?
                .markers
                .iter()
                .find(|p| p.track == track)?
                .projected,
        )
    }
    pub(crate) fn marker(&self, id: MarkerId) -> Option<&Marker> {
        self.multi()?.markers.iter().find_map(|p| {
            p.values
                .binary_search_by_key(&id, |p| p.0)
                .ok()
                .map(|i| &p.values[i].1)
        })
    }
}
impl TimelineDoc {
    pub fn begin_marker_lease(
        &mut self,
        owner: SessionId,
        targets: &[(TrackId, Vec<MarkerId>)],
    ) -> Result<LeaseId> {
        if targets.iter().any(|(_, ids)| ids.is_empty()) {
            return Err(CoreError::EditRejected("empty marker selection"));
        }
        self.begin_placements(
            owner,
            targets.iter().map(|(t, ids)| (*t, ids.as_slice())),
            false,
        )
    }
    pub(super) fn begin_placements<'a>(
        &mut self,
        owner: SessionId,
        targets: impl Iterator<Item = (TrackId, &'a [MarkerId])>,
        reflow: bool,
    ) -> Result<LeaseId> {
        if self.preview.active.is_some() {
            return Err(CoreError::LeaseAlreadyActive);
        }
        let mut multi = MultiPreview {
            reflow,
            ..Default::default()
        };
        let mut bytes = 0usize;
        let mut seen = super::super::BTreeSet::new();
        for (track, ids) in targets {
            self.ensure_track_editable(track)?;
            if !seen.insert(track) {
                return Err(CoreError::EditRejected("duplicate placement track"));
            }
            let kind = self.require_track(track)?.kind();
            bytes = bytes.saturating_add(1024).saturating_add(match kind {
                TrackKind::Marker(m) => m.markers.iter().fold(0usize, |n, &id| {
                    n.saturating_add(256)
                        .saturating_add(self.marker(id).expect("indexed marker").label.len())
                }),
                #[cfg(feature = "nle")]
                TrackKind::Clip(c) if reflow => c
                    .clips
                    .len()
                    .saturating_mul(4 * (size_of::<Clip>() + size_of::<CrossfadeEdge>() + 64)),
                _ => return Err(CoreError::TrackKindMismatch { track }),
            });
            let available = self.preview.limits.max_mirror_bytes;
            if bytes > available {
                return Err(CoreError::CapacityExceeded {
                    required: bytes,
                    available,
                });
            }
            match kind {
                TrackKind::Marker(m) => {
                    if ids.len() > m.markers.len() {
                        return Err(CoreError::EditRejected("too many markers"));
                    }
                    multi.markers.push(PreviewMarkerTrack::capture(
                        self,
                        track,
                        if reflow { m.markers() } else { ids },
                    )?);
                }
                #[cfg(feature = "nle")]
                TrackKind::Clip(c) => {
                    multi.clips.push(PreviewClipTrack::capture(self, track, c)?);
                }
                _ => unreachable!(),
            }
        }
        if seen.is_empty() {
            return Err(CoreError::EditRejected("empty placement selection"));
        }
        self.attach_multi(owner, &[], LocalEditIntent::default(), multi, bytes)
    }

    pub fn update_marker_lease(
        &mut self,
        lease: LeaseId,
        mut edit: impl FnMut(TrackId, MarkerId, TickRange) -> Result<TickRange>,
    ) -> Result<()> {
        self.validate_lease(lease)?;
        let seq = self.next_preview_seq()?;
        let m = self
            .preview
            .active
            .as_mut()
            .expect("validated lease")
            .multi
            .as_mut()
            .filter(|m| !m.reflow && !m.markers.is_empty())
            .ok_or(CoreError::EditRejected("expected marker lease"))?;
        for p in &mut m.markers {
            for (i, begin, next) in &mut p.selected {
                *next = edit(p.track, p.values[*i].0, *begin)?;
            }
        }
        self.publish_placements(seq);
        Ok(())
    }
    pub(super) fn publish_placements(&mut self, seq: u64) {
        let m = self
            .preview
            .active
            .as_mut()
            .expect("validated lease")
            .multi
            .as_mut()
            .expect("placement lease");
        for p in &mut m.markers {
            p.publish();
        }
        #[cfg(feature = "nle")]
        for p in &mut m.clips {
            p.publish();
        }
        let scope = self.preview.scope.as_mut().expect("placement scope");
        scope.dirty_tracks.clear();
        m.mark(scope, seq);
        self.preview_seq = seq;
    }
}
