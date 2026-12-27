mod node_spec;
mod patch;

pub use node_spec::{AlignItems, Justify, NodeSpec};
pub use patch::Patches;

#[derive(Clone, Copy, Debug)]
pub enum TextAlign {
    Left = 0,
    Center = 1,
    Right = 2,
}
