use super::{Op, Phase, Reject, Type};
use crate::caps::{MAX_OPS, MAX_SLOTS};
use bytemuck::{Pod, Zeroable};

pub const NO_GUARD: u8 = u8::MAX;
pub const NO_REG: u16 = u16::MAX; // an unused `Emit` operand
const _: () = assert!(MAX_OPS <= NO_GUARD as usize);

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
pub struct Instr {
    pub op: u8,
    pub guard: u8, // effects only: a Bool register that must be true, or NO_GUARD
    pub a: u16,
    pub b: u16,
    pub c: u16,
    pub imm: u32,
}

impl Instr {
    pub fn new(op: Op, a: u16, b: u16, c: u16, imm: u32) -> Instr {
        Instr { op: op as u8, guard: NO_GUARD, a, b, c, imm }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct WireProgram {
    pub phase_len: [u16; 4], // the phases follow each other in `instrs`, in `Phase` order
    pub n_slots: u8,
    pub _pad: [u8; 3],
    pub slot_types: [u8; MAX_SLOTS],
    pub instrs: [Instr; MAX_OPS],
}

impl WireProgram {
    pub fn from_parts(phases: [&[Instr]; 4], slots: &[Type]) -> Result<WireProgram, Reject> {
        if phases.iter().map(|p| p.len()).sum::<usize>() > MAX_OPS {
            return Err(Reject::TooLong);
        }
        if slots.len() > MAX_SLOTS {
            return Err(Reject::BadSlot);
        }
        let mut p: WireProgram = Zeroable::zeroed();
        let mut at = 0;
        for (i, code) in phases.into_iter().enumerate() {
            p.phase_len[i] = code.len() as u16;
            p.instrs[at..at + code.len()].copy_from_slice(code);
            at += code.len();
        }
        p.n_slots = slots.len() as u8;
        for (dst, &t) in p.slot_types.iter_mut().zip(slots) {
            *dst = t as u8;
        }
        Ok(p)
    }

    /// The instructions of one phase. In bounds even for a program that was not validated.
    pub fn phase(&self, phase: Phase) -> &[Instr] {
        let len = |i: usize| self.phase_len[i] as usize;
        let start = (0..phase as usize).map(len).sum::<usize>().min(MAX_OPS);
        &self.instrs[start..(start + len(phase as usize)).min(MAX_OPS)]
    }

    pub fn slot_types(&self) -> &[u8] {
        &self.slot_types[..(self.n_slots as usize).min(MAX_SLOTS)]
    }
}
