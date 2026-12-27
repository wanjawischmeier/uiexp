use super::{SceneSnapshot, BIND_RADIUS, CMP_GT, NODE_KIND_BOX, NODE_KIND_TEXT};
use crate::caps::{MAX_BINDINGS, MAX_DEPTH, MAX_NODES, MAX_TEXTS, MAX_TEXT_BYTES, MAX_VARS};
use crate::program::{NodeId, NO_NODE};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapReject {
    TooManyNodes,
    NoRoot,
    MultipleRoots,
    ReservedId,
    DuplicateId(NodeId),
    MissingParent(NodeId),
    ReservedKind(NodeId),
    Disconnected, // cycle or unreachable node
    TooDeep,
    TooManyTexts,
    TextWithoutNode(NodeId),
    TextOnBox(NodeId),
    DuplicateText(NodeId),
    MissingText(NodeId),
    BadText(NodeId), // over-long or not UTF-8
    TextHasChildren(NodeId),
    TooManyVars,
    DuplicateVar(u32),
    TooManyBindings,
    BadBinding(NodeId),
}

pub struct SceneIndex {
    pub n: usize,
    pub root: usize,
    pub index_of: HashMap<NodeId, usize>,
    pub parent: Vec<Option<usize>>,
    pub children: Vec<Vec<usize>>, // in document order
    pub preorder: Vec<usize>,
    pub depth: Vec<u16>,
    pub subtree_size: Vec<u32>,
    pub text_of: Vec<Option<usize>>, // node index -> index into snap.texts()
}

impl SceneIndex {
    pub fn build(snap: &SceneSnapshot) -> Result<SceneIndex, SnapReject> {
        if snap.n_nodes as usize > MAX_NODES {
            return Err(SnapReject::TooManyNodes);
        }
        if snap.n_texts as usize > MAX_TEXTS {
            return Err(SnapReject::TooManyTexts);
        }
        if snap.n_vars as usize > MAX_VARS {
            return Err(SnapReject::TooManyVars);
        }
        let mut seen_vars = HashSet::new();
        for v in snap.vars() {
            if !seen_vars.insert(v.id) {
                return Err(SnapReject::DuplicateVar(v.id));
            }
        }
        let nodes = snap.nodes();
        let n = nodes.len();
        if n == 0 {
            return Err(SnapReject::NoRoot);
        }

        let mut index_of = HashMap::with_capacity(n);
        for (i, nd) in nodes.iter().enumerate() {
            if nd.id == NO_NODE {
                return Err(SnapReject::ReservedId);
            }
            if nd.kind != NODE_KIND_BOX && nd.kind != NODE_KIND_TEXT {
                return Err(SnapReject::ReservedKind(nd.id));
            }
            if index_of.insert(nd.id, i).is_some() {
                return Err(SnapReject::DuplicateId(nd.id));
            }
        }

        let mut parent = vec![None; n];
        let mut children = vec![Vec::new(); n];
        let mut root = None;
        for (i, nd) in nodes.iter().enumerate() {
            if nd.parent == NO_NODE {
                if root.is_some() {
                    return Err(SnapReject::MultipleRoots);
                }
                root = Some(i);
            } else {
                let p = *index_of.get(&nd.parent).ok_or(SnapReject::MissingParent(nd.id))?;
                parent[i] = Some(p);
                children[p].push(i);
            }
        }
        let root = root.ok_or(SnapReject::NoRoot)?;

        if snap.n_bindings as usize > MAX_BINDINGS {
            return Err(SnapReject::TooManyBindings);
        }
        for b in snap.bindings() {
            if !index_of.contains_key(&b.node)
                || !seen_vars.contains(&b.var)
                || b.target > BIND_RADIUS
                || b.cmp > CMP_GT
            {
                return Err(SnapReject::BadBinding(b.node));
            }
        }

        let mut text_of: Vec<Option<usize>> = vec![None; n];
        for (ti, t) in snap.texts().iter().enumerate() {
            let &i = index_of.get(&t.node).ok_or(SnapReject::TextWithoutNode(t.node))?;
            if nodes[i].kind != NODE_KIND_TEXT {
                return Err(SnapReject::TextOnBox(t.node));
            }
            if text_of[i].replace(ti).is_some() {
                return Err(SnapReject::DuplicateText(t.node));
            }
            if t.len as usize > MAX_TEXT_BYTES || std::str::from_utf8(&t.bytes[..t.len as usize]).is_err() {
                return Err(SnapReject::BadText(t.node));
            }
        }
        for (i, nd) in nodes.iter().enumerate() {
            if nd.kind == NODE_KIND_TEXT {
                if text_of[i].is_none() {
                    return Err(SnapReject::MissingText(nd.id));
                }
                if !children[i].is_empty() {
                    return Err(SnapReject::TextHasChildren(nd.id));
                }
            }
        }

        let mut preorder = Vec::with_capacity(n);
        let mut depth = vec![0u16; n];
        let mut stack = vec![root];
        while let Some(i) = stack.pop() {
            preorder.push(i);
            for &c in children[i].iter().rev() {
                depth[c] = depth[i] + 1;
                if depth[c] as usize > MAX_DEPTH {
                    return Err(SnapReject::TooDeep);
                }
                stack.push(c);
            }
        }
        if preorder.len() != n {
            return Err(SnapReject::Disconnected);
        }

        let mut subtree_size = vec![1u32; n];
        for &i in preorder.iter().rev() {
            if let Some(p) = parent[i] {
                subtree_size[p] += subtree_size[i];
            }
        }
        Ok(SceneIndex { n, root, index_of, parent, children, preorder, depth, subtree_size, text_of })
    }

    /// Is `node` inside the subtree of `ancestor` (or equal to it)?
    pub fn in_subtree(&self, ancestor: usize, node: usize) -> bool {
        let mut cur = Some(node);
        while let Some(c) = cur {
            if c == ancestor {
                return true;
            }
            cur = self.parent[c];
        }
        false
    }
}
