//! Allocation-free direct-manipulation drag feedback HUD capsule formatter (`no_std + alloc`).

use core::cmp::Ordering;
use core::fmt::Write as _;

use crate::format::{StackLabel, format_ruler_tick};
use crate::interaction::{ActiveDragFeedback, ClipEditKind, CurveSculptMode, DragFeedbackKind};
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
/// covering all key, tangent, retime cage, sculpt, marker, clip, fade, and loop-range gestures.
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
            write_delta_ticks(doc, viewport, delta_ticks, &mut detail);
            let mut dur = StackLabel::<48>::new();
            format_ruler_tick(doc.timebase(), viewport.ruler_mode, duration, &mut dur);
            let _ = write!(detail, "  len {}", dur.as_str());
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
            write_delta_ticks(doc, viewport, delta_ticks, &mut detail);

            let mut dur = StackLabel::<40>::new();
            format_ruler_tick(doc.timebase(), viewport.ruler_mode, duration, &mut dur);
            let _ = write!(detail, " · len {}", dur.as_str());

            if let Some(sec) = secondary_duration {
                let mut sec_buf = StackLabel::<40>::new();
                format_ruler_tick(doc.timebase(), viewport.ruler_mode, sec, &mut sec_buf);
                let _ = write!(detail, " / {}", sec_buf.as_str());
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
            let mut dur = StackLabel::<48>::new();
            format_ruler_tick(doc.timebase(), viewport.ruler_mode, duration, &mut dur);
            let _ = write!(detail, "{} · {curve_name}", dur.as_str());
        }
        DragFeedbackKind::LoopRange { start, end } => {
            let _ = title.write_str("Loop Range");
            let mut a = StackLabel::<40>::new();
            let mut b = StackLabel::<40>::new();
            format_ruler_tick(doc.timebase(), viewport.ruler_mode, start, &mut a);
            format_ruler_tick(doc.timebase(), viewport.ruler_mode, end, &mut b);
            let _ = write!(detail, "{} – {}", a.as_str(), b.as_str());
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
    let sign = match ticks.cmp(&0) {
        Ordering::Greater => "+",
        Ordering::Less => "-",
        Ordering::Equal => "",
    };
    let abs = Tick(ticks.unsigned_abs().min(i64::MAX as u128) as i64);
    let mut tmp = StackLabel::<48>::new();
    format_ruler_tick(doc.timebase(), viewport.ruler_mode, abs, &mut tmp);
    let _ = write!(out, "{sign}{}", tmp.as_str());
}
