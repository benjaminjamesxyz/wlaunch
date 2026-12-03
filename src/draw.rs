//! Frame layout shared by the GPU and software renderers.
//!
//! `build_frame` turns launcher state into a paint-op list; `render_shm`
//! rasterizes it on the CPU and `gpu::Gpu::draw` on the GPU. Both consume
//! the identical op list so layout can never drift between paths. This module
//! only decides what goes where; `canvas` owns how pixels blend.

use crate::canvas::Canvas;
use crate::font::Text;
use crate::icons::Icon;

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

/// One visible list row. `key` is the index into the app list, stable
/// across refilters.
pub struct Row<'a> {
    pub name: &'a str,
    pub icon: Option<&'a Icon>,
    pub key: usize,
}

/// Buffer size in px; `scale` is buffer px per logical px.
#[derive(Clone, Copy)]
pub struct View {
    pub w: i32,
    pub h: i32,
    pub scale: i32,
}

/// The list page to lay out.
pub struct List<'a> {
    /// Number of matches.
    pub total: usize,
    /// Unit for the match count, e.g. "apps" or "actions".
    pub noun: &'static str,
    /// The visible page.
    pub rows: &'a [Row<'a>],
}

/// Lay out the launcher UI into paint ops. `list.rows` is the visible page
/// only, `selected_row` indexes into it and `highlight_y` is in logical px.
pub fn build_frame<'a>(
    text: &mut Text,
    query: &str,
    list: &List<'a>,
    selected_row: usize,
    highlight_y: f32,
    view: View,
) -> Frame<'a> {
    let View { w, h, scale: s } = view;
    let (pad, row_h, font_px) = (PAD * s, ROW_H * s, (FONT_PX * s as f32) as i32);
    let prompt_h = PROMPT_H * s;
    let mut ops = Vec::new();
    ops.push(Op::RoundRect {
        x: 0,
        y: 0,
        w,
        h,
        radius: CORNER_RADIUS * s,
        color: BG,
    });

    let placeholder = format!("Search {}…", list.noun);
    let qx = if query.is_empty() {
        ops.push(Op::Text {
            x: pad,
            y: pad + font_px,
            color: FG_DIM,
            s: placeholder.clone(),
        });
        pad + text.measure(&placeholder)
    } else {
        ops.push(Op::Text {
            x: pad,
            y: pad + font_px,
            color: FG,
            s: query.to_owned(),
        });
        pad + text.measure(query)
    };
    if !query.is_empty() {
        ops.push(Op::RoundRect {
            x: qx + 2 * s,
            y: pad,
            w: 9 * s,
            h: font_px + 6 * s,
            radius: 0,
            color: CURSOR,
        });
    }
    let hint = format!("{} {}", list.total, list.noun);
    let hint_x = w - pad - text.measure(&hint);
    ops.push(Op::Text {
        x: hint_x,
        y: pad + font_px,
        color: FG_DIM,
        s: hint,
    });
    ops.push(Op::RoundRect {
        x: 0,
        y: prompt_h,
        w,
        h: s,
        radius: 0,
        color: RULE,
    });

    if list.total == 0 {
        let msg = if query.is_empty() {
            "No applications found"
        } else {
            "No matches"
        };
        ops.push(Op::Text {
            x: pad + 6 * s,
            y: prompt_h + pad + 8 * s,
            color: FG_DIM,
            s: msg.to_owned(),
        });
        return Frame { w, h, ops };
    }

    if list.rows.get(selected_row).is_some() {
        ops.push(Op::RoundRect {
            x: 4 * s,
            y: (highlight_y * s as f32).round() as i32,
            w: w - 8 * s,
            h: row_h,
            radius: SEL_RADIUS * s,
            color: SEL,
        });
    }

    push_rows(&mut ops, list.rows, selected_row, s, row_h, font_px);
    Frame { w, h, ops }
}

/// Emit the visible list rows.
fn push_rows<'a>(
    ops: &mut Vec<Op<'a>>,
    rows: &[Row<'a>],
    selected_row: usize,
    s: i32,
    row_h: i32,
    font_px: i32,
) {
    for (row, item) in rows.iter().enumerate() {
        let row_y = (PROMPT_H + PAD) * s + row as i32 * row_h;
        let mut text_x = PAD * s + 6 * s;
        if let Some(icon) = item.icon {
            ops.push(Op::Icon {
                x: PAD * s + 6 * s,
                y: row_y + (row_h - icon.height as i32) / 2,
                icon,
                key: item.key,
            });
            text_x += icon.width as i32 + 8 * s;
        }
        ops.push(Op::Text {
            x: text_x,
            // Text ops carry a baseline; center it in the row.
            y: row_y + row_h / 2 + font_px / 2,
            color: if row == selected_row { FG } else { FG_DIM },
            s: item.name.to_owned(),
        });
    }
}

/// Software interpretation of a frame onto a premultiplied ARGB8888 canvas.
pub fn render_shm(canvas: &mut Canvas, text: &mut Text, frame: &Frame<'_>) {
    canvas.clear();
    for op in &frame.ops {
        match op {
            Op::RoundRect {
                x,
                y,
                w: rw,
                h: rh,
                radius,
                color,
            } => canvas.rounded_fill(*x, *y, *rw, *rh, *radius, *color),
            Op::Text { x, y, color, s } => drop(text.draw(canvas, *x, *y, *color, s)),
            Op::Icon { x, y, icon, key: _ } => canvas.rgba(*x, *y, icon),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::icons::ICON_SIZE;

    fn icon(size: u32) -> Icon {
        Icon {
            width: size,
            height: size,
            rgba: vec![0; (size * size * 4) as usize],
        }
    }

    fn ops<'a>(text: &mut Text, rows: &'a [Row<'a>], view: View) -> Vec<Op<'a>> {
        let list = List {
            total: 5,
            noun: "apps",
            rows,
        };
        build_frame(text, "ap", &list, 0, 46.0, view).ops
    }

    /// Advances are truncated per glyph, so a text-derived position may sit
    /// up to one px per glyph above a clean doubling.
    fn near_double(two: i32, one: i32, glyphs: usize) -> bool {
        (two - 2 * one).abs() <= 2 * glyphs as i32
    }

    /// Every op at scale 2 is the scale-1 op with each px value doubled.
    #[test]
    fn build_frame_doubles_every_px_at_scale_2() {
        // Needs a system font; without one there is nothing to lay out.
        let Ok(mut text) = Text::load() else {
            return;
        };
        let (small, large) = (icon(ICON_SIZE), icon(ICON_SIZE * 2));
        let rows = [Row {
            name: "App",
            icon: Some(&small),
            key: 7,
        }];
        let large_rows = [Row {
            name: "App",
            icon: Some(&large),
            key: 7,
        }];
        let once = ops(
            &mut text,
            &rows,
            View {
                w: WIDTH,
                h: HEIGHT,
                scale: 1,
            },
        );
        // As `scale_factor_changed` does before the first scaled frame.
        text.set_scale(2);
        let twice = ops(
            &mut text,
            &large_rows,
            View {
                w: 2 * WIDTH,
                h: 2 * HEIGHT,
                scale: 2,
            },
        );
        assert_eq!(once.len(), twice.len());
        for (one, two) in once.iter().zip(&twice) {
            match (one, two) {
                (
                    Op::RoundRect {
                        x,
                        y,
                        w,
                        h,
                        radius,
                        color,
                    },
                    Op::RoundRect {
                        x: x2,
                        y: y2,
                        w: w2,
                        h: h2,
                        radius: radius2,
                        color: color2,
                    },
                ) => {
                    // The cursor follows the typed text.
                    let doubled_x = if *color == CURSOR {
                        near_double(*x2, *x, "ap".len())
                    } else {
                        *x2 == 2 * x
                    };
                    assert!(doubled_x, "rect x {x} -> {x2}");
                    assert_eq!(
                        (*y2, *w2, *h2, *radius2),
                        (2 * y, 2 * w, 2 * h, 2 * radius),
                        "rect {one:?}"
                    );
                    assert_eq!(color, color2, "rect {one:?}");
                }
                (
                    Op::Text { x, y, color, s },
                    Op::Text {
                        x: x2,
                        y: y2,
                        color: color2,
                        s: s2,
                    },
                ) => {
                    // The hint is right-aligned to its own width.
                    let doubled_x = if s.ends_with(" apps") {
                        near_double(*x2, *x, s.len())
                    } else {
                        *x2 == 2 * x
                    };
                    assert!(doubled_x, "text {s:?} x {x} -> {x2}");
                    assert_eq!(*y2, 2 * y, "text {s:?}");
                    assert_eq!((color, s), (color2, s2), "text {s:?}");
                }
                (
                    Op::Icon { x, y, key, .. },
                    Op::Icon {
                        x: x2,
                        y: y2,
                        key: key2,
                        ..
                    },
                ) => {
                    assert_eq!((*x2, *y2, *key2), (2 * x, 2 * y, *key), "icon {key}");
                }
                _ => panic!("op kinds differ: {one:?} vs {two:?}"),
            }
        }
    }
}
