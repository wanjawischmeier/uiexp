use super::*;

const LEFT: NodeId = 5;

/// width = snap(clamp(start(LEFT.width) + pointer_dx, 120, 800), 8)
fn divider_program() -> WireProgram {
    let instrs = [
        Instr::new(Op::Input, InputKind::PointerDx as u16, 0, 0, 0.0), // r0
        Instr::new(Op::Start, 0, 0, 0, 0.0),                           // r1
        Instr::new(Op::Add, 1, 0, 0, 0.0),                             // r2
        Instr::new(Op::Const, 0, 0, 0, 120.0),                         // r3
        Instr::new(Op::Const, 0, 0, 0, 800.0),                         // r4
        Instr::new(Op::Clamp, 2, 3, 4, 0.0),                           // r5
        Instr::new(Op::Const, 0, 0, 0, 8.0),                           // r6
        Instr::new(Op::Snap, 5, 6, 0, 0.0),                            // r7
    ];
    WireProgram::from_parts(
        &instrs,
        &[PropRef::new(LEFT, Prop::Width)],
        &[],
        &[Output::new(PropRef::new(LEFT, Prop::Width), 7)],
    )
    .unwrap()
}

fn run(p: &WireProgram, dx: f32, start: f32) -> f32 {
    let mut regs = [0.0f32; MAX_OPS];
    let inp = EvalInputs { pointer_dx: dx, ..Default::default() };
    eval(p, &inp, &[start], &[], &mut regs);
    regs[p.outputs()[0].src as usize]
}

#[test]
fn divider_clamps_and_snaps() {
    let p = divider_program();
    assert_eq!(run(&p, -500.0, 300.0), 120.0); // clamped to the minimum
    assert_eq!(run(&p, 57.0, 300.0), 360.0); // 357 snaps to the nearest multiple of 8
    assert_eq!(run(&p, 9000.0, 300.0), 800.0); // clamped to the maximum
}

#[test]
fn divider_validates() {
    let p = divider_program();
    assert_eq!(validate(&p, &|n| n == LEFT), Ok(()));
}

#[test]
fn rejects_node_outside_scope() {
    let p = divider_program();
    assert_eq!(validate(&p, &|_| false), Err(Reject::OutsideScope(LEFT)));
}

#[test]
fn var_outputs_need_a_declared_var() {
    let out = Output::new(PropRef::new(7, Prop::Var), 0);
    let p = WireProgram::from_parts(&[Instr::new(Op::Const, 0, 0, 0, 1.0)], &[], &[], &[out]).unwrap();
    assert_eq!(validate_vars(&p, &|_| false, &|_| false), Err(Reject::UnknownVar(7)));
    assert_eq!(validate_vars(&p, &|_| false, &|id| id == 7), Ok(()));
}

#[test]
fn rejects_forward_and_self_reference() {
    let instrs = [Instr::new(Op::Add, 0, 0, 0, 0.0)]; // refers to itself
    let p = WireProgram::from_parts(
        &instrs,
        &[],
        &[],
        &[Output::new(PropRef::new(LEFT, Prop::Width), 0)],
    )
    .unwrap();
    assert_eq!(validate(&p, &|_| true), Err(Reject::ForwardRef { pc: 0 }));
}

#[test]
fn rejects_unknown_op_bad_table_bad_input_bad_output() {
    let out = [Output::new(PropRef::new(LEFT, Prop::Width), 0)];
    let mk = |i: Instr| WireProgram::from_parts(&[i], &[], &[], &out).unwrap();

    let mut bad_op = Instr::new(Op::Const, 0, 0, 0, 1.0);
    bad_op.op = 200;
    assert_eq!(validate(&mk(bad_op), &|_| true), Err(Reject::UnknownOp { pc: 0 }));
    assert_eq!(
        validate(&mk(Instr::new(Op::Start, 0, 0, 0, 0.0)), &|_| true),
        Err(Reject::BadTable { pc: 0 })
    );
    assert_eq!(
        validate(&mk(Instr::new(Op::Input, 99, 0, 0, 0.0)), &|_| true),
        Err(Reject::BadInput { pc: 0 })
    );

    let p = WireProgram::from_parts(
        &[Instr::new(Op::Const, 0, 0, 0, 1.0)],
        &[],
        &[],
        &[Output::new(PropRef::new(LEFT, Prop::Width), 3)],
    )
    .unwrap();
    assert_eq!(validate(&p, &|_| true), Err(Reject::BadOutputReg));
}

#[test]
fn rejects_visual_props_and_empty_outputs() {
    let mut out = Output::new(PropRef::new(LEFT, Prop::Width), 0);
    out.target.prop = 200; // not a known property
    let p = WireProgram::from_parts(&[Instr::new(Op::Const, 0, 0, 0, 1.0)], &[], &[], &[out]).unwrap();
    assert_eq!(validate(&p, &|_| true), Err(Reject::UnknownProp));

    let p = WireProgram::from_parts(&[Instr::new(Op::Const, 0, 0, 0, 1.0)], &[], &[], &[]).unwrap();
    assert_eq!(validate(&p, &|_| true), Err(Reject::BadCounts));
}

#[test]
fn rejects_oversized_programs() {
    let too_many = vec![Instr::new(Op::Const, 0, 0, 0, 0.0); MAX_OPS + 1];
    assert!(matches!(WireProgram::from_parts(&too_many, &[], &[], &[]), Err(Reject::BadCounts)));
}

#[test]
fn eval_never_panics_or_goes_non_finite() {
    let instrs = [
        Instr::new(Op::Const, 0, 0, 0, 500.0),   // r0
        Instr::new(Op::Const, 0, 0, 0, 100.0),   // r1
        Instr::new(Op::Clamp, 0, 0, 1, 0.0),     // r2: lo=500 > hi=100 => 100, no panic
        Instr::new(Op::Const, 0, 0, 0, 0.0),     // r3
        Instr::new(Op::Div, 0, 3, 0, 0.0),       // r4: x / 0 => 0
        Instr::new(Op::Input, 0, 0, 0, 0.0),     // r5: pointer_x = NaN, stored as 0
        Instr::new(Op::Add, 5, 0, 0, 0.0),       // r6: 0 + 500 (proves r5 was sanitized)
        Instr::new(Op::Input, 1, 0, 0, 0.0),     // r7: pointer_y = +inf, stored as 0
        Instr::new(Op::Const, 0, 0, 0, 3e38),    // r8
        Instr::new(Op::Mul, 8, 8, 0, 0.0),       // r9: overflows to inf, stored as 0
        Instr::new(Op::Add, 9, 0, 0, 0.0),       // r10: 0 + 500
    ];
    let p = WireProgram::from_parts(&instrs, &[], &[], &[]).unwrap();
    let mut regs = [1.0f32; MAX_OPS];
    let inp = EvalInputs { pointer_x: f32::NAN, pointer_y: f32::INFINITY, ..Default::default() };
    eval(&p, &inp, &[], &[], &mut regs);
    assert_eq!(regs[2], 100.0);
    assert_eq!(regs[4], 0.0);
    assert_eq!(regs[5], 0.0);
    assert_eq!(regs[6], 500.0);
    assert_eq!(regs[7], 0.0);
    assert_eq!(regs[9], 0.0);
    assert_eq!(regs[10], 500.0);
    assert!(regs.iter().all(|v| v.is_finite()));
}

#[test]
fn snap_with_non_positive_step_is_identity() {
    let instrs = [
        Instr::new(Op::Const, 0, 0, 0, 13.7),
        Instr::new(Op::Const, 0, 0, 0, 0.0),
        Instr::new(Op::Snap, 0, 1, 0, 0.0),
    ];
    let p = WireProgram::from_parts(&instrs, &[], &[], &[]).unwrap();
    let mut regs = [0.0f32; MAX_OPS];
    eval(&p, &EvalInputs::default(), &[], &[], &mut regs);
    assert_eq!(regs[2], 13.7);
}

#[test]
fn hit_key_input_is_readable() {
    let p = WireProgram::from_parts(
        &[Instr::new(Op::Input, InputKind::HitKey as u16, 0, 0, 0.0)],
        &[],
        &[],
        &[],
    )
    .unwrap();
    let mut regs = [0.0f32; MAX_OPS];
    eval(&p, &EvalInputs { hit_key: 42.0, ..Default::default() }, &[], &[], &mut regs);
    assert_eq!(regs[0], 42.0);
}

#[test]
fn wire_program_has_the_expected_size() {
    // 4 counts + 64 instrs (12 B) + 8 starts (8 B) + 8 reads (8 B) + 8 outputs (12 B)
    assert_eq!(std::mem::size_of::<WireProgram>(), 16 + 768 + 64 + 64 + 96);
}
