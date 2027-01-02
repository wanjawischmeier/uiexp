use super::NodeSpec;
use crate::{Behavior, Drag, SdkError};
use proto::program::{NodeId, NO_NODE};
use proto::scene::{Patch, WireText};

/// Changes to the retained scene, sent as one atomic commit by `Client::commit`.
#[derive(Default)]
pub struct Patches {
    list: Vec<Patch>,
    err: Option<SdkError>,
}

impl Patches {
    pub fn new() -> Patches {
        Patches::default()
    }

    /// Append `spec` as the last child of its parent.
    pub fn insert(&mut self, spec: NodeSpec) -> &mut Self {
        self.insert_at(spec, None)
    }

    pub fn insert_before(&mut self, spec: NodeSpec, before: NodeId) -> &mut Self {
        self.insert_at(spec, Some(before))
    }

    /// Replace all properties (and the text, for text nodes) of an existing node.
    /// The parent must be unchanged; use `move_to` to reparent.
    pub fn update(&mut self, spec: NodeSpec) -> &mut Self {
        self.check(&spec);
        self.list.push(Patch::SetNode { node: spec.0 });
        if spec.1.is_some() {
            self.list.push(Patch::SetText { node: spec.0.id, text: spec.1 });
        }
        self
    }

    /// Remove a node and its subtree.
    pub fn remove(&mut self, node: NodeId) -> &mut Self {
        self.list.push(Patch::Remove { node });
        self
    }

    /// Move a node in front of `before`, or to the end of `parent`.
    pub fn move_to(&mut self, node: NodeId, parent: NodeId, before: Option<NodeId>) -> &mut Self {
        self.list.push(Patch::Move { node, parent, before });
        self
    }

    /// Set the rect of a child of an app-placed node: x, y, w, h relative to its parent.
    pub fn place(&mut self, node: NodeId, rect: [f32; 4]) -> &mut Self {
        self.list.push(Patch::Place { node, rect });
        self
    }

    /// The `place` calls of this commit answer `drag`. renderd ignores them if a newer drag
    /// has started by then and the commit acks nothing new, so place everything that `drag`
    /// may have moved.
    pub fn answer(&mut self, drag: &Drag) -> &mut Self {
        self.list.push(Patch::Answer { gesture: drag.gesture, seq: drag.seq });
        self
    }

    /// Add a behaviour, or replace the one with the same id. It goes when its node goes.
    pub fn behavior(&mut self, behavior: Behavior) -> &mut Self {
        match behavior.build() {
            Ok(b) => self.list.push(Patch::SetBehavior(Box::new(b))),
            Err(e) => {
                self.err.get_or_insert(e);
            }
        }
        self
    }

    /// What the title bar says, in at most `MAX_TEXT_BYTES`.
    pub fn title(&mut self, title: &str) -> &mut Self {
        let (text, cut) = WireText::new(NO_NODE, title, 0.0);
        if cut {
            self.err.get_or_insert(SdkError::TextTooLong(NO_NODE));
        }
        self.list.push(Patch::SetTitle(Box::new(text)));
        self
    }

    pub fn remove_behavior(&mut self, id: u32) -> &mut Self {
        self.list.push(Patch::RemoveBehavior { id });
        self
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub(crate) fn error(&self) -> Option<SdkError> {
        self.err
    }

    pub(crate) fn take(&mut self) -> Vec<Patch> {
        std::mem::take(&mut self.list)
    }

    pub(crate) fn restore(&mut self, list: Vec<Patch>) {
        self.list = list;
    }

    fn insert_at(&mut self, spec: NodeSpec, before: Option<NodeId>) -> &mut Self {
        self.check(&spec);
        self.list.push(Patch::Insert { node: spec.0, before, text: spec.1 });
        self
    }

    fn check(&mut self, spec: &NodeSpec) {
        if spec.2 {
            self.err.get_or_insert(SdkError::TextTooLong(spec.0.id));
        }
    }
}
