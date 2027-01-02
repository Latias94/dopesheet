#[cfg(feature = "nle")]
use super::{super::geometry::round_tick, ClipAction, SnapGuide};
use super::{
    CommitKind, CursorHint, CurveAction, EPHEMERAL_KEY, Geometry, Gesture, HitTarget, InputOutcome,
    InteractionProfile, LeaseEvent, Modifiers, PendingAction, PlanResult, Point, ReadView, Result,
    SelectionIntent, SelectionSet, SnapConfig, SnapContext, SnapExclusions, SnapScope, TickReal,
    TimelineDoc, TimelineSession, TrackVisibility, finish_breakdown, hint, in_pane, peer_preview,
    rounded_delta, shifted_time, vec,
};

impl TimelineSession {
    pub(super) fn pointer_move(
        &mut self,
        doc: &mut TimelineDoc,
        pointer: Point,
        modifiers: Modifiers,
        outcome: &mut InputOutcome,
    ) -> Result<()> {
        let prior = self.last_pointer.replace(pointer);
        self.last_modifiers = modifiers;
        if matches!(self.gesture, Some(Gesture::Pending(_)))
            && !self.move_pending(doc, pointer, outcome)?
        {
            return Ok(());
        }
        self.try_refresh_rows(doc)?;
        let mut profile = self.profile;
        if let Some(previous) = prior {
            profile.snap_policy.drag_direction = pointer.0.total_cmp(&previous.0);
        }
        let config = profile.drag_config(self.snap_config, modifiers);
        match self.gesture {
            Some(Gesture::Breakdown { .. } | Gesture::Pending(_)) => return Ok(()),
            Some(Gesture::Scrub) => {
                outcome.playback_interval = Some(self.scrub(doc, pointer, profile, config)?);
            }
            Some(Gesture::Pan) => {
                if let Some(prior) = prior {
                    self.viewport.pan_x(prior.0 - pointer.0)?;
                    self.pan_vertical(doc, pointer.1, prior.1 - pointer.1)?;
                }
            }
            Some(Gesture::Marquee(_)) => self.move_marquee(doc, pointer),
            Some(Gesture::Curve(_)) => {
                self.move_curve(doc, pointer, modifiers, profile, config, outcome)?;
            }
            Some(Gesture::Marker(_)) => {
                self.move_marker(doc, pointer, modifiers, profile, config, outcome)?;
            }
            #[cfg(feature = "nle")]
            Some(Gesture::Clip { .. }) => {
                self.move_clip(doc, pointer, modifiers, profile, config, outcome)?;
            }
            None => {
                self.update_hover(doc, pointer, outcome);
                return Ok(());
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

    // Crossing the threshold activates the drag and processes this same pointer sample.
    #[inline(never)]
    fn move_pending(
        &mut self,
        doc: &mut TimelineDoc,
        pointer: Point,
        outcome: &mut InputOutcome,
    ) -> Result<bool> {
        if let Some(Gesture::Pending(pending)) = &self.gesture {
            if pending.stamp != doc.publication_stamp()
                || pending.view != self.read_view()
                || pending.preview != peer_preview(doc)
                || pending.selection != self.selection.version
                || pending.capabilities != self.capabilities
                || !pending.keys.iter().all(|&(track, key)| {
                    crate::interaction::geometry::key_tick(doc, track, key, ReadView::Committed)
                        .is_some()
                })
            {
                self.cancel_if_active(doc)?;
                return Ok(false);
            }
            let threshold = self.profile.drag_threshold_px;
            if libm::hypotf(pointer.0 - pending.origin.0, pointer.1 - pending.origin.1) < threshold
            {
                outcome.consumed = true;
                outcome.cursor = CursorHint::Grab;
                return Ok(false);
            }
            let Some(Gesture::Pending(pending)) = self.gesture.take() else {
                unreachable!()
            };
            match self.activate_drag(doc, pending) {
                Ok(lease) => outcome.lease_event = Some(LeaseEvent::Begun(lease)),
                Err(error) => {
                    self.clear_drag_overlays();
                    return Err(error);
                }
            }
        }
        Ok(true)
    }

    #[inline(never)]
    fn move_marquee(&mut self, doc: &TimelineDoc, pointer: Point) {
        let view = self.read_view();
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
            let (rect, changed) = marquee.update(geometry, set, pointer);
            self.selection_rect = Some(rect);
            changed
        });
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

        let pointer = profile.drag_point(drag.origin, pointer, modifiers);
        let dx = f64::from(pointer.0) - f64::from(drag.origin.0);
        let anchor = TickReal::from_tick(drag.anchor);
        let candidate = shifted_time(&self.viewport, anchor, dx);
        let delta = if dx == 0.0 {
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
        let Some(Gesture::Clip { drag, origin, .. }) = &mut self.gesture else {
            unreachable!("dispatched clip gesture")
        };

        let pointer = profile.drag_point(*origin, pointer, modifiers);
        let dx = f64::from(pointer.0) - f64::from(origin.0);
        let rows = self.rows.borrow();
        let visibility = rows.query(&self.viewport, false);
        let policy = profile.policy(&config, &self.snap_overrides);
        let source =
            |anchor: crate::Tick| (anchor, shifted_time(&self.viewport, anchor.into(), dx));
        let mut anchors = [source(drag.anchor); 2];
        let count = if dx == 0.0 {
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
            rounded_delta(shifted_time(&self.viewport, anchor, dx), anchor),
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
        let Some(gesture) = self.gesture.take() else {
            return Ok(());
        };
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
