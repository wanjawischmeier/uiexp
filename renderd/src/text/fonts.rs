//! The fonts, loaded once and shared by all windows without a lock.

use super::*;

pub(super) struct FontEntry {
    pub font: FontRef<'static>,
    pub face: rustybuzz::Face<'static>,
    pub upem: f32,
    pub scale_k: f32, // ab_glyph PxScale per px of em size
}

/// [0] is the primary font (metrics), the rest are fallbacks in priority order.
pub struct Fonts(pub(super) Vec<FontEntry>);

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

impl Fonts {
    /// Loads `$RENDERD_FONT` (or a common system font) as the primary font, then up to
    /// MAX_FONTS-1 fallbacks. None = text nodes measure as 0x0.
    pub fn load() -> Option<Fonts> {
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

        Some(Fonts(fonts))
    }

    /// Font for `ch`: stay in the current font if it covers the char, else the first font
    /// that does, else the primary font (its .notdef box). Whitespace never starts a new run.
    pub(super) fn pick(&self, ch: char, cur: Option<usize>) -> usize {
        if ch.is_whitespace() || ch.is_control() {
            return cur.unwrap_or(0);
        }
        let covers = |f: &FontEntry| f.font.glyph_id(ch).0 != 0;
        if let Some(c) = cur {
            if covers(&self.0[c]) {
                return c;
            }
        }
        self.0.iter().position(|f| covers(f)).unwrap_or(0)
    }
}
