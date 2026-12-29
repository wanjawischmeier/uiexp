use super::*;
use crate::scene::Handle;
use std::collections::HashSet;

// ---------------------------------------------------------------------------------------
// Engine (shared by the layout workers, one at a time)
// ---------------------------------------------------------------------------------------

#[derive(Default)]
struct Packer {
    x: u32,
    y: u32,
    row_h: u32,
}
impl Packer {
    fn alloc(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        let (w, h) = (w + 1, h + 1); // 1px padding against bleeding
        if w > ATLAS_SIZE || h > ATLAS_SIZE {
            return None;
        }
        if self.x + w > ATLAS_SIZE {
            self.x = 0;
            self.y += self.row_h;
            self.row_h = 0;
        }
        if self.y + h > ATLAS_SIZE {
            return None;
        }
        let p = (self.x, self.y);
        self.x += w;
        self.row_h = self.row_h.max(h);
        Some(p)
    }
}

struct FontEntry {
    font: FontRef<'static>,
    face: rustybuzz::Face<'static>,
    upem: f32,
    scale_k: f32, // ab_glyph PxScale per px of em size
}

/// Everything that determines a `Shaped` besides the engine state (scale and atlas reset
/// clear the cache, so they are not part of the key).
#[derive(Hash, PartialEq, Eq)]
struct ShapeKey {
    text: String,
    size: u32,
    flags: u32,
    color: [u32; 4],
}
impl ShapeKey {
    fn of(wt: &WireText) -> ShapeKey {
        ShapeKey { text: wt.text().to_owned(), size: wt.font_size.to_bits(), flags: wt.flags, color: wt.color.map(f32::to_bits) }
    }
}

pub struct TextEngine {
    fonts: Vec<FontEntry>, // [0] = primary (metrics), the rest are fallbacks in priority order
    cache: HashMap<(u8, u32, u32), Option<Slot>>, // (font, glyph, physical size * 4) -> slot
    shapes: HashMap<ShapeKey, Arc<Shaped>>,       // shared by all regions
    used: HashMap<Handle, Vec<Arc<Shaped>>>,      // the runs of each region's latest call
    packer: Packer,
    atlas: Arc<AtlasImage>,
    scale: f32,
    full: bool,
    touched: bool,
}

const DEFAULT_FONTS: &[&str] = &[
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/TTF/DejaVuSans.ttf",
    "/usr/share/fonts/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
    "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/google-noto/NotoSans-Regular.ttf",
];

/// Script-specific fallbacks, tried after `$RENDERD_FALLBACK_FONTS` (colon separated).
const FALLBACK_FONTS: &[&str] = &[
    "/usr/share/fonts/truetype/noto/NotoSansArabic-Regular.ttf",
    "/usr/share/fonts/noto/NotoSansArabic-Regular.ttf",
    "/usr/share/fonts/truetype/noto/NotoSansHebrew-Regular.ttf",
    "/usr/share/fonts/noto/NotoSansHebrew-Regular.ttf",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf",
    "/usr/share/fonts/truetype/freefont/FreeSans.ttf",
];

fn load_font(path: &str) -> Option<FontEntry> {
    let bytes = std::fs::read(path).ok()?;
    let data: &'static [u8] = Box::leak(bytes.into_boxed_slice()); // lives as long as the process
    let font = match FontRef::try_from_slice(data) {
        Ok(f) => f,
        Err(e) => {
            warn!("text: cannot parse font {path}: {e}");
            return None;
        }
    };
    let Some(face) = rustybuzz::Face::from_slice(data, 0) else {
        warn!("text: rustybuzz cannot parse font {path}");
        return None;
    };
    let upem = font.units_per_em().unwrap_or(1000.0).max(1.0);
    let scale_k = font.height_unscaled() / upem;
    info!("text: loaded font {path} (units/em {upem})");
    Some(FontEntry { font, face, upem, scale_k })
}

impl TextEngine {
    /// Loads `$RENDERD_FONT` (or a common system font) as the primary font, then up to
    /// MAX_FONTS-1 fallbacks. None = text nodes measure as 0x0.
    pub fn load() -> Option<TextEngine> {
        let mut primary: Vec<String> = std::env::var("RENDERD_FONT").into_iter().collect();
        primary.extend(DEFAULT_FONTS.iter().map(|s| s.to_string()));
        let mut fonts = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for p in primary {
            if let Some(f) = load_font(&p) {
                seen.push(p);
                fonts.push(f);
                break;
            }
        }
        if fonts.is_empty() {
            warn!("text: no font found (set RENDERD_FONT=/path/to/font.ttf); text nodes will be empty");
            return None;
        }

        let mut fallbacks: Vec<String> = std::env::var("RENDERD_FALLBACK_FONTS")
            .map(|v| v.split(':').filter(|s| !s.is_empty()).map(str::to_owned).collect())
            .unwrap_or_default();
        fallbacks.extend(FALLBACK_FONTS.iter().map(|s| s.to_string()));
        fallbacks.extend(DEFAULT_FONTS.iter().map(|s| s.to_string()));
        for p in fallbacks {
            if fonts.len() >= MAX_FONTS {
                break;
            }
            if seen.contains(&p) {
                continue;
            }
            if let Some(f) = load_font(&p) {
                seen.push(p);
                fonts.push(f);
            }
        }
        info!("text: {} font(s) loaded", fonts.len());

        Some(TextEngine {
            fonts,
            cache: HashMap::new(),
            shapes: HashMap::new(),
            used: HashMap::new(),
            packer: Packer::default(),
            atlas: Arc::new(AtlasImage { epoch: 0, rev: 0, pixels: vec![0; (ATLAS_SIZE * ATLAS_SIZE) as usize] }),
            scale: 1.0,
            full: false,
            touched: false,
        })
    }

    pub fn atlas(&self) -> Arc<AtlasImage> {
        self.atlas.clone()
    }

    /// Changes when the atlas is cleared: everything shaped before is then invalid.
    pub fn epoch(&self) -> u64 {
        self.atlas.epoch
    }

    /// Forget the runs of regions that no longer exist.
    pub fn retain_regions(&mut self, live: impl Fn(Handle) -> bool) {
        self.used.retain(|&region, _| live(region));
        self.drop_unused_runs();
    }

    fn drop_unused_runs(&mut self) {
        // one reference is the map's own
        self.shapes.retain(|_, run| Arc::strong_count(run) > 1);
    }

    /// Shape the texts of one region; the result is parallel to `texts`. The runs stay cached
    /// until the region's next call. `scale` is the window scale factor: glyphs are
    /// rasterized at `size * scale`. A scale change or a full atlas clears the atlas.
    pub fn shape_texts(&mut self, region: Handle, texts: &[Option<&WireText>], scale: f32) -> Vec<Option<Arc<Shaped>>> {
        let scale = if scale.is_finite() { scale.clamp(0.5, 4.0) } else { 1.0 };
        if (scale - self.scale).abs() > 1e-3 {
            self.scale = scale;
            self.reset_atlas();
        }
        self.used.remove(&region);
        self.touched = false;
        let mut retried = false;
        loop {
            self.full = false;
            let mut out: Vec<Option<Arc<Shaped>>> = vec![None; texts.len()];
            let mut runs = Vec::new();
            for (slot, wt) in out.iter_mut().zip(texts) {
                let Some(wt) = *wt else { continue };
                let key = ShapeKey::of(wt);
                let run = match self.shapes.get(&key) {
                    Some(run) => run.clone(),
                    None => {
                        let was_full = std::mem::replace(&mut self.full, false);
                        let run = Arc::new(self.shape(wt));
                        // a run with glyphs that did not fit is used now, but never cached
                        if !self.full {
                            self.shapes.insert(key, run.clone());
                        }
                        self.full |= was_full;
                        run
                    }
                };
                runs.push(run.clone());
                *slot = Some(run);
            }
            if self.full {
                if !retried && self.worth_resetting(&runs) {
                    self.reset_atlas();
                    self.touched = false;
                    retried = true;
                    continue;
                }
                warn!("text: glyph atlas too small for this scene; some glyphs are not drawn");
            }
            self.used.insert(region, runs);
            self.drop_unused_runs();
            return out;
        }
    }

    /// True if over a quarter of the cached glyphs belong to no live run, so a reset frees
    /// real space. Right after a reset this is false, so a scene that cannot fit never makes
    /// regions invalidate each other forever.
    fn worth_resetting(&self, current: &[Arc<Shaped>]) -> bool {
        let live: HashSet<[u32; 4]> = self
            .used
            .values()
            .flatten()
            .chain(current)
            .flat_map(|run| &run.glyphs)
            .filter_map(|g| g.slot)
            .map(|s| s.uv.map(f32::to_bits))
            .collect();
        let cached = self.cache.values().filter(|s| s.is_some()).count();
        live.len() * 4 < cached * 3
    }

    fn reset_atlas(&mut self) {
        self.cache.clear();
        self.shapes.clear(); // cached runs refer to atlas slots
        self.used.clear();
        self.packer = Packer::default();
        let img = Arc::make_mut(&mut self.atlas);
        img.pixels.fill(0);
        img.epoch += 1;
        img.rev += 1;
    }

    /// Font for `ch`: stay in the current font if it covers the char, else the first font
    /// that does, else the primary font (its .notdef box). Whitespace never starts a new run.
    fn pick_font(&self, ch: char, cur: Option<usize>) -> usize {
        if ch.is_whitespace() || ch.is_control() {
            return cur.unwrap_or(0);
        }
        let covers = |f: &FontEntry| f.font.glyph_id(ch).0 != 0;
        if let Some(c) = cur {
            if covers(&self.fonts[c]) {
                return c;
            }
        }
        self.fonts.iter().position(|f| covers(f)).unwrap_or(0)
    }

    fn shape(&mut self, wt: &WireText) -> Shaped {
        let text = wt.text();
        let size = if wt.font_size.is_finite() { wt.font_size.clamp(4.0, 200.0) } else { 14.0 };
        let phys = size * self.scale;

        // 1. runs: maximal stretches with one bidi level and one font
        let info = BidiInfo::new(text, None);
        let mut runs: Vec<(Range<usize>, u8, usize)> = Vec::new();
        let mut cur: Option<(usize, u8, usize)> = None;
        for (bi, ch) in text.char_indices() {
            let level = info.levels.get(bi).map_or(0, |l| l.number());
            let font = self.pick_font(ch, cur.map(|c| c.2));
            if let Some((s, l, f)) = cur {
                if l == level && f == font {
                    continue;
                }
                runs.push((s..bi, l, f));
            }
            cur = Some((bi, level, font));
        }
        if let Some((s, l, f)) = cur {
            runs.push((s..text.len(), l, f));
        }

        // 2. shape each run in its own direction; RTL output is reversed back to logical order
        let mut glyphs: Vec<ShapedGlyph> = Vec::new();
        for (range, level, fi) in runs {
            let run_text = &text[range];
            let rtl = level & 1 == 1;
            let k = size / self.fonts[fi].upem;

            let mut buf = rustybuzz::UnicodeBuffer::new();
            buf.push_str(run_text);
            buf.guess_segment_properties(); // script + language
            buf.set_direction(if rtl { rustybuzz::Direction::RightToLeft } else { rustybuzz::Direction::LeftToRight });
            let out = rustybuzz::shape(&self.fonts[fi].face, &[], buf);

            let first = glyphs.len();
            for (inf, pos) in out.glyph_infos().iter().zip(out.glyph_positions()) {
                let ch = run_text.get(inf.cluster as usize..).and_then(|s| s.chars().next());
                let kind = match ch {
                    Some('\n') => GlyphKind::Newline,
                    Some(c) if c.is_whitespace() => GlyphKind::Space,
                    _ => GlyphKind::Normal,
                };
                let slot = if kind == GlyphKind::Normal { self.slot_for(fi, inf.glyph_id, phys) } else { None };
                glyphs.push(ShapedGlyph {
                    gid: inf.glyph_id,
                    advance: if kind == GlyphKind::Newline { 0.0 } else { pos.x_advance as f32 * k },
                    x_off: pos.x_offset as f32 * k,
                    y_off: pos.y_offset as f32 * k,
                    kind,
                    level,
                    slot,
                });
            }
            if rtl {
                glyphs[first..].reverse();
            }
        }
        glyphs.truncate(MAX_RUN_GLYPHS);

        // 3. line metrics always come from the primary font
        let k0 = size / self.fonts[0].upem;
        let f0 = &self.fonts[0].font;
        let (asc, desc, gap) = (f0.ascent_unscaled() * k0, f0.descent_unscaled() * k0, f0.line_gap_unscaled() * k0);
        let col = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        Shaped {
            glyphs,
            line_height: (asc - desc + gap).max(1.0),
            baseline: asc + gap * 0.5,
            max_line_width: 0.0,
            min_word_width: 0.0,
            wrap: wt.flags & TEXT_WRAP != 0,
            align: ((wt.flags & TEXT_ALIGN_MASK) >> TEXT_ALIGN_SHIFT).min(2) as u8,
            color: wt.color.map(col),
            scale: self.scale,
            bidi: false,
        }
        .finish()
    }

    fn slot_for(&mut self, fi: usize, gid: u32, phys: f32) -> Option<Slot> {
        let key = (fi as u8, gid, (phys * 4.0).round() as u32);
        if let Some(s) = self.cache.get(&key) {
            return *s;
        }
        match self.rasterize(fi, gid, phys) {
            Ok(slot) => {
                self.cache.insert(key, slot);
                slot
            }
            Err(()) => {
                self.full = true; // not cached: retried after the reset
                None
            }
        }
    }

    fn rasterize(&mut self, fi: usize, gid: u32, phys: f32) -> Result<Option<Slot>, ()> {
        if gid > u16::MAX as u32 {
            return Ok(None);
        }
        let fe = &self.fonts[fi];
        let scale = PxScale::from(phys * fe.scale_k);
        let glyph = GlyphId(gid as u16).with_scale_and_position(scale, point(0.0, 0.0));
        let Some(og) = fe.font.outline_glyph(glyph) else { return Ok(None) }; // e.g. blank glyphs
        let b = og.px_bounds();
        let (w, h) = (b.width().ceil() as u32, b.height().ceil() as u32);
        if w == 0 || h == 0 {
            return Ok(None);
        }
        let (ax, ay) = self.packer.alloc(w, h).ok_or(())?;
        if !self.touched {
            self.touched = true;
            Arc::make_mut(&mut self.atlas).rev += 1;
        }
        let img = Arc::make_mut(&mut self.atlas);
        og.draw(|x, y, c| {
            if x < w && y < h {
                img.pixels[((ay + y) * ATLAS_SIZE + ax + x) as usize] = (c.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        });
        let s = ATLAS_SIZE as f32;
        let inv = 1.0 / self.scale; // bitmap is physical px, the slot is logical
        Ok(Some(Slot {
            uv: [ax as f32 / s, ay as f32 / s, (ax + w) as f32 / s, (ay + h) as f32 / s],
            w: w as f32 * inv,
            h: h as f32 * inv,
            left: b.min.x * inv,
            top: b.min.y * inv,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_keep_their_own_runs() {
        let Some(mut engine) = TextEngine::load() else { return }; // needs a system font
        let (a, b) = (WireText::new(1, "alpha", 14.0).0, WireText::new(2, "beta", 14.0).0);
        let mut shape = |id, text: &WireText| {
            engine.shape_texts(Handle { id, generation: 1 }, &[Some(text)], 1.0)[0].clone().unwrap()
        };
        let first = shape(1, &a);
        shape(2, &b);
        assert!(Arc::ptr_eq(&first, &shape(1, &a)));
        drop(first);
        engine.retain_regions(|region| region.id == 2);
        assert_eq!(engine.shapes.len(), 1);
    }
}
