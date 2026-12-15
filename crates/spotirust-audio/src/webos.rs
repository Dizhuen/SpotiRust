//! Real LG webOS 3.5+ `StarfishMediaAPIs` (`libplayerAPIs.so.1` / `libstarfish-media-apis.so.1`)
//! and `libNDL_directmedia.so.1` hardware audio backend with safe desktop Linux fallback.
//!
//! ABI signatures ported directly from `RustTube/crates/rusttube-webos/src/starfish.rs` and `ndl.rs`.

use crate::backend::{AudioBackend, AudioQuality, DEFAULT_BACKEND_SAMPLE_RATE_HZ};
use spotirust_core::error::{Error, Result};
use std::ffi::{c_void, CStr, CString};
use std::os::raw::{c_char, c_int, c_uint, c_ulonglong};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(unix)]
extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
}

#[cfg(unix)]
const RTLD_LAZY_LOCAL: c_int = 1;

const SF_EVENT_FRAME_READY: c_int = 0x00;
const SF_EVENT_ERROR: c_int = 0x12;
const SF_EVENT_ERROR_TEXT: c_int = 0x13;
const SF_EVENT_PRELOAD_COMPLETED: c_int = 0x15;
const SF_EVENT_LOADED: c_int = 0x16;
const SF_EVENT_UNLOADED: c_int = 0x17;
const SF_EVENT_SEEK_DONE: c_int = 0x19;
const SF_EVENT_PLAYING: c_int = 0x1a;
const SF_EVENT_PAUSED: c_int = 0x1b;
const SF_EVENT_END_OF_STREAM: c_int = 0x1c;

/// 30 ms linear volume ramp (matches spotifast `VOLUME_RAMP`) to eliminate volume-change clicks.
const WEBOS_VOLUME_RAMP_MS: u32 = 30;
/// Stereo 16-bit PCM bytes per frame (2 channels * 2 bytes).
const STEREO_S16LE_FRAME_BYTES: usize = 4;

pub const MAX_PCM_SINK_BYTES: usize = 262_144;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebOsPipelineKind {
    Sdl2Audio,
    NdlDirectMedia,
    StarfishMediaApis,
    DesktopFallback,
}

// ============================================================================
// SDL2 Audio FFI (`libSDL2-2.0.so.0` / `libSDL2.so`) — webOS PulseAudio PCM16
// ============================================================================

const SDL_INIT_AUDIO: u32 = 0x0000_0010;
const SDL_AUDIO_S16LSB: u16 = 0x8010;
/// ~500 ms of 44100 Hz stereo 16-bit PCM (44100 * 2 * 2 * 0.5 = 88,200 bytes).
const SDL_MAX_QUEUED_AUDIO_BYTES: u32 = 88_200;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SdlAudioSpec {
    pub freq: c_int,
    pub format: u16,
    pub channels: u8,
    pub silence: u8,
    pub samples: u16,
    pub padding: u16,
    pub size: u32,
    pub callback: *const c_void,
    pub userdata: *mut c_void,
}

impl SdlAudioSpec {
    fn pcm16(sample_rate: u32, channels: u8, samples: u16) -> Self {
        Self {
            freq: sample_rate.max(8_000) as c_int,
            format: SDL_AUDIO_S16LSB,
            channels: channels.clamp(1, 2),
            silence: 0,
            samples,
            padding: 0,
            size: 0,
            callback: std::ptr::null(),
            userdata: std::ptr::null_mut(),
        }
    }
}

struct Sdl2AudioFfi {
    _lib: *mut c_void,
    init_subsystem: unsafe extern "C" fn(u32) -> c_int,
    open_audio_device: unsafe extern "C" fn(
        *const c_char,
        c_int,
        *const SdlAudioSpec,
        *mut SdlAudioSpec,
        c_int,
    ) -> u32,
    pause_audio_device: unsafe extern "C" fn(u32, c_int),
    queue_audio: unsafe extern "C" fn(u32, *const c_void, u32) -> c_int,
    get_queued_audio_size: unsafe extern "C" fn(u32) -> u32,
    clear_queued_audio: unsafe extern "C" fn(u32),
    close_audio_device: unsafe extern "C" fn(u32),
}

unsafe impl Send for Sdl2AudioFfi {}
unsafe impl Sync for Sdl2AudioFfi {}

impl Sdl2AudioFfi {
    #[cfg(unix)]
    fn try_load() -> Option<Self> {
        unsafe {
            let mut h = std::ptr::null_mut();
            for name in ["libSDL2-2.0.so.0", "libSDL2.so"] {
                if let Ok(c) = CString::new(name) {
                    h = dlopen(c.as_ptr(), RTLD_LAZY_LOCAL);
                    if !h.is_null() {
                        break;
                    }
                }
            }
            if h.is_null() {
                return None;
            }
            macro_rules! req {
                ($n:expr, $t:ty) => {{
                    let cs = CString::new($n).unwrap();
                    let p = dlsym(h, cs.as_ptr());
                    if p.is_null() {
                        let _ = dlclose(h);
                        return None;
                    }
                    std::mem::transmute::<*mut c_void, $t>(p)
                }};
            }
            Some(Self {
                _lib: h,
                init_subsystem: req!("SDL_InitSubSystem", unsafe extern "C" fn(u32) -> c_int),
                open_audio_device: req!(
                    "SDL_OpenAudioDevice",
                    unsafe extern "C" fn(
                        *const c_char,
                        c_int,
                        *const SdlAudioSpec,
                        *mut SdlAudioSpec,
                        c_int,
                    ) -> u32
                ),
                pause_audio_device: req!(
                    "SDL_PauseAudioDevice",
                    unsafe extern "C" fn(u32, c_int)
                ),
                queue_audio: req!(
                    "SDL_QueueAudio",
                    unsafe extern "C" fn(u32, *const c_void, u32) -> c_int
                ),
                get_queued_audio_size: req!(
                    "SDL_GetQueuedAudioSize",
                    unsafe extern "C" fn(u32) -> u32
                ),
                clear_queued_audio: req!("SDL_ClearQueuedAudio", unsafe extern "C" fn(u32)),
                close_audio_device: req!("SDL_CloseAudioDevice", unsafe extern "C" fn(u32)),
            })
        }
    }

    #[cfg(not(unix))]
    fn try_load() -> Option<Self> {
        None
    }
}

impl Drop for Sdl2AudioFfi {
    fn drop(&mut self) {
        #[cfg(unix)]
        if !self._lib.is_null() {
            unsafe {
                let _ = dlclose(self._lib);
            }
            self._lib = std::ptr::null_mut();
        }
    }
}

/// Serializes `SDL_InitSubSystem(SDL_INIT_AUDIO)` / `SDL_OpenAudioDevice` / `SDL_CloseAudioDevice`
/// because libSDL2's audio subsystem init is not thread-safe across concurrent opens.
static SDL2_AUDIO_LOCK: Mutex<()> = Mutex::new(());

struct Sdl2AudioSession {
    ffi: Arc<Sdl2AudioFfi>,
    dev_id: u32,
    had_audio: bool,
    underrun_count: u64,
}

impl Sdl2AudioSession {
    fn open(ffi: Arc<Sdl2AudioFfi>, sample_rate: u32) -> Result<Self> {
        let _guard = SDL2_AUDIO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            if (ffi.init_subsystem)(SDL_INIT_AUDIO) < 0 {
                return Err(Error::Audio("SDL_InitSubSystem(SDL_INIT_AUDIO) failed".into()));
            }
            let desired = SdlAudioSpec::pcm16(sample_rate, 2, 2048);
            let mut obtained = SdlAudioSpec::pcm16(sample_rate, 2, 2048);
            let dev_id = (ffi.open_audio_device)(
                std::ptr::null(),
                0,
                &desired,
                &mut obtained,
                0,
            );
            if dev_id == 0 {
                return Err(Error::Audio("SDL_OpenAudioDevice returned 0".into()));
            }
            (ffi.pause_audio_device)(dev_id, 1);
            Ok(Self {
                ffi,
                dev_id,
                had_audio: false,
                underrun_count: 0,
            })
        }
    }

    fn play(&self) {
        unsafe {
            (self.ffi.pause_audio_device)(self.dev_id, 0);
        }
    }

    fn pause(&mut self) {
        self.had_audio = false;
        unsafe {
            (self.ffi.pause_audio_device)(self.dev_id, 1);
        }
    }

    fn flush(&mut self) {
        self.had_audio = false;
        unsafe {
            (self.ffi.clear_queued_audio)(self.dev_id);
        }
    }

    fn feed(&mut self, bytes: &[u8]) -> Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        unsafe {
            let queued = (self.ffi.get_queued_audio_size)(self.dev_id);
            if queued == 0 && self.had_audio {
                self.underrun_count = self.underrun_count.saturating_add(1);
            }
            if queued > SDL_MAX_QUEUED_AUDIO_BYTES {
                return Ok(0);
            }
            let rc = (self.ffi.queue_audio)(
                self.dev_id,
                bytes.as_ptr() as *const c_void,
                bytes.len().min(u32::MAX as usize) as u32,
            );
            if rc != 0 {
                return Err(Error::Audio(format!("SDL_QueueAudio failed with rc={}", rc)));
            }
        }
        self.had_audio = true;
        Ok(bytes.len())
    }

    fn reopen(&mut self, sample_rate: u32, was_playing: bool) -> Result<()> {
        let next = Self::open(Arc::clone(&self.ffi), sample_rate)?;
        if self.dev_id != 0 {
            unsafe {
                (self.ffi.clear_queued_audio)(self.dev_id);
                (self.ffi.close_audio_device)(self.dev_id);
            }
        }
        self.dev_id = next.dev_id;
        self.had_audio = false;
        std::mem::forget(next);
        if was_playing {
            self.play();
        }
        Ok(())
    }
}

impl Drop for Sdl2AudioSession {
    fn drop(&mut self) {
        if self.dev_id != 0 {
            let _guard = SDL2_AUDIO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            unsafe {
                (self.ffi.clear_queued_audio)(self.dev_id);
                (self.ffi.close_audio_device)(self.dev_id);
            }
            self.dev_id = 0;
        }
    }
}

fn allow_sdl2_audio() -> bool {
    if cfg!(test) {
        return false;
    }
    std::env::var_os("SPOTIRUST_HEADLESS").is_none()
}

// ============================================================================
// Real `libNDL_directmedia.so.1` ABI (from RustTube ndl.rs + NDL v2 Load/Feed)
// ============================================================================

#[repr(C)]
pub struct NdlAudioInfo {
    pub number_of_channel: c_uint,
    pub bit_per_sample: c_uint,
    pub no_delay_mode: c_int,
    pub no_delay_upper_time: c_int,
    pub no_delay_lower_time: c_int,
    pub channel: c_int,
    pub source: c_int,
    pub frequency: c_int,
}

#[repr(C)]
pub struct NdlDirectMediaDataInfo {
    pub audio_channels: c_int,
    pub audio_sample_rate: c_int,
    pub audio_codec: c_int,
    pub pts: c_ulonglong,
}

fn ndl_freq_enum(hz: u32) -> c_int {
    match hz {
        4000 => 1,
        8000 => 2,
        11025 => 3,
        12000 => 4,
        16000 => 5,
        22050 => 6,
        24000 => 7,
        32000 => 8,
        44100 => 9,
        48000 => 10,
        64000 => 11,
        _ => 9,
    }
}

static NDL_RESOURCE_RELEASED: AtomicBool = AtomicBool::new(false);

extern "C" fn ndl_resource_released(_kind: *const c_char) {
    NDL_RESOURCE_RELEASED.store(true, Ordering::Release);
}

struct NdlV1Ffi {
    _lib: *mut c_void,
    init: unsafe extern "C" fn(*const c_char, Option<extern "C" fn(*const c_char)>) -> c_int,
    set_app_state: Option<unsafe extern "C" fn(c_int) -> c_int>,
    quit: unsafe extern "C" fn() -> c_int,
    audio_open: Option<unsafe extern "C" fn(*mut NdlAudioInfo) -> c_int>,
    audio_close: Option<unsafe extern "C" fn() -> c_int>,
    audio_play: Option<unsafe extern "C" fn(*mut c_void, c_uint) -> c_int>,
    audio_pause: Option<unsafe extern "C" fn() -> c_int>,
    audio_resume: Option<unsafe extern "C" fn() -> c_int>,
    audio_flush: Option<unsafe extern "C" fn() -> c_int>,
    media_load: Option<
        unsafe extern "C" fn(
            *const NdlDirectMediaDataInfo,
            Option<extern "C" fn(c_int, c_ulonglong, *const c_char)>,
        ) -> c_int,
    >,
    media_feed: Option<unsafe extern "C" fn(*const c_void, c_uint, c_ulonglong, c_int) -> c_int>,
    media_unload: Option<unsafe extern "C" fn() -> c_int>,
}

unsafe impl Send for NdlV1Ffi {}
unsafe impl Sync for NdlV1Ffi {}

impl NdlV1Ffi {
    #[cfg(unix)]
    fn try_load() -> Option<Self> {
        unsafe {
            let mut h = std::ptr::null_mut();
            for name in [
                "libNDL_directmedia.so.1",
                "libndl-directmedia.so.1",
                "libNDL_directmedia.so",
            ] {
                if let Ok(c) = CString::new(name) {
                    h = dlopen(c.as_ptr(), RTLD_LAZY_LOCAL);
                    if !h.is_null() {
                        break;
                    }
                }
            }
            if h.is_null() {
                return None;
            }
            macro_rules! req {
                ($n:expr, $t:ty) => {{
                    let cs = CString::new($n).unwrap();
                    let p = dlsym(h, cs.as_ptr());
                    if p.is_null() {
                        let _ = dlclose(h);
                        return None;
                    }
                    std::mem::transmute::<*mut c_void, $t>(p)
                }};
            }
            macro_rules! opt {
                ($n:expr, $t:ty) => {{
                    let cs = CString::new($n).unwrap();
                    let p = dlsym(h, cs.as_ptr());
                    if p.is_null() {
                        None
                    } else {
                        Some(std::mem::transmute::<*mut c_void, $t>(p))
                    }
                }};
            }
            Some(Self {
                _lib: h,
                init: req!(
                    "NDL_DirectMediaInit",
                    unsafe extern "C" fn(*const c_char, Option<extern "C" fn(*const c_char)>) -> c_int
                ),
                set_app_state: opt!(
                    "NDL_DirectMediaSetAppState",
                    unsafe extern "C" fn(c_int) -> c_int
                ),
                quit: req!("NDL_DirectMediaQuit", unsafe extern "C" fn() -> c_int),
                audio_open: opt!(
                    "NDL_DirectAudioOpen",
                    unsafe extern "C" fn(*mut NdlAudioInfo) -> c_int
                ),
                audio_close: opt!("NDL_DirectAudioClose", unsafe extern "C" fn() -> c_int),
                audio_play: opt!(
                    "NDL_DirectAudioPlay",
                    unsafe extern "C" fn(*mut c_void, c_uint) -> c_int
                ),
                audio_pause: opt!("NDL_DirectAudioPause", unsafe extern "C" fn() -> c_int),
                audio_resume: opt!("NDL_DirectAudioResume", unsafe extern "C" fn() -> c_int),
                audio_flush: opt!("NDL_DirectAudioFlush", unsafe extern "C" fn() -> c_int),
                media_load: opt!(
                    "NDL_DirectMediaLoad",
                    unsafe extern "C" fn(
                        *const NdlDirectMediaDataInfo,
                        Option<extern "C" fn(c_int, c_ulonglong, *const c_char)>,
                    ) -> c_int
                ),
                media_feed: opt!(
                    "NDL_DirectMediaFeed",
                    unsafe extern "C" fn(*const c_void, c_uint, c_ulonglong, c_int) -> c_int
                ),
                media_unload: opt!("NDL_DirectMediaUnload", unsafe extern "C" fn() -> c_int),
            })
        }
    }

    #[cfg(not(unix))]
    fn try_load() -> Option<Self> {
        None
    }
}

impl Drop for NdlV1Ffi {
    fn drop(&mut self) {
        #[cfg(unix)]
        if !self._lib.is_null() {
            unsafe {
                let _ = dlclose(self._lib);
            }
            self._lib = std::ptr::null_mut();
        }
    }
}

struct NdlOpenResult {
    initialized: bool,
    audio_open: bool,
}

fn open_ndl_audio(ffi: &NdlV1Ffi, app_id: &str, sample_rate: u32) -> NdlOpenResult {
    NDL_RESOURCE_RELEASED.store(false, Ordering::Release);
    if let Ok(c_app) = CString::new(app_id) {
        unsafe {
            if (ffi.init)(c_app.as_ptr(), Some(ndl_resource_released)) == 0 {
                if let Some(set_state) = ffi.set_app_state {
                    let _ = set_state(0);
                }
                if let Some(open_fn) = ffi.audio_open {
                    let mut info = NdlAudioInfo {
                        number_of_channel: 2,
                        bit_per_sample: 16,
                        no_delay_mode: -1,
                        no_delay_upper_time: 0,
                        no_delay_lower_time: 0,
                        channel: 0,
                        source: 1, // PCM s16le
                        frequency: ndl_freq_enum(sample_rate),
                    };
                    if open_fn(&mut info) == 0 {
                        return NdlOpenResult {
                            initialized: true,
                            audio_open: true,
                        };
                    }
                }
                // DirectMediaInit succeeded even if DirectAudioOpen is absent/unavailable;
                // caller can fall back cleanly to `NDL_DirectMediaLoad` / `NDL_DirectMediaFeed`.
                return NdlOpenResult {
                    initialized: true,
                    audio_open: false,
                };
            }
        }
    }
    NdlOpenResult {
        initialized: false,
        audio_open: false,
    }
}

// ============================================================================
// Real `StarfishMediaAPIs` C++ ABI (from RustTube starfish.rs)
// ============================================================================

#[repr(C, align(16))]
struct StarfishStorage {
    _data: [u8; 4096],
}

#[repr(C)]
struct LegacyStdString {
    ptr: *const c_char,
}

#[repr(C)]
struct ModernStdString {
    ptr: *const c_char,
    len: usize,
    inline_or_cap: [usize; 4],
}

type SfCallbackWithData =
    unsafe extern "C" fn(kind: c_int, value: i64, text: *const c_char, user: *mut c_void);
type SfCallbackLegacy = unsafe extern "C" fn(kind: c_int, value: i64, text: *const c_char);

struct StarfishFfi {
    _lib: *mut c_void,
    ctor_uid: Option<unsafe extern "C" fn(*mut c_void, *const c_char)>,
    ctor_void: Option<unsafe extern "C" fn(*mut c_void)>,
    dtor: Option<unsafe extern "C" fn(*mut c_void)>,
    get_media_id: Option<unsafe extern "C" fn(*mut c_void) -> *const c_char>,
    load_with_data: Option<
        unsafe extern "C" fn(*mut c_void, *const c_char, SfCallbackWithData, *mut c_void) -> bool,
    >,
    load_legacy:
        Option<unsafe extern "C" fn(*mut c_void, *const c_char, SfCallbackLegacy) -> bool>,
    feed_modern: Option<unsafe extern "C" fn(*mut ModernStdString, *mut c_void, *const c_char)>,
    feed_legacy: Option<unsafe extern "C" fn(*mut LegacyStdString, *mut c_void, *const c_char)>,
    dtor_str_modern: Option<unsafe extern "C" fn(*mut ModernStdString)>,
    dtor_str_legacy: Option<unsafe extern "C" fn(*mut LegacyStdString)>,
    notify_foreground: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    notify_background: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    play: unsafe extern "C" fn(*mut c_void) -> bool,
    pause: unsafe extern "C" fn(*mut c_void) -> bool,
    unload: unsafe extern "C" fn(*mut c_void) -> bool,
    seek: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> bool>,
    set_volume: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> bool>,
}

unsafe impl Send for StarfishFfi {}
unsafe impl Sync for StarfishFfi {}

impl StarfishFfi {
    #[cfg(unix)]
    fn try_load() -> Option<Self> {
        let libs = [
            "libplayerAPIs.so.1",
            "libstarfish-media-apis.so.1",
            "libstarfish-media-pipeline.so.1",
        ];
        let mut handle: *mut c_void = std::ptr::null_mut();
        for name in &libs {
            if let Ok(c) = CString::new(*name) {
                let h = unsafe { dlopen(c.as_ptr(), RTLD_LAZY_LOCAL) };
                if !h.is_null() {
                    handle = h;
                    break;
                }
            }
        }
        if handle.is_null() {
            return None;
        }
        unsafe {
            macro_rules! opt_sym {
                ($sym:expr, $ty:ty) => {{
                    let cs = CString::new($sym).unwrap();
                    let p = dlsym(handle, cs.as_ptr());
                    let p = if p.is_null() {
                        dlsym(std::ptr::null_mut(), cs.as_ptr())
                    } else {
                        p
                    };
                    if p.is_null() {
                        None
                    } else {
                        Some(std::mem::transmute::<*mut c_void, $ty>(p))
                    }
                }};
            }
            macro_rules! req_opt {
                ($opt:expr) => {
                    match $opt {
                        Some(v) => v,
                        None => {
                            let _ = dlclose(handle);
                            return None;
                        }
                    }
                };
            }
            let ctor_uid = opt_sym!(
                "_ZN17StarfishMediaAPIsC1EPKc",
                unsafe extern "C" fn(*mut c_void, *const c_char)
            );
            let ctor_void = opt_sym!(
                "_ZN17StarfishMediaAPIsC1Ev",
                unsafe extern "C" fn(*mut c_void)
            );
            if ctor_uid.is_none() && ctor_void.is_none() {
                let _ = dlclose(handle);
                return None;
            }
            let play = req_opt!(opt_sym!(
                "_ZN17StarfishMediaAPIs4PlayEv",
                unsafe extern "C" fn(*mut c_void) -> bool
            ));
            let pause = req_opt!(opt_sym!(
                "_ZN17StarfishMediaAPIs5PauseEv",
                unsafe extern "C" fn(*mut c_void) -> bool
            ));
            let unload = req_opt!(opt_sym!(
                "_ZN17StarfishMediaAPIs6UnloadEv",
                unsafe extern "C" fn(*mut c_void) -> bool
            ));
            Some(Self {
                _lib: handle,
                ctor_uid,
                ctor_void,
                dtor: opt_sym!(
                    "_ZN17StarfishMediaAPIsD1Ev",
                    unsafe extern "C" fn(*mut c_void)
                ),
                get_media_id: opt_sym!(
                    "_ZN17StarfishMediaAPIs10getMediaIDEv",
                    unsafe extern "C" fn(*mut c_void) -> *const c_char
                ),
                load_with_data: opt_sym!(
                    "_ZN17StarfishMediaAPIs4LoadEPKcPFvixS1_PvES2_",
                    unsafe extern "C" fn(
                        *mut c_void,
                        *const c_char,
                        SfCallbackWithData,
                        *mut c_void,
                    ) -> bool
                ),
                load_legacy: opt_sym!(
                    "_ZN17StarfishMediaAPIs4LoadEPKcPFvixS1_E",
                    unsafe extern "C" fn(*mut c_void, *const c_char, SfCallbackLegacy) -> bool
                ),
                feed_modern: opt_sym!(
                    "_ZN17StarfishMediaAPIs4FeedB5cxx11EPKc",
                    unsafe extern "C" fn(*mut ModernStdString, *mut c_void, *const c_char)
                ),
                feed_legacy: opt_sym!(
                    "_ZN17StarfishMediaAPIs4FeedEPKc",
                    unsafe extern "C" fn(*mut LegacyStdString, *mut c_void, *const c_char)
                ),
                dtor_str_modern: opt_sym!(
                    "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEED1Ev",
                    unsafe extern "C" fn(*mut ModernStdString)
                ),
                dtor_str_legacy: opt_sym!(
                    "_ZNSsD1Ev",
                    unsafe extern "C" fn(*mut LegacyStdString)
                ),
                notify_foreground: opt_sym!(
                    "_ZN17StarfishMediaAPIs16notifyForegroundEv",
                    unsafe extern "C" fn(*mut c_void) -> bool
                ),
                notify_background: opt_sym!(
                    "_ZN17StarfishMediaAPIs16notifyBackgroundEv",
                    unsafe extern "C" fn(*mut c_void) -> bool
                ),
                play,
                pause,
                unload,
                seek: opt_sym!(
                    "_ZN17StarfishMediaAPIs4SeekEPKc",
                    unsafe extern "C" fn(*mut c_void, *const c_char) -> bool
                ),
                set_volume: opt_sym!(
                    "_ZN17StarfishMediaAPIs9SetVolumeEPKc",
                    unsafe extern "C" fn(*mut c_void, *const c_char) -> bool
                ),
            })
        }
    }

    #[cfg(not(unix))]
    fn try_load() -> Option<Self> {
        None
    }

    fn feed_json_cstr(
        &self,
        obj: *mut c_void,
        c_payload: *const c_char,
    ) -> Result<StarfishFeedOutcome> {
        #[inline]
        fn classify_reply_bytes(bytes: &[u8]) -> StarfishFeedOutcome {
            if bytes_contain(bytes, b"BufferFull") || bytes_contain(bytes, b"Pending") {
                StarfishFeedOutcome::BufferFull
            } else if bytes_contain(bytes, b"Ok") {
                StarfishFeedOutcome::Ok
            } else {
                StarfishFeedOutcome::Rejected(String::from_utf8_lossy(bytes).into_owned())
            }
        }

        unsafe {
            if let Some(f) = self.feed_modern {
                let mut out = ModernStdString {
                    ptr: std::ptr::null(),
                    len: 0,
                    inline_or_cap: [0; 4],
                };
                f(&mut out, obj, c_payload);
                let outcome = if !out.ptr.is_null() {
                    classify_reply_bytes(CStr::from_ptr(out.ptr).to_bytes())
                } else {
                    StarfishFeedOutcome::Rejected(String::new())
                };
                if let Some(d) = self.dtor_str_modern {
                    d(&mut out);
                }
                return Ok(outcome);
            }
            if let Some(f) = self.feed_legacy {
                let mut out = LegacyStdString {
                    ptr: std::ptr::null(),
                };
                f(&mut out, obj, c_payload);
                let outcome = if !out.ptr.is_null() {
                    classify_reply_bytes(CStr::from_ptr(out.ptr).to_bytes())
                } else {
                    StarfishFeedOutcome::Rejected(String::new())
                };
                if let Some(d) = self.dtor_str_legacy {
                    d(&mut out);
                }
                return Ok(outcome);
            }
        }
        Err(Error::Audio("Starfish Feed symbol unavailable".into()))
    }
}

impl Drop for StarfishFfi {
    fn drop(&mut self) {
        #[cfg(unix)]
        if !self._lib.is_null() {
            unsafe {
                let _ = dlclose(self._lib);
            }
            self._lib = std::ptr::null_mut();
        }
    }
}

#[inline]
fn bytes_contain(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

enum StarfishFeedOutcome {
    Ok,
    BufferFull,
    Rejected(String),
}

struct StarfishStatus {
    loaded: AtomicI32,
    unloaded: AtomicI32,
    error: AtomicI32,
    playing: AtomicI32,
    ended: AtomicI32,
    resetting: AtomicI32,
    frame_ms: AtomicI64,
}

impl StarfishStatus {
    fn new() -> Self {
        Self {
            loaded: AtomicI32::new(0),
            unloaded: AtomicI32::new(0),
            error: AtomicI32::new(0),
            playing: AtomicI32::new(0),
            ended: AtomicI32::new(0),
            resetting: AtomicI32::new(0),
            frame_ms: AtomicI64::new(-1),
        }
    }

    fn reset(&self) {
        self.loaded.store(0, Ordering::Release);
        self.unloaded.store(0, Ordering::Release);
        self.error.store(0, Ordering::Release);
        self.playing.store(0, Ordering::Release);
        self.ended.store(0, Ordering::Release);
        self.resetting.store(0, Ordering::Release);
        self.frame_ms.store(-1, Ordering::Release);
    }
}

/// Legacy webOS 3.5 Starfish `Load` callback ABI has no `user_data` parameter.
/// Ownership of this slot is strictly guarded via `compare_exchange` on acquire/release
/// so concurrent sessions cannot silently clobber or dangle another session's status pointer.
static LEGACY_SF_STATUS_PTR: AtomicUsize = AtomicUsize::new(0);

fn acquire_legacy_sf_slot(status_ptr: usize) -> Result<()> {
    match LEGACY_SF_STATUS_PTR.compare_exchange(
        0,
        status_ptr,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => Ok(()),
        Err(existing) if existing == status_ptr => Ok(()),
        Err(_) => Err(Error::Audio(
            "Another legacy Starfish session already owns the callback slot".into(),
        )),
    }
}

fn release_legacy_sf_slot(status_ptr: usize) {
    let _ = LEGACY_SF_STATUS_PTR.compare_exchange(
        status_ptr,
        0,
        Ordering::AcqRel,
        Ordering::Acquire,
    );
}

fn handle_sf_event(status: &StarfishStatus, kind: c_int, value: i64) {
    if (kind == SF_EVENT_FRAME_READY || kind == SF_EVENT_END_OF_STREAM)
        && status.resetting.load(Ordering::Acquire) != 0
    {
        return;
    }
    match kind {
        SF_EVENT_FRAME_READY => {
            let ms = if value > 0 { value / 1_000_000 } else { 0 };
            status.frame_ms.store(ms, Ordering::Release);
        }
        SF_EVENT_ERROR | SF_EVENT_ERROR_TEXT => {
            status
                .error
                .store(if value == 0 { -1 } else { value as i32 }, Ordering::Release);
        }
        SF_EVENT_PRELOAD_COMPLETED | SF_EVENT_LOADED => {
            status.loaded.store(1, Ordering::Release);
        }
        SF_EVENT_UNLOADED => {
            status.unloaded.store(1, Ordering::Release);
        }
        SF_EVENT_SEEK_DONE => {
            status.resetting.store(0, Ordering::Release);
        }
        SF_EVENT_PLAYING => {
            status.playing.store(1, Ordering::Release);
        }
        SF_EVENT_PAUSED => {
            status.playing.store(0, Ordering::Release);
        }
        SF_EVENT_END_OF_STREAM => {
            status.ended.store(1, Ordering::Release);
        }
        _ => {}
    }
}

unsafe extern "C" fn starfish_cb_with_data(
    kind: c_int,
    value: i64,
    _text: *const c_char,
    user: *mut c_void,
) {
    if !user.is_null() {
        handle_sf_event(&*(user as *const StarfishStatus), kind, value);
    }
}

unsafe extern "C" fn starfish_cb_legacy(kind: c_int, value: i64, _text: *const c_char) {
    let ptr = LEGACY_SF_STATUS_PTR.load(Ordering::Acquire) as *const StarfishStatus;
    if !ptr.is_null() {
        handle_sf_event(&*ptr, kind, value);
    }
}

struct StarfishSession {
    sf: Arc<StarfishFfi>,
    storage: Box<StarfishStorage>,
    status: Box<StarfishStatus>,
    media_id: String,
    loaded: bool,
    bufferstream_mode: bool,
    owns_legacy_slot: bool,
}

impl StarfishSession {
    fn new(sf: Arc<StarfishFfi>) -> Self {
        let mut storage = Box::new(StarfishStorage { _data: [0u8; 4096] });
        let obj = storage.as_mut() as *mut StarfishStorage as *mut c_void;
        unsafe {
            if let Some(ctor) = sf.ctor_uid {
                ctor(obj, std::ptr::null());
            } else if let Some(ctor) = sf.ctor_void {
                ctor(obj);
            }
        }
        let media_id = if let Some(get_id) = sf.get_media_id {
            unsafe {
                let p = get_id(obj);
                if p.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(p).to_string_lossy().into_owned()
                }
            }
        } else {
            String::new()
        };
        Self {
            sf,
            storage,
            status: Box::new(StarfishStatus::new()),
            media_id,
            loaded: false,
            bufferstream_mode: false,
            owns_legacy_slot: false,
        }
    }

    fn obj(&mut self) -> *mut c_void {
        self.storage.as_mut() as *mut StarfishStorage as *mut c_void
    }

    fn status_addr(&self) -> usize {
        (&*self.status as *const StarfishStatus) as usize
    }

    fn load(&mut self, load_json: &str) -> Result<()> {
        if self.loaded {
            self.unload();
        }
        self.status.reset();
        let c_load =
            CString::new(load_json).map_err(|_| Error::Audio("Invalid Starfish JSON".into()))?;
        let status_addr = self.status_addr();
        let status_ptr = status_addr as *mut c_void;
        let obj = self.obj();
        let ok = unsafe {
            if let Some(fg) = self.sf.notify_foreground {
                let _ = fg(obj);
            }
            if let Some(load_fn) = self.sf.load_with_data {
                load_fn(obj, c_load.as_ptr(), starfish_cb_with_data, status_ptr)
            } else if let Some(load_fn) = self.sf.load_legacy {
                acquire_legacy_sf_slot(status_addr)?;
                self.owns_legacy_slot = true;
                load_fn(obj, c_load.as_ptr(), starfish_cb_legacy)
            } else {
                false
            }
        };
        if !ok {
            if self.owns_legacy_slot {
                release_legacy_sf_slot(status_addr);
                self.owns_legacy_slot = false;
            }
            return Err(Error::Audio("StarfishMediaAPIs::Load failed".into()));
        }
        self.loaded = true;
        Ok(())
    }

    fn feed(&mut self, data: &[u8], pts_ms: u64) -> Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        if self.status.error.load(Ordering::Acquire) != 0 {
            return Err(Error::Audio("Starfish pipeline is in error state".into()));
        }
        let pts_ns = (pts_ms as i64).saturating_mul(1_000_000);
        // Zero-allocation stack JSON formatting for the hot Starfish feed path.
        let mut stack_buf = [0u8; 160];
        let written = {
            use std::io::Write;
            let mut cursor = std::io::Cursor::new(&mut stack_buf[..159]);
            write!(
                cursor,
                r#"{{"bufferAddr":"0x{:x}","bufferSize":{},"pts":{},"esData":2}}"#,
                data.as_ptr() as usize,
                data.len(),
                pts_ns
            )
            .map_err(|_| Error::Audio("Starfish feed JSON exceeded stack buffer".into()))?;
            cursor.position() as usize
        };
        stack_buf[written] = 0;
        let obj = self.obj();
        match self
            .sf
            .feed_json_cstr(obj, stack_buf.as_ptr() as *const c_char)?
        {
            StarfishFeedOutcome::BufferFull => Ok(0),
            StarfishFeedOutcome::Ok => Ok(data.len()),
            StarfishFeedOutcome::Rejected(reply) => {
                self.status.error.store(-1, Ordering::Release);
                Err(Error::Audio(format!("Starfish Feed rejected: {}", reply)))
            }
        }
    }

    fn play(&mut self) -> bool {
        let obj = self.obj();
        unsafe { (self.sf.play)(obj) }
    }

    fn pause(&mut self) -> bool {
        let obj = self.obj();
        unsafe { (self.sf.pause)(obj) }
    }

    fn notify_foreground(&mut self) {
        if let Some(fg) = self.sf.notify_foreground {
            let obj = self.obj();
            unsafe {
                let _ = fg(obj);
            }
        }
    }

    fn notify_background(&mut self) {
        if let Some(bg) = self.sf.notify_background {
            let obj = self.obj();
            unsafe {
                let _ = bg(obj);
            }
        }
    }

    fn set_volume(&mut self, volume: f32) {
        if let Some(vol_fn) = self.sf.set_volume {
            let pct = (volume.clamp(0.0, 1.0) * 100.0).round() as i32;
            let body = format!(r#"{{"volume":{}}}"#, pct);
            if let Ok(c) = CString::new(body) {
                let obj = self.obj();
                unsafe {
                    let _ = vol_fn(obj, c.as_ptr());
                }
            }
        }
    }

    fn seek_ms(&mut self, pos_ms: u32) -> bool {
        self.status.resetting.store(1, Ordering::Release);
        self.status.frame_ms.store(-1, Ordering::Release);
        self.status.ended.store(0, Ordering::Release);
        if let Some(seek_fn) = self.sf.seek {
            if let Ok(msg) = CString::new(pos_ms.to_string()) {
                let obj = self.obj();
                let ok = unsafe { seek_fn(obj, msg.as_ptr()) };
                if !ok {
                    self.status.resetting.store(0, Ordering::Release);
                }
                return ok;
            }
        }
        self.status.resetting.store(0, Ordering::Release);
        false
    }

    fn unload(&mut self) {
        if self.loaded {
            let obj = self.obj();
            unsafe {
                let _ = (self.sf.unload)(obj);
            }
            self.loaded = false;
        }
        self.bufferstream_mode = false;
        if self.owns_legacy_slot {
            release_legacy_sf_slot(self.status_addr());
            self.owns_legacy_slot = false;
        }
    }
}

impl Drop for StarfishSession {
    fn drop(&mut self) {
        self.unload();
        let obj = self.obj();
        if let Some(dtor) = self.sf.dtor {
            unsafe { dtor(obj) };
        }
    }
}

static SDL2_CACHE: Mutex<Option<Option<Arc<Sdl2AudioFfi>>>> = Mutex::new(None);
static NDL_CACHE: Mutex<Option<Option<Arc<NdlV1Ffi>>>> = Mutex::new(None);
static STARFISH_CACHE: Mutex<Option<Option<Arc<StarfishFfi>>>> = Mutex::new(None);

fn lazy_sdl2() -> Option<Arc<Sdl2AudioFfi>> {
    if !allow_sdl2_audio() {
        return None;
    }
    let mut g = SDL2_CACHE.lock().ok()?;
    if g.is_none() {
        *g = Some(Sdl2AudioFfi::try_load().map(Arc::new));
    }
    g.as_ref().and_then(|o| o.clone())
}

fn lazy_ndl() -> Option<Arc<NdlV1Ffi>> {
    let mut g = NDL_CACHE.lock().ok()?;
    if g.is_none() {
        *g = Some(NdlV1Ffi::try_load().map(Arc::new));
    }
    g.as_ref().and_then(|o| o.clone())
}

fn lazy_starfish() -> Option<Arc<StarfishFfi>> {
    let mut g = STARFISH_CACHE.lock().ok()?;
    if g.is_none() {
        *g = Some(StarfishFfi::try_load().map(Arc::new));
    }
    g.as_ref().and_then(|o| o.clone())
}

enum ActivePipeline {
    Sdl2(Sdl2AudioSession),
    Ndl {
        ffi: Arc<NdlV1Ffi>,
        initialized: bool,
        audio_open: bool,
        media_loaded: bool,
    },
    Starfish(StarfishSession),
    DesktopFallback,
}

/// Stereo-linked per-frame linear volume ramp for click-free standalone PCM scaling.
#[derive(Debug, Clone)]
struct WebOsVolumeRamp {
    current: f32,
    target: f32,
    step: f32,
    remaining_frames: u32,
    ramp_frames: u32,
    initialized: bool,
}

impl WebOsVolumeRamp {
    fn new(sample_rate: u32, ramp_ms: u32) -> Self {
        let ramp_frames = ((sample_rate as u64 * ramp_ms as u64) / 1_000).max(1) as u32;
        Self {
            current: 1.0,
            target: 1.0,
            step: 0.0,
            remaining_frames: 0,
            ramp_frames,
            initialized: false,
        }
    }

    fn set_sample_rate(&mut self, sample_rate: u32, ramp_ms: u32) {
        self.ramp_frames = ((sample_rate as u64 * ramp_ms as u64) / 1_000).max(1) as u32;
        if self.remaining_frames > self.ramp_frames {
            self.remaining_frames = self.ramp_frames;
            self.step = (self.target - self.current) / (self.remaining_frames as f32);
        }
    }

    fn reset_for_new_stream(&mut self, initial_volume: f32) {
        self.current = initial_volume;
        self.target = initial_volume;
        self.step = 0.0;
        self.remaining_frames = 0;
        self.initialized = false;
    }

    #[inline]
    fn is_unity_steady(&self) -> bool {
        self.remaining_frames == 0 && (self.current - 1.0).abs() < 1e-6
    }

    #[inline]
    fn mark_initialized(&mut self) {
        self.initialized = true;
    }

    fn set_target(&mut self, volume: f32) {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if !self.initialized {
            self.current = clamped;
            self.target = clamped;
            self.step = 0.0;
            self.remaining_frames = 0;
        } else if (clamped - self.target).abs() > 1e-6 {
            self.target = clamped;
            self.remaining_frames = self.ramp_frames;
            self.step = (self.target - self.current) / (self.remaining_frames as f32);
        }
    }

    fn apply_s16le(&mut self, pcm: &mut [u8]) {
        self.initialized = true;
        if self.remaining_frames == 0 {
            if (self.current - 1.0).abs() < 1e-6 {
                return;
            }
            if self.current <= 1e-6 {
                pcm.fill(0);
                return;
            }
            // Steady-state Q15 fixed-point integer scaling (zero float conversions on ARMv7).
            let g_q15 = (self.current * 32_768.0).round() as i32;
            for pair in pcm.chunks_exact_mut(2) {
                let s = i16::from_le_bytes([pair[0], pair[1]]) as i32;
                let scaled =
                    ((s * g_q15 + 16_384) >> 15).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
                let b = scaled.to_le_bytes();
                pair[0] = b[0];
                pair[1] = b[1];
            }
            return;
        }
        let mut chunks = pcm.chunks_exact_mut(STEREO_S16LE_FRAME_BYTES);
        for frame in &mut chunks {
            let gain = self.next_gain();
            let l = i16::from_le_bytes([frame[0], frame[1]]);
            let r = i16::from_le_bytes([frame[2], frame[3]]);
            let c_l = ((l as f32) * gain).clamp(i16::MIN as f32, i16::MAX as f32);
            let sl = (if c_l >= 0.0 { c_l + 0.5 } else { c_l - 0.5 }) as i16;
            let c_r = ((r as f32) * gain).clamp(i16::MIN as f32, i16::MAX as f32);
            let sr = (if c_r >= 0.0 { c_r + 0.5 } else { c_r - 0.5 }) as i16;
            let lb = sl.to_le_bytes();
            let rb = sr.to_le_bytes();
            frame[0] = lb[0];
            frame[1] = lb[1];
            frame[2] = rb[0];
            frame[3] = rb[1];
        }
        let rem = chunks.into_remainder();
        if rem.len() >= 2 {
            let gain = self.current;
            let s = i16::from_le_bytes([rem[0], rem[1]]);
            let c_s = ((s as f32) * gain).clamp(i16::MIN as f32, i16::MAX as f32);
            let scaled = (if c_s >= 0.0 { c_s + 0.5 } else { c_s - 0.5 }) as i16;
            let b = scaled.to_le_bytes();
            rem[0] = b[0];
            rem[1] = b[1];
        }
    }

    #[inline]
    fn next_gain(&mut self) -> f32 {
        let gain = self.current;
        if self.remaining_frames > 0 {
            self.current += self.step;
            self.remaining_frames -= 1;
            if self.remaining_frames == 0 {
                self.current = self.target;
                self.step = 0.0;
            }
        }
        gain
    }
}

/// Scales signed 16-bit little-endian PCM samples in-place by `volume` (`0.0..=1.0`).
/// Uses unity bypass, zero-fill mute, and Q15 fixed-point integer scaling.
pub fn scale_pcm_s16le(pcm: &mut [u8], volume: f32) {
    let gain = if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if (gain - 1.0).abs() < 1e-6 {
        return;
    }
    if gain <= 1e-6 {
        pcm.fill(0);
        return;
    }
    let g_q15 = (gain * 32_768.0).round() as i32;
    for pair in pcm.chunks_exact_mut(2) {
        let sample = i16::from_le_bytes([pair[0], pair[1]]) as i32;
        let scaled =
            ((sample * g_q15 + 16_384) >> 15).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        let bytes = scaled.to_le_bytes();
        pair[0] = bytes[0];
        pair[1] = bytes[1];
    }
}

/// Audio backend targeting LG webOS NDL DirectMedia / Starfish Media APIs with safe desktop fallback.
/// Tracks playback position strictly from exact fed PCM frames / Starfish frame callbacks (zero drift).
pub struct WebOsAudioBackend {
    app_id: String,
    pipeline: ActivePipeline,
    kind: WebOsPipelineKind,
    current_url: Option<String>,
    quality: AudioQuality,
    sample_rate: u32,
    playing: bool,
    was_playing_before_focus_loss: bool,
    volume: f32,
    volume_ramp: WebOsVolumeRamp,
    // Exact drift-free frame/byte position accumulator
    pcm_base_position_ms: u32,
    pcm_frames_fed: u64,
    pcm_byte_remainder: usize,
    hw_position_ms: u32,
    stalled: bool,
    opening_device: bool,
    pcm_sink_buffer: Vec<u8>,
    /// Reusable pre-allocated scratch buffer for standalone volume scaling (0 heap allocs/chunk).
    volume_scratch: Vec<u8>,
}

impl WebOsAudioBackend {
    pub fn new(app_id: &str) -> Self {
        let sample_rate = DEFAULT_BACKEND_SAMPLE_RATE_HZ;
        let sdl2_session = lazy_sdl2().and_then(|ffi| Sdl2AudioSession::open(ffi, sample_rate).ok());
        let (pipeline, kind) = if let Some(sess) = sdl2_session {
            (ActivePipeline::Sdl2(sess), WebOsPipelineKind::Sdl2Audio)
        } else if let Some(ndl) = lazy_ndl() {
            let open = open_ndl_audio(&ndl, app_id, sample_rate);
            (
                ActivePipeline::Ndl {
                    ffi: ndl,
                    initialized: open.initialized,
                    audio_open: open.audio_open,
                    media_loaded: false,
                },
                WebOsPipelineKind::NdlDirectMedia,
            )
        } else if let Some(sf) = lazy_starfish() {
            (
                ActivePipeline::Starfish(StarfishSession::new(sf)),
                WebOsPipelineKind::StarfishMediaApis,
            )
        } else {
            (
                ActivePipeline::DesktopFallback,
                WebOsPipelineKind::DesktopFallback,
            )
        };

        Self {
            app_id: app_id.to_string(),
            pipeline,
            kind,
            current_url: None,
            quality: AudioQuality::High320,
            sample_rate,
            playing: false,
            was_playing_before_focus_loss: false,
            volume: 1.0,
            volume_ramp: WebOsVolumeRamp::new(sample_rate, WEBOS_VOLUME_RAMP_MS),
            pcm_base_position_ms: 0,
            pcm_frames_fed: 0,
            pcm_byte_remainder: 0,
            hw_position_ms: 0,
            stalled: false,
            opening_device: false,
            pcm_sink_buffer: Vec::new(),
            volume_scratch: Vec::with_capacity(16_384),
        }
    }

    pub fn pipeline_kind(&self) -> WebOsPipelineKind {
        self.kind
    }

    pub fn active_backend_name(&self) -> &'static str {
        match self.kind {
            WebOsPipelineKind::Sdl2Audio => "SDL2",
            WebOsPipelineKind::NdlDirectMedia => "NDL",
            WebOsPipelineKind::StarfishMediaApis => "Starfish",
            WebOsPipelineKind::DesktopFallback => "Headless",
        }
    }

    pub fn has_native_pipeline(&self) -> bool {
        self.kind != WebOsPipelineKind::DesktopFallback
    }

    pub fn app_id(&self) -> &str {
        &self.app_id
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn last_pcm_bytes(&self) -> &[u8] {
        &self.pcm_sink_buffer
    }

    pub fn star_media_id(&self) -> Option<&str> {
        match &self.pipeline {
            ActivePipeline::Starfish(s) => Some(s.media_id.as_str()),
            _ => None,
        }
    }

    /// Simulates advancing hardware/fed playback position in host unit tests.
    #[cfg(test)]
    pub fn advance_hw_position_ms(&mut self, delta_ms: u32) {
        if self.playing && !self.stalled {
            self.pcm_base_position_ms = self.pcm_base_position_ms.saturating_add(delta_ms);
            self.recompute_hw_position_ms();
        }
    }

    fn is_pcm_bufferstream_url(url: &str) -> bool {
        let trimmed = url.trim();
        trimmed.is_empty() || trimmed.starts_with("pcm://")
    }

    /// Builds a StarfishMediaAPIs audio-only `BUFFERSTREAM` Load JSON payload for raw s16le PCM.
    pub fn build_bufferstream_pcm_load_json(&self, start_position_ms: u32) -> String {
        let pts_ns = (start_position_ms as i64).saturating_mul(1_000_000);
        let freq_khz = (self.sample_rate.max(8_000) as f64) / 1000.0;
        format!(
            r#"{{"args":[{{"mediaTransportType":"BUFFERSTREAM","option":{{"appId":"{}","queryPosition":false,"seekMode":"keep-rate","externalStreamingInfo":{{"contents":{{"format":"RAW","provider":"Chrome","codec":{{"audio":"PCM"}},"esInfo":{{"pauseAtDecodeTime":false,"seperatedPTS":true,"ptsToDecode":{}}},"pcmInfo":{{"channels":2,"frequency":{:.3},"bitsPerSample":16,"format":"S16LE"}}}},"restartStreaming":false,"totalStreamSize":256,"bufferingCtrInfo":{{"preBufferByte":0,"bufferMinLevel":0,"bufferMaxLevel":0,"qBufferLevelAudio":0,"srcBufferLevelAudio":{{"minimum":1024,"maximum":1048576}}}}}},"adaptiveStreaming":{{"audioOnly":true}}}}}}]}}"#,
            self.app_id, pts_ns, freq_khz
        )
    }

    pub fn build_audio_load_json(&self, url: &str, quality: AudioQuality) -> String {
        if Self::is_pcm_bufferstream_url(url) {
            return self.build_bufferstream_pcm_load_json(0);
        }
        format!(
            r#"{{"args":[{{"mediaTransportType":"URI","option":{{"appId":"{}","audioOnly":true,"bitrateKbps":{},"uri":"{}"}}}}]}}"#,
            self.app_id,
            quality.bitrate_kbps(),
            spotirust_core::json::escape_json_str(url)
        )
    }

    fn reset_position_at(&mut self, pos_ms: u32) {
        self.pcm_base_position_ms = pos_ms;
        self.pcm_frames_fed = 0;
        self.pcm_byte_remainder = 0;
        self.hw_position_ms = pos_ms;
    }

    fn advance_position_by_bytes(&mut self, accepted_bytes: usize) {
        let total_bytes = self.pcm_byte_remainder + accepted_bytes;
        let frames = total_bytes / STEREO_S16LE_FRAME_BYTES;
        self.pcm_byte_remainder = total_bytes % STEREO_S16LE_FRAME_BYTES;
        self.pcm_frames_fed = self.pcm_frames_fed.saturating_add(frames as u64);
        self.recompute_hw_position_ms();
    }

    fn recompute_hw_position_ms(&mut self) {
        let sr = self.sample_rate.max(1) as u64;
        let elapsed_ms = (self.pcm_frames_fed.saturating_mul(1_000) / sr) as u32;
        self.hw_position_ms = self.pcm_base_position_ms.saturating_add(elapsed_ms);
    }

    fn reopen_ndl_if_needed(&mut self) -> Result<()> {
        let app_id = self.app_id.clone();
        let sample_rate = self.sample_rate;
        if let ActivePipeline::Ndl {
            ref ffi,
            ref mut initialized,
            ref mut audio_open,
            ref mut media_loaded,
        } = self.pipeline
        {
            let resource_released = NDL_RESOURCE_RELEASED.load(Ordering::Acquire);
            let need_reopen = resource_released || !*initialized;
            if need_reopen {
                self.opening_device = true;
                unsafe {
                    if *media_loaded {
                        if let Some(unload) = ffi.media_unload {
                            let _ = unload();
                        }
                        *media_loaded = false;
                    }
                    if *audio_open {
                        if let Some(close_fn) = ffi.audio_close {
                            let _ = close_fn();
                        }
                        *audio_open = false;
                    }
                    if *initialized {
                        let _ = (ffi.quit)();
                        *initialized = false;
                    }
                }
                let res = open_ndl_audio(ffi, &app_id, sample_rate);
                *initialized = res.initialized;
                *audio_open = res.audio_open;
                self.opening_device = false;
                if !*initialized {
                    self.stalled = true;
                    return Err(Error::Audio(
                        "Failed to reopen NDL DirectMedia after resource release".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    fn feed_pcm_internal(&mut self, pcm: &[u8], apply_volume: bool) -> Result<usize> {
        if pcm.is_empty() {
            return Ok(0);
        }
        if matches!(self.pipeline, ActivePipeline::Ndl { .. })
            && NDL_RESOURCE_RELEASED.load(Ordering::Acquire)
        {
            self.stalled = true;
            return Err(Error::Audio("NDL audio resource released by webOS".into()));
        }

        let mut scratch_guard: Option<Vec<u8>> = None;
        if apply_volume {
            if self.volume_ramp.is_unity_steady() {
                self.volume_ramp.mark_initialized();
            } else {
                let mut buf = std::mem::take(&mut self.volume_scratch);
                buf.clear();
                buf.extend_from_slice(pcm);
                self.volume_ramp.apply_s16le(&mut buf);
                scratch_guard = Some(buf);
            }
        }
        let data: &[u8] = match &scratch_guard {
            Some(buf) => buf.as_slice(),
            None => pcm,
        };

        let pts_ms = self.hw_position_ms as u64;
        // If Starfish was loaded in URI mode (or not yet loaded for PCM), switch to BUFFERSTREAM
        // before calling StarfishMediaAPIs::Feed.
        let need_starfish_bs = matches!(
            &self.pipeline,
            ActivePipeline::Starfish(session) if !session.loaded || !session.bufferstream_mode
        );
        if need_starfish_bs {
            let bs_json = self.build_bufferstream_pcm_load_json(self.hw_position_ms);
            let vol = self.volume;
            let is_playing = self.playing;
            if let ActivePipeline::Starfish(ref mut session) = self.pipeline {
                session.load(&bs_json)?;
                session.bufferstream_mode = true;
                session.set_volume(vol);
                if is_playing {
                    session.notify_foreground();
                    let _ = session.play();
                }
            }
        }
        let feed_res: Result<usize> = match &mut self.pipeline {
            ActivePipeline::Sdl2(session) => session.feed(data),
            ActivePipeline::Ndl {
                ffi,
                audio_open,
                media_loaded,
                ..
            } => {
                if *audio_open {
                    if let Some(play_fn) = ffi.audio_play {
                        let rc = unsafe {
                            play_fn(data.as_ptr() as *mut c_void, data.len() as c_uint)
                        };
                        if rc != 0 {
                            self.stalled = true;
                            Err(Error::Audio(format!(
                                "NDL_DirectAudioPlay failed with rc={}",
                                rc
                            )))
                        } else {
                            Ok(data.len())
                        }
                    } else {
                        Ok(data.len())
                    }
                } else if *media_loaded {
                    if let Some(feed_fn) = ffi.media_feed {
                        let rc = unsafe {
                            feed_fn(
                                data.as_ptr() as *const c_void,
                                data.len() as c_uint,
                                pts_ms as c_ulonglong,
                                1,
                            )
                        };
                        if rc != 0 {
                            self.stalled = true;
                            Err(Error::Audio(format!(
                                "NDL_DirectMediaFeed failed with rc={}",
                                rc
                            )))
                        } else {
                            Ok(data.len())
                        }
                    } else {
                        Ok(data.len())
                    }
                } else {
                    self.stalled = true;
                    Err(Error::Audio("NDL audio pipeline is not open".into()))
                }
            }
            ActivePipeline::Starfish(session) => session.feed(data, pts_ms),
            ActivePipeline::DesktopFallback => {
                if data.len() >= MAX_PCM_SINK_BYTES {
                    self.pcm_sink_buffer.clear();
                    let start = data.len() - MAX_PCM_SINK_BYTES;
                    self.pcm_sink_buffer.extend_from_slice(&data[start..]);
                } else {
                    let total = self.pcm_sink_buffer.len() + data.len();
                    if total > MAX_PCM_SINK_BYTES {
                        let excess = total - MAX_PCM_SINK_BYTES;
                        self.pcm_sink_buffer.drain(..excess);
                    }
                    self.pcm_sink_buffer.extend_from_slice(data);
                }
                Ok(data.len())
            }
        };

        // Always restore the pre-allocated scratch buffer even if the pipeline returned Err.
        if let Some(mut buf) = scratch_guard {
            buf.clear();
            self.volume_scratch = buf;
        }
        let accepted = feed_res?;
        if accepted > 0 {
            self.advance_position_by_bytes(accepted);
        }
        Ok(accepted)
    }
}

impl Default for WebOsAudioBackend {
    fn default() -> Self {
        let app_id = std::env::var("APPID")
            .or_else(|_| std::env::var("WEBOS_APP_ID"))
            .unwrap_or_else(|_| "com.spotirust.app".to_string());
        Self::new(&app_id)
    }
}

impl Drop for WebOsAudioBackend {
    fn drop(&mut self) {
        match &mut self.pipeline {
            ActivePipeline::Sdl2(session) => {
                session.flush();
            }
            ActivePipeline::Ndl {
                ffi,
                initialized,
                audio_open,
                media_loaded,
            } => unsafe {
                if *media_loaded {
                    if let Some(unload) = ffi.media_unload {
                        let _ = unload();
                    }
                    *media_loaded = false;
                }
                if *audio_open {
                    if let Some(close_fn) = ffi.audio_close {
                        let _ = close_fn();
                    }
                    *audio_open = false;
                }
                if *initialized {
                    let _ = (ffi.quit)();
                    *initialized = false;
                }
            },
            ActivePipeline::Starfish(session) => {
                session.unload();
            }
            ActivePipeline::DesktopFallback => {}
        }
    }
}

impl AudioBackend for WebOsAudioBackend {
    fn load_stream(&mut self, url: &str, quality: AudioQuality) -> Result<()> {
        let is_pcm_bs = Self::is_pcm_bufferstream_url(url);
        self.pcm_sink_buffer.clear();
        self.current_url = Some(if url.trim().is_empty() {
            "pcm://local".to_string()
        } else {
            url.to_string()
        });
        self.quality = quality;
        self.reset_position_at(0);
        self.playing = false;
        self.stalled = false;
        self.volume_ramp.reset_for_new_stream(self.volume);

        self.reopen_ndl_if_needed()?;

        // Only build Starfish JSON when Starfish is the active pipeline (avoids heap String
        // allocation on every SDL2/NDL/Desktop track load).
        let starfish_json = if matches!(self.pipeline, ActivePipeline::Starfish(_)) {
            Some(self.build_audio_load_json(url, quality))
        } else {
            None
        };
        let volume = self.volume;
        let sample_rate = self.sample_rate;
        match &mut self.pipeline {
            ActivePipeline::Sdl2(session) => {
                session.flush();
                session.pause();
            }
            ActivePipeline::Ndl {
                ffi,
                audio_open,
                media_loaded,
                ..
            } => {
                // If NDL_DirectAudioOpen wasn't available, fall back to NDL_DirectMediaLoad.
                if !*audio_open {
                    if let Some(load_fn) = ffi.media_load {
                        if *media_loaded {
                            if let Some(unload) = ffi.media_unload {
                                let _ = unsafe { unload() };
                            }
                            *media_loaded = false;
                        }
                        let info = NdlDirectMediaDataInfo {
                            audio_channels: 2,
                            audio_sample_rate: sample_rate as c_int,
                            audio_codec: 1,
                            pts: 0,
                        };
                        let rc = unsafe { load_fn(&info, None) };
                        if rc != 0 {
                            self.stalled = true;
                            return Err(Error::Audio(format!(
                                "NDL_DirectMediaLoad failed with rc={}",
                                rc
                            )));
                        }
                        *media_loaded = true;
                    }
                }
            }
            ActivePipeline::Starfish(session) => {
                if let Some(ref load_json) = starfish_json {
                    session.load(load_json)?;
                }
                session.bufferstream_mode = is_pcm_bs;
                session.set_volume(volume);
            }
            ActivePipeline::DesktopFallback => {}
        }
        Ok(())
    }

    fn play(&mut self) -> Result<()> {
        if self.current_url.is_none() {
            return Err(Error::Audio("No stream loaded".into()));
        }
        self.reopen_ndl_if_needed()?;
        if !self.playing {
            match &mut self.pipeline {
                ActivePipeline::Sdl2(session) => session.play(),
                ActivePipeline::Ndl {
                    ffi, audio_open, ..
                } => {
                    if *audio_open {
                        if let Some(resume_fn) = ffi.audio_resume {
                            let _ = unsafe { resume_fn() };
                        }
                    }
                }
                ActivePipeline::Starfish(session) => {
                    session.notify_foreground();
                    if !session.play() {
                        self.stalled = true;
                        return Err(Error::Audio("StarfishMediaAPIs::Play failed".into()));
                    }
                }
                ActivePipeline::DesktopFallback => {}
            }
            self.playing = true;
        }
        Ok(())
    }

    fn pause(&mut self) -> Result<()> {
        // Always pause SDL2 audio device even if `self.playing` was already false so a
        // paused sink can never spin its PulseAudio callback or burn idle CPU (#636).
        if let ActivePipeline::Sdl2(ref mut session) = self.pipeline {
            session.pause();
            self.playing = false;
            return Ok(());
        }
        if self.playing {
            match &mut self.pipeline {
                ActivePipeline::Sdl2(_) => unreachable!(),
                ActivePipeline::Ndl {
                    ffi, audio_open, ..
                } => {
                    if *audio_open {
                        if let Some(pause_fn) = ffi.audio_pause {
                            let _ = unsafe { pause_fn() };
                        }
                    }
                }
                ActivePipeline::Starfish(session) => {
                    let _ = session.pause();
                }
                ActivePipeline::DesktopFallback => {}
            }
            self.playing = false;
        }
        Ok(())
    }

    fn seek_ms(&mut self, position_ms: u32) -> Result<()> {
        self.flush_buffers();
        self.reset_position_at(position_ms);
        self.stalled = false;
        if let ActivePipeline::Starfish(ref mut session) = self.pipeline {
            let _ = session.seek_ms(position_ms);
        }
        Ok(())
    }

    fn set_volume(&mut self, volume: f32) -> Result<()> {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.volume = clamped;
        self.volume_ramp.set_target(clamped);
        if let ActivePipeline::Starfish(ref mut session) = self.pipeline {
            session.set_volume(clamped);
        }
        Ok(())
    }

    fn position_ms(&self) -> u32 {
        match &self.pipeline {
            ActivePipeline::Starfish(session) => {
                let cb_ms = session.status.frame_ms.load(Ordering::Acquire);
                if cb_ms >= 0 {
                    cb_ms as u32
                } else {
                    self.hw_position_ms
                }
            }
            _ => self.hw_position_ms,
        }
    }

    fn is_stalled(&self) -> bool {
        match &self.pipeline {
            ActivePipeline::Sdl2(_) => {}
            ActivePipeline::Ndl { .. } => {
                if NDL_RESOURCE_RELEASED.load(Ordering::Acquire) {
                    return true;
                }
            }
            ActivePipeline::Starfish(session) => {
                if session.status.error.load(Ordering::Acquire) != 0 {
                    return true;
                }
            }
            ActivePipeline::DesktopFallback => {}
        }
        self.stalled
    }

    fn is_ended(&self) -> bool {
        match &self.pipeline {
            ActivePipeline::Starfish(session) => session.status.ended.load(Ordering::Acquire) != 0,
            _ => false,
        }
    }

    fn stop(&mut self) -> Result<()> {
        self.playing = false;
        self.was_playing_before_focus_loss = false;
        self.reset_position_at(0);
        self.stalled = false;
        self.pcm_sink_buffer.clear();
        match &mut self.pipeline {
            ActivePipeline::Sdl2(session) => {
                session.pause();
                session.flush();
            }
            ActivePipeline::Ndl {
                ffi, media_loaded, ..
            } => {
                if *media_loaded {
                    if let Some(unload) = ffi.media_unload {
                        let _ = unsafe { unload() };
                    }
                    *media_loaded = false;
                }
            }
            ActivePipeline::Starfish(session) => {
                session.unload();
            }
            ActivePipeline::DesktopFallback => {}
        }
        Ok(())
    }

    fn feed_pcm(&mut self, pcm: &[u8]) -> Result<usize> {
        self.feed_pcm_internal(pcm, true)
    }

    fn feed_processed_pcm(&mut self, pcm: &[u8]) -> Result<usize> {
        // Already processed by AudioEngine's single-pass DSP chain — do NOT scale twice!
        self.feed_pcm_internal(pcm, false)
    }

    fn applies_software_volume(&self) -> bool {
        true
    }

    fn set_sample_rate(&mut self, sample_rate: u32) -> Result<()> {
        if sample_rate < 8_000 {
            return Err(Error::InvalidInput("Sample rate must be >= 8000 Hz".into()));
        }
        if sample_rate != self.sample_rate {
            // Preserve current hw_position_ms smoothly across sample-rate changes.
            let current_pos = self.hw_position_ms;
            let was_playing = self.playing;
            self.sample_rate = sample_rate;
            self.reset_position_at(current_pos);
            self.volume_ramp
                .set_sample_rate(sample_rate, WEBOS_VOLUME_RAMP_MS);

            if let ActivePipeline::Sdl2(ref mut session) = self.pipeline {
                session.reopen(sample_rate, was_playing)?;
            }

            // Reopen NDL_DirectAudioOpen with the new sampling frequency enum if currently open.
            if let ActivePipeline::Ndl {
                ref ffi,
                ref mut audio_open,
                ..
            } = self.pipeline
            {
                if *audio_open {
                    unsafe {
                        if let Some(close_fn) = ffi.audio_close {
                            let _ = close_fn();
                        }
                    }
                    *audio_open = false;
                    if let Some(open_fn) = ffi.audio_open {
                        let mut info = NdlAudioInfo {
                            number_of_channel: 2,
                            bit_per_sample: 16,
                            no_delay_mode: -1,
                            no_delay_upper_time: 0,
                            no_delay_lower_time: 0,
                            channel: 0,
                            source: 1, // PCM s16le
                            frequency: ndl_freq_enum(sample_rate),
                        };
                        let rc = unsafe { open_fn(&mut info) };
                        if rc != 0 {
                            self.stalled = true;
                            return Err(Error::Audio(format!(
                                "NDL_DirectAudioOpen failed for {} Hz with rc={}",
                                sample_rate, rc
                            )));
                        }
                        *audio_open = true;
                        if was_playing {
                            if let Some(resume_fn) = ffi.audio_resume {
                                unsafe {
                                    let _ = resume_fn();
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn flush_buffers(&mut self) {
        self.pcm_sink_buffer.clear();
        if let ActivePipeline::Sdl2(ref mut session) = self.pipeline {
            session.flush();
        }
        if let ActivePipeline::Ndl {
            ref ffi,
            audio_open,
            ..
        } = self.pipeline
        {
            if audio_open {
                unsafe {
                    if let Some(p) = ffi.audio_pause {
                        let _ = p();
                    }
                    if let Some(f) = ffi.audio_flush {
                        let _ = f();
                    }
                    if self.playing {
                        if let Some(r) = ffi.audio_resume {
                            let _ = r();
                        }
                    }
                }
            }
        }
    }

    fn is_opening_device(&self) -> bool {
        self.opening_device
    }

    fn on_focus_lost(&mut self) -> Result<()> {
        self.was_playing_before_focus_loss = self.playing;
        self.pause()?;
        match &mut self.pipeline {
            ActivePipeline::Sdl2(_) => {}
            ActivePipeline::Ndl { ffi, .. } => {
                if let Some(set_state) = ffi.set_app_state {
                    unsafe {
                        let _ = set_state(1); // background
                    }
                }
            }
            ActivePipeline::Starfish(session) => {
                session.notify_background();
            }
            ActivePipeline::DesktopFallback => {}
        }
        Ok(())
    }

    fn on_focus_gained(&mut self) -> Result<()> {
        match &mut self.pipeline {
            ActivePipeline::Sdl2(_) => {}
            ActivePipeline::Ndl { ffi, .. } => {
                if let Some(set_state) = ffi.set_app_state {
                    unsafe {
                        let _ = set_state(0); // foreground
                    }
                }
            }
            ActivePipeline::Starfish(session) => {
                session.notify_foreground();
            }
            ActivePipeline::DesktopFallback => {}
        }
        if self.is_stalled() {
            self.recover_pipeline()?;
        }
        if self.was_playing_before_focus_loss && self.current_url.is_some() {
            self.was_playing_before_focus_loss = false;
            self.play()?;
        }
        Ok(())
    }

    fn recover_pipeline(&mut self) -> Result<()> {
        let resume_pos = self.position_ms();
        let was_playing = self.playing;
        let url_opt = self.current_url.clone();
        let quality = self.quality;
        self.stalled = false;

        match &self.pipeline {
            ActivePipeline::Sdl2(_) => {
                let sample_rate = self.sample_rate;
                if let ActivePipeline::Sdl2(ref mut session) = self.pipeline {
                    session.reopen(sample_rate, was_playing)?;
                }
            }
            ActivePipeline::Ndl { .. } => {
                self.reopen_ndl_if_needed()?;
                let sample_rate = self.sample_rate;
                if url_opt.is_some() {
                    if let ActivePipeline::Ndl {
                        ref ffi,
                        initialized,
                        audio_open,
                        ref mut media_loaded,
                    } = self.pipeline
                    {
                        if initialized && !audio_open && !*media_loaded {
                            if let Some(load_fn) = ffi.media_load {
                                let info = NdlDirectMediaDataInfo {
                                    audio_channels: 2,
                                    audio_sample_rate: sample_rate as c_int,
                                    audio_codec: 1,
                                    pts: resume_pos as c_ulonglong,
                                };
                                let rc = unsafe { load_fn(&info, None) };
                                if rc != 0 {
                                    self.stalled = true;
                                    return Err(Error::Audio(format!(
                                        "NDL_DirectMediaLoad recovery failed with rc={}",
                                        rc
                                    )));
                                }
                                *media_loaded = true;
                            }
                        }
                    }
                }
            }
            ActivePipeline::Starfish(_) => {
                let is_bs = matches!(
                    &self.pipeline,
                    ActivePipeline::Starfish(s) if s.bufferstream_mode
                );
                if is_bs || url_opt.is_some() {
                    let load_json = if is_bs {
                        self.build_bufferstream_pcm_load_json(resume_pos)
                    } else if let Some(ref url) = url_opt {
                        self.build_audio_load_json(url, quality)
                    } else {
                        self.build_bufferstream_pcm_load_json(resume_pos)
                    };
                    let volume = self.volume;
                    if let ActivePipeline::Starfish(ref mut session) = self.pipeline {
                        session.load(&load_json)?;
                        session.bufferstream_mode = is_bs
                            || url_opt
                                .as_deref()
                                .map(Self::is_pcm_bufferstream_url)
                                .unwrap_or(true);
                        session.set_volume(volume);
                        if resume_pos > 0 && !session.bufferstream_mode {
                            let _ = session.seek_ms(resume_pos);
                        }
                        if was_playing {
                            session.notify_foreground();
                            let _ = session.play();
                        }
                    }
                }
            }
            ActivePipeline::DesktopFallback => {}
        }
        self.reset_position_at(resume_pos);
        self.playing = was_playing;
        Ok(())
    }

    fn name(&self) -> &'static str {
        match self.kind {
            WebOsPipelineKind::Sdl2Audio => "webos-sdl2-audio",
            WebOsPipelineKind::NdlDirectMedia => "webos-ndl-directmedia",
            WebOsPipelineKind::StarfishMediaApis => "webos-starfish",
            WebOsPipelineKind::DesktopFallback => "webos-desktop-fallback",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pcm_sink_buffer_bounded_above_one_megabyte() {
        let mut backend = WebOsAudioBackend::new("com.spotirust.app");
        backend
            .load_stream("https://audio.example/long.ogg", AudioQuality::High320)
            .unwrap();
        backend.play().unwrap();

        let chunk = vec![0x11u8; 32 * 1024];
        for _ in 0..32 {
            backend.feed_pcm(&chunk).unwrap();
            assert!(backend.last_pcm_bytes().len() <= MAX_PCM_SINK_BYTES);
        }
        assert_eq!(backend.last_pcm_bytes().len(), MAX_PCM_SINK_BYTES);
    }

    #[test]
    fn test_drift_free_position_accounting_on_small_chunks_44100_and_48000() {
        // 44.1 kHz: 1764 chunks of 100 bytes = 176,400 bytes = 44,100 frames = EXACTLY 1000 ms
        let mut b44 = WebOsAudioBackend::new("com.spotirust.app");
        b44.load_stream("https://audio.example/s44.ogg", AudioQuality::High320)
            .unwrap();
        b44.play().unwrap();
        let small = vec![0u8; 100];
        for _ in 0..1764 {
            b44.feed_processed_pcm(&small).unwrap();
        }
        assert_eq!(b44.position_ms(), 1_000);

        // 48 kHz: 1500 chunks of 128 bytes = 192,000 bytes = 48,000 frames = EXACTLY 1000 ms
        let mut b48 = WebOsAudioBackend::new("com.spotirust.app");
        b48.set_sample_rate(48_000).unwrap();
        b48.load_stream("https://audio.example/s48.ogg", AudioQuality::High320)
            .unwrap();
        b48.play().unwrap();
        let small128 = vec![0u8; 128];
        for _ in 0..1500 {
            b48.feed_processed_pcm(&small128).unwrap();
        }
        assert_eq!(b48.position_ms(), 1_000);
    }

    #[test]
    fn test_legacy_starfish_slot_guard_prevents_clobbering() {
        let a = 0x1000usize;
        let b = 0x2000usize;
        release_legacy_sf_slot(a);
        release_legacy_sf_slot(b);
        assert!(acquire_legacy_sf_slot(a).is_ok());
        assert!(acquire_legacy_sf_slot(b).is_err());
        release_legacy_sf_slot(b); // non-owner cannot clear `a`
        assert!(acquire_legacy_sf_slot(b).is_err());
        release_legacy_sf_slot(a); // owner clears cleanly
        assert!(acquire_legacy_sf_slot(b).is_ok());
        release_legacy_sf_slot(b);
    }

    #[test]
    fn test_starfish_status_resets_frame_ms_on_seek_and_ignores_stale_frames() {
        let status = StarfishStatus::new();
        assert_eq!(status.frame_ms.load(Ordering::Acquire), -1);

        handle_sf_event(&status, SF_EVENT_FRAME_READY, 42_000_000_000);
        assert_eq!(status.frame_ms.load(Ordering::Acquire), 42_000);

        status.resetting.store(1, Ordering::Release);
        status.frame_ms.store(-1, Ordering::Release);

        handle_sf_event(&status, SF_EVENT_FRAME_READY, 42_500_000_000);
        handle_sf_event(&status, SF_EVENT_END_OF_STREAM, 0);
        assert_eq!(status.frame_ms.load(Ordering::Acquire), -1);
        assert_eq!(status.ended.load(Ordering::Acquire), 0);

        handle_sf_event(&status, SF_EVENT_SEEK_DONE, 0);
        assert_eq!(status.resetting.load(Ordering::Acquire), 0);
        handle_sf_event(&status, SF_EVENT_FRAME_READY, 10_000_000_000);
        assert_eq!(status.frame_ms.load(Ordering::Acquire), 10_000);

        handle_sf_event(&status, SF_EVENT_ERROR, 5);
        handle_sf_event(&status, SF_EVENT_END_OF_STREAM, 0);
        assert_eq!(status.error.load(Ordering::Acquire), 5);
        assert_eq!(status.ended.load(Ordering::Acquire), 1);
        status.reset();
        assert_eq!(status.error.load(Ordering::Acquire), 0);
        assert_eq!(status.ended.load(Ordering::Acquire), 0);
        assert_eq!(status.frame_ms.load(Ordering::Acquire), -1);
    }

    #[test]
    fn test_webos_backend_smooth_volume_ramp_and_focus_recovery() {
        let mut backend = WebOsAudioBackend::new("com.spotirust.app");
        backend
            .load_stream("https://audio.example/ramp.ogg", AudioQuality::High320)
            .unwrap();
        backend.play().unwrap();

        let mut init_pcm = Vec::with_capacity(400);
        for _ in 0..100 {
            init_pcm.extend_from_slice(&10_000i16.to_le_bytes());
            init_pcm.extend_from_slice(&10_000i16.to_le_bytes());
        }
        backend.feed_pcm(&init_pcm).unwrap();

        backend.set_volume(0.25).unwrap();
        let ramp_frames =
            (DEFAULT_BACKEND_SAMPLE_RATE_HZ as usize * WEBOS_VOLUME_RAMP_MS as usize) / 1000;
        let mut ramp_pcm = Vec::with_capacity((ramp_frames + 16) * 4);
        for _ in 0..(ramp_frames + 16) {
            ramp_pcm.extend_from_slice(&10_000i16.to_le_bytes());
            ramp_pcm.extend_from_slice(&10_000i16.to_le_bytes());
        }
        backend.feed_pcm(&ramp_pcm).unwrap();

        let out = backend.last_pcm_bytes();
        let chunk_start = out.len() - ramp_pcm.len();
        let first_l = i16::from_le_bytes([out[chunk_start], out[chunk_start + 1]]);
        let first_r = i16::from_le_bytes([out[chunk_start + 2], out[chunk_start + 3]]);
        assert_eq!(first_l, first_r);
        assert!(
            first_l > 9_000,
            "expected smooth start near 10000, got {}",
            first_l
        );

        let last_l = i16::from_le_bytes([out[out.len() - 4], out[out.len() - 3]]);
        let last_r = i16::from_le_bytes([out[out.len() - 2], out[out.len() - 1]]);
        assert_eq!(last_l, last_r);
        assert!(
            (last_l - 2_500).abs() <= 2,
            "expected settled 2500, got {}",
            last_l
        );

        backend.on_focus_lost().unwrap();
        assert!(!backend.playing);
        backend.on_focus_gained().unwrap();
        assert!(backend.playing);
    }

    #[test]
    fn test_starfish_pcm_bufferstream_json_for_pcm_and_empty_url() {
        let mut backend = WebOsAudioBackend::new("com.spotirust.tv");
        let uri_json = backend.build_audio_load_json("https://audio.example/track.ogg", AudioQuality::High320);
        assert!(uri_json.contains(r#""mediaTransportType":"URI""#));

        let pcm_json = backend.build_audio_load_json("pcm://track1", AudioQuality::High320);
        assert!(pcm_json.contains(r#""mediaTransportType":"BUFFERSTREAM""#));
        assert!(pcm_json.contains(r#""audio":"PCM""#));
        assert!(pcm_json.contains(r#""frequency":44.100"#));
        assert!(pcm_json.contains(r#""audioOnly":true"#));

        backend.set_sample_rate(48_000).unwrap();
        let empty_json = backend.build_audio_load_json("", AudioQuality::High320);
        assert!(empty_json.contains(r#""mediaTransportType":"BUFFERSTREAM""#));
        assert!(empty_json.contains(r#""frequency":48.000"#));

        // load_stream accepts both empty URL and pcm:// without InvalidInput
        backend.load_stream("", AudioQuality::High320).unwrap();
        backend.load_stream("pcm://local", AudioQuality::High320).unwrap();
    }

    #[test]
    fn test_sdl2_audio_spec_layout_and_pipeline_kind() {
        let expected_size = 16 + 2 * std::mem::size_of::<*const c_void>();
        assert_eq!(std::mem::size_of::<SdlAudioSpec>(), expected_size);
        let spec = SdlAudioSpec::pcm16(44_100, 2, 2048);
        assert_eq!(spec.freq, 44_100);
        assert_eq!(spec.format, SDL_AUDIO_S16LSB);
        assert_eq!(spec.channels, 2);
        assert_eq!(spec.samples, 2048);
        assert!(!allow_sdl2_audio());
        let backend = WebOsAudioBackend::new("com.spotirust.tv");
        assert_ne!(backend.pipeline_kind(), WebOsPipelineKind::Sdl2Audio);
        assert!(!backend.active_backend_name().is_empty());
    }
}
