use alloc::{string::String, vec::Vec};
use core::mem::size_of;

use crate::curve::{
    AngleUnit, CurveModifier, CurveSmoothMode, EasingDir, EasingKind, EasingSpec, EulerOrder,
    Extrapolation, Interpolation, KeyTangent, QuatInterp, TangentFlags, TangentMode, WaveBlend,
    WaveShape,
};
use crate::error::{CoreError, Result};
use crate::id::{
    BindingSlotId, ChannelPathId, ClipId, DocId, HistoryHeadId, LinkGroupId, MarkerId, PayloadId,
    RawSlotId, ScalarCurveRef, SlotKey, TrackId, TransitionId,
};
use crate::model::dto::{
    ArenaDto, ClipDtoV2, CurveTrackDto, DiscreteTrackDto, QuatTrackDto, TimebaseDto,
    TimelineDocDto, TrackDto, TrackKindDto, TransitionDtoV2, try_from_dto_with_work_budget,
};
use crate::model::{
    ChannelGroup, ClipLoopMode, ClipPlacementPolicy, ClipTimeWarp, Marker, TargetBinding,
    TimelineDoc, TrackFlags, TrackProperties, TransitionCurve, UnitTag,
};
use crate::time::{
    FrameRate, SmallGrouping, TempoCurve, TempoPoint, Tick, TickRange, TimeSigChange,
};

use super::{
    COMPOSITION, CORE, DISCRETE_META, DSBIN_HEADER_LEN, DecodeLimits, FADES, HAS_COMPOSITION,
    HAS_DISCRETE_META, HAS_FADES, HAS_KEY_TYPES, HAS_TANGENT_FLAGS, HAS_TRANSITIONS, KEY_TYPES,
    REQUIRED, TANGENT_FLAGS, TRANSITIONS, inspect_header,
};
use crate::model::{
    ClipFades, DiscreteKind, FadeCurve, FadeEnvelope, KeyframeType, LayerOrderPolicy,
    LayerStackDirection, PayloadMeta, PayloadMetaKey, TransitionEnvelope,
};

pub(super) fn decode_doc_with_limits(bytes: &[u8], limits: DecodeLimits) -> Result<TimelineDoc> {
    if bytes.len() > limits.max_input_bytes {
        return Err(CoreError::CapacityExceeded {
            required: bytes.len(),
            available: limits.max_input_bytes,
        });
    }
    let header = inspect_header(bytes)?;
    let payload = &bytes[DSBIN_HEADER_LEN..];
    match header.version {
        1 => read_core(Reader::new(payload, limits), None),
        2 => read_sections(Reader::new(payload, limits)),
        _ => Err(CoreError::InvariantViolation("unsupported dsbin version")),
    }
}

fn spend(limits: &mut DecodeLimits, units: usize) -> Result<()> {
    let remaining = limits.max_validation_work_units;
    limits.max_validation_work_units =
        remaining
            .checked_sub(units as u64)
            .ok_or(CoreError::CapacityExceeded {
                required: units,
                available: usize::try_from(remaining).unwrap_or(usize::MAX),
            })?;
    Ok(())
}

#[derive(Default)]
struct Sections<'a> {
    fades: Option<&'a [u8]>,
    transitions: Option<&'a [u8]>,
    composition: Option<&'a [u8]>,
    key_types: Option<&'a [u8]>,
    tangent_flags: Option<&'a [u8]>,
    discrete_meta: Option<&'a [u8]>,
}

fn read_sections(mut r: Reader<'_>) -> Result<TimelineDoc> {
    let mut sections = Sections::default();
    let mut core = None;
    let max = r.limits.max_sections();
    let mut count = 0;
    while !r.is_eof() {
        count += 1;
        if count > max {
            return Err(CoreError::CapacityExceeded {
                required: count,
                available: max,
            });
        }
        spend(&mut r.limits, 1)?;
        let tag = r.read_u16()?;
        let flags = r.read_u16()?;
        if flags & !REQUIRED != 0 {
            return Err(CoreError::InvariantViolation(
                "reserved dsbin section flags",
            ));
        }
        let len = r.read_len()?;
        let data = r.take(len)?;
        let slot = match tag {
            CORE => &mut core,
            FADES => &mut sections.fades,
            TRANSITIONS => &mut sections.transitions,
            COMPOSITION => &mut sections.composition,
            KEY_TYPES => &mut sections.key_types,
            TANGENT_FLAGS => &mut sections.tangent_flags,
            DISCRETE_META => &mut sections.discrete_meta,
            _ if flags == 0 => {
                spend(&mut r.limits, len)?;
                continue;
            }
            _ => {
                return Err(CoreError::InvariantViolation(
                    "unknown required dsbin section",
                ));
            }
        };
        if flags != REQUIRED || slot.replace(data).is_some() {
            return Err(CoreError::InvariantViolation(
                "optional or duplicate singleton section",
            ));
        }
    }
    let data = core.ok_or(CoreError::InvariantViolation("missing dsbin Core"))?;
    read_core(Reader::new(data, r.limits), Some(sections))
}

fn read_core<'a>(mut r: Reader<'a>, sections: Option<Sections<'a>>) -> Result<TimelineDoc> {
    let legacy = sections.is_none();
    if let Some(ref sections) = sections {
        let expected = (u8::from(sections.fades.is_some()) * HAS_FADES)
            | (u8::from(sections.transitions.is_some()) * HAS_TRANSITIONS)
            | (u8::from(sections.composition.is_some()) * HAS_COMPOSITION)
            | (u8::from(sections.key_types.is_some()) * HAS_KEY_TYPES)
            | (u8::from(sections.tangent_flags.is_some()) * HAS_TANGENT_FLAGS)
            | (u8::from(sections.discrete_meta.is_some()) * HAS_DISCRETE_META);
        if r.read_u8()? != expected {
            return Err(CoreError::InvariantViolation(
                "dsbin section manifest mismatch",
            ));
        }
    }
    let limits = r.limits;
    let doc_id = DocId(r.read_u64()?);
    let history_head = HistoryHeadId(r.read_u64()?);
    let publish_rev = r.read_u64()?;
    let preview_seq = r.read_u64()?;

    let timebase = read_timebase(&mut r)?;
    let tracks = read_arena(&mut r, ArenaKind::Tracks, read_track)?;
    let root_tracks = read_slot_vec(&mut r, limits.max_tracks)?;
    let clips = read_arena(&mut r, ArenaKind::Clips, |r| read_clip(r, legacy))?;
    let transitions = read_arena(&mut r, ArenaKind::Transitions { legacy }, |r| {
        read_transition(r, legacy)
    })?;
    let markers = read_arena(&mut r, ArenaKind::Markers, read_marker)?;
    let link_groups = read_arena(&mut r, ArenaKind::LinkGroups, |r| {
        read_slot_vec(r, limits.max_total_clips)
    })?;
    let channel_groups = read_arena(&mut r, ArenaKind::ChannelGroups, read_channel_group)?;

    if !r.is_eof() {
        return Err(CoreError::InvariantViolation(
            "unexpected trailing bytes in dsbin payload",
        ));
    }

    let mut dto = TimelineDocDto {
        schema_version: None,
        layer_order_policy: None,
        layer_stack_direction: None,
        explicit_layer_order: None,
        tangent_flags_explicit: None,
        payload_meta: Vec::new(),
        doc_id,
        history_head,
        publish_rev,
        preview_seq,
        timebase,
        tracks,
        root_tracks,
        clips,
        transitions,
        markers,
        link_groups,
        channel_groups,
    };
    if let Some(sections) = sections {
        dto.schema_version = Some(2);
        let mut policy = LayerOrderPolicy::TrackTreePreorder;
        let mut direction = LayerStackDirection::TopDown;
        let mut order = Vec::new();
        // Reuse the same reader counters across all bounded section windows.
        if let Some(data) = sections.composition {
            r.window(data)?;
            policy = match r.read_u8()? {
                0 => LayerOrderPolicy::TrackTreePreorder,
                1 => LayerOrderPolicy::Explicit,
                2 => LayerOrderPolicy::LegacySlotOrder,
                _ => return Err(CoreError::InvariantViolation("invalid layer order tag")),
            };
            if r.read_bool()? {
                direction = LayerStackDirection::BottomUp;
            }
            order = read_slot_vec(&mut r, limits.max_tracks)?;
            r.charge_memory(order.len().saturating_mul(64))?;
        }
        dto.layer_order_policy = Some(policy);
        dto.layer_stack_direction = Some(direction);
        dto.explicit_layer_order = Some(order);
        r.envelopes(sections.fades, &mut dto.clips.live, |r, c| {
            c.fades = Some(ClipFades {
                incoming: r.optional_fade()?,
                outgoing: r.optional_fade()?,
            });
            Ok(())
        })?;
        r.envelopes(sections.transitions, &mut dto.transitions.live, |r, e| {
            e.envelope = Some(TransitionEnvelope {
                phase: r.fade()?,
                rising_clip: r.read_slot()?,
            });
            Ok(())
        })?;
        if let Some(data) = sections.key_types {
            r.window(data)?;
            read_key_types_section(&mut r, &mut dto.tracks.live)?;
        }
        if let Some(data) = sections.tangent_flags {
            r.window(data)?;
            read_tangent_flags_section(&mut r, &mut dto.tracks.live)?;
            dto.tangent_flags_explicit = Some(true);
        }
        if let Some(data) = sections.discrete_meta {
            r.window(data)?;
            dto.payload_meta = read_discrete_meta_section(&mut r, &mut dto.tracks.live)?;
        }
        if !r.is_eof() {
            return Err(CoreError::InvariantViolation("trailing section bytes"));
        }
    }
    try_from_dto_with_work_budget(dto, Some(r.limits.max_validation_work_units))
}

fn read_key_types_section(
    r: &mut Reader<'_>,
    live_tracks: &mut [(TrackId, TrackDto)],
) -> Result<()> {
    let track_count = r.read_len()?;
    if track_count == 0 {
        return Err(CoreError::InvariantViolation("empty key_types section"));
    }
    if track_count > live_tracks.len() {
        return Err(CoreError::InvariantViolation(
            "key_types track count exceeds live tracks",
        ));
    }
    spend(&mut r.limits, track_count)?;
    let mut cursor = 0_usize;
    let mut total_entries = 0_usize;
    for _ in 0..track_count {
        let tid: TrackId = r.read_slot()?;
        let rel = live_tracks[cursor..]
            .iter()
            .position(|(id, _)| *id == tid)
            .ok_or(CoreError::InvariantViolation(
                "key_types track out of order or missing",
            ))?;
        let idx = cursor + rel;
        cursor = idx + 1;

        let count = r.read_len()?;
        if count == 0 {
            return Err(CoreError::InvariantViolation("empty key_types track entry"));
        }
        total_entries = total_entries
            .checked_add(count)
            .ok_or(CoreError::ArithmeticOverflow)?;
        if total_entries > r.limits.max_total_keys {
            return Err(CoreError::CapacityExceeded {
                required: total_entries,
                available: r.limits.max_total_keys,
            });
        }
        let max_track_keys = match &live_tracks[idx].1.kind {
            TrackKindDto::Curve(c) => c.times.len(),
            TrackKindDto::Quat(q) => q.times.len(),
            TrackKindDto::Discrete(d) => d.times.len(),
            _ => {
                return Err(CoreError::InvariantViolation(
                    "key_types targets non-keyed track",
                ));
            }
        };
        if count > max_track_keys {
            return Err(CoreError::InvariantViolation(
                "key_types count exceeds track key count",
            ));
        }
        spend(&mut r.limits, count)?;
        let mut entries = r.alloc_vec(count, 9, 0)?;
        for _ in 0..count {
            let kid = r.read_slot()?;
            let kt = KeyframeType::from_u8(r.read_u8()?)
                .ok_or(CoreError::InvariantViolation("invalid keyframe type tag"))?;
            if kt == KeyframeType::Keyframe {
                return Err(CoreError::InvariantViolation(
                    "default keyframe type in sparse key_types section",
                ));
            }
            entries.push((kid, kt));
        }
        match &mut live_tracks[idx].1.kind {
            TrackKindDto::Curve(c) => c.key_types = entries,
            TrackKindDto::Quat(q) => q.key_types = entries,
            TrackKindDto::Discrete(d) => d.key_types = entries,
            _ => unreachable!(),
        }
    }
    Ok(())
}

fn read_tangent_flags_section(
    r: &mut Reader<'_>,
    live_tracks: &mut [(TrackId, TrackDto)],
) -> Result<()> {
    let track_count = r.read_len()?;
    if track_count > live_tracks.len() {
        return Err(CoreError::InvariantViolation(
            "tangent_flags track count exceeds live tracks",
        ));
    }
    spend(&mut r.limits, track_count)?;
    let mut cursor = 0_usize;
    let mut total_entries = 0_usize;
    for _ in 0..track_count {
        let tid: TrackId = r.read_slot()?;
        let rel = live_tracks[cursor..]
            .iter()
            .position(|(id, _)| *id == tid)
            .ok_or(CoreError::InvariantViolation(
                "tangent_flags track out of order or missing",
            ))?;
        let idx = cursor + rel;
        cursor = idx + 1;

        let TrackKindDto::Curve(ref mut curve) = live_tracks[idx].1.kind else {
            return Err(CoreError::InvariantViolation(
                "tangent_flags targets non-curve track",
            ));
        };
        let count = r.read_len()?;
        if count == 0 || count > curve.tangents.len() {
            return Err(CoreError::InvariantViolation(
                "invalid tangent_flags entry count",
            ));
        }
        total_entries = total_entries
            .checked_add(count)
            .ok_or(CoreError::ArithmeticOverflow)?;
        if total_entries > r.limits.max_total_keys {
            return Err(CoreError::CapacityExceeded {
                required: total_entries,
                available: r.limits.max_total_keys,
            });
        }
        let min_wire = count.checked_mul(5).ok_or(CoreError::ArithmeticOverflow)?;
        if min_wire > r.remaining() {
            return Err(CoreError::InvariantViolation(
                "tangent_flags exceeds remaining section bytes",
            ));
        }
        spend(&mut r.limits, count)?;
        let mut prev_dense: Option<usize> = None;
        for _ in 0..count {
            let dense_idx = r.read_len()?;
            if dense_idx >= curve.tangents.len() || prev_dense.is_some_and(|prev| dense_idx <= prev)
            {
                return Err(CoreError::InvariantViolation(
                    "tangent_flags dense index invalid or unordered",
                ));
            }
            prev_dense = Some(dense_idx);
            let bits = r.read_u8()?;
            let flags = TangentFlags::from_bits(bits)
                .ok_or(CoreError::InvariantViolation("invalid tangent_flags bits"))?;
            if flags.is_empty()
                || (flags.contains(TangentFlags::MIRRORED_WEIGHT)
                    && !flags.contains(TangentFlags::WEIGHTED))
            {
                return Err(CoreError::InvariantViolation(
                    "zero or invalid tangent_flags combination",
                ));
            }
            curve.tangents[dense_idx].flags = flags;
        }
    }
    Ok(())
}

fn read_discrete_meta_section(
    r: &mut Reader<'_>,
    live_tracks: &mut [(TrackId, TrackDto)],
) -> Result<Vec<(PayloadMetaKey, PayloadMeta)>> {
    let kind_count = r.read_len()?;
    if kind_count > live_tracks.len() {
        return Err(CoreError::InvariantViolation(
            "discrete_meta kind count exceeds live tracks",
        ));
    }
    spend(&mut r.limits, kind_count)?;
    let mut cursor = 0_usize;
    for _ in 0..kind_count {
        let tid: TrackId = r.read_slot()?;
        let rel = live_tracks[cursor..]
            .iter()
            .position(|(id, _)| *id == tid)
            .ok_or(CoreError::InvariantViolation(
                "discrete_meta track out of order or missing",
            ))?;
        let idx = cursor + rel;
        cursor = idx + 1;
        let TrackKindDto::Discrete(ref mut disc) = live_tracks[idx].1.kind else {
            return Err(CoreError::InvariantViolation(
                "discrete_meta kind targets non-discrete track",
            ));
        };
        let kind = DiscreteKind::from_u8(r.read_u8()?)
            .ok_or(CoreError::InvariantViolation("invalid discrete kind tag"))?;
        if kind == DiscreteKind::Opaque {
            return Err(CoreError::InvariantViolation(
                "default discrete kind in sparse discrete_meta section",
            ));
        }
        disc.kind = kind;
    }

    let meta_count = r.read_len()?;
    if kind_count == 0 && meta_count == 0 {
        return Err(CoreError::InvariantViolation("empty discrete_meta section"));
    }
    if meta_count > r.limits.max_total_keys {
        return Err(CoreError::CapacityExceeded {
            required: meta_count,
            available: r.limits.max_total_keys,
        });
    }
    spend(&mut r.limits, meta_count)?;
    // Minimum wire per entry: scope(1) + payload(8) + color(4) + label_len(4) = 17 B.
    let mut entries = r.alloc_vec(meta_count, 17, 0)?;
    for _ in 0..meta_count {
        let key = match r.read_u8()? {
            0 => PayloadMetaKey::Global(PayloadId(r.read_u64()?)),
            1 => PayloadMetaKey::Track(r.read_slot()?, PayloadId(r.read_u64()?)),
            _ => {
                return Err(CoreError::InvariantViolation(
                    "invalid payload_meta scope tag",
                ));
            }
        };
        let color_token = r.read_u32()?;
        let label = r.read_str()?;
        entries.push((key, PayloadMeta { label, color_token }));
    }
    Ok(entries)
}

#[derive(Clone, Copy)]
enum ArenaKind {
    Tracks,
    Clips,
    Transitions { legacy: bool },
    Markers,
    LinkGroups,
    ChannelGroups,
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    limits: DecodeLimits,
    peak_mem_bytes: usize,
    total_keys: usize,
}

impl<'a> Reader<'a> {
    fn window(&mut self, data: &'a [u8]) -> Result<()> {
        if !self.is_eof() {
            return Err(CoreError::InvariantViolation("trailing section bytes"));
        }
        self.data = data;
        self.pos = 0;
        Ok(())
    }

    fn envelopes<K: SlotKey, T>(
        &mut self,
        data: Option<&'a [u8]>,
        items: &mut [(K, T)],
        mut read: impl FnMut(&mut Self, &mut T) -> Result<()>,
    ) -> Result<()> {
        if items.is_empty() && data.is_none() {
            return Ok(());
        }
        self.window(data.ok_or(CoreError::InvariantViolation("missing envelope section"))?)?;
        if self.read_len()? != items.len() {
            return Err(CoreError::InvariantViolation("invalid envelope count"));
        }
        spend(&mut self.limits, items.len())?;
        for (id, item) in items {
            if self.read_slot::<K>()? != *id {
                return Err(CoreError::InvariantViolation("invalid envelope owner"));
            }
            read(self, item)?;
        }
        Ok(())
    }

    fn optional_fade(&mut self) -> Result<Option<FadeEnvelope>> {
        self.read_bool()?.then(|| self.fade()).transpose()
    }

    fn fade(&mut self) -> Result<FadeEnvelope> {
        let start = Tick(self.read_i64()?);
        let duration = Tick(self.read_i64()?);
        let curve = match self.read_u8()? {
            0 => FadeCurve::Linear,
            1 => FadeCurve::SmoothStep,
            2 => FadeCurve::CubicBezier {
                x1: self.read_f64()?,
                y1: self.read_f64()?,
                x2: self.read_f64()?,
                y2: self.read_f64()?,
            },
            3 => FadeCurve::Exponential {
                exponent: self.read_f64()?,
            },
            _ => return Err(CoreError::InvariantViolation("invalid fade curve tag")),
        };
        Ok(FadeEnvelope {
            start,
            duration,
            curve,
        })
    }

    fn new(data: &'a [u8], limits: DecodeLimits) -> Self {
        Self {
            data,
            pos: 0,
            limits,
            peak_mem_bytes: 0,
            total_keys: 0,
        }
    }

    #[inline]
    fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    #[inline]
    fn is_eof(&self) -> bool {
        self.pos == self.data.len()
    }

    fn charge_memory(&mut self, bytes: usize) -> Result<()> {
        let next = self
            .peak_mem_bytes
            .checked_add(bytes)
            .ok_or(CoreError::ArithmeticOverflow)?;
        if next > self.limits.max_peak_memory_bytes {
            return Err(CoreError::CapacityExceeded {
                required: next,
                available: self.limits.max_peak_memory_bytes,
            });
        }
        self.peak_mem_bytes = next;
        Ok(())
    }

    fn charge_keys(&mut self, count: usize) -> Result<()> {
        let next = self
            .total_keys
            .checked_add(count)
            .ok_or(CoreError::ArithmeticOverflow)?;
        if next > self.limits.max_total_keys {
            return Err(CoreError::CapacityExceeded {
                required: next,
                available: self.limits.max_total_keys,
            });
        }
        self.total_keys = next;
        Ok(())
    }

    /// Allocates a `Vec<T>` only after verifying wire-byte sufficiency, conservative peak memory
    /// budget (including `extra_per_elem_bytes` for restore scratch / final arenas / derived
    /// indices), and fallible `try_reserve_exact`.
    fn alloc_vec<T>(
        &mut self,
        len: usize,
        min_wire_bytes_per_elem: usize,
        extra_per_elem_bytes: usize,
    ) -> Result<Vec<T>> {
        let min_wire = len
            .checked_mul(min_wire_bytes_per_elem)
            .ok_or(CoreError::ArithmeticOverflow)?;
        if min_wire > self.remaining() {
            return Err(CoreError::InvariantViolation(
                "dsbin declared length exceeds remaining payload",
            ));
        }
        let per_elem = size_of::<T>()
            .checked_add(extra_per_elem_bytes)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let mem_bytes = len
            .checked_mul(per_elem)
            .ok_or(CoreError::ArithmeticOverflow)?;
        self.charge_memory(mem_bytes)?;
        let mut vec = Vec::new();
        vec.try_reserve_exact(len)
            .map_err(|_| CoreError::CapacityExceeded {
                required: mem_bytes,
                available: self.limits.max_peak_memory_bytes,
            })?;
        Ok(vec)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(CoreError::ArithmeticOverflow)?;
        if end > self.data.len() {
            return Err(CoreError::InvariantViolation(
                "unexpected end of dsbin payload",
            ));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    #[inline]
    fn read_u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    #[inline]
    fn read_bool(&mut self) -> Result<bool> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(CoreError::InvariantViolation("invalid bool discriminant")),
        }
    }

    #[inline]
    fn read_u16(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    #[inline]
    fn read_u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    fn read_u64(&mut self) -> Result<u64> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    #[inline]
    fn read_i64(&mut self) -> Result<i64> {
        let b = self.take(8)?;
        Ok(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    #[inline]
    fn read_f64(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.read_u64()?))
    }

    #[inline]
    fn read_len(&mut self) -> Result<usize> {
        let len = self.read_u32()?;
        usize::try_from(len).map_err(|_| CoreError::ArithmeticOverflow)
    }

    #[inline]
    fn read_slot<K: SlotKey>(&mut self) -> Result<K> {
        let index = self.read_u32()?;
        let generation = self.read_u32()?;
        Ok(K::from_raw_slot(RawSlotId::new(index, generation)))
    }

    fn read_str(&mut self) -> Result<String> {
        let len = self.read_len()?;
        if len > self.limits.max_string_bytes {
            return Err(CoreError::CapacityExceeded {
                required: len,
                available: self.limits.max_string_bytes,
            });
        }
        let raw = self.take(len)?;
        let s = core::str::from_utf8(raw)
            .map_err(|_| CoreError::InvariantViolation("invalid utf-8 string in dsbin"))?;
        self.charge_memory(len.saturating_mul(2))?;
        let mut out = String::new();
        out.try_reserve_exact(len)
            .map_err(|_| CoreError::CapacityExceeded {
                required: len,
                available: self.limits.max_peak_memory_bytes,
            })?;
        out.push_str(s);
        Ok(out)
    }

    fn read_opt_f64(&mut self) -> Result<Option<f64>> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_f64()?)),
            _ => Err(CoreError::InvariantViolation("invalid option discriminant")),
        }
    }

    fn read_opt_tick_range(&mut self) -> Result<Option<TickRange>> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => {
                let start = Tick(self.read_i64()?);
                let duration = Tick(self.read_i64()?);
                Ok(Some(TickRange::try_new(start, duration)?))
            }
            _ => Err(CoreError::InvariantViolation("invalid option discriminant")),
        }
    }
}

fn read_slot_vec<K: SlotKey>(r: &mut Reader<'_>, max_count: usize) -> Result<Vec<K>> {
    let len = r.read_len()?;
    if len > max_count {
        return Err(CoreError::CapacityExceeded {
            required: len,
            available: max_count,
        });
    }
    let mut out = r.alloc_vec(len, 8, size_of::<K>())?;
    for _ in 0..len {
        out.push(r.read_slot()?);
    }
    Ok(out)
}

fn read_high_water(r: &mut Reader<'_>, max_count: usize) -> Result<Vec<(u32, u32)>> {
    let len = r.read_len()?;
    if len > max_count {
        return Err(CoreError::CapacityExceeded {
            required: len,
            available: max_count,
        });
    }
    let mut out = r.alloc_vec(len, 8, 0)?;
    for _ in 0..len {
        let slot = r.read_u32()?;
        let max_gen = r.read_u32()?;
        out.push((slot, max_gen));
    }
    Ok(out)
}

fn read_arena<K: SlotKey, T>(
    r: &mut Reader<'_>,
    kind: ArenaKind,
    mut read_item: impl FnMut(&mut Reader<'_>) -> Result<T>,
) -> Result<ArenaDto<K, T>> {
    let (max_slots, min_item_wire) = match kind {
        ArenaKind::Tracks => (r.limits.max_tracks, 24),
        ArenaKind::Clips => (r.limits.max_total_clips, 64),
        ArenaKind::Transitions { legacy } => (r.limits.max_total_clips, 32 + usize::from(legacy)),
        ArenaKind::Markers => (r.limits.max_total_markers, 40),
        ArenaKind::LinkGroups => (r.limits.max_total_clips, 4),
        ArenaKind::ChannelGroups => (r.limits.max_tracks, 17),
    };

    let live_len = r.read_len()?;
    if live_len > max_slots {
        return Err(CoreError::CapacityExceeded {
            required: live_len,
            available: max_slots,
        });
    }
    // Account for `ArenaDto::restore` sparse `by_index` table + final `SlotArena` slot + derived map.
    // Clip and transition DTOs expand into larger canonical envelopes before restore.
    let canonical_size = match kind {
        ArenaKind::Clips => size_of::<crate::model::Clip>(),
        ArenaKind::Transitions { .. } => size_of::<crate::model::CrossfadeEdge>(),
        _ => size_of::<T>(),
    };
    let restore_overhead = size_of::<Option<(K, Option<T>)>>()
        .saturating_add(canonical_size.saturating_sub(size_of::<T>()))
        .saturating_add(canonical_size)
        .saturating_add(32);
    let mut live = r.alloc_vec(live_len, 8 + min_item_wire, restore_overhead)?;
    for _ in 0..live_len {
        let id = r.read_slot()?;
        let item = read_item(r)?;
        live.push((id, item));
    }

    let vacant_len = r.read_len()?;
    let total_slots = live_len
        .checked_add(vacant_len)
        .ok_or(CoreError::ArithmeticOverflow)?;
    if total_slots > max_slots {
        return Err(CoreError::CapacityExceeded {
            required: total_slots,
            available: max_slots,
        });
    }
    if matches!(kind, ArenaKind::Clips | ArenaKind::Markers) {
        r.charge_memory(total_slots.saturating_mul(size_of::<Option<TrackId>>()))?;
    }
    let mut vacant = r.alloc_vec(vacant_len, 8, restore_overhead)?;
    for _ in 0..vacant_len {
        vacant.push(r.read_slot()?);
    }

    let high_water = read_high_water(r, total_slots)?;
    Ok(ArenaDto {
        live,
        vacant,
        high_water,
    })
}

fn read_timebase(r: &mut Reader<'_>) -> Result<TimebaseDto> {
    let ticks_per_second = r.read_i64()?;
    let num = r.read_u32()?;
    let den = r.read_u32()?;
    let frame_rate = FrameRate::try_new(num, den)?;

    let tempo_len = r.read_len()?;
    if tempo_len > r.limits.max_total_keys {
        return Err(CoreError::CapacityExceeded {
            required: tempo_len,
            available: r.limits.max_total_keys,
        });
    }
    // Account for `TempoMap` derived `segments` table (~48 B per point).
    let mut tempo_points = r.alloc_vec(tempo_len, 17, 48)?;
    for _ in 0..tempo_len {
        let beat = r.read_f64()?;
        let bpm = r.read_f64()?;
        let curve = match r.read_u8()? {
            0 => TempoCurve::Constant,
            1 => TempoCurve::LinearRamp,
            _ => return Err(CoreError::InvariantViolation("invalid tempo curve tag")),
        };
        tempo_points.push(TempoPoint { beat, bpm, curve });
    }

    let sig_len = r.read_len()?;
    if sig_len > r.limits.max_total_keys {
        return Err(CoreError::CapacityExceeded {
            required: sig_len,
            available: r.limits.max_total_keys,
        });
    }
    // Account for `TimeSigMap` derived prefix table (~48 B per change).
    let mut time_signatures = r.alloc_vec(sig_len, 13, 48)?;
    for _ in 0..sig_len {
        let bar = r.read_i64()?;
        let numerator = r.read_u16()?;
        let denominator = r.read_u16()?;
        let group_len = r.read_u8()?;
        let beat_grouping = if group_len == 0 {
            None
        } else {
            if group_len > 8 {
                return Err(CoreError::InvariantViolation(
                    "invalid beat grouping length",
                ));
            }
            let bytes = r.take(usize::from(group_len))?;
            Some(SmallGrouping::try_new(bytes)?)
        };
        time_signatures.push(TimeSigChange {
            bar,
            numerator,
            denominator,
            beat_grouping,
        });
    }

    Ok(TimebaseDto {
        ticks_per_second,
        frame_rate,
        tempo_points,
        time_signatures,
    })
}

fn read_track(r: &mut Reader<'_>) -> Result<TrackDto> {
    let properties = read_track_properties(r)?;
    let revision = r.read_u64()?;
    let parent = match r.read_u8()? {
        0 => None,
        1 => Some(r.read_slot()?),
        _ => return Err(CoreError::InvariantViolation("invalid option discriminant")),
    };
    let children = read_slot_vec(r, r.limits.max_tracks)?;
    let kind = match r.read_u8()? {
        0 => TrackKindDto::Group,
        1 => TrackKindDto::Curve(read_curve_track(r)?),
        2 => TrackKindDto::Quat(read_quat_track(r)?),
        3 => {
            let policy = match r.read_u8()? {
                0 => ClipPlacementPolicy::StrictNonOverlapping,
                1 => ClipPlacementPolicy::AllowCrossfadeOverlap,
                _ => return Err(CoreError::InvariantViolation("invalid clip policy tag")),
            };
            let clips = read_slot_vec(r, r.limits.max_total_clips)?;
            // Account for derived `starts`, `ends`, `max_end` vectors (`3 * 8 B` per clip).
            r.charge_memory(clips.len().saturating_mul(24))?;
            TrackKindDto::Clip { policy, clips }
        }
        4 => TrackKindDto::Discrete(read_discrete_track(r)?),
        5 => {
            let markers = read_slot_vec(r, r.limits.max_total_markers)?;
            // Account for derived `max_end` vector (`8 B` per marker).
            r.charge_memory(markers.len().saturating_mul(8))?;
            TrackKindDto::Marker { markers }
        }
        _ => return Err(CoreError::InvariantViolation("invalid track kind tag")),
    };
    Ok(TrackDto {
        kind,
        properties,
        revision,
        parent,
        children,
    })
}

fn read_track_properties(r: &mut Reader<'_>) -> Result<TrackProperties> {
    let name = r.read_str()?;
    let flags = TrackFlags::from_bits(r.read_u32()?);
    let unit = match r.read_u8()? {
        0 => UnitTag::Unitless,
        1 => UnitTag::Meters,
        2 => UnitTag::Degrees,
        3 => UnitTag::Radians,
        4 => UnitTag::Normalized01,
        5 => UnitTag::Seconds,
        6 => UnitTag::Pixels,
        7 => UnitTag::Custom(r.read_u32()?),
        _ => return Err(CoreError::InvariantViolation("invalid unit tag")),
    };
    let binding = match r.read_u8()? {
        0 => None,
        1 => Some(TargetBinding {
            slot: BindingSlotId(r.read_u32()?),
            channel: ChannelPathId(r.read_u32()?),
        }),
        _ => return Err(CoreError::InvariantViolation("invalid option discriminant")),
    };
    Ok(TrackProperties {
        name,
        flags,
        unit,
        binding,
    })
}

fn read_curve_track(r: &mut Reader<'_>) -> Result<CurveTrackDto> {
    let key_count = r.read_len()?;
    r.charge_keys(key_count)?;

    // Account for edit-profile `CurveEnvelopeTree::prewarm(key_count)` (~48 B per key) plus
    // `restore_keys` sparse table & final `SlotArena<KeyId, usize>` (~48 B per key).
    let restore_and_envelope_overhead: usize = if cfg!(feature = "edit") { 96 } else { 48 };

    // Minimum bytes per key across `times(8) + values(8) + tangent(>=34) + key_id(8) = 58 B`.
    let min_soa_wire = key_count
        .checked_mul(58)
        .ok_or(CoreError::ArithmeticOverflow)?;
    if min_soa_wire > r.remaining() {
        return Err(CoreError::InvariantViolation(
            "curve key count exceeds remaining dsbin payload",
        ));
    }

    let mut times = r.alloc_vec(key_count, 8, restore_and_envelope_overhead)?;
    for _ in 0..key_count {
        times.push(Tick(r.read_i64()?));
    }
    let mut values = r.alloc_vec(key_count, 8, 0)?;
    for _ in 0..key_count {
        values.push(r.read_f64()?);
    }
    let mut tangents = r.alloc_vec(key_count, 34, 0)?;
    for _ in 0..key_count {
        tangents.push(read_key_tangent(r)?);
    }
    let mut dense_to_key = r.alloc_vec(key_count, 8, 0)?;
    for _ in 0..key_count {
        dense_to_key.push(r.read_slot()?);
    }

    let pre_len = r.read_len()?;
    if pre_len > key_count {
        return Err(CoreError::InvariantViolation(
            "curve pre_values count exceeds key count",
        ));
    }
    let mut pre_values = r.alloc_vec(pre_len, 16, 0)?;
    for _ in 0..pre_len {
        let id = r.read_slot()?;
        let val = r.read_f64()?;
        pre_values.push((id, val));
    }

    let vacant_len = r.read_len()?;
    r.charge_keys(vacant_len)?;
    let mut vacant_keys = r.alloc_vec(vacant_len, 8, 48)?;
    for _ in 0..vacant_len {
        vacant_keys.push(r.read_slot()?);
    }

    let total_key_slots = key_count
        .checked_add(vacant_len)
        .ok_or(CoreError::ArithmeticOverflow)?;
    let key_high_water = read_high_water(r, total_key_slots)?;
    let default_value = r.read_f64()?;

    let mod_len = r.read_len()?;
    if mod_len > r.limits.max_modifiers_per_track {
        return Err(CoreError::CapacityExceeded {
            required: mod_len,
            available: r.limits.max_modifiers_per_track,
        });
    }
    let mut modifiers = r.alloc_vec(mod_len, 4, 0)?;
    for _ in 0..mod_len {
        modifiers.push(read_curve_modifier(r)?);
    }

    let smooth_mode = match r.read_u8()? {
        0 => CurveSmoothMode::LocalAuto,
        1 => CurveSmoothMode::ContinuousAccel,
        _ => return Err(CoreError::InvariantViolation("invalid curve smooth mode")),
    };
    let cyclic_handles = r.read_bool()?;
    let pre_extrapolation = read_extrap(r)?;
    let post_extrapolation = read_extrap(r)?;

    Ok(CurveTrackDto {
        times,
        values,
        tangents,
        pre_values,
        key_types: Vec::new(),
        dense_to_key,
        vacant_keys,
        key_high_water,
        default_value,
        modifiers,
        smooth_mode,
        cyclic_handles,
        pre_extrapolation,
        post_extrapolation,
    })
}

fn read_key_tangent(r: &mut Reader<'_>) -> Result<KeyTangent> {
    let in_dt = r.read_f64()?;
    let in_dv = r.read_f64()?;
    let out_dt = r.read_f64()?;
    let out_dv = r.read_f64()?;
    let interpolation = match r.read_u8()? {
        0 => Interpolation::Constant,
        1 => Interpolation::Linear,
        2 => Interpolation::CubicBezier,
        3 => {
            let kind = match r.read_u8()? {
                0 => EasingKind::Quad,
                1 => EasingKind::Cubic,
                2 => EasingKind::Quart,
                3 => EasingKind::Quint,
                4 => EasingKind::Sine,
                5 => EasingKind::Expo,
                6 => EasingKind::Circ,
                7 => EasingKind::Back,
                8 => EasingKind::Bounce,
                9 => EasingKind::Elastic,
                _ => return Err(CoreError::InvariantViolation("invalid easing kind tag")),
            };
            let dir = match r.read_u8()? {
                0 => EasingDir::In,
                1 => EasingDir::Out,
                2 => EasingDir::InOut,
                _ => return Err(CoreError::InvariantViolation("invalid easing dir tag")),
            };
            Interpolation::Easing(EasingSpec { kind, dir })
        }
        _ => return Err(CoreError::InvariantViolation("invalid interpolation tag")),
    };
    let tangent_mode = match r.read_u8()? {
        0 => TangentMode::AutoClamped,
        1 => TangentMode::Auto,
        2 => TangentMode::Vector,
        3 => TangentMode::Aligned,
        4 => TangentMode::Free,
        _ => return Err(CoreError::InvariantViolation("invalid tangent mode tag")),
    };
    Ok(KeyTangent {
        in_dt,
        in_dv,
        out_dt,
        out_dv,
        interpolation,
        tangent_mode,
        flags: TangentFlags::empty(),
    })
}

fn read_extrap(r: &mut Reader<'_>) -> Result<Extrapolation> {
    match r.read_u8()? {
        0 => Ok(Extrapolation::Hold),
        1 => Ok(Extrapolation::Linear),
        2 => Ok(Extrapolation::Cycle),
        3 => Ok(Extrapolation::CycleWithOffset),
        4 => Ok(Extrapolation::PingPong),
        _ => Err(CoreError::InvariantViolation("invalid extrapolation tag")),
    }
}

fn read_curve_modifier(r: &mut Reader<'_>) -> Result<CurveModifier> {
    match r.read_u8()? {
        0 => Ok(CurveModifier::Stepped {
            step_ticks: Tick(r.read_i64()?),
            offset_ticks: Tick(r.read_i64()?),
            range: r.read_opt_tick_range()?,
        }),
        1 => Ok(CurveModifier::Noise {
            scale_ticks: r.read_f64()?,
            strength: r.read_f64()?,
            phase_ticks: r.read_f64()?,
            seed: r.read_u64()?,
            octaves: r.read_u8()?,
            range: r.read_opt_tick_range()?,
        }),
        2 => {
            let shape = match r.read_u8()? {
                0 => WaveShape::Sine,
                1 => WaveShape::Triangle,
                2 => WaveShape::Square,
                _ => return Err(CoreError::InvariantViolation("invalid wave shape tag")),
            };
            let blend = match r.read_u8()? {
                0 => WaveBlend::Additive,
                1 => WaveBlend::Multiplicative,
                _ => return Err(CoreError::InvariantViolation("invalid wave blend tag")),
            };
            Ok(CurveModifier::Wave {
                shape,
                blend,
                period_ticks: r.read_f64()?,
                amplitude: r.read_f64()?,
                phase: r.read_f64()?,
                offset: r.read_f64()?,
                range: r.read_opt_tick_range()?,
            })
        }
        3 => Ok(CurveModifier::Limits {
            min_v: r.read_opt_f64()?,
            max_v: r.read_opt_f64()?,
            range: r.read_opt_tick_range()?,
        }),
        _ => Err(CoreError::InvariantViolation("invalid curve modifier tag")),
    }
}

fn read_quat_track(r: &mut Reader<'_>) -> Result<QuatTrackDto> {
    let key_count = r.read_len()?;
    r.charge_keys(key_count)?;
    // Minimum bytes per key: times(8) + quat(32) + interp(1) + key_id(8) = 49 B.
    let min_soa_wire = key_count
        .checked_mul(49)
        .ok_or(CoreError::ArithmeticOverflow)?;
    if min_soa_wire > r.remaining() {
        return Err(CoreError::InvariantViolation(
            "quat key count exceeds remaining dsbin payload",
        ));
    }

    let mut times = r.alloc_vec(key_count, 8, 48)?;
    for _ in 0..key_count {
        times.push(Tick(r.read_i64()?));
    }
    let mut quats = r.alloc_vec(key_count, 32, 0)?;
    for _ in 0..key_count {
        quats.push([r.read_f64()?, r.read_f64()?, r.read_f64()?, r.read_f64()?]);
    }
    let mut interps = r.alloc_vec(key_count, 1, 0)?;
    for _ in 0..key_count {
        interps.push(match r.read_u8()? {
            0 => QuatInterp::Constant,
            1 => QuatInterp::Slerp,
            2 => QuatInterp::Squad,
            3 => QuatInterp::CubicHermite,
            _ => return Err(CoreError::InvariantViolation("invalid quat interp tag")),
        });
    }
    let has_tangents = r.read_bool()?;
    let (in_tangents, out_tangents) = if has_tangents {
        let mut ins = r.alloc_vec(key_count, 32, 0)?;
        for _ in 0..key_count {
            ins.push([r.read_f64()?, r.read_f64()?, r.read_f64()?, r.read_f64()?]);
        }
        let mut outs = r.alloc_vec(key_count, 32, 0)?;
        for _ in 0..key_count {
            outs.push([r.read_f64()?, r.read_f64()?, r.read_f64()?, r.read_f64()?]);
        }
        (ins, outs)
    } else {
        (Vec::new(), Vec::new())
    };
    let mut dense_to_key = r.alloc_vec(key_count, 8, 0)?;
    for _ in 0..key_count {
        dense_to_key.push(r.read_slot()?);
    }

    let vacant_len = r.read_len()?;
    r.charge_keys(vacant_len)?;
    let mut vacant_keys = r.alloc_vec(vacant_len, 8, 48)?;
    for _ in 0..vacant_len {
        vacant_keys.push(r.read_slot()?);
    }

    let total_key_slots = key_count
        .checked_add(vacant_len)
        .ok_or(CoreError::ArithmeticOverflow)?;
    let key_high_water = read_high_water(r, total_key_slots)?;

    Ok(QuatTrackDto {
        times,
        quats,
        interps,
        in_tangents,
        out_tangents,
        key_types: Vec::new(),
        dense_to_key,
        vacant_keys,
        key_high_water,
    })
}

fn read_discrete_track(r: &mut Reader<'_>) -> Result<DiscreteTrackDto> {
    let key_count = r.read_len()?;
    r.charge_keys(key_count)?;
    // Minimum bytes per key: times(8) + payload(8) + key_id(8) = 24 B.
    let min_soa_wire = key_count
        .checked_mul(24)
        .ok_or(CoreError::ArithmeticOverflow)?;
    if min_soa_wire > r.remaining() {
        return Err(CoreError::InvariantViolation(
            "discrete key count exceeds remaining dsbin payload",
        ));
    }

    let mut times = r.alloc_vec(key_count, 8, 48)?;
    for _ in 0..key_count {
        times.push(Tick(r.read_i64()?));
    }
    let mut payloads = r.alloc_vec(key_count, 8, 0)?;
    for _ in 0..key_count {
        payloads.push(PayloadId(r.read_u64()?));
    }
    let mut dense_to_key = r.alloc_vec(key_count, 8, 0)?;
    for _ in 0..key_count {
        dense_to_key.push(r.read_slot()?);
    }

    let vacant_len = r.read_len()?;
    r.charge_keys(vacant_len)?;
    let mut vacant_keys = r.alloc_vec(vacant_len, 8, 48)?;
    for _ in 0..vacant_len {
        vacant_keys.push(r.read_slot()?);
    }

    let total_key_slots = key_count
        .checked_add(vacant_len)
        .ok_or(CoreError::ArithmeticOverflow)?;
    let key_high_water = read_high_water(r, total_key_slots)?;

    Ok(DiscreteTrackDto {
        times,
        payloads,
        kind: DiscreteKind::Opaque,
        key_types: Vec::new(),
        dense_to_key,
        vacant_keys,
        key_high_water,
    })
}

fn read_clip(r: &mut Reader<'_>, legacy: bool) -> Result<ClipDtoV2> {
    let id: ClipId = r.read_slot()?;
    let start = Tick(r.read_i64()?);
    let duration = Tick(r.read_i64()?);
    let source_in = Tick(r.read_i64()?);
    let source_rate = FrameRate::try_new(r.read_u32()?, r.read_u32()?)?;
    let available_range = r.read_opt_tick_range()?;
    let loop_mode = match r.read_u8()? {
        0 => ClipLoopMode::Clamp,
        1 => ClipLoopMode::Loop,
        2 => ClipLoopMode::PingPong,
        _ => return Err(CoreError::InvariantViolation("invalid clip loop mode tag")),
    };
    let warp_phase_offset = Tick(r.read_i64()?);
    let time_warp = match r.read_u8()? {
        0 => ClipTimeWarp::Linear(r.read_f64()?),
        1 => ClipTimeWarp::Curve(ScalarCurveRef(r.read_slot()?)),
        _ => return Err(CoreError::InvariantViolation("invalid clip time warp tag")),
    };
    let fade_in = legacy.then(|| r.read_i64().map(Tick)).transpose()?;
    let fade_out = legacy.then(|| r.read_i64().map(Tick)).transpose()?;
    let link_group: Option<LinkGroupId> = match r.read_u8()? {
        0 => None,
        1 => Some(r.read_slot()?),
        _ => return Err(CoreError::InvariantViolation("invalid option discriminant")),
    };
    let payload = PayloadId(r.read_u64()?);
    Ok(ClipDtoV2 {
        fades: None,
        id,
        start,
        duration,
        source_in,
        source_rate,
        available_range,
        warp_phase_offset,
        time_warp,
        loop_mode,
        fade_in,
        fade_out,
        link_group,
        payload,
    })
}

fn read_transition(r: &mut Reader<'_>, legacy: bool) -> Result<TransitionDtoV2> {
    let id: TransitionId = r.read_slot()?;
    let track: TrackId = r.read_slot()?;
    let left_clip: ClipId = r.read_slot()?;
    let right_clip: ClipId = r.read_slot()?;
    let curve = if legacy {
        Some(match r.read_u8()? {
            0 => TransitionCurve::Linear,
            1 => TransitionCurve::SmoothStep,
            _ => {
                return Err(CoreError::InvariantViolation(
                    "invalid transition curve tag",
                ));
            }
        })
    } else {
        None
    };
    Ok(TransitionDtoV2 {
        envelope: None,
        id,
        track,
        left_clip,
        right_clip,
        curve,
    })
}

fn read_marker(r: &mut Reader<'_>) -> Result<Marker> {
    let id: MarkerId = r.read_slot()?;
    let start = Tick(r.read_i64()?);
    let duration = Tick(r.read_i64()?);
    let range = TickRange::try_new(start, duration)?;
    let payload = PayloadId(r.read_u64()?);
    let color_token = r.read_u32()?;
    let label = r.read_str()?;
    Ok(Marker {
        id,
        range,
        payload,
        color_token,
        label,
    })
}

fn read_channel_group(r: &mut Reader<'_>) -> Result<ChannelGroup> {
    match r.read_u8()? {
        0 => Ok(ChannelGroup::Vec2([r.read_slot()?, r.read_slot()?])),
        1 => Ok(ChannelGroup::Vec3([
            r.read_slot()?,
            r.read_slot()?,
            r.read_slot()?,
        ])),
        2 => Ok(ChannelGroup::Vec4([
            r.read_slot()?,
            r.read_slot()?,
            r.read_slot()?,
            r.read_slot()?,
        ])),
        3 => Ok(ChannelGroup::ColorRgba([
            r.read_slot()?,
            r.read_slot()?,
            r.read_slot()?,
            r.read_slot()?,
        ])),
        4 => {
            let tracks = [r.read_slot()?, r.read_slot()?, r.read_slot()?];
            let order = match r.read_u8()? {
                0 => EulerOrder::Xyz,
                1 => EulerOrder::Xzy,
                2 => EulerOrder::Yxz,
                3 => EulerOrder::Yzx,
                4 => EulerOrder::Zxy,
                5 => EulerOrder::Zyx,
                _ => return Err(CoreError::InvariantViolation("invalid euler order tag")),
            };
            let unit = match r.read_u8()? {
                0 => AngleUnit::Degrees,
                1 => AngleUnit::Radians,
                _ => return Err(CoreError::InvariantViolation("invalid angle unit tag")),
            };
            Ok(ChannelGroup::Euler {
                tracks,
                order,
                unit,
            })
        }
        _ => Err(CoreError::InvariantViolation("invalid channel group tag")),
    }
}
