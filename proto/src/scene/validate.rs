use super::scope::{expand_scope, finish_scope, Demotion, Scope, ScopeReject};
use super::{SceneIndex, SceneSnapshot, WireBehavior};
use crate::caps::MAX_LEASE_NODES;
use crate::program::{self, NodeId, Prop, Reject, NO_NODE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BehaviorReject {
    UnknownTrigger(NodeId),
    NotLayoutDriving,
    Scope(ScopeReject),
    Program(Reject),
}

pub struct ResolvedBehavior {
    pub scope: Scope,
    pub demotion: Option<Demotion>,
    pub fallback_nodes: usize, // nodes that took their freeze fallback because of the budget
}

/// Validate one behavior against the current tree. The program is checked against the
/// *final* scope, so after a demotion a program that writes a now-frozen node is rejected.
pub fn resolve_behavior(b: &WireBehavior, snap: &SceneSnapshot, idx: &SceneIndex) -> Result<ResolvedBehavior, BehaviorReject> {
    if !idx.index_of.contains_key(&b.trigger_node) {
        return Err(BehaviorReject::UnknownTrigger(b.trigger_node));
    }
    let has_var = |id: u32| snap.vars().iter().any(|v| v.id == id);

    if b.scope_root == NO_NODE {
        // No lease: only constant-time properties are allowed, anywhere in the tree.
        let layout_prop = |p: u8| Prop::from_u8(p).is_some_and(|p| p.affects_layout());
        if !b.program.reads().is_empty()
            || b.program.starts().iter().any(|s| layout_prop(s.prop))
            || b.program.outputs().iter().any(|o| layout_prop(o.target.prop))
        {
            return Err(BehaviorReject::NotLayoutDriving);
        }
        program::validate_vars(&b.program, &|id| idx.index_of.contains_key(&id), &has_var)
            .map_err(BehaviorReject::Program)?;
        let root = idx.index_of[&b.trigger_node];
        return Ok(ResolvedBehavior { scope: Scope::anchor(snap, root), demotion: None, fallback_nodes: 0 });
    }

    let root = *idx
        .index_of
        .get(&b.scope_root)
        .ok_or(BehaviorReject::Scope(ScopeReject::UnknownNode(b.scope_root)))?;
    let mut forced = vec![false; idx.n];
    for o in b.program.outputs() {
        if let Some(&t) = idx.index_of.get(&o.target.node) {
            let mut cur = idx.parent[t];
            while let Some(p) = cur {
                if forced[p] {
                    break;
                }
                forced[p] = true;
                cur = idx.parent[p];
            }
        }
    }
    let (cuts, fallback_nodes) = expand_scope(idx, snap, root, &forced, MAX_LEASE_NODES);
    let (scope, demotion) = finish_scope(idx, snap, b.scope_root, &cuts).map_err(BehaviorReject::Scope)?;
    program::validate_vars(&b.program, &|id| scope.contains_writable(id), &has_var).map_err(BehaviorReject::Program)?;
    Ok(ResolvedBehavior { scope, demotion, fallback_nodes })
}
