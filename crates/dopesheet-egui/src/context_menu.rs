use dopesheet::curve::{
    BakeOptions, Extrapolation, Interpolation, SimplifyOptions, SmoothOptions, TangentMode,
};
use dopesheet::error::{CoreError, Result};
use dopesheet::interaction::{
    EditCapabilities as Caps, HitTarget, KeyClipboard, MirrorAxis, PasteOptions, PasteTimeMode,
    QuantizeGrid, TimelineSession, TrackMapping, plan_breakdown_tween, plan_time_extend,
};
use dopesheet::model::{TimelineDoc, TrackKind};
use dopesheet::studio::{
    ContextActionPlan, ContextKind, ContextMenuModel, MenuEntry, StudioContextAction,
};
use dopesheet::{
    ClipId, DopesheetWorkspace, MultiViewHost, SessionId, Tick, TimelineEditor, TrackId,
};
use egui::{Button, RichText, Ui};

/// Legacy authoring commands executed against the saved right-click target.
///
/// New code can dispatch [`dopesheet::studio::StudioContextAction`] directly through
/// [`ContextMenuState::execute_studio`] / [`ContextMenuState::execute_studio_pane`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ContextAction {
    Interpolation(Interpolation),
    Tangent(TangentMode),
    Extrapolation {
        pre: Option<Extrapolation>,
        post: Option<Extrapolation>,
    },
    Copy,
    /// Paste the clipboard on the hit track at the captured time.
    Paste,
    Delete,
    Mirror(MirrorAxis),
    Breakdown {
        at_tick: Tick,
        factor: f64,
    },
    Quantize(QuantizeGrid),
    Simplify(SimplifyOptions),
    Smooth(SmoothOptions),
    Bake(BakeOptions),
    ResetClipFades,
    SplitClipAtClick,
}

/// Outcome returned when dispatching a [`StudioContextAction`] through [`ContextMenuState`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ContextExecutionResult {
    /// True when a document mutation was published immediately.
    pub published: bool,
    /// True when session-only state (ghost curves, curve pins, isolation) changed.
    pub session_changed: bool,
    /// Set when the user chose `Rename Track` and the outliner should begin inline rename.
    pub begin_rename: Option<TrackId>,
    /// Set when the user chose `Drill Into Sub-Sequence` on a clip.
    pub drill_into_clip: Option<ClipId>,
}

/// A branch-bound context menu for a timeline editor backed directly by
/// [`dopesheet::studio::ContextMenuModel`].
///
/// Right-clicking a selected key/clip/marker acts on the current multi-selection of that kind;
/// right-clicking an unselected object targets only the clicked object.
#[derive(Debug, Default)]
pub struct ContextMenuState {
    model: ContextMenuModel,
    track_kind: Option<std::mem::Discriminant<TrackKind>>,
    clipboard: Option<KeyClipboard>,
    clipboard_pending: bool,
}

impl ContextMenuState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Locks the target using the core hit oracle in the current filtered projection.
    /// Synchronize the session after external edits before opening the menu.
    pub fn lock_target(
        &mut self,
        doc: &TimelineDoc,
        session: &TimelineSession,
        local_px: (f32, f32),
    ) -> Result<HitTarget> {
        self.clear_target();
        let locked = self.model.lock_target(doc, session, local_px)?;
        let hit = locked.hit;
        if let Some(track) = locked.track {
            let kind = doc
                .track(track)
                .ok_or(CoreError::InvalidHandle("track"))?
                .kind();
            self.track_kind = Some(std::mem::discriminant(kind));
        }
        Ok(hit)
    }

    /// Returns the locked right-click hit target if the menu is active.
    pub fn hit(&self) -> Option<HitTarget> {
        self.model.locked().map(|target| target.hit)
    }

    /// Underlying locked context target from [`ContextMenuModel`].
    pub fn locked(&self) -> Option<&dopesheet::studio::LockedContextTarget> {
        self.model.locked()
    }

    /// Clipboard last staged here or observed during a clipboard action.
    pub fn clipboard(&self) -> Option<&KeyClipboard> {
        self.clipboard.as_ref()
    }

    /// Stages a clipboard for the workspace on the next successful target validation.
    pub fn set_clipboard(&mut self, clipboard: KeyClipboard) {
        self.clipboard = Some(clipboard);
        self.clipboard_pending = true;
    }

    pub(crate) fn clear_target(&mut self) {
        self.model.clear();
        self.track_kind = None;
    }

    /// Executes a legacy [`ContextAction`] against a single-view workspace.
    /// Returns true only on publication. External approval leaves the proposal on the workspace.
    pub fn execute(
        &mut self,
        workspace: &mut DopesheetWorkspace,
        action: ContextAction,
    ) -> Result<bool> {
        self.apply(&mut TimelineEditor::Workspace(workspace), action)
    }

    /// Executes a legacy [`ContextAction`] using the shared host's commit and history policies.
    pub fn execute_pane(
        &mut self,
        host: &mut MultiViewHost,
        pane: SessionId,
        action: ContextAction,
    ) -> Result<bool> {
        self.apply(&mut host.editor(pane)?, action)
    }

    /// Executes a [`StudioContextAction`] against a single-view workspace.
    pub fn execute_studio(
        &mut self,
        workspace: &mut DopesheetWorkspace,
        action: StudioContextAction,
    ) -> Result<ContextExecutionResult> {
        self.apply_studio(&mut TimelineEditor::Workspace(workspace), action)
    }

    /// Executes a [`StudioContextAction`] using the shared host's commit and history policies.
    pub fn execute_studio_pane(
        &mut self,
        host: &mut MultiViewHost,
        pane: SessionId,
        action: StudioContextAction,
    ) -> Result<ContextExecutionResult> {
        self.apply_studio(&mut host.editor(pane)?, action)
    }

    fn validate_locked<'a>(
        &self,
        doc: &'a TimelineDoc,
    ) -> Result<(
        &dopesheet::studio::LockedContextTarget,
        Option<TrackId>,
        Option<&'a TrackKind>,
    )> {
        let locked = self
            .model
            .locked()
            .ok_or(CoreError::EditRejected("no context menu target"))?;
        doc.validate_stamp(locked.stamp)?;
        let Some(track) = locked.track else {
            return Ok((locked, None, None));
        };
        let kind = doc
            .track(track)
            .ok_or(CoreError::InvalidHandle("track"))?
            .kind();
        if self
            .track_kind
            .is_some_and(|expected| std::mem::discriminant(kind) != expected)
        {
            return Err(CoreError::TrackKindMismatch { track });
        }
        if let Some(key) = locked.primary_key {
            let valid = match kind {
                TrackKind::Curve(curve) => curve.dense_index(key).is_some(),
                TrackKind::Quat(curve) => curve.dense_index(key).is_some(),
                TrackKind::Discrete(curve) => curve.dense_index(key).is_some(),
                _ => false,
            };
            if !valid {
                return Err(CoreError::InvalidHandle("key"));
            }
        }
        Ok((locked, Some(track), Some(kind)))
    }

    pub(crate) fn apply(
        &mut self,
        target: &mut TimelineEditor<'_>,
        action: ContextAction,
    ) -> Result<bool> {
        if let ContextAction::Breakdown { at_tick, factor } = action {
            let (_, track, _) = self.validate_locked(target.doc())?;
            let track = track.ok_or(CoreError::EditRejected("context target has no track"))?;
            target.doc().ensure_track_editable(track)?;
            let outcome = plan_breakdown_tween(target.doc(), &[track], at_tick, factor, None)?;
            return Ok(target.apply_outcome(outcome, "Breakdown tween")?.is_some());
        }
        let studio_action = match action {
            ContextAction::Interpolation(i) => StudioContextAction::SetInterpolation(i),
            ContextAction::Tangent(t) => StudioContextAction::SetTangentMode(t),
            ContextAction::Extrapolation { pre, post } => {
                StudioContextAction::SetExtrapolation { pre, post }
            }
            ContextAction::Copy => StudioContextAction::CopyKeys,
            ContextAction::Paste => StudioContextAction::PasteKeys,
            ContextAction::Delete => StudioContextAction::DeleteTarget,
            ContextAction::Mirror(axis) => StudioContextAction::MirrorKeys(axis),
            ContextAction::Breakdown { .. } => unreachable!(),
            ContextAction::Quantize(grid) => StudioContextAction::QuantizeKeys(grid),
            ContextAction::Simplify(opts) => StudioContextAction::SimplifyTrack(opts),
            ContextAction::Smooth(opts) => StudioContextAction::SmoothTrack(opts),
            ContextAction::Bake(opts) => StudioContextAction::BakeTrack(opts),
            ContextAction::ResetClipFades => StudioContextAction::ResetClipFades,
            ContextAction::SplitClipAtClick => StudioContextAction::SplitClipAtClick,
        };
        Ok(self.apply_studio(target, studio_action)?.published)
    }

    pub(crate) fn apply_studio(
        &mut self,
        target: &mut TimelineEditor<'_>,
        action: StudioContextAction,
    ) -> Result<ContextExecutionResult> {
        let locked = {
            let (locked, _, _) = self.validate_locked(target.doc())?;
            locked.clone()
        };
        if self.clipboard_pending {
            target.set_clipboard(self.clipboard.clone());
            self.clipboard_pending = false;
        }
        let caps = target.edit_capabilities();

        match action {
            StudioContextAction::CaptureGhostCurves => {
                let tracks = collect_ghost_capture_tracks(target, locked.track);
                if tracks.is_empty() {
                    return Ok(ContextExecutionResult::default());
                }
                let count = target.capture_ghost_curves(&tracks)?;
                return Ok(ContextExecutionResult {
                    session_changed: count > 0,
                    ..Default::default()
                });
            }
            StudioContextAction::ToggleGhostCurves => {
                let changed = !target.session().ghost_curves().is_empty();
                if changed {
                    target.toggle_ghost_curves();
                }
                return Ok(ContextExecutionResult {
                    session_changed: changed,
                    ..Default::default()
                });
            }
            StudioContextAction::ClearGhostCurves => {
                let changed = !target.session().ghost_curves().is_empty();
                if changed {
                    target.clear_ghost_curves();
                }
                return Ok(ContextExecutionResult {
                    session_changed: changed,
                    ..Default::default()
                });
            }
            StudioContextAction::RestoreGhostCurve(track) => {
                if !caps.contains(Caps::KEY_EDIT) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
                let published = target.restore_ghost_curve(track)?.is_some();
                return Ok(ContextExecutionResult {
                    published,
                    ..Default::default()
                });
            }
            StudioContextAction::TogglePinCurve(track) => {
                target.toggle_pin_curve(track);
                return Ok(ContextExecutionResult {
                    session_changed: true,
                    ..Default::default()
                });
            }
            StudioContextAction::TogglePinRow(track) => {
                target
                    .doc()
                    .track(track)
                    .ok_or(CoreError::InvalidHandle("track"))?;
                target.toggle_pin_row(track);
                return Ok(ContextExecutionResult {
                    session_changed: true,
                    ..Default::default()
                });
            }
            StudioContextAction::SetCurveIsolation(mode) => {
                target.set_curve_isolation(mode);
                return Ok(ContextExecutionResult {
                    session_changed: true,
                    ..Default::default()
                });
            }
            StudioContextAction::TimeExtend(spec) => {
                if !caps.contains(Caps::KEY_EDIT) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
                if spec.delta == Tick::ZERO {
                    return Ok(ContextExecutionResult::default());
                }
                let delta = {
                    let doc = target.doc();
                    let session = target.session();
                    let query = session.pane_query(doc)?;
                    let mut tracks = Vec::new();
                    for row in 0..query.row_count() {
                        let Some(t) = query.track_at_row(row) else {
                            continue;
                        };
                        let Some(entry) = doc.track(t) else {
                            continue;
                        };
                        if matches!(
                            entry.kind(),
                            TrackKind::Curve(_) | TrackKind::Quat(_) | TrackKind::Discrete(_)
                        ) && doc.ensure_track_editable(t).is_ok()
                            && !tracks.contains(&t)
                        {
                            tracks.push(t);
                        }
                    }
                    if tracks.is_empty() {
                        return Ok(ContextExecutionResult::default());
                    }
                    let delta = plan_time_extend(doc, spec, &tracks)?;
                    if delta.forward_ops.is_empty() {
                        return Ok(ContextExecutionResult::default());
                    }
                    if !caps.allows_delta(doc, &delta) {
                        return Err(CoreError::EditRejected("missing edit capability"));
                    }
                    delta
                };
                let published = target.apply_edit(&delta, "Time extend")?.is_some();
                return Ok(ContextExecutionResult {
                    published,
                    ..Default::default()
                });
            }
            StudioContextAction::RenameTrack(track) => {
                if !caps.contains(Caps::TRACK_PROPERTIES) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
                target.doc().ensure_track_editable(track)?;
                return Ok(ContextExecutionResult {
                    begin_rename: Some(track),
                    ..Default::default()
                });
            }
            StudioContextAction::DrillIntoSubSequence(clip) => {
                target
                    .doc()
                    .clip(clip)
                    .ok_or(CoreError::InvalidHandle("clip"))?;
                return Ok(ContextExecutionResult {
                    drill_into_clip: Some(clip),
                    ..Default::default()
                });
            }
            StudioContextAction::CopyKeys => {
                if !caps.contains(Caps::CLIPBOARD) {
                    return Err(CoreError::EditRejected("clipboard disabled"));
                }
                let plan = self
                    .model
                    .plan_action(target.doc(), target.clipboard(), action)?;
                if let ContextActionPlan::Copied(clip) = plan {
                    self.clipboard = Some(clip.clone());
                    target.set_clipboard(Some(clip));
                }
                return Ok(ContextExecutionResult::default());
            }
            StudioContextAction::PasteKeys => {
                if !caps.contains(Caps::CLIPBOARD | Caps::KEY_EDIT) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
                self.clipboard = target.clipboard().cloned();
                if self.clipboard.is_none() {
                    return Err(CoreError::EditRejected("key clipboard is empty"));
                }
                let collision_policy = target.session().key_collision_policy;
                let track_mapping = locked
                    .track
                    .filter(|&t| {
                        matches!(
                            target
                                .doc()
                                .track(t)
                                .map(dopesheet::model::TrackEntry::kind),
                            Some(TrackKind::Curve(_) | TrackKind::Quat(_) | TrackKind::Discrete(_))
                        )
                    })
                    .map_or(TrackMapping::SameTracks, TrackMapping::SingleTargetTrack);
                let published = target.paste_from_clipboard(PasteOptions {
                    time_mode: PasteTimeMode::AtPlayhead(locked.tick),
                    track_mapping,
                    collision_policy,
                    ..PasteOptions::default()
                })?;
                return Ok(ContextExecutionResult {
                    published,
                    ..Default::default()
                });
            }
            StudioContextAction::RippleDeleteSelection => {
                if !caps.contains(Caps::CLIP_EDIT) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
                let doc = target.doc();
                let session = target.session();
                let clips = if locked.target_clips.is_empty() {
                    session.selection.clips.as_slice()
                } else {
                    locked.target_clips.as_slice()
                };
                if clips.is_empty() {
                    return Ok(ContextExecutionResult::default());
                }
                let mut tracks = session.ripple_tracks.clone();
                for &cid in clips {
                    if let Some(owner) = doc.clip_owner(cid) {
                        tracks.push(owner);
                    }
                }
                tracks.sort_unstable();
                tracks.dedup();
                let delta = match dopesheet::nle::plan_ripple_delete_clips(
                    doc,
                    clips,
                    &tracks,
                    session.ripple_options,
                    session.profile.nle_options,
                ) {
                    Ok(dopesheet::nle::PlanOutcome::Changed(plan)) => plan.delta,
                    Ok(dopesheet::nle::PlanOutcome::NoChange) => {
                        return Ok(ContextExecutionResult::default());
                    }
                    Err(dopesheet::nle::PlanError::Core(err)) => return Err(err),
                    Err(dopesheet::nle::PlanError::Blocked(_)) => {
                        return Err(CoreError::EditRejected(
                            "ripple delete blocked by clip constraints",
                        ));
                    }
                };
                let published = target
                    .apply_edit(&delta, "Ripple delete selection")?
                    .is_some();
                return Ok(ContextExecutionResult {
                    published,
                    ..Default::default()
                });
            }
            StudioContextAction::InsertGapAtPlayhead => {
                if !caps.contains(Caps::CLIP_EDIT) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
                let doc = target.doc();
                let session = target.session();
                let at = session.playback().playhead().floor_tick();
                let duration = Tick(doc.timebase().ticks_per_second.max(1));
                let mut tracks = if session.ripple_tracks.is_empty() {
                    let query = session.pane_query(doc)?;
                    let mut visible = Vec::new();
                    for row in 0..query.row_count() {
                        let Some(t) = query.track_at_row(row) else {
                            continue;
                        };
                        let Some(entry) = doc.track(t) else {
                            continue;
                        };
                        let allowed = match entry.kind() {
                            TrackKind::Clip(_) => caps.contains(Caps::CLIP_EDIT),
                            TrackKind::Marker(_) => caps.contains(Caps::MARKER_EDIT),
                            _ => false,
                        };
                        if allowed && doc.ensure_track_editable(t).is_ok() {
                            visible.push(t);
                        }
                    }
                    visible
                } else {
                    session.ripple_tracks.clone()
                };
                tracks.sort_unstable();
                tracks.dedup();
                if tracks.is_empty() {
                    return Ok(ContextExecutionResult::default());
                }
                let delta = match dopesheet::nle::plan_insert_gap(
                    doc,
                    &tracks,
                    at,
                    duration,
                    session.ripple_options,
                    session.profile.nle_options,
                ) {
                    Ok(dopesheet::nle::PlanOutcome::Changed(plan)) => plan.delta,
                    Ok(dopesheet::nle::PlanOutcome::NoChange) => {
                        return Ok(ContextExecutionResult::default());
                    }
                    Err(dopesheet::nle::PlanError::Core(err)) => return Err(err),
                    Err(dopesheet::nle::PlanError::Blocked(_)) => {
                        return Err(CoreError::EditRejected(
                            "insert gap blocked by clip constraints",
                        ));
                    }
                };
                let published = target.apply_edit(&delta, "Insert gap")?.is_some();
                return Ok(ContextExecutionResult {
                    published,
                    ..Default::default()
                });
            }
            _ => {}
        }

        if let Some(track) = locked.track
            && matches!(
                action,
                StudioContextAction::SetInterpolation(_)
                    | StudioContextAction::SetTangentMode(_)
                    | StudioContextAction::SetKeyframeType(_)
                    | StudioContextAction::BreakTangents
                    | StudioContextAction::UnifyTangents
                    | StudioContextAction::FlattenTangents
                    | StudioContextAction::SetTangentWeighted { .. }
                    | StudioContextAction::SetExtrapolation { .. }
                    | StudioContextAction::MirrorKeys(_)
                    | StudioContextAction::Breakdown { .. }
                    | StudioContextAction::QuantizeKeys(_)
                    | StudioContextAction::SimplifyTrack(_)
                    | StudioContextAction::SmoothTrack(_)
                    | StudioContextAction::BakeTrack(_)
            )
        {
            target.doc().ensure_track_editable(track)?;
        }

        let plan = self
            .model
            .plan_action(target.doc(), target.clipboard(), action)?;
        match plan {
            ContextActionPlan::NoChange => Ok(ContextExecutionResult::default()),
            ContextActionPlan::Copied(clip) => {
                self.clipboard = Some(clip.clone());
                target.set_clipboard(Some(clip));
                Ok(ContextExecutionResult::default())
            }
            ContextActionPlan::Edit { delta, label } => {
                if !caps.allows_delta(target.doc(), &delta) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
                let published = target.apply_edit(&delta, label)?.is_some();
                Ok(ContextExecutionResult {
                    published,
                    ..Default::default()
                })
            }
        }
    }

    pub(crate) fn menu(
        &self,
        ui: &mut Ui,
        doc: &TimelineDoc,
        session: &TimelineSession,
        has_clipboard: bool,
    ) -> Option<StudioContextAction> {
        let (target, track, kind) = match self.validate_locked(doc) {
            Ok(valid) => valid,
            Err(error) => {
                if self.model.locked().is_none() {
                    ui.label("Right-click a key, clip, marker, or track");
                } else {
                    ui.label(error.to_string());
                    ui.label("Reopen the menu to refresh the target.");
                }
                return None;
            }
        };
        if let Some(track) = track
            && let Some(entry) = doc.track(track)
        {
            ui.strong(&entry.properties().name);
            ui.separator();
        }
        let mut entries = self.model.build_menu_entries(doc, session, target.kind);
        let clipboard_available = has_clipboard || self.clipboard_pending;
        // Offer Paste Keys when right-clicking a key-track row directly on the canvas.
        if target.kind == ContextKind::TrackRow
            && matches!(
                kind,
                Some(TrackKind::Curve(_) | TrackKind::Quat(_) | TrackKind::Discrete(_))
            )
        {
            let can_paste = clipboard_available
                && session
                    .edit_capabilities()
                    .contains(Caps::CLIPBOARD | Caps::KEY_EDIT)
                && track.is_some_and(|t| doc.ensure_track_editable(t).is_ok());
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::Action {
                action: StudioContextAction::PasteKeys,
                label: "Paste Keys Here",
                shortcut: Some("Ctrl+V"),
                enabled: can_paste,
                checked: false,
            });
        }
        let mut selected = None;
        render_menu_entries(ui, &entries, clipboard_available, &mut selected);
        selected
    }
}

fn render_menu_entries(
    ui: &mut Ui,
    entries: &[MenuEntry],
    has_clipboard: bool,
    selected: &mut Option<StudioContextAction>,
) {
    for entry in entries {
        match entry {
            MenuEntry::Separator => {
                ui.separator();
            }
            MenuEntry::Submenu { label, entries } => {
                ui.menu_button(*label, |ui| {
                    render_menu_entries(ui, entries, has_clipboard, selected);
                });
            }
            MenuEntry::Action {
                action,
                label,
                shortcut,
                enabled,
                checked,
            } => {
                let effective_enabled = if matches!(action, StudioContextAction::PasteKeys) {
                    *enabled && has_clipboard
                } else {
                    *enabled
                };
                let text = if *checked {
                    RichText::new(format!("✓ {label}"))
                } else {
                    RichText::new(*label)
                };
                let mut button = Button::new(text);
                if let Some(sc) = shortcut {
                    button = button.shortcut_text(*sc);
                }
                if ui.add_enabled(effective_enabled, button).clicked() {
                    *selected = Some(*action);
                    ui.close();
                }
            }
        }
    }
}

fn collect_ghost_capture_tracks(
    target: &TimelineEditor<'_>,
    fallback: Option<TrackId>,
) -> Vec<TrackId> {
    let doc = target.doc();
    let session = target.session();
    let mut tracks = Vec::new();
    let push_curve = |tracks: &mut Vec<TrackId>, t: TrackId| {
        if doc.curve_track(t).is_ok() && !tracks.contains(&t) {
            tracks.push(t);
        }
    };
    if let Some(t) = fallback {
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
