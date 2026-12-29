//! Builds the draw list: scaffold boxes, with each region's content moved into its box and
//! clipped to it, or the region's fallback. Cost is bounded by MAX_NODES rects and MAX_GLYPHS quads.

use super::{ladder::Rung, RegionCache};
use crate::gfx::{Rect, MAX_RECTS};
use crate::layout::{intersect, Placed, Scaffold};
use crate::scene::SceneVersion;
use crate::text::{Batch, GlyphInst, GlyphList, MAX_GLYPHS};
use crate::worker::RegionLayout;
use proto::{caps::MAX_TEXTS, scene::WireNode};

/// What gets uploaded. Reused, so composing does not allocate.
pub struct DrawList {
    pub rects: Vec<Rect>,
    pub glyphs: GlyphList,
    skeleton: Scaffold, // scratch for solving skeletons
}

impl DrawList {
    pub fn new() -> DrawList {
        DrawList {
            skeleton: Scaffold::new(),
            rects: Vec::with_capacity(MAX_RECTS),
            glyphs: GlyphList {
                quads: Vec::with_capacity(MAX_GLYPHS),
                batches: Vec::with_capacity(MAX_TEXTS),
            },
        }
    }

    pub fn clear(&mut self) {
        self.rects.clear();
        self.glyphs.quads.clear();
        self.glyphs.batches.clear();
    }
}

fn paint(node: &WireNode, at: &Placed) -> Rect {
    Rect {
        x: at.rect.x, y: at.rect.y, w: at.rect.w, h: at.rect.h,
        color: node.color,
        radius: node.radius,
        border_width: node.border_width,
        border_color: node.border_color,
        clip: at.clip,
    }
}

/// `placed` must be the scaffold solve of `scene`.
pub fn compose(
    scene: &SceneVersion,
    placed: &[Placed],
    cache: &mut RegionCache,
    scale: f32,
    settled: bool, // input has settled: regions may leave their fallback
    out: &mut DrawList,
) {
    out.clear();
    for at in placed {
        if !at.visible {
            continue;
        }
        let Some(node) = scene.node(at.id) else { continue };
        if out.rects.len() >= MAX_RECTS {
            break;
        }
        out.rects.push(paint(node, at));
        if !at.region {
            continue;
        }
        let Some(handle) = scene.handle(at.id) else { continue };
        let skeleton = scene.skeleton(at.id);
        match cache.choose(handle, node.fallback, skeleton.is_some(), settled) {
            (_, Some(content)) => append(content, at, out),
            (Rung::Skeleton, None) => {
                let Some(id) = skeleton else { continue };
                out.skeleton.solve_skeleton(scene, at, id, scale);
                for boxed in out.skeleton.placed().iter().filter(|p| p.visible) {
                    if out.rects.len() >= MAX_RECTS {
                        break;
                    }
                    if let Some(node) = scene.node(boxed.id) {
                        out.rects.push(paint(node, boxed));
                    }
                }
            }
            _ => {}
        }
    }
}

/// Add the content of the region whose own rect was pushed last.
fn append(content: &RegionLayout, at: &Placed, out: &mut DrawList) {
    let clip = intersect(at.clip, at.rect);
    let (x, y) = (at.rect.x, at.rect.y);
    let base = out.rects.len() - 1;
    let space = MAX_RECTS - out.rects.len();
    out.rects.extend(
        content.rects.iter().skip(1).take(space).map(|r| Rect { x: r.x + x, y: r.y + y, clip, ..*r }),
    );
    for batch in &content.glyphs.batches {
        if out.glyphs.batches.len() >= MAX_TEXTS {
            break;
        }
        let start = out.glyphs.quads.len();
        let quads = &content.glyphs.quads[batch.glyph_start as usize..batch.glyph_end as usize];
        out.glyphs.quads.extend(quads.iter().take(MAX_GLYPHS - start).map(|q| GlyphInst {
            rect: [q.rect[0] + x, q.rect[1] + y, q.rect[2], q.rect[3]],
            clip,
            ..*q
        }));
        out.glyphs.batches.push(Batch {
            rects_end: (base + batch.rects_end as usize).min(out.rects.len()) as u32,
            glyph_start: start as u32,
            glyph_end: out.glyphs.quads.len() as u32,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Scaffold;
    use crate::worker::Inputs;
    use proto::{program::NO_NODE, scene::{Commit, Patch, WireNode, LAYOUT_ROW}};

    #[test]
    fn a_region_without_content_shows_its_skeleton() {
        let mut root = WireNode::new(1, NO_NODE);
        root.layout = LAYOUT_ROW;
        let region = WireNode::new(2, 1);
        let mut skeleton = WireNode::new(3, 2);
        (skeleton.flags, skeleton.layout) = (proto::scene::FLAG_SKELETON, proto::scene::LAYOUT_COLUMN);
        let mut bar = WireNode::new(4, 3);
        (bar.weight, bar.min_size, bar.max_size) = (0.0, 24.0, 24.0);
        let patches = [root, region, skeleton, bar].map(|node| Patch::Insert { node, before: None, text: None });
        let scene = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches: patches.to_vec() }).unwrap();
        let mut solver = Scaffold::new();
        solver.solve(&scene, (150.0, 50.0), 1.0);
        let (mut cache, mut out) = (RegionCache::new(), DrawList::new());
        cache.update(&scene, solver.placed(), 1.0, |_| {});
        compose(&scene, solver.placed(), &mut cache, 1.0, true, &mut out);
        assert_eq!(out.rects.len(), 4); // root, region, skeleton, bar
        assert_eq!((out.rects[3].w, out.rects[3].h), (150.0, 24.0));
    }

    #[test]
    fn region_content_moves_into_its_box_and_is_clipped() {
        let mut root = WireNode::new(1, NO_NODE);
        root.layout = LAYOUT_ROW;
        let mut left = WireNode::new(2, 1);
        (left.weight, left.min_size, left.max_size) = (0.0, 100.0, 100.0);
        let mut right = left;
        right.id = 3;
        let patches = [root, left, right].map(|node| Patch::Insert { node, before: None, text: None });
        let scene = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches: patches.to_vec() }).unwrap();
        let mut solver = Scaffold::new();
        solver.solve(&scene, (150.0, 50.0), 1.0);

        let rect = |x, y| Rect { x, y, w: 80.0, h: 20.0, ..Rect::default() };
        let content = RegionLayout {
            handle: scene.handle(3).unwrap(),
            inputs: Inputs { rev: 1, w: 100.0, h: 50.0, scale: 1.0 },
            epoch: 0,
            rects: vec![rect(0.0, 0.0), rect(10.0, 10.0)],
            glyphs: GlyphList {
                quads: vec![GlyphInst { rect: [12.0, 12.0, 5.0, 5.0], ..Default::default() }],
                batches: vec![Batch { rects_end: 2, glyph_start: 0, glyph_end: 1 }],
            },
        };
        let mut out = DrawList::new();
        let mut cache = RegionCache::new();
        cache.update(&scene, solver.placed(), 1.0, |_| {});
        cache.accept(content, |_| {});
        compose(&scene, solver.placed(), &mut cache, 1.0, true, &mut out);
        assert_eq!(out.rects.len(), 4); // root, left, right, right's child
        assert_eq!((out.rects[3].x, out.rects[3].y), (110.0, 10.0));
        assert_eq!(out.rects[3].clip, [100.0, 0.0, 150.0, 50.0]);
        assert_eq!(out.glyphs.quads[0].rect, [112.0, 12.0, 5.0, 5.0]);
        assert_eq!(out.glyphs.batches, [Batch { rects_end: 4, glyph_start: 0, glyph_end: 1 }]);
    }
}
