//! Where the windows are on the surface, which is above which, and which gets the input.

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

/// Keeps the stacking order and the focus, and decides which window gets an input event.
/// Windows are known by their session, and all positions are on the surface. `contains` says
/// whether a position is in a window.
#[derive(Default)]
pub struct Router {
    order: Vec<u64>, // all windows, the topmost last
    pointer: (f32, f32),
    inside: bool, // the pointer is on the surface
    held: u32,    // buttons: bit 0 left, 1 right, 2 middle
    under: Option<u64>, // has the pointer
    grab: Option<u64>,  // where the first held button was pressed: keeps the pointer until all are up
    keys: Option<u64>,  // has the focus
}

impl Router {
    /// Who has to be told what.
    pub fn handle(&mut self, input: Input, contains: impl Fn(u64, f32, f32) -> bool) -> Vec<(u64, Input)> {
        let mut out = Vec::new();
        match input {
            Input::Move(x, y) => {
                (self.pointer, self.inside) = ((x, y), true);
                self.point(contains, &mut out);
            }
            Input::Leave => {
                self.inside = false;
                self.point(contains, &mut out);
            }
            Input::Button { button, down: true } => {
                if self.held == 0 {
                    self.grab = self.under;
                    self.focus(self.grab, &mut out);
                }
                self.held |= 1 << button;
                out.extend(self.grab.map(|w| (w, input)));
            }
            Input::Button { button, down: false } => {
                self.held &= !(1 << button);
                out.extend(self.grab.map(|w| (w, input)));
                if self.held == 0 {
                    self.grab = None;
                    self.point(contains, &mut out);
                }
            }
            Input::Key(_) => out.extend(self.keys.map(|w| (w, input))),
            Input::FocusLost => {
                // the buttons may come up without us hearing of it
                self.held = 0;
                out.extend(self.grab.take().map(|w| (w, input)));
                self.point(contains, &mut out);
            }
        }
        out
    }

    /// The windows have changed: tell them where the pointer is now.
    pub fn refresh(&mut self, contains: impl Fn(u64, f32, f32) -> bool) -> Vec<(u64, Input)> {
        let mut out = Vec::new();
        self.point(contains, &mut out);
        out
    }

    fn point(&mut self, contains: impl Fn(u64, f32, f32) -> bool, out: &mut Vec<(u64, Input)>) {
        let (x, y) = self.pointer;
        let topmost = || self.order.iter().rev().copied().find(|&w| contains(w, x, y));
        let target = self.grab.or_else(|| if self.inside { topmost() } else { None });
        if self.under != target {
            out.extend(self.under.map(|w| (w, Input::Leave)));
            self.under = target;
        }
        let input = if self.inside { Input::Move(x, y) } else { Input::Leave };
        out.extend(target.map(|w| (w, input)));
    }

    /// Raise a window and give it the focus, or take the focus away from all.
    fn focus(&mut self, window: Option<u64>, out: &mut Vec<(u64, Input)>) {
        if let Some(window) = window {
            self.order.retain(|&w| w != window);
            self.order.push(window);
        }
        if self.keys != window {
            out.extend(self.keys.map(|w| (w, Input::FocusLost)));
            self.keys = window;
        }
    }

    /// A new window is above all others, but only gets the focus if none has it.
    pub fn opened(&mut self, window: u64) {
        self.order.push(window);
        self.keys.get_or_insert(window);
    }

    /// If it had the focus, the topmost of the others gets it.
    pub fn closed(&mut self, window: u64) {
        self.order.retain(|&w| w != window);
        let is = |w: &mut u64| *w == window;
        self.under.take_if(is);
        self.grab.take_if(is);
        if self.keys.take_if(is).is_some() {
            self.keys = self.order.last().copied();
        }
    }

    /// All windows in the order they are drawn in, the topmost last.
    pub fn order(&self) -> &[u64] {
        &self.order
    }

    /// The window in use, which has the focus: updating it comes before all others.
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
        let contains = |w: u64, x: f32, _: f32| if w == 1 { x < 100.0 } else { (100.0..200.0).contains(&x) };
        let mut router = Router::default();
        assert!(router.handle(Input::Key('a'), contains).is_empty());
        router.opened(1);
        router.opened(2);
        let mut send = |input| {
            let sent = router.handle(input, contains).into_iter().map(|(w, i)| match i {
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

        assert_eq!(send(Input::Key('a')).0, [(1, "key")]);
        assert_eq!(send(Input::Move(10.0, 0.0)), (vec![(1, "move")], Some(0)));
        assert_eq!(send(Input::Move(110.0, 0.0)), (vec![(1, "leave"), (2, "move")], None));
        send(Input::Move(10.0, 0.0));
        assert_eq!(send(button(0, true)), (vec![(1, "down")], Some(1)));
        assert_eq!(send(Input::Move(110.0, 0.0)), (vec![(1, "move")], Some(1)));
        send(button(1, true));
        assert_eq!(send(button(0, false)), (vec![(1, "up")], Some(2)));
        assert_eq!(send(button(1, false)), (vec![(1, "up"), (1, "leave"), (2, "move")], None));
        assert_eq!(send(Input::Key('a')).0, [(1, "key")]);

        // a press beside the windows takes the focus away
        send(Input::Move(210.0, 0.0));
        assert_eq!(send(button(0, true)).0, [(1, "lost")]);
        assert!(send(button(0, false)).0.is_empty());
        assert!(send(Input::Key('a')).0.is_empty());

        send(Input::Move(110.0, 0.0));
        assert_eq!(send(button(0, true)).0, [(2, "down")]);
        assert_eq!(send(Input::FocusLost).0, [(2, "lost"), (2, "move")]);
        assert_eq!(send(button(0, false)).0, [(2, "move")]);
        assert_eq!(send(Input::Key('a')).0, [(2, "key")]);

        // the press that changes the focus also reaches the window
        send(Input::Move(10.0, 0.0));
        assert_eq!(send(button(0, true)).0, [(2, "lost"), (1, "down")]);
    }

    #[test]
    fn a_press_raises_the_topmost_window_under_it() {
        // 1 from 50 to 150, 2 from 100 to 200, 3 from 150 to 250
        let contains = |w: u64, x: f32, _: f32| (0.0..100.0).contains(&(x - 50.0 * w as f32));
        let click = |router: &mut Router, x| {
            router.handle(Input::Move(x, 0.0), contains);
            router.handle(Input::Button { button: 0, down: true }, contains);
            router.handle(Input::Button { button: 0, down: false }, contains);
            (router.order().to_vec(), router.active())
        };
        let mut router = Router::default();
        (1..=3).for_each(|w| router.opened(w));
        assert_eq!((router.order(), router.active()), (&[1, 2, 3][..], Some(1)));

        assert_eq!(click(&mut router, 120.0), (vec![1, 3, 2], Some(2)));
        assert_eq!(click(&mut router, 60.0), (vec![3, 2, 1], Some(1)));
        assert_eq!(click(&mut router, 120.0), (vec![3, 2, 1], Some(1)));

        // the next one below takes over, and has the pointer without it moving
        router.closed(1);
        assert_eq!((router.order(), router.active()), (&[3, 2][..], Some(2)));
        assert!(matches!(router.refresh(contains)[..], [(2, Input::Move(..))]));
        assert!(router.pointer_in(2).is_some());

        // without a focus, closing a window gives it to none, and opening one to that
        assert_eq!(click(&mut router, 0.0), (vec![3, 2], None));
        router.closed(3);
        assert_eq!(router.active(), None);
        router.opened(4);
        assert_eq!((router.order(), router.active()), (&[2, 4][..], Some(4)));
    }
}
