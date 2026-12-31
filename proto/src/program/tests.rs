use super::*;

fn ins(op: Op, a: u16, b: u16, c: u16) -> Instr {
    Instr::new(op, a, b, c, 0)
}

fn konst(v: f32) -> Instr {
    Instr::new(Op::Const, 0, 0, 0, v.to_bits())
}

fn node(id: NodeId) -> Instr {
    Instr::new(Op::ConstNode, 0, 0, 0, id)
}

fn guarded(guard: u8, mut i: Instr) -> Instr {
    i.guard = guard;
    i
}

fn program(phases: [&[Instr]; 4], slots: &[Type]) -> WireProgram {
    WireProgram::from_parts(phases, slots).unwrap()
}

fn on_move(code: &[Instr]) -> WireProgram {
    program([&[], code, &[], &[]], &[])
}

/// Every node is 300 x 20 at the origin, and the pointer has moved by `dx`.
struct Screen {
    dx: f32,
}

impl Host for Screen {
    fn input(&self, kind: InputKind) -> f32 {
        if kind == InputKind::PointerDx { self.dx } else { f32::NAN }
    }
    fn pressed(&self) -> Option<NodeId> {
        Some(9)
    }
    fn rect(&self, _: NodeId) -> Option<[f32; 4]> {
        Some([0.0, 0.0, 300.0, 20.0])
    }
    fn visible(&self, _: NodeId) -> bool {
        true
    }
    fn prev_sibling(&self, _: NodeId) -> Option<NodeId> {
        None
    }
    fn child_at(&self, _: NodeId, _: f32, _: f32) -> Option<NodeId> {
        None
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

fn effects(p: &WireProgram, phase: Phase, dx: f32, slots: &mut Slots) -> Vec<Effect> {
    let mut out = Vec::new();
    run(p, phase, &Screen { dx }, slots, |e| out.push(e));
    out
}

/// size of node 3 = clamp(width at the start + pointer_dx, 120, 800), snapped to 8
fn divider() -> WireProgram {
    let start = [
        node(3),
        Instr::new(Op::Rect, 0, 0, 0, RectField::W as u32),
        ins(Op::Store, 0, 1, 0),
    ];
    let moving = [
        ins(Op::Load, 0, 0, 0),                             // r0
        ins(Op::Input, InputKind::PointerDx as u16, 0, 0), // r1
        ins(Op::Add, 0, 1, 0),                              // r2
        konst(120.0),                                       // r3
        konst(800.0),                                       // r4
        ins(Op::Clamp, 2, 3, 4),                            // r5
        konst(8.0),                                         // r6
        ins(Op::Snap, 5, 6, 0),                             // r7
        node(3),                                            // r8
        ins(Op::SetSize, 8, 7, 0),
    ];
    program([&start, &moving, &[], &[]], &[Type::Num])
}

#[test]
fn the_divider_keeps_its_start_width_in_a_slot() {
    let p = divider();
    assert_eq!(validate(&p), Ok(()));
    let mut slots = Slots::new(&p);
    assert_eq!(effects(&p, Phase::Start, 0.0, &mut slots), []);
    for (dx, size) in [(-500.0, 120.0), (57.0, 360.0), (9000.0, 800.0)] {
        assert_eq!(effects(&p, Phase::Move, dx, &mut slots), [Effect::SetSize { node: 3, size }]);
    }
}

#[test]
fn guards_skip_effects_and_only_the_first_emit_counts() {
    let code = [
        Instr::new(Op::ConstBool, 0, 0, 0, 0),        // r0: false
        Instr::new(Op::ConstBool, 0, 0, 0, 1),        // r1: true
        ins(Op::Pressed, 0, 0, 0),                    // r2
        guarded(0, Instr::new(Op::Emit, NO_REG, NO_REG, NO_REG, 1)),
        guarded(1, Instr::new(Op::Emit, 2, 1, NO_REG, 2)),
        Instr::new(Op::Emit, NO_REG, NO_REG, NO_REG, 3),
    ];
    let p = program([&[], &[], &code, &[]], &[]);
    assert_eq!(validate(&p), Ok(()));
    let args = [Value::Node(Some(9)), Value::Bool(true), Value::None];
    assert_eq!(effects(&p, Phase::Release, 0.0, &mut Slots::new(&p)), [Effect::Emit { tag: 2, args }]);
}

#[test]
fn effects_without_a_node_are_dropped() {
    let code = [node(NO_NODE), ins(Op::Raise, 0, 0, 0), node(4), ins(Op::PreviewSwap, 2, 0, 0)];
    let p = on_move(&code);
    assert_eq!(validate(&p), Ok(()));
    assert_eq!(effects(&p, Phase::Move, 0.0, &mut Slots::new(&p)), []);
}

#[test]
fn numbers_stay_finite() {
    let code = [
        konst(f32::NAN),        // r0 -> 0
        konst(3e38),            // r1
        ins(Op::Mul, 1, 1, 0),  // r2: overflows -> 0
        ins(Op::Div, 1, 0, 0),  // r3: x / 0 -> 0
        konst(500.0),           // r4
        konst(100.0),           // r5
        ins(Op::Clamp, 0, 4, 5), // r6: inverted bounds -> 100
        node(1),
        ins(Op::Translate, 7, 2, 6),
    ];
    let p = on_move(&code);
    let out = effects(&p, Phase::Move, 0.0, &mut Slots::new(&p));
    assert_eq!(out, [Effect::Translate { node: 1, dx: 0.0, dy: 100.0 }]);
}

#[test]
fn rejects_bad_operands_and_types() {
    let bad = |code: &[Instr]| validate(&on_move(code)).unwrap_err();
    assert_eq!(bad(&[ins(Op::Neg, 0, 0, 0)]), Reject::BadOperand { pc: 0 }); // itself
    assert_eq!(bad(&[node(1), ins(Op::Neg, 0, 0, 0)]), Reject::Type { pc: 1 });
    assert_eq!(bad(&[konst(1.0), ins(Op::Raise, 0, 0, 0)]), Reject::Type { pc: 1 });
    assert_eq!(bad(&[node(1), ins(Op::Raise, 0, 0, 0), ins(Op::Exists, 1, 0, 0)]), Reject::Type { pc: 2 });
    assert_eq!(bad(&[ins(Op::Input, 99, 0, 0)]), Reject::BadOperand { pc: 0 });
    assert_eq!(bad(&[ins(Op::Load, 0, 0, 0)]), Reject::BadSlot);
    let mut unknown = konst(1.0);
    unknown.op = 200;
    assert_eq!(bad(&[unknown]), Reject::UnknownOp { pc: 0 });
}

#[test]
fn rejects_bad_guards_and_phases() {
    let bad = |code: &[Instr]| validate(&on_move(code)).unwrap_err();
    let truth = Instr::new(Op::ConstBool, 0, 0, 0, 1);
    assert_eq!(bad(&[truth, guarded(0, konst(1.0))]), Reject::BadGuard { pc: 1 });
    assert_eq!(bad(&[node(1), guarded(0, ins(Op::Raise, 0, 0, 0))]), Reject::BadGuard { pc: 1 });
    let emit = Instr::new(Op::Emit, NO_REG, NO_REG, NO_REG, 1);
    assert_eq!(bad(&[emit]), Reject::WrongPhase { pc: 0 });
    let raise = [node(1), ins(Op::Raise, 0, 0, 0)];
    let p = program([&[konst(0.0)], &[], &raise, &[]], &[]);
    assert_eq!(validate(&p), Err(Reject::WrongPhase { pc: 2 }));
}

#[test]
fn registers_do_not_cross_phases() {
    let p = program([&[konst(1.0)], &[ins(Op::Neg, 0, 0, 0)], &[], &[]], &[]);
    assert_eq!(validate(&p), Err(Reject::BadOperand { pc: 1 }));
}

#[test]
fn queries_and_length_are_capped() {
    let queries = vec![ins(Op::ContainerAt, 0, 0, 0); MAX_QUERIES + 1];
    let code: Vec<Instr> = std::iter::once(konst(0.0)).chain(queries).collect();
    assert_eq!(validate(&on_move(&code)), Err(Reject::TooManyQueries));

    let long = vec![konst(0.0); MAX_OPS];
    assert!(matches!(
        WireProgram::from_parts([&long, &long[..1], &[], &[]], &[]),
        Err(Reject::TooLong)
    ));
}

#[test]
fn wire_program_has_the_expected_size() {
    assert_eq!(std::mem::size_of::<Instr>(), 12);
    // phase lengths, slot count and types, instructions
    assert_eq!(std::mem::size_of::<WireProgram>(), 8 + 4 + 8 + MAX_OPS * 12);
}
