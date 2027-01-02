//! Validated archives of canonical document state and generational handles.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    string::String,
    vec::Vec,
};

#[cfg(feature = "serde")]
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::curve::{CurveModifier, CurveSmoothMode, Extrapolation, KeyTangent, QuatInterp};
use crate::error::{CoreError, Result};
use crate::id::{
    ChannelGroupId, ClipId, DocId, HistoryHeadId, KeyId, LinkGroupId, MarkerId, PayloadId,
    SlotArena, SlotKey, TrackId, TransitionId,
};
use crate::time::{
    FrameRate, TempoMap, TempoPoint, Tick, TickRange, TimeSigChange, TimeSigMap, Timebase,
};

use super::{
    ChannelGroup, Clip, ClipFades, ClipLoopMode, ClipPlacementPolicy, ClipTimeWarp, ClipTrack,
    CrossfadeEdge, CurveTrack, DiscreteTrack, LayerOrderPolicy, LayerStackDirection, LinkGroup,
    Marker, MarkerTrack, QuatTrack, TimelineDoc, TrackEntry, TrackKind, TrackProperties,
    TransitionCurve, TransitionEnvelope,
    arena::{KeyIndex, Vacancies},
    doc::validate_timebase,
};

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LegacyClipDto {
    pub id: ClipId,
    pub start: Tick,
    pub duration: Tick,
    pub source_in: Tick,
    pub source_rate: FrameRate,
    pub available_range: Option<TickRange>,
    pub warp_phase_offset: Tick,
    pub time_warp: ClipTimeWarp,
    #[cfg_attr(feature = "serde", serde(default))]
    pub loop_mode: ClipLoopMode,
    pub fade_in: Tick,
    pub fade_out: Tick,
    pub link_group: Option<LinkGroupId>,
    pub payload: PayloadId,
}

impl From<&Clip> for LegacyClipDto {
    fn from(clip: &Clip) -> Self {
        Self {
            id: clip.id,
            start: clip.start,
            duration: clip.duration,
            source_in: clip.source_in,
            source_rate: clip.source_rate,
            available_range: clip.available_range,
            warp_phase_offset: clip.warp_phase_offset,
            time_warp: clip.time_warp,
            loop_mode: clip.loop_mode,
            fade_in: clip.fade_in_duration(),
            fade_out: clip.fade_out_duration(),
            link_group: clip.link_group,
            payload: clip.payload,
        }
    }
}

impl From<&Clip> for ClipDtoV2 {
    fn from(clip: &Clip) -> Self {
        Self {
            fades: Some(clip.fades),
            fade_in: None,
            fade_out: None,
            id: clip.id,
            start: clip.start,
            duration: clip.duration,
            source_in: clip.source_in,
            source_rate: clip.source_rate,
            available_range: clip.available_range,
            warp_phase_offset: clip.warp_phase_offset,
            time_warp: clip.time_warp,
            loop_mode: clip.loop_mode,
            link_group: clip.link_group,
            payload: clip.payload,
        }
    }
}

impl TryFrom<LegacyClipDto> for Clip {
    type Error = CoreError;

    fn try_from(dto: LegacyClipDto) -> Result<Self> {
        let fades = validated(
            ClipFades::from_legacy_durations(dto.duration, dto.fade_in, dto.fade_out),
            "invalid clip placement",
        )?;
        Ok(Self {
            fades,
            id: dto.id,
            start: dto.start,
            duration: dto.duration,
            source_in: dto.source_in,
            source_rate: dto.source_rate,
            available_range: dto.available_range,
            warp_phase_offset: dto.warp_phase_offset,
            time_warp: dto.time_warp,
            loop_mode: dto.loop_mode,
            link_group: dto.link_group,
            payload: dto.payload,
        })
    }
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LegacyTransitionDto {
    pub id: TransitionId,
    pub track: TrackId,
    pub left_clip: ClipId,
    pub right_clip: ClipId,
    pub curve: TransitionCurve,
}

impl From<&CrossfadeEdge> for LegacyTransitionDto {
    fn from(edge: &CrossfadeEdge) -> Self {
        Self {
            id: edge.id,
            track: edge.track,
            left_clip: edge.left_clip,
            right_clip: edge.right_clip,
            curve: edge.curve(),
        }
    }
}

impl From<&CrossfadeEdge> for TransitionDtoV2 {
    fn from(edge: &CrossfadeEdge) -> Self {
        Self {
            envelope: Some(edge.envelope),
            curve: None,
            id: edge.id,
            track: edge.track,
            left_clip: edge.left_clip,
            right_clip: edge.right_clip,
        }
    }
}

// A missing field selects the legacy representation. Explicit null must not
// disguise a mixed-schema archive as a missing field.
#[cfg(feature = "serde")]
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> core::result::Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[cfg(feature = "serde")]
macro_rules! layer_names {
    ($ty:ident, $($variant:ident),+) => {
        impl Serialize for $ty {
            fn serialize<S: Serializer>(&self, s:S) -> core::result::Result<S::Ok,S::Error> {
                s.serialize_str(match self { $(Self::$variant => stringify!($variant)),+ })
            }
        }
        impl<'de> Deserialize<'de> for $ty {
            fn deserialize<D: Deserializer<'de>>(d:D) -> core::result::Result<Self,D::Error> {
                match String::deserialize(d)?.as_str() {
                    $(stringify!($variant) => Ok(Self::$variant),)+
                    _ => Err(serde::de::Error::custom("unknown layer setting")),
                }
            }
        }
    };
}
#[cfg(feature = "serde")]
layer_names!(
    LayerOrderPolicy,
    TrackTreePreorder,
    Explicit,
    LegacySlotOrder
);
#[cfg(feature = "serde")]
layer_names!(LayerStackDirection, TopDown, BottomUp);

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct ClipDtoV2 {
    pub id: ClipId,
    pub start: Tick,
    pub duration: Tick,
    pub source_in: Tick,
    pub source_rate: FrameRate,
    pub available_range: Option<TickRange>,
    pub warp_phase_offset: Tick,
    pub time_warp: ClipTimeWarp,
    #[cfg_attr(feature = "serde", serde(default))]
    pub loop_mode: ClipLoopMode,
    #[cfg_attr(
        feature = "serde",
        serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )
    )]
    pub fades: Option<ClipFades>,
    #[cfg_attr(
        feature = "serde",
        serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )
    )]
    pub fade_in: Option<Tick>,
    #[cfg_attr(
        feature = "serde",
        serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )
    )]
    pub fade_out: Option<Tick>,
    pub link_group: Option<LinkGroupId>,
    pub payload: PayloadId,
}

#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct TransitionDtoV2 {
    pub id: TransitionId,
    pub track: TrackId,
    pub left_clip: ClipId,
    pub right_clip: ClipId,
    #[cfg_attr(
        feature = "serde",
        serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )
    )]
    pub envelope: Option<TransitionEnvelope>,
    #[cfg_attr(
        feature = "serde",
        serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )
    )]
    pub curve: Option<TransitionCurve>,
}

/// Serialized state excludes leases, projections, and derived indices.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct TimelineDocDto {
    #[cfg_attr(
        feature = "serde",
        serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )
    )]
    pub schema_version: Option<u32>,
    #[cfg_attr(
        feature = "serde",
        serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )
    )]
    pub layer_order_policy: Option<LayerOrderPolicy>,
    #[cfg_attr(
        feature = "serde",
        serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )
    )]
    pub layer_stack_direction: Option<LayerStackDirection>,
    #[cfg_attr(
        feature = "serde",
        serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )
    )]
    pub explicit_layer_order: Option<Vec<TrackId>>,
    #[cfg_attr(
        feature = "serde",
        serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "present"
        )
    )]
    pub tangent_flags_explicit: Option<bool>,
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Vec::is_empty")
    )]
    pub payload_meta: Vec<(super::PayloadMetaKey, super::PayloadMeta)>,

    pub doc_id: DocId,
    pub history_head: HistoryHeadId,
    pub publish_rev: u64,
    pub preview_seq: u64,
    pub timebase: TimebaseDto,
    pub tracks: ArenaDto<TrackId, TrackDto>,
    pub root_tracks: Vec<TrackId>,
    pub clips: ArenaDto<ClipId, ClipDtoV2>,
    pub transitions: ArenaDto<TransitionId, TransitionDtoV2>,
    pub markers: ArenaDto<MarkerId, Marker>,
    pub link_groups: ArenaDto<LinkGroupId, Vec<ClipId>>,
    pub channel_groups: ArenaDto<ChannelGroupId, ChannelGroup>,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TimebaseDto {
    pub ticks_per_second: i64,
    pub frame_rate: FrameRate,
    pub tempo_points: Vec<TempoPoint>,
    pub time_signatures: Vec<TimeSigChange>,
}

/// Live entries and removed handles in slot reuse order (last vacancy is reused first).
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ArenaDto<K, T> {
    pub live: Vec<(K, T)>,
    pub vacant: Vec<K>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub high_water: Vec<(u32, u32)>,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TrackDto {
    pub kind: TrackKindDto,
    pub properties: TrackProperties,
    pub revision: u64,
    pub parent: Option<TrackId>,
    pub children: Vec<TrackId>,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TrackKindDto {
    Group,
    Curve(CurveTrackDto),
    Quat(QuatTrackDto),
    Clip {
        policy: ClipPlacementPolicy,
        clips: Vec<ClipId>,
    },
    Discrete(DiscreteTrackDto),
    Marker {
        markers: Vec<MarkerId>,
    },
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CurveTrackDto {
    pub times: Vec<Tick>,
    pub values: Vec<f64>,
    pub tangents: Vec<KeyTangent>,
    pub pre_values: Vec<(KeyId, f64)>,
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Vec::is_empty")
    )]
    pub key_types: Vec<(KeyId, super::KeyframeType)>,
    pub dense_to_key: Vec<KeyId>,
    pub vacant_keys: Vec<KeyId>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub key_high_water: Vec<(u32, u32)>,
    pub default_value: f64,
    #[cfg_attr(feature = "serde", serde(default))]
    pub modifiers: Vec<CurveModifier>,
    pub smooth_mode: CurveSmoothMode,
    pub cyclic_handles: bool,
    pub pre_extrapolation: Extrapolation,
    pub post_extrapolation: Extrapolation,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct QuatTrackDto {
    pub times: Vec<Tick>,
    pub quats: Vec<[f64; 4]>,
    pub interps: Vec<QuatInterp>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub in_tangents: Vec<[f64; 4]>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub out_tangents: Vec<[f64; 4]>,
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Vec::is_empty")
    )]
    pub key_types: Vec<(KeyId, super::KeyframeType)>,
    pub dense_to_key: Vec<KeyId>,
    pub vacant_keys: Vec<KeyId>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub key_high_water: Vec<(u32, u32)>,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DiscreteTrackDto {
    pub times: Vec<Tick>,
    pub payloads: Vec<PayloadId>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub kind: super::DiscreteKind,
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Vec::is_empty")
    )]
    pub key_types: Vec<(KeyId, super::KeyframeType)>,
    pub dense_to_key: Vec<KeyId>,
    pub vacant_keys: Vec<KeyId>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub key_high_water: Vec<(u32, u32)>,
}

#[cfg(feature = "serde")]
impl Serialize for TimelineDoc {
    fn serialize<S: Serializer>(&self, serializer: S) -> core::result::Result<S::Ok, S::Error> {
        TimelineDocDto::from(self).serialize(serializer)
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for TimelineDoc {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> core::result::Result<Self, D::Error> {
        Self::try_from(TimelineDocDto::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

#[cfg(feature = "binary")]
impl TimelineDoc {
    /// Refuse lossy v1 writes of custom curves, phases or contribution directions.
    pub(crate) fn validate_legacy_envelopes(&self) -> Result<()> {
        if self.layer_order_policy() != LayerOrderPolicy::LegacySlotOrder
            || self.layer_stack_direction() != LayerStackDirection::TopDown
        {
            return Err(CoreError::EditRejected(
                "layer order cannot be encoded in v1",
            ));
        }
        if !self.payload_meta.is_empty() {
            return Err(CoreError::EditRejected(
                "payload metadata cannot be encoded in v1",
            ));
        }
        for (_, entry) in self.tracks.iter() {
            match entry.kind() {
                TrackKind::Curve(c) => {
                    if !c.key_types().is_empty() {
                        return Err(CoreError::EditRejected(
                            "keyframe types cannot be encoded in v1",
                        ));
                    }
                    for t in c.tangents() {
                        let v1_inferred = if matches!(
                            t.tangent_mode,
                            crate::curve::TangentMode::Aligned | crate::curve::TangentMode::Free
                        ) {
                            crate::curve::TangentFlags::WEIGHTED
                        } else {
                            crate::curve::TangentFlags::empty()
                        };
                        if t.flags != v1_inferred {
                            return Err(CoreError::EditRejected(
                                "tangent flags cannot be encoded losslessly in v1",
                            ));
                        }
                    }
                }
                TrackKind::Quat(q) if !q.key_types().is_empty() => {
                    return Err(CoreError::EditRejected(
                        "keyframe types cannot be encoded in v1",
                    ));
                }
                TrackKind::Discrete(d)
                    if d.kind() != super::DiscreteKind::Opaque || !d.key_types().is_empty() =>
                {
                    return Err(CoreError::EditRejected(
                        "discrete metadata or keyframe types cannot be encoded in v1",
                    ));
                }
                _ => {}
            }
        }
        for (_, clip) in self.clips.iter() {
            if !clip.has_legacy_fades() {
                return Err(CoreError::EditRejected(
                    "clip envelope cannot be encoded in v1",
                ));
            }
        }
        for (_, edge) in self.transitions.iter() {
            if !edge.has_legacy_envelope(self.overlap_duration(edge.left_clip, edge.right_clip)?) {
                return Err(CoreError::EditRejected(
                    "transition envelope cannot be encoded in v1",
                ));
            }
        }
        Ok(())
    }
}

impl From<&TimelineDoc> for TimelineDocDto {
    fn from(doc: &TimelineDoc) -> Self {
        Self {
            schema_version: Some(2),
            layer_order_policy: Some(doc.layer_order_policy()),
            layer_stack_direction: Some(doc.layer_stack_direction()),
            explicit_layer_order: Some(doc.explicit_layer_order().to_vec()),
            tangent_flags_explicit: Some(true),
            payload_meta: doc.payload_meta.entries().to_vec(),
            doc_id: doc.doc_id,
            history_head: doc.history_head,
            publish_rev: doc.publish_rev,
            preview_seq: doc.preview_seq,
            timebase: TimebaseDto {
                ticks_per_second: doc.timebase.ticks_per_second,
                frame_rate: doc.timebase.frame_rate,
                tempo_points: doc.timebase.tempo_map.points().to_vec(),
                time_signatures: doc.timebase.time_sig_map.changes().to_vec(),
            },
            tracks: ArenaDto::capture(&doc.tracks, &doc.vacancies.tracks, |track| TrackDto {
                kind: TrackKindDto::from(&track.kind),
                properties: track.properties.clone(),
                revision: track.revision,
                parent: track.parent,
                children: track.children.clone(),
            }),
            root_tracks: doc.root_tracks.clone(),
            clips: ArenaDto::capture(&doc.clips, &doc.vacancies.clips, |clip| {
                ClipDtoV2::from(clip)
            }),
            transitions: ArenaDto::capture(&doc.transitions, &doc.vacancies.transitions, |edge| {
                TransitionDtoV2::from(edge)
            }),
            markers: ArenaDto::capture(&doc.markers, &doc.vacancies.markers, Marker::clone),
            link_groups: ArenaDto::capture(&doc.link_groups, &doc.vacancies.link_groups, |group| {
                group.clips.clone()
            }),
            channel_groups: ArenaDto::capture(
                &doc.channel_groups,
                &doc.vacancies.channel_groups,
                |group| *group,
            ),
        }
    }
}

impl TryFrom<TimelineDocDto> for TimelineDoc {
    type Error = CoreError;

    fn try_from(dto: TimelineDocDto) -> Result<Self> {
        try_from_dto_with_work_budget(dto, None)
    }
}

/// Restores a canonical [`TimelineDoc`] from a validated [`TimelineDocDto`], optionally enforcing
/// a cumulative validation work budget and memoizing repeated warp-curve window scans so many
/// clips sharing a single warp track cannot amplify validation cost quadratically.
pub(crate) fn try_from_dto_with_work_budget(
    dto: TimelineDocDto,
    work_limit: Option<u64>,
) -> Result<TimelineDoc> {
    let mut work_spent: u64 = 0;
    let mut charge = |units: u64| -> Result<()> {
        work_spent = work_spent
            .checked_add(units)
            .ok_or(CoreError::ArithmeticOverflow)?;
        if let Some(limit) = work_limit
            && work_spent > limit
        {
            return Err(CoreError::CapacityExceeded {
                required: usize::try_from(work_spent).unwrap_or(usize::MAX),
                available: usize::try_from(limit).unwrap_or(usize::MAX),
            });
        }
        Ok(())
    };
    let mut doc = TimelineDoc::new(dto.doc_id);
    let legacy = match dto.schema_version {
        None => true,
        Some(2) => false,
        _ => return Err(CoreError::InvariantViolation("unsupported document schema")),
    };
    let (policy, direction, order) = match (
        legacy,
        dto.layer_order_policy,
        dto.layer_stack_direction,
        dto.explicit_layer_order,
    ) {
        (true, None, None, None) => (
            LayerOrderPolicy::LegacySlotOrder,
            LayerStackDirection::TopDown,
            Vec::new(),
        ),
        (false, Some(policy), Some(direction), Some(order)) => (policy, direction, order),
        _ => {
            return Err(CoreError::InvariantViolation(
                "inconsistent composition schema",
            ));
        }
    };
    ensure(
        dto.preview_seq >= dto.publish_rev,
        "invalid document revisions",
    )?;
    charge(
        (dto.timebase.tempo_points.len() as u64)
            .saturating_add(dto.timebase.time_signatures.len() as u64)
            .max(1),
    )?;
    doc.timebase = dto.timebase.try_into()?;
    // Sparse vacant records still allocate and validate slots on restore.
    for count in [
        dto.root_tracks.len(),
        dto.tracks.vacant.len(),
        dto.clips.vacant.len(),
        dto.transitions.vacant.len(),
        dto.markers.vacant.len(),
        dto.link_groups.vacant.len(),
        dto.channel_groups.vacant.len(),
    ] {
        charge(count as u64)?;
    }
    for (_, members) in &dto.link_groups.live {
        charge(members.len() as u64)?;
    }
    let explicit_tangent_flags = match dto.tangent_flags_explicit {
        None => false,
        Some(true) => true,
        Some(false) => {
            return Err(CoreError::InvariantViolation(
                "invalid explicit tangent_flags marker",
            ));
        }
    };
    let payload_meta_entries = dto.payload_meta;
    doc.root_tracks = dto.root_tracks;
    (doc.tracks, doc.vacancies.tracks) = dto
        .tracks
        .try_map(|mut track| {
            let units = match &track.kind {
                TrackKindDto::Group => 1,
                TrackKindDto::Curve(c) => (c.times.len() as u64)
                    .saturating_add(c.pre_values.len() as u64)
                    .saturating_add(c.key_types.len() as u64)
                    .saturating_add(c.modifiers.len() as u64)
                    .max(1),
                TrackKindDto::Quat(q) => (q.times.len() as u64)
                    .saturating_add(q.key_types.len() as u64)
                    .max(1),
                TrackKindDto::Clip { clips, .. } => (clips.len() as u64).max(1),
                TrackKindDto::Discrete(d) => (d.times.len() as u64)
                    .saturating_add(d.key_types.len() as u64)
                    .max(1),
                TrackKindDto::Marker { markers } => (markers.len() as u64).max(1),
            };
            let vacant = match &track.kind {
                TrackKindDto::Curve(c) => c.vacant_keys.len(),
                TrackKindDto::Quat(q) => q.vacant_keys.len(),
                TrackKindDto::Discrete(d) => d.vacant_keys.len(),
                _ => 0,
            };
            charge(units)?;
            charge(vacant as u64)?;
            charge(track.children.len() as u64)?;
            if !explicit_tangent_flags && let TrackKindDto::Curve(ref mut c) = track.kind {
                for tan in &mut c.tangents {
                    if matches!(
                        tan.tangent_mode,
                        crate::curve::TangentMode::Aligned | crate::curve::TangentMode::Free
                    ) && tan.flags.is_empty()
                    {
                        tan.flags = crate::curve::TangentFlags::WEIGHTED;
                    }
                }
            }
            TrackEntry::try_from(track)
        })?
        .restore(|| TrackEntry {
            kind: TrackKind::Group,
            parent: None,
            children: Vec::new(),
            properties: TrackProperties::default(),
            revision: 0,
        })?;
    // Install through the document's permutation validator before restoring
    // archived counters, including snapshots already at the counter limit.
    charge(order.len() as u64)?;
    if policy == LayerOrderPolicy::Explicit {
        doc.set_explicit_layer_order(order)?;
    } else {
        ensure(order.is_empty(), "unexpected explicit layer order")?;
        doc.layer_order_policy = policy;
    }
    doc.set_layer_stack_direction(direction)?;
    doc.history_head = dto.history_head;
    doc.publish_rev = dto.publish_rev;
    doc.revisions = super::DocumentRevisions {
        structure: doc.publish_rev,
        data: doc.publish_rev,
        timebase: doc.publish_rev,
    };
    doc.preview_seq = dto.preview_seq;
    charge(
        (dto.clips.live.len() as u64)
            .saturating_add(dto.transitions.live.len() as u64)
            .saturating_add(dto.markers.live.len() as u64)
            .saturating_add(dto.link_groups.live.len() as u64)
            .saturating_add(dto.channel_groups.live.len() as u64),
    )?;
    (doc.clips, doc.vacancies.clips) = dto
        .clips
        .try_map(|c| {
            let fades = match (legacy, c.fades, c.fade_in, c.fade_out) {
                (true, None, Some(incoming), Some(outgoing)) => {
                    ClipFades::from_legacy_durations(c.duration, incoming, outgoing)?
                }
                (false, Some(fades), None, None) => fades,
                _ => {
                    return Err(CoreError::InvariantViolation(
                        "inconsistent clip fade schema",
                    ));
                }
            };
            fades.validate()?;
            Ok(Clip {
                id: c.id,
                start: c.start,
                duration: c.duration,
                source_in: c.source_in,
                source_rate: c.source_rate,
                available_range: c.available_range,
                warp_phase_offset: c.warp_phase_offset,
                time_warp: c.time_warp,
                loop_mode: c.loop_mode,
                fades,
                link_group: c.link_group,
                payload: c.payload,
            })
        })?
        .restore(|| {
            let range = TickRange::try_new(Tick::ZERO, Tick(1)).expect("unit range");
            Clip::new(
                range,
                Tick::ZERO,
                FrameRate::default(),
                PayloadId::default(),
            )
            .expect("unit clip")
        })?;
    (doc.transitions, doc.vacancies.transitions) = dto
        .transitions
        .try_map(|edge| {
            let duration = validated(
                doc.overlap_duration(edge.left_clip, edge.right_clip),
                "invalid transition overlap",
            )?;
            Ok(CrossfadeEdge {
                id: edge.id,
                track: edge.track,
                left_clip: edge.left_clip,
                right_clip: edge.right_clip,
                envelope: match (legacy, edge.curve, edge.envelope) {
                    (true, Some(curve), None) => {
                        TransitionEnvelope::from_legacy_curve(duration, curve, edge.right_clip)?
                    }
                    (false, None, Some(envelope)) => {
                        envelope.phase.validate()?;
                        ensure(
                            [edge.left_clip, edge.right_clip].contains(&envelope.rising_clip),
                            "invalid rising clip",
                        )?;
                        envelope
                    }
                    _ => {
                        return Err(CoreError::InvariantViolation(
                            "inconsistent transition schema",
                        ));
                    }
                },
            })
        })?
        .restore(|| CrossfadeEdge {
            id: TransitionId::from_raw(0, 0),
            track: TrackId::from_raw(0, 0),
            left_clip: ClipId::from_raw(0, 0),
            right_clip: ClipId::from_raw(0, 0),
            envelope: TransitionEnvelope::from_legacy_curve(
                Tick(1),
                TransitionCurve::Linear,
                ClipId::from_raw(0, 0),
            )
            .expect("unit transition"),
        })?;
    (doc.markers, doc.vacancies.markers) = dto
        .markers
        .restore(|| Marker::new(TickRange::default(), PayloadId::default(), String::new()))?;
    (doc.link_groups, doc.vacancies.link_groups) = dto
        .link_groups
        .try_map(|clips| Ok(LinkGroup { clips }))?
        .restore(LinkGroup::default)?;
    (doc.channel_groups, doc.vacancies.channel_groups) = dto
        .channel_groups
        .restore(|| ChannelGroup::Vec2([TrackId::from_raw(0, 0); 2]))?;
    charge(doc.tracks.len() as u64)?;
    validate_hierarchy(&doc)?;
    charge(payload_meta_entries.len() as u64)?;
    ensure(
        payload_meta_entries
            .windows(2)
            .all(|pair| pair[0].0 < pair[1].0),
        "unordered or duplicate payload metadata",
    )?;
    for (key, _) in &payload_meta_entries {
        if let super::PayloadMetaKey::Track(tid, _) = *key {
            let entry = validated(
                doc.require_track(tid),
                "payload metadata references missing track",
            )?;
            ensure(
                matches!(entry.kind(), TrackKind::Discrete(_)),
                "track-scoped payload metadata requires a discrete track",
            )?;
        }
    }
    doc.payload_meta = super::PayloadMetaTable::from_sorted_unique(payload_meta_entries);
    rebuild_document_indices(&mut doc, &mut charge)?;
    doc.recompute_solo_track_count();

    Ok(doc)
}

impl TryFrom<TimebaseDto> for Timebase {
    type Error = CoreError;

    fn try_from(dto: TimebaseDto) -> Result<Self> {
        let tempo_map = validated(
            TempoMap::try_new(dto.ticks_per_second, dto.tempo_points),
            "invalid tempo map",
        )?;
        let time_sig_map = validated(
            TimeSigMap::try_new(dto.time_signatures),
            "invalid time signature map",
        )?;
        let timebase = Self {
            ticks_per_second: dto.ticks_per_second,
            frame_rate: dto.frame_rate,
            tempo_map,
            time_sig_map,
        };
        validated(validate_timebase(&timebase), "invalid timebase")?;
        Ok(timebase)
    }
}

impl<K: SlotKey, T> ArenaDto<K, T> {
    fn capture<U>(
        arena: &SlotArena<K, U>,
        _vacancies: &Vacancies<K>,
        mut value: impl FnMut(&U) -> T,
    ) -> Self {
        Self {
            live: arena.iter().map(|(id, entry)| (id, value(entry))).collect(),
            vacant: arena.vacant_keys().collect(),
            high_water: arena.capture_high_water(),
        }
    }

    fn try_map<U>(self, mut value: impl FnMut(T) -> Result<U>) -> Result<ArenaDto<K, U>> {
        let live = self
            .live
            .into_iter()
            .map(|(id, entry)| Ok((id, value(entry)?)))
            .collect::<Result<_>>()?;
        Ok(ArenaDto {
            live,
            vacant: self.vacant,
            high_water: self.high_water,
        })
    }

    fn restore(self, placeholder: impl Fn() -> T) -> Result<(SlotArena<K, T>, Vacancies<K>)> {
        // Dense backing records bound the allocation even for untrusted sparse slot indices.
        let len = self
            .live
            .len()
            .checked_add(self.vacant.len())
            .ok_or(CoreError::InvariantViolation("arena length overflow"))?;
        let mut by_index = Vec::with_capacity(len);
        by_index.resize_with(len, || None);
        for (id, entry) in self
            .live
            .into_iter()
            .map(|(id, value)| (id, Some(value)))
            .chain(self.vacant.iter().copied().map(|id| (id, None)))
        {
            let raw = id.into_raw_slot();
            let slot =
                by_index
                    .get_mut(raw.index as usize)
                    .ok_or(CoreError::InvariantViolation(
                        "arena slot index exceeds record count",
                    ))?;
            ensure(
                slot.is_none() && raw.generation != 0,
                "duplicate slot or invalid generation",
            )?;
            *slot = Some((id, entry));
        }
        let mut arena = SlotArena::with_capacity(len);
        for record in by_index {
            let (id, entry) = record.ok_or(CoreError::InvariantViolation("missing arena slot"))?;
            ensure(
                arena.insert_at(id, entry.unwrap_or_else(&placeholder)),
                "failed to restore arena slot",
            )?;
        }
        for &id in &self.vacant {
            ensure(arena.remove(id).is_some(), "failed to restore vacant slot")?;
        }
        arena.restore_high_water(&self.high_water)?;
        Ok((arena, Vacancies(self.vacant)))
    }
}

impl From<&TrackKind> for TrackKindDto {
    fn from(kind: &TrackKind) -> Self {
        match kind {
            TrackKind::Group => Self::Group,
            TrackKind::Curve(track) => Self::Curve(CurveTrackDto {
                times: track.times.clone(),
                values: track.values.clone(),
                tangents: track.tangents.clone(),
                pre_values: track.pre_values.clone(),
                key_types: track.key_types.clone(),
                dense_to_key: track.keys.dense_to_key.clone(),
                vacant_keys: track.keys.key_slots.vacant_keys().collect(),
                key_high_water: track.keys.key_slots.capture_high_water(),
                default_value: track.default_value,
                modifiers: track.modifiers.clone(),
                smooth_mode: track.smooth_mode,
                cyclic_handles: track.cyclic_handles,
                pre_extrapolation: track.pre_extrapolation,
                post_extrapolation: track.post_extrapolation,
            }),
            TrackKind::Quat(track) => Self::Quat(QuatTrackDto {
                times: track.times.clone(),
                quats: track.quats.clone(),
                interps: track.interps.clone(),
                in_tangents: track.in_tangents.clone(),
                out_tangents: track.out_tangents.clone(),
                key_types: track.key_types.clone(),
                dense_to_key: track.keys.dense_to_key.clone(),
                vacant_keys: track.keys.key_slots.vacant_keys().collect(),
                key_high_water: track.keys.key_slots.capture_high_water(),
            }),
            TrackKind::Clip(track) => Self::Clip {
                policy: track.policy,
                clips: track.clips.clone(),
            },
            TrackKind::Discrete(track) => Self::Discrete(DiscreteTrackDto {
                times: track.times.clone(),
                payloads: track.payloads.clone(),
                kind: track.kind,
                key_types: track.key_types.clone(),
                dense_to_key: track.keys.dense_to_key.clone(),
                vacant_keys: track.keys.key_slots.vacant_keys().collect(),
                key_high_water: track.keys.key_slots.capture_high_water(),
            }),
            TrackKind::Marker(track) => Self::Marker {
                markers: track.markers.clone(),
            },
        }
    }
}

impl TryFrom<TrackDto> for TrackEntry {
    type Error = CoreError;

    fn try_from(dto: TrackDto) -> Result<Self> {
        let kind = match dto.kind {
            TrackKindDto::Group => TrackKind::Group,
            TrackKindDto::Curve(track) => TrackKind::Curve(track.try_into()?),
            TrackKindDto::Quat(track) => TrackKind::Quat(track.try_into()?),
            TrackKindDto::Clip { policy, clips } => {
                let mut track = ClipTrack::new(policy);
                track.clips = clips;
                TrackKind::Clip(track)
            }
            TrackKindDto::Discrete(track) => TrackKind::Discrete(track.try_into()?),
            TrackKindDto::Marker { markers } => TrackKind::Marker(MarkerTrack {
                markers,
                max_end: Vec::new(),
                has_ranges: false,
            }),
        };
        Ok(Self {
            kind,
            properties: dto.properties,
            revision: dto.revision,
            parent: dto.parent,
            children: dto.children,
        })
    }
}

impl TryFrom<CurveTrackDto> for CurveTrack {
    type Error = CoreError;

    fn try_from(dto: CurveTrackDto) -> Result<Self> {
        validate_soa(
            &dto.times,
            &[dto.values.len(), dto.tangents.len(), dto.dense_to_key.len()],
        )?;
        ensure(
            dto.default_value.is_finite(),
            "non-finite curve default value",
        )?;
        let mut curve = Self {
            times: dto.times,
            values: dto.values,
            tangents: dto.tangents,
            keys: restore_keys(dto.dense_to_key, dto.vacant_keys, dto.key_high_water)?,
            pre_values: dto.pre_values,
            key_types: dto.key_types,
            default_value: dto.default_value,
            modifiers: dto.modifiers,
            smooth_mode: dto.smooth_mode,
            cyclic_handles: dto.cyclic_handles,
            pre_extrapolation: dto.pre_extrapolation,
            post_extrapolation: dto.post_extrapolation,
            #[cfg(feature = "edit")]
            envelope: super::envelope::CurveEnvelopeTree::default(),
        };
        validate_key_types(&curve.key_types, |id| curve.dense_index(id).is_some())?;
        ensure(
            curve
                .pre_values
                .windows(2)
                .all(|pair| pair[0].0 < pair[1].0),
            "unordered or duplicate curve pre-values",
        )?;
        for &(id, _) in &curve.pre_values {
            ensure(
                curve.dense_index(id).is_some(),
                "pre-value references a missing key",
            )?;
        }
        for index in 0..curve.times.len() {
            validated(
                curve.key_at(index).validate(),
                "invalid scalar value or tangent",
            )?;
        }
        for modifier in &curve.modifiers {
            validated(modifier.validate(), "invalid curve modifier")?;
        }
        curve.rebuild_key_slots();
        #[cfg(feature = "edit")]
        curve.envelope.prewarm(curve.times.len());
        Ok(curve)
    }
}

impl TryFrom<QuatTrackDto> for QuatTrack {
    type Error = CoreError;

    fn try_from(dto: QuatTrackDto) -> Result<Self> {
        validate_soa(
            &dto.times,
            &[dto.quats.len(), dto.interps.len(), dto.dense_to_key.len()],
        )?;
        let has_hermite = dto.interps.contains(&QuatInterp::CubicHermite);
        let empty_tangents = dto.in_tangents.is_empty() && dto.out_tangents.is_empty();
        ensure(
            (empty_tangents && !has_hermite)
                || (dto.in_tangents.len() == dto.times.len()
                    && dto.out_tangents.len() == dto.times.len()),
            "invalid quaternion tangent array lengths",
        )?;
        ensure(
            dto.in_tangents
                .iter()
                .chain(&dto.out_tangents)
                .flatten()
                .all(|v| v.is_finite()),
            "non-finite quaternion derivative",
        )?;
        for quat in &dto.quats {
            let norm_sq = quat
                .iter()
                .map(|component| component * component)
                .sum::<f64>();
            ensure(
                norm_sq.is_finite() && (norm_sq - 1.0).abs() <= 16.0 * f64::EPSILON,
                "invalid unit quaternion",
            )?;
        }
        let quat = Self {
            times: dto.times,
            quats: dto.quats,
            interps: dto.interps,
            in_tangents: dto.in_tangents,
            out_tangents: dto.out_tangents,
            keys: restore_keys(dto.dense_to_key, dto.vacant_keys, dto.key_high_water)?,
            key_types: dto.key_types,
        };
        validate_key_types(&quat.key_types, |id| quat.dense_index(id).is_some())?;
        Ok(quat)
    }
}

impl TryFrom<DiscreteTrackDto> for DiscreteTrack {
    type Error = CoreError;

    fn try_from(dto: DiscreteTrackDto) -> Result<Self> {
        validate_soa(&dto.times, &[dto.payloads.len(), dto.dense_to_key.len()])?;
        let disc = Self {
            times: dto.times,
            payloads: dto.payloads,
            keys: restore_keys(dto.dense_to_key, dto.vacant_keys, dto.key_high_water)?,
            kind: dto.kind,
            key_types: dto.key_types,
        };
        validate_key_types(&disc.key_types, |id| disc.dense_index(id).is_some())?;
        Ok(disc)
    }
}

fn validate_key_types(
    entries: &[(KeyId, super::KeyframeType)],
    has_key: impl Fn(KeyId) -> bool,
) -> Result<()> {
    ensure(
        entries.windows(2).all(|pair| pair[0].0 < pair[1].0),
        "unordered or duplicate key_types",
    )?;
    for &(id, kt) in entries {
        ensure(
            kt != super::KeyframeType::Keyframe,
            "default keyframe type must be omitted from sparse key_types",
        )?;
        ensure(has_key(id), "key_types references a missing key")?;
    }
    Ok(())
}

fn restore_keys(
    dense_to_key: Vec<KeyId>,
    vacant: Vec<KeyId>,
    high_water: Vec<(u32, u32)>,
) -> Result<KeyIndex> {
    let live = dense_to_key
        .iter()
        .copied()
        .enumerate()
        .map(|(index, id)| (id, index))
        .collect();
    let (key_slots, vacancies) = ArenaDto {
        live,
        vacant,
        high_water,
    }
    .restore(|| 0)?;
    Ok(KeyIndex {
        dense_to_key,
        key_slots,
        vacancies,
    })
}

fn validate_soa(times: &[Tick], lengths: &[usize]) -> Result<()> {
    ensure(
        lengths.iter().all(|&len| len == times.len()),
        "mismatched key array lengths",
    )?;
    ensure(
        times.windows(2).all(|pair| pair[0] < pair[1]),
        "key timestamps are not strictly increasing",
    )
}

fn validate_hierarchy(doc: &TimelineDoc) -> Result<()> {
    let mut visited = BTreeSet::new();
    let mut pending: Vec<_> = doc
        .root_tracks
        .iter()
        .copied()
        .map(|id| (None, id))
        .collect();
    while let Some((parent, id)) = pending.pop() {
        let entry = validated(doc.require_track(id), "invalid track in hierarchy")?;
        ensure(
            visited.insert(id) && entry.parent == parent,
            "duplicate track, cycle, or invalid parent",
        )?;
        ensure(entry.revision <= doc.publish_rev, "invalid track revision")?;
        ensure(
            matches!(entry.kind, TrackKind::Group) || entry.children.is_empty(),
            "leaf track has children",
        )?;
        pending.extend(
            entry
                .children
                .iter()
                .copied()
                .map(|child| (Some(id), child)),
        );
    }
    ensure(
        visited.len() == doc.tracks.len(),
        "unreachable track in hierarchy",
    )
}

fn rebuild_document_indices(
    doc: &mut TimelineDoc,
    charge: &mut impl FnMut(u64) -> Result<()>,
) -> Result<()> {
    // Populate the runtime owner indices while validating unique membership.
    doc.clip_owners.resize(doc.clips.slot_count(), None);
    doc.marker_owners.resize(doc.markers.slot_count(), None);
    let mut clip_count = 0;
    let mut marker_count = 0;
    let mut overlap_pairs = BTreeSet::new();
    for (track_id, entry) in doc.tracks.iter_mut() {
        match &mut entry.kind {
            TrackKind::Clip(track) => {
                let intervals = track
                    .clips
                    .iter()
                    .map(|&id| {
                        let clip = doc
                            .clips
                            .get(id)
                            .ok_or(CoreError::InvariantViolation("invalid clip handle"))?;
                        ensure(
                            clip.id == id
                                && doc.clip_owners[id.index() as usize]
                                    .replace(track_id)
                                    .is_none(),
                            "mismatched or duplicate clip handle",
                        )?;
                        Ok((
                            id,
                            validated(clip.validate_placement(), "invalid clip placement")?,
                        ))
                    })
                    .collect::<Result<_>>()?;
                let (rebuilt, overlaps) = validated(
                    ClipTrack::rebuild(track.policy, intervals),
                    "invalid clip overlaps",
                )?;
                ensure(track.clips == rebuilt.clips, "unordered clip handles")?;
                overlap_pairs.extend(
                    overlaps
                        .into_iter()
                        .map(|(left, right)| (track_id, left, right)),
                );
                clip_count += rebuilt.clips.len();
                *track = rebuilt;
            }
            TrackKind::Marker(track) => {
                let mut previous = None;
                let mut running_max = Tick::MIN;
                marker_count += track.markers.len();
                track.max_end.clear();
                track.max_end.reserve(track.markers.len());
                track.has_ranges = false;
                for &id in &track.markers {
                    let marker = doc
                        .markers
                        .get(id)
                        .ok_or(CoreError::InvariantViolation("invalid marker handle"))?;
                    ensure(
                        marker.id == id
                            && doc.marker_owners[id.index() as usize]
                                .replace(track_id)
                                .is_none(),
                        "mismatched or duplicate marker handle",
                    )?;
                    validated(
                        TickRange::try_new(marker.range.start(), marker.range.duration()),
                        "invalid marker range",
                    )?;
                    let key = (marker.range.start(), id);
                    ensure(
                        previous.is_none_or(|prev| prev < key),
                        "unordered marker handles",
                    )?;
                    previous = Some(key);
                    track.has_ranges |= !marker.range.is_empty();
                    running_max = running_max.max(marker.range.end());
                    track.max_end.push(running_max);
                }
            }
            _ => {}
        }
    }
    ensure(
        clip_count == doc.clips.len() && marker_count == doc.markers.len(),
        "unowned clip or marker",
    )?;
    for (id, edge) in doc.transitions.iter() {
        let pair = (edge.track, edge.left_clip, edge.right_clip);
        ensure(
            id == edge.id && overlap_pairs.remove(&pair),
            "invalid or duplicate transition",
        )?;
        doc.transitions_by_pair.insert(pair, id);
    }
    ensure(overlap_pairs.is_empty(), "overlap has no transition")?;
    // Memoize `(warp_track, start_tick, end_tick) -> SpanValueBounds` so many clips or transitions
    // referencing the same dense warp curve over identical windows pay the scan cost once instead
    // of quadratically, while distinct windows still charge their actual span scan count against
    // the work budget.
    let mut warp_bounds_cache: BTreeMap<(TrackId, Tick, Tick), crate::curve::SpanValueBounds> =
        BTreeMap::new();
    for (id, clip) in doc.clips.iter() {
        validated(clip.validate_placement(), "invalid clip placement")?;
        validate_clip_window_cached(
            doc,
            clip,
            Tick::ZERO,
            clip.duration,
            &mut warp_bounds_cache,
            charge,
        )?;
        if let ClipTimeWarp::Curve(reference) = clip.time_warp {
            doc.warp_dependents
                .entry(reference.track_id())
                .or_default()
                .insert(id);
        }
        if let Some(group) = clip.link_group {
            ensure(
                doc.link_groups
                    .get(group)
                    .is_some_and(|group| group.clips.binary_search(&id).is_ok()),
                "invalid clip link group reference",
            )?;
        }
    }
    for (_, edge) in doc.transitions.iter() {
        let left = doc
            .clips
            .get(edge.left_clip)
            .ok_or(CoreError::InvariantViolation("invalid transition clip"))?;
        let right = doc
            .clips
            .get(edge.right_clip)
            .ok_or(CoreError::InvariantViolation("invalid transition clip"))?;
        let overlap = left
            .range()
            .ok()
            .zip(right.range().ok())
            .and_then(|(l, r)| l.intersection(r))
            .ok_or(CoreError::InvariantViolation("transition without overlap"))?
            .duration();
        let tail = left
            .duration
            .checked_add(overlap)
            .ok_or(CoreError::InvariantViolation(
                "invalid crossfade media handle range",
            ))?;
        validate_clip_window_cached(doc, left, Tick::ZERO, tail, &mut warp_bounds_cache, charge)?;
        validate_clip_window_cached(
            doc,
            right,
            Tick(-overlap.0),
            right.duration,
            &mut warp_bounds_cache,
            charge,
        )?;
    }
    for (id, group) in doc.link_groups.iter() {
        ensure(
            group.clips.windows(2).all(|pair| pair[0] < pair[1]),
            "unordered or duplicate linked clips",
        )?;
        for &member in &group.clips {
            ensure(
                doc.clips
                    .get(member)
                    .is_some_and(|clip| clip.link_group == Some(id)),
                "invalid link group member",
            )?;
        }
    }
    for (_, group) in doc.channel_groups.iter() {
        validated(doc.validate_channel_group(group), "invalid channel group")?;
    }
    Ok(())
}

fn validate_clip_window_cached(
    doc: &TimelineDoc,
    clip: &Clip,
    min: Tick,
    max: Tick,
    cache: &mut BTreeMap<(TrackId, Tick, Tick), crate::curve::SpanValueBounds>,
    charge: &mut impl FnMut(u64) -> Result<()>,
) -> Result<()> {
    if min > max {
        return Err(CoreError::InvariantViolation("invalid clip source map"));
    }
    match clip.time_warp {
        ClipTimeWarp::Linear(_) => {
            charge(1)?;
            validated(
                clip.validate_source_window(min, max, None),
                "invalid clip source map",
            )
        }
        ClipTimeWarp::Curve(reference) => {
            let warp_id = reference.track_id();
            let curve = validated(doc.curve_track(warp_id), "invalid clip source map")?;
            let start = clip
                .warp_phase_offset
                .checked_add(min)
                .ok_or(CoreError::InvariantViolation("invalid clip source map"))?;
            let end = clip
                .warp_phase_offset
                .checked_add(max)
                .ok_or(CoreError::InvariantViolation("invalid clip source map"))?;
            let key = (warp_id, start, end);
            let bounds = if let Some(&cached) = cache.get(&key) {
                charge(1)?;
                cached
            } else {
                let times = curve.times();
                let lo = times.partition_point(|&t| t < start);
                let hi = times.partition_point(|&t| t <= end);
                let scan_units = (hi.saturating_sub(lo) as u64).saturating_add(1);
                charge(scan_units)?;
                let computed = curve
                    .samples()
                    .held_range_bounds(start.into(), end.into(), curve.default_value())
                    .ok_or(CoreError::InvariantViolation("invalid clip source map"))?;
                cache.insert(key, computed);
                computed
            };
            validated(
                clip.validate_precomputed_curve_bounds(bounds),
                "invalid clip source map",
            )
        }
    }
}

fn ensure(valid: bool, reason: &'static str) -> Result<()> {
    if valid {
        Ok(())
    } else {
        Err(CoreError::InvariantViolation(reason))
    }
}

fn validated<T>(result: Result<T>, reason: &'static str) -> Result<T> {
    result.map_err(|_| CoreError::InvariantViolation(reason))
}

// serde_json is a dev-dependency. Drive the same DTO visitors directly over
// bounded UTF-8, without constructing an intermediate JSON value tree.
#[cfg(all(feature = "serde", feature = "binary"))]
mod bounded_json {
    use super::{
        CoreError, Deserialize, Deserializer, Result, String, TimelineDoc, TimelineDocDto,
        TrackKindDto, ensure, try_from_dto_with_work_budget,
    };
    use crate::binary::DecodeLimits;
    use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor, value::Error as Syntax};
    type Parsed<T> = core::result::Result<T, Syntax>;

    fn invalid() -> Syntax {
        de::Error::custom("invalid archive JSON")
    }

    fn check(required: usize, available: usize) -> Result<()> {
        if required > available {
            return Err(CoreError::CapacityExceeded {
                required,
                available,
            });
        }
        Ok(())
    }

    impl TimelineDoc {
        /// Decodes legacy or v2 JSON under the input, heap and validation budgets.
        pub fn from_json_str_with_limits(input: &str, limits: &DecodeLimits) -> Result<Self> {
            Self::from_json_slice_with_limits(input.as_bytes(), limits)
        }

        /// Checks the original byte count before UTF-8 validation or parsing.
        pub fn from_json_slice_with_limits(input: &[u8], limits: &DecodeLimits) -> Result<Self> {
            check(input.len(), limits.max_input_bytes)?;
            let mut parser = Parser {
                rest: core::str::from_utf8(input)
                    .map_err(|_| CoreError::InvariantViolation("invalid JSON UTF-8"))?,
                depth: 0,
                memory: limits.max_peak_memory_bytes,
                work: limits.max_validation_work_units,
                error: None,
            };
            let dto = TimelineDocDto::deserialize(&mut parser).map_err(|_| {
                parser
                    .error
                    .take()
                    .unwrap_or(CoreError::InvariantViolation("invalid archive JSON"))
            })?;
            ensure(parser.peek().is_none(), "trailing JSON input")?;
            check_counts(&dto, limits)?;
            try_from_dto_with_work_budget(dto, Some(parser.work))
        }
    }

    fn check_counts(dto: &TimelineDocDto, limits: &DecodeLimits) -> Result<()> {
        check(dto.timebase.tempo_points.len(), limits.max_total_keys)?;
        check(dto.timebase.time_signatures.len(), limits.max_total_keys)?;
        check(
            dto.tracks
                .live
                .len()
                .saturating_add(dto.tracks.vacant.len()),
            limits.max_tracks,
        )?;
        check(
            dto.clips.live.len().saturating_add(dto.clips.vacant.len()),
            limits.max_total_clips,
        )?;
        check(
            dto.transitions
                .live
                .len()
                .saturating_add(dto.transitions.vacant.len()),
            limits.max_total_clips,
        )?;
        check(
            dto.link_groups
                .live
                .len()
                .saturating_add(dto.link_groups.vacant.len()),
            limits.max_total_clips,
        )?;
        check(
            dto.channel_groups
                .live
                .len()
                .saturating_add(dto.channel_groups.vacant.len()),
            limits.max_tracks,
        )?;
        check(
            dto.markers
                .live
                .len()
                .saturating_add(dto.markers.vacant.len()),
            limits.max_total_markers,
        )?;
        for (_, marker) in &dto.markers.live {
            check(marker.label.len(), limits.max_string_bytes)?;
        }
        check(dto.payload_meta.len(), limits.max_total_keys)?;
        for (_, meta) in &dto.payload_meta {
            check(meta.label.len(), limits.max_string_bytes)?;
        }
        let mut keys = 0usize;
        for (_, track) in &dto.tracks.live {
            check(track.properties.name.len(), limits.max_string_bytes)?;
            let count = match &track.kind {
                TrackKindDto::Curve(c) => {
                    check(c.modifiers.len(), limits.max_modifiers_per_track)?;
                    c.times.len() + c.vacant_keys.len()
                }
                TrackKindDto::Discrete(d) => d.times.len() + d.vacant_keys.len(),
                TrackKindDto::Quat(q) => q.times.len() + q.vacant_keys.len(),
                _ => 0,
            };
            keys = keys
                .checked_add(count)
                .ok_or(CoreError::ArithmeticOverflow)?;
            check(keys, limits.max_total_keys)?;
        }
        Ok(())
    }

    struct Parser<'a> {
        rest: &'a str,
        depth: usize,
        memory: usize,
        work: u64,
        error: Option<CoreError>,
    }
    impl Parser<'_> {
        // Charge each element before the visitor can grow a DTO vector.
        // Include spare capacity, canonical restore and derived indices.
        fn charge(&mut self, bytes: usize) -> Parsed<()> {
            if self.work == 0 || bytes > self.memory {
                self.error = Some(CoreError::CapacityExceeded {
                    required: bytes,
                    available: if self.work == 0 { 0 } else { self.memory },
                });
                return Err(invalid());
            }
            self.work -= 1;
            self.memory -= bytes;
            Ok(())
        }

        fn peek(&mut self) -> Option<u8> {
            self.rest = self.rest.trim_start_matches([' ', '\t', '\r', '\n']);
            self.rest.as_bytes().first().copied()
        }
        fn take(&mut self, token: &str) -> Parsed<()> {
            self.rest = self.rest.strip_prefix(token).ok_or_else(invalid)?;
            Ok(())
        }
        fn hex(&mut self) -> Parsed<u16> {
            let digits = self
                .rest
                .get(..4)
                .filter(|s| s.bytes().all(|c| c.is_ascii_hexdigit()))
                .ok_or_else(invalid)?;
            self.rest = &self.rest[4..];
            u16::from_str_radix(digits, 16).map_err(|_| invalid())
        }
        fn string(&mut self) -> Parsed<String> {
            self.take("\"")?;
            let mut value = String::new();
            loop {
                let n = self
                    .rest
                    .bytes()
                    .position(|b| b == b'"' || b == b'\\' || b < 32)
                    .ok_or_else(invalid)?;
                self.charge(n.saturating_mul(2).saturating_add(8))?;
                value.push_str(&self.rest[..n]);
                self.rest = &self.rest[n..];
                if self.rest.starts_with('"') {
                    self.take("\"")?;
                    return Ok(value);
                }
                self.take("\\")?;
                let escape = *self
                    .rest
                    .as_bytes()
                    .first()
                    .filter(|c| c.is_ascii())
                    .ok_or_else(invalid)?;
                self.rest = &self.rest[1..];
                value.push(match escape {
                    b'"' | b'\\' | b'/' => escape as char,
                    b'n' => '\n',
                    b'r' => '\r',
                    b't' => '\t',
                    b'b' => '\x08',
                    b'f' => '\x0c',
                    b'u' => {
                        let high = self.hex()?;
                        if (0xd800..=0xdbff).contains(&high) {
                            self.take("\\u")?;
                            let low = self.hex()?;
                            if !(0xdc00..=0xdfff).contains(&low) {
                                return Err(invalid());
                            }
                            char::from_u32(
                                0x10000
                                    + (u32::from(high - 0xd800) << 10)
                                    + u32::from(low - 0xdc00),
                            )
                            .ok_or_else(invalid)?
                        } else {
                            char::from_u32(u32::from(high)).ok_or_else(invalid)?
                        }
                    }
                    _ => return Err(invalid()),
                });
            }
        }
        fn digits(&mut self) -> Parsed<()> {
            let count = self.rest.bytes().take_while(u8::is_ascii_digit).count();
            if count == 0 {
                return Err(invalid());
            }
            self.rest = &self.rest[count..];
            Ok(())
        }
        fn number<'de, V: Visitor<'de>>(&mut self, visitor: V) -> Parsed<V::Value> {
            let start = self.rest;
            let signed = self.take("-").is_ok();
            if self.take("0").is_err() {
                self.digits()?;
            }
            let mut float = self.take(".").is_ok();
            if float {
                self.digits()?;
            }
            if self.take("e").is_ok() || self.take("E").is_ok() {
                float = true;
                if self.take("-").is_err() {
                    let _ = self.take("+");
                }
                self.digits()?;
            }
            let raw = &start[..start.len() - self.rest.len()];
            if !float && raw != "-0" {
                if signed {
                    if let Ok(i) = raw.parse::<i64>() {
                        return visitor.visit_i64(i);
                    }
                } else if let Ok(i) = raw.parse::<u64>() {
                    return visitor.visit_u64(i);
                }
            }
            let number = raw.parse::<f64>().map_err(|_| invalid())?;
            if !number.is_finite() {
                return Err(invalid());
            }
            visitor.visit_f64(number)
        }
    }

    struct Items<'a, 'de> {
        parser: &'a mut Parser<'de>,
        first: bool,
    }
    impl Items<'_, '_> {
        fn next(&mut self, end: u8) -> Parsed<bool> {
            if self.parser.peek() == Some(end) {
                return Ok(false);
            }
            if !self.first {
                self.parser.take(",")?;
                self.parser.peek();
            }
            self.first = false;
            Ok(true)
        }
    }
    impl<'de> SeqAccess<'de> for Items<'_, 'de> {
        type Error = Syntax;
        fn next_element_seed<T: DeserializeSeed<'de>>(
            &mut self,
            seed: T,
        ) -> Parsed<Option<T::Value>> {
            if !self.next(b']')? {
                return Ok(None);
            }
            self.parser
                .charge(core::mem::size_of::<T::Value>().saturating_mul(8).max(32))?;
            seed.deserialize(&mut *self.parser).map(Some)
        }
    }
    impl<'de> MapAccess<'de> for Items<'_, 'de> {
        type Error = Syntax;
        fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Parsed<Option<K::Value>> {
            if !self.next(b'}')? {
                return Ok(None);
            }
            let key = self.parser.string()?;
            self.parser.peek();
            self.parser.take(":")?;
            seed.deserialize(de::value::StringDeserializer::new(key))
                .map(Some)
        }
        fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Parsed<V::Value> {
            seed.deserialize(&mut *self.parser)
        }
    }

    impl<'de> Deserializer<'de> for &mut Parser<'de> {
        type Error = Syntax;
        fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Parsed<V::Value> {
            self.charge(16)?;
            match self.peek().ok_or_else(invalid)? {
                b'n' => {
                    self.take("null")?;
                    visitor.visit_unit()
                }
                b't' => {
                    self.take("true")?;
                    visitor.visit_bool(true)
                }
                b'f' => {
                    self.take("false")?;
                    visitor.visit_bool(false)
                }
                b'"' => visitor.visit_string(self.string()?),
                b'[' | b'{' if self.depth < 64 => {
                    self.depth += 1;
                    let object = self.rest.starts_with('{');
                    self.rest = &self.rest[1..];
                    let items = Items {
                        parser: self,
                        first: true,
                    };
                    let result = if object {
                        visitor.visit_map(items)?
                    } else {
                        visitor.visit_seq(items)?
                    };
                    self.peek();
                    self.take(if object { "}" } else { "]" })?;
                    self.depth -= 1;
                    Ok(result)
                }
                b'-' | b'0'..=b'9' => self.number(visitor),
                _ => Err(invalid()),
            }
        }
        fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Parsed<V::Value> {
            if self.peek() == Some(b'n') {
                self.charge(16)?;
                self.take("null")?;
                visitor.visit_none()
            } else {
                visitor.visit_some(self)
            }
        }
        fn deserialize_newtype_struct<V: Visitor<'de>>(
            self,
            _: &'static str,
            visitor: V,
        ) -> Parsed<V::Value> {
            visitor.visit_newtype_struct(self)
        }
        fn deserialize_enum<V: Visitor<'de>>(
            self,
            _: &'static str,
            _: &'static [&'static str],
            visitor: V,
        ) -> Parsed<V::Value> {
            self.charge(16)?;
            if self.peek() == Some(b'"') {
                return visitor.visit_enum(de::value::StringDeserializer::new(self.string()?));
            }
            if self.depth >= 64 {
                return Err(invalid());
            }
            self.take("{")?;
            self.depth += 1;
            let value = visitor.visit_enum(de::value::MapAccessDeserializer::new(Items {
                parser: self,
                first: true,
            }));
            self.depth -= 1;
            let value = value?;
            self.peek();
            self.take("}")?;
            Ok(value)
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf
            unit unit_struct seq tuple tuple_struct map struct identifier ignored_any
        }
    }

    #[test]
    fn null_and_enum_nodes_consume_their_own_budget() {
        for rest in ["null", r#"{"Curve":{}}"#] {
            let mut parser = Parser {
                rest,
                depth: 0,
                memory: 15,
                work: 10,
                error: None,
            };
            if rest == "null" {
                assert!(Option::<u8>::deserialize(&mut parser).is_err());
            } else {
                assert!(TrackKindDto::deserialize(&mut parser).is_err());
            }
            assert_eq!(parser.rest, rest);
            assert_eq!(
                parser.error,
                Some(CoreError::CapacityExceeded {
                    required: 16,
                    available: 15
                })
            );
        }
    }
}
