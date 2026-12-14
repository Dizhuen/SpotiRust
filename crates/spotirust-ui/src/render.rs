//! SpotiRust TV — Flagship Living-Room TV Renderer (Official Spotify TV + Spotifast 2025).
//! Logical 1280×720 coordinate space (scaled 1.5× to 1920×1080 on LG webOS TV).

use crate::icon_atlas::IconId;
use crate::state::{
    FocusZone, LibraryTab, ScreenId, SearchFilter, UiState, KB_DIGITS, KB_ROWS_EN, KB_ROWS_RU,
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

const CONTENT_LEFT: f32 = RAIL_COLLAPSED_W + CONTENT_PAD_X; // 106.0
const CONTENT_W: f32 = CONTENT_RIGHT - CONTENT_LEFT; // 1142.0

/// Measures exact logical pixel advance width of `text` using the baked font atlas.
fn measure_text_width(text: &str, size: f32, bold: bool) -> f32 {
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
        ScreenId::NowPlaying | ScreenId::Lyrics => {
            let rgb = state
                .playback
                .track
                .as_ref()
                .map(|t| accent_from_str(&t.album.name))
                .unwrap_or([36, 136, 108]);
            push_ambient_wash(dl, 0.0, 0.0, LOGICAL_WIDTH, LOGICAL_HEIGHT * 0.78, rgb, 86);
            dl.push(DrawCmd::GradientRect {
                x: 0.0,
                y: LOGICAL_HEIGHT * 0.52,
                w: LOGICAL_WIDTH,
                h: LOGICAL_HEIGHT * 0.48,
                top_color: with_alpha(BG_CINEMA, 0),
                bottom_color: with_alpha(BG_CINEMA, 220),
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
        ScreenId::Home => render_home(state, dl),
        ScreenId::CollectionDetail => render_collection_detail(state, dl),
        ScreenId::NowPlaying => render_now_playing(state, s, dl),
        ScreenId::Lyrics => render_lyrics(state, s, dl),
        ScreenId::Queue => render_queue(state, s, dl),
        ScreenId::Library => render_library(state, s, dl),
        ScreenId::Search => render_search(state, s, dl),
        ScreenId::Devices => render_devices(state, s, lang, dl),
        ScreenId::Login => render_login(state, s, lang, dl),
        ScreenId::Radio => render_radio(state, s, dl),
        ScreenId::Jam => render_jam(state, s, dl),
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

    // Non-intrusive global status / offline / rate-limit toast
    render_status_banner(state, dl);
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

/// Crisp 3-bar emerald equalizer indicator (for Top Now Playing capsule & active track row).
fn push_equalizer_bars(dl: &mut DrawList, x: f32, bottom_y: f32, color: Rgba) {
    let heights = [9.0, 15.0, 11.0];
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
    } else {
        let lower = label.to_ascii_lowercase();
        if lower.contains("ready") || lower.contains("connected") || lower.contains("playing") {
            SPOTIFY_GREEN_BRIGHT
        } else if lower.contains("remote") {
            INFO_BLUE
        } else {
            WARN_AMBER
        }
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
    dl.push(DrawCmd::Text {
        x: x + 26.0,
        y: text_center_y(pill_y, pill_h, 13.0),
        size: 13.0,
        bold: false,
        color: TEXT_SECONDARY,
        text: label.to_string(),
        max_width: text_w + 6.0,
    });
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
        dl.push(DrawCmd::Text {
            x: start_x + ic_sz + 8.0,
            y: text_y,
            size: font_sz,
            bold: true,
            color: fg,
            text: label.to_string(),
            max_width: (w - 28.0 - ic_sz).max(20.0),
        });
    } else {
        dl.push(DrawCmd::Text {
            x: text_center_x(x + 8.0, w - 16.0, label, font_sz, true),
            y: text_y,
            size: font_sz,
            bold: true,
            color: fg,
            text: label.to_string(),
            max_width: (w - 16.0).max(20.0),
        });
    }
}

fn format_ms(ms: u32) -> String {
    let total_secs = ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{}:{:02}", mins, secs)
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

fn content_bottom_limit(_state: &UiState) -> f32 {
    LOGICAL_HEIGHT - 8.0
}

// ============================================================================
// Flagship Spotifast Vertical Track Table
// ============================================================================

fn render_track_table_header(dl: &mut DrawList, x: f32, y: f32, w: f32) {
    dl.push(DrawCmd::Text {
        x: x + 20.0,
        y,
        size: 12.0,
        bold: true,
        color: TEXT_MUTED,
        text: "#".to_string(),
        max_width: 30.0,
    });
    dl.push(DrawCmd::Text {
        x: x + 58.0,
        y,
        size: 12.0,
        bold: true,
        color: TEXT_MUTED,
        text: "TITLE".to_string(),
        max_width: 200.0,
    });
    dl.push(DrawCmd::Text {
        x: x + 566.0,
        y,
        size: 12.0,
        bold: true,
        color: TEXT_MUTED,
        text: "ALBUM".to_string(),
        max_width: 240.0,
    });
    dl.push(DrawCmd::Text {
        x: x + w - 58.0,
        y,
        size: 12.0,
        bold: true,
        color: TEXT_MUTED,
        text: "TIME".to_string(),
        max_width: 52.0,
    });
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
        let num_str = number.to_string();
        dl.push(DrawCmd::Text {
            x: text_center_x(x + 12.0, 32.0, &num_str, 14.0, false),
            y: text_center_y(y, h, 14.0),
            size: 14.0,
            bold: false,
            color: if focused { TEXT_PRIMARY } else { TEXT_MUTED },
            text: num_str,
            max_width: 32.0,
        });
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
    dl.push(DrawCmd::Text {
        x: x + 112.0,
        y: y + 8.0,
        size: 16.0,
        bold: true,
        color: if is_current {
            SPOTIFY_GREEN_BRIGHT
        } else {
            TEXT_PRIMARY
        },
        text: tr.name.clone(),
        max_width: 436.0,
    });
    dl.push(DrawCmd::Text {
        x: x + 112.0,
        y: y + 30.0,
        size: 13.0,
        bold: false,
        color: TEXT_SECONDARY,
        text: tr.artists_display(),
        max_width: 436.0,
    });

    // Col 4: Album name
    dl.push(DrawCmd::Text {
        x: x + 566.0,
        y: text_center_y(y, h, 14.0),
        size: 14.0,
        bold: false,
        color: [0x9A, 0x9A, 0xA4, 255],
        text: tr.album.name.clone(),
        max_width: (w - 644.0).max(160.0),
    });

    // Col 5: Right-aligned duration
    let dur = tr.duration_display();
    let dur_w = measure_text_width(&dur, 14.0, false);
    dl.push(DrawCmd::Text {
        x: x + w - 18.0 - dur_w,
        y: text_center_y(y, h, 14.0),
        size: 14.0,
        bold: false,
        color: TEXT_SECONDARY,
        text: dur,
        max_width: 60.0,
    });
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
        let initial = state
            .user
            .display_name
            .chars()
            .next()
            .unwrap_or('S')
            .to_ascii_uppercase()
            .to_string();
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
        dl.push(DrawCmd::Text {
            x: text_center_x(19.0, 38.0, &initial, 16.0, true),
            y: text_center_y(23.0, 38.0, 16.0),
            size: 16.0,
            bold: true,
            color: TEXT_PRIMARY,
            text: initial,
            max_width: 24.0,
        });
        if show_labels {
            dl.push(DrawCmd::Text {
                x: 68.0,
                y: text_center_y(23.0, 38.0, 16.0),
                size: 16.0,
                bold: true,
                color: TEXT_PRIMARY,
                text: state.user.display_name.clone(),
                max_width: rail_w - 82.0,
            });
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
            dl.push(DrawCmd::Text {
                x: 64.0,
                y: text_center_y(y, item_h, 15.5),
                size: 15.5,
                bold: is_active || is_focused,
                color: if is_active || is_focused {
                    TEXT_PRIMARY
                } else {
                    TEXT_SECONDARY
                },
                text: label.to_string(),
                max_width: rail_w - 78.0,
            });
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
    dl.push(DrawCmd::Text {
        x: x + 56.0,
        y: y + 10.0,
        size: 14.0,
        bold: true,
        color: TEXT_PRIMARY,
        text: track.name.clone(),
        max_width: 212.0,
    });
    dl.push(DrawCmd::Text {
        x: x + 56.0,
        y: y + 29.0,
        size: 12.0,
        bold: false,
        color: TEXT_SECONDARY,
        text: track.artists_display(),
        max_width: 212.0,
    });

    // Right: 3-bar emerald equalizer when playing, or subtle pause icon when paused
    if state.playback.is_playing {
        push_equalizer_bars(dl, x + w - 34.0, y + 34.0, SPOTIFY_GREEN_BRIGHT);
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
        (state.playback.progress_ms as f32 / track.duration_ms as f32).clamp(0.0, 1.0)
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

fn render_status_banner(state: &UiState, dl: &mut DrawList) {
    let (msg, accent) = if state.offline {
        ("No internet connection — offline mode", ERROR_RED)
    } else if state.rate_limit_until_ms > 0 {
        ("Spotify API rate-limited — retrying shortly", WARN_AMBER)
    } else if let Some(ref text) = state.status_message {
        if text.trim().is_empty() {
            return;
        }
        (text.as_str(), SPOTIFY_GREEN_BRIGHT)
    } else {
        return;
    };

    let w = (msg.chars().count() as f32 * 8.2 + 48.0).clamp(220.0, 580.0);
    let h = 36.0;
    let x = (LOGICAL_WIDTH - w) * 0.5;
    let y = 16.0;

    push_soft_shadow(dl, x, y, w, h, 18.0, 8.0, 140);
    dl.push(DrawCmd::Rect {
        x,
        y,
        w,
        h,
        radius: 18.0,
        color: SURFACE_GLASS,
    });
    dl.push(DrawCmd::StrokeRect {
        x,
        y,
        w,
        h,
        radius: 18.0,
        width: 1.0,
        color: accent,
    });
    dl.push(DrawCmd::Text {
        x: x + 22.0,
        y: y + 10.0,
        size: 14.0,
        bold: true,
        color: TEXT_PRIMARY,
        text: msg.to_string(),
        max_width: w - 40.0,
    });
}

// ============================================================================
// 1. HOME SCREEN — FLAGSHIP SPOTIFY TV
// ============================================================================

fn render_home(state: &UiState, dl: &mut DrawList) {
    dl.push(DrawCmd::Text {
        x: CONTENT_LEFT,
        y: 26.0,
        size: 34.0,
        bold: true,
        color: TEXT_PRIMARY,
        text: "Good evening".to_string(),
        max_width: 600.0,
    });

    let scroll = state.scroll_y;
    let limit_y = content_bottom_limit(state);

    // 2×4 Quick-Access Shortcut Grid (frosted elevated tiles, radius 8.0, soft shadows)
    let shortcuts = state.resolved_home_shortcuts();
    let tile_w = 275.0;
    let tile_h = 60.0;
    let gap_x = 14.0; // 4 * 275 + 3 * 14 = 1142px == CONTENT_W
    let gap_y = 14.0;
    let grid_top = 84.0 - scroll;

    for (idx, card) in shortcuts.iter().take(8).enumerate() {
        let col = idx % 4;
        let row = idx / 4;
        let tx = CONTENT_LEFT + col as f32 * (tile_w + gap_x);
        let focused = state.focus == FocusZone::HomeShortcut(idx);
        let ty = grid_top + row as f32 * (tile_h + gap_y) - if focused { 2.0 } else { 0.0 };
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
                &card.title,
                if card.image_url.is_empty() {
                    None
                } else {
                    Some(card.image_url.as_str())
                },
                false,
            );
        }

        let text_max_w = if focused { tile_w - 114.0 } else { tile_w - 78.0 };
        dl.push(DrawCmd::Text {
            x: tx + 72.0,
            y: text_center_y(ty, tile_h, 15.0),
            size: 15.0,
            bold: true,
            color: TEXT_PRIMARY,
            text: card.title.clone(),
            max_width: text_max_w,
        });

        if focused {
            push_focus_halo(dl, tx, ty, tile_w, tile_h, 8.0);
            push_play_fab(dl, tx + tile_w - 26.0, ty + tile_h * 0.5, 32.0, false);
        }
    }

    // 5-Column Horizontal Shelves (204x204 rounded covers + cinema shadows + floating Play FAB on focus)
    let shelves = state.resolved_home_shelves();
    let art_sz = 204.0;
    let shelf_gap = 30.5; // 5 * 204 + 4 * 30.5 = 1142px == CONTENT_W

    for (s_idx, (shelf_title, cards)) in shelves.iter().enumerate() {
        let shelf_y = 242.0 + s_idx as f32 * 306.0 - scroll;
        if shelf_y + 290.0 < 64.0 || shelf_y > limit_y {
            continue;
        }

        if shelf_y >= 64.0 && shelf_y + 24.0 < limit_y {
            dl.push(DrawCmd::Text {
                x: CONTENT_LEFT,
                y: shelf_y,
                size: 22.0,
                bold: true,
                color: TEXT_PRIMARY,
                text: shelf_title.clone(),
                max_width: CONTENT_W,
            });
        }

        let row_y = shelf_y + 36.0;
        if row_y + art_sz < 64.0 || row_y > limit_y {
            continue;
        }

        for (c_idx, card) in cards.iter().take(5).enumerate() {
            let focused = state.focus == FocusZone::HomeShelf(s_idx, c_idx);
            let lift = if focused { 4.0 } else { 0.0 };
            let extra = if focused { 4.0 } else { 0.0 };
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
                &card.title,
                if card.image_url.is_empty() {
                    None
                } else {
                    Some(card.image_url.as_str())
                },
                true,
            );

            if focused {
                push_focus_halo(dl, cx, cy, sz, sz, 10.0);
                // Floating Spotify green Play FAB in bottom-right corner of focused cover
                push_play_fab(dl, cx + sz - 28.0, cy + sz - 28.0, 42.0, false);
            }

            if row_y + art_sz + 26.0 < limit_y {
                dl.push(DrawCmd::Text {
                    x: CONTENT_LEFT + c_idx as f32 * (art_sz + shelf_gap),
                    y: row_y + art_sz + 11.0,
                    size: 16.0,
                    bold: true,
                    color: TEXT_PRIMARY,
                    text: card.title.clone(),
                    max_width: art_sz,
                });
            }
            if row_y + art_sz + 46.0 < limit_y {
                dl.push(DrawCmd::Text {
                    x: CONTENT_LEFT + c_idx as f32 * (art_sz + shelf_gap),
                    y: row_y + art_sz + 32.0,
                    size: 13.0,
                    bold: false,
                    color: TEXT_SECONDARY,
                    text: card.subtitle.clone(),
                    max_width: art_sz,
                });
            }
        }
    }
}

// ============================================================================
// 2. COLLECTION DETAIL SCREEN — FLAGSHIP SPOTIFAST ON TV
// ============================================================================

fn render_collection_detail(state: &UiState, dl: &mut DrawList) {
    let col = &state.collection_detail;
    let title = if col.title.is_empty() {
        "Playlist"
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
    let kind_label = match col.kind {
        ContentKind::Album => "ALBUM",
        ContentKind::Artist => "ARTIST",
        _ => "PLAYLIST",
    };
    dl.push(DrawCmd::Text {
        x: tx,
        y: top_y + 4.0,
        size: 12.0,
        bold: true,
        color: SPOTIFY_GREEN_BRIGHT,
        text: kind_label.to_string(),
        max_width: 240.0,
    });
    dl.push(DrawCmd::Text {
        x: tx,
        y: top_y + 24.0,
        size: 34.0,
        bold: true,
        color: TEXT_PRIMARY,
        text: title.to_string(),
        max_width: 640.0,
    });
    dl.push(DrawCmd::Text {
        x: tx,
        y: top_y + 66.0,
        size: 14.0,
        bold: false,
        color: TEXT_SECONDARY,
        text: if col.subtitle.is_empty() {
            format!("{} tracks", col.tracks.len())
        } else {
            col.subtitle.clone()
        },
        max_width: 600.0,
    });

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
    render_track_table_header(dl, CONTENT_LEFT, header_y, CONTENT_W);

    let list_top = header_y + 30.0;
    let limit_y = content_bottom_limit(state);

    if col.loading && col.tracks.is_empty() {
        dl.push(DrawCmd::Text {
            x: CONTENT_LEFT + 18.0,
            y: list_top + 20.0,
            size: 16.0,
            bold: false,
            color: TEXT_SECONDARY,
            text: "Loading tracks...".to_string(),
            max_width: 400.0,
        });
        return;
    }
    if col.tracks.is_empty() {
        dl.push(DrawCmd::Text {
            x: CONTENT_LEFT + 18.0,
            y: list_top + 20.0,
            size: 16.0,
            bold: false,
            color: TEXT_MUTED,
            text: "No tracks in this collection.".to_string(),
            max_width: 400.0,
        });
        return;
    }

    let playing_uri = state.playback.track.as_ref().map(|t| t.uri.as_str());
    let row_h = 54.0;
    for (idx, tr) in col.tracks.iter().enumerate() {
        let ry = list_top + idx as f32 * (row_h + 2.0) - state.scroll_y;
        if ry < list_top - 4.0 || ry > limit_y {
            continue;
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
}

// ============================================================================
// 3. FULL-SCREEN NOW PLAYING — CINEMA FLAGSHIP
// ============================================================================

fn render_now_playing(state: &UiState, s: &Strings, dl: &mut DrawList) {
    let (title, artist, album_name, img_url, duration_ms) =
        if let Some(tr) = state.playback.track.as_ref() {
            (
                tr.name.clone(),
                tr.artists_display(),
                tr.album.name.clone(),
                tr.album.best_image_url().map(|u| u.to_string()),
                tr.duration_ms,
            )
        } else {
            (
                "Nothing Playing".to_string(),
                "Choose something to play on your TV".to_string(),
                String::new(),
                None,
                0,
            )
        };

    // Top bar: PLAYING FROM <CONTEXT> left + frosted glass device pill right
    let playing_from = if let Some(ref ctx) = state.playback.context {
        format!("PLAYING FROM {}", ctx.title.to_ascii_uppercase())
    } else if !album_name.is_empty() {
        format!("PLAYING FROM {}", album_name.to_ascii_uppercase())
    } else {
        "NOW PLAYING".to_string()
    };
    dl.push(DrawCmd::Text {
        x: 96.0,
        y: 30.0,
        size: 13.0,
        bold: true,
        color: TEXT_SECONDARY,
        text: playing_from,
        max_width: 680.0,
    });
    if let Some(ref dev) = state.playback.device {
        let dw = (dev.name.chars().count() as f32 * 7.8 + 40.0).clamp(130.0, 290.0);
        let dx = 1184.0 - dw;
        push_glass_surface(dl, dx, 22.0, dw, 32.0, 16.0, SURFACE_GLASS, 26);
        dl.push(DrawCmd::Rect {
            x: dx + 13.0,
            y: 34.0,
            w: 8.0,
            h: 8.0,
            radius: 4.0,
            color: SPOTIFY_GREEN_BRIGHT,
        });
        dl.push(DrawCmd::Text {
            x: dx + 27.0,
            y: 30.0,
            size: 13.0,
            bold: false,
            color: TEXT_PRIMARY,
            text: dev.name.clone(),
            max_width: dw - 38.0,
        });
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
        accent_from_str(&album_name),
        &album_name,
        img_url.as_deref(),
        true,
    );

    // Right: crisp metadata hierarchy + audio quality badge + Up Next preview
    let info_x = 492.0;
    let info_w = 692.0;
    if !album_name.is_empty() {
        dl.push(DrawCmd::Text {
            x: info_x,
            y: 140.0,
            size: 13.0,
            bold: true,
            color: SPOTIFY_GREEN_BRIGHT,
            text: album_name.to_ascii_uppercase(),
            max_width: info_w,
        });
    }
    dl.push(DrawCmd::Text {
        x: info_x,
        y: 166.0,
        size: 40.0,
        bold: true,
        color: TEXT_PRIMARY,
        text: title,
        max_width: info_w,
    });
    dl.push(DrawCmd::Text {
        x: info_x,
        y: 222.0,
        size: 23.0,
        bold: false,
        color: [0xD4, 0xD4, 0xDC, 255],
        text: artist,
        max_width: info_w,
    });
    if !album_name.is_empty() {
        dl.push(DrawCmd::Text {
            x: info_x,
            y: 260.0,
            size: 16.0,
            bold: false,
            color: [0x8E, 0x8E, 0x98, 255],
            text: album_name,
            max_width: info_w,
        });
    }

    // Subtle frosted audio quality pill
    let quality = if state.audio_quality_badge.is_empty() {
        "320 kbps · Native TV Audio"
    } else {
        state.audio_quality_badge.as_str()
    };
    let qw = (measure_text_width(quality, 12.5, true) + 28.0).clamp(130.0, 320.0);
    push_glass_surface(dl, info_x, 306.0, qw, 28.0, 14.0, [255, 255, 255, 16], 24);
    dl.push(DrawCmd::Text {
        x: text_center_x(info_x, qw, quality, 12.5, true),
        y: text_center_y(306.0, 28.0, 12.5),
        size: 12.5,
        bold: true,
        color: TEXT_SECONDARY,
        text: quality.to_string(),
        max_width: qw - 16.0,
    });

    // Clean "UP NEXT" preview line
    if let Some(next_tr) = state.queue_up_next.first() {
        dl.push(DrawCmd::Text {
            x: info_x,
            y: 364.0,
            size: 12.0,
            bold: true,
            color: TEXT_MUTED,
            text: "UP NEXT".to_string(),
            max_width: 120.0,
        });
        dl.push(DrawCmd::Text {
            x: info_x,
            y: 384.0,
            size: 15.0,
            bold: false,
            color: TEXT_SECONDARY,
            text: format!("{} — {}", next_tr.name, next_tr.artists_display()),
            max_width: info_w,
        });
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
        (state.playback.progress_ms as f32 / duration_ms as f32).clamp(0.0, 1.0)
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
    dl.push(DrawCmd::Text {
        x: bar_x,
        y: bar_y + 16.0,
        size: 14.0,
        bold: false,
        color: TEXT_SECONDARY,
        text: format_ms(state.playback.progress_ms),
        max_width: 80.0,
    });
    if scrub_focused {
        let hint = "LEFT -10s  ·  RIGHT +10s";
        dl.push(DrawCmd::Text {
            x: text_center_x(bar_x, bar_w, hint, 13.0, true),
            y: bar_y + 16.0,
            size: 13.0,
            bold: true,
            color: SPOTIFY_GREEN_BRIGHT,
            text: hint.to_string(),
            max_width: 260.0,
        });
    }
    let dur_str = format_ms(duration_ms);
    let dur_w = measure_text_width(&dur_str, 14.0, false);
    dl.push(DrawCmd::Text {
        x: bar_x + bar_w - dur_w,
        y: bar_y + 16.0,
        size: 14.0,
        bold: false,
        color: TEXT_SECONDARY,
        text: dur_str,
        max_width: 64.0,
    });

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
        if is_liked { "Liked" } else { "Like" },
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
        "Shuffle",
    );
    render_np_icon_btn(
        dl,
        548.0,
        cy,
        50.0,
        IconId::Prev,
        TEXT_PRIMARY,
        state.focus == FocusZone::NowPlayingTransport(1),
        "Previous",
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
        "Next",
    );
    render_np_icon_btn(
        dl,
        814.0,
        cy,
        48.0,
        IconId::Repeat,
        if state.playback.repeat != RepeatMode::Off {
            SPOTIFY_GREEN_BRIGHT
        } else {
            TEXT_SECONDARY
        },
        state.focus == FocusZone::NowPlayingTransport(4),
        "Repeat",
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
        (ERROR_RED, "Like"),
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
        dl.push(DrawCmd::Text {
            x: hx + 14.0,
            y: text_center_y(hy_row, hy_h, 12.5),
            size: 12.5,
            bold: false,
            color: TEXT_MUTED,
            text: label.to_string(),
            max_width: lw + 12.0,
        });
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
        dl.push(DrawCmd::Text {
            x: cx - lw * 0.5,
            y: cy + dia * 0.5 + 8.0,
            size: 12.5,
            bold: true,
            color: TEXT_PRIMARY,
            text: label.to_string(),
            max_width: 140.0,
        });
    }
}

// ============================================================================
// 4. LYRICS SCREEN — FULLSCREEN SYNCED LYRICS
// ============================================================================

fn render_lyrics(state: &UiState, s: &Strings, dl: &mut DrawList) {
    let (title, artist, album_name, img_url, duration_ms) =
        if let Some(tr) = state.playback.track.as_ref() {
            (
                tr.name.clone(),
                tr.artists_display(),
                tr.album.name.clone(),
                tr.album.best_image_url().map(|u| u.to_string()),
                tr.duration_ms,
            )
        } else {
            (s.lyrics_title.to_string(), String::new(), String::new(), None, 0)
        };

    let left_x = 76.0;
    push_cover_art(
        dl,
        left_x,
        104.0,
        252.0,
        252.0,
        12.0,
        accent_from_str(&album_name),
        &album_name,
        img_url.as_deref(),
        true,
    );
    dl.push(DrawCmd::Text {
        x: left_x,
        y: 378.0,
        size: 22.0,
        bold: true,
        color: TEXT_PRIMARY,
        text: title,
        max_width: 280.0,
    });
    dl.push(DrawCmd::Text {
        x: left_x,
        y: 412.0,
        size: 15.5,
        bold: false,
        color: TEXT_SECONDARY,
        text: artist,
        max_width: 280.0,
    });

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
        (state.playback.progress_ms as f32 / duration_ms as f32).clamp(0.0, 1.0)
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
    dl.push(DrawCmd::Text {
        x: left_x,
        y: pb_y + 12.0,
        size: 13.0,
        bold: false,
        color: TEXT_SECONDARY,
        text: format!(
            "{} / {}",
            format_ms(state.playback.progress_ms),
            format_ms(duration_ms)
        ),
        max_width: 252.0,
    });

    let lx = 416.0;
    let lw = if state.lyrics_auto_sync { 800.0 } else { 584.0 };
    dl.push(DrawCmd::Text {
        x: lx,
        y: 32.0,
        size: 13.0,
        bold: true,
        color: SPOTIFY_GREEN_BRIGHT,
        text: s.lyrics_title.to_ascii_uppercase(),
        max_width: 240.0,
    });

    if state.lyrics.instrumental {
        dl.push(DrawCmd::Text {
            x: lx,
            y: 280.0,
            size: 28.0,
            bold: true,
            color: TEXT_SECONDARY,
            text: s.lyrics_instrumental.to_string(),
            max_width: lw,
        });
        return;
    }
    if state.lyrics.lines.is_empty() {
        dl.push(DrawCmd::Text {
            x: lx,
            y: 280.0,
            size: 24.0,
            bold: true,
            color: TEXT_MUTED,
            text: s.lyrics_unavailable.to_string(),
            max_width: lw,
        });
        return;
    }

    let active_idx = state
        .lyrics
        .lines
        .iter()
        .enumerate()
        .rev()
        .find(|(_, l)| l.start_ms.map(|ms| ms <= state.playback.progress_ms).unwrap_or(false))
        .map(|(i, _)| i);
    let focused_idx = match state.focus {
        FocusZone::LyricsLine(i) => Some(i),
        _ => None,
    };

    for (idx, line) in state.lyrics.lines.iter().enumerate() {
        let ly = 108.0 + idx as f32 * 64.0 - state.scroll_y;
        if ly < 64.0 || ly > LOGICAL_HEIGHT - 56.0 {
            continue;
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
        dl.push(DrawCmd::Text {
            x: lx,
            y: if is_focused { text_center_y(ly - 10.0, 50.0, fsz) } else { ly },
            size: fsz,
            bold: true,
            color: if is_active || is_focused {
                TEXT_PRIMARY
            } else {
                with_alpha(TEXT_PRIMARY, 110)
            },
            text: line.text.clone(),
            max_width: lw - 12.0,
        });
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

fn render_queue(state: &UiState, s: &Strings, dl: &mut DrawList) {
    dl.push(DrawCmd::Text {
        x: CONTENT_LEFT,
        y: 26.0,
        size: 34.0,
        bold: true,
        color: TEXT_PRIMARY,
        text: s.nav_queue.to_string(),
        max_width: 400.0,
    });

    dl.push(DrawCmd::Text {
        x: CONTENT_LEFT,
        y: 82.0,
        size: 13.0,
        bold: true,
        color: SPOTIFY_GREEN_BRIGHT,
        text: s.queue_now_playing.to_ascii_uppercase(),
        max_width: 240.0,
    });
    if let Some(tr) = state.playback.track.as_ref() {
        render_spotifast_track_row(dl, CONTENT_LEFT, 106.0, CONTENT_W, 54.0, 1, tr, false, true);
    }

    dl.push(DrawCmd::Text {
        x: CONTENT_LEFT,
        y: 180.0,
        size: 13.0,
        bold: true,
        color: TEXT_SECONDARY,
        text: s.queue_up_next.to_ascii_uppercase(),
        max_width: 240.0,
    });
    render_track_table_header(dl, CONTENT_LEFT, 206.0, CONTENT_W);

    let list_top = 236.0;
    let limit_y = content_bottom_limit(state);

    if state.queue_up_next.is_empty() {
        dl.push(DrawCmd::Text {
            x: CONTENT_LEFT + 18.0,
            y: list_top + 20.0,
            size: 16.0,
            bold: false,
            color: TEXT_MUTED,
            text: s.queue_empty.to_string(),
            max_width: 400.0,
        });
        return;
    }

    let row_h = 54.0;
    for (idx, tr) in state.queue_up_next.iter().enumerate() {
        let ry = list_top + idx as f32 * (row_h + 2.0) - state.scroll_y;
        if ry < list_top - 4.0 || ry > limit_y {
            continue;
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
}

// ============================================================================
// 6. LIBRARY SCREEN — CLEAN TABS + SPOTIFAST LIKED SONGS TABLE + 5-COL GRIDS
// ============================================================================

fn render_library(state: &UiState, s: &Strings, dl: &mut DrawList) {
    dl.push(DrawCmd::Text {
        x: CONTENT_LEFT,
        y: 26.0,
        size: 34.0,
        bold: true,
        color: TEXT_PRIMARY,
        text: s.library_title.to_string(),
        max_width: 400.0,
    });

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

        dl.push(DrawCmd::Text {
            x: text_center_x(tx, tw, label, 15.5, bold),
            y: text_center_y(tab_y, tab_h, 15.5),
            size: 15.5,
            bold,
            color: if focused {
                TEXT_PRIMARY
            } else if active {
                SPOTIFY_GREEN_BRIGHT
            } else {
                TEXT_SECONDARY
            },
            text: label.to_string(),
            max_width: tw - 16.0,
        });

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
        render_track_table_header(dl, CONTENT_LEFT, 142.0, CONTENT_W);
        let list_top = 172.0;
        if state.liked_tracks.is_empty() {
            dl.push(DrawCmd::Text {
                x: CONTENT_LEFT + 18.0,
                y: list_top + 20.0,
                size: 16.0,
                bold: false,
                color: TEXT_MUTED,
                text: s.library_empty.to_string(),
                max_width: 400.0,
            });
            return;
        }
        let playing_uri = state.playback.track.as_ref().map(|t| t.uri.as_str());
        let row_h = 54.0;
        for (idx, tr) in state.liked_tracks.iter().enumerate() {
            let ry = list_top + idx as f32 * (row_h + 2.0) - state.scroll_y;
            if ry < list_top - 4.0 || ry > limit_y {
                continue;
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
        return;
    }

    // Playlists / Albums / Artists / Podcasts: clean isolated 5-column rounded artwork grid
    // On Playlists tab, card 0 is the dedicated Liked Songs hero card followed by user playlists.
    let cards: Vec<(String, String, Option<String>, bool)> = match state.library_tab {
        LibraryTab::Playlists => {
            let mut out = Vec::with_capacity(1 + state.playlists.len());
            out.push((
                s.library_liked_songs.to_string(),
                format!("{} {}", state.liked_tracks.len(), s.detail_tracks_count),
                None,
                true,
            ));
            for p in &state.playlists {
                out.push((
                    p.name.clone(),
                    format!("{} {}", p.total_tracks, s.detail_tracks_count),
                    p.best_image_url().map(|u| u.to_string()),
                    false,
                ));
            }
            out
        }
        LibraryTab::Albums => state
            .albums
            .iter()
            .map(|a| {
                (
                    a.name.clone(),
                    a.year().unwrap_or("Album").to_string(),
                    a.best_image_url().map(|u| u.to_string()),
                    false,
                )
            })
            .collect(),
        LibraryTab::Artists => state
            .artists
            .iter()
            .map(|a| (a.name.clone(), s.library_artists.to_string(), None, false))
            .collect(),
        LibraryTab::Podcasts => state
            .shows
            .iter()
            .map(|sh| {
                (
                    sh.name.clone(),
                    sh.publisher.clone(),
                    sh.best_image_url().map(|u| u.to_string()),
                    false,
                )
            })
            .collect(),
        LibraryTab::LikedSongs => Vec::new(),
    };

    let body_top = 148.0;
    if cards.is_empty() {
        dl.push(DrawCmd::Text {
            x: CONTENT_LEFT,
            y: body_top + 20.0,
            size: 16.0,
            bold: false,
            color: TEXT_MUTED,
            text: s.library_empty.to_string(),
            max_width: 400.0,
        });
        return;
    }

    let art_sz = 204.0;
    let gap_x = 30.5;
    let row_step = 282.0;
    let is_artist = state.library_tab == LibraryTab::Artists;

    for (idx, (title, subtitle, img_url, is_liked_hero)) in cards.iter().enumerate() {
        let col = idx % 5;
        let row = idx / 5;
        let focused = state.focus == FocusZone::LibraryItem(idx);
        let lift = if focused { 4.0 } else { 0.0 };
        let extra = if focused { 4.0 } else { 0.0 };
        let sz = art_sz + extra;
        let cx = CONTENT_LEFT + col as f32 * (art_sz + gap_x) - extra * 0.5;
        let cy = body_top + row as f32 * row_step - state.scroll_y - lift;
        if cy + sz < body_top - 4.0 || cy > limit_y {
            continue;
        }
        let rad = if is_artist { sz * 0.5 } else { 10.0 };

        if *is_liked_hero {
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
                img_url.as_deref(),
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
            dl.push(DrawCmd::Text {
                x: base_x,
                y: base_y + art_sz + 11.0,
                size: 16.0,
                bold: true,
                color: TEXT_PRIMARY,
                text: title.clone(),
                max_width: art_sz,
            });
        }
        if base_y + art_sz + 46.0 < limit_y {
            dl.push(DrawCmd::Text {
                x: base_x,
                y: base_y + art_sz + 32.0,
                size: 13.0,
                bold: false,
                color: TEXT_SECONDARY,
                text: subtitle.clone(),
                max_width: art_sz,
            });
        }
    }
}

// ============================================================================
// 7. SEARCH SCREEN — FROSTED KEYBOARD + SPOTIFAST RESULTS
// ============================================================================

fn render_search(state: &UiState, s: &Strings, dl: &mut DrawList) {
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
    let (query_text, query_color) = if state.search_query.is_empty() {
        (s.search_placeholder.to_string(), TEXT_MUTED)
    } else {
        (format!("{}|", state.search_query), TEXT_PRIMARY)
    };
    dl.push(DrawCmd::Text {
        x: box_x + 48.0,
        y: box_y + 14.0,
        size: 17.0,
        bold: !state.search_query.is_empty(),
        color: query_color,
        text: query_text,
        max_width: box_w - 68.0,
    });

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
    let act_labels = ["SPACE", "DEL", "CLR", "GO"];
    for (c, &lbl) in act_labels.iter().enumerate() {
        let kx = kb_x + c as f32 * (act_w + act_gap);
        let focused = state.focus == FocusZone::SearchKey(5, c);
        render_kb_key(dl, kx, act_y, act_w, 44.0, lbl, focused, c == 3);
    }

    // Right column: Filter pills + Spotifast vertical result rows
    let res_x = CONTENT_LEFT + 454.0;
    let res_w = CONTENT_RIGHT - res_x;

    let filter_labels: [(SearchFilter, &str); 5] = [
        (SearchFilter::All, "All"),
        (SearchFilter::Tracks, "Tracks"),
        (SearchFilter::Playlists, "Playlists"),
        (SearchFilter::Albums, "Albums"),
        (SearchFilter::Artists, "Artists"),
    ];
    let mut fx = res_x;
    for (i, &(filt, lbl)) in filter_labels.iter().enumerate() {
        let active = state.search_filter == filt;
        let focused = state.focus == FocusZone::SearchFilter(i);
        let fw = (measure_text_width(lbl, 14.0, true) + 34.0).clamp(62.0, 140.0);
        push_pill_button(dl, fx, 94.0, fw, 34.0, lbl, None, active, focused);
        fx += fw + 10.0;
    }

    let items = state.resolved_search_items();
    let list_top = 144.0;
    let limit_y = content_bottom_limit(state);

    if items.is_empty() {
        let msg = if state.search_pending {
            "Searching..."
        } else if state.search_query.trim().is_empty() {
            "Type with the keyboard on the left to search"
        } else {
            s.search_no_results
        };
        dl.push(DrawCmd::Text {
            x: res_x + 8.0,
            y: list_top + 20.0,
            size: 16.0,
            bold: false,
            color: TEXT_MUTED,
            text: msg.to_string(),
            max_width: res_w - 16.0,
        });
        return;
    }

    let row_h = 56.0;
    for (idx, item) in items.iter().enumerate() {
        let ry = list_top + idx as f32 * (row_h + 2.0) - state.scroll_y;
        if ry < list_top - 4.0 || ry > limit_y {
            continue;
        }
        let focused = state.focus == FocusZone::SearchResult(idx);
        if focused {
            push_glass_surface(dl, res_x, ry, res_w, row_h, 8.0, [255, 255, 255, 24], 38);
            push_focus_halo(dl, res_x, ry, res_w, row_h, 8.0);
        }

        let art_r = if item.kind == ContentKind::Artist {
            21.0
        } else {
            6.0
        };
        push_cover_art(
            dl,
            res_x + 10.0,
            ry + 7.0,
            42.0,
            42.0,
            art_r,
            accent_from_str(&item.title),
            &item.title,
            if item.image_url.is_empty() {
                None
            } else {
                Some(item.image_url.as_str())
            },
            false,
        );

        dl.push(DrawCmd::Text {
            x: res_x + 64.0,
            y: ry + 9.0,
            size: 15.5,
            bold: true,
            color: TEXT_PRIMARY,
            text: item.title.clone(),
            max_width: res_w - 144.0,
        });
        dl.push(DrawCmd::Text {
            x: res_x + 64.0,
            y: ry + 31.0,
            size: 13.0,
            bold: false,
            color: TEXT_SECONDARY,
            text: item.subtitle.clone(),
            max_width: res_w - 144.0,
        });
        if !item.right_meta.is_empty() {
            dl.push(DrawCmd::Text {
                x: res_x + res_w - 60.0,
                y: ry + 20.0,
                size: 13.5,
                bold: false,
                color: TEXT_SECONDARY,
                text: item.right_meta.clone(),
                max_width: 52.0,
            });
        }
    }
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
    dl.push(DrawCmd::Text {
        x: text_center_x(x, w, label, font_sz, true),
        y: text_center_y(y, h, font_sz),
        size: font_sz,
        bold: true,
        color: fg,
        text: label.to_string(),
        max_width: w - 8.0,
    });
}

// ============================================================================
// 8. DEVICES & SETTINGS SCREEN
// ============================================================================

fn render_devices(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    dl.push(DrawCmd::Text {
        x: CONTENT_LEFT,
        y: 26.0,
        size: 34.0,
        bold: true,
        color: TEXT_PRIMARY,
        text: s.devices_title.to_string(),
        max_width: 600.0,
    });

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
    dl.push(DrawCmd::Text {
        x: CONTENT_LEFT + 86.0,
        y: tv_y + 20.0,
        size: 20.0,
        bold: true,
        color: TEXT_PRIMARY,
        text: "LG webOS TV (Native Player)".to_string(),
        max_width: 620.0,
    });
    let sub = if state.audio_quality_badge.is_empty() {
        state.connection_status.clone()
    } else {
        format!("{} · {}", state.connection_status, state.audio_quality_badge)
    };
    dl.push(DrawCmd::Text {
        x: CONTENT_LEFT + 86.0,
        y: tv_y + 50.0,
        size: 14.0,
        bold: false,
        color: TEXT_SECONDARY,
        text: sub,
        max_width: 680.0,
    });
    dl.push(DrawCmd::Text {
        x: CONTENT_RIGHT - 134.0,
        y: tv_y + 36.0,
        size: 13.5,
        bold: true,
        color: SPOTIFY_GREEN_BRIGHT,
        text: s.devices_current.to_string(),
        max_width: 120.0,
    });

    dl.push(DrawCmd::Text {
        x: CONTENT_LEFT,
        y: 204.0,
        size: 15.0,
        bold: true,
        color: TEXT_SECONDARY,
        text: s.devices_select_hint.to_string(),
        max_width: CONTENT_W,
    });

    if state.devices.is_empty() {
        dl.push(DrawCmd::Text {
            x: CONTENT_LEFT,
            y: 242.0,
            size: 15.5,
            bold: false,
            color: TEXT_MUTED,
            text: s.devices_none.to_string(),
            max_width: CONTENT_W,
        });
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
            dl.push(DrawCmd::Text {
                x: CONTENT_LEFT + 58.0,
                y: ry + 10.0,
                size: 16.5,
                bold: true,
                color: if dev.is_active {
                    SPOTIFY_GREEN_BRIGHT
                } else {
                    TEXT_PRIMARY
                },
                text: dev.name.clone(),
                max_width: 680.0,
            });
            dl.push(DrawCmd::Text {
                x: CONTENT_LEFT + 58.0,
                y: ry + 33.0,
                size: 13.0,
                bold: false,
                color: TEXT_SECONDARY,
                text: format!("{} · Volume {}%", dev.kind, dev.volume_percent),
                max_width: 520.0,
            });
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
    push_pill_button(
        dl,
        CONTENT_LEFT + 208.0,
        foot_y,
        158.0,
        46.0,
        "Log Out",
        Some(IconId::Back),
        false,
        state.focus == FocusZone::DeviceFooter(1),
    );
}

// ============================================================================
// 9. LOGIN SCREEN — FLAGSHIP 2-COLUMN QR PAIRING
// ============================================================================

fn render_login(state: &UiState, s: &Strings, lang: Lang, dl: &mut DrawList) {
    let left_x = 104.0;

    push_play_fab(dl, left_x + 24.0, 112.0, 48.0, false);
    dl.push(DrawCmd::Text {
        x: left_x + 64.0,
        y: 94.0,
        size: 36.0,
        bold: true,
        color: TEXT_PRIMARY,
        text: "SpotiRust TV".to_string(),
        max_width: 460.0,
    });

    dl.push(DrawCmd::Text {
        x: left_x,
        y: 172.0,
        size: 26.0,
        bold: true,
        color: TEXT_PRIMARY,
        text: s.auth_title.to_string(),
        max_width: 540.0,
    });
    dl.push(DrawCmd::Text {
        x: left_x,
        y: 214.0,
        size: 16.0,
        bold: false,
        color: TEXT_SECONDARY,
        text: s.auth_scan_qr.to_string(),
        max_width: 540.0,
    });

    let steps = [
        ("1", "Scan the QR code with your phone camera"),
        ("2", "Sign in to Spotify — your TV connects automatically"),
    ];
    for (i, &(num, text)) in steps.iter().enumerate() {
        let sy = 278.0 + i as f32 * 58.0;
        push_glass_surface(dl, left_x, sy, 34.0, 34.0, 17.0, SPOTIFY_GREEN_DIM, 22);
        dl.push(DrawCmd::Text {
            x: left_x + 12.0,
            y: sy + 8.0,
            size: 15.0,
            bold: true,
            color: SPOTIFY_GREEN_BRIGHT,
            text: num.to_string(),
            max_width: 20.0,
        });
        dl.push(DrawCmd::Text {
            x: left_x + 48.0,
            y: sy + 7.0,
            size: 16.0,
            bold: false,
            color: TEXT_PRIMARY,
            text: text.to_string(),
            max_width: 500.0,
        });
    }

    let url_display = if !state.login_pairing_url.is_empty() {
        state.login_pairing_url.as_str()
    } else if !state.login_auth_url.is_empty() {
        state.login_auth_url.as_str()
    } else {
        "Starting local pairing server..."
    };
    push_glass_surface(dl, left_x, 418.0, 520.0, 48.0, 10.0, SURFACE, 26);
    dl.push(DrawCmd::Text {
        x: left_x + 16.0,
        y: 434.0,
        size: 14.5,
        bold: true,
        color: SPOTIFY_GREEN_BRIGHT,
        text: url_display.to_string(),
        max_width: 488.0,
    });

    push_pill_button(
        dl,
        left_x,
        504.0,
        182.0,
        46.0,
        "Refresh QR",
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
    if let Ok(qr) = QrCode::encode(qr_payload) {
        let mut modules = Vec::with_capacity(qr.size * qr.size);
        for y in 0..qr.size {
            for x in 0..qr.size {
                modules.push(qr.get(x, y));
            }
        }
        dl.push(DrawCmd::QrMatrix {
            x: qr_card_x + 26.0,
            y: qr_card_y + 26.0,
            size: qr_card_sz - 52.0,
            modules_side: qr.size,
            modules,
        });
    }

    dl.push(DrawCmd::Text {
        x: qr_card_x + 8.0,
        y: qr_card_y + qr_card_sz + 24.0,
        size: 15.0,
        bold: false,
        color: TEXT_SECONDARY,
        text: s.auth_waiting.to_string(),
        max_width: qr_card_sz,
    });
}

// ============================================================================
// 10. RADIO SCREEN & 11. JAM SCREEN
// ============================================================================

fn render_radio(state: &UiState, s: &Strings, dl: &mut DrawList) {
    let title = if state.radio.title.is_empty() {
        s.nav_radio.to_string()
    } else {
        state.radio.title.clone()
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
        accent_from_str(&title),
        &title,
        seed_img,
        true,
    );
    let tx = CONTENT_LEFT + 154.0;
    dl.push(DrawCmd::Text {
        x: tx,
        y: top_y + 6.0,
        size: 12.0,
        bold: true,
        color: SPOTIFY_GREEN_BRIGHT,
        text: "RADIO".to_string(),
        max_width: 200.0,
    });
    dl.push(DrawCmd::Text {
        x: tx,
        y: top_y + 26.0,
        size: 30.0,
        bold: true,
        color: TEXT_PRIMARY,
        text: title,
        max_width: 640.0,
    });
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
        "Queue All",
        Some(IconId::Queue),
        false,
        state.focus == FocusZone::RadioAction(1),
    );

    render_track_table_header(dl, CONTENT_LEFT, 180.0, CONTENT_W);
    let list_top = 210.0;
    let limit_y = content_bottom_limit(state);
    let row_h = 54.0;
    for (idx, tr) in state.radio.tracks.iter().enumerate() {
        let ry = list_top + idx as f32 * (row_h + 2.0) - state.scroll_y;
        if ry < list_top - 4.0 || ry > limit_y {
            continue;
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
}

fn render_jam(state: &UiState, s: &Strings, dl: &mut DrawList) {
    dl.push(DrawCmd::Text {
        x: CONTENT_LEFT,
        y: 26.0,
        size: 34.0,
        bold: true,
        color: TEXT_PRIMARY,
        text: s.nav_jam.to_string(),
        max_width: 400.0,
    });

    dl.push(DrawCmd::Text {
        x: CONTENT_LEFT,
        y: 96.0,
        size: 24.0,
        bold: true,
        color: TEXT_PRIMARY,
        text: if state.jam.host_name.is_empty() {
            "Spotify Jam".to_string()
        } else {
            format!("{}'s Jam", state.jam.host_name)
        },
        max_width: 560.0,
    });
    dl.push(DrawCmd::Text {
        x: CONTENT_LEFT,
        y: 132.0,
        size: 15.5,
        bold: false,
        color: TEXT_SECONDARY,
        text: s.jam_scan_qr.to_string(),
        max_width: 560.0,
    });

    dl.push(DrawCmd::Text {
        x: CONTENT_LEFT,
        y: 190.0,
        size: 14.0,
        bold: true,
        color: SPOTIFY_GREEN_BRIGHT,
        text: format!("{} ({})", s.jam_guests, state.jam.guests.len()),
        max_width: 300.0,
    });
    for (i, g) in state.jam.guests.iter().take(4).enumerate() {
        let gy = 222.0 + i as f32 * 50.0;
        push_glass_surface(dl, CONTENT_LEFT, gy, 440.0, 42.0, 8.0, SURFACE, 18);
        dl.push(DrawCmd::Text {
            x: CONTENT_LEFT + 16.0,
            y: gy + 12.0,
            size: 15.0,
            bold: g.is_host,
            color: TEXT_PRIMARY,
            text: if g.is_host {
                format!("{} (Host)", g.display_name)
            } else {
                g.display_name.clone()
            },
            max_width: 400.0,
        });
    }

    push_pill_button(
        dl,
        CONTENT_LEFT,
        488.0,
        136.0,
        44.0,
        "Back",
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
    if let Ok(qr) = QrCode::encode(url) {
        let mut modules = Vec::with_capacity(qr.size * qr.size);
        for y in 0..qr.size {
            for x in 0..qr.size {
                modules.push(qr.get(x, y));
            }
        }
        dl.push(DrawCmd::QrMatrix {
            x: qr_x + 24.0,
            y: qr_y + 24.0,
            size: qr_sz - 48.0,
            modules_side: qr.size,
            modules,
        });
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
}
