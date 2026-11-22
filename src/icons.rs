//! Freedesktop icon resolution and decoding.

pub const ICON_SIZE: u32 = 24;

#[derive(Debug)]
pub struct Icon {
    pub width: u32,
    pub height: u32,
    /// Straight (non-premultiplied) RGBA pixels.
    pub rgba: Vec<u8>,
}

/// Resolve a freedesktop icon name to `ICON_SIZE` RGBA pixels.
/// shortcut: SVG icons are not rendered (no resvg dependency) — PNG-backed
/// themes such as hicolor/breeze cover most apps; upgrade when icons are
/// visibly missing.
pub fn load(name: &str) -> Option<Icon> {
    if name.is_empty() {
        return None;
    }
    let path = freedesktop_icons::lookup(name)
        .with_size(ICON_SIZE as u16)
        .find()?;
    let img = image::open(&path).ok()?.to_rgba8();
    // Lookup returns the closest available size, which may be 128 px or
    // larger; normalize every icon to ICON_SIZE before drawing.
    let img = if img.width() == ICON_SIZE && img.height() == ICON_SIZE {
        img
    } else {
        image::imageops::resize(
            &img,
            ICON_SIZE,
            ICON_SIZE,
            image::imageops::FilterType::Triangle,
        )
    };
    Some(Icon {
        width: ICON_SIZE,
        height: ICON_SIZE,
        rgba: img.into_raw(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_icon_is_none() {
        assert!(load("no-such-icon-xyz-12345").is_none());
        assert!(load("").is_none());
    }
}
