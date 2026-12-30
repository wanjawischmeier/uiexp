//! A scaffold shell around a flex card grid. A timer changes content; behaviours do the rest:
//! drag the wall beside the sidebar, drag cards and tiles to reorder them, hover and click
//! them, right-click a card to close it, press `a` to add one and space to swap the page.

use sdk::{
    on_click_child, on_drag, on_drag_child, on_hover_child, on_key, AlignItems, Behavior, Button, Event,
    Justify, Len, Node, NodeSpec, Num, Patches, Side, Slot, Value, NO_NODE,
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
const CARD_DRAG: u32 = 7;
const TILE_DRAG: u32 = 8;
const ADD_KEY: u32 = 9;

// event tags
const WIDTH: u32 = 1; // the sidebar's new width
const LIT: u32 = 2;   // the clicked tile
const CLOSE: u32 = 3; // the card to close
const FLIP: u32 = 4;
const MOVE_CARD: u32 = 5; // the card, the anchor and the side of a drop
const MOVE_TILE: u32 = 6;
const ADD: u32 = 7;

const HEAVY_TEXT: [&str; 4] = [
    "This region stands for one that is slow to lay out.",
    "Its box follows the sidebar, so it needs a new layout whenever the sidebar changes.",
    "Until then it shows its fallback, and the frame stays on time.",
    "When only the text changes, the previous layout stays.",
];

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

/// Drag a child of `container` to another place among its siblings.
fn sortable(id: u32, container: u32, tag: u32) -> Behavior {
    const LAST: Slot<Node> = Slot::new(0); // what the pointer was over
    const ANCHOR: Slot<Node> = Slot::new(1); // where the preview put the card
    const SIDE: Slot<Num> = Slot::new(2);
    on_drag_child(id, container)
        .on_move(|g| {
            let card = g.pressed();
            g.translate(card, g.pointer_dx(), g.pointer_dy());
            g.raise(card);
            let over = g.child_at(container, g.pointer_x(), g.pointer_y());
            let entered = over.exists() & over.ne(g.load(LAST)) & over.ne(card);
            let side = g.side_of(over, card);
            g.when(entered).preview_move(card, side, over);
            g.when(entered).store(ANCHOR, over);
            g.when(entered).store(SIDE, side);
            g.store(LAST, over);
        })
        .on_release(|g| g.emit(tag, (g.pressed(), g.load(ANCHOR), g.load(SIDE))))
}

/// Do in `list` what a drop reported. Returns the moved entry and what it now comes before.
fn drop_in(list: &mut Vec<u32>, id: impl Fn(u32) -> u32, [node, anchor, side]: [Value; 3]) -> Option<(u32, Option<u32>)> {
    let find = |list: &[u32], v: Value| list.iter().position(|&n| v.node() == Some(id(n)));
    let n = list[find(&*list, node)?];
    find(&*list, anchor)?; // the drag may never have been over another one
    list.retain(|&other| other != n);
    let at = find(&*list, anchor)? + usize::from(side.num() == Side::After as u8 as f32);
    list.insert(at, n);
    Some((id(n), list.get(at + 1).map(|&next| id(next))))
}

fn behaviors(p: &mut Patches) {
    p.behavior(sortable(CARD_DRAG, GRID, MOVE_CARD));
    p.behavior(sortable(TILE_DRAG, TILES, MOVE_TILE));
    p.behavior(on_key(ADD_KEY, ROOT, 'a').on_release(|g| g.emit(ADD, ())));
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
    tiles: Vec<u32>, // the same for tiles
    next: u32,
    lit_card: Option<u32>,
    lit_tile: u32,
    width: f32, // of the sidebar
    shown_page: usize,
}

impl View {
    pub fn new() -> View {
        View { cards: Vec::new(), tiles: (0..TILE_COUNT).collect(), next: 0, lit_card: None, lit_tile: 0, width: SIDEBAR_WIDTH, shown_page: 0 }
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
        let Some((tag, args)) = event.emit else { return };
        let value = args[0];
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
            MOVE_CARD => {
                if let Some((card, before)) = drop_in(&mut self.cards, card_id, args) {
                    p.move_to(card, GRID, before);
                }
            }
            MOVE_TILE => {
                if let Some((tile, before)) = drop_in(&mut self.tiles, tile_id, args) {
                    p.move_to(tile, TILES, before);
                }
            }
            ADD if self.cards.len() < MAX_CARDS => self.add(p),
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

        // highlight the first card
        if tick % 4 == 0 {
            if let Some(old) = self.lit_card.filter(|n| self.cards.contains(n)) {
                p.update(card(old));
            }
            if let Some(&n) = self.cards.first() {
                p.update(card(n).color(HIGHLIGHT));
                self.lit_card = Some(n);
            }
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
