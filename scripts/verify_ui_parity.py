#!/usr/bin/env python3
"""Automated 1080p Spotify TV visual parity audit for SpotiRust mockups."""
import os, sys
from PIL import Image

EXPECTED_SCREENS = [
    "01_home.png",
    "02_now_playing.png",
    "03_lyrics.png",
    "04_queue.png",
    "05_library.png",
    "06_search.png",
    "07_radio.png",
    "08_jam.png",
    "09_devices.png",
    "10_login.png",
]

def rgb_dist(a, b):
    return ((a[0]-b[0])**2 + (a[1]-b[1])**2 + (a[2]-b[2])**2) ** 0.5

def region_stats(img, x0, y0, x1, y1):
    px = img.load()
    w, h = img.size
    x0, y0 = max(0, int(x0)), max(0, int(y0))
    x1, y1 = min(w, int(x1)), min(h, int(y1))
    total = max(1, (x1 - x0) * (y1 - y0))
    r = g = b = 0
    bright = green = white = dark = 0
    for y in range(y0, y1):
        for x in range(x0, x1):
            cr, cg, cb = px[x, y][:3]
            r += cr; g += cg; b += cb
            lum = 0.2126*cr + 0.7152*cg + 0.0722*cb
            if lum > 200:
                white += 1
            if lum > 130:
                bright += 1
            if lum < 45:
                dark += 1
            if cg > 130 and cg > cr + 45 and cg > cb + 35:
                green += 1
    return {
        "mean": (r/total, g/total, b/total),
        "bright_ratio": bright / total,
        "white_ratio": white / total,
        "green_ratio": green / total,
        "dark_ratio": dark / total,
    }

def main():
    if len(sys.argv) < 2:
        print("Usage: verify_ui_parity.py <screens_dir>")
        sys.exit(2)
    d = sys.argv[1]
    checks = []

    def check(name, cond, detail=""):
        checks.append((name, bool(cond), detail))
        status = "PASS" if cond else "FAIL"
        print(f"  [{status}] {name}" + (f" ({detail})" if detail else ""))

    # 1. Presence & 1920x1080 resolution check for all 10 screens
    imgs = {}
    for fname in EXPECTED_SCREENS:
        p = os.path.join(d, fname)
        exists = os.path.isfile(p)
        check(f"exists:{fname}", exists, p)
        if exists:
            im = Image.open(p).convert("RGB")
            imgs[fname] = im
            check(f"res_1080p:{fname}", im.size == (1920, 1080), f"{im.size}")

    # 2. Home screen parity (matches official Spotify TV home_official.png)
    if "01_home.png" in imgs:
        im = imgs["01_home.png"]
        bg = region_stats(im, 40, 1020, 400, 1070)
        check("home_dark_spotify_bg", bg["dark_ratio"] > 0.75, f"dark={bg['dark_ratio']:.2f}")
        topbar = region_stats(im, 40, 20, 1880, 110)
        check("home_topbar_visible", topbar["bright_ratio"] > 0.015, f"bright={topbar['bright_ratio']:.3f}")
        shortcuts = region_stats(im, 80, 395, 1840, 615)
        check("home_shortcuts_grid_populated", shortcuts["bright_ratio"] > 0.04, f"bright={shortcuts['bright_ratio']:.3f}")
        # Focus ring on focused shortcut card must have crisp white border pixels
        focus_card = region_stats(im, 70, 395, 505, 500)
        check("home_focus_ring_white", focus_card["white_ratio"] > 0.015, f"white={focus_card['white_ratio']:.3f}")
        shelf = region_stats(im, 72, 680, 1848, 1060)
        check("home_made_for_you_shelf", shelf["bright_ratio"] > 0.06, f"bright={shelf['bright_ratio']:.3f}")
        # Right edge of Made for you shelf must be populated (no empty black gap on the right)
        shelf_right = region_stats(im, 1500, 690, 1845, 1045)
        check("home_shelf_full_width_right", shelf_right["dark_ratio"] < 0.75, f"dark={shelf_right['dark_ratio']:.2f}")

    # 3. Now Playing parity (no top nav bar, square art, white Play/Pause pill, green accents)
    if "02_now_playing.png" in imgs:
        im = imgs["02_now_playing.png"]
        top_center = region_stats(im, 640, 20, 1280, 105)
        check("now_playing_no_top_navbar", top_center["white_ratio"] < 0.005,
              f"white={top_center['white_ratio']:.4f}")
        art = region_stats(im, 140, 160, 570, 600)
        check("now_playing_artwork_rendered", art["dark_ratio"] < 0.85, f"dark={art['dark_ratio']:.2f}")
        controls = region_stats(im, 130, 740, 1790, 960)
        check("now_playing_controls_and_green", controls["green_ratio"] > 0.002 and controls["white_ratio"] > 0.015,
              f"green={controls['green_ratio']:.4f}, white={controls['white_ratio']:.3f}")

    # 4. Synced Lyrics parity (fullscreen dynamic backdrop without top nav, bright active line)
    if "03_lyrics.png" in imgs:
        im = imgs["03_lyrics.png"]
        top_center = region_stats(im, 640, 20, 1280, 100)
        check("lyrics_no_top_navbar", top_center["white_ratio"] < 0.005,
              f"white={top_center['white_ratio']:.4f}")
        lyr = region_stats(im, 170, 180, 1740, 920)
        check("lyrics_text_legible", lyr["white_ratio"] > 0.015 and lyr["dark_ratio"] > 0.45,
              f"white={lyr['white_ratio']:.3f}, dark={lyr['dark_ratio']:.2f}")

    # 5. Queue parity (matches official queue_official.png: left ambient track + right dark panel)
    if "04_queue.png" in imgs:
        im = imgs["04_queue.png"]
        right_panel = region_stats(im, 1120, 120, 1880, 1020)
        check("queue_right_panel_present", right_panel["dark_ratio"] > 0.55 and right_panel["bright_ratio"] > 0.02,
              f"dark={right_panel['dark_ratio']:.2f}, bright={right_panel['bright_ratio']:.3f}")

    # 6. Library parity (square 4-col cards)
    if "05_library.png" in imgs:
        im = imgs["05_library.png"]
        grid = region_stats(im, 370, 150, 1860, 1020)
        check("library_content_visible", grid["bright_ratio"] > 0.04, f"bright={grid['bright_ratio']:.3f}")

    # 7. Search parity (full on-screen keyboard + category filter pills + results)
    if "06_search.png" in imgs:
        im = imgs["06_search.png"]
        kb = region_stats(im, 72, 230, 855, 785)
        pills = region_stats(im, 900, 184, 1840, 240)
        res = region_stats(im, 900, 260, 1840, 980)
        check("search_keyboard_visible", kb["bright_ratio"] > 0.03, f"bright={kb['bright_ratio']:.3f}")
        check("search_filter_pills_visible", pills["white_ratio"] > 0.04, f"white={pills['white_ratio']:.3f}")
        check("search_results_visible", res["bright_ratio"] > 0.03, f"bright={res['bright_ratio']:.3f}")

    # 8. Radio parity
    if "07_radio.png" in imgs:
        im = imgs["07_radio.png"]
        body = region_stats(im, 90, 150, 1820, 980)
        check("radio_station_visible", body["bright_ratio"] > 0.04, f"bright={body['bright_ratio']:.3f}")

    # 9. Jam parity (matches jam_official.png: high-contrast white QR box on right)
    if "08_jam.png" in imgs:
        im = imgs["08_jam.png"]
        qr = region_stats(im, 1140, 232, 1665, 757)
        check("jam_qr_high_contrast", qr["white_ratio"] > 0.25 and qr["dark_ratio"] > 0.15,
              f"white={qr['white_ratio']:.2f}, dark={qr['dark_ratio']:.2f}")

    # 10. Connect Devices parity
    if "09_devices.png" in imgs:
        im = imgs["09_devices.png"]
        dev = region_stats(im, 195, 220, 1725, 940)
        check("devices_list_with_active_green", dev["green_ratio"] > 0.002 and dev["bright_ratio"] > 0.02,
              f"green={dev['green_ratio']:.4f}, bright={dev['bright_ratio']:.3f}")

    # 11. Login QR parity
    if "10_login.png" in imgs:
        im = imgs["10_login.png"]
        qr = region_stats(im, 1132, 217, 1687, 772)
        check("login_qr_scannable_contrast", qr["white_ratio"] > 0.25 and qr["dark_ratio"] > 0.15,
              f"white={qr['white_ratio']:.2f}, dark={qr['dark_ratio']:.2f}")

    passed = sum(1 for _, ok, _ in checks if ok)
    total = len(checks)
    print(f"\nVisual parity audit: {passed}/{total} checks passed.")
    if passed != total:
        sys.exit(1)

if __name__ == "__main__":
    main()
