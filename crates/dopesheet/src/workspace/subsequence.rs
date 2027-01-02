//! Multi-host sub-sequence navigation workspace.
//!
//! Each registered timeline document owns its own complete [`MultiViewHost`] (including
//! [`crate::HistoryStack`], [`crate::PublicationLog`], [`crate::PendingTransaction`], and
//! per-pane clocks/links). Drilling into or popping out of sub-sequences switches the active
//! slot without swapping document state across hosts, preserving isolation across all four
//! `CommitPolicy × HistoryPolicy` combinations.

use alloc::{collections::BTreeMap, format, string::String, vec::Vec};

use super::{CommitPolicy, HistoryPolicy, MultiViewHost};
use crate::TimeBounds;
use crate::error::{CoreError, Result};
use crate::eval::{
    ChannelSelector, InstancePathId, InstanceSelector, LogicalSubSequenceBinding, ParentTimeMap,
    SubSequenceRef, SubSequenceResolver, compute_child_active_range_for_child,
    map_child_to_parent_detailed, map_parent_to_child_detailed,
};
use crate::id::{ClipId, DocId, PayloadId, PublicationStamp, SessionId, TrackId};
use crate::interaction::{
    BreadcrumbItem, InputOutcome, SeekCause, SubSequenceFrame, SubSequenceNavStack,
    TimelineCommand, TimelineInput, TimelineKey,
};
use crate::model::{TimelineDoc, TrackKind};
use crate::nle::PlanResult;
use crate::time::{Tick, TickRange, TickReal};
use crate::view::Viewport2D;

const MISSING_PANE: CoreError = CoreError::InvalidHandle("timeline pane");

/// One registered document slot in a [`SequenceWorkspace`], owning a complete [`MultiViewHost`],
/// its designated primary pane, and a display name for breadcrumb trails.
#[derive(Debug)]
pub struct SequenceSlot {
    pub host: MultiViewHost,
    pub primary_pane: SessionId,
    pub name: String,
}

impl SequenceSlot {
    fn resolve_pane(&self, preferred: SessionId) -> Option<SessionId> {
        if self.host.contains_pane(preferred) {
            Some(preferred)
        } else if self.host.contains_pane(self.primary_pane) {
            Some(self.primary_pane)
        } else {
            self.host.pane_ids().next()
        }
    }

    fn resolved_primary_pane(&self) -> Option<SessionId> {
        self.resolve_pane(self.primary_pane)
    }
}

/// Outcome returned from [`SequenceWorkspace::dispatch_input`] and
/// [`SequenceWorkspace::execute_command`].
#[derive(Debug, Default)]
pub struct SequenceInputOutcome {
    pub input: InputOutcome,
    /// Set when double-clicking a clip bound to a registered sub-sequence drilled into it.
    pub drilled_into: Option<DocId>,
    /// Set when `PopSubSequence` or `Escape` popped out to a parent document.
    pub popped_to: Option<DocId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct DrillFrameMeta {
    parent_pane: SessionId,
    child_pane: SessionId,
    parent_publication: PublicationStamp,
    saved_parent_context_range: Option<TickRange>,
    pinned_lap: i128,
    reversed_cycle: bool,
    entry_child_playhead: TickReal,
    entry_child_seek_rev: u64,
}

/// Multi-host workspace coordinating nested sub-sequence drill-in, playhead/viewport sync,
/// parent `context_range` dimming, breadcrumb navigation, and [`SubSequenceResolver`] lookups.
#[derive(Debug)]
pub struct SequenceWorkspace {
    slots: BTreeMap<DocId, SequenceSlot>,
    scoped_bindings: BTreeMap<SubSequenceRef, DocId>,
    global_bindings: BTreeMap<PayloadId, DocId>,
    nav: SubSequenceNavStack,
    frame_meta: Vec<DrillFrameMeta>,
    default_commit_policy: CommitPolicy,
    default_history_policy: HistoryPolicy,
    isolated_eval: bool,
}

impl SequenceWorkspace {
    /// Creates a new multi-host sequence workspace rooted at `root_doc`.
    pub fn new(root_doc: TimelineDoc, viewport: Viewport2D) -> Result<Self> {
        let name = format!("Sequence {}", root_doc.doc_id().0);
        Self::with_name(root_doc, name, viewport)
    }

    /// Creates a new multi-host sequence workspace rooted at `root_doc` with an explicit label.
    pub fn with_name(
        root_doc: TimelineDoc,
        root_name: impl Into<String>,
        viewport: Viewport2D,
    ) -> Result<Self> {
        viewport.validate_for_projection()?;
        let mut host = MultiViewHost::from_doc(root_doc)?;
        let primary_pane = host.create_pane(viewport)?;
        let root_doc_id = host.doc().doc_id();
        let name = root_name.into();
        let nav = SubSequenceNavStack::new(root_doc_id, name.clone());
        let mut slots = BTreeMap::new();
        slots.insert(
            root_doc_id,
            SequenceSlot {
                host,
                primary_pane,
                name,
            },
        );
        Ok(Self {
            slots,
            scoped_bindings: BTreeMap::new(),
            global_bindings: BTreeMap::new(),
            nav,
            frame_meta: Vec::new(),
            default_commit_policy: CommitPolicy::default(),
            default_history_policy: HistoryPolicy::default(),
            isolated_eval: false,
        })
    }

    /// Creates a workspace from a pre-configured root [`MultiViewHost`]. If `host` has no panes,
    /// a default pane is created automatically.
    pub fn from_root_host(mut host: MultiViewHost, root_name: impl Into<String>) -> Result<Self> {
        let first_pane = host.pane_ids().next();
        let primary_pane = match first_pane {
            Some(id) => id,
            None => host.create_pane(Viewport2D::default())?,
        };
        let root_doc_id = host.doc().doc_id();
        let default_commit_policy = host.commit_policy();
        let default_history_policy = host.history_policy();
        let name = root_name.into();
        let nav = SubSequenceNavStack::new(root_doc_id, name.clone());
        let mut slots = BTreeMap::new();
        slots.insert(
            root_doc_id,
            SequenceSlot {
                host,
                primary_pane,
                name,
            },
        );
        Ok(Self {
            slots,
            scoped_bindings: BTreeMap::new(),
            global_bindings: BTreeMap::new(),
            nav,
            frame_meta: Vec::new(),
            default_commit_policy,
            default_history_policy,
            isolated_eval: false,
        })
    }

    /// Registers a pre-configured [`MultiViewHost`] as a sequence document slot.
    /// Creates a default pane if `host` currently has none.
    pub fn register_document(&mut self, host: MultiViewHost) -> Result<DocId> {
        let name = format!("Sequence {}", host.doc().doc_id().0);
        self.register_document_named(host, name)
    }

    /// Registers a pre-configured [`MultiViewHost`] with an explicit breadcrumb display name.
    pub fn register_document_named(
        &mut self,
        mut host: MultiViewHost,
        name: impl Into<String>,
    ) -> Result<DocId> {
        let doc_id = host.doc().doc_id();
        if self.nav.contains_doc(doc_id) {
            return Err(CoreError::EditRejected(
                "cannot replace active or ancestor sequence document",
            ));
        }
        let first_pane = host.pane_ids().next();
        let primary_pane = match first_pane {
            Some(id) => id,
            None => host.create_pane(Viewport2D::default())?,
        };
        self.slots.insert(
            doc_id,
            SequenceSlot {
                host,
                primary_pane,
                name: name.into(),
            },
        );
        Ok(doc_id)
    }

    /// Alias of [`Self::register_document_named`].
    pub fn register_doc(&mut self, host: MultiViewHost, name: impl Into<String>) -> Result<DocId> {
        self.register_document_named(host, name)
    }

    /// Wraps `doc` in a new [`MultiViewHost`] with one primary pane using `viewport` and the
    /// workspace's current default commit/history policies.
    pub fn add_document(&mut self, doc: TimelineDoc, viewport: Viewport2D) -> Result<DocId> {
        let name = format!("Sequence {}", doc.doc_id().0);
        self.add_document_named(doc, name, viewport)
    }

    /// Wraps `doc` in a new [`MultiViewHost`] with an explicit breadcrumb display name.
    pub fn add_document_named(
        &mut self,
        doc: TimelineDoc,
        name: impl Into<String>,
        viewport: Viewport2D,
    ) -> Result<DocId> {
        viewport.validate_for_projection()?;
        let doc_id = doc.doc_id();
        if self.nav.contains_doc(doc_id) {
            return Err(CoreError::EditRejected(
                "cannot replace active or ancestor sequence document",
            ));
        }
        let mut host = MultiViewHost::from_doc(doc)?;
        host.set_commit_policy(self.default_commit_policy);
        host.set_history_policy(self.default_history_policy);
        let primary_pane = host.create_pane(viewport)?;
        self.slots.insert(
            doc_id,
            SequenceSlot {
                host,
                primary_pane,
                name: name.into(),
            },
        );
        Ok(doc_id)
    }

    /// Removes a registered document slot. Rejects removing the root document or any document
    /// currently on the active drill-in stack.
    pub fn remove_doc(&mut self, doc_id: DocId) -> Result<Option<SequenceSlot>> {
        if self.nav.contains_doc(doc_id) {
            return Err(CoreError::EditRejected(
                "cannot remove active or ancestor sequence document",
            ));
        }
        Ok(self.slots.remove(&doc_id))
    }

    /// Registers a global [`PayloadId`] -> child [`DocId`] sub-sequence binding.
    pub fn register_subsequence_binding(&mut self, payload: PayloadId, child_doc_id: DocId) {
        self.global_bindings.insert(payload, child_doc_id);
    }

    /// Removes a global [`PayloadId`] sub-sequence binding.
    pub fn unregister_subsequence_binding(&mut self, payload: PayloadId) -> Option<DocId> {
        self.global_bindings.remove(&payload)
    }

    /// Registers a document-scoped [`SubSequenceRef`] -> child [`DocId`] binding, taking
    /// precedence over global payload bindings for that `(scope_doc_id, target_key)` pair.
    pub fn bind_subsequence(&mut self, reference: SubSequenceRef, child_doc_id: DocId) {
        self.scoped_bindings.insert(reference, child_doc_id);
    }

    /// Removes a document-scoped [`SubSequenceRef`] binding.
    pub fn unbind_subsequence(&mut self, reference: SubSequenceRef) -> Option<DocId> {
        self.scoped_bindings.remove(&reference)
    }

    /// Resolves `(scope_doc_id, payload)` against scoped bindings first, then global bindings.
    pub fn resolve_binding(&self, scope_doc_id: DocId, payload: PayloadId) -> Option<DocId> {
        self.scoped_bindings
            .get(&SubSequenceRef {
                scope_doc_id,
                target_key: payload,
            })
            .copied()
            .or_else(|| self.global_bindings.get(&payload).copied())
    }

    /// Returns all sub-sequence references whose target [`DocId`] is not currently registered.
    pub fn missing_references(&self) -> Vec<(SubSequenceRef, DocId)> {
        let mut missing = Vec::new();
        for (&reference, &target_doc) in &self.scoped_bindings {
            if !self.slots.contains_key(&target_doc) {
                missing.push((reference, target_doc));
            }
        }
        for (&scope_doc_id, slot) in &self.slots {
            let doc = slot.host.doc();
            for (_, entry) in doc.tracks() {
                if let TrackKind::Clip(clip_track) = entry.kind() {
                    for &clip_id in clip_track.clips() {
                        let Some(clip) = doc.clip(clip_id) else {
                            continue;
                        };
                        let reference = SubSequenceRef {
                            scope_doc_id,
                            target_key: clip.payload,
                        };
                        if self.scoped_bindings.contains_key(&reference) {
                            continue;
                        }
                        if let Some(&target_doc) = self.global_bindings.get(&clip.payload)
                            && !self.slots.contains_key(&target_doc)
                            && !missing.iter().any(|&(r, _)| r == reference)
                        {
                            missing.push((reference, target_doc));
                        }
                    }
                }
            }
        }
        missing
    }

    pub const fn root_doc_id(&self) -> DocId {
        self.nav.root_doc_id()
    }

    pub fn active_doc_id(&self) -> DocId {
        self.nav.current_doc_id()
    }

    pub fn active_primary_pane(&self) -> SessionId {
        let doc_id = self.active_doc_id();
        self.primary_pane(doc_id)
            .expect("active sequence slot has a primary pane")
    }

    pub fn primary_pane(&self, doc_id: DocId) -> Option<SessionId> {
        self.slots.get(&doc_id)?.resolved_primary_pane()
    }

    pub fn active_host(&self) -> &MultiViewHost {
        let doc_id = self.active_doc_id();
        &self
            .slots
            .get(&doc_id)
            .expect("active sequence slot exists")
            .host
    }

    pub fn active_host_mut(&mut self) -> &mut MultiViewHost {
        let doc_id = self.active_doc_id();
        &mut self
            .slots
            .get_mut(&doc_id)
            .expect("active sequence slot exists")
            .host
    }

    pub fn host(&self, doc_id: DocId) -> Option<&MultiViewHost> {
        self.slots.get(&doc_id).map(|slot| &slot.host)
    }

    pub fn host_mut(&mut self, doc_id: DocId) -> Option<&mut MultiViewHost> {
        self.slots.get_mut(&doc_id).map(|slot| &mut slot.host)
    }

    pub fn slot(&self, doc_id: DocId) -> Option<&SequenceSlot> {
        self.slots.get(&doc_id)
    }

    pub fn slot_mut(&mut self, doc_id: DocId) -> Option<&mut SequenceSlot> {
        self.slots.get_mut(&doc_id)
    }

    pub fn doc_ids(&self) -> impl ExactSizeIterator<Item = DocId> + '_ {
        self.slots.keys().copied()
    }

    pub fn doc_count(&self) -> usize {
        self.slots.len()
    }

    pub fn breadcrumbs(&self) -> Vec<BreadcrumbItem> {
        self.nav.breadcrumbs()
    }

    pub fn depth(&self) -> usize {
        self.nav.depth()
    }

    pub const fn nav_stack(&self) -> &SubSequenceNavStack {
        &self.nav
    }

    pub const fn isolated_eval(&self) -> bool {
        self.isolated_eval
    }

    pub fn set_isolated_eval(&mut self, isolated: bool) {
        self.isolated_eval = isolated;
    }

    /// Sets [`CommitPolicy`] across every registered host and updates the default for future
    /// documents created via [`Self::add_document`].
    pub fn set_commit_policy_all(&mut self, policy: CommitPolicy) {
        self.default_commit_policy = policy;
        for slot in self.slots.values_mut() {
            slot.host.set_commit_policy(policy);
        }
    }

    /// Sets [`HistoryPolicy`] across every registered host and updates the default for future
    /// documents created via [`Self::add_document`].
    pub fn set_history_policy_all(&mut self, policy: HistoryPolicy) {
        self.default_history_policy = policy;
        for slot in self.slots.values_mut() {
            slot.host.set_history_policy(policy);
        }
    }

    /// Maps a root-document timestamp down through the active drill-in stack into the current
    /// sequence's timebase.
    pub fn map_root_to_current(&self, root_time: TickReal) -> Option<TickReal> {
        self.nav
            .map_root_to_current(root_time, |id| self.host(id).map(MultiViewHost::doc))
    }

    /// Maps a timestamp in the current sequence back up through the active drill-in stack into
    /// root-document time.
    pub fn map_current_to_root(&self, current_time: TickReal) -> Option<TickReal> {
        self.nav
            .map_current_to_root(current_time, |id| self.host(id).map(MultiViewHost::doc))
    }

    fn ensure_host_idle(host: &MultiViewHost, action: &'static str) -> Result<()> {
        if host.pending_transaction().is_some() {
            return Err(CoreError::EditRejected(action));
        }
        for id in host.pane_ids() {
            if host
                .pane(id)
                .is_some_and(|pane| pane.session().has_active_mutation())
            {
                return Err(CoreError::EditRejected(action));
            }
        }
        Ok(())
    }

    /// Drills into the sub-sequence bound to `(track, clip)` on the currently active document.
    ///
    /// Rejects when the active host has an unapproved pending transaction or active mutating
    /// gesture, when the clip has no registered target document, on cycles, or beyond max depth.
    pub fn drill_into_clip(
        &mut self,
        pane: SessionId,
        track: TrackId,
        clip: ClipId,
    ) -> Result<DocId> {
        let parent_doc_id = self.active_doc_id();
        {
            let parent_host = self.active_host();
            Self::ensure_host_idle(
                parent_host,
                "cannot drill into sub-sequence while edit or approval is active",
            )?;
            if !parent_host.contains_pane(pane) {
                return Err(MISSING_PANE);
            }
        }

        // Reconcile any direct external edits on the parent doc and cancel benign gestures
        // (e.g. marquee/pan) before saving parent viewport/playhead.
        self.active_host_mut().reconcile_external_doc_edit()?;
        if self
            .active_host()
            .pane(pane)
            .ok_or(MISSING_PANE)?
            .session()
            .active_gesture()
            .is_some()
        {
            self.active_host_mut().cancel_gesture(pane)?;
        }

        // Resolve and validate clip & target child document before mutating any state.
        let (
            child_doc_id,
            parent_publication,
            saved_parent_viewport,
            saved_parent_playhead,
            saved_parent_context_range,
            clip_payload,
        ) = {
            let parent_host = self.active_host();
            let parent_doc = parent_host.doc();
            if parent_doc.clip_owner(clip) != Some(track) {
                return Err(CoreError::InvalidHandle("clip"));
            }
            let clip_data = parent_doc
                .clip(clip)
                .ok_or(CoreError::InvalidHandle("clip"))?;
            let child_doc_id = self
                .resolve_binding(parent_doc_id, clip_data.payload)
                .ok_or(CoreError::InvalidHandle("sub-sequence binding"))?;
            let parent_session = parent_host.pane(pane).ok_or(MISSING_PANE)?.session();
            (
                child_doc_id,
                parent_doc.publication_stamp(),
                parent_session.viewport,
                parent_session.playback().playhead(),
                parent_session.context_range(),
                clip_data.payload,
            )
        };

        if self.nav.contains_doc(child_doc_id) {
            return Err(CoreError::CycleDetected);
        }
        if self.nav.depth() >= self.nav.max_depth() {
            return Err(CoreError::CapacityExceeded {
                required: self.nav.depth() + 1,
                available: self.nav.max_depth(),
            });
        }
        {
            let child_slot = self
                .slots
                .get(&child_doc_id)
                .ok_or(CoreError::InvalidHandle("sub-sequence document"))?;
            Self::ensure_host_idle(
                &child_slot.host,
                "cannot drill into sub-sequence with pending edit or approval",
            )?;
        }

        let (child_pane, child_label, mapped, active_range) = {
            let parent_doc = self.slots[&parent_doc_id].host.doc();
            let child_slot = &self.slots[&child_doc_id];
            let child_doc = child_slot.host.doc();
            let clip_data = parent_doc
                .clip(clip)
                .ok_or(CoreError::InvalidHandle("clip"))?;
            let child_pane = child_slot.resolved_primary_pane().ok_or(MISSING_PANE)?;
            let mapped = map_parent_to_child_detailed(
                parent_doc,
                Some(child_doc),
                clip_data,
                saved_parent_playhead,
            );
            let active_range =
                compute_child_active_range_for_child(parent_doc, Some(child_doc), clip_data);
            (child_pane, child_slot.name.clone(), mapped, active_range)
        };

        let parent_path = self.nav.current_frame().map_or_else(
            || InstancePathId::new(self.nav.root_doc_id()),
            |frame| frame.instance_path,
        );
        let instance_path = parent_path
            .try_child(clip)
            .ok_or(CoreError::CapacityExceeded {
                required: self.nav.depth() + 1,
                available: self.nav.max_depth(),
            })?;
        let frame = SubSequenceFrame {
            parent_doc_id,
            parent_track_id: track,
            clip_id: clip,
            binding: LogicalSubSequenceBinding {
                instance: InstanceSelector::Asset(SubSequenceRef {
                    scope_doc_id: parent_doc_id,
                    target_key: clip_payload,
                }),
                channel: ChannelSelector::LegacyTrack(track),
                output_slot: 0,
            },
            child_doc_id,
            instance_path,
            active_range,
            saved_parent_viewport,
            saved_parent_playhead,
            label: child_label,
        };
        self.nav.push(frame)?;

        let (pinned_lap, reversed_cycle, target_child_playhead) = match mapped {
            Some(m) => (m.lap, m.reversed_cycle, m.child_time),
            None => (0, false, TickReal::ZERO),
        };

        let (entry_child_playhead, entry_child_seek_rev) = {
            let child_host = &mut self
                .slots
                .get_mut(&child_doc_id)
                .expect("validated child slot")
                .host;
            child_host.reconcile_external_doc_edit()?;
            child_host.set_context_range(child_pane, active_range)?;
            let _ = child_host.seek_with_cause(
                child_pane,
                target_child_playhead,
                SeekCause::Programmatic,
            )?;
            if let Some(range) = active_range
                && !range.is_empty()
            {
                frame_active_range(child_host, child_pane, range);
            }
            let session = child_host.pane(child_pane).ok_or(MISSING_PANE)?.session();
            (
                session.playback().playhead(),
                session.transport_revisions().seek,
            )
        };

        self.frame_meta.push(DrillFrameMeta {
            parent_pane: pane,
            child_pane,
            parent_publication,
            saved_parent_context_range,
            pinned_lap,
            reversed_cycle,
            entry_child_playhead,
            entry_child_seek_rev,
        });

        Ok(child_doc_id)
    }

    /// Pops one level out of the current sub-sequence back to its parent document.
    ///
    /// Rejects if the active child host has an unapproved pending transaction or active mutating
    /// gesture. Restores exact `saved_parent_playhead` (zero drift) when the child playhead did
    /// not move, or maps the moved child playhead back via [`map_child_to_parent_detailed`].
    pub fn pop_subsequence(&mut self) -> Result<Option<DocId>> {
        if self.nav.is_root() {
            return Ok(None);
        }
        Self::ensure_host_idle(
            self.active_host(),
            "cannot pop sub-sequence while edit or approval is active",
        )?;

        let frame = self
            .nav
            .current_frame()
            .expect("non-root nav stack has top frame")
            .clone();
        let meta = self
            .frame_meta
            .last()
            .expect("frame_meta matches nav depth")
            .clone();

        let (child_pane, child_moved, child_playhead) = {
            let child_slot = &self.slots[&frame.child_doc_id];
            let child_pane = child_slot
                .resolve_pane(meta.child_pane)
                .ok_or(MISSING_PANE)?;
            let session = child_slot
                .host
                .pane(child_pane)
                .ok_or(MISSING_PANE)?
                .session();
            let playhead = session.playback().playhead();
            let seek_rev = session.transport_revisions().seek;
            let moved =
                playhead != meta.entry_child_playhead || seek_rev != meta.entry_child_seek_rev;
            (child_pane, moved, playhead)
        };

        let restored_parent_playhead = if child_moved {
            let parent_doc = self.slots[&frame.parent_doc_id].host.doc();
            let child_doc = self.slots[&frame.child_doc_id].host.doc();
            parent_doc
                .clip(frame.clip_id)
                .and_then(|clip| {
                    map_child_to_parent_detailed(
                        parent_doc,
                        Some(child_doc),
                        clip,
                        child_playhead,
                        Some((meta.pinned_lap, meta.reversed_cycle)),
                        Some(frame.saved_parent_playhead),
                    )
                    .or_else(|| {
                        map_child_to_parent_detailed(
                            parent_doc,
                            Some(child_doc),
                            clip,
                            child_playhead,
                            None,
                            Some(frame.saved_parent_playhead),
                        )
                    })
                    .map(ParentTimeMap::time)
                })
                .unwrap_or(frame.saved_parent_playhead)
        } else {
            frame.saved_parent_playhead
        };

        // Cancel any benign gesture on child and clear its dimmed context curtains.
        {
            let child_host = &mut self
                .slots
                .get_mut(&frame.child_doc_id)
                .expect("active child slot")
                .host;
            if child_host
                .pane(child_pane)
                .is_some_and(|p| p.session().active_gesture().is_some())
            {
                let _ = child_host.cancel_gesture(child_pane);
            }
            let _ = child_host.set_context_range(child_pane, None);
        }

        self.nav.pop();
        self.frame_meta.pop();

        // Restore parent viewport, context range, and playhead.
        let parent_slot = self
            .slots
            .get_mut(&frame.parent_doc_id)
            .expect("parent slot exists");
        if let Some(parent_pane) = parent_slot.resolve_pane(meta.parent_pane) {
            let parent_host = &mut parent_slot.host;
            let _ = parent_host.reconcile_external_doc_edit();
            let _ = parent_host.set_context_range(parent_pane, meta.saved_parent_context_range);
            let _ =
                parent_host.mutate_viewport(parent_pane, |vp| *vp = frame.saved_parent_viewport);
            let current_parent_playhead = parent_host
                .pane(parent_pane)
                .map(|p| p.session().playback().playhead());
            if current_parent_playhead != Some(restored_parent_playhead) {
                let _ = parent_host.seek_with_cause(
                    parent_pane,
                    restored_parent_playhead,
                    SeekCause::Programmatic,
                );
            }
        }

        Ok(Some(frame.parent_doc_id))
    }

    /// Pops frames down to `depth` (`0` returns to the root document), returning the number of
    /// levels popped.
    pub fn pop_to_depth(&mut self, depth: usize) -> Result<usize> {
        if depth >= self.nav.depth() {
            return Ok(0);
        }
        Self::ensure_host_idle(
            self.active_host(),
            "cannot pop sub-sequence while edit or approval is active",
        )?;
        let mut popped = 0usize;
        while self.nav.depth() > depth {
            self.pop_subsequence()?;
            popped += 1;
        }
        Ok(popped)
    }

    /// Executes a high-level command on `pane` in the active host, intercepting
    /// [`TimelineCommand::PopSubSequence`] when drilled into a sub-sequence.
    pub fn execute_command(
        &mut self,
        pane: SessionId,
        command: TimelineCommand,
    ) -> PlanResult<SequenceInputOutcome> {
        if command == TimelineCommand::PopSubSequence {
            if self.depth() == 0 {
                let input = self.active_host_mut().execute_command(pane, command)?;
                return Ok(SequenceInputOutcome {
                    input,
                    drilled_into: None,
                    popped_to: None,
                });
            }
            let has_gesture = self
                .active_host()
                .pane(pane)
                .ok_or(MISSING_PANE)?
                .session()
                .active_gesture()
                .is_some();
            if !has_gesture {
                let popped_to = self.pop_subsequence()?;
                return Ok(SequenceInputOutcome {
                    input: InputOutcome {
                        consumed: popped_to.is_some(),
                        needs_redraw: popped_to.is_some(),
                        ..InputOutcome::default()
                    },
                    drilled_into: None,
                    popped_to,
                });
            }
        }
        let input = self.active_host_mut().execute_command(pane, command)?;
        Ok(SequenceInputOutcome {
            input,
            drilled_into: None,
            popped_to: None,
        })
    }

    /// Dispatches input to `pane` on the active host.
    ///
    /// - Intercepts `PopSubSequence` (or unmodified `Escape` when `depth() > 0`, no pending
    ///   external transaction exists, and `pane` has no active gesture) to pop back to the parent.
    /// - Automatically drills into a registered child sub-sequence when double-clicking a bound
    ///   clip (`outcome.activated_clip`), unless an unapproved pending transaction blocks drill-in.
    pub fn dispatch_input(
        &mut self,
        pane: SessionId,
        input: TimelineInput,
    ) -> PlanResult<SequenceInputOutcome> {
        if let TimelineInput::KeyDown { key, modifiers } = input {
            let active_host = self.active_host();
            let session = active_host.pane(pane).ok_or(MISSING_PANE)?.session();
            let has_gesture = session.active_gesture().is_some();
            let has_pending = active_host.pending_transaction().is_some();
            let mapped_pop =
                session.key_map.resolve(key, modifiers) == Some(TimelineCommand::PopSubSequence);
            let bare_escape = key == TimelineKey::Escape
                && !modifiers.shift
                && !modifiers.ctrl
                && !modifiers.alt
                && !modifiers.command;

            if mapped_pop && self.depth() > 0 && !has_gesture {
                let popped_to = self.pop_subsequence()?;
                return Ok(SequenceInputOutcome {
                    input: InputOutcome {
                        consumed: popped_to.is_some(),
                        needs_redraw: popped_to.is_some(),
                        ..InputOutcome::default()
                    },
                    drilled_into: None,
                    popped_to,
                });
            }
            if bare_escape && self.depth() > 0 && !has_gesture && !has_pending {
                let popped_to = self.pop_subsequence()?;
                return Ok(SequenceInputOutcome {
                    input: InputOutcome {
                        consumed: popped_to.is_some(),
                        needs_redraw: popped_to.is_some(),
                        ..InputOutcome::default()
                    },
                    drilled_into: None,
                    popped_to,
                });
            }
        }

        let outcome = self.active_host_mut().dispatch_input(pane, input)?;
        let mut drilled_into = None;
        if let Some((track, clip, payload)) = outcome.activated_clip {
            let scope_doc = self.active_doc_id();
            if let Some(child_doc_id) = self.resolve_binding(scope_doc, payload)
                && self.slots.contains_key(&child_doc_id)
                && self.active_host().pending_transaction().is_none()
            {
                drilled_into = Some(self.drill_into_clip(pane, track, clip)?);
            }
        }
        Ok(SequenceInputOutcome {
            input: outcome,
            drilled_into,
            popped_to: None,
        })
    }
}

impl SubSequenceResolver for SequenceWorkspace {
    fn resolve(&self, reference: SubSequenceRef) -> Option<&TimelineDoc> {
        let doc_id = self.resolve_binding(reference.scope_doc_id, reference.target_key)?;
        self.slots.get(&doc_id).map(|slot| slot.host.doc())
    }
}

fn frame_active_range(host: &mut MultiViewHost, pane: SessionId, range: TickRange) {
    let dur = i128::from(range.duration().0);
    if dur <= 0 {
        return;
    }
    let pad = (dur / 10).max(1);
    let min_tick = i128::from(range.start().0)
        .saturating_sub(pad)
        .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
    let max_tick = i128::from(range.end().0)
        .saturating_add(pad)
        .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
    if max_tick > min_tick {
        let _ = host.set_time_window(
            pane,
            TimeBounds::new(
                TickReal::from_tick(Tick(min_tick)),
                TickReal::from_tick(Tick(max_tick)),
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HistoryLimits;
    use crate::curve::{Interpolation, KeyTangent};
    use crate::interaction::{Modifiers, PointerButton};
    use crate::model::{Clip, ClipLoopMode, ClipTimeWarp, ClipTrack, CurveKey, CurveTrack};
    use crate::time::{FLICKS_PER_SECOND, FrameRate, Timebase};
    use crate::transaction::{EditDelta, EditOp};
    use alloc::vec;

    fn tr(start: i64, end: i64) -> TickRange {
        TickRange::try_new(Tick(start), Tick(end - start)).unwrap()
    }

    fn test_viewport(span: f64) -> Viewport2D {
        Viewport2D {
            time_min: TickReal::ZERO,
            time_spanned: span,
            value_min: -2.0,
            value_max: 2.0,
            canvas_px: (800.0, 300.0),
            ..Viewport2D::default()
        }
    }

    struct ThreeLevelFixture {
        ws: SequenceWorkspace,
        root_id: DocId,
        mid_id: DocId,
        leaf_id: DocId,
        root_track: TrackId,
        root_clip: ClipId,
        mid_clip_track: TrackId,
        mid_clip: ClipId,
        leaf_curve_track: TrackId,
        leaf_key: crate::KeyId,
    }

    fn build_three_level_fixture(
        commit_policy: CommitPolicy,
        history_policy: HistoryPolicy,
    ) -> ThreeLevelFixture {
        // Root at 705.6 MHz (default Flicks), containing a PingPong looped clip referencing Mid.
        let mut root = TimelineDoc::new(DocId(1));
        let root_track = root
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let mut c_root = Clip::new(
            tr(0, 3 * FLICKS_PER_SECOND),
            Tick(0),
            FrameRate::default(),
            PayloadId(100),
        )
        .unwrap();
        c_root.available_range = Some(tr(0, FLICKS_PER_SECOND));
        c_root.loop_mode = ClipLoopMode::PingPong;
        let root_clip = root.add_clip(root_track, c_root).unwrap();

        let tempo_48k = crate::time::TempoMap::try_new(
            48_000,
            crate::time::TempoMap::default().points().to_vec(),
        )
        .unwrap();
        let timebase_48k = Timebase {
            ticks_per_second: 48_000,
            frame_rate: FrameRate::FPS_24,
            tempo_map: tempo_48k,
            ..Timebase::default()
        };

        // Mid at 48 kHz, containing a 2x linear-warped clip referencing Leaf.
        let mut mid = TimelineDoc::new(DocId(2));
        mid.set_timebase(timebase_48k.clone()).unwrap();
        let mid_clip_track = mid
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let mut c_mid = Clip::new(
            tr(10_000, 34_000),
            Tick(2_000),
            FrameRate::FPS_24,
            PayloadId(200),
        )
        .unwrap();
        c_mid.time_warp = ClipTimeWarp::Linear(2.0);
        let mid_clip = mid.add_clip(mid_clip_track, c_mid).unwrap();

        // Leaf at 48 kHz with a scalar curve track for isolated edit & history tests.
        let mut leaf = TimelineDoc::new(DocId(3));
        leaf.set_timebase(timebase_48k).unwrap();
        let mut curve = CurveTrack::default();
        let leaf_key = curve
            .insert_key(CurveKey::new(
                Tick(10_000),
                1.0,
                KeyTangent {
                    interpolation: Interpolation::Linear,
                    ..Default::default()
                },
            ))
            .unwrap();
        let leaf_curve_track = leaf.add_track(None, TrackKind::Curve(curve)).unwrap();

        let mut ws = SequenceWorkspace::with_name(
            root,
            "RootSeq",
            test_viewport((FLICKS_PER_SECOND * 4) as f64),
        )
        .unwrap();
        ws.add_document_named(mid, "MidShot", test_viewport(48_000.0))
            .unwrap();
        ws.add_document_named(leaf, "LeafRig", test_viewport(60_000.0))
            .unwrap();
        ws.register_subsequence_binding(PayloadId(100), DocId(2));
        ws.register_subsequence_binding(PayloadId(200), DocId(3));
        ws.set_commit_policy_all(commit_policy);
        ws.set_history_policy_all(history_policy);

        ThreeLevelFixture {
            ws,
            root_id: DocId(1),
            mid_id: DocId(2),
            leaf_id: DocId(3),
            root_track,
            root_clip,
            mid_clip_track,
            mid_clip,
            leaf_curve_track,
            leaf_key,
        }
    }

    fn run_policy_combo_suite(commit_policy: CommitPolicy, history_policy: HistoryPolicy) {
        let mut fx = build_three_level_fixture(commit_policy, history_policy);
        let root_pane = fx.ws.active_primary_pane();

        // Set a non-integer fractional root playhead inside PingPong lap 1 (reversed half: 1.25s -> 0.75s in 48kHz = 36,000 ticks).
        let exact_root_playhead =
            TickReal::from_tick(Tick(FLICKS_PER_SECOND + FLICKS_PER_SECOND / 4))
                .checked_add(TickReal(12345))
                .unwrap();
        fx.ws
            .active_host_mut()
            .seek_with_cause(root_pane, exact_root_playhead, SeekCause::Scrub)
            .unwrap();
        let saved_root_vp = fx
            .ws
            .active_host()
            .pane(root_pane)
            .unwrap()
            .session()
            .viewport;

        // 1. Double-click clip body in root -> automatic drill-in to Mid!
        let snap = fx.ws.active_host_mut().rebuild_snapshot(root_pane).unwrap();
        let c_rect = snap.clips[0];
        let dbl_px = (f32::midpoint(c_rect.x0, c_rect.x1), c_rect.row_y + 4.0);
        let dbl_out = fx
            .ws
            .dispatch_input(
                root_pane,
                TimelineInput::PointerDoubleClick {
                    button: PointerButton::Primary,
                    pointer_px: dbl_px,
                    modifiers: Modifiers::default(),
                },
            )
            .unwrap();
        assert_eq!(dbl_out.drilled_into, Some(fx.mid_id));
        assert_eq!(fx.ws.active_doc_id(), fx.mid_id);
        assert_eq!(fx.ws.depth(), 1);
        assert_eq!(fx.ws.breadcrumbs().len(), 2);
        assert_eq!(fx.ws.breadcrumbs()[0].label, "RootSeq");
        assert_eq!(fx.ws.breadcrumbs()[1].label, "MidShot");

        // Verify Mid context_range (full 48kHz [0, 48000) due to 3s clip > 1s media) & mapped playhead (~36,000).
        let mid_pane = fx.ws.active_primary_pane();
        assert_eq!(
            fx.ws.active_host().context_range(mid_pane).unwrap(),
            Some(tr(0, 48_000))
        );
        let mid_ph = fx
            .ws
            .active_host()
            .pane(mid_pane)
            .unwrap()
            .session()
            .playback()
            .playhead();
        assert!(mid_ph.0.abs_diff(TickReal::from_tick(Tick(36_000)).0) < (1_u128 << 52));

        // 2. Pop without moving Mid playhead -> EXACT zero-drift restoration of fractional root playhead!
        let pop_out = fx
            .ws
            .execute_command(mid_pane, TimelineCommand::PopSubSequence)
            .unwrap();
        assert_eq!(pop_out.popped_to, Some(fx.root_id));
        assert!(pop_out.input.consumed);
        assert_eq!(fx.ws.depth(), 0);
        assert_eq!(
            fx.ws
                .active_host()
                .pane(root_pane)
                .unwrap()
                .session()
                .playback()
                .playhead(),
            exact_root_playhead
        );
        assert_eq!(
            fx.ws
                .active_host()
                .pane(root_pane)
                .unwrap()
                .session()
                .viewport,
            saved_root_vp
        );
        // Child's context_range was cleared on pop.
        assert_eq!(
            fx.ws
                .host(fx.mid_id)
                .unwrap()
                .context_range(mid_pane)
                .unwrap(),
            None
        );

        // 3. Drill 2 levels deep: Root -> Mid -> Leaf.
        fx.ws
            .drill_into_clip(root_pane, fx.root_track, fx.root_clip)
            .unwrap();
        let mid_pane = fx.ws.active_primary_pane();
        // Move Mid playhead to 20,000 (inside Mid clip [10_000, 34_000), 2x warp -> Leaf 2_000 + 20_000 = 22_000).
        fx.ws
            .active_host_mut()
            .seek_with_cause(
                mid_pane,
                TickReal::from_tick(Tick(20_000)),
                SeekCause::Scrub,
            )
            .unwrap();
        fx.ws
            .drill_into_clip(mid_pane, fx.mid_clip_track, fx.mid_clip)
            .unwrap();
        assert_eq!(fx.ws.depth(), 2);
        assert_eq!(fx.ws.active_doc_id(), fx.leaf_id);
        let crumbs = fx.ws.breadcrumbs();
        assert_eq!(crumbs.len(), 3);
        assert_eq!(crumbs[2].label, "LeafRig");

        let leaf_pane = fx.ws.active_primary_pane();
        // Mid clip [10k, 34k) with source_in=2k and 2x linear -> Leaf active range [2k, 50k).
        assert_eq!(
            fx.ws.active_host().context_range(leaf_pane).unwrap(),
            Some(tr(2_000, 50_000))
        );
        assert_eq!(
            fx.ws
                .active_host()
                .pane(leaf_pane)
                .unwrap()
                .session()
                .playback()
                .playhead(),
            TickReal::from_tick(Tick(22_000))
        );

        // 4. Perform an edit in Leaf and verify External pending blocking + isolated Undo/Redo!
        let parent_root_stamp = fx.ws.host(fx.root_id).unwrap().stamp();
        let parent_mid_stamp = fx.ws.host(fx.mid_id).unwrap().stamp();
        let delta = EditDelta::new(
            fx.ws.active_host().doc(),
            vec![EditOp::UpdateCurveKey {
                track: fx.leaf_curve_track,
                id: fx.leaf_key,
                key: CurveKey::new(
                    Tick(10_000),
                    4.5,
                    KeyTangent {
                        interpolation: Interpolation::Linear,
                        ..Default::default()
                    },
                ),
            }],
        );
        let applied_immediately = fx
            .ws
            .active_host_mut()
            .apply_edit_from(Some(leaf_pane), &delta, "Edit leaf key")
            .unwrap();

        let external_undo_record = match commit_policy {
            CommitPolicy::External => {
                assert!(applied_immediately.is_none());
                assert!(fx.ws.active_host().pending_transaction().is_some());

                // Popping while a pending external transaction exists MUST be rejected!
                assert!(matches!(
                    fx.ws.pop_subsequence(),
                    Err(CoreError::EditRejected(_))
                ));
                assert!(matches!(
                    fx.ws.pop_to_depth(0),
                    Err(CoreError::EditRejected(_))
                ));
                assert!(
                    fx.ws
                        .execute_command(leaf_pane, TimelineCommand::PopSubSequence)
                        .is_err()
                );

                // Bare Escape rejects the pending transaction WITHOUT popping out of Leaf!
                let esc_out = fx
                    .ws
                    .dispatch_input(
                        leaf_pane,
                        TimelineInput::KeyDown {
                            key: TimelineKey::Escape,
                            modifiers: Modifiers::default(),
                        },
                    )
                    .unwrap();
                assert!(esc_out.input.consumed);
                assert_eq!(esc_out.popped_to, None);
                assert_eq!(fx.ws.depth(), 2);
                assert!(fx.ws.active_host().pending_transaction().is_none());

                // Re-apply and accept!
                assert!(
                    fx.ws
                        .active_host_mut()
                        .apply_edit_from(Some(leaf_pane), &delta, "Edit leaf key")
                        .unwrap()
                        .is_none()
                );
                fx.ws
                    .active_host_mut()
                    .accept_pending()
                    .unwrap()
                    .unwrap()
                    .undo
            }
            CommitPolicy::Immediate => {
                assert!(applied_immediately.is_some());
                fx.ws.active_host_mut().take_undo_record()
            }
        };

        assert!(
            (fx.ws
                .active_host()
                .doc()
                .curve_track(fx.leaf_curve_track)
                .unwrap()
                .key(fx.leaf_key)
                .unwrap()
                .value
                - 4.5)
                .abs()
                < 1e-9
        );
        // Parent hosts were completely untouched!
        assert_eq!(fx.ws.host(fx.root_id).unwrap().stamp(), parent_root_stamp);
        assert_eq!(fx.ws.host(fx.mid_id).unwrap().stamp(), parent_mid_stamp);

        // Undo & Redo inside Leaf according to HistoryPolicy.
        match history_policy {
            HistoryPolicy::Internal(_) => {
                assert!(external_undo_record.is_none());
                assert!(fx.ws.active_host().can_undo());
                assert!(!fx.ws.host(fx.root_id).unwrap().can_undo());
                fx.ws.active_host_mut().undo().unwrap();
                if commit_policy == CommitPolicy::External {
                    fx.ws.active_host_mut().accept_pending().unwrap().unwrap();
                }
                assert!(
                    (fx.ws
                        .active_host()
                        .doc()
                        .curve_track(fx.leaf_curve_track)
                        .unwrap()
                        .key(fx.leaf_key)
                        .unwrap()
                        .value
                        - 1.0)
                        .abs()
                        < 1e-9
                );
                fx.ws.active_host_mut().redo().unwrap();
                if commit_policy == CommitPolicy::External {
                    fx.ws.active_host_mut().accept_pending().unwrap().unwrap();
                }
                assert!(
                    (fx.ws
                        .active_host()
                        .doc()
                        .curve_track(fx.leaf_curve_track)
                        .unwrap()
                        .key(fx.leaf_key)
                        .unwrap()
                        .value
                        - 4.5)
                        .abs()
                        < 1e-9
                );
            }
            HistoryPolicy::External => {
                let record = external_undo_record.expect("external undo record");
                let undone = fx.ws.active_host_mut().replay_undo(record).unwrap();
                assert!(
                    (fx.ws
                        .active_host()
                        .doc()
                        .curve_track(fx.leaf_curve_track)
                        .unwrap()
                        .key(fx.leaf_key)
                        .unwrap()
                        .value
                        - 1.0)
                        .abs()
                        < 1e-9
                );
                fx.ws
                    .active_host_mut()
                    .replay_undo(undone.undo.unwrap())
                    .unwrap();
                assert!(
                    (fx.ws
                        .active_host()
                        .doc()
                        .curve_track(fx.leaf_curve_track)
                        .unwrap()
                        .key(fx.leaf_key)
                        .unwrap()
                        .value
                        - 4.5)
                        .abs()
                        < 1e-9
                );
            }
        }

        // 5. Move Leaf playhead to 30,000 -> pop via bare Escape -> Mid maps to 10k + (30k-2k)/2 = 24,000!
        fx.ws
            .active_host_mut()
            .seek_with_cause(
                leaf_pane,
                TickReal::from_tick(Tick(30_000)),
                SeekCause::Scrub,
            )
            .unwrap();
        let esc_pop = fx
            .ws
            .dispatch_input(
                leaf_pane,
                TimelineInput::KeyDown {
                    key: TimelineKey::Escape,
                    modifiers: Modifiers::default(),
                },
            )
            .unwrap();
        assert_eq!(esc_pop.popped_to, Some(fx.mid_id));
        assert_eq!(fx.ws.depth(), 1);
        assert_eq!(
            fx.ws.active_host().context_range(mid_pane).unwrap(),
            Some(tr(0, 48_000))
        );
        assert_eq!(
            fx.ws
                .active_host()
                .pane(mid_pane)
                .unwrap()
                .session()
                .playback()
                .playhead(),
            TickReal::from_tick(Tick(24_000))
        );

        // 6. Verify drill-in is ALSO blocked while External pending tx awaits approval on Mid.
        if commit_policy == CommitPolicy::External {
            let rename = EditDelta::new(
                fx.ws.active_host().doc(),
                vec![EditOp::AddTrack {
                    parent: None,
                    kind: TrackKind::Group,
                }],
            );
            fx.ws
                .active_host_mut()
                .apply_edit_from(Some(mid_pane), &rename, "Add group")
                .unwrap();
            assert!(fx.ws.active_host().pending_transaction().is_some());
            assert!(matches!(
                fx.ws
                    .drill_into_clip(mid_pane, fx.mid_clip_track, fx.mid_clip),
                Err(CoreError::EditRejected(_))
            ));
            // Double-click on Mid clip while pending must NOT drill into Leaf.
            let mid_snap = fx.ws.active_host_mut().rebuild_snapshot(mid_pane).unwrap();
            let mid_rect = mid_snap.clips[0];
            let mid_dbl = fx
                .ws
                .dispatch_input(
                    mid_pane,
                    TimelineInput::PointerDoubleClick {
                        button: PointerButton::Primary,
                        pointer_px: (
                            f32::midpoint(mid_rect.x0, mid_rect.x1),
                            mid_rect.row_y + 4.0,
                        ),
                        modifiers: Modifiers::default(),
                    },
                )
                .unwrap();
            assert_eq!(mid_dbl.drilled_into, None);
            assert_eq!(fx.ws.depth(), 1);
            fx.ws.active_host_mut().reject_pending().unwrap();
        }

        // 7. Re-drill into Leaf and pop_to_depth(0) all the way back to Root.
        // Mid was at 24,000 (0.5s in 48kHz) on PingPong lap 1 (reversed: 1.5s in Root)!
        fx.ws
            .drill_into_clip(mid_pane, fx.mid_clip_track, fx.mid_clip)
            .unwrap();
        assert_eq!(fx.ws.depth(), 2);
        let popped = fx.ws.pop_to_depth(0).unwrap();
        assert_eq!(popped, 2);
        assert_eq!(fx.ws.depth(), 0);
        assert_eq!(fx.ws.active_doc_id(), fx.root_id);
        let root_ph_after = fx
            .ws
            .active_host()
            .pane(root_pane)
            .unwrap()
            .session()
            .playback()
            .playhead();
        let expected_root_1_5s =
            TickReal::from_tick(Tick(FLICKS_PER_SECOND + FLICKS_PER_SECOND / 2));
        assert!(root_ph_after.0.abs_diff(expected_root_1_5s.0) < (1_u128 << 50));
    }

    #[test]
    fn sequence_workspace_all_four_policy_combos_two_level_drill_history_and_time_sync() {
        let internal = HistoryPolicy::Internal(HistoryLimits::default());
        for (commit_policy, history_policy) in [
            (CommitPolicy::Immediate, internal),
            (CommitPolicy::Immediate, HistoryPolicy::External),
            (CommitPolicy::External, internal),
            (CommitPolicy::External, HistoryPolicy::External),
        ] {
            run_policy_combo_suite(commit_policy, history_policy);
        }
    }

    #[test]
    fn sequence_workspace_cycle_rejection_resolver_missing_refs_and_remove_guards() {
        let mut root = TimelineDoc::new(DocId(10));
        let rt = root
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let self_clip = root
            .add_clip(
                rt,
                Clip::new(tr(0, 100), Tick(0), FrameRate::default(), PayloadId(1)).unwrap(),
            )
            .unwrap();
        let to_child_clip = root
            .add_clip(
                rt,
                Clip::new(tr(100, 200), Tick(0), FrameRate::default(), PayloadId(2)).unwrap(),
            )
            .unwrap();

        let mut child = TimelineDoc::new(DocId(20));
        let ct = child
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let back_to_root_clip = child
            .add_clip(
                ct,
                Clip::new(tr(0, 100), Tick(0), FrameRate::default(), PayloadId(3)).unwrap(),
            )
            .unwrap();

        let mut ws = SequenceWorkspace::new(root, test_viewport(400.0)).unwrap();
        ws.add_document(child, test_viewport(400.0)).unwrap();
        let unused_id = ws
            .add_document(TimelineDoc::new(DocId(30)), test_viewport(400.0))
            .unwrap();
        ws.register_subsequence_binding(PayloadId(1), DocId(10));
        ws.register_subsequence_binding(PayloadId(2), DocId(20));
        ws.register_subsequence_binding(PayloadId(3), DocId(10));
        // Scoped binding pointing to missing doc 999.
        let missing_ref = SubSequenceRef {
            scope_doc_id: DocId(10),
            target_key: PayloadId(999),
        };
        ws.bind_subsequence(missing_ref, DocId(999));

        // SubSequenceResolver resolves registered docs with zero cloning.
        assert_eq!(
            ws.resolve(SubSequenceRef {
                scope_doc_id: DocId(10),
                target_key: PayloadId(2),
            })
            .map(TimelineDoc::doc_id),
            Some(DocId(20))
        );
        assert_eq!(ws.missing_references(), vec![(missing_ref, DocId(999))]);

        let root_pane = ws.active_primary_pane();
        // Self-cycle rejected.
        assert_eq!(
            ws.drill_into_clip(root_pane, rt, self_clip),
            Err(CoreError::CycleDetected)
        );

        // Drill into child succeeds, then indirect cycle back to root is rejected.
        assert_eq!(
            ws.drill_into_clip(root_pane, rt, to_child_clip).unwrap(),
            DocId(20)
        );
        let child_pane = ws.active_primary_pane();
        assert_eq!(
            ws.drill_into_clip(child_pane, ct, back_to_root_clip),
            Err(CoreError::CycleDetected)
        );

        // Removing active or ancestor docs is rejected; removing unused doc succeeds.
        assert!(matches!(
            ws.remove_doc(DocId(10)),
            Err(CoreError::EditRejected(_))
        ));
        assert!(matches!(
            ws.remove_doc(DocId(20)),
            Err(CoreError::EditRejected(_))
        ));
        assert!(ws.remove_doc(unused_id).unwrap().is_some());
        assert_eq!(ws.doc_count(), 2);
    }
}
