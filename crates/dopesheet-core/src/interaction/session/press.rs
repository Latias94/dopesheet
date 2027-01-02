use super::{
    Caps, CursorHint, CurveAction, CurveDrag, CurveStart, DuplicateKeysDrag, EPHEMERAL_KEY,
    EditPolicy, EditToolMode, Gesture, HitTarget, InputOutcome, KeyId, LeaseEvent, LeaseId,
    Marquee, Modifiers, PendingDrag, PendingKind, PlanResult, Point, PointerButton,
    PreparedCurveDrag, Result, SelectionIntent, SelectionScope, SelectionSet, TimelineDoc,
    TimelineSession, TrackId, Vec, editable, hint, peer_preview, selection_rect, state, vec,
};
#[cfg(feature = "nle")]
use super::{ClipAction, ClipDrag, ClipId, CoreError, PendingAction, TrackKind};
#[cfg(feature = "nle")]
use crate::{interaction::ClipEdge, nle::TrimEdge};

impl TimelineSession {
    pub(super) fn pointer_down(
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
        self.viewport_animator.interrupt();
        self.snap.reset();
        self.last_pointer = Some(pointer);
        self.last_modifiers = modifiers;
        self.last_drag_direction = core::cmp::Ordering::Equal;
        self.last_drag_viewport = None;
        outcome.consumed = true;
        outcome.needs_redraw = true;
        if button == PointerButton::Middle {
            self.gesture.set_active(Gesture::Pan);
            outcome.cursor = CursorHint::AllScroll;
            return Ok(());
        }
        self.refresh_cage(doc);
        let hit = self
            .oracle(doc, self.intent(modifiers) != SelectionIntent::Toggle)
            .hit_test(pointer);
        if matches!(
            hit,
            HitTarget::Ruler
                | HitTarget::Playhead
                | HitTarget::LoopRangeEdge { .. }
                | HitTarget::LoopRangeBody
                | HitTarget::WorkRangeEdge { .. }
                | HitTarget::WorkRangeBody
        ) {
            if !self.capabilities.contains(Caps::TRANSPORT) {
                outcome.consumed = false;
                return Ok(());
            }
        } else if !self.capabilities.contains(Caps::SELECTION) {
            outcome.consumed = false;
            return Ok(());
        }
        // Tool-First Dispatch for Razor: never fall through to dragging keys, summary keys,
        // markers, retime cage handles, or starting a marquee when Razor mode is active.
        if self.tool_mode == EditToolMode::Razor
            && !matches!(
                hit,
                HitTarget::Ruler
                    | HitTarget::Playhead
                    | HitTarget::LoopRangeEdge { .. }
                    | HitTarget::LoopRangeBody
                    | HitTarget::WorkRangeEdge { .. }
                    | HitTarget::WorkRangeBody
            )
        {
            #[cfg(feature = "nle")]
            {
                let clip_target = match hit {
                    HitTarget::ClipBody { track, clip }
                    | HitTarget::ClipEdge { track, clip, .. }
                    | HitTarget::ClipFadeHandle { track, clip, .. }
                    | HitTarget::ClipWarpKey { track, clip, .. } => Some((track, clip)),
                    _ => None,
                };
                self.try_razor_split(doc, clip_target, pointer, modifiers, outcome)?;
                outcome.cursor = if outcome.pending_action.is_some() {
                    CursorHint::Crosshair
                } else {
                    CursorHint::NotAllowed
                };
            }
            #[cfg(not(feature = "nle"))]
            {
                outcome.cursor = CursorHint::NotAllowed;
            }
            return Ok(());
        }
        outcome.cursor = hint(hit);
        match hit {
            HitTarget::Ruler | HitTarget::Playhead => {
                outcome.playback_interval = Some(self.scrub(
                    doc,
                    pointer,
                    self.profile,
                    self.profile.drag_config(self.snap_config, modifiers),
                )?);
                self.gesture.set_active(Gesture::Scrub);
            }
            HitTarget::LoopRangeEdge { edge } => {
                self.start_loop_range(doc, pointer, Some(edge))?;
            }
            HitTarget::LoopRangeBody => {
                self.start_loop_range(doc, pointer, None)?;
            }
            HitTarget::WorkRangeEdge { edge } => {
                self.start_work_range(doc, pointer, Some(edge))?;
            }
            HitTarget::WorkRangeBody => {
                self.start_work_range(doc, pointer, None)?;
            }
            HitTarget::TrackRow { track } => {
                self.start_marquee(doc, pointer, Some(track), modifiers);
            }
            HitTarget::Empty | HitTarget::CurveSegment { .. } => {
                self.start_marquee(doc, pointer, None, modifiers);
            }
            _ => {
                // Gestures derive their drag set from the proposed selection. Roll back
                // that choice (including its revision) if preparation rejects the drag.
                let saved = (self.selection.value.clone(), self.selection.version);
                let result = match hit {
                    HitTarget::Marker { track, marker }
                    | HitTarget::MarkerEdge { track, marker, .. } => {
                        let edge = if let HitTarget::MarkerEdge { edge, .. } = hit {
                            Some(edge)
                        } else {
                            None
                        };
                        self.start_marker(
                            doc,
                            track,
                            marker,
                            edge,
                            pointer,
                            modifiers,
                            saved.clone(),
                        )
                        .map_err(Into::into)
                    }
                    HitTarget::ClipFadeHandle { track, clip, side } => {
                        let intent = self.intent(modifiers);
                        self.choose(
                            SelectionSet {
                                clips: vec![clip],
                                ..SelectionSet::default()
                            },
                            intent,
                        );
                        if !self.capabilities.contains(Caps::CLIP_EDIT)
                            || intent == SelectionIntent::Toggle
                            || !editable(doc, track)
                        {
                            return Ok(());
                        }
                        let origin_tick = self.viewport.x_to_tick_real(f64::from(pointer.0))?;
                        if self.profile.drag_threshold_px > 0.0 {
                            self.gesture.set_active(Gesture::Pending(PendingDrag {
                                stamp: doc.publication_stamp(),
                                view: self.read_view(),
                                preview: peer_preview(doc),
                                selection: self.selection.version,
                                saved_selection: Some(saved.clone()),
                                capabilities: self.capabilities,
                                origin: pointer,
                                origin_tick,
                                begin_viewport: self.viewport,
                                kind: PendingKind::ClipFade { track, clip, side },
                            }));
                            Ok(())
                        } else {
                            if let Some(lease) = self.activate_clip_fade_drag(
                                doc,
                                track,
                                clip,
                                side,
                                pointer,
                                origin_tick,
                                self.viewport,
                            )? {
                                outcome.lease_event = Some(LeaseEvent::Begun(lease));
                            }
                            Ok(())
                        }
                    }
                    HitTarget::ClipEdge { track, clip, .. }
                    | HitTarget::ClipBody { track, clip } => {
                        #[cfg(feature = "nle")]
                        let mut edge = if let HitTarget::ClipEdge { edge, .. } = hit {
                            Some(edge)
                        } else {
                            None
                        };
                        let intent = self.intent(modifiers);
                        self.choose(
                            SelectionSet {
                                clips: vec![clip],
                                ..SelectionSet::default()
                            },
                            intent,
                        );
                        if !self.capabilities.contains(Caps::CLIP_EDIT)
                            || intent == SelectionIntent::Toggle
                            || !editable(doc, track)
                        {
                            return Ok(());
                        }
                        #[cfg(feature = "nle")]
                        {
                            let tool_mode = self.tool_mode;
                            if tool_mode == EditToolMode::Trim
                                && edge.is_none()
                                && let Some(clip_range) =
                                    doc.clip(clip).and_then(|data| data.range().ok())
                            {
                                let geom = self.geometry(doc);
                                let mid = f64::midpoint(
                                    geom.x(clip_range.start()),
                                    geom.x(clip_range.end()),
                                );
                                edge = Some(if f64::from(pointer.0) < mid {
                                    ClipEdge::Start
                                } else {
                                    ClipEdge::End
                                });
                            }
                            let is_ripple = tool_mode == EditToolMode::Ripple;
                            let is_slip = tool_mode == EditToolMode::Slip;
                            let is_slide = tool_mode == EditToolMode::Slide;
                            let is_roll = tool_mode == EditToolMode::Roll;
                            let mut nle_opts = self.profile.nle_options;
                            if modifiers.alt {
                                nle_opts.link_policy = crate::LinkEditPolicy::IgnoreLinks;
                            }
                            let roll_resolved = if is_roll {
                                match self
                                    .resolve_roll_edge(doc, track, clip, edge, pointer.0, nle_opts)
                                {
                                    Ok(Some((resolved_edge, _))) => {
                                        edge = Some(resolved_edge);
                                        Ok(true)
                                    }
                                    Ok(None) => Ok(false),
                                    Err(err) => Err(err),
                                }
                            } else {
                                Ok(true)
                            };
                            match roll_resolved {
                                Err(err) => Err(err),
                                Ok(false) => Ok(()),
                                Ok(true) if self.profile.drag_threshold_px > 0.0 => {
                                    let kind = if is_ripple {
                                        super::GestureKind::Ripple
                                    } else if is_slip {
                                        super::GestureKind::Slip
                                    } else if is_slide {
                                        super::GestureKind::Slide
                                    } else if is_roll {
                                        super::GestureKind::Roll
                                    } else if edge.is_some() {
                                        super::GestureKind::Trim
                                    } else {
                                        super::GestureKind::MoveClips
                                    };
                                    let cursor = if (edge.is_some() || is_roll)
                                        && !is_ripple
                                        && !is_slip
                                        && !is_slide
                                    {
                                        CursorHint::ResizeEw
                                    } else {
                                        CursorHint::Grabbing
                                    };
                                    let origin_tick =
                                        self.viewport.x_to_tick_real(f64::from(pointer.0))?;
                                    self.gesture.set_active(Gesture::Pending(PendingDrag {
                                        stamp: doc.publication_stamp(),
                                        view: self.read_view(),
                                        preview: peer_preview(doc),
                                        selection: self.selection.version,
                                        saved_selection: Some(saved.clone()),
                                        capabilities: self.capabilities,
                                        origin: pointer,
                                        origin_tick,
                                        begin_viewport: self.viewport,
                                        kind: PendingKind::Clip {
                                            track,
                                            clip,
                                            edge,
                                            modifiers,
                                            tool_mode,
                                            kind,
                                            cursor,
                                        },
                                    }));
                                    Ok(())
                                }
                                Ok(true) => {
                                    let origin_tick =
                                        self.viewport.x_to_tick_real(f64::from(pointer.0))?;
                                    self.begin_clip_drag(
                                        doc,
                                        track,
                                        clip,
                                        edge,
                                        pointer,
                                        origin_tick,
                                        self.viewport,
                                        modifiers,
                                        tool_mode,
                                    )
                                }
                            }
                        }
                        #[cfg(not(feature = "nle"))]
                        {
                            Ok(())
                        }
                    }
                    _ => self
                        .start_key(doc, hit, pointer, modifiers, saved.clone())
                        .map_err(Into::into),
                };
                if let Err(err) = result {
                    (self.selection.value, self.selection.version) = saved;
                    return Err(err);
                }
            }
        }
        if let Some(gesture) = self.gesture.as_ref() {
            if let Some(lease) = gesture.lease() {
                outcome.lease_event = Some(LeaseEvent::Begun(lease));
            }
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
        saved_selection: (SelectionSet, u64),
    ) -> Result<()> {
        let intent = self.intent(modifiers);
        let permission = if matches!(hit, HitTarget::TangentHandle { .. }) {
            Caps::TANGENT_EDIT
        } else {
            Caps::KEY_EDIT
        };
        let select_only =
            intent == SelectionIntent::Toggle || !self.capabilities.contains(permission);
        // Alt+Press on a key defers deciding between Alt+Click (column select) and
        // Alt+Drag (overlay duplicate-drag) without mutating the source selection first.
        if modifiers.alt
            && !modifiers.shift
            && !modifiers.toggle()
            && self.tool_mode == EditToolMode::Select
            && let HitTarget::Key { track, keys } = hit
            && keys.primary != EPHEMERAL_KEY
        {
            let value = doc
                .curve_track(track)
                .ok()
                .and_then(|curve| curve.key(keys.primary))
                .map(|key| key.value);
            let drag_keys = if !self.capabilities.contains(Caps::KEY_EDIT) {
                Vec::new()
            } else if self.selection.keys.contains(&(track, keys.primary)) {
                self.drag_selection(doc, SelectionScope::VisibleEditable, pointer)
            } else if editable(doc, track) {
                let mut picked = Vec::with_capacity(keys.companion_count + 1);
                self.oracle(doc, true).visit_key_stack(track, keys, |id| {
                    if id != EPHEMERAL_KEY {
                        picked.push((track, id));
                    }
                });
                picked
            } else {
                Vec::new()
            };
            if drag_keys.is_empty() {
                // Read-only or locked track: perform column select immediately without entering a
                // mutating gesture.
                self.select_key_column(doc, keys.tick);
                return Ok(());
            }
            let origin_tick = self.viewport.x_to_tick_real(f64::from(pointer.0))?;
            self.gesture.set_active(Gesture::Pending(PendingDrag {
                stamp: doc.publication_stamp(),
                view: self.read_view(),
                preview: peer_preview(doc),
                selection: self.selection.version,
                saved_selection: None,
                capabilities: self.capabilities,
                origin: pointer,
                origin_tick,
                begin_viewport: self.viewport,
                kind: PendingKind::DuplicateKeys {
                    focus: track,
                    anchor: keys.tick,
                    value,
                    keys: drag_keys,
                    column_tick: keys.tick,
                },
            }));
            return Ok(());
        }
        let (action, focus, keys) = match hit {
            HitTarget::ClipWarpKey {
                track,
                clip,
                warp_track,
                key,
                tick,
            } if key != EPHEMERAL_KEY => {
                self.choose(
                    SelectionSet {
                        keys: vec![(warp_track, key)],
                        ..SelectionSet::default()
                    },
                    intent,
                );
                // Clip-linked TimeWarp curves are intentionally HIDDEN in the outliner when
                // created by `plan_enable_clip_time_warp_curve`; require the visible clip track
                // to be editable and the linked warp curve track to be unlocked.
                if select_only
                    || !editable(doc, track)
                    || doc.ensure_track_editable(warp_track).is_err()
                {
                    return Ok(());
                }
                let value = doc
                    .curve_track(warp_track)
                    .ok()
                    .and_then(|curve| curve.key(key))
                    .map(|k| k.value);
                // Snap ClipWarpKey drags in timeline coordinates (`clip.start + key.tick - warp_phase_offset`)
                // so snapping targets and snap guides align with the rendered clip overlay, then apply
                // the snapped delta to the local warp curve key.
                let snap_anchor = doc
                    .clip(clip)
                    .and_then(|c| {
                        let tl = i128::from(c.start.0)
                            + (i128::from(tick.0) - i128::from(c.warp_phase_offset.0));
                        i64::try_from(tl).ok().map(super::Tick)
                    })
                    .unwrap_or(tick);
                (
                    CurveAction::Move {
                        anchor: snap_anchor,
                        value,
                    },
                    warp_track,
                    vec![(warp_track, key)],
                )
            }
            HitTarget::Key { track, keys } if keys.primary != EPHEMERAL_KEY => {
                let mut picked = Vec::with_capacity(keys.companion_count + 1);
                self.oracle(doc, true).visit_key_stack(track, keys, |id| {
                    if id != EPHEMERAL_KEY {
                        picked.push((track, id));
                    }
                });
                self.choose(
                    SelectionSet {
                        keys: picked,
                        ..SelectionSet::default()
                    },
                    intent,
                );
                if select_only || !editable(doc, track) {
                    return Ok(());
                }
                let value = doc
                    .curve_track(track)
                    .ok()
                    .and_then(|curve| curve.key(keys.primary))
                    .map(|key| key.value);
                let timed = doc
                    .track(track)
                    .is_some_and(|e| matches!(e.kind(), crate::model::TrackKind::Quat(_)))
                    || self
                        .viewport
                        .pane_y_ranges()
                        .dopesheet
                        .is_some_and(|pane| super::in_pane(pointer.1, pane));
                (
                    CurveAction::Move {
                        anchor: keys.tick,
                        value,
                    },
                    track,
                    self.selected_keys_in(doc, SelectionScope::VisibleEditable, timed),
                )
            }
            HitTarget::SummaryKey { group_track, tick } => {
                let geometry = self.geometry(doc);
                let picked: Vec<_> = geometry
                    .visibility
                    .summary_rows(doc, group_track)
                    .map(|row| (row.id, row.entry))
                    .filter(|&(track, _)| {
                        self.edit_policy() == EditPolicy::ReadOnly || editable(doc, track)
                    })
                    .flat_map(|(track, entry)| {
                        geometry
                            .keys(track, entry)
                            .within(tick, tick)
                            .filter(|key| key.id != EPHEMERAL_KEY)
                            .map(move |key| (track, key.id))
                    })
                    .collect();
                let focus = picked
                    .iter()
                    .find(|&&(track, _)| editable(doc, track))
                    .map(|&(track, _)| track);
                self.choose(
                    SelectionSet {
                        keys: picked,
                        ..SelectionSet::default()
                    },
                    intent,
                );
                let Some(focus) = focus.filter(|_| !select_only) else {
                    return Ok(());
                };
                let keys =
                    self.drag_selection(doc, SelectionScope::GroupSummary(group_track), pointer);
                (
                    CurveAction::Move {
                        anchor: tick,
                        value: None,
                    },
                    focus,
                    keys,
                )
            }
            HitTarget::TangentHandle { track, key, side }
                if key != EPHEMERAL_KEY
                    && doc
                        .curve_track(track)
                        .is_ok_and(|curve| curve.dense_index(key).is_some()) =>
            {
                self.choose(
                    SelectionSet {
                        keys: vec![(track, key)],
                        ..SelectionSet::default()
                    },
                    intent,
                );
                if select_only || !editable(doc, track) {
                    return Ok(());
                }
                (CurveAction::Tangent { side }, track, vec![(track, key)])
            }
            HitTarget::RetimeCageHandle(handle) if !select_only => {
                let Some(bounds) = self.cage.get() else {
                    return Ok(());
                };
                // Split shares one time range across panes. Horizontal handles
                // and moves must also retime the non-scalar keys that define it.
                let timed = self.viewport.pane_y_ranges().dopesheet.is_some()
                    && !matches!(
                        handle,
                        crate::interaction::CageHandle::Top
                            | crate::interaction::CageHandle::Bottom
                    );
                let keys = self.selected_keys_in(doc, SelectionScope::VisibleEditable, timed);
                let Some(&(focus, _)) = keys
                    .iter()
                    .find(|&&(track, _)| doc.curve_track(track).is_ok())
                    .or_else(|| keys.first())
                else {
                    return Ok(());
                };
                (
                    CurveAction::Cage {
                        handle,
                        bounds,
                        skew: modifiers.alt,
                        pivot_mode: self.retime_pivot_mode,
                    },
                    focus,
                    keys,
                )
            }
            _ => return Ok(()),
        };
        if keys.is_empty() {
            return Ok(());
        }
        let origin_tick = self.viewport.x_to_tick_real(f64::from(pointer.0))?;
        let pending = PendingDrag {
            stamp: doc.publication_stamp(),
            view: self.read_view(),
            preview: peer_preview(doc),
            selection: self.selection.version,
            saved_selection: Some(saved_selection),
            capabilities: self.capabilities,
            origin: pointer,
            origin_tick,
            begin_viewport: self.viewport,
            kind: PendingKind::Curve {
                focus,
                action,
                keys,
            },
        };
        if self.profile.drag_threshold_px > 0.0 {
            self.gesture.set_active(Gesture::Pending(pending));
            return Ok(());
        }
        self.activate_curve_drag(doc, pending).map(|_| ())
    }

    pub(super) fn activate_curve_drag(
        &mut self,
        doc: &mut TimelineDoc,
        pending: PendingDrag,
    ) -> Result<LeaseId> {
        let PendingDrag {
            origin: pointer,
            origin_tick,
            begin_viewport,
            kind:
                PendingKind::Curve {
                    focus,
                    action,
                    keys,
                },
            ..
        } = pending
        else {
            unreachable!("expected curve pending drag")
        };
        let prepared = PreparedCurveDrag::new(
            &CurveStart {
                origin: pointer,
                origin_tick,
                begin_viewport,
                geometry: self.geometry(doc),
                focus,
            },
            action,
            keys,
            self.soft_selection,
            &self.selection.tracks,
        )?;
        let drag = CurveDrag::begin(doc, self.id, self.key_collision_policy, prepared)?;
        let lease = drag.lease;
        self.gesture.set_active(Gesture::Curve(drag));
        Ok(lease)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn activate_duplicate_drag(
        &mut self,
        doc: &TimelineDoc,
        origin: Point,
        origin_tick: crate::time::TickReal,
        begin_viewport: crate::view::Viewport2D,
        focus: TrackId,
        anchor: super::Tick,
        value: Option<f64>,
        keys: Vec<(TrackId, KeyId)>,
    ) {
        if !self.capabilities.contains(Caps::KEY_EDIT) || keys.is_empty() {
            return;
        }
        let drag = DuplicateKeysDrag::begin(
            &CurveStart {
                origin,
                origin_tick,
                begin_viewport,
                geometry: self.geometry(doc),
                focus,
            },
            anchor,
            value,
            keys,
        );
        self.gesture_token = state::token();
        self.gesture.set_active(Gesture::DuplicateKeys(drag));
    }

    /// Collects live scalar keys in the requested scope. Gesture preparation uses
    /// visible editable tracks, with a group exception for collapsed summaries.
    pub fn curve_selection(
        &self,
        doc: &TimelineDoc,
        scope: SelectionScope,
    ) -> Vec<(TrackId, KeyId)> {
        self.selected_keys_in(doc, scope, false)
    }

    /// Replace the buffer with live scalar key identities in the requested scope.
    pub fn curve_selection_into(
        &self,
        doc: &TimelineDoc,
        scope: SelectionScope,
        out: &mut Vec<(TrackId, KeyId)>,
    ) {
        self.selected_keys_into(doc, scope, false, out);
    }

    fn drag_selection(
        &self,
        doc: &TimelineDoc,
        scope: SelectionScope,
        pointer: Point,
    ) -> Vec<(TrackId, KeyId)> {
        let sheet = self
            .viewport
            .pane_y_ranges()
            .dopesheet
            .is_some_and(|pane| super::in_pane(pointer.1, pane));
        self.selected_keys_in(doc, scope, sheet)
    }

    pub(super) fn selected_keys_in(
        &self,
        doc: &TimelineDoc,
        scope: SelectionScope,
        timed: bool,
    ) -> Vec<(TrackId, KeyId)> {
        let mut out = Vec::new();
        self.selected_keys_into(doc, scope, timed, &mut out);
        out
    }

    fn selected_keys_into(
        &self,
        doc: &TimelineDoc,
        scope: SelectionScope,
        timed: bool,
        keys: &mut Vec<(TrackId, KeyId)>,
    ) {
        keys.clear();
        let valid = |track, key| {
            if timed {
                crate::interaction::geometry::key_tick(doc, track, key, super::ReadView::Committed)
                    .is_some()
            } else {
                doc.curve_track(track)
                    .is_ok_and(|c| c.dense_index(key).is_some())
            }
        };
        if scope == SelectionScope::AllSelected {
            keys.extend(
                self.selection
                    .keys
                    .iter()
                    .copied()
                    .filter(|&(t, k)| valid(t, k)),
            );
            return;
        }
        let Ok(rows) = self.indexed_rows(doc) else {
            // A live query owns the index. Preserve document order even when a
            // group summary includes descendants hidden by a collapsed row.
            let visible = self.overlay_input().track_visibility();
            for row in super::TrackVisibility::default().rows(doc) {
                let track = row.id;

                if self.selection.keys.iter().any(|&(id, _)| id == track)
                    && editable(doc, track)
                    && (visible.rows(doc).any(|r| r.id == track)
                        || matches!(scope, SelectionScope::GroupSummary(group)
                        if visible.summary_rows(doc, group).any(|r| r.id == track)))
                {
                    keys.extend(
                        self.selection
                            .keys
                            .iter()
                            .copied()
                            .filter(|&(id, key)| id == track && valid(track, key)),
                    );
                }
            }
            return;
        };
        let summary = match scope {
            SelectionScope::GroupSummary(group) => rows
                .topology
                .index_of(group)
                .map(|i| i + 1..rows.topology.nodes()[i].subtree_end),
            _ => None,
        };
        // Sorting selection indices with an ordinal tie-break preserves key order on
        // each track without the temporary allocation of a large stable slice sort.
        let selected = &self.selection.keys;
        let mut order = self.selection_order.borrow_mut();
        order.clear();
        order.extend((0..selected.len()).filter(|&i| {
            let (track, id) = selected[i];
            let Some(index) = rows.topology.index_of(track) else {
                return false;
            };
            let visible = rows.expanded.row_of_track(track).is_some()
                || (summary.as_ref().is_some_and(|range| range.contains(&index))
                    && rows.filter.self_match(index));
            visible && !rows.topology.nodes()[index].effective_locked && valid(track, id)
        }));
        order.sort_unstable_by_key(|&i| (rows.topology.index_of(selected[i].0), i));
        keys.extend(order.iter().map(|&i| selected[i]));
    }

    fn start_loop_range(
        &mut self,
        doc: &TimelineDoc,
        pointer: Point,
        edge: Option<super::LoopEdge>,
    ) -> Result<()> {
        let Some(begin_range) = self.loop_selection().filter(|r| !r.is_empty()) else {
            return Ok(());
        };
        let begin_loop_rev = self.playback.revisions().loop_range;
        let origin_tick = self.viewport.x_to_tick_real(f64::from(pointer.0))?;
        if self.profile.drag_threshold_px > 0.0 {
            self.gesture.set_active(Gesture::Pending(PendingDrag {
                stamp: doc.publication_stamp(),
                view: self.read_view(),
                preview: peer_preview(doc),
                selection: self.selection.version,
                saved_selection: None,
                capabilities: self.capabilities,
                origin: pointer,
                origin_tick,
                begin_viewport: self.viewport,
                kind: PendingKind::LoopRange {
                    edge,
                    begin_range,
                    begin_loop_rev,
                },
            }));
            return Ok(());
        }
        self.activate_loop_range_drag(
            edge,
            begin_range,
            begin_loop_rev,
            pointer,
            origin_tick,
            self.viewport,
        );
        Ok(())
    }

    pub(super) fn activate_loop_range_drag(
        &mut self,
        edge: Option<super::LoopEdge>,
        begin_range: super::TickRange,
        begin_loop_rev: u64,
        origin: Point,
        origin_tick: crate::time::TickReal,
        begin_viewport: crate::view::Viewport2D,
    ) {
        self.gesture_token = state::token();
        self.gesture
            .set_active(Gesture::LoopRange(super::LoopRangeDrag {
                edge,
                origin,
                origin_tick,
                begin_viewport,
                begin_range,
                begin_loop_rev,
                current_range: begin_range,
                changed: false,
            }));
    }

    fn start_work_range(
        &mut self,
        doc: &TimelineDoc,
        pointer: Point,
        edge: Option<super::LoopEdge>,
    ) -> Result<()> {
        let Some(begin_range) = self.work_range.filter(|r| !r.is_empty()) else {
            return Ok(());
        };
        let origin_tick = self.viewport.x_to_tick_real(f64::from(pointer.0))?;
        if self.profile.drag_threshold_px > 0.0 {
            self.gesture.set_active(Gesture::Pending(PendingDrag {
                stamp: doc.publication_stamp(),
                view: self.read_view(),
                preview: peer_preview(doc),
                selection: self.selection.version,
                saved_selection: None,
                capabilities: self.capabilities,
                origin: pointer,
                origin_tick,
                begin_viewport: self.viewport,
                kind: PendingKind::WorkRange { edge, begin_range },
            }));
            return Ok(());
        }
        self.activate_work_range_drag(edge, begin_range, pointer, origin_tick, self.viewport);
        Ok(())
    }

    pub(super) fn activate_work_range_drag(
        &mut self,
        edge: Option<super::LoopEdge>,
        begin_range: super::TickRange,
        origin: Point,
        origin_tick: crate::time::TickReal,
        begin_viewport: crate::view::Viewport2D,
    ) {
        self.gesture_token = state::token();
        self.gesture
            .set_active(Gesture::WorkRange(super::WorkRangeDrag {
                edge,
                origin,
                origin_tick,
                begin_viewport,
                begin_range,
                current_range: begin_range,
                changed: false,
            }));
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn activate_clip_fade_drag(
        &mut self,
        doc: &mut TimelineDoc,
        track: TrackId,
        clip: super::ClipId,
        side: crate::nle::FadeSide,
        origin: Point,
        origin_tick: crate::time::TickReal,
        begin_viewport: crate::view::Viewport2D,
    ) -> Result<Option<super::LeaseId>> {
        if !self.capabilities.contains(Caps::CLIP_EDIT) || !editable(doc, track) {
            return Err(crate::CoreError::EditRejected("clip fade not editable"));
        }
        if doc.clip_owner(clip) != Some(track) {
            return Err(crate::CoreError::InvalidHandle("clip"));
        }
        let begin_clip = doc
            .clip(clip)
            .ok_or(crate::CoreError::InvalidHandle("clip"))?
            .clone();
        let begin_stamp = doc.publication_stamp();
        #[cfg(feature = "nle")]
        let lease = Some(doc.begin_clip_preview_lease(self.id, &[track])?);
        #[cfg(not(feature = "nle"))]
        let lease = {
            if doc.active_preview_stamp().is_some() {
                return Err(crate::CoreError::EditRejected(
                    "another preview lease is active",
                ));
            }
            None
        };
        let current_fades = begin_clip.fades;
        self.gesture_token = state::token();
        self.gesture
            .set_active(Gesture::ClipFade(super::ClipFadeDrag {
                lease,
                begin_stamp,
                track,
                clip,
                side,
                origin,
                origin_tick,
                begin_viewport,
                begin_clip,
                current_fades,
                changed: false,
            }));
        Ok(lease)
    }

    fn start_marquee(
        &mut self,
        doc: &TimelineDoc,
        pointer: Point,
        row: Option<TrackId>,
        modifiers: Modifiers,
    ) {
        let intent = self.intent(modifiers);
        let origin_tick = self
            .viewport
            .x_to_tick_real(f64::from(pointer.0))
            .unwrap_or(self.viewport.time_min);
        if self.profile.drag_threshold_px > 0.0 {
            self.gesture.set_active(Gesture::Pending(PendingDrag {
                stamp: doc.publication_stamp(),
                view: self.read_view(),
                preview: peer_preview(doc),
                selection: self.selection.version,
                saved_selection: None,
                capabilities: self.capabilities,
                origin: pointer,
                origin_tick,
                begin_viewport: self.viewport,
                kind: PendingKind::Marquee { row, intent },
            }));
            return;
        }
        self.activate_marquee(
            doc,
            pointer,
            origin_tick,
            self.viewport.scroll_y_px,
            row,
            intent,
        );
    }

    pub(super) fn activate_marquee(
        &mut self,
        doc: &TimelineDoc,
        pointer: Point,
        origin_tick: crate::time::TickReal,
        origin_scroll_y_px: f32,
        row: Option<TrackId>,
        intent: SelectionIntent,
    ) {
        self.selection_rect = Some(selection_rect(pointer, pointer));
        self.gesture_token = state::token();
        let marquee = Marquee::new(
            self.geometry(doc),
            &self.selection,
            pointer,
            origin_tick,
            origin_scroll_y_px,
            row,
            intent,
            self.edit_policy() == EditPolicy::ReadOnly,
            self.profile.marquee_targets,
        );
        marquee.reserve_selection(&mut self.selection.value);
        self.gesture.set_active(Gesture::Marquee(marquee));
    }

    #[cfg(feature = "nle")]
    fn resolve_roll_edge(
        &self,
        doc: &TimelineDoc,
        track: TrackId,
        clip: ClipId,
        explicit_edge: Option<ClipEdge>,
        pointer_x: f32,
        nle_opts: crate::nle::NleEditOptions,
    ) -> PlanResult<Option<(ClipEdge, ClipAction)>> {
        if let Some(edge) = explicit_edge {
            let action = ClipAction::roll(doc, track, clip, edge)?;
            return Ok(Some((edge, action)));
        }
        let Some(range) = doc.clip(clip).and_then(|c| c.range().ok()) else {
            return Ok(None);
        };
        let geom = self.geometry(doc);
        let mut best: Option<(f64, ClipEdge, ClipAction)> = None;
        for (edge, seam_tick) in [
            (ClipEdge::Start, range.start()),
            (ClipEdge::End, range.end()),
        ] {
            let Ok(action) = ClipAction::roll(doc, track, clip, edge) else {
                continue;
            };
            let ClipAction::Roll { left, right } = action else {
                continue;
            };
            if crate::nle::roll_feasibility_with_options(doc, left, right, nle_opts).is_err() {
                continue;
            }
            let dist = (f64::from(pointer_x) - geom.x(seam_tick)).abs();
            if best
                .as_ref()
                .is_none_or(|(best_dist, _, _)| dist < *best_dist)
            {
                best = Some((dist, edge, action));
            }
        }
        Ok(best.map(|(_, edge, action)| (edge, action)))
    }

    #[cfg(feature = "nle")]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn begin_clip_drag(
        &mut self,
        doc: &mut TimelineDoc,
        track: TrackId,
        clip: ClipId,
        edge: Option<ClipEdge>,
        pointer: Point,
        origin_tick: crate::time::TickReal,
        begin_viewport: crate::view::Viewport2D,
        modifiers: Modifiers,
        tool_mode: EditToolMode,
    ) -> PlanResult<()> {
        let range = doc
            .clip(clip)
            .ok_or(CoreError::InvalidHandle("clip"))?
            .range()?;
        let mut nle_opts = self.profile.nle_options;
        if modifiers.alt {
            nle_opts.link_policy = crate::LinkEditPolicy::IgnoreLinks;
        }
        let is_ripple = tool_mode == EditToolMode::Ripple;
        let is_slip = tool_mode == EditToolMode::Slip;
        let is_slide = tool_mode == EditToolMode::Slide;
        let is_roll = tool_mode == EditToolMode::Roll;
        let cursor = if (edge.is_some() || is_roll) && !is_ripple && !is_slip && !is_slide {
            CursorHint::ResizeEw
        } else {
            CursorHint::Grabbing
        };
        let mut second_anchor = None;
        let (action, anchor) = if is_ripple {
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
        } else if is_slip {
            (ClipAction::Slip(clip), range.start())
        } else if is_slide {
            (ClipAction::Slide(clip), range.start())
        } else if is_roll {
            let Some((resolved_edge, action)) =
                self.resolve_roll_edge(doc, track, clip, edge, pointer.0, nle_opts)?
            else {
                return Ok(());
            };
            let anchor = match resolved_edge {
                ClipEdge::Start => range.start(),
                ClipEdge::End => range.end(),
            };
            (action, anchor)
        } else if let Some(edge) = edge {
            let (edge_kind, anchor) = match edge {
                ClipEdge::Start => (TrimEdge::Head, range.start()),
                ClipEdge::End => (TrimEdge::Tail, range.end()),
            };
            (ClipAction::Trim(clip, edge_kind), anchor)
        } else {
            let geometry = self.geometry(doc);
            let visible: alloc::collections::BTreeSet<_> = geometry
                .rows()
                .filter(|&(track, entry)| {
                    matches!(entry.kind(), TrackKind::Clip(_)) && editable(doc, track)
                })
                .map(|(track, _)| track)
                .collect();
            let clips = self.selection.clips.iter().copied().filter(|&id| {
                doc.clip_owner(id)
                    .is_some_and(|owner| visible.contains(&owner))
            });
            let clips: Vec<_> = clips.collect();
            let mut selection = (range.start(), range.end());
            if self.profile.snap_policy.clip_anchor
                == crate::interaction::ClipSnapAnchor::SelectionBounds
            {
                let mut start = range.start();
                let mut end = range.end();
                for &id in &clips {
                    if let Some(clip) = doc.clip(id) {
                        let bounds = clip.range()?;
                        start = start.min(bounds.start());
                        end = end.max(bounds.end());
                    }
                }
                selection = (start, end);
            }
            let mut anchors = self.profile.snap_policy.clip_anchor.anchors_for_bounds(
                range,
                selection,
                self.viewport.x_to_tick_real(pointer.0.into())?,
            );
            let first = anchors.next().expect("clip anchor");
            second_anchor = anchors.next();
            (ClipAction::Move(clips), first)
        };
        let begin_stamp = doc.publication_stamp();
        let mut drag = ClipDrag::new(
            doc,
            action,
            anchor,
            clip,
            range,
            self.ripple_options.preview,
            nle_opts,
        )?;
        if !self.capabilities.contains(Caps::MARKER_EDIT) && !drag.exclusions().markers.is_empty() {
            return Err(CoreError::EditRejected("marker edits disabled").into());
        }
        drag.begin_reflow(doc, self.id)?;
        drag.second_anchor = second_anchor;
        self.clip_media_bounds = drag.media_bounds(doc);
        self.gesture_token = state::token();
        self.gesture.set_active(Gesture::Clip {
            drag,
            begin_stamp,
            origin: pointer,
            origin_tick,
            begin_viewport,
            cursor,
        });
        Ok(())
    }

    #[cfg(feature = "nle")]
    pub(super) fn snapped_razor_tick(
        &self,
        doc: &TimelineDoc,
        pointer: Point,
        modifiers: Modifiers,
    ) -> Result<super::Tick> {
        let raw_real = self.viewport.x_to_tick_real(f64::from(pointer.0))?;
        let raw_tick = crate::interaction::geometry::round_tick(raw_real);
        let config = self.profile.drag_config(self.snap_config, modifiers);
        if !config.enabled_time {
            return Ok(raw_tick);
        }
        let rows = self.rows.borrow();
        let visibility = rows.query(&self.viewport, false);
        let policy = self.profile.policy(&config, &self.snap_overrides);
        let mut snap = super::SnapEngine::new();
        let result = snap.snap_time_with_policy_and_filter(
            &config,
            raw_real,
            super::SnapContext {
                doc,
                viewport: &self.viewport,
                read_view: super::ReadView::Committed,
                playhead: self.playback.playhead(),
                exclusions: super::SnapExclusions::default(),
            },
            &policy,
            super::SnapScope {
                tracks: self.profile.snap_scope.into(),
                ..Default::default()
            },
            Some(&visibility),
            |_| true,
        );
        Ok(crate::interaction::geometry::round_tick(result.time))
    }

    #[cfg(feature = "nle")]
    fn try_razor_split(
        &self,
        doc: &TimelineDoc,
        target: Option<(TrackId, ClipId)>,
        pointer: Point,
        modifiers: Modifiers,
        outcome: &mut InputOutcome,
    ) -> PlanResult<()> {
        if !self.capabilities.contains(Caps::CLIP_EDIT) {
            return Ok(());
        }
        let at = self.snapped_razor_tick(doc, pointer, modifiers)?;
        if modifiers.shift {
            if !self
                .viewport
                .pane_y_ranges()
                .dopesheet
                .is_some_and(|p| super::in_pane(pointer.1, p))
            {
                return Ok(());
            }
            let mut clips = Vec::new();
            for (t, entry) in self.geometry(doc).rows() {
                if !matches!(entry.kind(), TrackKind::Clip(_)) || !editable(doc, t) {
                    continue;
                }
                let Ok(track_clips) = doc.clip_track(t) else {
                    continue;
                };
                for &cid in track_clips.clips() {
                    let Some(range) = doc.clip(cid).and_then(|c| c.range().ok()) else {
                        continue;
                    };
                    if at > range.start() && at < range.end() {
                        clips.push(cid);
                    }
                }
            }
            if !clips.is_empty()
                && let crate::nle::PlanOutcome::Changed(plan) =
                    crate::nle::plan_split_selection(doc, &clips, at, self.profile.nle_options)?
            {
                outcome.pending_action = Some(PendingAction::Timeline {
                    plan,
                    required_capabilities: Caps::CLIP_EDIT,
                    kind: super::CommitKind::Edited,
                    label: "Razor split all tracks",
                });
            }
            return Ok(());
        }
        let Some((track, clip)) = target else {
            return Ok(());
        };
        if !editable(doc, track) {
            return Ok(());
        }
        let Some(clip_range) = doc.clip(clip).and_then(|data| data.range().ok()) else {
            return Ok(());
        };
        if at <= clip_range.start() || at >= clip_range.end() {
            return Ok(());
        }
        if let crate::nle::PlanOutcome::Changed(plan) =
            crate::nle::plan_split_with_options(doc, clip, at, self.profile.nle_options)?
        {
            outcome.pending_action = Some(PendingAction::Timeline {
                plan,
                required_capabilities: Caps::CLIP_EDIT,
                kind: super::CommitKind::Edited,
                label: "Razor split clip",
            });
        }
        Ok(())
    }
}
