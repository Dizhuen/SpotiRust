#!/usr/bin/env python3
"""Generates a 48x48 RLE-compressed alpha icon atlas for Spotify TV UI."""
import math, os
from PIL import Image, ImageDraw

ICON_SIZE = 48
ICONS = [
    "home", "search", "library", "play", "pause", "next", "prev",
    "shuffle", "repeat", "heart", "heart_filled", "lyrics", "queue",
    "radio", "jam", "devices", "volume", "settings", "back", "check",
]

def draw_icon(name):
    # Supersample 4x for crisp antialiasing
    S = ICON_SIZE * 4
    img = Image.new("L", (S, S), 0)
    d = ImageDraw.Draw(img)
    w = S // 12

    if name == "home":
        d.polygon([(S*0.5, S*0.14), (S*0.86, S*0.44), (S*0.86, S*0.86), (S*0.60, S*0.86),
                   (S*0.60, S*0.58), (S*0.40, S*0.58), (S*0.40, S*0.86), (S*0.14, S*0.86), (S*0.14, S*0.44)], fill=255)
    elif name == "search":
        d.ellipse([S*0.16, S*0.16, S*0.68, S*0.68], outline=255, width=w)
        d.line([(S*0.60, S*0.60), (S*0.86, S*0.86)], fill=255, width=w+2)
    elif name == "library":
        d.rectangle([S*0.16, S*0.18, S*0.28, S*0.84], fill=255)
        d.rectangle([S*0.38, S*0.18, S*0.50, S*0.84], fill=255)
        d.polygon([(S*0.60, S*0.20), (S*0.72, S*0.18), (S*0.88, S*0.82), (S*0.76, S*0.84)], fill=255)
    elif name == "play":
        d.polygon([(S*0.26, S*0.16), (S*0.84, S*0.50), (S*0.26, S*0.84)], fill=255)
    elif name == "pause":
        d.rectangle([S*0.24, S*0.18, S*0.42, S*0.82], fill=255)
        d.rectangle([S*0.58, S*0.18, S*0.76, S*0.82], fill=255)
    elif name == "next":
        d.polygon([(S*0.18, S*0.20), (S*0.64, S*0.50), (S*0.18, S*0.80)], fill=255)
        d.rectangle([S*0.70, S*0.20, S*0.82, S*0.80], fill=255)
    elif name == "prev":
        d.rectangle([S*0.18, S*0.20, S*0.30, S*0.80], fill=255)
        d.polygon([(S*0.82, S*0.20), (S*0.36, S*0.50), (S*0.82, S*0.80)], fill=255)
    elif name == "shuffle":
        d.line([(S*0.16, S*0.30), (S*0.44, S*0.30), (S*0.62, S*0.70), (S*0.84, S*0.70)], fill=255, width=w)
        d.line([(S*0.16, S*0.70), (S*0.44, S*0.70), (S*0.62, S*0.30), (S*0.84, S*0.30)], fill=255, width=w)
        d.polygon([(S*0.74, S*0.18), (S*0.88, S*0.30), (S*0.74, S*0.42)], fill=255)
        d.polygon([(S*0.74, S*0.58), (S*0.88, S*0.70), (S*0.74, S*0.82)], fill=255)
    elif name == "repeat":
        d.rounded_rectangle([S*0.16, S*0.26, S*0.84, S*0.74], radius=S*0.14, outline=255, width=w)
        d.polygon([(S*0.68, S*0.14), (S*0.84, S*0.26), (S*0.68, S*0.38)], fill=255)
    elif name in ("heart", "heart_filled"):
        fill_c = 255 if name == "heart_filled" else 0
        if name == "heart_filled":
            d.ellipse([S*0.14, S*0.20, S*0.52, S*0.58], fill=255)
            d.ellipse([S*0.48, S*0.20, S*0.86, S*0.58], fill=255)
            d.polygon([(S*0.16, S*0.44), (S*0.84, S*0.44), (S*0.50, S*0.86)], fill=255)
        else:
            d.arc([S*0.14, S*0.20, S*0.52, S*0.58], 160, 360, fill=255, width=w)
            d.arc([S*0.48, S*0.20, S*0.86, S*0.58], 180, 20, fill=255, width=w)
            d.line([(S*0.16, S*0.46), (S*0.50, S*0.84), (S*0.84, S*0.46)], fill=255, width=w)
    elif name == "lyrics":
        d.ellipse([S*0.36, S*0.14, S*0.64, S*0.54], fill=255)
        d.line([(S*0.50, S*0.54), (S*0.50, S*0.84)], fill=255, width=w)
        d.line([(S*0.32, S*0.84), (S*0.68, S*0.84)], fill=255, width=w)
    elif name == "queue":
        for y in (0.24, 0.48, 0.72):
            d.rectangle([S*0.16, S*y, S*0.84, S*(y+0.10)], fill=255)
    elif name == "radio":
        d.ellipse([S*0.42, S*0.42, S*0.58, S*0.58], fill=255)
        for r in (0.24, 0.36):
            d.arc([S*(0.5-r), S*(0.5-r), S*(0.5+r), S*(0.5+r)], 140, 220, fill=255, width=w)
            d.arc([S*(0.5-r), S*(0.5-r), S*(0.5+r), S*(0.5+r)], 320, 40, fill=255, width=w)
    elif name == "jam":
        d.ellipse([S*0.22, S*0.22, S*0.46, S*0.46], fill=255)
        d.ellipse([S*0.54, S*0.22, S*0.78, S*0.46], fill=255)
        d.chord([S*0.12, S*0.52, S*0.56, S*0.92], 180, 360, fill=255)
        d.chord([S*0.44, S*0.52, S*0.88, S*0.92], 180, 360, fill=255)
    elif name == "devices":
        d.rounded_rectangle([S*0.14, S*0.18, S*0.68, S*0.62], radius=S*0.06, outline=255, width=w)
        d.line([(S*0.28, S*0.72), (S*0.54, S*0.72)], fill=255, width=w)
        d.rounded_rectangle([S*0.62, S*0.42, S*0.88, S*0.86], radius=S*0.05, fill=255)
    elif name == "volume":
        d.polygon([(S*0.16, S*0.38), (S*0.34, S*0.38), (S*0.54, S*0.20), (S*0.54, S*0.80), (S*0.34, S*0.62), (S*0.16, S*0.62)], fill=255)
        d.arc([S*0.50, S*0.30, S*0.74, S*0.70], 300, 60, fill=255, width=w)
        d.arc([S*0.56, S*0.18, S*0.88, S*0.82], 300, 60, fill=255, width=w)
    elif name == "settings":
        d.ellipse([S*0.24, S*0.24, S*0.76, S*0.76], outline=255, width=w+4)
        d.ellipse([S*0.40, S*0.40, S*0.60, S*0.60], fill=0)
    elif name == "back":
        d.line([(S*0.78, S*0.50), (S*0.22, S*0.50)], fill=255, width=w)
        d.line([(S*0.46, S*0.24), (S*0.22, S*0.50), (S*0.46, S*0.76)], fill=255, width=w)
    elif name == "check":
        d.line([(S*0.18, S*0.52), (S*0.42, S*0.76), (S*0.84, S*0.26)], fill=255, width=w+2)

    return img.resize((ICON_SIZE, ICON_SIZE), Image.Resampling.LANCZOS)

def build_icons():
    cols = 8
    rows = (len(ICONS) + cols - 1) // cols
    aw = cols * ICON_SIZE
    ah = 1
    while ah < rows * ICON_SIZE:
        ah *= 2
    atlas = Image.new("L", (aw, ah), 0)
    for idx, name in enumerate(ICONS):
        cx = (idx % cols) * ICON_SIZE
        cy = (idx // cols) * ICON_SIZE
        atlas.paste(draw_icon(name), (cx, cy))
    raw = atlas.tobytes()
    rle = bytearray()
    i, n = 0, len(raw)
    while i < n:
        val = raw[i]; run = 1
        while i + run < n and raw[i + run] == val and run < 255:
            run += 1
        rle.append(run); rle.append(val); i += run
    os.makedirs("crates/spotirust-ui/src", exist_ok=True)
    with open("crates/spotirust-ui/src/icon_atlas.rs", "w", encoding="utf-8") as f:
        f.write(f"pub const ICON_ATLAS_W: u32 = {aw};\npub const ICON_ATLAS_H: u32 = {ah};\npub const ICON_CELL: u32 = {ICON_SIZE};\n")
        f.write("#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n#[repr(usize)]\npub enum IconId {\n")
        for name in ICONS:
            variant = "".join(p.capitalize() for p in name.split("_"))
            f.write(f"    {variant},\n")
        f.write("}\n")
        f.write("impl IconId {\n    pub fn rect(self) -> (u32, u32, u32, u32) {\n        let idx = self as u32;\n        let cols = ICON_ATLAS_W / ICON_CELL;\n        ((idx % cols) * ICON_CELL, (idx / cols) * ICON_CELL, ICON_CELL, ICON_CELL)\n    }\n}\n")
        f.write("pub fn decode_icon_atlas() -> Vec<u8> { let mut out = Vec::with_capacity((ICON_ATLAS_W * ICON_ATLAS_H) as usize); let mut i = 0; while i + 1 < ICON_RLE.len() { out.resize(out.len() + ICON_RLE[i] as usize, ICON_RLE[i+1]); i += 2; } out }\n")
        f.write("static ICON_RLE: &[u8] = &[\n")
        for idx in range(0, len(rle), 24):
            f.write("    " + ",".join(str(b) for b in rle[idx:idx+24]) + ",\n")
        f.write("];\n")
    print(f"Generated crates/spotirust-ui/src/icon_atlas.rs ({aw}x{ah}, {len(ICONS)} icons, {len(rle)} RLE bytes)")

if __name__ == "__main__":
    build_icons()
