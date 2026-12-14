#!/usr/bin/env python3
"""Automated 1080p Spotify TV visual parity audit for all 11 SpotiRust screens."""
import os
import sys
from PIL import Image

EXPECTED_SCREENS = [
    "01_home.png",
    "02_collection_detail.png",
    "03_now_playing.png",
    "04_lyrics.png",
    "05_queue.png",
    "06_library.png",
    "07_search.png",
    "08_devices.png",
    "09_login.png",
    "10_radio.png",
    "11_jam.png",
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

    # 1. Presence & 1920x1080 resolution check for all 11 screens
    imgs = {}
    for fname in EXPECTED_SCREENS:
        p = os.path.join(d, fname)
        exists = os.path.isfile(p)
        check(f"exists:{fname}", exists, p)
        if exists:
            im = Image.open(p).convert("RGB")
            imgs[fname] = im
            check(f"res_1080p:{fname}", im.size == (1920, 1080), f"{im.size}")

    # 2. Home screen (collapsible left rail, top-right Now Playing pill, 2x4 shortcuts, shelves)
    if "01_home.png" in imgs:
        im = imgs["01_home.png"]
        rail = region_stats(im, 0, 0, 120, 1080)
        check(
            "home_left_rail_present",
            rail["dark_ratio"] > 0.85 and rail["green_ratio"] > 0.001,
            f"dark={rail['dark_ratio']:.2f}, green={rail['green_ratio']:.4f}",
        )
        np_pill = region_stats(im, 1280, 20, 1890, 115)
        check(
            "home_top_now_playing_pill",
            np_pill["bright_ratio"] > 0.015 and np_pill["green_ratio"] > 0.002,
            f"bright={np_pill['bright_ratio']:.3f}, green={np_pill['green_ratio']:.4f}",
        )
        shortcuts = region_stats(im, 140, 120, 1880, 380)
        check(
            "home_shortcuts_grid_populated",
            shortcuts["bright_ratio"] > 0.015 and shortcuts["white_ratio"] > 0.008,
            f"bright={shortcuts['bright_ratio']:.3f}, white={shortcuts['white_ratio']:.3f}",
        )
        shelves = region_stats(im, 140, 410, 1880, 1050)
        check(
            "home_shelves_populated",
            shelves["bright_ratio"] > 0.015 and shelves["dark_ratio"] < 0.85,
            f"bright={shelves['bright_ratio']:.3f}, dark={shelves['dark_ratio']:.2f}",
        )

    # 3. Collection Detail (hero header with green Play CTA + track list)
    if "02_collection_detail.png" in imgs:
        im = imgs["02_collection_detail.png"]
        hero = region_stats(im, 140, 100, 1880, 440)
        check(
            "collection_detail_hero_and_play_cta",
            hero["bright_ratio"] > 0.01 and hero["green_ratio"] > 0.003,
            f"bright={hero['bright_ratio']:.3f}, green={hero['green_ratio']:.4f}",
        )
        rows = region_stats(im, 140, 450, 1880, 1040)
        check(
            "collection_detail_tracks_visible",
            rows["bright_ratio"] > 0.004,
            f"bright={rows['bright_ratio']:.3f}",
        )

    # 4. Now Playing (immersive fullscreen: no top nav, large cover, 5 transport controls + 4 pills)
    if "03_now_playing.png" in imgs:
        im = imgs["03_now_playing.png"]
        top_center = region_stats(im, 640, 15, 1280, 95)
        check(
            "now_playing_immersive_no_nav",
            top_center["white_ratio"] < 0.005,
            f"white={top_center['white_ratio']:.4f}",
        )
        art = region_stats(im, 140, 120, 740, 720)
        check(
            "now_playing_artwork_rendered",
            art["dark_ratio"] < 0.85,
            f"dark={art['dark_ratio']:.2f}",
        )
        controls = region_stats(im, 140, 730, 1780, 1040)
        check(
            "now_playing_controls_and_green",
            controls["green_ratio"] > 0.001 and controls["white_ratio"] > 0.01,
            f"green={controls['green_ratio']:.4f}, white={controls['white_ratio']:.3f}",
        )

    # 5. Synced Lyrics (fullscreen dynamic backdrop without top nav)
    if "04_lyrics.png" in imgs:
        im = imgs["04_lyrics.png"]
        top_center = region_stats(im, 640, 15, 1280, 95)
        check(
            "lyrics_no_top_navbar",
            top_center["white_ratio"] < 0.005,
            f"white={top_center['white_ratio']:.4f}",
        )
        lyr = region_stats(im, 160, 160, 1760, 960)
        check(
            "lyrics_text_legible",
            lyr["white_ratio"] > 0.01 and lyr["dark_ratio"] > 0.45,
            f"white={lyr['white_ratio']:.3f}, dark={lyr['dark_ratio']:.2f}",
        )

    # 6. Queue
    if "05_queue.png" in imgs:
        im = imgs["05_queue.png"]
        body = region_stats(im, 140, 120, 1880, 1040)
        check(
            "queue_panel_present",
            body["dark_ratio"] > 0.55 and body["bright_ratio"] > 0.008,
            f"dark={body['dark_ratio']:.2f}, bright={body['bright_ratio']:.3f}",
        )

    # 7. Library
    if "06_library.png" in imgs:
        im = imgs["06_library.png"]
        body = region_stats(im, 140, 120, 1880, 1040)
        check(
            "library_content_visible",
            body["bright_ratio"] > 0.005,
            f"bright={body['bright_ratio']:.3f}",
        )

    # 8. Search (compact keyboard on left + results on right)
    if "07_search.png" in imgs:
        im = imgs["07_search.png"]
        kb = region_stats(im, 140, 120, 1020, 900)
        res = region_stats(im, 1020, 120, 1880, 1040)
        check(
            "search_keyboard_visible",
            kb["bright_ratio"] > 0.02 and kb["green_ratio"] > 0.005,
            f"bright={kb['bright_ratio']:.3f}, green={kb['green_ratio']:.4f}",
        )
        check(
            "search_results_visible",
            res["bright_ratio"] > 0.004,
            f"bright={res['bright_ratio']:.3f}",
        )

    # 9. Connect Devices
    if "08_devices.png" in imgs:
        im = imgs["08_devices.png"]
        dev = region_stats(im, 140, 120, 1880, 1040)
        check(
            "devices_list_with_active_green",
            dev["green_ratio"] > 0.001 and dev["bright_ratio"] > 0.01,
            f"green={dev['green_ratio']:.4f}, bright={dev['bright_ratio']:.3f}",
        )

    # 10. Login QR
    if "09_login.png" in imgs:
        im = imgs["09_login.png"]
        qr = region_stats(im, 1050, 160, 1780, 880)
        check(
            "login_qr_scannable_contrast",
            qr["white_ratio"] > 0.20 and qr["dark_ratio"] > 0.15,
            f"white={qr['white_ratio']:.2f}, dark={qr['dark_ratio']:.2f}",
        )

    # 11. Radio
    if "10_radio.png" in imgs:
        im = imgs["10_radio.png"]
        body = region_stats(im, 140, 120, 1880, 1040)
        check(
            "radio_station_visible",
            body["bright_ratio"] > 0.008 and body["green_ratio"] > 0.002,
            f"bright={body['bright_ratio']:.3f}, green={body['green_ratio']:.4f}",
        )

    # 12. Jam QR
    if "11_jam.png" in imgs:
        im = imgs["11_jam.png"]
        qr = region_stats(im, 1180, 160, 1840, 860)
        check(
            "jam_qr_high_contrast",
            qr["white_ratio"] > 0.20 and qr["dark_ratio"] > 0.15,
            f"white={qr['white_ratio']:.2f}, dark={qr['dark_ratio']:.2f}",
        )

    passed = sum(1 for _, ok, _ in checks if ok)
    total = len(checks)
    print(f"\nVisual parity audit: {passed}/{total} checks passed.")
    if passed != total:
        sys.exit(1)


if __name__ == "__main__":
    main()
