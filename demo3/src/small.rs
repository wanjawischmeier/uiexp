//! `--small`: a window with little in it, to see what many of them cost. The count changes with
//! every tick, and the button under the pointer lights up.

use crate::{view::*, Demo};
use sdk::{on_hover, Event, NodeSpec, Patches, NO_NODE};

const PAGE: u32 = ROOT + 1;
const NAME: u32 = PAGE + 1;
const COUNT: u32 = NAME + 1;
const BUTTON: u32 = COUNT + 1; // its label is the next id

fn count(tick: u64) -> NodeSpec {
    NodeSpec::text(COUNT, PAGE, &format!("tick {tick}"), 13.0).text_color(TEXT)
}

pub struct Small;

impl Demo for Small {
    fn build(&mut self, p: &mut Patches) {
        p.insert(NodeSpec::new(ROOT, NO_NODE).stack().color(BACKGROUND))
            .insert(NodeSpec::new(PAGE, ROOT).inset(2.0).column().gap(4.0).padding(6.0).color(PANEL))
            .insert(NodeSpec::text(NAME, PAGE, "small", 13.0).text_color(TEXT))
            .insert(count(0))
            .insert(NodeSpec::new(BUTTON, PAGE).padding(4.0).radius(4.0).color(WALL_COLOR))
            .insert(NodeSpec::text(BUTTON + 1, BUTTON, "button", 13.0).text_color(TEXT))
            .behavior(on_hover(1, BUTTON).on_move(|g| g.set_color(BUTTON, HIGHLIGHT)));
    }

    fn event(&mut self, _event: &Event, _p: &mut Patches) {}

    fn step(&mut self, tick: u64, p: &mut Patches) {
        p.update(count(tick));
    }
}
