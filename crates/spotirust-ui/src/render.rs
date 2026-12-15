//! SpotiRust TV — Flagship Living-Room TV Renderer (Official Spotify TV + Spotifast 2025).
//! Logical 1280×720 coordinate space (scaled 1.5× to 1920×1080 on LG webOS TV).

use crate::icon_atlas::IconId;
use crate::state::{
    ArtistDiscographyFilter, FocusZone, LibraryTab, ScreenId, SearchFilter, TrackContextMenuState,
    TrackMenuItem, UiState, ARTIST_BODY_TOP, ARTIST_CARD_H, ARTIST_CARD_ROW_STEP,
    ARTIST_RELATED_H, COLLECTION_LIST_TOP, KB_DIGITS, KB_ROWS_EN, KB_ROWS_RU, LIB_GRID_ROW_STEP,
    LIB_GRID_TOP, LIKED_LIST_TOP, LYRICS_LIST_TOP, LYRICS_ROW_STRIDE, QUEUE_LIST_TOP,
    RADIO_LIST_TOP, SEARCH_LIST_TOP, SEARCH_ROW_H, SEARCH_ROW_STRIDE, TRACK_ROW_H,
    TRACK_ROW_STRIDE,
};
use crate::theme::{
    with_alpha, Rgba, BG_BASE, BG_CINEMA, BG_RAIL, BORDER_FAINT, BORDER_SUBTLE, CONTENT_PAD_X,
    CONTENT_RIGHT, ERROR_RED, FOCUS_HALO, FOCUS_STROKE_W, FOCUS_WHITE, INFO_BLUE, LOGICAL_HEIGHT,
    LOGICAL_WIDTH, LYRICS_SYNC_BTN_H, LYRICS_SYNC_BTN_W, LYRICS_SYNC_BTN_X, LYRICS_SYNC_BTN_Y,
    ON_GREEN, RAIL_COLLAPSED_W, RAIL_EXPANDED_W, SPOTIFY_GREEN, SPOTIFY_GREEN_BRIGHT,
    SPOTIFY_GREEN_DIM, SURFACE, SURFACE_FOCUSED, SURFACE_GLASS, SURFACE_RAISED, SURFACE_TILE,
    TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY, TOP_NP_PILL_H, TOP_NP_PILL_W, TOP_NP_PILL_X,
    TOP_NP_PILL_Y, WARN_AMBER,
};
use spotirust_core::i18n::{strings, Lang, Strings};
use spotirust_core::models::{ContentKind, RepeatMode, Track};
use spotirust_core::qr::QrCode;
use spotirust_webos::{DrawCmd, DrawList};
use std::fmt::Write as _;

const CONTENT_LEFT: f32 = RAIL_COLLAPSED_W + CONTENT_PAD_X; // 106.0
const CONTENT_W: f32 = CONTENT_RIGHT - CONTENT_LEFT; // 1142.0

/// Measures exact logical pixel advance width of `text` using the baked font atlas.
pub(crate) fn measure_text_width(text: &str, size: f32, bold: bool) -> f32 {
    let scale = size / crate::font_atlas::BAKED_SIZE;
    let mut w = 0.0;
    for ch in text.chars() {
        if let Some(g) = crate::font_atlas::find_glyph(ch, bold) {
            w += (g.adv_16 as f32 / 16.0) * scale;
        } else {
            w += size * 0.45;
        }
    }
    w
}

/// Returns the `DrawCmd::Text` y-coordinate that optically centers text vertically inside
/// `[rect_y, rect_y + rect_h]` using the baked font atlas cap-height metrics (`yoff=12, base=52, baked=54`).
fn text_center_y(rect_y: f32, rect_h: f32, font_size: f32) -> f32 {
    rect_y + rect_h * 0.5 - font_size * 0.60
}

/// Returns the `DrawCmd::Text` x-coordinate that centers `text` horizontally inside `[rect_x, rect_x + rect_w]`.
fn text_center_x(rect_x: f32, rect_w: f32, text: &str, font_size: f32, bold: bool) -> f32 {
    let tw = measure_text_width(text, font_size, bold);
    rect_x + ((rect_w - tw) * 0.5).max(0.0)
}

/// Deterministic FNV-1a 64-bit texture ID for artwork URLs (shared with `spotirust-app` texture cache).
pub fn artwork_texture_id(url: &str) -> u64 {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in trimmed.as_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    if hash == 0 {
        1
    } else {
        hash
    }
}

/// Builds a fresh `Vec<DrawCmd>` for the given UI state (defaults to English).
pub fn build_ui_draw_list(state: &UiState) -> Vec<DrawCmd> {
    let mut dl = DrawList::new();
    build_ui_draw_list_into_with_lang(state, Lang::En, &mut dl);
    dl.commands
}

/// Populates a reusable `DrawList` in English.
pub fn build_ui_draw_list_into(state: &UiState, dl: &mut DrawList) {
    build_ui_draw_list_into_with_lang(state, Lang::En, dl);
}

/// Populates a reusable `DrawList` with full i18n support.
pub fn build_ui_draw_list_into_with_lang(state: &UiState, lang: Lang, dl: &mut DrawList) {
    dl.clear();
    let s = strings(lang);

    let is_cinema = matches!(state.screen, ScreenId::NowPlaying | ScreenId::Lyrics);
    let bg = if is_cinema { BG_CINEMA } else { BG_BASE };

    // Base obsidian canvas
    dl.push(DrawCmd::Rect {
        x: 0.0,
        y: 0.0,
        w: LOGICAL_WIDTH,
        h: LOGICAL_HEIGHT,
        radius: 0.0,
        color: bg,
    });

    // Silky per-pixel atmospheric ambient wash (zero concentric ring banding)
    match state.screen {
        ScreenId::Home => {
            push_ambient_wash(dl, 0.0, 0.0, LOGICAL_WIDTH, 250.0, [24, 116, 68], 44);
        }
        ScreenId::CollectionDetail => {
            let rgb = accent_from_str(&state.collection_detail.title);
            push_ambient_wash(dl, 0.0, 0.0, LOGICAL_WIDTH, 290.0, rgb, 74);
        }
        ScreenId::ArtistDetail => {
            let rgb = accent_from_str(&state.artist_detail.page.artist.name);
            push_ambient_wash(dl, 0.0, 0.0, LOGICAL_WIDTH, 290.0, rgb, 78);
        }
        ScreenId::NowPlaying | ScreenId::Lyrics => {
            let (primary, secondary, deep) = state.now_playing_palette.unwrap_or_else(|| {
                let base = state.now_playing_accent.unwrap_or_else(|| {
                    state
                        .playback
                        .track
                        .as_ref()
                        .map(|t| accent_from_str(&t.album.name))
                        .unwrap_or([36, 136, 108])
                });
                let sec = [
                    ((base[2] as u16 * 78 / 100) + 22).min(255) as u8,
                    ((base[0] as u16 * 72 / 100) + 18).min(255) as u8,
                    ((base[1] as u16 * 88 / 100) + 28).min(255) as u8,
                ];
                let dp = [
                    ((base[0] as u16 * 32 / 100) + 10).min(255) as u8,
                    ((base[1] as u16 * 32 / 100) + 10).min(255) as u8,
                    ((base[2] as u16 * 36 / 100) + 14).min(255) as u8,
                ];
                (base, sec, dp)
            });
            // Smooth multi-color atmospheric gradient backdrop (no zoomed background cover image)
            dl.push(DrawCmd::GradientRect {
                x: 0.0,
                y: 0.0,
                w: LOGICAL_WIDTH,
                h: LOGICAL_HEIGHT,
                top_color: [deep[0], deep[1], deep[2], 255],
                bottom_color: [8, 10, 12, 255],
            });
            // Seamless full-width primary atmospheric wash (zero vertical seams)
            push_ambient_wash(
                dl,
                0.0,
                0.0,
                LOGICAL_WIDTH,
                LOGICAL_HEIGHT * 0.80,
                primary,
                116,
            );
            // Seamless full-width secondary upper-band tonal blend
            push_ambient_wash(
                dl,
                0.0,
                0.0,
                LOGICAL_WIDTH,
                LOGICAL_HEIGHT * 0.52,
                secondary,
                58,
            );
            // Bottom cinema readability vignette behind progress bar & transport dock
            dl.push(DrawCmd::GradientRect {
                x: 0.0,
                y: LOGICAL_HEIGHT * 0.48,
                w: LOGICAL_WIDTH,
                h: LOGICAL_HEIGHT * 0.52,
                top_color: with_alpha(BG_CINEMA, 0),
                bottom_color: [8, 10, 12, 236],
            });
        }
        ScreenId::Login => {
            push_ambient_wash(dl, 0.0, 0.0, LOGICAL_WIDTH, 340.0, [29, 168, 78], 52);
        }
        _ => {
            push_ambient_wash(dl, 0.0, 0.0, LOGICAL_WIDTH, 210.0, [48, 84, 108], 32);
        }
    }

    match state.screen {
        ScreenId::Home => render_home(state, s, lang, dl),
        ScreenId::CollectionDetail => render_collection_detail(state, s, lang, dl),
        ScreenId::NowPlaying => render_now_playing(state, s, dl),
        ScreenId::Lyrics => render_lyrics(state, s, dl),
        ScreenId::Queue => render_queue(state, s, lang, dl),
        ScreenId::Library => render_library(state, s, lang, dl),
        ScreenId::Search => render_search(state, s, lang, dl),
        ScreenId::Devices => render_devices(state, s, lang, dl),
        ScreenId::Login => render_login(state, s, lang, dl),
        ScreenId::Radio => render_radio(state, s, lang, dl),
        ScreenId::Jam => render_jam(state, s, lang, dl),
        ScreenId::ArtistDetail => render_artist_detail(state, s, lang, dl),
    }

    // Smooth 56px bottom vignette scrim on scrolling browsing screens so peeking cards/rows melt gracefully
    if matches!(
        state.screen,
        ScreenId::Home
            | ScreenId::CollectionDetail
            | ScreenId::Library
            | ScreenId::Search
            | ScreenId::Queue
            | ScreenId::Radio
            | ScreenId::ArtistDetail
    ) {
        push_bottom_fade_vignette(dl, RAIL_COLLAPSED_W, LOGICAL_WIDTH - RAIL_COLLAPSED_W);
    }

    // Official Spotify TV Top-Right Frosted Now-Playing Glass Capsule (or minimal status dot)
    if state.screen.has_left_rail() {
        render_top_now_playing_pill(state, dl);
    }

    // Official Spotify TV Obsidian Left Icon Rail (drawn on top so expanding never shifts content)
    if state.screen.has_left_rail() {
        render_left_rail(state, s, dl);
    }

    // Long-press OK Track Context Menu modal overlay (above screen & rail)
    if let Some(ref menu) = state.track_menu {
        render_track_context_menu(state, menu, s, dl);
    }

    // Non-intrusive global status / offline / rate-limit toast
    render_status_banner(state, s, lang, dl);
}

// ============================================================================
// Flagship Elevation, Glass, Bloom, Shadow & Editorial Artwork Primitives
// ============================================================================

/// Multi-layer 3-step soft cinema drop shadow using SDF anti-aliased rounded rects.
#[allow(clippy::too_many_arguments)]
fn push_soft_shadow(
    dl: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    spread: f32,
    alpha: u8,
) {
    let a = alpha as f32;
    let layers: [(f32, f32, f32); 3] = [
        (spread, spread * 1.15, 0.14),
        (spread * 0.56, spread * 0.65, 0.26),
        (spread * 0.22, spread * 0.28, 0.44),
    ];
    for &(pad, dy, factor) in &layers {
        let la = (a * factor).round().clamp(1.0, 255.0) as u8;
        dl.push(DrawCmd::Rect {
            x: x - pad,
            y: y + dy - pad * 0.25,
            w: w + pad * 2.0,
            h: h + pad * 2.0,
            radius: radius + pad,
            color: [0, 0, 0, la],
        });
    }
}

/// Silky-smooth per-pixel vertical atmospheric wash (two-stage ease-out, zero ring banding).
fn push_ambient_wash(
    dl: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    rgb: [u8; 3],
    top_alpha: u8,
) {
    let mid_h = h * 0.45;
    let mid_alpha = (top_alpha as u16 * 38 / 100) as u8;
    dl.push(DrawCmd::GradientRect {
        x,
        y,
        w,
        h: mid_h,
        top_color: [rgb[0], rgb[1], rgb[2], top_alpha],
        bottom_color: [rgb[0], rgb[1], rgb[2], mid_alpha],
    });
    dl.push(DrawCmd::GradientRect {
        x,
        y: y + mid_h,
        w,
        h: h - mid_h,
        top_color: [rgb[0], rgb[1], rgb[2], mid_alpha],
        bottom_color: [rgb[0], rgb[1], rgb[2], 0],
    });
}

/// Elevated frosted glass panel with subtle 1px translucent outer rim.
#[allow(clippy::too_many_arguments)]
fn push_glass_surface(
    dl: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    fill: Rgba,
    rim_alpha: u8,
) {
    dl.push(DrawCmd::Rect {
        x,
        y,
        w,
        h,
        radius,
        color: fill,
    });
    if rim_alpha > 0 {
        dl.push(DrawCmd::StrokeRect {
            x,
            y,
            w,
            h,
            radius,
            width: 1.0,
            color: [255, 255, 255, rim_alpha],
        });
    }
}

/// Luminous soft focus halo (outer soft glow + crisp 2px luminous white ring).
fn push_focus_halo(dl: &mut DrawList, x: f32, y: f32, w: f32, h: f32, radius: f32) {
    dl.push(DrawCmd::StrokeRect {
        x: x - 3.0,
        y: y - 3.0,
        w: w + 6.0,
        h: h + 6.0,
        radius: radius + 3.0,
        width: 4.5,
        color: FOCUS_HALO,
    });
    dl.push(DrawCmd::StrokeRect {
        x: x - 1.0,
        y: y - 1.0,
        w: w + 2.0,
        h: h + 2.0,
        radius: radius + 1.0,
        width: FOCUS_STROKE_W,
        color: FOCUS_WHITE,
    });
}

/// Smooth 56px bottom fade vignette so scrolling shelves & rows melt cleanly into `#0E0E10`.
fn push_bottom_fade_vignette(dl: &mut DrawList, x: f32, w: f32) {
    dl.push(DrawCmd::GradientRect {
        x,
        y: LOGICAL_HEIGHT - 58.0,
        w,
        h: 58.0,
        top_color: with_alpha(BG_BASE, 0),
        bottom_color: BG_BASE,
    });
}

/// Crisp 3-bar animated emerald equalizer indicator (for Top Now Playing capsule & active track row).
fn push_equalizer_bars_at(dl: &mut DrawList, x: f32, bottom_y: f32, color: Rgba, t: f32, playing: bool) {
    let heights = if playing {
        [
            6.0 + 9.0 * (0.5 + 0.5 * (t * 5.2).sin()),
            6.0 + 10.0 * (0.5 + 0.5 * (t * 6.8 + 1.4).sin()),
            6.0 + 8.5 * (0.5 + 0.5 * (t * 4.5 + 2.8).sin()),
        ]
    } else {
        [9.0, 15.0, 11.0]
    };
    for (i, &bh) in heights.iter().enumerate() {
        dl.push(DrawCmd::Rect {
            x: x + i as f32 * 5.0,
            y: bottom_y - bh,
            w: 3.0,
            h: bh,
            radius: 1.5,
            color,
        });
    }
}

fn push_equalizer_bars(dl: &mut DrawList, x: f32, bottom_y: f32, color: Rgba) {
    push_equalizer_bars_at(dl, x, bottom_y, color, 0.0, false);
}

/// Floating circular `#1ED760` Play FAB with soft drop shadow.
fn push_play_fab(dl: &mut DrawList, cx: f32, cy: f32, dia: f32, focused: bool) {
    let x = cx - dia * 0.5;
    let y = cy - dia * 0.5;
    let r = dia * 0.5;
    push_soft_shadow(dl, x, y, dia, dia, r, 8.0, 145);
    dl.push(DrawCmd::Rect {
        x,
        y,
        w: dia,
        h: dia,
        radius: r,
        color: if focused {
            SPOTIFY_GREEN_BRIGHT
        } else {
            SPOTIFY_GREEN
        },
    });
    if focused {
        push_focus_halo(dl, x, y, dia, dia, r);
    }
    let ic = (dia * 0.44).clamp(13.0, 24.0);
    dl.push(DrawCmd::Icon {
        x: cx - ic * 0.44,
        y: cy - ic * 0.5,
        size: ic,
        color: ON_GREEN,
        icon_idx: IconId::Play as usize,
    });
}

/// Curated rounded editorial cover art (100% SDF rounded corners, varied abstract art per seed,
/// subtle 1px glass rim, and seamless `DrawCmd::Image` overlay when CDN cover loads).
#[allow(clippy::too_many_arguments)]
fn push_cover_art(
    dl: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    accent: [u8; 3],
    seed_key: &str,
    image_url: Option<&str>,
    with_shadow: bool,
) {
    if with_shadow {
        let spread = (w * 0.065).clamp(6.0, 18.0);
        push_soft_shadow(dl, x, y, w, h, radius, spread, 155);
    }

    // Rich deep duotone rounded base (NEVER overwritten by sharp GradientRect!)
    let deep = [
        (accent[0] as u16 * 3 / 5 + 14).min(195) as u8,
        (accent[1] as u16 * 3 / 5 + 14).min(195) as u8,
        (accent[2] as u16 * 3 / 5 + 18).min(195) as u8,
        255,
    ];
    let bright = [
        (accent[0] as u16 + 38).min(245) as u8,
        (accent[1] as u16 + 34).min(245) as u8,
        (accent[2] as u16 + 42).min(245) as u8,
        255,
    ];
    let shadow_tone = [
        (accent[0] as u16 / 4 + 8) as u8,
        (accent[1] as u16 / 4 + 8) as u8,
        (accent[2] as u16 / 4 + 12) as u8,
        255,
    ];

    dl.push(DrawCmd::Rect {
        x,
        y,
        w,
        h,
        radius,
        color: deep,
    });

    // Varied editorial abstract art motifs (strictly inset inside rounded silhouette)
    let h_seed = artwork_texture_id(seed_key);
    let variant = (h_seed % 4) as usize;
    let inset = (radius * 0.45).max(3.0);

    match variant {
        0 => {
            // Editorial Vinyl: concentric glass disc + warm center label
            let d1 = w.min(h) * 0.68;
            let d2 = w.min(h) * 0.44;
            let d3 = w.min(h) * 0.18;
            let cx = x + w * 0.5;
            let cy = y + h * 0.5;
            dl.push(DrawCmd::Rect {
                x: cx - d1 * 0.5,
                y: cy - d1 * 0.5,
                w: d1,
                h: d1,
                radius: d1 * 0.5,
                color: with_alpha(shadow_tone, 110),
            });
            dl.push(DrawCmd::StrokeRect {
                x: cx - d2 * 0.5,
                y: cy - d2 * 0.5,
                w: d2,
                h: d2,
                radius: d2 * 0.5,
                width: 1.5,
                color: [255, 255, 255, 42],
            });
            dl.push(DrawCmd::Rect {
                x: cx - d3 * 0.5,
                y: cy - d3 * 0.5,
                w: d3,
                h: d3,
                radius: d3 * 0.5,
                color: with_alpha(bright, 210),
            });
        }
        1 => {
            // Subtle Layered Architectural Glass Rings (editorial Spotify Mix style)
            let d1 = w.min(h) * 0.60;
            let d2 = w.min(h) * 0.36;
            let cx = x + w * 0.5;
            let cy = y + h * 0.5;
            dl.push(DrawCmd::Rect {
                x: cx - d1 * 0.5,
                y: cy - d1 * 0.5,
                w: d1,
                h: d1,
                radius: d1 * 0.5,
                color: with_alpha(bright, 48),
            });
            dl.push(DrawCmd::StrokeRect {
                x: cx - d1 * 0.5,
                y: cy - d1 * 0.5,
                w: d1,
                h: d1,
                radius: d1 * 0.5,
                width: 1.5,
                color: [255, 255, 255, 36],
            });
            dl.push(DrawCmd::Rect {
                x: cx - d2 * 0.5,
                y: cy - d2 * 0.5,
                w: d2,
                h: d2,
                radius: d2 * 0.5,
                color: with_alpha(shadow_tone, 105),
            });
        }
        2 => {
            // Minimalist Horizon: glowing orb over soft twilight shelf
            let orb = w.min(h) * 0.34;
            dl.push(DrawCmd::Rect {
                x: x + (w - orb) * 0.5,
                y: y + h * 0.22,
                w: orb,
                h: orb,
                radius: orb * 0.5,
                color: with_alpha(bright, 145),
            });
            let shelf_h = h * 0.34;
            dl.push(DrawCmd::Rect {
                x: x + inset,
                y: y + h - shelf_h - inset,
                w: w - inset * 2.0,
                h: shelf_h,
                radius: (radius * 0.65).max(3.0),
                color: with_alpha(shadow_tone, 125),
            });
        }
        _ => {
            // Kinetic Soundwave Pillars (5 staggered translucent bars)
            let ratios = [0.24, 0.46, 0.62, 0.38, 0.50];
            let bar_w = (w * 0.085).clamp(3.0, 22.0);
            let gap = (w * 0.055).clamp(2.0, 14.0);
            let total_w = 5.0 * bar_w + 4.0 * gap;
            let bx0 = x + (w - total_w) * 0.5;
            for (i, &ratio) in ratios.iter().enumerate() {
                let bh = (h * ratio).clamp(8.0, h * 0.64);
                dl.push(DrawCmd::Rect {
                    x: bx0 + i as f32 * (bar_w + gap),
                    y: y + (h - bh) * 0.5,
                    w: bar_w,
                    h: bh,
                    radius: bar_w * 0.5,
                    color: [255, 255, 255, if i == 2 { 105 } else { 64 }],
                });
            }
        }
    }

    // Real cover art texture overlaid cleanly when available (skips if unloaded)
    if let Some(url) = image_url {
        let tid = artwork_texture_id(url);
        if tid != 0 {
            dl.push(DrawCmd::Image {
                x,
                y,
                w,
                h,
                radius,
                texture_id: tid,
                tint: [255, 255, 255, 255],
            });
        }
    }

    // Crisp 1px inner glass rim
    dl.push(DrawCmd::StrokeRect {
        x,
        y,
        w,
        h,
        radius,
        width: 1.0,
        color: BORDER_SUBTLE,
    });
}

/// Curated rounded Liked Songs artwork (indigo-violet editorial glow + crisp white heart).
fn push_liked_songs_art(dl: &mut DrawList, x: f32, y: f32, w: f32, h: f32, radius: f32) {
    dl.push(DrawCmd::Rect {
        x,
        y,
        w,
        h,
        radius,
        color: [72, 46, 198, 255],
    });
    let glow = w.min(h) * 0.68;
    dl.push(DrawCmd::Rect {
        x: x + w - glow * 0.85,
        y: y + h - glow * 0.85,
        w: glow * 0.78,
        h: glow * 0.78,
        radius: glow * 0.39,
        color: [148, 198, 212, 92],
    });
    let ic = (w.min(h) * 0.44).clamp(18.0, 44.0);
    dl.push(DrawCmd::Icon {
        x: x + (w - ic) * 0.5,
        y: y + (h - ic) * 0.5,
        size: ic,
        color: TEXT_PRIMARY,
        icon_idx: IconId::HeartFilled as usize,
    });
    dl.push(DrawCmd::StrokeRect {
        x,
        y,
        w,
        h,
        radius,
        width: 1.0,
        color: BORDER_SUBTLE,
    });
}

#[inline]
fn contains_ascii_ci(haystack: &str, needle_lower: &[u8]) -> bool {
    let h = haystack.as_bytes();
    if needle_lower.is_empty() {
        return true;
    }
    if h.len() < needle_lower.len() {
        return false;
    }
    h.windows(needle_lower.len())
        .any(|w| w.iter().zip(needle_lower).all(|(&a, &b)| a.to_ascii_lowercase() == b))
}

fn push_minimal_status_dot(dl: &mut DrawList, state: &UiState, right_x: f32, y: f32) {
    let label = if state.offline {
        "Offline"
    } else if state.connection_status.trim().is_empty() {
        "LG TV Ready"
    } else {
        state.connection_status.as_str()
    };
    let dot_color = if state.offline {
        ERROR_RED
    } else if contains_ascii_ci(label, b"ready")
        || contains_ascii_ci(label, b"connected")
        || contains_ascii_ci(label, b"playing")
    {
        SPOTIFY_GREEN_BRIGHT
    } else if contains_ascii_ci(label, b"remote") {
        INFO_BLUE
    } else {
        WARN_AMBER
    };

    let text_w = measure_text_width(label, 13.0, false).clamp(42.0, 180.0);
    let pill_w = text_w + 38.0;
    let pill_y = y - 6.0;
    let pill_h = 30.0;
    let x = right_x - pill_w;
    push_glass_surface(dl, x, pill_y, pill_w, pill_h, pill_h * 0.5, SURFACE_GLASS, 24);
    dl.push(DrawCmd::Rect {
        x: x + 12.0,
        y: pill_y + (pill_h - 8.0) * 0.5,
        w: 8.0,
        h: 8.0,
        radius: 4.0,
        color: dot_color,
    });
    dl.push_text(
        x + 26.0,
        text_center_y(pill_y, pill_h, 13.0),
        13.0,
        false,
        TEXT_SECONDARY,
        text_w + 6.0,
        label,
    );
}

fn push_pill_button(
    dl: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    label: &str,
    icon: Option<IconId>,
    primary: bool,
    focused: bool,
) {
    let radius = h * 0.5;
    let fill = if primary {
        if focused {
            SPOTIFY_GREEN_BRIGHT
        } else {
            SPOTIFY_GREEN
        }
    } else if focused {
        SURFACE_RAISED
    } else {
        SURFACE_TILE
    };
    let fg = if primary { ON_GREEN } else { TEXT_PRIMARY };

    if primary || focused {
        push_soft_shadow(dl, x, y, w, h, radius, 6.0, 110);
    }
    push_glass_surface(dl, x, y, w, h, radius, fill, if primary { 0 } else { 22 });
    if focused {
        push_focus_halo(dl, x, y, w, h, radius);
    }

    let font_sz = if h >= 44.0 { 15.5 } else { 14.0 };
    let text_y = text_center_y(y, h, font_sz);
    if let Some(ic) = icon {
        let ic_sz = (h * 0.44).clamp(16.0, 20.0);
        let tw = measure_text_width(label, font_sz, true).min((w - 28.0 - ic_sz).max(20.0));
        let group_w = ic_sz + 8.0 + tw;
        let start_x = x + ((w - group_w) * 0.5).max(12.0);
        dl.push(DrawCmd::Icon {
            x: start_x,
            y: y + (h - ic_sz) * 0.5,
            size: ic_sz,
            color: fg,
            icon_idx: ic as usize,
        });
        dl.push_text(
            start_x + ic_sz + 8.0,
            text_y,
            font_sz,
            true,
            fg,
            (w - 28.0 - ic_sz).max(20.0),
            label,
        );
    } else {
        dl.push_text(
            text_center_x(x + 8.0, w - 16.0, label, font_sz, true),
            text_y,
            font_sz,
            true,
            fg,
            (w - 16.0).max(20.0),
            label,
        );
    }
}

#[inline]
fn write_ms_into(ms: u32, buf: &mut String) {
    let total_secs = ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    let _ = write!(buf, "{}:{:02}", mins, secs);
}

#[inline]
fn write_artists_into(tr: &Track, buf: &mut String) {
    for (i, artist) in tr.artists.iter().enumerate() {
        if i > 0 {
            buf.push_str(", ");
        }
        buf.push_str(&artist.name);
    }
}

fn encode_qr_modules(payload: &str) -> Option<(usize, Vec<bool>)> {
    let qr = QrCode::encode(payload).ok()?;
    let mut modules = Vec::with_capacity(qr.size * qr.size);
    for y in 0..qr.size {
        for x in 0..qr.size {
            modules.push(qr.get(x, y));
        }
    }
    Some((qr.size, modules))
}

fn accent_from_str(s: &str) -> [u8; 3] {
    let h = artwork_texture_id(s);
    let palette: [[u8; 3]; 8] = [
        [184, 74, 62],
        [56, 122, 188],
        [38, 156, 102],
        [146, 76, 184],
        [188, 132, 52],
        [46, 146, 158],
        [176, 72, 114],
        [88, 110, 192],
    ];
    palette[(h as usize) % palette.len()]
}

fn content_bottom_limit(state: &UiState) -> f32 {
    state.content_bottom_limit()
}

// ============================================================================
// Flagship Spotifast Vertical Track Table
// ============================================================================

fn render_track_table_header(dl: &mut DrawList, lang: Lang, x: f32, y: f32, w: f32) {
    let s = strings(lang);
    let (h_title, h_album, h_time) = match lang {
        Lang::Ru => ("НАЗВАНИЕ", "АЛЬБОМ", "ВРЕМЯ"),
        Lang::En => ("TITLE", "ALBUM", "TIME"),
    };
    dl.push_text(x + 20.0, y, 12.0, true, TEXT_MUTED, 30.0, "#");
    dl.push_text(x + 58.0, y, 12.0, true, TEXT_MUTED, 200.0, h_title);
    dl.push_text(x + 566.0, y, 12.0, true, TEXT_MUTED, 240.0, h_album);
    dl.push_text(x + w - 310.0, y + 0.5, 11.5, false, TEXT_MUTED, 240.0, s.menu_hold_hint);
    dl.push_text(x + w - 58.0, y, 12.0, true, TEXT_MUTED, 52.0, h_time);
    dl.push(DrawCmd::Rect {
        x,
        y: y + 22.0,
        w,
        h: 1.0,
        radius: 0.0,
        color: BORDER_FAINT,
    });
}

#[allow(clippy::too_many_arguments)]
fn render_spotifast_track_row(
    dl: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    number: usize,
    tr: &Track,
    focused: bool,
    is_current: bool,
) {
    if focused {
        push_glass_surface(dl, x, y, w, h, 8.0, [255, 255, 255, 26], 42);
        dl.push(DrawCmd::Rect {
            x: x + 2.0,
            y: y + 10.0,
            w: 3.0,
            h: h - 20.0,
            radius: 1.5,
            color: SPOTIFY_GREEN_BRIGHT,
        });
        push_focus_halo(dl, x, y, w, h, 8.0);
    } else if is_current {
        push_glass_surface(dl, x, y, w, h, 8.0, [30, 215, 96, 20], 18);
    }

    // Col 1: Index or 3-bar emerald equalizer when currently playing
    if is_current {
        push_equalizer_bars(dl, x + 16.0, y + h * 0.5 + 7.5, SPOTIFY_GREEN_BRIGHT);
    } else {
        let mut num_str = dl.take_string(8);
        let _ = write!(num_str, "{}", number);
        let tx = text_center_x(x + 12.0, 32.0, &num_str, 14.0, false);
        dl.push_text_buf(
            tx,
            text_center_y(y, h, 14.0),
            14.0,
            false,
            if focused { TEXT_PRIMARY } else { TEXT_MUTED },
            32.0,
            num_str,
        );
    }

    // Col 2: Crisp 42x42 rounded (6px) album cover thumbnail
    push_cover_art(
        dl,
        x + 58.0,
        y + (h - 42.0) * 0.5,
        42.0,
        42.0,
        6.0,
        accent_from_str(&tr.album.name),
        &tr.album.name,
        tr.album.best_image_url(),
        false,
    );

    // Col 3: Title (16px) + Artist (13px)
    dl.push_text(
        x + 112.0,
        y + 8.0,
        16.0,
        true,
        if is_current {
            SPOTIFY_GREEN_BRIGHT
        } else {
            TEXT_PRIMARY
        },
        436.0,
        &tr.name,
    );
    let mut art_buf = dl.take_string(32);
    write_artists_into(tr, &mut art_buf);
    dl.push_text_buf(x + 112.0, y + 30.0, 13.0, false, TEXT_SECONDARY, 436.0, art_buf);

    // Col 4: Album name
    dl.push_text(
        x + 566.0,
        text_center_y(y, h, 14.0),
        14.0,
        false,
        [0x9A, 0x9A, 0xA4, 255],
        (w - 644.0).max(160.0),
        &tr.album.name,
    );

    // Col 5: Right-aligned duration
    let mut dur = dl.take_string(8);
    write_ms_into(tr.duration_ms, &mut dur);
    let dur_w = measure_text_width(&dur, 14.0, false);
    dl.push_text_buf(
        x + w - 18.0 - dur_w,
        text_center_y(y, h, 14.0),
        14.0,
        false,
        TEXT_SECONDARY,
        60.0,
        dur,
    );
}

// ============================================================================
// Obsidian Left Icon Rail & Frosted Top-Right Now-Playing Glass Capsule
// ============================================================================

fn render_left_rail(state: &UiState, s: &Strings, dl: &mut DrawList) {
    let expanded = state.is_rail_expanded();
    let rail_w = if expanded {
        state.rail_width.max(RAIL_EXPANDED_W)
    } else {
        state.rail_width.clamp(RAIL_COLLAPSED_W, RAIL_EXPANDED_W)
    };
    let show_labels = rail_w > 130.0;

    if expanded {
        dl.push(DrawCmd::Rect {
            x: rail_w,
            y: 0.0,
            w: 140.0,
            h: LOGICAL_HEIGHT,
            radius: 0.0,
            color: [0, 0, 0, 128],
        });
    }

    dl.push(DrawCmd::Rect {
        x: 0.0,
        y: 0.0,
        w: rail_w,
        h: LOGICAL_HEIGHT,
        radius: 0.0,
        color: BG_RAIL,
    });
    dl.push(DrawCmd::Rect {
        x: rail_w - 1.0,
        y: 0.0,
        w: 1.0,
        h: LOGICAL_HEIGHT,
        radius: 0.0,
        color: BORDER_FAINT,
    });

    // Top circular user avatar with subtle emerald online status ring
    if !state.user.display_name.is_empty() {
        let ch = state
            .user
            .display_name
            .chars()
            .next()
            .unwrap_or('S')
            .to_ascii_uppercase();
        let mut initial = dl.take_string(4);
        initial.push(ch);
        dl.push(DrawCmd::Rect {
            x: 19.0,
            y: 23.0,
            w: 38.0,
            h: 38.0,
            radius: 19.0,
            color: SURFACE_FOCUSED,
        });
        dl.push(DrawCmd::StrokeRect {
            x: 19.0,
            y: 23.0,
            w: 38.0,
            h: 38.0,
            radius: 19.0,
            width: 1.5,
            color: with_alpha(SPOTIFY_GREEN_BRIGHT, 160),
        });
        let init_x = text_center_x(19.0, 38.0, &initial, 16.0, true);
        dl.push_text_buf(
            init_x,
            text_center_y(23.0, 38.0, 16.0),
            16.0,
            true,
            TEXT_PRIMARY,
            24.0,
            initial,
        );
        if show_labels {
            dl.push_text(
                68.0,
                text_center_y(23.0, 38.0, 16.0),
                16.0,
                true,
                TEXT_PRIMARY,
                rail_w - 82.0,
                &state.user.display_name,
            );
        }
    } else {
        push_play_fab(dl, 38.0, 42.0, 36.0, false);
    }

    // 5 crisp Spotify TV destinations
    let active_idx = state.screen.rail_index();
    let items: [(IconId, &str); 5] = [
        (IconId::Home, s.nav_home),
        (IconId::Search, s.nav_search),
        (IconId::Library, s.nav_library),
        (IconId::Radio, s.nav_now_playing),
        (IconId::Devices, s.nav_devices),
    ];

    for (i, &(icon, label)) in items.iter().enumerate() {
        let y = 104.0 + i as f32 * 58.0;
        let is_active = active_idx == Some(i);
        let is_focused = state.focus == FocusZone::Rail(i);

        let item_x = 12.0;
        let item_w = rail_w - 24.0;
        let item_h = 46.0;

        if is_focused {
            push_glass_surface(dl, item_x, y, item_w, item_h, 12.0, SURFACE_FOCUSED, 36);
            push_focus_halo(dl, item_x, y, item_w, item_h, 12.0);
        } else if is_active {
            push_glass_surface(dl, item_x, y, item_w, item_h, 12.0, [255, 255, 255, 16], 18);
        }

        if is_active {
            dl.push(DrawCmd::Rect {
                x: 1.0,
                y: y + 11.0,
                w: 3.5,
                h: 24.0,
                radius: 1.75,
                color: SPOTIFY_GREEN_BRIGHT,
            });
        }

        let icon_color = if is_active || is_focused {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        };
        dl.push(DrawCmd::Icon {
            x: 26.0,
            y: y + 11.0,
            size: 24.0,
            color: icon_color,
            icon_idx: icon as usize,
        });

        if show_labels {
            dl.push_text(
                64.0,
                text_center_y(y, item_h, 15.5),
                15.5,
                is_active || is_focused,
                if is_active || is_focused {
                    TEXT_PRIMARY
                } else {
                    TEXT_SECONDARY
                },
                rail_w - 78.0,
                label,
            );
        }
    }
}

fn render_top_now_playing_pill(state: &UiState, dl: &mut DrawList) {
    let track = match state.playback.track.as_ref() {
        Some(t) => t,
        None => {
            push_minimal_status_dot(dl, state, CONTENT_RIGHT, 30.0);
            return;
        }
    };

    let x = TOP_NP_PILL_X;
    let y = TOP_NP_PILL_Y;
    let w = TOP_NP_PILL_W;
    let h = TOP_NP_PILL_H;
    let radius = h * 0.5;
    let focused = state.focus == FocusZone::TopNowPlaying;

    push_soft_shadow(dl, x, y, w, h, radius, 8.0, 125);
    push_glass_surface(
        dl,
        x,
        y,
        w,
        h,
        radius,
        if focused { SURFACE_RAISED } else { SURFACE_GLASS },
        if focused { 46 } else { 28 },
    );
    if focused {
        push_focus_halo(dl, x, y, w, h, radius);
    }

    // Left: 38x38 rounded cover art
    push_cover_art(
        dl,
        x + 8.0,
        y + 8.0,
        38.0,
        38.0,
        19.0,
        accent_from_str(&track.album.name),
        &track.album.name,
        track.album.best_image_url(),
        false,
    );

    // Center: bold Track Title (14px) + Artist (12px)
    dl.push_text(x + 56.0, y + 10.0, 14.0, true, TEXT_PRIMARY, 212.0, &track.name);
    let mut art_buf = dl.take_string(32);
    write_artists_into(track, &mut art_buf);
    dl.push_text_buf(x + 56.0, y + 29.0, 12.0, false, TEXT_SECONDARY, 212.0, art_buf);

    // Right: 3-bar emerald equalizer when playing, or subtle pause icon when paused
    if state.playback.is_playing {
        push_equalizer_bars_at(dl, x + w - 34.0, y + 34.0, SPOTIFY_GREEN_BRIGHT, state.display_progress_f32() * 0.001, state.playback.is_playing);
    } else {
        dl.push(DrawCmd::Icon {
            x: x + w - 32.0,
            y: y + 18.0,
            size: 18.0,
            color: TEXT_SECONDARY,
            icon_idx: IconId::Play as usize,
        });
    }

    // Sleek 2px green progress hairline tucked inside the bottom curve of the capsule
    let frac = if track.duration_ms > 0 {
        (state.display_progress_f32() / track.duration_ms as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let prog_x = x + 28.0;
    let prog_w = w - 56.0;
    let prog_y = y + h - 3.5;
    dl.push(DrawCmd::Rect {
        x: prog_x,
        y: prog_y,
        w: prog_w,
        h: 2.0,
        radius: 1.0,
        color: BORDER_FAINT,
    });
    if frac > 0.0 {
        dl.push(DrawCmd::Rect {
            x: prog_x,
            y: prog_y,
            w: prog_w * frac,
            h: 2.0,
            radius: 1.0,
            color: SPOTIFY_GREEN_BRIGHT,
        });
    }
}

fn render_status_banner(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    let rate_msg = match lang {
        Lang::Ru => "Ограничение Spotify API — повтор через секунду",
        Lang::En => "Spotify API rate-limited — retrying shortly",
    };
    let (msg, accent) = if state.offline {
        (s.status_offline, ERROR_RED)
    } else if state.rate_limit_until_ms > 0 {
        (rate_msg, WARN_AMBER)
    } else if let Some(ref text) = state.status_message {
        if text.trim().is_empty() {
            return;
        }
        let mut lc = dl.take_string(text.len());
        for ch in text.chars() {
            for l in ch.to_lowercase() {
                lc.push(l);
            }
        }
        let col = if lc.contains("ошиб") || lc.contains("error") || lc.contains("failed") || lc.contains("не удалось") {
            ERROR_RED
        } else if lc.contains("истек") || lc.contains("expired") || lc.contains("предупр") {
            WARN_AMBER
        } else {
            SPOTIFY_GREEN_BRIGHT
        };
        dl.return_string(lc);
        (text.as_str(), col)
    } else {
        return;
    };

    let anim = state.toast_anim.clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - anim).powi(3);
    let text_w = measure_text_width(msg, 14.0, true);
    let w = (text_w + 56.0).clamp(210.0, 620.0);
    let h = 40.0;
    let x = (LOGICAL_WIDTH - w) * 0.5;
    let y = 18.0 - (1.0 - eased) * 18.0;

    let bg_alpha = (232.0 * eased).round().clamp(1.0, 232.0) as u8;
    let rim_alpha = (46.0 * eased).round().clamp(1.0, 46.0) as u8;
    let accent_alpha = (255.0 * eased).round().clamp(1.0, 255.0) as u8;
    let text_alpha = (255.0 * eased).round().clamp(1.0, 255.0) as u8;

    push_soft_shadow(dl, x, y, w, h, 20.0, 12.0, (145.0 * eased) as u8);
    dl.push(DrawCmd::Rect {
        x,
        y,
        w,
        h,
        radius: 20.0,
        color: [22, 24, 29, bg_alpha],
    });
    dl.push(DrawCmd::StrokeRect {
        x,
        y,
        w,
        h,
        radius: 20.0,
        width: 1.0,
        color: [255, 255, 255, rim_alpha],
    });
    // Subtle glowing status dot on the left
    dl.push(DrawCmd::Rect {
        x: x + 15.0,
        y: y + h * 0.5 - 6.0,
        w: 12.0,
        h: 12.0,
        radius: 6.0,
        color: with_alpha(accent, (72.0 * eased) as u8),
    });
    dl.push(DrawCmd::Rect {
        x: x + 18.0,
        y: y + h * 0.5 - 3.0,
        w: 6.0,
        h: 6.0,
        radius: 3.0,
        color: with_alpha(accent, accent_alpha),
    });
    dl.push_text(
        x + 34.0,
        text_center_y(y, h, 14.0),
        14.0,
        true,
        with_alpha(TEXT_PRIMARY, text_alpha),
        w - 50.0,
        msg,
    );
}

// ============================================================================
// 1. HOME SCREEN — FLAGSHIP SPOTIFY TV
// ============================================================================

#[derive(Clone, Copy)]
enum HomeCardSub<'a> {
    Static(&'a str),
    PlaylistSongs(u32),
    AlbumYear(&'a str),
}

#[derive(Clone, Copy)]
struct HomeCardView<'a> {
    uri: &'a str,
    title: &'a str,
    sub: HomeCardSub<'a>,
    kind: ContentKind,
    image_url: &'a str,
    accent_rgb: [u8; 3],
}

fn render_home(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    let greeting = match lang {
        Lang::Ru => "Добрый вечер",
        Lang::En => "Good evening",
    };
    dl.push_text(CONTENT_LEFT, 26.0, 34.0, true, TEXT_PRIMARY, 600.0, greeting);

    let scroll = state.scroll_y;
    let limit_y = content_bottom_limit(state);

    // Zero-alloc stack-resolved 2×4 Quick-Access Shortcut Grid (matches state.resolved_home_shortcuts)
    let shortcut_palette: [[u8; 3]; 8] = [
        [90, 56, 186],
        [186, 82, 62],
        [42, 148, 98],
        [62, 118, 188],
        [176, 128, 48],
        [146, 72, 168],
        [52, 148, 164],
        [168, 76, 108],
    ];
    let mut shortcuts: [Option<HomeCardView<'_>>; 8] = [None; 8];
    let mut sc_len = 0usize;
    for card in state.home.shortcuts.iter().take(8) {
        let title = if card.uri == "spotify:collection:tracks"
            || card.kind == ContentKind::LikedSongs
            || card.title == "Liked Songs"
        {
            s.library_liked_songs
        } else {
            card.title.as_str()
        };
        shortcuts[sc_len] = Some(HomeCardView {
            uri: card.uri.as_str(),
            title,
            sub: HomeCardSub::Static(card.subtitle.as_str()),
            kind: card.kind,
            image_url: card.image_url.as_str(),
            accent_rgb: card.accent_rgb,
        });
        sc_len += 1;
    }
    if sc_len < 8 && !state.liked_tracks.is_empty() {
        let has_liked = shortcuts[..sc_len]
            .iter()
            .flatten()
            .any(|c| c.kind == ContentKind::LikedSongs);
        if !has_liked {
            let mut i = sc_len;
            while i > 0 {
                shortcuts[i] = shortcuts[i - 1];
                i -= 1;
            }
            shortcuts[0] = Some(HomeCardView {
                uri: "spotify:collection:tracks",
                title: s.library_liked_songs,
                sub: HomeCardSub::Static(""),
                kind: ContentKind::LikedSongs,
                image_url: "",
                accent_rgb: shortcut_palette[0],
            });
            sc_len += 1;
        }
    }
    for (i, pl) in state.playlists.iter().enumerate() {
        if sc_len >= 8 {
            break;
        }
        if !shortcuts[..sc_len].iter().flatten().any(|c| c.uri == pl.uri) {
            shortcuts[sc_len] = Some(HomeCardView {
                uri: pl.uri.as_str(),
                title: pl.name.as_str(),
                sub: HomeCardSub::Static(""),
                kind: ContentKind::Playlist,
                image_url: pl.best_image_url().unwrap_or(""),
                accent_rgb: shortcut_palette[(i + 1) % shortcut_palette.len()],
            });
            sc_len += 1;
        }
    }
    for (i, al) in state.albums.iter().enumerate() {
        if sc_len >= 8 {
            break;
        }
        if !shortcuts[..sc_len].iter().flatten().any(|c| c.uri == al.uri) {
            shortcuts[sc_len] = Some(HomeCardView {
                uri: al.uri.as_str(),
                title: al.name.as_str(),
                sub: HomeCardSub::Static(""),
                kind: ContentKind::Album,
                image_url: al.best_image_url().unwrap_or(""),
                accent_rgb: shortcut_palette[(i + 4) % shortcut_palette.len()],
            });
            sc_len += 1;
        }
    }

    let tile_w = 275.0;
    let tile_h = 60.0;
    let gap_x = 14.0; // 4 * 275 + 3 * 14 = 1142px == CONTENT_W
    let gap_y = 14.0;
    let grid_top = 84.0 - scroll;
    dl.push_clip(CONTENT_LEFT - 12.0, 74.0, CONTENT_W + 24.0, limit_y - 74.0);

    for idx in 0..sc_len {
        let card = match shortcuts[idx] {
            Some(c) => c,
            None => continue,
        };
        let col = idx % 4;
        let row = idx / 4;
        let tx = CONTENT_LEFT + col as f32 * (tile_w + gap_x);
        let focused = state.focus == FocusZone::HomeShortcut(idx);
        let f_ease = 1.0 - (1.0 - state.focus_anim).powi(2);
        let ty = grid_top + row as f32 * (tile_h + gap_y) - if focused { 2.5 * f_ease } else { 0.0 };
        if ty + tile_h < 64.0 || ty > limit_y {
            continue;
        }

        push_soft_shadow(
            dl,
            tx,
            ty,
            tile_w,
            tile_h,
            8.0,
            if focused { 10.0 } else { 6.0 },
            if focused { 150 } else { 90 },
        );
        push_glass_surface(
            dl,
            tx,
            ty,
            tile_w,
            tile_h,
            8.0,
            if focused {
                SURFACE_FOCUSED
            } else {
                SURFACE_TILE
            },
            if focused { 38 } else { 18 },
        );

        // Flush-left 60x60 rounded-left cover art
        if card.kind == ContentKind::LikedSongs {
            push_liked_songs_art(dl, tx, ty, tile_h, tile_h, 8.0);
        } else {
            push_cover_art(
                dl,
                tx,
                ty,
                tile_h,
                tile_h,
                8.0,
                card.accent_rgb,
                card.title,
                if card.image_url.is_empty() {
                    None
                } else {
                    Some(card.image_url)
                },
                false,
            );
        }

        let text_max_w = if focused { tile_w - 114.0 } else { tile_w - 78.0 };
        dl.push_text(
            tx + 72.0,
            text_center_y(ty, tile_h, 15.0),
            15.0,
            true,
            TEXT_PRIMARY,
            text_max_w,
            card.title,
        );

        if focused {
            push_focus_halo(dl, tx, ty, tile_w, tile_h, 8.0);
            push_play_fab(dl, tx + tile_w - 26.0, ty + tile_h * 0.5, 32.0, false);
        }
    }

    // Zero-alloc stack-resolved 5-Column Horizontal Shelves (matches state.resolved_home_shelves)
    let shelf_palette: [[u8; 3]; 5] = [
        [188, 88, 68],
        [68, 136, 202],
        [52, 168, 112],
        [156, 86, 184],
        [192, 142, 62],
    ];
    let mut shelves: [Option<(&str, [Option<HomeCardView<'_>>; 5], usize)>; 3] = [None; 3];
    let mut sh_len = 0usize;

    // Shelf 0: Recently Played
    {
        let mut s0_title = s.home_recently_played;
        let mut s0_items: [Option<HomeCardView<'_>>; 5] = [None; 5];
        let mut n = 0usize;
        if let Some(first) = state.home.shelves.first() {
            if !first.title.is_empty() {
                s0_title = first.title.as_str();
            }
            for card in first.items.iter().take(5) {
                s0_items[n] = Some(HomeCardView {
                    uri: card.uri.as_str(),
                    title: card.title.as_str(),
                    sub: HomeCardSub::Static(card.subtitle.as_str()),
                    kind: card.kind,
                    image_url: card.image_url.as_str(),
                    accent_rgb: card.accent_rgb,
                });
                n += 1;
            }
        }
        if n == 0 {
            for card in state.home.shortcuts.iter().take(5) {
                s0_items[n] = Some(HomeCardView {
                    uri: card.uri.as_str(),
                    title: card.title.as_str(),
                    sub: HomeCardSub::Static(card.subtitle.as_str()),
                    kind: card.kind,
                    image_url: card.image_url.as_str(),
                    accent_rgb: card.accent_rgb,
                });
                n += 1;
            }
        }
        if n > 0 {
            shelves[sh_len] = Some((s0_title, s0_items, n));
            sh_len += 1;
        }
    }

    // Shelf 1: Your Playlists
    {
        let mut s1_items: [Option<HomeCardView<'_>>; 5] = [None; 5];
        let mut n = 0usize;
        for (i, pl) in state.playlists.iter().take(5).enumerate() {
            s1_items[n] = Some(HomeCardView {
                uri: pl.uri.as_str(),
                title: pl.name.as_str(),
                sub: HomeCardSub::PlaylistSongs(pl.total_tracks),
                kind: ContentKind::Playlist,
                image_url: pl.best_image_url().unwrap_or(""),
                accent_rgb: shelf_palette[i % shelf_palette.len()],
            });
            n += 1;
        }
        if n == 0 && state.home.shelves.len() > 1 {
            for card in state.home.shelves[1].items.iter().take(5) {
                s1_items[n] = Some(HomeCardView {
                    uri: card.uri.as_str(),
                    title: card.title.as_str(),
                    sub: HomeCardSub::Static(card.subtitle.as_str()),
                    kind: card.kind,
                    image_url: card.image_url.as_str(),
                    accent_rgb: card.accent_rgb,
                });
                n += 1;
            }
        }
        if n > 0 {
            shelves[sh_len] = Some((s.library_playlists, s1_items, n));
            sh_len += 1;
        }
    }

    // Shelf 2: Saved Albums
    {
        let mut s2_items: [Option<HomeCardView<'_>>; 5] = [None; 5];
        let mut n = 0usize;
        for (i, al) in state.albums.iter().take(5).enumerate() {
            s2_items[n] = Some(HomeCardView {
                uri: al.uri.as_str(),
                title: al.name.as_str(),
                sub: HomeCardSub::AlbumYear(al.year().unwrap_or("")),
                kind: ContentKind::Album,
                image_url: al.best_image_url().unwrap_or(""),
                accent_rgb: shelf_palette[(i + 2) % shelf_palette.len()],
            });
            n += 1;
        }
        if n == 0 && state.home.shelves.len() > 2 {
            for card in state.home.shelves[2].items.iter().take(5) {
                s2_items[n] = Some(HomeCardView {
                    uri: card.uri.as_str(),
                    title: card.title.as_str(),
                    sub: HomeCardSub::Static(card.subtitle.as_str()),
                    kind: card.kind,
                    image_url: card.image_url.as_str(),
                    accent_rgb: card.accent_rgb,
                });
                n += 1;
            }
        }
        if n > 0 {
            shelves[sh_len] = Some((s.library_albums, s2_items, n));
            sh_len += 1;
        }
    }

    let art_sz = 204.0;
    let shelf_gap = 30.5; // 5 * 204 + 4 * 30.5 = 1142px == CONTENT_W

    for s_idx in 0..sh_len {
        let (shelf_title, cards, card_count) = match shelves[s_idx] {
            Some(v) => v,
            None => continue,
        };
        let shelf_y = 242.0 + s_idx as f32 * 306.0 - scroll;
        if shelf_y + 290.0 < 64.0 || shelf_y > limit_y {
            continue;
        }

        if shelf_y >= 64.0 && shelf_y + 24.0 < limit_y {
            dl.push_text(CONTENT_LEFT, shelf_y, 22.0, true, TEXT_PRIMARY, CONTENT_W, shelf_title);
        }

        let row_y = shelf_y + 36.0;
        if row_y + art_sz < 64.0 || row_y > limit_y {
            continue;
        }

        for c_idx in 0..card_count {
            let card = match cards[c_idx] {
                Some(c) => c,
                None => continue,
            };
            let focused = state.focus == FocusZone::HomeShelf(s_idx, c_idx);
            let f_ease = 1.0 - (1.0 - state.focus_anim).powi(2);
            let lift = if focused { 4.5 * f_ease } else { 0.0 };
            let extra = if focused { 4.5 * f_ease } else { 0.0 };
            let sz = art_sz + extra;
            let cx = CONTENT_LEFT + c_idx as f32 * (art_sz + shelf_gap) - extra * 0.5;
            let cy = row_y - lift;

            push_cover_art(
                dl,
                cx,
                cy,
                sz,
                sz,
                10.0,
                card.accent_rgb,
                card.title,
                if card.image_url.is_empty() {
                    None
                } else {
                    Some(card.image_url)
                },
                true,
            );

            if focused {
                push_focus_halo(dl, cx, cy, sz, sz, 10.0);
                // Floating Spotify green Play FAB in bottom-right corner of focused cover
                push_play_fab(dl, cx + sz - 28.0, cy + sz - 28.0, 42.0, false);
            }

            if row_y + art_sz + 26.0 < limit_y {
                dl.push_text(
                    CONTENT_LEFT + c_idx as f32 * (art_sz + shelf_gap),
                    row_y + art_sz + 11.0,
                    16.0,
                    true,
                    TEXT_PRIMARY,
                    art_sz,
                    card.title,
                );
            }
            if row_y + art_sz + 46.0 < limit_y {
                let sx = CONTENT_LEFT + c_idx as f32 * (art_sz + shelf_gap);
                let sy = row_y + art_sz + 32.0;
                match card.sub {
                    HomeCardSub::Static(s) => {
                        dl.push_text(sx, sy, 13.0, false, TEXT_SECONDARY, art_sz, s);
                    }
                    HomeCardSub::PlaylistSongs(total) => {
                        dl.push_text_fmt(
                            sx,
                            sy,
                            13.0,
                            false,
                            TEXT_SECONDARY,
                            art_sz,
                            format_args!("{} · {} {}", match lang { Lang::Ru => "Плейлист", Lang::En => "Playlist" }, total, s.detail_tracks_count),
                        );
                    }
                    HomeCardSub::AlbumYear(yr) => {
                        dl.push_text_fmt(
                            sx,
                            sy,
                            13.0,
                            false,
                            TEXT_SECONDARY,
                            art_sz,
                            format_args!("{} · {}", match lang { Lang::Ru => "Альбом", Lang::En => "Album" }, yr),
                        );
                    }
                }
            }
        }
    }
    dl.pop_clip();
}

// ============================================================================
// 2. COLLECTION DETAIL SCREEN — FLAGSHIP SPOTIFAST ON TV
// ============================================================================

fn render_collection_detail(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    let col = &state.collection_detail;
    let title = if col.uri == "spotify:collection:tracks" || col.title == "Liked Songs" {
        s.library_liked_songs
    } else if col.title.is_empty() {
        match lang { Lang::Ru => "Плейлист", Lang::En => "Playlist" }
    } else {
        col.title.as_str()
    };

    // Atmospheric Hero Header (144x144 rounded cover with 3-layer cinema shadow)
    let top_y = 26.0;
    push_cover_art(
        dl,
        CONTENT_LEFT,
        top_y,
        144.0,
        144.0,
        10.0,
        accent_from_str(title),
        title,
        if col.image_url.is_empty() {
            None
        } else {
            Some(col.image_url.as_str())
        },
        true,
    );

    let tx = CONTENT_LEFT + 170.0;
    let kind_label = match (col.kind, lang) {
        (ContentKind::Album, Lang::Ru) => "АЛЬБОМ",
        (ContentKind::Album, Lang::En) => "ALBUM",
        (ContentKind::Artist, Lang::Ru) => "ИСПОЛНИТЕЛЬ",
        (ContentKind::Artist, Lang::En) => "ARTIST",
        (ContentKind::LikedSongs, Lang::Ru) => "ЛЮБИМЫЕ ТРЕКИ",
        (ContentKind::LikedSongs, Lang::En) => "LIKED SONGS",
        (_, Lang::Ru) => "ПЛЕЙЛИСТ",
        (_, Lang::En) => "PLAYLIST",
    };
    dl.push_text(tx, top_y + 4.0, 12.0, true, SPOTIFY_GREEN_BRIGHT, 240.0, kind_label);
    dl.push_text(tx, top_y + 24.0, 34.0, true, TEXT_PRIMARY, 640.0, title);
    let display_total = state.collection_total.max(col.tracks.len());
    let sub_has_count = !col.subtitle.is_empty()
        && (contains_ascii_ci(&col.subtitle, b"track")
            || contains_ascii_ci(&col.subtitle, b"song")
            || col.subtitle.contains("трек")
            || col.subtitle.contains("Трек")
            || col.subtitle.contains("ТРЕК")
            || (!s.detail_tracks_count.is_empty() && col.subtitle.contains(s.detail_tracks_count)));
    if col.subtitle.is_empty() {
        dl.push_text_fmt(
            tx,
            top_y + 66.0,
            14.0,
            false,
            TEXT_SECONDARY,
            600.0,
            format_args!("{} {}", display_total, s.detail_tracks_count),
        );
    } else if sub_has_count {
        dl.push_text(tx, top_y + 66.0, 14.0, false, TEXT_SECONDARY, 600.0, &col.subtitle);
    } else {
        dl.push_text_fmt(
            tx,
            top_y + 66.0,
            14.0,
            false,
            TEXT_SECONDARY,
            600.0,
            format_args!("{} · {} {}", col.subtitle, display_total, s.detail_tracks_count),
        );
    }

    // Glowing #1ED760 circular Play FAB (48px) + frosted Shuffle circular button (42px)
    let play_cy = top_y + 120.0;
    push_play_fab(
        dl,
        tx + 24.0,
        play_cy,
        48.0,
        state.focus == FocusZone::CollectionAction(0),
    );

    let shuf_x = tx + 62.0;
    let shuf_y = play_cy - 21.0;
    let shuf_focused = state.focus == FocusZone::CollectionAction(1);
    push_soft_shadow(dl, shuf_x, shuf_y, 42.0, 42.0, 21.0, 5.0, 90);
    push_glass_surface(
        dl,
        shuf_x,
        shuf_y,
        42.0,
        42.0,
        21.0,
        if shuf_focused {
            SURFACE_FOCUSED
        } else {
            SURFACE_GLASS
        },
        if shuf_focused { 42 } else { 26 },
    );
    dl.push(DrawCmd::Icon {
        x: shuf_x + 11.0,
        y: shuf_y + 11.0,
        size: 20.0,
        color: if shuf_focused {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        },
        icon_idx: IconId::Shuffle as usize,
    });
    if shuf_focused {
        push_focus_halo(dl, shuf_x, shuf_y, 42.0, 42.0, 21.0);
    }

    // Spotifast Full-Width Vertical Track Table directly below header
    let header_y = 196.0;
    render_track_table_header(dl, lang, CONTENT_LEFT, header_y, CONTENT_W);

    let list_top = COLLECTION_LIST_TOP;
    let limit_y = content_bottom_limit(state);

    if col.loading && col.tracks.is_empty() {
        dl.push_text(CONTENT_LEFT + 18.0, list_top + 20.0, 16.0, false, TEXT_SECONDARY, 400.0, match lang { Lang::Ru => "Загрузка...", Lang::En => "Loading..." });
        return;
    }
    if col.tracks.is_empty() {
        dl.push_text(CONTENT_LEFT + 18.0, list_top + 20.0, 16.0, false, TEXT_MUTED, 400.0, s.collection_empty);
        return;
    }

    let playing_uri = state.playback.track.as_ref().map(|t| t.uri.as_str());
    let row_h = TRACK_ROW_H;
    let start_idx = ((state.scroll_y - row_h) / TRACK_ROW_STRIDE).floor().max(0.0) as usize;
    dl.push_clip(CONTENT_LEFT - 8.0, list_top, CONTENT_W + 16.0, limit_y - list_top);
    for (offset, tr) in col.tracks.iter().skip(start_idx).enumerate() {
        let idx = start_idx + offset;
        let ry = list_top + idx as f32 * TRACK_ROW_STRIDE - state.scroll_y;
        if ry + row_h <= list_top {
            continue;
        }
        if ry >= limit_y {
            break;
        }
        let focused = state.focus == FocusZone::CollectionTrack(idx);
        let is_current = playing_uri == Some(tr.uri.as_str());
        render_spotifast_track_row(
            dl,
            CONTENT_LEFT,
            ry,
            CONTENT_W,
            row_h,
            idx + 1,
            tr,
            focused,
            is_current,
        );
    }
    dl.pop_clip();
}

// ============================================================================
// 3. FULL-SCREEN NOW PLAYING — CINEMA FLAGSHIP
// ============================================================================

fn render_now_playing(state: &UiState, s: &Strings, dl: &mut DrawList) {
    let tr_opt = state.playback.track.as_ref();
    let title: &str = tr_opt.map(|t| t.name.as_str()).unwrap_or(s.player_nothing_playing);
    let album_name: &str = tr_opt.map(|t| t.album.name.as_str()).unwrap_or("");
    let img_url: Option<&str> = tr_opt.and_then(|t| t.album.best_image_url());
    let duration_ms: u32 = tr_opt.map(|t| t.duration_ms).unwrap_or(0);

    // Top bar: localized PLAYING FROM <CONTEXT> left + sleek rounded Next Track card right
    let mut top_shows_album = false;
    {
        let mut pf = dl.take_string(64);
        if let Some(ref ctx) = state.playback.context {
            if !ctx.title.is_empty() {
                if !album_name.is_empty() && ctx.title.eq_ignore_ascii_case(album_name) {
                    top_shows_album = true;
                }
                pf.push_str(s.player_playing_from);
                pf.push(' ');
                for ch in ctx.title.chars() {
                    for uc in ch.to_uppercase() {
                        pf.push(uc);
                    }
                }
            }
        }
        if pf.is_empty() {
            if !album_name.is_empty() {
                top_shows_album = true;
                pf.push_str(s.player_playing_from);
                pf.push(' ');
                for ch in album_name.chars() {
                    for uc in ch.to_uppercase() {
                        pf.push(uc);
                    }
                }
            } else {
                for ch in s.nav_now_playing.chars() {
                    for uc in ch.to_uppercase() {
                        pf.push(uc);
                    }
                }
            }
        }
        dl.push_text_buf(96.0, 34.0, 13.5, true, TEXT_SECONDARY, 680.0, pf);
    }
    // Top-right Next Track rounded card (replaces device pill & old inline UP NEXT)
    if let Some(next_tr) = state.queue_up_next.first() {
        let nx = 804.0;
        let ny = 18.0;
        let nw = 380.0;
        let nh = 72.0;
        push_soft_shadow(dl, nx, ny, nw, nh, 14.0, 10.0, 135);
        push_glass_surface(dl, nx, ny, nw, nh, 14.0, [20, 22, 26, 214], 34);
        push_cover_art(
            dl,
            nx + 9.0,
            ny + 9.0,
            54.0,
            54.0,
            8.0,
            accent_from_str(&next_tr.album.name),
            &next_tr.album.name,
            next_tr.album.best_image_url(),
            false,
        );
        dl.push_text(
            nx + 74.0,
            ny + 9.0,
            11.0,
            true,
            SPOTIFY_GREEN_BRIGHT,
            nw - 88.0,
            s.player_up_next_badge,
        );
        dl.push_text(
            nx + 74.0,
            ny + 26.0,
            14.5,
            true,
            TEXT_PRIMARY,
            nw - 88.0,
            &next_tr.name,
        );
        let mut up_art = dl.take_string(32);
        write_artists_into(next_tr, &mut up_art);
        dl.push_text_buf(
            nx + 74.0,
            ny + 46.0,
            12.5,
            false,
            TEXT_SECONDARY,
            nw - 88.0,
            up_art,
        );
    }

    // Left: massive 348x348 rounded (14px) cover art with 3-layer cinema drop shadow
    let art_x = 96.0;
    let art_y = 94.0;
    let art_sz = 348.0;
    push_cover_art(
        dl,
        art_x,
        art_y,
        art_sz,
        art_sz,
        14.0,
        accent_from_str(album_name),
        album_name,
        img_url,
        true,
    );

    // Right: crisp metadata hierarchy + audio quality badge + Up Next preview
    let info_x = 492.0;
    let info_w = 692.0;
    if !album_name.is_empty() && !top_shows_album {
        dl.push_text_upper(info_x, 140.0, 13.0, true, SPOTIFY_GREEN_BRIGHT, info_w, album_name);
    }
    dl.push_text(info_x, 166.0, 40.0, true, TEXT_PRIMARY, info_w, title);
    if let Some(tr) = tr_opt {
        let mut art_buf = dl.take_string(32);
        write_artists_into(tr, &mut art_buf);
        dl.push_text_buf(info_x, 222.0, 23.0, false, [0xD4, 0xD4, 0xDC, 255], info_w, art_buf);
    } else {
        dl.push_text(
            info_x,
            222.0,
            23.0,
            false,
            [0xD4, 0xD4, 0xDC, 255],
            info_w,
            s.player_choose_to_play,
        );
    }

    // Full-width sleek 5px interactive timeline / scrub bar
    let bar_x = 96.0;
    let bar_w = 1088.0;
    let bar_y = 486.0;
    let scrub_focused = state.focus == FocusZone::NowPlayingScrub;
    let bar_h = if scrub_focused { 7.0 } else { 5.0 };
    dl.push(DrawCmd::Rect {
        x: bar_x,
        y: bar_y,
        w: bar_w,
        h: bar_h,
        radius: bar_h * 0.5,
        color: [255, 255, 255, 46],
    });
    let frac = if duration_ms > 0 {
        (state.display_progress_f32() / duration_ms as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let fill_w = (bar_w * frac).max(0.0);
    if fill_w > 0.0 {
        dl.push(DrawCmd::Rect {
            x: bar_x,
            y: bar_y,
            w: fill_w,
            h: bar_h,
            radius: bar_h * 0.5,
            color: if scrub_focused {
                SPOTIFY_GREEN_BRIGHT
            } else {
                TEXT_PRIMARY
            },
        });
        let knob = if scrub_focused { 18.0 } else { 14.0 };
        let kx = bar_x + fill_w - knob * 0.5;
        let ky = bar_y + (bar_h - knob) * 0.5;
        // Subtle glow halo around knob
        dl.push(DrawCmd::Rect {
            x: kx - 4.0,
            y: ky - 4.0,
            w: knob + 8.0,
            h: knob + 8.0,
            radius: (knob + 8.0) * 0.5,
            color: if scrub_focused {
                with_alpha(SPOTIFY_GREEN_BRIGHT, 90)
            } else {
                [255, 255, 255, 44]
            },
        });
        dl.push(DrawCmd::Rect {
            x: kx,
            y: ky,
            w: knob,
            h: knob,
            radius: knob * 0.5,
            color: FOCUS_WHITE,
        });
    }
    {
        let mut prog_str = dl.take_string(8);
        write_ms_into(state.display_progress_u32(), &mut prog_str);
        dl.push_text_buf(bar_x, bar_y + 16.0, 14.0, false, TEXT_SECONDARY, 80.0, prog_str);
    }
    if scrub_focused {
        let hint = s.player_scrub_hint;
        dl.push_text(
            text_center_x(bar_x, bar_w, hint, 13.0, true),
            bar_y + 16.0,
            13.0,
            true,
            SPOTIFY_GREEN_BRIGHT,
            260.0,
            hint,
        );
    }
    {
        let mut dur_str = dl.take_string(8);
        write_ms_into(duration_ms, &mut dur_str);
        let dur_w = measure_text_width(&dur_str, 14.0, false);
        dl.push_text_buf(bar_x + bar_w - dur_w, bar_y + 16.0, 14.0, false, TEXT_SECONDARY, 64.0, dur_str);
    }

    // Polished Transport Dock (y = 582)
    let cy = 582.0;

    let is_liked = state
        .playback
        .track
        .as_ref()
        .map(|t| t.liked || state.liked_tracks.iter().any(|lt| lt.id == t.id || lt.uri == t.uri))
        .unwrap_or(false);
    render_np_icon_btn(
        dl,
        122.0,
        cy,
        48.0,
        if is_liked {
            IconId::HeartFilled
        } else {
            IconId::Heart
        },
        if is_liked {
            SPOTIFY_GREEN_BRIGHT
        } else {
            TEXT_SECONDARY
        },
        state.focus == FocusZone::NowPlayingAction(0),
        if is_liked { s.player_liked } else { s.player_like },
    );

    render_np_icon_btn(
        dl,
        466.0,
        cy,
        48.0,
        IconId::Shuffle,
        if state.playback.shuffle {
            SPOTIFY_GREEN_BRIGHT
        } else {
            TEXT_SECONDARY
        },
        state.focus == FocusZone::NowPlayingTransport(0),
        s.player_shuffle,
    );
    render_np_icon_btn(
        dl,
        548.0,
        cy,
        50.0,
        IconId::Prev,
        TEXT_PRIMARY,
        state.focus == FocusZone::NowPlayingTransport(1),
        s.player_prev,
    );

    // Elevated 62px solid white Play/Pause circle with soft drop shadow & emerald focus halo
    let play_dia = 62.0;
    let play_x = 640.0 - play_dia * 0.5;
    let play_y = cy - play_dia * 0.5;
    let play_focused = state.focus == FocusZone::NowPlayingTransport(2);
    push_soft_shadow(dl, play_x, play_y, play_dia, play_dia, play_dia * 0.5, 10.0, 165);
    if play_focused {
        dl.push(DrawCmd::StrokeRect {
            x: play_x - 5.0,
            y: play_y - 5.0,
            w: play_dia + 10.0,
            h: play_dia + 10.0,
            radius: play_dia * 0.5 + 5.0,
            width: 5.0,
            color: with_alpha(SPOTIFY_GREEN_BRIGHT, 64),
        });
        dl.push(DrawCmd::StrokeRect {
            x: play_x - 3.0,
            y: play_y - 3.0,
            w: play_dia + 6.0,
            h: play_dia + 6.0,
            radius: play_dia * 0.5 + 3.0,
            width: 2.5,
            color: SPOTIFY_GREEN_BRIGHT,
        });
    }
    dl.push(DrawCmd::Rect {
        x: play_x,
        y: play_y,
        w: play_dia,
        h: play_dia,
        radius: play_dia * 0.5,
        color: FOCUS_WHITE,
    });
    dl.push(DrawCmd::Icon {
        x: if state.playback.is_playing { 640.0 - 14.0 } else { 640.0 - 12.5 },
        y: cy - 14.0,
        size: 28.0,
        color: ON_GREEN,
        icon_idx: if state.playback.is_playing {
            IconId::Pause as usize
        } else {
            IconId::Play as usize
        },
    });

    render_np_icon_btn(
        dl,
        732.0,
        cy,
        50.0,
        IconId::Next,
        TEXT_PRIMARY,
        state.focus == FocusZone::NowPlayingTransport(3),
        s.player_next,
    );
    render_np_icon_btn(
        dl,
        814.0,
        cy,
        48.0,
        if state.playback.repeat == RepeatMode::Track {
            IconId::RepeatOne
        } else {
            IconId::Repeat
        },
        if state.playback.repeat != RepeatMode::Off {
            SPOTIFY_GREEN_BRIGHT
        } else {
            TEXT_SECONDARY
        },
        state.focus == FocusZone::NowPlayingTransport(4),
        s.player_repeat,
    );

    render_np_icon_btn(
        dl,
        1022.0,
        cy,
        48.0,
        IconId::Lyrics,
        TEXT_SECONDARY,
        state.focus == FocusZone::NowPlayingAction(1),
        s.nav_lyrics,
    );
    render_np_icon_btn(
        dl,
        1090.0,
        cy,
        48.0,
        IconId::Queue,
        TEXT_SECONDARY,
        state.focus == FocusZone::NowPlayingAction(2),
        s.nav_queue,
    );
    render_np_icon_btn(
        dl,
        1158.0,
        cy,
        48.0,
        IconId::Devices,
        TEXT_SECONDARY,
        state.focus == FocusZone::NowPlayingAction(3),
        s.nav_devices,
    );

    // Refined bottom Magic Remote color hints
    let hints: [(Rgba, &str); 4] = [
        (ERROR_RED, s.player_like),
        (SPOTIFY_GREEN_BRIGHT, s.nav_queue),
        (WARN_AMBER, s.nav_lyrics),
        (INFO_BLUE, s.nav_devices),
    ];
    let hint_gap = 28.0;
    let total_hints_w: f32 = hints
        .iter()
        .map(|(_, lbl)| 14.0 + measure_text_width(lbl, 12.5, false))
        .sum::<f32>()
        + hint_gap * (hints.len().saturating_sub(1) as f32);
    let mut hx = (LOGICAL_WIDTH - total_hints_w) * 0.5;
    let hy_row = 674.0;
    let hy_h = 20.0;
    for &(dot_col, label) in &hints {
        let lw = measure_text_width(label, 12.5, false);
        dl.push(DrawCmd::Rect {
            x: hx,
            y: hy_row + (hy_h - 8.0) * 0.5,
            w: 8.0,
            h: 8.0,
            radius: 4.0,
            color: dot_col,
        });
        dl.push_text(hx + 14.0, text_center_y(hy_row, hy_h, 12.5), 12.5, false, TEXT_MUTED, lw + 12.0, label);
        hx += 14.0 + lw + hint_gap;
    }
}

#[allow(clippy::too_many_arguments)]
fn render_np_icon_btn(
    dl: &mut DrawList,
    cx: f32,
    cy: f32,
    dia: f32,
    icon: IconId,
    color: Rgba,
    focused: bool,
    label: &str,
) {
    let x = cx - dia * 0.5;
    let y = cy - dia * 0.5;
    if focused {
        push_glass_surface(dl, x, y, dia, dia, dia * 0.5, [255, 255, 255, 26], 44);
        push_focus_halo(dl, x, y, dia, dia, dia * 0.5);
    }
    let ic_sz = 24.0;
    dl.push(DrawCmd::Icon {
        x: cx - ic_sz * 0.5,
        y: cy - ic_sz * 0.5,
        size: ic_sz,
        color: if focused && color == TEXT_SECONDARY {
            TEXT_PRIMARY
        } else {
            color
        },
        icon_idx: icon as usize,
    });
    if focused {
        let lw = measure_text_width(label, 12.5, true);
        dl.push_text(cx - lw * 0.5, cy + dia * 0.5 + 8.0, 12.5, true, TEXT_PRIMARY, 140.0, label);
    }
}

// ============================================================================
// 4. LYRICS SCREEN — FULLSCREEN SYNCED LYRICS
// ============================================================================

fn render_lyrics(state: &UiState, s: &Strings, dl: &mut DrawList) {
    let tr_opt = state.playback.track.as_ref();
    let title: &str = tr_opt.map(|t| t.name.as_str()).unwrap_or(s.lyrics_title);
    let album_name: &str = tr_opt.map(|t| t.album.name.as_str()).unwrap_or("");
    let img_url: Option<&str> = tr_opt.and_then(|t| t.album.best_image_url());
    let duration_ms: u32 = tr_opt.map(|t| t.duration_ms).unwrap_or(0);

    let left_x = 76.0;
    push_cover_art(
        dl,
        left_x,
        104.0,
        252.0,
        252.0,
        12.0,
        accent_from_str(album_name),
        album_name,
        img_url,
        true,
    );
    dl.push_text(left_x, 378.0, 22.0, true, TEXT_PRIMARY, 280.0, title);
    if let Some(tr) = tr_opt {
        let mut art_buf = dl.take_string(32);
        write_artists_into(tr, &mut art_buf);
        dl.push_text_buf(left_x, 412.0, 15.5, false, TEXT_SECONDARY, 280.0, art_buf);
    } else {
        dl.push_text(left_x, 412.0, 15.5, false, TEXT_SECONDARY, 280.0, "");
    }

    let pb_y = 458.0;
    dl.push(DrawCmd::Rect {
        x: left_x,
        y: pb_y,
        w: 252.0,
        h: 4.0,
        radius: 2.0,
        color: [255, 255, 255, 42],
    });
    let frac = if duration_ms > 0 {
        (state.display_progress_f32() / duration_ms as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    if frac > 0.0 {
        dl.push(DrawCmd::Rect {
            x: left_x,
            y: pb_y,
            w: 252.0 * frac,
            h: 4.0,
            radius: 2.0,
            color: SPOTIFY_GREEN_BRIGHT,
        });
    }
    {
        let mut tbuf = dl.take_string(16);
        write_ms_into(state.display_progress_u32(), &mut tbuf);
        tbuf.push_str(" / ");
        write_ms_into(duration_ms, &mut tbuf);
        dl.push_text_buf(left_x, pb_y + 12.0, 13.0, false, TEXT_SECONDARY, 252.0, tbuf);
    }

    let lx = 416.0;
    let lw = if state.lyrics_auto_sync { 800.0 } else { 584.0 };
    dl.push_text_upper(lx, 32.0, 13.0, true, SPOTIFY_GREEN_BRIGHT, 240.0, s.lyrics_title);

    if state.lyrics.instrumental {
        dl.push_text(lx, 280.0, 28.0, true, TEXT_SECONDARY, lw, s.lyrics_instrumental);
        return;
    }
    if state.lyrics.lines.is_empty() {
        dl.push_text(lx, 280.0, 24.0, true, TEXT_MUTED, lw, s.lyrics_unavailable);
        return;
    }

    if state.lyrics.synced {
        dl.push_text(left_x, pb_y + 40.0, 12.5, false, TEXT_MUTED, 260.0, s.lyrics_tap_to_seek);
    }
    let active_idx = state.active_lyric_index();
    let focused_idx = match state.focus {
        FocusZone::LyricsLine(i) => Some(i),
        _ => None,
    };

    let start_idx = ((state.scroll_y - (LYRICS_LIST_TOP - 64.0)) / LYRICS_ROW_STRIDE)
        .floor()
        .max(0.0) as usize;
    for (offset, line) in state.lyrics.lines.iter().skip(start_idx).enumerate() {
        let idx = start_idx + offset;
        let ly = LYRICS_LIST_TOP + idx as f32 * LYRICS_ROW_STRIDE - state.scroll_y;
        if ly < 64.0 {
            continue;
        }
        if ly > LOGICAL_HEIGHT - 56.0 {
            break;
        }
        let is_active = active_idx == Some(idx);
        let is_focused = focused_idx == Some(idx);

        if is_focused {
            push_glass_surface(dl, lx - 16.0, ly - 10.0, lw + 12.0, 50.0, 10.0, [255, 255, 255, 20], 24);
            dl.push(DrawCmd::Rect {
                x: lx - 14.0,
                y: ly - 2.0,
                w: 3.5,
                h: 34.0,
                radius: 1.75,
                color: SPOTIFY_GREEN_BRIGHT,
            });
        }
        let fsz = if is_active || is_focused { 28.0 } else { 21.0 };
        dl.push_text(
            lx,
            if is_focused { text_center_y(ly - 10.0, 50.0, fsz) } else { ly },
            fsz,
            true,
            if is_active || is_focused {
                TEXT_PRIMARY
            } else {
                with_alpha(TEXT_PRIMARY, 110)
            },
            lw - 12.0,
            &line.text,
        );
    }

    // Prominent right-side "Синхронизировать" / "Sync" pill button when auto-sync is paused
    if !state.lyrics_auto_sync {
        let sync_focused = state.focus == FocusZone::LyricsSyncButton;
        push_pill_button(
            dl,
            LYRICS_SYNC_BTN_X,
            LYRICS_SYNC_BTN_Y,
            LYRICS_SYNC_BTN_W,
            LYRICS_SYNC_BTN_H,
            s.lyrics_sync_btn,
            Some(IconId::Repeat),
            sync_focused,
            sync_focused,
        );
    }
}

// ============================================================================
// 5. QUEUE SCREEN — FLAGSHIP SPOTIFAST VERTICAL TABLE
// ============================================================================

fn render_queue(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    dl.push_text(CONTENT_LEFT, 26.0, 34.0, true, TEXT_PRIMARY, 400.0, s.nav_queue);
    dl.push_text_upper(CONTENT_LEFT, 82.0, 13.0, true, SPOTIFY_GREEN_BRIGHT, 240.0, s.queue_now_playing);
    if let Some(tr) = state.playback.track.as_ref() {
        render_spotifast_track_row(dl, CONTENT_LEFT, 106.0, CONTENT_W, 54.0, 1, tr, false, true);
    }
    dl.push_text_upper(CONTENT_LEFT, 180.0, 13.0, true, TEXT_SECONDARY, 240.0, s.queue_up_next);
    render_track_table_header(dl, lang, CONTENT_LEFT, 206.0, CONTENT_W);

    let list_top = QUEUE_LIST_TOP;
    let limit_y = content_bottom_limit(state);

    if state.queue_up_next.is_empty() {
        dl.push_text(CONTENT_LEFT + 18.0, list_top + 20.0, 16.0, false, TEXT_MUTED, 400.0, s.queue_empty);
        return;
    }

    let row_h = TRACK_ROW_H;
    let start_idx = ((state.scroll_y - row_h) / TRACK_ROW_STRIDE).floor().max(0.0) as usize;
    dl.push_clip(CONTENT_LEFT - 8.0, list_top, CONTENT_W + 16.0, limit_y - list_top);
    for (offset, tr) in state.queue_up_next.iter().skip(start_idx).enumerate() {
        let idx = start_idx + offset;
        let ry = list_top + idx as f32 * TRACK_ROW_STRIDE - state.scroll_y;
        if ry + row_h <= list_top {
            continue;
        }
        if ry >= limit_y {
            break;
        }
        render_spotifast_track_row(
            dl,
            CONTENT_LEFT,
            ry,
            CONTENT_W,
            row_h,
            idx + 1,
            tr,
            state.focus == FocusZone::QueueTrack(idx),
            false,
        );
    }
    dl.pop_clip();
}

// ============================================================================
// 6. LIBRARY SCREEN — CLEAN TABS + SPOTIFAST LIKED SONGS TABLE + 5-COL GRIDS
// ============================================================================

fn render_library(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    dl.push_text(CONTENT_LEFT, 26.0, 34.0, true, TEXT_PRIMARY, 400.0, s.library_title);

    // Clean modern 5-category tabs: Playlists | Liked Songs | Albums | Artists | Podcasts
    let tabs: [(LibraryTab, &str); 5] = [
        (LibraryTab::Playlists, s.library_playlists),
        (LibraryTab::LikedSongs, s.library_liked_songs),
        (LibraryTab::Albums, s.library_albums),
        (LibraryTab::Artists, s.library_artists),
        (LibraryTab::Podcasts, s.library_podcasts),
    ];
    let mut tx = CONTENT_LEFT;
    let tab_y = 82.0;
    let tab_h = 38.0;
    for (i, &(tab, label)) in tabs.iter().enumerate() {
        let active = state.library_tab == tab;
        let focused = state.focus == FocusZone::LibraryTab(i);
        let bold = active || focused;
        let real_w = measure_text_width(label, 15.5, bold);
        let tw = (real_w + 36.0).clamp(102.0, 210.0);

        if focused {
            push_glass_surface(dl, tx, tab_y, tw, tab_h, 19.0, SURFACE_FOCUSED, 38);
            push_focus_halo(dl, tx, tab_y, tw, tab_h, 19.0);
        } else if active {
            push_glass_surface(dl, tx, tab_y, tw, tab_h, 19.0, SPOTIFY_GREEN_DIM, 20);
        }

        dl.push_text(
            text_center_x(tx, tw, label, 15.5, bold),
            text_center_y(tab_y, tab_h, 15.5),
            15.5,
            bold,
            if focused {
                TEXT_PRIMARY
            } else if active {
                SPOTIFY_GREEN_BRIGHT
            } else {
                TEXT_SECONDARY
            },
            tw - 16.0,
            label,
        );

        // Sleek emerald underline ONLY when active and NOT focused (zero double-border clutter!)
        if active && !focused {
            dl.push(DrawCmd::Rect {
                x: tx + 22.0,
                y: tab_y + 42.0,
                w: tw - 44.0,
                h: 3.0,
                radius: 1.5,
                color: SPOTIFY_GREEN_BRIGHT,
            });
        }
        tx += tw + 12.0;
    }

    let limit_y = content_bottom_limit(state);

    // Tab 0: Liked Songs -> Flagship Spotifast Full-Width Vertical Track Table
    if state.library_tab == LibraryTab::LikedSongs {
        render_track_table_header(dl, lang, CONTENT_LEFT, 142.0, CONTENT_W);
        let list_top = LIKED_LIST_TOP;
        if state.liked_tracks.is_empty() {
            dl.push_text(CONTENT_LEFT + 18.0, list_top + 20.0, 16.0, false, TEXT_MUTED, 400.0, s.library_empty);
            return;
        }
        let playing_uri = state.playback.track.as_ref().map(|t| t.uri.as_str());
        let row_h = TRACK_ROW_H;
        let start_idx = ((state.scroll_y - row_h) / TRACK_ROW_STRIDE).floor().max(0.0) as usize;
        dl.push_clip(CONTENT_LEFT - 8.0, list_top, CONTENT_W + 16.0, limit_y - list_top);
        for (offset, tr) in state.liked_tracks.iter().skip(start_idx).enumerate() {
            let idx = start_idx + offset;
            let ry = list_top + idx as f32 * TRACK_ROW_STRIDE - state.scroll_y;
            if ry + row_h <= list_top {
                continue;
            }
            if ry >= limit_y {
                break;
            }
            let focused = state.focus == FocusZone::LibraryItem(idx);
            let is_current = playing_uri == Some(tr.uri.as_str());
            render_spotifast_track_row(
                dl,
                CONTENT_LEFT,
                ry,
                CONTENT_W,
                row_h,
                idx + 1,
                tr,
                focused,
                is_current,
            );
        }
        dl.pop_clip();
        return;
    }

    // Playlists / Albums / Artists / Podcasts: clean isolated 5-column rounded artwork grid
    // Zero-alloc direct iteration (no intermediate Vec<String>).
    let body_top = LIB_GRID_TOP;
    let total_cards = match state.library_tab {
        LibraryTab::Playlists => 1 + state.playlists.len(),
        LibraryTab::Albums => state.albums.len(),
        LibraryTab::Artists => state.artists.len(),
        LibraryTab::Podcasts => state.shows.len(),
        LibraryTab::LikedSongs => 0,
    };
    if total_cards == 0 {
        dl.push_text(CONTENT_LEFT, body_top + 20.0, 16.0, false, TEXT_MUTED, 400.0, s.library_empty);
        return;
    }

    let art_sz = 204.0;
    let gap_x = 30.5;
    let row_step = LIB_GRID_ROW_STEP;
    let is_artist = state.library_tab == LibraryTab::Artists;

    enum LibSub<'a> {
        Str(&'a str),
        Count(usize, &'a str),
    }

    let draw_lib_card = |dl: &mut DrawList,
                         idx: usize,
                         title: &str,
                         sub: LibSub<'_>,
                         img_url: Option<&str>,
                         is_liked_hero: bool| {
        let col = idx % 5;
        let row = idx / 5;
        let focused = state.focus == FocusZone::LibraryItem(idx);
        let lift = if focused { 4.0 } else { 0.0 };
        let extra = if focused { 4.0 } else { 0.0 };
        let sz = art_sz + extra;
        let cx = CONTENT_LEFT + col as f32 * (art_sz + gap_x) - extra * 0.5;
        let cy = body_top + row as f32 * row_step - state.scroll_y - lift;
        if cy + sz < body_top - 4.0 || cy >= limit_y {
            return;
        }
        let rad = if is_artist { sz * 0.5 } else { 10.0 };

        if is_liked_hero {
            push_soft_shadow(dl, cx, cy, sz, sz, rad, 12.0, 155);
            push_liked_songs_art(dl, cx, cy, sz, sz, rad);
        } else {
            push_cover_art(
                dl,
                cx,
                cy,
                sz,
                sz,
                rad,
                accent_from_str(title),
                title,
                img_url,
                true,
            );
        }
        if focused {
            push_focus_halo(dl, cx, cy, sz, sz, rad);
            if !is_artist {
                push_play_fab(dl, cx + sz - 28.0, cy + sz - 28.0, 42.0, false);
            }
        }
        let base_x = CONTENT_LEFT + col as f32 * (art_sz + gap_x);
        let base_y = body_top + row as f32 * row_step - state.scroll_y;
        if base_y + art_sz + 26.0 < limit_y {
            dl.push_text(base_x, base_y + art_sz + 11.0, 16.0, true, TEXT_PRIMARY, art_sz, title);
        }
        if base_y + art_sz + 46.0 < limit_y {
            match sub {
                LibSub::Str(txt) => {
                    dl.push_text(base_x, base_y + art_sz + 32.0, 13.0, false, TEXT_SECONDARY, art_sz, txt);
                }
                LibSub::Count(n, unit) => {
                    dl.push_text_fmt(
                        base_x,
                        base_y + art_sz + 32.0,
                        13.0,
                        false,
                        TEXT_SECONDARY,
                        art_sz,
                        format_args!("{} {}", n, unit),
                    );
                }
            }
        }
    };

    let start_row = ((state.scroll_y - (art_sz + 8.0)) / row_step).floor().max(0.0) as usize;
    let start_card = start_row * 5;
    let end_row = ((limit_y - body_top + state.scroll_y + 4.0) / row_step).floor().max(0.0) as usize;
    let end_card_excl = (end_row + 1) * 5;

    dl.push_clip(CONTENT_LEFT - 12.0, body_top - 8.0, CONTENT_W + 24.0, limit_y - (body_top - 8.0));
    match state.library_tab {
        LibraryTab::Playlists => {
            if start_card == 0 {
                draw_lib_card(
                    dl,
                    0,
                    s.library_liked_songs,
                    LibSub::Count(state.liked_tracks.len(), s.detail_tracks_count),
                    None,
                    true,
                );
            }
            let pl_start = start_card.saturating_sub(1);
            let pl_end = end_card_excl.saturating_sub(1).min(state.playlists.len());
            for i in pl_start..pl_end {
                let p = &state.playlists[i];
                draw_lib_card(
                    dl,
                    i + 1,
                    &p.name,
                    LibSub::Count(p.total_tracks as usize, s.detail_tracks_count),
                    p.best_image_url(),
                    false,
                );
            }
        }
        LibraryTab::Albums => {
            let end = end_card_excl.min(state.albums.len());
            for i in start_card.min(end)..end {
                let a = &state.albums[i];
                draw_lib_card(
                    dl,
                    i,
                    &a.name,
                    LibSub::Str(a.year().unwrap_or(match lang { Lang::Ru => "Альбом", Lang::En => "Album" })),
                    a.best_image_url(),
                    false,
                );
            }
        }
        LibraryTab::Artists => {
            let end = end_card_excl.min(state.artists.len());
            for i in start_card.min(end)..end {
                let a = &state.artists[i];
                draw_lib_card(dl, i, &a.name, LibSub::Str(s.library_artists), None, false);
            }
        }
        LibraryTab::Podcasts => {
            let end = end_card_excl.min(state.shows.len());
            for i in start_card.min(end)..end {
                let sh = &state.shows[i];
                draw_lib_card(
                    dl,
                    i,
                    &sh.name,
                    LibSub::Str(&sh.publisher),
                    sh.best_image_url(),
                    false,
                );
            }
        }
        LibraryTab::LikedSongs => {}
    }
    dl.pop_clip();
}

// ============================================================================
// 7. SEARCH SCREEN — FROSTED KEYBOARD + SPOTIFAST RESULTS
// ============================================================================

fn render_search(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    let box_x = CONTENT_LEFT;
    let box_y = 22.0;
    let box_w = 620.0;
    let box_h = 48.0;
    push_soft_shadow(dl, box_x, box_y, box_w, box_h, 24.0, 6.0, 90);
    push_glass_surface(dl, box_x, box_y, box_w, box_h, 24.0, SURFACE_TILE, 24);
    dl.push(DrawCmd::Icon {
        x: box_x + 18.0,
        y: box_y + 14.0,
        size: 20.0,
        color: TEXT_SECONDARY,
        icon_idx: IconId::Search as usize,
    });
    if state.search_query.is_empty() {
        dl.push_text(
            box_x + 48.0,
            box_y + 14.0,
            17.0,
            false,
            TEXT_MUTED,
            box_w - 68.0,
            s.search_placeholder,
        );
    } else {
        dl.push_text_fmt(
            box_x + 48.0,
            box_y + 14.0,
            17.0,
            true,
            TEXT_PRIMARY,
            box_w - 68.0,
            format_args!("{}|", state.search_query),
        );
    }

    // Left compact frosted TV Keyboard
    let kb_x = CONTENT_LEFT;
    let kb_y = 94.0;
    let rows = if state.search_kb_ru {
        &KB_ROWS_RU
    } else {
        &KB_ROWS_EN
    };

    let key_w = 54.0;
    let key_h = 46.0;
    let gap = 7.0;

    for (r, row) in rows.iter().enumerate() {
        let ry = kb_y + r as f32 * (key_h + gap);
        for (c, &ch) in row.iter().enumerate() {
            let kx = kb_x + c as f32 * (key_w + gap);
            let focused = state.focus == FocusZone::SearchKey(r, c);
            render_kb_key(dl, kx, ry, key_w, key_h, ch, focused, false);
        }
        if r == 3 {
            let kx = kb_x + 5.0 * (key_w + gap);
            let focused = state.focus == FocusZone::SearchKey(3, 5);
            let label = if state.search_kb_ru { "RU / EN" } else { "EN / RU" };
            render_kb_key(dl, kx, ry, key_w * 2.0 + gap, key_h, label, focused, false);
        }
    }

    let dig_y = kb_y + 4.0 * (key_h + gap) + 6.0;
    let dig_w = 36.6;
    let dig_gap = 6.0;
    for (c, &d) in KB_DIGITS.iter().enumerate() {
        let kx = kb_x + c as f32 * (dig_w + dig_gap);
        let focused = state.focus == FocusZone::SearchKey(4, c);
        render_kb_key(dl, kx, dig_y, dig_w, 42.0, d, focused, false);
    }

    let act_y = dig_y + 50.0;
    let act_w = 99.0;
    let act_gap = 8.0;
    let act_labels = match lang { Lang::Ru => ["ПРОБЕЛ", "СТЕРЕТЬ", "ОЧИСТ.", "ПОИСК"], Lang::En => ["SPACE", "DEL", "CLR", "GO"] };
    for (c, &lbl) in act_labels.iter().enumerate() {
        let kx = kb_x + c as f32 * (act_w + act_gap);
        let focused = state.focus == FocusZone::SearchKey(5, c);
        render_kb_key(dl, kx, act_y, act_w, 44.0, lbl, focused, c == 3);
    }

    // Right column: Filter pills + Spotifast vertical result rows
    let res_x = CONTENT_LEFT + 454.0;
    let res_w = CONTENT_RIGHT - res_x;

    let filter_labels: [(SearchFilter, &str); 5] = match lang {
        Lang::Ru => [
            (SearchFilter::All, "Все"),
            (SearchFilter::Tracks, "Треки"),
            (SearchFilter::Playlists, "Плейлисты"),
            (SearchFilter::Albums, "Альбомы"),
            (SearchFilter::Artists, "Исполнители"),
        ],
        Lang::En => [
            (SearchFilter::All, "All"),
            (SearchFilter::Tracks, "Tracks"),
            (SearchFilter::Playlists, "Playlists"),
            (SearchFilter::Albums, "Albums"),
            (SearchFilter::Artists, "Artists"),
        ],
    };
    let mut fx = res_x;
    for (i, &(filt, lbl)) in filter_labels.iter().enumerate() {
        let active = state.search_filter == filt;
        let focused = state.focus == FocusZone::SearchFilter(i);
        let fw = (measure_text_width(lbl, 14.0, true) + 34.0).clamp(62.0, 140.0);
        push_pill_button(dl, fx, 94.0, fw, 34.0, lbl, None, active, focused);
        fx += fw + 10.0;
    }

    let list_top = SEARCH_LIST_TOP;
    let limit_y = content_bottom_limit(state);
    let total_items = match state.search_filter {
        SearchFilter::All => {
            state.search_results.tracks.len()
                + state.search_results.playlists.len()
                + state.search_results.albums.len()
                + state.search_results.artists.len()
        }
        SearchFilter::Tracks => state.search_results.tracks.len(),
        SearchFilter::Playlists => state.search_results.playlists.len(),
        SearchFilter::Albums => state.search_results.albums.len(),
        SearchFilter::Artists => state.search_results.artists.len(),
    };

    if total_items == 0 {
        let msg = if state.search_pending {
            match lang { Lang::Ru => "Загрузка...", Lang::En => "Loading..." }
        } else if state.search_query.trim().is_empty() {
            match lang { Lang::Ru => "Введите запрос с помощью клавиатуры слева", Lang::En => "Type with the keyboard on the left to search" }
        } else {
            s.search_no_results
        };
        dl.push_text(res_x + 8.0, list_top + 20.0, 16.0, false, TEXT_MUTED, res_w - 16.0, msg);
        return;
    }

    enum SearchSub<'a> {
        Track(&'a Track),
        PlaylistTracks(u32),
        AlbumYear(&'a str),
        Static(&'a str),
    }

    let row_h = SEARCH_ROW_H;
    let draw_search_row = |dl: &mut DrawList,
                           idx: usize,
                           title: &str,
                           sub: SearchSub<'_>,
                           right_ms: Option<u32>,
                           image_url: Option<&str>,
                           kind: ContentKind|
     -> bool {
        let ry = list_top + idx as f32 * SEARCH_ROW_STRIDE - state.scroll_y;
        if ry + row_h <= list_top {
            return true;
        }
        if ry >= limit_y {
            return false;
        }
        let focused = state.focus == FocusZone::SearchResult(idx);
        if focused {
            push_glass_surface(dl, res_x, ry, res_w, row_h, 8.0, [255, 255, 255, 24], 38);
            push_focus_halo(dl, res_x, ry, res_w, row_h, 8.0);
        }

        let art_r = if kind == ContentKind::Artist { 21.0 } else { 6.0 };
        push_cover_art(
            dl,
            res_x + 10.0,
            ry + 7.0,
            42.0,
            42.0,
            art_r,
            accent_from_str(title),
            title,
            image_url,
            false,
        );

        dl.push_text(res_x + 64.0, ry + 9.0, 15.5, true, TEXT_PRIMARY, res_w - 144.0, title);
        match sub {
            SearchSub::Track(tr) => {
                let mut art_buf = dl.take_string(32);
                write_artists_into(tr, &mut art_buf);
                dl.push_text_buf(res_x + 64.0, ry + 31.0, 13.0, false, TEXT_SECONDARY, res_w - 144.0, art_buf);
            }
            SearchSub::PlaylistTracks(n) => {
                dl.push_text_fmt(
                    res_x + 64.0,
                    ry + 31.0,
                    13.0,
                    false,
                    TEXT_SECONDARY,
                    res_w - 144.0,
                    format_args!("{} · {} {}", match lang { Lang::Ru => "Плейлист", Lang::En => "Playlist" }, n, s.detail_tracks_count),
                );
            }
            SearchSub::AlbumYear(yr) => {
                dl.push_text_fmt(
                    res_x + 64.0,
                    ry + 31.0,
                    13.0,
                    false,
                    TEXT_SECONDARY,
                    res_w - 144.0,
                    format_args!("{} · {}", match lang { Lang::Ru => "Альбом", Lang::En => "Album" }, yr),
                );
            }
            SearchSub::Static(txt) => {
                dl.push_text(res_x + 64.0, ry + 31.0, 13.0, false, TEXT_SECONDARY, res_w - 144.0, txt);
            }
        }
        if let Some(ms) = right_ms {
            let mut dur = dl.take_string(8);
            write_ms_into(ms, &mut dur);
            dl.push_text_buf(res_x + res_w - 60.0, ry + 20.0, 13.5, false, TEXT_SECONDARY, 52.0, dur);
        }
        true
    };

    let start_idx = ((state.scroll_y - row_h) / SEARCH_ROW_STRIDE).floor().max(0.0) as usize;
    dl.push_clip(res_x - 8.0, list_top, res_w + 16.0, limit_y - list_top);
    let mut idx = 0usize;
    let mut done = false;
    let inc_tracks = matches!(state.search_filter, SearchFilter::All | SearchFilter::Tracks);
    let inc_playlists = matches!(state.search_filter, SearchFilter::All | SearchFilter::Playlists);
    let inc_albums = matches!(state.search_filter, SearchFilter::All | SearchFilter::Albums);
    let inc_artists = matches!(state.search_filter, SearchFilter::All | SearchFilter::Artists);

    if inc_tracks && !done {
        let len = state.search_results.tracks.len();
        if idx + len <= start_idx {
            idx += len;
        } else {
            let local_start = start_idx.saturating_sub(idx);
            idx += local_start;
            for tr in &state.search_results.tracks[local_start..] {
                if !draw_search_row(
                    dl,
                    idx,
                    &tr.name,
                    SearchSub::Track(tr),
                    Some(tr.duration_ms),
                    tr.album.best_image_url(),
                    ContentKind::Track,
                ) {
                    done = true;
                    break;
                }
                idx += 1;
            }
        }
    }
    if inc_playlists && !done {
        let len = state.search_results.playlists.len();
        if idx + len <= start_idx {
            idx += len;
        } else {
            let local_start = start_idx.saturating_sub(idx);
            idx += local_start;
            for pl in &state.search_results.playlists[local_start..] {
                if !draw_search_row(
                    dl,
                    idx,
                    &pl.name,
                    SearchSub::PlaylistTracks(pl.total_tracks),
                    None,
                    pl.best_image_url(),
                    ContentKind::Playlist,
                ) {
                    done = true;
                    break;
                }
                idx += 1;
            }
        }
    }
    if inc_albums && !done {
        let len = state.search_results.albums.len();
        if idx + len <= start_idx {
            idx += len;
        } else {
            let local_start = start_idx.saturating_sub(idx);
            idx += local_start;
            for al in &state.search_results.albums[local_start..] {
                if !draw_search_row(
                    dl,
                    idx,
                    &al.name,
                    SearchSub::AlbumYear(al.year().unwrap_or("")),
                    None,
                    al.best_image_url(),
                    ContentKind::Album,
                ) {
                    done = true;
                    break;
                }
                idx += 1;
            }
        }
    }
    if inc_artists && !done {
        let len = state.search_results.artists.len();
        if idx + len > start_idx {
            let local_start = start_idx.saturating_sub(idx);
            idx += local_start;
            for ar in &state.search_results.artists[local_start..] {
                if !draw_search_row(
                    dl,
                    idx,
                    &ar.name,
                    SearchSub::Static(match lang { Lang::Ru => "Исполнитель", Lang::En => "Artist" }),
                    None,
                    None,
                    ContentKind::Artist,
                ) {
                    break;
                }
                idx += 1;
            }
        }
    }
    dl.pop_clip();
}

#[allow(clippy::too_many_arguments)]
fn render_kb_key(
    dl: &mut DrawList,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    label: &str,
    focused: bool,
    accent: bool,
) {
    let fill = if accent {
        if focused {
            SPOTIFY_GREEN_BRIGHT
        } else {
            SPOTIFY_GREEN
        }
    } else if focused {
        SURFACE_RAISED
    } else {
        SURFACE_TILE
    };
    let fg = if accent { ON_GREEN } else { TEXT_PRIMARY };
    push_glass_surface(dl, x, y, w, h, 8.0, fill, if accent { 0 } else { 18 });
    if focused {
        push_focus_halo(dl, x, y, w, h, 8.0);
    }
    let font_sz = if label.chars().count() > 2 { 13.5 } else { 17.5 };
    dl.push_text(
        text_center_x(x, w, label, font_sz, true),
        text_center_y(y, h, font_sz),
        font_sz,
        true,
        fg,
        w - 8.0,
        label,
    );
}

// ============================================================================
// 8. DEVICES & SETTINGS SCREEN
// ============================================================================

fn render_devices(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    dl.push_text(CONTENT_LEFT, 26.0, 34.0, true, TEXT_PRIMARY, 600.0, s.devices_title);

    let tv_y = 92.0;
    let tv_h = 88.0;
    let tv_focused = state.focus == FocusZone::DeviceRow(0);
    push_soft_shadow(dl, CONTENT_LEFT, tv_y, CONTENT_W, tv_h, 12.0, 8.0, 120);
    push_glass_surface(
        dl,
        CONTENT_LEFT,
        tv_y,
        CONTENT_W,
        tv_h,
        12.0,
        if tv_focused { SURFACE_FOCUSED } else { SURFACE },
        if tv_focused { 40 } else { 24 },
    );
    if tv_focused {
        push_focus_halo(dl, CONTENT_LEFT, tv_y, CONTENT_W, tv_h, 12.0);
    }

    dl.push(DrawCmd::Rect {
        x: CONTENT_LEFT + 18.0,
        y: tv_y + 18.0,
        w: 52.0,
        h: 52.0,
        radius: 12.0,
        color: SPOTIFY_GREEN_DIM,
    });
    dl.push(DrawCmd::Icon {
        x: CONTENT_LEFT + 30.0,
        y: tv_y + 30.0,
        size: 28.0,
        color: SPOTIFY_GREEN_BRIGHT,
        icon_idx: IconId::Devices as usize,
    });
    let tv_name = match lang {
        Lang::Ru => "LG webOS TV (Встроенный плеер)",
        Lang::En => "LG webOS TV (Native Player)",
    };
    dl.push_text(CONTENT_LEFT + 86.0, tv_y + 20.0, 20.0, true, TEXT_PRIMARY, 620.0, tv_name);
    dl.push_text(CONTENT_LEFT + 86.0, tv_y + 50.0, 14.0, false, TEXT_SECONDARY, 680.0, &state.connection_status);
    dl.push_text(CONTENT_RIGHT - 134.0, tv_y + 36.0, 13.5, true, SPOTIFY_GREEN_BRIGHT, 120.0, s.devices_current);
    dl.push_text(CONTENT_LEFT, 204.0, 15.0, true, TEXT_SECONDARY, CONTENT_W, s.devices_select_hint);

    if state.devices.is_empty() {
        dl.push_text(CONTENT_LEFT, 242.0, 15.5, false, TEXT_MUTED, CONTENT_W, s.devices_none);
    } else {
        for (i, dev) in state.devices.iter().take(4).enumerate() {
            let row_idx = i + 1;
            let ry = 236.0 + i as f32 * 66.0;
            let focused = state.focus == FocusZone::DeviceRow(row_idx);

            if focused {
                push_glass_surface(dl, CONTENT_LEFT, ry, CONTENT_W, 58.0, 10.0, SURFACE_FOCUSED, 36);
                push_focus_halo(dl, CONTENT_LEFT, ry, CONTENT_W, 58.0, 10.0);
            } else {
                dl.push(DrawCmd::Rect {
                    x: CONTENT_LEFT,
                    y: ry + 57.0,
                    w: CONTENT_W,
                    h: 1.0,
                    radius: 0.0,
                    color: BORDER_FAINT,
                });
            }

            dl.push(DrawCmd::Icon {
                x: CONTENT_LEFT + 18.0,
                y: ry + 17.0,
                size: 24.0,
                color: if dev.is_active {
                    SPOTIFY_GREEN_BRIGHT
                } else {
                    TEXT_SECONDARY
                },
                icon_idx: IconId::Devices as usize,
            });
            dl.push_text(
                CONTENT_LEFT + 58.0,
                ry + 10.0,
                16.5,
                true,
                if dev.is_active {
                    SPOTIFY_GREEN_BRIGHT
                } else {
                    TEXT_PRIMARY
                },
                680.0,
                &dev.name,
            );
            dl.push_text_fmt(
                CONTENT_LEFT + 58.0,
                ry + 33.0,
                13.0,
                false,
                TEXT_SECONDARY,
                520.0,
                format_args!("{} · {} {}%", dev.kind, match lang { Lang::Ru => "Громкость", Lang::En => "Volume" }, dev.volume_percent),
            );
            if dev.is_active {
                dl.push(DrawCmd::Icon {
                    x: CONTENT_RIGHT - 38.0,
                    y: ry + 18.0,
                    size: 22.0,
                    color: SPOTIFY_GREEN_BRIGHT,
                    icon_idx: IconId::Check as usize,
                });
            }
        }
    }

    let foot_y = 568.0;
    let lang_label = match lang {
        Lang::En => "Language: EN",
        Lang::Ru => "Язык: RU",
    };
    push_pill_button(
        dl,
        CONTENT_LEFT,
        foot_y,
        192.0,
        46.0,
        lang_label,
        Some(IconId::Settings),
        false,
        state.focus == FocusZone::DeviceFooter(0),
    );
    let mut cf_buf = dl.take_string(40);
    cf_buf.push_str(s.settings_crossfade);
    cf_buf.push_str(": ");
    if state.crossfade_secs == 0 {
        cf_buf.push_str(match lang { Lang::Ru => "Выкл", Lang::En => "Off" });
    } else {
        let _ = write!(
            cf_buf,
            "{} {}",
            state.crossfade_secs,
            match lang { Lang::Ru => "с", Lang::En => "s" }
        );
    }
    push_pill_button(
        dl,
        CONTENT_LEFT + 208.0,
        foot_y,
        276.0,
        46.0,
        &cf_buf,
        Some(IconId::Crossfade),
        state.crossfade_secs > 0,
        state.focus == FocusZone::DeviceFooter(1),
    );
    dl.return_string(cf_buf);
    push_pill_button(
        dl,
        CONTENT_LEFT + 500.0,
        foot_y,
        172.0,
        46.0,
        match lang { Lang::Ru => "Выйти", Lang::En => "Log Out" },
        Some(IconId::Back),
        false,
        state.focus == FocusZone::DeviceFooter(2),
    );
}

// ============================================================================
// 9. LOGIN SCREEN — FLAGSHIP 2-COLUMN QR PAIRING
// ============================================================================

fn render_login(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    let left_x = 104.0;

    push_play_fab(dl, left_x + 24.0, 112.0, 48.0, false);
    dl.push_text(left_x + 64.0, 94.0, 36.0, true, TEXT_PRIMARY, 460.0, "SpotiRust TV");
    dl.push_text(left_x, 172.0, 26.0, true, TEXT_PRIMARY, 540.0, s.auth_title);
    dl.push_text(left_x, 214.0, 16.0, false, TEXT_SECONDARY, 540.0, s.auth_scan_qr);

    let steps = match lang {
        Lang::Ru => [
            ("1", "Наведите камеру телефона на QR-код"),
            ("2", "Войдите в Spotify — телевизор подключится автоматически"),
        ],
        Lang::En => [
            ("1", "Scan the QR code with your phone camera"),
            ("2", "Sign in to Spotify — your TV connects automatically"),
        ],
    };
    for (i, &(num, text)) in steps.iter().enumerate() {
        let sy = 278.0 + i as f32 * 58.0;
        push_glass_surface(dl, left_x, sy, 34.0, 34.0, 17.0, SPOTIFY_GREEN_DIM, 22);
        dl.push_text(left_x + 12.0, sy + 8.0, 15.0, true, SPOTIFY_GREEN_BRIGHT, 20.0, num);
        dl.push_text(left_x + 48.0, sy + 7.0, 16.0, false, TEXT_PRIMARY, 500.0, text);
    }

    let url_display = if !state.login_pairing_url.is_empty() {
        state.login_pairing_url.as_str()
    } else if !state.login_auth_url.is_empty() {
        state.login_auth_url.as_str()
    } else {
        match lang { Lang::Ru => "Запуск локального сервера входа...", Lang::En => "Starting local pairing server..." }
    };
    push_glass_surface(dl, left_x, 418.0, 520.0, 48.0, 10.0, SURFACE, 26);
    dl.push_text(left_x + 16.0, 434.0, 14.5, true, SPOTIFY_GREEN_BRIGHT, 488.0, url_display);

    push_pill_button(
        dl,
        left_x,
        504.0,
        182.0,
        46.0,
        match lang { Lang::Ru => "Обновить QR", Lang::En => "Refresh QR" },
        Some(IconId::Repeat),
        true,
        state.focus == FocusZone::LoginAction(0),
    );
    let lang_lbl = match lang {
        Lang::En => "Language: EN",
        Lang::Ru => "Язык: RU",
    };
    push_pill_button(
        dl,
        left_x + 198.0,
        504.0,
        186.0,
        46.0,
        lang_lbl,
        Some(IconId::Settings),
        false,
        state.focus == FocusZone::LoginAction(1),
    );

    // Right column: Floating white QR card with cinema drop shadow
    let qr_card_x = 748.0;
    let qr_card_y = 116.0;
    let qr_card_sz = 372.0;
    push_soft_shadow(dl, qr_card_x, qr_card_y, qr_card_sz, qr_card_sz, 20.0, 16.0, 175);
    dl.push(DrawCmd::Rect {
        x: qr_card_x,
        y: qr_card_y,
        w: qr_card_sz,
        h: qr_card_sz,
        radius: 20.0,
        color: FOCUS_WHITE,
    });

    let qr_payload = if !state.login_pairing_url.is_empty() {
        state.login_pairing_url.as_str()
    } else if !state.login_auth_url.is_empty() {
        state.login_auth_url.as_str()
    } else {
        "https://accounts.spotify.com"
    };
    dl.push_qr_cached(
        qr_card_x + 26.0,
        qr_card_y + 26.0,
        qr_card_sz - 52.0,
        qr_payload,
        encode_qr_modules,
    );
    dl.push_text(
        qr_card_x + 8.0,
        qr_card_y + qr_card_sz + 24.0,
        15.0,
        false,
        TEXT_SECONDARY,
        qr_card_sz,
        s.auth_waiting,
    );
}

// ============================================================================
// 10. RADIO SCREEN & 11. JAM SCREEN
// ============================================================================

fn render_radio(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    let title = if state.radio.title.is_empty() {
        s.nav_radio
    } else {
        state.radio.title.as_str()
    };

    let top_y = 26.0;
    let seed_img = state
        .radio
        .tracks
        .first()
        .and_then(|t| t.album.best_image_url());
    push_cover_art(
        dl,
        CONTENT_LEFT,
        top_y,
        128.0,
        128.0,
        10.0,
        accent_from_str(title),
        title,
        seed_img,
        true,
    );
    let tx = CONTENT_LEFT + 154.0;
    dl.push_text(tx, top_y + 6.0, 12.0, true, SPOTIFY_GREEN_BRIGHT, 200.0, match lang { Lang::Ru => "РАДИО", Lang::En => "RADIO" });
    dl.push_text(tx, top_y + 26.0, 30.0, true, TEXT_PRIMARY, 640.0, title);
    push_pill_button(
        dl,
        tx,
        top_y + 78.0,
        148.0,
        44.0,
        s.detail_play,
        Some(IconId::Play),
        true,
        state.focus == FocusZone::RadioAction(0),
    );
    push_pill_button(
        dl,
        tx + 162.0,
        top_y + 78.0,
        154.0,
        44.0,
        match lang { Lang::Ru => "В очередь", Lang::En => "Queue All" },
        Some(IconId::Queue),
        false,
        state.focus == FocusZone::RadioAction(1),
    );

    render_track_table_header(dl, lang, CONTENT_LEFT, 180.0, CONTENT_W);
    let list_top = RADIO_LIST_TOP;
    let limit_y = content_bottom_limit(state);
    let row_h = TRACK_ROW_H;
    let start_idx = ((state.scroll_y - row_h) / TRACK_ROW_STRIDE).floor().max(0.0) as usize;
    dl.push_clip(CONTENT_LEFT - 8.0, list_top, CONTENT_W + 16.0, limit_y - list_top);
    for (offset, tr) in state.radio.tracks.iter().skip(start_idx).enumerate() {
        let idx = start_idx + offset;
        let ry = list_top + idx as f32 * TRACK_ROW_STRIDE - state.scroll_y;
        if ry + row_h <= list_top {
            continue;
        }
        if ry >= limit_y {
            break;
        }
        render_spotifast_track_row(
            dl,
            CONTENT_LEFT,
            ry,
            CONTENT_W,
            row_h,
            idx + 1,
            tr,
            state.focus == FocusZone::RadioTrack(idx),
            false,
        );
    }
    dl.pop_clip();
}

fn render_jam(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    dl.push_text(CONTENT_LEFT, 26.0, 34.0, true, TEXT_PRIMARY, 400.0, s.nav_jam);

    if state.jam.host_name.is_empty() {
        dl.push_text(CONTENT_LEFT, 96.0, 24.0, true, TEXT_PRIMARY, 560.0, "Spotify Jam");
    } else {
        dl.push_text_fmt(
            CONTENT_LEFT,
            96.0,
            24.0,
            true,
            TEXT_PRIMARY,
            560.0,
            format_args!("{}'s Jam", state.jam.host_name),
        );
    }
    dl.push_text(CONTENT_LEFT, 132.0, 15.5, false, TEXT_SECONDARY, 560.0, s.jam_scan_qr);

    dl.push_text_fmt(
        CONTENT_LEFT,
        190.0,
        14.0,
        true,
        SPOTIFY_GREEN_BRIGHT,
        300.0,
        format_args!("{} ({})", s.jam_guests, state.jam.guests.len()),
    );
    for (i, g) in state.jam.guests.iter().take(4).enumerate() {
        let gy = 222.0 + i as f32 * 50.0;
        push_glass_surface(dl, CONTENT_LEFT, gy, 440.0, 42.0, 8.0, SURFACE, 18);
        if g.is_host {
            dl.push_text_fmt(
                CONTENT_LEFT + 16.0,
                gy + 12.0,
                15.0,
                g.is_host,
                TEXT_PRIMARY,
                400.0,
                format_args!("{} ({})", g.display_name, match lang { Lang::Ru => "Организатор", Lang::En => "Host" }),
            );
        } else {
            dl.push_text(CONTENT_LEFT + 16.0, gy + 12.0, 15.0, g.is_host, TEXT_PRIMARY, 400.0, &g.display_name);
        }
    }

    push_pill_button(
        dl,
        CONTENT_LEFT,
        488.0,
        136.0,
        44.0,
        match lang { Lang::Ru => "Назад", Lang::En => "Back" },
        Some(IconId::Back),
        false,
        state.focus == FocusZone::JamAction(0),
    );
    push_pill_button(
        dl,
        CONTENT_LEFT + 150.0,
        488.0,
        158.0,
        44.0,
        s.jam_leave,
        None,
        false,
        state.focus == FocusZone::JamAction(1),
    );
    push_pill_button(
        dl,
        CONTENT_LEFT + 322.0,
        488.0,
        148.0,
        44.0,
        s.jam_guests,
        None,
        state.show_jam_guests,
        state.focus == FocusZone::JamAction(2),
    );

    let qr_x = 804.0;
    let qr_y = 114.0;
    let qr_sz = 340.0;
    push_soft_shadow(dl, qr_x, qr_y, qr_sz, qr_sz, 18.0, 14.0, 165);
    dl.push(DrawCmd::Rect {
        x: qr_x,
        y: qr_y,
        w: qr_sz,
        h: qr_sz,
        radius: 18.0,
        color: FOCUS_WHITE,
    });
    let url = if state.jam.join_url.is_empty() {
        "https://spotify.link/jam"
    } else {
        state.jam.join_url.as_str()
    };
    dl.push_qr_cached(qr_x + 24.0, qr_y + 24.0, qr_sz - 48.0, url, encode_qr_modules);
}

// ============================================================================
// 12. ARTIST DETAIL SCREEN — CIRCULAR HERO + POPULAR + DISCOGRAPHY + RELATED
// ============================================================================

fn render_artist_detail(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    let ad = &state.artist_detail;
    let artist = &ad.page.artist;
    let name = if artist.name.is_empty() {
        s.artist_label
    } else {
        artist.name.as_str()
    };

    // Fixed Hero Header (y = 0..ARTIST_BODY_TOP)
    let avatar_x = CONTENT_LEFT;
    let avatar_y = 42.0;
    let avatar_sz = 136.0;
    push_cover_art(
        dl,
        avatar_x,
        avatar_y,
        avatar_sz,
        avatar_sz,
        avatar_sz * 0.5,
        accent_from_str(name),
        name,
        artist.best_image_url(),
        true,
    );

    let tx = CONTENT_LEFT + avatar_sz + 28.0;
    dl.push_text_upper(tx, avatar_y + 2.0, 12.0, true, SPOTIFY_GREEN_BRIGHT, 260.0, s.artist_label);
    dl.push_text(tx, avatar_y + 20.0, 34.0, true, TEXT_PRIMARY, 680.0, name);
    if artist.followers > 0 {
        dl.push_text_fmt(
            tx,
            avatar_y + 62.0,
            14.0,
            false,
            TEXT_SECONDARY,
            460.0,
            format_args!("{} {}", artist.followers, s.artist_followers),
        );
    }

    // 4 Action Buttons: Play FAB | Shuffle | Follow/Following pill | Artist Radio pill
    let play_cy = avatar_y + 114.0;
    push_play_fab(
        dl,
        tx + 23.0,
        play_cy,
        46.0,
        state.focus == FocusZone::ArtistAction(0),
    );

    let shuf_x = tx + 60.0;
    let shuf_y = play_cy - 20.0;
    let shuf_focused = state.focus == FocusZone::ArtistAction(1);
    push_soft_shadow(dl, shuf_x, shuf_y, 40.0, 40.0, 20.0, 5.0, 90);
    push_glass_surface(
        dl,
        shuf_x,
        shuf_y,
        40.0,
        40.0,
        20.0,
        if shuf_focused { SURFACE_FOCUSED } else { SURFACE_GLASS },
        if shuf_focused { 42 } else { 26 },
    );
    dl.push(DrawCmd::Icon {
        x: shuf_x + 10.0,
        y: shuf_y + 10.0,
        size: 20.0,
        color: if shuf_focused { TEXT_PRIMARY } else { TEXT_SECONDARY },
        icon_idx: IconId::Shuffle as usize,
    });
    if shuf_focused {
        push_focus_halo(dl, shuf_x, shuf_y, 40.0, 40.0, 20.0);
    }

    let follow_lbl = if ad.page.is_following {
        s.artist_following
    } else {
        s.artist_follow
    };
    let follow_w = (measure_text_width(follow_lbl, 14.5, true) + 44.0).clamp(118.0, 200.0);
    let follow_x = shuf_x + 54.0;
    push_pill_button(
        dl,
        follow_x,
        play_cy - 20.0,
        follow_w,
        40.0,
        follow_lbl,
        if ad.page.is_following { Some(IconId::Check) } else { None },
        ad.page.is_following,
        state.focus == FocusZone::ArtistAction(2),
    );

    let radio_lbl = s.nav_radio;
    let radio_w = (measure_text_width(radio_lbl, 14.5, true) + 54.0).clamp(112.0, 190.0);
    push_pill_button(
        dl,
        follow_x + follow_w + 12.0,
        play_cy - 20.0,
        radio_w,
        40.0,
        radio_lbl,
        Some(IconId::Radio),
        false,
        state.focus == FocusZone::ArtistAction(3),
    );

    let limit_y = content_bottom_limit(state);
    if ad.loading && ad.page.top_tracks.is_empty() && state.artist_filtered_release_count() == 0 {
        dl.push_text(
            CONTENT_LEFT + 8.0,
            ARTIST_BODY_TOP + 24.0,
            16.0,
            false,
            TEXT_SECONDARY,
            400.0,
            match lang {
                Lang::Ru => "Загрузка...",
                Lang::En => "Loading...",
            },
        );
        return;
    }

    let scroll = state.scroll_y;
    let (discog_y, releases_y, related_y, _) = state.artist_section_offsets();
    dl.push_clip(
        CONTENT_LEFT - 12.0,
        ARTIST_BODY_TOP,
        CONTENT_W + 24.0,
        limit_y - ARTIST_BODY_TOP,
    );

    // Section 1: Popular Tracks (up to 10)
    let top_n = ad.page.top_tracks.len().min(10);
    if top_n > 0 {
        let sec_y = ARTIST_BODY_TOP - scroll;
        if sec_y + 28.0 > ARTIST_BODY_TOP && sec_y < limit_y {
            dl.push_text(CONTENT_LEFT, sec_y + 2.0, 20.0, true, TEXT_PRIMARY, 420.0, s.artist_popular);
            dl.push_text(
                CONTENT_LEFT + CONTENT_W - 250.0,
                sec_y + 8.0,
                11.5,
                false,
                TEXT_MUTED,
                245.0,
                s.menu_hold_hint,
            );
        }
        let playing_uri = state.playback.track.as_ref().map(|t| t.uri.as_str());
        for (idx, tr) in ad.page.top_tracks.iter().take(top_n).enumerate() {
            let ry = ARTIST_BODY_TOP + 32.0 + idx as f32 * TRACK_ROW_STRIDE - scroll;
            if ry + TRACK_ROW_H <= ARTIST_BODY_TOP {
                continue;
            }
            if ry >= limit_y {
                break;
            }
            let focused = state.focus == FocusZone::ArtistTrack(idx);
            let is_current = playing_uri == Some(tr.uri.as_str());
            render_spotifast_track_row(
                dl,
                CONTENT_LEFT,
                ry,
                CONTENT_W,
                TRACK_ROW_H,
                idx + 1,
                tr,
                focused,
                is_current,
            );
        }
    }

    // Section 2: Discography + 4 Filter Pills + 5-Column Release Grid
    let dg_y = ARTIST_BODY_TOP + discog_y - scroll;
    if dg_y + 42.0 > ARTIST_BODY_TOP && dg_y < limit_y {
        dl.push_text(CONTENT_LEFT, dg_y + 4.0, 20.0, true, TEXT_PRIMARY, 280.0, s.artist_discography);
        let filters: [(ArtistDiscographyFilter, &str); 4] = [
            (ArtistDiscographyFilter::All, s.artist_all),
            (ArtistDiscographyFilter::Albums, s.artist_albums),
            (ArtistDiscographyFilter::Singles, s.artist_singles),
            (ArtistDiscographyFilter::AppearsOn, s.artist_appears_on),
        ];
        let mut fx = CONTENT_LEFT + 220.0;
        let pill_h = 32.0;
        for (i, &(filt, lbl)) in filters.iter().enumerate() {
            let active = ad.discography_filter == filt;
            let focused = state.focus == FocusZone::ArtistFilter(i);
            let bold = active || focused;
            let fw = (measure_text_width(lbl, 13.5, bold) + 32.0).clamp(64.0, 180.0);
            if focused {
                push_glass_surface(dl, fx, dg_y + 2.0, fw, pill_h, 16.0, SURFACE_FOCUSED, 38);
                push_focus_halo(dl, fx, dg_y + 2.0, fw, pill_h, 16.0);
            } else if active {
                push_glass_surface(dl, fx, dg_y + 2.0, fw, pill_h, 16.0, SPOTIFY_GREEN_DIM, 20);
            } else {
                push_glass_surface(dl, fx, dg_y + 2.0, fw, pill_h, 16.0, SURFACE_GLASS, 14);
            }
            dl.push_text(
                text_center_x(fx, fw, lbl, 13.5, bold),
                text_center_y(dg_y + 2.0, pill_h, 13.5),
                13.5,
                bold,
                if focused {
                    TEXT_PRIMARY
                } else if active {
                    SPOTIFY_GREEN_BRIGHT
                } else {
                    TEXT_SECONDARY
                },
                fw - 12.0,
                lbl,
            );
            fx += fw + 10.0;
        }
    }

    let rel_count = state.artist_filtered_release_count();
    let art_sz = 204.0;
    let gap_x = 30.5;
    for idx in 0..rel_count {
        let Some(al) = state.artist_filtered_release_at(idx) else {
            break;
        };
        let col = idx % 5;
        let row = idx / 5;
        let base_y = ARTIST_BODY_TOP + releases_y + row as f32 * ARTIST_CARD_ROW_STEP - scroll;
        if base_y + ARTIST_CARD_H <= ARTIST_BODY_TOP {
            continue;
        }
        if base_y >= limit_y {
            break;
        }
        let focused = state.focus == FocusZone::ArtistRelease(idx);
        let lift = if focused { 4.0 } else { 0.0 };
        let extra = if focused { 4.0 } else { 0.0 };
        let sz = art_sz + extra;
        let base_x = CONTENT_LEFT + col as f32 * (art_sz + gap_x);
        let cx = base_x - extra * 0.5;
        let cy = base_y - lift;
        push_cover_art(
            dl,
            cx,
            cy,
            sz,
            sz,
            10.0,
            accent_from_str(&al.name),
            &al.name,
            al.best_image_url(),
            true,
        );
        if focused {
            push_focus_halo(dl, cx, cy, sz, sz, 10.0);
            push_play_fab(dl, cx + sz - 28.0, cy + sz - 28.0, 42.0, false);
        }
        dl.push_text(base_x, base_y + art_sz + 10.0, 15.5, true, TEXT_PRIMARY, art_sz, &al.name);
        dl.push_text(
            base_x,
            base_y + art_sz + 30.0,
            13.0,
            false,
            TEXT_SECONDARY,
            art_sz,
            al.year().unwrap_or(match lang {
                Lang::Ru => "Альбом",
                Lang::En => "Album",
            }),
        );
    }

    // Section 3: Related Artists (up to 5 circular avatar cards)
    let related_n = ad.page.related_artists.len().min(5);
    if related_n > 0 {
        let ry_head = ARTIST_BODY_TOP + related_y - scroll;
        if ry_head + 28.0 > ARTIST_BODY_TOP && ry_head < limit_y {
            dl.push_text(CONTENT_LEFT, ry_head + 2.0, 20.0, true, TEXT_PRIMARY, 420.0, s.artist_related);
        }
        let row_y = ry_head + 34.0;
        if row_y + ARTIST_RELATED_H > ARTIST_BODY_TOP && row_y < limit_y {
            let circ_sz = 160.0;
            let step_x = 234.5;
            for (idx, rel) in ad.page.related_artists.iter().take(related_n).enumerate() {
                let focused = state.focus == FocusZone::ArtistRelated(idx);
                let lift = if focused { 4.0 } else { 0.0 };
                let bx = CONTENT_LEFT + idx as f32 * step_x + 22.0;
                let by = row_y - lift;
                push_cover_art(
                    dl,
                    bx,
                    by,
                    circ_sz,
                    circ_sz,
                    circ_sz * 0.5,
                    accent_from_str(&rel.name),
                    &rel.name,
                    rel.best_image_url(),
                    true,
                );
                if focused {
                    push_focus_halo(dl, bx, by, circ_sz, circ_sz, circ_sz * 0.5);
                }
                dl.push_text(
                    text_center_x(bx - 16.0, circ_sz + 32.0, &rel.name, 15.0, true),
                    row_y + circ_sz + 14.0,
                    15.0,
                    true,
                    if focused { TEXT_PRIMARY } else { TEXT_SECONDARY },
                    circ_sz + 32.0,
                    &rel.name,
                );
            }
        }
    }

    dl.pop_clip();
}

// ============================================================================
// TRACK CONTEXT MENU MODAL OVERLAY (LONG-PRESS OK / YELLOW)
// ============================================================================

fn render_track_context_menu(
    state: &UiState,
    menu: &TrackContextMenuState,
    s: &Strings,
    dl: &mut DrawList,
) {
    // Dimmed full-screen backdrop scrim
    dl.push(DrawCmd::Rect {
        x: 0.0,
        y: 0.0,
        w: LOGICAL_WIDTH,
        h: LOGICAL_HEIGHT,
        radius: 0.0,
        color: [4, 6, 10, 192],
    });

    let card_x = 390.0;
    let card_y = 92.0;
    let card_w = 500.0;
    let card_h = 536.0;
    push_soft_shadow(dl, card_x, card_y, card_w, card_h, 16.0, 18.0, 210);
    dl.push(DrawCmd::Rect {
        x: card_x,
        y: card_y,
        w: card_w,
        h: card_h,
        radius: 16.0,
        color: [22, 24, 30, 248],
    });
    dl.push(DrawCmd::StrokeRect {
        x: card_x,
        y: card_y,
        w: card_w,
        h: card_h,
        radius: 16.0,
        width: 1.5,
        color: BORDER_SUBTLE,
    });

    // Track header (56×56 cover + title + artist · album + duration)
    let tr = &menu.track;
    push_cover_art(
        dl,
        card_x + 20.0,
        card_y + 20.0,
        56.0,
        56.0,
        8.0,
        accent_from_str(&tr.album.name),
        &tr.name,
        tr.album.best_image_url(),
        false,
    );
    dl.push_text(card_x + 90.0, card_y + 24.0, 17.5, true, TEXT_PRIMARY, card_w - 160.0, &tr.name);
    let mut sub_buf = dl.take_string(64);
    write_artists_into(tr, &mut sub_buf);
    if !tr.album.name.is_empty() {
        if !sub_buf.is_empty() {
            sub_buf.push_str(" · ");
        }
        sub_buf.push_str(&tr.album.name);
    }
    dl.push_text_buf(card_x + 90.0, card_y + 49.0, 13.0, false, TEXT_SECONDARY, card_w - 160.0, sub_buf);

    let mut dur_buf = dl.take_string(8);
    write_ms_into(tr.duration_ms, &mut dur_buf);
    dl.push_text_buf(card_x + card_w - 64.0, card_y + 27.0, 13.0, false, TEXT_MUTED, 48.0, dur_buf);

    // Header divider
    dl.push(DrawCmd::Rect {
        x: card_x + 20.0,
        y: card_y + 88.0,
        w: card_w - 40.0,
        h: 1.0,
        radius: 0.0,
        color: BORDER_FAINT,
    });

    if menu.picking_playlist {
        dl.push_text_upper(
            card_x + 24.0,
            card_y + 98.0,
            12.0,
            true,
            SPOTIFY_GREEN_BRIGHT,
            card_w - 48.0,
            s.menu_choose_playlist,
        );
        let max_vis = 8usize;
        let start = menu.playlist_idx.saturating_sub(max_vis - 1);
        for (vis_i, pl) in state.playlists.iter().skip(start).take(max_vis).enumerate() {
            let real_i = start + vis_i;
            let ry = card_y + 124.0 + vis_i as f32 * 44.0;
            let focused = real_i == menu.playlist_idx;
            if focused {
                push_glass_surface(dl, card_x + 14.0, ry, card_w - 28.0, 40.0, 8.0, [255, 255, 255, 28], 40);
                dl.push(DrawCmd::Rect {
                    x: card_x + 16.0,
                    y: ry + 8.0,
                    w: 3.0,
                    h: 24.0,
                    radius: 1.5,
                    color: SPOTIFY_GREEN_BRIGHT,
                });
                push_focus_halo(dl, card_x + 14.0, ry, card_w - 28.0, 40.0, 8.0);
            }
            dl.push_text(
                card_x + 30.0,
                text_center_y(ry, 40.0, 15.0),
                15.0,
                focused,
                if focused { TEXT_PRIMARY } else { TEXT_SECONDARY },
                card_w - 130.0,
                &pl.name,
            );
            dl.push_text_fmt(
                card_x + card_w - 92.0,
                text_center_y(ry, 40.0, 12.5),
                12.5,
                false,
                TEXT_MUTED,
                72.0,
                format_args!("{} {}", pl.total_tracks, s.detail_tracks_count),
            );
        }
        return;
    }

    let (items, count) = menu.items();
    let row_top = 192.0;
    let row_h = 44.0;
    for (i, &item) in items[..count].iter().enumerate() {
        let ry = row_top + i as f32 * row_h;
        let focused = i == menu.selected_idx;
        let (label, icon) = match item {
            TrackMenuItem::PlayNext => (s.menu_play_next, IconId::Play),
            TrackMenuItem::AddToQueue => (s.menu_add_to_queue, IconId::Queue),
            TrackMenuItem::ToggleLike => (
                if menu.is_liked { s.menu_remove_liked } else { s.menu_save_liked },
                if menu.is_liked { IconId::HeartFilled } else { IconId::Heart },
            ),
            TrackMenuItem::AddToPlaylist => (s.menu_add_to_playlist, IconId::Library),
            TrackMenuItem::RemoveFromPlaylist => (s.menu_remove_from_playlist, IconId::Back),
            TrackMenuItem::TrackRadio => (s.menu_track_radio, IconId::Radio),
            TrackMenuItem::GoToArtist => (s.menu_go_to_artist, IconId::Home),
            TrackMenuItem::GoToAlbum => (s.menu_go_to_album, IconId::Library),
            TrackMenuItem::Cancel => (s.menu_cancel, IconId::Back),
        };
        if focused {
            push_glass_surface(dl, card_x + 14.0, ry, card_w - 28.0, 40.0, 8.0, [255, 255, 255, 28], 40);
            dl.push(DrawCmd::Rect {
                x: card_x + 16.0,
                y: ry + 8.0,
                w: 3.0,
                h: 24.0,
                radius: 1.5,
                color: SPOTIFY_GREEN_BRIGHT,
            });
            push_focus_halo(dl, card_x + 14.0, ry, card_w - 28.0, 40.0, 8.0);
        }
        dl.push(DrawCmd::Icon {
            x: card_x + 28.0,
            y: ry + 11.0,
            size: 18.0,
            color: if item == TrackMenuItem::ToggleLike && menu.is_liked {
                SPOTIFY_GREEN_BRIGHT
            } else if focused {
                TEXT_PRIMARY
            } else {
                TEXT_SECONDARY
            },
            icon_idx: icon as usize,
        });
        dl.push_text(
            card_x + 58.0,
            text_center_y(ry, 40.0, 15.0),
            15.0,
            focused,
            if focused { TEXT_PRIMARY } else { TEXT_SECONDARY },
            card_w - 86.0,
            label,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_artwork_texture_id_fnv1a() {
        assert_eq!(artwork_texture_id(""), 0);
        assert_eq!(artwork_texture_id("   "), 0);
        let id = artwork_texture_id("https://i.scdn.co/image/ab67616d0000b273a1");
        assert_ne!(id, 0);
        assert_eq!(
            id,
            artwork_texture_id("https://i.scdn.co/image/ab67616d0000b273a1")
        );
    }

    #[test]
    fn test_all_artwork_screens_emit_draw_cmd_image() {
        let screens_with_art = [
            ScreenId::Home,
            ScreenId::CollectionDetail,
            ScreenId::NowPlaying,
            ScreenId::Lyrics,
            ScreenId::Queue,
            ScreenId::Library,
            ScreenId::Search,
            ScreenId::Radio,
        ];
        for &screen in &screens_with_art {
            let st = UiState::demo_for_screen(screen);
            let cmds = build_ui_draw_list(&st);
            let img_count = cmds
                .iter()
                .filter(|c| matches!(c, DrawCmd::Image { texture_id, .. } if *texture_id != 0))
                .count();
            assert!(
                img_count > 0,
                "Screen {:?} must emit at least one DrawCmd::Image with non-zero texture_id",
                screen
            );
        }
    }

    #[test]
    fn test_gles2_batch_runs_across_screens() {
        let mut surface = spotirust_webos::WebOsSurface::headless();
        for &screen in &ScreenId::ALL {
            let st = UiState::demo_for_screen(screen);
            let cmds = build_ui_draw_list(&st);
            let stroke_rounded = cmds
                .iter()
                .filter(|c| matches!(c, DrawCmd::StrokeRect { radius, .. } if *radius >= 2.0))
                .count();
            surface.build_batch(&cmds);
            println!(
                "SCREEN {:?}: cmds={} rounded_strokes={} runs={} verts={} has_sdf={}",
                screen,
                cmds.len(),
                stroke_rounded,
                surface.last_batch_run_count(),
                surface.last_batch_vertex_count(),
                surface.last_batch_has_sdf_rect()
            );
            assert!(
                !surface.last_batch_has_sdf_rect(),
                "Screen {:?} must not emit SdfRect runs",
                screen
            );
            assert!(
                surface.last_batch_run_count() >= 1,
                "Screen {:?} must emit at least 1 GLES2 batch run (Solid + UberBatch + ClipPush/ClipPop)",
                screen
            );
        }
    }

    #[test]
    fn test_now_playing_no_duplicate_album_and_deep_list_visible_only() {
        let st = UiState::demo_for_screen(ScreenId::NowPlaying);
        let album = st.playback.track.as_ref().unwrap().album.name.clone();
        let album_upper = album.to_uppercase();
        let cmds = build_ui_draw_list(&st);

        // Default demo NowPlaying has context=None -> album shown once in top-left (y=34.0),
        // NOT duplicated at y=140.0 or y=264.0.
        let at_34 = cmds.iter().any(|c| match c {
            DrawCmd::Text { y, text, .. } => (*y - 34.0).abs() < 0.5 && text.contains(&album_upper),
            _ => false,
        });
        let at_140 = cmds.iter().any(|c| match c {
            DrawCmd::Text { y, text, .. } => (*y - 140.0).abs() < 0.5 && *text == album_upper,
            _ => false,
        });
        let at_264 = cmds.iter().any(|c| match c {
            DrawCmd::Text { y, text, .. } => {
                (*y - 264.0).abs() < 0.5 && (*text == album || *text == album_upper)
            }
            _ => false,
        });
        assert!(at_34, "Expected album in top-left header at y=34.0");
        assert!(!at_140, "Duplicate green eyebrow at y=140.0 must be suppressed when top header shows album");
        assert!(!at_264, "Duplicate album line at y=264.0 must be removed");

        // Deep-scroll O(visible_rows) check: 2500 tracks scrolled to index 1500
        let mut st_cd = UiState::demo_for_screen(ScreenId::CollectionDetail);
        let base_track = st.playback.track.unwrap();
        st_cd.collection_detail.tracks = vec![base_track; 2500];
        st_cd.focus = FocusZone::CollectionTrack(1500);
        st_cd.ensure_focus_visible();
        st_cd.scroll_y = st_cd.target_scroll_y;
        let cd_cmds = build_ui_draw_list(&st_cd);
        // Should emit only ~9 visible rows (<< 2500 rows)
        assert!(
            cd_cmds.len() < 300,
            "Deep 2500-track list should emit O(visible_rows) commands, got {}",
            cd_cmds.len()
        );
    }

    #[test]
    fn test_round3_now_playing_album_dedup_and_library_grid_bottom_cull() {
        // 1a. Playing from playlist with distinct title -> green album eyebrow IS shown at y=140.0
        let mut st = UiState::demo_for_screen(ScreenId::NowPlaying);
        let album = st.playback.track.as_ref().unwrap().album.name.clone();
        let album_upper = album.to_uppercase();
        st.playback.context = Some(spotirust_core::models::PlaybackContext {
            uri: "spotify:playlist:p1".to_string(),
            kind: ContentKind::Playlist,
            title: "Late Night Drive".to_string(),
        });
        let cmds_pl = build_ui_draw_list(&st);
        assert!(cmds_pl.iter().any(|c| matches!(
            c,
            DrawCmd::Text { y, text, .. } if (*y - 140.0).abs() < 0.5 && *text == album_upper
        )));

        // 1b. Playing with context = None (top-left falls back to album) -> eyebrow suppressed
        st.playback.context = None;
        let cmds_none = build_ui_draw_list(&st);
        assert!(!cmds_none.iter().any(|c| matches!(
            c,
            DrawCmd::Text { y, .. } if (*y - 140.0).abs() < 0.5
        )));

        // 1c. Playing from album whose context title == album_name -> eyebrow suppressed
        st.playback.context = Some(spotirust_core::models::PlaybackContext {
            uri: "spotify:album:a1".to_string(),
            kind: ContentKind::Album,
            title: album,
        });
        let cmds_al = build_ui_draw_list(&st);
        assert!(!cmds_al.iter().any(|c| matches!(
            c,
            DrawCmd::Text { y, .. } if (*y - 140.0).abs() < 0.5
        )));

        // 2. Library Grid row 2 at scroll_y = 0.0 (cy = 148 + 2*282 = 712.0 == limit_y) is culled
        let mut st_lib = UiState::demo_for_screen(ScreenId::Library);
        st_lib.library_tab = LibraryTab::Albums;
        let tmpl = st_lib.albums[0].clone();
        st_lib.albums = (0..15)
            .map(|i| {
                let mut a = tmpl.clone();
                a.name = format!("GridAlbumUnique{i}");
                a
            })
            .collect();
        st_lib.scroll_y = 0.0;
        st_lib.target_scroll_y = 0.0;
        let lib_cmds = build_ui_draw_list(&st_lib);
        // Row 2 starts at idx 10 -> none of GridAlbumUnique10..14 may emit any DrawCmds at cy >= 712.0
        assert!(!lib_cmds.iter().any(|c| matches!(
            c,
            DrawCmd::Rect { y, .. } | DrawCmd::Image { y, .. } if *y >= 712.0
        )));
    }

    #[test]
    fn test_now_playing_uses_gradient_backdrop_without_fullscreen_cover_image() {
        let mut st = UiState::demo_for_screen(ScreenId::NowPlaying);
        st.now_playing_palette = Some(([180, 60, 90], [60, 120, 180], [28, 16, 24]));
        let cmds = build_ui_draw_list(&st);
        // Must NOT emit full-screen zoomed DrawCmd::Image (w >= LOGICAL_WIDTH)
        assert!(
            !cmds.iter().any(|c| matches!(c, DrawCmd::Image { w, .. } if *w >= LOGICAL_WIDTH - 1.0)),
            "NowPlaying must not render a full-screen background cover DrawCmd::Image"
        );
        // Must emit multi-color GradientRect backdrop AND still render the album cover card
        assert!(cmds.iter().any(|c| matches!(c, DrawCmd::GradientRect { w, h, .. } if *w >= LOGICAL_WIDTH - 1.0 && *h >= LOGICAL_HEIGHT - 1.0)));
        assert!(cmds.iter().any(|c| matches!(c, DrawCmd::Image { w, .. } if *w > 200.0 && *w < 400.0)));
    }

    #[test]
    fn test_artist_detail_and_track_context_menu_render_cleanly() {
        let st_art = UiState::demo_for_screen(ScreenId::ArtistDetail);
        let art_cmds = build_ui_draw_list(&st_art);
        assert!(art_cmds.iter().any(|c| matches!(c, DrawCmd::ClipPush { .. })));
        assert!(art_cmds.iter().any(|c| matches!(c, DrawCmd::ClipPop)));
        assert!(art_cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == "Ethel Cain")));

        let mut st_menu = UiState::demo_for_screen(ScreenId::CollectionDetail);
        st_menu.focus = FocusZone::CollectionTrack(0);
        assert!(st_menu.open_track_menu());
        let mut dl_ru = DrawList::new();
        build_ui_draw_list_into_with_lang(&st_menu, Lang::Ru, &mut dl_ru);
        let menu_cmds = dl_ru.commands;
        let expected_play_next = strings(Lang::Ru).menu_play_next;
        assert!(menu_cmds.iter().any(|c| matches!(c, DrawCmd::Text { text, .. } if text == expected_play_next)));
    }
}
