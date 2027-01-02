//! Nodes drawn away from their slot, because they are translated, raised or easing.

use super::look::Look;
use crate::gfx::{Entry, NO_CLIP};
use crate::layout::Clip;

/// How a node and what is in it is drawn away from its slot.
#[derive(Clone, Copy, Default)]
pub(super) struct Lift {
    pub(super) dx: f32,
    pub(super) dy: f32,
    pub(super) translated: bool, // by a behaviour, which overrides easing
    pub(super) raised: bool,
    pub(super) base: Option<Clip>, // clip of the outermost lifted node it belongs to
}

/// An offset from the slot while easing, and whether the node is still drawn on top.
pub(super) type Eased = (f32, f32, bool);

impl Lift {
    /// That of a node with this slot and clip, in something drawn with `self`.
    pub(super) fn within(mut self, eased: Option<Eased>, look: Option<&Look>, slot: (f32, f32), clip: Clip) -> Lift {
        if let Some((dx, dy, raised)) = eased {
            self.raised |= raised;
            self.base.get_or_insert(clip);
            if !self.translated {
                (self.dx, self.dy) = (self.dx + dx, self.dy + dy);
            }
        }
        let Some(look) = look.filter(|l| l.at.is_some() || l.raise) else { return self };
        if let Some((x, y)) = look.at {
            (self.dx, self.dy, self.translated) = (x - slot.0, y - slot.1, true);
        }
        self.raised |= look.raise;
        self.base.get_or_insert(clip);
        self
    }

    /// The entry for what has its origin and its clip here.
    pub(super) fn entry(&self, origin: (f32, f32), clip: Clip, scale: f32) -> Entry {
        let lift = Lift { dx: snap(self.dx, scale), dy: snap(self.dy, scale), ..*self };
        Entry::new([origin.0 + lift.dx, origin.1 + lift.dy], moved(clip, &lift))
    }
}

/// The clip of a lifted rect. What clipped the whole subtree stays where it is, or goes if
/// the subtree is raised; clips inside the subtree move along.
fn moved(clip: Clip, lift: &Lift) -> Clip {
    let Some(base) = lift.base else { return clip };
    let outer = if lift.raised { NO_CLIP } else { base };
    if clip == base {
        return outer;
    }
    let (x0, y0) = ((clip[0] + lift.dx).max(outer[0]), (clip[1] + lift.dy).max(outer[1]));
    [x0, y0, (clip[2] + lift.dx).min(outer[2]).max(x0), (clip[3] + lift.dy).min(outer[3]).max(y0)]
}

/// On physical pixels, like the glyphs in their slots.
fn snap(v: f32, scale: f32) -> f32 {
    if scale > 0.0 { (v * scale).round() / scale } else { v }
}
