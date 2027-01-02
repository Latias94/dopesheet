#[cfg(feature = "nle")]
use super::{super::geometry::round_tick, ClipAction, SnapGuide};
use super::{
    CommitKind, CursorHint, CurveAction, EPHEMERAL_KEY, Geometry, Gesture, HitTarget, InputOutcome,
    InteractionProfile, LeaseEvent, Modifiers, PendingAction, PendingKind, PlanResult, Point,
    ReadView, Result, SelectionIntent, SelectionSet, SnapConfig, SnapContext, SnapExclusions,
    SnapScope, TickReal, TimelineDoc, TimelineSession, TrackVisibility, finish_breakdown, hint,
    in_pane, peer_preview, rounded_delta, vec, world_drag_x,
};

impl TimelineSession {
    pub(super) fn pointer_move(
        &mut self,
        doc: &mut TimelineDoc,
        pointer: Point,
        modifiers: Modifiers,
        outcome: &mut InputOutcome,
    ) -> PlanResult<()> {
        if self.gesture.is_frozen() {
            // Frozen awaiting host commit approval: never mutate the staged preview lease.
            self.last_pointer = Some(pointer);
            self.last_modifiers = modifiers;
            return Ok(());
        }
        let prior = self.last_pointer;
        if matches!(self.gesture.as_ref(), Some(Gesture::Pending(_)))
            && !self.move_pending(doc, pointer, outcome)?
        {
            self.last_pointer = Some(pointer);
            self.last_modifiers = modifiers;
            return Ok(());
        }
        self.try_refresh_rows(doc)?;
        match self.gesture.as_ref() {
            Some(
                Gesture::Breakdown { .. }
                | Gesture::CurveSculpt { .. }
                | Gesture::TimeExtend(_)
                | Gesture::Pending(_),
            ) => {
                self.last_pointer = Some(pointer);
                self.last_modifiers = modifiers;
                return Ok(());
            }
            Some(Gesture::Pan) => {
                if let Some(prior) = prior {
                    self.viewport_animator.interrupt();
                    self.suspend_follow_if_playing();
                    self.viewport.pan_x(prior.0 - pointer.0)?;
                    self.pan_vertical(doc, pointer.1, prior.1 - pointer.1)?;
                }
            }
            None => {
                self.last_pointer = Some(pointer);
                self.last_modifiers = modifiers;
                self.update_hover(doc, pointer, outcome);
                return Ok(());
            }
            _ => {
                let drag_dir = if let Some(previous) = prior {
                    let dir = pointer.0.total_cmp(&previous.0);
                    if dir != core::cmp::Ordering::Equal {
                        self.last_drag_direction = dir;
                    }
                    self.last_drag_direction
                } else {
                    self.last_drag_direction
                };
                self.apply_drag_sample(doc, pointer, modifiers, drag_dir, outcome)?;
            }
        }
        self.last_pointer = Some(pointer);
        self.last_modifiers = modifiers;
        outcome.consumed = true;
        outcome.needs_redraw = true;
        outcome.cursor = self
            .gesture
            .as_ref()
            .map_or(CursorHint::Default, Gesture::cursor);
        self.cursor = outcome.cursor;
        self.hover_time = None;
        Ok(())
    }

    pub(super) fn apply_drag_sample(
        &mut self,
        doc: &mut TimelineDoc,
        pointer: Point,
        modifiers: Modifiers,
        drag_direction: core::cmp::Ordering,
        outcome: &mut InputOutcome,
    ) -> PlanResult<()> {
        let mut profile = self.profile;
        profile.snap_policy.drag_direction = drag_direction;
        let config = profile.drag_config(self.snap_config, modifiers);
        match self.gesture.as_ref() {
            Some(Gesture::Scrub) => {
                outcome.playback_interval = Some(self.scrub(doc, pointer, profile, config)?);
            }
            Some(Gesture::Marquee(_)) => self.move_marquee(doc, pointer),
            Some(Gesture::Curve(_)) => {
                self.move_curve(doc, pointer, modifiers, profile, config, outcome)?;
            }
            Some(Gesture::DuplicateKeys(_)) => {
                self.move_duplicate_keys(doc, pointer, modifiers, profile, config)?;
            }
            Some(Gesture::Marker(_)) => {
                self.move_marker(doc, pointer, modifiers, profile, config, outcome)?;
            }
            Some(Gesture::ClipFade(_)) => {
                self.move_clip_fade(doc, pointer, modifiers, profile, config, outcome)?;
            }
            Some(Gesture::LoopRange(_)) => {
                self.move_loop_range(doc, pointer, modifiers, profile, config)?;
            }
            Some(Gesture::WorkRange(_)) => {
                self.move_work_range(doc, pointer, modifiers, profile, config)?;
            }
            #[cfg(feature = "nle")]
            Some(Gesture::Clip { .. }) => {
                self.move_clip(doc, pointer, modifiers, profile, config, outcome)?;
            }
            _ => return Ok(()),
        }
        self.last_drag_viewport = Some(self.viewport);
        Ok(())
    }

    fn pending_valid(&self, doc: &TimelineDoc, pending: &super::PendingDrag) -> bool {
        let keys_valid = match &pending.kind {
            PendingKind::Curve { keys, .. } | PendingKind::DuplicateKeys { keys, .. } => {
                keys.iter().all(|&(track, key)| {
                    crate::interaction::geometry::key_tick(doc, track, key, ReadView::Committed)
                        .is_some()
                })
            }
            PendingKind::Marker { marker, .. } => doc.marker(*marker).is_some(),
            PendingKind::ClipFade { clip, .. } => doc.clip(*clip).is_some(),
            PendingKind::LoopRange {
                begin_range,
                begin_loop_rev,
                ..
            } => {
                self.loop_selection() == Some(*begin_range)
                    && self.playback.revisions().loop_range == *begin_loop_rev
            }
            PendingKind::WorkRange { begin_range, .. } => self.work_range == Some(*begin_range),
            #[cfg(feature = "nle")]
            PendingKind::Clip { clip, .. } => doc.clip(*clip).is_some(),
            PendingKind::Marquee { .. } => true,
        };
        pending.stamp == doc.publication_stamp()
            && pending.view == self.read_view()
            && pending.preview == peer_preview(doc)
            && pending.selection == self.selection.version
            && pending.capabilities == self.capabilities
            && keys_valid
    }

    pub(super) fn select_key_column(&mut self, doc: &TimelineDoc, column_tick: super::Tick) {
        let geometry = self.geometry(doc);
        let read_only = self.edit_policy() == super::EditPolicy::ReadOnly;
        let picked: alloc::vec::Vec<_> = geometry
            .rows()
            .filter(|&(track, _)| read_only || super::editable(doc, track))
            .flat_map(|(track, entry)| {
                geometry
                    .keys(track, entry)
                    .within(column_tick, column_tick)
                    .filter(|k| k.id != EPHEMERAL_KEY)
                    .map(move |k| (track, k.id))
            })
            .collect();
        if !picked.is_empty() {
            self.selection.update(|set| {
                let changed = set.keys != picked
                    || !set.tracks.is_empty()
                    || !set.clips.is_empty()
                    || !set.markers.is_empty();
                if changed {
                    set.clear();
                    set.keys = picked;
                }
                changed
            });
        }
    }

    // Crossing the threshold activates the drag and processes this same pointer sample.
    #[inline(never)]
    fn move_pending(
        &mut self,
        doc: &mut TimelineDoc,
        pointer: Point,
        outcome: &mut InputOutcome,
    ) -> PlanResult<bool> {
        if let Some(Gesture::Pending(pending)) = self.gesture.as_ref() {
            if !self.pending_valid(doc, pending) {
                self.cancel_if_active(doc)?;
                return Ok(false);
            }
            let threshold = self.profile.drag_threshold_px;
            let dist = libm::hypotf(pointer.0 - pending.origin.0, pointer.1 - pending.origin.1);
            let wait_for_move = dist < threshold
                || (threshold == 0.0
                    && matches!(pending.kind, PendingKind::DuplicateKeys { .. })
                    && dist == 0.0);
            if wait_for_move {
                outcome.consumed = true;
                outcome.cursor = self
                    .gesture
                    .as_ref()
                    .map_or(CursorHint::Grab, Gesture::cursor);
                return Ok(false);
            }
            let capture = self.captured_button();
            let Some(Gesture::Pending(mut pending)) = self.gesture.take() else {
                unreachable!()
            };
            let saved_selection = pending.saved_selection.take();
            let origin = pending.origin;
            let origin_tick = pending.origin_tick;
            let begin_viewport = pending.begin_viewport;
            let fail = |session: &mut Self, err: crate::nle::PlanError| {
                if let Some((old, version)) = saved_selection {
                    session.selection.value = old;
                    session.selection.version = version;
                }
                session.end_gesture(capture);
                Err(err)
            };
            match pending.kind {
                PendingKind::Curve { .. } => match self.activate_curve_drag(doc, pending) {
                    Ok(lease) => outcome.lease_event = Some(LeaseEvent::Begun(lease)),
                    Err(error) => return fail(self, error.into()),
                },
                PendingKind::DuplicateKeys {
                    focus,
                    anchor,
                    value,
                    keys,
                    ..
                } => {
                    self.activate_duplicate_drag(
                        doc,
                        origin,
                        origin_tick,
                        begin_viewport,
                        focus,
                        anchor,
                        value,
                        keys,
                    );
                }
                PendingKind::Marker {
                    track,
                    marker,
                    edge,
                } => match self.activate_marker_drag(
                    doc,
                    track,
                    marker,
                    edge,
                    origin,
                    origin_tick,
                    begin_viewport,
                ) {
                    Ok(lease) => outcome.lease_event = Some(LeaseEvent::Begun(lease)),
                    Err(error) => return fail(self, error.into()),
                },
                #[cfg(feature = "nle")]
                PendingKind::Clip {
                    track,
                    clip,
                    edge,
                    modifiers,
                    tool_mode,
                    ..
                } => {
                    if let Err(error) = self.begin_clip_drag(
                        doc,
                        track,
                        clip,
                        edge,
                        origin,
                        origin_tick,
                        begin_viewport,
                        modifiers,
                        tool_mode,
                    ) {
                        return fail(self, error);
                    }
                    if let Some(lease) = self.gesture.as_ref().and_then(Gesture::lease) {
                        outcome.lease_event = Some(LeaseEvent::Begun(lease));
                    }
                }
                PendingKind::Marquee { row, intent } => {
                    self.activate_marquee(
                        doc,
                        origin,
                        origin_tick,
                        begin_viewport.scroll_y_px,
                        row,
                        intent,
                    );
                }
                PendingKind::ClipFade { track, clip, side } => {
                    match self.activate_clip_fade_drag(
                        doc,
                        track,
                        clip,
                        side,
                        origin,
                        origin_tick,
                        begin_viewport,
                    ) {
                        Ok(lease) => outcome.lease_event = lease.map(LeaseEvent::Begun),
                        Err(error) => return fail(self, error.into()),
                    }
                }
                PendingKind::LoopRange {
                    edge,
                    begin_range,
                    begin_loop_rev,
                } => {
                    self.activate_loop_range_drag(
                        edge,
                        begin_range,
                        begin_loop_rev,
                        origin,
                        origin_tick,
                        begin_viewport,
                    );
                }
                PendingKind::WorkRange { edge, begin_range } => {
                    self.activate_work_range_drag(
                        edge,
                        begin_range,
                        origin,
                        origin_tick,
                        begin_viewport,
                    );
                }
            }
        }
        Ok(true)
    }

    #[inline(never)]
    fn move_marquee(&mut self, doc: &TimelineDoc, pointer: Point) {
        let view = self.read_view();
        let threshold = self.profile.drag_threshold_px;
        let Some(Gesture::Marquee(marquee)) = self.gesture.as_mut_active() else {
            unreachable!("dispatched marquee gesture")
        };

        let geometry = Geometry::new(
            doc,
            &self.viewport,
            view,
            TrackVisibility {
                cache: Some(&self.rows),
                ..TrackVisibility::default()
            }
            .with_curve_isolation(&self.pinned_curves, self.curve_isolation),
        )
        .with_pinned_rows(&self.pinned_rows, Some(&self.sticky_rows));
        self.selection.update(|set| {
            let (rect, changed) = marquee.update(geometry, set, pointer, threshold);
            self.selection_rect = Some(rect);
            changed
        });
    }

    #[inline(never)]
    fn move_duplicate_keys(
        &mut self,
        doc: &TimelineDoc,
        pointer: Point,
        modifiers: Modifiers,
        profile: InteractionProfile,
        config: SnapConfig,
    ) -> Result<()> {
        let Some(Gesture::DuplicateKeys(drag)) = self.gesture.as_mut_active() else {
            unreachable!("dispatched duplicate keys gesture")
        };
        self.guide = None;
        self.value_guide = None;
        self.guide = drag.update(
            doc,
            &self.viewport,
            pointer,
            &mut self.snap,
            &config,
            self.playback.playhead(),
            profile,
            &self.snap_overrides,
            modifiers,
            &self.rows.borrow().query(
                &self.viewport,
                self.viewport
                    .pane_y_ranges()
                    .graph
                    .is_some_and(|pane| in_pane(drag.origin.1, pane)),
            ),
        )?;
        self.value_guide = self
            .snap
            .active_value_snap()
            .map(|value| crate::view::ValueSnapGuide {
                track_id: Some(drag.focus),
                value,
                kind: crate::view::ValueSnapKind::Grid,
            });
        Ok(())
    }

    #[inline(never)]
    fn move_curve(
        &mut self,
        doc: &mut TimelineDoc,
        pointer: Point,
        modifiers: Modifiers,
        profile: InteractionProfile,
        config: SnapConfig,
        outcome: &mut InputOutcome,
    ) -> Result<()> {
        let Some(Gesture::Curve(drag)) = self.gesture.as_mut_active() else {
            unreachable!("dispatched curve gesture")
        };

        self.guide = None;
        self.value_guide = None;
        self.guide = drag.update(
            doc,
            &self.viewport,
            pointer,
            &mut self.snap,
            &config,
            self.playback.playhead(),
            profile,
            &self.snap_overrides,
            modifiers,
            &self.rows.borrow().query(
                &self.viewport,
                self.viewport
                    .pane_y_ranges()
                    .graph
                    .is_some_and(|pane| in_pane(drag.origin.1, pane)),
            ),
        )?;
        self.value_guide = self
            .snap
            .active_value_snap()
            .map(|value| crate::view::ValueSnapGuide {
                track_id: Some(drag.focus),
                value,
                kind: crate::view::ValueSnapKind::Grid,
            });
        outcome
            .lease_event
            .get_or_insert(LeaseEvent::Updated(drag.lease));
        Ok(())
    }

    #[inline(never)]
    fn move_marker(
        &mut self,
        doc: &mut TimelineDoc,
        pointer: Point,
        modifiers: Modifiers,
        profile: InteractionProfile,
        config: SnapConfig,
        outcome: &mut InputOutcome,
    ) -> Result<()> {
        let Some(Gesture::Marker(drag)) = self.gesture.as_mut_active() else {
            unreachable!("dispatched marker gesture")
        };

        let drag_x = world_drag_x(
            &drag.begin_viewport,
            &self.viewport,
            drag.origin.0,
            drag.origin_tick,
            pointer.0,
            profile.drag_scale(modifiers),
        )?;
        let anchor = TickReal::from_tick(drag.anchor);
        let candidate = drag_x.shift(anchor);
        let delta = if drag_x.is_zero() {
            self.snap.release_time();
            self.guide = None;
            0
        } else {
            let result = self.snap.snap_time_with_policy_and_filter(
                &config,
                candidate,
                SnapContext {
                    doc,
                    viewport: &self.viewport,
                    read_view: ReadView::Committed,
                    playhead: self.playback.playhead(),
                    exclusions: SnapExclusions {
                        markers: &drag.markers,
                        ..Default::default()
                    },
                },
                &profile.policy(&config, &self.snap_overrides),
                SnapScope {
                    tracks: profile.snap_scope.into(),
                    ..Default::default()
                },
                Some(&self.rows.borrow().query(&self.viewport, false)),
                |target| drag.feasible(target.tick.diff_i128(drag.anchor)),
            );
            self.guide = result.guide;
            if result.guide.is_some() {
                result.tick.diff_i128(drag.anchor)
            } else {
                rounded_delta(candidate, anchor)
            }
        };
        drag.update(doc, delta)?;
        outcome.lease_event = Some(LeaseEvent::Updated(drag.lease));
        Ok(())
    }

    #[inline(never)]
    fn move_clip_fade(
        &mut self,
        doc: &mut TimelineDoc,
        pointer: Point,
        modifiers: Modifiers,
        profile: InteractionProfile,
        config: SnapConfig,
        outcome: &mut InputOutcome,
    ) -> Result<()> {
        let Some(Gesture::ClipFade(drag)) = self.gesture.as_mut_active() else {
            unreachable!("dispatched clip fade gesture")
        };
        let drag_x = world_drag_x(
            &drag.begin_viewport,
            &self.viewport,
            drag.origin.0,
            drag.origin_tick,
            pointer.0,
            profile.drag_scale(modifiers),
        )?;
        let clip_range = drag.begin_clip.range()?;
        let clip_start = i128::from(drag.begin_clip.start.0);
        let clip_dur = i128::from(drag.begin_clip.duration.0);
        let incoming = drag.side == crate::nle::FadeSide::Incoming;
        // Treat completely off-clip envelopes (non-intersecting with [clip_start, clip_end)) as absent.
        let orig_visible = match drag.side {
            crate::nle::FadeSide::Incoming => drag.begin_clip.fades.incoming.filter(|&f| {
                crate::view::summary::visible_clip_fade_bounds(clip_range, f, true).is_some()
            }),
            crate::nle::FadeSide::Outgoing => drag.begin_clip.fades.outgoing.filter(|&f| {
                crate::view::summary::visible_clip_fade_bounds(clip_range, f, false).is_some()
            }),
        };
        let (begin_handle_local, min_local, max_local): (i128, i128, i128) = if incoming {
            let start_local = orig_visible.map_or(0_i128, |f| i128::from(f.start.0));
            let begin = orig_visible.map_or(0_i128, |f| start_local + i128::from(f.duration.0));
            let min_l = start_local.max(0);
            let max_l = (start_local + i128::from(i64::MAX)).min(clip_dur);
            (begin.clamp(min_l, max_l), min_l, max_l)
        } else {
            let orig_end = orig_visible.map_or(clip_dur, |f| {
                i128::from(f.start.0) + i128::from(f.duration.0)
            });
            let begin = orig_visible.map_or(clip_dur, |f| i128::from(f.start.0));
            let min_l = (orig_end - i128::from(i64::MAX)).max(0);
            let max_l = orig_end.min(clip_dur);
            (begin.clamp(min_l, max_l), min_l, max_l)
        };
        let anchor_tick = crate::Tick(
            (clip_start + begin_handle_local).clamp(i128::from(i64::MIN), i128::from(i64::MAX))
                as i64,
        );
        let anchor = TickReal::from_tick(anchor_tick);
        let candidate = drag_x.shift(anchor);
        let (delta, snapped) = if drag_x.is_zero() {
            self.snap.release_time();
            self.guide = None;
            (0_i128, false)
        } else {
            let result = self.snap.snap_time_with_policy_and_filter(
                &config,
                candidate,
                SnapContext {
                    doc,
                    viewport: &self.viewport,
                    read_view: ReadView::Committed,
                    playhead: self.playback.playhead(),
                    exclusions: SnapExclusions::default(),
                },
                &profile.policy(&config, &self.snap_overrides),
                SnapScope {
                    tracks: profile.snap_scope.into(),
                    ..Default::default()
                },
                Some(&self.rows.borrow().query(&self.viewport, false)),
                |target| {
                    let local = i128::from(target.tick.0) - clip_start;
                    local >= min_local && local <= max_local
                },
            );
            self.guide = result.guide;
            if result.guide.is_some() {
                (result.tick.diff_i128(anchor_tick), true)
            } else {
                (rounded_delta(candidate, anchor), false)
            }
        };
        let unclamped = begin_handle_local + delta;
        let new_handle_local = unclamped.clamp(min_local, max_local);
        if snapped && new_handle_local != unclamped {
            self.snap.release_time();
            self.guide = None;
        }
        let mut next_clip = drag.begin_clip.clone();
        if incoming {
            if new_handle_local <= min_local {
                next_clip.set_fade_duration(true, crate::Tick::ZERO)?;
            } else if let Some(orig) = orig_visible {
                let start_local = i128::from(orig.start.0);
                let dur_tick = crate::Tick(
                    i64::try_from((new_handle_local - start_local).max(1))
                        .map_err(|_| crate::CoreError::ArithmeticOverflow)?,
                );
                // Reuses Clip::set_fade_duration so pre-trimmed start < 0 phase & curve are preserved.
                next_clip.set_fade_duration(true, dur_tick)?;
            } else {
                let dur_tick = crate::Tick(
                    i64::try_from(new_handle_local.max(1))
                        .map_err(|_| crate::CoreError::ArithmeticOverflow)?,
                );
                next_clip.fades.incoming = None;
                next_clip.set_fade_duration(true, dur_tick)?;
            }
        } else if new_handle_local >= max_local {
            next_clip.set_fade_duration(false, crate::Tick::ZERO)?;
        } else if let Some(orig) = orig_visible {
            let orig_end = i128::from(orig.start.0) + i128::from(orig.duration.0);
            let new_start = crate::Tick(
                i64::try_from(new_handle_local)
                    .map_err(|_| crate::CoreError::ArithmeticOverflow)?,
            );
            let new_dur = crate::Tick(
                i64::try_from((orig_end - new_handle_local).max(1))
                    .map_err(|_| crate::CoreError::ArithmeticOverflow)?,
            );
            let fade = crate::FadeEnvelope {
                start: new_start,
                duration: new_dur,
                curve: orig.curve,
            };
            fade.validate()?;
            next_clip.fades.outgoing = Some(fade);
        } else {
            let dur_tick = crate::Tick(
                i64::try_from((clip_dur - new_handle_local).max(1))
                    .map_err(|_| crate::CoreError::ArithmeticOverflow)?,
            );
            next_clip.fades.outgoing = None;
            next_clip.set_fade_duration(false, dur_tick)?;
        }
        // Optional 2D vertical drag adjusts exponential curve tension once past 6px deadzone.
        let dy = f64::from(drag.origin.1 - pointer.1);
        if dy.abs() >= 6.0 {
            let slot = if incoming {
                &mut next_clip.fades.incoming
            } else {
                &mut next_clip.fades.outgoing
            };
            if let Some(fade) = slot {
                let exponent = libm::exp((dy / 40.0).clamp(-1.8, 1.8));
                fade.curve = crate::FadeCurve::Exponential { exponent };
            }
        }
        let next_fades = next_clip.fades;
        if next_fades != drag.current_fades {
            #[cfg(feature = "nle")]
            if let Some(lease) = drag.lease {
                let track = drag.track;
                doc.update_clip_preview_lease(lease, &[(track, next_clip)], &[])?;
                outcome.lease_event = Some(LeaseEvent::Updated(lease));
            }
            #[cfg(not(feature = "nle"))]
            let _ = (&doc, &outcome);
            drag.current_fades = next_fades;
            drag.changed = drag.current_fades != drag.begin_clip.fades;
        }
        Ok(())
    }

    #[inline(never)]
    fn move_loop_range(
        &mut self,
        doc: &TimelineDoc,
        pointer: Point,
        modifiers: Modifiers,
        profile: InteractionProfile,
        config: SnapConfig,
    ) -> Result<()> {
        let Some(Gesture::LoopRange(drag)) = self.gesture.as_mut_active() else {
            unreachable!("dispatched loop range gesture")
        };
        if self.playback.revisions().loop_range != drag.begin_loop_rev {
            self.end_gesture(Some(super::PointerButton::Primary));
            return Ok(());
        }
        let edge = drag.edge;
        let begin_range = drag.begin_range;
        let origin = drag.origin;
        let origin_tick = drag.origin_tick;
        let begin_viewport = drag.begin_viewport;
        let next_range = self.compute_range_drag_update(
            doc,
            edge,
            begin_range,
            origin,
            origin_tick,
            begin_viewport,
            pointer,
            modifiers,
            profile,
            config,
        )?;
        if let Some(next_range) = next_range
            && let Some(Gesture::LoopRange(drag)) = self.gesture.as_mut_active()
        {
            drag.current_range = next_range;
            drag.changed = next_range != drag.begin_range;
        }
        Ok(())
    }

    #[inline(never)]
    fn move_work_range(
        &mut self,
        doc: &TimelineDoc,
        pointer: Point,
        modifiers: Modifiers,
        profile: InteractionProfile,
        config: SnapConfig,
    ) -> Result<()> {
        let Some(Gesture::WorkRange(drag)) = self.gesture.as_mut_active() else {
            unreachable!("dispatched work range gesture")
        };
        if self.work_range != Some(drag.begin_range) {
            self.end_gesture(Some(super::PointerButton::Primary));
            return Ok(());
        }
        let edge = drag.edge;
        let begin_range = drag.begin_range;
        let origin = drag.origin;
        let origin_tick = drag.origin_tick;
        let begin_viewport = drag.begin_viewport;
        let next_range = self.compute_range_drag_update(
            doc,
            edge,
            begin_range,
            origin,
            origin_tick,
            begin_viewport,
            pointer,
            modifiers,
            profile,
            config,
        )?;
        if let Some(next_range) = next_range
            && let Some(Gesture::WorkRange(drag)) = self.gesture.as_mut_active()
        {
            drag.current_range = next_range;
            drag.changed = next_range != drag.begin_range;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_range_drag_update(
        &mut self,
        doc: &TimelineDoc,
        edge: Option<super::LoopEdge>,
        begin_range: crate::TickRange,
        origin: Point,
        origin_tick: TickReal,
        begin_viewport: crate::view::Viewport2D,
        pointer: Point,
        modifiers: Modifiers,
        profile: InteractionProfile,
        config: SnapConfig,
    ) -> Result<Option<crate::TickRange>> {
        let drag_x = world_drag_x(
            &begin_viewport,
            &self.viewport,
            origin.0,
            origin_tick,
            pointer.0,
            profile.drag_scale(modifiers),
        )?;
        let orig_start = i128::from(begin_range.start().0);
        let orig_end = i128::from(begin_range.end().0);
        let orig_dur = i128::from(begin_range.duration().0);
        let (anchor_tick, min_target, max_target) = match edge {
            None => (
                begin_range.start(),
                i128::from(i64::MIN),
                i128::from(i64::MAX) - orig_dur,
            ),
            Some(super::LoopEdge::Start) => (
                begin_range.start(),
                (orig_end - i128::from(i64::MAX)).max(i128::from(i64::MIN)),
                orig_end - 1,
            ),
            Some(super::LoopEdge::End) => (
                begin_range.end(),
                orig_start + 1,
                (orig_start + i128::from(i64::MAX)).min(i128::from(i64::MAX)),
            ),
        };
        let anchor = TickReal::from_tick(anchor_tick);
        let candidate = drag_x.shift(anchor);
        let (delta, snapped) = if drag_x.is_zero() {
            self.snap.release_time();
            self.guide = None;
            (0_i128, false)
        } else {
            let result = self.snap.snap_time_with_policy_and_filter(
                &config,
                candidate,
                SnapContext {
                    doc,
                    viewport: &self.viewport,
                    read_view: ReadView::Committed,
                    playhead: self.playback.playhead(),
                    exclusions: SnapExclusions::default(),
                },
                &profile.policy(&config, &self.snap_overrides),
                SnapScope {
                    tracks: profile.snap_scope.into(),
                    ..Default::default()
                },
                Some(&self.rows.borrow().query(&self.viewport, false)),
                |target| {
                    let t = i128::from(target.tick.0);
                    t >= min_target && t <= max_target
                },
            );
            self.guide = result.guide;
            if result.guide.is_some() {
                (result.tick.diff_i128(anchor_tick), true)
            } else {
                (rounded_delta(candidate, anchor), false)
            }
        };
        let raw_target = i128::from(anchor_tick.0) + delta;
        let clamped_target = raw_target.clamp(min_target, max_target);
        if snapped && clamped_target != raw_target {
            self.snap.release_time();
            self.guide = None;
        }
        let (new_start, new_end) = match edge {
            None => (clamped_target, clamped_target + orig_dur),
            Some(super::LoopEdge::Start) => (clamped_target, orig_end),
            Some(super::LoopEdge::End) => (orig_start, clamped_target),
        };
        if let (Ok(s), Ok(d)) = (i64::try_from(new_start), i64::try_from(new_end - new_start))
            && let Ok(next_range) = crate::TickRange::try_new(crate::Tick(s), crate::Tick(d))
        {
            return Ok(Some(next_range));
        }
        Ok(None)
    }

    #[cfg(feature = "nle")]
    #[inline(never)]
    fn move_clip(
        &mut self,
        doc: &mut TimelineDoc,
        pointer: Point,
        modifiers: Modifiers,
        profile: InteractionProfile,
        config: SnapConfig,
        outcome: &mut InputOutcome,
    ) -> Result<()> {
        let Some(Gesture::Clip {
            drag,
            origin,
            origin_tick,
            begin_viewport,
            ..
        }) = self.gesture.as_mut_active()
        else {
            unreachable!("dispatched clip gesture")
        };

        let drag_x = world_drag_x(
            begin_viewport,
            &self.viewport,
            origin.0,
            *origin_tick,
            pointer.0,
            profile.drag_scale(modifiers),
        )?;
        let is_slip = matches!(drag.action, ClipAction::Slip(_));
        let rows = self.rows.borrow();
        let visibility = rows.query(&self.viewport, false);
        let policy = profile.policy(&config, &self.snap_overrides);
        let source = |anchor: crate::Tick| (anchor, drag_x.shift(anchor.into()));
        let mut anchors = [source(drag.anchor); 2];
        let count = if is_slip || drag_x.is_zero() {
            0
        } else if let Some(second) = drag.second_anchor {
            anchors[1] = source(second);
            2
        } else {
            1
        };
        let best = self
            .snap
            .snap_sources(
                &config,
                &anchors[..count],
                SnapContext {
                    doc,
                    viewport: &self.viewport,
                    read_view: ReadView::Committed,
                    playhead: self.playback.playhead(),
                    exclusions: drag.exclusions(),
                },
                &policy,
                SnapScope {
                    tracks: profile.snap_scope.into(),
                    ..Default::default()
                },
                Some(&visibility),
                Some(drag.feasibility.contiguous_delta_range),
                &mut |anchor, target| drag.feasible(target.tick.diff_i128(anchor)),
            )
            .map(|(anchor, target)| {
                let tick = round_tick(target.time);
                (
                    SnapGuide {
                        tick,
                        kind: target.kind,
                        target: Some(target),
                    },
                    tick.diff_i128(anchor),
                )
            });
        let anchor = TickReal::from_tick(drag.anchor);
        let guide = best.map(|(guide, _)| guide);
        let previous_delta = drag.delta;
        let raw_delta = rounded_delta(drag_x.shift(anchor), anchor);
        let effective_raw = if is_slip && profile.slip_invert_direction {
            raw_delta.saturating_neg()
        } else {
            raw_delta
        };
        let used = drag.update(effective_raw, best.map(|(_, delta)| delta))?;
        if let Some(lease) = drag.lease
            && drag.delta != previous_delta
        {
            if let Err(error) = drag.publish_reflow(doc, lease) {
                drag.update(i128::from(previous_delta), None)?;
                return Err(error);
            }
            outcome.lease_event = Some(LeaseEvent::Updated(lease));
        }
        self.clip_media_bounds = drag.media_bounds(doc);
        self.guide = if used {
            guide
        } else {
            self.snap.release_time();
            None
        };
        Ok(())
    }

    #[inline(never)]
    pub(super) fn update_hover(
        &mut self,
        doc: &TimelineDoc,
        pointer: Point,
        outcome: &mut InputOutcome,
    ) {
        use crate::interaction::{ClipEdge, HandleSide, HoverTarget as Hover};
        use crate::view::TangentSide;
        if !self.contains(pointer) {
            let changed = self.hovered.is_some()
                || self.hover_time.is_some()
                || self.razor_preview.is_some()
                || self.cursor != CursorHint::Default;
            outcome.cursor = CursorHint::Default;
            outcome.needs_redraw |= changed;
            self.hovered = None;
            self.hover_time = None;
            self.razor_preview = None;
            self.cursor = CursorHint::Default;
            return;
        }
        let hit = self.hit_test(doc, pointer);
        let hovered = match hit {
            HitTarget::Key {
                track: track_id,
                keys,
            } if keys.primary != EPHEMERAL_KEY => Some(Hover::Key {
                track_id,
                key_id: keys.primary,
            }),
            HitTarget::TangentHandle {
                track: track_id,
                key: key_id,
                side,
            } if key_id != EPHEMERAL_KEY => Some(Hover::TangentHandle {
                track_id,
                key_id,
                side: match side {
                    HandleSide::In => TangentSide::Incoming,
                    HandleSide::Out => TangentSide::Outgoing,
                },
            }),
            HitTarget::ClipFadeHandle {
                track: track_id,
                clip: clip_id,
                side,
            } => Some(Hover::ClipFadeHandle {
                track_id,
                clip_id,
                side,
            }),
            HitTarget::LoopRangeEdge { edge } => Some(Hover::LoopRangeEdge {
                is_end: edge == super::LoopEdge::End,
            }),
            HitTarget::LoopRangeBody => Some(Hover::LoopRangeBody),
            HitTarget::WorkRangeEdge { edge } => Some(Hover::WorkRangeEdge {
                is_end: edge == super::LoopEdge::End,
            }),
            HitTarget::WorkRangeBody => Some(Hover::WorkRangeBody),
            HitTarget::ClipWarpKey {
                track: track_id,
                clip: clip_id,
                warp_track: warp_track_id,
                key: key_id,
                ..
            } => Some(Hover::ClipWarpKey {
                track_id,
                clip_id,
                warp_track_id,
                key_id,
            }),
            HitTarget::ClipEdge {
                track: track_id,
                clip: clip_id,
                edge,
            } => Some(Hover::ClipEdge {
                track_id,
                clip_id,
                is_end: edge == ClipEdge::End,
            }),
            HitTarget::ClipBody {
                track: track_id,
                clip: clip_id,
            } => Some(Hover::ClipBody { track_id, clip_id }),
            HitTarget::Marker {
                track: track_id,
                marker: marker_id,
            } => Some(Hover::Marker {
                track_id,
                marker_id,
            }),
            HitTarget::MarkerEdge {
                track: track_id,
                marker: marker_id,
                edge,
            } => Some(Hover::MarkerEdge {
                track_id,
                marker_id,
                is_end: edge == crate::interaction::MarkerEdge::End,
            }),
            HitTarget::TrackRow { track: track_id } => Some(Hover::Row { track_id }),
            _ => None,
        };
        #[cfg(feature = "nle")]
        let next_razor_preview = if self.tool_mode == super::EditToolMode::Razor
            && self
                .viewport
                .pane_y_ranges()
                .dopesheet
                .is_some_and(|pane| in_pane(pointer.1, pane))
        {
            self.snapped_razor_tick(doc, pointer, self.last_modifiers)
                .ok()
                .map(|tick| {
                    let all_tracks = self.last_modifiers.shift;
                    let (track_id, clip_id) = match hit {
                        HitTarget::ClipBody { track, clip }
                        | HitTarget::ClipEdge { track, clip, .. }
                        | HitTarget::ClipFadeHandle { track, clip, .. }
                        | HitTarget::ClipWarpKey { track, clip, .. } => (Some(track), Some(clip)),
                        HitTarget::TrackRow { track } => (Some(track), None),
                        _ => (None, None),
                    };
                    let can_edit = self.capabilities.contains(super::Caps::CLIP_EDIT);
                    let allowed = can_edit
                        && if all_tracks {
                            let mut any_spanning = false;
                            let mut all_valid = true;
                            for (t, entry) in self.geometry(doc).rows() {
                                if !matches!(entry.kind(), crate::model::TrackKind::Clip(_))
                                    || !super::editable(doc, t)
                                {
                                    continue;
                                }
                                let Ok(ct) = doc.clip_track(t) else {
                                    continue;
                                };
                                for &cid in ct.clips() {
                                    let Some(r) = doc.clip(cid).and_then(|c| c.range().ok()) else {
                                        continue;
                                    };
                                    if tick > r.start() && tick < r.end() {
                                        any_spanning = true;
                                        if crate::nle::check_split_with_options(
                                            doc,
                                            cid,
                                            tick,
                                            self.profile.nle_options,
                                        )
                                        .is_err()
                                        {
                                            all_valid = false;
                                            break;
                                        }
                                    }
                                }
                                if !all_valid {
                                    break;
                                }
                            }
                            any_spanning && all_valid
                        } else if let (Some(t), Some(c)) = (track_id, clip_id) {
                            super::editable(doc, t)
                                && crate::nle::check_split_with_options(
                                    doc,
                                    c,
                                    tick,
                                    self.profile.nle_options,
                                )
                                .is_ok()
                        } else {
                            false
                        };
                    crate::view::RazorPreview {
                        tick,
                        all_tracks,
                        track_id,
                        clip_id,
                        allowed,
                    }
                })
        } else {
            None
        };
        #[cfg(not(feature = "nle"))]
        let next_razor_preview: Option<crate::view::RazorPreview> = None;
        let next_cursor = if let Some(preview) = next_razor_preview {
            if preview.allowed {
                CursorHint::Crosshair
            } else {
                CursorHint::NotAllowed
            }
        } else {
            hint(hit)
        };
        let next_hover_time = self
            .viewport
            .x_to_tick_real(f64::from(pointer.0))
            .ok()
            .map(crate::interaction::geometry::round_tick);
        outcome.cursor = next_cursor;
        outcome.needs_redraw |= self.hovered != hovered
            || self.hover_time != next_hover_time
            || self.razor_preview != next_razor_preview
            || self.cursor != next_cursor;
        self.hovered = hovered;
        self.hover_time = next_hover_time;
        self.razor_preview = next_razor_preview;
        self.cursor = next_cursor;
    }

    pub(in crate::interaction) fn finish(
        &mut self,
        doc: &mut TimelineDoc,
        outcome: &mut InputOutcome,
    ) -> PlanResult<()> {
        let capture = self.captured_button();
        let Some(gesture) = self.end_gesture(None) else {
            return Ok(());
        };
        let result: PlanResult<()> = (|| {
            match gesture {
                Gesture::Marker(drag) => {
                    if drag.delta == 0 {
                        doc.cancel_lease(drag.lease)?;
                        outcome.lease_event = Some(LeaseEvent::Cancelled(drag.lease));
                    } else {
                        let (kind, label) = drag.intent();
                        outcome.pending_action = Some(PendingAction::Curve {
                            proposal: doc.commit_lease(drag.lease)?,
                            kind,
                            label,
                        });
                        outcome.lease_event = Some(LeaseEvent::ProposedCommit(drag.lease));
                    }
                }
                Gesture::Curve(drag) if drag.changed() => {
                    let (kind, label) = drag.action.commit_intent();
                    outcome.pending_action = Some(PendingAction::Curve {
                        proposal: doc.commit_lease(drag.lease)?,
                        kind,
                        label,
                    });
                    outcome.lease_event = Some(LeaseEvent::ProposedCommit(drag.lease));
                }
                Gesture::Curve(drag) => {
                    doc.cancel_lease(drag.lease)?;
                    outcome.lease_event = Some(LeaseEvent::Cancelled(drag.lease));
                }
                Gesture::Breakdown { lease, changed, .. } => {
                    outcome.pending_action =
                        finish_breakdown(doc, lease, changed)?.map(|proposal| {
                            PendingAction::Curve {
                                proposal,
                                kind: CommitKind::Breakdown,
                                label: "Breakdown tween",
                            }
                        });
                    outcome.lease_event = Some(if changed {
                        LeaseEvent::ProposedCommit(lease)
                    } else {
                        LeaseEvent::Cancelled(lease)
                    });
                }
                Gesture::CurveSculpt { lease, changed, .. } => {
                    outcome.pending_action =
                        finish_breakdown(doc, lease, changed)?.map(|proposal| {
                            PendingAction::Curve {
                                proposal,
                                kind: CommitKind::Edited,
                                label: "Curve sculpt",
                            }
                        });
                    outcome.lease_event = Some(if changed {
                        LeaseEvent::ProposedCommit(lease)
                    } else {
                        LeaseEvent::Cancelled(lease)
                    });
                }
                Gesture::TimeExtend(drag) => {
                    outcome.pending_action =
                        finish_breakdown(doc, drag.lease, drag.changed)?.map(|proposal| {
                            PendingAction::Curve {
                                proposal,
                                kind: CommitKind::Retimed,
                                label: "Time extend",
                            }
                        });
                    outcome.lease_event = Some(if drag.changed {
                        LeaseEvent::ProposedCommit(drag.lease)
                    } else {
                        LeaseEvent::Cancelled(drag.lease)
                    });
                }
                #[cfg(feature = "nle")]
                Gesture::Clip { drag, .. } => {
                    if let Some(lease) = drag.lease {
                        doc.cancel_lease(lease)?;
                        outcome.lease_event = Some(if drag.delta != 0 {
                            LeaseEvent::ProposedCommit(lease)
                        } else {
                            LeaseEvent::Cancelled(lease)
                        });
                    }
                    let (kind, label) = match drag.action {
                        ClipAction::Move(_) => (CommitKind::Moved, "Move clips"),
                        ClipAction::Trim(..) => (CommitKind::Trimmed, "Trim clip"),
                        ClipAction::Roll { .. } => (CommitKind::Rolled, "Roll edit"),
                        ClipAction::Slip(_) => (CommitKind::Edited, "Slip clip"),
                        ClipAction::Slide(_) => (CommitKind::Moved, "Slide clip"),
                        ClipAction::Ripple { .. } => (CommitKind::Rippled, "Ripple edit"),
                    };
                    outcome.pending_action =
                        drag.finish(doc)?.map(|plan| PendingAction::Timeline {
                            plan,
                            kind,
                            label,
                            required_capabilities: super::Caps::CLIP_EDIT,
                        });
                }
                Gesture::ClipFade(drag) => {
                    let lease = drag.lease;
                    let planned = (|| -> Result<Option<crate::transaction::EditDelta>> {
                        drag.begin_stamp.validate(doc.publication_stamp())?;
                        if !self.capabilities.contains(super::Caps::CLIP_EDIT)
                            || !super::editable(doc, drag.track)
                        {
                            return Err(crate::CoreError::EditRejected("clip fade not editable"));
                        }
                        if doc.clip_owner(drag.clip) != Some(drag.track) {
                            return Err(crate::CoreError::InvalidHandle("clip"));
                        }
                        if !drag.changed {
                            return Ok(None);
                        }
                        let mut delta = crate::transaction::EditDelta::new(
                            doc,
                            alloc::vec![crate::transaction::EditOp::SetClipFades {
                                clip: drag.clip,
                                fades: drag.current_fades,
                            }],
                        );
                        delta.dirty_tracks.push(drag.track);
                        Ok(Some(delta))
                    })();
                    if let Some(lease) = lease {
                        doc.cancel_lease(lease)?;
                    }
                    let delta = planned?;
                    if let Some(lease) = lease {
                        outcome.lease_event = Some(if delta.is_some() {
                            LeaseEvent::ProposedCommit(lease)
                        } else {
                            LeaseEvent::Cancelled(lease)
                        });
                    }
                    if let Some(delta) = delta {
                        outcome.pending_action = Some(PendingAction::Timeline {
                            plan: super::command::timeline_plan(delta),
                            kind: CommitKind::Edited,
                            label: "Edit clip fade",
                            required_capabilities: super::Caps::CLIP_EDIT,
                        });
                    }
                }
                Gesture::LoopRange(drag) => {
                    if drag.changed
                        && self.capabilities.contains(super::Caps::TRANSPORT)
                        && self.playback.revisions().loop_range == drag.begin_loop_rev
                    {
                        self.playback.set_loop_selection(Some(drag.current_range));
                    }
                }
                Gesture::WorkRange(drag) => {
                    if drag.changed
                        && self.capabilities.contains(super::Caps::TRANSPORT)
                        && self.work_range == Some(drag.begin_range)
                    {
                        self.work_range = Some(drag.current_range);
                    }
                }
                Gesture::DuplicateKeys(drag) => {
                    if let Some(delta) = drag.finish(doc, self.key_collision_policy)? {
                        outcome.pending_action = Some(PendingAction::Timeline {
                            plan: super::command::timeline_plan(delta),
                            kind: CommitKind::Inserted,
                            label: "Duplicate keys",
                            required_capabilities: super::Caps::KEY_EDIT,
                        });
                    }
                }
                Gesture::Pending(pending) => {
                    if self.pending_valid(doc, &pending) {
                        match pending.kind {
                            PendingKind::DuplicateKeys { column_tick, .. } => {
                                // Alt+Click below drag threshold strictly selects the full column of keys.
                                self.select_key_column(doc, column_tick);
                            }
                            PendingKind::Marquee { row, intent } => {
                                if let Some(track) = row {
                                    self.choose(
                                        SelectionSet {
                                            tracks: vec![track],
                                            ..SelectionSet::default()
                                        },
                                        intent,
                                    );
                                } else if intent == SelectionIntent::Replace {
                                    self.selection.update(SelectionSet::clear);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Gesture::Marquee(marquee) if !marquee.moved => {
                    if let Some(track) = marquee.row {
                        self.choose(
                            SelectionSet {
                                tracks: vec![track],
                                ..SelectionSet::default()
                            },
                            marquee.intent,
                        );
                    } else if marquee.intent == SelectionIntent::Replace {
                        self.selection.update(SelectionSet::clear);
                    }
                }
                _ => {}
            }
            Ok(())
        })();
        if let Err(err) = result {
            if let Some(button) = capture {
                self.pending_capture_release = Some(button);
            }
            return Err(err);
        }
        outcome.consumed = true;
        outcome.needs_redraw = true;
        outcome.cursor = CursorHint::Default;
        Ok(())
    }

    pub(super) fn scrub(
        &mut self,
        doc: &TimelineDoc,
        pointer: Point,
        profile: InteractionProfile,
        config: SnapConfig,
    ) -> Result<crate::eval::EvalInterval> {
        let candidate = self.viewport.x_to_tick_real(f64::from(pointer.0))?;
        self.try_refresh_rows(doc)?;
        let rows = self.rows.borrow();
        let result = self.snap.snap_time_with_policy_and_filter(
            &config,
            candidate,
            SnapContext {
                doc,
                viewport: &self.viewport,
                read_view: self.read_view(),
                playhead: self.playback.playhead(),
                exclusions: SnapExclusions {
                    playhead: true,
                    ..SnapExclusions::default()
                },
            },
            &profile.policy(&config, &self.snap_overrides),
            SnapScope {
                tracks: profile.snap_scope.into(),
                ..Default::default()
            },
            Some(&rows.query(
                &self.viewport,
                self.viewport.pane_y_ranges().dopesheet.is_none(),
            )),
            |_| true,
        );
        self.guide = result.guide;
        Ok(self
            .playback
            .seek_with_cause(result.time, crate::SeekCause::Scrub))
    }

    pub(super) fn clear_drag_overlays(&mut self) {
        self.guide = None;
        self.value_guide = None;
        self.selection_rect = None;
        self.clip_media_bounds = None;
        self.razor_preview = None;
        self.last_pointer = None;
        self.last_drag_direction = core::cmp::Ordering::Equal;
        self.last_drag_viewport = None;
        self.hover_time = None;
        self.cursor = CursorHint::Default;
        self.snap.reset();
    }

    pub(super) fn contains(&self, pointer: Point) -> bool {
        (0.0..self.viewport.canvas_px.0).contains(&pointer.0)
            && (0.0..self.viewport.canvas_px.1).contains(&pointer.1)
    }
}

impl CurveAction {
    pub(super) fn commit_intent(&self) -> (CommitKind, &'static str) {
        match self {
            Self::Move { .. } => (CommitKind::Moved, "Move keys"),
            Self::Tangent { .. } => (CommitKind::TangentEdited, "Edit tangent"),
            Self::Cage { .. } => (CommitKind::Retimed, "Retime keys"),
        }
    }
}
