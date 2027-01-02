//! Allocation-free direct-manipulation drag feedback HUD capsule formatter (`no_std + alloc`).

use core::cmp::Ordering;
use core::fmt::Write as _;

use crate::format::{StackLabel, format_ruler_tick};
use crate::interaction::{
    ActiveDragFeedback, ClipEditKind, CurveSculptMode, DragFeedbackKind, TimeExtendSide,
};
use crate::model::{FadeCurve, TimelineDoc};
use crate::nle::FadeSide;
use crate::time::Tick;
use crate::view::{TangentSide, Viewport2D};

/// Semantic accent tone for a floating direct-manipulation HUD capsule.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FeedbackTone {
    #[default]
    Neutral,
    Accent,
    Warning,
    ConstraintWall,
}

/// Stack-allocated floating drag-feedback HUD capsule (`0 B` heap allocation).
#[derive(Clone, Debug)]
pub struct DragFeedbackCapsule {
    pub anchor_px: [f32; 2],
    pub title: StackLabel<96>,
    pub detail: StackLabel<96>,
    pub tone: FeedbackTone,
}

impl PartialEq for DragFeedbackCapsule {
    fn eq(&self, other: &Self) -> bool {
        self.anchor_px == other.anchor_px
            && self.title.as_str() == other.title.as_str()
            && self.detail.as_str() == other.detail.as_str()
            && self.tone == other.tone
    }
}

/// Formats an [`ActiveDragFeedback`] into a structured, zero-allocation [`DragFeedbackCapsule`]
/// covering all key, tangent, retime cage, sculpt, marker, clip, fade, loop-range, work-range,
/// and time-extend gestures.
pub fn format_drag_feedback(
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    feedback: ActiveDragFeedback,
) -> DragFeedbackCapsule {
    let mut title = StackLabel::<96>::new();
    let mut detail = StackLabel::<96>::new();
    let mut tone = FeedbackTone::Accent;

    match feedback.kind {
        DragFeedbackKind::MoveKeys {
            delta_ticks,
            delta_value,
        } => {
            let _ = title.write_str("Move Keys");
            let _ = detail.write_str("Δt ");
            write_delta_ticks(doc, viewport, delta_ticks, &mut detail);
            if let Some(dv) = delta_value {
                let _ = write!(detail, "  Δv {dv:+.3}");
            }
        }
        DragFeedbackKind::Tangent { side, dt, dv } => {
            let prefix = match side {
                TangentSide::Incoming => "Tangent In",
                TangentSide::Outgoing => "Tangent Out",
            };
            let _ = title.write_str(prefix);
            let secs = dt / (doc.timebase().ticks_per_second.max(1) as f64);
            let _ = write!(detail, "dt {secs:+.3}s  dv {dv:+.3}");
        }
        DragFeedbackKind::ScaleTime { pivot, factor } => {
            let _ = title.write_str("Retime Scale X");
            let mut piv = StackLabel::<48>::new();
            format_ruler_tick(doc.timebase(), viewport.ruler_mode, pivot, &mut piv);
            let _ = write!(detail, "{factor:.2}×  @ {}", piv.as_str());
        }
        DragFeedbackKind::ScaleValue { pivot, factor } => {
            let _ = title.write_str("Retime Scale Y");
            let _ = write!(detail, "{factor:.2}×  @ {pivot:.3}");
        }
        DragFeedbackKind::SkewTime { delta_ticks } => {
            let _ = title.write_str("Retime Skew X");
            let _ = detail.write_str("Δt ");
            write_delta_ticks(doc, viewport, delta_ticks, &mut detail);
        }
        DragFeedbackKind::SkewValue { delta_value } => {
            let _ = title.write_str("Retime Skew Y");
            let _ = write!(detail, "Δv {delta_value:+.3}");
        }
        DragFeedbackKind::Breakdown { factor } => {
            let _ = title.write_str("Breakdown");
            let pct = libm::round(factor * 100.0);
            let _ = write!(detail, "{pct:.0}%");
        }
        DragFeedbackKind::CurveSculpt { mode, factor } => {
            let label = match mode {
                CurveSculptMode::BreakdownSelection => "Breakdown",
                CurveSculptMode::BlendToNeighbor => "Blend Neighbor",
                CurveSculptMode::PushPull => "Push / Pull",
                CurveSculptMode::BlendToDefault => "Blend Default",
                _ => "Curve Sculpt",
            };
            let _ = title.write_str(label);
            let pct = libm::round(factor * 100.0);
            match mode {
                CurveSculptMode::PushPull => {
                    let _ = write!(detail, "{factor:.2}× ({pct:.0}%)");
                }
                _ => {
                    let _ = write!(detail, "{pct:+.0}%");
                }
            }
        }
        DragFeedbackKind::MoveMarkers { delta_ticks } => {
            let _ = title.write_str("Move Marker");
            let _ = detail.write_str("Δt ");
            write_delta_ticks(doc, viewport, delta_ticks, &mut detail);
        }
        DragFeedbackKind::TrimMarker {
            delta_ticks,
            duration,
        } => {
            let _ = title.write_str("Trim Marker");
            write_signed_delta_ticks(doc, viewport, delta_ticks, &mut detail);
            let _ = detail.write_str("  len ");
            write_duration_ticks(doc, viewport, duration, &mut detail);
        }
        DragFeedbackKind::Clip {
            action,
            delta_ticks,
            duration,
            secondary_duration,
            source_in,
            feasibility,
            clamped_min,
            clamped_max,
        } => {
            let blocked = clamped_min
                || clamped_max
                || (feasibility.contiguous_delta_range == (0, 0)
                    && (feasibility.min_blocker.is_some() || feasibility.max_blocker.is_some()));
            tone = if blocked {
                FeedbackTone::ConstraintWall
            } else {
                FeedbackTone::Accent
            };
            let action_label = match action {
                ClipEditKind::Move => "Move Clip",
                ClipEditKind::TrimStart => "Trim In",
                ClipEditKind::TrimEnd => "Trim Out",
                ClipEditKind::Roll => "Roll Edit",
                ClipEditKind::Slip => "Slip Media",
                ClipEditKind::Slide => "Slide Clip",
                ClipEditKind::Ripple => "Ripple Edit",
                _ => "Edit Clip",
            };
            let _ = title.write_str(action_label);
            write_signed_delta_ticks(doc, viewport, delta_ticks, &mut detail);

            let _ = detail.write_str(" · len ");
            write_duration_ticks(doc, viewport, duration, &mut detail);

            if let Some(sec) = secondary_duration {
                let _ = detail.write_str(" / ");
                write_duration_ticks(doc, viewport, sec, &mut detail);
            }
            if let Some(src_in) = source_in {
                let mut src_buf = StackLabel::<40>::new();
                format_ruler_tick(doc.timebase(), viewport.ruler_mode, src_in, &mut src_buf);
                let _ = write!(detail, " · in {}", src_buf.as_str());
            }
            if clamped_min || clamped_max {
                let _ = detail.write_str(" · limit");
            } else if blocked {
                let _ = detail.write_str(" · blocked");
            }
        }
        DragFeedbackKind::ClipFade {
            side,
            duration,
            curve,
        } => {
            let label = match side {
                FadeSide::Incoming => "Fade In",
                FadeSide::Outgoing => "Fade Out",
            };
            let _ = title.write_str(label);
            let curve_name = match curve {
                FadeCurve::Linear => "Linear",
                FadeCurve::SmoothStep => "Smooth",
                FadeCurve::CubicBezier { .. } => "Bezier",
                FadeCurve::Exponential { .. } => "Exp",
            };
            write_duration_ticks(doc, viewport, duration, &mut detail);
            let _ = write!(detail, " · {curve_name}");
        }
        DragFeedbackKind::LoopRange { start, end } => {
            let _ = title.write_str("Loop Range");
            let mut a = StackLabel::<40>::new();
            let mut b = StackLabel::<40>::new();
            format_ruler_tick(doc.timebase(), viewport.ruler_mode, start, &mut a);
            format_ruler_tick(doc.timebase(), viewport.ruler_mode, end, &mut b);
            let _ = write!(detail, "{} – {}", a.as_str(), b.as_str());
        }
        DragFeedbackKind::WorkRange { start, end } => {
            let _ = title.write_str("Work Range");
            let mut a = StackLabel::<40>::new();
            let mut b = StackLabel::<40>::new();
            format_ruler_tick(doc.timebase(), viewport.ruler_mode, start, &mut a);
            format_ruler_tick(doc.timebase(), viewport.ruler_mode, end, &mut b);
            let _ = write!(detail, "{} – {}", a.as_str(), b.as_str());
        }
        DragFeedbackKind::TimeExtend { pivot, side, delta } => {
            let label = match side {
                TimeExtendSide::Left => "Time Extend Left",
                TimeExtendSide::Right => "Time Extend Right",
            };
            let _ = title.write_str(label);
            let _ = detail.write_str("Δt ");
            write_signed_delta_ticks(doc, viewport, i128::from(delta.0), &mut detail);
            let mut piv = StackLabel::<40>::new();
            format_ruler_tick(doc.timebase(), viewport.ruler_mode, pivot, &mut piv);
            let _ = write!(detail, "  @ {}", piv.as_str());
        }
        _ => {
            tone = FeedbackTone::Neutral;
        }
    }

    DragFeedbackCapsule {
        anchor_px: feedback.anchor_px,
        title,
        detail,
        tone,
    }
}

fn write_delta_ticks<const N: usize>(
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    ticks: i128,
    out: &mut StackLabel<N>,
) {
    write_signed_delta_ticks(doc, viewport, ticks, out);
}

fn write_signed_delta_ticks<const N: usize>(
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    ticks: i128,
    out: &mut StackLabel<N>,
) {
    let sign = match ticks.cmp(&0) {
        Ordering::Greater => "+",
        Ordering::Less => "-",
        Ordering::Equal => "",
    };
    write_relative_ticks(doc, viewport, sign, ticks.unsigned_abs(), out);
}

fn write_duration_ticks<const N: usize>(
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    duration: Tick,
    out: &mut StackLabel<N>,
) {
    let sign = if duration.0 < 0 { "-" } else { "" };
    write_relative_ticks(
        doc,
        viewport,
        sign,
        u128::from(duration.0.unsigned_abs()),
        out,
    );
}

fn write_relative_ticks<const N: usize>(
    doc: &TimelineDoc,
    viewport: &Viewport2D,
    sign: &str,
    abs_ticks: u128,
    out: &mut StackLabel<N>,
) {
    use crate::time::ruler::RulerMode;

    let timebase = doc.timebase();
    let rate = timebase.ticks_per_second;
    if rate <= 0 {
        let _ = write!(out, "{sign}{abs_ticks}t");
        return;
    }
    let rate_u = rate as u128;

    match viewport.ruler_mode.resolve_for_timebase(timebase) {
        RulerMode::Seconds => write_seconds_u128(sign, abs_ticks, rate_u, out),
        RulerMode::Frames => {
            if let Some(frames) = ticks_to_frames_u128(abs_ticks, rate_u, timebase.frame_rate) {
                let _ = write!(out, "{sign}{frames}");
            } else {
                let _ = write!(out, "{sign}{abs_ticks}t");
            }
        }
        RulerMode::Smpte { drop_frame } => {
            if abs_ticks <= i64::MAX as u128 {
                let mut tmp = StackLabel::<48>::new();
                format_ruler_tick(
                    timebase,
                    RulerMode::Smpte { drop_frame },
                    Tick(abs_ticks as i64),
                    &mut tmp,
                );
                if tmp.as_str() != "--" {
                    let _ = write!(out, "{sign}{}", tmp.as_str());
                    return;
                }
            }
            if let Some(frames) = ticks_to_frames_u128(abs_ticks, rate_u, timebase.frame_rate) {
                let _ = write!(out, "{sign}{frames}f");
            } else {
                write_seconds_u128(sign, abs_ticks, rate_u, out);
            }
        }
        RulerMode::Musical => {
            // Musical deltas/durations are strictly 0-based (never 1-based `Bar 1:1`).
            let points = timebase.tempo_map.points();
            if points.len() == 1 {
                let bpm = points[0].bpm;
                if abs_ticks == 0 {
                    let _ = out.write_str("0b");
                    return;
                }
                let beats = (abs_ticks as f64) * (bpm / 60.0) / (rate_u as f64);
                if beats.is_finite() {
                    let rounded = libm::round(beats);
                    if (beats - rounded).abs() < 1e-6 && rounded < 1e12 {
                        let _ = write!(out, "{sign}{rounded:.0}b");
                    } else {
                        let _ = write!(out, "{sign}{beats:.2}b");
                    }
                    return;
                }
            }
            // Variable tempo: origin is unknown for a standalone delta, so format exact signed seconds.
            write_seconds_u128(sign, abs_ticks, rate_u, out);
        }
    }
}

fn write_seconds_u128<const N: usize>(
    sign: &str,
    abs_ticks: u128,
    rate_u: u128,
    out: &mut StackLabel<N>,
) {
    let mut whole = abs_ticks / rate_u;
    let rem = abs_ticks % rate_u;
    let mut fraction = ((rem * 1_000_000_000) + (rate_u / 2)) / rate_u;
    if fraction == 1_000_000_000 {
        whole += 1;
        fraction = 0;
    }
    if fraction == 0 {
        let _ = write!(out, "{sign}{whole}s");
    } else {
        let mut digits = 9usize;
        while fraction.is_multiple_of(10) {
            fraction /= 10;
            digits -= 1;
        }
        let _ = write!(out, "{sign}{whole}.{fraction:0digits$}s");
    }
}

fn ticks_to_frames_u128(
    abs_ticks: u128,
    rate_u: u128,
    frame_rate: crate::time::FrameRate,
) -> Option<u128> {
    let num = u128::from(frame_rate.num());
    let den = u128::from(frame_rate.den());
    let denom = rate_u.checked_mul(den)?;
    if let Some(prod) = abs_ticks.checked_mul(num) {
        return Some(prod.saturating_add(denom / 2) / denom);
    }
    let q = abs_ticks / denom;
    let r = abs_ticks % denom;
    let hi = q.checked_mul(num)?;
    let lo = if let Some(prod) = r.checked_mul(num) {
        prod.saturating_add(denom / 2) / denom
    } else {
        libm::round((r as f64) * (num as f64) / (denom as f64)) as u128
    };
    hi.checked_add(lo)
}
