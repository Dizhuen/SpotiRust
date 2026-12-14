//! SpotiRust TV — Flagship Obsidian Cinema palette & 1280×720 logical metrics
//! (scaled 1.5× to native 1920×1080 on LG webOS TV).

pub type Rgba = [u8; 4];

// Logical 16:9 canvas (scaled 1.5x to 1920x1080)
pub const LOGICAL_WIDTH: f32 = 1280.0;
pub const LOGICAL_HEIGHT: f32 = 720.0;

// Official Spotify TV Collapsible Left Icon Rail
pub const RAIL_COLLAPSED_W: f32 = 76.0;
pub const RAIL_EXPANDED_W: f32 = 216.0;
pub const CONTENT_PAD_X: f32 = 30.0;
pub const CONTENT_RIGHT: f32 = 1248.0;

// Official Spotify TV Top-Right Frosted Now-Playing Glass Capsule
pub const TOP_NP_PILL_W: f32 = 322.0;
pub const TOP_NP_PILL_H: f32 = 54.0;
pub const TOP_NP_PILL_X: f32 = CONTENT_RIGHT - TOP_NP_PILL_W; // 926.0
pub const TOP_NP_PILL_Y: f32 = 18.0;

// Lyrics right-side Sync button (shown when user manually scrolls lyrics)
pub const LYRICS_SYNC_BTN_W: f32 = 224.0;
pub const LYRICS_SYNC_BTN_H: f32 = 46.0;
pub const LYRICS_SYNC_BTN_X: f32 = LOGICAL_WIDTH - LYRICS_SYNC_BTN_W - 32.0; // 1024.0
pub const LYRICS_SYNC_BTN_Y: f32 = 330.0;

// Deep Obsidian Cinema Palette (Flagship TV 2025)
pub const BG_BASE: Rgba = [0x0E, 0x0E, 0x10, 255]; // #0E0E10 deep obsidian canvas
pub const BG_CINEMA: Rgba = [0x0A, 0x0B, 0x0E, 255]; // #0A0B0E Now Playing cinema floor
pub const BG_RAIL: Rgba = [0x08, 0x09, 0x0C, 255]; // #08090C obsidian left rail
pub const SURFACE: Rgba = [0x16, 0x17, 0x1B, 255]; // #16171B elevated surface
pub const SURFACE_TILE: Rgba = [0x1B, 0x1C, 0x21, 255]; // #1B1C21 frosted quick-access tile
pub const SURFACE_FOCUSED: Rgba = [0x26, 0x28, 0x2F, 255]; // #26282F lifted focused surface
pub const SURFACE_RAISED: Rgba = [0x2C, 0x2E, 0x36, 255]; // #2C2E36 raised pill / key
pub const SURFACE_GLASS: Rgba = [0x18, 0x19, 0x1E, 236]; // frosted glass overlay

pub const BORDER_FAINT: Rgba = [0xFF, 0xFF, 0xFF, 16]; // rgba(255,255,255,0.06) hairline
pub const BORDER_SUBTLE: Rgba = [0xFF, 0xFF, 0xFF, 30]; // rgba(255,255,255,0.12) glass rim

// Official Spotify Emerald Accent
pub const SPOTIFY_GREEN: Rgba = [0x1D, 0xB9, 0x54, 255]; // #1DB954
pub const SPOTIFY_GREEN_BRIGHT: Rgba = [0x1E, 0xD7, 0x60, 255]; // #1ED760
pub const SPOTIFY_GREEN_DIM: Rgba = [0x1E, 0xD7, 0x60, 32];
pub const ON_GREEN: Rgba = [0x05, 0x0B, 0x07, 255];

// Typography
pub const TEXT_PRIMARY: Rgba = [0xFF, 0xFF, 0xFF, 255]; // #FFFFFF
pub const TEXT_SECONDARY: Rgba = [0xA7, 0xA7, 0xB0, 255]; // #A7A7B0 warm studio gray
pub const TEXT_MUTED: Rgba = [0x74, 0x74, 0x7E, 255]; // #74747E

// Luminous Focus Halo
pub const FOCUS_WHITE: Rgba = [0xFF, 0xFF, 0xFF, 255];
pub const FOCUS_HALO: Rgba = [0xFF, 0xFF, 0xFF, 40];
pub const FOCUS_STROKE_W: f32 = 2.0;

// Semantic Status & LG Magic Remote Color Key Dots
pub const ERROR_RED: Rgba = [0xF0, 0x54, 0x60, 255];
pub const WARN_AMBER: Rgba = [0xF4, 0xBC, 0x52, 255];
pub const INFO_BLUE: Rgba = [0x5A, 0xA9, 0xFF, 255];

pub const fn with_alpha(c: Rgba, alpha: u8) -> Rgba {
    [c[0], c[1], c[2], alpha]
}
