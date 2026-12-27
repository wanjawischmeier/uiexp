mod sym;
pub(crate) mod tape;

pub use sym::Sym;
use tape::{with_tape, Tape, TAPE};
use proto::program::{Instr, Op, Prop, RectField, NodeId, Reject, WireProgram, MAX_OUTPUTS, MAX_READS, MAX_STARTS};
use proto::program::Output;

/// The handle passed to the recording closure.
pub struct Gesture {
    _private: (),
}

impl Gesture {
    /// Run `f` once and return the recorded program. One recording per thread at a time.
    pub fn record(f: impl FnOnce(&Gesture)) -> Result<WireProgram, Reject> {
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                TAPE.with(|t| *t.borrow_mut() = None);
            }
        }
        TAPE.with(|t| {
            let mut b = t.borrow_mut();
            assert!(b.is_none(), "nested Gesture::record is not supported");
            *b = Some(Tape::new());
        });
        let _guard = Guard; // clears the tape even if `f` panics
        f(&Gesture { _private: () });
        let tape = TAPE.with(|t| t.borrow_mut().take()).expect("tape vanished");
        if tape.overflow {
            return Err(Reject::BadCounts);
        }
        WireProgram::from_parts(&tape.instrs, &tape.starts, &tape.reads, &tape.outputs)
    }

    fn input(&self, kind: proto::program::InputKind) -> Sym {
        with_tape(|t| t.push(Instr::new(Op::Input, kind as u16, 0, 0, 0.0)))
    }
    pub fn pointer_x(&self) -> Sym {
        self.input(proto::program::InputKind::PointerX)
    }
    pub fn pointer_y(&self) -> Sym {
        self.input(proto::program::InputKind::PointerY)
    }
    /// Pointer movement since the gesture started.
    pub fn pointer_dx(&self) -> Sym {
        self.input(proto::program::InputKind::PointerDx)
    }
    pub fn pointer_dy(&self) -> Sym {
        self.input(proto::program::InputKind::PointerDy)
    }
    pub fn time(&self) -> Sym {
        self.input(proto::program::InputKind::Time)
    }
    pub fn dt(&self) -> Sym {
        self.input(proto::program::InputKind::Dt)
    }

    /// Id of the node that was hit when the behavior started. Lets one behavior on a
    /// container serve every hit-testable descendant (delegation).
    pub fn hit_key(&self) -> Sym {
        self.input(proto::program::InputKind::HitKey)
    }

    /// A property's value at the moment the gesture started.
    pub fn start(&self, node: NodeId, prop: Prop) -> Sym {
        with_tape(|t| {
            let r = proto::program::PropRef::new(node, prop);
            let idx = match t.starts.iter().position(|s| s.node == r.node && s.prop == r.prop) {
                Some(i) => i,
                None if t.starts.len() >= MAX_STARTS => {
                    t.overflow = true;
                    0
                }
                None => {
                    t.starts.push(r);
                    t.starts.len() - 1
                }
            };
            t.push(Instr::new(Op::Start, idx as u16, 0, 0, 0.0))
        })
    }

    /// A node's rect field as solved in the previous frame.
    pub fn read(&self, node: NodeId, field: RectField) -> Sym {
        with_tape(|t| {
            let r = proto::program::RectRef::new(node, field);
            let idx = match t.reads.iter().position(|s| s.node == r.node && s.field == r.field) {
                Some(i) => i,
                None if t.reads.len() >= MAX_READS => {
                    t.overflow = true;
                    0
                }
                None => {
                    t.reads.push(r);
                    t.reads.len() - 1
                }
            };
            t.push(Instr::new(Op::Read, idx as u16, 0, 0, 0.0))
        })
    }

    pub fn konst(&self, v: f32) -> Sym {
        v.into()
    }

    /// Write a value to a node property every frame while the gesture is active.
    pub fn set(&self, node: NodeId, prop: Prop, value: impl Into<Sym>) {
        let v = value.into();
        with_tape(|t| {
            if t.outputs.len() >= MAX_OUTPUTS {
                t.overflow = true;
            } else {
                t.outputs.push(Output::new(proto::program::PropRef::new(node, prop), v.reg));
            }
        });
    }

    /// A state variable's value at the moment the gesture started (sticky overrides included).
    pub fn start_var(&self, var: u32) -> Sym {
        self.start(var, Prop::Var)
    }

    /// Write a state variable. Constant time, needs no lease (omit `.lease()` on the behavior).
    pub fn set_var(&self, var: u32, value: impl Into<Sym>) {
        self.set(var, Prop::Var, value)
    }
}

