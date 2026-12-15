//! Fast 1920×1080 RGBA software renderer & pure-`std` PNG encoder for `DrawCmd`.
//! Used by `spotirust-app --render-screens` and `scripts/verify_ui_parity.py`.

use crate::font_atlas::{decode_atlas_alpha, find_glyph, ATLAS_H, ATLAS_W, BAKED_SIZE};
use crate::icon_atlas::{decode_icon_atlas, ICON_ATLAS_H, ICON_ATLAS_W, ICON_CELL};
use crate::render::{build_ui_draw_list, build_ui_draw_list_into};
use crate::state::{ScreenId, UiState};
use crate::theme::{BG_BASE, LOGICAL_WIDTH};
use spotirust_core::error::Result;
use spotirust_core::jpeg::RgbaImage;
use spotirust_webos::{fallback_glyph_char, DrawCmd, DrawList, TEXT_WRAP_EPSILON_PX};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const RENDER_1080P_W: u32 = 1920;
pub const RENDER_1080P_H: u32 = 1080;

/// Bit-exact `(v / 255) as u8` for all `v` in `0..=65534` (max blend numerator is `255*255+127 = 65152`).
#[inline(always)]
fn div255(v: u32) -> u8 {
    ((v + 1 + (v >> 8)) >> 8) as u8
}

/// Blends a horizontal span `[x0, x1)` of a single scanline with constant `color`.
/// Bit-exact with per-pixel `blend_pixel` (max u16 intermediate = 65407 <= 65535),
/// using 4-pixel-wide SSE2 on x86_64 and branchless `div255` on ARM/webOS.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn blend_span_avx2(ptr: *mut u8, len: usize, color: [u8; 4]) {
    use std::arch::x86_64::*;
    if color[3] == 255 {
        let v = _mm256_set1_epi32(u32::from_ne_bytes(color) as i32);
        let mut i = 0usize;
        while i + 128 <= len {
            _mm256_storeu_si256(ptr.add(i) as *mut __m256i, v);
            _mm256_storeu_si256(ptr.add(i + 32) as *mut __m256i, v);
            _mm256_storeu_si256(ptr.add(i + 64) as *mut __m256i, v);
            _mm256_storeu_si256(ptr.add(i + 96) as *mut __m256i, v);
            i += 128;
        }
        while i + 32 <= len {
            _mm256_storeu_si256(ptr.add(i) as *mut __m256i, v);
            i += 32;
        }
        while i + 4 <= len {
            std::ptr::copy_nonoverlapping(color.as_ptr(), ptr.add(i), 4);
            i += 4;
        }
        return;
    }
    let a = color[3] as u32;
    let inv = 255 - a;
    let sr = (color[0] as u32 * a + 127) as u16;
    let sg = (color[1] as u32 * a + 127) as u16;
    let sb = (color[2] as u32 * a + 127) as u16;

    let zero = _mm256_setzero_si256();
    let inv_v = _mm256_set1_epi16(inv as i16);
    let one_v = _mm256_set1_epi16(1);
    let src_v = _mm256_setr_epi16(
        sr as i16, sg as i16, sb as i16, 0, sr as i16, sg as i16, sb as i16, 0,
        sr as i16, sg as i16, sb as i16, 0, sr as i16, sg as i16, sb as i16, 0,
    );
    let alpha_mask = _mm256_set1_epi32(0xFF00_0000u32 as i32);

    let mut i = 0usize;
    while i + 64 <= len {
        let dst0 = _mm256_loadu_si256(ptr.add(i) as *const __m256i);
        let lo0 = _mm256_unpacklo_epi8(dst0, zero);
        let hi0 = _mm256_unpackhi_epi8(dst0, zero);
        let vlo0 = _mm256_add_epi16(_mm256_mullo_epi16(lo0, inv_v), src_v);
        let rlo0 = _mm256_srli_epi16(
            _mm256_add_epi16(_mm256_add_epi16(vlo0, one_v), _mm256_srli_epi16(vlo0, 8)),
            8,
        );
        let vhi0 = _mm256_add_epi16(_mm256_mullo_epi16(hi0, inv_v), src_v);
        let rhi0 = _mm256_srli_epi16(
            _mm256_add_epi16(_mm256_add_epi16(vhi0, one_v), _mm256_srli_epi16(vhi0, 8)),
            8,
        );
        _mm256_storeu_si256(
            ptr.add(i) as *mut __m256i,
            _mm256_or_si256(_mm256_packus_epi16(rlo0, rhi0), alpha_mask),
        );

        let dst1 = _mm256_loadu_si256(ptr.add(i + 32) as *const __m256i);
        let lo1 = _mm256_unpacklo_epi8(dst1, zero);
        let hi1 = _mm256_unpackhi_epi8(dst1, zero);
        let vlo1 = _mm256_add_epi16(_mm256_mullo_epi16(lo1, inv_v), src_v);
        let rlo1 = _mm256_srli_epi16(
            _mm256_add_epi16(_mm256_add_epi16(vlo1, one_v), _mm256_srli_epi16(vlo1, 8)),
            8,
        );
        let vhi1 = _mm256_add_epi16(_mm256_mullo_epi16(hi1, inv_v), src_v);
        let rhi1 = _mm256_srli_epi16(
            _mm256_add_epi16(_mm256_add_epi16(vhi1, one_v), _mm256_srli_epi16(vhi1, 8)),
            8,
        );
        _mm256_storeu_si256(
            ptr.add(i + 32) as *mut __m256i,
            _mm256_or_si256(_mm256_packus_epi16(rlo1, rhi1), alpha_mask),
        );
        i += 64;
    }
    while i + 32 <= len {
        let dst = _mm256_loadu_si256(ptr.add(i) as *const __m256i);
        let lo = _mm256_unpacklo_epi8(dst, zero);
        let hi = _mm256_unpackhi_epi8(dst, zero);
        let vlo = _mm256_add_epi16(_mm256_mullo_epi16(lo, inv_v), src_v);
        let rlo = _mm256_srli_epi16(
            _mm256_add_epi16(_mm256_add_epi16(vlo, one_v), _mm256_srli_epi16(vlo, 8)),
            8,
        );
        let vhi = _mm256_add_epi16(_mm256_mullo_epi16(hi, inv_v), src_v);
        let rhi = _mm256_srli_epi16(
            _mm256_add_epi16(_mm256_add_epi16(vhi, one_v), _mm256_srli_epi16(vhi, 8)),
            8,
        );
        _mm256_storeu_si256(
            ptr.add(i) as *mut __m256i,
            _mm256_or_si256(_mm256_packus_epi16(rlo, rhi), alpha_mask),
        );
        i += 32;
    }
    let sr32 = sr as u32;
    let sg32 = sg as u32;
    let sb32 = sb as u32;
    while i + 4 <= len {
        let p = ptr.add(i);
        *p = div255(sr32 + (*p as u32) * inv);
        *p.add(1) = div255(sg32 + (*p.add(1) as u32) * inv);
        *p.add(2) = div255(sb32 + (*p.add(2) as u32) * inv);
        *p.add(3) = 255;
        i += 4;
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn blend_span(row: &mut [u8], x0: usize, x1: usize, color: [u8; 4]) {
    if x0 >= x1 || color[3] == 0 {
        return;
    }
    let slice = &mut row[x0 * 4..x1 * 4];
    let len = slice.len();
    let ptr = slice.as_mut_ptr();
    if is_x86_feature_detected!("avx2") {
        unsafe { blend_span_avx2(ptr, len, color) };
        return;
    }
    if color[3] == 255 {
        unsafe {
            use std::arch::x86_64::*;
            let v = _mm_set1_epi32(u32::from_ne_bytes(color) as i32);
            let mut i = 0usize;
            while i + 64 <= len {
                _mm_storeu_si128(ptr.add(i) as *mut __m128i, v);
                _mm_storeu_si128(ptr.add(i + 16) as *mut __m128i, v);
                _mm_storeu_si128(ptr.add(i + 32) as *mut __m128i, v);
                _mm_storeu_si128(ptr.add(i + 48) as *mut __m128i, v);
                i += 64;
            }
            while i + 16 <= len {
                _mm_storeu_si128(ptr.add(i) as *mut __m128i, v);
                i += 16;
            }
            while i + 4 <= len {
                std::ptr::copy_nonoverlapping(color.as_ptr(), ptr.add(i), 4);
                i += 4;
            }
        }
        return;
    }
    let a = color[3] as u32;
    let inv = 255 - a;
    let sr = (color[0] as u32 * a + 127) as u16;
    let sg = (color[1] as u32 * a + 127) as u16;
    let sb = (color[2] as u32 * a + 127) as u16;
    unsafe {
        use std::arch::x86_64::*;
        let zero = _mm_setzero_si128();
        let inv_v = _mm_set1_epi16(inv as i16);
        let one_v = _mm_set1_epi16(1);
        let src_v = _mm_set_epi16(
            0,
            sb as i16,
            sg as i16,
            sr as i16,
            0,
            sb as i16,
            sg as i16,
            sr as i16,
        );
        let alpha_mask = _mm_set1_epi32(0xFF00_0000u32 as i32);

        let mut i = 0usize;
        while i + 16 <= len {
            let dst = _mm_loadu_si128(ptr.add(i) as *const __m128i);
            let lo = _mm_unpacklo_epi8(dst, zero);
            let hi = _mm_unpackhi_epi8(dst, zero);

            let vlo = _mm_add_epi16(_mm_mullo_epi16(lo, inv_v), src_v);
            let rlo = _mm_srli_epi16(
                _mm_add_epi16(_mm_add_epi16(vlo, one_v), _mm_srli_epi16(vlo, 8)),
                8,
            );

            let vhi = _mm_add_epi16(_mm_mullo_epi16(hi, inv_v), src_v);
            let rhi = _mm_srli_epi16(
                _mm_add_epi16(_mm_add_epi16(vhi, one_v), _mm_srli_epi16(vhi, 8)),
                8,
            );

            let packed = _mm_or_si128(_mm_packus_epi16(rlo, rhi), alpha_mask);
            _mm_storeu_si128(ptr.add(i) as *mut __m128i, packed);
            i += 16;
        }
        let sr32 = sr as u32;
        let sg32 = sg as u32;
        let sb32 = sb as u32;
        while i + 4 <= len {
            let p = ptr.add(i);
            *p = div255(sr32 + (*p as u32) * inv);
            *p.add(1) = div255(sg32 + (*p.add(1) as u32) * inv);
            *p.add(2) = div255(sb32 + (*p.add(2) as u32) * inv);
            *p.add(3) = 255;
            i += 4;
        }
    }
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
fn blend_span(row: &mut [u8], x0: usize, x1: usize, color: [u8; 4]) {
    if x0 >= x1 || color[3] == 0 {
        return;
    }
    let slice = &mut row[x0 * 4..x1 * 4];
    if color[3] == 255 {
        for px in slice.chunks_exact_mut(4) {
            px.copy_from_slice(&color);
        }
        return;
    }
    let a = color[3] as u32;
    let inv = 255 - a;
    let sr = color[0] as u32 * a + 127;
    let sg = color[1] as u32 * a + 127;
    let sb = color[2] as u32 * a + 127;
    for px in slice.chunks_exact_mut(4) {
        px[0] = div255(sr + px[0] as u32 * inv);
        px[1] = div255(sg + px[1] as u32 * inv);
        px[2] = div255(sb + px[2] as u32 * inv);
        px[3] = 255;
    }
}

/// Blends a single pixel at column `px` inside an already-bounds-checked scanline `row`.
#[inline(always)]
fn blend_pixel_in_row(row: &mut [u8], px: usize, r: u8, g: u8, b: u8, a: u8) {
    if a == 0 {
        return;
    }
    let idx = px * 4;
    if a == 255 {
        row[idx] = r;
        row[idx + 1] = g;
        row[idx + 2] = b;
        row[idx + 3] = 255;
        return;
    }
    let a32 = a as u32;
    let inv = 255 - a32;
    row[idx] = div255(r as u32 * a32 + row[idx] as u32 * inv + 127);
    row[idx + 1] = div255(g as u32 * a32 + row[idx + 1] as u32 * inv + 127);
    row[idx + 2] = div255(b as u32 * a32 + row[idx + 2] as u32 * inv + 127);
    row[idx + 3] = 255;
}

pub struct SoftwareRenderer {
    width: u32,
    height: u32,
    scale: f32,
    font_alpha: Vec<u8>,
    icon_alpha: Vec<u8>,
    textures: HashMap<u64, RgbaImage>,
}

impl SoftwareRenderer {
    pub fn new_1080p() -> Self {
        Self::with_size(RENDER_1080P_W, RENDER_1080P_H)
    }

    pub fn with_size(width: u32, height: u32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        Self {
            width: w,
            height: h,
            scale: w as f32 / LOGICAL_WIDTH,
            font_alpha: decode_atlas_alpha(),
            icon_alpha: decode_icon_atlas(),
            textures: HashMap::new(),
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn register_texture(&mut self, texture_id: u64, img: RgbaImage) {
        self.textures.insert(texture_id, img);
    }

    pub fn render_to_rgba(&self, commands: &[DrawCmd], bg: [u8; 4]) -> Vec<u8> {
        let needed = (self.width as usize) * (self.height as usize) * 4;
        let mut fb = vec![0u8; needed];
        self.render_to_rgba_into(commands, bg, &mut fb);
        fb
    }

    /// Renders `commands` into a caller-owned reusable RGBA8 framebuffer (`width * height * 4` bytes).
    /// Eliminates per-frame ~8.3 MB heap allocations when rendering multiple frames.
    pub fn render_to_rgba_into(&self, commands: &[DrawCmd], bg: [u8; 4], fb: &mut Vec<u8>) {
        let w_usize = self.width as usize;
        let h_usize = self.height as usize;
        let needed = w_usize * h_usize * 4;
        if fb.len() != needed {
            fb.resize(needed, 0);
        }
        let s = self.scale;

        // Skip redundant full-screen bg clear when cmd[0] is an opaque full-screen sharp rect.
        let first_covers_all = matches!(
            commands.first(),
            Some(DrawCmd::Rect { x, y, w, h, radius, color })
                if color[3] == 255
                    && *radius * s < 1.0
                    && *x * s <= 0.0
                    && *y * s <= 0.0
                    && (*x + *w) * s >= self.width as f32
                    && (*y + *h) * s >= self.height as f32
        );
        if h_usize >= 256 && commands.len() >= 16 {
            let mid_y = h_usize / 2;
            let stride = w_usize * 4;
            let (top_fb, bot_fb) = fb.split_at_mut(mid_y * stride);
            let h_i32 = self.height as i32;
            let mid_i32 = mid_y as i32;
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    self.render_band(bot_fb, mid_i32, h_i32, commands, bg, first_covers_all);
                });
                self.render_band(top_fb, 0, mid_i32, commands, bg, first_covers_all);
            });
        } else {
            self.render_band(fb, 0, self.height as i32, commands, bg, first_covers_all);
        }
    }

    fn render_band(
        &self,
        fb: &mut [u8],
        band_y0: i32,
        band_y1: i32,
        commands: &[DrawCmd],
        bg: [u8; 4],
        first_covers_all: bool,
    ) {
        let s = self.scale;
        if !first_covers_all {
            let px_count = (self.width as usize) * ((band_y1 - band_y0) as usize);
            blend_span(fb, 0, px_count, [bg[0], bg[1], bg[2], 255]);
        }

        let base_clip = (0i32, band_y0, self.width as i32, band_y1);
        let mut clip_stack: Vec<(i32, i32, i32, i32)> = Vec::with_capacity(8);
        clip_stack.push(base_clip);

        for cmd in commands {
            let clip = *clip_stack.last().unwrap_or(&base_clip);
            match cmd {
                DrawCmd::ClipPush { x, y, w, h } => {
                    let cx0 = ((*x * s).floor() as i32).max(clip.0).min(clip.2);
                    let cy0 = ((*y * s).floor() as i32).max(clip.1).min(clip.3);
                    let cx1 = (((*x + *w) * s).ceil() as i32).max(cx0).min(clip.2);
                    let cy1 = (((*y + *h) * s).ceil() as i32).max(cy0).min(clip.3);
                    clip_stack.push((cx0, cy0, cx1, cy1));
                }
                DrawCmd::ClipPop => {
                    if clip_stack.len() > 1 {
                        clip_stack.pop();
                    }
                }
                DrawCmd::Rect {
                    x,
                    y,
                    w,
                    h,
                    radius,
                    color,
                } => {
                    self.draw_rounded_rect(
                        fb,
                        band_y0,
                        clip,
                        *x * s,
                        *y * s,
                        *w * s,
                        *h * s,
                        *radius * s,
                        *color,
                    );
                }
                DrawCmd::StrokeRect {
                    x,
                    y,
                    w,
                    h,
                    radius,
                    width,
                    color,
                } => {
                    self.draw_stroke_rect(
                        fb,
                        band_y0,
                        clip,
                        *x * s,
                        *y * s,
                        *w * s,
                        *h * s,
                        *radius * s,
                        (*width * s).max(1.0),
                        *color,
                    );
                }
                DrawCmd::GradientRect {
                    x,
                    y,
                    w,
                    h,
                    top_color,
                    bottom_color,
                } => {
                    self.draw_gradient_rect(
                        fb,
                        band_y0,
                        clip,
                        *x * s,
                        *y * s,
                        *w * s,
                        *h * s,
                        *top_color,
                        *bottom_color,
                    );
                }
                DrawCmd::Text {
                    x,
                    y,
                    size,
                    bold,
                    color,
                    text,
                    max_width,
                } => {
                    self.draw_text(
                        fb,
                        band_y0,
                        clip,
                        *x * s,
                        *y * s,
                        *size * s,
                        *bold,
                        *color,
                        text,
                        *max_width * s,
                    );
                }
                DrawCmd::Icon {
                    x,
                    y,
                    size,
                    color,
                    icon_idx,
                } => {
                    self.draw_icon(fb, band_y0, clip, *x * s, *y * s, *size * s, *color, *icon_idx);
                }
                DrawCmd::Image {
                    x,
                    y,
                    w,
                    h,
                    radius,
                    texture_id,
                    tint,
                } => {
                    self.draw_image(
                        fb,
                        band_y0,
                        clip,
                        *x * s,
                        *y * s,
                        *w * s,
                        *h * s,
                        *radius * s,
                        *texture_id,
                        *tint,
                    );
                }
                DrawCmd::QrMatrix {
                    x,
                    y,
                    size,
                    modules_side,
                    modules,
                } => {
                    self.draw_qr(fb, band_y0, clip, *x * s, *y * s, *size * s, *modules_side, modules);
                }
            }
        }
    }

    pub fn render_screen_png(&self, state: &UiState) -> Vec<u8> {
        let cmds = build_ui_draw_list(state);
        let rgba = self.render_to_rgba(&cmds, BG_BASE);
        encode_png_rgba(self.width, self.height, &rgba)
    }

    /// Renders `state` into reusable `DrawList`, RGBA framebuffer, and PNG output buffers.
    pub fn render_screen_png_into(
        &self,
        state: &UiState,
        dl: &mut DrawList,
        fb: &mut Vec<u8>,
        png_out: &mut Vec<u8>,
    ) {
        build_ui_draw_list_into(state, dl);
        self.render_to_rgba_into(&dl.commands, BG_BASE, fb);
        encode_png_rgba_into(self.width, self.height, fb, png_out);
    }

    #[inline(always)]
    fn bounds_i32(
        &self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        clip: (i32, i32, i32, i32),
    ) -> (i32, i32, i32, i32) {
        let x0 = (x.floor() as i32).max(clip.0);
        let y0 = (y.floor() as i32).max(clip.1);
        let x1 = ((x + w).ceil() as i32).min(clip.2);
        let y1 = ((y + h).ceil() as i32).min(clip.3);
        (x0, y0, x1, y1)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_rounded_rect(
        &self,
        fb: &mut [u8],
        band_y0: i32,
        clip: (i32, i32, i32, i32),
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        color: [u8; 4],
    ) {
        if w <= 0.0 || h <= 0.0 || color[3] == 0 {
            return;
        }
        let (x0, y0, x1, y1) = self.bounds_i32(x, y, w, h, clip);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let stride = (self.width as usize) * 4;
        let r = radius.min(w * 0.5).min(h * 0.5);
        if r < 1.0 {
            let ux0 = x0 as usize;
            let ux1 = x1 as usize;
            for py in y0..y1 {
                let row = &mut fb[((py - band_y0) as usize) * stride..((py - band_y0) as usize + 1) * stride];
                blend_span(row, ux0, ux1, color);
            }
            return;
        }
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let bx = w * 0.5 - r;
        let by = h * 0.5 - r;
        let inner_r = r - 0.501;
        let inner_r_sq = inner_r * inner_r;
        let outer_r = r + 0.501;
        let outer_r_sq = outer_r * outer_r;
        let alpha_f = color[3] as f32;
        let c0 = color[0];
        let c1 = color[1];
        let c2 = color[2];

        for py in y0..y1 {
            let dy = (py as f32 + 0.5 - cy).abs() - by;
            if dy >= outer_r {
                continue;
            }
            let row = &mut fb[((py - band_y0) as usize) * stride..((py - band_y0) as usize + 1) * stride];

            let (outer_half, inner_half) = if dy <= 0.0 {
                (bx + outer_r, bx + inner_r)
            } else {
                let oh = bx + (outer_r_sq - dy * dy).max(0.0).sqrt();
                let ih = if dy < inner_r {
                    bx + (inner_r_sq - dy * dy).max(0.0).sqrt()
                } else {
                    -1.0
                };
                (oh, ih)
            };

            let ox0 = ((cx - outer_half - 0.5).floor() as i32).max(x0).min(x1);
            let ox1 = ((cx + outer_half - 0.5).ceil() as i32 + 1).max(ox0).min(x1);

            if inner_half > 0.0 {
                let ix0 = ((cx - inner_half - 0.5).ceil() as i32).max(ox0).min(ox1);
                let ix1 = ((cx + inner_half - 0.5).floor() as i32).max(ix0).min(ox1);

                // Left anti-aliased edge
                for px in ox0..ix0 {
                    let dx = (px as f32 + 0.5 - cx).abs() - bx;
                    let d = if dx > 0.0 && dy > 0.0 {
                        (dx * dx + dy * dy).sqrt() - r
                    } else {
                        dx.max(dy) - r
                    };
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        let a = (alpha_f * cov).round() as u8;
                        blend_pixel_in_row(row, px as usize, c0, c1, c2, a);
                    }
                }
                // Full-coverage interior span (cov == 1.0 guaranteed)
                blend_span(row, ix0 as usize, ix1 as usize, color);
                // Right anti-aliased edge
                for px in ix1..ox1 {
                    let dx = (px as f32 + 0.5 - cx).abs() - bx;
                    let d = if dx > 0.0 && dy > 0.0 {
                        (dx * dx + dy * dy).sqrt() - r
                    } else {
                        dx.max(dy) - r
                    };
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        let a = (alpha_f * cov).round() as u8;
                        blend_pixel_in_row(row, px as usize, c0, c1, c2, a);
                    }
                }
            } else {
                for px in ox0..ox1 {
                    let dx = (px as f32 + 0.5 - cx).abs() - bx;
                    let d = if dx > 0.0 && dy > 0.0 {
                        (dx * dx + dy * dy).sqrt() - r
                    } else {
                        dx.max(dy) - r
                    };
                    let cov = (0.5 - d).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        let a = (alpha_f * cov).round() as u8;
                        blend_pixel_in_row(row, px as usize, c0, c1, c2, a);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_stroke_rect(
        &self,
        fb: &mut [u8],
        band_y0: i32,
        clip: (i32, i32, i32, i32),
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        stroke_w: f32,
        color: [u8; 4],
    ) {
        if w <= 0.0 || h <= 0.0 || stroke_w <= 0.0 || color[3] == 0 {
            return;
        }
        let rx = x - stroke_w;
        let ry = y - stroke_w;
        let rw = w + stroke_w * 2.0;
        let rh = h + stroke_w * 2.0;
        let (x0, y0, x1, y1) = self.bounds_i32(rx, ry, rw, rh, clip);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let stride = (self.width as usize) * 4;
        let cx = rx + rw * 0.5;
        let cy = ry + rh * 0.5;
        let half_w = rw * 0.5 - stroke_w * 0.5;
        let half_h = rh * 0.5 - stroke_w * 0.5;
        let r = radius.min(half_w).min(half_h);
        let bx = half_w - r;
        let by = half_h - r;
        let half_sw = stroke_w * 0.5;
        let outer_r = r + half_sw + 0.501;
        let outer_r_sq = outer_r * outer_r;
        let inner_r = r - half_sw - 0.501;
        let inner_r_sq = inner_r * inner_r;
        let alpha_f = color[3] as f32;
        let c0 = color[0];
        let c1 = color[1];
        let c2 = color[2];

        for py in y0..y1 {
            let dy = (py as f32 + 0.5 - cy).abs() - by;
            if dy >= outer_r {
                continue;
            }
            let row = &mut fb[((py - band_y0) as usize) * stride..((py - band_y0) as usize + 1) * stride];

            let outer_half = if dy <= 0.0 {
                bx + outer_r
            } else {
                bx + (outer_r_sq - dy * dy).max(0.0).sqrt()
            };
            let ox0 = ((cx - outer_half - 0.5).floor() as i32).max(x0).min(x1);
            let ox1 = ((cx + outer_half - 0.5).ceil() as i32 + 1).max(ox0).min(x1);

            let inner_half = if dy <= 0.0 {
                bx + inner_r
            } else if inner_r > 0.0 && dy < inner_r {
                bx + (inner_r_sq - dy * dy).max(0.0).sqrt()
            } else {
                -1.0
            };

            if inner_half > 0.0 {
                // Skip hollow interior span (works for both rounded rects and circles!)
                let hx0 = ((cx - inner_half - 0.5).ceil() as i32).max(ox0).min(ox1);
                let hx1 = ((cx + inner_half - 0.5).floor() as i32).max(hx0).min(ox1);
                for px in ox0..hx0 {
                    let dx = (px as f32 + 0.5 - cx).abs() - bx;
                    let d = if dx > 0.0 && dy > 0.0 {
                        (dx * dx + dy * dy).sqrt() - r
                    } else {
                        dx.max(dy) - r
                    };
                    let cov = (half_sw + 0.5 - d.abs()).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        let a = (alpha_f * cov).round() as u8;
                        blend_pixel_in_row(row, px as usize, c0, c1, c2, a);
                    }
                }
                for px in hx1..ox1 {
                    let dx = (px as f32 + 0.5 - cx).abs() - bx;
                    let d = if dx > 0.0 && dy > 0.0 {
                        (dx * dx + dy * dy).sqrt() - r
                    } else {
                        dx.max(dy) - r
                    };
                    let cov = (half_sw + 0.5 - d.abs()).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        let a = (alpha_f * cov).round() as u8;
                        blend_pixel_in_row(row, px as usize, c0, c1, c2, a);
                    }
                }
            } else if dy > 0.0 && bx > 0.0 {
                let sx0 = ((cx - bx - 0.5).ceil() as i32).max(ox0).min(ox1);
                let sx1 = ((cx + bx - 0.5).floor() as i32).max(sx0).min(ox1);
                for px in ox0..sx0 {
                    let dx = (px as f32 + 0.5 - cx).abs() - bx;
                    let d = if dx > 0.0 {
                        (dx * dx + dy * dy).sqrt() - r
                    } else {
                        dy - r
                    };
                    let cov = (half_sw + 0.5 - d.abs()).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        let a = (alpha_f * cov).round() as u8;
                        blend_pixel_in_row(row, px as usize, c0, c1, c2, a);
                    }
                }
                let straight_cov = (half_sw + 0.5 - (dy - r).abs()).clamp(0.0, 1.0);
                if straight_cov > 0.0 {
                    let a = (alpha_f * straight_cov).round() as u8;
                    blend_span(row, sx0 as usize, sx1 as usize, [c0, c1, c2, a]);
                }
                for px in sx1..ox1 {
                    let dx = (px as f32 + 0.5 - cx).abs() - bx;
                    let d = if dx > 0.0 {
                        (dx * dx + dy * dy).sqrt() - r
                    } else {
                        dy - r
                    };
                    let cov = (half_sw + 0.5 - d.abs()).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        let a = (alpha_f * cov).round() as u8;
                        blend_pixel_in_row(row, px as usize, c0, c1, c2, a);
                    }
                }
            } else {
                for px in ox0..ox1 {
                    let dx = (px as f32 + 0.5 - cx).abs() - bx;
                    let d = if dx > 0.0 && dy > 0.0 {
                        (dx * dx + dy * dy).sqrt() - r
                    } else {
                        dx.max(dy) - r
                    };
                    let cov = (half_sw + 0.5 - d.abs()).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        let a = (alpha_f * cov).round() as u8;
                        blend_pixel_in_row(row, px as usize, c0, c1, c2, a);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_gradient_rect(
        &self,
        fb: &mut [u8],
        band_y0: i32,
        clip: (i32, i32, i32, i32),
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        top: [u8; 4],
        bot: [u8; 4],
    ) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let (x0, y0, x1, y1) = self.bounds_i32(x, y, w, h, clip);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let stride = (self.width as usize) * 4;
        let ux0 = x0 as usize;
        let ux1 = x1 as usize;
        let t0 = top[0] as f32;
        let t1 = top[1] as f32;
        let t2 = top[2] as f32;
        let t3 = top[3] as f32;
        let d0 = bot[0] as f32 - t0;
        let d1 = bot[1] as f32 - t1;
        let d2 = bot[2] as f32 - t2;
        let d3 = bot[3] as f32 - t3;

        for py in y0..y1 {
            let t = ((py as f32 + 0.5 - y) / h).clamp(0.0, 1.0);
            let col = [
                (t0 + d0 * t).round() as u8,
                (t1 + d1 * t).round() as u8,
                (t2 + d2 * t).round() as u8,
                (t3 + d3 * t).round() as u8,
            ];
            if col[3] == 0 {
                continue;
            }
            let row = &mut fb[((py - band_y0) as usize) * stride..((py - band_y0) as usize + 1) * stride];
            blend_span(row, ux0, ux1, col);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &self,
        fb: &mut [u8],
        band_y0: i32,
        clip: (i32, i32, i32, i32),
        x: f32,
        y: f32,
        size: f32,
        bold: bool,
        color: [u8; 4],
        text: &str,
        max_width: f32,
    ) {
        if text.is_empty()
            || size <= 0.0
            || color[3] == 0
            || clip.0 >= clip.2
            || clip.1 >= clip.3
            || y + size * 2.0 < clip.1 as f32
            || y - size > clip.3 as f32
        {
            return;
        }
        let scale = size / BAKED_SIZE;
        let mut pen_x = x;
        let limit = if max_width > 0.0 {
            x + max_width
        } else {
            self.width as f32
        };
        let limit_eps = limit + TEXT_WRAP_EPSILON_PX * self.scale;
        let fallback_adv = size * 0.45;

        for ch in text.chars() {
            let glyph = match find_glyph(ch, bold) {
                Some(g) => g,
                None => {
                    let fb_ch = fallback_glyph_char(ch);
                    if fb_ch != ch {
                        match find_glyph(fb_ch, bold) {
                            Some(g) => g,
                            None => {
                                if pen_x + fallback_adv > limit_eps {
                                    break;
                                }
                                pen_x += fallback_adv;
                                continue;
                            }
                        }
                    } else {
                        if pen_x + fallback_adv > limit_eps {
                            break;
                        }
                        pen_x += fallback_adv;
                        continue;
                    }
                }
            };

            let adv = (glyph.adv_16 as f32 / 16.0) * scale;
            if pen_x + adv > limit_eps {
                break;
            }
            if glyph.w > 0 && glyph.h > 0 {
                let gx = pen_x + glyph.xoff as f32 * scale;
                let gy = y + glyph.yoff as f32 * scale;
                let gw = glyph.w as f32 * scale;
                let gh = glyph.h as f32 * scale;
                self.blit_alpha_region(
                    fb,
                    band_y0,
                    clip,
                    &self.font_alpha,
                    ATLAS_W,
                    ATLAS_H,
                    glyph.x as f32,
                    glyph.y as f32,
                    glyph.w as f32,
                    glyph.h as f32,
                    gx,
                    gy,
                    gw,
                    gh,
                    color,
                );
            }
            pen_x += adv;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_icon(
        &self,
        fb: &mut [u8],
        band_y0: i32,
        clip: (i32, i32, i32, i32),
        x: f32,
        y: f32,
        size: f32,
        color: [u8; 4],
        icon_idx: usize,
    ) {
        if size <= 0.0 || color[3] == 0 {
            return;
        }
        let cols = ICON_ATLAS_W / ICON_CELL;
        let idx = icon_idx as u32;
        let sx = (idx % cols) * ICON_CELL;
        let sy = (idx / cols) * ICON_CELL;
        if sy + ICON_CELL > ICON_ATLAS_H {
            return;
        }
        self.blit_alpha_region(
            fb,
            band_y0,
            clip,
            &self.icon_alpha,
            ICON_ATLAS_W,
            ICON_ATLAS_H,
            sx as f32,
            sy as f32,
            ICON_CELL as f32,
            ICON_CELL as f32,
            x,
            y,
            size,
            size,
            color,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_image(
        &self,
        fb: &mut [u8],
        band_y0: i32,
        clip: (i32, i32, i32, i32),
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        texture_id: u64,
        tint: [u8; 4],
    ) {
        if let Some(img) = self.textures.get(&texture_id) {
            if img.width == 0 || img.height == 0 {
                return;
            }
            let (x0, y0, x1, y1) = self.bounds_i32(x, y, w, h, clip);
            if x0 >= x1 || y0 >= y1 {
                return;
            }
            let stride = (self.width as usize) * 4;
            let img_w = img.width as usize;
            let r = radius.min(w * 0.5).min(h * 0.5);
            let cx = x + w * 0.5;
            let cy = y + h * 0.5;
            let bx = w * 0.5 - r;
            let by = h * 0.5 - r;
            let img_wf = img.width as f32;
            let img_hf = img.height as f32;
            let max_sx = (img.width - 1) as f32;
            let max_sy = (img.height - 1) as f32;

            for py in y0..y1 {
                let sy = (((py as f32 + 0.5 - y) / h) * img_hf).clamp(0.0, max_sy) as usize;
                let dy = (py as f32 + 0.5 - cy).abs() - by;
                let row = &mut fb[((py - band_y0) as usize) * stride..((py - band_y0) as usize + 1) * stride];
                let img_row_off = sy * img_w * 4;
                for px in x0..x1 {
                    let cov = if r >= 1.0 {
                        let dx = (px as f32 + 0.5 - cx).abs() - bx;
                        let d = if dx > 0.0 && dy > 0.0 {
                            (dx * dx + dy * dy).sqrt() - r
                        } else {
                            dx.max(dy) - r
                        };
                        (0.5 - d).clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    if cov <= 0.0 {
                        continue;
                    }
                    let sx = (((px as f32 + 0.5 - x) / w) * img_wf).clamp(0.0, max_sx) as usize;
                    let idx = img_row_off + sx * 4;
                    if idx + 3 < img.data.len() {
                        let base_a = ((img.data[idx + 3] as u16 * tint[3] as u16) / 255) as f32;
                        let cr = ((img.data[idx] as u16 * tint[0] as u16) / 255) as u8;
                        let cg = ((img.data[idx + 1] as u16 * tint[1] as u16) / 255) as u8;
                        let cb = ((img.data[idx + 2] as u16 * tint[2] as u16) / 255) as u8;
                        let ca = (base_a * cov).round() as u8;
                        blend_pixel_in_row(row, px as usize, cr, cg, cb, ca);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_qr(
        &self,
        fb: &mut [u8],
        band_y0: i32,
        clip: (i32, i32, i32, i32),
        x: f32,
        y: f32,
        size: f32,
        modules_side: usize,
        modules: &[bool],
    ) {
        if modules_side == 0 || size <= 0.0 {
            return;
        }
        self.draw_rounded_rect(fb, band_y0, clip, x, y, size, size, 0.0, [255, 255, 255, 255]);
        let quiet = 2usize;
        let total_cells = modules_side + quiet * 2;
        let cell = size / total_cells as f32;
        let cell_ceil = cell.ceil();
        let clip_y0_f = clip.1 as f32;
        let clip_y1_f = clip.3 as f32;
        for row in 0..modules_side {
            let my = y + (row + quiet) as f32 * cell;
            if my + cell_ceil <= clip_y0_f || my >= clip_y1_f {
                continue;
            }
            let row_base = row * modules_side;
            for col in 0..modules_side {
                let idx = row_base + col;
                if idx < modules.len() && modules[idx] {
                    let mx = x + (col + quiet) as f32 * cell;
                    self.draw_rounded_rect(
                        fb,
                        band_y0,
                        clip,
                        mx,
                        my,
                        cell_ceil,
                        cell_ceil,
                        0.0,
                        [0, 0, 0, 255],
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn blit_alpha_region(
        &self,
        fb: &mut [u8],
        band_y0: i32,
        clip: (i32, i32, i32, i32),
        atlas: &[u8],
        atlas_w: u32,
        atlas_h: u32,
        sx: f32,
        sy: f32,
        sw: f32,
        sh: f32,
        dx: f32,
        dy: f32,
        dw: f32,
        dh: f32,
        color: [u8; 4],
    ) {
        if dw <= 0.0 || dh <= 0.0 {
            return;
        }
        let (x0, y0, x1, y1) = self.bounds_i32(dx, dy, dw, dh, clip);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let stride = (self.width as usize) * 4;
        let aw = atlas_w as usize;
        let max_ax = atlas_w as i32 - 1;
        let max_ay = atlas_h as i32 - 1;
        let max_ax_u = atlas_w as usize - 1;
        let max_ay_u = atlas_h as usize - 1;
        let alpha_scale = color[3] as f32 / 255.0;
        let c0 = color[0];
        let c1 = color[1];
        let c2 = color[2];

        for py in y0..y1 {
            let v = (py as f32 + 0.5 - dy) / dh;
            let ay = sy + v * sh - 0.5;
            let ay_fl = ay.floor();
            let ay0 = (ay_fl as i32).clamp(0, max_ay) as usize;
            let ay1 = (ay0 + 1).min(max_ay_u);
            let fy = (ay - ay_fl).clamp(0.0, 1.0);
            let arow0 = &atlas[ay0 * aw..(ay0 + 1) * aw];
            let arow1 = &atlas[ay1 * aw..(ay1 + 1) * aw];
            let row = &mut fb[((py - band_y0) as usize) * stride..((py - band_y0) as usize + 1) * stride];

            for px in x0..x1 {
                let u = (px as f32 + 0.5 - dx) / dw;
                let ax = sx + u * sw - 0.5;
                let ax_fl = ax.floor();
                let ax0 = (ax_fl as i32).clamp(0, max_ax) as usize;
                let ax1 = (ax0 + 1).min(max_ax_u);

                let b00 = arow0[ax0];
                let b10 = arow0[ax1];
                let b01 = arow1[ax0];
                let b11 = arow1[ax1];
                if (b00 | b10 | b01 | b11) == 0 {
                    continue;
                }

                let alpha = if b00 == b10 && b00 == b01 && b00 == b11 {
                    (b00 as f32 * alpha_scale).round() as u8
                } else {
                    let fx = (ax - ax_fl).clamp(0.0, 1.0);
                    let a00 = b00 as f32;
                    let a10 = b10 as f32;
                    let a01 = b01 as f32;
                    let a11 = b11 as f32;
                    let top = a00 + (a10 - a00) * fx;
                    let bot = a01 + (a11 - a01) * fx;
                    ((top + (bot - top) * fy) * alpha_scale).round() as u8
                };
                if alpha > 0 {
                    blend_pixel_in_row(row, px as usize, c0, c1, c2, alpha);
                }
            }
        }
    }
}

/// Renders all 11 Spotify TV screens (`01_home.png`..`11_jam.png`) at 1920×1080
/// into `out_dir` for automated parity verification, reusing a single DrawList,
/// RGBA framebuffer, and PNG output buffer across all screens.
pub fn render_all_demo_screens(out_dir: &Path) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(out_dir)?;
    let renderer = SoftwareRenderer::new_1080p();
    let mut dl = DrawList::new();
    let mut fb = vec![0u8; (RENDER_1080P_W as usize) * (RENDER_1080P_H as usize) * 4];
    let mut png = Vec::new();
    let mut paths = Vec::with_capacity(ScreenId::ALL.len());
    for &screen in &ScreenId::ALL {
        let state = UiState::demo_for_screen(screen);
        renderer.render_screen_png_into(&state, &mut dl, &mut fb, &mut png);
        let path = out_dir.join(screen.filename());
        std::fs::write(&path, &png)?;
        paths.push(path);
    }
    Ok(paths)
}

/// Pure-`std` PNG encoder (RGBA8, uncompressed DEFLATE stored blocks).
pub fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    encode_png_rgba_into(width, height, rgba, &mut out);
    out
}

/// Zero-intermediate-buffer streaming PNG encoder (RGBA8, uncompressed DEFLATE stored blocks).
/// Produces byte-for-byte identical PNGs to `encode_png_rgba` while eliminating the 3×8.3 MB
/// temporary `scanlines`, `zlib`, and `crc_buf` allocations.
pub fn encode_png_rgba_into(width: u32, height: u32, rgba: &[u8], out: &mut Vec<u8>) {
    let row_bytes = (width as usize) * 4;
    let h = height as usize;
    let raw_len = (row_bytes + 1) * h;
    let num_blocks = if raw_len == 0 {
        1
    } else {
        (raw_len + 65534) / 65535
    };
    let idat_len = 2 + num_blocks * 5 + raw_len + 4;
    let total_png_len = 8 + (12 + 13) + (12 + idat_len) + 12;

    out.clear();
    if out.capacity() < total_png_len {
        out.reserve(total_png_len - out.len());
    }

    // PNG signature
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    // IHDR chunk (stack buffer, 0 alloc)
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // color type RGBA
    ihdr[10] = 0; // compression
    ihdr[11] = 0; // filter
    ihdr[12] = 0; // interlace
    write_png_chunk(out, b"IHDR", &ihdr);

    // IDAT chunk header
    out.extend_from_slice(&(idat_len as u32).to_be_bytes());
    let idat_tag_start = out.len();
    out.extend_from_slice(b"IDAT");

    // Zlib header (CM=8, CINFO=7, FCHECK=1)
    out.push(0x78);
    out.push(0x01);

    let mut adler_a: u32 = 1;
    let mut adler_b: u32 = 0;
    let mut total_rem = raw_len;
    let mut block_rem: usize = 0;

    #[inline]
    fn emit_deflate_slice(
        out: &mut Vec<u8>,
        mut data: &[u8],
        total_rem: &mut usize,
        block_rem: &mut usize,
        adler_a: &mut u32,
        adler_b: &mut u32,
    ) {
        while !data.is_empty() {
            if *block_rem == 0 {
                let chunk_len = (*total_rem).min(65535);
                let is_final = chunk_len == *total_rem;
                out.push(if is_final { 0x01 } else { 0x00 });
                let len_u16 = chunk_len as u16;
                let nlen = !len_u16;
                out.extend_from_slice(&len_u16.to_le_bytes());
                out.extend_from_slice(&nlen.to_le_bytes());
                *block_rem = chunk_len;
            }
            let take = data.len().min(*block_rem);
            let piece = &data[..take];
            out.extend_from_slice(piece);
            adler32_update(adler_a, adler_b, piece);
            data = &data[take..];
            *block_rem -= take;
            *total_rem -= take;
        }
    }

    if raw_len == 0 {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
    } else {
        const ZERO_CHUNK: [u8; 4096] = [0u8; 4096];
        let filter_none = [0u8; 1];
        for y in 0..h {
            emit_deflate_slice(
                out,
                &filter_none,
                &mut total_rem,
                &mut block_rem,
                &mut adler_a,
                &mut adler_b,
            );
            let start = y * row_bytes;
            let end = start + row_bytes;
            if end <= rgba.len() {
                emit_deflate_slice(
                    out,
                    &rgba[start..end],
                    &mut total_rem,
                    &mut block_rem,
                    &mut adler_a,
                    &mut adler_b,
                );
            } else {
                let mut left = row_bytes;
                while left > 0 {
                    let n = left.min(ZERO_CHUNK.len());
                    emit_deflate_slice(
                        out,
                        &ZERO_CHUNK[..n],
                        &mut total_rem,
                        &mut block_rem,
                        &mut adler_a,
                        &mut adler_b,
                    );
                    left -= n;
                }
            }
        }
    }

    let adler = (adler_b << 16) | adler_a;
    out.extend_from_slice(&adler.to_be_bytes());
    let idat_crc = crc32(&out[idat_tag_start..]);
    out.extend_from_slice(&idat_crc.to_be_bytes());

    write_png_chunk(out, b"IEND", &[]);
}

fn write_png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let tag_start = out.len();
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    let crc = crc32(&out[tag_start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Chunked Adler-32 update (NMAX = 5552 deferred modulo, bit-exact with per-byte modulo).
#[inline]
fn adler32_update(a: &mut u32, b: &mut u32, data: &[u8]) {
    const MOD_ADLER: u32 = 65521;
    const NMAX: usize = 5552;
    let mut s1 = *a;
    let mut s2 = *b;
    for chunk in data.chunks(NMAX) {
        for &byte in chunk {
            s1 += byte as u32;
            s2 += s1;
        }
        s1 %= MOD_ADLER;
        s2 %= MOD_ADLER;
    }
    *a = s1;
    *b = s2;
}

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            if (c & 1) != 0 {
                c = 0xEDB8_8320 ^ (c >> 1);
            } else {
                c >>= 1;
            }
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

#[inline]
fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc = CRC32_TABLE[((crc ^ byte as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

#[cfg(test)]
mod clip_tests {
    use super::*;

    #[test]
    fn test_software_renderer_clip_push_pop() {
        let renderer = SoftwareRenderer::with_size(128, 72);
        let mut dl = DrawList::new();
        dl.push_clip(100.0, 100.0, 200.0, 200.0);
        dl.push(DrawCmd::Rect {
            x: 0.0,
            y: 0.0,
            w: 1280.0,
            h: 720.0,
            radius: 0.0,
            color: [29, 185, 84, 255],
        });
        dl.pop_clip();
        let rgba = renderer.render_to_rgba(&dl.commands, [10, 10, 10, 255]);
        let px = |x: u32, y: u32| -> [u8; 4] {
            let i = ((y * 128 + x) * 4) as usize;
            [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
        };
        // Scale is 0.1 -> clip is [10..30, 10..30]
        assert_eq!(px(5, 5), [10, 10, 10, 255]);
        assert_eq!(px(15, 15), [29, 185, 84, 255]);
        assert_eq!(px(35, 35), [10, 10, 10, 255]);
    }
}
