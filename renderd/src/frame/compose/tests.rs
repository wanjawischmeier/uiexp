use super::*;
use crate::frame::stage::Stage;
use crate::gfx::{rgba8, NO_CLIP};
use crate::scene::Change;
use crate::text::{Glyph, GlyphList, TextRun};
use crate::worker::{ContentNode, Inputs, RegionLayout};
use proto::{
    program::{NodeId, NO_NODE},
    scene::{Commit, Patch, WireText, LAYOUT_ROW, NODE_KIND_TEXT},
};
use std::time::{Duration, Instant};

const WHITE: [f32; 4] = [1.0; 4];

/// Visible, so that it is drawn.
fn node(id: NodeId, parent: NodeId) -> WireNode {
    let mut node = WireNode::new(id, parent);
    node.color = WHITE;
    node
}

fn fixed(id: NodeId, parent: NodeId, size: f32) -> WireNode {
    let mut node = node(id, parent);
    (node.weight, node.min_size, node.max_size) = (0.0, size, size);
    node
}

fn row_root() -> WireNode {
    let mut root = node(1, NO_NODE);
    root.layout = LAYOUT_ROW;
    root
}

fn scene_of(nodes: &[WireNode]) -> SceneVersion {
    let patches = nodes.iter().map(|&node| Patch::Insert { node, before: None, text: None }).collect();
    SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches }).unwrap()
}

/// Content of the region `ids[0]`: one rect per id, `end` given per node.
fn content(scene: &SceneVersion, ids: &[(NodeId, u32)], w: f32) -> RegionLayout {
    let region = ids[0].0;
    let inputs = Inputs { rev: scene.revision(region).unwrap(), order: 0, w, h: 50.0, scale: 1.0 };
    let nodes = ids
        .iter()
        .map(|&(id, end)| ContentNode {
            handle: scene.handle(id).unwrap(),
            parent: scene.node(id).unwrap().parent,
            end,
        })
        .collect();
    let rects = ids.iter().map(|_| Rect { w: 10.0, h: 10.0, ..Rect::default() }).collect();
    RegionLayout::new(scene.handle(region).unwrap(), inputs, 0, nodes, rects, GlyphList::default())
}

fn text_of(out: &mut GlyphList, node: u32) {
    let start = out.glyphs.len() as u32;
    out.glyphs.push(Glyph { rect: [12.0, 12.0, 5.0, 5.0], ..Default::default() });
    out.runs.push(TextRun { node, start, end: start + 1, color: [1.0; 4], clip: NO_CLIP });
}

fn composed(scene: &SceneVersion, width: f32, contents: Vec<RegionLayout>) -> Stage {
    let mut stage = Stage::new();
    stage.show(scene, (width, 50.0), &Edits::default());
    for c in contents {
        stage.cache.accept(c.into(), |_| {});
    }
    stage.show(scene, (width, 50.0), &Edits::default());
    stage
}

#[test]
fn a_region_without_content_shows_its_skeleton() {
    let mut skeleton = node(3, 2);
    (skeleton.flags, skeleton.layout) = (proto::scene::FLAG_SKELETON, proto::scene::LAYOUT_COLUMN);
    let scene = scene_of(&[row_root(), node(2, 1), skeleton, fixed(4, 3, 24.0)]);
    let drawn = composed(&scene, 150.0, Vec::new()).drawn();
    assert_eq!(drawn.len(), 4); // root, region, skeleton, bar
    assert_eq!(drawn[3].size, (150.0, 24.0));
}

#[test]
fn children_of_an_easing_container_approach_their_new_place() {
    let mut root = row_root();
    root.flags = FLAG_EASE;
    let scene = scene_of(&[root, fixed(2, 1, 100.0), fixed(3, 1, 100.0)]);
    let mut stage = Stage::new();
    let mut edits = Edits::default();
    let start = Instant::now();
    // (width of the left node, milliseconds, where the right one is drawn)
    for (width, ms, x) in [(100.0, 0, 100.0), (20.0, 0, 100.0), (20.0, 35, 60.0), (20.0, 1000, 20.0)] {
        edits.begin_frame();
        edits.frame(scene.handle(2).unwrap(), Change::Size(width));
        stage.painted.set_time(start + Duration::from_millis(ms));
        stage.show(&scene, (300.0, 50.0), &edits);
        assert_eq!(stage.drawn()[2].at.0, x);
    }
    assert!(!stage.painted.moving());
}

#[test]
fn region_content_moves_into_its_box_and_is_clipped() {
    let scene = scene_of(&[row_root(), fixed(2, 1, 100.0), fixed(3, 1, 100.0), node(4, 3)]);
    let mut inside = content(&scene, &[(3, 2), (4, 2)], 100.0);
    (inside.rects[1].x, inside.rects[1].y) = (10.0, 10.0);
    text_of(&mut inside.glyphs, 1);
    let drawn = composed(&scene, 150.0, vec![inside]).drawn();
    assert_eq!(drawn.len(), 5); // root, left, right, right's child and its glyph
    assert_eq!((drawn[3].at, drawn[3].clip), ((110.0, 10.0), [100.0, 0.0, 150.0, 50.0]));
    assert_eq!((drawn[4].at, drawn[4].clip), ((112.0, 12.0), drawn[3].clip));
    assert!(drawn[4].glyph && !drawn[3].glyph);
}

#[test]
fn hidden_and_repainted_content_follows_the_newest_scene() {
    let (region, card, label) = (node(2, 1), node(3, 2), node(4, 3));
    let mut text = node(5, 2);
    text.kind = NODE_KIND_TEXT;
    let words = WireText::new(5, "hi", 14.0).0;
    let mut patches: Vec<_> = [row_root(), region, card, label]
        .map(|node| Patch::Insert { node, before: None, text: None })
        .to_vec();
    patches.push(Patch::Insert { node: text, before: None, text: Some(words) });
    let first = SceneVersion::default().apply(&Commit { seq: 1, ack_seq: 0, patches }).unwrap();
    let mut laid_out = content(&first, &[(2, 4), (3, 3), (4, 3), (5, 4)], 150.0);
    text_of(&mut laid_out.glyphs, 2);
    text_of(&mut laid_out.glyphs, 3);
    let mut stage = composed(&first, 150.0, vec![laid_out]);
    assert_eq!(stage.drawn().len(), 7);

    // new words need a new layout; until it is there, nothing looks different
    let patches = vec![Patch::SetText { node: 5, text: Some(WireText::new(5, "ho", 14.0).0) }];
    let reworded = first.apply(&Commit { seq: 2, ack_seq: 0, patches }).unwrap();
    stage.show(&reworded, (150.0, 50.0), &Edits::default());
    assert_eq!((stage.written(), stage.drawn().len()), (0, 7));

    let mut hidden = card;
    hidden.visible = 0;
    let mut red = text;
    red.color = [1.0, 0.0, 0.0, 1.0];
    let mut lit = words;
    lit.color = [0.0, 1.0, 0.0, 1.0];
    let patches = vec![
        Patch::SetNode { node: hidden },
        Patch::SetNode { node: red },
        Patch::SetText { node: 5, text: Some(lit) },
    ];
    let next = first.apply(&Commit { seq: 2, ack_seq: 0, patches }).unwrap();
    assert_eq!(next.revision(2), first.revision(2)); // no new layout needed
    stage.show(&next, (150.0, 50.0), &Edits::default());
    let drawn = stage.drawn();
    assert_eq!(drawn.len(), 4); // root, region, text and its glyph: the hidden label's is gone too
    assert_eq!((drawn[2].color, drawn[3].color), (rgba8(red.color), rgba8(lit.color)));

    // an edit shows the card again, in the same range
    let mut edits = Edits::default();
    edits.frame(next.handle(3).unwrap(), Change::Visible(true));
    stage.show(&next, (150.0, 50.0), &edits);
    assert_eq!(stage.drawn().len(), 7);
}

#[test]
fn lifted_boxes_are_drawn_on_top_and_unclipped() {
    let scene = scene_of(&[row_root(), node(2, 1), node(3, 1)]);
    let mut edits = Edits::default();
    let card = scene.handle(2).unwrap();
    edits.frame(card, Change::At(100.0, 5.0));
    edits.frame(card, Change::Raise);
    let mut stage = Stage::new();
    stage.show(&scene, (150.0, 50.0), &edits);
    let drawn = stage.drawn();
    assert_eq!(drawn.len(), 3);
    assert_eq!((drawn[2].at, drawn[2].clip), ((100.0, 5.0), NO_CLIP));
}

#[test]
fn what_is_raised_stays_in_its_layer() {
    let mut root = row_root();
    root.layout = LAYOUT_STACK;
    let mut page = node(2, 1);
    page.layout = LAYOUT_ROW;
    let blue = |mut node: WireNode| {
        node.color = [0.0, 0.0, node.id as f32 / 255.0, 1.0];
        node
    };
    let scene = scene_of(&[root, page, node(5, 1), node(3, 2), node(4, 2)].map(blue));
    let mut edits = Edits::default();
    edits.frame(scene.handle(3).unwrap(), Change::Raise);
    let mut stage = Stage::new();
    stage.show(&scene, (150.0, 50.0), &edits);
    assert_eq!(stage.drawn().iter().map(|d| d.color[2]).collect::<Vec<_>>(), [1, 2, 4, 3, 5]);
}

#[test]
fn what_was_given_back_is_written_again() {
    let (scene, mut stage) = cards(false);
    let (size, before) = ((300.0, 50.0), stage.drawn());
    assert!(stage.painted.instances() > 0);
    stage.painted.clear(&mut stage.ranges);
    assert!(stage.ranges.unused() && stage.painted.instances() == 0);
    stage.show(&scene, size, &Edits::default());
    assert_eq!(stage.drawn(), before);
    assert_eq!(stage.written(), stage.painted.draws().iter().map(|(d, _)| (d.end - d.start) as usize).sum::<usize>());
}

#[test]
fn clipped_old_content_is_covered() {
    let scene = scene_of(&[row_root(), node(2, 1), node(3, 2)]);
    let old = content(&scene, &[(2, 2), (3, 2)], 80.0); // laid out for another width
    let drawn = composed(&scene, 150.0, vec![old]).drawn();
    assert_eq!(drawn.len(), 4); // root, region, child, barrier
    assert_eq!((drawn[3].color, drawn[3].size), (rgba8(BARRIER), (150.0, 50.0)));
}

/// Two regions, the left one with the cards 4, with 5 in it, and 6, each with a glyph.
fn cards(ease: bool) -> (SceneVersion, Stage) {
    let mut list = fixed(2, 1, 100.0);
    list.flags = if ease { FLAG_EASE } else { 0 };
    let scene = scene_of(&[row_root(), list, fixed(3, 1, 100.0), node(4, 2), node(5, 4), node(6, 2), node(7, 3)]);
    let (mut left, right) =
        (content(&scene, &[(2, 4), (4, 3), (5, 3), (6, 4)], 100.0), content(&scene, &[(3, 2), (7, 2)], 100.0));
    for (i, x) in [(1, 10.0), (2, 12.0), (3, 30.0)] {
        left.rects[i].x = x;
        text_of(&mut left.glyphs, i as u32);
    }
    let stage = composed(&scene, 300.0, vec![left, right]);
    (scene, stage)
}

#[test]
fn only_what_changes_is_written() {
    let (scene, mut stage) = cards(false);
    let size = (300.0, 50.0);
    stage.show(&scene, size, &Edits::default());
    assert_eq!(stage.written(), 0);

    let mut edits = Edits::default();
    edits.frame(scene.handle(7).unwrap(), Change::Color([9; 4]));
    stage.show(&scene, size, &edits);
    assert_eq!(stage.written(), 1); // the right region
    assert!(stage.drawn().iter().any(|d| d.color == [9; 4]));
    stage.show(&scene, size, &edits);
    assert_eq!(stage.written(), 0); // still hovered
    stage.show(&scene, size, &Edits::default());
    assert_eq!(stage.written(), 1);

    let mut lit = node(6, 2);
    lit.color = [0.0, 0.0, 1.0, 1.0];
    let next = scene.apply(&Commit { seq: 2, ack_seq: 0, patches: vec![Patch::SetNode { node: lit }] }).unwrap();
    stage.show(&next, size, &Edits::default());
    assert_eq!(stage.written(), 6); // the left region
}

#[test]
fn a_dragged_card_only_moves_in_the_position_table() {
    let (scene, mut stage) = cards(false);
    let card = scene.handle(4).unwrap();
    let mut drag = |x| {
        let mut edits = Edits::default();
        edits.frame(card, Change::At(x, 20.0));
        edits.frame(card, Change::Raise);
        stage.show(&scene, (300.0, 50.0), &edits);
        (stage.written(), stage.drawn())
    };
    let (written, first) = drag(150.0);
    assert_eq!((written, first.len()), (6, 10));
    let (written, drawn) = drag(160.0);
    assert_eq!(written, 0);
    // the card, its glyph, its child and the child's glyph come last, not clipped
    let last: Vec<_> = drawn[6..].iter().map(|d| (d.at, d.glyph)).collect();
    assert_eq!(last, [((160.0, 20.0), false), ((162.0, 32.0), true), ((162.0, 20.0), false), ((162.0, 32.0), true)]);
    assert!(drawn[6..].iter().all(|d| d.clip == NO_CLIP));
    assert_eq!(drawn[2].at, (30.0, 0.0)); // the other card stays

    stage.show(&scene, (300.0, 50.0), &Edits::default());
    assert_eq!((stage.written(), stage.drawn()[2].at), (6, (10.0, 0.0)));
}

#[test]
fn more_slots_move_the_boxes_but_rewrite_no_region() {
    let regions = (2..42).map(|id| fixed(id, 1, 5.0));
    let few = scene_of(&[row_root(), fixed(50, 1, 5.0), node(51, 50)]);
    let inside = content(&few, &[(50, 2), (51, 2)], 5.0);
    let mut stage = composed(&few, 300.0, vec![inside]);
    let before = stage.drawn();

    let patches = regions.map(|node| Patch::Insert { node, before: None, text: None }).collect();
    let many = few.apply(&Commit { seq: 2, ack_seq: 0, patches }).unwrap();
    let table = |stage: &Stage| stage.painted.table().map(|t| (t.start, t.boxes_at)).unwrap();
    let first = table(&stage);
    stage.show(&many, (300.0, 50.0), &Edits::default());
    assert!(first.1 == 16 && table(&stage).1 == 64 && table(&stage).0 != first.0);
    assert_eq!(stage.written_to_regions(), 0);
    let drawn = stage.drawn();
    assert_eq!(drawn.len(), before.len() + 40);
    assert_eq!(drawn[..3], before[..]); // root, region and what is in it
}

#[test]
fn cards_ease_back_without_being_written_again() {
    let (scene, mut stage) = cards(true);
    let start = Instant::now();
    let mut edits = Edits::default();
    edits.frame(scene.handle(4).unwrap(), Change::At(50.0, 0.0));
    let mut show = |ms, edits: &Edits| {
        stage.painted.set_time(start + Duration::from_millis(ms));
        stage.show(&scene, (300.0, 50.0), edits);
        (stage.drawn()[2].at.0, stage.written(), stage.painted.moving())
    };
    assert_eq!(show(0, &edits), (50.0, 6, false));
    // from where it was dropped; it was written for its own entry and keeps that
    assert_eq!(show(10, &Edits::default()), (50.0, 0, true));
    assert_eq!(show(45, &Edits::default()), (30.0, 0, true));
    assert_eq!(show(1000, &Edits::default()), (10.0, 6, false));
}

#[test]
fn a_window_draws_only_a_few_times_its_area() {
    let size = (100.0, 50.0);
    let mut root = row_root();
    root.layout = proto::scene::LAYOUT_STACK;
    let layers = (2..14).map(|id| {
        let mut layer = node(id, 1);
        layer.layout = proto::scene::LAYOUT_STACK;
        layer.color = [0.0, 0.0, id as f32 / 255.0, 0.5];
        layer
    });
    let scene = scene_of(&std::iter::once(root).chain(layers).collect::<Vec<_>>());
    let mut stage = Stage::new();
    stage.show(&scene, size, &Edits::default());
    let blue = |stage: &Stage| stage.drawn().iter().map(|d| d.color[2]).collect::<Vec<_>>();
    assert_eq!(blue(&stage), [255, 2, 3, 4, 5, 6, 7, 8]);
    // the one being dragged is not what is left out
    let mut edits = Edits::default();
    edits.frame(scene.handle(13).unwrap(), Change::Raise);
    stage.show(&scene, size, &edits);
    assert_eq!(blue(&stage), [255, 2, 3, 4, 5, 6, 7, 13]);

    // the same within one region
    let nodes: Vec<_> = [row_root(), node(2, 1)].into_iter().chain((3..15).map(|id| node(id, 2))).collect();
    let scene = scene_of(&nodes);
    let ids: Vec<_> = std::iter::once((2, 13)).chain((3..15).map(|id| (id, id - 1))).collect();
    let mut full = content(&scene, &ids, 100.0);
    for rect in &mut full.rects {
        (rect.w, rect.h) = size;
    }
    assert_eq!(composed(&scene, 100.0, vec![full]).drawn().len(), 8);
}

#[test]
fn what_an_opaque_box_covers_is_not_drawn() {
    let drawn = |alpha: f32, radius: f32| {
        let mut root = row_root();
        root.layout = proto::scene::LAYOUT_STACK;
        let mut top = node(3, 1);
        (top.color[3], top.radius) = (alpha, radius);
        let scene = scene_of(&[root, node(2, 1), top, node(4, 2)]);
        let stage = composed(&scene, 150.0, vec![content(&scene, &[(2, 2), (4, 2)], 150.0)]);
        let mut visible = crate::frame::Visible::default();
        let entry = Entry::new([20.0, 20.0], [20.0, 20.0, 170.0, 70.0]);
        assert!(visible.add(0, entry.clip, &[(&entry, stage.painted.draws())], (300.0, 300.0)));
        let count = visible.lists().map(|(_, _, draws)| draws.len()).sum::<usize>();
        count
    };
    assert_eq!(drawn(0.5, 0.0), 3); // root and region, its content, the box on top
    assert_eq!(drawn(1.0, 4.0), 3);
    assert_eq!(drawn(1.0, 0.0), 1);
}

#[test]
fn hidden_regions_keep_their_range_and_removed_ones_give_it_back() {
    let (scene, mut stage) = cards(false);
    let size = (300.0, 50.0);
    let mut edits = Edits::default();
    edits.frame(scene.handle(2).unwrap(), Change::Visible(false));
    stage.show(&scene, size, &edits);
    assert_eq!(stage.drawn().len(), 3); // root, the right region and what is in it
    stage.show(&scene, size, &Edits::default());
    assert_eq!(stage.written_to_regions(), 0);
    assert_eq!(stage.drawn().len(), 10);

    let patches = vec![Patch::Remove { node: 2 }];
    let next = scene.apply(&Commit { seq: 2, ack_seq: 0, patches }).unwrap();
    stage.show(&next, size, &Edits::default());
    assert!(!stage.ranges.unused());
    stage.painted.clear(&mut stage.ranges);
    assert!(stage.ranges.unused());
}
