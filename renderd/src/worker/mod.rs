//! Background layout of regions by a small pool, one job per region. The render thread posts
//! jobs into a mailbox that keeps only the latest job of each region, without ever blocking,
//! and receives one result per finished job.
//!
//! A region is never on two workers at once, so its results arrive in order; results of
//! different regions arrive in any order. Regions whose last job overran the frame budget
//! leave one worker free for the others. All windows share the pool, so a region is known by
//! its window's session too. The workers of one window share its text state, and hold it for
//! shaping only.

use crate::gfx::{Rect, NO_CLIP};
use crate::layout::layout_region;
use crate::scene::{FlatScene, Handle, Reorder, SceneVersion};
use crate::text::{self, Fonts, GlyphList, Shaped, Upload, WindowText};
use log::warn;
use proto::{caps::MAX_REGIONS, program::NodeId};
use std::{
    cell::RefCell,
    collections::HashSet,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver},
        Arc, Condvar, Mutex, MutexGuard, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

/// What a region's content depends on, apart from the window's atlas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Inputs {
    pub rev: u64,   // content revision
    pub order: u64, // of the order previews, 0 without any
    pub w: f32,   // the box the scaffold gave the region
    pub h: f32,
    pub scale: f32,
}

const WORKERS: usize = 3;
const MAX_SLOW: usize = WORKERS - 1; // workers that slow regions may hold at once

/// Tells a region apart from those of other windows, whose handles may be the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    session: u64,
    region: Handle,
}

pub struct Job {
    pub session: u64, // of the window that asked; it takes the result
    pub text: Arc<Mutex<WindowText>>, // of the same window
    pub region: Handle,
    pub inputs: Inputs,
    pub visible: bool, // visible regions go first
    pub budget: Duration, // of a frame: a job that takes longer marks its region as slow
    pub scene: Arc<SceneVersion>,
    pub reorders: Arc<Vec<Reorder>>,
    pub posted: Instant,
}

impl Job {
    fn key(&self) -> Key {
        Key { session: self.session, region: self.region }
    }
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
    pub serial: u64, // tells it apart from every other layout there ever was
    pub handle: Handle,
    pub inputs: Inputs,
    pub epoch: u64,        // of the atlas the glyph UVs refer to
    pub nodes: Vec<ContentNode>, // preorder, [0] is the region node itself
    pub rects: Vec<Rect>,        // parallel to `nodes`
    pub glyphs: GlyphList, // runs index into `rects`
}

impl RegionLayout {
    pub fn new(
        handle: Handle,
        inputs: Inputs,
        epoch: u64,
        nodes: Vec<ContentNode>,
        rects: Vec<Rect>,
        glyphs: GlyphList,
    ) -> RegionLayout {
        static SERIAL: AtomicU64 = AtomicU64::new(1);
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        RegionLayout { serial, handle, inputs, epoch, nodes, rects, glyphs }
    }

    /// The index after the subtree of node `i`.
    pub fn after(&self, i: usize) -> usize {
        self.nodes.get(i).map_or(0, |n| n.end as usize).clamp(i + 1, self.nodes.len().max(i + 1))
    }
}

pub struct RegionResult {
    pub session: u64,
    pub layout: Arc<RegionLayout>,
    pub latency: Duration, // from posting the job until it was done
}

/// Something the render thread is done with, to be freed on the worker.
#[allow(dead_code)] // the fields only exist to be dropped
pub enum Retired {
    Layout(RegionLayout),
    Glyphs(Upload),
    Text(Arc<Mutex<WindowText>>, Receiver<Upload>, Option<Upload>), // of a closed window
}

/// A region on a worker.
struct Running {
    key: Key,
    slow: bool,   // it counted as slow when it was taken
    closed: bool, // its window is gone
}

#[derive(Default)]
struct Slot {
    jobs: Vec<Job>, // at most one per region, oldest first
    running: Vec<Running>,
    slow: HashSet<Key>,  // regions whose last job overran its budget
    discarded: Vec<Job>, // for the worker to drop
}

impl Slot {
    fn put(&mut self, job: Job) {
        match self.jobs.iter_mut().find(|j| j.key() == job.key()) {
            // the newer job keeps the older one's place in the queue
            Some(pending) => {
                let old = std::mem::replace(pending, job);
                self.discard(old);
            }
            None => self.jobs.push(job),
        }
    }

    fn discard(&mut self, job: Job) {
        // if its scene and its window's text are already listed, dropping it frees neither
        let listed = |last: &Job| last.session == job.session && Arc::ptr_eq(&last.scene, &job.scene);
        if !self.discarded.last().is_some_and(listed) {
            self.discarded.push(job);
        }
    }

    /// Forget a window: its pending jobs, and which of its regions are slow.
    fn close(&mut self, session: u64) {
        let mut i = 0;
        while i < self.jobs.len() {
            if self.jobs[i].session == session {
                let job = self.jobs.remove(i);
                self.discard(job);
            } else {
                i += 1;
            }
        }
        self.slow.retain(|key| key.session != session);
        for running in self.running.iter_mut().filter(|r| r.key.session == session) {
            running.closed = true;
        }
    }

    /// The next job a worker may start. Its region stays taken until `done`.
    fn take(&mut self) -> Option<Job> {
        let slow_running = self.running.iter().filter(|r| r.slow).count();
        let free = |job: &Job| {
            !self.running.iter().any(|r| r.key == job.key())
                && (slow_running < MAX_SLOW || !self.slow.contains(&job.key()))
        };
        let next = self
            .jobs
            .iter()
            .position(|j| j.visible && free(j))
            .or_else(|| self.jobs.iter().position(free))?;
        let job = self.jobs.remove(next);
        let key = job.key();
        self.running.push(Running { key, slow: self.slow.contains(&key), closed: false });
        Some(job)
    }

    fn done(&mut self, key: Key, slow: bool) {
        let closed = self.running.iter().any(|r| r.key == key && r.closed);
        self.running.retain(|r| r.key != key);
        if !slow || closed {
            self.slow.remove(&key);
            return;
        }
        if self.slow.iter().filter(|k| k.session == key.session).count() >= MAX_REGIONS {
            // mostly regions that are gone: start over with this window
            self.slow.retain(|k| k.session != key.session);
        }
        self.slow.insert(key);
    }
}

struct Mailbox {
    slot: Mutex<Slot>,
    wake: Condvar,
}

/// Access to the mailbox. Dropping it wakes the workers.
pub struct Post<'a> {
    slot: MutexGuard<'a, Slot>,
    wake: &'a Condvar,
}

impl Post<'_> {
    pub fn add(&mut self, job: Job) {
        self.slot.put(job);
    }
}

impl Drop for Post<'_> {
    fn drop(&mut self) {
        self.wake.notify_all();
    }
}

pub struct LayoutWorker {
    mailbox: Arc<Mailbox>,
    rx: Receiver<RegionResult>,
    retired: mpsc::Sender<Retired>,
    closing: RefCell<Vec<u64>>, // sessions the mailbox still has to forget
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

/// The result, and how long the job waited for the window's text. None if the region is gone.
fn build(job: Job, fonts: Option<&Fonts>) -> Option<(RegionResult, Duration)> {
    let Job { session, text, region, inputs, scene, reorders, posted, .. } = job;
    scene.resolve(region)?;
    let flat = scene.flatten_with(region.id, &reorders);
    let mut waited = Duration::ZERO;
    let (shaped, epoch) = match fonts {
        Some(fonts) => {
            let locking = Instant::now();
            let mut text = text.lock().unwrap();
            waited = locking.elapsed();
            text.retain_regions(scene.seq(), |h| scene.resolve(h).is_some() && scene.is_region(h.id));
            let shaped = text.shape_texts(fonts, region, &flat.texts, inputs.scale);
            (shaped, text.epoch())
        }
        None => (Vec::new(), 0),
    };
    // a failure is answered with empty content, so nothing waits for it again
    let layout = build_region(&scene, region, inputs, epoch, &flat, &shaped).unwrap_or_else(|e| {
        warn!("layout of region {} failed: {e}", region.id);
        RegionLayout::new(region, inputs, epoch, Vec::new(), Vec::new(), GlyphList::default())
    });
    let layout = Arc::new(layout);
    Some((RegionResult { session, layout, latency: posted.elapsed() }, waited))
}

fn run_worker(
    mailbox: &Mailbox,
    fonts: &OnceLock<Option<Fonts>>,
    done: mpsc::Sender<RegionResult>,
    retired: &Mutex<Receiver<Retired>>,
) {
    let delay = Delay::from_env();
    // the first worker loads the fonts, the others wait for it
    let fonts = fonts.get_or_init(Fonts::load).as_ref();
    let mut garbage = Vec::with_capacity(MAX_REGIONS);
    loop {
        let job = {
            let mut slot = mailbox.slot.lock().unwrap();
            loop {
                if let Some(job) = slot.take() {
                    std::mem::swap(&mut slot.discarded, &mut garbage);
                    break job;
                }
                slot = mailbox.wake.wait(slot).unwrap();
            }
        };
        garbage.clear(); // outside the lock
        if let Ok(retired) = retired.try_lock() {
            while let Ok(old) = retired.try_recv() {
                drop(old);
            }
        }
        let (key, budget) = (job.key(), job.budget);
        let started = Instant::now();
        thread::sleep(delay.of(key.region.id));
        let mut waited = Duration::ZERO;
        if let Some((result, lock_wait)) = build(job, fonts) {
            waited = lock_wait;
            // sent before the region is freed, so its results stay in order
            if done.send(result).is_err() {
                break;
            }
        }
        // waiting for another region's shaping does not make this one slow
        let slow = started.elapsed().saturating_sub(waited) > budget;
        mailbox.slot.lock().unwrap().done(key, slow);
        mailbox.wake.notify_all(); // a job may have become free to take
    }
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
        // not `node.parent`: a preview may have moved it
        let parent = flat.parent[i].map_or(node.parent, |p| flat.nodes[p].id);
        nodes.push(ContentNode { handle, parent, end: ends[i] });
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
    Ok(RegionLayout::new(handle, inputs, epoch, nodes, rects, glyphs))
}

impl LayoutWorker {
    pub fn new() -> Self {
        let slot = Slot {
            jobs: Vec::with_capacity(MAX_REGIONS),
            running: Vec::with_capacity(WORKERS),
            slow: HashSet::with_capacity(MAX_REGIONS),
            discarded: Vec::with_capacity(MAX_REGIONS),
        };
        let mailbox = Arc::new(Mailbox { slot: Mutex::new(slot), wake: Condvar::new() });
        let (done, rx) = mpsc::channel();
        let (retired, retired_rx) = mpsc::channel::<Retired>();
        let retired_rx = Arc::new(Mutex::new(retired_rx));
        let fonts = Arc::new(OnceLock::new());
        for i in 0..WORKERS {
            let (mailbox, fonts, done, retired) = (mailbox.clone(), fonts.clone(), done.clone(), retired_rx.clone());
            thread::Builder::new()
                .name(format!("layout-worker-{i}"))
                .spawn(move || run_worker(&mailbox, &fonts, done, &retired))
                .expect("spawn layout worker");
        }
        Self { mailbox, rx, retired, closing: RefCell::default() }
    }

    /// Never blocks. None if the mailbox is busy; the caller retries next frame.
    pub fn post(&self) -> Option<Post<'_>> {
        let mut slot = self.mailbox.slot.try_lock().ok()?;
        for session in self.closing.borrow_mut().drain(..) {
            slot.close(session);
        }
        Some(Post { slot, wake: &self.mailbox.wake })
    }

    /// Cancel the pending jobs of a window that is gone. Never blocks: if the mailbox is busy,
    /// this happens with the next `post`, and results until then go nowhere.
    pub fn close(&self, session: u64) {
        self.closing.borrow_mut().push(session);
        drop(self.post());
    }

    pub fn try_result(&self) -> Option<RegionResult> {
        self.rx.try_recv().ok()
    }

    /// Block until the next result, for at most `timeout`.
    pub fn result_within(&self, timeout: Duration) -> Option<RegionResult> {
        self.rx.recv_timeout(timeout).ok()
    }

    /// Let go of a layout. Whoever holds it last sends it to a worker. Plainly dropping one
    /// would risk freeing it on the render thread.
    pub fn retire_layout(&self, old: Arc<RegionLayout>) {
        if let Some(layout) = Arc::into_inner(old) {
            self.retire(Retired::Layout(layout));
        }
    }

    pub fn retire(&self, old: Retired) {
        let _ = self.retired.send(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::{program::NO_NODE, scene::{Commit, Len, Patch, WireNode, LAYOUT_PLACED, LAYOUT_ROW}};

    fn text() -> Arc<Mutex<WindowText>> {
        Arc::new(Mutex::new(WindowText::new(&text::PagePool::new()).0))
    }

    fn job(region: u64, visible: bool, w: f32) -> Job {
        Job {
            session: 1,
            text: text(),
            region: Handle { id: region as NodeId, generation: region },
            inputs: Inputs { rev: 1, order: 0, w, h: 1.0, scale: 1.0 },
            visible,
            budget: Duration::ZERO,
            scene: Arc::new(SceneVersion::default()),
            reorders: Default::default(),
            posted: Instant::now(),
        }
    }

    #[test]
    fn mailbox_keeps_the_latest_job_and_prefers_visible_regions() {
        let mut slot = Slot::default();
        for j in [job(1, false, 1.0), job(2, true, 2.0), job(1, false, 3.0)] {
            slot.put(j);
        }
        assert_eq!(slot.discarded.len(), 1);
        let order: Vec<_> = std::iter::from_fn(|| slot.take()).map(|j| j.inputs.w).collect();
        assert_eq!(order, [2.0, 3.0]);
    }

    #[test]
    fn a_region_is_on_one_worker_and_slow_regions_leave_one_free() {
        let mut slot = Slot::default();
        let taken = |slot: &mut Slot| slot.take().map(|j| j.region.id);
        slot.put(job(1, true, 1.0));
        assert_eq!(taken(&mut slot), Some(1));
        slot.put(job(1, true, 2.0));
        assert_eq!(taken(&mut slot), None); // still on a worker
        let first = job(1, true, 0.0).key();
        slot.done(first, true);
        assert_eq!(taken(&mut slot), Some(1));
        slot.done(first, true);

        for region in 2..4 {
            slot.done(job(region, true, 0.0).key(), true);
        }
        for region in 1..5 {
            slot.put(job(region, true, 1.0));
        }
        let order: Vec<_> = std::iter::from_fn(|| taken(&mut slot)).collect();
        assert_eq!(order, [1, 2, 4]); // 3 is slow too, and has to wait
        slot.done(first, false);
        assert_eq!(taken(&mut slot), Some(3));
    }

    #[test]
    fn windows_with_the_same_handles_are_kept_apart() {
        let of = |session, w| Job { session, ..job(1, true, w) };
        let taken = |slot: &mut Slot| slot.take().map(|j| (j.session, j.inputs.w));
        let mut slot = Slot::default();
        for j in [of(1, 1.0), of(2, 2.0), of(1, 3.0)] {
            slot.put(j);
        }
        // neither replaces the other's job, and both run at once
        assert_eq!(taken(&mut slot), Some((1, 3.0)));
        assert_eq!(taken(&mut slot), Some((2, 2.0)));
        slot.done(of(2, 0.0).key(), true);
        assert!(!slot.slow.contains(&of(1, 0.0).key()));

        // closing one leaves the other's job and slow mark
        slot.put(of(1, 4.0));
        slot.put(of(2, 5.0));
        slot.close(1);
        slot.done(of(1, 0.0).key(), true); // was still on a worker
        assert_eq!(slot.slow.iter().copied().collect::<Vec<_>>(), [of(2, 0.0).key()]);
        assert_eq!(taken(&mut slot), Some((2, 5.0)));
        assert_eq!(taken(&mut slot), None);
    }

    #[test]
    fn children_of_an_app_placed_region_get_their_rects() {
        let mut root = WireNode::new(1, NO_NODE);
        root.layout = LAYOUT_ROW;
        let mut region = WireNode::new(2, 1);
        (region.layout, region.padding) = (LAYOUT_PLACED, [10.0; 4]); // the padding is ignored
        let mut first = WireNode::new(3, 2);
        (first.place, first.width) = ([20.0, 30.0, 50.0, 40.0], Len::px(500.0));
        let mut second = WireNode::new(4, 2);
        second.place = [100.0, 5.0, 10.0, 10.0];
        let mut inner = WireNode::new(5, 3);
        (inner.width, inner.height) = (Len::px(8.0), Len::px(8.0));
        let patches = [root, region, first, second, inner].map(|node| Patch::Insert { node, before: None, text: None });
        let scene = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches: patches.to_vec() }).unwrap();

        let inputs = Inputs { rev: 1, order: 0, w: 300.0, h: 200.0, scale: 1.0 };
        let job = Job { session: 1, text: text(), region: scene.handle(2).unwrap(), inputs, visible: true, budget: Duration::ZERO, scene: Arc::new(scene), reorders: Default::default(), posted: Instant::now() };
        let (out, _) = build(job, None).unwrap();
        let rects: Vec<_> = out.layout.rects.iter().map(|r| (r.x, r.y, r.w, r.h)).collect();
        // preorder: the region, the first child and what is in it, the second child
        assert_eq!(rects, [(0.0, 0.0, 300.0, 200.0), (20.0, 30.0, 50.0, 40.0), (20.0, 30.0, 8.0, 8.0), (100.0, 5.0, 10.0, 10.0)]);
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

        let inputs = Inputs { rev: 1, order: 0, w: 300.0, h: 200.0, scale: 1.0 };
        let job = Job { session: 7, text: text(), region: scene.handle(2).unwrap(), inputs, visible: true, budget: Duration::ZERO, scene: Arc::new(scene), reorders: Default::default(), posted: Instant::now() };
        let (out, _) = build(job, None).unwrap();
        assert_eq!((out.session, out.layout.inputs), (7, inputs));
        let rects: Vec<_> = out.layout.rects.iter().map(|r| (r.x, r.y, r.w, r.h)).collect();
        assert_eq!(rects, [(0.0, 0.0, 300.0, 200.0), (10.0, 10.0, 50.0, 20.0)]);
        let nodes: Vec<_> = out.layout.nodes.iter().map(|n| (n.handle.id, n.parent, n.end)).collect();
        assert_eq!(nodes, [(2, 1, 2), (3, 2, 2)]);
    }
}
