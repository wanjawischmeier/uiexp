//! Where the windows are on the surface, which is above which, and which gets the input.

use crate::input::Input;
use crate::layout::LRect;

/// How far apart new windows are.
const STEP: f32 = 32.0;

/// At least this much of a window stays on the surface, so that it can be moved back.
const REACH: f32 = 48.0;

/// Where the `i`th window opens on a surface of this size: a bit further down and to the right
/// than the one before.
pub fn cascade(i: usize, size: (f32, f32)) -> LRect {
    let (w, h) = (size.0 * 2.0 / 3.0, size.1 * 2.0 / 3.0);
    let along = |room: f32| i as f32 * STEP % room.max(1.0);
    LRect { x: along(size.0 - w), y: along(size.1 - h), w, h }
}

/// The closest place on physical pixels, or text blurs, and within reach. Moving a window never
/// changes its size.
pub fn keep(r: LRect, size: (f32, f32), scale: f32) -> LRect {
    let snap = |v: f32| (v * scale).round() / scale;
    let x = r.x.min(size.0 - REACH).max(REACH - r.w);
    let y = r.y.min(size.1 - REACH).max(0.0);
    LRect { x: snap(x), y: snap(y), w: snap(r.w), h: snap(r.h) }
}

fn contains(r: LRect, x: f32, y: f32) -> bool {
    x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
}

/// Lets `n` windows take turns: `step` is called once for each, starting with `first`, until
/// the costs it returns have used up `left`, and with false for the rest. It returns None if there
/// is nothing to do. The result is the first one that had to wait, if any, and how many had to.
pub fn take_turns(
    first: usize,
    n: usize,
    left: &mut usize,
    mut step: impl FnMut(usize, bool) -> Option<usize>,
) -> (Option<usize>, u32) {
    let (mut next, mut waited) = (None, 0);
    for i in (first..n).chain(0..first.min(n)) {
        let may = *left > 0;
        let Some(c) = step(i, may) else { continue };
        if may {
            *left = left.saturating_sub(c);
        } else {
            next.get_or_insert(i);
            waited += 1;
        }
    }
    (next, waited)
}

/// Keeps the stacking order and the focus, and decides which window gets an input event.
/// Windows are known by their session, and all positions are on the surface. `rect`
/// says where a window is, if it has a place.
#[derive(Default)]
pub struct Router {
    order: Vec<u64>, // all windows, the topmost last
    pointer: (f32, f32),
    inside: bool, // the pointer is on the surface
    held: u32,    // buttons: bit 0 left, 1 right, 2 middle
    under: Option<u64>, // has the pointer
    grab: Option<u64>,  // where the first held button was pressed: keeps the pointer until all are up
    keys: Option<u64>,  // has the focus
    mover: bool, // the key is held with which a press moves the window
    moving: Option<(u64, (f32, f32))>, // the window being moved, and where in it the pointer holds it
}

impl Router {
    /// Who has to be told what.
    pub fn handle(&mut self, input: Input, rect: impl Fn(u64) -> Option<LRect>) -> Vec<(u64, Input)> {
        let mut out = Vec::new();
        match input {
            Input::Move(x, y) => {
                (self.pointer, self.inside) = ((x, y), true);
                self.point(rect, &mut out);
            }
            Input::Leave => {
                self.inside = false;
                self.point(rect, &mut out);
            }
            Input::Button { button, down: true } => {
                if self.held == 0 {
                    self.focus(self.under, &mut out);
                    let moved = self.under.filter(|_| self.mover && button == 0);
                    if let Some((w, r)) = moved.and_then(|w| Some((w, rect(w)?))) {
                        self.moving = Some((w, (self.pointer.0 - r.x, self.pointer.1 - r.y)));
                        self.point(rect, &mut out);
                    } else {
                        self.grab = self.under;
                    }
                }
                self.held |= 1 << button;
                out.extend(self.grab.map(|w| (w, input)));
            }
            Input::Button { button, down: false } => {
                self.held &= !(1 << button);
                out.extend(self.grab.map(|w| (w, input)));
                if self.held == 0 {
                    (self.grab, self.moving) = (None, None);
                    self.point(rect, &mut out);
                }
            }
            Input::Key(_) => out.extend(self.keys.map(|w| (w, input))),
            Input::FocusLost => {
                // the buttons may come up without us hearing of it
                (self.held, self.mover, self.moving) = (0, false, None);
                out.extend(self.grab.take().map(|w| (w, input)));
                self.point(rect, &mut out);
            }
        }
        out
    }

    /// The windows have changed: tell them where the pointer is now.
    pub fn refresh(&mut self, rect: impl Fn(u64) -> Option<LRect>) -> Vec<(u64, Input)> {
        let mut out = Vec::new();
        self.point(rect, &mut out);
        out
    }

    /// No window has the pointer while one is being moved.
    fn point(&mut self, rect: impl Fn(u64) -> Option<LRect>, out: &mut Vec<(u64, Input)>) {
        let (x, y) = self.pointer;
        let topmost = || self.order.iter().rev().copied().find(|&w| rect(w).is_some_and(|r| contains(r, x, y)));
        let target = self.grab.or_else(|| if self.inside && self.moving.is_none() { topmost() } else { None });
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

    /// Whether the key is held that makes a press move the window under it.
    pub fn set_mover(&mut self, held: bool) {
        self.mover = held;
    }

    /// The window that is being moved, and where its corner should be.
    pub fn moving(&self) -> Option<(u64, (f32, f32))> {
        self.moving.map(|(w, (x, y))| (w, (self.pointer.0 - x, self.pointer.1 - y)))
    }

    /// A new window gets the focus and is above all others. While a button is held, it opens
    /// below the window in use, so that it doesn't get in the way.
    pub fn opened(&mut self, window: u64) -> Vec<(u64, Input)> {
        let mut out = Vec::new();
        match self.order.iter().position(|&w| Some(w) == self.keys) {
            Some(active) if self.held != 0 => self.order.insert(active, window),
            _ => self.focus(Some(window), &mut out),
        }
        out
    }

    /// If it had the focus, the topmost of the others gets it.
    pub fn closed(&mut self, window: u64) {
        self.order.retain(|&w| w != window);
        let is = |w: &mut u64| *w == window;
        self.under.take_if(is);
        self.grab.take_if(is);
        self.moving.take_if(|(w, _)| *w == window);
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
    fn windows_open_on_the_surface_and_stay_within_reach() {
        let size = (801.0 / 1.5, 600.0 / 1.5);
        for i in 0..100 {
            let r = keep(cascade(i, size), size, 1.5);
            assert!(r.x >= 0.0 && r.y >= 0.0 && r.x + r.w < size.0 + 1.0 && r.y + r.h < size.1 + 1.0);
            for edge in [r.x, r.y, r.x + r.w, r.y + r.h] {
                assert!((edge * 1.5 - (edge * 1.5).round()).abs() < 1e-3);
            }
            let moved = keep(LRect { x: r.x + 0.3, ..r }, size, 1.5);
            assert_eq!((moved.w, moved.h), (r.w, r.h));
        }
        let at = |x, y| {
            let r = keep(LRect { x, y, w: 60.0, h: 60.0 }, (100.0, 100.0), 1.0);
            (r.x, r.y)
        };
        assert_eq!(at(-500.0, -500.0), (-12.0, 0.0));
        assert_eq!(at(500.0, 500.0), (52.0, 52.0));
    }

    #[test]
    fn windows_take_turns_within_the_limit() {
        // three of four have something to do, and two fit into a frame
        let costs = [Some(5), None, Some(5), Some(5)];
        let mut served = Vec::new();
        let mut frame = |first| {
            take_turns(first, 4, &mut 8, |i, may| {
                if may && costs[i].is_some() {
                    served.push(i);
                }
                costs[i]
            })
        };
        assert_eq!(frame(0), (Some(3), 1));
        assert_eq!(frame(3), (Some(2), 1));
        assert_eq!(served, [0, 2, 3, 0]);
        assert_eq!(take_turns(0, 2, &mut 10, |_, _| Some(5)), (None, 0));
        assert_eq!(take_turns(1, 0, &mut 10, |_, _| Some(5)), (None, 0));
    }

    #[test]
    fn a_press_keeps_the_pointer_in_its_window_and_takes_the_keys() {
        // window 1 on the left, 2 on the right, nothing from 200 on
        let rect = |w: u64| Some(LRect { x: 100.0 * (w - 1) as f32, y: 0.0, w: 100.0, h: 50.0 });
        let mut router = Router::default();
        assert!(router.handle(Input::Key('a'), rect).is_empty());
        router.opened(2);
        router.opened(1);
        let mut send = |input| {
            let sent = router.handle(input, rect).into_iter().map(|(w, i)| match i {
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
        let rect = |w: u64| Some(LRect { x: 50.0 * w as f32, y: 0.0, w: 100.0, h: 50.0 });
        let click = |router: &mut Router, x| {
            router.handle(Input::Move(x, 0.0), rect);
            router.handle(Input::Button { button: 0, down: true }, rect);
            router.handle(Input::Button { button: 0, down: false }, rect);
            (router.order().to_vec(), router.active())
        };
        let mut router = Router::default();
        for w in 1..=3 {
            router.opened(w);
        }
        assert_eq!((router.order(), router.active()), (&[1, 2, 3][..], Some(3)));

        assert_eq!(click(&mut router, 120.0), (vec![1, 3, 2], Some(2)));
        assert_eq!(click(&mut router, 60.0), (vec![3, 2, 1], Some(1)));
        assert_eq!(click(&mut router, 120.0), (vec![3, 2, 1], Some(1)));

        // the next one below takes over, and has the pointer without it moving
        router.closed(1);
        assert_eq!((router.order(), router.active()), (&[3, 2][..], Some(2)));
        assert!(matches!(router.refresh(rect)[..], [(2, Input::Move(..))]));
        assert!(router.pointer_in(2).is_some());

        // without a focus, closing a window gives it to none, and opening one to that
        assert_eq!(click(&mut router, 0.0), (vec![3, 2], None));
        router.closed(3);
        assert_eq!(router.active(), None);
        router.opened(4);
        assert_eq!((router.order(), router.active()), (&[2, 4][..], Some(4)));
    }

    #[test]
    fn a_new_window_takes_the_focus_unless_a_button_is_held() {
        let rect = |_: u64| Some(LRect { x: 0.0, y: 0.0, w: 100.0, h: 50.0 });
        let mut router = Router::default();
        assert!(router.opened(1).is_empty());
        assert!(matches!(router.opened(2)[..], [(1, Input::FocusLost)]));
        router.handle(Input::Move(10.0, 10.0), rect);
        router.handle(Input::Button { button: 0, down: true }, rect);
        assert!(router.opened(3).is_empty());
        assert_eq!((router.order(), router.active()), (&[1, 3, 2][..], Some(2)));
    }

    #[test]
    fn a_press_with_the_key_moves_the_window_and_not_its_content() {
        let rect = |w: u64| Some(LRect { x: 50.0 * w as f32, y: 20.0, w: 100.0, h: 50.0 });
        let button = |down| Input::Button { button: 0, down };
        let mut router = Router::default();
        router.opened(1);
        router.opened(2);
        router.handle(Input::Move(60.0, 30.0), rect);
        router.set_mover(true);
        let sent = router.handle(button(true), rect);
        assert!(matches!(sent[..], [(2, Input::FocusLost), (1, Input::Leave)]));
        assert_eq!((router.order(), router.moving()), (&[2, 1][..], Some((1, (50.0, 20.0)))));

        // other windows don't notice, and the key may be released
        router.set_mover(false);
        assert!(router.handle(Input::Move(160.0, 35.0), rect).is_empty());
        assert_eq!(router.moving(), Some((1, (150.0, 25.0))));
        assert!(router.pointer_in(1).is_none() && router.pointer_in(2).is_none());

        assert!(matches!(router.handle(button(false), rect)[..], [(2, Input::Move(..))]));
        assert_eq!(router.moving(), None);
        router.set_mover(true);
        router.handle(button(true), rect);
        router.closed(2);
        assert_eq!(router.moving(), None);
    }
}
