//! Validated archives of canonical document state and generational handles.

use alloc::{collections::BTreeSet, string::String, vec::Vec};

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
    ChannelGroup, Clip, ClipPlacementPolicy, ClipTimeWarp, ClipTrack, CrossfadeEdge, CurveTrack,
    DiscreteTrack, LinkGroup, Marker, MarkerTrack, QuatTrack, TimelineDoc, TrackEntry, TrackKind,
    TrackProperties,
    arena::{KeyIndex, Vacancies},
    doc::validate_timebase,
};

/// Serialized state excludes leases, projections, and derived indices.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TimelineDocDto {
    pub doc_id: DocId,
    pub history_head: HistoryHeadId,
    pub publish_rev: u64,
    pub preview_seq: u64,
    pub timebase: TimebaseDto,
    pub tracks: ArenaDto<TrackId, TrackDto>,
    pub root_tracks: Vec<TrackId>,
    pub clips: ArenaDto<ClipId, Clip>,
    pub transitions: ArenaDto<TransitionId, CrossfadeEdge>,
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

impl From<&TimelineDoc> for TimelineDocDto {
    fn from(doc: &TimelineDoc) -> Self {
        Self {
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
            clips: ArenaDto::capture(&doc.clips, &doc.vacancies.clips, Clip::clone),
            transitions: ArenaDto::capture(&doc.transitions, &doc.vacancies.transitions, |edge| {
                *edge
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
        let mut doc = Self::new(dto.doc_id);
        ensure(
            dto.preview_seq >= dto.publish_rev,
            "invalid document revisions",
        )?;
        doc.history_head = dto.history_head;
        doc.publish_rev = dto.publish_rev;
        doc.preview_seq = dto.preview_seq;
        doc.timebase = dto.timebase.try_into()?;
        doc.root_tracks = dto.root_tracks;
        (doc.tracks, doc.vacancies.tracks) =
            dto.tracks
                .try_map(TrackEntry::try_from)?
                .restore(|| TrackEntry {
                    kind: TrackKind::Group,
                    parent: None,
                    children: Vec::new(),
                    properties: TrackProperties::default(),
                    revision: 0,
                })?;
        (doc.clips, doc.vacancies.clips) = dto.clips.restore(|| {
            let range = TickRange::try_new(Tick::ZERO, Tick(1)).expect("unit range");
            Clip::new(
                range,
                Tick::ZERO,
                FrameRate::default(),
                PayloadId::default(),
            )
            .expect("unit clip")
        })?;
        (doc.transitions, doc.vacancies.transitions) =
            dto.transitions.restore(|| CrossfadeEdge {
                id: TransitionId::from_raw(0, 0),
                track: TrackId::from_raw(0, 0),
                left_clip: ClipId::from_raw(0, 0),
                right_clip: ClipId::from_raw(0, 0),
                curve: super::TransitionCurve::Linear,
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
        validate_hierarchy(&doc)?;
        rebuild_document_indices(&mut doc)?;
        doc.recompute_solo_track_count();
        Ok(doc)
    }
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
            default_value: dto.default_value,
            modifiers: dto.modifiers,
            smooth_mode: dto.smooth_mode,
            cyclic_handles: dto.cyclic_handles,
            pre_extrapolation: dto.pre_extrapolation,
            post_extrapolation: dto.post_extrapolation,
            #[cfg(feature = "edit")]
            envelope: super::envelope::CurveEnvelopeTree::default(),
        };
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
        Ok(Self {
            times: dto.times,
            quats: dto.quats,
            interps: dto.interps,
            in_tangents: if has_hermite {
                dto.in_tangents
            } else {
                Vec::new()
            },
            out_tangents: if has_hermite {
                dto.out_tangents
            } else {
                Vec::new()
            },
            keys: restore_keys(dto.dense_to_key, dto.vacant_keys, dto.key_high_water)?,
        })
    }
}

impl TryFrom<DiscreteTrackDto> for DiscreteTrack {
    type Error = CoreError;

    fn try_from(dto: DiscreteTrackDto) -> Result<Self> {
        validate_soa(&dto.times, &[dto.payloads.len(), dto.dense_to_key.len()])?;
        Ok(Self {
            times: dto.times,
            payloads: dto.payloads,
            keys: restore_keys(dto.dense_to_key, dto.vacant_keys, dto.key_high_water)?,
        })
    }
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

fn rebuild_document_indices(doc: &mut TimelineDoc) -> Result<()> {
    let mut clip_ids = BTreeSet::new();
    let mut marker_ids = BTreeSet::new();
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
                            clip.id == id && clip_ids.insert(id),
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
                *track = rebuilt;
            }
            TrackKind::Marker(track) => {
                let mut previous = None;
                let mut running_max = Tick::MIN;
                track.max_end.clear();
                track.max_end.reserve(track.markers.len());
                track.has_ranges = false;
                for &id in &track.markers {
                    let marker = doc
                        .markers
                        .get(id)
                        .ok_or(CoreError::InvariantViolation("invalid marker handle"))?;
                    ensure(
                        marker.id == id && marker_ids.insert(id),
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
        clip_ids.len() == doc.clips.len() && marker_ids.len() == doc.markers.len(),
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
    for (id, clip) in doc.clips.iter() {
        validated(
            doc.validate_clip_source_bounds(clip),
            "invalid clip source map",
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
        validated(
            doc.validate_crossfade_pair(left, right, None),
            "invalid crossfade media handle range",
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
