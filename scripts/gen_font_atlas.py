#!/usr/bin/env python3
import glob, os
from PIL import Image, ImageDraw, ImageFont

def find_font(candidates):
    for name in candidates:
        for pat in [f"/usr/share/fonts/**/{name}", f"/usr/local/share/fonts/**/{name}"]:
            hits = glob.glob(pat, recursive=True)
            if hits:
                return hits[0]
    raise FileNotFoundError(f"None of fonts found: {candidates}")

REG_PATH = find_font(["Roboto-Regular.ttf", "DejaVuSans.ttf", "LiberationSans-Regular.ttf"])
BOLD_PATH = find_font(["Roboto-Bold.ttf", "DejaVuSans-Bold.ttf", "LiberationSans-Bold.ttf"])

CHARS = (
    [chr(c) for c in range(32, 127)]
    + [chr(c) for c in range(0x0410, 0x0450)]
    + [
        "Ё", "ё", "І", "і", "Ї", "ї", "Є", "є", "Ґ", "ґ", "Ў", "ў",
        "•", "—", "–", "−", "…", "«", "»", "‹", "›", "“", "”", "„", "‘", "’",
        "←", "→", "◄", "►", "№", "✓", "×", "·", "₽", "€", "°", "♪", "♫",
    ]
)

FONT_SIZE = 54
ATLAS_W = 1024
PAD = 3

def build_atlas():
    font_reg = ImageFont.truetype(REG_PATH, FONT_SIZE)
    font_bold = ImageFont.truetype(BOLD_PATH, FONT_SIZE)
    glyphs, items = [], []
    x, y, row_h = PAD, PAD, 0
    for bold, font in [(0, font_reg), (1, font_bold)]:
        for ch in CHARS:
            bbox = font.getbbox(ch)
            adv = font.getlength(ch)
            if bbox is None or bbox[2] <= bbox[0] or bbox[3] <= bbox[1]:
                items.append((ord(ch), bold, None, 0, 0, 0, 0, adv))
                continue
            gw, gh = bbox[2] - bbox[0], bbox[3] - bbox[1]
            img = Image.new("L", (gw + 2, gh + 2), 0)
            ImageDraw.Draw(img).text((1 - bbox[0], 1 - bbox[1]), ch, font=font, fill=255)
            bw, bh = img.size
            if x + bw + PAD > ATLAS_W:
                x = PAD; y += row_h + PAD; row_h = 0
            items.append((ord(ch), bold, img, x, y, bbox[0] - 1, bbox[1] - 1, adv))
            x += bw + PAD; row_h = max(row_h, bh)
    atlas_h = 1
    while atlas_h < y + row_h + PAD:
        atlas_h *= 2
    atlas = Image.new("L", (ATLAS_W, atlas_h), 0)
    for cp, bold, img, gx, gy, xoff, yoff, adv in items:
        if img is not None:
            atlas.paste(img, (gx, gy))
            gw, gh = img.size
        else:
            gw, gh = 0, 0
        glyphs.append((cp, bold, gx, gy, gw, gh, xoff, yoff, int(round(adv * 16))))
    raw = atlas.tobytes()
    rle = bytearray()
    i, n = 0, len(raw)
    while i < n:
        val = raw[i]; run = 1
        while i + run < n and raw[i + run] == val and run < 255:
            run += 1
        rle.append(run); rle.append(val); i += run
    os.makedirs("crates/spotirust-ui/src", exist_ok=True)
    with open("crates/spotirust-ui/src/font_atlas.rs", "w", encoding="utf-8") as f:
        f.write(f"pub const ATLAS_W: u32 = {ATLAS_W};\npub const ATLAS_H: u32 = {atlas_h};\npub const BAKED_SIZE: f32 = {FONT_SIZE}.0;\n")
        f.write("#[derive(Debug, Clone, Copy)]\npub struct GlyphMetric { pub cp: u32, pub bold: bool, pub x: u16, pub y: u16, pub w: u16, pub h: u16, pub xoff: i16, pub yoff: i16, pub adv_16: u16 }\n")
        glyphs.sort(key=lambda g: (g[1], g[0]))
        f.write("pub const GLYPHS: &[GlyphMetric] = &[\n")
        for cp, bold, gx, gy, gw, gh, xoff, yoff, adv16 in glyphs:
            f.write(f"    GlyphMetric {{ cp: {cp}, bold: {'true' if bold else 'false'}, x: {gx}, y: {gy}, w: {gw}, h: {gh}, xoff: {xoff}, yoff: {yoff}, adv_16: {adv16} }},\n")
        f.write("];\n")
        f.write("pub fn find_glyph(ch: char, bold: bool) -> Option<&'static GlyphMetric> { let cp = ch as u32; GLYPHS.binary_search_by_key(&(bold, cp), |g| (g.bold, g.cp)).ok().or_else(|| GLYPHS.binary_search_by_key(&(!bold, cp), |g| (g.bold, g.cp)).ok()).map(|i| &GLYPHS[i]) }\n")
        f.write("pub fn measure_text(text: &str, size: f32, bold: bool) -> f32 { let s = size / BAKED_SIZE; text.chars().map(|c| find_glyph(c, bold).map(|g| (g.adv_16 as f32 / 16.0) * s).unwrap_or(size * 0.5)).sum() }\n")
        f.write("pub fn decode_atlas_alpha() -> Vec<u8> { let mut out = Vec::with_capacity((ATLAS_W * ATLAS_H) as usize); let mut i = 0; while i + 1 < ATLAS_RLE.len() { out.resize(out.len() + ATLAS_RLE[i] as usize, ATLAS_RLE[i+1]); i += 2; } out }\n")
        f.write("static ATLAS_RLE: &[u8] = &[\n")
        for idx in range(0, len(rle), 24):
            f.write("    " + ",".join(str(b) for b in rle[idx:idx+24]) + ",\n")
        f.write("];\n")
    print(f"Generated crates/spotirust-ui/src/font_atlas.rs ({ATLAS_W}x{atlas_h}, {len(glyphs)} glyphs, {len(rle)} RLE bytes)")

if __name__ == "__main__":
    build_atlas()
