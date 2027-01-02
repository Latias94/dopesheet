use dear_imgui_rs::Ui;
use dopesheet::curve::{
    BakeOptions, BakeStep, EasingDir, EasingKind, EasingSpec, Extrapolation, Interpolation,
    SimplifyOptions, SmoothFilter, SmoothOptions, TangentMode, plan_clean_redundant_keys,
};
use dopesheet::error::{CoreError, Result};
use dopesheet::interaction::{
    ClipboardTrack, EditCapabilities as Caps, HitTarget, KeyClipboard, MirrorAxis, PasteOptions,
    PasteTimeMode, QuantizeGrid, SelectionSet, TimelineSession, TrackMapping, plan_breakdown_tween,
    plan_duplicate_keys, plan_quantize_keys,
};
use dopesheet::model::preview::KeyCollisionPolicy;
use dopesheet::model::{TimelineDoc, TrackKind};
use dopesheet::studio::{
    ContextExecutionPlan, ContextKind, ContextMenuModel, LockedContextTarget, MenuEntry,
    StudioContextAction,
};
use dopesheet::{ClipId, DopesheetWorkspace, KeyId, TimelineEditor, TrackId};

use crate::viewport_bars::with_session_and_doc;

pub(crate) const INTERPOLATIONS: [(&str, Interpolation); 9] = [
    ("Constant", Interpolation::Constant),
    ("Linear", Interpolation::Linear),
    ("Cubic Bezier", Interpolation::CubicBezier),
    ("Sine In", easing(EasingKind::Sine, EasingDir::In)),
    ("Sine Out", easing(EasingKind::Sine, EasingDir::Out)),
    ("Cubic In/Out", easing(EasingKind::Cubic, EasingDir::InOut)),
    ("Back Out", easing(EasingKind::Back, EasingDir::Out)),
    ("Bounce Out", easing(EasingKind::Bounce, EasingDir::Out)),
    ("Elastic Out", easing(EasingKind::Elastic, EasingDir::Out)),
];

const fn easing(kind: EasingKind, dir: EasingDir) -> Interpolation {
    Interpolation::Easing(EasingSpec { kind, dir })
}

pub(crate) const TANGENT_MODES: [(&str, TangentMode); 5] = [
    ("Auto Clamped", TangentMode::AutoClamped),
    ("Auto", TangentMode::Auto),
    ("Vector", TangentMode::Vector),
    ("Aligned", TangentMode::Aligned),
    ("Free", TangentMode::Free),
];

/// Action on the item hit when the menu opened. Key actions use the captured key selection if
/// the hit key was already selected. Curve processing acts on the hit track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextMenuAction {
    Select,
    Interpolation(Interpolation),
    TangentMode(TangentMode),
    PreExtrapolation(Extrapolation),
    PostExtrapolation(Extrapolation),
    Copy,
    PasteAtPlayhead,
    PasteAtHit,
    /// Offsets by one document frame. A collision rejects the edit.
    Duplicate,
    /// Reflects selected times about the playhead.
    MirrorTime,
    /// Reflects selected scalar values about zero.
    MirrorValue,
    BreakdownTween,
    QuantizeFrames,
    Simplify,
    Smooth,
    Bake,
    CleanRedundantKeys,
    /// Deletes the locked target key(s), clip(s), or marker(s).
    Delete,
    /// Clears incoming and outgoing fade envelopes on the locked clip(s).
    ResetClipFades,
    /// Splits the locked clip at the right-clicked tick.
    SplitClipAtHit,
    /// Toggles pane-local sticky top-row pinning on the locked track row.
    TogglePinRow,
    /// Shifts keys on one side of a stationary pivot tick across visible editable tracks.
    TimeExtend(dopesheet::TimeExtend),
}

/// Side effects produced when a context menu item is activated inside [`TimelineWidget`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PopupOutcome {
    pub changed: bool,
    pub begin_rename: Option<TrackId>,
    pub drill_into_clip: Option<ClipId>,
}

/// Per-widget context menu target backed by [`dopesheet::studio::ContextMenuModel`].
#[derive(Debug, Default)]
pub struct ContextMenuState {
    model: ContextMenuModel,
}

impl ContextMenuState {
    /// Hit-tests the canvas point and captures the document head and action scope at that instant.
    /// Returns `false` when the point has no actionable target for the menu.
    pub fn open(
        &mut self,
        doc: &TimelineDoc,
        session: &TimelineSession,
        local_px: (f32, f32),
    ) -> Result<bool> {
        self.model.clear();
        let locked = self.model.lock_target(doc, session, local_px)?;
        if locked.kind == ContextKind::Empty {
            let entries = self
                .model
                .build_menu_entries(doc, session, ContextKind::Empty);
            if !has_enabled_menu_entry(&entries) {
                self.model.clear();
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Returns the original hit while the menu target is held.
    pub fn target(&self) -> Option<HitTarget> {
        self.model.locked().map(|locked| locked.hit)
    }

    /// Returns the studio context target classification while the menu is held.
    pub fn kind(&self) -> Option<ContextKind> {
        self.model.locked().map(|locked| locked.kind)
    }

    /// Builds the declarative [`MenuEntry`] tree from [`ContextMenuModel::build_menu_entries`].
    pub fn build_entries(&self, doc: &TimelineDoc, session: &TimelineSession) -> Vec<MenuEntry> {
        let kind = self.kind().unwrap_or(ContextKind::Empty);
        self.model.build_menu_entries(doc, session, kind)
    }

    pub(crate) fn close(&mut self) {
        self.model.clear();
    }

    /// Executes any v0.8 [`StudioContextAction`] through [`ContextMenuModel::execute_action`].
    pub fn execute_studio_action(
        &mut self,
        ws: &mut DopesheetWorkspace,
        action: StudioContextAction,
    ) -> Result<ContextExecutionPlan> {
        self.execute_studio_action_in_view(&mut ws.editor(), action)
    }

    /// Validates the captured target and dispatches under the workspace commit policy.
    /// Returns whether the document or selection changed. Copy updates the workspace clipboard.
    pub fn dispatch(
        &mut self,
        ws: &mut DopesheetWorkspace,
        action: ContextMenuAction,
    ) -> Result<bool> {
        self.dispatch_to_view(&mut ws.editor(), action)
    }

    fn execute_studio_action_in_view(
        &mut self,
        view: &mut TimelineEditor<'_>,
        action: StudioContextAction,
    ) -> Result<ContextExecutionPlan> {
        let clipboard = view.clipboard().cloned();
        let plan = with_session_and_doc(view, |session, doc| {
            self.model
                .execute_action(doc, session, clipboard.as_ref(), action)
        })?;
        match plan {
            ContextExecutionPlan::NoChange => Ok(ContextExecutionPlan::NoChange),
            ContextExecutionPlan::SessionOnly => {
                if matches!(
                    action,
                    StudioContextAction::TogglePinRow(_)
                        | StudioContextAction::TogglePinCurve(_)
                        | StudioContextAction::SetCurveIsolation(_)
                ) {
                    with_session_and_doc(view, |session, doc| {
                        if session.viewport.validate_for_projection().is_ok() {
                            session.reconcile_viewport(doc)
                        } else {
                            Ok(false)
                        }
                    })?;
                }
                view.sync_links()?;
                Ok(ContextExecutionPlan::SessionOnly)
            }
            ContextExecutionPlan::Copied(clip) => {
                view.set_clipboard(Some(clip.clone()));
                Ok(ContextExecutionPlan::Copied(clip))
            }
            ContextExecutionPlan::Edit { delta, label } => {
                let applied = view.apply_edit(&delta, label)?.is_some();
                if applied {
                    Ok(ContextExecutionPlan::Edit { delta, label })
                } else {
                    Ok(ContextExecutionPlan::NoChange)
                }
            }
            ContextExecutionPlan::BeginRename(track) => {
                Ok(ContextExecutionPlan::BeginRename(track))
            }
            ContextExecutionPlan::DrillIntoClip(clip) => {
                Ok(ContextExecutionPlan::DrillIntoClip(clip))
            }
        }
    }

    fn dispatch_to_view(
        &mut self,
        view: &mut TimelineEditor<'_>,
        action: ContextMenuAction,
    ) -> Result<bool> {
        use ContextMenuAction as Action;

        let locked = self
            .model
            .locked()
            .ok_or(CoreError::EditRejected("no context menu target"))?;
        let doc = view.doc();
        if matches!(action, Action::TogglePinRow | Action::TimeExtend(_)) {
            doc.validate_stamp(locked.stamp)?;
            let studio_action = match action {
                Action::TogglePinRow => {
                    let track = locked
                        .track
                        .ok_or(CoreError::EditRejected("context target has no track"))?;
                    StudioContextAction::TogglePinRow(track)
                }
                Action::TimeExtend(spec) => StudioContextAction::TimeExtend(spec),
                _ => unreachable!(),
            };
            let plan = self.execute_studio_action_in_view(view, studio_action)?;
            return Ok(matches!(
                plan,
                ContextExecutionPlan::SessionOnly | ContextExecutionPlan::Edit { .. }
            ));
        }
        validate_locked(locked, doc)?;
        let track = locked
            .track
            .ok_or(CoreError::EditRejected("context target has no track"))?;
        let playhead = view.playback().playhead().floor_tick();
        let rate = doc.timebase().frame_rate;
        let key_selection = || SelectionSet {
            keys: locked.target_keys.clone(),
            ..SelectionSet::default()
        };
        let reject = KeyCollisionPolicy::Reject;

        let studio_action = match action {
            Action::Select if !view.edit_capabilities().contains(Caps::SELECTION) => {
                return Err(CoreError::EditRejected("selection disabled"));
            }
            Action::Select => {
                let changed = select(&mut view.session_mut().selection, locked);
                view.sync_links()?;
                return Ok(changed);
            }
            Action::Copy => {
                if !view.edit_capabilities().contains(Caps::CLIPBOARD) {
                    return Err(CoreError::EditRejected("clipboard disabled"));
                }
                validate_locked_keys(locked, doc)?;
                Some(StudioContextAction::CopyKeys)
            }
            Action::PasteAtPlayhead | Action::PasteAtHit => {
                let clipboard = view
                    .clipboard()
                    .ok_or(CoreError::EditRejected("key clipboard is empty"))?;
                let track_mapping = paste_mapping(locked, doc, clipboard)?;
                let tick = if action == Action::PasteAtHit {
                    locked.tick
                } else {
                    playhead
                };
                return view.paste_from_clipboard(PasteOptions {
                    time_mode: PasteTimeMode::AtPlayhead(tick),
                    track_mapping,
                    ..PasteOptions::default()
                });
            }
            Action::Interpolation(interp) => {
                validate_locked_keys(locked, doc)?;
                Some(StudioContextAction::SetInterpolation(interp))
            }
            Action::TangentMode(mode) => {
                validate_locked_keys(locked, doc)?;
                Some(StudioContextAction::SetTangentMode(mode))
            }
            Action::PreExtrapolation(mode) => Some(StudioContextAction::SetExtrapolation {
                pre: Some(mode),
                post: None,
            }),
            Action::PostExtrapolation(mode) => Some(StudioContextAction::SetExtrapolation {
                pre: None,
                post: Some(mode),
            }),
            Action::MirrorTime => {
                validate_locked_keys(locked, doc)?;
                Some(StudioContextAction::MirrorKeys(MirrorAxis::Time(playhead)))
            }
            Action::MirrorValue => {
                validate_locked_keys(locked, doc)?;
                Some(StudioContextAction::MirrorKeys(MirrorAxis::Value(0.0)))
            }
            Action::Simplify => Some(StudioContextAction::SimplifyTrack(
                SimplifyOptions::default(),
            )),
            Action::Smooth => Some(StudioContextAction::SmoothTrack(SmoothOptions {
                filter: SmoothFilter::MovingAverage { window_radius: 1 },
                pin_endpoints: true,
            })),
            Action::Bake => Some(StudioContextAction::BakeTrack(BakeOptions::new(
                BakeStep::FrameRate(rate),
            ))),
            Action::Delete => Some(StudioContextAction::DeleteTarget),
            Action::ResetClipFades => Some(StudioContextAction::ResetClipFades),
            Action::SplitClipAtHit => Some(StudioContextAction::SplitClipAtClick),
            Action::Duplicate
            | Action::QuantizeFrames
            | Action::BreakdownTween
            | Action::CleanRedundantKeys => None,
            Action::TogglePinRow | Action::TimeExtend(_) => unreachable!("handled above"),
        };

        if let Some(studio_action) = studio_action {
            let plan = self.execute_studio_action_in_view(view, studio_action)?;
            return Ok(matches!(
                plan,
                ContextExecutionPlan::SessionOnly | ContextExecutionPlan::Edit { .. }
            ));
        }

        let (outcome, label) = match action {
            Action::Duplicate => {
                validate_locked_keys(locked, doc)?;
                let step = rate.frame_to_tick(1, doc.timebase().ticks_per_second)?;
                (
                    plan_duplicate_keys(doc, &key_selection(), step, reject)?,
                    "Duplicate keys",
                )
            }
            Action::QuantizeFrames => {
                validate_locked_keys(locked, doc)?;
                (
                    plan_quantize_keys(
                        doc,
                        &key_selection(),
                        QuantizeGrid::FrameRate(rate),
                        reject,
                    )?,
                    "Quantize keys to frames",
                )
            }
            Action::BreakdownTween => {
                let tick = if locked.kind == ContextKind::CurveSegment {
                    locked.tick
                } else {
                    playhead
                };
                (
                    plan_breakdown_tween(doc, &[track], tick, 0.5, None)?,
                    "Breakdown tween",
                )
            }
            Action::CleanRedundantKeys => (
                plan_clean_redundant_keys(doc, track, None, 1e-6)?,
                "Clean redundant keys",
            ),
            _ => unreachable!("handled by studio_action"),
        };
        Ok(view.apply_outcome(outcome, label)?.is_some())
    }

    /// Renders the declarative [`dopesheet::studio::ContextMenuModel::build_menu_entries`] tree
    /// and executes the chosen item through [`ContextMenuModel::execute_action`].
    pub(crate) fn show_popup(
        &mut self,
        ui: &Ui,
        view: &mut TimelineEditor<'_>,
    ) -> Result<PopupOutcome> {
        let Some(_popup) = ui.begin_popup("##timeline-context") else {
            self.model.clear();
            return Ok(PopupOutcome::default());
        };
        let Some(locked) = self.model.locked() else {
            ui.close_current_popup();
            return Ok(PopupOutcome::default());
        };
        let doc = view.doc();
        if let Err(error) = doc.validate_stamp(locked.stamp) {
            ui.text_disabled(error.to_string());
            return Ok(PopupOutcome::default());
        }
        let entries = self
            .model
            .build_menu_entries(doc, view.session(), locked.kind);
        let Some(chosen) = render_menu_entries(ui, &entries) else {
            return Ok(PopupOutcome::default());
        };
        match self.execute_studio_action_in_view(view, chosen)? {
            ContextExecutionPlan::NoChange | ContextExecutionPlan::Copied(_) => {
                Ok(PopupOutcome::default())
            }
            ContextExecutionPlan::SessionOnly | ContextExecutionPlan::Edit { .. } => {
                Ok(PopupOutcome {
                    changed: true,
                    ..PopupOutcome::default()
                })
            }
            ContextExecutionPlan::BeginRename(track) => Ok(PopupOutcome {
                changed: false,
                begin_rename: Some(track),
                drill_into_clip: None,
            }),
            ContextExecutionPlan::DrillIntoClip(clip) => Ok(PopupOutcome {
                changed: false,
                begin_rename: None,
                drill_into_clip: Some(clip),
            }),
        }
    }
}

fn has_enabled_menu_entry(entries: &[MenuEntry]) -> bool {
    entries.iter().any(|entry| match entry {
        MenuEntry::Separator => false,
        MenuEntry::Action { enabled, .. } => *enabled,
        MenuEntry::Submenu { entries, .. } => has_enabled_menu_entry(entries),
    })
}

fn render_menu_entries(ui: &Ui, entries: &[MenuEntry]) -> Option<StudioContextAction> {
    let mut chosen = None;
    for entry in entries {
        match entry {
            MenuEntry::Separator => ui.separator(),
            MenuEntry::Action {
                action,
                label,
                shortcut,
                enabled,
                checked,
            } => {
                if ui.menu_item_enabled_selected(label, *shortcut, *checked, *enabled) {
                    chosen = Some(*action);
                }
            }
            MenuEntry::Submenu { label, entries } => {
                if let Some(_menu) = ui.begin_menu(label)
                    && let Some(sub_chosen) = render_menu_entries(ui, entries)
                {
                    chosen = Some(sub_chosen);
                }
            }
        }
    }
    chosen
}

fn validate_locked<'a>(
    locked: &LockedContextTarget,
    doc: &'a TimelineDoc,
) -> Result<&'a dopesheet::model::TrackEntry> {
    doc.validate_stamp(locked.stamp)?;
    let track = locked
        .track
        .ok_or(CoreError::EditRejected("context target has no track"))?;
    doc.ensure_track_editable(track)?;
    let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
    if let Some(key) = locked.primary_key {
        validate_key(entry.kind(), track, key)?;
    }
    if let Some(clip) = locked.clip
        && doc.clip_owner(clip) != Some(track)
    {
        return Err(CoreError::InvalidHandle("context menu clip"));
    }
    if let Some(marker) = locked.marker
        && doc.marker_owner(marker) != Some(track)
    {
        return Err(CoreError::InvalidHandle("context menu marker"));
    }
    Ok(entry)
}

fn validate_locked_keys(locked: &LockedContextTarget, doc: &TimelineDoc) -> Result<()> {
    if locked.target_keys.is_empty() {
        return Err(CoreError::EditRejected("action requires a key target"));
    }
    for &(track, key) in &locked.target_keys {
        doc.ensure_track_editable(track)?;
        validate_key(
            doc.track(track)
                .ok_or(CoreError::InvalidHandle("track"))?
                .kind(),
            track,
            key,
        )?;
    }
    Ok(())
}

fn paste_mapping(
    locked: &LockedContextTarget,
    doc: &TimelineDoc,
    clipboard: &KeyClipboard,
) -> Result<TrackMapping<'static>> {
    let target = locked
        .track
        .ok_or(CoreError::EditRejected("context target has no track"))?;
    if let [source] = &clipboard.tracks[..] {
        validate_paste_track(doc, target, source)?;
        return Ok(TrackMapping::SingleTargetTrack(target));
    }
    if clipboard.source_doc_id != doc.doc_id()
        || !matches!(locked.kind, ContextKind::Key | ContextKind::TangentHandle)
    {
        return Err(CoreError::EditRejected(
            "multi-track paste requires the source selection",
        ));
    }
    for source in &clipboard.tracks {
        let track = match source {
            ClipboardTrack::Curve { track, .. }
            | ClipboardTrack::Quat { track, .. }
            | ClipboardTrack::Discrete { track, .. } => *track,
        };
        if !locked
            .target_keys
            .iter()
            .any(|&(selected, _)| selected == track)
        {
            return Err(CoreError::EditRejected(
                "multi-track paste requires the source selection",
            ));
        }
        validate_paste_track(doc, track, source)?;
    }
    Ok(TrackMapping::SameTracks)
}

fn validate_key(kind: &TrackKind, track: TrackId, key: KeyId) -> Result<()> {
    let index = match kind {
        TrackKind::Curve(curve) => curve.dense_index(key),
        TrackKind::Quat(quat) => quat.dense_index(key),
        TrackKind::Discrete(discrete) => discrete.dense_index(key),
        _ => return Err(CoreError::TrackKindMismatch { track }),
    };
    index.ok_or(CoreError::InvalidHandle("context menu key"))?;
    Ok(())
}

fn validate_paste_track(doc: &TimelineDoc, track: TrackId, source: &ClipboardTrack) -> Result<()> {
    doc.ensure_track_editable(track)?;
    let kind = doc
        .track(track)
        .ok_or(CoreError::InvalidHandle("track"))?
        .kind();
    if matches!(
        (source, kind),
        (ClipboardTrack::Curve { .. }, TrackKind::Curve(_))
            | (ClipboardTrack::Quat { .. }, TrackKind::Quat(_))
            | (ClipboardTrack::Discrete { .. }, TrackKind::Discrete(_))
    ) {
        Ok(())
    } else {
        Err(CoreError::TrackKindMismatch { track })
    }
}

fn select(selection: &mut SelectionSet, locked: &LockedContextTarget) -> bool {
    use dopesheet::interaction::SelectionIntent::Replace;
    match locked.kind {
        ContextKind::Key | ContextKind::TangentHandle => {
            if let (Some(track), Some(key)) = (locked.track, locked.primary_key) {
                if selection.keys.contains(&(track, key)) {
                    return false;
                }
                selection.select_key(track, key, Replace)
            } else {
                false
            }
        }
        ContextKind::Clip | ContextKind::ClipFade => {
            if let Some(clip) = locked.clip {
                if selection.clips.contains(&clip) {
                    return false;
                }
                selection.select_clip(clip, Replace)
            } else {
                false
            }
        }
        ContextKind::Marker => {
            if let Some(marker) = locked.marker {
                if selection.markers.contains(&marker) {
                    return false;
                }
                selection.select_marker(marker, Replace)
            } else {
                false
            }
        }
        ContextKind::TrackRow | ContextKind::CurveSegment | ContextKind::SummaryKey => {
            if let Some(track) = locked.track {
                if selection.tracks.contains(&track) {
                    return false;
                }
                selection.select_track(track, Replace)
            } else {
                false
            }
        }
        ContextKind::Empty => false,
    }
}
