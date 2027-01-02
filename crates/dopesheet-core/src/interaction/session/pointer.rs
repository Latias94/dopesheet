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
        if self.awaiting_commit {
            // Frozen awaiting host commit approval: never mutate the staged preview lease.
            self.last_pointer = Some(pointer);
            self.last_modifiers = modifiers;
            return Ok(());
        }
        let prior = self.last_pointer.replace(pointer);
        self.last_modifiers = modifiers;
        if matches!(self.gesture, Some(Gesture::Pending(_)))
            && !self.move_pending(doc, pointer, outcome)?
        {
            return Ok(());
        }
        self.try_refresh_rows(doc)?;
        match self.gesture {
            Some(Gesture::Breakdown { .. } | Gesture::Pending(_)) => return Ok(()),
            Some(Gesture::Pan) => {
                if let Some(prior) = prior {
                    self.viewport_animator.interrupt();
                    self.suspend_follow_if_playing();
                    self.viewport.pan_x(prior.0 - pointer.0)?;
                    self.pan_vertical(doc, pointer.1, prior.1 - pointer.1)?;
                }
            }
            None => {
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
        match self.gesture {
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
        if let Some(Gesture::Pending(pending)) = &self.gesture {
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
                if let Some(button) = capture {
                    session.pending_capture_release = Some(button);
                }
                session.clear_drag_overlays();
                session.cursor = CursorHint::Default;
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
            }
        }
        Ok(true)
    }

    #[inline(never)]
    fn move_marquee(&mut self, doc: &TimelineDoc, pointer: Point) {
        let view = self.read_view();
        let threshold = self.profile.drag_threshold_px;
        let Some(Gesture::Marquee(marquee)) = &mut self.gesture else {
            unreachable!("dispatched marquee gesture")
        };

        let geometry = Geometry::new(
            doc,
            &self.viewport,
            view,
            TrackVisibility {
                cache: Some(&self.rows),
                ..TrackVisibility::default()
            },
        );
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
        let Some(Gesture::DuplicateKeys(drag)) = &mut self.gesture else {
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
        let Some(Gesture::Curve(drag)) = &mut self.gesture else {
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
        let Some(Gesture::Marker(drag)) = &mut self.gesture else {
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
        }) = &mut self.gesture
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
        let rows = self.rows.borrow();
        let visibility = rows.query(&self.viewport, false);
        let policy = profile.policy(&config, &self.snap_overrides);
        let source = |anchor: crate::Tick| (anchor, drag_x.shift(anchor.into()));
        let mut anchors = [source(drag.anchor); 2];
        let count = if drag_x.is_zero() {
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
        let used = drag.update(
            rounded_delta(drag_x.shift(anchor), anchor),
            best.map(|(_, delta)| delta),
        )?;
        if let Some(lease) = drag.lease
            && drag.delta != previous_delta
        {
            if let Err(error) = drag.publish_reflow(doc, lease) {
                drag.update(i128::from(previous_delta), None)?;
                return Err(error);
            }
            outcome.lease_event = Some(LeaseEvent::Updated(lease));
        }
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
                || self.cursor != CursorHint::Default;
            outcome.cursor = CursorHint::Default;
            outcome.needs_redraw |= changed;
            self.hovered = None;
            self.hover_time = None;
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
            }
            | HitTarget::MarkerEdge {
                track: track_id,
                marker: marker_id,
                ..
            } => Some(Hover::Marker {
                track_id,
                marker_id,
            }),
            HitTarget::TrackRow { track: track_id } => Some(Hover::Row { track_id }),
            _ => None,
        };
        let next_cursor = hint(hit);
        let next_hover_time = self
            .viewport
            .x_to_tick_real(f64::from(pointer.0))
            .ok()
            .map(crate::interaction::geometry::round_tick);
        outcome.cursor = next_cursor;
        outcome.needs_redraw |= self.hovered != hovered
            || self.hover_time != next_hover_time
            || self.cursor != next_cursor;
        self.hovered = hovered;
        self.hover_time = next_hover_time;
        self.cursor = next_cursor;
    }

    pub(super) fn finish(
        &mut self,
        doc: &mut TimelineDoc,
        outcome: &mut InputOutcome,
    ) -> PlanResult<()> {
        let capture = self.captured_button();
        let Some(gesture) = self.gesture.take() else {
            self.awaiting_commit = false;
            return Ok(());
        };
        self.awaiting_commit = false;
        self.clear_drag_overlays();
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
                    finish_breakdown(doc, lease, changed)?.map(|proposal| PendingAction::Curve {
                        proposal,
                        kind: CommitKind::Breakdown,
                        label: "Breakdown tween",
                    });
                outcome.lease_event = Some(if changed {
                    LeaseEvent::ProposedCommit(lease)
                } else {
                    LeaseEvent::Cancelled(lease)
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
                    ClipAction::Ripple { .. } => (CommitKind::Rippled, "Ripple edit"),
                };
                outcome.pending_action = drag.finish(doc)?.map(|plan| PendingAction::Timeline {
                    plan,
                    kind,
                    label,
                    required_capabilities: super::Caps::CLIP_EDIT,
                });
            }
            Gesture::DuplicateKeys(drag) => {
                let delta = match drag.finish(doc, self.key_collision_policy) {
                    Ok(delta) => delta,
                    Err(err) => {
                        if let Some(button) = capture {
                            self.pending_capture_release = Some(button);
                        }
                        self.hovered = None;
                        self.cursor = CursorHint::Default;
                        return Err(err.into());
                    }
                };
                if let Some(delta) = delta {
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
        outcome.consumed = true;
        outcome.needs_redraw = true;
        outcome.cursor = CursorHint::Default;
        self.hovered = None;
        self.cursor = CursorHint::Default;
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
