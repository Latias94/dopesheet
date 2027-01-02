//! Safe, `serde`-free low-frequency panel & Studio command bridge delegating directly to
//! `dopesheet::studio` (`ToolbarState`, `BreadcrumbBarModel`, `OutlinerController`,
//! `InlineRenameState`, `FilterChipState`, `InspectorModel`, `CompoundEditSession`,
//! `ContextMenuModel`, `HistoryPanelModel`, `StudioFocusRing`, `format_drag_feedback`).
//!
//! All `i64`/`u64` identifiers and ticks are serialized as decimal strings, all user strings are
//! JSON-escaped, and every mutating panel command validates its `DocumentStamp` /
//! `HistoryJumpStamp` token before applying edits.

use super::{
    WasmStudio,
    abi::{
        channel_group_id, checked_i32, checked_u8, checked_u32, checked_usize, clip_id,
        format_history_jump_stamp_token, format_selection_token, format_stamp_token, js_error,
        marker_id, track_id, validate_doc_stamp_token, validate_history_jump_stamp_token,
        validate_selection_token,
    },
    json::JsonWriter,
    profile::{decode_tool_mode, encode_tool_mode},
    viewport::{
        current_y_axis_mode, encode_primary_ruler_mode, encode_secondary_ruler_mode, split_mode,
    },
};
use dopesheet::curve::{Interpolation, QuatInterp, TangentMode};
use dopesheet::format::StackLabel;
use dopesheet::interaction::{
    AutoKeyMode, CurveSculptMode, EulerFilterOptions, PlayheadFollowMode, RetimePivotMode,
    TimeExtendSide, TimeWarpConvertPolicy, plan_align_quat_hemispheres, plan_break_tangents,
    plan_enable_clip_time_warp_curve, plan_euler_filter, plan_flatten_tangents,
    plan_set_key_tangents, plan_set_key_types, plan_set_tangent_weighted, plan_unify_tangents,
};
use dopesheet::model::{ChannelGroup, DiscreteKind, KeyframeType, PayloadMetaKey, TrackKind};
use dopesheet::studio::{
    BreadcrumbBarModel, ContextExecutionPlan, DropZone, FieldValue, FilterChipState,
    FocusArbitration, FocusState, HistoryPanelModel, InspectorModel, MenuEntry, OutlinerController,
    OutlinerFlag, SelectionInspection, StudioContextAction, StudioRegion, ToolbarState,
    format_drag_feedback,
};
use dopesheet::time::{Tick, TickRange};
use dopesheet::transaction::{EditDelta, EditOp};
use dopesheet::view::{
    CurveIsolationMode, ExtrapolationVisibility, QuatGraphMode, TrackFilter, TrackKindFilter,
    ViewMode,
};
use dopesheet::{PayloadId, TrackId};
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
impl WasmStudio {
    // =========================================================================
    // 1. Toolbar State & Actions
    // =========================================================================

    pub fn toolbar_state_json(&self) -> String {
        let state = ToolbarState::from_session(self.workspace.session());
        let mut w = JsonWriter::with_capacity(384);
        w.begin_object();
        w.field_u32("tool_mode", u32::from(encode_tool_mode(state.tool_mode)));
        w.field_bool("snap_enabled", state.snap_enabled);
        w.field_u32(
            "extrapolation_visibility",
            match state.extrapolation_visibility {
                ExtrapolationVisibility::Hidden => 0,
                ExtrapolationVisibility::NonHoldOnly => 1,
                ExtrapolationVisibility::Always | _ => 2,
            },
        );
        w.field_u32(
            "quat_graph_mode",
            match state.quat_graph_mode {
                QuatGraphMode::ComponentsXyzw => 0,
                QuatGraphMode::AngularVelocityDeg => 1,
                QuatGraphMode::AngularVelocityRad | _ => 2,
            },
        );
        w.field_u32(
            "curve_isolation",
            match state.curve_isolation {
                CurveIsolationMode::Off => 0,
                CurveIsolationMode::SoloPinned => 1,
                CurveIsolationMode::DimUnpinned | _ => 2,
            },
        );
        w.field_bool("has_ghost_curves", state.has_ghost_curves);
        w.field_bool("ghost_curves_visible", state.ghost_curves_visible);
        w.field_bool("show_clip_warp_overlay", state.show_clip_warp_overlay);
        w.field_u32(
            "follow_mode",
            match state.follow_mode {
                PlayheadFollowMode::Page => 1,
                PlayheadFollowMode::Continuous => 2,
                _ => 0,
            },
        );
        w.field_bool("loop_enabled", state.loop_enabled);
        w.field_bool("retime_cage_enabled", state.retime_cage_enabled);
        w.field_u32(
            "view_mode",
            match state.view_mode {
                ViewMode::DopeSheet => 0,
                ViewMode::GraphEditor { .. } => 1,
                ViewMode::Split { .. } | _ => 2,
            },
        );
        w.field_u32("y_axis_mode", u32::from(self.y_axis_mode()));
        w.field_u32("ripple_preview_mode", u32::from(self.ripple_preview_mode()));
        w.field_u32(
            "ruler_mode",
            u32::from(encode_primary_ruler_mode(
                self.workspace.session().viewport.ruler_mode,
            )),
        );
        w.field_u32(
            "secondary_ruler_mode",
            u32::from(encode_secondary_ruler_mode(state.secondary_ruler_mode)),
        );
        w.field_u32(
            "auto_key_mode",
            match state.auto_key_mode {
                AutoKeyMode::ReplaceOnly => 1,
                AutoKeyMode::InsertOrReplace => 2,
                AutoKeyMode::Off | _ => 0,
            },
        );
        w.field_u32(
            "retime_pivot_mode",
            match state.retime_pivot_mode {
                RetimePivotMode::SelectionCenter => 1,
                RetimePivotMode::Playhead => 2,
                RetimePivotMode::Custom(_) => 3,
                _ => 0,
            },
        );
        w.key("retime_pivot_custom_tick");
        match state.retime_pivot_mode {
            RetimePivotMode::Custom(tick) => {
                let mut buf = StackLabel::<32>::new();
                let _ = core::fmt::Write::write_fmt(&mut buf, format_args!("{}", tick.0));
                w.str_val(buf.as_str());
            }
            _ => w.null(),
        }
        w.field_usize("pinned_curve_count", state.pinned_curve_count);
        w.field_usize(
            "pinned_row_count",
            self.workspace.session().pinned_rows.len(),
        );
        w.field_bool("can_undo", self.workspace.can_undo());
        w.field_bool("can_redo", self.workspace.can_redo());
        w.field_bool("can_process_selection", self.can_process_selection());
        w.field_usize("subsequence_depth", self.workspace.sequences().depth());
        w.end_object();
        w.into_string()
    }

    /// Executes a canonical Studio toolbar action:
    /// - `0`: `SetToolMode` (`arg`: `0..=6` = Select/Trim/Roll/Ripple/Razor/Slip/Slide)
    /// - `1`: `ToggleSnap`
    /// - `2`: Extrapolation (`arg` `0..=2` = Hidden/NonHoldOnly/Always, negative = cycle)
    /// - `3`: `SetQuatGraphMode` (`arg`: `0` = XYZW, `1` = Deg/s, `2` = Rad/s)
    /// - `4`: `CurveIsolation` (`arg` `0..=2` = Off/SoloPinned/DimUnpinned, negative = cycle)
    /// - `5`: `CaptureGhosts`
    /// - `6`: `ToggleGhosts`
    /// - `7`: `ClearGhosts`
    /// - `8`: `ToggleClipWarpOverlay`
    /// - `9`: `FollowMode` (`arg` `0..=2` = Off/Page/Continuous, negative = cycle)
    /// - `10`: `ToggleLoop`
    /// - `11`: `ToggleRetimeCage`
    /// - `12`: `SetViewMode` (`arg`: `0` = `DopeSheet`, `1` = Graph, `2` = Split; preserves `YAxisMode`)
    /// - `13`: `SetYAxisMode` (`arg`: `0` = Raw, `1` = Normalized, `2` = `GroupedByUnit`)
    pub fn apply_toolbar_action(&mut self, action_code: f64, arg: f64) -> Result<bool, JsValue> {
        self.mutate(|studio| match checked_u8(action_code)? {
            0 => {
                let mode = decode_tool_mode(checked_u8(arg)?)?;
                let prev = studio.workspace.session().tool_mode;
                if prev == mode {
                    return Ok(false);
                }
                let (host, pane) = studio.workspace.parts_mut();
                host.set_tool_mode(pane, mode).map_err(js_error)?;
                if prev == dopesheet::interaction::EditToolMode::Razor
                    && mode != dopesheet::interaction::EditToolMode::Razor
                {
                    studio.workspace.session_mut().clear_razor_preview();
                }
                Ok(true)
            }
            1 => {
                let s = studio.workspace.session_mut();
                let next = !(s.snap_config.enabled_time || s.snap_config.enabled_value);
                s.snap_config.enabled_time = next;
                s.snap_config.enabled_value = next;
                Ok(true)
            }
            2 => {
                let next = if arg.is_finite() && arg >= 0.0 {
                    match checked_u8(arg)? {
                        0 => ExtrapolationVisibility::Hidden,
                        1 => ExtrapolationVisibility::NonHoldOnly,
                        2 => ExtrapolationVisibility::Always,
                        _ => return Err(js_error("invalid extrapolation visibility")),
                    }
                } else {
                    match studio.workspace.session().viewport.extrapolation_visibility {
                        ExtrapolationVisibility::Always => ExtrapolationVisibility::NonHoldOnly,
                        ExtrapolationVisibility::NonHoldOnly => ExtrapolationVisibility::Hidden,
                        ExtrapolationVisibility::Hidden | _ => ExtrapolationVisibility::Always,
                    }
                };
                studio
                    .workspace
                    .mutate_viewport(|vp| vp.extrapolation_visibility = next)
                    .map_err(js_error)
            }
            3 => {
                let next = match checked_u8(arg)? {
                    0 => QuatGraphMode::ComponentsXyzw,
                    1 => QuatGraphMode::AngularVelocityDeg,
                    2 => QuatGraphMode::AngularVelocityRad,
                    _ => return Err(js_error("invalid quat graph mode")),
                };
                studio
                    .workspace
                    .mutate_viewport(|vp| vp.quat_graph_mode = next)
                    .map_err(js_error)
            }
            4 => {
                let next = if arg.is_finite() && arg >= 0.0 {
                    match checked_u8(arg)? {
                        0 => CurveIsolationMode::Off,
                        1 => CurveIsolationMode::SoloPinned,
                        2 => CurveIsolationMode::DimUnpinned,
                        _ => return Err(js_error("invalid curve isolation mode")),
                    }
                } else {
                    match studio.workspace.session().curve_isolation {
                        CurveIsolationMode::Off => CurveIsolationMode::SoloPinned,
                        CurveIsolationMode::SoloPinned => CurveIsolationMode::DimUnpinned,
                        CurveIsolationMode::DimUnpinned | _ => CurveIsolationMode::Off,
                    }
                };
                let (host, pane) = studio.workspace.parts_mut();
                host.set_curve_isolation(pane, next).map_err(js_error)?;
                Ok(true)
            }
            5 => {
                let tracks = collect_ghost_capture_tracks(studio);
                if tracks.is_empty() {
                    return Ok(false);
                }
                let (host, pane) = studio.workspace.parts_mut();
                let count = host.capture_ghost_curves(pane, &tracks).map_err(js_error)?;
                Ok(count > 0)
            }
            6 => {
                if studio.workspace.session().ghost_curves().is_empty() {
                    return Ok(false);
                }
                let (host, pane) = studio.workspace.parts_mut();
                let _ = host.toggle_ghost_curves(pane).map_err(js_error)?;
                Ok(true)
            }
            7 => {
                if studio.workspace.session().ghost_curves().is_empty() {
                    return Ok(false);
                }
                let (host, pane) = studio.workspace.parts_mut();
                host.clear_ghost_curves(pane).map_err(js_error)?;
                Ok(true)
            }
            8 => {
                let s = studio.workspace.session_mut();
                s.show_clip_warp_overlay = !s.show_clip_warp_overlay;
                Ok(true)
            }
            9 => {
                let next = if arg.is_finite() && arg >= 0.0 {
                    match checked_u8(arg)? {
                        0 => PlayheadFollowMode::Off,
                        1 => PlayheadFollowMode::Page,
                        2 => PlayheadFollowMode::Continuous,
                        _ => return Err(js_error("invalid follow mode")),
                    }
                } else {
                    match studio.workspace.session().follow_mode {
                        PlayheadFollowMode::Off => PlayheadFollowMode::Page,
                        PlayheadFollowMode::Page => PlayheadFollowMode::Continuous,
                        PlayheadFollowMode::Continuous | _ => PlayheadFollowMode::Off,
                    }
                };
                studio.workspace.session_mut().follow_mode = next;
                Ok(true)
            }
            10 => {
                let next = !studio.loop_enabled();
                studio.set_loop_enabled(next)?;
                Ok(true)
            }
            11 => {
                let next = !studio.retime_cage_enabled();
                studio.set_retime_cage_enabled(next)
            }
            12 => {
                let viewport = studio.workspace.session().viewport;
                let y_mode = current_y_axis_mode(viewport.mode);
                let next = match checked_u8(arg)? {
                    0 => ViewMode::DopeSheet,
                    1 => ViewMode::GraphEditor { y_mode },
                    2 => split_mode(viewport),
                    _ => return Err(js_error("invalid view mode")),
                };
                studio.workspace.set_view_mode(next).map_err(js_error)
            }
            13 => studio.set_y_axis_mode(arg),
            _ => Err(js_error("invalid toolbar action code")),
        })
    }

    // =========================================================================
    // 2. SubSequence Breadcrumb & Navigation
    // =========================================================================

    pub fn breadcrumb_json(&self) -> String {
        let model = BreadcrumbBarModel::from_nav_stack(self.workspace.sequences().nav_stack());
        let mut w = JsonWriter::with_capacity(256);
        w.begin_object();
        w.field_bool("is_nested", model.is_nested());
        w.field_bool("can_pop", model.can_pop());
        w.field_usize("depth", self.workspace.sequences().depth());
        w.field_u64_str(
            "active_doc_id",
            self.workspace.sequences().active_doc_id().0,
        );
        w.key("items");
        w.begin_array();
        for item in &model.items {
            w.begin_object();
            w.field_usize("depth", item.depth);
            w.field_u64_str("doc_id", item.doc_id.0);
            w.field_str("label", &item.label);
            w.end_object();
        }
        w.end_array();
        w.end_object();
        w.into_string()
    }

    pub fn drill_into_clip(
        &mut self,
        track_index: f64,
        track_gen: f64,
        clip_index: f64,
        clip_gen: f64,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let track = track_id(track_index, track_gen)?;
            let clip = clip_id(clip_index, clip_gen)?;
            let _ = studio.workspace.cancel_compound_edit();
            studio
                .workspace
                .drill_into_clip(track, clip)
                .map_err(js_error)?;
            studio.on_sequence_switched();
            Ok(true)
        })
    }

    pub fn pop_subsequence(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let _ = studio.workspace.cancel_compound_edit();
            let popped = studio.workspace.pop_subsequence().map_err(js_error)?;
            if popped.is_some() {
                studio.on_sequence_switched();
                Ok(true)
            } else {
                Ok(false)
            }
        })
    }

    pub fn pop_to_depth(&mut self, depth: f64) -> Result<usize, JsValue> {
        self.mutate(|studio| {
            let depth = checked_usize(depth)?;
            let _ = studio.workspace.cancel_compound_edit();
            let popped = studio.workspace.pop_to_depth(depth).map_err(js_error)?;
            if popped > 0 {
                studio.on_sequence_switched();
            }
            Ok(popped)
        })
    }

    // =========================================================================
    // 3. Outliner Chips, Inline Rename, Curve Pin, M/S/L Drag-Paint & Reparent
    // =========================================================================

    pub fn outliner_json(&self) -> String {
        let session = self.workspace.session();
        let chips = FilterChipState::from_filter(&session.track_filter);
        let stamp_token = format_stamp_token(self.workspace.stamp());
        let mut w = JsonWriter::with_capacity(420);
        w.begin_object();
        w.field_str("stamp_token", &stamp_token);
        w.field_u32("kind_mask", u32::from(chips.kind_mask.bits()));
        w.field_bool("has_modifiers_only", chips.has_modifiers_only);
        w.field_bool("animated_only", chips.animated_only);
        w.field_bool("selected_only", chips.selected_only);
        w.key("locked_filter");
        match chips.locked_filter {
            None => w.null(),
            Some(v) => w.bool_val(v),
        }
        w.field_str("name_query", &chips.name_query);
        w.field_usize("active_chip_count", chips.active_chip_count());
        w.field_bool("is_painting_flags", self.outliner.is_painting_flags());
        w.key("rename");
        w.begin_object();
        w.field_bool("active", self.inline_rename.is_active());
        if let Some(track) = self.inline_rename.active_track() {
            let raw = track.raw();
            w.field_u32("track_index", raw.index);
            w.field_u32("track_gen", raw.generation);
            w.field_str("buffer", self.inline_rename.buffer());
        } else {
            w.key("track_index");
            w.null();
            w.key("track_gen");
            w.null();
            w.field_str("buffer", "");
        }
        w.end_object();
        w.field_u32("focus_region", region_to_code(self.focus_ring.active));
        w.end_object();
        w.into_string()
    }

    /// Updates structured Outliner filter chips and query in one atomic viewport update.
    /// `locked_filter`: `-1` = All (`None`), `0` = Unlocked (`Some(false)`), `1` = Locked (`Some(true)`).
    pub fn set_filter_chips(
        &mut self,
        kind_mask: f64,
        has_modifiers: bool,
        locked_filter: f64,
        query: &str,
        animated_only: Option<bool>,
        selected_only: Option<bool>,
    ) -> Result<(), JsValue> {
        self.mutate(|studio| {
            let mask_bits = checked_u8(kind_mask)?;
            let locked = match checked_i32(locked_filter)? {
                -1 => None,
                0 => Some(false),
                1 => Some(true),
                _ => return Err(js_error("invalid locked_filter (-1, 0, or 1)")),
            };
            studio.cancel_interaction()?;
            studio.workspace.session_mut().viewport.scroll_y_px = 0.0;
            let prev = studio.workspace.session().track_filter.clone();
            let filter = TrackFilter {
                name_query: query.trim().into(),
                animated_only: animated_only.unwrap_or(prev.animated_only),
                selected_only: selected_only.unwrap_or(prev.selected_only),
                has_modifiers_only: has_modifiers,
                locked_filter: locked,
                kind_mask: TrackKindFilter::from_bits(mask_bits),
            };
            studio
                .workspace
                .set_track_filter(filter)
                .map_err(js_error)?;
            Ok(())
        })
    }

    pub fn begin_rename(&mut self, index: f64, generation: f64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let track = track_id(index, generation)?;
            let doc = studio.workspace.doc();
            Ok(studio.inline_rename.begin(doc, track))
        })
    }

    pub fn commit_rename(&mut self, stamp_token: &str, name: &str) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            if let Err(err) = validate_doc_stamp_token(stamp_token, studio.workspace.doc()) {
                studio.inline_rename.cancel();
                return Err(err);
            }
            studio.inline_rename.set_buffer(name);
            let delta = match studio.inline_rename.commit(studio.workspace.doc()) {
                Ok(delta) => delta,
                Err(err) => {
                    studio.inline_rename.cancel();
                    return Err(js_error(err));
                }
            };
            if let Some(delta) = delta {
                Ok(studio
                    .workspace
                    .apply_edit(&delta, "Rename track")
                    .map_err(js_error)?
                    .is_some())
            } else {
                Ok(false)
            }
        })
    }

    pub fn cancel_rename(&mut self) -> bool {
        self.inline_rename.cancel()
    }

    pub fn toggle_pin_curve(&mut self, index: f64, generation: f64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let track = track_id(index, generation)?;
            let (host, pane) = studio.workspace.parts_mut();
            host.toggle_pin_curve(pane, track).map_err(js_error)
        })
    }

    pub fn toggle_ruler_pinned(
        &mut self,
        stamp_token: &str,
        index: f64,
        generation: f64,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            validate_doc_stamp_token(stamp_token, studio.workspace.doc())?;
            let track = track_id(index, generation)?;
            let delta = OutlinerController::plan_toggle_ruler_pinned(studio.workspace.doc(), track)
                .map_err(js_error)?;
            if let Some(delta) = delta {
                Ok(studio
                    .workspace
                    .apply_edit(&delta, "Toggle ruler pin")
                    .map_err(js_error)?
                    .is_some())
            } else {
                Ok(false)
            }
        })
    }

    /// Starts an Outliner M/S/L Drag-Paint batch (`flag`: `0` = Mute, `1` = Solo, `2` = Lock).
    pub fn begin_flag_paint(
        &mut self,
        index: f64,
        generation: f64,
        flag: f64,
        target_value: bool,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let track = track_id(index, generation)?;
            let flag = decode_outliner_flag(checked_u8(flag)?)?;
            studio
                .outliner
                .begin_flag_paint(studio.workspace.doc(), track, flag, target_value);
            Ok(studio.outliner.is_painting_flags())
        })
    }

    pub fn paint_visit_track(&mut self, index: f64, generation: f64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let track = track_id(index, generation)?;
            Ok(studio
                .outliner
                .paint_visit_track(studio.workspace.doc(), track))
        })
    }

    pub fn finish_flag_paint(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let outcome = studio
                .outliner
                .finish_flag_paint(studio.workspace.doc())
                .map_err(js_error)?;
            Ok(studio
                .workspace
                .apply_outcome(outcome, "Paint track flags")
                .map_err(js_error)?
                .is_some())
        })
    }

    pub fn cancel_flag_paint(&mut self) -> bool {
        self.outliner.cancel_flag_paint()
    }

    pub fn begin_reparent_drag(&mut self, index: f64, generation: f64) -> Result<(), JsValue> {
        let track = track_id(index, generation)?;
        self.outliner.begin_reparent_drag(track);
        Ok(())
    }

    /// Finishes an Outliner 3-zone reparent drop (`zone`: `0` = Above, `1` = `InsideGroup`, `2` = Below).
    pub fn finish_reparent_drop(
        &mut self,
        stamp_token: &str,
        target_index: f64,
        target_gen: f64,
        zone: f64,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            validate_doc_stamp_token(stamp_token, studio.workspace.doc())?;
            let target = track_id(target_index, target_gen)?;
            let zone = match checked_u8(zone)? {
                0 => DropZone::Above,
                1 => DropZone::InsideGroup,
                2 => DropZone::Below,
                _ => return Err(js_error("invalid drop zone")),
            };
            let outcome = studio
                .outliner
                .finish_reparent_drop(studio.workspace.doc(), target, zone)
                .map_err(js_error)?;
            Ok(studio
                .workspace
                .apply_outcome(outcome, "Reparent track")
                .map_err(js_error)?
                .is_some())
        })
    }

    pub fn cancel_reparent_drag(&mut self) -> bool {
        self.outliner.cancel_reparent_drag()
    }

    // =========================================================================
    // 4. Inspector Query & Actions (Compound RGBA/Vec3/Euler, Quat, Discrete, Marker, Clip)
    // =========================================================================

    pub fn inspector_json(&self) -> String {
        let doc = self.workspace.doc();
        let session = self.workspace.session();
        let selection = &session.selection;
        let inspection = InspectorModel::inspect(doc, selection);
        let fallback_tick = session.playback().playhead().floor_tick();
        let compound = InspectorModel::inspect_compound(doc, selection, fallback_tick);
        let primary_track = selection
            .primary_key()
            .map(|(t, _)| t)
            .or_else(|| selection.primary_track());
        let discrete = primary_track.and_then(|t| InspectorModel::inspect_discrete_track(doc, t));
        let quat = primary_track.and_then(|t| InspectorModel::inspect_quat_track(doc, t));
        let stamp_token = format_stamp_token(self.workspace.stamp());
        let selection_token = format_selection_token(selection);
        let timebase = doc.timebase();
        let ruler_mode = session.viewport.ruler_mode;

        let mut w = JsonWriter::with_capacity(1024);
        w.begin_object();
        w.field_str("stamp_token", &stamp_token);
        w.field_str("selection_token", &selection_token);
        w.field_bool(
            "compound_edit_active",
            self.workspace.active_compound_edit(),
        );

        // Drag feedback capsule text (formatted via canonical `dopesheet::studio::format_drag_feedback`)
        w.key("drag_feedback_hud");
        if let Some(fb) = session.active_drag_feedback() {
            let capsule = format_drag_feedback(doc, &session.viewport, fb);
            w.begin_object();
            w.field_str("title", capsule.title.as_str());
            let detail = capsule.detail.as_str();
            w.field_opt_str("detail", (!detail.is_empty()).then_some(detail));
            w.field_f32("anchor_x", capsule.anchor_px[0]);
            w.field_f32("anchor_y", capsule.anchor_px[1]);
            w.field_u32(
                "tone",
                match capsule.tone {
                    dopesheet::studio::FeedbackTone::Neutral => 0,
                    dopesheet::studio::FeedbackTone::Accent => 1,
                    dopesheet::studio::FeedbackTone::Warning => 2,
                    dopesheet::studio::FeedbackTone::ConstraintWall => 3,
                },
            );
            w.end_object();
        } else {
            w.null();
        }

        // Primary track summary
        w.key("primary_track");
        if let Some(tid) = primary_track
            && let Some(entry) = doc.track(tid)
        {
            let raw = tid.raw();
            w.begin_object();
            w.field_u32("index", raw.index);
            w.field_u32("gen", raw.generation);
            w.field_str("name", &entry.properties().name);
            w.field_bool(
                "ruler_pinned",
                entry
                    .properties()
                    .flags
                    .contains(dopesheet::model::TrackFlags::RULER_PINNED),
            );
            w.field_bool("curve_pinned", session.pinned_curves.contains(&tid));
            w.end_object();
        } else {
            w.null();
        }

        // Homogeneous / mixed selection summary
        w.key("selection");
        w.begin_object();
        match inspection {
            SelectionInspection::Empty => {
                w.field_str("kind", "empty");
            }
            SelectionInspection::Keys(k) => {
                w.field_str("kind", "keys");
                w.field_usize("count", k.count);
                w.field_usize("editable_count", k.editable_count);
                w.field_usize("curve_key_count", k.curve_key_count);
                write_field_tick(&mut w, "tick", k.tick, timebase, ruler_mode);
                write_field_f64(&mut w, "value", k.value);
                write_field_u32(&mut w, "interpolation", k.interpolation, |i| match i {
                    Interpolation::Constant => 0,
                    Interpolation::Linear => 1,
                    Interpolation::CubicBezier => 2,
                    Interpolation::Easing(_) => 3,
                });
                write_field_u32(&mut w, "tangent_mode", k.tangent_mode, |m| match m {
                    TangentMode::AutoClamped => 0,
                    TangentMode::Auto => 1,
                    TangentMode::Vector => 2,
                    TangentMode::Aligned => 3,
                    TangentMode::Free => 4,
                });
                write_field_u32(&mut w, "key_type", k.key_type, |kt| u32::from(kt.as_u8()));
                write_field_bool(&mut w, "weighted", k.weighted);
                write_field_bool(&mut w, "mirrored_weight", k.mirrored_weight);
                w.field_bool("is_quat", k.is_quat);
                write_field_u32(&mut w, "quat_interp", k.quat_interp, |q| match q {
                    QuatInterp::Constant => 0,
                    QuatInterp::Slerp => 1,
                    QuatInterp::Squad => 2,
                    QuatInterp::CubicHermite => 3,
                });
                w.field_bool("is_discrete", k.is_discrete);
                write_field_u64_str(&mut w, "discrete_payload", k.discrete_payload, |p| p.0);
            }
            SelectionInspection::Clips(c) => {
                w.field_str("kind", "clips");
                w.field_usize("count", c.count);
                w.field_usize("editable_count", c.editable_count);
                write_field_tick(&mut w, "start", c.start, timebase, ruler_mode);
                write_field_tick(&mut w, "duration", c.duration, timebase, ruler_mode);
                write_field_tick(&mut w, "fade_in", c.fade_in, timebase, ruler_mode);
                write_field_tick(&mut w, "fade_out", c.fade_out, timebase, ruler_mode);
                w.field_bool("has_curve_warp", c.has_curve_warp);
                write_field_tick(&mut w, "source_in", c.source_in, timebase, ruler_mode);
                w.field_bool("has_media_bounds", c.has_media_bounds);
                if let Some(&cid) = selection.clips.first() {
                    let raw = cid.raw();
                    w.field_u32("primary_clip_index", raw.index);
                    w.field_u32("primary_clip_gen", raw.generation);
                    if let Some(track) = doc.clip_owner(cid) {
                        let traw = track.raw();
                        w.field_u32("primary_track_index", traw.index);
                        w.field_u32("primary_track_gen", traw.generation);
                    }
                    let has_subseq = doc.clip(cid).is_some_and(|clip| {
                        self.workspace
                            .sequences()
                            .resolve_binding(doc.doc_id(), clip.payload)
                            .is_some()
                    });
                    w.field_bool("is_subsequence", has_subseq);
                }
            }
            SelectionInspection::Markers(m) => {
                w.field_str("kind", "markers");
                w.field_usize("count", m.count);
                w.field_usize("editable_count", m.editable_count);
                write_field_tick(&mut w, "start", m.start, timebase, ruler_mode);
                write_field_tick(&mut w, "duration", m.duration, timebase, ruler_mode);
                write_field_u32(&mut w, "color_token", m.color_token, |v| v);
                w.field_bool("is_range", m.is_range);
                if let Some(&mid) = selection.markers.first()
                    && let Some(marker) = doc.marker(mid)
                {
                    let mraw = mid.raw();
                    w.field_u32("primary_marker_index", mraw.index);
                    w.field_u32("primary_marker_gen", mraw.generation);
                    w.field_str("label", &marker.label);
                }
            }
            SelectionInspection::Tracks {
                count,
                editable_count,
            } => {
                w.field_str("kind", "tracks");
                w.field_usize("count", count);
                w.field_usize("editable_count", editable_count);
            }
            SelectionInspection::MixedKind {
                keys,
                clips,
                markers,
                tracks,
            } => {
                w.field_str("kind", "mixed");
                w.field_usize("keys", keys);
                w.field_usize("clips", clips);
                w.field_usize("markers", markers);
                w.field_usize("tracks", tracks);
            }
        }
        w.end_object();

        // Compound channel group (ColorRgba / Vec2 / Vec3 / Vec4 / Euler)
        w.key("compound");
        if let Some(cmp) = compound {
            let graw = cmp.group_id.raw();
            w.begin_object();
            w.field_u32("group_index", graw.index);
            w.field_u32("group_gen", graw.generation);
            w.field_str("kind_label", cmp.kind_label);
            w.field_i64_str("tick", cmp.tick.0);
            w.field_bool("uses_fallback_tick", selection.primary_key().is_none());
            w.field_bool("is_color_rgba", cmp.is_color_rgba);
            w.field_bool("is_euler", cmp.is_euler);
            w.key("authored_values");
            w.begin_array();
            for &v in &cmp.authored_values {
                w.f64_val(v);
            }
            w.end_array();
            w.key("evaluated_values");
            w.begin_array();
            for &v in &cmp.evaluated_values {
                w.f64_val(v);
            }
            w.end_array();
            w.key("track_names");
            w.begin_array();
            for &tid in &cmp.track_ids {
                let name = doc
                    .track(tid)
                    .map_or("", |entry| entry.properties().name.as_str());
                w.str_val(name);
            }
            w.end_array();
            w.end_object();
        } else {
            w.null();
        }

        // Discrete track metadata & enum/bool options
        w.key("discrete");
        if let Some(disc) = discrete {
            let raw = disc.track_id.raw();
            w.begin_object();
            w.field_u32("track_index", raw.index);
            w.field_u32("track_gen", raw.generation);
            w.field_u32(
                "kind",
                match disc.kind {
                    DiscreteKind::Opaque => 0,
                    DiscreteKind::Bool => 1,
                    DiscreteKind::Enum => 2,
                    DiscreteKind::String => 3,
                },
            );
            w.key("entries");
            w.begin_array();
            for (k, meta) in &disc.meta_entries {
                let pid = match *k {
                    PayloadMetaKey::Global(p) | PayloadMetaKey::Track(_, p) => p.0,
                };
                w.begin_object();
                w.field_u64_str("payload", pid);
                w.field_str("label", &meta.label);
                w.field_u32("color_token", meta.color_token);
                w.end_object();
            }
            w.end_array();
            w.end_object();
        } else {
            w.null();
        }

        // Quaternion track discontinuity diagnostics
        w.key("quat");
        if let Some(q) = quat {
            let raw = q.track_id.raw();
            w.begin_object();
            w.field_u32("track_index", raw.index);
            w.field_u32("track_gen", raw.generation);
            w.field_usize("discontinuity_count", q.discontinuity_count);
            w.field_bool(
                "has_cubic_hermite_opposite_hemisphere",
                q.has_cubic_hermite_opposite_hemisphere,
            );
            w.end_object();
        } else {
            w.null();
        }

        w.end_object();
        w.into_string()
    }

    /// One-shot validated compound inspector apply (RGBA / Vec3 / Euler).
    pub fn apply_inspector_compound(
        &mut self,
        stamp_token: &str,
        group_index: f64,
        group_gen: f64,
        values: &[f64],
        dirty_mask: f64,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            validate_doc_stamp_token(stamp_token, studio.workspace.doc())?;
            let group_id = channel_group_id(group_index, group_gen)?;
            let mask = checked_u8(dirty_mask)?;
            let fallback_tick = studio
                .workspace
                .session()
                .playback()
                .playhead()
                .floor_tick();
            let snap = InspectorModel::inspect_compound(
                studio.workspace.doc(),
                &studio.workspace.session().selection,
                fallback_tick,
            )
            .filter(|s| s.group_id == group_id)
            .ok_or_else(|| js_error("compound group no longer matches active selection"))?;
            let outcome = InspectorModel::plan_set_compound_values_masked(
                studio.workspace.doc(),
                &snap,
                values,
                mask,
            )
            .map_err(js_error)?;
            Ok(studio
                .workspace
                .apply_outcome(outcome, "Edit compound channel")
                .map_err(js_error)?
                .is_some())
        })
    }

    /// Begins a host-managed live-preview compound edit session (RGBA picker / XYZ scrubber:
    /// Begin -> Live -> 1 Undo!).
    pub fn begin_compound_edit(
        &mut self,
        stamp_token: &str,
        group_index: f64,
        group_gen: f64,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            validate_doc_stamp_token(stamp_token, studio.workspace.doc())?;
            let group_id = channel_group_id(group_index, group_gen)?;
            let fallback_tick = studio
                .workspace
                .session()
                .playback()
                .playhead()
                .floor_tick();
            let snap = InspectorModel::inspect_compound(
                studio.workspace.doc(),
                &studio.workspace.session().selection,
                fallback_tick,
            )
            .filter(|s| s.group_id == group_id)
            .ok_or_else(|| js_error("compound group not active"))?;
            studio
                .workspace
                .begin_compound_edit(&snap)
                .map_err(js_error)?;
            Ok(true)
        })
    }

    pub fn update_compound_edit(
        &mut self,
        values: &[f64],
        dirty_mask: f64,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let mask = checked_u8(dirty_mask)?;
            if !studio.workspace.active_compound_edit() {
                return Ok(false);
            }
            studio
                .workspace
                .update_compound_edit(values, mask)
                .map_err(js_error)
        })
    }

    pub fn commit_compound_edit(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            if !studio.workspace.active_compound_edit() {
                return Ok(false);
            }
            Ok(studio
                .workspace
                .commit_compound_edit("Edit compound channel")
                .map_err(js_error)?
                .is_some())
        })
    }

    pub fn cancel_compound_edit(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| studio.workspace.cancel_compound_edit().map_err(js_error))
    }

    pub fn align_quat_hemispheres(
        &mut self,
        stamp_token: &str,
        index: f64,
        generation: f64,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            validate_doc_stamp_token(stamp_token, studio.workspace.doc())?;
            let track = track_id(index, generation)?;
            let delta =
                plan_align_quat_hemispheres(studio.workspace.doc(), track).map_err(js_error)?;
            if delta.forward_ops.is_empty() {
                return Ok(false);
            }
            Ok(studio
                .workspace
                .apply_edit(&delta, "Align quaternion hemispheres")
                .map_err(js_error)?
                .is_some())
        })
    }

    pub fn euler_filter(
        &mut self,
        stamp_token: &str,
        group_index: Option<f64>,
        group_gen: Option<f64>,
        coupled: bool,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            validate_doc_stamp_token(stamp_token, studio.workspace.doc())?;
            let doc = studio.workspace.doc();
            let euler = match (group_index, group_gen) {
                (Some(gi), Some(gg)) => {
                    let gid = channel_group_id(gi, gg)?;
                    match doc.channel_group(gid) {
                        Some(&ChannelGroup::Euler {
                            tracks,
                            order,
                            unit,
                        }) => (tracks, order, unit),
                        _ => return Err(js_error("channel group is not an Euler group")),
                    }
                }
                (None, None) => {
                    let sel = &studio.workspace.session().selection;
                    let primary = sel
                        .primary_key()
                        .map(|(t, _)| t)
                        .or_else(|| sel.primary_track());
                    primary
                        .and_then(|t| find_euler_group(doc, t))
                        .ok_or_else(|| js_error("selected track is not an Euler channel group"))?
                }
                _ => return Err(js_error("expected both group_index and group_gen")),
            };
            let delta = plan_euler_filter(
                doc,
                euler.0,
                EulerFilterOptions {
                    unit: euler.2,
                    try_coupled_branch_flip: coupled,
                    rotation_order: Some(euler.1),
                },
            )
            .map_err(js_error)?;
            if delta.forward_ops.is_empty() {
                return Ok(false);
            }
            Ok(studio
                .workspace
                .apply_edit(&delta, "Euler discontinuity filter")
                .map_err(js_error)?
                .is_some())
        })
    }

    pub fn set_key_type(&mut self, stamp_token: &str, key_type: f64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            validate_doc_stamp_token(stamp_token, studio.workspace.doc())?;
            let kt = KeyframeType::from_u8(checked_u8(key_type)?)
                .ok_or_else(|| js_error("invalid keyframe type"))?;
            let keys = studio.workspace.session().selection.keys.clone();
            if keys.is_empty() {
                return Ok(false);
            }
            let delta = plan_set_key_types(studio.workspace.doc(), &keys, kt).map_err(js_error)?;
            if delta.forward_ops.is_empty() {
                return Ok(false);
            }
            Ok(studio
                .workspace
                .apply_edit(&delta, "Set keyframe type")
                .map_err(js_error)?
                .is_some())
        })
    }

    /// Tangent & interpolation authoring ops on selected scalar keys:
    /// - `0`: `BreakTangents`
    /// - `1`: `UnifyTangents`
    /// - `2`: `FlattenTangents`
    /// - `3`: `SetTangentWeighted` (`arg0 != 0` = weighted, `arg1 != 0` = mirrored)
    /// - `4`: `SetTangentMode` (`arg0`: `0..=4` = AutoClamped/Auto/Vector/Aligned/Free)
    /// - `5`: `SetInterpolation` (`arg0`: `0` = Constant, `1` = Linear, `2` = `CubicBezier`)
    pub fn tangent_op(
        &mut self,
        stamp_token: &str,
        op_code: f64,
        arg0: f64,
        arg1: f64,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            validate_doc_stamp_token(stamp_token, studio.workspace.doc())?;
            let keys = studio.workspace.session().selection.keys.clone();
            if keys.is_empty() {
                return Ok(false);
            }
            let doc = studio.workspace.doc();
            match checked_u8(op_code)? {
                0 => {
                    let delta = plan_break_tangents(doc, &keys).map_err(js_error)?;
                    apply_nonempty_delta(studio, &delta, "Break tangents")
                }
                1 => {
                    let delta = plan_unify_tangents(doc, &keys).map_err(js_error)?;
                    apply_nonempty_delta(studio, &delta, "Unify tangents")
                }
                2 => {
                    let delta = plan_flatten_tangents(doc, &keys).map_err(js_error)?;
                    apply_nonempty_delta(studio, &delta, "Flatten tangents")
                }
                3 => {
                    let weighted = arg0 != 0.0;
                    let mirrored = arg1 != 0.0;
                    let delta = plan_set_tangent_weighted(doc, &keys, weighted, mirrored)
                        .map_err(js_error)?;
                    apply_nonempty_delta(studio, &delta, "Set tangent weighting")
                }
                4 => {
                    let mode = match checked_u8(arg0)? {
                        0 => TangentMode::AutoClamped,
                        1 => TangentMode::Auto,
                        2 => TangentMode::Vector,
                        3 => TangentMode::Aligned,
                        4 => TangentMode::Free,
                        _ => return Err(js_error("invalid tangent mode")),
                    };
                    let sel = studio.workspace.session().selection.clone();
                    let outcome = plan_set_key_tangents(doc, &sel, None, Some(mode), true)
                        .map_err(js_error)?;
                    Ok(studio
                        .workspace
                        .apply_outcome(outcome, "Set tangent mode")
                        .map_err(js_error)?
                        .is_some())
                }
                5 => {
                    let interp = match checked_u8(arg0)? {
                        0 => Interpolation::Constant,
                        1 => Interpolation::Linear,
                        2 => Interpolation::CubicBezier,
                        _ => return Err(js_error("invalid interpolation mode")),
                    };
                    let sel = studio.workspace.session().selection.clone();
                    let outcome = plan_set_key_tangents(doc, &sel, Some(interp), None, true)
                        .map_err(js_error)?;
                    Ok(studio
                        .workspace
                        .apply_outcome(outcome, "Set interpolation")
                        .map_err(js_error)?
                        .is_some())
                }
                _ => Err(js_error("invalid tangent op code")),
            }
        })
    }

    pub fn enable_clip_warp_curve(
        &mut self,
        stamp_token: &str,
        clip_index: f64,
        clip_gen: f64,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            validate_doc_stamp_token(stamp_token, studio.workspace.doc())?;
            let cid = clip_id(clip_index, clip_gen)?;
            let delta = plan_enable_clip_time_warp_curve(
                studio.workspace.doc(),
                cid,
                TimeWarpConvertPolicy::Approximate,
            )
            .map_err(js_error)?;
            apply_nonempty_delta(studio, &delta, "Enable clip TimeWarp curve")
        })
    }

    /// Updates discrete payload IDs on selected discrete keys bound to `(track_index, track_gen)`
    /// and the rendered `selection_token` (encoded as decimal string).
    pub fn set_discrete_payload(
        &mut self,
        stamp_token: &str,
        selection_token: &str,
        track_index: f64,
        track_gen: f64,
        payload_str: &str,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            validate_doc_stamp_token(stamp_token, studio.workspace.doc())?;
            validate_selection_token(selection_token, &studio.workspace.session().selection)?;
            let target_track = track_id(track_index, track_gen)?;
            let payload = PayloadId(
                payload_str
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| js_error("invalid payload id"))?,
            );
            let doc = studio.workspace.doc();
            let keys = studio.workspace.session().selection.keys.clone();
            let mut matched_target = false;
            let mut ops = Vec::new();
            let mut dirty = Vec::new();
            for (tid, kid) in keys {
                if tid != target_track {
                    continue;
                }
                let Some(entry) = doc.track(tid) else {
                    continue;
                };
                let TrackKind::Discrete(disc) = entry.kind() else {
                    continue;
                };
                doc.ensure_track_editable(tid).map_err(js_error)?;
                let Some(idx) = disc.dense_index(kid) else {
                    continue;
                };
                matched_target = true;
                if disc.payloads()[idx] == payload {
                    continue;
                }
                let tick = disc.times()[idx];
                ops.push(EditOp::UpdateDiscreteKey {
                    track: tid,
                    id: kid,
                    tick,
                    payload,
                });
                if !dirty.contains(&tid) {
                    dirty.push(tid);
                }
            }
            if !matched_target {
                return Err(js_error(
                    "discrete target no longer matches active selection",
                ));
            }
            if ops.is_empty() {
                return Ok(false);
            }
            let mut delta = EditDelta::new(doc, ops);
            delta.dirty_tracks = dirty;
            apply_nonempty_delta(studio, &delta, "Set discrete state")
        })
    }

    /// Updates duration (decimal ticks string, or empty to leave unchanged) and color token on
    /// selected markers bound to `(marker_index, marker_gen)` and the rendered `selection_token`.
    pub fn set_marker_properties(
        &mut self,
        stamp_token: &str,
        selection_token: &str,
        marker_index: f64,
        marker_gen: f64,
        duration_ticks_str: &str,
        color_token: f64,
    ) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            validate_doc_stamp_token(stamp_token, studio.workspace.doc())?;
            validate_selection_token(selection_token, &studio.workspace.session().selection)?;
            let target_marker = marker_id(marker_index, marker_gen)?;
            let markers = studio.workspace.session().selection.markers.clone();
            if !markers.contains(&target_marker) {
                return Err(js_error("marker target no longer matches active selection"));
            }
            let new_dur = if duration_ticks_str.trim().is_empty() {
                None
            } else {
                let raw = duration_ticks_str
                    .trim()
                    .parse::<i64>()
                    .map_err(|_| js_error("invalid duration ticks"))?;
                if raw < 0 {
                    return Err(js_error("marker duration must be non-negative"));
                }
                Some(Tick(raw))
            };
            let new_color = if color_token.is_finite() && color_token >= 0.0 {
                Some(checked_u32(color_token)?)
            } else {
                None
            };
            let doc = studio.workspace.doc();
            let mut ops = Vec::new();
            let mut dirty = Vec::new();
            for mid in markers {
                let Some(mut marker) = doc.marker(mid).cloned() else {
                    continue;
                };
                let Some(tid) = doc.marker_owner(mid) else {
                    continue;
                };
                doc.ensure_track_editable(tid).map_err(js_error)?;
                let mut changed = false;
                if let Some(dur) = new_dur
                    && marker.range.duration() != dur
                {
                    marker.range =
                        TickRange::try_new(marker.range.start(), dur).map_err(js_error)?;
                    changed = true;
                }
                if let Some(tok) = new_color
                    && marker.color_token != tok
                {
                    marker.color_token = tok;
                    changed = true;
                }
                if changed {
                    ops.push(EditOp::ReplaceMarker {
                        track: tid,
                        id: mid,
                        marker,
                    });
                    if !dirty.contains(&tid) {
                        dirty.push(tid);
                    }
                }
            }
            if ops.is_empty() {
                return Ok(false);
            }
            let mut delta = EditDelta::new(doc, ops);
            delta.dirty_tracks = dirty;
            apply_nonempty_delta(studio, &delta, "Edit marker")
        })
    }

    // --- Interactive Curve Sculpt (Local Preview Lease) ---

    /// Begins an interactive Curve Sculpt session:
    /// `0` = `BreakdownSelection`, `1` = `BlendToNeighbor`, `2` = `PushPull`, `3` = `BlendToDefault`.
    pub fn begin_curve_sculpt(&mut self, mode: f64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let mode = match checked_u8(mode)? {
                0 => CurveSculptMode::BreakdownSelection,
                1 => CurveSculptMode::BlendToNeighbor,
                2 => CurveSculptMode::PushPull,
                3 => CurveSculptMode::BlendToDefault,
                _ => return Err(js_error("invalid curve sculpt mode")),
            };
            studio.workspace.begin_curve_sculpt(mode).map_err(js_error)
        })
    }

    pub fn update_curve_sculpt(&mut self, factor: f64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            studio
                .workspace
                .update_curve_sculpt(factor)
                .map_err(js_error)
        })
    }

    pub fn commit_curve_sculpt(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            Ok(studio
                .workspace
                .commit_curve_sculpt()
                .map_err(js_error)?
                .is_some())
        })
    }

    pub fn cancel_curve_sculpt(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| studio.workspace.cancel_curve_sculpt().map_err(js_error))
    }

    // --- Interactive Keyframe TimeExtend (Local Preview Lease) ---

    /// Begins a live keyframe `TimeExtend` gesture: `side_code`: `0` = `Left`, `1` = `Right`.
    pub fn begin_time_extend(&mut self, side_code: f64, pivot_tick: i64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let side = match checked_u8(side_code)? {
                0 => TimeExtendSide::Left,
                1 => TimeExtendSide::Right,
                _ => return Err(js_error("invalid time extend side")),
            };
            studio
                .workspace
                .begin_time_extend(side, Tick(pivot_tick))
                .map_err(js_error)
        })
    }

    pub fn update_time_extend(&mut self, delta_ticks: i64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            studio
                .workspace
                .update_time_extend(delta_ticks)
                .map_err(js_error)
        })
    }

    pub fn commit_time_extend(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            Ok(studio
                .workspace
                .commit_time_extend()
                .map_err(js_error)?
                .is_some())
        })
    }

    pub fn cancel_time_extend(&mut self) -> Result<bool, JsValue> {
        self.mutate(|studio| studio.workspace.cancel_time_extend().map_err(js_error))
    }

    // =========================================================================
    // 5. Context Menu Query & Validated Execution
    // =========================================================================

    pub fn context_menu_json(&mut self, x_px: f32, y_px: f32) -> Result<String, JsValue> {
        if !x_px.is_finite() || !y_px.is_finite() {
            return Err(js_error("invalid context menu coordinates"));
        }
        let doc = self.workspace.doc();
        let session = self.workspace.session();
        let target = self
            .context_menu
            .lock_target(doc, session, (x_px, y_px))
            .map_err(js_error)?;
        let stamp_token = format_stamp_token(target.stamp);
        let kind = target.kind;
        let kind_str = match kind {
            dopesheet::studio::ContextKind::Key => "key",
            dopesheet::studio::ContextKind::TangentHandle => "tangent_handle",
            dopesheet::studio::ContextKind::CurveSegment => "curve_segment",
            dopesheet::studio::ContextKind::Clip => "clip",
            dopesheet::studio::ContextKind::ClipFade => "clip_fade",
            dopesheet::studio::ContextKind::Marker => "marker",
            dopesheet::studio::ContextKind::SummaryKey => "summary_key",
            dopesheet::studio::ContextKind::TrackRow => "track_row",
            dopesheet::studio::ContextKind::Empty => "empty",
        };
        let entries = self.context_menu.build_menu_entries(doc, session, kind);
        self.context_menu_actions.clear();

        let mut w = JsonWriter::with_capacity(1024);
        w.begin_object();
        w.field_str("stamp_token", &stamp_token);
        w.field_str("kind", kind_str);
        w.key("entries");
        write_menu_entries(&mut w, &entries, &mut self.context_menu_actions);
        w.end_object();
        Ok(w.into_string())
    }

    pub fn execute_context_action(
        &mut self,
        stamp_token: &str,
        action_id: f64,
        _arg: f64,
    ) -> Result<String, JsValue> {
        self.mutate(|studio| {
            validate_doc_stamp_token(stamp_token, studio.workspace.doc())?;
            let idx = checked_usize(action_id)?;
            let action = *studio
                .context_menu_actions
                .get(idx)
                .ok_or_else(|| js_error("unknown context menu action_id"))?;
            let clipboard = studio.workspace.clipboard().cloned();
            let plan = {
                let menu = &studio.context_menu;
                studio
                    .workspace
                    .with_session_and_doc(|session, doc| {
                        menu.execute_action(doc, session, clipboard.as_ref(), action)
                    })
                    .map_err(js_error)?
            };

            let mut w = JsonWriter::with_capacity(128);
            w.begin_object();
            match plan {
                ContextExecutionPlan::NoChange => {
                    w.field_str("kind", "no_change");
                }
                ContextExecutionPlan::SessionOnly => {
                    let _ = studio.workspace.with_session_and_doc(
                        dopesheet::interaction::TimelineSession::reconcile_viewport,
                    );
                    w.field_str("kind", "session");
                }
                ContextExecutionPlan::Copied(clip) => {
                    studio.workspace.set_clipboard(Some(clip));
                    w.field_str("kind", "copied");
                }
                ContextExecutionPlan::Edit { delta, label } => {
                    let _ = studio.workspace.cancel_compound_edit();
                    let applied = studio
                        .workspace
                        .apply_edit(&delta, label)
                        .map_err(js_error)?
                        .is_some();
                    w.field_str("kind", if applied { "edit" } else { "no_change" });
                    w.field_str("label", label);
                }
                ContextExecutionPlan::BeginRename(track) => {
                    studio.inline_rename.begin(studio.workspace.doc(), track);
                    let raw = track.raw();
                    w.field_str("kind", "begin_rename");
                    w.field_u32("track_index", raw.index);
                    w.field_u32("track_gen", raw.generation);
                }
                ContextExecutionPlan::DrillIntoClip(cid) => {
                    let _ = studio.workspace.cancel_compound_edit();
                    let track = studio
                        .workspace
                        .doc()
                        .clip_owner(cid)
                        .ok_or_else(|| js_error("clip missing"))?;
                    studio
                        .workspace
                        .drill_into_clip(track, cid)
                        .map_err(js_error)?;
                    studio.on_sequence_switched();
                    w.field_str("kind", "drill_into_clip");
                }
            }
            w.end_object();
            studio.context_menu.clear();
            studio.context_menu_actions.clear();
            Ok(w.into_string())
        })
    }

    pub fn close_context_menu(&mut self) {
        self.context_menu.clear();
        self.context_menu_actions.clear();
    }

    // =========================================================================
    // 6. History Panel & Validated Jump
    // =========================================================================

    pub fn history_json(&self, max_entries: Option<f64>) -> String {
        let cap = max_entries
            .and_then(|v| checked_usize(v).ok())
            .unwrap_or(64);
        let model = HistoryPanelModel::from_history(self.workspace.history(), cap);
        let mut w = JsonWriter::with_capacity(512);
        w.begin_object();
        w.field_usize("current_position", model.current_position);
        w.field_usize("total_entries", model.total_entries);
        w.field_bool("can_undo", model.can_undo);
        w.field_bool("can_redo", model.can_redo);
        w.field_opt_str("undo_label", model.undo_label());
        w.field_opt_str("redo_label", model.redo_label());
        w.key("jump_stamp_token");
        if let Some(stamp) = model.jump_stamp {
            w.str_val(&format_history_jump_stamp_token(stamp));
        } else {
            w.null();
        }
        w.key("entries");
        w.begin_array();
        for entry in &model.entries {
            w.begin_object();
            w.field_usize("index", entry.index);
            w.field_str("label", &entry.label);
            w.field_bool("is_current", entry.is_current);
            w.field_bool("is_redo", entry.is_redo);
            w.end_object();
        }
        w.end_array();
        w.end_object();
        w.into_string()
    }

    pub fn jump_history(&mut self, jump_stamp_token: &str, position: f64) -> Result<bool, JsValue> {
        self.mutate(|studio| {
            let pos = checked_usize(position)?;
            let stamp = validate_history_jump_stamp_token(
                jump_stamp_token,
                studio.workspace.history().jump_stamp(),
            )?;
            studio.cancel_interaction()?;
            Ok(studio
                .workspace
                .jump_history_stamped(stamp, pos)
                .map_err(js_error)?
                .is_some())
        })
    }

    // =========================================================================
    // 7. Studio Keyboard Focus Ring (`Tab` / `Shift+Tab`)
    // =========================================================================

    /// Advances the canonical `StudioFocusRing`, returning `0..=4`
    /// (`Toolbar`, `Breadcrumb`, `Outliner`, `TimelineCanvas`, `Inspector`) or `-1` if blocked.
    pub fn focus_tab(&mut self, shift: bool, active_text_input: bool, open_popup: bool) -> i32 {
        self.focus_ring
            .set_has_breadcrumb(self.workspace.sequences().depth() > 0);
        let state = FocusState {
            active_gesture: self.workspace.session().active_gesture().is_some(),
            active_text_input,
            open_popup: open_popup || self.context_menu.locked().is_some(),
            canvas_hovered: false,
            canvas_focused: self.focus_ring.active == StudioRegion::TimelineCanvas,
        };
        match FocusArbitration::handle_tab(
            &mut self.focus_ring,
            state,
            self.inline_rename.is_active(),
            shift,
        ) {
            Some(region) => region_to_code(region) as i32,
            None => -1,
        }
    }

    pub fn set_focus_region(&mut self, region: f64) -> Result<u8, JsValue> {
        let region = match checked_u8(region)? {
            0 => StudioRegion::Toolbar,
            1 => StudioRegion::Breadcrumb,
            2 => StudioRegion::Outliner,
            3 => StudioRegion::TimelineCanvas,
            4 => StudioRegion::Inspector,
            _ => return Err(js_error("invalid studio focus region")),
        };
        self.focus_ring
            .set_has_breadcrumb(self.workspace.sequences().depth() > 0);
        self.focus_ring.set(region);
        Ok(region_to_code(self.focus_ring.active) as u8)
    }

    pub fn focus_region(&self) -> u8 {
        region_to_code(self.focus_ring.active) as u8
    }
}

fn region_to_code(region: StudioRegion) -> u32 {
    match region {
        StudioRegion::Toolbar => 0,
        StudioRegion::Breadcrumb => 1,
        StudioRegion::Outliner => 2,
        StudioRegion::TimelineCanvas => 3,
        StudioRegion::Inspector => 4,
    }
}

fn decode_outliner_flag(code: u8) -> Result<OutlinerFlag, JsValue> {
    match code {
        0 => Ok(OutlinerFlag::Muted),
        1 => Ok(OutlinerFlag::Solo),
        2 => Ok(OutlinerFlag::Locked),
        _ => Err(js_error("invalid outliner flag")),
    }
}

fn apply_nonempty_delta(
    studio: &mut WasmStudio,
    delta: &EditDelta,
    label: &str,
) -> Result<bool, JsValue> {
    if delta.forward_ops.is_empty() {
        return Ok(false);
    }
    Ok(studio
        .workspace
        .apply_edit(delta, label)
        .map_err(js_error)?
        .is_some())
}

fn collect_ghost_capture_tracks(studio: &WasmStudio) -> Vec<TrackId> {
    collect_ghost_capture_tracks_with_fallback(studio, None)
}

fn collect_ghost_capture_tracks_with_fallback(
    studio: &WasmStudio,
    preferred: Option<TrackId>,
) -> Vec<TrackId> {
    let doc = studio.workspace.doc();
    let session = studio.workspace.session();
    let mut tracks = Vec::new();
    let push_curve = |tracks: &mut Vec<TrackId>, t: TrackId| {
        if doc.curve_track(t).is_ok() && !tracks.contains(&t) {
            tracks.push(t);
        }
    };
    if let Some(t) = preferred {
        push_curve(&mut tracks, t);
    }
    for &t in &session.selection.tracks {
        push_curve(&mut tracks, t);
    }
    for &(t, _) in &session.selection.keys {
        push_curve(&mut tracks, t);
    }
    if tracks.is_empty() {
        for &t in session.pinned_curves.iter() {
            push_curve(&mut tracks, t);
        }
    }
    if tracks.is_empty() {
        for (t, entry) in doc.tracks() {
            if matches!(entry.kind(), TrackKind::Curve(_)) {
                tracks.push(t);
            }
        }
    }
    tracks
}

fn find_euler_group(
    doc: &dopesheet::model::TimelineDoc,
    track: TrackId,
) -> Option<(
    [TrackId; 3],
    dopesheet::curve::EulerOrder,
    dopesheet::curve::AngleUnit,
)> {
    let direct = doc
        .channel_groups_for_track(track)
        .find_map(|(_, g)| match *g {
            ChannelGroup::Euler {
                tracks,
                order,
                unit,
            } => Some((tracks, order, unit)),
            _ => None,
        });
    if direct.is_some() {
        return direct;
    }
    if doc
        .track(track)
        .is_some_and(|e| matches!(e.kind(), TrackKind::Group))
        && let Some(children) = doc.children_of(track)
    {
        for &child in children {
            if let Some(found) = doc
                .channel_groups_for_track(child)
                .find_map(|(_, g)| match *g {
                    ChannelGroup::Euler {
                        tracks,
                        order,
                        unit,
                    } => Some((tracks, order, unit)),
                    _ => None,
                })
            {
                return Some(found);
            }
        }
    }
    None
}

fn write_menu_entries(
    w: &mut JsonWriter,
    entries: &[MenuEntry],
    actions: &mut Vec<StudioContextAction>,
) {
    w.begin_array();
    for entry in entries {
        w.begin_object();
        match entry {
            MenuEntry::Separator => {
                w.field_str("type", "separator");
            }
            MenuEntry::Action {
                action,
                label,
                shortcut,
                enabled,
                checked,
            } => {
                let id = actions.len();
                actions.push(*action);
                w.field_str("type", "action");
                w.field_usize("action_id", id);
                w.field_str("label", label);
                w.field_opt_str("shortcut", *shortcut);
                w.field_bool("enabled", *enabled);
                w.field_bool("checked", *checked);
            }
            MenuEntry::Submenu { label, entries } => {
                w.field_str("type", "submenu");
                w.field_str("label", label);
                w.key("entries");
                write_menu_entries(w, entries, actions);
            }
        }
        w.end_object();
    }
    w.end_array();
}

fn write_field_tick(
    w: &mut JsonWriter,
    name: &str,
    field: FieldValue<Tick>,
    timebase: &dopesheet::time::Timebase,
    ruler_mode: dopesheet::time::ruler::RulerMode,
) {
    w.key(name);
    w.begin_object();
    match field {
        FieldValue::Empty => w.field_str("state", "empty"),
        FieldValue::Mixed => w.field_str("state", "mixed"),
        FieldValue::Uniform(tick) => {
            w.field_str("state", "uniform");
            w.field_i64_str("ticks", tick.0);
            let mut label = StackLabel::<64>::new();
            InspectorModel::format_tick(timebase, ruler_mode, tick, &mut label);
            w.field_str("formatted", label.as_str());
        }
    }
    w.end_object();
}

fn write_field_f64(w: &mut JsonWriter, name: &str, field: FieldValue<f64>) {
    w.key(name);
    w.begin_object();
    match field {
        FieldValue::Empty => w.field_str("state", "empty"),
        FieldValue::Mixed => w.field_str("state", "mixed"),
        FieldValue::Uniform(v) => {
            w.field_str("state", "uniform");
            w.field_f64("value", v);
        }
    }
    w.end_object();
}

fn write_field_bool(w: &mut JsonWriter, name: &str, field: FieldValue<bool>) {
    w.key(name);
    w.begin_object();
    match field {
        FieldValue::Empty => w.field_str("state", "empty"),
        FieldValue::Mixed => w.field_str("state", "mixed"),
        FieldValue::Uniform(v) => {
            w.field_str("state", "uniform");
            w.field_bool("value", v);
        }
    }
    w.end_object();
}

fn write_field_u32<T: Copy>(
    w: &mut JsonWriter,
    name: &str,
    field: FieldValue<T>,
    encode: impl Fn(T) -> u32,
) {
    w.key(name);
    w.begin_object();
    match field {
        FieldValue::Empty => w.field_str("state", "empty"),
        FieldValue::Mixed => w.field_str("state", "mixed"),
        FieldValue::Uniform(v) => {
            w.field_str("state", "uniform");
            w.field_u32("value", encode(v));
        }
    }
    w.end_object();
}

fn write_field_u64_str<T: Copy>(
    w: &mut JsonWriter,
    name: &str,
    field: FieldValue<T>,
    encode: impl Fn(T) -> u64,
) {
    w.key(name);
    w.begin_object();
    match field {
        FieldValue::Empty => w.field_str("state", "empty"),
        FieldValue::Mixed => w.field_str("state", "mixed"),
        FieldValue::Uniform(v) => {
            w.field_str("state", "uniform");
            w.field_u64_str("value", encode(v));
        }
    }
    w.end_object();
}
