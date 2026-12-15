#![cfg_attr(not(feature = "native-playback"), allow(dead_code))]
//! Native autonomous Spotify playback engine for LG webOS 3.5 TVs.
//!
//! Bridges `librespot 0.8` (`Session` + `Player` + `Spirc` + `SoftMixer`) directly into
//! `spotirust_audio::WebOsAudioBackend` via a custom `Sink` with soft-knee limiting and
//! TPDF dithering (`f64 -> s16le`).
//!
//! When compiled without `--features native-playback` (e.g. local `rustc 1.63.0` checks),
//! provides the exact same public API as a zero-overhead stub with `is_supported() == false`.

use spotirust_core::json::JsonValue;
use spotirust_core::models::{ArtistPage, RadioStation, RepeatMode, Track};
use std::path::Path;

pub const LIBRESPOT_AUTH_CACHE_FILE: &str = "librespot_auth.json";

/// Commands sent from the UI/app loop to the native `librespot` playback worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeCmd {
    Activate,
    PlayUri(String),
    PlayTrackList(Vec<String>),
    #[allow(dead_code)]
    QueueUri(String),
    Pause,
    Resume,
    Next,
    Prev,
    SeekMs(u32),
    SetVolume(u8),
    SetShuffle(bool),
    SetRepeat(RepeatMode),
    SetCrossfade(u8),
    AuthenticatePlaybackToken(String),
    AuthenticateBlob { username: String, blob: Vec<u8> },
    /// Zero-quota `librespot` session metadata reads (Spotifast pattern).
    SessionFetchArtistPage(String),
    SessionFetchCollection { uri: String, req_gen: u64 },
    SessionFetchRadio(String),
    Shutdown,
}

/// Asynchronous playback and connection events emitted by the native `librespot` worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeEvent {
    Connecting,
    Connected {
        device_id: String,
        device_name: String,
    },
    Disconnected(String),
    TrackChanged {
        track_id: String,
        uri: String,
        name: String,
        artist: String,
        album: String,
        cover_url: String,
        duration_ms: u32,
    },
    Playing {
        position_ms: u32,
    },
    Paused {
        position_ms: u32,
    },
    Stopped,
    EndOfTrack {
        track_id: String,
    },
    VolumeChanged(u8),
    SessionArtistPageLoaded(Box<ArtistPage>),
    SessionArtistPageFallback(String),
    SessionCollectionLoaded {
        uri: String,
        req_gen: u64,
        tracks: Vec<Track>,
        total: usize,
    },
    SessionCollectionFallback {
        uri: String,
        req_gen: u64,
    },
    SessionRadioLoaded(Box<RadioStation>),
    SessionRadioFallback(String),
    Error(String),
}

/// Converts UI volume percentage (`0..=100`) to librespot `u16` (`0..=65535`).
#[inline]
pub fn volume_u8_to_u16(percent: u8) -> u16 {
    let clamped = percent.min(100) as u32;
    ((clamped * u16::MAX as u32 + 50) / 100) as u16
}

/// Converts librespot volume (`0..=65535`) to UI percentage (`0..=100`).
#[inline]
pub fn volume_u16_to_u8(volume: u16) -> u8 {
    (((volume as u32) * 100 + 32_767) / u16::MAX as u32).min(100) as u8
}

/// Returns `true` for individual playable items (`spotify:track:` / `spotify:episode:`)
/// vs. context URIs (`spotify:album:`, `spotify:playlist:`, `spotify:artist:`, etc.).
#[inline]
pub fn is_single_item_uri(uri: &str) -> bool {
    uri.starts_with("spotify:track:") || uri.starts_with("spotify:episode:")
}

/// Cached `librespot` Zeroconf / blob credentials stored in `config_dir/librespot_auth.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedLibrespotBlob {
    pub username: String,
    pub blob: Vec<u8>,
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let bytes = s.trim().as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Saves cached librespot blob credentials to `<config_dir>/librespot_auth.json`.
pub fn save_cached_blob(config_dir: &Path, username: &str, blob: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(config_dir)?;
    let path = config_dir.join(LIBRESPOT_AUTH_CACHE_FILE);
    let json = JsonValue::Object(vec![
        ("username".to_string(), JsonValue::String(username.to_string())),
        ("blob_hex".to_string(), JsonValue::String(hex_encode(blob))),
    ])
    .to_json_string();
    std::fs::write(path, json)
}

/// Loads cached librespot blob credentials from `<config_dir>/librespot_auth.json`, if present.
pub fn load_cached_blob(config_dir: &Path) -> Option<CachedLibrespotBlob> {
    let path = config_dir.join(LIBRESPOT_AUTH_CACHE_FILE);
    let raw = std::fs::read_to_string(path).ok()?;
    let json = JsonValue::parse(&raw).ok()?;
    let username = json.get("username")?.as_str()?.trim().to_string();
    let blob_hex = json.get("blob_hex")?.as_str()?;
    let blob = hex_decode(blob_hex)?;
    if username.is_empty() || blob.is_empty() {
        return None;
    }
    Some(CachedLibrespotBlob { username, blob })
}

// ============================================================================
// Native playback implementation (`--features native-playback`)
// ============================================================================

#[cfg(feature = "native-playback")]
mod imp {
    use super::{
        is_single_item_uri, load_cached_blob, save_cached_blob, volume_u16_to_u8, volume_u8_to_u16,
        CachedLibrespotBlob, NativeCmd, NativeEvent,
    };
    use crate::tv_log;
    use librespot_connect::{
        ConnectConfig, LoadContextOptions, LoadRequest, LoadRequestOptions,
        Options as LoadOptions, Spirc,
    };
    use librespot_core::authentication::Credentials;
    use librespot_core::cache::Cache;
    use librespot_core::config::{DeviceType, SessionConfig};
    use librespot_core::{Session, SpotifyUri};
    use librespot_metadata::audio::UniqueFields;
    use librespot_playback::audio_backend::{Sink, SinkError, SinkResult};
    use librespot_playback::config::{
        Bitrate, NormalisationMethod, NormalisationType, PlayerConfig, VolumeCtrl,
    };
    use librespot_playback::convert::Converter;
    use librespot_playback::decoder::AudioPacket;
    use librespot_playback::mixer::{self, Mixer, MixerConfig};
    use librespot_playback::player::{Player, PlayerEvent};
    use spotirust_audio::backend::{AudioBackend, AudioQuality};
    use spotirust_audio::decoder::{DitherMode, PcmConverter};
    use spotirust_audio::engine::SoftKneeLimiter;
    use spotirust_audio::webos::WebOsAudioBackend;
    use spotirust_core::models::RepeatMode;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering as AtomicOrdering};
    use std::sync::{mpsc as std_mpsc, Arc};
    use std::thread;
    use std::time::Duration;
    use tokio::sync::mpsc as tokio_mpsc;

    const WEBOS_APP_ID: &str = "com.spotirust.app";
    const SAMPLE_RATE_HZ: u32 = 44_100;
    const PCM_BACKPRESSURE_SLEEP_MS: u64 = 20;
    const PCM_BACKPRESSURE_MAX_RETRIES: u32 = 100; // ~2.0s before surfacing a stall error
    const INITIAL_BACKOFF_SECS: u64 = 1;
    const MAX_BACKOFF_SECS: u64 = 30;
    const POSITION_UPDATE_MS: u64 = 1_000;
    const SINK_SCRATCH_CAPACITY_BYTES: usize = 16_384;
    const DEFAULT_INITIAL_VOLUME_PCT: u8 = 80;
    /// ~15 ms anti-click stereo-linked fade-in after flush/seek/skip (662 frames @ 44.1 kHz).
    const ANTI_CLICK_FADE_FRAMES: u32 = 662;
    const GATED_PACE_MAX_MS: u64 = 50;
    const GATED_PACE_STEP_MS: u64 = 5;

    #[inline]
    fn send_native_event(tx: &std_mpsc::Sender<NativeEvent>, ev: NativeEvent) {
        let _ = tx.send(ev);
        spotirust_webos::wake_event_loop();
    }

    /// Custom `librespot` audio sink routing decoded PCM through `SoftKneeLimiter` +
    /// TPDF `PcmConverter` (`f64 -> s16le`) directly into LG webOS `WebOsAudioBackend`.
    #[derive(Clone)]
    pub(crate) struct CrossfadeShared {
        pub(crate) secs: Arc<AtomicU8>,
        pub(crate) out_gain_permille: Arc<AtomicU32>,
        pub(crate) track_epoch: Arc<AtomicU32>,
    }

    impl CrossfadeShared {
        pub(crate) fn new() -> Self {
            Self {
                secs: Arc::new(AtomicU8::new(0)),
                out_gain_permille: Arc::new(AtomicU32::new(1000)),
                track_epoch: Arc::new(AtomicU32::new(0)),
            }
        }
    }

    /// Lock-free control block shared between the Spirc command/event loop and
    /// `WebOsLibrespotSink` so explicit skips and seeks under `gapless: true`
    /// immediately flush SDL2 buffers, gate stale old-decoder packets, reset
    /// `SoftKneeLimiter`, and arm a 15 ms anti-click fade-in (matches `spotifast`
    /// `AudioControl::interrupt` / `handle_player_event`).
    pub(crate) struct SinkControl {
        pub(crate) waiting_for_track: AtomicBool,
        pub(crate) flush_and_reset: AtomicBool,
        pub(crate) fade_in_pending: AtomicBool,
    }

    impl SinkControl {
        pub(crate) fn new() -> Self {
            Self {
                waiting_for_track: AtomicBool::new(false),
                flush_and_reset: AtomicBool::new(false),
                fade_in_pending: AtomicBool::new(false),
            }
        }

        /// Called immediately before explicit track loads/skips (`PlayUri`, `PlayTrackList`,
        /// `Next`, `Prev`): gates stale old-decoder packets, requests immediate buffer flush
        /// + DSP reset, and arms a short anti-click fade-in for the incoming track.
        pub(crate) fn interrupt(&self) {
            self.waiting_for_track.store(true, AtomicOrdering::Release);
            self.flush_and_reset.store(true, AtomicOrdering::Release);
            self.fade_in_pending.store(true, AtomicOrdering::Release);
        }

        /// Called immediately on explicit `SeekMs`: flushes pre-seek buffered PCM,
        /// resets limiter history, and arms anti-click fade-in without gating packets.
        pub(crate) fn request_seek_flush(&self) {
            self.flush_and_reset.store(true, AtomicOrdering::Release);
            self.fade_in_pending.store(true, AtomicOrdering::Release);
        }

        /// Releases the packet gate once librespot transitions to the new track.
        pub(crate) fn on_track_changed(&self) {
            self.waiting_for_track.store(false, AtomicOrdering::Release);
        }

        /// Handles confirmed `PlayerEvent::Seeked` (including remote seeks and `Prev`
        /// rewinding the current track to 0 after `interrupt()`).
        pub(crate) fn on_seeked(&self) {
            self.flush_and_reset.store(true, AtomicOrdering::Release);
            self.fade_in_pending.store(true, AtomicOrdering::Release);
            self.waiting_for_track.store(false, AtomicOrdering::Release);
        }

        /// Releases any pending packet gate when playback stops.
        pub(crate) fn on_stopped(&self) {
            self.waiting_for_track.store(false, AtomicOrdering::Release);
        }
    }

    pub(crate) struct WebOsLibrespotSink {
        app_id: String,
        backend: Option<WebOsAudioBackend>,
        loaded: bool,
        started: bool,
        pending_start_err: Option<String>,
        converter: PcmConverter,
        limiter: SoftKneeLimiter,
        pcm_scratch: Vec<u8>,
        crossfade: CrossfadeShared,
        sink_control: Arc<SinkControl>,
        last_epoch: u32,
        fade_in_frame: u64,
        fade_in_frames: u64,
        smooth_gain: f64,
        anti_click_pos: u32,
        anti_click_len: u32,
    }

    impl WebOsLibrespotSink {
        #[cfg(test)]
        pub(crate) fn new(app_id: &str) -> Self {
            Self::new_with_controls(app_id, CrossfadeShared::new(), Arc::new(SinkControl::new()))
        }

        pub(crate) fn new_with_controls(
            app_id: &str,
            crossfade: CrossfadeShared,
            sink_control: Arc<SinkControl>,
        ) -> Self {
            tv_log::log_line(
                "NATIVE",
                &format!(
                    "WebOsLibrespotSink created (lazy audio init, app_id={})",
                    app_id
                ),
            );
            Self {
                app_id: app_id.to_string(),
                backend: None,
                loaded: false,
                started: false,
                pending_start_err: None,
                converter: PcmConverter::new(DitherMode::Tpdf),
                limiter: SoftKneeLimiter::new(SAMPLE_RATE_HZ as f64),
                pcm_scratch: Vec::with_capacity(SINK_SCRATCH_CAPACITY_BYTES),
                last_epoch: crossfade.track_epoch.load(AtomicOrdering::Relaxed),
                crossfade,
                sink_control,
                fade_in_frame: 0,
                fade_in_frames: 0,
                smooth_gain: 1.0,
                anti_click_pos: 0,
                anti_click_len: 0,
            }
        }

        #[cfg(test)]
        pub(crate) fn pcm_scratch_capacity(&self) -> usize {
            self.pcm_scratch.capacity()
        }

        #[cfg(test)]
        pub(crate) fn backend_last_pcm_bytes(&self) -> &[u8] {
            self.backend
                .as_ref()
                .map(|b| b.last_pcm_bytes())
                .unwrap_or(&[])
        }

        fn ensure_backend(&mut self) -> &mut WebOsAudioBackend {
            if self.backend.is_none() {
                tv_log::log_line(
                    "NATIVE",
                    &format!("Opening WebOsAudioBackend lazily (app_id={})", self.app_id),
                );
                self.backend = Some(WebOsAudioBackend::new(&self.app_id));
            }
            self.backend.as_mut().unwrap()
        }

        fn feed_all_pcm(&mut self, bytes: &[u8]) -> SinkResult<()> {
            let mut offset = 0usize;
            let mut zero_write_retries = 0u32;

            while offset < bytes.len() {
                // Abort stale packet immediately if a skip/seek interrupt arrived mid-write.
                if self.sink_control.waiting_for_track.load(AtomicOrdering::Acquire)
                    || self.sink_control.flush_and_reset.load(AtomicOrdering::Acquire)
                {
                    return Ok(());
                }
                let res = self.ensure_backend().feed_processed_pcm(&bytes[offset..]);
                match res {
                    Ok(0) => {
                        zero_write_retries += 1;
                        if zero_write_retries >= PCM_BACKPRESSURE_MAX_RETRIES {
                            let msg = "WebOsAudioBackend PCM buffer stalled (backpressure timeout)"
                                .to_string();
                            tv_log::log_line("NATIVE", &format!("Error: {}", msg));
                            return Err(SinkError::OnWrite(msg));
                        }
                        thread::sleep(Duration::from_millis(PCM_BACKPRESSURE_SLEEP_MS));
                    }
                    Ok(written) => {
                        offset += written;
                        zero_write_retries = 0;
                    }
                    Err(err) => {
                        let msg = format!("WebOsAudioBackend feed_processed_pcm failed: {}", err);
                        tv_log::log_line("NATIVE", &format!("Error: {}", msg));
                        return Err(SinkError::OnWrite(msg));
                    }
                }
            }

            Ok(())
        }
    }

    impl Sink for WebOsLibrespotSink {
        fn start(&mut self) -> SinkResult<()> {
            // Never return Err from Sink::start (matches spotifast #623): librespot exits
            // the player process on start() failure. Defer any backend open/play error to write().
            tv_log::log_line("NATIVE", "Sink::start");
            self.pending_start_err = None;
            self.limiter.reset();
            if !self.loaded {
                let backend = self.ensure_backend();
                if let Err(e) = backend.load_stream("pcm://librespot", AudioQuality::High320) {
                    let msg = format!("load_stream failed: {}", e);
                    tv_log::log_line("NATIVE", &format!("Error: {}", msg));
                    self.pending_start_err = Some(msg);
                    return Ok(());
                }
                let _ = backend.set_sample_rate(SAMPLE_RATE_HZ);
                let _ = backend.set_volume(1.0);
                self.loaded = true;
            }
            if let Err(e) = self.ensure_backend().play() {
                let msg = format!("play failed: {}", e);
                tv_log::log_line("NATIVE", &format!("Error: {}", msg));
                self.pending_start_err = Some(msg);
                return Ok(());
            }
            self.started = true;
            Ok(())
        }

        fn stop(&mut self) -> SinkResult<()> {
            // Pause and flush SDL2 audio device so paused/stopped playback costs ~0% idle CPU (#636).
            tv_log::log_line("NATIVE", "Sink::stop");
            self.started = false;
            self.pending_start_err = None;
            self.anti_click_pos = 0;
            self.anti_click_len = 0;
            if let Some(ref mut backend) = self.backend {
                let _ = backend.pause();
                backend.flush_buffers();
            }
            self.limiter.reset();
            Ok(())
        }

        fn write(&mut self, packet: AudioPacket, _converter: &mut Converter) -> SinkResult<()> {
            if let Some(err) = self.pending_start_err.take() {
                return Err(SinkError::OnWrite(err));
            }
            // Handle skip/seek interrupts under `gapless: true` (librespot does not call Sink::stop).
            if self
                .sink_control
                .flush_and_reset
                .swap(false, AtomicOrdering::AcqRel)
            {
                if let Some(ref mut backend) = self.backend {
                    backend.flush_buffers();
                }
                self.limiter.reset();
                if self
                    .sink_control
                    .fade_in_pending
                    .swap(false, AtomicOrdering::AcqRel)
                {
                    self.anti_click_pos = 0;
                    self.anti_click_len = ANTI_CLICK_FADE_FRAMES;
                }
            }
            // Pace and drop stale old-decoder packets while waiting for the new track.
            // Without pacing, librespot spin-decodes the cached old track at 100% CPU and
            // races to EndOfTrack before Connect loads the replacement (spotifast sink.rs:837-845).
            if self
                .sink_control
                .waiting_for_track
                .load(AtomicOrdering::Acquire)
            {
                let frames = match &packet {
                    AudioPacket::Samples(s) => s.len() / 2,
                    AudioPacket::Raw(b) => b.len() / 4,
                };
                if frames > 0 {
                    let target = Duration::from_secs_f64(frames as f64 / SAMPLE_RATE_HZ as f64)
                        .min(Duration::from_millis(GATED_PACE_MAX_MS));
                    let step = Duration::from_millis(GATED_PACE_STEP_MS);
                    let mut slept = Duration::ZERO;
                    while slept < target
                        && self
                            .sink_control
                            .waiting_for_track
                            .load(AtomicOrdering::Acquire)
                    {
                        let chunk = (target - slept).min(step);
                        thread::sleep(chunk);
                        slept += chunk;
                    }
                }
                return Ok(());
            }
            if !self.started {
                if !self.loaded {
                    let backend = self.ensure_backend();
                    backend
                        .load_stream("pcm://librespot", AudioQuality::High320)
                        .map_err(|e| SinkError::OnWrite(format!("load_stream failed: {}", e)))?;
                    let _ = backend.set_sample_rate(SAMPLE_RATE_HZ);
                    let _ = backend.set_volume(1.0);
                    self.loaded = true;
                }
                self.ensure_backend()
                    .play()
                    .map_err(|e| SinkError::OnWrite(format!("play failed: {}", e)))?;
                self.started = true;
            }
            match packet {
                AudioPacket::Samples(mut samples) => {
                    if samples.is_empty() {
                        return Ok(());
                    }
                    let cf_secs = self.crossfade.secs.load(AtomicOrdering::Relaxed);
                    let cur_epoch = self.crossfade.track_epoch.load(AtomicOrdering::Relaxed);
                    if cur_epoch != self.last_epoch {
                        self.last_epoch = cur_epoch;
                        if cf_secs > 0 {
                            let in_secs = (cf_secs as f64 * 0.5).clamp(0.6, 4.0);
                            self.fade_in_frames = (in_secs * SAMPLE_RATE_HZ as f64) as u64;
                            self.fade_in_frame = 0;
                            self.smooth_gain = 0.0;
                        } else {
                            self.fade_in_frames = 0;
                            self.fade_in_frame = 0;
                            self.smooth_gain = 1.0;
                        }
                    }
                    if cf_secs > 0 {
                        let out_target = (self
                            .crossfade
                            .out_gain_permille
                            .load(AtomicOrdering::Relaxed)
                            .min(1000) as f64)
                            * 0.001;
                        // Unity fast-path: skip crossfade DSP entirely during steady-state playback.
                        let fading_in = self.fade_in_frame < self.fade_in_frames;
                        if fading_in
                            || out_target < 0.9995
                            || (self.smooth_gain - 1.0).abs() > 1e-6
                        {
                            // Stereo-linked per-frame ramp (40ms slew) with polynomial curve
                            // t*(2-t) instead of 88,200 libm sin() calls/sec on ARMv7.
                            let slew = 1.0 / (SAMPLE_RATE_HZ as f64 * 0.04);
                            let inv_len = if self.fade_in_frames > 0 {
                                1.0 / (self.fade_in_frames as f64)
                            } else {
                                0.0
                            };
                            let mut gain = self.smooth_gain;
                            for frame in samples.chunks_exact_mut(2) {
                                let in_gain = if self.fade_in_frame < self.fade_in_frames {
                                    let t = (self.fade_in_frame as f64) * inv_len;
                                    self.fade_in_frame += 1;
                                    t * (2.0 - t)
                                } else {
                                    1.0
                                };
                                let target = (in_gain * out_target).clamp(0.0, 1.0);
                                let diff = target - gain;
                                if diff.abs() <= slew {
                                    gain = target;
                                } else if diff > 0.0 {
                                    gain += slew;
                                } else {
                                    gain -= slew;
                                }
                                frame[0] *= gain;
                                frame[1] *= gain;
                            }
                            self.smooth_gain = gain;
                        }
                    }
                    // Short stereo-linked anti-click fade-in (~15 ms, zero-transcendental)
                    // after explicit skip/seek flush to eliminate DC step clicks.
                    if self.anti_click_pos < self.anti_click_len {
                        let inv_len = 1.0 / (self.anti_click_len as f64);
                        let mut pos = self.anti_click_pos;
                        let len = self.anti_click_len;
                        for frame in samples.chunks_exact_mut(2) {
                            if pos >= len {
                                break;
                            }
                            let gain = (pos as f64) * inv_len;
                            frame[0] *= gain;
                            frame[1] *= gain;
                            pos += 1;
                        }
                        self.anti_click_pos = pos;
                    }
                    self.limiter.process_f64(&mut samples, 1.0);
                    self.pcm_scratch.clear();
                    self.converter
                        .f64_to_s16le_into(&samples, &mut self.pcm_scratch);
                    let mut buf = std::mem::take(&mut self.pcm_scratch);
                    let res = self.feed_all_pcm(&buf);
                    buf.clear();
                    self.pcm_scratch = buf;
                    res
                }
                AudioPacket::Raw(bytes) => {
                    if bytes.is_empty() {
                        return Ok(());
                    }
                    self.feed_all_pcm(&bytes)
                }
            }
        }
    }

    #[derive(Clone)]
    enum AuthMethod {
        Cached(Credentials),
        AccessToken(String),
        Blob { username: String, blob: Vec<u8> },
    }

    enum SessionExit {
        Shutdown,
        ReconnectImmediate(AuthMethod),
        ReconnectBackoff,
        WaitForAuth,
    }

    /// Handle to the background native `librespot` playback runtime.
    pub struct NativePlayerHandle {
        cmd_tx: tokio_mpsc::UnboundedSender<NativeCmd>,
        ev_rx: std_mpsc::Receiver<NativeEvent>,
    }

    impl NativePlayerHandle {
        /// Starts the background single-thread Tokio runtime and connects to Spotify Connect
        /// using the user's OAuth access token.
        #[allow(dead_code)]
        pub fn start(access_token: String, device_name: String, device_id: String) -> Self {
            Self::start_with_config_dir(access_token, device_name, device_id, None)
        }

        /// Starts the background single-thread Tokio runtime with an optional `config_dir`
        /// for loading/saving `librespot_auth.json` cached blob credentials.
        pub fn start_with_config_dir(
            access_token: String,
            device_name: String,
            device_id: String,
            config_dir: Option<PathBuf>,
        ) -> Self {
            let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel();
            let (ev_tx, ev_rx) = std_mpsc::channel();

            tv_log::log_line(
                "NATIVE",
                &format!("Starting native librespot thread (device={})", device_name),
            );
            let _ = thread::Builder::new()
                .name("spotirust-librespot".to_string())
                // Demand-paged on Linux 3.10 ARMv7 (0 extra RSS) while avoiding
                // SIGSEGV during glibc getaddrinfo / dlopen(libnss_dns) / rustls.
                .stack_size(2 * 1024 * 1024)
                .spawn(move || {
                    let ev_tx_err = ev_tx.clone();
                    let guard = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                        #[allow(deprecated)]
                        let _ = rustls::crypto::ring::default_provider().install_default();
                        tv_log::log_line("NATIVE", "rustls ring CryptoProvider installed");

                        let rt = match tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .max_blocking_threads(4)
                            .thread_stack_size(512 * 1024)
                            .thread_name("spotirust-blk")
                            .build()
                        {
                            Ok(rt) => {
                                tv_log::log_line(
                                    "NATIVE",
                                    "Tokio current-thread runtime started (max_blocking=4)",
                                );
                                rt
                            }
                            Err(err) => {
                                let msg = format!("Failed to start Tokio runtime: {}", err);
                                tv_log::log_line("NATIVE", &format!("Error: {}", msg));
                                send_native_event(&ev_tx, NativeEvent::Disconnected(msg.clone()));
                                send_native_event(&ev_tx, NativeEvent::Error(msg));
                                return;
                            }
                        };

                        rt.block_on(worker_loop(
                            access_token,
                            device_name,
                            device_id,
                            config_dir,
                            cmd_rx,
                            ev_tx,
                        ));
                    }));
                    if let Err(payload) = guard {
                        let detail = if let Some(s) = payload.downcast_ref::<&str>() {
                            (*s).to_string()
                        } else if let Some(s) = payload.downcast_ref::<String>() {
                            s.clone()
                        } else {
                            "non-string panic payload".to_string()
                        };
                        tv_log::record_crash("spotirust-librespot", &detail);
                        let msg = format!("Native player recovered from panic: {}", detail);
                        tv_log::log_line("NATIVE", &format!("Disconnected: {}", msg));
                        send_native_event(&ev_tx_err, NativeEvent::Disconnected(msg.clone()));
                        send_native_event(&ev_tx_err, NativeEvent::Error(msg));
                    }
                });

            Self { cmd_tx, ev_rx }
        }

        /// Returns `true` when compiled with `--features native-playback`.
        #[inline]
        pub fn is_supported() -> bool {
            true
        }

        /// Enqueues a non-blocking command for the native player worker.
        pub fn send(&self, cmd: NativeCmd) {
            let _ = self.cmd_tx.send(cmd);
        }

        /// Polls the next pending native playback event without blocking the UI thread.
        pub fn try_recv(&self) -> Option<NativeEvent> {
            self.ev_rx.try_recv().ok()
        }
    }

    impl Drop for NativePlayerHandle {
        fn drop(&mut self) {
            let _ = self.cmd_tx.send(NativeCmd::Shutdown);
        }
    }

    async fn worker_loop(
        access_token: String,
        device_name: String,
        device_id: String,
        config_dir: Option<PathBuf>,
        mut cmd_rx: tokio_mpsc::UnboundedReceiver<NativeCmd>,
        ev_tx: std_mpsc::Sender<NativeEvent>,
    ) {
        let cache = config_dir
            .as_deref()
            .and_then(|dir| Cache::new(Some(dir), Some(dir), None, None).ok());

        let mut cached_blob: Option<CachedLibrespotBlob> =
            config_dir.as_deref().and_then(load_cached_blob);
        if let Some(ref b) = cached_blob {
            tv_log::log_line(
                "NATIVE",
                &format!("Loaded cached librespot blob for user '{}'", b.username),
            );
        }

        let mut auth: Option<AuthMethod> = if let Some(creds) =
            cache.as_ref().and_then(|c| c.credentials())
        {
            tv_log::log_line(
                "NATIVE",
                "Loaded permanent reusable librespot credentials.json from Cache",
            );
            Some(AuthMethod::Cached(creds))
        } else if let Some(ref b) = cached_blob {
            Some(AuthMethod::Blob {
                username: b.username.clone(),
                blob: b.blob.clone(),
            })
        } else if !access_token.trim().is_empty() {
            Some(AuthMethod::AccessToken(access_token))
        } else {
            None
        };

        let mut waiting_notified = false;
        let mut backoff_secs = INITIAL_BACKOFF_SECS;

        loop {
            let active_auth = match auth.clone() {
                Some(a) => {
                    waiting_notified = false;
                    a
                }
                None => {
                    if !waiting_notified {
                        waiting_notified = true;
                        tv_log::log_line(
                            "NATIVE",
                            "No cached librespot credentials; waiting for Playback activation via local web server",
                        );
                        send_native_event(&ev_tx, NativeEvent::Disconnected(
                            "Откройте http://<TV>:8989/ для активации звука на ТВ".to_string(),
                        ));
                    }
                    // Wait cleanly for Playback token, blob credentials, or shutdown without spinning.
                    match cmd_rx.recv().await {
                        Some(NativeCmd::AuthenticatePlaybackToken(tok)) => {
                            if !tok.trim().is_empty() {
                                auth = Some(AuthMethod::AccessToken(tok));
                                backoff_secs = INITIAL_BACKOFF_SECS;
                            }
                            continue;
                        }
                        Some(NativeCmd::AuthenticateBlob { username, blob }) => {
                            if let Some(ref dir) = config_dir {
                                if let Err(e) = save_cached_blob(dir, &username, &blob) {
                                    tv_log::log_line(
                                        "NATIVE",
                                        &format!("Error saving librespot_auth.json: {}", e),
                                    );
                                }
                            }
                            cached_blob = Some(CachedLibrespotBlob {
                                username: username.clone(),
                                blob: blob.clone(),
                            });
                            auth = Some(AuthMethod::Blob { username, blob });
                            backoff_secs = INITIAL_BACKOFF_SECS;
                            continue;
                        }
                        Some(NativeCmd::Shutdown) | None => return,
                        Some(_) => continue,
                    }
                }
            };

            let exit = run_session(
                &active_auth,
                cache.clone(),
                cached_blob.as_ref(),
                &device_name,
                &device_id,
                config_dir.as_deref(),
                &mut cmd_rx,
                &ev_tx,
            )
            .await;

            match exit {
                SessionExit::Shutdown => return,
                SessionExit::WaitForAuth => {
                    auth = None;
                    waiting_notified = true;
                    backoff_secs = INITIAL_BACKOFF_SECS;
                }
                SessionExit::ReconnectImmediate(new_auth) => {
                    if let AuthMethod::Blob {
                        ref username,
                        ref blob,
                    } = new_auth
                    {
                        cached_blob = Some(CachedLibrespotBlob {
                            username: username.clone(),
                            blob: blob.clone(),
                        });
                    }
                    auth = Some(new_auth);
                    backoff_secs = INITIAL_BACKOFF_SECS;
                }
                SessionExit::ReconnectBackoff => {
                    // Upgrade to permanent cached credentials.json if librespot saved them.
                    if let Some(creds) = cache.as_ref().and_then(|c| c.credentials()) {
                        auth = Some(AuthMethod::Cached(creds));
                    }

                    let sleep = tokio::time::sleep(Duration::from_secs(backoff_secs));
                    tokio::pin!(sleep);
                    backoff_secs = (backoff_secs.saturating_mul(2)).min(MAX_BACKOFF_SECS);

                    let mut woke_with_new_auth = false;
                    loop {
                        tokio::select! {
                            _ = &mut sleep => break,
                            cmd = cmd_rx.recv() => {
                                match cmd {
                                    Some(NativeCmd::Shutdown) | None => return,
                                    Some(NativeCmd::AuthenticatePlaybackToken(new_token)) => {
                                        if !new_token.trim().is_empty() {
                                            auth = Some(AuthMethod::AccessToken(new_token));
                                            backoff_secs = INITIAL_BACKOFF_SECS;
                                            woke_with_new_auth = true;
                                            break;
                                        }
                                    }
                                    Some(NativeCmd::AuthenticateBlob { username, blob }) => {
                                        if let Some(ref dir) = config_dir {
                                            let _ = save_cached_blob(dir, &username, &blob);
                                        }
                                        cached_blob = Some(CachedLibrespotBlob {
                                            username: username.clone(),
                                            blob: blob.clone(),
                                        });
                                        auth = Some(AuthMethod::Blob { username, blob });
                                        backoff_secs = INITIAL_BACKOFF_SECS;
                                        woke_with_new_auth = true;
                                        break;
                                    }
                                    Some(_) => {}
                                }
                            }
                        }
                    }
                    if woke_with_new_auth {
                        continue;
                    }
                }
            }
        }
    }

    pub(crate) fn build_player_config() -> PlayerConfig {
        PlayerConfig {
            bitrate: Bitrate::Bitrate320,
            gapless: true,
            normalisation: true,
            normalisation_type: NormalisationType::Auto,
            // Avoid double dynamic limiting: WebOsLibrespotSink runs our fast SoftKneeLimiter.
            normalisation_method: NormalisationMethod::Basic,
            // WebOsLibrespotSink runs our zero-alloc TPDF PcmConverter directly,
            // so disabling librespot's unused ditherer avoids redundant setup.
            ditherer: None,
            position_update_interval: Some(Duration::from_millis(POSITION_UPDATE_MS)),
            ..PlayerConfig::default()
        }
    }

    async fn run_session(
        auth: &AuthMethod,
        cache: Option<Cache>,
        fallback_blob: Option<&CachedLibrespotBlob>,
        device_name: &str,
        device_id: &str,
        config_dir: Option<&std::path::Path>,
        cmd_rx: &mut tokio_mpsc::UnboundedReceiver<NativeCmd>,
        ev_tx: &std_mpsc::Sender<NativeEvent>,
    ) -> SessionExit {
        let crossfade = CrossfadeShared::new();
        let sink_control = Arc::new(SinkControl::new());
        let mut session_config = SessionConfig::default();
        if !device_id.is_empty() {
            session_config.device_id = device_id.to_string();
        }
        let resolved_device_id = session_config.device_id.clone();

        tv_log::log_line(
            "NATIVE",
            &format!(
                "Connecting to Spotify Connect (device='{}', id={})",
                device_name, resolved_device_id
            ),
        );
        send_native_event(ev_tx, NativeEvent::Connecting);

        let session = Session::new(session_config, cache.clone());

        let mixer_builder = match mixer::find(Some("softvol")).or_else(|| mixer::find(None)) {
            Some(builder) => builder,
            None => {
                let msg = "No librespot software mixer available".to_string();
                tv_log::log_line("NATIVE", &format!("Disconnected: {}", msg));
                send_native_event(ev_tx, NativeEvent::Disconnected(msg.clone()));
                send_native_event(ev_tx, NativeEvent::Error(msg));
                return SessionExit::ReconnectBackoff;
            }
        };

        let mixer_config = MixerConfig {
            volume_ctrl: VolumeCtrl::Cubic(VolumeCtrl::DEFAULT_DB_RANGE),
            ..MixerConfig::default()
        };

        let mixer = match mixer_builder(mixer_config) {
            Ok(m) => m,
            Err(err) => {
                let msg = format!("Failed to initialize librespot mixer: {}", err);
                tv_log::log_line("NATIVE", &format!("Disconnected: {}", msg));
                send_native_event(ev_tx, NativeEvent::Disconnected(msg.clone()));
                send_native_event(ev_tx, NativeEvent::Error(msg));
                return SessionExit::ReconnectBackoff;
            }
        };

        let player = Player::new(
            build_player_config(),
            session.clone(),
            mixer.get_soft_volume(),
            {
                let cf = crossfade.clone();
                let sc = Arc::clone(&sink_control);
                move || {
                    Box::new(WebOsLibrespotSink::new_with_controls(
                        WEBOS_APP_ID,
                        cf.clone(),
                        Arc::clone(&sc),
                    ))
                }
            },
        );

        let connect_config = ConnectConfig {
            name: device_name.to_string(),
            device_type: DeviceType::Tv,
            initial_volume: volume_u8_to_u16(DEFAULT_INITIAL_VOLUME_PCT),
            ..ConnectConfig::default()
        };

        let credentials = match auth {
            AuthMethod::Cached(creds) => creds.clone(),
            AuthMethod::AccessToken(token) => Credentials::with_access_token(token.as_str()),
            AuthMethod::Blob { username, blob } => {
                match Credentials::with_blob(username.as_str(), blob, &resolved_device_id) {
                    Ok(creds) => creds,
                    Err(err) => {
                        let msg = format!("Invalid librespot blob credentials: {}", err);
                        tv_log::log_line("NATIVE", &format!("Disconnected: {}", msg));
                        send_native_event(ev_tx, NativeEvent::Disconnected(msg.clone()));
                        send_native_event(ev_tx, NativeEvent::Error(msg));
                        return SessionExit::ReconnectBackoff;
                    }
                }
            }
        };

        let (spirc, spirc_task) = match Spirc::new(
            connect_config.clone(),
            session.clone(),
            credentials,
            player.clone(),
            mixer.clone(),
        )
        .await
        {
            Ok(pair) => {
                tv_log::log_line(
                    "NATIVE",
                    &format!(
                        "Connected: Spirc active as '{}' (id={})",
                        device_name, resolved_device_id
                    ),
                );
                pair
            }
            Err(err) => {
                // If access-token auth failed and we have a cached blob, try the blob once.
                if matches!(auth, AuthMethod::AccessToken(_)) {
                    if let Some(blob_creds) = fallback_blob {
                        tv_log::log_line(
                            "NATIVE",
                            &format!(
                                "Access-token Spirc auth failed ({}); retrying cached blob for '{}'",
                                err, blob_creds.username
                            ),
                        );
                        if let Ok(creds) = Credentials::with_blob(
                            blob_creds.username.as_str(),
                            &blob_creds.blob,
                            &resolved_device_id,
                        ) {
                            // Drop the failed primary player/session before spawning the retry
                            // player so two librespot player threads never coexist on webOS RAM.
                            drop(player);
                            drop(session);
                            let retry_session = Session::new(
                                SessionConfig {
                                    device_id: resolved_device_id.clone(),
                                    ..SessionConfig::default()
                                },
                                cache.clone(),
                            );
                            let retry_player = Player::new(
                                build_player_config(),
                                retry_session.clone(),
                                mixer.get_soft_volume(),
                                {
                                    let cf = crossfade.clone();
                                    let sc = Arc::clone(&sink_control);
                                    move || {
                                        Box::new(WebOsLibrespotSink::new_with_controls(
                                            WEBOS_APP_ID,
                                            cf.clone(),
                                            Arc::clone(&sc),
                                        ))
                                    }
                                },
                            );
                            if let Ok(pair) = Spirc::new(
                                connect_config,
                                retry_session.clone(),
                                creds,
                                retry_player.clone(),
                                mixer.clone(),
                            )
                            .await
                            {
                                tv_log::log_line(
                                    "NATIVE",
                                    &format!(
                                        "Connected via cached blob as '{}' (id={})",
                                        device_name, resolved_device_id
                                    ),
                                );
                                return run_connected_loop(
                                    retry_session,
                                    pair.0,
                                    pair.1,
                                    retry_player,
                                    mixer,
                                    resolved_device_id,
                                    device_name,
                                    config_dir,
                                    cmd_rx,
                                    ev_tx,
                                    crossfade.clone(),
                                    Arc::clone(&sink_control),
                                )
                                .await;
                            }
                        }
                    }
                }

                let err_str = err.to_string();
                let msg = format!("Spotify Connect authentication failed: {}", err_str);
                tv_log::log_line("NATIVE", &format!("Disconnected: {}", msg));
                send_native_event(ev_tx, NativeEvent::Disconnected(msg.clone()));
                send_native_event(ev_tx, NativeEvent::Error(msg));
                if err_str.contains("INVALID_CREDENTIALS")
                    || err_str.contains("BadCredentials")
                    || err_str.contains("invalid_credentials")
                {
                    tv_log::log_line(
                        "NATIVE",
                        "Clearing invalid credentials and waiting for Playback activation via local web server",
                    );
                    return SessionExit::WaitForAuth;
                }
                return SessionExit::ReconnectBackoff;
            }
        };

        run_connected_loop(
            session,
            spirc,
            spirc_task,
            player,
            mixer,
            resolved_device_id,
            device_name,
            config_dir,
            cmd_rx,
            ev_tx,
            crossfade,
            sink_control,
        )
        .await
    }

    struct PlaybackOptionsState {
        shuffle: bool,
        repeat: RepeatMode,
    }

    impl PlaybackOptionsState {
        fn to_context_options(&self) -> Option<LoadContextOptions> {
            let (repeat, repeat_track) = match self.repeat {
                RepeatMode::Off => (false, false),
                RepeatMode::Context => (true, false),
                RepeatMode::Track => (false, true),
            };
            if !self.shuffle && !repeat && !repeat_track {
                return None;
            }
            Some(LoadContextOptions::Options(LoadOptions {
                shuffle: self.shuffle,
                repeat,
                repeat_track,
            }))
        }
    }

    async fn run_connected_loop<F: std::future::Future<Output = ()>>(
        session: Session,
        spirc: Spirc,
        spirc_task: F,
        player: std::sync::Arc<Player>,
        mixer: Arc<dyn Mixer>,
        resolved_device_id: String,
        device_name: &str,
        config_dir: Option<&std::path::Path>,
        cmd_rx: &mut tokio_mpsc::UnboundedReceiver<NativeCmd>,
        ev_tx: &std_mpsc::Sender<NativeEvent>,
        crossfade: CrossfadeShared,
        sink_control: Arc<SinkControl>,
    ) -> SessionExit {
        send_native_event(ev_tx, NativeEvent::Connected {
            device_id: resolved_device_id,
            device_name: device_name.to_string(),
        });

        let mut player_events = player.get_player_event_channel();
        let mut current_track_duration_ms: u32 = 0;
        let mut is_playing = false;
        let mut current_play_request_id: Option<u64> = None;
        let mut playback_opts = PlaybackOptionsState {
            shuffle: false,
            repeat: RepeatMode::Off,
        };
        tokio::pin!(spirc_task);

        loop {
            tokio::select! {
                _ = &mut spirc_task => {
                    let msg = "Spotify Connect session closed; reconnecting".to_string();
                    tv_log::log_line("NATIVE", &format!("Disconnected: {}", msg));
                    send_native_event(ev_tx, NativeEvent::Stopped);
                    send_native_event(ev_tx, NativeEvent::Disconnected(msg.clone()));
                    send_native_event(ev_tx, NativeEvent::Error(msg));
                    return SessionExit::ReconnectBackoff;
                }
                maybe_ev = player_events.recv() => {
                    match maybe_ev {
                        Some(ev) => forward_player_event(
                            ev,
                            &mut is_playing,
                            &mut current_track_duration_ms,
                            &mut current_play_request_id,
                            &crossfade,
                            sink_control.as_ref(),
                            ev_tx,
                        ),
                        None => {
                            let msg = "Player event channel closed; reconnecting".to_string();
                            tv_log::log_line("NATIVE", &format!("Disconnected: {}", msg));
                            send_native_event(ev_tx, NativeEvent::Stopped);
                            send_native_event(ev_tx, NativeEvent::Disconnected(msg));
                            return SessionExit::ReconnectBackoff;
                        }
                    }
                }
                maybe_cmd = cmd_rx.recv() => {
                    match maybe_cmd {
                        Some(NativeCmd::Shutdown) | None => {
                            tv_log::log_line("NATIVE", "Disconnected: shutdown requested");
                            let _ = spirc.shutdown();
                            send_native_event(ev_tx, NativeEvent::Stopped);
                            send_native_event(ev_tx, NativeEvent::Disconnected("Shutdown".to_string()));
                            return SessionExit::Shutdown;
                        }
                        Some(NativeCmd::AuthenticatePlaybackToken(new_token)) => {
                            tv_log::log_line(
                                "NATIVE",
                                "Updating playback token; reconnecting Spirc",
                            );
                            let _ = spirc.shutdown();
                            send_native_event(ev_tx, NativeEvent::Disconnected(
                                "Refreshing playback token".to_string(),
                            ));
                            return SessionExit::ReconnectImmediate(AuthMethod::AccessToken(new_token));
                        }
                        Some(NativeCmd::AuthenticateBlob { username, blob }) => {
                            tv_log::log_line(
                                "NATIVE",
                                &format!("Authenticating with blob for '{}'; reconnecting Spirc", username),
                            );
                            if let Some(dir) = config_dir {
                                if let Err(e) = save_cached_blob(dir, &username, &blob) {
                                    tv_log::log_line(
                                        "NATIVE",
                                        &format!("Error saving librespot_auth.json: {}", e),
                                    );
                                }
                            }
                            let _ = spirc.shutdown();
                            send_native_event(ev_tx, NativeEvent::Disconnected(
                                "Switching to blob credentials".to_string(),
                            ));
                            return SessionExit::ReconnectImmediate(AuthMethod::Blob {
                                username,
                                blob,
                            });
                        }
                        Some(NativeCmd::SetCrossfade(secs)) => {
                            let clamped = secs.min(12);
                            crossfade.secs.store(clamped, AtomicOrdering::Relaxed);
                            if clamped == 0 {
                                crossfade.out_gain_permille.store(1000, AtomicOrdering::Relaxed);
                            }
                            tv_log::log_line("NATIVE", &format!("Cmd::SetCrossfade({}s)", clamped));
                        }
                        Some(NativeCmd::SessionFetchArtistPage(artist_id)) => {
                            let sess = session.clone();
                            let tx = ev_tx.clone();
                            tokio::spawn(async move {
                                match crate::session_reads::fetch_artist_page(&sess, &artist_id).await {
                                    Ok(page) => {
                                        tv_log::log_line(
                                            "SESSION",
                                            &format!(
                                                "ArtistPageLoaded (0 Web API calls) id={} name={} tracks={} albums={} singles={} related={}",
                                                page.artist.id,
                                                page.artist.name,
                                                page.top_tracks.len(),
                                                page.albums.len(),
                                                page.singles.len(),
                                                page.related_artists.len()
                                            ),
                                        );
                                        send_native_event(&tx, NativeEvent::SessionArtistPageLoaded(Box::new(page)));
                                    }
                                    Err(err) => {
                                        tv_log::log_line(
                                            "SESSION",
                                            &format!("ArtistPage fallback id={} ({})", artist_id, err),
                                        );
                                        send_native_event(&tx, NativeEvent::SessionArtistPageFallback(artist_id));
                                    }
                                }
                            });
                        }
                        Some(NativeCmd::SessionFetchCollection { uri, req_gen }) => {
                            let sess = session.clone();
                            let tx = ev_tx.clone();
                            tokio::spawn(async move {
                                let res = if uri == "spotify:collection:tracks" {
                                    crate::session_reads::fetch_liked_tracks(&sess).await
                                } else if let Some(aid) = uri.strip_prefix("spotify:album:") {
                                    crate::session_reads::fetch_album_tracks(&sess, aid).await
                                } else if let Some(pid) = uri.strip_prefix("spotify:playlist:") {
                                    crate::session_reads::fetch_playlist_tracks(&sess, pid).await
                                } else {
                                    Err("unsupported session collection uri".into())
                                };
                                match res {
                                    Ok((tracks, total)) => {
                                        tv_log::log_line(
                                            "SESSION",
                                            &format!(
                                                "CollectionLoaded (0 Web API calls) uri={} tracks={}/{}",
                                                uri,
                                                tracks.len(),
                                                total
                                            ),
                                        );
                                        send_native_event(
                                            &tx,
                                            NativeEvent::SessionCollectionLoaded {
                                                uri,
                                                req_gen,
                                                tracks,
                                                total,
                                            },
                                        );
                                    }
                                    Err(err) => {
                                        tv_log::log_line(
                                            "SESSION",
                                            &format!("Collection fallback uri={} ({})", uri, err),
                                        );
                                        send_native_event(
                                            &tx,
                                            NativeEvent::SessionCollectionFallback { uri, req_gen },
                                        );
                                    }
                                }
                            });
                        }
                        Some(NativeCmd::SessionFetchRadio(seed_uri)) => {
                            let sess = session.clone();
                            let tx = ev_tx.clone();
                            tokio::spawn(async move {
                                match crate::session_reads::fetch_radio(&sess, &seed_uri).await {
                                    Ok(radio) => {
                                        tv_log::log_line(
                                            "SESSION",
                                            &format!(
                                                "RadioLoaded (0 Web API calls) seed={} tracks={}",
                                                seed_uri,
                                                radio.tracks.len()
                                            ),
                                        );
                                        send_native_event(&tx, NativeEvent::SessionRadioLoaded(Box::new(radio)));
                                    }
                                    Err(err) => {
                                        tv_log::log_line(
                                            "SESSION",
                                            &format!("Radio fallback seed={} ({})", seed_uri, err),
                                        );
                                        send_native_event(&tx, NativeEvent::SessionRadioFallback(seed_uri));
                                    }
                                }
                            });
                        }
                        Some(cmd) => {
                            dispatch_spirc_command(
                                &spirc,
                                mixer.as_ref(),
                                &mut playback_opts,
                                sink_control.as_ref(),
                                is_playing,
                                cmd,
                                ev_tx,
                            );
                        }
                    }
                }
            }
        }
    }

    fn dispatch_spirc_command(
        spirc: &Spirc,
        mixer: &dyn Mixer,
        playback_opts: &mut PlaybackOptionsState,
        sink_control: &SinkControl,
        is_playing: bool,
        cmd: NativeCmd,
        ev_tx: &std_mpsc::Sender<NativeEvent>,
    ) {
        let mut interrupted = false;
        let res = match cmd {
            NativeCmd::Activate => {
                tv_log::log_line("NATIVE", "Cmd::Activate (acquiring Spotify Connect control)");
                spirc.activate()
            }
            NativeCmd::PlayUri(uri) => {
                let single = is_single_item_uri(&uri);
                tv_log::log_line(
                    "NATIVE",
                    &format!("PlayUri uri={} single_item={} (activating Spirc first)", uri, single),
                );
                if is_playing {
                    sink_control.interrupt();
                    interrupted = true;
                }
                let opts = LoadRequestOptions {
                    start_playing: true,
                    context_options: playback_opts.to_context_options(),
                    ..LoadRequestOptions::default()
                };
                let request = if single {
                    LoadRequest::from_tracks(vec![uri], opts)
                } else {
                    LoadRequest::from_context_uri(uri, opts)
                };
                // Spirc::load is silently ignored if this device is not yet active.
                if let Err(e) = spirc.activate() {
                    tv_log::log_line("NATIVE", &format!("spirc.activate warning: {}", e));
                }
                spirc.load(request)
            }
            NativeCmd::PlayTrackList(uris) => {
                let valid_uris: Vec<String> = uris
                    .into_iter()
                    .filter(|u| is_single_item_uri(u) && SpotifyUri::from_uri(u).is_ok())
                    .collect();
                if valid_uris.is_empty() {
                    let msg = "PlayTrackList called with no valid Spotify track URIs".to_string();
                    tv_log::log_line("NATIVE", &format!("Error: {}", msg));
                    send_native_event(ev_tx, NativeEvent::Error(msg));
                    return;
                }
                tv_log::log_line(
                    "NATIVE",
                    &format!("PlayTrackList count={} (activating Spirc first)", valid_uris.len()),
                );
                if is_playing {
                    sink_control.interrupt();
                    interrupted = true;
                }
                let opts = LoadRequestOptions {
                    start_playing: true,
                    context_options: playback_opts.to_context_options(),
                    ..LoadRequestOptions::default()
                };
                if let Err(e) = spirc.activate() {
                    tv_log::log_line("NATIVE", &format!("spirc.activate warning: {}", e));
                }
                spirc.load(LoadRequest::from_tracks(valid_uris, opts))
            }
            NativeCmd::QueueUri(uri) => {
                // Note: librespot-connect 0.8.0 does not expose `Spirc::add_to_queue` publicly.
                // NEVER interrupt or replace the currently playing track; SmartQueue manages
                // manual FIFO queuing in app.rs and syncs the updated track list on skip/EndOfTrack.
                tv_log::log_line(
                    "NATIVE",
                    &format!("QueueUri deferred to SmartQueue (no-interrupt): {}", uri),
                );
                Ok(())
            }
            NativeCmd::Pause => {
                tv_log::log_line("NATIVE", "Cmd::Pause");
                spirc.pause()
            }
            NativeCmd::Resume => {
                tv_log::log_line("NATIVE", "Cmd::Resume");
                spirc.play()
            }
            NativeCmd::Next => {
                tv_log::log_line("NATIVE", "Cmd::Next");
                if is_playing {
                    sink_control.interrupt();
                    interrupted = true;
                }
                spirc.next()
            }
            NativeCmd::Prev => {
                tv_log::log_line("NATIVE", "Cmd::Prev");
                if is_playing {
                    sink_control.interrupt();
                    interrupted = true;
                }
                spirc.prev()
            }
            NativeCmd::SeekMs(position_ms) => {
                tv_log::log_line("NATIVE", &format!("Cmd::SeekMs({})", position_ms));
                sink_control.request_seek_flush();
                spirc.set_position_ms(position_ms)
            }
            NativeCmd::SetVolume(vol_pct) => {
                tv_log::log_line("NATIVE", &format!("Cmd::SetVolume({}%)", vol_pct));
                let vol_u16 = volume_u8_to_u16(vol_pct);
                // Apply to SoftMixer immediately so local volume responds without waiting
                // for a Spotify Connect server round-trip (matches spotifast/src/player.rs).
                mixer.set_volume(vol_u16);
                spirc.set_volume(vol_u16)
            }
            NativeCmd::SetShuffle(enabled) => {
                playback_opts.shuffle = enabled;
                spirc.shuffle(enabled)
            }
            NativeCmd::SetRepeat(mode) => {
                playback_opts.repeat = mode;
                match mode {
                    RepeatMode::Off => {
                        let _ = spirc.repeat_track(false);
                        spirc.repeat(false)
                    }
                    RepeatMode::Context => {
                        let _ = spirc.repeat_track(false);
                        spirc.repeat(true)
                    }
                    RepeatMode::Track => {
                        let _ = spirc.repeat(false);
                        spirc.repeat_track(true)
                    }
                }
            }
            NativeCmd::SetCrossfade(_)
            | NativeCmd::AuthenticatePlaybackToken(_)
            | NativeCmd::AuthenticateBlob { .. }
            | NativeCmd::SessionFetchArtistPage(_)
            | NativeCmd::SessionFetchCollection { .. }
            | NativeCmd::SessionFetchRadio(_)
            | NativeCmd::Shutdown => Ok(()),
        };

        if let Err(err) = res {
            if interrupted {
                sink_control.on_stopped();
            }
            let msg = format!("Spotify Connect command failed: {}", err);
            tv_log::log_line("NATIVE", &format!("Error: {}", msg));
            send_native_event(ev_tx, NativeEvent::Error(msg));
        }
    }

    fn update_crossfade_out_gain(
        crossfade: &CrossfadeShared,
        duration_ms: u32,
        position_ms: u32,
    ) {
        let cf_secs = crossfade.secs.load(AtomicOrdering::Relaxed) as u32;
        if cf_secs > 0 && duration_ms > cf_secs * 1000 {
            let rem = duration_ms.saturating_sub(position_ms);
            let fade_ms = cf_secs * 1000;
            if rem < fade_ms {
                let frac = (rem as f32 / fade_ms as f32).clamp(0.0, 1.0);
                crossfade
                    .out_gain_permille
                    .store((frac * 1000.0) as u32, AtomicOrdering::Relaxed);
                return;
            }
        }
        crossfade
            .out_gain_permille
            .store(1000, AtomicOrdering::Relaxed);
    }

    pub(crate) fn forward_player_event(
        ev: PlayerEvent,
        is_playing: &mut bool,
        current_track_duration_ms: &mut u32,
        current_play_request_id: &mut Option<u64>,
        crossfade: &CrossfadeShared,
        sink_control: &SinkControl,
        ev_tx: &std_mpsc::Sender<NativeEvent>,
    ) {
        // Track the active play request ID and drop stale events from superseded loads
        // (matches spotifast/src/player.rs:1287-1299).
        if let PlayerEvent::PlayRequestIdChanged { play_request_id } = ev {
            *current_play_request_id = Some(play_request_id);
            return;
        }
        if let (Some(active_id), Some(ev_id)) = (*current_play_request_id, ev.get_play_request_id())
        {
            if ev_id != active_id {
                return;
            }
        }

        match ev {
            PlayerEvent::TrackChanged { audio_item } => {
                sink_control.on_track_changed();
                crossfade.out_gain_permille.store(1000, AtomicOrdering::Relaxed);
                crossfade.track_epoch.fetch_add(1, AtomicOrdering::Relaxed);
                *current_track_duration_ms = audio_item.duration_ms;
                let (artist, album) = match &audio_item.unique_fields {
                    UniqueFields::Track { artists, album, .. } => (
                        artists
                            .0
                            .iter()
                            .map(|a| a.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                        album.clone(),
                    ),
                    UniqueFields::Episode { show_name, .. } => {
                        (show_name.clone(), show_name.clone())
                    }
                    UniqueFields::Local { artists, album, .. } => (
                        artists.clone().unwrap_or_default(),
                        album.clone().unwrap_or_default(),
                    ),
                };

                let cover_url = audio_item
                    .covers
                    .first()
                    .map(|c| c.url.clone())
                    .unwrap_or_default();

                tv_log::log_line(
                    "NATIVE",
                    &format!(
                        "TrackChanged: '{}' by '{}' (uri={}, duration_ms={})",
                        audio_item.name, artist, audio_item.uri, audio_item.duration_ms
                    ),
                );

                send_native_event(ev_tx, NativeEvent::TrackChanged {
                    track_id: audio_item.track_id.to_id().unwrap_or_default(),
                    uri: audio_item.uri.clone(),
                    name: audio_item.name.clone(),
                    artist,
                    album,
                    cover_url,
                    duration_ms: audio_item.duration_ms,
                });
            }
            PlayerEvent::Loading { track_id, .. } => {
                let uri_str = track_id
                    .to_uri()
                    .unwrap_or_else(|_| format!("{:?}", track_id));
                tv_log::log_line("NATIVE", &format!("PlayerEvent::Loading {}", uri_str));
            }
            PlayerEvent::Playing { position_ms, .. } => {
                // Do NOT ungate waiting_for_track here (matches spotifast/src/sink.rs:140-157):
                // stale Playing events from the outgoing track would release the gate early.
                update_crossfade_out_gain(crossfade, *current_track_duration_ms, position_ms);
                if !*is_playing {
                    tv_log::log_line(
                        "NATIVE",
                        &format!("PlayerEvent::Playing position_ms={}", position_ms),
                    );
                }
                *is_playing = true;
                send_native_event(ev_tx, NativeEvent::Playing { position_ms });
            }
            PlayerEvent::Paused { position_ms, .. } => {
                *is_playing = false;
                crossfade
                    .out_gain_permille
                    .store(1000, AtomicOrdering::Relaxed);
                send_native_event(ev_tx, NativeEvent::Paused { position_ms });
            }
            PlayerEvent::Stopped { .. } => {
                *is_playing = false;
                sink_control.on_stopped();
                crossfade
                    .out_gain_permille
                    .store(1000, AtomicOrdering::Relaxed);
                send_native_event(ev_tx, NativeEvent::Stopped);
            }
            PlayerEvent::Seeked { position_ms, .. } => {
                // Flush stale pre-seek PCM, reset limiter, arm anti-click fade-in, and
                // release waiting_for_track (handles Prev rewinding current track to 0).
                sink_control.on_seeked();
                if *is_playing {
                    update_crossfade_out_gain(crossfade, *current_track_duration_ms, position_ms);
                    send_native_event(ev_tx, NativeEvent::Playing { position_ms });
                } else {
                    send_native_event(ev_tx, NativeEvent::Paused { position_ms });
                }
            }
            PlayerEvent::PositionChanged { position_ms, .. }
            | PlayerEvent::PositionCorrection { position_ms, .. } => {
                if *is_playing {
                    update_crossfade_out_gain(crossfade, *current_track_duration_ms, position_ms);
                    send_native_event(ev_tx, NativeEvent::Playing { position_ms });
                } else {
                    send_native_event(ev_tx, NativeEvent::Paused { position_ms });
                }
            }
            PlayerEvent::VolumeChanged { volume } => {
                send_native_event(ev_tx, NativeEvent::VolumeChanged(volume_u16_to_u8(volume)));
            }
            PlayerEvent::EndOfTrack { track_id, .. } => {
                *is_playing = false;
                let id = track_id.to_id().unwrap_or_default();
                tv_log::log_line("NATIVE", &format!("PlayerEvent::EndOfTrack id={}", id));
                send_native_event(ev_tx, NativeEvent::EndOfTrack { track_id: id });
            }
            PlayerEvent::Unavailable { track_id, .. } => {
                *is_playing = false;
                sink_control.on_stopped();
                let uri_str = track_id
                    .to_uri()
                    .unwrap_or_else(|_| format!("{:?}", track_id));
                let msg = format!("Track unavailable: {}", uri_str);
                tv_log::log_line("NATIVE", &format!("Error: {}", msg));
                send_native_event(ev_tx, NativeEvent::Error(msg));
            }
            _ => {}
        }
    }
}

// ============================================================================
// Stub fallback when compiled without `--features native-playback`
// ============================================================================

#[cfg(not(feature = "native-playback"))]
mod imp {
    use super::{NativeCmd, NativeEvent};
    use std::path::PathBuf;
    use std::sync::mpsc;

    /// Stub handle when built without `native-playback` (compatible with `rustc 1.63.0`).
    pub struct NativePlayerHandle {
        ev_rx: mpsc::Receiver<NativeEvent>,
    }

    impl NativePlayerHandle {
        pub fn start(_access_token: String, _device_name: String, _device_id: String) -> Self {
            Self::start_with_config_dir(_access_token, _device_name, _device_id, None)
        }

        pub fn start_with_config_dir(
            _access_token: String,
            _device_name: String,
            _device_id: String,
            _config_dir: Option<PathBuf>,
        ) -> Self {
            let (_tx, ev_rx) = mpsc::channel();
            Self { ev_rx }
        }

        #[inline]
        pub fn is_supported() -> bool {
            false
        }

        pub fn send(&self, _cmd: NativeCmd) {}

        pub fn try_recv(&self) -> Option<NativeEvent> {
            self.ev_rx.try_recv().ok()
        }
    }
}

pub use imp::NativePlayerHandle;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_conversion_roundtrips_cleanly() {
        assert_eq!(volume_u8_to_u16(0), 0);
        assert_eq!(volume_u8_to_u16(100), u16::MAX);
        assert_eq!(volume_u8_to_u16(150), u16::MAX);
        assert_eq!(volume_u16_to_u8(0), 0);
        assert_eq!(volume_u16_to_u8(u16::MAX), 100);
        for pct in 0u8..=100u8 {
            let raw = volume_u8_to_u16(pct);
            assert_eq!(volume_u16_to_u8(raw), pct);
        }
    }

    #[test]
    fn uri_classification_distinguishes_tracks_and_contexts() {
        assert!(is_single_item_uri("spotify:track:4cOdK2wGLETKBW3PvgPWqT"));
        assert!(is_single_item_uri("spotify:episode:512ojhOuo1ktJprKbVcKyQ"));
        assert!(!is_single_item_uri("spotify:album:4aawyAB9vmqN3uQ7FjRGTy"));
        assert!(!is_single_item_uri("spotify:playlist:37i9dQZF1DXcBWIGoYBM5M"));
        assert!(!is_single_item_uri("spotify:artist:0OdUWJ0sBjDrqHygGUXeCF"));
    }

    #[test]
    fn cached_blob_roundtrip_works() {
        let dir = std::env::temp_dir().join("spotirust_blob_test");
        let _ = std::fs::remove_dir_all(&dir);
        let payload = vec![0x01, 0xAB, 0xFF, 0x00, 0x42];
        save_cached_blob(&dir, "test_user", &payload).expect("save blob");
        let loaded = load_cached_blob(&dir).expect("load blob");
        assert_eq!(loaded.username, "test_user");
        assert_eq!(loaded.blob, payload);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(feature = "native-playback"))]
    #[test]
    fn stub_handle_reports_unsupported_and_never_panics() {
        assert!(!NativePlayerHandle::is_supported());
        let handle = NativePlayerHandle::start(
            "token".to_string(),
            "LG webOS TV".to_string(),
            "device-1".to_string(),
        );
        handle.send(NativeCmd::Activate);
        handle.send(NativeCmd::PlayUri(
            "spotify:track:4cOdK2wGLETKBW3PvgPWqT".to_string(),
        ));
        handle.send(NativeCmd::PlayTrackList(vec![
            "spotify:track:4cOdK2wGLETKBW3PvgPWqT".to_string(),
        ]));
        handle.send(NativeCmd::AuthenticatePlaybackToken("pb-tok".to_string()));
        handle.send(NativeCmd::AuthenticateBlob {
            username: "user".to_string(),
            blob: vec![1, 2, 3],
        });
        handle.send(NativeCmd::SetRepeat(RepeatMode::Track));
        handle.send(NativeCmd::Shutdown);
        assert_eq!(handle.try_recv(), None);
    }

    #[cfg(feature = "native-playback")]
    #[test]
    fn webos_librespot_sink_processes_f64_and_raw_packets() {
        use librespot_playback::audio_backend::Sink;
        use librespot_playback::convert::Converter;
        use librespot_playback::decoder::AudioPacket;

        assert!(NativePlayerHandle::is_supported());
        let mut sink = imp::WebOsLibrespotSink::new("com.spotirust.tv");
        let mut converter = Converter::new(None);
        sink.start().expect("sink start should succeed");
        let samples = vec![0.25_f64, -0.25_f64, 1.5_f64, -1.5_f64];
        sink.write(AudioPacket::Samples(samples), &mut converter)
            .expect("samples write should succeed");
        sink.write(AudioPacket::Raw(vec![0u8; 64]), &mut converter)
            .expect("raw write should succeed");

        // Verify repeated 2048-frame packets do not reallocate pcm_scratch (16 KiB pre-alloc)
        let initial_cap = sink.pcm_scratch_capacity();
        assert!(initial_cap >= 16_384);
        let packet_samples = vec![0.35_f64; 4096];
        for _ in 0..20 {
            sink.write(AudioPacket::Samples(packet_samples.clone()), &mut converter)
                .expect("2048-frame samples write should succeed");
        }
        assert_eq!(sink.pcm_scratch_capacity(), initial_cap);
        sink.stop().expect("sink stop should succeed");

        let cfg = imp::build_player_config();
        assert!(cfg.gapless);
        assert!(cfg.normalisation);
        assert_eq!(
            cfg.normalisation_method,
            librespot_playback::config::NormalisationMethod::Basic
        );
        assert!(cfg.ditherer.is_none());
        assert_eq!(
            cfg.position_update_interval,
            Some(std::time::Duration::from_millis(1_000))
        );
    }

    #[cfg(feature = "native-playback")]
    #[test]
    fn sink_control_interrupt_gates_stale_packets_flushes_and_ungates_on_track_changed() {
        use librespot_playback::audio_backend::Sink;
        use librespot_playback::convert::Converter;
        use librespot_playback::decoder::AudioPacket;
        use std::sync::Arc;

        let crossfade = imp::CrossfadeShared::new();
        let control = Arc::new(imp::SinkControl::new());
        let mut sink = imp::WebOsLibrespotSink::new_with_controls(
            "com.spotirust.tv",
            crossfade,
            Arc::clone(&control),
        );
        let mut converter = Converter::new(None);
        sink.start().expect("start should succeed");

        // 1. Write initial PCM from track A; verify it is queued into the backend.
        sink.write(AudioPacket::Samples(vec![0.5_f64; 512]), &mut converter)
            .expect("initial write should succeed");
        assert!(
            !sink.backend_last_pcm_bytes().is_empty(),
            "backend should hold queued PCM before interrupt"
        );

        // 2. Explicit skip -> interrupt() gates stale packets, flushes, and paces decoder.
        control.interrupt();
        let t0 = std::time::Instant::now();
        // 2048 stereo samples = 1024 frames (~23.2 ms @ 44.1 kHz) -> must pace, not spin at 0 ms.
        sink.write(AudioPacket::Samples(vec![0.8_f64; 2048]), &mut converter)
            .expect("gated stale write should return Ok after pacing");
        assert!(
            t0.elapsed() >= std::time::Duration::from_millis(15),
            "gated write must pace decoder instead of spin-returning immediately (elapsed={:?})",
            t0.elapsed()
        );
        assert!(
            sink.backend_last_pcm_bytes().is_empty(),
            "stale track A buffer must be flushed and stale packet discarded while gated"
        );

        // Second stale packet while still gated must also be dropped without queuing.
        sink.write(AudioPacket::Raw(vec![0x42u8; 256]), &mut converter)
            .expect("gated stale raw write should return Ok");
        assert!(sink.backend_last_pcm_bytes().is_empty());

        // 3. TrackChanged arrives -> ungate; new track B PCM passes through with 15ms anti-click fade-in.
        control.on_track_changed();
        // Write 1024 stereo frames (2048 f64 samples, > 662 fade frames + 220 limiter look-ahead).
        sink.write(AudioPacket::Samples(vec![0.5_f64; 2048]), &mut converter)
            .expect("new track write after ungate should succeed");
        let pcm = sink.backend_last_pcm_bytes();
        assert_eq!(pcm.len(), 2048 * 2);
        // First non-lookahead frames should be attenuated near 0, final frames near full 0.5 (~16384).
        let first_sample = i16::from_le_bytes([pcm[0], pcm[1]]).abs();
        let last_sample = i16::from_le_bytes([pcm[pcm.len() - 4], pcm[pcm.len() - 3]]).abs();
        assert!(
            first_sample < 64,
            "first sample after interrupt should be near zero (anti-click fade-in), got {}",
            first_sample
        );
        assert!(
            last_sample > 12_000,
            "tail sample after 15ms fade-in should reach full amplitude, got {}",
            last_sample
        );
    }

    #[cfg(feature = "native-playback")]
    #[test]
    fn sink_control_seek_flush_resets_buffer_limiter_and_releases_prev_gate() {
        use librespot_playback::audio_backend::Sink;
        use librespot_playback::convert::Converter;
        use librespot_playback::decoder::AudioPacket;
        use std::sync::Arc;

        let crossfade = imp::CrossfadeShared::new();
        let control = Arc::new(imp::SinkControl::new());
        let mut sink = imp::WebOsLibrespotSink::new_with_controls(
            "com.spotirust.tv",
            crossfade,
            Arc::clone(&control),
        );
        let mut converter = Converter::new(None);
        sink.start().expect("start should succeed");

        // Prime backend buffer and limiter with loud pre-seek audio.
        sink.write(AudioPacket::Samples(vec![0.95_f64; 2048]), &mut converter)
            .expect("pre-seek write should succeed");
        let pre_len = sink.backend_last_pcm_bytes().len();
        assert_eq!(pre_len, 2048 * 2);

        // Explicit SeekMs -> flush pre-seek buffer & reset limiter without gating packets.
        control.request_seek_flush();
        sink.write(AudioPacket::Samples(vec![0.4_f64; 2048]), &mut converter)
            .expect("post-seek write should succeed immediately");
        let post_pcm = sink.backend_last_pcm_bytes();
        // Because pre-seek buffer was flushed first, length equals ONLY the post-seek packet.
        assert_eq!(
            post_pcm.len(),
            2048 * 2,
            "pre-seek PCM must be flushed before queuing post-seek PCM"
        );
        let first_sample = i16::from_le_bytes([post_pcm[0], post_pcm[1]]).abs();
        let last_sample =
            i16::from_le_bytes([post_pcm[post_pcm.len() - 4], post_pcm[post_pcm.len() - 3]])
                .abs();
        assert!(
            first_sample < 64,
            "first post-seek sample must be faded near zero, got {}",
            first_sample
        );
        assert!(
            last_sample > 9_000,
            "post-seek audio should ramp cleanly to target level, got {}",
            last_sample
        );

        // Prev rewind case: interrupt() gates packets, then PlayerEvent::Seeked (on_seeked)
        // must flush AND release waiting_for_track so rewound track audio plays immediately.
        control.interrupt();
        control.on_seeked();
        sink.write(AudioPacket::Samples(vec![0.3_f64; 512]), &mut converter)
            .expect("rewound audio after on_seeked should pass through");
        assert_eq!(sink.backend_last_pcm_bytes().len(), 512 * 2);
    }

    #[cfg(feature = "native-playback")]
    #[test]
    fn sink_control_playing_does_not_ungate_and_unavailable_releases_gate() {
        use librespot_core::SpotifyUri;
        use librespot_playback::player::PlayerEvent;
        use std::sync::atomic::Ordering as AtomicOrdering;
        use std::sync::mpsc;

        let crossfade = imp::CrossfadeShared::new();
        let control = imp::SinkControl::new();
        let (ev_tx, _ev_rx) = mpsc::channel();
        let mut is_playing = true;
        let mut dur_ms = 180_000u32;
        let mut req_id = None;
        let track_id = SpotifyUri::from_uri("spotify:track:4cOdK2wGLETKBW3PvgPWqT").unwrap();

        control.interrupt();
        assert!(control.waiting_for_track.load(AtomicOrdering::Acquire));

        // Stale Playing event must NOT release waiting_for_track prematurely.
        imp::forward_player_event(
            PlayerEvent::Playing {
                play_request_id: 1,
                track_id: track_id.clone(),
                position_ms: 12_000,
            },
            &mut is_playing,
            &mut dur_ms,
            &mut req_id,
            &crossfade,
            &control,
            &ev_tx,
        );
        assert!(
            control.waiting_for_track.load(AtomicOrdering::Acquire),
            "PlayerEvent::Playing must not release waiting_for_track"
        );

        // PlayerEvent::Unavailable must release waiting_for_track and clear is_playing.
        imp::forward_player_event(
            PlayerEvent::Unavailable {
                play_request_id: 1,
                track_id: track_id.clone(),
            },
            &mut is_playing,
            &mut dur_ms,
            &mut req_id,
            &crossfade,
            &control,
            &ev_tx,
        );
        assert!(
            !control.waiting_for_track.load(AtomicOrdering::Acquire),
            "PlayerEvent::Unavailable must release waiting_for_track"
        );
        assert!(!is_playing);

        // PlayerEvent::EndOfTrack must clear is_playing.
        is_playing = true;
        imp::forward_player_event(
            PlayerEvent::EndOfTrack {
                play_request_id: 1,
                track_id,
            },
            &mut is_playing,
            &mut dur_ms,
            &mut req_id,
            &crossfade,
            &control,
            &ev_tx,
        );
        assert!(!is_playing);
    }
}
