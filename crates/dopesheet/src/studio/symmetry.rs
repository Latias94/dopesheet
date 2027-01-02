//! Bidirectional Left/Right track-name symmetry and mirrored paste-target resolution (`no_std + alloc`).

use alloc::{string::String, vec::Vec};

use crate::id::TrackId;
use crate::model::{TimelineDoc, TrackKind};

/// Mirrors common DCC Left/Right naming conventions bidirectionally:
/// - Delimited tokens: `.L` <-> `.R`, `.l` <-> `.r`, `_L` <-> `_R`, `_l` <-> `_r`,
///   `-L` <-> `-R`, `-l` <-> `-r`, `L_` <-> `R_`, `l_` <-> `r_`, `L.` <-> `R.`, `l.` <-> `r.`
/// - Word/CamelCase tokens: `Left` <-> `Right`, `left` <-> `right`, `LEFT` <-> `RIGHT`
///
/// Works across hierarchical paths (e.g. `"Arm.L/RotX"` <-> `"Arm.R/RotX"`) and avoids false
/// positives on ordinary words like `"Light"` or `"Rotation"`. Returns `None` if no symmetric
/// L/R marker was recognized.
pub fn mirror_track_name(name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    let bytes = name.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 4);
    let mut i = 0usize;
    let mut changed = false;

    while i < len {
        // 1. Word-bounded or CamelCase-bounded `Left`/`Right` (`left`/`right`, `LEFT`/`RIGHT`).
        if let Some((consumed, replacement)) = match_left_right_word(name, i) {
            out.push_str(replacement);
            i += consumed;
            changed = true;
            continue;
        }

        // 2. Separator-bounded single-letter `L`/`R`/`l`/`r` (e.g. `.L`, `_R`, `L_`, `R.`, `Arm.L/X`).
        if let Some(replacement) = match_delimited_lr_letter(bytes, i) {
            out.push(replacement);
            i += 1;
            changed = true;
            continue;
        }

        // Advance one UTF-8 scalar cleanly.
        let ch = name[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }

    changed.then_some(out)
}

/// Resolves mirrored target [`TrackId`]s for `source_tracks` in `doc` (ready to pass to
/// [`crate::interaction::PasteOptions::target_tracks`]).
///
/// Matching checks both direct track names and full hierarchical group paths (e.g. `"Arm.L/RotX"`
/// -> `"Arm.R/RotX"`), enforces matching [`TrackKind`] families, and falls back to the original
/// `TrackId` when no symmetric counterpart exists.
pub fn resolve_mirror_target_tracks(doc: &TimelineDoc, source_tracks: &[TrackId]) -> Vec<TrackId> {
    let mut targets = Vec::with_capacity(source_tracks.len());
    for &src in source_tracks {
        let Some(src_entry) = doc.track(src) else {
            targets.push(src);
            continue;
        };
        let src_disc = kind_tag(src_entry.kind());
        let src_name = &src_entry.properties().name;
        let src_path = full_track_path(doc, src);

        let mirrored_path = mirror_track_name(&src_path);
        let mirrored_name = mirror_track_name(src_name);

        let mut resolved = None;
        // 1. Prefer exact mirrored full hierarchy path (disambiguates identical leaf names under L/R groups).
        if let Some(ref want_path) = mirrored_path {
            resolved = doc
                .tracks()
                .find(|&(cand, entry)| {
                    cand != src
                        && kind_tag(entry.kind()) == src_disc
                        && full_track_path(doc, cand) == *want_path
                })
                .map(|(cand, _)| cand);
        }
        // 2. Fallback to mirrored leaf track name (preferring sibling under the same parent).
        if resolved.is_none()
            && let Some(ref want_name) = mirrored_name
        {
            let src_parent = src_entry.parent();
            resolved = doc
                .tracks()
                .find(|&(cand, entry)| {
                    cand != src
                        && entry.parent() == src_parent
                        && kind_tag(entry.kind()) == src_disc
                        && entry.properties().name == *want_name
                })
                .or_else(|| {
                    doc.tracks().find(|&(cand, entry)| {
                        cand != src
                            && kind_tag(entry.kind()) == src_disc
                            && entry.properties().name == *want_name
                    })
                })
                .map(|(cand, _)| cand);
        }

        targets.push(resolved.unwrap_or(src));
    }
    targets
}

#[inline]
fn is_separator(b: u8) -> bool {
    matches!(b, b'.' | b'_' | b'-' | b'/' | b':' | b' ')
}

fn match_left_right_word(s: &str, i: usize) -> Option<(usize, &'static str)> {
    let bytes = s.as_bytes();
    let rest = &s[i..];
    let (token_len, replacement, is_upper_first, is_all_upper) = if rest.starts_with("Left") {
        (4, "Right", true, false)
    } else if rest.starts_with("Right") {
        (5, "Left", true, false)
    } else if rest.starts_with("LEFT") {
        (4, "RIGHT", true, true)
    } else if rest.starts_with("RIGHT") {
        (5, "LEFT", true, true)
    } else if rest.starts_with("left") {
        (4, "right", false, false)
    } else if rest.starts_with("right") {
        (5, "left", false, false)
    } else {
        return None;
    };

    let prev_ok = if i == 0 {
        true
    } else {
        let prev = bytes[i - 1];
        is_separator(prev)
            || prev.is_ascii_digit()
            || (is_upper_first && !is_all_upper && prev.is_ascii_lowercase())
    };
    let end = i + token_len;
    let next_ok = if end == bytes.len() {
        true
    } else {
        let next = bytes[end];
        is_separator(next) || (!is_all_upper && next.is_ascii_uppercase()) || next.is_ascii_digit()
    };

    if prev_ok && next_ok {
        Some((token_len, replacement))
    } else {
        None
    }
}

fn match_delimited_lr_letter(bytes: &[u8], i: usize) -> Option<char> {
    let replacement = match bytes[i] {
        b'L' => 'R',
        b'R' => 'L',
        b'l' => 'r',
        b'r' => 'l',
        _ => return None,
    };
    let len = bytes.len();
    let has_prev_sep = i > 0 && is_separator(bytes[i - 1]);
    let has_next_sep = i + 1 < len && is_separator(bytes[i + 1]);
    let at_start = i == 0;
    let at_end = i + 1 == len;

    // Require at least one explicit separator adjacent AND both sides bounded (never mid-word).
    let bounded_left = at_start || has_prev_sep;
    let bounded_right = at_end || has_next_sep;
    if bounded_left && bounded_right && (has_prev_sep || has_next_sep) {
        Some(replacement)
    } else {
        None
    }
}

fn kind_tag(kind: &TrackKind) -> u8 {
    match kind {
        TrackKind::Group => 0,
        TrackKind::Curve(_) => 1,
        TrackKind::Quat(_) => 2,
        TrackKind::Clip(_) => 3,
        TrackKind::Discrete(_) => 4,
        TrackKind::Marker(_) => 5,
    }
}

fn full_track_path(doc: &TimelineDoc, track: TrackId) -> String {
    let mut parts = Vec::new();
    let mut cursor = Some(track);
    let mut guard = 0usize;
    while let Some(id) = cursor {
        if guard > 64 {
            break;
        }
        guard += 1;
        let Some(entry) = doc.track(id) else {
            break;
        };
        parts.push(entry.properties().name.as_str());
        cursor = entry.parent();
    }
    parts.reverse();
    let mut out = String::new();
    for (idx, part) in parts.iter().enumerate() {
        if idx > 0 {
            out.push('/');
        }
        out.push_str(part);
    }
    out
}
