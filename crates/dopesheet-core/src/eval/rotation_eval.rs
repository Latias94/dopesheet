use crate::curve::{QuatInterp, euler_to_quat, eval_quat_edge, eval_quat_hermite_span};
use crate::error::{CoreError, Result};
use crate::id::{ChannelGroupId, TrackId};
use crate::model::{ChannelGroup, TimelineDoc, TrackKind};
use crate::time::TickReal;

use super::cursor::{CursorBinding, EvalCursor, find_span};
use super::evaluate_curve_at;

/// Samples a committed quaternion track. An empty track returns the identity rotation.
pub fn evaluate_quat_at(
    doc: &TimelineDoc,
    track_id: TrackId,
    time: TickReal,
    cursor: Option<&mut EvalCursor>,
) -> Result<[f64; 4]> {
    let entry = doc
        .track(track_id)
        .ok_or(CoreError::InvalidHandle("track"))?;
    let TrackKind::Quat(track) = entry.kind() else {
        return Err(CoreError::TrackKindMismatch { track: track_id });
    };
    let binding = CursorBinding::new(doc, track_id, entry);
    let times = track.times();
    let quats = track.quats();
    let held = match times {
        [] => Some([0.0, 0.0, 0.0, 1.0]),
        [first, ..] if time <= (*first).into() => Some(quats[0]),
        [.., last] if time >= (*last).into() => quats.last().copied(),
        _ => None,
    };
    if let Some(value) = held {
        if let Some(cursor) = cursor {
            cursor.record_sample(binding, time);
        }
        return Ok(value);
    }
    let index = find_span(times, time, time, binding, cursor);
    let key = |index: usize| (times[index], quats[index]);
    if track.interps()[index] == QuatInterp::CubicHermite {
        let next = index + 1;
        return Ok(eval_quat_hermite_span(
            key(index),
            track.out_tangents()[index],
            key(next),
            track.in_tangents()[next],
            time,
        ));
    }
    Ok(eval_quat_edge(
        index.checked_sub(1).map(key),
        key(index),
        key(index + 1),
        (index + 2 < times.len()).then(|| key(index + 2)),
        time,
        track.interps()[index],
    ))
}

/// Samples the three scalar axes of a committed Euler group and composes its rotation.
pub fn evaluate_euler_group_to_quat(
    doc: &TimelineDoc,
    group_id: ChannelGroupId,
    time: TickReal,
    mut cursors: Option<&mut [EvalCursor; 3]>,
) -> Result<[f64; 4]> {
    let &ChannelGroup::Euler {
        tracks,
        order,
        unit,
    } = doc
        .channel_group(group_id)
        .ok_or(CoreError::InvalidHandle("channel group"))?
    else {
        return Err(CoreError::EditRejected("expected an Euler channel group"));
    };
    let mut angles = [0.0; 3];
    for (axis, track) in tracks.into_iter().enumerate() {
        let cursor = cursors.as_deref_mut().map(|cursors| &mut cursors[axis]);
        angles[axis] = evaluate_curve_at(doc, track, time, cursor)?;
    }
    Ok(euler_to_quat(angles, order, unit))
}
