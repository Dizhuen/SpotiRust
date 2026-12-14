//! Spotify TV dark theme palette and 720p logical layout constants.

pub type Rgba = [u8; 4];

pub const LOGICAL_WIDTH: f32 = 1280.0;
pub const LOGICAL_HEIGHT: f32 = 720.0;

pub const BG_BASE: Rgba = [18, 18, 18, 255];
pub const BG_ELEVATED: Rgba = [28, 28, 28, 255];
pub const SURFACE: Rgba = [36, 36, 36, 255];
pub const SURFACE_ALT: Rgba = [44, 44, 44, 255];
pub const SURFACE_GLASS: Rgba = [18, 18, 18, 232];
pub const SURFACE_PILL: Rgba = [32, 32, 32, 240];

pub const SPOTIFY_GREEN: Rgba = [29, 185, 84, 255];
pub const SPOTIFY_GREEN_BRIGHT: Rgba = [30, 215, 96, 255];
pub const SPOTIFY_GREEN_DIM: Rgba = [29, 185, 84, 70];

pub const TEXT_PRIMARY: Rgba = [255, 255, 255, 255];
pub const TEXT_SECONDARY: Rgba = [179, 179, 179, 255];
pub const TEXT_MUTED: Rgba = [120, 120, 120, 255];

pub const FOCUS_WHITE: Rgba = [255, 255, 255, 255];
pub const BORDER_SUBTLE: Rgba = [64, 64, 64, 255];
pub const ERROR_RED: Rgba = [235, 87, 87, 255];
pub const WARN_AMBER: Rgba = [242, 201, 76, 255];

pub const fn with_alpha(c: Rgba, alpha: u8) -> Rgba {
    [c[0], c[1], c[2], alpha]
}
