//! The content of regions: writes it if it has changed, and finds what of it is drawn away from
//! its slot.

use super::{
    hash,
    lift::Lift,
    look::Looks,
    painted::{Calm, Key, Region},
    seen,
    work::{Span, Work},
    Composer,
};
use crate::frame::cover::{common, size, Extent};
use crate::gfx::{drawn_area, rgba8, Draw, Instance, Range, Write, NO_CLIP};
use crate::layout::{intersect, Clip, Placed};
use crate::scene::{Handle, SceneVersion};
use crate::worker::RegionLayout;
use proto::scene::FLAG_EASE;

const NO_CONTAINER: u32 = u32::MAX;

impl Composer<'_> {
    /// The content of the region whose box was added last. `exact`: it is laid out as the
    /// region is now. It may be older: nodes that are gone since keep the paint they were laid
    /// out with.
    pub(super) fn add_content(&mut self, at: &Placed, region: Handle, layout: &RegionLayout, exact: bool, lift: &Lift) {
        // taken out while it is worked on
        let Some(mut r) = self.out.regions.remove(&region) else { return };
        let (paint_seq, instances) = (self.scene.paint_seq(), self.instances);
        let edits = if exact { self.looks.of_region(region) } else { self.looks.of_layout(layout) };
        let calm = Some(Calm { layout: layout.serial, paint_seq, edits, instances });
        if r.calm != calm {
            r.calm = calm;
            // nodes of an older layout may be elsewhere now, so any change can matter
            let paint = if exact { self.scene.paint_revision(at.id).unwrap_or(0) } else { paint_seq };
            let key = Some(Key { layout: layout.serial, exact, paint, edits, instances });
            if r.scanned != key {
                self.find_eased(layout, &mut r.eased);
                r.scanned = key;
            }
        }
        let clip = intersect(at.clip, at.rect);
        self.find_spans(at, region, layout, &r.eased, lift, clip);
        self.out.slots.entries[r.slot as usize] = lift.entry((at.rect.x, at.rect.y), clip, self.scale);

        let len = layout.nodes.len().saturating_sub(1) + layout.glyphs.glyphs.len();
        let lifted = self.work.spans.iter().fold(0, |key, s| hash((key, s.node, s.slot)));
        let wanted = r.scanned.map(|key| (key, lifted));
        if r.written != wanted {
            r.written = None;
            if self.ranges.fit(&mut r.range, len) {
                r.area = self.write(layout, &r);
                r.written = wanted;
            } else {
                self.out.starved = true;
            }
        }
        if let (Some(_), Some(range)) = (r.written, &r.range) {
            let (page, start) = (range.page, range.start);
            if self.work.spans.is_empty() && r.area <= self.work.grain {
                let draw = Draw { page, start, end: start + len as u32 };
                let bounds = common(self.out.slots.entries[r.slot as usize].clip, [0.0, 0.0, self.surface.0, self.surface.1]);
                self.work.draw(lift.raised, draw, Extent { bounds, cover: [0.0; 4], area: r.area });
            } else {
                self.draw_apart(layout, range, r.slot, lift.raised);
            }
        }
        self.out.regions.insert(region, r);
    }

    /// Draw content in pieces: with lifted nodes, some of it is raised and may be anywhere,
    /// and what covers a lot may have to be cut off.
    fn draw_apart(&mut self, layout: &RegionLayout, range: &Range, slot: u32, raised: bool) {
        let (page, mut start) = (range.page, range.start);
        let (entries, surface) = (&self.out.slots.entries, self.surface);
        each(self.scene, self.looks, self.work, layout, slot, raised, |work, raised, instance| {
            let bounds = seen(&instance.rect, &entries[instance.entry()], surface);
            let extent = Extent { bounds, cover: [0.0; 4], area: size(bounds) };
            work.draw(raised, Draw { page, start, end: start + 1 }, extent);
            start += 1;
        });
    }

    /// The visible children of easing containers.
    fn find_eased(&self, layout: &RegionLayout, out: &mut Vec<(u32, u32)>) {
        out.clear();
        let hidden = |i: usize| self.looks.hides(self.scene, layout.nodes[i].handle);
        let mut i = 0;
        while i < layout.nodes.len() {
            if i > 0 && hidden(i) {
                i = layout.after(i);
                continue;
            }
            if self.scene.resolve(layout.nodes[i].handle).is_some_and(|n| n.flags & FLAG_EASE != 0) {
                let mut child = i + 1;
                while child < layout.after(i) {
                    if !hidden(child) {
                        out.push((i as u32, child as u32));
                    }
                    child = layout.after(child);
                }
            }
            i += 1;
        }
    }

    /// Find the nodes drawn away from their slot, and set their entries.
    fn find_spans(
        &mut self,
        at: &Placed,
        region: Handle,
        layout: &RegionLayout,
        eased: &[(u32, u32)],
        lift: &Lift,
        clip: Clip,
    ) {
        self.work.spans.clear();
        self.work.inside.clear();
        self.work.roots.clear();
        self.work.roots.extend(eased.iter().map(|&(container, child)| (child, container)));
        for &node in &self.looks.lifting {
            if let Some(i) = layout.nodes.iter().skip(1).position(|n| n.handle == node) {
                self.work.roots.push((i as u32 + 1, NO_CONTAINER));
            }
        }
        self.work.roots.sort_unstable();
        self.work.roots.dedup_by_key(|r| r.0); // the one with a container is first
        let corner = |i: usize| (at.rect.x + layout.rects[i].x, at.rect.y + layout.rects[i].y);
        for n in 0..self.work.roots.len() {
            let (node, container) = self.work.roots[n];
            let (i, handle) = (node as usize, layout.nodes[node as usize].handle);
            let (slot, look) = (corner(i), self.looks.get(handle));
            let eased = if container == NO_CONTAINER {
                None
            } else {
                let c = container as usize;
                let origin = if c == 0 { (at.rect.x, at.rect.y) } else { corner(c) };
                self.out.ease((layout.nodes[c].handle, origin), (handle, slot), look, self.keep)
            };
            if eased.is_none() && !look.is_some_and(|l| l.at.is_some() || l.raise) {
                continue;
            }
            let outer = self.work.around(node).map_or(*lift, |s| s.lift);
            let own = outer.within(eased, look, slot, clip);
            let Some(slot) = self.out.lifted_slot(region, handle) else { continue };
            self.out.slots.entries[slot as usize] = own.entry((at.rect.x, at.rect.y), clip, self.scale);
            self.work.inside.push(self.work.spans.len());
            self.work.spans.push(Span { node, end: layout.after(i) as u32, slot, lift: own });
        }
    }

    /// Write a region's instances. Returns the area they cover within its box.
    fn write(&mut self, layout: &RegionLayout, r: &Region) -> f32 {
        let Some(range) = &r.range else { return 0.0 };
        let size = (layout.inputs.w, layout.inputs.h);
        let first = self.work.uploads.instances.len();
        let mut area = 0.0;
        each(self.scene, self.looks, self.work, layout, r.slot, false, |work, _, instance| {
            area += drawn_area(instance.rect, NO_CLIP, size);
            work.uploads.instances.push(instance);
        });
        let instances = first..self.work.uploads.instances.len();
        self.work.uploads.writes.push(Write { page: range.page, start: range.start, instances });
        area
    }
}

/// Call `f` for every instance of a region's content: each node and then its glyphs, in paint
/// order, with whether it is raised. Hidden ones take their place too. `slot` and `raised` are
/// for what is in none of the spans in `work`.
fn each(
    scene: &SceneVersion,
    looks: &Looks,
    work: &mut Work,
    layout: &RegionLayout,
    slot: u32,
    raised: bool,
    mut f: impl FnMut(&mut Work, bool, Instance),
) {
    let mut runs = layout.glyphs.runs.iter().peekable();
    let (mut shown_from, mut next) = (0, 0);
    work.inside.clear();
    for (i, meta) in layout.nodes.iter().enumerate() {
        let mut span = work.around(i as u32);
        if work.spans.get(next).is_some_and(|s| s.node as usize == i) {
            work.inside.push(next);
            span = Some(work.spans[next]);
            next += 1;
        }
        let (slot, raised) = span.map_or((slot, raised), |s| (s.slot, s.lift.raised));
        // the region's own box is not in here, but its text is
        if i > 0 && i >= shown_from && looks.hides(scene, meta.handle) {
            shown_from = layout.after(i);
        }
        let hidden = i < shown_from;
        let current = scene.resolve(meta.handle);
        if i > 0 {
            let mut rect = layout.rects[i];
            if let Some(n) = current {
                let look = looks.get(meta.handle);
                rect.color = look.and_then(|l| l.color).unwrap_or(n.color);
                rect.border_color = look.and_then(|l| l.border_color).unwrap_or(n.border_color);
                (rect.radius, rect.border_width) = (n.radius, n.border_width);
            }
            let shows = !hidden && rect.shows();
            f(work, raised, if shows { Instance::rect(&rect, slot as usize) } else { Instance::EMPTY });
        }
        let Some(run) = runs.next_if(|run| run.node as usize == i) else { continue };
        let color = current.and_then(|_| scene.text(meta.handle.id)).map_or(run.color, |t| t.color);
        let color = rgba8(color);
        for glyph in &layout.glyphs.glyphs[run.start as usize..run.end as usize] {
            let instance = if hidden { Instance::EMPTY } else { Instance::glyph(glyph, color, slot as usize) };
            f(work, raised, instance);
        }
    }
}
