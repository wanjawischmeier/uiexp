//! `--stress`: one page that fills the caps with small boxes, text and regions. `o` toggles a
//! pile of translucent boxes, each nearly as large as the window.

use crate::{view::*, Demo};
use sdk::{
    on_hover_child, on_key, Event, Len, NodeSpec, Patches, MAX_NODES, MAX_REGIONS, MAX_TEXTS, MAX_TEXT_BYTES, NO_NODE,
};

const ROWS: u32 = 8; // of regions
const REGIONS: u32 = MAX_REGIONS as u32;
const TEXTS: u32 = MAX_TEXTS as u32 / REGIONS; // per region
const LAYERS: u32 = 64; // in the pile

// node ids
const PAGE: u32 = ROOT + 1;
const PILE: u32 = PAGE + 1; // scaffold stack; its layers follow
const FIRST_ROW: u32 = PILE + LAYERS + 1;
const FIRST_REGION: u32 = FIRST_ROW + ROWS;
const FIRST_TEXT: u32 = FIRST_REGION + REGIONS;
const FIRST_BOX: u32 = FIRST_TEXT + REGIONS * TEXTS;
const BOXES: u32 = MAX_NODES as u32 + ROOT - FIRST_BOX; // whatever is left

// behaviour ids; the rows' hovers follow
const PILE_KEY: u32 = 1;
const FIRST_HOVER: u32 = 2;

const SHOW_PILE: u32 = 1; // event tag: whether it is shown now

const FILLER: &str = "the quick brown fox jumps over the lazy dog while five boxing wizards pack my box \
                      with a few dozen liquor jugs and then some more";

const _: () = assert!(REGIONS % ROWS == 0 && TEXTS > 0 && FILLER.len() >= MAX_TEXT_BYTES);

fn pile(shown: bool) -> NodeSpec {
    NodeSpec::new(PILE, ROOT).stack().visible(shown)
}

fn text(n: u32, tick: u64) -> NodeSpec {
    let mut words = format!("{n}.{tick} {FILLER}");
    words.truncate(MAX_TEXT_BYTES); // all ASCII
    NodeSpec::text(FIRST_TEXT + n, FIRST_REGION + n / TEXTS, &words, 9.0)
        .text_color(TEXT)
        .wrap_text()
        .width(Len::percent(1.0))
}

pub struct Stress;

impl Demo for Stress {
    fn build(&mut self, p: &mut Patches) {
        p.insert(NodeSpec::new(ROOT, NO_NODE).stack().color(BACKGROUND));
        p.insert(NodeSpec::new(PAGE, ROOT).scaffold_column().gap(4.0).padding(4.0));
        for row in 0..ROWS {
            p.insert(NodeSpec::new(FIRST_ROW + row, PAGE).scaffold_row().gap(4.0));
        }
        for n in 0..REGIONS {
            let row = FIRST_ROW + n / (REGIONS / ROWS);
            p.insert(NodeSpec::new(FIRST_REGION + n, row).row().wrap().gap(2.0).padding(3.0).radius(4.0).color(PANEL));
        }
        // spread evenly, the boxes before the text
        for n in 0..BOXES {
            p.insert(
                NodeSpec::new(FIRST_BOX + n, FIRST_REGION + n % REGIONS)
                    .size(Len::px(9.0), Len::px(9.0))
                    .shrink(0.0)
                    .radius(2.0)
                    .border(1.0, WALL_COLOR)
                    .color(COLORS[n as usize % COLORS.len()]),
            );
        }
        for n in 0..REGIONS * TEXTS {
            p.insert(text(n, 0));
        }
        p.insert(pile(false));
        for n in 0..LAYERS {
            // every layer shows a little of the one below, so that missing ones are noticed
            let [r, g, b, _] = COLORS[n as usize % COLORS.len()];
            p.insert(NodeSpec::new(PILE + 1 + n, PILE).stack().inset(2.0 * n as f32).color([r, g, b, 0.1]));
        }
        for row in 0..ROWS {
            p.behavior(on_hover_child(FIRST_HOVER + row, FIRST_ROW + row).on_move(|g| g.set_color(g.pressed(), HOVER)));
        }
        p.behavior(on_key(PILE_KEY, ROOT, 'o').on_release(|g| {
            let show = !g.visible(PILE);
            g.set_visible(PILE, show);
            g.emit(SHOW_PILE, (show,));
        }));
    }

    fn event(&mut self, event: &Event, p: &mut Patches) {
        if let Some((SHOW_PILE, args)) = event.emit {
            p.update(pile(args[0].bool()));
        }
    }

    /// New text everywhere, so every region needs a new layout.
    fn step(&mut self, tick: u64, p: &mut Patches) {
        for n in 0..REGIONS * TEXTS {
            p.update(text(n, tick));
        }
    }
}
