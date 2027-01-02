//! Shared 2D timeline viewport transform and read-only session overlay types
//! bridging `interaction` and `view` without circular coupling.

use crate::error::{CoreError, Result};
use crate::id::{ClipId, KeyId, MarkerId, TrackId};
use crate::interaction::SelectionSet;
use crate::model::Clip;
use crate::time::ruler::RulerMode;
use crate::time::{FLICKS_PER_SECOND, Tick, TickRange, TickReal};

use super::{ExpandedRowIndex, FilterWorkspace, TrackFilter, rows};
use crate::interaction::VisibilityQuery;
use crate::model::{TimelineDoc, TopologyIndex};
use core::cell::RefCell;

/// Active visual editing layout for a timeline view.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
#[non_exhaustive]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ViewMode {
    /// Discrete keyframe diamonds, collapsed summaries, clips, and markers.
    #[default]
    DopeSheet,
    /// Continuous F-Curve editor with tangent handles and M4 envelopes.
    GraphEditor { y_mode: YAxisMode },
    /// Synchronized split view (`split_ratio` in `[0.1, 0.9]` is fraction allocated to `DopeSheet`).
    Split { split_ratio: f32, y_mode: YAxisMode },
}

/// Vertical axis scaling mode in `GraphEditor` / `Split` views.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[non_exhaustive]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum YAxisMode {
    /// Raw channel values shared on one axis (`value_min..value_max`).
    #[default]
    Raw,
    /// Every visible curve normalized into `[-1.0, 1.0]` over its visible/locked extremum.
    Normalized,
    /// Tracks sharing a [`crate::model::UnitTag`] share an axis; heterogeneous units auto-normalize.
    GroupedByUnit,
}

/// Logical pixel heights for the six outliner row kinds, each at least one pixel.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TrackKindHeights {
    pub group: f32,
    pub curve: f32,
    pub quat: f32,
    pub discrete: f32,
    pub clip: f32,
    pub marker: f32,
}
impl TrackKindHeights {
    pub const fn uniform(height: f32) -> Self {
        Self {
            group: height,
            curve: height,
            quat: height,
            discrete: height,
            clip: height,
            marker: height,
        }
    }
    fn valid(self) -> bool {
        [
            self.group,
            self.curve,
            self.quat,
            self.discrete,
            self.clip,
            self.marker,
        ]
        .into_iter()
        .all(|h| h.is_finite() && h >= 1.0)
    }
    pub fn scaled(self, factor: f32) -> Result<Self> {
        let next = Self {
            group: self.group * factor,
            curve: self.curve * factor,
            quat: self.quat * factor,
            discrete: self.discrete * factor,
            clip: self.clip * factor,
            marker: self.marker * factor,
        };
        if factor <= 0.0 || !next.valid() {
            return Err(CoreError::NonFiniteOrOutOfDomain("TrackKindHeights"));
        }
        Ok(next)
    }
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RowHeightPolicy {
    #[default]
    Uniform,
    ByKind(TrackKindHeights),
}
/// Layout geometry parameters supplied by the UI adapter.
#[derive(Clone, Copy, PartialEq, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RowLayoutConfig {
    pub height_policy: RowHeightPolicy,
    pub row_height_px: f32,
    pub ruler_height_px: f32,
    pub header_width_px: f32,
}

impl Default for RowLayoutConfig {
    fn default() -> Self {
        Self {
            height_policy: RowHeightPolicy::Uniform,
            row_height_px: 24.0,
            ruler_height_px: 28.0,
            header_width_px: 220.0,
        }
    }
}

impl RowLayoutConfig {
    /// Vertical extent (`[0.0, loop_bar_height_px)`) at the top of the ruler reserved
    /// for interactive loop range drag handles and body, keeping the lower two-thirds of
    /// the ruler unobstructed for playhead scrubbing.
    #[inline]
    pub fn loop_bar_height_px(self) -> f32 {
        if !self.ruler_height_px.is_finite() || self.ruler_height_px <= 0.0 {
            0.0
        } else {
            (self.ruler_height_px / 3.0)
                .clamp(4.0, 9.0)
                .min(self.ruler_height_px * 0.5)
        }
    }

    /// Optional ruler section ribbon height immediately below the loop bar when one or more
    /// [`crate::model::TrackFlags::RULER_PINNED`] marker tracks are visible.
    #[inline]
    pub fn section_bar_height_px(self, has_pinned_markers: bool) -> f32 {
        if !has_pinned_markers || !self.ruler_height_px.is_finite() || self.ruler_height_px < 18.0 {
            0.0
        } else {
            let remaining = (self.ruler_height_px - self.loop_bar_height_px()).max(0.0);
            (remaining * 0.35).clamp(5.0, 9.0).min(remaining * 0.45)
        }
    }
}

impl RowLayoutConfig {
    pub fn height_for_kind(&self, kind: super::VisibleTrackKind) -> f32 {
        use super::VisibleTrackKind as Kind;
        let RowHeightPolicy::ByKind(h) = self.height_policy else {
            return self.row_height_px;
        };
        match kind {
            Kind::Group => h.group,
            Kind::Curve => h.curve,
            Kind::Quat => h.quat,
            Kind::Discrete => h.discrete,
            Kind::Clip => h.clip,
            Kind::Marker => h.marker,
        }
    }
    /// Scales layout dimensions uniformly by a positive finite factor (e.g. `2.0` for 2x text).
    pub fn scaled(self, factor: f32) -> Result<Self> {
        if !factor.is_finite() || factor <= 0.0 {
            return Err(CoreError::NonFiniteOrOutOfDomain("RowLayoutConfig::scaled"));
        }
        let next = Self {
            height_policy: match self.height_policy {
                RowHeightPolicy::Uniform => RowHeightPolicy::Uniform,
                RowHeightPolicy::ByKind(h) => RowHeightPolicy::ByKind(h.scaled(factor)?),
            },
            row_height_px: self.row_height_px * factor,
            ruler_height_px: self.ruler_height_px * factor,
            header_width_px: self.header_width_px * factor,
        };
        if !next.row_height_px.is_finite()
            || next.row_height_px < 1.0
            || !next.ruler_height_px.is_finite()
            || next.ruler_height_px < 0.0
            || !next.header_width_px.is_finite()
            || next.header_width_px < 0.0
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("RowLayoutConfig::scaled"));
        }
        Ok(next)
    }
}

/// Validated horizontal time-to-pixel transform sharing the exact quantized Q64.64 span
/// across projection, ruler solving, hit-testing, and gestures.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimeAxis {
    pub min: TickReal,
    pub max: TickReal,
    pub width_px: f64,
    pub px_per_tick: f64,
    pub ticks_per_px: f64,
}

impl TimeAxis {
    pub fn new(viewport: &Viewport2D) -> Result<Self> {
        let min = viewport.time_min;
        let max = viewport.time_max()?;
        let width_px = f64::from(viewport.canvas_px.0);
        let span = max.diff_f64(min);
        let px_per_tick = width_px / span;
        let ticks_per_px = span / width_px;
        if !span.is_finite()
            || span <= 0.0
            || !px_per_tick.is_finite()
            || px_per_tick <= 0.0
            || !ticks_per_px.is_finite()
            || ticks_per_px <= 0.0
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("TimeAxis"));
        }
        Ok(Self {
            min,
            max,
            width_px,
            px_per_tick,
            ticks_per_px,
        })
    }

    #[inline]
    pub fn contains(self, time: TickReal) -> bool {
        self.min <= time && time <= self.max
    }

    #[inline]
    pub fn tick_to_x(self, time: TickReal) -> f64 {
        if time == self.min {
            0.0
        } else if time == self.max {
            self.width_px
        } else {
            time.diff_f64(self.min) * self.px_per_tick
        }
    }

    #[inline]
    pub(crate) fn x(self, time: TickReal) -> f64 {
        self.tick_to_x(time)
    }

    #[inline]
    pub fn visible_x(self, time: TickReal) -> f32 {
        self.tick_to_x(time).clamp(0.0, self.width_px) as f32
    }

    /// Converts a horizontal displacement using the same scale as pixel picking.
    #[inline]
    pub fn delta_ticks_f64(self, dx_px: f64) -> f64 {
        dx_px * self.ticks_per_px
    }

    pub fn x_to_tick_real(self, x_px: f64) -> Result<TickReal> {
        if !x_px.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("x_px"));
        }
        if x_px == 0.0 {
            return Ok(self.min);
        }
        if x_px.to_bits() == self.width_px.to_bits() {
            return Ok(self.max);
        }
        let offset = self.delta_ticks_f64(x_px);
        if 0.0 < x_px && x_px < self.width_px {
            // Rounding near the right edge may put the offset just beyond Q64.64.
            let time = Viewport2D::span_delta(offset)
                .ok()
                .and_then(|delta| self.min.checked_add(delta))
                .unwrap_or(self.max);
            return Ok(time.clamp(self.min, self.max));
        }
        let delta = Viewport2D::span_delta(offset)?;
        self.min
            .checked_add(delta)
            .ok_or(CoreError::ArithmeticOverflow)
    }

    pub fn key_indices(self, times: &[Tick]) -> core::ops::Range<usize> {
        let first = times.partition_point(|&tick| TickReal::from_tick(tick) < self.min);
        let end = times.partition_point(|&tick| TickReal::from_tick(tick) <= self.max);
        first..end
    }

    pub fn intersect(self, range: TickRange) -> Option<(TickReal, TickReal)> {
        let start = TickReal::from_tick(range.start());
        if range.is_empty() {
            return self.contains(start).then_some((start, start));
        }
        let min = start.max(self.min);
        let max = TickReal::from_tick(range.end()).min(self.max);
        (min < max).then_some((min, max))
    }

    pub fn range_x(self, range: TickRange) -> Option<(f32, f32)> {
        let (min, max) = self.intersect(range)?;
        Some((self.visible_x(min), self.visible_x(max)))
    }
}

/// Representation emitted for dense scalar curves exceeding [`super::DENSE_SPANS_PER_PX`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum DenseCurveOutput {
    /// Octave-locked chronological 4-point-per-column M4 strips (`m4_strips` / `m4_points`).
    #[default]
    Polyline,
    /// Pre-merged 16 B column extrema (`m4_spans`) aligned to integer screen columns for GPU fills.
    Envelope,
    /// Emit both chronological strips and merged column spans.
    Both,
}

/// Visibility policy for pre- and post-keyframe extrapolation tails in the Graph Editor.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum ExtrapolationVisibility {
    /// Do not project pre/post-infinity tails.
    Hidden,
    /// Project only non-Hold extrapolation modes (`Linear`, `Cycle`, `CycleWithOffset`, `PingPong`).
    NonHoldOnly,
    /// Project all extrapolation modes (default).
    #[default]
    Always,
}

/// Graph Editor visualization mode for [`crate::model::QuatTrack`]s.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum QuatGraphMode {
    /// Project 4 continuous X/Y/Z/W component curves colored by `ChannelRole::AxisX..W`.
    #[default]
    ComponentsXyzw,
    /// Project scalar angular velocity magnitude `||ω(t)||` in degrees/second.
    AngularVelocityDeg,
    /// Project scalar angular velocity magnitude `||ω(t)||` in radians/second.
    AngularVelocityRad,
}

/// Pane-local curve isolation mode for pinned curves in the Graph Editor.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum CurveIsolationMode {
    /// No isolation; all filtered curves are active.
    #[default]
    Off,
    /// Project and hit-test only pinned curves in the Graph Editor.
    SoloPinned,
    /// Project all filtered curves, dimming unpinned curves and excluding them from hit-testing.
    DimUnpinned,
}

/// 2D horizontal time + vertical value/scroll viewport mapping (ADR-0001 / ADR-0004).
#[derive(Clone, Copy, PartialEq, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Viewport2D {
    pub time_min: TickReal,
    /// Positive visible horizontal span in ticks across the timeline canvas width.
    pub time_spanned: f64,
    pub value_min: f64,
    pub value_max: f64,
    /// Timeline canvas width and height in logical pixels (excluding track header column).
    pub canvas_px: (f32, f32),
    /// Nonnegative vertical offset. Scrolling gestures clamp to the available row extent.
    pub scroll_y_px: f32,
    pub mode: ViewMode,
    #[cfg_attr(feature = "serde", serde(default))]
    pub dense_curve_output: DenseCurveOutput,
    #[cfg_attr(feature = "serde", serde(default))]
    pub extrapolation_visibility: ExtrapolationVisibility,
    #[cfg_attr(feature = "serde", serde(default))]
    pub quat_graph_mode: QuatGraphMode,
    pub ruler_mode: RulerMode,
    /// Optional secondary ruler band rendered beneath the primary ruler (e.g. Seconds/SMPTE
    /// alongside Musical beats). `None` keeps zero height and zero allocation overhead.
    #[cfg_attr(feature = "serde", serde(default))]
    pub secondary_ruler_mode: Option<RulerMode>,
    pub layout: RowLayoutConfig,
}

impl Default for Viewport2D {
    fn default() -> Self {
        Self {
            time_min: TickReal::ZERO,
            time_spanned: (FLICKS_PER_SECOND * 5) as f64,
            value_min: -1.5,
            value_max: 1.5,
            canvas_px: (960.0, 480.0),
            scroll_y_px: 0.0,
            mode: ViewMode::DopeSheet,
            dense_curve_output: DenseCurveOutput::default(),
            extrapolation_visibility: ExtrapolationVisibility::default(),
            quat_graph_mode: QuatGraphMode::default(),
            ruler_mode: RulerMode::Seconds,
            secondary_ruler_mode: None,
            layout: RowLayoutConfig::default(),
        }
    }
}

impl Viewport2D {
    /// Reject invalid persisted geometry before using it in projection or hit tests.
    pub fn validate_deserialized(self) -> Result<Self> {
        self.validate()?;
        Ok(self)
    }

    pub fn validated_for_doc(mut self, doc: &TimelineDoc) -> Result<Self> {
        self.ruler_mode = self.ruler_mode.resolve_for_timebase(doc.timebase());
        self.secondary_ruler_mode = self
            .secondary_ruler_mode
            .map(|mode| mode.resolve_for_timebase(doc.timebase()));
        self.validate_deserialized()
    }

    /// Logical height of the optional secondary ruler strip when `secondary_ruler_mode` is `Some`.
    pub const SECONDARY_RULER_HEIGHT_PX: f32 = 18.0;

    /// Height in logical pixels occupied by the optional secondary ruler strip (`0.0` when disabled).
    #[inline]
    pub const fn secondary_ruler_height_px(&self) -> f32 {
        if self.secondary_ruler_mode.is_some() {
            Self::SECONDARY_RULER_HEIGHT_PX
        } else {
            0.0
        }
    }

    /// Total ruler height including the optional secondary ruler strip (`layout.ruler_height_px`
    /// unchanged when `secondary_ruler_mode` is `None`).
    #[inline]
    pub fn effective_ruler_height_px(&self) -> f32 {
        self.layout.ruler_height_px + self.secondary_ruler_height_px()
    }

    /// Minimum valid `ViewMode::Split::split_ratio` preventing degenerate zero-height panes.
    pub const MIN_SPLIT_RATIO: f32 = 0.1;
    /// Maximum valid `ViewMode::Split::split_ratio` preventing degenerate zero-height panes.
    pub const MAX_SPLIT_RATIO: f32 = 0.9;

    /// Clamps a candidate split ratio into `[MIN_SPLIT_RATIO, MAX_SPLIT_RATIO]`, falling back to
    /// `0.5` for non-finite inputs.
    #[must_use]
    pub fn clamp_split_ratio(ratio: f32) -> f32 {
        if ratio.is_finite() {
            ratio.clamp(Self::MIN_SPLIT_RATIO, Self::MAX_SPLIT_RATIO)
        } else {
            0.5
        }
    }

    /// Checks projection, layout, `px_per_tick()` finiteness, split bounds, and nonnegative scroll.
    pub fn validate(&self) -> Result<()> {
        self.validate_for_projection()
    }

    pub fn validate_for_projection(&self) -> Result<()> {
        self.time_max().map(|_| ())
    }

    /// Returns the validated horizontal time axis for this viewport.
    pub fn time_axis(&self) -> Result<TimeAxis> {
        TimeAxis::new(self)
    }

    /// Raw graph axis before applying normalization or gesture locks.
    pub fn value_axis(&self) -> Result<super::ValueAxis> {
        super::ValueAxis::from_viewport(self)
    }

    /// Uniform fallback for callers without a document. Pane queries resolve variable heights.
    pub fn row_axis(&self) -> Result<super::RowAxis<'static>> {
        super::RowAxis::from_viewport(self)
    }

    /// Validates the entire viewport and returns its exclusive right coordinate.
    pub fn time_max(&self) -> Result<TickReal> {
        if !self.time_spanned.is_finite()
            || self.time_spanned <= 0.0
            || !self.value_min.is_finite()
            || !self.value_max.is_finite()
            || self.value_max <= self.value_min
            || !self.canvas_px.0.is_finite()
            || !self.canvas_px.1.is_finite()
            || self.canvas_px.0 <= 0.0
            || self.canvas_px.1 <= 0.0
            || !self.scroll_y_px.is_finite()
            || self.scroll_y_px < 0.0
            || !(self.value_max - self.value_min).is_finite()
            || !self.layout.header_width_px.is_finite()
            || self.layout.header_width_px < 0.0
            || matches!(self.layout.height_policy,RowHeightPolicy::ByKind(h) if !h.valid())
            || !self.layout.row_height_px.is_finite()
            || self.layout.row_height_px < 1.0
            || !self.layout.ruler_height_px.is_finite()
            || self.layout.ruler_height_px < 0.0
            || !self.effective_ruler_height_px().is_finite()
            || matches!(
                self.mode,
                ViewMode::Split { split_ratio, .. }
                    if !(Self::MIN_SPLIT_RATIO..=Self::MAX_SPLIT_RATIO).contains(&split_ratio)
            )
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("Viewport2D"));
        }
        let delta = Self::span_delta(self.time_spanned)?;
        if delta <= TickReal::ZERO {
            return Err(CoreError::NonFiniteOrOutOfDomain("view time span"));
        }
        let max = self
            .time_min
            .checked_add(delta)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let span = max.diff_f64(self.time_min);
        let width = f64::from(self.canvas_px.0);
        let px_per_tick = width / span;
        let ticks_per_px = span / width;
        if !span.is_finite()
            || span <= 0.0
            || !px_per_tick.is_finite()
            || px_per_tick <= 0.0
            || !ticks_per_px.is_finite()
            || ticks_per_px <= 0.0
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("Viewport2D"));
        }
        Ok(max)
    }

    // The largest positive Q64.64 value rounds to exactly 2^63 as f64.
    // Interpret that one viewport endpoint as the maximum representable span.
    fn span_delta(span: f64) -> Result<TickReal> {
        if span.to_bits() == (i64::MAX as f64).to_bits() {
            Ok(TickReal(i128::MAX))
        } else {
            TickReal::try_from_f64(span)
        }
    }

    /// Fit a tick interval, shifting padding inward at the Q64.64 limits.
    /// A single key receives at least one tick of horizontal extent.
    pub fn frame_ticks(&mut self, min: Tick, max: Tick, padded: bool) -> Result<()> {
        let width = max.diff_i128(min);
        if width < 0 {
            return Err(CoreError::NonFiniteOrOutOfDomain("reversed frame bounds"));
        }
        let limit = i64::MAX as f64;
        if width > i128::from(i64::MAX) {
            return Err(CoreError::ArithmeticOverflow);
        }
        let mut span = (width.max(1) as f64 * if padded { 1.25 } else { 1.0 }).min(limit);
        if (span as i128) < width {
            span = span.next_up();
        }
        let delta = Self::span_delta(span)?.0;
        let spare = delta - (width << 64);
        let left = TickReal::from_tick(min)
            .0
            .saturating_sub(spare / 2)
            .min(i128::MAX - delta);
        self.set_validated(Self {
            time_min: TickReal(left),
            time_spanned: span,
            ..*self
        })
    }

    /// Create a raw graph viewport for a scalar curve inspector.
    pub fn for_curve_field(curve: &crate::model::CurveTrack) -> Result<Self> {
        let (min, max) = curve
            .values()
            .iter()
            .fold((0.0_f64, 1.0_f64), |(lo, hi), &v| (lo.min(v), hi.max(v)));
        let mut viewport = Self {
            value_min: min - 0.15,
            value_max: max + 0.32,
            mode: ViewMode::GraphEditor {
                y_mode: YAxisMode::Raw,
            },
            ..Self::default()
        };
        viewport.frame_ticks(
            curve.times().first().copied().unwrap_or(Tick::ZERO),
            curve
                .times()
                .last()
                .copied()
                .unwrap_or(Tick(FLICKS_PER_SECOND)),
            false,
        )?;
        Ok(viewport)
    }

    fn set_validated(&mut self, next: Self) -> Result<()> {
        next.validate()?;
        *self = next;
        Ok(())
    }

    /// Logical pixels per canonical tick using the exact quantized Q64.64 viewport span.
    #[inline]
    pub fn px_per_tick(&self) -> f64 {
        let span = Self::span_delta(self.time_spanned)
            .ok()
            .filter(|&delta| delta > TickReal::ZERO)
            .map_or(self.time_spanned, |delta| delta.diff_f64(TickReal::ZERO));
        f64::from(self.canvas_px.0) / span
    }

    /// Projects `t` to canvas-local horizontal pixel `x` in `f64` using origin-relative subtraction.
    #[inline]
    pub fn tick_to_x_f64(&self, t: TickReal) -> f64 {
        t.diff_f64(self.time_min) * self.px_per_tick()
    }

    /// Maps canvas-local horizontal pixel `x_px` back to `TickReal`.
    pub fn x_to_tick_real(&self, x_px: f64) -> Result<TickReal> {
        self.time_axis()?.x_to_tick_real(x_px)
    }

    /// Updates `layout.row_height_px` while keeping the logical row at canvas-local `anchor_y_px`
    /// stationary on screen (useful for 2x text scaling or density toggles).
    ///
    /// Pass `self.effective_ruler_height_px()` to anchor the top visible row of the dopesheet pane.
    /// Callers with document row metrics should clamp `scroll_y_px` afterward (or use
    /// `TimelineSession::set_row_height_anchored`).
    pub fn set_row_height_anchored(
        &mut self,
        new_row_height_px: f32,
        anchor_y_px: f32,
    ) -> Result<()> {
        let next_layout = RowLayoutConfig {
            row_height_px: new_row_height_px,
            ..self.layout
        };
        self.set_layout_anchored(next_layout, anchor_y_px)
    }

    /// Updates `layout` (including row height and ruler height) while keeping the logical row
    /// under canvas-local `anchor_y_px` stationary.
    pub fn set_layout_anchored(
        &mut self,
        new_layout: RowLayoutConfig,
        anchor_y_px: f32,
    ) -> Result<()> {
        self.validate()?;
        if !anchor_y_px.is_finite()
            || !new_layout.row_height_px.is_finite()
            || new_layout.row_height_px < 1.0
            || !new_layout.ruler_height_px.is_finite()
            || new_layout.ruler_height_px < 0.0
            || !new_layout.header_width_px.is_finite()
            || new_layout.header_width_px < 0.0
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("set_layout_anchored"));
        }
        if self.layout.height_policy != RowHeightPolicy::Uniform
            || new_layout.height_policy != RowHeightPolicy::Uniform
        {
            return Err(CoreError::EditRejected(
                "by-kind heights require TimelineSession::set_layout_anchored",
            ));
        }
        let secondary_h = f64::from(self.secondary_ruler_height_px());
        let old_top = f64::from(self.layout.ruler_height_px) + secondary_h;
        let new_top = f64::from(new_layout.ruler_height_px) + secondary_h;
        let old_offset = (f64::from(anchor_y_px) - old_top).max(0.0);
        let new_offset = (f64::from(anchor_y_px) - new_top).max(0.0);
        let anchor_row =
            (f64::from(self.scroll_y_px) + old_offset) / f64::from(self.layout.row_height_px);
        let next_scroll = (anchor_row * f64::from(new_layout.row_height_px) - new_offset).max(0.0);
        if !next_scroll.is_finite() || next_scroll > f64::from(f32::MAX) {
            return Err(CoreError::NonFiniteOrOutOfDomain("set_layout_anchored"));
        }
        self.set_validated(Self {
            scroll_y_px: next_scroll as f32,
            layout: new_layout,
            ..*self
        })
    }

    /// Maps a scalar value to canvas-local vertical pixel `y` (`+y` down, `value_max` at top).
    #[inline]
    pub fn value_to_y_f64(&self, value: f64, graph_top_px: f64, graph_height_px: f64) -> f64 {
        let norm = (value - self.value_min) / (self.value_max - self.value_min);
        graph_top_px + (1.0 - norm) * graph_height_px
    }

    /// Inverse of [`Self::value_to_y_f64`].
    #[inline]
    pub fn y_to_value_f64(&self, y_px: f64, graph_top_px: f64, graph_height_px: f64) -> f64 {
        let norm = 1.0 - ((y_px - graph_top_px) / graph_height_px);
        self.value_min + norm * (self.value_max - self.value_min)
    }

    /// Cursor-anchored horizontal zoom keeping the timestamp under `anchor_x_px` stationary.
    pub fn zoom_x_at(
        &mut self,
        anchor_x_px: f32,
        zoom_factor: f64,
        min_span_ticks: f64,
        max_span_ticks: f64,
    ) -> Result<()> {
        self.validate()?;
        if !anchor_x_px.is_finite()
            || !zoom_factor.is_finite()
            || zoom_factor <= 0.0
            || !min_span_ticks.is_finite()
            || !max_span_ticks.is_finite()
            || min_span_ticks <= 0.0
            || max_span_ticks < min_span_ticks
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("zoom_x_at"));
        }
        let frac = f64::from(anchor_x_px) / f64::from(self.canvas_px.0);
        let new_span = (self.time_spanned / zoom_factor).clamp(min_span_ticks, max_span_ticks);
        let shift = (self.time_spanned - new_span) * frac;
        let shift_real = TickReal::try_from_f64(shift)?;
        let time_min = self
            .time_min
            .checked_add(shift_real)
            .ok_or(CoreError::ArithmeticOverflow)?;
        self.set_validated(Self {
            time_min,
            time_spanned: new_span,
            ..*self
        })
    }

    /// Pans horizontally by `delta_px` (positive pans viewport right / content left).
    pub fn pan_x(&mut self, delta_px: f32) -> Result<()> {
        let axis = self.time_axis()?;
        if !delta_px.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("pan_x"));
        }
        let delta_ticks = axis.delta_ticks_f64(f64::from(delta_px));
        let shift = TickReal::try_from_f64(delta_ticks)?;
        let time_min = self
            .time_min
            .checked_add(shift)
            .ok_or(CoreError::ArithmeticOverflow)?;
        self.set_validated(Self { time_min, ..*self })
    }

    /// Cursor-anchored vertical zoom for `GraphEditor` raw value space.
    pub fn zoom_y_at(
        &mut self,
        anchor_y_px: f32,
        zoom_factor: f64,
        graph_top_px: f32,
        graph_height_px: f32,
        min_value_span: f64,
        max_value_span: f64,
    ) -> Result<()> {
        self.validate()?;
        if !anchor_y_px.is_finite()
            || !zoom_factor.is_finite()
            || zoom_factor <= 0.0
            || !graph_height_px.is_finite()
            || graph_height_px <= 0.0
            || !graph_top_px.is_finite()
            || !min_value_span.is_finite()
            || !max_value_span.is_finite()
            || min_value_span <= 0.0
            || max_value_span < min_value_span
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("zoom_y_at"));
        }
        let anchor_val = self.y_to_value_f64(
            f64::from(anchor_y_px),
            f64::from(graph_top_px),
            f64::from(graph_height_px),
        );
        let cur_span = self.value_max - self.value_min;
        let new_span = (cur_span / zoom_factor).clamp(min_value_span, max_value_span);
        let frac = (anchor_val - self.value_min) / cur_span;
        let value_min = anchor_val - frac * new_span;
        self.set_validated(Self {
            value_min,
            value_max: value_min + new_span,
            ..*self
        })
    }

    /// Pans vertically in raw value space (`delta_px > 0` moves viewport down).
    pub fn pan_y(&mut self, delta_px: f32, graph_height_px: f32) -> Result<()> {
        self.validate()?;
        if !delta_px.is_finite() || !graph_height_px.is_finite() || graph_height_px <= 0.0 {
            return Err(CoreError::NonFiniteOrOutOfDomain("pan_y"));
        }
        let span = self.value_max - self.value_min;
        let dv = (f64::from(delta_px) / f64::from(graph_height_px)) * span;
        let value_min = self.value_min - dv;
        self.set_validated(Self {
            value_min,
            value_max: value_min + span,
            ..*self
        })
    }

    /// Detect zoom while allowing for endpoint rounding during vertical pans.
    pub fn zoom_changed_from(&self, previous: &Self) -> bool {
        let prev_span = previous.value_max - previous.value_min;
        let next_span = self.value_max - self.value_min;
        let endpoint_scale = previous
            .value_min
            .abs()
            .max(previous.value_max.abs())
            .max(self.value_min.abs())
            .max(self.value_max.abs())
            .max(1.0);
        self.time_spanned.to_bits() != previous.time_spanned.to_bits()
            || (next_span - prev_span).abs() > 8.0 * f64::EPSILON * endpoint_scale
    }

    /// Computes vertical pixel extents inside the canvas below the ruler (including any
    /// enabled secondary ruler strip).
    #[inline]
    pub fn pane_y_ranges(&self) -> PaneYRanges {
        let top = self.effective_ruler_height_px();
        let bottom = self.canvas_px.1.max(top);
        match self.mode {
            ViewMode::DopeSheet => PaneYRanges {
                dopesheet: Some((top, bottom)),
                graph: None,
            },
            ViewMode::GraphEditor { .. } => PaneYRanges {
                dopesheet: None,
                graph: Some((top, bottom)),
            },
            ViewMode::Split { split_ratio, .. } => {
                let ratio = split_ratio;
                let split_y = top + (bottom - top) * ratio;
                PaneYRanges {
                    dopesheet: Some((top, split_y)),
                    graph: Some((split_y, bottom)),
                }
            }
        }
    }
}

/// Vertical pixel bounds `(top_px, bottom_px)` for the `DopeSheet` and `GraphEditor` panes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct PaneYRanges {
    pub dopesheet: Option<(f32, f32)>,
    pub graph: Option<(f32, f32)>,
}

/// Source category for a magnetic snap guide line.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SnapTargetKind {
    Playhead,
    FrameGrid,
    MusicalGrid,
    Marker,
    ClipEdge,
    Key,
}

/// Active magnetic snap guide emitted during dragging/scrubbing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SnapGuide {
    pub tick: Tick,
    pub kind: SnapTargetKind,
    /// Exact snap candidate identity when produced by [`crate::interaction::SnapEngine`].
    pub target: Option<crate::interaction::SnapTargetId>,
}

impl SnapGuide {
    pub const fn new(tick: Tick, kind: SnapTargetKind) -> Self {
        Self {
            tick,
            kind,
            target: None,
        }
    }
}

/// Source category for a horizontal value-axis snap guide line in the Graph Editor.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ValueSnapKind {
    Grid,
}

/// Active horizontal value-axis snap guide emitted during Graph Editor vertical drags.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ValueSnapGuide {
    /// Focus curve track whose raw value space `value` belongs to.
    pub track_id: Option<TrackId>,
    pub value: f64,
    pub kind: ValueSnapKind,
}

/// Original Begin key position supplied by an active drag gesture for ghost-overlay projection.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct GhostKeySource {
    pub track_id: TrackId,
    pub key_id: KeyId,
    pub tick: Tick,
    pub value: Option<f64>,
}

/// Active marquee/lasso rectangle in canvas-local pixels.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct SelectionRectPx {
    pub min_x: f32,
    pub min_y: f32,
    pub max_x: f32,
    pub max_y: f32,
}

/// Bounding box for multi-keyframe retime/scale/skew transform cage.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct RetimeCageBounds {
    pub min_tick: Tick,
    pub max_tick: Tick,
    pub min_val: Option<f64>,
    pub max_val: Option<f64>,
    pub pivot_tick: Tick,
}

/// Non-mutating ghost preview bar for `RipplePreviewMode::GhostOverlay`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RippleGhostClip {
    pub track_id: TrackId,
    pub clip_id: ClipId,
    pub range: TickRange,
}

/// Ephemeral session-owned snapshot of a scalar curve used as a translucent Ghost reference
/// overlay in the Graph Editor (and optional one-way restore target).
#[derive(Clone, Debug)]
pub struct GhostCurveSnapshot {
    pub track_id: TrackId,
    pub source_doc_id: crate::id::DocId,
    pub source_instance: crate::id::InstanceId,
    /// Original key IDs aligned 1:1 with `times` / `values` / `tangents` so one-way restore
    /// preserves surviving `KeyId` handles.
    pub key_ids: alloc::vec::Vec<KeyId>,
    pub times: alloc::vec::Vec<Tick>,
    pub values: alloc::vec::Vec<f64>,
    pub tangents: alloc::vec::Vec<crate::curve::KeyTangent>,
    pub pre_values: alloc::vec::Vec<(usize, f64)>,
    pub default_value: f64,
    pub pre_extrapolation: crate::curve::Extrapolation,
    pub post_extrapolation: crate::curve::Extrapolation,
    pub modifiers: alloc::vec::Vec<crate::curve::CurveModifier>,
}

impl GhostCurveSnapshot {
    /// Maximum number of tracks permitted in a session's ephemeral Ghost bank.
    pub const MAX_TRACKS: usize = 64;
    /// Maximum cumulative keys permitted across all tracks in a session's Ghost bank.
    pub const MAX_TOTAL_KEYS: usize = 200_000;

    /// Validates `SoA` alignment, strictly increasing ticks, finite values, tangents, and `pre_values`.
    pub fn validate(&self) -> Result<()> {
        let n = self.times.len();
        if self.key_ids.len() != n || self.values.len() != n || self.tangents.len() != n {
            return Err(CoreError::InvariantViolation(
                "ghost curve column length mismatch",
            ));
        }
        if !self.default_value.is_finite() {
            return Err(CoreError::NonFiniteOrOutOfDomain("ghost default_value"));
        }
        for i in 0..n {
            if i > 0 && self.times[i] <= self.times[i - 1] {
                return Err(CoreError::InvariantViolation(
                    "ghost curve times must strictly increase",
                ));
            }
            if !self.values[i].is_finite() {
                return Err(CoreError::NonFiniteOrOutOfDomain("ghost curve value"));
            }
            self.tangents[i].validate()?;
        }
        let mut prev_pre: Option<usize> = None;
        for &(idx, pv) in &self.pre_values {
            if idx >= n || prev_pre.is_some_and(|p| idx <= p) {
                return Err(CoreError::InvariantViolation(
                    "ghost curve pre_values out of bounds or unsorted",
                ));
            }
            if !pv.is_finite() {
                return Err(CoreError::NonFiniteOrOutOfDomain("ghost curve pre_value"));
            }
            prev_pre = Some(idx);
        }
        Ok(())
    }
}

/// Snapped Razor / Blade tool hover preview state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RazorPreview {
    pub tick: Tick,
    pub all_tracks: bool,
    pub track_id: Option<TrackId>,
    pub clip_id: Option<ClipId>,
    pub allowed: bool,
}

/// Active clip's remaining source-media bounds projected during Slip / Trim / Roll drags.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClipMediaBounds {
    pub track_id: TrackId,
    pub clip_id: ClipId,
    pub start: Tick,
    pub end: Tick,
}

/// Read-only borrowed overlay state supplied by a view session when building a snapshot (`0 B` borrow).
#[derive(Clone, Copy, Debug, Default)]
pub struct ViewOverlayInput<'a> {
    pub row_height_overrides: &'a [(TrackId, f32)],
    pub collapsed_tracks: &'a [TrackId],
    pub track_filter: Option<&'a TrackFilter>,
    /// Optionally freezes the selection used by `selected_only` during a marquee gesture.
    pub track_filter_selection: Option<&'a SelectionSet>,
    /// Pane-local pinned curve tracks (bypass `selected_only` and govern [`CurveIsolationMode`]).
    pub pinned_curves: &'a [TrackId],
    /// Pane-local sticky top tracks frozen above the scrollable DopeSheet/Outliner body.
    pub pinned_rows: &'a [TrackId],
    pub curve_isolation: CurveIsolationMode,
    pub selected_tracks: &'a [TrackId],
    pub selected_keys: &'a [(TrackId, KeyId)],
    pub selected_clips: &'a [ClipId],
    pub selected_markers: &'a [MarkerId],
    pub hovered: Option<super::HoverTarget>,
    pub cursor: crate::interaction::CursorHint,
    pub hover_time: Option<Tick>,
    pub playhead: TickReal,
    pub work_range: Option<TickRange>,
    /// Optional parent subsequence active window rendered as dimmed outer curtains.
    pub context_range: Option<TickRange>,
    pub loop_range: Option<TickRange>,
    pub loop_selection: Option<TickRange>,
    pub loop_enabled: bool,
    pub snap_guides: &'a [SnapGuide],
    pub value_snap_guide: Option<ValueSnapGuide>,
    pub ghost_keys: &'a [GhostKeySource],
    pub ghost_curves: &'a [GhostCurveSnapshot],
    pub razor_preview: Option<RazorPreview>,
    pub clip_media_bounds: Option<ClipMediaBounds>,
    pub show_clip_warp_overlay: bool,
    pub selection_rect: Option<SelectionRectPx>,
    pub retime_cage: Option<RetimeCageBounds>,
    pub ripple_ghosts: &'a [RippleGhostClip],
    /// Live-reflowed clip ranges (including planned `AutoSplit` fragments) for `RipplePreviewMode::LiveReflow`.
    pub live_reflow_clips: &'a [RippleGhostClip],
    /// Source maps for the live reflow placements, including fragments absent from the document.
    pub live_reflow_clip_data: &'a [Clip],
    /// Live-reflowed marker ranges for `RipplePreviewMode::LiveReflow`.
    pub live_reflow_markers: &'a [(MarkerId, TickRange)],
    /// Local clip-fade preview override used when the `nle` clip preview lease is unavailable.
    pub live_clip_fade: Option<(TrackId, ClipId, crate::model::ClipFades)>,
    /// Locked vertical extremum `(min_v, max_v)` captured during an active Graph Editor handle drag.
    pub extremum_lock: Option<(f64, f64)>,
    /// Per-track locked vertical extrema `(track_id, min_v, max_v)` sorted by `track_id` for
    /// normalized multi-track Graph Editor drags (`0 B` borrowed slice).
    pub track_extremum_locks: &'a [(TrackId, f64, f64)],
}

impl<'a> ViewOverlayInput<'a> {
    pub(crate) fn track_visibility(self) -> rows::TrackVisibility<'a> {
        let visibility = rows::TrackVisibility {
            overrides: self.row_height_overrides,
            collapsed: self.collapsed_tracks,
            filter: self.track_filter.filter(|filter| filter.is_active()),
            pinned_curves: self.pinned_curves,
            curve_isolation: self.curve_isolation,
            selected_tracks: self.selected_tracks,
            selected_keys: self.selected_keys,
            selected_clips: self.selected_clips,
            selected_markers: self.selected_markers,
        };
        self.track_filter_selection
            .map_or(visibility, |selection| visibility.with_selection(selection))
    }

    /// Looks up a per-track vertical extremum lock for `track`, if present.
    #[inline]
    pub fn track_extremum_lock(&self, track: TrackId) -> Option<(f64, f64)> {
        if let Ok(index) = self
            .track_extremum_locks
            .binary_search_by_key(&track, |&(id, _, _)| id)
        {
            let (_, min, max) = self.track_extremum_locks[index];
            return Some((min, max));
        }
        None
    }
    pub fn hovered_key(&self) -> Option<(TrackId, KeyId)> {
        self.hovered.and_then(super::HoverTarget::key)
    }
    pub fn hovered_clip(&self) -> Option<ClipId> {
        self.hovered.and_then(super::HoverTarget::clip)
    }
}

type RowVersions = (u64, u64, Option<u64>, Option<u64>, bool);

/// Shared by session projection, hit testing, navigation and snap queries.
#[derive(Debug, Default)]
pub(crate) struct PaneRows {
    pub topology: TopologyIndex,
    pub filter: FilterWorkspace,
    pub expanded: ExpandedRowIndex,
    pub source: Option<(u64, RowVersions)>,
    pub heights: Option<(RowLayoutConfig, u64)>,
}

impl PaneRows {
    pub fn rebuild(
        &mut self,
        doc: &TimelineDoc,
        overlay: &ViewOverlayInput<'_>,
        layout: &RowLayoutConfig,
    ) {
        if !self.topology.is_current(doc) {
            self.topology.rebuild(doc);
        }
        self.filter.rebuild_with_layout(
            doc,
            &self.topology,
            overlay,
            &[],
            layout,
            &mut self.expanded,
        );
    }

    pub fn query(&self, viewport: &Viewport2D, graph: bool) -> VisibilityQuery<'_> {
        if graph {
            return VisibilityQuery::for_graph(&self.topology, &self.expanded, &self.filter);
        }
        let window = viewport.pane_y_ranges().dopesheet.map_or(0..0, |pane| {
            self.expanded
                .for_pane(viewport, pane)
                .visible_range(self.expanded.rows().len())
        });
        VisibilityQuery::new(&self.topology, &self.expanded, Some(window))
    }

    pub fn summary(&self, group: TrackId) -> impl Iterator<Item = TrackId> + '_ {
        let nodes = self.topology.nodes();
        let range = self
            .topology
            .index_of(group)
            .map_or(0..0, |i| i + 1..nodes[i].subtree_end);
        range
            .filter(|&i| self.filter.self_match(i))
            .map(|i| nodes[i].track)
    }
}

/// Standalone hit tests can also run with just a borrowed overlay.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TrackVisibility<'a> {
    pub raw: rows::TrackVisibility<'a>,
    pub cache: Option<&'a RefCell<PaneRows>>,
}

impl<'a> TrackVisibility<'a> {
    pub fn with_curve_isolation(
        mut self,
        pinned_curves: &'a [TrackId],
        curve_isolation: CurveIsolationMode,
    ) -> Self {
        self.raw.pinned_curves = pinned_curves;
        self.raw.curve_isolation = curve_isolation;
        self
    }

    pub fn rows(self, doc: &'a TimelineDoc) -> impl Iterator<Item = rows::TrackRow<'a>> + 'a {
        let cached = self.cache.map(RefCell::borrow);
        let mut i = 0;
        let mut raw = self.raw.rows(doc);
        core::iter::from_fn(move || {
            let Some(rows) = &cached else {
                return raw.next();
            };
            let id = *rows.expanded.rows().get(i)?;
            i += 1;
            Some(rows::TrackRow {
                id,
                entry: doc.track(id)?,
                depth: rows.topology.get(id)?.depth,
            })
        })
    }
    pub fn summary_rows(
        self,
        doc: &'a TimelineDoc,
        group: TrackId,
    ) -> impl Iterator<Item = rows::TrackRow<'a>> + 'a {
        let cached = self.cache.map(RefCell::borrow);
        let mut range = cached
            .as_ref()
            .and_then(|rows| {
                let i = rows.topology.index_of(group)?;
                Some(i + 1..rows.topology.nodes()[i].subtree_end)
            })
            .unwrap_or_default();
        let mut raw = self.raw.summary_rows(doc, group);
        core::iter::from_fn(move || {
            let Some(rows) = &cached else {
                return raw.next();
            };
            let node = rows.topology.nodes()[range.find(|&i| rows.filter.self_match(i))?];
            Some(rows::TrackRow {
                id: node.track,
                entry: doc.track(node.track)?,
                depth: node.depth,
            })
        })
    }
}
