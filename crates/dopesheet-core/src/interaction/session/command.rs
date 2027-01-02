use super::{
    ArrowStepMode, BeforeInput, Caps, CommitKind, CoreError, EditDelta, EditOp, EditPlan,
    FrameKeyBehavior, GestureKind, HistoryCommand, InputOutcome, Modifiers, PendingAction,
    PlanResult, PlayState, Result, SelectionScope, SelectionSet, Tick, TickReal, TimelineCommand,
    TimelineDoc, TimelineInput, TimelineKey, TimelineSession, TrackKind, Vec, editable,
};
use crate::interaction::{ClipboardCommand, MarqueeTargetMask, ops};
use crate::{BoundsScope, SeekCause, TimeBounds, TrackVisibilityScope};

impl TimelineSession {
    pub(super) fn resolve_key(
        &self,
        key: TimelineKey,
        modifiers: Modifiers,
    ) -> Option<TimelineCommand> {
        let cmd = self.key_map.resolve(key, modifiers)?;
        if key == TimelineKey::KeyF
            && !modifiers.alt
            && !modifiers.toggle()
            && self.frame_key_behavior == FrameKeyBehavior::SelectionOrAllThenShiftAll
        {
            match (modifiers.shift, cmd) {
                (false, TimelineCommand::FrameAll) => {
                    return Some(TimelineCommand::FrameSelectionOrAll);
                }
                (true, TimelineCommand::FrameSelection) => return Some(TimelineCommand::FrameAll),
                _ => {}
            }
        }
        Some(cmd)
    }

    pub fn execute_command(
        &mut self,
        doc: &mut TimelineDoc,
        cmd: TimelineCommand,
    ) -> PlanResult<InputOutcome> {
        if cmd == TimelineCommand::Cancel {
            return self.handle_input(doc, TimelineInput::WindowBlur);
        }
        let before = BeforeInput::capture(self, doc);
        let mut out = InputOutcome {
            lease_event: self.sync_document(doc)?,
            ..Default::default()
        };
        if cmd == TimelineCommand::ToggleRetimeCage
            && self.retime_cage_enabled
            && self.active_gesture() == Some(GestureKind::RetimeCage)
        {
            out.lease_event = self.cancel_if_active(doc)?;
        }
        if self.gesture.is_idle() {
            let rows = self.row_versions();
            self.command(doc, cmd, &mut out)?;
            if self.track_filter.selected_only
                && rows != self.row_versions()
                && self.viewport.validate().is_ok()
            {
                self.reconcile_viewport(doc)?;
            }
        }
        self.refresh_cage(doc);
        before.finish(self, doc, &mut out);
        out.repaint_hint = self.repaint_hint();
        out.needs_tick = out.repaint_hint.needs_tick();
        Ok(out)
    }

    fn command(
        &mut self,
        doc: &TimelineDoc,
        cmd: TimelineCommand,
        outcome: &mut InputOutcome,
    ) -> PlanResult<()> {
        use TimelineCommand::{
            AddMarkerAtPlayhead, Cancel, ClearSelection, CopySelection, DeleteSelection,
            DuplicateSelection, FrameAll, FrameSelection, FrameSelectionOrAll, FrameVisible,
            InsertKeyAtPlayhead, JumpNextKey, JumpNextMarker, JumpPrevKey, JumpPrevMarker,
            NudgeLeft, NudgeRight, PasteAtPlayhead, SeekEnd, SeekStart, SelectAll, SplitAtPlayhead,
            StepBackward, StepForward, StepLargeBackward, StepLargeForward, ToggleLoop,
            TogglePlayback, ToggleRetimeCage, ToggleSoftSelection, ZoomIn, ZoomOut,
        };
        match cmd {
            Cancel => return Ok(()),
            SelectAll | ClearSelection => {
                if !self.capabilities.contains(Caps::SELECTION) {
                    return Ok(());
                }
                if cmd == SelectAll {
                    let selected = self.visible_selection(doc);
                    if self.selection != selected {
                        *self.selection = selected;
                    }
                } else {
                    self.selection.update(SelectionSet::clear);
                }
            }
            CopySelection | PasteAtPlayhead => {
                if !self.capabilities.contains(Caps::CLIPBOARD) {
                    return Ok(());
                }
                let request = if cmd == CopySelection {
                    if !self.selection.keys.iter().any(|&(track, id)| {
                        crate::interaction::geometry::key_tick(
                            doc,
                            track,
                            id,
                            super::ReadView::Committed,
                        )
                        .is_some()
                    }) {
                        return Ok(());
                    }
                    ClipboardCommand::Copy
                } else {
                    if !self.capabilities.contains(Caps::KEY_EDIT) {
                        return Ok(());
                    }
                    ClipboardCommand::PasteAtPlayhead
                };
                outcome.pending_action = Some(PendingAction::Clipboard {
                    command: request,
                    stamp: doc.stamp(),
                    session: self.id(),
                    at_tick: self.playback.playhead().floor_tick(),
                    collision_policy: self.key_collision_policy,
                });
            }
            DuplicateSelection => {
                if !self.capabilities.contains(Caps::KEY_EDIT | Caps::CLIPBOARD) {
                    return Ok(());
                }
                let selected = self.editable_keys(doc);
                if selected.keys.is_empty() {
                    return Ok(());
                }
                let offset = self.nudge_step(doc, true)?;
                if offset <= Tick::ZERO {
                    return Ok(());
                }
                outcome.pending_action =
                    ops::plan_duplicate_keys(doc, &selected, offset, self.key_collision_policy)?
                        .into_inner()
                        .map(|delta| PendingAction::Timeline {
                            required_capabilities: Caps::KEY_EDIT | Caps::CLIPBOARD,
                            plan: timeline_plan(delta),
                            kind: CommitKind::Inserted,
                            label: "Duplicate keys",
                        });
            }
            ToggleRetimeCage => self.retime_cage_enabled = !self.retime_cage_enabled,
            #[cfg(feature = "nle")]
            SplitAtPlayhead => {
                if !self.capabilities.contains(Caps::CLIP_EDIT) {
                    return Ok(());
                }
                let cut = self.playback.playhead().floor_tick();
                let clips: Vec<_> = self
                    .selection
                    .clips
                    .iter()
                    .copied()
                    .filter(|&id| {
                        doc.clip_owner(id).is_some_and(|track| editable(doc, track))
                            && doc.clip(id).is_some_and(|clip| {
                                clip.start < cut && clip.range().is_ok_and(|r| cut < r.end())
                            })
                    })
                    .collect();
                if clips.is_empty() {
                    return Ok(());
                }
                outcome.pending_action =
                    crate::nle::plan_split_selection(doc, &clips, cut, self.profile.nle_options)?
                        .into_inner()
                        .map(|plan| PendingAction::Timeline {
                            plan,
                            kind: CommitKind::Edited,
                            label: "Split clips",
                            required_capabilities: Caps::CLIP_EDIT,
                        });
            }
            #[cfg(not(feature = "nle"))]
            SplitAtPlayhead => return Ok(()),
            ZoomIn | ZoomOut => {
                self.viewport_animator.interrupt_x();
                self.suspend_follow_if_playing();
                let axis = self.viewport.time_axis()?;
                let anchor = if axis.contains(self.playback.playhead()) {
                    axis.visible_x(self.playback.playhead())
                } else {
                    self.viewport.canvas_px.0 * 0.5
                };
                self.viewport.zoom_x_at(
                    anchor,
                    if cmd == ZoomIn { 1.25 } else { 0.8 },
                    1.0,
                    i64::MAX as f64,
                )?;
            }
            NudgeLeft | NudgeRight => {
                if !self
                    .capabilities
                    .intersects(Caps::KEY_EDIT | Caps::MARKER_EDIT)
                {
                    return Ok(());
                }
                outcome.pending_action =
                    self.nudge_plan(doc, cmd == NudgeRight)?
                        .map(|plan| PendingAction::Timeline {
                            required_capabilities: Caps::required_for_delta(doc, &plan.delta)
                                .unwrap_or(Caps::full()),
                            plan,
                            kind: CommitKind::Moved,
                            label: "Nudge selection",
                        });
            }
            TimelineCommand::Undo | TimelineCommand::Redo => {
                if !self.capabilities.contains(Caps::HISTORY) {
                    return Ok(());
                }
                let command = if cmd == TimelineCommand::Undo {
                    HistoryCommand::Undo
                } else {
                    HistoryCommand::Redo
                };
                outcome.pending_action = Some(PendingAction::History {
                    command,
                    stamp: doc.stamp(),
                });
            }
            FrameAll => {
                self.animate_frame_all(doc)?;
            }
            FrameSelection => {
                self.animate_frame_selection(doc)?;
            }
            FrameVisible => {
                self.animate_frame_visible(doc)?;
            }
            FrameSelectionOrAll => {
                let bounds = self.time_bounds(doc, BoundsScope::Selection)?;
                let (bounds, val_scope) = match bounds {
                    Some(_) => (bounds, FrameValueScope::Selection),
                    None => (
                        self.row_bounds(doc, TrackVisibilityScope::AllTracks)?,
                        FrameValueScope::AllTracks,
                    ),
                };
                self.frame_bounds_with_mode(doc, bounds, val_scope, true)?;
            }
            DeleteSelection => {
                if !self
                    .capabilities
                    .intersects(Caps::KEY_EDIT | Caps::CLIP_EDIT | Caps::MARKER_EDIT)
                {
                    return Ok(());
                }
                outcome.pending_action =
                    self.delete_plan(doc).map(|plan| PendingAction::Timeline {
                        required_capabilities: Caps::required_for_delta(doc, &plan.delta)
                            .unwrap_or(Caps::full()),
                        plan,
                        kind: CommitKind::Deleted,
                        label: "Delete selection",
                    });
            }
            ToggleSoftSelection => {
                self.soft_selection.enabled = !self.soft_selection.enabled;
                if self.soft_selection.enabled && self.soft_selection.radius_ticks <= 0 {
                    let tps = i128::from(doc.timebase().ticks_per_second);
                    let fr = doc.timebase().frame_rate;
                    let frame_ticks = (tps * i128::from(fr.den()) / i128::from(fr.num())).max(1);
                    self.soft_selection.radius_ticks =
                        i64::try_from(frame_ticks.saturating_mul(10)).unwrap_or(i64::MAX);
                }
            }
            InsertKeyAtPlayhead => {
                if !self.capabilities.contains(Caps::KEY_EDIT) {
                    return Ok(());
                }
                let at = self.playback.playhead().floor_tick();
                let is_keyed_editable = |t: super::TrackId| {
                    editable(doc, t)
                        && doc.track(t).is_some_and(|e| {
                            matches!(
                                e.kind(),
                                TrackKind::Curve(_) | TrackKind::Quat(_) | TrackKind::Discrete(_)
                            )
                        })
                };
                let mut targets = Vec::new();
                for t in self
                    .selection
                    .tracks
                    .iter()
                    .copied()
                    .chain(self.selection.keys.iter().map(|&(t, _)| t))
                {
                    if is_keyed_editable(t) && !targets.contains(&t) {
                        targets.push(t);
                    }
                }
                if targets.is_empty()
                    && let Some(fallback) = self
                        .geometry(doc)
                        .rows()
                        .find_map(|(t, entry)| {
                            (matches!(entry.kind(), TrackKind::Curve(_)) && editable(doc, t))
                                .then_some(t)
                        })
                        .or_else(|| {
                            self.geometry(doc).rows().find_map(|(t, entry)| {
                                (matches!(
                                    entry.kind(),
                                    TrackKind::Quat(_) | TrackKind::Discrete(_)
                                ) && editable(doc, t))
                                .then_some(t)
                            })
                        })
                {
                    targets.push(fallback);
                }
                if targets.is_empty() {
                    return Ok(());
                }
                let mut ops = Vec::with_capacity(targets.len());
                let mut dirty_tracks = Vec::with_capacity(targets.len());
                let time = TickReal::from_tick(at);
                for track in targets {
                    let Some(entry) = doc.track(track) else {
                        continue;
                    };
                    match entry.kind() {
                        TrackKind::Curve(curve) => {
                            if curve.times().binary_search(&at).is_ok() {
                                continue;
                            }
                            let val = crate::eval::curve_eval::evaluate_authored_curve_at(
                                doc, track, time,
                            )?;
                            ops.push(EditOp::InsertCurveKey {
                                track,
                                key: crate::model::CurveKey::new(
                                    at,
                                    val,
                                    crate::curve::KeyTangent::default(),
                                ),
                            });
                            dirty_tracks.push(track);
                        }
                        TrackKind::Quat(quat) => {
                            if quat.times().binary_search(&at).is_ok() {
                                continue;
                            }
                            let q = crate::eval::evaluate_quat_at(doc, track, time, None)?;
                            ops.push(EditOp::InsertQuatKey {
                                track,
                                tick: at,
                                quat: q,
                                interp: crate::curve::QuatInterp::Slerp,
                            });
                            dirty_tracks.push(track);
                        }
                        TrackKind::Discrete(discrete) => {
                            if discrete.times().binary_search(&at).is_ok() {
                                continue;
                            }
                            let pos = discrete.times().partition_point(|&t| t <= at);
                            let payload = if pos > 0 {
                                discrete.payloads()[pos - 1]
                            } else {
                                crate::id::PayloadId(0)
                            };
                            ops.push(EditOp::InsertDiscreteKey {
                                track,
                                tick: at,
                                payload,
                            });
                            dirty_tracks.push(track);
                        }
                        _ => {}
                    }
                }
                if ops.is_empty() {
                    return Ok(());
                }
                let mut delta = EditDelta::new(doc, ops);
                delta.dirty_tracks = dirty_tracks;
                outcome.pending_action = Some(PendingAction::Timeline {
                    plan: timeline_plan(delta),
                    required_capabilities: Caps::KEY_EDIT,
                    kind: CommitKind::Inserted,
                    label: "Insert key",
                });
            }
            TimelineCommand::TimeExtend(spec) => {
                if !self.capabilities.contains(Caps::KEY_EDIT) || spec.delta == Tick::ZERO {
                    return Ok(());
                }
                let in_side = |tick: Tick| match spec.side {
                    super::TimeExtendSide::Left => tick < spec.pivot,
                    super::TimeExtendSide::Right => tick > spec.pivot,
                };
                let mut selected = SelectionSet::default();
                for (track, entry) in self.geometry(doc).rows() {
                    if !editable(doc, track) {
                        continue;
                    }
                    match entry.kind() {
                        TrackKind::Curve(c) => {
                            selected.keys.extend(
                                c.times()
                                    .iter()
                                    .zip(c.dense_to_key())
                                    .filter_map(|(&t, &id)| in_side(t).then_some((track, id))),
                            );
                        }
                        TrackKind::Quat(q) => {
                            selected.keys.extend(
                                q.times()
                                    .iter()
                                    .zip(q.dense_to_key())
                                    .filter_map(|(&t, &id)| in_side(t).then_some((track, id))),
                            );
                        }
                        TrackKind::Discrete(d) => {
                            selected.keys.extend(
                                d.times()
                                    .iter()
                                    .zip(d.dense_to_key())
                                    .filter_map(|(&t, &id)| in_side(t).then_some((track, id))),
                            );
                        }
                        _ => {}
                    }
                }
                if selected.keys.is_empty() {
                    return Ok(());
                }
                let delta = ops::nudge_keys(doc, &selected, spec.delta)?;
                if !delta.forward_ops.is_empty() {
                    outcome.pending_action = Some(PendingAction::Timeline {
                        plan: timeline_plan(delta),
                        required_capabilities: Caps::KEY_EDIT,
                        kind: CommitKind::Retimed,
                        label: "Time extend",
                    });
                }
            }
            AddMarkerAtPlayhead => {
                if !self.capabilities.contains(Caps::MARKER_EDIT) {
                    return Ok(());
                }
                let at = self.playback.playhead().floor_tick();
                let target_track = self
                    .selection
                    .tracks
                    .iter()
                    .copied()
                    .find(|&t| {
                        matches!(
                            doc.track(t).map(crate::model::track::TrackEntry::kind),
                            Some(TrackKind::Marker(_))
                        ) && editable(doc, t)
                    })
                    .or_else(|| {
                        self.geometry(doc).rows().find_map(|(t, entry)| {
                            (matches!(entry.kind(), TrackKind::Marker(_)) && editable(doc, t))
                                .then_some(t)
                        })
                    });
                let Some(track) = target_track else {
                    return Ok(());
                };
                let marker = crate::model::Marker::new(
                    crate::time::TickRange::try_new(at, Tick::ZERO)?,
                    crate::id::PayloadId(0),
                    alloc::string::String::from("Marker"),
                );
                let mut delta =
                    EditDelta::new(doc, alloc::vec![EditOp::AddMarker { track, marker }]);
                delta.dirty_tracks.push(track);
                outcome.pending_action = Some(PendingAction::Timeline {
                    plan: timeline_plan(delta),
                    required_capabilities: Caps::MARKER_EDIT,
                    kind: CommitKind::Inserted,
                    label: "Add marker",
                });
            }
            TimelineCommand::RippleDeleteSelection => {
                #[cfg(feature = "nle")]
                {
                    if !self.capabilities.contains(Caps::CLIP_EDIT)
                        || self.selection.clips.is_empty()
                    {
                        return Ok(());
                    }
                    let mut tracks = self.ripple_tracks.clone();
                    for &cid in &self.selection.clips {
                        if let Some(owner) = doc.clip_owner(cid) {
                            tracks.push(owner);
                        }
                    }
                    tracks.sort_unstable();
                    tracks.dedup();
                    if let crate::nle::PlanOutcome::Changed(plan) =
                        crate::nle::plan_ripple_delete_clips(
                            doc,
                            &self.selection.clips,
                            &tracks,
                            self.ripple_options,
                            self.profile.nle_options,
                        )?
                    {
                        let required =
                            Caps::required_for_delta(doc, &plan.delta).unwrap_or(Caps::CLIP_EDIT);
                        if self.capabilities.contains(required) {
                            outcome.pending_action = Some(PendingAction::Timeline {
                                plan,
                                required_capabilities: required,
                                kind: CommitKind::Rippled,
                                label: "Ripple delete selection",
                            });
                        }
                    }
                }
            }
            TimelineCommand::RippleDeleteLoopRange => {
                #[cfg(feature = "nle")]
                {
                    if !self.capabilities.contains(Caps::CLIP_EDIT) {
                        return Ok(());
                    }
                    let Some(range) = self.effective_loop_selection().filter(|r| !r.is_empty())
                    else {
                        return Ok(());
                    };
                    let mut tracks = if self.ripple_tracks.is_empty() {
                        self.geometry(doc)
                            .rows()
                            .filter_map(|(t, entry)| {
                                (matches!(entry.kind(), TrackKind::Clip(_) | TrackKind::Marker(_))
                                    && editable(doc, t))
                                .then_some(t)
                            })
                            .collect()
                    } else {
                        self.ripple_tracks.clone()
                    };
                    tracks.sort_unstable();
                    tracks.dedup();
                    if !tracks.is_empty()
                        && let crate::nle::PlanOutcome::Changed(plan) =
                            crate::nle::plan_ripple_delete_range(
                                doc,
                                &tracks,
                                range,
                                self.ripple_options,
                                self.profile.nle_options,
                            )?
                    {
                        let required =
                            Caps::required_for_delta(doc, &plan.delta).unwrap_or(Caps::CLIP_EDIT);
                        if self.capabilities.contains(required) {
                            outcome.pending_action = Some(PendingAction::Timeline {
                                plan,
                                required_capabilities: required,
                                kind: CommitKind::Rippled,
                                label: "Ripple delete loop range",
                            });
                        }
                    }
                }
            }
            TimelineCommand::InsertGapAtPlayhead => {
                #[cfg(feature = "nle")]
                {
                    if !self.capabilities.contains(Caps::CLIP_EDIT) {
                        return Ok(());
                    }
                    let at = self.playback.playhead().floor_tick();
                    let duration = Tick(doc.timebase().ticks_per_second.max(1));
                    let mut tracks = if self.ripple_tracks.is_empty() {
                        self.geometry(doc)
                            .rows()
                            .filter_map(|(t, entry)| {
                                (matches!(entry.kind(), TrackKind::Clip(_) | TrackKind::Marker(_))
                                    && editable(doc, t))
                                .then_some(t)
                            })
                            .collect()
                    } else {
                        self.ripple_tracks.clone()
                    };
                    tracks.sort_unstable();
                    tracks.dedup();
                    if !tracks.is_empty()
                        && let crate::nle::PlanOutcome::Changed(plan) = crate::nle::plan_insert_gap(
                            doc,
                            &tracks,
                            at,
                            duration,
                            self.ripple_options,
                            self.profile.nle_options,
                        )?
                    {
                        let required =
                            Caps::required_for_delta(doc, &plan.delta).unwrap_or(Caps::CLIP_EDIT);
                        if self.capabilities.contains(required) {
                            outcome.pending_action = Some(PendingAction::Timeline {
                                plan,
                                required_capabilities: required,
                                kind: CommitKind::Rippled,
                                label: "Insert gap",
                            });
                        }
                    }
                }
            }
            TimelineCommand::PopSubSequence => return Ok(()),
            _ if !self.capabilities.contains(Caps::TRANSPORT) => return Ok(()),
            TimelineCommand::JumpPrevKeyOfType(kt) | TimelineCommand::JumpNextKeyOfType(kt) => {
                let forward = matches!(cmd, TimelineCommand::JumpNextKeyOfType(_));
                let target = self.adjacent_key_of_type(doc, kt, forward);
                outcome.playback_interval =
                    Some(self.playback.seek_with_cause(target, SeekCause::KeyJump));
            }
            JumpPrevKey | JumpNextKey => {
                let target = self.adjacent_key(doc, cmd == JumpNextKey);
                outcome.playback_interval =
                    Some(self.playback.seek_with_cause(target, SeekCause::KeyJump));
            }
            JumpPrevMarker | JumpNextMarker => {
                let target = self.adjacent_marker(doc, cmd == JumpNextMarker);
                outcome.playback_interval =
                    Some(self.playback.seek_with_cause(target, SeekCause::MarkerJump));
            }
            TogglePlayback => {
                self.playback.toggle();
                if self.playback.state() == PlayState::Playing {
                    self.resume_follow();
                }
            }
            ToggleLoop => self.set_loop_enabled(!self.loop_enabled()),
            StepBackward | StepForward => {
                outcome.playback_interval = Some(self.step_arrow(doc, cmd == StepForward, 1)?);
            }
            StepLargeBackward | StepLargeForward => {
                outcome.playback_interval =
                    Some(self.step_arrow(doc, cmd == StepLargeForward, 10)?);
            }
            SeekStart | SeekEnd => {
                let bounds = self
                    .time_bounds(doc, BoundsScope::Filtered)?
                    .unwrap_or_default();
                let (target, cause) = if cmd == SeekStart {
                    (bounds.min, SeekCause::RangeStart)
                } else {
                    (bounds.max, SeekCause::RangeEnd)
                };
                outcome.playback_interval = Some(self.playback.seek_with_cause(target, cause));
            }
        }
        outcome.consumed = true;
        outcome.needs_redraw = true;
        Ok(())
    }

    fn step_arrow(
        &mut self,
        doc: &TimelineDoc,
        forward: bool,
        multiplier: i64,
    ) -> Result<crate::eval::EvalInterval> {
        let direction = if forward { multiplier } else { -multiplier };
        let now = self.playback.playhead();
        let target = match self.profile.arrow_step_mode {
            ArrowStepMode::Frame => return self.playback.step_frame(doc.timebase(), direction),
            ArrowStepMode::Tick(step) => {
                let scaled = step
                    .0
                    .checked_mul(multiplier)
                    .ok_or(CoreError::ArithmeticOverflow)?;
                let offset = TickReal::from_tick(Tick(scaled));
                if forward {
                    now.checked_add(offset)
                } else {
                    now.checked_sub(offset)
                }
                .ok_or(CoreError::ArithmeticOverflow)?
            }
            ArrowStepMode::Beat => {
                let tempo = &doc.timebase().tempo_map;
                tempo.beat_to_tick_real(tempo.tick_real_to_beat(now)? + direction as f64)?
            }
            ArrowStepMode::NextKey => self.adjacent_key(doc, forward),
        };
        let cause = if self.profile.arrow_step_mode == ArrowStepMode::NextKey {
            SeekCause::KeyJump
        } else {
            SeekCause::FrameStep
        };
        Ok(self.playback.seek_with_cause(target, cause))
    }

    fn adjacent_marker(&self, doc: &TimelineDoc, forward: bool) -> TickReal {
        let now = self.playback.playhead();
        let view = self.read_view();
        // Marker indices are sorted by (start, id). Skip every tie at the cursor.
        self.geometry(doc)
            .rows()
            .filter_map(|(track, entry)| {
                if !matches!(entry.kind(), TrackKind::Marker(_)) {
                    return None;
                }
                let markers = doc.resolve_marker_track(track, view).ok()?.markers();
                let start = |id| {
                    TickReal::from_tick(
                        doc.resolve_marker(id, view)
                            .expect("indexed marker")
                            .range
                            .start(),
                    )
                };
                let split = markers.partition_point(|&id| {
                    if forward {
                        start(id) <= now
                    } else {
                        start(id) < now
                    }
                });
                let id = *markers.get(if forward {
                    split
                } else {
                    split.checked_sub(1)?
                })?;
                Some((start(id), track, id))
            })
            .min_by_key(|&(time, track, id)| (time.0.abs_diff(now.0), track, id))
            .map_or(now, |(time, _, _)| time)
    }

    fn adjacent_key(&self, doc: &TimelineDoc, forward: bool) -> TickReal {
        let now = self.playback.playhead();
        let geometry = self.geometry(doc);
        geometry
            .rows()
            .filter_map(|(id, entry)| geometry.graph_keys(id, entry).adjacent(now, forward))
            .map(TickReal::from_tick)
            .min_by_key(|&time| time.diff_signed_u128(now).1)
            .unwrap_or(now)
    }

    fn adjacent_key_of_type(
        &self,
        doc: &TimelineDoc,
        kind: crate::model::KeyframeType,
        forward: bool,
    ) -> TickReal {
        let now = self.playback.playhead();
        let geometry = self.geometry(doc);
        let mut best: Option<(u128, TickReal)> = None;
        for (track_id, entry) in geometry.rows() {
            let matching_tick = geometry
                .keys(track_id, entry)
                .adjacent_matching(now, forward, |id| doc.key_type(track_id, id) == kind)
                .map(TickReal::from_tick);
            if let Some(time) = matching_tick {
                let dist = time.diff_signed_u128(now).1;
                if best.is_none_or(|(best_dist, _)| dist < best_dist) {
                    best = Some((dist, time));
                }
            }
        }
        best.map_or(now, |(_, t)| t)
    }

    fn visible_selection(&self, doc: &TimelineDoc) -> SelectionSet {
        let mask = self.profile.marquee_targets;
        let geometry = self.geometry(doc);
        let mut selected = SelectionSet::default();
        for (track, entry) in geometry.rows() {
            match entry.kind() {
                TrackKind::Clip(c) if mask.contains(MarqueeTargetMask::CLIPS) => {
                    selected.clips.extend_from_slice(c.clips());
                }
                TrackKind::Marker(m) if mask.contains(MarqueeTargetMask::MARKERS) => {
                    selected.markers.extend_from_slice(m.markers());
                }
                _ if mask.contains(MarqueeTargetMask::KEYS) => selected.keys.extend(
                    geometry
                        .keys(track, entry)
                        .iter()
                        .filter(|k| k.id != super::EPHEMERAL_KEY)
                        .map(|k| (track, k.id)),
                ),
                _ => {}
            }
        }
        selected
    }

    fn editable_keys(&self, doc: &TimelineDoc) -> SelectionSet {
        SelectionSet {
            keys: self.selected_keys_in(doc, SelectionScope::VisibleEditable, true),
            ..Default::default()
        }
    }

    fn nudge_step(&self, doc: &TimelineDoc, forward: bool) -> Result<Tick> {
        let base = doc.timebase();
        let direction = if forward { 1 } else { -1 };
        let now = self.playback.playhead();
        match self.profile.arrow_step_mode {
            ArrowStepMode::Frame => base
                .frame_rate
                .frame_to_tick(direction, base.ticks_per_second),
            ArrowStepMode::Tick(t) if t <= Tick::ZERO => {
                Err(CoreError::NonFiniteOrOutOfDomain("arrow step"))
            }
            ArrowStepMode::Tick(t) => Ok(Tick(t.0 * direction)),
            ArrowStepMode::Beat | ArrowStepMode::NextKey => {
                let target = if self.profile.arrow_step_mode == ArrowStepMode::Beat {
                    let tempo = &base.tempo_map;
                    tempo.beat_to_tick_real(tempo.tick_real_to_beat(now)? + direction as f64)?
                } else {
                    self.adjacent_key(doc, forward)
                };
                target
                    .floor_tick()
                    .checked_sub(now.floor_tick())
                    .ok_or(CoreError::ArithmeticOverflow)
            }
        }
    }

    fn nudge_plan(&self, doc: &TimelineDoc, forward: bool) -> Result<Option<EditPlan>> {
        let offset = self.nudge_step(doc, forward)?;
        if offset == Tick::ZERO {
            return Ok(None);
        }
        let mut delta = if self.capabilities.contains(Caps::KEY_EDIT) {
            ops::nudge_keys(doc, &self.editable_keys(doc), offset)?
        } else {
            EditDelta::new(doc, Vec::new())
        };
        if self.capabilities.contains(Caps::MARKER_EDIT) {
            let rows = self.indexed_rows(doc).ok();
            for &id in &self.selection.markers {
                let Some(track) = doc.marker_owner(id).filter(|&t| {
                    editable(doc, t)
                        && rows.as_ref().map_or_else(
                            || self.geometry(doc).rows().any(|(visible, _)| visible == t),
                            |rows| rows.expanded.row_of_track(t).is_some(),
                        )
                }) else {
                    continue;
                };
                let mut marker = doc
                    .marker(id)
                    .ok_or(CoreError::InvalidHandle("marker"))?
                    .clone();
                marker.range = marker
                    .range
                    .checked_add(offset)
                    .ok_or(CoreError::ArithmeticOverflow)?;
                delta
                    .forward_ops
                    .push(EditOp::ReplaceMarker { track, id, marker });
                delta.dirty_tracks.push(track);
            }
        }
        Ok((!delta.forward_ops.is_empty()).then(|| timeline_plan(delta)))
    }
    /// Frames non-hidden content synchronously (0 ms), including collapsed and filtered-out rows.
    /// In raw Graph/Split modes, also fits the vertical value axis with 12% padding.
    pub fn frame_all(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.frame_bounds_with_mode(
            doc,
            self.row_bounds(doc, TrackVisibilityScope::AllTracks)?,
            FrameValueScope::AllTracks,
            false,
        )
    }

    /// Frames selected content synchronously (0 ms), independent of collapse and temporary filters.
    pub fn frame_selection(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.frame_bounds_with_mode(
            doc,
            self.time_bounds(doc, BoundsScope::Selection)?,
            FrameValueScope::Selection,
            false,
        )
    }

    /// Frames matching rows in the current tree synchronously (0 ms), including scrolled-off rows.
    pub fn frame_visible(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.frame_bounds_with_mode(
            doc,
            self.time_bounds(doc, BoundsScope::Filtered)?,
            FrameValueScope::Filtered,
            false,
        )
    }

    /// Smoothly animates framing of all non-hidden content (0 ms when `reduced_motion` is true).
    pub fn animate_frame_all(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.frame_bounds_with_mode(
            doc,
            self.row_bounds(doc, TrackVisibilityScope::AllTracks)?,
            FrameValueScope::AllTracks,
            true,
        )
    }

    /// Smoothly animates framing of selected content (0 ms when `reduced_motion` is true).
    pub fn animate_frame_selection(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.frame_bounds_with_mode(
            doc,
            self.time_bounds(doc, BoundsScope::Selection)?,
            FrameValueScope::Selection,
            true,
        )
    }

    /// Smoothly animates framing of matching filtered rows (0 ms when `reduced_motion` is true).
    pub fn animate_frame_visible(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.frame_bounds_with_mode(
            doc,
            self.time_bounds(doc, BoundsScope::Filtered)?,
            FrameValueScope::Filtered,
            true,
        )
    }

    fn frame_bounds_with_mode(
        &mut self,
        doc: &TimelineDoc,
        bounds: Option<TimeBounds>,
        val_scope: FrameValueScope,
        animate: bool,
    ) -> Result<bool> {
        self.check_document(doc)?;
        if self.has_active_mutation() {
            return Err(CoreError::EditRejected(
                "cannot frame during a mutation gesture",
            ));
        }
        let Some(TimeBounds { min, max }) = bounds else {
            return Ok(false);
        };
        let mut framed = self.viewport;
        framed.frame_ticks(min.floor_tick(), max.floor_tick(), true)?;
        let target_val = self.graph_value_bounds_padded(doc, val_scope, TimeBounds { min, max });
        if let Some((vmin, vmax)) = target_val {
            framed.value_min = vmin;
            framed.value_max = vmax;
            framed.validate()?;
        }
        if animate {
            self.suspend_follow_if_playing();
        }
        let changed = if animate && !self.profile.reduced_motion {
            let mut started = self.viewport_animator.set_target_x(
                &mut self.viewport,
                framed.time_min,
                framed.time_spanned,
                None,
                super::super::motion::FRAME_TAU_SECS,
                self.profile.reduced_motion,
            )?;
            if let Some((vmin, vmax)) = target_val {
                started |= self.viewport_animator.set_target_y(
                    &mut self.viewport,
                    vmin,
                    vmax,
                    None,
                    super::super::motion::FRAME_TAU_SECS,
                    self.profile.reduced_motion,
                )?;
            }
            started
        } else {
            self.viewport_animator.interrupt_x();
            if target_val.is_some() {
                self.viewport_animator.interrupt_y();
            }
            core::mem::replace(&mut self.viewport, framed) != framed
        };
        self.refresh_cage(doc);
        Ok(changed)
    }

    fn graph_value_bounds_padded(
        &self,
        doc: &TimelineDoc,
        scope: FrameValueScope,
        time_bounds: TimeBounds,
    ) -> Option<(f64, f64)> {
        self.viewport.pane_y_ranges().graph?;
        let y_mode = match self.viewport.mode {
            crate::view::ViewMode::DopeSheet => return None,
            crate::view::ViewMode::GraphEditor { y_mode }
            | crate::view::ViewMode::Split { y_mode, .. } => y_mode,
        };
        if y_mode == crate::view::YAxisMode::Normalized {
            return None;
        }
        let rows = self.indexed_rows(doc).ok()?;
        let query = rows.query(&self.viewport, false);
        let quat_mode = self.viewport.quat_graph_mode;
        let quat_unit = match quat_mode {
            crate::view::QuatGraphMode::ComponentsXyzw => crate::model::UnitTag::Unitless,
            crate::view::QuatGraphMode::AngularVelocityDeg => crate::model::UnitTag::Degrees,
            crate::view::QuatGraphMode::AngularVelocityRad => crate::model::UnitTag::Radians,
        };
        if y_mode == crate::view::YAxisMode::GroupedByUnit {
            // Check unit homogeneity across the exact framed scope rather than only expanded rows.
            let mut first_unit = None;
            let mut mixed = false;
            let mut check_track = |track: super::TrackId| {
                if let Some(entry) = doc.track(track) {
                    let unit = match entry.kind() {
                        TrackKind::Curve(_) => Some(entry.properties().unit),
                        TrackKind::Quat(_) => Some(quat_unit),
                        _ => None,
                    };
                    if let Some(unit) = unit {
                        if let Some(first) = first_unit {
                            if first != unit {
                                mixed = true;
                            }
                        } else {
                            first_unit = Some(unit);
                        }
                    }
                }
            };
            match scope {
                FrameValueScope::AllTracks => {
                    for t in query.tracks(TrackVisibilityScope::AllTracks, false) {
                        check_track(t);
                    }
                }
                FrameValueScope::Filtered => {
                    for t in query.tracks(TrackVisibilityScope::FilteredTree, false) {
                        check_track(t);
                    }
                }
                FrameValueScope::Selection => {
                    let visible = |t| query.is_visible(t, TrackVisibilityScope::AllTracks);
                    for &t in &self.selection.tracks {
                        if visible(t) {
                            check_track(t);
                        }
                    }
                    for &(t, _) in &self.selection.keys {
                        if visible(t) {
                            check_track(t);
                        }
                    }
                }
            }
            if mixed {
                return None;
            }
        }
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        let mut visit_val = |v: f64| {
            if v.is_finite() {
                lo = lo.min(v);
                hi = hi.max(v);
            }
        };
        let mut visit_whole_track = |track: super::TrackId| {
            let min_t = time_bounds.min;
            let max_t = time_bounds.max;
            if let Ok(curve) = doc.curve_track(track) {
                if let Ok(authored) = doc.query_curve_range_bounds_cached(
                    track,
                    super::ReadView::Committed,
                    min_t,
                    max_t,
                ) && let Ok([t_lo, t_hi]) = crate::view::curve_normalization_bounds(
                    doc,
                    track,
                    super::ReadView::Committed,
                    min_t,
                    max_t,
                    authored,
                ) {
                    visit_val(t_lo);
                    visit_val(t_hi);
                } else {
                    for &v in curve.values() {
                        visit_val(v);
                    }
                    for &(_, pre) in curve.pre_values().entries() {
                        visit_val(pre);
                    }
                }
            } else if doc
                .track(track)
                .is_some_and(|e| matches!(e.kind(), TrackKind::Quat(_)))
                && let Ok([q_lo, q_hi]) = crate::interaction::geometry::quat_graph_range_bounds(
                    doc,
                    track,
                    super::ReadView::Committed,
                    quat_mode,
                    min_t,
                    max_t,
                )
            {
                visit_val(q_lo);
                visit_val(q_hi);
            }
        };
        match scope {
            FrameValueScope::AllTracks | FrameValueScope::Filtered => {
                let vis = if scope == FrameValueScope::AllTracks {
                    TrackVisibilityScope::AllTracks
                } else {
                    TrackVisibilityScope::FilteredTree
                };
                for track in query.tracks(vis, false) {
                    visit_whole_track(track);
                }
            }
            FrameValueScope::Selection => {
                let visible = |track| query.is_visible(track, TrackVisibilityScope::AllTracks);
                for &track in &self.selection.tracks {
                    if visible(track) {
                        visit_whole_track(track);
                    }
                }
                let mut cursor = crate::eval::EvalCursor::new();
                for &(track, key_id) in &self.selection.keys {
                    if !visible(track) {
                        continue;
                    }
                    if let Ok(curve) = doc.curve_track(track)
                        && let Some(k) = curve.key(key_id)
                    {
                        let has_mods = !curve.modifiers().is_empty();
                        if has_mods {
                            let tr = TickReal::from_tick(k.tick);
                            if let Ok(authored) = doc.query_curve_range_bounds_cached(
                                track,
                                super::ReadView::Committed,
                                tr,
                                tr,
                            ) && let Ok([t_lo, t_hi]) = crate::view::curve_normalization_bounds(
                                doc,
                                track,
                                super::ReadView::Committed,
                                tr,
                                tr,
                                authored,
                            ) {
                                visit_val(t_lo);
                                visit_val(t_hi);
                                continue;
                            }
                        }
                        visit_val(k.value);
                        if let Some(pre) = k.pre_value {
                            visit_val(pre);
                        }
                    } else if let Ok(qt) = doc.resolve_quat_track(track, super::ReadView::Committed)
                        && let Some(dense_idx) = qt.dense_index(key_id)
                        && let Ok((vals, count)) =
                            crate::interaction::geometry::quat_graph_key_values(
                                doc,
                                qt,
                                track,
                                super::ReadView::Committed,
                                quat_mode,
                                dense_idx,
                                &mut cursor,
                            )
                    {
                        for &v in &vals[..count] {
                            visit_val(v);
                        }
                    }
                }
            }
        }
        if !lo.is_finite() || !hi.is_finite() || lo > hi {
            return None;
        }
        let span = hi - lo;
        let (mut vmin, mut vmax) = if span > 0.0 && span.is_finite() {
            let pad = span * 0.12;
            (lo - pad, hi + pad)
        } else {
            let pad = if lo - 1.0 < lo && hi + 1.0 > hi {
                1.0
            } else {
                lo.abs().max(hi.abs()) * 0.12
            };
            (lo - pad, hi + pad)
        };
        if !vmin.is_finite() || !vmax.is_finite() || !(vmax - vmin).is_finite() {
            vmin = lo.next_down();
            vmax = hi.next_up();
        }
        if vmax <= vmin {
            vmin = lo.next_down();
            vmax = hi.next_up();
        }
        (vmin.is_finite() && vmax.is_finite() && vmax > vmin && (vmax - vmin).is_finite())
            .then_some((vmin, vmax))
    }

    fn row_bounds(
        &self,
        doc: &TimelineDoc,
        scope: TrackVisibilityScope<'_>,
    ) -> Result<Option<TimeBounds>> {
        self.check_document(doc)?;
        let rows = self.indexed_rows(doc)?;
        let query = rows.query(&self.viewport, false);
        Ok(query
            .tracks(scope, false)
            .filter_map(|track| doc.track_bounds(doc.track(track)?.kind()))
            .reduce(TimeBounds::union))
    }

    /// Committed content in the document, expanded filtered rows, or non-hidden selection.
    pub fn time_bounds(&self, doc: &TimelineDoc, scope: BoundsScope) -> Result<Option<TimeBounds>> {
        self.check_document(doc)?;
        match scope {
            BoundsScope::Document => return Ok(doc.content_bounds()),
            BoundsScope::Filtered => {
                return self.row_bounds(doc, TrackVisibilityScope::FilteredTree);
            }
            BoundsScope::Selection => {}
        }
        let rows = self.indexed_rows(doc)?;
        let query = rows.query(&self.viewport, false);
        let visible = |track| query.is_visible(track, TrackVisibilityScope::AllTracks);
        let tracks = self.selection.tracks.iter().filter_map(|&track| {
            if !visible(track) {
                return None;
            }
            doc.track_bounds(doc.track(track)?.kind())
        });
        let keys = self.selection.keys.iter().filter_map(|&(track, id)| {
            if !visible(track) {
                return None;
            }
            let tick =
                crate::interaction::geometry::key_tick(doc, track, id, super::ReadView::Committed)?;
            Some(TimeBounds::new(tick.into(), tick.into()))
        });
        let clips = self.selection.clips.iter().filter_map(|&id| {
            if !visible(doc.clip_owner(id)?) {
                return None;
            }
            Some(TimeBounds::from_tick_range(doc.clip(id)?.range().ok()?))
        });
        let markers = self.selection.markers.iter().filter_map(|&id| {
            if !visible(doc.marker_owner(id)?) {
                return None;
            }
            Some(TimeBounds::from_tick_range(doc.marker(id)?.range))
        });
        Ok(tracks
            .chain(keys)
            .chain(clips)
            .chain(markers)
            .reduce(TimeBounds::union))
    }

    fn delete_plan(&self, doc: &TimelineDoc) -> Option<EditPlan> {
        let mut ops = Vec::new();
        let mut affected = Vec::new();
        for (track, entry) in self
            .geometry(doc)
            .rows()
            .filter(|&(track, _)| editable(doc, track))
        {
            let permission = match entry.kind() {
                TrackKind::Marker(_) => Caps::MARKER_EDIT,
                TrackKind::Clip(_) => Caps::CLIP_EDIT,
                _ => Caps::KEY_EDIT,
            };
            if !self.capabilities.contains(permission) {
                continue;
            }
            let before = ops.len();
            match entry.kind() {
                TrackKind::Clip(clips) => ops.extend(
                    clips
                        .clips()
                        .iter()
                        .filter(|id| self.selection.clips.contains(id))
                        .map(|&id| EditOp::RemoveClip { track, id }),
                ),
                TrackKind::Marker(markers) => ops.extend(
                    markers
                        .markers()
                        .iter()
                        .filter(|id| self.selection.markers.contains(id))
                        .map(|&id| EditOp::RemoveMarker { track, id }),
                ),
                kind => {
                    let mut keys: Vec<_> = self
                        .selection
                        .keys
                        .iter()
                        .filter_map(|&(owner, id)| (owner == track).then_some(id))
                        .collect();
                    keys.sort_unstable();
                    keys.dedup();
                    ops.extend(keys.into_iter().filter_map(|id| match kind {
                        TrackKind::Curve(curve) if curve.dense_index(id).is_some() => {
                            Some(EditOp::RemoveCurveKey { track, id })
                        }
                        TrackKind::Quat(quat) if quat.dense_index(id).is_some() => {
                            Some(EditOp::RemoveQuatKey { track, id })
                        }
                        TrackKind::Discrete(discrete) if discrete.dense_index(id).is_some() => {
                            Some(EditOp::RemoveDiscreteKey { track, id })
                        }
                        _ => None,
                    }));
                }
            }
            if ops.len() != before {
                affected.push(track);
            }
        }
        if ops.is_empty() {
            return None;
        }
        let mut delta = EditDelta::new(doc, ops);
        delta.dirty_tracks = affected;
        Some(timeline_plan(delta))
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum FrameValueScope {
    AllTracks,
    Filtered,
    Selection,
}

pub(super) fn timeline_plan(mut delta: EditDelta) -> EditPlan {
    delta.dirty_tracks.sort_unstable();
    delta.dirty_tracks.dedup();
    EditPlan {
        stamp: delta.stamp,
        affected_tracks: delta.dirty_tracks.clone(),
        delta,
        splits: Vec::new(),
    }
}
