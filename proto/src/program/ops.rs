pub type NodeId = u32; // assigned by the app, stable across commits

pub const NO_NODE: NodeId = u32::MAX;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    Num = 0,
    Bool = 1,
    Node = 2, // may be none
}

impl Type {
    pub fn from_u8(v: u8) -> Option<Type> {
        [Type::Num, Type::Bool, Type::Node].into_iter().find(|&t| t as u8 == v)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Start = 0,   // once, when the behaviour starts
    Move = 1,    // every frame while it is active
    Release = 2, // once, when it ends
    Cancel = 3,  // once, when it is abandoned
}

impl Phase {
    pub const ALL: [Phase; 4] = [Phase::Start, Phase::Move, Phase::Release, Phase::Cancel];
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    PointerX = 0,
    PointerY = 1,
    PointerDx = 2, // since the behaviour started
    PointerDy = 3,
    Time = 4, // seconds since the behaviour started
    Dt = 5,   // seconds since the previous frame
}

impl InputKind {
    pub fn from_u16(v: u16) -> Option<InputKind> {
        use InputKind::*;
        [PointerX, PointerY, PointerDx, PointerDy, Time, Dt].into_iter().find(|&k| k as u16 == v)
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RectField {
    X = 0,
    Y = 1,
    W = 2,
    H = 3,
}

/// Where a moved node goes, relative to its anchor.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Before = 0,
    After = 1,
    End = 2, // the anchor is a container: append to it
}

impl Side {
    pub fn from_num(v: f32) -> Side {
        if v == 1.0 {
            Side::After
        } else if v == 2.0 {
            Side::End
        } else {
            Side::Before
        }
    }
}

macro_rules! ops {
    ($($name:ident = $code:literal,)*) => {
        #[repr(u8)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Op {
            $($name = $code,)*
        }

        impl Op {
            pub fn from_u8(v: u8) -> Option<Op> {
                match v {
                    $($code => Some(Op::$name),)*
                    _ => None,
                }
            }
        }
    };
}

// `a`, `b`, `c` are registers unless noted.
ops! {
    Const = 0,     // imm: f32 bits
    ConstBool = 1, // imm: 0 or 1
    ConstNode = 2, // imm: node id or NO_NODE
    Input = 3,     // a: InputKind
    Pressed = 4,   // the node the behaviour started on
    Load = 5,      // a: slot

    Add = 8,
    Sub = 9,
    Mul = 10,
    Div = 11, // x / 0 = 0
    Min = 12,
    Max = 13,
    Neg = 14,
    Abs = 15,
    Clamp = 16, // a, within b..c; inverted bounds yield c
    Snap = 17,  // a rounded to a multiple of b; b <= 0 leaves it

    Lt = 20,
    Le = 21,
    Eq = 22,
    Ne = 23,
    NodeEq = 24,
    NodeNe = 25,
    Exists = 26,

    And = 28,
    Or = 29,
    Not = 30,
    Select = 31, // a ? b : c

    Rect = 40,    // a: node; imm: RectField of its box on screen
    Visible = 41, // a: node
    PrevSibling = 42,
    ChildAt = 43,     // the child of container a whose slot holds the point (b, c)
    ContainerAt = 44, // the container tagged imm under the point (a, b)
    Over = 45,        // the pointer is over node a
    SideOf = 46,      // the Side of node a that node b should move to
    CanInstantiate = 47, // there is a free slot for an instance of template node a

    // effects
    Store = 64,     // a: slot; b: value
    Translate = 65, // node a by (b, c)
    Raise = 66,
    SetColor = 67, // node a; imm: RGBA8
    SetBorderColor = 68,
    SetVisible = 69,  // node a, b
    SetSize = 70,     // node a: size b along its scaffold row or column
    PreviewMove = 71, // node a to the Side c of node b
    PreviewSwap = 72,
    PreviewRemove = 73,
    Instantiate = 74, // into parent a before node b; imm: template node id
    Emit = 75,        // imm: tag; a, b, c: values or NO_REG
}

impl Op {
    /// The types of the leading register operands. `Select`, `Store` and `Emit` have
    /// operands of varying type and list none.
    pub(super) fn operands(self) -> &'static [Type] {
        use Op::*;
        use Type::{Bool as B, Node as N, Num as F};
        match self {
            Const | ConstBool | ConstNode | Input | Pressed | Load | Select | Store | Emit => &[],
            Add | Sub | Mul | Div | Min | Max | Snap | Lt | Le | Eq | Ne | ContainerAt => &[F, F],
            Neg | Abs => &[F],
            Clamp => &[F, F, F],
            NodeEq | NodeNe | SideOf | PreviewSwap | Instantiate => &[N, N],
            Exists | Rect | Visible | PrevSibling | Over | Raise | SetColor | SetBorderColor
            | PreviewRemove | CanInstantiate => &[N],
            And | Or => &[B, B],
            Not => &[B],
            ChildAt | Translate => &[N, F, F],
            SetVisible => &[N, B],
            SetSize => &[N, F],
            PreviewMove => &[N, N, F],
        }
    }

    /// The result type. None for effects, and for `Load` and `Select`, whose type depends
    /// on their operands.
    pub(super) fn output(self) -> Option<Type> {
        use Op::*;
        Some(match self {
            Const | Input | Add | Sub | Mul | Div | Min | Max | Neg | Abs | Clamp | Snap | Rect
            | SideOf => Type::Num,
            ConstBool | Lt | Le | Eq | Ne | NodeEq | NodeNe | Exists | And | Or | Not | Visible
            | Over | CanInstantiate => Type::Bool,
            ConstNode | Pressed | PrevSibling | ChildAt | ContainerAt => Type::Node,
            _ => return None,
        })
    }

    pub fn is_effect(self) -> bool {
        self as u8 >= Op::Store as u8
    }

    /// Queries scan the screen, so a program may only have a few.
    pub fn is_query(self) -> bool {
        use Op::*;
        matches!(self, PrevSibling | ChildAt | ContainerAt | Over | SideOf)
    }

    pub fn allowed_in(self, phase: Phase) -> bool {
        use Op::*;
        match self {
            Store => phase != Phase::Cancel,
            // only as long as the gesture lasts
            Translate | Raise => phase == Phase::Move,
            SetColor | SetBorderColor | SetVisible | SetSize | PreviewMove | PreviewSwap
            | PreviewRemove | Instantiate => matches!(phase, Phase::Move | Phase::Release),
            // only when it ends, so events cannot flood the app
            Emit => matches!(phase, Phase::Release | Phase::Cancel),
            _ => true,
        }
    }
}
