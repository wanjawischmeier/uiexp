use super::{NodeId, Op, Prop, PropRef, RectField, WireProgram, INPUT_KINDS};
use crate::caps::{MAX_OPS, MAX_OUTPUTS, MAX_READS, MAX_STARTS};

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
