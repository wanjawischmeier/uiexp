//! Layout via Taffy: a full-tree pass (used by the worker) and the gesture "island":
//! the leased subtree copied into a private tree, frozen boxes as fixed-size leaves.
//!
//! Everything read from the snapshot is untrusted, so numbers are sanitized before they
//! reach Taffy.

#![allow(dead_code)] // wired up in the next part

use crate::text::{self, Avail, Shaped};
use proto::program::{NodeId, Prop};
use proto::scene::{Len, SceneIndex, SceneSnapshot, Scope, WireNode, DIR_COLUMN};
use std::{collections::HashMap, sync::Arc};
use taffy::prelude::*;
use taffy::tree::NodeId as TNode;

mod flex;
mod style;

pub use flex::*;
pub use style::{apply_bindings, look, Look};
