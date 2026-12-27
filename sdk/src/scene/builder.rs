use super::{Bind, Cmp, NodeSpec};
use crate::SdkError;
use proto::program::NodeId;
use proto::scene::{resolve_behavior, SceneIndex, SceneSnapshot, WireBehavior, WireBinding, WireVar, MAX_BEHAVIORS, MAX_BINDINGS, MAX_NODES, MAX_TEXTS, MAX_VARS};

pub struct SceneBuilder {
    snap: Box<SceneSnapshot>,
    err: Option<SdkError>,
}

impl Default for SceneBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl SceneBuilder {
    pub fn new() -> SceneBuilder {
        SceneBuilder { snap: SceneSnapshot::boxed(), err: None }
    }
    /// Nodes keep insertion order, which is also sibling order.
    pub fn node(&mut self, spec: NodeSpec) -> &mut Self {
        let n = self.snap.n_nodes as usize;
        if n >= MAX_NODES {
            self.err.get_or_insert(SdkError::TooManyNodes);
            return self;
        }
        if let Some(t) = spec.1 {
            let k = self.snap.n_texts as usize;
            if k >= MAX_TEXTS {
                self.err.get_or_insert(SdkError::TooManyTexts);
                return self;
            }
            if spec.2 {
                self.err.get_or_insert(SdkError::TextTooLong(spec.0.id));
            }
            self.snap.texts[k] = t;
            self.snap.n_texts += 1;
        }
        self.snap.nodes[n] = spec.0;
        self.snap.n_nodes += 1;
        self
    }
    /// Declare a state variable with the app's authoritative value.
    pub fn var(&mut self, id: u32, value: f32) -> &mut Self {
        let n = self.snap.n_vars as usize;
        if n >= MAX_VARS {
            self.err.get_or_insert(SdkError::TooManyVars);
        } else {
            self.snap.vars[n] = WireVar { id, value };
            self.snap.n_vars += 1;
        }
        self
    }
    /// `node.target = if var <cmp> rhs { then } else { otherwise }`, resolved on the daemon,
    /// so a state change needs no round trip and no loop. Scalars use element 0.
    pub fn bind(&mut self, node: NodeId, target: Bind, var: u32, cmp: Cmp, rhs: f32, then: [f32; 4], otherwise: [f32; 4]) -> &mut Self {
        let n = self.snap.n_bindings as usize;
        if n >= MAX_BINDINGS {
            self.err.get_or_insert(SdkError::TooManyBindings);
        } else {
            self.snap.bindings[n] = WireBinding {
                node,
                var,
                rhs,
                target: target as u8,
                cmp: cmp as u8,
                _pad: [0; 2],
                then_v: then,
                else_v: otherwise,
            };
            self.snap.n_bindings += 1;
        }
        self
    }
    pub fn behavior(&mut self, b: WireBehavior) -> &mut Self {
        let n = self.snap.n_behaviors as usize;
        if n >= MAX_BEHAVIORS {
            self.err.get_or_insert(SdkError::TooManyBehaviors);
        } else {
            self.snap.behaviors[n] = b;
            self.snap.n_behaviors += 1;
        }
        self
    }
    /// Acknowledge the last end event the app has processed.
    pub fn ack(&mut self, seq: u64) -> &mut Self {
        self.snap.ack_seq = seq;
        self
    }
    /// Validate with exactly the code the daemon will run, so errors show up app-side.
    pub fn finish(self) -> Result<Box<SceneSnapshot>, SdkError> {
        if let Some(e) = self.err {
            return Err(e);
        }
        let idx = SceneIndex::build(&self.snap).map_err(SdkError::Scene)?;
        for b in self.snap.behaviors() {
            resolve_behavior(b, &self.snap, &idx).map_err(|e| SdkError::Behavior(b.id, e))?;
        }
        Ok(self.snap)
    }
}

