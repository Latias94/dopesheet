use super::{
    ArrowStepMode, BeforeInput, Caps, CommitKind, CoreError, EditDelta, EditOp, EditPlan,
    FrameKeyBehavior, HistoryCommand, InputOutcome, Modifiers, PendingAction, PlanResult,
    PlayState, Result, Tick, TickReal, TimelineCommand, TimelineDoc, TimelineInput, TimelineKey,
    TimelineSession, TrackKind, Vec, editable,
};

impl TimelineSession {
    pub(super) fn key_down(
        &mut self,
        doc: &TimelineDoc,
        key: TimelineKey,
        modifiers: Modifiers,
        outcome: &mut InputOutcome,
    ) -> Result<()> {
        use TimelineCommand as Cmd;
        let cmd = match key {
            TimelineKey::KeyZ | TimelineKey::KeyY if modifiers.toggle() && !modifiers.alt => {
                if key == TimelineKey::KeyY || modifiers.shift {
                    Cmd::Redo
                } else {
                    Cmd::Undo
                }
            }
            TimelineKey::KeyZ | TimelineKey::KeyY => return Ok(()),
            TimelineKey::Space => Cmd::TogglePlayback,
            TimelineKey::Left => Cmd::StepBackward,
            TimelineKey::Right => Cmd::StepForward,
            TimelineKey::Home => Cmd::SeekStart,
            TimelineKey::End => Cmd::SeekEnd,
            TimelineKey::KeyF => match (self.frame_key_behavior, modifiers.shift) {
                (FrameKeyBehavior::AllThenShiftSelection, true) => Cmd::FrameSelection,
                (FrameKeyBehavior::SelectionOrAllThenShiftAll, false) => Cmd::FrameSelectionOrAll,
                _ => Cmd::FrameAll,
            },
            TimelineKey::Delete => Cmd::DeleteSelection,
            TimelineKey::Escape => Cmd::Cancel,
        };
        self.command(doc, cmd, outcome)
    }

    pub fn execute_command(
        &mut self,
        doc: &mut TimelineDoc,
        cmd: TimelineCommand,
    ) -> PlanResult<InputOutcome> {
        if cmd == TimelineCommand::Cancel {
            return self.handle_input(
                doc,
                TimelineInput::KeyDown {
                    key: TimelineKey::Escape,
                    modifiers: Modifiers::default(),
                },
            );
        }
        let before = BeforeInput::capture(self, doc);
        let mut out = InputOutcome {
            lease_event: self.sync_document(doc)?,
            ..Default::default()
        };
        if self.gesture.is_none() {
            self.command(doc, cmd, &mut out)?;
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
    ) -> Result<()> {
        use TimelineCommand::{
            Cancel, DeleteSelection, FrameAll, FrameSelection, FrameSelectionOrAll, FrameVisible,
            SeekEnd, SeekStart, StepBackward, StepForward, ToggleLoop, TogglePlayback,
        };
        match cmd {
            Cancel => return Ok(()),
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
                        plan,
                        kind: CommitKind::Deleted,
                        label: "Delete selection",
                    });
            }
            _ if !self.capabilities.contains(Caps::TRANSPORT) => return Ok(()),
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
            ArrowStepMode::NextKey => {
                let geometry = self.geometry(doc);
                geometry
                    .rows()
                    .flat_map(|(id, entry)| geometry.graph_keys(id, entry).iter())
                    .map(|key| TickReal::from_tick(key.tick))
                    .filter(|&time| if forward { time > now } else { time < now })
                    .min_by_key(|&time| time.diff_signed_u128(now).1)
                    .unwrap_or(now)
            }
        };
        Ok(self.playback.seek(target))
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
        affected.sort_unstable();
        delta.dirty_tracks.clone_from(&affected);
        Some(EditPlan {
            stamp: delta.stamp,
            delta,
            splits: Vec::new(),
            affected_tracks: affected,
        })
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameScope {
    All,
    Selection,
    Visible,
}
