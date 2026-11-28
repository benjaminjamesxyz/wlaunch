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

/// Lay out the launcher UI into paint ops. `rows` is the visible page only,
/// `selected_row` indexes into it and `highlight_y` is in logical px.
pub fn build_frame<'a>(
    text: &mut Text,
    query: &str,
    total: usize,
    rows: &[Row<'a>],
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

    let placeholder = "Search apps…";
    let qx = if query.is_empty() {
        ops.push(Op::Text {
            x: pad,
            y: pad + font_px,
            color: FG_DIM,
            s: placeholder.to_owned(),
        });
        pad + text.measure(placeholder)
    } else {
        ops.push(Op::Text {
            x: pad,
            y: pad + font_px,
            color: FG,
            s: query.to_owned(),
        });
        text.measure(query)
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
    let hint = format!("{total} apps");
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

    if total == 0 {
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

    if rows.get(selected_row).is_some() {
        ops.push(Op::RoundRect {
            x: 4 * s,
            y: (highlight_y * s as f32).round() as i32,
            w: w - 8 * s,
            h: row_h,
            radius: SEL_RADIUS * s,
            color: SEL,
        });
    }

    push_rows(&mut ops, rows, selected_row, s);
    Frame { w, h, ops }
}

/// Emit the visible list rows.
fn push_rows<'a>(ops: &mut Vec<Op<'a>>, rows: &[Row<'a>], selected_row: usize, s: i32) {
    for (row, item) in rows.iter().enumerate() {
        let row_y = (PROMPT_H + PAD) * s + row as i32 * ROW_H * s;
        let (row_h, font_px) = (ROW_H * s, (FONT_PX * s as f32) as i32);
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
