use super::{Op, WireProgram};
use crate::caps::MAX_OPS;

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
