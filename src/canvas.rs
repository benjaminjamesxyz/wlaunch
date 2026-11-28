//! CPU pixel blending. A [`Canvas`] borrows a premultiplied ARGB8888 buffer
//! (byte order B, G, R, A) and knows nothing about layout; `draw` decides
//! what to paint, this module decides how pixels combine.

use crate::icons::Icon;

/// Borrowed view of one ARGB8888 pixel buffer.
pub struct Canvas<'a> {
    /// One `[B, G, R, A]` pixel per element.
    px: &'a mut [[u8; 4]],
    w: i32,
    h: i32,
}

impl<'a> Canvas<'a> {
    pub fn new(px: &'a mut [u8], w: i32, h: i32) -> Self {
        let (px, rest) = px.as_chunks_mut::<4>();
        debug_assert!(rest.is_empty(), "buffer is not a whole number of pixels");
        Self { px, w, h }
    }

    pub fn w(&self) -> i32 {
        self.w
    }

    /// Fill with fully transparent black.
    pub fn clear(&mut self) {
        self.px.as_flattened_mut().fill(0);
    }

    /// Blend one coverage-alpha glyph (`coverage` 0..=255 per pixel).
    pub fn glyph(&mut self, x: i32, y: i32, bitmap: &[u8], gw: usize, gh: usize, color: [u8; 3]) {
        let gw = gw as i32;
        self.blit(x, y, gw, gh as i32, |gx, gy| {
            let sa = bitmap[(gy * gw + gx) as usize] as u16;
            (sa != 0).then(|| (premul(color, sa), sa))
        });
    }

    /// Blend one straight-alpha RGBA image (a decoded icon).
    pub fn rgba(&mut self, x: i32, y: i32, icon: &Icon) {
        let gw = icon.width as i32;
        self.blit(x, y, gw, icon.height as i32, |gx, gy| {
            let src = ((gy * gw + gx) * 4) as usize;
            let sa = icon.rgba[src + 3] as u16;
            (sa != 0).then(|| {
                (
                    premul([icon.rgba[src], icon.rgba[src + 1], icon.rgba[src + 2]], sa),
                    sa,
                )
            })
        });
    }

    /// Premultiplied src-over rectangle fill.
    fn rect(&mut self, x: i32, y: i32, rw: i32, rh: i32, rgba: [u8; 4]) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + rw).min(self.w);
        let y1 = (y + rh).min(self.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let [r, g, b, a] = rgba;
        let (s, sa) = (premul([r, g, b], a as u16), a as u16);
        let stride = self.w as usize;
        for row in self
            .px
            .chunks_exact_mut(stride)
            .skip(y0 as usize)
            .take((y1 - y0) as usize)
        {
            for d in &mut row[x0 as usize..x1 as usize] {
                over(d, s, sa);
            }
        }
    }

    /// Fill a rounded rectangle with anti-aliased corners. Straight edges are
    /// pixel-aligned (no AA needed); each corner is a per-pixel quarter circle
    /// sampled at pixel centers with signed-distance coverage.
    pub fn rounded_fill(&mut self, x: i32, y: i32, rw: i32, rh: i32, radius: i32, rgba: [u8; 4]) {
        let radius = radius.min(rw / 2).min(rh / 2);
        // Non-overlapping decomposition — overlapping blends would double-apply
        // the alpha and show a darker rectangle in the middle.
        self.rect(x + radius, y, rw - 2 * radius, rh, rgba);
        self.rect(x, y + radius, radius, rh - 2 * radius, rgba);
        self.rect(x + rw - radius, y + radius, radius, rh - 2 * radius, rgba);
        let [r, g, b, a] = rgba;
        let (fr, fg, fb, fa) = (r as f32, g as f32, b as f32, a as f32);
        let rr = radius as f32;
        // Circle centers tangent to the panel edges, sampled at pixel centers.
        // corner_x/y are block origins; the center offset differs per side.
        let centers = [
            (x, y, x as f32 + rr - 0.5, y as f32 + rr - 0.5),
            (
                x + rw - radius,
                y,
                x as f32 + rw as f32 - rr - 0.5,
                y as f32 + rr - 0.5,
            ),
            (
                x,
                y + rh - radius,
                x as f32 + rr - 0.5,
                y as f32 + rh as f32 - rr - 0.5,
            ),
            (
                x + rw - radius,
                y + rh - radius,
                x as f32 + rw as f32 - rr - 0.5,
                y as f32 + rh as f32 - rr - 0.5,
            ),
        ];
        for (corner_x, corner_y, cx, cy) in centers {
            for py in corner_y..corner_y + radius {
                if py < 0 || py >= self.h {
                    continue;
                }
                let dy = py as f32 - cy;
                for px in corner_x..corner_x + radius {
                    if px < 0 || px >= self.w {
                        continue;
                    }
                    let dx = px as f32 - cx;
                    let coverage = (rr - dx.hypot(dy) + 0.5).clamp(0.0, 1.0);
                    if coverage <= 0.0 {
                        continue;
                    }
                    let sa = (coverage * fa).round() as u16;
                    if sa == 0 {
                        continue;
                    }
                    let c = |f: f32| (f * coverage * fa / 255.0).round() as u8;
                    let s = [c(fb), c(fg), c(fr)];
                    over(&mut self.px[(py * self.w + px) as usize], s, sa);
                }
            }
        }
    }

    /// Scale every premultiplied pixel by a window-level alpha (open/close fade).
    pub fn fade(&mut self, alpha: u8) {
        if alpha == 255 {
            return;
        }
        let a = alpha as u16;
        for px in &mut *self.px {
            for v in px {
                *v = ((*v as u16 * a + 127) / 255) as u8;
            }
        }
    }

    /// Visit every in-bounds pixel of a `gw` x `gh` source image placed at
    /// (`x`, `y`); `src` returns the premultiplied color and alpha to blend,
    /// or `None` to leave the pixel alone.
    fn blit(
        &mut self,
        x: i32,
        y: i32,
        gw: i32,
        gh: i32,
        mut src: impl FnMut(i32, i32) -> Option<([u8; 3], u16)>,
    ) {
        for gy in 0..gh {
            let py = y + gy;
            if py < 0 || py >= self.h {
                continue;
            }
            for gx in 0..gw {
                let px = x + gx;
                if px < 0 || px >= self.w {
                    continue;
                }
                let Some((s, sa)) = src(gx, gy) else {
                    continue;
                };
                over(&mut self.px[(py * self.w + px) as usize], s, sa);
            }
        }
    }
}

/// Straight color + alpha -> premultiplied, in canvas byte order (B, G, R).
fn premul(rgb: [u8; 3], a: u16) -> [u8; 3] {
    let m = |v: u8| ((v as u16 * a + 127) / 255) as u8;
    [m(rgb[2]), m(rgb[1]), m(rgb[0])]
}

/// Premultiplied src-over of (`s`, `sa`) onto one B, G, R, A pixel `d`.
fn over(d: &mut [u8; 4], s: [u8; 3], sa: u16) {
    let ia = 255 - sa;
    // Straight-line: four independent channels the auto-vectorizer can pack.
    d[0] = (s[0] as u16 + (d[0] as u16 * ia + 127) / 255) as u8;
    d[1] = (s[1] as u16 + (d[1] as u16 * ia + 127) / 255) as u8;
    d[2] = (s[2] as u16 + (d[2] as u16 * ia + 127) / 255) as u8;
    d[3] = (sa + (d[3] as u16 * ia + 127) / 255) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Paint `buf` through a scoped canvas, then return the bytes to assert on.
    fn painted(w: i32, h: i32, buf: &mut [u8], fill: impl FnOnce(&mut Canvas<'_>)) -> &[u8] {
        fill(&mut Canvas::new(buf, w, h));
        buf
    }

    /// A rounded corner is an anti-aliased quarter circle: far corner pixels
    /// empty, arc pixels partially covered, inner pixels full.
    #[test]
    fn rounded_fill_corner_is_convex() {
        let (w, h, r) = (40, 40, 10);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let canvas = painted(w, h, &mut buf, |c| {
            c.rounded_fill(0, 0, w, h, r, [255, 255, 255, 255]);
        });
        let alpha_at = |px: i32, py: i32| canvas[((py * w + px) * 4 + 3) as usize];
        // outer diagonal corner pixels are empty
        assert_eq!(alpha_at(0, 0), 0);
        assert_eq!(alpha_at(1, 0), 0);
        assert_eq!(alpha_at(0, 1), 0);
        // fully inside: opaque
        assert_eq!(alpha_at(w / 2, 0), u8::MAX);
        assert_eq!(alpha_at(1, r - 1), u8::MAX);
        // the arc itself is partially covered (anti-aliased)
        let arc = alpha_at(7, 0);
        assert!(
            arc > 0 && arc < 255,
            "arc pixel should be partial, got {arc}"
        );
        // mirrored top-right corner: same shape, tangent to the right edge
        assert_eq!(alpha_at(w - 1, 0), 0, "outer right corner must be empty");
        assert_eq!(alpha_at(w - 4, 0), 0);
        let arc_r = alpha_at(w - 7, 0);
        assert!(
            arc_r > 0 && arc_r < 255,
            "right arc pixel partial, got {arc_r}"
        );
        // below the tangent row the corner is fully opaque
        assert_eq!(alpha_at(w - 10, 2), u8::MAX);
        // leftmost visibly painted pixel per corner row moves outward
        let mut last = r + 2;
        for py in 0..r {
            let mut first = None;
            for px in 0..w {
                if alpha_at(px, py) == u8::MAX {
                    first = Some(px);
                    break;
                }
            }
            let first = first.expect("every row paints something opaque");
            assert!(first <= last + 1, "corner must be convex, tolerance 1px AA");
            last = first;
        }
    }

    /// The background must be uniformly opaque: the corner decomposition must
    /// not double-blend the alpha (a darker rectangle core was shipped once).
    #[test]
    fn rounded_fill_alpha_is_uniform() {
        let (w, h, r) = (40, 40, 10);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let canvas = painted(w, h, &mut buf, |c| {
            c.rounded_fill(0, 0, w, h, r, [200, 100, 50, 242]);
        });
        let alpha_at = |px: i32, py: i32| canvas[((py * w + px) * 4 + 3) as usize];
        let samples = [
            (5, 5),         // left strip (corner block region)
            (w / 2, 5),     // middle column, top
            (5, h / 2),     // left strip, middle
            (w / 2, h / 2), // exact center of the old double-painted area
            (w - 5, h / 2), // right strip
            (w / 2, h - 5), // middle column, bottom
            (w - 5, h - 5), // bottom-right block
        ];
        for (px, py) in samples {
            assert_eq!(alpha_at(px, py), 242, "non-uniform alpha at ({px},{py})");
        }
    }

    #[test]
    fn rect_blends_and_clips() {
        let mut buf = [0u8; 16]; // 2x2 pixels
        let canvas = painted(2, 2, &mut buf, |c| {
            c.rect(-1, -1, 3, 3, [255, 255, 255, 128]);
        });
        let px = |i: usize| (canvas[i * 4] as u32 * (canvas[i * 4] as u32 + 1)) >> 8; // opaque check
        assert_eq!(canvas[3], 128); // alpha accumulated once per pixel
        assert_eq!(canvas[7], 128);
        assert_eq!(canvas[11], 128);
        assert_eq!(canvas[15], 128);
        assert!(px(0) < 256); // half-covered, not solid
        // Out of range no panic.
        painted(2, 2, &mut buf, |c| c.rect(5, 5, 3, 3, [0, 0, 0, 255]));
    }

    #[test]
    fn blit_rgba_blends_alpha_and_clips() {
        let mut buf = vec![0u8; 2 * 4 * 4]; // 2x2 pixels
        let icon = Icon {
            width: 2,
            height: 1,
            // half-transparent red pixel, fully transparent pixel
            rgba: vec![255, 0, 0, 128, 0, 0, 0, 0],
        };
        let canvas = painted(2, 2, &mut buf, |c| c.rgba(0, 0, &icon));
        // red: premultiplied r=128, alpha=128; nothing else painted
        assert_eq!(&canvas[..4], &[0, 0, 128, 128]);
        assert_eq!(&canvas[4..8], &[0, 0, 0, 0]);
        // clipped below the canvas
        painted(2, 2, &mut buf, |c| c.rgba(0, 5, &icon));
    }

    #[test]
    fn blit_full_coverage_replaces_color() {
        let mut buf = [0u8; 16]; // four pixels; glyph covers the first two
        let canvas = painted(4, 1, &mut buf, |c| {
            c.glyph(0, 0, &[255, 255], 2, 1, [10, 20, 30]);
        });
        assert_eq!(&canvas[..4], &[30, 20, 10, 255]);
        assert_eq!(&canvas[4..8], &[30, 20, 10, 255]);
        assert!(buf[8..].iter().all(|&b| b == 0)); // untouched
    }

    #[test]
    fn blit_clips_out_of_bounds() {
        let mut buf = [0u8; 8];
        let canvas = painted(2, 1, &mut buf, |c| {
            c.glyph(1, 0, &[255, 255], 2, 1, [10, 20, 30]);
        });
        assert_eq!(&canvas[4..], &[30, 20, 10, 255]);
    }
}
