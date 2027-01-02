/// Of a window: one per node, and a barrier per region.
pub const MAX_RECTS: usize = proto::caps::MAX_NODES + proto::caps::MAX_REGIONS;

/// Clip bounds (min x, min y, max x, max y) that cut nothing off.
pub const NO_CLIP: [f32; 4] = [-1.0e9, -1.0e9, 1.0e9, 1.0e9];

/// A filled rectangle in logical pixels, colour is non-premultiplied sRGB-as-authored RGBA.
/// It is drawn as an `Instance`.
#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color: [f32; 4],
    pub radius: f32,
    pub border_width: f32,
    pub border_color: [f32; 4],
    pub clip: [f32; 4],
}

impl Default for Rect {
    fn default() -> Rect {
        Rect {
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
            color: [0.0; 4],
            radius: 0.0,
            border_width: 0.0,
            border_color: [0.0; 4],
            clip: NO_CLIP,
        }
    }
}

impl Rect {
    /// Whether there is anything to see of it.
    pub fn shows(&self) -> bool {
        self.color[3] > 0.0 || (self.border_width > 0.0 && self.border_color[3] > 0.0)
    }

    /// Whether nothing shines through anywhere.
    pub fn opaque(&self) -> bool {
        self.color[3] >= 1.0 && self.radius <= 0.0 && self.border_width <= 0.0
    }
}

/// How much of the rect x, y, w, h is left after clipping to `clip` and to a surface.
pub fn drawn_area([x, y, w, h]: [f32; 4], clip: [f32; 4], surface: (f32, f32)) -> f32 {
    let w = (x + w).min(clip[2]).min(surface.0) - x.max(clip[0]).max(0.0);
    let h = (y + h).min(clip[3]).min(surface.1) - y.max(clip[1]).max(0.0);
    w.max(0.0) * h.max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_visible_part_of_a_rect_counts() {
        let surface = (100.0, 50.0);
        assert_eq!(drawn_area([10.0, 10.0, 20.0, 5.0], NO_CLIP, surface), 100.0);
        assert_eq!(drawn_area([-10.0, 40.0, 20.0, 20.0], NO_CLIP, surface), 100.0);
        assert_eq!(drawn_area([0.0, 0.0, 20.0, 20.0], [5.0, 0.0, 15.0, 10.0], surface), 100.0);
        // both sides are negative, which must not make a positive area
        assert_eq!(drawn_area([200.0, 200.0, 10.0, 10.0], [0.0, 0.0, 50.0, 50.0], surface), 0.0);
    }
}
