use super::*;

// ---------------------------------------------------------------------------------------
// Line breaking, measurement, placement (render-thread safe: bounded loops, stack only)
// ---------------------------------------------------------------------------------------

/// Greedy breaking. Calls `f(glyph range, line width without trailing spaces)` once per line;
/// there is always at least one line. `max_w = None` only breaks at newlines.
pub fn break_lines(s: &Shaped, max_w: Option<f32>, mut f: impl FnMut(Range<usize>, f32)) {
    let g = &s.glyphs;
    let limit = max_w.unwrap_or(f32::INFINITY) + WRAP_EPS;
    let mut start = 0usize;
    let mut x = 0.0f32; // advance of g[start..i], including spaces
    let mut vis = 0.0f32; // advance up to the last non-space glyph
    let mut last_break: Option<(usize, f32)> = None; // (index after the space, width before it)
    let mut i = 0usize;
    while i < g.len() {
        let gl = &g[i];
        match gl.kind {
            GlyphKind::Newline => {
                f(start..i, vis);
                start = i + 1;
                x = 0.0;
                vis = 0.0;
                last_break = None;
                i += 1;
                continue;
            }
            GlyphKind::Space => {
                x += gl.advance;
                last_break = Some((i + 1, vis));
                i += 1;
                continue;
            }
            GlyphKind::Normal => {}
        }
        if x + gl.advance > limit && i > start {
            if let Some((bi, bw)) = last_break.filter(|(bi, _)| *bi > start) {
                f(start..bi, bw);
                start = bi;
                x = g[start..i].iter().map(|g| g.advance).sum();
                vis = x; // no spaces after the last break opportunity
                last_break = None;
                continue; // re-check glyph i against the new line
            }
            f(start..i, vis); // a single word wider than the box: break mid-word
            start = i;
            x = 0.0;
            last_break = None;
        }
        x += gl.advance;
        vis = x;
        i += 1;
    }
    f(start..g.len(), vis);
}

#[derive(Clone, Copy, Debug)]
pub enum Avail {
    Definite(f32),
    MinContent,
    MaxContent,
}

fn sane(v: f32) -> f32 {
    if v.is_finite() {
        v.max(0.0)
    } else {
        0.0
    }
}

/// Taffy measure: (width, height) of the run given known dimensions and available width.
pub fn measure(s: &Shaped, known_w: Option<f32>, known_h: Option<f32>, avail_w: Avail) -> (f32, f32) {
    let w = match known_w {
        Some(w) => sane(w),
        None if !s.wrap => s.max_line_width,
        None => match avail_w {
            Avail::Definite(w) => s.max_line_width.min(sane(w)),
            Avail::MinContent => s.min_word_width,
            Avail::MaxContent => s.max_line_width,
        },
    };
    let h = match known_h {
        Some(h) => sane(h),
        None => {
            let mut lines = 0u32;
            break_lines(s, s.wrap.then_some(w), |_, _| lines += 1);
            lines as f32 * s.line_height
        }
    };
    (w, h)
}

/// UAX #9 rule L2 on one line: from the highest level down to the lowest odd level, reverse
/// every maximal run of glyphs at that level or higher. `order` holds glyph indices and is
/// permuted into visual order (levels travel with the glyphs).
pub(super) fn reorder(glyphs: &[ShapedGlyph], order: &mut [u16]) {
    let (mut hi, mut lo_odd) = (0u8, u8::MAX);
    for &gi in order.iter() {
        let l = glyphs[gi as usize].level;
        hi = hi.max(l);
        if l & 1 == 1 {
            lo_odd = lo_odd.min(l);
        }
    }
    let mut lvl = hi;
    while lvl >= lo_odd {
        let n = order.len();
        let mut i = 0;
        while i < n {
            if glyphs[order[i] as usize].level >= lvl {
                let s = i;
                while i < n && glyphs[order[i] as usize].level >= lvl {
                    i += 1;
                }
                order[s..i].reverse();
            } else {
                i += 1;
            }
        }
        lvl -= 1; // lo_odd >= 1, so this stops before underflow
    }
}

/// Quad origins (relative to the node's top-left) for every visible glyph, laid out for a
/// node `width` wide, snapped to the physical pixel grid.
pub fn place(s: &Shaped, width: f32, mut emit: impl FnMut(f32, f32, &Slot)) {
    let mut line = 0usize;
    let snap = |v: f32| (v * s.scale).round() / s.scale;
    break_lines(s, s.wrap.then_some(width), |range, lw| {
        let ox = match s.align {
            1 => (width - lw) * 0.5,
            2 => width - lw,
            _ => 0.0,
        }
        .max(0.0);
        let base = line as f32 * s.line_height + s.baseline;

        let mut order = [0u16; MAX_RUN_GLYPHS]; // shaping truncates runs to this size
        let n = range.len().min(MAX_RUN_GLYPHS);
        for k in 0..n {
            order[k] = (range.start + k) as u16;
        }
        if s.bidi {
            reorder(&s.glyphs, &mut order[..n]);
        }

        let mut pen = ox;
        for &gi in &order[..n] {
            let g = &s.glyphs[gi as usize];
            if let Some(slot) = &g.slot {
                emit(snap(pen + g.x_off + slot.left), snap(base - g.y_off + slot.top), slot);
            }
            pen += g.advance;
        }
        line += 1;
    });
}

/// Glyph quads for a whole scene, in node (= paint) order, plus the batches that interleave
/// them with the rects. `rects` is the absolute draw list (parallel to nodes).
pub fn emit_glyphs(texts: &[Option<Arc<Shaped>>], hidden: &[bool], rects: &[Rect], out: &mut GlyphList) {
    out.quads.clear();
    out.batches.clear();
    for (i, t) in texts.iter().enumerate() {
        let Some(sh) = t else { continue };
        if hidden.get(i).copied().unwrap_or(true) {
            continue;
        }
        let Some(r) = rects.get(i) else { continue };
        let start = out.quads.len();
        place(sh, r.w, |gx, gy, slot| {
            if out.quads.len() < MAX_GLYPHS {
                out.quads.push(GlyphInst { rect: [r.x + gx, r.y + gy, slot.w, slot.h], uv: slot.uv, color: sh.color, clip: NO_CLIP });
            }
        });
        if out.quads.len() > start {
            out.batches.push(Batch { rects_end: i as u32 + 1, glyph_start: start as u32, glyph_end: out.quads.len() as u32 });
        }
    }
}

impl Shaped {
    pub(super) fn finish(mut self) -> Shaped {
        let mut widest = 0.0f32;
        break_lines(&self, None, |_, w| widest = widest.max(w));
        self.max_line_width = widest;
        let (mut cur, mut min_word) = (0.0f32, 0.0f32);
        for g in &self.glyphs {
            if g.kind == GlyphKind::Normal {
                cur += g.advance;
                min_word = min_word.max(cur);
            } else {
                cur = 0.0;
            }
        }
        self.min_word_width = min_word;
        self.bidi = self.glyphs.iter().any(|g| g.level > 0);
        self
    }
}

