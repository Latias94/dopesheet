//! Read selection is available to runtime-only hosts too. They never own a lease.
use super::{
    Clip, ClipTrack, CrossfadeEdge, DiscreteTrack, Marker, MarkerTrack, QuatTrack, TimelineDoc,
    TrackKind,
};
use crate::{ClipId, CoreError, LeaseId, MarkerId, Result, TrackId};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ReadView {
    #[default]
    Committed,
    Preview(LeaseId),
    ActivePreview,
}

impl TimelineDoc {
    #[cfg_attr(
        not(feature = "edit"),
        allow(
            clippy::unused_self,
            reason = "runtime-only documents have no lease storage"
        )
    )]
    pub(crate) fn validate_view(&self, view: ReadView) -> Result<()> {
        if let ReadView::Preview(lease) = view {
            #[cfg(feature = "edit")]
            self.validate_lease(lease)?;
            #[cfg(not(feature = "edit"))]
            return Err(CoreError::InvalidLease { lease });
        }
        Ok(())
    }
    #[cfg(feature = "edit")]
    pub(crate) fn timed_gesture(
        &self,
        track: TrackId,
        view: ReadView,
    ) -> Option<(&[crate::time::Tick], &[crate::KeyId])> {
        if view == ReadView::Committed || self.validate_view(view).is_err() {
            return None;
        }
        self.preview()
            .quat(track)
            .map(super::preview::PreviewQuatTrack::gesture_layout)
            .or_else(|| {
                self.preview()
                    .discrete(track)
                    .map(super::preview::PreviewDiscreteTrack::gesture_layout)
            })
    }
    pub fn resolve_quat_track(&self, track: TrackId, view: ReadView) -> Result<&QuatTrack> {
        self.validate_view(view)?;
        #[cfg(feature = "edit")]
        if view != ReadView::Committed
            && let Some(q) = self.preview().quat(track)
        {
            return Ok(q.projected());
        }
        match self.require_track(track)?.kind() {
            TrackKind::Quat(q) => Ok(q),
            _ => Err(CoreError::TrackKindMismatch { track }),
        }
    }
    pub fn resolve_discrete_track(&self, track: TrackId, view: ReadView) -> Result<&DiscreteTrack> {
        self.validate_view(view)?;
        #[cfg(feature = "edit")]
        if view != ReadView::Committed
            && let Some(d) = self.preview().discrete(track)
        {
            return Ok(d.projected());
        }
        match self.require_track(track)?.kind() {
            TrackKind::Discrete(d) => Ok(d),
            _ => Err(CoreError::TrackKindMismatch { track }),
        }
    }
    pub fn resolve_marker_track(&self, track: TrackId, view: ReadView) -> Result<&MarkerTrack> {
        self.validate_view(view)?;
        #[cfg(feature = "edit")]
        if view != ReadView::Committed
            && let Some(m) = self.preview().marker_track(track)
        {
            return Ok(m);
        }
        match self.require_track(track)?.kind() {
            TrackKind::Marker(m) => Ok(m),
            _ => Err(CoreError::TrackKindMismatch { track }),
        }
    }
    pub fn resolve_clip_track(&self, track: TrackId, view: ReadView) -> Result<&ClipTrack> {
        self.validate_view(view)?;
        #[cfg(feature = "edit")]
        if view != ReadView::Committed
            && let Some(c) = self.preview().clip_track(track)
        {
            return Ok(c);
        }
        self.clip_track(track)
    }
    pub fn resolve_marker(&self, id: MarkerId, view: ReadView) -> Option<&Marker> {
        self.validate_view(view).ok()?;
        #[cfg(feature = "edit")]
        if view != ReadView::Committed
            && let Some(m) = self.preview().marker(id)
        {
            return Some(m);
        }
        self.marker(id)
    }
    pub fn resolve_clip(&self, id: ClipId, view: ReadView) -> Option<&Clip> {
        self.validate_view(view).ok()?;
        #[cfg(feature = "edit")]
        if view != ReadView::Committed
            && let Some(c) = self.preview().clip(id)
        {
            return Some(c);
        }
        self.clip(id)
    }
    pub fn resolve_crossfade(
        &self,
        track: TrackId,
        left: ClipId,
        right: ClipId,
        view: ReadView,
    ) -> Option<&CrossfadeEdge> {
        self.validate_view(view).ok()?;
        #[cfg(feature = "edit")]
        if view != ReadView::Committed && self.preview().clip_track(track).is_some() {
            return self.preview().edge(track, left, right);
        }
        self.crossfade(track, left, right)
    }
}
