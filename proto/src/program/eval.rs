use super::{InputKind, NodeId, Op, Phase, Side, Type, WireProgram, NO_GUARD, NO_NODE, NO_REG};
use crate::caps::{MAX_OPS, MAX_SIZE, MAX_SLOTS};

/// What a program can see. Nodes that don't exist answer none or false.
pub trait Host {
    fn input(&self, kind: InputKind) -> f32;
    fn pressed(&self) -> Option<NodeId>;
    fn rect(&self, node: NodeId) -> Option<[f32; 4]>; // x, y, w, h on screen
    fn visible(&self, node: NodeId) -> bool;
    fn prev_sibling(&self, node: NodeId) -> Option<NodeId>;
    fn child_at(&self, container: NodeId, x: f32, y: f32) -> Option<NodeId>;
    fn container_at(&self, x: f32, y: f32, tag: u32) -> Option<NodeId>;
    fn over(&self, node: NodeId) -> bool;
    fn side_of(&self, over: NodeId, card: NodeId) -> Side;
    fn can_instantiate(&self, template: NodeId) -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value {
    None, // no result
    Num(f32),
    Bool(bool),
    Node(Option<NodeId>),
}

impl Value {
    fn finite(v: f32) -> Value {
        Value::Num(if v.is_finite() { v } else { 0.0 })
    }

    pub fn num(self) -> f32 {
        match self {
            Value::Num(v) => v,
            _ => 0.0,
        }
    }

    pub fn bool(self) -> bool {
        matches!(self, Value::Bool(true))
    }

    pub fn node(self) -> Option<NodeId> {
        match self {
            Value::Node(n) => n,
            _ => None,
        }
    }
}

/// What a program wants changed. Effects without a target node are not produced.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Effect {
    Translate { node: NodeId, dx: f32, dy: f32 },
    Raise { node: NodeId },
    SetColor { node: NodeId, rgba: [u8; 4] },
    SetBorderColor { node: NodeId, rgba: [u8; 4] },
    SetVisible { node: NodeId, visible: bool },
    SetSize { node: NodeId, size: f32 },
    PreviewMove { node: NodeId, anchor: NodeId, side: Side },
    PreviewSwap { a: NodeId, b: NodeId },
    PreviewRemove { node: NodeId },
    Instantiate { template: NodeId, parent: NodeId, before: Option<NodeId> },
    Emit { tag: u32, args: [Value; 3] },
}

/// The values a behaviour keeps between frames and phases.
#[derive(Clone, Copy, Debug)]
pub struct Slots(pub [Value; MAX_SLOTS]);

impl Slots {
    /// Zero, false and no node.
    pub fn new(p: &WireProgram) -> Slots {
        let mut slots = [Value::None; MAX_SLOTS];
        for (slot, &t) in slots.iter_mut().zip(p.slot_types()) {
            *slot = match Type::from_u8(t) {
                Some(Type::Num) => Value::Num(0.0),
                Some(Type::Bool) => Value::Bool(false),
                Some(Type::Node) => Value::Node(None),
                None => Value::None,
            };
        }
        Slots(slots)
    }
}

/// Run one phase. Numbers are always finite and nothing panics, whatever the program. At
/// most one `Emit` is produced: the first one whose guard holds.
pub fn run(p: &WireProgram, phase: Phase, host: &impl Host, slots: &mut Slots, mut effect: impl FnMut(Effect)) {
    let mut regs = [Value::None; MAX_OPS];
    let mut emitted = false;
    for (i, ins) in p.phase(phase).iter().enumerate() {
        let Some(op) = Op::from_u8(ins.op) else { continue };
        if ins.guard != NO_GUARD && !regs[ins.guard as usize % MAX_OPS].bool() {
            continue;
        }
        let [a, b, c] = [ins.a, ins.b, ins.c].map(|r| regs[r as usize % MAX_OPS]);
        let (x, y, z) = (a.num(), b.num(), c.num());
        let num = Value::finite;
        regs[i] = match op {
            Op::Const => num(f32::from_bits(ins.imm)),
            Op::ConstBool => Value::Bool(ins.imm != 0),
            Op::ConstNode => Value::Node((ins.imm != NO_NODE).then_some(ins.imm)),
            Op::Input => num(InputKind::from_u16(ins.a).map_or(0.0, |k| host.input(k))),
            Op::Pressed => Value::Node(host.pressed()),
            Op::Load => slots.0[ins.a as usize % MAX_SLOTS],

            Op::Add => num(x + y),
            Op::Sub => num(x - y),
            Op::Mul => num(x * y),
            Op::Div => num(if y == 0.0 { 0.0 } else { x / y }),
            Op::Min => num(x.min(y)),
            Op::Max => num(x.max(y)),
            Op::Neg => num(-x),
            Op::Abs => num(x.abs()),
            Op::Clamp => num(x.max(y).min(z)), // never panics, unlike f32::clamp
            Op::Snap => num(if y > 0.0 { (x / y).round() * y } else { x }),

            Op::Lt => Value::Bool(x < y),
            Op::Le => Value::Bool(x <= y),
            Op::Eq => Value::Bool(x == y),
            Op::Ne => Value::Bool(x != y),
            Op::NodeEq => Value::Bool(a.node() == b.node()),
            Op::NodeNe => Value::Bool(a.node() != b.node()),
            Op::Exists => Value::Bool(a.node().is_some()),
            Op::And => Value::Bool(a.bool() && b.bool()),
            Op::Or => Value::Bool(a.bool() || b.bool()),
            Op::Not => Value::Bool(!a.bool()),
            Op::Select => {
                if a.bool() {
                    b
                } else {
                    c
                }
            }

            Op::Rect => num(a.node().and_then(|n| host.rect(n)).map_or(0.0, |r| r[ins.imm as usize % 4])),
            Op::Visible => Value::Bool(a.node().is_some_and(|n| host.visible(n))),
            Op::PrevSibling => Value::Node(a.node().and_then(|n| host.prev_sibling(n))),
            Op::ChildAt => Value::Node(a.node().and_then(|n| host.child_at(n, y, z))),
            Op::ContainerAt => Value::Node(host.container_at(x, y, ins.imm)),
            Op::Over => Value::Bool(a.node().is_some_and(|n| host.over(n))),
            Op::SideOf => {
                let side = a.node().zip(b.node()).map_or(Side::Before, |(over, card)| host.side_of(over, card));
                num(side as u8 as f32)
            }

            Op::CanInstantiate => Value::Bool(a.node().is_some_and(|n| host.can_instantiate(n))),

            Op::Store => {
                slots.0[ins.a as usize % MAX_SLOTS] = b;
                Value::None
            }
            Op::Emit => {
                if !emitted {
                    let args = [ins.a, ins.b, ins.c].map(|r| {
                        if r == NO_REG { Value::None } else { regs[r as usize % MAX_OPS] }
                    });
                    effect(Effect::Emit { tag: ins.imm, args });
                    emitted = true;
                }
                Value::None
            }
            _ => {
                let rgba = ins.imm.to_le_bytes();
                let wanted = a.node().and_then(|node| -> Option<Effect> {
                    Some(match op {
                        Op::Translate => Effect::Translate { node, dx: y, dy: z },
                        Op::Raise => Effect::Raise { node },
                        Op::SetColor => Effect::SetColor { node, rgba },
                        Op::SetBorderColor => Effect::SetBorderColor { node, rgba },
                        Op::SetVisible => Effect::SetVisible { node, visible: b.bool() },
                        Op::SetSize => Effect::SetSize { node, size: y.clamp(0.0, MAX_SIZE) },
                        Op::PreviewMove => {
                            Effect::PreviewMove { node, anchor: b.node()?, side: Side::from_num(z) }
                        }
                        Op::PreviewSwap => Effect::PreviewSwap { a: node, b: b.node()? },
                        Op::PreviewRemove => Effect::PreviewRemove { node },
                        Op::Instantiate => Effect::Instantiate { template: ins.imm, parent: node, before: b.node() },
                        _ => return None,
                    })
                });
                if let Some(wanted) = wanted {
                    effect(wanted);
                }
                Value::None
            }
        };
    }
}
