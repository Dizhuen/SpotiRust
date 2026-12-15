#!/usr/bin/env python3
"""Generates transparent-background SpotiRust app icons (80x80, 130x130) and 1080p splash screen."""
import math
import os
import sys
import cairo
from PIL import Image


def render_spotirust_emblem(ctx, cx, cy, outer_r):
    """
    Distinctive SpotiRust emblem:
    - Transparent background outside the emblem (for icon.png & largeIcon.png)
    - Machined Rust-copper 12-tooth gear halo around the outer rim (signature Rust identity)
    - Crisp dark bevel ring separating the gear from the Spotify green disc
    - Vibrant Spotify-green radial gradient disc (#24E068 -> #169C46)
    - 3 iconic curved Spotify sound waves with subtle depth
    """
    # 1. Machined Rust gear outer halo (12 rounded teeth)
    teeth = 12
    gear_outer = outer_r * 0.99
    gear_valley = outer_r * 0.87
    ctx.save()
    ctx.new_path()
    steps = teeth * 16
    for i in range(steps + 1):
        theta = (i / steps) * 2.0 * math.pi - math.pi / 2.0
        # Smooth trapezoidal gear tooth profile
        wave = math.cos(teeth * theta)
        tooth_t = max(0.0, min(1.0, (wave + 0.18) * 2.2))
        tooth_t = tooth_t * tooth_t * (3.0 - 2.0 * tooth_t)
        rad = gear_valley + (gear_outer - gear_valley) * tooth_t
        px = cx + math.cos(theta) * rad
        py = cy + math.sin(theta) * rad
        if i == 0:
            ctx.move_to(px, py)
        else:
            ctx.line_to(px, py)
    ctx.close_path()

    gear_grad = cairo.LinearGradient(cx - outer_r, cy - outer_r, cx + outer_r, cy + outer_r)
    gear_grad.add_color_stop_rgba(0.0, 0.96, 0.52, 0.28, 1.0)   # bright Rust copper
    gear_grad.add_color_stop_rgba(0.55, 0.84, 0.30, 0.18, 1.0)  # deep Rust orange
    gear_grad.add_color_stop_rgba(1.0, 0.62, 0.19, 0.12, 1.0)   # dark metallic rust
    ctx.set_source(gear_grad)
    ctx.fill()
    ctx.restore()

    # 2. Dark inner bevel ring (clean visual separation)
    bevel_r = outer_r * 0.81
    ctx.save()
    ctx.arc(cx, cy, bevel_r, 0, 2.0 * math.pi)
    ctx.set_source_rgba(14 / 255.0, 16 / 255.0, 18 / 255.0, 1.0)
    ctx.fill()
    ctx.restore()

    # 3. Vibrant Spotify-green radial gradient disc
    disc_r = outer_r * 0.74
    ctx.save()
    ctx.arc(cx, cy, disc_r, 0, 2.0 * math.pi)
    disc_grad = cairo.RadialGradient(
        cx - disc_r * 0.28, cy - disc_r * 0.32, disc_r * 0.08,
        cx, cy, disc_r * 1.05,
    )
    disc_grad.add_color_stop_rgba(0.0, 0.18, 0.92, 0.44, 1.0)   # luminous Spotify green
    disc_grad.add_color_stop_rgba(0.65, 0.11, 0.73, 0.33, 1.0)  # classic #1DB954
    disc_grad.add_color_stop_rgba(1.0, 0.07, 0.56, 0.25, 1.0)   # rich emerald edge
    ctx.set_source(disc_grad)
    ctx.fill()

    # Subtle top-left specular sheen
    ctx.arc(cx, cy, disc_r, 0, 2.0 * math.pi)
    ctx.clip()
    sheen = cairo.RadialGradient(
        cx - disc_r * 0.35, cy - disc_r * 0.45, 0.0,
        cx - disc_r * 0.2, cy - disc_r * 0.25, disc_r * 0.85,
    )
    sheen.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.18)
    sheen.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.0)
    ctx.set_source(sheen)
    ctx.paint()
    ctx.restore()

    # 4. Iconic 3 curved Spotify sound waves (slightly tilted like official mark)
    ctx.save()
    ctx.translate(cx, cy)
    ctx.rotate(math.radians(6.5))
    ctx.set_line_cap(cairo.LINE_CAP_ROUND)
    ctx.set_source_rgba(14 / 255.0, 16 / 255.0, 18 / 255.0, 0.96)

    waves = [
        # (vertical_offset_frac, line_width_frac, arc_radius_frac, half_span_rad)
        (-0.24, 0.145, 1.55, 0.44),
        (0.02,  0.125, 1.38, 0.41),
        (0.26,  0.105, 1.22, 0.36),
    ]
    for y_off, lw_frac, ar_frac, span in waves:
        ctx.set_line_width(disc_r * lw_frac)
        arc_r = disc_r * ar_frac
        cy_arc = disc_r * y_off + arc_r
        ctx.arc(0.0, cy_arc, arc_r, -math.pi / 2.0 - span, -math.pi / 2.0 + span)
        ctx.stroke()
    ctx.restore()


def cairo_surface_to_pil_rgba(surf, w, h):
    """Un-premultiplies Cairo ARGB32 (little-endian BGRA) into crisp RGBA PIL Image."""
    buf = bytes(surf.get_data())
    rgba = bytearray(len(buf))
    for i in range(0, len(buf), 4):
        b, g, r, a = buf[i], buf[i + 1], buf[i + 2], buf[i + 3]
        if a == 0:
            rgba[i] = rgba[i + 1] = rgba[i + 2] = rgba[i + 3] = 0
        elif a == 255:
            rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3] = r, g, b, 255
        else:
            rgba[i] = min(255, (r * 255 + (a >> 1)) // a)
            rgba[i + 1] = min(255, (g * 255 + (a >> 1)) // a)
            rgba[i + 2] = min(255, (b * 255 + (a >> 1)) // a)
            rgba[i + 3] = a
    return Image.frombytes("RGBA", (w, h), bytes(rgba))


def render_icon_png(path, w, h, bg_rgba=None):
    # Render at 4x supersampling for razor-sharp edges
    ss = 4 if max(w, h) <= 256 else 1
    sw, sh = w * ss, h * ss
    surf = cairo.ImageSurface(cairo.FORMAT_ARGB32, sw, sh)
    ctx = cairo.Context(surf)
    ctx.set_antialias(cairo.ANTIALIAS_BEST)

    if bg_rgba is not None:
        ctx.set_source_rgba(*bg_rgba)
        ctx.paint()
        outer_r = min(sw, sh) * 0.16
    else:
        # Fully transparent background
        ctx.set_operator(cairo.OPERATOR_CLEAR)
        ctx.paint()
        ctx.set_operator(cairo.OPERATOR_OVER)
        outer_r = min(sw, sh) * 0.46

    render_spotirust_emblem(ctx, sw / 2.0, sh / 2.0, outer_r)
    img = cairo_surface_to_pil_rgba(surf, sw, sh)
    if ss > 1:
        img = img.resize((w, h), Image.Resampling.LANCZOS)
    img.save(path, "PNG")


def main():
    out_dir = sys.argv[1] if len(sys.argv) > 1 else "packaging/webos"
    os.makedirs(out_dir, exist_ok=True)
    render_icon_png(os.path.join(out_dir, "icon.png"), 80, 80, bg_rgba=None)
    render_icon_png(os.path.join(out_dir, "largeIcon.png"), 130, 130, bg_rgba=None)
    render_icon_png(
        os.path.join(out_dir, "splash.png"),
        1920,
        1080,
        bg_rgba=(14 / 255.0, 14 / 255.0, 18 / 255.0, 1.0),
    )
    print(f"Generated transparent icon.png (80x80), largeIcon.png (130x130), splash.png (1920x1080) in {out_dir}")


if __name__ == "__main__":
    main()
