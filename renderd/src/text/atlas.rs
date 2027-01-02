//! Glyph bitmaps. They live in pages of a texture array on the GPU and nowhere else: renderd
//! only remembers what is where, and sends new bitmaps to the render thread once. All windows
//! take their pages from one pool.

use super::fonts::FontEntry;
use super::*;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};

pub const PAGE_SIZE: u32 = 256;
pub const POOL_PAGES: u32 = 256; // for all windows; 16 MB, and as many layers as wgpu promises
const FIRST_PAGES: usize = POOL_PAGES as usize / 2; // kept for the first pages of windows
const WINDOW_PAGES: usize = 16;
const RING: u32 = 1; // empty texels around each bitmap, against bleeding
const MAX_BITMAP: f32 = (PAGE_SIZE - 2 * RING - 2) as f32; // leaves room for rounding

/// Every window has a first page for as long as it lives, and grows from what is left. As some
/// pages are kept for first ones, windows that grow don't keep new ones from opening.
pub struct PagePool(Mutex<Pool>);

struct Pool {
    free: Vec<u16>, // layers
    windows: usize, // that have a first page
}

impl PagePool {
    pub fn new() -> Arc<PagePool> {
        Arc::new(PagePool(Mutex::new(Pool { free: (0..POOL_PAGES as u16).rev().collect(), windows: 0 })))
    }

    fn take(self: &Arc<PagePool>, first: bool) -> Option<Page> {
        let mut pool = self.0.lock().unwrap();
        if !first && pool.free.len() <= FIRST_PAGES.saturating_sub(pool.windows) {
            return None;
        }
        let layer = pool.free.pop()?;
        pool.windows += usize::from(first);
        Some(Page { layer, first, packer: Packer::default(), pool: self.clone() })
    }
}

/// Goes back to the pool when dropped.
struct Page {
    layer: u16,
    first: bool, // of its window
    packer: Packer,
    pool: Arc<PagePool>,
}

impl Drop for Page {
    fn drop(&mut self) {
        let mut pool = self.pool.0.lock().unwrap();
        pool.free.push(self.layer);
        pool.windows -= usize::from(self.first);
    }
}

/// Fills a page with shelves, from the top.
#[derive(Default)]
struct Packer {
    x: u32,
    y: u32,
    row_h: u32,
}

impl Packer {
    fn alloc(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        let (x, y, row_h) = if self.x + w <= PAGE_SIZE {
            (self.x, self.y, self.row_h)
        } else {
            (0, self.y + self.row_h, 0)
        };
        if w > PAGE_SIZE || y + h > PAGE_SIZE {
            return None;
        }
        *self = Packer { x: x + w, y, row_h: row_h.max(h) };
        Some((x, y))
    }
}

/// Pixels for a part of a page, R8.
pub struct Bitmap {
    pub layer: u16,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub pixels: Vec<u8>, // w * h
}

/// New glyphs for the GPU. A window's uploads have to be applied in the order they are sent,
/// and only once it shows nothing from an earlier epoch.
pub struct Upload {
    pub epoch: u64,
    pub bitmaps: Vec<Bitmap>,
}

/// The pages of one window.
pub(super) struct Atlas {
    pool: Arc<PagePool>,
    pages: Vec<Page>,
    pub count: Arc<AtomicUsize>, // of the pages, for others to read
    new: Vec<Bitmap>, // not sent yet
}

impl Atlas {
    /// None if there is no page left for another window.
    pub fn new(pool: Arc<PagePool>) -> Option<Atlas> {
        let pages = vec![pool.take(true)?];
        Some(Atlas { pool, pages, count: Arc::new(AtomicUsize::new(1)), new: Vec::new() })
    }

    /// Start over in the same pages. None goes back to the pool: older content, which is on
    /// screen until new content arrives, still refers to them.
    pub fn clear(&mut self) {
        for page in &mut self.pages {
            page.packer = Packer::default();
        }
        self.new.clear();
    }

    /// The bitmaps added since the last call, joined where they are next to each other.
    pub fn take_new(&mut self) -> Vec<Bitmap> {
        let out = join(&self.new);
        self.new.clear();
        out
    }

    fn alloc(&mut self, w: u32, h: u32) -> Option<(u16, u32, u32)> {
        for page in &mut self.pages {
            if let Some((x, y)) = page.packer.alloc(w, h) {
                return Some((page.layer, x, y));
            }
        }
        if self.pages.len() >= WINDOW_PAGES {
            return None;
        }
        let mut page = self.pool.take(false)?;
        let at = page.packer.alloc(w, h).map(|(x, y)| (page.layer, x, y));
        self.pages.push(page);
        self.count.store(self.pages.len(), Ordering::Relaxed);
        at
    }

    /// `phys` is the font size in physical px, `scale` of those make a logical px. Ok(None)
    /// for a glyph without an image, Err if there is no room.
    pub fn rasterize(&mut self, font: &FontEntry, gid: u32, phys: f32, scale: f32) -> Result<Option<Slot>, ()> {
        if gid > u16::MAX as u32 {
            return Ok(None);
        }
        let outline = |phys: f32| {
            let px = PxScale::from(phys * font.scale_k);
            font.font.outline_glyph(GlyphId(gid as u16).with_scale_and_position(px, point(0.0, 0.0)))
        };
        let Some(mut og) = outline(phys) else { return Ok(None) }; // e.g. blank glyphs
        let size = og.px_bounds();
        // one that is too large for a page is rasterized smaller, and stretched when drawn
        let fit = (MAX_BITMAP / size.width().max(size.height())).min(1.0);
        if fit < 1.0 {
            let Some(smaller) = outline(phys * fit) else { return Ok(None) };
            og = smaller;
        }
        let b = og.px_bounds();
        let (w, h) = (b.width().ceil() as u32, b.height().ceil() as u32);
        if w == 0 || h == 0 {
            return Ok(None);
        }
        let (full_w, full_h) = (w + 2 * RING, h + 2 * RING);
        let (layer, x, y) = self.alloc(full_w, full_h).ok_or(())?;
        let mut pixels = vec![0; (full_w * full_h) as usize];
        og.draw(|px, py, c| {
            if px < w && py < h {
                pixels[((py + RING) * full_w + px + RING) as usize] = (c.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        });
        self.new.push(Bitmap { layer, x, y, w: full_w, h: full_h, pixels });
        let inv = 1.0 / (scale * fit); // from bitmap to logical px
        let (x, y) = (x + RING, y + RING);
        Ok(Some(Slot {
            uv: [x, y, x + w, y + h].map(|v| v as u16),
            layer,
            w: w as f32 * inv,
            h: h as f32 * inv,
            left: b.min.x * inv,
            top: b.min.y * inv,
        }))
    }
}

/// Join neighbours on a shelf, so that a text takes a few uploads and not one per glyph. What
/// is below a lower one belongs to the same shelf, so it is empty.
fn join(bitmaps: &[Bitmap]) -> Vec<Bitmap> {
    let mut out = Vec::new();
    let mut rest = bitmaps;
    while let Some(&Bitmap { layer, x, y, .. }) = rest.first() {
        let (mut n, mut end, mut h) = (0, x, 0);
        while let Some(b) = rest.get(n).filter(|b| (b.layer, b.x, b.y) == (layer, end, y)) {
            (n, end, h) = (n + 1, end + b.w, h.max(b.h));
        }
        let w = end - x;
        let mut pixels = vec![0; (w * h) as usize];
        for b in &rest[..n] {
            for (row, line) in b.pixels.chunks_exact(b.w as usize).enumerate() {
                let at = row * w as usize + (b.x - x) as usize;
                pixels[at..at + line.len()].copy_from_slice(line);
            }
        }
        out.push(Bitmap { layer, x, y, w, h, pixels });
        rest = &rest[n..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_grows_to_its_quota_and_gives_its_pages_back() {
        let pool = PagePool::new();
        let free = || pool.0.lock().unwrap().free.len();
        let all = free();
        let mut atlas = Atlas::new(pool.clone()).unwrap();
        assert_eq!(free(), all - 1);
        let half = PAGE_SIZE / 2 + 1; // only one fits on a page
        let layers: Vec<_> = (0..WINDOW_PAGES).map(|_| atlas.alloc(half, half).unwrap().0).collect();
        assert!(layers.windows(2).all(|l| l[0] != l[1]));
        assert!(atlas.alloc(half, half).is_none());
        assert!(atlas.alloc(half, 10).is_some()); // there is still room for a low one
        atlas.clear();
        assert_eq!(atlas.alloc(half, half).unwrap().0, layers[0]);
        assert_eq!(free(), all - WINDOW_PAGES);
        drop(atlas);
        assert_eq!(free(), all);
    }

    #[test]
    fn windows_that_grow_leave_first_pages_for_others() {
        let pool = PagePool::new();
        let mut greedy: Vec<_> = (0..FIRST_PAGES / 2).map(|_| Atlas::new(pool.clone()).unwrap()).collect();
        for atlas in &mut greedy {
            while atlas.alloc(PAGE_SIZE, PAGE_SIZE).is_some() {}
        }
        let more: Vec<_> = std::iter::from_fn(|| Atlas::new(pool.clone())).collect();
        assert_eq!(greedy.len() + more.len(), FIRST_PAGES);
        drop(greedy);
        assert!(Atlas::new(pool.clone()).is_some());
    }

    #[test]
    fn a_failed_alloc_uses_nothing_up() {
        let mut packer = Packer::default();
        assert_eq!(packer.alloc(200, 150), Some((0, 0)));
        assert_eq!(packer.alloc(100, 150), None);
        assert_eq!(packer.alloc(50, 150), Some((200, 0)));
        assert_eq!(packer.alloc(100, 100), Some((0, 150)));
    }

    #[test]
    fn neighbours_on_a_shelf_are_joined() {
        let bitmap = |layer, x, y, w, h, v| Bitmap { layer, x, y, w, h, pixels: vec![v; (w * h) as usize] };
        let out = join(&[
            bitmap(0, 5, 0, 1, 2, 1),
            bitmap(0, 6, 0, 2, 1, 2),
            bitmap(0, 0, 2, 1, 1, 3),
            bitmap(1, 1, 2, 1, 1, 4),
        ]);
        let boxes: Vec<_> = out.iter().map(|b| (b.layer, b.x, b.y, b.w, b.h)).collect();
        assert_eq!(boxes, [(0, 5, 0, 3, 2), (0, 0, 2, 1, 1), (1, 1, 2, 1, 1)]);
        assert_eq!(out[0].pixels, [1, 2, 2, 1, 0, 0]);
    }
}
