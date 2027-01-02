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
    ContextActionPlan, ContextKind, ContextMenuModel, LockedContextTarget, StudioContextAction,
};
use dopesheet::{DopesheetWorkspace, KeyId, TimelineEditor, TrackId};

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

const EXTRAPOLATIONS: [(&str, Extrapolation); 5] = [
    ("Hold", Extrapolation::Hold),
    ("Linear", Extrapolation::Linear),
    ("Cycle", Extrapolation::Cycle),
    ("Cycle with Offset", Extrapolation::CycleWithOffset),
    ("Ping-Pong", Extrapolation::PingPong),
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
            self.model.clear();
            return Ok(false);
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

    pub(crate) fn close(&mut self) {
        self.model.clear();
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
        };

        if let Some(studio_action) = studio_action {
            let plan = self
                .model
                .plan_action(doc, view.clipboard(), studio_action)?;
            return match plan {
                ContextActionPlan::NoChange => Ok(false),
                ContextActionPlan::Copied(clipboard) => {
                    view.set_clipboard(Some(clipboard));
                    Ok(false)
                }
                ContextActionPlan::Edit { delta, label } => {
                    Ok(view.apply_edit(&delta, label)?.is_some())
                }
            };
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

    pub(crate) fn show_popup(&mut self, ui: &Ui, view: &mut TimelineEditor<'_>) -> Result<bool> {
        let Some(_popup) = ui.begin_popup("##timeline-context") else {
            self.model.clear();
            return Ok(false);
        };
        let Some(locked) = self.model.locked() else {
            ui.close_current_popup();
            return Ok(false);
        };
        let doc = view.doc();
        let entry = match validate_locked(locked, doc) {
            Ok(entry) => entry,
            Err(error) => {
                ui.text_disabled(error.to_string());
                return Ok(false);
            }
        };
        let can_paste = view
            .clipboard()
            .is_some_and(|clipboard| paste_mapping(locked, doc, clipboard).is_ok());
        let scalar_keys = !locked.target_keys.is_empty()
            && locked
                .target_keys
                .iter()
                .all(|&(track, _)| doc.curve_track(track).is_ok());
        let action = menu(
            ui,
            locked,
            entry.kind(),
            can_paste,
            scalar_keys,
            view.edit_capabilities(),
        );
        action.map_or(Ok(false), |action| self.dispatch_to_view(view, action))
    }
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

fn menu(
    ui: &Ui,
    locked: &LockedContextTarget,
    kind: &TrackKind,
    can_paste: bool,
    scalar_keys: bool,
    caps: Caps,
) -> Option<ContextMenuAction> {
    use ContextMenuAction as Action;

    let select_label = match locked.kind {
        ContextKind::Key | ContextKind::TangentHandle => "Select Key",
        ContextKind::Clip | ContextKind::ClipFade => "Select Clip",
        ContextKind::Marker => "Select Marker",
        ContextKind::TrackRow
        | ContextKind::CurveSegment
        | ContextKind::SummaryKey
        | ContextKind::Empty => "Select Track",
    };
    if caps.contains(Caps::SELECTION) && ui.menu_item(select_label) {
        return Some(Action::Select);
    }
    if matches!(locked.kind, ContextKind::Clip | ContextKind::ClipFade) {
        if caps.contains(Caps::CLIP_EDIT) {
            ui.separator();
            if ui.menu_item("Split Clip at Hit") {
                return Some(Action::SplitClipAtHit);
            }
            if ui.menu_item("Reset Clip Fades") {
                return Some(Action::ResetClipFades);
            }
            if ui.menu_item("Delete Clip") {
                return Some(Action::Delete);
            }
        }
        return None;
    }
    if locked.kind == ContextKind::Marker {
        if caps.contains(Caps::MARKER_EDIT) {
            ui.separator();
            if ui.menu_item("Delete Marker") {
                return Some(Action::Delete);
            }
        }
        return None;
    }
    if scalar_keys && caps.contains(Caps::TANGENT_EDIT) {
        ui.separator();
        if let Some(_menu) = ui.begin_menu("Key Interpolation") {
            for (label, interp) in INTERPOLATIONS {
                if ui.menu_item(label) {
                    return Some(Action::Interpolation(interp));
                }
            }
        }
        if let Some(_menu) = ui.begin_menu("Tangent Mode") {
            for (label, mode) in TANGENT_MODES {
                if ui.menu_item(label) {
                    return Some(Action::TangentMode(mode));
                }
            }
        }
    }
    if !caps.contains(Caps::KEY_EDIT) {
        return (caps.contains(Caps::CLIPBOARD)
            && !locked.target_keys.is_empty()
            && ui.menu_item("Copy"))
        .then_some(Action::Copy);
    }
    if let TrackKind::Curve(curve) = kind
        && let Some(_menu) = ui.begin_menu("Track Extrapolation")
    {
        for (label, current, action) in [
            (
                "Before First Key",
                curve.pre_extrapolation,
                Action::PreExtrapolation as fn(_) -> _,
            ),
            (
                "After Last Key",
                curve.post_extrapolation,
                Action::PostExtrapolation,
            ),
        ] {
            if let Some(_menu) = ui.begin_menu(label) {
                for (label, mode) in EXTRAPOLATIONS {
                    if ui.menu_item_enabled_selected_no_shortcut(label, mode == current, true) {
                        return Some(action(mode));
                    }
                }
            }
        }
    }
    if !matches!(
        kind,
        TrackKind::Curve(_) | TrackKind::Quat(_) | TrackKind::Discrete(_)
    ) {
        return None;
    }
    ui.separator();
    let has_keys = !locked.target_keys.is_empty();
    for (label, enabled, action) in [
        (
            "Copy",
            has_keys && caps.contains(Caps::CLIPBOARD),
            Action::Copy,
        ),
        (
            "Paste at hit",
            can_paste && caps.contains(Caps::CLIPBOARD | Caps::KEY_EDIT),
            Action::PasteAtHit,
        ),
        ("Duplicate", has_keys, Action::Duplicate),
        ("Mirror Time", has_keys, Action::MirrorTime),
        ("Mirror Value", scalar_keys, Action::MirrorValue),
        ("Quantize (Frames)", has_keys, Action::QuantizeFrames),
    ] {
        if ui.menu_item_enabled_selected_no_shortcut(label, false, enabled) {
            return Some(action);
        }
    }
    if matches!(kind, TrackKind::Curve(_)) {
        ui.separator();
        for (label, action) in [
            ("Breakdown Tween (0.5)", Action::BreakdownTween),
            ("Simplify", Action::Simplify),
            ("Smooth", Action::Smooth),
            ("Bake", Action::Bake),
            ("Clean Redundant Keys", Action::CleanRedundantKeys),
        ] {
            if ui.menu_item(label) {
                return Some(action);
            }
        }
    }
    if has_keys {
        ui.separator();
        if ui.menu_item("Delete Key") {
            return Some(Action::Delete);
        }
    }
    None
}
