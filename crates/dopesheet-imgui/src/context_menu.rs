use dear_imgui_rs::Ui;
use dopesheet::DocumentStamp;
use dopesheet::curve::{
    BakeOptions, BakeStep, EasingDir, EasingKind, EasingSpec, Extrapolation, Interpolation,
    SimplifyOptions, SmoothFilter, SmoothOptions, TangentMode, plan_bake_curve,
    plan_clean_redundant_keys, plan_simplify_curve, plan_smooth_curve,
};
use dopesheet::error::{CoreError, Result};
use dopesheet::interaction::{
    ClipboardTrack, HitTarget, KeyClipboard, MirrorAxis, PasteOptions, PasteTimeMode, QuantizeGrid,
    SelectionSet, TimelineSession, TrackMapping, plan_breakdown_tween, plan_copy_keys,
    plan_duplicate_keys, plan_mirror_keys, plan_quantize_keys, plan_set_key_tangents,
};
use dopesheet::interaction::{CurveSettings, EditCapabilities as Caps, plan_set_curve_settings};
use dopesheet::model::preview::{KeyCollisionPolicy, ReadView};
use dopesheet::model::{TimelineDoc, TrackKind};
use dopesheet::transaction::EditOutcome;
use dopesheet::{ClipId, DopesheetWorkspace, KeyId, Tick, TrackId};

use dopesheet::TimelineEditor;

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
}

/// Per-widget context menu target.
#[derive(Debug, Default)]
pub struct ContextMenuState {
    locked: Option<LockedTarget>,
}

#[derive(Debug)]
struct LockedTarget {
    stamp: DocumentStamp,
    target: HitTarget,
    tick: Tick,
    item: MenuItem,
    keys: SelectionSet,
}

#[derive(Clone, Copy, Debug)]
enum MenuItem {
    Key(TrackId, KeyId),
    Clip(TrackId, ClipId),
    Track(TrackId),
}

impl MenuItem {
    fn track(self) -> TrackId {
        match self {
            Self::Key(track, _) | Self::Clip(track, _) | Self::Track(track) => track,
        }
    }
}

impl ContextMenuState {
    /// Hit-tests the canvas point and captures the document head and action scope at that instant.
    /// Returns `false` when the point has no key, clip, or track row for the menu.
    pub fn open(
        &mut self,
        doc: &TimelineDoc,
        session: &TimelineSession,
        local_px: (f32, f32),
    ) -> Result<bool> {
        self.locked = None;
        let target = session.hit_test_point(doc, local_px)?;
        let item = match target {
            HitTarget::Key { track, keys } => MenuItem::Key(track, keys.primary),
            HitTarget::TangentHandle { track, key, .. } => MenuItem::Key(track, key),
            HitTarget::ClipBody { track, clip } | HitTarget::ClipEdge { track, clip, .. } => {
                MenuItem::Clip(track, clip)
            }
            HitTarget::TrackRow { track } => MenuItem::Track(track),
            _ => return Ok(false),
        };
        let keys = if let MenuItem::Key(track, key) = item {
            let selected = &session.selection.keys;
            if selected.contains(&(track, key)) {
                selected.clone()
            } else {
                vec![(track, key)]
            }
        } else {
            Vec::new()
        };
        let tick = match target {
            HitTarget::Key { keys, .. } => keys.tick,
            HitTarget::TangentHandle { track, key, .. } => {
                doc.curve_track(track)?
                    .key(key)
                    .ok_or(CoreError::InvalidHandle("key"))?
                    .tick
            }
            _ => session
                .viewport
                .x_to_tick_real(f64::from(local_px.0))?
                .round_tick()
                .ok_or(CoreError::ArithmeticOverflow)?,
        };
        self.locked = Some(LockedTarget {
            stamp: doc.stamp(),
            target,
            tick,
            item,
            keys: SelectionSet {
                keys,
                ..SelectionSet::default()
            },
        });
        Ok(true)
    }

    /// Returns the original hit while the menu target is held.
    pub fn target(&self) -> Option<HitTarget> {
        self.locked.as_ref().map(|locked| locked.target)
    }

    pub(crate) fn close(&mut self) {
        self.locked = None;
    }

    /// Dispatches an action through workspace history after validating the captured target.
    /// Returns whether the document or selection changed. Copy updates the workspace clipboard.
    pub fn dispatch(
        &mut self,
        ws: &mut DopesheetWorkspace,
        action: ContextMenuAction,
    ) -> Result<bool> {
        self.dispatch_to_view(&mut TimelineEditor::Workspace(ws), action)
    }

    fn dispatch_to_view(
        &mut self,
        view: &mut TimelineEditor<'_>,
        action: ContextMenuAction,
    ) -> Result<bool> {
        use ContextMenuAction as Action;

        let locked = self
            .locked
            .as_ref()
            .ok_or(CoreError::EditRejected("no context menu target"))?;
        let doc = view.doc();
        locked.validate(doc)?;
        let track = locked.item.track();
        let playhead = view.session().playback.playhead.floor_tick();
        let rate = doc.timebase().frame_rate;
        let keys = &locked.keys;
        let reject = KeyCollisionPolicy::Reject;
        let (outcome, label) = match action {
            Action::Select if !view.edit_capabilities().contains(Caps::SELECTION) => {
                return Err(CoreError::EditRejected("selection disabled"));
            }
            Action::Select => {
                let changed = select(&mut view.session_mut().selection, locked.item);
                view.sync_links()?;
                return Ok(changed);
            }
            Action::Copy => {
                if !view.edit_capabilities().contains(Caps::CLIPBOARD) {
                    return Err(CoreError::EditRejected("clipboard disabled"));
                }
                locked.validate_keys(doc)?;
                let clipboard = plan_copy_keys(doc, keys)?;
                view.set_clipboard(Some(clipboard));
                return Ok(false);
            }
            Action::PasteAtPlayhead | Action::PasteAtHit => {
                let clipboard = view
                    .clipboard()
                    .ok_or(CoreError::EditRejected("key clipboard is empty"))?;
                let track_mapping = locked.paste_mapping(doc, clipboard)?;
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
            Action::Duplicate => {
                locked.validate_keys(doc)?;
                let step = rate.frame_to_tick(1, doc.timebase().ticks_per_second)?;
                (
                    plan_duplicate_keys(doc, keys, step, reject)?,
                    "Duplicate keys",
                )
            }
            Action::MirrorTime | Action::MirrorValue => {
                locked.validate_keys(doc)?;
                let (axis, label) = if action == Action::MirrorTime {
                    (MirrorAxis::Time(playhead), "Mirror time")
                } else {
                    (MirrorAxis::Value(0.0), "Mirror value")
                };
                (plan_mirror_keys(doc, keys, axis)?, label)
            }
            Action::QuantizeFrames => {
                locked.validate_keys(doc)?;
                (
                    plan_quantize_keys(doc, keys, QuantizeGrid::FrameRate(rate), reject)?,
                    "Quantize keys to frames",
                )
            }
            Action::Interpolation(interp) => {
                locked.validate_keys(doc)?;
                (
                    plan_set_key_tangents(doc, keys, Some(interp), None, true)?,
                    "Set key interpolation",
                )
            }
            Action::TangentMode(mode) => {
                locked.validate_keys(doc)?;
                (
                    plan_set_key_tangents(doc, keys, None, Some(mode), true)?,
                    "Set key tangent mode",
                )
            }
            Action::PreExtrapolation(mode) | Action::PostExtrapolation(mode) => (
                extrapolation(
                    doc,
                    track,
                    mode,
                    matches!(action, Action::PreExtrapolation(_)),
                )?,
                "Set track extrapolation",
            ),
            Action::BreakdownTween => (
                plan_breakdown_tween(doc, &[track], playhead, 0.5, None)?,
                "Breakdown tween",
            ),
            Action::Simplify => (
                plan_simplify_curve(doc, track, None, &[], SimplifyOptions::default())?,
                "Simplify curve",
            ),
            Action::Smooth => (
                plan_smooth_curve(
                    doc,
                    track,
                    None,
                    SmoothOptions {
                        filter: SmoothFilter::MovingAverage { window_radius: 1 },
                        pin_endpoints: true,
                    },
                )?,
                "Smooth curve",
            ),
            Action::Bake => (
                plan_bake_curve(
                    doc,
                    track,
                    ReadView::Committed,
                    BakeOptions::new(BakeStep::FrameRate(rate)),
                )?,
                "Bake curve to frames",
            ),
            Action::CleanRedundantKeys => (
                plan_clean_redundant_keys(doc, track, None, 1e-6)?,
                "Clean redundant keys",
            ),
        };
        Ok(view.apply_outcome(outcome, label)?.is_some())
    }

    pub(crate) fn show_popup(&mut self, ui: &Ui, view: &mut TimelineEditor<'_>) -> Result<bool> {
        let Some(_popup) = ui.begin_popup("##timeline-context") else {
            self.locked = None;
            return Ok(false);
        };
        let Some(locked) = &self.locked else {
            ui.close_current_popup();
            return Ok(false);
        };
        let doc = view.doc();
        let entry = match locked.validate(doc) {
            Ok(entry) => entry,
            Err(error) => {
                ui.text_disabled(error.to_string());
                return Ok(false);
            }
        };
        let can_paste = view
            .clipboard()
            .is_some_and(|clipboard| locked.paste_mapping(doc, clipboard).is_ok());
        let scalar_keys = !locked.keys.keys.is_empty()
            && locked
                .keys
                .keys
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

impl LockedTarget {
    fn validate<'a>(&self, doc: &'a TimelineDoc) -> Result<&'a dopesheet::model::TrackEntry> {
        doc.validate_stamp(self.stamp)?;
        let track = self.item.track();
        doc.ensure_track_editable(track)?;
        let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
        match self.item {
            MenuItem::Key(_, key) => validate_key(entry.kind(), track, key)?,
            MenuItem::Clip(_, clip) => {
                if doc.clip_owner(clip) != Some(track) {
                    return Err(CoreError::InvalidHandle("context menu clip"));
                }
            }
            MenuItem::Track(_) => {}
        }
        Ok(entry)
    }

    fn validate_keys(&self, doc: &TimelineDoc) -> Result<()> {
        if self.keys.keys.is_empty() {
            return Err(CoreError::EditRejected("action requires a key target"));
        }
        for &(track, key) in &self.keys.keys {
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
        &self,
        doc: &TimelineDoc,
        clipboard: &KeyClipboard,
    ) -> Result<TrackMapping<'static>> {
        let target = self.item.track();
        if let [source] = &clipboard.tracks[..] {
            validate_paste_track(doc, target, source)?;
            return Ok(TrackMapping::SingleTargetTrack(target));
        }
        if clipboard.source_doc_id != doc.doc_id() || !matches!(self.item, MenuItem::Key(..)) {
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
            if !self
                .keys
                .keys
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

fn extrapolation(
    doc: &TimelineDoc,
    track: TrackId,
    mode: Extrapolation,
    pre: bool,
) -> Result<EditOutcome> {
    let curve = doc.curve_track(track)?;
    let (before, after) = (curve.pre_extrapolation, curve.post_extrapolation);
    let (pre_extrapolation, post_extrapolation) = if pre { (mode, after) } else { (before, mode) };
    plan_set_curve_settings(
        doc,
        track,
        CurveSettings {
            pre_extrapolation,
            post_extrapolation,
            ..CurveSettings::from(curve)
        },
    )
}

fn select(selection: &mut SelectionSet, item: MenuItem) -> bool {
    use dopesheet::interaction::SelectionIntent::Replace;
    let selected = match item {
        MenuItem::Key(track, key) => selection.keys.contains(&(track, key)),
        MenuItem::Clip(_, clip) => selection.clips.contains(&clip),
        MenuItem::Track(track) => selection.tracks.contains(&track),
    };
    if selected {
        return false;
    }

    match item {
        MenuItem::Key(track, key) => selection.select_key(track, key, Replace),
        MenuItem::Clip(_, clip) => selection.select_clip(clip, Replace),
        MenuItem::Track(track) => selection.select_track(track, Replace),
    }
}

fn menu(
    ui: &Ui,
    locked: &LockedTarget,
    kind: &TrackKind,
    can_paste: bool,
    scalar_keys: bool,
    caps: Caps,
) -> Option<ContextMenuAction> {
    use ContextMenuAction as Action;

    let select_label = match locked.item {
        MenuItem::Key(..) => "Select Key",
        MenuItem::Clip(..) => "Select Clip",
        MenuItem::Track(_) => "Select Track",
    };
    if caps.contains(Caps::SELECTION) && ui.menu_item(select_label) {
        return Some(Action::Select);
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
            && !locked.keys.keys.is_empty()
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
    let has_keys = !locked.keys.keys.is_empty();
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
    None
}
