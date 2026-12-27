use proto::program::NodeId;
use proto::scene::{SceneSnapshot, WireNode, WireText, WireVar};
use std::{collections::HashMap, sync::Arc};

pub(super) const CHUNK_SIZE: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handle {
    pub id: NodeId,
    pub generation: u64,
}

#[derive(Clone)]
pub(super) struct Entry {
    pub handle: Handle,
    pub node: WireNode,
    pub text: Option<WireText>,
    pub children: Arc<Vec<NodeId>>,
}

/// Cloning shares storage until a patch changes it.
#[derive(Clone, Default)]
pub struct SceneVersion {
    pub(super) seq: u64,
    pub(super) ack_seq: u64,
    pub(super) generation: u64,
    pub(super) index: Arc<HashMap<NodeId, usize>>,
    pub(super) chunks: Vec<Arc<Vec<Option<Entry>>>>,
    pub(super) free: Vec<usize>,
    pub(super) slots: usize,
    pub(super) vars: Arc<HashMap<u32, WireVar>>,
}

impl SceneVersion {
    /// Temporary adapter for the legacy layout worker. Call off the render thread.
    pub fn to_snapshot(&self) -> Box<SceneSnapshot> {
        let mut snap = SceneSnapshot::boxed();
        snap.ack_seq = self.ack_seq;
        if let Some(root) = self.index.keys().copied().find(|&id| {
            self.node(id).is_some_and(|n| n.parent == proto::program::NO_NODE)
        }) {
            let mut pending = vec![root];
            while let Some(id) = pending.pop() {
                if let Some(entry) = self.entry(id) {
                    snap.nodes[snap.n_nodes as usize] = entry.node;
                    snap.n_nodes += 1;
                    if let Some(text) = entry.text {
                        snap.texts[snap.n_texts as usize] = text;
                        snap.n_texts += 1;
                    }
                    pending.extend(entry.children.iter().rev().copied());
                }
            }
        }
        for var in self.vars.values() {
            snap.vars[snap.n_vars as usize] = *var;
            snap.n_vars += 1;
        }
        snap
    }
    pub fn seq(&self) -> u64 { self.seq }
    pub fn ack_seq(&self) -> u64 { self.ack_seq }
    pub fn node(&self, id: NodeId) -> Option<&WireNode> {
        Some(&self.entry(id)?.node)
    }
    pub fn handle(&self, id: NodeId) -> Option<Handle> {
        Some(self.entry(id)?.handle)
    }
    pub fn resolve(&self, handle: Handle) -> Option<&WireNode> {
        let entry = self.entry(handle.id)?;
        (entry.handle == handle).then_some(&entry.node)
    }
    pub fn children(&self, id: NodeId) -> Option<&[NodeId]> {
        Some(self.entry(id)?.children.as_slice())
    }
    pub(super) fn entry(&self, id: NodeId) -> Option<&Entry> {
        let slot = *self.index.get(&id)?;
        self.chunks.get(slot / CHUNK_SIZE)?.get(slot % CHUNK_SIZE)?.as_ref()
    }
    pub(super) fn entry_mut(&mut self, id: NodeId) -> Option<&mut Entry> {
        let slot = *self.index.get(&id)?;
        self.slot_mut(slot).as_mut()
    }
    pub(super) fn slot_mut(&mut self, slot: usize) -> &mut Option<Entry> {
        Arc::make_mut(&mut self.chunks[slot / CHUNK_SIZE]).get_mut(slot % CHUNK_SIZE).unwrap()
    }
    pub(super) fn allocate(&mut self, entry: Entry) {
        let slot = if let Some(slot) = self.free.pop() {
            slot
        } else {
            let slot = self.slots;
            if slot % CHUNK_SIZE == 0 {
                self.chunks.push(Arc::new(vec![None; CHUNK_SIZE]));
            }
            self.slots += 1;
            slot
        };
        let id = entry.node.id;
        *self.slot_mut(slot) = Some(entry);
        Arc::make_mut(&mut self.index).insert(id, slot);
    }
    pub(super) fn remove_slot(&mut self, id: NodeId) {
        if let Some(slot) = Arc::make_mut(&mut self.index).remove(&id) {
            *self.slot_mut(slot) = None;
            self.free.push(slot);
        }
    }
}
