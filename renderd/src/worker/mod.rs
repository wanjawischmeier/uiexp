//! Latest-wins background layout. The render thread hands jobs over through a single-slot
//! mailbox (no queue growth, never blocks) and receives complete `Displayed` bundles.

use crate::gfx::Rect;
use crate::layout::full_layout_text;
use crate::scene::SceneVersion;
use crate::text::{self, AtlasImage, GlyphList, TextEngine};
use std::{
    sync::{mpsc::{self, Receiver}, Arc, Condvar, Mutex},
    thread,
    time::Duration,
};

/// What the render thread uploads, produced together from one scene version.
pub struct Displayed {
    pub version: u64,
    pub rects: Vec<Rect>,      // draw list (hidden nodes have alpha 0)
    pub glyphs: GlyphList,     // glyph quads + paint-order batches of this layout
    pub atlas: Arc<AtlasImage>, // the atlas those quads' UVs refer to
}

struct Job {
    version: u64,
    scene: Arc<SceneVersion>,
    size: (f32, f32),
    scale: f32,
}

struct Mailbox {
    slot: Mutex<Option<Job>>,
    wake: Condvar,
}

pub struct LayoutWorker {
    mailbox: Arc<Mailbox>,
    rx: Receiver<Result<Displayed, String>>,
    retired: mpsc::Sender<Displayed>,
}

fn build(job: Job, engine: &mut Option<TextEngine>) -> Result<Displayed, String> {
    let Job { version, scene, size, scale } = job;
    let flat = scene.flatten();
    let n = flat.nodes.len();
    let texts = match engine {
        Some(e) => e.shape_scene(&flat, scale),
        None => vec![None; n],
    };
    let atlas = engine.as_ref().map_or_else(|| Arc::new(AtlasImage::empty()), |e| e.atlas());
    let solved = full_layout_text(&flat, size, &texts).map_err(|e| format!("layout failed: {e:?}"))?;

    let mut hidden: Vec<bool> = Vec::with_capacity(n);
    let mut rects: Vec<Rect> = Vec::with_capacity(n);
    for (i, node) in flat.nodes.iter().enumerate() {
        // parents precede children, so their entries already exist
        let parent = flat.parent[i];
        let hide = node.visible == 0 || parent.is_some_and(|p| hidden[p]);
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
        });
    }

    let mut glyphs = GlyphList::default();
    text::emit_glyphs(&solved.texts, &hidden, &rects, &mut glyphs);

    Ok(Displayed { version, rects, glyphs, atlas })
}

impl LayoutWorker {
    pub fn new() -> Self {
        let mailbox = Arc::new(Mailbox { slot: Mutex::new(None), wake: Condvar::new() });
        let (done, rx) = mpsc::channel();
        let (retired, retired_rx) = mpsc::channel::<Displayed>();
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
    pub fn submit_scene(&mut self, version: u64, scene: Arc<SceneVersion>, size: (f32, f32), scale: f32) -> bool {
        let job = Job { version, scene, size, scale };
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

    pub fn try_result(&self) -> Option<Result<Displayed, String>> {
        self.rx.try_recv().ok()
    }

    /// Release an uploaded bundle on the layout worker.
    pub fn retire(&mut self, old: Displayed) {
        let _ = self.retired.send(old);
    }
}
