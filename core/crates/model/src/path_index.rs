//! Canonical path → node ids, as a flat hash table over the document's own paths
//! (#304).

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;

use crate::{ArchivedNode, NodeId};

/// One open-addressing slot: where a path's group lies in [`PathIndex::values`], and
/// enough of the path's hash to reject almost every mismatch without touching a node.
/// A group always has a member, so `len == 0` marks an unused slot.
#[derive(Clone, Copy, Debug, Default)]
struct Slot {
    tag: u32,
    start: u32,
    len: u32,
}

/// Canonical path → the ids of every node at that path, ascending.
///
/// Was a `HashMap<String, Vec<NodeId>>`, the largest term in index build: it cloned
/// every path and allocated a `Vec` per path. This stores no strings at all. Paths
/// stay in the document's nodes, and a slot finds its path through its group's first
/// node; the groups themselves are one flat array.
///
/// Because paths are resolved through the nodes, every lookup must be given the same
/// slice the index was built from.
///
/// The price is lookups: checking a path touches a node and then its string, so at 1M
/// one costs a few hundred ns more than the map did. A sorted id array with binary
/// search was measured too; it builds slower than this and its lookups are several
/// times slower again, since every step is such a check.
#[derive(Clone, Debug)]
pub(crate) struct PathIndex {
    hasher: RandomState,
    /// Power-of-two sized and at most half full, so probing always meets an empty slot.
    slots: Vec<Slot>,
    /// Node ids, grouped by path, ascending within each group.
    values: Vec<NodeId>,
    /// Number of distinct paths.
    groups: usize,
}

impl PathIndex {
    /// Build from the node list, relying on the model-wide invariant that a node's id
    /// is its position (ingest rejects a document that breaks it).
    pub(crate) fn build(nodes: &[ArchivedNode]) -> Self {
        let hasher = RandomState::new();
        let capacity = (nodes.len() * 2).next_power_of_two();

        // Group the nodes. While building, a slot's `start` holds its group number,
        // since a group's range is unknown until every group has been sized.
        let mut slots = vec![Slot::default(); capacity];
        let mut firsts: Vec<NodeId> = Vec::new();
        let mut group_of: Vec<u32> = Vec::with_capacity(nodes.len());
        for (i, node) in nodes.iter().enumerate() {
            let (tag, mut at) = locate(&hasher, &node.path, capacity);
            let group = loop {
                let slot = &mut slots[at];
                if slot.len == 0 {
                    slot.tag = tag;
                    slot.start = firsts.len() as u32;
                    firsts.push(i as NodeId);
                }
                let first = firsts[slot.start as usize] as usize;
                if slot.tag == tag && nodes[first].path.as_str() == node.path.as_str() {
                    slot.len += 1;
                    break slot.start;
                }
                at = (at + 1) & (capacity - 1);
            };
            group_of.push(group);
        }

        // Lay the groups out back to back, turning group numbers into offsets.
        let mut cursor = vec![0u32; firsts.len()];
        let mut end = 0;
        for slot in slots.iter_mut().filter(|s| s.len > 0) {
            cursor[slot.start as usize] = end;
            slot.start = end;
            end += slot.len;
        }

        // Nodes are visited in id order, so each group fills in ascending order.
        let mut values = vec![0; nodes.len()];
        for (i, &group) in group_of.iter().enumerate() {
            let next = &mut cursor[group as usize];
            values[*next as usize] = i as NodeId;
            *next += 1;
        }

        Self {
            hasher,
            slots,
            values,
            groups: firsts.len(),
        }
    }

    /// Ids of the nodes at exactly `path`, ascending; empty when there are none.
    /// `nodes` must be the slice this index was built from.
    pub(crate) fn get(&self, nodes: &[ArchivedNode], path: &str) -> &[NodeId] {
        let (tag, mut at) = locate(&self.hasher, path, self.slots.len());
        loop {
            let slot = self.slots[at];
            if slot.len == 0 {
                return &[];
            }
            if slot.tag == tag {
                let start = slot.start as usize;
                let group = &self.values[start..start + slot.len as usize];
                if nodes[group[0] as usize].path.as_str() == path {
                    return group;
                }
            }
            at = (at + 1) & (self.slots.len() - 1);
        }
    }

    /// Number of distinct paths.
    pub(crate) fn len(&self) -> usize {
        self.groups
    }
}

/// The hash tag of `path` and the slot its probe sequence starts at. They use opposite
/// ends of the hash, so paths that collide on one rarely collide on the other.
fn locate(hasher: &RandomState, path: &str, capacity: usize) -> (u32, usize) {
    let hash = hasher.hash_one(path);
    ((hash >> 32) as u32, hash as usize & (capacity - 1))
}
