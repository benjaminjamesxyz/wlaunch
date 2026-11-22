//! Frame layout shared by the GPU and software renderers.
//!
//! `build_frame` turns launcher state into a paint-op list; `render_shm`
//! rasterizes it on the CPU and `gpu::Gpu::draw` on the GPU. Both consume
//! the identical op list so layout can never drift between paths.

use crate::font::Text;
use crate::icons::{ICON_SIZE, Icon};

pub const WIDTH: i32 = 640;
pub const HEIGHT: i32 = 420;
pub const ROW_H: i32 = 34;
pub const VISIBLE_ROWS: usize = 10;
pub const FONT_PX: f32 = 16.0;
pub const PAD: i32 = 10;
pub const PROMPT_H: i32 = 36;

const BG: [u8; 4] = [16, 16, 22, 242]; // r, g, b, a (premultiplied on blit)
const CORNER_RADIUS: i32 = 14;
const SEL_RADIUS: i32 = 9;
const FG: [u8; 3] = [230, 230, 235];
const FG_DIM: [u8; 3] = [148, 148, 158];
const SEL: [u8; 4] = [46, 88, 140, 255];
const CURSOR: [u8; 4] = [120, 170, 240, 210];
const RULE: [u8; 4] = [255, 255, 255, 28];

/// One paint op; paint order in `Frame.ops` is back-to-front.
#[derive(Debug)]
pub enum Op<'a> {
    RoundRect {
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        radius: i32,
        color: [u8; 4],
    },
    Text {
        x: i32,
        y: i32,
        color: [u8; 3],
        s: String,
    },
    Icon {
        x: i32,
        y: i32,
        icon: &'a Icon,
        /// Stable per-application key for the renderer's icon atlas.
        key: usize,
    },
}

/// A fully laid-out frame; renderers own the actual rasterization.
#[derive(Debug)]
pub struct Frame<'a> {
    pub w: i32,
    pub h: i32,
    pub ops: Vec<Op<'a>>,
}

/// Lay out the launcher UI into paint ops.
#[allow(clippy::too_many_arguments)]
pub fn build_frame<'a>(
    text: &mut Text,
    query: &str,
    names: &[&str],
    icons: &'a [Option<&'a Icon>],
    selected: usize,
    highlight_y: i32,
    w: i32,
    h: i32,
) -> Frame<'a> {
    let mut ops = Vec::new();
    ops.push(Op::RoundRect {
        x: 0,
        y: 0,
        w,
        h,
        radius: CORNER_RADIUS,
        color: BG,
    });

    let placeholder = "Search apps…";
    let qx = if query.is_empty() {
        ops.push(Op::Text {
            x: PAD,
            y: PAD + FONT_PX as i32,
            color: FG_DIM,
            s: placeholder.to_owned(),
        });
        PAD + text.measure(placeholder)
    } else {
        ops.push(Op::Text {
            x: PAD,
            y: PAD + FONT_PX as i32,
            color: FG,
            s: query.to_owned(),
        });
        text.measure(query)
    };
    if !query.is_empty() {
        ops.push(Op::RoundRect {
            x: qx + 2,
            y: PAD,
            w: 9,
            h: FONT_PX as i32 + 6,
            radius: 0,
            color: CURSOR,
        });
    }
    let hint = format!("{} apps", names.len());
    let hint_x = w - PAD - text.measure(&hint);
    ops.push(Op::Text {
        x: hint_x,
        y: PAD + FONT_PX as i32,
        color: FG_DIM,
        s: hint,
    });
    ops.push(Op::RoundRect {
        x: 0,
        y: PROMPT_H,
        w,
        h: 1,
        radius: 0,
        color: RULE,
    });

    if names.is_empty() {
        let msg = if query.is_empty() {
            "No applications found"
        } else {
            "No matches"
        };
        ops.push(Op::Text {
            x: PAD + 6,
            y: PROMPT_H + PAD + 8,
            color: FG_DIM,
            s: msg.to_owned(),
        });
        return Frame { w, h, ops };
    }

    ops.push(Op::RoundRect {
        x: 4,
        y: highlight_y,
        w: w - 8,
        h: ROW_H,
        radius: SEL_RADIUS,
        color: SEL,
    });

    let page = selected / VISIBLE_ROWS * VISIBLE_ROWS;
    push_rows(&mut ops, names, icons, selected, page);
    Frame { w, h, ops }
}

/// Emit the visible list rows onto the current page.
fn push_rows<'a>(
    ops: &mut Vec<Op<'a>>,
    names: &[&str],
    icons: &'a [Option<&'a Icon>],
    selected: usize,
    page: usize,
) {
    for (row, (name, icon)) in names
        .iter()
        .zip(icons)
        .skip(page)
        .take(VISIBLE_ROWS)
        .enumerate()
    {
        let row_y = PROMPT_H + PAD + row as i32 * ROW_H;
        let idx = page + row;
        let mut text_x = PAD + 6;
        if let Some(icon) = icon {
            ops.push(Op::Icon {
                x: PAD + 6,
                y: row_y + (ROW_H - icon.height as i32) / 2,
                icon,
                key: idx,
            });
            text_x += ICON_SIZE as i32 + 8;
        }
        ops.push(Op::Text {
            x: text_x,
            // Text ops carry a baseline; center it in the row like draw_row did.
            y: row_y + ROW_H / 2 + FONT_PX as i32 / 2,
            color: if idx == selected { FG } else { FG_DIM },
            s: (*name).to_owned(),
        });
    }
}

/// Software interpretation of a frame onto a premultiplied ARGB8888 canvas.
pub fn render_shm(canvas: &mut [u8], text: &mut Text, frame: &Frame<'_>) {
    let (w, h) = (frame.w, frame.h);
    canvas.fill(0);
    for op in &frame.ops {
        match op {
            Op::RoundRect {
                x,
                y,
                w: rw,
                h: rh,
                radius,
                color,
            } => {
                rounded_fill(canvas, w, h, *x, *y, *rw, *rh, *radius, *color);
            }
            Op::Text { x, y, color, s } => {
                text.draw(canvas, w, h, *x, *y, *color, s);
            }
            Op::Icon { x, y, icon, key: _ } => {
                blit_rgba(canvas, w, h, *x, *y, icon);
            }
        }
    }
}

/// Blend one straight-alpha RGBA image into the premultiplied canvas.
pub fn blit_rgba(canvas: &mut [u8], w: i32, h: i32, x: i32, y: i32, icon: &Icon) {
    let gw = icon.width as i32;
    for gy in 0..icon.height as i32 {
        let py = y + gy;
        if py < 0 || py >= h {
            continue;
        }
        for gx in 0..gw {
            let px = x + gx;
            if px < 0 || px >= w {
                continue;
            }
            let src = ((gy * gw + gx) * 4) as usize;
            let sa = icon.rgba[src + 3] as u16;
            if sa == 0 {
                continue;
            }
            let idx = ((py * w + px) * 4) as usize;
            let d = &mut canvas[idx..idx + 4];
            let sb = (icon.rgba[src + 2] as u16 * sa + 127) / 255;
            let sg = (icon.rgba[src + 1] as u16 * sa + 127) / 255;
            let sr = (icon.rgba[src] as u16 * sa + 127) / 255;
            let ia = 255 - sa;
            d[0] = (sb + (d[0] as u16 * ia + 127) / 255) as u8;
            d[1] = (sg + (d[1] as u16 * ia + 127) / 255) as u8;
            d[2] = (sr + (d[2] as u16 * ia + 127) / 255) as u8;
            d[3] = (sa + (d[3] as u16 * ia + 127) / 255) as u8;
        }
    }
}

/// Scale every premultiplied pixel by a window-level alpha (open/close fade).
pub fn apply_window_alpha(canvas: &mut [u8], alpha: u8) {
    if alpha == 255 {
        return;
    }
    let a = alpha as u16;
    for px in canvas.as_chunks_mut::<4>().0 {
        px[0] = ((px[0] as u16 * a + 127) / 255) as u8;
        px[1] = ((px[1] as u16 * a + 127) / 255) as u8;
        px[2] = ((px[2] as u16 * a + 127) / 255) as u8;
        px[3] = ((px[3] as u16 * a + 127) / 255) as u8;
    }
}

/// Fill a rounded rectangle with anti-aliased corners. Straight edges are
/// pixel-aligned (no AA needed); each corner is a per-pixel quarter circle
/// sampled at pixel centers with signed-distance coverage.
#[allow(clippy::too_many_arguments)]
pub fn rounded_fill(
    canvas: &mut [u8],
    w: i32,
    h: i32,
    x: i32,
    y: i32,
    rw: i32,
    rh: i32,
    radius: i32,
    rgba: [u8; 4],
) {
    let radius = radius.min(rw / 2).min(rh / 2);
    // Non-overlapping decomposition — overlapping blends would double-apply
    // the alpha and show a darker rectangle in the middle.
    rect(canvas, w, h, x + radius, y, rw - 2 * radius, rh, rgba);
    rect(canvas, w, h, x, y + radius, radius, rh - 2 * radius, rgba);
    rect(
        canvas,
        w,
        h,
        x + rw - radius,
        y + radius,
        radius,
        rh - 2 * radius,
        rgba,
    );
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
            if py < 0 || py >= h {
                continue;
            }
            let dy = py as f32 - cy;
            for px in corner_x..corner_x + radius {
                if px < 0 || px >= w {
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
                let sr = (fr * coverage * fa / 255.0).round() as u16;
                let sg = (fg * coverage * fa / 255.0).round() as u16;
                let sb = (fb * coverage * fa / 255.0).round() as u16;
                let idx = ((py * w + px) * 4) as usize;
                let d = &mut canvas[idx..idx + 4];
                let ia = 255 - sa;
                d[0] = (sb + (d[0] as u16 * ia + 127) / 255) as u8;
                d[1] = (sg + (d[1] as u16 * ia + 127) / 255) as u8;
                d[2] = (sr + (d[2] as u16 * ia + 127) / 255) as u8;
                d[3] = (sa + (d[3] as u16 * ia + 127) / 255) as u8;
            }
        }
    }
}

/// Premultiplied src-over rectangle fill. Byte order: B, G, R, A.
#[allow(clippy::too_many_arguments)]
pub fn rect(canvas: &mut [u8], w: i32, h: i32, x: i32, y: i32, rw: i32, rh: i32, rgba: [u8; 4]) {
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + rw).min(w);
    let y1 = (y + rh).min(h);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let [r, g, b, a] = rgba;
    let (r, g, b, a) = (r as u16, g as u16, b as u16, a as u16);
    let sr = (r * a + 127) / 255;
    let sg = (g * a + 127) / 255;
    let sb = (b * a + 127) / 255;
    let ia = 255 - a;
    for py in y0..y1 {
        let base = (py * w + x0) as usize * 4;
        for px in 0..(x1 - x0) {
            let d = &mut canvas[base + px as usize * 4..][..4];
            d[0] = (sb + (d[0] as u16 * ia + 127) / 255) as u8;
            d[1] = (sg + (d[1] as u16 * ia + 127) / 255) as u8;
            d[2] = (sr + (d[2] as u16 * ia + 127) / 255) as u8;
            d[3] = (a + (d[3] as u16 * ia + 127) / 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::icons::Icon;

    /// A rounded corner is an anti-aliased quarter circle: far corner pixels
    /// empty, arc pixels partially covered, inner pixels full.
    #[test]
    fn rounded_fill_corner_is_convex() {
        let (w, h, r) = (40, 40, 10);
        let mut canvas = vec![0u8; (w * h * 4) as usize];
        rounded_fill(&mut canvas, w, h, 0, 0, w, h, r, [255, 255, 255, 255]);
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
        let mut canvas = vec![0u8; (w * h * 4) as usize];
        rounded_fill(&mut canvas, w, h, 0, 0, w, h, r, [200, 100, 50, 242]);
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
        let mut canvas = [0u8; 16]; // 2x2 pixels
        rect(&mut canvas, 2, 2, -1, -1, 3, 3, [255, 255, 255, 128]);
        let px = |i: usize| (canvas[i * 4] as u32 * (canvas[i * 4] as u32 + 1)) >> 8; // opaque check
        assert_eq!(canvas[3], 128); // alpha accumulated once per pixel
        assert_eq!(canvas[7], 128);
        assert_eq!(canvas[11], 128);
        assert_eq!(canvas[15], 128);
        assert!(px(0) < 256); // half-covered, not solid
        // Out of range no panic.
        rect(&mut canvas, 2, 2, 5, 5, 3, 3, [0, 0, 0, 255]);
    }

    #[test]
    fn blit_rgba_blends_alpha_and_clips() {
        let mut canvas = vec![0u8; 2 * 4 * 4]; // 2x2 pixels
        let icon = Icon {
            width: 2,
            height: 1,
            // half-transparent red pixel, fully transparent pixel
            rgba: vec![255, 0, 0, 128, 0, 0, 0, 0],
        };
        blit_rgba(&mut canvas, 2, 2, 0, 0, &icon);
        // red: premultiplied r=128, alpha=128; nothing else painted
        assert_eq!(&canvas[..4], &[0, 0, 128, 128]);
        assert_eq!(&canvas[4..8], &[0, 0, 0, 0]);
        // clipped below the canvas
        blit_rgba(&mut canvas, 2, 2, 0, 5, &icon);
    }
}
