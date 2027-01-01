//! The dashboard's own layout, which renderd knows nothing about: items on a grid of `COLS`
//! columns float up as far as they can.

pub const COLS: u32 = 6;
const ROW: f32 = 64.0; // height of a grid row, logical px
const GAP: f32 = 8.0;

/// A widget, in grid cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Item {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

fn overlap(a: &Item, b: &Item) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

/// `items`, with the one in `moving` put at that column and row, then all floated up.
pub fn compact(items: &[Item], moving: Option<(usize, u32, u32)>) -> Vec<Item> {
    let mut out = items.to_vec();
    if let Some((i, x, y)) = moving {
        if let Some(item) = out.get_mut(i) {
            (item.x, item.y) = (x.min(COLS - item.w), y);
        }
    }
    // The others are ordered by their middle (doubled, to stay whole). The moved one counts
    // with the edge that leads: its bottom on the way down, else its top. It wins ties.
    let moved = moving.and_then(|(i, _, y)| {
        let from = items.get(i)?;
        Some((i, 2 * if y > from.y { y + from.h } else { y }))
    });
    let mut order: Vec<usize> = (0..out.len()).collect();
    order.sort_by_key(|&i| match moved {
        Some((m, edge)) if m == i => (edge, false, out[i].x),
        _ => (2 * out[i].y + out[i].h, true, out[i].x),
    });
    for n in 0..order.len() {
        let mut item = out[order[n]];
        item.y = 0;
        while let Some(hit) = order[..n].iter().map(|&i| out[i]).find(|placed| overlap(placed, &item)) {
            item.y = hit.y + hit.h;
        }
        out[order[n]] = item;
    }
    out
}

fn cell_width(width: f32) -> f32 {
    ((width - GAP) / COLS as f32 - GAP).max(1.0)
}

/// The rect of an item in a container `width` px wide.
pub fn rect(item: Item, width: f32) -> [f32; 4] {
    let cell = cell_width(width);
    let span = |cells: u32, size: f32| cells as f32 * (size + GAP) - GAP;
    [
        GAP + item.x as f32 * (cell + GAP),
        GAP + item.y as f32 * (ROW + GAP),
        span(item.w, cell),
        span(item.h, ROW),
    ]
}

/// The column and row whose corner is closest to `at`.
pub fn cell_at(at: [f32; 2], width: f32) -> (u32, u32) {
    let nearest = |px: f32, size: f32| ((px - GAP) / (size + GAP)).round().max(0.0) as u32;
    (nearest(at[0], cell_width(width)), nearest(at[1], ROW))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(x: u32, y: u32, w: u32, h: u32) -> Item {
        Item { x, y, w, h }
    }

    #[test]
    fn items_float_up_and_make_room_for_the_moved_one() {
        let items = [item(0, 0, 2, 2), item(0, 2, 2, 2), item(2, 0, 2, 1)];
        assert_eq!(compact(&items, None), items);
        // a little way down, nothing changes; further, the two swap
        assert_eq!(compact(&items, Some((0, 0, 1))), items);
        assert_eq!(compact(&items, Some((0, 0, 2)))[..2], [item(0, 2, 2, 2), item(0, 0, 2, 2)]);
        // sideways onto a shorter one, which goes below; the gap closes
        let out = compact(&items, Some((0, 2, 0)));
        assert_eq!(out, [item(2, 0, 2, 2), item(0, 0, 2, 2), item(2, 2, 2, 1)]);
        assert_eq!(compact(&items, Some((0, 9, 0)))[0].x, COLS - 2);
    }

    #[test]
    fn cells_and_rects_agree() {
        for at in [item(0, 0, 1, 1), item(3, 2, 2, 2)] {
            let [x, y, ..] = rect(at, 700.0);
            assert_eq!(cell_at([x + 3.0, y - 3.0], 700.0), (at.x, at.y));
        }
    }
}
