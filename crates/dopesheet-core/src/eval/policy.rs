//! Mixer policy shared by scalar, rotation and packed channel plans.

use super::BatchTracks;
use crate::TrackId;
use crate::model::{TimelineDoc, TrackFlags, TrackKind};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MuteBehavior {
    Ignore,
    SelfOnly,
    SelfAndAncestors,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LockEvalBehavior {
    EditOnly,
    AncestorsOnly,
    SelfAndAncestors,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SoloScope {
    Ignore,
    /// Only writers in this plan participate.
    Request,
    /// Include solo tracks outside the plan, with implicit unit gain.
    Document,
    /// Include the host's reduction of other plans in the same sequence.
    Sequence,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SoloInheritance {
    SelfOnly,
    SelfAndAncestors,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SoloActivation {
    /// A flag activates solo even on a muted or zero-weight writer.
    Flagged,
    /// A writer must pass the filters and have nonzero effective weight.
    Effective,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ZeroWeightEventPolicy {
    Trigger,
    SkipZeroGain,
}

/// Mixer filters are compiled for the publication. Only gains and effective
/// solo selection can change at playback time. Plans and batches default to playback.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EvalPolicy {
    pub mute: MuteBehavior,
    pub lock: LockEvalBehavior,
    pub solo_scope: SoloScope,
    pub solo_inheritance: SoloInheritance,
    pub solo_activation: SoloActivation,
    pub zero_weight_events: ZeroWeightEventPolicy,
}

impl Default for EvalPolicy {
    fn default() -> Self {
        Self::playback()
    }
}

impl EvalPolicy {
    pub const fn playback() -> Self {
        Self {
            mute: MuteBehavior::SelfAndAncestors,
            lock: LockEvalBehavior::EditOnly,
            solo_scope: SoloScope::Request,
            solo_inheritance: SoloInheritance::SelfAndAncestors,
            solo_activation: SoloActivation::Effective,
            zero_weight_events: ZeroWeightEventPolicy::Trigger,
        }
    }

    /// Reads sources without mute, lock or solo filtering, for baking and export.
    pub const fn raw() -> Self {
        Self {
            mute: MuteBehavior::Ignore,
            solo_scope: SoloScope::Ignore,
            ..Self::playback()
        }
    }

    fn blocked(self, flags: TrackFlags, ancestor: bool) -> bool {
        let mute = match self.mute {
            MuteBehavior::Ignore => false,
            MuteBehavior::SelfOnly => !ancestor,
            MuteBehavior::SelfAndAncestors => true,
        };
        let lock = match self.lock {
            LockEvalBehavior::EditOnly => false,
            LockEvalBehavior::AncestorsOnly => ancestor,
            LockEvalBehavior::SelfAndAncestors => true,
        };
        (mute && flags.contains(TrackFlags::MUTE)) || (lock && flags.contains(TrackFlags::LOCKED))
    }

    pub(super) fn eligibility(self, doc: &TimelineDoc, track: TrackId) -> Eligibility {
        let flags = doc
            .track(track)
            .expect("validated track")
            .properties()
            .flags;
        let mut result = Eligibility {
            blocked: self.blocked(flags, false),
            solo_eligible: self.solo_scope != SoloScope::Ignore && flags.contains(TrackFlags::SOLO),
        };
        let inherit = self.solo_scope != SoloScope::Ignore
            && self.solo_inheritance == SoloInheritance::SelfAndAncestors;
        if inherit
            || self.mute == MuteBehavior::SelfAndAncestors
            || self.lock != LockEvalBehavior::EditOnly
        {
            for parent in doc.ancestors_of(track) {
                let flags = doc
                    .track(parent)
                    .expect("valid ancestor")
                    .properties()
                    .flags;
                result.blocked |= self.blocked(flags, true);
                result.solo_eligible |= inherit && flags.contains(TrackFlags::SOLO);
            }
        }
        result
    }

    /// True when `track` is a non-group writer track that satisfies this policy's
    /// effective solo criteria (solo-eligible and not blocked by mute/lock filters).
    /// Matches [`TimelineDoc::has_effective_solo`] under `EvalPolicy::playback()`.
    pub(super) fn is_effective_solo_writer(self, doc: &TimelineDoc, track: TrackId) -> bool {
        let Some(entry) = doc.track(track) else {
            return false;
        };
        if matches!(entry.kind(), TrackKind::Group) {
            return false;
        }
        let eligibility = self.eligibility(doc, track);
        eligibility.solo_eligible && !eligibility.blocked
    }

    /// Flagged activation and external document writers are time-independent.
    /// For effective document solo, represented tracks use their actual request gains.
    pub(super) fn static_solo(
        self,
        doc: &TimelineDoc,
        mut tracks: impl Iterator<Item = TrackId>,
        covered: &mut BatchTracks,
    ) -> bool {
        covered.begin(doc);
        if self.solo_scope == SoloScope::Ignore || !doc.has_solo_track() {
            return false;
        }
        if self.solo_activation == SoloActivation::Flagged {
            return self.solo_scope == SoloScope::Document
                || tracks.any(|track| self.eligibility(doc, track).solo_eligible);
        }
        if self.solo_scope != SoloScope::Document {
            return false;
        }
        for track in tracks {
            covered.intern(track);
        }
        doc.tracks()
            .any(|(id, _)| !covered.contains(id) && self.is_effective_solo_writer(doc, id))
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Eligibility {
    pub blocked: bool,
    pub solo_eligible: bool,
}

impl Eligibility {
    pub fn contributes(self, solo: bool) -> bool {
        !self.blocked && (!solo || self.solo_eligible)
    }
}
