//! What the scene looks like: node ids, colours and the specs of the nodes. The state they
//! are built from is in `model`.

pub mod dashboard_page;
pub mod flex_page;
pub mod shell;

pub const ROOT: u32 = 1; // scaffold stack: the shell, the overlay and the card template
pub const HEADER: u32 = 2;
pub const TITLE: u32 = 3;
pub const TICK: u32 = 4;
pub const BODY: u32 = 5; // scaffold row
pub const SIDEBAR: u32 = 6;
pub const MAIN: u32 = 7; // scaffold stack of the two pages
pub const GRID: u32 = 8;
pub const TILES: u32 = 9; // scaffold grid
pub const FLEX_PAGE: u32 = 11; // scaffold column
pub const BOARD: u32 = 13; // app-placed: the dashboard page
pub const PAGE: [u32; 2] = [FLEX_PAGE, BOARD];
pub const WALL: u32 = 15; // between the sidebar and the rest
pub const SHELL: u32 = 16; // scaffold column
pub const OVERLAY: u32 = 17; // its text is the next id
pub const LABEL_BASE: u32 = 20;
pub const ADD_BUTTON: u32 = 25; // its label is the next id
pub const TABS: [u32; 2] = [27, 29]; // each tab's label is the next id
// Two regions meant to be slowed down, with different fallbacks. Their lines follow their id.
pub const HEAVY: u32 = 60; // scaffold row
pub const HEAVY_SKELETON: u32 = 61;
pub const SKELETON: u32 = 66; // its bars follow
pub const HEAVY_CLIP: u32 = 70;
pub const CARD_TEMPLATE: u32 = 80; // its label is the next id, as in every card

pub const TEXT: [f32; 4] = [0.92, 0.94, 1.0, 1.0];
pub const BACKGROUND: [f32; 4] = [0.08, 0.09, 0.13, 1.0];
pub const PANEL: [f32; 4] = [0.13, 0.15, 0.22, 1.0];
pub const HIGHLIGHT: [f32; 4] = [0.55, 0.5, 0.2, 1.0];
pub const HOVER: [f32; 4] = [0.3, 0.34, 0.5, 1.0];
pub const DOWN: [f32; 4] = [0.75, 0.7, 0.3, 1.0];
pub const DISABLED: [f32; 4] = [0.2, 0.2, 0.22, 1.0];
pub const WALL_COLOR: [f32; 4] = [0.28, 0.31, 0.44, 1.0];
pub const COLORS: [[f32; 4]; 4] = [
    [0.35, 0.2, 0.22, 1.0],
    [0.2, 0.32, 0.35, 1.0],
    [0.25, 0.22, 0.4, 1.0],
    [0.2, 0.34, 0.22, 1.0],
];
