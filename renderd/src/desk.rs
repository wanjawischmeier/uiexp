//! Where the windows are on the surface, and which of them gets the input.

use crate::input::Input;
use crate::layout::LRect;

/// The places of `n` windows on a surface of this size, in logical px. Their edges are on
/// physical pixels, or text blurs. The last row may have fewer windows, which share its width.
pub fn tiles(n: usize, size: (f32, f32), scale: f32) -> impl Iterator<Item = LRect> {
    let columns = (1..).find(|c| c * c >= n).unwrap_or(1);
    let rows = n.div_ceil(columns);
    let edge = move |i: usize, of: usize, length: f32| (length * scale * i as f32 / of as f32).round() / scale;
    (0..n).map(move |i| {
        let (column, row) = (i % columns, i / columns);
        let in_row = columns.min(n - row * columns);
        let (x, y) = (edge(column, in_row, size.0), edge(row, rows, size.1));
        LRect { x, y, w: edge(column + 1, in_row, size.0) - x, h: edge(row + 1, rows, size.1) - y }
    })
}

/// Lets `n` windows take turns: `step` is called once for each, starting with `first`, until
/// the costs it returns add up to `limit`, and with false for the rest. It returns None if there
/// is nothing to do. The result is the first one that had to wait, if any, and how many had to.
pub fn take_turns(
    first: usize,
    n: usize,
    limit: usize,
    mut step: impl FnMut(usize, bool) -> Option<usize>,
) -> (Option<usize>, u32) {
    let (mut cost, mut next, mut waited) = (0, None, 0);
    for i in (first..n).chain(0..first.min(n)) {
        let may = cost < limit;
        let Some(c) = step(i, may) else { continue };
        if may {
            cost += c;
        } else {
            next.get_or_insert(i);
            waited += 1;
        }
    }
    (next, waited)
}

/// Decides which window gets an input event. Windows are known by their session, and all
/// positions are on the surface.
#[derive(Default)]
pub struct Router {
    pointer: (f32, f32),
    inside: bool, // the pointer is on the surface
    held: u32,    // buttons: bit 0 left, 1 right, 2 middle
    under: Option<u64>, // has the pointer
    grab: Option<u64>,  // where the first held button was pressed: keeps the pointer until all are up
    keys: Option<u64>,  // was clicked last
}

impl Router {
    /// Who has to be told what. `at` finds the window at a position.
    pub fn handle(&mut self, input: Input, at: impl Fn(f32, f32) -> Option<u64>) -> Vec<(u64, Input)> {
        let mut out = Vec::new();
        match input {
            Input::Move(x, y) => {
                (self.pointer, self.inside) = ((x, y), true);
                self.point(at, &mut out);
            }
            Input::Leave => {
                self.inside = false;
                self.point(at, &mut out);
            }
            Input::Button { button, down: true } => {
                if self.held == 0 {
                    self.grab = self.under;
                    self.keys = self.grab.or(self.keys);
                }
                self.held |= 1 << button;
                out.extend(self.grab.map(|w| (w, input)));
            }
            Input::Button { button, down: false } => {
                self.held &= !(1 << button);
                out.extend(self.grab.map(|w| (w, input)));
                if self.held == 0 {
                    self.grab = None;
                    self.point(at, &mut out);
                }
            }
            Input::Key(_) => out.extend(self.keys.map(|w| (w, input))),
            Input::FocusLost => {
                // the buttons may come up without us hearing of it
                self.held = 0;
                out.extend(self.grab.take().map(|w| (w, input)));
                self.point(at, &mut out);
            }
        }
        out
    }

    /// The windows have changed: tell them where the pointer is now.
    pub fn refresh(&mut self, at: impl Fn(f32, f32) -> Option<u64>) -> Vec<(u64, Input)> {
        let mut out = Vec::new();
        self.point(at, &mut out);
        out
    }

    fn point(&mut self, at: impl Fn(f32, f32) -> Option<u64>, out: &mut Vec<(u64, Input)>) {
        let (x, y) = self.pointer;
        let target = self.grab.or_else(|| if self.inside { at(x, y) } else { None });
        if self.under != target {
            out.extend(self.under.map(|w| (w, Input::Leave)));
            self.under = target;
        }
        let input = if self.inside { Input::Move(x, y) } else { Input::Leave };
        out.extend(target.map(|w| (w, input)));
    }

    /// Without a window that was clicked, a new one gets the keys.
    pub fn opened(&mut self, window: u64) {
        self.keys.get_or_insert(window);
    }

    /// `newest` is the newest of the windows that are left.
    pub fn closed(&mut self, window: u64, newest: Option<u64>) {
        let is = |w: &mut u64| *w == window;
        self.under.take_if(is);
        self.grab.take_if(is);
        if self.keys.take_if(is).is_some() {
            self.keys = newest;
        }
    }

    /// The window in use: what it shows comes before all others.
    pub fn active(&self) -> Option<u64> {
        self.keys
    }

    /// The pointer and the held buttons, if this window has them.
    pub fn pointer_in(&self, window: u64) -> Option<((f32, f32), u32)> {
        (self.under == Some(window)).then_some((self.pointer, self.held))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_cover_the_surface_on_physical_pixels() {
        let size = (801.0 / 1.5, 600.0 / 1.5);
        for n in 1..12 {
            let tiles: Vec<_> = tiles(n, size, 1.5).collect();
            assert_eq!(tiles.len(), n);
            let area: f32 = tiles.iter().map(|t| t.w * t.h).sum();
            assert!((area - size.0 * size.1).abs() < 1.0);
            for edge in tiles.iter().flat_map(|t| [t.x, t.y, t.x + t.w, t.y + t.h]) {
                assert!((edge * 1.5 - (edge * 1.5).round()).abs() < 1e-3);
            }
        }
        let three: Vec<_> = tiles(3, (100.0, 50.0), 1.0).collect();
        assert_eq!(three[1], LRect { x: 50.0, y: 0.0, w: 50.0, h: 25.0 });
        assert_eq!(three[2], LRect { x: 0.0, y: 25.0, w: 100.0, h: 25.0 });
        assert_eq!(tiles(0, size, 1.0).count(), 0);
    }

    #[test]
    fn windows_take_turns_within_the_limit() {
        // three of four have something to do, and two fit into a frame
        let costs = [Some(5), None, Some(5), Some(5)];
        let mut served = Vec::new();
        let mut frame = |first| {
            take_turns(first, 4, 8, |i, may| {
                if may && costs[i].is_some() {
                    served.push(i);
                }
                costs[i]
            })
        };
        assert_eq!(frame(0), (Some(3), 1));
        assert_eq!(frame(3), (Some(2), 1));
        assert_eq!(served, [0, 2, 3, 0]);
        assert_eq!(take_turns(0, 2, 10, |_, _| Some(5)), (None, 0));
        assert_eq!(take_turns(1, 0, 10, |_, _| Some(5)), (None, 0));
    }

    #[test]
    fn a_press_keeps_the_pointer_in_its_window_and_takes_the_keys() {
        // window 1 on the left, 2 on the right, nothing from 200 on
        let at = |x: f32, _: f32| if x < 100.0 { Some(1) } else if x < 200.0 { Some(2) } else { None };
        let mut router = Router::default();
        let mut send = |input| {
            let sent = router.handle(input, at).into_iter().map(|(w, i)| match i {
                Input::Move(..) => (w, "move"),
                Input::Leave => (w, "leave"),
                Input::Button { down: true, .. } => (w, "down"),
                Input::Button { .. } => (w, "up"),
                Input::Key(_) => (w, "key"),
                Input::FocusLost => (w, "lost"),
            });
            (sent.collect::<Vec<_>>(), router.pointer_in(1).map(|p| p.1))
        };
        let button = |button, down| Input::Button { button, down };

        assert_eq!(send(Input::Key('a')), (vec![], None));
        assert_eq!(send(Input::Move(10.0, 0.0)), (vec![(1, "move")], Some(0)));
        assert_eq!(send(Input::Move(110.0, 0.0)), (vec![(1, "leave"), (2, "move")], None));
        send(Input::Move(10.0, 0.0));
        assert_eq!(send(button(0, true)), (vec![(1, "down")], Some(1)));
        assert_eq!(send(Input::Move(110.0, 0.0)), (vec![(1, "move")], Some(1)));
        send(button(1, true));
        assert_eq!(send(button(0, false)), (vec![(1, "up")], Some(2)));
        assert_eq!(send(button(1, false)), (vec![(1, "up"), (1, "leave"), (2, "move")], None));
        assert_eq!(send(Input::Key('a')).0, [(1, "key")]);

        // a press beside the windows changes nothing
        send(Input::Move(210.0, 0.0));
        assert!(send(button(0, true)).0.is_empty());
        send(button(0, false));
        assert_eq!(send(Input::Key('a')).0, [(1, "key")]);

        send(Input::Move(110.0, 0.0));
        send(button(0, true));
        assert_eq!(send(Input::FocusLost).0, [(2, "lost"), (2, "move")]);
        assert_eq!(send(button(0, false)).0, [(2, "move")]);
        assert_eq!(send(Input::Key('a')).0, [(2, "key")]);

        router.closed(2, Some(1));
        assert_eq!(router.refresh(|_, _| Some(1)).len(), 1);
        assert!(router.pointer_in(1).is_some());
    }
}
