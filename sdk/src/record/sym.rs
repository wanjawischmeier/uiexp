use super::tape::with_tape;
use proto::program::{Instr, Op};
use std::ops::{Add, Div, Mul, Neg, Sub};

/// A placeholder for a number that only exists on the daemon, per frame.
///
/// It deliberately implements no comparison traits, so `if a < b` is a compile error.
/// Use `min`, `max`, `clamp` and `snap` instead.
///
/// ```compile_fail
/// use sdk::Sym;
/// fn f(a: Sym, b: Sym) -> bool { a < b }
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Sym {
    pub(crate) reg: u16,
}

macro_rules! binop {
    ($Trait:ident, $method:ident, $op:expr) => {
        impl $Trait<Sym> for Sym {
            type Output = Sym;
            fn $method(self, rhs: Sym) -> Sym {
                with_tape(|t| t.bin($op, self, rhs))
            }
        }
        impl $Trait<f32> for Sym {
            type Output = Sym;
            fn $method(self, rhs: f32) -> Sym {
                with_tape(|t| {
                    let r = t.konst(rhs);
                    t.bin($op, self, r)
                })
            }
        }
        impl $Trait<Sym> for f32 {
            type Output = Sym;
            fn $method(self, rhs: Sym) -> Sym {
                with_tape(|t| {
                    let l = t.konst(self);
                    t.bin($op, l, rhs)
                })
            }
        }
    };
}
binop!(Add, add, Op::Add);
binop!(Sub, sub, Op::Sub);
binop!(Mul, mul, Op::Mul);
binop!(Div, div, Op::Div);

impl Neg for Sym {
    type Output = Sym;
    fn neg(self) -> Sym {
        with_tape(|t| t.push(Instr::new(Op::Neg, self.reg, 0, 0, 0.0)))
    }
}

impl Sym {
    /// `max(lo).min(hi)`; inverted bounds yield `hi`, never a panic.
    pub fn clamp(self, lo: impl Into<Sym>, hi: impl Into<Sym>) -> Sym {
        let (lo, hi) = (lo.into(), hi.into());
        with_tape(|t| t.push(Instr::new(Op::Clamp, self.reg, lo.reg, hi.reg, 0.0)))
    }
    /// Round to the nearest multiple of `step` (a step <= 0 leaves the value unchanged).
    pub fn snap(self, step: impl Into<Sym>) -> Sym {
        let step = step.into();
        with_tape(|t| t.bin(Op::Snap, self, step))
    }
    pub fn min(self, o: impl Into<Sym>) -> Sym {
        let o = o.into();
        with_tape(|t| t.bin(Op::Min, self, o))
    }
    pub fn max(self, o: impl Into<Sym>) -> Sym {
        let o = o.into();
        with_tape(|t| t.bin(Op::Max, self, o))
    }
    pub fn abs(self) -> Sym {
        with_tape(|t| t.push(Instr::new(Op::Abs, self.reg, 0, 0, 0.0)))
    }
}

