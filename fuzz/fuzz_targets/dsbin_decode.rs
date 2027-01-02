#![no_main]

use dopesheet::Tick;
use dopesheet::binary::{
    DSBIN_HEADER_LEN, DSBIN_MAGIC, DSBIN_VERSION, DecodeLimits, decode_doc_with_limits, encode_doc,
    encode_doc_v1_compatible, inspect_header,
};
use dopesheet::curve::{KeyTangent, TangentFlags, TangentMode};
use dopesheet::model::dto::TimelineDocDto;
use dopesheet::model::{
    DiscreteKind, LayerOrderPolicy, LayerStackDirection, TimelineDoc, TrackKind,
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

fn assert_docs_canonical_eq(a: &TimelineDoc, b: &TimelineDoc) {
    assert_eq!(a.doc_id(), b.doc_id());
    assert_eq!(a.history_head(), b.history_head());
    assert_eq!(a.publish_rev(), b.publish_rev());
    assert_eq!(a.preview_seq(), b.preview_seq());
    assert_eq!(a.layer_order_policy(), b.layer_order_policy());
    assert_eq!(a.layer_stack_direction(), b.layer_stack_direction());
    assert_eq!(a.explicit_layer_order(), b.explicit_layer_order());
    assert_eq!(a.payload_meta().entries(), b.payload_meta().entries());
    assert_eq!(a.root_tracks(), b.root_tracks());
    assert_eq!(a.tracks().count(), b.tracks().count());

    for (tid, entry_a) in a.tracks() {
        let entry_b = b
            .track(tid)
            .expect("round-tripped dsbin must retain every track ID");
        assert_eq!(entry_a.properties().name, entry_b.properties().name);
        assert_eq!(entry_a.properties().flags, entry_b.properties().flags);
        assert_eq!(entry_a.properties().unit, entry_b.properties().unit);
        assert_eq!(entry_a.properties().binding, entry_b.properties().binding);
        assert_eq!(entry_a.parent(), entry_b.parent());
        assert_eq!(entry_a.children(), entry_b.children());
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
                assert_eq!(ca.clips(), cb.clips());
            }
            (TrackKind::Marker(ma), TrackKind::Marker(mb)) => {
                assert_eq!(ma.markers(), mb.markers());
            }
            _ => panic!("round-tripped track kind mismatch for {tid:?}"),
        }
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
        assert_docs_canonical_eq(&doc, &roundtrip);
        let reencoded_again =
            encode_doc(&roundtrip).expect("round-tripped doc must encode deterministically");
        assert_eq!(reencoded, reencoded_again);

        // 2. Canonical DTO round-trip equivalence.
        let dto = TimelineDocDto::from(&doc);
        let from_dto =
            TimelineDoc::try_from(dto.clone()).expect("canonical DTO of valid doc must restore");
        assert_docs_canonical_eq(&doc, &from_dto);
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
                assert_docs_canonical_eq(&doc, &v1_roundtrip);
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
