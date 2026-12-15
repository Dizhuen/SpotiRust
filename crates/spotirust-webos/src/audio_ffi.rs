//! Dynamic `dlopen` FFI bindings for LG webOS 3.5 audio pipelines:
//! - `libSDL2-2.0.so.0` / `libSDL2.so` (SDL2 PulseAudio PCM16 queue — preferred for PCM16)
//! - `libNDL_directmedia.so.1` / `libndl-directmedia.so.1` (NDL DirectMedia v1)
//! - `libstarfish-media-apis.so.1` / `libplayerAPIs.so.1` (StarfishMediaAPIs)
//!
//! Supports audio stream load, feed, play, pause, seek, volume, focus transitions,
//! pipeline recovery on error/EOS/resource-release, and unload, with a clean headless
//! fallback for host/CI builds without webOS libs.

use spotirust_core::error::{Error, Result};
use std::ffi::{c_void, CStr, CString};
use std::os::raw::{c_char, c_int, c_uint};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicUsize, Ordering};
use std::sync::Arc;

#[cfg(unix)]
extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
}

#[cfg(unix)]
const RTLD_LAZY_LOCAL: c_int = 1;

// NDL DirectMedia v1 audio source codes (webOS 3.5)
pub const NDL_AUDIO_SOURCE_PCM: c_int = 1;
pub const NDL_AUDIO_SOURCE_MP3: c_int = 2;
pub const NDL_AUDIO_SOURCE_AAC: c_int = 3;

// StarfishMediaAPIs event codes (ported from RustTube)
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    Pcm16,
    AacAdts,
    Mp3,
    OggVorbis,
}

impl AudioCodec {
    pub fn ndl_source_code(self) -> c_int {
        match self {
            AudioCodec::Pcm16 => NDL_AUDIO_SOURCE_PCM,
            AudioCodec::Mp3 => NDL_AUDIO_SOURCE_MP3,
            AudioCodec::AacAdts | AudioCodec::OggVorbis => NDL_AUDIO_SOURCE_AAC,
        }
    }

    pub fn starfish_codec_name(self) -> &'static str {
        match self {
            AudioCodec::Pcm16 => "PCM",
            AudioCodec::AacAdts => "AAC",
            AudioCodec::Mp3 => "MP3",
            AudioCodec::OggVorbis => "VORBIS",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioStreamConfig {
    pub app_id: String,
    pub codec: AudioCodec,
    pub sample_rate: u32,
    pub channels: u8,
    pub bits_per_sample: u8,
    pub start_position_ms: u64,
}

impl Default for AudioStreamConfig {
    fn default() -> Self {
        let app_id = std::env::var("APPID")
            .or_else(|_| std::env::var("WEBOS_APP_ID"))
            .unwrap_or_else(|_| "com.spotirust.app".to_string());
        Self {
            app_id,
            codec: AudioCodec::AacAdts,
            sample_rate: 44100,
            channels: 2,
            bits_per_sample: 16,
            start_position_ms: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioBackendKind {
    Sdl2Audio,
    NdlDirectMedia,
    StarfishMediaApis,
    Headless,
}

impl AudioBackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AudioBackendKind::Sdl2Audio => "SDL2",
            AudioBackendKind::NdlDirectMedia => "NDL",
            AudioBackendKind::StarfishMediaApis => "Starfish",
            AudioBackendKind::Headless => "Headless",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioState {
    Unloaded,
    Loaded,
    Playing,
    Paused,
}

/// Maps sample rate in Hz to LG webOS 3.5 `NDL_DIRECTAUDIO_SAMPLING_FREQ` enum.
pub fn ndl_freq_enum(hz: u32) -> c_int {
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
        _ => 10,
    }
}

/// Builds the StarfishMediaAPIs audio-only BUFFERSTREAM Load JSON payload.
pub fn build_starfish_audio_load_json(cfg: &AudioStreamConfig) -> String {
    let pts_ns = (cfg.start_position_ms as i64).saturating_mul(1_000_000);
    let freq_khz = (cfg.sample_rate.max(8000) as f64) / 1000.0;
    let ch = cfg.channels.clamp(1, 6);
    let bits = cfg.bits_per_sample.max(16);
    let codec = cfg.codec.starfish_codec_name();
    let codec_info = match cfg.codec {
        AudioCodec::AacAdts => format!(
            r#""aacInfo":{{"channels":{},"format":"adts","frequency":{:.3},"profile":2}}"#,
            ch, freq_khz
        ),
        AudioCodec::Mp3 => format!(
            r#""mp3Info":{{"channels":{},"frequency":{:.3}}}"#,
            ch, freq_khz
        ),
        AudioCodec::OggVorbis => format!(
            r#""vorbisInfo":{{"channels":{},"frequency":{:.3}}}"#,
            ch, freq_khz
        ),
        AudioCodec::Pcm16 => format!(
            r#""pcmInfo":{{"channels":{},"frequency":{:.3},"bitsPerSample":{},"format":"S16LE"}}"#,
            ch, freq_khz, bits
        ),
    };
    format!(
        r#"{{"args":[{{"mediaTransportType":"BUFFERSTREAM","option":{{"appId":"{}","queryPosition":false,"seekMode":"keep-rate","externalStreamingInfo":{{"contents":{{"format":"RAW","provider":"Chrome","codec":{{"audio":"{}"}},"esInfo":{{"pauseAtDecodeTime":false,"seperatedPTS":true,"ptsToDecode":{}}},{}}},"restartStreaming":false,"totalStreamSize":256,"bufferingCtrInfo":{{"preBufferByte":0,"bufferMinLevel":0,"bufferMaxLevel":0,"qBufferLevelAudio":0,"srcBufferLevelAudio":{{"minimum":1024,"maximum":1048576}}}}}},"adaptiveStreaming":{{"audioOnly":true}}}}}}]}}"#,
        cfg.app_id, codec, pts_ns, codec_info
    )
}

// ============================================================================
// SDL2 Audio FFI (`libSDL2-2.0.so.0` / `libSDL2.so`) — PCM16 PulseAudio queue
// ============================================================================

pub const SDL_INIT_AUDIO: u32 = 0x0000_0010;
pub const SDL_AUDIO_S16LSB: u16 = 0x8010;
/// ~500 ms of 44100 Hz stereo 16-bit PCM (44100 * 2 * 2 * 0.5 = 88,200 bytes).
/// Balances LG webOS PulseAudio underrun immunity against seek/pause responsiveness.
pub const SDL_MAX_QUEUED_AUDIO_BYTES: u32 = 88_200;

/// Exact C ABI layout of SDL2 `SDL_AudioSpec`.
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
    pub fn pcm16(sample_rate: u32, channels: u8, samples: u16) -> Self {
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

pub struct Sdl2AudioFfi {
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
    pub fn try_load() -> Option<Self> {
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
                        dlclose(h);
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
    pub fn try_load() -> Option<Self> {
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

struct Sdl2AudioSession {
    ffi: Arc<Sdl2AudioFfi>,
    dev_id: u32,
}

impl Sdl2AudioSession {
    fn open(ffi: Arc<Sdl2AudioFfi>, cfg: &AudioStreamConfig) -> Result<Self> {
        unsafe {
            if (ffi.init_subsystem)(SDL_INIT_AUDIO) < 0 {
                return Err(Error::Audio("SDL_InitSubSystem(SDL_INIT_AUDIO) failed".into()));
            }
            let desired = SdlAudioSpec::pcm16(cfg.sample_rate, cfg.channels, 2048);
            let mut obtained = SdlAudioSpec::pcm16(cfg.sample_rate, cfg.channels, 2048);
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
            Ok(Self { ffi, dev_id })
        }
    }

    fn play(&self) {
        unsafe {
            (self.ffi.pause_audio_device)(self.dev_id, 0);
        }
    }

    fn pause(&self) {
        unsafe {
            (self.ffi.pause_audio_device)(self.dev_id, 1);
        }
    }

    fn flush(&self) {
        unsafe {
            (self.ffi.clear_queued_audio)(self.dev_id);
        }
    }

    fn feed(&self, bytes: &[u8]) -> Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        unsafe {
            let queued = (self.ffi.get_queued_audio_size)(self.dev_id);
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
        Ok(bytes.len())
    }
}

impl Drop for Sdl2AudioSession {
    fn drop(&mut self) {
        if self.dev_id != 0 {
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
// NDL DirectMedia v1 FFI (`libNDL_directmedia.so.1` / `libndl-directmedia.so.1`)
// ============================================================================

#[repr(C)]
struct NdlAudioInfo {
    number_of_channel: c_uint,
    bit_per_sample: c_uint,
    no_delay_mode: c_int,
    no_delay_upper_time: c_int,
    no_delay_lower_time: c_int,
    channel: c_int,
    source: c_int,
    frequency: c_int,
}

static NDL_RESOURCE_RELEASED: AtomicBool = AtomicBool::new(false);

extern "C" fn ndl_resource_released(_kind: *const c_char) {
    NDL_RESOURCE_RELEASED.store(true, Ordering::Release);
}

pub struct NdlAudioFfi {
    _lib: *mut c_void,
    init: unsafe extern "C" fn(*const c_char, Option<extern "C" fn(*const c_char)>) -> c_int,
    set_app_state: Option<unsafe extern "C" fn(c_int) -> c_int>,
    quit: unsafe extern "C" fn() -> c_int,
    audio_open: unsafe extern "C" fn(*mut NdlAudioInfo) -> c_int,
    audio_close: unsafe extern "C" fn() -> c_int,
    audio_play: unsafe extern "C" fn(*mut c_void, c_uint) -> c_int,
    audio_pause: Option<unsafe extern "C" fn() -> c_int>,
    audio_resume: Option<unsafe extern "C" fn() -> c_int>,
    audio_flush: Option<unsafe extern "C" fn() -> c_int>,
    audio_set_volume: Option<unsafe extern "C" fn(c_int) -> c_int>,
}

unsafe impl Send for NdlAudioFfi {}
unsafe impl Sync for NdlAudioFfi {}

impl NdlAudioFfi {
    #[cfg(unix)]
    pub fn try_load() -> Option<Self> {
        unsafe {
            let mut h = std::ptr::null_mut();
            for name in [
                "libNDL_directmedia.so.1",
                "libndl-directmedia.so.1",
                "libNDL_directmedia.so",
                "libndl-directmedia.so",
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
                        dlclose(h);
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
                audio_open: req!(
                    "NDL_DirectAudioOpen",
                    unsafe extern "C" fn(*mut NdlAudioInfo) -> c_int
                ),
                audio_close: req!("NDL_DirectAudioClose", unsafe extern "C" fn() -> c_int),
                audio_play: req!(
                    "NDL_DirectAudioPlay",
                    unsafe extern "C" fn(*mut c_void, c_uint) -> c_int
                ),
                audio_pause: opt!("NDL_DirectAudioPause", unsafe extern "C" fn() -> c_int),
                audio_resume: opt!("NDL_DirectAudioResume", unsafe extern "C" fn() -> c_int),
                audio_flush: opt!("NDL_DirectAudioFlush", unsafe extern "C" fn() -> c_int),
                audio_set_volume: opt!(
                    "NDL_DirectAudioSetVolume",
                    unsafe extern "C" fn(c_int) -> c_int
                ),
            })
        }
    }

    #[cfg(not(unix))]
    pub fn try_load() -> Option<Self> {
        None
    }
}

impl Drop for NdlAudioFfi {
    fn drop(&mut self) {
        #[cfg(unix)]
        if !self._lib.is_null() {
            unsafe {
                let _ = dlclose(self._lib);
            }
        }
    }
}

struct NdlAudioSession {
    ffi: Arc<NdlAudioFfi>,
    audio_open: bool,
}

impl NdlAudioSession {
    fn open(ffi: Arc<NdlAudioFfi>, cfg: &AudioStreamConfig) -> Result<Self> {
        NDL_RESOURCE_RELEASED.store(false, Ordering::Release);
        let c_id = CString::new(cfg.app_id.as_str())
            .unwrap_or_else(|_| CString::new("com.spotirust.app").unwrap());
        unsafe {
            if (ffi.init)(c_id.as_ptr(), Some(ndl_resource_released)) != 0 {
                return Err(Error::Audio("NDL_DirectMediaInit failed".into()));
            }
            if let Some(set_state) = ffi.set_app_state {
                let _ = set_state(0);
            }
            let mut info = NdlAudioInfo {
                number_of_channel: cfg.channels.max(1) as c_uint,
                bit_per_sample: cfg.bits_per_sample.max(16) as c_uint,
                no_delay_mode: -1,
                no_delay_upper_time: 0,
                no_delay_lower_time: 0,
                channel: 0,
                source: cfg.codec.ndl_source_code(),
                frequency: ndl_freq_enum(cfg.sample_rate),
            };
            if (ffi.audio_open)(&mut info) != 0 {
                let _ = (ffi.quit)();
                return Err(Error::Audio("NDL_DirectAudioOpen failed".into()));
            }
        }
        Ok(Self {
            ffi,
            audio_open: true,
        })
    }

    fn is_resource_released(&self) -> bool {
        !self.audio_open || NDL_RESOURCE_RELEASED.load(Ordering::Acquire)
    }

    fn set_app_state(&self, state: c_int) {
        if let Some(set_state) = self.ffi.set_app_state {
            unsafe {
                let _ = set_state(state);
            }
        }
    }

    fn feed(&self, data: &[u8]) -> Result<bool> {
        if data.is_empty() {
            return Ok(true);
        }
        if self.is_resource_released() {
            return Ok(false);
        }
        let rc = unsafe { (self.ffi.audio_play)(data.as_ptr() as *mut c_void, data.len() as c_uint) };
        Ok(rc == 0)
    }

    fn play(&self) {
        if let Some(resume) = self.ffi.audio_resume {
            unsafe {
                let _ = resume();
            }
        }
    }

    fn pause(&self) {
        if let Some(pause) = self.ffi.audio_pause {
            unsafe {
                let _ = pause();
            }
        }
    }

    /// Flushes NDL audio buffers. Resumes playback ONLY when `resume_after` is true
    /// (preserving the `Paused` state when seeking while paused).
    fn flush(&self, resume_after: bool) {
        unsafe {
            if let Some(pause) = self.ffi.audio_pause {
                let _ = pause();
            }
            if let Some(flush) = self.ffi.audio_flush {
                let _ = flush();
            }
            if resume_after {
                if let Some(resume) = self.ffi.audio_resume {
                    let _ = resume();
                }
            }
        }
    }

    fn set_volume(&self, volume: f32) {
        if let Some(set_vol) = self.ffi.audio_set_volume {
            let pct = (volume.clamp(0.0, 1.0) * 100.0).round() as c_int;
            unsafe {
                let _ = set_vol(pct);
            }
        }
    }
}

impl Drop for NdlAudioSession {
    fn drop(&mut self) {
        unsafe {
            if self.audio_open {
                let _ = (self.ffi.audio_close)();
                self.audio_open = false;
            }
            let _ = (self.ffi.quit)();
        }
    }
}

// ============================================================================
// StarfishMediaAPIs FFI (`libstarfish-media-apis.so.1` / `libplayerAPIs.so.1`)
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

struct StarfishStatus {
    loaded: AtomicI32,
    unloaded: AtomicI32,
    error: AtomicI32,
    playing: AtomicI32,
    ended: AtomicI32,
    resetting: AtomicI32,
    pts_ns: AtomicI64,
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
            pts_ns: AtomicI64::new(-1),
        }
    }

    #[cfg(test)]
    fn reset(&self) {
        self.loaded.store(0, Ordering::Release);
        self.unloaded.store(0, Ordering::Release);
        self.error.store(0, Ordering::Release);
        self.playing.store(0, Ordering::Release);
        self.ended.store(0, Ordering::Release);
        self.resetting.store(0, Ordering::Release);
        self.pts_ns.store(-1, Ordering::Release);
    }
}

/// Legacy StarfishMediaAPIs `Load(const char*, void(*)(int, int64_t, const char*))` has no
/// `user_data` pointer. We guard this single slot with atomic `compare_exchange` ownership
/// so a second legacy session cannot clobber an active session's pointer and `Drop` only
/// releases the slot it owns.
static SF_LEGACY_STATUS_PTR: AtomicUsize = AtomicUsize::new(0);

fn acquire_legacy_sf_slot(status_ptr: usize) -> bool {
    SF_LEGACY_STATUS_PTR
        .compare_exchange(0, status_ptr, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

fn release_legacy_sf_slot(status_ptr: usize) {
    let _ = SF_LEGACY_STATUS_PTR.compare_exchange(
        status_ptr,
        0,
        Ordering::AcqRel,
        Ordering::Acquire,
    );
}

fn handle_sf_event(status: &StarfishStatus, kind: c_int, value: i64) {
    // Ignore stale pre-seek frames and EOS callbacks while a seek reset is in flight.
    if (kind == SF_EVENT_FRAME_READY || kind == SF_EVENT_END_OF_STREAM)
        && status.resetting.load(Ordering::Acquire) != 0
    {
        return;
    }
    match kind {
        SF_EVENT_FRAME_READY => {
            status.pts_ns.store(value, Ordering::Release);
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

unsafe extern "C" fn sf_cb_with_data(
    kind: c_int,
    value: i64,
    _text: *const c_char,
    user: *mut c_void,
) {
    if !user.is_null() {
        handle_sf_event(&*(user as *const StarfishStatus), kind, value);
    }
}

unsafe extern "C" fn sf_cb_legacy(kind: c_int, value: i64, _text: *const c_char) {
    let ptr = SF_LEGACY_STATUS_PTR.load(Ordering::Acquire) as *const StarfishStatus;
    if !ptr.is_null() {
        handle_sf_event(&*ptr, kind, value);
    }
}

pub struct StarfishAudioFfi {
    _lib: *mut c_void,
    ctor_uid: Option<unsafe extern "C" fn(*mut c_void, *const c_char)>,
    ctor_void: Option<unsafe extern "C" fn(*mut c_void)>,
    dtor: Option<unsafe extern "C" fn(*mut c_void)>,
    load_with_data: Option<
        unsafe extern "C" fn(*mut c_void, *const c_char, SfCallbackWithData, *mut c_void) -> bool,
    >,
    load_legacy:
        Option<unsafe extern "C" fn(*mut c_void, *const c_char, SfCallbackLegacy) -> bool>,
    feed_modern: Option<unsafe extern "C" fn(*mut ModernStdString, *mut c_void, *const c_char)>,
    feed_legacy: Option<unsafe extern "C" fn(*mut LegacyStdString, *mut c_void, *const c_char)>,
    dtor_str_modern: Option<unsafe extern "C" fn(*mut ModernStdString)>,
    dtor_str_legacy: Option<unsafe extern "C" fn(*mut LegacyStdString)>,
    notify_foreground: unsafe extern "C" fn(*mut c_void) -> bool,
    notify_background: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    play: unsafe extern "C" fn(*mut c_void) -> bool,
    pause: unsafe extern "C" fn(*mut c_void) -> bool,
    unload: unsafe extern "C" fn(*mut c_void) -> bool,
    seek: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> bool>,
    set_volume: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> bool>,
}

unsafe impl Send for StarfishAudioFfi {}
unsafe impl Sync for StarfishAudioFfi {}

impl StarfishAudioFfi {
    #[cfg(unix)]
    pub fn try_load() -> Option<Self> {
        let libs = [
            "libstarfish-media-apis.so.1",
            "libplayerAPIs.so.1",
            "libplayerAPIs.so",
            "libstarfish-media-pipeline.so.1",
        ];
        let mut handle: *mut c_void = std::ptr::null_mut();
        for name in libs {
            if let Ok(c) = CString::new(name) {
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
            let ctor_uid = opt_sym!(
                "_ZN17StarfishMediaAPIsC1EPKc",
                unsafe extern "C" fn(*mut c_void, *const c_char)
            );
            let ctor_void = opt_sym!(
                "_ZN17StarfishMediaAPIsC1Ev",
                unsafe extern "C" fn(*mut c_void)
            );
            macro_rules! req_opt {
                ($opt:expr) => {
                    match $opt {
                        Some(v) => v,
                        None => {
                            dlclose(handle);
                            return None;
                        }
                    }
                };
            }
            if ctor_uid.is_none() && ctor_void.is_none() {
                dlclose(handle);
                return None;
            }
            let notify_foreground = req_opt!(opt_sym!(
                "_ZN17StarfishMediaAPIs16notifyForegroundEv",
                unsafe extern "C" fn(*mut c_void) -> bool
            ));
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
            let load_with_data = opt_sym!(
                "_ZN17StarfishMediaAPIs4LoadEPKcPFvixS1_PvES2_",
                unsafe extern "C" fn(*mut c_void, *const c_char, SfCallbackWithData, *mut c_void) -> bool
            );
            let load_legacy = opt_sym!(
                "_ZN17StarfishMediaAPIs4LoadEPKcPFvixS1_E",
                unsafe extern "C" fn(*mut c_void, *const c_char, SfCallbackLegacy) -> bool
            );
            if load_with_data.is_none() && load_legacy.is_none() {
                dlclose(handle);
                return None;
            }
            let feed_modern = opt_sym!(
                "_ZN17StarfishMediaAPIs4FeedB5cxx11EPKc",
                unsafe extern "C" fn(*mut ModernStdString, *mut c_void, *const c_char)
            );
            let feed_legacy = opt_sym!(
                "_ZN17StarfishMediaAPIs4FeedEPKc",
                unsafe extern "C" fn(*mut LegacyStdString, *mut c_void, *const c_char)
            );
            if feed_modern.is_none() && feed_legacy.is_none() {
                dlclose(handle);
                return None;
            }
            Some(Self {
                _lib: handle,
                ctor_uid,
                ctor_void,
                dtor: opt_sym!(
                    "_ZN17StarfishMediaAPIsD1Ev",
                    unsafe extern "C" fn(*mut c_void)
                ),
                load_with_data,
                load_legacy,
                feed_modern,
                feed_legacy,
                dtor_str_modern: opt_sym!(
                    "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEED1Ev",
                    unsafe extern "C" fn(*mut ModernStdString)
                ),
                dtor_str_legacy: opt_sym!(
                    "_ZNSsD1Ev",
                    unsafe extern "C" fn(*mut LegacyStdString)
                ),
                notify_foreground,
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
    pub fn try_load() -> Option<Self> {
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
        Err(Error::Audio("Starfish Feed symbol missing".into()))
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

impl Drop for StarfishAudioFfi {
    fn drop(&mut self) {
        #[cfg(unix)]
        if !self._lib.is_null() {
            unsafe {
                let _ = dlclose(self._lib);
            }
        }
    }
}

struct StarfishAudioSession {
    sf: Arc<StarfishAudioFfi>,
    storage: Box<StarfishStorage>,
    status: Box<StarfishStatus>,
    owns_legacy_slot: bool,
}

impl StarfishAudioSession {
    fn open(sf: Arc<StarfishAudioFfi>, cfg: &AudioStreamConfig) -> Result<Self> {
        let mut storage = Box::new(StarfishStorage { _data: [0u8; 4096] });
        let status = Box::new(StarfishStatus::new());
        let obj = storage.as_mut() as *mut StarfishStorage as *mut c_void;
        unsafe {
            if let Some(ctor) = sf.ctor_uid {
                ctor(obj, std::ptr::null());
            } else if let Some(ctor) = sf.ctor_void {
                ctor(obj);
            }
        }
        let load_json = build_starfish_audio_load_json(cfg);
        let c_load = CString::new(load_json)
            .map_err(|_| Error::Audio("Invalid Starfish audio load JSON".into()))?;
        let status_ptr = (&*status as *const StarfishStatus) as *mut c_void;
        let mut owns_legacy_slot = false;
        let ok = unsafe {
            let _ = (sf.notify_foreground)(obj);
            if let Some(load_fn) = sf.load_with_data {
                load_fn(obj, c_load.as_ptr(), sf_cb_with_data, status_ptr)
            } else if let Some(load_fn) = sf.load_legacy {
                if !acquire_legacy_sf_slot(status_ptr as usize) {
                    if let Some(dtor) = sf.dtor {
                        dtor(obj);
                    }
                    return Err(Error::Audio(
                        "Legacy Starfish callback slot already in use by another session".into(),
                    ));
                }
                owns_legacy_slot = true;
                load_fn(obj, c_load.as_ptr(), sf_cb_legacy)
            } else {
                false
            }
        };
        if !ok {
            if owns_legacy_slot {
                release_legacy_sf_slot(status_ptr as usize);
            }
            if let Some(dtor) = sf.dtor {
                unsafe {
                    dtor(obj);
                }
            }
            return Err(Error::Audio("StarfishMediaAPIs::Load failed".into()));
        }
        Ok(Self {
            sf,
            storage,
            status,
            owns_legacy_slot,
        })
    }

    fn obj_ptr(&mut self) -> *mut c_void {
        self.storage.as_mut() as *mut StarfishStorage as *mut c_void
    }

    fn has_error(&self) -> bool {
        self.status.error.load(Ordering::Acquire) != 0
    }

    fn is_ended(&self) -> bool {
        self.status.ended.load(Ordering::Acquire) != 0
    }

    fn pts_ms(&self) -> Option<u64> {
        let ns = self.status.pts_ns.load(Ordering::Acquire);
        if ns >= 0 {
            Some((ns / 1_000_000) as u64)
        } else {
            None
        }
    }

    fn notify_foreground(&mut self) {
        let obj = self.obj_ptr();
        unsafe {
            let _ = (self.sf.notify_foreground)(obj);
        }
    }

    fn notify_background(&mut self) {
        if let Some(bg) = self.sf.notify_background {
            let obj = self.obj_ptr();
            unsafe {
                let _ = bg(obj);
            }
        }
    }

    fn feed(&mut self, data: &[u8], pts_ms: u64) -> Result<bool> {
        if data.is_empty() {
            return Ok(true);
        }
        if self.has_error() {
            return Err(Error::Audio("Starfish pipeline is in error state".into()));
        }
        let pts_ns = (pts_ms as i64).saturating_mul(1_000_000);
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
        let obj = self.obj_ptr();
        match self
            .sf
            .feed_json_cstr(obj, stack_buf.as_ptr() as *const c_char)?
        {
            StarfishFeedOutcome::BufferFull => Ok(false),
            StarfishFeedOutcome::Ok => Ok(true),
            StarfishFeedOutcome::Rejected(reply) => {
                Err(Error::Audio(format!("Starfish Feed rejected: {}", reply)))
            }
        }
    }

    fn play(&mut self) -> bool {
        let obj = self.obj_ptr();
        unsafe { (self.sf.play)(obj) }
    }

    fn pause(&mut self) -> bool {
        let obj = self.obj_ptr();
        unsafe { (self.sf.pause)(obj) }
    }

    fn seek_ms(&mut self, position_ms: u64) -> bool {
        if let Some(seek_fn) = self.sf.seek {
            if let Ok(msg) = CString::new(format!("{}", position_ms)) {
                self.status.resetting.store(1, Ordering::Release);
                self.status.pts_ns.store(-1, Ordering::Release);
                self.status.ended.store(0, Ordering::Release);
                let obj = self.obj_ptr();
                let ok = unsafe {
                    let _ = (self.sf.pause)(obj);
                    seek_fn(obj, msg.as_ptr())
                };
                if !ok {
                    self.status.resetting.store(0, Ordering::Release);
                }
                return ok;
            }
        }
        false
    }

    fn set_volume(&mut self, volume: f32) {
        if let Some(vol_fn) = self.sf.set_volume {
            let pct = (volume.clamp(0.0, 1.0) * 100.0).round() as i32;
            let body = format!(r#"{{"volume":{}}}"#, pct);
            if let Ok(c) = CString::new(body) {
                let obj = self.obj_ptr();
                unsafe {
                    let _ = vol_fn(obj, c.as_ptr());
                }
            }
        }
    }
}

impl Drop for StarfishAudioSession {
    fn drop(&mut self) {
        let status_ptr = (&*self.status as *const StarfishStatus) as usize;
        let obj = self.obj_ptr();
        unsafe {
            let _ = (self.sf.unload)(obj);
        }
        if self.owns_legacy_slot {
            release_legacy_sf_slot(status_ptr);
        }
        if let Some(dtor) = self.sf.dtor {
            unsafe {
                dtor(obj);
            }
        }
    }
}

// ============================================================================
// Unified WebOsAudioEngine (SDL2 -> NDL -> Starfish -> Headless)
// ============================================================================

enum ActiveAudioSession {
    None,
    Sdl2(Sdl2AudioSession),
    Ndl(NdlAudioSession),
    Starfish(StarfishAudioSession),
    Headless,
}

/// High-level LG webOS 3.5 audio FFI controller supporting stream load, feed,
/// play, pause, seek, volume, focus transitions, pipeline recovery, and unload.
pub struct WebOsAudioEngine {
    sdl2_ffi: Option<Arc<Sdl2AudioFfi>>,
    ndl_ffi: Option<Arc<NdlAudioFfi>>,
    starfish_ffi: Option<Arc<StarfishAudioFfi>>,
    session: ActiveAudioSession,
    last_config: Option<AudioStreamConfig>,
    state: AudioState,
    was_playing_before_focus_loss: bool,
    volume: f32,
    position_ms: u64,
    bytes_fed: u64,
    recovery_count: u64,
}

impl WebOsAudioEngine {
    /// Probes `libSDL2-2.0.so.0` (when not headless/test), `libNDL_directmedia.so.1`,
    /// and `libstarfish-media-apis.so.1`, falling back safely to headless mode on CI/host.
    pub fn open_default() -> Self {
        let sdl2_ffi = if allow_sdl2_audio() {
            Sdl2AudioFfi::try_load().map(Arc::new)
        } else {
            None
        };
        Self {
            sdl2_ffi,
            ndl_ffi: NdlAudioFfi::try_load().map(Arc::new),
            starfish_ffi: StarfishAudioFfi::try_load().map(Arc::new),
            session: ActiveAudioSession::None,
            last_config: None,
            state: AudioState::Unloaded,
            was_playing_before_focus_loss: false,
            volume: 1.0,
            position_ms: 0,
            bytes_fed: 0,
            recovery_count: 0,
        }
    }

    pub fn headless() -> Self {
        Self {
            sdl2_ffi: None,
            ndl_ffi: None,
            starfish_ffi: None,
            session: ActiveAudioSession::None,
            last_config: None,
            state: AudioState::Unloaded,
            was_playing_before_focus_loss: false,
            volume: 1.0,
            position_ms: 0,
            bytes_fed: 0,
            recovery_count: 0,
        }
    }

    pub fn backend_kind(&self) -> AudioBackendKind {
        match &self.session {
            ActiveAudioSession::Sdl2(_) => AudioBackendKind::Sdl2Audio,
            ActiveAudioSession::Ndl(_) => AudioBackendKind::NdlDirectMedia,
            ActiveAudioSession::Starfish(_) => AudioBackendKind::StarfishMediaApis,
            ActiveAudioSession::Headless => AudioBackendKind::Headless,
            ActiveAudioSession::None => {
                if self.sdl2_ffi.is_some() {
                    AudioBackendKind::Sdl2Audio
                } else if self.ndl_ffi.is_some() {
                    AudioBackendKind::NdlDirectMedia
                } else if self.starfish_ffi.is_some() {
                    AudioBackendKind::StarfishMediaApis
                } else {
                    AudioBackendKind::Headless
                }
            }
        }
    }

    pub fn active_backend_name(&self) -> &'static str {
        self.backend_kind().as_str()
    }

    pub fn state(&self) -> AudioState {
        self.state
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn position_ms(&self) -> u64 {
        if let ActiveAudioSession::Starfish(ref s) = self.session {
            if let Some(hw_ms) = s.pts_ms() {
                return hw_ms;
            }
        }
        self.position_ms
    }

    pub fn bytes_fed(&self) -> u64 {
        self.bytes_fed
    }

    pub fn recovery_count(&self) -> u64 {
        self.recovery_count
    }

    pub fn has_error(&self) -> bool {
        match &self.session {
            ActiveAudioSession::Sdl2(_) => false,
            ActiveAudioSession::Ndl(s) => s.is_resource_released(),
            ActiveAudioSession::Starfish(s) => s.has_error(),
            ActiveAudioSession::Headless | ActiveAudioSession::None => false,
        }
    }

    pub fn is_ended(&self) -> bool {
        match &self.session {
            ActiveAudioSession::Starfish(s) => s.is_ended(),
            _ => false,
        }
    }

    pub fn needs_recovery(&self) -> bool {
        self.has_error() || (self.state == AudioState::Playing && self.is_ended())
    }

    pub fn load(&mut self, cfg: &AudioStreamConfig) -> Result<()> {
        self.unload()?;
        self.last_config = Some(cfg.clone());
        self.position_ms = cfg.start_position_ms;
        self.bytes_fed = 0;

        if cfg.codec == AudioCodec::Pcm16 && allow_sdl2_audio() {
            if let Some(ref sdl) = self.sdl2_ffi {
                if let Ok(sess) = Sdl2AudioSession::open(sdl.clone(), cfg) {
                    self.session = ActiveAudioSession::Sdl2(sess);
                    self.state = AudioState::Loaded;
                    return Ok(());
                }
            }
        }
        if let Some(ref ndl) = self.ndl_ffi {
            if let Ok(sess) = NdlAudioSession::open(ndl.clone(), cfg) {
                sess.set_volume(self.volume);
                self.session = ActiveAudioSession::Ndl(sess);
                self.state = AudioState::Loaded;
                return Ok(());
            }
        }
        if let Some(ref sf) = self.starfish_ffi {
            if let Ok(mut sess) = StarfishAudioSession::open(sf.clone(), cfg) {
                sess.set_volume(self.volume);
                self.session = ActiveAudioSession::Starfish(sess);
                self.state = AudioState::Loaded;
                return Ok(());
            }
        }
        self.session = ActiveAudioSession::Headless;
        self.state = AudioState::Loaded;
        Ok(())
    }

    /// Rebuilds the underlying NDL or Starfish pipeline at the current position
    /// after a hardware error, EOS, or webOS resource release, preserving volume and play state.
    pub fn recover(&mut self) -> Result<()> {
        let mut cfg = match self.last_config.clone() {
            Some(c) => c,
            None => return Err(Error::Audio("Cannot recover: no audio stream loaded".into())),
        };
        let resume_pos = self.position_ms();
        let was_playing = self.state == AudioState::Playing;
        cfg.start_position_ms = resume_pos;

        self.load(&cfg)?;
        self.recovery_count += 1;
        if was_playing {
            self.play()?;
        }
        Ok(())
    }

    pub fn on_focus_lost(&mut self) -> Result<()> {
        self.was_playing_before_focus_loss = self.state == AudioState::Playing;
        if self.state == AudioState::Playing {
            self.pause()?;
        }
        match &mut self.session {
            ActiveAudioSession::Sdl2(_) => {}
            ActiveAudioSession::Ndl(s) => s.set_app_state(1),
            ActiveAudioSession::Starfish(s) => s.notify_background(),
            ActiveAudioSession::Headless | ActiveAudioSession::None => {}
        }
        Ok(())
    }

    pub fn on_focus_gained(&mut self) -> Result<()> {
        match &mut self.session {
            ActiveAudioSession::Sdl2(_) => {}
            ActiveAudioSession::Ndl(s) => s.set_app_state(0),
            ActiveAudioSession::Starfish(s) => s.notify_foreground(),
            ActiveAudioSession::Headless | ActiveAudioSession::None => {}
        }
        if self.needs_recovery() && self.last_config.is_some() {
            self.recover()?;
        }
        if self.was_playing_before_focus_loss && self.state != AudioState::Unloaded {
            self.was_playing_before_focus_loss = false;
            self.play()?;
        }
        Ok(())
    }

    pub fn feed(&mut self, data: &[u8], pts_ms: u64) -> Result<bool> {
        let accepted = match &mut self.session {
            ActiveAudioSession::Sdl2(s) => {
                if data.is_empty() {
                    true
                } else {
                    s.feed(data)? > 0
                }
            }
            ActiveAudioSession::Ndl(s) => s.feed(data)?,
            ActiveAudioSession::Starfish(s) => s.feed(data, pts_ms)?,
            ActiveAudioSession::Headless => true,
            ActiveAudioSession::None => {
                return Err(Error::Audio("Audio stream not loaded".into()));
            }
        };
        if accepted {
            self.bytes_fed = self.bytes_fed.saturating_add(data.len() as u64);
            self.position_ms = pts_ms;
        }
        Ok(accepted)
    }

    pub fn play(&mut self) -> Result<()> {
        match &mut self.session {
            ActiveAudioSession::Sdl2(s) => s.play(),
            ActiveAudioSession::Ndl(s) => s.play(),
            ActiveAudioSession::Starfish(s) => {
                s.notify_foreground();
                let _ = s.play();
            }
            ActiveAudioSession::Headless => {}
            ActiveAudioSession::None => {
                return Err(Error::Audio("Audio stream not loaded".into()));
            }
        }
        self.state = AudioState::Playing;
        Ok(())
    }

    pub fn pause(&mut self) -> Result<()> {
        match &mut self.session {
            ActiveAudioSession::Sdl2(s) => s.pause(),
            ActiveAudioSession::Ndl(s) => s.pause(),
            ActiveAudioSession::Starfish(s) => {
                let _ = s.pause();
            }
            ActiveAudioSession::Headless => {}
            ActiveAudioSession::None => {
                return Err(Error::Audio("Audio stream not loaded".into()));
            }
        }
        self.state = AudioState::Paused;
        Ok(())
    }

    pub fn seek_ms(&mut self, position_ms: u64) -> Result<()> {
        let resume_after = self.state == AudioState::Playing;
        match &mut self.session {
            ActiveAudioSession::Sdl2(s) => s.flush(),
            ActiveAudioSession::Ndl(s) => s.flush(resume_after),
            ActiveAudioSession::Starfish(s) => {
                let _ = s.seek_ms(position_ms);
            }
            ActiveAudioSession::Headless => {}
            ActiveAudioSession::None => {
                return Err(Error::Audio("Audio stream not loaded".into()));
            }
        }
        self.position_ms = position_ms;
        Ok(())
    }

    pub fn set_volume(&mut self, volume: f32) -> Result<()> {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.volume = clamped;
        match &mut self.session {
            ActiveAudioSession::Sdl2(_) => {}
            ActiveAudioSession::Ndl(s) => s.set_volume(clamped),
            ActiveAudioSession::Starfish(s) => s.set_volume(clamped),
            ActiveAudioSession::Headless | ActiveAudioSession::None => {}
        }
        Ok(())
    }

    pub fn unload(&mut self) -> Result<()> {
        self.session = ActiveAudioSession::None;
        self.state = AudioState::Unloaded;
        self.was_playing_before_focus_loss = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ndl_freq_enum_and_starfish_json() {
        assert_eq!(ndl_freq_enum(44100), 9);
        assert_eq!(ndl_freq_enum(48000), 10);
        assert_eq!(ndl_freq_enum(22050), 6);

        let cfg = AudioStreamConfig {
            app_id: "com.spotirust.app".to_string(),
            codec: AudioCodec::AacAdts,
            sample_rate: 44100,
            channels: 2,
            bits_per_sample: 16,
            start_position_ms: 15_000,
        };
        let json = build_starfish_audio_load_json(&cfg);
        assert!(json.contains("\"audioOnly\":true"));
        assert!(json.contains("\"audio\":\"AAC\""));
        assert!(json.contains("\"aacInfo\""));
        assert!(json.contains("\"ptsToDecode\":15000000000"));
        assert!(json.contains("\"frequency\":44.100"));

        let mp3_cfg = AudioStreamConfig {
            codec: AudioCodec::Mp3,
            sample_rate: 48000,
            ..cfg.clone()
        };
        let mp3_json = build_starfish_audio_load_json(&mp3_cfg);
        assert!(mp3_json.contains("\"audio\":\"MP3\""));
        assert!(mp3_json.contains("\"mp3Info\""));
        assert!(!mp3_json.contains("\"aacInfo\""));

        let vorbis_cfg = AudioStreamConfig {
            codec: AudioCodec::OggVorbis,
            sample_rate: 44100,
            ..cfg.clone()
        };
        let vorbis_json = build_starfish_audio_load_json(&vorbis_cfg);
        assert!(vorbis_json.contains("\"audio\":\"VORBIS\""));
        assert!(vorbis_json.contains("\"vorbisInfo\""));
        assert!(!vorbis_json.contains("\"aacInfo\""));

        let pcm_cfg = AudioStreamConfig {
            codec: AudioCodec::Pcm16,
            sample_rate: 48000,
            bits_per_sample: 16,
            ..cfg
        };
        let pcm_json = build_starfish_audio_load_json(&pcm_cfg);
        assert!(pcm_json.contains("\"audio\":\"PCM\""));
        assert!(pcm_json.contains("\"pcmInfo\""));
        assert!(pcm_json.contains("\"bitsPerSample\":16"));
        assert!(!pcm_json.contains("\"aacInfo\""));
    }

    #[test]
    fn test_headless_audio_engine_lifecycle_focus_and_recovery() {
        let mut engine = WebOsAudioEngine::headless();
        assert_eq!(engine.backend_kind(), AudioBackendKind::Headless);
        assert_eq!(engine.state(), AudioState::Unloaded);

        let cfg = AudioStreamConfig::default();
        engine.load(&cfg).unwrap();
        assert_eq!(engine.state(), AudioState::Loaded);

        engine.play().unwrap();
        assert_eq!(engine.state(), AudioState::Playing);
        assert!(engine.feed(&[0xFF, 0xF1, 0x50, 0x80], 250).unwrap());
        assert_eq!(engine.bytes_fed(), 4);
        assert_eq!(engine.position_ms(), 250);

        // Volume clamping including NaN / Infinity safety
        engine.set_volume(1.5).unwrap();
        assert!((engine.volume() - 1.0).abs() < 1e-6);
        engine.set_volume(f32::NAN).unwrap();
        assert_eq!(engine.volume(), 0.0);
        engine.set_volume(0.35).unwrap();
        assert!((engine.volume() - 0.35).abs() < 1e-6);

        // Focus lost pauses playback; focus gained resumes it
        engine.on_focus_lost().unwrap();
        assert_eq!(engine.state(), AudioState::Paused);
        engine.on_focus_gained().unwrap();
        assert_eq!(engine.state(), AudioState::Playing);

        // Pipeline recovery preserves position, volume, and playing state
        engine.seek_ms(42_000).unwrap();
        assert_eq!(engine.position_ms(), 42_000);
        engine.recover().unwrap();
        assert_eq!(engine.recovery_count(), 1);
        assert_eq!(engine.position_ms(), 42_000);
        assert_eq!(engine.state(), AudioState::Playing);
        assert!((engine.volume() - 0.35).abs() < 1e-6);

        // Seeking while paused preserves Paused state
        engine.pause().unwrap();
        assert_eq!(engine.state(), AudioState::Paused);
        engine.seek_ms(12_000).unwrap();
        assert_eq!(engine.state(), AudioState::Paused);
        assert_eq!(engine.position_ms(), 12_000);

        engine.unload().unwrap();
        assert_eq!(engine.state(), AudioState::Unloaded);
    }

    #[test]
    fn test_starfish_ffi_ignores_stale_frames_and_eos_during_seek() {
        let status = StarfishStatus::new();
        handle_sf_event(&status, SF_EVENT_FRAME_READY, 30_000_000_000);
        assert_eq!(status.pts_ns.load(Ordering::Acquire), 30_000_000_000);

        status.resetting.store(1, Ordering::Release);
        status.pts_ns.store(-1, Ordering::Release);
        handle_sf_event(&status, SF_EVENT_FRAME_READY, 31_000_000_000);
        handle_sf_event(&status, SF_EVENT_END_OF_STREAM, 0);
        assert_eq!(status.pts_ns.load(Ordering::Acquire), -1);
        assert_eq!(status.ended.load(Ordering::Acquire), 0);

        handle_sf_event(&status, SF_EVENT_SEEK_DONE, 0);
        handle_sf_event(&status, SF_EVENT_FRAME_READY, 5_000_000_000);
        assert_eq!(status.pts_ns.load(Ordering::Acquire), 5_000_000_000);

        handle_sf_event(&status, SF_EVENT_ERROR, 9);
        assert_eq!(status.error.load(Ordering::Acquire), 9);
        status.reset();
        assert_eq!(status.error.load(Ordering::Acquire), 0);
        assert_eq!(status.pts_ns.load(Ordering::Acquire), -1);
    }

    #[test]
    fn test_legacy_starfish_slot_guard_prevents_clobbering() {
        SF_LEGACY_STATUS_PTR.store(0, Ordering::Release);
        assert!(acquire_legacy_sf_slot(0x1000));
        assert!(!acquire_legacy_sf_slot(0x2000));
        // Wrong owner cannot release
        release_legacy_sf_slot(0x2000);
        assert_eq!(SF_LEGACY_STATUS_PTR.load(Ordering::Acquire), 0x1000);
        // Right owner releases cleanly
        release_legacy_sf_slot(0x1000);
        assert_eq!(SF_LEGACY_STATUS_PTR.load(Ordering::Acquire), 0);
        assert!(acquire_legacy_sf_slot(0x2000));
        release_legacy_sf_slot(0x2000);
    }

    #[test]
    fn test_sdl2_audio_spec_abi_layout_and_backend_kind() {
        // SDL_AudioSpec is 16 bytes of scalar fields + 2 pointers (24 bytes on 32-bit ARM, 32 on 64-bit).
        let expected_size = 16 + 2 * std::mem::size_of::<*const c_void>();
        assert_eq!(std::mem::size_of::<SdlAudioSpec>(), expected_size);
        assert_eq!(SDL_INIT_AUDIO, 0x0000_0010);
        assert_eq!(SDL_AUDIO_S16LSB, 0x8010);
        assert_eq!(SDL_MAX_QUEUED_AUDIO_BYTES, 88_200);

        let spec = SdlAudioSpec::pcm16(44_100, 2, 2048);
        assert_eq!(spec.freq, 44_100);
        assert_eq!(spec.format, SDL_AUDIO_S16LSB);
        assert_eq!(spec.channels, 2);
        assert_eq!(spec.samples, 2048);
        assert!(spec.callback.is_null());
        assert!(spec.userdata.is_null());

        assert_eq!(AudioBackendKind::Sdl2Audio.as_str(), "SDL2");
        assert_eq!(AudioBackendKind::NdlDirectMedia.as_str(), "NDL");
        assert_eq!(AudioBackendKind::StarfishMediaApis.as_str(), "Starfish");
        assert_eq!(AudioBackendKind::Headless.as_str(), "Headless");
        assert!(!allow_sdl2_audio());

        let engine = WebOsAudioEngine::headless();
        assert_eq!(engine.active_backend_name(), "Headless");
    }
}
