//! Where the windows are on the surface, which is above which, and which gets the input. The
//! rect of a window includes its decorations here: see `content`.

use crate::input::Input;
use crate::layout::LRect;

/// How far apart new windows are.
const STEP: f32 = 32.0;

/// At least this much of a window stays on the surface, so that it can be moved back.
const REACH: f32 = 64.0;

/// The height of the title bar, which has no border above it.
pub const BAR: f32 = 28.0;
pub const BORDER: f32 = 1.0;
pub const BUTTON: f32 = 36.0; // the width of each button in it

/// Windows can't be made smaller than this.
const MIN_SIZE: (f32, f32) = (160.0, BAR + 60.0);

/// How far outside of its border a window can still be resized.
const GRIP: f32 = 6.0;
/// The same inside, at the top, as there is no room outside if the window is at the top of the
/// surface.
const TOP_GRIP: f32 = 4.0;
const CORNER: f32 = 16.0; // how far from a corner both of its edges are resized

/// Where the `i`th window opens on a surface of this size: a bit further down and to the right
/// than the one before.
pub fn cascade(i: usize, size: (f32, f32)) -> LRect {
    let (w, h) = (size.0 * 2.0 / 3.0, size.1 * 2.0 / 3.0);
    let along = |room: f32| i as f32 * STEP % room.max(1.0);
    LRect { x: along(size.0 - w), y: along(size.1 - h), w, h }
}

fn snap(v: f32, scale: f32) -> f32 {
    (v * scale).round() / scale
}

/// The closest place on physical pixels, or text blurs, and within reach. Moving a window never
/// changes its size.
pub fn keep(r: LRect, size: (f32, f32), scale: f32) -> LRect {
    let x = r.x.min(size.0 - REACH).max(REACH - r.w);
    let y = r.y.min(size.1 - REACH).max(0.0);
    LRect { x: snap(x, scale), y: snap(y, scale), w: snap(r.w, scale), h: snap(r.h, scale) }
}

/// Move these edges of a window, as far as they may go. The others stay.
fn stretch(r: LRect, edges: Edges, (dx, dy): (f32, f32), size: (f32, f32), scale: f32) -> LRect {
    let (mut x0, mut y0, mut x1, mut y1) = (r.x, r.y, r.x + r.w, r.y + r.h);
    if edges.left {
        x0 = (x0 + dx).min(x1 - MIN_SIZE.0).min(size.0 - REACH);
    }
    if edges.right {
        x1 = (x1 + dx).max(x0 + MIN_SIZE.0).max(REACH);
    }
    if edges.top {
        y0 = (y0 + dy).min(y1 - MIN_SIZE.1).min(size.1 - REACH).max(0.0);
    }
    if edges.bottom {
        y1 = (y1 + dy).max(y0 + MIN_SIZE.1);
    }
    let (x, y) = (snap(x0, scale), snap(y0, scale));
    LRect { x, y, w: snap(snap(x1, scale) - x, scale), h: snap(snap(y1, scale) - y, scale) }
}

/// The part of a window that belongs to the app.
pub fn content(r: LRect, scale: f32) -> LRect {
    let (bar, line) = (snap(BAR, scale), snap(BORDER, scale));
    let inner = |length: f32, around: f32| snap((length - around).max(0.0), scale);
    LRect { x: r.x + line, y: r.y + bar, w: inner(r.w, 2.0 * line), h: inner(r.h, bar + line) }
}

/// Edges of a window that move together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Edges {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

/// A button in the title bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Minimize,
    Close, // the last one
}

/// What of a window is at some position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Content,
    Title,
    Control(Control),
    Edge(Edges),
}

fn part_at(r: LRect, (x, y): (f32, f32)) -> Option<Part> {
    // how far inside, seen from each edge
    let (left, right, top, bottom) = (x - r.x, r.x + r.w - x, y - r.y, r.y + r.h - y);
    if left.min(right).min(top).min(bottom) < -GRIP {
        return None;
    }
    if left.min(right).min(bottom) < BORDER || top < TOP_GRIP {
        let (left, top) = (left < CORNER, top < CORNER);
        // one of them, even in a tiny window
        let (right, bottom) = (!left && right < CORNER, !top && bottom < CORNER);
        return Some(Part::Edge(Edges { left, right, top, bottom }));
    }
    Some(if top >= BAR {
        Part::Content
    } else if right <= BUTTON {
        Part::Control(Control::Close)
    } else if right <= 2.0 * BUTTON {
        Part::Control(Control::Minimize)
    } else {
        Part::Title
    })
}

/// How a button looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Idle,
    Hovered,
    Pressed,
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

/// What a held button does with a window itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Move,
    Resize(Edges),
    Press(Control),
}

#[derive(Clone, Copy, Debug)]
struct Hold {
    window: u64,
    action: Action,
    from: (f32, f32), // the pointer, when it began
    rect: LRect,      // of the window, likewise
}

/// Keeps the stacking order and the focus, and decides which window gets an input event.
/// Windows are known by their session, and all positions are on the surface. `rect`
/// says where a window is, if it has a place.
#[derive(Default)]
pub struct Router {
    order: Vec<u64>, // all windows on the surface, the topmost last
    minimized: Vec<u64>, // the others, longest first
    pointer: (f32, f32),
    inside: bool, // the pointer is on the surface
    held: u32,    // buttons: bit 0 left, 1 right, 2 middle
    over: Option<(u64, Part)>, // what the pointer is over
    under: Option<u64>, // has the pointer, which is over its content or was pressed there
    grab: Option<u64>,  // where the first held button was pressed: keeps the pointer until all are up
    hold: Option<Hold>, // or what it does, if that was not in the content
    keys: Option<u64>,  // has the focus
    clicked: Option<(u64, Control)>,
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
                    self.focus(self.over.map(|(window, _)| window), &mut out);
                    self.press(button, rect, &mut out);
                }
                self.held |= 1 << button;
                out.extend(self.grab.map(|w| (w, input)));
            }
            Input::Button { button, down: false } => {
                self.held &= !(1 << button);
                out.extend(self.grab.map(|w| (w, input)));
                if self.held == 0 {
                    if let Some(Hold { window, action: Action::Press(control), .. }) = self.hold {
                        let over = self.over == Some((window, Part::Control(control)));
                        self.clicked = over.then_some((window, control));
                    }
                    (self.grab, self.hold) = (None, None);
                    self.point(rect, &mut out);
                }
            }
            Input::Key(_) => out.extend(self.keys.map(|w| (w, input))),
            Input::FocusLost => {
                // the buttons may come up without us hearing of it
                (self.held, self.hold) = (0, None);
                out.extend(self.grab.take().map(|w| (w, input)));
                self.point(rect, &mut out);
            }
        }
        out
    }

    /// The first button goes down: for the content, or for the window itself.
    fn press(&mut self, button: u8, rect: impl Fn(u64) -> Option<LRect>, out: &mut Vec<(u64, Input)>) {
        let Some((window, part)) = self.over else { return };
        let action = match part {
            Part::Content => {
                self.grab = Some(window);
                return;
            }
            _ if button != 0 => return,
            Part::Title => Action::Move,
            Part::Edge(edges) => Action::Resize(edges),
            Part::Control(control) => Action::Press(control),
        };
        let Some(at) = rect(window) else { return };
        self.hold = Some(Hold { window, action, from: self.pointer, rect: at });
        self.point(rect, out);
    }

    /// The windows have changed: tell them where the pointer is now.
    pub fn refresh(&mut self, rect: impl Fn(u64) -> Option<LRect>) -> Vec<(u64, Input)> {
        let mut out = Vec::new();
        self.point(rect, &mut out);
        out
    }

    /// No content has the pointer while something is done with a window.
    fn point(&mut self, rect: impl Fn(u64) -> Option<LRect>, out: &mut Vec<(u64, Input)>) {
        let (x, y) = self.pointer;
        let topmost = || self.order.iter().rev().find_map(|&w| Some((w, part_at(rect(w)?, (x, y))?)));
        self.over = if self.inside { topmost() } else { None };
        let content = self.over.filter(|&(_, part)| part == Part::Content && self.hold.is_none());
        let target = self.grab.or(content.map(|(window, _)| window));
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

    /// The window that is being moved or resized, and where it should be.
    pub fn placing(&self, size: (f32, f32), scale: f32) -> Option<(u64, LRect)> {
        let Hold { window, action, from, rect: r } = self.hold?;
        let by = (self.pointer.0 - from.0, self.pointer.1 - from.1);
        match action {
            Action::Move => Some((window, keep(LRect { x: r.x + by.0, y: r.y + by.1, ..r }, size, scale))),
            Action::Resize(edges) => Some((window, stretch(r, edges, by, size, scale))),
            Action::Press(_) => None,
        }
    }

    /// The window that is being resized.
    pub fn resizing(&self) -> Option<u64> {
        self.hold.filter(|h| matches!(h.action, Action::Resize(_))).map(|h| h.window)
    }

    /// The edges the pointer holds, or would resize.
    pub fn edges(&self) -> Option<Edges> {
        match (self.hold, self.over) {
            (Some(Hold { action: Action::Resize(edges), .. }), _) => Some(edges),
            (None, Some((_, Part::Edge(edges)))) if self.grab.is_none() => Some(edges),
            _ => None,
        }
    }

    pub fn button(&self, window: u64, control: Control) -> Button {
        if self.over != Some((window, Part::Control(control))) {
            return Button::Idle;
        }
        match self.hold {
            Some(Hold { window: w, action: Action::Press(c), .. }) if (w, c) == (window, control) => Button::Pressed,
            None if self.grab.is_none() => Button::Hovered,
            _ => Button::Idle,
        }
    }

    /// The button that was clicked since the last call, and its window.
    pub fn take_clicked(&mut self) -> Option<(u64, Control)> {
        self.clicked.take()
    }

    /// Take a window off the surface. If it had the focus, the topmost of the others gets it.
    /// `refresh` has to follow.
    pub fn minimize(&mut self, window: u64) {
        if self.order.contains(&window) {
            self.closed(window);
            self.minimized.push(window);
        }
    }

    /// Bring back the minimized window at this position, with the focus and above all others.
    /// Not while a button is held, which may belong to a gesture. `refresh` has to follow.
    pub fn restore(&mut self, position: usize) -> Option<(u64, Vec<(u64, Input)>)> {
        if self.held != 0 || position >= self.minimized.len() {
            return None;
        }
        let (window, mut out) = (self.minimized.remove(position), Vec::new());
        self.focus(Some(window), &mut out);
        Some((window, out))
    }

    /// The minimized windows, the longest minimized first.
    pub fn minimized(&self) -> &[u64] {
        &self.minimized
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
        self.minimized.retain(|&w| w != window);
        let is = |w: &mut u64| *w == window;
        self.under.take_if(is);
        self.grab.take_if(is);
        self.hold.take_if(|h| h.window == window);
        self.over.take_if(|(w, _)| *w == window);
        self.clicked.take_if(|(w, _)| *w == window);
        if self.keys.take_if(is).is_some() {
            self.keys = self.order.last().copied();
        }
    }

    /// All windows on the surface in the order they are drawn in, the topmost last.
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
        assert_eq!(at(-500.0, -500.0), (4.0, 0.0));
        assert_eq!(at(500.0, 500.0), (36.0, 36.0));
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
        let rect = |w: u64| Some(LRect { x: 100.0 * (w - 1) as f32, y: 0.0, w: 100.0, h: 100.0 });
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
        assert_eq!(send(Input::Move(10.0, 50.0)), (vec![(1, "move")], Some(0)));
        assert_eq!(send(Input::Move(110.0, 50.0)), (vec![(1, "leave"), (2, "move")], None));
        send(Input::Move(10.0, 50.0));
        assert_eq!(send(button(0, true)), (vec![(1, "down")], Some(1)));
        assert_eq!(send(Input::Move(110.0, 50.0)), (vec![(1, "move")], Some(1)));
        send(button(1, true));
        assert_eq!(send(button(0, false)), (vec![(1, "up")], Some(2)));
        assert_eq!(send(button(1, false)), (vec![(1, "up"), (1, "leave"), (2, "move")], None));
        assert_eq!(send(Input::Key('a')).0, [(1, "key")]);

        // a press beside the windows takes the focus away
        send(Input::Move(210.0, 50.0));
        assert_eq!(send(button(0, true)).0, [(1, "lost")]);
        assert!(send(button(0, false)).0.is_empty());
        assert!(send(Input::Key('a')).0.is_empty());

        send(Input::Move(110.0, 50.0));
        assert_eq!(send(button(0, true)).0, [(2, "down")]);
        assert_eq!(send(Input::FocusLost).0, [(2, "lost"), (2, "move")]);
        assert_eq!(send(button(0, false)).0, [(2, "move")]);
        assert_eq!(send(Input::Key('a')).0, [(2, "key")]);

        // the press that changes the focus also reaches the window
        send(Input::Move(10.0, 50.0));
        assert_eq!(send(button(0, true)).0, [(2, "lost"), (1, "down")]);
    }

    #[test]
    fn a_press_raises_the_topmost_window_under_it() {
        // 1 from 50 to 150, 2 from 100 to 200, 3 from 150 to 250
        let rect = |w: u64| Some(LRect { x: 50.0 * w as f32, y: 0.0, w: 100.0, h: 100.0 });
        let click = |router: &mut Router, x| {
            router.handle(Input::Move(x, 50.0), rect);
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

    /// The left button goes down or up.
    fn left(down: bool) -> Input {
        Input::Button { button: 0, down }
    }

    #[test]
    fn while_a_window_is_moved_no_content_has_the_pointer() {
        let (size, rect) = ((500.0, 500.0), |w: u64| Some(LRect { x: 200.0 * w as f32 - 150.0, y: 20.0, w: 200.0, h: 90.0 }));
        let mut router = Router::default();
        router.opened(1);
        router.opened(2);
        router.handle(Input::Move(60.0, 30.0), rect);
        assert!(matches!(router.handle(left(true), rect)[..], [(2, Input::FocusLost)]));
        assert_eq!((router.order(), router.placing(size, 1.0)), (&[2, 1][..], Some((1, rect(1).unwrap()))));

        // over the content of the other one
        assert!(router.handle(Input::Move(300.0, 65.0), rect).is_empty());
        let moved = LRect { x: 290.0, y: 55.0, ..rect(1).unwrap() };
        assert_eq!(router.placing(size, 1.0), Some((1, moved)));
        assert!(router.pointer_in(1).is_none() && router.pointer_in(2).is_none());

        assert!(matches!(router.handle(left(false), rect)[..], [(2, Input::Move(..))]));
        assert_eq!(router.placing(size, 1.0), None);
        router.handle(Input::Move(300.0, 30.0), rect);
        router.handle(left(true), rect);
        assert!(router.placing(size, 1.0).is_some());
        router.closed(2);
        assert_eq!(router.placing(size, 1.0), None);
    }

    #[test]
    fn minimized_windows_come_back_by_position() {
        let rect = |_: u64| Some(LRect { x: 0.0, y: 0.0, w: 300.0, h: 300.0 });
        let mut router = Router::default();
        for w in 1..=3 {
            router.opened(w);
        }
        router.handle(Input::Move(150.0, 150.0), rect);
        router.minimize(3);
        router.minimize(3);
        assert_eq!((router.active(), router.minimized()), (Some(2), &[3][..]));
        assert!(matches!(router.refresh(rect)[..], [(2, Input::Move(..))]));
        router.minimize(1);
        assert_eq!((router.order(), router.minimized()), (&[2][..], &[3, 1][..]));

        assert!(router.restore(2).is_none());
        router.handle(left(true), rect);
        assert!(router.restore(0).is_none());
        router.handle(left(false), rect);
        assert!(matches!(router.restore(0), Some((3, sent)) if matches!(sent[..], [(2, Input::FocusLost)])));
        assert_eq!((router.order(), router.active(), router.minimized()), (&[2, 3][..], Some(3), &[1][..]));
        router.closed(1);
        assert!(router.minimized().is_empty());
    }

    #[test]
    fn a_window_has_parts() {
        let r = LRect { x: 100.0, y: 100.0, w: 200.0, h: 200.0 };
        let edges = |left, right, top, bottom| Some(Part::Edge(Edges { left, right, top, bottom }));
        for (at, part) in [
            ((200.0, 200.0), Some(Part::Content)),
            ((101.0, 200.0), Some(Part::Content)),
            ((110.0, 110.0), Some(Part::Title)),
            ((240.0, 110.0), Some(Part::Control(Control::Minimize))),
            ((290.0, 110.0), Some(Part::Control(Control::Close))),
            ((95.0, 200.0), edges(true, false, false, false)),
            ((95.0, 105.0), edges(true, false, true, false)),
            ((200.0, 102.0), edges(false, false, true, false)),
            ((303.0, 290.0), edges(false, true, false, true)),
            ((200.0, 305.0), edges(false, false, false, true)),
            ((93.0, 200.0), None),
            ((200.0, 307.0), None),
        ] {
            assert_eq!(part_at(r, at), part, "{at:?}");
        }
        assert_eq!(content(r, 1.0), LRect { x: 101.0, y: 128.0, w: 198.0, h: 171.0 });
    }

    #[test]
    fn edges_move_as_far_as_they_may_and_the_others_stay() {
        let r = LRect { x: 100.0, y: 100.0, w: 200.0, h: 200.0 };
        let stretch = |edges, by| stretch(r, edges, by, (1000.0, 1000.0), 1.0);
        let corner = Edges { left: true, top: true, ..Edges::default() };
        assert_eq!(stretch(corner, (-10.0, 20.0)), LRect { x: 90.0, y: 120.0, w: 210.0, h: 180.0 });
        assert_eq!(stretch(corner, (500.0, -500.0)), LRect { x: 140.0, y: 0.0, w: 160.0, h: 300.0 });
        let corner = Edges { right: true, bottom: true, ..Edges::default() };
        assert_eq!(stretch(corner, (10.0, -500.0)), LRect { w: 210.0, h: MIN_SIZE.1, ..r });
    }

    #[test]
    fn the_title_bar_and_the_edges_are_not_for_the_content() {
        let (size, r) = ((1000.0, 1000.0), LRect { x: 100.0, y: 100.0, w: 200.0, h: 200.0 });
        let rect = |_: u64| Some(r);
        let mut router = Router::default();
        router.opened(1);

        router.handle(Input::Move(150.0, 110.0), rect);
        assert!(router.handle(left(true), rect).is_empty());
        router.handle(Input::Move(160.0, 110.0), rect);
        assert_eq!(router.placing(size, 1.0), Some((1, LRect { x: 110.0, ..r })));
        router.handle(left(false), rect);

        router.handle(Input::Move(302.0, 200.0), rect);
        assert!(router.edges().is_some_and(|e| e.right) && router.resizing().is_none());
        router.handle(left(true), rect);
        router.handle(Input::Move(322.0, 250.0), rect);
        assert_eq!((router.placing(size, 1.0), router.resizing()), (Some((1, LRect { w: 220.0, ..r })), Some(1)));
        router.handle(left(false), rect);

        // a click only counts if the button also comes up there
        for (x, clicked) in [(150.0, None), (240.0, None), (290.0, Some((1, Control::Close)))] {
            router.handle(Input::Move(285.0, 110.0), rect);
            assert_eq!(router.button(1, Control::Close), Button::Hovered);
            router.handle(left(true), rect);
            assert_eq!(router.button(1, Control::Close), Button::Pressed);
            router.handle(Input::Move(x, 110.0), rect);
            router.handle(left(false), rect);
            assert_eq!((router.take_clicked(), router.take_clicked()), (clicked, None));
        }
    }
}
