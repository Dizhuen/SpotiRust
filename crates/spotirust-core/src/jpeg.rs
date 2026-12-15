//! Pure-Rust Baseline & Progressive (SOF0/SOF1/SOF2) JPEG decoder + PNG (`libz.so.1`)
//! + optional WebP (`libwebp.so`) decoder + bilinear downsampler for Spotify album/artist artwork.

#[cfg(unix)]
use std::ffi::{c_void, CString};
#[cfg(unix)]
use std::os::raw::{c_char, c_int, c_ulong};
#[cfg(unix)]
use std::sync::OnceLock;

/// Strict maximum decoded dimension for PNG/WebP (1024px to support 1000x667 artist banners & 640x640 covers).
pub const MAX_IMAGE_DIM: usize = 1024;
/// Strict maximum decoded dimension for JPEG SOF0/SOF1/SOF2 (1024px to support 1000x667 artist banners & 640x640 covers).
pub const MAX_JPEG_DIM: usize = 1024;
/// Strict cap on progressive JPEG coefficient buffers (4 MiB; 1024x1024 4:2:0 needs ~3.0 MiB).
pub const MAX_PROG_COEFF_BYTES: usize = 4 * 1024 * 1024;
/// Strict cap on accumulated PNG IDAT payload (8 MB, matching spotifast's MAX_ART_BYTES).
const MAX_PNG_IDAT_BYTES: usize = 8 * 1024 * 1024;

#[cfg(unix)]
extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

#[derive(Debug, Clone)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// Stack-allocated JPEG Huffman table with an 8-bit O(1) direct LUT + canonical fallback.
/// Zero heap allocations per table build.
#[derive(Clone)]
struct HuffTable {
    fast_sym: [u8; 256],
    fast_len: [u8; 256],
    max_code: [i32; 17],
    delta: [i32; 17],
    values: [u8; 256],
    val_count: usize,
}

impl Default for HuffTable {
    fn default() -> Self {
        Self {
            fast_sym: [0u8; 256],
            fast_len: [0u8; 256],
            max_code: [-1i32; 17],
            delta: [0i32; 17],
            values: [0u8; 256],
            val_count: 0,
        }
    }
}

impl HuffTable {
    /// Builds canonical Huffman + 8-bit fast LUT. Returns `false` if the DHT is oversubscribed
    /// or malformed so the caller rejects the JPEG cleanly without panicking.
    fn build(&mut self, bits: &[u8; 16], vals: &[u8]) -> bool {
        self.fast_len.fill(0);
        self.max_code.fill(-1);
        self.delta.fill(0);
        self.val_count = 0;

        let mut code: u32 = 0;
        let mut idx = 0usize;
        for len in 1..=16 {
            let count = bits[len - 1] as usize;
            let limit: u32 = 1u32 << len;
            if count > 0 {
                self.delta[len] = (idx as i32) - (code as i32);
                for _ in 0..count {
                    if code >= limit || idx >= vals.len() || idx >= 256 {
                        return false;
                    }
                    let sym = vals[idx];
                    self.values[idx] = sym;
                    if len <= 8 {
                        let shift = 8 - len;
                        let base = (code as usize) << shift;
                        let fill = 1usize << shift;
                        if base.checked_add(fill).map_or(true, |end| end > 256) {
                            return false;
                        }
                        for k in 0..fill {
                            self.fast_sym[base + k] = sym;
                            self.fast_len[base + k] = len as u8;
                        }
                    }
                    idx += 1;
                    code += 1;
                }
                self.max_code[len] = (code as i32) - 1;
            }
            code <<= 1;
        }
        self.val_count = idx;
        true
    }

    #[inline(always)]
    fn decode(&self, br: &mut BitReader<'_>) -> Option<u8> {
        if br.bits < 8 {
            br.fill();
        }
        if br.bits >= 8 {
            let top8 = ((br.buf >> (br.bits - 8)) & 0xFF) as usize;
            let len = self.fast_len[top8];
            if len != 0 {
                br.bits -= len;
                return Some(self.fast_sym[top8]);
            }
        }
        self.decode_slow(br)
    }

    #[cold]
    fn decode_slow(&self, br: &mut BitReader<'_>) -> Option<u8> {
        let mut code: i32 = 0;
        for len in 1..=16 {
            code = (code << 1) | (br.read_bit()? as i32);
            if code <= self.max_code[len] {
                let idx = (code + self.delta[len]) as usize;
                if idx < self.val_count {
                    return Some(self.values[idx]);
                }
                return None;
            }
        }
        None
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u32,
    bits: u8,
    hit_marker: bool,
}

impl<'a> BitReader<'a> {
    #[inline]
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self {
            data,
            pos,
            buf: 0,
            bits: 0,
            hit_marker: false,
        }
    }

    #[inline]
    fn fill(&mut self) {
        let data = self.data;
        let len = data.len();
        while self.bits <= 24 && self.pos < len && !self.hit_marker {
            let b = data[self.pos];
            self.pos += 1;
            if b == 0xFF && self.pos < len {
                let next = data[self.pos];
                if next == 0x00 {
                    self.pos += 1;
                } else {
                    self.pos -= 1;
                    self.hit_marker = true;
                    break;
                }
            }
            self.buf = (self.buf << 8) | (b as u32);
            self.bits += 8;
        }
    }

    #[inline(always)]
    fn read_bit(&mut self) -> Option<u8> {
        if self.bits == 0 {
            self.fill();
            if self.bits == 0 {
                return None;
            }
        }
        self.bits -= 1;
        Some(((self.buf >> self.bits) & 1) as u8)
    }

    #[inline(always)]
    fn read_bits(&mut self, n: u8) -> Option<u16> {
        if n == 0 {
            return Some(0);
        }
        if self.bits < n {
            self.fill();
            if self.bits < n {
                return None;
            }
        }
        self.bits -= n;
        let mask = (1u32 << n) - 1;
        Some(((self.buf >> self.bits) & mask) as u16)
    }

    fn consume_restart_marker(&mut self) {
        let unread_bytes = (self.bits / 8) as usize;
        if !self.hit_marker && unread_bytes > 0 {
            let mut rewound = 0;
            while rewound < unread_bytes && self.pos > 0 {
                self.pos -= 1;
                if self.pos > 0 && self.data[self.pos] == 0x00 && self.data[self.pos - 1] == 0xFF {
                    self.pos -= 1;
                }
                rewound += 1;
            }
        }
        self.buf = 0;
        self.bits = 0;
        self.hit_marker = false;
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xFF {
                let m = self.data[self.pos + 1];
                if m == 0xFF {
                    self.pos += 1;
                    continue;
                }
                if (0xD0..=0xD7).contains(&m) {
                    self.pos += 2;
                }
                break;
            }
            self.pos += 1;
        }
    }

    fn finish_scan_pos(&mut self) -> usize {
        if !self.hit_marker {
            let unread_bytes = (self.bits / 8) as usize;
            let mut rewound = 0;
            while rewound < unread_bytes && self.pos > 0 {
                self.pos -= 1;
                if self.pos > 0 && self.data[self.pos] == 0x00 && self.data[self.pos - 1] == 0xFF {
                    self.pos -= 1;
                }
                rewound += 1;
            }
        }
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xFF {
                let next = self.data[self.pos + 1];
                if next == 0xFF {
                    self.pos += 1;
                    continue;
                }
                if next != 0x00 && !(0xD0..=0xD7).contains(&next) {
                    break;
                }
                self.pos += 2;
                continue;
            }
            self.pos += 1;
        }
        self.pos
    }
}

#[inline(always)]
fn extend(v: u16, n: u8) -> i32 {
    if n == 0 || n > 15 {
        return 0;
    }
    let vt = 1u16 << (n - 1);
    if v < vt {
        (v as i32) - ((1i32 << n) - 1)
    } else {
        v as i32
    }
}

const ZIGZAG: [usize; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10,
    17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
];

/// Fast pure-integer separable Loeffler/IJG 8x8 IDCT (zero `f32` ops for ARMv7 + x86_64).
/// Includes an all-zero-AC fast path for flat/smooth blocks.
fn idct_8x8(block: &[i32; 64], out: &mut [u8; 64]) {
    let mut tmp = [0i32; 64];

    // Pass 1: 1D IDCT on columns (results scaled by 4)
    for x in 0..8 {
        let s0 = block[x];
        let s1 = block[x + 8];
        let s2 = block[x + 16];
        let s3 = block[x + 24];
        let s4 = block[x + 32];
        let s5 = block[x + 40];
        let s6 = block[x + 48];
        let s7 = block[x + 56];

        if (s1 | s2 | s3 | s4 | s5 | s6 | s7) == 0 {
            let dc = s0.wrapping_shl(2);
            tmp[x] = dc;
            tmp[x + 8] = dc;
            tmp[x + 16] = dc;
            tmp[x + 24] = dc;
            tmp[x + 32] = dc;
            tmp[x + 40] = dc;
            tmp[x + 48] = dc;
            tmp[x + 56] = dc;
            continue;
        }

        let p2 = s2;
        let p3 = s6;
        let p1 = p2.wrapping_add(p3).wrapping_mul(2217);
        let t2 = p1.wrapping_add(p3.wrapping_mul(-7568));
        let t3 = p1.wrapping_add(p2.wrapping_mul(3135));

        let p2 = s0;
        let p3 = s4;
        let t0 = p2.wrapping_add(p3).wrapping_shl(12);
        let t1 = p2.wrapping_sub(p3).wrapping_shl(12);

        let x0 = t0.wrapping_add(t3).wrapping_add(512);
        let x3 = t0.wrapping_sub(t3).wrapping_add(512);
        let x1 = t1.wrapping_add(t2).wrapping_add(512);
        let x2 = t1.wrapping_sub(t2).wrapping_add(512);

        let mut t0 = s7;
        let mut t1 = s5;
        let mut t2 = s3;
        let mut t3 = s1;

        let p3 = t0.wrapping_add(t2);
        let p4 = t1.wrapping_add(t3);
        let p1 = t0.wrapping_add(t3);
        let p2 = t1.wrapping_add(t2);
        let p5 = p3.wrapping_add(p4).wrapping_mul(4816);

        t0 = t0.wrapping_mul(1223);
        t1 = t1.wrapping_mul(8410);
        t2 = t2.wrapping_mul(12586);
        t3 = t3.wrapping_mul(6149);

        let p1 = p5.wrapping_add(p1.wrapping_mul(-3686));
        let p2 = p5.wrapping_add(p2.wrapping_mul(-10498));
        let p3 = p3.wrapping_mul(-8035);
        let p4 = p4.wrapping_mul(-1598);

        t3 = t3.wrapping_add(p1).wrapping_add(p4);
        t2 = t2.wrapping_add(p2).wrapping_add(p3);
        t1 = t1.wrapping_add(p2).wrapping_add(p4);
        t0 = t0.wrapping_add(p1).wrapping_add(p3);

        tmp[x] = x0.wrapping_add(t3) >> 10;
        tmp[x + 56] = x0.wrapping_sub(t3) >> 10;
        tmp[x + 8] = x1.wrapping_add(t2) >> 10;
        tmp[x + 48] = x1.wrapping_sub(t2) >> 10;
        tmp[x + 16] = x2.wrapping_add(t1) >> 10;
        tmp[x + 40] = x2.wrapping_sub(t1) >> 10;
        tmp[x + 24] = x3.wrapping_add(t0) >> 10;
        tmp[x + 32] = x3.wrapping_sub(t0) >> 10;
    }

    // Pass 2: 1D IDCT on rows + level shift (+128) + clamp to [0, 255]
    const BIAS: i32 = 65536 + (128 << 17);
    for y in 0..8 {
        let row = y * 8;
        let s0 = tmp[row];
        let s1 = tmp[row + 1];
        let s2 = tmp[row + 2];
        let s3 = tmp[row + 3];
        let s4 = tmp[row + 4];
        let s5 = tmp[row + 5];
        let s6 = tmp[row + 6];
        let s7 = tmp[row + 7];

        if (s1 | s2 | s3 | s4 | s5 | s6 | s7) == 0 {
            let v = ((s0.wrapping_shl(12).wrapping_add(BIAS)) >> 17).clamp(0, 255) as u8;
            out[row..row + 8].fill(v);
            continue;
        }

        let p2 = s2;
        let p3 = s6;
        let p1 = p2.wrapping_add(p3).wrapping_mul(2217);
        let t2 = p1.wrapping_add(p3.wrapping_mul(-7568));
        let t3 = p1.wrapping_add(p2.wrapping_mul(3135));

        let p2 = s0;
        let p3 = s4;
        let t0 = p2.wrapping_add(p3).wrapping_shl(12);
        let t1 = p2.wrapping_sub(p3).wrapping_shl(12);

        let x0 = t0.wrapping_add(t3).wrapping_add(BIAS);
        let x3 = t0.wrapping_sub(t3).wrapping_add(BIAS);
        let x1 = t1.wrapping_add(t2).wrapping_add(BIAS);
        let x2 = t1.wrapping_sub(t2).wrapping_add(BIAS);

        let mut t0 = s7;
        let mut t1 = s5;
        let mut t2 = s3;
        let mut t3 = s1;

        let p3 = t0.wrapping_add(t2);
        let p4 = t1.wrapping_add(t3);
        let p1 = t0.wrapping_add(t3);
        let p2 = t1.wrapping_add(t2);
        let p5 = p3.wrapping_add(p4).wrapping_mul(4816);

        t0 = t0.wrapping_mul(1223);
        t1 = t1.wrapping_mul(8410);
        t2 = t2.wrapping_mul(12586);
        t3 = t3.wrapping_mul(6149);

        let p1 = p5.wrapping_add(p1.wrapping_mul(-3686));
        let p2 = p5.wrapping_add(p2.wrapping_mul(-10498));
        let p3 = p3.wrapping_mul(-8035);
        let p4 = p4.wrapping_mul(-1598);

        t3 = t3.wrapping_add(p1).wrapping_add(p4);
        t2 = t2.wrapping_add(p2).wrapping_add(p3);
        t1 = t1.wrapping_add(p2).wrapping_add(p4);
        t0 = t0.wrapping_add(p1).wrapping_add(p3);

        out[row] = ((x0.wrapping_add(t3)) >> 17).clamp(0, 255) as u8;
        out[row + 7] = ((x0.wrapping_sub(t3)) >> 17).clamp(0, 255) as u8;
        out[row + 1] = ((x1.wrapping_add(t2)) >> 17).clamp(0, 255) as u8;
        out[row + 6] = ((x1.wrapping_sub(t2)) >> 17).clamp(0, 255) as u8;
        out[row + 2] = ((x2.wrapping_add(t1)) >> 17).clamp(0, 255) as u8;
        out[row + 5] = ((x2.wrapping_sub(t1)) >> 17).clamp(0, 255) as u8;
        out[row + 3] = ((x3.wrapping_add(t0)) >> 17).clamp(0, 255) as u8;
        out[row + 4] = ((x3.wrapping_sub(t0)) >> 17).clamp(0, 255) as u8;
    }
}

/// Pure-integer fixed-point JFIF YCbCr -> RGB conversion (zero `f32` ops).
#[inline(always)]
fn ycbcr_to_rgb(y: u8, cb: u8, cr: u8) -> (u8, u8, u8) {
    let y = (y as i32) << 16;
    let cb = cb as i32 - 128;
    let cr = cr as i32 - 128;
    let r = ((y + 91881 * cr + 32768) >> 16).clamp(0, 255) as u8;
    let g = ((y - 22554 * cb - 46802 * cr + 32768) >> 16).clamp(0, 255) as u8;
    let b = ((y + 116130 * cb + 32768) >> 16).clamp(0, 255) as u8;
    (r, g, b)
}

#[derive(Clone, Default)]
struct Component {
    id: u8,
    h_samp: usize,
    v_samp: usize,
    q_id: usize,
    dc_id: usize,
    ac_id: usize,
    dc_pred: i32,
}

/// Writes one decoded MCU's component planes into the destination RGBA buffer.
#[inline]
#[allow(clippy::too_many_arguments)]
fn write_mcu_rgba(
    rgba: &mut [u8],
    width: usize,
    height: usize,
    mr: usize,
    mc: usize,
    mcu_w: usize,
    mcu_h: usize,
    max_h: usize,
    max_v: usize,
    comps: &[Component],
    planes: &[Vec<u8>],
) {
    let y_end = mcu_h.min(height.saturating_sub(mr * mcu_h));
    let x_end = mcu_w.min(width.saturating_sub(mc * mcu_w));
    let base_y = mr * mcu_h;
    let base_x = mc * mcu_w;

    if comps.len() >= 3 {
        let (h0, v0) = (comps[0].h_samp, comps[0].v_samp);
        let (h1, v1) = (comps[1].h_samp, comps[1].v_samp);
        let (h2, v2) = (comps[2].h_samp, comps[2].v_samp);
        let p0 = &planes[0];
        let p1 = &planes[1];
        let p2 = &planes[2];
        if max_h == 2
            && max_v == 2
            && h0 == 2
            && v0 == 2
            && h1 == 1
            && v1 == 1
            && h2 == 1
            && v2 == 1
            && p0.len() >= 256
            && p1.len() >= 64
            && p2.len() >= 64
        {
            // 4:2:0 fast path (~95% of Spotify album JPEGs): zero integer divisions per pixel.
            for py in 0..y_end {
                let row_off = ((base_y + py) * width + base_x) * 4;
                let y_row = py * 16;
                let c_row = (py >> 1) * 8;
                for px in 0..x_end {
                    let ci = c_row + (px >> 1);
                    let (r, g, b) = ycbcr_to_rgb(p0[y_row + px], p1[ci], p2[ci]);
                    let di = row_off + px * 4;
                    rgba[di] = r;
                    rgba[di + 1] = g;
                    rgba[di + 2] = b;
                    rgba[di + 3] = 255;
                }
            }
        } else if max_h == 1
            && max_v == 1
            && h0 == 1
            && v0 == 1
            && h1 == 1
            && v1 == 1
            && h2 == 1
            && v2 == 1
            && p0.len() >= 64
            && p1.len() >= 64
            && p2.len() >= 64
        {
            // 4:4:4 fast path: direct indexing, zero integer divisions per pixel.
            for py in 0..y_end {
                let row_off = ((base_y + py) * width + base_x) * 4;
                let p_row = py * 8;
                for px in 0..x_end {
                    let idx = p_row + px;
                    let (r, g, b) = ycbcr_to_rgb(p0[idx], p1[idx], p2[idx]);
                    let di = row_off + px * 4;
                    rgba[di] = r;
                    rgba[di + 1] = g;
                    rgba[di + 2] = b;
                    rgba[di + 3] = 255;
                }
            }
        } else {
            for py in 0..y_end {
                let row_off = ((base_y + py) * width + base_x) * 4;
                for px in 0..x_end {
                    let yv = sample_plane(p0, h0, v0, px, py, max_h, max_v);
                    let cb = sample_plane(p1, h1, v1, px, py, max_h, max_v);
                    let cr = sample_plane(p2, h2, v2, px, py, max_h, max_v);
                    let (r, g, b) = ycbcr_to_rgb(yv, cb, cr);
                    let di = row_off + px * 4;
                    rgba[di] = r;
                    rgba[di + 1] = g;
                    rgba[di + 2] = b;
                    rgba[di + 3] = 255;
                }
            }
        }
    } else {
        let (h0, v0) = (comps[0].h_samp, comps[0].v_samp);
        let p0 = &planes[0];
        for py in 0..y_end {
            let row_off = ((base_y + py) * width + base_x) * 4;
            for px in 0..x_end {
                let g = sample_plane(p0, h0, v0, px, py, max_h, max_v);
                let di = row_off + px * 4;
                rgba[di] = g;
                rgba[di + 1] = g;
                rgba[di + 2] = g;
                rgba[di + 3] = 255;
            }
        }
    }
}

pub fn decode_jpeg_rgba(data: &[u8]) -> Option<RgbaImage> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut qtables = [[1u16; 64]; 4];
    let mut dc_huff = [
        HuffTable::default(),
        HuffTable::default(),
        HuffTable::default(),
        HuffTable::default(),
    ];
    let mut ac_huff = [
        HuffTable::default(),
        HuffTable::default(),
        HuffTable::default(),
        HuffTable::default(),
    ];
    let mut width = 0usize;
    let mut height = 0usize;
    let mut comps: Vec<Component> = Vec::new();
    let mut restart_interval = 0usize;
    let mut is_progressive = false;

    // Progressive DCT coefficients stored as `i16` (8-bit JPEG coeffs fit in [-2048, 2047]),
    // halving peak RAM vs `i32` on webOS 3.5.
    let mut prog_coeffs: Vec<Vec<[i16; 64]>> = Vec::new();
    let mut prog_blocks_w: Vec<usize> = Vec::new();
    let mut prog_blocks_h: Vec<usize> = Vec::new();
    let mut max_h = 1usize;
    let mut max_v = 1usize;
    let mut mcu_cols = 0usize;
    let mut mcu_rows = 0usize;
    let mut had_scan = false;

    let mut pos = 2usize;
    while pos + 2 <= data.len() {
        while pos < data.len() && data[pos] != 0xFF {
            pos += 1;
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            break;
        }
        let marker = data[pos];
        pos += 1;
        if marker == 0xD9 {
            break;
        }
        if marker == 0x00 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if pos + 2 > data.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > data.len() {
            break;
        }
        let seg = &data[pos + 2..pos + seg_len];
        pos += seg_len;

        match marker {
            0xDB => {
                let mut p = 0;
                while p < seg.len() {
                    let pq_tq = seg[p];
                    p += 1;
                    let prec = pq_tq >> 4;
                    let tid = (pq_tq & 0x0F) as usize;
                    if tid >= 4 {
                        break;
                    }
                    if prec == 0 {
                        if p + 64 > seg.len() {
                            break;
                        }
                        for i in 0..64 {
                            qtables[tid][ZIGZAG[i]] = seg[p + i] as u16;
                        }
                        p += 64;
                    } else {
                        if p + 128 > seg.len() {
                            break;
                        }
                        for i in 0..64 {
                            qtables[tid][ZIGZAG[i]] =
                                u16::from_be_bytes([seg[p + i * 2], seg[p + i * 2 + 1]]);
                        }
                        p += 128;
                    }
                }
            }
            0xC4 => {
                let mut p = 0;
                while p + 17 <= seg.len() {
                    let tc_th = seg[p];
                    p += 1;
                    let tc = tc_th >> 4;
                    let th = (tc_th & 0x0F) as usize;
                    let mut bits = [0u8; 16];
                    bits.copy_from_slice(&seg[p..p + 16]);
                    p += 16;
                    let total: usize = bits.iter().map(|&b| b as usize).sum();
                    if p + total > seg.len() {
                        break;
                    }
                    if th < 4 {
                        let ok = if tc == 0 {
                            dc_huff[th].build(&bits, &seg[p..p + total])
                        } else {
                            ac_huff[th].build(&bits, &seg[p..p + total])
                        };
                        if !ok {
                            return None;
                        }
                    }
                    p += total;
                }
            }
            0xDD => {
                if seg.len() >= 2 {
                    restart_interval = u16::from_be_bytes([seg[0], seg[1]]) as usize;
                }
            }
            0xC0 | 0xC1 | 0xC2 => {
                if seg.len() < 6 {
                    return None;
                }
                is_progressive = marker == 0xC2;
                height = u16::from_be_bytes([seg[1], seg[2]]) as usize;
                width = u16::from_be_bytes([seg[3], seg[4]]) as usize;
                let ncomp = seg[5] as usize;
                if width == 0
                    || height == 0
                    || width > MAX_JPEG_DIM
                    || height > MAX_JPEG_DIM
                    || ncomp == 0
                    || ncomp > 4
                    || seg.len() < 6 + ncomp * 3
                {
                    return None;
                }
                comps.clear();
                for i in 0..ncomp {
                    let o = 6 + i * 3;
                    comps.push(Component {
                        id: seg[o],
                        h_samp: ((seg[o + 1] >> 4) as usize).clamp(1, 4),
                        v_samp: ((seg[o + 1] & 0x0F) as usize).clamp(1, 4),
                        q_id: (seg[o + 2] as usize).min(3),
                        ..Component::default()
                    });
                }
                max_h = comps.iter().map(|c| c.h_samp).max().unwrap_or(1);
                max_v = comps.iter().map(|c| c.v_samp).max().unwrap_or(1);
                let mcu_w = max_h * 8;
                let mcu_h = max_v * 8;
                mcu_cols = (width + mcu_w - 1) / mcu_w;
                mcu_rows = (height + mcu_h - 1) / mcu_h;
                if is_progressive {
                    prog_coeffs.clear();
                    prog_blocks_w.clear();
                    prog_blocks_h.clear();
                    let mut total_bytes = 0usize;
                    for c in &comps {
                        let bw = mcu_cols.checked_mul(c.h_samp)?;
                        let bh = mcu_rows.checked_mul(c.v_samp)?;
                        let nblocks = bw.checked_mul(bh)?;
                        let comp_bytes = nblocks.checked_mul(std::mem::size_of::<[i16; 64]>())?;
                        total_bytes = total_bytes.checked_add(comp_bytes)?;
                        if total_bytes > MAX_PROG_COEFF_BYTES {
                            return None;
                        }
                        prog_blocks_w.push(bw);
                        prog_blocks_h.push(bh);
                        prog_coeffs.push(vec![[0i16; 64]; nblocks]);
                    }
                }
            }
            0xDA => {
                if width == 0 || height == 0 || comps.is_empty() || seg.is_empty() {
                    return None;
                }
                let ns = seg[0] as usize;
                if seg.len() < 1 + ns * 2 + 3 {
                    return None;
                }
                let mut scan_comps: Vec<usize> = Vec::with_capacity(ns);
                for i in 0..ns {
                    let cid = seg[1 + i * 2];
                    let td_ta = seg[2 + i * 2];
                    if let Some((ci, c)) = comps.iter_mut().enumerate().find(|(_, c)| c.id == cid) {
                        c.dc_id = ((td_ta >> 4) as usize).min(3);
                        c.ac_id = ((td_ta & 0x0F) as usize).min(3);
                        scan_comps.push(ci);
                    }
                }
                if scan_comps.is_empty() {
                    return None;
                }
                let ss = seg[1 + ns * 2] as usize;
                let se = seg[2 + ns * 2] as usize;
                let ah_al = seg[3 + ns * 2];
                let ah = ah_al >> 4;
                let al = ah_al & 0x0F;
                had_scan = true;

                let mut br = BitReader::new(data, pos);

                if !is_progressive {
                    let mcu_w = max_h * 8;
                    let mcu_h = max_v * 8;
                    let rgba_len = width.checked_mul(height)?.checked_mul(4)?;
                    let mut rgba = vec![0u8; rgba_len];
                    let mut mcu_count = 0usize;

                    // Allocate MCU component planes ONCE and reuse across all MCUs
                    // (eliminates thousands of per-MCU heap allocations).
                    let mut planes: Vec<Vec<u8>> = comps
                        .iter()
                        .map(|c| vec![128u8; c.h_samp * 8 * c.v_samp * 8])
                        .collect();

                    for mr in 0..mcu_rows {
                        for mc in 0..mcu_cols {
                            if restart_interval > 0
                                && mcu_count > 0
                                && mcu_count % restart_interval == 0
                            {
                                br.consume_restart_marker();
                                for &ci in &scan_comps {
                                    comps[ci].dc_pred = 0;
                                }
                            }
                            mcu_count += 1;

                            for &ci in &scan_comps {
                                let h_samp = comps[ci].h_samp;
                                let v_samp = comps[ci].v_samp;
                                let dc_id = comps[ci].dc_id;
                                let ac_id = comps[ci].ac_id;
                                let q_id = comps[ci].q_id;
                                let pw = h_samp * 8;
                                let plane = &mut planes[ci];
                                for bv in 0..v_samp {
                                    for bh in 0..h_samp {
                                        let mut block = [0i32; 64];
                                        let s = match dc_huff[dc_id].decode(&mut br) {
                                            Some(v) => v,
                                            None => {
                                                return Some(RgbaImage {
                                                    width: width as u32,
                                                    height: height as u32,
                                                    data: rgba,
                                                });
                                            }
                                        };
                                        if s > 15 {
                                            return None;
                                        }
                                        let diff = if s > 0 {
                                            let bits = br.read_bits(s).unwrap_or(0);
                                            extend(bits, s)
                                        } else {
                                            0
                                        };
                                        comps[ci].dc_pred = comps[ci].dc_pred.wrapping_add(diff);
                                        block[0] =
                                            comps[ci].dc_pred.wrapping_mul(qtables[q_id][0] as i32);

                                        let mut k = 1usize;
                                        while k < 64 {
                                            let rs = match ac_huff[ac_id].decode(&mut br) {
                                                Some(v) => v,
                                                None => break,
                                            };
                                            if rs == 0 {
                                                break;
                                            }
                                            let run = (rs >> 4) as usize;
                                            let size = rs & 0x0F;
                                            if size == 0 {
                                                if run == 15 {
                                                    k += 16;
                                                    continue;
                                                }
                                                break;
                                            }
                                            k += run;
                                            if k >= 64 {
                                                break;
                                            }
                                            let bits = br.read_bits(size).unwrap_or(0);
                                            let val = extend(bits, size);
                                            let zz = ZIGZAG[k];
                                            block[zz] = val.wrapping_mul(qtables[q_id][zz] as i32);
                                            k += 1;
                                        }
                                        let mut px8 = [0u8; 64];
                                        idct_8x8(&block, &mut px8);
                                        for y in 0..8 {
                                            let dst_off = (bv * 8 + y) * pw + bh * 8;
                                            plane[dst_off..dst_off + 8]
                                                .copy_from_slice(&px8[y * 8..y * 8 + 8]);
                                        }
                                    }
                                }
                            }

                            write_mcu_rgba(
                                &mut rgba, width, height, mr, mc, mcu_w, mcu_h, max_h, max_v,
                                &comps, &planes,
                            );
                        }
                    }
                    return Some(RgbaImage {
                        width: width as u32,
                        height: height as u32,
                        data: rgba,
                    });
                } else {
                    for c in &mut comps {
                        c.dc_pred = 0;
                    }
                    let mut eobrun = 0usize;
                    let mut mcu_count = 0usize;

                    if ss == 0 && se == 0 {
                        if scan_comps.len() == 1 {
                            let ci = scan_comps[0];
                            let bw = prog_blocks_w[ci];
                            let bh = prog_blocks_h[ci];
                            let act_w = (width * comps[ci].h_samp + max_h * 8 - 1) / (max_h * 8);
                            let act_h = (height * comps[ci].v_samp + max_v * 8 - 1) / (max_v * 8);
                            let dc_id = comps[ci].dc_id;
                            for by in 0..act_h.min(bh) {
                                for bx in 0..act_w.min(bw) {
                                    if restart_interval > 0
                                        && mcu_count > 0
                                        && mcu_count % restart_interval == 0
                                    {
                                        br.consume_restart_marker();
                                        comps[ci].dc_pred = 0;
                                    }
                                    mcu_count += 1;
                                    let blk = &mut prog_coeffs[ci][by * bw + bx];
                                    if ah == 0 {
                                        if let Some(s) = dc_huff[dc_id].decode(&mut br) {
                                            if s > 15 {
                                                return None;
                                            }
                                            let diff = if s > 0 {
                                                extend(br.read_bits(s).unwrap_or(0), s)
                                            } else {
                                                0
                                            };
                                            comps[ci].dc_pred =
                                                comps[ci].dc_pred.wrapping_add(diff);
                                            blk[0] = comps[ci]
                                                .dc_pred
                                                .wrapping_shl(al as u32)
                                                .clamp(i16::MIN as i32, i16::MAX as i32)
                                                as i16;
                                        }
                                    } else if let Some(bit) = br.read_bit() {
                                        blk[0] |= ((bit as i32) << al) as i16;
                                    }
                                }
                            }
                        } else {
                            for mr in 0..mcu_rows {
                                for mc in 0..mcu_cols {
                                    if restart_interval > 0
                                        && mcu_count > 0
                                        && mcu_count % restart_interval == 0
                                    {
                                        br.consume_restart_marker();
                                        for &ci in &scan_comps {
                                            comps[ci].dc_pred = 0;
                                        }
                                    }
                                    mcu_count += 1;
                                    for &ci in &scan_comps {
                                        let h_s = comps[ci].h_samp;
                                        let v_s = comps[ci].v_samp;
                                        let dc_id = comps[ci].dc_id;
                                        let bw = prog_blocks_w[ci];
                                        for bv in 0..v_s {
                                            for bh_i in 0..h_s {
                                                let by = mr * v_s + bv;
                                                let bx = mc * h_s + bh_i;
                                                let blk = &mut prog_coeffs[ci][by * bw + bx];
                                                if ah == 0 {
                                                    if let Some(s) = dc_huff[dc_id].decode(&mut br)
                                                    {
                                                        if s > 15 {
                                                            return None;
                                                        }
                                                        let diff = if s > 0 {
                                                            extend(br.read_bits(s).unwrap_or(0), s)
                                                        } else {
                                                            0
                                                        };
                                                        comps[ci].dc_pred =
                                                            comps[ci].dc_pred.wrapping_add(diff);
                                                        blk[0] = comps[ci]
                                                            .dc_pred
                                                            .wrapping_shl(al as u32)
                                                            .clamp(i16::MIN as i32, i16::MAX as i32)
                                                            as i16;
                                                    }
                                                } else if let Some(bit) = br.read_bit() {
                                                    blk[0] |= ((bit as i32) << al) as i16;
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else if scan_comps.len() == 1 {
                        let ci = scan_comps[0];
                        let bw = prog_blocks_w[ci];
                        let bh = prog_blocks_h[ci];
                        let act_w = (width * comps[ci].h_samp + max_h * 8 - 1) / (max_h * 8);
                        let act_h = (height * comps[ci].v_samp + max_v * 8 - 1) / (max_v * 8);
                        let ac_id = comps[ci].ac_id;
                        let se_clamped = se.min(63);

                        for by in 0..act_h.min(bh) {
                            for bx in 0..act_w.min(bw) {
                                if restart_interval > 0
                                    && mcu_count > 0
                                    && mcu_count % restart_interval == 0
                                {
                                    br.consume_restart_marker();
                                    eobrun = 0;
                                }
                                mcu_count += 1;
                                let blk = &mut prog_coeffs[ci][by * bw + bx];
                                if ah == 0 {
                                    if eobrun > 0 {
                                        eobrun -= 1;
                                        continue;
                                    }
                                    let mut k = ss.max(1);
                                    while k <= se_clamped {
                                        let rs = match ac_huff[ac_id].decode(&mut br) {
                                            Some(v) => v,
                                            None => break,
                                        };
                                        let r = (rs >> 4) as usize;
                                        let s = rs & 0x0F;
                                        if s == 0 {
                                            if r == 15 {
                                                k += 16;
                                            } else {
                                                eobrun = (1usize << r)
                                                    + br.read_bits(r as u8).unwrap_or(0) as usize
                                                    - 1;
                                                break;
                                            }
                                        } else {
                                            k += r;
                                            if k > se_clamped {
                                                break;
                                            }
                                            let v = extend(br.read_bits(s).unwrap_or(0), s);
                                            blk[ZIGZAG[k]] = (v << al)
                                                .clamp(i16::MIN as i32, i16::MAX as i32)
                                                as i16;
                                            k += 1;
                                        }
                                    }
                                } else {
                                    let p1 = 1i16.wrapping_shl(al as u32);
                                    let m1 = (-1i16).wrapping_shl(al as u32);
                                    let mut k = ss.max(1);
                                    if eobrun == 0 {
                                        while k <= se_clamped {
                                            let rs = match ac_huff[ac_id].decode(&mut br) {
                                                Some(v) => v,
                                                None => break,
                                            };
                                            let mut r = (rs >> 4) as usize;
                                            let s = rs & 0x0F;
                                            let new_val = if s != 0 {
                                                if br.read_bit().unwrap_or(0) != 0 {
                                                    p1
                                                } else {
                                                    m1
                                                }
                                            } else if r != 15 {
                                                eobrun = (1usize << r)
                                                    + br.read_bits(r as u8).unwrap_or(0) as usize;
                                                break;
                                            } else {
                                                0
                                            };
                                            while k <= se_clamped {
                                                let zz = ZIGZAG[k];
                                                if blk[zz] != 0 {
                                                    if br.read_bit().unwrap_or(0) != 0
                                                        && (blk[zz] & p1) == 0
                                                    {
                                                        if blk[zz] >= 0 {
                                                            blk[zz] = blk[zz].saturating_add(p1);
                                                        } else {
                                                            blk[zz] = blk[zz].saturating_add(m1);
                                                        }
                                                    }
                                                } else if r == 0 {
                                                    if s != 0 {
                                                        blk[zz] = new_val;
                                                    }
                                                    k += 1;
                                                    break;
                                                } else {
                                                    r -= 1;
                                                }
                                                k += 1;
                                            }
                                        }
                                    }
                                    if eobrun > 0 {
                                        while k <= se_clamped {
                                            let zz = ZIGZAG[k];
                                            if blk[zz] != 0
                                                && br.read_bit().unwrap_or(0) != 0
                                                && (blk[zz] & p1) == 0
                                            {
                                                if blk[zz] >= 0 {
                                                    blk[zz] = blk[zz].saturating_add(p1);
                                                } else {
                                                    blk[zz] = blk[zz].saturating_add(m1);
                                                }
                                            }
                                            k += 1;
                                        }
                                        eobrun -= 1;
                                    }
                                }
                            }
                        }
                    }
                    pos = br.finish_scan_pos();
                }
            }
            _ => {}
        }
    }

    if is_progressive && had_scan && width > 0 && height > 0 && !comps.is_empty() {
        let mcu_w = max_h * 8;
        let mcu_h = max_v * 8;
        let rgba_len = width.checked_mul(height)?.checked_mul(4)?;
        let mut rgba = vec![0u8; rgba_len];

        // Allocate MCU component planes ONCE and reuse across all MCUs
        let mut planes: Vec<Vec<u8>> = comps
            .iter()
            .map(|c| vec![128u8; c.h_samp * 8 * c.v_samp * 8])
            .collect();

        for mr in 0..mcu_rows {
            for mc in 0..mcu_cols {
                for (ci, c) in comps.iter().enumerate() {
                    let pw = c.h_samp * 8;
                    let bw = prog_blocks_w[ci];
                    let plane = &mut planes[ci];
                    for bv in 0..c.v_samp {
                        for bh_i in 0..c.h_samp {
                            let by = mr * c.v_samp + bv;
                            let bx = mc * c.h_samp + bh_i;
                            let raw = &prog_coeffs[ci][by * bw + bx];
                            let mut deq = [0i32; 64];
                            for i in 0..64 {
                                deq[i] = (raw[i] as i32).wrapping_mul(qtables[c.q_id][i] as i32);
                            }
                            let mut px8 = [0u8; 64];
                            idct_8x8(&deq, &mut px8);
                            for y in 0..8 {
                                let dst_off = (bv * 8 + y) * pw + bh_i * 8;
                                plane[dst_off..dst_off + 8]
                                    .copy_from_slice(&px8[y * 8..y * 8 + 8]);
                            }
                        }
                    }
                }
                write_mcu_rgba(
                    &mut rgba, width, height, mr, mc, mcu_w, mcu_h, max_h, max_v, &comps, &planes,
                );
            }
        }
        return Some(RgbaImage {
            width: width as u32,
            height: height as u32,
            data: rgba,
        });
    }
    None
}

/// Pure-Rust PNG decoder using system `libz.so.1` (`uncompress`) — handles 8-bit RGB, RGBA, Gray, GrayA, Indexed PLTE.
/// Uses a 2-row rolling unfilter buffer (eliminating full-image `recon` allocation) and hoisted filter/color loops.
pub fn decode_png_rgba(data: &[u8]) -> Option<RgbaImage> {
    if data.len() < 33 || &data[0..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut width = 0usize;
    let mut height = 0usize;
    let mut color_type = 0u8;
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut first_idat: Option<&[u8]> = None;
    let mut idat_owned: Vec<u8> = Vec::new();

    let mut pos = 8usize;
    while pos.checked_add(12).map_or(false, |hdr_end| hdr_end <= data.len()) {
        let len =
            u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let kind = &data[pos + 4..pos + 8];
        let body_start = pos + 8;
        let body_end = match body_start.checked_add(len) {
            Some(v) => v,
            None => return None,
        };
        let next_pos = match body_end.checked_add(4) {
            Some(v) if v <= data.len() => v,
            _ => break,
        };
        let body = &data[body_start..body_end];
        match kind {
            b"IHDR" if body.len() >= 13 => {
                width = u32::from_be_bytes([body[0], body[1], body[2], body[3]]) as usize;
                height = u32::from_be_bytes([body[4], body[5], body[6], body[7]]) as usize;
                let bit_depth = body[8];
                color_type = body[9];
                if body[12] != 0
                    || bit_depth != 8
                    || width == 0
                    || height == 0
                    || width > MAX_IMAGE_DIM
                    || height > MAX_IMAGE_DIM
                {
                    return None;
                }
            }
            b"PLTE" => {
                palette.reserve(body.len() / 3);
                for c in body.chunks_exact(3) {
                    palette.push([c[0], c[1], c[2]]);
                }
            }
            b"tRNS" => trns.extend_from_slice(body),
            b"IDAT" => {
                if idat_owned.is_empty() {
                    if let Some(prev) = first_idat {
                        let combined = prev.len().checked_add(body.len())?;
                        if combined > MAX_PNG_IDAT_BYTES {
                            return None;
                        }
                        idat_owned.reserve(combined);
                        idat_owned.extend_from_slice(prev);
                        idat_owned.extend_from_slice(body);
                    } else {
                        if body.len() > MAX_PNG_IDAT_BYTES {
                            return None;
                        }
                        first_idat = Some(body);
                    }
                } else {
                    if idat_owned
                        .len()
                        .checked_add(body.len())
                        .map_or(true, |n| n > MAX_PNG_IDAT_BYTES)
                    {
                        return None;
                    }
                    idat_owned.extend_from_slice(body);
                }
            }
            b"IEND" => break,
            _ => {}
        }
        pos = next_pos;
    }
    let idat_slice: &[u8] = if !idat_owned.is_empty() {
        &idat_owned
    } else if let Some(s) = first_idat {
        s
    } else {
        return None;
    };
    if width == 0 || height == 0 || idat_slice.is_empty() {
        return None;
    }
    let bpp: usize = match color_type {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    let stride = width.checked_mul(bpp)?;
    let row_bytes = stride.checked_add(1)?;
    let expected = height.checked_mul(row_bytes)?;
    let rgba_len = width.checked_mul(height)?.checked_mul(4)?;
    let raw = zlib_decompress(idat_slice, expected)?;
    // Free multi-IDAT staging buffer before allocating the full-frame RGBA output.
    drop(idat_owned);
    if raw.len() < expected {
        return None;
    }

    // Two-row rolling buffer eliminates the full-frame `recon` buffer (~33% less peak RAM)
    let mut prev_row = vec![0u8; stride];
    let mut curr_row = vec![0u8; stride];
    let mut rgba = vec![0u8; rgba_len];

    for y in 0..height {
        let ftype = raw[y * row_bytes];
        let src = &raw[y * row_bytes + 1..y * row_bytes + 1 + stride];

        match ftype {
            0 => curr_row.copy_from_slice(src),
            1 => {
                for x in 0..bpp.min(stride) {
                    curr_row[x] = src[x];
                }
                for x in bpp..stride {
                    curr_row[x] = src[x].wrapping_add(curr_row[x - bpp]);
                }
            }
            2 => {
                for x in 0..stride {
                    curr_row[x] = src[x].wrapping_add(prev_row[x]);
                }
            }
            3 => {
                for x in 0..bpp.min(stride) {
                    curr_row[x] = src[x].wrapping_add(prev_row[x] >> 1);
                }
                for x in bpp..stride {
                    let avg = ((curr_row[x - bpp] as u16 + prev_row[x] as u16) >> 1) as u8;
                    curr_row[x] = src[x].wrapping_add(avg);
                }
            }
            4 => {
                for x in 0..bpp.min(stride) {
                    curr_row[x] = src[x].wrapping_add(paeth(0, prev_row[x], 0));
                }
                for x in bpp..stride {
                    let p = paeth(curr_row[x - bpp], prev_row[x], prev_row[x - bpp]);
                    curr_row[x] = src[x].wrapping_add(p);
                }
            }
            _ => curr_row.copy_from_slice(src),
        }

        let dst_row = &mut rgba[y * width * 4..(y + 1) * width * 4];
        match color_type {
            0 => {
                for x in 0..width {
                    let g = curr_row[x];
                    let di = x * 4;
                    dst_row[di] = g;
                    dst_row[di + 1] = g;
                    dst_row[di + 2] = g;
                    dst_row[di + 3] = 255;
                }
            }
            2 => {
                for x in 0..width {
                    let si = x * 3;
                    let di = x * 4;
                    dst_row[di] = curr_row[si];
                    dst_row[di + 1] = curr_row[si + 1];
                    dst_row[di + 2] = curr_row[si + 2];
                    dst_row[di + 3] = 255;
                }
            }
            3 => {
                for x in 0..width {
                    let idx = curr_row[x] as usize;
                    let rgb = palette.get(idx).copied().unwrap_or([0, 0, 0]);
                    let alpha = trns.get(idx).copied().unwrap_or(255);
                    let di = x * 4;
                    dst_row[di] = rgb[0];
                    dst_row[di + 1] = rgb[1];
                    dst_row[di + 2] = rgb[2];
                    dst_row[di + 3] = alpha;
                }
            }
            4 => {
                for x in 0..width {
                    let si = x * 2;
                    let g = curr_row[si];
                    let di = x * 4;
                    dst_row[di] = g;
                    dst_row[di + 1] = g;
                    dst_row[di + 2] = g;
                    dst_row[di + 3] = curr_row[si + 1];
                }
            }
            6 => {
                dst_row.copy_from_slice(&curr_row);
            }
            _ => {}
        }

        std::mem::swap(&mut prev_row, &mut curr_row);
    }
    drop(raw);
    drop(prev_row);
    drop(curr_row);

    Some(RgbaImage {
        width: width as u32,
        height: height as u32,
        data: rgba,
    })
}

#[inline(always)]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (a, b, c) = (a as i32, b as i32, c as i32);
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

#[cfg(unix)]
type ZlibUncompressFn = unsafe extern "C" fn(*mut u8, *mut c_ulong, *const u8, c_ulong) -> c_int;

#[cfg(unix)]
struct ZlibLib {
    _handle: usize,
    uncompress: ZlibUncompressFn,
}

#[cfg(unix)]
static ZLIB_LIB: OnceLock<Option<ZlibLib>> = OnceLock::new();

#[cfg(unix)]
fn cached_zlib_uncompress() -> Option<ZlibUncompressFn> {
    ZLIB_LIB
        .get_or_init(|| unsafe {
            for name in ["libz.so.1", "libz.so"] {
                if let Ok(cs) = CString::new(name) {
                    let h = dlopen(cs.as_ptr(), 1);
                    if !h.is_null() {
                        if let Ok(sym) = CString::new("uncompress") {
                            let p = dlsym(h, sym.as_ptr());
                            if !p.is_null() {
                                return Some(ZlibLib {
                                    _handle: h as usize,
                                    uncompress: std::mem::transmute::<*mut c_void, ZlibUncompressFn>(
                                        p,
                                    ),
                                });
                            }
                        }
                    }
                }
            }
            None
        })
        .as_ref()
        .map(|lib| lib.uncompress)
}

#[cfg(unix)]
fn zlib_decompress(input: &[u8], expected_len: usize) -> Option<Vec<u8>> {
    let uncompress_fn = cached_zlib_uncompress()?;
    let alloc_len = expected_len.checked_add(64)?;
    let mut out = vec![0u8; alloc_len];
    let mut dest_len = out.len() as c_ulong;
    let rc = unsafe {
        uncompress_fn(
            out.as_mut_ptr(),
            &mut dest_len,
            input.as_ptr(),
            input.len() as c_ulong,
        )
    };
    if rc == 0 {
        out.truncate(dest_len as usize);
        Some(out)
    } else {
        None
    }
}

#[cfg(not(unix))]
fn zlib_decompress(_input: &[u8], _expected_len: usize) -> Option<Vec<u8>> {
    None
}

#[cfg(unix)]
type WebPGetInfoFn = unsafe extern "C" fn(*const u8, usize, *mut c_int, *mut c_int) -> c_int;
#[cfg(unix)]
type WebPDecodeRgbaFn = unsafe extern "C" fn(*const u8, usize, *mut c_int, *mut c_int) -> *mut u8;
#[cfg(unix)]
type WebPFreeFn = unsafe extern "C" fn(*mut c_void);

#[cfg(unix)]
struct WebPLib {
    _handle: usize,
    get_info: Option<WebPGetInfoFn>,
    decode_rgba: WebPDecodeRgbaFn,
    free: WebPFreeFn,
}

#[cfg(unix)]
static WEBP_LIB: OnceLock<Option<WebPLib>> = OnceLock::new();

#[cfg(unix)]
fn cached_webp_lib() -> Option<&'static WebPLib> {
    WEBP_LIB
        .get_or_init(|| unsafe {
            for name in ["libwebp.so.7", "libwebp.so.6", "libwebp.so"] {
                if let Ok(cs) = CString::new(name) {
                    let h = dlopen(cs.as_ptr(), 1);
                    if !h.is_null() {
                        let dec_sym = CString::new("WebPDecodeRGBA").ok();
                        let free_sym = CString::new("WebPFree").ok();
                        let info_sym = CString::new("WebPGetInfo").ok();
                        if let (Some(ds), Some(fs)) = (dec_sym, free_sym) {
                            let dec_p = dlsym(h, ds.as_ptr());
                            let free_p = dlsym(h, fs.as_ptr());
                            if !dec_p.is_null() && !free_p.is_null() {
                                let info_fn = info_sym.and_then(|is| {
                                    let ip = dlsym(h, is.as_ptr());
                                    if ip.is_null() {
                                        None
                                    } else {
                                        Some(std::mem::transmute::<*mut c_void, WebPGetInfoFn>(ip))
                                    }
                                });
                                return Some(WebPLib {
                                    _handle: h as usize,
                                    get_info: info_fn,
                                    decode_rgba: std::mem::transmute::<*mut c_void, WebPDecodeRgbaFn>(
                                        dec_p,
                                    ),
                                    free: std::mem::transmute::<*mut c_void, WebPFreeFn>(free_p),
                                });
                            }
                        }
                    }
                }
            }
            None
        })
        .as_ref()
}

/// Optional native WebP decoder via cached `libwebp.so.7` / `libwebp.so.6` (`WebPDecodeRGBA`).
#[cfg(unix)]
pub fn decode_webp_rgba(data: &[u8]) -> Option<RgbaImage> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return None;
    }
    let lib = cached_webp_lib()?;
    unsafe {
        if let Some(get_info) = lib.get_info {
            let mut iw: c_int = 0;
            let mut ih: c_int = 0;
            if get_info(data.as_ptr(), data.len(), &mut iw, &mut ih) == 0
                || iw <= 0
                || ih <= 0
                || (iw as usize) > MAX_IMAGE_DIM
                || (ih as usize) > MAX_IMAGE_DIM
            {
                return None;
            }
        }
        let mut w: c_int = 0;
        let mut hh: c_int = 0;
        let ptr = (lib.decode_rgba)(data.as_ptr(), data.len(), &mut w, &mut hh);
        if ptr.is_null() {
            return None;
        }
        if w <= 0 || hh <= 0 || (w as usize) > MAX_IMAGE_DIM || (hh as usize) > MAX_IMAGE_DIM {
            (lib.free)(ptr as *mut c_void);
            return None;
        }
        let len = match (w as usize)
            .checked_mul(hh as usize)
            .and_then(|px| px.checked_mul(4))
        {
            Some(n) => n,
            None => {
                (lib.free)(ptr as *mut c_void);
                return None;
            }
        };
        let out = std::slice::from_raw_parts(ptr, len).to_vec();
        (lib.free)(ptr as *mut c_void);
        Some(RgbaImage {
            width: w as u32,
            height: hh as u32,
            data: out,
        })
    }
}

#[cfg(not(unix))]
pub fn decode_webp_rgba(_data: &[u8]) -> Option<RgbaImage> {
    None
}

#[inline(always)]
fn sample_plane(
    plane: &[u8],
    h_samp: usize,
    v_samp: usize,
    px: usize,
    py: usize,
    max_h: usize,
    max_v: usize,
) -> u8 {
    let sx = if h_samp == max_h {
        px
    } else {
        (px * h_samp) / max_h
    };
    let sy = if v_samp == max_v {
        py
    } else {
        (py * v_samp) / max_v
    };
    let pw = h_samp * 8;
    plane[(sy * pw + sx).min(plane.len() - 1)]
}

/// Pure-integer fixed-point bilinear RGBA resizer (zero `f32` ops in pixel loop for ARMv7 soft-float).
fn bilinear_resize_rgba_int(src: &[u8], w: u32, h: u32, nw: u32, nh: u32) -> Vec<u8> {
    let mut out = vec![0u8; (nw as usize) * (nh as usize) * 4];
    let max_x = (w - 1) as u64;
    let max_y = (h - 1) as u64;
    let x_step: u64 = ((w as u64) << 16) / (nw as u64);
    let y_step: u64 = ((h as u64) << 16) / (nh as u64);
    let max_x_fp = max_x << 16;
    let max_y_fp = max_y << 16;

    // Precompute X source coordinates & 8-bit blend weights once (saves nw * nh divides/shifts).
    let mut x_lut: Vec<(usize, usize, u32)> = Vec::with_capacity(nw as usize);
    for x in 0..nw {
        let sx_fp = (((x as u64) * 2 + 1) * x_step / 2)
            .saturating_sub(1 << 15)
            .min(max_x_fp);
        let x0 = (sx_fp >> 16) as usize;
        let x1 = (x0 + 1).min(max_x as usize);
        let fx = ((sx_fp >> 8) & 0xFF) as u32;
        x_lut.push((x0 * 4, x1 * 4, fx));
    }

    let row_stride = (w as usize) * 4;
    let dst_stride = (nw as usize) * 4;
    for y in 0..nh {
        let sy_fp = (((y as u64) * 2 + 1) * y_step / 2)
            .saturating_sub(1 << 15)
            .min(max_y_fp);
        let y0 = (sy_fp >> 16) as usize;
        let y1 = (y0 + 1).min(max_y as usize);
        let fy = ((sy_fp >> 8) & 0xFF) as u32;
        let inv_fy = 256 - fy;
        let row0 = &src[y0 * row_stride..(y0 + 1) * row_stride];
        let row1 = &src[y1 * row_stride..(y1 + 1) * row_stride];
        let dst_row = &mut out[(y as usize) * dst_stride..((y as usize) + 1) * dst_stride];

        for (x, &(x0_off, x1_off, fx)) in x_lut.iter().enumerate() {
            let inv_fx = 256 - fx;
            let d = x * 4;
            let p00 = &row0[x0_off..x0_off + 4];
            let p01 = &row0[x1_off..x1_off + 4];
            let p10 = &row1[x0_off..x0_off + 4];
            let p11 = &row1[x1_off..x1_off + 4];

            let t0 = p00[0] as u32 * inv_fx + p01[0] as u32 * fx;
            let b0 = p10[0] as u32 * inv_fx + p11[0] as u32 * fx;
            dst_row[d] = ((t0 * inv_fy + b0 * fy + 32_768) >> 16) as u8;

            let t1 = p00[1] as u32 * inv_fx + p01[1] as u32 * fx;
            let b1 = p10[1] as u32 * inv_fx + p11[1] as u32 * fx;
            dst_row[d + 1] = ((t1 * inv_fy + b1 * fy + 32_768) >> 16) as u8;

            let t2 = p00[2] as u32 * inv_fx + p01[2] as u32 * fx;
            let b2 = p10[2] as u32 * inv_fx + p11[2] as u32 * fx;
            dst_row[d + 2] = ((t2 * inv_fy + b2 * fy + 32_768) >> 16) as u8;

            let t3 = p00[3] as u32 * inv_fx + p01[3] as u32 * fx;
            let b3 = p10[3] as u32 * inv_fx + p11[3] as u32 * fx;
            dst_row[d + 3] = ((t3 * inv_fy + b3 * fy + 32_768) >> 16) as u8;
        }
    }
    out
}

/// Fast integer bilinear RGBA downsampler enforcing `max_dim` (e.g. 256×256) to bound cover-art RAM on webOS 3.5.
pub fn downsample_rgba(src: &[u8], w: u32, h: u32, max_dim: u32) -> (Vec<u8>, u32, u32) {
    let expected = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    if w == 0 || h == 0 || max_dim == 0 || src.len() < expected {
        return (src.to_vec(), w, h);
    }
    if w <= max_dim && h <= max_dim {
        return (src[..expected].to_vec(), w, h);
    }
    let (nw, nh) = if w >= h {
        let nh = (((h as u64) * (max_dim as u64) + (w as u64 / 2)) / (w as u64))
            .max(1)
            .min(max_dim as u64) as u32;
        (max_dim, nh)
    } else {
        let nw = (((w as u64) * (max_dim as u64) + (h as u64 / 2)) / (h as u64))
            .max(1)
            .min(max_dim as u64) as u32;
        (nw, max_dim)
    };
    let out = bilinear_resize_rgba_int(&src[..expected], w, h, nw, nh);
    (out, nw, nh)
}

/// Fast integer bilinear downscale on an `RgbaImage` bounded by `(max_w, max_h)`.
pub fn downscale_rgba(img: RgbaImage, max_w: u32, max_h: u32) -> RgbaImage {
    let expected = (img.width as usize)
        .saturating_mul(img.height as usize)
        .saturating_mul(4);
    if img.width == 0
        || img.height == 0
        || max_w == 0
        || max_h == 0
        || img.data.len() < expected
        || (img.width <= max_w && img.height <= max_h)
    {
        return img;
    }
    let w = img.width as u64;
    let h = img.height as u64;
    let mw = max_w as u64;
    let mh = max_h as u64;
    let (nw, nh) = if w * mh >= h * mw {
        let nh = ((h * mw + w / 2) / w).max(1).min(mh) as u32;
        (max_w, nh)
    } else {
        let nw = ((w * mh + h / 2) / h).max(1).min(mw) as u32;
        (nw, max_h)
    };
    let out = bilinear_resize_rgba_int(&img.data[..expected], img.width, img.height, nw, nh);
    RgbaImage {
        width: nw,
        height: nh,
        data: out,
    }
}

pub fn decode_image_rgba(data: &[u8], max_w: u32, max_h: u32) -> Option<RgbaImage> {
    let img = if data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8 {
        decode_jpeg_rgba(data)?
    } else if data.len() >= 8 && &data[0..8] == b"\x89PNG\r\n\x1a\n" {
        decode_png_rgba(data)?
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        decode_webp_rgba(data)?
    } else {
        return None;
    };
    Some(downscale_rgba(img, max_w, max_h))
}

#[derive(Clone, Copy, Default)]
struct HueBucket {
    weight: u64,
    r_sum: u64,
    g_sum: u64,
    b_sum: u64,
}

/// Extracts a 3-color artwork palette `(primary_vibrant, secondary_accent, deep_shadow)`
/// suitable for TV ambient gradients, hero headers, and focus highlights.
/// Uses stack-only 12-sector hue bucketing with stride sampling for < 0.2 ms runtime on ARMv7.
pub fn extract_artwork_palette(img: &RgbaImage) -> ([u8; 3], [u8; 3], [u8; 3]) {
    const FALLBACK_PRIMARY: [u8; 3] = [29, 185, 84];
    const FALLBACK_SECONDARY: [u8; 3] = [46, 119, 208];
    const FALLBACK_SHADOW: [u8; 3] = [18, 22, 26];

    let w = img.width as usize;
    let h = img.height as usize;
    let needed = match w.checked_mul(h).and_then(|px| px.checked_mul(4)) {
        Some(n) if n > 0 && img.data.len() >= n => n,
        _ => return (FALLBACK_PRIMARY, FALLBACK_SECONDARY, FALLBACK_SHADOW),
    };
    let pixels = &img.data[..needed];

    let step_x = (w / 32).max(1);
    let step_y = (h / 32).max(1);

    let mut buckets = [HueBucket::default(); 12];
    let mut avg_r: u64 = 0;
    let mut avg_g: u64 = 0;
    let mut avg_b: u64 = 0;
    let mut avg_cnt: u64 = 0;

    let mut y = 0usize;
    while y < h {
        let row = y * w * 4;
        let mut x = 0usize;
        while x < w {
            let idx = row + x * 4;
            let a = pixels[idx + 3];
            if a >= 128 {
                let r = pixels[idx];
                let g = pixels[idx + 1];
                let b = pixels[idx + 2];
                avg_r += r as u64;
                avg_g += g as u64;
                avg_b += b as u64;
                avg_cnt += 1;

                let max_c = r.max(g).max(b);
                let min_c = r.min(g).min(b);
                let chroma = max_c - min_c;
                if chroma >= 20 && max_c >= 28 && min_c <= 235 {
                    let c = chroma as i32;
                    let hue_deg: i32 = if max_c == r {
                        ((60 * (g as i32 - b as i32)) / c).rem_euclid(360)
                    } else if max_c == g {
                        (60 * (b as i32 - r as i32)) / c + 120
                    } else {
                        (60 * (r as i32 - g as i32)) / c + 240
                    };
                    let sector = ((hue_deg.rem_euclid(360)) / 30) as usize;
                    // Favor vivid mid-bright tones over dark mud or washed-out highlights.
                    let sat = (chroma as u32 * 255) / (max_c as u32).max(1);
                    let luma = (max_c as i32 + min_c as i32) / 2;
                    let mid_bonus = (255 - (luma - 128).abs() * 3 / 2).max(32) as u32;
                    let weight = ((sat * sat / 16).max(1) * mid_bonus / 64).max(1) as u64;
                    let bkt = &mut buckets[sector.min(11)];
                    bkt.weight += weight;
                    bkt.r_sum += r as u64 * weight;
                    bkt.g_sum += g as u64 * weight;
                    bkt.b_sum += b as u64 * weight;
                }
            }
            x += step_x;
        }
        y += step_y;
    }

    if avg_cnt == 0 {
        return (FALLBACK_PRIMARY, FALLBACK_SECONDARY, FALLBACK_SHADOW);
    }

    let mut primary_idx: Option<usize> = None;
    for (i, b) in buckets.iter().enumerate() {
        if b.weight > 0
            && primary_idx.map_or(true, |best| b.weight > buckets[best].weight)
        {
            primary_idx = Some(i);
        }
    }

    let bucket_rgb = |b: &HueBucket| -> [u8; 3] {
        [
            ((b.r_sum + b.weight / 2) / b.weight).min(255) as u8,
            ((b.g_sum + b.weight / 2) / b.weight).min(255) as u8,
            ((b.b_sum + b.weight / 2) / b.weight).min(255) as u8,
        ]
    };

    let boost_vibrant = |rgb: [u8; 3]| -> [u8; 3] {
        let max_c = rgb[0].max(rgb[1]).max(rgb[2]) as u32;
        if max_c == 0 {
            return [96, 96, 96];
        }
        if max_c < 96 {
            let scale = 96;
            [
                ((rgb[0] as u32 * scale) / max_c).min(255) as u8,
                ((rgb[1] as u32 * scale) / max_c).min(255) as u8,
                ((rgb[2] as u32 * scale) / max_c).min(255) as u8,
            ]
        } else {
            rgb
        }
    };

    let (primary, secondary) = if let Some(p_idx) = primary_idx {
        let primary_raw = bucket_rgb(&buckets[p_idx]);
        let primary = boost_vibrant(primary_raw);
        let min_sec_weight = (buckets[p_idx].weight / 12).max(1);
        let mut sec_idx: Option<usize> = None;
        for (i, b) in buckets.iter().enumerate() {
            let raw_dist = i.abs_diff(p_idx);
            let circ_dist = raw_dist.min(12 - raw_dist);
            if circ_dist >= 2
                && b.weight >= min_sec_weight
                && sec_idx.map_or(true, |best| b.weight > buckets[best].weight)
            {
                sec_idx = Some(i);
            }
        }
        let secondary = if let Some(s_idx) = sec_idx {
            boost_vibrant(bucket_rgb(&buckets[s_idx]))
        } else {
            // Single-hue cover: synthesize a complementary/shifted lighter accent.
            [
                primary[0].saturating_add(24).min(235),
                primary[2].saturating_add(36).min(235),
                primary[1].saturating_add(48).min(235),
            ]
        };
        (primary, secondary)
    } else {
        // Grayscale / low-chroma artwork: derive clean neutral tones from mean luma.
        let luma = ((avg_r + avg_g + avg_b) / (avg_cnt * 3)).clamp(84, 168) as u8;
        let sec = luma.saturating_add(28).min(210);
        ([luma, luma, luma], [sec, sec, sec])
    };

    // Deep shadow backdrop tinted toward primary (or mean color), bounded to [12..48] for TV readability.
    let base_shadow = if primary_idx.is_some() {
        primary
    } else {
        [
            (avg_r / avg_cnt).min(255) as u8,
            (avg_g / avg_cnt).min(255) as u8,
            (avg_b / avg_cnt).min(255) as u8,
        ]
    };
    let max_s = base_shadow[0].max(base_shadow[1]).max(base_shadow[2]) as u32;
    let deep_shadow = if max_s > 0 {
        let target_max = 36u32;
        [
            (((base_shadow[0] as u32 * target_max) / max_s) as u8).clamp(12, 48),
            (((base_shadow[1] as u32 * target_max) / max_s) as u8).clamp(12, 48),
            (((base_shadow[2] as u32 * target_max) / max_s) as u8).clamp(12, 48),
        ]
    } else {
        FALLBACK_SHADOW
    };

    (primary, secondary, deep_shadow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_integer_idct_matches_float_reference() {
        const COS_TBL: [[f32; 8]; 8] = [
            [1.0000000, 1.0000000, 1.0000000, 1.0000000, 1.0000000, 1.0000000, 1.0000000, 1.0000000],
            [0.9807853, 0.8314696, 0.5555702, 0.1950903, -0.1950903, -0.5555702, -0.8314696, -0.9807853],
            [0.9238795, 0.3826834, -0.3826834, -0.9238795, -0.9238795, -0.3826834, 0.3826834, 0.9238795],
            [0.8314696, -0.1950903, -0.9807853, -0.5555702, 0.5555702, 0.9807853, 0.1950903, -0.8314696],
            [0.7071068, -0.7071068, -0.7071068, 0.7071068, 0.7071068, -0.7071068, -0.7071068, 0.7071068],
            [0.5555702, -0.9807853, 0.1950903, 0.8314696, -0.8314696, -0.1950903, 0.9807853, -0.5555702],
            [0.3826834, -0.9238795, 0.9238795, -0.3826834, -0.3826834, 0.9238795, -0.9238795, 0.3826834],
            [0.1950903, -0.5555702, 0.8314696, -0.9807853, 0.9807853, -0.8314696, 0.5555702, -0.1950903],
        ];
        fn ref_idct(block: &[i32; 64], out: &mut [u8; 64]) {
            let mut tmp = [0.0f32; 64];
            for y in 0..8 {
                for x in 0..8 {
                    let mut sum = 0.0f32;
                    for u in 0..8 {
                        let c = if u == 0 { 0.70710678 } else { 1.0 };
                        sum += c * block[y * 8 + u] as f32 * COS_TBL[u][x];
                    }
                    tmp[y * 8 + x] = sum * 0.5;
                }
            }
            for x in 0..8 {
                for y in 0..8 {
                    let mut sum = 0.0f32;
                    for v in 0..8 {
                        let c = if v == 0 { 0.70710678 } else { 1.0 };
                        sum += c * tmp[v * 8 + x] * COS_TBL[v][y];
                    }
                    out[y * 8 + x] = (sum * 0.5 + 128.0).round().clamp(0.0, 255.0) as u8;
                }
            }
        }

        // Test DC-only and mixed AC/DC blocks
        let mut blocks = vec![[0i32; 64]; 3];
        blocks[0][0] = 320;
        blocks[1][0] = -400;
        blocks[1][1] = 120;
        blocks[1][8] = -90;
        blocks[1][9] = 64;
        blocks[1][17] = -33;
        for i in 0..64 {
            blocks[2][i] = ((i as i32 * 37) % 180) - 90;
        }
        blocks[2][0] = 200;

        for blk in &blocks {
            let mut fast_out = [0u8; 64];
            let mut ref_out = [0u8; 64];
            idct_8x8(blk, &mut fast_out);
            ref_idct(blk, &mut ref_out);
            for i in 0..64 {
                let diff = (fast_out[i] as i32 - ref_out[i] as i32).abs();
                assert!(
                    diff <= 1,
                    "IDCT mismatch at {}: fast={} ref={}",
                    i,
                    fast_out[i],
                    ref_out[i]
                );
            }
        }
    }

    #[test]
    fn test_downsample_rgba_caps_dimensions() {
        // 640x640 solid green image -> downsampled to 256x256
        let mut src = Vec::with_capacity(640 * 640 * 4);
        for _ in 0..(640 * 640) {
            src.extend_from_slice(&[29, 185, 84, 255]); // Spotify green
        }
        let (out, nw, nh) = downsample_rgba(&src, 640, 640, 256);
        assert_eq!(nw, 256);
        assert_eq!(nh, 256);
        assert_eq!(out.len(), 256 * 256 * 4);
        assert_eq!(&out[0..4], &[29, 185, 84, 255]);

        // Non-square 512x256 -> 256x128
        let rect = vec![128u8; 512 * 256 * 4];
        let (_, rw, rh) = downsample_rgba(&rect, 512, 256, 256);
        assert_eq!(rw, 256);
        assert_eq!(rh, 128);
    }

    #[test]
    fn test_decode_png_2x2_rgba() {
        let mut raw = Vec::new();
        for _ in 0..2 {
            raw.push(0); // filter None
            raw.extend_from_slice(&[255, 0, 0, 255, 0, 255, 0, 255]);
        }
        let mut z = vec![0x78, 0x01, 0x01];
        let len = raw.len() as u16;
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes());
        z.extend_from_slice(&raw);
        let (mut s1, mut s2) = (1u32, 0u32);
        for &b in &raw {
            s1 = (s1 + b as u32) % 65521;
            s2 = (s2 + s1) % 65521;
        }
        z.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let push = |out: &mut Vec<u8>, tag: &[u8; 4], body: &[u8]| {
            out.extend_from_slice(&(body.len() as u32).to_be_bytes());
            out.extend_from_slice(tag);
            out.extend_from_slice(body);
            out.extend_from_slice(&[0, 0, 0, 0]);
        };
        push(&mut png, b"IHDR", &[0, 0, 0, 2, 0, 0, 0, 2, 8, 6, 0, 0, 0]);
        push(&mut png, b"IDAT", &z);
        push(&mut png, b"IEND", &[]);

        let img = decode_image_rgba(&png, 64, 64).expect("PNG decode failed");
        assert_eq!(img.width, 2);
        assert_eq!(img.height, 2);
        assert_eq!(&img.data[0..4], &[255, 0, 0, 255]);
        assert_eq!(&img.data[4..8], &[0, 255, 0, 255]);
    }

    #[test]
    fn test_decode_png_rejects_oversized_dimensions() {
        // IHDR claiming 2048x2048 (> MAX_IMAGE_DIM = 1280) must be rejected before decompression
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let ihdr = [0, 0, 8, 0, 0, 0, 8, 0, 8, 6, 0, 0, 0]; // 2048x2048 RGBA
        png.extend_from_slice(&(ihdr.len() as u32).to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&ihdr);
        png.extend_from_slice(&[0, 0, 0, 0]);
        assert!(decode_png_rgba(&png).is_none());
    }

    #[test]
    fn test_jpeg_extend_bounds_and_corrupted_dc_and_dim_cap() {
        // extend() must never panic on out-of-range n (shift overflow guard)
        assert_eq!(extend(0, 0), 0);
        assert_eq!(extend(0, 16), 0);
        assert_eq!(extend(0, 20), 0);
        assert_eq!(extend(0xFFFF, 255), 0);
        assert_eq!(extend(1, 1), 1);
        assert_eq!(extend(0, 1), -1);

        // Oversized JPEG SOF0 (4096x4096 > MAX_JPEG_DIM) must be rejected
        let oversized_jpeg: &[u8] = &[
            0xFF, 0xD8, // SOI
            0xFF, 0xC0, 0x00, 0x0B, // SOF0, len=11
            0x08, // 8-bit precision
            0x10, 0x00, // height = 4096
            0x10, 0x00, // width = 4096
            0x01, // 1 component
            0x01, 0x11, 0x00,
            0xFF, 0xD9, // EOI
        ];
        assert!(decode_jpeg_rgba(oversized_jpeg).is_none());

        // Corrupted JPEG with DC Huffman symbol 20 (> 15) must return None without panicking
        let mut bad_dc_jpeg = vec![
            0xFF, 0xD8, // SOI
            // DHT: DC table 0 with 1-bit code 0 -> symbol 20 (invalid DC category)
            0xFF, 0xC4, 0x00, 0x14, 0x00,
            1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            20,
            // SOF0: 8x8 grayscale
            0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
            // SOS: 1 component id=1, dc=0 ac=0
            0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
            // Entropy data: bit 0 -> decodes symbol 20
            0x00, 0x00, 0xFF, 0xD9,
        ];
        assert!(decode_jpeg_rgba(&bad_dc_jpeg).is_none());
        bad_dc_jpeg.clear();
    }

    #[test]
    fn test_jpeg_oversubscribed_dht_returns_none_without_panic() {
        // Malformed DHT with bits[0] = 3 (only 2 1-bit codes exist) must return None, never panic
        let bad_dht_jpeg: &[u8] = &[
            0xFF, 0xD8, // SOI
            0xFF, 0xC4, 0x00, 0x16, 0x00, // DHT: DC table 0, len=22
            3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // 3 codes of length 1 (oversubscribed!)
            0, 1, 2,
            0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
            0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
            0x00, 0xFF, 0xD9,
        ];
        assert!(decode_jpeg_rgba(bad_dht_jpeg).is_none());
    }

    #[test]
    fn test_decode_png_rejects_overflow_chunk_len_and_huge_idat() {
        // 1. Chunk with len = 0xFFFF_FFF8 must not wrap usize on 32-bit ARMv7
        let mut png_wrap = Vec::new();
        png_wrap.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let ihdr = [0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0];
        png_wrap.extend_from_slice(&(ihdr.len() as u32).to_be_bytes());
        png_wrap.extend_from_slice(b"IHDR");
        png_wrap.extend_from_slice(&ihdr);
        png_wrap.extend_from_slice(&[0, 0, 0, 0]);
        // Malicious chunk length 0xFFFF_FFF8
        png_wrap.extend_from_slice(&0xFFFF_FFF8u32.to_be_bytes());
        png_wrap.extend_from_slice(b"IDAT");
        png_wrap.extend_from_slice(&[0, 0, 0, 0]);
        assert!(decode_png_rgba(&png_wrap).is_none());

        // 2. 1x1 PNG with > MAX_PNG_IDAT_BYTES accumulated across IDAT chunks must return None
        let mut png_huge = Vec::new();
        png_huge.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png_huge.extend_from_slice(&(ihdr.len() as u32).to_be_bytes());
        png_huge.extend_from_slice(b"IHDR");
        png_huge.extend_from_slice(&ihdr);
        png_huge.extend_from_slice(&[0, 0, 0, 0]);
        let chunk_sz = 5 * 1024 * 1024usize;
        for _ in 0..2 {
            png_huge.extend_from_slice(&(chunk_sz as u32).to_be_bytes());
            png_huge.extend_from_slice(b"IDAT");
            png_huge.resize(png_huge.len() + chunk_sz, 0);
            png_huge.extend_from_slice(&[0, 0, 0, 0]);
        }
        assert!(decode_png_rgba(&png_huge).is_none());
    }

    #[test]
    fn test_downscale_rgba_guards_zero_and_truncated_input() {
        let zero_w = RgbaImage { width: 0, height: 100, data: Vec::new() };
        let res = downscale_rgba(zero_w, 64, 64);
        assert_eq!(res.width, 0);

        let zero_h = RgbaImage { width: 100, height: 0, data: Vec::new() };
        let res = downscale_rgba(zero_h, 64, 64);
        assert_eq!(res.height, 0);

        let truncated = RgbaImage { width: 100, height: 100, data: vec![0u8; 16] };
        let res = downscale_rgba(truncated, 32, 32);
        assert_eq!(res.width, 100);
        assert_eq!(res.data.len(), 16);
    }

    fn build_solid_baseline_jpeg(width: u16, height: u16, include_app_and_dri: bool) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&[0xFF, 0xD8]); // SOI
        if include_app_and_dri {
            // APP0 (JFIF), APP1 (EXIF dummy), APP2 (ICC dummy)
            out.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10]);
            out.extend_from_slice(b"JFIF\0\x01\x01\x00\x00\x01\x00\x01\x00\x00");
            out.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x08, b'E', b'x', b'i', b'f', 0, 0]);
            out.extend_from_slice(&[0xFF, 0xE2, 0x00, 0x06, 0x49, 0x43, 0x43, 0x00]);
            // DRI = 100 MCUs
            out.extend_from_slice(&[0xFF, 0xDD, 0x00, 0x04, 0x00, 0x64]);
        }
        // DQT table 0 (all 1s)
        out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
        out.extend_from_slice(&[1u8; 64]);
        // DHT DC table 0: 1-bit code 0 -> symbol 0 (DC diff = 0)
        out.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, 0x00]);
        out.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.push(0x00);
        // DHT AC table 0: 1-bit code 0 -> symbol 0 (EOB)
        out.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, 0x10]);
        out.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.push(0x00);
        // SOF0: 1-component grayscale (8x8 MCUs)
        out.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08]);
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
        // SOS
        out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);

        let mcu_cols = ((width as usize) + 7) / 8;
        let mcu_rows = ((height as usize) + 7) / 8;
        let total_mcus = mcu_cols * mcu_rows;
        let dri = if include_app_and_dri { 100usize } else { 0usize };
        let mut rst_idx = 0u8;
        let mut bit_count = 0usize;
        for m in 0..total_mcus {
            if dri > 0 && m > 0 && m % dri == 0 {
                // Flush remaining bits of prior restart interval
                if bit_count > 0 {
                    out.push(0x00);
                    bit_count = 0;
                }
                out.push(0xFF);
                out.push(0xD0 + (rst_idx & 7));
                rst_idx = rst_idx.wrapping_add(1);
            }
            // 2 zero bits per MCU (DC=0, AC=EOB)
            bit_count += 2;
            if bit_count == 8 {
                out.push(0x00);
                bit_count = 0;
            }
        }
        if bit_count > 0 {
            out.push(0x00);
        }
        out.extend_from_slice(&[0xFF, 0xD9]); // EOI
        out
    }

    fn build_solid_png_rgb(width: u32, height: u32, rgb: [u8; 3]) -> Vec<u8> {
        let stride = (width as usize) * 3;
        let mut raw = Vec::with_capacity((stride + 1) * (height as usize));
        for _ in 0..height {
            raw.push(0); // filter None
            for _ in 0..width {
                raw.extend_from_slice(&rgb);
            }
        }
        // Stored zlib stream (split into <= 65535-byte uncompressed DEFLATE blocks)
        let mut z = vec![0x78, 0x01];
        let mut offset = 0usize;
        while offset < raw.len() {
            let chunk_len = (raw.len() - offset).min(65535);
            let is_last = offset + chunk_len == raw.len();
            z.push(if is_last { 0x01 } else { 0x00 });
            let l16 = chunk_len as u16;
            z.extend_from_slice(&l16.to_le_bytes());
            z.extend_from_slice(&(!l16).to_le_bytes());
            z.extend_from_slice(&raw[offset..offset + chunk_len]);
            offset += chunk_len;
        }
        let (mut s1, mut s2) = (1u32, 0u32);
        for &b in &raw {
            s1 = (s1 + b as u32) % 65521;
            s2 = (s2 + s1) % 65521;
        }
        z.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let push = |out: &mut Vec<u8>, tag: &[u8; 4], body: &[u8]| {
            out.extend_from_slice(&(body.len() as u32).to_be_bytes());
            out.extend_from_slice(tag);
            out.extend_from_slice(body);
            out.extend_from_slice(&[0, 0, 0, 0]);
        };
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB
        push(&mut png, b"IHDR", &ihdr);
        push(&mut png, b"IDAT", &z);
        push(&mut png, b"IEND", &[]);
        png
    }

    #[test]
    fn test_decode_640x640_and_1000x667_jpeg_and_png_with_downsample() {
        // 640x640 JPEG with APP0/APP1/APP2 + DRI/RST markers
        let jpg_640 = build_solid_baseline_jpeg(640, 640, true);
        let decoded_640 = decode_image_rgba(&jpg_640, 256, 256).expect("640x640 JPEG decode failed");
        assert_eq!(decoded_640.width, 256);
        assert_eq!(decoded_640.height, 256);
        assert_eq!(decoded_640.data.len(), 256 * 256 * 4);
        assert_eq!(decoded_640.data[0], 128); // DC=0 -> mid-gray 128

        // 1000x667 non-square artist banner JPEG
        let jpg_banner = build_solid_baseline_jpeg(1000, 667, true);
        let decoded_banner =
            decode_image_rgba(&jpg_banner, 256, 256).expect("1000x667 JPEG decode failed");
        assert_eq!(decoded_banner.width, 256);
        assert_eq!(decoded_banner.height, 171);
        assert_eq!(decoded_banner.data.len(), 256 * 171 * 4);

        // 640x640 RGB PNG
        let png_640 = build_solid_png_rgb(640, 640, [29, 185, 84]);
        let dec_png_640 = decode_image_rgba(&png_640, 256, 256).expect("640x640 PNG decode failed");
        assert_eq!(dec_png_640.width, 256);
        assert_eq!(dec_png_640.height, 256);
        assert_eq!(&dec_png_640.data[0..4], &[29, 185, 84, 255]);

        // 1000x667 non-square RGB PNG
        let png_banner = build_solid_png_rgb(1000, 667, [220, 60, 40]);
        let dec_png_banner =
            decode_image_rgba(&png_banner, 256, 256).expect("1000x667 PNG decode failed");
        assert_eq!(dec_png_banner.width, 256);
        assert_eq!(dec_png_banner.height, 171);
        assert_eq!(&dec_png_banner.data[0..4], &[220, 60, 40, 255]);
    }

    #[test]
    fn test_extract_artwork_palette_multicolor_and_grayscale() {
        // Two-tone vivid cover: 70% crimson red, 30% electric blue
        let w = 64u32;
        let h = 64u32;
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for _x in 0..w {
                if y < 44 {
                    data.extend_from_slice(&[220, 35, 50, 255]);
                } else {
                    data.extend_from_slice(&[30, 120, 235, 255]);
                }
            }
        }
        let img = RgbaImage { width: w, height: h, data };
        let (primary, secondary, shadow) = extract_artwork_palette(&img);
        // Primary should be strongly red
        assert!(primary[0] > 180 && primary[0] > primary[2] + 100, "primary={:?}", primary);
        // Secondary should be strongly blue
        assert!(secondary[2] > 180 && secondary[2] > secondary[0] + 100, "secondary={:?}", secondary);
        // Deep shadow should be dark (<= 48) and red-tinted
        assert!(shadow[0] <= 48 && shadow[1] <= 48 && shadow[2] <= 48, "shadow={:?}", shadow);
        assert!(shadow[0] >= shadow[2], "shadow should lean toward primary: {:?}", shadow);

        // Grayscale cover should return valid neutral palette without panicking
        let gray = RgbaImage {
            width: 32,
            height: 32,
            data: vec![120, 120, 120, 255].repeat(32 * 32),
        };
        let (gp, gs, gd) = extract_artwork_palette(&gray);
        assert_eq!(gp[0], gp[1]);
        assert_eq!(gp[1], gp[2]);
        assert!(gs[0] >= gp[0]);
        assert!(gd[0] <= 48);

        // Empty image returns fallback cleanly
        let empty = RgbaImage { width: 0, height: 0, data: Vec::new() };
        let (ep, _, _) = extract_artwork_palette(&empty);
        assert_eq!(ep, [29, 185, 84]);
    }
}
