use super::{
    CoreError, EvalInterval, MISSING_PANE, MultiViewHost, PaneLinkPolicy, PlanResult, PlayState,
    PlaybackController, Result, SessionId, TickReal, Vec,
};
use crate::{
    BoundsScope, ClockBinding, PanePlaybackInterval, RepaintHint, SeekCause, TickRange, TimeBounds,
    TransportRevisions,
};

/// Result of advancing playback clocks and clockless view motion across all panes by one frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameOutcome {
    pub playback_interval: EvalInterval,
    pub needs_redraw: bool,
    pub repaint_hint: RepaintHint,
    pub needs_tick: bool,
}

#[derive(Debug)]
pub(super) struct GroupClock {
    pub(super) playback: PlaybackController,
    interval: EvalInterval,
    members: usize,
}

impl super::TimelinePaneView {
    pub(super) fn clock_source<'a>(
        &self,
        shared: &'a PlaybackController,
        groups: &'a super::BTreeMap<crate::ClockGroupId, GroupClock>,
    ) -> Option<&'a PlaybackController> {
        match self.clock {
            ClockBinding::Shared => Some(shared),
            ClockBinding::Group(id) => Some(&groups[&id].playback),
            _ => None,
        }
    }
    fn observe(&mut self, clock: &PlaybackController) {
        self.observed_clock = clock.revisions();
        self.observed_local = self.session.playback().revisions();
    }
    pub(super) fn follow_clock(
        &mut self,
        shared: &PlaybackController,
        groups: &super::BTreeMap<crate::ClockGroupId, GroupClock>,
    ) {
        if let Some(clock) = self.clock_source(shared, groups) {
            self.session
                .playback_mut()
                .sync_commands_from(clock, self.observed_clock);
            self.observe(clock);
        }
    }
}

impl MultiViewHost {
    pub fn clock_binding(&self, id: SessionId) -> Result<ClockBinding> {
        Ok(self.pane(id).ok_or(MISSING_PANE)?.clock)
    }

    /// The first member seeds a group's clock. Later members adopt its current state.
    pub fn set_clock_binding(&mut self, id: SessionId, binding: ClockBinding) -> Result<()> {
        let old_binding = self.pane(id).ok_or(MISSING_PANE)?.clock;
        if old_binding == binding {
            return Ok(());
        }
        if self.panes[&id].session.active_gesture()
            == Some(crate::interaction::GestureKind::LoopRange)
        {
            self.cancel_gesture(id)?;
        }
        let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
        if let ClockBinding::Group(group) = pane.clock {
            let old = self.clocks.get_mut(&group).expect("registered clock");
            old.members -= 1;
            if old.members == 0 {
                self.clocks.remove(&group);
            }
        }
        let playback = pane.session.playback_mut();
        match binding {
            ClockBinding::Shared => playback.adopt_state_preserving_revisions(&self.playback),
            ClockBinding::Group(group) => {
                let clock = self.clocks.entry(group).or_insert(GroupClock {
                    playback: *playback,
                    interval: EvalInterval::default(),
                    members: 0,
                });
                clock.members += 1;
                playback.adopt_state_preserving_revisions(&clock.playback);
            }
            ClockBinding::Independent | ClockBinding::External => {}
        }
        pane.clock = binding;
        if let Some(clock) = pane.clock_source(&self.playback, &self.clocks) {
            pane.observe(clock);
        }
        pane.last_interval = None;
        Ok(())
    }
    pub(super) fn reset_clocks(&mut self) {
        self.playback.reset_for_reload();
        for clock in self.clocks.values_mut() {
            clock.playback.reset_for_reload();
        }
        for pane in self.panes.values_mut() {
            if let Some(clock) = pane.clock_source(&self.playback, &self.clocks) {
                pane.observe(clock);
            }
        }
    }
    pub const fn playback(&self) -> PlaybackController {
        self.playback
    }
    // A read-modify-write of a clock snapshot can carry multiple commands,
    // including repeated seeks to the same position. Replacements with unrelated
    // or unchanged counters retain the value-based adoption semantics.
    pub(in crate::workspace) fn apply_playback_snapshot(
        current: &mut PlaybackController,
        next: &PlaybackController,
    ) {
        let before = current.revisions();
        let after = next.revisions();
        let loop_changed_without_rev = (current.loop_mode() != next.loop_mode()
            || current.loop_selection() != next.loop_selection())
            && after.loop_range == before.loop_range;
        if !loop_changed_without_rev
            && after != before
            && after.seek >= before.seek
            && after.state >= before.state
            && after.reset >= before.reset
            && after.loop_range >= before.loop_range
        {
            current.sync_commands_from(next, before);
        } else {
            current.adopt_state_preserving_revisions(next);
        }
    }
    pub fn set_playback(&mut self, playback: PlaybackController) {
        Self::apply_playback_snapshot(&mut self.playback, &playback);
        self.propagate_clock(ClockBinding::Shared, None);
    }
    fn propagate_clock(&mut self, binding: ClockBinding, origin: Option<SessionId>) {
        for (&id, pane) in &mut self.panes {
            if pane.clock == binding && Some(id) != origin {
                pane.follow_clock(&self.playback, &self.clocks);
                pane.link_state
                    .observe_clock(pane.session.playback().playhead());
            }
        }
    }
    pub(in crate::workspace) fn mirror_shared_playback(&mut self, id: SessionId) {
        let pane = self.panes.get_mut(&id).expect("live pane");
        let playback = *pane.session.playback();
        let binding = pane.clock;
        let clock = match binding {
            ClockBinding::Shared => &mut self.playback,
            ClockBinding::Group(group) => {
                &mut self
                    .clocks
                    .get_mut(&group)
                    .expect("registered clock")
                    .playback
            }
            _ => return,
        };
        if pane.observed_local == playback.revisions() {
            if pane.observed_clock != clock.revisions() {
                pane.session
                    .playback_mut()
                    .sync_commands_from(clock, pane.observed_clock);
                pane.observe(clock);
                self.propagate_clock(binding, Some(id));
                return;
            }
            if playback.playhead() == clock.playhead()
                && playback.cursor_unstarted() == clock.cursor_unstarted()
                && playback.loop_mode() == clock.loop_mode()
                && playback.loop_selection() == clock.loop_selection()
            {
                return;
            }
            if playback.loop_mode() != clock.loop_mode()
                || playback.loop_selection() != clock.loop_selection()
            {
                clock.adopt_state_preserving_revisions(&playback);
                pane.session
                    .playback_mut()
                    .sync_commands_from(clock, pane.observed_clock);
                pane.observe(clock);
                self.propagate_clock(binding, Some(id));
                return;
            }
        }
        clock.sync_commands_from(&playback, pane.observed_local);
        pane.observe(clock);
        self.propagate_clock(binding, Some(id));
    }
    pub fn step_playback(&mut self, dt_secs: f64) -> Result<EvalInterval> {
        self.step_clocks(dt_secs, |_| {})
    }
    /// Clear and refill `out` in session order. External panes contribute no interval.
    /// Return the shared traversal when it advanced, otherwise the first moving pane.
    pub fn step_playback_into(
        &mut self,
        dt_secs: f64,
        out: &mut Vec<PanePlaybackInterval>,
    ) -> Result<EvalInterval> {
        out.clear();
        self.step_clocks(dt_secs, |entry| out.push(entry))
    }

    /// Advances playback clocks once (filling `out` in session order) and advances clockless
    /// wall-clock UI view motion (`EdgeAutoPan`, `ViewportAnimator`, `PlayheadFollowMode`) on
    /// every pane (including `External`, paused, and reversed panes). Linked `TIME_WINDOW` /
    /// `GRAPH_Y` changes propagate to peer panes and interrupt only conflicting axis animations.
    pub fn advance_frame_into(
        &mut self,
        dt_secs: f64,
        out: &mut Vec<PanePlaybackInterval>,
    ) -> PlanResult<FrameOutcome> {
        if !dt_secs.is_finite() || dt_secs < 0.0 {
            return Err(CoreError::NonFiniteOrOutOfDomain("advance_frame dt_secs").into());
        }
        self.reconcile_external_doc_edit()?;
        let mut playback_interval = self.step_playback_into(dt_secs, out)?;
        let mut needs_redraw = out
            .iter()
            .any(|entry| entry.interval.delta != TickReal::ZERO);

        let mut ids = core::mem::take(&mut self.pane_id_scratch);
        ids.clear();
        ids.extend(self.panes.keys().copied());
        let mut pushed_tw = core::mem::take(&mut self.pushed_time_window_scratch);
        pushed_tw.clear();

        let result: PlanResult<()> = (|| {
            for &id in &ids {
                let allow_follow = !pushed_tw.contains(&id);
                let step = {
                    let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
                    pane.session
                        .advance_view_for_host(&mut self.doc, dt_secs, allow_follow)
                };
                if self.expected_preview != self.doc.active_preview_stamp() {
                    self.observe_preview();
                }
                let outcome = step?;
                if let Some(interval) = outcome.playback_interval {
                    // Always mirror synthetic Scrub seeks (even same-tick) so TransportRevisions::seek stays in sync.
                    self.mirror_shared_playback(id);
                    if let Some(pane) = self.panes.get_mut(&id) {
                        pane.last_interval = Some(interval);
                    }
                    out.push(PanePlaybackInterval {
                        session_id: id,
                        interval,
                    });
                    if playback_interval.delta == TickReal::ZERO {
                        playback_interval = interval;
                    }
                    needs_redraw = true;
                } else if outcome.changes.playhead_changed {
                    self.mirror_shared_playback(id);
                }
                if outcome.changes.viewport_changed
                    || outcome.changes.selection_changed
                    || outcome.changes.playhead_changed
                    || outcome.playback_interval.is_some()
                {
                    self.sync_known_fields_tracking(
                        id,
                        PaneLinkPolicy::TIME_WINDOW
                            | PaneLinkPolicy::GRAPH_Y
                            | PaneLinkPolicy::SELECTION
                            | PaneLinkPolicy::PLAYHEAD,
                        Some(&mut pushed_tw),
                    );
                }
                needs_redraw |= outcome.needs_redraw;
            }
            Ok(())
        })();

        self.pane_id_scratch = ids;
        self.pushed_time_window_scratch = pushed_tw;
        result?;

        let mut repaint_hint = RepaintHint::Idle;
        for pane in self.panes.values() {
            repaint_hint = repaint_hint.merge(pane.session.view_repaint_hint());
            if pane.clock != ClockBinding::External
                && pane.session.playback().state() == PlayState::Playing
                && pane.session.playback().speed() != 0.0
            {
                repaint_hint = repaint_hint.merge(RepaintHint::Continuous);
            }
        }
        Ok(FrameOutcome {
            playback_interval,
            needs_redraw,
            repaint_hint,
            needs_tick: repaint_hint.needs_tick(),
        })
    }

    /// Zero-allocation steady-state wrapper around [`Self::advance_frame_into`] when per-pane
    /// intervals are not needed.
    pub fn advance_frame(&mut self, dt_secs: f64) -> PlanResult<FrameOutcome> {
        let mut intervals = core::mem::take(&mut self.interval_scratch);
        let result = self.advance_frame_into(dt_secs, &mut intervals);
        self.interval_scratch = intervals;
        result
    }

    /// Advances only clockless wall-clock UI view motion (`EdgeAutoPan`, `ViewportAnimator`,
    /// `PlayheadFollowMode`) on pane `id` without stepping playback clocks, observing any
    /// preview lease updates and synchronizing linked peer panes atomically.
    pub fn advance_view(
        &mut self,
        id: SessionId,
        dt_secs: f64,
    ) -> PlanResult<crate::interaction::InputOutcome> {
        if !dt_secs.is_finite() || dt_secs < 0.0 {
            return Err(CoreError::NonFiniteOrOutOfDomain("advance_view dt_secs").into());
        }
        self.reconcile_external_doc_edit()?;
        let (doc, pane) = self.prepare_input(id)?;
        let result = pane.session_mut().advance_view(doc, dt_secs);
        self.observe_preview();
        let out = result?;
        self.mirror_shared_playback(id);
        if let Some(interval) = out.playback_interval
            && let Some(pane) = self.panes.get_mut(&id)
        {
            pane.last_interval = Some(interval);
        }
        if out.changes.viewport_changed
            || out.changes.selection_changed
            || out.changes.visibility_changed
            || out.changes.playhead_changed
            || out.playback_interval.is_some()
        {
            self.sync_links(id)?;
        }
        Ok(out)
    }
    fn step_clocks(
        &mut self,
        dt_secs: f64,
        mut emit: impl FnMut(PanePlaybackInterval),
    ) -> Result<EvalInterval> {
        let rate = self.doc.timebase().ticks_per_second;
        let shared = self.playback.step_seconds(dt_secs, rate)?;
        for group in self.clocks.values_mut() {
            group.interval = group.playback.step_seconds(dt_secs, rate)?;
        }
        let mut result = shared;
        for (&session_id, pane) in &mut self.panes {
            pane.follow_clock(&self.playback, &self.clocks);
            let playback = pane.session.playback_mut();
            let interval = match pane.clock {
                ClockBinding::Shared => shared,
                ClockBinding::Group(id) => self.clocks[&id].interval,
                ClockBinding::Independent => playback.step_seconds(dt_secs, rate)?,
                ClockBinding::External => {
                    pane.last_interval = None;
                    continue;
                }
            };
            if result.delta == TickReal::ZERO && interval.delta != TickReal::ZERO {
                result = interval;
            }
            pane.link_state.observe_clock(playback.playhead());
            pane.last_interval = Some(interval);
            emit(PanePlaybackInterval {
                session_id,
                interval,
            });
        }
        Ok(result)
    }
    pub fn playhead_seek_revision(&self, id: SessionId) -> Result<u64> {
        Ok(self.transport_revisions(id)?.seek)
    }
    pub fn transport_revisions(&self, id: SessionId) -> Result<TransportRevisions> {
        Ok(self
            .pane(id)
            .ok_or(MISSING_PANE)?
            .session
            .transport_revisions())
    }
    pub fn last_seek_cause(&self, id: SessionId) -> Result<Option<SeekCause>> {
        Ok(self.pane(id).ok_or(MISSING_PANE)?.session.last_seek_cause())
    }
    pub fn work_range(&self, id: SessionId) -> Result<Option<TickRange>> {
        Ok(self.pane(id).ok_or(MISSING_PANE)?.session.work_range())
    }
    pub fn set_work_range(&mut self, id: SessionId, range: Option<TickRange>) -> Result<()> {
        self.pane_mut(id)
            .ok_or(MISSING_PANE)?
            .session
            .set_work_range(range);
        Ok(())
    }
    pub fn time_bounds(&self, id: SessionId, scope: BoundsScope) -> Result<Option<TimeBounds>> {
        self.pane(id)
            .ok_or(MISSING_PANE)?
            .session
            .time_bounds(&self.doc, scope)
    }

    /// Snapshot of the authoritative playback clock bound to `id` (`Shared`, `Group`,
    /// `Independent`, or `External`).
    pub fn pane_playback(&self, id: SessionId) -> Result<PlaybackController> {
        let pane = self.pane(id).ok_or(MISSING_PANE)?;
        Ok(pane
            .clock_source(&self.playback, &self.clocks)
            .copied()
            .unwrap_or(*pane.session.playback()))
    }

    /// Seeks the clock bound to `id`, respecting `EditCapabilities::TRANSPORT` and
    /// propagating to clock peers and `PLAYHEAD`-linked panes.
    pub fn seek(&mut self, id: SessionId, target: TickReal) -> Result<EvalInterval> {
        self.seek_with_cause(id, target, SeekCause::Programmatic)
    }

    /// Seeks the clock bound to `id` with an explicit [`SeekCause`].
    pub fn seek_with_cause(
        &mut self,
        id: SessionId,
        target: TickReal,
        cause: SeekCause,
    ) -> Result<EvalInterval> {
        let mut interval = EvalInterval {
            start: self.pane_playback(id)?.playhead(),
            ..Default::default()
        };
        self.transport(id, |session| {
            interval = session.playback_mut().seek_with_cause(target, cause);
        })?;
        Ok(interval)
    }

    /// Starts playback on the clock bound to `id`.
    pub fn play(&mut self, id: SessionId) -> Result<()> {
        self.transport(id, |session| {
            session.playback_mut().play();
            session.resume_follow();
        })
    }

    /// Pauses playback on the clock bound to `id`.
    pub fn pause(&mut self, id: SessionId) -> Result<()> {
        self.transport(id, |session| session.playback_mut().pause())
    }

    /// Toggles playback on the clock bound to `id`.
    pub fn toggle_playback(&mut self, id: SessionId) -> Result<()> {
        self.transport(id, |session| {
            session.playback_mut().toggle();
            if session.playback().state() == PlayState::Playing {
                session.resume_follow();
            }
        })
    }

    /// Sets the playback speed multiplier on the clock bound to `id`.
    pub fn set_speed(&mut self, id: SessionId, speed: f64) -> Result<()> {
        self.transport(id, |session| session.playback_mut().set_speed(speed))
    }

    /// Enables or disables looping on the clock bound to `id`, remembering the last range.
    pub fn set_loop_enabled(&mut self, id: SessionId, enabled: bool) -> Result<()> {
        self.transport(id, |session| session.set_loop_enabled(enabled))
    }

    /// Sets or clears the loop range on the clock bound to `id`.
    pub fn set_loop_range(&mut self, id: SessionId, range: Option<TickRange>) -> Result<()> {
        self.transport(id, |session| session.set_loop_range(range))
    }

    /// Steps the clock bound to `id` by `delta_frames` using the document timebase.
    pub fn step_frame(&mut self, id: SessionId, delta_frames: i64) -> Result<EvalInterval> {
        let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
        pane.follow_clock(&self.playback, &self.clocks);
        if !pane
            .session
            .edit_capabilities()
            .contains(crate::EditCapabilities::TRANSPORT)
        {
            return Ok(EvalInterval {
                start: pane.session.playback().playhead(),
                ..Default::default()
            });
        }
        let interval = pane
            .session
            .playback_mut()
            .step_frame(self.doc.timebase(), delta_frames)?;
        self.mirror_shared_playback(id);
        self.sync_fields(id, crate::PaneLinkPolicy::PLAYHEAD)?;
        Ok(interval)
    }
}
