use alloc::vec::Vec;

use crate::curve::{
    AngleUnit, CurveModifier, CurveSmoothMode, EasingDir, EasingKind, EulerOrder, Extrapolation,
    Interpolation, KeyTangent, QuatInterp, TangentMode, WaveBlend, WaveShape,
};
use crate::error::{CoreError, Result};
use crate::id::SlotKey;
use crate::model::dto::{
    ArenaDto, ClipDtoV2, CurveTrackDto, DiscreteTrackDto, QuatTrackDto, TimebaseDto,
    TimelineDocDto, TrackDto, TrackKindDto, TransitionDtoV2,
};
use crate::model::{
    ChannelGroup, ClipLoopMode, ClipPlacementPolicy, ClipTimeWarp, Marker, TargetBinding,
    TimelineDoc, TrackProperties, TransitionCurve, UnitTag,
};
use crate::time::{TempoCurve, TempoPoint, Tick, TickRange, TimeSigChange};

use super::{
    COMPOSITION, CORE, DISCRETE_META, DSBIN_HEADER_LEN, DSBIN_MAGIC, FADES, HAS_COMPOSITION,
    HAS_DISCRETE_META, HAS_FADES, HAS_KEY_TYPES, HAS_TANGENT_FLAGS, HAS_TRANSITIONS, KEY_TYPES,
    REQUIRED, TANGENT_FLAGS, TRANSITIONS, crc32,
};
use crate::model::{
    DiscreteKind, FadeCurve, FadeEnvelope, LayerOrderPolicy, LayerStackDirection, PayloadMetaKey,
};

pub(super) fn encode_doc_into(doc: &TimelineDoc, out: &mut Vec<u8>, version: u16) -> Result<()> {
    let legacy = version == 1;
    let dto = TimelineDocDto::from(doc);
    out.clear();
    out.resize(DSBIN_HEADER_LEN, 0);

    let mut w = Writer { out };
    let mut mask = 0;
    if !dto.clips.live.is_empty() {
        mask |= HAS_FADES;
    }
    if !dto.transitions.live.is_empty() {
        mask |= HAS_TRANSITIONS;
    }
    if doc.layer_order_policy() != LayerOrderPolicy::TrackTreePreorder
        || doc.layer_stack_direction() != LayerStackDirection::TopDown
    {
        mask |= HAS_COMPOSITION;
    }
    let has_key_types = dto.tracks.live.iter().any(|(_, t)| match &t.kind {
        TrackKindDto::Curve(c) => !c.key_types.is_empty(),
        TrackKindDto::Quat(q) => !q.key_types.is_empty(),
        TrackKindDto::Discrete(d) => !d.key_types.is_empty(),
        _ => false,
    });
    if has_key_types {
        mask |= HAS_KEY_TYPES;
    }
    // Emit TANGENT_FLAGS whenever any key has non-zero flags OR any Aligned/Free key is
    // non-weighted, so decoding unambiguously distinguishes explicit v0.8 flags from legacy files.
    let has_tangent_flags = dto.tracks.live.iter().any(|(_, t)| match &t.kind {
        TrackKindDto::Curve(c) => c.tangents.iter().any(|tan| {
            !tan.flags.is_empty()
                || (matches!(tan.tangent_mode, TangentMode::Aligned | TangentMode::Free)
                    && !tan.is_weighted())
        }),
        _ => false,
    });
    if has_tangent_flags {
        mask |= HAS_TANGENT_FLAGS;
    }
    let has_discrete_meta = !dto.payload_meta.is_empty()
        || dto.tracks.live.iter().any(
            |(_, t)| matches!(&t.kind, TrackKindDto::Discrete(d) if d.kind != DiscreteKind::Opaque),
        );
    if has_discrete_meta {
        mask |= HAS_DISCRETE_META;
    }
    let core = if legacy {
        None
    } else {
        let start = w.begin(CORE);
        w.write_u8(mask);
        Some(start)
    };
    w.write_u64(dto.doc_id.0);
    w.write_u64(dto.history_head.0);
    w.write_u64(dto.publish_rev);
    w.write_u64(dto.preview_seq);

    write_timebase(&mut w, &dto.timebase)?;
    write_arena(&mut w, &dto.tracks, write_track)?;
    write_slot_slice(&mut w, &dto.root_tracks)?;
    write_arena(&mut w, &dto.clips, |w, clip| {
        write_clip(w, clip, legacy);
        Ok(())
    })?;
    write_arena(&mut w, &dto.transitions, |w, edge| {
        write_transition(w, edge, legacy);
        Ok(())
    })?;
    write_arena(&mut w, &dto.markers, write_marker)?;
    write_arena(&mut w, &dto.link_groups, |w, clips| {
        write_slot_slice(w, clips)
    })?;
    write_arena(&mut w, &dto.channel_groups, |w, group| {
        write_channel_group(w, group);
        Ok(())
    })?;

    if let Some(start) = core {
        w.finish(start)?;
        if mask & HAS_FADES != 0 {
            let start = w.begin(FADES);
            w.write_len(dto.clips.live.len())?;
            for (id, clip) in &dto.clips.live {
                w.write_slot(*id);
                let fades = clip.fades.expect("canonical clip");
                for fade in [fades.incoming, fades.outgoing] {
                    w.write_bool(fade.is_some());
                    if let Some(fade) = fade {
                        w.envelope(fade);
                    }
                }
            }
            w.finish(start)?;
        }
        if mask & HAS_TRANSITIONS != 0 {
            let start = w.begin(TRANSITIONS);
            w.write_len(dto.transitions.live.len())?;
            for (id, edge) in &dto.transitions.live {
                w.write_slot(*id);
                let envelope = edge.envelope.expect("canonical transition");
                w.envelope(envelope.phase);
                w.write_slot(envelope.rising_clip);
            }
            w.finish(start)?;
        }
        if mask & HAS_COMPOSITION != 0 {
            let start = w.begin(COMPOSITION);
            w.write_u8(match doc.layer_order_policy() {
                LayerOrderPolicy::TrackTreePreorder => 0,
                LayerOrderPolicy::Explicit => 1,
                LayerOrderPolicy::LegacySlotOrder => 2,
            });
            w.write_bool(doc.layer_stack_direction() == LayerStackDirection::BottomUp);
            write_slot_slice(&mut w, doc.explicit_layer_order())?;
            w.finish(start)?;
        }
        if mask & HAS_KEY_TYPES != 0 {
            let start = w.begin(KEY_TYPES);
            let tracks_with_types = dto
                .tracks
                .live
                .iter()
                .filter(|(_, t)| match &t.kind {
                    TrackKindDto::Curve(c) => !c.key_types.is_empty(),
                    TrackKindDto::Quat(q) => !q.key_types.is_empty(),
                    TrackKindDto::Discrete(d) => !d.key_types.is_empty(),
                    _ => false,
                })
                .count();
            w.write_len(tracks_with_types)?;
            for (tid, track) in &dto.tracks.live {
                let slice: &[(crate::id::KeyId, crate::model::KeyframeType)] = match &track.kind {
                    TrackKindDto::Curve(c) if !c.key_types.is_empty() => &c.key_types,
                    TrackKindDto::Quat(q) if !q.key_types.is_empty() => &q.key_types,
                    TrackKindDto::Discrete(d) if !d.key_types.is_empty() => &d.key_types,
                    _ => continue,
                };
                w.write_slot(*tid);
                w.write_len(slice.len())?;
                for &(kid, kt) in slice {
                    w.write_slot(kid);
                    w.write_u8(kt.as_u8());
                }
            }
            w.finish(start)?;
        }
        if mask & HAS_TANGENT_FLAGS != 0 {
            let start = w.begin(TANGENT_FLAGS);
            let tracks_with_flags = dto
                .tracks
                .live
                .iter()
                .filter(|(_, t)| match &t.kind {
                    TrackKindDto::Curve(c) => c.tangents.iter().any(|tan| !tan.flags.is_empty()),
                    _ => false,
                })
                .count();
            w.write_len(tracks_with_flags)?;
            for (tid, track) in &dto.tracks.live {
                let TrackKindDto::Curve(c) = &track.kind else {
                    continue;
                };
                let count = c
                    .tangents
                    .iter()
                    .filter(|tan| !tan.flags.is_empty())
                    .count();
                if count == 0 {
                    continue;
                }
                w.write_slot(*tid);
                w.write_len(count)?;
                for (dense_idx, tan) in c.tangents.iter().enumerate() {
                    if !tan.flags.is_empty() {
                        w.write_len(dense_idx)?;
                        w.write_u8(tan.flags.bits());
                    }
                }
            }
            w.finish(start)?;
        }
        if mask & HAS_DISCRETE_META != 0 {
            let start = w.begin(DISCRETE_META);
            let kind_count = dto
                .tracks
                .live
                .iter()
                .filter(|(_, t)| {
                    matches!(&t.kind, TrackKindDto::Discrete(d) if d.kind != DiscreteKind::Opaque)
                })
                .count();
            w.write_len(kind_count)?;
            for (tid, track) in &dto.tracks.live {
                if let TrackKindDto::Discrete(d) = &track.kind
                    && d.kind != DiscreteKind::Opaque
                {
                    w.write_slot(*tid);
                    w.write_u8(d.kind.as_u8());
                }
            }
            w.write_len(dto.payload_meta.len())?;
            for (key, meta) in &dto.payload_meta {
                match *key {
                    PayloadMetaKey::Global(pid) => {
                        w.write_u8(0);
                        w.write_u64(pid.0);
                    }
                    PayloadMetaKey::Track(tid, pid) => {
                        w.write_u8(1);
                        w.write_slot(tid);
                        w.write_u64(pid.0);
                    }
                }
                w.write_u32(meta.color_token);
                w.write_str(&meta.label)?;
            }
            w.finish(start)?;
        }
    }
    let payload_len = out.len() - DSBIN_HEADER_LEN;
    let payload_len_u32 = u32::try_from(payload_len).map_err(|_| CoreError::ArithmeticOverflow)?;
    let checksum = crc32::crc32(&out[DSBIN_HEADER_LEN..]);

    out[0..4].copy_from_slice(&DSBIN_MAGIC);
    out[4..6].copy_from_slice(&version.to_le_bytes());
    out[6..8].copy_from_slice(&0u16.to_le_bytes());
    out[8..12].copy_from_slice(&payload_len_u32.to_le_bytes());
    out[12..16].copy_from_slice(&checksum.to_le_bytes());
    Ok(())
}

struct Writer<'a> {
    out: &'a mut Vec<u8>,
}

impl Writer<'_> {
    fn begin(&mut self, tag: u16) -> usize {
        self.write_u16(tag);
        self.write_u16(REQUIRED);
        self.write_u32(0);
        self.out.len()
    }
    fn finish(&mut self, start: usize) -> Result<()> {
        let len =
            u32::try_from(self.out.len() - start).map_err(|_| CoreError::ArithmeticOverflow)?;
        self.out[start - 4..start].copy_from_slice(&len.to_le_bytes());
        Ok(())
    }
    fn envelope(&mut self, fade: FadeEnvelope) {
        self.write_i64(fade.start.0);
        self.write_i64(fade.duration.0);
        match fade.curve {
            FadeCurve::Linear => self.write_u8(0),
            FadeCurve::SmoothStep => self.write_u8(1),
            FadeCurve::CubicBezier { x1, y1, x2, y2 } => {
                self.write_u8(2);
                for v in [x1, y1, x2, y2] {
                    self.write_f64(v);
                }
            }
            FadeCurve::Exponential { exponent } => {
                self.write_u8(3);
                self.write_f64(exponent);
            }
        }
    }

    #[inline]
    fn write_u8(&mut self, v: u8) {
        self.out.push(v);
    }

    #[inline]
    fn write_bool(&mut self, v: bool) {
        self.write_u8(u8::from(v));
    }

    #[inline]
    fn write_u16(&mut self, v: u16) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn write_u32(&mut self, v: u32) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn write_u64(&mut self, v: u64) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn write_i64(&mut self, v: i64) {
        self.out.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn write_f64(&mut self, v: f64) {
        self.out.extend_from_slice(&v.to_bits().to_le_bytes());
    }

    #[inline]
    fn write_len(&mut self, len: usize) -> Result<()> {
        let len_u32 = u32::try_from(len).map_err(|_| CoreError::ArithmeticOverflow)?;
        self.write_u32(len_u32);
        Ok(())
    }

    #[inline]
    fn write_slot<K: SlotKey>(&mut self, id: K) {
        let raw = id.into_raw_slot();
        self.write_u32(raw.index);
        self.write_u32(raw.generation);
    }

    fn write_str(&mut self, s: &str) -> Result<()> {
        self.write_len(s.len())?;
        self.out.extend_from_slice(s.as_bytes());
        Ok(())
    }

    fn write_opt_f64(&mut self, v: Option<f64>) {
        match v {
            None => self.write_u8(0),
            Some(val) => {
                self.write_u8(1);
                self.write_f64(val);
            }
        }
    }

    fn write_opt_tick_range(&mut self, r: Option<TickRange>) {
        match r {
            None => self.write_u8(0),
            Some(range) => {
                self.write_u8(1);
                self.write_i64(range.start().0);
                self.write_i64(range.duration().0);
            }
        }
    }
}

fn write_slot_slice<K: SlotKey>(w: &mut Writer<'_>, items: &[K]) -> Result<()> {
    w.write_len(items.len())?;
    for &id in items {
        w.write_slot(id);
    }
    Ok(())
}

fn write_high_water(w: &mut Writer<'_>, pairs: &[(u32, u32)]) -> Result<()> {
    w.write_len(pairs.len())?;
    for &(slot, max_gen) in pairs {
        w.write_u32(slot);
        w.write_u32(max_gen);
    }
    Ok(())
}

fn write_arena<K: SlotKey, T>(
    w: &mut Writer<'_>,
    arena: &ArenaDto<K, T>,
    mut write_item: impl FnMut(&mut Writer<'_>, &T) -> Result<()>,
) -> Result<()> {
    w.write_len(arena.live.len())?;
    for (id, entry) in &arena.live {
        w.write_slot(*id);
        write_item(w, entry)?;
    }
    write_slot_slice(w, &arena.vacant)?;
    write_high_water(w, &arena.high_water)
}

fn write_timebase(w: &mut Writer<'_>, tb: &TimebaseDto) -> Result<()> {
    w.write_i64(tb.ticks_per_second);
    w.write_u32(tb.frame_rate.num());
    w.write_u32(tb.frame_rate.den());
    w.write_len(tb.tempo_points.len())?;
    for &TempoPoint { beat, bpm, curve } in &tb.tempo_points {
        w.write_f64(beat);
        w.write_f64(bpm);
        w.write_u8(match curve {
            TempoCurve::Constant => 0,
            TempoCurve::LinearRamp => 1,
        });
    }
    w.write_len(tb.time_signatures.len())?;
    for TimeSigChange {
        bar,
        numerator,
        denominator,
        beat_grouping,
    } in &tb.time_signatures
    {
        w.write_i64(*bar);
        w.write_u16(*numerator);
        w.write_u16(*denominator);
        match beat_grouping {
            None => w.write_u8(0),
            Some(group) => {
                let slice = group.as_slice();
                w.write_u8(slice.len() as u8);
                w.out.extend_from_slice(slice);
            }
        }
    }
    Ok(())
}

fn write_track(w: &mut Writer<'_>, track: &TrackDto) -> Result<()> {
    write_track_properties(w, &track.properties)?;
    w.write_u64(track.revision);
    match track.parent {
        None => w.write_u8(0),
        Some(parent) => {
            w.write_u8(1);
            w.write_slot(parent);
        }
    }
    write_slot_slice(w, &track.children)?;
    match &track.kind {
        TrackKindDto::Group => w.write_u8(0),
        TrackKindDto::Curve(curve) => {
            w.write_u8(1);
            write_curve_track(w, curve)?;
        }
        TrackKindDto::Quat(quat) => {
            w.write_u8(2);
            write_quat_track(w, quat)?;
        }
        TrackKindDto::Clip { policy, clips } => {
            w.write_u8(3);
            w.write_u8(match policy {
                ClipPlacementPolicy::StrictNonOverlapping => 0,
                ClipPlacementPolicy::AllowCrossfadeOverlap => 1,
            });
            write_slot_slice(w, clips)?;
        }
        TrackKindDto::Discrete(discrete) => {
            w.write_u8(4);
            write_discrete_track(w, discrete)?;
        }
        TrackKindDto::Marker { markers } => {
            w.write_u8(5);
            write_slot_slice(w, markers)?;
        }
    }
    Ok(())
}

fn write_track_properties(w: &mut Writer<'_>, props: &TrackProperties) -> Result<()> {
    w.write_str(&props.name)?;
    w.write_u32(props.flags.bits());
    match props.unit {
        UnitTag::Unitless => w.write_u8(0),
        UnitTag::Meters => w.write_u8(1),
        UnitTag::Degrees => w.write_u8(2),
        UnitTag::Radians => w.write_u8(3),
        UnitTag::Normalized01 => w.write_u8(4),
        UnitTag::Seconds => w.write_u8(5),
        UnitTag::Pixels => w.write_u8(6),
        UnitTag::Custom(tag) => {
            w.write_u8(7);
            w.write_u32(tag);
        }
    }
    match props.binding {
        None => w.write_u8(0),
        Some(TargetBinding { slot, channel }) => {
            w.write_u8(1);
            w.write_u32(slot.0);
            w.write_u32(channel.0);
        }
    }
    Ok(())
}

fn write_curve_track(w: &mut Writer<'_>, curve: &CurveTrackDto) -> Result<()> {
    let key_count = curve.times.len();
    if curve.values.len() != key_count
        || curve.tangents.len() != key_count
        || curve.dense_to_key.len() != key_count
    {
        return Err(CoreError::InvariantViolation(
            "mismatched curve SoA lengths during encode",
        ));
    }
    w.write_len(key_count)?;
    for &Tick(t) in &curve.times {
        w.write_i64(t);
    }
    for &v in &curve.values {
        w.write_f64(v);
    }
    for &tangent in &curve.tangents {
        write_key_tangent(w, tangent);
    }
    for &id in &curve.dense_to_key {
        w.write_slot(id);
    }
    w.write_len(curve.pre_values.len())?;
    for &(id, val) in &curve.pre_values {
        w.write_slot(id);
        w.write_f64(val);
    }
    write_slot_slice(w, &curve.vacant_keys)?;
    write_high_water(w, &curve.key_high_water)?;
    w.write_f64(curve.default_value);
    w.write_len(curve.modifiers.len())?;
    for &modifier in &curve.modifiers {
        write_curve_modifier(w, modifier);
    }
    w.write_u8(match curve.smooth_mode {
        CurveSmoothMode::LocalAuto => 0,
        CurveSmoothMode::ContinuousAccel => 1,
    });
    w.write_bool(curve.cyclic_handles);
    w.write_u8(extrap_tag(curve.pre_extrapolation));
    w.write_u8(extrap_tag(curve.post_extrapolation));
    Ok(())
}

fn write_key_tangent(w: &mut Writer<'_>, t: KeyTangent) {
    w.write_f64(t.in_dt);
    w.write_f64(t.in_dv);
    w.write_f64(t.out_dt);
    w.write_f64(t.out_dv);
    match t.interpolation {
        Interpolation::Constant => w.write_u8(0),
        Interpolation::Linear => w.write_u8(1),
        Interpolation::CubicBezier => w.write_u8(2),
        Interpolation::Easing(spec) => {
            w.write_u8(3);
            w.write_u8(match spec.kind {
                EasingKind::Quad => 0,
                EasingKind::Cubic => 1,
                EasingKind::Quart => 2,
                EasingKind::Quint => 3,
                EasingKind::Sine => 4,
                EasingKind::Expo => 5,
                EasingKind::Circ => 6,
                EasingKind::Back => 7,
                EasingKind::Bounce => 8,
                EasingKind::Elastic => 9,
            });
            w.write_u8(match spec.dir {
                EasingDir::In => 0,
                EasingDir::Out => 1,
                EasingDir::InOut => 2,
            });
        }
    }
    w.write_u8(match t.tangent_mode {
        TangentMode::AutoClamped => 0,
        TangentMode::Auto => 1,
        TangentMode::Vector => 2,
        TangentMode::Aligned => 3,
        TangentMode::Free => 4,
    });
}

fn extrap_tag(extrap: Extrapolation) -> u8 {
    match extrap {
        Extrapolation::Hold => 0,
        Extrapolation::Linear => 1,
        Extrapolation::Cycle => 2,
        Extrapolation::CycleWithOffset => 3,
        Extrapolation::PingPong => 4,
    }
}

fn write_curve_modifier(w: &mut Writer<'_>, m: CurveModifier) {
    match m {
        CurveModifier::Stepped {
            step_ticks,
            offset_ticks,
            range,
        } => {
            w.write_u8(0);
            w.write_i64(step_ticks.0);
            w.write_i64(offset_ticks.0);
            w.write_opt_tick_range(range);
        }
        CurveModifier::Noise {
            scale_ticks,
            strength,
            phase_ticks,
            seed,
            octaves,
            range,
        } => {
            w.write_u8(1);
            w.write_f64(scale_ticks);
            w.write_f64(strength);
            w.write_f64(phase_ticks);
            w.write_u64(seed);
            w.write_u8(octaves);
            w.write_opt_tick_range(range);
        }
        CurveModifier::Wave {
            shape,
            blend,
            period_ticks,
            amplitude,
            phase,
            offset,
            range,
        } => {
            w.write_u8(2);
            w.write_u8(match shape {
                WaveShape::Sine => 0,
                WaveShape::Triangle => 1,
                WaveShape::Square => 2,
            });
            w.write_u8(match blend {
                WaveBlend::Additive => 0,
                WaveBlend::Multiplicative => 1,
            });
            w.write_f64(period_ticks);
            w.write_f64(amplitude);
            w.write_f64(phase);
            w.write_f64(offset);
            w.write_opt_tick_range(range);
        }
        CurveModifier::Limits {
            min_v,
            max_v,
            range,
        } => {
            w.write_u8(3);
            w.write_opt_f64(min_v);
            w.write_opt_f64(max_v);
            w.write_opt_tick_range(range);
        }
    }
}

fn write_quat_track(w: &mut Writer<'_>, quat: &QuatTrackDto) -> Result<()> {
    let key_count = quat.times.len();
    if quat.quats.len() != key_count
        || quat.interps.len() != key_count
        || quat.dense_to_key.len() != key_count
    {
        return Err(CoreError::InvariantViolation(
            "mismatched quat SoA lengths during encode",
        ));
    }
    w.write_len(key_count)?;
    for &Tick(t) in &quat.times {
        w.write_i64(t);
    }
    for q in &quat.quats {
        for &c in q {
            w.write_f64(c);
        }
    }
    for &interp in &quat.interps {
        w.write_u8(match interp {
            QuatInterp::Constant => 0,
            QuatInterp::Slerp => 1,
            QuatInterp::Squad => 2,
            QuatInterp::CubicHermite => 3,
        });
    }
    let has_tangents = !quat.in_tangents.is_empty() || !quat.out_tangents.is_empty();
    w.write_bool(has_tangents);
    if has_tangents {
        if quat.in_tangents.len() != key_count || quat.out_tangents.len() != key_count {
            return Err(CoreError::InvariantViolation(
                "mismatched quat tangent lengths during encode",
            ));
        }
        for t in &quat.in_tangents {
            for &c in t {
                w.write_f64(c);
            }
        }
        for t in &quat.out_tangents {
            for &c in t {
                w.write_f64(c);
            }
        }
    }
    for &id in &quat.dense_to_key {
        w.write_slot(id);
    }
    write_slot_slice(w, &quat.vacant_keys)?;
    write_high_water(w, &quat.key_high_water)
}

fn write_discrete_track(w: &mut Writer<'_>, discrete: &DiscreteTrackDto) -> Result<()> {
    let key_count = discrete.times.len();
    if discrete.payloads.len() != key_count || discrete.dense_to_key.len() != key_count {
        return Err(CoreError::InvariantViolation(
            "mismatched discrete SoA lengths during encode",
        ));
    }
    w.write_len(key_count)?;
    for &Tick(t) in &discrete.times {
        w.write_i64(t);
    }
    for &payload in &discrete.payloads {
        w.write_u64(payload.0);
    }
    for &id in &discrete.dense_to_key {
        w.write_slot(id);
    }
    write_slot_slice(w, &discrete.vacant_keys)?;
    write_high_water(w, &discrete.key_high_water)
}

fn write_clip(w: &mut Writer<'_>, clip: &ClipDtoV2, legacy: bool) {
    w.write_slot(clip.id);
    w.write_i64(clip.start.0);
    w.write_i64(clip.duration.0);
    w.write_i64(clip.source_in.0);
    w.write_u32(clip.source_rate.num());
    w.write_u32(clip.source_rate.den());
    w.write_opt_tick_range(clip.available_range);
    w.write_u8(match clip.loop_mode {
        ClipLoopMode::Clamp => 0,
        ClipLoopMode::Loop => 1,
        ClipLoopMode::PingPong => 2,
    });
    w.write_i64(clip.warp_phase_offset.0);
    match clip.time_warp {
        ClipTimeWarp::Linear(speed) => {
            w.write_u8(0);
            w.write_f64(speed);
        }
        ClipTimeWarp::Curve(curve_ref) => {
            w.write_u8(1);
            w.write_slot(curve_ref.track_id());
        }
    }
    if legacy {
        let fades = clip.fades.expect("validated v1 clip");
        w.write_i64(fades.legacy_fade_in().0);
        w.write_i64(fades.legacy_fade_out(clip.duration).0);
    }
    match clip.link_group {
        None => w.write_u8(0),
        Some(group) => {
            w.write_u8(1);
            w.write_slot(group);
        }
    }
    w.write_u64(clip.payload.0);
}

fn write_transition(w: &mut Writer<'_>, edge: &TransitionDtoV2, legacy: bool) {
    w.write_slot(edge.id);
    w.write_slot(edge.track);
    w.write_slot(edge.left_clip);
    w.write_slot(edge.right_clip);
    if !legacy {
        return;
    }
    w.write_u8(
        match edge
            .envelope
            .and_then(|e| e.legacy_curve())
            .expect("validated v1 transition")
        {
            TransitionCurve::Linear => 0,
            TransitionCurve::SmoothStep => 1,
        },
    );
}

fn write_marker(w: &mut Writer<'_>, marker: &Marker) -> Result<()> {
    w.write_slot(marker.id);
    w.write_i64(marker.range.start().0);
    w.write_i64(marker.range.duration().0);
    w.write_u64(marker.payload.0);
    w.write_u32(marker.color_token);
    w.write_str(&marker.label)
}

fn write_channel_group(w: &mut Writer<'_>, group: &ChannelGroup) {
    match *group {
        ChannelGroup::Vec2(tracks) => {
            w.write_u8(0);
            for t in tracks {
                w.write_slot(t);
            }
        }
        ChannelGroup::Vec3(tracks) => {
            w.write_u8(1);
            for t in tracks {
                w.write_slot(t);
            }
        }
        ChannelGroup::Vec4(tracks) => {
            w.write_u8(2);
            for t in tracks {
                w.write_slot(t);
            }
        }
        ChannelGroup::ColorRgba(tracks) => {
            w.write_u8(3);
            for t in tracks {
                w.write_slot(t);
            }
        }
        ChannelGroup::Euler {
            tracks,
            order,
            unit,
        } => {
            w.write_u8(4);
            for t in tracks {
                w.write_slot(t);
            }
            w.write_u8(match order {
                EulerOrder::Xyz => 0,
                EulerOrder::Xzy => 1,
                EulerOrder::Yxz => 2,
                EulerOrder::Yzx => 3,
                EulerOrder::Zxy => 4,
                EulerOrder::Zyx => 5,
            });
            w.write_u8(match unit {
                AngleUnit::Degrees => 0,
                AngleUnit::Radians => 1,
            });
        }
    }
}
