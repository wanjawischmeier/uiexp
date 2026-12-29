use super::{InputKind, Op, Phase, RectField, Type, WireProgram, NO_GUARD, NO_REG};
use crate::caps::{MAX_OPS, MAX_QUERIES, MAX_SLOTS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    TooLong,
    TooManyQueries,
    BadSlot,
    SlotType,
    // `pc` indexes the whole instruction array
    UnknownOp { pc: usize },
    BadOperand { pc: usize },
    Type { pc: usize },
    BadGuard { pc: usize },
    WrongPhase { pc: usize },
}

/// Check a program from an untrusted app. It needs no scene: nodes that don't exist when
/// the program runs are simply none.
pub fn validate(p: &WireProgram) -> Result<(), Reject> {
    if p.phase_len.iter().map(|&n| n as usize).sum::<usize>() > MAX_OPS {
        return Err(Reject::TooLong);
    }
    if p.n_slots as usize > MAX_SLOTS || p.slot_types().iter().any(|&t| Type::from_u8(t).is_none()) {
        return Err(Reject::BadSlot);
    }
    let slot = |i: u16| p.slot_types().get(i as usize).and_then(|&t| Type::from_u8(t));

    let (mut base, mut queries) = (0, 0);
    for phase in Phase::ALL {
        let code = p.phase(phase);
        let mut types: [Option<Type>; MAX_OPS] = [None; MAX_OPS];
        for (i, ins) in code.iter().enumerate() {
            let pc = base + i;
            let op = Op::from_u8(ins.op).ok_or(Reject::UnknownOp { pc })?;
            if !op.allowed_in(phase) {
                return Err(Reject::WrongPhase { pc });
            }
            // the type of an operand, which must be an earlier result of this phase
            let reg = |r: u16| -> Result<Type, Reject> {
                if r as usize >= i {
                    return Err(Reject::BadOperand { pc });
                }
                types[r as usize].ok_or(Reject::Type { pc })
            };
            let want = |r: u16, t: Type| -> Result<(), Reject> {
                if reg(r)? == t { Ok(()) } else { Err(Reject::Type { pc }) }
            };

            for (r, &t) in [ins.a, ins.b, ins.c].into_iter().zip(op.operands()) {
                want(r, t)?;
            }
            let mut output = op.output();
            match op {
                Op::Input if InputKind::from_u16(ins.a).is_none() => return Err(Reject::BadOperand { pc }),
                Op::Rect if ins.imm > RectField::H as u32 => return Err(Reject::BadOperand { pc }),
                Op::Load => output = Some(slot(ins.a).ok_or(Reject::BadSlot)?),
                Op::Store => want(ins.b, slot(ins.a).ok_or(Reject::BadSlot)?)?,
                Op::Select => {
                    want(ins.a, Type::Bool)?;
                    let t = reg(ins.b)?;
                    want(ins.c, t)?;
                    output = Some(t);
                }
                Op::Emit => {
                    for r in [ins.a, ins.b, ins.c].into_iter().filter(|&r| r != NO_REG) {
                        reg(r)?;
                    }
                }
                _ => {}
            }
            if ins.guard != NO_GUARD && (!op.is_effect() || want(ins.guard as u16, Type::Bool).is_err()) {
                return Err(Reject::BadGuard { pc });
            }
            queries += usize::from(op.is_query());
            if queries > MAX_QUERIES {
                return Err(Reject::TooManyQueries);
            }
            types[i] = output;
        }
        base += code.len();
    }
    Ok(())
}
