//! Pending edits: what behaviours have changed and the app's scene doesn't say yet. renderd
//! never edits the scene; these sit on top of it, for the scaffold solve and compose.

use super::{Handle, Reorder, SceneVersion};
use proto::caps::MAX_EDITS;
use std::{mem::discriminant, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    Color([u8; 4]),
    Border([u8; 4]),
    Visible(bool),
    Size(f32), // along the scaffold row or column
    At(f32, f32), // draw the subtree with its box here; frame only
    Raise,        // draw the subtree on top; frame only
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

#[derive(Default)]
pub struct Edits {
    kept: Vec<(Handle, Change, Life)>,
    frame: Vec<(Handle, Change)>, // of this frame only, on top of `kept`
    seen: Vec<(Handle, Change)>,  // as of the last `changes`
    next: Vec<(Handle, Change)>,  // scratch
    orders: Vec<Order>,
    list: Arc<Vec<Reorder>>, // of `orders`, shared with layout jobs
    seen_list: Arc<Vec<Reorder>>,
    order_rev: u64, // counts new previews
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

    /// Changes whenever the previews in this region's content do. 0 without any.
    pub fn order_key(&self, region: Handle) -> u64 {
        let in_region = self.orders.iter().filter(|o| o.region == Some(region));
        in_region.fold(0, |key, o| key.wrapping_mul(0x100_0000_01b3) ^ o.rev)
    }

    pub fn holds(&self, gesture: u64) -> bool {
        let life = Life::Gesture(gesture);
        self.kept.iter().any(|e| e.2 == life) || self.orders.iter().any(|o| o.life == life)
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
    }

    pub fn cancel(&mut self, gesture: u64) {
        self.kept.retain(|e| e.2 != Life::Gesture(gesture));
        self.orders.retain(|o| o.life != Life::Gesture(gesture));
        self.sync();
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
        self.sync();
    }

    /// Since the last call: (boxes changed, anything changed).
    pub fn changes(&mut self) -> (bool, bool) {
        let reordered = self.list != self.seen_list;
        if reordered {
            self.seen_list = self.list.clone();
        }
        self.next.clear();
        self.next.extend(self.kept.iter().map(|e| (e.0, e.1)));
        self.next.extend_from_slice(&self.frame);
        if self.next == self.seen {
            return (reordered, reordered);
        }
        let boxes = !self.next.iter().filter(|e| e.1.moves_boxes()).eq(self.seen.iter().filter(|e| e.1.moves_boxes()));
        std::mem::swap(&mut self.next, &mut self.seen);
        (boxes || reordered, true)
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
        self.frame.iter().any(|e| matches!(e.1, Change::At(..) | Change::Raise))
    }

    pub fn size(&self, node: Handle) -> Option<f32> {
        self.find(node, |c| match c {
            Change::Size(v) => Some(v),
            _ => None,
        })
    }
}
