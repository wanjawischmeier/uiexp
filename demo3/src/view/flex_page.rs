//! The first page: a flex grid of cards, a scaffold grid of tiles and the slow regions.

use super::*;
use sdk::{AlignItems, Justify, Len, NodeSpec, Patches};

pub const TILE_COUNT: u32 = 6;

const HEAVY_TEXT: [&str; 4] = [
    "This region stands for one that is slow to lay out.",
    "Its box follows the sidebar, so it needs a new layout whenever the sidebar changes.",
    "Until then it shows its fallback, and the frame stays on time.",
    "When only the text changes, the previous layout stays.",
];

/// Each card uses two ids, the box and then its label. These are for the ones the app makes
/// by itself; a card made from the template keeps the ids it came with.
pub fn own_card_id(n: u32) -> u32 {
    100 + 2 * n
}

pub fn card(id: u32, parent: u32, n: u32) -> NodeSpec {
    NodeSpec::new(id, parent)
        .size(Len::px(140.0 + (n % 3) as f32 * 40.0), Len::px(90.0))
        .shrink(0.0)
        .padding(10.0)
        .radius(10.0)
        .color(COLORS[n as usize % COLORS.len()])
}

pub fn card_label(id: u32, n: u32) -> NodeSpec {
    NodeSpec::text(id + 1, id, &format!("card {n}"), 15.0).text_color(TEXT)
}

/// Each tile uses two ids, like a card.
pub fn tile_id(n: u32) -> u32 {
    40 + 2 * n
}

pub fn tile(n: u32, lit: bool) -> NodeSpec {
    NodeSpec::new(tile_id(n), TILES)
        .column()
        .justify(Justify::Center)
        .align_items(AlignItems::Center)
        .radius(8.0)
        .color(if lit { HIGHLIGHT } else { PANEL })
}

pub fn page(shown: bool) -> NodeSpec {
    NodeSpec::new(FLEX_PAGE, MAIN).scaffold_column().visible(shown)
}

pub fn heavy_line(region: u32, i: usize, tick: u64) -> NodeSpec {
    let text = format!("{} ({tick})", HEAVY_TEXT[i]);
    NodeSpec::text(region + 1 + i as u32, region, &text, 13.0).text_color(TEXT).wrap_text()
}

fn heavy(p: &mut Patches) {
    let region = |id| NodeSpec::new(id, HEAVY).column().gap(4.0).padding(8.0).radius(8.0).color(PANEL);
    p.insert(NodeSpec::new(HEAVY, FLEX_PAGE).fixed(150.0).scaffold_row().gap(8.0).padding(8.0));
    p.insert(region(HEAVY_SKELETON));
    p.insert(NodeSpec::new(SKELETON, HEAVY_SKELETON).skeleton().scaffold_column().gap(8.0));
    for i in 1..=3 {
        p.insert(NodeSpec::new(SKELETON + i, SKELETON).fixed(20.0).radius(4.0).color([0.25, 0.27, 0.36, 1.0]));
    }
    p.insert(region(HEAVY_CLIP).fallback_clip_old());
    for id in [HEAVY_SKELETON, HEAVY_CLIP] {
        for i in 0..HEAVY_TEXT.len() {
            p.insert(heavy_line(id, i, 0));
        }
    }
}

/// The page without its cards, which the model adds.
pub fn build(p: &mut Patches, lit_tile: u32, shown: bool) {
    p.insert(page(shown))
        .insert(NodeSpec::new(GRID, FLEX_PAGE).row().wrap().gap(10.0).padding(12.0).ease())
        .insert(NodeSpec::new(TILES, FLEX_PAGE).fixed(112.0).grid(120.0, 44.0).gap(8.0).padding(8.0).ease());
    for n in 0..TILE_COUNT {
        p.insert(tile(n, n == lit_tile));
        p.insert(NodeSpec::text(tile_id(n) + 1, tile_id(n), &format!("tile {n}"), 13.0).text_color(TEXT));
    }
    heavy(p);
}
