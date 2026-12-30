//! Hit-testing against the last composed frame: what the user sees is what takes input.

use crate::frame::DrawList;
use crate::gfx::Rect;
use crate::scene::Handle;

pub fn contains(r: &Rect, x: f32, y: f32) -> bool {
    x >= r.x.max(r.clip[0]) && x < (r.x + r.w).min(r.clip[2])
        && y >= r.y.max(r.clip[1]) && y < (r.y + r.h).min(r.clip[3])
}

/// The topmost node at the point that takes input, then its ancestors, innermost first. A
/// region under the barrier appears twice.
pub fn path(screen: &DrawList, x: f32, y: f32) -> impl Iterator<Item = Handle> + '_ {
    let hit = (0..screen.nodes.len()).rev().find(|&i| screen.nodes[i].live && contains(&screen.rects[i], x, y));
    hit.into_iter().flat_map(move |hit| {
        (0..=hit)
            .rev()
            .filter(move |&i| i == hit || screen.nodes[i].end as usize > hit)
            .map(move |i| screen.nodes[i].handle)
    })
}
