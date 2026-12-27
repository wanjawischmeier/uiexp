mod builder;
mod node_spec;
mod patch;

pub use builder::SceneBuilder;
pub use node_spec::{AlignItems, Justify, NodeSpec};
pub use patch::Patches;
use proto::scene::{BIND_BORDER, BIND_BORDER_WIDTH, BIND_FILL, BIND_RADIUS};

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

