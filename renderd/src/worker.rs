//! Latest-wins background full-scene layout and draw-list construction.

use crate::layout::{abs_rect, full_layout, Overrides, Solved};
use proto::{scene::{SceneIndex, SceneSnapshot}, Rect};
use std::{sync::mpsc::{self, Receiver, Sender}, thread, time::Duration};

/// Everything the render thread may look at, produced together from one snapshot.
/// Hit-testing, gesture start and gesture drawing use only this, never the newest commit.
pub struct Displayed {
    pub version: u64,
    pub snapshot: Box<SceneSnapshot>,
    pub index: SceneIndex,
    pub solved: Solved,
    pub rects: Vec<Rect>, // draw list for this snapshot
}

pub struct LayoutWorker {
    tx: Sender<(u64, Box<SceneSnapshot>, (f32, f32), Overrides)>,
    rx: Receiver<Result<Displayed, String>>,
}

impl LayoutWorker {
    pub fn new() -> Self {
        let (tx, jobs) = mpsc::channel::<(u64, Box<SceneSnapshot>, (f32, f32), Overrides)>();
        let (done, rx) = mpsc::channel();
        thread::Builder::new().name("layout-worker".into()).spawn(move || {
            let delay = std::env::var("RENDERD_LAYOUT_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            while let Ok((mut version, mut snap, mut size, mut overrides)) = jobs.recv() {
                // Drain queued work before starting: only the newest scene is useful.
                while let Ok(job) = jobs.try_recv() { (version, snap, size, overrides) = job; }
                if delay != 0 { thread::sleep(Duration::from_millis(delay)); }
                let result = (|| {
                    let idx = SceneIndex::build(&snap).map_err(|e| format!("invalid scene: {e:?}"))?;
                    let solved = full_layout(&snap, &idx, &overrides, size).map_err(|e| format!("layout failed: {e:?}"))?;
                    let mut rects = Vec::with_capacity(idx.n);
                    for (i, node) in snap.nodes().iter().enumerate() {
                        let r = abs_rect(&idx, &solved, i);
                        let hidden = idx.in_subtree(idx.root, i) && {
                            let mut cur = Some(i);
                            let mut hidden = false;
                            while let Some(j) = cur {
                                let visible = overrides.get(&(snap.nodes()[j].id, proto::program::Prop::Visibility as u8)).copied().unwrap_or(snap.nodes()[j].visible as f32);
                                if visible <= 0.0 { hidden = true; break; }
                                cur = idx.parent[j];
                            }
                            hidden
                        };
                        let mut color = node.color;
                        if hidden { color[3] = 0.0; }
                        rects.push(Rect { x: r.x, y: r.y, w: r.w, h: r.h, color });
                    }
                    Ok(Displayed { version, snapshot: snap, index: idx, solved, rects })
                })();
                if done.send(result).is_err() { break; }
            }
        }).expect("spawn layout worker");
        Self { tx, rx }
    }

    pub fn submit(&self, version: u64, snap: Box<SceneSnapshot>, size: (f32, f32), overrides: Overrides) {
        let _ = self.tx.send((version, snap, size, overrides));
    }

        pub fn try_result(&self) -> Option<Result<Displayed, String>> { self.rx.try_recv().ok() }
}
