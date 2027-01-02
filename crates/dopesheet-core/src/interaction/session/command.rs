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
        out.needs_tick = self.playback.state() == PlayState::Playing;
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
                self.frame_all(doc)?;
            }
            FrameSelection => {
                self.frame_selection(doc)?;
            }
            FrameVisible => {
                self.frame_visible(doc)?;
            }
            FrameSelectionOrAll => {
                let bounds = self.time_bounds(doc, BoundsScope::Selection)?;
                let bounds = match bounds {
                    Some(_) => bounds,
                    None => self.row_bounds(doc, TrackVisibilityScope::AllTracks)?,
                };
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
                let target_track = self
                    .selection
                    .tracks
                    .iter()
                    .copied()
                    .chain(self.selection.keys.iter().map(|&(t, _)| t))
                    .find(|&t| doc.curve_track(t).is_ok() && editable(doc, t))
                    .or_else(|| {
                        self.geometry(doc).rows().find_map(|(t, entry)| {
                            (matches!(entry.kind(), TrackKind::Curve(_)) && editable(doc, t))
                                .then_some(t)
                        })
                    });
                let Some(track) = target_track else {
                    return Ok(());
                };
                let curve = doc.curve_track(track)?;
                if curve.times().binary_search(&at).is_ok() {
                    return Ok(());
                }
                let val = crate::eval::curve_eval::evaluate_authored_curve_at(
                    doc,
                    track,
                    TickReal::from_tick(at),
                )?;
                let mut delta = EditDelta::new(
                    doc,
                    alloc::vec![EditOp::InsertCurveKey {
                        track,
                        key: crate::model::CurveKey::new(
                            at,
                            val,
                            crate::curve::KeyTangent::default(),
                        ),
                    }],
                );
                delta.dirty_tracks.push(track);
                outcome.pending_action = Some(PendingAction::Timeline {
                    plan: timeline_plan(delta),
                    required_capabilities: Caps::KEY_EDIT,
                    kind: CommitKind::Inserted,
                    label: "Insert key",
                });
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
            _ if !self.capabilities.contains(Caps::TRANSPORT) => return Ok(()),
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
            TogglePlayback => self.playback.toggle(),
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
    /// Frames non-hidden content, including collapsed and filtered-out rows.
    pub fn frame_all(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.frame_bounds(doc, self.row_bounds(doc, TrackVisibilityScope::AllTracks)?)
    }

    /// Frames selected content independently of collapse and temporary filters.
    pub fn frame_selection(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.frame_bounds(doc, self.time_bounds(doc, BoundsScope::Selection)?)
    }

    /// Frames matching rows in the current tree, including rows scrolled off screen.
    pub fn frame_visible(&mut self, doc: &TimelineDoc) -> Result<bool> {
        self.frame_bounds(doc, self.time_bounds(doc, BoundsScope::Filtered)?)
    }

    fn frame_bounds(&mut self, doc: &TimelineDoc, bounds: Option<TimeBounds>) -> Result<bool> {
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
        let changed = core::mem::replace(&mut self.viewport, framed) != framed;
        self.refresh_cage(doc);
        Ok(changed)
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
