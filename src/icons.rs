//! Freedesktop icon resolution: bitmap decoding and SVG rasterization.

use image::RgbaImage;
use image::imageops::{self, FilterType};
use resvg::tiny_skia;
use resvg::usvg;
use std::path::Path;

pub const ICON_SIZE: u32 = 24;

#[derive(Debug)]
pub struct Icon {
    pub width: u32,
    pub height: u32,
    /// Straight (non-premultiplied) RGBA pixels.
    pub rgba: Vec<u8>,
}

/// Resolve a freedesktop icon name to `size` x `size` RGBA pixels. Bitmap
/// icons are scaled to `size`; SVG icons are rendered at `size`, so both stay
/// sharp. Lookup returns the closest available size, which for bitmaps may be
/// 128 px or larger.
pub fn load(name: &str, size: u32) -> Option<Icon> {
    if name.is_empty() {
        return None;
    }
    let path = freedesktop_icons::lookup(name)
        .with_size(size as u16)
        .find()?;
    let img = match path.extension().and_then(|e| e.to_str()) {
        Some("svg") => render_svg(&std::fs::read(path).ok()?, size)?,
        _ => decode_bitmap(&path, size)?,
    };
    Some(Icon {
        width: size,
        height: size,
        rgba: img.into_raw(),
    })
}

/// Decode a bitmap icon and normalize it to `size` x `size`.
fn decode_bitmap(path: &Path, size: u32) -> Option<RgbaImage> {
    let img = image::open(path).ok()?.to_rgba8();
    Some(if img.width() == size && img.height() == size {
        img
    } else {
        imageops::resize(&img, size, size, FilterType::Triangle)
    })
}

/// Rasterize an SVG into `size` x `size`, centered and with its aspect ratio
/// kept.
///
/// shortcut: `<text>` elements are not rendered (resvg's `text` feature is
/// off, so no font stack is linked); app icons outline their glyphs. Upgrade
/// when an icon visibly misses text.
fn render_svg(svg: &[u8], size: u32) -> Option<RgbaImage> {
    let tree = usvg::Tree::from_data(svg, &usvg::Options::default()).ok()?;
    let (w, h) = (tree.size().width(), tree.size().height());
    let scale = size as f32 / w.max(h);
    let (rw, rh) = ((w * scale).round() as u32, (h * scale).round() as u32);
    let mut pixmap = tiny_skia::Pixmap::new(rw.max(1), rh.max(1))?;
    {
        let mut target = pixmap.as_mut();
        resvg::render(
            &tree,
            tiny_skia::Transform::from_scale(scale, scale),
            &mut target,
        );
    }
    // tiny-skia writes premultiplied RGBA; the canvas blends straight alpha.
    let straight = pixmap
        .take()
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|px| {
            // Premultiplied transparent pixels are zero, so a.max(1) is safe.
            let a = u16::from(px[3]).max(1);
            let unpremultiply = |c: u8| (u16::from(c) * 255 / a).min(255) as u8;
            [
                unpremultiply(px[0]),
                unpremultiply(px[1]),
                unpremultiply(px[2]),
                px[3],
            ]
        })
        .collect::<Vec<u8>>();
    let img = RgbaImage::from_raw(rw.max(1), rh.max(1), straight)?;
    let mut canvas = RgbaImage::new(size, size);
    imageops::replace(
        &mut canvas,
        &img,
        i64::from(size - rw.max(1)) / 2,
        i64::from(size - rh.max(1)) / 2,
    );
    Some(canvas)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_icon_is_none() {
        assert!(load("no-such-icon-xyz-12345", ICON_SIZE).is_none());
        assert!(load("", ICON_SIZE).is_none());
    }

    #[test]
    fn svg_renders_centered_at_the_requested_size() {
        const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8"><rect width="16" height="8" fill="#ff0000"/></svg>"##;
        let img = render_svg(SVG.as_bytes(), 8).expect("svg renders");
        assert_eq!((img.width(), img.height()), (8, 8));
        assert_eq!(img.get_pixel(4, 4).0, [255, 0, 0, 255], "bar is opaque red");
        assert_eq!(
            img.get_pixel(4, 0).0,
            [0, 0, 0, 0],
            "letterbox stays transparent"
        );
    }

    #[test]
    fn svg_pixels_are_straight_alpha() {
        const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="8" fill="#00ff00" fill-opacity="0.5"/></svg>"##;
        let img = render_svg(SVG.as_bytes(), 8).expect("svg renders");
        let [r, g, b, a] = img.get_pixel(4, 2).0;
        assert_eq!(
            (r, g, b),
            (0, 255, 0),
            "color keeps full saturation at half alpha"
        );
        assert!((127..=128).contains(&a), "half coverage, got alpha {a}");
    }
}
