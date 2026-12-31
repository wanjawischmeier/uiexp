use super::*;
use proto::program::{run, Effect, Host, InputKind, Op, Phase, Slots, Value, MAX_OPS};
use proto::scene::{WireBehavior, BEHAVIOR_DELEGATED};

/// Node 3 is 300 wide, node 2 is 800, the pointer is over `over`, and card 7 was pressed.
struct Screen {
    dx: f32,
    over: Option<NodeId>,
}

impl Host for Screen {
    fn input(&self, kind: InputKind) -> f32 {
        if kind == InputKind::PointerDx { self.dx } else { 0.0 }
    }
    fn pressed(&self) -> Option<NodeId> {
        Some(7)
    }
    fn rect(&self, node: NodeId) -> Option<[f32; 4]> {
        Some([0.0, 0.0, if node == 2 { 800.0 } else { 300.0 }, 20.0])
    }
    fn visible(&self, _: NodeId) -> bool {
        true
    }
    fn prev_sibling(&self, _: NodeId) -> Option<NodeId> {
        self.over
    }
    fn child_at(&self, _: NodeId, _: f32, _: f32) -> Option<NodeId> {
        self.over
    }
    fn container_at(&self, _: f32, _: f32, _: u32) -> Option<NodeId> {
        None
    }
    fn over(&self, _: NodeId) -> bool {
        false
    }
    fn can_instantiate(&self, _: NodeId) -> bool {
        true
    }
    fn side_of(&self, _: NodeId, _: NodeId) -> Side {
        Side::After
    }
}

fn effects(b: &WireBehavior, phase: Phase, screen: Screen, slots: &mut Slots) -> Vec<Effect> {
    let mut out = Vec::new();
    run(&b.program, phase, &screen, slots, |e| out.push(e));
    out
}

#[test]
fn a_recorded_divider_pins_both_sides() {
    const LEFT: Slot<Num> = Slot::new(0);
    let b = on_drag(1, 4)
        .on_start(|g| g.store(LEFT, g.rect_w(3)))
        .on_move(|g| {
            let total = g.rect_w(2);
            let left = (g.load(LEFT) + g.pointer_dx()).clamp(120.0, total - 120.0).snap(8.0);
            g.set_size(3, left);
            g.set_size(5, total - left);
        })
        .build()
        .unwrap();
    let mut slots = Slots::new(&b.program);
    let screen = |dx| Screen { dx, over: None };
    effects(&b, Phase::Start, screen(0.0), &mut slots);
    for (dx, left) in [(-500.0, 120.0), (57.0, 360.0), (9000.0, 680.0)] {
        assert_eq!(
            effects(&b, Phase::Move, screen(dx), &mut slots),
            [Effect::SetSize { node: 3, size: left }, Effect::SetSize { node: 5, size: 800.0 - left }]
        );
    }
}

#[test]
fn a_recorded_reorder_moves_once_per_entered_card() {
    const GRID: NodeId = 20;
    const MOVED: u32 = 1;
    const LAST: Slot<Node> = Slot::new(0);
    let b = on_drag_child(1, GRID)
        .on_move(|g| {
            let card = g.pressed();
            g.translate(card, g.pointer_dx(), g.pointer_dy());
            g.raise(card);
            let over = g.child_at(GRID, g.pointer_x(), g.pointer_y());
            let entered = over.exists() & over.ne(g.load(LAST)) & over.ne(card);
            g.when(entered).preview_move(card, g.side_of(over, card), over);
            g.store(LAST, over);
        })
        .on_release(|g| g.emit(MOVED, (g.pressed(), g.prev_sibling(g.pressed()))))
        .build()
        .unwrap();
    assert_eq!(b.flags, BEHAVIOR_DELEGATED);

    let mut slots = Slots::new(&b.program);
    let moves = |over, slots: &mut Slots| {
        effects(&b, Phase::Move, Screen { dx: 0.0, over }, slots)
            .into_iter()
            .filter(|e| matches!(e, Effect::PreviewMove { .. }))
            .collect::<Vec<_>>()
    };
    let expected = Effect::PreviewMove { node: 7, anchor: 8, side: Side::After };
    assert_eq!(moves(Some(8), &mut slots), [expected]);
    assert_eq!(moves(Some(8), &mut slots), []); // still over it
    assert_eq!(moves(Some(7), &mut slots), []); // itself

    let released = effects(&b, Phase::Release, Screen { dx: 0.0, over: Some(8) }, &mut slots);
    let args = [Value::Node(Some(7)), Value::Node(Some(8)), Value::None];
    assert_eq!(released, [Effect::Emit { tag: MOVED, args }]);
}

#[test]
fn nested_conditions_and_select() {
    let b = on_click(1, 3)
        .on_release(|g| {
            let shown = g.visible(3);
            g.when(shown).when(g.pointer_dx().gt(10.0)).set_visible(3, !shown);
            g.set_size(3, shown.select(Num::from(40.0), 0.0));
        })
        .build()
        .unwrap();
    let run = |dx| effects(&b, Phase::Release, Screen { dx, over: None }, &mut Slots::new(&b.program));
    let size = Effect::SetSize { node: 3, size: 40.0 };
    assert_eq!(run(0.0), [size]);
    assert_eq!(run(20.0), [Effect::SetVisible { node: 3, visible: false }, size]);
}

#[test]
fn constants_are_shared_within_a_phase() {
    let b = on_drag(1, 3)
        .on_move(|g| {
            let a = g.rect_w(3) + 5.0 + 5.0;
            g.set_size(3, a);
        })
        .build()
        .unwrap();
    let count = |op: Op| b.program.phase(Phase::Move).iter().filter(|i| i.op == op as u8).count();
    assert_eq!((count(Op::Const), count(Op::ConstNode)), (1, 1));
}

#[test]
fn recording_errors_are_reported_not_panics() {
    let long = on_drag(1, 3).on_move(|g| {
        let mut v = g.pointer_dx();
        for _ in 0..MAX_OPS {
            v = v + g.pointer_dy();
        }
    });
    assert_eq!(long.build().err(), Some(SdkError::Program(Reject::TooLong)));

    let mixed = on_drag(1, 3)
        .on_start(|g| g.store(Slot::<Num>::new(0), 1.0))
        .on_move(|g| g.store(Slot::<Bool>::new(0), true));
    assert_eq!(mixed.build().err(), Some(SdkError::Program(Reject::SlotType)));

    let outside = on_drag(1, 3).on_move(|g| g.emit(1, ()));
    assert_eq!(outside.build().err(), Some(SdkError::Program(Reject::WrongPhase { pc: 0 })));

    // and the thread-local tape is clean again afterwards
    assert!(on_drag(1, 3).on_move(|g| g.raise(3)).build().is_ok());
}

#[test]
#[should_panic(expected = "outside the phase that recorded it")]
fn a_value_cannot_cross_phases() {
    let mut leaked = None;
    let _ = on_drag(1, 3)
        .on_start(|g| leaked = Some(g.pointer_dx()))
        .on_move(|g| g.set_size(3, leaked.unwrap()));
}

#[test]
#[should_panic(expected = "outside a recording phase")]
fn a_value_cannot_be_used_after_recording() {
    let mut leaked = None;
    let _ = on_drag(1, 3).on_move(|g| leaked = Some(g.pointer_dx()));
    let _ = leaked.unwrap() + 1.0;
}

#[test]
fn patches_report_a_bad_behavior() {
    let mut p = Patches::new();
    p.behavior(on_drag(1, 3).on_move(|g| g.raise(3)));
    assert_eq!(p.error(), None);
    p.behavior(on_drag(2, 3).on_move(|g| g.emit(1, ())));
    assert_eq!(p.error(), Some(SdkError::Program(Reject::WrongPhase { pc: 0 })));
}

#[test]
fn over_long_text_is_reported() {
    let mut p = Patches::new();
    p.insert(NodeSpec::text(2, 1, &"x".repeat(200), 14.0));
    assert_eq!(p.error(), Some(SdkError::TextTooLong(2)));
}
