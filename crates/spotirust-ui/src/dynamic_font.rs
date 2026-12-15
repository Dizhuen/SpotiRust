//! Dynamic runtime Unicode glyph fallback (CJK, Korean, Japanese, Arabic, Hebrew, Thai, etc.)
//! using LG webOS 3.5 / Linux system fonts in `/usr/share/fonts` via pure-Rust `fontdue`.
//!
//! Starts at the baked Roboto atlas size (`2048×1024`, 2.0 MiB) so non-CJK sessions allocate
//! zero extra dynamic atlas RAM, and lazily grows to `2048×1536` (3.0 MiB — 512 rows of dynamic
//! shelf for 500+ CJK glyphs) only when the first non-baked glyph is rasterized.

use crate::font_atlas::{decode_atlas_alpha, find_glyph, GlyphMetric, ATLAS_H, ATLAS_W, BAKED_SIZE};
use spotirust_webos::fallback_glyph_char;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const DYNAMIC_ATLAS_W: u32 = ATLAS_W;
pub const DYNAMIC_ATLAS_H: u32 = if ATLAS_H < 1536 { 1536 } else { ATLAS_H };
const PAD: u32 = 3;
/// Strict LG webOS 3.5 unified-RAM bounds for runtime fallback system fonts.
const MAX_LOADED_SYSTEM_FONTS: usize = 2;
const MAX_SINGLE_FONT_BYTES: u64 = 4 * 1024 * 1024;
const MAX_TOTAL_FONT_BYTES: usize = 4 * 1024 * 1024;
/// Hard cap on cached codepoints (including negative misses) to prevent unbounded HashMap growth.
const MAX_CACHE_ENTRIES: usize = 1024;

pub struct DynamicFontAtlas {
    pixels: Vec<u8>,
    current_h: u32,
    cache: HashMap<u32, Option<GlyphMetric>>,
    shelf_x: u32,
    shelf_y: u32,
    shelf_row_h: u32,
    dirty: bool,
    fonts_scanned: bool,
    loaded_font_bytes: usize,
    fonts: Vec<fontdue::Font>,
}

impl DynamicFontAtlas {
    pub fn new() -> Self {
        // Keep initial buffer at baked 2048×1024 (2.0 MiB) until a dynamic glyph is needed.
        let pixels = decode_atlas_alpha();
        Self {
            pixels,
            current_h: ATLAS_H,
            cache: HashMap::with_capacity(64),
            shelf_x: PAD,
            shelf_y: ATLAS_H + PAD,
            shelf_row_h: 0,
            // Caller uploads the initial atlas once after construction; `dirty` tracks
            // subsequent dynamic glyph rasterizations to avoid a redundant frame-1 upload.
            dirty: false,
            fonts_scanned: false,
            loaded_font_bytes: 0,
            fonts: Vec::new(),
        }
    }

    pub fn width(&self) -> u32 {
        DYNAMIC_ATLAS_W
    }

    pub fn height(&self) -> u32 {
        self.current_h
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
        // Respect baked fallback_glyph_char mappings (e.g. NBSP, dashes, '№', 'І') so
        // typography/locale variants stay in crisp baked Roboto without scanning system fonts.
        let fb = fallback_glyph_char(ch);
        if fb != ch && find_glyph(fb, bold).is_some() {
            return None;
        }
        let cp = ch as u32;
        if let Some(cached) = self.cache.get(&cp) {
            return *cached;
        }
        if !self.fonts_scanned {
            self.scan_system_fonts();
        }
        let metric = self.rasterize_char(ch);
        self.insert_cache(cp, metric);
        metric
    }

    /// Fast read-only lookup (baked static atlas + already-cached dynamic glyphs).
    #[inline]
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
            if find_glyph(ch, bold).is_some() {
                continue;
            }
            let fb = fallback_glyph_char(ch);
            if fb != ch && find_glyph(fb, bold).is_some() {
                continue;
            }
            if !self.cache.contains_key(&(ch as u32)) {
                let _ = self.get_or_rasterize(ch, bold);
            }
        }
    }

    fn ensure_dynamic_shelf(&mut self) {
        if self.current_h < DYNAMIC_ATLAS_H {
            let total = (DYNAMIC_ATLAS_W as usize) * (DYNAMIC_ATLAS_H as usize);
            if self.pixels.len() < total {
                self.pixels.resize(total, 0);
            }
            self.current_h = DYNAMIC_ATLAS_H;
            self.dirty = true;
        }
    }

    fn insert_cache(&mut self, cp: u32, metric: Option<GlyphMetric>) {
        if self.cache.len() >= MAX_CACHE_ENTRIES {
            // First evict negative misses; if still at cap, recycle the dynamic shelf.
            self.cache.retain(|_, v| v.is_some());
            if self.cache.len() >= MAX_CACHE_ENTRIES {
                self.reset_dynamic_shelf();
            }
        }
        self.cache.insert(cp, metric);
    }

    fn reset_dynamic_shelf(&mut self) {
        let start = (ATLAS_H as usize) * (DYNAMIC_ATLAS_W as usize);
        if start < self.pixels.len() {
            self.pixels[start..].fill(0);
        }
        self.cache.clear();
        self.shelf_x = PAD;
        self.shelf_y = ATLAS_H + PAD;
        self.shelf_row_h = 0;
        self.dirty = true;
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
            if self.fonts.len() >= MAX_LOADED_SYSTEM_FONTS
                || self.loaded_font_bytes >= MAX_TOTAL_FONT_BYTES
            {
                break;
            }
            let meta_len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(u64::MAX);
            if meta_len == 0
                || meta_len > MAX_SINGLE_FONT_BYTES
                || self.loaded_font_bytes.saturating_add(meta_len as usize) > MAX_TOTAL_FONT_BYTES
            {
                continue;
            }
            if let Ok(bytes) = std::fs::read(&path) {
                let byte_len = bytes.len();
                let settings = fontdue::FontSettings {
                    collection_index: 0,
                    scale: BAKED_SIZE,
                    ..fontdue::FontSettings::default()
                };
                if let Ok(font) = fontdue::Font::from_bytes(bytes, settings) {
                    self.loaded_font_bytes = self.loaded_font_bytes.saturating_add(byte_len);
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
        let avail_h = DYNAMIC_ATLAS_H.saturating_sub(ATLAS_H);
        if gw + PAD * 2 > DYNAMIC_ATLAS_W || gh + PAD * 2 > avail_h {
            return None;
        }
        // Lazily expand atlas from 2048×1024 (2 MiB) to 2048×1536 (3 MiB) on first dynamic glyph.
        self.ensure_dynamic_shelf();

        // Advance row or recycle dynamic shelf if full
        if self.shelf_x + gw + PAD > DYNAMIC_ATLAS_W {
            self.shelf_x = PAD;
            self.shelf_y += self.shelf_row_h + PAD;
            self.shelf_row_h = 0;
        }
        if self.shelf_y + gh + PAD > DYNAMIC_ATLAS_H {
            self.reset_dynamic_shelf();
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
            if ext.eq_ignore_ascii_case("ttf")
                || ext.eq_ignore_ascii_case("otf")
                || ext.eq_ignore_ascii_case("ttc")
            {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dynamic_font_initial_state_and_fallback_skip() {
        let mut atlas = DynamicFontAtlas::new();
        // Starts clean and at baked 2048×1024 (2.0 MiB) with 0 extra dynamic shelf RAM.
        assert!(!atlas.take_dirty());
        assert_eq!(atlas.width(), DYNAMIC_ATLAS_W);
        assert_eq!(atlas.height(), ATLAS_H);
        assert_eq!(DYNAMIC_ATLAS_H, 1536);
        assert_eq!(
            atlas.pixels().len(),
            (DYNAMIC_ATLAS_W as usize) * (ATLAS_H as usize)
        );

        // Baked ASCII and fallback-mapped chars must NOT trigger system font scanning or growth.
        atlas.warm_text("Hello SpotiRust — №І\u{00A0}", false);
        assert!(!atlas.fonts_scanned);
        assert_eq!(atlas.height(), ATLAS_H);
        assert!(!atlas.take_dirty());
        assert!(atlas.lookup_cached('A', false).is_some());
    }

    #[test]
    fn test_dynamic_font_cache_bounded_on_misses() {
        let mut atlas = DynamicFontAtlas::new();
        atlas.fonts_scanned = true; // simulate environment with no fallback fonts
        for cp in 0xE000u32..(0xE000 + MAX_CACHE_ENTRIES as u32 + 64) {
            if let Some(ch) = char::from_u32(cp) {
                let _ = atlas.get_or_rasterize(ch, false);
            }
        }
        assert!(atlas.cache.len() <= MAX_CACHE_ENTRIES);
        // No glyphs rasterized -> atlas stayed at 2048×1024 (2.0 MiB).
        assert_eq!(atlas.height(), ATLAS_H);
    }
}
