#[cfg(feature = "nle")]
use super::ClipAction;
use super::{
    Caps, CoreError, CurveAction, EditPolicy, EditToolMode, FrameKeyBehavior, Gesture,
    GestureCancellation, GestureKind, HitRadii, InteractionProfile, KeyCollisionPolicy, Modifiers,
    PendingKind, PlayheadFollowMode, PointerButton, ReadView, Result, RetimePivotMode,
    RippleOptions, SelectionIntent, SelectionSet, ShiftClickBehavior, SnapConfig,
    SoftSelectionConfig, TickRange, TimelineDoc, TimelineSession, TrackFilter, TrackId, Vec,
};

impl TimelineSession {
    pub fn edit_policy(&self) -> EditPolicy {
        EditPolicy::from_capabilities(self.capabilities)
    }

    pub fn edit_capabilities(&self) -> Caps {
        self.capabilities
    }

    pub fn set_edit_capabilities(
        &mut self,
        doc: &mut TimelineDoc,
        capabilities: Caps,
    ) -> Result<GestureCancellation> {
        self.check_document(doc)?;
        let mut result = GestureCancellation::default();
        if self.capabilities != capabilities
            && (self.has_active_mutation()
                || (matches!(
                    self.gesture.as_ref(),
                    Some(
                        Gesture::Marquee(_)
                            | Gesture::Pending(super::PendingDrag {
                                kind: PendingKind::Marquee { .. },
                                ..
                            })
                    )
                ) && !capabilities.contains(Caps::SELECTION))
                || (matches!(
                    self.gesture.as_ref(),
                    Some(
                        Gesture::Scrub
                            | Gesture::LoopRange(_)
                            | Gesture::WorkRange(_)
                            | Gesture::Pending(super::PendingDrag {
                                kind: PendingKind::LoopRange { .. } | PendingKind::WorkRange { .. },
                                ..
                            })
                    )
                ) && !capabilities.contains(Caps::TRANSPORT)))
        {
            result = self.cancel_gesture(doc)?;
        }
        self.capabilities = capabilities;
        Ok(result)
    }

    pub fn loop_selection(&self) -> Option<TickRange> {
        self.playback.loop_selection()
    }
    pub(super) fn effective_loop_selection(&self) -> Option<TickRange> {
        match self.gesture.as_ref() {
            Some(Gesture::LoopRange(drag)) => Some(drag.current_range),
            _ => self.playback.loop_selection(),
        }
    }
    pub(super) fn effective_work_range(&self) -> Option<TickRange> {
        match self.gesture.as_ref() {
            Some(Gesture::WorkRange(drag)) => Some(drag.current_range),
            _ => self.work_range,
        }
    }
    pub(super) fn effective_loop_range(&self) -> Option<TickRange> {
        self.effective_loop_selection()
            .filter(|_| self.loop_enabled())
    }
    pub fn loop_enabled(&self) -> bool {
        self.playback.loop_enabled()
    }
    pub fn loop_range(&self) -> Option<TickRange> {
        self.playback.loop_range()
    }
    pub fn set_loop_range(&mut self, range: Option<TickRange>) {
        self.playback.set_loop_range(range);
    }
    /// Edit the remembered range independently of playback looping.
    pub fn set_loop_selection(&mut self, range: Option<TickRange>) {
        self.playback.set_loop_selection(range);
    }
    pub fn set_loop_enabled(&mut self, enabled: bool) {
        self.playback.set_loop_enabled(enabled);
    }

    /// Switching to read-only preserves navigation and selection gestures. Only a
    /// local mutation gesture is cancelled, even when a peer owns the preview.
    pub fn set_edit_policy(
        &mut self,
        doc: &mut TimelineDoc,
        policy: EditPolicy,
    ) -> Result<GestureCancellation> {
        self.set_edit_capabilities(doc, policy.into())
    }

    pub fn active_gesture(&self) -> Option<GestureKind> {
        Some(match self.gesture.as_ref()? {
            Gesture::Marker(drag) => {
                if drag.edge.is_some() {
                    GestureKind::TrimMarker
                } else {
                    GestureKind::MoveMarkers
                }
            }
            Gesture::Scrub => GestureKind::Scrub,
            Gesture::Pan => GestureKind::Pan,
            Gesture::Marquee(_) => GestureKind::Marquee,
            Gesture::Breakdown { .. } => GestureKind::Breakdown,
            Gesture::CurveSculpt { .. } => GestureKind::CurveSculpt,
            Gesture::Pending(pending) => match &pending.kind {
                PendingKind::Curve { action, .. } => match action {
                    CurveAction::Move { .. } => GestureKind::MoveKeys,
                    CurveAction::Tangent { .. } => GestureKind::Tangent,
                    CurveAction::Cage { .. } => GestureKind::RetimeCage,
                },
                PendingKind::DuplicateKeys { .. } => GestureKind::DuplicateKeys,
                PendingKind::Marker { edge, .. } => {
                    if edge.is_some() {
                        GestureKind::TrimMarker
                    } else {
                        GestureKind::MoveMarkers
                    }
                }
                #[cfg(feature = "nle")]
                PendingKind::Clip { kind, .. } => *kind,
                PendingKind::Marquee { .. } => GestureKind::Marquee,
                PendingKind::ClipFade { .. } => GestureKind::ClipFade,
                PendingKind::LoopRange { .. } => GestureKind::LoopRange,
                PendingKind::WorkRange { .. } => GestureKind::WorkRange,
            },
            Gesture::Curve(drag) => match drag.action {
                CurveAction::Move { .. } => GestureKind::MoveKeys,
                CurveAction::Tangent { .. } => GestureKind::Tangent,
                CurveAction::Cage { .. } => GestureKind::RetimeCage,
            },
            Gesture::DuplicateKeys(_) => GestureKind::DuplicateKeys,
            Gesture::ClipFade(_) => GestureKind::ClipFade,
            Gesture::LoopRange(_) => GestureKind::LoopRange,
            Gesture::WorkRange(_) => GestureKind::WorkRange,
            Gesture::TimeExtend(_) => GestureKind::TimeExtend,
            #[cfg(feature = "nle")]
            Gesture::Clip { drag, .. } => match drag.action {
                ClipAction::Move(_) => GestureKind::MoveClips,
                ClipAction::Trim(..) => GestureKind::Trim,
                ClipAction::Roll { .. } => GestureKind::Roll,
                ClipAction::Slip(_) => GestureKind::Slip,
                ClipAction::Slide(_) => GestureKind::Slide,
                ClipAction::Ripple { .. } => GestureKind::Ripple,
            },
        })
    }

    pub fn has_active_mutation(&self) -> bool {
        !matches!(
            self.gesture.as_ref(),
            None | Some(
                Gesture::Pan
                    | Gesture::Scrub
                    | Gesture::LoopRange(_)
                    | Gesture::WorkRange(_)
                    | Gesture::Marquee(_)
                    | Gesture::Pending(super::PendingDrag {
                        kind: PendingKind::Marquee { .. }
                            | PendingKind::LoopRange { .. }
                            | PendingKind::WorkRange { .. },
                        ..
                    })
            )
        )
    }

    pub fn captured_button(&self) -> Option<PointerButton> {
        match &self.gesture {
            super::GestureLifecycle::Idle | super::GestureLifecycle::Frozen(_) => None,
            super::GestureLifecycle::Active(g) => match g {
                Gesture::Pan => Some(PointerButton::Middle),
                Gesture::Breakdown { .. }
                | Gesture::CurveSculpt { .. }
                | Gesture::TimeExtend(_) => None,
                _ => Some(PointerButton::Primary),
            },
        }
    }

    pub(super) fn intent(&self, modifiers: Modifiers) -> SelectionIntent {
        if modifiers.toggle()
            || (modifiers.shift && self.shift_click_behavior == ShiftClickBehavior::Toggle)
        {
            SelectionIntent::Toggle
        } else if modifiers.shift {
            SelectionIntent::Extend
        } else {
            SelectionIntent::Replace
        }
    }

    pub(super) fn choose(&mut self, picked: SelectionSet, intent: SelectionIntent) {
        self.selection.update(|set| set.choose(picked, intent));
    }

    pub(super) fn require_editable(&self) -> Result<()> {
        if !self.capabilities.contains(Caps::KEY_EDIT) {
            return Err(CoreError::EditRejected("read-only session"));
        }
        Ok(())
    }

    /// Call [`Self::sync_document`] after an external document edit before building a snapshot.
    pub fn read_view(&self) -> ReadView {
        if let Some(lease) = self.gesture.as_ref().and_then(Gesture::lease) {
            ReadView::Preview(lease)
        } else if self.follow_active_preview {
            ReadView::ActivePreview
        } else {
            ReadView::Committed
        }
    }
}

/// Pane settings that survive a document reload. Row overrides are retained only for tracks present in the destination.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SessionPreferences {
    pub snap_config: SnapConfig,
    pub hit_radii: HitRadii,
    pub frame_key_behavior: FrameKeyBehavior,
    pub shift_click_behavior: ShiftClickBehavior,
    pub ripple_options: RippleOptions,
    pub soft_selection: SoftSelectionConfig,
    pub key_collision_policy: KeyCollisionPolicy,
    pub retime_cage_enabled: bool,
    #[cfg_attr(feature = "serde", serde(default))]
    pub tool_mode: EditToolMode,
    #[cfg_attr(feature = "serde", serde(default))]
    pub retime_pivot_mode: RetimePivotMode,
    #[cfg_attr(feature = "serde", serde(default))]
    pub follow_mode: PlayheadFollowMode,
    pub follow_active_preview: bool,
    pub row_height_overrides: Vec<(TrackId, f32)>,
    pub track_filter: TrackFilter,
    pub profile: InteractionProfile<crate::interaction::snap::OwnedSnapPolicy>,
    pub key_map: crate::interaction::KeyMap,
    pub capabilities: Caps,
}

impl TimelineSession {
    /// Effective snap overrides, including any lists loaded from saved preferences.
    pub fn snap_policy(&self) -> crate::interaction::SnapPolicy<'_> {
        self.snap_overrides.resolve(self.profile.snap_policy)
    }

    /// Replace both the host profile and any previously loaded snap overrides.
    pub fn set_interaction_profile(&mut self, profile: InteractionProfile) {
        self.snap_overrides = crate::interaction::snap::SnapOverrides::default();
        self.profile = profile;
    }

    pub fn preferences(&self) -> SessionPreferences {
        SessionPreferences {
            snap_config: self.snap_config,
            hit_radii: self.hit_radii,
            frame_key_behavior: self.frame_key_behavior,
            shift_click_behavior: self.shift_click_behavior,
            ripple_options: self.ripple_options,
            soft_selection: self.soft_selection,
            key_collision_policy: self.key_collision_policy,
            retime_cage_enabled: self.retime_cage_enabled,
            tool_mode: self.tool_mode,
            retime_pivot_mode: self.retime_pivot_mode,
            follow_mode: self.follow_mode,
            follow_active_preview: self.follow_active_preview,
            row_height_overrides: self.row_height_overrides.clone(),
            track_filter: self.track_filter.clone(),
            profile: self
                .profile
                .map_policy(|p| self.snap_overrides.resolve(p).into_owned()),
            key_map: self.key_map.clone(),
            capabilities: self.capabilities,
        }
    }

    pub fn apply_preferences(
        &mut self,
        doc: &mut TimelineDoc,
        prefs: SessionPreferences,
    ) -> Result<GestureCancellation> {
        self.viewport.validate_for_projection()?;
        let SessionPreferences {
            snap_config,
            hit_radii,
            frame_key_behavior,
            shift_click_behavior,
            ripple_options,
            soft_selection,
            key_collision_policy,
            retime_cage_enabled,
            tool_mode,
            retime_pivot_mode,
            follow_mode,
            follow_active_preview,
            row_height_overrides,
            track_filter,
            profile,
            key_map,
            capabilities,
        } = prefs.validated_for_doc(doc)?;
        let mut cancellation = self.set_edit_capabilities(doc, capabilities)?;
        if !retime_cage_enabled && self.active_gesture() == Some(GestureKind::RetimeCage) {
            cancellation = self.cancel_gesture(doc)?;
        }
        *self.row_height_overrides = row_height_overrides;
        self.snap_config = snap_config;
        self.hit_radii = hit_radii;
        self.frame_key_behavior = frame_key_behavior;
        self.shift_click_behavior = shift_click_behavior;
        self.ripple_options = ripple_options;
        self.soft_selection = soft_selection;
        self.key_collision_policy = key_collision_policy;
        self.retime_cage_enabled = retime_cage_enabled;
        self.tool_mode = tool_mode;
        self.retime_pivot_mode = retime_pivot_mode;
        self.follow_mode = follow_mode;
        self.follow_active_preview = follow_active_preview;
        self.profile = profile.map_policy(|p| self.snap_overrides.install(p));
        self.key_map = key_map;
        self.set_track_filter(doc, track_filter)?;
        Ok(cancellation)
    }
}

impl SessionPreferences {
    pub fn validated_for_doc(mut self, doc: &TimelineDoc) -> Result<Self> {
        let snap = &self.profile.snap_policy;
        if !snap.hysteresis.valid()
            || snap
                .value_snap_per_unit
                .iter()
                .any(|&(_, step)| !step.is_finite() || step <= 0.0)
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("snap policy"));
        }
        if matches!(self.profile.arrow_step_mode, super::ArrowStepMode::Tick(t) if t <= crate::time::Tick::ZERO)
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("arrow step"));
        }
        let row_height_overrides = &mut self.row_height_overrides;
        if (self.track_filter.kind_mask.bits() & !0x1F) != 0 {
            return Err(CoreError::NonFiniteOrOutOfDomain("track kind filter"));
        }
        if row_height_overrides
            .iter()
            .any(|&(_, h)| !h.is_finite() || h < 1.0)
        {
            return Err(CoreError::NonFiniteOrOutOfDomain("row height"));
        }
        row_height_overrides.retain(|&(id, _)| doc.track(id).is_some());
        row_height_overrides.sort_unstable_by_key(|e| e.0);
        row_height_overrides.dedup_by_key(|e| e.0);
        Ok(self)
    }
}
