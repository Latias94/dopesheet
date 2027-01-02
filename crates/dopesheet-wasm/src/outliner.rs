use super::{
    WasmStudio,
    abi::{checked_u8, js_error, track_id},
};
use dopesheet::interaction::SelectionIntent;
use dopesheet::model::TrackFlags;
use dopesheet::view::{RowHeightPolicy, TrackFilter, TrackKindHeights};
use dopesheet::{OutlinerCommand, ScrollAlignment};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
impl WasmStudio {
    pub fn set_track_filter(
        &mut self,
        query: &str,
        animated_only: bool,
        selected_only: bool,
    ) -> Result<(), JsValue> {
        self.mutate(|studio| {
            studio.cancel_interaction()?;
            studio.workspace.session_mut().viewport.scroll_y_px = 0.0;
            let prev = studio.workspace.session().track_filter.clone();
            studio
                .workspace
                .set_track_filter(TrackFilter {
                    name_query: query.trim().into(),
                    animated_only,
                    selected_only,
                    has_modifiers_only: prev.has_modifiers_only,
                    locked_filter: prev.locked_filter,
                    kind_mask: prev.kind_mask,
                })
                .map_err(js_error)?;
            Ok(())
        })
    }

    pub fn scroll_tracks(&mut self, delta: f32) -> Result<bool, JsValue> {
        self.mutate(|studio| studio.workspace.scroll_tracks(delta).map_err(js_error))
    }

    /// Toggles sticky top-row pinning for a track row. Returns `true` if now pinned.
    pub fn toggle_pin_row(&mut self, track_idx: f64, track_gen: f64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let track = track_id(track_idx, track_gen)?;
            studio.workspace.toggle_pin_row(track).map_err(js_error)
        })
    }

    /// Clears all sticky top-row pins. Returns `true` if any row was unpinned.
    pub fn clear_pinned_rows(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let had = !studio.workspace.session().pinned_rows.is_empty();
            studio.workspace.clear_pinned_rows().map_err(js_error)?;
            Ok(had)
        })
    }

    /// Returns `true` when the given track is pinned in the sticky top band.
    pub fn is_row_pinned(&self, track_idx: f64, track_gen: f64) -> Result<bool, JsValue> {
        let track = track_id(track_idx, track_gen)?;
        self.workspace.is_row_pinned(track).map_err(js_error)
    }
}

impl WasmStudio {
    fn outliner(
        &mut self,
        command: OutlinerCommand,
    ) -> Result<dopesheet::interaction::InputOutcome, JsValue> {
        let outcome = self
            .workspace
            .execute_outliner_command(command)
            .map_err(js_error)?;
        if !outcome.consumed {
            return Err(js_error("outliner command disabled"));
        }
        Ok(outcome)
    }
}

#[wasm_bindgen]
impl WasmStudio {
    /// Shift extends the selection. Ctrl toggles a track.
    pub fn select_track(
        &mut self,
        index: f64,
        generation: f64,
        shift: bool,
        ctrl: bool,
    ) -> Result<(), JsValue> {
        self.mutate(|studio| {
            let intent = if ctrl {
                SelectionIntent::Toggle
            } else if shift {
                SelectionIntent::Extend
            } else {
                SelectionIntent::Replace
            };
            studio.outliner(OutlinerCommand::SelectTrack {
                track: track_id(index, generation)?,
                intent,
            })?;
            Ok(())
        })
    }

    pub fn toggle_collapsed(&mut self, index: f64, generation: f64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let track = track_id(index, generation)?;
            Ok(studio
                .outliner(OutlinerCommand::ToggleCollapsed(track))?
                .changes
                .visibility_changed)
        })
    }

    pub fn move_sibling(
        &mut self,
        index: f64,
        generation: f64,
        forward: bool,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let track = track_id(index, generation)?;
            Ok(studio
                .outliner(OutlinerCommand::MoveSibling { track, forward })?
                .committed
                .is_some())
        })
    }

    /// Toggle mute (0), solo (1) or lock (2) on a live outliner row.
    pub fn toggle_track_flag(
        &mut self,
        index: f64,
        generation: f64,
        flag: f64,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let track = track_id(index, generation)?;
            let flag = match checked_u8(flag)? {
                0 => TrackFlags::MUTE,
                1 => TrackFlags::SOLO,
                2 => TrackFlags::LOCKED,
                _ => return Err(js_error("invalid track flag")),
            };
            Ok(studio
                .outliner(OutlinerCommand::ToggleFlag { track, flag })?
                .committed
                .is_some())
        })
    }

    pub fn total_rows(&self) -> usize {
        self.workspace.header_row_metrics().total_rows
    }

    pub fn content_height_px(&self) -> f32 {
        self.workspace.header_row_metrics().content_height_px
    }

    pub fn max_scroll_y_px(&self) -> f32 {
        self.workspace.header_row_metrics().max_scroll_y_px
    }

    pub fn set_row_height_anchored(
        &mut self,
        new_row_height_px: f32,
        anchor_y_px: f32,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            studio
                .workspace
                .set_row_height_anchored(new_row_height_px, anchor_y_px)
                .map_err(js_error)
        })
    }

    /// Replace the base height and policy in one anchored layout change.
    pub fn set_row_height_policy_uniform(
        &mut self,
        height_px: f32,
        anchor_y_px: f32,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let mut layout = studio.workspace.session().viewport.layout;
            layout.height_policy = RowHeightPolicy::Uniform;
            layout.row_height_px = height_px;
            studio
                .workspace
                .set_layout_anchored(layout, anchor_y_px)
                .map_err(js_error)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_row_height_policy_by_kind(
        &mut self,
        group: f32,
        curve: f32,
        quat: f32,
        discrete: f32,
        clip: f32,
        marker: f32,
        anchor_y_px: f32,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let heights = TrackKindHeights {
                group,
                curve,
                quat,
                discrete,
                clip,
                marker,
            };
            studio
                .workspace
                .set_row_height_policy(RowHeightPolicy::ByKind(heights), Some(anchor_y_px))
                .map_err(js_error)
        })
    }

    /// Pass null or undefined to remove a track's absolute height override.
    pub fn set_track_row_height(
        &mut self,
        index: f64,
        generation: f64,
        height_px: Option<f32>,
        anchor_y_px: f32,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let track = track_id(index, generation)?;
            studio
                .workspace
                .set_track_row_height(track, height_px, Some(anchor_y_px))
                .map_err(js_error)
        })
    }

    /// Align the track with the nearest edge (0), top (1), center (2), or bottom (3).
    pub fn scroll_to_track(
        &mut self,
        index: f64,
        generation: f64,
        alignment: f64,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let alignment = match checked_u8(alignment)? {
                0 => ScrollAlignment::Nearest,
                1 => ScrollAlignment::Top,
                2 => ScrollAlignment::Center,
                3 => ScrollAlignment::Bottom,
                _ => return Err(js_error("invalid scroll alignment")),
            };
            studio
                .workspace
                .scroll_to_track(track_id(index, generation)?, alignment)
                .map_err(js_error)
        })
    }
}
