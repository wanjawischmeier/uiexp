//! Turns the scaffold solve and the regions' contents into instances, and a list of what to
//! draw. Paint and visibility come from the newest scene, so they don't wait for the worker.
//!
//! The content of each region has its own range of instances, relative to the region's corner.
//! It is written again only if something it is made from changes; moving, easing and dragging
//! only change the position table, and moving the window only its first entry. The boxes the
//! scaffold places, with skeletons and barriers, share one range of the window.
//!
//! What a window may draw is limited by area, so that overlapping boxes cannot keep the GPU
//! busy for longer than a frame.
//!
//! - `look`: the pending edits, by node.
//! - `lift`: how nodes are drawn away from their slot.
//! - `content`: the content of regions.
//! - `work`: what one compose has put together so far.
//! - `painted`: what a window keeps from one compose to the next.

mod content;
mod lift;
mod look;
mod painted;
#[cfg(test)]
mod tests;
mod work;

pub use painted::{Key, Painted};

use super::{
    cover::{common, size, Extent},
    ladder::Rung,
    RegionCache,
};
use crate::gfx::{Draw, Entry, Instance, Ranges, Rect, Uploads, Write, MAX_RECTS, MAX_SLOTS};
use crate::layout::{Clip, Placed, Scaffold};
use crate::scene::{Edits, Handle, SceneVersion};
use lift::Lift;
use log::warn;
use look::{Look, Looks};
use proto::{
    caps::MAX_AREA,
    scene::{WireNode, FLAG_EASE, LAYOUT_STACK},
};
use std::hash::{DefaultHasher, Hash, Hasher};
use work::{take, Open, Work, BOXES};

/// Drawn over old content that is clipped to a new box: it can't be interacted with.
const BARRIER: [f32; 4] = [0.45, 0.5, 0.65, 0.3];

/// The time constant of position easing.
const EASE_SECONDS: f32 = 0.05;

/// Room in the position table of every window. More is added by doubling.
const MIN_SLOTS: usize = 16;

fn hash(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Everything composing needs besides its input and output. Shared by all windows.
pub struct Scratch {
    pub solver: Scaffold,
    looks: Looks,
    work: Work,
}

impl Scratch {
    pub fn new() -> Scratch {
        Scratch { solver: Scaffold::new(), looks: Looks::default(), work: Work::default() }
    }

    /// What the last compose changed.
    pub fn uploads(&self) -> &Uploads {
        &self.work.uploads
    }
}

struct Composer<'a> {
    scene: &'a SceneVersion,
    looks: &'a Looks,
    scale: f32,
    surface: (f32, f32), // the size of the window
    keep: f32,           // of ease offsets
    instances: Option<u64>,
    work: &'a mut Work,
    ranges: &'a mut Ranges,
    out: &'a mut Painted,
}

/// `placed` must be the scaffold solve of `scene`.
#[allow(clippy::too_many_arguments)]
pub fn compose(
    scene: &SceneVersion,
    placed: &[Placed],
    cache: &mut RegionCache,
    edits: &Edits,
    scale: f32,
    settled: bool, // input has settled: regions may leave their fallback
    scratch: &mut Scratch,
    ranges: &mut Ranges,
    out: &mut Painted,
) {
    let Scratch { solver, looks, work } = scratch;
    looks.read(scene, edits);
    let looks: &Looks = looks;
    work.clear();
    let surface = placed.first().map_or((0.0, 0.0), |root| (root.rect.w, root.rect.h));
    work.grain = surface.0 * surface.1;
    let dt = match (out.eased, out.now) {
        (Some(last), Some(now)) => now.saturating_duration_since(last).as_secs_f32(),
        _ => 0.0,
    };
    out.eased = out.now;
    out.pass += 1;
    (out.moving, out.starved) = (false, false);
    out.retain(scene, placed, ranges);
    let mut c = Composer {
        scene,
        looks,
        scale,
        surface,
        keep: (-dt / EASE_SECONDS).exp(),
        instances: (edits.instances().len() > 0).then(|| scene.seq()),
        work,
        ranges,
        out,
    };
    // what is raised stays below the later children of a stack at the root, such as dialogs
    let layered = scene.root().filter(|&root| scene.node(root).is_some_and(|n| n.layout == LAYOUT_STACK));
    for at in placed.iter().filter(|at| at.visible) {
        let (Some(node), Some(handle)) = (scene.node(at.id), scene.handle(at.id)) else { continue };
        if layered == Some(at.parent) {
            c.work.layers.push([c.work.normal.len(), c.work.raised.len()]);
        }
        let lift = c.enter(at, node, handle);
        let rect = paint(node, at, looks.get(handle));
        c.add_box(&rect, &lift);
        if !at.region {
            continue;
        }
        let skeleton = scene.skeleton(at.id);
        let (rung, content) = cache.choose(handle, node.fallback, skeleton.is_some(), settled);
        if let Some(content) = content {
            c.add_content(at, handle, content, rung == Rung::Final, &lift);
            if rung == Rung::ClipOld {
                c.add_box(&Rect { color: BARRIER, border_width: 0.0, border_color: [0.0; 4], ..rect }, &lift);
            }
        } else if let (Rung::Skeleton, Some(id)) = (rung, skeleton) {
            solver.solve_skeleton(scene, at, id, scale, edits);
            for boxed in solver.placed().iter().filter(|b| b.visible) {
                let (Some(node), Some(handle)) = (scene.node(boxed.id), scene.handle(boxed.id)) else { continue };
                c.add_box(&paint(node, boxed, looks.get(handle)), &lift);
            }
        }
    }
    c.finish();
}

/// A scaffold-placed box in the paint of the newest scene and the pending edits.
fn paint(node: &WireNode, at: &Placed, look: Option<&Look>) -> Rect {
    Rect {
        x: at.rect.x,
        y: at.rect.y,
        w: at.rect.w,
        h: at.rect.h,
        color: look.and_then(|l| l.color).unwrap_or(node.color),
        radius: node.radius,
        border_width: node.border_width,
        border_color: look.and_then(|l| l.border_color).unwrap_or(node.border_color),
        clip: at.clip,
    }
}

impl Composer<'_> {
    /// Go on to the next box in paint order. Returns how it is drawn away from its slot.
    fn enter(&mut self, at: &Placed, node: &WireNode, handle: Handle) -> Lift {
        while self.work.open.last().is_some_and(|o| o.id != at.parent) {
            self.work.open.pop();
        }
        let parent = self.work.open.last().copied();
        let (slot, look) = ((at.rect.x, at.rect.y), self.looks.get(handle));
        let eased = match parent {
            Some(p) if p.eases => self.out.ease((p.handle, p.at), (handle, slot), look, self.keep),
            _ => None,
        };
        let lift = parent.map_or(Lift::default(), |p| p.lift).within(eased, look, slot, at.clip);
        if !at.region {
            let eases = node.flags & FLAG_EASE != 0;
            self.work.open.push(Open { id: at.id, handle, at: slot, lift, eases });
        }
        lift
    }

    fn add_box(&mut self, rect: &Rect, lift: &Lift) {
        let index = self.work.boxes.len() as u32;
        if !rect.shows() || index as usize >= MAX_RECTS {
            return;
        }
        let entry = lift.entry((0.0, 0.0), rect.clip, self.scale);
        let entries = &mut self.work.uploads.boxes;
        if entries.last() != Some(&entry) {
            entries.push(entry); // neighbours mostly share one
        }
        // counted from the first box; `finish` knows where that is
        self.work.boxes.push(Instance::rect(rect, entries.len() - 1));
        let bounds = seen(&[rect.x, rect.y, rect.w, rect.h], &entry, self.surface);
        let cover = if rect.opaque() { bounds } else { [0.0; 4] };
        let draw = Draw { page: BOXES, start: index, end: index + 1 };
        self.work.draw(lift.raised, draw, Extent { bounds, cover, area: size(bounds) });
    }

    /// Place the window's own range and put the draws together, up to the area limit.
    fn finish(self) {
        let Composer { work, ranges, out, .. } = self;
        let pass = out.pass;
        out.eases.retain(|_, e| e.pass == pass);
        let free = &mut out.slots.free;
        out.lifted.retain(|_, &mut (slot, last)| {
            if last != pass {
                free.push(slot);
            }
            last == pass
        });

        let slots = out.slots.entries.len();
        if slots > out.boxes_at as usize {
            out.boxes_at = slots.next_power_of_two().clamp(MIN_SLOTS, MAX_SLOTS) as u32;
        }
        let boxes_at = out.boxes_at as usize;
        work.boxes.iter_mut().for_each(|b| b.shift_entry(boxes_at));
        out.starved |= !ranges.fit(&mut out.table, boxes_at + work.uploads.boxes.len());
        out.starved |= !ranges.fit(&mut out.boxes, work.boxes.len());
        if let Some(range) = &out.boxes {
            let bytes: &[u8] = bytemuck::cast_slice(&work.boxes);
            let written = hash((range.page, range.start, bytes));
            if written != out.boxes_written {
                out.boxes_written = written;
                let first = work.uploads.instances.len();
                work.uploads.instances.extend_from_slice(&work.boxes);
                let instances = first..work.uploads.instances.len();
                work.uploads.writes.push(Write { page: range.page, start: range.start, instances });
            }
        }
        // what is on top is what the user is holding, so it comes first here
        let mut left = MAX_AREA * work.grain;
        let raised = take(&work.raised, &mut left);
        let normal = take(&work.normal, &mut left);
        if normal.len() + raised.len() < work.normal.len() + work.raised.len() && !out.warned {
            out.warned = true;
            warn!("a window draws more than {MAX_AREA} times its area; the rest is left out");
        }
        out.draws.clear();
        if out.table.is_none() {
            return;
        }
        let ends = work.layers.iter().copied().chain([[work.normal.len(), work.raised.len()]]);
        let mut from = [0; 2];
        for to in ends {
            for (i, list) in [normal, raised].into_iter().enumerate() {
                for piece in &list[from[i].min(list.len())..to[i].min(list.len())] {
                    out.show(piece);
                }
            }
            from = to;
        }
    }
}

/// Which part of the window a rect with this entry covers.
fn seen(&[x, y, w, h]: &[f32; 4], entry: &Entry, surface: (f32, f32)) -> Clip {
    let (x, y) = (x + entry.offset[0], y + entry.offset[1]);
    common(common([x, y, x + w, y + h], entry.clip), [0.0, 0.0, surface.0, surface.1])
}
