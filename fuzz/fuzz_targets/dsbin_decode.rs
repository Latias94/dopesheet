#![no_main]

use dopesheet::Tick;
use dopesheet::binary::{
    DSBIN_HEADER_LEN, DSBIN_MAGIC, DSBIN_VERSION, DecodeLimits, decode_doc_with_limits, encode_doc,
    encode_doc_v1_compatible, inspect_header,
};
use dopesheet::curve::{CurveModifier, KeyTangent, TangentFlags, TangentMode};
use dopesheet::model::dto::{ArenaDto, TimelineDocDto, TrackKindDto};
use dopesheet::model::{
    Clip, ClipFades, ClipTimeWarp, CrossfadeEdge, DiscreteKind, FadeCurve, FadeEnvelope,
    LayerOrderPolicy, LayerStackDirection, Marker, TimelineDoc, TrackKind, TransitionEnvelope,
};
use libfuzzer_sys::fuzz_target;

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

fn ieee_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in bytes {
        let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

fn assert_tangent_bits_eq(a: &KeyTangent, b: &KeyTangent) {
    assert_eq!(a.in_dt.to_bits(), b.in_dt.to_bits());
    assert_eq!(a.in_dv.to_bits(), b.in_dv.to_bits());
    assert_eq!(a.out_dt.to_bits(), b.out_dt.to_bits());
    assert_eq!(a.out_dv.to_bits(), b.out_dv.to_bits());
    assert_eq!(a.interpolation, b.interpolation);
    assert_eq!(a.tangent_mode, b.tangent_mode);
    assert_eq!(a.flags, b.flags);
}

fn assert_quat_slice_bits_eq(a: &[[f64; 4]], b: &[[f64; 4]]) {
    assert_eq!(a.len(), b.len());
    for (qa, qb) in a.iter().zip(b) {
        for i in 0..4 {
            assert_eq!(qa[i].to_bits(), qb[i].to_bits());
        }
    }
}

fn assert_modifier_bits_eq(a: &CurveModifier, b: &CurveModifier) {
    match (*a, *b) {
        (
            CurveModifier::Stepped {
                step_ticks: sa,
                offset_ticks: oa,
                range: ra,
            },
            CurveModifier::Stepped {
                step_ticks: sb,
                offset_ticks: ob,
                range: rb,
            },
        ) => {
            assert_eq!(sa, sb);
            assert_eq!(oa, ob);
            assert_eq!(ra, rb);
        }
        (
            CurveModifier::Noise {
                scale_ticks: sa,
                strength: sta,
                phase_ticks: pa,
                seed: sda,
                octaves: oa,
                range: ra,
            },
            CurveModifier::Noise {
                scale_ticks: sb,
                strength: stb,
                phase_ticks: pb,
                seed: sdb,
                octaves: ob,
                range: rb,
            },
        ) => {
            assert_eq!(sa.to_bits(), sb.to_bits());
            assert_eq!(sta.to_bits(), stb.to_bits());
            assert_eq!(pa.to_bits(), pb.to_bits());
            assert_eq!(sda, sdb);
            assert_eq!(oa, ob);
            assert_eq!(ra, rb);
        }
        (
            CurveModifier::Wave {
                shape: sha,
                blend: bla,
                period_ticks: pea,
                amplitude: ama,
                phase: pha,
                offset: ofa,
                range: ra,
            },
            CurveModifier::Wave {
                shape: shb,
                blend: blb,
                period_ticks: peb,
                amplitude: amb,
                phase: phb,
                offset: ofb,
                range: rb,
            },
        ) => {
            assert_eq!(sha, shb);
            assert_eq!(bla, blb);
            assert_eq!(pea.to_bits(), peb.to_bits());
            assert_eq!(ama.to_bits(), amb.to_bits());
            assert_eq!(pha.to_bits(), phb.to_bits());
            assert_eq!(ofa.to_bits(), ofb.to_bits());
            assert_eq!(ra, rb);
        }
        (
            CurveModifier::Limits {
                min_v: mina,
                max_v: maxa,
                range: ra,
            },
            CurveModifier::Limits {
                min_v: minb,
                max_v: maxb,
                range: rb,
            },
        ) => {
            assert_eq!(mina.map(f64::to_bits), minb.map(f64::to_bits));
            assert_eq!(maxa.map(f64::to_bits), maxb.map(f64::to_bits));
            assert_eq!(ra, rb);
        }
        _ => panic!("curve modifier variant mismatch: {a:?} vs {b:?}"),
    }
}

fn assert_fade_curve_bits_eq(a: &FadeCurve, b: &FadeCurve) {
    match (*a, *b) {
        (FadeCurve::Linear, FadeCurve::Linear) | (FadeCurve::SmoothStep, FadeCurve::SmoothStep) => {
        }
        (
            FadeCurve::CubicBezier {
                x1: ax1,
                y1: ay1,
                x2: ax2,
                y2: ay2,
            },
            FadeCurve::CubicBezier {
                x1: bx1,
                y1: by1,
                x2: bx2,
                y2: by2,
            },
        ) => {
            assert_eq!(ax1.to_bits(), bx1.to_bits());
            assert_eq!(ay1.to_bits(), by1.to_bits());
            assert_eq!(ax2.to_bits(), bx2.to_bits());
            assert_eq!(ay2.to_bits(), by2.to_bits());
        }
        (
            FadeCurve::Exponential { exponent: ea },
            FadeCurve::Exponential { exponent: eb },
        ) => {
            assert_eq!(ea.to_bits(), eb.to_bits());
        }
        _ => panic!("fade curve variant mismatch: {a:?} vs {b:?}"),
    }
}

fn assert_fade_envelope_bits_eq(a: &FadeEnvelope, b: &FadeEnvelope) {
    assert_eq!(a.start, b.start);
    assert_eq!(a.duration, b.duration);
    assert_fade_curve_bits_eq(&a.curve, &b.curve);
}

fn assert_clip_fades_bits_eq(a: &ClipFades, b: &ClipFades) {
    match (&a.incoming, &b.incoming) {
        (None, None) => {}
        (Some(fa), Some(fb)) => assert_fade_envelope_bits_eq(fa, fb),
        _ => panic!("clip incoming fade presence mismatch"),
    }
    match (&a.outgoing, &b.outgoing) {
        (None, None) => {}
        (Some(fa), Some(fb)) => assert_fade_envelope_bits_eq(fa, fb),
        _ => panic!("clip outgoing fade presence mismatch"),
    }
}

fn assert_transition_envelope_bits_eq(a: &TransitionEnvelope, b: &TransitionEnvelope) {
    assert_eq!(a.rising_clip.raw(), b.rising_clip.raw());
    assert_fade_envelope_bits_eq(&a.phase, &b.phase);
}

fn assert_time_warp_bits_eq(a: &ClipTimeWarp, b: &ClipTimeWarp) {
    match (*a, *b) {
        (ClipTimeWarp::Linear(sa), ClipTimeWarp::Linear(sb)) => {
            assert_eq!(sa.to_bits(), sb.to_bits());
        }
        (ClipTimeWarp::Curve(ra), ClipTimeWarp::Curve(rb)) => {
            assert_eq!(ra.0.raw(), rb.0.raw());
        }
        _ => panic!("clip time_warp variant mismatch: {a:?} vs {b:?}"),
    }
}

fn assert_clip_bits_eq(a: &Clip, b: &Clip) {
    assert_eq!(a.id.raw(), b.id.raw());
    assert_eq!(a.start, b.start);
    assert_eq!(a.duration, b.duration);
    assert_eq!(a.source_in, b.source_in);
    assert_eq!(a.source_rate, b.source_rate);
    assert_eq!(a.available_range, b.available_range);
    assert_eq!(a.warp_phase_offset, b.warp_phase_offset);
    assert_time_warp_bits_eq(&a.time_warp, &b.time_warp);
    assert_eq!(a.loop_mode, b.loop_mode);
    assert_clip_fades_bits_eq(&a.fades, &b.fades);
    assert_eq!(
        a.link_group.map(|id| id.raw()),
        b.link_group.map(|id| id.raw())
    );
    assert_eq!(a.payload, b.payload);
}

fn assert_crossfade_bits_eq(a: &CrossfadeEdge, b: &CrossfadeEdge) {
    assert_eq!(a.id.raw(), b.id.raw());
    assert_eq!(a.track.raw(), b.track.raw());
    assert_eq!(a.left_clip.raw(), b.left_clip.raw());
    assert_eq!(a.right_clip.raw(), b.right_clip.raw());
    assert_transition_envelope_bits_eq(&a.envelope, &b.envelope);
}

fn assert_marker_eq(a: &Marker, b: &Marker) {
    assert_eq!(a.id.raw(), b.id.raw());
    assert_eq!(a.range, b.range);
    assert_eq!(a.payload, b.payload);
    assert_eq!(a.color_token, b.color_token);
    assert_eq!(a.label, b.label);
}

fn assert_arena_slots_eq<K: Copy + Eq + core::fmt::Debug, T>(a: &ArenaDto<K, T>, b: &ArenaDto<K, T>) {
    assert_eq!(a.live.len(), b.live.len());
    for ((ka, _), (kb, _)) in a.live.iter().zip(&b.live) {
        assert_eq!(ka, kb);
    }
    assert_eq!(a.vacant, b.vacant);
    assert_eq!(a.high_water, b.high_water);
}

fn assert_canonical_doc_eq(a: &TimelineDoc, b: &TimelineDoc) {
    assert_eq!(a.doc_id(), b.doc_id());
    assert_eq!(a.history_head(), b.history_head());
    assert_eq!(a.publish_rev(), b.publish_rev());
    assert_eq!(a.preview_seq(), b.preview_seq());
    assert_eq!(a.layer_order_policy(), b.layer_order_policy());
    assert_eq!(a.layer_stack_direction(), b.layer_stack_direction());
    assert_eq!(a.explicit_layer_order(), b.explicit_layer_order());

    // Timebase: ticks/sec, frame rate, tempo map (bit-exact f64), and time signatures.
    let (ta, tb) = (a.timebase(), b.timebase());
    assert_eq!(ta.ticks_per_second, tb.ticks_per_second);
    assert_eq!(ta.frame_rate, tb.frame_rate);
    assert_eq!(ta.tempo_map.points().len(), tb.tempo_map.points().len());
    for (pa, pb) in ta.tempo_map.points().iter().zip(tb.tempo_map.points()) {
        assert_eq!(pa.beat.to_bits(), pb.beat.to_bits());
        assert_eq!(pa.bpm.to_bits(), pb.bpm.to_bits());
        assert_eq!(pa.curve, pb.curve);
    }
    assert_eq!(ta.time_sig_map.changes(), tb.time_sig_map.changes());

    // Channel groups (IDs including generation, variants, member track lists, EulerOrder & AngleUnit).
    let groups_a: Vec<_> = a.channel_groups().map(|(id, g)| (id.raw(), *g)).collect();
    let groups_b: Vec<_> = b.channel_groups().map(|(id, g)| (id.raw(), *g)).collect();
    assert_eq!(groups_a, groups_b);

    // Full sorted payload metadata table.
    assert_eq!(a.payload_meta().entries(), b.payload_meta().entries());
    assert_eq!(a.root_tracks(), b.root_tracks());

    // Tracks in deterministic slot order with full TrackId (index + generation) and field parity.
    let tracks_a: Vec<_> = a.tracks().collect();
    let tracks_b: Vec<_> = b.tracks().collect();
    assert_eq!(tracks_a.len(), tracks_b.len());
    for ((tid_a, entry_a), (tid_b, entry_b)) in tracks_a.into_iter().zip(tracks_b) {
        assert_eq!(tid_a.raw(), tid_b.raw());
        assert_eq!(entry_a.revision(), entry_b.revision());
        assert_eq!(
            entry_a.parent().map(|id| id.raw()),
            entry_b.parent().map(|id| id.raw())
        );
        assert_eq!(entry_a.children(), entry_b.children());
        assert_eq!(entry_a.properties().name, entry_b.properties().name);
        assert_eq!(entry_a.properties().flags, entry_b.properties().flags);
        assert_eq!(entry_a.properties().unit, entry_b.properties().unit);
        assert_eq!(entry_a.properties().binding, entry_b.properties().binding);

        match (entry_a.kind(), entry_b.kind()) {
            (TrackKind::Group, TrackKind::Group) => {}
            (TrackKind::Curve(ca), TrackKind::Curve(cb)) => {
                assert_eq!(ca.times(), cb.times());
                assert_eq!(ca.dense_to_key(), cb.dense_to_key());
                assert_eq!(ca.key_types(), cb.key_types());
                assert_eq!(ca.default_value().to_bits(), cb.default_value().to_bits());
                assert_eq!(ca.pre_extrapolation, cb.pre_extrapolation);
                assert_eq!(ca.post_extrapolation, cb.post_extrapolation);
                assert_eq!(ca.smooth_mode, cb.smooth_mode);
                assert_eq!(ca.cyclic_handles, cb.cyclic_handles);
                assert_eq!(ca.values().len(), cb.values().len());
                for (va, vb) in ca.values().iter().zip(cb.values()) {
                    assert_eq!(va.to_bits(), vb.to_bits());
                }
                assert_eq!(ca.tangents().len(), cb.tangents().len());
                for (ta, tb) in ca.tangents().iter().zip(cb.tangents()) {
                    assert_tangent_bits_eq(ta, tb);
                }
                for &kid in ca.dense_to_key() {
                    assert_eq!(
                        ca.pre_value_by_key(kid).map(f64::to_bits),
                        cb.pre_value_by_key(kid).map(f64::to_bits)
                    );
                }
                assert_eq!(ca.modifiers().len(), cb.modifiers().len());
                for (ma, mb) in ca.modifiers().iter().zip(cb.modifiers()) {
                    assert_modifier_bits_eq(ma, mb);
                }
            }
            (TrackKind::Quat(qa), TrackKind::Quat(qb)) => {
                assert_eq!(qa.times(), qb.times());
                assert_eq!(qa.dense_to_key(), qb.dense_to_key());
                assert_eq!(qa.key_types(), qb.key_types());
                assert_eq!(qa.interps(), qb.interps());
                assert_quat_slice_bits_eq(qa.quats(), qb.quats());
                assert_quat_slice_bits_eq(qa.in_tangents(), qb.in_tangents());
                assert_quat_slice_bits_eq(qa.out_tangents(), qb.out_tangents());
            }
            (TrackKind::Discrete(da), TrackKind::Discrete(db)) => {
                assert_eq!(da.kind(), db.kind());
                assert_eq!(da.times(), db.times());
                assert_eq!(da.payloads(), db.payloads());
                assert_eq!(da.dense_to_key(), db.dense_to_key());
                assert_eq!(da.key_types(), db.key_types());
            }
            (TrackKind::Clip(ca), TrackKind::Clip(cb)) => {
                assert_eq!(ca.policy(), cb.policy());
                assert_eq!(ca.clips(), cb.clips());
                assert_eq!(ca.max_end(), cb.max_end());
                for &cid in ca.clips() {
                    assert_eq!(a.clip_owner(cid), b.clip_owner(cid));
                    let clip_a = a
                        .clip(cid)
                        .expect("clip track handle must resolve in source doc");
                    let clip_b = b
                        .clip(cid)
                        .expect("round-tripped dsbin must retain every clip");
                    assert_clip_bits_eq(clip_a, clip_b);
                    if let Some(lg_id) = clip_a.link_group {
                        assert_eq!(
                            a.link_group(lg_id).map(|g| g.clips()),
                            b.link_group(lg_id).map(|g| g.clips())
                        );
                    }
                }
            }
            (TrackKind::Marker(ma), TrackKind::Marker(mb)) => {
                assert_eq!(ma.markers(), mb.markers());
                assert_eq!(ma.max_end(), mb.max_end());
                assert_eq!(ma.has_ranges(), mb.has_ranges());
                for &mid in ma.markers() {
                    assert_eq!(a.marker_owner(mid), b.marker_owner(mid));
                    let marker_a = a
                        .marker(mid)
                        .expect("marker track handle must resolve in source doc");
                    let marker_b = b
                        .marker(mid)
                        .expect("round-tripped dsbin must retain every marker");
                    assert_marker_eq(marker_a, marker_b);
                }
            }
            _ => panic!("round-tripped track kind mismatch for {tid_a:?}"),
        }
    }

    // Full DTO arena parity: crossfades/transitions, link groups, vacant & high-water slot marks.
    let dto_a = TimelineDocDto::from(a);
    let dto_b = TimelineDocDto::from(b);
    assert_arena_slots_eq(&dto_a.tracks, &dto_b.tracks);
    assert_arena_slots_eq(&dto_a.clips, &dto_b.clips);
    assert_arena_slots_eq(&dto_a.transitions, &dto_b.transitions);
    assert_arena_slots_eq(&dto_a.markers, &dto_b.markers);
    assert_arena_slots_eq(&dto_a.link_groups, &dto_b.link_groups);
    assert_arena_slots_eq(&dto_a.channel_groups, &dto_b.channel_groups);

    for ((_, track_a), (_, track_b)) in dto_a.tracks.live.iter().zip(&dto_b.tracks.live) {
        match (&track_a.kind, &track_b.kind) {
            (TrackKindDto::Curve(ca), TrackKindDto::Curve(cb)) => {
                assert_eq!(ca.vacant_keys, cb.vacant_keys);
                assert_eq!(ca.key_high_water, cb.key_high_water);
            }
            (TrackKindDto::Quat(qa), TrackKindDto::Quat(qb)) => {
                assert_eq!(qa.vacant_keys, qb.vacant_keys);
                assert_eq!(qa.key_high_water, qb.key_high_water);
            }
            (TrackKindDto::Discrete(da), TrackKindDto::Discrete(db)) => {
                assert_eq!(da.vacant_keys, db.vacant_keys);
                assert_eq!(da.key_high_water, db.key_high_water);
            }
            _ => {}
        }
    }

    for (tid, _) in &dto_a.transitions.live {
        let edge_a = a
            .transition(*tid)
            .expect("live transition handle must resolve in source doc");
        let edge_b = b
            .transition(*tid)
            .expect("round-tripped dsbin must retain every transition");
        assert_crossfade_bits_eq(edge_a, edge_b);
        let pair_a = a
            .crossfade(edge_a.track, edge_a.left_clip, edge_a.right_clip)
            .expect("transition pair index must resolve in source doc");
        let pair_b = b
            .crossfade(edge_b.track, edge_b.left_clip, edge_b.right_clip)
            .expect("transition pair index must resolve in round-tripped doc");
        assert_crossfade_bits_eq(pair_a, pair_b);
    }

    for ((lg_id_a, clips_a), (lg_id_b, clips_b)) in dto_a
        .link_groups
        .live
        .iter()
        .zip(&dto_b.link_groups.live)
    {
        assert_eq!(lg_id_a.raw(), lg_id_b.raw());
        assert_eq!(clips_a, clips_b);
        assert_eq!(
            a.link_group(*lg_id_a).map(|g| g.clips()),
            b.link_group(*lg_id_b).map(|g| g.clips())
        );
    }
}

fn is_v1_compatible_doc(doc: &TimelineDoc, dto: &TimelineDocDto) -> bool {
    if doc.layer_order_policy() != LayerOrderPolicy::LegacySlotOrder
        || doc.layer_stack_direction() != LayerStackDirection::TopDown
    {
        return false;
    }
    if !doc.payload_meta().is_empty() {
        return false;
    }
    for (_, entry) in doc.tracks() {
        match entry.kind() {
            TrackKind::Curve(c) => {
                if !c.key_types().is_empty() {
                    return false;
                }
                for t in c.tangents() {
                    let v1_inferred =
                        if matches!(t.tangent_mode, TangentMode::Aligned | TangentMode::Free) {
                            TangentFlags::WEIGHTED
                        } else {
                            TangentFlags::empty()
                        };
                    if t.flags != v1_inferred {
                        return false;
                    }
                }
            }
            TrackKind::Quat(q) => {
                if !q.key_types().is_empty() {
                    return false;
                }
            }
            TrackKind::Discrete(d) => {
                if d.kind() != DiscreteKind::Opaque || !d.key_types().is_empty() {
                    return false;
                }
            }
            _ => {}
        }
    }
    for (clip_id, _) in &dto.clips.live {
        let Some(clip) = doc.clip(*clip_id) else {
            return false;
        };
        if !clip.has_legacy_fades() {
            return false;
        }
    }
    for (_, edge) in &dto.transitions.live {
        let Some(env) = edge.envelope else {
            return false;
        };
        let (Some(left), Some(right)) = (doc.clip(edge.left_clip), doc.clip(edge.right_clip))
        else {
            return false;
        };
        let (Ok(lr), Ok(rr)) = (left.range(), right.range()) else {
            return false;
        };
        let overlap_start = lr.start().0.max(rr.start().0);
        let overlap_end = lr.end().0.min(rr.end().0);
        let Some(overlap_dur) = overlap_end.checked_sub(overlap_start) else {
            return false;
        };
        if env.legacy_curve().is_none()
            || env.rising_clip != edge.right_clip
            || env.phase.start != Tick::ZERO
            || env.phase.duration != Tick(overlap_dur)
        {
            return false;
        }
    }
    true
}

fn check_bytes(bytes: &[u8], limits: DecodeLimits) {
    let header_ok = inspect_header(bytes).is_ok();
    if let Ok(doc) = decode_doc_with_limits(bytes, limits) {
        assert!(header_ok, "decoded dsbin without valid header");

        // 1. Canonical v2 re-encode + decode round-trip with byte stability & raw bit parity.
        let reencoded = encode_doc(&doc).expect("valid decoded doc must re-encode as dsbin v2");
        let rt_limits = DecodeLimits {
            max_input_bytes: limits.max_input_bytes.max(reencoded.len()),
            ..limits
        };
        let roundtrip = decode_doc_with_limits(&reencoded, rt_limits)
            .expect("re-encoded valid dsbin must decode under compatible limits");
        assert_canonical_doc_eq(&doc, &roundtrip);
        let reencoded_again =
            encode_doc(&roundtrip).expect("round-tripped doc must encode deterministically");
        assert_eq!(reencoded, reencoded_again);

        // 2. Canonical DTO round-trip equivalence.
        let dto = TimelineDocDto::from(&doc);
        let from_dto =
            TimelineDoc::try_from(dto.clone()).expect("canonical DTO of valid doc must restore");
        assert_canonical_doc_eq(&doc, &from_dto);
        assert_eq!(encode_doc(&from_dto).unwrap(), reencoded);

        // 3. Strict v1 downgrade eligibility oracle.
        let v1_eligible = is_v1_compatible_doc(&doc, &dto);
        match encode_doc_v1_compatible(&doc) {
            Ok(v1_bytes) => {
                assert!(
                    v1_eligible,
                    "encode_doc_v1_compatible accepted a doc with v2-only sections"
                );
                let v1_limits = DecodeLimits {
                    max_input_bytes: limits.max_input_bytes.max(v1_bytes.len()),
                    ..limits
                };
                let v1_roundtrip = decode_doc_with_limits(&v1_bytes, v1_limits)
                    .expect("eligible v1 downgrade must decode cleanly");
                assert_canonical_doc_eq(&doc, &v1_roundtrip);
                assert_eq!(encode_doc(&v1_roundtrip).unwrap(), reencoded);
            }
            Err(_) => {
                assert!(
                    !v1_eligible,
                    "encode_doc_v1_compatible rejected a v1-eligible document"
                );
            }
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let limits = DecodeLimits {
        max_input_bytes: 256 * 1024,
        max_tracks: 256,
        max_total_keys: 4_096,
        max_total_clips: 1_024,
        max_total_markers: 1_024,
        max_modifiers_per_track: 16,
        max_string_bytes: 1_024,
        max_peak_memory_bytes: 16 * 1024 * 1024,
        max_validation_work_units: 200_000,
    };

    let Some((&mode, rest)) = data.split_first() else {
        check_bytes(data, limits);
        return;
    };

    if (mode & 1) == 0 {
        // Raw untrusted framing path (magic/version/flags/length/CRC checks).
        check_bytes(rest, limits);
    } else if rest.len() <= limits.max_input_bytes - DSBIN_HEADER_LEN {
        // Validly framed payload path: bypasses CRC-32 so libFuzzer exercises the inner decoder.
        let mut framed = Vec::with_capacity(DSBIN_HEADER_LEN + rest.len());
        framed.extend_from_slice(&DSBIN_MAGIC);
        framed.extend_from_slice(&DSBIN_VERSION.to_le_bytes());
        framed.extend_from_slice(&0_u16.to_le_bytes());
        framed.extend_from_slice(&(rest.len() as u32).to_le_bytes());
        framed.extend_from_slice(&ieee_crc32(rest).to_le_bytes());
        framed.extend_from_slice(rest);
        check_bytes(&framed, limits);
    }
});
