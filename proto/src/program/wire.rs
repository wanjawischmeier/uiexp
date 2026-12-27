use super::{NodeId, Op, Prop, RectField, Reject};
use crate::caps::{MAX_OPS, MAX_OUTPUTS, MAX_READS, MAX_STARTS};
use bytemuck::{Pod, Zeroable};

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
