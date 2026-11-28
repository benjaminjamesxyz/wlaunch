//! Freedesktop icon resolution and decoding.

pub const ICON_SIZE: u32 = 24;

#[derive(Debug)]
pub struct Icon {
    pub width: u32,
    pub height: u32,
    /// Straight (non-premultiplied) RGBA pixels.
    pub rgba: Vec<u8>,
}

/// Resolve a freedesktop icon name to `size` x `size` RGBA pixels (`size` in
/// buffer px, normally `ICON_SIZE * scale`).
/// shortcut: SVG icons are not rendered (no resvg dependency) — PNG-backed
/// themes such as hicolor/breeze cover most apps; upgrade when icons are
/// visibly missing.
pub fn load(name: &str, size: u32) -> Option<Icon> {
    if name.is_empty() {
        return None;
    }
    let path = freedesktop_icons::lookup(name)
        .with_size(size as u16)
        .find()?;
    let img = image::open(&path).ok()?.to_rgba8();
    // Lookup returns the closest available size, which may be 128 px or
    // larger; normalize every icon before drawing.
    let img = if img.width() == size && img.height() == size {
        img
    } else {
        image::imageops::resize(&img, size, size, image::imageops::FilterType::Triangle)
    };
    Some(Icon {
        width: size,
        height: size,
        rgba: img.into_raw(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_icon_is_none() {
        assert!(load("no-such-icon-xyz-12345", ICON_SIZE).is_none());
        assert!(load("", ICON_SIZE).is_none());
    }
}
