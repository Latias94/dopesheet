//! Headless multi-selection-aware Context Menu model covering Keys, Tangents, Curve Segments,
//! Clips, Clip Fades, Markers, Summary Keys, Track Rows, and Empty Canvas, plus declarative
//! [`MenuEntry`] trees and unified v0.8 action execution.

use alloc::{vec, vec::Vec};

use crate::curve::{
    BakeOptions, BakeStep, Extrapolation, Interpolation, SimplifyOptions, SmoothFilter,
    SmoothOptions, TangentMode, plan_bake_curve, plan_simplify_curve, plan_smooth_curve,
};
use crate::error::{CoreError, Result};
use crate::id::{ClipId, DocumentStamp, KeyId, MarkerId, TrackId};
use crate::interaction::{
    CurveSettings, EditCapabilities as Caps, EulerFilterOptions, HitTarget, KeyClipboard,
    MirrorAxis, PasteOptions, PasteTimeMode, QuantizeGrid, SelectionSet, TimeExtend,
    TimeExtendSide, TimeWarpConvertPolicy, TimelineSession, TrackMapping,
    plan_align_quat_hemispheres, plan_break_tangents, plan_breakdown_tween, plan_copy_keys,
    plan_enable_clip_time_warp_curve, plan_euler_filter, plan_flatten_tangents,
    plan_insert_speed_ramp_point, plan_mirror_keys, plan_paste_keys, plan_quantize_keys,
    plan_set_curve_settings, plan_set_key_tangents, plan_set_key_types, plan_set_tangent_weighted,
    plan_set_track_ruler_pinned, plan_time_extend, plan_unify_tangents,
};
use crate::model::{
    ChannelGroup, ClipFades, ClipTimeWarp, KeyframeType, TimelineDoc, TrackFlags, TrackKind,
    preview::KeyCollisionPolicy,
};
use crate::time::Tick;
use crate::transaction::{EditDelta, EditOp, EditOutcome};
use crate::view::CurveIsolationMode;

/// Semantic context menu classification locked at right-click time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContextKind {
    Key,
    TangentHandle,
    CurveSegment,
    Clip,
    ClipFade,
    Marker,
    SummaryKey,
    TrackRow,
    Empty,
}

/// Branch-bound locked context target preserving multi-selection when right-clicking a selected item.
#[derive(Clone, Debug, PartialEq)]
pub struct LockedContextTarget {
    pub stamp: DocumentStamp,
    pub kind: ContextKind,
    pub hit: HitTarget,
    pub track: Option<TrackId>,
    pub primary_key: Option<KeyId>,
    pub clip: Option<ClipId>,
    pub marker: Option<MarkerId>,
    pub tick: Tick,
    pub target_keys: Vec<(TrackId, KeyId)>,
    pub target_clips: Vec<ClipId>,
    pub target_markers: Vec<MarkerId>,
}

/// Authoring actions offered by the studio context menu across all object kinds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StudioContextAction {
    SetInterpolation(Interpolation),
    SetTangentMode(TangentMode),
    SetKeyframeType(KeyframeType),
    BreakTangents,
    UnifyTangents,
    FlattenTangents,
    SetTangentWeighted {
        weighted: bool,
        mirrored: bool,
    },
    EulerFilter {
        coupled: bool,
    },
    SetExtrapolation {
        pre: Option<Extrapolation>,
        post: Option<Extrapolation>,
    },
    CaptureGhostCurves,
    ToggleGhostCurves,
    RestoreGhostCurve(TrackId),
    ClearGhostCurves,
    TogglePinCurve(TrackId),
    TogglePinRow(TrackId),
    SetCurveIsolation(CurveIsolationMode),
    AlignQuatHemispheres(TrackId),
    EnableClipTimeWarpCurve,
    InsertSpeedRampPoint {
        smooth: bool,
    },
    RippleDeleteSelection,
    InsertGapAtPlayhead,
    ToggleRulerPinned(TrackId),
    DrillIntoSubSequence(ClipId),
    RenameTrack(TrackId),
    CopyKeys,
    PasteKeys,
    DeleteTarget,
    MirrorKeys(MirrorAxis),
    Breakdown {
        factor: f64,
    },
    QuantizeKeys(QuantizeGrid),
    TimeExtend(TimeExtend),
    SimplifyTrack(SimplifyOptions),
    SmoothTrack(SmoothOptions),
    BakeTrack(BakeOptions),
    ResetClipFades,
    #[cfg(feature = "nle")]
    SplitClipAtClick,
}

/// Declarative, toolkit-agnostic context menu item tree rendered identically across frontends.
#[derive(Clone, Debug, PartialEq)]
pub enum MenuEntry {
    Action {
        action: StudioContextAction,
        label: &'static str,
        shortcut: Option<&'static str>,
        enabled: bool,
        checked: bool,
    },
    Separator,
    Submenu {
        label: &'static str,
        entries: Vec<MenuEntry>,
    },
}

/// Output of planning a pure document context menu action (backwards-compatible with `plan_action`).
#[derive(Debug)]
pub enum ContextActionPlan {
    NoChange,
    Copied(KeyClipboard),
    Edit {
        delta: EditDelta,
        label: &'static str,
    },
}

/// Full output of executing a studio context menu action against both document and session state.
#[derive(Debug)]
pub enum ContextExecutionPlan {
    NoChange,
    SessionOnly,
    Copied(KeyClipboard),
    Edit {
        delta: EditDelta,
        label: &'static str,
    },
    BeginRename(TrackId),
    DrillIntoClip(ClipId),
}

/// Stateful headless context menu controller shared by `egui`, `imgui`, and `web-playground`.
#[derive(Debug, Default)]
pub struct ContextMenuModel {
    locked: Option<LockedContextTarget>,
}

impl ContextMenuModel {
    pub const fn new() -> Self {
        Self { locked: None }
    }

    pub fn locked(&self) -> Option<&LockedContextTarget> {
        self.locked.as_ref()
    }

    pub fn clear(&mut self) {
        self.locked = None;
    }

    /// Locks the right-click target against the session's current projection and selection.
    /// If the user right-clicks an already-selected key/clip/marker, the entire current
    /// multi-selection of that kind is targeted; otherwise only the clicked object is targeted.
    pub fn lock_target(
        &mut self,
        doc: &TimelineDoc,
        session: &TimelineSession,
        local_px: (f32, f32),
    ) -> Result<&LockedContextTarget> {
        let hit = session.hit_test_point(doc, local_px)?;
        let fallback_tick = session
            .viewport
            .x_to_tick_real(f64::from(local_px.0))?
            .round_tick()
            .ok_or(CoreError::ArithmeticOverflow)?;
        let mut target_keys = Vec::new();
        let mut target_clips = Vec::new();
        let mut target_markers = Vec::new();

        let (kind, track, primary_key, clip, marker, tick) = match hit {
            HitTarget::Key { track, keys } => {
                if session.selection.keys.contains(&(track, keys.primary)) {
                    target_keys.clone_from(&session.selection.keys);
                } else {
                    target_keys.push((track, keys.primary));
                }
                (
                    ContextKind::Key,
                    Some(track),
                    Some(keys.primary),
                    None,
                    None,
                    keys.tick,
                )
            }
            HitTarget::TangentHandle { track, key, .. } => {
                if session.selection.keys.contains(&(track, key)) {
                    target_keys.clone_from(&session.selection.keys);
                } else {
                    target_keys.push((track, key));
                }
                let tick = doc
                    .curve_track(track)
                    .ok()
                    .and_then(|c| c.key(key))
                    .map_or(fallback_tick, |k| k.tick);
                (
                    ContextKind::TangentHandle,
                    Some(track),
                    Some(key),
                    None,
                    None,
                    tick,
                )
            }
            HitTarget::CurveSegment { track, tick, .. } => (
                ContextKind::CurveSegment,
                Some(track),
                None,
                None,
                None,
                tick,
            ),
            HitTarget::ClipFadeHandle { track, clip, .. } => {
                if session.selection.clips.contains(&clip) {
                    target_clips.clone_from(&session.selection.clips);
                } else {
                    target_clips.push(clip);
                }
                (
                    ContextKind::ClipFade,
                    Some(track),
                    None,
                    Some(clip),
                    None,
                    fallback_tick,
                )
            }
            HitTarget::ClipBody { track, clip } | HitTarget::ClipEdge { track, clip, .. } => {
                if session.selection.clips.contains(&clip) {
                    target_clips.clone_from(&session.selection.clips);
                } else {
                    target_clips.push(clip);
                }
                (
                    ContextKind::Clip,
                    Some(track),
                    None,
                    Some(clip),
                    None,
                    fallback_tick,
                )
            }
            HitTarget::Marker { track, marker } | HitTarget::MarkerEdge { track, marker, .. } => {
                if session.selection.markers.contains(&marker) {
                    target_markers.clone_from(&session.selection.markers);
                } else {
                    target_markers.push(marker);
                }
                (
                    ContextKind::Marker,
                    Some(track),
                    None,
                    None,
                    Some(marker),
                    fallback_tick,
                )
            }
            HitTarget::SummaryKey { group_track, tick } => {
                collect_summary_keys_at_tick(doc, session, group_track, tick, &mut target_keys);
                (
                    ContextKind::SummaryKey,
                    Some(group_track),
                    None,
                    None,
                    None,
                    tick,
                )
            }
            HitTarget::TrackRow { track } => (
                ContextKind::TrackRow,
                Some(track),
                None,
                None,
                None,
                fallback_tick,
            ),
            _ => (ContextKind::Empty, None, None, None, None, fallback_tick),
        };

        self.locked = Some(LockedContextTarget {
            stamp: doc.stamp(),
            kind,
            hit,
            track,
            primary_key,
            clip,
            marker,
            tick,
            target_keys,
            target_clips,
            target_markers,
        });
        Ok(self.locked.as_ref().expect("just set"))
    }

    /// Builds a declarative [`MenuEntry`] tree tailored to `kind`, the locked target,
    /// `session.edit_capabilities()`, and live session state (ghosts, curve pins, isolation).
    pub fn build_menu_entries(
        &self,
        doc: &TimelineDoc,
        session: &TimelineSession,
        kind: ContextKind,
    ) -> Vec<MenuEntry> {
        let caps = session.edit_capabilities();
        let locked = self.locked.as_ref();
        let target_track = locked.and_then(|t| t.track);
        let track_editable = target_track.is_some_and(|t| doc.ensure_track_editable(t).is_ok());
        let can_edit_keys = caps.contains(Caps::KEY_EDIT) && track_editable;
        let can_edit_tangents = caps.contains(Caps::TANGENT_EDIT) && track_editable;
        let can_edit_clips = caps.contains(Caps::CLIP_EDIT) && track_editable;
        let can_edit_markers = caps.contains(Caps::MARKER_EDIT) && track_editable;
        let can_edit_props = caps.contains(Caps::TRACK_PROPERTIES) && track_editable;
        let can_clipboard = caps.contains(Caps::CLIPBOARD);

        let has_euler = target_track.is_some_and(|t| find_euler_group(doc, t).is_some());
        let has_ghosts = !session.ghost_curves().is_empty();

        let mut entries = Vec::new();
        match kind {
            ContextKind::Key | ContextKind::TangentHandle => {
                let primary_curve_key = locked
                    .and_then(|l| l.track.zip(l.primary_key))
                    .and_then(|(t, k)| doc.curve_track(t).ok().and_then(|c| c.key(k)));
                let primary_kt =
                    locked
                        .and_then(|l| l.track.zip(l.primary_key))
                        .and_then(|(t, k)| match doc.track(t)?.kind() {
                            TrackKind::Curve(c) => Some(c.key_type(k)),
                            TrackKind::Quat(q) => Some(q.key_type(k)),
                            TrackKind::Discrete(d) => Some(d.key_type(k)),
                            _ => None,
                        });

                if primary_curve_key.is_some() {
                    let cur_interp = primary_curve_key.map(|k| k.tangent.interpolation);
                    let cur_mode = primary_curve_key.map(|k| k.tangent.tangent_mode);
                    let cur_flags = primary_curve_key.map(|k| k.tangent.flags);
                    let weighted =
                        cur_flags.is_some_and(|f| f.contains(crate::curve::TangentFlags::WEIGHTED));
                    let mirrored = cur_flags
                        .is_some_and(|f| f.contains(crate::curve::TangentFlags::MIRRORED_WEIGHT));

                    entries.push(MenuEntry::Submenu {
                        label: "Interpolation",
                        entries: vec![
                            action_item(
                                StudioContextAction::SetInterpolation(Interpolation::Constant),
                                "Constant",
                                None,
                                can_edit_tangents,
                                cur_interp == Some(Interpolation::Constant),
                            ),
                            action_item(
                                StudioContextAction::SetInterpolation(Interpolation::Linear),
                                "Linear",
                                None,
                                can_edit_tangents,
                                cur_interp == Some(Interpolation::Linear),
                            ),
                            action_item(
                                StudioContextAction::SetInterpolation(Interpolation::CubicBezier),
                                "Cubic Bezier",
                                None,
                                can_edit_tangents,
                                cur_interp == Some(Interpolation::CubicBezier),
                            ),
                        ],
                    });
                    entries.push(MenuEntry::Submenu {
                        label: "Tangent Mode",
                        entries: vec![
                            action_item(
                                StudioContextAction::SetTangentMode(TangentMode::AutoClamped),
                                "Auto Clamped",
                                None,
                                can_edit_tangents,
                                cur_mode == Some(TangentMode::AutoClamped),
                            ),
                            action_item(
                                StudioContextAction::SetTangentMode(TangentMode::Auto),
                                "Auto",
                                None,
                                can_edit_tangents,
                                cur_mode == Some(TangentMode::Auto),
                            ),
                            action_item(
                                StudioContextAction::SetTangentMode(TangentMode::Vector),
                                "Vector",
                                None,
                                can_edit_tangents,
                                cur_mode == Some(TangentMode::Vector),
                            ),
                            action_item(
                                StudioContextAction::SetTangentMode(TangentMode::Aligned),
                                "Aligned",
                                None,
                                can_edit_tangents,
                                cur_mode == Some(TangentMode::Aligned),
                            ),
                            action_item(
                                StudioContextAction::SetTangentMode(TangentMode::Free),
                                "Free",
                                None,
                                can_edit_tangents,
                                cur_mode == Some(TangentMode::Free),
                            ),
                        ],
                    });
                    entries.push(MenuEntry::Submenu {
                        label: "Tangent Handles",
                        entries: vec![
                            action_item(
                                StudioContextAction::BreakTangents,
                                "Break Tangents",
                                None,
                                can_edit_tangents,
                                false,
                            ),
                            action_item(
                                StudioContextAction::UnifyTangents,
                                "Unify Tangents",
                                None,
                                can_edit_tangents,
                                false,
                            ),
                            action_item(
                                StudioContextAction::FlattenTangents,
                                "Flatten Tangents",
                                None,
                                can_edit_tangents,
                                false,
                            ),
                            MenuEntry::Separator,
                            action_item(
                                StudioContextAction::SetTangentWeighted {
                                    weighted: false,
                                    mirrored: false,
                                },
                                "Non-Weighted",
                                None,
                                can_edit_tangents,
                                !weighted,
                            ),
                            action_item(
                                StudioContextAction::SetTangentWeighted {
                                    weighted: true,
                                    mirrored: false,
                                },
                                "Weighted",
                                None,
                                can_edit_tangents,
                                weighted && !mirrored,
                            ),
                            action_item(
                                StudioContextAction::SetTangentWeighted {
                                    weighted: true,
                                    mirrored: true,
                                },
                                "Weighted + Mirrored",
                                None,
                                can_edit_tangents,
                                weighted && mirrored,
                            ),
                        ],
                    });
                }

                entries.push(MenuEntry::Submenu {
                    label: "Keyframe Type",
                    entries: vec![
                        action_item(
                            StudioContextAction::SetKeyframeType(KeyframeType::Keyframe),
                            "Keyframe",
                            None,
                            can_edit_keys,
                            primary_kt == Some(KeyframeType::Keyframe),
                        ),
                        action_item(
                            StudioContextAction::SetKeyframeType(KeyframeType::Breakdown),
                            "Breakdown",
                            None,
                            can_edit_keys,
                            primary_kt == Some(KeyframeType::Breakdown),
                        ),
                        action_item(
                            StudioContextAction::SetKeyframeType(KeyframeType::Extreme),
                            "Extreme",
                            None,
                            can_edit_keys,
                            primary_kt == Some(KeyframeType::Extreme),
                        ),
                        action_item(
                            StudioContextAction::SetKeyframeType(KeyframeType::Jitter),
                            "Jitter",
                            None,
                            can_edit_keys,
                            primary_kt == Some(KeyframeType::Jitter),
                        ),
                        action_item(
                            StudioContextAction::SetKeyframeType(KeyframeType::MovingHold),
                            "Moving Hold",
                            None,
                            can_edit_keys,
                            primary_kt == Some(KeyframeType::MovingHold),
                        ),
                    ],
                });

                entries.push(MenuEntry::Separator);
                entries.push(action_item(
                    StudioContextAction::CopyKeys,
                    "Copy Keys",
                    Some("Ctrl+C"),
                    can_clipboard,
                    false,
                ));
                entries.push(action_item(
                    StudioContextAction::PasteKeys,
                    "Paste Keys",
                    Some("Ctrl+V"),
                    can_clipboard && can_edit_keys,
                    false,
                ));
                let playhead = session.playback().playhead().floor_tick();
                let pivot = locked.map_or(playhead, |l| l.tick);
                let all_curve_keys = locked.is_some_and(|l| {
                    !l.target_keys.is_empty()
                        && l.target_keys.iter().all(|&(t, _)| {
                            matches!(
                                doc.track(t).map(crate::model::TrackEntry::kind),
                                Some(TrackKind::Curve(_))
                            )
                        })
                });
                let any_editable_curve_key = locked.is_some_and(|l| {
                    l.target_keys.iter().any(|&(t, _)| {
                        doc.ensure_track_editable(t).is_ok()
                            && matches!(
                                doc.track(t).map(crate::model::TrackEntry::kind),
                                Some(TrackKind::Curve(_))
                            )
                    })
                });
                let can_time_extend =
                    caps.contains(Caps::KEY_EDIT) && has_any_editable_key_track(doc);
                entries.push(MenuEntry::Submenu {
                    label: "Transform Keys",
                    entries: vec![
                        action_item(
                            StudioContextAction::MirrorKeys(MirrorAxis::Time(playhead)),
                            "Mirror Across Playhead",
                            None,
                            can_edit_keys,
                            false,
                        ),
                        action_item(
                            StudioContextAction::MirrorKeys(MirrorAxis::Value(0.0)),
                            "Mirror Across Value 0",
                            None,
                            can_edit_keys && all_curve_keys,
                            false,
                        ),
                        action_item(
                            StudioContextAction::Breakdown { factor: 0.5 },
                            "Breakdown Tween (50%)",
                            None,
                            caps.contains(Caps::KEY_EDIT) && any_editable_curve_key,
                            false,
                        ),
                        action_item(
                            StudioContextAction::QuantizeKeys(QuantizeGrid::FrameRate(
                                doc.timebase().frame_rate,
                            )),
                            "Quantize to Frames",
                            None,
                            can_edit_keys,
                            false,
                        ),
                        time_extend_submenu(doc, pivot, can_time_extend),
                    ],
                });
                if has_euler {
                    entries.push(MenuEntry::Submenu {
                        label: "Euler Filter",
                        entries: vec![
                            action_item(
                                StudioContextAction::EulerFilter { coupled: false },
                                "Unwrap Per-Axis (±360°)",
                                None,
                                can_edit_keys,
                                false,
                            ),
                            action_item(
                                StudioContextAction::EulerFilter { coupled: true },
                                "Coupled Alternate-Branch Filter",
                                None,
                                can_edit_keys,
                                false,
                            ),
                        ],
                    });
                }
                entries.push(MenuEntry::Separator);
                entries.push(action_item(
                    StudioContextAction::DeleteTarget,
                    "Delete Keys",
                    Some("Del"),
                    can_edit_keys,
                    false,
                ));
            }
            ContextKind::CurveSegment => {
                let curve = target_track.and_then(|t| doc.curve_track(t).ok());
                let cur_pre = curve.map(|c| c.pre_extrapolation);
                let cur_post = curve.map(|c| c.post_extrapolation);
                entries.push(extrapolation_submenu(
                    "Pre-Infinity",
                    true,
                    cur_pre,
                    can_edit_keys,
                ));
                entries.push(extrapolation_submenu(
                    "Post-Infinity",
                    false,
                    cur_post,
                    can_edit_keys,
                ));
                entries.push(MenuEntry::Submenu {
                    label: "Curve Processing",
                    entries: vec![
                        action_item(
                            StudioContextAction::SimplifyTrack(SimplifyOptions::default()),
                            "Simplify Curve",
                            None,
                            can_edit_keys,
                            false,
                        ),
                        action_item(
                            StudioContextAction::SmoothTrack(SmoothOptions {
                                filter: SmoothFilter::MovingAverage { window_radius: 1 },
                                pin_endpoints: true,
                            }),
                            "Smooth Curve",
                            None,
                            can_edit_keys,
                            false,
                        ),
                        action_item(
                            StudioContextAction::BakeTrack(BakeOptions::new(BakeStep::FrameRate(
                                doc.timebase().frame_rate,
                            ))),
                            "Bake to Frames",
                            None,
                            can_edit_keys,
                            false,
                        ),
                    ],
                });
                if has_euler {
                    entries.push(action_item(
                        StudioContextAction::EulerFilter { coupled: true },
                        "Euler Discontinuity Filter",
                        None,
                        can_edit_keys,
                        false,
                    ));
                }
                entries.push(MenuEntry::Separator);
                entries.push(ghost_submenu(target_track, session, can_edit_keys));
                if let Some(track) = target_track {
                    entries.push(curve_isolation_submenu(
                        track,
                        session.pinned_curves.contains(&track),
                        session.curve_isolation,
                    ));
                }
                entries.push(MenuEntry::Separator);
                entries.push(action_item(
                    StudioContextAction::PasteKeys,
                    "Paste Keys Here",
                    Some("Ctrl+V"),
                    can_clipboard && can_edit_keys,
                    false,
                ));
            }
            ContextKind::Clip | ContextKind::ClipFade => {
                let clip_id = locked.and_then(|l| l.clip);
                let clip = clip_id.and_then(|id| doc.clip(id));
                let has_curve_warp =
                    clip.is_some_and(|c| matches!(c.time_warp, ClipTimeWarp::Curve(_)));

                #[cfg(feature = "nle")]
                {
                    entries.push(action_item(
                        StudioContextAction::SplitClipAtClick,
                        "Split Clip Here",
                        Some("C"),
                        can_edit_clips,
                        false,
                    ));
                    entries.push(action_item(
                        StudioContextAction::RippleDeleteSelection,
                        "Ripple Delete",
                        Some("Shift+Del"),
                        can_edit_clips,
                        false,
                    ));
                    entries.push(action_item(
                        StudioContextAction::InsertGapAtPlayhead,
                        "Insert Gap at Playhead",
                        None,
                        caps.contains(Caps::CLIP_EDIT),
                        false,
                    ));
                    entries.push(MenuEntry::Separator);
                }

                if has_curve_warp {
                    entries.push(MenuEntry::Submenu {
                        label: "TimeWarp",
                        entries: vec![
                            action_item(
                                StudioContextAction::InsertSpeedRampPoint { smooth: true },
                                "Insert Smooth Speed Ramp Point",
                                None,
                                can_edit_clips,
                                false,
                            ),
                            action_item(
                                StudioContextAction::InsertSpeedRampPoint { smooth: false },
                                "Insert Linear Speed Ramp Point",
                                None,
                                can_edit_clips,
                                false,
                            ),
                        ],
                    });
                } else {
                    entries.push(action_item(
                        StudioContextAction::EnableClipTimeWarpCurve,
                        "Enable TimeWarp Curve",
                        None,
                        can_edit_clips,
                        false,
                    ));
                }

                entries.push(action_item(
                    StudioContextAction::ResetClipFades,
                    "Reset Clip Fades",
                    None,
                    can_edit_clips,
                    false,
                ));
                if let Some(cid) = clip_id {
                    entries.push(action_item(
                        StudioContextAction::DrillIntoSubSequence(cid),
                        "Drill Into Sub-Sequence",
                        Some("Enter"),
                        true,
                        false,
                    ));
                }
                entries.push(MenuEntry::Separator);
                entries.push(action_item(
                    StudioContextAction::DeleteTarget,
                    "Delete Clip",
                    Some("Del"),
                    can_edit_clips,
                    false,
                ));
            }
            ContextKind::Marker => {
                if let Some(track) = target_track {
                    let pinned = doc
                        .track(track)
                        .is_some_and(|e| e.properties().flags.contains(TrackFlags::RULER_PINNED));
                    entries.push(action_item(
                        StudioContextAction::ToggleRulerPinned(track),
                        "Pin Marker Track to Ruler",
                        None,
                        can_edit_props,
                        pinned,
                    ));
                    entries.push(MenuEntry::Separator);
                }
                entries.push(action_item(
                    StudioContextAction::DeleteTarget,
                    "Delete Marker",
                    Some("Del"),
                    can_edit_markers,
                    false,
                ));
            }
            ContextKind::SummaryKey => {
                let has_keys = locked.is_some_and(|l| !l.target_keys.is_empty());
                let any_editable_key = locked.is_some_and(|l| {
                    l.target_keys
                        .iter()
                        .any(|&(t, _)| doc.ensure_track_editable(t).is_ok())
                });
                entries.push(action_item(
                    StudioContextAction::CopyKeys,
                    "Copy Keys",
                    Some("Ctrl+C"),
                    can_clipboard && has_keys,
                    false,
                ));
                entries.push(action_item(
                    StudioContextAction::PasteKeys,
                    "Paste Keys",
                    Some("Ctrl+V"),
                    can_clipboard
                        && caps.contains(Caps::KEY_EDIT)
                        && (track_editable || any_editable_key),
                    false,
                ));
                entries.push(MenuEntry::Separator);
                entries.push(action_item(
                    StudioContextAction::DeleteTarget,
                    "Delete Keys",
                    Some("Del"),
                    caps.contains(Caps::KEY_EDIT) && any_editable_key,
                    false,
                ));
            }
            ContextKind::TrackRow => {
                if let Some(track) = target_track {
                    entries.push(action_item(
                        StudioContextAction::RenameTrack(track),
                        "Rename Track",
                        Some("F2"),
                        can_edit_props,
                        false,
                    ));
                    let row_pinned = session.is_row_pinned(track);
                    entries.push(action_item(
                        StudioContextAction::TogglePinRow(track),
                        if row_pinned {
                            "Unpin Track Row"
                        } else {
                            "Pin Track Row"
                        },
                        None,
                        true,
                        row_pinned,
                    ));
                    if let Some(entry) = doc.track(track) {
                        match entry.kind() {
                            TrackKind::Curve(_) => {
                                entries.push(MenuEntry::Separator);
                                entries.push(curve_isolation_submenu(
                                    track,
                                    session.pinned_curves.contains(&track),
                                    session.curve_isolation,
                                ));
                                entries.push(ghost_submenu(Some(track), session, can_edit_keys));
                                if has_euler {
                                    entries.push(action_item(
                                        StudioContextAction::EulerFilter { coupled: true },
                                        "Euler Discontinuity Filter",
                                        None,
                                        can_edit_keys,
                                        false,
                                    ));
                                }
                            }
                            TrackKind::Quat(_) => {
                                let label = if quat_has_cubic_hermite_flip(doc, track) {
                                    "Align Quaternion Hemispheres (Fixup: may alter CubicHermite path)"
                                } else {
                                    "Align Quaternion Hemispheres"
                                };
                                entries.push(MenuEntry::Separator);
                                entries.push(action_item(
                                    StudioContextAction::AlignQuatHemispheres(track),
                                    label,
                                    None,
                                    can_edit_keys,
                                    false,
                                ));
                            }
                            TrackKind::Marker(_) => {
                                let pinned =
                                    entry.properties().flags.contains(TrackFlags::RULER_PINNED);
                                entries.push(MenuEntry::Separator);
                                entries.push(action_item(
                                    StudioContextAction::ToggleRulerPinned(track),
                                    "Pin Marker Track to Ruler",
                                    None,
                                    can_edit_props,
                                    pinned,
                                ));
                            }
                            _ => {}
                        }
                    }
                }
            }
            ContextKind::Empty => {
                let pivot =
                    locked.map_or_else(|| session.playback().playhead().floor_tick(), |l| l.tick);
                entries.push(action_item(
                    StudioContextAction::PasteKeys,
                    "Paste Keys Here",
                    Some("Ctrl+V"),
                    can_clipboard && caps.contains(Caps::KEY_EDIT),
                    false,
                ));
                entries.push(time_extend_submenu(
                    doc,
                    pivot,
                    caps.contains(Caps::KEY_EDIT) && has_any_editable_key_track(doc),
                ));
                if has_ghosts {
                    entries.push(ghost_submenu(None, session, caps.contains(Caps::KEY_EDIT)));
                }
                #[cfg(feature = "nle")]
                {
                    entries.push(MenuEntry::Separator);
                    entries.push(action_item(
                        StudioContextAction::InsertGapAtPlayhead,
                        "Insert Gap at Playhead",
                        None,
                        caps.contains(Caps::CLIP_EDIT),
                        false,
                    ));
                }
            }
        }
        entries
    }

    /// Executes `action` against both the locked document target and `session`, supporting
    /// session-only toggles (ghost curves, curve pinning/isolation), UI intents (`BeginRename`,
    /// `DrillIntoClip`), clipboard copy, and atomic document `EditDelta`s.
    pub fn execute_action(
        &self,
        doc: &TimelineDoc,
        session: &mut TimelineSession,
        clipboard: Option<&KeyClipboard>,
        action: StudioContextAction,
    ) -> Result<ContextExecutionPlan> {
        let target = self
            .locked
            .as_ref()
            .ok_or(CoreError::EditRejected("no locked context target"))?;
        doc.validate_stamp(target.stamp)?;
        let caps = session.edit_capabilities();

        match action {
            StudioContextAction::CaptureGhostCurves => {
                let tracks = collect_ghost_capture_tracks(doc, session, target.track);
                if tracks.is_empty() {
                    return Ok(ContextExecutionPlan::NoChange);
                }
                session.capture_ghost_curves(doc, &tracks)?;
                return Ok(ContextExecutionPlan::SessionOnly);
            }
            StudioContextAction::ToggleGhostCurves => {
                session.toggle_ghost_curves();
                return Ok(ContextExecutionPlan::SessionOnly);
            }
            StudioContextAction::ClearGhostCurves => {
                session.clear_ghost_curves();
                return Ok(ContextExecutionPlan::SessionOnly);
            }
            StudioContextAction::RestoreGhostCurve(track) => {
                if !caps.contains(Caps::KEY_EDIT) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
                let Some(delta) = session.restore_ghost_curve_plan(doc, track)? else {
                    return Ok(ContextExecutionPlan::NoChange);
                };
                if delta.forward_ops.is_empty() {
                    return Ok(ContextExecutionPlan::NoChange);
                }
                if !caps.allows_delta(doc, &delta) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
                return Ok(ContextExecutionPlan::Edit {
                    delta,
                    label: "Restore ghost curve",
                });
            }
            StudioContextAction::TogglePinCurve(track) => {
                session.toggle_pin_curve(track);
                return Ok(ContextExecutionPlan::SessionOnly);
            }
            StudioContextAction::TogglePinRow(track) => {
                doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
                session.toggle_pin_row(track);
                return Ok(ContextExecutionPlan::SessionOnly);
            }
            StudioContextAction::SetCurveIsolation(mode) => {
                session.set_curve_isolation(mode);
                return Ok(ContextExecutionPlan::SessionOnly);
            }
            StudioContextAction::TimeExtend(spec) => {
                if !caps.contains(Caps::KEY_EDIT) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
                if spec.delta == Tick::ZERO {
                    return Ok(ContextExecutionPlan::NoChange);
                }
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
                    return Ok(ContextExecutionPlan::NoChange);
                }
                let delta = plan_time_extend(doc, spec, &tracks)?;
                if delta.forward_ops.is_empty() {
                    return Ok(ContextExecutionPlan::NoChange);
                }
                if !caps.allows_delta(doc, &delta) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
                return Ok(ContextExecutionPlan::Edit {
                    delta,
                    label: "Time extend",
                });
            }
            StudioContextAction::RenameTrack(track) => {
                if !caps.contains(Caps::TRACK_PROPERTIES) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
                doc.ensure_track_editable(track)?;
                return Ok(ContextExecutionPlan::BeginRename(track));
            }
            StudioContextAction::DrillIntoSubSequence(clip) => {
                doc.clip(clip).ok_or(CoreError::InvalidHandle("clip"))?;
                return Ok(ContextExecutionPlan::DrillIntoClip(clip));
            }
            StudioContextAction::CopyKeys => {
                if !caps.contains(Caps::CLIPBOARD) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
            }
            StudioContextAction::PasteKeys => {
                if !caps.contains(Caps::CLIPBOARD | Caps::KEY_EDIT) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
            }
            StudioContextAction::RippleDeleteSelection => {
                if !caps.contains(Caps::CLIP_EDIT) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
                #[cfg(feature = "nle")]
                {
                    let clips = if target.target_clips.is_empty() {
                        session.selection.clips.as_slice()
                    } else {
                        target.target_clips.as_slice()
                    };
                    if clips.is_empty() {
                        return Ok(ContextExecutionPlan::NoChange);
                    }
                    let mut tracks = session.ripple_tracks.clone();
                    for &cid in clips {
                        if let Some(owner) = doc.clip_owner(cid) {
                            tracks.push(owner);
                        }
                    }
                    tracks.sort_unstable();
                    tracks.dedup();
                    return match crate::nle::plan_ripple_delete_clips(
                        doc,
                        clips,
                        &tracks,
                        session.ripple_options,
                        session.profile.nle_options,
                    ) {
                        Ok(crate::nle::PlanOutcome::Changed(plan)) => {
                            if !caps.allows_delta(doc, &plan.delta) {
                                return Err(CoreError::EditRejected("missing edit capability"));
                            }
                            Ok(ContextExecutionPlan::Edit {
                                delta: plan.delta,
                                label: "Ripple delete selection",
                            })
                        }
                        Ok(crate::nle::PlanOutcome::NoChange) => Ok(ContextExecutionPlan::NoChange),
                        Err(crate::nle::PlanError::Core(err)) => Err(err),
                        Err(crate::nle::PlanError::Blocked(_)) => Err(CoreError::EditRejected(
                            "ripple delete blocked by clip constraints",
                        )),
                    };
                }
                #[cfg(not(feature = "nle"))]
                {
                    return Err(CoreError::EditRejected("NLE feature disabled"));
                }
            }
            StudioContextAction::InsertGapAtPlayhead => {
                if !caps.contains(Caps::CLIP_EDIT) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
                #[cfg(feature = "nle")]
                {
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
                            let kind_allowed = match entry.kind() {
                                TrackKind::Clip(_) => caps.contains(Caps::CLIP_EDIT),
                                TrackKind::Marker(_) => caps.contains(Caps::MARKER_EDIT),
                                _ => false,
                            };
                            if kind_allowed && doc.ensure_track_editable(t).is_ok() {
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
                        return Ok(ContextExecutionPlan::NoChange);
                    }
                    return match crate::nle::plan_insert_gap(
                        doc,
                        &tracks,
                        at,
                        duration,
                        session.ripple_options,
                        session.profile.nle_options,
                    ) {
                        Ok(crate::nle::PlanOutcome::Changed(plan)) => {
                            if !caps.allows_delta(doc, &plan.delta) {
                                return Err(CoreError::EditRejected("missing edit capability"));
                            }
                            Ok(ContextExecutionPlan::Edit {
                                delta: plan.delta,
                                label: "Insert gap",
                            })
                        }
                        Ok(crate::nle::PlanOutcome::NoChange) => Ok(ContextExecutionPlan::NoChange),
                        Err(crate::nle::PlanError::Core(err)) => Err(err),
                        Err(crate::nle::PlanError::Blocked(_)) => Err(CoreError::EditRejected(
                            "insert gap blocked by clip constraints",
                        )),
                    };
                }
                #[cfg(not(feature = "nle"))]
                {
                    return Err(CoreError::EditRejected("NLE feature disabled"));
                }
            }
            _ => {}
        }

        match self.plan_action(doc, clipboard, action)? {
            ContextActionPlan::NoChange => Ok(ContextExecutionPlan::NoChange),
            ContextActionPlan::Copied(clip) => Ok(ContextExecutionPlan::Copied(clip)),
            ContextActionPlan::Edit { delta, label } => {
                if !caps.allows_delta(doc, &delta) {
                    return Err(CoreError::EditRejected("missing edit capability"));
                }
                Ok(ContextExecutionPlan::Edit { delta, label })
            }
        }
    }

    /// Plans `action` against the locked right-click target after verifying the document stamp.
    /// Session-only and UI-intent actions return `ContextActionPlan::NoChange` here; use
    /// [`Self::execute_action`] to handle them.
    pub fn plan_action(
        &self,
        doc: &TimelineDoc,
        clipboard: Option<&KeyClipboard>,
        action: StudioContextAction,
    ) -> Result<ContextActionPlan> {
        let target = self
            .locked
            .as_ref()
            .ok_or(CoreError::EditRejected("no locked context target"))?;
        doc.validate_stamp(target.stamp)?;

        let key_selection = || SelectionSet {
            keys: target.target_keys.clone(),
            ..SelectionSet::default()
        };

        let outcome = |res: EditOutcome, label: &'static str| match res {
            EditOutcome::NoChange => ContextActionPlan::NoChange,
            EditOutcome::Changed(delta) => ContextActionPlan::Edit { delta, label },
        };

        let delta_plan = |delta: EditDelta, label: &'static str| {
            if delta.forward_ops.is_empty() {
                ContextActionPlan::NoChange
            } else {
                ContextActionPlan::Edit { delta, label }
            }
        };

        match action {
            StudioContextAction::SetInterpolation(interp) => {
                let res = plan_set_key_tangents(doc, &key_selection(), Some(interp), None, true)?;
                Ok(outcome(res, "Set interpolation"))
            }
            StudioContextAction::SetTangentMode(mode) => {
                let res = plan_set_key_tangents(doc, &key_selection(), None, Some(mode), true)?;
                Ok(outcome(res, "Set tangent mode"))
            }
            StudioContextAction::SetKeyframeType(kt) => {
                if target.target_keys.is_empty() {
                    return Ok(ContextActionPlan::NoChange);
                }
                let delta = plan_set_key_types(doc, &target.target_keys, kt)?;
                Ok(delta_plan(delta, "Set keyframe type"))
            }
            StudioContextAction::BreakTangents => {
                let delta = plan_break_tangents(doc, &target.target_keys)?;
                Ok(delta_plan(delta, "Break tangents"))
            }
            StudioContextAction::UnifyTangents => {
                let delta = plan_unify_tangents(doc, &target.target_keys)?;
                Ok(delta_plan(delta, "Unify tangents"))
            }
            StudioContextAction::FlattenTangents => {
                let delta = plan_flatten_tangents(doc, &target.target_keys)?;
                Ok(delta_plan(delta, "Flatten tangents"))
            }
            StudioContextAction::SetTangentWeighted { weighted, mirrored } => {
                let delta =
                    plan_set_tangent_weighted(doc, &target.target_keys, weighted, mirrored)?;
                Ok(delta_plan(delta, "Set tangent weighting"))
            }
            StudioContextAction::EulerFilter { coupled } => {
                let track = target
                    .track
                    .ok_or(CoreError::EditRejected("context target has no track"))?;
                let (tracks, order, unit) = find_euler_group(doc, track).ok_or(
                    CoreError::EditRejected("track is not part of an Euler group"),
                )?;
                let delta = plan_euler_filter(
                    doc,
                    tracks,
                    EulerFilterOptions {
                        unit,
                        try_coupled_branch_flip: coupled,
                        rotation_order: Some(order),
                    },
                )?;
                Ok(delta_plan(delta, "Euler discontinuity filter"))
            }
            StudioContextAction::SetExtrapolation { pre, post } => {
                let track = target
                    .track
                    .ok_or(CoreError::EditRejected("context target has no track"))?;
                let curve = doc.curve_track(track)?;
                let settings = CurveSettings {
                    pre_extrapolation: pre.unwrap_or(curve.pre_extrapolation),
                    post_extrapolation: post.unwrap_or(curve.post_extrapolation),
                    smooth_mode: curve.smooth_mode,
                    cyclic_handles: curve.cyclic_handles,
                };
                Ok(outcome(
                    plan_set_curve_settings(doc, track, settings)?,
                    "Set extrapolation",
                ))
            }
            StudioContextAction::AlignQuatHemispheres(track) => {
                let label = if quat_has_cubic_hermite_flip(doc, track) {
                    "Align quaternion hemispheres (CubicHermite fixup)"
                } else {
                    "Align quaternion hemispheres"
                };
                let delta = plan_align_quat_hemispheres(doc, track)?;
                Ok(delta_plan(delta, label))
            }
            StudioContextAction::EnableClipTimeWarpCurve => {
                let clip = target
                    .clip
                    .ok_or(CoreError::EditRejected("context target is not a clip"))?;
                let delta = plan_enable_clip_time_warp_curve(
                    doc,
                    clip,
                    TimeWarpConvertPolicy::Approximate,
                )?;
                Ok(delta_plan(delta, "Enable TimeWarp curve"))
            }
            StudioContextAction::InsertSpeedRampPoint { smooth } => {
                let clip = target
                    .clip
                    .ok_or(CoreError::EditRejected("context target is not a clip"))?;
                let delta = plan_insert_speed_ramp_point(doc, clip, target.tick, smooth)?;
                Ok(delta_plan(delta, "Insert speed ramp point"))
            }
            StudioContextAction::ToggleRulerPinned(track) => {
                let entry = doc.track(track).ok_or(CoreError::InvalidHandle("track"))?;
                let currently_pinned = entry.properties().flags.contains(TrackFlags::RULER_PINNED);
                let delta = plan_set_track_ruler_pinned(doc, track, !currently_pinned)?;
                Ok(delta_plan(delta, "Toggle ruler pin"))
            }
            StudioContextAction::CopyKeys => {
                if target.target_keys.is_empty() {
                    return Ok(ContextActionPlan::NoChange);
                }
                Ok(ContextActionPlan::Copied(plan_copy_keys(
                    doc,
                    &key_selection(),
                )?))
            }
            StudioContextAction::PasteKeys => {
                let Some(clip) = clipboard else {
                    return Ok(ContextActionPlan::NoChange);
                };
                let track_mapping = target
                    .track
                    .filter(|&t| {
                        matches!(
                            doc.track(t).map(crate::model::TrackEntry::kind),
                            Some(TrackKind::Curve(_))
                        )
                    })
                    .map_or(TrackMapping::SameTracks, TrackMapping::SingleTargetTrack);
                let opts = PasteOptions {
                    time_mode: PasteTimeMode::AtPlayhead(target.tick),
                    track_mapping,
                    ..PasteOptions::default()
                };
                Ok(outcome(plan_paste_keys(doc, clip, opts)?, "Paste keys"))
            }
            StudioContextAction::DeleteTarget => {
                if !target.target_keys.is_empty() {
                    let mut ops = Vec::new();
                    let mut dirty = Vec::new();
                    for &(track, id) in &target.target_keys {
                        if doc.ensure_track_editable(track).is_err() {
                            continue;
                        }
                        let Some(entry) = doc.track(track) else {
                            continue;
                        };
                        let op = match entry.kind() {
                            TrackKind::Curve(_) => EditOp::RemoveCurveKey { track, id },
                            TrackKind::Quat(_) => EditOp::RemoveQuatKey { track, id },
                            TrackKind::Discrete(_) => EditOp::RemoveDiscreteKey { track, id },
                            _ => continue,
                        };
                        ops.push(op);
                        if !dirty.contains(&track) {
                            dirty.push(track);
                        }
                    }
                    if ops.is_empty() {
                        return Ok(ContextActionPlan::NoChange);
                    }
                    let mut delta = EditDelta::new(doc, ops);
                    delta.dirty_tracks = dirty;
                    return Ok(ContextActionPlan::Edit {
                        delta,
                        label: "Delete keys",
                    });
                }
                if !target.target_markers.is_empty() {
                    let mut ops = Vec::new();
                    let mut dirty = Vec::new();
                    for &id in &target.target_markers {
                        if let Some(track) = doc.marker_owner(id)
                            && doc.ensure_track_editable(track).is_ok()
                        {
                            ops.push(EditOp::RemoveMarker { track, id });
                            if !dirty.contains(&track) {
                                dirty.push(track);
                            }
                        }
                    }
                    if ops.is_empty() {
                        return Ok(ContextActionPlan::NoChange);
                    }
                    let mut delta = EditDelta::new(doc, ops);
                    delta.dirty_tracks = dirty;
                    return Ok(ContextActionPlan::Edit {
                        delta,
                        label: "Delete markers",
                    });
                }
                if !target.target_clips.is_empty() {
                    let mut ops = Vec::new();
                    let mut dirty = Vec::new();
                    for &id in &target.target_clips {
                        if let Some(track) = doc.clip_owner(id)
                            && doc.ensure_track_editable(track).is_ok()
                        {
                            ops.push(EditOp::RemoveClip { track, id });
                            if !dirty.contains(&track) {
                                dirty.push(track);
                            }
                        }
                    }
                    if ops.is_empty() {
                        return Ok(ContextActionPlan::NoChange);
                    }
                    let mut delta = EditDelta::new(doc, ops);
                    delta.dirty_tracks = dirty;
                    return Ok(ContextActionPlan::Edit {
                        delta,
                        label: "Delete clips",
                    });
                }
                Ok(ContextActionPlan::NoChange)
            }
            StudioContextAction::MirrorKeys(axis) => Ok(outcome(
                plan_mirror_keys(doc, &key_selection(), axis)?,
                "Mirror keys",
            )),
            StudioContextAction::Breakdown { factor } => {
                let mut tracks = Vec::new();
                if target.target_keys.is_empty() {
                    let track = target
                        .track
                        .ok_or(CoreError::EditRejected("context target has no track"))?;
                    if doc.ensure_track_editable(track).is_ok()
                        && matches!(
                            doc.track(track).map(crate::model::TrackEntry::kind),
                            Some(TrackKind::Curve(_))
                        )
                    {
                        tracks.push(track);
                    }
                } else {
                    for &(track, _) in &target.target_keys {
                        if doc.ensure_track_editable(track).is_ok()
                            && matches!(
                                doc.track(track).map(crate::model::TrackEntry::kind),
                                Some(TrackKind::Curve(_))
                            )
                            && !tracks.contains(&track)
                        {
                            tracks.push(track);
                        }
                    }
                }
                if tracks.is_empty() {
                    return Ok(ContextActionPlan::NoChange);
                }
                Ok(outcome(
                    plan_breakdown_tween(doc, &tracks, target.tick, factor, None)?,
                    "Breakdown tween",
                ))
            }
            StudioContextAction::QuantizeKeys(grid) => Ok(outcome(
                plan_quantize_keys(
                    doc,
                    &key_selection(),
                    grid,
                    KeyCollisionPolicy::OverwriteExisting,
                )?,
                "Quantize keys",
            )),
            StudioContextAction::TimeExtend(spec) => {
                if spec.delta == Tick::ZERO {
                    return Ok(ContextActionPlan::NoChange);
                }
                let mut tracks = Vec::new();
                let push_editable_key_track = |tracks: &mut Vec<TrackId>, track: TrackId| {
                    if doc.ensure_track_editable(track).is_ok()
                        && matches!(
                            doc.track(track).map(crate::model::TrackEntry::kind),
                            Some(TrackKind::Curve(_) | TrackKind::Quat(_) | TrackKind::Discrete(_))
                        )
                        && !tracks.contains(&track)
                    {
                        tracks.push(track);
                    }
                };
                if !target.target_keys.is_empty() {
                    for &(track, _) in &target.target_keys {
                        push_editable_key_track(&mut tracks, track);
                    }
                } else if let Some(track) = target.track {
                    push_editable_key_track(&mut tracks, track);
                } else {
                    for (track, _) in doc.tracks() {
                        push_editable_key_track(&mut tracks, track);
                    }
                }
                if tracks.is_empty() {
                    return Ok(ContextActionPlan::NoChange);
                }
                let delta = plan_time_extend(doc, spec, &tracks)?;
                Ok(delta_plan(delta, "Time extend"))
            }
            StudioContextAction::SimplifyTrack(opts) => {
                let track = target
                    .track
                    .ok_or(CoreError::EditRejected("context target has no track"))?;
                Ok(outcome(
                    plan_simplify_curve(doc, track, None, &[], opts)?,
                    "Simplify curve",
                ))
            }
            StudioContextAction::SmoothTrack(opts) => {
                let track = target
                    .track
                    .ok_or(CoreError::EditRejected("context target has no track"))?;
                Ok(outcome(
                    plan_smooth_curve(doc, track, None, opts)?,
                    "Smooth curve",
                ))
            }
            StudioContextAction::BakeTrack(opts) => {
                let track = target
                    .track
                    .ok_or(CoreError::EditRejected("context target has no track"))?;
                Ok(outcome(
                    plan_bake_curve(doc, track, crate::model::preview::ReadView::Committed, opts)?,
                    "Bake curve",
                ))
            }
            StudioContextAction::ResetClipFades => {
                let mut ops = Vec::new();
                let mut dirty = Vec::new();
                for &clip in &target.target_clips {
                    if let Some(track) = doc.clip_owner(clip)
                        && doc.ensure_track_editable(track).is_ok()
                        && doc
                            .clip(clip)
                            .is_some_and(|c| c.fades != ClipFades::default())
                    {
                        ops.push(EditOp::SetClipFades {
                            clip,
                            fades: ClipFades::default(),
                        });
                        if !dirty.contains(&track) {
                            dirty.push(track);
                        }
                    }
                }
                if ops.is_empty() {
                    return Ok(ContextActionPlan::NoChange);
                }
                let mut delta = EditDelta::new(doc, ops);
                delta.dirty_tracks = dirty;
                Ok(ContextActionPlan::Edit {
                    delta,
                    label: "Reset clip fades",
                })
            }
            #[cfg(feature = "nle")]
            StudioContextAction::SplitClipAtClick => {
                let clip = target
                    .clip
                    .ok_or(CoreError::EditRejected("context target is not a clip"))?;
                match crate::nle::plan_split(doc, clip, target.tick) {
                    Ok(crate::nle::PlanOutcome::Changed(plan)) => Ok(ContextActionPlan::Edit {
                        delta: plan.delta,
                        label: "Split clip",
                    }),
                    Ok(crate::nle::PlanOutcome::NoChange) => Ok(ContextActionPlan::NoChange),
                    Err(crate::nle::PlanError::Core(err)) => Err(err),
                    Err(crate::nle::PlanError::Blocked(_)) => {
                        Err(CoreError::EditRejected("split blocked by clip constraints"))
                    }
                }
            }
            // Session-only / UI-intent / NLE-session actions require `execute_action`.
            StudioContextAction::CaptureGhostCurves
            | StudioContextAction::ToggleGhostCurves
            | StudioContextAction::RestoreGhostCurve(_)
            | StudioContextAction::ClearGhostCurves
            | StudioContextAction::TogglePinCurve(_)
            | StudioContextAction::TogglePinRow(_)
            | StudioContextAction::SetCurveIsolation(_)
            | StudioContextAction::RippleDeleteSelection
            | StudioContextAction::InsertGapAtPlayhead
            | StudioContextAction::DrillIntoSubSequence(_)
            | StudioContextAction::RenameTrack(_) => Ok(ContextActionPlan::NoChange),
        }
    }
}

fn action_item(
    action: StudioContextAction,
    label: &'static str,
    shortcut: Option<&'static str>,
    enabled: bool,
    checked: bool,
) -> MenuEntry {
    MenuEntry::Action {
        action,
        label,
        shortcut,
        enabled,
        checked,
    }
}

fn has_any_editable_key_track(doc: &TimelineDoc) -> bool {
    doc.tracks().any(|(track, entry)| {
        matches!(
            entry.kind(),
            TrackKind::Curve(_) | TrackKind::Quat(_) | TrackKind::Discrete(_)
        ) && doc.ensure_track_editable(track).is_ok()
    })
}

fn time_extend_submenu(doc: &TimelineDoc, pivot: Tick, enabled: bool) -> MenuEntry {
    let step = doc
        .timebase()
        .frame_rate
        .frame_to_tick(1, doc.timebase().ticks_per_second)
        .unwrap_or_else(|_| Tick(doc.timebase().ticks_per_second.max(1)));
    let neg_step = Tick(step.0.saturating_neg());
    MenuEntry::Submenu {
        label: "Time Extend",
        entries: vec![
            action_item(
                StudioContextAction::TimeExtend(TimeExtend::new(
                    pivot,
                    TimeExtendSide::Right,
                    step,
                )),
                "Extend Right (+1 Frame)",
                None,
                enabled,
                false,
            ),
            action_item(
                StudioContextAction::TimeExtend(TimeExtend::new(
                    pivot,
                    TimeExtendSide::Right,
                    neg_step,
                )),
                "Contract Right (-1 Frame)",
                None,
                enabled,
                false,
            ),
            action_item(
                StudioContextAction::TimeExtend(TimeExtend::new(
                    pivot,
                    TimeExtendSide::Left,
                    neg_step,
                )),
                "Extend Left (-1 Frame)",
                None,
                enabled,
                false,
            ),
            action_item(
                StudioContextAction::TimeExtend(TimeExtend::new(pivot, TimeExtendSide::Left, step)),
                "Contract Left (+1 Frame)",
                None,
                enabled,
                false,
            ),
        ],
    }
}

fn extrapolation_submenu(
    label: &'static str,
    is_pre: bool,
    current: Option<Extrapolation>,
    enabled: bool,
) -> MenuEntry {
    let make = |mode: Extrapolation, name: &'static str| {
        let action = if is_pre {
            StudioContextAction::SetExtrapolation {
                pre: Some(mode),
                post: None,
            }
        } else {
            StudioContextAction::SetExtrapolation {
                pre: None,
                post: Some(mode),
            }
        };
        action_item(action, name, None, enabled, current == Some(mode))
    };
    MenuEntry::Submenu {
        label,
        entries: vec![
            make(Extrapolation::Hold, "Hold"),
            make(Extrapolation::Linear, "Linear"),
            make(Extrapolation::Cycle, "Cycle"),
            make(Extrapolation::CycleWithOffset, "Cycle with Offset"),
            make(Extrapolation::PingPong, "Ping-Pong"),
        ],
    }
}

fn ghost_submenu(
    track: Option<TrackId>,
    session: &TimelineSession,
    can_edit_keys: bool,
) -> MenuEntry {
    let has_ghosts = !session.ghost_curves().is_empty();
    let ghosts_visible = session.ghost_curves_visible;
    let has_track_ghost =
        track.is_some_and(|t| session.ghost_curves().iter().any(|g| g.track_id == t));
    let mut items = vec![
        action_item(
            StudioContextAction::CaptureGhostCurves,
            "Capture Ghost Curves",
            None,
            true,
            false,
        ),
        action_item(
            StudioContextAction::ToggleGhostCurves,
            "Show Ghost Curves",
            None,
            has_ghosts,
            has_ghosts && ghosts_visible,
        ),
    ];
    if let Some(t) = track {
        items.push(action_item(
            StudioContextAction::RestoreGhostCurve(t),
            "Restore Curve from Ghost",
            None,
            has_track_ghost && can_edit_keys,
            false,
        ));
    }
    items.push(action_item(
        StudioContextAction::ClearGhostCurves,
        "Clear Ghost Curves",
        None,
        has_ghosts,
        false,
    ));
    MenuEntry::Submenu {
        label: "Ghost Reference",
        entries: items,
    }
}

fn curve_isolation_submenu(
    track: TrackId,
    is_pinned: bool,
    isolation: CurveIsolationMode,
) -> MenuEntry {
    MenuEntry::Submenu {
        label: "Curve Focus",
        entries: vec![
            action_item(
                StudioContextAction::TogglePinCurve(track),
                "Pin Curve",
                None,
                true,
                is_pinned,
            ),
            MenuEntry::Separator,
            action_item(
                StudioContextAction::SetCurveIsolation(CurveIsolationMode::Off),
                "Isolation: Off",
                None,
                true,
                isolation == CurveIsolationMode::Off,
            ),
            action_item(
                StudioContextAction::SetCurveIsolation(CurveIsolationMode::SoloPinned),
                "Isolation: Solo Pinned",
                None,
                true,
                isolation == CurveIsolationMode::SoloPinned,
            ),
            action_item(
                StudioContextAction::SetCurveIsolation(CurveIsolationMode::DimUnpinned),
                "Isolation: Dim Unpinned",
                None,
                true,
                isolation == CurveIsolationMode::DimUnpinned,
            ),
        ],
    }
}

fn find_euler_group(
    doc: &TimelineDoc,
    track: TrackId,
) -> Option<(
    [TrackId; 3],
    crate::curve::EulerOrder,
    crate::curve::AngleUnit,
)> {
    doc.channel_groups_for_track(track).find_map(|(_, group)| {
        if let ChannelGroup::Euler {
            tracks,
            order,
            unit,
        } = *group
        {
            Some((tracks, order, unit))
        } else {
            None
        }
    })
}

fn collect_ghost_capture_tracks(
    doc: &TimelineDoc,
    session: &TimelineSession,
    target_track: Option<TrackId>,
) -> Vec<TrackId> {
    let mut tracks = Vec::new();
    let push_curve = |tracks: &mut Vec<TrackId>, t: TrackId| {
        if doc.curve_track(t).is_ok() && !tracks.contains(&t) {
            tracks.push(t);
        }
    };
    if let Some(t) = target_track {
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

fn quat_has_cubic_hermite_flip(doc: &TimelineDoc, track: TrackId) -> bool {
    let Some(entry) = doc.track(track) else {
        return false;
    };
    let TrackKind::Quat(quat) = entry.kind() else {
        return false;
    };
    let qs = quat.quats();
    let interps = quat.interps();
    for i in 0..qs.len().saturating_sub(1) {
        if interps[i] == crate::curve::QuatInterp::CubicHermite
            && crate::curve::quat_dot(qs[i], qs[i + 1]) < 0.0
        {
            return true;
        }
    }
    false
}

fn summary_track_matches_filter(
    session: &TimelineSession,
    track: TrackId,
    entry: &crate::model::TrackEntry,
) -> bool {
    let is_pinned = session.pinned_curves.contains(&track);
    if session.curve_isolation == CurveIsolationMode::SoloPinned
        && matches!(entry.kind(), TrackKind::Curve(_) | TrackKind::Quat(_))
        && !is_pinned
    {
        return false;
    }
    let filter = &*session.track_filter;
    if !filter.is_active() {
        return true;
    }
    if filter.has_modifiers_only
        && !matches!(entry.kind(), TrackKind::Curve(c) if !c.modifiers().is_empty())
    {
        return false;
    }
    let locked = entry.properties().flags.contains(TrackFlags::LOCKED);
    if let Some(want_locked) = filter.locked_filter
        && locked != want_locked
    {
        return false;
    }
    if !filter.kind_mask.is_empty() {
        let bit = match entry.kind() {
            TrackKind::Curve(_) => Some(crate::view::TrackKindFilter::CURVE),
            TrackKind::Quat(_) => Some(crate::view::TrackKindFilter::QUAT),
            TrackKind::Clip(_) => Some(crate::view::TrackKindFilter::CLIP),
            TrackKind::Discrete(_) => Some(crate::view::TrackKindFilter::DISCRETE),
            TrackKind::Marker(_) => Some(crate::view::TrackKindFilter::MARKER),
            TrackKind::Group => None,
        };
        if let Some(bit) = bit
            && !filter.kind_mask.contains(bit)
        {
            return false;
        }
    }
    if filter.selected_only && !is_pinned {
        let has_sel = session.selection.tracks.contains(&track)
            || session.selection.keys.iter().any(|&(t, _)| t == track);
        if !has_sel {
            return false;
        }
    }
    filter.name_query.is_empty() || filter.name_match_range(&entry.properties().name).is_some()
}

fn collect_summary_keys_at_tick(
    doc: &TimelineDoc,
    session: &TimelineSession,
    group_track: TrackId,
    tick: Tick,
    out: &mut Vec<(TrackId, KeyId)>,
) {
    let mut stack = Vec::new();
    if let Some(children) = doc.children_of(group_track) {
        for &child in children.iter().rev() {
            stack.push(child);
        }
    }
    while let Some(tid) = stack.pop() {
        let Some(entry) = doc.track(tid) else {
            continue;
        };
        if summary_track_matches_filter(session, tid, entry) {
            match entry.kind() {
                TrackKind::Curve(c) => {
                    if let Ok(dense) = c.times().binary_search(&tick) {
                        out.push((tid, c.dense_to_key()[dense]));
                    }
                }
                TrackKind::Quat(q) => {
                    if let Ok(dense) = q.times().binary_search(&tick) {
                        out.push((tid, q.dense_to_key()[dense]));
                    }
                }
                TrackKind::Discrete(d) => {
                    if let Ok(dense) = d.times().binary_search(&tick) {
                        out.push((tid, d.dense_to_key()[dense]));
                    }
                }
                _ => {}
            }
        }
        if let Some(children) = doc.children_of(tid) {
            for &child in children.iter().rev() {
                stack.push(child);
            }
        }
    }
}
