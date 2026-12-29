//! Background layout of regions, one job per region. The render thread posts jobs into a
//! mailbox that keeps only the latest job of each region, without ever blocking, and receives
//! one result per finished job.

use crate::gfx::{Rect, NO_CLIP};
use crate::layout::layout_region;
use crate::scene::{FlatScene, Handle, SceneVersion};
use crate::text::{self, AtlasImage, GlyphList, Shaped, TextEngine};
use log::warn;
use proto::{caps::MAX_REGIONS, program::NodeId};
use std::{
    sync::{mpsc::{self, Receiver}, Arc, Condvar, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

/// What a region's content depends on, apart from the atlas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Inputs {
    pub rev: u64, // content revision
    pub w: f32,   // the box the scaffold gave the region
    pub h: f32,
    pub scale: f32,
}

pub struct Job {
    pub generation: u64, // of the session; results of older ones are dropped
    pub region: Handle,
    pub inputs: Inputs,
    pub visible: bool, // visible regions go first
    pub scene: Arc<SceneVersion>,
    pub posted: Instant,
}

/// Which scene node a rect of a `RegionLayout` belongs to.
#[derive(Clone, Copy, Debug)]
pub struct ContentNode {
    pub handle: Handle,
    pub parent: NodeId,
    pub end: u32, // index after the node's subtree
}

/// One region's content, relative to the region's top-left corner. It holds every node,
/// hidden or not, with its paint; compose decides what shows.
pub struct RegionLayout {
    pub handle: Handle,
    pub inputs: Inputs,
    pub epoch: u64,        // of the atlas the glyph UVs refer to
    pub nodes: Vec<ContentNode>, // preorder, [0] is the region node itself
    pub rects: Vec<Rect>,        // parallel to `nodes`
    pub glyphs: GlyphList, // batches index into `rects`
}

pub struct RegionResult {
    pub generation: u64,
    pub layout: RegionLayout,
    pub atlas: Arc<AtlasImage>, // holds everything this and all earlier results refer to
    pub latency: Duration,      // from posting the job until it was done
}

/// Something the render thread is done with, to be freed on the worker.
#[allow(dead_code)] // the fields only exist to be dropped
pub enum Retired {
    Layout(RegionLayout),
    Atlas(Arc<AtlasImage>),
}

#[derive(Default)]
struct Slot {
    jobs: Vec<Job>, // at most one per region, oldest first
    replaced: Vec<Arc<SceneVersion>>, // scenes of replaced jobs, for the worker to drop
}

impl Slot {
    fn put(&mut self, job: Job) {
        match self.jobs.iter_mut().find(|j| j.region == job.region) {
            // the newer job keeps the older one's place in the queue
            Some(pending) => {
                let old = std::mem::replace(pending, job);
                self.discard(old.scene);
            }
            None => self.jobs.push(job),
        }
    }

    fn discard(&mut self, scene: Arc<SceneVersion>) {
        // if it is already listed, dropping this reference frees nothing
        if !self.replaced.last().is_some_and(|last| Arc::ptr_eq(last, &scene)) {
            self.replaced.push(scene);
        }
    }

    fn take(&mut self) -> Option<Job> {
        if self.jobs.is_empty() {
            return None;
        }
        let next = self.jobs.iter().position(|j| j.visible).unwrap_or(0);
        Some(self.jobs.remove(next))
    }
}

struct Mailbox {
    slot: Mutex<Slot>,
    wake: Condvar,
}

/// Access to the mailbox. Dropping it wakes the worker.
pub struct Post<'a> {
    slot: MutexGuard<'a, Slot>,
    wake: &'a Condvar,
}

impl Post<'_> {
    pub fn add(&mut self, job: Job) {
        self.slot.put(job);
    }

    /// Cancel all pending jobs.
    pub fn clear(&mut self) {
        while let Some(job) = self.slot.jobs.pop() {
            self.slot.discard(job.scene);
        }
    }
}

impl Drop for Post<'_> {
    fn drop(&mut self) {
        self.wake.notify_one();
    }
}

pub struct LayoutWorker {
    mailbox: Arc<Mailbox>,
    rx: Receiver<RegionResult>,
    retired: mpsc::Sender<Retired>,
}

/// Artificial layout time, for testing: `RENDERD_LAYOUT_DELAY_MS`, optionally only for the
/// region node ids in `RENDERD_LAYOUT_DELAY_REGIONS` (comma separated).
struct Delay {
    time: Duration,
    only: Option<Vec<NodeId>>,
}

impl Delay {
    fn from_env() -> Delay {
        let var = |name| std::env::var(name).ok();
        let ms = var("RENDERD_LAYOUT_DELAY_MS").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        let only = var("RENDERD_LAYOUT_DELAY_REGIONS")
            .map(|v| v.split(',').filter_map(|id| id.trim().parse().ok()).collect());
        Delay { time: Duration::from_millis(ms), only }
    }

    fn of(&self, region: NodeId) -> Duration {
        if self.only.as_ref().map_or(true, |ids| ids.contains(&region)) {
            self.time
        } else {
            Duration::ZERO
        }
    }
}

fn build(job: Job, engine: &mut Option<TextEngine>) -> Option<RegionResult> {
    let Job { generation, region, inputs, scene, posted, .. } = job;
    scene.resolve(region)?;
    let flat = scene.flatten_from(region.id);
    let shaped = match engine.as_mut() {
        Some(e) => {
            e.retain_regions(|h| scene.resolve(h).is_some() && scene.is_region(h.id));
            e.shape_texts(region, &flat.texts, inputs.scale)
        }
        None => Vec::new(),
    };
    let atlas = engine.as_ref().map_or_else(|| Arc::new(AtlasImage::empty()), |e| e.atlas());
    // a failure is answered with empty content, so nothing waits for it again
    let layout = build_region(&scene, region, inputs, atlas.epoch, &flat, &shaped).unwrap_or_else(|e| {
        warn!("layout of region {} failed: {e}", region.id);
        let (nodes, rects, glyphs) = (Vec::new(), Vec::new(), GlyphList::default());
        RegionLayout { handle: region, inputs, epoch: atlas.epoch, nodes, rects, glyphs }
    });
    Some(RegionResult { generation, layout, atlas, latency: posted.elapsed() })
}

fn build_region(
    scene: &SceneVersion,
    handle: Handle,
    inputs: Inputs,
    epoch: u64,
    flat: &FlatScene,
    texts: &[Option<Arc<Shaped>>],
) -> Result<RegionLayout, String> {
    let solved = layout_region(flat, (inputs.w, inputs.h), texts).map_err(|e| format!("{e:?}"))?;
    let n = flat.nodes.len();
    let mut ends = vec![0u32; n];
    for i in (0..n).rev() {
        // children come after their parent, so their entries already exist
        ends[i] = flat.children[i].last().map_or(i as u32 + 1, |&c| ends[c]);
    }
    let mut nodes: Vec<ContentNode> = Vec::with_capacity(n);
    let mut rects: Vec<Rect> = Vec::with_capacity(n);
    for (i, node) in flat.nodes.iter().enumerate() {
        let handle = scene.handle(node.id).ok_or_else(|| format!("node {} is gone", node.id))?;
        nodes.push(ContentNode { handle, parent: node.parent, end: ends[i] });
        // parents precede children, so their entries already exist
        let (px, py) = flat.parent[i].map_or((0.0, 0.0), |p| (rects[p].x, rects[p].y));
        let local = solved.rects[i];
        rects.push(Rect {
            x: px + local.x, y: py + local.y, w: local.w, h: local.h,
            color: node.color,
            radius: node.radius,
            border_width: node.border_width,
            border_color: node.border_color,
            clip: NO_CLIP,
        });
    }

    let mut glyphs = GlyphList::default();
    text::emit_glyphs(&solved.texts, &rects, &mut glyphs);
    Ok(RegionLayout { handle, inputs, epoch, nodes, rects, glyphs })
}

impl LayoutWorker {
    pub fn new() -> Self {
        let slot = Slot { jobs: Vec::with_capacity(MAX_REGIONS), replaced: Vec::with_capacity(MAX_REGIONS) };
        let mailbox = Arc::new(Mailbox { slot: Mutex::new(slot), wake: Condvar::new() });
        let (done, rx) = mpsc::channel();
        let (retired, retired_rx) = mpsc::channel::<Retired>();
        let mb = mailbox.clone();
        thread::Builder::new()
            .name("layout-worker".into())
            .spawn(move || {
                let delay = Delay::from_env();
                let mut engine = TextEngine::load();
                let mut garbage = Vec::with_capacity(MAX_REGIONS);
                loop {
                    let job = {
                        let mut slot = mb.slot.lock().unwrap();
                        loop {
                            if let Some(job) = slot.take() {
                                std::mem::swap(&mut slot.replaced, &mut garbage);
                                break job;
                            }
                            slot = mb.wake.wait(slot).unwrap();
                        }
                    };
                    garbage.clear(); // outside the lock
                    while let Ok(old) = retired_rx.try_recv() {
                        drop(old);
                    }
                    thread::sleep(delay.of(job.region.id));
                    if let Some(result) = build(job, &mut engine) {
                        if done.send(result).is_err() {
                            break;
                        }
                    }
                }
            })
            .expect("spawn layout worker");
        Self { mailbox, rx, retired }
    }

    /// Never blocks. None if the mailbox is busy; the caller retries next frame.
    pub fn post(&self) -> Option<Post<'_>> {
        let slot = self.mailbox.slot.try_lock().ok()?;
        Some(Post { slot, wake: &self.mailbox.wake })
    }

    pub fn try_result(&self) -> Option<RegionResult> {
        self.rx.try_recv().ok()
    }

    /// Block until the next result, for at most `timeout`.
    pub fn result_within(&self, timeout: Duration) -> Option<RegionResult> {
        self.rx.recv_timeout(timeout).ok()
    }

    pub fn retire(&self, old: Retired) {
        let _ = self.retired.send(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::{program::NO_NODE, scene::{Commit, Len, Patch, WireNode, LAYOUT_ROW}};

    fn job(region: u64, visible: bool, w: f32) -> Job {
        Job {
            generation: 1,
            region: Handle { id: region as NodeId, generation: region },
            inputs: Inputs { rev: 1, w, h: 1.0, scale: 1.0 },
            visible,
            scene: Arc::new(SceneVersion::default()),
            posted: Instant::now(),
        }
    }

    #[test]
    fn mailbox_keeps_the_latest_job_and_prefers_visible_regions() {
        let mut slot = Slot::default();
        for j in [job(1, false, 1.0), job(2, true, 2.0), job(1, false, 3.0)] {
            slot.put(j);
        }
        assert_eq!(slot.replaced.len(), 1);
        let order: Vec<_> = std::iter::from_fn(|| slot.take()).map(|j| j.inputs.w).collect();
        assert_eq!(order, [2.0, 3.0]);
    }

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

        let inputs = Inputs { rev: 1, w: 300.0, h: 200.0, scale: 1.0 };
        let job = Job { generation: 7, region: scene.handle(2).unwrap(), inputs, visible: true, scene: Arc::new(scene), posted: Instant::now() };
        let out = build(job, &mut None).unwrap();
        assert_eq!((out.generation, out.layout.inputs), (7, inputs));
        let rects: Vec<_> = out.layout.rects.iter().map(|r| (r.x, r.y, r.w, r.h)).collect();
        assert_eq!(rects, [(0.0, 0.0, 300.0, 200.0), (10.0, 10.0, 50.0, 20.0)]);
        let nodes: Vec<_> = out.layout.nodes.iter().map(|n| (n.handle.id, n.parent, n.end)).collect();
        assert_eq!(nodes, [(2, 1, 2), (3, 2, 2)]);
    }
}
