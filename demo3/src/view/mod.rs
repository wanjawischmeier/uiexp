//! Exercises every patch type on a timer until real interactions exist.

use sdk::{AlignItems, Len, NodeSpec, Patches, NO_NODE};

const ROOT: u32 = 1;
const HEADER: u32 = 2;
const TITLE: u32 = 3;
const TICK: u32 = 4;
const GRID: u32 = 5;

const MIN_CARDS: usize = 6;
const MAX_CARDS: usize = 12;

const TEXT: [f32; 4] = [0.92, 0.94, 1.0, 1.0];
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

fn tick_label(tick: u64) -> NodeSpec {
    NodeSpec::text(TICK, HEADER, &format!("tick {tick}"), 14.0).text_color(TEXT)
}

pub struct View {
    cards: Vec<u32>, // card numbers in display order
    next: u32,
    lit: Option<u32>,
}

impl View {
    pub fn new() -> View {
        View { cards: Vec::new(), next: 0, lit: None }
    }

    pub fn build(&mut self, p: &mut Patches) {
        p.insert(NodeSpec::new(ROOT, NO_NODE).column().color([0.08, 0.09, 0.13, 1.0]))
            .insert(
                NodeSpec::new(HEADER, ROOT)
                    .height(Len::px(48.0))
                    .shrink(0.0)
                    .padding(12.0)
                    .gap(16.0)
                    .align_items(AlignItems::Center)
                    .color([0.18, 0.2, 0.29, 1.0]),
            )
            .insert(NodeSpec::text(TITLE, HEADER, "renderd demo3", 18.0).text_color(TEXT))
            .insert(tick_label(0))
            .insert(NodeSpec::new(GRID, ROOT).grow(1.0).basis(Len::px(0.0)).row().wrap().gap(10.0).padding(12.0));
        for _ in 0..8 {
            self.add(p);
        }
    }

    pub fn step(&mut self, tick: u64, p: &mut Patches) {
        p.update(tick_label(tick));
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
                if let Some(old) = self.lit.filter(|n| self.cards.contains(n)) {
                    p.update(card(old));
                }
                let n = self.cards[0];
                p.update(card(n).color(HIGHLIGHT));
                self.lit = Some(n);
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
