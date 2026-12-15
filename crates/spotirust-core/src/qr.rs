//! Pure-`std` ISO/IEC 18004 QR Code generator (Byte mode, Versions 1–10, ECC Level L).
//! Supports URLs up to 271 bytes for Spotify OAuth TV pairing and Spotify Jam sessions.

use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrCode {
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrCode {
    pub fn get(&self, x: usize, y: usize) -> bool {
        if x < self.size && y < self.size {
            self.modules[y * self.size + x]
        } else {
            false
        }
    }

    /// Encodes `text` in QR Byte mode using the smallest Version (1..=10) at ECC Level L.
    pub fn encode(text: &str) -> Result<QrCode> {
        let bytes = text.as_bytes();
        let spec = select_version(bytes.len())?;
        let data_codewords = build_data_codewords(bytes, spec);
        let final_codewords = add_ec_and_interleave(&data_codewords, spec);

        let size = (spec.version as usize) * 4 + 17;
        let area = size * size;
        let mut base = vec![false; area];
        let mut is_function = vec![false; area];

        draw_function_patterns(spec.version, size, &mut base, &mut is_function);
        draw_codewords(&final_codewords, size, &mut base, &is_function);

        // Evaluate all 8 mask patterns reusing a single candidate buffer (2 allocs instead of 8).
        let mut best_penalty = u32::MAX;
        let mut best_grid = vec![false; area];
        let mut candidate = vec![false; area];

        for mask in 0u8..8u8 {
            candidate.copy_from_slice(&base);
            apply_mask(mask, size, &mut candidate, &is_function);
            draw_format_bits(mask, size, &mut candidate);
            let penalty = compute_penalty(&candidate, size);
            if penalty < best_penalty {
                best_penalty = penalty;
                std::mem::swap(&mut best_grid, &mut candidate);
            }
        }

        Ok(QrCode {
            size,
            modules: best_grid,
        })
    }
}

#[derive(Clone, Copy)]
struct VersionSpec {
    max_bytes: u16,
    total_data_cw: u16,
    version: u8,
    ec_cw_per_block: u8,
    g1_blocks: u8,
    g1_data_cw: u8,
    g2_blocks: u8,
    g2_data_cw: u8,
}

// ISO/IEC 18004 Table 9 — ECC Level L, Versions 1..=10 (10 bytes/entry = 100 bytes total)
const VERSION_SPECS: [VersionSpec; 10] = [
    VersionSpec { version: 1,  max_bytes: 17,  total_data_cw: 19,  ec_cw_per_block: 7,  g1_blocks: 1, g1_data_cw: 19,  g2_blocks: 0, g2_data_cw: 0 },
    VersionSpec { version: 2,  max_bytes: 32,  total_data_cw: 34,  ec_cw_per_block: 10, g1_blocks: 1, g1_data_cw: 34,  g2_blocks: 0, g2_data_cw: 0 },
    VersionSpec { version: 3,  max_bytes: 53,  total_data_cw: 55,  ec_cw_per_block: 15, g1_blocks: 1, g1_data_cw: 55,  g2_blocks: 0, g2_data_cw: 0 },
    VersionSpec { version: 4,  max_bytes: 78,  total_data_cw: 80,  ec_cw_per_block: 20, g1_blocks: 1, g1_data_cw: 80,  g2_blocks: 0, g2_data_cw: 0 },
    VersionSpec { version: 5,  max_bytes: 106, total_data_cw: 108, ec_cw_per_block: 26, g1_blocks: 1, g1_data_cw: 108, g2_blocks: 0, g2_data_cw: 0 },
    VersionSpec { version: 6,  max_bytes: 134, total_data_cw: 136, ec_cw_per_block: 18, g1_blocks: 2, g1_data_cw: 68,  g2_blocks: 0, g2_data_cw: 0 },
    VersionSpec { version: 7,  max_bytes: 154, total_data_cw: 156, ec_cw_per_block: 20, g1_blocks: 2, g1_data_cw: 78,  g2_blocks: 0, g2_data_cw: 0 },
    VersionSpec { version: 8,  max_bytes: 192, total_data_cw: 194, ec_cw_per_block: 24, g1_blocks: 2, g1_data_cw: 97,  g2_blocks: 0, g2_data_cw: 0 },
    VersionSpec { version: 9,  max_bytes: 230, total_data_cw: 232, ec_cw_per_block: 30, g1_blocks: 2, g1_data_cw: 116, g2_blocks: 0, g2_data_cw: 0 },
    VersionSpec { version: 10, max_bytes: 271, total_data_cw: 274, ec_cw_per_block: 18, g1_blocks: 2, g1_data_cw: 68,  g2_blocks: 2, g2_data_cw: 69 },
];

fn select_version(byte_len: usize) -> Result<VersionSpec> {
    for spec in &VERSION_SPECS {
        if byte_len <= spec.max_bytes as usize {
            return Ok(*spec);
        }
    }
    Err(Error::InvalidInput(format!(
        "QR payload too long ({} bytes; max 271 bytes for V10-L)",
        byte_len
    )))
}

struct BitBuffer {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl BitBuffer {
    fn with_capacity(byte_cap: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(byte_cap),
            bit_len: 0,
        }
    }

    fn push_bits(&mut self, val: u32, len: usize) {
        for i in (0..len).rev() {
            let bit = ((val >> i) & 1) != 0;
            if self.bit_len % 8 == 0 {
                self.bytes.push(0);
            }
            if bit {
                let idx = self.bit_len / 8;
                let shift = 7 - (self.bit_len % 8);
                self.bytes[idx] |= 1u8 << shift;
            }
            self.bit_len += 1;
        }
    }
}

fn build_data_codewords(payload: &[u8], spec: VersionSpec) -> Vec<u8> {
    let total_data_cw = spec.total_data_cw as usize;
    let mut bb = BitBuffer::with_capacity(total_data_cw);
    // Mode indicator: Byte mode = 0100
    bb.push_bits(0b0100, 4);
    // Character count indicator: 8 bits for V1..=9, 16 bits for V10
    let count_bits = if spec.version <= 9 { 8 } else { 16 };
    bb.push_bits(payload.len() as u32, count_bits);
    for &b in payload {
        bb.push_bits(b as u32, 8);
    }

    let capacity_bits = total_data_cw * 8;
    // Terminator (up to 4 zero bits)
    let term_len = (capacity_bits - bb.bit_len).min(4);
    bb.push_bits(0, term_len);
    // Pad to byte boundary
    let pad_bits = (8 - (bb.bit_len % 8)) % 8;
    bb.push_bits(0, pad_bits);
    // Pad codewords 0xEC, 0x11 alternating
    let mut pad_idx = 0usize;
    while bb.bytes.len() < total_data_cw {
        let pad_byte = if pad_idx % 2 == 0 { 0xEC } else { 0x11 };
        bb.bytes.push(pad_byte);
        pad_idx += 1;
    }
    bb.bytes
}

// ============================================================================
// Reed-Solomon over GF(256) with primitive polynomial 0x11D
// ============================================================================

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut res = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            res ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    res
}

fn rs_generator_poly(degree: usize) -> Vec<u8> {
    // Leading coefficient 1 is implicit; store coefficients for x^(degree-1) .. x^0
    let mut gen = vec![0u8; degree];
    gen[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            gen[j] = gf_mul(gen[j], root);
            if j + 1 < degree {
                gen[j] ^= gen[j + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    gen
}

fn rs_compute_ec_with_gen(data: &[u8], gen: &[u8]) -> Vec<u8> {
    let ec_len = gen.len();
    let mut rem = vec![0u8; ec_len];
    for &b in data {
        let factor = b ^ rem[0];
        for i in 0..ec_len - 1 {
            rem[i] = rem[i + 1] ^ gf_mul(gen[i], factor);
        }
        rem[ec_len - 1] = gf_mul(gen[ec_len - 1], factor);
    }
    rem
}

fn add_ec_and_interleave(data: &[u8], spec: VersionSpec) -> Vec<u8> {
    let g1_blocks = spec.g1_blocks as usize;
    let g2_blocks = spec.g2_blocks as usize;
    let g1_data_cw = spec.g1_data_cw as usize;
    let g2_data_cw = spec.g2_data_cw as usize;
    let ec_cw_per_block = spec.ec_cw_per_block as usize;
    let total_blocks = g1_blocks + g2_blocks;

    let gen = rs_generator_poly(ec_cw_per_block);
    let mut data_blocks: Vec<&[u8]> = Vec::with_capacity(total_blocks);
    let mut ec_blocks: Vec<Vec<u8>> = Vec::with_capacity(total_blocks);
    let mut offset = 0usize;

    for _ in 0..g1_blocks {
        let slice = &data[offset..offset + g1_data_cw];
        offset += g1_data_cw;
        ec_blocks.push(rs_compute_ec_with_gen(slice, &gen));
        data_blocks.push(slice);
    }
    for _ in 0..g2_blocks {
        let slice = &data[offset..offset + g2_data_cw];
        offset += g2_data_cw;
        ec_blocks.push(rs_compute_ec_with_gen(slice, &gen));
        data_blocks.push(slice);
    }

    let max_data_len = g1_data_cw.max(g2_data_cw);
    let mut out = Vec::with_capacity(spec.total_data_cw as usize + total_blocks * ec_cw_per_block);

    for i in 0..max_data_len {
        for blk in &data_blocks {
            if i < blk.len() {
                out.push(blk[i]);
            }
        }
    }
    for i in 0..ec_cw_per_block {
        for ec in &ec_blocks {
            out.push(ec[i]);
        }
    }
    out
}

// ============================================================================
// Matrix Construction
// ============================================================================

fn set_func(grid: &mut [bool], is_func: &mut [bool], size: usize, x: usize, y: usize, dark: bool) {
    let idx = y * size + x;
    grid[idx] = dark;
    is_func[idx] = true;
}

fn draw_finder_pattern(
    grid: &mut [bool],
    is_func: &mut [bool],
    size: usize,
    cx: isize,
    cy: isize,
) {
    for dy in -4isize..=4isize {
        for dx in -4isize..=4isize {
            let x = cx + dx;
            let y = cy + dy;
            if x >= 0 && y >= 0 && (x as usize) < size && (y as usize) < size {
                let dist = dx.abs().max(dy.abs());
                let dark = dist != 2 && dist != 4;
                set_func(grid, is_func, size, x as usize, y as usize, dark);
            }
        }
    }
}

fn draw_alignment_pattern(
    grid: &mut [bool],
    is_func: &mut [bool],
    size: usize,
    cx: usize,
    cy: usize,
) {
    for dy in -2isize..=2isize {
        for dx in -2isize..=2isize {
            let x = (cx as isize + dx) as usize;
            let y = (cy as isize + dy) as usize;
            let dist = dx.abs().max(dy.abs());
            let dark = dist != 1;
            set_func(grid, is_func, size, x, y, dark);
        }
    }
}

fn alignment_positions(version: u8) -> &'static [u8] {
    match version {
        1 => &[],
        2 => &[6, 18],
        3 => &[6, 22],
        4 => &[6, 26],
        5 => &[6, 30],
        6 => &[6, 34],
        7 => &[6, 22, 38],
        8 => &[6, 24, 42],
        9 => &[6, 26, 46],
        10 => &[6, 28, 50],
        _ => &[],
    }
}

fn draw_version_info(version: u8, size: usize, grid: &mut [bool], is_func: &mut [bool]) {
    if version < 7 {
        return;
    }
    let mut rem = version as u32;
    for _ in 0..12 {
        rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
    }
    let bits = ((version as u32) << 12) | rem;
    for i in 0..18 {
        let dark = ((bits >> i) & 1) != 0;
        let a = size - 11 + (i % 3);
        let b = i / 3;
        set_func(grid, is_func, size, a, b, dark);
        set_func(grid, is_func, size, b, a, dark);
    }
}

fn draw_function_patterns(version: u8, size: usize, grid: &mut [bool], is_func: &mut [bool]) {
    // Timing patterns
    for i in 0..size {
        let dark = i % 2 == 0;
        set_func(grid, is_func, size, 6, i, dark);
        set_func(grid, is_func, size, i, 6, dark);
    }

    // Three finder patterns + 1-module white separators
    draw_finder_pattern(grid, is_func, size, 3, 3);
    draw_finder_pattern(grid, is_func, size, (size - 4) as isize, 3);
    draw_finder_pattern(grid, is_func, size, 3, (size - 4) as isize);

    // Alignment patterns (skip corners occupied by finder patterns)
    let pos = alignment_positions(version);
    for &cy_u8 in pos {
        let cy = cy_u8 as usize;
        for &cx_u8 in pos {
            let cx = cx_u8 as usize;
            let last = pos[pos.len() - 1] as usize;
            let top_left = cx == 6 && cy == 6;
            let top_right = cx == last && cy == 6;
            let bot_left = cx == 6 && cy == last;
            if !top_left && !top_right && !bot_left {
                draw_alignment_pattern(grid, is_func, size, cx, cy);
            }
        }
    }

    // Reserve format information areas (values written after masking)
    for i in 0..=5 {
        set_func(grid, is_func, size, 8, i, false);
        set_func(grid, is_func, size, i, 8, false);
    }
    set_func(grid, is_func, size, 8, 7, false);
    set_func(grid, is_func, size, 8, 8, false);
    set_func(grid, is_func, size, 7, 8, false);
    for i in 0..8 {
        set_func(grid, is_func, size, size - 1 - i, 8, false);
    }
    for i in 0..7 {
        set_func(grid, is_func, size, 8, size - 1 - i, false);
    }
    // Always-dark module at (8, 4*version + 9) = (8, size - 8)
    set_func(grid, is_func, size, 8, size - 8, true);

    // Version information for V7..=10
    draw_version_info(version, size, grid, is_func);
}

fn draw_codewords(codewords: &[u8], size: usize, grid: &mut [bool], is_func: &[bool]) {
    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut right = (size as isize) - 1;
    let mut upward = true;

    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for col_off in 0..2 {
                let x = (right - col_off) as usize;
                let idx = y * size + x;
                if !is_func[idx] {
                    let dark = if bit_idx < total_bits {
                        let byte = codewords[bit_idx / 8];
                        let shift = 7 - (bit_idx % 8);
                        ((byte >> shift) & 1) != 0
                    } else {
                        false
                    };
                    grid[idx] = dark;
                    bit_idx += 1;
                }
            }
        }
        upward = !upward;
        right -= 2;
    }
}

fn mask_condition(mask: u8, x: usize, y: usize) -> bool {
    match mask {
        0 => (x + y) % 2 == 0,
        1 => y % 2 == 0,
        2 => x % 3 == 0,
        3 => (x + y) % 3 == 0,
        4 => (y / 2 + x / 3) % 2 == 0,
        5 => ((x * y) % 2) + ((x * y) % 3) == 0,
        6 => (((x * y) % 2) + ((x * y) % 3)) % 2 == 0,
        _ => (((x + y) % 2) + ((x * y) % 3)) % 2 == 0,
    }
}

fn apply_mask(mask: u8, size: usize, grid: &mut [bool], is_func: &[bool]) {
    for y in 0..size {
        for x in 0..size {
            let idx = y * size + x;
            if !is_func[idx] && mask_condition(mask, x, y) {
                grid[idx] = !grid[idx];
            }
        }
    }
}

fn draw_format_bits(mask: u8, size: usize, grid: &mut [bool]) {
    // ECC Level L = 0b01
    let data = (0b01u32 << 3) | (mask as u32 & 0x07);
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    let bits = ((data << 10) | rem) ^ 0x5412;

    // Copy 1: around top-left finder
    for i in 0..=5 {
        grid[8 * size + i] = ((bits >> (14 - i)) & 1) != 0;
    }
    grid[8 * size + 7] = ((bits >> 8) & 1) != 0;
    grid[8 * size + 8] = ((bits >> 7) & 1) != 0;
    grid[7 * size + 8] = ((bits >> 6) & 1) != 0;
    for i in 0..=5 {
        grid[(5 - i) * size + 8] = ((bits >> (5 - i)) & 1) != 0;
    }

    // Copy 2: bottom-left (bits 14..=8) and top-right (bits 7..=0)
    for i in 0..7 {
        grid[(size - 1 - i) * size + 8] = ((bits >> (14 - i)) & 1) != 0;
    }
    for i in 0..8 {
        grid[8 * size + (size - 8 + i)] = ((bits >> (7 - i)) & 1) != 0;
    }
}

fn compute_penalty(grid: &[bool], size: usize) -> u32 {
    let mut penalty = 0u32;

    // Rule 1: runs of 5+ same-colored modules in rows and columns
    for y in 0..size {
        let mut run_color = grid[y * size];
        let mut run_len = 1u32;
        for x in 1..size {
            let c = grid[y * size + x];
            if c == run_color {
                run_len += 1;
                if run_len == 5 {
                    penalty += 3;
                } else if run_len > 5 {
                    penalty += 1;
                }
            } else {
                run_color = c;
                run_len = 1;
            }
        }
    }
    for x in 0..size {
        let mut run_color = grid[x];
        let mut run_len = 1u32;
        for y in 1..size {
            let c = grid[y * size + x];
            if c == run_color {
                run_len += 1;
                if run_len == 5 {
                    penalty += 3;
                } else if run_len > 5 {
                    penalty += 1;
                }
            } else {
                run_color = c;
                run_len = 1;
            }
        }
    }

    // Rule 2: 2x2 blocks of same color
    for y in 0..size - 1 {
        for x in 0..size - 1 {
            let c = grid[y * size + x];
            if c == grid[y * size + x + 1]
                && c == grid[(y + 1) * size + x]
                && c == grid[(y + 1) * size + x + 1]
            {
                penalty += 3;
            }
        }
    }

    // Rule 3: finder-like 1:1:3:1:1 patterns with 4 light modules on either side
    let pat1 = [true, false, true, true, true, false, true, false, false, false, false];
    let pat2 = [false, false, false, false, true, false, true, true, true, false, true];
    for y in 0..size {
        for x in 0..=size.saturating_sub(11) {
            let mut m1 = true;
            let mut m2 = true;
            for k in 0..11 {
                let c = grid[y * size + x + k];
                if c != pat1[k] {
                    m1 = false;
                }
                if c != pat2[k] {
                    m2 = false;
                }
            }
            if m1 || m2 {
                penalty += 40;
            }
        }
    }
    for x in 0..size {
        for y in 0..=size.saturating_sub(11) {
            let mut m1 = true;
            let mut m2 = true;
            for k in 0..11 {
                let c = grid[(y + k) * size + x];
                if c != pat1[k] {
                    m1 = false;
                }
                if c != pat2[k] {
                    m2 = false;
                }
            }
            if m1 || m2 {
                penalty += 40;
            }
        }
    }

    // Rule 4: balance of dark modules
    let dark_count = grid.iter().filter(|&&b| b).count() as i32;
    let total = (size * size) as i32;
    let pct_diff = ((dark_count * 20 - total * 10).abs() / total) as u32;
    penalty += pct_diff * 10;

    penalty
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_finder_at(qr: &QrCode, ox: usize, oy: usize) {
        for dy in 0..7 {
            for dx in 0..7 {
                let expected = dy == 0
                    || dy == 6
                    || dx == 0
                    || dx == 6
                    || ((2..=4).contains(&dx) && (2..=4).contains(&dy));
                assert_eq!(
                    qr.get(ox + dx, oy + dy),
                    expected,
                    "Finder mismatch at ({}, {})",
                    ox + dx,
                    oy + dy
                );
            }
        }
    }

    #[test]
    fn test_qr_versions_sizes_and_finder_patterns() {
        assert_eq!(std::mem::size_of::<VersionSpec>(), 10);

        // V1 (21x21)
        let qr1 = QrCode::encode("https://sp.co/1").unwrap();
        assert_eq!(qr1.size, 21);
        assert_eq!(qr1.modules.len(), 21 * 21);
        assert_finder_at(&qr1, 0, 0);
        assert_finder_at(&qr1, 14, 0);
        assert_finder_at(&qr1, 0, 14);
        assert!(qr1.get(8, 21 - 8)); // dark module

        // Spotify OAuth / Jam URL (~85 bytes -> V5 = 37x37)
        let url = "https://accounts.spotify.com/authorize?client_id=abc123&response_type=code&scope=user";
        let qr5 = QrCode::encode(url).unwrap();
        assert_eq!(qr5.size, 37);
        assert_finder_at(&qr5, 0, 0);
        assert_finder_at(&qr5, 30, 0);
        assert_finder_at(&qr5, 0, 30);

        // Max V10-L capacity (271 bytes -> 57x57)
        let max_payload = "a".repeat(271);
        let qr10 = QrCode::encode(&max_payload).unwrap();
        assert_eq!(qr10.size, 57);
        assert_eq!(qr10.modules.len(), 57 * 57);
        assert_finder_at(&qr10, 0, 0);
        assert_finder_at(&qr10, 50, 0);
        assert_finder_at(&qr10, 0, 50);

        // Over capacity fails cleanly
        let too_long = "a".repeat(272);
        assert!(QrCode::encode(&too_long).is_err());
    }
}
