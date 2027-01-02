//! Sub-sequence drill-in navigation stack, breadcrumb generation, and root<->current time mapping.

use alloc::{string::String, vec::Vec};

use crate::error::{CoreError, Result};
use crate::eval::subsequence::{map_child_to_parent_with_doc, map_parent_to_child_with_doc};
use crate::id::{ClipId, DocId, InstancePathId, LogicalSubSequenceBinding, TrackId};
use crate::model::TimelineDoc;
use crate::time::{TickRange, TickReal};
use crate::view::Viewport2D;

/// Default maximum sub-sequence drill-in depth (matching `eval::subsequence::MAX_DEPTH`).
pub const DEFAULT_MAX_NAV_DEPTH: usize = 16;

/// One breadcrumb entry in a sub-sequence navigation path (`depth == 0` is the root document).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BreadcrumbItem {
    pub depth: usize,
    pub doc_id: DocId,
    pub label: String,
    pub clip_id: Option<ClipId>,
    pub active_range: Option<TickRange>,
}

/// Saved navigation context for one drilled-in sub-sequence level.
#[derive(Clone, Debug, PartialEq)]
pub struct SubSequenceFrame {
    pub parent_doc_id: DocId,
    pub parent_track_id: TrackId,
    pub clip_id: ClipId,
    pub binding: LogicalSubSequenceBinding,
    pub child_doc_id: DocId,
    pub instance_path: InstancePathId,
    pub active_range: Option<TickRange>,
    pub saved_parent_viewport: Viewport2D,
    pub saved_parent_playhead: TickReal,
    pub label: String,
}

/// Manages nested sub-sequence drill-in state with cycle detection, depth limits,
/// breadcrumb projection, and bidirectional root<->current time mapping.
#[derive(Clone, Debug, PartialEq)]
pub struct SubSequenceNavStack {
    root_doc_id: DocId,
    root_label: String,
    frames: Vec<SubSequenceFrame>,
    max_depth: usize,
}

impl SubSequenceNavStack {
    /// Creates a navigation stack rooted at `root_doc_id` with default `max_depth = 16`.
    pub fn new(root_doc_id: DocId, root_label: impl Into<String>) -> Self {
        Self {
            root_doc_id,
            root_label: root_label.into(),
            frames: Vec::new(),
            max_depth: DEFAULT_MAX_NAV_DEPTH,
        }
    }

    /// Creates a navigation stack with a custom maximum depth (clamped to [`DEFAULT_MAX_NAV_DEPTH`]).
    pub fn with_max_depth(
        root_doc_id: DocId,
        root_label: impl Into<String>,
        max_depth: usize,
    ) -> Self {
        Self {
            root_doc_id,
            root_label: root_label.into(),
            frames: Vec::new(),
            max_depth: max_depth.min(DEFAULT_MAX_NAV_DEPTH),
        }
    }

    pub const fn root_doc_id(&self) -> DocId {
        self.root_doc_id
    }

    pub fn root_label(&self) -> &str {
        &self.root_label
    }

    pub const fn max_depth(&self) -> usize {
        self.max_depth
    }

    /// Returns the active document ID (the top frame's `child_doc_id`, or `root_doc_id` at depth 0).
    pub fn current_doc_id(&self) -> DocId {
        self.frames
            .last()
            .map_or(self.root_doc_id, |frame| frame.child_doc_id)
    }

    /// Returns the current nesting depth (`0` at the root document).
    pub fn depth(&self) -> usize {
        self.frames.len()
    }

    pub fn is_root(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn frames(&self) -> &[SubSequenceFrame] {
        &self.frames
    }

    pub fn current_frame(&self) -> Option<&SubSequenceFrame> {
        self.frames.last()
    }

    /// Returns the active child-local context range of the top frame, or `None` at root depth.
    pub fn current_active_range(&self) -> Option<TickRange> {
        self.frames.last().and_then(|frame| frame.active_range)
    }

    /// Returns `true` if `doc_id` is already present anywhere on the active ancestor chain.
    pub fn contains_doc(&self, doc_id: DocId) -> bool {
        self.root_doc_id == doc_id || self.frames.iter().any(|frame| frame.child_doc_id == doc_id)
    }

    /// Pushes a new sub-sequence frame onto the stack, rejecting parent mismatches, cycles,
    /// and depths exceeding `max_depth`.
    pub fn push(&mut self, frame: SubSequenceFrame) -> Result<()> {
        if frame.parent_doc_id != self.current_doc_id() {
            return Err(CoreError::EditRejected(
                "sub-sequence frame parent does not match current document",
            ));
        }
        if self.contains_doc(frame.child_doc_id) {
            return Err(CoreError::CycleDetected);
        }
        if self.frames.len() >= self.max_depth {
            return Err(CoreError::CapacityExceeded {
                required: self.frames.len() + 1,
                available: self.max_depth,
            });
        }
        self.frames.push(frame);
        Ok(())
    }

    /// Pops the top sub-sequence frame, returning `None` if already at root depth.
    pub fn pop(&mut self) -> Option<SubSequenceFrame> {
        self.frames.pop()
    }

    /// Pops frames down to `depth` (`0` returns to root), returning the popped frames in
    /// LIFO pop order (so `popped.last()` is the frame whose `saved_parent_viewport` and
    /// `saved_parent_playhead` correspond to `depth`).
    pub fn pop_to_depth(&mut self, depth: usize) -> Vec<SubSequenceFrame> {
        if depth >= self.frames.len() {
            return Vec::new();
        }
        let mut popped: Vec<SubSequenceFrame> = self.frames.drain(depth..).collect();
        popped.reverse();
        popped
    }

    /// Maps a root-document timestamp down through every active frame into the current document's time.
    pub fn map_root_to_current<'a, F>(
        &self,
        root_time: TickReal,
        mut resolve_doc: F,
    ) -> Option<TickReal>
    where
        F: FnMut(DocId) -> Option<&'a TimelineDoc>,
    {
        let mut time = root_time;
        for frame in &self.frames {
            let parent_doc = resolve_doc(frame.parent_doc_id)?;
            let child_doc = resolve_doc(frame.child_doc_id)?;
            let clip = parent_doc.clip(frame.clip_id)?;
            time = map_parent_to_child_with_doc(parent_doc, Some(child_doc), clip, time)?;
        }
        Some(time)
    }

    /// Maps a timestamp in the current document back up through every active frame into root time.
    pub fn map_current_to_root<'a, F>(
        &self,
        current_time: TickReal,
        mut resolve_doc: F,
    ) -> Option<TickReal>
    where
        F: FnMut(DocId) -> Option<&'a TimelineDoc>,
    {
        let mut time = current_time;
        for frame in self.frames.iter().rev() {
            let parent_doc = resolve_doc(frame.parent_doc_id)?;
            let child_doc = resolve_doc(frame.child_doc_id)?;
            let clip = parent_doc.clip(frame.clip_id)?;
            time = map_child_to_parent_with_doc(
                parent_doc,
                Some(child_doc),
                clip,
                time,
                Some(frame.saved_parent_playhead),
            )?;
        }
        Some(time)
    }

    /// Builds the full breadcrumb trail from root (`depth == 0`) through the current frame.
    pub fn breadcrumbs(&self) -> Vec<BreadcrumbItem> {
        let mut out = Vec::with_capacity(self.frames.len() + 1);
        out.push(BreadcrumbItem {
            depth: 0,
            doc_id: self.root_doc_id,
            label: self.root_label.clone(),
            clip_id: None,
            active_range: None,
        });
        for (index, frame) in self.frames.iter().enumerate() {
            out.push(BreadcrumbItem {
                depth: index + 1,
                doc_id: frame.child_doc_id,
                label: frame.label.clone(),
                clip_id: Some(frame.clip_id),
                active_range: frame.active_range,
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval::subsequence::compute_child_active_range;
    use crate::id::{ChannelSelector, InstanceSelector, PayloadId};
    use crate::model::{Clip, ClipTimeWarp, ClipTrack, TrackKind};
    use crate::time::{FrameRate, Tick};

    fn tr(start: i64, end: i64) -> TickRange {
        TickRange::try_new(Tick(start), Tick(end - start)).unwrap()
    }

    fn dummy_binding() -> LogicalSubSequenceBinding {
        LogicalSubSequenceBinding {
            instance: InstanceSelector::AnyInstance,
            channel: ChannelSelector::LegacyTrack(TrackId::from_raw(0, 0)),
            output_slot: 0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn frame(
        parent_doc_id: DocId,
        parent_track_id: TrackId,
        clip_id: ClipId,
        child_doc_id: DocId,
        path: InstancePathId,
        active_range: Option<TickRange>,
        playhead: TickReal,
        label: &str,
    ) -> SubSequenceFrame {
        SubSequenceFrame {
            parent_doc_id,
            parent_track_id,
            clip_id,
            binding: dummy_binding(),
            child_doc_id,
            instance_path: path,
            active_range,
            saved_parent_viewport: Viewport2D::default(),
            saved_parent_playhead: playhead,
            label: String::from(label),
        }
    }

    #[test]
    fn nav_stack_push_pop_cycle_detection_max_depth_and_breadcrumbs() {
        let mut stack = SubSequenceNavStack::with_max_depth(DocId(1), "Root", 3);
        assert_eq!(stack.current_doc_id(), DocId(1));
        assert_eq!(stack.depth(), 0);
        assert!(stack.is_root());
        assert_eq!(stack.current_active_range(), None);

        let root_path = InstancePathId::new(DocId(1));
        let t0 = TrackId::from_raw(0, 0);
        let c1 = ClipId::from_raw(1, 0);
        let c2 = ClipId::from_raw(2, 0);
        let c3 = ClipId::from_raw(3, 0);
        let c4 = ClipId::from_raw(4, 0);

        // Self-cycle to root rejected.
        assert_eq!(
            stack.push(frame(
                DocId(1),
                t0,
                c1,
                DocId(1),
                root_path.child(c1),
                None,
                TickReal::ZERO,
                "Self",
            )),
            Err(CoreError::CycleDetected)
        );

        // Wrong parent rejected.
        assert!(matches!(
            stack.push(frame(
                DocId(99),
                t0,
                c1,
                DocId(2),
                root_path.child(c1),
                None,
                TickReal::ZERO,
                "BadParent",
            )),
            Err(CoreError::EditRejected(_))
        ));

        let p1 = root_path.child(c1);
        stack
            .push(frame(
                DocId(1),
                t0,
                c1,
                DocId(2),
                p1,
                Some(tr(10, 50)),
                TickReal::from_tick(Tick(25)),
                "Shot A",
            ))
            .unwrap();
        assert_eq!(stack.current_doc_id(), DocId(2));
        assert_eq!(stack.depth(), 1);
        assert_eq!(stack.current_active_range(), Some(tr(10, 50)));

        let p2 = p1.child(c2);
        stack
            .push(frame(
                DocId(2),
                t0,
                c2,
                DocId(3),
                p2,
                Some(tr(0, 20)),
                TickReal::from_tick(Tick(15)),
                "Rig B",
            ))
            .unwrap();

        // Indirect cycle back to DocId(2) rejected.
        assert_eq!(
            stack.push(frame(
                DocId(3),
                t0,
                c3,
                DocId(2),
                p2.child(c3),
                None,
                TickReal::ZERO,
                "Cycle",
            )),
            Err(CoreError::CycleDetected)
        );

        let p3 = p2.child(c3);
        stack
            .push(frame(
                DocId(3),
                t0,
                c3,
                DocId(4),
                p3,
                None,
                TickReal::from_tick(Tick(5)),
                "Leaf C",
            ))
            .unwrap();

        // Exceeding max_depth=3 rejected.
        assert!(matches!(
            stack.push(frame(
                DocId(4),
                t0,
                c4,
                DocId(5),
                p3.child(c4),
                None,
                TickReal::ZERO,
                "TooDeep",
            )),
            Err(CoreError::CapacityExceeded {
                required: 4,
                available: 3
            })
        ));

        let crumbs = stack.breadcrumbs();
        assert_eq!(crumbs.len(), 4);
        assert_eq!(crumbs[0].label, "Root");
        assert_eq!(crumbs[0].depth, 0);
        assert_eq!(crumbs[1].label, "Shot A");
        assert_eq!(crumbs[1].clip_id, Some(c1));
        assert_eq!(crumbs[3].label, "Leaf C");
        assert_eq!(crumbs[3].depth, 3);

        // pop_to_depth(1) returns [Leaf C, Rig B] in pop order and leaves Shot A active.
        let popped = stack.pop_to_depth(1);
        assert_eq!(popped.len(), 2);
        assert_eq!(popped[0].label, "Leaf C");
        assert_eq!(popped[1].label, "Rig B");
        assert_eq!(stack.current_doc_id(), DocId(2));
        assert_eq!(stack.depth(), 1);

        let last = stack.pop().unwrap();
        assert_eq!(last.label, "Shot A");
        assert!(stack.is_root());
        assert_eq!(stack.pop(), None);
    }

    #[test]
    fn nav_stack_maps_time_across_two_nested_levels() {
        let mut root = TimelineDoc::new(DocId(1));
        let mut mid = TimelineDoc::new(DocId(2));
        let leaf = TimelineDoc::new(DocId(3));

        let rt = root
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let mut c_root =
            Clip::new(tr(100, 300), Tick(50), FrameRate::default(), PayloadId(1)).unwrap();
        c_root.time_warp = ClipTimeWarp::Linear(2.0);
        let c_root_id = root.add_clip(rt, c_root).unwrap();

        let mt = mid
            .add_track(None, TrackKind::Clip(ClipTrack::default()))
            .unwrap();
        let mut c_mid =
            Clip::new(tr(100, 400), Tick(20), FrameRate::default(), PayloadId(2)).unwrap();
        c_mid.time_warp = ClipTimeWarp::Linear(0.5);
        let c_mid_id = mid.add_clip(mt, c_mid).unwrap();

        let mut stack = SubSequenceNavStack::new(DocId(1), "Root");
        let r_active = compute_child_active_range(&root, root.clip(c_root_id).unwrap());
        let m_active = compute_child_active_range(&mid, mid.clip(c_mid_id).unwrap());

        let p1 = InstancePathId::new(DocId(1)).child(c_root_id);
        stack
            .push(frame(
                DocId(1),
                rt,
                c_root_id,
                DocId(2),
                p1,
                r_active,
                TickReal::from_tick(Tick(150)),
                "Mid",
            ))
            .unwrap();
        stack
            .push(frame(
                DocId(2),
                mt,
                c_mid_id,
                DocId(3),
                p1.child(c_mid_id),
                m_active,
                TickReal::from_tick(Tick(150)),
                "Leaf",
            ))
            .unwrap();

        let resolve = |id: DocId| match id {
            DocId(1) => Some(&root),
            DocId(2) => Some(&mid),
            DocId(3) => Some(&leaf),
            _ => None,
        };

        // root 150 -> mid: 50 + (150 - 100)*2 = 150 -> leaf: 20 + (150 - 100)*0.5 = 45.
        let leaf_t = stack
            .map_root_to_current(TickReal::from_tick(Tick(150)), resolve)
            .unwrap();
        assert_eq!(leaf_t, TickReal::from_tick(Tick(45)));

        // Round-trip back to root -> exact 150.
        let back = stack.map_current_to_root(leaf_t, resolve).unwrap();
        assert_eq!(back, TickReal::from_tick(Tick(150)));

        // Missing child doc must return None instead of silently falling back to same-timebase.
        let missing_leaf = |id: DocId| match id {
            DocId(1) => Some(&root),
            DocId(2) => Some(&mid),
            _ => None,
        };
        assert_eq!(
            stack.map_root_to_current(TickReal::from_tick(Tick(150)), missing_leaf),
            None
        );
        assert_eq!(stack.map_current_to_root(leaf_t, missing_leaf), None);
    }
}
