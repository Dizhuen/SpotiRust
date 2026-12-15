//! Dynamic runtime Unicode glyph fallback (CJK, Korean, Japanese, Arabic, Hebrew, Thai, etc.)
//! using LG webOS 3.5 / Linux system fonts in `/usr/share/fonts` via pure-Rust `fontdue`.
//!
//! Shares a single `ATLAS_W x TOTAL_ATLAS_H` (2048x2048) alpha texture with the baked Roboto
//! atlas: top region (`0..ATLAS_H`) holds baked Latin/Extended/Cyrillic/Greek/Symbol glyphs,
//! and bottom region (`ATLAS_H..TOTAL_ATLAS_H`) packs dynamically rasterized glyphs on demand
//! with zero allocations in the steady-state 60 FPS render loop.

use crate::font_atlas::{decode_atlas_alpha, find_glyph, GlyphMetric, ATLAS_H, ATLAS_W, BAKED_SIZE};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const DYNAMIC_ATLAS_W: u32 = ATLAS_W;
pub const DYNAMIC_ATLAS_H: u32 = if ATLAS_H < 2048 { 2048 } else { ATLAS_H };
const PAD: u32 = 3;
const MAX_LOADED_SYSTEM_FONTS: usize = 8;

pub struct DynamicFontAtlas {
    pixels: Vec<u8>,
    cache: HashMap<u32, Option<GlyphMetric>>,
    shelf_x: u32,
    shelf_y: u32,
    shelf_row_h: u32,
    dirty: bool,
    fonts_scanned: bool,
    fonts: Vec<fontdue::Font>,
}

impl DynamicFontAtlas {
    pub fn new() -> Self {
        let mut pixels = decode_atlas_alpha();
        let total = (DYNAMIC_ATLAS_W as usize) * (DYNAMIC_ATLAS_H as usize);
        if pixels.len() < total {
            pixels.resize(total, 0);
        }
        Self {
            pixels,
            cache: HashMap::with_capacity(256),
            shelf_x: PAD,
            shelf_y: ATLAS_H + PAD,
            shelf_row_h: 0,
            dirty: true,
            fonts_scanned: false,
            fonts: Vec::new(),
        }
    }

    pub fn width(&self) -> u32 {
        DYNAMIC_ATLAS_W
    }

    pub fn height(&self) -> u32 {
        DYNAMIC_ATLAS_H
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    pub fn take_dirty(&mut self) -> bool {
        let d = self.dirty;
        self.dirty = false;
        d
    }

    /// Look up a glyph from the baked static atlas first; if missing, rasterize from
    /// system fonts on demand and pack into the dynamic shelf.
    pub fn get_or_rasterize(&mut self, ch: char, bold: bool) -> Option<GlyphMetric> {
        if let Some(g) = find_glyph(ch, bold) {
            return Some(*g);
        }
        let cp = ch as u32;
        if let Some(cached) = self.cache.get(&cp) {
            return *cached;
        }
        if !self.fonts_scanned {
            self.scan_system_fonts();
        }
        let metric = self.rasterize_char(ch);
        self.cache.insert(cp, metric);
        metric
    }

    /// Fast read-only lookup (baked static atlas + already-cached dynamic glyphs).
    pub fn lookup_cached(&self, ch: char, bold: bool) -> Option<GlyphMetric> {
        if let Some(g) = find_glyph(ch, bold) {
            return Some(*g);
        }
        self.cache.get(&(ch as u32)).copied().flatten()
    }

    /// Pre-warms any missing glyphs in `text` before a GPU batch pass so `lookup_cached`
    /// stays immutable and zero-allocation during vertex generation.
    pub fn warm_text(&mut self, text: &str, bold: bool) {
        for ch in text.chars() {
            if find_glyph(ch, bold).is_none() && !self.cache.contains_key(&(ch as u32)) {
                let _ = self.get_or_rasterize(ch, bold);
            }
        }
    }

    fn scan_system_fonts(&mut self) {
        self.fonts_scanned = true;
        let mut candidates: Vec<(u8, PathBuf)> = Vec::new();
        for root in [
            "/usr/share/fonts",
            "/usr/local/share/fonts",
            "/media/developer/apps/usr/palm/applications/com.spotirust.app/fonts",
        ] {
            collect_font_files(Path::new(root), 0, &mut candidates);
        }
        // Lower priority number = loaded first (CJK/Fallback/LG webOS fonts first!)
        candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, path) in candidates {
            if self.fonts.len() >= MAX_LOADED_SYSTEM_FONTS {
                break;
            }
            // Skip huge >24 MB font files to respect the 50 MB webOS RSS budget
            let meta_len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(u64::MAX);
            if meta_len == 0 || meta_len > 24 * 1024 * 1024 {
                continue;
            }
            if let Ok(bytes) = std::fs::read(&path) {
                let settings = fontdue::FontSettings {
                    collection_index: 0,
                    scale: BAKED_SIZE,
                    ..fontdue::FontSettings::default()
                };
                if let Ok(font) = fontdue::Font::from_bytes(bytes, settings) {
                    self.fonts.push(font);
                }
            }
        }
    }

    fn rasterize_char(&mut self, ch: char) -> Option<GlyphMetric> {
        let mut found_idx = None;
        for (i, font) in self.fonts.iter().enumerate() {
            if font.lookup_glyph_index(ch) != 0 {
                found_idx = Some(i);
                break;
            }
        }
        let font_idx = found_idx?;
        let (metrics, bitmap) = self.fonts[font_idx].rasterize(ch, BAKED_SIZE);
        let gw = metrics.width as u32;
        let gh = metrics.height as u32;
        let adv_16 = (metrics.advance_width * 16.0).round().clamp(0.0, u16::MAX as f32) as u16;
        if gw == 0 || gh == 0 {
            return Some(GlyphMetric {
                cp: ch as u32,
                bold: false,
                x: 0,
                y: 0,
                w: 0,
                h: 0,
                xoff: 0,
                yoff: 0,
                adv_16,
            });
        }
        // Reset dynamic shelf if full
        if self.shelf_x + gw + PAD > DYNAMIC_ATLAS_W {
            self.shelf_x = PAD;
            self.shelf_y += self.shelf_row_h + PAD;
            self.shelf_row_h = 0;
        }
        if self.shelf_y + gh + PAD > DYNAMIC_ATLAS_H {
            // Clear dynamic half and recycle
            let start = (ATLAS_H as usize) * (DYNAMIC_ATLAS_W as usize);
            self.pixels[start..].fill(0);
            self.cache.clear();
            self.shelf_x = PAD;
            self.shelf_y = ATLAS_H + PAD;
            self.shelf_row_h = 0;
        }
        let gx = self.shelf_x;
        let gy = self.shelf_y;
        self.shelf_x += gw + PAD;
        if gh > self.shelf_row_h {
            self.shelf_row_h = gh;
        }
        for row in 0..gh {
            let dst_off = ((gy + row) as usize) * (DYNAMIC_ATLAS_W as usize) + (gx as usize);
            let src_off = (row as usize) * (gw as usize);
            self.pixels[dst_off..dst_off + (gw as usize)]
                .copy_from_slice(&bitmap[src_off..src_off + (gw as usize)]);
        }
        self.dirty = true;

        // Convert fontdue baseline-relative ymin to PIL top-origin yoff (ascent ~ 0.82 * BAKED_SIZE)
        let ascent = (BAKED_SIZE * 0.82).round() as i32;
        let yoff = (ascent - metrics.ymin - metrics.height as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        let xoff = metrics.xmin.clamp(i16::MIN as i32, i16::MAX as i32) as i16;

        Some(GlyphMetric {
            cp: ch as u32,
            bold: false,
            x: gx as u16,
            y: gy as u16,
            w: gw as u16,
            h: gh as u16,
            xoff,
            yoff,
            adv_16,
        })
    }
}

impl Default for DynamicFontAtlas {
    fn default() -> Self {
        Self::new()
    }
}

fn collect_font_files(dir: &Path, depth: usize, out: &mut Vec<(u8, PathBuf)>) {
    if depth > 4 || !dir.is_dir() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_font_files(&path, depth + 1, out);
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            let ext_l = ext.to_ascii_lowercase();
            if matches!(ext_l.as_str(), "ttf" | "otf" | "ttc") {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let prio = if name.contains("fallback")
                    || name.contains("cjk")
                    || name.contains("lgsmart")
                    || name.contains("lg_smart")
                    || name.contains("nanum")
                    || name.contains("gothic")
                    || name.contains("hangul")
                {
                    0
                } else if name.contains("noto") || name.contains("arabic") || name.contains("hebrew") || name.contains("thai") {
                    1
                } else if name.contains("dejavusans.ttf") || name.contains("freesans") {
                    2
                } else if name.contains("regular") || (!name.contains("bold") && !name.contains("italic") && !name.contains("mono")) {
                    3
                } else {
                    5
                };
                out.push((prio, path));
            }
        }
    }
}
