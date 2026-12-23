use alloc::vec::Vec;

use crate::error::{CoreError, Result};
use crate::id::{ClipId, PayloadId, TrackId};
use crate::model::{Clip, TimelineDoc, fold_media_tick};
use crate::time::TickReal;

/// A clip active at the requested timeline position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActiveClipSample {
    pub clip_id: ClipId,
    pub payload: PayloadId,
    pub local_time: TickReal,
    /// Media time after applying the clip's loop mode.
    pub source_time: TickReal,
    /// Signed media lap, saturated to the `i64` range. Clamp clips use zero.
    pub cycle_index: i64,
    /// Whether the media lap reverses the unfolded source direction.
    pub reversed_cycle: bool,
    pub blend_weight: f64,
    /// Normalized media time on the horizontal axis, paired with zero on the vertical axis.
    pub source_uv: (f32, f32),
}

/// Replaces the output with active clips in track order. Capacity for two clips suffices.
pub fn sample_clips(
    doc: &TimelineDoc,
    track_id: TrackId,
    time: TickReal,
    out: &mut Vec<ActiveClipSample>,
) -> Result<()> {
    sample_clips_view(doc, track_id, time, crate::ReadView::Committed, out)
}

/// Resolve both placement and source phase from the same preview frame.
pub fn sample_clips_view(
    doc: &TimelineDoc,
    track_id: TrackId,
    time: TickReal,
    view: crate::ReadView,
    out: &mut Vec<ActiveClipSample>,
) -> Result<()> {
    out.clear();
    out.extend(
        active_clips_view(doc, track_id, time, view)?
            .into_iter()
            .flatten(),
    );
    Ok(())
}

pub(super) fn active_clips(
    doc: &TimelineDoc,
    track_id: TrackId,
    time: TickReal,
) -> Result<[Option<ActiveClipSample>; 2]> {
    active_clips_view(doc, track_id, time, crate::ReadView::Committed)
}
fn active_clips_view(
    doc: &TimelineDoc,
    track_id: TrackId,
    time: TickReal,
    view: crate::ReadView,
) -> Result<[Option<ActiveClipSample>; 2]> {
    let track = doc.resolve_clip_track(track_id, view)?;
    let mut active = track.query_active_indices(time).map(|index| {
        doc.resolve_clip(track.clips()[index], view)
            .ok_or(CoreError::InvalidHandle("clip"))
    });
    let Some(left) = active.next().transpose()? else {
        return Ok([None, None]);
    };
    if let Some(right) = active.next().transpose()? {
        let overlap = left
            .range()?
            .intersection(right.range()?)
            .ok_or(CoreError::InvariantViolation("active clips do not overlap"))?;
        let local = time
            .checked_sub(overlap.start().into())
            .ok_or(CoreError::ArithmeticOverflow)?;
        let edge = doc
            .resolve_crossfade(track_id, left.id, right.id, view)
            .ok_or(CoreError::InvariantViolation("missing transition"))?;
        let rising = edge.envelope.evaluate_rising_weight(local);
        let (left_weight, right_weight) = if edge.rising_clip() == left.id {
            (rising, 1.0 - rising)
        } else {
            (1.0 - rising, rising)
        };
        let left = sample(doc, left, time, view, left_weight)?;
        let right = sample(doc, right, time, view, right_weight)?;
        Ok([Some(left), Some(right)])
    } else {
        let local = time
            .checked_sub(left.start.into())
            .ok_or(CoreError::ArithmeticOverflow)?;
        let weight = left.fades.evaluate_weight(local);
        Ok([Some(sample(doc, left, time, view, weight)?), None])
    }
}

fn sample(
    doc: &TimelineDoc,
    clip: &Clip,
    time: TickReal,
    view: crate::ReadView,
    blend_weight: f64,
) -> Result<ActiveClipSample> {
    let local_time = time
        .checked_sub(clip.start.into())
        .ok_or(CoreError::ArithmeticOverflow)?;
    let warp = match clip.time_warp {
        crate::model::ClipTimeWarp::Linear(_) => None,
        crate::model::ClipTimeWarp::Curve(reference) => {
            #[cfg(feature = "edit")]
            let track = doc.resolve_curve_track(reference.track_id(), view)?;
            #[cfg(not(feature = "edit"))]
            let track = {
                doc.validate_view(view)?;
                doc.curve_track(reference.track_id())?
            };
            Some((track.samples(), track.default_value()))
        }
    };
    let unfolded = clip.source_tick_at_samples(local_time, warp)?;
    let (source_time, cycle_index, reversed_cycle) = if let Some(media) = clip.loop_range()? {
        let sample = fold_media_tick(unfolded, media.start(), media.end(), clip.loop_mode)?;
        (sample.folded, saturating_lap(sample.lap), sample.reversed)
    } else {
        (unfolded, 0, false)
    };
    let (origin, duration) = clip
        .available_range
        .map_or((clip.source_in, clip.duration), |range| {
            (range.start(), range.duration())
        });
    let u = (source_time.diff_f64(origin.into()) / duration.0 as f64).clamp(0.0, 1.0);
    Ok(ActiveClipSample {
        clip_id: clip.id,
        payload: clip.payload,
        local_time,
        source_time,
        cycle_index,
        reversed_cycle,
        blend_weight,
        source_uv: (u as f32, 0.0),
    })
}

pub(super) fn saturating_lap(lap: i128) -> i64 {
    lap.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}
