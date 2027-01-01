//! Layout. `scaffold` places scaffold containers and regions on the render thread; `flex`
//! runs Taffy on the worker. Node values are untrusted, so numbers are sanitized.

use crate::scene::FlatScene;
use crate::text::{self, Avail, Shaped};
use proto::scene::{Len, WireNode, DIR_COLUMN, LAYOUT_PLACED};
use std::sync::Arc;
use taffy::prelude::*;
use taffy::tree::NodeId as TNode;

mod flex;
mod scaffold;
mod style;

pub use flex::*;
pub use scaffold::{intersect, Clip, Placed, Scaffold};
