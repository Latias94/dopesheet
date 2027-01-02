//! Toolkit-agnostic headless studio controllers and color palette SSOT (`no_std + alloc`).
//!
//! Shared across `dopesheet-egui`, `dopesheet-imgui`, and `dopesheet-wasm` / `web-playground`
//! so themes, split geometry, region focus rings, focus arbitration, key-repeat rules,
//! multi-select & compound inspection, right-click context menus, Outliner interactions,
//! toolbars, breadcrumbs, unit-aware curve fields, history panels, drag feedback HUDs,
//! viewport range bars, and L/R symmetry behave identically across frontends.

mod breadcrumb;
mod context_menu;
mod curve_field;
mod edit_gate;
mod feedback;
mod history;
mod inspector;
mod layout;
mod outliner;
mod palette;
mod symmetry;
mod toolbar;
mod viewport_bars;

#[cfg(test)]
mod tests;

pub use breadcrumb::BreadcrumbBarModel;
pub use context_menu::{
    ContextActionPlan, ContextExecutionPlan, ContextKind, ContextMenuModel, LockedContextTarget,
    MenuEntry, StudioContextAction,
};
pub use curve_field::{
    CurveFieldSpec, drag_speed_for_unit, format_curve_value, parse_curve_value, unit_suffix,
};
pub use edit_gate::FrameEditGate;
pub use feedback::{DragFeedbackCapsule, FeedbackTone, format_drag_feedback};
pub use history::{HistoryEntryView, HistoryPanelModel};
pub use inspector::{
    ClipInspectorSnapshot, CompoundCommitPlan, CompoundEditSession, CompoundInspectorSnapshot,
    DiscreteTrackInspectorSnapshot, FieldId, FieldValue, InspectorModel, KeyInspectorSnapshot,
    MarkerInspectorSnapshot, QuatTrackInspectorSnapshot, ScopedTextEdit, SelectionInspection,
    SelectionKey, TextEditOutcome, TextEditState,
};
pub use layout::{
    DEFAULT_SPLIT_RATIO, FocusArbitration, FocusDecision, FocusOwner, FocusState,
    HeaderRowGeometry, HoverTracker, SplitLayout, SplitRegions, StudioFocusRing, StudioRegion,
    key_allows_repeat,
};
pub use outliner::{
    DropZone, FilterChipState, InlineRenameState, OutlinerAction, OutlinerController, OutlinerFlag,
};
pub use palette::{Rgba8, TimelinePalette};
pub use symmetry::{mirror_track_name, resolve_mirror_target_tracks};
pub use toolbar::{ToolbarAction, ToolbarState, apply_toolbar_action};
pub use viewport_bars::ViewportBarsController;
