//! Zero-allocation 2D motion path sampling across paired `(X, Y)` scalar curves.

use alloc::vec::Vec;

#[cfg(not(feature = "edit"))]
use crate::error::CoreError;
use crate::error::Result;
use crate::id::TrackId;
#[cfg(not(feature = "edit"))]
use crate::model::TrackKind;
use crate::model::{ReadView, TimelineDoc};
use crate::time::{Tick, TickRange, TickReal};

use super::cursor::EvalCursor;
#[cfg(not(feature = "edit"))]
use super::curve_eval::evaluate_curve_at;
#[cfg(feature = "edit")]
use super::curve_eval::evaluate_curve_at_view;

/// One sampled point along a 2D `(X, Y)` motion path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionPathSample {
    pub tick: TickReal,
    pub position: [f64; 2],
    /// Instantaneous speed `||(dx/dt, dy/dt)||` in value-units per second.
    pub speed: f64,
    pub is_keyframe: bool,
}

#[inline]
fn interpolate_sample_tick(range: TickRange, index: usize, samples: usize) -> TickReal {
    if index == 0 || samples <= 1 || range.duration() == Tick::ZERO {
        return TickReal::from_tick(range.start());
    }
    if index + 1 == samples {
        return TickReal::from_tick(range.end());
    }
    let d = range.duration().0 as u128;
    let i = index as u128;
    let den = (samples - 1) as u128;
    let whole = (d / den) * i + ((d % den) * i) / den;
    let rem = ((d % den) * i) % den;
    // `rem < den <= usize::MAX <= u64::MAX`, so `rem << 32` fits in 96 bits (< u128::MAX).
    let hi = (rem << 32) / den;
    let rem2 = (rem << 32) % den;
    let lo = (rem2 << 32) / den;
    let frac = (hi << 32) | lo;
    let start_raw = TickReal::from_tick(range.start()).0;
    let offset_raw = ((whole as i128) << TickReal::FRAC_BITS) + (frac as i128);
    TickReal(start_raw + offset_raw)
}

#[inline]
fn midpoint(a: TickReal, b: TickReal) -> TickReal {
    // Overflow-free midpoint in Q64.64: `(a & b) + ((a ^ b) >> 1)`
    TickReal((a.0 & b.0) + ((a.0 ^ b.0) >> 1))
}

#[inline]
fn advance_key_cursor_hit(
    times: &[Tick],
    cursor: &mut usize,
    lo_inclusive: TickReal,
    hi: TickReal,
    hi_inclusive: bool,
) -> bool {
    while *cursor < times.len() && TickReal::from_tick(times[*cursor]) < lo_inclusive {
        *cursor += 1;
    }
    let mut hit = false;
    while *cursor < times.len() {
        let kt = TickReal::from_tick(times[*cursor]);
        let inside = if hi_inclusive { kt <= hi } else { kt < hi };
        if inside {
            hit = true;
            *cursor += 1;
        } else {
            break;
        }
    }
    hit
}

#[inline]
fn sample_track(
    doc: &TimelineDoc,
    track: TrackId,
    read_view: ReadView,
    time: TickReal,
    cursor: &mut EvalCursor,
) -> Result<f64> {
    #[cfg(feature = "edit")]
    {
        evaluate_curve_at_view(doc, track, read_view, time, Some(cursor))
    }
    #[cfg(not(feature = "edit"))]
    {
        let _ = read_view;
        evaluate_curve_at(doc, track, time, Some(cursor))
    }
}

fn resolved_curve_times(doc: &TimelineDoc, track: TrackId, read_view: ReadView) -> Result<&[Tick]> {
    #[cfg(feature = "edit")]
    {
        use crate::model::preview::ResolvedCurveTrack;
        match doc.resolve_curve_track(track, read_view)? {
            ResolvedCurveTrack::Preview(preview) => Ok(preview.projected().samples().times()),
            ResolvedCurveTrack::Committed(curve) => Ok(curve.times()),
        }
    }
    #[cfg(not(feature = "edit"))]
    {
        let _ = read_view;
        let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
        match entry.kind() {
            TrackKind::Curve(curve) => Ok(curve.times()),
            _ => Err(CoreError::TrackKindMismatch { track }),
        }
    }
}

#[inline]
fn component_velocity(p0: f64, p1: f64, dt_sec: f64) -> f64 {
    let diff = p1 - p0;
    if diff.is_finite() {
        diff / dt_sec
    } else {
        (p1 / dt_sec) - (p0 / dt_sec)
    }
}

#[inline]
fn instantaneous_speed(p0: [f64; 2], p1: [f64; 2], dt_sec: f64) -> f64 {
    if !(dt_sec > 0.0 && dt_sec.is_finite()) {
        return 0.0;
    }
    let vx = component_velocity(p0[0], p1[0], dt_sec);
    let vy = component_velocity(p0[1], p1[1], dt_sec);
    let speed = libm::hypot(vx, vy);
    if speed.is_finite() { speed } else { 0.0 }
}

/// Samples a 2D motion path `(x(t), y(t))` over `range` into `out`, clearing and reusing its
/// existing allocation (`0 B` heap allocation once warmed up).
///
/// Computes instantaneous speed `||(dx/dt, dy/dt)||` in value-units per second via central/one-sided
/// finite differences and marks samples corresponding to keyframes on either axis.
pub fn sample_motion_path_2d(
    doc: &TimelineDoc,
    tracks: [TrackId; 2],
    range: TickRange,
    samples: usize,
    read_view: ReadView,
    out: &mut Vec<MotionPathSample>,
) -> Result<()> {
    doc.validate_view(read_view)?;
    let x_times = resolved_curve_times(doc, tracks[0], read_view)?;
    let y_times = resolved_curve_times(doc, tracks[1], read_view)?;

    out.clear();
    if samples == 0 {
        return Ok(());
    }
    out.reserve(samples);

    let tps = doc.timebase().ticks_per_second as f64;
    let mut cursor_x = EvalCursor::new();
    let mut cursor_y = EvalCursor::new();

    if samples == 1 {
        let t = TickReal::from_tick(range.start());
        let x = sample_track(doc, tracks[0], read_view, t, &mut cursor_x)?;
        let y = sample_track(doc, tracks[1], read_view, t, &mut cursor_y)?;
        let is_keyframe = x_times.binary_search(&range.start()).is_ok()
            || y_times.binary_search(&range.start()).is_ok();
        let speed = if tps > 0.0 {
            if let Some(next_tick) = range.start().checked_add(Tick(1)) {
                let t2 = TickReal::from_tick(next_tick);
                let x2 = sample_track(doc, tracks[0], read_view, t2, &mut cursor_x)?;
                let y2 = sample_track(doc, tracks[1], read_view, t2, &mut cursor_y)?;
                instantaneous_speed([x, y], [x2, y2], 1.0 / tps)
            } else if let Some(prev_tick) = range.start().checked_sub(Tick(1)) {
                let t0 = TickReal::from_tick(prev_tick);
                let x0 = sample_track(doc, tracks[0], read_view, t0, &mut cursor_x)?;
                let y0 = sample_track(doc, tracks[1], read_view, t0, &mut cursor_y)?;
                instantaneous_speed([x0, y0], [x, y], 1.0 / tps)
            } else {
                0.0
            }
        } else {
            0.0
        };
        out.push(MotionPathSample {
            tick: t,
            position: [x, y],
            speed,
            is_keyframe,
        });
        return Ok(());
    }

    let range_start = TickReal::from_tick(range.start());
    let range_end = TickReal::from_tick(range.end());
    let mut kx = x_times.partition_point(|&t| t < range.start());
    let mut ky = y_times.partition_point(|&t| t < range.start());

    for i in 0..samples {
        let tick = interpolate_sample_tick(range, i, samples);
        let x = sample_track(doc, tracks[0], read_view, tick, &mut cursor_x)?;
        let y = sample_track(doc, tracks[1], read_view, tick, &mut cursor_y)?;
        let is_keyframe = if range.duration() == Tick::ZERO {
            i == 0
                && (x_times.binary_search(&range.start()).is_ok()
                    || y_times.binary_search(&range.start()).is_ok())
        } else {
            let lo = if i == 0 {
                range_start
            } else {
                midpoint(out[i - 1].tick, tick)
            };
            let (hi, hi_inclusive) = if i + 1 == samples {
                (range_end, true)
            } else {
                (
                    midpoint(tick, interpolate_sample_tick(range, i + 1, samples)),
                    false,
                )
            };
            let hx = advance_key_cursor_hit(x_times, &mut kx, lo, hi, hi_inclusive);
            let hy = advance_key_cursor_hit(y_times, &mut ky, lo, hi, hi_inclusive);
            hx || hy
        };
        out.push(MotionPathSample {
            tick,
            position: [x, y],
            speed: 0.0,
            is_keyframe,
        });
    }

    if range.duration() > Tick::ZERO && tps > 0.0 {
        for i in 0..samples {
            let (a, b) = if i == 0 {
                (0, 1)
            } else if i + 1 == samples {
                (samples - 2, samples - 1)
            } else {
                (i - 1, i + 1)
            };
            let dt_sec = out[b].tick.diff_f64(out[a].tick) / tps;
            out[i].speed = instantaneous_speed(out[a].position, out[b].position, dt_sec);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use crate::curve::{Interpolation, KeyTangent};
    use crate::id::{DocId, TrackId};
    use crate::model::{CurveKey, CurveTrack, TimelineDoc, TrackKind};
    use crate::time::{FLICKS_PER_SECOND, Tick, TickRange};

    use super::*;

    fn linear_key(tick: i64, value: f64) -> CurveKey {
        CurveKey::new(
            Tick(tick),
            value,
            KeyTangent {
                interpolation: Interpolation::Linear,
                ..KeyTangent::default()
            },
        )
    }

    fn make_xy_doc() -> (TimelineDoc, [TrackId; 2]) {
        let mut doc = TimelineDoc::new(DocId(701));
        let mut x = CurveTrack::default();
        x.insert_key(linear_key(0, 0.0)).unwrap();
        x.insert_key(linear_key(FLICKS_PER_SECOND, 3.0)).unwrap();
        let mut y = CurveTrack::default();
        y.insert_key(linear_key(0, 0.0)).unwrap();
        y.insert_key(linear_key(FLICKS_PER_SECOND / 2, 2.0))
            .unwrap();
        y.insert_key(linear_key(FLICKS_PER_SECOND, 4.0)).unwrap();
        let tx = doc.add_track(None, TrackKind::Curve(x)).unwrap();
        let ty = doc.add_track(None, TrackKind::Curve(y)).unwrap();
        (doc, [tx, ty])
    }

    #[test]
    fn samples_linear_2d_path_speed_and_keyframes_without_reallocation() {
        let (doc, tracks) = make_xy_doc();
        let range = TickRange::try_new(Tick(0), Tick(FLICKS_PER_SECOND)).unwrap();
        let mut buf = Vec::with_capacity(11);
        sample_motion_path_2d(&doc, tracks, range, 11, ReadView::Committed, &mut buf).unwrap();
        assert_eq!(buf.len(), 11);
        let ptr_before = buf.as_ptr();
        let cap_before = buf.capacity();

        for (i, sample) in buf.iter().enumerate() {
            let u = i as f64 / 10.0;
            assert!((sample.position[0] - 3.0 * u).abs() < 1e-12);
            assert!((sample.position[1] - 4.0 * u).abs() < 1e-12);
            assert!((sample.speed - 5.0).abs() < 1e-9);
            let expect_key = i == 0 || i == 5 || i == 10;
            assert_eq!(sample.is_keyframe, expect_key, "sample {i}");
        }

        // Second call reuses warmed buffer without reallocating.
        sample_motion_path_2d(&doc, tracks, range, 11, ReadView::Committed, &mut buf).unwrap();
        assert_eq!(buf.as_ptr(), ptr_before);
        assert_eq!(buf.capacity(), cap_before);
    }

    #[test]
    fn handles_zero_and_single_samples_and_rejects_non_curve_tracks() {
        let (mut doc, tracks) = make_xy_doc();
        let range = TickRange::try_new(Tick(0), Tick(FLICKS_PER_SECOND)).unwrap();
        let mut buf = Vec::new();
        sample_motion_path_2d(&doc, tracks, range, 0, ReadView::Committed, &mut buf).unwrap();
        assert_eq!(buf, []);

        sample_motion_path_2d(&doc, tracks, range, 1, ReadView::Committed, &mut buf).unwrap();
        assert_eq!(buf.len(), 1);
        assert!(buf[0].is_keyframe);
        assert!((buf[0].speed - 5.0).abs() < 1e-6);

        let group = doc.add_track(None, TrackKind::Group).unwrap();
        assert!(matches!(
            sample_motion_path_2d(
                &doc,
                [tracks[0], group],
                range,
                4,
                ReadView::Committed,
                &mut buf
            ),
            Err(crate::error::CoreError::TrackKindMismatch { track }) if track == group
        ));
    }

    #[cfg(feature = "edit")]
    #[test]
    fn reads_active_preview_lease_positions() {
        use crate::id::SessionId;
        use crate::model::preview::KeyCollisionPolicy;

        let (mut doc, tracks) = make_xy_doc();
        let x_end = doc.curve_track(tracks[0]).unwrap().dense_to_key()[1];
        let lease = doc
            .begin_lease(SessionId(9), &[tracks[0]], KeyCollisionPolicy::Reject)
            .unwrap();
        doc.update_lease_curve(lease, tracks[0], |pk| {
            let mut key = pk.current;
            if pk.id == x_end {
                key.value = 6.0;
            }
            Ok(key)
        })
        .unwrap();

        let range = TickRange::try_new(Tick(0), Tick(FLICKS_PER_SECOND)).unwrap();
        let mut committed = Vec::new();
        let mut preview = Vec::new();
        sample_motion_path_2d(&doc, tracks, range, 5, ReadView::Committed, &mut committed).unwrap();
        sample_motion_path_2d(
            &doc,
            tracks,
            range,
            5,
            ReadView::Preview(lease),
            &mut preview,
        )
        .unwrap();
        assert!((committed[4].position[0] - 3.0).abs() < 1e-12);
        assert!((preview[4].position[0] - 6.0).abs() < 1e-12);
    }

    #[test]
    fn overflow_safe_velocity_handles_extreme_positions_with_representable_speed() {
        let mut doc = TimelineDoc::new(DocId(702));
        let mut x = CurveTrack::default();
        x.insert_key(linear_key(0, -1e308)).unwrap();
        x.insert_key(linear_key(10 * FLICKS_PER_SECOND, 1e308))
            .unwrap();
        let mut y = CurveTrack::default();
        y.insert_key(linear_key(0, 0.0)).unwrap();
        y.insert_key(linear_key(10 * FLICKS_PER_SECOND, 0.0))
            .unwrap();
        let tx = doc.add_track(None, TrackKind::Curve(x)).unwrap();
        let ty = doc.add_track(None, TrackKind::Curve(y)).unwrap();

        let range = TickRange::try_new(Tick(0), Tick(10 * FLICKS_PER_SECOND)).unwrap();
        let mut buf = Vec::new();
        sample_motion_path_2d(&doc, [tx, ty], range, 2, ReadView::Committed, &mut buf).unwrap();
        assert_eq!(buf.len(), 2);
        assert!((buf[0].speed - 2e307).abs() / 2e307 < 1e-12);
        assert!((buf[1].speed - 2e307).abs() / 2e307 < 1e-12);
    }
}
