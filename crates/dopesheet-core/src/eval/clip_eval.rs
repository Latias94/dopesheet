use alloc::vec::Vec;

use crate::error::{CoreError, Result};
use crate::id::{ClipId, PayloadId, TrackId};
use crate::model::{Clip, TimelineDoc, fold_media_tick};
use crate::time::{Tick, TickReal};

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
    out.clear();
    out.extend(active_clips(doc, track_id, time)?.into_iter().flatten());
    Ok(())
}

pub(super) fn active_clips(
    doc: &TimelineDoc,
    track_id: TrackId,
    time: TickReal,
) -> Result<[Option<ActiveClipSample>; 2]> {
    let track = doc.clip_track(track_id)?;
    let mut active = track.query_active_indices(time).map(|index| {
        doc.clip(track.clips()[index])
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
        let progress = time.ratio_in_span(overlap.start(), overlap.end());
        let curve = doc
            .crossfade(track_id, left.id, right.id)
            .map(|edge| edge.curve);
        let weight = curve.unwrap_or_default().right_weight(progress);
        let left = sample(doc, left, time, 1.0 - weight)?;
        let right = sample(doc, right, time, weight)?;
        Ok([Some(left), Some(right)])
    } else {
        let weight = fade(time, left)?;
        Ok([Some(sample(doc, left, time, weight)?), None])
    }
}

fn fade(time: TickReal, clip: &Clip) -> Result<f64> {
    let from_start = time.diff_f64(clip.start.into());
    let to_end = TickReal::from_tick(clip.range()?.end()).diff_f64(time);
    let ramp = |distance: f64, duration: Tick| {
        if duration == Tick::ZERO {
            1.0
        } else {
            (distance / duration.0 as f64).min(1.0)
        }
    };
    Ok(ramp(from_start, clip.fade_in).min(ramp(to_end, clip.fade_out)))
}

fn sample(
    doc: &TimelineDoc,
    clip: &Clip,
    time: TickReal,
    blend_weight: f64,
) -> Result<ActiveClipSample> {
    let local_time = time
        .checked_sub(clip.start.into())
        .ok_or(CoreError::ArithmeticOverflow)?;
    let unfolded = doc.clip_source_tick_at(clip.id, local_time)?;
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
