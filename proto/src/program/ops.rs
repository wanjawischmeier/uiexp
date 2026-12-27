pub type NodeId = u32; // assigned by the app, stable across commits

pub const NO_NODE: NodeId = u32::MAX;

/// Properties a program may write. Layout properties (0..=7) require a layout lease and
/// cause a relayout. Visibility and the visual properties (16..) are constant-time: they
/// are applied when the draw list is built and never reach Taffy.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prop {
    Width = 0,
    Height = 1,
    FlexBasis = 2,
    FlexGrow = 3,
    Gap = 4,
    Padding = 5,
    MinWidth = 6,
    MaxWidth = 7,
    Visibility = 8,
    // ---- visual only (shader inputs) ----
    ColorR = 16,
    ColorG = 17,
    ColorB = 18,
    ColorA = 19,
    BorderR = 20,
    BorderG = 21,
    BorderB = 22,
    BorderA = 23,
    BorderWidth = 24,
    Radius = 25,
    // ---- daemon-owned state variable; PropRef.node holds the variable id ----
    Var = 32,
}

impl Prop {
    pub fn from_u8(v: u8) -> Option<Prop> {
        Some(match v {
            0 => Prop::Width,
            1 => Prop::Height,
            2 => Prop::FlexBasis,
            3 => Prop::FlexGrow,
            4 => Prop::Gap,
            5 => Prop::Padding,
            6 => Prop::MinWidth,
            7 => Prop::MaxWidth,
            8 => Prop::Visibility,
            16 => Prop::ColorR,
            17 => Prop::ColorG,
            18 => Prop::ColorB,
            19 => Prop::ColorA,
            20 => Prop::BorderR,
            21 => Prop::BorderG,
            22 => Prop::BorderB,
            23 => Prop::BorderA,
            24 => Prop::BorderWidth,
            25 => Prop::Radius,
            32 => Prop::Var,
            _ => return None,
        })
    }

    /// Does writing this property change the layout? Visibility and visual props do not.
    pub fn affects_layout(self) -> bool {
        (self as u8) <= Prop::MaxWidth as u8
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

impl RectField {
    pub fn from_u8(v: u8) -> Option<RectField> {
        Some(match v {
            0 => RectField::X,
            1 => RectField::Y,
            2 => RectField::W,
            3 => RectField::H,
            _ => return None,
        })
    }
}

/// The op subset implemented for the divider slice. Others (Select, Lerp, Spring, Track,
/// SlotAt, ...) are added later and are rejected as unknown until then.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Const = 0, // imm
    Input = 1, // a = InputKind
    Start = 2, // a = index into starts (value captured at activation)
    Read = 3,  // a = index into reads (last frame's solved layout)
    Add = 4,
    Sub = 5,
    Mul = 6,
    Div = 7, // x / 0 = 0
    Min = 8,
    Max = 9,
    Neg = 10,
    Abs = 11,
    Clamp = 12, // regs[a].max(regs[b]).min(regs[c]); never panics, lo > hi yields hi
    Snap = 13,  // round regs[a] to a multiple of regs[b]; b <= 0 leaves it unchanged
}

impl Op {
    pub fn from_u8(v: u8) -> Option<Op> {
        Some(match v {
            0 => Op::Const,
            1 => Op::Input,
            2 => Op::Start,
            3 => Op::Read,
            4 => Op::Add,
            5 => Op::Sub,
            6 => Op::Mul,
            7 => Op::Div,
            8 => Op::Min,
            9 => Op::Max,
            10 => Op::Neg,
            11 => Op::Abs,
            12 => Op::Clamp,
            13 => Op::Snap,
            _ => return None,
        })
    }

    /// How many of the operands a, b, c are *registers* (they are always the first n).
    pub(super) fn reg_operands(self) -> usize {
        match self {
            Op::Const | Op::Input | Op::Start | Op::Read => 0,
            Op::Neg | Op::Abs => 1,
            Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Min | Op::Max | Op::Snap => 2,
            Op::Clamp => 3,
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    PointerX = 0,
    PointerY = 1,
    PointerDx = 2, // since gesture start
    PointerDy = 3,
    Time = 4, // seconds since activation
    Dt = 5,   // seconds since previous frame
    HitKey = 6, // id of the node hit at press (as f32), for delegated behaviors
}

pub const INPUT_KINDS: u16 = 7;
