//! Translates `UiState` into `Vec<spotirust_webos::DrawCmd>` in 1280×720 logical
//! coordinates for both hardware GLES2 (`WebOsSurface`) and 1080p `SoftwareRenderer`.

use crate::icon_atlas::IconId;
use crate::state::{FocusZone, LibraryTab, ScreenId, UiState, SEARCH_KB_ROWS};
use crate::theme::*;
use spotirust_core::models::format_duration_ms;
use spotirust_core::qr::QrCode;
use spotirust_webos::{DrawCmd, DrawList};

pub fn build_ui_draw_list(state: &UiState) -> Vec<DrawCmd> {
    let mut dl = DrawList::new();
    build_ui_draw_list_into(state, &mut dl);
    dl.commands
}

pub fn build_ui_draw_list_into(state: &UiState, dl: &mut DrawList) {
    dl.clear();
    // Base #121212 background
    push_rect(dl, 0.0, 0.0, LOGICAL_WIDTH, LOGICAL_HEIGHT, 0.0, BG_BASE);

    match state.screen {
        ScreenId::Home => render_home(state, dl),
        ScreenId::NowPlaying => render_now_playing(state, dl),
        ScreenId::Lyrics => render_lyrics(state, dl),
        ScreenId::Queue => render_queue(state, dl),
        ScreenId::Library => render_library(state, dl),
        ScreenId::Search => render_search(state, dl),
        ScreenId::Radio => render_radio(state, dl),
        ScreenId::Jam => render_jam(state, dl),
        ScreenId::Devices => render_devices(state, dl),
        ScreenId::Login => render_login(state, dl),
    }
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

fn push_art_tile(
    dl: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    rgb: [u8; 3],
    icon: IconId,
) {
    let top = [rgb[0], rgb[1], rgb[2], 255];
    let bot = [
        (rgb[0] / 3).max(16),
        (rgb[1] / 3).max(16),
        (rgb[2] / 3).max(16),
        255,
    ];
    dl.push(DrawCmd::GradientRect {
        x,
        y,
        w,
        h,
        top_color: top,
        bottom_color: bot,
    });
    if radius >= 2.0 {
        push_stroke(dl, x, y, w, h, radius, 1.0, [255, 255, 255, 32]);
    }
    let icon_sz = (w.min(h) * 0.42).clamp(16.0, 56.0);
    push_icon(
        dl,
        x + (w - icon_sz) * 0.5,
        y + (h - icon_sz) * 0.5,
        icon_sz,
        [255, 255, 255, 210],
        icon,
    );
}

fn render_top_bar(state: &UiState, dl: &mut DrawList) {
    // Mini Now Playing pill top-left
    let mini_focused = state.focus == FocusZone::MiniPlayer;
    push_rect(dl, 32.0, 14.0, 224.0, 48.0, 8.0, SURFACE_PILL);
    if mini_focused {
        push_stroke(dl, 32.0, 14.0, 224.0, 48.0, 8.0, 2.5, FOCUS_WHITE);
    }
    push_art_tile(dl, 38.0, 20.0, 36.0, 36.0, 4.0, [214, 110, 72], IconId::Play);
    let (title, artist) = match &state.playback.track {
        Some(t) => (t.name.as_str(), t.artists_display()),
        None => ("Not Playing", "SpotiRust TV".to_string()),
    };
    push_text(dl, 82.0, 20.0, 13.0, true, TEXT_PRIMARY, title, 134.0);
    push_text(dl, 82.0, 38.0, 11.0, false, TEXT_SECONDARY, artist, 134.0);
    let play_icon = if state.playback.is_playing {
        IconId::Pause
    } else {
        IconId::Play
    };
    push_icon(dl, 226.0, 28.0, 18.0, TEXT_PRIMARY, play_icon);

    // Center navigation links: Home, Search, Your Library
    let nav_items = [
        (0usize, "Home", IconId::Home, ScreenId::Home, 380.0, 102.0),
        (1usize, "Search", IconId::Search, ScreenId::Search, 494.0, 114.0),
        (2usize, "Your Library", IconId::Library, ScreenId::Library, 622.0, 152.0),
    ];
    for (idx, label, icon, scr, x, w) in nav_items {
        let active = state.screen == scr;
        let focused = state.focus == FocusZone::TopNav(idx);
        if active {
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
        push_icon(dl, x + 14.0, 28.0, 20.0, col, icon);
        push_text(dl, x + 42.0, 28.0, 15.0, active, col, label, w - 48.0);
    }

    // Right user pill
    push_rect(dl, 1024.0, 14.0, 224.0, 48.0, 8.0, SURFACE_PILL);
    push_art_tile(dl, 1032.0, 21.0, 34.0, 34.0, 17.0, [29, 185, 84], IconId::Jam);
    let welcome = format!("Welcome {}", state.user.display_name);
    push_text(dl, 1076.0, 29.0, 14.0, true, TEXT_PRIMARY, welcome, 164.0);
}

fn render_home(state: &UiState, dl: &mut DrawList) {
    // Ambient hero glow on top-right
    dl.push(DrawCmd::GradientRect {
        x: 0.0,
        y: 0.0,
        w: LOGICAL_WIDTH,
        h: 300.0,
        top_color: [110, 42, 34, 210],
        bottom_color: BG_BASE,
    });
    render_top_bar(state, dl);

    // Hero banner
    if let Some(ref hero) = state.home.hero {
        push_art_tile(
            dl,
            820.0,
            82.0,
            408.0,
            196.0,
            12.0,
            hero.accent_rgb,
            IconId::Play,
        );
        push_text(dl, 48.0, 152.0, 42.0, true, TEXT_PRIMARY, &hero.title, 740.0);
        push_icon(dl, 48.0, 210.0, 20.0, SPOTIFY_GREEN, IconId::Play);
        push_text(dl, 76.0, 211.0, 16.0, false, TEXT_SECONDARY, &hero.subtitle, 700.0);
    }

    // 2x4 Shortcut cards grid (y: 298..452 -> 447..678 in 1080p)
    let card_w = 284.0;
    let card_h = 68.0;
    let gap_x = 16.0;
    let gap_y = 14.0;
    let start_x = 48.0;
    let start_y = 298.0;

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
        let icon = match card.kind {
            spotirust_core::models::ContentKind::LikedSongs => IconId::HeartFilled,
            _ => IconId::Play,
        };
        push_art_tile(dl, x + 6.0, y + 6.0, 56.0, 56.0, 6.0, card.accent_rgb, icon);
        push_text(dl, x + 74.0, y + 16.0, 15.0, true, TEXT_PRIMARY, &card.title, card_w - 86.0);
        push_text(
            dl,
            x + 74.0,
            y + 39.0,
            12.0,
            false,
            TEXT_SECONDARY,
            &card.subtitle,
            card_w - 86.0,
        );

        if focused {
            push_stroke(dl, x, y, card_w, card_h, 8.0, 3.0, FOCUS_WHITE);
        }
    }

    // "Made for you" horizontal shelf (y: 472..696 -> 708..1044 in 1080p)
    if let Some(shelf) = state.home.shelves.first() {
        push_text(dl, 48.0, 466.0, 22.0, true, TEXT_PRIMARY, &shelf.title, 400.0);
        let item_w = 220.0;
        let item_h = 196.0;
        let item_gap = 18.0;
        let shelf_y = 502.0;

        for (idx, item) in shelf.items.iter().take(5).enumerate() {
            let x = 48.0 + idx as f32 * (item_w + item_gap);
            let focused = state.focus == FocusZone::Shelf(idx);
            push_rect(dl, x, shelf_y, item_w, item_h, 10.0, BG_ELEVATED);
            push_art_tile(
                dl,
                x + 12.0,
                shelf_y + 12.0,
                item_w - 24.0,
                122.0,
                8.0,
                item.accent_rgb,
                IconId::Play,
            );
            push_text(
                dl,
                x + 12.0,
                shelf_y + 144.0,
                15.0,
                true,
                TEXT_PRIMARY,
                &item.title,
                item_w - 24.0,
            );
            push_text(
                dl,
                x + 12.0,
                shelf_y + 166.0,
                12.0,
                false,
                TEXT_SECONDARY,
                &item.subtitle,
                item_w - 24.0,
            );
            if focused {
                push_stroke(dl, x, shelf_y, item_w, item_h, 10.0, 3.0, FOCUS_WHITE);
            }
        }
    }
}

fn render_now_playing(state: &UiState, dl: &mut DrawList) {
    dl.push(DrawCmd::GradientRect {
        x: 0.0,
        y: 0.0,
        w: LOGICAL_WIDTH,
        h: LOGICAL_HEIGHT,
        top_color: [68, 36, 44, 255],
        bottom_color: BG_BASE,
    });
    render_top_bar(state, dl);

    // Large Album Art on left (maps to 132..564, 180..612 in 1080p)
    push_art_tile(
        dl,
        88.0,
        120.0,
        288.0,
        288.0,
        14.0,
        [182, 92, 68],
        IconId::Play,
    );

    let (title, artist, album, duration_ms, liked) = match &state.playback.track {
        Some(t) => (
            t.name.as_str(),
            t.artists_display(),
            t.album.name.as_str(),
            t.duration_ms.max(1),
            t.liked,
        ),
        None => ("Nothing Playing", "Select a track".to_string(), "", 180_000, false),
    };

    push_text(dl, 420.0, 148.0, 38.0, true, TEXT_PRIMARY, title, 760.0);
    push_text(dl, 420.0, 206.0, 22.0, false, TEXT_SECONDARY, artist, 760.0);
    push_text(dl, 420.0, 242.0, 16.0, false, TEXT_MUTED, album, 760.0);

    // Quality / ReplayGain badge
    push_rect(dl, 420.0, 290.0, 340.0, 34.0, 17.0, SURFACE_PILL);
    push_text(
        dl,
        436.0,
        299.0,
        13.0,
        true,
        SPOTIFY_GREEN,
        &state.audio_quality_badge,
        310.0,
    );

    // Progress bar (y: 454..464)
    let bar_x = 88.0;
    let bar_w = 1104.0;
    let bar_y = 454.0;
    let frac = (state.playback.progress_ms as f32 / duration_ms as f32).clamp(0.0, 1.0);
    push_rect(dl, bar_x, bar_y, bar_w, 8.0, 4.0, SURFACE_ALT);
    push_rect(dl, bar_x, bar_y, (bar_w * frac).max(8.0), 8.0, 4.0, SPOTIFY_GREEN);
    push_text(
        dl,
        bar_x,
        470.0,
        14.0,
        false,
        TEXT_SECONDARY,
        format_duration_ms(state.playback.progress_ms),
        100.0,
    );
    push_text(
        dl,
        bar_x + bar_w - 60.0,
        470.0,
        14.0,
        false,
        TEXT_SECONDARY,
        format_duration_ms(duration_ms),
        80.0,
    );

    // 10 Transport & Quick Action buttons (y: 510..610 -> 765..915 in 1080p)
    let buttons = [
        (0usize, IconId::Prev, "Prev", false),
        (
            1usize,
            if state.playback.is_playing {
                IconId::Pause
            } else {
                IconId::Play
            },
            "Play",
            true,
        ),
        (2usize, IconId::Next, "Next", false),
        (3usize, IconId::Shuffle, "Shuffle", state.playback.shuffle),
        (4usize, IconId::Repeat, "Repeat", state.playback.repeat != spotirust_core::models::RepeatMode::Off),
        (5usize, if liked { IconId::HeartFilled } else { IconId::Heart }, "Like", liked),
        (6usize, IconId::Lyrics, "Lyrics", false),
        (7usize, IconId::Queue, "Queue", false),
        (8usize, IconId::Radio, "Radio", false),
        (9usize, IconId::Devices, "Devices", false),
    ];

    let btn_w = 96.0;
    let btn_gap = 14.0;
    let start_x = 96.0;
    let btn_y = 516.0;
    for (idx, icon, label, active) in buttons {
        let x = start_x + idx as f32 * (btn_w + btn_gap);
        let focused = state.focus == FocusZone::NowPlayingControls(idx);
        let bg = if idx == 1 {
            SPOTIFY_GREEN
        } else if active {
            SURFACE_ALT
        } else {
            SURFACE
        };
        push_rect(dl, x, btn_y, btn_w, 72.0, 12.0, bg);
        if focused {
            push_stroke(dl, x, btn_y, btn_w, 72.0, 12.0, 3.0, FOCUS_WHITE);
        }
        let icon_col = if idx == 1 {
            BG_BASE
        } else if active {
            SPOTIFY_GREEN
        } else {
            TEXT_PRIMARY
        };
        push_icon(dl, x + 32.0, btn_y + 12.0, 30.0, icon_col, icon);
        push_text(
            dl,
            x + 12.0,
            btn_y + 48.0,
            12.0,
            active || focused,
            if idx == 1 { BG_BASE } else { TEXT_PRIMARY },
            label,
            btn_w - 24.0,
        );
    }

    // Color-key legend footer
    push_text(
        dl,
        88.0,
        640.0,
        13.0,
        false,
        TEXT_SECONDARY,
        "Remote Shortcuts: [RED] Like   [GREEN] Queue   [YELLOW] Lyrics   [BLUE] Jam",
        1000.0,
    );
}

fn render_lyrics(state: &UiState, dl: &mut DrawList) {
    dl.push(DrawCmd::GradientRect {
        x: 0.0,
        y: 0.0,
        w: LOGICAL_WIDTH,
        h: LOGICAL_HEIGHT,
        top_color: [34, 48, 64, 255],
        bottom_color: BG_BASE,
    });
    render_top_bar(state, dl);

    let track_name = state
        .playback
        .track
        .as_ref()
        .map(|t| t.name.as_str())
        .unwrap_or("Lyrics");
    push_text(
        dl,
        136.0,
        88.0,
        24.0,
        true,
        TEXT_PRIMARY,
        format!("{} - Lyrics ({})", track_name, state.lyrics.source),
        980.0,
    );

    if state.lyrics.instrumental || state.lyrics.lines.is_empty() {
        push_rect(dl, 136.0, 220.0, 1008.0, 140.0, 12.0, SURFACE);
        push_text(
            dl,
            180.0,
            274.0,
            28.0,
            true,
            TEXT_PRIMARY,
            "Instrumental / No Synced Lyrics Available",
            920.0,
        );
        return;
    }

    let active_idx = spotirust_lyrics::active_line(&state.lyrics, state.playback.progress_ms)
        .unwrap_or_else(|| match state.focus {
            FocusZone::LyricsLine(i) => i,
            _ => 0,
        });

    let mut y = 152.0 - state.scroll_y;
    for (idx, line) in state.lyrics.lines.iter().enumerate() {
        if y > 650.0 {
            break;
        }
        if y + 54.0 >= 120.0 {
            let is_active = idx == active_idx;
            let focused = state.focus == FocusZone::LyricsLine(idx);
            if is_active {
                push_rect(dl, 124.0, y - 6.0, 1032.0, 54.0, 10.0, [255, 255, 255, 22]);
            }
            if focused {
                push_stroke(dl, 124.0, y - 6.0, 1032.0, 54.0, 10.0, 2.0, FOCUS_WHITE);
            }
            let col = if is_active {
                TEXT_PRIMARY
            } else if idx < active_idx {
                TEXT_MUTED
            } else {
                TEXT_SECONDARY
            };
            push_text(
                dl,
                144.0,
                y + 4.0,
                if is_active { 28.0 } else { 22.0 },
                is_active,
                col,
                &line.text,
                990.0,
            );
        }
        y += 68.0;
    }
}

fn render_queue(state: &UiState, dl: &mut DrawList) {
    // Left ambient darkened album art backdrop (matches queue_official.png)
    dl.push(DrawCmd::GradientRect {
        x: 0.0,
        y: 0.0,
        w: 750.0,
        h: LOGICAL_HEIGHT,
        top_color: [62, 34, 24, 255],
        bottom_color: [16, 12, 10, 255],
    });
    push_art_tile(dl, 48.0, 540.0, 96.0, 96.0, 10.0, [144, 72, 48], IconId::Play);
    if let Some(ref tr) = state.playback.track {
        push_text(dl, 164.0, 558.0, 28.0, true, TEXT_PRIMARY, &tr.name, 540.0);
        push_text(dl, 164.0, 598.0, 16.0, false, TEXT_SECONDARY, tr.artists_display(), 540.0);
    }

    // Right dark translucent queue drawer (x: 750..1260 -> 1125..1890 in 1080p)
    push_rect(dl, 750.0, 24.0, 506.0, 672.0, 12.0, SURFACE_GLASS);
    push_text(dl, 778.0, 48.0, 16.0, true, TEXT_PRIMARY, "Now playing", 440.0);
    if let Some(ref tr) = state.playback.track {
        push_rect(dl, 774.0, 82.0, 458.0, 58.0, 8.0, SURFACE);
        push_art_tile(dl, 782.0, 90.0, 42.0, 42.0, 6.0, [144, 72, 48], IconId::Play);
        push_text(dl, 836.0, 90.0, 15.0, true, SPOTIFY_GREEN, &tr.name, 380.0);
        push_text(dl, 836.0, 112.0, 13.0, false, TEXT_SECONDARY, tr.artists_display(), 380.0);
    }

    push_text(dl, 778.0, 162.0, 16.0, true, TEXT_PRIMARY, "Next in Queue", 440.0);
    for (idx, tr) in state.queue_up_next.iter().take(7).enumerate() {
        let y = 198.0 + idx as f32 * 68.0;
        let focused = state.focus == FocusZone::QueueList(idx);
        push_rect(
            dl,
            774.0,
            y,
            458.0,
            58.0,
            8.0,
            if focused { SURFACE_ALT } else { [24, 24, 24, 220] },
        );
        if focused {
            push_stroke(dl, 774.0, y, 458.0, 58.0, 8.0, 2.5, FOCUS_WHITE);
        }
        let rgb = [
            ((idx * 47 + 80) % 180 + 40) as u8,
            ((idx * 83 + 110) % 180 + 40) as u8,
            ((idx * 131 + 60) % 180 + 40) as u8,
        ];
        push_art_tile(dl, 782.0, y + 8.0, 42.0, 42.0, 6.0, rgb, IconId::Queue);
        push_text(dl, 836.0, y + 8.0, 15.0, true, TEXT_PRIMARY, &tr.name, 320.0);
        push_text(dl, 836.0, y + 30.0, 13.0, false, TEXT_SECONDARY, tr.artists_display(), 320.0);
        push_text(dl, 1170.0, y + 18.0, 13.0, false, TEXT_MUTED, tr.duration_display(), 56.0);
    }
}

fn render_library(state: &UiState, dl: &mut DrawList) {
    render_top_bar(state, dl);

    // Left vertical tabs
    for (idx, tab) in LibraryTab::ALL.iter().enumerate() {
        let y = 104.0 + idx as f32 * 64.0;
        let active = state.library_tab == *tab;
        let focused = state.focus == FocusZone::LibraryTabs(idx);
        push_rect(
            dl,
            36.0,
            y,
            188.0,
            50.0,
            8.0,
            if active { SURFACE_ALT } else { SURFACE },
        );
        if focused {
            push_stroke(dl, 36.0, y, 188.0, 50.0, 8.0, 2.5, FOCUS_WHITE);
        }
        let col = if active { SPOTIFY_GREEN } else { TEXT_PRIMARY };
        push_text(dl, 52.0, y + 15.0, 15.0, active, col, tab.label(), 156.0);
    }

    // Right 3-column grid (x: 248..1240 -> 372..1860 in 1080p)
    let cards: Vec<(String, String, [u8; 3])> = match state.library_tab {
        LibraryTab::LikedSongs => state
            .liked_tracks
            .iter()
            .map(|t| (t.name.clone(), t.artists_display(), [95, 75, 220]))
            .collect(),
        LibraryTab::Playlists => state
            .playlists
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let palette = [
                    [110, 200, 175],
                    [230, 165, 115],
                    [145, 185, 235],
                    [225, 190, 95],
                    [195, 145, 225],
                    [130, 215, 145],
                ];
                (p.name.clone(), format!("{} tracks", p.total_tracks), palette[i % palette.len()])
            })
            .collect(),
        LibraryTab::Albums => state
            .albums
            .iter()
            .map(|a| (a.name.clone(), format!("{} tracks", a.total_tracks), [190, 96, 72]))
            .collect(),
        LibraryTab::Artists => state
            .artists
            .iter()
            .map(|a| (a.name.clone(), "Artist".to_string(), [120, 120, 180]))
            .collect(),
        LibraryTab::Shows => state
            .shows
            .iter()
            .map(|s| (s.name.clone(), s.publisher.clone(), [210, 168, 48]))
            .collect(),
    };

    let card_w = 312.0;
    let card_h = 220.0;
    let gap = 18.0;
    for (idx, (title, sub, rgb)) in cards.iter().take(6).enumerate() {
        let col = (idx % 3) as f32;
        let row = (idx / 3) as f32;
        let x = 248.0 + col * (card_w + gap);
        let y = 104.0 + row * (card_h + gap);
        let focused = state.focus == FocusZone::LibraryGrid(idx);
        push_rect(dl, x, y, card_w, card_h, 10.0, BG_ELEVATED);
        push_art_tile(dl, x + 14.0, y + 14.0, card_w - 28.0, 134.0, 8.0, *rgb, IconId::Library);
        push_text(dl, x + 14.0, y + 158.0, 16.0, true, TEXT_PRIMARY, title, card_w - 28.0);
        push_text(dl, x + 14.0, y + 184.0, 13.0, false, TEXT_SECONDARY, sub, card_w - 28.0);
        if focused {
            push_stroke(dl, x, y, card_w, card_h, 10.0, 3.0, FOCUS_WHITE);
        }
    }
}

fn render_search(state: &UiState, dl: &mut DrawList) {
    render_top_bar(state, dl);

    // Search input bar (x: 48..570, y: 88..140)
    push_rect(dl, 48.0, 88.0, 522.0, 52.0, 26.0, SURFACE);
    push_stroke(dl, 48.0, 88.0, 522.0, 52.0, 26.0, 1.5, BORDER_SUBTLE);
    push_icon(dl, 68.0, 102.0, 22.0, TEXT_SECONDARY, IconId::Search);
    let q_text = if state.search_query.is_empty() {
        "Search artists, songs, or podcasts"
    } else {
        state.search_query.as_str()
    };
    push_text(dl, 102.0, 102.0, 18.0, true, TEXT_PRIMARY, q_text, 440.0);

    // On-screen TV keyboard (x: 48..570, y: 164..544 -> 72..855, 246..816 in 1080p)
    let key_w = 68.0;
    let key_h = 64.0;
    let gap = 7.0;
    for (r, row) in SEARCH_KB_ROWS.iter().enumerate() {
        for (c, label) in row.iter().enumerate() {
            let x = 48.0 + c as f32 * (key_w + gap);
            let y = 166.0 + r as f32 * (key_h + gap);
            let focused = state.focus == FocusZone::SearchKeyboard(r, c);
            let is_go = *label == "GO";
            let bg = if is_go {
                SPOTIFY_GREEN
            } else if focused {
                [136, 136, 144, 255]
            } else {
                [58, 58, 64, 255]
            };
            push_rect(dl, x, y, key_w, key_h, 8.0, bg);
            if focused {
                push_stroke(dl, x, y, key_w, key_h, 8.0, 3.0, FOCUS_WHITE);
            }
            let sz = if label.len() > 2 { 16.0 } else { 26.0 };
            let txt_col = if is_go { BG_BASE } else { TEXT_PRIMARY };
            push_text(dl, x + 14.0, y + 18.0, sz, true, txt_col, *label, key_w - 16.0);
        }
    }

    // Generation cancellation status badge
    let gen_txt = format!(
        "Search Gen #{} ({})",
        state.search_gen.current(),
        if state.search_pending { "Updating..." } else { "Ready" }
    );
    push_text(dl, 48.0, 540.0, 13.0, false, TEXT_SECONDARY, gen_txt, 500.0);

    // Filtered results panel on right (x: 600..1232 -> 900..1848 in 1080p)
    push_text(dl, 600.0, 92.0, 22.0, true, TEXT_PRIMARY, "Top Results", 400.0);
    for (idx, tr) in state.search_results.tracks.iter().take(6).enumerate() {
        let y = 148.0 + idx as f32 * 80.0;
        let focused = state.focus == FocusZone::SearchResults(idx);
        push_rect(
            dl,
            600.0,
            y,
            632.0,
            68.0,
            8.0,
            if focused { SURFACE_ALT } else { BG_ELEVATED },
        );
        if focused {
            push_stroke(dl, 600.0, y, 632.0, 68.0, 8.0, 2.5, FOCUS_WHITE);
        }
        let sr_rgb = [
            [135, 225, 165],
            [230, 180, 130],
            [150, 195, 240],
            [235, 205, 115],
            [210, 160, 235],
            [155, 220, 205],
        ][idx % 6];
        push_art_tile(dl, 610.0, y + 7.0, 54.0, 54.0, 6.0, sr_rgb, IconId::Play);
        push_text(dl, 678.0, y + 12.0, 17.0, true, TEXT_PRIMARY, &tr.name, 460.0);
        push_text(dl, 678.0, y + 38.0, 14.0, false, TEXT_SECONDARY, tr.artists_display(), 460.0);
        push_text(dl, 1166.0, y + 23.0, 13.0, false, TEXT_MUTED, tr.duration_display(), 56.0);
    }
}

fn render_radio(state: &UiState, dl: &mut DrawList) {
    dl.push(DrawCmd::GradientRect {
        x: 0.0,
        y: 0.0,
        w: LOGICAL_WIDTH,
        h: 260.0,
        top_color: [42, 92, 72, 220],
        bottom_color: BG_BASE,
    });
    render_top_bar(state, dl);

    push_art_tile(dl, 56.0, 92.0, 132.0, 132.0, 10.0, [110, 215, 150], IconId::Radio);
    push_text(dl, 212.0, 102.0, 32.0, true, TEXT_PRIMARY, &state.radio.title, 760.0);
    push_text(dl, 212.0, 146.0, 16.0, false, TEXT_SECONDARY, &state.radio.subtitle, 760.0);

    // Play Radio & Queue All buttons
    let btn0_focus = state.focus == FocusZone::RadioActions(0);
    push_rect(dl, 212.0, 182.0, 164.0, 42.0, 21.0, SPOTIFY_GREEN);
    if btn0_focus {
        push_stroke(dl, 212.0, 182.0, 164.0, 42.0, 21.0, 2.5, FOCUS_WHITE);
    }
    push_text(dl, 248.0, 194.0, 15.0, true, BG_BASE, "Play Radio", 120.0);

    let btn1_focus = state.focus == FocusZone::RadioActions(1);
    push_rect(dl, 392.0, 182.0, 164.0, 42.0, 21.0, SURFACE);
    if btn1_focus {
        push_stroke(dl, 392.0, 182.0, 164.0, 42.0, 21.0, 2.5, FOCUS_WHITE);
    }
    push_text(dl, 430.0, 194.0, 15.0, true, TEXT_PRIMARY, "Queue All", 120.0);

    for (idx, tr) in state.radio.tracks.iter().take(6).enumerate() {
        let y = 250.0 + idx as f32 * 68.0;
        let focused = state.focus == FocusZone::RadioTracks(idx);
        push_rect(
            dl,
            56.0,
            y,
            1168.0,
            58.0,
            8.0,
            if focused { SURFACE_ALT } else { BG_ELEVATED },
        );
        if focused {
            push_stroke(dl, 56.0, y, 1168.0, 58.0, 8.0, 2.5, FOCUS_WHITE);
        }
        push_text(dl, 74.0, y + 19.0, 15.0, true, TEXT_SECONDARY, format!("{}", idx + 1), 30.0);
        let r_rgb = [
            [130, 215, 155],
            [225, 175, 125],
            [145, 190, 235],
            [225, 195, 110],
            [200, 150, 225],
            [145, 215, 195],
        ][idx % 6];
        push_art_tile(dl, 110.0, y + 5.0, 48.0, 48.0, 6.0, r_rgb, IconId::Play);
        push_text(dl, 172.0, y + 10.0, 17.0, true, TEXT_PRIMARY, &tr.name, 520.0);
        push_text(dl, 172.0, y + 34.0, 14.0, false, TEXT_SECONDARY, tr.artists_display(), 520.0);
        push_text(dl, 1140.0, y + 19.0, 14.0, false, TEXT_MUTED, tr.duration_display(), 68.0);
    }
}

fn render_jam(state: &UiState, dl: &mut DrawList) {
    // Matches jam_official.png
    push_rect(dl, 48.0, 48.0, 1184.0, 624.0, 20.0, BG_ELEVATED);

    // Header: <- <Host>'s Jam
    let back_focus = state.focus == FocusZone::JamControls(0);
    push_rect(dl, 76.0, 82.0, 44.0, 44.0, 22.0, SURFACE);
    if back_focus {
        push_stroke(dl, 76.0, 82.0, 44.0, 44.0, 22.0, 2.5, FOCUS_WHITE);
    }
    push_icon(dl, 86.0, 92.0, 24.0, TEXT_PRIMARY, IconId::Back);
    push_text(
        dl,
        138.0,
        90.0,
        26.0,
        true,
        TEXT_PRIMARY,
        format!("{}'s Jam", state.jam.host_name),
        520.0,
    );

    // End Jam pill top-right
    let end_focus = state.focus == FocusZone::JamControls(1);
    push_rect(dl, 920.0, 82.0, 184.0, 46.0, 23.0, SURFACE);
    push_stroke(
        dl,
        920.0,
        82.0,
        184.0,
        46.0,
        23.0,
        if end_focus { 3.0 } else { 1.5 },
        if end_focus { FOCUS_WHITE } else { BORDER_SUBTLE },
    );
    push_icon(dl, 940.0, 93.0, 22.0, TEXT_PRIMARY, IconId::Jam);
    push_text(dl, 976.0, 95.0, 16.0, true, TEXT_PRIMARY, "End Jam", 110.0);

    // Left: Join the Jam instructions + View Guests pill
    push_text(dl, 88.0, 186.0, 30.0, true, TEXT_PRIMARY, "Join the Jam", 520.0);
    push_text(
        dl,
        88.0,
        236.0,
        18.0,
        false,
        TEXT_SECONDARY,
        "Others can join by scanning the QR code",
        560.0,
    );
    push_text(
        dl,
        88.0,
        264.0,
        18.0,
        false,
        TEXT_SECONDARY,
        "with the Spotify app on their phone.",
        560.0,
    );

    let guests_focus = state.focus == FocusZone::JamControls(2);
    push_rect(dl, 88.0, 470.0, 220.0, 54.0, 27.0, SURFACE);
    push_stroke(
        dl,
        88.0,
        470.0,
        220.0,
        54.0,
        27.0,
        if guests_focus { 3.0 } else { 1.5 },
        if guests_focus { FOCUS_WHITE } else { BORDER_SUBTLE },
    );
    push_text(
        dl,
        134.0,
        487.0,
        16.0,
        true,
        TEXT_PRIMARY,
        format!("View Guests ({})", state.jam.guests.len()),
        150.0,
    );

    if state.show_jam_guests {
        for (i, g) in state.jam.guests.iter().take(3).enumerate() {
            push_text(
                dl,
                88.0,
                544.0 + i as f32 * 26.0,
                14.0,
                g.is_host,
                if g.is_host { SPOTIFY_GREEN } else { TEXT_PRIMARY },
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
}

fn render_devices(state: &UiState, dl: &mut DrawList) {
    render_top_bar(state, dl);
    push_text(dl, 130.0, 94.0, 28.0, true, TEXT_PRIMARY, "Connect to a device", 500.0);

    for (idx, dev) in state.devices.iter().take(5).enumerate() {
        let y = 152.0 + idx as f32 * 96.0;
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

        let col = if dev.is_active { SPOTIFY_GREEN } else { TEXT_PRIMARY };
        push_icon(dl, 156.0, y + 21.0, 34.0, col, IconId::Devices);
        push_text(dl, 212.0, y + 16.0, 18.0, true, col, &dev.name, 560.0);
        let status = if dev.is_active {
            format!("Listening on {} - Volume {}%", dev.kind, dev.volume_percent)
        } else {
            format!("{} - Volume {}%", dev.kind, dev.volume_percent)
        };
        push_text(dl, 212.0, y + 44.0, 14.0, false, TEXT_SECONDARY, status, 560.0);

        // Volume bar
        push_rect(dl, 860.0, y + 34.0, 240.0, 10.0, 5.0, SURFACE);
        let vw = (240.0 * (dev.volume_percent as f32 / 100.0)).max(8.0);
        push_rect(dl, 860.0, y + 34.0, vw, 10.0, 5.0, col);
    }
}

fn render_login(state: &UiState, dl: &mut DrawList) {
    dl.push(DrawCmd::GradientRect {
        x: 0.0,
        y: 0.0,
        w: LOGICAL_WIDTH,
        h: LOGICAL_HEIGHT,
        top_color: [20, 62, 38, 220],
        bottom_color: BG_BASE,
    });

    push_text(dl, 72.0, 88.0, 36.0, true, TEXT_PRIMARY, "Log in to SpotiRust TV", 620.0);
    push_text(
        dl,
        72.0,
        152.0,
        18.0,
        false,
        TEXT_SECONDARY,
        "1. Scan the QR code with your phone camera, or open:",
        620.0,
    );
    push_rect(dl, 72.0, 192.0, 600.0, 52.0, 10.0, SURFACE);
    push_text(
        dl,
        92.0,
        208.0,
        18.0,
        true,
        SPOTIFY_GREEN,
        &state.login_pairing_url,
        560.0,
    );
    push_text(
        dl,
        72.0,
        268.0,
        18.0,
        false,
        TEXT_SECONDARY,
        "2. Authorize Spotify on your phone. Your TV will sign in automatically.",
        620.0,
    );

    // Client ID probe status pill
    push_rect(dl, 72.0, 330.0, 440.0, 44.0, 22.0, SURFACE_PILL);
    push_icon(dl, 90.0, 340.0, 22.0, SPOTIFY_GREEN, IconId::Check);
    push_text(
        dl,
        124.0,
        342.0,
        15.0,
        true,
        TEXT_PRIMARY,
        &state.client_id_status,
        370.0,
    );

    // Action buttons
    let b0 = state.focus == FocusZone::LoginActions(0);
    push_rect(dl, 72.0, 430.0, 210.0, 52.0, 26.0, SPOTIFY_GREEN);
    if b0 {
        push_stroke(dl, 72.0, 430.0, 210.0, 52.0, 26.0, 3.0, FOCUS_WHITE);
    }
    push_text(dl, 114.0, 446.0, 16.0, true, BG_BASE, "Refresh QR", 140.0);

    let b1 = state.focus == FocusZone::LoginActions(1);
    push_rect(dl, 304.0, 430.0, 210.0, 52.0, 26.0, SURFACE);
    if b1 {
        push_stroke(dl, 304.0, 430.0, 210.0, 52.0, 26.0, 3.0, FOCUS_WHITE);
    }
    push_text(dl, 342.0, 446.0, 16.0, true, TEXT_PRIMARY, "Preview Home", 150.0);

    // Right: High-contrast scannable white QR box (x: 755..1125, y: 145..515 -> 1132..1687, 217..772 in 1080p)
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
}
