//! Headless multi-selection-aware Context Menu model covering Keys, Tangents, Curve Segments,
//! Clips, Clip Fades, Markers, Summary Keys, Track Rows, and Empty Canvas.

use alloc::vec::Vec;

use crate::curve::{
    BakeOptions, Extrapolation, Interpolation, SimplifyOptions, SmoothOptions, TangentMode,
    plan_bake_curve, plan_simplify_curve, plan_smooth_curve,
};
use crate::error::{CoreError, Result};
use crate::id::{ClipId, DocumentStamp, KeyId, MarkerId, TrackId};
use crate::interaction::{
    CurveSettings, HitTarget, KeyClipboard, MirrorAxis, PasteOptions, PasteTimeMode, QuantizeGrid,
    SelectionSet, TimelineSession, TrackMapping, plan_breakdown_tween, plan_copy_keys,
    plan_mirror_keys, plan_paste_keys, plan_quantize_keys, plan_set_curve_settings,
    plan_set_key_tangents,
};
use crate::model::{ClipFades, TimelineDoc, TrackKind, preview::KeyCollisionPolicy};
use crate::time::Tick;
use crate::transaction::{EditDelta, EditOp, EditOutcome};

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
    SetExtrapolation {
        pre: Option<Extrapolation>,
        post: Option<Extrapolation>,
    },
    CopyKeys,
    PasteKeys,
    DeleteTarget,
    MirrorKeys(MirrorAxis),
    Breakdown {
        factor: f64,
    },
    QuantizeKeys(QuantizeGrid),
    SimplifyTrack(SimplifyOptions),
    SmoothTrack(SmoothOptions),
    BakeTrack(BakeOptions),
    ResetClipFades,
    #[cfg(feature = "nle")]
    SplitClipAtClick,
}

/// Output of planning a context menu action (either a document delta, clipboard copy, or no-op).
#[derive(Debug)]
pub enum ContextActionPlan {
    NoChange,
    Copied(KeyClipboard),
    Edit {
        delta: EditDelta,
        label: &'static str,
    },
}

/// Stateful headless context menu controller shared by `egui` and `imgui`.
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
            HitTarget::SummaryKey { group_track, tick } => (
                ContextKind::SummaryKey,
                Some(group_track),
                None,
                None,
                None,
                tick,
            ),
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

    /// Plans `action` against the locked right-click target after verifying the document stamp.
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

        match action {
            StudioContextAction::SetInterpolation(interp) => {
                let res = plan_set_key_tangents(doc, &key_selection(), Some(interp), None, true)?;
                Ok(outcome(res, "Set interpolation"))
            }
            StudioContextAction::SetTangentMode(mode) => {
                let res = plan_set_key_tangents(doc, &key_selection(), None, Some(mode), true)?;
                Ok(outcome(res, "Set tangent mode"))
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
                let track = target
                    .track
                    .ok_or(CoreError::EditRejected("context target has no track"))?;
                Ok(outcome(
                    plan_breakdown_tween(doc, &[track], target.tick, factor, None)?,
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
        }
    }
}
