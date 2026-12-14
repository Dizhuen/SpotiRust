//! Translates `UiState` into `Vec<spotirust_webos::DrawCmd>` in 1280×720 logical
//! coordinates (scaled 1.5× to 1920×1080) using Spotifast-inspired obsidian TV layout
//! and 100% real `DrawCmd::Image` album/playlist artwork emission.

use crate::font_atlas::{find_glyph, BAKED_SIZE};
use crate::icon_atlas::IconId;
use crate::state::{
    FocusZone, LibraryTab, ScreenId, SearchFilter, UiState, SEARCH_KB_DIGITS, SEARCH_KB_ROWS,
    SEARCH_KB_ROWS_RU,
};
use crate::theme::*;
use spotirust_core::i18n::{strings, Lang, Strings};
use spotirust_core::models::{format_duration_ms, ContentKind, RepeatMode};
use spotirust_core::qr::QrCode;
use spotirust_webos::{fallback_glyph_char, DrawCmd, DrawList};

/// Deterministic FNV-1a 64-bit hash matching `fnv1a_64` in `spotirust-app`
/// so `DrawCmd::Image::texture_id` resolves directly to uploaded GLES2 artwork textures.
pub fn artwork_texture_id(url: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in url.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub fn resolve_ui_lang() -> Lang {
    match std::env::var("SPOTIRUST_LANG") {
        Ok(val) if !val.trim().is_empty() => Lang::from_code(&val),
        _ => Lang::En,
    }
}

pub fn build_ui_draw_list(state: &UiState) -> Vec<DrawCmd> {
    build_ui_draw_list_with_lang(state, resolve_ui_lang())
}

pub fn build_ui_draw_list_with_lang(state: &UiState, lang: Lang) -> Vec<DrawCmd> {
    let mut dl = DrawList::new();
    build_ui_draw_list_into_with_lang(state, lang, &mut dl);
    dl.commands
}

pub fn build_ui_draw_list_into(state: &UiState, dl: &mut DrawList) {
    build_ui_draw_list_into_with_lang(state, resolve_ui_lang(), dl);
}

pub fn build_ui_draw_list_into_with_lang(state: &UiState, lang: Lang, dl: &mut DrawList) {
    dl.clear();
    let s = strings(lang);

    // Base #0F1114 Spotifast obsidian background
    push_rect(dl, 0.0, 0.0, LOGICAL_WIDTH, LOGICAL_HEIGHT, 0.0, BG_BASE);

    match state.screen {
        ScreenId::Home => {
            render_home(state, s, lang, dl);
            render_sidebar(state, s, lang, dl);
            render_player_bar(state, s, lang, dl);
        }
        ScreenId::NowPlaying => render_now_playing(state, s, lang, dl),
        ScreenId::Lyrics => render_lyrics(state, s, lang, dl),
        ScreenId::Queue => {
            render_queue(state, s, lang, dl);
            render_sidebar(state, s, lang, dl);
            render_player_bar(state, s, lang, dl);
        }
        ScreenId::Library => {
            render_library(state, s, lang, dl);
            render_sidebar(state, s, lang, dl);
            render_player_bar(state, s, lang, dl);
        }
        ScreenId::Search => {
            render_search(state, s, lang, dl);
            render_sidebar(state, s, lang, dl);
            render_player_bar(state, s, lang, dl);
        }
        ScreenId::Radio => {
            render_radio(state, s, lang, dl);
            render_sidebar(state, s, lang, dl);
            render_player_bar(state, s, lang, dl);
        }
        ScreenId::Jam => {
            render_jam(state, s, lang, dl);
            render_sidebar(state, s, lang, dl);
            render_player_bar(state, s, lang, dl);
        }
        ScreenId::Devices => {
            render_devices(state, s, lang, dl);
            render_sidebar(state, s, lang, dl);
            render_player_bar(state, s, lang, dl);
        }
        ScreenId::Login => render_login(state, s, lang, dl),
    }

    render_status_banner(state, lang, dl);
}

fn push_rect(dl: &mut DrawList, x: f32, y: f32, w: f32, h: f32, radius: f32, color: Rgba) {
    dl.push(DrawCmd::Rect {
        x,
        y,
        w,
        h,
        radius,
        color,
    });
}

fn push_stroke(
    dl: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    width: f32,
    color: Rgba,
) {
    dl.push(DrawCmd::StrokeRect {
        x,
        y,
        w,
        h,
        radius,
        width,
        color,
    });
}

fn push_text(
    dl: &mut DrawList,
    x: f32,
    y: f32,
    size: f32,
    bold: bool,
    color: Rgba,
    text: impl Into<String>,
    max_width: f32,
) {
    dl.push(DrawCmd::Text {
        x,
        y,
        size,
        bold,
        color,
        text: text.into(),
        max_width,
    });
}

fn push_icon(dl: &mut DrawList, x: f32, y: f32, size: f32, color: Rgba, icon: IconId) {
    dl.push(DrawCmd::Icon {
        x,
        y,
        size,
        color,
        icon_idx: icon as usize,
    });
}

fn measure_text_width(text: &str, size: f32, bold: bool) -> f32 {
    if text.is_empty() || size <= 0.0 {
        return 0.0;
    }
    let scale = size / BAKED_SIZE;
    let mut w = 0.0f32;
    for ch in text.chars() {
        let adv = match find_glyph(ch, bold) {
            Some(g) => (g.adv_16 as f32 / 16.0) * scale,
            None => {
                let fb = fallback_glyph_char(ch);
                if fb != ch {
                    match find_glyph(fb, bold) {
                        Some(g) => (g.adv_16 as f32 / 16.0) * scale,
                        None => size * 0.45,
                    }
                } else {
                    size * 0.45
                }
            }
        };
        w += adv;
    }
    w
}

#[allow(clippy::too_many_arguments)]
fn push_text_centered(
    dl: &mut DrawList,
    box_x: f32,
    box_y: f32,
    box_w: f32,
    box_h: f32,
    size: f32,
    bold: bool,
    color: Rgba,
    text: impl Into<String>,
) {
    let s = text.into();
    let tw = measure_text_width(&s, size, bold);
    let max_w = (box_w - 8.0).max(4.0);
    let x = if tw < max_w {
        box_x + (box_w - tw) * 0.5
    } else {
        box_x + 4.0
    };
    let y = box_y + (box_h - size * 1.15) * 0.5;
    push_text(dl, x, y, size, bold, color, s, max_w);
}

#[allow(clippy::too_many_arguments)]
fn push_text_right(
    dl: &mut DrawList,
    right_x: f32,
    y: f32,
    size: f32,
    bold: bool,
    color: Rgba,
    text: impl Into<String>,
    max_width: f32,
) {
    let s = text.into();
    let tw = measure_text_width(&s, size, bold).min(max_width);
    push_text(dl, right_x - tw, y, size, bold, color, s, max_width);
}

fn clamp_u8_add(v: u8, delta: i16) -> u8 {
    (v as i16 + delta).clamp(0, 255) as u8
}

fn non_empty_url(url: &str) -> Option<&str> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// Renders rounded album/playlist artwork:
/// 1. Draws a clean dark/tinted fallback backdrop (or Liked Songs / emblem motif) so
///    there are never black squares while artwork is downloading or offline.
/// 2. Whenever `image_url` is `Some(u)` and non-empty, ALWAYS emits `DrawCmd::Image`
///    with `artwork_texture_id(u)` so `WebOsSurface` draws the real cover texture.
#[allow(clippy::too_many_arguments)]
fn push_cover_art(
    dl: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    rgb: [u8; 3],
    seed: usize,
    emblem: Option<IconId>,
    image_url: Option<&str>,
) {
    let base = [
        clamp_u8_add(rgb[0], -22),
        clamp_u8_add(rgb[1], -22),
        clamp_u8_add(rgb[2], -22),
        255,
    ];
    let hi = [
        clamp_u8_add(rgb[0], 30),
        clamp_u8_add(rgb[1], 30),
        clamp_u8_add(rgb[2], 30),
        88,
    ];
    let lo = [
        (rgb[0] / 4).max(12),
        (rgb[1] / 4).max(12),
        (rgb[2] / 4).max(12),
        142,
    ];
    let accent = [
        clamp_u8_add(rgb[0], 50),
        clamp_u8_add(rgb[1], 36),
        clamp_u8_add(rgb[2], 50),
        62,
    ];

    push_rect(dl, x, y, w, h, radius, base);

    let pad = (w.min(h) * 0.08).clamp(2.0, 14.0);
    let inner_r = (radius - 2.0).max(2.0);
    push_rect(
        dl,
        x + pad * 0.5,
        y + pad * 0.5,
        (w - pad).max(2.0),
        (h * 0.46).max(2.0),
        inner_r,
        hi,
    );

    if w >= 36.0 && h >= 36.0 && emblem.is_none() {
        let min_d = w.min(h);
        match seed % 4 {
            0 => {
                let d1 = min_d * 0.54;
                push_rect(
                    dl,
                    x + (w - d1) * 0.5,
                    y + (h - d1) * 0.5,
                    d1,
                    d1,
                    d1 * 0.5,
                    accent,
                );
                let d2 = min_d * 0.22;
                push_rect(
                    dl,
                    x + (w - d2) * 0.5,
                    y + (h - d2) * 0.5,
                    d2,
                    d2,
                    d2 * 0.5,
                    lo,
                );
            }
            1 => {
                let bw = (w * 0.10).max(4.0);
                let gap = bw * 0.65;
                let total_w = 4.0 * bw + 3.0 * gap;
                let sx = x + (w - total_w) * 0.5;
                let heights = [0.34, 0.56, 0.42, 0.64];
                for (i, hf) in heights.iter().enumerate() {
                    let bh = h * *hf;
                    push_rect(
                        dl,
                        sx + i as f32 * (bw + gap),
                        y + (h - bh) * 0.5,
                        bw,
                        bh,
                        bw * 0.5,
                        accent,
                    );
                }
            }
            2 => {
                let d1 = min_d * 0.50;
                let d2 = min_d * 0.42;
                push_rect(dl, x + w * 0.14, y + h * 0.16, d1, d1, d1 * 0.5, accent);
                push_rect(dl, x + w * 0.42, y + h * 0.36, d2, d2, d2 * 0.5, lo);
            }
            _ => {
                let fw = w * 0.66;
                let fh = h * 0.66;
                push_rect(
                    dl,
                    x + (w - fw) * 0.5,
                    y + (h - fh) * 0.5,
                    fw,
                    fh,
                    (inner_r * 0.8).max(4.0),
                    accent,
                );
            }
        }
    }

    push_rect(
        dl,
        x + pad * 0.5,
        y + h * 0.58,
        (w - pad).max(2.0),
        (h * 0.38).max(2.0),
        inner_r,
        lo,
    );

    if let Some(icon) = emblem {
        let isz = (w.min(h) * 0.44).clamp(14.0, 52.0);
        push_icon(
            dl,
            x + (w - isz) * 0.5,
            y + (h - isz) * 0.5,
            isz,
            TEXT_PRIMARY,
            icon,
        );
    }

    // Real artwork image command: rendered over the fallback once loaded on TV GLES2.
    if let Some(url) = image_url.and_then(non_empty_url) {
        dl.push(DrawCmd::Image {
            x,
            y,
            w,
            h,
            radius,
            texture_id: artwork_texture_id(url),
            tint: [255, 255, 255, 255],
        });
    }

    push_stroke(dl, x, y, w, h, radius, 1.0, [255, 255, 255, 20]);
}

/// Renders a non-intrusive global toast/banner when offline, rate-limited, or
/// when `state.status_message` is active. Emits nothing in normal state.
fn render_status_banner(state: &UiState, lang: Lang, dl: &mut DrawList) {
    let (accent, text): (Rgba, String) = if state.offline {
        let msg = match lang {
            Lang::Ru => "Нет подключения к сети — работа в офлайн-режиме",
            Lang::En => "Offline — check your TV network connection",
        };
        (ERROR_RED, msg.to_string())
    } else if state.rate_limit_until_ms > 0 {
        let msg = match lang {
            Lang::Ru => "Превышен лимит Spotify API — повтор через несколько секунд",
            Lang::En => "Spotify API rate limit active — retrying shortly",
        };
        (WARN_AMBER, msg.to_string())
    } else if let Some(ref msg) = state.status_message {
        let trimmed = msg.trim();
        if trimmed.is_empty() {
            return;
        }
        (SPOTIFY_GREEN, trimmed.to_string())
    } else {
        return;
    };

    let tw = measure_text_width(&text, 13.0, true);
    let pill_w = (tw + 52.0).clamp(220.0, 740.0);
    let pill_h = 32.0;
    let pill_x = match state.screen {
        ScreenId::NowPlaying | ScreenId::Lyrics | ScreenId::Login => {
            (LOGICAL_WIDTH - pill_w) * 0.5
        }
        _ => CONTENT_X + (CONTENT_WIDTH - pill_w) * 0.5,
    };
    let pill_y = match state.screen {
        ScreenId::NowPlaying | ScreenId::Lyrics => 24.0,
        ScreenId::Login => 668.0,
        _ => 598.0,
    };

    push_rect(dl, pill_x, pill_y, pill_w, pill_h, 16.0, SURFACE_GLASS);
    push_stroke(dl, pill_x, pill_y, pill_w, pill_h, 16.0, 1.5, with_alpha(accent, 195));
    push_rect(dl, pill_x + 14.0, pill_y + 11.0, 10.0, 10.0, 5.0, accent);
    push_text(
        dl,
        pill_x + 32.0,
        pill_y + 8.0,
        13.0,
        true,
        TEXT_PRIMARY,
        text,
        pill_w - 46.0,
    );
}

/// Spotifast left sidebar (`x = 0..220`, `y = 0..642`) on browse screens.
fn render_sidebar(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    // Sidebar panel background + 1px right divider
    push_rect(dl, 0.0, 0.0, SIDEBAR_WIDTH, PLAYER_BAR_Y, 0.0, BG_PANEL);
    push_rect(dl, SIDEBAR_WIDTH, 0.0, 1.0, PLAYER_BAR_Y, 0.0, BORDER_FAINT);

    // Top brand mark: green disc + SpotiRust
    push_rect(dl, 18.0, 18.0, 28.0, 28.0, 14.0, SPOTIFY_GREEN);
    push_icon(dl, 25.0, 24.0, 15.0, ON_ACCENT, IconId::Play);
    push_text(dl, 54.0, 20.0, 20.0, true, TEXT_PRIMARY, "SpotiRust", 150.0);

    // 6 navigation items bound to `FocusZone::TopNav(0..=5)`
    let nav_items: [(usize, ScreenId, &str, IconId); 6] = [
        (0, ScreenId::Home, s.nav_home, IconId::Home),
        (1, ScreenId::Search, s.nav_search, IconId::Search),
        (2, ScreenId::Library, s.nav_library, IconId::Library),
        (3, ScreenId::Radio, s.nav_radio, IconId::Radio),
        (4, ScreenId::Jam, s.nav_jam, IconId::Jam),
        (5, ScreenId::Devices, s.nav_devices, IconId::Devices),
    ];

    let nav_y0 = 64.0;
    let nav_h = 40.0;
    let nav_gap = 4.0;
    for (idx, screen_id, label, icon) in nav_items {
        let y = nav_y0 + idx as f32 * (nav_h + nav_gap);
        let active = state.screen == screen_id;
        let focused = state.focus == FocusZone::TopNav(idx);

        if focused {
            push_rect(dl, 12.0, y, 196.0, nav_h, 8.0, SURFACE_HOVER);
            push_stroke(dl, 12.0, y, 196.0, nav_h, 8.0, 2.0, FOCUS_WHITE);
        } else if active {
            push_rect(dl, 12.0, y, 196.0, nav_h, 8.0, SURFACE);
        }

        if active {
            // Spotifast-TV green active accent bar on left edge
            push_rect(dl, 12.0, y + 8.0, 3.5, nav_h - 16.0, 2.0, SPOTIFY_GREEN);
        }

        let icon_col = if active {
            SPOTIFY_GREEN
        } else if focused {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        };
        let text_col = if active || focused {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        };

        push_icon(dl, 26.0, y + 10.0, 19.0, icon_col, icon);
        push_text(dl, 54.0, y + 11.0, 14.5, active || focused, text_col, label, 146.0);
    }

    // Thin 1px horizontal divider
    let div_y = 336.0;
    push_rect(dl, 16.0, div_y, SIDEBAR_WIDTH - 32.0, 1.0, 0.0, BORDER_FAINT);

    // Quick playlists section
    let pl_header = match lang {
        Lang::Ru => "ПЛЕЙЛИСТЫ",
        Lang::En => "PLAYLISTS",
    };
    push_text(dl, 20.0, div_y + 12.0, 11.0, true, TEXT_MUTED, pl_header, 180.0);

    let pl_palette = [
        [72, 136, 196],
        [182, 98, 76],
        [102, 168, 124],
        [156, 108, 196],
        [192, 152, 78],
    ];
    if state.playlists.is_empty() {
        let empty_pl = match lang {
            Lang::Ru => "Нет плейлистов",
            Lang::En => "No playlists yet",
        };
        push_text(dl, 20.0, div_y + 38.0, 12.5, false, TEXT_MUTED, empty_pl, 180.0);
    } else {
        for (i, pl) in state.playlists.iter().take(5).enumerate() {
            let py = div_y + 32.0 + i as f32 * 34.0;
            push_cover_art(
                dl,
                18.0,
                py + 4.0,
                24.0,
                24.0,
                4.0,
                pl_palette[i % pl_palette.len()],
                i,
                None,
                pl.best_image_url(),
            );
            push_text(dl, 50.0, py + 8.0, 13.0, false, TEXT_SECONDARY, &pl.name, 154.0);
        }
    }

    // Bottom user profile + active device badge (`y = 562..628`)
    let card_y = 562.0;
    push_rect(dl, 12.0, card_y, 196.0, 66.0, 10.0, SURFACE);
    push_stroke(dl, 12.0, card_y, 196.0, 66.0, 10.0, 1.0, BORDER_FAINT);

    let display_name = if state.user.display_name.trim().is_empty() {
        "SpotiRust"
    } else {
        state.user.display_name.as_str()
    };
    let initial = display_name
        .chars()
        .next()
        .unwrap_or('S')
        .to_uppercase()
        .to_string();

    push_rect(dl, 22.0, card_y + 11.0, 30.0, 30.0, 15.0, SPOTIFY_GREEN);
    push_text_centered(dl, 22.0, card_y + 11.0, 30.0, 30.0, 14.0, true, ON_ACCENT, initial);
    push_text(dl, 60.0, card_y + 12.0, 13.5, true, TEXT_PRIMARY, display_name, 140.0);

    let active_dev_name = state
        .devices
        .iter()
        .find(|d| d.is_active)
        .or_else(|| state.playback.device.as_ref())
        .map(|d| d.name.as_str())
        .unwrap_or("LG webOS TV");
    push_rect(dl, 60.0, card_y + 39.0, 7.0, 7.0, 3.5, SPOTIFY_GREEN);
    push_text(dl, 72.0, card_y + 35.0, 11.0, false, TEXT_SECONDARY, active_dev_name, 128.0);
}

/// Spotifast bottom player bar (`x = 0..1280`, `y = 642..720`, `h = 78px`) on browse screens.
fn render_player_bar(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    let y0 = PLAYER_BAR_Y;
    push_rect(dl, 0.0, y0, LOGICAL_WIDTH, PLAYER_BAR_HEIGHT, 0.0, BG_PANEL);
    // Thin 1px top border
    push_rect(dl, 0.0, y0, LOGICAL_WIDTH, 1.0, 0.0, BORDER_FAINT);

    let mini_focused = state.focus == FocusZone::MiniPlayer;
    if mini_focused {
        push_rect(dl, 10.0, y0 + 7.0, 366.0, 64.0, 10.0, SURFACE_HOVER);
        push_stroke(dl, 10.0, y0 + 7.0, 366.0, 64.0, 10.0, 2.0, FOCUS_WHITE);
    }

    // Left: 52×52 real artwork + title + artist + Heart
    let (track_title, artist_str, art_url, duration_ms, is_liked) = match &state.playback.track {
        Some(tr) => (
            tr.name.as_str(),
            tr.artists_display(),
            tr.album.best_image_url(),
            tr.duration_ms.max(1),
            tr.liked,
        ),
        None => {
            let idle = match lang {
                Lang::Ru => "Ничего не играет",
                Lang::En => "Nothing playing",
            };
            (idle, String::new(), None, 1, false)
        }
    };

    push_cover_art(
        dl,
        18.0,
        y0 + 13.0,
        52.0,
        52.0,
        6.0,
        [184, 86, 62],
        0,
        None,
        art_url,
    );
    push_text(dl, 82.0, y0 + 20.0, 14.0, true, TEXT_PRIMARY, track_title, 240.0);
    if !artist_str.is_empty() {
        push_text(dl, 82.0, y0 + 41.0, 12.0, false, TEXT_SECONDARY, artist_str, 240.0);
    }
    let heart_icon = if is_liked {
        IconId::HeartFilled
    } else {
        IconId::Heart
    };
    let heart_col = if is_liked {
        SPOTIFY_GREEN
    } else {
        TEXT_SECONDARY
    };
    push_icon(dl, 336.0, y0 + 30.0, 18.0, heart_col, heart_icon);

    // Center: Shuffle / Prev / circular white Play-Pause / Next / Repeat + thin progress bar
    let cx = LOGICAL_WIDTH * 0.5;
    let btn_cy = y0 + 27.0;
    let play_icon = if state.playback.is_playing {
        IconId::Pause
    } else {
        IconId::Play
    };

    // Shuffle
    let shuf_col = if state.playback.shuffle {
        SPOTIFY_GREEN
    } else {
        TEXT_SECONDARY
    };
    push_icon(dl, cx - 96.0, btn_cy - 8.5, 17.0, shuf_col, IconId::Shuffle);

    // Prev
    push_icon(dl, cx - 56.0, btn_cy - 9.0, 18.0, TEXT_PRIMARY, IconId::Prev);

    // Circular white Play/Pause button (34×34)
    push_rect(dl, cx - 17.0, btn_cy - 17.0, 34.0, 34.0, 17.0, TEXT_PRIMARY);
    push_icon(dl, cx - 9.0, btn_cy - 9.0, 18.0, ON_ACCENT, play_icon);

    // Next
    push_icon(dl, cx + 38.0, btn_cy - 9.0, 18.0, TEXT_PRIMARY, IconId::Next);

    // Repeat
    let rep_active = state.playback.repeat != RepeatMode::Off;
    let rep_col = if rep_active {
        SPOTIFY_GREEN
    } else {
        TEXT_SECONDARY
    };
    push_icon(dl, cx + 78.0, btn_cy - 8.5, 17.0, rep_col, IconId::Repeat);

    // Progress bar + timestamps
    let bar_w = 400.0;
    let bar_x = cx - bar_w * 0.5;
    let bar_y = y0 + 57.0;
    let frac = (state.playback.progress_ms as f32 / duration_ms as f32).clamp(0.0, 1.0);
    push_rect(dl, bar_x, bar_y, bar_w, 4.0, 2.0, SURFACE_ACTIVE);
    if state.playback.track.is_some() {
        let fill_w = (bar_w * frac).max(6.0);
        push_rect(dl, bar_x, bar_y, fill_w, 4.0, 2.0, SPOTIFY_GREEN);
    }
    push_text_right(
        dl,
        bar_x - 10.0,
        bar_y - 4.5,
        11.0,
        false,
        TEXT_MUTED,
        format_duration_ms(state.playback.progress_ms),
        44.0,
    );
    push_text(
        dl,
        bar_x + bar_w + 10.0,
        bar_y - 4.5,
        11.0,
        false,
        TEXT_MUTED,
        format_duration_ms(if state.playback.track.is_some() { duration_ms } else { 0 }),
        44.0,
    );

    // Right: quality/device badge + volume icon + compact volume bar
    let vol_pct = state
        .playback
        .device
        .as_ref()
        .map(|d| d.volume_percent)
        .or_else(|| state.devices.iter().find(|d| d.is_active).map(|d| d.volume_percent))
        .unwrap_or(72);

    let badge = if !state.audio_quality_badge.trim().is_empty() {
        state.audio_quality_badge.clone()
    } else if let Some(ref dev) = state.playback.device {
        dev.name.clone()
    } else {
        s.devices_current.to_string()
    };

    let vol_bar_w = 92.0;
    let vol_bar_x = LOGICAL_WIDTH - 20.0 - vol_bar_w;
    let vol_y = y0 + 37.0;
    push_icon(dl, vol_bar_x - 24.0, y0 + 30.0, 18.0, TEXT_SECONDARY, IconId::Volume);
    push_rect(dl, vol_bar_x, vol_y, vol_bar_w, 4.0, 2.0, SURFACE_ACTIVE);
    let vol_fill = (vol_bar_w * (vol_pct as f32 / 100.0)).max(4.0);
    push_rect(dl, vol_bar_x, vol_y, vol_fill, 4.0, 2.0, TEXT_PRIMARY);

    let badge_w = (measure_text_width(&badge, 11.0, true) + 22.0).clamp(84.0, 196.0);
    let badge_x = vol_bar_x - 36.0 - badge_w;
    if badge_x > cx + 250.0 {
        push_rect(dl, badge_x, y0 + 26.0, badge_w, 26.0, 13.0, SURFACE);
        push_stroke(dl, badge_x, y0 + 26.0, badge_w, 26.0, 13.0, 1.0, BORDER_FAINT);
        push_text_centered(
            dl,
            badge_x,
            y0 + 26.0,
            badge_w,
            26.0,
            11.0,
            true,
            SPOTIFY_GREEN,
            badge,
        );
    }
}

fn render_home(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    // Subtle Spotifast top ambient tint over #0F1114
    let hero_accent = state
        .home
        .hero
        .as_ref()
        .map(|h| h.accent_rgb)
        .unwrap_or([36, 78, 54]);
    let tint_top = [
        (hero_accent[0] / 3).clamp(18, 54),
        (hero_accent[1] / 3).clamp(22, 62),
        (hero_accent[2] / 3).clamp(24, 58),
        255,
    ];
    dl.push(DrawCmd::GradientRect {
        x: SIDEBAR_WIDTH,
        y: 0.0,
        w: LOGICAL_WIDTH - SIDEBAR_WIDTH,
        h: 230.0,
        top_color: tint_top,
        bottom_color: BG_BASE,
    });

    // Clean greeting header
    let greeting = match lang {
        Lang::Ru => "Добрый вечер",
        Lang::En => "Good evening",
    };
    push_text(dl, CONTENT_X, 24.0, 28.0, true, TEXT_PRIMARY, greeting, 520.0);

    // 2×4 quick-access grid (`x = 240..1256`, width = 1016px)
    let start_y = 68.0;
    let gap_x = 12.0;
    let gap_y = 10.0;
    let card_w = (CONTENT_WIDTH - 3.0 * gap_x) / 4.0; // 245.0
    let card_h = 60.0;

    for (idx, card) in state.home.shortcuts.iter().take(8).enumerate() {
        let col = idx % 4;
        let row = idx / 4;
        let x = CONTENT_X + col as f32 * (card_w + gap_x);
        let y = start_y + row as f32 * (card_h + gap_y);
        let focused = state.focus == FocusZone::Shortcuts(idx);

        let bg = if focused { SURFACE_HOVER } else { SURFACE };
        push_rect(dl, x, y, card_w, card_h, 6.0, bg);
        if focused {
            push_stroke(dl, x, y, card_w, card_h, 6.0, 2.5, FOCUS_WHITE);
        }

        let emblem = if card.kind == ContentKind::LikedSongs {
            Some(IconId::HeartFilled)
        } else {
            None
        };
        push_cover_art(
            dl,
            x,
            y,
            card_h,
            card_h,
            6.0,
            card.accent_rgb,
            idx,
            emblem,
            non_empty_url(&card.image_url),
        );

        let title_max_w = if focused { card_w - card_h - 48.0 } else { card_w - card_h - 20.0 };
        push_text(dl, x + card_h + 12.0, y + 13.0, 14.0, true, TEXT_PRIMARY, &card.title, title_max_w);
        push_text(
            dl,
            x + card_h + 12.0,
            y + 34.0,
            11.5,
            false,
            TEXT_SECONDARY,
            &card.subtitle,
            title_max_w,
        );

        // Spotifast green circular Play button on focused quick-access tile
        if focused {
            let px = x + card_w - 36.0;
            let py = y + (card_h - 28.0) * 0.5;
            push_rect(dl, px, py, 28.0, 28.0, 14.0, SPOTIFY_GREEN);
            push_icon(dl, px + 7.0, py + 6.5, 14.5, ON_ACCENT, IconId::Play);
        }
    }

    // Shelf 1: Made for you — 5 square cards evenly filling full 1016px content width
    let mut shelf_y = 224.0;
    for (s_idx, shelf) in state.home.shelves.iter().enumerate() {
        if shelf_y > PLAYER_BAR_Y - 120.0 {
            break;
        }
        let shelf_title = if s_idx == 0 {
            s.home_made_for_you
        } else {
            shelf.title.as_str()
        };
        push_text(dl, CONTENT_X, shelf_y, 20.0, true, TEXT_PRIMARY, shelf_title, 540.0);

        let cols = 5usize;
        let gap = 14.0;
        let item_w = (CONTENT_WIDTH - (cols as f32 - 1.0) * gap) / cols as f32; // 192.0
        let cover_pad = 12.0;
        let cover_sz = item_w - cover_pad * 2.0; // 168.0 exact 1:1 square
        let item_h = cover_sz + 76.0; // 244.0
        let cards_y = shelf_y + 34.0;

        for (i, item) in shelf.items.iter().take(cols).enumerate() {
            let x = CONTENT_X + i as f32 * (item_w + gap);
            let focused = s_idx == 0 && state.focus == FocusZone::Shelf(i);
            let y = if focused { cards_y - 4.0 } else { cards_y };

            push_rect(
                dl,
                x,
                y,
                item_w,
                item_h,
                10.0,
                if focused { SURFACE_HOVER } else { SURFACE },
            );
            if focused {
                push_stroke(dl, x, y, item_w, item_h, 10.0, 2.5, FOCUS_WHITE);
            }

            let is_artist = item.kind == ContentKind::Artist;
            let cover_radius = if is_artist { cover_sz * 0.5 } else { 8.0 };
            push_cover_art(
                dl,
                x + cover_pad,
                y + cover_pad,
                cover_sz,
                cover_sz,
                cover_radius,
                item.accent_rgb,
                i + s_idx * 3,
                None,
                non_empty_url(&item.image_url),
            );

            // Spotifast green circular Play button in bottom-right corner of focused card's cover
            if focused {
                let pb = 38.0;
                let pbx = x + cover_pad + cover_sz - pb - 8.0;
                let pby = y + cover_pad + cover_sz - pb - 8.0;
                push_rect(dl, pbx, pby, pb, pb, pb * 0.5, SPOTIFY_GREEN);
                push_icon(dl, pbx + 10.5, pby + 9.5, 18.0, ON_ACCENT, IconId::Play);
            }

            let title_y = y + cover_pad + cover_sz + 12.0;
            push_text(
                dl,
                x + cover_pad,
                title_y,
                14.5,
                true,
                TEXT_PRIMARY,
                &item.title,
                cover_sz,
            );
            push_text(
                dl,
                x + cover_pad,
                title_y + 22.0,
                12.0,
                false,
                TEXT_SECONDARY,
                &item.subtitle,
                cover_sz,
            );
        }

        shelf_y = cards_y + item_h + 26.0;
    }

    // If space remains below the first shelf and there's a second shelf or empty bottom,
    // display a compact "Recently played" quick strip if only 1 shelf is present.
    if state.home.shelves.len() <= 1 && !state.home.shortcuts.is_empty() && shelf_y < PLAYER_BAR_Y - 84.0 {
        let recent_lbl = match lang {
            Lang::Ru => "Недавно прослушанное",
            Lang::En => "Jump back in",
        };
        push_text(dl, CONTENT_X, shelf_y, 18.0, true, TEXT_PRIMARY, recent_lbl, 420.0);
        let strip_y = shelf_y + 30.0;
        let strip_h = (PLAYER_BAR_Y - strip_y - 16.0).clamp(48.0, 64.0);
        let cols = 4usize;
        let gap = 12.0;
        let w = (CONTENT_WIDTH - 3.0 * gap) / 4.0;
        for (i, item) in state.home.shortcuts.iter().skip(4).take(cols).enumerate() {
            let x = CONTENT_X + i as f32 * (w + gap);
            push_rect(dl, x, strip_y, w, strip_h, 8.0, SURFACE);
            push_cover_art(
                dl,
                x + 6.0,
                strip_y + 6.0,
                strip_h - 12.0,
                strip_h - 12.0,
                6.0,
                item.accent_rgb,
                i + 4,
                None,
                non_empty_url(&item.image_url),
            );
            push_text(
                dl,
                x + strip_h + 4.0,
                strip_y + 12.0,
                13.0,
                true,
                TEXT_PRIMARY,
                &item.title,
                w - strip_h - 14.0,
            );
            push_text(
                dl,
                x + strip_h + 4.0,
                strip_y + 32.0,
                11.0,
                false,
                TEXT_SECONDARY,
                &item.subtitle,
                w - strip_h - 14.0,
            );
        }
    }
}

fn render_now_playing(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    // Fullscreen immersive obsidian gradient — NO sidebar, NO bottom player bar
    dl.push(DrawCmd::GradientRect {
        x: 0.0,
        y: 0.0,
        w: LOGICAL_WIDTH,
        h: LOGICAL_HEIGHT,
        top_color: [38, 24, 30, 255],
        bottom_color: BG_BASE,
    });

    // Top-left: PLAYING FROM context
    let playing_from_hdr = match lang {
        Lang::Ru => "СЕЙЧАС ИГРАЕТ ИЗ",
        Lang::En => "PLAYING FROM",
    };
    let context_name = state
        .playback
        .track
        .as_ref()
        .map(|t| t.album.name.as_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("SpotiRust");
    push_text(dl, 96.0, 32.0, 11.0, true, TEXT_MUTED, playing_from_hdr, 380.0);
    push_text(dl, 96.0, 48.0, 16.0, true, TEXT_PRIMARY, context_name, 520.0);

    // Top-right: active device badge
    if let Some(ref dev) = state.playback.device {
        let dev_w = (measure_text_width(&dev.name, 13.0, true) + 52.0).clamp(150.0, 320.0);
        let dev_x = LOGICAL_WIDTH - 96.0 - dev_w;
        push_rect(dl, dev_x, 34.0, dev_w, 34.0, 17.0, SURFACE);
        push_stroke(dl, dev_x, 34.0, dev_w, 34.0, 17.0, 1.0, BORDER_FAINT);
        push_icon(dl, dev_x + 14.0, 43.0, 16.0, SPOTIFY_GREEN, IconId::Devices);
        push_text(dl, dev_x + 38.0, 43.0, 13.0, true, TEXT_PRIMARY, &dev.name, dev_w - 50.0);
    }

    // Large 320×320 real square cover artwork on left
    let art_x = 96.0;
    let art_y = 112.0;
    let art_sz = 320.0;
    let art_url = state
        .playback
        .track
        .as_ref()
        .and_then(|t| t.album.best_image_url());
    push_rect(dl, art_x + 4.0, art_y + 10.0, art_sz, art_sz, 14.0, [0, 0, 0, 135]);
    push_cover_art(
        dl,
        art_x,
        art_y,
        art_sz,
        art_sz,
        12.0,
        [188, 86, 62],
        0,
        None,
        art_url,
    );

    // Track metadata on right
    let (title, artist, album, duration_ms, is_liked) = match &state.playback.track {
        Some(tr) => (
            tr.name.as_str(),
            tr.artists_display(),
            tr.album.name.as_str(),
            tr.duration_ms.max(1),
            tr.liked,
        ),
        None => {
            let idle = match lang {
                Lang::Ru => "Ничего не играет",
                Lang::En => "Nothing playing",
            };
            (idle, String::new(), "", 1, false)
        }
    };

    let meta_x = 460.0;
    let meta_w = LOGICAL_WIDTH - meta_x - 96.0;
    push_text(dl, meta_x, 168.0, 42.0, true, TEXT_PRIMARY, title, meta_w);
    push_text(dl, meta_x, 224.0, 22.0, false, TEXT_SECONDARY, artist, meta_w);
    if !album.is_empty() {
        push_text(dl, meta_x, 258.0, 15.0, false, TEXT_MUTED, album, meta_w);
    }

    // Dynamic audio/device badge
    let dynamic_badge = if !state.audio_quality_badge.trim().is_empty() {
        Some(state.audio_quality_badge.clone())
    } else if let Some(ref dev) = state.playback.device {
        Some(format!("{} · {}%", dev.kind, dev.volume_percent))
    } else {
        None
    };
    if let Some(badge_str) = dynamic_badge {
        let bw = (measure_text_width(&badge_str, 12.0, true) + 28.0).clamp(110.0, 380.0);
        push_rect(dl, meta_x, 300.0, bw, 30.0, 15.0, SURFACE);
        push_stroke(dl, meta_x, 300.0, bw, 30.0, 15.0, 1.0, with_alpha(SPOTIFY_GREEN, 110));
        push_text_centered(dl, meta_x, 300.0, bw, 30.0, 12.0, true, SPOTIFY_GREEN, badge_str);
    }

    // Full-width Spotifast progress bar
    let bar_x = 96.0;
    let bar_w = LOGICAL_WIDTH - 192.0;
    let bar_y = 474.0;
    let frac = (state.playback.progress_ms as f32 / duration_ms as f32).clamp(0.0, 1.0);
    let fill_w = (bar_w * frac).max(8.0);
    push_rect(dl, bar_x, bar_y, bar_w, 6.0, 3.0, SURFACE_ACTIVE);
    push_rect(dl, bar_x, bar_y, fill_w, 6.0, 3.0, SPOTIFY_GREEN);
    push_rect(dl, bar_x + fill_w - 7.0, bar_y - 4.0, 14.0, 14.0, 7.0, TEXT_PRIMARY);

    push_text(
        dl,
        bar_x,
        bar_y + 16.0,
        13.0,
        false,
        TEXT_SECONDARY,
        format_duration_ms(state.playback.progress_ms),
        80.0,
    );
    push_text_right(
        dl,
        bar_x + bar_w,
        bar_y + 16.0,
        13.0,
        false,
        TEXT_SECONDARY,
        format_duration_ms(duration_ms),
        80.0,
    );

    // Controls row matching NOW_PLAYING_VISUAL_ORDER = [5, 3, 0, 1, 2, 4, 6, 7, 8, 9]
    let row_cy = 562.0;

    // 1. Left: Heart (idx 5)
    let like_focused = state.focus == FocusZone::NowPlayingControls(5);
    let like_sz = 54.0;
    let like_x = 96.0;
    let like_y = row_cy - like_sz * 0.5;
    push_rect(
        dl,
        like_x,
        like_y,
        like_sz,
        like_sz,
        27.0,
        if like_focused { SURFACE_HOVER } else { SURFACE },
    );
    if like_focused {
        push_stroke(dl, like_x, like_y, like_sz, like_sz, 27.0, 2.5, FOCUS_WHITE);
    }
    let like_icon = if is_liked {
        IconId::HeartFilled
    } else {
        IconId::Heart
    };
    let like_col = if is_liked { SPOTIFY_GREEN } else { TEXT_PRIMARY };
    push_icon(dl, like_x + 15.0, like_y + 15.0, 24.0, like_col, like_icon);
    if like_focused {
        let like_lbl = match lang {
            Lang::Ru => if is_liked { "В любимых" } else { "Нравится" },
            Lang::En => if is_liked { "Liked" } else { "Like" },
        };
        push_text_centered(dl, like_x - 16.0, like_y + like_sz + 8.0, like_sz + 32.0, 20.0, 12.0, true, TEXT_SECONDARY, like_lbl);
    }

    // 2. Center rounded transport pill: Shuffle(3), Prev(0), Play/Pause(1), Next(2), Repeat(4)
    let pill_w = 456.0;
    let pill_h = 84.0;
    let pill_x = (LOGICAL_WIDTH - pill_w) * 0.5;
    let pill_y = row_cy - pill_h * 0.5;
    push_rect(dl, pill_x, pill_y, pill_w, pill_h, 42.0, BG_PANEL);
    push_stroke(dl, pill_x, pill_y, pill_w, pill_h, 42.0, 1.0, BORDER_FAINT);

    let play_icon = if state.playback.is_playing {
        IconId::Pause
    } else {
        IconId::Play
    };
    let play_pause_label = if state.playback.is_playing {
        match lang {
            Lang::Ru => "Пауза",
            Lang::En => "Pause",
        }
    } else {
        s.detail_play
    };

    let center_btns = [
        (3usize, pill_x + 56.0, 46.0f32, IconId::Shuffle, state.playback.shuffle, false),
        (0usize, pill_x + 132.0, 52.0f32, IconId::Prev, false, false),
        (1usize, pill_x + 228.0, 68.0f32, play_icon, false, true),
        (2usize, pill_x + 324.0, 52.0f32, IconId::Next, false, false),
        (4usize, pill_x + 400.0, 46.0f32, IconId::Repeat, state.playback.repeat != RepeatMode::Off, false),
    ];

    for (idx, cx_b, bsz, icon, active, is_primary) in center_btns {
        let bx = cx_b - bsz * 0.5;
        let by = row_cy - bsz * 0.5;
        let focused = state.focus == FocusZone::NowPlayingControls(idx);
        if is_primary {
            push_rect(dl, bx, by, bsz, bsz, bsz * 0.5, TEXT_PRIMARY);
            if focused {
                push_stroke(
                    dl,
                    bx - 4.0,
                    by - 4.0,
                    bsz + 8.0,
                    bsz + 8.0,
                    (bsz + 8.0) * 0.5,
                    3.0,
                    SPOTIFY_GREEN,
                );
            }
            let isz = 30.0;
            push_icon(dl, bx + (bsz - isz) * 0.5, by + (bsz - isz) * 0.5, isz, ON_ACCENT, icon);
        } else {
            if focused {
                push_rect(dl, bx, by, bsz, bsz, bsz * 0.5, SURFACE_HOVER);
                push_stroke(dl, bx, by, bsz, bsz, bsz * 0.5, 2.5, FOCUS_WHITE);
            }
            let isz = if bsz >= 52.0 { 24.0 } else { 20.0 };
            let col = if active { SPOTIFY_GREEN } else { TEXT_PRIMARY };
            push_icon(dl, bx + (bsz - isz) * 0.5, by + (bsz - isz) * 0.5, isz, col, icon);
            if active {
                push_rect(dl, bx + bsz * 0.5 - 2.5, by + bsz - 6.0, 5.0, 5.0, 2.5, SPOTIFY_GREEN);
            }
        }
    }

    let focused_caption: Option<&str> = match state.focus {
        FocusZone::NowPlayingControls(0) => Some(match lang {
            Lang::Ru => "Предыдущий",
            Lang::En => "Previous",
        }),
        FocusZone::NowPlayingControls(1) => Some(play_pause_label),
        FocusZone::NowPlayingControls(2) => Some(match lang {
            Lang::Ru => "Следующий",
            Lang::En => "Next",
        }),
        FocusZone::NowPlayingControls(3) => Some(if state.playback.shuffle {
            s.player_shuffle_on
        } else {
            s.player_shuffle_off
        }),
        FocusZone::NowPlayingControls(4) => Some(match state.playback.repeat {
            RepeatMode::Off => s.player_repeat_off,
            RepeatMode::Context => s.player_repeat_context,
            RepeatMode::Track => s.player_repeat_track,
        }),
        _ => None,
    };
    if let Some(cap) = focused_caption {
        push_text_centered(dl, pill_x, pill_y + pill_h + 10.0, pill_w, 20.0, 13.0, true, TEXT_SECONDARY, cap);
    }

    // 3. Right auxiliary action buttons: Lyrics(6), Queue(7), Radio(8), Devices(9)
    let aux_btns = [
        (6usize, IconId::Lyrics, s.nav_lyrics),
        (7usize, IconId::Queue, s.nav_queue),
        (8usize, IconId::Radio, s.nav_radio),
        (9usize, IconId::Devices, s.nav_devices),
    ];
    let aux_sz = 48.0;
    let aux_gap = 12.0;
    let aux_start_x = LOGICAL_WIDTH - 96.0 - (4.0 * aux_sz + 3.0 * aux_gap);
    for (i, (idx, icon, label)) in aux_btns.iter().enumerate() {
        let bx = aux_start_x + i as f32 * (aux_sz + aux_gap);
        let by = row_cy - aux_sz * 0.5;
        let focused = state.focus == FocusZone::NowPlayingControls(*idx);
        push_rect(
            dl,
            bx,
            by,
            aux_sz,
            aux_sz,
            24.0,
            if focused { SURFACE_HOVER } else { SURFACE },
        );
        if focused {
            push_stroke(dl, bx, by, aux_sz, aux_sz, 24.0, 2.5, FOCUS_WHITE);
        }
        push_icon(dl, bx + 13.0, by + 13.0, 22.0, TEXT_PRIMARY, *icon);
        push_text_centered(
            dl,
            bx - 6.0,
            by + aux_sz + 6.0,
            aux_sz + 12.0,
            18.0,
            11.0,
            focused,
            if focused { TEXT_PRIMARY } else { TEXT_MUTED },
            *label,
        );
    }

    // Subtle LG Magic Remote color-dot legend
    let legend_y = 670.0;
    let legend_items = [
        (ERROR_RED, match lang { Lang::Ru => "Нравится", Lang::En => "Like" }),
        (SPOTIFY_GREEN, s.nav_queue),
        (WARN_AMBER, s.nav_lyrics),
        (INFO_BLUE, s.nav_jam),
    ];
    let mut lx = 96.0;
    for (dot_col, label) in legend_items {
        push_rect(dl, lx, legend_y + 4.0, 8.0, 8.0, 4.0, dot_col);
        push_text(dl, lx + 14.0, legend_y, 12.0, false, TEXT_MUTED, label, 120.0);
        lx += measure_text_width(label, 12.0, false) + 38.0;
    }
}

fn render_lyrics(state: &UiState, s: &Strings, _lang: Lang, dl: &mut DrawList) {
    // Fullscreen obsidian-tinted backdrop — NO sidebar, NO bottom player bar
    dl.push(DrawCmd::GradientRect {
        x: 0.0,
        y: 0.0,
        w: LOGICAL_WIDTH,
        h: LOGICAL_HEIGHT,
        top_color: [22, 34, 48, 255],
        bottom_color: BG_BASE,
    });

    let (track_name, artist_name, art_url, duration_ms) = match &state.playback.track {
        Some(t) => (
            t.name.as_str(),
            t.artists_display(),
            t.album.best_image_url(),
            t.duration_ms.max(1),
        ),
        None => (s.lyrics_title, String::new(), None, 180_000),
    };

    push_cover_art(dl, 88.0, 30.0, 48.0, 48.0, 6.0, [188, 86, 62], 0, None, art_url);
    push_text(dl, 150.0, 32.0, 20.0, true, TEXT_PRIMARY, track_name, 720.0);
    push_text(dl, 150.0, 58.0, 14.0, false, TEXT_SECONDARY, artist_name, 720.0);

    let badge_text = if state.lyrics.source.trim().is_empty() {
        s.lyrics_title.to_string()
    } else {
        format!("{} · {}", s.lyrics_title, state.lyrics.source)
    };
    let badge_w = (measure_text_width(&badge_text, 12.0, true) + 28.0).clamp(110.0, 280.0);
    let badge_x = LOGICAL_WIDTH - 88.0 - badge_w;
    push_rect(dl, badge_x, 38.0, badge_w, 30.0, 15.0, SURFACE);
    push_stroke(dl, badge_x, 38.0, badge_w, 30.0, 15.0, 1.0, BORDER_FAINT);
    push_text_centered(dl, badge_x, 38.0, badge_w, 30.0, 12.0, true, TEXT_PRIMARY, badge_text);

    if state.lyrics.instrumental || state.lyrics.lines.is_empty() {
        let msg = if state.lyrics.instrumental {
            s.lyrics_instrumental
        } else {
            s.lyrics_unavailable
        };
        push_rect(dl, 136.0, 260.0, 1008.0, 140.0, 14.0, SURFACE);
        push_text_centered(dl, 136.0, 260.0, 1008.0, 140.0, 26.0, true, TEXT_PRIMARY, msg);
        return;
    }

    let active_idx = spotirust_lyrics::active_line(&state.lyrics, state.playback.progress_ms)
        .unwrap_or_else(|| match state.focus {
            FocusZone::LyricsLine(i) => i,
            _ => 0,
        });

    let mut y = 124.0 - state.scroll_y;
    for (idx, line) in state.lyrics.lines.iter().enumerate() {
        if y > 630.0 {
            break;
        }
        if y + 60.0 >= 100.0 {
            let is_active = idx == active_idx;
            let focused = state.focus == FocusZone::LyricsLine(idx);
            let dist = if idx > active_idx {
                idx - active_idx
            } else {
                active_idx - idx
            };

            if is_active {
                push_rect(dl, 116.0, y - 8.0, 1048.0, 62.0, 10.0, SURFACE);
                push_rect(dl, 122.0, y + 2.0, 4.0, 42.0, 2.0, SPOTIFY_GREEN);
            }
            if focused {
                push_stroke(dl, 116.0, y - 8.0, 1048.0, 62.0, 10.0, 2.0, FOCUS_WHITE);
            }

            let col = if is_active {
                TEXT_PRIMARY
            } else if idx < active_idx {
                let alpha = match dist {
                    1 => 135,
                    _ => 92,
                };
                [242, 244, 246, alpha]
            } else {
                let alpha = match dist {
                    1 => 215,
                    2 => 170,
                    _ => 128,
                };
                [242, 244, 246, alpha]
            };

            let font_sz = if is_active { 32.0 } else { 24.0 };
            let text_y = if is_active { y + 4.0 } else { y + 8.0 };
            push_text(dl, 144.0, text_y, font_sz, is_active, col, &line.text, 996.0);
        }
        y += 76.0;
    }

    let bar_x = 88.0;
    let bar_w = 1104.0;
    let bar_y = 668.0;
    let frac = (state.playback.progress_ms as f32 / duration_ms as f32).clamp(0.0, 1.0);
    push_rect(dl, bar_x, bar_y, bar_w, 4.0, 2.0, SURFACE_ACTIVE);
    push_rect(dl, bar_x, bar_y, (bar_w * frac).max(6.0), 4.0, 2.0, SPOTIFY_GREEN);
    push_text(dl, bar_x, 680.0, 12.0, false, TEXT_SECONDARY, format_duration_ms(state.playback.progress_ms), 80.0);
    push_text_right(dl, bar_x + bar_w, 680.0, 12.0, false, TEXT_SECONDARY, format_duration_ms(duration_ms), 80.0);
}

fn render_queue(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    // Left current-track showcase inside content area (`x = 240..570`)
    let card_x = CONTENT_X;
    let card_w = 328.0;
    push_rect(dl, card_x, 22.0, card_w, 598.0, 12.0, BG_PANEL);
    push_stroke(dl, card_x, 22.0, card_w, 598.0, 12.0, 1.0, BORDER_FAINT);

    push_text(dl, card_x + 20.0, 40.0, 13.0, true, TEXT_MUTED, s.queue_now_playing, card_w - 40.0);

    let current_art = state
        .playback
        .track
        .as_ref()
        .and_then(|t| t.album.best_image_url());
    push_cover_art(
        dl,
        card_x + 24.0,
        74.0,
        280.0,
        280.0,
        10.0,
        [186, 86, 62],
        0,
        None,
        current_art,
    );

    if let Some(ref tr) = state.playback.track {
        push_text(dl, card_x + 24.0, 376.0, 24.0, true, TEXT_PRIMARY, &tr.name, 280.0);
        push_text(dl, card_x + 24.0, 410.0, 15.0, false, TEXT_SECONDARY, tr.artists_display(), 280.0);
        push_text(dl, card_x + 24.0, 434.0, 13.0, false, TEXT_MUTED, &tr.album.name, 280.0);
    }

    let hint = match lang {
        Lang::Ru => "OK — воспроизвести · Назад — закрыть",
        Lang::En => "OK: Play track · Back: Return",
    };
    push_text(dl, card_x + 24.0, 584.0, 12.0, false, TEXT_MUTED, hint, 280.0);

    // Right queue panel (`x = 588..1256`, width = 668px)
    let panel_x = 588.0;
    let panel_w = CONTENT_RIGHT - panel_x;
    push_rect(dl, panel_x, 22.0, panel_w, 598.0, 12.0, BG_PANEL);
    push_stroke(dl, panel_x, 22.0, panel_w, 598.0, 12.0, 1.0, BORDER_FAINT);

    push_text(dl, panel_x + 22.0, 40.0, 20.0, true, TEXT_PRIMARY, s.queue_up_next, panel_w - 44.0);

    if state.queue_up_next.is_empty() {
        push_text(dl, panel_x + 22.0, 96.0, 15.0, false, TEXT_MUTED, s.queue_empty, panel_w - 44.0);
    } else {
        let palette = [
            [110, 185, 145],
            [205, 115, 95],
            [175, 115, 195],
            [95, 185, 125],
            [185, 165, 95],
            [115, 160, 210],
            [168, 122, 190],
        ];
        for (idx, tr) in state.queue_up_next.iter().take(7).enumerate() {
            let y = 80.0 + idx as f32 * 72.0;
            let focused = state.focus == FocusZone::QueueList(idx);
            push_rect(
                dl,
                panel_x + 16.0,
                y,
                panel_w - 32.0,
                62.0,
                8.0,
                if focused { SURFACE_HOVER } else { SURFACE },
            );
            if focused {
                push_stroke(dl, panel_x + 16.0, y, panel_w - 32.0, 62.0, 8.0, 2.0, FOCUS_WHITE);
            }
            push_text_centered(
                dl,
                panel_x + 22.0,
                y,
                26.0,
                62.0,
                13.0,
                true,
                TEXT_MUTED,
                format!("{}", idx + 1),
            );
            push_cover_art(
                dl,
                panel_x + 54.0,
                y + 9.0,
                44.0,
                44.0,
                6.0,
                palette[idx % palette.len()],
                idx + 1,
                None,
                tr.album.best_image_url(),
            );
            push_text(dl, panel_x + 110.0, y + 12.0, 15.0, true, TEXT_PRIMARY, &tr.name, panel_w - 210.0);
            push_text(dl, panel_x + 110.0, y + 35.0, 12.5, false, TEXT_SECONDARY, tr.artists_display(), panel_w - 210.0);
            push_text_right(dl, panel_x + panel_w - 30.0, y + 22.0, 13.0, false, TEXT_MUTED, tr.duration_display(), 56.0);
        }
    }
}

fn render_library(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    push_text(dl, CONTENT_X, 22.0, 26.0, true, TEXT_PRIMARY, s.nav_library, 400.0);

    // Top horizontal tab bar (`Liked Songs`, `Playlists`, `Albums`, `Artists`, `Shows`)
    let tabs = [
        (0usize, LibraryTab::LikedSongs, s.library_liked_songs),
        (1usize, LibraryTab::Playlists, s.library_playlists),
        (2usize, LibraryTab::Albums, s.library_albums),
        (3usize, LibraryTab::Artists, s.library_artists),
        (4usize, LibraryTab::Shows, s.library_podcasts),
    ];

    let mut tx = CONTENT_X;
    let ty = 64.0;
    let th = 34.0;
    for (idx, tab, label) in tabs {
        let active = state.library_tab == tab;
        let focused = state.focus == FocusZone::LibraryTabs(idx);
        let tw = (measure_text_width(label, 13.5, true) + 32.0).max(86.0);

        let bg = if active {
            TEXT_PRIMARY
        } else if focused {
            SURFACE_HOVER
        } else {
            SURFACE
        };
        push_rect(dl, tx, ty, tw, th, 17.0, bg);
        if focused {
            push_stroke(
                dl,
                tx,
                ty,
                tw,
                th,
                17.0,
                2.5,
                if active { SPOTIFY_GREEN } else { FOCUS_WHITE },
            );
        }
        push_text_centered(
            dl,
            tx,
            ty,
            tw,
            th,
            13.5,
            true,
            if active { BG_BASE } else { TEXT_PRIMARY },
            label,
        );
        tx += tw + 10.0;
    }

    // 4-column square card grid (`x = 240..1256`, width = 1016px)
    let cols = 4usize;
    let gap = 16.0;
    let card_w = (CONTENT_WIDTH - (cols as f32 - 1.0) * gap) / cols as f32; // 242.0
    let pad = 14.0;
    let cover_sz = card_w - pad * 2.0; // 214.0 square
    let card_h = cover_sz + 70.0; // 284.0
    let grid_y0 = 114.0;

    let palette = [
        [106, 86, 212],
        [72, 168, 132],
        [204, 118, 84],
        [84, 148, 214],
        [188, 148, 72],
        [178, 96, 168],
        [92, 178, 178],
        [196, 98, 114],
    ];

    struct LibCard<'a> {
        title: String,
        subtitle: String,
        image_url: Option<&'a str>,
        circular: bool,
        emblem: Option<IconId>,
    }

    let mut cards: Vec<LibCard> = Vec::new();
    match state.library_tab {
        LibraryTab::LikedSongs => {
            for tr in state.liked_tracks.iter().take(8) {
                cards.push(LibCard {
                    title: tr.name.clone(),
                    subtitle: tr.artists_display(),
                    image_url: tr.album.best_image_url(),
                    circular: false,
                    emblem: None,
                });
            }
        }
        LibraryTab::Playlists => {
            for pl in state.playlists.iter().take(8) {
                let sub = match lang {
                    Lang::Ru => format!("{} треков", pl.total_tracks),
                    Lang::En => format!("{} songs", pl.total_tracks),
                };
                cards.push(LibCard {
                    title: pl.name.clone(),
                    subtitle: sub,
                    image_url: pl.best_image_url(),
                    circular: false,
                    emblem: None,
                });
            }
        }
        LibraryTab::Albums => {
            for al in state.albums.iter().take(8) {
                let sub = if let Some(yr) = al.year() {
                    format!("{} · {}", yr, s.library_albums)
                } else {
                    s.library_albums.to_string()
                };
                cards.push(LibCard {
                    title: al.name.clone(),
                    subtitle: sub,
                    image_url: al.best_image_url(),
                    circular: false,
                    emblem: None,
                });
            }
        }
        LibraryTab::Artists => {
            for ar in state.artists.iter().take(8) {
                cards.push(LibCard {
                    title: ar.name.clone(),
                    subtitle: s.library_artists.to_string(),
                    image_url: None,
                    circular: true,
                    emblem: None,
                });
            }
        }
        LibraryTab::Shows => {
            for sh in state.shows.iter().take(8) {
                cards.push(LibCard {
                    title: sh.name.clone(),
                    subtitle: sh.publisher.clone(),
                    image_url: sh.best_image_url(),
                    circular: false,
                    emblem: None,
                });
            }
        }
    }

    if cards.is_empty() {
        let empty_msg = match lang {
            Lang::Ru => "В этом разделе пока ничего нет",
            Lang::En => "Nothing saved in this section yet",
        };
        push_text(dl, CONTENT_X, 160.0, 17.0, false, TEXT_MUTED, empty_msg, 560.0);
        return;
    }

    for (idx, card) in cards.iter().enumerate() {
        let col = idx % cols;
        let row = idx / cols;
        let x = CONTENT_X + col as f32 * (card_w + gap);
        let y = grid_y0 + row as f32 * (card_h + 14.0) - state.scroll_y;
        if y + card_h < 104.0 || y > PLAYER_BAR_Y - 12.0 {
            continue;
        }
        let focused = state.focus == FocusZone::LibraryGrid(idx);
        push_rect(
            dl,
            x,
            y,
            card_w,
            card_h,
            10.0,
            if focused { SURFACE_HOVER } else { SURFACE },
        );
        if focused {
            push_stroke(dl, x, y, card_w, card_h, 10.0, 2.5, FOCUS_WHITE);
        }

        let cover_r = if card.circular { cover_sz * 0.5 } else { 8.0 };
        push_cover_art(
            dl,
            x + pad,
            y + pad,
            cover_sz,
            cover_sz,
            cover_r,
            palette[idx % palette.len()],
            idx,
            card.emblem,
            card.image_url,
        );

        if focused {
            let pb = 38.0;
            let pbx = x + pad + cover_sz - pb - 8.0;
            let pby = y + pad + cover_sz - pb - 8.0;
            push_rect(dl, pbx, pby, pb, pb, pb * 0.5, SPOTIFY_GREEN);
            push_icon(dl, pbx + 10.5, pby + 9.5, 18.0, ON_ACCENT, IconId::Play);
        }

        let text_y = y + pad + cover_sz + 12.0;
        push_text(dl, x + pad, text_y, 15.0, true, TEXT_PRIMARY, &card.title, cover_sz);
        push_text(dl, x + pad, text_y + 22.0, 12.5, false, TEXT_SECONDARY, &card.subtitle, cover_sz);
    }
}

fn search_filter_label(filter: SearchFilter, s: &Strings, lang: Lang) -> &'static str {
    match filter {
        SearchFilter::All => match lang {
            Lang::Ru => "Все",
            Lang::En => "All",
        },
        SearchFilter::Tracks => match lang {
            Lang::Ru => "Треки",
            Lang::En => "Tracks",
        },
        SearchFilter::Artists => s.library_artists,
        SearchFilter::Albums => s.library_albums,
        SearchFilter::Playlists => s.library_playlists,
    }
}

struct SearchRowView<'a> {
    title: String,
    subtitle: String,
    right_meta: String,
    circular: bool,
    image_url: Option<&'a str>,
}

fn collect_search_rows<'a>(
    state: &'a UiState,
    s: &Strings,
    lang: Lang,
) -> Vec<SearchRowView<'a>> {
    let mut rows = Vec::new();
    match state.search_filter {
        SearchFilter::All => {
            for tr in &state.search_results.tracks {
                rows.push(SearchRowView {
                    title: tr.name.clone(),
                    subtitle: tr.artists_display(),
                    right_meta: tr.duration_display(),
                    circular: false,
                    image_url: tr.album.best_image_url(),
                });
            }
            for ar in &state.search_results.artists {
                rows.push(SearchRowView {
                    title: ar.name.clone(),
                    subtitle: s.library_artists.to_string(),
                    right_meta: String::new(),
                    circular: true,
                    image_url: None,
                });
            }
            for al in &state.search_results.albums {
                rows.push(SearchRowView {
                    title: al.name.clone(),
                    subtitle: al.year().unwrap_or(s.library_albums).to_string(),
                    right_meta: String::new(),
                    circular: false,
                    image_url: al.best_image_url(),
                });
            }
            for pl in &state.search_results.playlists {
                rows.push(SearchRowView {
                    title: pl.name.clone(),
                    subtitle: s.library_playlists.to_string(),
                    right_meta: String::new(),
                    circular: false,
                    image_url: pl.best_image_url(),
                });
            }
        }
        SearchFilter::Tracks => {
            for tr in &state.search_results.tracks {
                rows.push(SearchRowView {
                    title: tr.name.clone(),
                    subtitle: tr.artists_display(),
                    right_meta: tr.duration_display(),
                    circular: false,
                    image_url: tr.album.best_image_url(),
                });
            }
        }
        SearchFilter::Artists => {
            for ar in &state.search_results.artists {
                rows.push(SearchRowView {
                    title: ar.name.clone(),
                    subtitle: s.library_artists.to_string(),
                    right_meta: String::new(),
                    circular: true,
                    image_url: None,
                });
            }
        }
        SearchFilter::Albums => {
            for al in &state.search_results.albums {
                rows.push(SearchRowView {
                    title: al.name.clone(),
                    subtitle: al.year().unwrap_or(s.library_albums).to_string(),
                    right_meta: String::new(),
                    circular: false,
                    image_url: al.best_image_url(),
                });
            }
        }
        SearchFilter::Playlists => {
            for pl in &state.search_results.playlists {
                let meta = match lang {
                    Lang::Ru => format!("{} тр.", pl.total_tracks),
                    Lang::En => format!("{} tracks", pl.total_tracks),
                };
                rows.push(SearchRowView {
                    title: pl.name.clone(),
                    subtitle: s.library_playlists.to_string(),
                    right_meta: meta,
                    circular: false,
                    image_url: pl.best_image_url(),
                });
            }
        }
    }
    rows
}

fn render_search(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    // Left column: search bar + compact TV keyboard (`x = 240..676`, width = 436px)
    let kb_x0 = CONTENT_X;
    let kb_w = 436.0;

    // Search input pill
    push_rect(dl, kb_x0, 24.0, kb_w, 46.0, 23.0, SURFACE);
    push_stroke(dl, kb_x0, 24.0, kb_w, 46.0, 23.0, 1.5, BORDER_SUBTLE);
    push_icon(dl, kb_x0 + 16.0, 38.0, 18.0, TEXT_SECONDARY, IconId::Search);
    let q = if state.search_query.is_empty() {
        s.search_placeholder
    } else {
        state.search_query.as_str()
    };
    let q_col = if state.search_query.is_empty() {
        TEXT_MUTED
    } else {
        TEXT_PRIMARY
    };
    push_text(dl, kb_x0 + 44.0, 37.0, 17.0, !state.search_query.is_empty(), q_col, q, kb_w - 60.0);

    // On-screen keyboard: 7 columns across 436px
    let gap = 6.0;
    let key_w = (kb_w - 6.0 * gap) / 7.0; // ~57.14
    let key_h = 54.0;
    let kb_y0 = 86.0;

    // Rows 0..=2 (7 letters per row, dynamic EN / RU)
    for r in 0..3 {
        let row = if state.search_kb_ru {
            SEARCH_KB_ROWS_RU[r]
        } else {
            SEARCH_KB_ROWS[r]
        };
        for (c, label) in row.iter().enumerate() {
            let x = kb_x0 + c as f32 * (key_w + gap);
            let y = kb_y0 + r as f32 * (key_h + gap);
            let focused = state.focus == FocusZone::SearchKeyboard(r, c);
            push_rect(dl, x, y, key_w, key_h, 7.0, if focused { SURFACE_ACTIVE } else { SURFACE });
            if focused {
                push_stroke(dl, x, y, key_w, key_h, 7.0, 2.5, FOCUS_WHITE);
            }
            push_text_centered(dl, x, y, key_w, key_h, 21.0, true, TEXT_PRIMARY, *label);
        }
    }

    // Row 3: 5 letters + EN/RU toggle pill
    let row3_y = kb_y0 + 3.0 * (key_h + gap);
    let row3 = if state.search_kb_ru {
        SEARCH_KB_ROWS_RU[3]
    } else {
        SEARCH_KB_ROWS[3]
    };
    for c in 0..5 {
        let label = row3[c];
        let x = kb_x0 + c as f32 * (key_w + gap);
        let focused = state.focus == FocusZone::SearchKeyboard(3, c);
        push_rect(dl, x, row3_y, key_w, key_h, 7.0, if focused { SURFACE_ACTIVE } else { SURFACE });
        if focused {
            push_stroke(dl, x, row3_y, key_w, key_h, 7.0, 2.5, FOCUS_WHITE);
        }
        push_text_centered(dl, x, row3_y, key_w, key_h, 21.0, true, TEXT_PRIMARY, label);
    }

    // EN / RU layout toggle bound to `state.search_kb_ru` + `FocusZone::SearchLangToggle`
    let lang_x = kb_x0 + 5.0 * (key_w + gap);
    let lang_w = key_w * 2.0 + gap;
    let lang_focused = state.focus == FocusZone::SearchLangToggle;
    push_rect(dl, lang_x, row3_y, lang_w, key_h, 7.0, if lang_focused { SURFACE_HOVER } else { SURFACE });
    push_stroke(
        dl,
        lang_x,
        row3_y,
        lang_w,
        key_h,
        7.0,
        if lang_focused { 2.5 } else { 1.0 },
        if lang_focused { FOCUS_WHITE } else { BORDER_FAINT },
    );
    let half_w = (lang_w - 8.0) * 0.5;
    let ru_active = state.search_kb_ru;
    let pill_active_x = if ru_active {
        lang_x + 4.0 + half_w
    } else {
        lang_x + 4.0
    };
    push_rect(dl, pill_active_x, row3_y + 5.0, half_w, key_h - 10.0, 5.0, SPOTIFY_GREEN);
    push_text_centered(
        dl,
        lang_x + 4.0,
        row3_y + 5.0,
        half_w,
        key_h - 10.0,
        13.5,
        true,
        if !ru_active { ON_ACCENT } else { TEXT_SECONDARY },
        "EN",
    );
    push_text_centered(
        dl,
        lang_x + 4.0 + half_w,
        row3_y + 5.0,
        half_w,
        key_h - 10.0,
        13.5,
        true,
        if ru_active { ON_ACCENT } else { TEXT_SECONDARY },
        "RU",
    );

    // Full numeric row `0..9` bound to `FocusZone::SearchDigits(i)`
    let dig_y = row3_y + key_h + 10.0;
    let dig_gap = 5.0;
    let dig_w = (kb_w - 9.0 * dig_gap) / 10.0; // 39.1
    let dig_h = 44.0;
    for (i, d) in SEARCH_KB_DIGITS.iter().enumerate() {
        let x = kb_x0 + i as f32 * (dig_w + dig_gap);
        let focused = state.focus == FocusZone::SearchDigits(i);
        push_rect(dl, x, dig_y, dig_w, dig_h, 7.0, if focused { SURFACE_ACTIVE } else { BG_PANEL });
        if focused {
            push_stroke(dl, x, dig_y, dig_w, dig_h, 7.0, 2.5, FOCUS_WHITE);
        } else {
            push_stroke(dl, x, dig_y, dig_w, dig_h, 7.0, 1.0, BORDER_FAINT);
        }
        push_text_centered(dl, x, dig_y, dig_w, dig_h, 17.0, true, TEXT_PRIMARY, *d);
    }

    // Bottom action row: SPACE, DEL, CLR, GO
    let act_y = dig_y + dig_h + 10.0;
    let act_h = 48.0;
    let space_lbl = match lang { Lang::Ru => "ПРОБЕЛ", Lang::En => "SPACE" };
    let del_lbl = match lang { Lang::Ru => "СТЕРЕТЬ", Lang::En => "DEL" };
    let clr_lbl = match lang { Lang::Ru => "ОЧИСТ.", Lang::En => "CLR" };
    let go_lbl = match lang { Lang::Ru => "НАЙТИ", Lang::En => "GO" };
    let act_keys = [
        (0usize, 146.0f32, space_lbl, false),
        (1usize, 90.0f32, del_lbl, false),
        (2usize, 88.0f32, clr_lbl, false),
        (3usize, 94.0f32, go_lbl, true),
    ];
    let mut ax = kb_x0;
    for (c, w, label, is_go) in act_keys {
        let focused = state.focus == FocusZone::SearchKeyboard(4, c);
        let bg = if is_go {
            SPOTIFY_GREEN
        } else if focused {
            SURFACE_ACTIVE
        } else {
            SURFACE
        };
        push_rect(dl, ax, act_y, w, act_h, 7.0, bg);
        if focused {
            push_stroke(dl, ax, act_y, w, act_h, 7.0, 2.5, FOCUS_WHITE);
        }
        let sz = if is_go && lang == Lang::En { 17.0 } else { 13.5 };
        push_text_centered(dl, ax, act_y, w, act_h, sz, true, if is_go { ON_ACCENT } else { TEXT_PRIMARY }, label);
        ax += w + gap;
    }

    let kb_hint = match lang {
        Lang::Ru => "Цифры 0–9 доступны напрямую с пульта ДУ",
        Lang::En => "Tip: You can also type digits 0–9 with your TV remote",
    };
    push_text(dl, kb_x0, act_y + act_h + 14.0, 11.5, false, TEXT_MUTED, kb_hint, kb_w);

    // Right column: Filter pills + Top Results (`x = 700..1256`, width = 556px)
    let res_x = 700.0;
    let res_w = CONTENT_RIGHT - res_x;

    // Filter pills bound to `state.search_filter` + `FocusZone::SearchFilter(i)`
    let mut fx = res_x;
    let fy = 28.0;
    let fh = 32.0;
    for (i, filter) in SearchFilter::ALL.iter().enumerate() {
        let label = search_filter_label(*filter, s, lang);
        let active = state.search_filter == *filter;
        let focused = state.focus == FocusZone::SearchFilter(i);
        let fw = (measure_text_width(label, 12.5, true) + 26.0).max(50.0);
        if fx + fw > CONTENT_RIGHT + 4.0 {
            break;
        }
        let bg = if active {
            TEXT_PRIMARY
        } else if focused {
            SURFACE_HOVER
        } else {
            SURFACE
        };
        push_rect(dl, fx, fy, fw, fh, 16.0, bg);
        if focused {
            push_stroke(
                dl,
                fx,
                fy,
                fw,
                fh,
                16.0,
                2.5,
                if active { SPOTIFY_GREEN } else { FOCUS_WHITE },
            );
        }
        push_text_centered(
            dl,
            fx,
            fy,
            fw,
            fh,
            12.5,
            true,
            if active { BG_BASE } else { TEXT_PRIMARY },
            label,
        );
        fx += fw + 8.0;
    }

    let top_title = match lang {
        Lang::Ru => "Лучшие результаты",
        Lang::En => "Top Results",
    };
    push_text(dl, res_x, 78.0, 19.0, true, TEXT_PRIMARY, top_title, 360.0);

    let rows = collect_search_rows(state, s, lang);
    if rows.is_empty() {
        push_text(dl, res_x, 128.0, 16.0, false, TEXT_MUTED, s.search_no_results, res_w);
    } else {
        let sr_palette = [
            [115, 205, 148],
            [218, 162, 114],
            [132, 178, 228],
            [220, 188, 98],
            [194, 140, 220],
            [132, 204, 188],
        ];
        for (idx, row) in rows.iter().take(6).enumerate() {
            let y = 114.0 + idx as f32 * 76.0;
            let focused = state.focus == FocusZone::SearchResults(idx);
            push_rect(
                dl,
                res_x,
                y,
                res_w,
                66.0,
                8.0,
                if focused { SURFACE_HOVER } else { SURFACE },
            );
            if focused {
                push_stroke(dl, res_x, y, res_w, 66.0, 8.0, 2.5, FOCUS_WHITE);
            }
            push_cover_art(
                dl,
                res_x + 10.0,
                y + 8.0,
                50.0,
                50.0,
                if row.circular { 25.0 } else { 6.0 },
                sr_palette[idx % sr_palette.len()],
                idx + 2,
                None,
                row.image_url,
            );
            push_text(dl, res_x + 72.0, y + 12.0, 15.5, true, TEXT_PRIMARY, &row.title, res_w - 140.0);
            push_text(dl, res_x + 72.0, y + 36.0, 13.0, false, TEXT_SECONDARY, &row.subtitle, res_w - 140.0);
            if !row.right_meta.is_empty() {
                push_text_right(dl, res_x + res_w - 16.0, y + 23.0, 12.5, false, TEXT_MUTED, &row.right_meta, 64.0);
            }
        }
    }
}

fn render_radio(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    dl.push(DrawCmd::GradientRect {
        x: SIDEBAR_WIDTH,
        y: 0.0,
        w: LOGICAL_WIDTH - SIDEBAR_WIDTH,
        h: 220.0,
        top_color: [22, 62, 46, 255],
        bottom_color: BG_BASE,
    });

    let seed_url = non_empty_url(&state.radio.image_url)
        .or_else(|| state.radio.tracks.first().and_then(|t| t.album.best_image_url()));
    push_cover_art(
        dl,
        CONTENT_X,
        28.0,
        124.0,
        124.0,
        10.0,
        [68, 192, 124],
        0,
        if seed_url.is_none() { Some(IconId::Radio) } else { None },
        seed_url,
    );

    let radio_badge = match lang {
        Lang::Ru => "РАДИОСТАНЦИЯ",
        Lang::En => "RADIO STATION",
    };
    push_text(dl, CONTENT_X + 144.0, 28.0, 11.0, true, SPOTIFY_GREEN, radio_badge, 240.0);
    push_text(dl, CONTENT_X + 144.0, 46.0, 28.0, true, TEXT_PRIMARY, &state.radio.title, 720.0);
    push_text(dl, CONTENT_X + 144.0, 82.0, 14.0, false, TEXT_SECONDARY, &state.radio.subtitle, 720.0);

    let play_radio_label = match lang {
        Lang::Ru => s.detail_start_radio,
        Lang::En => "Play Radio",
    };
    let queue_all_label = match lang {
        Lang::Ru => "В очередь",
        Lang::En => "Queue All",
    };

    let b0_x = CONTENT_X + 144.0;
    let b0_w = (measure_text_width(play_radio_label, 14.0, true) + 56.0).max(150.0);
    let btn0_focus = state.focus == FocusZone::RadioActions(0);
    push_rect(dl, b0_x, 112.0, b0_w, 38.0, 19.0, SPOTIFY_GREEN);
    if btn0_focus {
        push_stroke(dl, b0_x, 112.0, b0_w, 38.0, 19.0, 2.5, FOCUS_WHITE);
    }
    push_icon(dl, b0_x + 16.0, 123.0, 16.0, ON_ACCENT, IconId::Play);
    push_text(dl, b0_x + 38.0, 122.0, 14.0, true, ON_ACCENT, play_radio_label, b0_w - 46.0);

    let b1_x = b0_x + b0_w + 12.0;
    let b1_w = (measure_text_width(queue_all_label, 14.0, true) + 56.0).max(146.0);
    let btn1_focus = state.focus == FocusZone::RadioActions(1);
    push_rect(dl, b1_x, 112.0, b1_w, 38.0, 19.0, SURFACE);
    push_stroke(
        dl,
        b1_x,
        112.0,
        b1_w,
        38.0,
        19.0,
        if btn1_focus { 2.5 } else { 1.0 },
        if btn1_focus { FOCUS_WHITE } else { BORDER_SUBTLE },
    );
    push_icon(dl, b1_x + 16.0, 123.0, 16.0, TEXT_PRIMARY, IconId::Queue);
    push_text(dl, b1_x + 38.0, 122.0, 14.0, true, TEXT_PRIMARY, queue_all_label, b1_w - 46.0);

    let r_palette = [
        [114, 202, 144],
        [214, 160, 114],
        [130, 178, 224],
        [214, 184, 98],
        [188, 138, 216],
        [130, 202, 184],
    ];
    for (idx, tr) in state.radio.tracks.iter().take(6).enumerate() {
        let y = 176.0 + idx as f32 * 72.0;
        let focused = state.focus == FocusZone::RadioTracks(idx);
        push_rect(
            dl,
            CONTENT_X,
            y,
            CONTENT_WIDTH,
            62.0,
            8.0,
            if focused { SURFACE_HOVER } else { SURFACE },
        );
        if focused {
            push_stroke(dl, CONTENT_X, y, CONTENT_WIDTH, 62.0, 8.0, 2.5, FOCUS_WHITE);
        }
        push_text_centered(
            dl,
            CONTENT_X + 8.0,
            y,
            30.0,
            62.0,
            14.0,
            true,
            TEXT_MUTED,
            format!("{}", idx + 1),
        );
        push_cover_art(
            dl,
            CONTENT_X + 46.0,
            y + 9.0,
            44.0,
            44.0,
            6.0,
            r_palette[idx % r_palette.len()],
            idx + 1,
            None,
            tr.album.best_image_url(),
        );
        push_text(dl, CONTENT_X + 104.0, y + 12.0, 15.5, true, TEXT_PRIMARY, &tr.name, 620.0);
        push_text(dl, CONTENT_X + 104.0, y + 35.0, 13.0, false, TEXT_SECONDARY, tr.artists_display(), 620.0);
        push_text_right(dl, CONTENT_RIGHT - 20.0, y + 22.0, 13.5, false, TEXT_MUTED, tr.duration_display(), 64.0);
    }
}

fn render_jam(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    dl.push(DrawCmd::GradientRect {
        x: SIDEBAR_WIDTH,
        y: 0.0,
        w: LOGICAL_WIDTH - SIDEBAR_WIDTH,
        h: 220.0,
        top_color: [22, 34, 44, 255],
        bottom_color: BG_BASE,
    });

    push_rect(dl, CONTENT_X, 24.0, CONTENT_WIDTH, 594.0, 14.0, BG_PANEL);
    push_stroke(dl, CONTENT_X, 24.0, CONTENT_WIDTH, 594.0, 14.0, 1.0, BORDER_FAINT);

    // Header: Back + Host's Jam
    let back_focus = state.focus == FocusZone::JamControls(0);
    push_rect(
        dl,
        CONTENT_X + 24.0,
        50.0,
        40.0,
        40.0,
        20.0,
        if back_focus { SURFACE_HOVER } else { SURFACE },
    );
    if back_focus {
        push_stroke(dl, CONTENT_X + 24.0, 50.0, 40.0, 40.0, 20.0, 2.5, FOCUS_WHITE);
    }
    push_icon(dl, CONTENT_X + 34.0, 60.0, 20.0, TEXT_PRIMARY, IconId::Back);

    let host_title = match lang {
        Lang::Ru => format!("Джем: {}", state.jam.host_name),
        Lang::En => format!("{}'s Jam", state.jam.host_name),
    };
    push_text(dl, CONTENT_X + 78.0, 56.0, 24.0, true, TEXT_PRIMARY, host_title, 480.0);

    // End Jam pill
    let end_focus = state.focus == FocusZone::JamControls(1);
    let end_w = (measure_text_width(s.jam_leave, 14.0, true) + 56.0).max(150.0);
    let end_x = CONTENT_RIGHT - 28.0 - end_w;
    push_rect(dl, end_x, 50.0, end_w, 40.0, 20.0, SURFACE);
    push_stroke(
        dl,
        end_x,
        50.0,
        end_w,
        40.0,
        20.0,
        if end_focus { 2.5 } else { 1.0 },
        if end_focus { FOCUS_WHITE } else { BORDER_SUBTLE },
    );
    push_icon(dl, end_x + 16.0, 61.0, 18.0, TEXT_PRIMARY, IconId::Jam);
    push_text(dl, end_x + 42.0, 61.0, 14.0, true, TEXT_PRIMARY, s.jam_leave, end_w - 50.0);

    // Left instructions + guest avatars + View Guests button
    let join_title = match lang {
        Lang::Ru => "Присоединиться к Джему",
        Lang::En => "Join the Jam",
    };
    push_text(dl, CONTENT_X + 36.0, 144.0, 30.0, true, TEXT_PRIMARY, join_title, 480.0);
    push_text(dl, CONTENT_X + 36.0, 190.0, 16.0, false, TEXT_SECONDARY, s.jam_scan_qr, 500.0);
    let jam_sub = match lang {
        Lang::Ru => "Участники смогут добавлять треки в общую очередь.",
        Lang::En => "Everyone in the Jam can add songs to the shared queue.",
    };
    push_text(dl, CONTENT_X + 36.0, 218.0, 14.0, false, TEXT_MUTED, jam_sub, 500.0);

    let av_colors = [SPOTIFY_GREEN, [120, 150, 230, 255], [220, 145, 95, 255]];
    for (i, g) in state.jam.guests.iter().take(4).enumerate() {
        let ax = CONTENT_X + 36.0 + i as f32 * 36.0;
        let ay = 286.0;
        push_rect(dl, ax, ay, 40.0, 40.0, 20.0, av_colors[i % av_colors.len()]);
        push_stroke(dl, ax, ay, 40.0, 40.0, 20.0, 2.0, BG_PANEL);
        let init = g
            .display_name
            .chars()
            .next()
            .unwrap_or('G')
            .to_uppercase()
            .to_string();
        push_text_centered(dl, ax, ay, 40.0, 40.0, 15.0, true, ON_ACCENT, init);
    }

    let guests_focus = state.focus == FocusZone::JamControls(2);
    let guests_label = format!("{} ({})", s.jam_guests, state.jam.guests.len());
    let guests_w = (measure_text_width(&guests_label, 15.0, true) + 52.0).max(200.0);
    push_rect(dl, CONTENT_X + 36.0, 390.0, guests_w, 46.0, 23.0, SURFACE);
    push_stroke(
        dl,
        CONTENT_X + 36.0,
        390.0,
        guests_w,
        46.0,
        23.0,
        if guests_focus { 2.5 } else { 1.0 },
        if guests_focus { FOCUS_WHITE } else { BORDER_SUBTLE },
    );
    push_text_centered(dl, CONTENT_X + 36.0, 390.0, guests_w, 46.0, 15.0, true, TEXT_PRIMARY, guests_label);

    if state.show_jam_guests {
        for (i, g) in state.jam.guests.iter().take(3).enumerate() {
            push_text(
                dl,
                CONTENT_X + 36.0,
                454.0 + i as f32 * 24.0,
                14.0,
                g.is_host,
                if g.is_host { SPOTIFY_GREEN } else { TEXT_PRIMARY },
                &g.display_name,
                380.0,
            );
        }
    }

    // Right: High-contrast white-boxed QR code (`x = 870..1190, y = 148..468`)
    let qr_box_x = 870.0;
    let qr_box_y = 148.0;
    let qr_box_sz = 320.0;
    push_rect(dl, qr_box_x, qr_box_y, qr_box_sz, qr_box_sz, 14.0, [255, 255, 255, 255]);
    if let Ok(qr) = QrCode::encode(&state.jam.join_url) {
        dl.push(DrawCmd::QrMatrix {
            x: qr_box_x + 16.0,
            y: qr_box_y + 16.0,
            size: qr_box_sz - 32.0,
            modules_side: qr.size,
            modules: qr.modules,
        });
    }
    let qr_caption = match lang {
        Lang::Ru => "Сканируйте в приложении Spotify",
        Lang::En => "Scan with the Spotify app",
    };
    push_text_centered(dl, qr_box_x, qr_box_y + qr_box_sz + 14.0, qr_box_sz, 22.0, 13.0, false, TEXT_MUTED, qr_caption);
}

fn render_devices(state: &UiState, s: &Strings, _lang: Lang, dl: &mut DrawList) {
    push_text(dl, CONTENT_X, 24.0, 26.0, true, TEXT_PRIMARY, s.devices_title, 680.0);
    push_text(dl, CONTENT_X, 60.0, 14.0, false, TEXT_MUTED, s.devices_select_hint, 680.0);

    if state.devices.is_empty() {
        push_text(dl, CONTENT_X, 128.0, 17.0, false, TEXT_MUTED, s.devices_none, 600.0);
        return;
    }

    for (idx, dev) in state.devices.iter().take(5).enumerate() {
        let y = 104.0 + idx as f32 * 92.0;
        let focused = state.focus == FocusZone::DevicesList(idx);
        push_rect(
            dl,
            CONTENT_X,
            y,
            CONTENT_WIDTH,
            78.0,
            10.0,
            if focused { SURFACE_HOVER } else { SURFACE },
        );
        if focused {
            push_stroke(dl, CONTENT_X, y, CONTENT_WIDTH, 78.0, 10.0, 2.5, FOCUS_WHITE);
        } else if dev.is_active {
            push_stroke(dl, CONTENT_X, y, CONTENT_WIDTH, 78.0, 10.0, 1.5, SPOTIFY_GREEN);
        }

        let col = if dev.is_active { SPOTIFY_GREEN } else { TEXT_PRIMARY };
        push_icon(dl, CONTENT_X + 22.0, y + 23.0, 32.0, col, IconId::Devices);
        push_text(dl, CONTENT_X + 74.0, y + 16.0, 17.5, true, col, &dev.name, 520.0);
        let status = if dev.is_active {
            format!("{} · {} · {} {}%", s.devices_current, dev.kind, s.player_volume, dev.volume_percent)
        } else {
            format!("{} · {} {}%", dev.kind, s.player_volume, dev.volume_percent)
        };
        push_text(dl, CONTENT_X + 74.0, y + 44.0, 13.0, false, TEXT_SECONDARY, status, 520.0);

        push_icon(dl, CONTENT_RIGHT - 306.0, y + 29.0, 19.0, TEXT_SECONDARY, IconId::Volume);
        push_rect(dl, CONTENT_RIGHT - 276.0, y + 35.0, 200.0, 7.0, 3.5, SURFACE_ACTIVE);
        let vw = (200.0 * (dev.volume_percent as f32 / 100.0)).max(6.0);
        push_rect(dl, CONTENT_RIGHT - 276.0, y + 35.0, vw, 7.0, 3.5, col);
        push_text_right(
            dl,
            CONTENT_RIGHT - 22.0,
            y + 30.0,
            13.0,
            true,
            TEXT_SECONDARY,
            format!("{}%", dev.volume_percent),
            48.0,
        );
    }
}

fn render_login(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    dl.push(DrawCmd::GradientRect {
        x: 0.0,
        y: 0.0,
        w: LOGICAL_WIDTH,
        h: LOGICAL_HEIGHT,
        top_color: [16, 46, 30, 255],
        bottom_color: BG_BASE,
    });

    // Brand mark
    push_rect(dl, 72.0, 44.0, 32.0, 32.0, 16.0, SPOTIFY_GREEN);
    push_icon(dl, 80.0, 51.5, 17.0, ON_ACCENT, IconId::Play);
    push_text(dl, 114.0, 47.0, 22.0, true, TEXT_PRIMARY, "SpotiRust", 240.0);

    push_text(dl, 72.0, 108.0, 36.0, true, TEXT_PRIMARY, s.auth_title, 620.0);

    // Step 1
    push_rect(dl, 72.0, 168.0, 26.0, 26.0, 13.0, SPOTIFY_GREEN);
    push_text_centered(dl, 72.0, 168.0, 26.0, 26.0, 14.0, true, ON_ACCENT, "1");
    push_text(dl, 110.0, 170.0, 16.5, false, TEXT_SECONDARY, s.auth_scan_qr, 570.0);

    // Pairing URL box
    push_rect(dl, 72.0, 210.0, 600.0, 50.0, 10.0, SURFACE);
    push_stroke(dl, 72.0, 210.0, 600.0, 50.0, 10.0, 1.0, BORDER_FAINT);
    push_text(dl, 92.0, 224.0, 17.5, true, SPOTIFY_GREEN, &state.login_pairing_url, 560.0);

    // Step 2
    push_rect(dl, 72.0, 286.0, 26.0, 26.0, 13.0, SURFACE_HOVER);
    push_text_centered(dl, 72.0, 286.0, 26.0, 26.0, 14.0, true, TEXT_PRIMARY, "2");
    let step2_txt = match lang {
        Lang::Ru => "Подтвердите вход в Spotify на телефоне — ТВ войдёт автоматически.",
        Lang::En => "Authorize Spotify on your phone. Your TV will sign in automatically.",
    };
    push_text(dl, 110.0, 288.0, 16.5, false, TEXT_SECONDARY, step2_txt, 570.0);

    if !state.client_id_status.trim().is_empty() {
        let status_w = (measure_text_width(&state.client_id_status, 13.5, true) + 70.0).clamp(320.0, 520.0);
        push_rect(dl, 72.0, 348.0, status_w, 42.0, 21.0, BG_PANEL);
        push_stroke(dl, 72.0, 348.0, status_w, 42.0, 21.0, 1.0, with_alpha(SPOTIFY_GREEN, 100));
        push_icon(dl, 90.0, 358.0, 20.0, SPOTIFY_GREEN, IconId::Check);
        push_text(dl, 120.0, 360.0, 13.5, true, TEXT_PRIMARY, &state.client_id_status, status_w - 60.0);
    }

    let refresh_label = match lang { Lang::Ru => "Обновить QR", Lang::En => "Refresh QR" };
    let preview_label = match lang { Lang::Ru => "Язык: RU / EN", Lang::En => "Language: EN / RU" };

    let b0 = state.focus == FocusZone::LoginActions(0);
    push_rect(dl, 72.0, 442.0, 210.0, 50.0, 25.0, SPOTIFY_GREEN);
    if b0 {
        push_stroke(dl, 72.0, 442.0, 210.0, 50.0, 25.0, 3.0, FOCUS_WHITE);
    }
    push_text_centered(dl, 72.0, 442.0, 210.0, 50.0, 15.5, true, ON_ACCENT, refresh_label);

    let b1 = state.focus == FocusZone::LoginActions(1);
    push_rect(dl, 302.0, 442.0, 210.0, 50.0, 25.0, SURFACE);
    push_stroke(
        dl,
        302.0,
        442.0,
        210.0,
        50.0,
        25.0,
        if b1 { 3.0 } else { 1.0 },
        if b1 { FOCUS_WHITE } else { BORDER_SUBTLE },
    );
    push_text_centered(dl, 302.0, 442.0, 210.0, 50.0, 15.5, true, TEXT_PRIMARY, preview_label);

    // High-contrast scannable white QR box (`x: 755..1125, y: 145..515`)
    push_rect(dl, 755.0, 145.0, 370.0, 370.0, 16.0, [255, 255, 255, 255]);
    if let Ok(qr) = QrCode::encode(&state.login_auth_url) {
        dl.push(DrawCmd::QrMatrix {
            x: 770.0,
            y: 160.0,
            size: 340.0,
            modules_side: qr.size,
            modules: qr.modules,
        });
    }
    push_text_centered(dl, 755.0, 530.0, 370.0, 24.0, 13.0, false, TEXT_MUTED, s.auth_waiting);
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotirust_core::models::ImageRef;

    #[test]
    fn test_artwork_texture_id_matches_fnv1a_64() {
        let url = "https://i.scdn.co/image/ab67616d0000b2730123456789abcdef";
        let mut expected: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in url.as_bytes() {
            expected ^= b as u64;
            expected = expected.wrapping_mul(0x0100_0000_01b3);
        }
        assert_eq!(artwork_texture_id(url), expected);
    }

    #[test]
    fn test_real_artwork_emits_draw_cmd_image_across_screens() {
        let track_url = "https://i.scdn.co/image/track_cover_640";
        let shortcut_url = "https://i.scdn.co/image/shortcut_cover_300";
        let shelf_url = "https://i.scdn.co/image/shelf_cover_300";
        let playlist_url = "https://i.scdn.co/image/playlist_cover_300";
        let radio_url = "https://i.scdn.co/image/radio_seed_300";

        let mut st = UiState::demo_for_screen(ScreenId::Home);
        if let Some(ref mut tr) = st.playback.track {
            tr.album.images = vec![ImageRef { url: track_url.into(), width: 640, height: 640 }];
        }
        if let Some(sc) = st.home.shortcuts.first_mut() {
            sc.image_url = shortcut_url.into();
        }
        if let Some(sh) = st.home.shelves.first_mut() {
            if let Some(it) = sh.items.first_mut() {
                it.image_url = shelf_url.into();
            }
        }
        if let Some(pl) = st.playlists.first_mut() {
            pl.images = vec![ImageRef { url: playlist_url.into(), width: 300, height: 300 }];
        }
        for tr in &mut st.queue_up_next {
            tr.album.images = vec![ImageRef { url: track_url.into(), width: 300, height: 300 }];
        }
        for tr in &mut st.liked_tracks {
            tr.album.images = vec![ImageRef { url: track_url.into(), width: 300, height: 300 }];
        }
        for tr in &mut st.search_results.tracks {
            tr.album.images = vec![ImageRef { url: track_url.into(), width: 300, height: 300 }];
        }
        st.radio.image_url = radio_url.into();
        for tr in &mut st.radio.tracks {
            tr.album.images = vec![ImageRef { url: track_url.into(), width: 300, height: 300 }];
        }

        let has_tex = |cmds: &[DrawCmd], url: &str| -> bool {
            let tid = artwork_texture_id(url);
            cmds.iter().any(|c| matches!(c, DrawCmd::Image { texture_id, .. } if *texture_id == tid))
        };

        // Home: player bar + shortcut + shelf + sidebar playlist
        st.screen = ScreenId::Home;
        let home_cmds = build_ui_draw_list(&st);
        assert!(has_tex(&home_cmds, track_url), "Home player bar must emit DrawCmd::Image");
        assert!(has_tex(&home_cmds, shortcut_url), "Home shortcut must emit DrawCmd::Image");
        assert!(has_tex(&home_cmds, shelf_url), "Home shelf must emit DrawCmd::Image");
        assert!(has_tex(&home_cmds, playlist_url), "Sidebar playlist must emit DrawCmd::Image");

        // NowPlaying
        st.screen = ScreenId::NowPlaying;
        let np_cmds = build_ui_draw_list(&st);
        assert!(has_tex(&np_cmds, track_url), "NowPlaying must emit DrawCmd::Image");

        // Lyrics
        st.screen = ScreenId::Lyrics;
        let lyr_cmds = build_ui_draw_list(&st);
        assert!(has_tex(&lyr_cmds, track_url), "Lyrics header must emit DrawCmd::Image");

        // Queue
        st.screen = ScreenId::Queue;
        let q_cmds = build_ui_draw_list(&st);
        assert!(has_tex(&q_cmds, track_url), "Queue must emit DrawCmd::Image");

        // Library
        st.screen = ScreenId::Library;
        let lib_cmds = build_ui_draw_list(&st);
        assert!(has_tex(&lib_cmds, track_url), "Library must emit DrawCmd::Image");

        // Search
        st.screen = ScreenId::Search;
        let sr_cmds = build_ui_draw_list(&st);
        assert!(has_tex(&sr_cmds, track_url), "Search results must emit DrawCmd::Image");

        // Radio
        st.screen = ScreenId::Radio;
        let rad_cmds = build_ui_draw_list(&st);
        assert!(has_tex(&rad_cmds, radio_url), "Radio seed must emit DrawCmd::Image");
        assert!(has_tex(&rad_cmds, track_url), "Radio track must emit DrawCmd::Image");
        if let Ok(dir) = std::env::var("SPOTIRUST_RENDER_DIR") {
            let _ = crate::software::render_all_demo_screens(std::path::Path::new(&dir))
                .expect("render_all_demo_screens");
        }
    }
}
