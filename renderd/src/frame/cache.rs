//! The newest content of each region, and which regions need a job. Render thread only. The
//! title of the window is kept like a region, as its glyphs are in the same atlas, but never
//! counts as a visible one: nothing waits for it.

use super::ladder::{self, Rung};
use crate::layout::Placed;
use crate::scene::{Handle, SceneVersion, TITLE};
use crate::worker::{Inputs, RegionLayout};
use proto::program::NodeId;
use std::{collections::HashMap, sync::Arc};

struct Region {
    wanted: Inputs,
    visible: bool,
    requested: bool, // nothing to submit: a job is under way or the content matches
    content: Option<Arc<RegionLayout>>,
    next: Option<Arc<RegionLayout>>, // arrived while old content is held on screen
    held: Option<Rung>,         // the fallback to stay on until input settles
    rung: Rung,                 // shown at the last compose
    pass: u64, // of the last update that saw this region
}

impl Region {
    fn newest(&self) -> Option<&RegionLayout> {
        self.next.as_deref().or(self.content.as_deref())
    }

    /// What the rung draws.
    fn on_screen(&self) -> Option<&Arc<RegionLayout>> {
        match self.rung {
            Rung::Final | Rung::Previous | Rung::ClipOld => self.content.as_ref(),
            Rung::Skeleton | Rung::Blank => None,
        }
    }

    fn matches(&self) -> bool {
        self.newest().is_some_and(|c| c.inputs == self.wanted)
    }
}

pub struct RegionCache {
    regions: HashMap<Handle, Region>,
    epoch: u64, // of the atlas the cached glyphs refer to
    pass: u64,
}

impl RegionCache {
    pub fn new() -> RegionCache {
        RegionCache { regions: HashMap::new(), epoch: 0, pass: 0 }
    }

    /// Of the newest content. There is none from an earlier one.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Whether a visible region is waiting for a result that it would show.
    pub fn pending(&self, settled: bool) -> bool {
        self.regions.values().any(|r| r.visible && r.requested && !r.matches() && (settled || r.held.is_none()))
    }

    /// Whether any region is being held on a fallback.
    pub fn holding(&self) -> bool {
        self.regions.values().any(|r| r.held.is_some())
    }

    /// Input has settled: end all holds and take over what arrived meanwhile.
    pub fn release(&mut self, mut retire: impl FnMut(Arc<RegionLayout>)) {
        for region in self.regions.values_mut() {
            region.held = None;
            if let Some(next) = region.next.take() {
                if let Some(old) = region.content.replace(next) {
                    retire(old);
                }
            }
        }
    }

    /// The rung of every visible region, as of the last compose.
    pub fn shown(&self) -> impl Iterator<Item = (NodeId, Rung)> + '_ {
        self.regions.iter().filter(|(_, r)| r.visible).map(|(h, r)| (h.id, r.rung))
    }

    /// The revision of the content a region draws, if it has any.
    pub fn content_rev(&self, handle: Handle) -> Option<u64> {
        Some(self.regions.get(&handle)?.content.as_ref()?.inputs.rev)
    }

    /// Pick and record the region's rung. The content is what to draw on it, if any.
    pub fn choose(&mut self, handle: Handle, fallback: u8, has_skeleton: bool, settled: bool) -> (Rung, Option<&RegionLayout>) {
        let Some(region) = self.regions.get_mut(&handle) else { return (Rung::Blank, None) };
        let fit = region.content.as_ref().map(|c| ladder::fit(c.inputs, region.wanted));
        let selected = ladder::select(fit, fallback, has_skeleton);
        (region.rung, region.held) = ladder::steady(selected, region.held, settled);
        (region.rung, region.on_screen().map(|c| &**c))
    }

    /// The content a region has on screen since the last compose, and on which rung.
    pub fn on_screen(&self, handle: Handle) -> Option<(Rung, &Arc<RegionLayout>)> {
        let region = self.regions.get(&handle)?;
        Some((region.rung, region.on_screen()?))
    }

    #[cfg(test)]
    fn content(&self, handle: Handle) -> Option<&RegionLayout> {
        self.regions.get(&handle)?.content.as_deref()
    }

    /// Take over the regions of a new scaffold solve. `placed` must belong to `scene`.
    pub fn update(&mut self, scene: &SceneVersion, placed: &[Placed], scale: f32, mut retire: impl FnMut(Arc<RegionLayout>)) {
        self.pass += 1;
        let pass = self.pass;
        for at in placed.iter().filter(|p| p.region) {
            let (Some(handle), Some(rev)) = (scene.handle(at.id), scene.revision(at.id)) else { continue };
            let wanted = Inputs { rev, order: at.order, w: at.rect.w, h: at.rect.h, scale };
            self.want(handle, wanted, at.visible);
        }
        self.want(TITLE, Inputs { rev: scene.title_rev(), order: 0, w: 0.0, h: 0.0, scale }, false);
        self.regions.retain(|_, region| {
            let keep = region.pass == pass;
            if !keep {
                for content in [region.content.take(), region.next.take()].into_iter().flatten() {
                    retire(content);
                }
            }
            keep
        });
    }

    /// What the layouts take, in bytes.
    pub fn bytes(&self) -> usize {
        self.regions.values().flat_map(|r| [&r.content, &r.next]).flatten().map(|l| l.bytes()).sum()
    }

    /// Drop all layouts. They are asked for again with the next `requests`.
    pub fn clear(&mut self, mut retire: impl FnMut(Arc<RegionLayout>)) {
        for region in self.regions.values_mut() {
            [region.content.take(), region.next.take()].into_iter().flatten().for_each(&mut retire);
            (region.held, region.requested) = (None, false);
        }
    }

    fn want(&mut self, handle: Handle, wanted: Inputs, visible: bool) {
        let pass = self.pass;
        let region = self.regions.entry(handle).or_insert(Region {
            wanted,
            visible,
            requested: false,
            content: None,
            next: None,
            held: None,
            rung: Rung::Blank,
            pass,
        });
        if region.wanted != wanted {
            region.wanted = wanted;
            region.requested = region.matches();
        } else if region.visible != visible && !region.matches() {
            region.requested = false; // post again, with the new priority
        }
        (region.visible, region.pass) = (visible, pass);
    }

    /// The newest title, if its glyphs are still in the atlas.
    pub fn title(&self) -> Option<&Arc<RegionLayout>> {
        self.regions.get(&TITLE)?.content.as_ref()
    }

    /// Call `post(region, inputs, visible)` for every region that needs a job, in paint order,
    /// and then for the title.
    pub fn requests(&mut self, scene: &SceneVersion, placed: &[Placed], mut post: impl FnMut(Handle, Inputs, bool)) {
        for at in placed.iter().filter(|p| p.region) {
            let Some(handle) = scene.handle(at.id) else { continue };
            let Some(region) = self.regions.get_mut(&handle) else { continue };
            if !region.requested {
                region.requested = true;
                post(handle, region.wanted, region.visible);
            }
        }
        if let Some(title) = self.regions.get_mut(&TITLE).filter(|t| !t.requested) {
            title.requested = true;
            post(TITLE, title.wanted, true); // or it might never have its turn
        }
    }

    /// Take a finished layout. The results of one region must arrive in the order they were
    /// made; regions finish in any order.
    pub fn accept(&mut self, layout: Arc<RegionLayout>, mut retire: impl FnMut(Arc<RegionLayout>)) {
        if layout.epoch < self.epoch {
            // shaped before the atlas was cleared: its glyphs are gone, so ask again
            if let Some(region) = self.regions.get_mut(&layout.handle) {
                if !region.matches() {
                    region.requested = false;
                }
            }
            return retire(layout);
        }
        if layout.epoch > self.epoch {
            // the atlas was cleared: all older glyphs are gone
            self.epoch = layout.epoch;
            for region in self.regions.values_mut() {
                for content in [region.content.take(), region.next.take()].into_iter().flatten() {
                    retire(content);
                }
                region.held = None;
                region.requested = false;
            }
        }
        let Some(region) = self.regions.get_mut(&layout.handle) else { return retire(layout) };
        // a late result never replaces content that fits better
        let wanted = region.wanted;
        if region.newest().is_some_and(|c| ladder::fit(c.inputs, wanted) > ladder::fit(layout.inputs, wanted)) {
            return retire(layout);
        }
        region.requested |= layout.inputs == region.wanted;
        // held old content must not change under the user
        let slot = if region.held == Some(Rung::ClipOld) { &mut region.next } else { &mut region.content };
        if let Some(old) = slot.replace(layout) {
            retire(old);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Scaffold;
    use crate::text::GlyphList;
    use proto::{program::NO_NODE, scene::{Commit, Patch, WireNode, LAYOUT_ROW}};

    fn requests(cache: &mut RegionCache, scene: &SceneVersion, solver: &Scaffold) -> Vec<(Handle, Inputs)> {
        let mut out = Vec::new();
        cache.requests(scene, solver.placed(), |h, inputs, _| out.push((h, inputs)));
        out.retain(|(h, _)| *h != TITLE);
        out
    }

    fn layout((handle, inputs): (Handle, Inputs), epoch: u64) -> Arc<RegionLayout> {
        let (nodes, rects, glyphs) = (Vec::new(), Vec::new(), GlyphList::default());
        Arc::new(RegionLayout::new(handle, inputs, epoch, nodes, rects, glyphs))
    }

    #[test]
    fn held_old_content_stays_until_release() {
        let mut root = WireNode::new(1, NO_NODE);
        root.layout = LAYOUT_ROW;
        let patches = [root, WireNode::new(2, 1)].map(|node| Patch::Insert { node, before: None, text: None });
        let scene = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches: patches.to_vec() }).unwrap();
        let (mut solver, mut cache) = (Scaffold::new(), RegionCache::new());
        let mut resize = |cache: &mut RegionCache, width| {
            solver.solve(&scene, (width, 50.0), 1.0, &crate::scene::Edits::default());
            cache.update(&scene, solver.placed(), 1.0, |_| {});
            requests(cache, &scene, &solver)[0]
        };
        let shown = |cache: &mut RegionCache, handle, settled| {
            let (rung, content) = cache.choose(handle, 0, false, settled);
            (rung, content.map(|c| c.inputs))
        };

        let old = resize(&mut cache, 200.0);
        cache.accept(layout(old, 0), |_| {});
        let new = resize(&mut cache, 300.0);
        assert_eq!(shown(&mut cache, old.0, false), (Rung::ClipOld, Some(old.1)));
        assert!(!cache.pending(false) && cache.pending(true));
        cache.accept(layout(new, 0), |_| {});
        assert!(!cache.pending(true));
        assert_eq!(shown(&mut cache, old.0, false), (Rung::ClipOld, Some(old.1)));
        cache.release(|_| {});
        assert_eq!(shown(&mut cache, old.0, true), (Rung::Final, Some(new.1)));
    }

    #[test]
    fn regions_are_requested_once_per_change() {
        let mut root = WireNode::new(1, NO_NODE);
        root.layout = LAYOUT_ROW;
        let patches = [root, WireNode::new(2, 1), WireNode::new(3, 1)]
            .map(|node| Patch::Insert { node, before: None, text: None });
        let scene = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches: patches.to_vec() }).unwrap();
        let (mut solver, mut cache) = (Scaffold::new(), RegionCache::new());
        let mut resize = |cache: &mut RegionCache, width| {
            solver.solve(&scene, (width, 50.0), 1.0, &crate::scene::Edits::default());
            cache.update(&scene, solver.placed(), 1.0, |_| {});
            requests(cache, &scene, &solver)
        };

        let small = resize(&mut cache, 200.0);
        assert_eq!(small.len(), 2);
        assert!(cache.pending(true));
        assert!(resize(&mut cache, 200.0).is_empty());
        cache.accept(layout(small[0], 0), |_| {});

        let big = resize(&mut cache, 300.0);
        assert_eq!(big.len(), 2);
        // back again: the first region's content matches, the second still has none
        assert_eq!(resize(&mut cache, 200.0), [small[1]]);
        let first = small[0].0;
        cache.accept(layout(big[0], 0), |_| {}); // late, for a box that is gone
        assert_eq!(cache.content(first).unwrap().inputs, small[0].1);

        // a cleared atlas drops the other regions' content
        cache.accept(layout(small[1], 1), |_| {});
        assert!(cache.content(first).is_none() && cache.content(small[1].0).is_some());
        assert_eq!(resize(&mut cache, 200.0), [small[0]]);
        cache.accept(layout(small[0], 1), |_| {});
        assert!(!cache.pending(true));

        // dropped layouts are asked for again
        assert!(cache.bytes() > 0);
        cache.clear(|_| {});
        assert_eq!(cache.bytes(), 0);
        assert_eq!(resize(&mut cache, 200.0).len(), 2);
        cache.accept(layout(small[0], 1), |_| {});

        // a result from before the atlas was cleared is dropped and asked for again
        let wide = resize(&mut cache, 400.0);
        cache.accept(layout(wide[0], 0), |_| {});
        assert_eq!(cache.content(first).unwrap().inputs, small[0].1);
        assert_eq!(requests(&mut cache, &scene, &solver), [wide[0]]);
    }
}
