use alloc::{string::String, vec::Vec};

use super::{GltfError, Result, invalid, within_limit};

const OCTET_STREAM: &str = "data:application/octet-stream;base64,";
const GLTF_BUFFER: &str = "data:application/gltf-buffer;base64,";
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(super) fn decode(uri: &str, path: &str, declared: usize, remaining: usize) -> Result<Vec<u8>> {
    let encoded = uri
        .strip_prefix(OCTET_STREAM)
        .or_else(|| uri.strip_prefix(GLTF_BUFFER))
        .ok_or_else(|| invalid(path, "unsupported buffer data URI"))?
        .as_bytes();
    let (chunks, remainder) = encoded.as_chunks::<4>();
    if !remainder.is_empty() {
        return Err(invalid(path, "truncated base64 buffer"));
    }
    let padding = if encoded.ends_with(b"==") {
        2
    } else {
        usize::from(encoded.ends_with(b"="))
    };
    let size = within_limit(
        chunks
            .len()
            .checked_mul(3)
            .and_then(|bytes| bytes.checked_sub(padding)),
        remaining,
        "buffer bytes",
    )?;
    if size < declared {
        return Err(invalid(path, "base64 buffer is shorter than byteLength"));
    }
    let malformed = || invalid(path, "invalid base64 alphabet or padding");
    let mut decoded = Vec::new();
    decoded
        .try_reserve_exact(size)
        .map_err(|_| GltfError::AllocationFailed)?;
    let mut chunks = chunks.iter();
    let tail = chunks.next_back();
    for &chunk in chunks {
        let [a, b, c, d] = sextets(chunk).ok_or_else(malformed)?;
        decoded.extend_from_slice(&[a << 2 | b >> 4, b << 4 | c >> 2, c << 6 | d]);
    }
    if let Some(chunk) = tail {
        let c = if padding == 2 { b'A' } else { chunk[2] };
        let d = if padding == 0 { chunk[3] } else { b'A' };
        let [a, b, c, d] = sextets([chunk[0], chunk[1], c, d]).ok_or_else(malformed)?;
        if (padding == 2 && b & 15 != 0) || (padding == 1 && c & 3 != 0) {
            return Err(malformed());
        }
        let bytes = [a << 2 | b >> 4, b << 4 | c >> 2, c << 6 | d];
        decoded.extend_from_slice(&bytes[..3 - padding]);
    }
    Ok(decoded)
}

fn sextets([a, b, c, d]: [u8; 4]) -> Option<[u8; 4]> {
    Some([sextet(a)?, sextet(b)?, sextet(c)?, sextet(d)?])
}

fn sextet(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub(super) fn encode(bytes: &[u8]) -> Result<String> {
    let capacity = bytes
        .len()
        .div_ceil(3)
        .checked_mul(4)
        .and_then(|len| len.checked_add(OCTET_STREAM.len()))
        .ok_or(GltfError::AllocationFailed)?;
    let mut uri = String::new();
    uri.try_reserve_exact(capacity)
        .map_err(|_| GltfError::AllocationFailed)?;
    uri.push_str(OCTET_STREAM);
    let (chunks, remainder) = bytes.as_chunks::<3>();
    let digit = |n: u8| char::from(ALPHABET[usize::from(n)]);
    for &[a, b, c] in chunks {
        uri.push(digit(a >> 2));
        uri.push(digit((a & 3) << 4 | b >> 4));
        uri.push(digit((b & 15) << 2 | c >> 6));
        uri.push(digit(c & 63));
    }
    match remainder {
        [a] => {
            uri.push(digit(a >> 2));
            uri.push(digit((a & 3) << 4));
            uri.push_str("==");
        }
        [a, b] => {
            uri.push(digit(a >> 2));
            uri.push(digit((a & 3) << 4 | b >> 4));
            uri.push(digit((b & 15) << 2));
            uri.push('=');
        }
        _ => {}
    }
    Ok(uri)
}
