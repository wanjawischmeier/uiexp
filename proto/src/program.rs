//! Recorded gesture programs: wire types, evaluator and validator.
//!
//! A program is a flat list of fixed-size instructions evaluated in one forward pass.
//! Operands that are registers must refer to *earlier* instructions, so a program is
//! acyclic and every evaluation costs exactly `n_instrs` steps. The daemon treats the
//! program as untrusted: `validate` runs once on arrival, and `eval` is additionally
//! written to never panic and never produce non-finite values, whatever the input.

use bytemuck::{Pod, Zeroable};

pub type NodeId = u32; // assigned by the app, stable across commits
pub const NO_NODE: NodeId = u32::MAX;

pub const MAX_OPS: usize = 64;
pub const MAX_STARTS: usize = 8;
pub const MAX_READS: usize = 8;
pub const MAX_OUTPUTS: usize = 8;

// ---------------------------------------------------------------------------------------
// Properties
// ---------------------------------------------------------------------------------------

/// Properties a program may write. Layout properties (0..=7) require a layout lease and
/// cause a relayout. Visibility and the visual properties (16..) are constant-time: they
/// are applied when the draw list is built and never reach Taffy.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prop {
    Width = 0,
    Height = 1,
    FlexBasis = 2,
    FlexGrow = 3,
    Gap = 4,
    Padding = 5,
    MinWidth = 6,
    MaxWidth = 7,
    Visibility = 8,
    // ---- visual only (shader inputs) ----
    ColorR = 16,
    ColorG = 17,
    ColorB = 18,
    ColorA = 19,
    BorderR = 20,
    BorderG = 21,
    BorderB = 22,
    BorderA = 23,
    BorderWidth = 24,
    Radius = 25,
    // ---- daemon-owned state variable; PropRef.node holds the variable id ----
    Var = 32,
}

impl Prop {
    pub fn from_u8(v: u8) -> Option<Prop> {
        Some(match v {
            0 => Prop::Width,
            1 => Prop::Height,
            2 => Prop::FlexBasis,
            3 => Prop::FlexGrow,
            4 => Prop::Gap,
            5 => Prop::Padding,
            6 => Prop::MinWidth,
            7 => Prop::MaxWidth,
            8 => Prop::Visibility,
            16 => Prop::ColorR,
            17 => Prop::ColorG,
            18 => Prop::ColorB,
            19 => Prop::ColorA,
            20 => Prop::BorderR,
            21 => Prop::BorderG,
            22 => Prop::BorderB,
            23 => Prop::BorderA,
            24 => Prop::BorderWidth,
            25 => Prop::Radius,
            32 => Prop::Var,
            _ => return None,
        })
    }

    /// Does writing this property change the layout? Visibility and visual props do not.
    pub fn affects_layout(self) -> bool {
        (self as u8) <= Prop::MaxWidth as u8
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RectField {
    X = 0,
    Y = 1,
    W = 2,
    H = 3,
}

impl RectField {
    pub fn from_u8(v: u8) -> Option<RectField> {
        Some(match v {
            0 => RectField::X,
            1 => RectField::Y,
            2 => RectField::W,
            3 => RectField::H,
            _ => return None,
        })
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct PropRef {
    pub node: NodeId,
    pub prop: u8,
    pub _pad: [u8; 3],
}

impl PropRef {
    pub fn new(node: NodeId, prop: Prop) -> PropRef {
        PropRef { node, prop: prop as u8, _pad: [0; 3] }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct RectRef {
    pub node: NodeId,
    pub field: u8,
    pub _pad: [u8; 3],
}

impl RectRef {
    pub fn new(node: NodeId, field: RectField) -> RectRef {
        RectRef { node, field: field as u8, _pad: [0; 3] }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct Output {
    pub target: PropRef,
    pub src: u16, // register holding the value to write
    pub _pad: [u8; 2],
}

impl Output {
    pub fn new(target: PropRef, src: u16) -> Output {
        Output { target, src, _pad: [0; 2] }
    }
}

// ---------------------------------------------------------------------------------------
// Instructions
// ---------------------------------------------------------------------------------------

/// The op subset implemented for the divider slice. Others (Select, Lerp, Spring, Track,
/// SlotAt, ...) are added later and are rejected as unknown until then.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Const = 0, // imm
    Input = 1, // a = InputKind
    Start = 2, // a = index into starts (value captured at activation)
    Read = 3,  // a = index into reads (last frame's solved layout)
    Add = 4,
    Sub = 5,
    Mul = 6,
    Div = 7, // x / 0 = 0
    Min = 8,
    Max = 9,
    Neg = 10,
    Abs = 11,
    Clamp = 12, // regs[a].max(regs[b]).min(regs[c]); never panics, lo > hi yields hi
    Snap = 13,  // round regs[a] to a multiple of regs[b]; b <= 0 leaves it unchanged
}

impl Op {
    pub fn from_u8(v: u8) -> Option<Op> {
        Some(match v {
            0 => Op::Const,
            1 => Op::Input,
            2 => Op::Start,
            3 => Op::Read,
            4 => Op::Add,
            5 => Op::Sub,
            6 => Op::Mul,
            7 => Op::Div,
            8 => Op::Min,
            9 => Op::Max,
            10 => Op::Neg,
            11 => Op::Abs,
            12 => Op::Clamp,
            13 => Op::Snap,
            _ => return None,
        })
    }

    /// How many of the operands a, b, c are *registers* (they are always the first n).
    fn reg_operands(self) -> usize {
        match self {
            Op::Const | Op::Input | Op::Start | Op::Read => 0,
            Op::Neg | Op::Abs => 1,
            Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Min | Op::Max | Op::Snap => 2,
            Op::Clamp => 3,
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    PointerX = 0,
    PointerY = 1,
    PointerDx = 2, // since gesture start
    PointerDy = 3,
    Time = 4, // seconds since activation
    Dt = 5,   // seconds since previous frame
    HitKey = 6, // id of the node hit at press (as f32), for delegated behaviors
}

pub const INPUT_KINDS: u16 = 7;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct Instr {
    pub op: u8,
    pub _pad: u8,
    pub a: u16,
    pub b: u16,
    pub c: u16,
    pub imm: f32,
}

impl Instr {
    pub fn new(op: Op, a: u16, b: u16, c: u16, imm: f32) -> Instr {
        Instr { op: op as u8, _pad: 0, a, b, c, imm }
    }
}

// ---------------------------------------------------------------------------------------
// Program (fixed-size wire form, so it can live directly in shared memory)
// ---------------------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct WireProgram {
    pub n_instrs: u32,
    pub n_starts: u32,
    pub n_reads: u32,
    pub n_outputs: u32,
    pub instrs: [Instr; MAX_OPS],
    pub starts: [PropRef; MAX_STARTS],
    pub reads: [RectRef; MAX_READS],
    pub outputs: [Output; MAX_OUTPUTS],
}

impl WireProgram {
    pub fn from_parts(
        instrs: &[Instr],
        starts: &[PropRef],
        reads: &[RectRef],
        outputs: &[Output],
    ) -> Result<WireProgram, Reject> {
        if instrs.len() > MAX_OPS
            || starts.len() > MAX_STARTS
            || reads.len() > MAX_READS
            || outputs.len() > MAX_OUTPUTS
        {
            return Err(Reject::BadCounts);
        }
        let mut p: WireProgram = Zeroable::zeroed();
        p.n_instrs = instrs.len() as u32;
        p.n_starts = starts.len() as u32;
        p.n_reads = reads.len() as u32;
        p.n_outputs = outputs.len() as u32;
        p.instrs[..instrs.len()].copy_from_slice(instrs);
        p.starts[..starts.len()].copy_from_slice(starts);
        p.reads[..reads.len()].copy_from_slice(reads);
        p.outputs[..outputs.len()].copy_from_slice(outputs);
        Ok(p)
    }

    pub fn instrs(&self) -> &[Instr] {
        &self.instrs[..(self.n_instrs as usize).min(MAX_OPS)]
    }
    pub fn starts(&self) -> &[PropRef] {
        &self.starts[..(self.n_starts as usize).min(MAX_STARTS)]
    }
    pub fn reads(&self) -> &[RectRef] {
        &self.reads[..(self.n_reads as usize).min(MAX_READS)]
    }
    pub fn outputs(&self) -> &[Output] {
        &self.outputs[..(self.n_outputs as usize).min(MAX_OUTPUTS)]
    }
}

// ---------------------------------------------------------------------------------------
// Evaluator
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
pub struct EvalInputs {
    pub pointer_x: f32,
    pub pointer_y: f32,
    pub pointer_dx: f32,
    pub pointer_dy: f32,
    pub time: f32,
    pub dt: f32,
    pub hit_key: f32,
}

/// Run the program once. `starts` holds the values captured at activation (one per
/// `p.starts()` entry), `reads` the current values of `p.reads()` (last frame's layout).
/// Afterwards `regs[output.src]` holds each output value. Never panics; every register
/// ends up finite.
pub fn eval(p: &WireProgram, inp: &EvalInputs, starts: &[f32], reads: &[f32], regs: &mut [f32; MAX_OPS]) {
    for (i, ins) in p.instrs().iter().enumerate() {
        let a = regs[ins.a as usize % MAX_OPS];
        let b = regs[ins.b as usize % MAX_OPS];
        let c = regs[ins.c as usize % MAX_OPS];
        let v = match Op::from_u8(ins.op) {
            Some(Op::Const) => ins.imm,
            Some(Op::Input) => match ins.a {
                0 => inp.pointer_x,
                1 => inp.pointer_y,
                2 => inp.pointer_dx,
                3 => inp.pointer_dy,
                4 => inp.time,
                5 => inp.dt,
                6 => inp.hit_key,
                _ => 0.0,
            },
            Some(Op::Start) => starts.get(ins.a as usize).copied().unwrap_or(0.0),
            Some(Op::Read) => reads.get(ins.a as usize).copied().unwrap_or(0.0),
            Some(Op::Add) => a + b,
            Some(Op::Sub) => a - b,
            Some(Op::Mul) => a * b,
            Some(Op::Div) => {
                if b == 0.0 {
                    0.0
                } else {
                    a / b
                }
            }
            Some(Op::Min) => a.min(b),
            Some(Op::Max) => a.max(b),
            Some(Op::Neg) => -a,
            Some(Op::Abs) => a.abs(),
            Some(Op::Clamp) => a.max(b).min(c),
            Some(Op::Snap) => {
                if b > 0.0 {
                    (a / b).round() * b
                } else {
                    a
                }
            }
            None => 0.0,
        };
        regs[i] = if v.is_finite() { v } else { 0.0 };
    }
}

// ---------------------------------------------------------------------------------------
// Validator
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    BadCounts,
    UnknownOp { pc: usize },
    ForwardRef { pc: usize },
    BadTable { pc: usize },
    BadInput { pc: usize },
    UnknownProp,
    UnknownField,
    BadOutputReg,
    OutsideScope(NodeId),
    UnknownVar(u32),
}

/// Check a program received from an untrusted app. `in_scope` answers whether a node may be
/// touched by this behavior (inside the lease island, not frozen by a cut).
pub fn validate(p: &WireProgram, in_scope: &dyn Fn(NodeId) -> bool) -> Result<(), Reject> {
    validate_vars(p, in_scope, &|_| false)
}

/// Like `validate`, plus `has_var`: whether a variable id is declared in the snapshot.
/// `Prop::Var` targets are checked against `has_var`, every other property against `in_scope`.
pub fn validate_vars(
    p: &WireProgram,
    in_scope: &dyn Fn(NodeId) -> bool,
    has_var: &dyn Fn(u32) -> bool,
) -> Result<(), Reject> {
    if p.n_instrs as usize > MAX_OPS
        || p.n_starts as usize > MAX_STARTS
        || p.n_reads as usize > MAX_READS
        || p.n_outputs as usize > MAX_OUTPUTS
        || p.n_outputs == 0
    {
        return Err(Reject::BadCounts);
    }

    let check_target = |t: &PropRef| -> Result<(), Reject> {
        match Prop::from_u8(t.prop).ok_or(Reject::UnknownProp)? {
            Prop::Var if !has_var(t.node) => Err(Reject::UnknownVar(t.node)),
            Prop::Var => Ok(()),
            _ if !in_scope(t.node) => Err(Reject::OutsideScope(t.node)),
            _ => Ok(()),
        }
    };

    for s in p.starts() {
        check_target(s)?;
    }
    for r in p.reads() {
        RectField::from_u8(r.field).ok_or(Reject::UnknownField)?;
        if !in_scope(r.node) {
            return Err(Reject::OutsideScope(r.node));
        }
    }

    for (pc, ins) in p.instrs().iter().enumerate() {
        let op = Op::from_u8(ins.op).ok_or(Reject::UnknownOp { pc })?;
        let regs = [ins.a, ins.b, ins.c];
        for &r in regs.iter().take(op.reg_operands()) {
            if r as usize >= pc {
                return Err(Reject::ForwardRef { pc });
            }
        }
        match op {
            Op::Input if ins.a >= INPUT_KINDS => return Err(Reject::BadInput { pc }),
            Op::Start if ins.a as usize >= p.n_starts as usize => return Err(Reject::BadTable { pc }),
            Op::Read if ins.a as usize >= p.n_reads as usize => return Err(Reject::BadTable { pc }),
            _ => {}
        }
    }

    for o in p.outputs() {
        check_target(&o.target)?;
        if o.src as usize >= p.n_instrs as usize {
            return Err(Reject::BadOutputReg);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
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
}
