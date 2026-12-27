use super::Sym;
use proto::program::{Instr, Op, Output, MAX_OPS};
use std::cell::RefCell;

pub(crate) struct Tape {
    pub(crate) instrs: Vec<Instr>,
    pub(crate) starts: Vec<proto::program::PropRef>,
    pub(crate) reads: Vec<proto::program::RectRef>,
    pub(crate) outputs: Vec<Output>,
    pub(crate) consts: Vec<(u32, u16)>,
    pub(crate) overflow: bool,
}

impl Tape {
    pub(crate) fn new() -> Tape {
        Tape { instrs: vec![], starts: vec![], reads: vec![], outputs: vec![], consts: vec![], overflow: false }
    }
    pub(crate) fn push(&mut self, i: Instr) -> Sym {
        if self.instrs.len() >= MAX_OPS {
            self.overflow = true;
            return Sym { reg: 0 };
        }
        self.instrs.push(i);
        Sym { reg: (self.instrs.len() - 1) as u16 }
    }
    pub(crate) fn konst(&mut self, v: f32) -> Sym {
        let bits = v.to_bits();
        if let Some(&(_, reg)) = self.consts.iter().find(|(b, _)| *b == bits) {
            return Sym { reg };
        }
        let s = self.push(Instr::new(Op::Const, 0, 0, 0, v));
        if !self.overflow {
            self.consts.push((bits, s.reg));
        }
        s
    }
    pub(crate) fn bin(&mut self, op: Op, a: Sym, b: Sym) -> Sym {
        self.push(Instr::new(op, a.reg, b.reg, 0, 0.0))
    }
}

thread_local! {
    pub(crate) static TAPE: RefCell<Option<Tape>> = const { RefCell::new(None) };
}

pub(crate) fn with_tape<R>(f: impl FnOnce(&mut Tape) -> R) -> R {
    TAPE.with(|t| {
        let mut b = t.borrow_mut();
        f(b.as_mut().expect("Sym used outside Gesture::record"))
    })
}

impl From<f32> for Sym {
    fn from(v: f32) -> Sym {
        with_tape(|t| t.konst(v))
    }
}

