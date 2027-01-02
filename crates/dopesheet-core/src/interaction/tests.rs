use alloc::{vec, vec::Vec};

use crate::curve::{Interpolation, KeyTangent, TangentMode};
use crate::id::{ClipId, DocId, KeyId, LeaseId, PayloadId, SessionId, TrackId};
use crate::model::preview::{ReadView, ResolvedCurveTrack};
use crate::model::{Clip, ClipTrack, CurveKey, CurveTrack, TimelineDoc, TrackKind};
use crate::time::{FrameRate, Tick, TickRange, TickReal};
use crate::view::Viewport2D;

use super::geometry::Point;
use super::{
    InputOutcome, LeaseEvent, Modifiers, PointerButton, TimelineInput, TimelineKey, TimelineSession,
};

mod authoring;
mod clips;
#[cfg(not(feature = "nle"))]
mod edit_only;
mod effects;
mod host;
mod pane;
mod playback_snap;
mod projection;
mod sessions;
mod wave2b;
mod wave3_motion;
mod wave4_fades_loop_holds;
mod wave6;

fn viewport() -> Viewport2D {
    Viewport2D {
        time_spanned: 400.0,
        canvas_px: (400.0, 280.0),
        value_min: -3.0,
        value_max: 3.0,
        ..Viewport2D::default()
    }
}

fn session(id: u64) -> TimelineSession {
    let mut session = TimelineSession::new(SessionId(id), viewport());
    session.snap_config.enabled_time = false;
    session.playback_mut().seek(Tick(-100).into());
    session
}

fn key(tick: i64, value: f64) -> CurveKey {
    CurveKey::new(
        Tick(tick),
        value,
        KeyTangent {
            interpolation: Interpolation::Linear,
            tangent_mode: TangentMode::Free,
            ..KeyTangent::default()
        },
    )
}

fn add_curve<const N: usize>(
    doc: &mut TimelineDoc,
    parent: Option<TrackId>,
    keys: [CurveKey; N],
) -> (TrackId, [KeyId; N]) {
    let mut curve = CurveTrack::default();
    let ids = keys.map(|key| curve.insert_key(key).unwrap());
    (doc.add_track(parent, TrackKind::Curve(curve)).unwrap(), ids)
}

fn range(start: i64, end: i64) -> TickRange {
    TickRange::try_new(Tick(start), Tick(end - start)).unwrap()
}

fn clip(doc: &mut TimelineDoc, track: TrackId, start: i64, end: i64) -> ClipId {
    doc.add_clip(
        track,
        Clip::new(
            range(start, end),
            Tick(1000),
            FrameRate::default(),
            PayloadId(0),
        )
        .unwrap(),
    )
    .unwrap()
}

fn clip_track(doc: &mut TimelineDoc) -> TrackId {
    doc.add_track(None, TrackKind::Clip(ClipTrack::default()))
        .unwrap()
}

fn down(pointer_px: Point, modifiers: Modifiers) -> TimelineInput {
    TimelineInput::PointerDown {
        pointer_px,
        modifiers,
        button: PointerButton::Primary,
    }
}

fn motion(pointer_px: Point) -> TimelineInput {
    TimelineInput::PointerMove {
        pointer_px,
        modifiers: Modifiers::default(),
    }
}

fn up(pointer_px: Point) -> TimelineInput {
    TimelineInput::PointerUp {
        pointer_px,
        modifiers: Modifiers::default(),
        button: PointerButton::Primary,
    }
}

fn escape() -> TimelineInput {
    TimelineInput::KeyDown {
        key: TimelineKey::Escape,
        modifiers: Modifiers::default(),
    }
}

fn begin(session: &mut TimelineSession, doc: &mut TimelineDoc, pointer: Point) -> LeaseId {
    let InputOutcome {
        lease_event: Some(LeaseEvent::Begun(lease)),
        ..
    } = session
        .handle_input(doc, down(pointer, Modifiers::default()))
        .unwrap()
    else {
        panic!("expected a lease to begin at {pointer:?}");
    };
    lease
}

fn preview_keys(doc: &TimelineDoc, track: TrackId, view: ReadView) -> Vec<(KeyId, CurveKey)> {
    let ResolvedCurveTrack::Preview(curve) = doc.resolve_curve_track(track, view).unwrap() else {
        panic!("expected gesture keys")
    };
    curve
        .gesture_keys()
        .iter()
        .map(|key| (key.id, key.current))
        .collect()
}

fn times(doc: &TimelineDoc, track: TrackId, view: ReadView) -> &[Tick] {
    doc.resolve_curve_track(track, view)
        .unwrap()
        .samples()
        .times()
}

fn setup(id: u64) -> TimelineDoc {
    TimelineDoc::new(DocId(id))
}

fn real(tick: i64) -> TickReal {
    Tick(tick).into()
}
mod wave7a;
mod wave7b;
