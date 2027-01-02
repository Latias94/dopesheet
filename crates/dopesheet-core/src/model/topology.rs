//! A flat snapshot of the committed track tree, independent of pane filters.

use super::{TimelineDoc, TrackFlags};
use crate::{InstanceId, TrackId};
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TopologyNode {
    pub track: TrackId,
    /// Preorder index of the parent.
    pub parent: Option<usize>,
    /// Exclusive end of this subtree in preorder.
    pub subtree_end: usize,
    pub depth: usize,
    pub effective_hidden: bool,
    pub effective_locked: bool,
    /// True when this track or any ancestor has `TrackFlags::MUTE`.
    pub inherited_muted: bool,
    /// True when this track or any ancestor has `TrackFlags::SOLO`.
    pub solo_eligible: bool,
}

#[derive(Clone, Debug, Default)]
pub struct TopologyIndex {
    nodes: Vec<TopologyNode>,
    by_slot: Vec<Option<usize>>,
    has_effective_solo: bool,
    source: Option<(InstanceId, u64)>,
}

impl TopologyIndex {
    pub fn build(doc: &TimelineDoc) -> Self {
        let mut index = Self::default();
        index.rebuild(doc);
        index
    }

    pub fn is_current(&self, doc: &TimelineDoc) -> bool {
        self.source == Some((doc.instance_id(), doc.revisions().structure))
    }

    /// True when at least one non-muted track in the document is effectively solo-eligible.
    pub const fn has_effective_solo(&self) -> bool {
        self.has_effective_solo
    }

    /// Reuses the preorder and slot buffers, including when the tree grows deeper.
    pub fn rebuild(&mut self, doc: &TimelineDoc) {
        self.nodes.clear();
        self.nodes.reserve(doc.tracks.len());
        self.by_slot.clear();
        self.by_slot.resize(doc.track_slot_count(), None);
        self.has_effective_solo = false;
        let nodes = &mut self.nodes;
        let mut parent: Option<usize> = None;
        let mut roots = doc.root_tracks().iter();
        loop {
            // Open nodes form the DFS stack. Until a node closes, its end field
            // stores the next child offset, so even a deep chain needs no scratch.
            let next = if let Some(index) = parent {
                let node = &mut nodes[index];
                let children = doc.children_of(node.track).expect("validated track tree");
                let child = children.get(node.subtree_end);
                node.subtree_end += 1;
                child
            } else {
                roots.next()
            };
            let Some(&track) = next else {
                let Some(index) = parent else { break };
                nodes[index].subtree_end = nodes.len();
                parent = nodes[index].parent;
                continue;
            };
            let entry = doc.track(track).expect("validated track tree");
            let flags = entry.properties().flags;
            let index = nodes.len();
            self.by_slot[track.index() as usize] = Some(index);
            let inherited_muted = flags.contains(TrackFlags::MUTE)
                || parent.is_some_and(|i| nodes[i].inherited_muted);
            let solo_eligible =
                flags.contains(TrackFlags::SOLO) || parent.is_some_and(|i| nodes[i].solo_eligible);
            if solo_eligible && !inherited_muted && !matches!(entry.kind(), super::TrackKind::Group)
            {
                self.has_effective_solo = true;
            }
            nodes.push(TopologyNode {
                track,
                parent,
                subtree_end: 0,
                depth: parent.map_or(0, |i| nodes[i].depth + 1),
                effective_hidden: flags.contains(TrackFlags::HIDDEN)
                    || parent.is_some_and(|i| nodes[i].effective_hidden),
                effective_locked: flags.contains(TrackFlags::LOCKED)
                    || parent.is_some_and(|i| nodes[i].effective_locked),
                inherited_muted,
                solo_eligible,
            });
            if entry.children().is_empty() {
                nodes[index].subtree_end = index + 1;
            } else {
                parent = Some(index);
            }
        }
        self.source = Some((doc.instance_id(), doc.revisions().structure));
    }

    pub fn nodes(&self) -> &[TopologyNode] {
        &self.nodes
    }

    pub fn index_of(&self, track: TrackId) -> Option<usize> {
        let index = (*self.by_slot.get(track.index() as usize)?)?;
        (self.nodes[index].track == track).then_some(index)
    }

    pub fn get(&self, track: TrackId) -> Option<&TopologyNode> {
        self.index_of(track).map(|index| &self.nodes[index])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        DocId, LayerOrderPolicy, LayerStackDirection,
        model::{TrackKind, TrackProperties},
    };
    use alloc::vec;

    #[test]
    fn deep_preorder_inherits_flags_and_closes_subtrees_before_siblings() {
        let mut doc = TimelineDoc::new(DocId(1));
        let root = doc.add_track(None, TrackKind::Group).unwrap();
        let sibling = doc.add_track(None, TrackKind::Group).unwrap();
        let mut parent = root;
        for _ in 0..24 {
            parent = doc.add_track(Some(parent), TrackKind::Group).unwrap();
        }
        doc.set_track_properties(
            root,
            TrackProperties {
                flags: TrackFlags::HIDDEN,
                ..Default::default()
            },
        )
        .unwrap();
        doc.set_track_properties(
            parent,
            TrackProperties {
                flags: TrackFlags::LOCKED,
                ..Default::default()
            },
        )
        .unwrap();
        let leaf = doc.add_track(Some(parent), TrackKind::Group).unwrap();
        let index = TopologyIndex::build(&doc);
        let node = index.get(leaf).unwrap();
        assert_eq!(
            (node.parent, node.depth, node.subtree_end),
            (Some(24), 25, 26)
        );
        assert!(node.effective_hidden && node.effective_locked);
        assert_eq!(index.get(root).unwrap().subtree_end, 26);
        assert_eq!(index.index_of(sibling), Some(26));
        assert!(!index.get(sibling).unwrap().effective_hidden);
        doc.remove_track(leaf).unwrap();
        let fresh = doc.add_track(None, TrackKind::Group).unwrap();
        assert_eq!(fresh.index(), leaf.index());
        assert!(index.get(fresh).is_none());
        assert!(TopologyIndex::build(&doc).get(leaf).is_none());
    }

    #[test]
    fn explicit_order_checks_live_handles_and_survives_clone() {
        let mut doc = TimelineDoc::new(DocId(2));
        assert_eq!(
            doc.layer_order_policy(),
            LayerOrderPolicy::TrackTreePreorder
        );
        assert_eq!(doc.layer_stack_direction(), LayerStackDirection::TopDown);
        let a = doc.add_track(None, TrackKind::Group).unwrap();
        let b = doc.add_track(None, TrackKind::Group).unwrap();
        let before = doc.publication_stamp();
        assert!(doc.set_explicit_layer_order(vec![a, a]).is_err());
        assert!(doc.set_explicit_layer_order(vec![b]).is_err());
        assert_eq!(doc.publication_stamp(), before);
        doc.set_explicit_layer_order(vec![b, a]).unwrap();
        doc.set_layer_stack_direction(LayerStackDirection::BottomUp)
            .unwrap();
        let mut copy = doc.clone();
        assert_eq!(copy.layer_order_policy(), LayerOrderPolicy::Explicit);
        assert_eq!(copy.layer_stack_direction(), LayerStackDirection::BottomUp);
        assert_eq!(copy.explicit_layer_order(), &[b, a]);
        copy.remove_track(b).unwrap();
        let c = copy.add_track(None, TrackKind::Group).unwrap();
        assert_eq!(copy.explicit_layer_order(), &[a, c]);
        assert!(copy.set_explicit_layer_order(vec![b, a]).is_err());
    }
}
