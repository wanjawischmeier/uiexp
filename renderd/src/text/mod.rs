//! Text: shaping (rustybuzz, a HarfBuzz port), rasterization (ab_glyph) into atlas pages,
//! greedy line breaking, bidi reordering, measurement and glyph placement.
//!
//! All of it runs on the layout workers:
//! - `Fonts` are shared by all windows and never change.
//! - `WindowText` belongs to one window. It splits every text node into runs (bidi level x
//!   font), shapes each run, makes sure each glyph is in the window's atlas pages, and hands
//!   out `Arc<Shaped>`. Unchanged runs come from a cache. One worker at a time may use it.
//! - Breaking lines and emitting region-local glyphs needs neither. The render thread only
//!   uploads new bitmaps, and moves and clips glyphs.
//!
//! Units: advances, metrics and slots are in logical px. Bitmaps are rasterized at
//! `size * scale` (physical px) and glyph origins are snapped to the physical pixel grid.
//!
//! Known limits: no L1 whitespace rule per wrapped line, alignment is not mirrored for RTL
//! paragraphs, no emoji/colour fonts, no script-specific line breaking (CJK breaks only at
//! spaces or mid-word).

use ab_glyph::{point, Font, FontRef, GlyphId, PxScale};
use log::{info, warn};
use proto::scene::{WireText, MAX_TEXTS, MAX_TEXT_BYTES, TEXT_ALIGN_MASK, TEXT_ALIGN_SHIFT, TEXT_WRAP};
use crate::gfx::{Rect, NO_CLIP};
use std::{collections::HashMap, ops::Range, sync::Arc};
use unicode_bidi::BidiInfo;

pub const MAX_GLYPHS: usize = 8192; // of a window
pub const MAX_RUN_GLYPHS: usize = 256; // glyphs per text node (shaping output is truncated)
const MAX_FONTS: usize = 6;
const _: () = assert!(MAX_GLYPHS >= MAX_TEXTS * MAX_TEXT_BYTES);
const WRAP_EPS: f32 = 0.05; // float slack so a measured width never re-wraps itself

mod atlas;
mod data;
mod engine;
mod fonts;
mod linebreak;

pub use atlas::{Bitmap, PagePool, Upload, PAGE_SIZE, POOL_PAGES};
pub use data::*;
pub use engine::*;
pub use fonts::Fonts;
pub use linebreak::*;
#[cfg(test)]
use linebreak::reorder;

// ---------------------------------------------------------------------------------------
// Tests (no font needed: monospace runs built by hand)
// ---------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn mono(text: &str, adv: f32, wrap: bool) -> Shaped {
        let glyphs = text
            .chars()
            .map(|c| ShapedGlyph {
                gid: 0,
                advance: if c == '\n' { 0.0 } else { adv },
                x_off: 0.0,
                y_off: 0.0,
                kind: match c {
                    '\n' => GlyphKind::Newline,
                    c if c.is_whitespace() => GlyphKind::Space,
                    _ => GlyphKind::Normal,
                },
                level: 0,
                slot: None,
            })
            .collect();
        Shaped {
            glyphs,
            line_height: 20.0,
            baseline: 15.0,
            max_line_width: 0.0,
            min_word_width: 0.0,
            wrap,
            align: 0,
            color: [1.0; 4],
            scale: 1.0,
            bidi: false,
        }
        .finish()
    }

    fn lines(s: &Shaped, w: Option<f32>) -> Vec<(Range<usize>, f32)> {
        let mut v = Vec::new();
        break_lines(s, w, |r, lw| v.push((r, lw)));
        v
    }

    #[test]
    fn breaks_at_spaces() {
        let s = mono("aa bb cc", 10.0, true);
        assert_eq!((s.max_line_width, s.min_word_width), (80.0, 20.0));
        assert_eq!(lines(&s, Some(50.0)), vec![(0..6, 50.0), (6..8, 20.0)]);
        assert_eq!(lines(&s, None).len(), 1);
    }

    #[test]
    fn breaks_inside_a_long_word_and_at_newlines() {
        let s = mono("abcdef", 10.0, true);
        assert_eq!(lines(&s, Some(25.0)).len(), 3);
        let s = mono("a\nb", 10.0, false);
        assert_eq!(lines(&s, None), vec![(0..1, 10.0), (2..3, 10.0)]);
    }

    #[test]
    fn measure_matches_placement_width() {
        let s = mono("aa bb cc", 10.0, true);
        let (w, h) = measure(&s, None, None, Avail::Definite(50.0));
        assert_eq!((w, h), (50.0, 40.0));
        assert_eq!(measure(&s, None, None, Avail::MinContent).0, 20.0);
        assert_eq!(measure(&s, None, None, Avail::MaxContent), (80.0, 20.0));
        assert_eq!(lines(&s, Some(w)).len(), 2);
    }

    #[test]
    fn rtl_runs_are_reversed_visually() {
        // logical "ab" (LTR) + "cd" (RTL): visual order is a b d c
        let mut s = mono("abcd", 10.0, false);
        s.glyphs[2].level = 1;
        s.glyphs[3].level = 1;
        let mut order = [0u16, 1, 2, 3];
        reorder(&s.glyphs, &mut order);
        assert_eq!(order, [0, 1, 3, 2]);

        // all-RTL line is fully reversed; nested level 2 (LTR inside RTL) is restored
        let mut s = mono("abcd", 10.0, false);
        for (g, l) in s.glyphs.iter_mut().zip([1u8, 2, 2, 1]) {
            g.level = l;
        }
        let mut order = [0u16, 1, 2, 3];
        reorder(&s.glyphs, &mut order);
        assert_eq!(order, [3, 1, 2, 0]);
    }
}