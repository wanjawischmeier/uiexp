//! Background layout of regions by a small pool, one job per region. The render thread posts
//! jobs into a mailbox that keeps only the latest job of each region, without ever blocking,
//! and receives one result per finished job.
//!
//! A region is never on two workers at once, so its results arrive in order; results of
//! different regions arrive in any order. The workers of one window share its text state, and
//! hold it for shaping only.
//!
//! All windows share the pool, and none can keep the others from it:
//! - A window has at most `PER_WINDOW` workers, and one for regions whose last job was slow,
//!   that is, overran the frame budget.
//! - One worker is always left for regions whose last job was fast. New regions don't count as
//!   fast yet, or an app could hold all workers by making new ones.
//! - The window in use goes first, then what is visible. Windows take turns.

use crate::frame::decor;
use crate::gfx::{Rect, NO_CLIP};
use crate::layout::layout_region;
use crate::scene::{FlatScene, Handle, Reorder, SceneVersion, TITLE};
use crate::platform::rt::log_memory;
use crate::text::{self, Fonts, GlyphList, Shaped, Upload, WindowText};
use crate::window::Window;
use log::warn;
use proto::{caps::MAX_REGIONS, program::NodeId, scene::WireText};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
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
const PER_WINDOW: usize = WORKERS - 1;
const MAX_UNPROVEN: usize = WORKERS - 1; // workers for regions that are slow or new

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
    pub visible: bool, // visible regions, of windows that are not covered, go first
    pub budget: Duration, // of a frame: a job that takes longer is slow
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

    /// What it takes in memory.
    pub fn bytes(&self) -> usize {
        use std::mem::size_of;
        size_of::<RegionLayout>()
            + self.nodes.capacity() * size_of::<ContentNode>()
            + self.rects.capacity() * size_of::<Rect>()
            + self.glyphs.glyphs.capacity() * size_of::<text::Glyph>()
            + self.glyphs.runs.capacity() * size_of::<text::TextRun>()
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

/// Something the render thread is done with, to be freed on a thread that nobody waits for.
#[allow(dead_code)] // the fields only exist to be dropped
pub enum Retired {
    Layout(RegionLayout),
    Glyphs(Upload),
    Job(Job),
    Window(Box<Window>),
    Runs(Arc<Mutex<WindowText>>), // only the shaped runs of it, as its lock may be taken
}

fn free(retired: Receiver<Retired>) {
    for old in retired {
        match old {
            Retired::Window(window) => {
                let session = window.session;
                drop(window);
                log_memory(&format!("after the window of session {session} is freed"));
            }
            Retired::Runs(text) => {
                if let Ok(mut text) = text.lock() {
                    text.forget_runs();
                }
            }
            _ => {}
        }
    }
}

/// A region on a worker.
struct Running {
    key: Key,
    speed: Option<Speed>, // when it was taken
    closed: bool,         // its window is gone
}

/// How long the last job of a region took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Speed {
    Fast,
    Slow,
}

#[derive(Default)]
struct Slot {
    jobs: Vec<Job>, // at most one per region, oldest first
    running: Vec<Running>,
    speeds: HashMap<Key, Speed>,
    front: Option<u64>,      // session of the window in use
    turns: HashMap<u64, u64>, // when each window had its last job taken, as counted by `taken`
    taken: u64,
    discarded: Vec<Job>, // to be freed elsewhere
}

impl Slot {
    fn put(&mut self, job: Job) {
        match self.jobs.iter_mut().find(|j| j.key() == job.key()) {
            // the newer job keeps the older one's place in the queue
            Some(pending) => self.discarded.push(std::mem::replace(pending, job)),
            None => self.jobs.push(job),
        }
    }

    /// Forget a window.
    fn close(&mut self, session: u64) {
        let mut i = 0;
        while i < self.jobs.len() {
            if self.jobs[i].session == session {
                self.discarded.push(self.jobs.remove(i));
            } else {
                i += 1;
            }
        }
        self.speeds.retain(|key, _| key.session != session);
        self.turns.remove(&session);
        for running in self.running.iter_mut().filter(|r| r.key.session == session) {
            running.closed = true;
        }
    }

    fn may_run(&self, key: Key) -> bool {
        let count = |wanted: &dyn Fn(&Running) -> bool| self.running.iter().filter(|r| wanted(r)).count();
        let speed = self.speeds.get(&key).copied();
        let own = |r: &Running| r.key.session == key.session;
        count(&|r| r.key == key) == 0
            && count(&own) < PER_WINDOW
            && (speed == Some(Speed::Fast) || count(&|r| r.speed != Some(Speed::Fast)) < MAX_UNPROVEN)
            && (speed != Some(Speed::Slow) || count(&|r| own(r) && r.speed == Some(Speed::Slow)) == 0)
    }

    /// The next job a worker may start. Its region stays taken until `done`.
    fn take(&mut self) -> Option<Job> {
        let turn = |job: &Job| self.turns.get(&job.session).copied().unwrap_or(0);
        let free = self.jobs.iter().enumerate().filter(|(_, job)| self.may_run(job.key()));
        // of equal ones, the first is taken
        let (next, _) = free.min_by_key(|(_, job)| (Some(job.session) != self.front, !job.visible, turn(job)))?;
        let job = self.jobs.remove(next);
        let key = job.key();
        self.taken += 1;
        self.turns.insert(job.session, self.taken);
        self.running.push(Running { key, speed: self.speeds.get(&key).copied(), closed: false });
        Some(job)
    }

    fn done(&mut self, key: Key, slow: bool) {
        let closed = self.running.iter().any(|r| r.key == key && r.closed);
        self.running.retain(|r| r.key != key);
        if closed {
            return;
        }
        let of_window = self.speeds.keys().filter(|k| k.session == key.session).count();
        if of_window > MAX_REGIONS && !self.speeds.contains_key(&key) {
            // mostly regions that are gone: start over with this window
            self.speeds.retain(|k, _| k.session != key.session);
        }
        self.speeds.insert(key, if slow { Speed::Slow } else { Speed::Fast });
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
    retired: &'a mpsc::Sender<Retired>,
}

impl Post<'_> {
    pub fn add(&mut self, job: Job) {
        self.slot.put(job);
    }
}

impl Drop for Post<'_> {
    fn drop(&mut self) {
        for job in self.slot.discarded.drain(..) {
            let _ = self.retired.send(Retired::Job(job));
        }
        self.wake.notify_all();
    }
}

pub struct LayoutWorker {
    mailbox: Arc<Mailbox>,
    rx: Receiver<RegionResult>,
    retired: mpsc::Sender<Retired>,
    closing: RefCell<Vec<u64>>, // sessions the mailbox still has to forget
    front: Cell<Option<u64>>,   // session of the window in use
}

/// Artificial layout time, for testing: `RENDERD_LAYOUT_DELAY_MS`, optionally only for the
/// region node ids in `RENDERD_LAYOUT_DELAY_REGIONS` and the windows in
/// `RENDERD_LAYOUT_DELAY_SESSIONS` (both comma separated).
struct Delay {
    time: Duration,
    regions: Option<Vec<u64>>,
    sessions: Option<Vec<u64>>,
}

impl Delay {
    fn from_env() -> Delay {
        let var = |name| std::env::var(name).ok();
        let ms = var("RENDERD_LAYOUT_DELAY_MS").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        let list = |name| var(name).map(|v| v.split(',').filter_map(|id| id.trim().parse().ok()).collect());
        let (regions, sessions) = (list("RENDERD_LAYOUT_DELAY_REGIONS"), list("RENDERD_LAYOUT_DELAY_SESSIONS"));
        Delay { time: Duration::from_millis(ms), regions, sessions }
    }

    fn of(&self, key: Key) -> Duration {
        let listed = |list: &Option<Vec<u64>>, id| list.as_ref().is_none_or(|ids| ids.contains(&id));
        if listed(&self.regions, key.region.id.into()) && listed(&self.sessions, key.session) {
            self.time
        } else {
            Duration::ZERO
        }
    }
}

/// The result, and how long the job waited for the window's text. None if the region is gone.
fn build(job: Job, fonts: Option<&Fonts>) -> Option<(RegionResult, Duration)> {
    let Job { session, text, region, inputs, scene, reorders, posted, .. } = job;
    let flat = if region == TITLE {
        None
    } else {
        scene.resolve(region)?;
        Some(scene.flatten_with(region.id, &reorders))
    };
    let bar = decor::texts(scene.title());
    let bar = bar.each_ref().map(Some);
    let texts: &[Option<&WireText>] = match &flat {
        Some(flat) => &flat.texts,
        None => &bar,
    };
    let mut waited = Duration::ZERO;
    let (shaped, epoch) = match fonts {
        Some(fonts) => {
            let locking = Instant::now();
            let mut text = text.lock().unwrap();
            waited = locking.elapsed();
            text.retain_regions(scene.seq(), |h| h == TITLE || (scene.resolve(h).is_some() && scene.is_region(h.id)));
            let shaped = text.shape_texts(fonts, region, texts, inputs.scale);
            (shaped, text.epoch())
        }
        None => (Vec::new(), 0),
    };
    let layout = match &flat {
        // a failure is answered with empty content, so nothing waits for it again
        Some(flat) => build_region(&scene, region, inputs, epoch, flat, &shaped).unwrap_or_else(|e| {
            warn!("layout of region {} failed: {e}", region.id);
            RegionLayout::new(region, inputs, epoch, Vec::new(), Vec::new(), GlyphList::default())
        }),
        None => decor::lay_out(inputs, epoch, &shaped),
    };
    let layout = Arc::new(layout);
    Some((RegionResult { session, layout, latency: posted.elapsed() }, waited))
}

fn run_worker(
    mailbox: &Mailbox,
    fonts: &OnceLock<Option<Fonts>>,
    done: mpsc::Sender<RegionResult>,
) {
    let delay = Delay::from_env();
    // the first worker loads the fonts, the others wait for it
    let fonts = fonts.get_or_init(Fonts::load).as_ref();
    loop {
        let job = {
            let mut slot = mailbox.slot.lock().unwrap();
            loop {
                if let Some(job) = slot.take() {
                    break job;
                }
                slot = mailbox.wake.wait(slot).unwrap();
            }
        };
        let (key, budget) = (job.key(), job.budget);
        let started = Instant::now();
        thread::sleep(delay.of(key));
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
            discarded: Vec::with_capacity(MAX_REGIONS),
            ..Slot::default()
        };
        let mailbox = Arc::new(Mailbox { slot: Mutex::new(slot), wake: Condvar::new() });
        let (done, rx) = mpsc::channel();
        let (retired, retired_rx) = mpsc::channel::<Retired>();
        // on a thread of its own, or this would wait for the next job
        thread::Builder::new()
            .name("free".into())
            .stack_size(256 * 1024)
            .spawn(move || free(retired_rx))
            .expect("spawn free");
        let fonts = Arc::new(OnceLock::new());
        for i in 0..WORKERS {
            let (mailbox, fonts, done) = (mailbox.clone(), fonts.clone(), done.clone());
            thread::Builder::new()
                .name(format!("layout-worker-{i}"))
                .spawn(move || run_worker(&mailbox, &fonts, done))
                .expect("spawn layout worker");
        }
        Self { mailbox, rx, retired, closing: RefCell::default(), front: Cell::new(None) }
    }

    /// Never blocks. None if the mailbox is busy; the caller retries next frame.
    pub fn post(&self) -> Option<Post<'_>> {
        let mut slot = self.mailbox.slot.try_lock().ok()?;
        for session in self.closing.borrow_mut().drain(..) {
            slot.close(session);
        }
        slot.front = self.front.get();
        Some(Post { slot, wake: &self.mailbox.wake, retired: &self.retired })
    }

    /// The jobs of this window go first from now on. Never blocks: if the mailbox is busy,
    /// it hears of it with the next `post`.
    pub fn set_front(&self, session: Option<u64>) {
        if self.front.replace(session) != session {
            drop(self.post());
        }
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

    /// Let go of a layout. Whoever holds it last has it freed elsewhere. Plainly dropping one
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
        Arc::new(Mutex::new(WindowText::new(&text::PagePool::new()).unwrap().0))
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

    fn of(session: u64, region: u64) -> Job {
        Job { session, ..job(region, true, 1.0) }
    }

    fn taken(slot: &mut Slot) -> Vec<(u64, NodeId)> {
        std::iter::from_fn(|| slot.take()).map(|j| (j.session, j.region.id)).collect()
    }

    /// Let these regions have finished a job.
    fn ran(slot: &mut Slot, session: u64, regions: impl IntoIterator<Item = u64>, slow: bool) {
        for region in regions {
            slot.done(of(session, region).key(), slow);
        }
    }

    #[test]
    fn a_region_is_on_one_worker_and_a_slow_one_leaves_one_to_its_window() {
        let mut slot = Slot::default();
        slot.put(of(1, 1));
        assert_eq!(taken(&mut slot), [(1, 1)]);
        slot.put(of(1, 1));
        assert_eq!(taken(&mut slot), []); // still on a worker
        ran(&mut slot, 1, [1, 2], true);
        ran(&mut slot, 1, [3, 4], false);
        for region in 2..5 {
            slot.put(of(1, region));
        }
        // 2 is slow too and has to wait, and 4 would be the third
        assert_eq!(taken(&mut slot), [(1, 1), (1, 3)]);
        ran(&mut slot, 1, [3], false);
        assert_eq!(taken(&mut slot), [(1, 4)]);
        ran(&mut slot, 1, [1], false);
        assert_eq!(taken(&mut slot), [(1, 2)]);
    }

    #[test]
    fn regions_that_are_slow_or_new_leave_a_worker_to_the_others() {
        let mut slot = Slot::default();
        ran(&mut slot, 1, [1], true);
        ran(&mut slot, 3, [1], false);
        for (session, region) in [(1, 1), (1, 2), (2, 1), (2, 2), (3, 1)] {
            slot.put(of(session, region));
        }
        assert_eq!(taken(&mut slot), [(1, 1), (2, 1), (3, 1)]);
        ran(&mut slot, 3, [1], false);
        assert_eq!(taken(&mut slot), []); // the others are all new
        ran(&mut slot, 2, [1], true);
        assert_eq!(taken(&mut slot), [(1, 2)]); // window 2 had its turn later
    }

    #[test]
    fn the_window_in_use_goes_first_and_the_others_take_turns() {
        let mut slot = Slot { front: Some(3), ..Slot::default() };
        for session in 1..4 {
            ran(&mut slot, session, 1..5, false);
            for region in 1..5 {
                // the last one is hidden
                slot.put(Job { visible: region != 4, ..of(session, region) });
            }
        }
        let mut order = Vec::new();
        while let Some(job) = slot.take() {
            order.push((job.session, job.region.id));
            slot.done(job.key(), false);
        }
        let expected = [
            (3, 1), (3, 2), (3, 3), (3, 4), (1, 1), (2, 1), (1, 2), (2, 2), (1, 3), (2, 3), (1, 4), (2, 4),
        ];
        assert_eq!(order, expected);
    }

    #[test]
    fn closing_a_window_leaves_the_others_alone() {
        let mut slot = Slot::default();
        slot.put(of(1, 1));
        slot.put(of(2, 1));
        assert_eq!(taken(&mut slot), [(1, 1), (2, 1)]); // the same handle, but no conflict
        ran(&mut slot, 2, [1], true);
        slot.put(of(1, 1));
        slot.put(of(2, 1));
        slot.close(1);
        ran(&mut slot, 1, [1], true); // was still on a worker
        assert_eq!(slot.speeds.keys().copied().collect::<Vec<_>>(), [of(2, 1).key()]);
        assert_eq!(slot.discarded.len(), 1);
        assert_eq!(taken(&mut slot), [(2, 1)]);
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
