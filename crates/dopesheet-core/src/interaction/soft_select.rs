//! Distance falloff for proportional curve-key moves.

use crate::time::Tick;

/// How an unselected key's influence decays from the nearest selected key to the radius.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FalloffCurve {
    Linear,
    #[default]
    SmoothStep,
    Gaussian,
    Spherical,
    Constant,
}

/// Which hard-selected keys can influence a curve during a drag.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SoftSelectionScope {
    #[default]
    SameTrackOnly,
    /// Uses anchors from the entire curve selection. A visible, editable curve row can
    /// participate through track selection even when it has no hard-selected keys of its own.
    AcrossSelectedTracks,
}

/// View-local proportional editing for curve-key translation. Settings are sampled at Begin.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SoftSelectionConfig {
    pub enabled: bool,
    /// Positive influence radius in canonical ticks. The radius boundary has zero weight.
    pub radius_ticks: i64,
    pub falloff: FalloffCurve,
    pub scope: SoftSelectionScope,
}

impl SoftSelectionConfig {
    pub(super) fn active(self) -> bool {
        self.enabled && self.radius_ticks > 0
    }

    pub(super) fn weight(self, tick: Tick, anchors: &[Tick]) -> f64 {
        let right = anchors.partition_point(|&anchor| anchor < tick);
        let distance = [
            right.checked_sub(1).map(|left| anchors[left]),
            anchors.get(right).copied(),
        ]
        .into_iter()
        .flatten()
        .map(|anchor| tick.abs_diff_u128(anchor))
        .min();
        let radius = u128::try_from(self.radius_ticks).unwrap_or(0);
        let Some(distance) = distance.filter(|&distance| distance < radius) else {
            return 0.0;
        };
        let x = distance as f64 / radius as f64;
        let remaining = (radius - distance) as f64 / radius as f64;
        match self.falloff {
            FalloffCurve::Linear => remaining,
            FalloffCurve::SmoothStep => remaining * remaining * (1.0 + 2.0 * x),
            FalloffCurve::Gaussian => {
                let edge = libm::exp(-4.5);
                edge * libm::expm1(4.5 * remaining * (1.0 + x)) / (1.0 - edge)
            }
            FalloffCurve::Spherical => libm::sqrt(remaining * (1.0 + x)),
            FalloffCurve::Constant => 1.0,
        }
        .min(1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falloffs_use_the_nearest_anchor_and_exact_radius_cutoff() {
        let anchors = [Tick::MIN, Tick(0), Tick(1000)];
        for falloff in [
            FalloffCurve::Linear,
            FalloffCurve::SmoothStep,
            FalloffCurve::Gaussian,
            FalloffCurve::Spherical,
            FalloffCurve::Constant,
        ] {
            let config = SoftSelectionConfig {
                enabled: true,
                radius_ticks: 100,
                falloff,
                ..SoftSelectionConfig::default()
            };
            assert!((config.weight(Tick(1000), &anchors) - 1.0).abs() < 1e-15);
            assert!(config.weight(Tick(950), &anchors) > 0.0);
            assert!(config.weight(Tick(500), &anchors) <= 0.0);
            assert!(config.weight(Tick(100), &anchors) <= 0.0);
            assert!(config.weight(Tick(i64::MIN + 10), &anchors) > 0.0);
            assert!(config.weight(Tick::MAX, &anchors) <= 0.0);
        }
    }
}
