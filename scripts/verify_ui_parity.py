#!/usr/bin/env python3
"""Automated 1080p Spotifast-TV visual parity audit for SpotiRust screens."""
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
            r += cr
            g += cg
            b += cb
            lum = 0.2126 * cr + 0.7152 * cg + 0.0722 * cb
            if lum > 200:
                white += 1
            if lum > 130:
                bright += 1
            if lum < 45:
                dark += 1
            if cg > 130 and cg > cr + 45 and cg > cb + 35:
                green += 1
    return {
        "mean": (r / total, g / total, b / total),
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

    # 2. Home screen parity (Spotifast-TV: left sidebar, bottom player bar, 2x4 shortcuts, 5-card shelf)
    if "01_home.png" in imgs:
        im = imgs["01_home.png"]
        sidebar = region_stats(im, 0, 0, 328, 960)
        check("home_spotifast_sidebar_present",
              sidebar["dark_ratio"] > 0.75 and sidebar["bright_ratio"] > 0.015 and sidebar["green_ratio"] > 0.002,
              f"dark={sidebar['dark_ratio']:.2f}, bright={sidebar['bright_ratio']:.3f}, green={sidebar['green_ratio']:.4f}")
        pbar = region_stats(im, 0, 964, 1920, 1080)
        check("home_spotifast_player_bar_present",
              pbar["dark_ratio"] > 0.70 and pbar["bright_ratio"] > 0.02 and pbar["green_ratio"] > 0.002,
              f"dark={pbar['dark_ratio']:.2f}, bright={pbar['bright_ratio']:.3f}, green={pbar['green_ratio']:.4f}")
        shortcuts = region_stats(im, 360, 100, 1884, 305)
        check("home_shortcuts_grid_populated", shortcuts["bright_ratio"] > 0.04, f"bright={shortcuts['bright_ratio']:.3f}")
        focus_card = region_stats(im, 354, 96, 735, 198)
        check("home_focus_ring_white", focus_card["white_ratio"] > 0.015, f"white={focus_card['white_ratio']:.3f}")
        shelf = region_stats(im, 360, 385, 1884, 765)
        check("home_made_for_you_shelf", shelf["bright_ratio"] > 0.06, f"bright={shelf['bright_ratio']:.3f}")
        shelf_right = region_stats(im, 1580, 390, 1880, 755)
        check("home_shelf_full_width_right", shelf_right["dark_ratio"] < 0.75, f"dark={shelf_right['dark_ratio']:.2f}")

    # 3. Now Playing parity (immersive fullscreen: no sidebar, no bottom player bar, large 320px cover)
    if "02_now_playing.png" in imgs:
        im = imgs["02_now_playing.png"]
        top_center = region_stats(im, 640, 20, 1280, 100)
        check("now_playing_immersive_no_nav", top_center["white_ratio"] < 0.005,
              f"white={top_center['white_ratio']:.4f}")
        art = region_stats(im, 144, 168, 624, 648)
        check("now_playing_artwork_rendered", art["dark_ratio"] < 0.85, f"dark={art['dark_ratio']:.2f}")
        controls = region_stats(im, 140, 760, 1780, 960)
        check("now_playing_controls_and_green", controls["green_ratio"] > 0.002 and controls["white_ratio"] > 0.015,
              f"green={controls['green_ratio']:.4f}, white={controls['white_ratio']:.3f}")

    # 4. Synced Lyrics parity (fullscreen dynamic backdrop without sidebar/player bar)
    if "03_lyrics.png" in imgs:
        im = imgs["03_lyrics.png"]
        top_center = region_stats(im, 640, 20, 1280, 95)
        check("lyrics_no_top_navbar", top_center["white_ratio"] < 0.005,
              f"white={top_center['white_ratio']:.4f}")
        lyr = region_stats(im, 170, 180, 1740, 920)
        check("lyrics_text_legible", lyr["white_ratio"] > 0.015 and lyr["dark_ratio"] > 0.45,
              f"white={lyr['white_ratio']:.3f}, dark={lyr['dark_ratio']:.2f}")

    # 5. Queue parity (sidebar + player bar + left cover + right queue panel)
    if "04_queue.png" in imgs:
        im = imgs["04_queue.png"]
        right_panel = region_stats(im, 882, 33, 1884, 930)
        check("queue_right_panel_present", right_panel["dark_ratio"] > 0.55 and right_panel["bright_ratio"] > 0.02,
              f"dark={right_panel['dark_ratio']:.2f}, bright={right_panel['bright_ratio']:.3f}")

    # 6. Library parity (sidebar + top tabs + 4-col square cards)
    if "05_library.png" in imgs:
        im = imgs["05_library.png"]
        grid = region_stats(im, 360, 165, 1884, 945)
        check("library_content_visible", grid["bright_ratio"] > 0.04, f"bright={grid['bright_ratio']:.3f}")

    # 7. Search parity (sidebar + compact keyboard + filter pills + results)
    if "06_search.png" in imgs:
        im = imgs["06_search.png"]
        kb = region_stats(im, 360, 125, 1015, 760)
        pills = region_stats(im, 1050, 38, 1884, 95)
        res = region_stats(im, 1050, 165, 1884, 890)
        check("search_keyboard_visible", kb["bright_ratio"] > 0.025, f"bright={kb['bright_ratio']:.3f}")
        check("search_filter_pills_visible", pills["white_ratio"] > 0.03, f"white={pills['white_ratio']:.3f}")
        check("search_results_visible", res["bright_ratio"] > 0.03, f"bright={res['bright_ratio']:.3f}")

    # 8. Radio parity (sidebar + header + tracks)
    if "07_radio.png" in imgs:
        im = imgs["07_radio.png"]
        body = region_stats(im, 360, 40, 1884, 940)
        check("radio_station_visible", body["bright_ratio"] > 0.04, f"bright={body['bright_ratio']:.3f}")

    # 9. Jam parity (sidebar + high-contrast white QR box on right)
    if "08_jam.png" in imgs:
        im = imgs["08_jam.png"]
        qr = region_stats(im, 1305, 222, 1785, 702)
        check("jam_qr_high_contrast", qr["white_ratio"] > 0.25 and qr["dark_ratio"] > 0.15,
              f"white={qr['white_ratio']:.2f}, dark={qr['dark_ratio']:.2f}")

    # 10. Connect Devices parity
    if "09_devices.png" in imgs:
        im = imgs["09_devices.png"]
        dev = region_stats(im, 360, 150, 1884, 880)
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
