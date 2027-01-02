//! The pending edits, by node.

use super::hash;
use crate::scene::{channels, Change, Edits, Handle, SceneVersion};
use crate::worker::RegionLayout;
use std::collections::HashMap;

/// What the pending edits change about one node.
#[derive(Clone, Copy, Default)]
pub(super) struct Look {
    pub(super) color: Option<[f32; 4]>,
    pub(super) border_color: Option<[f32; 4]>,
    pub(super) visible: Option<bool>,
    pub(super) at: Option<(f32, f32)>,
    pub(super) raise: bool,
}

#[derive(Default)]
pub(super) struct Looks {
    pub(super) nodes: HashMap<Handle, Look>,
    pub(super) lifting: Vec<Handle>,          // with `at` or `raise`
    pub(super) visual: Vec<(Handle, Visual)>, // all other edits
    pub(super) regions: Vec<(Handle, u64)>,   // a hash of those to each region's content
}

pub(super) type Visual = (u8, [u8; 4]); // what is changed, and to what

impl Looks {
    pub(super) fn read(&mut self, scene: &SceneVersion, edits: &Edits) {
        self.nodes.clear();
        self.lifting.clear();
        self.visual.clear();
        self.regions.clear();
        for (node, change) in edits.each() {
            if matches!(change, Change::Size(_)) {
                continue;
            }
            let look = self.nodes.entry(node).or_default();
            let visual: Visual = match change {
                Change::Color(c) => {
                    look.color = Some(channels(c));
                    (0, c)
                }
                Change::Border(c) => {
                    look.border_color = Some(channels(c));
                    (1, c)
                }
                Change::Visible(v) => {
                    look.visible = Some(v);
                    (2, [u8::from(v); 4])
                }
                Change::At(..) | Change::Raise | Change::Size(_) => {
                    match change {
                        Change::At(x, y) => look.at = Some((x, y)),
                        _ => look.raise = true,
                    }
                    if !self.lifting.contains(&node) {
                        self.lifting.push(node);
                    }
                    continue;
                }
            };
            self.visual.push((node, visual));
            // a region's own box is not part of its content
            let Some(region) = scene.region_of(node.id).filter(|&r| r != node) else { continue };
            match self.regions.iter_mut().find(|r| r.0 == region) {
                Some((_, key)) => *key = hash((*key, node, visual)),
                None => self.regions.push((region, hash((0u64, node, visual)))),
            }
        }
    }

    pub(super) fn get(&self, node: Handle) -> Option<&Look> {
        if self.nodes.is_empty() { None } else { self.nodes.get(&node) }
    }

    pub(super) fn of_region(&self, region: Handle) -> u64 {
        self.regions.iter().find(|r| r.0 == region).map_or(0, |r| r.1)
    }

    /// The same for a layout that may not have the nodes the region has now.
    pub(super) fn of_layout(&self, layout: &RegionLayout) -> u64 {
        let inside = |node: Handle| layout.nodes.iter().skip(1).any(|n| n.handle == node);
        let visual = self.visual.iter().filter(|e| inside(e.0));
        visual.fold(0, |key, &(node, visual)| hash((key, node, visual)))
    }

    /// Nodes that are gone from the scene are not hidden.
    pub(super) fn hides(&self, scene: &SceneVersion, node: Handle) -> bool {
        let edited = self.get(node).and_then(|l| l.visible);
        scene.resolve(node).is_some_and(|n| !edited.unwrap_or(n.visible != 0))
    }
}
