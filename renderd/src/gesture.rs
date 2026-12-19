//! A running gesture: captures start values, evaluates the recorded program every frame,
//! writes the results into the island and relayouts it.

#![allow(dead_code)] // wired up in the next part

use crate::layout::{Island, LRect, LayoutError, Overrides, Solved};
use proto::program::{eval, EvalInputs, Prop, PropRef, RectField, WireProgram, MAX_OPS};
use proto::scene::{resolve_behavior, BehaviorReject, Demotion, ResolvedBehavior, SceneIndex, SceneSnapshot};

#[derive(Debug)]
pub enum BeginError {
    NoSuchBehavior,
    Reject(BehaviorReject),
    Layout(LayoutError),
}

pub struct ActiveGesture {
    pub behavior_id: u32,
    pub on_end: u8,
    pub cancel_key: u8,
    pub demotion: Option<Demotion>,
    pub island: Island,
    program: WireProgram,
    start_pointer: (f32, f32),
    starts: Vec<f32>,
    regs: [f32; MAX_OPS],
    outputs: Vec<(PropRef, f32)>,
}

/// A property's value when the gesture starts: a sticky override if there is one, else the
/// solved size or the node's declared value.
fn start_value(snap: &SceneSnapshot, idx: &SceneIndex, solved: &Solved, base: &Overrides, p: &PropRef) -> f32 {
    if let Some(v) = base.get(&(p.node, p.prop)) {
        return *v;
    }
    let Some(&i) = idx.index_of.get(&p.node) else { return 0.0 };
    let nd = &snap.nodes()[i];
    let r = solved.rects[i];
    match Prop::from_u8(p.prop) {
        Some(Prop::Width) => r.w,
        Some(Prop::MinWidth) => nd.min_width.value,
        Some(Prop::MaxWidth) => nd.max_width.value,
        Some(Prop::Visibility) => 1.0,
        Some(Prop::Height) => r.h,
        Some(Prop::FlexBasis) => {
            if nd.flex_basis.kind == 1 {
                nd.flex_basis.value
            } else {
                r.w
            }
        }
        Some(Prop::FlexGrow) => nd.flex_grow,
        Some(Prop::Gap) => nd.gap,
        Some(Prop::Padding) => nd.padding[0],
        None => 0.0,
    }
}

fn field(r: LRect, f: u8) -> f32 {
    match RectField::from_u8(f) {
        Some(RectField::X) => r.x,
        Some(RectField::Y) => r.y,
        Some(RectField::W) => r.w,
        Some(RectField::H) => r.h,
        None => 0.0,
    }
}

impl ActiveGesture {
    /// Resolve the behavior now, then start it. Used by tests; the daemon uses
    /// `begin_resolved` with the worker's result.
    pub fn begin(
        snap: &SceneSnapshot,
        idx: &SceneIndex,
        solved: &Solved,
        base: &Overrides,
        behavior_index: usize,
        pointer: (f32, f32),
    ) -> Result<ActiveGesture, BeginError> {
        let b = snap.behaviors().get(behavior_index).ok_or(BeginError::NoSuchBehavior)?;
        let resolved = resolve_behavior(b, snap, idx).map_err(BeginError::Reject)?;
        Self::begin_resolved(snap, idx, solved, base, behavior_index, &resolved, pointer)
    }

    /// Start a behavior that was already validated against this snapshot.
    pub fn begin_resolved(
        snap: &SceneSnapshot,
        idx: &SceneIndex,
        solved: &Solved,
        base: &Overrides,
        behavior_index: usize,
        resolved: &ResolvedBehavior,
        pointer: (f32, f32),
    ) -> Result<ActiveGesture, BeginError> {
        let b = snap.behaviors().get(behavior_index).ok_or(BeginError::NoSuchBehavior)?;
        let island = Island::new(snap, idx, &resolved.scope, solved, base).map_err(BeginError::Layout)?;
        let starts = b.program.starts().iter().map(|s| start_value(snap, idx, solved, base, s)).collect();
        Ok(ActiveGesture {
            behavior_id: b.id,
            on_end: b.on_end,
            cancel_key: b.cancel_key,
            demotion: resolved.demotion,
            island,
            program: b.program,
            start_pointer: pointer,
            starts,
            regs: [0.0; MAX_OPS],
            outputs: Vec::new(),
        })
    }

    /// One frame: evaluate, write outputs into the island, relayout the island.
    pub fn step(&mut self, pointer: (f32, f32), time: f32, dt: f32) -> Result<(), LayoutError> {
        let reads: Vec<f32> = self
            .program
            .reads()
            .iter()
            .map(|r| self.island.rect(r.node).map(|rc| field(rc, r.field)).unwrap_or(0.0))
            .collect();
        let inp = EvalInputs {
            pointer_x: pointer.0,
            pointer_y: pointer.1,
            pointer_dx: pointer.0 - self.start_pointer.0,
            pointer_dy: pointer.1 - self.start_pointer.1,
            time,
            dt,
        };
        eval(&self.program, &inp, &self.starts, &reads, &mut self.regs);

        self.outputs.clear();
        for o in self.program.outputs() {
            let v = self.regs[o.src as usize % MAX_OPS];
            if let Some(prop) = Prop::from_u8(o.target.prop) {
                self.island.set(o.target.node, prop, v)?;
                self.outputs.push((o.target, v));
            }
        }
        self.island.layout()
    }

    /// The values the program wrote in the latest step (what the app gets on release).
    pub fn finals(&self) -> &[(PropRef, f32)] {
        &self.outputs
    }

    /// Abandon the gesture: drop everything the program wrote and relayout.
    pub fn cancel(&mut self) -> Result<(), LayoutError> {
        self.outputs.clear();
        self.island.reset()
    }
}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::full_layout;
    use sdk::{on_drag, Cut, Len, NodeSpec, Prop as P, RectField as RF, SceneBuilder, NO_NODE};

    fn close(a: f32, b: f32) {
        assert!((a - b).abs() < 0.01, "{a} != {b}");
    }

    /// width(3) = snap(clamp(start + dx, 120, row.width - 120), 8)
    fn drag(cut: Option<Cut>) -> proto::scene::WireBehavior {
        let mut d = on_drag(1, 4).lease(2);
        if let Some(c) = cut {
            d = d.cut(c);
        }
        d.record(|g| {
            let w = (g.start(3, P::Width) + g.pointer_dx())
                .clamp(120.0, g.read(2, RF::W) - 120.0)
                .snap(8.0);
            g.set(3, P::Width, w);
        })
        .unwrap()
    }

    // window(1) 800x600 -> row(2) -> [left(3) 300px, divider(4) 8px, right(5) fills -> cards 6, 7]
    fn divider_scene(cut: Option<Cut>) -> Box<SceneSnapshot> {
        let mut s = SceneBuilder::new();
        s.node(NodeSpec::new(1, NO_NODE).size(Len::px(800.0), Len::px(600.0)))
            .node(NodeSpec::new(2, 1).size(Len::px(800.0), Len::px(600.0)))
            .node(NodeSpec::new(3, 2).width(Len::px(300.0)).shrink(0.0))
            .node(NodeSpec::new(4, 2).width(Len::px(8.0)).shrink(0.0).hit())
            .node(NodeSpec::new(5, 2).grow(1.0).basis(Len::px(0.0)))
            .node(NodeSpec::new(6, 5).size(Len::px(50.0), Len::px(50.0)))
            .node(NodeSpec::new(7, 5).size(Len::px(50.0), Len::px(50.0)))
            .behavior(drag(cut));
        s.finish().unwrap()
    }

    // right(5) wraps four cards at 25% width each
    fn cards_scene(cut: Option<Cut>) -> Box<SceneSnapshot> {
        let mut s = SceneBuilder::new();
        s.node(NodeSpec::new(1, NO_NODE).size(Len::px(1108.0), Len::px(600.0)))
            .node(NodeSpec::new(2, 1).size(Len::px(1108.0), Len::px(600.0)))
            .node(NodeSpec::new(3, 2).width(Len::px(300.0)).shrink(0.0))
            .node(NodeSpec::new(4, 2).width(Len::px(8.0)).shrink(0.0).hit())
            .node(NodeSpec::new(5, 2).grow(1.0).basis(Len::px(0.0)).wrap());
        for id in 6..=9 {
            s.node(NodeSpec::new(id, 5).size(Len::percent(0.25), Len::px(50.0)));
        }
        s.behavior(drag(cut));
        s.finish().unwrap()
    }

    fn start(snap: &SceneSnapshot, size: (f32, f32), pointer: (f32, f32)) -> ActiveGesture {
        let idx = SceneIndex::build(snap).unwrap();
        let solved = full_layout(snap, &idx, &Overrides::new(), size).unwrap();
        ActiveGesture::begin(snap, &idx, &solved, &Overrides::new(), 0, pointer).unwrap()
    }

    #[test]
    fn full_layout_of_the_divider_scene() {
        let snap = divider_scene(None);
        let idx = SceneIndex::build(&snap).unwrap();
        let s = full_layout(&snap, &idx, &Overrides::new(), (800.0, 600.0)).unwrap();
        let r = |id: u32| s.rects[idx.index_of[&id]];
        assert_eq!((r(3).x, r(3).w, r(3).h), (0.0, 300.0, 600.0));
        assert_eq!((r(4).x, r(4).w), (300.0, 8.0));
        close(r(5).x, 308.0);
        close(r(5).w, 492.0);
    }

    #[test]
    fn layout_survives_hostile_values() {
        let mut snap = divider_scene(None);
        snap.nodes[2].width = Len::px(f32::NAN);
        snap.nodes[3].height = Len::percent(1.0e30);
        snap.nodes[4].flex_grow = -5.0;
        snap.nodes[4].padding = [f32::INFINITY; 4];
        let idx = SceneIndex::build(&snap).unwrap();
        let s = full_layout(&snap, &idx, &Overrides::new(), (800.0, 600.0)).unwrap();
        assert!(s.rects.iter().all(|r| r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite()));
    }

    #[test]
    fn island_without_writes_reproduces_the_full_layout() {
        let snap = divider_scene(None);
        let idx = SceneIndex::build(&snap).unwrap();
        let solved = full_layout(&snap, &idx, &Overrides::new(), (800.0, 600.0)).unwrap();
        let g = ActiveGesture::begin(&snap, &idx, &solved, &Overrides::new(), 0, (304.0, 300.0)).unwrap();
        for id in [2u32, 3, 4, 5, 6, 7] {
            let want = solved.rects[idx.index_of[&id]];
            let got = g.island.rect(id).unwrap();
            close(got.x, want.x);
            close(got.w, want.w);
            close(got.h, want.h);
        }
        assert_eq!(g.island.rect(1), None); // the window is outside the lease
    }

    #[test]
    fn divider_gesture_moves_the_split() {
        let snap = divider_scene(None);
        let mut g = start(&snap, (800.0, 600.0), (304.0, 300.0));

        g.step((404.0, 300.0), 0.016, 0.016).unwrap(); // dx = +100
        let (l, d, r) = (g.island.rect(3).unwrap(), g.island.rect(4).unwrap(), g.island.rect(5).unwrap());
        close(l.w, 400.0);
        close(d.x, 400.0);
        close(r.x, 408.0);
        close(r.w, 392.0);
        assert_eq!(g.finals().len(), 1);
        close(g.finals()[0].1, 400.0);

        g.step((0.0, 300.0), 0.032, 0.016).unwrap(); // far left: clamped to 120
        close(g.island.rect(3).unwrap().w, 120.0);

        g.step((5000.0, 300.0), 0.048, 0.016).unwrap(); // far right: clamped to 800 - 120
        close(g.island.rect(3).unwrap().w, 680.0);
        close(g.island.rect(5).unwrap().w, 112.0);
    }

    #[test]
    fn cut_node_freezes_the_interior_but_the_box_still_flexes() {
        let snap = divider_scene(Some(Cut::Node(5)));
        let mut g = start(&snap, (800.0, 600.0), (304.0, 300.0));
        assert_eq!(g.island.node_count(), 4); // row, left, divider, right (cards excluded)
        assert_eq!(g.island.rect(6), None);

        g.step((404.0, 300.0), 0.016, 0.016).unwrap();
        let r = g.island.rect(5).unwrap();
        close(r.x, 408.0); // moved with the divider
        close(r.w, 392.0); // and flexed to the new free space
    }

    #[test]
    fn frozen_content_sized_box_keeps_its_width() {
        // row: a(3) 300 | divider(4) 8 | c(5) sized by its 120px child | d(7) fills the rest
        let mut s = SceneBuilder::new();
        s.node(NodeSpec::new(1, NO_NODE).size(Len::px(800.0), Len::px(600.0)))
            .node(NodeSpec::new(2, 1).size(Len::px(800.0), Len::px(600.0)))
            .node(NodeSpec::new(3, 2).width(Len::px(300.0)).shrink(0.0))
            .node(NodeSpec::new(4, 2).width(Len::px(8.0)).shrink(0.0).hit())
            .node(NodeSpec::new(5, 2).shrink(0.0))
            .node(NodeSpec::new(6, 5).size(Len::px(120.0), Len::px(50.0)))
            .node(NodeSpec::new(7, 2).grow(1.0).basis(Len::px(0.0)))
            .behavior(drag(Some(Cut::Node(5))));
        let snap = s.finish().unwrap();
        let idx = SceneIndex::build(&snap).unwrap();
        let solved = full_layout(&snap, &idx, &Overrides::new(), (800.0, 600.0)).unwrap();
        close(solved.rects[idx.index_of[&5]].w, 120.0); // content-sized in the full layout

        let mut g = ActiveGesture::begin(&snap, &idx, &solved, &Overrides::new(), 0, (304.0, 300.0)).unwrap();
        g.step((404.0, 300.0), 0.016, 0.016).unwrap();
        close(g.island.rect(5).unwrap().w, 120.0); // pinned, not collapsed to 0
        close(g.island.rect(7).unwrap().w, 272.0); // 800 - 400 - 8 - 120
    }

    #[test]
    fn cut_children_keeps_card_sizes_but_rewraps() {
        let snap = cards_scene(Some(Cut::ChildrenOf(5)));
        let idx = SceneIndex::build(&snap).unwrap();
        let solved = full_layout(&snap, &idx, &Overrides::new(), (1108.0, 600.0)).unwrap();
        let card = |id: u32| solved.rects[idx.index_of[&id]];
        close(card(9).x, 600.0); // initially all four cards share one row at 200px each
        close(card(9).y, card(6).y);

        let mut g = ActiveGesture::begin(&snap, &idx, &solved, &Overrides::new(), 0, (304.0, 300.0)).unwrap();
        g.step((500.0, 300.0), 0.016, 0.016).unwrap(); // left snaps to 496, right becomes 604 wide
        close(g.island.rect(5).unwrap().w, 604.0);
        for id in 6..=9u32 {
            close(g.island.rect(id).unwrap().w, 200.0); // frozen width
        }
        let (first, last) = (g.island.rect(6).unwrap(), g.island.rect(9).unwrap());
        close(last.x, 0.0); // only three fit, so the fourth wraps
        assert!(last.y > first.y);
    }

    #[test]
    fn cancel_restores_the_start_layout() {
        let snap = divider_scene(None);
        let mut g = start(&snap, (800.0, 600.0), (304.0, 300.0));
        g.step((404.0, 300.0), 0.016, 0.016).unwrap();
        close(g.island.rect(3).unwrap().w, 400.0);
        g.cancel().unwrap();
        close(g.island.rect(3).unwrap().w, 300.0);
        close(g.island.rect(5).unwrap().w, 492.0);
        assert!(g.finals().is_empty());
    }

    #[test]
    fn sticky_overrides_are_the_new_starting_point() {
        let snap = divider_scene(None);
        let idx = SceneIndex::build(&snap).unwrap();
        let solved = full_layout(&snap, &idx, &Overrides::new(), (800.0, 600.0)).unwrap();
        let mut base = Overrides::new();
        base.insert((3, P::Width as u8), 400.0); // an earlier gesture left the split at 400
        let mut g = ActiveGesture::begin(&snap, &idx, &solved, &base, 0, (404.0, 300.0)).unwrap();
        close(g.island.rect(3).unwrap().w, 400.0); // island starts from the sticky value
        g.step((444.0, 300.0), 0.016, 0.016).unwrap(); // dx = +40 on top of 400
        close(g.island.rect(3).unwrap().w, 440.0);
    }
}
