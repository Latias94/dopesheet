#![no_main]

use dopesheet::binary::{
    DSBIN_HEADER_LEN, DSBIN_MAGIC, DSBIN_VERSION, DecodeLimits, decode_doc_with_limits, encode_doc,
    inspect_header,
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

fn check_bytes(bytes: &[u8], limits: DecodeLimits) {
    let header_ok = inspect_header(bytes).is_ok();
    if let Ok(doc) = decode_doc_with_limits(bytes, limits) {
        assert!(header_ok, "decoded dsbin without valid header");
        if let Ok(reencoded) = encode_doc(&doc) {
            let roundtrip = decode_doc_with_limits(&reencoded, limits)
                .expect("re-encoded valid dsbin must decode under identical limits");
            assert_eq!(doc.doc_id(), roundtrip.doc_id());
            assert_eq!(doc.tracks().count(), roundtrip.tracks().count());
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
