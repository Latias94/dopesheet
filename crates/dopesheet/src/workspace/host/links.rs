use super::{
    EditCapabilities, LinkGroupId, MISSING_PANE, MultiViewHost, PaneLinkPolicy, Result, SessionId,
    TickReal, TimelineSession,
};

/// Record only fields actually sent or accepted. A received selection must
/// never acknowledge a pending time-window, collapse or filter change.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct LinkState {
    time: Option<(TickReal, f64)>,
    graph: Option<(f64, f64)>,
    playhead: Option<TickReal>,
    collapse: Option<u64>,
    filter: Option<u64>,
    selection: Option<u64>,
    follow: Option<bool>,
}

impl LinkState {
    pub(super) fn observe_clock(&mut self, playhead: TickReal) {
        self.playhead = Some(playhead);
    }
    fn observe(&mut self, session: &TimelineSession, fields: PaneLinkPolicy) -> PaneLinkPolicy {
        use PaneLinkPolicy as Link;
        let viewport = session.viewport;
        let mut changed = Link::empty();
        macro_rules! observe {
            ($policy:ident, $field:ident, $value:expr) => {
                let next = $value;
                if fields.contains(Link::$policy) && self.$field.replace(next) != Some(next) {
                    changed |= Link::$policy;
                }
            };
        }
        observe!(
            TIME_WINDOW,
            time,
            (viewport.time_min, viewport.time_spanned)
        );
        observe!(GRAPH_Y, graph, (viewport.value_min, viewport.value_max));
        observe!(PLAYHEAD, playhead, session.playback().playhead());
        observe!(COLLAPSE, collapse, session.collapsed_tracks.revision());
        observe!(FILTER, filter, session.track_filter.revision());
        observe!(SELECTION, selection, session.selection.revision());
        observe!(FOLLOW_PREVIEW, follow, session.follow_active_preview);
        changed
    }
}

impl MultiViewHost {
    pub fn set_pane_link(
        &mut self,
        id: SessionId,
        group: Option<LinkGroupId>,
        policy: PaneLinkPolicy,
    ) -> Result<()> {
        let pane = self.panes.get_mut(&id).ok_or(MISSING_PANE)?;
        pane.links = group.map(|group| (group, policy));
        pane.last_link = None;
        pane.link_state = LinkState::default();
        for peer in self
            .panes
            .values_mut()
            .filter(|peer| peer.links.map(|link| link.0) == group)
        {
            peer.link_state = LinkState::default();
        }
        Ok(())
    }

    /// Call after direct session writes. Input dispatch and framing propagate automatically.
    pub fn sync_links(&mut self, origin: SessionId) -> Result<()> {
        if self.contains_pane(origin) {
            self.mirror_shared_playback(origin);
        }
        self.sync_fields(origin, PaneLinkPolicy::all())
    }

    pub(super) fn sync_fields(&mut self, origin: SessionId, fields: PaneLinkPolicy) -> Result<()> {
        if !self.panes.contains_key(&origin) {
            return Err(MISSING_PANE);
        }
        self.sync_known_fields(origin, fields);
        Ok(())
    }

    /// Interrupts conflicting X and/or Y viewport animations on linked peer panes so the
    /// initiating pane's newest user input always takes precedence regardless of `SessionId` order.
    pub(super) fn interrupt_linked_peer_animations(
        &mut self,
        origin: SessionId,
        interrupt_x: bool,
        interrupt_y: bool,
    ) {
        use PaneLinkPolicy as Link;
        if !interrupt_x && !interrupt_y {
            return;
        }
        let Some((group, policy)) = self.panes.get(&origin).and_then(|pane| pane.links) else {
            return;
        };
        let mut mask = Link::empty();
        if interrupt_x && policy.contains(Link::TIME_WINDOW) {
            mask |= Link::TIME_WINDOW;
        }
        if interrupt_y && policy.contains(Link::GRAPH_Y) {
            mask |= Link::GRAPH_Y;
        }
        if mask == Link::empty() {
            return;
        }
        for (&id, pane) in &mut self.panes {
            let Some((target, accept)) = pane.links else {
                continue;
            };
            if id == origin || target != group {
                continue;
            }
            let link = mask & accept;
            if link.contains(Link::TIME_WINDOW) {
                pane.session.interrupt_viewport_x();
            }
            if link.contains(Link::GRAPH_Y) {
                pane.session.interrupt_viewport_y();
            }
        }
    }

    // Publication has already committed. Propagation among existing panes cannot fail.
    pub(super) fn sync_known_fields(&mut self, origin: SessionId, fields: PaneLinkPolicy) {
        self.sync_known_fields_tracking(origin, fields, None);
    }

    pub(super) fn sync_known_fields_tracking(
        &mut self,
        origin: SessionId,
        fields: PaneLinkPolicy,
        mut pushed_time_window: Option<&mut alloc::vec::Vec<SessionId>>,
    ) {
        use PaneLinkPolicy as Link;
        let source = &self.panes[&origin];
        let Some((group, policy)) = source.links else {
            return;
        };
        let session = &source.session;
        let mut baseline = source.link_state;
        let changed = baseline.observe(session, policy & fields);
        if changed == Link::empty() {
            return;
        }
        let viewport = session.viewport;
        let playhead = session.playback().playhead();
        let follow = session.follow_active_preview;
        let source_follow_suspended = session.is_follow_suspended();
        let has_selected = changed.contains(Link::SELECTION);
        let mut selected_scratch = core::mem::take(&mut self.selection_scratch);
        if has_selected {
            selected_scratch.clone_from(&session.selection);
        }
        let collapsed = changed
            .contains(Link::COLLAPSE)
            .then(|| session.collapsed_tracks.clone());
        let filter = changed
            .contains(Link::FILTER)
            .then(|| session.track_filter.clone());

        self.link_rev = self.link_rev.saturating_add(1);
        let stamp = (origin, self.link_rev);
        for (&id, pane) in &mut self.panes {
            let Some((target, accept)) = pane.links else {
                continue;
            };
            let link = changed & accept;
            if id == origin || target != group || link == Link::empty() {
                continue;
            }
            let session = &mut pane.session;
            let mut accepted = Link::empty();
            // A peer can have different canvas dimensions, so validate its own scale.
            let mut candidate = session.viewport;
            if link.contains(Link::TIME_WINDOW) {
                candidate.time_min = viewport.time_min;
                candidate.time_spanned = viewport.time_spanned;
            }
            if link.contains(Link::GRAPH_Y) {
                candidate.value_min = viewport.value_min;
                candidate.value_max = viewport.value_max;
            }
            let axes = link & (Link::TIME_WINDOW | Link::GRAPH_Y);
            if axes != Link::empty() && candidate.validate_for_projection().is_ok() {
                if axes.contains(Link::TIME_WINDOW) {
                    session.interrupt_viewport_x();
                    if source_follow_suspended {
                        session.suspend_follow_if_playing();
                    }
                    if let Some(pushed) = pushed_time_window.as_deref_mut() {
                        pushed.push(id);
                    }
                }
                if axes.contains(Link::GRAPH_Y) {
                    session.interrupt_viewport_y();
                }
                if session.viewport != candidate {
                    session.viewport = candidate;
                    session.clear_hover();
                }
                accepted |= axes;
            }
            if link.contains(Link::PLAYHEAD) {
                accepted |= Link::PLAYHEAD;
                let clock = match pane.clock {
                    crate::ClockBinding::Shared => &mut self.playback,
                    crate::ClockBinding::Group(id) => {
                        &mut self.clocks.get_mut(&id).expect("registered clock").playback
                    }
                    _ => session.playback_mut(),
                };
                if clock.playhead() != playhead {
                    clock.seek(playhead);
                }
            }
            if link.contains(Link::FOLLOW_PREVIEW) {
                accepted |= Link::FOLLOW_PREVIEW;
                session.follow_active_preview = follow;
            }
            let mut rows_changed = false;
            if has_selected
                && link.contains(Link::SELECTION)
                && session
                    .edit_capabilities()
                    .contains(EditCapabilities::SELECTION)
            {
                accepted |= Link::SELECTION;
                if *session.selection != selected_scratch {
                    session.selection.clone_from(&selected_scratch);
                    rows_changed = session.track_filter.selected_only;
                }
            }
            if let Some(collapse) = &collapsed
                && link.contains(Link::COLLAPSE)
            {
                accepted |= Link::COLLAPSE;
                if *session.collapsed_tracks != *collapse {
                    session.collapsed_tracks.clone_from(collapse);
                    session.clear_hover();
                    rows_changed = true;
                }
            }
            if let Some(filter) = &filter
                && link.contains(Link::FILTER)
            {
                accepted |= Link::FILTER;
                if *session.track_filter != *filter {
                    session.track_filter.clone_from(filter);
                    rows_changed = true;
                }
            }
            if rows_changed && session.viewport.validate_for_projection().is_ok() {
                // A peer's externally dirty viewport must never reject a published edit.
                let _ = session.reconcile_viewport(&self.doc);
            }
            if accepted != Link::empty() {
                pane.last_link = Some(stamp);
                pane.link_state.observe(session, accepted);
            }
        }
        if changed.contains(Link::PLAYHEAD) {
            // Visit each member once even when several linked targets share a clock.
            for pane in self.panes.values_mut() {
                if pane
                    .clock_source(&self.playback, &self.clocks)
                    .is_some_and(|clock| clock.revisions() != pane.observed_clock)
                {
                    pane.follow_clock(&self.playback, &self.clocks);
                    pane.link_state
                        .observe_clock(pane.session.playback().playhead());
                }
            }
        }
        self.selection_scratch = selected_scratch;
        if let Some(source) = self.panes.get_mut(&origin) {
            source.last_link = Some(stamp);
            source.link_state = baseline;
        }
    }
}
