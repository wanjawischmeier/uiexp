//! Layout via Taffy: a full-tree pass, run by the worker. Node values are untrusted, so
//! numbers are sanitized before they reach Taffy.

use crate::scene::FlatScene;
use crate::text::{self, Avail, Shaped};
use proto::scene::{Len, WireNode, DIR_COLUMN};
use std::sync::Arc;
use taffy::prelude::*;
use taffy::tree::NodeId as TNode;

mod flex;
mod style;

pub use flex::*;
