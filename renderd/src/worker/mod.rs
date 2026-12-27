//! Latest-wins background layout. The render thread hands jobs over through a single-slot
//! mailbox (no queue growth, never blocks) and receives complete `Displayed` bundles.

use crate::layout::{abs_rect, full_layout_text, look, Overrides, Solved};
use crate::text::{self, AtlasImage, GlyphList, TextEngine};
use log::debug;
use proto::program::Prop;
use proto::scene::{resolve_behavior, ResolvedBehavior, SceneIndex, SceneSnapshot};
use proto::Rect;
use std::{
    sync::{mpsc::{self, Receiver}, Arc, Condvar, Mutex},
    thread,
    time::Duration,
};

/// Everything the render thread may look at, produced together from one snapshot.
pub struct Displayed {
    pub version: u64,
    pub snapshot: Box<SceneSnapshot>,
    pub overrides: Overrides, // the overrides this layout was computed with
    pub index: SceneIndex,
    pub solved: Solved,
    pub rects: Vec<Rect>,            // draw list (hidden nodes have alpha 0)
    pub own_visible: Vec<bool>,      // node's own visibility, overrides applied
    pub hidden: Vec<bool>,           // effective: own or any ancestor invisible
    pub behaviors: Vec<Option<ResolvedBehavior>>, // parallel to snapshot.behaviors(); None = rejected
    pub glyphs: GlyphList,       // glyph quads + paint-order batches of the displayed layout
    pub atlas: Arc<AtlasImage>,  // the atlas those quads' UVs refer to
}

struct Job {
    version: u64,
    snapshot: Box<SceneSnapshot>,
    size: (f32, f32),
    scale: f32,
    overrides: Overrides,
}

struct Mailbox {
    slot: Mutex<Option<Job>>,
    wake: Condvar,
}

pub struct LayoutWorker {
    mailbox: Arc<Mailbox>,
    rx: Receiver<Result<Displayed, String>>,
    spare: Option<Job>, // render-thread-owned buffers, reused for the next submit
}

fn build(job: Job, engine: &mut Option<TextEngine>) -> Result<Displayed, String> {
    let Job { version, snapshot, size, scale, overrides } = job;
    let index = SceneIndex::build(&snapshot).map_err(|e| format!("invalid scene: {e:?}"))?;
    let texts = match engine {
        Some(e) => e.shape_scene(&snapshot, &index, scale),
        None => vec![None; index.n],
    };
    let atlas = engine.as_ref().map_or_else(|| Arc::new(AtlasImage::empty()), |e| e.atlas());
    let solved =
        full_layout_text(&snapshot, &index, &overrides, size, &texts).map_err(|e| format!("layout failed: {e:?}"))?;

    let nodes = snapshot.nodes();
    let own_visible: Vec<bool> = nodes
        .iter()
        .map(|n| overrides.get(&(n.id, Prop::Visibility as u8)).copied().unwrap_or(n.visible as f32) > 0.0)
        .collect();
    let mut hidden = vec![false; index.n];
    for &i in &index.preorder {
        // parents precede children in preorder
        hidden[i] = !own_visible[i] || index.parent[i].is_some_and(|p| hidden[p]);
    }

    let mut rects = Vec::with_capacity(index.n);
    for (i, node) in nodes.iter().enumerate() {
        let r = abs_rect(&index, &solved, i);
        let lk = look(node, &overrides);
        let (mut color, mut border_color) = (lk.color, lk.border_color);
        if hidden[i] {
            color[3] = 0.0;
            border_color[3] = 0.0;
        }
        rects.push(Rect {
            x: r.x, y: r.y, w: r.w, h: r.h,
            color,
            radius: lk.radius,
            border_width: lk.border_width,
            border_color,
        });
    }

    crate::layout::apply_bindings(&snapshot, &index, &overrides, &hidden, &mut rects);

    let mut glyphs = GlyphList::default();
    text::emit_glyphs(&solved.texts, &hidden, &rects, &mut glyphs);

    let behaviors = snapshot
        .behaviors()
        .iter()
        .map(|b| match resolve_behavior(b, &snapshot, &index) {
            Ok(r) => {
                if r.fallback_nodes > 0 {
                    debug!("behavior {}: {} node(s) took their freeze fallback", b.id, r.fallback_nodes);
                }
                Some(r)
            }
            Err(e) => {
                debug!("behavior {} rejected: {e:?}", b.id);
                None
            }
        })
        .collect();

    Ok(Displayed {
        version,
        snapshot,
        overrides,
        index,
        solved,
        rects,
        own_visible,
        hidden,
        behaviors,
        glyphs,
        atlas,
    })
}

impl LayoutWorker {
    pub fn new() -> Self {
        let mailbox = Arc::new(Mailbox { slot: Mutex::new(None), wake: Condvar::new() });
        let (done, rx) = mpsc::channel();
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
                    if delay != 0 {
                        thread::sleep(Duration::from_millis(delay));
                    }
                    if done.send(build(job, &mut engine)).is_err() {
                        break;
                    }
                }
            })
            .expect("spawn layout worker");
        Self { mailbox, rx, spare: None }
    }

    /// Never blocks. Returns false if the mailbox was busy (the worker is swapping the slot
    /// right now); the caller retries next frame.
    pub fn submit(&mut self, version: u64, snap: &SceneSnapshot, size: (f32, f32), scale: f32, ov: &Overrides) -> bool {
        let mut job = self.spare.take().unwrap_or_else(|| Job {
            version: 0,
            snapshot: SceneSnapshot::boxed(),
            size,
            scale,
            overrides: Overrides::new(),
        });
        *job.snapshot = *snap; // memcpy into an existing box
        job.version = version;
        job.size = size;
        job.scale = scale;
        job.overrides.clone_from(ov);
        match self.mailbox.slot.try_lock() {
            Ok(mut slot) => {
                // an older job the worker never started comes back and becomes the spare
                self.spare = slot.replace(job);
                drop(slot);
                self.mailbox.wake.notify_one();
                true
            }
            Err(_) => {
                self.spare = Some(job);
                false
            }
        }
    }

    pub fn try_result(&self) -> Option<Result<Displayed, String>> {
        self.rx.try_recv().ok()
    }

    /// Give a finished bundle back so its big buffers are reused instead of freed.
    pub fn retire(&mut self, old: Displayed) {
        if self.spare.is_none() {
            self.spare = Some(Job { version: 0, snapshot: old.snapshot, size: (0.0, 0.0), scale: 1.0, overrides: old.overrides });
        }
    }
}
