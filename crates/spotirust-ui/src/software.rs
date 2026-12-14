//! Fast 1920×1080 RGBA software renderer & pure-`std` PNG encoder for `DrawCmd`.
//! Used by `spotirust-app --render-screens` and `scripts/verify_ui_parity.py`.

use crate::font_atlas::{decode_atlas_alpha, find_glyph, ATLAS_H, ATLAS_W, BAKED_SIZE};
use crate::icon_atlas::{decode_icon_atlas, ICON_ATLAS_H, ICON_ATLAS_W, ICON_CELL};
use crate::render::build_ui_draw_list;
use crate::state::{ScreenId, UiState};
use crate::theme::{BG_BASE, LOGICAL_WIDTH};
use spotirust_core::error::Result;
use spotirust_core::jpeg::RgbaImage;
use spotirust_webos::{fallback_glyph_char, DrawCmd, TEXT_WRAP_EPSILON_PX};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const RENDER_1080P_W: u32 = 1920;
pub const RENDER_1080P_H: u32 = 1080;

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
        let pixel_count = (self.width as usize) * (self.height as usize);
        let mut fb = vec![0u8; pixel_count * 4];
        for px in fb.chunks_exact_mut(4) {
            px.copy_from_slice(&bg);
        }

        let s = self.scale;
        for cmd in commands {
            match cmd {
                DrawCmd::Rect {
                    x,
                    y,
                    w,
                    h,
                    radius,
                    color,
                } => {
                    self.draw_rounded_rect(&mut fb, *x * s, *y * s, *w * s, *h * s, *radius * s, *color);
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
                        &mut fb,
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
                        &mut fb,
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
                        &mut fb,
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
                    self.draw_icon(&mut fb, *x * s, *y * s, *size * s, *color, *icon_idx);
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
                        &mut fb,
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
                    self.draw_qr(&mut fb, *x * s, *y * s, *size * s, *modules_side, modules);
                }
            }
        }
        fb
    }

    pub fn render_screen_png(&self, state: &UiState) -> Vec<u8> {
        let cmds = build_ui_draw_list(state);
        let rgba = self.render_to_rgba(&cmds, BG_BASE);
        encode_png_rgba(self.width, self.height, &rgba)
    }

    #[inline]
    fn blend_pixel(&self, fb: &mut [u8], px: i32, py: i32, src: [u8; 4]) {
        if px < 0 || py < 0 || px >= self.width as i32 || py >= self.height as i32 || src[3] == 0 {
            return;
        }
        let idx = ((py as usize) * (self.width as usize) + (px as usize)) * 4;
        if src[3] == 255 {
            fb[idx..idx + 4].copy_from_slice(&src);
            return;
        }
        let a = src[3] as u32;
        let inv = 255 - a;
        fb[idx] = ((src[0] as u32 * a + fb[idx] as u32 * inv + 127) / 255) as u8;
        fb[idx + 1] = ((src[1] as u32 * a + fb[idx + 1] as u32 * inv + 127) / 255) as u8;
        fb[idx + 2] = ((src[2] as u32 * a + fb[idx + 2] as u32 * inv + 127) / 255) as u8;
        fb[idx + 3] = 255;
    }

    fn bounds_i32(&self, x: f32, y: f32, w: f32, h: f32) -> (i32, i32, i32, i32) {
        let x0 = (x.floor() as i32).max(0);
        let y0 = (y.floor() as i32).max(0);
        let x1 = ((x + w).ceil() as i32).min(self.width as i32);
        let y1 = ((y + h).ceil() as i32).min(self.height as i32);
        (x0, y0, x1, y1)
    }

    fn draw_rounded_rect(
        &self,
        fb: &mut [u8],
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
        let (x0, y0, x1, y1) = self.bounds_i32(x, y, w, h);
        let r = radius.min(w * 0.5).min(h * 0.5);
        if r < 1.0 {
            for py in y0..y1 {
                for px in x0..x1 {
                    self.blend_pixel(fb, px, py, color);
                }
            }
            return;
        }
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let bx = w * 0.5 - r;
        let by = h * 0.5 - r;
        for py in y0..y1 {
            let dy = (py as f32 + 0.5 - cy).abs() - by;
            for px in x0..x1 {
                let dx = (px as f32 + 0.5 - cx).abs() - bx;
                let d = if dx > 0.0 && dy > 0.0 {
                    (dx * dx + dy * dy).sqrt() - r
                } else {
                    dx.max(dy) - r
                };
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let a = ((color[3] as f32) * cov).round() as u8;
                    self.blend_pixel(fb, px, py, [color[0], color[1], color[2], a]);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_stroke_rect(
        &self,
        fb: &mut [u8],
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
        let (x0, y0, x1, y1) = self.bounds_i32(rx, ry, rw, rh);
        let cx = rx + rw * 0.5;
        let cy = ry + rh * 0.5;
        let half_w = rw * 0.5 - stroke_w * 0.5;
        let half_h = rh * 0.5 - stroke_w * 0.5;
        let r = radius.min(half_w).min(half_h);
        let bx = half_w - r;
        let by = half_h - r;
        let half_sw = stroke_w * 0.5;
        for py in y0..y1 {
            let dy = (py as f32 + 0.5 - cy).abs() - by;
            for px in x0..x1 {
                let dx = (px as f32 + 0.5 - cx).abs() - bx;
                let d = if dx > 0.0 && dy > 0.0 {
                    (dx * dx + dy * dy).sqrt() - r
                } else {
                    dx.max(dy) - r
                };
                let cov = (half_sw + 0.5 - d.abs()).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let a = ((color[3] as f32) * cov).round() as u8;
                    self.blend_pixel(fb, px, py, [color[0], color[1], color[2], a]);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_gradient_rect(
        &self,
        fb: &mut [u8],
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
        let (x0, y0, x1, y1) = self.bounds_i32(x, y, w, h);
        for py in y0..y1 {
            let t = ((py as f32 + 0.5 - y) / h).clamp(0.0, 1.0);
            let col = [
                (top[0] as f32 + (bot[0] as f32 - top[0] as f32) * t).round() as u8,
                (top[1] as f32 + (bot[1] as f32 - top[1] as f32) * t).round() as u8,
                (top[2] as f32 + (bot[2] as f32 - top[2] as f32) * t).round() as u8,
                (top[3] as f32 + (bot[3] as f32 - top[3] as f32) * t).round() as u8,
            ];
            for px in x0..x1 {
                self.blend_pixel(fb, px, py, col);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &self,
        fb: &mut [u8],
        x: f32,
        y: f32,
        size: f32,
        bold: bool,
        color: [u8; 4],
        text: &str,
        max_width: f32,
    ) {
        if text.is_empty() || size <= 0.0 || color[3] == 0 {
            return;
        }
        let scale = size / BAKED_SIZE;
        let mut pen_x = x;
        let limit = if max_width > 0.0 {
            x + max_width
        } else {
            self.width as f32
        };

        for ch in text.chars() {
            let glyph = match find_glyph(ch, bold) {
                Some(g) => g,
                None => {
                    let fb_ch = fallback_glyph_char(ch);
                    if fb_ch != ch {
                        match find_glyph(fb_ch, bold) {
                            Some(g) => g,
                            None => {
                                let adv = size * 0.45;
                                if pen_x + adv > limit + TEXT_WRAP_EPSILON_PX * self.scale {
                                    break;
                                }
                                pen_x += adv;
                                continue;
                            }
                        }
                    } else {
                        let adv = size * 0.45;
                        if pen_x + adv > limit + TEXT_WRAP_EPSILON_PX * self.scale {
                            break;
                        }
                        pen_x += adv;
                        continue;
                    }
                }
            };

            let adv = (glyph.adv_16 as f32 / 16.0) * scale;
            if pen_x + adv > limit + TEXT_WRAP_EPSILON_PX * self.scale {
                break;
            }
            if glyph.w > 0 && glyph.h > 0 {
                let gx = pen_x + glyph.xoff as f32 * scale;
                let gy = y + glyph.yoff as f32 * scale;
                let gw = glyph.w as f32 * scale;
                let gh = glyph.h as f32 * scale;
                self.blit_alpha_region(
                    fb,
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

    fn draw_icon(&self, fb: &mut [u8], x: f32, y: f32, size: f32, color: [u8; 4], icon_idx: usize) {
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
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        texture_id: u64,
        tint: [u8; 4],
    ) {
        if let Some(img) = self.textures.get(&texture_id) {
            let (x0, y0, x1, y1) = self.bounds_i32(x, y, w, h);
            let r = radius.min(w * 0.5).min(h * 0.5);
            let cx = x + w * 0.5;
            let cy = y + h * 0.5;
            let bx = w * 0.5 - r;
            let by = h * 0.5 - r;
            for py in y0..y1 {
                let sy = (((py as f32 + 0.5 - y) / h) * img.height as f32)
                    .clamp(0.0, (img.height - 1) as f32) as usize;
                let dy = (py as f32 + 0.5 - cy).abs() - by;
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
                    let sx = (((px as f32 + 0.5 - x) / w) * img.width as f32)
                        .clamp(0.0, (img.width - 1) as f32) as usize;
                    let idx = (sy * img.width as usize + sx) * 4;
                    if idx + 3 < img.data.len() {
                        let base_a = ((img.data[idx + 3] as u16 * tint[3] as u16) / 255) as f32;
                        let col = [
                            ((img.data[idx] as u16 * tint[0] as u16) / 255) as u8,
                            ((img.data[idx + 1] as u16 * tint[1] as u16) / 255) as u8,
                            ((img.data[idx + 2] as u16 * tint[2] as u16) / 255) as u8,
                            (base_a * cov).round() as u8,
                        ];
                        self.blend_pixel(fb, px, py, col);
                    }
                }
            }
        } else {
            self.draw_rounded_rect(fb, x, y, w, h, radius, [42, 42, 48, 255]);
        }
    }

    fn draw_qr(
        &self,
        fb: &mut [u8],
        x: f32,
        y: f32,
        size: f32,
        modules_side: usize,
        modules: &[bool],
    ) {
        if modules_side == 0 || size <= 0.0 {
            return;
        }
        self.draw_rounded_rect(fb, x, y, size, size, 0.0, [255, 255, 255, 255]);
        let quiet = 2usize;
        let total_cells = modules_side + quiet * 2;
        let cell = size / total_cells as f32;
        for row in 0..modules_side {
            for col in 0..modules_side {
                let idx = row * modules_side + col;
                if idx < modules.len() && modules[idx] {
                    let mx = x + (col + quiet) as f32 * cell;
                    let my = y + (row + quiet) as f32 * cell;
                    self.draw_rounded_rect(
                        fb,
                        mx,
                        my,
                        cell.ceil(),
                        cell.ceil(),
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
        let (x0, y0, x1, y1) = self.bounds_i32(dx, dy, dw, dh);
        for py in y0..y1 {
            let v = (py as f32 + 0.5 - dy) / dh;
            let ay = sy + v * sh - 0.5;
            let ay0 = (ay.floor() as i32).clamp(0, atlas_h as i32 - 1) as usize;
            let ay1 = (ay0 + 1).min(atlas_h as usize - 1);
            let fy = (ay - ay.floor()).clamp(0.0, 1.0);
            for px in x0..x1 {
                let u = (px as f32 + 0.5 - dx) / dw;
                let ax = sx + u * sw - 0.5;
                let ax0 = (ax.floor() as i32).clamp(0, atlas_w as i32 - 1) as usize;
                let ax1 = (ax0 + 1).min(atlas_w as usize - 1);
                let fx = (ax - ax.floor()).clamp(0.0, 1.0);

                let aw = atlas_w as usize;
                let a00 = atlas[ay0 * aw + ax0] as f32;
                let a10 = atlas[ay0 * aw + ax1] as f32;
                let a01 = atlas[ay1 * aw + ax0] as f32;
                let a11 = atlas[ay1 * aw + ax1] as f32;
                let top = a00 + (a10 - a00) * fx;
                let bot = a01 + (a11 - a01) * fx;
                let alpha = ((top + (bot - top) * fy) * (color[3] as f32 / 255.0)).round() as u8;
                if alpha > 0 {
                    self.blend_pixel(fb, px, py, [color[0], color[1], color[2], alpha]);
                }
            }
        }
    }
}

/// Renders all 10 Spotify TV screens (`01_home.png`..`10_login.png`) at 1920×1080
/// into `out_dir` for automated parity verification.
pub fn render_all_demo_screens(out_dir: &Path) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(out_dir)?;
    let renderer = SoftwareRenderer::new_1080p();
    let mut paths = Vec::with_capacity(ScreenId::ALL.len());
    for &screen in &ScreenId::ALL {
        let state = UiState::demo_for_screen(screen);
        let png = renderer.render_screen_png(&state);
        let path = out_dir.join(screen.filename());
        std::fs::write(&path, &png)?;
        paths.push(path);
    }
    Ok(paths)
}

/// Pure-`std` PNG encoder (RGBA8, uncompressed DEFLATE stored blocks).
pub fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let row_bytes = (width as usize) * 4;
    let raw_len = (row_bytes + 1) * (height as usize);
    let mut scanlines = Vec::with_capacity(raw_len);
    for y in 0..(height as usize) {
        scanlines.push(0u8); // filter type 0 (None)
        let start = y * row_bytes;
        let end = start + row_bytes;
        if end <= rgba.len() {
            scanlines.extend_from_slice(&rgba[start..end]);
        } else {
            scanlines.resize(scanlines.len() + row_bytes, 0);
        }
    }

    // Zlib stream with stored DEFLATE blocks (max 65535 bytes per block)
    let mut zlib = Vec::with_capacity(scanlines.len() + 64);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut offset = 0usize;
    while offset < scanlines.len() {
        let remaining = scanlines.len() - offset;
        let chunk_len = remaining.min(65535);
        let is_final = offset + chunk_len >= scanlines.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len_u16 = chunk_len as u16;
        let nlen = !len_u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&nlen.to_le_bytes());
        zlib.extend_from_slice(&scanlines[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    if scanlines.is_empty() {
        zlib.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
    }
    let adler = adler32(&scanlines);
    zlib.extend_from_slice(&adler.to_be_bytes());

    let mut out = Vec::with_capacity(zlib.len() + 64);
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // color type RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    write_png_chunk(&mut out, b"IHDR", &ihdr);
    write_png_chunk(&mut out, b"IDAT", &zlib);
    write_png_chunk(&mut out, b"IEND", &[]);
    out
}

fn write_png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    let mut crc_buf = Vec::with_capacity(4 + data.len());
    crc_buf.extend_from_slice(tag);
    crc_buf.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_buf).to_be_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + byte as u32) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}
