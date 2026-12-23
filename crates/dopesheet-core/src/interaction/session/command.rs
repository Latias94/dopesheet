use super::{
    ArrowStepMode, BeforeInput, Caps, CommitKind, CoreError, EditDelta, EditOp, EditPlan,
    FrameKeyBehavior, GestureKind, HistoryCommand, InputOutcome, Modifiers, PendingAction,
    PlanResult, PlayState, Result, SelectionScope, SelectionSet, Tick, TickReal, TimelineCommand,
    TimelineDoc, TimelineInput, TimelineKey, TimelineSession, TrackKind, Vec, editable,
};
use crate::interaction::{ClipboardCommand, MarqueeTargetMask, ops};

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
        if self.gesture.is_none() {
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
        out.needs_tick = self.playback.state == PlayState::Playing;
        Ok(out)
    }

    fn command(
        &mut self,
        doc: &TimelineDoc,
        cmd: TimelineCommand,
        outcome: &mut InputOutcome,
    ) -> PlanResult<()> {
        use TimelineCommand::{
            Cancel, ClearSelection, CopySelection, DeleteSelection, DuplicateSelection, FrameAll,
            FrameSelection, FrameSelectionOrAll, FrameVisible, JumpNextKey, JumpPrevKey, NudgeLeft,
            NudgeRight, PasteAtPlayhead, SeekEnd, SeekStart, SelectAll, SplitAtPlayhead,
            StepBackward, StepForward, ToggleLoop, TogglePlayback, ToggleRetimeCage, ZoomIn,
            ZoomOut,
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
                    at_tick: self.playback.playhead.floor_tick(),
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
            SplitAtPlayhead => {
                if !self.capabilities.contains(Caps::CLIP_EDIT) {
                    return Ok(());
                }
                let cut = self.playback.playhead.floor_tick();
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
            ZoomIn | ZoomOut => {
                let axis = self.viewport.time_axis()?;
                let anchor = if axis.contains(self.playback.playhead) {
                    axis.visible_x(self.playback.playhead)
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
                self.frame_all(doc)?;
            }
            FrameSelection => {
                self.frame_selection(doc)?;
            }
            FrameVisible => {
                self.frame_visible(doc)?;
            }
            FrameSelectionOrAll => {
                let bounds = self
                    .content_bounds(doc, FrameScope::Selection)
                    .or_else(|| self.content_bounds(doc, FrameScope::All));
                self.frame_bounds(doc, bounds)?;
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
            _ if !self.capabilities.contains(Caps::TRANSPORT) => return Ok(()),
            JumpPrevKey | JumpNextKey => {
                let target = self.adjacent_key(doc, cmd == JumpNextKey);
                outcome.playback_interval = Some(self.playback.seek(target));
            }
            TogglePlayback => self.playback.toggle(),
            ToggleLoop => self.set_loop_enabled(!self.loop_enabled()),
            StepBackward | StepForward => {
                outcome.playback_interval = Some(self.step_arrow(doc, cmd == StepForward)?);
            }
            SeekStart | SeekEnd => {
                let (min, max) = self
                    .content_bounds(doc, FrameScope::Visible)
                    .unwrap_or_default();
                outcome.playback_interval = Some(self.playback.seek(if cmd == SeekStart {
                    min.into()
                } else {
                    max.into()
                }));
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
    ) -> Result<crate::eval::EvalInterval> {
        let direction = if forward { 1 } else { -1 };
        let now = self.playback.playhead;
        let target = match self.profile.arrow_step_mode {
            ArrowStepMode::Frame => return self.playback.step_frame(doc.timebase(), direction),
            ArrowStepMode::Tick(step) => {
                let offset = TickReal::from_tick(step);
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
        Ok(self.playback.seek(target))
    }

    fn adjacent_key(&self, doc: &TimelineDoc, forward: bool) -> TickReal {
        let now = self.playback.playhead;
        let geometry = self.geometry(doc);
        geometry
            .rows()
            .filter_map(|(id, entry)| geometry.graph_keys(id, entry).adjacent(now, forward))
            .map(TickReal::from_tick)
            .min_by_key(|&time| time.diff_signed_u128(now).1)
            .unwrap_or(now)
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
        let now = self.playback.playhead;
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
    /// Frames non-hidden content, including collapsed and filtered-out rows.
    pub fn frame_all(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.frame_bounds(doc, self.content_bounds(doc, FrameScope::All))
    }

    /// Frames selected content independently of collapse and temporary filters.
    pub fn frame_selection(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.frame_bounds(doc, self.content_bounds(doc, FrameScope::Selection))
    }

    /// Frames matching rows in the current tree, including rows scrolled off screen.
    pub fn frame_visible(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.frame_bounds(doc, self.content_bounds(doc, FrameScope::Visible))
    }

    fn frame_bounds(&mut self, doc: &TimelineDoc, bounds: Option<(Tick, Tick)>) -> Result<bool> {
        self.check_document(doc)?;
        if self.has_active_mutation() {
            return Err(CoreError::EditRejected(
                "cannot frame during a mutation gesture",
            ));
        }
        let Some((min, max)) = bounds else {
            return Ok(false);
        };
        let mut framed = self.viewport;
        framed.frame_ticks(min, max, true)?;
        let changed = core::mem::replace(&mut self.viewport, framed) != framed;
        self.refresh_cage(doc);
        Ok(changed)
    }

    fn content_bounds(&self, doc: &TimelineDoc, scope: FrameScope) -> Option<(Tick, Tick)> {
        let mut bounds: Option<(Tick, Tick)> = None;
        let mut include = |a: Tick, b: Tick| {
            bounds = Some(bounds.map_or((a, b), |(min, max)| (min.min(a), max.max(b))));
        };
        let geometry = self.geometry(doc);
        let rows = self.indexed_rows(doc).ok()?;
        let scope_tracks = if scope == FrameScope::Visible {
            crate::interaction::TrackVisibilityScope::FilteredTree
        } else {
            crate::interaction::TrackVisibilityScope::AllTracks
        };
        for track in rows
            .query(&self.viewport, false)
            .tracks(scope_tracks, false)
        {
            let entry = doc.track(track)?;
            let all = scope != FrameScope::Selection || self.selection.tracks.contains(&track);
            match entry.kind() {
                TrackKind::Clip(clips) => {
                    for &id in clips
                        .clips()
                        .iter()
                        .filter(|id| all || self.selection.clips.contains(id))
                    {
                        if let Some(range) = doc.clip(id).and_then(|clip| clip.range().ok()) {
                            include(range.start(), range.end());
                        }
                    }
                }
                TrackKind::Marker(markers) => {
                    for &id in markers
                        .markers()
                        .iter()
                        .filter(|id| all || self.selection.markers.contains(id))
                    {
                        if let Some(marker) = doc.marker(id) {
                            include(marker.range.start(), marker.range.end());
                        }
                    }
                }
                _ => {
                    for key in geometry
                        .keys(track, entry)
                        .iter()
                        .filter(|key| all || self.selection.keys.contains(&(track, key.id)))
                    {
                        include(key.tick, key.tick);
                    }
                }
            }
        }
        bounds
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

fn timeline_plan(mut delta: EditDelta) -> EditPlan {
    delta.dirty_tracks.sort_unstable();
    delta.dirty_tracks.dedup();
    EditPlan {
        stamp: delta.stamp,
        affected_tracks: delta.dirty_tracks.clone(),
        delta,
        splits: Vec::new(),
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameScope {
    All,
    Selection,
    Visible,
}
