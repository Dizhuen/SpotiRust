//! Pure-Rust Baseline & Progressive (SOF0/SOF1/SOF2) JPEG decoder + PNG (`libz.so.1`)
//! + optional WebP (`libwebp.so`) decoder + bilinear downsampler for Spotify album/artist artwork.

#[cfg(unix)]
use std::ffi::{c_void, CString};
#[cfg(unix)]
use std::os::raw::{c_char, c_int, c_ulong};
#[cfg(unix)]
use std::sync::Once;

/// Strict maximum decoded dimension for PNG/WebP to stay well within webOS 3.5 RAM ceiling.
pub const MAX_IMAGE_DIM: usize = 1280;
/// Strict maximum decoded dimension for JPEG SOF0/SOF1/SOF2 to prevent OOM on 512 MB TVs.
pub const MAX_JPEG_DIM: usize = 2048;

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

#[derive(Clone, Default)]
struct HuffTable {
    codes: [Vec<(u16, u8)>; 17],
}

impl HuffTable {
    fn build(&mut self, bits: &[u8; 16], vals: &[u8]) {
        for v in &mut self.codes {
            v.clear();
        }
        let mut code: u16 = 0;
        let mut idx = 0usize;
        for len in 1..=16 {
            let count = bits[len - 1] as usize;
            for _ in 0..count {
                if idx < vals.len() {
                    self.codes[len].push((code, vals[idx]));
                    idx += 1;
                }
                code = code.wrapping_add(1);
            }
            code <<= 1;
        }
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Option<u8> {
        let mut code: u16 = 0;
        for len in 1..=16 {
            code = (code << 1) | (br.read_bit()? as u16);
            for &(c, v) in &self.codes[len] {
                if c == code {
                    return Some(v);
                }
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
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self {
            data,
            pos,
            buf: 0,
            bits: 0,
            hit_marker: false,
        }
    }

    fn fill(&mut self) {
        while self.bits <= 24 && self.pos < self.data.len() && !self.hit_marker {
            let b = self.data[self.pos];
            self.pos += 1;
            if b == 0xFF && self.pos < self.data.len() {
                let next = self.data[self.pos];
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

    fn read_bit(&mut self) -> Option<u8> {
        if self.bits == 0 {
            self.fill();
        }
        if self.bits == 0 {
            return None;
        }
        self.bits -= 1;
        Some(((self.buf >> self.bits) & 1) as u8)
    }

    fn read_bits(&mut self, n: u8) -> Option<u16> {
        if n == 0 {
            return Some(0);
        }
        let mut v: u16 = 0;
        for _ in 0..n {
            v = (v << 1) | (self.read_bit()? as u16);
        }
        Some(v)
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
                if next != 0x00 && next != 0xFF && !(0xD0..=0xD7).contains(&next) {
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

fn idct_8x8(block: &[i32; 64], out: &mut [u8; 64]) {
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
            let val = (sum * 0.5 + 128.0).round().clamp(0.0, 255.0) as u8;
            out[y * 8 + x] = val;
        }
    }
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

    let mut prog_coeffs: Vec<Vec<[i32; 64]>> = Vec::new();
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
                        if tc == 0 {
                            dc_huff[th].build(&bits, &seg[p..p + total]);
                        } else {
                            ac_huff[th].build(&bits, &seg[p..p + total]);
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
                    for c in &comps {
                        let bw = mcu_cols.checked_mul(c.h_samp)?;
                        let bh = mcu_rows.checked_mul(c.v_samp)?;
                        let nblocks = bw.checked_mul(bh)?;
                        prog_blocks_w.push(bw);
                        prog_blocks_h.push(bh);
                        prog_coeffs.push(vec![[0i32; 64]; nblocks]);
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
                    let mut rgba = vec![255u8; rgba_len];
                    let mut mcu_count = 0usize;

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

                            let mut planes: Vec<Vec<u8>> = comps
                                .iter()
                                .map(|c| vec![128u8; c.h_samp * 8 * c.v_samp * 8])
                                .collect();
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
                                        block[0] = comps[ci].dc_pred.wrapping_mul(qtables[q_id][0] as i32);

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
                                            let dst_y = bv * 8 + y;
                                            for x in 0..8 {
                                                plane[dst_y * pw + bh * 8 + x] = px8[y * 8 + x];
                                            }
                                        }
                                    }
                                }
                            }

                            for py in 0..mcu_h {
                                let iy = mr * mcu_h + py;
                                if iy >= height {
                                    continue;
                                }
                                for px in 0..mcu_w {
                                    let ix = mc * mcu_w + px;
                                    if ix >= width {
                                        continue;
                                    }
                                    let yv = sample_plane(
                                        &planes[0],
                                        comps[0].h_samp,
                                        comps[0].v_samp,
                                        px,
                                        py,
                                        max_h,
                                        max_v,
                                    ) as f32;
                                    let (r, g, b) = if comps.len() >= 3 {
                                        let cb = sample_plane(
                                            &planes[1],
                                            comps[1].h_samp,
                                            comps[1].v_samp,
                                            px,
                                            py,
                                            max_h,
                                            max_v,
                                        ) as f32
                                            - 128.0;
                                        let cr = sample_plane(
                                            &planes[2],
                                            comps[2].h_samp,
                                            comps[2].v_samp,
                                            px,
                                            py,
                                            max_h,
                                            max_v,
                                        ) as f32
                                            - 128.0;
                                        (
                                            (yv + 1.402 * cr).round().clamp(0.0, 255.0) as u8,
                                            (yv - 0.344136 * cb - 0.714136 * cr)
                                                .round()
                                                .clamp(0.0, 255.0)
                                                as u8,
                                            (yv + 1.772 * cb).round().clamp(0.0, 255.0) as u8,
                                        )
                                    } else {
                                        let g = yv.round().clamp(0.0, 255.0) as u8;
                                        (g, g, g)
                                    };
                                    let di = (iy * width + ix) * 4;
                                    rgba[di] = r;
                                    rgba[di + 1] = g;
                                    rgba[di + 2] = b;
                                    rgba[di + 3] = 255;
                                }
                            }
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
                            let act_w =
                                (width * comps[ci].h_samp + max_h * 8 - 1) / (max_h * 8);
                            let act_h =
                                (height * comps[ci].v_samp + max_v * 8 - 1) / (max_v * 8);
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
                                            comps[ci].dc_pred = comps[ci].dc_pred.wrapping_add(diff);
                                            blk[0] = comps[ci].dc_pred.wrapping_shl(al as u32);
                                        }
                                    } else if let Some(bit) = br.read_bit() {
                                        blk[0] |= (bit as i32) << al;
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
                                                        comps[ci].dc_pred = comps[ci].dc_pred.wrapping_add(diff);
                                                        blk[0] = comps[ci].dc_pred.wrapping_shl(al as u32);
                                                    }
                                                } else if let Some(bit) = br.read_bit() {
                                                    blk[0] |= (bit as i32) << al;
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
                                            blk[ZIGZAG[k]] = v << al;
                                            k += 1;
                                        }
                                    }
                                } else {
                                    let p1 = 1i32 << al;
                                    let m1 = (-1i32) << al;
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
                                                            blk[zz] += p1;
                                                        } else {
                                                            blk[zz] += m1;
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
                                                    blk[zz] += p1;
                                                } else {
                                                    blk[zz] += m1;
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
        let mut rgba = vec![255u8; rgba_len];
        for mr in 0..mcu_rows {
            for mc in 0..mcu_cols {
                let mut planes: Vec<Vec<u8>> = Vec::with_capacity(comps.len());
                for (ci, c) in comps.iter().enumerate() {
                    let pw = c.h_samp * 8;
                    let ph = c.v_samp * 8;
                    let bw = prog_blocks_w[ci];
                    let mut plane = vec![128u8; pw * ph];
                    for bv in 0..c.v_samp {
                        for bh_i in 0..c.h_samp {
                            let by = mr * c.v_samp + bv;
                            let bx = mc * c.h_samp + bh_i;
                            let raw = &prog_coeffs[ci][by * bw + bx];
                            let mut deq = [0i32; 64];
                            for i in 0..64 {
                                deq[i] = raw[i] * qtables[c.q_id][i] as i32;
                            }
                            let mut px8 = [0u8; 64];
                            idct_8x8(&deq, &mut px8);
                            for y in 0..8 {
                                let dst_y = bv * 8 + y;
                                for x in 0..8 {
                                    plane[dst_y * pw + bh_i * 8 + x] = px8[y * 8 + x];
                                }
                            }
                        }
                    }
                    planes.push(plane);
                }
                for py in 0..mcu_h {
                    let iy = mr * mcu_h + py;
                    if iy >= height {
                        continue;
                    }
                    for px in 0..mcu_w {
                        let ix = mc * mcu_w + px;
                        if ix >= width {
                            continue;
                        }
                        let yv = sample_plane(
                            &planes[0],
                            comps[0].h_samp,
                            comps[0].v_samp,
                            px,
                            py,
                            max_h,
                            max_v,
                        ) as f32;
                        let (r, g, b) = if comps.len() >= 3 {
                            let cb = sample_plane(
                                &planes[1],
                                comps[1].h_samp,
                                comps[1].v_samp,
                                px,
                                py,
                                max_h,
                                max_v,
                            ) as f32
                                - 128.0;
                            let cr = sample_plane(
                                &planes[2],
                                comps[2].h_samp,
                                comps[2].v_samp,
                                px,
                                py,
                                max_h,
                                max_v,
                            ) as f32
                                - 128.0;
                            (
                                (yv + 1.402 * cr).round().clamp(0.0, 255.0) as u8,
                                (yv - 0.344136 * cb - 0.714136 * cr)
                                    .round()
                                    .clamp(0.0, 255.0) as u8,
                                (yv + 1.772 * cb).round().clamp(0.0, 255.0) as u8,
                            )
                        } else {
                            let g = yv.round().clamp(0.0, 255.0) as u8;
                            (g, g, g)
                        };
                        let di = (iy * width + ix) * 4;
                        rgba[di] = r;
                        rgba[di + 1] = g;
                        rgba[di + 2] = b;
                        rgba[di + 3] = 255;
                    }
                }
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
pub fn decode_png_rgba(data: &[u8]) -> Option<RgbaImage> {
    if data.len() < 33 || &data[0..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut width = 0usize;
    let mut height = 0usize;
    let mut color_type = 0u8;
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat = Vec::new();

    let mut pos = 8usize;
    while pos + 12 <= data.len() {
        let len =
            u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let kind = &data[pos + 4..pos + 8];
        if pos + 12 + len > data.len() {
            break;
        }
        let body = &data[pos + 8..pos + 8 + len];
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
                for c in body.chunks_exact(3) {
                    palette.push([c[0], c[1], c[2]]);
                }
            }
            b"tRNS" => trns.extend_from_slice(body),
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        pos += 12 + len;
    }
    if width == 0 || height == 0 || idat.is_empty() {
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
    let recon_len = height.checked_mul(stride)?;
    let rgba_len = width.checked_mul(height)?.checked_mul(4)?;
    let raw = zlib_decompress(&idat, expected)?;
    if raw.len() < expected {
        return None;
    }

    let mut recon = vec![0u8; recon_len];
    for y in 0..height {
        let ftype = raw[y * (1 + stride)];
        let src = &raw[y * (1 + stride) + 1..y * (1 + stride) + 1 + stride];
        let row_off = y * stride;
        for x in 0..stride {
            let a = if x >= bpp { recon[row_off + x - bpp] } else { 0 };
            let b = if y > 0 { recon[row_off - stride + x] } else { 0 };
            let c = if x >= bpp && y > 0 {
                recon[row_off - stride + x - bpp]
            } else {
                0
            };
            let v = match ftype {
                0 => src[x],
                1 => src[x].wrapping_add(a),
                2 => src[x].wrapping_add(b),
                3 => src[x].wrapping_add(((a as u16 + b as u16) / 2) as u8),
                4 => src[x].wrapping_add(paeth(a, b, c)),
                _ => src[x],
            };
            recon[row_off + x] = v;
        }
    }

    let mut rgba = vec![255u8; rgba_len];
    for y in 0..height {
        for x in 0..width {
            let si = y * stride + x * bpp;
            let di = (y * width + x) * 4;
            match color_type {
                0 => {
                    let g = recon[si];
                    rgba[di] = g;
                    rgba[di + 1] = g;
                    rgba[di + 2] = g;
                    rgba[di + 3] = 255;
                }
                2 => {
                    rgba[di] = recon[si];
                    rgba[di + 1] = recon[si + 1];
                    rgba[di + 2] = recon[si + 2];
                    rgba[di + 3] = 255;
                }
                3 => {
                    let idx = recon[si] as usize;
                    let rgb = palette.get(idx).copied().unwrap_or([0, 0, 0]);
                    let alpha = trns.get(idx).copied().unwrap_or(255);
                    rgba[di] = rgb[0];
                    rgba[di + 1] = rgb[1];
                    rgba[di + 2] = rgb[2];
                    rgba[di + 3] = alpha;
                }
                4 => {
                    let g = recon[si];
                    rgba[di] = g;
                    rgba[di + 1] = g;
                    rgba[di + 2] = g;
                    rgba[di + 3] = recon[si + 1];
                }
                6 => {
                    rgba[di..di + 4].copy_from_slice(&recon[si..si + 4]);
                }
                _ => {}
            }
        }
    }
    Some(RgbaImage {
        width: width as u32,
        height: height as u32,
        data: rgba,
    })
}

#[inline]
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
static ZLIB_ONCE: Once = Once::new();
#[cfg(unix)]
static mut ZLIB_HANDLE: *mut c_void = std::ptr::null_mut();
#[cfg(unix)]
static mut ZLIB_UNCOMPRESS: Option<ZlibUncompressFn> = None;

#[cfg(unix)]
fn cached_zlib_uncompress() -> Option<ZlibUncompressFn> {
    unsafe {
        ZLIB_ONCE.call_once(|| {
            for name in ["libz.so.1", "libz.so"] {
                if let Ok(cs) = CString::new(name) {
                    let h = dlopen(cs.as_ptr(), 1);
                    if !h.is_null() {
                        if let Ok(sym) = CString::new("uncompress") {
                            let p = dlsym(h, sym.as_ptr());
                            if !p.is_null() {
                                ZLIB_HANDLE = h;
                                ZLIB_UNCOMPRESS = Some(std::mem::transmute::<*mut c_void, ZlibUncompressFn>(p));
                                break;
                            }
                        }
                    }
                }
            }
        });
        let _ = ZLIB_HANDLE;
        ZLIB_UNCOMPRESS
    }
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
    _handle: *mut c_void,
    get_info: Option<WebPGetInfoFn>,
    decode_rgba: WebPDecodeRgbaFn,
    free: WebPFreeFn,
}

#[cfg(unix)]
static WEBP_ONCE: Once = Once::new();
#[cfg(unix)]
static mut WEBP_LIB: Option<WebPLib> = None;

#[cfg(unix)]
fn cached_webp_lib() -> Option<&'static WebPLib> {
    unsafe {
        WEBP_ONCE.call_once(|| {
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
                                WEBP_LIB = Some(WebPLib {
                                    _handle: h,
                                    get_info: info_fn,
                                    decode_rgba: std::mem::transmute::<*mut c_void, WebPDecodeRgbaFn>(dec_p),
                                    free: std::mem::transmute::<*mut c_void, WebPFreeFn>(free_p),
                                });
                                break;
                            }
                        }
                    }
                }
            }
        });
        WEBP_LIB.as_ref()
    }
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

#[inline]
fn sample_plane(
    plane: &[u8],
    h_samp: usize,
    v_samp: usize,
    px: usize,
    py: usize,
    max_h: usize,
    max_v: usize,
) -> u8 {
    let sx = (px * h_samp) / max_h;
    let sy = (py * v_samp) / max_v;
    let pw = h_samp * 8;
    plane[(sy * pw + sx).min(plane.len() - 1)]
}

/// Pure-integer fixed-point bilinear RGBA resizer (zero `f32` ops in pixel loop for ARMv7 soft-float).
fn bilinear_resize_rgba_int(src: &[u8], w: u32, h: u32, nw: u32, nh: u32) -> Vec<u8> {
    let mut out = vec![255u8; (nw as usize) * (nh as usize) * 4];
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
            for c in 0..4 {
                let top = row0[x0_off + c] as u32 * inv_fx + row0[x1_off + c] as u32 * fx;
                let bot = row1[x0_off + c] as u32 * inv_fx + row1[x1_off + c] as u32 * fx;
                dst_row[d + c] = ((top * inv_fy + bot * fy + 32_768) >> 16) as u8;
            }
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
    if (img.width <= max_w && img.height <= max_h) || max_w == 0 || max_h == 0 {
        return img;
    }
    let scale = (max_w as f32 / img.width as f32).min(max_h as f32 / img.height as f32);
    let nw = ((img.width as f32 * scale).round() as u32).max(1).min(max_w);
    let nh = ((img.height as f32 * scale).round() as u32).max(1).min(max_h);
    let out = bilinear_resize_rgba_int(&img.data, img.width, img.height, nw, nh);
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
