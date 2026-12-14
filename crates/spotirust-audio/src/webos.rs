//! Real LG webOS 3.5+ `StarfishMediaAPIs` (`libplayerAPIs.so.1` / `libstarfish-media-apis.so.1`)
//! and `libNDL_directmedia.so.1` hardware audio backend with safe desktop Linux fallback.
//!
//! ABI signatures ported directly from `RustTube/crates/rusttube-webos/src/starfish.rs` and `ndl.rs`.

use crate::backend::{AudioBackend, AudioQuality};
use spotirust_core::error::{Error, Result};
use std::ffi::{c_void, CStr, CString};
use std::os::raw::{c_char, c_int, c_uint, c_ulonglong};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(unix)]
extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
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

pub const MAX_PCM_SINK_BYTES: usize = 262_144;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebOsPipelineKind {
    NdlDirectMedia,
    StarfishMediaApis,
    DesktopFallback,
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

// ============================================================================
// Real `StarfishMediaAPIs` C++ ABI (from RustTube starfish.rs)
// ============================================================================

#[repr(C, align(16))]
struct StarfishStorage {
    _data: [u8; 4096],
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
    notify_foreground: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
    play: unsafe extern "C" fn(*mut c_void) -> bool,
    pause: unsafe extern "C" fn(*mut c_void) -> bool,
    unload: unsafe extern "C" fn(*mut c_void) -> bool,
    seek: Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> bool>,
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
            if ctor_uid.is_none() && ctor_void.is_none() {
                return None;
            }
            let play = opt_sym!(
                "_ZN17StarfishMediaAPIs4PlayEv",
                unsafe extern "C" fn(*mut c_void) -> bool
            )?;
            let pause = opt_sym!(
                "_ZN17StarfishMediaAPIs5PauseEv",
                unsafe extern "C" fn(*mut c_void) -> bool
            )?;
            let unload = opt_sym!(
                "_ZN17StarfishMediaAPIs6UnloadEv",
                unsafe extern "C" fn(*mut c_void) -> bool
            )?;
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
                notify_foreground: opt_sym!(
                    "_ZN17StarfishMediaAPIs16notifyForegroundEv",
                    unsafe extern "C" fn(*mut c_void) -> bool
                ),
                play,
                pause,
                unload,
                seek: opt_sym!(
                    "_ZN17StarfishMediaAPIs4SeekEPKc",
                    unsafe extern "C" fn(*mut c_void, *const c_char) -> bool
                ),
            })
        }
    }

    #[cfg(not(unix))]
    fn try_load() -> Option<Self> {
        None
    }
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
}

static LEGACY_SF_STATUS_PTR: AtomicU64 = AtomicU64::new(0);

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
        SF_EVENT_SEEK_DONE => { status.resetting.store(0, Ordering::Release); }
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
        }
    }

    fn obj(&mut self) -> *mut c_void {
        self.storage.as_mut() as *mut StarfishStorage as *mut c_void
    }

    fn load(&mut self, load_json: &str) -> Result<()> {
        let c_load = CString::new(load_json).map_err(|_| Error::Audio("Invalid Starfish JSON".into()))?;
        let status_ptr = (&*self.status as *const StarfishStatus) as *mut c_void;
        let obj = self.obj();
        let ok = unsafe {
            if let Some(fg) = self.sf.notify_foreground {
                let _ = fg(obj);
            }
            if let Some(load_fn) = self.sf.load_with_data {
                load_fn(obj, c_load.as_ptr(), starfish_cb_with_data, status_ptr)
            } else if let Some(load_fn) = self.sf.load_legacy {
                LEGACY_SF_STATUS_PTR.store(status_ptr as u64, Ordering::Release);
                load_fn(obj, c_load.as_ptr(), starfish_cb_legacy)
            } else {
                false
            }
        };
        if !ok {
            return Err(Error::Audio("StarfishMediaAPIs::Load failed".into()));
        }
        self.loaded = true;
        Ok(())
    }

    fn play(&mut self) -> bool {
        let obj = self.obj();
        unsafe { (self.sf.play)(obj) }
    }

    fn pause(&mut self) -> bool {
        let obj = self.obj();
        unsafe { (self.sf.pause)(obj) }
    }

    fn seek_ms(&mut self, pos_ms: u32) -> bool {
        self.status.resetting.store(1, Ordering::Release);
        self.status.frame_ms.store(-1, Ordering::Release);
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
    }
}

impl Drop for StarfishSession {
    fn drop(&mut self) {
        self.unload();
        LEGACY_SF_STATUS_PTR.store(0, Ordering::Release);
        let obj = self.obj();
        if let Some(dtor) = self.sf.dtor {
            unsafe { dtor(obj) };
        }
    }
}

static NDL_CACHE: Mutex<Option<Option<Arc<NdlV1Ffi>>>> = Mutex::new(None);
static STARFISH_CACHE: Mutex<Option<Option<Arc<StarfishFfi>>>> = Mutex::new(None);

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
    Ndl {
        ffi: Arc<NdlV1Ffi>,
        audio_open: bool,
    },
    Starfish(StarfishSession),
    DesktopFallback,
}

/// Scales signed 16-bit little-endian PCM samples in-place by `volume` (`0.0..=1.0`).
pub fn scale_pcm_s16le(pcm: &mut [u8], volume: f32) {
    let gain = if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if (gain - 1.0).abs() < 1e-6 {
        return;
    }
    for pair in pcm.chunks_exact_mut(2) {
        let sample = i16::from_le_bytes([pair[0], pair[1]]);
        let scaled = ((sample as f32) * gain).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        let bytes = scaled.to_le_bytes();
        pair[0] = bytes[0];
        pair[1] = bytes[1];
    }
}

/// Audio backend targeting LG webOS NDL DirectMedia / Starfish Media APIs with safe desktop fallback.
/// Tracks playback position strictly from actual fed PCM / Starfish frame callbacks (never blind wall-clock).
pub struct WebOsAudioBackend {
    app_id: String,
    pipeline: ActivePipeline,
    kind: WebOsPipelineKind,
    current_url: Option<String>,
    quality: AudioQuality,
    playing: bool,
    volume: f32,
    hw_position_ms: u32,
    stalled: bool,
    opening_device: bool,
    pcm_sink_buffer: Vec<u8>,
}

impl WebOsAudioBackend {
    pub fn new(app_id: &str) -> Self {
        let (pipeline, kind) = if let Some(ndl) = lazy_ndl() {
            let mut audio_open = false;
            if let Ok(c_app) = CString::new(app_id) {
                unsafe {
                    if (ndl.init)(c_app.as_ptr(), Some(ndl_resource_released)) == 0 {
                        if let Some(set_state) = ndl.set_app_state {
                            let _ = set_state(0);
                        }
                        if let Some(open_fn) = ndl.audio_open {
                            let mut info = NdlAudioInfo {
                                number_of_channel: 2,
                                bit_per_sample: 16,
                                no_delay_mode: -1,
                                no_delay_upper_time: 0,
                                no_delay_lower_time: 0,
                                channel: 0,
                                source: 3,
                                frequency: ndl_freq_enum(44100),
                            };
                            if open_fn(&mut info) == 0 {
                                audio_open = true;
                            }
                        }
                    }
                }
            }
            (
                ActivePipeline::Ndl {
                    ffi: ndl,
                    audio_open,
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
            playing: false,
            volume: 1.0,
            hw_position_ms: 0,
            stalled: false,
            opening_device: false,
            pcm_sink_buffer: Vec::new(),
        }
    }

    pub fn pipeline_kind(&self) -> WebOsPipelineKind {
        self.kind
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

    /// Simulates advancing hardware/fed playback position in host tests.
    pub fn advance_hw_position_ms(&mut self, delta_ms: u32) {
        if self.playing && !self.stalled {
            self.hw_position_ms = self.hw_position_ms.saturating_add(delta_ms);
        }
    }

    pub fn build_audio_load_json(&self, url: &str, quality: AudioQuality) -> String {
        format!(
            r#"{{"args":[{{"mediaTransportType":"URI","option":{{"appId":"{}","audioOnly":true,"bitrateKbps":{},"uri":"{}"}}}}]}}"#,
            self.app_id,
            quality.bitrate_kbps(),
            spotirust_core::json::escape_json_str(url)
        )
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
            ActivePipeline::Ndl { ffi, audio_open } => unsafe {
                if let Some(unload) = ffi.media_unload {
                    let _ = unload();
                }
                if *audio_open {
                    if let Some(close_fn) = ffi.audio_close {
                        let _ = close_fn();
                    }
                    *audio_open = false;
                }
                let _ = (ffi.quit)();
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
        if url.trim().is_empty() {
            return Err(Error::InvalidInput("Stream URL cannot be empty".into()));
        }
        self.pcm_sink_buffer.clear();
        self.current_url = Some(url.to_string());
        self.quality = quality;
        self.hw_position_ms = 0;
        self.playing = false;
        self.stalled = false;

        let load_json = self.build_audio_load_json(url, quality);
        match &mut self.pipeline {
            ActivePipeline::Ndl { ffi, .. } => {
                if let Some(load_fn) = ffi.media_load {
                    let info = NdlDirectMediaDataInfo {
                        audio_channels: 2,
                        audio_sample_rate: 44100,
                        audio_codec: 1,
                        pts: 0,
                    };
                    let _ = unsafe { load_fn(&info, None) };
                }
            }
            ActivePipeline::Starfish(session) => {
                session.load(&load_json)?;
            }
            ActivePipeline::DesktopFallback => {}
        }
        Ok(())
    }

    fn play(&mut self) -> Result<()> {
        if self.current_url.is_none() {
            return Err(Error::Audio("No stream loaded".into()));
        }
        if !self.playing {
            match &mut self.pipeline {
                ActivePipeline::Ndl { ffi, audio_open } => {
                    if *audio_open {
                        if let Some(resume_fn) = ffi.audio_resume {
                            let _ = unsafe { resume_fn() };
                        }
                    }
                }
                ActivePipeline::Starfish(session) => {
                    let _ = session.play();
                }
                ActivePipeline::DesktopFallback => {}
            }
            self.playing = true;
        }
        Ok(())
    }

    fn pause(&mut self) -> Result<()> {
        if self.playing {
            match &mut self.pipeline {
                ActivePipeline::Ndl { ffi, audio_open } => {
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
        self.hw_position_ms = position_ms;
        self.stalled = false;
        if let ActivePipeline::Starfish(ref mut session) = self.pipeline {
            let _ = session.seek_ms(position_ms);
        }
        Ok(())
    }

    fn set_volume(&mut self, volume: f32) -> Result<()> {
        self.volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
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
        if let ActivePipeline::Starfish(ref session) = self.pipeline {
            if session.status.error.load(Ordering::Acquire) != 0 {
                return true;
            }
        }
        self.stalled
    }

    fn stop(&mut self) -> Result<()> {
        self.playing = false;
        self.hw_position_ms = 0;
        self.stalled = false;
        self.pcm_sink_buffer.clear();
        match &mut self.pipeline {
            ActivePipeline::Ndl { ffi, .. } => {
                if let Some(unload) = ffi.media_unload {
                    let _ = unsafe { unload() };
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
        if pcm.is_empty() {
            return Ok(0);
        }
        let mut scaled = pcm.to_vec();
        scale_pcm_s16le(&mut scaled, self.volume);

        // Advance hardware position based on 44.1kHz stereo 16-bit PCM duration (176.4 bytes/ms)
        let delta_ms = ((scaled.len() as u64) * 1000 / 176_400) as u32;
        if delta_ms > 0 {
            self.hw_position_ms = self.hw_position_ms.saturating_add(delta_ms);
        }

        match &mut self.pipeline {
            ActivePipeline::Ndl { ffi, audio_open } => {
                if *audio_open {
                    if let Some(play_fn) = ffi.audio_play {
                        let _ = unsafe {
                            play_fn(scaled.as_mut_ptr() as *mut c_void, scaled.len() as c_uint)
                        };
                    }
                } else if let Some(feed_fn) = ffi.media_feed {
                    let _ = unsafe {
                        feed_fn(
                            scaled.as_ptr() as *const c_void,
                            scaled.len() as c_uint,
                            self.hw_position_ms as c_ulonglong,
                            1,
                        )
                    };
                }
            }
            ActivePipeline::Starfish(_) | ActivePipeline::DesktopFallback => {
                if scaled.len() >= MAX_PCM_SINK_BYTES {
                    self.pcm_sink_buffer.clear();
                    let start = scaled.len() - MAX_PCM_SINK_BYTES;
                    self.pcm_sink_buffer.extend_from_slice(&scaled[start..]);
                } else {
                    let total = self.pcm_sink_buffer.len() + scaled.len();
                    if total > MAX_PCM_SINK_BYTES {
                        let excess = total - MAX_PCM_SINK_BYTES;
                        self.pcm_sink_buffer.drain(..excess);
                    }
                    self.pcm_sink_buffer.extend_from_slice(&scaled);
                }
            }
        }
        Ok(scaled.len())
    }

    fn flush_buffers(&mut self) {
        self.pcm_sink_buffer.clear();
        if let ActivePipeline::Ndl { ref ffi, audio_open } = self.pipeline {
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

    fn name(&self) -> &'static str {
        match self.kind {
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

        // Feed > 1 MB (32 * 32 KB = 1,048,576 bytes) of PCM
        let chunk = vec![0x11u8; 32 * 1024];
        for _ in 0..32 {
            backend.feed_pcm(&chunk).unwrap();
            assert!(backend.last_pcm_bytes().len() <= MAX_PCM_SINK_BYTES);
        }
        assert_eq!(backend.last_pcm_bytes().len(), MAX_PCM_SINK_BYTES);
    }

    #[test]
    fn test_starfish_status_resets_frame_ms_on_seek_and_ignores_stale_frames() {
        let status = StarfishStatus::new();
        assert_eq!(status.frame_ms.load(Ordering::Acquire), -1);

        // Normal frame delivery at 42_000 ms
        handle_sf_event(&status, SF_EVENT_FRAME_READY, 42_000_000_000);
        assert_eq!(status.frame_ms.load(Ordering::Acquire), 42_000);

        // Simulate seek: resetting=1, frame_ms=-1
        status.resetting.store(1, Ordering::Release);
        status.frame_ms.store(-1, Ordering::Release);

        // Stale pre-seek frame arrives before SEEK_DONE -> must be ignored
        handle_sf_event(&status, SF_EVENT_FRAME_READY, 42_500_000_000);
        assert_eq!(status.frame_ms.load(Ordering::Acquire), -1);

        // SEEK_DONE clears resetting, new frame at 10_000 ms is accepted
        handle_sf_event(&status, SF_EVENT_SEEK_DONE, 0);
        assert_eq!(status.resetting.load(Ordering::Acquire), 0);
        handle_sf_event(&status, SF_EVENT_FRAME_READY, 10_000_000_000);
        assert_eq!(status.frame_ms.load(Ordering::Acquire), 10_000);
    }
}
