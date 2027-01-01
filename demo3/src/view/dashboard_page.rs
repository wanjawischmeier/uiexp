//! The second page: widgets whose rects the app computes itself.

use super::*;
use sdk::{NodeSpec, Patches};

/// Each widget uses two ids, the box and then its label. Card ids stay far below these.
const FIRST: u32 = 10_000;

pub fn widget_id(n: usize) -> u32 {
    FIRST + 2 * n as u32
}

pub fn widget_of(id: u32) -> Option<usize> {
    let n = id.checked_sub(FIRST)?;
    (n % 2 == 0).then_some(n as usize / 2)
}

pub fn board(shown: bool) -> NodeSpec {
    NodeSpec::new(BOARD, MAIN).app_placed().ease().color(BACKGROUND).visible(shown)
}

pub fn build(p: &mut Patches, rects: &[[f32; 4]], shown: bool) {
    p.insert(board(shown));
    for (n, &[x, y, w, h]) in rects.iter().enumerate() {
        let id = widget_id(n);
        p.insert(
            NodeSpec::new(id, BOARD)
                .place(x, y, w, h)
                .column()
                .padding(10.0)
                .radius(10.0)
                .color(COLORS[n % COLORS.len()]),
        );
        p.insert(NodeSpec::text(id + 1, id, &format!("widget {n}"), 14.0).text_color(TEXT));
    }
}
