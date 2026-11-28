//! System font discovery and glyph rasterization via fontdue.

use crate::canvas::Canvas;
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
    /// Buffer px per logical px; the font size is `draw::FONT_PX * scale`.
    scale: i32,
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
        let scale = 1;
        Ok(Self {
            font,
            scale,
            glyphs: HashMap::new(),
        })
    }

    /// Drops the glyph cache only when the scale changed.
    // Not called until the scale-plumbing slice lands.
    #[allow(dead_code)]
    pub fn set_scale(&mut self, scale: i32) {
        if scale != self.scale {
            self.scale = scale;
            self.glyphs.clear();
        }
    }

    fn glyph(&mut self, ch: char) -> &(Metrics, Vec<u8>) {
        let Self {
            font,
            glyphs,
            scale,
        } = self;
        let size = crate::draw::FONT_PX * *scale as f32;
        glyphs.entry(ch).or_insert_with(|| font.rasterize(ch, size))
    }

    pub fn measure(&mut self, s: &str) -> i32 {
        s.chars()
            .map(|ch| self.glyph(ch).0.advance_width as i32)
            .sum()
    }

    /// Iterate a string's glyphs with a baseline at `y`, emitting draw info
    /// per glyph. Both renderers share this so layout cannot drift.
    /// Returns the pen x after the string.
    pub fn for_each_glyph(
        &mut self,
        x: i32,
        y: i32,
        s: &str,
        max_x: i32,
        mut emit: impl FnMut(i32, i32, char, &Metrics, &[u8]),
    ) -> i32 {
        let mut pen = x;
        for ch in s.chars() {
            let (metrics, bitmap) = self.glyph(ch);
            if ch != ' ' && metrics.width > 0 {
                let top = y - metrics.ymin - metrics.height as i32;
                emit(pen + metrics.xmin, top, ch, metrics, bitmap);
            }
            pen += metrics.advance_width as i32;
            if pen > max_x {
                break;
            }
        }
        pen
    }

    /// Draw `s` with its baseline at `y`; returns the x after the last glyph.
    pub fn draw(&mut self, canvas: &mut Canvas, x: i32, y: i32, color: [u8; 3], s: &str) -> i32 {
        self.for_each_glyph(x, y, s, canvas.w(), |gx, top, _ch, metrics, bitmap| {
            canvas.glyph(gx, top, bitmap, metrics.width, metrics.height, color);
        })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_scale_keeps_cache_at_same_size() {
        let Ok(mut text) = Text::load() else {
            return; // no usable font on this machine
        };
        text.measure("ab");
        let rasterized = text.glyphs.len();
        assert!(rasterized > 0);
        text.set_scale(1);
        assert_eq!(text.glyphs.len(), rasterized);
        text.set_scale(2);
        assert_eq!(text.glyphs.len(), 0);
        assert_eq!(text.scale, 2);
    }
}
