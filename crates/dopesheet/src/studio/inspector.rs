//! Headless Inspector model: `Uniform` / `Mixed` multi-select aggregation, `RulerMode`
//! timecode formatting/parsing, unified blur-commit / Escape-cancel text edit state, and
//! atomic multi-select batch transaction planners.

use alloc::{string::String, vec::Vec};

use crate::curve::{Interpolation, TangentMode};
use crate::error::{CoreError, Result};
use crate::format::{StackLabel, format_ruler_tick};
use crate::id::{ClipId, KeyId, MarkerId, TrackId};
use crate::interaction::{SelectionSet, plan_set_key_tangents};
use crate::model::{ClipFades, FadeEnvelope, TimelineDoc, TrackKind};
use crate::time::ruler::RulerMode;
use crate::time::{SmpteTimecode, Tick, Timebase};
use crate::transaction::{EditDelta, EditOp, EditOutcome};

/// Tri-state field aggregation across a multi-object selection.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FieldValue<T> {
    #[default]
    Empty,
    Uniform(T),
    Mixed,
}

impl<T: PartialEq> FieldValue<T> {
    #[inline]
    pub fn merge(&mut self, value: T) {
        match self {
            Self::Empty => *self = Self::Uniform(value),
            Self::Uniform(existing) if *existing == value => {}
            Self::Uniform(_) | Self::Mixed => *self = Self::Mixed,
        }
    }

    #[inline]
    pub const fn as_uniform(&self) -> Option<&T> {
        match self {
            Self::Uniform(v) => Some(v),
            _ => None,
        }
    }

    #[inline]
    pub const fn is_mixed(&self) -> bool {
        matches!(self, Self::Mixed)
    }
}

/// Aggregated inspector snapshot for one or more selected keys.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct KeyInspectorSnapshot {
    pub count: usize,
    pub editable_count: usize,
    pub curve_key_count: usize,
    pub tick: FieldValue<Tick>,
    pub value: FieldValue<f64>,
    pub interpolation: FieldValue<Interpolation>,
    pub tangent_mode: FieldValue<TangentMode>,
}

/// Aggregated inspector snapshot for one or more selected clips.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ClipInspectorSnapshot {
    pub count: usize,
    pub editable_count: usize,
    pub start: FieldValue<Tick>,
    pub duration: FieldValue<Tick>,
    pub fade_in: FieldValue<Tick>,
    pub fade_out: FieldValue<Tick>,
}

/// Aggregated inspector snapshot for one or more selected markers.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MarkerInspectorSnapshot {
    pub count: usize,
    pub editable_count: usize,
    pub start: FieldValue<Tick>,
    pub duration: FieldValue<Tick>,
}

/// High-level homogeneous or mixed selection classification for the Inspector panel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SelectionInspection {
    Empty,
    Keys(KeyInspectorSnapshot),
    Clips(ClipInspectorSnapshot),
    Markers(MarkerInspectorSnapshot),
    Tracks {
        count: usize,
        editable_count: usize,
    },
    MixedKind {
        keys: usize,
        clips: usize,
        markers: usize,
        tracks: usize,
    },
}

/// Unified blur-commit / Escape-cancel text draft state machine shared by `egui` and `imgui`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TextEditState {
    active_field: Option<u64>,
    draft: String,
    dirty: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextEditOutcome {
    Editing,
    Commit,
    Cancel,
    Idle,
}

impl TextEditState {
    pub const fn new() -> Self {
        Self {
            active_field: None,
            draft: String::new(),
            dirty: false,
        }
    }

    pub const fn active_field(&self) -> Option<u64> {
        self.active_field
    }

    pub const fn is_active(&self) -> bool {
        self.active_field.is_some()
    }

    pub fn draft(&self) -> &str {
        &self.draft
    }

    pub fn draft_mut(&mut self) -> &mut String {
        self.dirty = true;
        &mut self.draft
    }

    /// Begins editing `field_id` with `initial`. If a different field was previously active
    /// and dirty, returns `Some((previous_field_id, previous_draft))` so the caller can flush
    /// the prior edit before starting the new one.
    pub fn begin_or_flush(&mut self, field_id: u64, initial: &str) -> Option<(u64, String)> {
        let flushed = if let Some(prev) = self.active_field
            && prev != field_id
            && self.dirty
        {
            Some((prev, core::mem::take(&mut self.draft)))
        } else {
            None
        };
        self.active_field = Some(field_id);
        self.draft.clear();
        self.draft.push_str(initial);
        self.dirty = false;
        flushed
    }

    pub fn begin(&mut self, field_id: u64, initial: &str) {
        self.active_field = Some(field_id);
        self.draft.clear();
        self.draft.push_str(initial);
        self.dirty = false;
    }

    pub fn cancel(&mut self) -> bool {
        let was_active = self.active_field.take().is_some();
        self.draft.clear();
        self.dirty = false;
        was_active
    }

    /// Evaluates Enter / Escape / focus-loss transitions for `field_id`.
    /// Callers commit `self.draft()` when `TextEditOutcome::Commit` is returned, then call `finish()`.
    pub fn step(
        &mut self,
        field_id: u64,
        has_focus: bool,
        enter_pressed: bool,
        escape_pressed: bool,
    ) -> TextEditOutcome {
        if self.active_field != Some(field_id) {
            return TextEditOutcome::Idle;
        }
        if escape_pressed {
            self.cancel();
            return TextEditOutcome::Cancel;
        }
        if enter_pressed || !has_focus {
            let should_commit = self.dirty;
            self.active_field = None;
            self.dirty = false;
            return if should_commit {
                TextEditOutcome::Commit
            } else {
                TextEditOutcome::Idle
            };
        }
        TextEditOutcome::Editing
    }
}

/// Stateless inspection, timecode conversion, and multi-select batch planning utilities.
#[derive(Debug)]
pub struct InspectorModel;

impl InspectorModel {
    /// Inspects `selection` against `doc`, producing `Uniform`/`Mixed` multi-select summaries.
    pub fn inspect(doc: &TimelineDoc, selection: &SelectionSet) -> SelectionInspection {
        let k = selection.keys.len();
        let c = selection.clips.len();
        let m = selection.markers.len();
        let t = selection.tracks.len();
        let active_kinds =
            usize::from(k > 0) + usize::from(c > 0) + usize::from(m > 0) + usize::from(t > 0);
        if active_kinds == 0 {
            return SelectionInspection::Empty;
        }
        if active_kinds > 1 {
            return SelectionInspection::MixedKind {
                keys: k,
                clips: c,
                markers: m,
                tracks: t,
            };
        }
        if k > 0 {
            return SelectionInspection::Keys(Self::inspect_keys(doc, &selection.keys));
        }
        if c > 0 {
            return SelectionInspection::Clips(Self::inspect_clips(doc, &selection.clips));
        }
        if m > 0 {
            return SelectionInspection::Markers(Self::inspect_markers(doc, &selection.markers));
        }
        let editable_count = selection
            .tracks
            .iter()
            .filter(|&&id| doc.ensure_track_editable(id).is_ok())
            .count();
        SelectionInspection::Tracks {
            count: t,
            editable_count,
        }
    }

    pub fn inspect_keys(doc: &TimelineDoc, keys: &[(TrackId, KeyId)]) -> KeyInspectorSnapshot {
        let mut out = KeyInspectorSnapshot::default();
        for &(track_id, key_id) in keys {
            let Some(entry) = doc.track(track_id) else {
                continue;
            };
            let editable = doc.ensure_track_editable(track_id).is_ok();
            match entry.kind() {
                TrackKind::Curve(curve) => {
                    if let Some(key) = curve.key(key_id) {
                        out.count += 1;
                        out.curve_key_count += 1;
                        if editable {
                            out.editable_count += 1;
                        }
                        out.tick.merge(key.tick);
                        out.value.merge(key.value);
                        out.interpolation.merge(key.tangent.interpolation);
                        out.tangent_mode.merge(key.tangent.tangent_mode);
                    }
                }
                TrackKind::Quat(quat) => {
                    if let Some(idx) = quat.dense_index(key_id) {
                        out.count += 1;
                        if editable {
                            out.editable_count += 1;
                        }
                        out.tick.merge(quat.times()[idx]);
                    }
                }
                TrackKind::Discrete(disc) => {
                    if let Some(idx) = disc.dense_index(key_id) {
                        out.count += 1;
                        if editable {
                            out.editable_count += 1;
                        }
                        out.tick.merge(disc.times()[idx]);
                    }
                }
                _ => {}
            }
        }
        out
    }

    pub fn inspect_clips(doc: &TimelineDoc, clips: &[ClipId]) -> ClipInspectorSnapshot {
        let mut out = ClipInspectorSnapshot::default();
        for &clip_id in clips {
            let Some(clip) = doc.clip(clip_id) else {
                continue;
            };
            out.count += 1;
            if let Some(track) = doc.clip_owner(clip_id)
                && doc.ensure_track_editable(track).is_ok()
            {
                out.editable_count += 1;
            }
            out.start.merge(clip.start);
            out.duration.merge(clip.duration);
            out.fade_in
                .merge(clip.fades.incoming.map_or(Tick::ZERO, |f| f.duration));
            out.fade_out
                .merge(clip.fades.outgoing.map_or(Tick::ZERO, |f| f.duration));
        }
        out
    }

    pub fn inspect_markers(doc: &TimelineDoc, markers: &[MarkerId]) -> MarkerInspectorSnapshot {
        let mut out = MarkerInspectorSnapshot::default();
        for &marker_id in markers {
            let Some(marker) = doc.marker(marker_id) else {
                continue;
            };
            out.count += 1;
            if let Some(track) = doc.marker_owner(marker_id)
                && doc.ensure_track_editable(track).is_ok()
            {
                out.editable_count += 1;
            }
            out.start.merge(marker.range.start());
            out.duration.merge(marker.range.duration());
        }
        out
    }

    /// Formats `tick` according to `mode` without heap allocation.
    pub fn format_tick<const N: usize>(
        timebase: &Timebase,
        mode: RulerMode,
        tick: Tick,
        buf: &mut StackLabel<N>,
    ) {
        format_ruler_tick(timebase, mode, tick, buf);
    }

    /// Parses user-entered text into a `Tick` according to `mode`:
    /// - `Frames`: integer frame index (`"42"`, `"-5"`) or explicit `t1234` tick override
    /// - `Seconds`: floating seconds (`"1.5"`, `"1.5s"`) or `MM:SS.mmm`
    /// - `Smpte`: `HH:MM:SS:FF` / `HH:MM:SS;FF` (falls back to integer frames if no separator)
    /// - `Musical`: `bar.beat` (1-based) or raw integer beat
    pub fn parse_tick(timebase: &Timebase, mode: RulerMode, input: &str) -> Result<Tick> {
        let s = input.trim();
        if s.is_empty() {
            return Err(CoreError::NonFiniteOrOutOfDomain("empty time input"));
        }
        if let Some(raw) = s.strip_prefix('t').or_else(|| s.strip_prefix('T')) {
            let ticks: i64 = raw
                .trim()
                .parse()
                .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid raw tick"))?;
            return Ok(Tick(ticks));
        }
        match mode.resolve_for_timebase(timebase) {
            RulerMode::Frames => {
                let frame: i64 = s
                    .strip_suffix('f')
                    .or_else(|| s.strip_suffix('F'))
                    .unwrap_or(s)
                    .trim()
                    .parse()
                    .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid frame number"))?;
                timebase
                    .frame_rate
                    .frame_to_tick(frame, timebase.ticks_per_second)
            }
            RulerMode::Seconds => {
                let clean = s
                    .strip_suffix('s')
                    .or_else(|| s.strip_suffix('S'))
                    .unwrap_or(s)
                    .trim();
                let secs: f64 = if clean.contains(':') {
                    parse_colon_seconds(clean)?
                } else {
                    if clean.starts_with("--") || clean.starts_with("++") {
                        return Err(CoreError::NonFiniteOrOutOfDomain("invalid seconds"));
                    }
                    clean
                        .parse()
                        .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid seconds"))?
                };
                if !secs.is_finite() {
                    return Err(CoreError::NonFiniteOrOutOfDomain("non-finite seconds"));
                }
                let scaled = libm::round(secs * (timebase.ticks_per_second as f64));
                // i64::MAX as f64 rounds up to 2^63; keep strictly below 2^63 so cast never saturates.
                let min_f = -9_223_372_036_854_775_808.0_f64;
                let max_excl_f = 9_223_372_036_854_775_808.0_f64;
                if !scaled.is_finite() || !(min_f..max_excl_f).contains(&scaled) {
                    return Err(CoreError::ArithmeticOverflow);
                }
                Ok(Tick(scaled as i64))
            }
            RulerMode::Smpte { drop_frame } => {
                if !s.contains(':') && !s.contains(';') {
                    let frame: i64 = s
                        .parse()
                        .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid SMPTE frame"))?;
                    return timebase
                        .frame_rate
                        .frame_to_tick(frame, timebase.ticks_per_second);
                }
                let negative = s.starts_with('-');
                let body = s.strip_prefix('-').unwrap_or(s);
                if body.starts_with('-') || body.starts_with('+') {
                    return Err(CoreError::NonFiniteOrOutOfDomain("invalid SMPTE sign"));
                }
                // Only the final seconds/frames separator may be `;` for drop-frame timecode.
                let mut seps = body.bytes().filter(|&b| b == b':' || b == b';');
                let (Some(s0), Some(s1), Some(s2), None) =
                    (seps.next(), seps.next(), seps.next(), seps.next())
                else {
                    return Err(CoreError::NonFiniteOrOutOfDomain("expected HH:MM:SS:FF"));
                };
                if s0 != b':' || s1 != b':' {
                    return Err(CoreError::NonFiniteOrOutOfDomain(
                        "semicolon only allowed before frames",
                    ));
                }
                let is_df = drop_frame || s2 == b';';
                let parts: Vec<&str> = body.split([':', ';']).collect();
                if parts.len() != 4
                    || parts
                        .iter()
                        .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
                {
                    return Err(CoreError::NonFiniteOrOutOfDomain("expected HH:MM:SS:FF"));
                }
                let hours: u64 = parts[0]
                    .parse()
                    .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid SMPTE hours"))?;
                let minutes: u8 = parts[1]
                    .parse()
                    .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid SMPTE minutes"))?;
                let seconds: u8 = parts[2]
                    .parse()
                    .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid SMPTE seconds"))?;
                let frames: u32 = parts[3]
                    .parse()
                    .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid SMPTE frames"))?;
                let code = SmpteTimecode {
                    negative,
                    hours,
                    minutes,
                    seconds,
                    frames,
                    drop_frame: is_df,
                };
                let frame = timebase.frame_rate.from_smpte(code)?;
                timebase
                    .frame_rate
                    .frame_to_tick(frame, timebase.ticks_per_second)
            }
            RulerMode::Musical => parse_musical_tick(timebase, s),
        }
    }

    /// Plans a single atomic batch delta setting `value` on all editable selected curve keys.
    pub fn plan_set_curve_key_value(
        doc: &TimelineDoc,
        keys: &[(TrackId, KeyId)],
        value: f64,
    ) -> Result<EditOutcome> {
        if !value.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("key value"));
        }
        let mut ops = Vec::new();
        let mut dirty = Vec::new();
        for &(track_id, key_id) in keys {
            if doc.ensure_track_editable(track_id).is_err() {
                continue;
            }
            let Ok(curve) = doc.curve_track(track_id) else {
                continue;
            };
            let Some(mut key) = curve.key(key_id) else {
                continue;
            };
            if key.value.to_bits() == value.to_bits() {
                continue;
            }
            key.value = value;
            ops.push(EditOp::UpdateCurveKey {
                track: track_id,
                id: key_id,
                key,
            });
            if !dirty.contains(&track_id) {
                dirty.push(track_id);
            }
        }
        if ops.is_empty() {
            return Ok(EditOutcome::NoChange);
        }
        let mut delta = EditDelta::new(doc, ops);
        delta.dirty_tracks = dirty;
        Ok(EditOutcome::Changed(delta))
    }

    /// Plans a single atomic batch delta setting `interpolation` and/or `tangent_mode` on all
    /// editable selected curve keys, recalculating automatic handles and neighbors identically
    /// to context-menu actions.
    pub fn plan_set_curve_key_tangent(
        doc: &TimelineDoc,
        keys: &[(TrackId, KeyId)],
        interpolation: Option<Interpolation>,
        tangent_mode: Option<TangentMode>,
    ) -> Result<EditOutcome> {
        let mut editable = Vec::new();
        for &(track_id, key_id) in keys {
            if doc.ensure_track_editable(track_id).is_err() {
                continue;
            }
            if doc
                .curve_track(track_id)
                .is_ok_and(|c| c.key(key_id).is_some())
            {
                editable.push((track_id, key_id));
            }
        }
        if editable.is_empty() {
            return Ok(EditOutcome::NoChange);
        }
        let sel = SelectionSet {
            keys: editable,
            ..SelectionSet::default()
        };
        plan_set_key_tangents(doc, &sel, interpolation, tangent_mode, true)
    }

    /// Plans a single atomic batch delta setting incoming/outgoing fade durations across all
    /// editable selected clips while preserving existing fade phase and curve types.
    pub fn plan_set_clips_fade_durations(
        doc: &TimelineDoc,
        clips: &[ClipId],
        fade_in: Option<Tick>,
        fade_out: Option<Tick>,
    ) -> Result<EditOutcome> {
        let mut ops = Vec::new();
        let mut dirty = Vec::new();
        for &clip_id in clips {
            let Some(track_id) = doc.clip_owner(clip_id) else {
                continue;
            };
            if doc.ensure_track_editable(track_id).is_err() {
                continue;
            }
            let Some(orig) = doc.clip(clip_id) else {
                continue;
            };
            let mut next = orig.clone();
            if let Some(dur) = fade_in {
                next.set_fade_duration(true, dur)?;
            }
            if let Some(dur) = fade_out {
                next.set_fade_duration(false, dur)?;
            }
            let fades: ClipFades = next.fades;
            if fades == orig.fades {
                continue;
            }
            ops.push(EditOp::SetClipFades {
                clip: clip_id,
                fades,
            });
            if !dirty.contains(&track_id) {
                dirty.push(track_id);
            }
        }
        if ops.is_empty() {
            return Ok(EditOutcome::NoChange);
        }
        let mut delta = EditDelta::new(doc, ops);
        delta.dirty_tracks = dirty;
        Ok(EditOutcome::Changed(delta))
    }

    /// Helper to update an explicit fade envelope on one clip if changed.
    pub fn plan_set_clip_fade_envelope(
        doc: &TimelineDoc,
        clip_id: ClipId,
        incoming: bool,
        envelope: Option<FadeEnvelope>,
    ) -> Result<EditOutcome> {
        let track_id = doc
            .clip_owner(clip_id)
            .ok_or(CoreError::InvalidHandle("clip"))?;
        doc.ensure_track_editable(track_id)?;
        let orig = doc.clip(clip_id).ok_or(CoreError::InvalidHandle("clip"))?;
        if let Some(env) = envelope {
            env.validate()?;
        }
        let mut fades = orig.fades;
        if incoming {
            fades.incoming = envelope;
        } else {
            fades.outgoing = envelope;
        }
        if fades == orig.fades {
            return Ok(EditOutcome::NoChange);
        }
        let mut delta = EditDelta::new(
            doc,
            alloc::vec![EditOp::SetClipFades {
                clip: clip_id,
                fades,
            }],
        );
        delta.dirty_tracks.push(track_id);
        Ok(EditOutcome::Changed(delta))
    }
}

fn parse_musical_tick(timebase: &Timebase, s: &str) -> Result<Tick> {
    // Accepts formatter output `bar:beat` and `bar:beat.sub` (960 ticks/beat) as well as `bar.beat`.
    let (bar_str, beat_part) = if let Some((b, rest)) = s.split_once(':') {
        if rest.contains(':') {
            return Err(CoreError::NonFiniteOrOutOfDomain("expected bar:beat[.sub]"));
        }
        (b.trim(), Some(rest.trim()))
    } else if let Some((b, rest)) = s.split_once('.') {
        if rest.contains('.') {
            return Err(CoreError::NonFiniteOrOutOfDomain("expected bar.beat"));
        }
        (b.trim(), Some(rest.trim()))
    } else {
        (s.trim(), None)
    };
    let bar: i64 = bar_str
        .parse()
        .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid bar"))?;
    let bar_offset = if bar >= 1 { bar - 1 } else { bar };
    let changes = timebase.time_sig_map.changes();
    let idx = changes
        .partition_point(|c| c.bar <= bar_offset)
        .saturating_sub(1);
    let sig = &changes[idx];
    let beat_unit_quarters = 4.0 / f64::from(sig.denominator);
    let beat_offset_units = match beat_part {
        None => 0.0,
        Some(rest) => {
            if let Some((whole_b, sub_s)) = rest.split_once('.') {
                if sub_s.contains('.')
                    || whole_b.is_empty()
                    || sub_s.is_empty()
                    || !whole_b.bytes().all(|b| b.is_ascii_digit())
                    || !sub_s.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(CoreError::NonFiniteOrOutOfDomain("invalid musical beat"));
                }
                let whole: u64 = whole_b
                    .parse()
                    .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid beat"))?;
                if whole < 1 {
                    return Err(CoreError::NonFiniteOrOutOfDomain("beat must be >= 1"));
                }
                let frac = if s.contains(':') && sub_s.len() == 3 {
                    // Format output uses 000..959 subdivisions (960 per denominator-note beat).
                    let sub: u64 = sub_s
                        .parse()
                        .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid subdivision"))?;
                    if sub >= 960 {
                        return Err(CoreError::NonFiniteOrOutOfDomain(
                            "subdivision must be < 960",
                        ));
                    }
                    (sub as f64) / 960.0
                } else {
                    let denom = libm::pow(10.0, sub_s.len() as f64);
                    let num: u64 = sub_s
                        .parse()
                        .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid beat fraction"))?;
                    (num as f64) / denom
                };
                ((whole - 1) as f64) + frac
            } else {
                if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(CoreError::NonFiniteOrOutOfDomain("invalid beat"));
                }
                let whole: u64 = rest
                    .parse()
                    .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid beat"))?;
                if whole < 1 {
                    return Err(CoreError::NonFiniteOrOutOfDomain("beat must be >= 1"));
                }
                (whole - 1) as f64
            }
        }
    };
    let beat_in_bar_quarters = beat_offset_units * beat_unit_quarters;
    let total_quarters = timebase
        .time_sig_map
        .bar_beat_to_beat(bar_offset, beat_in_bar_quarters)?;
    let tick_real = timebase.tempo_map.beat_to_tick_real(total_quarters)?;
    tick_real.round_tick().ok_or(CoreError::ArithmeticOverflow)
}

fn parse_colon_seconds(s: &str) -> Result<f64> {
    let negative = s.starts_with('-');
    let body = s.strip_prefix('-').unwrap_or(s);
    if body.starts_with('-') || body.starts_with('+') {
        return Err(CoreError::NonFiniteOrOutOfDomain("invalid time sign"));
    }
    let parts: Vec<&str> = body.split(':').collect();
    let parse_unsigned_int = |p: &str| -> Result<f64> {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return Err(CoreError::NonFiniteOrOutOfDomain("invalid time component"));
        }
        let v: u64 = p
            .parse()
            .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid time component"))?;
        Ok(v as f64)
    };
    let parse_unsigned_secs = |p: &str| -> Result<f64> {
        if p.is_empty() || p.starts_with('-') || p.starts_with('+') {
            return Err(CoreError::NonFiniteOrOutOfDomain("invalid seconds"));
        }
        let v: f64 = p
            .parse()
            .map_err(|_| CoreError::NonFiniteOrOutOfDomain("invalid seconds"))?;
        if !v.is_finite() || v < 0.0 {
            return Err(CoreError::NonFiniteOrOutOfDomain("invalid seconds"));
        }
        Ok(v)
    };
    let total = match parts.len() {
        2 => parse_unsigned_int(parts[0])? * 60.0 + parse_unsigned_secs(parts[1])?,
        3 => {
            parse_unsigned_int(parts[0])? * 3600.0
                + parse_unsigned_int(parts[1])? * 60.0
                + parse_unsigned_secs(parts[2])?
        }
        _ => return Err(CoreError::NonFiniteOrOutOfDomain("invalid time format")),
    };
    if !total.is_finite() {
        return Err(CoreError::NonFiniteOrOutOfDomain("non-finite time"));
    }
    Ok(if negative { -total } else { total })
}
