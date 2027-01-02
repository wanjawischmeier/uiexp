//! Leaves out what can't be seen: windows and draws that are completely covered by opaque boxes
//! above them. When in doubt, something counts as visible: rounded, bordered and translucent
//! boxes cover nothing, and a draw has to be covered by a single box.

use crate::gfx::{Draw, Entry};
use crate::layout::Clip;
use std::ops::Range;

/// The largest opaque boxes that are kept. Everything is compared with each of them.
const MAX_COVERS: usize = 32;

/// A window of which more parts than this are uncovered counts as visible.
const MAX_PARTS: usize = 16;

/// Logical px. Thinner than this is a rounding error: edges that matter are on physical pixels.
const THIN: f32 = 0.01;

/// Where a draw is in its window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Extent {
    pub bounds: Clip, // it changes nothing outside of this
    pub cover: Clip,  // and is opaque in here
    pub area: f32,    // of its instances, px²
}

impl Extent {
    /// Also include the draw that comes next.
    pub fn join(&mut self, next: &Extent) {
        let (a, b) = (self.bounds, next.bounds);
        self.bounds = [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])];
        if size(next.cover) > size(self.cover) {
            self.cover = next.cover;
        }
        self.area += next.area;
    }
}

pub fn size(c: Clip) -> f32 {
    (c[2] - c[0]) * (c[3] - c[1])
}

/// What is in both.
pub fn common(a: Clip, b: Clip) -> Clip {
    let (x, y) = (a[0].max(b[0]), a[1].max(b[1]));
    [x, y, a[2].min(b[2]).max(x), a[3].min(b[3]).max(y)]
}

fn thin(c: Clip) -> bool {
    c[2] - c[0] < THIN || c[3] - c[1] < THIN
}

fn within(inner: Clip, outer: Clip) -> bool {
    inner[0] > outer[0] - THIN && inner[1] > outer[1] - THIN && inner[2] < outer[2] + THIN && inner[3] < outer[3] + THIN
}

/// Add to `rest` what is left of `part` without `cover`.
fn subtract(part: Clip, cover: Clip, rest: &mut Vec<Clip>) {
    let both = common(part, cover);
    if thin(both) {
        rest.push(part);
        return;
    }
    let around = [
        [part[0], part[1], part[2], both[1]],
        [part[0], both[3], part[2], part[3]],
        [part[0], both[1], both[0], both[3]],
        [both[2], both[1], part[2], both[3]],
    ];
    rest.extend(around.into_iter().filter(|&c| !thin(c)));
}

/// A part of a window that has its own position table: the first entry of that, and its draws.
pub type Part<'a> = (&'a Entry, &'a [(Draw, Extent)]);

/// What to draw of all windows. Rebuilt in every frame.
#[derive(Default)]
pub struct Visible {
    covers: Vec<Clip>, // on the surface, above what comes next
    parts: Vec<Clip>,  // scratch
    rest: Vec<Clip>,   // scratch
    draws: Vec<Draw>,
    lists: Vec<(usize, usize, Range<usize>)>, // the topmost first: window, part of it, its draws
    area: f32,
}

impl Visible {
    pub fn clear(&mut self) {
        self.covers.clear();
        self.draws.clear();
        self.lists.clear();
        self.area = 0.0;
    }

    /// Add the window below those that were added before. It fills `place`. Each of its parts has
    /// a place of its own in there, and no two overlap. Returns whether any of the window can be
    /// seen, no matter what it draws.
    pub fn add(&mut self, window: usize, place: Clip, parts: &[Part], surface: (f32, f32)) -> bool {
        let surface = [0.0, 0.0, surface.0, surface.1];
        if self.hides(common(place, surface)) {
            return false;
        }
        for (part, &(entry, draws)) in parts.iter().enumerate() {
            self.add_part((window, part), entry, draws, surface);
        }
        true
    }

    fn add_part(&mut self, (window, part): (usize, usize), entry: &Entry, draws: &[(Draw, Extent)], surface: Clip) {
        let place = common(entry.clip, surface);
        let [x, y] = entry.offset;
        let on_surface = |c: Clip| common([c[0] + x, c[1] + y, c[2] + x, c[3] + y], place);
        let first = self.draws.len();
        for (draw, extent) in draws.iter().rev() {
            let bounds = on_surface(extent.bounds);
            if thin(bounds) || self.covers.iter().any(|&c| within(bounds, c)) {
                continue;
            }
            self.draws.push(*draw);
            self.area += extent.area;
            self.cover(on_surface(extent.cover));
        }
        self.draws[first..].reverse();
        self.lists.push((window, part, first..self.draws.len()));
    }

    /// The parts of visible windows in paint order, each with its window and what to draw of it.
    pub fn lists(&self) -> impl Iterator<Item = (usize, usize, &[Draw])> {
        self.lists.iter().rev().map(|(window, part, draws)| (*window, *part, &self.draws[draws.clone()]))
    }

    /// How much the draws cover, px².
    pub fn area(&self) -> f32 {
        self.area
    }

    fn cover(&mut self, new: Clip) {
        if thin(new) || self.covers.iter().any(|&c| within(new, c)) {
            return;
        }
        self.covers.retain(|&c| !within(c, new));
        if self.covers.len() < MAX_COVERS {
            self.covers.push(new);
        } else if let Some(least) = self.covers.iter_mut().min_by(|a, b| size(**a).total_cmp(&size(**b))) {
            if size(*least) < size(new) {
                *least = new;
            }
        }
    }

    /// Whether the covers together leave nothing of `place`.
    fn hides(&mut self, place: Clip) -> bool {
        self.parts.clear();
        if !thin(place) {
            self.parts.push(place);
        }
        for &cover in &self.covers {
            if self.parts.is_empty() || self.parts.len() > MAX_PARTS {
                break;
            }
            self.rest.clear();
            for &part in &self.parts {
                subtract(part, cover, &mut self.rest);
            }
            std::mem::swap(&mut self.parts, &mut self.rest);
        }
        self.parts.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SURFACE: (f32, f32) = (100.0, 100.0);
    const NOTHING: Clip = [0.0; 4];

    /// A window at x, y whose first draw fills it, with a small one on top.
    fn add(all: &mut Visible, window: usize, [x, y, w, h]: [f32; 4], opaque: bool) -> bool {
        let fill = [0.0, 0.0, w, h];
        let back = Extent { bounds: fill, cover: if opaque { fill } else { NOTHING }, area: w * h };
        let front = Extent { bounds: [0.0, 0.0, 10.0, 10.0], cover: NOTHING, area: 100.0 };
        let draw = |start| Draw { page: 0, start, end: start + 1 };
        let entry = Entry::new([x, y], [x, y, x + w, y + h]);
        let draws = [(draw(0), back), (draw(5), front)];
        all.add(window, entry.clip, &[(&entry, &draws[..])], SURFACE)
    }

    fn shown(all: &Visible) -> Vec<(usize, Vec<u32>)> {
        all.lists().map(|(w, _, draws)| (w, draws.iter().map(|d| d.start).collect())).collect()
    }

    #[test]
    fn covered_windows_and_draws_are_left_out() {
        let mut all = Visible::default();
        assert!(add(&mut all, 0, [0.0, 0.0, 50.0, 50.0], true));
        assert!(!add(&mut all, 1, [10.0, 10.0, 40.0, 40.0], true));
        // this one sticks out, but not with what is in its corner
        assert!(add(&mut all, 2, [20.0, 20.0, 50.0, 50.0], true));
        assert_eq!(shown(&all), [(2, vec![0]), (0, vec![0, 5])]);
        assert_eq!(all.area(), 2500.0 + 100.0 + 2500.0);

        all.clear();
        assert!(add(&mut all, 1, [10.0, 10.0, 40.0, 40.0], true));
        assert!(!add(&mut all, 2, [200.0, 0.0, 40.0, 40.0], true)); // not on the surface
    }

    #[test]
    fn translucent_windows_cover_nothing() {
        let mut all = Visible::default();
        assert!(add(&mut all, 0, [0.0, 0.0, 50.0, 50.0], false));
        assert!(add(&mut all, 1, [0.0, 0.0, 50.0, 50.0], false));
        assert_eq!(shown(&all), [(1, vec![0, 5]), (0, vec![0, 5])]);
    }

    #[test]
    fn several_windows_can_cover_one_together() {
        let mut all = Visible::default();
        add(&mut all, 0, [0.0, 0.0, 50.0, 60.0], true);
        add(&mut all, 1, [40.0, 0.0, 60.0, 50.0], true);
        assert!(add(&mut all, 2, [10.0, 10.0, 80.0, 50.0], true)); // all but the lower right
        all.clear();
        add(&mut all, 0, [0.0, 0.0, 50.0, 60.0], true);
        add(&mut all, 1, [40.0, 0.0, 60.0, 50.0], true);
        assert!(!add(&mut all, 2, [10.0, 10.0, 80.0, 40.0], true));
    }

    #[test]
    fn the_largest_covers_are_kept() {
        let mut all = Visible::default();
        for i in 0..MAX_COVERS {
            all.cover([i as f32, i as f32, i as f32 + 2.0, i as f32 + 1.5]);
        }
        all.cover([50.0, 50.0, 90.0, 90.0]);
        assert_eq!(all.covers.len(), MAX_COVERS);
        assert!(all.hides([60.0, 60.0, 70.0, 70.0]));
        all.cover([0.0, 0.0, 100.0, 100.0]);
        assert_eq!(all.covers, [[0.0, 0.0, 100.0, 100.0]]);
    }
}
