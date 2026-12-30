//! Pending edits: what behaviours have changed and the app's scene doesn't say yet. renderd
//! never edits the scene; these sit on top of it, for the scaffold solve and compose.

use super::{Handle, SceneVersion};
use proto::{
    caps::{MAX_DEPTH, MAX_EDITS},
    program::NO_NODE,
};
use std::mem::discriminant;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    Color([u8; 4]),
    Border([u8; 4]),
    Visible(bool),
    Size(f32), // along the scaffold row or column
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

#[derive(Default)]
pub struct Edits {
    kept: Vec<(Handle, Change, Life)>,
    frame: Vec<(Handle, Change)>, // of this frame only, on top of `kept`
    seen: Vec<(Handle, Change)>,  // as of the last `changes`
    next: Vec<(Handle, Change)>,  // scratch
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

    pub fn holds(&self, gesture: u64) -> bool {
        self.kept.iter().any(|e| e.2 == Life::Gesture(gesture))
    }

    /// The gesture ended and reported it as event `seq`.
    pub fn seal(&mut self, gesture: u64, seq: u64) {
        for e in &mut self.kept {
            if e.2 == Life::Gesture(gesture) {
                e.2 = Life::Unacked(seq);
            }
        }
    }

    pub fn cancel(&mut self, gesture: u64) {
        self.kept.retain(|e| e.2 != Life::Gesture(gesture));
    }

    /// Drop what the app has acked and now shows itself. `shown` is the revision of the
    /// content a region has on screen, None if it has none that could be out of date.
    pub fn settle(&mut self, scene: &SceneVersion, shown: impl Fn(Handle) -> Option<u64>) {
        self.kept.retain_mut(|(node, _, life)| {
            if scene.resolve(*node).is_none() {
                return false;
            }
            let region = region_of(scene, *node);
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
    }

    /// Since the last call: (boxes changed, anything changed).
    pub fn changes(&mut self) -> (bool, bool) {
        self.next.clear();
        self.next.extend(self.kept.iter().map(|e| (e.0, e.1)));
        self.next.extend_from_slice(&self.frame);
        if self.next == self.seen {
            return (false, false);
        }
        let boxes = !self.next.iter().filter(|e| e.1.moves_boxes()).eq(self.seen.iter().filter(|e| e.1.moves_boxes()));
        std::mem::swap(&mut self.next, &mut self.seen);
        (boxes, true)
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

    pub fn size(&self, node: Handle) -> Option<f32> {
        self.find(node, |c| match c {
            Change::Size(v) => Some(v),
            _ => None,
        })
    }
}

/// The region whose content holds `node`. None for scaffold nodes.
fn region_of(scene: &SceneVersion, node: Handle) -> Option<Handle> {
    let mut cur = node.id;
    for _ in 0..=MAX_DEPTH {
        if cur == NO_NODE {
            break;
        }
        if scene.is_region(cur) {
            return scene.handle(cur);
        }
        cur = scene.node(cur)?.parent;
    }
    None
}
