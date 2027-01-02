//! What a window keeps between two composes: what it has on the GPU, and what of it to draw.

use super::{
    lift::Eased,
    look::Look,
    work::{Piece, BOXES},
};
use crate::frame::cover::Extent;
use crate::gfx::{Draw, Entry, Range, Ranges, Table, MAX_SLOTS};
use crate::layout::Placed;
use crate::scene::{Handle, SceneVersion};
use proto::caps::{MAX_NODES, MAX_REGIONS};
use std::{collections::HashMap, time::Instant};

const _: () = assert!(MAX_SLOTS >= 1 + MAX_NODES + MAX_REGIONS);

/// Where a child of an easing container was drawn at the last compose.
#[derive(Clone, Copy)]
pub(super) struct Ease {
    pub(super) container: Handle,
    pub(super) slot: (f32, f32),   // relative to the container
    pub(super) at: (f32, f32),     // the slot, on screen
    pub(super) offset: (f32, f32), // from the slot to where the node was drawn
    pub(super) raised: bool,
    pub(super) dragged: bool,      // by a translate, which decides where it is drawn
    pub(super) pass: u64,
}

/// What decides how a region's content looks, apart from lifted nodes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Key {
    pub(super) layout: u64, // serial
    pub(super) exact: bool, // the layout is of the region as it is now
    pub(super) paint: u64,
    pub(super) edits: u64,
    pub(super) instances: Option<u64>, // copies of templates follow those, which have no revision
}

/// While all of this stays the same, so does the look of a region's content, whether the
/// layout is up to date or not. Text that changes makes it outdated, but not different.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Calm {
    pub(super) layout: u64, // serial
    pub(super) paint_seq: u64,
    pub(super) edits: u64,
    pub(super) instances: Option<u64>,
}

pub(super) struct Region {
    pub(super) slot: u32, // of the position table
    pub(super) calm: Option<Calm>, // as of the last compose
    pub(super) range: Option<Range>,
    pub(super) written: Option<(Key, u64)>, // what is in the range; the second one is for lifted nodes
    pub(super) scanned: Option<Key>,        // what `eased` is for
    pub(super) eased: Vec<(u32, u32)>,      // easing containers in the content, each with its visible children
    pub(super) area: f32, // covered by the instances, px², as far as they are within the region's box
    pub(super) pass: u64,
}

/// The first part of the position table. The first entry is the window's own.
pub(super) struct Slots {
    pub(super) entries: Vec<Entry>,
    pub(super) free: Vec<u32>,
}

impl Default for Slots {
    fn default() -> Slots {
        Slots { entries: vec![Entry::FIXED], free: Vec::new() }
    }
}

impl Slots {
    pub(super) fn take(&mut self) -> Option<u32> {
        if let Some(slot) = self.free.pop() {
            return Some(slot);
        }
        if self.entries.len() >= MAX_SLOTS {
            return None;
        }
        self.entries.push(Entry::FIXED);
        Some(self.entries.len() as u32 - 1)
    }
}

/// What a window has on the GPU, and what of it to draw.
#[derive(Default)]
pub struct Painted {
    pub(super) regions: HashMap<Handle, Region>, // hidden ones too
    pub(super) slots: Slots,
    pub(super) table: Option<Range>, // the position table: room for the slots, then the entries of the boxes
    pub(super) boxes_at: u32,        // how much room that is; it only grows
    pub(super) lifted: HashMap<(Handle, Handle), (u32, u64)>, // region and node in it -> slot, pass
    pub(super) boxes: Option<Range>,
    pub(super) boxes_written: u64, // hash
    pub(super) draws: Vec<(Draw, Extent)>, // in paint order
    pub(super) eases: HashMap<Handle, Ease>,
    pub(super) now: Option<Instant>,   // of this compose
    pub(super) eased: Option<Instant>, // of the last one
    pub(super) moving: bool,           // something is on its way to its slot
    pub(super) starved: bool,          // something had no room in any page
    pub(super) warned: bool,           // that it draws too much
    pub(super) pass: u64,
}

impl Painted {
    /// What to draw, in order.
    pub fn draws(&self) -> &[(Draw, Extent)] {
        &self.draws
    }

    /// Where the window is on the surface.
    pub fn at(&self) -> &Entry {
        &self.slots.entries[0]
    }

    /// None if nothing has been composed, or if there was no room.
    pub fn table(&self) -> Option<Table<'_>> {
        let range = self.table.as_ref()?;
        Some(Table { page: range.page, start: range.start, slots: &self.slots.entries, boxes_at: self.boxes_at })
    }

    /// Put the window here on the surface. Its corner has to be on physical pixels.
    pub fn place(&mut self, (x, y): (f32, f32), (w, h): (f32, f32)) {
        self.slots.entries[0] = Entry::new([x, y], [x, y, x + w, y + h]);
    }

    /// The time the next `compose` is for. Without one, nothing moves on.
    pub fn set_time(&mut self, now: Instant) {
        self.now = Some(now);
    }

    /// Whether the next frame will look different by itself.
    pub fn moving(&self) -> bool {
        self.moving || self.starved
    }

    /// Changes whenever a region's content looks different, apart from lifted nodes.
    pub fn key(&self, region: Handle) -> Option<Key> {
        self.regions.get(&region)?.scanned
    }

    /// What the window has on the GPU, in instances.
    pub fn instances(&self) -> usize {
        let regions = self.regions.values().map(|r| &r.range);
        regions.chain([&self.boxes, &self.table]).flatten().map(Range::size).sum()
    }

    /// Give back everything on the GPU. The next compose writes it again: the slots stay, so
    /// that is all it takes.
    pub fn clear(&mut self, ranges: &mut Ranges) {
        for region in self.regions.values_mut() {
            ranges.free(region.range.take());
            region.written = None;
        }
        ranges.free(self.boxes.take());
        ranges.free(self.table.take());
        self.boxes_written = 0;
        self.draws.clear();
    }

    /// Keep the regions that are in `placed`, and only those.
    pub(super) fn retain(&mut self, scene: &SceneVersion, placed: &[Placed], ranges: &mut Ranges) {
        let (slots, pass) = (&mut self.slots, self.pass);
        for at in placed.iter().filter(|at| at.region) {
            let Some(handle) = scene.handle(at.id) else { continue };
            if let Some(region) = self.regions.get_mut(&handle) {
                region.pass = pass;
            } else if let Some(slot) = slots.take() {
                let (calm, range, written, scanned) = (None, None, None, None);
                let region = Region { slot, calm, range, written, scanned, eased: Vec::new(), area: 0.0, pass };
                self.regions.insert(handle, region);
            }
        }
        self.regions.retain(|_, region| {
            let keep = region.pass == pass;
            if !keep {
                ranges.free(region.range.take());
                slots.free.push(region.slot);
            }
            keep
        });
    }

    /// The slot for a lifted node in the content of `region`. It keeps it while it is lifted.
    pub(super) fn lifted_slot(&mut self, region: Handle, node: Handle) -> Option<u32> {
        if let Some((slot, pass)) = self.lifted.get_mut(&(region, node)) {
            *pass = self.pass;
            return Some(*slot);
        }
        // the rest is for the window and its regions
        if self.lifted.len() >= MAX_SLOTS - 1 - MAX_REGIONS {
            return None;
        }
        let slot = self.slots.take()?;
        self.lifted.insert((region, node), (slot, self.pass));
        Some(slot)
    }

    /// Offset a child of an easing container from its slot, towards where it was. None if it
    /// is there, or dragged. `keep` is the part of the last offset that is left.
    pub(super) fn ease(
        &mut self,
        (container, origin): (Handle, (f32, f32)),
        (node, slot): (Handle, (f32, f32)),
        look: Option<&Look>,
        keep: f32,
    ) -> Option<Eased> {
        let rel = (slot.0 - origin.0, slot.1 - origin.1);
        let dragged = look.and_then(|l| l.at);
        let last = self.eases.get(&node).copied();
        let mut offset = match (dragged, last) {
            (Some((x, y)), _) => (x - slot.0, y - slot.1),
            (None, Some(e)) => {
                // relative to the container, so that moving it as a whole is not eased
                let was = if e.container == container {
                    (e.slot.0 - rel.0, e.slot.1 - rel.1)
                } else {
                    (e.at.0 - slot.0, e.at.1 - slot.1)
                };
                // a drag may have rested for a while: the way back starts now
                let keep = if e.dragged { 1.0 } else { keep };
                (was.0 + e.offset.0 * keep, was.1 + e.offset.1 * keep)
            }
            (None, None) => (0.0, 0.0),
        };
        if dragged.is_none() && offset.0.abs() < 0.5 && offset.1.abs() < 0.5 {
            offset = (0.0, 0.0);
        }
        let raised = match dragged {
            Some(_) => look.is_some_and(|l| l.raise),
            None => offset != (0.0, 0.0) && last.is_some_and(|e| e.raised),
        };
        let (dragged, pass) = (dragged.is_some(), self.pass);
        self.eases.insert(node, Ease { container, slot: rel, at: slot, offset, raised, dragged, pass });
        if dragged || offset == (0.0, 0.0) {
            return None;
        }
        self.moving = true;
        Some((offset.0, offset.1, raised))
    }

    /// Draw this after what is already in the list.
    pub(super) fn show(&mut self, piece: &Piece) {
        let mut draw = piece.draw;
        if draw.page == BOXES {
            let Some(range) = &self.boxes else { return };
            draw = Draw { page: range.page, start: range.start + draw.start, end: range.start + draw.end };
        }
        match self.draws.last_mut() {
            Some((last, extent)) if last.joins(&draw) => {
                last.end = draw.end;
                extent.join(&piece.extent);
            }
            _ => self.draws.push((draw, piece.extent)),
        }
    }
}
