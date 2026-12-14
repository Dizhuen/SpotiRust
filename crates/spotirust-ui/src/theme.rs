//! Spotify TV dark theme palette and 720p logical layout constants.

pub type Rgba = [u8; 4];

pub const LOGICAL_WIDTH: f32 = 1280.0;
pub const LOGICAL_HEIGHT: f32 = 720.0;

pub const BG_BASE: Rgba = [18, 18, 18, 255];
pub const BG_DARKER: Rgba = [12, 12, 12, 255];
pub const BG_ELEVATED: Rgba = [26, 26, 28, 255];
pub const SURFACE_CARD: Rgba = [24, 24, 26, 255];
pub const SURFACE: Rgba = [36, 36, 40, 255];
pub const SURFACE_ALT: Rgba = [48, 48, 54, 255];
pub const SURFACE_HOVER: Rgba = [62, 62, 68, 255];
pub const SURFACE_GLASS: Rgba = [18, 18, 20, 236];
pub const SURFACE_PILL: Rgba = [30, 30, 34, 238];
pub const SURFACE_TRANSLUCENT: Rgba = [20, 20, 22, 205];

pub const SPOTIFY_GREEN: Rgba = [29, 185, 84, 255];
pub const SPOTIFY_GREEN_BRIGHT: Rgba = [30, 215, 96, 255];
pub const SPOTIFY_GREEN_DIM: Rgba = [29, 185, 84, 70];

pub const TEXT_PRIMARY: Rgba = [255, 255, 255, 255];
pub const TEXT_SECONDARY: Rgba = [179, 179, 179, 255];
pub const TEXT_SUBTLE: Rgba = [148, 148, 152, 255];
pub const TEXT_MUTED: Rgba = [116, 116, 120, 255];

pub const FOCUS_WHITE: Rgba = [255, 255, 255, 255];
pub const BORDER_SUBTLE: Rgba = [68, 68, 72, 255];
pub const BORDER_FAINT: Rgba = [255, 255, 255, 26];
pub const ERROR_RED: Rgba = [235, 87, 87, 255];
pub const WARN_AMBER: Rgba = [242, 201, 76, 255];
pub const INFO_BLUE: Rgba = [74, 158, 255, 255];

pub const fn with_alpha(c: Rgba, alpha: u8) -> Rgba {
    [c[0], c[1], c[2], alpha]
}
