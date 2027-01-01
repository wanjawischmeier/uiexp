//! Pending edits: what behaviours have changed and the app's scene doesn't say yet. renderd
//! never edits the scene; these sit on top of it, for the scaffold solve and compose.

use super::{Handle, Instance, Reorder, SceneVersion};
use proto::{
    caps::{MAX_EDITS, MAX_INSTANCES, RESERVED_ID},
    program::NodeId,
};
use std::{mem::discriminant, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    Color([u8; 4]),
    Border([u8; 4]),
    Visible(bool),
    Size(f32), // along the scaffold row or column
    At(f32, f32), // draw the subtree with its box here; kept only for a dropped card
    Raise,        // draw the subtree on top; likewise
}

impl Change {
    /// Whether the scaffold solve depends on it.
    fn moves_boxes(&self) -> bool {
        matches!(self, Change::Visible(_) | Change::Size(_))
    }
}

/// How long a kept edit stays.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Life {
    Gesture(u64), // the running gesture with this id
    Unacked(u64), // until the app acks the event with this seq...
    Acked(Option<u64>), // ...and the node's region shows content of at least this revision
}

/// An order preview. It goes as soon as the app acks: the app's order is then the truth,
/// and what is on screen stays until the new layout is there.
struct Order {
    reorder: Reorder,
    region: Option<Handle>, // to be laid out again; None: the scaffold does it
    rev: u64,
    life: Life,
}

/// A template instance. It goes when the app acks, having adopted it or not.
struct Pending {
    instance: Instance,
    region: Option<Handle>, // to be laid out again; None: the scaffold does it
    rev: u64,
    life: Life,
}

#[derive(Default)]
pub struct Edits {
    kept: Vec<(Handle, Change, Life)>,
    frame: Vec<(Handle, Change)>, // of this frame only, on top of `kept`
    seen: Vec<(Handle, Change)>,  // as of the last `changes`
    next: Vec<(Handle, Change)>,  // scratch
    orders: Vec<Order>,
    list: Arc<Vec<Reorder>>, // of `orders`, shared with layout jobs
    seen_list: Arc<Vec<Reorder>>,
    order_rev: u64, // counts new previews and instances
    instances: Vec<Pending>,
    instance_rev: u64, // counts changes of `instances`
    seen_instance_rev: u64,
    ids_used: u32, // of the reserved range; never reused
}

fn channels(c: [u8; 4]) -> [f32; 4] {
    c.map(|v| v as f32 / 255.0)
}

impl Edits {
    pub fn begin_frame(&mut self) {
        self.frame.clear();
    }

    /// Change a node for this frame.
    pub fn frame(&mut self, node: Handle, change: Change) {
        if self.frame.len() < MAX_EDITS {
            self.frame.push((node, change));
        }
    }

    /// Change a node until the gesture's end is dealt with. Replaces an older change of the
    /// same kind.
    pub fn keep(&mut self, node: Handle, change: Change, gesture: u64) {
        let life = Life::Gesture(gesture);
        let at = self.kept.iter().position(|e| e.0 == node && discriminant(&e.1) == discriminant(&change));
        match at {
            Some(i) => self.kept[i] = (node, change, life),
            None if self.kept.len() < MAX_EDITS => self.kept.push((node, change, life)),
            None => {}
        }
    }

    /// The order preview of a running gesture.
    pub fn reorder_of(&self, gesture: u64) -> Option<Reorder> {
        self.orders.iter().find(|o| o.life == Life::Gesture(gesture)).map(|o| o.reorder)
    }

    /// Set the order preview of a running gesture, replacing its older one.
    pub fn reorder(&mut self, gesture: u64, reorder: Reorder, region: Option<Handle>) {
        let life = Life::Gesture(gesture);
        self.orders.retain(|o| o.life != life);
        if self.orders.len() < MAX_EDITS {
            self.order_rev += 1;
            self.orders.push(Order { reorder, region, rev: self.order_rev, life });
        }
        self.sync();
    }

    fn sync(&mut self) {
        if !self.orders.iter().map(|o| &o.reorder).eq(self.list.iter()) {
            self.list = Arc::new(self.orders.iter().map(|o| o.reorder).collect());
        }
    }

    pub fn reorders(&self) -> &Arc<Vec<Reorder>> {
        &self.list
    }

    pub fn order_rev(&self) -> u64 {
        self.order_rev
    }

    /// Changes whenever the previews and instances in this region's content do. 0 without
    /// any.
    pub fn order_key(&self, region: Handle) -> u64 {
        let orders = self.orders.iter().map(|o| (o.region, o.rev));
        let instances = self.instances.iter().map(|p| (p.region, p.rev));
        let in_region = orders.chain(instances).filter(|e| e.0 == Some(region));
        in_region.fold(0, |key, (_, rev)| key.wrapping_mul(0x100_0000_01b3) ^ rev)
    }

    pub fn can_instantiate(&self, scene: &SceneVersion, template: NodeId) -> bool {
        self.instances.len() < MAX_INSTANCES && scene.is_template(template)
    }

    /// Set the instance of a running gesture: it has at most one, which keeps its ids while
    /// the gesture asks for the same template. `scene` includes the pending instances.
    pub fn instantiate(
        &mut self,
        gesture: u64,
        scene: &SceneVersion,
        template: NodeId,
        parent: NodeId,
        before: Option<NodeId>,
    ) {
        let Some((template, parent)) = scene.handle(template).zip(scene.handle(parent)) else { return };
        let before = before.and_then(|b| scene.handle(b));
        let life = Life::Gesture(gesture);
        let at = self.instances.iter().position(|p| p.life == life);
        let old = at.map(|i| self.instances[i].instance).filter(|o| o.template == template);
        if old.is_some_and(|o| o.parent == parent && o.before == before) {
            return;
        }
        if at.is_none() && self.instances.len() >= MAX_INSTANCES {
            return;
        }
        let Some(nodes) = scene.plan_instance(template.id, parent.id) else { return };
        let id = match old {
            Some(o) => o.id,
            None => {
                let end = self.ids_used.checked_add(nodes.len() as u32);
                let Some(end) = end.filter(|&end| end < u32::MAX - RESERVED_ID) else { return };
                RESERVED_ID + std::mem::replace(&mut self.ids_used, end)
            }
        };
        self.order_rev += 1;
        self.instance_rev += 1;
        let instance = Instance { id, template, parent, before };
        let pending = Pending { instance, region: scene.region_of(parent.id), rev: self.order_rev, life };
        match at {
            Some(i) => self.instances[i] = pending,
            None => self.instances.push(pending),
        }
    }

    pub fn instances(&self) -> impl ExactSizeIterator<Item = Instance> + '_ {
        self.instances.iter().map(|p| p.instance)
    }

    pub fn instance_rev(&self) -> u64 {
        self.instance_rev
    }

    /// The id of a running gesture's instance.
    pub fn instance_of(&self, gesture: u64) -> Option<NodeId> {
        let life = Life::Gesture(gesture);
        self.instances.iter().find(|p| p.life == life).map(|p| p.instance.id)
    }

    pub fn holds(&self, gesture: u64) -> bool {
        let life = Life::Gesture(gesture);
        self.kept.iter().any(|e| e.2 == life)
            || self.orders.iter().any(|o| o.life == life)
            || self.instances.iter().any(|p| p.life == life)
    }

    /// The gesture ended and reported it as event `seq`.
    pub fn seal(&mut self, gesture: u64, seq: u64) {
        for e in &mut self.kept {
            if e.2 == Life::Gesture(gesture) {
                e.2 = Life::Unacked(seq);
            }
        }
        for o in &mut self.orders {
            if o.life == Life::Gesture(gesture) {
                o.life = Life::Unacked(seq);
            }
        }
        for p in &mut self.instances {
            if p.life == Life::Gesture(gesture) {
                p.life = Life::Unacked(seq);
            }
        }
    }

    pub fn cancel(&mut self, gesture: u64) {
        self.kept.retain(|e| e.2 != Life::Gesture(gesture));
        self.orders.retain(|o| o.life != Life::Gesture(gesture));
        let instances = self.instances.len();
        self.instances.retain(|p| p.life != Life::Gesture(gesture));
        self.instance_rev += u64::from(self.instances.len() != instances);
        self.sync();
    }

    /// Stop waiting for the app to ack event `seq` before a dropped card goes back.
    pub fn give_up(&mut self, seq: u64) {
        self.kept.retain(|e| !(e.2 == Life::Unacked(seq) && matches!(e.1, Change::At(..) | Change::Raise)));
    }

    /// Where a dropped card is held.
    pub fn held(&self, node: Handle) -> Option<(f32, f32)> {
        self.kept.iter().rev().find_map(|&(n, change, _)| match change {
            Change::At(x, y) if n == node => Some((x, y)),
            _ => None,
        })
    }

    /// Drop what the app has acked and now shows itself. `shown` is the revision of the
    /// content a region has on screen, None if it has none that could be out of date.
    pub fn settle(&mut self, scene: &SceneVersion, shown: impl Fn(Handle) -> Option<u64>) {
        self.kept.retain_mut(|(node, _, life)| {
            if scene.resolve(*node).is_none() {
                return false;
            }
            let region = scene.region_of(node.id);
            if let Life::Unacked(seq) = *life {
                if scene.ack_seq() >= seq {
                    *life = Life::Acked(region.and_then(|r| scene.revision(r.id)));
                }
            }
            match *life {
                Life::Acked(need) => need
                    .zip(region.and_then(&shown))
                    .is_some_and(|(need, shown)| shown < need),
                _ => true,
            }
        });
        self.orders.retain(|o| {
            let exists = match o.reorder {
                Reorder::Move { node, anchor, .. } => scene.resolve(node).is_some() && scene.resolve(anchor).is_some(),
                Reorder::Swap { a, b } => scene.resolve(a).is_some() && scene.resolve(b).is_some(),
                Reorder::Remove { node } => scene.resolve(node).is_some(),
            };
            exists && !matches!(o.life, Life::Unacked(seq) if scene.ack_seq() >= seq)
        });
        let instances = self.instances.len();
        self.instances.retain(|p| {
            let exists = scene.resolve(p.instance.template).is_some() && scene.resolve(p.instance.parent).is_some();
            exists && !matches!(p.life, Life::Unacked(seq) if scene.ack_seq() >= seq)
        });
        self.instance_rev += u64::from(self.instances.len() != instances);
        self.sync();
    }

    /// Since the last call: (boxes changed, anything changed).
    pub fn changes(&mut self) -> (bool, bool) {
        let reordered = self.list != self.seen_list;
        if reordered {
            self.seen_list = self.list.clone();
        }
        // either one changes what there is to lay out
        let structure = reordered || self.instance_rev != self.seen_instance_rev;
        self.seen_instance_rev = self.instance_rev;
        self.next.clear();
        self.next.extend(self.kept.iter().map(|e| (e.0, e.1)));
        self.next.extend_from_slice(&self.frame);
        if self.next == self.seen {
            return (structure, structure);
        }
        let boxes = !self.next.iter().filter(|e| e.1.moves_boxes()).eq(self.seen.iter().filter(|e| e.1.moves_boxes()));
        std::mem::swap(&mut self.next, &mut self.seen);
        (boxes || structure, true)
    }

    fn find<T>(&self, node: Handle, pick: impl Fn(Change) -> Option<T>) -> Option<T> {
        let frame = self.frame.iter().rev().copied();
        let kept = self.kept.iter().rev().map(|e| (e.0, e.1));
        frame.chain(kept).filter(|e| e.0 == node).find_map(|e| pick(e.1))
    }

    pub fn color(&self, node: Handle) -> Option<[f32; 4]> {
        self.find(node, |c| match c {
            Change::Color(v) => Some(channels(v)),
            _ => None,
        })
    }

    pub fn border_color(&self, node: Handle) -> Option<[f32; 4]> {
        self.find(node, |c| match c {
            Change::Border(v) => Some(channels(v)),
            _ => None,
        })
    }

    pub fn visible(&self, node: Handle) -> Option<bool> {
        self.find(node, |c| match c {
            Change::Visible(v) => Some(v),
            _ => None,
        })
    }

    pub fn position(&self, node: Handle) -> Option<(f32, f32)> {
        self.find(node, |c| match c {
            Change::At(x, y) => Some((x, y)),
            _ => None,
        })
    }

    pub fn raised(&self, node: Handle) -> bool {
        self.find(node, |c| (c == Change::Raise).then_some(())).is_some()
    }

    /// Whether anything is drawn away from its slot or out of order.
    pub fn lifts(&self) -> bool {
        let kept = self.kept.iter().map(|e| &e.1);
        let mut changes = self.frame.iter().map(|e| &e.1).chain(kept);
        changes.any(|c| matches!(c, Change::At(..) | Change::Raise))
    }

    pub fn size(&self, node: Handle) -> Option<f32> {
        self.find(node, |c| match c {
            Change::Size(v) => Some(v),
            _ => None,
        })
    }
}
