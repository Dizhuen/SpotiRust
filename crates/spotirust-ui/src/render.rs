//! Translates `UiState` into `Vec<spotirust_webos::DrawCmd>` in 1280×720 logical
//! coordinates for both hardware GLES2 (`WebOsSurface`) and 1080p `SoftwareRenderer`.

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
    // Base #121212 background
    push_rect(dl, 0.0, 0.0, LOGICAL_WIDTH, LOGICAL_HEIGHT, 0.0, BG_BASE);

    match state.screen {
        ScreenId::Home => render_home(state, s, lang, dl),
        ScreenId::NowPlaying => render_now_playing(state, s, lang, dl),
        ScreenId::Lyrics => render_lyrics(state, s, lang, dl),
        ScreenId::Queue => render_queue(state, s, lang, dl),
        ScreenId::Library => render_library(state, s, lang, dl),
        ScreenId::Search => render_search(state, s, lang, dl),
        ScreenId::Radio => render_radio(state, s, lang, dl),
        ScreenId::Jam => render_jam(state, s, lang, dl),
        ScreenId::Devices => render_devices(state, s, lang, dl),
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
        (SPOTIFY_GREEN_BRIGHT, trimmed.to_string())
    } else {
        return;
    };

    let tw = measure_text_width(&text, 13.0, true);
    let pill_w = (tw + 52.0).clamp(220.0, 760.0);
    let pill_h = 34.0;
    let pill_x = (LOGICAL_WIDTH - pill_w) * 0.5;
    let pill_y = match state.screen {
        ScreenId::NowPlaying | ScreenId::Lyrics => 28.0,
        _ => 676.0,
    };

    push_rect(dl, pill_x, pill_y, pill_w, pill_h, 17.0, SURFACE_GLASS);
    push_stroke(dl, pill_x, pill_y, pill_w, pill_h, 17.0, 1.5, with_alpha(accent, 190));
    push_rect(dl, pill_x + 14.0, pill_y + 12.0, 10.0, 10.0, 5.0, accent);
    push_text(
        dl,
        pill_x + 32.0,
        pill_y + 9.0,
        13.0,
        true,
        TEXT_PRIMARY,
        text,
        pill_w - 46.0,
    );
}

/// Renders a clean rounded procedural album/playlist cover without a giant Play
/// triangle placeholder. Uses layered rounded shapes so corners stay crisp.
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
) {
    let base = [
        clamp_u8_add(rgb[0], -18),
        clamp_u8_add(rgb[1], -18),
        clamp_u8_add(rgb[2], -18),
        255,
    ];
    let hi = [
        clamp_u8_add(rgb[0], 34),
        clamp_u8_add(rgb[1], 34),
        clamp_u8_add(rgb[2], 34),
        96,
    ];
    let lo = [
        (rgb[0] / 4).max(10),
        (rgb[1] / 4).max(10),
        (rgb[2] / 4).max(10),
        148,
    ];
    let accent = [
        clamp_u8_add(rgb[0], 54),
        clamp_u8_add(rgb[1], 40),
        clamp_u8_add(rgb[2], 54),
        68,
    ];

    push_rect(dl, x, y, w, h, radius, base);

    // Soft upper highlight band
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

    // Subtle geometric artwork motif (varies deterministically by seed)
    if w >= 40.0 && h >= 40.0 && emblem.is_none() {
        let min_d = w.min(h);
        match seed % 4 {
            0 => {
                // Vinyl / orbital disc motif
                let d1 = min_d * 0.58;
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
                // Overlapping twin spheres
                let d = min_d * 0.44;
                push_rect(dl, x + w * 0.16, y + h * 0.18, d, d, d * 0.5, accent);
                push_rect(dl, x + w * 0.42, y + h * 0.36, d, d, d * 0.5, lo);
            }
            2 => {
                // Minimalist horizontal soundwave bars
                let bar_w = (w * 0.10).max(4.0);
                let gap = bar_w * 0.7;
                let total = bar_w * 4.0 + gap * 3.0;
                let bx0 = x + (w - total) * 0.5;
                let heights = [0.28f32, 0.52, 0.38, 0.46];
                for (i, hf) in heights.iter().enumerate() {
                    let bh = min_d * *hf;
                    push_rect(
                        dl,
                        bx0 + i as f32 * (bar_w + gap),
                        y + (h - bh) * 0.5,
                        bar_w,
                        bh,
                        bar_w * 0.5,
                        accent,
                    );
                }
            }
            _ => {
                // Nested rounded frame motif
                let inset = min_d * 0.20;
                push_rect(
                    dl,
                    x + inset,
                    y + inset,
                    (w - inset * 2.0).max(4.0),
                    (h - inset * 2.0).max(4.0),
                    (radius * 0.8).max(4.0),
                    accent,
                );
            }
        }
    }

    // Subtle bottom shadow strip for depth
    push_rect(
        dl,
        x + 1.0,
        y + h * 0.62,
        (w - 2.0).max(1.0),
        (h * 0.38 - 1.0).max(1.0),
        inner_r,
        lo,
    );

    if let Some(icon) = emblem {
        let icon_sz = (w.min(h) * 0.44).clamp(16.0, 52.0);
        push_icon(
            dl,
            x + (w - icon_sz) * 0.5,
            y + (h - icon_sz) * 0.5,
            icon_sz,
            [255, 255, 255, 235],
            icon,
        );
    }

    if radius >= 2.0 {
        push_stroke(dl, x, y, w, h, radius, 1.0, BORDER_FAINT);
    }
}

fn library_tab_label(tab: LibraryTab, s: &Strings) -> &'static str {
    match tab {
        LibraryTab::LikedSongs => s.library_liked_songs,
        LibraryTab::Playlists => s.library_playlists,
        LibraryTab::Albums => s.library_albums,
        LibraryTab::Artists => s.library_artists,
        LibraryTab::Shows => s.library_podcasts,
    }
}

fn library_tab_icon(tab: LibraryTab) -> IconId {
    match tab {
        LibraryTab::LikedSongs => IconId::HeartFilled,
        LibraryTab::Playlists => IconId::Queue,
        LibraryTab::Albums => IconId::Library,
        LibraryTab::Artists => IconId::Jam,
        LibraryTab::Shows => IconId::Radio,
    }
}

fn search_filter_label(filter: SearchFilter, s: &Strings, lang: Lang) -> &'static str {
    match filter {
        SearchFilter::All => match lang {
            Lang::Ru => "Все",
            Lang::En => "All",
        },
        SearchFilter::Tracks => s.search_tracks,
        SearchFilter::Artists => s.search_artists,
        SearchFilter::Albums => s.search_albums,
        SearchFilter::Playlists => s.search_playlists,
    }
}

fn render_top_bar(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    // Mini Now Playing pill top-left (x: 32..256, y: 14..62)
    let mini_focused = state.focus == FocusZone::MiniPlayer;
    push_rect(dl, 32.0, 14.0, 224.0, 48.0, 24.0, SURFACE_PILL);
    push_stroke(
        dl,
        32.0,
        14.0,
        224.0,
        48.0,
        24.0,
        if mini_focused { 2.5 } else { 1.0 },
        if mini_focused { FOCUS_WHITE } else { BORDER_FAINT },
    );
    push_cover_art(dl, 40.0, 20.0, 36.0, 36.0, 18.0, [202, 102, 70], 0, None);
    let (title, artist) = match &state.playback.track {
        Some(t) => (t.name.as_str(), t.artists_display()),
        None => (s.player_nothing_playing, "SpotiRust TV".to_string()),
    };
    push_text(dl, 84.0, 20.0, 13.0, true, TEXT_PRIMARY, title, 132.0);
    push_text(dl, 84.0, 38.0, 11.0, false, TEXT_SECONDARY, artist, 132.0);
    let play_icon = if state.playback.is_playing {
        IconId::Pause
    } else {
        IconId::Play
    };
    push_icon(
        dl,
        226.0,
        29.0,
        17.0,
        if state.playback.is_playing {
            SPOTIFY_GREEN
        } else {
            TEXT_PRIMARY
        },
        play_icon,
    );

    // Center navigation pills: Home, Search, Your Library
    let nav_defs = [
        (0usize, s.nav_home, IconId::Home, ScreenId::Home),
        (1usize, s.nav_search, IconId::Search, ScreenId::Search),
        (2usize, s.nav_library, IconId::Library, ScreenId::Library),
    ];
    let mut widths = [0.0f32; 3];
    let mut total_w = 0.0f32;
    for (i, (_, label, _, _)) in nav_defs.iter().enumerate() {
        let tw = measure_text_width(label, 15.0, true);
        widths[i] = (tw + 58.0).max(104.0);
        total_w += widths[i];
    }
    let nav_gap = 12.0;
    total_w += nav_gap * 2.0;
    let mut cursor_x = ((LOGICAL_WIDTH - total_w) * 0.5).clamp(350.0, 440.0);

    for (i, (idx, label, icon, scr)) in nav_defs.iter().enumerate() {
        let w = widths[i];
        let x = cursor_x;
        let active = state.screen == *scr;
        let focused = state.focus == FocusZone::TopNav(*idx);
        if active {
            push_rect(dl, x, 16.0, w, 44.0, 22.0, SURFACE_ALT);
        } else if focused {
            push_rect(dl, x, 16.0, w, 44.0, 22.0, SURFACE);
        }
        if focused {
            push_stroke(dl, x, 16.0, w, 44.0, 22.0, 2.5, FOCUS_WHITE);
        }
        let col = if active || focused {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        };
        push_icon(dl, x + 15.0, 28.0, 19.0, col, *icon);
        push_text(dl, x + 42.0, 28.0, 15.0, active || focused, col, *label, w - 50.0);
        cursor_x += w + nav_gap;
    }

    // Right user profile pill (x: 1028..1248, y: 14..62)
    push_rect(dl, 1028.0, 14.0, 220.0, 48.0, 24.0, SURFACE_PILL);
    push_stroke(dl, 1028.0, 14.0, 220.0, 48.0, 24.0, 1.0, BORDER_FAINT);
    push_rect(dl, 1036.0, 21.0, 34.0, 34.0, 17.0, SPOTIFY_GREEN);
    let display_name = if state.user.display_name.trim().is_empty() {
        "Spotify"
    } else {
        state.user.display_name.as_str()
    };
    let initial = display_name
        .chars()
        .next()
        .unwrap_or('S')
        .to_uppercase()
        .to_string();
    push_text_centered(dl, 1036.0, 21.0, 34.0, 34.0, 16.0, true, BG_BASE, initial);
    let welcome = match lang {
        Lang::Ru => format!("Привет, {}", display_name),
        Lang::En => format!("Welcome {}", display_name),
    };
    push_text(dl, 1080.0, 29.0, 14.0, true, TEXT_PRIMARY, welcome, 156.0);
}

fn render_home(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    // Ambient hero glow derived from hero accent color
    let hero_rgb = state
        .home
        .hero
        .as_ref()
        .map(|h| h.accent_rgb)
        .unwrap_or([160, 74, 54]);
    let glow_top = [
        (hero_rgb[0] / 2).max(28),
        (hero_rgb[1] / 2).max(20),
        (hero_rgb[2] / 2).max(20),
        225,
    ];
    dl.push(DrawCmd::GradientRect {
        x: 0.0,
        y: 0.0,
        w: LOGICAL_WIDTH,
        h: 280.0,
        top_color: glow_top,
        bottom_color: BG_BASE,
    });
    render_top_bar(state, s, lang, dl);

    // Hero section: large bold title & subtitle on left, softly blended square cover on right
    if let Some(ref hero) = state.home.hero {
        let halo_col = [hero.accent_rgb[0], hero.accent_rgb[1], hero.accent_rgb[2], 38];
        push_rect(dl, 1044.0, 70.0, 194.0, 194.0, 16.0, halo_col);
        push_cover_art(
            dl,
            1054.0,
            80.0,
            174.0,
            174.0,
            12.0,
            hero.accent_rgb,
            0,
            None,
        );

        let kicker = match lang {
            Lang::Ru => s.home_featured,
            Lang::En => "FEATURED ALBUM",
        };
        push_text(dl, 48.0, 104.0, 12.0, true, SPOTIFY_GREEN_BRIGHT, kicker, 300.0);
        push_text(dl, 48.0, 126.0, 42.0, true, TEXT_PRIMARY, &hero.title, 900.0);
        push_icon(dl, 48.0, 184.0, 18.0, SPOTIFY_GREEN, IconId::Play);
        push_text(dl, 74.0, 184.0, 16.0, false, TEXT_SECONDARY, &hero.subtitle, 860.0);
    }

    // 2x4 Quick-access horizontal shortcut cards (y: 266..406 -> 399..609 in 1080p)
    let card_w = 284.0;
    let card_h = 64.0;
    let gap_x = 16.0;
    let gap_y = 12.0;
    let start_x = 48.0;
    let start_y = 266.0;

    for (idx, card) in state.home.shortcuts.iter().take(8).enumerate() {
        let col = (idx % 4) as f32;
        let row = (idx / 4) as f32;
        let x = start_x + col * (card_w + gap_x);
        let y = start_y + row * (card_h + gap_y);
        let focused = state.focus == FocusZone::Shortcuts(idx);

        push_rect(
            dl,
            x,
            y,
            card_w,
            card_h,
            8.0,
            if focused { SURFACE_ALT } else { SURFACE },
        );
        let emblem = match card.kind {
            ContentKind::LikedSongs => Some(IconId::HeartFilled),
            _ => None,
        };
        push_cover_art(dl, x + 6.0, y + 6.0, 52.0, 52.0, 6.0, card.accent_rgb, idx + 1, emblem);
        push_text(dl, x + 70.0, y + 13.0, 15.0, true, TEXT_PRIMARY, &card.title, card_w - 82.0);
        push_text(
            dl,
            x + 70.0,
            y + 36.0,
            12.0,
            false,
            TEXT_SECONDARY,
            &card.subtitle,
            card_w - 82.0,
        );

        if focused {
            push_stroke(dl, x, y, card_w, card_h, 8.0, 3.0, FOCUS_WHITE);
        }
    }

    // "Made for you" shelf: fills full width evenly (5 cards -> 224px w / 200x200 square art;
    // 6+ cards -> 6 cards at 184px w / 160x160 square art) with zero empty right-edge gap!
    if let Some(shelf) = state.home.shelves.first() {
        let shelf_title = if shelf.id == "made_for_you" {
            s.home_made_for_you
        } else {
            shelf.title.as_str()
        };
        push_text(dl, 48.0, 422.0, 21.0, true, TEXT_PRIMARY, shelf_title, 480.0);

        let visible_count = shelf.items.len().min(6);
        let cols = if visible_count >= 6 { 6 } else { 5 };
        let item_gap = 16.0;
        let avail_w = LOGICAL_WIDTH - 96.0; // 48..1232 -> 1184px
        let item_w = (avail_w - item_gap * (cols as f32 - 1.0)) / cols as f32;
        let pad = 12.0;
        let cover_sz = item_w - pad * 2.0; // Strictly 1:1 square artwork (200x200 for 5, 160x160 for 6)
        let item_h = cover_sz + 52.0;
        let shelf_y = 454.0;

        for (idx, item) in shelf.items.iter().take(cols).enumerate() {
            let x = 48.0 + idx as f32 * (item_w + item_gap);
            let focused = state.focus == FocusZone::Shelf(idx);
            push_rect(
                dl,
                x,
                shelf_y,
                item_w,
                item_h,
                10.0,
                if focused { SURFACE } else { BG_ELEVATED },
            );
            push_cover_art(
                dl,
                x + pad,
                shelf_y + 10.0,
                cover_sz,
                cover_sz,
                8.0,
                item.accent_rgb,
                idx + 3,
                None,
            );
            push_text(
                dl,
                x + pad,
                shelf_y + 16.0 + cover_sz,
                14.5,
                true,
                TEXT_PRIMARY,
                &item.title,
                cover_sz,
            );
            push_text(
                dl,
                x + pad,
                shelf_y + 35.0 + cover_sz,
                11.5,
                false,
                TEXT_SECONDARY,
                &item.subtitle,
                cover_sz,
            );
            if focused {
                push_stroke(dl, x, shelf_y, item_w, item_h, 10.0, 3.0, FOCUS_WHITE);
            }
        }
    }
}

fn render_now_playing(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    // Official Spotify for TV: NO top navigation bar on Now Playing!
    dl.push(DrawCmd::GradientRect {
        x: 0.0,
        y: 0.0,
        w: LOGICAL_WIDTH,
        h: LOGICAL_HEIGHT,
        top_color: [78, 36, 44, 255],
        bottom_color: BG_DARKER,
    });

    // Top-left context header: PLAYING FROM <Album / Playlist>
    let ctx_title = state
        .playback
        .context
        .as_ref()
        .map(|c| c.title.as_str())
        .or_else(|| state.playback.track.as_ref().map(|t| t.album.name.as_str()))
        .unwrap_or("SpotiRust TV");
    let playing_from_label = match lang {
        Lang::Ru => "ИСТОЧНИК ВОСПРОИЗВЕДЕНИЯ",
        Lang::En => "PLAYING FROM",
    };
    push_text(dl, 88.0, 34.0, 11.0, true, TEXT_SUBTLE, playing_from_label, 420.0);
    push_text(dl, 88.0, 52.0, 17.0, true, TEXT_PRIMARY, ctx_title, 560.0);

    // Top-right active Connect device pill (rendered dynamically only when a device is known)
    if let Some(ref dev) = state.playback.device {
        if !dev.name.trim().is_empty() {
            let dev_tw = measure_text_width(&dev.name, 13.0, false).min(240.0);
            let pill_w = dev_tw + 48.0;
            let pill_x = LOGICAL_WIDTH - 88.0 - pill_w;
            push_rect(dl, pill_x, 36.0, pill_w, 34.0, 17.0, SURFACE_TRANSLUCENT);
            push_stroke(dl, pill_x, 36.0, pill_w, 34.0, 17.0, 1.0, BORDER_FAINT);
            push_icon(dl, pill_x + 12.0, 44.0, 17.0, SPOTIFY_GREEN, IconId::Devices);
            push_text(dl, pill_x + 36.0, 45.0, 13.0, false, TEXT_SECONDARY, &dev.name, 240.0);
        }
    }

    // Large square album art (300x300) with subtle shadow frame, NO giant Play triangle
    push_rect(dl, 84.0, 108.0, 308.0, 308.0, 16.0, [0, 0, 0, 90]);
    push_cover_art(dl, 88.0, 104.0, 300.0, 300.0, 12.0, [196, 94, 68], 0, None);

    let (title, artist, album, duration_ms, liked) = match &state.playback.track {
        Some(t) => (
            t.name.as_str(),
            t.artists_display(),
            t.album.name.as_str(),
            t.duration_ms.max(1),
            t.liked,
        ),
        None => (s.player_nothing_playing, String::new(), "", 180_000, false),
    };

    push_text(dl, 430.0, 152.0, 44.0, true, TEXT_PRIMARY, title, 760.0);
    push_text(dl, 430.0, 214.0, 24.0, false, TEXT_SECONDARY, artist, 760.0);
    push_text(dl, 430.0, 250.0, 17.0, false, TEXT_SUBTLE, album, 760.0);

    // Dynamic audio quality / output badge: built from live state fields (omitted if none exist)
    let dynamic_badge: Option<String> = if !state.audio_quality_badge.trim().is_empty() {
        Some(state.audio_quality_badge.clone())
    } else if let Some(ref dev) = state.playback.device {
        if !dev.kind.trim().is_empty() {
            Some(format!(
                "{} · {} {}%",
                dev.kind, s.player_volume, state.playback.volume_percent
            ))
        } else {
            None
        }
    } else {
        None
    };
    if let Some(badge_txt) = dynamic_badge {
        let bw = (measure_text_width(&badge_txt, 12.0, true) + 28.0).clamp(150.0, 420.0);
        push_rect(dl, 430.0, 296.0, bw, 30.0, 15.0, SURFACE_TRANSLUCENT);
        push_stroke(dl, 430.0, 296.0, bw, 30.0, 15.0, 1.0, with_alpha(SPOTIFY_GREEN, 90));
        push_text_centered(
            dl,
            430.0,
            296.0,
            bw,
            30.0,
            12.0,
            true,
            SPOTIFY_GREEN_BRIGHT,
            badge_txt,
        );
    }

    // Full-width progress bar with scrubber dot and exact timestamps
    let bar_x = 88.0;
    let bar_w = 1104.0;
    let bar_y = 456.0;
    let frac = (state.playback.progress_ms as f32 / duration_ms as f32).clamp(0.0, 1.0);
    let fill_w = (bar_w * frac).max(8.0);
    push_rect(dl, bar_x, bar_y, bar_w, 6.0, 3.0, [255, 255, 255, 48]);
    push_rect(dl, bar_x, bar_y, fill_w, 6.0, 3.0, SPOTIFY_GREEN);
    push_rect(dl, bar_x + fill_w - 7.0, bar_y - 4.0, 14.0, 14.0, 7.0, TEXT_PRIMARY);

    push_text(
        dl,
        bar_x,
        472.0,
        14.0,
        false,
        TEXT_SECONDARY,
        format_duration_ms(state.playback.progress_ms),
        100.0,
    );
    push_text_right(
        dl,
        bar_x + bar_w,
        472.0,
        14.0,
        false,
        TEXT_SECONDARY,
        format_duration_ms(duration_ms),
        100.0,
    );

    // Official Spotify for TV transport composition matching `NOW_PLAYING_VISUAL_ORDER`:
    // [5 (Like), 3 (Shuffle), 0 (Prev), 1 (Play/Pause), 2 (Next), 4 (Repeat), 6 (Lyrics), 7 (Queue), 8 (Radio), 9 (Devices)]
    let row_cy = 556.0;

    // 1. Left Heart / Like button (idx = 5)
    let like_focused = state.focus == FocusZone::NowPlayingControls(5);
    let like_x = 88.0;
    let like_y = row_cy - 28.0;
    push_rect(
        dl,
        like_x,
        like_y,
        56.0,
        56.0,
        28.0,
        if like_focused { SURFACE_HOVER } else { SURFACE_TRANSLUCENT },
    );
    if like_focused {
        push_stroke(dl, like_x, like_y, 56.0, 56.0, 28.0, 2.5, FOCUS_WHITE);
    }
    push_icon(
        dl,
        like_x + 14.0,
        like_y + 14.0,
        28.0,
        if liked { SPOTIFY_GREEN } else { TEXT_PRIMARY },
        if liked { IconId::HeartFilled } else { IconId::Heart },
    );
    if like_focused {
        let like_lbl = match (liked, lang) {
            (true, Lang::Ru) => "В любимых",
            (true, Lang::En) => "Liked",
            (false, Lang::Ru) => "Нравится",
            (false, Lang::En) => "Like",
        };
        push_text_centered(
            dl,
            like_x - 24.0,
            like_y + 62.0,
            104.0,
            18.0,
            12.0,
            true,
            TEXT_PRIMARY,
            like_lbl,
        );
    }

    // 2. Center rounded transport pill
    let pill_w = 456.0;
    let pill_h = 84.0;
    let pill_x = (LOGICAL_WIDTH - pill_w) * 0.5;
    let pill_y = row_cy - pill_h * 0.5;
    push_rect(dl, pill_x, pill_y, pill_w, pill_h, 42.0, SURFACE_TRANSLUCENT);
    push_stroke(dl, pill_x, pill_y, pill_w, pill_h, 42.0, 1.0, BORDER_FAINT);

    // Transport buttons inside pill: Shuffle (3), Prev (0), Play/Pause (1), Next (2), Repeat (4)
    let repeat_active = state.playback.repeat != RepeatMode::Off;
    let play_pause_icon = if state.playback.is_playing {
        IconId::Pause
    } else {
        IconId::Play
    };
    let play_pause_label = match (state.playback.is_playing, lang) {
        (true, Lang::Ru) => "Пауза",
        (true, Lang::En) => "Pause",
        (false, Lang::Ru) => s.detail_play,
        (false, Lang::En) => s.detail_play,
    };

    let pill_btns = [
        (3usize, pill_x + 28.0, 48.0, IconId::Shuffle, state.playback.shuffle, false),
        (0usize, pill_x + 106.0, 52.0, IconId::Prev, false, false),
        (1usize, pill_x + 194.0, 68.0, play_pause_icon, true, true),
        (2usize, pill_x + 298.0, 52.0, IconId::Next, false, false),
        (4usize, pill_x + 380.0, 48.0, IconId::Repeat, repeat_active, false),
    ];

    for (idx, bx, bsz, icon, active, is_primary) in pill_btns {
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
            let isz = 32.0;
            push_icon(dl, bx + (bsz - isz) * 0.5, by + (bsz - isz) * 0.5, isz, BG_BASE, icon);
        } else {
            if focused {
                push_rect(dl, bx, by, bsz, bsz, bsz * 0.5, SURFACE_HOVER);
                push_stroke(dl, bx, by, bsz, bsz, bsz * 0.5, 2.5, FOCUS_WHITE);
            }
            let isz = if bsz >= 52.0 { 26.0 } else { 22.0 };
            let col = if active { SPOTIFY_GREEN } else { TEXT_PRIMARY };
            push_icon(dl, bx + (bsz - isz) * 0.5, by + (bsz - isz) * 0.5, isz, col, icon);
            if active {
                push_rect(dl, bx + bsz * 0.5 - 2.5, by + bsz - 6.0, 5.0, 5.0, 2.5, SPOTIFY_GREEN);
            }
        }
    }

    // Accurate caption for the focused transport action inside the center pill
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
        push_text_centered(
            dl,
            pill_x,
            pill_y + pill_h + 10.0,
            pill_w,
            22.0,
            13.0,
            true,
            TEXT_SECONDARY,
            cap,
        );
    }

    // 3. Right auxiliary action buttons: Lyrics (6), Queue (7), Radio (8), Devices (9)
    let aux_btns = [
        (6usize, IconId::Lyrics, s.nav_lyrics),
        (7usize, IconId::Queue, s.nav_queue),
        (8usize, IconId::Radio, s.nav_radio),
        (9usize, IconId::Devices, s.nav_devices),
    ];
    let aux_sz = 50.0;
    let aux_gap = 14.0;
    let aux_start_x = 1192.0 - (4.0 * aux_sz + 3.0 * aux_gap);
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
            25.0,
            if focused { SURFACE_HOVER } else { SURFACE_TRANSLUCENT },
        );
        if focused {
            push_stroke(dl, bx, by, aux_sz, aux_sz, 25.0, 2.5, FOCUS_WHITE);
        }
        push_icon(dl, bx + 13.0, by + 13.0, 24.0, TEXT_PRIMARY, *icon);
        push_text_centered(
            dl,
            bx - 6.0,
            by + aux_sz + 6.0,
            aux_sz + 12.0,
            18.0,
            11.0,
            focused,
            if focused { TEXT_PRIMARY } else { TEXT_SUBTLE },
            *label,
        );
    }

    // Subtle LG Magic Remote color-dot legend at bottom
    let legend_y = 668.0;
    let legend_items = [
        (ERROR_RED, match lang { Lang::Ru => "Нравится", Lang::En => "Like" }),
        (SPOTIFY_GREEN, s.nav_queue),
        (WARN_AMBER, s.nav_lyrics),
        (INFO_BLUE, s.nav_jam),
    ];
    let mut lx = 88.0;
    for (dot_col, label) in legend_items {
        push_rect(dl, lx, legend_y + 4.0, 8.0, 8.0, 4.0, dot_col);
        push_text(dl, lx + 14.0, legend_y, 12.0, false, TEXT_MUTED, label, 120.0);
        lx += measure_text_width(label, 12.0, false) + 40.0;
    }
}

fn render_lyrics(state: &UiState, s: &Strings, _lang: Lang, dl: &mut DrawList) {
    // Fullscreen dynamic backdrop without top navigation chrome
    dl.push(DrawCmd::GradientRect {
        x: 0.0,
        y: 0.0,
        w: LOGICAL_WIDTH,
        h: LOGICAL_HEIGHT,
        top_color: [32, 54, 78, 255],
        bottom_color: [14, 22, 32, 255],
    });

    // Compact track header + source badge
    push_cover_art(dl, 88.0, 32.0, 46.0, 46.0, 6.0, [196, 94, 68], 0, None);
    let (track_name, artist_name, duration_ms) = match &state.playback.track {
        Some(t) => (t.name.as_str(), t.artists_display(), t.duration_ms.max(1)),
        None => (s.lyrics_title, String::new(), 180_000),
    };
    push_text(dl, 148.0, 34.0, 20.0, true, TEXT_PRIMARY, track_name, 720.0);
    push_text(dl, 148.0, 60.0, 14.0, false, TEXT_SECONDARY, artist_name, 720.0);

    // Source badge pill on top-right
    let badge_text = if state.lyrics.source.trim().is_empty() {
        s.lyrics_title.to_string()
    } else {
        format!("{} · {}", s.lyrics_title, state.lyrics.source)
    };
    let badge_w = (measure_text_width(&badge_text, 12.0, true) + 28.0).clamp(110.0, 280.0);
    let badge_x = LOGICAL_WIDTH - 88.0 - badge_w;
    push_rect(dl, badge_x, 40.0, badge_w, 30.0, 15.0, [255, 255, 255, 24]);
    push_stroke(dl, badge_x, 40.0, badge_w, 30.0, 15.0, 1.0, BORDER_FAINT);
    push_text_centered(dl, badge_x, 40.0, badge_w, 30.0, 12.0, true, TEXT_PRIMARY, badge_text);

    if state.lyrics.instrumental || state.lyrics.lines.is_empty() {
        let msg = if state.lyrics.instrumental {
            s.lyrics_instrumental
        } else {
            s.lyrics_unavailable
        };
        push_rect(dl, 136.0, 260.0, 1008.0, 140.0, 14.0, [255, 255, 255, 18]);
        push_text_centered(dl, 136.0, 260.0, 1008.0, 140.0, 28.0, true, TEXT_PRIMARY, msg);
        return;
    }

    let active_idx = spotirust_lyrics::active_line(&state.lyrics, state.playback.progress_ms)
        .unwrap_or_else(|| match state.focus {
            FocusZone::LyricsLine(i) => i,
            _ => 0,
        });

    let mut y = 128.0 - state.scroll_y;
    for (idx, line) in state.lyrics.lines.iter().enumerate() {
        if y > 630.0 {
            break;
        }
        if y + 60.0 >= 104.0 {
            let is_active = idx == active_idx;
            let focused = state.focus == FocusZone::LyricsLine(idx);
            let dist = if idx > active_idx {
                idx - active_idx
            } else {
                active_idx - idx
            };

            if is_active {
                push_rect(dl, 116.0, y - 8.0, 1048.0, 62.0, 12.0, [255, 255, 255, 28]);
                push_rect(dl, 122.0, y + 2.0, 4.0, 42.0, 2.0, SPOTIFY_GREEN_BRIGHT);
            }
            if focused {
                push_stroke(dl, 116.0, y - 8.0, 1048.0, 62.0, 12.0, 2.0, FOCUS_WHITE);
            }

            let col = if is_active {
                TEXT_PRIMARY
            } else if idx < active_idx {
                let alpha = match dist {
                    1 => 135,
                    _ => 92,
                };
                [255, 255, 255, alpha]
            } else {
                let alpha = match dist {
                    1 => 215,
                    2 => 170,
                    _ => 128,
                };
                [255, 255, 255, alpha]
            };

            let font_sz = if is_active { 32.0 } else { 24.0 };
            let text_y = if is_active { y + 4.0 } else { y + 8.0 };
            push_text(dl, 144.0, text_y, font_sz, is_active, col, &line.text, 996.0);
        }
        y += 78.0;
    }

    // Minimalist bottom progress bar
    let bar_x = 88.0;
    let bar_w = 1104.0;
    let bar_y = 668.0;
    let frac = (state.playback.progress_ms as f32 / duration_ms as f32).clamp(0.0, 1.0);
    push_rect(dl, bar_x, bar_y, bar_w, 4.0, 2.0, [255, 255, 255, 42]);
    push_rect(dl, bar_x, bar_y, (bar_w * frac).max(6.0), 4.0, 2.0, TEXT_PRIMARY);
    push_text(
        dl,
        bar_x,
        680.0,
        12.0,
        false,
        TEXT_SECONDARY,
        format_duration_ms(state.playback.progress_ms),
        80.0,
    );
    push_text_right(
        dl,
        bar_x + bar_w,
        680.0,
        12.0,
        false,
        TEXT_SECONDARY,
        format_duration_ms(duration_ms),
        80.0,
    );
}

fn render_queue(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    // Left ambient darkened album art backdrop
    dl.push(DrawCmd::GradientRect {
        x: 0.0,
        y: 0.0,
        w: 740.0,
        h: LOGICAL_HEIGHT,
        top_color: [72, 38, 28, 255],
        bottom_color: [14, 12, 12, 255],
    });

    // Ambient current track artwork & metadata at bottom-left
    push_cover_art(dl, 56.0, 516.0, 116.0, 116.0, 10.0, [186, 86, 62], 0, None);
    if let Some(ref tr) = state.playback.track {
        push_text(dl, 192.0, 528.0, 30.0, true, TEXT_PRIMARY, &tr.name, 510.0);
        push_text(dl, 192.0, 568.0, 17.0, false, TEXT_SECONDARY, tr.artists_display(), 510.0);
        push_text(dl, 192.0, 594.0, 14.0, false, TEXT_SUBTLE, &tr.album.name, 510.0);
        let dur = tr.duration_ms.max(1);
        let frac = (state.playback.progress_ms as f32 / dur as f32).clamp(0.0, 1.0);
        push_rect(dl, 56.0, 654.0, 628.0, 4.0, 2.0, [255, 255, 255, 42]);
        push_rect(dl, 56.0, 654.0, (628.0 * frac).max(6.0), 4.0, 2.0, SPOTIFY_GREEN);
    }

    // Right dark translucent queue drawer (x: 744..1256 -> 1116..1884 in 1080p)
    push_rect(dl, 744.0, 24.0, 512.0, 672.0, 16.0, SURFACE_GLASS);
    push_stroke(dl, 744.0, 24.0, 512.0, 672.0, 16.0, 1.0, BORDER_FAINT);

    push_text(dl, 772.0, 46.0, 16.0, true, TEXT_PRIMARY, s.queue_now_playing, 440.0);
    if let Some(ref tr) = state.playback.track {
        push_rect(dl, 768.0, 78.0, 464.0, 60.0, 10.0, SURFACE);
        push_cover_art(dl, 778.0, 87.0, 42.0, 42.0, 6.0, [186, 86, 62], 0, None);
        push_text(dl, 832.0, 88.0, 15.0, true, SPOTIFY_GREEN_BRIGHT, &tr.name, 330.0);
        push_text(dl, 832.0, 110.0, 13.0, false, TEXT_SECONDARY, tr.artists_display(), 330.0);
        push_text_right(dl, 1216.0, 99.0, 13.0, false, SPOTIFY_GREEN, tr.duration_display(), 56.0);
    }

    push_text(dl, 772.0, 158.0, 16.0, true, TEXT_PRIMARY, s.queue_up_next, 440.0);
    if state.queue_up_next.is_empty() {
        push_text(dl, 772.0, 198.0, 15.0, false, TEXT_MUTED, s.queue_empty, 440.0);
    } else {
        let palette = [
            [110, 185, 145],
            [205, 115, 95],
            [175, 115, 195],
            [95, 185, 125],
            [185, 165, 95],
            [115, 160, 210],
        ];
        for (idx, tr) in state.queue_up_next.iter().take(6).enumerate() {
            let y = 192.0 + idx as f32 * 68.0;
            let focused = state.focus == FocusZone::QueueList(idx);
            push_rect(
                dl,
                768.0,
                y,
                464.0,
                58.0,
                10.0,
                if focused { SURFACE_ALT } else { [26, 26, 30, 225] },
            );
            if focused {
                push_stroke(dl, 768.0, y, 464.0, 58.0, 10.0, 2.5, FOCUS_WHITE);
            }
            push_cover_art(
                dl,
                778.0,
                y + 8.0,
                42.0,
                42.0,
                6.0,
                palette[idx % palette.len()],
                idx + 2,
                None,
            );
            push_text(dl, 832.0, y + 9.0, 15.0, true, TEXT_PRIMARY, &tr.name, 316.0);
            push_text(dl, 832.0, y + 31.0, 13.0, false, TEXT_SECONDARY, tr.artists_display(), 316.0);
            push_text_right(dl, 1216.0, y + 19.0, 13.0, false, TEXT_MUTED, tr.duration_display(), 56.0);
        }
    }

    // D-pad / queue action hint footer inside the right drawer
    let hint = match lang {
        Lang::Ru => "D-pad: выбор  ·  OK: играть  ·  ←/→: переместить  ·  Back: назад",
        Lang::En => "D-pad: select  ·  OK: play  ·  Del: remove  ·  Back: close",
    };
    push_rect(dl, 768.0, 646.0, 464.0, 32.0, 8.0, [255, 255, 255, 12]);
    push_text_centered(dl, 768.0, 646.0, 464.0, 32.0, 11.5, false, TEXT_SUBTLE, hint);
}

fn render_library(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    render_top_bar(state, s, lang, dl);

    // Left vertical tabs with icons & active indicator bar
    for (idx, tab) in LibraryTab::ALL.iter().enumerate() {
        let y = 98.0 + idx as f32 * 60.0;
        let active = state.library_tab == *tab;
        let focused = state.focus == FocusZone::LibraryTabs(idx);
        push_rect(
            dl,
            36.0,
            y,
            192.0,
            48.0,
            10.0,
            if active { SURFACE_ALT } else { SURFACE_CARD },
        );
        if active {
            push_rect(dl, 36.0, y + 10.0, 4.0, 28.0, 2.0, SPOTIFY_GREEN);
        }
        if focused {
            push_stroke(dl, 36.0, y, 192.0, 48.0, 10.0, 2.5, FOCUS_WHITE);
        }
        let col = if active { SPOTIFY_GREEN_BRIGHT } else { TEXT_PRIMARY };
        push_icon(dl, 50.0, y + 14.0, 19.0, col, library_tab_icon(*tab));
        push_text(
            dl,
            78.0,
            y + 14.0,
            15.0,
            active || focused,
            col,
            library_tab_label(*tab, s),
            142.0,
        );
    }

    // Right 4-column SQUARE cards grid (Spotify TV / open.spotify.com style)
    let artist_label = match lang {
        Lang::Ru => "Исполнитель",
        Lang::En => "Artist",
    };
    let cards: Vec<(String, String, [u8; 3], bool, Option<IconId>)> = match state.library_tab {
        LibraryTab::LikedSongs => state
            .liked_tracks
            .iter()
            .map(|t| {
                (
                    t.name.clone(),
                    t.artists_display(),
                    [95, 75, 220],
                    false,
                    Some(IconId::HeartFilled),
                )
            })
            .collect(),
        LibraryTab::Playlists => state
            .playlists
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let palette = [
                    [96, 190, 168],
                    [218, 148, 102],
                    [122, 168, 224],
                    [216, 182, 82],
                    [184, 128, 218],
                    [110, 202, 134],
                ];
                (
                    p.name.clone(),
                    format!("{} {}", p.total_tracks, s.detail_tracks_count),
                    palette[i % palette.len()],
                    false,
                    None,
                )
            })
            .collect(),
        LibraryTab::Albums => state
            .albums
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let palette = [[196, 98, 72], [118, 152, 205], [174, 122, 188]];
                (
                    a.name.clone(),
                    format!("{} {}", a.total_tracks, s.detail_tracks_count),
                    palette[i % palette.len()],
                    false,
                    None,
                )
            })
            .collect(),
        LibraryTab::Artists => state
            .artists
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let palette = [[124, 120, 198], [186, 114, 138], [92, 168, 158]];
                (
                    a.name.clone(),
                    artist_label.to_string(),
                    palette[i % palette.len()],
                    true,
                    None,
                )
            })
            .collect(),
        LibraryTab::Shows => state
            .shows
            .iter()
            .map(|sh| {
                (
                    sh.name.clone(),
                    sh.publisher.clone(),
                    [210, 164, 52],
                    false,
                    None,
                )
            })
            .collect(),
    };

    if cards.is_empty() {
        push_text(dl, 260.0, 120.0, 20.0, false, TEXT_MUTED, s.library_empty, 600.0);
        return;
    }

    let card_w = 234.0;
    let cover_sz = 210.0; // Strictly 1:1 square artwork
    let card_h = 282.0;
    let gap = 18.0;
    for (idx, (title, sub, rgb, circular, emblem)) in cards.iter().take(8).enumerate() {
        let col = (idx % 4) as f32;
        let row = (idx / 4) as f32;
        let x = 252.0 + col * (card_w + gap);
        let y = 98.0 + row * (card_h + gap);
        let focused = state.focus == FocusZone::LibraryGrid(idx);
        push_rect(
            dl,
            x,
            y,
            card_w,
            card_h,
            10.0,
            if focused { SURFACE } else { BG_ELEVATED },
        );
        let art_radius = if *circular { cover_sz * 0.5 } else { 8.0 };
        push_cover_art(
            dl,
            x + 12.0,
            y + 12.0,
            cover_sz,
            cover_sz,
            art_radius,
            *rgb,
            idx + 1,
            *emblem,
        );
        push_text(dl, x + 12.0, y + 232.0, 15.0, true, TEXT_PRIMARY, title, card_w - 24.0);
        push_text(dl, x + 12.0, y + 255.0, 12.0, false, TEXT_SECONDARY, sub, card_w - 24.0);
        if focused {
            push_stroke(dl, x, y, card_w, card_h, 10.0, 3.0, FOCUS_WHITE);
        }
    }
}

struct SearchRowItem {
    title: String,
    subtitle: String,
    right_meta: String,
    circular: bool,
}

fn collect_search_rows(state: &UiState, s: &Strings, lang: Lang) -> Vec<SearchRowItem> {
    let artist_tag = match lang {
        Lang::Ru => "Исполнитель",
        Lang::En => "Artist",
    };
    let album_tag = match lang {
        Lang::Ru => "Альбом",
        Lang::En => "Album",
    };
    let playlist_tag = match lang {
        Lang::Ru => "Плейлист",
        Lang::En => "Playlist",
    };

    let mut rows = Vec::new();
    let include_tracks = matches!(state.search_filter, SearchFilter::All | SearchFilter::Tracks);
    let include_artists = matches!(state.search_filter, SearchFilter::All | SearchFilter::Artists);
    let include_albums = matches!(state.search_filter, SearchFilter::All | SearchFilter::Albums);
    let include_playlists = matches!(state.search_filter, SearchFilter::All | SearchFilter::Playlists);

    if include_tracks {
        for tr in &state.search_results.tracks {
            rows.push(SearchRowItem {
                title: tr.name.clone(),
                subtitle: tr.artists_display(),
                right_meta: tr.duration_display(),
                circular: false,
            });
        }
    }
    if include_artists {
        for ar in &state.search_results.artists {
            rows.push(SearchRowItem {
                title: ar.name.clone(),
                subtitle: artist_tag.to_string(),
                right_meta: String::new(),
                circular: true,
            });
        }
    }
    if include_albums {
        for al in &state.search_results.albums {
            rows.push(SearchRowItem {
                title: al.name.clone(),
                subtitle: format!("{} · {} {}", album_tag, al.total_tracks, s.detail_tracks_count),
                right_meta: al.release_date.clone(),
                circular: false,
            });
        }
    }
    if include_playlists {
        for pl in &state.search_results.playlists {
            rows.push(SearchRowItem {
                title: pl.name.clone(),
                subtitle: format!("{} · {} {}", playlist_tag, pl.total_tracks, s.detail_tracks_count),
                right_meta: String::new(),
                circular: false,
            });
        }
    }
    rows
}

fn render_search(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    render_top_bar(state, s, lang, dl);

    // Search input pill (x: 48..566, y: 86..136)
    push_rect(dl, 48.0, 86.0, 518.0, 50.0, 25.0, SURFACE);
    push_stroke(dl, 48.0, 86.0, 518.0, 50.0, 25.0, 1.5, BORDER_SUBTLE);
    push_icon(dl, 66.0, 100.0, 22.0, TEXT_SECONDARY, IconId::Search);
    let is_empty = state.search_query.is_empty();
    let q_text = if is_empty {
        s.search_placeholder
    } else {
        state.search_query.as_str()
    };
    push_text(
        dl,
        100.0,
        100.0,
        18.0,
        !is_empty,
        if is_empty { TEXT_MUTED } else { TEXT_PRIMARY },
        q_text,
        444.0,
    );

    // Dynamic on-screen TV keyboard bound to `state.search_kb_ru`, `FocusZone::SearchKeyboard`,
    // `FocusZone::SearchLangToggle`, and `FocusZone::SearchDigits`.
    let key_w = 68.0;
    let key_h = 54.0;
    let gap = 7.0;
    let kb_y0 = 156.0;

    for r in 0..3 {
        let row = if state.search_kb_ru {
            SEARCH_KB_ROWS_RU[r]
        } else {
            SEARCH_KB_ROWS[r]
        };
        for (c, label) in row.iter().enumerate() {
            let x = 48.0 + c as f32 * (key_w + gap);
            let y = kb_y0 + r as f32 * (key_h + gap);
            let focused = state.focus == FocusZone::SearchKeyboard(r, c);
            let bg = if focused { [132, 132, 142, 255] } else { [54, 54, 60, 255] };
            push_rect(dl, x, y, key_w, key_h, 8.0, bg);
            if focused {
                push_stroke(dl, x, y, key_w, key_h, 8.0, 3.0, FOCUS_WHITE);
            }
            push_text_centered(dl, x, y, key_w, key_h, 24.0, true, TEXT_PRIMARY, *label);
        }
    }

    // Row 3: 5 letters (V..Z or Х..Щ) + EN/RU layout toggle pill
    let row3_y = kb_y0 + 3.0 * (key_h + gap);
    let row3 = if state.search_kb_ru {
        SEARCH_KB_ROWS_RU[3]
    } else {
        SEARCH_KB_ROWS[3]
    };
    for c in 0..5 {
        let label = row3[c];
        let x = 48.0 + c as f32 * (key_w + gap);
        let focused = state.focus == FocusZone::SearchKeyboard(3, c);
        let bg = if focused { [132, 132, 142, 255] } else { [54, 54, 60, 255] };
        push_rect(dl, x, row3_y, key_w, key_h, 8.0, bg);
        if focused {
            push_stroke(dl, x, row3_y, key_w, key_h, 8.0, 3.0, FOCUS_WHITE);
        }
        push_text_centered(dl, x, row3_y, key_w, key_h, 24.0, true, TEXT_PRIMARY, label);
    }

    // EN/RU layout toggle pill bound to `state.search_kb_ru` and `FocusZone::SearchLangToggle`
    let lang_x = 48.0 + 5.0 * (key_w + gap);
    let lang_w = key_w * 2.0 + gap;
    let lang_focused = state.focus == FocusZone::SearchLangToggle;
    push_rect(
        dl,
        lang_x,
        row3_y,
        lang_w,
        key_h,
        8.0,
        if lang_focused { SURFACE_ALT } else { SURFACE },
    );
    push_stroke(
        dl,
        lang_x,
        row3_y,
        lang_w,
        key_h,
        8.0,
        if lang_focused { 3.0 } else { 1.5 },
        if lang_focused { FOCUS_WHITE } else { BORDER_SUBTLE },
    );
    let half_w = (lang_w - 8.0) * 0.5;
    let ru_active = state.search_kb_ru;
    if !ru_active {
        push_rect(dl, lang_x + 4.0, row3_y + 6.0, half_w, key_h - 12.0, 6.0, SPOTIFY_GREEN);
    } else {
        push_rect(
            dl,
            lang_x + 4.0 + half_w,
            row3_y + 6.0,
            half_w,
            key_h - 12.0,
            6.0,
            SPOTIFY_GREEN,
        );
    }
    push_text_centered(
        dl,
        lang_x + 4.0,
        row3_y + 6.0,
        half_w,
        key_h - 12.0,
        15.0,
        true,
        if !ru_active { BG_BASE } else { TEXT_SECONDARY },
        "EN",
    );
    push_text_centered(
        dl,
        lang_x + 4.0 + half_w,
        row3_y + 6.0,
        half_w,
        key_h - 12.0,
        15.0,
        true,
        if ru_active { BG_BASE } else { TEXT_SECONDARY },
        "RU",
    );

    // Full numeric row: 0 1 2 3 4 5 6 7 8 9 bound to `FocusZone::SearchDigits(i)`
    let dig_y = row3_y + key_h + 10.0;
    let dig_w = 46.4;
    let dig_h = 46.0;
    let dig_gap = 6.0;
    for (i, d) in SEARCH_KB_DIGITS.iter().enumerate() {
        let x = 48.0 + i as f32 * (dig_w + dig_gap);
        let focused = state.focus == FocusZone::SearchDigits(i);
        let bg = if focused { [132, 132, 142, 255] } else { [46, 46, 52, 255] };
        push_rect(dl, x, dig_y, dig_w, dig_h, 8.0, bg);
        if focused {
            push_stroke(dl, x, dig_y, dig_w, dig_h, 8.0, 2.5, FOCUS_WHITE);
        }
        push_text_centered(dl, x, dig_y, dig_w, dig_h, 20.0, true, TEXT_PRIMARY, *d);
    }

    // Bottom action row: wide SPACE (no overflow!), DEL, CLR, GO
    let act_y = dig_y + dig_h + 10.0;
    let act_h = 52.0;
    let space_label = match lang {
        Lang::Ru => "ПРОБЕЛ",
        Lang::En => "SPACE",
    };
    let del_label = match lang {
        Lang::Ru => "СТЕРЕТЬ",
        Lang::En => "DEL",
    };
    let clr_label = match lang {
        Lang::Ru => "ОЧИСТ.",
        Lang::En => "CLR",
    };
    let go_label = match lang {
        Lang::Ru => "НАЙТИ",
        Lang::En => "GO",
    };
    let act_keys = [
        (0usize, 176.0f32, space_label, false),
        (1usize, 104.0f32, del_label, false),
        (2usize, 104.0f32, clr_label, false),
        (3usize, 113.0f32, go_label, true),
    ];
    let mut ax = 48.0;
    for (c, w, label, is_go) in act_keys {
        let focused = state.focus == FocusZone::SearchKeyboard(4, c);
        let bg = if is_go {
            SPOTIFY_GREEN
        } else if focused {
            [132, 132, 142, 255]
        } else {
            [54, 54, 60, 255]
        };
        push_rect(dl, ax, act_y, w, act_h, 8.0, bg);
        if focused {
            push_stroke(dl, ax, act_y, w, act_h, 8.0, 3.0, FOCUS_WHITE);
        }
        let sz = if is_go && lang == Lang::En { 20.0 } else { 15.0 };
        let txt_col = if is_go { BG_BASE } else { TEXT_PRIMARY };
        push_text_centered(dl, ax, act_y, w, act_h, sz, true, txt_col, label);
        ax += w + gap;
    }

    // Subtle remote digits hint (NO "Search Gen #0 (Ready)" debug string!)
    let kb_hint = match lang {
        Lang::Ru => "Цифры 0–9 доступны с пульта ДУ",
        Lang::En => "Tip: You can also type digits 0–9 with your TV remote",
    };
    push_text(dl, 48.0, act_y + act_h + 18.0, 12.0, false, TEXT_MUTED, kb_hint, 518.0);

    // Right results panel (x: 600..1232)
    let top_results_title = match lang {
        Lang::Ru => "Лучшие результаты",
        Lang::En => "Top Results",
    };
    push_text(dl, 600.0, 86.0, 22.0, true, TEXT_PRIMARY, top_results_title, 400.0);

    // Category filter pills bound to `state.search_filter` and `FocusZone::SearchFilter(i)`
    let mut fx = 600.0;
    let fy = 124.0;
    let fh = 32.0;
    for (i, filter) in SearchFilter::ALL.iter().enumerate() {
        let label = search_filter_label(*filter, s, lang);
        let active = state.search_filter == *filter;
        let focused = state.focus == FocusZone::SearchFilter(i);
        let fw = (measure_text_width(label, 13.0, true) + 28.0).max(52.0);
        if fx + fw > 1236.0 {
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
            13.0,
            true,
            if active { BG_BASE } else { TEXT_PRIMARY },
            label,
        );
        fx += fw + 8.0;
    }

    // Filtered search results with clean square/circular covers
    let rows = collect_search_rows(state, s, lang);
    if rows.is_empty() {
        push_text(dl, 600.0, 200.0, 18.0, false, TEXT_MUTED, s.search_no_results, 500.0);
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
            let y = 174.0 + idx as f32 * 80.0;
            let focused = state.focus == FocusZone::SearchResults(idx);
            push_rect(
                dl,
                600.0,
                y,
                632.0,
                68.0,
                10.0,
                if focused { SURFACE_ALT } else { BG_ELEVATED },
            );
            if focused {
                push_stroke(dl, 600.0, y, 632.0, 68.0, 10.0, 2.5, FOCUS_WHITE);
            }
            push_cover_art(
                dl,
                610.0,
                y + 8.0,
                52.0,
                52.0,
                if row.circular { 26.0 } else { 6.0 },
                sr_palette[idx % sr_palette.len()],
                idx + 2,
                None,
            );
            push_text(dl, 676.0, y + 12.0, 17.0, true, TEXT_PRIMARY, &row.title, 460.0);
            push_text(dl, 676.0, y + 38.0, 14.0, false, TEXT_SECONDARY, &row.subtitle, 460.0);
            if !row.right_meta.is_empty() {
                push_text_right(dl, 1214.0, y + 23.0, 13.0, false, TEXT_MUTED, &row.right_meta, 72.0);
            }
        }
    }
}

fn render_radio(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    dl.push(DrawCmd::GradientRect {
        x: 0.0,
        y: 0.0,
        w: LOGICAL_WIDTH,
        h: 270.0,
        top_color: [34, 88, 66, 230],
        bottom_color: BG_BASE,
    });
    render_top_bar(state, s, lang, dl);

    push_cover_art(
        dl,
        56.0,
        92.0,
        136.0,
        136.0,
        12.0,
        [72, 196, 128],
        0,
        Some(IconId::Radio),
    );
    let radio_badge = match lang {
        Lang::Ru => "РАДИОСТАНЦИЯ",
        Lang::En => "RADIO STATION",
    };
    push_text(dl, 214.0, 94.0, 11.0, true, SPOTIFY_GREEN_BRIGHT, radio_badge, 240.0);
    push_text(dl, 214.0, 112.0, 32.0, true, TEXT_PRIMARY, &state.radio.title, 760.0);
    push_text(dl, 214.0, 152.0, 15.0, false, TEXT_SECONDARY, &state.radio.subtitle, 760.0);

    // Play Radio & Queue All buttons with centered text and icons
    let play_radio_label = match lang {
        Lang::Ru => s.detail_start_radio,
        Lang::En => "Play Radio",
    };
    let queue_all_label = match lang {
        Lang::Ru => "В очередь",
        Lang::En => "Queue All",
    };
    let b0_w = (measure_text_width(play_radio_label, 15.0, true) + 64.0).max(168.0);
    let btn0_focus = state.focus == FocusZone::RadioActions(0);
    push_rect(dl, 214.0, 184.0, b0_w, 42.0, 21.0, SPOTIFY_GREEN);
    if btn0_focus {
        push_stroke(dl, 214.0, 184.0, b0_w, 42.0, 21.0, 2.5, FOCUS_WHITE);
    }
    push_icon(dl, 232.0, 196.0, 18.0, BG_BASE, IconId::Play);
    push_text(dl, 256.0, 195.0, 15.0, true, BG_BASE, play_radio_label, b0_w - 48.0);

    let b1_x = 214.0 + b0_w + 14.0;
    let b1_w = (measure_text_width(queue_all_label, 15.0, true) + 64.0).max(164.0);
    let btn1_focus = state.focus == FocusZone::RadioActions(1);
    push_rect(dl, b1_x, 184.0, b1_w, 42.0, 21.0, SURFACE);
    push_stroke(
        dl,
        b1_x,
        184.0,
        b1_w,
        42.0,
        21.0,
        if btn1_focus { 2.5 } else { 1.0 },
        if btn1_focus { FOCUS_WHITE } else { BORDER_SUBTLE },
    );
    push_icon(dl, b1_x + 18.0, 196.0, 18.0, TEXT_PRIMARY, IconId::Queue);
    push_text(dl, b1_x + 42.0, 195.0, 15.0, true, TEXT_PRIMARY, queue_all_label, b1_w - 48.0);

    let r_palette = [
        [114, 202, 144],
        [214, 160, 114],
        [130, 178, 224],
        [214, 184, 98],
        [188, 138, 216],
        [130, 202, 184],
    ];
    for (idx, tr) in state.radio.tracks.iter().take(6).enumerate() {
        let y = 252.0 + idx as f32 * 68.0;
        let focused = state.focus == FocusZone::RadioTracks(idx);
        push_rect(
            dl,
            56.0,
            y,
            1168.0,
            58.0,
            10.0,
            if focused { SURFACE_ALT } else { BG_ELEVATED },
        );
        if focused {
            push_stroke(dl, 56.0, y, 1168.0, 58.0, 10.0, 2.5, FOCUS_WHITE);
        }
        push_text_centered(
            dl,
            64.0,
            y,
            34.0,
            58.0,
            15.0,
            true,
            TEXT_SUBTLE,
            format!("{}", idx + 1),
        );
        push_cover_art(
            dl,
            108.0,
            y + 5.0,
            48.0,
            48.0,
            6.0,
            r_palette[idx % r_palette.len()],
            idx + 1,
            None,
        );
        push_text(dl, 170.0, y + 10.0, 17.0, true, TEXT_PRIMARY, &tr.name, 560.0);
        push_text(dl, 170.0, y + 34.0, 14.0, false, TEXT_SECONDARY, tr.artists_display(), 560.0);
        push_text_right(dl, 1204.0, y + 19.0, 14.0, false, TEXT_MUTED, tr.duration_display(), 68.0);
    }
}

fn render_jam(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    // Subtle Jam ambient gradient
    dl.push(DrawCmd::GradientRect {
        x: 0.0,
        y: 0.0,
        w: LOGICAL_WIDTH,
        h: LOGICAL_HEIGHT,
        top_color: [28, 38, 46, 255],
        bottom_color: BG_DARKER,
    });

    push_rect(dl, 48.0, 48.0, 1184.0, 624.0, 20.0, BG_ELEVATED);
    push_stroke(dl, 48.0, 48.0, 1184.0, 624.0, 20.0, 1.0, BORDER_FAINT);

    // Header: <- <Host>'s Jam
    let back_focus = state.focus == FocusZone::JamControls(0);
    push_rect(
        dl,
        76.0,
        82.0,
        44.0,
        44.0,
        22.0,
        if back_focus { SURFACE_HOVER } else { SURFACE },
    );
    if back_focus {
        push_stroke(dl, 76.0, 82.0, 44.0, 44.0, 22.0, 2.5, FOCUS_WHITE);
    }
    push_icon(dl, 87.0, 93.0, 22.0, TEXT_PRIMARY, IconId::Back);
    let host_title = match lang {
        Lang::Ru => format!("Джем: {}", state.jam.host_name),
        Lang::En => format!("{}'s Jam", state.jam.host_name),
    };
    push_text(dl, 138.0, 90.0, 26.0, true, TEXT_PRIMARY, host_title, 520.0);

    // End Jam pill top-right
    let end_focus = state.focus == FocusZone::JamControls(1);
    let end_w = (measure_text_width(s.jam_leave, 15.0, true) + 64.0).max(170.0);
    let end_x = 1110.0 - end_w;
    push_rect(dl, end_x, 82.0, end_w, 46.0, 23.0, SURFACE);
    push_stroke(
        dl,
        end_x,
        82.0,
        end_w,
        46.0,
        23.0,
        if end_focus { 3.0 } else { 1.5 },
        if end_focus { FOCUS_WHITE } else { BORDER_SUBTLE },
    );
    push_icon(dl, end_x + 18.0, 94.0, 20.0, TEXT_PRIMARY, IconId::Jam);
    push_text(dl, end_x + 48.0, 95.0, 15.0, true, TEXT_PRIMARY, s.jam_leave, end_w - 58.0);

    // Left: Join the Jam instructions + guest avatar preview + View Guests pill
    let join_title = match lang {
        Lang::Ru => "Присоединиться к Джему",
        Lang::En => "Join the Jam",
    };
    push_text(dl, 88.0, 182.0, 32.0, true, TEXT_PRIMARY, join_title, 540.0);
    push_text(dl, 88.0, 232.0, 17.0, false, TEXT_SECONDARY, s.jam_scan_qr, 560.0);
    let jam_sub = match lang {
        Lang::Ru => "Участники смогут добавлять треки в общую очередь.",
        Lang::En => "Everyone in the Jam can add songs to the shared queue.",
    };
    push_text(dl, 88.0, 262.0, 15.0, false, TEXT_SUBTLE, jam_sub, 560.0);

    // Mini guest avatars strip
    let av_colors = [SPOTIFY_GREEN, [120, 150, 230, 255], [220, 145, 95, 255]];
    for (i, g) in state.jam.guests.iter().take(4).enumerate() {
        let ax = 88.0 + i as f32 * 38.0;
        let ay = 340.0;
        push_rect(dl, ax, ay, 42.0, 42.0, 21.0, av_colors[i % av_colors.len()]);
        push_stroke(dl, ax, ay, 42.0, 42.0, 21.0, 2.0, BG_ELEVATED);
        let init = g
            .display_name
            .chars()
            .next()
            .unwrap_or('G')
            .to_uppercase()
            .to_string();
        push_text_centered(dl, ax, ay, 42.0, 42.0, 16.0, true, BG_BASE, init);
    }

    let guests_focus = state.focus == FocusZone::JamControls(2);
    let guests_label = format!("{} ({})", s.jam_guests, state.jam.guests.len());
    let guests_w = (measure_text_width(&guests_label, 16.0, true) + 56.0).max(220.0);
    push_rect(dl, 88.0, 466.0, guests_w, 52.0, 26.0, SURFACE);
    push_stroke(
        dl,
        88.0,
        466.0,
        guests_w,
        52.0,
        26.0,
        if guests_focus { 3.0 } else { 1.5 },
        if guests_focus { FOCUS_WHITE } else { BORDER_SUBTLE },
    );
    push_text_centered(dl, 88.0, 466.0, guests_w, 52.0, 16.0, true, TEXT_PRIMARY, guests_label);

    if state.show_jam_guests {
        for (i, g) in state.jam.guests.iter().take(3).enumerate() {
            push_text(
                dl,
                88.0,
                538.0 + i as f32 * 26.0,
                14.0,
                g.is_host,
                if g.is_host { SPOTIFY_GREEN_BRIGHT } else { TEXT_PRIMARY },
                &g.display_name,
                400.0,
            );
        }
    }

    // Right: High-contrast white-boxed QR code (x: 760..1110, y: 155..505 -> 1140..1665, 232..757 in 1080p)
    push_rect(dl, 760.0, 155.0, 350.0, 350.0, 16.0, [255, 255, 255, 255]);
    if let Ok(qr) = QrCode::encode(&state.jam.join_url) {
        dl.push(DrawCmd::QrMatrix {
            x: 775.0,
            y: 170.0,
            size: 320.0,
            modules_side: qr.size,
            modules: qr.modules,
        });
    }
    let qr_caption = match lang {
        Lang::Ru => "Сканируйте в приложении Spotify",
        Lang::En => "Scan with the Spotify app",
    };
    push_text_centered(dl, 760.0, 520.0, 350.0, 24.0, 13.0, false, TEXT_SUBTLE, qr_caption);
}

fn render_devices(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    render_top_bar(state, s, lang, dl);
    push_text(dl, 130.0, 90.0, 28.0, true, TEXT_PRIMARY, s.devices_title, 680.0);
    push_text(dl, 130.0, 128.0, 15.0, false, TEXT_SUBTLE, s.devices_select_hint, 680.0);

    if state.devices.is_empty() {
        push_text(dl, 130.0, 200.0, 18.0, false, TEXT_MUTED, s.devices_none, 600.0);
        return;
    }

    for (idx, dev) in state.devices.iter().take(5).enumerate() {
        let y = 172.0 + idx as f32 * 94.0;
        let focused = state.focus == FocusZone::DevicesList(idx);
        push_rect(
            dl,
            130.0,
            y,
            1020.0,
            78.0,
            12.0,
            if focused { SURFACE_ALT } else { BG_ELEVATED },
        );
        if focused {
            push_stroke(dl, 130.0, y, 1020.0, 78.0, 12.0, 3.0, FOCUS_WHITE);
        } else if dev.is_active {
            push_stroke(dl, 130.0, y, 1020.0, 78.0, 12.0, 2.0, SPOTIFY_GREEN);
        }

        let col = if dev.is_active { SPOTIFY_GREEN_BRIGHT } else { TEXT_PRIMARY };
        push_icon(dl, 156.0, y + 22.0, 34.0, col, IconId::Devices);
        push_text(dl, 212.0, y + 15.0, 18.0, true, col, &dev.name, 540.0);
        let status = if dev.is_active {
            format!("{} · {} · {} {}%", s.devices_current, dev.kind, s.player_volume, dev.volume_percent)
        } else {
            format!("{} · {} {}%", dev.kind, s.player_volume, dev.volume_percent)
        };
        push_text(dl, 212.0, y + 44.0, 13.5, false, TEXT_SECONDARY, status, 540.0);

        // Volume icon + bar + percentage
        push_icon(dl, 824.0, y + 29.0, 20.0, TEXT_SECONDARY, IconId::Volume);
        push_rect(dl, 856.0, y + 35.0, 212.0, 8.0, 4.0, SURFACE);
        let vw = (212.0 * (dev.volume_percent as f32 / 100.0)).max(8.0);
        push_rect(dl, 856.0, y + 35.0, vw, 8.0, 4.0, col);
        push_text_right(
            dl,
            1124.0,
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
        top_color: [18, 66, 38, 235],
        bottom_color: BG_DARKER,
    });

    push_text(dl, 72.0, 84.0, 38.0, true, TEXT_PRIMARY, s.auth_title, 620.0);

    // Step 1 with circular badge
    push_rect(dl, 72.0, 148.0, 26.0, 26.0, 13.0, SPOTIFY_GREEN);
    push_text_centered(dl, 72.0, 148.0, 26.0, 26.0, 14.0, true, BG_BASE, "1");
    push_text(dl, 110.0, 150.0, 17.0, false, TEXT_SECONDARY, s.auth_scan_qr, 570.0);

    // Pairing URL box
    push_rect(dl, 72.0, 190.0, 600.0, 52.0, 12.0, SURFACE);
    push_stroke(dl, 72.0, 190.0, 600.0, 52.0, 12.0, 1.0, BORDER_SUBTLE);
    push_text(
        dl,
        92.0,
        205.0,
        18.0,
        true,
        SPOTIFY_GREEN_BRIGHT,
        &state.login_pairing_url,
        560.0,
    );

    // Step 2 with circular badge
    push_rect(dl, 72.0, 268.0, 26.0, 26.0, 13.0, SURFACE_ALT);
    push_text_centered(dl, 72.0, 268.0, 26.0, 26.0, 14.0, true, TEXT_PRIMARY, "2");
    let step2_txt = match lang {
        Lang::Ru => "Подтвердите вход в Spotify на телефоне — ТВ войдёт автоматически.",
        Lang::En => "Authorize Spotify on your phone. Your TV will sign in automatically.",
    };
    push_text(dl, 110.0, 270.0, 17.0, false, TEXT_SECONDARY, step2_txt, 570.0);

    // Client ID probe status pill
    if !state.client_id_status.trim().is_empty() {
        let status_w = (measure_text_width(&state.client_id_status, 14.0, true) + 74.0).clamp(320.0, 520.0);
        push_rect(dl, 72.0, 330.0, status_w, 44.0, 22.0, SURFACE_PILL);
        push_stroke(dl, 72.0, 330.0, status_w, 44.0, 22.0, 1.0, with_alpha(SPOTIFY_GREEN, 90));
        push_icon(dl, 90.0, 341.0, 22.0, SPOTIFY_GREEN_BRIGHT, IconId::Check);
        push_text(
            dl,
            122.0,
            343.0,
            14.0,
            true,
            TEXT_PRIMARY,
            &state.client_id_status,
            status_w - 64.0,
        );
    }

    // Centered Action buttons
    let refresh_label = match lang {
        Lang::Ru => "Обновить QR",
        Lang::En => "Refresh QR",
    };
    let preview_label = match lang {
        Lang::Ru => "Язык: RU / EN",
        Lang::En => "Language: EN / RU",
    };

    let b0 = state.focus == FocusZone::LoginActions(0);
    push_rect(dl, 72.0, 428.0, 212.0, 52.0, 26.0, SPOTIFY_GREEN);
    if b0 {
        push_stroke(dl, 72.0, 428.0, 212.0, 52.0, 26.0, 3.0, FOCUS_WHITE);
    }
    push_text_centered(dl, 72.0, 428.0, 212.0, 52.0, 16.0, true, BG_BASE, refresh_label);

    let b1 = state.focus == FocusZone::LoginActions(1);
    push_rect(dl, 304.0, 428.0, 212.0, 52.0, 26.0, SURFACE);
    push_stroke(
        dl,
        304.0,
        428.0,
        212.0,
        52.0,
        26.0,
        if b1 { 3.0 } else { 1.5 },
        if b1 { FOCUS_WHITE } else { BORDER_SUBTLE },
    );
    push_text_centered(dl, 304.0, 428.0, 212.0, 52.0, 16.0, true, TEXT_PRIMARY, preview_label);

    // Right: High-contrast scannable white QR box (x: 755..1125, y: 145..515 -> 1132..1687, 217..772 in 1080p)
    push_rect(dl, 755.0, 145.0, 370.0, 370.0, 18.0, [255, 255, 255, 255]);
    if let Ok(qr) = QrCode::encode(&state.login_auth_url) {
        dl.push(DrawCmd::QrMatrix {
            x: 770.0,
            y: 160.0,
            size: 340.0,
            modules_side: qr.size,
            modules: qr.modules,
        });
    }
    push_text_centered(dl, 755.0, 530.0, 370.0, 24.0, 13.0, false, TEXT_SUBTLE, s.auth_waiting);
}
