#!/usr/bin/env python3
"""Generates a crisp 48x48 Cairo vector RLE-compressed alpha icon atlas with Spotify TV parity."""
import math
import os
import cairo
from PIL import Image

ICON_SIZE = 48
ICONS = [
    "home", "search", "library", "play", "pause", "next", "prev",
    "shuffle", "repeat", "heart", "heart_filled", "lyrics", "queue",
    "radio", "jam", "devices", "volume", "settings", "back", "check",
    "repeat_one", "crossfade",
]


def draw_icon(name):
    # Supersample 4x with Cairo vector paths for razor-sharp antialiasing
    S = ICON_SIZE * 4
    surf = cairo.ImageSurface(cairo.FORMAT_A8, S, S)
    c = cairo.Context(surf)
    c.set_antialias(cairo.ANTIALIAS_BEST)
    c.set_source_rgba(1.0, 1.0, 1.0, 1.0)
    c.set_line_cap(cairo.LINE_CAP_ROUND)
    c.set_line_join(cairo.LINE_JOIN_ROUND)
    lw = S * 0.082

    if name == "home":
        # Spotify TV rounded house with soft roof peak and door cutout
        c.move_to(S * 0.50, S * 0.13)
        c.line_to(S * 0.86, S * 0.42)
        c.curve_to(S * 0.88, S * 0.44, S * 0.88, S * 0.46, S * 0.88, S * 0.49)
        c.line_to(S * 0.88, S * 0.82)
        c.curve_to(S * 0.88, S * 0.86, S * 0.85, S * 0.88, S * 0.81, S * 0.88)
        c.line_to(S * 0.62, S * 0.88)
        c.line_to(S * 0.62, S * 0.60)
        c.curve_to(S * 0.62, S * 0.56, S * 0.59, S * 0.54, S * 0.55, S * 0.54)
        c.line_to(S * 0.45, S * 0.54)
        c.curve_to(S * 0.41, S * 0.54, S * 0.38, S * 0.56, S * 0.38, S * 0.60)
        c.line_to(S * 0.38, S * 0.88)
        c.line_to(S * 0.19, S * 0.88)
        c.curve_to(S * 0.15, S * 0.88, S * 0.12, S * 0.86, S * 0.12, S * 0.82)
        c.line_to(S * 0.12, S * 0.49)
        c.curve_to(S * 0.12, S * 0.46, S * 0.12, S * 0.44, S * 0.14, S * 0.42)
        c.close_path()
        c.fill()

    elif name == "search":
        c.set_line_width(lw * 1.1)
        c.arc(S * 0.44, S * 0.44, S * 0.27, 0, 2 * math.pi)
        c.stroke()
        c.set_line_width(lw * 1.25)
        c.move_to(S * 0.64, S * 0.64)
        c.line_to(S * 0.86, S * 0.86)
        c.stroke()

    elif name == "library":
        # Official Spotify Library: 2 vertical rounded bars + 1 angled leaning book
        c.set_line_width(lw * 1.15)
        c.move_to(S * 0.20, S * 0.18)
        c.line_to(S * 0.20, S * 0.82)
        c.move_to(S * 0.42, S * 0.18)
        c.line_to(S * 0.42, S * 0.82)
        c.move_to(S * 0.62, S * 0.20)
        c.line_to(S * 0.82, S * 0.82)
        c.stroke()

    elif name == "play":
        # Optically centered rounded triangle
        c.move_to(S * 0.28, S * 0.18)
        c.curve_to(S * 0.28, S * 0.14, S * 0.32, S * 0.13, S * 0.35, S * 0.15)
        c.line_to(S * 0.83, S * 0.47)
        c.curve_to(S * 0.86, S * 0.49, S * 0.86, S * 0.51, S * 0.83, S * 0.53)
        c.line_to(S * 0.35, S * 0.85)
        c.curve_to(S * 0.32, S * 0.87, S * 0.28, S * 0.86, S * 0.28, S * 0.82)
        c.close_path()
        c.fill()

    elif name == "pause":
        for bx in (0.25, 0.59):
            x, y, bw, bh, r = S * bx, S * 0.18, S * 0.16, S * 0.64, S * 0.05
            c.new_sub_path()
            c.arc(x + bw - r, y + r, r, -math.pi / 2, 0)
            c.arc(x + bw - r, y + bh - r, r, 0, math.pi / 2)
            c.arc(x + r, y + bh - r, r, math.pi / 2, math.pi)
            c.arc(x + r, y + r, r, math.pi, 3 * math.pi / 2)
            c.close_path()
            c.fill()

    elif name == "next":
        c.move_to(S * 0.20, S * 0.20)
        c.line_to(S * 0.64, S * 0.50)
        c.line_to(S * 0.20, S * 0.80)
        c.close_path()
        c.fill()
        c.set_line_width(lw * 1.35)
        c.move_to(S * 0.76, S * 0.22)
        c.line_to(S * 0.76, S * 0.78)
        c.stroke()

    elif name == "prev":
        c.set_line_width(lw * 1.35)
        c.move_to(S * 0.24, S * 0.22)
        c.line_to(S * 0.24, S * 0.78)
        c.stroke()
        c.move_to(S * 0.80, S * 0.20)
        c.line_to(S * 0.36, S * 0.50)
        c.line_to(S * 0.80, S * 0.80)
        c.close_path()
        c.fill()

    elif name == "shuffle":
        c.set_line_width(lw)
        # Smooth crossing S-curves
        c.move_to(S * 0.14, S * 0.30)
        c.curve_to(S * 0.42, S * 0.30, S * 0.50, S * 0.70, S * 0.80, S * 0.70)
        c.stroke()
        c.move_to(S * 0.14, S * 0.70)
        c.curve_to(S * 0.42, S * 0.70, S * 0.50, S * 0.30, S * 0.80, S * 0.30)
        c.stroke()
        # Two crisp arrowheads
        for ay in (0.30, 0.70):
            c.move_to(S * 0.72, S * (ay - 0.11))
            c.line_to(S * 0.88, S * ay)
            c.line_to(S * 0.72, S * (ay + 0.11))
            c.close_path()
            c.fill()

    elif name in ("repeat", "repeat_one"):
        c.set_line_width(lw)
        # Top path + arrow right
        c.move_to(S * 0.16, S * 0.46)
        c.line_to(S * 0.16, S * 0.36)
        c.curve_to(S * 0.16, S * 0.27, S * 0.23, S * 0.24, S * 0.32, S * 0.24)
        c.line_to(S * 0.76, S * 0.24)
        c.stroke()
        c.move_to(S * 0.68, S * 0.14)
        c.line_to(S * 0.85, S * 0.24)
        c.line_to(S * 0.68, S * 0.34)
        c.close_path()
        c.fill()
        # Bottom path + arrow left
        c.move_to(S * 0.84, S * 0.54)
        c.line_to(S * 0.84, S * 0.64)
        c.curve_to(S * 0.84, S * 0.73, S * 0.77, S * 0.76, S * 0.68, S * 0.76)
        c.line_to(S * 0.24, S * 0.76)
        c.stroke()
        c.move_to(S * 0.32, S * 0.66)
        c.line_to(S * 0.15, S * 0.76)
        c.line_to(S * 0.32, S * 0.86)
        c.close_path()
        c.fill()
        if name == "repeat_one":
            # Crisp "1" in the center
            c.set_line_width(lw * 0.85)
            c.move_to(S * 0.46, S * 0.43)
            c.line_to(S * 0.51, S * 0.38)
            c.line_to(S * 0.51, S * 0.62)
            c.stroke()

    elif name in ("heart", "heart_filled"):
        # Smooth cubic Bezier Spotify heart
        c.move_to(S * 0.50, S * 0.84)
        c.curve_to(S * 0.46, S * 0.81, S * 0.13, S * 0.58, S * 0.13, S * 0.36)
        c.curve_to(S * 0.13, S * 0.22, S * 0.24, S * 0.14, S * 0.36, S * 0.14)
        c.curve_to(S * 0.43, S * 0.14, S * 0.48, S * 0.19, S * 0.50, S * 0.24)
        c.curve_to(S * 0.52, S * 0.19, S * 0.57, S * 0.14, S * 0.64, S * 0.14)
        c.curve_to(S * 0.76, S * 0.14, S * 0.87, S * 0.22, S * 0.87, S * 0.36)
        c.curve_to(S * 0.87, S * 0.58, S * 0.54, S * 0.81, S * 0.50, S * 0.84)
        c.close_path()
        if name == "heart_filled":
            c.fill()
        else:
            c.set_line_width(lw * 1.05)
            c.stroke()

    elif name == "lyrics":
        # Official Spotify angled microphone icon
        c.set_line_width(lw)
        # Mic head circle
        c.arc(S * 0.62, S * 0.34, S * 0.17, 0, 2 * math.pi)
        c.stroke()
        # Diagonal handle
        c.move_to(S * 0.48, S * 0.48)
        c.line_to(S * 0.24, S * 0.74)
        c.line_to(S * 0.32, S * 0.82)
        c.line_to(S * 0.56, S * 0.56)
        c.close_path()
        c.fill()

    elif name == "queue":
        # Spotify queue: top play triangle + 3 clean rounded bars
        c.set_line_width(lw * 1.05)
        c.move_to(S * 0.16, S * 0.24)
        c.line_to(S * 0.84, S * 0.24)
        c.move_to(S * 0.16, S * 0.50)
        c.line_to(S * 0.84, S * 0.50)
        c.move_to(S * 0.16, S * 0.76)
        c.line_to(S * 0.62, S * 0.76)
        c.stroke()
        c.move_to(S * 0.72, S * 0.66)
        c.line_to(S * 0.88, S * 0.76)
        c.line_to(S * 0.72, S * 0.86)
        c.close_path()
        c.fill()

    elif name == "radio":
        c.arc(S * 0.50, S * 0.50, S * 0.085, 0, 2 * math.pi)
        c.fill()
        c.set_line_width(lw * 0.95)
        for rad in (0.22, 0.35):
            c.new_sub_path()
            c.arc(S * 0.50, S * 0.50, S * rad, math.radians(140), math.radians(220))
            c.stroke()
            c.new_sub_path()
            c.arc(S * 0.50, S * 0.50, S * rad, math.radians(-40), math.radians(40))
            c.stroke()

    elif name == "jam":
        # Two people silhouette with crisp spacing
        c.arc(S * 0.36, S * 0.32, S * 0.12, 0, 2 * math.pi)
        c.fill()
        c.arc(S * 0.66, S * 0.35, S * 0.10, 0, 2 * math.pi)
        c.fill()
        c.arc(S * 0.36, S * 0.82, S * 0.25, math.pi, 2 * math.pi)
        c.fill()
        c.arc(S * 0.66, S * 0.82, S * 0.20, math.pi, 2 * math.pi)
        c.fill()

    elif name == "devices":
        # TV screen + stand + speaker/phone
        c.set_line_width(lw * 0.95)
        x, y, bw, bh, r = S * 0.14, S * 0.18, S * 0.52, S * 0.42, S * 0.05
        c.new_sub_path()
        c.arc(x + bw - r, y + r, r, -math.pi / 2, 0)
        c.arc(x + bw - r, y + bh - r, r, 0, math.pi / 2)
        c.arc(x + r, y + bh - r, r, math.pi / 2, math.pi)
        c.arc(x + r, y + r, r, math.pi, 3 * math.pi / 2)
        c.close_path()
        c.stroke()
        c.move_to(S * 0.28, S * 0.72)
        c.line_to(S * 0.52, S * 0.72)
        c.stroke()
        # Speaker/phone on bottom-right
        px, py, pw, ph, pr = S * 0.64, S * 0.42, S * 0.24, S * 0.42, S * 0.045
        c.new_sub_path()
        c.arc(px + pw - pr, py + pr, pr, -math.pi / 2, 0)
        c.arc(px + pw - pr, py + ph - pr, pr, 0, math.pi / 2)
        c.arc(px + pr, py + ph - pr, pr, math.pi / 2, math.pi)
        c.arc(px + pr, py + pr, pr, math.pi, 3 * math.pi / 2)
        c.close_path()
        c.fill()

    elif name == "volume":
        c.move_to(S * 0.14, S * 0.38)
        c.line_to(S * 0.32, S * 0.38)
        c.line_to(S * 0.52, S * 0.20)
        c.line_to(S * 0.52, S * 0.80)
        c.line_to(S * 0.32, S * 0.62)
        c.line_to(S * 0.14, S * 0.62)
        c.close_path()
        c.fill()
        c.set_line_width(lw * 0.95)
        for rad in (0.18, 0.31):
            c.new_sub_path()
            c.arc(S * 0.54, S * 0.50, S * rad, math.radians(-48), math.radians(48))
            c.stroke()

    elif name == "settings":
        # Crisp 8-tooth settings gear
        c.set_line_width(lw * 1.1)
        c.arc(S * 0.50, S * 0.50, S * 0.20, 0, 2 * math.pi)
        c.stroke()
        for i in range(8):
            ang = i * math.pi / 4.0
            c.move_to(S * (0.50 + math.cos(ang) * 0.24), S * (0.50 + math.sin(ang) * 0.24))
            c.line_to(S * (0.50 + math.cos(ang) * 0.36), S * (0.50 + math.sin(ang) * 0.36))
            c.stroke()

    elif name == "back":
        c.set_line_width(lw * 1.15)
        c.move_to(S * 0.62, S * 0.20)
        c.line_to(S * 0.32, S * 0.50)
        c.line_to(S * 0.62, S * 0.80)
        c.stroke()

    elif name == "check":
        c.set_line_width(lw * 1.25)
        c.move_to(S * 0.18, S * 0.52)
        c.line_to(S * 0.40, S * 0.74)
        c.line_to(S * 0.82, S * 0.26)
        c.stroke()

    elif name == "crossfade":
        # Overlapping fade-out / fade-in waves (crossfade symbol)
        c.set_line_width(lw * 1.05)
        c.move_to(S * 0.14, S * 0.26)
        c.curve_to(S * 0.42, S * 0.26, S * 0.58, S * 0.74, S * 0.86, S * 0.74)
        c.stroke()
        c.move_to(S * 0.14, S * 0.74)
        c.curve_to(S * 0.42, S * 0.74, S * 0.58, S * 0.26, S * 0.86, S * 0.26)
        c.stroke()

    stride = surf.get_stride()
    raw = bytes(surf.get_data())
    if stride == S:
        img = Image.frombytes("L", (S, S), raw)
    else:
        rows = b"".join(raw[y * stride : y * stride + S] for y in range(S))
        img = Image.frombytes("L", (S, S), rows)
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
        val = raw[i]
        run = 1
        while i + run < n and raw[i + run] == val and run < 255:
            run += 1
        rle.append(run)
        rle.append(val)
        i += run
    os.makedirs("crates/spotirust-ui/src", exist_ok=True)
    with open("crates/spotirust-ui/src/icon_atlas.rs", "w", encoding="utf-8") as f:
        f.write(
            f"pub const ICON_ATLAS_W: u32 = {aw};\n"
            f"pub const ICON_ATLAS_H: u32 = {ah};\n"
            f"pub const ICON_CELL: u32 = {ICON_SIZE};\n"
        )
        f.write("#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n#[repr(usize)]\npub enum IconId {\n")
        for name in ICONS:
            variant = "".join(p.capitalize() for p in name.split("_"))
            f.write(f"    {variant},\n")
        f.write("}\n")
        f.write(
            "impl IconId {\n"
            "    pub fn rect(self) -> (u32, u32, u32, u32) {\n"
            "        let idx = self as u32;\n"
            "        let cols = ICON_ATLAS_W / ICON_CELL;\n"
            "        ((idx % cols) * ICON_CELL, (idx / cols) * ICON_CELL, ICON_CELL, ICON_CELL)\n"
            "    }\n"
            "}\n"
        )
        f.write(
            "pub fn decode_icon_atlas() -> Vec<u8> {\n"
            "    let mut out = Vec::with_capacity((ICON_ATLAS_W * ICON_ATLAS_H) as usize);\n"
            "    let mut i = 0;\n"
            "    while i + 1 < ICON_RLE.len() {\n"
            "        out.resize(out.len() + ICON_RLE[i] as usize, ICON_RLE[i + 1]);\n"
            "        i += 2;\n"
            "    }\n"
            "    out\n"
            "}\n"
        )
        f.write("static ICON_RLE: &[u8] = &[\n")
        for idx in range(0, len(rle), 24):
            f.write("    " + ",".join(str(b) for b in rle[idx : idx + 24]) + ",\n")
        f.write("];\n")
    print(f"Generated crates/spotirust-ui/src/icon_atlas.rs ({aw}x{ah}, {len(ICONS)} icons, {len(rle)} RLE bytes)")


if __name__ == "__main__":
    build_icons()
