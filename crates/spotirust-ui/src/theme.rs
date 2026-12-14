//! Spotifast-inspired dark obsidian theme palette and 720p logical layout constants
//! (scaled 1.5× to native 1920×1080 on LG webOS TV).

pub type Rgba = [u8; 4];

pub const LOGICAL_WIDTH: f32 = 1280.0;
pub const LOGICAL_HEIGHT: f32 = 720.0;

// Spotifast-TV layout metrics (logical 1280×720 coordinates)
pub const SIDEBAR_WIDTH: f32 = 220.0;
pub const PLAYER_BAR_HEIGHT: f32 = 78.0;
pub const PLAYER_BAR_Y: f32 = LOGICAL_HEIGHT - PLAYER_BAR_HEIGHT; // 642.0
pub const CONTENT_X: f32 = 240.0;
pub const CONTENT_RIGHT: f32 = 1256.0;
pub const CONTENT_WIDTH: f32 = CONTENT_RIGHT - CONTENT_X; // 1016.0

// Exact Spotifast obsidian dark palette
pub const BG_BASE: Rgba = [0x0F, 0x11, 0x14, 255]; // #0F1114
pub const BG_PANEL: Rgba = [0x15, 0x18, 0x1C, 255]; // #15181C (sidebar & player bar)
pub const BG_DARKER: Rgba = [0x0B, 0x0D, 0x10, 255]; // #0B0D10
pub const BG_ELEVATED: Rgba = [0x15, 0x18, 0x1C, 255]; // #15181C
pub const SURFACE_CARD: Rgba = [0x1D, 0x21, 0x27, 255]; // #1D2127
pub const SURFACE: Rgba = [0x1D, 0x21, 0x27, 255]; // #1D2127 (cards)
pub const SURFACE_HOVER: Rgba = [0x26, 0x2B, 0x33, 255]; // #262B33 (focused)
pub const SURFACE_ACTIVE: Rgba = [0x2F, 0x35, 0x3F, 255]; // #2F353F
pub const SURFACE_ALT: Rgba = [0x26, 0x2B, 0x33, 255]; // #262B33
pub const SURFACE_GLASS: Rgba = [0x15, 0x18, 0x1C, 240];
pub const SURFACE_PILL: Rgba = [0x1D, 0x21, 0x27, 242];
pub const SURFACE_TRANSLUCENT: Rgba = [0x15, 0x18, 0x1C, 215];

pub const SPOTIFY_GREEN: Rgba = [0x1E, 0xD7, 0x60, 255]; // #1ED760
pub const SPOTIFY_GREEN_BRIGHT: Rgba = [0x3C, 0xE8, 0x7A, 255]; // #3CE87A
pub const SPOTIFY_GREEN_DIM: Rgba = [0x1E, 0xD7, 0x60, 64];
pub const ON_ACCENT: Rgba = [0x0A, 0x14, 0x0E, 255]; // #0A140E

pub const TEXT_PRIMARY: Rgba = [0xF2, 0xF4, 0xF6, 255]; // #F2F4F6
pub const TEXT_SECONDARY: Rgba = [0xA9, 0xB1, 0xBC, 255]; // #A9B1BC
pub const TEXT_SUBTLE: Rgba = [0x89, 0x92, 0x9F, 255];
pub const TEXT_MUTED: Rgba = [0x6E, 0x77, 0x84, 255]; // #6E7784

pub const FOCUS_WHITE: Rgba = [0xF2, 0xF4, 0xF6, 255];
pub const BORDER_FAINT: Rgba = [0x2A, 0x30, 0x38, 255]; // #2A3038 (1px dividers)
pub const BORDER_SUBTLE: Rgba = [0x36, 0x3D, 0x47, 255];
pub const ERROR_RED: Rgba = [0xF5, 0x71, 0x7F, 255]; // #F5717F
pub const WARN_AMBER: Rgba = [0xF2, 0xB8, 0x5C, 255]; // #F2B85C
pub const INFO_BLUE: Rgba = [0x4A, 0x9E, 0xFF, 255];

pub const fn with_alpha(c: Rgba, alpha: u8) -> Rgba {
    [c[0], c[1], c[2], alpha]
}
