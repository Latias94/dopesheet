//! Toolkit-agnostic headless studio controllers and color palette SSOT (`no_std + alloc`).
//!
//! Shared across `dopesheet-egui`, `dopesheet-imgui`, and `dopesheet-wasm` / `web-playground`
//! so themes, split geometry, focus arbitration, key-repeat rules, multi-select inspection,
//! right-click context menus, and Outliner interactions behave identically across frontends.

mod context_menu;
mod inspector;
mod layout;
mod outliner;
mod palette;

#[cfg(test)]
mod tests;

pub use context_menu::{
    ContextActionPlan, ContextKind, ContextMenuModel, LockedContextTarget, StudioContextAction,
};
pub use inspector::{
    ClipInspectorSnapshot, FieldValue, InspectorModel, KeyInspectorSnapshot,
    MarkerInspectorSnapshot, SelectionInspection, TextEditOutcome, TextEditState,
};
pub use layout::{
    DEFAULT_SPLIT_RATIO, FocusArbitration, FocusDecision, FocusOwner, FocusState,
    HeaderRowGeometry, HoverTracker, SplitLayout, SplitRegions, key_allows_repeat,
};
pub use outliner::{DropZone, OutlinerController, OutlinerFlag};
pub use palette::{Rgba8, TimelinePalette};
