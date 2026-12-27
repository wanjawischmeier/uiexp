//! Layout via Taffy: a full-tree pass, run by the worker.
//!
//! Everything read from the snapshot is untrusted, so numbers are sanitized before they
//! reach Taffy.

use crate::text::{self, Avail, Shaped};
use proto::program::{NodeId, Prop};
use proto::scene::{Len, SceneIndex, SceneSnapshot, WireNode, DIR_COLUMN};
use std::{collections::HashMap, sync::Arc};
use taffy::prelude::*;
use taffy::tree::NodeId as TNode;

mod flex;
mod style;

pub use flex::*;
pub use style::{apply_bindings, look};
