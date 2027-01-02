use super::tape::{with_tape, Reg};
use super::values::{apply, none, of, reg, Bool, Handle, Node, Num, Slot};
use proto::program::{InputKind, Instr, NodeId, Op, RectField, NO_GUARD, NO_REG};
use std::ops::Deref;

/// The handle passed to the closure of a phase: what a program can read, and, through
/// `Effects`, what it can change.
pub struct Gesture {
    effects: Effects,
}

impl Deref for Gesture {
    type Target = Effects;
    fn deref(&self) -> &Effects {
        &self.effects
    }
}

fn input(kind: InputKind) -> Num {
    // `a` is not a register here
    push(Instr::new(Op::Input, kind as u16, 0, 0, 0))
}

/// Append an instruction whose `a` is not a register.
fn push<T: Handle>(i: Instr) -> T {
    of(with_tape(|t| t.push(i)))
}

fn to_node(v: impl Into<Node>) -> Reg {
    let v: Node = v.into();
    reg(v)
}

fn to_num(v: impl Into<Num>) -> Reg {
    let v: Num = v.into();
    reg(v)
}

fn to_bool(v: impl Into<Bool>) -> Reg {
    let v: Bool = v.into();
    reg(v)
}

impl Gesture {
    pub(crate) fn new() -> Gesture {
        Gesture { effects: Effects { guard: None } }
    }

    pub fn pointer_x(&self) -> Num {
        input(InputKind::PointerX)
    }
    pub fn pointer_y(&self) -> Num {
        input(InputKind::PointerY)
    }
    /// Pointer movement since the behaviour started.
    pub fn pointer_dx(&self) -> Num {
        input(InputKind::PointerDx)
    }
    pub fn pointer_dy(&self) -> Num {
        input(InputKind::PointerDy)
    }
    /// Seconds since the behaviour started.
    pub fn time(&self) -> Num {
        input(InputKind::Time)
    }
    pub fn dt(&self) -> Num {
        input(InputKind::Dt)
    }

    /// The node the behaviour started on: a child, if the behaviour is delegated.
    pub fn pressed(&self) -> Node {
        apply(Op::Pressed, &[], 0)
    }
    pub fn none(&self) -> Node {
        none()
    }

    pub fn load<T: Handle>(&self, slot: Slot<T>) -> T {
        let index = with_tape(|t| t.slot(slot.index, T::TYPE));
        push(Instr::new(Op::Load, index, 0, 0, 0))
    }

    fn rect(&self, node: impl Into<Node>, field: RectField) -> Num {
        apply(Op::Rect, &[to_node(node)], field as u32)
    }
    /// The box a node has on screen. Zero if it is not there.
    pub fn rect_x(&self, node: impl Into<Node>) -> Num {
        self.rect(node, RectField::X)
    }
    pub fn rect_y(&self, node: impl Into<Node>) -> Num {
        self.rect(node, RectField::Y)
    }
    pub fn rect_w(&self, node: impl Into<Node>) -> Num {
        self.rect(node, RectField::W)
    }
    pub fn rect_h(&self, node: impl Into<Node>) -> Num {
        self.rect(node, RectField::H)
    }
    pub fn visible(&self, node: impl Into<Node>) -> Bool {
        apply(Op::Visible, &[to_node(node)], 0)
    }

    pub fn prev_sibling(&self, node: impl Into<Node>) -> Node {
        apply(Op::PrevSibling, &[to_node(node)], 0)
    }
    /// The child of `container` whose slot holds the point.
    pub fn child_at(&self, container: impl Into<Node>, x: impl Into<Num>, y: impl Into<Num>) -> Node {
        apply(Op::ChildAt, &[to_node(container), to_num(x), to_num(y)], 0)
    }
    /// The container with this tag under the point.
    pub fn container_at(&self, x: impl Into<Num>, y: impl Into<Num>, tag: u32) -> Node {
        apply(Op::ContainerAt, &[to_num(x), to_num(y)], tag)
    }
    /// Whether the pointer is over the node.
    pub fn over(&self, node: impl Into<Node>) -> Bool {
        apply(Op::Over, &[to_node(node)], 0)
    }
    /// Whether there is a free slot for an instance of this template. Without one,
    /// `instantiate` does nothing.
    pub fn can_instantiate(&self, template: NodeId) -> Bool {
        apply(Op::CanInstantiate, &[to_node(template)], 0)
    }
    /// The `Side` of `over` that `card` should move to.
    pub fn side_of(&self, over: impl Into<Node>, card: impl Into<Node>) -> Num {
        apply(Op::SideOf, &[to_node(over), to_node(card)], 0)
    }
}

/// The changes a program can make, unconditionally or only `when` something holds.
#[derive(Clone, Copy)]
pub struct Effects {
    guard: Option<Reg>,
}

fn rgba8(c: [f32; 4]) -> u32 {
    u32::from_le_bytes(c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8))
}

impl Effects {
    /// Effects that only happen if `cond` holds too.
    pub fn when(&self, cond: Bool) -> Effects {
        let cond = match self.guard {
            Some(outer) => of::<Bool>(outer) & cond,
            None => cond,
        };
        Effects { guard: Some(reg(cond)) }
    }

    fn effect(&self, op: Op, operands: [Option<Reg>; 3], imm: u32) {
        with_tape(|t| {
            let [a, b, c] = operands.map(|r| r.map_or(NO_REG, |r| t.operand(r)));
            let mut i = Instr::new(op, a, b, c, imm);
            i.guard = self.guard.map_or(NO_GUARD, |g| t.operand(g) as u8);
            t.push(i);
        });
    }

    pub fn store<T: Handle>(&self, slot: Slot<T>, value: impl Into<T>) {
        let value: T = value.into();
        let value = reg(value);
        with_tape(|t| {
            let index = t.slot(slot.index, T::TYPE);
            let mut i = Instr::new(Op::Store, index, t.operand(value), 0, 0);
            i.guard = self.guard.map_or(NO_GUARD, |g| t.operand(g) as u8);
            t.push(i);
        });
    }

    /// Draw the node and its subtree moved by this much, for this frame.
    pub fn translate(&self, node: impl Into<Node>, dx: impl Into<Num>, dy: impl Into<Num>) {
        let operands = [to_node(node), to_num(dx), to_num(dy)];
        self.effect(Op::Translate, operands.map(Some), 0);
    }
    /// Draw the node and its subtree on top of everything, for this frame. If the root is a
    /// scaffold stack, its later children, such as an overlay, stay above it.
    pub fn raise(&self, node: impl Into<Node>) {
        self.effect(Op::Raise, [Some(to_node(node)), None, None], 0);
    }
    pub fn set_color(&self, node: impl Into<Node>, rgba: [f32; 4]) {
        self.effect(Op::SetColor, [Some(to_node(node)), None, None], rgba8(rgba));
    }
    pub fn set_border_color(&self, node: impl Into<Node>, rgba: [f32; 4]) {
        self.effect(Op::SetBorderColor, [Some(to_node(node)), None, None], rgba8(rgba));
    }
    pub fn set_visible(&self, node: impl Into<Node>, visible: impl Into<Bool>) {
        let operands = [Some(to_node(node)), Some(to_bool(visible)), None];
        self.effect(Op::SetVisible, operands, 0);
    }
    /// Fix the node's size along its scaffold row or column.
    pub fn set_size(&self, node: impl Into<Node>, size: impl Into<Num>) {
        let operands = [Some(to_node(node)), Some(to_num(size)), None];
        self.effect(Op::SetSize, operands, 0);
    }
    /// Show `node` as moved to the `side` (a `Side`, or `side_of`) of `anchor`.
    pub fn preview_move(&self, node: impl Into<Node>, side: impl Into<Num>, anchor: impl Into<Node>) {
        let operands = [to_node(node), to_node(anchor), to_num(side)];
        self.effect(Op::PreviewMove, operands.map(Some), 0);
    }
    pub fn preview_swap(&self, a: impl Into<Node>, b: impl Into<Node>) {
        let operands = [Some(to_node(a)), Some(to_node(b)), None];
        self.effect(Op::PreviewSwap, operands, 0);
    }
    pub fn preview_remove(&self, node: impl Into<Node>) {
        self.effect(Op::PreviewRemove, [Some(to_node(node)), None, None], 0);
    }
    /// Add an instance of a template to `parent`, before `before` or at the end. A gesture
    /// has one instance, reported in its event.
    pub fn instantiate(&self, template: NodeId, parent: impl Into<Node>, before: impl Into<Node>) {
        let operands = [Some(to_node(parent)), Some(to_node(before)), None];
        self.effect(Op::Instantiate, operands, template);
    }
    /// Tell the app. Of the `emit`s of a phase, only the first that happens is sent.
    pub fn emit(&self, tag: u32, args: impl EmitArgs) {
        self.effect(Op::Emit, args.regs(), tag);
    }
}

/// `()` or a tuple of up to three values.
pub trait EmitArgs {
    fn regs(self) -> [Option<Reg>; 3];
}

impl EmitArgs for () {
    fn regs(self) -> [Option<Reg>; 3] {
        [None; 3]
    }
}

impl<A: Handle> EmitArgs for (A,) {
    fn regs(self) -> [Option<Reg>; 3] {
        [Some(reg(self.0)), None, None]
    }
}

impl<A: Handle, B: Handle> EmitArgs for (A, B) {
    fn regs(self) -> [Option<Reg>; 3] {
        [Some(reg(self.0)), Some(reg(self.1)), None]
    }
}

impl<A: Handle, B: Handle, C: Handle> EmitArgs for (A, B, C) {
    fn regs(self) -> [Option<Reg>; 3] {
        [Some(reg(self.0)), Some(reg(self.1)), Some(reg(self.2))]
    }
}
