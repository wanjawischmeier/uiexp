//! For tests: shows scenes as a window does, with plain memory for a GPU.

use super::{compose, Painted, RegionCache, Scratch, View};
use crate::gfx::{Entry, Instance, Ranges};
use crate::layout::Clip;
use crate::scene::{Edits, SceneVersion};

pub struct Stage {
    pub cache: RegionCache,
    pub painted: Painted,
    pub view: View,
    pub ranges: Ranges,
    scratch: Scratch,
    page: Vec<Instance>,
    table: Vec<Entry>, // of the window; where it is in the page does not matter here
}

/// An instance as the GPU draws it.
#[derive(Clone, Debug, PartialEq)]
pub struct Drawn {
    pub at: (f32, f32),
    pub size: (f32, f32),
    pub clip: Clip,
    pub color: [u8; 4],
    pub glyph: bool,
}

impl Stage {
    pub fn new() -> Stage {
        let mut ranges = Ranges::default();
        ranges.add_page();
        Stage {
            cache: RegionCache::new(),
            painted: Painted::default(),
            view: View::new(),
            ranges,
            scratch: Scratch::new(),
            page: vec![Instance::EMPTY; 4096],
            table: Vec::new(),
        }
    }

    pub fn show(&mut self, scene: &SceneVersion, size: (f32, f32), edits: &Edits) {
        self.scratch.solver.solve(scene, size, 1.0, edits);
        let placed = self.scratch.solver.placed().to_vec();
        self.cache.update(scene, &placed, 1.0, |_| {});
        let (scratch, ranges, painted) = (&mut self.scratch, &mut self.ranges, &mut self.painted);
        compose(scene, &placed, &mut self.cache, edits, 1.0, true, scratch, ranges, painted);
        self.view.update(scene, &placed, &self.cache, &self.painted, edits, |_| {});
        let uploads = self.scratch.uploads();
        for write in &uploads.writes {
            assert_eq!(write.page, 0);
            let start = write.start as usize;
            self.page[start..start + write.instances.len()].copy_from_slice(&uploads.instances[write.instances.clone()]);
        }
        let table = self.painted.table().unwrap();
        self.table.clear();
        self.table.extend_from_slice(table.slots);
        self.table.resize(table.boxes_at as usize, Entry::FIXED);
        self.table.extend_from_slice(&uploads.boxes);
    }

    /// Instances written by the last `show`, apart from scaffold boxes.
    pub fn written_to_regions(&self) -> usize {
        let uploads = self.scratch.uploads();
        let boxes_at = self.painted.table().unwrap().boxes_at as usize;
        let of_boxes = |i: &Instance| i.entry() >= boxes_at;
        let writes = uploads.writes.iter().map(|w| &uploads.instances[w.instances.clone()]);
        writes.filter(|w| !w.iter().any(of_boxes)).map(|w| w.len()).sum()
    }

    /// Instances written by the last `show`.
    pub fn written(&self) -> usize {
        self.scratch.uploads().instances.len()
    }

    /// What is on screen, in paint order.
    pub fn drawn(&self) -> Vec<Drawn> {
        let draws = self.painted.draws();
        let instances = draws.iter().flat_map(|(d, _)| &self.page[d.start as usize..d.end as usize]);
        instances
            .filter(|i| i.rect[2] > 0.0)
            .map(|i| {
                let entry = self.table[i.entry()];
                let [x, y, w, h] = i.rect;
                Drawn {
                    at: (x + entry.offset[0], y + entry.offset[1]),
                    size: (w, h),
                    clip: entry.clip,
                    color: i.color,
                    glyph: i.is_glyph(),
                }
            })
            .collect()
    }
}
