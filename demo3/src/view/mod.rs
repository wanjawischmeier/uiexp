//! A scaffold shell around a flex card grid. Until real interactions exist, a timer exercises
//! every patch type, a resizing sidebar and a page swap.

use sdk::{AlignItems, Justify, Len, NodeSpec, Patches, NO_NODE};

const ROOT: u32 = 1; // scaffold column
const HEADER: u32 = 2;
const TITLE: u32 = 3;
const TICK: u32 = 4;
const BODY: u32 = 5; // scaffold row
const SIDEBAR: u32 = 6;
const MAIN: u32 = 7; // scaffold column
const GRID: u32 = 8;
const TILES: u32 = 9; // scaffold grid
const PAGES: u32 = 10; // scaffold stack
const PAGE: [u32; 2] = [11, 13]; // each page's text is the next id
const LABEL_BASE: u32 = 20;
// Two regions meant to be slowed down, with different fallbacks. Their lines follow their id.
const HEAVY: u32 = 60; // scaffold row
const HEAVY_SKELETON: u32 = 61;
const SKELETON: u32 = 66; // its bars follow
const HEAVY_CLIP: u32 = 70;

const HEAVY_TEXT: [&str; 4] = [
    "This region stands for one that is slow to lay out.",
    "Its box follows the sidebar, so it needs a new layout whenever the sidebar changes.",
    "Until then it shows its fallback, and the frame stays on time.",
    "When only the text changes, the previous layout stays.",
];

const MIN_CARDS: usize = 6;
const MAX_CARDS: usize = 12;
const TILE_COUNT: u32 = 6;

const SIDEBAR_WIDE: f32 = 220.0;
const SIDEBAR_NARROW: f32 = 120.0;

const LABELS: [&str; 5] = ["Inbox", "Today", "Upcoming", "Archive", "A long label that a narrow sidebar clips"];
const PAGE_TEXT: [&str; 2] = [
    "Page one. Both pages are laid out, so swapping them takes one frame.",
    "Page two. This text wraps inside its box and is clipped if it does not fit.",
];

const TEXT: [f32; 4] = [0.92, 0.94, 1.0, 1.0];
const PANEL: [f32; 4] = [0.13, 0.15, 0.22, 1.0];
const HIGHLIGHT: [f32; 4] = [0.55, 0.5, 0.2, 1.0];
const COLORS: [[f32; 4]; 4] = [
    [0.35, 0.2, 0.22, 1.0],
    [0.2, 0.32, 0.35, 1.0],
    [0.25, 0.22, 0.4, 1.0],
    [0.2, 0.34, 0.22, 1.0],
];

/// Each card uses two ids: the box and its label.
fn card_id(n: u32) -> u32 {
    100 + 2 * n
}

fn card(n: u32) -> NodeSpec {
    NodeSpec::new(card_id(n), GRID)
        .size(Len::px(140.0 + (n % 3) as f32 * 40.0), Len::px(90.0))
        .shrink(0.0)
        .padding(10.0)
        .radius(10.0)
        .color(COLORS[n as usize % COLORS.len()])
}

/// Each tile uses two ids, like a card.
fn tile_id(n: u32) -> u32 {
    40 + 2 * n
}

fn tile(n: u32, lit: bool) -> NodeSpec {
    NodeSpec::new(tile_id(n), TILES)
        .column()
        .justify(Justify::Center)
        .align_items(AlignItems::Center)
        .radius(8.0)
        .color(if lit { HIGHLIGHT } else { PANEL })
}

fn sidebar(wide: bool) -> NodeSpec {
    NodeSpec::new(SIDEBAR, BODY)
        .fixed(if wide { SIDEBAR_WIDE } else { SIDEBAR_NARROW })
        .column()
        .gap(10.0)
        .padding(12.0)
        .color(PANEL)
}

fn page(i: usize, shown: usize) -> NodeSpec {
    NodeSpec::new(PAGE[i], PAGES)
        .column()
        .padding(10.0)
        .radius(8.0)
        .color(COLORS[1 + i])
        .visible(i == shown)
}

fn heavy_line(region: u32, i: usize, tick: u64) -> NodeSpec {
    let text = format!("{} ({tick})", HEAVY_TEXT[i]);
    NodeSpec::text(region + 1 + i as u32, region, &text, 13.0).text_color(TEXT).wrap_text()
}

fn heavy(p: &mut Patches) {
    let region = |id| NodeSpec::new(id, HEAVY).column().gap(4.0).padding(8.0).radius(8.0).color(PANEL);
    p.insert(NodeSpec::new(HEAVY, MAIN).fixed(150.0).scaffold_row().gap(8.0).padding(8.0));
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

fn tick_label(tick: u64) -> NodeSpec {
    NodeSpec::text(TICK, HEADER, &format!("tick {tick}"), 14.0).text_color(TEXT)
}

pub struct View {
    cards: Vec<u32>, // card numbers in display order
    next: u32,
    lit_card: Option<u32>,
    lit_tile: u32,
    wide: bool,
    shown_page: usize,
}

impl View {
    pub fn new() -> View {
        View { cards: Vec::new(), next: 0, lit_card: None, lit_tile: 0, wide: true, shown_page: 0 }
    }

    pub fn build(&mut self, p: &mut Patches) {
        p.insert(NodeSpec::new(ROOT, NO_NODE).scaffold_column().color([0.08, 0.09, 0.13, 1.0]))
            .insert(
                NodeSpec::new(HEADER, ROOT)
                    .fixed(48.0)
                    .padding(12.0)
                    .gap(16.0)
                    .align_items(AlignItems::Center)
                    .color([0.18, 0.2, 0.29, 1.0]),
            )
            .insert(NodeSpec::text(TITLE, HEADER, "renderd demo3", 18.0).text_color(TEXT))
            .insert(tick_label(0))
            .insert(NodeSpec::new(BODY, ROOT).scaffold_row())
            .insert(sidebar(self.wide));
        for (i, label) in LABELS.iter().enumerate() {
            p.insert(NodeSpec::text(LABEL_BASE + i as u32, SIDEBAR, label, 14.0).text_color(TEXT));
        }
        p.insert(NodeSpec::new(MAIN, BODY).scaffold_column())
            .insert(NodeSpec::new(GRID, MAIN).row().wrap().gap(10.0).padding(12.0))
            .insert(NodeSpec::new(TILES, MAIN).fixed(112.0).grid(120.0, 44.0).gap(8.0).padding(8.0));
        for n in 0..TILE_COUNT {
            p.insert(tile(n, n == self.lit_tile));
            p.insert(NodeSpec::text(tile_id(n) + 1, tile_id(n), &format!("tile {n}"), 13.0).text_color(TEXT));
        }
        p.insert(NodeSpec::new(PAGES, MAIN).fixed(80.0).stack().padding(8.0));
        for i in 0..PAGE.len() {
            p.insert(page(i, self.shown_page));
            p.insert(NodeSpec::text(PAGE[i] + 1, PAGE[i], PAGE_TEXT[i], 14.0).text_color(TEXT).wrap_text());
        }
        heavy(p);
        for _ in 0..8 {
            self.add(p);
        }
    }

    pub fn step(&mut self, tick: u64, p: &mut Patches) {
        p.update(tick_label(tick));
        // a content change in an unchanged box
        if tick % 8 == 0 {
            p.update(heavy_line(HEAVY_SKELETON, 0, tick));
            p.update(heavy_line(HEAVY_CLIP, 0, tick));
        }

        // a colour change on a scaffold-placed box: shows without waiting for the worker
        p.update(tile(self.lit_tile, false));
        self.lit_tile = (self.lit_tile + 1) % TILE_COUNT;
        p.update(tile(self.lit_tile, true));

        if tick % 6 == 0 {
            self.wide = !self.wide;
            p.update(sidebar(self.wide));
        }
        if tick % 5 == 0 {
            self.shown_page = 1 - self.shown_page;
            for i in 0..PAGE.len() {
                p.update(page(i, self.shown_page));
            }
        }

        match tick % 4 {
            // move the last card to the front
            1 => {
                let first = self.cards[0];
                if let Some(last) = self.cards.pop() {
                    p.move_to(card_id(last), GRID, Some(card_id(first)));
                    self.cards.insert(0, last);
                }
            }
            2 if self.cards.len() < MAX_CARDS => self.add(p),
            3 if self.cards.len() > MIN_CARDS => {
                let n = self.cards.remove(0);
                p.remove(card_id(n));
            }
            0 => {
                if let Some(old) = self.lit_card.filter(|n| self.cards.contains(n)) {
                    p.update(card(old));
                }
                let n = self.cards[0];
                p.update(card(n).color(HIGHLIGHT));
                self.lit_card = Some(n);
            }
            _ => {}
        }
    }

    fn add(&mut self, p: &mut Patches) {
        let n = self.next;
        self.next += 1;
        p.insert(card(n));
        p.insert(NodeSpec::text(card_id(n) + 1, card_id(n), &format!("card {n}"), 15.0).text_color(TEXT));
        self.cards.push(n);
    }
}
