//! Placeholders for values that only exist in renderd, when the program runs.
//!
//! They deliberately implement no comparison traits, so `if a < b` is a compile error. Use
//! `lt`, `eq`, `select` and `when`.
//!
//! ```compile_fail
//! use sdk::Num;
//! fn f(a: Num, b: Num) -> bool { a < b }
//! ```

use super::tape::{emit, with_tape};
pub use super::tape::Reg;
use proto::program::{NodeId, Op, Side, Type, NO_NODE};
use std::{
    marker::PhantomData,
    ops::{Add, BitAnd, BitOr, Div, Mul, Neg, Not, Sub},
};

mod sealed {
    pub trait Sealed: Copy {
        fn from_reg(r: super::Reg) -> Self;
        fn reg(self) -> super::Reg;
    }
}

/// `Num`, `Bool` or `Node`.
pub trait Handle: sealed::Sealed {
    const TYPE: Type;
}

macro_rules! handle {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug)]
        pub struct $name(Reg);

        impl sealed::Sealed for $name {
            fn from_reg(r: Reg) -> Self {
                $name(r)
            }
            fn reg(self) -> Reg {
                self.0
            }
        }

        impl Handle for $name {
            const TYPE: Type = Type::$name;
        }
    };
}
handle!(Num);
handle!(Bool);
handle!(Node);

pub(crate) fn apply<T: Handle>(op: Op, operands: &[Reg], imm: u32) -> T {
    T::from_reg(emit(op, operands, imm))
}

pub(crate) fn of<T: Handle>(r: Reg) -> T {
    T::from_reg(r)
}

pub(crate) fn reg(v: impl Handle) -> Reg {
    sealed::Sealed::reg(v)
}

fn konst<T: Handle>(op: Op, imm: u32) -> T {
    T::from_reg(with_tape(|t| t.konst(op, imm)))
}

impl From<f32> for Num {
    fn from(v: f32) -> Num {
        konst(Op::Const, v.to_bits())
    }
}

impl From<Side> for Num {
    fn from(v: Side) -> Num {
        (v as u8 as f32).into()
    }
}

impl From<bool> for Bool {
    fn from(v: bool) -> Bool {
        konst(Op::ConstBool, v as u32)
    }
}

impl From<NodeId> for Node {
    fn from(id: NodeId) -> Node {
        konst(Op::ConstNode, id)
    }
}

macro_rules! binop {
    ($Trait:ident, $method:ident, $op:expr) => {
        impl $Trait<Num> for Num {
            type Output = Num;
            fn $method(self, rhs: Num) -> Num {
                apply($op, &[self.0, rhs.0], 0)
            }
        }
        impl $Trait<f32> for Num {
            type Output = Num;
            fn $method(self, rhs: f32) -> Num {
                apply($op, &[self.0, Num::from(rhs).0], 0)
            }
        }
        impl $Trait<Num> for f32 {
            type Output = Num;
            fn $method(self, rhs: Num) -> Num {
                apply($op, &[Num::from(self).0, rhs.0], 0)
            }
        }
    };
}
binop!(Add, add, Op::Add);
binop!(Sub, sub, Op::Sub);
binop!(Mul, mul, Op::Mul);
binop!(Div, div, Op::Div);

impl Neg for Num {
    type Output = Num;
    fn neg(self) -> Num {
        apply(Op::Neg, &[self.0], 0)
    }
}

impl Num {
    fn with<T: Handle>(self, op: Op, other: impl Into<Num>) -> T {
        apply(op, &[self.0, other.into().0], 0)
    }

    /// `max(lo).min(hi)`; inverted bounds yield `hi`.
    pub fn clamp(self, lo: impl Into<Num>, hi: impl Into<Num>) -> Num {
        apply(Op::Clamp, &[self.0, lo.into().0, hi.into().0], 0)
    }
    /// Round to the nearest multiple of `step` (a step <= 0 leaves the value unchanged).
    pub fn snap(self, step: impl Into<Num>) -> Num {
        self.with(Op::Snap, step)
    }
    pub fn min(self, o: impl Into<Num>) -> Num {
        self.with(Op::Min, o)
    }
    pub fn max(self, o: impl Into<Num>) -> Num {
        self.with(Op::Max, o)
    }
    pub fn abs(self) -> Num {
        apply(Op::Abs, &[self.0], 0)
    }

    pub fn lt(self, o: impl Into<Num>) -> Bool {
        self.with(Op::Lt, o)
    }
    pub fn le(self, o: impl Into<Num>) -> Bool {
        self.with(Op::Le, o)
    }
    pub fn gt(self, o: impl Into<Num>) -> Bool {
        let o: Num = o.into();
        o.lt(self)
    }
    pub fn ge(self, o: impl Into<Num>) -> Bool {
        let o: Num = o.into();
        o.le(self)
    }
    pub fn eq(self, o: impl Into<Num>) -> Bool {
        self.with(Op::Eq, o)
    }
    pub fn ne(self, o: impl Into<Num>) -> Bool {
        self.with(Op::Ne, o)
    }
}

impl Node {
    pub fn exists(self) -> Bool {
        apply(Op::Exists, &[self.0], 0)
    }
    pub fn eq(self, o: impl Into<Node>) -> Bool {
        apply(Op::NodeEq, &[self.0, o.into().0], 0)
    }
    pub fn ne(self, o: impl Into<Node>) -> Bool {
        apply(Op::NodeNe, &[self.0, o.into().0], 0)
    }
}

impl Bool {
    pub fn select<T: Handle>(self, then: T, otherwise: impl Into<T>) -> T {
        let otherwise: T = otherwise.into();
        apply(Op::Select, &[self.0, reg(then), reg(otherwise)], 0)
    }
}

impl BitAnd for Bool {
    type Output = Bool;
    fn bitand(self, o: Bool) -> Bool {
        apply(Op::And, &[self.0, o.0], 0)
    }
}

impl BitOr for Bool {
    type Output = Bool;
    fn bitor(self, o: Bool) -> Bool {
        apply(Op::Or, &[self.0, o.0], 0)
    }
}

impl Not for Bool {
    type Output = Bool;
    fn not(self) -> Bool {
        apply(Op::Not, &[self.0], 0)
    }
}

/// A value the behaviour keeps between frames and phases. Every slot starts as zero, false
/// or no node, and holds one type throughout a behaviour.
#[derive(Clone, Copy, Debug)]
pub struct Slot<T: Handle> {
    pub(crate) index: u8,
    of: PhantomData<T>,
}

impl<T: Handle> Slot<T> {
    /// `index` is below `MAX_SLOTS`.
    pub const fn new(index: u8) -> Slot<T> {
        Slot { index, of: PhantomData }
    }
}

/// No node.
pub(crate) fn none() -> Node {
    NO_NODE.into()
}
