//! The app's state, and the patches that keep renderd's scene in step with it.

use crate::behaviors::*;
use crate::compact::{self, Item};
use crate::view::{
    dashboard_page::{self, widget_id, widget_of},
    flex_page::{self, card, card_label, heavy_line, own_card_id, tile, tile_id, TILE_COUNT},
    shell::{self, button, overlay, sidebar, tab, tick_label},
    *,
};
use crate::Demo;
use sdk::{Drag, Event, Intent, Patches, Side, Value};
use std::time::Duration;

const MAX_CARDS: usize = 12;
const SIDEBAR_WIDTH: f32 = 220.0;
/// Of the dashboard, until renderd has said.
const BOARD_WIDTH: f32 = 700.0;

/// x, y, width and height of each widget at the start, in grid cells.
const WIDGETS: [[u32; 4]; 7] = [
    [0, 0, 2, 2],
    [2, 0, 3, 1],
    [5, 0, 1, 3],
    [2, 1, 1, 2],
    [3, 1, 2, 2],
    [0, 2, 2, 1],
    [0, 3, 4, 1],
];

/// The dashboard. The layout is committed when a widget is dropped; while one is dragged,
/// what renderd shows is worked out from the committed layout and the newest intent, so
/// dragging back and forth leaves no trace.
struct Dashboard {
    items: Vec<Item>,
    width: f32,
    live: Option<Drag>,    // from the newest intent
    dropped: Option<Drag>, // the newest drop or cancel
    sent: (u64, Vec<[f32; 4]>), // the gesture answered last, and with what
}

impl Dashboard {
    fn new() -> Dashboard {
        let items: Vec<Item> = WIDGETS.iter().map(|&[x, y, w, h]| Item { x, y, w, h }).collect();
        let items = compact::compact(&items, None);
        Dashboard { items, width: BOARD_WIDTH, live: None, dropped: None, sent: (0, Vec::new()) }
    }

    fn rects(&self, items: &[Item]) -> Vec<[f32; 4]> {
        items.iter().map(|&item| compact::rect(item, self.width)).collect()
    }

    /// The layout with the dragged widget where `drag` has it.
    fn with(&self, drag: &Drag) -> Vec<Item> {
        let (x, y) = compact::cell_at(drag.card_at, self.width);
        compact::compact(&self.items, widget_of(drag.card).map(|n| (n, x, y)))
    }

    /// The drag that is still running, as far as the app knows.
    fn running(&self) -> Option<Drag> {
        let over = self.dropped.map_or(0, |d| d.gesture);
        self.live.filter(|d| d.gesture > over)
    }

    fn intent(&mut self, intent: &Intent) {
        if let Some(board) = intent.containers.iter().find(|c| c.node == BOARD) {
            self.width = board.w;
        }
        self.live = intent.drag;
    }

    fn finish(&mut self, drag: &Drag, cancelled: bool) {
        if !cancelled {
            self.items = self.with(drag);
        }
        self.dropped = Some(*drag);
    }

    /// Place every widget, if renderd may not have these rects. `ack` is for the commit
    /// that acks a drop, which always carries them.
    fn place(&mut self, p: &mut Patches, ack: bool) {
        let running = self.running();
        let rects = match &running {
            Some(drag) => self.rects(&self.with(drag)),
            None => self.rects(&self.items),
        };
        let answers = running.or(self.dropped);
        // renderd ignores answers to an outdated drag, so a new drag starts over
        let key = (answers.map_or(0, |d| d.gesture), rects);
        if !ack && key == self.sent {
            return;
        }
        if let Some(drag) = &answers {
            p.answer(drag);
        }
        for (n, &rect) in key.1.iter().enumerate() {
            p.place(widget_id(n), rect);
        }
        self.sent = key;
    }
}

/// Do in `list` what a drop reported. Returns the moved entry and what it now comes before.
fn drop_in<T: Copy + PartialEq>(
    list: &mut Vec<T>,
    id: impl Fn(T) -> u32,
    [node, anchor, side]: [Value; 3],
) -> Option<(u32, Option<u32>)> {
    let find = |list: &[T], v: Value| list.iter().position(|&n| v.node() == Some(id(n)));
    let n = list[find(&*list, node)?];
    find(&*list, anchor)?; // the drag may never have been over another one
    list.retain(|&other| other != n);
    let at = find(&*list, anchor)? + usize::from(side.num() == Side::After as u8 as f32);
    list.insert(at, n);
    Some((id(n), list.get(at + 1).map(|&next| id(next))))
}

pub struct Model {
    dashboard: Dashboard,
    drop_timeout: Option<Duration>,
    cards: Vec<(u32, u32)>, // id and number, in display order
    tiles: Vec<u32>,        // tile numbers in display order
    next: u32,              // the number of the next card
    full: bool,             // no more cards can be added
    lit_card: Option<u32>,  // its id
    lit_tile: u32,
    width: f32, // of the sidebar
    shown_page: usize,
}

impl Model {
    pub fn new(drop_timeout: Option<Duration>) -> Model {
        Model {
            dashboard: Dashboard::new(),
            drop_timeout,
            cards: Vec::new(),
            tiles: (0..TILE_COUNT).collect(),
            next: 0,
            full: false,
            lit_card: None,
            lit_tile: 0,
            width: SIDEBAR_WIDTH,
            shown_page: 0,
        }
    }
}

impl Demo for Model {
    fn build(&mut self, p: &mut Patches) {
        shell::build(p, self.width, self.shown_page);
        flex_page::build(p, self.lit_tile, self.shown_page == 0);
        let rects = self.dashboard.rects(&self.dashboard.items);
        dashboard_page::build(p, &rects, self.shown_page == 1);
        shell::build_overlay(p);
        p.insert(card(CARD_TEMPLATE, ROOT, self.next).template());
        p.insert(card_label(CARD_TEMPLATE, self.next));
        for _ in 0..8 {
            self.add(None, p);
        }
        behaviors(p, self.drop_timeout);
        add_behaviors(p);
    }

    /// Make the scene say what a behaviour showed. A drop on the dashboard still needs
    /// `Dashboard::place` in the same commit as the ack.
    fn event(&mut self, event: &Event, p: &mut Patches) {
        if let Some(drag) = &event.drag {
            self.dashboard.finish(drag, event.cancelled);
        }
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
                if let Some(at) = self.cards.iter().position(|c| value.node() == Some(c.0)) {
                    p.remove(self.cards.remove(at).0);
                    self.update_full(p);
                }
            }
            MOVE_CARD => {
                if let Some((card, before)) = drop_in(&mut self.cards, |c| c.0, args) {
                    p.move_to(card, GRID, before);
                }
            }
            MOVE_TILE => {
                if let Some((tile, before)) = drop_in(&mut self.tiles, tile_id, args) {
                    p.move_to(tile, TILES, before);
                }
            }
            ADD if !self.full => self.add(event.instance, p),
            FLIP => self.show_page(1 - self.shown_page, p),
            _ => {
                if let Some(i) = TAB.iter().position(|&t| t == tag) {
                    self.show_page(i, p);
                } else if tag == SHOW_OVERLAY {
                    p.update(overlay(value.bool()));
                }
            }
        }
    }

    fn step(&mut self, tick: u64, p: &mut Patches) {
        p.update(tick_label(tick));
        // a content change in an unchanged box
        if tick % 8 == 0 {
            p.update(heavy_line(HEAVY_SKELETON, 0, tick));
            p.update(heavy_line(HEAVY_CLIP, 0, tick));
        }

        // highlight the first card
        if tick % 4 == 0 {
            if let Some(&(id, n)) = self.cards.iter().find(|c| Some(c.0) == self.lit_card) {
                p.update(card(id, GRID, n));
            }
            if let Some(&(id, n)) = self.cards.first() {
                p.update(card(id, GRID, n).color(HIGHLIGHT));
                self.lit_card = Some(id);
            }
        }
    }

    fn intent(&mut self, intent: &Intent) {
        self.dashboard.intent(intent);
    }

    fn place(&mut self, p: &mut Patches, dropped: bool) {
        self.dashboard.place(p, dropped);
    }
}

impl Model {
    fn show_page(&mut self, shown: usize, p: &mut Patches) {
        self.shown_page = shown;
        p.update(flex_page::page(shown == 0));
        p.update(dashboard_page::board(shown == 1));
        for i in 0..PAGE.len() {
            p.update(tab(i, shown));
        }
    }

    /// Add the next card, under the id of the instance that already shows it, if there is one.
    fn add(&mut self, instance: Option<u32>, p: &mut Patches) {
        let n = self.next;
        self.next += 1;
        let id = instance.unwrap_or(own_card_id(n));
        p.insert(card(id, GRID, n));
        p.insert(card_label(id, n));
        self.cards.push((id, n));
        // the template looks like the card that comes next
        p.update(card(CARD_TEMPLATE, ROOT, self.next).template());
        p.update(card_label(CARD_TEMPLATE, self.next));
        self.update_full(p);
    }

    fn update_full(&mut self, p: &mut Patches) {
        let full = self.cards.len() >= MAX_CARDS;
        if full == self.full {
            return;
        }
        self.full = full;
        p.update(button(ADD_BUTTON, if full { DISABLED } else { PANEL }));
        if full {
            for id in ADD_BEHAVIORS {
                p.remove_behavior(id);
            }
        } else {
            add_behaviors(p);
        }
    }
}
