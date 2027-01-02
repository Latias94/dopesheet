use dear_imgui_rs::{ColorEditFlags, DragFlags, Id, Key, NumericFormat, Ui};
use dopesheet::DocumentStamp;
use dopesheet::curve::{Interpolation, QuatInterp, TangentFlags};
use dopesheet::error::Result;
use dopesheet::interaction::{
    EditCapabilities as Caps, EulerFilterOptions, TimeWarpConvertPolicy,
    plan_align_quat_hemispheres, plan_break_tangents, plan_enable_clip_time_warp_curve,
    plan_euler_filter, plan_flatten_tangents, plan_insert_speed_ramp_point, plan_set_key_types,
    plan_set_tangent_weighted, plan_unify_tangents,
};
use dopesheet::model::{
    ChannelGroup, Clip, ClipLoopMode, ClipTimeWarp, CurveKey, DiscreteKind, KeyframeType,
    PayloadMeta, PayloadMetaKey, TimelineDoc, TrackKind, UnitTag,
};
use dopesheet::studio::{
    ClipInspectorSnapshot, CompoundCommitPlan, CompoundEditSession, CompoundInspectorSnapshot,
    CurveFieldSpec, FieldValue, InspectorModel, KeyInspectorSnapshot, ScopedTextEdit,
    SelectionInspection, SelectionKey, TextEditOutcome, parse_curve_value,
};
use dopesheet::time::Tick;
use dopesheet::transaction::{EditDelta, EditOp, EditOutcome};
use dopesheet::{
    ClipFieldEdit, ClipId, CoalesceKey, DopesheetWorkspace, KeyFieldEdit, KeyId, MarkerFieldEdit,
    MarkerId, MultiViewHost, PayloadId, SessionId, TimelineEditor, TrackId,
};

use crate::context_menu::{INTERPOLATIONS, TANGENT_MODES};
use crate::{StackLabel, TimelineTheme};

const KEYFRAME_TYPES: [(&str, KeyframeType); 5] = [
    ("Keyframe", KeyframeType::Keyframe),
    ("Breakdown", KeyframeType::Breakdown),
    ("Extreme", KeyframeType::Extreme),
    ("Jitter", KeyframeType::Jitter),
    ("Moving Hold", KeyframeType::MovingHold),
];

const QUAT_INTERPS: [(&str, QuatInterp); 4] = [
    ("Constant", QuatInterp::Constant),
    ("Slerp", QuatInterp::Slerp),
    ("Squad", QuatInterp::Squad),
    ("Cubic Hermite", QuatInterp::CubicHermite),
];

const DISCRETE_KINDS: [(&str, DiscreteKind); 4] = [
    ("Opaque", DiscreteKind::Opaque),
    ("Bool", DiscreteKind::Bool),
    ("Enum", DiscreteKind::Enum),
    ("String", DiscreteKind::String),
];

/// Reads the canonical key, replaces one field and submits the change under the workspace commit policy.
pub fn apply_key_field_edit(
    ws: &mut DopesheetWorkspace,
    track: TrackId,
    id: KeyId,
    edit: KeyFieldEdit,
) -> Result<bool> {
    Ok(ws.apply_key_field_edit(track, id, edit, None)?.is_some())
}

/// Reads the canonical clip, replaces one field and submits the change under the workspace commit policy.
pub fn apply_clip_field_edit(
    ws: &mut DopesheetWorkspace,
    id: ClipId,
    edit: ClipFieldEdit,
) -> Result<bool> {
    Ok(ws.apply_clip_field_edit(id, edit, None)?.is_some())
}

/// Shows authored fields for selected scalar/quat/discrete keys, compound channel groups
/// (`ColorRgba`, `Vec2`, `Vec3`, `Vec4`, `Euler`), clips, or markers backed by
/// [`dopesheet::studio::InspectorModel`], [`CompoundEditSession`], and [`ScopedTextEdit`].
#[derive(Debug, Default)]
pub struct TimelineInspector {
    pending: Option<NumericDraft>,
    compound_draft: Option<CompoundDraft>,
    text_edit: ScopedTextEdit,
    text_guard: Option<(DocumentStamp, SessionId)>,
    new_meta_payload: i64,
    new_meta_label: String,
    new_meta_color_idx: u32,
}

type LabeledDelta = (EditDelta, &'static str);
type LabeledOutcome = (EditOutcome, &'static str);
type CompoundCommitRequest = (CompoundInspectorSnapshot, Vec<f64>, u8, &'static str);

#[derive(Clone, Debug)]
struct CompoundDraft {
    session: SessionId,
    base_snap: CompoundInspectorSnapshot,
    values: Vec<f64>,
    dirty_mask: u8,
}

impl TimelineInspector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Commits a compound edit using [`CompoundEditSession`] (`Begin -> Update -> prepare_commit`)
    /// so all channel edits publish as one atomic Undo entry under any `CommitPolicy` /
    /// `HistoryPolicy` combination.
    pub fn commit_compound_edit(
        view: &mut TimelineEditor<'_>,
        snap: &CompoundInspectorSnapshot,
        values: &[f64],
        dirty_mask: u8,
        label: &'static str,
    ) -> Result<bool> {
        let session_id = view.session().id();
        let has_active_preview = view.doc().active_preview_stamp().is_some();
        let delta = if has_active_preview {
            match InspectorModel::plan_set_compound_values_masked(
                view.doc(),
                snap,
                values,
                dirty_mask,
            )? {
                EditOutcome::Changed(delta) => Some(delta),
                EditOutcome::NoChange => None,
            }
        } else {
            let doc_mut = match view {
                TimelineEditor::Workspace(ws) => ws.doc_mut(),
                TimelineEditor::Pane { host, .. } => host.doc_mut(),
            };
            let mut edit_session = CompoundEditSession::begin(doc_mut, session_id, snap)?;
            let update_res = edit_session.update(doc_mut, values, dirty_mask);
            let plan_res = match update_res {
                Ok(_) => edit_session.prepare_commit(doc_mut),
                Err(err) => Err(err),
            };
            let extracted = match plan_res {
                Ok(Some(CompoundCommitPlan::Prepared(prepared))) => {
                    Ok(Some(prepared.delta().clone()))
                }
                Ok(Some(CompoundCommitPlan::Delta(delta))) => Ok(Some(delta)),
                Ok(None) => Ok(None),
                Err(err) => Err(err),
            };
            // Always release the temporary preview lease so MultiViewHost's `expected_preview`
            // stays synchronized prior to publishing `delta` under the host commit policy.
            let _ = edit_session.cancel(doc_mut);
            extracted?
        };
        if let Some(delta) = delta {
            Ok(view.apply_edit(&delta, label)?.is_some())
        } else {
            Ok(false)
        }
    }

    /// Renders the inspector and returns whether a field was published.
    pub fn show(&mut self, ui: &Ui, id: &str, ws: &mut DopesheetWorkspace) -> Result<bool> {
        self.show_view(ui, id, &mut ws.editor())
    }

    /// Renders the inspector for a pane selection and uses the host commit policy.
    pub fn show_pane(
        &mut self,
        ui: &Ui,
        id: &str,
        host: &mut MultiViewHost,
        pane: SessionId,
    ) -> Result<bool> {
        self.show_view(ui, id, &mut host.editor(pane)?)
    }

    fn show_view(&mut self, ui: &Ui, id: &str, view: &mut TimelineEditor<'_>) -> Result<bool> {
        let _scope = ui.push_id(id);
        let _width = ui.push_item_width((ui.content_region_avail()[0] * 0.56).max(1.0));
        let doc = view.doc();
        let stamp = doc.stamp();
        let session = view.session().id();
        let ruler_mode = view.session().viewport.ruler_mode;
        let playhead_tick = view.playback().playhead().floor_tick();
        let identity = format!(
            "{}/{}/{}",
            doc.instance_id().as_u64(),
            session.0,
            stamp.history_head.0
        );
        let _identity = ui.push_id(identity.as_str());
        let caps = view.edit_capabilities();
        let cancelled = !ui.is_window_focused() || ui.is_key_pressed(Key::Escape);
        let selection = &view.session().selection;
        let selection_key = SelectionKey::from_selection(selection);
        if cancelled
            || self.text_edit.sync_selection(doc, selection_key)
            || self.text_guard.is_some_and(|(prev_stamp, prev_session)| {
                prev_stamp != stamp || prev_session != session
            })
        {
            self.text_edit.cancel();
            self.text_guard = None;
        }
        if cancelled
            || self
                .compound_draft
                .as_ref()
                .is_some_and(|d| d.base_snap.stamp != stamp || d.session != session)
        {
            self.compound_draft = None;
        }

        let inspection = InspectorModel::inspect(doc, selection);

        let mut fields = NumericFields {
            ui,
            stamp,
            session,
            target: None,
            editable: false,
            committed: None,
            // A draft whose target or field is absent from this frame is discarded.
            previous: self
                .pending
                .take()
                .filter(|draft| !cancelled && draft.stamp == stamp && draft.session == session),
            next: None,
        };

        let mut key_edit = None;
        let mut clip_edit = None;
        let mut marker_edit = None;
        let mut label_edit = None;
        let mut batch_edit: Option<(EditOutcome, &'static str)> = None;
        let mut delta_edit: Option<(EditDelta, &'static str)> = None;
        let mut compound_commit: Option<(CompoundInspectorSnapshot, Vec<f64>, u8, &'static str)> =
            None;

        let primary_track_for_extras = selection
            .primary_key()
            .map(|(t, _)| t)
            .or_else(|| selection.primary_track());

        match inspection {
            SelectionInspection::Empty => {
                ui.text_disabled("Select a curve key, clip or marker.");
            }
            SelectionInspection::Tracks {
                count,
                editable_count,
            } => {
                ui.text(format!("Tracks ({count} selected)"));
                ui.text_disabled(format!("{editable_count} editable"));
            }
            SelectionInspection::Keys(snap) if snap.count > 1 => {
                let (b, d) = self.draw_multi_keys(
                    ui,
                    doc,
                    &selection.keys,
                    snap,
                    caps,
                    ruler_mode,
                    stamp,
                    session,
                    selection_key,
                );
                batch_edit = b;
                delta_edit = d;
            }
            SelectionInspection::Clips(snap) if snap.count > 1 => {
                batch_edit = self.draw_multi_clips(
                    ui,
                    doc,
                    &selection.clips,
                    snap,
                    caps,
                    ruler_mode,
                    stamp,
                    session,
                    selection_key,
                );
            }
            SelectionInspection::Markers(snap) if snap.count > 1 => {
                ui.text(format!("Markers ({} selected)", snap.count));
                draw_readonly_tick_field(ui, doc, ruler_mode, "Start", snap.start);
                draw_readonly_tick_field(ui, doc, ruler_mode, "Duration", snap.duration);
                if let Some(token) = draw_marker_color_picker(
                    ui,
                    snap.color_token.as_uniform().copied().unwrap_or(0),
                    snap.editable_count > 0 && caps.contains(Caps::MARKER_EDIT | Caps::HISTORY),
                ) {
                    let mut ops = Vec::new();
                    let mut dirty = Vec::new();
                    for &mid in &selection.markers {
                        if let Some(track) = doc.marker_owner(mid)
                            && doc.ensure_track_editable(track).is_ok()
                            && let Some(m) = doc.marker(mid)
                            && m.color_token != token
                        {
                            let mut next = m.clone();
                            next.color_token = token;
                            ops.push(EditOp::ReplaceMarker {
                                track,
                                id: mid,
                                marker: next,
                            });
                            if !dirty.contains(&track) {
                                dirty.push(track);
                            }
                        }
                    }
                    if !ops.is_empty() {
                        let mut d = EditDelta::new(doc, ops);
                        d.dirty_tracks = dirty;
                        delta_edit = Some((d, "Set marker color"));
                    }
                }
            }
            SelectionInspection::Keys(_)
            | SelectionInspection::Clips(_)
            | SelectionInspection::Markers(_)
            | SelectionInspection::MixedKind { .. } => {
                if let SelectionInspection::MixedKind {
                    keys,
                    clips,
                    markers,
                    tracks,
                } = inspection
                {
                    ui.text_disabled(format!(
                        "Mixed: {keys}K / {clips}C / {markers}M / {tracks}T"
                    ));
                }
                let key = selection.keys.iter().find_map(|&(track, id)| {
                    Some((track, id, doc.curve_track(track).ok()?.key(id)?))
                });
                let clip = selection
                    .clips
                    .iter()
                    .find_map(|&id| Some((doc.clip_owner(id)?, doc.clip(id)?)));

                if selection.keys.len() > 1 {
                    let snap = InspectorModel::inspect_keys(doc, &selection.keys);
                    let (b, d) = self.draw_multi_keys(
                        ui,
                        doc,
                        &selection.keys,
                        snap,
                        caps,
                        ruler_mode,
                        stamp,
                        session,
                        selection_key,
                    );
                    batch_edit = b.or(batch_edit);
                    delta_edit = d.or(delta_edit);
                } else if let Some((track, id, key)) = key {
                    let _track_slot = ui.push_id(track.index() as i32);
                    let _track_generation = ui.push_id(track.generation() as i32);
                    let _key_slot = ui.push_id(id.index() as i32);
                    let _key_generation = ui.push_id(id.generation() as i32);
                    ui.text("Curve Key");
                    let track_editable = doc.ensure_track_editable(track).is_ok();
                    let _disabled = ui.begin_disabled_with_cond(!track_editable);
                    let unit = doc
                        .track(track)
                        .map_or(UnitTag::Unitless, |e| e.properties().unit);
                    let key_type = doc
                        .curve_track(track)
                        .map_or(KeyframeType::Keyframe, |c| c.key_type(id));
                    fields.target = Some(NumericTarget::Key(track, id));
                    let (ke, handle_delta) =
                        draw_key_fields(&mut fields, doc, track, id, key, unit, key_type, caps);
                    key_edit = ke.map(|edit| (track, id, edit));
                    delta_edit = handle_delta.or(delta_edit);
                } else if let Some(&(track, id)) = selection.keys.first() {
                    // Single non-curve key (Quat or Discrete).
                    delta_edit = draw_non_curve_key_fields(ui, doc, track, id, caps).or(delta_edit);
                }

                if selection.clips.len() > 1 {
                    let snap = InspectorModel::inspect_clips(doc, &selection.clips);
                    batch_edit = self
                        .draw_multi_clips(
                            ui,
                            doc,
                            &selection.clips,
                            snap,
                            caps,
                            ruler_mode,
                            stamp,
                            session,
                            selection_key,
                        )
                        .or(batch_edit);
                } else if let Some((track, clip)) = clip {
                    let _clip = ui.push_id("clip");
                    let _slot = ui.push_id(clip.id.index() as i32);
                    let _generation = ui.push_id(clip.id.generation() as i32);
                    ui.text("Clip");
                    fields.target = Some(NumericTarget::Clip(clip.id));
                    fields.editable = caps.contains(Caps::CLIP_EDIT | Caps::HISTORY)
                        && doc.ensure_track_editable(track).is_ok();
                    let _disabled = ui.begin_disabled_with_cond(!fields.editable);
                    let (ce, warp_delta) = draw_clip_fields(&mut fields, doc, clip, playhead_tick);
                    clip_edit = ce.map(|edit| (clip.id, edit));
                    delta_edit = warp_delta.or(delta_edit);
                }

                let marker = selection.primary_marker().filter(|_| selection.len() == 1);
                if let Some(id) = marker
                    && let Some(m) = doc.marker(id)
                    && let Some(track) = doc.marker_owner(id)
                {
                    let _scope = ui.push_id("marker");
                    let _slot = ui.push_id(id.index() as i32);
                    let _generation = ui.push_id(id.generation() as i32);
                    fields.target = Some(NumericTarget::Marker(id));
                    fields.editable = caps.contains(Caps::MARKER_EDIT | Caps::HISTORY)
                        && doc.ensure_track_editable(track).is_ok();
                    let _disabled = ui.begin_disabled_with_cond(!fields.editable);
                    ui.text("Marker");
                    if m.label.contains('\0') {
                        ui.text_disabled("Label editing unavailable (contains NUL bytes)");
                    } else {
                        let label_id = u64::from(ui.get_id("Label").raw());
                        let (_, committed) = self.step_text_field(
                            ui,
                            doc,
                            "Label",
                            label_id,
                            selection_key,
                            stamp,
                            session,
                            &m.label,
                            "",
                            fields.editable && !cancelled,
                        );
                        if let Some(next) = committed
                            && next != m.label
                        {
                            label_edit = Some((id, MarkerFieldEdit::Label(next)));
                        }
                    }
                    if let Some(start) = fields.tick("Start (ticks)", m.range.start()) {
                        marker_edit = Some((id, MarkerFieldEdit::Start(start), fields.committed));
                    }
                    if let Some(duration) = fields.tick("Duration", m.range.duration()) {
                        marker_edit =
                            Some((id, MarkerFieldEdit::Duration(duration), fields.committed));
                    }
                    if let Some(color_token) =
                        draw_marker_color_picker(ui, m.color_token, fields.editable)
                    {
                        marker_edit = Some((id, MarkerFieldEdit::ColorToken(color_token), None));
                    }
                } else if key.is_none()
                    && clip.is_none()
                    && selection.keys.is_empty()
                    && selection.clips.len() <= 1
                {
                    ui.text_disabled("Select a curve key, clip or marker.");
                }
            }
        }

        // Compound ChannelGroup inspector (ColorRgba / Vec2 / Vec3 / Vec4 / Euler).
        if let Some(compound_snap) = InspectorModel::inspect_compound(doc, selection, playhead_tick)
        {
            ui.separator();
            let (commit, euler_delta) =
                self.draw_compound_section(ui, doc, &compound_snap, caps, session, cancelled);
            compound_commit = commit;
            delta_edit = euler_delta.or(delta_edit);
        }

        // Quaternion Track inspector (discontinuity count + ±q Align Hemispheres Fixup).
        if let Some(tid) = primary_track_for_extras
            && let Some(quat_snap) = InspectorModel::inspect_quat_track(doc, tid)
        {
            ui.separator();
            delta_edit = draw_quat_track_section(ui, doc, quat_snap, caps).or(delta_edit);
        }

        // Discrete Track inspector (DiscreteKind + PayloadMetaTable editor).
        if let Some(tid) = primary_track_for_extras
            && let Some(disc_snap) = InspectorModel::inspect_discrete_track(doc, tid)
        {
            ui.separator();
            delta_edit = self
                .draw_discrete_track_section(ui, doc, &disc_snap, caps)
                .or(delta_edit);
        }

        let mut changed = false;
        if let Some((snap, values, mask, label)) = compound_commit {
            changed |= Self::commit_compound_edit(view, &snap, &values, mask, label)?;
        }
        if let Some((delta, label)) = delta_edit {
            changed |= view.apply_edit(&delta, label)?.is_some();
        }
        if let Some((outcome, label)) = batch_edit {
            changed |= view.apply_outcome(outcome, label)?.is_some();
        }
        if let Some((track, id, edit)) = key_edit {
            changed |= view
                .apply_key_field_edit(track, id, edit, fields.committed)?
                .is_some();
        }
        if let Some((id, edit)) = clip_edit {
            changed |= view
                .apply_clip_field_edit(id, edit, fields.committed)?
                .is_some();
        }
        if let Some((id, edit, coalesce)) = marker_edit {
            changed |= view.apply_marker_field_edit(id, edit, coalesce)?.is_some();
        }
        if let Some((id, edit)) = label_edit {
            changed |= view.apply_marker_field_edit(id, edit, None)?.is_some();
        }
        if fields.committed.is_some() || changed {
            view.break_history_coalescing();
        }
        self.pending = fields.next;
        Ok(changed)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_compound_section(
        &mut self,
        ui: &Ui,
        doc: &TimelineDoc,
        snap: &CompoundInspectorSnapshot,
        caps: Caps,
        session: SessionId,
        cancelled: bool,
    ) -> (Option<CompoundCommitRequest>, Option<LabeledDelta>) {
        let _scope = ui.push_id("compound_group");
        let _gid = ui.push_id(snap.group_id.raw().index as i32);
        let all_editable = caps.contains(Caps::KEY_EDIT | Caps::HISTORY)
            && snap
                .track_ids
                .iter()
                .all(|&tid| doc.ensure_track_editable(tid).is_ok());

        ui.text(format!("Compound ({})", snap.kind_label));
        let mut commit = None;
        let mut euler_delta = None;

        let active_draft = self.compound_draft.as_ref().is_some_and(|d| {
            d.base_snap.group_id == snap.group_id && d.base_snap.tick == snap.tick
        });
        let mut working = if active_draft {
            self.compound_draft.as_ref().unwrap().values.clone()
        } else {
            snap.authored_values.clone()
        };
        let mut dirty_mask = if active_draft {
            self.compound_draft.as_ref().unwrap().dirty_mask
        } else {
            0u8
        };

        let mut any_changed_this_frame = false;
        let mut any_active = false;
        let mut any_deactivated_after_edit = false;

        let _dis = ui.begin_disabled_with_cond(!all_editable);
        if snap.is_color_rgba && working.len() == 4 {
            let mut rgba = [
                working[0] as f32,
                working[1] as f32,
                working[2] as f32,
                working[3] as f32,
            ];
            let flags = ColorEditFlags::HDR | ColorEditFlags::ALPHA_BAR;
            if ui
                .color_edit4_config("RGBA", &mut rgba)
                .flags(flags)
                .build()
            {
                for i in 0..4 {
                    let v = f64::from(rgba[i]);
                    if v.is_finite() && working[i].to_bits() != v.to_bits() {
                        working[i] = v;
                        dirty_mask |= 1u8 << i;
                        any_changed_this_frame = true;
                    }
                }
            }
            any_active |= ui.is_item_active();
            any_deactivated_after_edit |= ui.is_item_deactivated_after_edit();
        }

        let channel_labels: &[&str] = if snap.is_color_rgba {
            &["R", "G", "B", "A"]
        } else {
            &["X", "Y", "Z", "W"]
        };
        for (idx, &tid) in snap.track_ids.iter().enumerate() {
            let label = channel_labels.get(idx).copied().unwrap_or("Ch");
            let unit = doc
                .track(tid)
                .map_or(UnitTag::Unitless, |e| e.properties().unit);
            let spec = CurveFieldSpec::for_unit(unit);
            let mut val = working[idx];
            let edited = ui
                .drag_config(label)
                .speed(spec.drag_speed as f32)
                .flags(DragFlags::NO_ROUND_TO_FORMAT)
                .build(&mut val);
            if edited && val.is_finite() {
                working[idx] = val;
                dirty_mask |= 1u8 << idx;
                any_changed_this_frame = true;
            }
            any_active |= ui.is_item_active();
            any_deactivated_after_edit |= ui.is_item_deactivated_after_edit();
        }

        if !cancelled && all_editable {
            if any_deactivated_after_edit && dirty_mask != 0 {
                let base_snap = self
                    .compound_draft
                    .take()
                    .map_or_else(|| snap.clone(), |d| d.base_snap);
                commit = Some((
                    base_snap,
                    working,
                    dirty_mask,
                    if snap.is_color_rgba {
                        "Edit color channels"
                    } else {
                        "Edit compound channels"
                    },
                ));
            } else if any_active || (any_changed_this_frame && self.compound_draft.is_some()) {
                if let Some(draft) = self.compound_draft.as_mut() {
                    draft.values = working;
                    draft.dirty_mask = dirty_mask;
                } else {
                    self.compound_draft = Some(CompoundDraft {
                        session,
                        base_snap: snap.clone(),
                        values: working,
                        dirty_mask,
                    });
                }
            } else if any_changed_this_frame && dirty_mask != 0 {
                // Single-click discrete color change (e.g. swatch click without drag hold).
                self.compound_draft = None;
                commit = Some((
                    snap.clone(),
                    working,
                    dirty_mask,
                    if snap.is_color_rgba {
                        "Edit color channels"
                    } else {
                        "Edit compound channels"
                    },
                ));
            }
        }

        if snap.is_euler
            && let Some(ChannelGroup::Euler {
                tracks,
                order,
                unit,
            }) = doc.channel_group(snap.group_id).copied()
        {
            if ui.button("Euler Unwrap")
                && let Ok(delta) = plan_euler_filter(
                    doc,
                    tracks,
                    EulerFilterOptions {
                        unit,
                        try_coupled_branch_flip: false,
                        rotation_order: Some(order),
                    },
                )
                && !delta.forward_ops.is_empty()
            {
                euler_delta = Some((delta, "Euler unwrap filter"));
            }
            ui.same_line();
            if ui.button("Euler Coupled")
                && let Ok(delta) = plan_euler_filter(
                    doc,
                    tracks,
                    EulerFilterOptions {
                        unit,
                        try_coupled_branch_flip: true,
                        rotation_order: Some(order),
                    },
                )
                && !delta.forward_ops.is_empty()
            {
                euler_delta = Some((delta, "Euler coupled branch filter"));
            }
        }

        (commit, euler_delta)
    }

    fn draw_discrete_track_section(
        &mut self,
        ui: &Ui,
        doc: &TimelineDoc,
        snap: &dopesheet::studio::DiscreteTrackInspectorSnapshot,
        caps: Caps,
    ) -> Option<(EditDelta, &'static str)> {
        let _scope = ui.push_id("discrete_track");
        let editable = caps.contains(Caps::KEY_EDIT | Caps::HISTORY)
            && doc.ensure_track_editable(snap.track_id).is_ok();
        ui.text("Discrete Track");
        let _dis = ui.begin_disabled_with_cond(!editable);
        if let Some(next_kind) = choice(ui, "Kind", snap.kind, &DISCRETE_KINDS, "")
            && next_kind != snap.kind
        {
            let mut delta = EditDelta::new(
                doc,
                vec![EditOp::SetDiscreteKind {
                    track: snap.track_id,
                    kind: next_kind,
                }],
            );
            delta.dirty_tracks.push(snap.track_id);
            return Some((delta, "Set discrete kind"));
        }

        ui.text_disabled(format!("Payload Metadata ({})", snap.meta_entries.len()));
        for (idx, (key, meta)) in snap.meta_entries.iter().enumerate() {
            let _row = ui.push_id(idx as i32);
            let pid = match *key {
                PayloadMetaKey::Global(p) | PayloadMetaKey::Track(_, p) => p.0,
            };
            let scope_tag = match key {
                PayloadMetaKey::Global(_) => "G",
                PayloadMetaKey::Track(_, _) => "T",
            };
            ui.text(format!("[{scope_tag}] #{pid}: {}", meta.label));
            ui.same_line();
            if ui.small_button("Del") {
                let mut delta = EditDelta::new(doc, vec![EditOp::RemovePayloadMeta { key: *key }]);
                delta.dirty_tracks.push(snap.track_id);
                return Some((delta, "Remove payload metadata"));
            }
        }

        ui.input_scalar("Meta ID", &mut self.new_meta_payload)
            .build();
        ui.input_text("Meta Label", &mut self.new_meta_label)
            .hint("State name")
            .build();
        let mut color_i32 = self.new_meta_color_idx as i32;
        if ui.input_scalar("Color #", &mut color_i32).build() {
            self.new_meta_color_idx = color_i32.clamp(0, 7) as u32;
        }
        if ui.button("Upsert Metadata") && !self.new_meta_label.trim().is_empty() {
            let pid = PayloadId(self.new_meta_payload.max(0) as u64);
            let key = PayloadMetaKey::Track(snap.track_id, pid);
            let meta = PayloadMeta {
                label: self.new_meta_label.trim().to_owned(),
                color_token: self.new_meta_color_idx,
            };
            let mut delta = EditDelta::new(doc, vec![EditOp::UpsertPayloadMeta { key, meta }]);
            delta.dirty_tracks.push(snap.track_id);
            return Some((delta, "Upsert payload metadata"));
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_multi_keys(
        &mut self,
        ui: &Ui,
        doc: &TimelineDoc,
        keys: &[(TrackId, KeyId)],
        snap: KeyInspectorSnapshot,
        caps: Caps,
        ruler_mode: dopesheet::time::ruler::RulerMode,
        stamp: DocumentStamp,
        session: SessionId,
        selection_key: SelectionKey,
    ) -> (Option<LabeledOutcome>, Option<LabeledDelta>) {
        let _scope = ui.push_id("multi_keys");
        ui.text(format!("Curve Keys ({} selected)", snap.count));
        draw_readonly_tick_field(ui, doc, ruler_mode, "Time", snap.tick);
        let mut planned = None;
        let mut delta_planned = None;

        let can_key = snap.editable_count > 0 && caps.contains(Caps::KEY_EDIT | Caps::HISTORY);
        if snap.curve_key_count > 0 {
            let key_dis = ui.begin_disabled_with_cond(!can_key);
            let val_id = u64::from(ui.get_id("BatchValue").raw());
            let unit = keys
                .first()
                .and_then(|&(t, _)| doc.track(t))
                .map_or(UnitTag::Unitless, |e| e.properties().unit);
            let initial = match snap.value {
                FieldValue::Uniform(v) => format!("{v:.6}"),
                FieldValue::Mixed | FieldValue::Empty => String::new(),
            };
            let (_, committed) = self.step_text_field(
                ui,
                doc,
                "Value",
                val_id,
                selection_key,
                stamp,
                session,
                &initial,
                if snap.value.is_mixed() { "Mixed" } else { "" },
                can_key,
            );
            if let Some(entered) = committed
                && let Ok(parsed) = parse_curve_value(&entered, unit)
                && let Ok(outcome) = InspectorModel::plan_set_curve_key_value(doc, keys, parsed)
            {
                planned = Some((outcome, "Set key values"));
            }
            drop(key_dis);

            let can_tan =
                snap.editable_count > 0 && caps.contains(Caps::TANGENT_EDIT | Caps::HISTORY);
            let _tan_dis = ui.begin_disabled_with_cond(!can_tan);
            let interp_preview = match snap.interpolation {
                FieldValue::Uniform(interp) => INTERPOLATIONS
                    .iter()
                    .find_map(|&(name, v)| (v == interp).then_some(name))
                    .unwrap_or("Custom"),
                FieldValue::Mixed => "Mixed",
                FieldValue::Empty => "",
            };
            if let Some(_combo) = ui.begin_combo("Interpolation", interp_preview) {
                for &(name, value) in &INTERPOLATIONS {
                    let selected = snap.interpolation == FieldValue::Uniform(value);
                    if ui.selectable_config(name).selected(selected).build()
                        && let Ok(outcome) =
                            InspectorModel::plan_set_curve_key_tangent(doc, keys, Some(value), None)
                    {
                        planned = Some((outcome, "Set key interpolation"));
                    }
                }
            }
            let tan_preview = match snap.tangent_mode {
                FieldValue::Uniform(mode) => TANGENT_MODES
                    .iter()
                    .find_map(|&(name, v)| (v == mode).then_some(name))
                    .unwrap_or(""),
                FieldValue::Mixed => "Mixed",
                FieldValue::Empty => "",
            };
            if let Some(_combo) = ui.begin_combo("Tangent", tan_preview) {
                for &(name, value) in &TANGENT_MODES {
                    let selected = snap.tangent_mode == FieldValue::Uniform(value);
                    if ui.selectable_config(name).selected(selected).build()
                        && let Ok(outcome) =
                            InspectorModel::plan_set_curve_key_tangent(doc, keys, None, Some(value))
                    {
                        planned = Some((outcome, "Set tangent mode"));
                    }
                }
            }
            let mut weighted = snap.weighted == FieldValue::Uniform(true);
            if ui.checkbox("Weighted", &mut weighted)
                && let Ok(d) = plan_set_tangent_weighted(doc, keys, weighted, false)
                && !d.forward_ops.is_empty()
            {
                delta_planned = Some((d, "Set tangent weighting"));
            }
        }

        // KeyframeType batch selector (applies to Curve, Quat, and Discrete keys).
        let _kt_dis = ui.begin_disabled_with_cond(!can_key);
        let kt_preview = match snap.key_type {
            FieldValue::Uniform(kt) => KEYFRAME_TYPES
                .iter()
                .find_map(|&(name, v)| (v == kt).then_some(name))
                .unwrap_or("Keyframe"),
            FieldValue::Mixed => "Mixed",
            FieldValue::Empty => "",
        };
        if let Some(_combo) = ui.begin_combo("Key Type", kt_preview) {
            for &(name, kt) in &KEYFRAME_TYPES {
                let selected = snap.key_type == FieldValue::Uniform(kt);
                if ui.selectable_config(name).selected(selected).build()
                    && let Ok(d) = plan_set_key_types(doc, keys, kt)
                    && !d.forward_ops.is_empty()
                {
                    delta_planned = Some((d, "Set keyframe type"));
                }
            }
        }

        (planned, delta_planned)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_multi_clips(
        &mut self,
        ui: &Ui,
        doc: &TimelineDoc,
        clips: &[ClipId],
        snap: ClipInspectorSnapshot,
        caps: Caps,
        ruler_mode: dopesheet::time::ruler::RulerMode,
        stamp: DocumentStamp,
        session: SessionId,
        selection_key: SelectionKey,
    ) -> Option<(EditOutcome, &'static str)> {
        let _scope = ui.push_id("multi_clips");
        ui.text(format!("Clips ({} selected)", snap.count));
        draw_readonly_tick_field(ui, doc, ruler_mode, "Start", snap.start);
        draw_readonly_tick_field(ui, doc, ruler_mode, "Duration", snap.duration);

        let can_edit = snap.editable_count > 0 && caps.contains(Caps::CLIP_EDIT | Caps::HISTORY);
        let _dis = ui.begin_disabled_with_cond(!can_edit);
        let fade_in_id = u64::from(ui.get_id("Fade in").raw());
        let fade_out_id = u64::from(ui.get_id("Fade out").raw());
        let mut commit_fade_in: Option<Tick> = None;
        let mut commit_fade_out: Option<Tick> = None;
        for (label, fid, field, is_in) in [
            ("Fade in", fade_in_id, snap.fade_in, true),
            ("Fade out", fade_out_id, snap.fade_out, false),
        ] {
            let mut buf = StackLabel::<64>::new();
            let initial = match field {
                FieldValue::Uniform(tick) => {
                    InspectorModel::format_tick(doc.timebase(), ruler_mode, tick, &mut buf);
                    buf.as_str()
                }
                FieldValue::Mixed | FieldValue::Empty => "",
            };
            let (flushed, committed) = self.step_text_field(
                ui,
                doc,
                label,
                fid,
                selection_key,
                stamp,
                session,
                initial,
                if field.is_mixed() { "Mixed" } else { "" },
                can_edit,
            );
            if let Some((prev_id, prev_text)) = flushed
                && let Ok(parsed) =
                    InspectorModel::parse_tick(doc.timebase(), ruler_mode, &prev_text)
            {
                if prev_id == fade_in_id {
                    commit_fade_in = Some(parsed);
                } else if prev_id == fade_out_id {
                    commit_fade_out = Some(parsed);
                }
            }
            if let Some(entered) = committed
                && let Ok(parsed) = InspectorModel::parse_tick(doc.timebase(), ruler_mode, &entered)
            {
                if is_in {
                    commit_fade_in = Some(parsed);
                } else {
                    commit_fade_out = Some(parsed);
                }
            }
        }
        if commit_fade_in.is_some() || commit_fade_out.is_some() {
            InspectorModel::plan_set_clips_fade_durations(
                doc,
                clips,
                commit_fade_in,
                commit_fade_out,
            )
            .ok()
            .map(|outcome| (outcome, "Set clip fades"))
        } else {
            None
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn step_text_field(
        &mut self,
        ui: &Ui,
        doc: &TimelineDoc,
        label: &str,
        field_id: u64,
        selection_key: SelectionKey,
        stamp: DocumentStamp,
        session: SessionId,
        initial: &str,
        hint: &str,
        editable: bool,
    ) -> (Option<(u64, String)>, Option<String>) {
        let active_here = self.text_edit.active_scope() == Some((selection_key, field_id))
            && self.text_edit.active_doc_identity() == Some((doc.instance_id(), doc.doc_id()))
            && self.text_guard == Some((stamp, session));
        let mut text = if active_here {
            self.text_edit.draft().to_owned()
        } else {
            initial.to_owned()
        };
        let confirmed = ui
            .input_text(label, &mut text)
            .hint(hint)
            .enter_returns_true(true)
            .build();
        let has_focus = ui.is_item_active();
        let activated = ui.is_item_activated();
        let deactivated_after_edit = ui.is_item_deactivated_after_edit();
        if !editable {
            return (None, None);
        }
        let mut flushed = None;
        if !active_here && (activated || (has_focus && text != initial)) {
            flushed = self
                .text_edit
                .begin_or_flush(doc, selection_key, field_id, initial)
                .map(|(_, prev_field, draft)| (prev_field, draft));
            self.text_guard = Some((stamp, session));
        }
        let mut committed = None;
        if self.text_edit.active_scope() == Some((selection_key, field_id)) {
            if text != self.text_edit.draft() {
                let draft = self.text_edit.draft_mut();
                draft.clear();
                draft.push_str(&text);
            }
            match self.text_edit.step(
                doc,
                selection_key,
                field_id,
                has_focus && !deactivated_after_edit,
                confirmed || deactivated_after_edit,
                false,
            ) {
                TextEditOutcome::Commit => {
                    committed = Some(self.text_edit.draft().to_owned());
                    self.text_guard = None;
                }
                TextEditOutcome::Cancel | TextEditOutcome::Idle => {
                    self.text_guard = None;
                }
                TextEditOutcome::Editing => {}
            }
        }
        (flushed, committed)
    }
}

fn draw_quat_track_section(
    ui: &Ui,
    doc: &TimelineDoc,
    snap: dopesheet::studio::QuatTrackInspectorSnapshot,
    caps: Caps,
) -> Option<(EditDelta, &'static str)> {
    let _scope = ui.push_id("quat_track");
    ui.text("Quaternion Track");
    if snap.discontinuity_count > 0 {
        ui.text_colored(
            [1.0, 0.56, 0.32, 1.0],
            format!("±q hemisphere flips: {}", snap.discontinuity_count),
        );
    } else {
        ui.text_disabled("Hemispheres aligned (0 flips)");
    }
    let editable = caps.contains(Caps::KEY_EDIT | Caps::HISTORY)
        && doc.ensure_track_editable(snap.track_id).is_ok();
    let _dis = ui.begin_disabled_with_cond(!editable || snap.discontinuity_count == 0);
    if ui.button("Align Hemispheres (±q Fixup)")
        && let Ok(delta) = plan_align_quat_hemispheres(doc, snap.track_id)
        && !delta.forward_ops.is_empty()
    {
        return Some((delta, "Align quaternion hemispheres"));
    }
    None
}

fn draw_non_curve_key_fields(
    ui: &Ui,
    doc: &TimelineDoc,
    track: TrackId,
    id: KeyId,
    caps: Caps,
) -> Option<(EditDelta, &'static str)> {
    let entry = doc.track(track)?;
    let editable =
        caps.contains(Caps::KEY_EDIT | Caps::HISTORY) && doc.ensure_track_editable(track).is_ok();
    let _dis = ui.begin_disabled_with_cond(!editable);
    match entry.kind() {
        TrackKind::Quat(quat) => {
            let idx = quat.dense_index(id)?;
            let tick = quat.times()[idx];
            let q = quat.quats()[idx];
            let interp = quat.interps()[idx];
            let kt = quat.key_type(id);
            ui.text("Quaternion Key");
            ui.text_disabled(format!(
                "xyzw: ({:.3}, {:.3}, {:.3}, {:.3})",
                q[0], q[1], q[2], q[3]
            ));
            if let Some(next_interp) = choice(ui, "Quat Interp", interp, &QUAT_INTERPS, "")
                && next_interp != interp
            {
                let mut delta = EditDelta::new(
                    doc,
                    vec![EditOp::UpdateQuatKey {
                        track,
                        id,
                        tick,
                        quat: q,
                        interp: next_interp,
                    }],
                );
                delta.dirty_tracks.push(track);
                return Some((delta, "Set quat interpolation"));
            }
            if let Some(next_kt) = choice(ui, "Key Type", kt, &KEYFRAME_TYPES, "")
                && next_kt != kt
                && let Ok(d) = plan_set_key_types(doc, &[(track, id)], next_kt)
                && !d.forward_ops.is_empty()
            {
                return Some((d, "Set keyframe type"));
            }
            None
        }
        TrackKind::Discrete(disc) => {
            let idx = disc.dense_index(id)?;
            let tick = disc.times()[idx];
            let payload = disc.payloads()[idx];
            let kt = disc.key_type(id);
            ui.text("Discrete Key");
            let mut pid_i64 = payload.0 as i64;
            if ui.input_scalar("Payload ID", &mut pid_i64).build()
                && ui.is_item_deactivated_after_edit()
            {
                let next_pid = PayloadId(pid_i64.max(0) as u64);
                if next_pid != payload {
                    let mut delta = EditDelta::new(
                        doc,
                        vec![EditOp::UpdateDiscreteKey {
                            track,
                            id,
                            tick,
                            payload: next_pid,
                        }],
                    );
                    delta.dirty_tracks.push(track);
                    return Some((delta, "Set discrete payload"));
                }
            }
            if let Some(next_kt) = choice(ui, "Key Type", kt, &KEYFRAME_TYPES, "")
                && next_kt != kt
                && let Ok(d) = plan_set_key_types(doc, &[(track, id)], next_kt)
                && !d.forward_ops.is_empty()
            {
                return Some((d, "Set keyframe type"));
            }
            None
        }
        _ => None,
    }
}

fn draw_marker_color_picker(ui: &Ui, current: u32, editable: bool) -> Option<u32> {
    let _dis = ui.begin_disabled_with_cond(!editable);
    let palette = TimelineTheme::dark_studio();
    let mut chosen = None;
    ui.text("Color");
    for idx in 0..=8_u32 {
        if idx > 0 {
            ui.same_line_with_spacing(0.0, 3.0);
        }
        let col = palette.marker_color(idx);
        let _id = ui.push_id(idx as i32);
        if ui
            .color_button_config("##swatch", [col.r, col.g, col.b, 1.0])
            .size([16.0, 16.0])
            .build()
            && idx != current
        {
            chosen = Some(idx);
        }
    }
    let cur_col = palette.marker_color(current);
    let mut rgb = [cur_col.r, cur_col.g, cur_col.b];
    if ui.color_edit3("Custom RGB", &mut rgb) && ui.is_item_deactivated_after_edit() {
        let r = (rgb[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        let g = (rgb[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        let b = (rgb[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        let direct = 0x8000_0000 | (r << 16) | (g << 8) | b;
        if direct != current {
            chosen = Some(direct);
        }
    }
    chosen
}

fn draw_readonly_tick_field(
    ui: &Ui,
    doc: &TimelineDoc,
    mode: dopesheet::time::ruler::RulerMode,
    label: &str,
    field: FieldValue<Tick>,
) {
    match field {
        FieldValue::Uniform(tick) => {
            let mut buf = StackLabel::<64>::new();
            InspectorModel::format_tick(doc.timebase(), mode, tick, &mut buf);
            ui.text(format!("{label}: {}", buf.as_str()));
        }
        FieldValue::Mixed => {
            ui.text_disabled(format!("{label}: Mixed"));
        }
        FieldValue::Empty => {}
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NumericTarget {
    Key(TrackId, KeyId),
    Clip(ClipId),
    Fade(ClipId, bool),
    Marker(MarkerId),
}

#[derive(Clone, Copy, Debug)]
struct NumericDraft {
    id: Id,
    stamp: DocumentStamp,
    session: SessionId,
    target: NumericTarget,
    field: &'static str,
    value: Number,
}

#[derive(Clone, Copy, Debug)]
enum Number {
    Integer(i64),
    Float(f64),
}

struct NumericFields<'a> {
    ui: &'a Ui,
    stamp: DocumentStamp,
    session: SessionId,
    target: Option<NumericTarget>,
    editable: bool,
    previous: Option<NumericDraft>,
    committed: Option<CoalesceKey>,
    next: Option<NumericDraft>,
}

impl NumericFields<'_> {
    fn tick(&mut self, label: &'static str, value: Tick) -> Option<Tick> {
        match self.number(label, Number::Integer(value.0), 0.0)? {
            Number::Integer(value) => Some(Tick(value)),
            Number::Float(_) => None,
        }
    }

    fn float(&mut self, label: &'static str, value: f64, speed: f32) -> Option<f64> {
        match self.number(label, Number::Float(value), speed)? {
            Number::Float(value) => Some(value),
            Number::Integer(_) => None,
        }
    }

    fn number(&mut self, label: &'static str, canonical: Number, speed: f32) -> Option<Number> {
        let ui = self.ui;
        let id = ui.get_id(label);
        let target = self.target?;
        let previous = self.previous.filter(|draft| {
            self.editable && draft.id == id && draft.target == target && draft.field == label
        });
        let mut value = previous.map_or(canonical, |draft| draft.value);
        match &mut value {
            Number::Integer(value) => ui.input_scalar(label, value).build(),
            Number::Float(value) => {
                let drag = ui
                    .drag_config(label)
                    .speed(speed)
                    .flags(DragFlags::NO_ROUND_TO_FORMAT);
                match NumericFormat::new("%.9g") {
                    Ok(format) => drag.display_format(format).build(value),
                    Err(_) => drag.build(value),
                }
            }
        };
        let began = ui.is_item_activated();
        if self.editable && (began || previous.is_some()) && !ui.is_key_pressed(Key::Escape) {
            if ui.is_item_deactivated_after_edit() {
                self.committed = Some(CoalesceKey(u64::from(id.raw())));
                return Some(value);
            }
            if ui.is_item_active() {
                self.next = Some(NumericDraft {
                    id,
                    stamp: self.stamp,
                    session: self.session,
                    target,
                    field: label,
                    value,
                });
            }
        }
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_key_fields(
    fields: &mut NumericFields<'_>,
    doc: &TimelineDoc,
    track: TrackId,
    id: KeyId,
    key: CurveKey,
    unit: UnitTag,
    key_type: KeyframeType,
    caps: Caps,
) -> (Option<KeyFieldEdit>, Option<(EditDelta, &'static str)>) {
    use KeyFieldEdit as Edit;
    let ui = fields.ui;
    let spec = CurveFieldSpec::for_unit(unit);
    fields.editable = caps.contains(Caps::KEY_EDIT | Caps::HISTORY);
    let key_disabled = ui.begin_disabled_with_cond(!fields.editable);
    let mut edit = fields.tick("Tick", key.tick).map(Edit::Tick);
    edit = fields
        .float("Value", key.value, spec.drag_speed as f32)
        .map(Edit::Value)
        .or(edit);
    drop(key_disabled);

    fields.editable = caps.contains(Caps::TANGENT_EDIT | Caps::HISTORY);
    let tangents_disabled = ui.begin_disabled_with_cond(!fields.editable);
    for (label, value, speed, field) in [
        (
            "In dt (ticks)",
            key.tangent.in_dt,
            1_000_000.0,
            Edit::InDt as fn(f64) -> Edit,
        ),
        ("In dv", key.tangent.in_dv, 0.01, Edit::InDv),
        (
            "Out dt (ticks)",
            key.tangent.out_dt,
            1_000_000.0,
            Edit::OutDt,
        ),
        ("Out dv", key.tangent.out_dv, 0.01, Edit::OutDv),
    ] {
        edit = fields.float(label, value, speed).map(field).or(edit);
    }
    drop(tangents_disabled);

    fields.editable = caps.contains(Caps::KEY_EDIT | Caps::HISTORY);
    let key_disabled = ui.begin_disabled_with_cond(!fields.editable);
    if let Some(value) = key.pre_value {
        edit = fields
            .float("Pre-value", value, spec.drag_speed as f32)
            .map(|value| Edit::PreValue(Some(value)))
            .or(edit);
    }
    let mut has_pre_value = key.pre_value.is_some();
    if ui.checkbox("Separate incoming value", &mut has_pre_value) {
        edit = Some(Edit::PreValue(has_pre_value.then_some(key.value)));
    }
    edit = choice(ui, "Key Type", key_type, &KEYFRAME_TYPES, "")
        .filter(|&next| next != key_type)
        .map(Edit::KeyframeType)
        .or(edit);
    drop(key_disabled);

    let can_tan = caps.contains(Caps::TANGENT_EDIT | Caps::HISTORY);
    let _disabled = ui.begin_disabled_with_cond(!can_tan);
    let interp = key.tangent.interpolation;
    let custom;
    let fallback = if let Interpolation::Easing(spec) = interp {
        custom = format!("{:?} {:?}", spec.kind, spec.dir);
        &custom
    } else {
        ""
    };
    edit = choice(ui, "Interpolation", interp, &INTERPOLATIONS, fallback)
        .map(Edit::Interpolation)
        .or(edit);
    edit = choice(ui, "Tangent", key.tangent.tangent_mode, &TANGENT_MODES, "")
        .map(Edit::TangentMode)
        .or(edit);

    let mut weighted = key.tangent.flags.contains(TangentFlags::WEIGHTED);
    let mut mirrored = key.tangent.flags.contains(TangentFlags::MIRRORED_WEIGHT);
    if ui.checkbox("Weighted", &mut weighted) {
        let mut next = key.tangent.flags;
        next = if weighted {
            next | TangentFlags::WEIGHTED
        } else {
            TangentFlags::empty()
        };
        edit = Some(Edit::TangentFlags(next));
    }
    if weighted {
        ui.same_line();
        if ui.checkbox("Mirrored", &mut mirrored) {
            let next = if mirrored {
                TangentFlags::WEIGHTED | TangentFlags::MIRRORED_WEIGHT
            } else {
                TangentFlags::WEIGHTED
            };
            edit = Some(Edit::TangentFlags(next));
        }
    }

    let mut handle_delta = None;
    if ui.small_button("Break")
        && let Ok(d) = plan_break_tangents(doc, &[(track, id)])
        && !d.forward_ops.is_empty()
    {
        handle_delta = Some((d, "Break tangents"));
    }
    ui.same_line();
    if ui.small_button("Unify")
        && let Ok(d) = plan_unify_tangents(doc, &[(track, id)])
        && !d.forward_ops.is_empty()
    {
        handle_delta = Some((d, "Unify tangents"));
    }
    ui.same_line();
    if ui.small_button("Flatten")
        && let Ok(d) = plan_flatten_tangents(doc, &[(track, id)])
        && !d.forward_ops.is_empty()
    {
        handle_delta = Some((d, "Flatten tangents"));
    }

    (edit, handle_delta)
}

fn draw_clip_fields(
    fields: &mut NumericFields<'_>,
    doc: &TimelineDoc,
    clip: &Clip,
    playhead_tick: Tick,
) -> (Option<ClipFieldEdit>, Option<(EditDelta, &'static str)>) {
    use ClipFieldEdit as Edit;
    let ui = fields.ui;
    let mut edit = None;
    let mut warp_delta = None;
    for (label, value, field) in [
        ("Start (ticks)", clip.start, Edit::Start as fn(Tick) -> Edit),
        ("Duration", clip.duration, Edit::Duration),
        ("Source in", clip.source_in, Edit::SourceIn),
        (
            "Fade in",
            clip.fades.incoming.map_or(Tick::ZERO, |fade| fade.duration),
            Edit::FadeIn,
        ),
        (
            "Fade out",
            clip.fades.outgoing.map_or(Tick::ZERO, |fade| fade.duration),
            Edit::FadeOut,
        ),
    ] {
        edit = fields.tick(label, value).map(field).or(edit);
    }
    for (incoming, label, fade) in [
        (true, "In curve", clip.fades.incoming),
        (false, "Out curve", clip.fades.outgoing),
    ] {
        if let Some(fade) = fade {
            let _scope = ui.push_id(label);
            fields.target = Some(NumericTarget::Fade(clip.id, incoming));
            if let Some(envelope) = fade_fields(fields, label, fade) {
                edit = Some(Edit::FadeEnvelope {
                    incoming,
                    envelope: Some(envelope),
                });
            }
        }
    }
    fields.target = Some(NumericTarget::Clip(clip.id));
    edit = choice(
        ui,
        "Loop mode",
        clip.loop_mode,
        &[
            ("Clamp", ClipLoopMode::Clamp),
            ("Loop", ClipLoopMode::Loop),
            ("Ping-Pong", ClipLoopMode::PingPong),
        ],
        "",
    )
    .map(Edit::LoopMode)
    .or(edit);
    match clip.time_warp {
        ClipTimeWarp::Linear(speed) => {
            edit = fields
                .float("Speed (x)", speed, 0.01)
                .map(Edit::LinearSpeed)
                .or(edit);
            if ui.button("Enable TimeWarp Curve")
                && let Ok(delta) = plan_enable_clip_time_warp_curve(
                    doc,
                    clip.id,
                    TimeWarpConvertPolicy::Approximate,
                )
                && !delta.forward_ops.is_empty()
            {
                warp_delta = Some((delta, "Enable TimeWarp curve"));
            }
        }
        ClipTimeWarp::Curve(reference) => {
            let track = reference.track_id();
            let name = doc
                .track(track)
                .map_or("", |entry| entry.properties().name.as_str());
            ui.text_wrapped(format!("Warp curve  {name} [{track:?}]"));
            if ui.button("Insert Ramp Point @ Playhead")
                && let Ok(delta) = plan_insert_speed_ramp_point(doc, clip.id, playhead_tick, true)
                && !delta.forward_ops.is_empty()
            {
                warp_delta = Some((delta, "Insert speed ramp point"));
            }
            if ui.button("Convert to Linear (1.0x)") {
                edit = Some(Edit::ConvertToLinear);
            }
        }
    }
    (edit, warp_delta)
}

fn choice<T: Copy + PartialEq>(
    ui: &Ui,
    label: &str,
    current: T,
    options: &[(&str, T)],
    fallback: &str,
) -> Option<T> {
    let preview = options
        .iter()
        .find_map(|&(name, value)| (value == current).then_some(name));
    let _combo = ui.begin_combo(label, preview.unwrap_or(fallback))?;
    for &(name, value) in options {
        if ui
            .selectable_config(name)
            .selected(value == current)
            .build()
        {
            return Some(value);
        }
    }
    None
}

fn fade_fields(
    fields: &mut NumericFields<'_>,
    label: &str,
    mut fade: dopesheet::FadeEnvelope,
) -> Option<dopesheet::FadeEnvelope> {
    use dopesheet::FadeCurve::{CubicBezier, Exponential, Linear, SmoothStep};
    let original = fade;
    let kind = match fade.curve {
        Linear => 0,
        SmoothStep => 1,
        CubicBezier { .. } => 2,
        Exponential { .. } => 3,
    };
    if let Some(next) = choice(
        fields.ui,
        label,
        kind,
        &[
            ("Linear", 0),
            ("SmoothStep", 1),
            ("CubicBezier", 2),
            ("Exponential", 3),
        ],
        "",
    ) && next != kind
    {
        fade.curve = match next {
            0 => Linear,
            1 => SmoothStep,
            2 => CubicBezier {
                x1: 0.25,
                y1: 0.,
                x2: 0.75,
                y2: 1.,
            },
            _ => Exponential { exponent: 2. },
        };
    }
    if let Some(start) = fields.tick("Start tick", fade.start) {
        fade.start = start;
    }
    match &mut fade.curve {
        CubicBezier { x1, y1, x2, y2 } => {
            for (axis, value) in [("X1", x1), ("Y1", y1), ("X2", x2), ("Y2", y2)] {
                if let Some(next) = fields.float(axis, *value, 0.01) {
                    *value = next.clamp(0., 1.);
                }
            }
        }
        Exponential { exponent } => {
            if let Some(next) = fields.float("Exponent", *exponent, 0.01)
                && next > 0.
            {
                *exponent = next;
            }
        }
        _ => {}
    }
    (fade != original).then_some(fade)
}
