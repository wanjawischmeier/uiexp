//! A scaffold shell around a flex card grid. A timer changes content; behaviours do the rest:
//! drag the wall beside the sidebar, hover and click tiles and cards, right-click a card to
//! close it, press space to swap the page.

use sdk::{
    on_click_child, on_drag, on_hover_child, on_key, AlignItems, Button, Event, Justify, Len, NodeSpec, Num,
    Patches, Slot, NO_NODE,
};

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
const WALL: u32 = 15; // between the sidebar and the rest

// behaviour ids
const WALL_DRAG: u32 = 1;
const TILE_HOVER: u32 = 2;
const TILE_CLICK: u32 = 3;
const CARD_HOVER: u32 = 4;
const CARD_CLOSE: u32 = 5;
const PAGE_KEY: u32 = 6;

// event tags
const WIDTH: u32 = 1; // the sidebar's new width
const LIT: u32 = 2;   // the clicked tile
const CLOSE: u32 = 3; // the card to close
const FLIP: u32 = 4;

const HEAVY_TEXT: [&str; 4] = [
    "This region stands for one that is slow to lay out.",
    "Its box follows the sidebar, so it needs a new layout whenever the sidebar changes.",
    "Until then it shows its fallback, and the frame stays on time.",
    "When only the text changes, the previous layout stays.",
];

const MIN_CARDS: usize = 6;
const MAX_CARDS: usize = 12;
const TILE_COUNT: u32 = 6;

const SIDEBAR_WIDTH: f32 = 220.0;
const SIDEBAR_MIN: f32 = 80.0;
const SIDEBAR_MAX: f32 = 400.0;

const LABELS: [&str; 5] = ["Inbox", "Today", "Upcoming", "Archive", "A long label that a narrow sidebar clips"];
const PAGE_TEXT: [&str; 2] = [
    "Page one. Both pages are laid out, so swapping them takes one frame.",
    "Page two. This text wraps inside its box and is clipped if it does not fit.",
];

const TEXT: [f32; 4] = [0.92, 0.94, 1.0, 1.0];
const PANEL: [f32; 4] = [0.13, 0.15, 0.22, 1.0];
const HIGHLIGHT: [f32; 4] = [0.55, 0.5, 0.2, 1.0];
const HOVER: [f32; 4] = [0.3, 0.34, 0.5, 1.0];
const DOWN: [f32; 4] = [0.75, 0.7, 0.3, 1.0];
const WALL_COLOR: [f32; 4] = [0.28, 0.31, 0.44, 1.0];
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

fn sidebar(width: f32) -> NodeSpec {
    NodeSpec::new(SIDEBAR, BODY)
        .fixed(width)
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

fn behaviors(p: &mut Patches) {
    const START: Slot<Num> = Slot::new(0); // the width when the drag began
    p.behavior(
        on_drag(WALL_DRAG, WALL)
            .on_start(|g| g.store(START, g.rect_w(SIDEBAR)))
            .on_move(|g| {
                let width = (g.load(START) + g.pointer_dx()).clamp(SIDEBAR_MIN, SIDEBAR_MAX);
                g.set_size(SIDEBAR, width);
                g.set_color(WALL, HIGHLIGHT);
            })
            .on_release(|g| {
                let width = (g.load(START) + g.pointer_dx()).clamp(SIDEBAR_MIN, SIDEBAR_MAX);
                g.emit(WIDTH, (width,));
            }),
    );
    p.behavior(on_hover_child(TILE_HOVER, TILES).on_move(|g| g.set_color(g.pressed(), HOVER)));
    p.behavior(
        on_click_child(TILE_CLICK, TILES)
            .on_move(|g| g.set_color(g.pressed(), DOWN))
            .on_release(|g| {
                g.set_color(g.pressed(), HIGHLIGHT);
                g.emit(LIT, (g.pressed(),));
            }),
    );
    p.behavior(on_hover_child(CARD_HOVER, GRID).on_move(|g| g.set_color(g.pressed(), HOVER)));
    p.behavior(on_click_child(CARD_CLOSE, GRID).button(Button::Right).on_release(|g| {
        g.set_visible(g.pressed(), false);
        g.emit(CLOSE, (g.pressed(),));
    }));
    p.behavior(on_key(PAGE_KEY, ROOT, ' ').on_release(|g| g.emit(FLIP, ())));
}

fn tick_label(tick: u64) -> NodeSpec {
    NodeSpec::text(TICK, HEADER, &format!("tick {tick}"), 14.0).text_color(TEXT)
}

pub struct View {
    cards: Vec<u32>, // card numbers in display order
    next: u32,
    lit_card: Option<u32>,
    lit_tile: u32,
    width: f32, // of the sidebar
    shown_page: usize,
}

impl View {
    pub fn new() -> View {
        View { cards: Vec::new(), next: 0, lit_card: None, lit_tile: 0, width: SIDEBAR_WIDTH, shown_page: 0 }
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
            .insert(sidebar(self.width))
            .insert(NodeSpec::new(WALL, BODY).fixed(6.0).scaffold_column().color(WALL_COLOR));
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
        behaviors(p);
    }

    /// Make the scene say what a behaviour showed.
    pub fn event(&mut self, event: &Event, p: &mut Patches) {
        let Some((tag, [value, ..])) = event.emit else { return };
        match tag {
            WIDTH => {
                self.width = value.num();
                p.update(sidebar(self.width));
            }
            LIT => {
                if let Some(n) = (0..TILE_COUNT).find(|&n| value.node() == Some(tile_id(n))) {
                    p.update(tile(self.lit_tile, false));
                    self.lit_tile = n;
                    p.update(tile(n, true));
                }
            }
            CLOSE => {
                if let Some(at) = self.cards.iter().position(|&n| value.node() == Some(card_id(n))) {
                    p.remove(card_id(self.cards.remove(at)));
                }
            }
            FLIP => {
                self.shown_page = 1 - self.shown_page;
                for i in 0..PAGE.len() {
                    p.update(page(i, self.shown_page));
                }
            }
            _ => {}
        }
    }

    pub fn step(&mut self, tick: u64, p: &mut Patches) {
        p.update(tick_label(tick));
        // a content change in an unchanged box
        if tick % 8 == 0 {
            p.update(heavy_line(HEAVY_SKELETON, 0, tick));
            p.update(heavy_line(HEAVY_CLIP, 0, tick));
        }

        match tick % 4 {
            // move the last card to the front
            1 if self.cards.len() > 1 => {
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
                if let Some(&n) = self.cards.first() {
                    p.update(card(n).color(HIGHLIGHT));
                    self.lit_card = Some(n);
                }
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
