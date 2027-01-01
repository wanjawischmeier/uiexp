//! The behaviours renderd runs without the app, and the tags of what they report.

use crate::view::*;
use sdk::{
    on_click, on_click_child, on_drag, on_drag_child, on_hover, on_hover_child, on_key, Behavior, Button, Effects,
    Gesture, Node, Num, Patches, Slot,
};
use std::time::Duration;

const SIDEBAR_MIN: f32 = 80.0;
const SIDEBAR_MAX: f32 = 400.0;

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
const ADD_CLICK: u32 = 10;
const ADD_HOVER: u32 = 11;
const OVERLAY_KEY: u32 = 12;
const TAB_CLICK: [u32; 2] = [13, 14];
const WIDGET_DRAG: u32 = 15;
const WIDGET_HOVER: u32 = 16;

// event tags
pub const WIDTH: u32 = 1; // the sidebar's new width
pub const LIT: u32 = 2;   // the clicked tile
pub const CLOSE: u32 = 3; // the card to close
pub const FLIP: u32 = 4;
pub const MOVE_CARD: u32 = 5; // the card, the anchor and the side of a drop
pub const MOVE_TILE: u32 = 6;
pub const ADD: u32 = 7;
pub const TAB: [u32; 2] = [8, 9];
pub const SHOW_OVERLAY: u32 = 10; // whether it is shown now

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

/// The dashboard's drag: renderd only moves the widget. The app is told where it is, places
/// the others, and gets the drop in the event.
fn widget_drag(drop_timeout: Option<Duration>) -> Behavior {
    let drag = on_drag_child(WIDGET_DRAG, BOARD).intents().on_move(|g| {
        let widget = g.pressed();
        g.translate(widget, g.pointer_dx(), g.pointer_dy());
        g.raise(widget);
    });
    match drop_timeout {
        Some(wait) => drag.drop_timeout(wait),
        None => drag,
    }
}

/// The new card shows at once, made from the template. The app takes it over with the id in
/// the event. Nothing happens while too many are waiting for that.
fn add_card(g: &Gesture) {
    let free = g.can_instantiate(CARD_TEMPLATE);
    g.when(free).instantiate(CARD_TEMPLATE, GRID, g.none());
    g.when(free).emit(ADD, ());
}

/// Show one page and highlight its tab, without waiting for the app.
fn show_page(e: &Effects, shown: usize) {
    for i in 0..PAGE.len() {
        e.set_visible(PAGE[i], i == shown);
        e.set_color(TABS[i], if i == shown { HIGHLIGHT } else { PANEL });
    }
}

pub const ADD_BEHAVIORS: [u32; 3] = [ADD_KEY, ADD_HOVER, ADD_CLICK];

/// Removed while the grid is full.
pub fn add_behaviors(p: &mut Patches) {
    p.behavior(on_key(ADD_KEY, ROOT, 'a').on_release(add_card));
    p.behavior(on_hover(ADD_HOVER, ADD_BUTTON).on_move(|g| {
        let free = g.can_instantiate(CARD_TEMPLATE);
        g.when(free).set_color(ADD_BUTTON, HOVER);
        g.when(!free).set_color(ADD_BUTTON, DISABLED);
    }));
    p.behavior(
        on_click(ADD_CLICK, ADD_BUTTON)
            .on_move(|g| g.when(g.can_instantiate(CARD_TEMPLATE)).set_color(ADD_BUTTON, DOWN))
            .on_release(add_card),
    );
}

pub fn behaviors(p: &mut Patches, drop_timeout: Option<Duration>) {
    p.behavior(sortable(CARD_DRAG, GRID, MOVE_CARD));
    p.behavior(sortable(TILE_DRAG, TILES, MOVE_TILE));
    p.behavior(widget_drag(drop_timeout));
    p.behavior(on_hover_child(WIDGET_HOVER, BOARD).on_move(|g| g.set_color(g.pressed(), HOVER)));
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
    p.behavior(on_key(PAGE_KEY, ROOT, ' ').on_release(|g| {
        let first = g.visible(PAGE[0]);
        show_page(&g.when(first), 1);
        show_page(&g.when(!first), 0);
        g.emit(FLIP, ());
    }));
    for i in 0..TABS.len() {
        p.behavior(on_click(TAB_CLICK[i], TABS[i]).on_release(move |g| {
            show_page(g, i);
            g.emit(TAB[i], ());
        }));
    }
    p.behavior(on_key(OVERLAY_KEY, ROOT, 'o').on_release(|g| {
        let show = !g.visible(OVERLAY);
        g.set_visible(OVERLAY, show);
        g.emit(SHOW_OVERLAY, (show,));
    }));
}
