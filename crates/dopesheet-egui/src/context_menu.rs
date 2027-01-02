use dopesheet::curve::{
    BakeOptions, BakeStep, EasingDir, EasingKind, EasingSpec, Extrapolation, Interpolation,
    SimplifyOptions, SmoothFilter, SmoothOptions, TangentMode, plan_bake_curve,
    plan_simplify_curve, plan_smooth_curve,
};
use dopesheet::error::{CoreError, Result};
use dopesheet::interaction::{CurveSettings, EditCapabilities as Caps, plan_set_curve_settings};
use dopesheet::interaction::{
    HitTarget, KeyClipboard, MirrorAxis, PasteOptions, PasteTimeMode, QuantizeGrid, SelectionSet,
    TimelineSession, TrackMapping, plan_breakdown_tween, plan_copy_keys, plan_mirror_keys,
    plan_quantize_keys, plan_set_key_tangents,
};
use dopesheet::model::{TimelineDoc, TrackKind, preview::ReadView};
use dopesheet::studio::{ContextActionPlan, ContextKind, ContextMenuModel, StudioContextAction};
use dopesheet::{DopesheetWorkspace, MultiViewHost, SessionId, Tick, TrackId};
use egui::Ui;

use dopesheet::TimelineEditor;

/// Authoring commands executed against the saved right-click target.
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

/// A branch-bound context menu for a timeline editor backed by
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
        if locked.kind == ContextKind::Empty {
            self.model.clear();
            return Ok(hit);
        }
        if let Some(track) = locked.track {
            let kind = doc
                .track(track)
                .ok_or(CoreError::InvalidHandle("track"))?
                .kind();
            self.track_kind = Some(std::mem::discriminant(kind));
        }
        Ok(hit)
    }

    pub fn hit(&self) -> Option<HitTarget> {
        self.model.locked().map(|target| target.hit)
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

    /// Executes a previously captured menu command for a single-view workspace.
    /// A stale head, changed track kind or locked ancestor rejects the command atomically.
    /// Returns true only on publication. External approval leaves the proposal on the workspace.
    pub fn execute(
        &mut self,
        workspace: &mut DopesheetWorkspace,
        action: ContextAction,
    ) -> Result<bool> {
        self.apply(&mut TimelineEditor::Workspace(workspace), action)
    }

    /// Executes a captured command using the shared host's commit and history policies.
    pub fn execute_pane(
        &mut self,
        host: &mut MultiViewHost,
        pane: SessionId,
        action: ContextAction,
    ) -> Result<bool> {
        self.apply(&mut host.editor(pane)?, action)
    }

    fn validate_locked<'a>(
        &self,
        doc: &'a TimelineDoc,
    ) -> Result<(
        &dopesheet::studio::LockedContextTarget,
        TrackId,
        &'a TrackKind,
    )> {
        let locked = self
            .model
            .locked()
            .ok_or(CoreError::EditRejected("no context menu target"))?;
        doc.validate_stamp(locked.stamp)?;
        let track = locked
            .track
            .ok_or(CoreError::EditRejected("context target has no track"))?;
        doc.ensure_track_editable(track)?;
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
        Ok((locked, track, kind))
    }

    pub(crate) fn apply(
        &mut self,
        target: &mut TimelineEditor<'_>,
        action: ContextAction,
    ) -> Result<bool> {
        let (locked_clone, track) = {
            let (locked, track, _) = self.validate_locked(target.doc())?;
            (locked.clone(), track)
        };
        if self.clipboard_pending {
            target.set_clipboard(self.clipboard.clone());
            self.clipboard_pending = false;
        }
        let doc = target.doc();
        let collision_policy = target.session().key_collision_policy;
        let key_selection = || -> Result<SelectionSet> {
            if locked_clone.target_keys.is_empty() {
                return Err(CoreError::EditRejected("right-click a key first"));
            }
            Ok(SelectionSet {
                keys: locked_clone.target_keys.clone(),
                ..SelectionSet::default()
            })
        };

        let (outcome, label) = match action {
            ContextAction::Copy => {
                if !target.edit_capabilities().contains(Caps::CLIPBOARD) {
                    return Err(CoreError::EditRejected("clipboard disabled"));
                }
                let clipboard = plan_copy_keys(doc, &key_selection()?)?;
                self.clipboard = Some(clipboard.clone());
                target.set_clipboard(Some(clipboard));
                return Ok(false);
            }
            ContextAction::Paste => {
                self.clipboard = target.clipboard().cloned();
                if self.clipboard.is_none() {
                    return Err(CoreError::EditRejected("key clipboard is empty"));
                }
                return target.paste_from_clipboard(PasteOptions {
                    time_mode: PasteTimeMode::AtPlayhead(locked_clone.tick),
                    track_mapping: TrackMapping::SingleTargetTrack(track),
                    collision_policy,
                    ..PasteOptions::default()
                });
            }
            ContextAction::Delete => {
                return self.apply_studio_plan(target, StudioContextAction::DeleteTarget);
            }
            ContextAction::ResetClipFades => {
                return self.apply_studio_plan(target, StudioContextAction::ResetClipFades);
            }
            ContextAction::SplitClipAtClick => {
                return self.apply_studio_plan(target, StudioContextAction::SplitClipAtClick);
            }
            ContextAction::Interpolation(interpolation) => (
                plan_set_key_tangents(doc, &key_selection()?, Some(interpolation), None, true)?,
                "Set interpolation",
            ),
            ContextAction::Tangent(tangent) => (
                plan_set_key_tangents(doc, &key_selection()?, None, Some(tangent), true)?,
                "Set tangent mode",
            ),
            ContextAction::Extrapolation { pre, post } => {
                let curve = doc.curve_track(track)?;
                let pre_extrapolation = pre.unwrap_or(curve.pre_extrapolation);
                let post_extrapolation = post.unwrap_or(curve.post_extrapolation);
                (
                    plan_set_curve_settings(
                        doc,
                        track,
                        CurveSettings {
                            pre_extrapolation,
                            post_extrapolation,
                            ..CurveSettings::from(curve)
                        },
                    )?,
                    "Set extrapolation",
                )
            }
            ContextAction::Mirror(axis) => (
                plan_mirror_keys(doc, &key_selection()?, axis)?,
                "Mirror keys",
            ),
            ContextAction::Breakdown { at_tick, factor } => (
                plan_breakdown_tween(doc, &[track], at_tick, factor, None)?,
                "Breakdown tween",
            ),
            ContextAction::Quantize(grid) => (
                plan_quantize_keys(doc, &key_selection()?, grid, collision_policy)?,
                "Quantize keys",
            ),
            ContextAction::Simplify(options) => (
                plan_simplify_curve(doc, track, None, &[], options)?,
                "Simplify curve",
            ),
            ContextAction::Smooth(options) => (
                plan_smooth_curve(doc, track, None, options)?,
                "Smooth curve",
            ),
            ContextAction::Bake(options) => (
                plan_bake_curve(doc, track, ReadView::Committed, options)?,
                "Bake curve",
            ),
        };
        Ok(target.apply_outcome(outcome, label)?.is_some())
    }

    fn apply_studio_plan(
        &mut self,
        target: &mut TimelineEditor<'_>,
        action: StudioContextAction,
    ) -> Result<bool> {
        let plan = self
            .model
            .plan_action(target.doc(), target.clipboard(), action)?;
        match plan {
            ContextActionPlan::NoChange => Ok(false),
            ContextActionPlan::Copied(clip) => {
                self.clipboard = Some(clip.clone());
                target.set_clipboard(Some(clip));
                Ok(false)
            }
            ContextActionPlan::Edit { delta, label } => {
                Ok(target.apply_edit(&delta, label)?.is_some())
            }
        }
    }

    pub(crate) fn menu(
        &self,
        ui: &mut Ui,
        doc: &TimelineDoc,
        session: &TimelineSession,
        has_clipboard: bool,
    ) -> Option<ContextAction> {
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
        let caps = session.edit_capabilities();
        let mut action = None;
        if let Some(entry) = doc.track(track) {
            ui.strong(&entry.properties().name);
        }

        // Clip / ClipFade context menu
        if matches!(target.kind, ContextKind::Clip | ContextKind::ClipFade) {
            if caps.contains(Caps::CLIP_EDIT) {
                command(
                    ui,
                    &mut action,
                    "Split clip at click",
                    ContextAction::SplitClipAtClick,
                );
                command(
                    ui,
                    &mut action,
                    "Reset clip fades",
                    ContextAction::ResetClipFades,
                );
                ui.separator();
                command(ui, &mut action, "Delete clip", ContextAction::Delete);
            } else {
                ui.label("Clip editing is disabled");
            }
            return action;
        }

        // Marker context menu
        if target.kind == ContextKind::Marker {
            if caps.contains(Caps::MARKER_EDIT) {
                command(ui, &mut action, "Delete marker", ContextAction::Delete);
            } else {
                ui.label("Marker editing is disabled");
            }
            return action;
        }

        let scalar = matches!(kind, TrackKind::Curve(_));
        let key_track = scalar || matches!(kind, TrackKind::Quat(_) | TrackKind::Discrete(_));
        if !key_track {
            ui.label("No key authoring commands for this track");
            return None;
        }
        let has_keys = !target.target_keys.is_empty();
        if scalar && has_keys && caps.contains(Caps::TANGENT_EDIT) {
            ui.menu_button("Interpolation", |ui| {
                for (label, interpolation) in [
                    ("Constant", Interpolation::Constant),
                    ("Linear", Interpolation::Linear),
                    ("Bezier", Interpolation::CubicBezier),
                ] {
                    command(
                        ui,
                        &mut action,
                        label,
                        ContextAction::Interpolation(interpolation),
                    );
                }
                ui.menu_button("Easing", |ui| {
                    for (label, kind) in [
                        ("Quad", EasingKind::Quad),
                        ("Cubic", EasingKind::Cubic),
                        ("Quart", EasingKind::Quart),
                        ("Quint", EasingKind::Quint),
                        ("Sine", EasingKind::Sine),
                        ("Expo", EasingKind::Expo),
                        ("Circ", EasingKind::Circ),
                        ("Back", EasingKind::Back),
                        ("Bounce", EasingKind::Bounce),
                        ("Elastic", EasingKind::Elastic),
                    ] {
                        ui.menu_button(label, |ui| {
                            for (label, dir) in [
                                ("In", EasingDir::In),
                                ("Out", EasingDir::Out),
                                ("In / Out", EasingDir::InOut),
                            ] {
                                command(
                                    ui,
                                    &mut action,
                                    label,
                                    ContextAction::Interpolation(Interpolation::Easing(
                                        EasingSpec { kind, dir },
                                    )),
                                );
                            }
                        });
                    }
                });
            });
            ui.menu_button("Tangents", |ui| {
                for (label, tangent) in [
                    ("Auto clamped", TangentMode::AutoClamped),
                    ("Auto", TangentMode::Auto),
                    ("Vector", TangentMode::Vector),
                    ("Aligned", TangentMode::Aligned),
                    ("Free", TangentMode::Free),
                ] {
                    command(ui, &mut action, label, ContextAction::Tangent(tangent));
                }
            });
        }
        if scalar && caps.contains(Caps::KEY_EDIT) {
            ui.menu_button("Extrapolation", |ui| {
                for (pre, label) in [(true, "Before"), (false, "After")] {
                    ui.menu_button(label, |ui| {
                        for (label, mode) in [
                            ("Hold", Extrapolation::Hold),
                            ("Linear", Extrapolation::Linear),
                            ("Cycle", Extrapolation::Cycle),
                            ("Cycle with offset", Extrapolation::CycleWithOffset),
                            ("Ping-pong", Extrapolation::PingPong),
                        ] {
                            command(
                                ui,
                                &mut action,
                                label,
                                ContextAction::Extrapolation {
                                    pre: pre.then_some(mode),
                                    post: (!pre).then_some(mode),
                                },
                            );
                        }
                    });
                }
            });
        }
        ui.separator();
        ui.add_enabled_ui(has_keys && caps.contains(Caps::CLIPBOARD), |ui| {
            let label = if target.target_keys.len() > 1 {
                "Copy keys"
            } else {
                "Copy key"
            };
            command(ui, &mut action, label, ContextAction::Copy);
        });
        ui.add_enabled_ui(
            (has_clipboard || self.clipboard_pending)
                && caps.contains(Caps::CLIPBOARD | Caps::KEY_EDIT),
            |ui| {
                command(ui, &mut action, "Paste at hit", ContextAction::Paste);
            },
        );
        if has_keys && caps.contains(Caps::KEY_EDIT) {
            let label = if target.target_keys.len() > 1 {
                "Delete keys"
            } else {
                "Delete key"
            };
            command(ui, &mut action, label, ContextAction::Delete);
        }
        if !caps.contains(Caps::KEY_EDIT) {
            return action;
        }
        let playhead = session
            .playback()
            .playhead()
            .round_tick()
            .unwrap_or_else(|| session.playback().playhead().floor_tick());
        if has_keys {
            ui.menu_button("Mirror", |ui| {
                command(
                    ui,
                    &mut action,
                    "Time about playhead",
                    ContextAction::Mirror(MirrorAxis::Time(playhead)),
                );
                if scalar {
                    command(
                        ui,
                        &mut action,
                        "Value about zero",
                        ContextAction::Mirror(MirrorAxis::Value(0.0)),
                    );
                }
            });
            ui.menu_button("Quantize", |ui| {
                command(
                    ui,
                    &mut action,
                    "Frames",
                    ContextAction::Quantize(QuantizeGrid::FrameRate(doc.timebase().frame_rate)),
                );
                command(
                    ui,
                    &mut action,
                    "Quarter-beat",
                    ContextAction::Quantize(QuantizeGrid::MusicalSubdivision {
                        beats_per_step: 0.25,
                    }),
                );
            });
        }
        if scalar {
            ui.separator();
            let breakdown_tick = if target.kind == ContextKind::CurveSegment {
                target.tick
            } else {
                playhead
            };
            let breakdown_label = if target.kind == ContextKind::CurveSegment {
                "Breakdown at click"
            } else {
                "Breakdown at playhead"
            };
            ui.menu_button(breakdown_label, |ui| {
                for (label, factor) in [("25%", 0.25), ("50%", 0.5), ("75%", 0.75)] {
                    command(
                        ui,
                        &mut action,
                        label,
                        ContextAction::Breakdown {
                            at_tick: breakdown_tick,
                            factor,
                        },
                    );
                }
            });
            command(
                ui,
                &mut action,
                "Simplify curve",
                ContextAction::Simplify(SimplifyOptions::default()),
            );
            command(
                ui,
                &mut action,
                "Smooth curve",
                ContextAction::Smooth(SmoothOptions {
                    filter: SmoothFilter::MovingAverage { window_radius: 2 },
                    pin_endpoints: true,
                }),
            );
            command(
                ui,
                &mut action,
                "Bake at frame rate",
                ContextAction::Bake(BakeOptions::new(BakeStep::FrameRate(
                    doc.timebase().frame_rate,
                ))),
            );
        }
        action
    }
}

fn command(ui: &mut Ui, selected: &mut Option<ContextAction>, label: &str, action: ContextAction) {
    if ui.button(label).clicked() {
        *selected = Some(action);
        ui.close();
    }
}
