use alloc::vec;
use alloc::vec::Vec;

use crate::error::{CoreError, Result};

/// Inline groups of denominator notes, such as `[2, 2, 3]` for `7/8`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct SmallGrouping {
    groups: [u8; 8],
    len: u8,
}

impl SmallGrouping {
    pub fn try_new(groups: &[u8]) -> Result<Self> {
        if groups.is_empty() || groups.len() > 8 || groups.contains(&0) {
            return Err(CoreError::InvalidMusicalMap("invalid beat grouping"));
        }
        let mut storage = [0; 8];
        storage[..groups.len()].copy_from_slice(groups);
        Ok(Self {
            groups: storage,
            len: groups.len() as u8,
        })
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.groups[..usize::from(self.len)]
    }
}

/// Meter change at a zero-based bar index.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TimeSigChange {
    pub bar: i64,
    pub numerator: u16,
    pub denominator: u16,
    #[cfg_attr(feature = "serde", serde(default))]
    pub beat_grouping: Option<SmallGrouping>,
}

impl TimeSigChange {
    fn validate(&self) -> Result<()> {
        if self.numerator == 0 || self.denominator == 0 {
            return Err(CoreError::InvalidMusicalMap("invalid time signature"));
        }
        if let Some(grouping) = self.beat_grouping {
            let total = grouping
                .as_slice()
                .iter()
                .map(|&value| u16::from(value))
                .sum::<u16>();
            if total != self.numerator {
                return Err(CoreError::InvalidMusicalMap(
                    "beat grouping does not match meter",
                ));
            }
        }
        Ok(())
    }

    /// Exact bar length as a ratio of quarter-note beats.
    pub const fn bar_length_ratio(&self) -> (u32, u16) {
        (self.numerator as u32 * 4, self.denominator)
    }

    pub(super) fn bar_length(&self) -> f64 {
        let (numerator, denominator) = self.bar_length_ratio();
        f64::from(numerator) / f64::from(denominator)
    }

    fn beat_span(&self, bars: i128) -> BeatFraction {
        let (numerator, denominator) = self.bar_length_ratio();
        BeatFraction::new(bars * i128::from(numerator), i128::from(denominator))
    }
}

/// Ordered meter map with exact rational beat prefixes and bar zero at beat zero.
/// The earliest meter extends backward to earlier bars. An empty map defaults to `4/4`.
#[derive(Clone, PartialEq, Eq, Debug)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "TimeSigMapDto")
)]
pub struct TimeSigMap {
    changes: Vec<TimeSigChange>,
    #[cfg_attr(feature = "serde", serde(skip))]
    start_beats: Vec<BeatFraction>,
}

impl Default for TimeSigMap {
    fn default() -> Self {
        Self {
            changes: vec![TimeSigChange {
                bar: 0,
                numerator: 4,
                denominator: 4,
                beat_grouping: None,
            }],
            start_beats: vec![BeatFraction::ZERO],
        }
    }
}

impl TimeSigMap {
    /// Validates ascending bar anchors and compiles reduced rational beat prefixes.
    /// A prefix outside the wide rational representation returns `ArithmeticOverflow`.
    pub fn try_new(changes: Vec<TimeSigChange>) -> Result<Self> {
        if changes.is_empty() {
            return Ok(Self::default());
        }
        for change in &changes {
            change.validate()?;
        }
        if changes.windows(2).any(|pair| pair[0].bar >= pair[1].bar) {
            return Err(CoreError::InvalidMusicalMap(
                "unsorted time signature changes",
            ));
        }

        let anchor = changes
            .partition_point(|change| change.bar <= 0)
            .saturating_sub(1);
        let count = changes.len();
        let mut start_beats = vec![BeatFraction::ZERO; count];
        start_beats[anchor] = changes[anchor].beat_span(i128::from(changes[anchor].bar));
        for i in anchor + 1..count {
            let bars = i128::from(changes[i].bar) - i128::from(changes[i - 1].bar);
            start_beats[i] = start_beats[i - 1].checked_add(changes[i - 1].beat_span(bars))?;
        }
        for i in (0..anchor).rev() {
            let bars = i128::from(changes[i].bar) - i128::from(changes[i + 1].bar);
            start_beats[i] = start_beats[i + 1].checked_add(changes[i].beat_span(bars))?;
        }
        Ok(Self {
            changes,
            start_beats,
        })
    }

    pub fn changes(&self) -> &[TimeSigChange] {
        &self.changes
    }

    /// Splits a quarter-note position into a signed bar and a zero-based quarter-note offset.
    pub fn beat_to_bar_beat(&self, beat: f64) -> Result<(i64, f64)> {
        const MAX_BEAT: f64 = -(i64::MIN as f64) * (u16::MAX as f64 * 4.0);
        if !beat.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("meter beat"));
        }
        if beat.abs() > MAX_BEAT {
            return Err(CoreError::ArithmeticOverflow);
        }
        if beat == 0.0 {
            return Ok((0, 0.0));
        }
        let index = self.index_at_beat(beat);
        let change = &self.changes[index];
        let start = self.start_beats[index];
        let (length_numerator, length_denominator) = change.bar_length_ratio();
        let length_numerator = i128::from(length_numerator);
        let length_denominator = i128::from(length_denominator);

        // Divide the whole-beat component in wide integers. Only the sub-beat
        // remainder needs floating-point arithmetic, even when bars exceed 2^53.
        let whole = beat as i128;
        let fraction = beat - whole as f64;
        let (start_whole, start_fraction) = start.split();
        let scaled = whole
            .checked_sub(start_whole)
            .and_then(|value| value.checked_mul(length_denominator))
            .ok_or(CoreError::ArithmeticOverflow)?;
        let bars = scaled.div_euclid(length_numerator);
        let remainder = scaled.rem_euclid(length_numerator);
        let local = libm::fma(
            fraction - start_fraction,
            length_denominator as f64,
            remainder as f64,
        );
        let adjusted = libm::floor(local / length_numerator as f64);
        let adjustment = if local < 0.0 && adjusted == 0.0 {
            -1
        } else {
            adjusted as i128
        };
        let bar = bars
            .checked_add(adjustment + i128::from(change.bar))
            .and_then(|value| i64::try_from(value).ok())
            .ok_or(CoreError::ArithmeticOverflow)?;
        let phase =
            (local - adjustment as f64 * length_numerator as f64) / length_denominator as f64;
        let length = change.bar_length();
        let ulp = beat.abs().next_up() - beat.abs();
        // A non-dyadic boundary returned as f64 can round into the preceding bar.
        // Treat the rounded boundary as canonical when adjacent bars are distinguishable.
        if ulp < length * 0.5 {
            let boundary_matches = |bar| {
                self.beat_at_bar(index, bar)
                    .is_ok_and(|start| start.to_f64().to_bits() == beat.to_bits())
            };
            if phase <= ulp && boundary_matches(bar) {
                return Ok((bar, 0.0));
            }
            if length - phase <= ulp
                && let Some(next) = bar.checked_add(1).filter(|&next| boundary_matches(next))
            {
                return Ok((next, 0.0));
            }
        }
        Ok((bar, phase.clamp(0.0, length.next_down())))
    }

    /// Joins a bar and its zero-based quarter-note offset, which must be inside that bar.
    pub fn bar_beat_to_beat(&self, bar: i64, beat_in_bar: f64) -> Result<f64> {
        let index = self
            .changes
            .partition_point(|change| change.bar <= bar)
            .saturating_sub(1);
        let change = &self.changes[index];
        if !(0.0..change.bar_length()).contains(&beat_in_bar) {
            return Err(CoreError::NonFiniteOrOutOfDomain("beat outside bar"));
        }
        Ok(self
            .beat_at_bar(index, bar)?
            .to_f64_with_offset(beat_in_bar))
    }

    fn beat_at_bar(&self, index: usize, bar: i64) -> Result<BeatFraction> {
        let change = &self.changes[index];
        let bars = i128::from(bar) - i128::from(change.bar);
        self.start_beats[index].checked_add(change.beat_span(bars))
    }

    pub(super) fn index_at_beat(&self, beat: f64) -> usize {
        self.start_beats
            .partition_point(|start| start.to_f64() <= beat)
            .saturating_sub(1)
    }

    #[cfg(feature = "edit")]
    pub(super) fn start_beat(&self, index: usize) -> Option<f64> {
        self.start_beats.get(index).map(|start| start.to_f64())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct BeatFraction {
    numerator: i128,
    denominator: i128,
}

impl BeatFraction {
    const ZERO: Self = Self {
        numerator: 0,
        denominator: 1,
    };

    fn new(numerator: i128, denominator: i128) -> Self {
        let divisor = super::gcd(numerator.unsigned_abs(), denominator as u128) as i128;
        Self {
            numerator: numerator / divisor,
            denominator: denominator / divisor,
        }
    }

    fn checked_add(self, rhs: Self) -> Result<Self> {
        let common = super::gcd(self.denominator as u128, rhs.denominator as u128) as i128;
        let left_scale = rhs.denominator / common;
        let right_scale = self.denominator / common;
        let numerator = self
            .numerator
            .checked_mul(left_scale)
            .and_then(|left| left.checked_add(rhs.numerator.checked_mul(right_scale)?))
            .ok_or(CoreError::ArithmeticOverflow)?;
        let denominator = self
            .denominator
            .checked_mul(left_scale)
            .ok_or(CoreError::ArithmeticOverflow)?;
        Ok(Self::new(numerator, denominator))
    }

    fn split(self) -> (i128, f64) {
        let whole = self.numerator / self.denominator;
        let fraction = (self.numerator % self.denominator) as f64 / self.denominator as f64;
        (whole, fraction)
    }

    fn to_f64(self) -> f64 {
        self.to_f64_with_offset(0.0)
    }

    fn to_f64_with_offset(self, offset: f64) -> f64 {
        let (whole, fraction) = self.split();
        let rounded = whole as f64;
        let error = (whole - rounded as i128) as f64;
        rounded + (error + fraction + offset)
    }
}

#[cfg(feature = "serde")]
mod persistence {
    use super::{SmallGrouping, TimeSigChange, TimeSigMap};
    use crate::error::{CoreError, Result};
    use alloc::vec::Vec;
    use core::fmt;
    use serde::de::{Error, SeqAccess, Visitor};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    impl Serialize for SmallGrouping {
        fn serialize<S: Serializer>(&self, serializer: S) -> core::result::Result<S::Ok, S::Error> {
            self.as_slice().serialize(serializer)
        }
    }

    impl<'de> Deserialize<'de> for SmallGrouping {
        fn deserialize<D: Deserializer<'de>>(
            deserializer: D,
        ) -> core::result::Result<Self, D::Error> {
            struct GroupingVisitor;

            impl<'de> Visitor<'de> for GroupingVisitor {
                type Value = SmallGrouping;

                fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                    formatter.write_str("one to eight positive beat group sizes")
                }

                fn visit_seq<A: SeqAccess<'de>>(
                    self,
                    mut seq: A,
                ) -> core::result::Result<Self::Value, A::Error> {
                    let mut groups = [0; 8];
                    let mut len = 0;
                    while let Some(group) = seq.next_element::<u8>()? {
                        let slot = groups
                            .get_mut(len)
                            .ok_or_else(|| A::Error::invalid_length(len + 1, &self))?;
                        *slot = group;
                        len += 1;
                    }
                    SmallGrouping::try_new(&groups[..len]).map_err(A::Error::custom)
                }
            }

            deserializer.deserialize_seq(GroupingVisitor)
        }
    }

    #[derive(Deserialize)]
    pub(super) struct TimeSigMapDto {
        changes: Vec<TimeSigChange>,
    }

    impl TryFrom<TimeSigMapDto> for TimeSigMap {
        type Error = CoreError;

        fn try_from(dto: TimeSigMapDto) -> Result<Self> {
            Self::try_new(dto.changes)
        }
    }
}

#[cfg(feature = "serde")]
use persistence::TimeSigMapDto;
