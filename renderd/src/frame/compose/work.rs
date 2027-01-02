//! Scratch of one compose: what to upload and what to draw, as far as it is known.

use super::lift::Lift;
use crate::frame::cover::Extent;
use crate::gfx::{Draw, Instance, Uploads};
use crate::scene::Handle;
use proto::program::NodeId;

/// Stands for the window's own range until that has its place.
pub(super) const BOXES: u32 = u32::MAX;

/// A scaffold container whose subtree is not done yet.
#[derive(Clone, Copy)]
pub(super) struct Open {
    pub(super) id: NodeId,
    pub(super) handle: Handle,
    pub(super) at: (f32, f32),
    pub(super) lift: Lift,
    pub(super) eases: bool,
}

/// A lifted node in a region's content, with its subtree.
#[derive(Clone, Copy)]
pub(super) struct Span {
    pub(super) node: u32,
    pub(super) end: u32,
    pub(super) slot: u32,
    pub(super) lift: Lift,
}

/// Something to draw, all of it or nothing.
#[derive(Clone, Copy)]
pub(super) struct Piece {
    pub(super) draw: Draw,
    pub(super) extent: Extent,
}

#[derive(Default)]
pub(super) struct Work {
    pub(super) uploads: Uploads,
    pub(super) boxes: Vec<Instance>,
    pub(super) grain: f32, // pieces cover at most this, if they can be divided
    pub(super) normal: Vec<Piece>,
    pub(super) raised: Vec<Piece>, // drawn after all others of their layer
    pub(super) layers: Vec<[usize; 2]>, // where each but the first starts in those two
    pub(super) open: Vec<Open>,
    pub(super) roots: Vec<(u32, u32)>, // nodes that may be lifted, with the easing container they are in
    pub(super) spans: Vec<Span>,       // in paint order; they nest
    pub(super) inside: Vec<usize>,     // spans around the current node, innermost last
}

impl Work {
    pub(super) fn clear(&mut self) {
        self.uploads.instances.clear();
        self.uploads.writes.clear();
        self.uploads.boxes.clear();
        self.boxes.clear();
        self.normal.clear();
        self.raised.clear();
        self.layers.clear();
        self.open.clear();
        self.spans.clear();
    }

    pub(super) fn draw(&mut self, raised: bool, draw: Draw, extent: Extent) {
        let list = if raised { &mut self.raised } else { &mut self.normal };
        let new_layer = self.layers.last().is_some_and(|l| l[usize::from(raised)] == list.len());
        match list.last_mut() {
            Some(last) if !new_layer && last.draw.joins(&draw) && last.extent.area + extent.area <= self.grain => {
                last.draw.end = draw.end;
                last.extent.join(&extent);
            }
            _ => list.push(Piece { draw, extent }),
        }
    }

    /// The innermost span around `node`. Nodes must be asked for in paint order.
    pub(super) fn around(&mut self, node: u32) -> Option<Span> {
        while let Some(&i) = self.inside.last() {
            if node < self.spans[i].end {
                return Some(self.spans[i]);
            }
            self.inside.pop();
        }
        None
    }
}

/// The first pieces, as far as `left` goes.
pub(super) fn take<'a>(pieces: &'a [Piece], left: &mut f32) -> &'a [Piece] {
    let fits = pieces.iter().take_while(|p| {
        let fits = p.extent.area <= *left;
        if fits {
            *left -= p.extent.area;
        }
        fits
    });
    let n = fits.count();
    &pieces[..n]
}
