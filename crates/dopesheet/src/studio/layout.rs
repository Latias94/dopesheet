//! Headless studio layout geometry, split ratios, region focus ring, focus arbitration,
//! hover tracking, and key repeat.

use crate::interaction::TimelineKey;
use crate::view::HoverTarget;

/// Default split ratio (`0.52`) for Split DopeSheet/Graph layouts (SSOT across frontends).
pub const DEFAULT_SPLIT_RATIO: f32 = 0.52;

/// Canonical horizontal split between Outliner Header and Timeline Canvas.
/// The resize sash is biased strictly inside the Header's trailing edge so it never steals
/// interactive pixels from the timeline canvas (`canvas_x0 == header_width_px`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplitLayout {
    pub header_width_px: f32,
    pub min_header_px: f32,
    pub max_header_px: f32,
    pub sash_width_px: f32,
    pub vertical_split_ratio: f32,
}

impl Default for SplitLayout {
    fn default() -> Self {
        Self {
            header_width_px: 220.0,
            min_header_px: 140.0,
            max_header_px: 420.0,
            sash_width_px: 4.0,
            vertical_split_ratio: DEFAULT_SPLIT_RATIO,
        }
    }
}

/// Resolved non-overlapping horizontal pixel intervals `(x0, x1)` for Header, Sash, and Canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplitRegions {
    pub header_x: (f32, f32),
    pub sash_x: (f32, f32),
    pub canvas_x: (f32, f32),
}

impl SplitLayout {
    #[inline]
    pub fn clamp_header_width(&self, width_px: f32, total_width_px: f32) -> f32 {
        let max_w = self.max_header_px.min((total_width_px - 80.0).max(0.0));
        let min_w = self.min_header_px.min(max_w);
        width_px.clamp(min_w, max_w)
    }

    #[inline]
    pub fn resolve(&self, total_width_px: f32) -> SplitRegions {
        let total = total_width_px.max(0.0);
        let header_w = self.clamp_header_width(self.header_width_px, total);
        let sash_w = self.sash_width_px.clamp(0.0, header_w);
        SplitRegions {
            header_x: (0.0, header_w),
            sash_x: (header_w - sash_w, header_w),
            canvas_x: (header_w, total),
        }
    }

    #[inline]
    pub fn clamp_vertical_ratio(ratio: f32) -> f32 {
        if ratio.is_finite() {
            ratio.clamp(0.20, 0.85)
        } else {
            DEFAULT_SPLIT_RATIO
        }
    }
}

/// Canonical horizontal layout for a single Outliner track header row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeaderRowGeometry {
    pub accent_x: (f32, f32),
    pub chevron_x: (f32, f32),
    pub label_x: (f32, f32),
    pub modifier_badge_x: Option<(f32, f32)>,
    pub mute_x: (f32, f32),
    pub solo_x: (f32, f32),
    pub lock_x: (f32, f32),
}

impl HeaderRowGeometry {
    pub fn compute(header_width_px: f32, depth: u16, has_modifiers: bool) -> Self {
        let w = header_width_px.max(0.0);
        let pad_right = 6.0;
        let btn_w = 18.0;
        let btn_gap = 2.0;

        let lock_x1 = (w - pad_right).max(0.0);
        let lock_x0 = (lock_x1 - btn_w).max(0.0);
        let solo_x1 = (lock_x0 - btn_gap).max(0.0);
        let solo_x0 = (solo_x1 - btn_w).max(0.0);
        let mute_x1 = (solo_x0 - btn_gap).max(0.0);
        let mute_x0 = (mute_x1 - btn_w).max(0.0);

        let (modifier_badge_x, label_x1) = if has_modifiers {
            let mod_x1 = (mute_x0 - 4.0).max(0.0);
            let mod_x0 = (mod_x1 - 14.0).max(0.0);
            (Some((mod_x0, mod_x1)), (mod_x0 - 4.0).max(0.0))
        } else {
            (None, (mute_x0 - 4.0).max(0.0))
        };

        let indent = (f32::from(depth) * 14.0).min((w * 0.4).max(0.0));
        let accent_x = (0.0, 3.0_f32.min(w));
        let chevron_x0 = (6.0 + indent).min(label_x1);
        let chevron_x1 = (chevron_x0 + 14.0).min(label_x1);
        let label_x0 = (chevron_x1 + 2.0).min(label_x1);

        Self {
            accent_x,
            chevron_x: (chevron_x0, chevron_x1),
            label_x: (label_x0, label_x1),
            modifier_badge_x,
            mute_x: (mute_x0, mute_x1),
            solo_x: (solo_x0, solo_x1),
            lock_x: (lock_x0, lock_x1),
        }
    }
}

/// Top-level keyboard focus regions traversed by `Tab` / `Shift+Tab` in the Studio shell.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum StudioRegion {
    Toolbar,
    Breadcrumb,
    Outliner,
    #[default]
    TimelineCanvas,
    Inspector,
}

/// Cyclic keyboard focus ring across studio panels, skipping [`StudioRegion::Breadcrumb`]
/// automatically when no sub-sequence is nested.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StudioFocusRing {
    pub active: StudioRegion,
    pub has_breadcrumb: bool,
}

impl Default for StudioFocusRing {
    fn default() -> Self {
        Self {
            active: StudioRegion::TimelineCanvas,
            has_breadcrumb: false,
        }
    }
}

impl StudioFocusRing {
    #[inline]
    pub const fn new(has_breadcrumb: bool) -> Self {
        Self {
            active: StudioRegion::TimelineCanvas,
            has_breadcrumb,
        }
    }

    #[inline]
    pub fn set(&mut self, region: StudioRegion) {
        self.active = if !self.has_breadcrumb && region == StudioRegion::Breadcrumb {
            StudioRegion::Outliner
        } else {
            region
        };
    }

    #[inline]
    pub fn set_has_breadcrumb(&mut self, has_breadcrumb: bool) {
        self.has_breadcrumb = has_breadcrumb;
        if !has_breadcrumb && self.active == StudioRegion::Breadcrumb {
            self.active = StudioRegion::Outliner;
        }
    }

    /// Advances keyboard focus forward (`Tab`).
    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> StudioRegion {
        self.active = match self.active {
            StudioRegion::Toolbar => {
                if self.has_breadcrumb {
                    StudioRegion::Breadcrumb
                } else {
                    StudioRegion::Outliner
                }
            }
            StudioRegion::Breadcrumb => StudioRegion::Outliner,
            StudioRegion::Outliner => StudioRegion::TimelineCanvas,
            StudioRegion::TimelineCanvas => StudioRegion::Inspector,
            StudioRegion::Inspector => StudioRegion::Toolbar,
        };
        self.active
    }

    /// Moves keyboard focus backward (`Shift+Tab`).
    #[inline]
    pub fn prev(&mut self) -> StudioRegion {
        self.active = match self.active {
            StudioRegion::Toolbar => StudioRegion::Inspector,
            StudioRegion::Breadcrumb => StudioRegion::Toolbar,
            StudioRegion::Outliner => {
                if self.has_breadcrumb {
                    StudioRegion::Breadcrumb
                } else {
                    StudioRegion::Toolbar
                }
            }
            StudioRegion::TimelineCanvas => StudioRegion::Outliner,
            StudioRegion::Inspector => StudioRegion::TimelineCanvas,
        };
        self.active
    }
}

/// Zero-allocation tracker for detecting hover target transitions across frames.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HoverTracker {
    current: Option<HoverTarget>,
}

impl HoverTracker {
    #[inline]
    pub const fn new() -> Self {
        Self { current: None }
    }

    #[inline]
    pub const fn current(&self) -> Option<HoverTarget> {
        self.current
    }

    /// Updates the tracked hover target and returns `true` iff it changed.
    #[inline]
    pub fn update(&mut self, next: Option<HoverTarget>) -> bool {
        if self.current == next {
            false
        } else {
            self.current = next;
            true
        }
    }

    #[inline]
    pub fn clear(&mut self) -> bool {
        self.update(None)
    }
}

/// Strict focus arbitration state (`ActiveGesture > InlineRename > ActiveTextInput > OpenPopup > Canvas`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FocusState {
    pub active_gesture: bool,
    pub active_text_input: bool,
    pub open_popup: bool,
    pub canvas_hovered: bool,
    pub canvas_focused: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FocusOwner {
    ActiveGesture,
    InlineRename,
    ActiveTextInput,
    OpenPopup,
    Canvas,
    None,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FocusDecision {
    pub owner: FocusOwner,
    pub route_keyboard_to_canvas: bool,
    pub allow_shortcuts: bool,
    pub allow_wheel_zoom: bool,
}

/// Arbitrates keyboard, shortcut, and wheel routing across canvas, text inputs, inline rename,
/// and popups.
#[derive(Debug)]
pub struct FocusArbitration;

impl FocusArbitration {
    #[inline]
    pub const fn decide(state: FocusState) -> FocusDecision {
        Self::decide_with_inline_rename(state, false)
    }

    #[inline]
    pub const fn decide_with_inline_rename(
        state: FocusState,
        inline_rename: bool,
    ) -> FocusDecision {
        if state.active_gesture {
            return FocusDecision {
                owner: FocusOwner::ActiveGesture,
                route_keyboard_to_canvas: true,
                allow_shortcuts: true,
                allow_wheel_zoom: false,
            };
        }
        if inline_rename {
            return FocusDecision {
                owner: FocusOwner::InlineRename,
                route_keyboard_to_canvas: false,
                allow_shortcuts: false,
                allow_wheel_zoom: false,
            };
        }
        if state.active_text_input {
            return FocusDecision {
                owner: FocusOwner::ActiveTextInput,
                route_keyboard_to_canvas: false,
                allow_shortcuts: false,
                allow_wheel_zoom: false,
            };
        }
        if state.open_popup {
            return FocusDecision {
                owner: FocusOwner::OpenPopup,
                route_keyboard_to_canvas: false,
                allow_shortcuts: false,
                allow_wheel_zoom: false,
            };
        }
        if state.canvas_focused || state.canvas_hovered {
            return FocusDecision {
                owner: FocusOwner::Canvas,
                route_keyboard_to_canvas: true,
                allow_shortcuts: true,
                allow_wheel_zoom: state.canvas_hovered,
            };
        }
        FocusDecision {
            owner: FocusOwner::None,
            route_keyboard_to_canvas: false,
            allow_shortcuts: false,
            allow_wheel_zoom: false,
        }
    }

    /// Routes `Tab` / `Shift+Tab` across [`StudioFocusRing`] when no gesture, inline rename,
    /// text input, or popup owns keyboard focus.
    #[inline]
    pub fn handle_tab(
        ring: &mut StudioFocusRing,
        state: FocusState,
        inline_rename: bool,
        shift: bool,
    ) -> Option<StudioRegion> {
        if state.active_gesture || inline_rename || state.active_text_input || state.open_popup {
            return None;
        }
        Some(if shift { ring.prev() } else { ring.next() })
    }
}

/// Whether OS key-repeat events should be forwarded to `TimelineSession` for a given `TimelineKey`.
/// Navigation/nudge/zoom keys allow repeat; stateful toggles, undo/redo, delete, and Escape do not.
#[inline]
pub const fn key_allows_repeat(key: TimelineKey) -> bool {
    matches!(
        key,
        TimelineKey::Left
            | TimelineKey::Right
            | TimelineKey::Up
            | TimelineKey::Down
            | TimelineKey::BracketLeft
            | TimelineKey::BracketRight
            | TimelineKey::Comma
            | TimelineKey::Period
            | TimelineKey::Plus
            | TimelineKey::Minus
    )
}
