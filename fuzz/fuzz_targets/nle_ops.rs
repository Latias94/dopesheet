#![no_main]

use arbitrary::Arbitrary;
use dopesheet::model::{
    Clip, ClipLoopMode, ClipPlacementPolicy, ClipTrack, TimelineDoc, TrackKind,
};
use dopesheet::nle::{
    MarkerRipplePolicy, RippleOptions, RipplePreviewMode, SpanningClipPolicy, TrimEdge, apply_plan,
    plan_ripple, plan_roll, plan_slide, plan_slip, plan_split, plan_trim,
};
use dopesheet::time::{FrameRate, Tick, TickRange};
use dopesheet::transaction::HistoryStack;
use dopesheet::{DocId, PayloadId, TrackId};
use libfuzzer_sys::fuzz_target;

#[derive(Arbitrary, Debug)]
struct RawClip {
    gap_ticks: i16,
    duration_ticks: u16,
    media_head: u16,
    media_tail: u16,
    loop_mode: u8,
}

#[derive(Arbitrary, Debug)]
enum FuzzOp {
    Trim {
        clip_idx: u8,
        head: bool,
        delta: i16,
    },
    Slip {
        clip_idx: u8,
        delta: i16,
    },
    Roll {
        clip_idx: u8,
        delta: i16,
    },
    Slide {
        clip_idx: u8,
        delta: i16,
    },
    Split {
        clip_idx: u8,
        cut_frac: u8,
    },
    Ripple {
        pivot_ticks: u16,
        delta: i16,
        policy: u8,
    },
}

#[derive(Arbitrary, Debug)]
struct FuzzInput {
    track_a: Vec<RawClip>,
    track_b: Vec<RawClip>,
    ops: Vec<FuzzOp>,
}

fn populate_clip_track(doc: &mut TimelineDoc, track: TrackId, raws: &[RawClip], payload_base: u64) {
    let mut cursor: i64 = 0;
    for (idx, raw) in raws.iter().take(6).enumerate() {
        let gap = i64::from(raw.gap_ticks.clamp(-500, 2000)) * 100;
        let dur = (i64::from(raw.duration_ticks % 4000).max(20)) * 100;
        let head = i64::from(raw.media_head % 2000) * 100;
        let tail = i64::from(raw.media_tail % 2000) * 100;
        let start = cursor.saturating_add(gap).max(0);
        cursor = start.saturating_add(dur);
        let Ok(placement) = TickRange::try_new(Tick(start), Tick(start + dur)) else {
            continue;
        };
        let Ok(media_bounds) = TickRange::try_new(Tick(0), Tick(head + dur + tail)) else {
            continue;
        };
        let Ok(mut clip) = Clip::new(
            placement,
            Tick(head),
            FrameRate::FPS_24,
            PayloadId(payload_base + idx as u64),
        ) else {
            continue;
        };
        clip.available_range = Some(media_bounds);
        clip.loop_mode = match raw.loop_mode % 3 {
            0 => ClipLoopMode::Clamp,
            1 => ClipLoopMode::Loop,
            _ => ClipLoopMode::PingPong,
        };
        let _ = doc.add_clip(track, clip);
    }
}

fuzz_target!(|input: FuzzInput| {
    let mut doc = TimelineDoc::new(DocId(1));
    let track_a = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::AllowCrossfadeOverlap)),
        )
        .unwrap();
    let track_b = doc
        .add_track(
            None,
            TrackKind::Clip(ClipTrack::new(ClipPlacementPolicy::StrictNonOverlapping)),
        )
        .unwrap();
    populate_clip_track(&mut doc, track_a, &input.track_a, 100);
    populate_clip_track(&mut doc, track_b, &input.track_b, 200);
    let mut history = HistoryStack::new(64);

    for op in input.ops.iter().take(12) {
        let clips_a: Vec<_> = doc
            .clip_track(track_a)
            .map(|t| t.clips().to_vec())
            .unwrap_or_default();
        if clips_a.is_empty() {
            break;
        }

        let plan_result = match *op {
            FuzzOp::Trim {
                clip_idx,
                head,
                delta,
            } => {
                let clip = clips_a[usize::from(clip_idx) % clips_a.len()];
                let edge = if head { TrimEdge::Head } else { TrimEdge::Tail };
                plan_trim(&doc, clip, edge, i64::from(delta) * 100)
            }
            FuzzOp::Slip { clip_idx, delta } => {
                let clip = clips_a[usize::from(clip_idx) % clips_a.len()];
                plan_slip(&doc, clip, i64::from(delta) * 100)
            }
            FuzzOp::Roll { clip_idx, delta } => {
                if clips_a.len() < 2 {
                    continue;
                }
                let idx = usize::from(clip_idx) % (clips_a.len() - 1);
                plan_roll(&doc, clips_a[idx], clips_a[idx + 1], i64::from(delta) * 100)
            }
            FuzzOp::Slide { clip_idx, delta } => {
                let clip = clips_a[usize::from(clip_idx) % clips_a.len()];
                plan_slide(&doc, clip, i64::from(delta) * 100)
            }
            FuzzOp::Split { clip_idx, cut_frac } => {
                let clip_id = clips_a[usize::from(clip_idx) % clips_a.len()];
                let Some(clip) = doc.clip(clip_id) else {
                    continue;
                };
                let frac = i64::from(cut_frac).clamp(1, 254);
                let cut = Tick(clip.start.0 + (clip.duration.0 * frac) / 255);
                plan_split(&doc, clip_id, cut)
            }
            FuzzOp::Ripple {
                pivot_ticks,
                delta,
                policy,
            } => {
                let spanning = match policy % 3 {
                    0 => SpanningClipPolicy::Block,
                    1 => SpanningClipPolicy::ShiftDownstreamOnly,
                    _ => SpanningClipPolicy::AutoSplit,
                };
                let options = RippleOptions {
                    spanning,
                    markers: MarkerRipplePolicy::Fixed,
                    preview: RipplePreviewMode::LiveReflow,
                };
                plan_ripple(
                    &doc,
                    &[track_a, track_b],
                    Tick(i64::from(pivot_ticks) * 100),
                    i64::from(delta) * 100,
                    options,
                )
            }
        };

        let Ok(Some(plan)) = plan_result.map(dopesheet::EditOutcome::into_inner) else {
            continue;
        };

        let before_count = doc.clip_track(track_a).unwrap().clips().len()
            + doc.clip_track(track_b).unwrap().clips().len();
        let before_head = doc.history_head();

        if let Ok(Some(applied)) =
            apply_plan(&mut doc, &plan).map(dopesheet::EditOutcome::into_inner)
        {
            let _ = history.record(applied, "fuzz-nle");
            if doc.history_head() != before_head {
                let after_count = doc.clip_track(track_a).unwrap().clips().len()
                    + doc.clip_track(track_b).unwrap().clips().len();
                history.undo(&mut doc).expect("undo after valid NLE plan");
                let undone_count = doc.clip_track(track_a).unwrap().clips().len()
                    + doc.clip_track(track_b).unwrap().clips().len();
                assert_eq!(
                    before_count, undone_count,
                    "undo must restore exact clip count"
                );
                history.redo(&mut doc).expect("redo after undo");
                let redone_count = doc.clip_track(track_a).unwrap().clips().len()
                    + doc.clip_track(track_b).unwrap().clips().len();
                assert_eq!(
                    after_count, redone_count,
                    "redo must restore exact clip count"
                );
            }
        }
    }
});
