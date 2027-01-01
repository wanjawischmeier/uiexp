//! The header, the sidebar, the overlay and the frame around the two pages.

use super::*;
use sdk::{AlignItems, Justify, NodeSpec, Patches, NO_NODE};

const LABELS: [&str; 5] = ["Inbox", "Today", "Upcoming", "Archive", "A long label that a narrow sidebar clips"];
const TAB_NAMES: [&str; 2] = ["cards", "dashboard"];

pub fn sidebar(width: f32) -> NodeSpec {
    NodeSpec::new(SIDEBAR, BODY)
        .fixed(width)
        .column()
        .gap(10.0)
        .padding(12.0)
        .color(PANEL)
}

pub fn button(id: u32, color: [f32; 4]) -> NodeSpec {
    NodeSpec::new(id, HEADER).padding(6.0).radius(6.0).color(color)
}

pub fn tab(i: usize, shown: usize) -> NodeSpec {
    button(TABS[i], if i == shown { HIGHLIGHT } else { PANEL })
}

pub fn overlay(shown: bool) -> NodeSpec {
    NodeSpec::new(OVERLAY, ROOT)
        .inset(90.0)
        .column()
        .justify(Justify::Center)
        .align_items(AlignItems::Center)
        .padding(16.0)
        .radius(12.0)
        .color([0.05, 0.06, 0.1, 0.94])
        .visible(shown)
}

pub fn tick_label(tick: u64) -> NodeSpec {
    NodeSpec::text(TICK, HEADER, &format!("tick {tick}"), 14.0).text_color(TEXT)
}

/// The root, the header, the sidebar and the empty area for the pages.
pub fn build(p: &mut Patches, sidebar_width: f32, shown_page: usize) {
    p.insert(NodeSpec::new(ROOT, NO_NODE).stack())
        .insert(NodeSpec::new(SHELL, ROOT).scaffold_column().color(BACKGROUND))
        .insert(
            NodeSpec::new(HEADER, SHELL)
                .fixed(48.0)
                .padding(9.0)
                .gap(12.0)
                .align_items(AlignItems::Center)
                .color([0.18, 0.2, 0.29, 1.0]),
        )
        .insert(NodeSpec::text(TITLE, HEADER, "renderd demo3", 18.0).text_color(TEXT))
        .insert(tick_label(0))
        .insert(button(ADD_BUTTON, PANEL))
        .insert(NodeSpec::text(ADD_BUTTON + 1, ADD_BUTTON, "add card", 13.0).text_color(TEXT));
    for (i, name) in TAB_NAMES.iter().enumerate() {
        p.insert(tab(i, shown_page));
        p.insert(NodeSpec::text(TABS[i] + 1, TABS[i], name, 13.0).text_color(TEXT));
    }
    p.insert(NodeSpec::new(BODY, SHELL).scaffold_row())
        .insert(sidebar(sidebar_width))
        .insert(NodeSpec::new(WALL, BODY).fixed(6.0).scaffold_column().color(WALL_COLOR));
    for (i, label) in LABELS.iter().enumerate() {
        p.insert(NodeSpec::text(LABEL_BASE + i as u32, SIDEBAR, label, 14.0).text_color(TEXT));
    }
    p.insert(NodeSpec::new(MAIN, BODY).stack());
}

/// On top of everything, so it goes in after the pages.
pub fn build_overlay(p: &mut Patches) {
    p.insert(overlay(false));
    let help = "An overlay. Press o to close it. It also toggles during a drag.";
    p.insert(NodeSpec::text(OVERLAY + 1, OVERLAY, help, 16.0).text_color(TEXT).wrap_text());
}
