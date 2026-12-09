#![no_main]

use arbitrary::Arbitrary;
use dopesheet::DocId;
use dopesheet::curve::{
    Interpolation, KeyTangent, SimplifyMode, SimplifyOptions, simplify_curve_bezier,
};
use dopesheet::eval::evaluate_curve_at;
use dopesheet::model::{CurveKey, CurveTrack, TimelineDoc, TrackKind};
use dopesheet::time::{Tick, TickReal};
use libfuzzer_sys::fuzz_target;

#[derive(Arbitrary, Debug)]
struct RawKey {
    dt: u16,
    value_milli: i16,
    pre_delta_milli: Option<i16>,
    constant: bool,
    pinned: bool,
}

#[derive(Arbitrary, Debug)]
struct FuzzInput {
    keys: Vec<RawKey>,
    max_error_milli: u16,
    free_weighted: bool,
    preserve_discontinuities: bool,
}

fuzz_target!(|input: FuzzInput| {
    if input.keys.len() < 2 || input.keys.len() > 64 {
        return;
    }

    let mut tick: i64 = 0;
    let mut keys = Vec::with_capacity(input.keys.len());
    let mut pinned = Vec::new();
    for (idx, raw) in input.keys.iter().enumerate() {
        let step = i64::from(raw.dt).max(1) * 1_000;
        tick = tick.saturating_add(step);
        let value = f64::from(raw.value_milli) * 0.01;
        let tangent = KeyTangent {
            interpolation: if raw.constant {
                Interpolation::Constant
            } else {
                Interpolation::Linear
            },
            ..KeyTangent::default()
        };
        let mut key = CurveKey::new(Tick(tick), value, tangent);
        if let Some(delta) = raw.pre_delta_milli {
            if delta != 0 {
                key.pre_value = Some(value + f64::from(delta) * 0.01);
            }
        }
        if raw.pinned {
            pinned.push(idx);
        }
        keys.push(key);
    }

    let max_error = (f64::from(input.max_error_milli).max(1.0)) * 0.001;
    let options = SimplifyOptions {
        max_error,
        mode: if input.free_weighted {
            SimplifyMode::FreeWeighted
        } else {
            SimplifyMode::StandardThird
        },
        preserve_discontinuities: input.preserve_discontinuities,
        max_split_budget: Some(128),
    };

    let Ok(simplified) = simplify_curve_bezier(&keys, &pinned, options) else {
        return;
    };

    assert!(simplified.len() >= 2);
    assert_eq!(simplified.first().unwrap().tick, keys.first().unwrap().tick);
    assert_eq!(simplified.last().unwrap().tick, keys.last().unwrap().tick);
    for pair in simplified.windows(2) {
        assert!(
            pair[0].tick < pair[1].tick,
            "output ticks must stay strictly increasing"
        );
    }
    for &idx in &pinned {
        let target = keys[idx].tick;
        assert!(
            simplified.iter().any(|k| k.tick == target),
            "pinned key tick must survive simplification"
        );
    }

    // Build a real CurveTrack and verify error bound at every continuous interior sample.
    let mut track = CurveTrack::default();
    for key in simplified {
        track
            .insert_key(key)
            .expect("simplified keys must insert cleanly into CurveTrack");
    }
    let mut doc = TimelineDoc::new(DocId(1));
    let track_id = doc.add_track(None, TrackKind::Curve(track)).unwrap();
    for (idx, orig) in keys.iter().enumerate() {
        let is_jump = orig.pre_value.is_some()
            || (idx > 0 && keys[idx - 1].tangent.interpolation == Interpolation::Constant);
        if is_jump {
            continue;
        }
        let sampled = evaluate_curve_at(&doc, track_id, TickReal::from_tick(orig.tick), None)
            .expect("simplified curve evaluation");
        assert!(
            (sampled - orig.value).abs() <= max_error + 1e-4,
            "error {} exceeded tolerance {} at tick {}",
            (sampled - orig.value).abs(),
            max_error,
            orig.tick.0
        );
    }
});
