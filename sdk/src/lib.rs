//! App-side SDK: record gesture programs with listener-style code, and build scene snapshots.
//!
//! `Gesture::record` runs your closure ONCE, immediately. Values inside it are placeholders
//! (`Sym`); operators on them append instructions to a tape instead of computing anything.
//! The resulting flat program is what gets shipped to the daemon and evaluated every frame.

use proto::program::{Instr, Op, Output, WireProgram, MAX_OPS, MAX_OUTPUTS, MAX_READS, MAX_STARTS};
use proto::scene::{
    resolve_behavior, BehaviorReject, SceneIndex, SceneSnapshot, SnapReject, WireBehavior, WireBinding, WireNode,
    WireText, WireVar, BIND_BORDER, BIND_BORDER_WIDTH, BIND_FILL, BIND_RADIUS, END_KEEP, END_RELAYOUT_AND_RELEASE,
    END_REVERT, KEY_ESCAPE, MAX_BEHAVIORS, MAX_BINDINGS, MAX_NODES, MAX_TEXTS, MAX_VARS, NODE_KIND_TEXT,
    TEXT_ALIGN_MASK, TEXT_ALIGN_SHIFT, TEXT_WRAP,
};
use std::cell::RefCell;
use std::ops::{Add, Div, Mul, Neg, Sub};

pub use proto::program::{NodeId, Prop, Reject, RectField, NO_NODE};
pub use proto::scene::Len;
pub use proto::BehaviorEnded;

// ---------------------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SdkError {
    Program(Reject),
    TooManyNodes,
    TooManyBehaviors,
    Scene(SnapReject),
    Behavior(u32, BehaviorReject), // behavior id
    TooManyTexts,
    TextTooLong(NodeId), // more than MAX_TEXT_BYTES; never silently truncated
    TooManyVars,
    TooManyBindings,
}

#[derive(Clone, Copy, Debug)]
pub enum TextAlign {
    Left = 0,
    Center = 1,
    Right = 2,
}

/// What to do with a node's contents when a full relayout of them does not fit the budget
/// during a behavior. The daemon relayouts as deep as the caps allow; this only chooses the
/// degradation.
#[derive(Clone, Copy, Debug)]
pub enum Freeze {
    /// Default. The box still flexes, but nothing inside it relayouts.
    Interior = 0,
    /// Children keep their size and interior, but their positions reflow (grids, card lists).
    Sizes = 1,
}

#[derive(Clone, Copy, Debug)]
pub enum Bind {
    /// rgba fill
    Fill = BIND_FILL as isize,
    /// rgba border color
    Border = BIND_BORDER as isize,
    /// `then`/`otherwise` use element 0
    BorderWidth = BIND_BORDER_WIDTH as isize,
    Radius = BIND_RADIUS as isize,
}

#[derive(Clone, Copy, Debug)]
pub enum Cmp {
    Eq = 0,
    Ne = 1,
    Lt = 2,
    Gt = 3,
}

// ---------------------------------------------------------------------------------------
// Recording
// ---------------------------------------------------------------------------------------

/// A placeholder for a number that only exists on the daemon, per frame.
///
/// It deliberately implements no comparison traits, so `if a < b` is a compile error.
/// Use `min`, `max`, `clamp` and `snap` instead.
///
/// ```compile_fail
/// use sdk::Sym;
/// fn f(a: Sym, b: Sym) -> bool { a < b }
/// ```
#[derive(Clone, Copy, Debug)]
pub struct Sym {
    reg: u16,
}

struct Tape {
    instrs: Vec<Instr>,
    starts: Vec<proto::program::PropRef>,
    reads: Vec<proto::program::RectRef>,
    outputs: Vec<Output>,
    consts: Vec<(u32, u16)>,
    overflow: bool,
}

impl Tape {
    fn new() -> Tape {
        Tape { instrs: vec![], starts: vec![], reads: vec![], outputs: vec![], consts: vec![], overflow: false }
    }
    fn push(&mut self, i: Instr) -> Sym {
        if self.instrs.len() >= MAX_OPS {
            self.overflow = true;
            return Sym { reg: 0 };
        }
        self.instrs.push(i);
        Sym { reg: (self.instrs.len() - 1) as u16 }
    }
    fn konst(&mut self, v: f32) -> Sym {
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
    fn bin(&mut self, op: Op, a: Sym, b: Sym) -> Sym {
        self.push(Instr::new(op, a.reg, b.reg, 0, 0.0))
    }
}

thread_local! {
    static TAPE: RefCell<Option<Tape>> = const { RefCell::new(None) };
}

fn with_tape<R>(f: impl FnOnce(&mut Tape) -> R) -> R {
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

macro_rules! binop {
    ($Trait:ident, $method:ident, $op:expr) => {
        impl $Trait<Sym> for Sym {
            type Output = Sym;
            fn $method(self, rhs: Sym) -> Sym {
                with_tape(|t| t.bin($op, self, rhs))
            }
        }
        impl $Trait<f32> for Sym {
            type Output = Sym;
            fn $method(self, rhs: f32) -> Sym {
                with_tape(|t| {
                    let r = t.konst(rhs);
                    t.bin($op, self, r)
                })
            }
        }
        impl $Trait<Sym> for f32 {
            type Output = Sym;
            fn $method(self, rhs: Sym) -> Sym {
                with_tape(|t| {
                    let l = t.konst(self);
                    t.bin($op, l, rhs)
                })
            }
        }
    };
}
binop!(Add, add, Op::Add);
binop!(Sub, sub, Op::Sub);
binop!(Mul, mul, Op::Mul);
binop!(Div, div, Op::Div);

impl Neg for Sym {
    type Output = Sym;
    fn neg(self) -> Sym {
        with_tape(|t| t.push(Instr::new(Op::Neg, self.reg, 0, 0, 0.0)))
    }
}

impl Sym {
    /// `max(lo).min(hi)`; inverted bounds yield `hi`, never a panic.
    pub fn clamp(self, lo: impl Into<Sym>, hi: impl Into<Sym>) -> Sym {
        let (lo, hi) = (lo.into(), hi.into());
        with_tape(|t| t.push(Instr::new(Op::Clamp, self.reg, lo.reg, hi.reg, 0.0)))
    }
    /// Round to the nearest multiple of `step` (a step <= 0 leaves the value unchanged).
    pub fn snap(self, step: impl Into<Sym>) -> Sym {
        let step = step.into();
        with_tape(|t| t.bin(Op::Snap, self, step))
    }
    pub fn min(self, o: impl Into<Sym>) -> Sym {
        let o = o.into();
        with_tape(|t| t.bin(Op::Min, self, o))
    }
    pub fn max(self, o: impl Into<Sym>) -> Sym {
        let o = o.into();
        with_tape(|t| t.bin(Op::Max, self, o))
    }
    pub fn abs(self) -> Sym {
        with_tape(|t| t.push(Instr::new(Op::Abs, self.reg, 0, 0, 0.0)))
    }
}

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

// ---------------------------------------------------------------------------------------
// Behavior builder
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub enum Button {
    Left = 0,
    Right = 1,
    Middle = 2,
}

#[derive(Clone, Copy, Debug)]
pub enum End {
    Keep,
    Revert,
    RelayoutAndRelease,
}

pub struct DragBuilder {
    b: WireBehavior,
}

/// A pointer-drag gesture started by pressing on `node`.
pub fn on_drag(id: u32, node: NodeId) -> DragBuilder {
    let mut b = WireBehavior::new(id, node, WireProgram::from_parts(&[], &[], &[], &[]).unwrap());
    b.slop_px = 3.0;
    b.on_end = END_KEEP;
    DragBuilder { b }
}

/// A pointer click that runs its recorded program once on release.
pub fn on_click(id: u32, node: NodeId) -> DragBuilder {
    let mut b = WireBehavior::new(id, node, WireProgram::from_parts(&[], &[], &[], &[]).unwrap());
    b.trigger_kind = proto::scene::TRIGGER_CLICK;
    DragBuilder { b }
}

/// A behavior that runs its recorded program once on pointer-down.
pub fn on_press(id: u32, node: NodeId) -> DragBuilder {
    let mut b = WireBehavior::new(id, node, WireProgram::from_parts(&[], &[], &[], &[]).unwrap());
    b.trigger_kind = proto::scene::TRIGGER_PRESS;
    DragBuilder { b }
}

impl DragBuilder {
    pub fn button(mut self, button: Button) -> Self {
        self.b.button = button as u8;
        self
    }
    pub fn slop(mut self, px: f32) -> Self {
        self.b.slop_px = px;
        self
    }
    /// The layout boundary (definite size) that may relayout during the gesture.
    pub fn lease(mut self, root: NodeId) -> Self {
        self.b.scope_root = root;
        self
    }
    pub fn cancel_on_escape(mut self) -> Self {
        self.b.cancel_key = KEY_ESCAPE;
        self
    }
    pub fn on_end(mut self, end: End) -> Self {
        self.b.on_end = match end {
            End::Keep => END_KEEP,
            End::Revert => END_REVERT,
            End::RelayoutAndRelease => END_RELAYOUT_AND_RELEASE,
        };
        self
    }
    /// Record the per-frame program and finish the behavior.
    pub fn record(mut self, f: impl FnOnce(&Gesture)) -> Result<WireBehavior, SdkError> {
        self.b.program = Gesture::record(f).map_err(SdkError::Program)?;
        Ok(self.b)
    }
}

// ---------------------------------------------------------------------------------------
// Scene builder
// ---------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub enum AlignItems {
    Stretch = 0,
    Start = 1,
    Center = 2,
    End = 3,
}

#[derive(Clone, Copy, Debug)]
pub enum Justify {
    Start = 0,
    Center = 1,
    End = 2,
    SpaceBetween = 3,
}

pub struct NodeSpec(WireNode, Option<WireText>, bool /* text was too long */);

impl NodeSpec {
    pub fn new(id: NodeId, parent: NodeId) -> NodeSpec {
        NodeSpec(WireNode::new(id, parent), None, false)
    }
    /// A leaf text node. Sized by its content unless width/height are set. Wraps only
    /// after `.wrap_text()`. `font_size` is t  he em size in logical px. `.color()` is the
    /// node's background; use `.text_color()` for the glyphs.
    pub fn text(id: NodeId, parent: NodeId, text: &str, font_size: f32) -> NodeSpec {
        let mut n = WireNode::new(id, parent);
        n.kind = NODE_KIND_TEXT;
        let (t, cut) = WireText::new(id, text, font_size);
        NodeSpec(n, Some(t), cut)
    }
    pub fn text_color(mut self, rgba: [f32; 4]) -> Self {
        if let Some(t) = &mut self.1 {
            t.color = rgba;
        }
        self
    }
    pub fn wrap_text(mut self) -> Self {
        if let Some(t) = &mut self.1 {
            t.flags |= TEXT_WRAP;
        }
        self
    }
    pub fn text_align(mut self, a: TextAlign) -> Self {
        if let Some(t) = &mut self.1 {
            t.flags = (t.flags & !TEXT_ALIGN_MASK) | ((a as u32) << TEXT_ALIGN_SHIFT);
        }
        self
    }
    pub fn width(mut self, w: Len) -> Self {
        self.0.width = w;
        self
    }
    pub fn height(mut self, h: Len) -> Self {
        self.0.height = h;
        self
    }
    pub fn min_width(mut self, w: Len) -> Self {
        self.0.min_width = w;
        self
    }
    pub fn max_width(mut self, w: Len) -> Self {
        self.0.max_width = w;
        self
    }
    pub fn size(self, w: Len, h: Len) -> Self {
        self.width(w).height(h)
    }
    pub fn basis(mut self, b: Len) -> Self {
        self.0.flex_basis = b;
        self
    }
    pub fn grow(mut self, g: f32) -> Self {
        self.0.flex_grow = g;
        self
    }
    pub fn shrink(mut self, s: f32) -> Self {
        self.0.flex_shrink = s;
        self
    }
    pub fn row(mut self) -> Self {
        self.0.direction = proto::scene::DIR_ROW;
        self
    }
    pub fn column(mut self) -> Self {
        self.0.direction = proto::scene::DIR_COLUMN;
        self
    }
    pub fn wrap(mut self) -> Self {
        self.0.wrap = 1;
        self
    }
    pub fn gap(mut self, g: f32) -> Self {
        self.0.gap = g;
        self
    }
    pub fn padding(mut self, p: f32) -> Self {
        self.0.padding = [p; 4];
        self
    }
    pub fn align_items(mut self, a: AlignItems) -> Self {
        self.0.align_items = a as u8;
        self
    }
    pub fn justify(mut self, j: Justify) -> Self {
        self.0.justify = j as u8;
        self
    }
    pub fn color(mut self, rgba: [f32; 4]) -> Self {
        self.0.color = rgba;
        self
    }
    /// Round the rectangle's corners by this many logical pixels.
    pub fn radius(mut self, radius: f32) -> Self {
        self.0.radius = radius.max(0.0);
        self
    }
    /// Draw a solid border inside the rectangle.
    pub fn border(mut self, width: f32, rgba: [f32; 4]) -> Self {
        self.0.border_width = width.max(0.0);
        self.0.border_color = rgba;
        self
    }
    pub fn visible(mut self, visible: bool) -> Self {
        self.0.visible = u8::from(visible);
        self
    }
    pub fn freeze(mut self, f: Freeze) -> Self {
        self.0.freeze = f as u8;
        self
    }
    /// Make the node take part in hit-testing.
    pub fn hit(mut self) -> Self {
        self.0.flags |= proto::scene::FLAG_HIT;
        self
    }
}

pub struct SceneBuilder {
    snap: Box<SceneSnapshot>,
    err: Option<SdkError>,
}

impl Default for SceneBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl SceneBuilder {
    pub fn new() -> SceneBuilder {
        SceneBuilder { snap: SceneSnapshot::boxed(), err: None }
    }
    /// Nodes keep insertion order, which is also sibling order.
    pub fn node(&mut self, spec: NodeSpec) -> &mut Self {
        let n = self.snap.n_nodes as usize;
        if n >= MAX_NODES {
            self.err.get_or_insert(SdkError::TooManyNodes);
            return self;
        }
        if let Some(t) = spec.1 {
            let k = self.snap.n_texts as usize;
            if k >= MAX_TEXTS {
                self.err.get_or_insert(SdkError::TooManyTexts);
                return self;
            }
            if spec.2 {
                self.err.get_or_insert(SdkError::TextTooLong(spec.0.id));
            }
            self.snap.texts[k] = t;
            self.snap.n_texts += 1;
        }
        self.snap.nodes[n] = spec.0;
        self.snap.n_nodes += 1;
        self
    }
    /// Declare a state variable with the app's authoritative value.
    pub fn var(&mut self, id: u32, value: f32) -> &mut Self {
        let n = self.snap.n_vars as usize;
        if n >= MAX_VARS {
            self.err.get_or_insert(SdkError::TooManyVars);
        } else {
            self.snap.vars[n] = WireVar { id, value };
            self.snap.n_vars += 1;
        }
        self
    }
    /// `node.target = if var <cmp> rhs { then } else { otherwise }`, resolved on the daemon,
    /// so a state change needs no round trip and no loop. Scalars use element 0.
    pub fn bind(&mut self, node: NodeId, target: Bind, var: u32, cmp: Cmp, rhs: f32, then: [f32; 4], otherwise: [f32; 4]) -> &mut Self {
        let n = self.snap.n_bindings as usize;
        if n >= MAX_BINDINGS {
            self.err.get_or_insert(SdkError::TooManyBindings);
        } else {
            self.snap.bindings[n] = WireBinding {
                node,
                var,
                rhs,
                target: target as u8,
                cmp: cmp as u8,
                _pad: [0; 2],
                then_v: then,
                else_v: otherwise,
            };
            self.snap.n_bindings += 1;
        }
        self
    }
    pub fn behavior(&mut self, b: WireBehavior) -> &mut Self {
        let n = self.snap.n_behaviors as usize;
        if n >= MAX_BEHAVIORS {
            self.err.get_or_insert(SdkError::TooManyBehaviors);
        } else {
            self.snap.behaviors[n] = b;
            self.snap.n_behaviors += 1;
        }
        self
    }
    /// Acknowledge the last end event the app has processed.
    pub fn ack(&mut self, seq: u64) -> &mut Self {
        self.snap.ack_seq = seq;
        self
    }
    /// Validate with exactly the code the daemon will run, so errors show up app-side.
    pub fn finish(self) -> Result<Box<SceneSnapshot>, SdkError> {
        if let Some(e) = self.err {
            return Err(e);
        }
        let idx = SceneIndex::build(&self.snap).map_err(SdkError::Scene)?;
        for b in self.snap.behaviors() {
            resolve_behavior(b, &self.snap, &idx).map_err(|e| SdkError::Behavior(b.id, e))?;
        }
        Ok(self.snap)
    }
}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use proto::program::{eval, validate, EvalInputs};

    // window(1) -> row(2) -> [left(3), divider(4), right(5)]
    fn demo_scene() -> SceneBuilder {
        let mut s = SceneBuilder::new();
        s.node(NodeSpec::new(1, NO_NODE).size(Len::px(800.0), Len::px(600.0)))
            .node(NodeSpec::new(2, 1).size(Len::px(800.0), Len::px(600.0)).row())
            .node(NodeSpec::new(3, 2).width(Len::px(300.0)).color([0.3, 0.4, 0.9, 1.0]))
            .node(NodeSpec::new(4, 2).width(Len::px(8.0)).hit())
            .node(NodeSpec::new(5, 2).grow(1.0));
        s
    }

    fn divider_behavior() -> Result<WireBehavior, SdkError> {
        on_drag(1, 4)
            .button(Button::Left)
            .lease(2)
            .cancel_on_escape()
            .on_end(End::RelayoutAndRelease)
            .record(|g| {
                let w = (g.start(3, Prop::Width) + g.pointer_dx())
                    .clamp(120.0, g.read(2, RectField::W) - 120.0)
                    .snap(8.0);
                g.set(3, Prop::Width, w);
            })
    }

    fn run(p: &WireProgram, dx: f32) -> f32 {
        let mut regs = [0.0f32; MAX_OPS];
        let inp = EvalInputs { pointer_dx: dx, ..Default::default() };
        // start(3.width) = 300, read(2.w) = 800
        eval(p, &inp, &[300.0], &[800.0], &mut regs);
        regs[p.outputs()[0].src as usize]
    }

    #[test]
    fn recorded_divider_computes_the_expected_widths() {
        let b = divider_behavior().unwrap();
        assert_eq!(b.program.n_instrs, 9);
        assert_eq!((b.program.n_starts, b.program.n_reads, b.program.n_outputs), (1, 1, 1));
        assert_eq!(run(&b.program, -500.0), 120.0); // clamped to the minimum
        assert_eq!(run(&b.program, 57.0), 360.0); // 357 snaps to a multiple of 8
        assert_eq!(run(&b.program, 9000.0), 680.0); // row width 800 - 120
    }

    #[test]
    fn recorded_program_validates() {
        let b = divider_behavior().unwrap();
        assert_eq!(validate(&b.program, &|n| n == 2 || n == 3), Ok(()));
    }

    #[test]
    fn constants_and_table_entries_are_deduplicated() {
        let p = Gesture::record(|g| {
            let a = g.start(3, Prop::Width) + g.start(3, Prop::Width) + 5.0 + 5.0;
            g.set(3, Prop::Width, a);
        })
        .unwrap();
        assert_eq!(p.n_starts, 1);
        let consts = p.instrs().iter().filter(|i| i.op == Op::Const as u8).count();
        assert_eq!(consts, 1);
    }

    #[test]
    fn mixed_operand_orders_work() {
        let p = Gesture::record(|g| {
            let v = 10.0 - g.pointer_dx() * 2.0;
            g.set(3, Prop::Width, -v);
        })
        .unwrap();
        let mut regs = [0.0f32; MAX_OPS];
        eval(&p, &EvalInputs { pointer_dx: 3.0, ..Default::default() }, &[], &[], &mut regs);
        assert_eq!(regs[p.outputs()[0].src as usize], -4.0); // -(10 - 3*2)
    }

    #[test]
    fn too_many_instructions_is_an_error_not_a_panic() {
        let r = Gesture::record(|g| {
            let mut v = g.pointer_dx();
            for _ in 0..100 {
                v = v + 1.0 + g.pointer_dy();
            }
            g.set(3, Prop::Width, v);
        });
        assert_eq!(r.err(), Some(Reject::BadCounts));
        // and the thread-local tape is clean again afterwards
        assert!(Gesture::record(|g| g.set(3, Prop::Width, 1.0)).is_ok());
    }

    #[test]
    #[should_panic(expected = "outside Gesture::record")]
    fn using_a_sym_after_recording_panics() {
        let mut leaked = None;
        let _ = Gesture::record(|g| {
            leaked = Some(g.konst(1.0));
            g.set(3, Prop::Width, 1.0);
        });
        let _ = leaked.unwrap() + 1.0;
    }

    #[test]
    fn freeze_modes_are_encoded_on_the_wire() {
        use proto::scene::{FREEZE_INTERIOR, FREEZE_SIZES};
        let mut s = SceneBuilder::new();
        s.node(NodeSpec::new(1, NO_NODE)).node(NodeSpec::new(2, 1).freeze(Freeze::Sizes));
        let snap = s.finish().unwrap();
        assert_eq!((snap.nodes[0].freeze, snap.nodes[1].freeze), (FREEZE_INTERIOR, FREEZE_SIZES));
    }

    #[test]
    fn scene_builder_validates_like_the_daemon() {
        let mut s = demo_scene();
        s.behavior(divider_behavior().unwrap());
        let snap = s.finish().unwrap();
        assert_eq!((snap.n_nodes, snap.n_behaviors), (5, 1));

        // behavior that writes a node outside its lease root
        let mut s = demo_scene();
        let b = on_drag(7, 4).lease(2).record(|g| g.set(1, Prop::Width, 1.0)).unwrap();
        s.behavior(b);
        assert_eq!(
            s.finish().err(),
            Some(SdkError::Behavior(7, BehaviorReject::Program(Reject::OutsideScope(1))))
        );

        // duplicate node ids
        let mut s = demo_scene();
        s.node(NodeSpec::new(3, 2));
        assert_eq!(s.finish().err(), Some(SdkError::Scene(SnapReject::DuplicateId(3))));

        // too many nodes
        let mut s = SceneBuilder::new();
        for i in 0..=MAX_NODES as u32 {
            s.node(NodeSpec::new(i, if i == 0 { NO_NODE } else { 0 }));
        }
        assert_eq!(s.finish().err(), Some(SdkError::TooManyNodes));
    }
}
