//! `spotirust-webos`: LG webOS 3.5 Mali-450 GLES2 surface, LG Magic Remote keymap,
//! NDL/Starfish audio FFI, and DevMode session renewal helper.
//!
//! Zero external crates (`std` + `spotirust-core` only), compatible with `rustc 1.63.0`.

pub mod audio_ffi;
pub mod devmode;

use spotirust_core::cache::LruCache;
use spotirust_core::error::{Error, Result};
use spotirust_core::jpeg::RgbaImage;
use std::ffi::{c_void, CString};
use std::os::raw::{c_char, c_float, c_int, c_uint};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicUsize, Ordering};

/// Native LG webOS 3.5 HD surface dimensions (1280×720).
pub const NATIVE_WIDTH: u32 = 1280;
pub const NATIVE_HEIGHT: u32 = 720;
pub const LOGICAL_WIDTH: f32 = 1280.0;
pub const LOGICAL_HEIGHT: f32 = 720.0;

/// `+2.0px` text wrap epsilon ported from RustTube to prevent last-glyph clipping
/// when fractional advances accumulate on Mali-450.
pub const TEXT_WRAP_EPSILON_PX: f32 = 2.0;

const INV_W2: f32 = 2.0 / LOGICAL_WIDTH;
const INV_H2: f32 = 2.0 / LOGICAL_HEIGHT;
const INV_255: f32 = 1.0 / 255.0;

/// Detects whether the process is running on an LG webOS TV runtime.
pub fn is_webos_runtime() -> bool {
    Path::new("/etc/palm-build-info").exists()
        || Path::new("/usr/lib/libndl-directmedia.so.1").exists()
        || Path::new("/usr/lib/libNDL_directmedia.so.1").exists()
        || Path::new("/usr/lib/libstarfish-media-apis.so.1").exists()
        || Path::new("/usr/lib/libstarfish.so").exists()
        || Path::new("/usr/lib/libstarfish.so.1").exists()
        || Path::new("/usr/lib/libPmLogLib.so.3").exists()
        || std::env::var("WEBOS_APP_ID").is_ok()
        || std::env::var("APPID").is_ok()
}

/// Every LG webOS TV Magic Remote button mapped for SpotiRust.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RemoteKey {
    // Navigation
    Up,
    Down,
    Left,
    Right,
    Enter,
    Back,
    // Media
    Play,
    Pause,
    PlayPause,
    Stop,
    Rewind,
    FastForward,
    PrevTrack,
    NextTrack,
    // Channel / Volume
    ChannelUp,
    ChannelDown,
    VolumeUp,
    VolumeDown,
    Mute,
    // Color keys (Spotify TV quick shortcuts)
    /// Red: Like / Unlike current track
    Red,
    /// Green: Open Queue
    Green,
    /// Yellow: Open Lyrics
    Yellow,
    /// Blue: Open Jam / Devices
    Blue,
    // Digits 0..=9
    Digit(u8),
}

/// Platform events produced by `WebOsSurface` and LG Magic Remote key decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformEvent {
    Key(RemoteKey),
    KeyUp(RemoteKey),
    KeyRepeat(RemoteKey),
    Quit,
    Background,
    Foreground,
    Resize(u32, u32),
    PointerClick { x: i32, y: i32 },
    Wheel(i32),
    Tick,
}

/// LG webOS 3.5 SDL2 / webOS Magic Remote keymap (ported from RustTube).
pub mod keymap {
    use crate::{PlatformEvent, RemoteKey};

    pub const WEBOS_KEY_BACK: i32 = 461;
    pub const WEBOS_KEY_EXIT: i32 = 1001;
    pub const WEBOS_KEY_PLAY: i32 = 415;
    pub const WEBOS_KEY_PAUSE: i32 = 19;
    pub const WEBOS_KEY_STOP: i32 = 413;
    pub const WEBOS_KEY_REWIND: i32 = 412;
    pub const WEBOS_KEY_FASTFORWARD: i32 = 417;
    pub const WEBOS_KEY_RED: i32 = 403;
    pub const WEBOS_KEY_GREEN: i32 = 404;
    pub const WEBOS_KEY_YELLOW: i32 = 405;
    pub const WEBOS_KEY_BLUE: i32 = 406;
    pub const WEBOS_KEY_CH_UP: i32 = 427;
    pub const WEBOS_KEY_CH_DOWN: i32 = 428;

    pub fn is_exit_keycode(sym: i32, webos_runtime: bool) -> bool {
        matches!(
            sym,
            WEBOS_KEY_EXIT | 483 | 0x4000_01E3 | 0x4000_010F | 0x4000_010D
        ) || (webos_runtime && sym == 27)
    }

    pub fn is_exit_scancode(scancode: i32, webos_runtime: bool) -> bool {
        matches!(scancode, WEBOS_KEY_EXIT | 483) || (webos_runtime && scancode == 41)
    }

    /// Maps an LG webOS 3.5 SDL2 keycode or scancode to a `PlatformEvent`.
    ///
    /// Critical RustTube invariants:
    /// - LG `EXIT` (`1001` / `483` / `0x4000_01E3` / `0x4000_010F` / `0x4000_010D` / `27` `SDLK_ESCAPE`) -> `PlatformEvent::Quit`
    /// - LG `Back` (`461` / `Backspace` `8` / `0x4000_010E` `SDLK_AC_BACK`) -> `PlatformEvent::Key(RemoteKey::Back)`
    /// - LG media keys: `415`/`207`/`0x4000_01CF` Play, `19`/`0x4000_01CE` Pause, `413` Stop, `412`/`168` Rewind, `417`/`208` FastForward
    /// - LG color keys: `403` Red, `404` Green, `405` Yellow, `406` Blue
    /// - `CH+`/`CH-`: `33`/`34` and `427`/`428`
    pub fn map_sdl_scancode_or_key(keycode: i32) -> Option<PlatformEvent> {
        match keycode {
            // LG EXIT -> Quit
            WEBOS_KEY_EXIT | 483 | 0x4000_01E3 | 0x4000_010F | 0x4000_010D | 27 => {
                Some(PlatformEvent::Quit)
            }

            // Navigation
            0x4000_0052 | 82 => Some(PlatformEvent::Key(RemoteKey::Up)),
            0x4000_0051 | 81 => Some(PlatformEvent::Key(RemoteKey::Down)),
            0x4000_0050 | 80 => Some(PlatformEvent::Key(RemoteKey::Left)),
            0x4000_004F | 79 => Some(PlatformEvent::Key(RemoteKey::Right)),
            13 | 40 | 88 | 119 | 0x4000_0058 | 0x4000_0077 => {
                Some(PlatformEvent::Key(RemoteKey::Enter))
            }
            WEBOS_KEY_BACK | 8 | 42 | 270 | 374 | 482 | 505 | 0x4000_010E | 0x4000_01E2
            | 0x4000_01CD => Some(PlatformEvent::Key(RemoteKey::Back)),

            // Media keys
            WEBOS_KEY_PLAY | 207 | 285 | 463 | 0x4000_019F | 0x4000_011B | 0x4000_01CF => {
                Some(PlatformEvent::Key(RemoteKey::Play))
            }
            WEBOS_KEY_PAUSE | 72 | 462 | 0x4000_0048 | 0x4000_01CE => {
                Some(PlatformEvent::Key(RemoteKey::Pause))
            }
            32 | 0x4000_0105 | 261 => Some(PlatformEvent::Key(RemoteKey::PlayPause)),
            WEBOS_KEY_STOP | 0x4000_0104 | 260 => Some(PlatformEvent::Key(RemoteKey::Stop)),
            WEBOS_KEY_REWIND | 168 | 286 | 0x4000_011E => {
                Some(PlatformEvent::Key(RemoteKey::Rewind))
            }
            WEBOS_KEY_FASTFORWARD | 208 | 287 | 0x4000_011F => {
                Some(PlatformEvent::Key(RemoteKey::FastForward))
            }
            0x4000_0103 | 259 | 424 | 165 => Some(PlatformEvent::Key(RemoteKey::PrevTrack)),
            0x4000_0102 | 258 | 425 | 163 => Some(PlatformEvent::Key(RemoteKey::NextTrack)),

            // Channel & Volume
            33 | WEBOS_KEY_CH_UP | 0x4000_01E0 | 0x4000_004B | 480 | 75 => {
                Some(PlatformEvent::Key(RemoteKey::ChannelUp))
            }
            34 | WEBOS_KEY_CH_DOWN | 0x4000_01E1 | 0x4000_004E | 481 | 78 => {
                Some(PlatformEvent::Key(RemoteKey::ChannelDown))
            }
            447 | 0x4000_0080 | 128 => Some(PlatformEvent::Key(RemoteKey::VolumeUp)),
            448 | 0x4000_0081 | 129 => Some(PlatformEvent::Key(RemoteKey::VolumeDown)),
            449 | 0x4000_007F | 0x4000_0106 | 127 | 262 => {
                Some(PlatformEvent::Key(RemoteKey::Mute))
            }

            // Color keys (Spotify TV quick shortcuts)
            WEBOS_KEY_RED | 0x4000_01E6 | 486 => Some(PlatformEvent::Key(RemoteKey::Red)),
            WEBOS_KEY_GREEN | 0x4000_01E7 | 487 => Some(PlatformEvent::Key(RemoteKey::Green)),
            WEBOS_KEY_YELLOW | 0x4000_01E8 | 488 => Some(PlatformEvent::Key(RemoteKey::Yellow)),
            WEBOS_KEY_BLUE | 0x4000_01E9 | 489 => Some(PlatformEvent::Key(RemoteKey::Blue)),

            // Digits
            48..=57 => Some(PlatformEvent::Key(RemoteKey::Digit((keycode - 48) as u8))),
            0x4000_0062 => Some(PlatformEvent::Key(RemoteKey::Digit(0))),
            0x4000_0059..=0x4000_0061 => Some(PlatformEvent::Key(RemoteKey::Digit(
                (keycode - 0x4000_0059 + 1) as u8,
            ))),

            _ => None,
        }
    }
    /// RustTube-exact SDL2 keycode mapper (separated from scancodes to avoid collisions).
    pub fn map_sdl_keycode_only(sym: i32) -> Option<RemoteKey> {
        match sym {
            0x4000_0052 => Some(RemoteKey::Up),
            0x4000_0051 => Some(RemoteKey::Down),
            0x4000_0050 => Some(RemoteKey::Left),
            0x4000_004F => Some(RemoteKey::Right),
            13 | 0x4000_0058 | 0x4000_0077 => Some(RemoteKey::Enter),
            27 | 8 | 0x4000_010E | 0x4000_01E2 | 0x4000_01CD | WEBOS_KEY_BACK => {
                Some(RemoteKey::Back)
            }
            32 | 0x4000_0105 => Some(RemoteKey::PlayPause),
            WEBOS_KEY_PLAY | 207 | 0x4000_019F | 0x4000_011B | 0x4000_01CF => Some(RemoteKey::Play),
            WEBOS_KEY_PAUSE | 0x4000_0048 | 0x4000_01CE => Some(RemoteKey::Pause),
            WEBOS_KEY_STOP | 0x4000_0104 => Some(RemoteKey::Stop),
            WEBOS_KEY_REWIND | 168 | 0x4000_011E => Some(RemoteKey::Rewind),
            WEBOS_KEY_FASTFORWARD | 208 | 0x4000_011F => Some(RemoteKey::FastForward),
            0x4000_0103 | 424 | 165 => Some(RemoteKey::PrevTrack),
            0x4000_0102 | 425 | 163 => Some(RemoteKey::NextTrack),
            WEBOS_KEY_RED | 0x4000_01E6 => Some(RemoteKey::Red),
            WEBOS_KEY_GREEN | 0x4000_01E7 => Some(RemoteKey::Green),
            WEBOS_KEY_YELLOW | 0x4000_01E8 => Some(RemoteKey::Yellow),
            WEBOS_KEY_BLUE | 0x4000_01E9 => Some(RemoteKey::Blue),
            33 | WEBOS_KEY_CH_UP | 0x4000_01E0 | 0x4000_004B => Some(RemoteKey::ChannelUp),
            34 | WEBOS_KEY_CH_DOWN | 0x4000_01E1 | 0x4000_004E => Some(RemoteKey::ChannelDown),
            447 | 0x4000_0080 => Some(RemoteKey::VolumeUp),
            448 | 0x4000_0081 => Some(RemoteKey::VolumeDown),
            449 | 0x4000_007F | 0x4000_0106 => Some(RemoteKey::Mute),
            48..=57 => Some(RemoteKey::Digit((sym - 48) as u8)),
            0x4000_0062 => Some(RemoteKey::Digit(0)),
            0x4000_0059..=0x4000_0061 => Some(RemoteKey::Digit((sym - 0x4000_0059 + 1) as u8)),
            _ => None,
        }
    }

    pub fn map_sdl_scancode_only(scancode: i32) -> Option<RemoteKey> {
        match scancode {
            82 => Some(RemoteKey::Up),
            81 => Some(RemoteKey::Down),
            80 => Some(RemoteKey::Left),
            79 => Some(RemoteKey::Right),
            40 | 88 | 119 => Some(RemoteKey::Enter),
            41 | 42 | 270 | 374 | 461 | 482 | 505 => Some(RemoteKey::Back),
            44 | 261 => Some(RemoteKey::PlayPause),
            WEBOS_KEY_PLAY | 207 | 285 | 463 => Some(RemoteKey::Play),
            WEBOS_KEY_PAUSE | 72 | 462 => Some(RemoteKey::Pause),
            WEBOS_KEY_STOP | 260 => Some(RemoteKey::Stop),
            WEBOS_KEY_REWIND | 286 | 168 => Some(RemoteKey::Rewind),
            WEBOS_KEY_FASTFORWARD | 287 | 208 => Some(RemoteKey::FastForward),
            424 | 259 | 165 => Some(RemoteKey::PrevTrack),
            425 | 258 | 163 => Some(RemoteKey::NextTrack),
            486 => Some(RemoteKey::Red),
            487 => Some(RemoteKey::Green),
            488 => Some(RemoteKey::Yellow),
            489 => Some(RemoteKey::Blue),
            480 | 75 => Some(RemoteKey::ChannelUp),
            481 | 78 => Some(RemoteKey::ChannelDown),
            128 => Some(RemoteKey::VolumeUp),
            129 => Some(RemoteKey::VolumeDown),
            127 | 262 => Some(RemoteKey::Mute),
            30..=38 => Some(RemoteKey::Digit((scancode - 29) as u8)),
            39 | 98 => Some(RemoteKey::Digit(0)),
            89..=97 => Some(RemoteKey::Digit((scancode - 88) as u8)),
            _ => None,
        }
    }

    /// Decodes a raw 64-byte `SDL_KeyboardEvent` (`SDL_KEYDOWN`), handling both LG webOS 3.5's
    /// shifted struct layout (repeat @ 17, scancode @ 20..24, sym @ 24..28) and standard Linux
    /// SDL2 layout (repeat @ 13, scancode @ 16..20, sym @ 20..24).
    pub fn decode_sdl_keydown_event(raw: &[u8; 64], webos_abi: bool) -> Option<PlatformEvent> {
        let sc_webos = i32::from_ne_bytes([raw[20], raw[21], raw[22], raw[23]]);
        let sym_webos = i32::from_ne_bytes([raw[24], raw[25], raw[26], raw[27]]);
        let sc_std = i32::from_ne_bytes([raw[16], raw[17], raw[18], raw[19]]);
        let sym_std = i32::from_ne_bytes([raw[20], raw[21], raw[22], raw[23]]);

        let looks_like_webos_abi = raw[16] == 1 && raw[18] == 0 && raw[19] == 0;
        let is_webos = webos_abi || looks_like_webos_abi;

        if is_webos {
            if is_exit_keycode(sym_webos, is_webos) || is_exit_scancode(sc_webos, is_webos) {
                return Some(PlatformEvent::Quit);
            }
            if let Some(k) =
                map_sdl_keycode_only(sym_webos).or_else(|| map_sdl_scancode_only(sc_webos))
            {
                return Some(if raw[17] != 0 {
                    PlatformEvent::KeyRepeat(k)
                } else {
                    PlatformEvent::Key(k)
                });
            }
        }

        if is_exit_keycode(sym_std, is_webos) || is_exit_scancode(sc_std, is_webos) {
            return Some(PlatformEvent::Quit);
        }
        map_sdl_keycode_only(sym_std)
            .or_else(|| map_sdl_scancode_only(sc_std))
            .map(|k| {
                if raw[13] != 0 {
                    PlatformEvent::KeyRepeat(k)
                } else {
                    PlatformEvent::Key(k)
                }
            })
    }

    /// Decodes a raw 64-byte `SDL_KeyboardEvent` (`SDL_KEYUP`) into `PlatformEvent::KeyUp`.
    pub fn decode_sdl_keyup_event(raw: &[u8; 64], webos_abi: bool) -> Option<PlatformEvent> {
        let sc_webos = i32::from_ne_bytes([raw[20], raw[21], raw[22], raw[23]]);
        let sym_webos = i32::from_ne_bytes([raw[24], raw[25], raw[26], raw[27]]);
        let sc_std = i32::from_ne_bytes([raw[16], raw[17], raw[18], raw[19]]);
        let sym_std = i32::from_ne_bytes([raw[20], raw[21], raw[22], raw[23]]);

        if webos_abi {
            if is_exit_keycode(sym_webos, true) || is_exit_scancode(sc_webos, true) {
                return None;
            }
            if let Some(k) =
                map_sdl_keycode_only(sym_webos).or_else(|| map_sdl_scancode_only(sc_webos))
            {
                return Some(PlatformEvent::KeyUp(k));
            }
        }

        if is_exit_keycode(sym_std, webos_abi) || is_exit_scancode(sc_std, webos_abi) {
            return None;
        }
        map_sdl_keycode_only(sym_std)
            .or_else(|| map_sdl_scancode_only(sc_std))
            .map(PlatformEvent::KeyUp)
    }
}

pub use keymap::map_sdl_scancode_or_key;

/// Renderer-agnostic draw command shared with `spotirust-ui` and software renderers.
#[derive(Debug, Clone, PartialEq)]
pub enum DrawCmd {
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        color: [u8; 4],
    },
    StrokeRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        width: f32,
        color: [u8; 4],
    },
    GradientRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        top_color: [u8; 4],
        bottom_color: [u8; 4],
    },
    Text {
        x: f32,
        y: f32,
        size: f32,
        bold: bool,
        color: [u8; 4],
        text: String,
        max_width: f32,
    },
    Icon {
        x: f32,
        y: f32,
        size: f32,
        color: [u8; 4],
        icon_idx: usize,
    },
    Image {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        texture_id: u64,
        tint: [u8; 4],
    },
    QrMatrix {
        x: f32,
        y: f32,
        size: f32,
        modules_side: usize,
        modules: Vec<bool>,
    },
    ClipPush {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
    ClipPop,
}

/// Reusable frame draw list (clear & reuse each frame for zero-allocation steady state).
#[derive(Debug, Clone, Default)]
pub struct DrawList {
    pub commands: Vec<DrawCmd>,
    text_pool: Vec<String>,
    qr_pool: Vec<Vec<bool>>,
    qr_cache: Vec<(String, usize, Vec<bool>)>,
}

impl DrawList {
    pub fn new() -> Self {
        Self {
            commands: Vec::with_capacity(320),
            text_pool: Vec::with_capacity(160),
            qr_pool: Vec::with_capacity(2),
            qr_cache: Vec::with_capacity(4),
        }
    }

    /// Clears commands while recycling all `String` and `Vec<bool>` heap buffers
    /// back into internal pools so warm frames perform zero heap allocations.
    const MAX_TEXT_POOL_LEN: usize = 512;
    const MAX_POOLED_STRING_CAP: usize = 512;
    const MAX_QR_POOL_LEN: usize = 4;

    pub fn clear(&mut self) {
        let base = self.text_pool.len();
        let mut drained = 0usize;
        for cmd in self.commands.drain(..) {
            match cmd {
                DrawCmd::Text { mut text, .. } => {
                    text.clear();
                    if text.capacity() <= Self::MAX_POOLED_STRING_CAP
                        && self.text_pool.len() < Self::MAX_TEXT_POOL_LEN
                    {
                        self.text_pool.push(text);
                        drained += 1;
                    }
                }
                DrawCmd::QrMatrix { mut modules, .. } => {
                    modules.clear();
                    if self.qr_pool.len() < Self::MAX_QR_POOL_LEN {
                        self.qr_pool.push(modules);
                    }
                }
                _ => {}
            }
        }
        // Reverse returned strings so pop() hands them back in FIFO order,
        // matching each call site's exact capacity from the previous frame.
        if drained > 1 {
            self.text_pool[base..].reverse();
        }
    }

    pub fn push(&mut self, cmd: DrawCmd) {
        self.commands.push(cmd);
    }

    pub fn push_clip(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.commands.push(DrawCmd::ClipPush { x, y, w, h });
    }

    pub fn pop_clip(&mut self) {
        self.commands.push(DrawCmd::ClipPop);
    }

    /// Borrows a cleared `String` buffer from the internal pool (zero-alloc on warm frames).
    #[inline]
    pub fn take_string(&mut self, min_cap: usize) -> String {
        if let Some(last) = self.text_pool.last() {
            if last.capacity() >= min_cap {
                return self.text_pool.pop().unwrap();
            }
        }
        if let Some(pos) = self.text_pool.iter().rposition(|s| s.capacity() >= min_cap) {
            return self.text_pool.swap_remove(pos);
        }
        if let Some(mut s) = self.text_pool.pop() {
            s.reserve(min_cap);
            return s;
        }
        String::with_capacity(min_cap.max(64))
    }

    /// Returns a temporary `String` buffer back to the internal pool for reuse.
    #[inline]
    pub fn return_string(&mut self, mut s: String) {
        s.clear();
        if s.capacity() <= Self::MAX_POOLED_STRING_CAP
            && self.text_pool.len() < Self::MAX_TEXT_POOL_LEN
        {
            self.text_pool.push(s);
        }
    }

    /// Pushes a `DrawCmd::Text` copying `text` into a pooled `String` buffer.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn push_text(
        &mut self,
        x: f32,
        y: f32,
        size: f32,
        bold: bool,
        color: [u8; 4],
        max_width: f32,
        text: &str,
    ) {
        let mut buf = self.take_string(text.len());
        buf.push_str(text);
        self.commands.push(DrawCmd::Text {
            x,
            y,
            size,
            bold,
            color,
            text: buf,
            max_width,
        });
    }

    /// Pushes a `DrawCmd::Text` with ASCII-uppercased `text` into a pooled `String` buffer.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn push_text_upper(
        &mut self,
        x: f32,
        y: f32,
        size: f32,
        bold: bool,
        color: [u8; 4],
        max_width: f32,
        text: &str,
    ) {
        let mut buf = self.take_string(text.len());
        for ch in text.chars() {
            buf.push(ch.to_ascii_uppercase());
        }
        self.commands.push(DrawCmd::Text {
            x,
            y,
            size,
            bold,
            color,
            text: buf,
            max_width,
        });
    }

    /// Pushes a `DrawCmd::Text` formatted via `std::fmt::Write` directly into a pooled buffer.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn push_text_fmt(
        &mut self,
        x: f32,
        y: f32,
        size: f32,
        bold: bool,
        color: [u8; 4],
        max_width: f32,
        args: std::fmt::Arguments<'_>,
    ) {
        let mut buf = self.take_string(0);
        let _ = std::fmt::Write::write_fmt(&mut buf, args);
        self.commands.push(DrawCmd::Text {
            x,
            y,
            size,
            bold,
            color,
            text: buf,
            max_width,
        });
    }

    /// Pushes a `DrawCmd::Text` using an already-populated pooled `String` buffer.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn push_text_buf(
        &mut self,
        x: f32,
        y: f32,
        size: f32,
        bold: bool,
        color: [u8; 4],
        max_width: f32,
        text: String,
    ) {
        self.commands.push(DrawCmd::Text {
            x,
            y,
            size,
            bold,
            color,
            text,
            max_width,
        });
    }

    /// Pushes a `DrawCmd::QrMatrix` backed by an internal payload cache and pooled `Vec<bool>`.
    /// `encode` is invoked only on cache miss (zero QR re-encoding and zero allocations on warm frames).
    pub fn push_qr_cached<F>(&mut self, x: f32, y: f32, size: f32, payload: &str, encode: F)
    where
        F: FnOnce(&str) -> Option<(usize, Vec<bool>)>,
    {
        let cache_idx = if let Some(i) = self.qr_cache.iter().position(|(k, _, _)| k == payload) {
            i
        } else {
            let (side, mods) = match encode(payload) {
                Some(v) => v,
                None => return,
            };
            if self.qr_cache.len() >= 4 {
                self.qr_cache.remove(0);
            }
            self.qr_cache.push((payload.to_string(), side, mods));
            self.qr_cache.len() - 1
        };
        let modules_side = self.qr_cache[cache_idx].1;
        let needed = self.qr_cache[cache_idx].2.len();
        let mut buf = if let Some(pos) = self.qr_pool.iter().rposition(|v| v.capacity() >= needed) {
            self.qr_pool.swap_remove(pos)
        } else if let Some(mut v) = self.qr_pool.pop() {
            v.reserve(needed);
            v
        } else {
            Vec::with_capacity(needed)
        };
        buf.clear();
        buf.extend_from_slice(&self.qr_cache[cache_idx].2);
        self.commands.push(DrawCmd::QrMatrix {
            x,
            y,
            size,
            modules_side,
            modules: buf,
        });
    }

    pub fn len(&self) -> usize {
        self.commands.len()
    }

    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }
}

/// Glyph UV/advance descriptor supplied by a font atlas provider.
#[derive(Debug, Clone, Copy)]
pub struct GlyphUv {
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
    pub xoff: f32,
    pub yoff: f32,
    pub w: f32,
    pub h: f32,
    pub advance: f32,
}

/// Icon atlas UV descriptor supplied by an icon atlas provider.
#[derive(Debug, Clone, Copy)]
pub struct IconUv {
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
    pub aspect: f32,
    pub full_color: bool,
}

/// Mali-450 GLES2 shader sources ported directly from RustTube.
pub mod shaders {
    /// Shared batched vertex shader (NDC position, UV, RGBA color).
    pub const TEX_BATCH_VS: &str = "
attribute vec2 a_pos;
attribute vec2 a_uv;
attribute vec4 a_col;
varying vec2 v_uv;
varying vec4 v_col;
void main() {
    v_uv = a_uv;
    v_col = a_col;
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
";

    /// Branchless lowp solid color fragment shader.
    pub const SOLID_FS: &str =
        "precision lowp float; varying vec4 v_col; void main(){ gl_FragColor = v_col; }";

    /// Alpha-masked texture shader (font atlas + 9-slice `circle_tex`).
    /// CRITICAL Mali-450 INVARIANT: `highp` float precision avoids half-float UV
    /// quantization artifacts on large font atlases.
    pub const ALPHA_TEX_FS: &str = "
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
varying vec2 v_uv;
varying vec4 v_col;
uniform sampler2D u_tex;
void main() {
    gl_FragColor = vec4(v_col.rgb, texture2D(u_tex, v_uv).a * v_col.a);
}
";

    /// RGBA texture shader (album cover art and full-color icons).
    pub const RGBA_TEX_FS: &str = "
precision mediump float;
varying vec2 v_uv;
varying vec4 v_col;
uniform sampler2D u_tex;
void main() {
    gl_FragColor = texture2D(u_tex, v_uv) * v_col;
}
";

    /// Vertex shader for SDF rounded focus strokes and rounded image quads.
    pub const SDF_RECT_VS: &str = "
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() {
    v_uv = a_uv;
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
";

    /// Smooth `SdfRect` fragment shader for rounded focus strokes (`radius >= 2.0`).
    pub const SDF_RECT_FS: &str = "
precision mediump float;
varying vec2 v_uv;
uniform vec2 u_size;
uniform float u_radius;
uniform vec4 u_top;
uniform vec4 u_bot;
uniform vec4 u_stroke_col;
uniform float u_stroke_w;
float sdfBox(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + vec2(r);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}
void main() {
    vec4 fill = mix(u_top, u_bot, clamp(v_uv.y, 0.0, 1.0));
    vec2 p = (v_uv - 0.5) * u_size;
    vec2 half_s = u_size * 0.5 - vec2(u_stroke_w);
    float r = min(u_radius, min(half_s.x, half_s.y));
    float d = sdfBox(p, half_s, r);
    float fill_a = clamp(0.5 - d, 0.0, 1.0) * fill.a;
    vec4 out_col = vec4(fill.rgb, fill_a);
    if (u_stroke_w > 0.05) {
        float sa = clamp(u_stroke_w - d + 0.5, 0.0, 1.0)
                 * clamp(d + u_stroke_w * 0.25 + 0.5, 0.0, 1.0)
                 * u_stroke_col.a;
        out_col = vec4(mix(out_col.rgb, u_stroke_col.rgb, sa), max(out_col.a, sa));
    }
    gl_FragColor = out_col;
}
";

    /// Rounded textured image fragment shader (SDF rounded corners on album art / avatars).
    pub const ROUNDED_TEX_FS: &str = "
precision mediump float;
varying vec2 v_uv;
uniform sampler2D u_tex;
uniform vec4 u_tint;
uniform vec2 u_size;
uniform float u_radius;
uniform vec4 u_box_uv;
float sdfBox(vec2 p, vec2 b, float r) {
    vec2 q = abs(p) - b + vec2(r);
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}
void main() {
    vec4 s = texture2D(u_tex, v_uv);
    vec4 col = vec4(s.rgb * u_tint.rgb, s.a * u_tint.a);
    vec2 local_uv = (v_uv - u_box_uv.xy) / max(u_box_uv.zw, vec2(0.0001));
    vec2 p = (local_uv - 0.5) * u_size;
    float d = sdfBox(p, u_size * 0.5, min(u_radius, min(u_size.x, u_size.y) * 0.5));
    col.a *= clamp(0.5 - d, 0.0, 1.0);
    gl_FragColor = col;
}
";

    /// Unified GLES2 multi-texture batch vertex shader (merges Solid, 9-slice Circle,
    /// Font Atlas, and Icon Atlas into a single draw call on Mali-450).
    pub const UBER_BATCH_VS: &str = "
attribute vec2 a_pos;
attribute vec2 a_uv;
attribute vec4 a_col;
attribute vec4 a_mode;
varying vec2 v_uv;
varying vec4 v_col;
varying float v_mode;
void main() {
    v_uv = a_uv;
    v_col = a_col;
    v_mode = a_mode.x;
    gl_Position = vec4(a_pos, 0.0, 1.0);
}
";

    /// Unified GLES2 multi-texture batch fragment shader (GLSL ES 1.00).
    /// Texture units: 0 = circle_tex, 1 = font_tex, 2 = icon_tex.
    /// Modes: 0 = Solid/Gradient, 1 = CircleAlpha, 2 = FontAlpha, 3 = IconAlpha, 4 = IconRgba.
    /// Keeps varyings at 3 (7 floats) and avoids SDF register pressure on Mali-450 Utgard PP;
    /// rounded strokes route through the dedicated `SDF_RECT_FS` (`rect_prog`).
    /// CRITICAL Mali-450 INVARIANT: `highp` float precision avoids half-float UV
    /// quantization artifacts on large font atlases.
    pub const UBER_BATCH_FS: &str = "
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
varying vec2 v_uv;
varying vec4 v_col;
varying float v_mode;
uniform sampler2D u_circle_tex;
uniform sampler2D u_font_tex;
uniform sampler2D u_icon_tex;
void main() {
    if (v_mode < 0.5) {
        gl_FragColor = v_col;
    } else if (v_mode < 1.5) {
        gl_FragColor = vec4(v_col.rgb, texture2D(u_circle_tex, v_uv).a * v_col.a);
    } else if (v_mode < 2.5) {
        gl_FragColor = vec4(v_col.rgb, texture2D(u_font_tex, v_uv).a * v_col.a);
    } else if (v_mode < 3.5) {
        gl_FragColor = vec4(v_col.rgb, texture2D(u_icon_tex, v_uv).a * v_col.a);
    } else {
        gl_FragColor = texture2D(u_icon_tex, v_uv) * v_col;
    }
}
";
}

#[cfg(unix)]
extern "C" {
    fn setenv(name: *const c_char, value: *const c_char, overwrite: c_int) -> c_int;
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
}

#[repr(C)]
union SdlEventRaw {
    event_type: u32,
    raw: [u8; 64],
}

static SDL_WAKE_ALIVE: AtomicBool = AtomicBool::new(false);
static SDL_WAKE_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static SDL_WAKE_EVENT_TYPE: AtomicU32 = AtomicU32::new(0);
static SDL_PUSH_EVENT_FN: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Thread-safe, shutdown-safe event-loop waker: pushes a registered `SDL_USEREVENT`
/// so `WebOsSurface::wait_event_timeout` returns immediately from background threads
/// without busy-polling. Synchronized against `SdlContext::drop` via `SDL_WAKE_ALIVE`
/// + `SDL_WAKE_IN_FLIGHT` so `SDL_Quit`/`dlclose` never races an in-flight `SDL_PushEvent`.
/// Safe no-op in headless/non-SDL mode.
pub fn wake_event_loop() {
    if !SDL_WAKE_ALIVE.load(Ordering::Acquire) {
        return;
    }
    SDL_WAKE_IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
    if !SDL_WAKE_ALIVE.load(Ordering::SeqCst) {
        SDL_WAKE_IN_FLIGHT.fetch_sub(1, Ordering::Release);
        return;
    }
    let ev_type = SDL_WAKE_EVENT_TYPE.load(Ordering::Acquire);
    let ptr = SDL_PUSH_EVENT_FN.load(Ordering::Acquire);
    if ev_type != 0 && !ptr.is_null() {
        unsafe {
            let push_fn: unsafe extern "C" fn(*mut SdlEventRaw) -> c_int = std::mem::transmute(ptr);
            let mut ev = SdlEventRaw { raw: [0u8; 64] };
            ev.event_type = ev_type;
            let _ = push_fn(&mut ev);
        }
    }
    SDL_WAKE_IN_FLIGHT.fetch_sub(1, Ordering::Release);
}

const UBER_MODE_SOLID: u8 = 0;
const UBER_MODE_CIRCLE: u8 = 1;
const UBER_MODE_FONT: u8 = 2;
const UBER_MODE_ICON_ALPHA: u8 = 3;
const UBER_MODE_ICON_RGBA: u8 = 4;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct BatchVert {
    x: f32,
    y: f32,
    u: f32,
    v: f32,
    col: [u8; 4],
    mode: [u8; 4],
}

/// Physical framebuffer scissor rectangle in OpenGL bottom-left pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScissorRect {
    x: c_int,
    y: c_int,
    w: c_int,
    h: c_int,
    top_x0: i32,
    top_y0: i32,
    top_x1: i32,
    top_y1: i32,
}

#[derive(Clone, Copy, Debug)]
enum DrawRunKind {
    /// Branchless `lowp` solid/gradient shader (0 texture fetches, 0 branches, 1 cycle/px on Mali-450).
    Solid,
    UberBatch,
    RgbaTex(c_uint),
    #[allow(dead_code)]
    SdfRect {
        w: f32,
        h: f32,
        radius: f32,
        top: [u8; 4],
        bot: [u8; 4],
        sc: [u8; 4],
        sw: f32,
    },
    RoundedTex {
        tex: c_uint,
        w: f32,
        h: f32,
        radius: f32,
        tint: [u8; 4],
    },
}

#[derive(Clone, Copy, Debug)]
struct DrawRun {
    kind: DrawRunKind,
    start: c_int,
    count: c_int,
    clip: Option<ScissorRect>,
}

#[inline]
fn ndc_x(x: f32) -> f32 {
    x * INV_W2 - 1.0
}

#[inline]
fn ndc_y(y: f32) -> f32 {
    1.0 - y * INV_H2
}

/// Maps typography/locale variants missing from compact TV font atlases to ASCII/Cyrillic equivalents.
pub fn fallback_glyph_char(ch: char) -> char {
    match ch {
        '\u{00A0}' | '\u{2009}' | '\u{202F}' => ' ',
        '\u{201C}' | '\u{201D}' | '\u{201E}' => '"',
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '`' => '\'',
        '\u{2212}' | '\u{2013}' | '\u{2014}' => '-',
        '\u{2116}' => '#',
        '\u{0406}' | '\u{0407}' => 'I',
        '\u{0456}' | '\u{0457}' => 'i',
        '\u{0404}' => '\u{042D}',
        '\u{0454}' => '\u{044D}',
        '\u{0490}' => '\u{0413}',
        '\u{0491}' => '\u{0433}',
        '\u{040E}' => '\u{0423}',
        '\u{045E}' => '\u{0443}',
        _ => ch,
    }
}

#[inline]
fn is_offscreen(x: f32, y: f32, w: f32, h: f32) -> bool {
    w <= 0.0
        || h <= 0.0
        || x + w <= 0.0
        || x >= LOGICAL_WIDTH
        || y + h <= 0.0
        || y >= LOGICAL_HEIGHT
}

/// Generates a pre-baked 128×128 smoothstep-antialiased circle/corner alpha texture
/// for crisp 9-slice filled rounded rectangles without Mali-450 SDF `sqrt()` stalls.
pub fn generate_circle_atlas_128() -> Vec<u8> {
    let mut data = vec![0u8; 128 * 128];
    for y in 0..128 {
        for x in 0..128 {
            let dx = x as f32 - 63.5;
            let dy = y as f32 - 63.5;
            let d = (dx * dx + dy * dy).sqrt() - 62.5;
            let t = (0.5 - d).clamp(0.0, 1.0);
            let a = t * t * (3.0 - 2.0 * t);
            data[y * 128 + x] = (a * 255.0).round() as u8;
        }
    }
    data
}

/// Generates the legacy 64×64 antialiased circle/corner alpha texture (retained for compatibility).
pub fn generate_circle_atlas_64() -> Vec<u8> {
    let mut data = vec![0u8; 64 * 64];
    for y in 0..64 {
        for x in 0..64 {
            let dx = x as f32 - 31.5;
            let dy = y as f32 - 31.5;
            let d = (dx * dx + dy * dy).sqrt() - 30.5;
            let a = (0.5 - d).clamp(0.0, 1.0);
            data[y * 64 + x] = (a * 255.0).round() as u8;
        }
    }
    data
}

struct SdlContext {
    _lib: *mut c_void,
    window: *mut c_void,
    gl_ctx: *mut c_void,
    is_webos: bool,
    poll_event_fn: unsafe extern "C" fn(*mut SdlEventRaw) -> c_int,
    wait_event_timeout_fn: Option<unsafe extern "C" fn(*mut SdlEventRaw, c_int) -> c_int>,
    swap_window_fn: unsafe extern "C" fn(*mut c_void),
    destroy_window_fn: unsafe extern "C" fn(*mut c_void),
    gl_delete_ctx_fn: unsafe extern "C" fn(*mut c_void),
    quit_fn: unsafe extern "C" fn(),
    enable_screensaver_fn: Option<unsafe extern "C" fn()>,
    disable_screensaver_fn: Option<unsafe extern "C" fn()>,
}

impl SdlContext {
    #[cfg(unix)]
    fn open(title: &str, width: i32, height: i32, fullscreen: bool) -> Result<Self> {
        unsafe {
            if fullscreen || is_webos_runtime() {
                for (k, v) in [
                    (b"EGL_PLATFORM\0".as_ptr(), b"wayland\0".as_ptr()),
                    (b"XDG_RUNTIME_DIR\0".as_ptr(), b"/tmp/xdg\0".as_ptr()),
                    (b"XKB_CONFIG_ROOT\0".as_ptr(), b"/usr/share/X11/xkb\0".as_ptr()),
                    (b"WAYLAND_DISPLAY\0".as_ptr(), b"wayland-0\0".as_ptr()),
                ] {
                    setenv(k as *const c_char, v as *const c_char, 0);
                }
            }
            let mut handle = std::ptr::null_mut();
            for lib in [b"libSDL2-2.0.so.0\0".as_ptr(), b"libSDL2.so\0".as_ptr()] {
                handle = dlopen(lib as *const c_char, 1);
                if !handle.is_null() {
                    break;
                }
            }
            if handle.is_null() {
                return Err(Error::Io("libSDL2-2.0.so.0 not found".into()));
            }
            macro_rules! sym {
                ($name:literal, $ty:ty) => {{
                    let p = dlsym(handle, concat!($name, "\0").as_ptr() as *const c_char);
                    if p.is_null() {
                        dlclose(handle);
                        return Err(Error::Io(format!("Missing SDL2 symbol {}", $name)));
                    }
                    std::mem::transmute::<*mut c_void, $ty>(p)
                }};
            }
            macro_rules! opt_sym {
                ($name:literal, $ty:ty) => {{
                    let p = dlsym(handle, concat!($name, "\0").as_ptr() as *const c_char);
                    if p.is_null() {
                        None
                    } else {
                        Some(std::mem::transmute::<*mut c_void, $ty>(p))
                    }
                }};
            }
            let sdl_init = sym!("SDL_Init", unsafe extern "C" fn(c_uint) -> c_int);
            let gl_set_attr = sym!(
                "SDL_GL_SetAttribute",
                unsafe extern "C" fn(c_int, c_int) -> c_int
            );
            let create_window = sym!(
                "SDL_CreateWindow",
                unsafe extern "C" fn(*const c_char, c_int, c_int, c_int, c_int, c_uint) -> *mut c_void
            );
            let gl_create_ctx = sym!(
                "SDL_GL_CreateContext",
                unsafe extern "C" fn(*mut c_void) -> *mut c_void
            );
            let gl_set_swap = opt_sym!(
                "SDL_GL_SetSwapInterval",
                unsafe extern "C" fn(c_int) -> c_int
            );
            let poll_event_fn = sym!(
                "SDL_PollEvent",
                unsafe extern "C" fn(*mut SdlEventRaw) -> c_int
            );
            let wait_event_timeout_fn = opt_sym!(
                "SDL_WaitEventTimeout",
                unsafe extern "C" fn(*mut SdlEventRaw, c_int) -> c_int
            );
            let register_events_fn = opt_sym!(
                "SDL_RegisterEvents",
                unsafe extern "C" fn(c_int) -> u32
            );
            let push_event_raw = dlsym(handle, b"SDL_PushEvent\0".as_ptr() as *const c_char);
            let swap_window_fn = sym!("SDL_GL_SwapWindow", unsafe extern "C" fn(*mut c_void));
            let destroy_window_fn = sym!("SDL_DestroyWindow", unsafe extern "C" fn(*mut c_void));
            let gl_delete_ctx_fn = sym!("SDL_GL_DeleteContext", unsafe extern "C" fn(*mut c_void));
            let quit_fn = sym!("SDL_Quit", unsafe extern "C" fn());
            let enable_screensaver_fn = opt_sym!("SDL_EnableScreenSaver", unsafe extern "C" fn());
            let disable_screensaver_fn = opt_sym!("SDL_DisableScreenSaver", unsafe extern "C" fn());
            let set_hint = sym!(
                "SDL_SetHint",
                unsafe extern "C" fn(*const c_char, *const c_char) -> c_int
            );

            for (k, v) in [
                (b"SDL_WEBOS_ACCESS_POLICY_KEYS_BACK\0".as_ptr(), b"true\0".as_ptr()),
                (b"SDL_WEBOS_ACCESS_POLICY_KEYS_EXIT\0".as_ptr(), b"true\0".as_ptr()),
            ] {
                set_hint(k as *const c_char, v as *const c_char);
            }

            if sdl_init(0x20) != 0 {
                dlclose(handle);
                return Err(Error::Io("SDL_Init(SDL_INIT_VIDEO) failed".into()));
            }
            // RGBA8888 + OpenGL ES 2.0 context profile + opportunistic 4x hardware MSAA
            gl_set_attr(0, 8);
            gl_set_attr(1, 8);
            gl_set_attr(2, 8);
            gl_set_attr(3, 8);
            gl_set_attr(21, 4);
            gl_set_attr(17, 2);
            gl_set_attr(18, 0);
            gl_set_attr(13, 1); // SDL_GL_MULTISAMPLEBUFFERS
            gl_set_attr(14, 4); // SDL_GL_MULTISAMPLESAMPLES

            let c_title_owned = CString::new(title).ok();
            let c_title_ptr = match &c_title_owned {
                Some(cs) => cs.as_ptr(),
                None => b"SpotiRust\0".as_ptr() as *const c_char,
            };
            let flags = 0x02 | 0x04 | if fullscreen { 0x01 } else { 0 };
            let mut window =
                create_window(c_title_ptr, 0x1FFF_0000, 0x1FFF_0000, width, height, flags);
            let mut gl_ctx = if !window.is_null() {
                gl_create_ctx(window)
            } else {
                std::ptr::null_mut()
            };
            // Automatic fallback to MSAA=0 so Mali-450 / headless drivers never fail to boot
            if gl_ctx.is_null() {
                if !window.is_null() {
                    destroy_window_fn(window);
                }
                gl_set_attr(13, 0);
                gl_set_attr(14, 0);
                window =
                    create_window(c_title_ptr, 0x1FFF_0000, 0x1FFF_0000, width, height, flags);
                if window.is_null() {
                    quit_fn();
                    dlclose(handle);
                    return Err(Error::Io("SDL_CreateWindow failed".into()));
                }
                gl_ctx = gl_create_ctx(window);
                if gl_ctx.is_null() {
                    destroy_window_fn(window);
                    quit_fn();
                    dlclose(handle);
                    return Err(Error::Io("SDL_GL_CreateContext failed".into()));
                }
            }
            if let Some(set_swap) = gl_set_swap {
                let _ = set_swap(1);
            }
            if !push_event_raw.is_null() {
                if let Some(reg_fn) = register_events_fn {
                    let ev_type = reg_fn(1);
                    if ev_type != 0 && ev_type != u32::MAX {
                        SDL_PUSH_EVENT_FN.store(push_event_raw, Ordering::Release);
                        SDL_WAKE_EVENT_TYPE.store(ev_type, Ordering::Release);
                        SDL_WAKE_ALIVE.store(true, Ordering::Release);
                    }
                }
            }
            Ok(Self {
                _lib: handle,
                window,
                gl_ctx,
                is_webos: is_webos_runtime(),
                poll_event_fn,
                wait_event_timeout_fn,
                swap_window_fn,
                destroy_window_fn,
                gl_delete_ctx_fn,
                quit_fn,
                enable_screensaver_fn,
                disable_screensaver_fn,
            })
        }
    }

    #[cfg(not(unix))]
    fn open(_title: &str, _width: i32, _height: i32, _fullscreen: bool) -> Result<Self> {
        Err(Error::Io("SDL2 GLES2 requires unix".into()))
    }

    fn decode_raw_event(&self, ev: &SdlEventRaw) -> Option<PlatformEvent> {
        unsafe { decode_sdl_event_bytes(&ev.raw, self.is_webos) }
    }
}

/// Decodes a raw 64-byte `SDL_Event` buffer into a `PlatformEvent`.
/// Supports both LG webOS 3.5 shifted SDL2 event offsets and standard Linux SDL2 offsets.
pub fn decode_sdl_event_bytes(raw: &[u8; 64], webos_abi: bool) -> Option<PlatformEvent> {
    let event_type = u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let wake_type = SDL_WAKE_EVENT_TYPE.load(Ordering::Relaxed);
    if wake_type != 0 && event_type == wake_type {
        return Some(PlatformEvent::Tick);
    }
    match event_type {
        0x100 | 0x101 => Some(PlatformEvent::Quit),
        0x103 => Some(PlatformEvent::Background),
        0x106 => Some(PlatformEvent::Foreground),
        0x200 => {
            let sub = raw[12];
            if sub == 14 {
                Some(PlatformEvent::Quit)
            } else if sub == 5 || sub == 6 {
                let w = i32::from_ne_bytes([raw[16], raw[17], raw[18], raw[19]]);
                let h = i32::from_ne_bytes([raw[20], raw[21], raw[22], raw[23]]);
                if w > 0 && h > 0 {
                    Some(PlatformEvent::Resize(w as u32, h as u32))
                } else {
                    None
                }
            } else {
                None
            }
        }
        0x300 => keymap::decode_sdl_keydown_event(raw, webos_abi),
        0x301 => keymap::decode_sdl_keyup_event(raw, webos_abi),
        0x401 => {
            let off = if webos_abi { 24 } else { 20 };
            let x = i32::from_ne_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
            let y = i32::from_ne_bytes([raw[off + 4], raw[off + 5], raw[off + 6], raw[off + 7]]);
            Some(PlatformEvent::PointerClick { x, y })
        }
        0x403 => {
            let off = if webos_abi { 24 } else { 20 };
            let dy = i32::from_ne_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
            if dy != 0 {
                Some(PlatformEvent::Wheel(dy))
            } else {
                None
            }
        }
        _ => None,
    }
}

impl Drop for SdlContext {
    fn drop(&mut self) {
        SDL_WAKE_ALIVE.store(false, Ordering::SeqCst);
        while SDL_WAKE_IN_FLIGHT.load(Ordering::SeqCst) != 0 {
            std::hint::spin_loop();
            std::thread::yield_now();
        }
        SDL_WAKE_EVENT_TYPE.store(0, Ordering::Release);
        SDL_PUSH_EVENT_FN.store(std::ptr::null_mut(), Ordering::Release);
        unsafe {
            if !self.gl_ctx.is_null() {
                (self.gl_delete_ctx_fn)(self.gl_ctx);
            }
            if !self.window.is_null() {
                (self.destroy_window_fn)(self.window);
            }
            (self.quit_fn)();
            #[cfg(unix)]
            if !self._lib.is_null() {
                let _ = dlclose(self._lib);
            }
        }
    }
}

struct Gles2Context {
    _lib: *mut c_void,
    solid_prog: c_uint,
    uber_prog: c_uint,
    rgba_prog: c_uint,
    rect_prog: c_uint,
    rect_u_size: c_int,
    rect_u_radius: c_int,
    rect_u_top: c_int,
    rect_u_bot: c_int,
    rect_u_stroke_col: c_int,
    rect_u_stroke_w: c_int,

    tex_prog: c_uint,
    tex_u_tint: c_int,
    tex_u_size: c_int,
    tex_u_radius: c_int,

    batch_vbos: [c_uint; 2],
    vbo_idx: usize,
    active_prog: c_uint,
    active_tex: c_uint,

    circle_tex: c_uint,
    font_tex: c_uint,
    icon_tex: c_uint,
    font_tex_w: u32,
    font_tex_h: u32,
    viewport_w: u32,
    viewport_h: u32,
    sdf_top_bot_zero: bool,

    gl_viewport: unsafe extern "C" fn(c_int, c_int, c_int, c_int),
    gl_enable: unsafe extern "C" fn(c_uint),
    gl_disable: unsafe extern "C" fn(c_uint),
    gl_scissor: unsafe extern "C" fn(c_int, c_int, c_int, c_int),
    gl_clear_color: unsafe extern "C" fn(c_float, c_float, c_float, c_float),
    gl_clear: unsafe extern "C" fn(c_uint),
    gl_use_program: unsafe extern "C" fn(c_uint),
    gl_delete_program: Option<unsafe extern "C" fn(c_uint)>,
    gl_enable_vattr: unsafe extern "C" fn(c_uint),
    gl_disable_vattr: unsafe extern "C" fn(c_uint),
    gl_vattr_ptr: unsafe extern "C" fn(c_uint, c_int, c_uint, u8, c_int, *const c_void),
    gl_uniform1f: unsafe extern "C" fn(c_int, c_float),
    gl_uniform2f: unsafe extern "C" fn(c_int, c_float, c_float),
    gl_uniform4f: unsafe extern "C" fn(c_int, c_float, c_float, c_float, c_float),
    gl_draw_arrays: unsafe extern "C" fn(c_uint, c_int, c_int),
    gl_delete_buffers: Option<unsafe extern "C" fn(c_int, *const c_uint)>,
    gl_bind_buffer: unsafe extern "C" fn(c_uint, c_uint),
    gl_buffer_data: unsafe extern "C" fn(c_uint, isize, *const c_void, c_uint),
    gl_gen_textures: unsafe extern "C" fn(c_int, *mut c_uint),
    gl_delete_textures: unsafe extern "C" fn(c_int, *const c_uint),
    gl_bind_texture: unsafe extern "C" fn(c_uint, c_uint),
    gl_active_texture: unsafe extern "C" fn(c_uint),
    gl_tex_param_i: unsafe extern "C" fn(c_uint, c_uint, c_int),
    gl_tex_image_2d: unsafe extern "C" fn(
        c_uint,
        c_int,
        c_int,
        c_int,
        c_int,
        c_int,
        c_uint,
        c_uint,
        *const c_void,
    ),
    gl_tex_sub_image_2d: Option<
        unsafe extern "C" fn(
            c_uint,
            c_int,
            c_int,
            c_int,
            c_int,
            c_int,
            c_uint,
            c_uint,
            *const c_void,
        ),
    >,
    gl_pixel_store_i: unsafe extern "C" fn(c_uint, c_int),
}

impl Gles2Context {
    #[cfg(unix)]
    fn try_init() -> Result<Self> {
        unsafe {
            let mut handle = std::ptr::null_mut();
            for name in [b"libGLESv2.so.2\0".as_ptr(), b"libGLESv2.so\0".as_ptr()] {
                handle = dlopen(name as *const c_char, 1);
                if !handle.is_null() {
                    break;
                }
            }
            if handle.is_null() {
                return Err(Error::Io("libGLESv2.so.2 not found".into()));
            }
            macro_rules! sym {
                ($n:literal, $t:ty) => {{
                    let p = dlsym(handle, concat!($n, "\0").as_ptr() as *const c_char);
                    if p.is_null() {
                        dlclose(handle);
                        return Err(Error::Io(format!("Missing GL symbol {}", $n)));
                    }
                    std::mem::transmute::<*mut c_void, $t>(p)
                }};
            }
            macro_rules! opt_sym {
                ($n:literal, $t:ty) => {{
                    let p = dlsym(handle, concat!($n, "\0").as_ptr() as *const c_char);
                    if p.is_null() {
                        None
                    } else {
                        Some(std::mem::transmute::<*mut c_void, $t>(p))
                    }
                }};
            }

            let gl_create_shader = sym!("glCreateShader", unsafe extern "C" fn(c_uint) -> c_uint);
            let gl_shader_src = sym!(
                "glShaderSource",
                unsafe extern "C" fn(c_uint, c_int, *const *const c_char, *const c_int)
            );
            let gl_compile = sym!("glCompileShader", unsafe extern "C" fn(c_uint));
            let gl_get_shader_iv = opt_sym!(
                "glGetShaderiv",
                unsafe extern "C" fn(c_uint, c_uint, *mut c_int)
            );
            let gl_create_prog = sym!("glCreateProgram", unsafe extern "C" fn() -> c_uint);
            let gl_delete_shader = opt_sym!("glDeleteShader", unsafe extern "C" fn(c_uint));
            let gl_delete_program = opt_sym!("glDeleteProgram", unsafe extern "C" fn(c_uint));
            let gl_attach = sym!("glAttachShader", unsafe extern "C" fn(c_uint, c_uint));
            let gl_bind_attr = sym!(
                "glBindAttribLocation",
                unsafe extern "C" fn(c_uint, c_uint, *const c_char)
            );
            let gl_link = sym!("glLinkProgram", unsafe extern "C" fn(c_uint));
            let gl_get_prog_iv = opt_sym!(
                "glGetProgramiv",
                unsafe extern "C" fn(c_uint, c_uint, *mut c_int)
            );
            let gl_get_uni = sym!(
                "glGetUniformLocation",
                unsafe extern "C" fn(c_uint, *const c_char) -> c_int
            );
            let gl_use_program = sym!("glUseProgram", unsafe extern "C" fn(c_uint));
            let gl_uniform1i = sym!("glUniform1i", unsafe extern "C" fn(c_int, c_int));

            let c_apos = b"a_pos\0".as_ptr() as *const c_char;
            let c_auv = b"a_uv\0".as_ptr() as *const c_char;
            let c_acol = b"a_col\0".as_ptr() as *const c_char;
            let c_amode = b"a_mode\0".as_ptr() as *const c_char;

            let compile_prog = |vs_s: &str, fs_s: &str, has_col: bool, has_mode: bool| -> Result<c_uint> {
                let vs_c = CString::new(vs_s)
                    .map_err(|_| Error::Io("vertex shader contains NUL byte".into()))?;
                let fs_c = CString::new(fs_s)
                    .map_err(|_| Error::Io("fragment shader contains NUL byte".into()))?;
                let vs = gl_create_shader(0x8B31);
                let vp = vs_c.as_ptr();
                gl_shader_src(vs, 1, &vp, std::ptr::null());
                gl_compile(vs);
                if let Some(get_siv) = gl_get_shader_iv {
                    let mut ok: c_int = 0;
                    get_siv(vs, 0x8B81, &mut ok);
                    if ok == 0 {
                        if let Some(del) = gl_delete_shader {
                            del(vs);
                        }
                        return Err(Error::Io("GLES2 vertex shader compile failed".into()));
                    }
                }
                let fs = gl_create_shader(0x8B30);
                let fp = fs_c.as_ptr();
                gl_shader_src(fs, 1, &fp, std::ptr::null());
                gl_compile(fs);
                if let Some(get_siv) = gl_get_shader_iv {
                    let mut ok: c_int = 0;
                    get_siv(fs, 0x8B81, &mut ok);
                    if ok == 0 {
                        if let Some(del) = gl_delete_shader {
                            del(vs);
                            del(fs);
                        }
                        return Err(Error::Io("GLES2 fragment shader compile failed".into()));
                    }
                }
                let p = gl_create_prog();
                gl_attach(p, vs);
                gl_attach(p, fs);
                gl_bind_attr(p, 0, c_apos);
                gl_bind_attr(p, 1, c_auv);
                if has_col {
                    gl_bind_attr(p, 2, c_acol);
                }
                if has_mode {
                    gl_bind_attr(p, 3, c_amode);
                }
                gl_link(p);
                if let Some(del) = gl_delete_shader {
                    del(vs);
                    del(fs);
                }
                if let Some(get_piv) = gl_get_prog_iv {
                    let mut ok: c_int = 0;
                    get_piv(p, 0x8B82, &mut ok);
                    if ok == 0 {
                        if let Some(del_p) = gl_delete_program {
                            del_p(p);
                        }
                        return Err(Error::Io("GLES2 program link failed".into()));
                    }
                }
                Ok(p)
            };

            let solid_prog = compile_prog(shaders::TEX_BATCH_VS, shaders::SOLID_FS, true, false)?;
            let uber_prog = compile_prog(shaders::UBER_BATCH_VS, shaders::UBER_BATCH_FS, true, true)?;
            let rgba_prog = compile_prog(shaders::TEX_BATCH_VS, shaders::RGBA_TEX_FS, true, false)?;
            let rect_prog = compile_prog(shaders::SDF_RECT_VS, shaders::SDF_RECT_FS, false, false)?;
            let tex_prog = compile_prog(shaders::SDF_RECT_VS, shaders::ROUNDED_TEX_FS, false, false)?;

            macro_rules! uni {
                ($p:expr, $n:literal) => {
                    gl_get_uni($p, concat!($n, "\0").as_ptr() as *const c_char)
                };
            }

            let gl_uniform4f = sym!(
                "glUniform4f",
                unsafe extern "C" fn(c_int, c_float, c_float, c_float, c_float)
            );
            let gl_enable = sym!("glEnable", unsafe extern "C" fn(c_uint));
            let gl_blend_func = sym!("glBlendFunc", unsafe extern "C" fn(c_uint, c_uint));
            let gl_blend_func_separate = opt_sym!(
                "glBlendFuncSeparate",
                unsafe extern "C" fn(c_uint, c_uint, c_uint, c_uint)
            );
            let gl_active_texture = sym!("glActiveTexture", unsafe extern "C" fn(c_uint));

            let rect_u_top = uni!(rect_prog, "u_top");
            let rect_u_bot = uni!(rect_prog, "u_bot");
            let tex_u_tex = uni!(tex_prog, "u_tex");
            let tex_u_box_uv = uni!(tex_prog, "u_box_uv");

            gl_use_program(uber_prog);
            gl_uniform1i(uni!(uber_prog, "u_circle_tex"), 0);
            gl_uniform1i(uni!(uber_prog, "u_font_tex"), 1);
            gl_uniform1i(uni!(uber_prog, "u_icon_tex"), 2);
            gl_use_program(rgba_prog);
            gl_uniform1i(uni!(rgba_prog, "u_tex"), 0);
            gl_use_program(rect_prog);
            gl_uniform4f(rect_u_top, 0.0, 0.0, 0.0, 0.0);
            gl_uniform4f(rect_u_bot, 0.0, 0.0, 0.0, 0.0);
            gl_use_program(tex_prog);
            gl_uniform1i(tex_u_tex, 0);
            gl_uniform4f(tex_u_box_uv, 0.0, 0.0, 1.0, 1.0);
            gl_use_program(0);

            let gl_gen_buffers = sym!("glGenBuffers", unsafe extern "C" fn(c_int, *mut c_uint));
            let gl_delete_buffers =
                opt_sym!("glDeleteBuffers", unsafe extern "C" fn(c_int, *const c_uint));
            let gl_bind_buffer = sym!("glBindBuffer", unsafe extern "C" fn(c_uint, c_uint));
            let gl_buffer_data = sym!(
                "glBufferData",
                unsafe extern "C" fn(c_uint, isize, *const c_void, c_uint)
            );
            let mut batch_vbos: [c_uint; 2] = [0, 0];
            gl_gen_buffers(2, batch_vbos.as_mut_ptr());

            let gl_disable = sym!("glDisable", unsafe extern "C" fn(c_uint));
            gl_disable(0x0BD0); // GL_DITHER
            gl_disable(0x0B71); // GL_DEPTH_TEST
            gl_enable(0x0BE2); // GL_BLEND (enabled permanently)
            if let Some(bfs) = gl_blend_func_separate {
                bfs(0x0302, 0x0303, 0x0001, 0x0303);
            } else {
                gl_blend_func(0x0302, 0x0303);
            }

            let gl_gen_textures = sym!("glGenTextures", unsafe extern "C" fn(c_int, *mut c_uint));
            let gl_delete_textures =
                sym!("glDeleteTextures", unsafe extern "C" fn(c_int, *const c_uint));
            let gl_bind_texture = sym!("glBindTexture", unsafe extern "C" fn(c_uint, c_uint));
            let gl_tex_param_i =
                sym!("glTexParameteri", unsafe extern "C" fn(c_uint, c_uint, c_int));
            let gl_tex_image_2d = sym!(
                "glTexImage2D",
                unsafe extern "C" fn(
                    c_uint,
                    c_int,
                    c_int,
                    c_int,
                    c_int,
                    c_int,
                    c_uint,
                    c_uint,
                    *const c_void,
                )
            );
            let gl_tex_sub_image_2d = opt_sym!(
                "glTexSubImage2D",
                unsafe extern "C" fn(
                    c_uint,
                    c_int,
                    c_int,
                    c_int,
                    c_int,
                    c_int,
                    c_uint,
                    c_uint,
                    *const c_void,
                )
            );
            let gl_pixel_store_i = sym!("glPixelStorei", unsafe extern "C" fn(c_uint, c_int));

            gl_pixel_store_i(0x0CF5, 1);

            // Pre-baked 128x128 smoothstep-antialiased circle / 9-slice corner alpha texture
            let mut circle_tex: c_uint = 0;
            gl_gen_textures(1, &mut circle_tex);
            gl_bind_texture(0x0DE1, circle_tex);
            gl_tex_param_i(0x0DE1, 0x2801, 0x2601);
            gl_tex_param_i(0x0DE1, 0x2800, 0x2601);
            gl_tex_param_i(0x0DE1, 0x2802, 0x812F);
            gl_tex_param_i(0x0DE1, 0x2803, 0x812F);
            let circle_alpha = generate_circle_atlas_128();
            gl_tex_image_2d(
                0x0DE1,
                0,
                0x1906,
                128,
                128,
                0,
                0x1906,
                0x1401,
                circle_alpha.as_ptr() as *const c_void,
            );

            // 1x1 white placeholder alpha font texture & RGBA icon texture until uploaded
            let mut font_tex: c_uint = 0;
            gl_gen_textures(1, &mut font_tex);
            gl_bind_texture(0x0DE1, font_tex);
            gl_tex_param_i(0x0DE1, 0x2801, 0x2601);
            gl_tex_param_i(0x0DE1, 0x2800, 0x2601);
            gl_tex_param_i(0x0DE1, 0x2802, 0x812F);
            gl_tex_param_i(0x0DE1, 0x2803, 0x812F);
            let one_alpha: [u8; 1] = [255];
            gl_tex_image_2d(
                0x0DE1,
                0,
                0x1906,
                1,
                1,
                0,
                0x1906,
                0x1401,
                one_alpha.as_ptr() as *const c_void,
            );

            let mut icon_tex: c_uint = 0;
            gl_gen_textures(1, &mut icon_tex);
            gl_bind_texture(0x0DE1, icon_tex);
            gl_tex_param_i(0x0DE1, 0x2801, 0x2601);
            gl_tex_param_i(0x0DE1, 0x2800, 0x2601);
            gl_tex_param_i(0x0DE1, 0x2802, 0x812F);
            gl_tex_param_i(0x0DE1, 0x2803, 0x812F);
            let one_rgba: [u8; 4] = [255, 255, 255, 255];
            gl_tex_image_2d(
                0x0DE1,
                0,
                0x1908,
                1,
                1,
                0,
                0x1908,
                0x1401,
                one_rgba.as_ptr() as *const c_void,
            );

            // Bind static atlases once to dedicated texture units 1 & 2, leaving unit 0 active
            gl_active_texture(0x84C1); // GL_TEXTURE1 = font_tex
            gl_bind_texture(0x0DE1, font_tex);
            gl_active_texture(0x84C2); // GL_TEXTURE2 = icon_tex
            gl_bind_texture(0x0DE1, icon_tex);
            gl_active_texture(0x84C0); // GL_TEXTURE0 = circle_tex / dynamic art
            gl_bind_texture(0x0DE1, circle_tex);

            let gl_scissor = sym!("glScissor", unsafe extern "C" fn(c_int, c_int, c_int, c_int));

            Ok(Self {
                _lib: handle,
                solid_prog,
                uber_prog,
                rgba_prog,
                rect_prog,
                rect_u_size: uni!(rect_prog, "u_size"),
                rect_u_radius: uni!(rect_prog, "u_radius"),
                rect_u_top,
                rect_u_bot,
                rect_u_stroke_col: uni!(rect_prog, "u_stroke_col"),
                rect_u_stroke_w: uni!(rect_prog, "u_stroke_w"),
                tex_prog,
                tex_u_tint: uni!(tex_prog, "u_tint"),
                tex_u_size: uni!(tex_prog, "u_size"),
                tex_u_radius: uni!(tex_prog, "u_radius"),
                batch_vbos,
                vbo_idx: 0,
                active_prog: 0,
                active_tex: circle_tex,
                circle_tex,
                font_tex,
                icon_tex,
                font_tex_w: 1,
                font_tex_h: 1,
                viewport_w: 0,
                viewport_h: 0,
                sdf_top_bot_zero: true,
                gl_viewport: sym!("glViewport", unsafe extern "C" fn(c_int, c_int, c_int, c_int)),
                gl_enable,
                gl_disable,
                gl_scissor,
                gl_clear_color: sym!(
                    "glClearColor",
                    unsafe extern "C" fn(c_float, c_float, c_float, c_float)
                ),
                gl_clear: sym!("glClear", unsafe extern "C" fn(c_uint)),
                gl_use_program,
                gl_delete_program,
                gl_enable_vattr: sym!("glEnableVertexAttribArray", unsafe extern "C" fn(c_uint)),
                gl_disable_vattr: sym!("glDisableVertexAttribArray", unsafe extern "C" fn(c_uint)),
                gl_vattr_ptr: sym!(
                    "glVertexAttribPointer",
                    unsafe extern "C" fn(c_uint, c_int, c_uint, u8, c_int, *const c_void)
                ),
                gl_uniform1f: sym!("glUniform1f", unsafe extern "C" fn(c_int, c_float)),
                gl_uniform2f: sym!("glUniform2f", unsafe extern "C" fn(c_int, c_float, c_float)),
                gl_uniform4f,
                gl_draw_arrays: sym!("glDrawArrays", unsafe extern "C" fn(c_uint, c_int, c_int)),
                gl_delete_buffers,
                gl_bind_buffer,
                gl_buffer_data,
                gl_gen_textures,
                gl_delete_textures,
                gl_bind_texture,
                gl_active_texture,
                gl_tex_param_i,
                gl_tex_image_2d,
                gl_tex_sub_image_2d,
                gl_pixel_store_i,
            })
        }
    }

    #[cfg(not(unix))]
    fn try_init() -> Result<Self> {
        Err(Error::Io("GLES2 requires unix".into()))
    }

    #[inline]
    unsafe fn use_prog(&mut self, prog: c_uint) {
        if self.active_prog != prog {
            (self.gl_use_program)(prog);
            self.active_prog = prog;
        }
    }

    #[inline]
    unsafe fn bind_tex(&mut self, tex: c_uint) {
        if self.active_tex != tex {
            (self.gl_bind_texture)(0x0DE1, tex);
            self.active_tex = tex;
        }
    }
}

impl Drop for Gles2Context {
    fn drop(&mut self) {
        unsafe {
            let static_tex = [self.circle_tex, self.font_tex, self.icon_tex];
            (self.gl_delete_textures)(static_tex.len() as c_int, static_tex.as_ptr());
            if let Some(del_buf) = self.gl_delete_buffers {
                del_buf(2, self.batch_vbos.as_ptr());
            }
            if let Some(del_prog) = self.gl_delete_program {
                del_prog(self.solid_prog);
                del_prog(self.uber_prog);
                del_prog(self.rgba_prog);
                del_prog(self.rect_prog);
                del_prog(self.tex_prog);
            }
            #[cfg(unix)]
            if !self._lib.is_null() {
                let _ = dlclose(self._lib);
            }
        }
    }
}

/// Native 1280×720 EGL + GLES2 Mali-450 surface with double-buffered VBO ring,
/// 9-slice `circle_tex`, `SdfRect` focus stroke shader, `highp` UV font shader,
/// zero-allocation steady-state frame flush, and safe headless CI fallback.
/// Maximum number of album/artist cover GL textures kept resident in the LRU cache.
pub const MAX_CACHED_TEXTURES: usize = 64;
/// Maximum GPU texture memory budget (12 MiB) for resident cover textures on LG webOS 3.5.
pub const MAX_TEXTURE_CACHE_BYTES: usize = 12 * 1024 * 1024;

pub struct WebOsSurface {
    // CRITICAL INVARIANT: `gl` MUST be declared before `sdl` so GL resources
    // (textures, VBOs, shader programs) are always destroyed while the EGL/GLES2
    // context in `sdl` is still alive.
    gl: Option<Gles2Context>,
    sdl: Option<SdlContext>,
    width: u32,
    height: u32,
    batch_verts: Vec<BatchVert>,
    runs: Vec<DrawRun>,
    clip_stack: Vec<ScissorRect>,
    textures: LruCache<u64, c_uint>,
    next_headless_tex: c_uint,
}

impl WebOsSurface {
    /// Opens a native 1280×720 LG webOS SDL2 + GLES2 surface.
    /// On LG webOS runtime, dimensions are clamped to `NATIVE_WIDTH`×`NATIVE_HEIGHT` (1280×720).
    pub fn open(title: &str, width: u32, height: u32, fullscreen: bool) -> Result<Self> {
        let (w, h) = if is_webos_runtime() {
            (width.clamp(1, NATIVE_WIDTH), height.clamp(1, NATIVE_HEIGHT))
        } else {
            (width.max(1), height.max(1))
        };
        let sdl = SdlContext::open(title, w as i32, h as i32, fullscreen)?;
        let gl = Gles2Context::try_init()?;
        Ok(Self {
            gl: Some(gl),
            sdl: Some(sdl),
            width: w,
            height: h,
            batch_verts: Vec::with_capacity(4096),
            runs: Vec::with_capacity(128),
            clip_stack: Vec::with_capacity(8),
            textures: LruCache::new(MAX_CACHED_TEXTURES, MAX_TEXTURE_CACHE_BYTES),
            next_headless_tex: 10,
        })
    }

    /// Opens native SDL2 + GLES2 surface if available, otherwise falls back
    /// cleanly to a safe headless no-op surface (for host/CI testing).
    pub fn open_or_headless(title: &str, width: u32, height: u32, fullscreen: bool) -> Self {
        match Self::open(title, width, height, fullscreen) {
            Ok(s) => s,
            Err(_) => Self::headless_with_size(width, height),
        }
    }

    /// Creates a safe headless 1280×720 surface for CI/unit tests without a display.
    pub fn headless() -> Self {
        Self::headless_with_size(NATIVE_WIDTH, NATIVE_HEIGHT)
    }

    pub fn headless_with_size(width: u32, height: u32) -> Self {
        Self {
            gl: None,
            sdl: None,
            width: width.max(1),
            height: height.max(1),
            batch_verts: Vec::with_capacity(4096),
            runs: Vec::with_capacity(128),
            clip_stack: Vec::with_capacity(8),
            textures: LruCache::new(MAX_CACHED_TEXTURES, MAX_TEXTURE_CACHE_BYTES),
            next_headless_tex: 10,
        }
    }

    pub fn is_headless(&self) -> bool {
        self.gl.is_none() || self.sdl.is_none()
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn set_screensaver_enabled(&self, enabled: bool) {
        if let Some(ref sdl) = self.sdl {
            unsafe {
                if enabled {
                    if let Some(f) = sdl.enable_screensaver_fn {
                        f();
                    }
                } else if let Some(f) = sdl.disable_screensaver_fn {
                    f();
                }
            }
        }
    }

    pub fn poll_event(&mut self) -> Option<PlatformEvent> {
        let sdl = match self.sdl.as_ref() {
            Some(s) => s,
            None => return None,
        };
        unsafe {
            let mut ev = SdlEventRaw { raw: [0u8; 64] };
            while (sdl.poll_event_fn)(&mut ev) != 0 {
                if let Some(pe) = sdl.decode_raw_event(&ev) {
                    if let PlatformEvent::Resize(w, h) = pe {
                        self.width = w;
                        self.height = h;
                    }
                    return Some(pe);
                }
            }
        }
        None
    }

    pub fn wait_event_timeout(&mut self, timeout_ms: i32) -> Option<PlatformEvent> {
        let (wait_fn, is_webos) = match self.sdl.as_ref() {
            Some(s) => (s.wait_event_timeout_fn, s.is_webos),
            None => return None,
        };
        if let Some(wf) = wait_fn {
            unsafe {
                let mut ev = SdlEventRaw { raw: [0u8; 64] };
                if wf(&mut ev, timeout_ms) != 0 {
                    if let Some(pe) = decode_sdl_event_bytes(&ev.raw, is_webos) {
                        if let PlatformEvent::Resize(w, h) = pe {
                            self.width = w;
                            self.height = h;
                        }
                        return Some(pe);
                    }
                    return self.poll_event();
                }
            }
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(timeout_ms.max(1) as u64));
        self.poll_event()
    }

    pub fn swap_buffers(&mut self) {
        if let Some(ref sdl) = self.sdl {
            unsafe {
                (sdl.swap_window_fn)(sdl.window);
            }
        }
    }

    /// Uploads an alpha-only font atlas to `font_tex` (unit 1).
    /// Uses `glTexSubImage2D` when dimensions match to avoid VRAM reallocation on Mali-450.
    pub fn upload_font_atlas(&mut self, width: u32, height: u32, alpha: &[u8]) {
        if width == 0 || height == 0 || alpha.len() < (width as usize) * (height as usize) {
            return;
        }
        if let Some(ref mut gl) = self.gl {
            unsafe {
                (gl.gl_active_texture)(0x84C1); // GL_TEXTURE1 = font_tex
                (gl.gl_bind_texture)(0x0DE1, gl.font_tex);
                if gl.font_tex_w == width && gl.font_tex_h == height {
                    if let Some(sub) = gl.gl_tex_sub_image_2d {
                        sub(
                            0x0DE1,
                            0,
                            0,
                            0,
                            width as c_int,
                            height as c_int,
                            0x1906,
                            0x1401,
                            alpha.as_ptr() as *const c_void,
                        );
                        (gl.gl_active_texture)(0x84C0);
                        return;
                    }
                }
                (gl.gl_tex_image_2d)(
                    0x0DE1,
                    0,
                    0x1906,
                    width as c_int,
                    height as c_int,
                    0,
                    0x1906,
                    0x1401,
                    alpha.as_ptr() as *const c_void,
                );
                gl.font_tex_w = width;
                gl.font_tex_h = height;
                (gl.gl_active_texture)(0x84C0);
            }
        }
    }

    /// Uploads an RGBA icon atlas to `icon_tex` (unit 2).
    pub fn upload_icon_atlas(&mut self, width: u32, height: u32, rgba: &[u8]) {
        if width == 0 || height == 0 || rgba.len() < (width as usize) * (height as usize) * 4 {
            return;
        }
        if let Some(ref mut gl) = self.gl {
            unsafe {
                (gl.gl_active_texture)(0x84C2); // GL_TEXTURE2 = icon_tex
                (gl.gl_bind_texture)(0x0DE1, gl.icon_tex);
                (gl.gl_tex_image_2d)(
                    0x0DE1,
                    0,
                    0x1908,
                    width as c_int,
                    height as c_int,
                    0,
                    0x1908,
                    0x1401,
                    rgba.as_ptr() as *const c_void,
                );
                (gl.gl_active_texture)(0x84C0);
            }
        }
    }

    pub fn has_texture(&self, texture_id: u64) -> bool {
        self.textures.contains_key(&texture_id)
    }

    /// Uploads a decoded RGBA cover art or avatar image under `texture_id` with LRU VRAM budgeting.
    pub fn upload_rgba_texture(&mut self, texture_id: u64, img: &RgbaImage) {
        if self.textures.contains_key(&texture_id) || img.width == 0 || img.height == 0 {
            return;
        }
        let size_bytes = match (img.width as usize)
            .checked_mul(img.height as usize)
            .and_then(|px| px.checked_mul(4))
        {
            Some(sz) if img.data.len() >= sz => sz,
            _ => return,
        };
        if let Some(ref mut gl) = self.gl {
            unsafe {
                let mut tex: c_uint = 0;
                (gl.gl_gen_textures)(1, &mut tex);
                (gl.gl_active_texture)(0x84C0);
                gl.bind_tex(tex);
                (gl.gl_pixel_store_i)(0x0CF5, 1);
                (gl.gl_tex_param_i)(0x0DE1, 0x2801, 0x2601);
                (gl.gl_tex_param_i)(0x0DE1, 0x2800, 0x2601);
                (gl.gl_tex_param_i)(0x0DE1, 0x2802, 0x812F);
                (gl.gl_tex_param_i)(0x0DE1, 0x2803, 0x812F);
                (gl.gl_tex_image_2d)(
                    0x0DE1,
                    0,
                    0x1908,
                    img.width as c_int,
                    img.height as c_int,
                    0,
                    0x1908,
                    0x1401,
                    img.data.as_ptr() as *const c_void,
                );
                let evicted = self.textures.insert(texture_id, tex, size_bytes);
                if !evicted.is_empty() {
                    (gl.gl_delete_textures)(evicted.len() as c_int, evicted.as_ptr());
                }
            }
        } else {
            let tex = self.next_headless_tex;
            self.next_headless_tex = self.next_headless_tex.wrapping_add(1).max(10);
            let _ = self.textures.insert(texture_id, tex, size_bytes);
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn push_quad(
        &mut self,
        kind: DrawRunKind,
        mode: u8,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        u0: f32,
        v0: f32,
        u1: f32,
        v1: f32,
        top: [u8; 4],
        bot: [u8; 4],
    ) {
        let start = self.batch_verts.len() as c_int;
        let m = [mode, 0, 0, 0];
        self.batch_verts.extend_from_slice(&[
            BatchVert { x: x0, y: y0, u: u0, v: v0, col: top, mode: m },
            BatchVert { x: x1, y: y0, u: u1, v: v0, col: top, mode: m },
            BatchVert { x: x0, y: y1, u: u0, v: v1, col: bot, mode: m },
            BatchVert { x: x1, y: y0, u: u1, v: v0, col: top, mode: m },
            BatchVert { x: x1, y: y1, u: u1, v: v1, col: bot, mode: m },
            BatchVert { x: x0, y: y1, u: u0, v: v1, col: bot, mode: m },
        ]);
        let clip = self.clip_stack.last().copied();
        if let Some(last) = self.runs.last_mut() {
            let can_merge = last.clip == clip
                && match (last.kind, kind) {
                    (DrawRunKind::Solid, DrawRunKind::Solid) => true,
                    (DrawRunKind::UberBatch, DrawRunKind::UberBatch) => true,
                    (DrawRunKind::RgbaTex(lt), DrawRunKind::RgbaTex(t)) => lt == t,
                    _ => false,
                };
            if can_merge {
                last.count += 6;
                return;
            }
        }
        self.runs.push(DrawRun {
            kind,
            start,
            count: 6,
            clip,
        });
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn push_solid_quad_pts(
        &mut self,
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        cx: f32,
        cy: f32,
        dx: f32,
        dy: f32,
        col_ab: [u8; 4],
        col_cd: [u8; 4],
    ) {
        let start = self.batch_verts.len() as c_int;
        let m = [UBER_MODE_SOLID, 0, 0, 0];
        self.batch_verts.extend_from_slice(&[
            BatchVert { x: ax, y: ay, u: 0.5, v: 0.5, col: col_ab, mode: m },
            BatchVert { x: bx, y: by, u: 0.5, v: 0.5, col: col_ab, mode: m },
            BatchVert { x: cx, y: cy, u: 0.5, v: 0.5, col: col_cd, mode: m },
            BatchVert { x: bx, y: by, u: 0.5, v: 0.5, col: col_ab, mode: m },
            BatchVert { x: dx, y: dy, u: 0.5, v: 0.5, col: col_cd, mode: m },
            BatchVert { x: cx, y: cy, u: 0.5, v: 0.5, col: col_cd, mode: m },
        ]);
        let clip = self.clip_stack.last().copied();
        if let Some(last) = self.runs.last_mut() {
            if last.clip == clip && matches!(last.kind, DrawRunKind::Solid) {
                last.count += 6;
                return;
            }
        }
        self.runs.push(DrawRun {
            kind: DrawRunKind::Solid,
            start,
            count: 6,
            clip,
        });
    }

    /// Tessellates a rounded `StrokeRect` (`radius >= 2.0`) directly into branchless `Solid`
    /// as a hollow antialiased border ring (4 straight edge strips + 4×8 precomputed corner arc
    /// segments with 1px outer & inner alpha-feathered AA fringes), eliminating `SdfRect` shader
    /// switches and hollow-interior `sqrt()` overdraw on Mali-450.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn push_rounded_stroke_rect(
        &mut self,
        rx: f32,
        ry: f32,
        rw: f32,
        rh: f32,
        radius: f32,
        sw: f32,
        color: [u8; 4],
    ) {
        const STROKE_ARC_SEGS: usize = 8;
        // Precomputed (cos(theta), sin(theta)) for theta = 0, 11.25, 22.5, 33.75, 45, 56.25, 67.5, 78.75, 90 deg
        const STROKE_ARC_CS: [(f32, f32); STROKE_ARC_SEGS + 1] = [
            (1.0, 0.0),
            (0.9807853, 0.19509032),
            (0.9238795, 0.38268343),
            (0.8314696, 0.55557024),
            (0.70710677, 0.70710677),
            (0.55557024, 0.8314696),
            (0.38268343, 0.9238795),
            (0.19509032, 0.9807853),
            (0.0, 1.0),
        ];

        let sw = sw.min(rw * 0.5).min(rh * 0.5);
        let r_out = radius.min(rw * 0.5).min(rh * 0.5);
        let r_in = (r_out - sw).max(0.0);
        let aa = 1.0f32;
        let r_out_aa = r_out + aa;
        let r_in_aa = (r_in - aa).max(0.0);
        let clear = [color[0], color[1], color[2], 0];

        // 4 straight edge strips between the corner arcs (core + 1px outer & inner AA fringes)
        if rw > r_out * 2.0 {
            let ex0 = ndc_x(rx + r_out);
            let ex1 = ndc_x(rx + rw - r_out);
            self.push_quad(DrawRunKind::Solid, UBER_MODE_SOLID, ex0, ndc_y(ry - aa), ex1, ndc_y(ry), 0.5, 0.5, 0.5, 0.5, clear, color);
            self.push_quad(DrawRunKind::Solid, UBER_MODE_SOLID, ex0, ndc_y(ry), ex1, ndc_y(ry + sw), 0.5, 0.5, 0.5, 0.5, color, color);
            self.push_quad(DrawRunKind::Solid, UBER_MODE_SOLID, ex0, ndc_y(ry + sw), ex1, ndc_y(ry + sw + aa), 0.5, 0.5, 0.5, 0.5, color, clear);
            self.push_quad(DrawRunKind::Solid, UBER_MODE_SOLID, ex0, ndc_y(ry + rh - sw - aa), ex1, ndc_y(ry + rh - sw), 0.5, 0.5, 0.5, 0.5, clear, color);
            self.push_quad(DrawRunKind::Solid, UBER_MODE_SOLID, ex0, ndc_y(ry + rh - sw), ex1, ndc_y(ry + rh), 0.5, 0.5, 0.5, 0.5, color, color);
            self.push_quad(DrawRunKind::Solid, UBER_MODE_SOLID, ex0, ndc_y(ry + rh), ex1, ndc_y(ry + rh + aa), 0.5, 0.5, 0.5, 0.5, color, clear);
        }
        if rh > r_out * 2.0 {
            let ey0 = ndc_y(ry + r_out);
            let ey1 = ndc_y(ry + rh - r_out);
            self.push_solid_quad_pts(ndc_x(rx - aa), ey0, ndc_x(rx - aa), ey1, ndc_x(rx), ey0, ndc_x(rx), ey1, clear, color);
            self.push_quad(DrawRunKind::Solid, UBER_MODE_SOLID, ndc_x(rx), ey0, ndc_x(rx + sw), ey1, 0.5, 0.5, 0.5, 0.5, color, color);
            self.push_solid_quad_pts(ndc_x(rx + sw), ey0, ndc_x(rx + sw), ey1, ndc_x(rx + sw + aa), ey0, ndc_x(rx + sw + aa), ey1, color, clear);
            self.push_solid_quad_pts(ndc_x(rx + rw - sw - aa), ey0, ndc_x(rx + rw - sw - aa), ey1, ndc_x(rx + rw - sw), ey0, ndc_x(rx + rw - sw), ey1, clear, color);
            self.push_quad(DrawRunKind::Solid, UBER_MODE_SOLID, ndc_x(rx + rw - sw), ey0, ndc_x(rx + rw), ey1, 0.5, 0.5, 0.5, 0.5, color, color);
            self.push_solid_quad_pts(ndc_x(rx + rw), ey0, ndc_x(rx + rw), ey1, ndc_x(rx + rw + aa), ey0, ndc_x(rx + rw + aa), ey1, color, clear);
        }

        // 4 rounded corner arc rings (8 segments per 90° quadrant + 1px outer & inner AA fringes)
        let corners = [
            (rx + r_out, ry + r_out, -1.0f32, -1.0f32),           // Top-Left
            (rx + rw - r_out, ry + r_out, 1.0f32, -1.0f32),       // Top-Right
            (rx + rw - r_out, ry + rh - r_out, 1.0f32, 1.0f32),   // Bottom-Right
            (rx + r_out, ry + rh - r_out, -1.0f32, 1.0f32),       // Bottom-Left
        ];
        for (cx, cy, sx, sy) in corners {
            let (c0, s0) = STROKE_ARC_CS[0];
            let mut oax0 = ndc_x(cx + sx * c0 * r_out_aa);
            let mut oay0 = ndc_y(cy + sy * s0 * r_out_aa);
            let mut ox0 = ndc_x(cx + sx * c0 * r_out);
            let mut oy0 = ndc_y(cy + sy * s0 * r_out);
            let mut ix0 = ndc_x(cx + sx * c0 * r_in);
            let mut iy0 = ndc_y(cy + sy * s0 * r_in);
            let mut iax0 = ndc_x(cx + sx * c0 * r_in_aa);
            let mut iay0 = ndc_y(cy + sy * s0 * r_in_aa);
            for &(c1, s1) in &STROKE_ARC_CS[1..] {
                let oax1 = ndc_x(cx + sx * c1 * r_out_aa);
                let oay1 = ndc_y(cy + sy * s1 * r_out_aa);
                let ox1 = ndc_x(cx + sx * c1 * r_out);
                let oy1 = ndc_y(cy + sy * s1 * r_out);
                let ix1 = ndc_x(cx + sx * c1 * r_in);
                let iy1 = ndc_y(cy + sy * s1 * r_in);
                let iax1 = ndc_x(cx + sx * c1 * r_in_aa);
                let iay1 = ndc_y(cy + sy * s1 * r_in_aa);
                self.push_solid_quad_pts(oax0, oay0, oax1, oay1, ox0, oy0, ox1, oy1, clear, color);
                self.push_solid_quad_pts(ox0, oy0, ox1, oy1, ix0, iy0, ix1, iy1, color, color);
                if r_in > 0.0 {
                    self.push_solid_quad_pts(ix0, iy0, ix1, iy1, iax0, iay0, iax1, iay1, color, clear);
                }
                oax0 = oax1;
                oay0 = oay1;
                ox0 = ox1;
                oy0 = oy1;
                ix0 = ix1;
                iy0 = iy1;
                iax0 = iax1;
                iay0 = iay1;
            }
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn push_9slice_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        top: [u8; 4],
        bot: [u8; 4],
    ) {
        let r = radius.min(w * 0.5).min(h * 0.5);
        if r < 1.0 {
            self.push_quad(
                DrawRunKind::Solid,
                UBER_MODE_SOLID,
                ndc_x(x),
                ndc_y(y),
                ndc_x(x + w),
                ndc_y(y + h),
                0.5,
                0.5,
                0.5,
                0.5,
                top,
                bot,
            );
            return;
        }
        let k = DrawRunKind::UberBatch;
        let lerp_col = |t: f32| -> [u8; 4] {
            [
                (top[0] as f32 + (bot[0] as f32 - top[0] as f32) * t).round() as u8,
                (top[1] as f32 + (bot[1] as f32 - top[1] as f32) * t).round() as u8,
                (top[2] as f32 + (bot[2] as f32 - top[2] as f32) * t).round() as u8,
                (top[3] as f32 + (bot[3] as f32 - top[3] as f32) * t).round() as u8,
            ]
        };
        let c_top_mid = if top == bot { top } else { lerp_col(r / h) };
        let c_bot_mid = if top == bot { bot } else { lerp_col((h - r) / h) };

        let x0 = ndc_x(x);
        let x1 = ndc_x(x + r);
        let x2 = ndc_x(x + w - r);
        let x3 = ndc_x(x + w);
        let y0 = ndc_y(y);
        let y1 = ndc_y(y + r);
        let y2 = ndc_y(y + h - r);
        let y3 = ndc_y(y + h);

        // 4 antialiased corners from pre-baked 64x64 circle_tex (unit 0, mode 1)
        self.push_quad(k, UBER_MODE_CIRCLE, x0, y0, x1, y1, 0.0, 0.0, 0.5, 0.5, top, c_top_mid);
        self.push_quad(k, UBER_MODE_CIRCLE, x2, y0, x3, y1, 0.5, 0.0, 1.0, 0.5, top, c_top_mid);
        self.push_quad(k, UBER_MODE_CIRCLE, x0, y2, x1, y3, 0.0, 0.5, 0.5, 1.0, c_bot_mid, bot);
        self.push_quad(k, UBER_MODE_CIRCLE, x2, y2, x3, y3, 0.5, 0.5, 1.0, 1.0, c_bot_mid, bot);
        // 3 interior non-overlapping strips using branchless solid mode (mode 0)
        if w > r * 2.0 {
            self.push_quad(k, UBER_MODE_SOLID, x1, y0, x2, y1, 0.5, 0.5, 0.5, 0.5, top, c_top_mid);
            self.push_quad(k, UBER_MODE_SOLID, x1, y2, x2, y3, 0.5, 0.5, 0.5, 0.5, c_bot_mid, bot);
        }
        if h > r * 2.0 {
            self.push_quad(k, UBER_MODE_SOLID, x0, y1, x3, y2, 0.5, 0.5, 0.5, 0.5, c_top_mid, c_bot_mid);
        }
    }

    /// Builds the CPU-side vertex batch and draw runs for a slice of `DrawCmd`s
    /// with zero per-frame heap allocations once warmed up.
    pub fn build_batch_with_atlases<F, I>(
        &mut self,
        commands: &[DrawCmd],
        mut glyph_lookup: F,
        mut icon_lookup: I,
    ) where
        F: FnMut(char, bool, f32) -> Option<GlyphUv>,
        I: FnMut(usize) -> Option<IconUv>,
    {
        self.batch_verts.clear();
        self.runs.clear();
        self.clip_stack.clear();

        for cmd in commands {
            match cmd {
                DrawCmd::Rect {
                    x,
                    y,
                    w,
                    h,
                    radius,
                    color,
                } => {
                    if color[3] == 0 || is_offscreen(*x, *y, *w, *h) {
                        continue;
                    }
                    self.push_9slice_rounded_rect(*x, *y, *w, *h, *radius, *color, *color);
                }
                DrawCmd::StrokeRect {
                    x,
                    y,
                    w,
                    h,
                    radius,
                    width,
                    color,
                } => {
                    let sw = *width;
                    if sw < 0.05 || color[3] == 0 {
                        continue;
                    }
                    let rx = *x - sw;
                    let ry = *y - sw;
                    let rw = *w + sw * 2.0;
                    let rh = *h + sw * 2.0;
                    if is_offscreen(rx, ry, rw, rh) {
                        continue;
                    }
                    if *radius >= 2.0 {
                        self.push_rounded_stroke_rect(rx, ry, rw, rh, *radius, sw, *color);
                    } else {
                        let side_h = (rh - sw * 2.0).max(0.0);
                        self.push_quad(
                            DrawRunKind::Solid,
                            UBER_MODE_SOLID,
                            ndc_x(rx),
                            ndc_y(ry),
                            ndc_x(rx + rw),
                            ndc_y(ry + sw),
                            0.5,
                            0.5,
                            0.5,
                            0.5,
                            *color,
                            *color,
                        );
                        self.push_quad(
                            DrawRunKind::Solid,
                            UBER_MODE_SOLID,
                            ndc_x(rx),
                            ndc_y(ry + rh - sw),
                            ndc_x(rx + rw),
                            ndc_y(ry + rh),
                            0.5,
                            0.5,
                            0.5,
                            0.5,
                            *color,
                            *color,
                        );
                        if side_h > 0.0 {
                            self.push_quad(
                                DrawRunKind::Solid,
                                UBER_MODE_SOLID,
                                ndc_x(rx),
                                ndc_y(ry + sw),
                                ndc_x(rx + sw),
                                ndc_y(ry + sw + side_h),
                                0.5,
                                0.5,
                                0.5,
                                0.5,
                                *color,
                                *color,
                            );
                            self.push_quad(
                                DrawRunKind::Solid,
                                UBER_MODE_SOLID,
                                ndc_x(rx + rw - sw),
                                ndc_y(ry + sw),
                                ndc_x(rx + rw),
                                ndc_y(ry + sw + side_h),
                                0.5,
                                0.5,
                                0.5,
                                0.5,
                                *color,
                                *color,
                            );
                        }
                    }
                }
                DrawCmd::GradientRect {
                    x,
                    y,
                    w,
                    h,
                    top_color,
                    bottom_color,
                } => {
                    if is_offscreen(*x, *y, *w, *h) {
                        continue;
                    }
                    self.push_quad(
                        DrawRunKind::Solid,
                        UBER_MODE_SOLID,
                        ndc_x(*x),
                        ndc_y(*y),
                        ndc_x(*x + *w),
                        ndc_y(*y + *h),
                        0.5,
                        0.5,
                        0.5,
                        0.5,
                        *top_color,
                        *bottom_color,
                    );
                }
                DrawCmd::Text {
                    x,
                    y,
                    size,
                    bold,
                    color,
                    text,
                    max_width,
                } => {
                    if text.is_empty()
                        || color[3] == 0
                        || *size <= 0.0
                        || *y > LOGICAL_HEIGHT
                        || *y + *size * 1.4 < 0.0
                        || *x >= LOGICAL_WIDTH
                    {
                        continue;
                    }
                    let mut pen_x = *x;
                    let limit = if *max_width > 0.0 {
                        (*x + *max_width).min(LOGICAL_WIDTH + 64.0)
                    } else {
                        LOGICAL_WIDTH
                    };
                    let limit_eps = limit + TEXT_WRAP_EPSILON_PX;
                    let fallback_adv = *size * 0.45;
                    let k = DrawRunKind::UberBatch;
                    for ch in text.chars() {
                        let glyph = match glyph_lookup(ch, *bold, *size) {
                            Some(g) => g,
                            None => {
                                let fb = fallback_glyph_char(ch);
                                if fb != ch {
                                    match glyph_lookup(fb, *bold, *size) {
                                        Some(g) => g,
                                        None => {
                                            if pen_x + fallback_adv > limit_eps {
                                                break;
                                            }
                                            pen_x += fallback_adv;
                                            continue;
                                        }
                                    }
                                } else {
                                    if pen_x + fallback_adv > limit_eps {
                                        break;
                                    }
                                    pen_x += fallback_adv;
                                    continue;
                                }
                            }
                        };
                        if pen_x + glyph.advance > limit_eps {
                            break;
                        }
                        if glyph.w > 0.0 && glyph.h > 0.0 {
                            let gx = pen_x + glyph.xoff;
                            let gy = *y + glyph.yoff;
                            if gx + glyph.w > 0.0
                                && gx < LOGICAL_WIDTH
                                && gy + glyph.h > 0.0
                                && gy < LOGICAL_HEIGHT
                            {
                                self.push_quad(
                                    k,
                                    UBER_MODE_FONT,
                                    ndc_x(gx),
                                    ndc_y(gy),
                                    ndc_x(gx + glyph.w),
                                    ndc_y(gy + glyph.h),
                                    glyph.u0,
                                    glyph.v0,
                                    glyph.u1,
                                    glyph.v1,
                                    *color,
                                    *color,
                                );
                            }
                        }
                        pen_x += glyph.advance;
                    }
                }
                DrawCmd::Icon {
                    x,
                    y,
                    size,
                    color,
                    icon_idx,
                } => {
                    if *size <= 0.0 || color[3] == 0 {
                        continue;
                    }
                    let uv = icon_lookup(*icon_idx).unwrap_or(IconUv {
                        u0: 0.0,
                        v0: 0.0,
                        u1: 1.0,
                        v1: 1.0,
                        aspect: 1.0,
                        full_color: false,
                    });
                    let dh = *size;
                    let dw = *size * uv.aspect;
                    if is_offscreen(*x, *y, dw, dh) {
                        continue;
                    }
                    let mode = if uv.full_color {
                        UBER_MODE_ICON_RGBA
                    } else {
                        UBER_MODE_ICON_ALPHA
                    };
                    self.push_quad(
                        DrawRunKind::UberBatch,
                        mode,
                        ndc_x(*x),
                        ndc_y(*y),
                        ndc_x(*x + dw),
                        ndc_y(*y + dh),
                        uv.u0,
                        uv.v0,
                        uv.u1,
                        uv.v1,
                        *color,
                        *color,
                    );
                }
                DrawCmd::Image {
                    x,
                    y,
                    w,
                    h,
                    radius,
                    texture_id,
                    tint,
                } => {
                    if is_offscreen(*x, *y, *w, *h) {
                        continue;
                    }
                    if let Some(tex) = self.textures.get(texture_id).copied() {
                        if *radius < 0.5 {
                            self.push_quad(
                                DrawRunKind::RgbaTex(tex),
                                UBER_MODE_SOLID,
                                ndc_x(*x),
                                ndc_y(*y),
                                ndc_x(*x + *w),
                                ndc_y(*y + *h),
                                0.0,
                                0.0,
                                1.0,
                                1.0,
                                *tint,
                                *tint,
                            );
                        } else {
                            self.push_quad(
                                DrawRunKind::RoundedTex {
                                    tex,
                                    w: *w,
                                    h: *h,
                                    radius: *radius,
                                    tint: *tint,
                                },
                                UBER_MODE_SOLID,
                                ndc_x(*x),
                                ndc_y(*y),
                                ndc_x(*x + *w),
                                ndc_y(*y + *h),
                                0.0,
                                0.0,
                                1.0,
                                1.0,
                                *tint,
                                *tint,
                            );
                        }
                    }
                }
                DrawCmd::QrMatrix {
                    x,
                    y,
                    size,
                    modules_side,
                    modules,
                } => {
                    if *modules_side == 0 || *size <= 0.0 || is_offscreen(*x, *y, *size, *size) {
                        continue;
                    }
                    let white = [255, 255, 255, 255];
                    let black = [0, 0, 0, 255];
                    self.push_quad(
                        DrawRunKind::Solid,
                        UBER_MODE_SOLID,
                        ndc_x(*x),
                        ndc_y(*y),
                        ndc_x(*x + *size),
                        ndc_y(*y + *size),
                        0.5,
                        0.5,
                        0.5,
                        0.5,
                        white,
                        white,
                    );
                    let quiet = 2usize;
                    let total_cells = *modules_side + quiet * 2;
                    let cell = *size / total_cells as f32;
                    let side = *modules_side;
                    for row in 0..side {
                        let my = *y + (row + quiet) as f32 * cell;
                        let y0_ndc = ndc_y(my);
                        let y1_ndc = ndc_y(my + cell);
                        let row_off = row * side;
                        let mut col = 0usize;
                        while col < side {
                            let idx = row_off + col;
                            if idx < modules.len() && modules[idx] {
                                let run_start = col;
                                col += 1;
                                while col < side {
                                    let next_idx = row_off + col;
                                    if next_idx < modules.len() && modules[next_idx] {
                                        col += 1;
                                    } else {
                                        break;
                                    }
                                }
                                let mx0 = *x + (run_start + quiet) as f32 * cell;
                                let mx1 = *x + (col + quiet) as f32 * cell;
                                self.push_quad(
                                    DrawRunKind::Solid,
                                    UBER_MODE_SOLID,
                                    ndc_x(mx0),
                                    y0_ndc,
                                    ndc_x(mx1),
                                    y1_ndc,
                                    0.5,
                                    0.5,
                                    0.5,
                                    0.5,
                                    black,
                                    black,
                                );
                            } else {
                                col += 1;
                            }
                        }
                    }
                }
                DrawCmd::ClipPush { x, y, w, h } => {
                    let fb_w = self.width as i32;
                    let fb_h = self.height as i32;
                    let sx = self.width as f32 / LOGICAL_WIDTH;
                    let sy = self.height as f32 / LOGICAL_HEIGHT;
                    let mut x0 = (*x * sx).floor() as i32;
                    let mut y0 = (*y * sy).floor() as i32;
                    let mut x1 = ((*x + *w) * sx).ceil() as i32;
                    let mut y1 = ((*y + *h) * sy).ceil() as i32;
                    if let Some(parent) = self.clip_stack.last() {
                        x0 = x0.max(parent.top_x0);
                        y0 = y0.max(parent.top_y0);
                        x1 = x1.min(parent.top_x1);
                        y1 = y1.min(parent.top_y1);
                    }
                    x0 = x0.clamp(0, fb_w);
                    y0 = y0.clamp(0, fb_h);
                    x1 = x1.clamp(x0, fb_w);
                    y1 = y1.clamp(y0, fb_h);
                    self.clip_stack.push(ScissorRect {
                        x: x0 as c_int,
                        y: (fb_h - y1) as c_int,
                        w: (x1 - x0) as c_int,
                        h: (y1 - y0) as c_int,
                        top_x0: x0,
                        top_y0: y0,
                        top_x1: x1,
                        top_y1: y1,
                    });
                }
                DrawCmd::ClipPop => {
                    self.clip_stack.pop();
                }
            }
        }
    }

    /// Convenience batch builder using default fallback metrics (used when no
    /// external font/icon atlas callback is passed).
    pub fn build_batch(&mut self, commands: &[DrawCmd]) {
        self.build_batch_with_atlases(commands, |_, _, _| None, |_| None);
    }

    /// Flushes the prepared batch in a single `glBufferData` upload using the
    /// double-buffered VBO ring. Safe no-op in headless mode.
    pub fn flush(&mut self, clear_bg: [u8; 4]) {
        let gl = match self.gl.as_mut() {
            Some(g) => g,
            None => return,
        };
        unsafe {
            if gl.viewport_w != self.width || gl.viewport_h != self.height {
                (gl.gl_viewport)(0, 0, self.width as c_int, self.height as c_int);
                gl.viewport_w = self.width;
                gl.viewport_h = self.height;
            }
            (gl.gl_clear_color)(
                clear_bg[0] as f32 * INV_255,
                clear_bg[1] as f32 * INV_255,
                clear_bg[2] as f32 * INV_255,
                clear_bg[3] as f32 * INV_255,
            );
            (gl.gl_clear)(0x4000);
            if self.batch_verts.is_empty() {
                return;
            }
            gl.vbo_idx ^= 1;
            let vbo = gl.batch_vbos[gl.vbo_idx];
            (gl.gl_bind_buffer)(0x8892, vbo);
            let stride = std::mem::size_of::<BatchVert>() as c_int;
            let byte_len = (self.batch_verts.len() * std::mem::size_of::<BatchVert>()) as isize;
            (gl.gl_buffer_data)(
                0x8892,
                byte_len,
                self.batch_verts.as_ptr() as *const c_void,
                0x88E0,
            );

            (gl.gl_enable_vattr)(0);
            (gl.gl_enable_vattr)(1);
            (gl.gl_enable_vattr)(2);
            (gl.gl_enable_vattr)(3);
            (gl.gl_vattr_ptr)(0, 2, 0x1406, 0, stride, std::ptr::null());
            (gl.gl_vattr_ptr)(1, 2, 0x1406, 0, stride, 8 as *const c_void);
            (gl.gl_vattr_ptr)(2, 4, 0x1401, 1, stride, 16 as *const c_void);
            (gl.gl_vattr_ptr)(3, 4, 0x1401, 0, stride, 20 as *const c_void);

            let mut active_clip: Option<ScissorRect> = None;
            let n_runs = self.runs.len();
            for i in 0..n_runs {
                let run = self.runs[i];
                if run.clip != active_clip {
                    match run.clip {
                        Some(sc) => {
                            if active_clip.is_none() {
                                (gl.gl_enable)(0x0C11); // GL_SCISSOR_TEST
                            }
                            (gl.gl_scissor)(sc.x, sc.y, sc.w, sc.h);
                        }
                        None => {
                            (gl.gl_disable)(0x0C11); // GL_SCISSOR_TEST
                        }
                    }
                    active_clip = run.clip;
                }
                match run.kind {
                    DrawRunKind::Solid => {
                        gl.use_prog(gl.solid_prog);
                    }
                    DrawRunKind::UberBatch => {
                        gl.use_prog(gl.uber_prog);
                        gl.bind_tex(gl.circle_tex);
                    }
                    DrawRunKind::RgbaTex(tex) => {
                        gl.use_prog(gl.rgba_prog);
                        gl.bind_tex(tex);
                    }
                    DrawRunKind::SdfRect {
                        w,
                        h,
                        radius,
                        top,
                        bot,
                        sc,
                        sw,
                    } => {
                        gl.use_prog(gl.rect_prog);
                        (gl.gl_uniform2f)(gl.rect_u_size, w, h);
                        (gl.gl_uniform1f)(gl.rect_u_radius, radius);
                        let is_zero = top == [0, 0, 0, 0] && bot == [0, 0, 0, 0];
                        if !(is_zero && gl.sdf_top_bot_zero) {
                            (gl.gl_uniform4f)(
                                gl.rect_u_top,
                                top[0] as f32 * INV_255,
                                top[1] as f32 * INV_255,
                                top[2] as f32 * INV_255,
                                top[3] as f32 * INV_255,
                            );
                            (gl.gl_uniform4f)(
                                gl.rect_u_bot,
                                bot[0] as f32 * INV_255,
                                bot[1] as f32 * INV_255,
                                bot[2] as f32 * INV_255,
                                bot[3] as f32 * INV_255,
                            );
                            gl.sdf_top_bot_zero = is_zero;
                        }
                        (gl.gl_uniform4f)(
                            gl.rect_u_stroke_col,
                            sc[0] as f32 * INV_255,
                            sc[1] as f32 * INV_255,
                            sc[2] as f32 * INV_255,
                            sc[3] as f32 * INV_255,
                        );
                        (gl.gl_uniform1f)(gl.rect_u_stroke_w, sw);
                    }
                    DrawRunKind::RoundedTex {
                        tex,
                        w,
                        h,
                        radius,
                        tint,
                    } => {
                        gl.use_prog(gl.tex_prog);
                        gl.bind_tex(tex);
                        (gl.gl_uniform4f)(
                            gl.tex_u_tint,
                            tint[0] as f32 * INV_255,
                            tint[1] as f32 * INV_255,
                            tint[2] as f32 * INV_255,
                            tint[3] as f32 * INV_255,
                        );
                        (gl.gl_uniform2f)(gl.tex_u_size, w, h);
                        (gl.gl_uniform1f)(gl.tex_u_radius, radius);
                    }
                }
                (gl.gl_draw_arrays)(0x0004, run.start, run.count);
            }
            if active_clip.is_some() {
                (gl.gl_disable)(0x0C11); // GL_SCISSOR_TEST
            }

            (gl.gl_disable_vattr)(3);
            (gl.gl_disable_vattr)(2);
            (gl.gl_disable_vattr)(1);
            (gl.gl_disable_vattr)(0);
            (gl.gl_bind_buffer)(0x8892, 0);
        }
    }

    /// Builds the batch, flushes it to GLES2, and swaps buffers.
    pub fn render_frame(&mut self, commands: &[DrawCmd], clear_bg: [u8; 4]) {
        self.build_batch(commands);
        self.flush(clear_bg);
        self.swap_buffers();
    }

    /// Number of vertices in the most recently built batch.
    pub fn last_batch_vertex_count(&self) -> usize {
        self.batch_verts.len()
    }

    /// Number of merged draw runs in the most recently built batch.
    pub fn last_batch_run_count(&self) -> usize {
        self.runs.len()
    }

    /// Returns true if the most recently built batch contains an `SdfRect` run.
    pub fn last_batch_has_sdf_rect(&self) -> bool {
        self.runs
            .iter()
            .any(|r| matches!(r.kind, DrawRunKind::SdfRect { .. }))
    }

    /// Returns true if the most recently built batch contains a `RoundedTex` run.
    pub fn last_batch_has_rounded_tex(&self) -> bool {
        self.runs
            .iter()
            .any(|r| matches!(r.kind, DrawRunKind::RoundedTex { .. }))
    }
}

impl Drop for WebOsSurface {
    fn drop(&mut self) {
        let all = self.textures.drain_all();
        if !all.is_empty() {
            if let Some(ref gl) = self.gl {
                unsafe {
                    (gl.gl_delete_textures)(all.len() as c_int, all.as_ptr());
                }
            }
        }
        // Destroy GLES2 resources and close libGLESv2 BEFORE destroying SDL/EGL context.
        drop(self.gl.take());
        drop(self.sdl.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::*;

    #[test]
    fn test_webos_dpad_and_navigation_keys() {
        assert_eq!(map_sdl_scancode_or_key(0x4000_0052), Some(PlatformEvent::Key(RemoteKey::Up)));
        assert_eq!(map_sdl_scancode_or_key(82), Some(PlatformEvent::Key(RemoteKey::Up)));
        assert_eq!(map_sdl_scancode_or_key(0x4000_0051), Some(PlatformEvent::Key(RemoteKey::Down)));
        assert_eq!(map_sdl_scancode_or_key(81), Some(PlatformEvent::Key(RemoteKey::Down)));
        assert_eq!(map_sdl_scancode_or_key(0x4000_0050), Some(PlatformEvent::Key(RemoteKey::Left)));
        assert_eq!(map_sdl_scancode_or_key(80), Some(PlatformEvent::Key(RemoteKey::Left)));
        assert_eq!(map_sdl_scancode_or_key(0x4000_004F), Some(PlatformEvent::Key(RemoteKey::Right)));
        assert_eq!(map_sdl_scancode_or_key(79), Some(PlatformEvent::Key(RemoteKey::Right)));
        assert_eq!(map_sdl_scancode_or_key(13), Some(PlatformEvent::Key(RemoteKey::Enter)));
        assert_eq!(map_sdl_scancode_or_key(0x4000_0058), Some(PlatformEvent::Key(RemoteKey::Enter)));
        assert_eq!(map_sdl_scancode_or_key(0x4000_0077), Some(PlatformEvent::Key(RemoteKey::Enter)));
    }

    #[test]
    fn test_webos_back_and_exit_to_quit_invariant() {
        // Back keys -> RemoteKey::Back
        assert_eq!(map_sdl_scancode_or_key(461), Some(PlatformEvent::Key(RemoteKey::Back)));
        assert_eq!(map_sdl_scancode_or_key(8), Some(PlatformEvent::Key(RemoteKey::Back)));
        assert_eq!(map_sdl_scancode_or_key(0x4000_010E), Some(PlatformEvent::Key(RemoteKey::Back)));

        // EXIT keys -> PlatformEvent::Quit
        assert_eq!(map_sdl_scancode_or_key(1001), Some(PlatformEvent::Quit));
        assert_eq!(map_sdl_scancode_or_key(0x4000_010F), Some(PlatformEvent::Quit));
        assert_eq!(map_sdl_scancode_or_key(0x4000_010D), Some(PlatformEvent::Quit));
        assert_eq!(map_sdl_scancode_or_key(27), Some(PlatformEvent::Quit));

        // Raw webOS 3.5 SDL_KeyboardEvent ABI decoding (shifted offsets: sym @ 24..28)
        let mut ev = [0u8; 64];
        ev[16] = 1;
        ev[24..28].copy_from_slice(&WEBOS_KEY_EXIT.to_ne_bytes());
        assert_eq!(decode_sdl_keydown_event(&ev, true), Some(PlatformEvent::Quit));
        ev[24..28].copy_from_slice(&27i32.to_ne_bytes());
        assert_eq!(decode_sdl_keydown_event(&ev, true), Some(PlatformEvent::Quit));
        ev[24..28].copy_from_slice(&WEBOS_KEY_BACK.to_ne_bytes());
        assert_eq!(decode_sdl_keydown_event(&ev, true), Some(PlatformEvent::Key(RemoteKey::Back)));

        // Desktop Linux SDL2 Escape maps to Back when not webOS ABI
        let mut ev_std = [0u8; 64];
        ev_std[20..24].copy_from_slice(&27i32.to_ne_bytes());
        assert_eq!(decode_sdl_keydown_event(&ev_std, false), Some(PlatformEvent::Key(RemoteKey::Back)));
    }

    #[test]
    fn test_webos_media_color_channel_volume_and_digits() {
        // Media keys
        assert_eq!(map_sdl_scancode_or_key(415), Some(PlatformEvent::Key(RemoteKey::Play)));
        assert_eq!(map_sdl_scancode_or_key(19), Some(PlatformEvent::Key(RemoteKey::Pause)));
        assert_eq!(map_sdl_scancode_or_key(32), Some(PlatformEvent::Key(RemoteKey::PlayPause)));
        assert_eq!(map_sdl_scancode_or_key(413), Some(PlatformEvent::Key(RemoteKey::Stop)));
        assert_eq!(map_sdl_scancode_or_key(412), Some(PlatformEvent::Key(RemoteKey::Rewind)));
        assert_eq!(map_sdl_scancode_or_key(417), Some(PlatformEvent::Key(RemoteKey::FastForward)));
        assert_eq!(map_sdl_scancode_or_key(0x4000_0103), Some(PlatformEvent::Key(RemoteKey::PrevTrack)));
        assert_eq!(map_sdl_scancode_or_key(0x4000_0102), Some(PlatformEvent::Key(RemoteKey::NextTrack)));

        // Color keys (Spotify TV quick shortcuts)
        assert_eq!(map_sdl_scancode_or_key(403), Some(PlatformEvent::Key(RemoteKey::Red)));
        assert_eq!(map_sdl_scancode_or_key(404), Some(PlatformEvent::Key(RemoteKey::Green)));
        assert_eq!(map_sdl_scancode_or_key(405), Some(PlatformEvent::Key(RemoteKey::Yellow)));
        assert_eq!(map_sdl_scancode_or_key(406), Some(PlatformEvent::Key(RemoteKey::Blue)));

        // CH+ / CH- (both 33/34 and 427/428)
        assert_eq!(map_sdl_scancode_or_key(33), Some(PlatformEvent::Key(RemoteKey::ChannelUp)));
        assert_eq!(map_sdl_scancode_or_key(34), Some(PlatformEvent::Key(RemoteKey::ChannelDown)));
        assert_eq!(map_sdl_scancode_or_key(427), Some(PlatformEvent::Key(RemoteKey::ChannelUp)));
        assert_eq!(map_sdl_scancode_or_key(428), Some(PlatformEvent::Key(RemoteKey::ChannelDown)));

        // Volume & Mute
        assert_eq!(map_sdl_scancode_or_key(447), Some(PlatformEvent::Key(RemoteKey::VolumeUp)));
        assert_eq!(map_sdl_scancode_or_key(448), Some(PlatformEvent::Key(RemoteKey::VolumeDown)));
        assert_eq!(map_sdl_scancode_or_key(449), Some(PlatformEvent::Key(RemoteKey::Mute)));

        // Digits 0..=9
        for d in 0u8..=9 {
            assert_eq!(
                map_sdl_scancode_or_key(48 + d as i32),
                Some(PlatformEvent::Key(RemoteKey::Digit(d)))
            );
        }
    }

    #[test]
    fn test_gles2_shader_and_surface_invariants() {
        // Native 1280x720 surface constant
        assert_eq!(NATIVE_WIDTH, 1280);
        assert_eq!(NATIVE_HEIGHT, 720);
        assert!((LOGICAL_WIDTH - 1280.0).abs() < 1e-6);
        assert!((LOGICAL_HEIGHT - 720.0).abs() < 1e-6);
        assert!((TEXT_WRAP_EPSILON_PX - 2.0).abs() < 1e-6);

        // highp UV precision in font/alpha shader (Mali-450 invariant)
        assert!(shaders::ALPHA_TEX_FS.contains("GL_FRAGMENT_PRECISION_HIGH"));
        assert!(shaders::ALPHA_TEX_FS.contains("precision highp float;"));
        assert!(shaders::ALPHA_TEX_FS.contains("v_uv"));

        // SdfRect SDF box math & stroke ring math
        assert!(shaders::SDF_RECT_FS.contains("float sdfBox(vec2 p, vec2 b, float r)"));
        assert!(shaders::SDF_RECT_FS.contains("length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r"));
        assert!(shaders::SDF_RECT_FS.contains("u_stroke_w"));
        assert!(shaders::SDF_RECT_FS.contains("u_stroke_col"));

        // Pre-baked 64x64 circle atlas center is opaque and corner is transparent
        let circle = generate_circle_atlas_64();
        assert_eq!(circle.len(), 64 * 64);
        assert_eq!(circle[0], 0);
        assert_eq!(circle[32 * 64 + 32], 255);
    }

    #[test]
    fn test_draw_cmd_batching_and_headless_surface() {
        let mut surface = WebOsSurface::headless();
        assert!(surface.is_headless());
        assert_eq!(surface.width(), 1280);
        assert_eq!(surface.height(), 720);
        assert!(surface.poll_event().is_none());

        // Upload a cover-art texture in headless mode
        let img = RgbaImage {
            width: 4,
            height: 4,
            data: vec![255u8; 4 * 4 * 4],
        };
        surface.upload_rgba_texture(42, &img);

        let mut dl = DrawList::new();
        // 1. Sharp solid rects merge into 1 Solid run
        dl.push(DrawCmd::Rect {
            x: 0.0,
            y: 0.0,
            w: 1280.0,
            h: 720.0,
            radius: 0.0,
            color: [18, 18, 18, 255],
        });
        dl.push(DrawCmd::GradientRect {
            x: 0.0,
            y: 0.0,
            w: 1280.0,
            h: 240.0,
            top_color: [29, 185, 84, 180],
            bottom_color: [18, 18, 18, 0],
        });
        // 2. Rounded filled rect uses 9-slice circle_tex (7 quads = 42 verts)
        dl.push(DrawCmd::Rect {
            x: 40.0,
            y: 40.0,
            w: 220.0,
            h: 220.0,
            radius: 12.0,
            color: [40, 40, 40, 255],
        });
        // 3. Rounded focus stroke (radius >= 2.0) uses SdfRect shader!
        dl.push(DrawCmd::StrokeRect {
            x: 40.0,
            y: 40.0,
            w: 220.0,
            h: 220.0,
            radius: 12.0,
            width: 3.0,
            color: [29, 185, 84, 255],
        });
        // 4. Text with +2px wrap epsilon
        dl.push(DrawCmd::Text {
            x: 40.0,
            y: 280.0,
            size: 20.0,
            bold: true,
            color: [255, 255, 255, 255],
            text: "SpotiRust".to_string(),
            max_width: 240.0,
        });
        // 5. Icon
        dl.push(DrawCmd::Icon {
            x: 300.0,
            y: 280.0,
            size: 24.0,
            color: [255, 255, 255, 255],
            icon_idx: 0,
        });
        // 6. Rounded Image with uploaded texture -> RoundedTex run
        dl.push(DrawCmd::Image {
            x: 360.0,
            y: 40.0,
            w: 200.0,
            h: 200.0,
            radius: 8.0,
            texture_id: 42,
            tint: [255, 255, 255, 255],
        });
        // 7. QR Matrix (2x2 with 2 dark modules -> 1 white bg + 2 black modules = 3 solid quads)
        dl.push(DrawCmd::QrMatrix {
            x: 900.0,
            y: 100.0,
            size: 200.0,
            modules_side: 2,
            modules: vec![true, false, false, true],
        });
        // 8. Offscreen culled rect (0 vertices)
        dl.push(DrawCmd::Rect {
            x: 2000.0,
            y: 0.0,
            w: 100.0,
            h: 100.0,
            radius: 0.0,
            color: [255, 0, 0, 255],
        });

        surface.render_frame(&dl.commands, [0, 0, 0, 255]);
        assert!(!surface.last_batch_has_sdf_rect());
        assert!(surface.last_batch_has_rounded_tex());
        assert!(surface.last_batch_vertex_count() > 160);
        // Solid(bg+grad), UberBatch(rounded rect), Solid(rounded stroke), UberBatch(icon), RoundedTex(image), Solid(QR)
        // Note: Text with no font atlas skips drawing instead of emitting full-atlas quads.
        assert_eq!(surface.last_batch_run_count(), 6);
    }

    #[test]
    fn test_missing_glyph_skips_quad_and_uses_fallback_chars() {
        let mut surface = WebOsSurface::headless();
        let cmds = [DrawCmd::Text {
            x: 20.0,
            y: 20.0,
            size: 24.0,
            bold: false,
            color: [255, 255, 255, 255],
            text: "ABC".to_string(),
            max_width: 300.0,
        }];
        // When glyph_lookup returns None, 0 vertices must be emitted (no atlas corruption).
        surface.build_batch(&cmds);
        assert_eq!(surface.last_batch_vertex_count(), 0);
        assert_eq!(surface.last_batch_run_count(), 0);

        // Fallback mapping converts '№' -> '#' and 'І' -> 'I'
        assert_eq!(fallback_glyph_char('№'), '#');
        assert_eq!(fallback_glyph_char('І'), 'I');
        assert_eq!(fallback_glyph_char('і'), 'i');
        let cmds_fb = [DrawCmd::Text {
            x: 20.0,
            y: 20.0,
            size: 24.0,
            bold: false,
            color: [255, 255, 255, 255],
            text: "№І".to_string(),
            max_width: 300.0,
        }];
        surface.build_batch_with_atlases(
            &cmds_fb,
            |ch, _, _| {
                if ch == '#' || ch == 'I' {
                    Some(GlyphUv {
                        u0: 0.1,
                        v0: 0.1,
                        u1: 0.2,
                        v1: 0.2,
                        xoff: 0.0,
                        yoff: 0.0,
                        w: 12.0,
                        h: 18.0,
                        advance: 14.0,
                    })
                } else {
                    None
                }
            },
            |_| None,
        );
        assert_eq!(surface.last_batch_vertex_count(), 12);
    }

    #[test]
    fn test_upload_rgba_texture_rejects_short_or_overflow_buffers() {
        let mut surface = WebOsSurface::headless();
        let short = RgbaImage {
            width: 4,
            height: 4,
            data: vec![255u8; 4 * 4 * 4 - 1],
        };
        surface.upload_rgba_texture(100, &short);
        assert!(!surface.has_texture(100));

        let zero = RgbaImage {
            width: 0,
            height: 4,
            data: Vec::new(),
        };
        surface.upload_rgba_texture(101, &zero);
        assert!(!surface.has_texture(101));

        let valid = RgbaImage {
            width: 4,
            height: 4,
            data: vec![255u8; 4 * 4 * 4],
        };
        surface.upload_rgba_texture(102, &valid);
        assert!(surface.has_texture(102));
    }

    #[test]
    fn test_pointer_click_and_wheel_decoding() {
        // webOS shifted ABI (offset 24)
        let mut click_webos = [0u8; 64];
        click_webos[0..4].copy_from_slice(&0x401u32.to_ne_bytes());
        click_webos[24..28].copy_from_slice(&640i32.to_ne_bytes());
        click_webos[28..32].copy_from_slice(&360i32.to_ne_bytes());
        assert_eq!(
            decode_sdl_event_bytes(&click_webos, true),
            Some(PlatformEvent::PointerClick { x: 640, y: 360 })
        );

        let mut wheel_webos = [0u8; 64];
        wheel_webos[0..4].copy_from_slice(&0x403u32.to_ne_bytes());
        wheel_webos[24..28].copy_from_slice(&(-3i32).to_ne_bytes());
        assert_eq!(
            decode_sdl_event_bytes(&wheel_webos, true),
            Some(PlatformEvent::Wheel(-3))
        );

        // Standard SDL2 ABI (offset 20)
        let mut click_std = [0u8; 64];
        click_std[0..4].copy_from_slice(&0x401u32.to_ne_bytes());
        click_std[20..24].copy_from_slice(&120i32.to_ne_bytes());
        click_std[24..28].copy_from_slice(&240i32.to_ne_bytes());
        assert_eq!(
            decode_sdl_event_bytes(&click_std, false),
            Some(PlatformEvent::PointerClick { x: 120, y: 240 })
        );
    }

    #[test]
    fn test_drop_order_gl_before_sdl() {
        use std::cell::RefCell;
        use std::rc::Rc;

        struct Probe {
            name: &'static str,
            log: Rc<RefCell<Vec<&'static str>>>,
        }
        impl Drop for Probe {
            fn drop(&mut self) {
                self.log.borrow_mut().push(self.name);
            }
        }
        struct OrderCheck {
            gl: Option<Probe>,
            sdl: Option<Probe>,
        }
        impl Drop for OrderCheck {
            fn drop(&mut self) {
                drop(self.gl.take());
                drop(self.sdl.take());
            }
        }

        let log = Rc::new(RefCell::new(Vec::new()));
        let check = OrderCheck {
            gl: Some(Probe { name: "gl", log: log.clone() }),
            sdl: Some(Probe { name: "sdl", log: log.clone() }),
        };
        drop(check);
        assert_eq!(*log.borrow(), vec!["gl", "sdl"]);
    }

    #[test]
    fn test_stroke_rect_sharp_radius_avoids_sdf_shader() {
        let mut surface = WebOsSurface::headless();
        let cmds = [DrawCmd::StrokeRect {
            x: 10.0,
            y: 10.0,
            w: 100.0,
            h: 60.0,
            radius: 1.0,
            width: 2.0,
            color: [255, 255, 255, 255],
        }];
        surface.build_batch(&cmds);
        assert!(!surface.last_batch_has_sdf_rect());
        // 4 solid edge quads merged into 1 run (24 vertices)
        assert_eq!(surface.last_batch_run_count(), 1);
        assert_eq!(surface.last_batch_vertex_count(), 24);
    }

    #[test]
    fn test_uber_batch_merges_solid_circle_text_and_icon_into_single_run() {
        let mut surface = WebOsSurface::headless();
        let mut dl = DrawList::new();
        dl.push(DrawCmd::Rect {
            x: 0.0, y: 0.0, w: 1280.0, h: 720.0, radius: 0.0, color: [18, 18, 18, 255],
        });
        dl.push(DrawCmd::Rect {
            x: 40.0, y: 40.0, w: 200.0, h: 100.0, radius: 12.0, color: [40, 40, 40, 255],
        });
        dl.push_text(60.0, 60.0, 20.0, true, [255, 255, 255, 255], 160.0, "Hello");
        dl.push(DrawCmd::Icon {
            x: 200.0, y: 60.0, size: 24.0, color: [29, 185, 84, 255], icon_idx: 0,
        });
        surface.build_batch_with_atlases(
            &dl.commands,
            |_, _, _| Some(GlyphUv {
                u0: 0.0, v0: 0.0, u1: 0.1, v1: 0.1,
                xoff: 0.0, yoff: 0.0, w: 10.0, h: 16.0, advance: 12.0,
            }),
            |_| Some(IconUv {
                u0: 0.0, v0: 0.0, u1: 0.1, v1: 0.1, aspect: 1.0, full_color: false,
            }),
        );
        // Full-screen sharp background uses branchless lowp Solid; rounded card + text + icon merge into 1 UberBatch!
        assert_eq!(surface.last_batch_run_count(), 2);
        assert!(shaders::SOLID_FS.contains("precision lowp float;"));
        assert!(!shaders::SOLID_FS.contains("texture2D"));
        assert_eq!(std::mem::size_of::<BatchVert>(), 24);
        assert!(shaders::UBER_BATCH_FS.contains("GL_FRAGMENT_PRECISION_HIGH"));
        assert!(shaders::UBER_BATCH_FS.contains("precision highp float;"));
        assert!(!shaders::UBER_BATCH_FS.contains("sdfBox"));
    }

    #[test]
    fn test_rounded_stroke_rect_tessellates_into_single_uber_batch() {
        let mut surface = WebOsSurface::headless();
        let cmds = [DrawCmd::StrokeRect {
            x: 40.0,
            y: 40.0,
            w: 220.0,
            h: 220.0,
            radius: 12.0,
            width: 3.0,
            color: [29, 185, 84, 255],
        }];
        surface.build_batch(&cmds);
        assert!(!surface.last_batch_has_sdf_rect());
        assert_eq!(surface.last_batch_run_count(), 1);
        // 4 straight edges * 3 strips (core + outer/inner AA = 72 verts)
        // + 4 corners * 8 segments * 3 strips (core + outer/inner AA = 576 verts) = 648 verts, 1 Solid run
        assert_eq!(surface.last_batch_vertex_count(), 648);
    }

    #[test]
    fn test_wake_event_loop_headless_noop_and_texture_lru_budget() {
        // Safe no-op when no SDL context is active, leaves in-flight count at 0
        wake_event_loop();
        assert!(!SDL_WAKE_ALIVE.load(Ordering::Acquire));
        assert_eq!(SDL_WAKE_IN_FLIGHT.load(Ordering::Acquire), 0);
        let mut surface = WebOsSurface::headless();
        // Verify 12 MiB / 64-entry unified-RAM texture LRU cap retains 48×256KiB (12 MiB) and evicts beyond budget
        let tile = RgbaImage {
            width: 256,
            height: 256,
            data: vec![255u8; 256 * 256 * 4], // 256 KiB each; 48 fit in 12 MiB
        };
        for id in 1u64..=52 {
            surface.upload_rgba_texture(id, &tile);
        }
        assert!(!surface.has_texture(1));
        assert!(surface.has_texture(52));

        // Verify 64-entry cap with smaller textures (64×64 = 16 KiB each)
        let small_tile = RgbaImage {
            width: 64,
            height: 64,
            data: vec![255u8; 64 * 64 * 4],
        };
        let mut s2 = WebOsSurface::headless();
        for id in 1u64..=68 {
            s2.upload_rgba_texture(id, &small_tile);
        }
        assert!(!s2.has_texture(1));
        assert!(s2.has_texture(68));
    }

    #[test]
    fn test_circle_atlas_128_smoothstep_aa() {
        let atlas = generate_circle_atlas_128();
        assert_eq!(atlas.len(), 128 * 128);
        assert_eq!(atlas[64 * 128 + 64], 255);
        assert_eq!(atlas[0], 0);
        let edge_has_aa = atlas.iter().any(|&a| a > 0 && a < 255);
        assert!(edge_has_aa, "128x128 circle atlas must have smooth AA edge");
    }

    #[test]
    fn test_clip_push_pop_splits_runs_and_computes_gl_bottom_left_scissor() {
        let mut surface = WebOsSurface::headless_with_size(1280, 720);
        let mut dl = DrawList::new();
        dl.push(DrawCmd::Rect {
            x: 0.0, y: 0.0, w: 1280.0, h: 720.0, radius: 0.0, color: [10, 10, 10, 255],
        });
        dl.push_clip(100.0, 80.0, 400.0, 300.0);
        dl.push(DrawCmd::Rect {
            x: 110.0, y: 90.0, w: 200.0, h: 100.0, radius: 0.0, color: [30, 30, 30, 255],
        });
        dl.pop_clip();
        dl.push(DrawCmd::Rect {
            x: 0.0, y: 650.0, w: 1280.0, h: 70.0, radius: 0.0, color: [20, 20, 20, 255],
        });
        surface.build_batch(&dl.commands);
        assert_eq!(surface.last_batch_run_count(), 3);
        assert_eq!(surface.runs[0].clip, None);
        let sc = surface.runs[1].clip.expect("middle run must have scissor clip");
        assert_eq!((sc.x, sc.y, sc.w, sc.h), (100, 720 - (80 + 300), 400, 300));
        assert_eq!(surface.runs[2].clip, None);
    }

    #[test]
    fn test_webos_remote_keys_keyup_keyrepeat_and_app_terminating() {
        // SDL_APP_TERMINATING (0x101) -> Quit
        let mut term = [0u8; 64];
        term[0..4].copy_from_slice(&0x101u32.to_ne_bytes());
        assert_eq!(decode_sdl_event_bytes(&term, true), Some(PlatformEvent::Quit));

        // Standard SDL_KEYDOWN repeat=1 -> KeyRepeat(Enter)
        let mut rep_std = [0u8; 64];
        rep_std[0..4].copy_from_slice(&0x300u32.to_ne_bytes());
        rep_std[12] = 1;
        rep_std[13] = 1;
        rep_std[20..24].copy_from_slice(&13i32.to_ne_bytes());
        assert_eq!(
            decode_sdl_event_bytes(&rep_std, false),
            Some(PlatformEvent::KeyRepeat(RemoteKey::Enter))
        );

        // Standard SDL_KEYUP (0x301) -> KeyUp(Enter)
        let mut up_std = [0u8; 64];
        up_std[0..4].copy_from_slice(&0x301u32.to_ne_bytes());
        up_std[20..24].copy_from_slice(&13i32.to_ne_bytes());
        assert_eq!(
            decode_sdl_event_bytes(&up_std, false),
            Some(PlatformEvent::KeyUp(RemoteKey::Enter))
        );

        // webOS shifted ABI SDL_KEYDOWN repeat=1 (raw[17]=1) -> KeyRepeat(Enter)
        let mut rep_webos = [0u8; 64];
        rep_webos[0..4].copy_from_slice(&0x300u32.to_ne_bytes());
        rep_webos[16] = 1;
        rep_webos[17] = 1;
        rep_webos[24..28].copy_from_slice(&13i32.to_ne_bytes());
        assert_eq!(
            decode_sdl_event_bytes(&rep_webos, true),
            Some(PlatformEvent::KeyRepeat(RemoteKey::Enter))
        );

        // webOS shifted ABI SDL_KEYUP (0x301) -> KeyUp(Enter)
        let mut up_webos = [0u8; 64];
        up_webos[0..4].copy_from_slice(&0x301u32.to_ne_bytes());
        up_webos[24..28].copy_from_slice(&13i32.to_ne_bytes());
        assert_eq!(
            decode_sdl_event_bytes(&up_webos, true),
            Some(PlatformEvent::KeyUp(RemoteKey::Enter))
        );

        // LG webOS 3.5 remote keycodes
        assert_eq!(map_sdl_scancode_or_key(483), Some(PlatformEvent::Quit));
        assert_eq!(map_sdl_scancode_or_key(0x4000_01E3), Some(PlatformEvent::Quit));
        assert_eq!(map_sdl_scancode_or_key(207), Some(PlatformEvent::Key(RemoteKey::Play)));
        assert_eq!(map_sdl_scancode_or_key(0x4000_01CF), Some(PlatformEvent::Key(RemoteKey::Play)));
        assert_eq!(map_sdl_scancode_or_key(0x4000_019F), Some(PlatformEvent::Key(RemoteKey::Play)));
        assert_eq!(map_sdl_scancode_or_key(0x4000_011B), Some(PlatformEvent::Key(RemoteKey::Play)));
        assert_eq!(map_sdl_scancode_or_key(0x4000_01CE), Some(PlatformEvent::Key(RemoteKey::Pause)));
        assert_eq!(map_sdl_scancode_or_key(165), Some(PlatformEvent::Key(RemoteKey::PrevTrack)));
        assert_eq!(map_sdl_scancode_or_key(168), Some(PlatformEvent::Key(RemoteKey::Rewind)));
        assert_eq!(map_sdl_scancode_or_key(163), Some(PlatformEvent::Key(RemoteKey::NextTrack)));
        assert_eq!(map_sdl_scancode_or_key(208), Some(PlatformEvent::Key(RemoteKey::FastForward)));
        assert_eq!(keymap::map_sdl_scancode_only(463), Some(RemoteKey::Play));
        assert_eq!(keymap::map_sdl_scancode_only(462), Some(RemoteKey::Pause));
    }
}
