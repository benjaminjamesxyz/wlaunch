//! System font discovery and glyph rasterization via fontdue.

use fontdue::{Font, FontSettings, Metrics};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const PREFERRED: &[&str] = &[
    "inter",
    "roboto",
    "notosans",
    "dejavusans",
    "liberationsans",
    "ubuntu",
    "freesans",
    "opensans",
    "cantarell",
];

const BANNED: &[&str] = &["italic", "bold", "oblique", "light", "thin"];

pub struct Text {
    font: Font,
    size: f32,
    ascent: i32,
    glyphs: HashMap<char, (Metrics, Vec<u8>)>,
}

impl Text {
    pub fn load() -> Result<Self, String> {
        let path = find_font()
            .ok_or("no usable font found (tried fc-match and the standard font directories)")?;
        let bytes = fs::read(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        let font = Font::from_bytes(
            bytes,
            FontSettings {
                collection_index: 0,
                scale: 32.0,
                load_substitutions: false,
            },
        )
        .map_err(|e| format!("parsing {}: {e}", path.display()))?;
        let size = crate::draw::FONT_PX;
        let ascent = font
            .horizontal_line_metrics(size)
            .map_or(size as i32, |m| m.ascent as i32);
        Ok(Self {
            font,
            size,
            ascent,
            glyphs: HashMap::new(),
        })
    }

    fn glyph(&mut self, ch: char) -> (Metrics, Vec<u8>) {
        self.glyphs
            .entry(ch)
            .or_insert_with(|| self.font.rasterize(ch, self.size))
            .clone()
    }

    pub fn measure(&mut self, s: &str) -> i32 {
        s.chars()
            .map(|ch| self.glyph(ch).0.advance_width as i32)
            .sum()
    }

    /// Draw `s` with its baseline at `y`; returns the x after the last glyph.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        canvas: &mut [u8],
        w: i32,
        h: i32,
        x: i32,
        y: i32,
        color: [u8; 3],
        s: &str,
    ) -> i32 {
        let mut pen = x;
        for ch in s.chars() {
            let (metrics, bitmap) = self.glyph(ch);
            if ch != ' ' && metrics.width > 0 {
                let top = y - metrics.ymin - metrics.height as i32;
                blit(
                    canvas,
                    w,
                    h,
                    pen + metrics.xmin,
                    top,
                    &bitmap,
                    metrics.width,
                    metrics.height,
                    color,
                );
            }
            pen += metrics.advance_width as i32;
            if pen > w {
                break;
            }
        }
        pen
    }

    /// Draw `s` vertically centered inside a `ROW_H` row starting at `row_y`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_row(
        &mut self,
        canvas: &mut [u8],
        w: i32,
        h: i32,
        x: i32,
        row_y: i32,
        color: [u8; 3],
        s: &str,
    ) -> i32 {
        let baseline = row_y + i32::midpoint(crate::draw::ROW_H, self.ascent);
        self.draw(canvas, w, h, x, baseline, color, s)
    }
}

fn font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = env::var_os("HOME") {
        let home = PathBuf::from(home);
        dirs.push(home.join(".local/share/fonts"));
        dirs.push(home.join(".fonts"));
    }
    if let Some(d) = env::var_os("XDG_DATA_HOME") {
        dirs.push(PathBuf::from(d).join("fonts"));
    }
    if let Some(d) = env::var_os("XDG_DATA_DIRS") {
        dirs.extend(env::split_paths(&d).map(|p| p.join("fonts")));
    }
    dirs.push(PathBuf::from("/usr/local/share/fonts"));
    dirs.push(PathBuf::from("/usr/share/fonts"));
    dirs
}

fn find_font() -> Option<PathBuf> {
    // fontconfig knows best: honors the user's configured sans-serif.
    // shortcut: shells out to fc-match; the directory scan below is the
    // fallback for systems without fontconfig.
    if let Ok(out) = Command::new("fc-match")
        .args(["-f", "%{file}", "sans-serif"])
        .output()
    {
        let path = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        if path.is_file() {
            return Some(path);
        }
    }
    let mut candidates: Vec<(u32, PathBuf)> = Vec::new();
    for dir in font_dirs() {
        collect_fonts(&dir, &mut candidates);
    }
    candidates.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    candidates.into_iter().next().map(|(_, p)| p)
}

fn collect_fonts(dir: &Path, out: &mut Vec<(u32, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_fonts(&path, out);
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !(ext.eq_ignore_ascii_case("ttf") || ext.eq_ignore_ascii_case("otf")) {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(name)
            .to_ascii_lowercase();
        let mut score = 0;
        for (rank, preferred) in PREFERRED.iter().enumerate() {
            if stem.contains(preferred) {
                score = (PREFERRED.len() - rank) as u32 * 2;
                break;
            }
        }
        if BANNED.iter().any(|b| stem.contains(b)) {
            score = score.saturating_sub(1);
        }
        if score > 0 {
            out.push((score, path));
        }
    }
}

/// Blend one coverage-alpha glyph into a premultiplied ARGB8888 canvas.
/// Canvas byte order (little-endian Argb8888): B, G, R, A.
#[allow(clippy::too_many_arguments)]
fn blit(
    canvas: &mut [u8],
    w: i32,
    h: i32,
    x: i32,
    y: i32,
    bitmap: &[u8],
    gw: usize,
    gh: usize,
    color: [u8; 3],
) {
    let gw = gw as i32;
    for gy in 0..gh as i32 {
        let py = y + gy;
        if py < 0 || py >= h {
            continue;
        }
        for gx in 0..gw {
            let px = x + gx;
            if px < 0 || px >= w {
                continue;
            }
            let coverage = bitmap[(gy * gw + gx) as usize] as u16;
            if coverage == 0 {
                continue;
            }
            let idx = ((py * w + px) * 4) as usize;
            let d = &mut canvas[idx..idx + 4];
            let sa = coverage;
            let sr = (color[0] as u16 * sa + 127) / 255;
            let sg = (color[1] as u16 * sa + 127) / 255;
            let sb = (color[2] as u16 * sa + 127) / 255;
            let ia = 255 - sa;
            d[0] = (sb + (d[0] as u16 * ia + 127) / 255) as u8;
            d[1] = (sg + (d[1] as u16 * ia + 127) / 255) as u8;
            d[2] = (sr + (d[2] as u16 * ia + 127) / 255) as u8;
            d[3] = (sa + (d[3] as u16 * ia + 127) / 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blit_full_coverage_replaces_color() {
        let mut canvas = [0u8; 16]; // four pixels; blit covers the first two
        blit(&mut canvas, 4, 1, 0, 0, &[255, 255], 2, 1, [10, 20, 30]);
        assert_eq!(&canvas[..4], &[30, 20, 10, 255]);
        assert_eq!(&canvas[4..8], &[30, 20, 10, 255]);
        assert!(canvas[8..].iter().all(|&b| b == 0)); // untouched
    }

    #[test]
    fn blit_clips_out_of_bounds() {
        let mut canvas = [0u8; 8];
        blit(&mut canvas, 2, 1, 1, 0, &[255, 255], 2, 1, [10, 20, 30]);
        assert_eq!(&canvas[4..], &[30, 20, 10, 255]);
    }
}
