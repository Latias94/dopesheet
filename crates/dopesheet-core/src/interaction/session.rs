//! A view's complete input state. The host can own publication and history.

use alloc::{vec, vec::Vec};

use crate::error::{CoreError, Result};
use crate::id::{ClipId, DocId, HistoryHeadId, KeyId, MarkerId, SessionId, TrackId};
use crate::model::preview::{CommitProposal, KeyCollisionPolicy, ReadView};
use crate::model::{TimelineDoc, TrackKind};
use crate::nle::{
    EditFeasibility, EditPlan, PlanResult, RippleOptions, RipplePreviewMode, TrimEdge,
};
use crate::time::{Tick, TickRange, TickReal};
use crate::transaction::{
    ApplyReceipt, EditDelta, EditOp, HistoryStack, apply_delta, check_stamp,
    delta_from_commit_proposal,
};
use crate::view::{
    RetimeCageBounds, RippleGhostClip, SelectionRectPx, SnapGuide, ViewOverlayInput, Viewport2D,
};

use super::clip_gesture::{ClipAction, ClipDrag, MoveClips};
use super::curve_gesture::{CurveAction, CurveDrag, CurveStart, PreparedCurveDrag};
use super::geometry::{
    Geometry, Point, editable, in_pane, rounded_delta, selection_rect, shifted_time,
};
use super::hit::{CageHandle, ClipEdge, HitRadii, HitTarget, HitTest};
use super::input::{
    CursorHint, InputOutcome, LeaseEvent, Modifiers, PointerButton, TimelineInput, TimelineKey,
};
use super::playback::{PlayState, PlaybackController};
use super::selection::{Marquee, SelectionSet};
use super::snap::{SnapConfig, SnapContext, SnapEngine, SnapExclusions};

/// Independent interaction state for one view. The host assigns a unique session ID and
/// passes the same document on each call. All positions are local to the timeline canvas.
#[derive(Debug)]
pub struct TimelineSession {
    id: SessionId,
    pub viewport: Viewport2D,
    pub playback: PlaybackController,
    pub selection: SelectionSet,
    pub collapsed_tracks: Vec<TrackId>,
    pub snap_config: SnapConfig,
    pub hit_radii: HitRadii,
    pub ripple_options: RippleOptions,
    /// Additional clip or marker tracks that participate in a ripple drag.
    pub ripple_tracks: Vec<TrackId>,
    pub key_collision_policy: KeyCollisionPolicy,
    pub retime_cage_enabled: bool,
    pub follow_active_preview: bool,
    binding: Option<(DocId, HistoryHeadId)>,
    gesture: Option<Gesture>,
    snap: SnapEngine,
    guide: Option<SnapGuide>,
    selection_rect: Option<SelectionRectPx>,
    cage: Option<RetimeCageBounds>,
    hovered_key: Option<(TrackId, KeyId)>,
    hovered_clip: Option<ClipId>,
    last_pointer: Option<Point>,
}

#[derive(Debug)]
enum Gesture {
    Scrub,
    Pan,
    Marquee(Marquee),
    Curve(CurveDrag),
    Clip {
        drag: ClipDrag,
        origin: Point,
        cursor: CursorHint,
    },
}

impl TimelineSession {
    pub fn new(id: SessionId, viewport: Viewport2D) -> Self {
        Self {
            id,
            viewport,
            playback: PlaybackController::default(),
            selection: SelectionSet::default(),
            collapsed_tracks: Vec::new(),
            snap_config: SnapConfig::default(),
            hit_radii: HitRadii::default(),
            ripple_options: RippleOptions::default(),
            ripple_tracks: Vec::new(),
            key_collision_policy: KeyCollisionPolicy::default(),
            retime_cage_enabled: false,
            follow_active_preview: false,
            binding: None,
            gesture: None,
            snap: SnapEngine::new(),
            guide: None,
            selection_rect: None,
            cage: None,
            hovered_key: None,
            hovered_clip: None,
            last_pointer: None,
        }
    }

    pub const fn id(&self) -> SessionId {
        self.id
    }

    /// Call [`Self::sync_document`] after an external document edit before building a snapshot.
    pub fn read_view(&self) -> ReadView {
        if let Some(Gesture::Curve(drag)) = &self.gesture {
            ReadView::Preview(drag.lease)
        } else if self.follow_active_preview {
            ReadView::ActivePreview
        } else {
            ReadView::Committed
        }
    }

    pub fn overlay_input(&self) -> ViewOverlayInput<'_> {
        let (
            ripple_ghosts,
            live_reflow_clips,
            live_reflow_markers,
            extremum_lock,
            track_extremum_locks,
        ) = match &self.gesture {
            Some(Gesture::Curve(drag)) => (
                &[][..],
                &[][..],
                &[][..],
                drag.extremum_lock,
                drag.track_extremum_locks.as_slice(),
            ),
            Some(Gesture::Clip { drag, .. }) if drag.mode == RipplePreviewMode::GhostOverlay => {
                (drag.placements.as_slice(), &[][..], &[][..], None, &[][..])
            }
            Some(Gesture::Clip { drag, .. }) if drag.mode == RipplePreviewMode::LiveReflow => (
                &[][..],
                drag.placements.as_slice(),
                drag.marker_placements.as_slice(),
                None,
                &[][..],
            ),
            _ => (&[][..], &[][..], &[][..], None, &[][..]),
        };
        ViewOverlayInput {
            collapsed_tracks: &self.collapsed_tracks,
            selected_tracks: &self.selection.tracks,
            selected_keys: &self.selection.keys,
            selected_clips: &self.selection.clips,
            selected_markers: &self.selection.markers,
            hovered_key: self.hovered_key,
            hovered_clip: self.hovered_clip,
            playhead: self.playback.playhead,
            loop_range: self.playback.loop_mode.range(),
            snap_guides: self.guide.as_slice(),
            selection_rect: self.selection_rect,
            retime_cage: self.cage,
            ripple_ghosts,
            live_reflow_clips,
            live_reflow_markers,
            extremum_lock,
            track_extremum_locks,
        }
    }

    /// In live reflow, the renderer substitutes these ranges for committed placements and
    /// draws new split fragments by ID. An empty slice means the Begin layout is in effect.
    pub fn live_reflow_clips(&self) -> &[RippleGhostClip] {
        if let Some(Gesture::Clip { drag, .. }) = &self.gesture
            && drag.mode == RipplePreviewMode::LiveReflow
        {
            &drag.placements
        } else {
            &[]
        }
    }

    pub fn live_reflow_markers(&self) -> &[(MarkerId, TickRange)] {
        if let Some(Gesture::Clip { drag, .. }) = &self.gesture
            && drag.mode == RipplePreviewMode::LiveReflow
        {
            &drag.marker_placements
        } else {
            &[]
        }
    }

    pub fn clip_feasibility(&self) -> Option<EditFeasibility> {
        if let Some(Gesture::Clip { drag, .. }) = &self.gesture {
            Some(drag.feasibility)
        } else {
            None
        }
    }

    pub fn hit_test(&self, doc: &TimelineDoc, pointer_px: Point) -> HitTarget {
        self.oracle(doc).hit_test(pointer_px)
    }

    fn oracle<'a>(&'a self, doc: &'a TimelineDoc) -> HitTest<'a> {
        let mut oracle = HitTest::new(doc, &self.viewport, self.read_view(), self.overlay_input());
        oracle.radii = self.hit_radii;
        oracle
    }

    fn geometry<'a>(&'a self, doc: &'a TimelineDoc) -> Geometry<'a> {
        Geometry {
            doc,
            viewport: &self.viewport,
            view: self.read_view(),
            collapsed: &self.collapsed_tracks,
        }
    }

    /// Invalidates local gesture state after host edits, including undo and redo.
    pub fn sync_document(&mut self, doc: &mut TimelineDoc) -> Result<Option<LeaseEvent>> {
        self.check_document(doc)?;
        let stamp = (doc.doc_id(), doc.history_head());
        let changed = self.binding != Some(stamp);
        let lost_lease = matches!(&self.gesture, Some(Gesture::Curve(drag)) if doc.validate_lease(drag.lease).is_err());
        let cancelled = if changed || lost_lease {
            self.cancel_if_active(doc)?
        } else {
            None
        };
        if changed {
            self.selection.prune_stale(doc);
            self.collapsed_tracks
                .retain(|&track| doc.track(track).is_some());
            self.hovered_key = None;
            self.hovered_clip = None;
            self.binding = Some(stamp);
        }
        self.refresh_cage(doc);
        Ok(cancelled)
    }

    fn check_document(&self, doc: &TimelineDoc) -> Result<()> {
        if let Some((id, _)) = self.binding
            && id != doc.doc_id()
        {
            return Err(CoreError::DocumentMismatch {
                expected: id,
                actual: doc.doc_id(),
            });
        }
        Ok(())
    }

    /// Cancels a local gesture. An invalidated lease cancellation is a document no-op.
    pub fn cancel_if_active(&mut self, doc: &mut TimelineDoc) -> Result<Option<LeaseEvent>> {
        self.check_document(doc)?;
        let event = if let Some(Gesture::Curve(drag)) = &self.gesture {
            doc.cancel_lease(drag.lease)?;
            Some(LeaseEvent::Cancelled(drag.lease))
        } else {
            None
        };
        if let Some(Gesture::Marquee(marquee)) = self.gesture.take() {
            self.selection = marquee.baseline;
        }
        self.clear_drag_overlays();
        self.refresh_cage(doc);
        Ok(event)
    }

    /// Handles input in controlled mode. The host publishes proposals and plans through
    /// the transaction layer. Alt starts a ripple or cage skew; Shift on a clip edge rolls.
    pub fn handle_input(
        &mut self,
        doc: &mut TimelineDoc,
        input: TimelineInput,
    ) -> PlanResult<InputOutcome> {
        let was_active = self.gesture.is_some();
        let lease_event = self.sync_document(doc)?;
        let cancelled = was_active && self.gesture.is_none();
        let mut outcome = InputOutcome {
            lease_event,
            needs_redraw: cancelled,
            ..InputOutcome::default()
        };
        match input {
            TimelineInput::WindowBlur
            | TimelineInput::KeyDown {
                key: TimelineKey::Escape,
                ..
            } => {
                if outcome.lease_event.is_none() {
                    outcome.lease_event = self.cancel_if_active(doc)?;
                }
                outcome.consumed = was_active;
                outcome.needs_redraw |=
                    was_active || self.hovered_key.is_some() || self.hovered_clip.is_some();
                self.hovered_key = None;
                self.hovered_clip = None;
            }
            TimelineInput::TickDt(dt) if self.playback.state == PlayState::Playing => {
                outcome.playback_interval = Some(self.playback.step(dt));
                outcome.needs_redraw = true;
            }
            TimelineInput::PointerDown {
                button,
                pointer_px,
                modifiers,
            } if self.gesture.is_none() && !cancelled => {
                self.pointer_down(doc, button, pointer_px, modifiers, &mut outcome)?;
            }
            TimelineInput::PointerMove { pointer_px, .. } if finite_point(pointer_px) => {
                self.pointer_move(doc, pointer_px, &mut outcome)?;
            }
            TimelineInput::PointerUp {
                button, pointer_px, ..
            } if self.captures(button) => {
                if finite_point(pointer_px)
                    && Some(pointer_px) != self.last_pointer
                    && let Err(err) = self.pointer_move(doc, pointer_px, &mut outcome)
                {
                    self.cancel_if_active(doc)?;
                    return Err(err.into());
                }
                self.finish(doc, &mut outcome)?;
            }
            TimelineInput::Wheel {
                delta_x,
                delta_y,
                pointer_px,
                modifiers,
            } if self.gesture.is_none() && self.contains(pointer_px) => {
                self.wheel(doc, (delta_x, delta_y), pointer_px, modifiers)?;
                outcome.consumed = true;
                outcome.needs_redraw = true;
            }
            TimelineInput::KeyDown { key, .. } if self.gesture.is_none() => {
                self.key_down(doc, key, &mut outcome)?;
            }
            _ => {}
        }
        self.refresh_cage(doc);
        outcome.needs_tick = self.playback.state == PlayState::Playing;
        Ok(outcome)
    }

    /// Handles input and publishes any resulting transaction once through the supplied history.
    pub fn handle_input_uncontrolled(
        &mut self,
        doc: &mut TimelineDoc,
        history: &mut HistoryStack,
        input: TimelineInput,
    ) -> PlanResult<InputOutcome> {
        let mut outcome = self.handle_input(doc, input)?;
        let _ = self.apply_outcome(doc, history, &mut outcome)?;
        Ok(outcome)
    }

    /// Commits an in-progress gesture at its last live position and records one history entry.
    pub fn commit_and_apply_uncontrolled(
        &mut self,
        doc: &mut TimelineDoc,
        history: &mut HistoryStack,
    ) -> PlanResult<Option<ApplyReceipt>> {
        self.sync_document(doc)?;
        let mut outcome = InputOutcome::default();
        self.finish(doc, &mut outcome)?;
        self.apply_outcome(doc, history, &mut outcome)
            .map_err(Into::into)
    }

    /// Updates selection after the host successfully applies a controlled proposal. Call
    /// this before processing the next input so colliding key IDs can be remapped before pruning.
    pub fn accept_commit(
        &mut self,
        doc: &TimelineDoc,
        proposal: &CommitProposal,
        receipt: &ApplyReceipt,
    ) -> Result<()> {
        self.check_document(doc)?;
        check_stamp(doc, proposal.doc_id, receipt.new_head)?;
        if proposal.expected_head != receipt.old_head {
            return Err(CoreError::HistoryHeadMismatch {
                expected: proposal.expected_head,
                actual: receipt.old_head,
            });
        }
        self.selection.apply_commit(proposal);
        self.selection.prune_stale(doc);
        self.refresh_cage(doc);
        Ok(())
    }

    fn apply_outcome(
        &mut self,
        doc: &mut TimelineDoc,
        history: &mut HistoryStack,
        outcome: &mut InputOutcome,
    ) -> Result<Option<ApplyReceipt>> {
        let (applied, label) = if let Some(proposal) = outcome.commit_proposal.take() {
            let delta = delta_from_commit_proposal(doc, &proposal)?;
            let applied = apply_delta(doc, &delta)?;
            self.accept_commit(doc, &proposal, &applied.receipt)?;
            (applied, "Edit keys")
        } else if let Some(plan) = outcome.nle_plan.take() {
            let applied = crate::nle::apply_plan(doc, &plan)?;
            (applied, "Edit timeline")
        } else {
            return Ok(None);
        };
        let receipt = applied.receipt.clone();
        history.record(applied, label);
        self.sync_document(doc)?;
        Ok(Some(receipt))
    }

    fn pointer_down(
        &mut self,
        doc: &mut TimelineDoc,
        button: PointerButton,
        pointer: Point,
        modifiers: Modifiers,
        outcome: &mut InputOutcome,
    ) -> PlanResult<()> {
        if !self.contains(pointer) || button == PointerButton::Secondary {
            return Ok(());
        }
        self.viewport.validate()?;
        self.snap.reset();
        self.last_pointer = Some(pointer);
        outcome.consumed = true;
        outcome.needs_redraw = true;
        if button == PointerButton::Middle {
            self.gesture = Some(Gesture::Pan);
            outcome.cursor = CursorHint::Grabbing;
            return Ok(());
        }
        let hit = self.hit_test(doc, pointer);
        outcome.cursor = hint(hit);
        match hit {
            HitTarget::Ruler | HitTarget::Playhead => {
                outcome.playback_interval = Some(self.scrub(doc, pointer)?);
                self.gesture = Some(Gesture::Scrub);
            }
            HitTarget::TrackRow { track } => {
                self.start_marquee(doc, pointer, Some(track), modifiers);
            }
            HitTarget::Empty => self.start_marquee(doc, pointer, None, modifiers),
            HitTarget::Marker { marker, .. } => self.selection.choose(
                SelectionSet {
                    markers: vec![marker],
                    ..SelectionSet::default()
                },
                modifiers,
            ),
            HitTarget::ClipEdge { track, clip, edge } => self.start_clip(
                doc,
                ClipStart {
                    track,
                    clip,
                    edge: Some(edge),
                    pointer,
                    modifiers,
                },
            )?,
            HitTarget::ClipBody { track, clip } => self.start_clip(
                doc,
                ClipStart {
                    track,
                    clip,
                    edge: None,
                    pointer,
                    modifiers,
                },
            )?,
            _ => outcome.lease_event = self.start_key(doc, hit, pointer, modifiers)?,
        }
        if let Some(gesture) = &self.gesture {
            outcome.cursor = gesture.cursor();
        }
        Ok(())
    }

    fn start_key(
        &mut self,
        doc: &mut TimelineDoc,
        hit: HitTarget,
        pointer: Point,
        modifiers: Modifiers,
    ) -> Result<Option<LeaseEvent>> {
        let (action, focus, keys) = match hit {
            HitTarget::Key { track, keys } => {
                let mut picked = Vec::with_capacity(keys.companion_count + 1);
                self.oracle(doc)
                    .visit_key_stack(track, keys, |id| picked.push((track, id)));
                self.selection.choose(
                    SelectionSet {
                        keys: picked,
                        ..SelectionSet::default()
                    },
                    modifiers,
                );
                if modifiers.toggle() || !editable(doc, track) {
                    return Ok(None);
                }
                let value = doc
                    .curve_track(track)
                    .ok()
                    .and_then(|curve| curve.key(keys.primary))
                    .map(|key| key.value);
                if value.is_none() {
                    return Ok(None);
                }
                (
                    CurveAction::Move {
                        anchor: keys.tick,
                        value,
                    },
                    track,
                    self.curve_selection(doc, false),
                )
            }
            HitTarget::SummaryKey { group_track, tick } => {
                let geometry = self.geometry(doc);
                let picked: Vec<_> = doc
                    .tracks()
                    .filter(|&(track, _)| {
                        editable(doc, track)
                            && doc.ancestors_of(track).any(|parent| parent == group_track)
                    })
                    .flat_map(|(track, entry)| {
                        geometry
                            .keys(track, entry)
                            .within(tick, tick)
                            .map(move |key| (track, key.id))
                    })
                    .collect();
                let focus = picked
                    .iter()
                    .find(|&&(track, _)| doc.curve_track(track).is_ok())
                    .map(|&(track, _)| track);
                self.selection.choose(
                    SelectionSet {
                        keys: picked,
                        ..SelectionSet::default()
                    },
                    modifiers,
                );
                let Some(focus) = focus.filter(|_| !modifiers.toggle()) else {
                    return Ok(None);
                };
                let keys = self
                    .curve_selection(doc, true)
                    .into_iter()
                    .filter(|&(track, _)| {
                        !self.folded(doc, track)
                            || doc.ancestors_of(track).any(|parent| parent == group_track)
                    })
                    .collect();
                (
                    CurveAction::Move {
                        anchor: tick,
                        value: None,
                    },
                    focus,
                    keys,
                )
            }
            HitTarget::TangentHandle { track, key, side } if editable(doc, track) => {
                (CurveAction::Tangent { side }, track, vec![(track, key)])
            }
            HitTarget::RetimeCageHandle(handle) => {
                let Some(bounds) = self.cage else {
                    return Ok(None);
                };
                let keys = self.curve_selection(doc, false);
                let Some(&(focus, _)) = keys.first() else {
                    return Ok(None);
                };
                (
                    CurveAction::Cage {
                        handle,
                        bounds,
                        skew: modifiers.alt,
                    },
                    focus,
                    keys,
                )
            }
            _ => return Ok(None),
        };
        if keys.is_empty() {
            return Ok(None);
        }
        let prepared = PreparedCurveDrag::new(
            CurveStart {
                origin: pointer,
                geometry: self.geometry(doc),
                focus,
            },
            action,
            keys,
        )?;
        let drag = CurveDrag::begin(doc, self.id, self.key_collision_policy, prepared)?;
        let lease = drag.lease;
        self.gesture = Some(Gesture::Curve(drag));
        Ok(Some(LeaseEvent::Begun(lease)))
    }

    fn curve_selection(&self, doc: &TimelineDoc, include_folded: bool) -> Vec<(TrackId, KeyId)> {
        self.selection
            .keys
            .iter()
            .copied()
            .filter(|&(track, key)| {
                editable(doc, track)
                    && (include_folded || !self.folded(doc, track))
                    && doc
                        .curve_track(track)
                        .is_ok_and(|curve| curve.dense_index(key).is_some())
            })
            .collect()
    }

    fn folded(&self, doc: &TimelineDoc, track: TrackId) -> bool {
        doc.ancestors_of(track)
            .any(|parent| self.collapsed_tracks.contains(&parent))
    }

    fn start_marquee(
        &mut self,
        doc: &TimelineDoc,
        pointer: Point,
        row: Option<TrackId>,
        modifiers: Modifiers,
    ) {
        self.selection_rect = Some(selection_rect(pointer, pointer));
        let geometry = Geometry {
            doc,
            viewport: &self.viewport,
            view: self.read_view(),
            collapsed: &self.collapsed_tracks,
        };
        self.gesture = Some(Gesture::Marquee(Marquee::new(
            geometry,
            &mut self.selection,
            pointer,
            row,
            modifiers,
        )));
    }

    fn start_clip(&mut self, doc: &TimelineDoc, start: ClipStart) -> PlanResult<()> {
        let ClipStart {
            track,
            clip,
            edge,
            pointer,
            modifiers,
        } = start;
        self.selection.choose(
            SelectionSet {
                clips: vec![clip],
                ..SelectionSet::default()
            },
            modifiers,
        );
        if modifiers.toggle() || !editable(doc, track) {
            return Ok(());
        }
        let range = doc
            .clip(clip)
            .ok_or(CoreError::InvalidHandle("clip"))?
            .range()?;
        let cursor = if edge.is_some() && !modifiers.alt {
            CursorHint::ResizeEw
        } else {
            CursorHint::Grabbing
        };
        let (action, anchor) = if modifiers.alt {
            let mut tracks = self.ripple_tracks.clone();
            tracks.push(track);
            tracks.sort_unstable();
            tracks.dedup();
            (
                ClipAction::Ripple {
                    tracks,
                    pivot: range.start(),
                    options: self.ripple_options,
                },
                range.start(),
            )
        } else if let Some(edge) = edge {
            let (edge_kind, anchor) = match edge {
                ClipEdge::Start => (TrimEdge::Head, range.start()),
                ClipEdge::End => (TrimEdge::Tail, range.end()),
            };
            let action = if modifiers.shift {
                ClipAction::roll(doc, track, clip, edge)?
            } else {
                ClipAction::Trim(clip, edge_kind)
            };
            (action, anchor)
        } else {
            let clips = self
                .geometry(doc)
                .rows()
                .filter(|&(track, _)| editable(doc, track))
                .flat_map(|(_, entry)| match entry.kind() {
                    TrackKind::Clip(index) => index.clips(),
                    _ => &[],
                })
                .copied()
                .filter(|id| self.selection.clips.contains(id));
            let geometry = self.geometry(doc);
            let start_px = geometry.x(range.start());
            let end_px = geometry.x(range.end());
            let anchor = if f64::from(pointer.0) <= f64::midpoint(start_px, end_px) {
                range.start()
            } else {
                range.end()
            };
            (ClipAction::Move(MoveClips::new(doc, clips)), anchor)
        };
        let drag = ClipDrag::new(doc, action, anchor, self.ripple_options.preview)?;
        self.gesture = Some(Gesture::Clip {
            drag,
            origin: pointer,
            cursor,
        });
        Ok(())
    }

    fn pointer_move(
        &mut self,
        doc: &mut TimelineDoc,
        pointer: Point,
        outcome: &mut InputOutcome,
    ) -> Result<()> {
        let prior = self.last_pointer.replace(pointer);
        let view = self.read_view();
        match &mut self.gesture {
            Some(Gesture::Scrub) => outcome.playback_interval = Some(self.scrub(doc, pointer)?),
            Some(Gesture::Pan) => {
                if let Some(prior) = prior {
                    self.viewport.pan_x(prior.0 - pointer.0)?;
                    self.pan_vertical(doc, pointer.1, prior.1 - pointer.1)?;
                }
            }
            Some(Gesture::Marquee(marquee)) => {
                let geometry = Geometry {
                    doc,
                    viewport: &self.viewport,
                    view,
                    collapsed: &self.collapsed_tracks,
                };
                self.selection_rect = Some(marquee.update(geometry, &mut self.selection, pointer));
            }
            Some(Gesture::Curve(drag)) => {
                self.guide = None;
                self.guide = drag.update(
                    doc,
                    pointer,
                    &mut self.snap,
                    &self.snap_config,
                    self.playback.playhead,
                )?;
                outcome.lease_event = Some(LeaseEvent::Updated(drag.lease));
            }
            Some(Gesture::Clip { drag, origin, .. }) => {
                let anchor = TickReal::from_tick(drag.anchor);
                let dx = f64::from(pointer.0) - f64::from(origin.0);
                let candidate = shifted_time(&self.viewport, anchor, dx);
                let guide = if dx == 0.0 {
                    None
                } else {
                    self.snap
                        .snap_time(
                            &self.snap_config,
                            candidate,
                            SnapContext {
                                doc,
                                viewport: &self.viewport,
                                read_view: ReadView::Committed,
                                playhead: self.playback.playhead,
                                exclusions: drag.exclusions(),
                            },
                        )
                        .guide
                };
                let used = drag.update(
                    rounded_delta(candidate, anchor),
                    guide.map(|guide| guide.tick.diff_i128(drag.anchor)),
                )?;
                self.guide = if used {
                    guide
                } else {
                    self.snap.release_time();
                    None
                };
            }
            None => {
                let hit = self.hit_test(doc, pointer);
                let key = match hit {
                    HitTarget::Key { track, keys } => Some((track, keys.primary)),
                    HitTarget::TangentHandle { track, key, .. } => Some((track, key)),
                    _ => None,
                };
                let clip = match hit {
                    HitTarget::ClipEdge { clip, .. } | HitTarget::ClipBody { clip, .. } => {
                        Some(clip)
                    }
                    _ => None,
                };
                outcome.cursor = hint(hit);
                outcome.needs_redraw |= self.hovered_key != key || self.hovered_clip != clip;
                self.hovered_key = key;
                self.hovered_clip = clip;
                return Ok(());
            }
        }
        outcome.consumed = true;
        outcome.needs_redraw = true;
        outcome.cursor = self
            .gesture
            .as_ref()
            .map_or(CursorHint::Default, Gesture::cursor);
        Ok(())
    }

    fn finish(&mut self, doc: &mut TimelineDoc, outcome: &mut InputOutcome) -> PlanResult<()> {
        let Some(gesture) = self.gesture.take() else {
            return Ok(());
        };
        self.clear_drag_overlays();
        match gesture {
            Gesture::Curve(drag) if drag.changed() => {
                outcome.commit_proposal = Some(doc.commit_lease(drag.lease)?);
                outcome.lease_event = Some(LeaseEvent::ProposedCommit(drag.lease));
            }
            Gesture::Curve(drag) => {
                doc.cancel_lease(drag.lease)?;
                outcome.lease_event = Some(LeaseEvent::Cancelled(drag.lease));
            }
            Gesture::Clip { drag, .. } => outcome.nle_plan = drag.finish(doc)?,
            Gesture::Marquee(marquee) if !marquee.moved => {
                if let Some(track) = marquee.row {
                    self.selection.choose(
                        SelectionSet {
                            tracks: vec![track],
                            ..SelectionSet::default()
                        },
                        marquee.modifiers,
                    );
                } else if !marquee.modifiers.shift && !marquee.modifiers.toggle() {
                    self.selection.clear();
                }
            }
            _ => {}
        }
        outcome.consumed = true;
        outcome.needs_redraw = true;
        outcome.cursor = CursorHint::Default;
        Ok(())
    }

    fn scrub(&mut self, doc: &TimelineDoc, pointer: Point) -> Result<crate::eval::EvalInterval> {
        let candidate = self.viewport.x_to_tick_real(f64::from(pointer.0))?;
        let result = self.snap.snap_time(
            &self.snap_config,
            candidate,
            SnapContext {
                doc,
                viewport: &self.viewport,
                read_view: self.read_view(),
                playhead: self.playback.playhead,
                exclusions: SnapExclusions {
                    playhead: true,
                    ..SnapExclusions::default()
                },
            },
        );
        self.guide = result.guide;
        Ok(self
            .playback
            .seek(result.guide.map_or(candidate, |guide| guide.tick.into())))
    }

    fn clear_drag_overlays(&mut self) {
        self.guide = None;
        self.selection_rect = None;
        self.last_pointer = None;
        self.snap.reset();
    }

    fn captures(&self, button: PointerButton) -> bool {
        match &self.gesture {
            Some(Gesture::Pan) => button == PointerButton::Middle,
            Some(_) => button == PointerButton::Primary,
            None => false,
        }
    }

    fn contains(&self, pointer: Point) -> bool {
        (0.0..self.viewport.canvas_px.0).contains(&pointer.0)
            && (0.0..self.viewport.canvas_px.1).contains(&pointer.1)
    }

    fn refresh_cage(&mut self, doc: &TimelineDoc) {
        self.cage = if self.retime_cage_enabled {
            self.cage_bounds(doc)
        } else {
            None
        };
    }

    fn cage_bounds(&self, doc: &TimelineDoc) -> Option<RetimeCageBounds> {
        let geometry = self.geometry(doc);
        let overlay = self.overlay_input();
        let (mut min_tick, mut max_tick, mut min_val, mut max_val) =
            (Tick::MAX, Tick::MIN, f64::INFINITY, f64::NEG_INFINITY);
        let mut count = 0;
        for (track, entry) in geometry.rows().filter(|&(track, entry)| {
            editable(doc, track) && matches!(entry.kind(), TrackKind::Curve(_))
        }) {
            if !self.selection.keys.iter().any(|&(id, _)| id == track) {
                continue;
            }
            let lock = overlay.track_extremum_lock(track).or(overlay.extremum_lock);
            let axis = geometry.axis(track, lock);
            for key in geometry
                .keys(track, entry)
                .iter()
                .filter(|key| self.selection.keys.contains(&(track, key.id)))
            {
                min_tick = min_tick.min(key.tick);
                max_tick = max_tick.max(key.tick);
                if let Some(value) = key.value {
                    let value = axis.display(value);
                    min_val = min_val.min(value);
                    max_val = max_val.max(value);
                }
                count += 1;
            }
        }
        (count >= 2).then(|| RetimeCageBounds {
            min_tick,
            max_tick,
            min_val: min_val.is_finite().then_some(min_val),
            max_val: max_val.is_finite().then_some(max_val),
            pivot_tick: Tick(i64::midpoint(min_tick.0, max_tick.0)),
        })
    }

    fn pan_vertical(&mut self, doc: &TimelineDoc, y: f32, delta: f32) -> Result<()> {
        let panes = self.viewport.pane_y_ranges();
        if let Some((top, bottom)) = panes.graph.filter(|&pane| in_pane(y, pane)) {
            self.viewport.pan_y(delta, bottom - top)?;
        } else if let Some((top, bottom)) = panes.dopesheet {
            let height =
                self.geometry(doc).rows().count() as f32 * self.viewport.layout.row_height_px;
            self.viewport.scroll_y_px =
                (self.viewport.scroll_y_px + delta).clamp(0.0, (height - (bottom - top)).max(0.0));
        }
        Ok(())
    }

    fn wheel(
        &mut self,
        doc: &TimelineDoc,
        delta: Point,
        pointer: Point,
        modifiers: Modifiers,
    ) -> Result<()> {
        if !finite_point(delta) {
            return Err(CoreError::NonFiniteOrOutOfDomain("wheel delta"));
        }
        let zoom = || libm::exp((f64::from(delta.1) * 0.01).clamp(-4.0, 4.0));
        if modifiers.toggle() {
            self.viewport
                .zoom_x_at(pointer.0, zoom(), 1.0, i64::MAX as f64)?;
        } else if modifiers.alt
            && let Some((top, bottom)) = self
                .viewport
                .pane_y_ranges()
                .graph
                .filter(|&pane| in_pane(pointer.1, pane))
        {
            self.viewport
                .zoom_y_at(pointer.1, zoom(), top, bottom - top, 1.0e-9, 1.0e100)?;
        } else {
            let horizontal = if modifiers.shift {
                delta.0 + delta.1
            } else {
                delta.0
            };
            if horizontal != 0.0 {
                self.viewport.pan_x(horizontal)?;
            }
            if !modifiers.shift {
                self.pan_vertical(doc, pointer.1, delta.1)?;
            }
        }
        Ok(())
    }

    fn key_down(
        &mut self,
        doc: &TimelineDoc,
        key: TimelineKey,
        outcome: &mut InputOutcome,
    ) -> Result<()> {
        match key {
            TimelineKey::Space => {
                self.playback.state = if self.playback.state == PlayState::Playing {
                    PlayState::Paused
                } else {
                    PlayState::Playing
                }
            }
            TimelineKey::Left | TimelineKey::Right => {
                let frames = if key == TimelineKey::Left { -1 } else { 1 };
                outcome.playback_interval = Some(self.playback.step_frame(doc.timebase(), frames)?);
            }
            TimelineKey::Home | TimelineKey::End => {
                let (min, max) = self
                    .content_bounds(doc, false)
                    .unwrap_or((Tick::ZERO, Tick::ZERO));
                outcome.playback_interval = Some(self.playback.seek(if key == TimelineKey::Home {
                    min.into()
                } else {
                    max.into()
                }));
            }
            TimelineKey::KeyF => {
                if let Some((min, max)) = self
                    .content_bounds(doc, true)
                    .or_else(|| self.content_bounds(doc, false))
                {
                    self.viewport.time_spanned = (max.diff_i128(min) as f64).max(1.0) * 1.25;
                    self.viewport.time_min = shifted_time(
                        &self.viewport,
                        min.into(),
                        f64::from(self.viewport.canvas_px.0) * -0.1,
                    );
                }
            }
            TimelineKey::Delete => outcome.nle_plan = self.delete_plan(doc),
            TimelineKey::Escape => return Ok(()),
        }
        outcome.consumed = true;
        outcome.needs_redraw = true;
        Ok(())
    }

    fn content_bounds(&self, doc: &TimelineDoc, selected: bool) -> Option<(Tick, Tick)> {
        let mut bounds: Option<(Tick, Tick)> = None;
        let mut include = |a: Tick, b: Tick| {
            bounds = Some(bounds.map_or((a, b), |(min, max)| (min.min(a), max.max(b))));
        };
        let geometry = self.geometry(doc);
        for (track, entry) in geometry.rows() {
            let all = !selected || self.selection.tracks.contains(&track);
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
            doc_id: delta.doc_id,
            base_head: delta.expected_head,
            delta,
            splits: Vec::new(),
            affected_tracks: affected,
        })
    }
}

#[derive(Clone, Copy)]
struct ClipStart {
    track: TrackId,
    clip: ClipId,
    edge: Option<ClipEdge>,
    pointer: Point,
    modifiers: Modifiers,
}

impl Gesture {
    fn cursor(&self) -> CursorHint {
        match self {
            Self::Marquee(_) => CursorHint::Crosshair,
            Self::Curve(drag) => match drag.action {
                CurveAction::Cage { handle, .. } => cage_cursor(handle),
                _ => CursorHint::Grabbing,
            },
            Self::Clip { cursor, .. } => *cursor,
            Self::Pan | Self::Scrub => CursorHint::Grabbing,
        }
    }
}

fn hint(target: HitTarget) -> CursorHint {
    match target {
        HitTarget::ClipEdge { .. } => CursorHint::ResizeEw,
        HitTarget::RetimeCageHandle(handle) => cage_cursor(handle),
        HitTarget::Playhead
        | HitTarget::Key { .. }
        | HitTarget::SummaryKey { .. }
        | HitTarget::TangentHandle { .. }
        | HitTarget::ClipBody { .. } => CursorHint::Grab,
        HitTarget::Empty | HitTarget::TrackRow { .. } => CursorHint::Crosshair,
        _ => CursorHint::Default,
    }
}

fn cage_cursor(handle: CageHandle) -> CursorHint {
    match handle {
        CageHandle::Left | CageHandle::Right => CursorHint::ResizeEw,
        CageHandle::Top | CageHandle::Bottom => CursorHint::ResizeNs,
        CageHandle::Move => CursorHint::Move,
    }
}

fn finite_point(pointer: Point) -> bool {
    pointer.0.is_finite() && pointer.1.is_finite()
}
