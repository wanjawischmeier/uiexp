//! Retained scene: wire types, patches and the commit codec. Everything here is untrusted
//! on the renderd side and is validated when a commit is applied.

mod behavior;
mod codec;
mod node;
mod patch;
mod text;

pub use crate::caps::{MAX_DEPTH, MAX_NODES, MAX_TEXTS, MAX_TEXT_BYTES, MAX_VARS};
pub use behavior::*;
pub use codec::{decode_commit, encode_commit, CodecError};
pub use node::*;
pub use patch::*;
pub use text::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn wire_sizes_are_pinned() {
        assert_eq!(size_of::<WireNode>(), 104);
        assert_eq!(size_of::<WireBehavior>(), 1024);
        assert_eq!(size_of::<WireText>(), 152);
        assert_eq!(size_of::<WireVar>(), 8);
    }
}
