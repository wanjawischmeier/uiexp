use proto::program::{Instr, Op, Reject, Type, MAX_OPS, MAX_SLOTS};
use std::{
    cell::RefCell,
    sync::atomic::{AtomicU32, Ordering},
};

/// A recorded value: its register, and the recording it belongs to.
#[derive(Clone, Copy, Debug)]
pub struct Reg {
    pub(crate) index: u16,
    pub(crate) recording: u32,
}

pub(crate) type SlotTypes = [Option<Type>; MAX_SLOTS];

pub(crate) struct Tape {
    recording: u32,
    pub(crate) code: Vec<Instr>,
    pub(crate) slots: SlotTypes,
    pub(crate) error: Option<Reject>,
}

thread_local! {
    static TAPE: RefCell<Option<Tape>> = const { RefCell::new(None) };
}

/// Run `f` with an empty tape for one phase. One recording per thread at a time.
pub(crate) fn record(slots: SlotTypes, f: impl FnOnce()) -> Tape {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            TAPE.with(|t| *t.borrow_mut() = None);
        }
    }
    let recording = NEXT.fetch_add(1, Ordering::Relaxed);
    TAPE.with(|t| {
        let mut tape = t.borrow_mut();
        assert!(tape.is_none(), "nested recording is not supported");
        *tape = Some(Tape { recording, code: Vec::new(), slots, error: None });
    });
    let _clear = Clear; // also if `f` panics
    f();
    TAPE.with(|t| t.borrow_mut().take()).expect("tape vanished")
}

impl Tape {
    /// The register number of `r`, which must come from this recording.
    pub(crate) fn operand(&self, r: Reg) -> u16 {
        assert!(r.recording == self.recording, "value used outside the phase that recorded it");
        r.index
    }

    pub(crate) fn push(&mut self, i: Instr) -> Reg {
        if self.code.len() >= MAX_OPS {
            self.error.get_or_insert(Reject::TooLong);
            return Reg { index: 0, recording: self.recording };
        }
        self.code.push(i);
        Reg { index: (self.code.len() - 1) as u16, recording: self.recording }
    }

    /// Like `push`, but equal constants share one register.
    pub(crate) fn konst(&mut self, op: Op, imm: u32) -> Reg {
        match self.code.iter().position(|i| i.op == op as u8 && i.imm == imm) {
            Some(i) => Reg { index: i as u16, recording: self.recording },
            None => self.push(Instr::new(op, 0, 0, 0, imm)),
        }
    }

    /// Declare that the slot holds values of type `t`.
    pub(crate) fn slot(&mut self, index: u8, t: Type) -> u16 {
        match self.slots.get_mut(index as usize) {
            None => {
                self.error.get_or_insert(Reject::BadSlot);
                0
            }
            Some(slot) => {
                if *slot.get_or_insert(t) != t {
                    self.error.get_or_insert(Reject::SlotType);
                }
                index as u16
            }
        }
    }
}

pub(crate) fn with_tape<R>(f: impl FnOnce(&mut Tape) -> R) -> R {
    TAPE.with(|t| {
        let mut tape = t.borrow_mut();
        f(tape.as_mut().expect("value used outside a recording phase"))
    })
}

/// Append an instruction without guard whose operands are recorded values.
pub(crate) fn emit(op: Op, operands: &[Reg], imm: u32) -> Reg {
    with_tape(|t| {
        let mut r = [0u16; 3];
        for (dst, &src) in r.iter_mut().zip(operands) {
            *dst = t.operand(src);
        }
        t.push(Instr::new(op, r[0], r[1], r[2], imm))
    })
}
