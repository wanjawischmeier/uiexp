//! Latest-wins background layout of regions. The render thread hands jobs over through a
//! single-slot mailbox (no queue growth, never blocks) and receives complete results. For now
//! one job covers every region.

use crate::gfx::{Rect, NO_CLIP};
use crate::layout::layout_region;
use crate::scene::{FlatScene, Handle, SceneVersion};
use crate::text::{self, AtlasImage, GlyphList, Shaped, TextEngine};
use log::warn;
use std::{
    sync::{mpsc::{self, Receiver}, Arc, Condvar, Mutex},
    thread,
    time::Duration,
};

/// A region and the size the scaffold gave it.
pub struct RegionBox {
    pub handle: Handle,
    pub w: f32,
    pub h: f32,
}

/// One region's content, relative to the region's top-left corner.
pub struct RegionLayout {
    pub handle: Handle,
    pub rects: Vec<Rect>,  // [0] is the region node itself (hidden nodes have alpha 0)
    pub glyphs: GlyphList, // batches index into `rects`
}

pub struct LayoutResult {
    pub version: u64,
    pub regions: Vec<RegionLayout>,
    pub atlas: Arc<AtlasImage>, // the atlas the glyph UVs refer to
}

struct Job {
    version: u64,
    scene: Arc<SceneVersion>,
    regions: Vec<RegionBox>,
    scale: f32,
}

struct Mailbox {
    slot: Mutex<Option<Job>>,
    wake: Condvar,
}

pub struct LayoutWorker {
    mailbox: Arc<Mailbox>,
    rx: Receiver<LayoutResult>,
    retired: mpsc::Sender<LayoutResult>,
}

fn build(job: Job, engine: &mut Option<TextEngine>) -> LayoutResult {
    let Job { version, scene, regions, scale } = job;
    let flats: Vec<(&RegionBox, FlatScene)> = regions
        .iter()
        .filter(|r| scene.resolve(r.handle).is_some())
        .map(|r| (r, scene.flatten_from(r.handle.id)))
        .collect();
    let mut shaped = Vec::new();
    if let Some(e) = engine.as_mut() {
        e.retain_regions(|h| scene.resolve(h).is_some() && scene.is_region(h.id));
        // An atlas reset invalidates what was shaped before it: go through the regions again.
        for _ in 0..2 {
            let epoch = e.epoch();
            shaped = flats.iter().map(|(r, f)| e.shape_texts(r.handle, &f.texts, scale)).collect::<Vec<_>>();
            if e.epoch() == epoch {
                break;
            }
        }
    }
    shaped.resize_with(flats.len(), Vec::new);
    let atlas = engine.as_ref().map_or_else(|| Arc::new(AtlasImage::empty()), |e| e.atlas());

    let mut out = Vec::with_capacity(flats.len());
    for ((region, flat), texts) in flats.iter().zip(&shaped) {
        match build_region(region, flat, texts) {
            Ok(r) => out.push(r),
            Err(e) => warn!("layout of region {} failed: {e}", region.handle.id),
        }
    }
    LayoutResult { version, regions: out, atlas }
}

fn build_region(region: &RegionBox, flat: &FlatScene, texts: &[Option<Arc<Shaped>>]) -> Result<RegionLayout, String> {
    let solved = layout_region(flat, (region.w, region.h), texts).map_err(|e| format!("{e:?}"))?;
    let n = flat.nodes.len();
    let mut hidden: Vec<bool> = Vec::with_capacity(n);
    let mut rects: Vec<Rect> = Vec::with_capacity(n);
    for (i, node) in flat.nodes.iter().enumerate() {
        // parents precede children, so their entries already exist
        let parent = flat.parent[i];
        // The render thread decides whether the region itself shows, so hidden regions are
        // still complete when they are revealed.
        let hide = parent.is_some_and(|p| node.visible == 0 || hidden[p]);
        hidden.push(hide);
        let local = solved.rects[i];
        let (px, py) = parent.map_or((0.0, 0.0), |p| (rects[p].x, rects[p].y));
        let (mut color, mut border_color) = (node.color, node.border_color);
        if hide {
            color[3] = 0.0;
            border_color[3] = 0.0;
        }
        rects.push(Rect {
            x: px + local.x, y: py + local.y, w: local.w, h: local.h,
            color,
            radius: node.radius,
            border_width: node.border_width,
            border_color,
            clip: NO_CLIP,
        });
    }

    let mut glyphs = GlyphList::default();
    text::emit_glyphs(&solved.texts, &hidden, &rects, &mut glyphs);
    Ok(RegionLayout { handle: region.handle, rects, glyphs })
}

impl LayoutWorker {
    pub fn new() -> Self {
        let mailbox = Arc::new(Mailbox { slot: Mutex::new(None), wake: Condvar::new() });
        let (done, rx) = mpsc::channel();
        let (retired, retired_rx) = mpsc::channel::<LayoutResult>();
        let mb = mailbox.clone();
        thread::Builder::new()
            .name("layout-worker".into())
            .spawn(move || {
                let delay = std::env::var("RENDERD_LAYOUT_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
                let mut engine = TextEngine::load();
                loop {
                    let job = {
                        let mut slot = mb.slot.lock().unwrap();
                        loop {
                            if let Some(j) = slot.take() {
                                break j;
                            }
                            slot = mb.wake.wait(slot).unwrap();
                        }
                    };
                    while let Ok(old) = retired_rx.try_recv() { drop(old); }
                    if delay != 0 {
                        thread::sleep(Duration::from_millis(delay));
                    }
                    if done.send(build(job, &mut engine)).is_err() {
                        break;
                    }
                }
            })
            .expect("spawn layout worker");
        Self { mailbox, rx, retired }
    }

    /// Never blocks. Returns false if the mailbox was busy; the caller retries next frame.
    pub fn submit(&mut self, version: u64, scene: Arc<SceneVersion>, regions: Vec<RegionBox>, scale: f32) -> bool {
        let job = Job { version, scene, regions, scale };
        match self.mailbox.slot.try_lock() {
            Ok(mut slot) => {
                let old = slot.replace(job);
                drop(slot);
                drop(old);
                self.mailbox.wake.notify_one();
                true
            }
            Err(_) => false,
        }
    }

    pub fn try_result(&self) -> Option<LayoutResult> {
        self.rx.try_recv().ok()
    }

    /// Release a replaced result on the layout worker.
    pub fn retire(&mut self, old: LayoutResult) {
        let _ = self.retired.send(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::{program::NO_NODE, scene::{Commit, Len, Patch, WireNode, LAYOUT_ROW}};

    #[test]
    fn regions_are_laid_out_in_their_own_box() {
        let mut root = WireNode::new(1, NO_NODE);
        root.layout = LAYOUT_ROW;
        let mut region = WireNode::new(2, 1);
        (region.padding, region.width) = ([10.0; 4], Len::px(5.0)); // the width is ignored
        let mut child = WireNode::new(3, 2);
        (child.width, child.height) = (Len::px(50.0), Len::px(20.0));
        let patches = [root, region, child].map(|node| Patch::Insert { node, before: None, text: None });
        let scene = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches: patches.to_vec() }).unwrap();

        let job = Job {
            version: 7,
            regions: vec![RegionBox { handle: scene.handle(2).unwrap(), w: 300.0, h: 200.0 }],
            scene: Arc::new(scene),
            scale: 1.0,
        };
        let out = build(job, &mut None);
        assert_eq!((out.version, out.regions.len()), (7, 1));
        let rects: Vec<_> = out.regions[0].rects.iter().map(|r| (r.x, r.y, r.w, r.h)).collect();
        assert_eq!(rects, [(0.0, 0.0, 300.0, 200.0), (10.0, 10.0, 50.0, 20.0)]);
    }
}
